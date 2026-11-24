//! The rows of pg_catalog's tables made by the file's objects deparse does not print, which the
//! tables leave out (`pgcatalog::Unread`): a statement reading such a table is answered without
//! them wherever it reads no value of them, and refused by the object's name where it may.
//!
//! Before the statement, each SELECT whose FROM names such a table is asked again as a probe: its
//! FROM and its conditions, over the tables with a row standing in for each object left out, which
//! holds the values the object's keys give and a mark, its other columns NULL. A condition reading
//! a column a stand-in row does not hold keeps that row, as a value of it read; a stand-in row the
//! probe keeps refuses the statement. A condition that may draw is not asked. The file's relations
//! a FROM names are read beside, in the statement's round. A SELECT inside another that names a
//! relation of those around it is asked beside their FROM and their conditions, and under the
//! condition it stands in. A view of PostgreSQL's or a derived table a SELECT reads is asked so
//! too, with that SELECT's conditions on its columns written into its own where the planner pushes
//! them below its grouping.

use super::relations::Reads;
use crate::catalog::ColumnType;
use crate::pgcatalog::{Relation, Unread};
use crate::{Error, Result};
use sqlparser::ast::{
    BinaryOperator, Cte, Expr, Ident, JoinConstraint, JoinOperator, Query, Select, SelectItem,
    SetExpr, SetOperator, TableFactor, TableWithJoins, Visit, Visitor,
};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

thread_local! {
    /// Whether the statement being read is a probe.
    static PROBING: Cell<bool> = const { Cell::new(false) };
}

/// The column a probe's catalog table holds past its own: each stand-in row's place among its
/// table's objects left out, NULL on every row of the table's own.
const MARK: &str = "snail_unread";

/// Whether the statement being read is a probe, its catalog tables made with their stand-in rows.
pub(super) fn probing() -> bool {
    PROBING.with(Cell::get)
}

/// A catalog table as a probe reads it: its rows, then a row standing in for each object it leaves
/// out, holding the values the object's keys give, and the mark.
pub(super) fn stood_in(mut rel: Relation) -> Relation {
    for r in &mut rel.rows {
        r.push(None);
    }
    for (i, u) in rel.unread.iter().enumerate() {
        let mut row: Vec<Option<String>> = rel
            .names
            .iter()
            .map(|n| u.keys.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone()))
            .collect();
        row.push(Some(i.to_string()));
        rel.rows.push(row);
    }
    rel.names.push(MARK.to_string());
    rel.types.push(ColumnType::Int8);
    if !rel.refused.is_empty() {
        rel.refused.push(None);
    }
    rel
}

/// Refuses a statement by the first object a catalog table it reads leaves out whose rows it may
/// read a value of: `unread` each such table's objects. Returns the reads its probes made of the
/// file's tables, which the statement's round counts.
pub(super) fn checked(
    reads: &dyn Reads,
    q: &Query,
    params: &[Option<String>],
    unread: &HashMap<&'static str, Vec<Unread>>,
) -> Result<Vec<super::Round>> {
    let mut asking = Asking {
        reads,
        params,
        unread,
        probed: HashSet::new(),
        made: std::cell::RefCell::new(Vec::new()),
    };
    asking.query(q, &Around::default(), &Pushed::default())?;
    // A table read where no SELECT's FROM names it is asked as it stands.
    for (table, objects) in unread {
        if !asking.probed.contains(table) {
            if let Some(u) = objects.first() {
                return Err(Error::new(u.why.clone()));
            }
        }
    }
    Ok(asking.made.into_inner())
}

struct Asking<'a> {
    reads: &'a dyn Reads,
    params: &'a [Option<String>],
    unread: &'a HashMap<&'static str, Vec<Unread>>,
    /// The tables some SELECT's FROM names, each asked there.
    probed: HashSet<&'static str>,
    /// The reads the probes made of the file's tables.
    made: std::cell::RefCell<Vec<super::Round>>,
}

/// What a SELECT stands inside: the WITH queries it may name, and the FROM items and the conditions
/// of the SELECTs around it.
#[derive(Clone, Default)]
struct Around {
    ctes: Vec<Cte>,
    recursive: bool,
    from: Vec<TableWithJoins>,
    conditions: Vec<Expr>,
}

/// The conditions a SELECT reading a view of PostgreSQL's holds on the view's columns alone, each
/// column by its name among `names`.
#[derive(Clone, Default)]
struct Pushed {
    conditions: Vec<Expr>,
    names: Vec<String>,
}

/// One FROM item of a SELECT, by the name its columns are qualified by: a catalog table, a view of
/// PostgreSQL's, or any other.
enum Item {
    Table(String, &'static str),
    View(String, String),
    Other(String),
}

impl Item {
    fn qualifier(&self) -> &str {
        match self {
            Item::Table(q, _) | Item::View(q, _) | Item::Other(q) => q,
        }
    }
}

/// A probe's catalog table: the name its columns are qualified by, the table, and its columns.
struct Marked {
    by: String,
    table: &'static str,
    columns: Vec<String>,
}

impl Asking<'_> {
    fn query(&mut self, q: &Query, around: &Around, pushed: &Pushed) -> Result<()> {
        let mut around = around.clone();
        if let Some(w) = &q.with {
            around.recursive |= w.recursive;
            around.ctes.extend(w.cte_tables.iter().cloned());
            for c in &w.cte_tables {
                self.query(&c.query, &around, &Pushed::default())?;
            }
        }
        // A LIMIT or an OFFSET reads rows the conditions around it would not keep.
        let none = Pushed::default();
        let pushed = match q.limit_clause.is_some() || q.fetch.is_some() {
            true => &none,
            false => pushed,
        };
        // A set operation's column some arm gives as another type than the operation's takes no
        // condition, as compare_tlist_datatypes keeps it out.
        let typed;
        let pushed = match (q.body.as_ref(), pushed.conditions.is_empty()) {
            (SetExpr::SetOperation { .. }, false) => {
                let catalog = self.reads.catalog();
                let apart = super::outputs::columns_typed_apart(&q.body, catalog, q.with.as_ref());
                let out: Vec<usize> = (0..apart.len()).filter(|&at| apart[at]).collect();
                typed = pushed.without(&out);
                &typed
            }
            _ => pushed,
        };
        self.body(&q.body, &around, pushed)?;
        // The queries of its ORDER BY and its LIMIT, beside its SELECT's FROM.
        let mut beside = around.clone();
        if let SetExpr::Select(s) = q.body.as_ref() {
            beside.from.extend(s.from.iter().cloned());
        }
        let mut nested = Vec::new();
        if let Some(o) = &q.order_by {
            nested.extend(first_queries(o));
        }
        if let Some(l) = &q.limit_clause {
            nested.extend(first_queries(l));
        }
        for n in nested {
            self.query(&n, &beside, &Pushed::default())?;
        }
        Ok(())
    }

    fn body(&mut self, b: &SetExpr, around: &Around, pushed: &Pushed) -> Result<()> {
        match b {
            SetExpr::Select(s) => self.select(s, around, pushed),
            SetExpr::Query(q) => self.query(q, around, pushed),
            // A UNION's or an INTERSECT's arms each kept by the conditions around it, as the planner
            // pushes them; an EXCEPT reads every row of its arms.
            SetExpr::SetOperation {
                left, right, op, ..
            } => {
                let none = Pushed::default();
                let pushed = match op {
                    SetOperator::Union | SetOperator::Intersect => pushed,
                    _ => &none,
                };
                self.body(left, around, pushed)?;
                self.body(right, around, pushed)
            }
            other => {
                for n in first_queries(other) {
                    self.query(&n, around, &Pushed::default())?;
                }
                Ok(())
            }
        }
    }

    fn select(&mut self, s: &Select, around: &Around, pushed: &Pushed) -> Result<()> {
        let catalog = self.reads.catalog();
        let ctes: Vec<String> = around
            .ctes
            .iter()
            .map(|c| crate::catalog::ident(&c.alias.name))
            .collect();
        let mut items = Vec::new();
        let mut implied = false;
        for t in &s.from {
            items_of(t, &ctes, &mut items, &mut implied);
        }
        let marked: Vec<Marked> = items
            .iter()
            .filter_map(|i| match i {
                Item::Table(by, table) if self.unread.contains_key(table) => Some(Marked {
                    by: by.clone(),
                    table,
                    columns: crate::rowtypes::fields_at(table, catalog.release)
                        .map(|f| f.into_iter().map(|(n, _)| n).collect())
                        .unwrap_or_default(),
                }),
                _ => None,
            })
            .collect();
        self.probed.extend(marked.iter().map(|m| m.table));
        // The items on a side an outer join keeps NULL where nothing meets it: a condition after
        // the join on one of them does not keep its rows from meeting the other side.
        let nullable = nullable_of(&s.from, &ctes);
        if !marked.is_empty() {
            self.probe(s, around, pushed, &items, &marked, &nullable, implied)?;
        }
        // The queries it holds, beside its FROM and its conditions and those around it: a derived
        // table's with its conditions on the table's columns written into it.
        let mut inside = around.clone();
        inside.from.extend(s.from.iter().cloned());
        inside.conditions.extend(
            conjuncts(s.selection.as_ref())
                .into_iter()
                .filter(|c| {
                    first_queries(*c).is_empty()
                        && !draws(c, catalog.release)
                        && clear_of(c, &nullable)
                })
                .cloned(),
        );
        let lone = s.from.len() == 1 && s.from[0].joins.is_empty();
        let mut nested = first_queries(s);
        let mut derived = Vec::new();
        for t in &s.from {
            derived_of(t, &mut derived);
        }
        for (q, by, named) in derived {
            if let Some(at) = nested.iter().position(|n| *n == q) {
                nested.remove(at);
            }
            let mut names = named;
            names.extend(output_names(&q.body, catalog.release).into_iter().skip(names.len()));
            let conditions = conjuncts(s.selection.as_ref())
                .into_iter()
                .filter(|c| !draws(c, catalog.release) && !nullable.contains(&by))
                .filter_map(|c| on_view(c, &by, lone, &names))
                .collect();
            self.query(&q, &inside, &Pushed { conditions, names })?;
        }
        // Each asked under the condition it stands in, beside those around it.
        let mut guards = Vec::new();
        for i in &s.projection {
            if let SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } = i {
                guarded(e, &[], &mut guards);
            }
        }
        for c in conjuncts(s.selection.as_ref()) {
            guarded(c, &[], &mut guards);
        }
        if let Some(h) = &s.having {
            guarded(h, &[], &mut guards);
        }
        for n in nested {
            let mut under = inside.clone();
            if let Some(at) = guards.iter().position(|(q, _)| *q == n) {
                let (_, guard) = guards.remove(at);
                under.conditions.extend(guard.into_iter().filter(|c| {
                    first_queries(c).is_empty()
                        && !draws(c, catalog.release)
                        && clear_of(c, &nullable)
                }));
            }
            self.query(&n, &under, &Pushed::default())?;
        }
        // Each view of PostgreSQL's it reads, its conditions on the view's columns written into it.
        for i in &items {
            let Item::View(by, name) = i else {
                continue;
            };
            let Some((v, _)) = super::sysviews::system_view(catalog, name)? else {
                continue;
            };
            let names = output_names(&v.body, catalog.release);
            let conditions = conjuncts(s.selection.as_ref())
                .into_iter()
                .filter(|c| !draws(c, catalog.release) && !nullable.contains(by))
                .filter_map(|c| on_view(c, by, lone, &names))
                .collect();
            self.query(&v, &Around::default(), &Pushed { conditions, names })?;
        }
        Ok(())
    }

    /// The SELECT asked over the stand-in rows: refused by the first object one of whose rows its
    /// conditions keep, or by its first table's first object where it cannot be asked. It is asked
    /// once for each set of its catalog tables read by their stand-in rows alone, the others by
    /// their own rows alone, so that what joins their own rows is asked as written.
    fn probe(
        &self,
        s: &Select,
        around: &Around,
        pushed: &Pushed,
        items: &[Item],
        marked: &[Marked],
        nullable: &[String],
        implied: bool,
    ) -> Result<()> {
        let release = self.reads.catalog().release;
        let asked = || Error::new(self.unread[marked[0].table][0].why.clone());
        if implied || marked.len() > 4 {
            return Err(asked());
        }
        let pushed = pushed.onto(s, release);
        let own: Vec<&str> = items.iter().map(Item::qualifier).collect();
        let ctes: Vec<String> = around
            .ctes
            .iter()
            .filter(|c| {
                matches!(
                    c.query.body.as_ref(),
                    SetExpr::Select(_)
                        | SetExpr::Query(_)
                        | SetExpr::SetOperation { .. }
                        | SetExpr::Values(_)
                )
            })
            .map(|c| c.to_string())
            .collect();
        let with = match ctes.is_empty() {
            true => String::new(),
            false => format!(
                "WITH {}{} ",
                if around.recursive { "RECURSIVE " } else { "" },
                ctes.join(", ")
            ),
        };
        for set in 1..(1usize << marked.len()) {
            let stood: Vec<bool> = (0..marked.len()).map(|k| set & (1 << k) != 0).collect();
            let kept = |c: &Expr| self.kept(c, marked, &stood, release);
            let mut from = s.from.clone();
            for t in &mut from {
                on_each(t, &kept);
            }
            // Where a table read by its stand-in rows lies on a side an outer join keeps NULL, the
            // conditions after the join on that side do not keep them out.
            let after = |c: &&Expr| {
                !(0..marked.len()).any(|k| stood[k] && nullable.contains(&marked[k].by))
                    || clear_of(c, nullable)
            };
            let mut conditions: Vec<Expr> = conjuncts(s.selection.as_ref())
                .into_iter()
                .filter(after)
                .filter_map(kept)
                .collect();
            conditions.extend(pushed.iter().filter(after).filter_map(kept));
            // Each catalog table read by the columns the probe reads of it.
            let mut read: Vec<Vec<String>> = Vec::new();
            for m in marked {
                match columns_read(m, &from, &conditions) {
                    Some(c) => read.push(c),
                    None => return Err(asked()),
                }
            }
            for t in &mut from {
                restricted(t, marked, &stood, &read);
            }
            let placed: Vec<usize> = (0..marked.len()).filter(|&k| stood[k]).collect();
            let by: Vec<&str> = placed.iter().map(|&k| marked[k].by.as_str()).collect();
            pruned(&mut from, &conditions, &by);
            let marks: Vec<String> = placed
                .iter()
                .map(|&k| format!("{}.{MARK}", quoted(&marked[k].by)))
                .collect();
            let any = marks
                .iter()
                .map(|m| format!("{m} IS NOT NULL"))
                .collect::<Vec<_>>()
                .join(" OR ");
            conditions.push(Expr::Nested(Box::new(
                super::image::parse_expr(&any).map_err(|_| asked())?,
            )));
            // Beside the FROM and the conditions of those around it where it names a relation none
            // of its own items is.
            let outer = conditions.iter().any(|c| {
                qualifiers_read(c)
                    .iter()
                    .any(|q| !own.contains(&q.as_str()))
            });
            let text = |outer: bool| {
                let mut all: Vec<String> = Vec::new();
                let mut held = Vec::new();
                if outer {
                    all.extend(around.from.iter().map(|t| t.to_string()));
                    held.extend(around.conditions.iter().cloned());
                }
                all.extend(from.iter().map(|t| t.to_string()));
                held.extend(conditions.iter().cloned());
                format!(
                    "{with}SELECT {} FROM {} WHERE {} LIMIT 1",
                    marks.join(", "),
                    all.join(", "),
                    and_all(held)
                )
            };
            // Asked alone, and where that fails and others stand around it, beside them.
            let mut tried = vec![outer];
            if !outer && !around.from.is_empty() {
                tried.push(true);
            }
            let Some(b) = tried
                .into_iter()
                .find_map(|outer| self.asked(&text(outer), release).ok())
            else {
                return Err(asked());
            };
            if b.num_rows() == 0 {
                continue;
            }
            for (c, &k) in placed.iter().enumerate() {
                let Some(a) = b
                    .column(c)
                    .as_any()
                    .downcast_ref::<arrow::array::Int64Array>()
                else {
                    return Err(asked());
                };
                if !arrow::array::Array::is_null(a, 0) {
                    return Err(
                        match self.unread[marked[k].table].get(a.value(0) as usize) {
                            Some(u) => Error::new(u.why.clone()),
                            None => asked(),
                        },
                    );
                }
            }
            return Err(asked());
        }
        Ok(())
    }

    /// A probe's answer: none where it reads anything but the catalog, PostgreSQL's views, its own
    /// WITH queries and the file's relations, where it may draw, or where it fails. Its reads of the
    /// file's tables are kept for the statement's round.
    fn asked(&self, text: &str, release: u8) -> Result<arrow::array::RecordBatch> {
        let parsed = super::image::parse_sql(text)?;
        let [sqlparser::ast::Statement::Query(probe)] = parsed.as_slice() else {
            return Err(Error::new("a probe is one question"));
        };
        let withs: Vec<String> = probe
            .with
            .iter()
            .flat_map(|w| {
                w.cte_tables
                    .iter()
                    .map(|c| crate::catalog::ident(&c.alias.name))
            })
            .collect();
        let catalog = self.reads.catalog();
        let mut foreign = false;
        let _ = sqlparser::ast::visit_relations(probe.as_ref(), |n| {
            let n = crate::catalog::object_name(n);
            foreign |= crate::pgcatalog::table_named(&n).is_none()
                && super::sysviews::view_named(&n).is_none()
                && !withs.contains(&n)
                && catalog.relation_key(&n).is_none();
            ControlFlow::<()>::Continue(())
        });
        if foreign || super::relations::may_draw(probe, release) {
            return Err(Error::new(
                "a probe reads only the catalog and draws nothing",
            ));
        }
        let was = PROBING.with(|p| p.replace(true));
        let answered = super::relations::answer(self.reads, probe, self.params);
        PROBING.with(|p| p.set(was));
        answered.map(|(b, round)| {
            self.made.borrow_mut().extend(round.reads);
            b
        })
    }

    /// A condition as a probe asks it: none where it may draw; else as written, and true of each
    /// stand-in row lacking a column of its table the condition reads, of the tables `stood` reads
    /// by their stand-in rows.
    fn kept(&self, c: &Expr, marked: &[Marked], stood: &[bool], release: u8) -> Option<Expr> {
        if draws(c, release) {
            return None;
        }
        // The columns read of each catalog table, by its place among `marked`; a whole row none.
        let mut read: Vec<(usize, Option<String>)> = Vec::new();
        let _ = sqlparser::ast::visit_expressions(c, |e| {
            match e {
                Expr::CompoundIdentifier(p) if p.len() >= 2 => {
                    let by = crate::catalog::ident(&p[p.len() - 2]);
                    let col = crate::catalog::ident(&p[p.len() - 1]);
                    read.extend(
                        marked
                            .iter()
                            .enumerate()
                            .filter(|(_, m)| m.by == by)
                            .map(|(k, _)| (k, Some(col.clone()))),
                    );
                }
                Expr::Identifier(i) => {
                    let n = crate::catalog::ident(i);
                    for (k, m) in marked.iter().enumerate() {
                        if m.by == n {
                            read.push((k, None));
                        } else if m.columns.contains(&n) {
                            read.push((k, Some(n.clone())));
                        }
                    }
                }
                _ => {}
            }
            ControlFlow::<()>::Continue(())
        });
        let mut out = c.clone();
        for (k, m) in marked.iter().enumerate().filter(|(k, _)| stood[*k]) {
            let lacking: Vec<String> = self.unread[m.table]
                .iter()
                .enumerate()
                .filter(|(_, u)| {
                    read.iter()
                        .filter(|(r, _)| *r == k)
                        .any(|(_, col)| match col {
                            Some(col) => !u.keys.iter().any(|(key, _)| key == col),
                            None => true,
                        })
                })
                .map(|(i, _)| i.to_string())
                .collect();
            if lacking.is_empty() {
                continue;
            }
            let held = format!("{}.{MARK} IN ({})", quoted(&m.by), lacking.join(", "));
            out = Expr::BinaryOp {
                left: Box::new(Expr::Nested(Box::new(out))),
                op: BinaryOperator::Or,
                right: Box::new(super::image::parse_expr(&held).ok()?),
            };
        }
        Some(Expr::Nested(Box::new(out)))
    }
}

impl Pushed {
    /// The conditions that read none of the columns at the places `out` gives.
    fn without(&self, out: &[usize]) -> Pushed {
        let names: Vec<&String> = out.iter().filter_map(|&at| self.names.get(at)).collect();
        let reads_one = |c: &Expr| {
            sqlparser::ast::visit_expressions(c, |e| match e {
                Expr::Identifier(i) if names.contains(&&crate::catalog::ident(i)) => {
                    ControlFlow::Break(())
                }
                _ => ControlFlow::Continue(()),
            })
            .is_break()
        };
        Pushed {
            conditions: self.conditions.iter().filter(|c| !reads_one(c)).cloned().collect(),
            names: self.names.clone(),
        }
    }

    /// The conditions as a SELECT of the view reads them, each column the expression its select
    /// list gives at that column's place, `*` the columns of the one catalog table it reads; a
    /// condition kept where the planner pushes it below the SELECT's grouping: none where it groups
    /// by sets, and none reading a column that folds, returns a set, lies outside a DISTINCT ON or
    /// outside a PARTITION BY of every window the SELECT defines.
    fn onto(&self, s: &Select, release: u8) -> Vec<Expr> {
        use sqlparser::ast::{Distinct, GroupByExpr, NamedWindowExpr, WindowType};
        let sets = match &s.group_by {
            GroupByExpr::Expressions(g, modifiers) => {
                !modifiers.is_empty()
                    || g.iter().any(|e| {
                        matches!(e, Expr::Rollup(_) | Expr::Cube(_) | Expr::GroupingSets(_))
                    })
            }
            GroupByExpr::All(_) => true,
        };
        if self.conditions.is_empty() || sets {
            return Vec::new();
        }
        let given: Option<Vec<Expr>> = match star(s, release) {
            Some((by, columns)) => Some(
                columns
                    .into_iter()
                    .map(|c| {
                        Expr::CompoundIdentifier(vec![
                            Ident::with_quote('"', by.clone()),
                            Ident::with_quote('"', c),
                        ])
                    })
                    .collect(),
            ),
            None => s
                .projection
                .iter()
                .map(|i| match i {
                    SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                        Some(e.clone())
                    }
                    _ => None,
                })
                .collect(),
        };
        let Some(given) = given.filter(|g| g.len() == self.names.len()) else {
            return Vec::new();
        };
        // Each window the SELECT defines, by its PARTITION BY.
        let mut partitions: Vec<Vec<String>> = s
            .named_window
            .iter()
            .filter_map(|w| match &w.1 {
                NamedWindowExpr::WindowSpec(spec) => {
                    Some(spec.partition_by.iter().map(ToString::to_string).collect())
                }
                NamedWindowExpr::NamedWindow(_) => None,
            })
            .collect();
        for e in &given {
            let _ = sqlparser::ast::visit_expressions(e, |x| {
                if let Expr::Function(f) = x {
                    if let Some(WindowType::WindowSpec(spec)) = &f.over {
                        partitions.push(spec.partition_by.iter().map(ToString::to_string).collect());
                    }
                }
                ControlFlow::<()>::Continue(())
            });
        }
        let windowed = !partitions.is_empty();
        let distinct_on: Option<Vec<String>> = match &s.distinct {
            Some(Distinct::On(on)) => Some(on.iter().map(ToString::to_string).collect()),
            _ => None,
        };
        let sets_returned = |e: &Expr| {
            sqlparser::ast::visit_expressions(e, |x| match x {
                Expr::Function(f)
                    if super::own::returns_set(&super::pipeline::function_name(f), release) =>
                {
                    ControlFlow::Break(())
                }
                _ => ControlFlow::Continue(()),
            })
            .is_break()
        };
        // Whether a condition may read the column at a place.
        let safe = |at: usize| {
            let e = &given[at];
            let text = e.to_string();
            !folds(e)
                && !sets_returned(e)
                && distinct_on.as_ref().is_none_or(|on| on.contains(&text))
                && partitions.iter().all(|p| p.contains(&text))
                && !(windowed && draws(e, release))
        };
        self.conditions
            .iter()
            .filter_map(|c| {
                let mut c = c.clone();
                let mut whole = true;
                let _ = sqlparser::ast::visit_expressions_mut(&mut c, |e| {
                    if let Expr::Identifier(i) = e {
                        match self
                            .names
                            .iter()
                            .position(|n| *n == crate::catalog::ident(i))
                            .filter(|&at| safe(at))
                        {
                            Some(at) => *e = Expr::Nested(Box::new(given[at].clone())),
                            None => whole = false,
                        }
                    }
                    ControlFlow::<()>::Continue(())
                });
                whole.then_some(c)
            })
            .collect()
    }
}

/// Whether an expression calls what may be volatile, the file's functions among them.
fn draws(e: &Expr, release: u8) -> bool {
    super::outputs::reaches_volatile(e, release, &[], false)
}

/// Whether an expression folds rows or reads a window: an aggregate's or a window function's call.
fn folds(e: &Expr) -> bool {
    sqlparser::ast::visit_expressions(e, |x| match x {
        Expr::Function(f)
            if f.over.is_some()
                || super::pipeline::is_aggregate(&super::pipeline::function_name(f)) =>
        {
            ControlFlow::Break(())
        }
        _ => ControlFlow::Continue(()),
    })
    .is_break()
}

/// A condition of a SELECT on the columns of the view it reads by `by`, those columns by their
/// names: none where it reads anything else, holds a query, or calls a function.
fn on_view(c: &Expr, by: &str, lone: bool, names: &[String]) -> Option<Expr> {
    let mut c = c.clone();
    let mut alone = true;
    let mut reads = false;
    let _ = sqlparser::ast::visit_expressions_mut(&mut c, |e| {
        match e {
            Expr::CompoundIdentifier(p) if p.len() == 2 && crate::catalog::ident(&p[0]) == by => {
                *e = Expr::Identifier(p[1].clone());
                reads = true;
            }
            Expr::CompoundIdentifier(_) => alone = false,
            Expr::Identifier(i) => match lone && names.contains(&crate::catalog::ident(i)) {
                true => reads = true,
                false => alone = false,
            },
            Expr::Subquery(_)
            | Expr::Exists { .. }
            | Expr::InSubquery { .. }
            | Expr::Function(_) => alone = false,
            _ => {}
        }
        ControlFlow::<()>::Continue(())
    });
    (alone && reads).then_some(c)
}

/// A SELECT whose list is `*` alone over one catalog table: the name its columns are qualified by,
/// and the table's columns.
fn star(s: &Select, release: u8) -> Option<(String, Vec<String>)> {
    let [SelectItem::Wildcard(_)] = s.projection.as_slice() else {
        return None;
    };
    let [TableWithJoins {
        relation: TableFactor::Table { name, alias, .. },
        joins,
    }] = s.from.as_slice()
    else {
        return None;
    };
    if !joins.is_empty() {
        return None;
    }
    let n = crate::catalog::object_name(name);
    let table = crate::pgcatalog::table_named(&n)?;
    let by = alias.as_ref().map_or_else(
        || n.rsplit('.').next().unwrap_or(&n).to_string(),
        |a| crate::catalog::ident(&a.name),
    );
    let columns = crate::rowtypes::fields_at(table, release).ok()?;
    Some((by, columns.into_iter().map(|(c, _)| c).collect()))
}

/// The names of a query's columns, as its first SELECT's list gives them, `*` over one catalog
/// table its columns.
fn output_names(b: &SetExpr, release: u8) -> Vec<String> {
    match b {
        SetExpr::Select(s) if star(s, release).is_some() => {
            star(s, release).map(|(_, columns)| columns).unwrap_or_default()
        }
        SetExpr::Select(s) => s
            .projection
            .iter()
            .map(|i| match i {
                SelectItem::ExprWithAlias { alias, .. } => crate::catalog::ident(alias),
                SelectItem::UnnamedExpr(Expr::Identifier(i)) => crate::catalog::ident(i),
                SelectItem::UnnamedExpr(Expr::CompoundIdentifier(p)) => {
                    p.last().map(crate::catalog::ident).unwrap_or_default()
                }
                _ => "?column?".to_string(),
            })
            .collect(),
        SetExpr::Query(q) => output_names(&q.body, release),
        SetExpr::SetOperation { left, .. } => output_names(left, release),
        _ => Vec::new(),
    }
}

/// The items of a FROM entry, each by the name its columns are qualified by; whether a join of it
/// is NATURAL or USING, its condition implied.
fn items_of(t: &TableWithJoins, ctes: &[String], out: &mut Vec<Item>, implied: &mut bool) {
    item_of(&t.relation, ctes, out, implied);
    for j in &t.joins {
        if matches!(
            constraint_of(&j.join_operator),
            Some(JoinConstraint::Natural | JoinConstraint::Using(_))
        ) {
            *implied = true;
        }
        item_of(&j.relation, ctes, out, implied);
    }
}

fn item_of(f: &TableFactor, ctes: &[String], out: &mut Vec<Item>, implied: &mut bool) {
    let named = |alias: &Option<sqlparser::ast::TableAlias>, by: &str| {
        alias
            .as_ref()
            .map_or_else(|| by.to_string(), |a| crate::catalog::ident(&a.name))
    };
    match f {
        TableFactor::Table {
            name,
            alias,
            args: None,
            ..
        } => {
            let n = crate::catalog::object_name(name);
            let by = named(alias, n.rsplit('.').next().unwrap_or(&n));
            out.push(if ctes.contains(&n) {
                Item::Other(by)
            } else if let Some(t) = crate::pgcatalog::table_named(&n) {
                Item::Table(by, t)
            } else if super::sysviews::view_named(&n).is_some() {
                Item::View(by, n)
            } else {
                Item::Other(by)
            });
        }
        TableFactor::NestedJoin {
            table_with_joins, ..
        } => items_of(table_with_joins, ctes, out, implied),
        TableFactor::Table { alias, name, .. } => out.push(Item::Other(named(
            alias,
            &crate::catalog::object_name(name),
        ))),
        TableFactor::Derived { alias, .. }
        | TableFactor::Function { alias, .. }
        | TableFactor::UNNEST { alias, .. }
        | TableFactor::TableFunction { alias, .. } => out.push(Item::Other(named(alias, ""))),
        _ => out.push(Item::Other(String::new())),
    }
}

fn constraint_of(o: &JoinOperator) -> Option<&JoinConstraint> {
    use JoinOperator as J;
    match o {
        J::Join(c)
        | J::Inner(c)
        | J::Left(c)
        | J::LeftOuter(c)
        | J::Right(c)
        | J::RightOuter(c)
        | J::FullOuter(c)
        | J::CrossJoin(c)
        | J::Semi(c)
        | J::LeftSemi(c)
        | J::RightSemi(c)
        | J::Anti(c)
        | J::LeftAnti(c)
        | J::RightAnti(c)
        | J::StraightJoin(c) => Some(c),
        J::AsOf { constraint, .. } => Some(constraint),
        _ => None,
    }
}

fn constraint(o: &mut JoinOperator) -> Option<&mut JoinConstraint> {
    use JoinOperator as J;
    match o {
        J::Join(c)
        | J::Inner(c)
        | J::Left(c)
        | J::LeftOuter(c)
        | J::Right(c)
        | J::RightOuter(c)
        | J::FullOuter(c)
        | J::CrossJoin(c)
        | J::Semi(c)
        | J::LeftSemi(c)
        | J::RightSemi(c)
        | J::Anti(c)
        | J::LeftAnti(c)
        | J::RightAnti(c)
        | J::StraightJoin(c) => Some(c),
        J::AsOf { constraint, .. } => Some(constraint),
        _ => None,
    }
}

/// A condition's conjuncts, AND's operands at its top.
fn conjuncts(e: Option<&Expr>) -> Vec<&Expr> {
    let mut out = Vec::new();
    let mut stack: Vec<&Expr> = e.into_iter().collect();
    while let Some(e) = stack.pop() {
        match e {
            Expr::Nested(x)
                if matches!(
                    **x,
                    Expr::BinaryOp {
                        op: BinaryOperator::And,
                        ..
                    }
                ) =>
            {
                stack.push(x)
            }
            Expr::BinaryOp {
                left,
                op: BinaryOperator::And,
                right,
            } => {
                stack.push(right);
                stack.push(left);
            }
            e => out.push(e),
        }
    }
    out
}

fn and_all(es: Vec<Expr>) -> Expr {
    es.into_iter()
        .reduce(|a, b| Expr::BinaryOp {
            left: Box::new(a),
            op: BinaryOperator::And,
            right: Box::new(b),
        })
        .unwrap_or(Expr::Value(sqlparser::ast::Value::Boolean(true).into()))
}

/// The relations a condition qualifies a column by, outside its queries.
fn qualifiers_read(e: &Expr) -> Vec<String> {
    struct Q {
        depth: usize,
        out: Vec<String>,
    }
    impl Visitor for Q {
        type Break = ();
        fn pre_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
            self.depth += 1;
            ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
            self.depth -= 1;
            ControlFlow::Continue(())
        }
        fn pre_visit_expr(&mut self, e: &Expr) -> ControlFlow<()> {
            if let (0, Expr::CompoundIdentifier(p)) = (self.depth, e) {
                if p.len() >= 2 {
                    self.out.push(crate::catalog::ident(&p[p.len() - 2]));
                }
            }
            ControlFlow::Continue(())
        }
    }
    let mut v = Q {
        depth: 0,
        out: Vec::new(),
    };
    let _ = e.visit(&mut v);
    v.out
}

/// The queries a node holds at its first level, none inside another.
fn first_queries<V: Visit>(node: &V) -> Vec<Query> {
    struct F {
        depth: usize,
        out: Vec<Query>,
    }
    impl Visitor for F {
        type Break = ();
        fn pre_visit_query(&mut self, q: &Query) -> ControlFlow<()> {
            if self.depth == 0 {
                self.out.push(q.clone());
            }
            self.depth += 1;
            ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
            self.depth -= 1;
            ControlFlow::Continue(())
        }
    }
    let mut v = F {
        depth: 0,
        out: Vec::new(),
    };
    let _ = node.visit(&mut v);
    v.out
}

/// Each query an expression holds first, with the conditions under which it is evaluated, past
/// `guard`: the arms of an AND before it true, of an OR before it not true, a CASE's WHEN before its
/// THEN true and every WHEN before its own not true, a COALESCE's arguments before it NULL, an
/// aggregate's FILTER true; through every call's arguments.
fn guarded(e: &Expr, guard: &[Expr], out: &mut Vec<(Query, Vec<Expr>)>) {
    use sqlparser::ast::{FunctionArg, FunctionArgExpr, FunctionArguments};
    let not_true = |c: &Expr| Expr::IsNotTrue(Box::new(Expr::Nested(Box::new(c.clone()))));
    let with = |more: &[Expr]| guard.iter().chain(more).cloned().collect::<Vec<_>>();
    match e {
        Expr::Nested(x) => guarded(x, guard, out),
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And,
            right,
        } => {
            guarded(left, guard, out);
            guarded(right, &with(&[(**left).clone()]), out);
        }
        Expr::BinaryOp {
            left,
            op: BinaryOperator::Or,
            right,
        } => {
            guarded(left, guard, out);
            guarded(right, &with(&[not_true(left)]), out);
        }
        Expr::UnaryOp { expr, .. }
        | Expr::Cast { expr, .. }
        | Expr::IsNull(expr)
        | Expr::IsNotNull(expr)
        | Expr::IsTrue(expr)
        | Expr::IsNotTrue(expr)
        | Expr::IsFalse(expr)
        | Expr::IsNotFalse(expr) => guarded(expr, guard, out),
        Expr::BinaryOp { left, right, .. } => {
            guarded(left, guard, out);
            guarded(right, guard, out);
        }
        Expr::Case {
            operand,
            conditions,
            else_result,
            ..
        } => {
            if let Some(o) = operand {
                guarded(o, guard, out);
            }
            let mut before: Vec<Expr> = Vec::new();
            for w in conditions {
                let when = match operand {
                    Some(o) => Expr::BinaryOp {
                        left: o.clone(),
                        op: BinaryOperator::Eq,
                        right: Box::new(w.condition.clone()),
                    },
                    None => w.condition.clone(),
                };
                guarded(&w.condition, &with(&before), out);
                let mut then = before.clone();
                then.push(when.clone());
                guarded(&w.result, &with(&then), out);
                before.push(not_true(&when));
            }
            if let Some(x) = else_result {
                guarded(x, &with(&before), out);
            }
        }
        Expr::Function(f) if super::pipeline::function_name(f) == "coalesce" => {
            let FunctionArguments::List(l) = &f.args else {
                return;
            };
            let mut before: Vec<Expr> = Vec::new();
            for a in &l.args {
                let FunctionArg::Unnamed(FunctionArgExpr::Expr(x)) = a else {
                    continue;
                };
                guarded(x, &with(&before), out);
                before.push(Expr::IsNull(Box::new(Expr::Nested(Box::new(x.clone())))));
            }
        }
        // Any other call's arguments and its window's; an aggregate's arguments and ORDER BY made
        // only where its FILTER is true.
        Expr::Function(f) => {
            use sqlparser::ast::{FunctionArgumentClause, WindowType};
            if let Some(w) = &f.filter {
                guarded(w, guard, out);
            }
            let made = match &f.filter {
                Some(w) => with(&[(**w).clone()]),
                None => guard.to_vec(),
            };
            match &f.args {
                FunctionArguments::List(l) => {
                    for a in &l.args {
                        match a {
                            FunctionArg::Unnamed(FunctionArgExpr::Expr(x))
                            | FunctionArg::Named {
                                arg: FunctionArgExpr::Expr(x),
                                ..
                            }
                            | FunctionArg::ExprNamed {
                                arg: FunctionArgExpr::Expr(x),
                                ..
                            } => guarded(x, &made, out),
                            other => out.extend(first_queries(other).into_iter().map(|q| (q, made.clone()))),
                        }
                    }
                    for c in &l.clauses {
                        match c {
                            FunctionArgumentClause::OrderBy(items) => {
                                for o in items {
                                    guarded(&o.expr, &made, out);
                                }
                            }
                            other => out.extend(first_queries(other).into_iter().map(|q| (q, made.clone()))),
                        }
                    }
                }
                FunctionArguments::Subquery(q) => out.push(((**q).clone(), made.clone())),
                FunctionArguments::None => {}
            }
            for o in &f.within_group {
                guarded(&o.expr, &made, out);
            }
            if let Some(WindowType::WindowSpec(spec)) = &f.over {
                for x in spec.partition_by.iter().chain(spec.order_by.iter().map(|o| &o.expr)) {
                    guarded(x, guard, out);
                }
                if let Some(frame) = &spec.window_frame {
                    out.extend(first_queries(frame).into_iter().map(|q| (q, guard.to_vec())));
                }
            }
            out.extend(first_queries(&f.parameters).into_iter().map(|q| (q, guard.to_vec())));
        }
        other => {
            for q in first_queries(other) {
                out.push((q, guard.to_vec()));
            }
        }
    }
}

/// A name as a statement writes it, quoted.
fn quoted(n: &str) -> String {
    Ident::with_quote('"', n).to_string()
}

/// The derived tables of a FROM entry: each query, the name its columns are qualified by, and the
/// names its alias gives them.
fn derived_of(t: &TableWithJoins, out: &mut Vec<(Query, String, Vec<String>)>) {
    for f in std::iter::once(&t.relation).chain(t.joins.iter().map(|j| &j.relation)) {
        match f {
            TableFactor::Derived {
                subquery,
                alias: Some(a),
                ..
            } => out.push((
                (**subquery).clone(),
                crate::catalog::ident(&a.name),
                a.columns
                    .iter()
                    .map(|c| crate::catalog::ident(&c.name))
                    .collect(),
            )),
            TableFactor::NestedJoin {
                table_with_joins, ..
            } => derived_of(table_with_joins, out),
            _ => {}
        }
    }
}

/// Each ON of a FROM entry's joins, nested ones among them, as a probe asks it.
fn on_each(t: &mut TableWithJoins, kept: &dyn Fn(&Expr) -> Option<Expr>) {
    if let TableFactor::NestedJoin {
        table_with_joins, ..
    } = &mut t.relation
    {
        on_each(table_with_joins, kept);
    }
    for j in &mut t.joins {
        if let TableFactor::NestedJoin {
            table_with_joins, ..
        } = &mut j.relation
        {
            on_each(table_with_joins, kept);
        }
        if let Some(JoinConstraint::On(on)) = constraint(&mut j.join_operator) {
            let held: Vec<Expr> = conjuncts(Some(&*on)).into_iter().filter_map(kept).collect();
            *on = and_all(held);
        }
    }
}

/// The columns a probe reads of a catalog table of its FROM, by their names: in its conditions,
/// its ONs and its USINGs; none where it reads the table's whole row.
fn columns_read(m: &Marked, from: &[TableWithJoins], conditions: &[Expr]) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    let mut whole = false;
    let mut each = |e: &Expr| {
        let _ = sqlparser::ast::visit_expressions(e, |x| {
            match x {
                Expr::CompoundIdentifier(p) if p.len() >= 2 => {
                    if crate::catalog::ident(&p[p.len() - 2]) == m.by {
                        out.push(crate::catalog::ident(&p[p.len() - 1]));
                    }
                }
                Expr::Identifier(i) => {
                    let n = crate::catalog::ident(i);
                    if n == m.by {
                        whole = true;
                    } else if m.columns.contains(&n) {
                        out.push(n);
                    }
                }
                _ => {}
            }
            ControlFlow::<()>::Continue(())
        });
    };
    let mut ons: Vec<Expr> = Vec::new();
    let mut using: Vec<String> = Vec::new();
    for t in from {
        each_join(t, &mut |o| match o {
            JoinConstraint::On(e) => ons.push(e.clone()),
            JoinConstraint::Using(names) => {
                using.extend(names.iter().map(crate::catalog::object_name))
            }
            _ => {}
        });
    }
    for c in conditions.iter().chain(&ons) {
        each(c);
    }
    out.extend(using);
    out.retain(|c| m.columns.contains(c));
    out.sort();
    out.dedup();
    (!whole).then_some(out)
}

fn each_join(t: &TableWithJoins, f: &mut dyn FnMut(&JoinConstraint)) {
    if let TableFactor::NestedJoin {
        table_with_joins, ..
    } = &t.relation
    {
        each_join(table_with_joins, f);
    }
    for j in &t.joins {
        if let TableFactor::NestedJoin {
            table_with_joins, ..
        } = &j.relation
        {
            each_join(table_with_joins, f);
        }
        if let Some(c) = constraint_of(&j.join_operator) {
            f(c);
        }
    }
}

/// A FROM entry with each catalog table of the probe read by the columns it reads of it and its
/// mark, from its stand-in rows alone where `stood` says so, else from its own alone.
fn restricted(t: &mut TableWithJoins, marked: &[Marked], stood: &[bool], read: &[Vec<String>]) {
    for f in std::iter::once(&mut t.relation).chain(t.joins.iter_mut().map(|j| &mut j.relation)) {
        if let TableFactor::NestedJoin {
            table_with_joins, ..
        } = f
        {
            restricted(table_with_joins, marked, stood, read);
            continue;
        }
        let TableFactor::Table {
            name,
            alias,
            args: None,
            ..
        } = f
        else {
            continue;
        };
        let n = crate::catalog::object_name(name);
        let by = alias.as_ref().map_or_else(
            || n.rsplit('.').next().unwrap_or(&n).to_string(),
            |a| crate::catalog::ident(&a.name),
        );
        let Some(k) = marked
            .iter()
            .position(|m| m.by == by && crate::pgcatalog::table_named(&n) == Some(m.table))
        else {
            continue;
        };
        let mut columns: Vec<String> = read[k].iter().map(|c| quoted(c)).collect();
        columns.push(MARK.to_string());
        let text = format!(
            "SELECT {} FROM {name} WHERE {MARK} IS {}NULL",
            columns.join(", "),
            if stood[k] { "NOT " } else { "" }
        );
        let Ok(parsed) = super::image::parse_sql(&text) else {
            continue;
        };
        let Some(sqlparser::ast::Statement::Query(q)) = parsed.into_iter().next() else {
            continue;
        };
        *f = TableFactor::Derived {
            lateral: false,
            subquery: q,
            alias: Some(sqlparser::ast::TableAlias {
                explicit: true,
                name: Ident::with_quote('"', &by),
                columns: Vec::new(),
                at: None,
            }),
            sample: None,
        };
    }
}

/// The items of a FROM on a side an outer join keeps NULL where nothing meets it, by the names
/// their columns are qualified by.
fn nullable_of(from: &[TableWithJoins], ctes: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for t in from {
        nullable_in(t, ctes, &mut out);
    }
    out
}

fn nullable_in(t: &TableWithJoins, ctes: &[String], out: &mut Vec<String>) {
    let named = |f: &TableFactor, out: &mut Vec<String>| {
        let mut items = Vec::new();
        let mut n = false;
        item_of(f, ctes, &mut items, &mut n);
        if let TableFactor::NestedJoin {
            table_with_joins, ..
        } = f
        {
            nullable_in(table_with_joins, ctes, out);
        }
        items
            .iter()
            .map(|i| i.qualifier().to_string())
            .collect::<Vec<_>>()
    };
    let mut before = named(&t.relation, out);
    for j in &t.joins {
        let right = named(&j.relation, out);
        use JoinOperator as J;
        match &j.join_operator {
            J::Left(_) | J::LeftOuter(_) | J::OuterApply => out.extend(right.iter().cloned()),
            J::Right(_) | J::RightOuter(_) => out.extend(before.iter().cloned()),
            J::FullOuter(_) => {
                out.extend(before.iter().cloned());
                out.extend(right.iter().cloned());
            }
            _ => {}
        }
        before.extend(right);
    }
}

/// Whether a condition reads no item among `of`: every column it names qualified by another.
fn clear_of(c: &Expr, of: &[String]) -> bool {
    if of.is_empty() {
        return true;
    }
    let mut bare = false;
    let _ = sqlparser::ast::visit_expressions(c, |e| {
        bare |= matches!(e, Expr::Identifier(_));
        ControlFlow::<()>::Continue(())
    });
    !bare && qualifiers_read(c).iter().all(|q| !of.contains(q)) && first_queries(c).is_empty()
}

/// A FROM without each LEFT JOIN's side that nothing outside it reads and that holds no table read
/// by its stand-in rows: such a side never takes a row of the other side away.
fn pruned(from: &mut [TableWithJoins], conditions: &[Expr], stood: &[&str]) {
    loop {
        let mut cut = None;
        'find: for (ti, t) in from.iter().enumerate() {
            for (ji, j) in t.joins.iter().enumerate() {
                if !matches!(
                    j.join_operator,
                    JoinOperator::Left(_) | JoinOperator::LeftOuter(_)
                ) {
                    continue;
                }
                let mut items = Vec::new();
                let mut implied = false;
                item_of(&j.relation, &[], &mut items, &mut implied);
                let names: Vec<&str> = items.iter().map(Item::qualifier).collect();
                if names.iter().any(|n| n.is_empty() || stood.contains(n)) {
                    continue;
                }
                // What reads the side from outside it: the conditions, and every ON but its own
                // and those inside it.
                let mut outside: Vec<&Expr> = conditions.iter().collect();
                for (tk, u) in from.iter().enumerate() {
                    ons_beside(u, (tk == ti).then_some(ji), &mut outside);
                }
                let read = outside.iter().any(|e| {
                    let mut hit = false;
                    let _ = sqlparser::ast::visit_expressions(*e, |x| {
                        hit |= match x {
                            Expr::Identifier(_) => true,
                            Expr::CompoundIdentifier(p) if p.len() >= 2 => {
                                names.contains(&crate::catalog::ident(&p[p.len() - 2]).as_str())
                            }
                            _ => false,
                        };
                        ControlFlow::<()>::Continue(())
                    });
                    hit
                });
                if !read {
                    cut = Some((ti, ji));
                    break 'find;
                }
            }
        }
        match cut {
            Some((ti, ji)) => {
                from[ti].joins.remove(ji);
            }
            None => return,
        }
    }
}

/// The ONs of a FROM entry's joins, nested ones among them, but the join at `skip` and those
/// inside its side.
fn ons_beside<'a>(t: &'a TableWithJoins, skip: Option<usize>, out: &mut Vec<&'a Expr>) {
    if let TableFactor::NestedJoin {
        table_with_joins, ..
    } = &t.relation
    {
        ons_beside(table_with_joins, None, out);
    }
    for (k, j) in t.joins.iter().enumerate() {
        if skip == Some(k) {
            continue;
        }
        if let TableFactor::NestedJoin {
            table_with_joins, ..
        } = &j.relation
        {
            ons_beside(table_with_joins, None, out);
        }
        if let Some(JoinConstraint::On(on)) = constraint_of(&j.join_operator) {
            out.push(on);
        }
    }
}
