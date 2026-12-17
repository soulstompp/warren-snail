//! A question in PostgreSQL's SQL, read off a snail: for each table it reads, the orders that serve it,
//! each one's pages predicted from the directory before any column page is read, then the read.
//!
//! Several tables joined are read one after another, from the question's scopes, each kept to the
//! keys the tables read before it hold (`join`).

mod across;
pub(crate) mod placed;
mod along_orders;
mod aggregates;
mod answer;
mod arrays;
mod beside;
mod binary;
pub(crate) mod calls;
mod carried;
pub(crate) mod sysviews;
mod change;
mod clock;
mod collate;
mod copy;
mod cursor;
pub(crate) mod elements;
mod explain;
pub(crate) mod fill;
mod fired;
mod ruled;
mod policed;
mod folded;
mod grouping;
pub(crate) mod foreign;
pub mod handed;
mod hash;
mod held;
mod hint;
pub(crate) mod image;
mod join;
mod json;
mod level;
mod made;
mod merged;
mod limited;
pub(crate) mod locking;
mod named;
mod nearest;
mod ops;
pub(crate) mod own;
mod ordering;
mod out;
mod outputs;
pub(crate) mod partial;
pub(crate) mod pipeline;
mod point;
mod populate;
mod prefix;
mod prepared;
mod prng;
mod pulled;
mod question;
mod ranges;
mod registered;
mod relations;
mod renamed;
mod rest;
mod savepoint;
mod searched;
mod sequences;
pub(crate) mod serial;
mod series;
mod session;
pub(crate) use session::{bodies_checked_set, path_set};
pub(crate) mod settings;
mod sets;
mod spill;
mod sqljson;
mod tablesample;
mod temp;
pub(crate) mod spelled;
mod strands;
mod summed;
pub mod tablelock;
pub mod statement;
mod subqueries;
mod together;
mod unprinted;
mod unread;
pub(crate) mod updatable;
mod tsearch;
pub(crate) mod typed;
mod published;
mod walk;
mod xmlkin;

pub use across::{Snails, StopAcross};
pub use change::Done;
pub use level::{held_of_key, ElementCounts, LevelCounts, PlaceRows};
pub use locking::key_columns;
pub use nearest::{DistancePrice, DistanceScan};
pub use question::column_casing;
pub use out::{TableOut, DDL_KEY, MONETARY_KEY, RELEASE_KEY, TEXT_SEARCH_KEY};
pub use pipeline::{numeric_text, Value};
pub use point::Point;
pub use together::{
    answer_together, at_one_moment, begin_together, price_stopped, price_together, Answering,
    Priced, Stopped, TablePrice,
};

/// An answer's rows as values, as a pipeline reads them.
pub fn pipeline_rows(batch: &RecordBatch) -> Result<Vec<Vec<Value>>> {
    Ok(pipeline::relation_of(batch)?.rows)
}

/// An answer's rows as PostgreSQL's output functions write each value, a NULL as `None`: what a
/// client reading the rows as text is handed, each value as COPY … TO writes it.
pub fn answer_text(batch: &RecordBatch) -> Result<Vec<Vec<Option<String>>>> {
    let types = change::answer_types(batch)?;
    Ok(change::rows_of(batch)?
        .iter()
        .map(|r| {
            r.iter()
                .zip(&types)
                .map(|(d, ty)| match d {
                    statement::Datum::Null => None,
                    d => Some(crate::composed::scalar_out(*ty, d)),
                })
                .collect()
        })
        .collect())
}

/// The names of the columns a view's question returns, read over the catalog as PostgreSQL's
/// parser reads it as the view is made, the file's functions held, the windows it names written
/// into its calls: no row read.
pub(crate) fn view_columns(catalog: &Catalog, q: &sqlparser::ast::Query) -> Result<Vec<String>> {
    let _own = own::holding(catalog);
    let q = registered::noted_query(catalog, q)?;
    relations::checked(catalog, &pipeline::windows::written(&q)?)
}

/// A statement's rules read over the catalog as 18.6's rewriter reads them, under the session's
/// role (`replica` or not): its refusals, no row read.
pub(crate) fn rules_checked(catalog: &Catalog, sql: &str, replica: bool) -> Result<()> {
    ruled::read(catalog, sql, replica).map(|_| ())
}

/// A statement's tables read as holding none, its one-time conditions shutting out their rows,
/// while each body it calls reads the snail.
struct Shut<'a>(&'a Snail, relations::Empty<'a>);

impl relations::Reads for Shut<'_> {
    fn catalog(&self) -> &Catalog {
        self.1.catalog()
    }

    fn read_join(
        &self,
        q: &Question,
        each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<Round> {
        self.1.read_join(q, each)
    }

    fn read_each(
        &self,
        q: &Question,
        order: Option<&str>,
        kept: Option<&KeySet>,
        most: &std::cell::Cell<Option<u64>>,
        stop: Option<&std::cell::Cell<bool>>,
        each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<Round> {
        self.1.read_each(q, order, kept, most, stop, each)
    }

    fn strand_wins(&self, q: &Question, strand: &str) -> Result<bool> {
        self.1.strand_wins(q, strand)
    }

    fn snails(&self) -> usize {
        self.1.snails()
    }

    fn holds_rows(&self) -> bool {
        self.1.holds_rows()
    }

    fn bodies(&self) -> Option<&dyn relations::Reads> {
        Some(self.0)
    }
}

impl relations::Reads for Snail {
    fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    fn catalog_rows(&self) -> &Catalog {
        self.seen.as_ref().unwrap_or(&self.catalog)
    }

    fn read_join(
        &self,
        q: &Question,
        each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<Round> {
        let at: Vec<(usize, usize)> = q.sides.iter().map(|s| (0, s.table)).collect();
        join::read_join(&[self], &at, q, each)
    }

    fn read_each(
        &self,
        q: &Question,
        order: Option<&str>,
        kept: Option<&KeySet>,
        most: &std::cell::Cell<Option<u64>>,
        stop: Option<&std::cell::Cell<bool>>,
        each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<Round> {
        self.read_blocks(q, order, kept, most, stop, each)
    }

    fn read_into(
        &self,
        q: &Question,
        order: Option<&str>,
        kept: Option<&KeySet>,
        most: &std::cell::Cell<Option<u64>>,
        stop: Option<&std::cell::Cell<bool>>,
        into: &spill::Run,
        places: &[usize],
        width: usize,
    ) -> Result<Option<Round>> {
        self.read_blocks_into(q, order, kept, most, stop, into, places, width)
    }

    fn strand_wins(&self, q: &Question, strand: &str) -> Result<bool> {
        let table = &self.catalog.tables[q.sides[0].table];
        let o = table.orders.iter().position(|o| o.name == strand);
        match o {
            Some(o) => Snail::strand_wins(self, q, table, o, None),
            None => Ok(false),
        }
    }

    fn snails(&self) -> usize {
        1
    }

    fn snail(&self) -> Option<&Snail> {
        Some(self)
    }

    fn summed(&self, table: usize) -> Result<Option<relations::Summed>> {
        let t = &self.catalog.tables[table];
        let Some(oi) = t.orders.iter().position(|o| o.table_order) else {
            return Ok(None);
        };
        let (head, entries, _) = self.top(t, oi)?;
        let leaves = t.orders[oi].leaves(t);
        let mut bytes = vec![None; t.columns.len()];
        for (k, &slot) in head.text_slots.iter().enumerate() {
            if let Some((c, _)) = leaves.get(slot as usize) {
                let sum: u64 = entries.iter().map(|e| u64::from(e.bytes[k])).sum();
                *bytes[*c].get_or_insert(0) += sum;
            }
        }
        Ok(Some(relations::Summed {
            rows: entries.iter().map(|e| u64::from(e.rows)).sum(),
            bytes,
        }))
    }

    fn runs_of(
        &self,
        table: usize,
        order: usize,
        width: u64,
        most: u64,
    ) -> Result<Option<Vec<Vec<crate::places::KeyValue>>>> {
        let t = &self.catalog.tables[table];
        self.runs_along(t, order, width, most).map(Some)
    }

    fn rows_left(&self, q: &Question) -> Result<Option<u64>> {
        let (want, _) = self.want_of(q);
        let part = match self.along_elements(q, &want, None)? {
            elements::Along::Not => self.part(&want, None),
            elements::Along::Table(part) => Ok(part),
            _ => return Ok(None),
        };
        Ok(part.ok().map(|p| p.rows.1))
    }
}
pub use own::stack_given;

/// A statement's parameter, `$1` and on, as its caller gives it: its text, read as a quoted literal
/// is, by its context; or NULL, as a protocol's Bind gives a parameter of length -1, typed by its
/// context as any parameter is.
pub trait Param {
    /// Its text, or none for NULL.
    fn given(&self) -> Option<&str>;
}

impl Param for String {
    fn given(&self) -> Option<&str> {
        Some(self.as_str())
    }
}

impl Param for &str {
    fn given(&self) -> Option<&str> {
        Some(*self)
    }
}

impl Param for Option<String> {
    fn given(&self) -> Option<&str> {
        self.as_deref()
    }
}

impl Param for Option<&str> {
    fn given(&self) -> Option<&str> {
        *self
    }
}

/// A caller's parameters as a round reads them: each its text, or none for NULL.
pub(super) fn given<P: Param>(params: &[P]) -> Vec<Option<String>> {
    params.iter().map(|p| p.given().map(str::to_string)).collect()
}
pub use question::{instant, truth};
pub(crate) use spelled::{scanned_unseeded, scanned_view};
pub(crate) use spelled::{ddl_labels, labels_at_release};
pub(crate) use typed::element_of as element_type;

use crate::catalog::{Catalog, Table};
use crate::cut::PAGE;
use crate::directory::{decode_page, maps_held, read_map, PageMap};
use crate::file::{Extent, Reader, Root, Writer};
use crate::places::{shown, Sublevels};
use crate::{Error, Result};
use answer::{Answer, Cell, Dict};
use arrow::array::RecordBatch;
use elements::Along;
use question::{Key, Question};
use std::path::Path;
use walk::{condition_columns, next_down, ruled_out, KeySet, Plan, Sink, Want};

/// What an open snail holds between rounds unless told otherwise: PostgreSQL's default
/// `shared_buffers`.
pub const HELD_BYTES: usize = 128 << 20;

/// Calls `f` on each table a query's FROMs name, in its steps and in its body, each arm of a set
/// operation among them, and in its derived tables and subqueries.
fn each_table(q: &mut sqlparser::ast::Query, f: &mut dyn FnMut(&mut sqlparser::ast::TableFactor)) {
    if let Some(with) = q.with.as_mut() {
        for cte in &mut with.cte_tables {
            each_table(&mut cte.query, f);
        }
    }
    each_table_of(q.body.as_mut(), f);
    if let Some(sqlparser::ast::OrderBy {
        kind: sqlparser::ast::OrderByKind::Expressions(sorts),
        ..
    }) = q.order_by.as_mut()
    {
        for s in sorts {
            subqueries::each_query_mut(&mut s.expr, &mut |q| each_table(q, f));
        }
    }
}

fn each_table_of(
    body: &mut sqlparser::ast::SetExpr,
    f: &mut dyn FnMut(&mut sqlparser::ast::TableFactor),
) {
    use sqlparser::ast::{SelectItem, SetExpr, TableFactor};
    fn factor(t: &mut TableFactor, f: &mut dyn FnMut(&mut TableFactor)) {
        f(t);
        match t {
            TableFactor::Derived { subquery, .. } => each_table(subquery, f),
            TableFactor::NestedJoin {
                table_with_joins, ..
            } => {
                factor(&mut table_with_joins.relation, f);
                for j in &mut table_with_joins.joins {
                    factor(&mut j.relation, f);
                }
            }
            _ => {}
        }
    }
    match body {
        SetExpr::Select(s) => {
            for item in &mut s.from {
                factor(&mut item.relation, f);
                for j in &mut item.joins {
                    factor(&mut j.relation, f);
                }
            }
            let mut exprs: Vec<&mut sqlparser::ast::Expr> = Vec::new();
            for p in &mut s.projection {
                if let SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } = p {
                    exprs.push(e);
                }
            }
            exprs.extend(s.selection.as_mut());
            exprs.extend(s.having.as_mut());
            if let sqlparser::ast::GroupByExpr::Expressions(by, _) = &mut s.group_by {
                exprs.extend(by.iter_mut());
            }
            for e in exprs {
                subqueries::each_query_mut(e, &mut |q| each_table(q, f));
            }
        }
        SetExpr::SetOperation { left, right, .. } => {
            each_table_of(left, f);
            each_table_of(right, f);
        }
        SetExpr::Query(q) => each_table(q, f),
        _ => {}
    }
}

/// What names the step that computes a table's virtual columns, before the table's place in the
/// catalog.
pub(super) const COMPUTED: &str = "snail_computed_";

/// A question that reads a table's virtual columns, by name, by a star or in its whole row, read
/// through a first step that computes them from the columns the table stores; none where it reads
/// no such column.
fn computed(catalog: &Catalog, q: &sqlparser::ast::Query) -> Result<Option<sqlparser::ast::Query>> {
    use sqlparser::ast::{Ident, ObjectName, ObjectNamePart, TableAlias, TableFactor};
    let mut read: Vec<usize> = Vec::new();
    // Each table read by the name the question gives it, its alias where it has one.
    let mut named: Vec<(usize, String)> = Vec::new();
    let mut q = q.clone();
    each_table(&mut q, &mut |t| {
        if let TableFactor::Table { name, alias, .. } = t {
            let n = crate::catalog::object_name(name);
            if let Some(i) = catalog.table_place(&n) {
                if !read.contains(&i) {
                    read.push(i);
                }
                named.push((
                    i,
                    match alias {
                        Some(a) => crate::catalog::ident(&a.name),
                        None => n.rsplit('.').next().unwrap_or(&n).to_string(),
                    },
                ));
            }
        }
    });
    // The names the question reads alone, each a whole row where it names a table read and no
    // column of a table read bears it.
    let mut alone: Vec<String> = Vec::new();
    let _ = sqlparser::ast::visit_expressions(&q, |e| {
        if let sqlparser::ast::Expr::Identifier(i) = e {
            alone.push(crate::catalog::ident(i));
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
    alone.retain(|a| {
        !read
            .iter()
            .any(|&i| catalog.tables[i].columns.iter().any(|c| &c.name == a))
    });
    let text = image::written(&q);
    let words: Vec<String> =
        image::read_plain(&text)?
            .into_iter()
            .filter_map(|t| match t {
                sqlparser::tokenizer::Token::Word(w) => Some(if w.quote_style.is_some() {
                    w.value
                } else {
                    w.value.to_lowercase()
                }),
                _ => None,
            })
            .collect();
    let wildcard = text.contains(".*") || {
        let mut any = false;
        if let sqlparser::ast::SetExpr::Select(s) = q.body.as_ref() {
            any = s.projection.iter().any(|p| {
                matches!(
                    p,
                    sqlparser::ast::SelectItem::Wildcard(_)
                        | sqlparser::ast::SelectItem::QualifiedWildcard(..)
                )
            });
        }
        any
    };
    let mut steps = Vec::new();
    for &i in &read {
        let t = &catalog.tables[i];
        let whole = named.iter().any(|(j, n)| *j == i && alone.contains(n));
        let reads = t
            .columns
            .iter()
            .any(|c| c.is_virtual() && (wildcard || whole || words.contains(&c.name)));
        if !reads {
            continue;
        }
        let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
        // The number a table with no column of a B-tree lies along, only where the question names
        // it: no star reads it.
        let items: Vec<String> = t
            .columns
            .iter()
            .filter(|c| !(c.is_arrival() || c.is_keyed()) || words.contains(&c.name))
            .map(|c| match &c.generated {
                Some(g) if !g.stored => format!("({}) AS {}", image::written(&g.expr), quote(&c.name)),
                _ => quote(&c.name),
            })
            .collect();
        let step = format!("{COMPUTED}{i}");
        steps.push((
            i,
            step.clone(),
            format!("{step} AS (SELECT {} FROM {})", items.join(", "), crate::path::spelled(&t.name)),
        ));
    }
    if steps.is_empty() {
        return Ok(None);
    }
    each_table(&mut q, &mut |f| {
        if let TableFactor::Table { name, alias, .. } = f {
            let n = crate::catalog::object_name(name);
            if let Some((i, step, _)) = steps.iter().find(|(i, _, _)| catalog.tables[*i].name == n)
            {
                let bare = catalog.tables[*i]
                    .name
                    .rsplit('.')
                    .next()
                    .unwrap()
                    .to_string();
                *name = ObjectName(vec![ObjectNamePart::Identifier(Ident::new(step.clone()))]);
                if alias.is_none() {
                    *alias = Some(TableAlias {
                        explicit: true,
                        name: Ident::new(bare),
                        columns: vec![],
                        at: None,
                    });
                }
            }
        }
    });
    let with: Vec<String> = steps.into_iter().map(|(_, _, s)| s).collect();
    let rest = match &q.with {
        Some(w) => {
            let mut q2 = q.clone();
            q2.with = None;
            format!(
                "WITH {}, {} {q2}",
                with.join(", "),
                w.cte_tables
                    .iter()
                    .map(|c| c.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
        None => format!("WITH {} {q}", with.join(", ")),
    };
    match image::parse_sql(&rest)?
        .as_slice()
    {
        [sqlparser::ast::Statement::Query(q)] => Ok(Some((**q).clone())),
        _ => Err(Error::new("a question with virtual columns is not read")),
    }
}

/// `n` of the ordinals below `total`, each set of `n` as likely as any other, ascending; every one
/// where `n` is no fewer. `random` draws a number from 0 up to 1.
fn drawn(total: u64, n: u64, random: &mut dyn FnMut() -> f64) -> Vec<u64> {
    if n >= total {
        return (0..total).collect();
    }
    let mut picked = std::collections::BTreeSet::new();
    for j in total - n..total {
        let t = ((random() * (j + 1) as f64) as u64).min(j);
        if !picked.insert(t) {
            picked.insert(j);
        }
    }
    picked.into_iter().collect()
}

/// The tag of the pages read for one order of one table.
fn order_tag(table: usize, order: usize) -> u32 {
    (table as u32) << 16 | order as u32
}

/// What a question a pipeline reads off one table hands to the table's read: its FROM, the alias it
/// gives the table kept, and each conjunct of its WHERE fixing a column of the table's order by `=`
/// with a constant written out, or an OR of such, so that the read goes by the keys and a
/// serializable round marks what those keys reach. The pipeline reads the WHERE whole after. None where the question has a WITH,
/// whose steps may give a column of the table's name another value, or a FROM of more than the table.
fn keyed_conjuncts<'q>(
    q: &'q sqlparser::ast::Query,
    table: &Table,
    order: &crate::catalog::Order,
) -> (String, Vec<&'q sqlparser::ast::Expr>) {
    use sqlparser::ast::{BinaryOperator, Expr, SetExpr, TableFactor, Value};
    fn constant(e: &Expr) -> bool {
        match e {
            Expr::Value(v) => !matches!(v.value, Value::Placeholder(_) | Value::Null),
            Expr::TypedString { .. } => true,
            Expr::Cast { expr, .. } | Expr::UnaryOp { expr, .. } | Expr::Nested(expr) => {
                constant(expr)
            }
            _ => false,
        }
    }
    let bare = || (crate::path::spelled(&table.name), Vec::new());
    let SetExpr::Select(s) = q.body.as_ref() else {
        return bare();
    };
    let [only] = s.from.as_slice() else {
        return bare();
    };
    if q.with.is_some() || !only.joins.is_empty() {
        return bare();
    }
    let TableFactor::Table { alias, .. } = &only.relation else {
        return bare();
    };
    let (from, named) = match alias {
        Some(a) if a.columns.is_empty() => (
            format!("{} {}", crate::path::spelled(&table.name), a.name),
            crate::catalog::ident(&a.name),
        ),
        Some(_) => return bare(),
        None => (
            crate::path::spelled(&table.name),
            table
                .name
                .rsplit('.')
                .next()
                .unwrap_or_default()
                .to_string(),
        ),
    };
    let keys: Vec<&str> = order
        .levels
        .iter()
        .map(|l| table.columns[l.column()].name.as_str())
        .collect();
    // A column of the order's key, bare or under the name the FROM gives the table.
    let key = |e: &Expr| match e {
        Expr::Identifier(i) => keys.contains(&crate::catalog::ident(i).as_str()),
        Expr::CompoundIdentifier(p) if p.len() == 2 => {
            crate::catalog::ident(&p[0]) == named
                && keys.contains(&crate::catalog::ident(&p[1]).as_str())
        }
        _ => false,
    };
    let by_key = |c: &Expr| {
        matches!(c, Expr::BinaryOp { left, op: BinaryOperator::Eq, right }
                if key(left) && constant(right) || key(right) && constant(left))
    };
    let mut all = Vec::new();
    if let Some(w) = &s.selection {
        relations::conjuncts(w, &mut all);
    }
    let keyed = all
        .into_iter()
        .filter(|c| by_key(c) || of_keys(c, &by_key, false))
        .collect();
    (from, keyed)
}

/// Whether a condition is an OR, inside any parentheses, of ANDs and ORs whose every condition
/// `by_key` holds of; `under_or` where one stands above it.
fn of_keys(
    e: &sqlparser::ast::Expr,
    by_key: &dyn Fn(&sqlparser::ast::Expr) -> bool,
    under_or: bool,
) -> bool {
    use sqlparser::ast::{BinaryOperator, Expr};
    match e {
        Expr::Nested(x) => of_keys(x, by_key, under_or),
        Expr::BinaryOp {
            left,
            op: op @ (BinaryOperator::And | BinaryOperator::Or),
            right,
        } => {
            let or = under_or || *op == BinaryOperator::Or;
            or && of_keys(left, by_key, true) && of_keys(right, by_key, true)
        }
        e => under_or && by_key(e),
    }
}

/// A snail opened for reading: its root and its catalog read, nothing else.
pub struct Snail {
    reader: Reader,
    root: Root,
    pub catalog: Catalog,
    /// The pages the open read: the root's two copies and the catalog.
    pub pages_at_open: u64,
    rounds: u64,
    /// Where the snail is open to write, the file's one writer.
    writer: Option<Writer>,
    /// A transaction begun and not yet ended: the root it began from, and whether it wrote.
    begun: Option<(Root, bool)>,
    /// Whether a statement of the transaction under way failed: it is rolled back at its end.
    aborted: bool,
    /// The isolation levels of its transactions, as they are named.
    pub(crate) levels: statement::Levels,
    /// Where the snail is open to write, its writer's slot among the file's writers.
    slot: u64,
    /// The blocks a round read a page or more of waste in: in a transaction, it prunes them as it
    /// ends.
    wasted: std::cell::RefCell<Vec<Wasted>>,
    /// The blocks rounds outside a transaction found wasted, each once, and the catalog they read
    /// them under: the writer's next commit that writes prunes them.
    unpruned: Option<((Extent, u64), Vec<Wasted>)>,
    /// The blocks the statement or the transaction under way has written, by table and order, each
    /// against the block it began from.
    rebased: std::collections::BTreeMap<(usize, usize), Vec<change::Rebased>>,
    /// The blocks the statement or the transaction under way has locked, by their lock bytes; and
    /// whether the statement found one written since the root it read.
    locks: std::collections::BTreeSet<u64>,
    stale: bool,
    /// The tables the statement under way wrote or locked blocks of, by name.
    wrote: std::collections::BTreeSet<String>,
    /// An UPDATE's or a DELETE's finder's answer as it first found it, while the statement
    /// may run again.
    found_answer: Option<change::FoundAnswer>,
    /// The bytes of the rows the transaction under way has locked, each with whether it is held
    /// shared, and of the tables whose rows it locked or changed; and the tables whose rows it
    /// changed without naming them.
    row_locks: std::collections::BTreeMap<u64, bool>,
    unnamed: std::collections::BTreeSet<usize>,
    /// Whether the transaction under way, at REPEATABLE READ, holds the generation its first read
    /// took.
    held: bool,
    /// The pages its commits have written into pages freed before.
    reused: u64,
    /// The catalog the statement or the transaction under way has declared.
    declared: Option<change::Declared>,
    /// The rows the scans have walked one by one, and taken in runs at once.
    walked: std::cell::Cell<u64>,
    taken: std::cell::Cell<u64>,
    /// The pages the reads ended so far took from the file, reads made inside another's among them,
    /// so that a read counts its own alone.
    read_inside: std::cell::Cell<u64>,
    /// The statement's clock, in microseconds since 1970 UTC: where the transaction began, or
    /// the statement where it stands alone; and where the statement began.
    clock: (i64, i64),
    /// The values each sequence has handed this writer and it has not used, as PostgreSQL's
    /// sequences cache them a session.
    handed: std::collections::HashMap<String, std::collections::VecDeque<i64>>,
    /// The value each sequence last handed this session, and the sequence it drew from last.
    drawn: sequences::Drawn,
    /// What the session's random() and its kin draw from.
    drawing: prng::Drawing,
    /// The changes a write makes to its own table, kept where its statement returns rows of them.
    kept: Option<Vec<change::Change>>,
    /// The relations of its FROM or USING a write's RETURNING reads, and each changed row's values
    /// of them, in the order its changes are kept.
    kept_from: std::cell::RefCell<change::KeptFrom>,
    /// Whether the statement under way draws: its parts are then taken from the top a row at a
    /// time, each row's question, write and RETURNING before the next row's.
    pulled: bool,
    /// A RETURNING read on each row before the next is made, its rows so far.
    returning: Option<change::Returning>,
    /// While a statement's writes in WITH find their rows, the rows the writes before changed, by
    /// table and key: a later write leaves them.
    seen_changed: Option<std::collections::HashSet<(usize, Vec<statement::Datum>)>>,
    /// A write inside WITH's changes, held unapplied while every write of the statement finds its
    /// rows on one snapshot.
    dry: Option<Vec<change::Held>>,
    /// The rows a statement's finder found, each with the block its ctid named, for the changes it
    /// puts next, where blocks of its table's order may share a key.
    found_at: Option<Vec<(statement::Row, u32)>>,
    /// The table a statement's changes are applied to and the blocks its finder found their rows
    /// in, while they are applied.
    routed: Option<(usize, Vec<(statement::Row, u32)>)>,
    /// A write through a view's table, and the CHECK OPTION conditions each new row of it must
    /// meet, each with its view, and the file as the write began, which their questions read.
    checking: Option<(usize, Vec<(String, sqlparser::ast::Expr)>, change::Began)>,
    /// While an UPDATE through a partitioned table runs on each of its partitions, the rows each
    /// partition's write leaves its bound with, by the partition, to be routed from the top.
    moving: Option<Vec<(String, statement::Row)>>,
    /// The tables such UPDATEs name, each partition's rows moved from the top of the one it lies
    /// under.
    moving_roots: Vec<String>,
    /// The rows such an UPDATE took from their partitions, each with its table: each left dead is
    /// marked moved, naming no row in its place.
    moved_from: Vec<(String, statement::Row)>,
    /// While a statement on a table heading others runs as one on each table under it, the root its
    /// first read, which the rest read too: None until the first has read it.
    split: Option<Option<Root>>,
    /// Whether the root a statement reads holds orders a split's first root names in place of the
    /// newest, so that the newest is laid again whole when it is read.
    split_tops: bool,
    /// While an INSERT … ON CONFLICT into a partitioned table runs, each row it found held, as the
    /// partitioned table reads it, with its partition and the row as the partition holds it.
    held_in: Vec<(statement::Row, usize, statement::Row)>,
    /// The sequences' states a commit at the root's turn writes.
    advancing: Option<Vec<crate::file::SequenceState>>,
    /// The OID counter a commit at the root's turn writes, past the OIDs a statement took from it.
    taking: Option<u32>,
    /// Where the snail is open to write, what its writer shares among the snails it writes, and
    /// the snail's place among them.
    group: Option<(std::rc::Rc<across::Group>, usize)>,
    /// The transaction across snails the next commit decides: the root it writes into each other
    /// snail, and their bytes, which the commit carries.
    deciding: Option<(Vec<crate::file::Written>, Vec<u8>)>,
    /// What the statement under way changed that its foreign keys check as it ends; what the
    /// transaction changed that they check at the commit; and the keys SET CONSTRAINTS defers, or
    /// makes immediate, until it ends.
    touched: foreign::Touched,
    pending: foreign::Touched,
    modes: std::collections::BTreeMap<(usize, usize), bool>,
    /// The statement under way: whether a TRUNCATE is deleting its rows, which fires no row's
    /// trigger; the first refusal of an AFTER ROW trigger its rows fired, raised as it ends, with
    /// its place in the queue of AFTER events; the next place in that queue; and the columns an
    /// UPDATE of it sets, which an UPDATE OF trigger reads.
    truncating: bool,
    fired: Option<(Error, u64)>,
    queue: u64,
    setting: Vec<usize>,
    /// The table an UPDATE or an ON CONFLICT DO UPDATE locks its rows in one strength for, decided
    /// once from the columns it sets: whether as changing a key.
    locks_fixed: Option<(usize, bool)>,
    /// The relations and events whose rules are being applied, a write inside another's actions
    /// among them.
    ruling: Vec<(String, char)>,
    /// The source whose applier the writer presents itself as, where it does.
    applier: Option<String>,
    /// The replica mark the statement or the transaction under way sets, or clears.
    marking: Option<Option<String>>,
    /// The functions its caller has handed it, which its questions call.
    functions: std::rc::Rc<Vec<std::rc::Rc<handed::Function>>>,
    /// The serializable transaction under way, and what the next commit writes for one rolled back;
    /// or the host's monitor that is told of its rounds, the file keeping no marks.
    serial: std::rc::Rc<std::cell::RefCell<Option<serial::Serial>>>,
    ending: Option<serial::Record>,
    monitor: Option<std::rc::Rc<dyn crate::carry::Monitor>>,
    /// Whether the round under way reads the newest root only to compare a statement's rows with it,
    /// the statement to be refused or to go on as it found them: it reads nothing of its own.
    comparing: std::cell::Cell<bool>,
    /// What a transaction of one snapshot has changed so far, by table, which its commit writes into
    /// the newest root; its snapshot as it took it; whether that commit is under way; and for each block of the version it reads
    /// whose first key its rows lowered, the lock byte of the first key its snapshot gives it.
    own: std::collections::BTreeMap<String, beside::OwnRows>,
    own_from: Option<Root>,
    committing: bool,
    /// At a transaction of one snapshot's commit, the blocks of its snapshot it wrote, by table and
    /// order, which its commit names as it staged them where nobody wrote them meanwhile.
    splicing: std::collections::BTreeMap<(String, String), Vec<beside::Wrote>>,
    first_bytes: std::collections::BTreeMap<u64, u64>,
    /// In a transaction of one snapshot that declared, or named as committed once another writer's
    /// DDL moved the catalog: the catalog of its snapshot, and the catalog its root named then.
    snapshot_catalog: Option<(Catalog, (Extent, u64))>,
    /// The catalog a round's catalog tables are made from where it is not the one it names by: in a
    /// transaction of one snapshot whose catalog another writer's DDL moved since, its snapshot's
    /// objects and its own (`pgcatalog::seen`).
    seen: Option<Catalog>,
    /// The savepoints of the transaction under way, oldest first.
    savepoints: Vec<savepoint::Savepoint>,
    /// What the session holds between its statements.
    session: session::Session,
    /// Opened alone, the session's snails once its first CREATE TEMP has made its TEMP snail: this
    /// one, a stand-in in its place between statements, and the TEMP snail.
    across: Option<Box<across::Snails>>,
    /// While a statement of a session across snails runs on this one alone, the other snails it
    /// reads beside it.
    lent: Option<Box<Lent>>,
}

impl Lent {
    /// Whether a question names a relation another of the snails holds, found along the session's
    /// path over their catalog.
    fn beside(&self, sql: &str) -> bool {
        let Ok(parsed) = image::parse_sql(sql) else {
            return false;
        };
        let mut beside = false;
        let _ = sqlparser::ast::visit_relations(&parsed, |n| {
            let name = crate::catalog::object_name(n);
            if let Some(t) = self.catalog.table_place(&name) {
                beside |= self.at[t].0 != self.place;
            }
            if self.catalog.views.iter().any(|v| crate::path::names_key(&name, &v.name)) {
                beside = true;
            }
            std::ops::ControlFlow::<()>::Continue(())
        });
        beside
    }
}

impl Snail {
    /// A question naming another lent snail's relations answered across them all, as a round across
    /// them answers it, this snail read as it stands in its statement: whole, or each row handed to
    /// `sink` as it is made.
    fn lent_answered(
        &self,
        l: &Lent,
        sql: &str,
        params: &[Option<String>],
        sink: Option<&mut dyn relations::Taking>,
    ) -> Result<(Option<RecordBatch>, Round)> {
        let _shown = registered::showing(&l.catalog, sql);
        let sql = &*spelled::scanned(sql, l.catalog.release)?;
        question::unlocked_words(sql)?;
        relations::unread_clauses(sql)?;
        let sql = &*spelled::spelled(sql)?;
        relations::ctid_refused(sql)?;
        let parsed = image::parse_sql(sql)?;
        let [sqlparser::ast::Statement::Query(q)] = parsed.as_slice() else {
            return Err(Error::new("a question is one SELECT"));
        };
        let q = pipeline::windows::written(&spelled::between_written(q))?;
        let q = computed(&l.catalog, &q)?.unwrap_or(q);
        let mut snails: Vec<&Snail> = l.others.iter().collect();
        snails.insert(l.place, self);
        let across = relations::Across {
            snails,
            at: &l.at,
            catalog: &l.catalog,
            ranges: &l.ranges,
        };
        let _named = crate::oids::named(l.catalog.oids.clone());
        match sink {
            Some(sink) => Ok((None, relations::answer_each(&across, &q, params, sink)?)),
            None => relations::answer(&across, &q, params).map(|(b, r)| (Some(b), r)),
        }
    }

    /// What the session's sequences handed it forgotten, as DISCARD SEQUENCES forgets it: no
    /// `currval` or `lastval`, and the values each cached and did not hand out let go.
    pub(super) fn sequences_discarded(&mut self) {
        self.drawn = Default::default();
        self.handed.clear();
    }
}

/// The snails a session across several lends one of them while a statement of it runs there,
/// which reads their tables beside its own: the others, in their order, this one's place among
/// them, and the session's catalog of them all, each table's snail and the ranges its OIDs show in.
pub(super) struct Lent {
    pub(super) others: Vec<Snail>,
    pub(super) place: usize,
    pub(super) at: Vec<(usize, usize)>,
    pub(super) catalog: Catalog,
    pub(super) ranges: Vec<u32>,
}

/// A block a round found a page or more of waste in: its table and order, its first key, and its
/// page map, which tells it from any block written since.
struct Wasted {
    table: usize,
    order: usize,
    first: Vec<crate::places::KeyValue>,
    child: Extent,
}

/// An order a round consulted: the column pages its directory priced the round at, and the exact
/// prediction from its page maps unless it was left unread.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Consulted {
    pub order: String,
    /// The directory pages read for this order: its directory, and its page maps when predicted.
    pub directory_pages: u64,
    pub low: u64,
    pub high: u64,
    pub exact: Option<u64>,
    /// Of the exact pages, those held when the round priced the order.
    pub held: u64,
}

/// What a round read, and what the directory said it would read before it did.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct Round {
    /// The order read, or for a join the order read of each table, the first table read first.
    pub order: String,
    /// The orders that hold every column the question reads; none are listed for a join.
    pub served: Vec<String>,
    pub consulted: Vec<Consulted>,
    /// The pages read from the file as the round began, after the first round of an open snail: the
    /// root's two copies, and the catalog on a new generation. The first round's are the open's.
    pub pages_at_start: u64,
    /// The directory pages the round touched, and of them, those found held; and those it was to touch,
    /// known before it read a column page: its blocks' maps it reads as it reaches them among them.
    pub directory_pages: u64,
    pub directory_pages_held: u64,
    pub directory_pages_predicted: u64,
    /// The fewest and the most column pages the order's directory allowed: at its top, and at its
    /// blocks before their page maps.
    pub column_pages_top_low: u64,
    pub column_pages_top_high: u64,
    pub column_pages_low: u64,
    pub column_pages_high: u64,
    pub column_pages_predicted: u64,
    /// Of the column pages predicted, those held when the round chose its order, which it keeps until
    /// it ends; the rest it reads from the file.
    pub column_pages_held: u64,
    /// The column pages read from the file.
    pub column_pages_read: u64,
    /// Of the column pages predicted, and of the directory pages of page maps, those of the blocks
    /// a read left unread once whoever read its rows read no more: the pages it read are those
    /// predicted less these and those held.
    pub column_pages_unread: u64,
    pub directory_pages_unread: u64,
    /// The entries the round looked at, at every level of the order's directory: none of whose rows
    /// the question holds, some, or every one.
    pub entries: u64,
    pub entries_none: u64,
    pub entries_may: u64,
    pub entries_must: u64,
    /// Blocks whose pages were read; the rest were answered from their counts or skipped.
    pub blocks_read: u64,
    pub rows: u64,
    /// On a snail open to write, in a transaction, the blocks the round pruned as it ended, and the
    /// pages it wrote; outside one, the writer's next commit that writes prunes them.
    pub blocks_pruned: u64,
    pub pages_written: u64,
    /// For a question read as a pipeline, the most rows it held at once as the table's rows came:
    /// the chunk read, each step's chunk, groups, running folds and rows held to sort.
    pub rows_held: u64,
    /// The rows the scan walked one by one, and those it handed on in runs at once.
    pub rows_walked: u64,
    pub rows_taken: u64,
    /// For a round across several snails, each snail's part of it, in the order they were opened:
    /// the root pages it read as the round began, and what it read of each of its tables.
    pub snails: Vec<Round>,
    /// The most bytes the round held at once: the rows its places held, at their held width, and
    /// the pages it kept for its later reads.
    pub bytes_held: u64,
    /// The pages the round wrote to its spill, the rows past its room, and those it read back.
    pub spill_pages_written: u64,
    pub spill_pages_read: u64,
    /// For a question read as a pipeline over several relations, each of its reads in the order it
    /// made them, each priced before its pages were read: the round's pages are their sum.
    pub reads: Vec<Round>,
    /// The pages of the session's TEMP tables, a kind of their own as PostgreSQL's local buffers
    /// are, never among the file's above: those the round read of the TEMP file, root, directory
    /// and columns; those it found held there; and those its prune wrote there.
    pub local_pages_read: u64,
    pub local_pages_held: u64,
    pub local_pages_written: u64,
}

impl Round {
    /// The TEMP snail's part of a round across snails taken out of its totals and counted as its
    /// own kind of page.
    pub(crate) fn local_of(&mut self, part: &Round) {
        let less = |x: &mut u64, by: u64| *x = x.saturating_sub(by);
        less(&mut self.pages_at_start, part.pages_at_start);
        less(&mut self.directory_pages, part.directory_pages);
        less(&mut self.directory_pages_held, part.directory_pages_held);
        less(&mut self.directory_pages_predicted, part.directory_pages_predicted);
        less(&mut self.column_pages_top_low, part.column_pages_top_low);
        less(&mut self.column_pages_top_high, part.column_pages_top_high);
        less(&mut self.column_pages_low, part.column_pages_low);
        less(&mut self.column_pages_high, part.column_pages_high);
        less(&mut self.column_pages_predicted, part.column_pages_predicted);
        less(&mut self.column_pages_held, part.column_pages_held);
        less(&mut self.column_pages_read, part.column_pages_read);
        less(&mut self.column_pages_unread, part.column_pages_unread);
        less(&mut self.directory_pages_unread, part.directory_pages_unread);
        less(&mut self.blocks_read, part.blocks_read);
        self.local_pages_read = part.pages_at_start
            + part.directory_pages.saturating_sub(part.directory_pages_held)
            + part.column_pages_read;
        self.local_pages_held = part.directory_pages_held + part.column_pages_held;
    }

    /// Adds one table's reading, along its order `name`, to a round of several.
    pub(crate) fn add_table(&mut self, table: &Round, name: &str) {
        self.order = match self.order.is_empty() {
            true => name.to_string(),
            false => format!("{}+{name}", self.order),
        };
        self.consulted.extend(table.consulted.iter().cloned());
        self.directory_pages += table.directory_pages;
        self.directory_pages_held += table.directory_pages_held;
        self.directory_pages_predicted += table.directory_pages_predicted;
        self.column_pages_top_low += table.column_pages_top_low;
        self.column_pages_top_high += table.column_pages_top_high;
        self.column_pages_low += table.column_pages_low;
        self.column_pages_high += table.column_pages_high;
        self.column_pages_predicted += table.column_pages_predicted;
        self.column_pages_held += table.column_pages_held;
        self.column_pages_read += table.column_pages_read;
        self.column_pages_unread += table.column_pages_unread;
        self.directory_pages_unread += table.directory_pages_unread;
        self.entries += table.entries;
        self.entries_none += table.entries_none;
        self.entries_may += table.entries_may;
        self.entries_must += table.entries_must;
        self.blocks_read += table.blocks_read;
    }
}

/// One table's part of a round: the plan read, the orders that served it, and what each said; and
/// the rows the question holds, as the counts of every order walked bound them, and the table's rows.
struct Part {
    plan: Plan,
    served: Vec<String>,
    consulted: Vec<Consulted>,
    rows: (u64, u64),
    table_rows: u64,
}

/// A question on one table priced from the directory alone: the order a round would read along, the
/// pages it would read, and the rows the counts bound, without a column page read.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Price {
    pub order: String,
    /// The orders that hold every column the question reads, and what each said.
    pub served: Vec<String>,
    pub consulted: Vec<Consulted>,
    /// The rows the table holds.
    pub table_rows: u64,
    /// The fewest and the most rows the question can hold: every order walked bounds them alike.
    pub rows_low: u64,
    pub rows_high: u64,
    /// The rows the question holds, estimated from the page maps of the blocks the order reads, between
    /// the two: each page's rows taken as lying evenly across its keys, and an entry's across its least
    /// to greatest.
    pub rows_estimate: u64,
    /// The columns whose conditions the order read holds no key for: text off its levels, or one on a
    /// text level that keeps more than a run, as `<>` does. The estimate takes the blocks they open
    /// whole.
    pub keyless: Vec<String>,
    /// The directory pages the pricing read, page maps among them; those a round along the order goes
    /// on to read of the maps of the blocks it reaches; and the column pages it reads, exactly.
    pub directory_pages: u64,
    pub map_pages: u64,
    pub column_pages: u64,
    pub blocks: u64,
    /// The bytes a round holds of a row it reads: 0 where it reads no column page.
    pub row_bytes: u64,
}

/// The bytes a round holds of a row of `table` a plan reads, of `columns`: each at its held width, or
/// the bytes a row takes of it in the pages read where those are more. None where it reads no page.
fn row_bytes(plan: &Plan, table: &Table, columns: impl Iterator<Item = usize>) -> u64 {
    if plan.column_pages == 0 {
        return 0;
    }
    let order = &table.orders[plan.walk.order];
    columns
        .filter(|&c| !crate::catalog::is_system(c))
        .map(|c| {
            let written = order
                .slots(table, c)
                .map_or(0, |slots| plan.bytes_a_row(slots));
            strands::held_width(table.columns[c].ty).max(written)
        })
        .sum()
}

/// A round handed out a block at a time: `Snail::scan` begins it on the root the snail last read,
/// `Snail::next_block` hands out each block's rows, and `round` says what it has read so far. A
/// question that groups, counts or orders its rows comes out in one batch at the end.
#[non_exhaustive]
pub struct Scan {
    q: Question,
    /// The keys its element strands found, which it is kept to, and their round.
    kept: Option<KeySet>,
    strands: Round,
    plan: Plan,
    columns: Vec<(usize, bool)>,
    next: usize,
    whole: bool,
    done: bool,
    turn: u64,
    counted: (u64, [u64; 12]),
    round: Round,
}

impl Scan {
    /// What the round has read so far, and the rows it has handed out.
    pub fn round(&self) -> Round {
        if self.strands.order.is_empty() {
            return self.round.clone();
        }
        let mut r = self.strands.clone();
        r.add_table(&self.round, &self.round.order);
        r.served = self.round.served.clone();
        r.rows = self.round.rows;
        r.rows_walked += self.round.rows_walked;
        r.rows_taken += self.round.rows_taken;
        r.reads.push(self.round.clone());
        r
    }
}

impl Snail {
    /// Opens a snail. Built `standalone`, it holds `HELD_BYTES` of the pages its rounds read.
    pub fn open(path: &Path) -> Result<Snail> {
        #[cfg(feature = "standalone")]
        return Snail::open_holding(path, HELD_BYTES);
        #[cfg(not(feature = "standalone"))]
        Snail::opened(Reader::open(path)?)
    }

    /// Opens a snail that holds up to `bytes` of the pages its rounds read, between rounds.
    #[cfg(feature = "standalone")]
    pub fn open_holding(path: &Path, bytes: usize) -> Result<Snail> {
        Snail::opened(Reader::holding(path, bytes / PAGE)?)
    }

    /// Opens a snail to write, as its one writer, holding up to `bytes` of the pages its rounds
    /// read, between rounds, as `open_holding` holds a reader's.
    #[cfg(feature = "standalone")]
    pub fn open_writing_holding(path: &Path, bytes: usize) -> Result<Snail> {
        let (writer, _) = Writer::open(path)?;
        let mut snail = Snail::open_holding(path, bytes)?;
        snail.slot = crate::lock::take_slot(writer.file())?;
        snail.group = Some((std::rc::Rc::new(across::Group::alone(path, snail.slot)?), 0));
        snail.writer = Some(writer);
        // A session holds no generation before its first statement: its first round reads the
        // newest root.
        snail.reader.let_go_round()?;
        Ok(snail)
    }

    fn opened(reader: Reader) -> Result<Snail> {
        let root = reader.root()?;
        let catalog = Snail::catalog(&reader, &root)?;
        let pages_at_open = reader.pages_read();
        Ok(Snail::snail_of(reader, root, catalog, pages_at_open))
    }

    /// A snail beside this writer reading `root` as its statement reads: its catalog, transaction,
    /// clock, settings, draws and serializable marks, its pages read through a reader beside its
    /// own.
    fn reading_beside(&self, root: Root) -> Result<Snail> {
        let mut r = Snail::snail_of(self.reader.beside()?, root, self.catalog.clone(), 0);
        r.begun = self.begun.clone();
        r.aborted = self.aborted;
        r.levels = self.levels;
        r.slot = self.slot;
        r.held = self.held;
        r.declared = self.declared.clone();
        r.clock = self.clock;
        r.drawn = self.drawn.clone();
        r.drawing = self.drawing.clone();
        r.group = self.group.clone();
        r.applier = self.applier.clone();
        r.functions = self.functions.clone();
        r.serial = self.serial.clone();
        r.monitor = self.monitor.clone();
        r.own = self.own.clone();
        r.own_from = self.own_from.clone();
        r.snapshot_catalog = self.snapshot_catalog.clone();
        r.seen = self.seen.clone();
        r.session.settings = self.session.settings.clone();
        r.session.prepared = self.session.prepared.clone();
        Ok(r)
    }

    /// What a reading beside this writer took, its own: the pages it read and the rows it walked.
    fn took_beside(&mut self, r: &Snail) {
        self.reader.counted_beside(&r.reader);
        self.walked.set(self.walked.get() + r.walked.get());
        self.taken.set(self.taken.get() + r.taken.get());
        self.read_inside.set(self.read_inside.get() + r.read_inside.get());
    }

    fn snail_of(reader: Reader, root: Root, catalog: Catalog, pages_at_open: u64) -> Snail {
        Snail {
            reader,
            root,
            catalog,
            pages_at_open,
            rounds: 0,
            writer: None,
            begun: None,
            aborted: false,
            levels: Default::default(),
            slot: 0,
            wasted: Default::default(),
            unpruned: None,
            walked: Default::default(),
            taken: Default::default(),
            read_inside: Default::default(),
            rebased: Default::default(),
            locks: Default::default(),
            row_locks: Default::default(),
            unnamed: Default::default(),
            held: false,
            stale: false,
            wrote: Default::default(),
            found_answer: None,
            reused: 0,
            declared: None,
            clock: (0, 0),
            handed: Default::default(),
            drawn: Default::default(),
            drawing: Default::default(),
            kept: None,
            kept_from: Default::default(),
            pulled: false,
            seen_changed: None,
            returning: None,
            dry: None,
            found_at: None,
            routed: None,
            checking: None,
            moving: None,
            moving_roots: Vec::new(),
            moved_from: Vec::new(),
            split: None,
            split_tops: false,
            held_in: Vec::new(),
            advancing: None,
            taking: None,
            group: None,
            deciding: None,
            touched: Default::default(),
            pending: Default::default(),
            modes: Default::default(),
            truncating: false,
            fired: None,
            queue: 0,
            setting: Vec::new(),
            locks_fixed: None,
            ruling: Vec::new(),
            applier: None,
            marking: None,
            functions: Default::default(),
            serial: Default::default(),
            ending: None,
            monitor: None,
            comparing: Default::default(),
            own: Default::default(),
            own_from: None,
            committing: false,
            splicing: Default::default(),
            first_bytes: Default::default(),
            snapshot_catalog: None,
            seen: None,
            savepoints: Vec::new(),
            session: Default::default(),
            across: None,
            lent: None,
        }
    }

    /// Opens a snail to write, as its one writer, holding the pages its rounds read up to the size an
    /// open snail holds. Built without `standalone`, as inside PostgreSQL, a snail writes nothing:
    /// its commit would have to be PostgreSQL's.
    pub fn open_writing(path: &Path) -> Result<Snail> {
        #[cfg(feature = "standalone")]
        return Snail::open_writing_holding(path, HELD_BYTES);
        #[cfg(not(feature = "standalone"))]
        {
            let _ = path;
            Err(Error::new(
                "a snail built without `standalone` writes nothing: inside PostgreSQL its commit \
                 would have to be PostgreSQL's",
            ))
        }
    }

    /// Hands each commit from now on to the host before its root is written, which waits for the host
    /// to return (`carry`).
    pub fn carried_by(&mut self, host: Box<dyn crate::carry::Host>) -> Result<()> {
        match self.writer.as_mut() {
            Some(w) => {
                w.carried_by(host);
                Ok(())
            }
            None => Err(Error::new(
                "this snail was opened to read; open it to write",
            )),
        }
    }

    /// Opens a snail whose roots a host may have tagged, taking each only where `judge` says its
    /// host's transaction committed, as the round asking sees it. It holds no pages between rounds.
    pub fn open_judged(path: &Path, judge: std::rc::Rc<dyn crate::carry::Judge>) -> Result<Snail> {
        let reader = Reader::open(path)?;
        reader.judged_by(judge);
        Snail::opened(reader)
    }

    /// Opens a snail to write inside a host, as its one writer: every commit carried by `host`, a
    /// transaction's root tagged as the host tags it, and every root a host tagged taken only where
    /// `judge` says its transaction committed. Built with or without `standalone`, as inside
    /// PostgreSQL, whose commit is then the snail's: it holds no pages between rounds.
    pub fn open_carried(
        path: &Path,
        host: Box<dyn crate::carry::Host>,
        judge: std::rc::Rc<dyn crate::carry::Judge>,
    ) -> Result<Snail> {
        let (mut writer, _) = Writer::open(path)?;
        let mut snail = Snail::open_judged(path, judge)?;
        snail.slot = crate::lock::take_slot(writer.file())?;
        snail.group = Some((std::rc::Rc::new(across::Group::alone(path, snail.slot)?), 0));
        writer.carried_by(host);
        snail.writer = Some(writer);
        Ok(snail)
    }

    /// Writes from now on as the applier of `source`: on a snail marked a replica of `source`, the
    /// one writer it takes; on any other, a writer as any.
    pub fn applying(&mut self, source: &str) -> Result<()> {
        if self.writer.is_none() {
            return Err(Error::new(
                "this snail was opened to read; open it to write",
            ));
        }
        self.applier = Some(source.to_string());
        Ok(())
    }

    fn catalog(reader: &Reader, root: &Root) -> Result<Catalog> {
        let ddl = String::from_utf8(reader.catalog_text(root)?)
            .map_err(|_| Error::new("the catalog is not UTF-8"))?;
        let record = reader.oid_record(root)?;
        let mut catalog = Catalog::parse_recorded(&ddl, usize::MAX, &record)?;
        catalog.with_release(root.release)?;
        catalog.with_monetary(&root.monetary)?;
        catalog.with_text_search(root.text_search())?;
        catalog.collation = root.collation().to_string();
        catalog.missing = root.missing.clone();
        Ok(catalog)
    }

    /// The catalog `newest` names, where a commit moved it past `from`, with `own` declared on it:
    /// what a transaction's statements, `own` among them, name as committed, each of them `given`
    /// names keeping the OIDs it took (`own_on`). Refused in the words of the first of `own`
    /// refused there.
    fn committed_ddl(
        &self,
        newest: &Root,
        from: (Extent, u64),
        own: &str,
        given: &[change::Took],
    ) -> Result<Option<Catalog>> {
        if newest.catalog_named() == from {
            return Ok(None);
        }
        self.own_on(newest, own, given).map(Some)
    }

    /// The catalog `newest` names with `own` declared on it, each of its statements `given` names,
    /// by its place among them, taking its OIDs from the first it took; the root's record read with
    /// the text.
    fn own_on(&self, newest: &Root, own: &str, given: &[change::Took]) -> Result<Catalog> {
        let committed = String::from_utf8(self.reader.catalog_text(newest)?)
            .map_err(|_| Error::new("the catalog is not UTF-8"))?;
        let text = format!("{}\n{own}", crate::ddl::ended(&committed)?.trim_end());
        let mut record = self.reader.oid_record(newest)?;
        if !given.is_empty() {
            let at = Catalog::statements_in(&committed)?;
            record.extend(given.iter().map(|t| ((at + t.place) as u32, t.first)));
            record.sort_unstable();
        }
        let mut catalog = Catalog::parse_recorded(&text, usize::MAX, &record)?;
        catalog.with_release(newest.release)?;
        catalog.with_monetary(&crate::file::monetary_of(&catalog, &newest.monetary))?;
        catalog.with_text_search(newest.text_search())?;
        catalog.collation = newest.collation().to_string();
        catalog.missing = newest.missing.clone();
        Ok(catalog)
    }

    /// Begins a round after the first: the root read afresh, and the catalog read again if the file
    /// has moved to a new generation. The pages it read from the file.
    fn renew(&mut self) -> Result<u64> {
        let before = self.reader.pages_read();
        let root = self.reader.begin_round()?;
        if self.catalog_moved(&root) {
            self.catalog = Snail::catalog(&self.reader, &root)?;
        }
        // A commit that wrote no catalog may have let missing values go.
        self.catalog.missing = root.missing.clone();
        self.root = root;
        Ok(self.reader.pages_read() - before)
    }

    /// Whether the catalog must be read again for `root`: at every generation where the root holds
    /// its tables, and where it cut them, only once a commit wrote the catalog afresh.
    pub(super) fn catalog_moved(&self, root: &Root) -> bool {
        root.turn != self.root.turn
            && (root.cut.is_none() || root.catalog_named() != self.root.catalog_named())
    }

    /// The generation of the root the snail reads.
    pub fn generation(&self) -> u64 {
        self.root.generation
    }

    /// The turn of the root the snail reads, a commit's or a take's, as the free map's tags count
    /// them.
    pub fn turn(&self) -> u64 {
        self.root.turn
    }

    /// Where the snail is open to write, its writer's slot among the file's writers, by which the
    /// locks it holds are known to a writer waiting for one.
    pub fn writer_slot(&self) -> Option<u64> {
        self.writer.as_ref().map(|_| self.slot)
    }

    /// The most bytes of staged pages the snail held in memory at once, and the most its last round
    /// held in its room.
    #[doc(hidden)]
    pub fn held_most(&self) -> (u64, u64) {
        (self.reader.staged_most(), self.reader.room().most())
    }

    /// The tag of a transaction whose commit the root the snail reads holds and which its judge's
    /// round does not see, where there is one: the generation that round sees is no longer in the
    /// file.
    pub fn unseen(&self) -> Option<u64> {
        self.reader.unseen()
    }

    /// The source the snail is marked a replica of, where it is marked one: as the root it reads
    /// records it, or as the transaction under way leaves it.
    pub fn replica(&self) -> Option<&str> {
        match &self.marking {
            Some(m) => m.as_deref(),
            None => self.root.replica.as_deref(),
        }
    }

    /// The PostgreSQL release the file's OIDs came from, whose catalog names its reg* values.
    pub fn release(&self) -> u8 {
        self.root.release
    }

    /// Each money column's `lc_monetary`, as the file records it: its table, its column and the
    /// locale.
    pub fn monetary(&self) -> &[(String, String, String)] {
        &self.root.monetary
    }

    /// The file's `default_text_search_config`: the configuration a call naming none reads.
    pub fn text_search(&self) -> &str {
        self.root.text_search()
    }

    /// The transactions across snails whose commit this snail's root wrote, each naming the root it
    /// wrote into each other snail: kept until a writer of them all finds every one written. Rows
    /// such a transaction wrote here may stand on the null side of a join with another snail until
    /// its root is written.
    pub fn decided(&self) -> &[crate::file::Decision] {
        &self.root.decided
    }

    /// Where each sequence stands, as the file holds it: its last value and whether it was handed
    /// out; where the file holds none, where its DDL leaves it.
    pub fn sequences(&self) -> Result<Vec<(String, i64, bool)>> {
        let held = self.reader.sequence_states(&self.root)?;
        Ok(self
            .catalog
            .sequences
            .iter()
            .map(|s| match held.iter().find(|h| h.0 == s.name) {
                Some((name, last, called, _)) => (name.clone(), *last, *called),
                None => (s.name.clone(), s.last_value, s.is_called),
            })
            .collect())
    }

    /// The pages read from the file.
    pub fn pages_read(&self) -> u64 {
        self.reader.pages_read()
    }

    /// The pages found held, rather than read from the file.
    pub fn pages_held(&self) -> u64 {
        self.reader.pages_held()
    }

    /// The pages touched: read from the file, or found held.
    fn touched(&self) -> u64 {
        self.reader.pages_read() + self.reader.pages_held()
    }

    /// The orders of a table that hold every column a question reads, by their place.
    fn serving(&self, want: &Want) -> Result<Vec<usize>> {
        let table = want.table;
        let mut needed = condition_columns(want.side);
        needed.extend(want.columns.iter().copied());
        if let Some(k) = want.keys {
            needed.extend(k.columns.iter().copied());
        }
        let mut served = Vec::new();
        for o in 0..table.orders.len() {
            if needed.iter().all(|&c| table.orders[o].holds(c)) {
                let predicate = partial::Predicate::of(&self.catalog, table, &table.orders[o])?;
                if predicate.is_none_or(|p| p.implied_by(want.side)) {
                    served.push(o);
                }
            }
        }
        Ok(served)
    }

    /// The fewest of what each order that serves a question says at its top it reads at most, and the
    /// directory pages that read.
    pub(super) fn most_at_tops(&self, want: &Want) -> Result<(u64, u64)> {
        let (mut most, mut read) = (u64::MAX, 0);
        for o in self.serving(want)? {
            let walk = self.start(o, want)?;
            most = most.min(walk.top.1);
            read += walk.directory_pages;
        }
        if most == u64::MAX {
            return Err(Error::new(format!(
                "no order of {} holds every column the question reads",
                want.table.name
            )));
        }
        Ok((most, read))
    }

    /// One table's round: every order that serves it priced from its top, each walked one level
    /// further down while another order's bounds overlap its own, and the one whose exact pages are
    /// fewest read.
    fn part(&self, want: &Want, order: Option<&str>) -> Result<Part> {
        let table = want.table;
        let mut needed = condition_columns(want.side);
        needed.extend(want.columns.iter().copied());
        if let Some(k) = want.keys {
            needed.extend(k.columns.iter().copied());
        }
        // A partial strand holds only the rows its predicate admits, so it serves a question whose
        // conditions imply the predicate.
        let implied = |o: usize| -> Result<bool> {
            Ok(
                match partial::Predicate::of(&self.catalog, table, &table.orders[o])? {
                    Some(p) => p.implied_by(want.side),
                    None => true,
                },
            )
        };
        let mut served = Vec::new();
        for o in 0..table.orders.len() {
            if needed.iter().all(|&c| table.orders[o].holds(c)) && implied(o)? {
                served.push(o);
            }
        }
        if served.is_empty() {
            return Err(Error::new(format!(
                "no order of {} holds every column the question reads",
                table.name
            )));
        }
        let candidates: Vec<usize> = match order {
            Some(n) => {
                let o = table
                    .orders
                    .iter()
                    .position(|x| x.name == n)
                    .ok_or_else(|| Error::new(format!("{} has no order {n}", table.name)))?;
                if !implied(o)? {
                    return Err(Error::new(format!(
                        "{n} holds only the rows its predicate admits, WHERE {}, which the \
                         question does not imply",
                        table.orders[o].predicate.as_deref().unwrap_or_default()
                    )));
                }
                if !served.contains(&o) {
                    return Err(Error::new(format!(
                        "{n} does not hold every column the question reads"
                    )));
                }
                vec![o]
            }
            None => served.clone(),
        };
        let mut walks = Vec::new();
        for o in candidates {
            walks.push(self.start(o, want)?);
        }
        let mut out = vec![false; walks.len()];
        loop {
            let live: Vec<usize> = (0..walks.len()).filter(|&i| !out[i]).collect();
            // A held page is read from no file, so an order's fewest pages from the file are its fewest
            // less every column page held for it.
            let ranges: Vec<(u64, u64)> = live
                .iter()
                .map(|&i| {
                    let held = self
                        .reader
                        .held_under(order_tag(want.side.table, walks[i].order));
                    (walks[i].low.saturating_sub(held), walks[i].high)
                })
                .collect();
            // The directory pages an order reads next from the file count too: an order is out whose
            // fewest pages so counted are more than the most of an order walked to its blocks.
            let totals: Vec<(u64, u64)> = live
                .iter()
                .zip(&ranges)
                .map(|(&i, r)| {
                    let w = &walks[i];
                    let below = w.below().count() as u64 - self.reader.held_among(w.below());
                    let most = if w.level == 1 { below + r.1 } else { u64::MAX };
                    (below + r.0, most)
                })
                .collect();
            // Each ruling stands on its own count. Where together they leave no order, the column
            // pages alone rule, the count the choice below reads first.
            let by_columns = ruled_out(&ranges);
            let both: Vec<bool> = by_columns
                .iter()
                .zip(ruled_out(&totals))
                .map(|(&r, t)| r || t)
                .collect();
            let ruled = match both.iter().all(|&o| o) {
                true => by_columns,
                false => both,
            };
            for (k, o) in ruled.into_iter().enumerate() {
                out[live[k]] = o;
            }
            // The order whose fewest pages are fewest reads one level further down, alone.
            let next = next_down(
                live.iter()
                    .zip(&totals)
                    .filter(|(&i, _)| !out[i] && walks[i].level > 1 && walks[i].is_open())
                    .map(|(&i, t)| (i, t.0)),
            );
            match next {
                Some(i) => self.descend(&mut walks[i], want)?,
                None => break,
            }
        }
        // The rows the question holds are the same along every order: each walk bounds them.
        let rows = walks.iter().fold((0, u64::MAX), |(lo, hi), w| {
            (
                lo.max(w.rows_closed + w.rows_low),
                hi.min(w.rows_closed + w.rows_high),
            )
        });
        let table_rows = walks.first().map_or(0, |w| w.table_rows);
        let mut consulted = Vec::new();
        let mut plans = Vec::new();
        for (walk, out) in walks.into_iter().zip(out) {
            let name = table.orders[walk.order].name.clone();
            if out {
                consulted.push(Consulted {
                    order: name,
                    directory_pages: walk.directory_pages,
                    low: walk.low,
                    high: walk.high,
                    exact: None,
                    held: 0,
                });
                continue;
            }
            let plan = self.predict(walk, want)?;
            consulted.push(Consulted {
                order: name,
                directory_pages: plan.walk.directory_pages,
                low: plan.walk.low,
                high: plan.walk.high,
                exact: Some(plan.column_pages),
                held: plan.held,
            });
            plans.push(plan);
        }
        // The fewest pages from the file win; then the fewest touched, then the fewest directory pages.
        let best = (0..plans.len())
            .min_by_key(|&i| {
                let p = &plans[i];
                (
                    p.column_pages - p.held,
                    p.column_pages,
                    p.walk.directory_pages + p.map_pages,
                )
            })
            .unwrap();
        let plan = plans.swap_remove(best);
        // The order it reads goes on to read the maps of its blocks as it reaches them.
        let order_read = &table.orders[plan.walk.order].name;
        if let Some(c) = consulted.iter_mut().find(|c| &c.order == order_read) {
            c.directory_pages += plan.map_pages;
        }
        Ok(Part {
            plan,
            served: served
                .iter()
                .map(|&o| table.orders[o].name.clone())
                .collect(),
            consulted,
            rows,
            table_rows,
        })
    }

    /// A question on one table priced from its directory, on the root the snail last read: the order a
    /// round along it would read, its pages, and the rows the counts bound. It reads directory pages
    /// and page maps, never a column page.
    pub fn price(&self, sql: &str, order: Option<&str>) -> Result<Price> {
        let q = self.one_table(sql)?;
        let (want, _) = self.want_of(&q);
        let before = self.touched();
        let mut shown = want.table;
        let part = match self.along_elements(&q, &want, order)? {
            Along::Not => self.part(&want, order)?,
            Along::Table(part) => part,
            Along::Count(asked) => {
                shown = &self.catalog.tables[asked.sides[0].table];
                let w = Want {
                    table: shown,
                    side: &asked.sides[0],
                    columns: Vec::new(),
                    countable: asked.select.countable(),
                    keys: None,
                };
                self.part(&w, None)?
            }
            Along::Strands(chosen) => return self.price_along(&want, *chosen, before),
        };
        let row_bytes = row_bytes(&part.plan, want.table, want.columns.iter().copied());
        Ok(Price {
            row_bytes,
            order: shown.orders[part.plan.walk.order].name.clone(),
            served: part.served,
            consulted: part.consulted,
            table_rows: part.table_rows,
            rows_low: part.rows.0,
            rows_high: part.rows.1,
            rows_estimate: (part.plan.rows_estimate.round() as u64).clamp(part.rows.0, part.rows.1),
            keyless: part
                .plan
                .walk
                .texts
                .iter()
                .map(|&i| want.table.columns[want.side.texts[i].column].name.clone())
                .collect(),
            directory_pages: self.touched() - before,
            map_pages: part.plan.map_pages,
            column_pages: part.plan.column_pages,
            blocks: part.plan.blocks_read(),
        })
    }

    /// Begins a round on one table on the root the snail last read, its blocks handed out one at a
    /// time by `next_block`.
    pub fn scan(&self, sql: &str, order: Option<&str>) -> Result<Scan> {
        self.scan_question(self.one_table(sql)?, order)
    }

    fn scan_question(&self, q: Question, order: Option<&str>) -> Result<Scan> {
        let (want, columns) = self.want_of(&q);
        let (mut before, mut held_before) = (self.touched(), self.pages_held());
        let (part, kept, strands) = match self.along_elements(&q, &want, order)? {
            Along::Not => (self.part(&want, order)?, None, Round::default()),
            Along::Table(part) => (part, None, Round::default()),
            Along::Count(asked) => return self.scan_question(*asked, None),
            Along::Strands(chosen) => {
                let (kept, strands, _) = self.keys_of(want.table, &chosen)?;
                (before, held_before) = (self.touched(), self.pages_held());
                let w = Want {
                    table: want.table,
                    side: want.side,
                    columns: want.columns.clone(),
                    countable: want.countable.filter(|_| kept.is_none()),
                    keys: kept.as_ref(),
                };
                let part = self.part(&w, None)?;
                (part, kept, strands)
            }
        };
        self.mark_read(want.side.table, &part.plan.walk)?;
        let w = &part.plan.walk;
        let round = Round {
            order: want.table.orders[w.order].name.clone(),
            served: part.served.clone(),
            consulted: part.consulted.clone(),
            directory_pages: self.touched() - before,
            directory_pages_held: self.pages_held() - held_before,
            directory_pages_predicted: self.touched() - before + part.plan.map_pages,
            column_pages_top_low: w.top.0,
            column_pages_top_high: w.top.1,
            column_pages_low: w.low,
            column_pages_high: w.high,
            column_pages_predicted: part.plan.column_pages,
            entries: w.statuses.0 + w.statuses.1 + w.statuses.2,
            entries_none: w.statuses.0,
            entries_may: w.statuses.1,
            entries_must: w.statuses.2,
            blocks_read: part.plan.blocks_read(),
            ..Default::default()
        };
        // Ordered as the order it reads leads, each block's rows come in their order, those written
        // after its sorted ones put in their place: a block at a time.
        let o = &want.table.orders[w.order];
        let inputs = q.select.inputs();
        let led = q.order.len() <= o.levels.len()
            && q.order.iter().enumerate().all(|(i, s)| {
                inputs.get(s.at).is_some_and(|k| {
                    !matches!(k, Key::Month(_))
                        && o.levels[i] == crate::catalog::Level::Column(k.col().column)
                        && o.desc[i] == s.desc
                        && o.nulls_first[i] == s.nulls_first
                })
            });
        let whole =
            !(matches!(q.select, question::Select::Rows(_)) && (q.order.is_empty() || led));
        let counted = (w.counted, w.counted_months);
        Ok(Scan {
            q,
            kept,
            strands,
            plan: part.plan,
            columns,
            next: 0,
            whole,
            done: false,
            turn: self.root.turn,
            counted,
            round,
        })
    }

    /// Begins a round on one table, a question with no condition, that hands out `rows` of its live
    /// rows, each set of them as likely as any other by the counts, its blocks one at a time by
    /// `next_block`, reading only the column pages that hold them; with the live rows the table
    /// holds. `random` draws a number from 0 up to 1.
    pub fn sample(
        &self,
        sql: &str,
        rows: u64,
        random: &mut dyn FnMut() -> f64,
    ) -> Result<(Scan, u64)> {
        let mut scan = self.scan(sql, None)?;
        if !scan.q.sides[0].is_whole() {
            return Err(Error::new(format!(
                "a sample is drawn from a whole table: {sql}"
            )));
        }
        let live = scan.plan.live_rows();
        let (touched, held) = (self.touched(), self.pages_held());
        {
            let (want, _) = self.want_of(&scan.q);
            self.keep_rows(&mut scan.plan, &drawn(live, rows, random), &want)?;
        }
        scan.round.directory_pages += self.touched() - touched;
        scan.round.directory_pages_held += self.pages_held() - held;
        scan.round.directory_pages_predicted = scan.round.directory_pages + scan.plan.map_pages;
        scan.round.column_pages_predicted = scan.plan.column_pages;
        scan.round.blocks_read = scan.plan.blocks_read();
        Ok((scan, live))
    }

    /// The next block's rows of a round `scan` began, or none once every block has come. A question
    /// that groups, counts or orders its rows comes out in one batch.
    pub fn next_block(&self, scan: &mut Scan) -> Result<Option<RecordBatch>> {
        if scan.done {
            return Ok(None);
        }
        if scan.turn != self.root.turn {
            return Err(Error::new("a scan goes on only on the root it began on"));
        }
        let table = &self.catalog.tables[scan.q.sides[0].table];
        let want = Want {
            table,
            side: &scan.q.sides[0],
            columns: scan.columns.iter().map(|c| c.0).collect(),
            countable: scan.q.select.countable().filter(|_| scan.kept.is_none()),
            keys: scan.kept.as_ref(),
        };
        let blocks = scan.plan.blocks_read() as usize;
        let (read0, walked, taken) = (
            self.reader.pages_read(),
            self.walked.get(),
            self.taken.get(),
        );
        let maps0 = scan.plan.maps_read();
        let mut answer = Answer::new(&scan.q.select).typed(&[table]);
        let range = if scan.whole {
            scan.next..blocks
        } else {
            scan.next..(scan.next + 1).min(blocks)
        };
        if range.is_empty() && !scan.whole {
            scan.done = true;
            return Ok(None);
        }
        scan.next = range.end;
        self.scan_blocks(&scan.plan, &want, &scan.columns, &mut answer, range)?;
        if scan.whole {
            answer.counted(scan.counted.0, &scan.counted.1, scan.q.select.countable());
            scan.done = true;
        }
        let batch = answer.finish(&[table], &scan.q.select, &scan.q.order)?;
        let r = &mut scan.round;
        let maps = scan.plan.maps_read();
        r.column_pages_read += self.reader.pages_read() - read0 - (maps.file - maps0.file);
        r.column_pages_held = scan.plan.held_read();
        r.directory_pages += maps.touched - maps0.touched;
        r.directory_pages_held += maps.held - maps0.held;
        r.rows += batch.num_rows() as u64;
        r.rows_walked += self.walked.get() - walked;
        r.rows_taken += self.taken.get() - taken;
        Ok(Some(batch))
    }

    /// Answers a question on one table as `ask` does, each block's rows handed to `each` as they are
    /// read: a question that groups, counts or orders its rows hands over one batch at the end.
    pub fn ask_each(
        &mut self,
        sql: &str,
        order: Option<&str>,
        each: &mut dyn FnMut(RecordBatch) -> Result<()>,
    ) -> Result<Round> {
        let pages_at_start = self.begin_round()?;
        let _clocked = crate::scalars::clocked(self.clock.0, self.clock.1);
        let _zoned = self.in_zone();
        let _named = crate::oids::named(self.catalog.oids.clone());
        let _shown = self.showing(sql);
        let _deparsing = crate::deparse::holding(&self.catalog, sql);
        let _configs = crate::tsearch::holding(&self.catalog.ts_configs);
        let _standing = sequences::standing(&self.catalog, sql, || self.sequences_newest())?;
        let _drawing = prng::lending(&self.drawing);
        let mut scan = self.scan(sql, order)?;
        while let Some(batch) = self.next_block(&mut scan)? {
            each(batch)?;
        }
        let mut round = scan.round();
        round.pages_at_start = pages_at_start;
        self.serial_alone_ends()?;
        Ok(round)
    }

    /// Begins a round: it reads what was committed when it begins; in a transaction, with the
    /// transaction's own changes in place. The pages it read to begin.
    fn begin_round(&mut self) -> Result<u64> {
        if self.aborted {
            return Err(Error::new(change::ABORTED));
        }
        let begun = self.begun.is_some();
        let pages_at_start = if self.writer.is_some() && self.levels.serializable(begun) {
            let before = self.reader.pages_read();
            self.serial_snapshot(begun)?;
            self.held = begun;
            self.reader.pages_read() - before
        } else if self.begun.is_none() {
            self.renew()?
        } else if self.rounds > 0 && !self.held {
            let pages = self.renew_in_transaction()?;
            // At REPEATABLE READ, the generation the first read takes is the transaction's.
            self.held = self.levels.repeatable(true);
            pages
        } else {
            0
        };
        self.rounds += 1;
        // Its clock is its transaction's, begun at BEGIN or with the round alone.
        let at = change::wall_micros();
        self.clock.1 = at;
        if self.begun.is_none() {
            self.clock.0 = at;
        } else {
            self.levels.read();
        }
        Ok(pages_at_start)
    }

    /// A question on one table, refused as anything else.
    fn one_table(&self, sql: &str) -> Result<Question> {
        let q = question::parse(&self.catalog, sql)?;
        if q.sides.len() != 1 {
            return Err(Error::new(
                "a question on two tables is not priced or scanned alone",
            ));
        }
        Ok(q)
    }

    /// What a round on one table reads: the columns of the answer's inputs, each with whether it is
    /// read for its month.
    fn want_of<'a>(&'a self, q: &'a Question) -> (Want<'a>, Vec<(usize, bool)>) {
        let table = &self.catalog.tables[q.sides[0].table];
        let columns: Vec<(usize, bool)> = q
            .select
            .inputs()
            .iter()
            .map(|k| (k.col().column, matches!(k, Key::Month(_))))
            .collect();
        let want = Want {
            table,
            side: &q.sides[0],
            columns: columns.iter().map(|c| c.0).collect(),
            countable: q.select.countable(),
            keys: None,
        };
        (want, columns)
    }

    /// Answers a question, along the order named or the one whose pages are fewest: one round.
    pub fn ask(&mut self, sql: &str, order: Option<&str>) -> Result<(RecordBatch, Round)> {
        let asked = self.ask_given(sql, order, &[]);
        self.asked_alone()?;
        asked
    }

    /// A question a session asked alone, or between the statements of a transaction that holds no
    /// snapshot then: the generation its round held let go, as 18.6's session holds none then.
    fn asked_alone(&mut self) -> Result<()> {
        match self.writer.is_some() {
            true => self.let_go_ended(),
            false => Ok(()),
        }
    }

    /// The pages it has written since it was opened to write, its roots among them: those a
    /// statement wrote before it was refused, the draws it made committed, by the difference.
    pub fn pages_written(&self) -> u64 {
        self.written()
    }

    /// An answer's rows as `answer_text` writes them, under the session's TimeZone as it stands:
    /// what PostgreSQL hands a client reading rows as text, a timestamptz on the session zone's
    /// clock, and an OID of the file's own objects in a reg* type by its name.
    pub fn text_of(&self, batch: &RecordBatch) -> Result<Vec<Vec<Option<String>>>> {
        let _zoned = self.in_zone();
        let _named = crate::oids::named(self.session_oids());
        answer_text(batch)
    }

    /// Gives each round from now on the room `sizes` names: the bytes it holds its rows and the pages
    /// it keeps for its later reads in, 128 MB unless told otherwise; the directory it writes the rows
    /// past them to, a file of its own removed as soon as it is opened; and the most it writes there.
    pub fn size_rounds(&mut self, sizes: crate::room::Sizes) {
        self.reader.room().set_sizes(sizes);
    }

    /// The room each round is given.
    pub fn round_sizes(&self) -> crate::room::Sizes {
        self.reader.room().sizes()
    }

    /// The pages the last round wrote past its room, and those it read back: a statement's whole,
    /// where its parts' rounds lay in its own.
    pub fn spilled(&self) -> (u64, u64) {
        self.reader.room().spill_pages()
    }

    /// Hands the snail a function of its caller's, which its questions and statements then call by
    /// its name as any function: refused where PostgreSQL or the snail's DDL has a function of its
    /// name, or a form of the same arguments is handed already.
    pub fn hand(&mut self, f: handed::Function) -> Result<()> {
        handed::hand(&mut self.functions, &self.catalog, f)
    }

    /// Answers a question with its parameters, `$1` and on, each given as text or as NULL
    /// (`Param`): one round.
    pub fn ask_with<P: Param>(
        &mut self,
        sql: &str,
        order: Option<&str>,
        params: &[P],
    ) -> Result<(RecordBatch, Round)> {
        let asked = self.ask_given(sql, order, &given(params));
        self.asked_alone()?;
        asked
    }

    /// A question answered as `ask_with` answers it, its parameters as the round reads them.
    pub(super) fn ask_given(
        &mut self,
        sql: &str,
        order: Option<&str>,
        params: &[Option<String>],
    ) -> Result<(RecordBatch, Round)> {
        // A session that made its TEMP snail asks across this one and it.
        if (self.across.is_some() || self.makes_temp(sql)) && order.is_none() {
            return self.across_temp(|s| s.ask_with(sql, params));
        }
        let asked = self.round_asked(sql, order, params);
        // At SERIALIZABLE a round that fails fails its transaction.
        let begun = self.begun.is_some();
        match &asked {
            Err(_) if self.levels.serializable(begun) && self.writer.is_some() => {
                if !self.aborted {
                    self.failed()?;
                }
            }
            Err(_) => {}
            Ok(_) => self.serial_alone_ends()?,
        }
        asked
    }

    /// A protocol's Parse of a statement given its parameters: each typed as PostgreSQL's parse
    /// analysis types them before anything runs, and refused where that reading refuses it.
    pub(super) fn parameters_read(&self, sql: &str, params: &[Option<String>]) -> Result<()> {
        if params.is_empty() {
            return Ok(());
        }
        let _named = crate::oids::named(self.catalog.oids.clone());
        match crate::deparse::params::types(&self.catalog, sql, &[], true) {
            Err(e) if crate::deparse::params::refuses(&e) => Err(e),
            _ => Ok(()),
        }
    }

    fn round_asked(
        &mut self,
        sql: &str,
        order: Option<&str>,
        params: &[Option<String>],
    ) -> Result<(RecordBatch, Round)> {
        let _shown = self.showing(sql);
        // In a transaction of one snapshot a question names as committed.
        if !self.aborted {
            self.named_as_committed()?;
        }
        // Each name found along the session's search path; a WITH holding a write below the top
        // level refused before any table is read through.
        let _securing = policed::securing(self.row_security());
        let through = {
            let _zoned = self.in_zone();
            statement::nested_writes_refused(&self.catalog, sql)?;
            // The tables it reads read through their row-level security policies.
            let policed = policed::question(&self.catalog, sql)?;
            let sql = policed.as_deref().unwrap_or(sql);
            crate::hierarchy::through(&self.catalog, sql)?.or(policed)
        };
        let sql = through.as_deref().unwrap_or(sql);
        self.parameters_read(sql, params)?;
        let pages_at_start = self.begin_round()?;
        let _clocked = crate::scalars::clocked(self.clock.0, self.clock.1);
        let _zoned = self.in_zone();
        let _named = crate::oids::named(self.catalog.oids.clone());
        let _deparsing = crate::deparse::holding(&self.catalog, sql);
        let _configs = crate::tsearch::holding(&self.catalog.ts_configs);
        let _standing = sequences::standing(&self.catalog, sql, || self.sequences_newest())?;
        let _handed = handed::holding(&self.functions);
        let _own = own::holding(&self.catalog);
        let _prepared = prepared::viewing(&self.session.prepared);
        let _drawing = prng::lending(&self.drawing);
        let viewing = settings::viewing(self.settings_view());
        let _timing = self.timing();
        let room = self.reader.room();
        let _room = self.entered_round(&room);
        self.wasted.borrow_mut().clear();
        // Its constants folded before any row is read, as PostgreSQL's planner folds them; its
        // parameters' values among them, as a statement bound to them is planned.
        let shut = match params.is_empty() {
            true => folded::folded(&self.catalog, sql, Some(&*self))?,
            false => match statement::with_params(sql, params) {
                Ok(bound) => folded::folded(&self.catalog, &bound, Some(&*self))?,
                Err(_) => false,
            },
        };
        // One whose one-time conditions shut out every row its plan reads is answered as it is
        // over tables holding none, but where it reads the catalog, whose rows are no table's.
        let shut = shut && order.is_none() && !crate::pgcatalog::names_catalog(sql);
        // A question that calls the sequence functions is asked on a tab, and again over what its
        // calls came to wherever a run owed the file, drawing again from where it began.
        let began = self.drawing.stands();
        // The custom settings it met stand for the session, answered or refused, as 18.6 keeps a
        // placeholder; what set_config set once the question is answered, read beside a writer, on
        // the writer, as the calls before it set theirs.
        let answered = (|| -> Result<_> {
            Ok(match self.sequence_runs(sql)? {
                None => match locking::clauses(sql)? {
                    Some(l) => self.ask_locking(l, order, params)?,
                    None if shut => self.answer_over_none(sql, params)?,
                    None => self.answer_with(sql, order, params)?,
                },
                Some(mut runs) => loop {
                    self.drawing.put_back(began);
                    // Read again from its start, each call of a body that writes answered as before.
                    own::writing::read_again();
                    let tabbing = self.tab_for(&runs);
                    let asked = match locking::clauses(sql) {
                        Ok(Some(l)) => self.ask_locking(l, order, params),
                        Ok(None) if shut => self.answer_over_none(sql, params),
                        Ok(None) => self.answer_with(sql, order, params),
                        Err(e) => Err(e),
                    };
                    let tab = tabbing.ended();
                    if tab.owes() {
                        self.replay_run(&mut runs, &tab)?;
                        continue;
                    }
                    self.took_tab(tab);
                    break asked?;
                },
            })
        })();
        self.met_kept(viewing.met());
        let (batch, mut round) = answered?;
        for (name, taken, local) in own::writing::set_on_writer(viewing.changed())? {
            self.take_setting(&name, taken, local)?;
        }
        round.pages_at_start = pages_at_start;
        let wasted = self.wasted.take();
        if !wasted.is_empty() {
            (round.blocks_pruned, round.pages_written) = self.round_wasted(wasted)?;
        }
        Ok((batch, round))
    }

    /// A question whose one-time conditions shut out every row its plan reads, answered as it is
    /// over tables holding none.
    fn answer_over_none(&self, sql: &str, params: &[Option<String>]) -> Result<(RecordBatch, Round)> {
        let sql = &*spelled::scanned(sql, self.catalog.release)?;
        question::unlocked_words(sql)?;
        relations::unread_clauses(sql)?;
        let sql = &*spelled::spelled(sql)?;
        relations::ctid_refused(sql)?;
        let parsed = image::parse_sql(sql)?;
        let [sqlparser::ast::Statement::Query(q)] = parsed.as_slice() else {
            return self.answer_with(sql, None, params);
        };
        question::unlocked(q)?;
        let _rows = handed::rows_of(&self.catalog);
        let q = pipeline::windows::written(&spelled::between_written(q))?;
        let mut q = computed(&self.catalog, &q)?.unwrap_or(q);
        // Its WHERE reaches no row: nothing in it is made, a VALUES list of a subquery's among it.
        if let sqlparser::ast::SetExpr::Select(s) = q.body.as_mut() {
            if s.selection.is_some() {
                s.selection = Some(sqlparser::ast::Expr::Value(
                    sqlparser::ast::Value::Boolean(false).into(),
                ));
            }
        }
        let (batch, mut round) = relations::answer(&Shut(self, relations::Empty(&self.catalog)), &q, params)?;
        round.bytes_held = crate::room::current().expect("a round under way has its room").most();
        Ok((batch, round))
    }

    /// A question answered on the file as this round reads it.
    fn answer(&self, sql: &str, order: Option<&str>) -> Result<(RecordBatch, Round)> {
        self.answer_with(sql, order, &[])
    }

    fn answer_with(
        &self,
        sql: &str,
        order: Option<&str>,
        params: &[Option<String>],
    ) -> Result<(RecordBatch, Round)> {
        self.unlogged_on_replica(sql)?;
        self.elsewhere_views(sql)?;
        made::unpopulated_read(&self.catalog, sql)?;
        let room = self.reader.room();
        let entered = self.entered_round(&room);
        let (batch, mut round) = self
            .answer_in_room(sql, order, params)
            .map_err(|e| relations::heap_version(e, sql))?;
        let room = crate::room::current().expect("a round under way has its room");
        round.bytes_held = room.most();
        (round.spill_pages_written, round.spill_pages_read) = room.spill_pages();
        drop(entered);
        Ok((batch, round))
    }

    /// A statement reading a view its snail made beside other snails refused by name, where this
    /// round does not hold them.
    pub(super) fn elsewhere_views(&self, sql: &str) -> Result<()> {
        if self.catalog.views.iter().all(|v| v.elsewhere.is_none()) {
            return Ok(());
        }
        match tablelock::opened_elsewhere(&self.catalog, sql) {
            Some((view, why)) => Err(Error::new(format!("{view}: {why}"))),
            None => Ok(()),
        }
    }

    /// A question reading an UNLOGGED table refused on a snail marked a replica, as PostgreSQL's
    /// standby refuses one during recovery; its pages are carried all the same.
    fn unlogged_on_replica(&self, sql: &str) -> Result<()> {
        if self.replica().is_none() || self.catalog.unlogged.is_empty() {
            return Ok(());
        }
        let unlogged = |n: &str| self.catalog.unlogged.iter().any(|u| crate::oids::full(u) == n);
        for oid in tablelock::opened_named(&self.catalog, sql) {
            if let Some(crate::oids::Object::Class(n)) = self.catalog.oids.object(oid) {
                if unlogged(n) {
                    return Err(Error::coded(
                        "0A000",
                        "cannot access temporary or unlogged relations during recovery",
                    ));
                }
            }
        }
        Ok(())
    }

    /// A question answered on the file as this round reads it, each row handed to `sink` as it is
    /// made, read as the pipeline over several relations reads it.
    pub(in crate::read) fn answer_each(
        &self,
        sql: &str,
        sink: &mut dyn relations::Taking,
    ) -> Result<Round> {
        let room = self.reader.room();
        let entered = self.entered_round(&room);
        if let Some(l) = self.lent.as_deref().filter(|l| l.beside(sql)) {
            let (_, round) = self.lent_answered(l, sql, &[], Some(sink))?;
            drop(entered);
            return Ok(round);
        }
        let sql = &*spelled::scanned(sql, self.catalog.release)?;
        question::unlocked_words(sql)?;
        relations::unread_clauses(sql)?;
        let sql = &*spelled::spelled(sql)?;
        relations::ctid_refused(sql)?;
        let parsed = image::parse_sql(sql)?;
        let [sqlparser::ast::Statement::Query(q)] = parsed.as_slice() else {
            return Err(Error::new("a question's rows are read one at a time only of a question"));
        };
        question::unlocked(q)?;
        let q = computed(&self.catalog, q)?.unwrap_or_else(|| (**q).clone());
        let _rows = handed::rows_of(&self.catalog);
        let mut q = pipeline::windows::written(&spelled::between_written(&q))?;
        limited::pushed(&mut q, &self.catalog);
        relations::whole_rows_in_ons(&mut q, &self.catalog);
        outputs::dropped(&mut q, &self.catalog);
        let mut round = relations::answer_each(self, &q, &[], sink)?;
        let room = crate::room::current().expect("a round under way has its room");
        round.bytes_held = room.most();
        (round.spill_pages_written, round.spill_pages_read) = room.spill_pages();
        drop(entered);
        Ok(round)
    }

    fn answer_in_room(
        &self,
        sql: &str,
        order: Option<&str>,
        params: &[Option<String>],
    ) -> Result<(RecordBatch, Round)> {
        if let Some(l) = self.lent.as_deref().filter(|l| l.beside(sql)) {
            return self.lent_answered(l, sql, params, None).map(|(b, r)| (b.expect("an answer"), r));
        }
        let sql = &*spelled::scanned(sql, self.catalog.release)?;
        question::unlocked_words(sql)?;
        relations::unread_clauses(sql)?;
        let sql = &*spelled::spelled(sql)?;
        relations::ctid_refused(sql)?;
        let parsed = image::parse_sql(sql)?;
        if let [sqlparser::ast::Statement::Query(q)] = parsed.as_slice() {
            question::unlocked(q)?;
            // A step its statement holds is read by the pipeline.
            if pulled::names_held(q) && order.is_none() {
                return self.ask_pipeline(q, params);
            }
            if let Some(r) = computed(&self.catalog, q)? {
                if order.is_some() {
                    return Err(Error::new(
                        "a question that reads a virtual column reads its table along its own order",
                    ));
                }
                return self.ask_pipeline(&r, params);
            }
            // A derived table 18.6 pulls up is read as the question around it written out.
            if let Some(up) = relations::pulled_up(&self.catalog, q) {
                // Unless a column taken up carries its collation, which its text cannot: the
                // pipeline takes it up as it reads it, choosing its orders itself.
                if !collate::carries(&up) {
                    return self.answer_in_room(&image::written(&up), order, params);
                }
                if order.is_some() {
                    return Err(Error::new(
                        "a question taking up a column that carries its collation chooses its orders \
                         itself",
                    ));
                }
                return self.ask_pipeline(q, params);
            }
            // A subquery is read by the pipeline over several relations.
            if subqueries::held(q) {
                if order.is_some() {
                    return Err(Error::new(
                        "a question holding a subquery chooses its orders itself",
                    ));
                }
                return self.ask_pipeline(q, params);
            }
            // So is a call of the file's function whose body reads relations, which asks the snail.
            if own::reads_relations(&self.catalog, q) {
                if order.is_some() {
                    return Err(Error::new(
                        "a question calling a function whose body reads relations chooses its \
                         orders itself",
                    ));
                }
                return self.ask_pipeline(q, params);
            }
            // So is a call running a question by its text.
            if tsearch::runs_text(q) || xmlkin::runs_text(q) {
                if order.is_some() {
                    return Err(Error::new(
                        "a question calling a function that runs a question by its text chooses \
                         its orders itself",
                    ));
                }
                return self.ask_pipeline(q, params);
            }
            // Ordered by a distance from a point: along a strand on the plane, or left to the read below.
            let priced = match self.ask_nearest(q, order, params)? {
                nearest::Nearest::Answered(batch, round) => return Ok((batch, round)),
                nearest::Nearest::Table(touched, held) => Some((touched, held)),
                nearest::Nearest::Not => None,
            };
            if let Some((touched, held)) = priced {
                let (batch, mut round) = self.ask_pipeline(q, params)?;
                round.directory_pages += touched;
                round.directory_pages_held += held;
                round.directory_pages_predicted += touched;
                return Ok((batch, round));
            }
            // One table under an alias renaming its columns, asked along an order: asked again with
            // the table's own names, each output keeping its name.
            if order.is_some() && relations::renames_columns(q) {
                if let Some(back) = renamed::named_back(&self.catalog, q)? {
                    return self.answer_in_room(&image::written(&back), order, params);
                }
            }
            let relations = relations::is_set_operation(q)
                || relations::is_values(q)
                || relations::renames_columns(q);
            if pipeline::is_pipeline(q)
                || relations
                || pipeline::tests_null_by_rows(&self.catalog, q)
                || pipeline::reads_per_row(&self.catalog, q)
                || pipeline::reads_whole_rows(&self.catalog, q)
                || image::asks_an_operator(sql)
            {
                if order.is_some() && relations {
                    return Err(self.along_its_own_order(sql));
                }
                // A question of one table the pipeline reads is read along the order named.
                if order.is_some() && pipeline::is_pipeline(q) {
                    return self.ask_pipeline_along(q, params, order);
                }
                return self.ask_pipeline(q, params);
            }
            // What the question path does not read, a pipeline reads: a view, a sequence read as a
            // relation, and parameters, among them.
            if relations::names_a_view(&self.catalog, q)
                || relations::names_a_sequence(&self.catalog, q)
                || crate::pgcatalog::names_catalog(sql)
                || !params.is_empty()
                || pipeline::hands_over(q) && question::parse(&self.catalog, sql).is_err()
                || elements::read_a_row_at_a_time(&self.catalog, q)
                    && question::parse(&self.catalog, sql).is_err()
                || own::calls(&self.catalog, q) && question::parse(&self.catalog, sql).is_err()
            {
                if order.is_some() {
                    // One of one table the pipeline reads is read along the order named; a view, a
                    // sequence, the catalog or parameters are not.
                    if relations::names_a_view(&self.catalog, q)
                        || relations::names_a_sequence(&self.catalog, q)
                        || crate::pgcatalog::names_catalog(sql)
                        || !params.is_empty()
                    {
                        return Err(self.along_its_own_order(sql));
                    }
                    return self.ask_pipeline_along(q, params, order);
                }
                return self.ask_pipeline(q, params);
            }
        }
        if !params.is_empty() {
            return Err(Error::new(
                "parameters are read only in a question on one table",
            ));
        }
        let q = match (question::parse(&self.catalog, sql), parsed.as_slice()) {
            (Ok(q), _) => q,
            // What the question path does not read by its keys, the pipeline reads a row at a time.
            (Err(e), [sqlparser::ast::Statement::Query(q)]) if question::handed_on(&e) => {
                return self.ask_pipeline_along(q, params, order);
            }
            (Err(e), _) => return Err(e),
        };
        match q.sides.len() {
            1 => self.ask_one(&q, order),
            _ if order.is_some() => Err(Error::new("a join chooses its orders itself")),
            _ => match (self.ask_join(&q), parsed.as_slice()) {
                (Err(e), [sqlparser::ast::Statement::Query(q)]) if join::past_the_room(&e) => {
                    self.ask_pipeline(q, params)
                }
                (r, _) => r,
            },
        }
    }

    /// The refusal of a question a pipeline reads, asked along an order: PostgreSQL's where it
    /// refuses the question as it types it, an operator or a call no form takes, before the order's.
    fn along_its_own_order(&self, sql: &str) -> Error {
        match question::parse(&self.catalog, sql) {
            Err(e) if e.sqlstate() == Some("42883") => e,
            _ => Error::new("a pipeline reads its table along its own order"),
        }
    }

    /// A question read as a pipeline: its one table read whole along its own order, then its steps;
    /// one over several relations, each step's FROM met as one.
    fn ask_pipeline(
        &self,
        q: &sqlparser::ast::Query,
        params: &[Option<String>],
    ) -> Result<(RecordBatch, Round)> {
        self.ask_pipeline_along(q, params, None)
    }

    /// The same, its one table read whole along the order `named` where one is; a question the
    /// pipeline reads over anything else refused along it.
    fn ask_pipeline_along(
        &self,
        q: &sqlparser::ast::Query,
        params: &[Option<String>],
        named: Option<&str>,
    ) -> Result<(RecordBatch, Round)> {
        let _rows = handed::rows_of(&self.catalog);
        let unbounded = pipeline::unbounded_taken();
        let mut q = pipeline::windows::written(&spelled::between_written(q))?;
        // Its cut taken by a FROM subquery it reads alone, and each output of its subqueries nothing
        // reads left unmade.
        limited::pushed(&mut q, &self.catalog);
        relations::whole_rows_in_ons(&mut q, &self.catalog);
        outputs::dropped(&mut q, &self.catalog);
        let q = &q;
        // A question naming a system column reads it where each table holds it past its own.
        let names_system = {
            let t = image::written(q).to_lowercase();
            t.contains("ctid") || t.contains("tableoid") || crate::pgcatalog::names_catalog(&t)
        };
        if relations::several(&self.catalog, q)
            || subqueries::held(q)
            || pipeline::samples(q)
            || names_system
            || pipeline::reads_whole_rows(&self.catalog, q)
            || tsearch::runs_text(q)
            || xmlkin::runs_text(q)
            || own::reads_relations(&self.catalog, q)
            || relations::renames_columns(q)
            || relations::names_a_sequence(&self.catalog, q)
            || pulled::names_held(q)
        {
            if named.is_some() {
                return Err(self.along_its_own_order(&q.to_string()));
            }
            return relations::answer(self, q, params);
        }
        let name = pipeline::table_named(q)?;
        let table = self
            .catalog
            .table_named(&name)
            .ok_or_else(|| Error::new(format!("relation \"{name}\" does not exist")))?;
        let order = table
            .orders
            .iter()
            .find(|o| o.table_order)
            .ok_or_else(|| Error::new(format!("{} has no order of its own", table.name)))?;
        // The columns it stores and its question names, every one where it names a virtual one, which
        // a step computes from them, or reads a star; one, where it names none.
        let words = pipeline::named_words(q);
        let all = words.as_ref().is_none_or(|w| {
            table.columns.iter().any(|c| c.is_virtual() && w.contains(&c.name))
        });
        let mut stored: Vec<usize> = (0..table.columns.len())
            .filter(|&c| !table.columns[c].is_virtual())
            .filter(|&c| all || words.as_ref().is_some_and(|w| w.contains(&table.columns[c].name)))
            .collect();
        if stored.is_empty() {
            stored.extend((0..table.columns.len()).find(|&c| !table.columns[c].is_virtual()));
        }
        let columns = stored
            .iter()
            .map(|&c| format!("\"{}\"", table.columns[c].name.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(", ");
        let (from, keyed) = keyed_conjuncts(q, table, order);
        let base = relations::parsed(&self.catalog, &columns, &from, &keyed)?;
        // The table's order carries its windows where it is one level, unique, every row its own
        // peer: its key's column, NOT NULL, or holding at most one NULL, last.
        let along = match (order.unique, order.levels.as_slice()) {
            (true, [crate::catalog::Level::Column(c)])
                if table.columns[*c].not_null
                    || (!order.nulls_first[0] && !order.nulls_distinct) =>
            {
                stored.iter().position(|x| x == c)
            }
            _ => None,
        };
        let names = stored
            .iter()
            .map(|&c| table.columns[c].name.clone())
            .collect();
        // Every column, which a missing column's HINT is chosen among.
        let every: Vec<String> = table.columns.iter().map(|c| c.name.clone()).collect();
        let types = stored.iter().map(|&c| Some(table.columns[c].ty)).collect();
        let primary: Vec<String> = table
            .orders
            .iter()
            .find(|o| o.constraint.as_ref().is_some_and(|k| k.primary))
            .map(|o| {
                o.levels
                    .iter()
                    .map(|l| table.columns[l.column()].name.clone())
                    .collect()
            })
            .unwrap_or_default();
        // A strand the question's windows read along, a partition at a time, where its pages are
        // fewer than the table's own order's with the sort it saves; the rows of each block in
        // their place among its sorted rows.
        let priced = (self.touched(), self.pages_held());
        // A DISTINCT whose runs come along the strand is read no further than its cut's rows.
        let strand = match strands::of_step(q, table, &stored) {
            Some(_) if named.is_some() => None,
            Some(s) if self.strand_wins_for(
                &base,
                table,
                s.0,
                Some(&order.name),
                match s.2 {
                    strands::Led::Runs(_) => strands::first_rows(q),
                    _ => None,
                },
            )? => Some(s),
            _ => None,
        };
        // Another order read backward where its levels so give the ORDER BY, a strand whose blocks
        // are read last first, where it wins as a strand does: its rows told in order only where
        // the scan reads it so.
        let back_strand = match (&strand, named) {
            (None, None) => match strands::backward_along(q, table, order, &stored) {
                Some(s) if self.strand_wins_for(
                    &base,
                    table,
                    s.0,
                    Some(&order.name),
                    strands::first_rows(q),
                )? => Some(s),
                _ => None,
            },
            _ => None,
        };
        let strand_back = back_strand.is_some();
        let strand = strand.or(back_strand);
        let priced = (self.touched() - priced.0, self.pages_held() - priced.1);
        // Along another order than its own, its rows come in that order's.
        let own = named.is_none_or(|n| n == order.name);
        let along = along.filter(|_| strand.is_none() && own);
        let mut stream = pipeline::Stream::new(
            q,
            &table.name,
            names,
            types,
            along,
            &primary,
            &relations::leading_columns(table),
            params,
            table.release,
            pipeline::Casings::of_table(table, &self.catalog.collations),
            Some(&every),
        )?;
        if stream.holds_steps() {
            drop(stream);
            if named.is_some() {
                return Err(self.along_its_own_order(&q.to_string()));
            }
            return relations::answer(self, q, params);
        }
        if unbounded {
            stream.batches_unbounded();
        }
        if let Some((_, _, led)) = strand.as_ref().filter(|_| !strand_back) {
            stream.along(*led);
        }
        // Where the order it reads gives its ORDER BY, each block's rows in their place, each item
        // is made as its row comes.
        let given = match &strand {
            None => along.is_some() && strands::forward_on(q, table, order),
            Some((_, _, led)) => !strand_back && matches!(led, strands::Led::Ordered),
        };
        if given {
            stream.made_as_read();
        }
        let backward = own && strands::backward(q, table) && stream.backward();
        // Read along its own order or that strand backward, where the scan reads its blocks last
        // first: each block's rows last first, so its rows come in the ORDER BY's order and none is
        // read past the block where its cut has them, as 18.6 reads the index backward under its
        // Limit.
        // So too groups along an order whose ORDER BY is its levels each the other way, as 18.6's
        // Group reads the index backward beneath its Limit.
        let groups_back = own
            && matches!(
                strand,
                Some((
                    _,
                    _,
                    strands::Led::GroupsBack(_)
                        | strands::Led::GroupsPart(_, true, _)
                        | strands::Led::Part(_, true)
                        | strands::Led::GroupsIn(_, true)
                ))
            );
        let back = groups_back
            || backward
                && match &strand {
                    None => strands::backward_on(q, table, order),
                    Some(_) => strand_back,
                };
        // Groups sorted a run at a time are sorted so read backward too.
        let in_runs = matches!(
            strand,
            Some((_, _, strands::Led::GroupsPart(..) | strands::Led::Part(..) | strands::Led::GroupsIn(..)))
        );
        let read_back = std::cell::Cell::new(false);
        if own && strands::gives_windows(q, table) {
            stream.windows_given();
        }
        let sorted_at = strand.as_ref().map(|(_, at, _)| at.clone());
        // Each block's rows go to the pipeline as the scan reads them, in the order, none past the
        // block where its cut has its rows.
        let most = std::cell::Cell::new(None);
        let stop = std::cell::Cell::new(false);
        let mut told = false;
        let mut blocks = Blocks {
            table,
            q: &base,
            answer: Answer::new(&base.select),
            most: Some(&most),
            stop: Some(&stop),
            backward: back.then_some(&read_back),
            feed: |batch: RecordBatch| {
                if !told {
                    told = true;
                    if let Some(n) = most.get() {
                        stream.expect_rows(n);
                    }
                    if read_back.get() && !in_runs {
                        stream.along(strands::Led::Ordered);
                    }
                }
                let mut rel = pipeline::relation_of(&batch)?;
                if let Some(c) = along {
                    pipeline::in_order(&mut rel, c)?;
                }
                if let Some(at) = &sorted_at {
                    pipeline::in_place(&mut rel.rows, at)?;
                }
                if read_back.get() {
                    rel.rows.reverse();
                }
                stream.feed(rel)?;
                stop.set(stream.ended());
                Ok(())
            },
        };
        let read_along = match (&strand, named) {
            (Some((o, _, _)), _) => table.orders[*o].name.as_str(),
            (None, Some(n)) => n,
            (None, None) => order.name.as_str(),
        };
        let (mut round, _, _) = self.scan_one(&base, Some(read_along), None, &mut blocks)?;
        round.directory_pages += priced.0;
        round.directory_pages_predicted += priced.0;
        round.directory_pages_held += priced.1;
        drop(blocks);
        round.rows_held = stream.most_held() as u64;
        let out = stream.finish()?;
        let batch = pipeline::batch_of(&out)?;
        round.rows = batch.num_rows() as u64;
        Ok((batch, round))
    }

    fn ask_one(&self, q: &Question, order: Option<&str>) -> Result<(RecordBatch, Round)> {
        self.ask_one_kept(q, order, None)
    }

    fn ask_one_kept(
        &self,
        q: &Question,
        order: Option<&str>,
        kept: Option<&KeySet>,
    ) -> Result<(RecordBatch, Round)> {
        let table = &self.catalog.tables[q.sides[0].table];
        let mut answer = Answer::new(&q.select).typed(&[table]);
        let (mut round, counted, months) = self.scan_one(q, order, kept, &mut answer)?;
        answer.counted(counted, &months, q.select.countable());
        let batch = answer.finish(&[table], &q.select, &q.order)?;
        round.rows = batch.num_rows() as u64;
        Ok((batch, round))
    }

    /// A question of rows on one table, kept to the keys `kept` holds where it is given them: the
    /// round along the order whose pages are fewest, those keys known before it is priced, its rows
    /// handed to `each` a block at a time as they are read, none past the block where `stop` is set.
    pub(super) fn read_blocks(
        &self,
        q: &Question,
        order: Option<&str>,
        kept: Option<&KeySet>,
        most: &std::cell::Cell<Option<u64>>,
        stop: Option<&std::cell::Cell<bool>>,
        each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<Round> {
        let table = &self.catalog.tables[q.sides[0].table];
        // A question of plain columns in no order: each block's rows made straight from its cells.
        if reads_plain(table, q) && q.order.is_empty() {
            let widths = q
                .select
                .inputs()
                .iter()
                .map(|k| answer::plain_kind(table.column_at(k.col().column)).flatten())
                .collect();
            let mut flowing = Flowing {
                widths,
                dicts: Vec::new(),
                entries: Vec::new(),
                rows: Vec::new(),
                most,
                stop,
                each,
                count: 0,
            };
            let (mut round, _, _) = self.scan_one(q, order, kept, &mut flowing)?;
            round.rows = flowing.count;
            return Ok(round);
        }
        let mut rows = 0u64;
        let mut blocks = Blocks {
            table,
            q,
            answer: Answer::new(&q.select).typed(&[table]),
            most: Some(most),
            stop,
            backward: None,
            feed: |batch: RecordBatch| {
                rows += batch.num_rows() as u64;
                each(pipeline::relation_of(&batch)?.rows)
            },
        };
        let (mut round, _, _) = self.scan_one(q, order, kept, &mut blocks)?;
        drop(blocks);
        round.rows = rows;
        Ok(round)
    }

    /// The same read as `read_blocks` along `order` read backward: its blocks last first, each
    /// block's rows handed on as the block holds them, for its reader to turn.
    pub(super) fn read_blocks_back(
        &self,
        q: &Question,
        order: Option<&str>,
        kept: Option<&KeySet>,
        most: &std::cell::Cell<Option<u64>>,
        stop: Option<&std::cell::Cell<bool>>,
        each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<Round> {
        let table = &self.catalog.tables[q.sides[0].table];
        let read_back = std::cell::Cell::new(false);
        let mut rows = 0u64;
        let mut blocks = Blocks {
            table,
            q,
            answer: Answer::new(&q.select).typed(&[table]),
            most: Some(most),
            stop,
            backward: Some(&read_back),
            feed: |batch: RecordBatch| {
                rows += batch.num_rows() as u64;
                each(pipeline::relation_of(&batch)?.rows)
            },
        };
        let (mut round, _, _) = self.scan_one(q, order, kept, &mut blocks)?;
        drop(blocks);
        round.rows = rows;
        Ok(round)
    }

    /// The same read as `read_blocks`, each row held straight into `into`, its cells at `places` of
    /// a row `width` wide, where every column it reads is held so (`reads_plain`); none where one
    /// is not.
    #[allow(clippy::too_many_arguments)]
    fn read_blocks_into(
        &self,
        q: &Question,
        order: Option<&str>,
        kept: Option<&KeySet>,
        most: &std::cell::Cell<Option<u64>>,
        stop: Option<&std::cell::Cell<bool>>,
        into: &spill::Run,
        places: &[usize],
        width: usize,
    ) -> Result<Option<Round>> {
        let table = &self.catalog.tables[q.sides[0].table];
        if !reads_plain(table, q) || q.select.inputs().len() != places.len() {
            return Ok(None);
        }
        let mut at = vec![None; width];
        for (i, &p) in places.iter().enumerate() {
            at[p] = Some(i);
        }
        let mut placing = Placing {
            run: into,
            at,
            dicts: Vec::new(),
            most,
            stop,
            rows: 0,
            failed: None,
        };
        let (mut round, _, _) = self.scan_one(q, order, kept, &mut placing)?;
        if let Some(e) = placing.failed {
            return Err(e);
        }
        round.rows = placing.rows;
        Ok(Some(round))
    }

    /// A question on one table read along an order into a sink: the round, and what the directory
    /// counted, in all and by month.
    fn scan_one(
        &self,
        q: &Question,
        order: Option<&str>,
        kept: Option<&KeySet>,
        sink: &mut dyn Sink,
    ) -> Result<(Round, u64, [u64; 12])> {
        let table = &self.catalog.tables[q.sides[0].table];
        let inputs = q.select.inputs();
        let columns: Vec<(usize, bool)> = inputs
            .iter()
            .map(|k| (k.col().column, matches!(k, Key::Month(_))))
            .collect();
        let want = Want {
            table,
            side: &q.sides[0],
            columns: columns.iter().map(|c| c.0).collect(),
            countable: q.select.countable().filter(|_| kept.is_none()),
            keys: kept,
        };
        let (before, held_before) = (self.touched(), self.pages_held());
        // A sample is drawn from the table read whole along its order, before anything is kept.
        if let Some(sample) = &q.sample {
            if kept.is_some() || !q.sides[0].is_whole() {
                return Err(Error::new("a sample is drawn from a whole table"));
            }
            let mut part = self.part(&want, None)?;
            self.keep_drawn(&mut part.plan, sample, &want)?;
            return self.scan_part(&want, &columns, part, sink, before, held_before);
        }
        // An OR of keys of the table's own order: where each arm is its key alone, the keys read
        // together along the order as a join's keys are, each block once; otherwise each key read
        // by a walk of its own.
        let own = table.orders.iter().find(|o| o.table_order);
        if let (None, Some(own)) = (kept, own.filter(|o| order.is_none_or(|n| n == o.name))) {
            let at: Vec<usize> = own.levels.iter().map(|l| l.column()).collect();
            let plain = at
                .iter()
                .all(|&c| table.columns[c].orderer().is_ok_and(|o| o.is_none()));
            if let Some((rest, keys)) = question::by_keys(table, want.side)
                .filter(|_| plain && sink.lead() == 0)
            {
                let set = std::rc::Rc::new(KeySet::new(at.clone(), keys));
                let led: Vec<(usize, bool)> = (at.iter().map(|&c| (c, false)))
                    .chain(columns.iter().copied())
                    .collect();
                let want = Want {
                    table,
                    side: &rest,
                    columns: led.iter().map(|c| c.0).collect(),
                    countable: None,
                    keys: Some(&set),
                };
                let mut only = KeysOnly {
                    sink,
                    keys: &set,
                    columns: at.iter().map(|&c| &table.columns[c]).collect(),
                    dicts: Vec::new(),
                    key: Vec::new(),
                };
                let mut part = self.part(&want, Some(&own.name))?;
                part.plan.walk.points = Some(set.clone());
                return self.scan_part(&want, &led, part, &mut only, before, held_before);
            }
            if let Some(each) = question::by_points(table, want.side) {
                return self.scan_points(&want, &columns, &own.name, each, sink);
            }
        }
        let along = match kept {
            None => self.along_elements(q, &want, order)?,
            Some(_) => Along::Not,
        };
        let part = match along {
            Along::Not => self.part(&want, order)?,
            Along::Table(part) => part,
            Along::Count(asked) => return self.scan_one(&asked, None, None, sink),
            Along::Strands(chosen) => {
                let (keys, mut strands, _held) = self.keys_of(table, &chosen)?;
                let want = Want {
                    table,
                    side: want.side,
                    columns: want.columns,
                    countable: want.countable.filter(|_| keys.is_none()),
                    keys: keys.as_ref(),
                };
                let (before, held_before) = (self.touched(), self.pages_held());
                let part = self.part(&want, None)?;
                let (r, counted, months) =
                    self.scan_part(&want, &columns, part, sink, before, held_before)?;
                strands.add_table(&r, &r.order);
                strands.served = r.served.clone();
                strands.rows_walked += r.rows_walked;
                strands.rows_taken += r.rows_taken;
                strands.reads.push(r);
                return Ok((strands, counted, months));
            }
        };
        self.scan_part(&want, &columns, part, sink, before, held_before)
    }

    /// A table read a key at a time along its own order, each key's side read by a walk of its own,
    /// in the order's order, into one sink: the rounds summed, and what the directories counted.
    fn scan_points(
        &self,
        want: &Want,
        columns: &[(usize, bool)],
        order: &str,
        each: Vec<question::Side>,
        sink: &mut dyn Sink,
    ) -> Result<(Round, u64, [u64; 12])> {
        // Each key holds one row at most.
        sink.rows_most(each.len() as u64);
        let mut sink = Told(sink);
        let mut total: Option<Round> = None;
        let (mut counted, mut months) = (0, [0u64; 12]);
        for side in &each {
            let want = Want {
                table: want.table,
                side,
                columns: want.columns.clone(),
                countable: want.countable,
                keys: want.keys,
            };
            let (before, held_before) = (self.touched(), self.pages_held());
            let part = self.part(&want, Some(order))?;
            let (r, c, m) = self.scan_part(&want, columns, part, &mut sink, before, held_before)?;
            counted += c;
            months.iter_mut().zip(m).for_each(|(x, y)| *x += y);
            match &mut total {
                None => total = Some(r),
                Some(t) => {
                    t.add_table(&r, "");
                    t.order = r.order;
                    t.rows_walked += r.rows_walked;
                    t.rows_taken += r.rows_taken;
                }
            }
        }
        Ok((total.unwrap_or_default(), counted, months))
    }

    /// A table's read along the order priced: the round, and what the directory counted, in all and
    /// by month.
    fn scan_part(
        &self,
        want: &Want,
        columns: &[(usize, bool)],
        part: Part,
        sink: &mut dyn Sink,
        before: u64,
        held_before: u64,
    ) -> Result<(Round, u64, [u64; 12])> {
        let table = want.table;
        self.mark_read(want.side.table, &part.plan.walk)?;
        let directory_pages = self.touched() - before;
        let directory_pages_held = self.pages_held() - held_before;
        self.keep_held(&part.plan, want)?;
        let (mid, inside) = (self.reader.pages_read(), self.read_inside.get());
        let (walked, taken) = (self.walked.get(), self.taken.get());
        sink.rows_most(part.rows.1);
        let read = self.read_plan(&part.plan, want, columns, sink);
        self.reader.read_done();
        let maps = part.plan.maps_read();
        // The pages of the reads its rows asked for as they came, a subquery's first ask among
        // them, are theirs.
        let all = self.reader.pages_read() - mid;
        let column_pages_read = all - maps.file - (self.read_inside.get() - inside);
        self.read_inside.set(inside + all);
        let column_pages_held = part.plan.held_read();
        let directory_pages_predicted = directory_pages + part.plan.map_pages;
        let directory_pages = directory_pages + maps.touched;
        let directory_pages_held = directory_pages_held + maps.held;
        let w = &part.plan.walk;
        if let Err(e) = read {
            if join::past_the_room(&e) {
                join::stop_with(Round {
                    order: table.orders[w.order].name.clone(),
                    directory_pages,
                    directory_pages_held,
                    directory_pages_predicted: directory_pages,
                    column_pages_predicted: column_pages_read,
                    column_pages_held,
                    column_pages_read,
                    ..Default::default()
                });
            }
            return Err(e);
        }
        // A read its reader stopped left its later blocks unread, their pages predicted all the
        // same; a block it never reached is pruned by no read.
        let (blocks_read, column_pages_unread, directory_pages_unread) = match part.plan.stopped() {
            Some(s) => {
                self.wasted.borrow_mut().retain(|x| {
                    !(x.table == want.side.table && x.order == w.order && s.left.contains(&x.child))
                });
                (s.blocks_read, s.column_pages, s.map_pages)
            }
            None => (part.plan.blocks_read(), 0, 0),
        };
        let round = Round {
            order: table.orders[w.order].name.clone(),
            served: part.served.clone(),
            consulted: part.consulted.clone(),
            pages_at_start: 0,
            directory_pages,
            directory_pages_held,
            directory_pages_predicted,
            column_pages_top_low: w.top.0,
            column_pages_top_high: w.top.1,
            column_pages_low: w.low,
            column_pages_high: w.high,
            column_pages_predicted: part.plan.column_pages,
            column_pages_held,
            column_pages_read,
            column_pages_unread,
            directory_pages_unread,
            entries: w.statuses.0 + w.statuses.1 + w.statuses.2,
            entries_none: w.statuses.0,
            entries_may: w.statuses.1,
            entries_must: w.statuses.2,
            blocks_read,
            rows: 0,
            blocks_pruned: 0,
            pages_written: 0,
            rows_held: 0,
            rows_walked: self.walked.get() - walked,
            rows_taken: self.taken.get() - taken,
            snails: Vec::new(),
            ..Default::default()
        };
        Ok((round, w.counted, w.counted_months))
    }

    /// Every block of every order: what the directory holds of it, column by column.
    /// Every page of the file past the root's two, by what holds it at the snail's generation: named
    /// by the root, free, or waiting to be freed. Refused where a page is held twice, or by nothing.
    pub fn census(&self) -> Result<Census> {
        let mut owner: Vec<u8> = vec![0; self.root.pages as usize];
        let mut mark = |e: Extent, as_: u8| -> Result<()> {
            for n in e.start..e.start + e.pages().max(1) {
                let slot = owner
                    .get_mut(n as usize)
                    .ok_or_else(|| Error::new(format!("page {n} lies past the file's last")))?;
                if *slot != 0 {
                    return Err(Error::new(format!("page {n} is held twice")));
                }
                *slot = as_;
            }
            Ok(())
        };
        if self.root.cut.is_some() {
            // The pages of the lists the root cut: the tables', the catalog's and the sequences'.
            for e in self.reader.listed_pages(&self.root)? {
                mark(e, 1)?;
            }
        } else {
            mark(self.root.catalog, 1)?;
            // Where the sequences stand, once one has handed out a value.
            if self.root.sequences.bytes > 0 {
                mark(self.root.sequences, 1)?;
            }
        }
        // The serializable transactions' records, while a round older than their commits runs.
        if self.root.serial.bytes > 0 {
            mark(self.root.serial, 1)?;
        }
        // The record of the statements whose OIDs depart from the catalog's text's order.
        if self.root.oids.bytes > 0 {
            mark(self.root.oids, 1)?;
        }
        // The runs of pages the takes since the last commit wrote.
        if self.root.owed.bytes > 0 {
            mark(self.root.owed, 1)?;
        }
        // The runs writers still running took for their staged pages, below the file's last.
        for &(start, pages) in &self.root.lent {
            mark(
                Extent {
                    start,
                    bytes: pages * PAGE as u64,
                },
                1,
            )?;
        }
        // The roots each decision across snails carries.
        for d in &self.root.decided {
            if d.carried.bytes > 0 {
                mark(d.carried, 1)?;
            }
        }
        // Each page of packed page maps: how many maps it holds, and how many entries name one.
        let mut shared: std::collections::BTreeMap<u64, (u32, u32)> = Default::default();
        for table in &self.catalog.tables {
            for (oi, order) in table.orders.iter().enumerate() {
                let (_, _, top) = self
                    .root
                    .orders
                    .iter()
                    .find(|(t, o, _)| *t == table.name && *o == order.name)
                    .ok_or_else(|| Error::new("the root names no directory for an order"))?;
                mark(*top, 1)?;
                let (head, mut level, _) = self.top(table, oi)?;
                for _ in 1..head.height {
                    let mut below = Vec::new();
                    for e in &level {
                        mark(e.child, 1)?;
                        below.extend(decode_page(&self.reader.read_extent(e.child)?, &head, e.bound())?);
                    }
                    level = below;
                }
                for b in &level {
                    let (run, at) = b.map_run();
                    let buf = self.reader.read_extent(run)?;
                    match maps_held(&buf, at) {
                        1 => mark(run, 1)?,
                        n => {
                            let s = shared.entry(run.start).or_insert((n, 0));
                            if s.1 == 0 {
                                mark(
                                    Extent {
                                        start: run.start,
                                        bytes: PAGE as u64,
                                    },
                                    1,
                                )?;
                            }
                            s.1 += 1;
                        }
                    }
                    let map = PageMap::decode(&buf[at..], &head.level_text)?;
                    for c in &map.columns {
                        if let Some(d) = c.dictionary {
                            mark(d, 1)?;
                        }
                        for p in &c.pages {
                            mark(p.at, 1)?;
                        }
                    }
                }
            }
        }
        let (runs, spent) = if self.root.free.bytes > 0 {
            mark(self.root.free, 1)?;
            crate::file::decode_free(&self.reader.read_extent(self.root.free)?)?
        } else {
            (Vec::new(), Vec::new())
        };
        // Every page of packed maps names each map it holds once: by a block's entry, or as spent.
        let spent: std::collections::BTreeMap<u64, u32> = spent.into_iter().collect();
        for (page, &(held, named)) in &shared {
            let gone = spent.get(page).copied().unwrap_or(0);
            if named + gone != held {
                return Err(Error::new(format!(
                    "page {page} holds {held} page maps: {named} named and {gone} spent"
                )));
            }
        }
        if let Some(page) = spent.keys().find(|p| !shared.contains_key(p)) {
            return Err(Error::new(format!(
                "page {page} is spent, and holds no page map named"
            )));
        }
        {
            for r in runs {
                mark(
                    Extent {
                        start: r.start,
                        bytes: r.pages * PAGE as u64,
                    },
                    if r.tag == 0 { 2 } else { 3 },
                )?;
            }
        }
        if let Some(n) = owner[2..].iter().position(|&o| o == 0) {
            return Err(Error::new(format!("page {} is held by nothing", n + 2)));
        }
        let count = |as_: u8| owner.iter().filter(|&&o| o == as_).count() as u64;
        Ok(Census {
            named: count(1),
            free: count(2),
            waiting: count(3),
        })
    }

    pub fn blocks(&self) -> Result<Vec<BlockRow>> {
        let mut out = Vec::new();
        for table in &self.catalog.tables {
            for (oi, order) in table.orders.iter().enumerate() {
                let (head, mut level, _) = self.top(table, oi)?;
                for _ in 1..head.height {
                    let mut below = Vec::new();
                    for e in &level {
                        below.extend(decode_page(&self.reader.read_extent(e.child)?, &head, e.bound())?);
                    }
                    level = below;
                }
                let sublevels = Sublevels::new(order, table, &head.level_text);
                for (bi, b) in level.iter().enumerate() {
                    let map = read_map(&self.reader, b, &head.level_text)?;
                    // The block's first key, as its first page names it: an entry may keep only the
                    // separator below it.
                    let first = map
                        .columns
                        .first()
                        .and_then(|c| c.pages.first())
                        .map_or(&b.first, |p| &p.first);
                    let mut place = sublevels.all(first);
                    place.truncate(b.depth as usize);
                    let (map_run, _) = b.map_run();
                    for (s, (c, leaf)) in order.leaves(table).iter().enumerate() {
                        let cp = &map.columns[s];
                        out.push(BlockRow {
                            table: table.name.clone(),
                            order: order.name.clone(),
                            block: bi as u64,
                            depth: b.depth as u64,
                            place: format!("{:?}", place),
                            first: shown(first),
                            last: shown(&walk::narrowed(b, order, table).1),
                            rows: b.rows as u64,
                            map_pages: map_run.pages(),
                            column: leaf.name(&table.columns[*c].name),
                            k: if cp.unit != 0 { cp.unit } else { head.units[s] } as u64,
                            dictionary_pages: cp.dictionary.map_or(0, Extent::pages),
                            data_pages: cp.pages.len() as u64,
                            disk_pages: cp.dictionary.map_or(0, Extent::pages)
                                + cp.pages.iter().map(|p| p.at.pages()).sum::<u64>(),
                            pages_listed: b.columns[s].pages as u64,
                            bytes: head
                                .text_slots
                                .iter()
                                .position(|&x| x as usize == s)
                                .map(|t| b.bytes[t] as u64),
                            nulls: b.columns[s].nulls as u64,
                            dead: b.dead as u64,
                            dead_marked: map.dead.len() as u64,
                            chains: (map.chains.len() + map.own_chains.len()) as u64,
                            files: {
                                let span = self.root.span.max(1);
                                let mut files = std::collections::BTreeSet::new();
                                for e in [map_run]
                                    .into_iter()
                                    .chain(cp.dictionary)
                                    .chain(cp.pages.iter().map(|p| p.at))
                                {
                                    let last = e.start + e.pages().max(1) - 1;
                                    files.extend(e.start / span..=last / span);
                                }
                                files.len() as u64
                            },
                        });
                    }
                }
            }
        }
        Ok(out)
    }
}

/// Whether every column a question of rows reads is held as `held::Plain` holds it: an integer, or
/// text with no collation of its own.
fn reads_plain(table: &Table, q: &Question) -> bool {
    let question::Select::Rows(_) = &q.select else {
        return false;
    };
    q.select.inputs().iter().all(|k| match k {
        Key::Column(c) if c.side == 0 => answer::plain_kind(table.column_at(c.column)).is_some(),
        _ => false,
    })
}

/// Hands the rows of each block a scan reads on as rows of values made straight from its cells, for
/// a question `reads_plain` admits in no order: each the value its answer's batch would give, no
/// answer or batch made. A dictionary's entry is made a value once a block, its rows sharing it.
struct Flowing<'a> {
    /// Each column's width in bits, an integer's; none, text.
    widths: Vec<Option<u32>>,
    dicts: Vec<Dict>,
    /// Each column's dictionary entries as values, made as its rows first read them.
    entries: Vec<Vec<Option<Value>>>,
    rows: Vec<Vec<Value>>,
    most: &'a std::cell::Cell<Option<u64>>,
    stop: Option<&'a std::cell::Cell<bool>>,
    each: &'a mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    count: u64,
}

impl Sink for Flowing<'_> {
    fn rows_most(&mut self, n: u64) {
        self.most.set(Some(n));
    }

    fn stopped(&self) -> bool {
        self.stop.is_some_and(std::cell::Cell::get)
    }

    fn dictionaries(&mut self, dicts: &[Dict]) {
        self.dicts = dicts.to_vec();
        self.entries = dicts
            .iter()
            .map(|d| vec![None; d.as_ref().map_or(0, |d| d.len())])
            .collect();
    }

    fn row(&mut self, cells: &[Cell]) {
        let mut row = Vec::with_capacity(cells.len());
        for (i, c) in cells.iter().enumerate() {
            row.push(match (c, self.dicts.get(i).and_then(Option::as_ref)) {
                (Cell::Code(k), Some(d)) if self.widths[i].is_none() => self.entries[i]
                    [*k as usize]
                    .get_or_insert_with(|| {
                        Value::Text(
                            std::str::from_utf8(d[*k as usize].data())
                                .unwrap_or_default()
                                .into(),
                        )
                    })
                    .clone(),
                _ => answer::plain_value(c, self.widths[i]),
            });
        }
        self.rows.push(row);
        self.count += 1;
    }

    fn block_end(&mut self) -> Result<()> {
        (self.each)(std::mem::take(&mut self.rows))
    }
}

/// Holds the rows of each block a scan reads straight into a place, each cell at its place in a
/// row `width` wide, the rest NULL: no answer made of them.
struct Placing<'a> {
    run: &'a spill::Run,
    /// For each place of a row, the cell read into it, where one is.
    at: Vec<Option<usize>>,
    dicts: Vec<Dict>,
    most: &'a std::cell::Cell<Option<u64>>,
    stop: Option<&'a std::cell::Cell<bool>>,
    rows: u64,
    failed: Option<Error>,
}

impl Sink for Placing<'_> {
    fn rows_most(&mut self, n: u64) {
        self.most.set(Some(n));
    }

    fn stopped(&self) -> bool {
        self.failed.is_some() || self.stop.is_some_and(std::cell::Cell::get)
    }

    fn dictionaries(&mut self, dicts: &[Dict]) {
        self.dicts = dicts.to_vec();
    }

    fn row(&mut self, cells: &[Cell]) {
        if self.failed.is_some() {
            return;
        }
        let dicts = &self.dicts;
        let unread = cells.iter().enumerate().find(|(i, c)| match c {
            Cell::Null | Cell::Int(_) | Cell::Text(_) => false,
            Cell::Code(_) => !dicts.get(*i).is_some_and(Option::is_some),
            _ => true,
        });
        if let Some((i, c)) = unread {
            self.failed = Some(Error::new(format!(
                "a plain read was given {c:?} for its column {i}"
            )));
            return;
        }
        let at = &self.at;
        let plain = |p: usize| -> held::Plain<'_> {
            let Some(i) = at[p] else {
                return held::Plain::Null;
            };
            match &cells[i] {
                Cell::Int(x) => held::Plain::Int(*x),
                Cell::Text(t) => held::Plain::Text(t.as_str()),
                Cell::Code(c) => {
                    let d = dicts[i].as_ref().expect("a code's dictionary, checked above");
                    held::Plain::Text(std::str::from_utf8(d[*c as usize].data()).unwrap_or_default())
                }
                _ => held::Plain::Null,
            }
        };
        if let Err(e) = self.run.push_plain(self.at.len(), &plain) {
            self.failed = Some(e);
            return;
        }
        self.rows += 1;
    }
}

/// Hands the rows of each block a scan reads to a pipeline, one answer a block.
struct Blocks<'a, F: FnMut(RecordBatch) -> Result<()>> {
    table: &'a Table,
    q: &'a Question,
    answer: Answer,
    /// Told the rows the counts say the round may give, before its first block.
    most: Option<&'a std::cell::Cell<Option<u64>>>,
    /// Set once the pipeline reads no row more.
    stop: Option<&'a std::cell::Cell<bool>>,
    /// Where the blocks are to be read last first, set once the scan reads them so.
    backward: Option<&'a std::cell::Cell<bool>>,
    feed: F,
}

impl<F: FnMut(RecordBatch) -> Result<()>> Sink for Blocks<'_, F> {
    fn rows_most(&mut self, n: u64) {
        if let Some(m) = self.most {
            m.set(Some(n));
        }
    }

    fn stopped(&self) -> bool {
        self.stop.is_some_and(std::cell::Cell::get)
    }

    fn backward(&self) -> bool {
        self.backward.inspect(|b| b.set(true)).is_some()
    }

    fn dictionaries(&mut self, dicts: &[Dict]) {
        self.answer.dictionaries(dicts);
    }

    fn row(&mut self, cells: &[Cell]) {
        self.answer.add(cells);
    }

    fn block_end(&mut self) -> Result<()> {
        // The scan sends each block's own dictionaries before the block's first row.
        let done = std::mem::replace(
            &mut self.answer,
            Answer::new(&self.q.select).typed(&[self.table]),
        );
        let batch = done.finish(&[self.table], &self.q.select, &self.q.order)?;
        (self.feed)(batch)
    }
}

/// A sink read by several walks, already told the rows they may give in all.
struct Told<'a>(&'a mut dyn Sink);

impl Sink for Told<'_> {
    fn dictionaries(&mut self, dicts: &[Dict]) {
        self.0.dictionaries(dicts);
    }

    fn lead(&self) -> usize {
        self.0.lead()
    }

    fn admits(&mut self, lead: &[Cell]) -> bool {
        self.0.admits(lead)
    }

    fn row(&mut self, cells: &[Cell]) {
        self.0.row(cells);
    }

    fn run(
        &mut self,
        outs: &[(bool, bool, usize, &crate::values::Values)],
        from: usize,
        to: usize,
    ) -> bool {
        self.0.run(outs, from, to)
    }

    fn stopped(&self) -> bool {
        self.0.stopped()
    }

    fn block_end(&mut self) -> Result<()> {
        self.0.block_end()
    }
}

/// A sink for an OR of a table's keys read along its order as a join's keys are: the keys' columns
/// read ahead of those asked, and a row handed on where its key is one of the OR's, without them.
struct KeysOnly<'a> {
    sink: &'a mut dyn Sink,
    keys: &'a KeySet,
    columns: Vec<&'a crate::catalog::Column>,
    dicts: Vec<Dict>,
    key: Vec<crate::places::KeyValue>,
}

impl Sink for KeysOnly<'_> {
    fn rows_most(&mut self, n: u64) {
        self.sink.rows_most(n.min(self.keys.len() as u64));
    }

    fn dictionaries(&mut self, dicts: &[Dict]) {
        let w = self.columns.len();
        self.dicts = dicts[..w].to_vec();
        self.sink.dictionaries(&dicts[w..]);
    }

    fn lead(&self) -> usize {
        self.columns.len()
    }

    fn admits(&mut self, lead: &[Cell]) -> bool {
        self.key.clear();
        for (i, (c, column)) in lead.iter().zip(&self.columns).enumerate() {
            let cell = answer::as_text(c, self.dicts.get(i).unwrap_or(&None));
            match join::level_value(held::At::Cell(&cell), column.ty, column) {
                Some(k) => self.key.push(k),
                None => return false,
            }
        }
        self.keys.contains(&self.key)
    }

    fn row(&mut self, cells: &[Cell]) {
        self.sink.row(&cells[self.columns.len()..]);
    }

    fn stopped(&self) -> bool {
        self.sink.stopped()
    }

    fn block_end(&mut self) -> Result<()> {
        self.sink.block_end()
    }
}

/// A file's pages past the root's two, by what holds them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Census {
    pub named: u64,
    pub free: u64,
    pub waiting: u64,
}

/// One block's column, as the directory holds it.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct BlockRow {
    pub table: String,
    pub order: String,
    pub block: u64,
    pub depth: u64,
    pub place: String,
    /// The block's first key.
    pub first: String,
    /// Its last key; where its order keeps one separator between blocks, the greatest key the
    /// separator above it leaves it.
    pub last: String,
    pub rows: u64,
    pub map_pages: u64,
    pub column: String,
    pub k: u64,
    pub dictionary_pages: u64,
    pub data_pages: u64,
    pub disk_pages: u64,
    /// The column's disk pages as the order's directory lists them.
    pub pages_listed: u64,
    /// The bytes of a text column's values present, as the directory keeps them.
    pub bytes: Option<u64>,
    /// The column's NULLs among the block's live rows, as the directory counts them.
    pub nulls: u64,
    /// The block's dead rows, as its entry counts them and as its page map marks them; and the dead
    /// rows its page map chains to the rows that replaced them.
    pub dead: u64,
    pub dead_marked: u64,
    pub chains: u64,
    /// The files the block's page map and the column's pages lie in.
    pub files: u64,
}

#[cfg(test)]
mod tests {
    use super::order_tag;

    #[test]
    fn each_order_of_each_table_has_a_tag_of_its_own() {
        let tags: Vec<u32> = (0..3)
            .flat_map(|t| (0..4).map(move |o| order_tag(t, o)))
            .collect();
        let mut distinct = tags.clone();
        distinct.sort();
        distinct.dedup();
        assert_eq!(distinct.len(), tags.len());
    }
}
