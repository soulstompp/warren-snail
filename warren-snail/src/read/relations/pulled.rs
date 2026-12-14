//! A derived table, a plain SELECT, read as part of the query around it, as PostgreSQL's planner
//! pulls a simple subquery up wherever it stands in a FROM (is_simple_subquery): the derived
//! table's FROM and WHERE taken into the query, and each of its columns the query reads written
//! as the expression that makes it, carrying the collation it was made with.

use crate::catalog::{ident, Catalog};
use crate::read::sqljson::made::QUERY;
use sqlparser::ast::{
    AccessExpr, Expr, GroupByExpr, Ident, Query, SelectItem, SetExpr, TableFactor, Value, VisitMut,
    VisitorMut,
};
use std::ops::ControlFlow;

/// Takes a derived table up into `query` while it is one 18.6 takes up, each in turn.
pub(super) fn into_lateral(query: &mut Query, catalog: &Catalog, visible: &[String]) {
    let _ = query.visit(&mut Listed);
    up(query, catalog, visible);
}

/// Takes a derived table up into `query` while it is one 18.6 takes up, at any level of the statement.
pub(super) fn up(query: &mut Query, catalog: &Catalog, visible: &[String]) {
    while let Some(taken) = taken_up(query, catalog, visible) {
        *query = taken;
    }
}

/// A VALUES list inside a LATERAL that reads a column, read as its rows' SELECTs met by UNION ALL,
/// the first naming its columns as VALUES names them, so each row reads the row before it.
struct Listed;

impl VisitorMut for Listed {
    type Break = ();

    fn post_visit_query(&mut self, q: &mut Query) -> ControlFlow<()> {
        let SetExpr::Values(v) = q.body.as_ref() else {
            return ControlFlow::Continue(());
        };
        let n = v.rows.first().map_or(0, |r| r.content.len());
        let reads = v.rows.iter().flat_map(|r| &r.content).any(|e| {
            sqlparser::ast::visit_expressions(e, |x| match x {
                Expr::Identifier(_) | Expr::CompoundIdentifier(_) => ControlFlow::Break(()),
                _ => ControlFlow::Continue(()),
            })
            .is_break()
        });
        if !reads || n == 0 || v.explicit_row || v.rows.iter().any(|r| r.content.len() != n) {
            return ControlFlow::Continue(());
        }
        let arms: Vec<String> = v
            .rows
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let items: Vec<String> = r
                    .content
                    .iter()
                    .enumerate()
                    .map(|(c, e)| match i {
                        0 => format!("{e} AS column{}", c + 1),
                        _ => e.to_string(),
                    })
                    .collect();
                format!("SELECT {}", items.join(", "))
            })
            .collect();
        let sql = arms.join(" UNION ALL ");
        if let Ok(parsed) = super::super::image::parse_sql(&sql) {
            if let [sqlparser::ast::Statement::Query(arms)] = parsed.as_slice() {
                q.body = arms.body.clone();
            }
        }
        ControlFlow::Continue(())
    }
}

/// Whether a SELECT is plain: one 18.6 takes up into the query around it, its own expressions
/// folding no rows, making no set and calling nothing volatile, no star among its columns.
fn plain(q: &Query, release: u8) -> bool {
    let SetExpr::Select(s) = q.body.as_ref() else {
        return false;
    };
    q.with.is_none()
        && q.order_by.is_none()
        && q.limit_clause.is_none()
        && q.fetch.is_none()
        && q.locks.is_empty()
        && q.for_clause.is_none()
        && q.settings.is_none()
        && q.format_clause.is_none()
        && q.pipe_operators.is_empty()
        && s.distinct.is_none()
        && s.top.is_none()
        && s.exclude.is_none()
        && s.into.is_none()
        && s.lateral_views.is_empty()
        && s.prewhere.is_none()
        && s.connect_by.is_empty()
        && matches!(&s.group_by, GroupByExpr::Expressions(e, m) if e.is_empty() && m.is_empty())
        && s.cluster_by.is_empty()
        && s.distribute_by.is_empty()
        && s.sort_by.is_empty()
        && s.having.is_none()
        && s.named_window.is_empty()
        && s.qualify.is_none()
        && s.projection.iter().all(|i| match i {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                !crate::read::pipeline::folds_or_makes_sets(e) && !untyped(e)
            }
            _ => false,
        })
        && !super::may_draw(q, release)
}

/// Whether a column is a literal or NULL with no type of its own, which a derived table types as
/// text and the query around it would not.
fn untyped(e: &Expr) -> bool {
    matches!(e, Expr::Value(v) if !matches!(v.value, sqlparser::ast::Value::Number(..) | sqlparser::ast::Value::Boolean(_)))
}

/// The names a FROM's relations go by, at every depth.
fn names_in(q: &Query) -> Vec<String> {
    struct Names(Vec<String>);
    impl sqlparser::ast::Visitor for Names {
        type Break = ();
        fn pre_visit_table_factor(&mut self, t: &TableFactor) -> ControlFlow<()> {
            if let TableFactor::Table { name, .. } | TableFactor::Function { name, .. } = t {
                if let Some(n) = name.0.last().and_then(|p| p.as_ident()) {
                    self.0.push(ident(n));
                }
            }
            let alias = match t {
                TableFactor::Table { alias, .. }
                | TableFactor::Function { alias, .. }
                | TableFactor::Derived { alias, .. }
                | TableFactor::NestedJoin { alias, .. }
                | TableFactor::UNNEST { alias, .. } => alias.as_ref(),
                _ => None,
            };
            if let Some(a) = alias {
                self.0.push(ident(&a.name));
            }
            ControlFlow::Continue(())
        }
    }
    let mut names = Names(Vec::new());
    let _ = sqlparser::ast::Visit::visit(q, &mut names);
    names.0
}

/// Each column of the derived table read where `query` reads it, by the expression that makes it.
struct Written<'a> {
    by: &'a str,
    columns: &'a [(Option<String>, Expr)],
    hidden: &'a [String],
    /// Whether other relations stand beside the derived table in the query's FROM.
    others: bool,
    /// The columns of the relations beside it, where each is known.
    beside: Option<&'a [String]>,
    /// The columns of the relations its own FROM reads, where each is known.
    within: Option<&'a [String]>,
    /// Whether a column written is any expression but a column's name.
    wide: bool,
    /// Whether the walk is inside the query it was handed.
    entered: bool,
    missed: bool,
    /// The field names of each composite's field read the walk is inside, set aside while it is,
    /// since a field's name is no column.
    fields: Vec<Vec<(usize, Expr)>>,
}

impl Written<'_> {
    fn column(&mut self, n: &str) -> Option<Expr> {
        let mut found = self.columns.iter().filter(|(c, _)| c.as_deref() == Some(n));
        match (found.next(), found.next()) {
            (Some((_, e)), None) => {
                self.wide |= !matches!(e, Expr::Identifier(_) | Expr::CompoundIdentifier(_));
                Some(super::super::collate::carry(e.clone()))
            }
            _ => None,
        }
    }

    /// Whether a star's relation is the derived table or one its FROM names.
    fn names(&self, n: &sqlparser::ast::ObjectName) -> bool {
        n.0.first()
            .and_then(|p| p.as_ident())
            .map(ident)
            .is_some_and(|q| q == self.by || self.hidden.contains(&q))
    }

    /// Whether a call takes such a star among its arguments.
    fn starred(&self, f: &sqlparser::ast::Function) -> bool {
        use sqlparser::ast::{FunctionArg, FunctionArgExpr, FunctionArguments};
        let FunctionArguments::List(l) = &f.args else {
            return false;
        };
        l.args.iter().any(|a| match a {
            FunctionArg::Unnamed(FunctionArgExpr::QualifiedWildcard(n))
            | FunctionArg::Named { arg: FunctionArgExpr::QualifiedWildcard(n), .. }
            | FunctionArg::ExprNamed { arg: FunctionArgExpr::QualifiedWildcard(n), .. } => {
                self.names(n)
            }
            _ => false,
        })
    }
}

impl VisitorMut for Written<'_> {
    type Break = ();

    fn pre_visit_query(&mut self, _: &mut Query) -> ControlFlow<()> {
        if !std::mem::replace(&mut self.entered, true) {
            return ControlFlow::Continue(());
        }
        self.missed = true;
        ControlFlow::Break(())
    }

    fn pre_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
        if let Expr::CompoundFieldAccess { access_chain, .. } = e {
            self.fields.push(fields_set_aside(access_chain));
        }
        ControlFlow::Continue(())
    }

    fn post_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
        if let Expr::CompoundFieldAccess { access_chain, .. } = e {
            for (i, x) in self.fields.pop().unwrap_or_default() {
                access_chain[i] = AccessExpr::Dot(x);
            }
        }
        let found = match e {
            // A name standing alone, beside other relations: the derived table's column where no
            // relation beside it has one so named, any other where its own FROM has none. Its own
            // name, read as its whole row, keeps it.
            Expr::Identifier(i) => {
                let n = ident(i);
                let mine = self.columns.iter().any(|(c, _)| c.as_deref() == Some(n.as_str()));
                match (self.others, mine) {
                    (false, _) => self.column(&n),
                    (true, true) if self.beside.is_some_and(|b| !b.contains(&n)) => self.column(&n),
                    (true, false)
                        if n != self.by && self.within.is_some_and(|w| !w.contains(&n)) =>
                    {
                        return ControlFlow::Continue(())
                    }
                    _ => None,
                }
            }
            Expr::CompoundIdentifier(parts) => match parts.as_slice() {
                [q, c] if ident(q) == self.by => self.column(&ident(c)),
                [q, ..] if ident(q) == self.by || self.hidden.contains(&ident(q)) => None,
                _ => return ControlFlow::Continue(()),
            },
            Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } => None,
            // Its star, or one of a relation inside it, read as a whole row, alone or an argument.
            Expr::QualifiedWildcard(n, _) if self.names(n) => None,
            Expr::Function(f) if self.starred(f) => None,
            _ => return ControlFlow::Continue(()),
        };
        match found {
            Some(x) => *e = x,
            None => {
                self.missed = true;
                return ControlFlow::Break(());
            }
        }
        ControlFlow::Continue(())
    }
}

/// The name a column written as `e` goes by where it names a column of the derived table, or a
/// cast of one: the column's, which writing it out would lose.
fn kept_name(e: &Expr, by: &str, columns: &[(Option<String>, Expr)]) -> Option<String> {
    match e {
        Expr::Cast { expr, .. } | Expr::Nested(expr) => kept_name(expr, by, columns),
        Expr::Identifier(i) => Some(ident(i)),
        Expr::CompoundIdentifier(p) if p.len() == 2 && ident(&p[0]) == by => Some(ident(&p[1])),
        _ => None,
    }
    .filter(|n| columns.iter().any(|(c, _)| c.as_deref() == Some(n.as_str())))
}

/// Where a derived table stands in a query's FROM: the relation of its `from`th item, or of that
/// item's `join`th join.
#[derive(Clone, Copy)]
struct Place {
    from: usize,
    join: Option<usize>,
}

/// A derived table 18.6 takes up, where it stands in `s`'s FROM: plain, read under a name, not
/// LATERAL, its alias giving no types; into a query that groups, no column of it holding a
/// subquery, whose columns 18.6 checks against the grouping before anything is taken up.
fn candidate(s: &sqlparser::ast::Select, release: u8, grouped: bool) -> Option<Place> {
    let fits = |t: &TableFactor| {
        matches!(t, TableFactor::Derived {
            lateral: false,
            subquery,
            alias: Some(alias),
            sample: None,
        } if !alias.columns.iter().any(|c| c.data_type.is_some())
            && plain(subquery, release)
            && !(grouped && items_hold_subqueries(subquery))
            && (alias.name.value != QUERY || one_column(subquery)))
    };
    s.from.iter().enumerate().find_map(|(from, item)| {
        if fits(&item.relation) {
            return Some(Place { from, join: None });
        }
        item.joins
            .iter()
            .position(|j| fits(&j.relation))
            .map(|j| Place { from, join: Some(j) })
    })
}

/// Whether a SELECT's columns hold a subquery.
fn items_hold_subqueries(q: &Query) -> bool {
    let SetExpr::Select(s) = q.body.as_ref() else {
        return false;
    };
    s.projection.iter().any(|i| match i {
        SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
            let mut found = Vec::new();
            crate::read::pipeline::subqueries_in(e, &mut found);
            !found.is_empty()
        }
        _ => false,
    })
}

/// Whether a SELECT gives one column: JSON_ARRAY's query is counted before it is taken up.
fn one_column(q: &Query) -> bool {
    matches!(q.body.as_ref(), SetExpr::Select(s) if s.projection.len() == 1)
}

/// The name a relation of a FROM is read by: its alias, else its own name's last part.
fn read_by(t: &TableFactor) -> Option<String> {
    match t {
        TableFactor::Table { alias: Some(a), .. } | TableFactor::Derived { alias: Some(a), .. } => {
            Some(ident(&a.name))
        }
        TableFactor::Table { name, .. } => name.0.last().and_then(|p| p.as_ident()).map(ident),
        _ => None,
    }
}

/// The columns of a relation a FROM reads, where they are known: a table's, the file's catalog
/// gives (a step's name, which `visible` holds, is none of them); a derived table's, its own
/// SELECT names, where it names each.
fn known(t: &TableFactor, catalog: &Catalog, visible: &[String]) -> Option<Vec<String>> {
    const SYSTEM: [&str; 6] = ["ctid", "tableoid", "xmin", "xmax", "cmin", "cmax"];
    match t {
        TableFactor::Table {
            name, args: None, ..
        } => {
            if let [p] = name.0.as_slice() {
                if visible.contains(&ident(p.as_ident()?)) {
                    return None;
                }
            }
            let table = catalog.table_named(&crate::catalog::object_name(name))?;
            Some(
                table
                    .columns
                    .iter()
                    .map(|c| c.name.clone())
                    .chain(SYSTEM.map(String::from))
                    .collect(),
            )
        }
        TableFactor::Derived {
            lateral: false,
            subquery,
            alias,
            ..
        } => {
            let SetExpr::Select(s) = subquery.body.as_ref() else {
                return None;
            };
            let named = alias.as_ref().map_or(&[][..], |a| &a.columns[..]);
            s.projection
                .iter()
                .enumerate()
                .map(|(i, item)| match (named.get(i), item) {
                    (Some(c), _) => Some(ident(&c.name)),
                    (None, SelectItem::ExprWithAlias { alias, .. }) => Some(ident(alias)),
                    (None, SelectItem::UnnamedExpr(Expr::Identifier(n))) => Some(ident(n)),
                    (None, SelectItem::UnnamedExpr(Expr::CompoundIdentifier(p))) => {
                        p.last().map(ident)
                    }
                    _ => None,
                })
                .collect()
        }
        _ => None,
    }
}

/// The columns of every relation among `ts`, where each is known.
fn all_known<'a>(
    ts: impl IntoIterator<Item = &'a TableFactor>,
    catalog: &Catalog,
    visible: &[String],
) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for t in ts {
        out.extend(known(t, catalog, visible)?);
    }
    Some(out)
}

/// Whether a query that groups reads every column outside its aggregates through what it groups
/// by, so that taking a derived table up leaves no refusal to name its columns otherwise than the
/// query as written does, which is where 18.6 checks the grouping: None of a query that does not
/// group, and false wherever it is not plain to see (a window, a subquery, a name no GROUP BY item
/// holds).
fn grouped_whole(query: &Query) -> Option<bool> {
    let SetExpr::Select(s) = query.body.as_ref() else {
        return None;
    };
    let GroupByExpr::Expressions(by, modifiers) = &s.group_by else {
        return Some(false);
    };
    let items: Vec<(Option<String>, &Expr)> = (s.projection.iter())
        .filter_map(|i| match i {
            SelectItem::UnnamedExpr(e) => Some((None, e)),
            SelectItem::ExprWithAlias { expr, alias } => Some((Some(ident(alias)), expr)),
            _ => None,
        })
        .collect();
    // An ordinal or an item's name, in GROUP BY or ORDER BY, is that item.
    let item_of = |e: &Expr| -> Option<&Expr> {
        match e {
            Expr::Value(v) => match &v.value {
                Value::Number(n, _) => items.get(n.parse::<usize>().ok()?.checked_sub(1)?),
                _ => None,
            },
            Expr::Identifier(i) => items.iter().find(|(a, _)| a.as_ref() == Some(&ident(i))),
            _ => None,
        }
        .map(|(_, e)| *e)
    };
    let mut read: Vec<Expr> = items.iter().map(|(_, e)| (*e).clone()).collect();
    read.extend(s.having.clone());
    if let Some(sqlparser::ast::OrderByKind::Expressions(order)) =
        query.order_by.as_ref().map(|o| &o.kind)
    {
        read.extend(order.iter().filter(|i| item_of(&i.expr).is_none()).map(|i| i.expr.clone()));
    }
    let folds = read.iter().any(crate::read::pipeline::folds_or_makes_sets);
    if by.is_empty() && modifiers.is_empty() && s.having.is_none() && !folds {
        return None;
    }
    if !modifiers.is_empty() {
        return Some(false);
    }
    // A name in GROUP BY is an input column's before an item's, which is not known here.
    if by.iter().any(|e| matches!(e, Expr::Identifier(_)) && item_of(e).is_some()) {
        return Some(false);
    }
    let held: Vec<String> = by.iter().map(|e| item_of(e).unwrap_or(e).to_string()).collect();
    // Each expression grouped by, and each aggregate, set aside; any name left is not plain.
    struct Aside<'a> {
        held: &'a [String],
        plain: bool,
    }
    impl VisitorMut for Aside<'_> {
        type Break = ();
        fn pre_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
            let aside = match &*e {
                Expr::Function(f) if f.over.is_some() => {
                    self.plain = false;
                    false
                }
                Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } => {
                    self.plain = false;
                    false
                }
                Expr::Function(_) => crate::read::pipeline::folds_or_makes_sets(e),
                other => self.held.contains(&other.to_string()),
            };
            if aside {
                *e = Expr::value(Value::Null);
            } else if matches!(e, Expr::Identifier(_) | Expr::CompoundIdentifier(_)) {
                self.plain = false;
            }
            ControlFlow::Continue(())
        }
    }
    let mut aside = Aside {
        held: &held,
        plain: true,
    };
    for e in &mut read {
        let _ = e.visit(&mut aside);
    }
    Some(aside.plain)
}

/// `query` with a derived table taken up, where 18.6 takes it up and every column of it the query
/// reads is one it names; None otherwise. Beside other relations and in joins, as 18.6's planner
/// pulls one up wherever it stands in the FROM: its FROM in its place, its WHERE the query's (an
/// inner or outer join's, where it is that join's second side); on a side a join may fill with
/// NULLs only where each column read is a column's name, so that a row filled with NULLs reads
/// NULL in each.
fn taken_up(query: &Query, catalog: &Catalog, visible: &[String]) -> Option<Query> {
    use sqlparser::ast::{JoinConstraint, JoinOperator};
    let release = catalog.release;
    let SetExpr::Select(s) = query.body.as_ref() else {
        return None;
    };
    let grouped = grouped_whole(query);
    if query.with.is_some() || !query.locks.is_empty() || grouped == Some(false) {
        return None;
    }
    let at = candidate(s, release, grouped.is_some())?;
    let item = &s.from[at.from];
    let factor = match at.join {
        None => &item.relation,
        Some(j) => &item.joins[j].relation,
    };
    let TableFactor::Derived {
        subquery,
        alias: Some(alias),
        ..
    } = factor
    else {
        return None;
    };
    let SetExpr::Select(inner) = subquery.body.as_ref() else {
        return None;
    };
    // The relations beside it: plain names or derived tables, none reading it laterally.
    let beside: Vec<&TableFactor> = s
        .from
        .iter()
        .flat_map(|f| std::iter::once(&f.relation).chain(f.joins.iter().map(|j| &j.relation)))
        .filter(|t| !std::ptr::eq(*t, factor))
        .collect();
    let others = !beside.is_empty();
    if beside.iter().any(|t| {
        !matches!(
            t,
            TableFactor::Table { args: None, .. } | TableFactor::Derived { lateral: false, .. }
        )
    }) {
        return None;
    }
    // Where its WHERE goes, and whether a join may fill its side with NULLs.
    let later_outer = |from: usize| {
        item.joins[from..].iter().any(|j| {
            matches!(
                j.join_operator,
                JoinOperator::Right(_) | JoinOperator::RightOuter(_) | JoinOperator::FullOuter(_)
            )
        })
    };
    let constrained = |c: &JoinConstraint| !matches!(c, JoinConstraint::Using(_) | JoinConstraint::Natural);
    if s.from.iter().flat_map(|f| &f.joins).any(|j| match &j.join_operator {
        JoinOperator::Join(c)
        | JoinOperator::Inner(c)
        | JoinOperator::Left(c)
        | JoinOperator::LeftOuter(c)
        | JoinOperator::Right(c)
        | JoinOperator::RightOuter(c)
        | JoinOperator::FullOuter(c)
        | JoinOperator::CrossJoin(c) => !constrained(c),
        _ => true,
    }) {
        return None;
    }
    // Whether its WHERE becomes its join's ON; whether its side may be filled with NULLs.
    let (on, nullable) = match at.join {
        None => (false, later_outer(0)),
        Some(j) => match &item.joins[j].join_operator {
            JoinOperator::Join(JoinConstraint::On(_)) | JoinOperator::Inner(JoinConstraint::On(_)) => {
                // An inner join's ON and the WHERE hold the same rows, unless a later join may fill
                // its side with NULLs.
                let nullable = later_outer(j + 1);
                (nullable, nullable)
            }
            JoinOperator::Left(JoinConstraint::On(_))
            | JoinOperator::LeftOuter(JoinConstraint::On(_)) => (true, true),
            JoinOperator::CrossJoin(JoinConstraint::None) => (false, later_outer(j + 1)),
            _ => return None,
        },
    };
    // A WHERE that stays the query's, on a side a later join may fill with NULLs, would hold its
    // rows back from that join.
    if nullable && !on && inner.selection.is_some() {
        return None;
    }
    // Inside a join its FROM is one relation; standing alone, any.
    let alone = at.join.is_none() && item.joins.is_empty();
    if !alone && !matches!(inner.from.as_slice(), [f] if f.joins.is_empty()) {
        return None;
    }
    let by = ident(&alias.name);
    let hidden = names_in(subquery);
    // No relation beside it goes by a name its own FROM gives.
    if beside
        .iter()
        .any(|t| read_by(t).is_none_or(|n| hidden.contains(&n)))
    {
        return None;
    }
    // Nor does it name a relation beside it, which it cannot see unmarked LATERAL: left to be
    // refused as it is.
    let mut qualifiers = Vec::new();
    let _ = sqlparser::ast::visit_expressions(subquery.as_ref(), |e| {
        if let Expr::CompoundIdentifier(p) = e {
            qualifiers.extend(p.first().filter(|_| p.len() > 1).map(ident));
        }
        ControlFlow::<()>::Continue(())
    });
    if beside.iter().filter_map(|t| read_by(t)).any(|n| qualifiers.contains(&n)) {
        return None;
    }
    let beside_columns = all_known(beside.iter().copied(), catalog, visible);
    // Beside other relations, its own names standing alone written by the relation it reads, and
    // none left that a relation beside it may have.
    let mut items = inner.projection.clone();
    let mut selection = inner.selection.clone();
    if others {
        if let [f] = inner.from.as_slice() {
            let r = (f.joins.is_empty())
                .then(|| read_by(&f.relation).zip(known(&f.relation, catalog, visible)))
                .flatten();
            if let Some((rn, rc)) = r {
                for item in &mut items {
                    if let SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } = item {
                        qualified(e, &rn, &rc);
                    }
                }
                if let Some(w) = selection.as_mut() {
                    qualified(w, &rn, &rc);
                }
            }
        }
        let mut names = Vec::new();
        for item in &items {
            if let SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } = item {
                alone_names(e, &mut names);
            }
        }
        if let Some(w) = &selection {
            alone_names(w, &mut names);
        }
        for j in inner.from.iter().flat_map(|f| &f.joins) {
            if let JoinOperator::Join(JoinConstraint::On(c))
            | JoinOperator::Inner(JoinConstraint::On(c))
            | JoinOperator::Left(JoinConstraint::On(c))
            | JoinOperator::LeftOuter(JoinConstraint::On(c))
            | JoinOperator::Right(JoinConstraint::On(c))
            | JoinOperator::RightOuter(JoinConstraint::On(c))
            | JoinOperator::FullOuter(JoinConstraint::On(c)) = &j.join_operator
            {
                alone_names(c, &mut names);
            }
        }
        if !names.is_empty()
            && beside_columns
                .as_ref()
                .is_none_or(|b| names.iter().any(|n| b.contains(n)))
        {
            return None;
        }
    }
    let columns: Vec<(Option<String>, Expr)> = items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let (e, own) = match item {
                SelectItem::UnnamedExpr(e) => (e, match e {
                    Expr::Identifier(n) => Some(ident(n)),
                    Expr::CompoundIdentifier(p) => p.last().map(ident),
                    _ => None,
                }),
                SelectItem::ExprWithAlias { expr, alias } => (expr, Some(ident(alias))),
                _ => unreachable!("a plain SELECT's columns"),
            };
            let name = alias.columns.get(i).map(|c| ident(&c.name)).or(own);
            (name, e.clone())
        })
        .collect();
    if alias.columns.len() > columns.len() {
        return None;
    }
    let within = all_known(
        inner
            .from
            .iter()
            .flat_map(|f| std::iter::once(&f.relation).chain(f.joins.iter().map(|j| &j.relation))),
        catalog,
        visible,
    );
    let mut written = Written {
        by: &by,
        columns: &columns,
        hidden: &hidden,
        others,
        beside: beside_columns.as_deref(),
        within: within.as_deref(),
        wide: false,
        entered: true,
        missed: false,
        fields: Vec::new(),
    };
    // A star over the derived table its columns, each by its name there.
    let bare = |w: &sqlparser::ast::WildcardAdditionalOptions| {
        w.opt_ilike.is_none()
            && w.opt_exclude.is_none()
            && w.opt_except.is_none()
            && w.opt_replace.is_none()
            && w.opt_rename.is_none()
            && w.opt_alias.is_none()
    };
    let starred = |written: &mut Written| {
        written.wide |= columns
            .iter()
            .any(|(_, e)| !matches!(e, Expr::Identifier(_) | Expr::CompoundIdentifier(_)));
        columns.iter().map(|(n, e)| star_item(n, e)).collect::<Vec<_>>()
    };
    let mut projection = Vec::with_capacity(s.projection.len());
    for item in &s.projection {
        match item.clone() {
            SelectItem::Wildcard(w) if bare(&w) && !others => {
                projection.extend(starred(&mut written));
            }
            SelectItem::QualifiedWildcard(
                sqlparser::ast::SelectItemQualifiedWildcardKind::ObjectName(n),
                w,
            ) if bare(&w)
                && n.0.len() == 1
                && n.0[0].as_ident().map(ident).as_deref() == Some(by.as_str()) =>
            {
                projection.extend(starred(&mut written));
            }
            // A star over a relation beside it stays as it is.
            SelectItem::QualifiedWildcard(
                sqlparser::ast::SelectItemQualifiedWildcardKind::ObjectName(n),
                w,
            ) if bare(&w)
                && n.0.len() == 1
                && n.0[0]
                    .as_ident()
                    .map(ident)
                    .is_some_and(|q| q != by && !hidden.contains(&q)) =>
            {
                projection.push(item.clone());
            }
            SelectItem::UnnamedExpr(mut e) => {
                let name = kept_name(&e, &by, &columns);
                let _ = e.visit(&mut written);
                projection.push(match name {
                    Some(n) => SelectItem::ExprWithAlias {
                        expr: e,
                        alias: Ident::with_quote('"', n),
                    },
                    None => SelectItem::UnnamedExpr(e),
                });
            }
            SelectItem::ExprWithAlias { mut expr, alias } => {
                let _ = expr.visit(&mut written);
                projection.push(SelectItem::ExprWithAlias { expr, alias });
            }
            _ => return None,
        }
        if written.missed {
            return None;
        }
    }
    // The rest of the query: its WHERE, groups and order read the columns the same way, and so do
    // its joins' conditions.
    let mut out = query.clone();
    let mut from = s.from.clone();
    if let SetExpr::Select(o) = out.body.as_mut() {
        o.projection = Vec::new();
        o.from = Vec::new();
    }
    written.entered = false;
    // A name alone in ORDER BY that an item goes by is that item, kept by its name.
    let outputs: Vec<String> = (s.projection.iter())
        .filter_map(|i| match i {
            SelectItem::ExprWithAlias { alias, .. } => Some(ident(alias)),
            SelectItem::UnnamedExpr(e) => Some(crate::read::pipeline::default_name(e)),
            _ => None,
        })
        .collect();
    let by_output = |e: &Expr| matches!(e, Expr::Identifier(i) if outputs.contains(&ident(i)));
    let kept: Vec<Option<Expr>> = match out.order_by.as_ref().map(|o| &o.kind) {
        Some(sqlparser::ast::OrderByKind::Expressions(items)) => (items.iter())
            .map(|i| by_output(&i.expr).then(|| i.expr.clone()))
            .collect(),
        _ => Vec::new(),
    };
    let _ = out.visit(&mut written);
    if let Some(sqlparser::ast::OrderByKind::Expressions(items)) =
        out.order_by.as_mut().map(|o| &mut o.kind)
    {
        for (i, k) in items.iter_mut().zip(kept) {
            if let Some(k) = k {
                i.expr = k;
            }
        }
    }
    let wide = std::mem::take(&mut written.wide);
    for j in from.iter_mut().flat_map(|f| f.joins.iter_mut()) {
        if let JoinOperator::Join(JoinConstraint::On(c))
        | JoinOperator::Inner(JoinConstraint::On(c))
        | JoinOperator::Left(JoinConstraint::On(c))
        | JoinOperator::LeftOuter(JoinConstraint::On(c))
        | JoinOperator::Right(JoinConstraint::On(c))
        | JoinOperator::RightOuter(JoinConstraint::On(c))
        | JoinOperator::FullOuter(JoinConstraint::On(c)) = &mut j.join_operator
        {
            written.entered = true;
            let _ = c.visit(&mut written);
        }
    }
    // A join met on a column computed inside stays met on the derived table, read in its own order.
    let on_computed = std::mem::replace(&mut written.wide, wide);
    if written.missed || on_computed || (nullable && written.wide) {
        return None;
    }
    let and = |a: Expr, b: Expr| Expr::BinaryOp {
        left: Box::new(Expr::Nested(Box::new(a))),
        op: sqlparser::ast::BinaryOperator::And,
        right: Box::new(Expr::Nested(Box::new(b))),
    };
    match at.join {
        None if alone => {
            from.splice(at.from..=at.from, inner.from.iter().cloned());
        }
        None => from[at.from].relation = inner.from[0].relation.clone(),
        Some(j) => {
            let join = &mut from[at.from].joins[j];
            join.relation = inner.from[0].relation.clone();
            if on {
                if let JoinOperator::Join(JoinConstraint::On(c))
                | JoinOperator::Inner(JoinConstraint::On(c))
                | JoinOperator::Left(JoinConstraint::On(c))
                | JoinOperator::LeftOuter(JoinConstraint::On(c)) = &mut join.join_operator
                {
                    if let Some(w) = selection.take() {
                        *c = and(c.clone(), w);
                    }
                }
            }
        }
    }
    let SetExpr::Select(o) = out.body.as_mut() else {
        return None;
    };
    o.projection = projection;
    o.from = from;
    o.selection = match (selection, o.selection.take()) {
        (Some(a), Some(b)) => Some(and(a, b)),
        (a, b) => a.or(b),
    };
    Some(out)
}

/// Each name standing alone in `e`, outside its subqueries and its composites' field names, that
/// is a column of the one relation `by` names: written by that name, so that a relation set beside
/// it reads it as its own FROM did.
fn qualified(e: &mut Expr, by: &str, columns: &[String]) {
    struct Qualifying<'a> {
        by: &'a str,
        columns: &'a [String],
        depth: usize,
        fields: Vec<Vec<(usize, Expr)>>,
    }
    impl VisitorMut for Qualifying<'_> {
        type Break = ();
        fn pre_visit_query(&mut self, _: &mut Query) -> ControlFlow<()> {
            self.depth += 1;
            ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _: &mut Query) -> ControlFlow<()> {
            self.depth -= 1;
            ControlFlow::Continue(())
        }
        fn pre_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
            if let Expr::CompoundFieldAccess { access_chain, .. } = e {
                self.fields.push(fields_set_aside(access_chain));
            }
            ControlFlow::Continue(())
        }
        fn post_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
            if let Expr::CompoundFieldAccess { access_chain, .. } = e {
                for (i, x) in self.fields.pop().unwrap_or_default() {
                    access_chain[i] = AccessExpr::Dot(x);
                }
            }
            if self.depth == 0 {
                if let Expr::Identifier(i) = e {
                    if self.columns.contains(&ident(i)) {
                        *e = Expr::CompoundIdentifier(vec![Ident::with_quote('"', self.by), i.clone()]);
                    }
                }
            }
            ControlFlow::Continue(())
        }
    }
    let _ = e.visit(&mut Qualifying {
        by,
        columns,
        depth: 0,
        fields: Vec::new(),
    });
}

/// A composite's field names set aside for a walk, each by its place in the chain, since a field's
/// name is no column.
fn fields_set_aside(chain: &mut [AccessExpr]) -> Vec<(usize, Expr)> {
    let mut set = Vec::new();
    for (i, a) in chain.iter_mut().enumerate() {
        if let AccessExpr::Dot(x @ Expr::Identifier(_)) = a {
            set.push((i, std::mem::replace(x, Expr::value(Value::Null))));
        }
    }
    set
}

/// The names standing alone anywhere in `e`, its subqueries' among them.
fn alone_names(e: &Expr, out: &mut Vec<String>) {
    let _ = sqlparser::ast::visit_expressions(e, |x| {
        if let Expr::Identifier(i) = x {
            out.push(ident(i));
        }
        ControlFlow::<()>::Continue(())
    });
}
/// A column of the derived table read by a star: by its name there.
fn star_item(name: &Option<String>, e: &Expr) -> SelectItem {
    match name {
        Some(n) => SelectItem::ExprWithAlias {
            expr: e.clone(),
            alias: Ident::with_quote('"', n),
        },
        None => SelectItem::UnnamedExpr(e.clone()),
    }
}
