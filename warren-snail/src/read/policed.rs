//! A table's row-level security policies acting, as 18.6 acts them for the table's owner, which a
//! snail session is of every table it holds: only where the table has ENABLE and FORCE ROW LEVEL
//! SECURITY, and only its policies for PUBLIC. A table read is read through its USING conditions,
//! permissive ones joined by OR and restrictive ones by AND over them, none permissive no row; an
//! UPDATE or a DELETE meets only the rows its command's conditions keep, and the SELECT ones beside
//! where it reads the table's columns; each row an INSERT or an UPDATE writes is held to its WITH
//! CHECK. Under `row_security = off` a statement such a table's policies would act on is refused.

use crate::catalog::{Catalog, Policy, Table};
use crate::{Error, Result};
use sqlparser::ast::{
    Expr, FromTable, Ident, ObjectName, OnConflict, OnConflictAction, OnInsert, Query, Statement,
    TableAlias, TableFactor, TableObject, VisitMut, VisitorMut,
};
use std::ops::ControlFlow;

thread_local! {
    /// Whether the session's `row_security` is on, as a statement in hand reads it.
    static ON: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// The session's `row_security`, held while a statement runs.
pub(crate) struct Securing(bool);

pub(crate) fn securing(on: bool) -> Securing {
    Securing(ON.with(|r| r.replace(on)))
}

impl Drop for Securing {
    fn drop(&mut self) {
        ON.with(|r| r.set(self.0));
    }
}

/// Whether any table of the catalog has its policies act.
pub(crate) fn any(catalog: &Catalog) -> bool {
    catalog.tables.iter().any(acting)
}

/// Whether a table's policies act on its owner: ENABLE and FORCE ROW LEVEL SECURITY.
fn acting(t: &Table) -> bool {
    t.settings.row_security && t.settings.force_row_security
}

/// The table a name finds whose policies act, by its key.
fn acting_named(catalog: &Catalog, name: &ObjectName) -> Option<String> {
    let key = catalog.relation_key(&crate::catalog::object_name(name))?;
    catalog.table(&key).filter(|t| acting(t)).map(|t| t.name.clone())
}

/// The table's policies for PUBLIC of a command (`r`, `a`, `w`, `d`), ALL's among them.
fn of<'c>(catalog: &'c Catalog, key: &str, command: char) -> impl Iterator<Item = &'c Policy> {
    let key = key.to_string();
    catalog
        .policies
        .iter()
        .filter(move |p| p.table == key && p.roles.contains(&0) && (p.command == '*' || p.command == command))
}

/// Conditions joined as 18.6 joins a table's policies': the permissive ones by OR, the restrictive
/// ones by AND over them; none permissive, no row.
fn joined(permissive: Vec<String>, restrictive: Vec<String>) -> String {
    if permissive.is_empty() {
        return "false".to_string();
    }
    let mut s = format!(
        "({})",
        permissive.iter().map(|p| format!("({p})")).collect::<Vec<_>>().join(" OR ")
    );
    for r in restrictive {
        s.push_str(&format!(" AND ({r})"));
    }
    s
}

/// The USING condition a command reads a table's rows through.
fn using(catalog: &Catalog, key: &str, command: char) -> String {
    let (p, r): (Vec<&Policy>, Vec<&Policy>) = of(catalog, key, command).partition(|p| p.permissive);
    let texts = |ps: Vec<&Policy>| ps.into_iter().filter_map(|p| p.using.clone()).collect();
    joined(texts(p), texts(r))
}

/// The conditions each row a command writes is held to, as 18.6 makes its checks: the permissive
/// policies' joined by OR, then each restrictive one in the order of their names; each policy's
/// WITH CHECK, or its USING where it has none (`check`), or its USING alone. Each is kept under the
/// name its refusal gives: the marker and the table's name, and a restrictive policy's name after a
/// second marker.
fn checks(catalog: &Catalog, key: &str, command: char, check: bool) -> Vec<(String, String)> {
    let (p, mut r): (Vec<&Policy>, Vec<&Policy>) = of(catalog, key, command).partition(|p| p.permissive);
    r.sort_by(|a, b| a.name.cmp(&b.name));
    let text = |p: &Policy| match check {
        true => p.check.clone().or_else(|| p.using.clone()),
        false => p.using.clone(),
    };
    let bare = key.rsplit_once('.').map_or(key, |(_, n)| n);
    let permissive: Vec<String> = p.into_iter().filter_map(text).map(|c| format!("({c})")).collect();
    let mut out = vec![(
        format!("{POLICY}{bare}"),
        match permissive.is_empty() {
            true => "false".to_string(),
            false => permissive.join(" OR "),
        },
    )];
    for p in r {
        if let Some(c) = text(p) {
            out.push((format!("{POLICY}{bare}{POLICY}{}", p.name), c));
        }
    }
    out
}

/// The refusal of a statement a table's policies would act on, under `row_security = off`.
fn affected(key: &str) -> Error {
    let name = key.rsplit_once('.').map_or(key, |(_, n)| n);
    Error::coded(
        "42501",
        format!("query would be affected by row-level security policy for table \"{name}\""),
    )
}

fn expr(text: &str) -> Result<Expr> {
    super::image::parse_expr(text).map_err(|e| Error::new(e.to_string()))
}

/// Every table a statement's part reads, whose policies act, read through them: each such name in
/// a FROM a derived table of its rows the policies keep, under its alias or its own name. `inside`
/// holds the tables whose policies are being read, a policy reading its own table again refused.
struct Through<'c> {
    catalog: &'c Catalog,
    command: char,
    inside: Vec<String>,
    /// The names a WITH gives its queries, which no table is.
    with: Vec<String>,
    failed: Option<Error>,
}

impl Through<'_> {
    fn derived(&mut self, key: &str, name: &ObjectName, alias: Option<TableAlias>) -> Result<TableFactor> {
        if !ON.with(|r| r.get()) {
            return Err(affected(key));
        }
        if self.inside.iter().any(|k| k == key) {
            let bare = key.rsplit_once('.').map_or(key, |(_, n)| n);
            return Err(Error::coded(
                "42P17",
                format!("infinite recursion detected in policy for relation \"{bare}\""),
            ));
        }
        let mut condition = expr(&using(self.catalog, key, self.command))?;
        self.inside.push(key.to_string());
        let command = std::mem::replace(&mut self.command, 'r');
        let _ = condition.visit(self);
        self.command = command;
        self.inside.pop();
        if let Some(e) = self.failed.take() {
            return Err(e);
        }
        let bare = key.rsplit_once('.').map_or(key, |(_, n)| n).to_string();
        // Its system columns read through it, past its own, as a table's subtree gives them.
        let sql = format!(
            "SELECT *, tableoid AS \"{}\", ctid AS \"{}\" FROM {name} WHERE {condition}",
            crate::hierarchy::TABLEOID,
            crate::hierarchy::CTID
        );
        let mut parsed = super::image::parse_sql(&sql)?;
        let Some(Statement::Query(subquery)) = parsed.pop() else {
            return Err(Error::new("a policy's rows are no question"));
        };
        Ok(TableFactor::Derived {
            lateral: false,
            subquery,
            alias: Some(alias.unwrap_or(TableAlias {
                explicit: true,
                name: Ident::new(bare),
                columns: Vec::new(),
                at: None,
            })),
            sample: None,
        })
    }
}

impl Through<'_> {
    /// A view as a derived table of its question read through its tables' policies, under its
    /// alias or its name and its columns' names; none where no policy acts inside it.
    fn view_read(&mut self, v: &crate::catalog::View, alias: Option<TableAlias>) -> Result<Option<TableFactor>> {
        let mut parsed = super::image::parse_sql(&v.query)?;
        let Some(Statement::Query(mut subquery)) = parsed.pop() else {
            return Ok(None);
        };
        let before = subquery.to_string();
        let with = std::mem::take(&mut self.with);
        let _ = subquery.visit(self);
        self.with = with;
        if let Some(e) = self.failed.take() {
            return Err(e);
        }
        if subquery.to_string() == before {
            return Ok(None);
        }
        let bare = v.name.rsplit_once('.').map_or(v.name.as_str(), |(_, n)| n).to_string();
        let mut alias = alias.unwrap_or(TableAlias {
            explicit: true,
            name: Ident::new(bare),
            columns: Vec::new(),
            at: None,
        });
        if alias.columns.is_empty() {
            alias.columns = v
                .columns
                .iter()
                .map(|c| sqlparser::ast::TableAliasColumnDef { name: Ident::with_quote('"', c), data_type: None })
                .collect();
        }
        Ok(Some(TableFactor::Derived {
            lateral: false,
            subquery,
            alias: Some(alias),
            sample: None,
        }))
    }
}

impl VisitorMut for Through<'_> {
    type Break = ();

    fn pre_visit_query(&mut self, q: &mut Query) -> ControlFlow<()> {
        if let Some(w) = &q.with {
            self.with.extend(w.cte_tables.iter().map(|c| crate::catalog::ident(&c.alias.name)));
        }
        ControlFlow::Continue(())
    }

    fn post_visit_table_factor(&mut self, t: &mut TableFactor) -> ControlFlow<()> {
        let TableFactor::Table { name, alias, args: None, .. } = t else {
            return ControlFlow::Continue(());
        };
        if name.0.len() == 1 && self.with.iter().any(|w| *w == crate::catalog::object_name(name)) {
            return ControlFlow::Continue(());
        }
        let Some(key) = acting_named(self.catalog, name) else {
            // A view read as its question, where a table it reads has its policies act.
            let Some(v) = self.catalog.view(&crate::catalog::object_name(name)) else {
                return ControlFlow::Continue(());
            };
            let (v, alias) = (v.clone(), alias.clone());
            match self.view_read(&v, alias) {
                Ok(Some(d)) => *t = d,
                Ok(None) => {}
                Err(e) => {
                    self.failed = Some(e);
                    return ControlFlow::Break(());
                }
            }
            return ControlFlow::Continue(());
        };
        let (name, alias) = (name.clone(), alias.clone());
        match self.derived(&key, &name, alias) {
            Ok(d) => {
                *t = d;
                ControlFlow::Continue(())
            }
            Err(e) => {
                self.failed = Some(e);
                ControlFlow::Break(())
            }
        }
    }
}

/// A part of a statement read through the policies of the tables it reads.
fn through<V: VisitMut>(catalog: &Catalog, v: &mut V) -> Result<()> {
    let mut t = Through {
        catalog,
        command: 'r',
        inside: Vec::new(),
        with: Vec::new(),
        failed: None,
    };
    let _ = v.visit(&mut t);
    match t.failed {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// A question read through the policies of the tables it reads; none where none acts on it.
pub(crate) fn question(catalog: &Catalog, sql: &str) -> Result<Option<String>> {
    if !any(catalog) {
        return Ok(None);
    }
    let Ok(mut parsed) = super::image::parse_sql(sql) else {
        return Ok(None);
    };
    let [Statement::Query(_)] = parsed.as_slice() else {
        return Ok(None);
    };
    let before = parsed[0].to_string();
    through(catalog, &mut parsed[0])?;
    let after = parsed[0].to_string();
    Ok((after != before).then_some(after))
}

/// Whether an expression names a column of the written table: unqualified, or through its name.
fn reads(e: &Expr, table: &Table, by: &str) -> bool {
    let mut found = false;
    let _ = sqlparser::ast::visit_expressions(e, |x| {
        let column = match x {
            Expr::Identifier(i) => Some(crate::catalog::ident(i)),
            Expr::CompoundIdentifier(p) if p.len() == 2 && crate::catalog::ident(&p[0]) == by => {
                Some(crate::catalog::ident(&p[1]))
            }
            _ => None,
        };
        if column.is_some_and(|c| table.columns.iter().any(|t| t.name == c)) {
            found = true;
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    });
    found
}

/// A write read through the policies of the tables it reads and the one it writes: the text it
/// runs as, and each condition a row it writes is held to, by the table's key. None where no
/// policy acts on it.
pub(crate) fn write(catalog: &Catalog, s: &Statement) -> Result<Option<(String, Vec<(String, String)>)>> {
    if !any(catalog) || APPLIED.with(|a| a.get()) {
        return Ok(None);
    }
    let mut s = s.clone();
    let before = s.to_string();
    let mut checks = Vec::new();
    let refused_off = |key: &str| match ON.with(|r| r.get()) {
        true => Ok(()),
        false => Err(affected(key)),
    };
    match &mut s {
        Statement::Insert(i) => {
            if let Some(q) = i.source.as_mut() {
                through(catalog, q.as_mut())?;
            }
            let TableObject::TableName(n) = &i.table else {
                return Ok(None);
            };
            if let Some(key) = acting_named(catalog, n) {
                refused_off(&key)?;
                // An arbiter is read as SELECT reads the table, as a RETURNING is.
                let arbiter = matches!(&i.on, Some(OnInsert::OnConflict(c)) if c.conflict_target.is_some());
                let updating = matches!(
                    &i.on,
                    Some(OnInsert::OnConflict(OnConflict { action: OnConflictAction::DoUpdate(_), .. }))
                );
                let marked = |kind: char, command: char, check: bool| {
                    self::checks(catalog, &key, command, check)
                        .into_iter()
                        .map(move |(n, c)| (format!("{kind}{n}"), c))
                };
                match updating {
                    false => {
                        checks.extend(self::checks(catalog, &key, 'a', true));
                        if asked(&i.returning) || arbiter {
                            checks.extend(self::checks(catalog, &key, 'r', false));
                        }
                    }
                    true => {
                        checks.extend(marked(INSERTED, 'a', true).chain(marked(INSERTED, 'r', false)));
                        checks.extend(marked(MET, 'w', false).chain(marked(MET, 'r', false)));
                        checks.extend(marked(SET, 'w', true).chain(marked(SET, 'r', false)));
                    }
                }
            }
        }
        Statement::Update(u) => {
            through(catalog, &mut u.from)?;
            through(catalog, &mut u.selection)?;
            through(catalog, &mut u.assignments)?;
            through(catalog, &mut u.returning)?;
            let TableFactor::Table { name, alias, .. } = &u.table.relation else {
                return Ok(None);
            };
            if let Some(key) = acting_named(catalog, name) {
                refused_off(&key)?;
                let table = catalog.table(&key).expect("an acting table");
                let by = alias.as_ref().map_or(table.name.rsplit('.').next().unwrap_or_default().to_string(), |a| crate::catalog::ident(&a.name));
                let read = u.selection.as_ref().is_some_and(|e| reads(e, table, &by))
                    || u.assignments.iter().any(|a| reads(&a.value, table, &by))
                    || asked(&u.returning);
                let mut condition = using(catalog, &key, 'w');
                if read {
                    condition = format!("({condition}) AND ({})", using(catalog, &key, 'r'));
                }
                u.selection = Some(narrowed(catalog, table, &by, &condition, u.selection.take())?);
                checks.extend(self::checks(catalog, &key, 'w', true));
                if read {
                    checks.extend(self::checks(catalog, &key, 'r', false));
                }
            }
        }
        Statement::Delete(d) => {
            through(catalog, &mut d.using)?;
            through(catalog, &mut d.selection)?;
            through(catalog, &mut d.returning)?;
            let (FromTable::WithFromKeyword(f) | FromTable::WithoutKeyword(f)) = &d.from;
            let Some(TableFactor::Table { name, alias, .. }) = f.first().map(|t| &t.relation) else {
                return Ok(None);
            };
            if let Some(key) = acting_named(catalog, name) {
                refused_off(&key)?;
                let table = catalog.table(&key).expect("an acting table");
                let by = alias.as_ref().map_or(table.name.rsplit('.').next().unwrap_or_default().to_string(), |a| crate::catalog::ident(&a.name));
                let read = d.selection.as_ref().is_some_and(|e| reads(e, table, &by))
                    || asked(&d.returning);
                let mut condition = using(catalog, &key, 'd');
                if read {
                    condition = format!("({condition}) AND ({})", using(catalog, &key, 'r'));
                }
                d.selection = Some(narrowed(catalog, table, &by, &condition, d.selection.take())?);
            }
        }
        _ => return Ok(None),
    }
    let after = s.to_string();
    if after == before && checks.is_empty() {
        return Ok(None);
    }
    Ok(Some((after, checks)))
}

/// A write's WHERE with its table's policies' condition before it, the condition's own reads read
/// through their policies, each of its columns the table's own, by the name the write reads it by.
fn narrowed(catalog: &Catalog, table: &Table, by: &str, condition: &str, selection: Option<Expr>) -> Result<Expr> {
    let mut c = expr(condition)?;
    let _ = c.visit(&mut Owned { table, by, depth: 0 });
    let mut t = Through {
        catalog,
        command: 'r',
        inside: vec![table.name.clone()],
        with: Vec::new(),
        failed: None,
    };
    let _ = c.visit(&mut t);
    if let Some(e) = t.failed {
        return Err(e);
    }
    Ok(match selection {
        None => c,
        Some(s) => expr(&format!("({c}) AND ({s})"))?,
    })
}

/// A condition's columns named by its table's name, outside its subqueries: a policy's own columns
/// are its table's, whatever else the write reads.
struct Owned<'t> {
    table: &'t Table,
    by: &'t str,
    depth: usize,
}

impl VisitorMut for Owned<'_> {
    type Break = ();

    fn pre_visit_query(&mut self, _: &mut Query) -> ControlFlow<()> {
        self.depth += 1;
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, _: &mut Query) -> ControlFlow<()> {
        self.depth -= 1;
        ControlFlow::Continue(())
    }

    fn post_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
        if self.depth == 0 {
            if let Expr::Identifier(i) = e {
                let c = crate::catalog::ident(i);
                if self.table.columns.iter().any(|t| t.name == c) {
                    *e = Expr::CompoundIdentifier(vec![Ident::with_quote('"', self.by), i.clone()]);
                }
            }
        }
        ControlFlow::Continue(())
    }
}

thread_local! {
    /// Whether the write in hand is one its policies were already read into.
    static APPLIED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A write its policies were read into, held while it is read again.
pub(crate) struct Applied(bool);

pub(crate) fn applied() -> Applied {
    Applied(APPLIED.with(|a| a.replace(true)))
}

impl Drop for Applied {
    fn drop(&mut self) {
        APPLIED.with(|a| a.set(self.0));
    }
}

/// The name a check of a table's policies is kept under among a write's checks, beside a view's
/// CHECK OPTION: the marker before the table's name.
pub(crate) const POLICY: char = '\u{1}';

/// The rows of an INSERT … ON CONFLICT DO UPDATE a check of its table's policies holds, marked
/// before its name: the rows it inserts, the row DO UPDATE meets, the row DO UPDATE sets. A check
/// marked by none holds every new row.
pub(crate) const INSERTED: char = '\u{2}';
pub(crate) const MET: char = '\u{3}';
pub(crate) const SET: char = '\u{4}';

/// A check's name and the kind of row it holds, where its name is marked by one.
pub(crate) fn kind_of(name: &str) -> (Option<char>, &str) {
    match name.chars().next() {
        Some(k) if [INSERTED, MET, SET].contains(&k) => (Some(k), &name[k.len_utf8()..]),
        _ => (None, name),
    }
}

/// Whether a check held under `name` holds a row of the kind `kind`.
pub(crate) fn holds(name: &str, kind: char) -> bool {
    match kind_of(name).0 {
        Some(k) => k == kind,
        None => kind != MET,
    }
}

impl super::Snail {
    /// Whether the session's `row_security` is on.
    pub(super) fn row_security(&self) -> bool {
        !self
            .session
            .settings
            .all()
            .get("row_security")
            .is_some_and(|v| matches!(v.as_str(), "off" | "false"))
    }
}

/// A COPY FROM into a table whose policies act, refused as 18.6 refuses it.
pub(crate) fn copy_from_refused(t: &Table) -> Option<Error> {
    if !acting(t) {
        return None;
    }
    Some(match ON.with(|r| r.get()) {
        false => affected(&t.name),
        true => Error::coded(
            "0A000",
            "COPY FROM not supported with row-level security\nHINT:  Use INSERT statements instead.",
        ),
    })
}

/// The RETURNING a MERGE's clause writes with where the MERGE returns nothing, which reads no row.
pub(crate) const UNASKED: &str = "merge returns nothing";

/// Whether a write's RETURNING reads the rows it writes: none, or the one a MERGE returning
/// nothing writes with, reads none.
fn asked(returning: &Option<Vec<sqlparser::ast::SelectItem>>) -> bool {
    match returning.as_deref() {
        None => false,
        Some([sqlparser::ast::SelectItem::ExprWithAlias { alias, .. }]) => alias.value != UNASKED,
        Some(_) => true,
    }
}

/// The conditions a row a MERGE's UPDATE or DELETE (`w`, `d`) meets is held to before it is
/// changed, each with its refusal: its command's USING, the permissive policies' joined, then each
/// restrictive one by name. None where the table's policies do not act.
pub(crate) fn merge_met(catalog: &Catalog, target: &str, command: char) -> Vec<(String, Error)> {
    let Some(key) = catalog
        .relation_key(target)
        .filter(|k| catalog.table(k).is_some_and(acting))
    else {
        return Vec::new();
    };
    checks(catalog, &key, command, false)
        .into_iter()
        .map(|(name, condition)| {
            let mut parts = name.split(POLICY).skip(1);
            let table = parts.next().unwrap_or_default();
            let named = match parts.next() {
                Some(p) => format!(" \"{p}\""),
                None => String::new(),
            };
            let refusal = Error::coded(
                "42501",
                format!(
                    "target row violates row-level security policy{named} (USING expression) for \
                     table \"{table}\""
                ),
            );
            (condition, refusal)
        })
        .collect()
}
