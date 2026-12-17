//! A subquery's outputs nothing reads, left unmade as PostgreSQL 18.6's planner leaves them: a
//! FROM subquery's, each arm's of a FROM subquery of UNION ALLs whose arms' columns are of the
//! union's types, and a WITH query's where it is read in place (once and not MATERIALIZED, or NOT
//! MATERIALIZED, calling nothing volatile). An output is made all the same where its query returns
//! each row once (DISTINCT) or sorts, groups or keeps a run by it, where it makes a set, calls a
//! window that reads its arguments, or calls what may be volatile, and where what reads the
//! subquery reads its whole row or a star, or meets it by NATURAL on a name it shares. One left
//! unmade is read as `CASE WHEN false THEN … END`: typed as it is, and never evaluated; each
//! aggregate it calls folds no row, `FILTER (WHERE false)`, so that its query groups as before.

use super::pipeline;
use crate::catalog::{ident, Catalog};
use sqlparser::ast::{
    CaseWhen, CteAsMaterialized, Distinct, Expr, FunctionArgExpr, FunctionArguments, GroupByExpr,
    Ident, JoinConstraint, JoinOperator, ObjectName, OrderByKind, Query, Select, SelectItem,
    SelectItemQualifiedWildcardKind, SetExpr, SetOperator, SetQuantifier, TableFactor,
    TableWithJoins, Value, Visit, VisitMut, Visitor, VisitorMut,
};
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

/// Every output nothing reads of the subqueries a statement holds, written to be left unmade.
pub(super) fn dropped(q: &mut Query, catalog: &Catalog) {
    if holds_subqueries(q) {
        let _ = VisitMut::visit(q, &mut Dropping { catalog });
    }
}

/// Whether a statement holds a FROM subquery or a WITH.
pub(super) fn holds_subqueries(q: &Query) -> bool {
    struct Holds;
    impl Visitor for Holds {
        type Break = ();
        fn pre_visit_query(&mut self, q: &Query) -> ControlFlow<()> {
            match q.with.is_some() {
                true => ControlFlow::Break(()),
                false => ControlFlow::Continue(()),
            }
        }
        fn pre_visit_table_factor(&mut self, t: &TableFactor) -> ControlFlow<()> {
            match t {
                TableFactor::Derived { .. } => ControlFlow::Break(()),
                _ => ControlFlow::Continue(()),
            }
        }
    }
    Visit::visit(q, &mut Holds).is_break()
}

struct Dropping<'c> {
    catalog: &'c Catalog,
}

impl VisitorMut for Dropping<'_> {
    type Break = ();

    /// A query's WITH queries and FROM subqueries, before the visit goes inside them: what the
    /// query reads of each read with that one taken out of it.
    fn pre_visit_query(&mut self, q: &mut Query) -> ControlFlow<()> {
        // The WITH queries its FROM subqueries may name, and each WITH query those before it.
        let around = with_columns(q, self.catalog, &Vec::new()).unwrap_or_default();
        let ctes = q
            .with
            .as_ref()
            .filter(|w| !w.recursive)
            .map_or(0, |w| w.cte_tables.len());
        for i in 0..ctes {
            let Some(w) = q.with.as_mut() else {
                break;
            };
            let held = std::mem::replace(&mut w.cte_tables[i].query, hole());
            let reads = Reads::of(q);
            let Some(w) = q.with.as_mut() else {
                break;
            };
            let cte = &mut w.cte_tables[i];
            cte.query = held;
            let name = ident(&cte.alias.name);
            let refs = reads.factors.get(&name).cloned().unwrap_or_default();
            let in_place = match cte.materialized {
                Some(CteAsMaterialized::Materialized) => false,
                Some(CteAsMaterialized::NotMaterialized) => true,
                None => refs.len() == 1,
            };
            let release = self.catalog.release;
            let Some(natural) = reads.natural_names(self.catalog) else {
                continue;
            };
            // A WITH query made apart leaves only pg_settings' value columns unmade, which make
            // nothing 18.6 refuses.
            let apart = !in_place && settings_alone(&cte.query);
            if reads.star
                || !in_place && !apart
                || refs.is_empty()
                || volatile(&cte.query, release, &around[..i.min(around.len())].to_vec())
            {
                continue;
            }
            let renames: Vec<String> = cte.alias.columns.iter().map(|c| ident(&c.name)).collect();
            let read = Read {
                reads: &reads,
                natural: &natural,
                refs: &refs,
                renames: &renames,
            };
            let before = around[..i.min(around.len())].to_vec();
            left_unmade(&mut cte.query, &read, self.catalog, &before, apart);
        }
        let mut i = 0;
        while let Some(TableFactor::Derived { subquery, .. }) = nth_derived(q, i) {
            let held = std::mem::replace(subquery, hole());
            let reads = Reads::of(q);
            let Some(TableFactor::Derived {
                subquery, alias, ..
            }) = nth_derived(q, i)
            else {
                break;
            };
            *subquery = held;
            i += 1;
            let Some(natural) = reads.natural_names(self.catalog) else {
                continue;
            };
            let Some(a) = alias.as_ref().filter(|_| !reads.star) else {
                continue;
            };
            let refs = vec![(
                ident(&a.name),
                a.columns.iter().map(|c| ident(&c.name)).collect(),
            )];
            let read = Read {
                reads: &reads,
                natural: &natural,
                refs: &refs,
                renames: &[],
            };
            left_unmade(subquery, &read, self.catalog, &around, false);
        }
        ControlFlow::Continue(())
    }
}

/// What reads a subquery's outputs: the words of the query around it, the names a NATURAL join
/// there may meet, and the names the subquery goes by, with those its columns take.
struct Read<'r> {
    reads: &'r Reads,
    natural: &'r HashSet<String>,
    refs: &'r [(String, Vec<String>)],
    renames: &'r [String],
}

impl Read<'_> {
    /// Whether its `i`th output, named `own` by its query, is read under any name it goes by.
    fn read(&self, i: usize, own: &str) -> bool {
        self.refs.iter().any(|(alias, columns)| {
            let name = columns
                .get(i)
                .or_else(|| self.renames.get(i))
                .map_or(own, String::as_str);
            self.reads.bare.contains(name)
                || self.natural.contains(name)
                || self.reads.qualified.get(alias).is_some_and(|n| n.contains(name))
        })
    }
}

/// A query standing in a subquery's place while what is around it is read.
fn hole() -> Box<Query> {
    let dialect = sqlparser::dialect::PostgreSqlDialect {};
    match sqlparser::parser::Parser::parse_sql(&dialect, "SELECT NULL")
        .ok()
        .and_then(|mut s| s.pop())
    {
        Some(sqlparser::ast::Statement::Query(q)) => q,
        _ => unreachable!("a query"),
    }
}

/// The `i`th FROM subquery of a query's own SELECTs.
fn nth_derived(q: &mut Query, i: usize) -> Option<&mut TableFactor> {
    let mut selects = Vec::new();
    selects_of(q.body.as_mut(), &mut selects);
    selects
        .into_iter()
        .flat_map(|s| s.from.iter_mut())
        .flat_map(factors_of)
        .filter(|f| matches!(f, TableFactor::Derived { .. }))
        .nth(i)
}

/// The SELECTs a query's body is made of, its set operations' arms among them, but those of a
/// parenthesized query, a query of its own.
fn selects_of<'s>(body: &'s mut SetExpr, out: &mut Vec<&'s mut Select>) {
    match body {
        SetExpr::Select(s) => out.push(s),
        SetExpr::SetOperation { left, right, .. } => {
            selects_of(left, out);
            selects_of(right, out);
        }
        _ => {}
    }
}

/// The relations of one FROM item: its first, and each joined to it, inside parentheses too.
fn factors_of(t: &mut TableWithJoins) -> Vec<&mut TableFactor> {
    let mut out = Vec::new();
    fn factor<'f>(f: &'f mut TableFactor, out: &mut Vec<&'f mut TableFactor>) {
        match f {
            TableFactor::NestedJoin {
                table_with_joins, ..
            } => {
                factor(&mut table_with_joins.relation, out);
                for j in &mut table_with_joins.joins {
                    factor(&mut j.relation, out);
                }
            }
            f => out.push(f),
        }
    }
    factor(&mut t.relation, &mut out);
    for j in &mut t.joins {
        factor(&mut j.relation, &mut out);
    }
    out
}

/// Each output of a subquery nothing reads under any of the names it goes by, written to be left
/// unmade, `around` the WITH queries it may name beside its own.
fn left_unmade(sub: &mut Query, read: &Read, catalog: &Catalog, around: &Withs, values_only: bool) {
    if read.refs.iter().any(|(a, _)| read.reads.whole.contains(a)) {
        return;
    }
    let read = |i: usize, own: &str| read.read(i, own);
    let release = catalog.release;
    let sorted: Vec<Expr> = match sub.order_by.as_ref().map(|o| &o.kind) {
        Some(OrderByKind::Expressions(os)) => os.iter().map(|o| o.expr.clone()).collect(),
        _ => Vec::new(),
    };
    let whole = sorted.is_empty() && sub.limit_clause.is_none() && sub.fetch.is_none();
    let arms = whole && union_all(&sub.body) && arms_typed_alike(sub, catalog);
    let mut with = around.clone();
    with.extend(with_columns(sub, catalog, around).unwrap_or_default());
    match sub.body.as_mut() {
        SetExpr::Select(s) => {
            let settings = settings_of(s);
            let servers = servers_starred(s, catalog, &with);
            let names = own_names(s);
            let through = Through {
                settings: &settings,
                servers: &servers,
                with: &with,
            };
            unmade_items(s, &names, &sorted, &read, release, &through, values_only);
        }
        body @ SetExpr::SetOperation { .. } if arms && !values_only => {
            let mut selects = Vec::new();
            selects_of(body, &mut selects);
            // An arm's columns go by the first arm's names.
            let names = selects.first().map(|s| own_names(s)).unwrap_or_default();
            for s in selects {
                let settings = settings_of(s);
                let servers = servers_starred(s, catalog, &with);
                let through = Through {
                    settings: &settings,
                    servers: &servers,
                    with: &with,
                };
                unmade_items(s, &names, &[], &read, release, &through, false);
            }
        }
        _ => {}
    }
}

/// The names a SELECT reads pg_settings by, whose value columns are each read through the refusal
/// of a server's own: none where its FROM reads none; an empty one, every name of it, where it reads
/// pg_settings alone (`settings_starred`); else each alias or name pg_settings goes by in a join.
fn settings_of(s: &mut Select) -> Vec<String> {
    if settings_starred(s) {
        return vec![String::new()];
    }
    let mut out = Vec::new();
    for t in &s.from {
        for f in std::iter::once(&t.relation).chain(t.joins.iter().map(|j| &j.relation)) {
            if let TableFactor::Table {
                name, alias, args: None, ..
            } = f
            {
                let n = crate::catalog::object_name(name);
                if super::sysviews::view_named(&n).as_deref() == Some("pg_catalog.pg_settings") {
                    out.push(match alias {
                        Some(a) => ident(&a.name),
                        None => n.rsplit('.').next().unwrap_or(&n).to_string(),
                    });
                }
            }
        }
    }
    out
}

/// Whether a SELECT reads pg_settings alone, whose value columns are each a setting's value read
/// through the refusal of a server's own (`sysviews::settings_values`): its star then written as
/// pg_settings' columns, as PostgreSQL's parser writes it out.
pub(super) fn settings_starred(s: &mut Select) -> bool {
    let alone = s.from.len() == 1 && s.from[0].joins.is_empty();
    let named = match &s.from.first().map(|t| &t.relation) {
        Some(TableFactor::Table {
            name, args: None, ..
        }) if alone => {
            let n = crate::catalog::object_name(name);
            super::sysviews::view_named(&n).as_deref() == Some("pg_catalog.pg_settings")
        }
        _ => false,
    };
    if !named {
        return false;
    }
    let star = |i: &SelectItem| matches!(i, SelectItem::Wildcard(o) if *o == Default::default());
    if s.projection.iter().any(star) {
        let mut out = Vec::new();
        for item in std::mem::take(&mut s.projection) {
            match star(&item) {
                true => out.extend(
                    super::settings::columns()
                        .iter()
                        .map(|(c, _)| SelectItem::UnnamedExpr(Expr::Identifier(Ident::new(*c)))),
                ),
                false => out.push(item),
            }
        }
        s.projection = out;
    }
    true
}

/// The columns a SELECT reading a table of pg_catalog's holds that only a running server could
/// fill, each read through its refusal of a server's own: its stars then written out over its
/// FROM, as PostgreSQL's parser writes them out, the WITH queries `with` gives among what it
/// names. None where it reads no such table, or a star over a relation whose columns are not
/// known so.
fn servers_starred(s: &mut Select, catalog: &Catalog, with: &Withs) -> Vec<String> {
    let release = catalog.release;
    let mut servers: Vec<String> = Vec::new();
    // A derived table's own stars first, so that its columns are known by name.
    for t in &mut s.from {
        for f in factors_of(t) {
            if let TableFactor::Derived { subquery, .. } = f {
                let mut inner = with.clone();
                inner.extend(with_columns(subquery, catalog, with).unwrap_or_default());
                if let SetExpr::Select(below) = subquery.body.as_mut() {
                    servers.extend(servers_starred(below, catalog, &inner));
                }
            }
        }
    }
    for t in &s.from {
        for f in std::iter::once(&t.relation).chain(t.joins.iter().map(|j| &j.relation)) {
            let mut tables = Vec::new();
            catalog_tables(f, &mut tables);
            for table in tables {
                servers.extend(crate::pgcatalog::servers_columns(table, release));
            }
        }
    }
    if servers.is_empty() {
        return servers;
    }
    let starred = |i: &SelectItem| match i {
        SelectItem::Wildcard(o) | SelectItem::QualifiedWildcard(_, o) => *o == Default::default(),
        _ => false,
    };
    if !s.projection.iter().any(starred) {
        return servers;
    }
    let mut every = Vec::new();
    let mut seen = Vec::new();
    let mut by_relation: Vec<(String, Vec<(String, Expr)>)> = Vec::new();
    for t in &s.from {
        match star_of(t, catalog, with, &mut seen, &mut by_relation) {
            Some(columns) => every.extend(columns.into_iter().map(|(_, n, e, _)| (n, e))),
            None => return Vec::new(),
        }
    }
    // A relation of no name has its columns written by their names alone, so each such name is
    // the FROM's only one.
    let bare = |n: &str| seen.iter().filter(|(_, m, _)| m == n).count() == 1;
    if seen.iter().any(|(q, n, _)| q.is_none() && !bare(n)) {
        return Vec::new();
    }
    let columns_of = |item: &SelectItem| match item {
        SelectItem::Wildcard(o) if *o == Default::default() => Some(every.clone()),
        SelectItem::QualifiedWildcard(SelectItemQualifiedWildcardKind::ObjectName(q), o)
            if *o == Default::default() =>
        {
            let by = ident_of(q);
            by_relation
                .iter()
                .find(|(n, _)| Some(n) == by.as_ref())
                .map(|(_, c)| c.clone())
        }
        _ => None,
    };
    if s.projection.iter().any(|i| starred(i) && columns_of(i).is_none()) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for item in std::mem::take(&mut s.projection) {
        match columns_of(&item) {
            Some(columns) => out.extend(columns.into_iter().map(|(n, e)| {
                SelectItem::ExprWithAlias {
                    expr: e,
                    alias: Ident::with_quote('"', n),
                }
            })),
            None => out.push(item),
        }
    }
    s.projection = out;
    servers
}

/// The tables of pg_catalog's a FROM item names, inside parentheses too.
fn catalog_tables(f: &TableFactor, out: &mut Vec<&'static str>) {
    match f {
        TableFactor::Table {
            name, args: None, ..
        } => out.extend(crate::pgcatalog::table_named(&crate::catalog::object_name(name))),
        TableFactor::NestedJoin {
            table_with_joins, ..
        } => {
            for f in std::iter::once(&table_with_joins.relation)
                .chain(table_with_joins.joins.iter().map(|j| &j.relation))
            {
                catalog_tables(f, out);
            }
        }
        _ => {}
    }
}

/// A column of a star written out: the name of the relation it is read by, its name, the
/// expression it is read as, and its type.
type Starred = (Option<String>, String, Expr, Option<crate::catalog::ColumnType>);

/// A star over one FROM item as PostgreSQL's parser writes it out: each relation's columns by its
/// name, a USING or NATURAL join's merged columns first, each its side's (both's COALESCE for a
/// FULL join) cast to the two sides' common type, each relation's own columns kept by the name it
/// goes by for its own star. `seen` holds the columns of the relations before it, which a LATERAL
/// item reads, and takes each relation's in turn. None where a relation's columns are not known,
/// or a merged column's sides have no common type.
fn star_of(
    t: &TableWithJoins,
    catalog: &Catalog,
    with: &Withs,
    seen: &mut Vec<FromColumn>,
    by_relation: &mut Vec<(String, Vec<(String, Expr)>)>,
) -> Option<Vec<Starred>> {
    let mut left = factor_star(&t.relation, catalog, with, seen, by_relation)?;
    for j in &t.joins {
        let right = factor_star(&j.relation, catalog, with, seen, by_relation)?;
        let (constraint, full, right_kept) = match &j.join_operator {
            JoinOperator::Join(c) | JoinOperator::Inner(c) | JoinOperator::Left(c)
            | JoinOperator::LeftOuter(c) | JoinOperator::CrossJoin(c) => (c, false, false),
            JoinOperator::Right(c) | JoinOperator::RightOuter(c) => (c, false, true),
            JoinOperator::FullOuter(c) => (c, true, false),
            _ => return None,
        };
        let merged: Vec<String> = match constraint {
            JoinConstraint::Using(names) => super::spelled::using_list(names).0,
            JoinConstraint::Natural => left
                .iter()
                .map(|(_, n, ..)| n.clone())
                .filter(|n| right.iter().any(|(_, r, ..)| r == n))
                .collect(),
            _ => Vec::new(),
        };
        let mut joined = Vec::new();
        for m in &merged {
            let one = |side: &[Starred]| {
                let found: Vec<_> = side.iter().filter(|(_, n, ..)| n == m).collect();
                (found.len() == 1).then(|| found[0].clone())
            };
            let (l, r) = (one(&left)?, one(&right)?);
            let (lt, rt) = (l.3?, r.3?);
            let ty = match lt == rt {
                true => lt,
                false => super::typed::common_type(&[Some(lt), Some(rt)], "JOIN/USING").ok()?,
            };
            let cast = |e: &Expr, t: crate::catalog::ColumnType| match t == ty {
                true => Some(e.clone()),
                false => super::image::parse_expr(&format!("CAST({} AS {})", super::image::written(e), ty.pg_name())).ok(),
            };
            let e = match (full, right_kept) {
                (true, _) => super::image::parse_expr(&format!(
                    "COALESCE({}, {})",
                    super::image::written(&cast(&l.2, lt)?),
                    super::image::written(&cast(&r.2, rt)?)
                ))
                .ok()?,
                (false, true) => cast(&r.2, rt)?,
                (false, false) => cast(&l.2, lt)?,
            };
            joined.push((None, m.clone(), e, Some(ty)));
        }
        if let JoinConstraint::Using(names) = constraint {
            if let Some(alias) = super::spelled::using_list(names).1 {
                by_relation.push((alias, joined.iter().map(|(_, n, e, _)| (n.clone(), e.clone())).collect()));
            }
        }
        joined.extend(left.into_iter().filter(|(_, n, ..)| !merged.contains(n)));
        joined.extend(right.into_iter().filter(|(_, n, ..)| !merged.contains(n)));
        left = joined;
    }
    Some(left)
}

/// One relation's star, or a parenthesized join's; none where the relation holds two columns of
/// one name, which no name reads apart.
fn factor_star(
    f: &TableFactor,
    catalog: &Catalog,
    with: &Withs,
    seen: &mut Vec<FromColumn>,
    by_relation: &mut Vec<(String, Vec<(String, Expr)>)>,
) -> Option<Vec<Starred>> {
    if let TableFactor::NestedJoin {
        table_with_joins,
        alias: None,
    } = f
    {
        return star_of(table_with_joins, catalog, with, seen, by_relation);
    }
    let columns = factor_columns_after(f, catalog, Some(with), seen)?;
    let mut by = None;
    let mut own: Vec<Starred> = Vec::new();
    for (q, n, ty) in columns {
        if own.iter().any(|(_, m, ..)| *m == n) {
            return None;
        }
        let e = match &q {
            Some(q) => Expr::CompoundIdentifier(vec![
                Ident::with_quote('"', q.clone()),
                Ident::with_quote('"', n.clone()),
            ]),
            None => Expr::Identifier(Ident::with_quote('"', n.clone())),
        };
        by = q.clone();
        own.push((q, n, e, ty));
    }
    if let Some(by) = by {
        by_relation.push((by, own.iter().map(|(_, n, e, _)| (n.clone(), e.clone())).collect()));
    }
    seen.extend(own.iter().map(|(q, n, _, t)| (q.clone(), n.clone(), *t)));
    Some(own)
}

/// The last part of a name of one part.
fn ident_of(name: &ObjectName) -> Option<String> {
    match name.0.as_slice() {
        [sqlparser::ast::ObjectNamePart::Identifier(i)] => Some(ident(i)),
        _ => None,
    }
}

/// Whether a query is one SELECT whose FROM reads pg_settings, alone or joined.
pub(super) fn settings_read(q: &Query) -> bool {
    let SetExpr::Select(s) = q.body.as_ref() else {
        return false;
    };
    s.from.iter().any(|t| {
        std::iter::once(&t.relation)
            .chain(t.joins.iter().map(|j| &j.relation))
            .any(|f| match f {
                TableFactor::Table { name, args: None, .. } => {
                    let n = crate::catalog::object_name(name);
                    super::sysviews::view_named(&n).as_deref() == Some("pg_catalog.pg_settings")
                }
                _ => false,
            })
    })
}

/// Whether a query is one SELECT reading pg_settings alone.
pub(super) fn settings_alone(q: &Query) -> bool {
    match q.body.as_ref() {
        SetExpr::Select(s) => settings_starred(&mut s.as_ref().clone()),
        _ => false,
    }
}

/// The columns of WITH queries by their names, each column by its name and type; none for a WITH
/// query not typed.
type Withs = Vec<(String, Option<Vec<(String, Option<crate::catalog::ColumnType>)>>)>;

/// A SELECT's columns' types, each column typed over what its FROM names: the file's tables, the
/// WITH queries `with` gives, derived tables and VALUES lists typed so in turn, and function calls;
/// a literal of no type none. None where its FROM names anything else, or a column is not typed so.
fn select_types(
    s: &Select,
    catalog: &Catalog,
    with: Option<&Withs>,
) -> Option<Vec<Option<crate::catalog::ColumnType>>> {
    select_types_over(s, catalog, with, &[])
}

/// A SELECT's columns' types as `select_types` gives them, the columns of a query around it
/// (`outer`) read where its own FROM gives none of their names, as a LATERAL subquery reads them.
fn select_types_over(
    s: &Select,
    catalog: &Catalog,
    with: Option<&Withs>,
    outer: &[FromColumn],
) -> Option<Vec<Option<crate::catalog::ColumnType>>> {
    let mut columns: Vec<FromColumn> = Vec::new();
    for t in &s.from {
        for f in std::iter::once(&t.relation).chain(t.joins.iter().map(|j| &j.relation)) {
            let mut before = columns.clone();
            before.extend(outer.iter().cloned());
            columns.extend(factor_columns_after(f, catalog, with, &before)?);
        }
    }
    let shadowed = |(q, n, _): &FromColumn| {
        columns.iter().any(|(p, m, _)| m == n || q.is_some() && p == q)
    };
    let visible: Vec<FromColumn> = outer.iter().filter(|c| !shadowed(c)).cloned().collect();
    columns.extend(visible);
    s.projection
        .iter()
        .map(|i| match i {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                let types = pipeline::typed_on(e, &columns, catalog.release).ok()?;
                match types.get(&(e as *const Expr)) {
                    Some(t) => Some(Some(super::typed::unmodified(*t))),
                    // Only a literal is of no type.
                    None if pipeline::quoted(e)
                        || matches!(e, Expr::Value(v) if v.value == Value::Null) =>
                    {
                        Some(None)
                    }
                    None => None,
                }
            }
            _ => None,
        })
        .collect()
}

/// A FROM item's columns, each under the name it is read by: a table of the file's or of
/// pg_catalog's, a WITH query of `with`, a derived table, a VALUES list or a LATERAL subquery (one
/// of no alias under no name), a function's call, ROWS FROM's or an UNNEST's, or a join with an
/// alias, its alias's names first; a table of the file's under no names of its alias's alone where
/// `with` is not given. A function's arguments and a LATERAL subquery read the columns of the
/// relations before it, `before`.
fn factor_columns_after(
    f: &TableFactor,
    catalog: &Catalog,
    with: Option<&Withs>,
    before: &[FromColumn],
) -> Option<Vec<FromColumn>> {
    match f {
        TableFactor::Table {
            name,
            alias,
            args: None,
            ..
        } => {
            let n = crate::catalog::object_name(name);
            let by = match alias {
                Some(a) => ident(&a.name),
                None => n.rsplit('.').next().unwrap_or(&n).to_string(),
            };
            let found = with.and_then(|w| w.iter().rev().find(|(w, _)| !n.contains('.') && *w == n));
            if let Some((_, own)) = found {
                return renamed_columns(by, own.clone()?, alias);
            }
            if with.is_none() && alias.as_ref().is_some_and(|a| !a.columns.is_empty()) {
                return None;
            }
            let own = match catalog.table_named(&n) {
                Some(table) => table
                    .own_columns()
                    .iter()
                    .map(|c| (c.name.clone(), Some(c.ty)))
                    .collect(),
                // A table of pg_catalog's, by its row type in the file's release.
                None => {
                    let table = crate::pgcatalog::table_named(&n)?;
                    crate::rowtypes::fields_at(table, catalog.release).ok()?
                }
            };
            renamed_columns(by, own, alias)
        }
        TableFactor::Table {
            name,
            alias,
            args: Some(a),
            with_ordinality,
            ..
        } if a.settings.is_none() && with.is_some() => {
            let calls = match crate::catalog::object_name(name) == super::spelled::ROWS_FROM {
                true => rows_from_calls(&a.args)?,
                false => vec![super::relations::called_with(name, a.args.clone())],
            };
            called_columns(&calls, *with_ordinality, alias, before, catalog)
        }
        TableFactor::Function {
            name,
            args,
            with_ordinality,
            alias,
            ..
        } if with.is_some() => {
            let calls = vec![super::relations::called_with(name, args.clone())];
            called_columns(&calls, *with_ordinality, alias, before, catalog)
        }
        // An unnest of several arrays is an unnest of each, side by side.
        TableFactor::UNNEST {
            alias,
            array_exprs,
            with_offset: false,
            with_offset_alias: None,
            with_ordinality,
        } if with.is_some() => {
            let name = match array_exprs.len() {
                1 => ObjectName::from(vec![Ident::new("unnest")]),
                _ => ObjectName::from(vec![Ident::new("pg_catalog"), Ident::new("unnest")]),
            };
            let calls: Vec<Expr> = array_exprs
                .iter()
                .map(|a| {
                    super::relations::called_with(
                        &name,
                        vec![sqlparser::ast::FunctionArg::Unnamed(FunctionArgExpr::Expr(a.clone()))],
                    )
                })
                .collect();
            called_columns(&calls, *with_ordinality, alias, before, catalog)
        }
        TableFactor::Derived {
            lateral,
            subquery,
            alias,
            sample: None,
        } => {
            let with = with?;
            let names = column_names(subquery, &[])?;
            let mut inner = with.clone();
            inner.extend(with_columns(subquery, catalog, with)?);
            let outer = match lateral {
                true => before,
                false => &[],
            };
            let types = body_types_over(&subquery.body, catalog, &inner, outer)?;
            if names.len() != types.len() {
                return None;
            }
            let own = names.into_iter().zip(types).collect();
            match alias {
                Some(alias) => renamed_columns(ident(&alias.name), own, &Some(alias.clone())),
                None => Some(own.into_iter().map(|(n, t)| (None, n, t)).collect()),
            }
        }
        TableFactor::NestedJoin {
            table_with_joins,
            alias: Some(a),
        } => {
            let with = with?;
            let mut seen = before.to_vec();
            let columns = star_of(table_with_joins, catalog, with, &mut seen, &mut Vec::new())?;
            let own = columns.into_iter().map(|(_, n, _, t)| (n, t)).collect();
            renamed_columns(ident(&a.name), own, &Some(a.clone()))
        }
        _ => None,
    }
}

/// A relation's columns under the name `by` and its alias's names, those first; none where the
/// alias names more columns than it has.
fn renamed_columns(
    by: String,
    own: Vec<(String, Option<crate::catalog::ColumnType>)>,
    alias: &Option<sqlparser::ast::TableAlias>,
) -> Option<Vec<FromColumn>> {
    let renames: Vec<String> = alias
        .iter()
        .flat_map(|a| a.columns.iter().map(|c| ident(&c.name)))
        .collect();
    (renames.len() <= own.len()).then(|| {
        own.into_iter()
            .enumerate()
            .map(|(i, (n, t))| (Some(by.clone()), renames.get(i).cloned().unwrap_or(n), t))
            .collect()
    })
}

/// ROWS FROM's functions, an unnest of several arrays an unnest of each; none where one is
/// written a column definition list.
fn rows_from_calls(args: &[sqlparser::ast::FunctionArg]) -> Option<Vec<Expr>> {
    let mut out = Vec::new();
    for a in args {
        let sqlparser::ast::FunctionArg::Unnamed(FunctionArgExpr::Expr(e @ Expr::Function(f))) = a
        else {
            return None;
        };
        let arrays = match &f.args {
            FunctionArguments::List(l)
                if l.args.len() > 1 && crate::catalog::object_name(&f.name) == "unnest" =>
            {
                l.args.clone()
            }
            _ => {
                out.push(e.clone());
                continue;
            }
        };
        let unnest = ObjectName::from(vec![Ident::new("pg_catalog"), Ident::new("unnest")]);
        out.extend(arrays.into_iter().map(|a| super::relations::called_with(&unnest, vec![a])));
    }
    Some(out)
}

/// A function's columns in FROM, as PostgreSQL's addRangeTableEntryForFunction lays them: of each
/// function, its record's fields, else one column of its type, named by the alias where it is the
/// item's only function, else by the function; then its ordinality, where asked; the item named by
/// its alias, else by its first function. Its arguments read the columns of the relations before
/// it. None where a function is not typed so, returns a record of no type of its own, or is
/// written a column definition list.
fn called_columns(
    calls: &[Expr],
    ordinality: bool,
    alias: &Option<sqlparser::ast::TableAlias>,
    before: &[FromColumn],
    catalog: &Catalog,
) -> Option<Vec<FromColumn>> {
    let alias = alias
        .clone()
        .filter(|a| a.name.value != super::spelled::ROWS_MARK.to_string());
    if alias.as_ref().is_some_and(|a| a.columns.iter().any(|c| c.data_type.is_some())) {
        return None;
    }
    let names = calls
        .iter()
        .map(|c| match c {
            Expr::Function(f) => Some(pipeline::function_name(f)),
            _ => None,
        })
        .collect::<Option<Vec<String>>>()?;
    let by = match &alias {
        Some(a) => ident(&a.name),
        None => names.first()?.clone(),
    };
    let lone = calls.len() == 1;
    let mut own = Vec::new();
    for (call, name) in calls.iter().zip(&names) {
        if super::populate::RECORDS.contains(&name.as_str()) {
            return None;
        }
        let types = pipeline::typed_on(call, before, catalog.release).ok()?;
        let ty = types.get(&(call as *const Expr)).copied();
        match ty.and_then(record_fields) {
            Some(fields) if fields.is_empty() => return None,
            Some(fields) => own.extend(fields.into_iter().map(|(n, t)| (n, Some(t)))),
            None => {
                let column = match name.as_str() {
                    "json_array_elements"
                    | "json_array_elements_text"
                    | "jsonb_array_elements"
                    | "jsonb_array_elements_text" => "value".to_string(),
                    _ if lone => by.clone(),
                    _ => name.clone(),
                };
                own.push((column, ty.map(super::typed::unmodified)));
            }
        }
    }
    if ordinality {
        own.push(("ordinality".into(), Some(crate::catalog::ColumnType::Int8)));
    }
    renamed_columns(by, own, &alias)
}

/// The fields of a record type, each with its type.
fn record_fields(
    ty: crate::catalog::ColumnType,
) -> Option<Vec<(String, crate::catalog::ColumnType)>> {
    let crate::catalog::ColumnType::Composed(r) = ty else {
        return None;
    };
    match r.def() {
        crate::composed::Composed::Record { fields, .. } => {
            Some(fields.iter().map(|f| (f.name.clone(), f.ty)).collect())
        }
        _ => None,
    }
}

/// A query's columns' names, as `names_of` gives them, a VALUES list's `column1` on.
fn column_names(q: &Query, renames: &[String]) -> Option<Vec<String>> {
    match q.body.as_ref() {
        SetExpr::Values(v) => Some(
            (1..=v.rows.first().map_or(0, |r| r.len()))
                .map(|i| renames.get(i - 1).cloned().unwrap_or_else(|| format!("column{i}")))
                .collect(),
        ),
        _ => names_of(q, renames),
    }
}

/// The columns of a query's WITH queries, each typed over those before it; none for one not typed
/// so, or of a WITH RECURSIVE.
fn with_columns(q: &Query, catalog: &Catalog, with: &Withs) -> Option<Withs> {
    with_columns_of(q.with.as_ref(), catalog, with)
}

/// The columns of a WITH's queries, as `with_columns` gives them.
fn with_columns_of(
    w: Option<&sqlparser::ast::With>,
    catalog: &Catalog,
    with: &Withs,
) -> Option<Withs> {
    match w {
        Some(w) => ctes_columns(&w.cte_tables, w.recursive, catalog, with),
        None => Some(Vec::new()),
    }
}

/// The columns of WITH queries, as `with_columns` gives them, none typed of a WITH RECURSIVE's.
fn ctes_columns(
    ctes: &[sqlparser::ast::Cte],
    recursive: bool,
    catalog: &Catalog,
    with: &Withs,
) -> Option<Withs> {
    let mut out: Withs = Vec::new();
    for c in ctes {
        let mut seen = with.clone();
        seen.extend(out.iter().cloned());
        let renames: Vec<String> = c.alias.columns.iter().map(|x| ident(&x.name)).collect();
        let typed = (!recursive)
            .then(|| {
                let names = column_names(&c.query, &renames)?;
                let types = body_types(&c.query.body, catalog, &seen)?;
                (names.len() == types.len()).then(|| names.into_iter().zip(types).collect())
            })
            .flatten();
        out.push((ident(&c.alias.name), typed));
    }
    Some(out)
}

/// A query body's columns' types: a SELECT's or a VALUES list's, a set operation's the common type
/// of its arms'.
fn body_types(
    body: &SetExpr,
    catalog: &Catalog,
    with: &Withs,
) -> Option<Vec<Option<crate::catalog::ColumnType>>> {
    body_types_over(body, catalog, with, &[])
}

/// A query body's columns' types as `body_types` gives them, the columns of a query around it
/// (`outer`) read as a LATERAL subquery reads them.
fn body_types_over(
    body: &SetExpr,
    catalog: &Catalog,
    with: &Withs,
    outer: &[FromColumn],
) -> Option<Vec<Option<crate::catalog::ColumnType>>> {
    match body {
        SetExpr::Select(s) => select_types_over(s, catalog, Some(with), outer),
        SetExpr::Values(v) => values_types_over(v, catalog.release, outer),
        SetExpr::Query(q) => {
            let mut inner = with.clone();
            inner.extend(with_columns(q, catalog, with)?);
            body_types_over(&q.body, catalog, &inner, outer)
        }
        SetExpr::SetOperation { left, right, .. } => {
            // A run of UNION ALL typed arm by arm, left to right, as 18.6 types its left-deep tree.
            let mut arms = Vec::new();
            match is_union_all(body) {
                true => union_all_arms(body, &mut arms),
                false => arms.extend([left.as_ref(), right.as_ref()]),
            }
            let mut arms = arms.into_iter();
            let mut l = body_types_over(arms.next()?, catalog, with, outer)?;
            for a in arms {
                let r = body_types_over(a, catalog, with, outer)?;
                if l.len() != r.len() {
                    return None;
                }
                l = l
                    .iter()
                    .zip(&r)
                    .map(|(a, b)| match (a, b) {
                        (None, None) => Some(None),
                        _ => super::typed::common_type(&[*a, *b], "UNION").ok().map(Some),
                    })
                    .collect::<Option<Vec<_>>>()?;
            }
            Some(l)
        }
        _ => None,
    }
}

/// Whether a body is a UNION ALL.
fn is_union_all(body: &SetExpr) -> bool {
    matches!(
        body,
        SetExpr::SetOperation {
            op: sqlparser::ast::SetOperator::Union,
            set_quantifier: sqlparser::ast::SetQuantifier::All,
            ..
        }
    )
}

/// The arms of a run of UNION ALL, in order, an arm being anything but another UNION ALL.
fn union_all_arms<'a>(body: &'a SetExpr, out: &mut Vec<&'a SetExpr>) {
    match body {
        SetExpr::SetOperation { left, right, .. } if is_union_all(body) => {
            union_all_arms(left, out);
            union_all_arms(right, out);
        }
        b => out.push(b),
    }
}

/// Whether each arm of a set operation, read alone, gives its columns the types the operation
/// gives them: only then are its arms read as subqueries of their own, each leaving its outputs.
/// Each arm's columns are typed over the file's tables its FROM names, a literal of no type taking
/// the operation's; an arm over anything else is not known so.
fn arms_typed_alike(sub: &Query, catalog: &Catalog) -> bool {
    use crate::catalog::ColumnType;
    let arm_types = |s: &Select| select_types(s, catalog, None);
    let mut body = sub.body.as_ref().clone();
    let mut selects = Vec::new();
    selects_of(&mut body, &mut selects);
    let Some(arms) = selects
        .iter()
        .map(|s| arm_types(s))
        .collect::<Option<Vec<_>>>()
    else {
        return false;
    };
    let width = arms.first().map_or(0, Vec::len);
    if arms.iter().any(|a| a.len() != width) {
        return false;
    }
    (0..width).all(|c| {
        let column: Vec<Option<ColumnType>> = arms.iter().map(|a| a[c]).collect();
        match super::typed::common_type(&column, "UNION") {
            Ok(whole) => {
                let whole = super::typed::unmodified(whole);
                column.iter().all(|t| t.is_none_or(|t| t == whole))
            }
            Err(_) => false,
        }
    })
}

/// The columns of a set operation's body some arm types otherwise than the operation types them:
/// each arm typed over what its FROMs name, the WITH queries of the query reading it (`around`)
/// among them, as `select_types` types it. None is known where an arm is not typed so.
pub(super) fn columns_typed_apart(
    body: &SetExpr,
    catalog: &Catalog,
    around: Option<&sqlparser::ast::With>,
) -> Vec<bool> {
    use crate::catalog::ColumnType;
    fn arms(body: &SetExpr, catalog: &Catalog, with: &Withs, out: &mut Vec<Option<Vec<Option<ColumnType>>>>) {
        match body {
            SetExpr::Select(s) => out.push(select_types(s, catalog, Some(with))),
            SetExpr::Values(v) => out.push(values_types(v, catalog.release)),
            SetExpr::Query(q) => match with_columns(q, catalog, with) {
                Some(own) => {
                    let mut inner = with.clone();
                    inner.extend(own);
                    arms(&q.body, catalog, &inner, out)
                }
                None => out.push(None),
            },
            SetExpr::SetOperation { left, right, .. } => {
                arms(left, catalog, with, out);
                arms(right, catalog, with, out);
            }
            _ => out.push(None),
        }
    }
    let Some(with) = with_columns_of(around, catalog, &Vec::new()) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    arms(body, catalog, &with, &mut found);
    let Some(typed) = found.into_iter().collect::<Option<Vec<_>>>() else {
        return Vec::new();
    };
    let width = typed.first().map_or(0, Vec::len);
    if typed.iter().any(|a| a.len() != width) {
        return Vec::new();
    }
    (0..width)
        .map(|c| {
            let column: Vec<Option<ColumnType>> = typed.iter().map(|a| a[c]).collect();
            match super::typed::common_type(&column, "UNION") {
                Ok(whole) => {
                    let whole = super::typed::unmodified(whole);
                    column.iter().any(|t| t.is_some_and(|t| t != whole))
                }
                Err(_) => false,
            }
        })
        .collect()
}

/// A VALUES list's columns' types, each its rows' common type; none where a row's value is not
/// typed alone.
fn values_types(
    v: &sqlparser::ast::Values,
    release: u8,
) -> Option<Vec<Option<crate::catalog::ColumnType>>> {
    values_types_over(v, release, &[])
}

/// A VALUES list's columns' types as `values_types` gives them, each value typed over the columns
/// of a query around it (`outer`), as a LATERAL VALUES list reads them.
fn values_types_over(
    v: &sqlparser::ast::Values,
    release: u8,
    outer: &[FromColumn],
) -> Option<Vec<Option<crate::catalog::ColumnType>>> {
    let width = v.rows.first()?.len();
    (0..width)
        .map(|c| {
            let column = v
                .rows
                .iter()
                .map(|r| {
                    let e = r.get(c)?;
                    let types = pipeline::typed_on(e, outer, release).ok()?;
                    match types.get(&(e as *const Expr)) {
                        Some(t) => Some(Some(super::typed::unmodified(*t))),
                        None if pipeline::quoted(e)
                            || matches!(e, Expr::Value(v) if v.value == Value::Null) =>
                        {
                            Some(None)
                        }
                        None => None,
                    }
                })
                .collect::<Option<Vec<_>>>()?;
            match column.iter().all(Option::is_none) {
                true => Some(None),
                false => super::typed::common_type(&column, "VALUES").ok().map(Some),
            }
        })
        .collect()
}

/// The name each item of a SELECT gives its column; none for a star or a row's expansion.
fn own_names(s: &Select) -> Vec<Option<String>> {
    s.projection
        .iter()
        .map(|i| match i {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. }
                if super::image::expanded(e).is_some() =>
            {
                None
            }
            SelectItem::UnnamedExpr(e) => Some(pipeline::default_name(e)),
            SelectItem::ExprWithAlias { alias, .. } => Some(ident(alias)),
            _ => None,
        })
        .collect()
}

/// Whether a set operation is UNION ALLs alone, its arms SELECTs.
fn union_all(b: &SetExpr) -> bool {
    match b {
        SetExpr::Select(_) => true,
        SetExpr::SetOperation {
            op: SetOperator::Union,
            set_quantifier: SetQuantifier::All,
            left,
            right,
        } => union_all(left) && union_all(right),
        _ => false,
    }
}

/// The columns a SELECT reads through the refusal of a server's own: pg_settings' values by the
/// names pg_settings goes by (`settings_of`), and the columns only a server could fill of one
/// table of pg_catalog's it reads alone (`servers_starred`); and the WITH queries its FROM may
/// name, whose columns its calls read.
struct Through<'t> {
    settings: &'t [String],
    servers: &'t [String],
    with: &'t Withs,
}

/// Each item of one SELECT nothing reads, and that its query may leave unmade, so written.
fn unmade_items(
    s: &mut Select,
    names: &[Option<String>],
    sorted: &[Expr],
    read: &dyn Fn(usize, &str) -> bool,
    release: u8,
    through: &Through,
    values_only: bool,
) {
    // A value column of pg_settings is read through its refusal: computed, though written alone,
    // where pg_settings is read alone, or named by the name it goes by in a join; so is a column
    // only a server could fill of a table of pg_catalog's read alone.
    let value = |e: &Expr| match pipeline::column_of(e) {
        Some((q, c)) if super::settings::VALUES.contains(&c.as_str()) => through
            .settings
            .iter()
            .any(|s| s.is_empty() || q.as_deref().map(pipeline::unmarked) == Some(s.as_str())),
        Some((_, c)) => through.servers.contains(&c),
        _ => false,
    };
    if matches!(s.distinct, Some(Distinct::Distinct)) {
        return;
    }
    if names.len() != s.projection.len()
        || names.iter().any(Option::is_none)
        || s.projection.iter().any(|i| {
            matches!(
                i,
                SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(..)
            )
        })
    {
        return;
    }
    let mut keyed: Vec<&Expr> = sorted.iter().collect();
    if let GroupByExpr::Expressions(g, _) = &s.group_by {
        keyed.extend(g);
    }
    if let Some(Distinct::On(keys)) = &s.distinct {
        keyed.extend(keys);
    }
    // A column it holds as it is, of a subquery of its FROM that computes it, is left unmade too,
    // so that nothing reads that one's.
    let mut computed: HashSet<String> = HashSet::new();
    for t in &s.from {
        for f in std::iter::once(&t.relation).chain(t.joins.iter().map(|j| &j.relation)) {
            let TableFactor::Derived {
                subquery, alias, ..
            } = f
            else {
                continue;
            };
            let SetExpr::Select(below) = subquery.body.as_ref() else {
                continue;
            };
            let columns: Vec<String> = alias
                .iter()
                .flat_map(|a| &a.columns)
                .map(|c| ident(&c.name))
                .collect();
            for (k, (item, own)) in below.projection.iter().zip(own_names(below)).enumerate() {
                if let SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } = item
                {
                    if !read_as_written(e) {
                        computed.extend(columns.get(k).cloned().or(own));
                    }
                }
            }
        }
    }
    // A call of a shared name is volatile as the function its arguments' types choose is.
    let from = super::own::chosen_against(|c| from_columns(s, c, through.with)).unwrap_or_default();
    let mut unmade = Vec::new();
    for (i, item) in s.projection.iter().enumerate() {
        let e = match item {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => e,
            _ => continue,
        };
        let own = names[i].clone().unwrap_or_default();
        let by_it = |k: &&Expr| {
            *k == e
                || matches!(k, Expr::Value(v) if matches!(&v.value, Value::Number(n, _) if n.parse::<usize>().ok() == Some(i + 1)))
                || matches!(k, Expr::Identifier(x) if ident(x) == own)
        };
        if unmade_already(e)
            || read_as_written(e)
                && !column_of(e).is_some_and(|c| computed.contains(&c))
                && !value(e)
            || values_only && !value(e)
            || read(i, &own)
            || keyed.iter().any(by_it)
            || pipeline::holds_set(e)
            || reads_unfiltered_arguments(e)
            || reaches_volatile(e, release, &from, true)
        {
            continue;
        }
        unmade.push((i, own));
    }
    for (i, own) in unmade {
        let item = std::mem::replace(
            &mut s.projection[i],
            SelectItem::UnnamedExpr(Expr::Value(Value::Null.into())),
        );
        let mut e = match item {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => e,
            _ => unreachable!("an item of an expression"),
        };
        let _ = VisitMut::visit(&mut e, &mut NeverFolded { depth: 0 });
        s.projection[i] = SelectItem::ExprWithAlias {
            expr: unmade_of(e),
            alias: Ident::with_quote('"', own),
        };
    }
}

/// Whether an expression calls what reads an argument it computes that an aggregate's FILTER cannot
/// keep from being read: a window not an aggregate's, or an ordered-set aggregate's direct one.
fn reads_unfiltered_arguments(e: &Expr) -> bool {
    sqlparser::ast::visit_expressions(e, |x| match x {
        Expr::Function(f)
            if (f.over.is_some() && !pipeline::is_aggregate(&pipeline::function_name(f))
                || !f.within_group.is_empty())
                && pipeline::parts_of(x).into_iter().any(|a| !read_as_written(a)) =>
        {
            ControlFlow::Break(())
        }
        _ => ControlFlow::Continue(()),
    })
    .is_break()
}

/// Each aggregate an expression calls as its query's own, written to fold no row.
struct NeverFolded {
    depth: usize,
}

impl VisitorMut for NeverFolded {
    type Break = ();

    fn pre_visit_query(&mut self, _q: &mut Query) -> ControlFlow<()> {
        self.depth += 1;
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, _q: &mut Query) -> ControlFlow<()> {
        self.depth -= 1;
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
        if let Expr::Function(f) = e {
            if self.depth == 0
                && (pipeline::is_aggregate(&pipeline::function_name(f))
                    || !f.within_group.is_empty())
            {
                f.filter = Some(Box::new(Expr::Value(Value::Boolean(false).into())));
            }
        }
        ControlFlow::Continue(())
    }
}

/// An expression written to be left unmade: `CASE WHEN false THEN e END`.
fn unmade_of(e: Expr) -> Expr {
    Expr::Case {
        case_token: sqlparser::ast::helpers::attached_token::AttachedToken::empty(),
        end_token: sqlparser::ast::helpers::attached_token::AttachedToken::empty(),
        operand: None,
        conditions: vec![CaseWhen {
            condition: Expr::Value(Value::Boolean(false).into()),
            result: e,
        }],
        else_result: None,
    }
}

/// The name of the column an expression is, parentheses passed over.
fn column_of(e: &Expr) -> Option<String> {
    match e {
        Expr::Nested(x) => column_of(x),
        Expr::Identifier(i) => Some(ident(i)),
        Expr::CompoundIdentifier(parts) => parts.last().map(ident),
        _ => None,
    }
}

/// Whether an expression is a column or a literal, which computes nothing: held as it is.
pub(super) fn read_as_written(e: &Expr) -> bool {
    match e {
        Expr::Nested(x) => read_as_written(x),
        Expr::Identifier(_) | Expr::CompoundIdentifier(_) | Expr::Value(_) => true,
        _ => false,
    }
}

/// Whether an expression is one written to be left unmade, which nothing reads inside.
fn unmade_already(e: &Expr) -> bool {
    matches!(e, Expr::Case { operand: None, conditions, else_result: None, .. }
        if conditions.len() == 1 && pipeline::written_truth(&conditions[0].condition) == Some(false))
}

/// Whether an expression calls what may be volatile.
pub(super) fn calls_volatile(e: &Expr, release: u8) -> bool {
    reaches_volatile(e, release, &[], true)
}

/// Whether a query calls what may be volatile anywhere, the WITH queries `with` gives among what
/// its FROMs may name.
fn volatile(q: &Query, release: u8, with: &Withs) -> bool {
    reaches_volatile_within(q, release, &[], with, true)
}

/// Whether a WITH query calls what may be volatile anywhere, or, where `drawn`, draws, the WITH
/// queries before it (`before`) among what its FROMs may name.
pub(in crate::read) fn cte_reaches_volatile(
    q: &Query,
    release: u8,
    before: &[sqlparser::ast::Cte],
    drawn: bool,
) -> bool {
    let with = super::own::chosen_against(|c| ctes_columns(before, false, c, &Vec::new()))
        .flatten()
        .unwrap_or_default();
    reaches_volatile_within(q, release, &[], &with, drawn)
}

/// A column a FROM gives: the name of the relation it is read by, its own name, and its type.
type FromColumn = (Option<String>, String, Option<crate::catalog::ColumnType>);

/// The columns a SELECT's FROM gives, each relation's as `factor_columns_after` reads it after
/// those before it, the WITH queries `with` gives among what it names; none of a relation not read
/// so.
fn from_columns(s: &Select, catalog: &Catalog, with: &Withs) -> Vec<FromColumn> {
    let mut out = Vec::new();
    for t in &s.from {
        for f in std::iter::once(&t.relation).chain(t.joins.iter().map(|j| &j.relation)) {
            if let Some(columns) = factor_columns_after(f, catalog, Some(with), &out) {
                out.extend(columns);
            }
        }
    }
    out
}

/// Whether what a visit reaches calls what may be volatile, or, where `drawn`, draws: a call of a
/// shared name by the function its arguments' types choose, each typed over `columns` and those of
/// the FROMs around it, wherever in their queries it stands, the WITH queries' among them
/// (`own::call_may_be_volatile`).
pub(in crate::read) fn reaches_volatile<V: Visit>(
    v: &V,
    release: u8,
    columns: &[FromColumn],
    drawn: bool,
) -> bool {
    reaches_volatile_within(v, release, columns, &Vec::new(), drawn)
}

/// `reaches_volatile`, the WITH queries `with` gives among what its FROMs may name.
fn reaches_volatile_within<V: Visit>(
    v: &V,
    release: u8,
    columns: &[FromColumn],
    with: &Withs,
    drawn: bool,
) -> bool {
    struct Reaching {
        release: u8,
        columns: Vec<FromColumn>,
        marks: Vec<usize>,
        /// The WITH queries of the queries around, and where each query's own begin.
        with: Withs,
        with_marks: Vec<usize>,
        /// The SELECT each query around is, whose FROM's columns it put in place for every clause
        /// of the query.
        placed: Vec<Option<*const Select>>,
        drawn: bool,
    }
    impl Visitor for Reaching {
        type Break = ();
        fn pre_visit_query(&mut self, q: &Query) -> ControlFlow<()> {
            self.with_marks.push(self.with.len());
            let around = &self.with;
            if let Some(Some(own)) = super::own::chosen_against(|c| with_columns(q, c, around)) {
                self.with.extend(own);
            }
            self.marks.push(self.columns.len());
            let placed = match q.body.as_ref() {
                SetExpr::Select(s) => {
                    let with = &self.with;
                    if let Some(more) = super::own::chosen_against(|c| from_columns(s, c, with)) {
                        self.columns.extend(more);
                    }
                    Some(&**s as *const Select)
                }
                _ => None,
            };
            self.placed.push(placed);
            ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _q: &Query) -> ControlFlow<()> {
            self.placed.pop();
            if let Some(m) = self.marks.pop() {
                self.columns.truncate(m);
            }
            if let Some(m) = self.with_marks.pop() {
                self.with.truncate(m);
            }
            ControlFlow::Continue(())
        }
        fn pre_visit_select(&mut self, s: &Select) -> ControlFlow<()> {
            self.marks.push(self.columns.len());
            if self.placed.last() == Some(&Some(s as *const Select)) {
                return ControlFlow::Continue(());
            }
            let with = &self.with;
            if let Some(more) = super::own::chosen_against(|c| from_columns(s, c, with)) {
                self.columns.extend(more);
            }
            ControlFlow::Continue(())
        }
        fn post_visit_select(&mut self, _s: &Select) -> ControlFlow<()> {
            if let Some(m) = self.marks.pop() {
                self.columns.truncate(m);
            }
            ControlFlow::Continue(())
        }
        fn pre_visit_expr(&mut self, x: &Expr) -> ControlFlow<()> {
            match x {
                Expr::Function(f)
                    if super::own::call_may_be_volatile(f, self.release, &self.columns)
                        || self.drawn && pipeline::draws(x) =>
                {
                    ControlFlow::Break(())
                }
                _ => ControlFlow::Continue(()),
            }
        }
    }
    let mut r = Reaching {
        release,
        columns: columns.to_vec(),
        marks: Vec::new(),
        with: with.clone(),
        with_marks: Vec::new(),
        placed: Vec::new(),
        drawn,
    };
    v.visit(&mut r).is_break()
}

/// What a query can read of the relations its FROMs name, as its words say it: each name written
/// alone; each written after a relation's name; each relation read whole or by a star; whether a
/// star of no relation or a NATURAL join stands in it; and each relation a FROM names, with the
/// alias it goes by there and the names that alias gives its columns. Nothing inside an expression
/// left unmade is read. For a NATURAL join, the columns each relation of its FROMs may give: each
/// table's by its name, each subquery's and each WITH query's by their own names, none known of
/// any other.
#[derive(Default)]
struct Reads {
    bare: HashSet<String>,
    qualified: HashMap<String, HashSet<String>>,
    whole: HashSet<String>,
    star: bool,
    natural: bool,
    factors: HashMap<String, Vec<(String, Vec<String>)>>,
    skipping: Option<*const Expr>,
    tables: Vec<String>,
    derived: Vec<Option<Vec<String>>>,
    ctes: HashMap<String, Option<Vec<String>>>,
    opaque: bool,
}

impl Reads {
    fn of(q: &Query) -> Reads {
        let mut r = Reads::default();
        let _ = Visit::visit(q, &mut r);
        r
    }

    fn name(&mut self, n: &ObjectName) {
        if let Some(last) = n.0.last().and_then(|p| p.as_ident()) {
            self.whole.insert(ident(last));
        }
    }

    /// The names a NATURAL join among its FROMs may meet: every column of every relation they
    /// name, none where it holds no NATURAL join; nothing known where a relation's are not.
    fn natural_names(&self, catalog: &Catalog) -> Option<HashSet<String>> {
        let mut out = HashSet::new();
        if !self.natural {
            return Some(out);
        }
        if self.opaque {
            return None;
        }
        for t in &self.tables {
            if let Some(c) = self.ctes.get(t).filter(|_| !t.contains('.')) {
                out.extend(c.clone()?);
            } else if let Some(table) = catalog.table_named(t) {
                out.extend(table.own_columns().iter().map(|c| c.name.clone()));
            } else if let Some(v) = catalog.view(t) {
                out.extend(v.columns.iter().cloned());
            } else {
                return None;
            }
        }
        for d in &self.derived {
            out.extend(d.clone()?);
        }
        Some(out)
    }
}

/// The names a query's columns go by: its first SELECT's, renamed first by `renames`; none known
/// where it returns a star.
pub(super) fn names_of(q: &Query, renames: &[String]) -> Option<Vec<String>> {
    let mut body = q.body.as_ref();
    while let SetExpr::SetOperation { left, .. } = body {
        body = left;
    }
    let own = match body {
        SetExpr::Select(s) => own_names(s).into_iter().collect::<Option<Vec<_>>>()?,
        SetExpr::Query(q) => names_of(q, &[])?,
        _ => return None,
    };
    Some(
        own.into_iter()
            .enumerate()
            .map(|(i, n)| renames.get(i).cloned().unwrap_or(n))
            .collect(),
    )
}

impl Visitor for Reads {
    type Break = ();

    fn pre_visit_query(&mut self, q: &Query) -> ControlFlow<()> {
        if self.skipping.is_some() {
            return ControlFlow::Continue(());
        }
        fn selects<'s>(b: &'s SetExpr, out: &mut Vec<&'s Select>) {
            match b {
                SetExpr::Select(s) => out.push(s),
                SetExpr::SetOperation { left, right, .. } => {
                    selects(left, out);
                    selects(right, out);
                }
                _ => {}
            }
        }
        for cte in q.with.iter().flat_map(|w| &w.cte_tables) {
            let renames: Vec<String> = cte.alias.columns.iter().map(|c| ident(&c.name)).collect();
            self.ctes
                .insert(ident(&cte.alias.name), names_of(&cte.query, &renames));
        }
        let mut found = Vec::new();
        selects(&q.body, &mut found);
        for s in found {
            for item in &s.projection {
                match item {
                    SelectItem::Wildcard(_) => self.star = true,
                    SelectItem::QualifiedWildcard(
                        SelectItemQualifiedWildcardKind::ObjectName(n),
                        _,
                    ) => self.name(n),
                    SelectItem::QualifiedWildcard(..) => self.star = true,
                    _ => {}
                }
            }
            for j in s.from.iter().flat_map(|t| &t.joins) {
                let constraint = match &j.join_operator {
                    JoinOperator::Join(c)
                    | JoinOperator::Inner(c)
                    | JoinOperator::Left(c)
                    | JoinOperator::LeftOuter(c)
                    | JoinOperator::Right(c)
                    | JoinOperator::RightOuter(c)
                    | JoinOperator::FullOuter(c) => Some(c),
                    _ => None,
                };
                match constraint {
                    Some(JoinConstraint::Natural) => self.natural = true,
                    Some(JoinConstraint::Using(names)) => {
                        self.bare.extend(super::spelled::using_list(names).0);
                    }
                    _ => {}
                }
            }
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_table_factor(&mut self, t: &TableFactor) -> ControlFlow<()> {
        if self.skipping.is_some() {
            return ControlFlow::Continue(());
        }
        match t {
            TableFactor::Table { name, args, .. } if args.is_none() => {
                self.tables.push(crate::catalog::object_name(name));
            }
            TableFactor::Derived {
                subquery, alias, ..
            } => {
                let renames: Vec<String> = alias
                    .iter()
                    .flat_map(|a| &a.columns)
                    .map(|c| ident(&c.name))
                    .collect();
                self.derived.push(names_of(subquery, &renames));
            }
            TableFactor::NestedJoin { .. } => {}
            _ => self.opaque = true,
        }
        if let TableFactor::Table { name, alias, .. } = t {
            if let Some(last) = name.0.last().and_then(|p| p.as_ident()) {
                let named = ident(last);
                let (by, columns) = match alias {
                    Some(a) => (
                        ident(&a.name),
                        a.columns.iter().map(|c| ident(&c.name)).collect(),
                    ),
                    None => (named.clone(), Vec::new()),
                };
                self.factors.entry(named).or_default().push((by, columns));
            }
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, e: &Expr) -> ControlFlow<()> {
        if self.skipping.is_some() {
            return ControlFlow::Continue(());
        }
        if unmade_already(e) {
            self.skipping = Some(e as *const Expr);
            return ControlFlow::Continue(());
        }
        match e {
            Expr::Identifier(i) => {
                self.bare.insert(ident(i));
                self.whole.insert(ident(i));
            }
            Expr::CompoundIdentifier(parts) => {
                for p in parts.iter().skip(1) {
                    self.bare.insert(ident(p));
                }
                for w in parts.windows(2) {
                    self.qualified
                        .entry(ident(&w[0]))
                        .or_default()
                        .insert(ident(&w[1]));
                }
            }
            Expr::Wildcard(_) => self.star = true,
            Expr::QualifiedWildcard(n, _) => self.name(n),
            Expr::Function(f) => {
                if let FunctionArguments::List(l) = &f.args {
                    for a in &l.args {
                        let (sqlparser::ast::FunctionArg::Unnamed(x)
                        | sqlparser::ast::FunctionArg::Named { arg: x, .. }
                        | sqlparser::ast::FunctionArg::ExprNamed { arg: x, .. }) = a;
                        if let FunctionArgExpr::QualifiedWildcard(n) = x {
                            self.name(n);
                        }
                    }
                }
            }
            _ => {}
        }
        ControlFlow::Continue(())
    }

    fn post_visit_expr(&mut self, e: &Expr) -> ControlFlow<()> {
        if self.skipping == Some(e as *const Expr) {
            self.skipping = None;
        }
        ControlFlow::Continue(())
    }
}
