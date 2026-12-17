//! A write on a relation holding rules, rewritten as 18.6's rewriter rewrites it: each rule that
//! acts under the session's `session_replication_role`, in the order of their names, its actions
//! run over the rows the write meets (`old`, the rows it takes; `new`, the rows it writes) where its
//! WHERE holds; the write itself first for an INSERT and last for an UPDATE or a DELETE, left out
//! under an unconditional DO INSTEAD and kept to the rows no conditional one takes; the whole one
//! statement, and its count the write's, or else its last INSTEAD action's of its own kind.

use super::Snail;
use super::change::Done;
use super::fired::{self, Event, Timing};
use crate::catalog::{Catalog, Rule};
use crate::{Error, Result};
use sqlparser::ast::{
    AssignmentTarget, BinaryOperator, Expr, FromTable, Ident, OnInsert, SetExpr, Statement, TableFactor,
    TableObject, TableWithJoins, UpdateTableFromKind,
};
use std::ops::ControlFlow;

/// A write a rule acts on, as its rules read it.
pub(super) struct Ruled {
    /// pg_rewrite's ev_type: '2' UPDATE, '3' INSERT, '4' DELETE.
    event: char,
    key: String,
    /// The relation's own name, as 18.6's words name it.
    name: String,
    view: bool,
    rules: Vec<Rule>,
    statement: Statement,
    sql: String,
}

/// The write a statement is, where a rule acts on it under the session's role; none where none
/// does, or where the statement is no write the rewriter reads here (the reader then refuses a
/// rule that would act, by name).
pub(super) fn read(catalog: &Catalog, sql: &str, replica: bool) -> Result<Option<Ruled>> {
    if catalog.rules.is_empty() {
        return Ok(None);
    }
    with_refused(catalog, sql, replica)?;
    let Some((statement, event, key)) = written(catalog, sql) else {
        return Ok(None);
    };
    let acting = |e: char| {
        catalog
            .rules
            .iter()
            .any(|r| r.table == key && r.event == e && crate::ddl::rules::acts(r.enabled, replica))
    };
    let name = key.rsplit_once('.').map_or(key.as_str(), |(_, n)| n).to_string();
    // The actions are rewritten first, their recursion refused before the write is read.
    recursed(catalog, &key, event, replica, &mut Vec::new())?;
    if let Statement::Insert(i) = &statement {
        if i.on.is_some() && (acting('3') || acting('2')) {
            return Err(Error::coded(
                "0A000",
                "INSERT with ON CONFLICT clause cannot be used with table that has INSERT or \
                 UPDATE rules",
            ));
        }
    }
    let mut rules: Vec<Rule> = catalog
        .rules
        .iter()
        .filter(|r| r.table == key && r.event == event)
        .filter(|r| crate::ddl::rules::acts(r.enabled, replica))
        .cloned()
        .collect();
    if rules.is_empty() {
        return Ok(None);
    }
    rules.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
    let view = catalog.view_keyed(&key).is_some();
    Ok(Some(Ruled {
        event,
        key,
        name,
        view,
        rules,
        statement,
        sql: sql.to_string(),
    }))
}

/// A write statement alone, its event as pg_rewrite's ev_type names it, and its relation's key.
fn written(catalog: &Catalog, sql: &str) -> Option<(Statement, char, String)> {
    let mut parsed = super::image::parse_sql(sql).ok()?;
    if parsed.len() != 1 {
        return None;
    }
    let statement = parsed.remove(0);
    let (event, written) = match &statement {
        Statement::Insert(i) => match &i.table {
            TableObject::TableName(n) => ('3', n.to_string()),
            _ => return None,
        },
        Statement::Update(u) => match &u.table.relation {
            TableFactor::Table { name, .. } => ('2', name.to_string()),
            _ => return None,
        },
        Statement::Delete(d) => match &d.from {
            FromTable::WithFromKeyword(t) | FromTable::WithoutKeyword(t) => {
                match t.first().map(|t| &t.relation) {
                    Some(TableFactor::Table { name, .. }) => ('4', name.to_string()),
                    _ => return None,
                }
            }
        },
        _ => return None,
    };
    let key = catalog.relation_key(&written)?;
    Some((statement, event, key))
}

/// A relation's rules of an event rewritten as 18.6's rewriter rewrites them, each action's own
/// rules in turn: a relation and event reached again through its own actions refused.
fn recursed(
    catalog: &Catalog,
    key: &str,
    event: char,
    replica: bool,
    on: &mut Vec<(String, char)>,
) -> Result<()> {
    if on.iter().any(|(k, e)| k == key && *e == event) {
        let name = key.rsplit_once('.').map_or(key, |(_, n)| n);
        return Err(Error::coded(
            "42P17",
            format!("infinite recursion detected in rules for relation \"{name}\""),
        ));
    }
    on.push((key.to_string(), event));
    let mut rules: Vec<&Rule> = catalog
        .rules
        .iter()
        .filter(|r| r.table == key && r.event == event && crate::ddl::rules::acts(r.enabled, replica))
        .collect();
    rules.sort_by(|a, b| a.name.cmp(&b.name));
    for r in rules {
        for a in &r.actions {
            if let Some((_, e, k)) = written(catalog, a) {
                recursed(catalog, &k, e, replica, on)?;
            }
        }
    }
    on.pop();
    Ok(())
}


/// A statement holding a WITH, refused where 18.6's rewriter refuses it: a write in its WITH that
/// its rules make other than one statement, then its own write where they make it several.
fn with_refused(catalog: &Catalog, sql: &str, replica: bool) -> Result<()> {
    let Ok(mut parsed) = super::image::parse_sql(sql) else {
        return Ok(());
    };
    if parsed.len() != 1 {
        return Ok(());
    }
    let Statement::Query(q) = parsed.remove(0) else {
        return Ok(());
    };
    let Some(with) = &q.with else {
        return Ok(());
    };
    let write = |body: &SetExpr| match body {
        SetExpr::Insert(s) | SetExpr::Update(s) | SetExpr::Delete(s) => {
            written(catalog, &super::image::written(&*s))
        }
        _ => None,
    };
    let unsupported = |what: &str| {
        Error::coded(
            "0A000",
            format!("{what} rules are not supported for data-modifying statements in WITH"),
        )
    };
    for cte in &with.cte_tables {
        let Some((st, event, key)) = write(&cte.query.body) else {
            continue;
        };
        let rules = product(catalog, &st, event, &key, replica)?;
        let count = queries(&rules);
        if rules.is_empty() || count == 1 {
            continue;
        }
        if count == 0 {
            return Err(unsupported("DO INSTEAD NOTHING"));
        }
        let first = rules.iter().find(|r| !r.actions.is_empty() && (!r.instead || r.qual.is_some()));
        return Err(match first {
            Some(r) if r.instead => unsupported("conditional DO INSTEAD"),
            Some(_) => unsupported("DO ALSO"),
            None => unsupported("multi-statement DO INSTEAD"),
        });
    }
    if let Some((st, event, key)) = write(&q.body) {
        if queries(&product(catalog, &st, event, &key, replica)?) > 1 {
            return Err(Error::coded(
                "0A000",
                "WITH cannot be used in a query that is rewritten by rules into multiple queries",
            ));
        }
    }
    Ok(())
}

/// A write's rules that act on it, by name, its RETURNING refused where 18.6 refuses it: an
/// INSTEAD rule acting and no unconditional INSTEAD action returning.
fn product(
    catalog: &Catalog,
    st: &Statement,
    event: char,
    key: &str,
    replica: bool,
) -> Result<Vec<Rule>> {
    let mut rules: Vec<Rule> = (catalog.rules.iter())
        .filter(|r| r.table == key && r.event == event && crate::ddl::rules::acts(r.enabled, replica))
        .cloned()
        .collect();
    rules.sort_by(|a, b| a.name.cmp(&b.name));
    let returning = match st {
        Statement::Insert(i) => i.returning.is_some(),
        Statement::Update(u) => u.returning.is_some(),
        Statement::Delete(d) => d.returning.is_some(),
        _ => false,
    };
    let returns = (rules.iter())
        .filter(|r| r.instead && r.qual.is_none())
        .flat_map(|r| &r.actions)
        .any(|a| a.to_ascii_uppercase().contains("RETURNING"));
    if returning && rules.iter().any(|r| r.instead) && !returns {
        let word = match event {
            '3' => "INSERT",
            '2' => "UPDATE",
            _ => "DELETE",
        };
        let name = key.rsplit_once('.').map_or(key, |(_, n)| n);
        return Err(Error::coded(
            "0A000",
            format!(
                "cannot perform {word} RETURNING on relation \"{name}\"\nHINT:  You need an \
                 unconditional ON {word} DO INSTEAD rule with a RETURNING clause."
            ),
        ));
    }
    Ok(rules)
}

/// How many statements a write's rules make of it: its actions, and the write itself where no
/// unconditional INSTEAD rule takes its place.
fn queries(rules: &[Rule]) -> usize {
    let kept = !rules.iter().any(|r| r.instead && r.qual.is_none());
    usize::from(kept) + rules.iter().map(|r| r.actions.len()).sum::<usize>()
}
/// The trigger event an ev_type is.
fn event_of(event: char) -> Event {
    match event {
        '3' => Event::Insert,
        '2' => Event::Update,
        _ => Event::Delete,
    }
}

/// The write a statement is, where it writes a view holding an INSTEAD OF row trigger of its event:
/// 18.6 then hands each row it meets to the view's triggers, under any `session_replication_role`.
pub(super) fn instead(catalog: &Catalog, sql: &str) -> Result<Option<Ruled>> {
    if catalog.triggers.is_empty() {
        return Ok(None);
    }
    let Some((statement, event, key)) = written(catalog, sql) else {
        return Ok(None);
    };
    if catalog.view_keyed(&key).is_none() {
        return Ok(None);
    }
    // A view over a view holding the trigger: the write rewritten to that view, as 18.6 rewrites it.
    let (statement, key, sql) = match fired::instead_stands(catalog, &key, event_of(event)) {
        true => (statement, key, sql.to_string()),
        false => match super::updatable::to_instead(catalog, &statement) {
            Some((s, under)) if under != key => {
                let text = super::image::written(&s);
                (s, under, text)
            }
            _ => return Ok(None),
        },
    };
    if let Statement::Insert(i) = &statement {
        if let Some(OnInsert::OnConflict(c)) = &i.on {
            if c.conflict_target.is_some() {
                return Err(Error::coded(
                    "42P10",
                    "there is no unique or exclusion constraint matching the ON CONFLICT \
                     specification",
                ));
            }
        }
    }
    let name = key.rsplit_once('.').map_or(key.as_str(), |(_, n)| n).to_string();
    Ok(Some(Ruled {
        event,
        key,
        name,
        view: true,
        rules: Vec::new(),
        statement,
        sql,
    }))
}

/// A name in double quotes.
fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// A column a statement names, as the catalog holds it: folded to lower case unless quoted.
fn folded(i: &Ident) -> String {
    match i.quote_style {
        Some(_) => i.value.clone(),
        None => i.value.to_lowercase(),
    }
}

/// The last part of a name a statement writes, folded.
fn last_of(n: &sqlparser::ast::ObjectName) -> Option<String> {
    match n.0.last()? {
        sqlparser::ast::ObjectNamePart::Identifier(i) => Some(folded(i)),
        _ => None,
    }
}

/// Each `old.c` and `new.c` in an expression or a statement put through `to`, given which of the
/// two it names and its column; whether any was met.
fn referred<V: sqlparser::ast::VisitMut>(
    v: &mut V,
    to: &dyn Fn(&str, &str) -> Result<Expr>,
) -> Result<bool> {
    let mut met = false;
    let mut failed = None;
    let _ = sqlparser::ast::visit_expressions_mut(v, |e| {
        if let Expr::CompoundIdentifier(parts) = e {
            if let [q, c] = parts.as_slice() {
                let which = folded(q);
                if q.quote_style.is_none() && (which == "old" || which == "new") {
                    met = true;
                    match to(&which, &folded(c)) {
                        Ok(x) => *e = Expr::Nested(Box::new(x)),
                        Err(err) => {
                            failed = Some(err);
                            return ControlFlow::Break(());
                        }
                    }
                }
            }
        }
        ControlFlow::Continue(())
    });
    match failed {
        Some(e) => Err(e),
        None => Ok(met),
    }
}

fn expr(text: &str) -> Result<Expr> {
    super::image::parse_expr(text).map_err(|e| Error::new(e.to_string()))
}

fn and(a: Option<Expr>, b: Expr) -> Expr {
    match a {
        None => b,
        Some(a) => Expr::BinaryOp {
            left: Box::new(Expr::Nested(Box::new(a))),
            op: BinaryOperator::And,
            right: Box::new(Expr::Nested(Box::new(b))),
        },
    }
}

/// The table a derived table's text stands for, as a FROM item.
fn from_item(derived: &str) -> Result<TableWithJoins> {
    let mut parsed = super::image::parse_sql(&format!("SELECT * FROM {derived}"))?;
    match parsed.pop() {
        Some(Statement::Query(q)) => match *q.body {
            SetExpr::Select(mut s) if !s.from.is_empty() => Ok(s.from.remove(0)),
            _ => Err(Error::new("a rule's rows are not a FROM item")),
        },
        _ => Err(Error::new("a rule's rows are not a FROM item")),
    }
}

/// The rows a write meets, as a rule's actions read them: the derived table `"?rule"`, its columns
/// `"old c"` and `"new c"`; and how `old.c` and `new.c` read inside the write itself.
struct Met {
    derived: String,
    /// Whether the write reads anything past its relation: a WHERE, a FROM or USING.
    narrowed: bool,
    /// The expression each column of `new` is, inside the write (an INSERT's: over `"?in"`).
    new: Vec<(String, String)>,
    /// Its relation's alias, inside an UPDATE or a DELETE.
    alias: String,
    /// An INSERT's source and its width, and each of its columns cast to the column it is written
    /// into.
    source: Option<(String, usize)>,
    listed: Vec<String>,
}

impl Snail {
    /// A write its rules act on, run as 18.6 runs it rewritten: one statement, a transaction of its
    /// own outside one.
    pub(super) fn ruled(&mut self, r: Ruled, params: &[Option<String>]) -> Result<Done> {
        if self.aborted {
            return Err(Error::new(super::change::ABORTED));
        }
        if self.ruling.iter().any(|(k, e)| *k == r.key && *e == r.event) {
            let e = Error::coded(
                "42P17",
                format!("infinite recursion detected in rules for relation \"{}\"", r.name),
            );
            if self.ruling.is_empty() && self.begun.is_some() {
                self.failed()?;
            }
            return Err(e);
        }
        let alone = self.begun.is_none() && self.ruling.is_empty();
        if alone {
            self.execute("BEGIN")?;
        }
        self.ruling.push((r.key.clone(), r.event));
        let run = self.ruled_run(&r, params);
        self.ruling.pop();
        match run {
            Ok(mut done) => {
                if alone {
                    let c = self.execute("COMMIT")?;
                    done.generation = c.generation;
                    done.pages_written += c.pages_written;
                    done.pages_reused += c.pages_reused;
                }
                Ok(done)
            }
            Err(e) => {
                if alone {
                    let _ = self.execute("ROLLBACK");
                } else if self.ruling.is_empty() && !self.aborted {
                    self.failed()?;
                }
                Err(e)
            }
        }
    }

    /// The relation's columns: each name, its type as `format_type` writes it, and its default.
    fn ruled_columns(&mut self, key: &str) -> Result<Vec<(String, String, Option<String>)>> {
        let (schema, name) = key.rsplit_once('.').unwrap_or(("", key));
        let regclass = match schema.is_empty() {
            true => quoted(name),
            false => format!("{}.{}", quoted(schema), quoted(name)),
        };
        let sql = format!(
            "SELECT a.attname, format_type(a.atttypid, a.atttypmod), CASE WHEN a.attidentity <> '' \
             THEN 'nextval(' || quote_literal(pg_get_serial_sequence(a.attrelid::regclass::text, \
             a.attname)) || '::regclass)' WHEN a.attgenerated = '' \
             THEN pg_get_expr(d.adbin, d.adrelid) END FROM pg_attribute a LEFT JOIN pg_attrdef d \
             ON d.adrelid = a.attrelid AND d.adnum = a.attnum WHERE a.attrelid = '{}'::regclass \
             AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum",
            regclass.replace('\'', "''")
        );
        let (b, _) = self.ask_given(&sql, None, &[])?;
        Ok(self
            .text_of(&b)?
            .into_iter()
            .map(|mut r| {
                let d = r.pop().flatten();
                let ty = r.pop().flatten().unwrap_or_default();
                (r.pop().flatten().unwrap_or_default(), ty, d)
            })
            .collect())
    }

    /// The width of an INSERT's source, where its select list does not say it.
    fn ruled_width(&mut self, source: &str, params: &[Option<String>]) -> Result<usize> {
        let (b, _) = self.ask_given(&format!("SELECT * FROM ({source}) AS \"?in\" LIMIT 0"), None, params)?;
        Ok(b.num_columns())
    }

    fn ruled_met(
        &mut self,
        r: &Ruled,
        columns: &[(String, String, Option<String>)],
        params: &[Option<String>],
    ) -> Result<Met> {
        let cast = |e: &str, ty: &str| format!("CAST({e} AS {ty})");
        match &r.statement {
            Statement::Insert(i) => {
                let source = i.source.as_deref().map(super::image::written);
                let width = match &i.source {
                    None => 0,
                    Some(q) => match &*q.body {
                        SetExpr::Values(v) => v.rows.first().map_or(0, |r| r.content.len()),
                        SetExpr::Select(s)
                            if !s.projection.iter().any(|p| {
                                matches!(
                                    p,
                                    sqlparser::ast::SelectItem::Wildcard(_)
                                        | sqlparser::ast::SelectItem::QualifiedWildcard(..)
                                )
                            }) =>
                        {
                            s.projection.len()
                        }
                        _ => self.ruled_width(source.as_deref().unwrap_or(""), params)?,
                    },
                };
                // The columns it names, in order, or the relation's first ones.
                let named: Vec<String> = match i.columns.is_empty() {
                    true => columns.iter().take(width).map(|c| c.0.clone()).collect(),
                    false => i.columns.iter().filter_map(last_of).collect(),
                };
                if source.is_some() && width > named.len() {
                    return Err(Error::coded("42601", "INSERT has more expressions than target columns"));
                }
                if source.is_some() && width < named.len() {
                    return Err(Error::coded("42601", "INSERT has more target columns than expressions"));
                }
                let mut new = Vec::new();
                for (c, ty, d) in columns {
                    let e = match named.iter().position(|n| n == c) {
                        Some(p) if source.is_some() => cast(&format!("\"?in\".\"?{}\"", p + 1), ty),
                        _ => cast(d.as_deref().unwrap_or("NULL"), ty),
                    };
                    new.push((c.clone(), e));
                }
                let list = new
                    .iter()
                    .map(|(c, e)| format!("{e} AS {}", quoted(&format!("new {c}"))))
                    .collect::<Vec<_>>()
                    .join(", ");
                let names = (1..=width).map(|p| format!("\"?{p}\"")).collect::<Vec<_>>().join(", ");
                let derived = match &source {
                    Some(s) => format!("(SELECT {list} FROM ({s}) AS \"?in\"({names})) AS \"?rule\""),
                    None => format!("(SELECT {list}) AS \"?rule\""),
                };
                let listed = (0..width)
                    .map(|p| {
                        let at = format!("\"?in\".\"?{}\"", p + 1);
                        match named.get(p).and_then(|n| columns.iter().find(|c| &c.0 == n)) {
                            Some((_, ty, _)) => cast(&at, ty),
                            None => at,
                        }
                    })
                    .collect();
                Ok(Met {
                    derived,
                    narrowed: true,
                    new,
                    alias: String::new(),
                    source: source.map(|s| (s, width)),
                    listed,
                })
            }
            Statement::Update(u) => {
                let alias = alias_of(&u.table.relation, &r.name);
                let mut set = Vec::new();
                for a in &u.assignments {
                    match &a.target {
                        AssignmentTarget::ColumnName(n) => {
                            set.push((last_of(n).unwrap_or_default(), super::image::written(&a.value)))
                        }
                        AssignmentTarget::Tuple(_) => {
                            return Err(Error::new(format!(
                                "UPDATE on {} is refused: a rule acts on it, and the snail runs a \
                                 rule over an UPDATE setting a list of columns at once by none",
                                r.name
                            )))
                        }
                    }
                }
                let mut new = Vec::new();
                for (c, ty, _) in columns {
                    let e = match set.iter().rev().find(|(n, _)| n == c) {
                        Some((_, v)) => cast(&format!("({v})"), ty),
                        None => format!("{}.{}", quoted(&alias), quoted(c)),
                    };
                    new.push((c.clone(), e));
                }
                let from = match &u.from {
                    Some(UpdateTableFromKind::AfterSet(f) | UpdateTableFromKind::BeforeSet(f)) => {
                        f.iter().map(|t| format!(", {}", super::image::written(t))).collect::<String>()
                    }
                    None => String::new(),
                };
                let narrowed = u.selection.is_some() || u.from.is_some();
                Ok(self.ruled_old(columns, &alias, &super::image::written(&u.table), &from, &u.selection, new, narrowed))
            }
            Statement::Delete(d) => {
                let (FromTable::WithFromKeyword(t) | FromTable::WithoutKeyword(t)) = &d.from;
                let table = &t[0];
                let alias = alias_of(&table.relation, &r.name);
                let from = d
                    .using
                    .iter()
                    .flatten()
                    .map(|t| format!(", {}", super::image::written(t)))
                    .collect::<String>();
                let narrowed = d.selection.is_some() || d.using.is_some();
                Ok(self.ruled_old(columns, &alias, &super::image::written(table), &from, &d.selection, Vec::new(), narrowed))
            }
            _ => Err(Error::new("no write")),
        }
    }

    /// An UPDATE's or a DELETE's rows: `old` each column of its relation, `new` as given.
    #[allow(clippy::too_many_arguments)]
    fn ruled_old(
        &self,
        columns: &[(String, String, Option<String>)],
        alias: &str,
        table: &str,
        from: &str,
        selection: &Option<Expr>,
        new: Vec<(String, String)>,
        narrowed: bool,
    ) -> Met {
        let mut list: Vec<String> = columns
            .iter()
            .map(|(c, _, _)| format!("{}.{} AS {}", quoted(alias), quoted(c), quoted(&format!("old {c}"))))
            .collect();
        list.extend(new.iter().map(|(c, e)| format!("{e} AS {}", quoted(&format!("new {c}")))));
        let filter = selection.as_ref().map(|s| format!(" WHERE {}", super::image::written(s))).unwrap_or_default();
        Met {
            derived: format!("(SELECT {} FROM {table}{from}{filter}) AS \"?rule\"", list.join(", ")),
            narrowed,
            new,
            alias: alias.to_string(),
            source: None,
            listed: Vec::new(),
        }
    }

    fn ruled_run(&mut self, r: &Ruled, params: &[Option<String>]) -> Result<Done> {
        let word = match r.event {
            '3' => "INSERT",
            '2' => "UPDATE",
            _ => "DELETE",
        };
        let unconditional = r.rules.iter().any(|x| x.instead && x.qual.is_none());
        let conditional: Vec<&Rule> = r.rules.iter().filter(|x| x.instead && x.qual.is_some()).collect();
        let returning = match &r.statement {
            Statement::Insert(i) => i.returning.is_some(),
            Statement::Update(u) => u.returning.is_some(),
            Statement::Delete(d) => d.returning.is_some(),
            _ => false,
        };
        if returning && (unconditional || !conditional.is_empty()) {
            let instead_returns = r
                .rules
                .iter()
                .filter(|x| x.instead && x.qual.is_none())
                .flat_map(|x| &x.actions)
                .any(|a| a.to_ascii_uppercase().contains("RETURNING"));
            if !instead_returns {
                return Err(Error::coded(
                    "0A000",
                    format!(
                        "cannot perform {word} RETURNING on relation \"{}\"\nHINT:  You need an \
                         unconditional ON {word} DO INSTEAD rule with a RETURNING clause.",
                        r.name
                    ),
                ));
            }
        }
        if returning && r.rules.iter().flat_map(|x| &x.actions).filter(|a| returns(a)).count() > 1 {
            return Err(Error::coded("0A000", "cannot have RETURNING lists in multiple rules"));
        }
        if r.view
            && !unconditional
            && !conditional.is_empty()
            && !fired::instead_stands(&self.catalog, &r.key, event_of(r.event))
        {
            let (verb, hint) = match r.event {
                '3' => ("insert into", "inserting into"),
                '2' => ("update", "updating"),
                _ => ("delete from", "deleting from"),
            };
            return Err(Error::coded(
                "55000",
                format!(
                    "cannot {verb} view \"{}\"\nDETAIL:  Views with conditional DO INSTEAD rules \
                     are not automatically updatable.\nHINT:  To enable {hint} the view, provide \
                     an INSTEAD OF {word} trigger or an unconditional ON {word} DO INSTEAD rule.",
                    r.name
                ),
            ));
        }
        let columns = self.ruled_columns(&r.key)?;
        let met = self.ruled_met(r, &columns, params)?;
        // Each rule's actions, in turn.
        // The write's RETURNING read through the one action returning, the others' dropped.
        let mut actions = Vec::new();
        for rule in &r.rules {
            for a in &rule.actions {
                let (text, kind) = action(a, rule.qual.as_deref(), &met, r.event)?;
                let through = returning && returns(a);
                let text = match through {
                    true => {
                        let (through, select) = self.returned_through(r, &text, "?ret")?;
                        format!("WITH \"?ret\" AS ({through}) {select}")
                    }
                    false => unreturned(&text)?,
                };
                actions.push((text, kind, rule.instead, through));
            }
        }
        let mut answer = None;
        // The write itself: whole, kept to the rows no conditional INSTEAD takes, or left out.
        let original = match (unconditional, conditional.is_empty()) {
            (true, _) => None,
            (false, true) => Some(r.sql.clone()),
            (false, false) => Some(inverted(r, &conditional, &met)?),
        };
        let mut done: Option<Done> = None;
        let mut last_instead = None;
        let mut notices = Vec::new();
        let first = r.event == '3';
        if first {
            if let Some(o) = &original {
                done = Some(self.ruled_original(o, params)?);
            }
        }
        for (text, kind, instead, through) in &actions {
            let d = self.execute_with(text, params)?;
            notices.extend(d.notices.iter().cloned());
            let rows = match through {
                true => d.answer.as_ref().map_or(0, |b| b.num_rows() as u64),
                false => d.rows,
            };
            if *instead && *kind == r.event {
                last_instead = Some(rows);
            }
            if *through {
                answer = d.answer;
            }
        }
        if !first {
            if let Some(o) = &original {
                done = Some(self.ruled_original(o, params)?);
            }
        }
        let mut done = done.unwrap_or_else(|| Done {
            rows: last_instead.unwrap_or(0),
            answer,
            ..Default::default()
        });
        done.statement = word;
        done.notices.extend(notices);
        Ok(done)
    }

    /// The write itself, its rules applied.
    fn ruled_original(&mut self, sql: &str, params: &[Option<String>]) -> Result<Done> {
        let instead = {
            let _zoned = self.in_zone();
            instead(&self.catalog, sql)?
        };
        if let Some(i) = instead {
            return self.instead_run(&i, params);
        }
        let _applied = crate::ddl::rules::ruling(self.replica_role(), true);
        self.executed_with(sql, params)
    }

    /// A write on a view its INSTEAD OF triggers take, as 18.6 runs it: the view's BEFORE statement
    /// triggers, each row it meets handed to its INSTEAD OF triggers in the order of their names,
    /// then its AFTER statement triggers; nothing written. A trigger acting refuses as its function
    /// does; where none acts under the session's role, each row counts as done and RETURNING reads
    /// it.
    pub(super) fn instead_fired(&mut self, r: Ruled, params: &[Option<String>]) -> Result<Done> {
        if self.aborted {
            return Err(Error::new(super::change::ABORTED));
        }
        let run = self.instead_run(&r, params);
        if run.is_err() && self.begun.is_some() && !self.aborted && self.ruling.is_empty() {
            self.failed()?;
        }
        run
    }

    fn instead_run(&mut self, r: &Ruled, params: &[Option<String>]) -> Result<Done> {
        let replica = self.replica_role();
        let event = event_of(r.event);
        let columns = self.ruled_columns(&r.key)?;
        let met = self.ruled_met(r, &columns, params)?;
        let (returning, alias, set) = match &r.statement {
            Statement::Insert(i) => (
                &i.returning,
                i.table_alias.as_ref().map_or(r.name.clone(), |a| folded(&a.alias)),
                Vec::new(),
            ),
            Statement::Update(u) => (
                &u.returning,
                alias_of(&u.table.relation, &r.name),
                u.assignments
                    .iter()
                    .filter_map(|a| match &a.target {
                        AssignmentTarget::ColumnName(n) => last_of(n),
                        AssignmentTarget::Tuple(t) => t.iter().filter_map(last_of).next(),
                    })
                    .collect(),
            ),
            Statement::Delete(d) => {
                let (FromTable::WithFromKeyword(t) | FromTable::WithoutKeyword(t)) = &d.from;
                (&d.returning, alias_of(&t[0].relation, &r.name), Vec::new())
            }
            _ => return Err(Error::new("no write")),
        };
        let set: Vec<&str> = set.iter().map(String::as_str).collect();
        self.view_statement_fired(&r.key, event, Timing::Before, &set, replica, params)?;
        let first = fired::on_relation(&self.catalog, &r.key, (event, true, Timing::Instead), &set, replica)
            .first()
            .and_then(|t| fired::refused_at(t, event, true, Timing::Instead));
        if let Some(refused) = first {
            let (b, _) = self.ask_given(&format!("SELECT * FROM {} LIMIT 1", met.derived), None, params)?;
            if b.num_rows() > 0 {
                return Err(refused);
            }
        }
        // Each row as the trigger is handed it: an INSERT's or an UPDATE's new row, a DELETE's old.
        let side = match event {
            Event::Delete => "old",
            _ => "new",
        };
        let row = columns
            .iter()
            .map(|(c, _, _)| format!("{} AS {}", quoted(&format!("{side} {c}")), quoted(c)))
            .collect::<Vec<_>>()
            .join(", ");
        let rows = format!("(SELECT {row} FROM {}) AS {}", met.derived, quoted(&alias));
        let (answer, count) = match returning {
            Some(items) => {
                let list = items.iter().map(super::image::written).collect::<Vec<_>>().join(", ");
                let (b, _) = self.ask_given(&format!("SELECT {list} FROM {rows}"), None, params)?;
                let n = b.num_rows() as u64;
                (Some(b), n)
            }
            None => {
                // Each row's values made, as the trigger would be handed them.
                let (b, _) = self.ask_given(&format!("SELECT * FROM {rows}"), None, params)?;
                (None, b.num_rows() as u64)
            }
        };
        self.view_statement_fired(&r.key, event, Timing::After, &set, replica, params)?;
        Ok(Done {
            statement: match event {
                Event::Insert => "INSERT",
                Event::Update => "UPDATE",
                _ => "DELETE",
            },
            rows: count,
            answer,
            ..Default::default()
        })
    }

    /// A view's statement triggers of an event at one time fired: each whose WHEN holds refuses, as
    /// each of the three functions refuses for a statement.
    fn view_statement_fired(
        &mut self,
        key: &str,
        event: Event,
        timing: Timing,
        set: &[&str],
        replica: bool,
        params: &[Option<String>],
    ) -> Result<()> {
        let fired: Vec<_> = fired::on_relation(&self.catalog, key, (event, false, timing), set, replica)
            .into_iter()
            .cloned()
            .collect();
        for t in fired {
            if let Some(when) = &t.when {
                let (b, _) = self.ask_given(&format!("SELECT 1 WHERE ({when})"), None, params)?;
                if b.num_rows() == 0 {
                    continue;
                }
            }
            if let Some(e) = fired::refused_at(&t, event, false, timing) {
                return Err(e);
            }
        }
        Ok(())
    }
}

/// The alias a write gives its relation, or its own name.
fn alias_of(relation: &TableFactor, name: &str) -> String {
    match relation {
        TableFactor::Table { alias: Some(a), .. } => folded(&a.name),
        _ => name.to_string(),
    }
}

/// The name a write's relation is read by inside it: its alias, or its own name's last part.
fn named_by(relation: &TableFactor) -> String {
    match relation {
        TableFactor::Table { alias: Some(a), .. } => folded(&a.name),
        TableFactor::Table { name, .. } => last_of(name).unwrap_or_default(),
        _ => String::new(),
    }
}

/// An action's references to its own relation, each read on one side of its rows: `old.c` or
/// `new.c`. A bare column is read so only outside the subqueries it holds.
struct OnSide<'a> {
    side: &'a str,
    names: &'a [String],
    own: &'a [String],
    depth: usize,
}

impl sqlparser::ast::VisitorMut for OnSide<'_> {
    type Break = ();

    fn pre_visit_query(&mut self, _: &mut sqlparser::ast::Query) -> ControlFlow<()> {
        self.depth += 1;
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, _: &mut sqlparser::ast::Query) -> ControlFlow<()> {
        self.depth -= 1;
        ControlFlow::Continue(())
    }

    fn post_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
        let column = match &*e {
            Expr::Identifier(c) if self.depth == 0 && self.own.contains(&folded(c)) => Some(c.clone()),
            Expr::CompoundIdentifier(p) => match p.as_slice() {
                [q, c] if q.quote_style.is_none() && matches!(folded(q).as_str(), "old" | "new") => {
                    Some(c.clone())
                }
                [q, c] | [_, q, c] if self.names.contains(&folded(q)) => Some(c.clone()),
                _ => None,
            },
            _ => None,
        };
        if let Some(c) = column {
            *e = Expr::CompoundIdentifier(vec![Ident::new(self.side), c]);
        }
        ControlFlow::Continue(())
    }
}

/// A rule's action over the rows the write meets: its `old` and `new` read from `"?rule"`, its
/// rows joined with them, the rule's WHERE beside its own; and the event it is.
fn action(text: &str, qual: Option<&str>, met: &Met, event: char) -> Result<(String, char)> {
    let mut parsed = super::image::parse_sql(text)?;
    if parsed.len() != 1 {
        return Err(Error::new("a rule's action is one statement"));
    }
    let mut st = parsed.remove(0);
    let to = |which: &str, c: &str| expr(&format!("\"?rule\".{}", quoted(&format!("{which} {c}"))));
    // An INSERT's RETURNING reads its own `old` and `new`.
    let own = match &mut st {
        Statement::Insert(i) => i.returning.take(),
        _ => None,
    };
    let mut used = referred(&mut st, &to)?;
    if let (Statement::Insert(i), Some(r)) = (&mut st, own) {
        i.returning = Some(r);
    }
    let qual = match qual {
        Some(q) => {
            let mut e = expr(q)?;
            used |= referred(&mut e, &to)?;
            Some(e)
        }
        None => None,
    };
    // An UPDATE's or a DELETE's action naming neither, under a write that reads nothing past its
    // relation, runs once, as 18.6 joins no row to it.
    let rows = match used || event == '3' || met.narrowed {
        true => met.derived.clone(),
        false => "(SELECT 1 AS \"?one\") AS \"?rule\"".to_string(),
    };
    let item = from_item(&rows)?;
    let kind = match &mut st {
        Statement::Insert(i) => {
            let Some(q) = i.source.as_mut() else {
                return Err(Error::new("a rule's INSERT … DEFAULT VALUES is not read"));
            };
            match &mut *q.body {
                SetExpr::Values(v) => {
                    // Each row of its VALUES a SELECT over the rows met, the rest of the INSERT as
                    // written: its columns, its alias, ON CONFLICT and RETURNING.
                    let filter = qual.as_ref().map(|q| format!(" WHERE {}", super::image::written(q))).unwrap_or_default();
                    let selects: Vec<String> = v
                        .rows
                        .iter()
                        .map(|row| {
                            let list = row.content.iter().map(super::image::written).collect::<Vec<_>>();
                            format!("SELECT {} FROM {rows}{filter}", list.join(", "))
                        })
                        .collect();
                    match super::image::parse_sql(&selects.join(" UNION ALL "))?.pop() {
                        Some(Statement::Query(made)) => *q = made,
                        _ => return Err(Error::new("a rule's VALUES is not read")),
                    }
                }
                SetExpr::Select(s) => {
                    s.from.insert(0, item);
                    if let Some(q) = qual {
                        s.selection = Some(and(s.selection.take(), q));
                    }
                }
                _ => {
                    return Err(Error::coded(
                        "0A000",
                        "conditional UNION/INTERSECT/EXCEPT statements are not implemented",
                    ))
                }
            }
            '3'
        }
        Statement::Update(u) => {
            match &mut u.from {
                Some(UpdateTableFromKind::AfterSet(f) | UpdateTableFromKind::BeforeSet(f)) => {
                    f.insert(0, item)
                }
                None => u.from = Some(UpdateTableFromKind::AfterSet(vec![item])),
            }
            if let Some(q) = qual {
                u.selection = Some(and(u.selection.take(), q));
            }
            '2'
        }
        Statement::Delete(d) => {
            d.using.get_or_insert_with(Vec::new).insert(0, item);
            if let Some(q) = qual {
                d.selection = Some(and(d.selection.take(), q));
            }
            '4'
        }
        Statement::Query(q) => match &mut *q.body {
            SetExpr::Select(s) => {
                s.from.insert(0, item);
                if let Some(q) = qual {
                    s.selection = Some(and(s.selection.take(), q));
                }
                '1'
            }
            _ => {
                return Err(Error::coded(
                    "0A000",
                    "conditional UNION/INTERSECT/EXCEPT statements are not implemented",
                ))
            }
        },
        other => {
            return Err(Error::new(format!(
                "a rule's action {} is not run by the snail",
                other.to_string().split_whitespace().next().unwrap_or_default()
            )))
        }
    };
    Ok((super::image::written(&st), kind))
}

/// The write kept to the rows no conditional INSTEAD rule takes: each rule's WHERE, read inside the
/// write, not true.
fn inverted(r: &Ruled, conditional: &[&Rule], met: &Met) -> Result<String> {
    let to = |which: &str, c: &str| match which {
        "new" => match met.new.iter().find(|(n, _)| n == c) {
            Some((_, e)) => expr(e),
            None => Err(Error::coded("42703", format!("column new.{c} does not exist"))),
        },
        _ => expr(&format!("{}.{}", quoted(&met.alias), quoted(c))),
    };
    let mut kept = None;
    for rule in conditional {
        let mut q = expr(rule.qual.as_deref().unwrap_or("true"))?;
        referred(&mut q, &to)?;
        kept = Some(and(kept, Expr::IsNotTrue(Box::new(Expr::Nested(Box::new(q))))));
    }
    let kept = kept.unwrap_or(Expr::Value(sqlparser::ast::Value::Boolean(true).into()));
    let mut st = r.statement.clone();
    match &mut st {
        Statement::Insert(i) => {
            let Some((source, width)) = &met.source else {
                return Ok(format!("{} WHERE false", r.sql));
            };
            let names = (1..=*width).map(|p| format!("\"?{p}\"")).collect::<Vec<_>>().join(", ");
            let returning = i
                .returning
                .as_ref()
                .map(|r| {
                    format!(" RETURNING {}", r.iter().map(super::image::written).collect::<Vec<_>>().join(", "))
                })
                .unwrap_or_default();
            let columns = match i.columns.is_empty() {
                true => String::new(),
                false => format!(
                    " ({})",
                    i.columns.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(", ")
                ),
            };
            Ok(format!(
                "INSERT INTO {}{columns} SELECT {} FROM ({source}) AS \"?in\"({names}) WHERE \
                 {kept}{returning}",
                i.table,
                met.listed.join(", "),
                kept = super::image::written(&kept),
            ))
        }
        Statement::Update(u) => {
            u.selection = Some(and(u.selection.take(), kept));
            Ok(super::image::written(&st))
        }
        Statement::Delete(d) => {
            d.selection = Some(and(d.selection.take(), kept));
            Ok(super::image::written(&st))
        }
        _ => Err(Error::new("no write")),
    }
}

/// Whether a statement is a write with RETURNING.
fn returns(text: &str) -> bool {
    match super::image::parse_sql(text).ok().and_then(|mut p| p.pop()) {
        Some(Statement::Insert(i)) => i.returning.is_some(),
        Some(Statement::Update(u)) => u.returning.is_some(),
        Some(Statement::Delete(d)) => d.returning.is_some(),
        _ => false,
    }
}

/// A rule's action without its RETURNING, as 18.6 drops it where the write returns nothing through
/// it.
fn unreturned(text: &str) -> Result<String> {
    if !returns(text) {
        return Ok(text.to_string());
    }
    let mut st = super::image::parse_sql(text)?.remove(0);
    match &mut st {
        Statement::Insert(i) => i.returning = None,
        Statement::Update(u) => u.returning = None,
        Statement::Delete(d) => d.returning = None,
        _ => {}
    }
    Ok(st.to_string())
}

/// The write's RETURNING list and its name for its relation.
fn returning_of(r: &Ruled) -> Option<(&Vec<sqlparser::ast::SelectItem>, String)> {
    match &r.statement {
        Statement::Insert(i) => {
            let alias = i.table_alias.as_ref().map_or(r.name.clone(), |a| folded(&a.alias));
            i.returning.as_ref().map(|l| (l, alias))
        }
        Statement::Update(u) => {
            u.returning.as_ref().map(|l| (l, alias_of(&u.table.relation, &r.name)))
        }
        Statement::Delete(d) => {
            let (FromTable::WithFromKeyword(t) | FromTable::WithoutKeyword(t)) = &d.from;
            let alias = t.first().map_or(r.name.clone(), |t| alias_of(&t.relation, &r.name));
            d.returning.as_ref().map(|l| (l, alias))
        }
        _ => None,
    }
}

/// What a write its rules act on becomes where it must be one statement: the write itself (or kept
/// to the rows no conditional INSTEAD rule takes), the one action an unconditional INSTEAD rule puts
/// in its place, or nothing.
enum One {
    Kept(String),
    Action { text: String, kind: char, raw: String },
    Nothing,
}

/// A WITH query's text put back into a WITH.
fn cte_query(text: &str) -> Result<Box<sqlparser::ast::Query>> {
    match super::image::parse_sql(&format!("WITH \"?x\" AS ({text}) SELECT 1"))?.pop() {
        Some(Statement::Query(mut q)) => match q.with.as_mut() {
            Some(w) if w.cte_tables.len() == 1 => Ok(w.cte_tables.remove(0).query),
            _ => Err(Error::new("a WITH query")),
        },
        _ => Err(Error::new("a WITH query")),
    }
}

/// A write's text, where a set expression is one.
fn write_text(body: &SetExpr) -> Option<String> {
    match body {
        SetExpr::Insert(s) | SetExpr::Update(s) | SetExpr::Delete(s) => Some(s.to_string()),
        _ => None,
    }
}

impl Snail {
    /// The one statement a write's rules make of it, where they make one or none.
    fn ruled_one(&mut self, r: &Ruled, params: &[Option<String>]) -> Result<One> {
        let unconditional = r.rules.iter().any(|x| x.instead && x.qual.is_none());
        let conditional: Vec<&Rule> = r.rules.iter().filter(|x| x.instead && x.qual.is_some()).collect();
        let columns = self.ruled_columns(&r.key)?;
        let met = self.ruled_met(r, &columns, params)?;
        if !unconditional {
            return Ok(One::Kept(match conditional.is_empty() {
                true => r.sql.clone(),
                false => inverted(r, &conditional, &met)?,
            }));
        }
        let Some((rule, raw)) = r.rules.iter().flat_map(|x| x.actions.iter().map(move |a| (x, a))).next() else {
            return Ok(One::Nothing);
        };
        let (text, kind) = action(raw, rule.qual.as_deref(), &met, r.event)?;
        let text = match returning_of(r) {
            Some(_) => text,
            None => unreturned(&text)?,
        };
        Ok(One::Action {
            text,
            kind,
            raw: raw.clone(),
        })
    }

    /// A write's RETURNING read through its rule's action returning, as 18.6 reads each of the
    /// write's columns from the action's list in its place: the action, its list named by the
    /// relation's columns in order, then each `old.c` and `new.c` the write names as the entry for
    /// `c` read on that side of the action's own rows, as the WITH query `name`; and the write's
    /// list read over it by the write's name for its relation. The action's text, and the write's
    /// list over it.
    fn returned_through(
        &mut self,
        r: &Ruled,
        text: &str,
        name: &str,
    ) -> Result<(String, String)> {
        use sqlparser::ast::{OnConflictAction, SelectItem, SelectItemQualifiedWildcardKind as Kind};
        let refused = |what: &str| {
            Error::new(format!(
                "RETURNING on {} is refused: a rule's action returns its rows, and the snail does not \
                 read {what}",
                r.name
            ))
        };
        let Some((items, alias)) = returning_of(r) else {
            return Err(refused("a write without RETURNING"));
        };
        let columns = self.ruled_columns(&r.key)?;
        let named = |c: &str| columns.iter().any(|(n, _, _)| n == c);
        // `old` and `new` name the write's rows before and after, where its relation is not read by
        // either name.
        let side_of = |q: &Ident| -> Option<String> {
            let n = folded(q);
            (q.quote_style.is_none() && (n == "old" || n == "new") && n != alias).then_some(n)
        };
        let starred = |item: &SelectItem| -> Option<String> {
            match item {
                SelectItem::QualifiedWildcard(Kind::ObjectName(n), _) => match n.0.as_slice() {
                    [p] => p.as_ident().and_then(side_of),
                    _ => None,
                },
                _ => None,
            }
        };
        let mut sides: Vec<(String, String)> = Vec::new();
        let mut missing = None;
        let _ = sqlparser::ast::visit_expressions(items, |e| {
            if let Expr::CompoundIdentifier(p) = e {
                if let [q, c] = p.as_slice() {
                    if let Some(s) = side_of(q) {
                        let c = folded(c);
                        if !named(&c) {
                            missing = Some(format!("{s}.{c}"));
                            return ControlFlow::Break(());
                        }
                        if !sides.contains(&(s.clone(), c.clone())) {
                            sides.push((s, c));
                        }
                    }
                }
            }
            ControlFlow::Continue(())
        });
        if let Some(m) = missing {
            return Err(Error::coded("42703", format!("column {m} does not exist")));
        }
        for s in items.iter().filter_map(starred) {
            for (c, _, _) in &columns {
                if !sides.contains(&(s.clone(), c.clone())) {
                    sides.push((s.clone(), c.clone()));
                }
            }
        }
        let mut st = super::image::parse_sql(text)?.remove(0);
        // The names the action reads its own relation by, and whether each side of its rows is
        // there: always, never, or where an INSERT's conflict found a row.
        let (names, old, new) = match &st {
            Statement::Insert(i) => {
                let n = match &i.table_alias {
                    Some(a) => folded(&a.alias),
                    None => match &i.table {
                        TableObject::TableName(n) => last_of(n).unwrap_or_default(),
                        _ => String::new(),
                    },
                };
                let updated = matches!(&i.on, Some(OnInsert::OnConflict(c)) if matches!(c.action, OnConflictAction::DoUpdate(_)));
                (vec![n], if updated { None } else { Some(false) }, Some(true))
            }
            Statement::Update(u) => (vec![named_by(&u.table.relation)], Some(true), Some(true)),
            Statement::Delete(d) => {
                let (FromTable::WithFromKeyword(t) | FromTable::WithoutKeyword(t)) = &d.from;
                (t.first().map(|t| named_by(&t.relation)).into_iter().collect(), Some(true), Some(false))
            }
            _ => (Vec::new(), Some(true), Some(true)),
        };
        let (target, list) = match &mut st {
            Statement::Insert(i) => (i.table.to_string(), i.returning.as_mut()),
            Statement::Update(u) => (u.table.relation.to_string(), u.returning.as_mut()),
            Statement::Delete(d) => {
                let (FromTable::WithFromKeyword(t) | FromTable::WithoutKeyword(t)) = &d.from;
                (t.first().map(|t| t.relation.to_string()).unwrap_or_default(), d.returning.as_mut())
            }
            _ => (String::new(), None),
        };
        let Some(list) = list else {
            return Err(refused("an action without RETURNING"));
        };
        let target_key = {
            let _zoned = self.in_zone();
            let target = target.split_whitespace().next().unwrap_or_default().to_string();
            self.catalog.relation_key(&target)
        };
        let own = match &target_key {
            Some(key) => self.ruled_columns(key)?.into_iter().map(|(c, _, _)| c).collect(),
            None => Vec::new(),
        };
        // The action's `*`, its own relation's columns.
        let mut expanded = Vec::new();
        for item in list.drain(..) {
            match item {
                SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => expanded.push(e),
                SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(..) => {
                    if target_key.is_none() {
                        return Err(refused("this action's RETURNING"));
                    }
                    for c in &own {
                        expanded.push(Expr::Identifier(Ident::with_quote('"', c)));
                    }
                }
                _ => return Err(refused("this action's RETURNING")),
            }
        }
        if expanded.len() != columns.len() {
            return Err(Error::coded("42P17", "RETURNING list has too few entries"));
        }
        // Each side's entry: every reference to the action's relation read on that side, and the
        // whole NULL where that side holds no row.
        let mut extra = Vec::new();
        for (s, c) in &sides {
            let at = columns.iter().position(|(n, _, _)| n == c).unwrap_or_default();
            let mut e = expanded[at].clone();
            let mut on = OnSide {
                side: s,
                names: &names,
                own: &own,
                depth: 0,
            };
            let _ = sqlparser::ast::VisitMut::visit(&mut e, &mut on);
            let mut bare = &e;
            while let Expr::Nested(inner) = bare {
                bare = inner;
            }
            let plain = matches!(bare, Expr::CompoundIdentifier(p) if p.len() == 2 && p[0].quote_style.is_none() && p[0].value == *s);
            let there = match s.as_str() {
                "old" => old,
                _ => new,
            };
            let e = match (plain, there) {
                (true, _) | (_, Some(true)) => e,
                (false, Some(false)) => expr(&format!("CASE WHEN false THEN ({e}) END"))?,
                (false, None) => expr(&format!("CASE WHEN {s}.ctid IS NOT NULL THEN ({e}) END"))?,
            };
            // Of the column's type, as 18.6 reads the action's list in the relation's row type.
            let e = expr(&format!("CAST(({e}) AS {})", columns[at].1))?;
            extra.push(SelectItem::ExprWithAlias {
                expr: e,
                alias: Ident::with_quote('"', format!("?{s} {c}")),
            });
        }
        let mut typed = Vec::with_capacity(expanded.len());
        for (e, (c, ty, _)) in expanded.into_iter().zip(&columns) {
            typed.push(SelectItem::ExprWithAlias {
                expr: expr(&format!("CAST(({e}) AS {ty})"))?,
                alias: Ident::with_quote('"', c),
            });
        }
        *list = typed.into_iter().chain(extra).collect();
        // The write's list, its `old.c` and `new.c` read from their entries.
        let entry = |s: &str, c: &str| format!("{}.{}", quoted(&alias), quoted(&format!("?{s} {c}")));
        let mut read = Vec::new();
        for item in items {
            if let Some(s) = starred(item) {
                read.extend(columns.iter().map(|(c, _, _)| format!("{} AS {}", entry(&s, c), quoted(c))));
                continue;
            }
            // Its relation's `*`, the relation's columns alone.
            let whole = match item {
                SelectItem::Wildcard(_) => true,
                SelectItem::QualifiedWildcard(Kind::ObjectName(n), _) => last_of(n).is_some_and(|n| n == alias),
                _ => false,
            };
            if whole {
                read.extend(columns.iter().map(|(c, _, _)| format!("{}.{}", quoted(&alias), quoted(c))));
                continue;
            }
            if let SelectItem::UnnamedExpr(Expr::CompoundIdentifier(p)) = item {
                if let [q, c] = p.as_slice() {
                    if let Some(s) = side_of(q) {
                        read.push(format!("{} AS {}", entry(&s, &folded(c)), quoted(&folded(c))));
                        continue;
                    }
                }
            }
            let mut item = item.clone();
            let _ = sqlparser::ast::visit_expressions_mut(&mut item, |e| {
                if let Expr::CompoundIdentifier(p) = e {
                    if let [q, c] = p.as_slice() {
                        if let Some(s) = side_of(q) {
                            *e = Expr::CompoundIdentifier(vec![
                                Ident::with_quote('"', &alias),
                                Ident::with_quote('"', format!("?{s} {}", folded(c))),
                            ]);
                        }
                    }
                }
                ControlFlow::<()>::Continue(())
            });
            read.push(item.to_string());
        }
        Ok((st.to_string(), format!("SELECT {} FROM {} AS {}", read.join(", "), quoted(name), quoted(&alias))))
    }

    /// A rule's action returning its rows, as the WITH query `name` placed before the query that
    /// reads it; refused by name where rules act on the action itself.
    fn hoisted(
        &mut self,
        r: &Ruled,
        action: &str,
        name: &str,
        replica: bool,
    ) -> Result<sqlparser::ast::Cte> {
        let acted = {
            let _zoned = self.in_zone();
            read(&self.catalog, action, replica)?.is_some()
        };
        if acted {
            return Err(Error::new(format!(
                "RETURNING on {} is refused: its rule's action returns its rows from a relation a rule \
                 acts on, inside a WITH, which the snail does not read",
                r.name
            )));
        }
        match super::image::parse_sql(&format!("WITH {} AS ({action}) SELECT 1", quoted(name)))?.pop() {
            Some(Statement::Query(mut h)) => match h.with.as_mut() {
                Some(w) if w.cte_tables.len() == 1 => Ok(w.cte_tables.remove(0)),
                _ => Err(Error::new("a WITH query")),
            },
            _ => Err(Error::new("a WITH query")),
        }
    }

    /// A statement holding a WITH whose writes rules act on, rewritten as 18.6's rewriter rewrites
    /// it: each write in its WITH put in its place by the one statement its rules make of it, then
    /// its own write by its one statement (its WITH kept before it) or by none; the whole run as one
    /// statement. None where no rule acts on a write it holds.
    pub(super) fn ruled_with(&mut self, sql: &str, params: &[Option<String>]) -> Result<Option<Done>> {
        if self.catalog.rules.is_empty() {
            return Ok(None);
        }
        let Ok(mut parsed) = super::image::parse_sql(sql) else {
            return Ok(None);
        };
        if parsed.len() != 1 {
            return Ok(None);
        }
        let Statement::Query(q) = parsed.remove(0) else {
            return Ok(None);
        };
        let mut q = *q;
        if q.with.is_none() {
            return Ok(None);
        }
        let replica = self.replica_role();
        let ruled = |s: &mut Self, text: &str| -> Result<Option<Ruled>> {
            let _zoned = s.in_zone();
            read(&s.catalog, text, replica)
        };
        let with = q.with.as_mut().expect("a WITH");
        let writes = with.cte_tables.iter().any(|c| write_text(&c.query.body).is_some());
        let mut touched = false;
        let mut kept = Vec::new();
        let mut through = 0;
        for mut cte in std::mem::take(&mut with.cte_tables) {
            let Some(mut text) = write_text(&cte.query.body) else {
                kept.push(cte);
                continue;
            };
            let mut seen = Vec::new();
            while let Some(r) = ruled(self, &text)? {
                touched = true;
                if seen.contains(&(r.key.clone(), r.event)) {
                    break;
                }
                seen.push((r.key.clone(), r.event));
                match self.ruled_one(&r, params)? {
                    One::Kept(t) => {
                        text = t;
                        break;
                    }
                    One::Nothing => {
                        return Err(Error::coded(
                            "0A000",
                            "DO INSTEAD NOTHING rules are not supported for data-modifying statements in WITH",
                        ))
                    }
                    One::Action { text: t, .. } if returning_of(&r).is_some() => {
                        through += 1;
                        let name = format!("?ret{through}");
                        let (action, select) = self.returned_through(&r, &t, &name)?;
                        kept.push(self.hoisted(&r, &action, &name, replica)?);
                        text = select;
                        break;
                    }
                    One::Action { text: t, .. } => text = t,
                }
            }
            cte.query = cte_query(&text)?;
            kept.push(cte);
        }
        with.cte_tables = kept;
        // Its own write.
        let mut nothing = None;
        let mut counted = None;
        if let Some(mut text) = write_text(&q.body) {
            let mut seen = Vec::new();
            while let Some(r) = ruled(self, &text)? {
                touched = true;
                if seen.contains(&(r.key.clone(), r.event)) {
                    break;
                }
                seen.push((r.key.clone(), r.event));
                let word = match r.event {
                    '3' => "INSERT",
                    '2' => "UPDATE",
                    _ => "DELETE",
                };
                counted.get_or_insert((word, r.event, r.event));
                match self.ruled_one(&r, params)? {
                    One::Kept(t) => {
                        text = t;
                        break;
                    }
                    One::Nothing => {
                        nothing = Some(word);
                        break;
                    }
                    One::Action { text: t, kind, raw } => {
                        let select_source = match super::image::parse_sql(&raw)?.pop() {
                            Some(Statement::Insert(i)) => {
                                i.source.as_ref().is_some_and(|s| !matches!(*s.body, SetExpr::Values(_)))
                            }
                            _ => false,
                        };
                        if writes && select_source {
                            return Err(Error::coded(
                                "0A000",
                                "INSERT ... SELECT rule actions are not supported for queries having \
                                 data-modifying statements in WITH",
                            ));
                        }
                        if t.trim_start().to_ascii_uppercase().starts_with("WITH") {
                            return Err(Error::new(format!(
                                "{word} on {} is refused: a rule's action holding a WITH, under a write \
                                 holding one, is not read",
                                r.name
                            )));
                        }
                        if let Some(c) = counted.as_mut() {
                            c.2 = kind;
                        }
                        match returning_of(&r).is_some() {
                            true => {
                                through += 1;
                                let name = format!("?ret{through}");
                                let (action, select) = self.returned_through(&r, &t, &name)?;
                                let h = self.hoisted(&r, &action, &name, replica)?;
                                with.cte_tables.push(h);
                                text = select;
                                break;
                            }
                            false => text = t,
                        }
                    }
                }
            }
            if nothing.is_none() {
                let rewritten = match super::image::parse_sql(&format!("{} {text}", with))?.pop() {
                    Some(Statement::Query(r)) => r,
                    _ => return Err(Error::new("a WITH holding a write")),
                };
                q = *rewritten;
            }
        }
        if !touched {
            return Ok(None);
        }
        if let Some(word) = nothing {
            return Ok(Some(Done {
                statement: word,
                ..Default::default()
            }));
        }
        let text = q.to_string();
        let _applied = crate::ddl::rules::ruling(replica, true);
        let mut done = self.executed_with(&text, params)?;
        if let Some((word, event, kind)) = counted {
            done.rows = match (kind == event, &done.answer) {
                (false, _) => 0,
                (true, Some(b)) if done.statement == "SELECT" => b.num_rows() as u64,
                (true, _) => done.rows,
            };
            done.statement = word;
        }
        Ok(Some(done))
    }
}
