//! A question over several relations, read as a pipeline: each step's FROM met as one relation, and
//! each step then read as the pipeline reads a step over one. The tables of a FROM the question path
//! joins are read as C1's round meets them, one round; any other table is read alone, by the
//! conditions of its own the question path reads; and the relations a FROM names (tables, steps, a
//! derived table, VALUES or a view lifted to a step of its own, a function's rows) are met by their
//! ON, USING or NATURAL, a function's rows made for each row of the relations before it.

mod apart;
mod counted;
mod exists;
mod kept;
mod met;
mod pulled;
pub(super) mod pushed;
mod recursive;

pub(super) use exists::Joined;
pub(super) use kept::{kept_value, Keep, Kept};
pub(super) use recursive::unread_clauses;

use super::collate::Carried;
use super::pipeline::{self, Casings, Columns, Relation, Value, MERGED};
use super::spill::{Chunk, Rows, Run, CHUNK};
use super::question::{self, Question};
use super::typed::{self, TypedColumn};
use super::held::{self, KeyRows};
use super::walk::KeySet;
use super::Round;
use crate::catalog::{Catalog, ColumnType, Table};
use crate::{Error, Result};
use arrow::array::RecordBatch;
use sqlparser::ast::{
    BinaryOperator, DataType, Expr, FunctionArg, FunctionArgExpr, FunctionArguments, Ident,
    JoinConstraint, JoinOperator, ObjectName, ObjectNamePart, Query, SelectItem, SetExpr,
    SetOperator, SetQuantifier, TableAlias, TableFactor, TableWithJoins, Value as SqlValue,
};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Where the tables a question reads are read: one snail, or several opened together.
pub(super) trait Reads {
    /// The catalog naming the tables.
    fn catalog(&self) -> &Catalog;
    /// The catalog the catalog tables' rows are made from: the one naming the tables, but in a
    /// transaction of one snapshot whose catalog another writer's DDL moved since.
    fn catalog_rows(&self) -> &Catalog {
        self.catalog()
    }
    /// A join the question path reads, over the catalog's tables: one round, each snail's part of it
    /// in its `snails` where there are several, the rows it makes handed to `each` as they are made.
    fn read_join(
        &self,
        q: &Question,
        each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<Round>;
    /// A question on one table the question path reads, of rows alone, kept to the keys `kept` holds
    /// of its columns where it is given them, those of the rows made before it that it meets: its
    /// rows handed to `each` a block at a time as they are read, none past the block where `stop` is
    /// set.
    fn read_each(
        &self,
        q: &Question,
        order: Option<&str>,
        kept: Option<&KeySet>,
        most: &std::cell::Cell<Option<u64>>,
        stop: Option<&std::cell::Cell<bool>>,
        each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<Round>;
    /// The same read as `read_each`, each row held straight into `into`, its columns at `places`
    /// of a row `width` wide, where it reads them so; none where it does not, and the rows are then
    /// read by `read_each`.
    #[allow(clippy::too_many_arguments)]
    fn read_into(
        &self,
        _q: &Question,
        _order: Option<&str>,
        _kept: Option<&KeySet>,
        _most: &std::cell::Cell<Option<u64>>,
        _stop: Option<&std::cell::Cell<bool>>,
        _into: &Run,
        _places: &[usize],
        _width: usize,
    ) -> Result<Option<Round>> {
        Ok(None)
    }
    /// Whether a question's pages along a strand are fewer than along its order of fewest, with the
    /// sort it saves.
    fn strand_wins(&self, q: &Question, strand: &str) -> Result<bool>;
    /// How many snails the tables lie in.
    fn snails(&self) -> usize;
    /// The one snail its tables lie in, which makes the rows of the steps its statement holds.
    fn snail(&self) -> Option<&super::Snail> {
        None
    }
    /// Whether its tables are read with their rows: not where a question's shape is found over a
    /// catalog whose tables hold none.
    fn holds_rows(&self) -> bool {
        true
    }
    /// What a body its statement calls reads its relations with, where not this reader.
    fn bodies(&self) -> Option<&dyn Reads> {
        None
    }
    /// A table's rows and its text columns' bytes, as the top of its own order's directory sums
    /// them, no column page read; none where it is not read so.
    fn summed(&self, _table: usize) -> Result<Option<Summed>> {
        Ok(None)
    }
    /// Where an order's runs of blocks begin, each run's keys of its leading column within `most`
    /// held (`width` a row, and their bytes where the directory keeps them): each run's first key
    /// but the first run's, its directory read down from its top only under an entry holding more.
    /// None where it is not read so.
    fn runs_of(
        &self,
        _table: usize,
        _order: usize,
        _width: u64,
        _most: u64,
    ) -> Result<Option<Vec<Vec<crate::places::KeyValue>>>> {
        Ok(None)
    }
    /// The most rows a question on one table leaves, as its orders' directories bound them walked
    /// to its blocks, no column page read; none where it is not priced so.
    fn rows_left(&self, _q: &Question) -> Result<Option<u64>> {
        Ok(None)
    }
}

/// A table's rows, live and dead, and each column's bytes where its directory keeps them: a text
/// column's, as PostgreSQL's `octet_length` counts them.
pub(super) struct Summed {
    pub(super) rows: u64,
    pub(super) bytes: Vec<Option<u64>>,
}

/// The mark a function's place in a FROM is named by, once lifted out of it.
const CALLED: &str = "\0call";

/// The mark a LATERAL subquery's place in a FROM is named by, once lifted out of it.
const LATERAL: &str = "\0lateral";

/// The name of the column a relation holds past its own, true on each of its rows, where an outer
/// join may leave it NULL and nothing of its own tells.
const TOLD: &str = "\0told";

/// The name a subquery written in a FROM without an alias goes by, with a number of its own: a bare
/// name finds its columns as any relation's, and no qualified reference reaches it.
const UNNAMED: &str = "\u{3}unnamed_subquery";

/// The name PostgreSQL gives a subquery written without an alias.
const UNNAMED_WRITTEN: &str = "unnamed_subquery";

/// A relation the statement makes before its last SELECT, under the name its FROM reads it by: a
/// WITH query, or a derived table, a VALUES list or a view lifted out of a FROM; last, the
/// question itself, under no name.
struct Step {
    name: String,
    query: Query,
    /// The names an alias gives its columns, in place of their own.
    renames: Vec<String>,
    /// What it was lifted from, as a refusal of those names names it.
    origin: Origin,
    /// What the joins its FROM names by an alias hold.
    inside: Inside,
    /// The functions its FROM calls, each standing in its FROM under CALLED and its place here.
    calls: Vec<Call>,
    /// A set operation's arms, where the step is one.
    set: Option<Arm>,
    /// The LATERAL subqueries its FROM reads, each standing in its FROM under LATERAL and its place
    /// here, with what its reads keep between the rows before it.
    laterals: Vec<(Query, super::subqueries::Kept)>,
    /// A recursive WITH query's terms, where the step is one.
    recursion: Option<recursive::Recursion>,
    /// The relations of each FROM it was lifted out of laid before it, nearest first, which it
    /// cannot read.
    laid: Vec<Laid>,
}

/// What a step was lifted from, as a refusal of its alias's column names names it.
#[derive(Clone, Default)]
enum Origin {
    /// A WITH query, a view or the question itself.
    #[default]
    With,
    /// A subquery or a VALUES list in a FROM, by its alias.
    Table(String),
    /// A join in a FROM, by its alias.
    Join(String),
}

/// What the joins a FROM names by an alias hold: the relations inside them, which the alias hides,
/// and which of the step's LATERAL subqueries is such a join.
#[derive(Clone, Default)]
struct Inside {
    /// Each relation inside such a join: the name it goes by there, and the table it reads, if one.
    hidden: Vec<(String, Option<String>)>,
    /// The places among the step's LATERAL subqueries of each such join read for each row before
    /// it, where it holds a function or a LATERAL item.
    laterals: Vec<usize>,
}

/// A function a FROM reads the rows of: one call, or several read side by side (ROWS FROM, an unnest
/// of several arrays), and its ordinality after them, where asked.
#[derive(Clone)]
struct Call {
    functions: Vec<Called>,
    ordinality: bool,
    /// Whether it is written ROWS FROM (…), as a column definition list beside it is refused.
    rows_from: bool,
    /// The column definition list its alias writes, where it writes one.
    listed: Option<Vec<Defined>>,
}

/// A column of a column definition list: its name, its type as written, whether it is written
/// SETOF, and the collation its COLLATE names.
#[derive(Clone)]
struct Defined {
    name: String,
    ty: DataType,
    setof: bool,
    collation: Option<String>,
}

impl Defined {
    /// A column by the name `spelled` writes it under, which carries its SETOF and its COLLATE.
    fn of(written: String, ty: DataType) -> Defined {
        let (name, setof, collation) = super::spelled::column_marks(&written);
        Defined {
            name: name.to_string(),
            ty,
            setof,
            collation: collation.map(str::to_string),
        }
    }
}

/// One function of a call in FROM, and the columns it lays out there.
#[derive(Clone)]
struct Called {
    expr: Expr,
    /// Whether its record is spread into its fields, one field among them.
    spread: bool,
    /// How many columns it lays out.
    width: usize,
    /// The column definition list written for it inside ROWS FROM, or beside it alone.
    defined: Option<Vec<Defined>>,
    /// The record its column definition list makes, once laid.
    record: Option<ColumnType>,
}

impl Called {
    fn of(expr: Expr) -> Called {
        Called {
            expr,
            spread: false,
            width: 1,
            defined: None,
            record: None,
        }
    }
}

/// What a step made: its rows, and the type and the collation of each of its columns.
#[derive(Clone)]
pub(super) struct Made {
    pub(super) rel: Relation,
    pub(super) types: Vec<Option<ColumnType>>,
    carried: Vec<Carried>,
    /// Where the step is kept for the steps after it, its rows in the round's room, those past it
    /// written: `rel` then holds none.
    kept: Option<Rows>,
    /// Each column's refusal where a statement asks it, a catalog table's column only a server
    /// fills: empty where none is refused.
    refused: Vec<Option<String>>,
    /// Whether its rows are made as the one step that reads them reads them (`Streams`): it holds
    /// its columns alone.
    streamed: bool,
    /// Its rows as they were made, watched for the orders of the tables whose leading levels'
    /// columns it names.
    watched: Vec<met::Watch>,
    /// Where it is a step the statement holds across its parts, that step: its rows made as its
    /// readers reach them.
    pulled: Option<Rc<super::pulled::Pulled>>,
}

impl Made {
    /// One of pg_catalog's tables as the file's release and its own objects make it, each value
    /// read by its column's type.
    fn of_catalog(c: crate::pgcatalog::Relation) -> Result<Made> {
        let rows = c
            .rows
            .iter()
            .map(|r| {
                r.iter()
                    .zip(&c.types)
                    .map(|(v, &ty)| catalog_value(ty, v.as_deref()))
                    .collect::<Result<Vec<Value>>>()
            })
            .collect::<Result<Vec<_>>>()?;
        let mut m = Made::of(
            Relation {
                names: c.names,
                rows,
                order: None,
            },
            c.types.iter().map(|&t| Some(t)).collect(),
            vec![Carried::None; c.types.len()],
        );
        m.refused = c.refused;
        Ok(m)
    }

    fn of(rel: Relation, types: Vec<Option<ColumnType>>, carried: Vec<Carried>) -> Made {
        Made {
            refused: Vec::new(),
            rel,
            types,
            carried,
            kept: None,
            streamed: false,
            watched: Vec::new(),
            pulled: None,
        }
    }

    /// A step the statement holds, read as its readers reach its rows.
    fn pulled(p: Rc<super::pulled::Pulled>) -> Made {
        let carried = p.types.iter().map(|&t| carried_of(t)).collect();
        let mut m = Made::of(
            Relation {
                names: p.names.clone(),
                rows: Vec::new(),
                order: None,
            },
            p.types.clone(),
            carried,
        );
        m.streamed = true;
        m.pulled = Some(p);
        m
    }

    /// Its rows as a place of their own.
    pub(super) fn into_rows(self) -> Result<Rows> {
        match self.kept {
            Some(run) => Ok(run),
            None => Rows::of(self.rel.rows),
        }
    }

    /// Its rows as a place.
    pub(super) fn rows_of(&self) -> Result<Rows> {
        if self.streamed {
            return Err(Error::new("a step made as its reader reads it is read once, as it comes"));
        }
        match &self.kept {
            Some(run) => Ok(run.clone()),
            None => Rows::of(self.rel.rows.clone()),
        }
    }

}

/// A catalog table's value read from its text, as its column's type's input reads it.
fn catalog_value(ty: ColumnType, s: Option<&str>) -> Result<Value> {
    let Some(s) = s else {
        return Ok(Value::Null);
    };
    // A parse tree's cell holds the name of the object it comes from, which pg_get_expr reads.
    if let ColumnType::Internal(crate::textual::Internal::NodeTree) = ty {
        return Ok(Value::Typed(ty, s.to_string()));
    }
    if let ColumnType::Composed(_) = ty {
        let item = crate::composed::text_in(ty, s)?;
        return Ok(Value::Composed(
            ty,
            std::sync::Arc::new(crate::composed::Compound::new(ty, item)),
        ));
    }
    Ok(super::fill::value_of(&crate::composed::scalar_in(ty, s)?, ty))
}

/// The file's sequences a query reads as relations, each its one row as it stands when the query is
/// made, as PostgreSQL reads it when its scan runs: a subquery made after a draw or a set of the
/// statement reads where it left the sequence. Each by the name it is read by, behind a catalog
/// table of its name, as pg_catalog is searched first, and behind the query's own WITH; a step of
/// the queries around it of the name made again.
fn sequence_steps(catalog: &Catalog, q: &Query, before: &Steps) -> Result<Option<Steps>> {
    if catalog.sequences.is_empty() {
        return Ok(None);
    }
    let mut read: Vec<String> = Vec::new();
    let _ = sqlparser::ast::visit_relations(q, |name| {
        read.push(crate::catalog::object_name(name));
        std::ops::ControlFlow::<()>::Continue(())
    });
    // And those the views it reads read, each by the name its view reads it by.
    let mut at = 0;
    while at < read.len() && read.len() < 256 {
        if let Some(v) = catalog.view(&read[at]) {
            // One its lift reads otherwise is left to its lift.
            let query = super::spelled::grammar_spelled(&v.query, catalog.release)
                .ok()
                .flatten()
                .unwrap_or_else(|| v.query.clone());
            let bound = crate::grammar::bound(&query);
            let parsed = super::image::parse_sql(bound.as_deref().unwrap_or(&query)).unwrap_or_default();
            for st in parsed {
                let _ = sqlparser::ast::visit_relations(&st, |name| {
                    let n = crate::catalog::object_name(name);
                    if !read.contains(&n) {
                        read.push(n);
                    }
                    std::ops::ControlFlow::<()>::Continue(())
                });
            }
        }
        at += 1;
    }
    let own: Vec<String> = q
        .with
        .iter()
        .flat_map(|w| w.cte_tables.iter().map(|c| c.alias.name.value.clone()))
        .collect();
    let mut steps: Option<Steps> = None;
    for n in read {
        if own.contains(&n) || crate::pgcatalog::table_named(&n).is_some() {
            continue;
        }
        if let Some(rel) = super::sequences::relation(catalog, &n)? {
            steps
                .get_or_insert_with(|| before.clone())
                .insert(n, Rc::new(Made::of_catalog(rel)?));
        }
    }
    Ok(steps)
}

/// Whether a statement reads one of the file's sequences as a relation.
pub(super) fn names_a_sequence(catalog: &Catalog, q: &Query) -> bool {
    if catalog.sequences.is_empty() {
        return false;
    }
    let mut found = false;
    let _ = sqlparser::ast::visit_relations(q, |name| {
        let n = crate::catalog::object_name(name);
        found |= catalog.sequence_named(&n).is_some();
        std::ops::ControlFlow::<()>::Continue(())
    });
    found
}

/// The catalog tables a statement names, each made as the file's release and its objects make it,
/// by the names a FROM reads it by: `pg_catalog.x`, and `x` alone, pg_catalog searched first; and
/// the objects whose rows of each table deparse does not read, which it leaves out. A probe's
/// tables hold a row standing in for each (`unprinted`).
fn catalog_steps(catalog: &Catalog, q: &Query) -> Result<(Steps, HashMap<&'static str, Vec<crate::pgcatalog::Unread>>)> {
    let mut steps = Steps::new();
    let mut unread: HashMap<&'static str, Vec<crate::pgcatalog::Unread>> = HashMap::new();
    let text = super::image::written(q);
    let viewed = views_read(catalog, q);
    if !crate::pgcatalog::names_catalog(&text)
        && !viewed.iter().any(|v| crate::pgcatalog::names_catalog(&super::image::written(v)))
    {
        return Ok((steps, unread));
    }
    let words = super::sysviews::words_of(&text);
    let probing = super::unprinted::probing();
    // The tables the statement names itself, then those the views it names read: inside one of
    // PostgreSQL's views a table only a server holds is empty, and in a probe everywhere.
    let mut add = |words: &[String], in_view: bool| -> Result<()> {
        for w in words {
            let Some(table) = crate::pgcatalog::table_named(w) else {
                continue;
            };
            if steps.contains_key(table) {
                continue;
            }
            let rel = match in_view || probing {
                true => crate::pgcatalog::relation_in_view(catalog, table)?,
                false => crate::pgcatalog::relation(catalog, table)?,
            };
            if !rel.unread.is_empty() {
                unread.insert(table, rel.unread.clone());
            }
            let rel = match probing {
                true => super::unprinted::stood_in(rel),
                false => rel,
            };
            let made = Rc::new(Made::of_catalog(rel)?);
            steps.insert(format!("pg_catalog.{table}"), made.clone());
            steps.insert(table.to_string(), made);
        }
        Ok(())
    };
    // A table the statement reads in a FROM: one it names only as a type, a row type of a cast or
    // a column, is not read.
    let mut read: Vec<String> = Vec::new();
    for q in std::iter::once(q).chain(&viewed) {
        let _ = sqlparser::ast::visit_relations(q, |name| {
            read.push(crate::catalog::object_name(name));
            std::ops::ControlFlow::<()>::Continue(())
        });
    }
    add(&read, false)?;
    for d in super::sysviews::texts_read(&words, catalog.release) {
        add(&super::sysviews::words_of(&d), true)?;
    }
    Ok((steps, unread))
}

/// The questions of the file's views a statement reads, and of the views those read in turn.
fn views_read(catalog: &Catalog, q: &Query) -> Vec<Query> {
    let mut names: Vec<String> = Vec::new();
    let _ = sqlparser::ast::visit_relations(q, |name| {
        names.push(crate::catalog::object_name(name));
        std::ops::ControlFlow::<()>::Continue(())
    });
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    while let Some(n) = names.pop() {
        let Some(v) = catalog.view(&n).filter(|v| !seen.contains(&v.name)) else {
            continue;
        };
        seen.push(v.name.clone());
        if let Ok(parsed) = super::image::parse_sql(&crate::ddl::only_read(&v.query).0) {
            if let [sqlparser::ast::Statement::Query(vq)] = parsed.as_slice() {
                let _ = sqlparser::ast::visit_relations(vq.as_ref(), |name| {
                    names.push(crate::catalog::object_name(name));
                    std::ops::ControlFlow::<()>::Continue(())
                });
                out.push(vq.as_ref().clone());
            }
        }
    }
    out
}

/// The relations a statement made before a step, by the names its FROM reads them by.
pub(super) type Steps = HashMap<String, Rc<Made>>;

/// What every step of a statement reads by: the snail, the parameters, the release whose catalog
/// names a reg* value, and the statement's clock.
#[derive(Clone, Copy)]
pub(super) struct Asked<'a> {
    pub(super) reads: &'a dyn Reads,
    pub(super) params: &'a [Option<String>],
    pub(super) release: u8,
    pub(super) now: i64,
    /// Whether what the question returns is read by the statement around it, so it lies in the
    /// round's room.
    pub(super) answer_kept: bool,
}

/// The columns of the queries around a subquery, each qualifier marked once more for each query
/// out, their values on the row it is answered for, and what its reads keep between rows.
pub(super) struct Outer<'o> {
    pub(super) columns: std::borrow::Cow<'o, [Col]>,
    pub(super) values: Vec<Value>,
    pub(super) kept: &'o super::subqueries::Kept,
    /// The clause of the query around it that it stands in, where a refusal of an aggregate of that
    /// query names it: a join's ON.
    pub(super) clause: Option<&'static str>,
    /// The relations of that query's FROM it cannot reference: those laid before the join whose ON
    /// it stands in, and outside it.
    pub(super) unseen: Vec<String>,
}

/// A column of a query, marked as one of the query around a subquery.
pub(super) fn marked(c: &Col) -> Col {
    Col {
        qualifier: Some(format!(
            "{}{}",
            pipeline::OUTER,
            c.qualifier.as_deref().unwrap_or_default()
        )),
        ..c.clone()
    }
}

/// A step's FROM rows read once for every row a subquery is answered for, where they read nothing of
/// the query around it, by the keys of the =s that tie them to it. Where the room holds them, a hash
/// over them; past it, the rows of the keys that hash lowest held and the others written, a pass at
/// a time, where the answers come in that order; else each row that asks reads them a chunk at a
/// time.
pub(super) struct Parted {
    order: Option<usize>,
    held: PartedRows,
}

enum PartedRows {
    Whole {
        rows: held::Columns,
        index: Option<KeyRows>,
        _held: Option<pipeline::parted::Pass>,
        _counted: crate::room::Holding,
    },
    Passes(std::cell::RefCell<Passes>),
    Scanned(Rows),
}

struct Passes {
    hashed: pipeline::parted::Parted,
    pass: Option<pipeline::parted::Pass>,
    index: KeyRows,
    _index_held: crate::room::Holding,
    begun: bool,
}

/// What ties a subquery's FROM rows to the query around it.
struct Tie<'t, 'e> {
    tied: &'t [(&'e Expr, &'e Expr)],
    from: &'t From,
    asked: Asked<'t>,
    casings: &'t Casings,
    types: &'t typed::Types,
}

impl Tie<'_, '_> {
    fn frame(&self) -> pipeline::Frame<'_> {
        pipeline::Frame {
            found: Default::default(),
            columns: self.from.frame_columns(0, self.from.columns.len()),
            params: self.asked.params,
            release: self.asked.release,
            casings: self.casings,
            types: self.types,
            now: self.asked.now,
            subqueries: None,
            reads: Some(self.asked.reads),
            below: None,
        }
    }

    /// The keys of a FROM row's columns the =s tie; none where one is NULL, which none meets.
    fn of_row(&self, r: &[Value], frame: &pipeline::Frame) -> Result<Option<Vec<pipeline::Key>>> {
        let none = pipeline::computed_none();
        let mut row = r.to_vec();
        row.resize(self.from.columns.len(), Value::Null);
        let mut k = Vec::with_capacity(self.tied.len());
        for (a, _) in self.tied {
            let v = pipeline::eval(a, &row, frame, &none)?;
            if v.is_null() {
                return Ok(None);
            }
            k.push(pipeline::key(&v));
        }
        Ok(Some(k))
    }

    /// The key a set of values the row asking gives asks for; none where one is NULL.
    fn of_values(
        &self,
        values: &[Value],
        frame: &pipeline::Frame,
    ) -> Result<Option<Vec<pipeline::Key>>> {
        let none = pipeline::computed_none();
        let mut row = vec![Value::Null; self.from.outer_at];
        row.extend(values.iter().cloned());
        let mut k = Vec::with_capacity(self.tied.len());
        for (_, b) in self.tied {
            let v = pipeline::eval(b, &row, frame, &none)?;
            if v.is_null() {
                return Ok(None);
            }
            k.push(pipeline::key(&v));
        }
        Ok(Some(k))
    }

    fn hash_of_row(&self, r: &[Value], frame: &pipeline::Frame) -> Result<u64> {
        Ok(self
            .of_row(r, frame)?
            .map_or(0, |k| pipeline::parted::key_hash(&k, 0)))
    }

    /// Puts the sets of values the rows asking give in the order of their keys' hashes.
    fn in_hash_order(&self, o: &Outer) -> Result<()> {
        let frame = self.frame();
        let mut around = o.kept.around.borrow_mut();
        if let Some(sets) = around.as_mut() {
            let mut hashed = Vec::with_capacity(sets.len());
            for (i, set) in sets.rows().enumerate() {
                let h = self
                    .of_values(&set, &frame)?
                    .map_or(0, |k| pipeline::parted::key_hash(&k, 0));
                hashed.push((h, i));
            }
            hashed.sort_by_key(|(h, _)| *h);
            let ordered: held::Columns = hashed.into_iter().map(|(_, i)| sets.row(i)).collect();
            *sets = ordered;
        }
        Ok(())
    }
}

impl Parted {
    /// The rows `read` hands on, held as the room lets them be.
    fn read(
        tie: &Tie,
        in_passes: bool,
        rows_known: &std::cell::Cell<Option<u64>>,
        read: impl FnOnce(Each) -> Result<()>,
    ) -> Result<Parted> {
        let mut order = None;
        let frame = tie.frame();
        let index_of = |rows: &held::Columns, held: &mut crate::room::Holding| -> Result<KeyRows> {
            let mut index = KeyRows::default();
            for (i, r) in rows.rows().enumerate() {
                if let Some(k) = tie.of_row(&r, &frame)? {
                    held.more(index.push(&k, i as u32));
                }
            }
            Ok(index)
        };
        if in_passes {
            let mut hashed = pipeline::parted::Parted::new();
            read(&mut |c, at| {
                order = at;
                hashed.rows_to_come = rows_known.get();
                for r in c {
                    hashed.push(tie.hash_of_row(&r, &frame)?, r)?;
                }
                Ok(())
            })?;
            let pass = hashed.pass(&mut |r| tie.hash_of_row(r, &frame))?;
            let held = match pass {
                Some(mut p) if p.below.is_none() => {
                    let rows = std::mem::take(&mut p.rows);
                    let mut _counted = crate::room::holding(0);
                    let index = index_of(&rows, &mut _counted)?;
                    PartedRows::Whole {
                        rows,
                        index: Some(index),
                        _held: Some(p),
                        _counted,
                    }
                }
                None => PartedRows::Whole {
                    rows: held::Columns::default(),
                    index: Some(KeyRows::default()),
                    _held: None,
                    _counted: crate::room::holding(0),
                },
                pass => {
                    let mut _index_held = crate::room::holding(0);
                    let index = match &pass {
                        Some(p) => index_of(&p.rows, &mut _index_held)?,
                        None => KeyRows::default(),
                    };
                    PartedRows::Passes(std::cell::RefCell::new(Passes {
                        hashed,
                        pass,
                        index,
                        _index_held,
                        begun: true,
                    }))
                }
            };
            return Ok(Parted { order, held });
        }
        let run = Run::new();
        read(&mut |c, at| {
            order = at;
            c.into_iter().try_for_each(|r| run.push(r))
        })?;
        run.seal()?;
        let rows = Rows::one(run);
        if !rows.held_whole() {
            return Ok(Parted {
                order,
                held: PartedRows::Scanned(rows),
            });
        }
        let (all, bytes) = match rows.into_held() {
            Ok(held) => held,
            Err(rows) => {
                let all: held::Columns = rows.all()?.into_iter().collect();
                let bytes = all.bytes();
                (all, bytes)
            }
        };
        let mut _counted = crate::room::holding(bytes);
        let index = match tie.tied.is_empty() {
            true => None,
            false => Some(index_of(&all, &mut _counted)?),
        };
        Ok(Parted {
            order,
            held: PartedRows::Whole {
                rows: all,
                index,
                _held: None,
                _counted,
            },
        })
    }

    fn in_passes(&self) -> bool {
        matches!(self.held, PartedRows::Passes(_))
    }

    /// Hands `feed` the rows a row of the query around it meets, where it gives `o`'s values.
    fn rows_for(
        &self,
        tie: &Tie,
        o: &Outer,
        feed: &mut dyn FnMut(Vec<Vec<Value>>, Option<usize>) -> Result<()>,
    ) -> Result<()> {
        let frame = tie.frame();
        let asked = match tie.tied.is_empty() {
            true => None,
            false => Some(tie.of_values(&o.values, &frame)?),
        };
        match &self.held {
            PartedRows::Whole { rows, index, .. } => match (index, asked) {
                (Some(index), Some(k)) => {
                    let found = k.map_or(Vec::new(), |k| {
                        index.rows(&k).map(|i| rows.row(i as usize)).collect()
                    });
                    feed(found, self.order)
                }
                _ => feed(rows.rows().collect(), self.order),
            },
            PartedRows::Passes(p) => {
                let Some(k) = asked.flatten() else {
                    return feed(Vec::new(), self.order);
                };
                let hash = pipeline::parted::key_hash(&k, 0);
                let mut p = p.borrow_mut();
                let p = &mut *p;
                while p.begun
                    && p.pass
                        .as_ref()
                        .is_some_and(|x| x.below.is_some_and(|b| hash >= b))
                {
                    p.pass = None;
                    p.pass = p.hashed.pass(&mut |r| tie.hash_of_row(r, &frame))?;
                    p.index = KeyRows::default();
                    p._index_held = crate::room::holding(0);
                    if let Some(x) = &p.pass {
                        for (i, r) in x.rows.rows().enumerate() {
                            if let Some(k) = tie.of_row(&r, &frame)? {
                                p._index_held.more(p.index.push(&k, i as u32));
                            }
                        }
                    }
                }
                let rows = match &p.pass {
                    Some(x) => p.index.rows(&k).map(|i| x.rows.row(i as usize)).collect(),
                    None => Vec::new(),
                };
                feed(rows, self.order)
            }
            PartedRows::Scanned(rows) => {
                let order = self.order;
                rows.each_chunk(&mut |c| match &asked {
                    None => feed(c, order),
                    Some(None) => Ok(()),
                    Some(Some(k)) => {
                        let mut met = Vec::new();
                        for r in c {
                            if tie.of_row(&r, &frame)?.as_ref() == Some(k) {
                                met.push(r);
                            }
                        }
                        feed(met, order)
                    }
                })
            }
        }
    }
}

/// The steps a question makes, in the order they are read: each WITH query, each relation lifted
/// out of a FROM before the step that reads it, and the question last. A WITH inside a step is
/// read as steps of the question's own, under names kept apart (`apart`).
fn steps(catalog: &Catalog, q: &Query, before: &[String]) -> Result<Vec<Step>> {
    let mut q = q.clone();
    apart::below(&mut q)?;
    let mut out = Vec::new();
    let mut visible: Vec<String> = before.to_vec();
    if let Some(with) = q.with.take() {
        with_steps(catalog, &mut out, &mut visible, &with)?;
    }
    lift(catalog, &mut out, &visible, String::new(), q, Vec::new())?;
    carry(&mut out);
    // A set operation's column is of the domain all its arms' are; a VALUES list's, all its rows'.
    for s in &out {
        match (&s.set, s.query.body.as_ref()) {
            (Some(arm), _) => super::handed::step_arms(&s.name, step_words_of_arm(arm)),
            (None, SetExpr::Values(v)) => super::handed::step_made(&s.name, typed::values_domains(&v.rows)),
            _ => {}
        }
    }
    Ok(out)
}

/// pg_settings' values carried through the steps that hand them on (`carried`).
fn carry(out: &mut [Step]) {
    fn leaves(a: &Arm, all: &mut bool, out: &mut Vec<String>) {
        match a {
            Arm::Leaf { name, .. } => out.push(name.clone()),
            Arm::Op {
                op,
                all: every,
                left,
                right,
                ..
            } => {
                *all &= *every && matches!(op, SetOperator::Union);
                leaves(left, all, out);
                leaves(right, all, out);
            }
        }
    }
    let opaque = out
        .iter()
        .any(|s| s.recursion.is_some() || !s.laterals.is_empty());
    let mut steps: Vec<super::carried::Carrier> = out
        .iter_mut()
        .map(|s| super::carried::Carrier {
            name: &s.name,
            query: &mut s.query,
            renames: &s.renames,
            arms: s.set.as_ref().map(|a| {
                let (mut all, mut names) = (true, Vec::new());
                leaves(a, &mut all, &mut names);
                (all, names)
            }),
            beside: !s.calls.is_empty() || !s.inside.hidden.is_empty(),
        })
        .collect();
    super::carried::carried(&mut steps, opaque);
}

/// A WITH's queries as steps, each visible to the steps lifted after it.
fn with_steps(
    catalog: &Catalog,
    out: &mut Vec<Step>,
    visible: &mut Vec<String>,
    with: &sqlparser::ast::With,
) -> Result<()> {
    pipeline::named_once(&with.cte_tables)?;
    // Under RECURSIVE each query reads any other, so they are made in the order they read each
    // other, a query reading itself as its recursion.
    let ordered = match with.recursive {
        true => recursive::ordered(&with.cte_tables)?,
        false => with.cte_tables.iter().map(|c| (c, false)).collect(),
    };
    for (cte, recursion) in ordered {
        let name = crate::catalog::ident(&cte.alias.name);
        let renames = cte
            .alias
            .columns
            .iter()
            .map(|c| crate::catalog::ident(&c.name))
            .collect();
        let query = (*cte.query).clone();
        match recursion {
            true => recursive::lift(catalog, out, &visible[..], name.clone(), query, renames)?,
            false => lift(catalog, out, &visible[..], name.clone(), query, renames)?,
        }
        visible.push(name);
    }
    Ok(())
}

/// Whether a WITH query writes: INSERT, UPDATE, DELETE or MERGE.
pub(super) fn writes(q: &Query) -> bool {
    matches!(
        q.body.as_ref(),
        SetExpr::Insert(_) | SetExpr::Update(_) | SetExpr::Delete(_) | SetExpr::Merge(_)
    )
}

/// One step, after the relations its FROM lifts out of itself, and the steps its own WITH makes
/// before it.
fn lift(
    catalog: &Catalog,
    out: &mut Vec<Step>,
    visible: &[String],
    name: String,
    mut query: Query,
    renames: Vec<String>,
) -> Result<()> {
    let seen;
    let visible = match query.with.is_some() {
        false => visible,
        true => {
            // A view's question comes here as written, so its names are kept apart here.
            apart::all(&mut query)?;
            let with = query.with.take().expect("a WITH");
            if with.cte_tables.iter().any(|c| writes(&c.query)) {
                return Err(Error::coded(
                    "0A000",
                    "WITH clause containing a data-modifying statement must be at the top level",
                ));
            }
            let mut v = visible.to_vec();
            with_steps(catalog, out, &mut v, &with)?;
            seen = v;
            &seen[..]
        }
    };
    let mut lifted = Lifted::default();
    // A derived table 18.6 pulls up is read as part of the query around it.
    pulled::up(&mut query, catalog, visible);
    // pg_settings' values read where a server's own refuses them, before its view is lifted out.
    super::sysviews::settings_values(&mut query, visible, catalog, !name.is_empty())?;
    // A derived table read alone takes the conditions on its columns into its own SELECTs, those of
    // the HAVING 18.6 moves into the WHERE among them.
    pushed::having_into_where(catalog, visible, &mut query);
    pushed::into_derived(catalog, visible, &mut query);
    match query.body.as_mut() {
        SetExpr::Select(s) => {
            for item in &mut s.from {
                lift_join(catalog, out, visible, item, &mut lifted)?;
            }
        }
        SetExpr::Values(_) => {
            if query.order_by.is_some() || query.limit_clause.is_some() || query.fetch.is_some() {
                return sorted_values(out, name, query, renames);
            }
        }
        SetExpr::SetOperation { .. } => {
            return lift_set(catalog, out, visible, name, query, renames)
        }
        other => {
            return Err(Error::new(format!(
                "{other} is not read: a step is a SELECT"
            )))
        }
    }
    out.push(Step {
        name,
        query,
        renames,
        origin: Origin::With,
        inside: lifted.inside,
        calls: lifted.calls,
        set: None,
        laterals: lifted
            .laterals
            .into_iter()
            .map(|q| (q, Default::default()))
            .collect(),
        recursion: None,
        laid: Vec::new(),
    });
    Ok(())
}

/// A VALUES list sorted or cut: the list a step of its own, and over it a step reading it as
/// `*VALUES*`, as PostgreSQL names the list, its columns `column1` on, that sorts and cuts it.
fn sorted_values(
    out: &mut Vec<Step>,
    name: String,
    query: Query,
    renames: Vec<String>,
) -> Result<()> {
    let list = fresh("values");
    let mut values = query.clone();
    values.order_by = None;
    values.limit_clause = None;
    values.fetch = None;
    out.push(Step {
        name: list.clone(),
        query: values,
        renames: Vec::new(),
        origin: Origin::With,
        inside: Inside::default(),
        calls: Vec::new(),
        set: None,
        laterals: Vec::new(),
        recursion: None,
        laid: Vec::new(),
    });
    let parsed = sqlparser::parser::Parser::parse_sql(
        &sqlparser::dialect::PostgreSqlDialect {},
        "SELECT * FROM x",
    )?;
    let [sqlparser::ast::Statement::Query(star)] = parsed.as_slice() else {
        unreachable!("one SELECT")
    };
    let mut query = query;
    query.body = star.body.clone();
    if let SetExpr::Select(s) = query.body.as_mut() {
        s.from[0].relation = plain(&list, Some(alias_named("*VALUES*")));
    }
    out.push(Step {
        name,
        query,
        renames,
        origin: Origin::With,
        inside: Inside::default(),
        calls: Vec::new(),
        set: None,
        laterals: Vec::new(),
        recursion: None,
        laid: Vec::new(),
    });
    Ok(())
}

/// What a FROM keeps beside its step once lifted out of it: the functions it calls, the LATERAL
/// subqueries it reads and what its joins named by an alias hold; and the relations it has laid so
/// far, which a subquery lifted out of it after them cannot read.
#[derive(Default)]
struct Lifted {
    calls: Vec<Call>,
    laterals: Vec<Query>,
    inside: Inside,
    laid: Vec<Laid>,
}

/// The name 18.6 gives a set operation's arm, its place among the arms after it.
const ARM: &str = "*SELECT* ";

/// A relation of a FROM laid before a subquery lifted out of it: the name it goes by there, the
/// table it reads, if one, under the names its alias gives the columns, and whether the subquery
/// could read it, written LATERAL.
#[derive(Clone)]
struct Laid {
    name: String,
    table: Option<String>,
    renames: Vec<String>,
    lateral: bool,
    /// In place of one relation, the arms of a set operation laid before the arm it stands in:
    /// the operation's arms, each by its columns' names, and how many come before it.
    arms: Option<(Rc<[Option<Vec<String>>]>, usize)>,
}

/// Each relation laid, the arms of a set operation before one, one by one, under the names 18.6
/// gives them.
fn spread(laid: &[Laid]) -> Vec<Laid> {
    let mut out = Vec::new();
    for l in laid {
        let Some((arms, before)) = &l.arms else {
            out.push(l.clone());
            continue;
        };
        out.extend(arms[..*before].iter().enumerate().filter_map(|(k, names)| {
            Some(Laid {
                name: format!("{ARM}{}", k + 1),
                table: None,
                renames: names.clone()?,
                lateral: false,
                arms: None,
            })
        }));
    }
    out
}

fn lift_join(
    catalog: &Catalog,
    out: &mut Vec<Step>,
    visible: &[String],
    item: &mut TableWithJoins,
    lifted: &mut Lifted,
) -> Result<()> {
    let start = lifted.laid.len();
    lay(catalog, out, visible, &mut item.relation, lifted)?;
    for j in &mut item.joins {
        // The right side of a RIGHT or FULL JOIN reads nothing of its left side, LATERAL or not.
        let apart = matches!(
            j.join_operator,
            JoinOperator::Right(_) | JoinOperator::RightOuter(_) | JoinOperator::FullOuter(_)
        );
        let was: Vec<bool> = lifted.laid[start..].iter().map(|l| l.lateral).collect();
        if apart {
            for l in &mut lifted.laid[start..] {
                l.lateral = false;
            }
        }
        lay(catalog, out, visible, &mut j.relation, lifted)?;
        for (l, w) in lifted.laid[start..].iter_mut().zip(was) {
            l.lateral = w;
        }
    }
    Ok(())
}

/// One relation of a FROM lifted as `lift_factor` lifts it, then laid before the ones after it.
fn lay(
    catalog: &Catalog,
    out: &mut Vec<Step>,
    visible: &[String],
    t: &mut TableFactor,
    lifted: &mut Lifted,
) -> Result<()> {
    let laid = laid_by(t);
    lift_factor(catalog, out, visible, t, lifted)?;
    lifted.laid.extend(laid);
    Ok(())
}

/// The relations a FROM item lays, as a subquery after it finds them: a join's with no alias are
/// laid one by one; those inside a join with one, which its alias hides, then the join.
fn laid_by(t: &TableFactor) -> Vec<Laid> {
    if let TableFactor::NestedJoin {
        table_with_joins,
        alias: Some(a),
    } = t
    {
        let mut inside = Vec::new();
        hidden_in(table_with_joins, &mut inside);
        let join = (crate::catalog::ident(&a.name), None);
        return inside
            .into_iter()
            .map(|n| (n, false))
            .chain(std::iter::once((join, true)))
            .map(|((name, table), lateral)| Laid {
                name,
                table,
                renames: Vec::new(),
                lateral,
                arms: None,
            })
            .collect();
    }
    let renames = match t {
        TableFactor::Table { alias: Some(a), .. } => a
            .columns
            .iter()
            .map(|c| crate::catalog::ident(&c.name))
            .collect(),
        _ => Vec::new(),
    };
    goes_by(t)
        .map(|(name, table)| Laid {
            name,
            table,
            renames,
            lateral: true,
            arms: None,
        })
        .into_iter()
        .collect()
}

thread_local! {
    /// How many relations the statement under way has lifted out of a FROM, at every level.
    static LIFTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The file's view each step lifted from one was lifted from, by the step's name.
    static VIEWED: std::cell::RefCell<Vec<(String, String)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The file's view a step was lifted from, by its key.
fn viewed(step: &str) -> Option<String> {
    VIEWED.with(|m| m.borrow().iter().find(|(s, _)| s == step).map(|(_, v)| v.clone()))
}

/// A name of its own for a relation lifted out of a FROM, given once in the statement: a view
/// named before the views it reads are lifted, and a subquery's steps lifted apart from the
/// question's, take none another has, so that what is kept by a step's name is its own.
fn fresh(what: &str) -> String {
    let n = LIFTED.with(|c| c.replace(c.get() + 1));
    format!("{MERGED}{what}{n}")
}

/// A subquery made again for each row, its relations lifted under the names its first making gave
/// them, so that what it keeps by a step's name is found again: those names were given after every
/// relation the making can see, and the count stands after at the most either reached.
pub(super) fn named_alike<T>(kept: &super::subqueries::Kept, make: impl FnOnce() -> T) -> T {
    let now = LIFTED.with(|c| c.get());
    let from = kept.lifted_from.get().unwrap_or(now);
    kept.lifted_from.set(Some(from));
    LIFTED.with(|c| c.set(from));
    let made = make();
    LIFTED.with(|c| c.set(c.get().max(now)));
    made
}

/// The alias a subquery written without one goes by: a name no other relation of the statement has.
fn unnamed() -> TableAlias {
    let n = LIFTED.with(|c| c.replace(c.get() + 1));
    alias_named(&format!("{UNNAMED}{n}"))
}

/// One step lifted as `lift` lifts it, its column list's refusal naming what it was lifted from.
fn lift_as(
    catalog: &Catalog,
    out: &mut Vec<Step>,
    visible: &[String],
    name: String,
    query: Query,
    renames: Vec<String>,
    origin: Origin,
) -> Result<()> {
    lift(catalog, out, visible, name, query, renames)?;
    if let Some(s) = out.last_mut() {
        s.origin = origin;
    }
    Ok(())
}

fn named(n: &str) -> ObjectName {
    ObjectName(vec![ObjectNamePart::Identifier(Ident::with_quote('"', n))])
}

fn alias_named(n: &str) -> TableAlias {
    TableAlias {
        explicit: true,
        name: Ident::with_quote('"', n),
        columns: Vec::new(),
        at: None,
    }
}

/// The names an alias gives a relation's columns; one typing them refused, as PostgreSQL's grammar
/// refuses a column definition list beside anything but a function.
fn renames_of(alias: &Option<TableAlias>) -> Result<Vec<String>> {
    let Some(a) = alias else {
        return Ok(Vec::new());
    };
    a.columns
        .iter()
        .map(|c| match &c.data_type {
            None => Ok(crate::catalog::ident(&c.name)),
            Some(dt) => Err(near_type(dt)),
        })
        .collect()
}

/// A column list's syntax error at the type a column is written with: at its first word.
fn near_type(dt: &DataType) -> Error {
    let written = dt.to_string();
    let first: String = written
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '"')
        .collect();
    Error::new(format!(
        "syntax error at or near \"{}\"",
        first.trim_matches('"').to_lowercase()
    ))
}

/// The column definition list a function's alias writes, taken from it: each column, where every
/// column is typed; none where none is. A list typing some of its columns is refused as
/// PostgreSQL's grammar refuses it, at the first word it cannot read.
fn listed_of(alias: &mut Option<TableAlias>) -> Result<Option<Vec<Defined>>> {
    let Some(a) = alias else {
        return Ok(None);
    };
    let typed = a.columns.iter().filter(|c| c.data_type.is_some()).count();
    if typed == 0 {
        return Ok(None);
    }
    if typed < a.columns.len() {
        return Err(match a.columns[0].data_type {
            // Names first: a type is where a name or the list's end stands.
            None => near_type(
                a.columns
                    .iter()
                    .find_map(|c| c.data_type.as_ref())
                    .expect("a typed column"),
            ),
            // Types first: a name alone ends where its type stands.
            Some(_) => {
                let at = a.columns.iter().position(|c| c.data_type.is_none()).unwrap();
                let next = if at + 1 == a.columns.len() { ")" } else { "," };
                Error::new(format!("syntax error at or near \"{next}\""))
            }
        });
    }
    let listed = a
        .columns
        .drain(..)
        .map(|c| Defined::of(crate::catalog::ident(&c.name), c.data_type.expect("typed")))
        .collect();
    Ok(Some(listed))
}

/// ROWS FROM's functions as `spelled::rows_from` writes them, each with the column definition list
/// written for it; an unnest of several arrays written with none an unnest of each, as PostgreSQL's
/// parser makes it.
fn rows_from_functions(args: &[FunctionArg]) -> Result<Vec<Called>> {
    let mut out: Vec<Called> = Vec::new();
    for a in args {
        let (name, arg) = match a {
            FunctionArg::Unnamed(FunctionArgExpr::Expr(e @ Expr::Function(_))) => {
                out.push(Called::of(e.clone()));
                continue;
            }
            // A special form, read as a function of its value as in FROM (`image::VALUED`).
            FunctionArg::Unnamed(FunctionArgExpr::Expr(
                e @ (Expr::Cast { kind: sqlparser::ast::CastKind::Cast, .. }
                | Expr::Extract { .. }
                | Expr::Trim { .. }
                | Expr::Substring { .. }
                | Expr::Position { .. }
                | Expr::Overlay { .. }),
            )) => {
                let valued = sqlparser::ast::Ident::with_quote('"', super::image::VALUED);
                let arg = FunctionArg::Unnamed(FunctionArgExpr::Expr(e.clone()));
                out.push(Called::of(called_with(&vec![valued].into(), vec![arg])));
                continue;
            }
            FunctionArg::ExprNamed {
                name: Expr::Identifier(n),
                arg: FunctionArgExpr::Expr(arg),
                ..
            } => (n, arg),
            FunctionArg::Named {
                name: n,
                arg: FunctionArgExpr::Expr(arg),
                ..
            } => (n, arg),
            other => return Err(Error::new(format!("{other} is not read in ROWS FROM"))),
        };
        let data_type = match arg {
            Expr::Cast { data_type, .. } => data_type.clone(),
            other => {
                return Err(Error::new(format!(
                    "{other} is not read in a column definition list"
                )))
            }
        };
        let Some(last) = out.last_mut() else {
            return Err(Error::new("syntax error at or near \"AS\""));
        };
        last.defined
            .get_or_insert_with(Vec::new)
            .push(Defined::of(crate::catalog::ident(name), data_type));
    }
    let mut each = Vec::with_capacity(out.len());
    for c in out {
        let several = match (&c.expr, &c.defined) {
            (Expr::Function(f), None)
                if f.name.0.len() == 1 && pipeline::function_name(f) == "unnest" =>
            {
                match &f.args {
                    FunctionArguments::List(l) if l.args.len() > 1 => Some(l.args.clone()),
                    _ => None,
                }
            }
            _ => None,
        };
        match several {
            Some(arrays) => {
                let name = ObjectName(vec![
                    ObjectNamePart::Identifier(Ident::new("pg_catalog")),
                    ObjectNamePart::Identifier(Ident::new("unnest")),
                ]);
                for a in arrays {
                    each.push(Called::of(called_with(&name, vec![a])));
                }
            }
            None => each.push(c),
        }
    }
    Ok(each)
}

/// A call of a function by its name, of these arguments.
pub(super) fn called_with(name: &ObjectName, args: Vec<FunctionArg>) -> Expr {
    Expr::Function(sqlparser::ast::Function {
        name: name.clone(),
        uses_odbc_syntax: false,
        parameters: FunctionArguments::None,
        args: FunctionArguments::List(sqlparser::ast::FunctionArgumentList {
            duplicate_treatment: None,
            args,
            clauses: Vec::new(),
        }),
        filter: None,
        null_treatment: None,
        over: None,
        within_group: Vec::new(),
    })
}

/// A FROM item as the steps read it: a table or a step by name; a derived table, a VALUES list and
/// a view lifted out to a step of their own; a function's call kept beside the step.
fn lift_factor(
    catalog: &Catalog,
    out: &mut Vec<Step>,
    visible: &[String],
    t: &mut TableFactor,
    lifted: &mut Lifted,
) -> Result<()> {
    if let Some(inlined) = inlined_call(catalog, visible, t, &lifted.laid)? {
        *t = inlined;
    }
    let call = |name: &ObjectName, args: Vec<FunctionArg>| -> Result<(Vec<Called>, bool)> {
        if crate::catalog::object_name(name) == super::spelled::ROWS_FROM {
            return Ok((rows_from_functions(&args)?, true));
        }
        Ok((vec![Called::of(called_with(name, args))], false))
    };
    let ((functions, rows_from), ordinality, mut alias) = match t {
        TableFactor::Table {
            name,
            alias,
            args: None,
            with_hints,
            version: None,
            partitions,
            json_path: None,
            sample,
            index_hints,
            ..
        } if with_hints.is_empty() && partitions.is_empty() && index_hints.is_empty() => {
            let n = crate::catalog::object_name(name);
            if sample.is_some() && (visible.contains(&n) || catalog.view(&n).is_some()) {
                return Err(Error::new(
                    "TABLESAMPLE clause can only be applied to tables and materialized views",
                ));
            }
            if visible.contains(&n) {
                return Ok(());
            }
            // One of PostgreSQL's views, pg_catalog searched first.
            if let Some((q, refused)) = super::sysviews::system_view(catalog, &n)? {
                let step = fresh("view");
                lift(catalog, out, &[], step.clone(), q, Vec::new())?;
                super::sysviews::note_refused(&step, refused);
                let bare = n.rsplit('.').next().unwrap_or(&n).to_string();
                let kept = alias.take().unwrap_or_else(|| alias_named(&bare));
                *t = plain(&step, Some(kept));
                return Ok(());
            }
            if let Some(v) = catalog.view(&n) {
                // Each table it reads without ONLY read with every table under it, and ONLY taken
                // off as the scanner takes it off a statement.
                let query = crate::hierarchy::through(catalog, &v.query)?.unwrap_or_else(|| v.query.clone());
                let query = super::spelled::grammar_spelled(&query, catalog.release)?.unwrap_or(query);
                let bound = crate::grammar::bound(&query);
                let parsed = super::image::parse_sql(bound.as_deref().unwrap_or(&query))?;
                let [sqlparser::ast::Statement::Query(q)] = parsed.as_slice() else {
                    return Err(Error::new(format!("the view {} is no question", v.name)));
                };
                let step = fresh("view");
                VIEWED.with(|m| m.borrow_mut().push((step.clone(), v.name.clone())));
                // Its body written as a statement's is.
                lift(
                    catalog,
                    out,
                    &[],
                    step.clone(),
                    super::pipeline::windows::written(&super::spelled::between_written(q))?,
                    v.columns.clone(),
                )?;
                let bare = v.name.rsplit('.').next().unwrap_or(&v.name).to_string();
                let kept = alias.take().unwrap_or_else(|| alias_named(&bare));
                *t = plain(&step, Some(kept));
            }
            return Ok(());
        }
        TableFactor::Table {
            name,
            alias,
            args: Some(a),
            with_ordinality,
            ..
        } if a.settings.is_none() => (call(name, a.args.clone())?, *with_ordinality, alias.take()),
        TableFactor::Function {
            name,
            args,
            with_ordinality,
            alias,
            ..
        } => (call(name, args.clone())?, *with_ordinality, alias.take()),
        // An unnest of several arrays is an unnest of each, read side by side, as PostgreSQL's
        // parser makes it.
        TableFactor::UNNEST {
            alias,
            array_exprs,
            with_offset: false,
            with_offset_alias: None,
            with_ordinality,
        } => {
            let name = match array_exprs.len() {
                1 => named("unnest"),
                _ => ObjectName(vec![
                    ObjectNamePart::Identifier(Ident::new("pg_catalog")),
                    ObjectNamePart::Identifier(Ident::new("unnest")),
                ]),
            };
            let each = array_exprs
                .iter()
                .map(|a| {
                    Called::of(called_with(
                        &name,
                        vec![FunctionArg::Unnamed(FunctionArgExpr::Expr(a.clone()))],
                    ))
                })
                .collect();
            ((each, false), *with_ordinality, alias.take())
        }
        TableFactor::Derived {
            lateral: false,
            subquery,
            alias,
            sample: None,
        } => {
            let step = fresh("derived");
            let renames = renames_of(alias)?;
            let written = alias.as_ref().map(|a| crate::catalog::ident(&a.name));
            let origin = Origin::Table(written.unwrap_or_default());
            let first = out.len();
            lift_as(
                catalog,
                out,
                visible,
                step.clone(),
                (**subquery).clone(),
                renames,
                origin,
            )?;
            // Its steps cannot read the relations laid before it.
            for s in &mut out[first..] {
                s.laid.extend(lifted.laid.iter().cloned());
            }
            let kept = alias.take().map_or_else(unnamed, |mut a| {
                a.columns.clear();
                a
            });
            *t = plain(&step, Some(kept));
            return Ok(());
        }
        TableFactor::Derived {
            lateral: true,
            subquery,
            alias,
            sample: None,
        } => {
            let mut query = (**subquery).clone();
            pulled::into_lateral(&mut query, catalog, visible);
            lifted.laterals.push(query);
            let at = lifted.laterals.len() - 1;
            let kept = alias.take().unwrap_or_else(unnamed);
            *t = plain(&format!("{LATERAL}{at}"), Some(kept));
            return Ok(());
        }
        TableFactor::NestedJoin {
            table_with_joins,
            alias: None,
        } => return lift_join(catalog, out, visible, table_with_joins, lifted),
        // A join with an alias: its star's columns as a relation of their own, the names inside it
        // hidden from the step; read for each row before it where it holds a function or a LATERAL
        // item, which may read a relation before it.
        TableFactor::NestedJoin {
            table_with_joins,
            alias: Some(a),
        } => {
            hidden_in(table_with_joins, &mut lifted.inside.hidden);
            let query = star_over((**table_with_joins).clone());
            if reads_before(table_with_joins) {
                lifted.laterals.push(query);
                let at = lifted.laterals.len() - 1;
                lifted.inside.laterals.push(at);
                *t = plain(&format!("{LATERAL}{at}"), Some(a.clone()));
                return Ok(());
            }
            let step = fresh("joined");
            let renames = renames_of(&Some(a.clone()))?;
            let origin = Origin::Join(crate::catalog::ident(&a.name));
            let first = out.len();
            lift_as(catalog, out, visible, step.clone(), query, renames, origin)?;
            // The steps of the subqueries inside it cannot read the relations laid before it, nor
            // can its ONs, which no LATERAL would let read them.
            let last = out.len() - 1;
            for s in &mut out[first..last] {
                s.laid.extend(lifted.laid.iter().cloned());
            }
            out[last].laid.extend(lifted.laid.iter().map(|l| Laid {
                lateral: false,
                ..l.clone()
            }));
            let mut kept = a.clone();
            kept.columns.clear();
            *t = plain(&step, Some(kept));
            return Ok(());
        }
        other => return Err(Error::new(format!("{other} is not read in FROM"))),
    };
    let listed = listed_of(&mut alias)?;
    // `AS (…)` with no name before it: the call goes by its first function's.
    if alias
        .as_ref()
        .is_some_and(|a| a.name.value == super::spelled::ROWS_MARK.to_string())
    {
        alias = None;
    }
    lifted.calls.push(Call {
        functions,
        ordinality,
        rows_from,
        listed,
    });
    *t = plain(&format!("{CALLED}{}", lifted.calls.len() - 1), alias);
    Ok(())
}

/// The LATERAL subquery a FROM's call of the file's set-returning function is read as, where
/// 18.6's planner inlines the call: its arguments read over the relations laid before it; none
/// where it stays a call.
fn inlined_call(
    catalog: &Catalog,
    visible: &[String],
    t: &TableFactor,
    laid: &[Laid],
) -> Result<Option<TableFactor>> {
    let (name, args, alias) = match t {
        TableFactor::Table {
            name,
            alias,
            args: Some(a),
            with_ordinality: false,
            ..
        } if a.settings.is_none() => (name, &a.args, alias),
        TableFactor::Function {
            name,
            args,
            with_ordinality: false,
            alias,
            ..
        } => (name, args, alias),
        _ => return Ok(None),
    };
    let called = crate::catalog::object_name(name);
    if called == super::spelled::ROWS_FROM {
        return Ok(None);
    }
    let Expr::Function(f) = called_with(name, args.clone()) else {
        return Ok(None);
    };
    let before: Vec<super::own::Before> = laid
        .iter()
        .filter(|l| l.lateral)
        .map(|l| super::own::Before {
            name: &l.name,
            table: l.table.as_deref().filter(|t| !visible.iter().any(|v| v == t)),
            renames: &l.renames,
        })
        .collect();
    let inlined = super::own::inlined_rows(catalog, &f, alias.as_ref(), &before)?;
    let Some((query, names)) = inlined else {
        return Ok(None);
    };
    let mut kept = alias
        .clone()
        .unwrap_or_else(|| alias_named(called.rsplit('.').next().unwrap_or(&called)));
    kept.columns = names
        .into_iter()
        .map(|n| sqlparser::ast::TableAliasColumnDef {
            name: Ident::with_quote('"', n),
            data_type: None,
        })
        .collect();
    Ok(Some(TableFactor::Derived {
        lateral: true,
        subquery: Box::new(query),
        alias: Some(kept),
        sample: None,
    }))
}

/// `SELECT *` over a join.
fn star_over(join: TableWithJoins) -> Query {
    let parsed =
        sqlparser::parser::Parser::parse_sql(&sqlparser::dialect::PostgreSqlDialect {}, "SELECT *")
            .expect("a SELECT");
    let [sqlparser::ast::Statement::Query(q)] = parsed.as_slice() else {
        unreachable!("one SELECT")
    };
    let mut q = (**q).clone();
    if let SetExpr::Select(s) = q.body.as_mut() {
        s.from = vec![join];
    }
    q
}

/// Each relation a join holds, at every depth, by the name it goes by there and the table it reads.
fn hidden_in(join: &TableWithJoins, out: &mut Vec<(String, Option<String>)>) {
    for f in std::iter::once(&join.relation).chain(join.joins.iter().map(|j| &j.relation)) {
        out.extend(goes_by(f));
        if let TableFactor::NestedJoin {
            table_with_joins, ..
        } = f
        {
            hidden_in(table_with_joins, out);
        }
    }
}

/// The name a relation of a FROM goes by there, and the table it reads, if one.
fn goes_by(f: &TableFactor) -> Option<(String, Option<String>)> {
    let alias = |a: &Option<TableAlias>| a.as_ref().map(|a| crate::catalog::ident(&a.name));
    let bare = |n: &ObjectName| {
        let n = crate::catalog::object_name(n);
        n.rsplit('.').next().unwrap_or(&n).to_string()
    };
    match f {
        TableFactor::Table {
            name,
            alias: a,
            args,
            ..
        } => {
            let table = args.is_none().then(|| crate::catalog::object_name(name));
            Some((alias(a).unwrap_or_else(|| bare(name)), table))
        }
        TableFactor::Function { name, alias: a, .. } => {
            Some((alias(a).unwrap_or_else(|| bare(name)), None))
        }
        TableFactor::UNNEST { alias: a, .. } => {
            Some((alias(a).unwrap_or_else(|| "unnest".into()), None))
        }
        TableFactor::Derived { alias: Some(a), .. } => Some((crate::catalog::ident(&a.name), None)),
        TableFactor::NestedJoin { alias: a, .. } => alias(a).map(|a| (a, None)),
        _ => None,
    }
}

/// Whether a join holds a relation that may read one before it: a function's rows or a LATERAL
/// subquery, at any depth.
fn reads_before(join: &TableWithJoins) -> bool {
    std::iter::once(&join.relation)
        .chain(join.joins.iter().map(|j| &j.relation))
        .any(|f| match f {
            TableFactor::Table { args, .. } => args.is_some(),
            TableFactor::Function { .. } | TableFactor::UNNEST { .. } => true,
            TableFactor::Derived { lateral, .. } => *lateral,
            TableFactor::NestedJoin {
                table_with_joins, ..
            } => reads_before(table_with_joins),
            _ => false,
        })
}

/// A FROM item naming a relation by name.
fn plain(name: &str, alias: Option<TableAlias>) -> TableFactor {
    TableFactor::Table {
        name: named(name),
        alias,
        args: None,
        with_hints: Vec::new(),
        version: None,
        with_ordinality: false,
        partitions: Vec::new(),
        json_path: None,
        sample: None,
        index_hints: Vec::new(),
    }
}

/// How a FROM meets two relations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Inner,
    Left,
    Right,
    Full,
    Cross,
}

/// A column of a FROM: the name of the relation it answers to, marked where a USING or NATURAL
/// join merged it away from a bare name, and followed by its table's full name where the FROM
/// names the table without an alias (`pipeline::TABLE`); its own name, its type and the collation
/// it carries.
#[derive(Clone, Debug)]
pub(super) struct Col {
    pub(super) qualifier: Option<String>,
    pub(super) name: String,
    pub(super) ty: Option<ColumnType>,
    carried: Carried,
}

impl Col {
    /// A column of a value the query around a subquery hands it, carrying no collation of a table's.
    pub(super) fn handed(name: String, ty: Option<ColumnType>) -> Col {
        Col {
            qualifier: None,
            name,
            ty,
            carried: Carried::None,
        }
    }
}

/// A column a USING or NATURAL join makes of the two it merges, each by its place in the FROM's row.
#[derive(Clone, Debug)]
struct Merged {
    at: usize,
    left: usize,
    right: usize,
    ty: Option<ColumnType>,
    /// Whether the left side's value and the right's are coerced to `ty`: only where that side's
    /// own type is not it, as PostgreSQL's parser coerces a USING's input.
    coerced: (bool, bool),
}

/// One relation of a FROM, or two met: its columns lie at `at` in the FROM's row, `width` of them,
/// a join's its left side's, its right side's, then those it merges.
struct Node {
    what: What,
    at: usize,
    width: usize,
    /// The places a star reads it at.
    star: Vec<usize>,
    /// Whether its last column, in no star, is true on each row it makes, so that it is NULL only
    /// where an outer join left its row NULL.
    told: bool,
}

enum What {
    /// A table of the snail, by its place in the catalog, whether the FROM names it with an alias,
    /// and the TABLESAMPLE it is read under.
    Table {
        table: usize,
        qualifier: String,
        aliased: bool,
        sample: Option<String>,
    },
    /// A step made before.
    Made { name: String, qualifier: String },
    /// A function's rows, made for each row of the relations before it.
    Call { call: Call, qualifier: String },
    /// A LATERAL subquery's rows, by its place among the step's, made for each row of the relations
    /// before it.
    Lateral { at: usize, qualifier: String },
    Join {
        left: Box<Node>,
        right: Box<Node>,
        kind: Kind,
        on: Option<Expr>,
        merged: Vec<Merged>,
    },
}

impl Node {
    /// Whether a USING or NATURAL of this node, or of one under it, meets the column at a place.
    fn meets(&self, place: usize) -> bool {
        match &self.what {
            What::Join {
                left,
                right,
                merged,
                ..
            } => {
                merged.iter().any(|m| m.left == place || m.right == place)
                    || left.meets(place)
                    || right.meets(place)
            }
            _ => false,
        }
    }

    /// The relation a qualified star or a single name reads, where the node is one.
    fn leaf_named(&self) -> Option<&str> {
        match &self.what {
            What::Table { qualifier, .. }
            | What::Made { qualifier, .. }
            | What::Call { qualifier, .. }
            | What::Lateral { qualifier, .. } => Some(qualifier),
            What::Join { .. } => None,
        }
    }

    /// Each relation it reads, leftmost first.
    fn leaves<'n>(&'n self, out: &mut Vec<&'n Node>) {
        match &self.what {
            What::Join { left, right, .. } => {
                left.leaves(out);
                right.leaves(out);
            }
            _ => out.push(self),
        }
    }

    /// Each relation an outer join over it may leave NULL, `under` where a join around it does.
    fn nulled<'n>(&'n self, under: bool, out: &mut Vec<&'n Node>) {
        match &self.what {
            What::Join {
                left, right, kind, ..
            } => {
                left.nulled(under || matches!(kind, Kind::Right | Kind::Full), out);
                right.nulled(under || matches!(kind, Kind::Left | Kind::Full), out);
            }
            _ if under => out.push(self),
            _ => {}
        }
    }

    /// Whether its rows are made for each row before it: its leftmost relation is a function's or a
    /// LATERAL subquery's.
    fn lateral(&self) -> bool {
        match &self.what {
            What::Call { .. } | What::Lateral { .. } => true,
            What::Join { left, .. } => left.lateral(),
            _ => false,
        }
    }

    /// Whether a FROM item holds a function or a LATERAL subquery anywhere in it, which may read
    /// the relations laid before the item.
    fn holds_lateral(&self) -> bool {
        match &self.what {
            What::Join { left, right, .. } => left.holds_lateral() || right.holds_lateral(),
            _ => self.lateral(),
        }
    }

    /// Whether a FROM item may read the relations laid before it: a LATERAL subquery, or a function
    /// whose arguments name a column or hold a subquery.
    fn reads_before(&self) -> bool {
        match &self.what {
            What::Join { left, right, .. } => left.reads_before() || right.reads_before(),
            What::Lateral { .. } => true,
            What::Call { call, .. } => call.functions.iter().any(|f| {
                let (mut read, mut asked) = (Vec::new(), Vec::new());
                pipeline::columns_read(&f.expr, &mut read);
                pipeline::subqueries_in(&f.expr, &mut asked);
                !read.is_empty() || !asked.is_empty()
            }),
            _ => false,
        }
    }
}

/// A step's FROM, laid out: its columns in the row it makes, and its relations, each item after
/// the one before it.
struct From {
    columns: Vec<Col>,
    items: Vec<Node>,
    /// Where the columns of the query around it begin, where it is a subquery's: after its own.
    outer_at: usize,
    /// The refusal of each column a statement may not ask, by its place: a catalog table's that only
    /// a server fills.
    refused: HashMap<usize, String>,
    /// The relations inside its joins named by an alias, which the alias hides.
    hidden: Vec<(String, Option<String>)>,
    /// The relations of the query around it it cannot reference, where it stands in a join's ON.
    unseen: Vec<String>,
    /// The relations laid before it in each FROM it was lifted out of, which it cannot read.
    laid: Vec<Laid>,
    /// Each JOIN … USING's alias, a relation of the columns the join merges.
    aliases: Vec<Node>,
    /// The domain each of its own columns is of, by its place, where it is of one.
    domains: Vec<Option<String>>,
}

impl From {
    /// Each relation it reads, and each USING alias's, by which a name finds one.
    fn named_leaves(&self) -> Vec<&Node> {
        let mut leaves = Vec::new();
        for n in &self.items {
            n.leaves(&mut leaves);
        }
        leaves.extend(&self.aliases);
        leaves
    }

    /// The refusal of a qualifier `q` no relation of the FROM answers to, in PostgreSQL's words:
    /// an invalid reference where it names a relation its alias hides (a table by its schema and
    /// name, or by its name alone where the search path finds it; a WITH query by its name), or a
    /// subquery written without an alias, here or in a query around it, or a relation inside a join
    /// its alias hides, or one laid before it in a FROM it was lifted out of, or one of the query
    /// around it laid before the join whose ON holds it, each of these four with the entry it
    /// found; else, for a reference by schema and name, an invalid reference where a relation goes
    /// by its name, with that entry; else a missing entry. A relation its alias hides is named in
    /// a HINT where the alias is another name, else as the entry found.
    fn no_entry(&self, catalog: &Catalog, q: &str) -> Error {
        let relation = pipeline::relation_named(q);
        // A reference by schema and name finds the table of that full name alone.
        let by_schema = q.strip_prefix(pipeline::TABLE);
        let finds = |table: &str| match by_schema {
            Some(full) => crate::oids::full(table) == full,
            None => crate::catalog::found_by_qualifier(table, q),
        };
        let entry = |name: &str| {
            Error::new(format!(
                "invalid reference to FROM-clause entry for table \"{relation}\"\nDETAIL:  \
                 There is an entry for table \"{name}\", but it cannot be referenced from this \
                 part of the query."
            ))
        };
        let unnamed = q == UNNAMED_WRITTEN
            && self.columns.iter().any(|c| {
                c.qualifier
                    .as_deref()
                    .is_some_and(|x| pipeline::unmarked(x).starts_with(UNNAMED))
            });
        if unnamed {
            return entry(q);
        }
        let mut leaves = Vec::new();
        for n in &self.items {
            n.leaves(&mut leaves);
        }
        let hidden = leaves.iter().find_map(|l| match &l.what {
            What::Table {
                table, qualifier, ..
            } => (qualifier != q && finds(&catalog.tables[*table].name)).then_some(qualifier),
            What::Made { name, qualifier } => {
                (qualifier != q && by_schema.is_none() && apart::written(name) == q)
                    .then_some(qualifier)
            }
            _ => None,
        });
        match hidden {
            Some(alias) if alias == relation => return entry(alias),
            Some(alias) => {
                return Error::new(format!(
                    "invalid reference to FROM-clause entry for table \"{relation}\"\nHINT:  \
                     Perhaps you meant to reference the table alias \"{alias}\"."
                ))
            }
            None => {}
        }
        let inside = self.hidden.iter().find(|(name, table)| {
            name == q || table.as_deref().is_some_and(finds)
        });
        let spread = spread(&self.laid);
        let laid = spread
            .iter()
            .find(|l| l.name == q || l.table.as_deref().is_some_and(finds));
        let goes_by = by_schema.is_some()
            && leaves
                .iter()
                .any(|l| l.leaf_named() == Some(relation));
        match (inside, laid) {
            (Some((name, _)), _) => entry(name),
            (None, Some(l)) if l.lateral => Error::new(format!(
                "{}\nHINT:  To reference that table, you must mark this subquery with LATERAL.",
                entry(&l.name)
            )),
            (None, Some(l)) => entry(&l.name),
            (None, None) if goes_by || self.unseen.iter().any(|u| u == relation) => {
                entry(relation)
            }
            (None, None) => Error::new(format!(
                "missing FROM-clause entry for table \"{relation}\""
            )),
        }
    }

    /// The refusal of a column name no column of the FROM answers to, under its qualifier `q` where
    /// it has one, in PostgreSQL's words: where tables laid before it in a FROM it was lifted out of
    /// (of that name, where qualified) hold a column of that name, that it cannot be read from here.
    fn no_column(&self, catalog: &Catalog, q: Option<&str>, n: &str) -> Error {
        let q = q.map(|q| match q.starts_with(pipeline::TABLE) {
            true => pipeline::relation_named(q),
            false => q,
        });
        let missing = match q {
            Some(q) => format!("column {q}.{n} does not exist"),
            None => format!("column \"{n}\" does not exist"),
        };
        let spread = spread(&self.laid);
        let holding: Vec<&Laid> = spread
            .iter()
            .filter(|l| q.is_none_or(|q| l.name == q))
            .filter(|l| {
                if l.table.is_none() && l.name.starts_with(ARM) {
                    return l.renames.iter().any(|r| r == n);
                }
                let Some(t) = l.table.as_deref().and_then(|t| table_of(catalog, t).ok()) else {
                    return false;
                };
                let t = &catalog.tables[t];
                stored(t)
                    .enumerate()
                    .any(|(k, c)| l.renames.get(k).unwrap_or(&t.columns[c].name) == n)
            })
            .collect();
        match holding.as_slice() {
            [] => Error::new(format!(
                "{missing}{}",
                super::hint::column_hint(&self.in_reach(), q, n).unwrap_or_default()
            )),
            [l] => Error::new(format!(
                "{missing}\nDETAIL:  \
                 There is a column named \"{n}\" in table \"{}\", but it cannot be \
                 referenced from this part of the query.{}",
                l.name,
                match l.lateral {
                    true => {
                        "\nHINT:  To reference that column, you must mark this subquery with \
                         LATERAL."
                    }
                    false => "",
                }
            )),
            _ => Error::new(format!(
                "{missing}\nDETAIL:  \
                 There are columns named \"{n}\", but they are in tables that cannot be \
                 referenced from this part of the query.{}",
                match q {
                    Some(_) => "",
                    None => "\nHINT:  Try using a table-qualified name.",
                }
            )),
        }
    }

    /// The relations in reach of a reference, here and in the queries around it, each by the name
    /// it goes by with its columns' names, a USING's merged columns and the system columns apart.
    fn in_reach(&self) -> Vec<(String, Vec<String>)> {
        let mut out: Vec<(String, Vec<String>)> = Vec::new();
        for c in &self.columns {
            let Some(q) = c.qualifier.as_deref() else {
                continue;
            };
            if q.trim_start_matches(pipeline::OUTER).starts_with(MERGED)
                || matches!(c.name.as_str(), "ctid" | "tableoid")
            {
                continue;
            }
            let name = pipeline::unmarked(q);
            match out.iter_mut().find(|(r, _)| r == name) {
                Some((_, cs)) => cs.push(c.name.clone()),
                None => out.push((name.to_string(), vec![c.name.clone()])),
            }
        }
        out
    }

    fn typed(&self) -> Vec<TypedColumn> {
        self.columns
            .iter()
            .map(|c| (c.qualifier.clone(), c.name.clone(), c.ty))
            .collect()
    }

    fn frame_columns(&self, at: usize, width: usize) -> Columns {
        self.columns[at..at + width]
            .iter()
            .map(|c| (c.qualifier.clone(), c.name.clone()))
            .collect()
    }

    fn star(&self) -> Vec<usize> {
        self.items.iter().flat_map(|n| n.star.clone()).collect()
    }
}

/// What laying a FROM out reads: the catalog, the steps made before, the step's functions and
/// LATERAL subqueries, and the columns of the query around it, where it is a subquery's.
struct Laying<'a> {
    catalog: &'a Catalog,
    made: &'a Steps,
    calls: &'a [Call],
    laterals: &'a [(Query, super::subqueries::Kept)],
    /// The places among `laterals` of the joins named by an alias.
    joined: &'a [usize],
    asked: Asked<'a>,
    casings: &'a Casings,
    outer: Option<&'a Outer<'a>>,
    release: u8,
    columns: Vec<Col>,
    /// Whether the step names a system column, which each table of it then holds past its own.
    systems: bool,
    /// Whether the step may read the whole row of a relation an outer join leaves NULL, which a
    /// relation with no column of its own to tell it then holds past its own.
    telling: bool,
    /// Whether an outer join over the relation being laid may leave it NULL.
    under: bool,
    /// The refusal of each column of the FROM a statement may not ask, by its place.
    refused: HashMap<usize, String>,
    /// Each JOIN … USING's alias, a relation of the columns the join merges.
    aliases: Vec<Node>,
    /// The domain each column laid is of, by its place, where it is of one.
    domains: Vec<Option<String>>,
}

impl Laying<'_> {
    fn factor(&mut self, t: &TableFactor) -> Result<Node> {
        let mut node = self.factor_of(t)?;
        self.domains_laid(&node);
        // A derived table's, a function's or a LATERAL subquery's row: a column past its own, true
        // on each of its rows, NULL where an outer join left it NULL.
        let untold = matches!(
            node.what,
            What::Made { .. } | What::Call { .. } | What::Lateral { .. }
        );
        if self.telling && self.under && untold {
            self.columns.push(Col {
                qualifier: node.leaf_named().map(str::to_string),
                name: TOLD.to_string(),
                ty: Some(ColumnType::Boolean),
                carried: Carried::None,
            });
            node.width += 1;
            node.told = true;
        }
        Ok(node)
    }

    fn factor_of(&mut self, t: &TableFactor) -> Result<Node> {
        let at = self.columns.len();
        let TableFactor::Table {
            name,
            alias,
            sample,
            ..
        } = t
        else {
            let TableFactor::NestedJoin {
                table_with_joins, ..
            } = t
            else {
                return Err(Error::new(format!("{t} is not read in FROM")));
            };
            return self.item(table_with_joins);
        };
        let n = crate::catalog::object_name(name);
        let qualifier = |default: &str| {
            alias
                .as_ref()
                .map(|a| crate::catalog::ident(&a.name))
                .unwrap_or_else(|| default.rsplit('.').next().unwrap_or(default).to_string())
        };
        let renames = renames_of(alias)?;
        if let Some(i) = n.strip_prefix(CALLED) {
            let call = self.calls[i.parse::<usize>().unwrap()].clone();
            return self.call(call, alias, renames);
        }
        if let Some(i) = n.strip_prefix(LATERAL) {
            return self.lateral(i.parse::<usize>().unwrap(), alias, renames);
        }
        let (what, cols): (What, Vec<Col>) = if let Some(m) = self.made.get(&n) {
            let q = qualifier(&n);
            // A catalog table's refusals, or those of the view a step was lifted from.
            let refusals = match m.refused.is_empty() {
                true => super::sysviews::refused_of(&n),
                false => m.refused.clone(),
            };
            for (i, r) in refusals.iter().enumerate() {
                if let Some(r) = r {
                    self.refused.insert(at + i, r.clone());
                }
            }
            let cols = m
                .rel
                .names
                .iter()
                .zip(&m.types)
                .zip(&m.carried)
                .map(|((c, t), k)| Col {
                    qualifier: Some(q.clone()),
                    name: match c.as_str() {
                        crate::hierarchy::TABLEOID => "tableoid".to_string(),
                        crate::hierarchy::CTID => "ctid".to_string(),
                        _ => c.clone(),
                    },
                    ty: *t,
                    carried: k.clone(),
                })
                .collect();
            (
                What::Made {
                    name: n.clone(),
                    qualifier: q,
                },
                cols,
            )
        } else {
            let ti = table_of(self.catalog, &n)?;
            let table = &self.catalog.tables[ti];
            let q = qualifier(&table.name);
            // A table named without an alias answers by its schema and name too.
            let marked = match alias {
                None => format!("{q}{}{}", pipeline::TABLE, crate::oids::full(&table.name)),
                Some(_) => q.clone(),
            };
            let carried = Casings::of_table(table, &self.catalog.collations);
            let carried = carried.relation(&table.name).unwrap_or_default();
            let cols = stored(table)
                .map(|c| Col {
                    qualifier: Some(marked.clone()),
                    name: table.columns[c].name.clone(),
                    ty: Some(table.columns[c].ty),
                    carried: carried
                        .iter()
                        .find(|(m, _)| *m == table.columns[c].name)
                        .map_or(Carried::None, |(_, k)| k.clone()),
                })
                .collect();
            (
                What::Table {
                    table: ti,
                    qualifier: q,
                    aliased: alias.is_some(),
                    sample: sample.as_ref().map(|k| match k {
                        sqlparser::ast::TableSampleKind::AfterTableAlias(s)
                        | sqlparser::ast::TableSampleKind::BeforeTableAlias(s) => s.to_string(),
                    }),
                },
                cols,
            )
        };
        let mut cols = cols;
        // The columns its indexes key expressions in and the number a table with no column of a
        // B-tree lies along are past its own, in no star.
        let starred = match &what {
            What::Table { table, .. } => {
                let t = &self.catalog.tables[*table];
                stored(t).filter(|&c| c < t.own_columns().len()).count()
            }
            // A table's subtree's rows: their `tableoid` and `ctid` past its columns, and what a
            // locking question reads of them, in no star.
            What::Made { name, .. } => self.made[name]
                .rel
                .names
                .iter()
                .filter(|c| ![crate::hierarchy::TABLEOID, crate::hierarchy::CTID].contains(&c.as_str()))
                .filter(|c| !c.starts_with(crate::hierarchy::LOCKED))
                .count(),
            _ => cols.len(),
        };
        // JSON_ARRAY's query returns one column.
        if alias.as_ref().is_some_and(|a| a.name.value == super::sqljson::made::QUERY) && starred != 1 {
            return Err(Error::coded("42601", "subquery must return only one column"));
        }
        if renames.len() > starred {
            return Err(Error::new(format!(
                "table \"{}\" has {} columns available but {} columns specified",
                alias.as_ref().map(|a| a.name.value.clone()).unwrap_or(n),
                starred,
                renames.len()
            )));
        }
        for (c, r) in cols.iter_mut().zip(&renames) {
            c.name = r.clone();
        }
        // A table's system columns, past its own, in no star.
        if let (
            true,
            What::Table {
                table,
                qualifier,
                aliased,
                ..
            },
        ) = (self.systems, &what)
        {
            let qualifier = match aliased {
                false => format!(
                    "{qualifier}{}{}",
                    pipeline::TABLE,
                    crate::oids::full(&self.catalog.tables[*table].name)
                ),
                true => qualifier.clone(),
            };
            for (name, ty) in [("ctid", ColumnType::Tid), ("tableoid", ColumnType::Oid)] {
                cols.push(Col {
                    qualifier: Some(qualifier.clone()),
                    name: name.to_string(),
                    ty: Some(ty),
                    carried: Carried::None,
                });
            }
        }
        let width = cols.len();
        self.columns.extend(cols);
        Ok(Node {
            what,
            at,
            width,
            star: (at..at + starred).collect(),
            told: false,
        })
    }

    /// A function's rows: of each function of the call, one column of its type, named by its one
    /// OUT parameter, else by the alias where it is the call's only function, else by the function,
    /// or its record's fields each a column; and its ordinality after, where asked. The call is
    /// named by the alias, else by its first function. A bare reference to that name reads the
    /// column of a lone function of a scalar with no ordinality, as PostgreSQL reads its whole row.
    fn call(
        &mut self,
        mut call: Call,
        alias: &Option<TableAlias>,
        renames: Vec<String>,
    ) -> Result<Node> {
        let at = self.columns.len();
        let typed: Vec<TypedColumn> = self
            .columns
            .iter()
            .chain(self.outer.iter().flat_map(|o| o.columns.iter()))
            .map(|c| (c.qualifier.clone(), c.name.clone(), c.ty))
            .collect();
        // Its arguments' scalar subqueries typed by their one column.
        let seeded = {
            let cols: Vec<Col> = self
                .columns
                .iter()
                .chain(self.outer.iter().flat_map(|o| o.columns.iter()))
                .cloned()
                .collect();
            let exprs: Vec<&Expr> = call.functions.iter().map(|c| &c.expr).collect();
            let of = super::subqueries::Plans::of_exprs;
            of(self.asked, &exprs, &cols, self.made, self.casings)?.1
        };
        let mut typing = typed::Typing {
            columns: &typed,
            release: self.release,
            types: seeded,
        };
        let first = match call.functions.first().map(|c| &c.expr) {
            Some(Expr::Function(f)) => called_name(f),
            _ => unreachable!("a call"),
        };
        let q = alias
            .as_ref()
            .map(|a| crate::catalog::ident(&a.name))
            .unwrap_or_else(|| first.clone());
        let lone = call.functions.len() == 1;
        let whole = lone && !call.ordinality;
        // Each function typed, its refusal first, then a list beside the call where it writes one
        // of its own, as PostgreSQL's transformRangeFunction meets them.
        let mut types = Vec::with_capacity(call.functions.len());
        let mut unnested = Vec::with_capacity(call.functions.len());
        for c in &call.functions {
            let Expr::Function(f) = &c.expr else {
                unreachable!("a call")
            };
            let name = pipeline::function_name(f);
            // ROW, which 18.6's grammar takes for no function in FROM, and a window function, refused
            // in its words.
            let row = |i: &Ident| i.quote_style.is_none() && i.value.eq_ignore_ascii_case("row");
            if matches!(f.name.0.as_slice(), [ObjectNamePart::Identifier(i)] if row(i)) {
                return Err(Error::coded("42601", "syntax error at or near \"(\""));
            }
            if super::own::window_only(&name, self.release) && f.within_group.is_empty() {
                return Err(Error::coded(
                    "42809",
                    format!("window function {name} requires an OVER clause"),
                ));
            }
            // A function named in its schema is named so in its refusals.
            let ty = typing.type_of(&c.expr).map_err(|e| {
                let written = crate::catalog::object_name(&f.name);
                match e.0.strip_prefix(&format!("function {name}(")) {
                    Some(rest) if f.name.0.len() > 1 => {
                        let words = format!("function {written}({rest}");
                        match e.sqlstate() {
                            Some(code) => Error::coded(code, words),
                            None => Error::new(words),
                        }
                    }
                    _ => e,
                }
            })?;
            // An aggregate refused as 18.6's parser refuses one in FROM.
            if pipeline::is_aggregate(&name) {
                return Err(Error::coded(
                    "42803",
                    "aggregate functions are not allowed in functions in FROM",
                ));
            }
            if c.defined.is_some() && call.listed.is_some() {
                return Err(Error::coded(
                    "42601",
                    "multiple column definition lists are not allowed for the same function",
                ));
            }
            // unnest of an array of row constructors' records returns `record` itself, as 18.6
            // resolves its result from its argument, so it takes a column definition list.
            let mut records = false;
            if name == "unnest" {
                if let sqlparser::ast::FunctionArguments::List(l) = &f.args {
                    for a in &l.args {
                        if let sqlparser::ast::FunctionArg::Unnamed(
                            sqlparser::ast::FunctionArgExpr::Expr(e),
                        ) = a
                        {
                            records |= typing.type_of(e)?.and_then(typed::element_of).is_some_and(
                                |t| {
                                    pipeline::anonymous_record(t)
                                        || crate::composed::shapes(t).is_some()
                                },
                            );
                        }
                    }
                }
            }
            unnested.push(records);
            types.push(ty);
        }
        if let Some(listed) = call.listed.take() {
            if !lone {
                return Err(Error::coded("42601", match call.rows_from {
                    true => "ROWS FROM() with multiple functions cannot have a column definition \
                             list\nHINT:  Put a separate column definition list for each function \
                             inside ROWS FROM().",
                    false => "UNNEST() with multiple arguments cannot have a column definition \
                              list\nHINT:  Use separate UNNEST() calls inside ROWS FROM(), and \
                              attach a column definition list to each one.",
                }));
            }
            if call.ordinality {
                return Err(Error::coded(
                    "42601",
                    "WITH ORDINALITY cannot be used with a column definition list\nHINT:  Put the \
                     column definition list inside ROWS FROM().",
                ));
            }
            call.functions[0].defined = Some(listed);
        }
        let mut cols: Vec<Col> = Vec::new();
        let mut names = Vec::new();
        for ((c, ty), records) in call.functions.iter_mut().zip(types).zip(unnested) {
            let Expr::Function(f) = &c.expr else {
                unreachable!("a call")
            };
            let name = called_name(f);
            // A record of no type of its own takes its columns from a list, and only it takes one.
            let record_of_none = super::populate::RECORDS.contains(&name.as_str())
                || ty.is_some_and(super::own::record_of_none)
                || super::own::selected::records_of_none(f);
            let mut collated = None;
            let ty = match (&c.defined, record_of_none) {
                (Some(listed), true) => {
                    let (record, carried) = defined_record(listed, &self.catalog.collations)?;
                    c.record = Some(record);
                    collated = Some(carried);
                    Some(record)
                }
                (None, of_none) if of_none || records => {
                    return Err(Error::coded(
                        "42601",
                        "a column definition list is required for functions returning \"record\"",
                    ))
                }
                (Some(_), false) => {
                    return Err(Error::coded("42601", match ty.map(record_name) {
                        Some(Some(n)) if n == "record" => {
                            "a column definition list is redundant for a function with OUT \
                             parameters"
                        }
                        Some(Some(_)) => {
                            "a column definition list is redundant for a function returning a \
                             named composite type"
                        }
                        _ => {
                            "a column definition list is only allowed for functions returning \
                             \"record\""
                        }
                    }))
                }
                (None, _) => ty,
            };
            if !record_of_none && !pipeline::is_set_returning(&name) && !pipeline::gives_a_row(f) {
                return Err(Error::new(format!(
                    "{}: a function in FROM is read where it returns a set the snail makes",
                    c.expr
                )));
            }
            let fields = ty.and_then(record_fields);
            c.spread = fields.is_some();
            let before = cols.len();
            match fields {
                // A list's columns carry the collations it names.
                Some(fields) => cols.extend(fields.into_iter().enumerate().map(|(i, (n, t))| Col {
                    qualifier: Some(q.clone()),
                    name: n,
                    ty: Some(t),
                    carried: match &collated {
                        Some(carried) => carried[i].clone(),
                        None => carried_of(Some(t)),
                    },
                })),
                None => {
                    let named = match name.as_str() {
                        "json_array_elements"
                        | "json_array_elements_text"
                        | "jsonb_array_elements"
                        | "jsonb_array_elements_text" => "value".to_string(),
                        // The file's function of one named OUT parameter, by it.
                        _ if super::own::result_name(f).is_some() => {
                            super::own::result_name(f).unwrap_or_default()
                        }
                        _ if lone => alias
                            .as_ref()
                            .map(|a| crate::catalog::ident(&a.name))
                            .unwrap_or_else(|| name.clone()),
                        _ => name.clone(),
                    };
                    let qualifier = match whole {
                        true => format!("{}{q}", pipeline::SCALAR),
                        false => q.clone(),
                    };
                    cols.push(Col {
                        qualifier: Some(qualifier),
                        name: named,
                        ty,
                        carried: carried_of(ty),
                    });
                }
            }
            c.width = cols.len() - before;
            names.push(name);
        }
        if call.ordinality {
            cols.push(Col {
                qualifier: Some(q.clone()),
                name: "ordinality".into(),
                ty: Some(ColumnType::Int8),
                carried: Carried::None,
            });
        }
        if renames.len() > cols.len() {
            return Err(Error::new(format!(
                "table \"{q}\" has {} columns available but {} columns specified",
                cols.len(),
                renames.len()
            )));
        }
        // A plan cache's counts, which a snail has none of, refused by name where a statement
        // reads them.
        if names.iter().any(|n| n == "pg_prepared_statement") {
            for (i, c) in cols.iter().enumerate() {
                if super::prepared::PLAN_CACHE.contains(&c.name.as_str()) {
                    self.refused
                        .insert(at + i, super::prepared::plan_cache_refusal(&c.name));
                }
            }
        }
        for (c, r) in cols.iter_mut().zip(&renames) {
            c.name = r.clone();
        }
        let width = cols.len();
        self.columns.extend(cols);
        Ok(Node {
            what: What::Call { call, qualifier: q },
            at,
            width,
            star: (at..at + width).collect(),
            told: false,
        })
    }

    /// A LATERAL subquery's rows: the columns its question returns, read over tables holding no
    /// rows with the columns laid before it, and the query's around the step, as the query around
    /// it.
    fn lateral(
        &mut self,
        at: usize,
        alias: &Option<TableAlias>,
        renames: Vec<String>,
    ) -> Result<Node> {
        let place = self.columns.len();
        let kept = super::subqueries::Kept::default();
        let mut columns: Vec<Col> = self.columns.iter().map(marked).collect();
        if let Some(o) = self.outer {
            columns.extend(o.columns.iter().map(marked));
        }
        let outer = Outer {
            values: vec![Value::Null; columns.len()],
            columns: columns.into(),
            kept: &kept,
            clause: None,
            unseen: Vec::new(),
        };
        let empty = Empty(self.catalog);
        let asked = Asked {
            reads: &empty,
            ..self.asked
        };
        // Made over the domains of the columns before it, its question's kept for what reads it.
        let (columns, domains) = self.typed_around();
        let _around = typed::around_held(
            columns.into_iter().zip(domains).map(|((q, n, _), d)| (q, n, d)).collect(),
        );
        let question = typed::question_over(&outer);
        let (m, _) = made_by(
            asked,
            &self.laterals[at].0,
            self.made,
            self.casings,
            Some(&outer),
            &Accrued::default(),
        )?;
        let made_domains = question.made();
        drop(question);
        let qualifier = alias
            .as_ref()
            .map(|a| crate::catalog::ident(&a.name))
            .unwrap_or_else(|| format!("{UNNAMED}{at}"));
        // An inlined call's one column of no field: its name reads it, as its whole row.
        let marked = match m.rel.names == [pipeline::SCALAR.to_string()] {
            true => format!("{}{qualifier}", pipeline::SCALAR),
            false => qualifier.clone(),
        };
        let mut cols: Vec<Col> = m
            .rel
            .names
            .iter()
            .zip(&m.types)
            .zip(&m.carried)
            .map(|((n, t), k)| Col {
                qualifier: Some(marked.clone()),
                name: n.clone(),
                ty: *t,
                carried: k.clone(),
            })
            .collect();
        if renames.len() > cols.len() {
            let what = match self.joined.contains(&at) {
                true => "join expression",
                false => "table",
            };
            return Err(Error::new(format!(
                "{what} \"{qualifier}\" has {} columns available but {} columns specified",
                cols.len(),
                renames.len()
            )));
        }
        for (c, r) in cols.iter_mut().zip(&renames) {
            c.name = r.clone();
        }
        let width = cols.len();
        self.columns.extend(cols);
        self.domains.resize(place, None);
        self.domains.extend((0..width).map(|k| made_domains.as_ref().and_then(|d| d.get(k).cloned().flatten())));
        Ok(Node {
            what: What::Lateral { at, qualifier },
            at: place,
            width,
            star: (place..place + width).collect(),
            told: false,
        })
    }

    /// The domain each column of a relation just laid is of, beside those laid before it: a
    /// table's from its DDL, a step's as it was made, a function's where its call gives one (an
    /// element of an array of a domain, the file's function returning one); a LATERAL
    /// subquery's are laid with it.
    fn domains_laid(&mut self, node: &Node) {
        self.domains.resize(self.columns.len(), None);
        let set = |domains: &mut Vec<Option<String>>, at: usize, d: Option<String>| {
            if let Some(slot) = domains.get_mut(at) {
                *slot = d;
            }
        };
        match &node.what {
            What::Table { table, .. } => {
                let t = &self.catalog.tables[*table];
                for (k, c) in stored(t).enumerate() {
                    set(&mut self.domains, node.at + k, t.columns[c].domain.clone());
                }
            }
            What::Made { name, .. } => {
                for (k, d) in super::handed::step_domains(name).into_iter().flatten().enumerate() {
                    set(&mut self.domains, node.at + k, d);
                }
            }
            What::Call { call, .. } => {
                let (columns, domains) = self.typed_around();
                let held = typed::domains_held(domains);
                let mut at = node.at;
                let mut found = Vec::new();
                for c in &call.functions {
                    if !c.spread {
                        found.push((at, typed::domain_in(&c.expr, &columns)));
                    }
                    at += c.width;
                }
                drop(held);
                for (at, d) in found {
                    set(&mut self.domains, at, d);
                }
            }
            _ => {}
        }
    }

    /// The columns laid so far and those of the query around, with the domain each is of.
    fn typed_around(&self) -> (Vec<TypedColumn>, Vec<Option<String>>) {
        let mut typed: Vec<TypedColumn> = Vec::new();
        let mut domains = Vec::new();
        for (i, c) in self.columns.iter().enumerate() {
            typed.push((c.qualifier.clone(), c.name.clone(), c.ty));
            domains.push(self.domains.get(i).cloned().flatten());
        }
        for c in self.outer.iter().flat_map(|o| o.columns.iter()) {
            typed.push((c.qualifier.clone(), c.name.clone(), c.ty));
            domains.push(typed::around_domain(c.qualifier.as_deref(), &c.name));
        }
        (typed, domains)
    }

    /// The relation of a join's left side that a function's rows or a LATERAL subquery on its right
    /// side reads, by the name it goes by: the first whose columns a function's arguments name, or
    /// that a subquery cannot be made without.
    fn lateral_reads(&self, left: &Node, right: &Node) -> Option<String> {
        let mut lefts = Vec::new();
        left.leaves(&mut lefts);
        let mut rights = Vec::new();
        right.leaves(&mut rights);
        let holding = |p: usize| lefts.iter().find(|l| l.at <= p && p < l.at + l.width);
        for r in rights {
            match &r.what {
                What::Call { call, .. } => {
                    let before = &self.columns[..r.at];
                    for c in &call.functions {
                        let mut read = Vec::new();
                        pipeline::columns_read(&c.expr, &mut read);
                        for (q, n) in &read {
                            let found = pipeline::naming(
                                before
                                    .iter()
                                    .map(|c| (c.qualifier.as_deref(), c.name.as_str())),
                                q.as_deref(),
                                n,
                            );
                            if let Some(l) = found.first().and_then(|&p| holding(p)) {
                                return l.leaf_named().map(str::to_string);
                            }
                        }
                    }
                }
                What::Lateral { at, .. } => {
                    if self.made_without(*at, r.at, left.at..left.at + left.width) {
                        continue;
                    }
                    for l in &lefts {
                        if !self.made_without(*at, r.at, l.at..l.at + l.width) {
                            return l.leaf_named().map(str::to_string);
                        }
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// Whether the LATERAL subquery at `at`, laid at `place`, is made with the columns laid before
    /// it at `hidden` left out.
    fn made_without(&self, at: usize, place: usize, hidden: std::ops::Range<usize>) -> bool {
        let kept = super::subqueries::Kept::default();
        let mut columns: Vec<Col> = self.columns[..place]
            .iter()
            .enumerate()
            .filter(|(i, _)| !hidden.contains(i))
            .map(|(_, c)| marked(c))
            .collect();
        if let Some(o) = self.outer {
            columns.extend(o.columns.iter().map(marked));
        }
        let outer = Outer {
            values: vec![Value::Null; columns.len()],
            columns: columns.into(),
            kept: &kept,
            clause: None,
            unseen: Vec::new(),
        };
        let empty = Empty(self.catalog);
        let asked = Asked {
            reads: &empty,
            ..self.asked
        };
        let query = &self.laterals[at].0;
        made_by(asked, query, self.made, self.casings, Some(&outer), &Accrued::default()).is_ok()
    }

    /// A FROM item: its first relation, then each joined to it in turn.
    fn item(&mut self, item: &TableWithJoins) -> Result<Node> {
        use JoinOperator as J;
        // Whether a join leaves its left side, or its right, NULL where nothing meets it.
        let nulls_left = |j: &sqlparser::ast::Join| {
            matches!(j.join_operator, J::Right(_) | J::RightOuter(_) | J::FullOuter(_))
        };
        let nulls_right = |j: &sqlparser::ast::Join| {
            matches!(j.join_operator, J::Left(_) | J::LeftOuter(_) | J::FullOuter(_))
        };
        let around = self.under;
        self.under = around || item.joins.iter().any(nulls_left);
        let first = self.factor(&item.relation);
        self.under = around;
        let mut node = first?;
        for (k, j) in item.joins.iter().enumerate() {
            self.under = around || nulls_right(j) || item.joins[k + 1..].iter().any(nulls_left);
            let right = self.factor(&j.relation);
            self.under = around;
            let right = right?;
            let (kind, constraint) = match &j.join_operator {
                JoinOperator::Join(c) | JoinOperator::Inner(c) => (Kind::Inner, c),
                JoinOperator::CrossJoin(c) => (Kind::Cross, c),
                JoinOperator::Left(c) | JoinOperator::LeftOuter(c) => (Kind::Left, c),
                JoinOperator::Right(c) | JoinOperator::RightOuter(c) => (Kind::Right, c),
                JoinOperator::FullOuter(c) => (Kind::Full, c),
                other => {
                    return Err(Error::new(format!(
                        "{} is not read",
                        format!("{other:?}").split('(').next().unwrap_or_default()
                    )))
                }
            };
            let on = match constraint {
                JoinConstraint::On(e) if kind != Kind::Cross => Some(e.clone()),
                _ => None,
            };
            let (using, alias) = match constraint {
                JoinConstraint::On(_) if kind != Kind::Cross => (Vec::new(), None),
                JoinConstraint::None if kind == Kind::Cross => (Vec::new(), None),
                JoinConstraint::Using(names) => super::spelled::using_list(names),
                JoinConstraint::Natural => {
                    let left = self.visible(&node);
                    let right = self.visible(&right);
                    (
                        left.into_iter()
                            .filter(|n| right.contains(n))
                            .collect::<Vec<_>>(),
                        None,
                    )
                }
                _ => return Err(Error::new("a JOIN is read with its ON, USING or NATURAL")),
            };
            // NATURAL with no column in common is a cross join.
            let kind = match (kind, &constraint, using.is_empty(), &on) {
                (Kind::Inner, JoinConstraint::Natural, true, None) => Kind::Cross,
                (k, _, _, _) => k,
            };
            node = self.join(node, right, kind, on, &using)?;
            if let Some(alias) = alias {
                self.using_alias(&node, alias);
            }
        }
        Ok(node)
    }

    /// A JOIN … USING's alias: its merged columns go by it, and it names a relation of them.
    fn using_alias(&mut self, join: &Node, alias: String) {
        let What::Join { merged, .. } = &join.what else {
            return;
        };
        let star: Vec<usize> = merged.iter().map(|m| m.at).collect();
        for &p in &star {
            self.columns[p].qualifier = Some(alias.clone());
        }
        self.aliases.push(Node {
            what: What::Made {
                name: String::new(),
                qualifier: alias,
            },
            at: star.first().copied().unwrap_or(join.at),
            width: star.len(),
            star,
            told: false,
        });
    }

    /// The names a bare reference finds in a node's columns, each once, in order.
    fn visible(&self, n: &Node) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for c in &self.columns[n.at..n.at + n.width] {
            if !c
                .qualifier
                .as_deref()
                .is_some_and(|q| q.starts_with(MERGED))
                && !out.contains(&c.name)
                && c.name != crate::catalog::ARRIVAL
                && c.name != TOLD
            {
                out.push(c.name.clone());
            }
        }
        out
    }

    /// The one column of a node a bare name finds, for a USING: refused as PostgreSQL refuses where
    /// it finds none or two.
    fn using_column(&self, n: &Node, name: &str, side: &str) -> Result<usize> {
        let found = pipeline::naming(
            self.columns[n.at..n.at + n.width]
                .iter()
                .map(|c| (c.qualifier.as_deref(), c.name.as_str())),
            None,
            name,
        );
        match found.as_slice() {
            [i] => Ok(n.at + i),
            [] => Err(Error::new(format!(
                "column \"{name}\" specified in USING clause does not exist in {side} table"
            ))),
            _ => Err(Error::new(format!(
                "common column name \"{name}\" appears more than once in {side} table"
            ))),
        }
    }

    fn join(
        &mut self,
        left: Node,
        right: Node,
        kind: Kind,
        on: Option<Expr>,
        using: &[String],
    ) -> Result<Node> {
        let at = left.at;
        // A LATERAL right side of a RIGHT or FULL JOIN reads nothing of its left side, and an ON
        // holds no aggregate of the step's own nor a window: each refused as PostgreSQL's parser
        // refuses it.
        if matches!(kind, Kind::Right | Kind::Full) {
            if let Some(name) = self.lateral_reads(&left, &right) {
                return Err(Error::new(format!(
                    "invalid reference to FROM-clause entry for table \"{name}\"\nDETAIL:  \
                     The combining JOIN type must be INNER or LEFT for a LATERAL reference."
                )));
            }
        }
        if let Some(e) = &on {
            let typed: Vec<TypedColumn> = self
                .columns
                .iter()
                .chain(self.outer.iter().flat_map(|o| o.columns.iter()))
                .map(|c| (c.qualifier.clone(), c.name.clone(), c.ty))
                .collect();
            pipeline::no_own_calls(e, &typed, "JOIN conditions")?;
        }
        // An ON holding a subquery is checked once its subqueries are read.
        if let (Kind::Full, Some(e)) = (kind, &on) {
            let mut found = Vec::new();
            pipeline::subqueries_in(e, &mut found);
            if found.is_empty() && !hashable(&self.columns, &left, &right, e, &|_| &[]) {
                return Err(Error::new(FULL_UNMET));
            }
        }
        let mut merged = Vec::new();
        let mut hidden = Vec::new();
        for (k, name) in using.iter().enumerate() {
            if using[..k].contains(name) {
                return Err(Error::new(format!(
                    "column name \"{name}\" appears more than once in USING clause"
                )));
            }
            let l = self.using_column(&left, name, "left")?;
            let r = self.using_column(&right, name, "right")?;
            let ty = match (self.columns[l].ty, self.columns[r].ty) {
                (Some(a), Some(b)) => Some(typed::common_type(&[Some(a), Some(b)], "JOIN/USING")?),
                (a, b) => a.or(b),
            };
            let carried = match (&self.columns[l].carried, &self.columns[r].carried) {
                (a, b) if a == b => a.clone(),
                (Carried::None, b) => b.clone(),
                (a, Carried::None) => a.clone(),
                _ => Carried::Unsettled,
            };
            merged.push((l, r, ty, carried, name.clone()));
            hidden.extend([l, r]);
        }
        for &i in &hidden {
            let q = self.columns[i].qualifier.clone().unwrap_or_default();
            self.columns[i].qualifier = Some(format!("{MERGED}{}", q.trim_start_matches(MERGED)));
        }
        let mut star: Vec<usize> = Vec::new();
        let mut made = Vec::new();
        for (l, r, ty, carried, name) in merged {
            let place = self.columns.len();
            self.columns.push(Col {
                qualifier: None,
                name,
                ty,
                carried,
            });
            star.push(place);
            made.push(Merged {
                at: place,
                left: l,
                right: r,
                ty,
                coerced: (self.columns[l].ty != ty, self.columns[r].ty != ty),
            });
        }
        star.extend(left.star.iter().filter(|i| !hidden.contains(i)));
        star.extend(right.star.iter().filter(|i| !hidden.contains(i)));
        let width = self.columns.len() - at;
        Ok(Node {
            what: What::Join {
                left: Box::new(left),
                right: Box::new(right),
                kind,
                on,
                merged: made,
            },
            at,
            width,
            star,
            told: false,
        })
    }
}

/// PostgreSQL's refusal of a FULL JOIN whose ON it cannot meet the rows by.
const FULL_UNMET: &str =
    "FULL JOIN is only supported with merge-joinable or hash-joinable join conditions";

/// Whether a FULL JOIN's ON is one PostgreSQL meets the rows by: true, or holding an = between
/// an expression of the left side's columns alone and one of the right side's. A subquery stands on
/// the side of each column `read_by` gives it, the places among the two sides' of those it cannot
/// be read without; one reading neither side stands on none. A column of the query around the join,
/// one value for the row that asks, stands on no side.
fn hashable<'p>(
    columns: &[Col],
    left: &Node,
    right: &Node,
    on: &Expr,
    read_by: &dyn Fn(&Expr) -> &'p [usize],
) -> bool {
    if matches!(on, Expr::Value(v) if v.value == sqlparser::ast::Value::Boolean(true)) {
        return true;
    }
    let both = left.width + right.width;
    let side = |e: &Expr| -> Option<bool> {
        let mut read = Vec::new();
        pipeline::columns_read(e, &mut read);
        let mut sides: Vec<Option<bool>> = read
            .iter()
            .filter_map(|(q, n)| {
                match pipeline::naming(
                    columns[left.at..right.at + right.width]
                        .iter()
                        .map(|c| (c.qualifier.as_deref(), c.name.as_str())),
                    q.as_deref(),
                    n,
                )
                .as_slice()
                {
                    [] => None,
                    [i] => Some(Some(*i < left.width)),
                    _ => Some(None),
                }
            })
            .collect();
        let mut subqueries = Vec::new();
        pipeline::subqueries_in(e, &mut subqueries);
        for s in subqueries {
            sides.extend(
                read_by(s)
                    .iter()
                    .filter(|&&i| i < both)
                    .map(|&i| Some(i < left.width)),
            );
        }
        let first = (*sides.first()?)?;
        sides.iter().all(|s| *s == Some(first)).then_some(first)
    };
    let mut cs = Vec::new();
    conjuncts(on, &mut cs);
    cs.into_iter().any(|c| match c {
        Expr::BinaryOp {
            left: a,
            op: BinaryOperator::Eq,
            right: b,
        } => matches!((side(a), side(b)), (Some(x), Some(y)) if x != y),
        _ => false,
    })
}

/// The fields of a record type, each with its type.
fn record_fields(ty: ColumnType) -> Option<Vec<(String, ColumnType)>> {
    let ColumnType::Composed(r) = ty else {
        return None;
    };
    match r.def() {
        crate::composed::Composed::Record { fields, .. } => {
            Some(fields.iter().map(|f| (f.name.clone(), f.ty)).collect())
        }
        _ => None,
    }
}

/// The name of a record type: `record` for one of no name, a function's OUT parameters among them.
fn record_name(ty: ColumnType) -> Option<String> {
    let ColumnType::Composed(r) = ty else {
        return None;
    };
    match r.def() {
        crate::composed::Composed::Record { name, .. } => Some(name.clone()),
        _ => None,
    }
}

/// The anonymous record a column definition list makes, and the collation each of its columns
/// carries: each column of the type it names, as a cast names it, refused where none has the name,
/// and where it is written SETOF; under the collation its COLLATE names, refused where none has the
/// name and where its type takes none, else its type's. Each column refused in its turn, as
/// PostgreSQL's addRangeTableEntryForFunction reads them; then no name twice.
fn defined_record(
    listed: &[Defined],
    declared: &[crate::catalog::Collation],
) -> Result<(ColumnType, Vec<Carried>)> {
    let mut fields: Vec<crate::composed::Field> = Vec::with_capacity(listed.len());
    let mut carried = Vec::with_capacity(listed.len());
    for Defined {
        name,
        ty: dt,
        setof,
        collation,
    } in listed
    {
        if *setof {
            return Err(Error::coded(
                "42P16",
                format!("column \"{name}\" cannot be declared SETOF"),
            ));
        }
        if matches!(dt, DataType::Custom(n, a) if a.is_empty() && crate::catalog::object_name(n) == "record")
        {
            return Err(Error::coded("42809", "record type has not been registered"));
        }
        let ty = crate::catalog::held_type(dt)
            .ok()
            .or_else(|| crate::composed::resolve(dt))
            .ok_or_else(|| {
                let written = match dt {
                    DataType::Custom(n, _) => crate::catalog::object_name(n),
                    other => other.to_string(),
                };
                Error::new(format!("type \"{written}\" does not exist"))
            })?;
        carried.push(match collation {
            Some(c) => {
                crate::catalog::collation_casing(c, declared)?;
                if !super::collate::collatable(ty) {
                    return Err(Error::new(format!(
                        "collations are not supported by type {}",
                        ty.pg_name()
                    )));
                }
                Carried::Named(super::collate::named(c))
            }
            None => carried_of(Some(ty)),
        });
        fields.push(crate::composed::Field::new(name, ty));
    }
    for (i, f) in fields.iter().enumerate() {
        if fields[..i].iter().any(|g| g.name == f.name) {
            return Err(Error::coded(
                "42701",
                format!("column name \"{}\" specified more than once", f.name),
            ));
        }
    }
    let record = crate::composed::type_of(crate::composed::Composed::Record {
        name: "record".into(),
        fields,
    });
    Ok((record, carried))
}

/// The collation a value of a type carries where nothing names one: the database's, for a string.
fn carried_of(ty: Option<ColumnType>) -> Carried {
    match ty {
        Some(ColumnType::Name) => Carried::Named("C".into()),
        Some(t) if super::collate::collatable(t) => Carried::Named(super::collate::DEFAULT.into()),
        _ => Carried::None,
    }
}

/// Whether an expression is a ctid, alone or qualified.
fn is_ctid(e: &Expr) -> bool {
    match e {
        Expr::Identifier(i) => crate::catalog::ident(i) == "ctid",
        Expr::CompoundIdentifier(p) => p.last().is_some_and(|i| crate::catalog::ident(i) == "ctid"),
        Expr::Nested(x) => is_ctid(x),
        _ => false,
    }
}

/// A comparison of a ctid with a value from outside the statement: anything that reads no ctid, a
/// literal, a parameter, a value a table holds or a subquery reading none among them. A ctid is a
/// row's address in the generation its statement reads, and a prune moves a live row to another
/// block, where PostgreSQL's VACUUM never moves one: a ctid kept from an earlier statement names
/// another row.
fn ctid_from_outside(e: &Expr) -> Option<String> {
    use sqlparser::ast::BinaryOperator as B;
    let mut bad = None;
    crate::ddl::each_expr(e, &mut |x| {
        let sides: Vec<&Expr> = match x {
            Expr::BinaryOp {
                left,
                op: B::Eq | B::NotEq | B::Lt | B::LtEq | B::Gt | B::GtEq,
                right,
            }
            | Expr::AnyOp { left, right, .. }
            | Expr::AllOp { left, right, .. } => vec![left, right],
            Expr::InList { expr, list, .. } => std::iter::once(expr.as_ref()).chain(list).collect(),
            Expr::Between {
                expr, low, high, ..
            } => vec![expr, low, high],
            Expr::InSubquery { expr, subquery, .. } => {
                if is_ctid(expr) && !reads_ctid(subquery.as_ref()) && bad.is_none() {
                    bad = Some(x.to_string());
                }
                return;
            }
            _ => return,
        };
        let with = sides.iter().filter(|s| reads_ctid(**s)).count();
        if sides.iter().any(|s| is_ctid(s)) && with < sides.len() && bad.is_none() {
            bad = Some(x.to_string());
        }
    });
    bad
}

/// Whether anything inside a node, at any level, reads a ctid.
fn reads_ctid<V: sqlparser::ast::Visit>(v: &V) -> bool {
    sqlparser::ast::visit_expressions(v, |y| match is_ctid(y) {
        true => std::ops::ControlFlow::Break(()),
        false => std::ops::ControlFlow::Continue(()),
    })
    .is_break()
}

/// The refusal of a ctid from outside the statement, its comparison named.
fn ctid_refusal(x: &str) -> Error {
    Error::new(format!(
        "{x}: a ctid from outside the statement is not read: a prune moves a live row to another \
         block, where PostgreSQL's VACUUM never moves one"
    ))
}

/// A statement refused where any comparison in it, at any level, meets a ctid with a value from
/// outside the statement (`ctid_from_outside`), before any path reads it.
pub(in crate::read) fn ctid_refused(sql: &str) -> Result<()> {
    if !sql.to_ascii_lowercase().contains("ctid") {
        return Ok(());
    }
    let Ok(parsed) = super::image::parse_sql(sql) else {
        return Ok(());
    };
    let mut bad = None;
    let _ = sqlparser::ast::visit_expressions(&parsed, |e| {
        bad = ctid_from_outside(e);
        match bad {
            Some(_) => std::ops::ControlFlow::Break(()),
            None => std::ops::ControlFlow::Continue(()),
        }
    });
    bad.map_or(Ok(()), |x| Err(ctid_refusal(&x)))
}

/// A question's refusal that a name of a row's version found no column, where a table it reads
/// holds that system column on a server: refused by name, as a row's version on a server's heap,
/// which a snail has none of. Any other refusal as it is.
pub(in crate::read) fn heap_version(e: Error, sql: &str) -> Error {
    let first = e.0.lines().next().unwrap_or_default();
    let named = ["xmin", "xmax", "cmin", "cmax"].into_iter().find(|w| {
        first == format!("column \"{w}\" does not exist")
            || first.starts_with("column ") && first.ends_with(&format!(".{w} does not exist"))
    });
    let Some(named) = named else {
        return e;
    };
    let Ok(parsed) = super::image::parse_sql(sql) else {
        return e;
    };
    let tables = sqlparser::ast::visit_relations(&parsed, |_| std::ops::ControlFlow::Break(()));
    match tables.is_break() {
        true => crate::catalog::system_column(named).err().unwrap_or(e),
        false => e,
    }
}

/// The columns a node of a table holds, by its places: those it stores, then the system columns a
/// step names, where the node is wider than those it stores.
pub(super) fn node_columns(t: &Table, width: usize) -> Vec<usize> {
    let mut c: Vec<usize> = stored(t).collect();
    if width > c.len() {
        c.extend([crate::catalog::CTID, crate::catalog::TABLEOID]);
    }
    c
}

/// The columns a table stores: a step computes each virtual one from them.
pub(super) fn stored(table: &Table) -> impl Iterator<Item = usize> + '_ {
    (0..table.columns.len()).filter(|&c| !table.columns[c].is_virtual())
}

/// The bytes a value of a type of fixed width takes held among rows column-wise, as `held`'s
/// columns hold it; none for any other type.
fn held_width(ty: Option<ColumnType>) -> Option<u64> {
    match ty? {
        ColumnType::Boolean => Some(1),
        ColumnType::Float4 => Some(4),
        ColumnType::Uuid | ColumnType::Interval { .. } => Some(16),
        ColumnType::Numeric { .. } => Some(20),
        t => t.width().map(|w| (w as u64).max(8)),
    }
}

/// A table of the catalog by its name, as the search path finds it.
pub(super) fn table_of(catalog: &Catalog, n: &str) -> Result<usize> {
    catalog
        .table_place(n)
        .ok_or_else(|| Error::new(format!("relation \"{n}\" does not exist")))
}

/// A name quoted as SQL writes it.
pub(super) fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

/// A table's name as SQL writes it, by its schema whatever the search path, each part quoted.
pub(super) fn quote_name(s: &str) -> String {
    crate::oids::full(s).split('.').map(quote).collect::<Vec<_>>().join(".")
}

/// The conjuncts of a condition.
pub(super) fn conjuncts<'e>(e: &'e Expr, out: &mut Vec<&'e Expr>) {
    match e {
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And,
            right,
        } => {
            conjuncts(left, out);
            conjuncts(right, out);
        }
        Expr::Nested(x) => conjuncts(x, out),
        e => out.push(e),
    }
}

/// A word as a name: a bare word folded, a quoted one as it is.
fn folded(w: &sqlparser::tokenizer::Word) -> String {
    match w.quote_style {
        Some(_) => w.value.clone(),
        None => w.value.to_lowercase(),
    }
}

/// The words of a text as sqlparser's tokenizer reads them: a bare word folded, a quoted one as it
/// is.
pub(super) fn words(text: &str) -> Vec<String> {
    displayed_tokens(text)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|t| match t {
            sqlparser::tokenizer::Token::Word(w) => Some(folded(&w)),
            sqlparser::tokenizer::Token::Placeholder(p) => Some(p),
            _ => None,
        })
        .collect()
}

/// The tokens of a text sqlparser printed: a `--` there is two signs it printed together (`- -5` is
/// printed `--5`), never a comment, so what follows it on the line is read as well.
fn displayed_tokens(text: &str) -> Option<Vec<sqlparser::tokenizer::Token>> {
    use sqlparser::tokenizer::{Token, Whitespace};
    let tokens = sqlparser::tokenizer::Tokenizer::new(&sqlparser::dialect::PostgreSqlDialect {}, text)
        .tokenize()
        .ok()?;
    let mut out = Vec::with_capacity(tokens.len());
    for t in tokens {
        match t {
            Token::Whitespace(Whitespace::SingleLineComment { comment, prefix }) if prefix == "--" => {
                out.extend([Token::Minus, Token::Minus]);
                out.extend(displayed_tokens(&comment)?);
            }
            t => out.push(t),
        }
    }
    Some(out)
}

/// The columns a text can mean, as sqlparser's tokenizer reads it.
#[derive(Default)]
pub(super) struct Named {
    /// Each name written alone, or after anything but a relation's name: any relation's of that
    /// name. A label after AS and a relation's name before a dot are none.
    bare: HashSet<String>,
    /// Each name written after a relation's name: that relation's alone.
    qualified: HashMap<String, HashSet<String>>,
    /// Each relation written with a star: every column of it.
    starred: HashSet<String>,
    /// The tokenizer read none of it: any column.
    unread: bool,
}

impl Named {
    pub(super) fn of(text: &str) -> Named {
        use sqlparser::keywords::Keyword;
        use sqlparser::tokenizer::Token;
        let mut named = Named::default();
        let Some(tokens) = displayed_tokens(text) else {
            named.unread = true;
            return named;
        };
        let tokens: Vec<Token> = tokens
            .into_iter()
            .filter(|t| !matches!(t, Token::Whitespace(_)))
            .collect();
        for (i, t) in tokens.iter().enumerate() {
            let before = |n: usize| i.checked_sub(n).map(|k| &tokens[k]);
            let dotted = matches!(before(1), Some(Token::Period));
            let relation = match before(2) {
                Some(Token::Word(q)) if dotted => Some(folded(q)),
                _ => None,
            };
            match (t, relation) {
                (Token::Mul, Some(q)) => {
                    named.starred.insert(q);
                }
                (Token::Word(w), Some(q)) => {
                    named.qualified.entry(q).or_default().insert(folded(w));
                }
                (Token::Word(w), None) => {
                    let label = matches!(before(1), Some(Token::Word(x))
                        if x.quote_style.is_none() && x.keyword == Keyword::AS);
                    let qualifier = matches!(tokens.get(i + 1), Some(Token::Period));
                    if !label && !qualifier {
                        named.bare.insert(folded(w));
                    }
                }
                _ => {}
            }
        }
        named
    }

    /// Whether the text can mean a column of this name of the relation going by `qualifier`.
    pub(super) fn names(&self, qualifier: Option<&str>, name: &str) -> bool {
        self.unread
            || self.bare.contains(name)
            || qualifier.map(pipeline::unmarked).is_some_and(|q| {
                self.starred.contains(q) || self.qualified.get(q).is_some_and(|n| n.contains(name))
            })
    }
}

/// A query's text with every ON and USING of its FROM's joins left out: the words that name a
/// column for anything but those joins.
fn outside_joins(q: &Query) -> String {
    fn blank(t: &mut TableWithJoins) {
        if let TableFactor::NestedJoin {
            table_with_joins, ..
        } = &mut t.relation
        {
            blank(table_with_joins);
        }
        for j in &mut t.joins {
            if let TableFactor::NestedJoin {
                table_with_joins, ..
            } = &mut j.relation
            {
                blank(table_with_joins);
            }
            let c = match &mut j.join_operator {
                JoinOperator::Join(c)
                | JoinOperator::Inner(c)
                | JoinOperator::Left(c)
                | JoinOperator::LeftOuter(c)
                | JoinOperator::Right(c)
                | JoinOperator::RightOuter(c)
                | JoinOperator::FullOuter(c)
                | JoinOperator::StraightJoin(c) => c,
                _ => continue,
            };
            if matches!(c, JoinConstraint::On(_) | JoinConstraint::Using(_)) {
                *c = JoinConstraint::None;
            }
        }
    }
    let mut q = q.clone();
    if let SetExpr::Select(s) = q.body.as_mut() {
        s.from.iter_mut().for_each(blank);
    }
    super::image::written(&q)
}

/// The question the question path reads: the select list, the FROM and as many of the conditions as
/// it reads together; with none, where it reads them not.
pub(super) fn parsed(
    catalog: &Catalog,
    select: &str,
    from: &str,
    conds: &[&Expr],
) -> Result<Question> {
    let text = |cs: &[&Expr]| match cs {
        [] => format!("SELECT {select} FROM {from}"),
        cs => format!(
            "SELECT {select} FROM {from} WHERE {}",
            cs.iter()
                .map(|c| format!("({})", super::image::written(*c)))
                .collect::<Vec<_>>()
                .join(" AND ")
        ),
    };
    let read: Vec<&Expr> = conds
        .iter()
        .copied()
        .filter(|c| question::parse(catalog, &text(&[c])).is_ok())
        .collect();
    match question::parse(catalog, &text(&read)) {
        Ok(q) => Ok(q),
        Err(_) => question::parse(catalog, &text(&[])),
    }
}

/// The conjuncts of a step's WHERE a table of its FROM read alone may take: those that name no other
/// relation's column, nor a column of its own another relation of the step names alike unless it
/// names it by its relation's name; a name only the query around a subquery bears read there by the
/// table's own name alone.
fn own_wheres<'w>(from: &From, wheres: &[&'w Expr], node: &Node) -> Vec<&'w Expr> {
    let range = node.at..node.at + node.width;
    let names = |around: bool| -> Vec<&str> {
        from.columns
            .iter()
            .enumerate()
            .filter(|(i, _)| !range.contains(i) && (*i >= from.outer_at) == around)
            .flat_map(|(_, c)| {
                std::iter::once(c.name.as_str())
                    .chain(c.qualifier.as_deref().map(pipeline::unmarked))
            })
            .collect()
    };
    let (theirs, around) = (names(false), names(true));
    wheres
        .iter()
        .copied()
        .filter(|w| {
            let ws = words(&super::image::written(*w));
            if ws.iter().any(|x| x.starts_with('$')) {
                return false;
            }
            if !ws
                .iter()
                .any(|x| theirs.contains(&x.as_str()) || around.contains(&x.as_str()))
            {
                return true;
            }
            let ws = words(&own_named_out(w, from, &range).to_string());
            if ws.iter().any(|x| theirs.contains(&x.as_str())) {
                return false;
            }
            !ws.iter().any(|x| around.contains(&x.as_str()))
        })
        .collect()
}

/// A conjunct with each column it names by its relation's name and finds among `range`'s written
/// out as a value, so that its words are those of the rest.
fn own_named_out(w: &Expr, from: &From, range: &std::ops::Range<usize>) -> Expr {
    struct Out<'f> {
        from: &'f From,
        range: &'f std::ops::Range<usize>,
    }
    impl sqlparser::ast::VisitorMut for Out<'_> {
        type Break = ();
        fn post_visit_expr(&mut self, e: &mut Expr) -> std::ops::ControlFlow<()> {
            if let Expr::CompoundIdentifier(p) = e {
                if let [q, n] = p.as_slice() {
                    let found = pipeline::naming(
                        self.from
                            .columns
                            .iter()
                            .map(|c| (c.qualifier.as_deref(), c.name.as_str())),
                        Some(&crate::catalog::ident(q)),
                        &crate::catalog::ident(n),
                    );
                    if let [i] = found.as_slice() {
                        if self.range.contains(i) {
                            *e = Expr::value(sqlparser::ast::Value::Null);
                        }
                    }
                }
            }
            std::ops::ControlFlow::Continue(())
        }
    }
    let mut out = w.clone();
    let _ = sqlparser::ast::VisitMut::visit(&mut out, &mut Out { from, range });
    out
}

/// Each table a join meets that the join's ON keeps to conjuncts of its own before the two are
/// met, as PostgreSQL's planner pushes them down: either side of an inner join, an outer join's NULL
/// side; with those conjuncts of the ON that read its columns alone, and no parameter, subquery or
/// call that may be volatile.
fn ons_own<'f>(from: &'f From, release: u8) -> Vec<(*const Node, Vec<&'f Expr>)> {
    fn own(from: &From, side: &Node, c: &Expr, release: u8) -> bool {
        let mut read = Vec::new();
        pipeline::columns_read(c, &mut read);
        let mut subqueries = Vec::new();
        pipeline::subqueries_in(c, &mut subqueries);
        if read.is_empty()
            || !subqueries.is_empty()
            || words(&super::image::written(c)).iter().any(|w| w.starts_with('$'))
            || super::outputs::calls_volatile(c, release)
        {
            return false;
        }
        let columns = from
            .columns
            .iter()
            .map(|c| (c.qualifier.as_deref(), c.name.as_str()));
        let sides = side.at..side.at + side.width;
        read.iter().all(|(q, n)| {
            let at = pipeline::naming(columns.clone(), q.as_deref(), n);
            !at.is_empty() && at.iter().all(|p| sides.contains(p))
        })
    }
    fn walk<'f>(
        n: &'f Node,
        from: &'f From,
        release: u8,
        out: &mut Vec<(*const Node, Vec<&'f Expr>)>,
    ) {
        let What::Join {
            left,
            right,
            kind,
            on,
            ..
        } = &n.what
        else {
            return;
        };
        walk(left, from, release, out);
        walk(right, from, release, out);
        let Some(on) = on else { return };
        let mut parts = Vec::new();
        conjuncts(on, &mut parts);
        let sides: Vec<&Node> = match kind {
            Kind::Inner | Kind::Cross => vec![left, right],
            Kind::Left => vec![right],
            Kind::Right => vec![left],
            Kind::Full => Vec::new(),
        };
        for side in sides {
            if !matches!(side.what, What::Table { .. }) {
                continue;
            }
            let kept: Vec<&Expr> = parts
                .iter()
                .copied()
                .filter(|c| own(from, side, c, release))
                .collect();
            if !kept.is_empty() {
                out.push((side as *const Node, kept));
            }
        }
    }
    let mut out = Vec::new();
    for n in &from.items {
        walk(n, from, release, &mut out);
    }
    out
}

/// What a place hands its rows on to, a chunk at a time, with the column holding its table's order
/// where they keep it.
type Each<'e> = &'e mut dyn FnMut(Vec<Vec<Value>>, Option<usize>) -> Result<()>;

/// What answers the subqueries of a join's ON, by the join's node.
type Ons<'a> = HashMap<*const Node, &'a dyn pipeline::Subqueries>;

/// A step's FROM read into its rows, as the round reads the tables in it.
struct Reading<'a> {
    /// Where the steps it reads that are made as it reads them are found.
    streams: Option<&'a dyn Streaming>,
    /// Set once the step reads no row more.
    halt: Option<&'a Rc<std::cell::Cell<bool>>>,
    /// Set where the step reads its FROM's rows in pieces as it reads them whole: a block's rows
    /// then come a piece at a time, its halt stopping them part way.
    within: Option<&'a std::cell::Cell<bool>>,
    reads: &'a dyn Reads,
    from: &'a From,
    /// What the step writes: a column it cannot mean is not read.
    named: &'a Named,
    /// What it writes outside its FROM's joins' ONs and USINGs.
    outside: &'a Named,
    /// The conjuncts of its WHERE, which a table read alone or a join read as C1's takes where it
    /// reads them.
    wheres: Vec<&'a Expr>,
    /// Of each table a join's ON keeps to conjuncts of its own, those conjuncts (`ons_own`).
    ons_own: Vec<(*const Node, Vec<&'a Expr>)>,
    /// What answers the subqueries of each join's ON holding any.
    ons: &'a Ons<'a>,
    params: &'a [Option<String>],
    release: u8,
    casings: &'a Casings,
    types: &'a typed::Types,
    now: i64,
    made: &'a Steps,
    accrued: &'a Accrued,
    /// What a LATERAL subquery reads by, its question and what it keeps, and the query around the
    /// step, where it is a subquery's.
    asked: Asked<'a>,
    laterals: &'a [(Query, super::subqueries::Kept)],
    outer: Option<&'a Outer<'a>>,
    /// What a node's read made, where it is asked again for the rows before a function or a LATERAL
    /// subquery.
    cached: HashMap<*const Node, Rows>,
    asked_again: bool,
    /// Whether the rows a node makes keep their table's order, at a column of theirs.
    order: Option<usize>,
    /// What rows made before a table hold of the columns it meets them on, which its read is kept
    /// to.
    kept: Vec<Keep>,
    /// Whether the step's rows come in a strand's order: told none where a join loses it.
    in_order: Option<&'a std::cell::Cell<Option<super::strands::Led>>>,
    /// The strand the FROM's first table is read along, where the step's rows come in its order.
    along: Option<Along>,
    /// How many rows the step's FROM gives, told where it is one relation, and that relation.
    rows_known: &'a std::cell::Cell<Option<u64>>,
    whole_from: Option<*const Node>,
    /// The FROM's first table where it drives the rest: read no further once the step reads no row
    /// more.
    halts: Option<*const Node>,
}

/// A FROM's first table read along a strand: its node, the strand, the places in its rows of the
/// columns the strand leads with, and what tells the step its rows come so; `back` where it is read
/// backward, its blocks last first and each block's rows last first.
struct Along {
    node: *const Node,
    strand: String,
    at: Vec<usize>,
    back: bool,
}

/// What the rounds a statement reads have read, in all and on each snail.
#[derive(Default)]
pub(super) struct Accrued {
    round: std::cell::RefCell<Round>,
    parts: std::cell::RefCell<Vec<Round>>,
    /// The rows a join's round read of a table before it stopped for its room, by the table's node.
    handed: std::cell::RefCell<Option<(*const Node, super::join::Handed)>>,
}

impl Accrued {
    /// A round's reads added; a question read before and kept, read along no order, adds nothing.
    fn add(&self, r: &Round) {
        if r.order.is_empty() {
            return;
        }
        let order = r.order.clone();
        let mut round = self.round.borrow_mut();
        round.add_table(r, &order);
        round.reads.push(r.clone());
        round.rows_walked += r.rows_walked;
        round.rows_taken += r.rows_taken;
        let mut parts = self.parts.borrow_mut();
        if parts.len() < r.snails.len() {
            parts.resize(r.snails.len(), Round::default());
        }
        for (p, s) in parts.iter_mut().zip(&r.snails) {
            let order = s.order.clone();
            p.add_table(s, &order);
            p.rows_walked += s.rows_walked;
            p.rows_taken += s.rows_taken;
        }
    }

    /// The rows the round of the join `leaves` are of handed on, kept for the leaf they were read of.
    fn hand(&self, leaves: &[&Node], catalog: &crate::catalog::Catalog) {
        let Some(h) = super::join::handed_rows() else {
            return;
        };
        let leaf = leaves.iter().find(|l| match &l.what {
            What::Table { table, qualifier, .. } => {
                catalog.tables[*table].name == h.table && *qualifier == h.goes_by
            }
            _ => false,
        });
        if let Some(l) = leaf {
            *self.handed.borrow_mut() = Some((*l as *const Node, h));
        }
    }

    /// Whether rows were handed on for `node`.
    fn handed_for(&self, node: &Node) -> bool {
        self.handed
            .borrow()
            .as_ref()
            .is_some_and(|(n, _)| std::ptr::eq(*n, node))
    }
}

impl Reading<'_> {
    /// Whether a column at a place is one the step can mean, by its name or by its place, or one a
    /// USING or NATURAL meets.
    fn needed(&self, place: usize) -> bool {
        let c = &self.from.columns[place];
        self.named.names(c.qualifier.as_deref(), &c.name)
            || self.named.names(None, &format!("{MERGED}{place}"))
            || self.from.items.iter().any(|n| n.meets(place))
    }

    /// Whether a node's rows are a step's the step reading it makes as they come, through the joins
    /// over it that let it drive them: an inner or cross join's either side, a left join's left side
    /// and a right join's right.
    fn drives(&self, node: &Node) -> bool {
        match &node.what {
            What::Made { name, .. } => {
                self.streams.is_some() && self.made.get(name).is_some_and(|m| m.streamed)
            }
            What::Join {
                left, right, kind, ..
            } => match kind {
                Kind::Inner | Kind::Cross => self.drives(left) || self.drives(right),
                Kind::Left => self.drives(left),
                Kind::Right => self.drives(right),
                Kind::Full => false,
            },
            _ => false,
        }
    }

    /// The conjuncts of WHERE a table read alone may take.
    fn own_wheres(&self, node: &Node) -> Vec<&Expr> {
        own_wheres(self.from, &self.wheres, node)
    }

    /// The conditions a table read alone takes, with the conjuncts of its own the ON of a join over
    /// it keeps it to.
    fn with_ons_own<'s>(&'s self, node: &Node, mut conds: Vec<&'s Expr>) -> Vec<&'s Expr> {
        if let Some((_, own)) = self.ons_own.iter().find(|(n, _)| std::ptr::eq(*n, node)) {
            conds.extend(own.iter().copied());
        }
        conds
    }

    /// A node's rows handed to `each` a chunk at a time, each row its `width` values, made with the
    /// row before it where it is lateral: `before` the values of the FROM's columns from `start` to
    /// the node.
    fn flow(
        &mut self,
        node: &Node,
        before: Option<(usize, &[Value])>,
        preserved: bool,
        each: Each,
    ) -> Result<()> {
        if let Some(r) = self.cached.get(&(node as *const Node)).cloned() {
            return r.each_chunk(&mut |c| each(c, None));
        }
        // Each row of a relation told by a column past its own, that column true.
        let told = node.told;
        let each: Each = &mut |mut rows: Vec<Vec<Value>>, at| {
            if told {
                rows.iter_mut().for_each(|r| r.push(Value::Bool(true)));
            }
            each(rows, at)
        };
        match &node.what {
            What::Table { table, qualifier, .. } => {
                self.alone(node, *table, qualifier, preserved, each)
            }
            What::Made { name, .. } if self.made[name].pulled.is_some() => {
                let held = self.made[name].pulled.clone().expect("a held step");
                // Read for its shape alone over tables holding none, it gives none.
                let Some(snail) = self.reads.snail() else {
                    return match self.reads.holds_rows() {
                        true => Err(Error::new(
                            "a step its statement holds is read on the snail that holds it",
                        )),
                        false => Ok(()),
                    };
                };
                held.read(snail, self.halt.map(|h| &**h), &mut |rows| each(rows, None))
            }
            What::Made { name, .. } if self.made[name].streamed => {
                let streams = self
                    .streams
                    .ok_or_else(|| Error::new(format!("the step {name} is not waiting")))?;
                let stop = self.halt.cloned().unwrap_or_default();
                streams.stream(name, &stop, each)
            }
            What::Made { name, .. } => {
                let rows = self.made[name].rows_of()?;
                if self.whole_from.is_some_and(|n| std::ptr::eq(n, node)) {
                    self.rows_known.set(Some(rows.len() as u64));
                }
                rows.each_chunk(&mut |c| each(c, None))
            }
            // Read for its shape alone, a function in a FROM gives no row, as a view's
            // question is not run as the view is made.
            What::Call { .. } if !self.reads.holds_rows() => Ok(()),
            What::Call { call, .. } => {
                self.called(node, call, before, &mut |rows| each(rows, None))
            }
            What::Lateral { at, .. } => self
                .laterally(node, *at, before)?
                .each_chunk(&mut |c| each(c, None)),
            What::Join { .. } => self.joined(node, before, preserved, each),
        }
    }

    /// A node's rows as a place, in the round's room, those past it written. A node asked again for
    /// the rows before a function or a LATERAL subquery is read once.
    fn place(
        &mut self,
        node: &Node,
        before: Option<(usize, &[Value])>,
        preserved: bool,
    ) -> Result<Rows> {
        self.place_watched(node, before, preserved, None)
    }

    /// A node's rows as a place, as `place` makes it, each row seen by `watch` as it is placed; the
    /// watch told it saw none where they were made before.
    fn place_watched(
        &mut self,
        node: &Node,
        before: Option<(usize, &[Value])>,
        preserved: bool,
        mut watch: Option<&mut met::Watch>,
    ) -> Result<Rows> {
        if let Some(r) = self.cached.get(&(node as *const Node)) {
            watch.iter_mut().for_each(|w| w.blind());
            return Ok(r.clone());
        }
        if let What::Made { name, .. } = &node.what {
            if !self.made[name].streamed && !node.told {
                watch
                    .iter_mut()
                    .for_each(|w| w.adopt(&self.made[name].watched));
                return self.made[name].rows_of();
            }
        }
        if let Some(run) = self.placed(node, preserved)? {
            watch.iter_mut().for_each(|w| w.blind());
            run.seal()?;
            self.order = None;
            let rows = Rows::one(run);
            if self.asked_again && !node.holds_lateral() {
                self.cached.insert(node, rows.clone());
            } else {
                rows.last_reader();
            }
            return Ok(rows);
        }
        let run = Run::new();
        let mut order = None;
        self.flow(node, before, preserved, &mut |rows, at| {
            order = at;
            rows.into_iter().try_for_each(|r| {
                if let Some(w) = watch.as_deref_mut() {
                    w.see(&r);
                }
                run.push(r)
            })
        })?;
        run.seal()?;
        self.order = order;
        let rows = Rows::one(run);
        if self.asked_again && !node.holds_lateral() {
            self.cached.insert(node, rows.clone());
        } else {
            rows.last_reader();
        }
        Ok(rows)
    }

    /// A table's rows held straight into a place as its blocks are read, where nothing is done to
    /// them on the way (no sample, no keys kept, no strand, no order of one column kept) and the
    /// snail reads every column so; none otherwise, and `alone` reads it.
    fn placed(&mut self, node: &Node, preserved: bool) -> Result<Option<Run>> {
        let What::Table {
            table,
            qualifier,
            sample: None,
            aliased,
            ..
        } = &node.what
        else {
            return Ok(None);
        };
        if self.keep_of(node).is_some()
            || self.along.as_ref().is_some_and(|a| std::ptr::eq(a.node, node))
            || self.accrued.handed_for(node)
        {
            return Ok(None);
        }
        let catalog = self.reads.catalog();
        let t = &catalog.tables[*table];
        let wanted: Vec<usize> = (node.at..node.at + node.width)
            .filter(|&p| self.needed(p))
            .collect();
        let ordered = along(t)
            .and_then(|c| stored(t).position(|x| x == c))
            .is_some_and(|p| wanted.contains(&(node.at + p)));
        if ordered {
            return Ok(None);
        }
        let names: Vec<String> = node_columns(t, node.width)
            .into_iter()
            .map(|c| t.column_at(c).name.clone())
            .collect();
        let select = wanted
            .iter()
            .map(|&p| {
                format!(
                    "{}.{} AS {}",
                    quote(qualifier),
                    quote(&names[p - node.at]),
                    quote(&format!("c{p}"))
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let named = match aliased {
            true => format!("{} {}", quote_name(&t.name), quote(qualifier)),
            false => quote_name(&t.name),
        };
        let conds: Vec<&Expr> = match preserved {
            true => self.own_wheres(node),
            false => Vec::new(),
        };
        let conds = self.with_ons_own(node, conds);
        let q = self.parsed(&select, &named, &conds)?;
        let places: Vec<usize> = wanted.iter().map(|p| p - node.at).collect();
        let told = std::cell::Cell::new(None);
        let whole_from = self.whole_from.is_some_and(|n| std::ptr::eq(n, node));
        let halts = self.halts.is_some_and(|n| std::ptr::eq(n, node));
        let stop = self.halt.filter(|_| whole_from || halts).map(|h| &**h);
        let run = Run::new();
        let round = self.reads.read_into(
            &q,
            None,
            None,
            if whole_from { self.rows_known } else { &told },
            stop,
            &run,
            &places,
            node.width,
        )?;
        let Some(round) = round else {
            return Ok(None);
        };
        self.accrued.add(&round);
        Ok(Some(run))
    }

    /// A join's rows, handed to `each` as they are met.
    fn joined(
        &mut self,
        node: &Node,
        before: Option<(usize, &[Value])>,
        preserved: bool,
        each: Each,
    ) -> Result<()> {
        let What::Join {
            left,
            right,
            kind,
            on,
            merged,
        } = &node.what
        else {
            unreachable!("a join")
        };
        // A join's rows keep no table's order.
        self.order = None;
        // A side a step makes as the join reads it drives the join: the other side placed first,
        // each of the step's rows met with it and handed on before its next is made; past the
        // room, the other side read back for each of the step's rows.
        let driver = match kind {
            Kind::Inner | Kind::Cross if self.drives(left) => Some(false),
            Kind::Inner | Kind::Cross if self.drives(right) => Some(true),
            Kind::Left if self.drives(left) => Some(false),
            Kind::Right if self.drives(right) => Some(true),
            _ => None,
        };
        if let Some(right_drives) = driver.filter(|_| !left.lateral() && !right.lateral()) {
            self.along = None;
            if let Some(led) = self.in_order {
                led.set(None);
            }
            let keep_held = matches!(kind, Kind::Inner | Kind::Cross) && preserved;
            let held = match right_drives {
                true => left,
                false => right,
            };
            let rows = self.place(held, before, keep_held)?;
            let mut hand = |c: Vec<Vec<Value>>| each(c, None);
            return self.met_driven(
                node,
                left,
                right,
                *kind,
                on.as_ref(),
                merged,
                rows,
                right_drives,
                before,
                preserved,
                &mut hand,
            );
        }
        // Its first table read along a strand, its rows keep the strand's order while the side a
        // hash holds fits the room and the rows that side leaves out make no rows of their own.
        if self.along.is_some() && !right.lateral() {
            let rrows = self.place(right, before, matches!(kind, Kind::Inner | Kind::Cross) && preserved)?;
            if rrows.held_whole() {
                self.order = None;
                let mut hand = |c: Vec<Vec<Value>>| each(c, None);
                return self.met_flowing(
                    node,
                    left,
                    right,
                    *kind,
                    on.as_ref(),
                    merged,
                    rrows,
                    before,
                    preserved,
                    &mut hand,
                );
            }
            self.along = None;
            if let Some(led) = self.in_order {
                led.set(None);
            }
            let keep_left = matches!(kind, Kind::Inner | Kind::Cross | Kind::Left) && preserved;
            let lrows = self.place(left, before, keep_left)?;
            let mut hand = |c: Vec<Vec<Value>>| each(c, None);
            return self.met(
                node,
                left,
                right,
                *kind,
                on.as_ref(),
                merged,
                lrows,
                Some(rrows),
                before,
                &mut hand,
            );
        }
        if self.together(node, preserved, &mut |c| each(c, None))? {
            return Ok(());
        }
        let keep = |side: bool| match kind {
            Kind::Inner | Kind::Cross => preserved,
            Kind::Left => preserved && side,
            Kind::Right => preserved && !side,
            Kind::Full => false,
        };
        // A right side that is no table, made whole and held in the room, is met by a hash as the
        // left side's rows flow past it: those rows, which may be many, are never held. A table on
        // the right is read after the left, kept to its keys, below.
        if matches!(kind, Kind::Inner | Kind::Cross | Kind::Left)
            && !right.lateral()
            && !matches!(right.what, What::Table { .. })
        {
            // A table on the left met by the leading levels of its own order: the right side
            // watched as it is placed, and where it passes the room and came in that order, the
            // table flows along it past the right side's rows, a run at a time.
            let lined = match kind {
                Kind::Inner | Kind::Left => self.lined(node, left, right, on.as_ref(), merged),
                _ => None,
            };
            let mut watch = lined.as_ref().map(|l| l.watch());
            let rrows = self.place_watched(right, before, keep(false), watch.as_mut())?;
            let levels = watch.map_or(0, |w| w.levels());
            if let (Some(lined), false, true) = (&lined, rrows.held_whole(), levels > 0) {
                let mut hand = |c: Vec<Vec<Value>>| each(c, None);
                return self.met_along(
                    node,
                    left,
                    right,
                    *kind,
                    on.as_ref(),
                    merged,
                    rrows,
                    lined,
                    levels,
                    before,
                    preserved,
                    &mut hand,
                );
            }
            let mut hand = |c: Vec<Vec<Value>>| each(c, None);
            // A table on the left of an inner join is read kept to the right side's keys.
            let k = match (&left.what, kind) {
                (What::Table { .. }, Kind::Inner) => {
                    self.keep_for_join(node, on.as_ref(), merged, left, &rrows, right.at)?
                }
                _ => None,
            };
            let pushed = k.is_some();
            self.kept.extend(k);
            if rrows.held_whole() {
                let met = self.met_flowing(
                    node,
                    left,
                    right,
                    *kind,
                    on.as_ref(),
                    merged,
                    rrows,
                    before,
                    preserved,
                    &mut hand,
                );
                if pushed {
                    self.kept.pop();
                }
                return met;
            }
            let lrows = self.place(left, before, keep(true));
            if pushed {
                self.kept.pop();
            }
            let lrows = lrows?;
            self.order = None;
            return self.met(
                node,
                left,
                right,
                *kind,
                on.as_ref(),
                merged,
                lrows,
                Some(rrows),
                before,
                &mut hand,
            );
        }
        // A table met with rows made before it is kept to their keys: the side no join
        // keeps whole, made after the other side; the table, where only one side is one.
        let rlateral = right.lateral();
        let table = |n: &Node| matches!(n.what, What::Table { .. });
        let left_first = !(table(left) && !table(right))
            || !matches!(kind, Kind::Inner | Kind::Right)
            || rlateral;
        let (lrows, rrows) = match left_first {
            true => {
                let lrows = self.place(left, before, keep(true))?;
                let rrows = match rlateral {
                    true => None,
                    false => {
                        let k = match (table(right), kind) {
                            (true, Kind::Inner | Kind::Left) => self.keep_for_join(
                                node,
                                on.as_ref(),
                                merged,
                                right,
                                &lrows,
                                left.at,
                            )?,
                            _ => None,
                        };
                        let pushed = k.is_some();
                        self.kept.extend(k);
                        let rrows = self.place(right, before, keep(false));
                        if pushed {
                            self.kept.pop();
                        }
                        Some(rrows?)
                    }
                };
                (lrows, rrows)
            }
            false => {
                let rrows = self.place(right, before, keep(false))?;
                let k = self.keep_for_join(node, on.as_ref(), merged, left, &rrows, right.at)?;
                let pushed = k.is_some();
                self.kept.extend(k);
                let lrows = self.place(left, before, keep(true));
                if pushed {
                    self.kept.pop();
                }
                (lrows?, Some(rrows))
            }
        };
        self.order = None;
        let mut hand = |c: Vec<Vec<Value>>| each(c, None);
        self.met(
            node,
            left,
            right,
            *kind,
            on.as_ref(),
            merged,
            lrows,
            rrows,
            before,
            &mut hand,
        )
    }

    /// A table read alone, along the order whose pages are fewest, by the conditions of WHERE on
    /// it alone the question path reads, where nothing may leave it NULL: its rows handed to `each` a
    /// block at a time, each row its columns in place, NULL where the step names none.
    fn alone(
        &mut self,
        node: &Node,
        table: usize,
        qualifier: &str,
        preserved: bool,
        each: Each,
    ) -> Result<()> {
        let catalog = self.reads.catalog();
        let t = &catalog.tables[table];
        // A sample is drawn from the whole table: no condition, key or strand narrows its read.
        let (sample, aliased) = match &node.what {
            What::Table {
                sample, aliased, ..
            } => (sample.clone(), *aliased),
            _ => (None, true),
        };
        let keep = match sample {
            Some(_) => None,
            None => self.keep_of(node).cloned(),
        };
        let wanted: Vec<usize> = (node.at..node.at + node.width)
            .filter(|&p| self.needed(p) || keep.as_ref().is_some_and(|k| k.places.contains(&p)))
            .collect();
        let names: Vec<String> = node_columns(t, node.width)
            .into_iter()
            .map(|c| t.column_at(c).name.clone())
            .collect();
        let select = wanted
            .iter()
            .map(|&p| {
                format!(
                    "{}.{} AS {}",
                    quote(qualifier),
                    quote(&names[p - node.at]),
                    quote(&format!("c{p}"))
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        // A table named without an alias is read so, its conditions naming it by its schema too.
        let named = match aliased {
            true => format!("{} {}", quote_name(&t.name), quote(qualifier)),
            false => quote_name(&t.name),
        };
        let from = match &sample {
            Some(s) => format!("{named} {s}"),
            None => named,
        };
        let conds: Vec<&Expr> = match preserved && sample.is_none() {
            true => self.own_wheres(node),
            false => Vec::new(),
        };
        let conds = match sample.is_none() {
            true => self.with_ons_own(node, conds),
            false => conds,
        };
        let q = self.parsed(&select, &from, &conds)?;
        // Kept to the keys of the rows made before it, its read is priced once they are known, and
        // only the rows that meet them are held.
        let kept = keep.as_ref().map(|k| kept::Kept::of(k, node.at, t));
        // Its rows in the table's order, where that order is one unique column it holds: a window
        // reads along it.
        let strand = self
            .along
            .as_ref()
            .filter(|a| sample.is_none() && std::ptr::eq(a.node, node))
            .map(|a| (a.strand.clone(), a.at.clone()));
        let back = strand.is_some() && self.along.as_ref().is_some_and(|a| a.back);
        let at = along(t)
            .and_then(|c| stored(t).position(|x| x == c))
            .filter(|p| strand.is_none() && wanted.contains(&(node.at + p)));
        self.order = at.map(|p| node.at + p);
        let order = self.order;
        let width = node.width;
        let told = std::cell::Cell::new(None);
        let whole_from = self.whole_from.is_some_and(|n| std::ptr::eq(n, node));
        // Its rows handed on by a join's round that read them before it stopped for its room, where
        // they hold every column the step reads: read back in place of the table.
        let handed = match (&sample, &kept, &strand) {
            (None, None, None) if self.accrued.handed_for(node) => {
                let (_, h) = self.accrued.handed.borrow_mut().take().expect("rows handed on");
                let from: Option<Vec<usize>> = wanted
                    .iter()
                    .map(|&p| h.columns.iter().position(|c| *c == names[p - node.at]))
                    .collect();
                from.map(|from| (h, from))
            }
            _ => None,
        };
        if let Some((h, from)) = handed {
            h.rows.seal()?;
            let mut n = 0;
            h.rows.each_chunk(&mut |chunk| {
                n += chunk.len() as u64;
                let mut rows: Vec<Vec<Value>> = chunk
                    .into_iter()
                    .map(|r| {
                        let mut row = vec![Value::Null; width];
                        for (&p, &k) in wanted.iter().zip(&from) {
                            row[p - node.at] = r[k].clone();
                        }
                        row
                    })
                    .collect();
                if let Some(p) = at {
                    let mut rel = Relation {
                        names: Vec::new(),
                        rows,
                        order: None,
                    };
                    pipeline::in_order(&mut rel, p)?;
                    rows = rel.rows;
                }
                let _flying = crate::room::flying(super::spill::rows_width(&rows));
                each(rows, order)
            })?;
            if whole_from {
                self.rows_known.set(Some(n));
            }
            return Ok(());
        }
        let rows_known = self.rows_known;
        // Read as the step's whole FROM, or as the table that drives it, it stops once the step
        // reads no row more.
        let halts = self.halts.is_some_and(|n| std::ptr::eq(n, node));
        let stop = self.halt.filter(|_| whole_from || halts).map(|h| &**h);
        let within = self.within;
        // The rows of a block handed on a piece at a time, the first a row, each after it twice the
        // last, none more than a chunk's bytes; none once the step reads no row more.
        let piece = std::cell::Cell::new(1usize);
        // The place in a row as read of each place in a row as made.
        let read_at = |p: usize| wanted.iter().position(|&w| w - node.at == p);
        let by = at.map(read_at);
        let lead: Option<Vec<usize>> = match &strand {
            Some((_, lead)) => lead.iter().map(|&p| read_at(p)).collect(),
            None => Some(Vec::new()),
        };
        let in_pieces = within.is_some_and(std::cell::Cell::get)
            && !matches!(by, Some(None))
            && lead.is_some();
        // Read backward, each block's rows in their place are turned last first.
        let mut handed = |mut rows: Vec<Vec<Value>>| -> Result<()> {
            if in_pieces {
                if let Some(Some(c)) = by {
                    let mut rel = Relation {
                        names: Vec::new(),
                        rows,
                        order: None,
                    };
                    pipeline::in_order(&mut rel, c)?;
                    rows = rel.rows;
                }
                if let Some(lead) = lead.as_ref().filter(|l| !l.is_empty()) {
                    pipeline::in_place(&mut rows, lead)?;
                }
                if back {
                    rows.reverse();
                }
                if rows.is_empty() {
                    return each(Vec::new(), order);
                }
                let mut read = rows.into_iter().peekable();
                while read.peek().is_some() && !stop.is_some_and(std::cell::Cell::get) {
                    let (mut made, mut bytes, mut taken) = (Vec::new(), 0, 0);
                    while taken < piece.get() && bytes < super::spill::CHUNK {
                        let Some(r) = read.next() else {
                            break;
                        };
                        taken += 1;
                        let mut row = vec![Value::Null; width];
                        for (v, &p) in r.into_iter().zip(&wanted) {
                            row[p - node.at] = v;
                        }
                        if kept.as_ref().is_none_or(|k| k.admits(&row)) {
                            bytes += super::spill::row_width(&row);
                            made.push(row);
                        }
                    }
                    piece.set(piece.get().saturating_mul(2));
                    let _flying = crate::room::flying(super::spill::rows_width(&made));
                    each(made, order)?;
                }
                return Ok(());
            }
            let mut rows: Vec<Vec<Value>> = rows
                .into_iter()
                .map(|r| {
                    let mut row = vec![Value::Null; width];
                    for (v, &p) in r.into_iter().zip(&wanted) {
                        row[p - node.at] = v;
                    }
                    row
                })
                .filter(|row| kept.as_ref().is_none_or(|k| k.admits(row)))
                .collect();
            if let Some(p) = at {
                let mut rel = Relation {
                    names: Vec::new(),
                    rows,
                    order: None,
                };
                pipeline::in_order(&mut rel, p)?;
                rows = rel.rows;
            }
            if let Some((_, lead)) = &strand {
                pipeline::in_place(&mut rows, lead)?;
            }
            if back {
                rows.reverse();
            }
            let _flying = crate::room::flying(super::spill::rows_width(&rows));
            each(rows, order)
        };
        let order_of = strand.as_ref().map(|s| s.0.as_str());
        let kept_set = kept.as_ref().and_then(|k| k.set.as_ref());
        let most = if whole_from { rows_known } else { &told };
        let round = match self.reads.snail().filter(|_| back) {
            Some(snail) => snail.read_blocks_back(&q, order_of, kept_set, most, stop, &mut handed)?,
            None => self.reads.read_each(&q, order_of, kept_set, most, stop, &mut handed)?,
        };
        self.accrued.add(&round);
        Ok(())
    }

    /// The question the question path reads: the select list, the FROM and as many of the
    /// conditions as it reads together; with none, where it reads them not.
    fn parsed(&self, select: &str, from: &str, conds: &[&Expr]) -> Result<Question> {
        parsed(self.reads.catalog(), select, from, conds)
    }

    /// A join whose every relation is a table, read as C1's round meets them where the question
    /// path reads the join; none where it does not.
    fn together(
        &mut self,
        node: &Node,
        preserved: bool,
        each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<bool> {
        let mut leaves = Vec::new();
        node.leaves(&mut leaves);
        if leaves
            .iter()
            .any(|l| !matches!(l.what, What::Table { sample: None, .. }))
        {
            return Ok(false);
        }
        // Stopped for its room, the round has asked this already: asked again it meets its tables
        // along their orders, its rows handed on as made, where it can; where it cannot, it would
        // stop the same way.
        let stopped = crate::room::current().is_some_and(|r| r.take_stop());
        let Some(from) = self.written(node, true)? else {
            return Ok(false);
        };
        let catalog = self.reads.catalog();
        // Where the join is the step's whole FROM, no join outside it reads its rows: a column is
        // read past it only where the step names it outside its joins' ONs and USINGs, which the
        // join reads itself.
        let whole = self.whole_from.is_some_and(|n| std::ptr::eq(n, node));
        let read_past = |p: usize| match whole {
            true => {
                let c = &self.from.columns[p];
                self.outside.names(c.qualifier.as_deref(), &c.name)
                    || self.outside.names(None, &format!("{MERGED}{p}"))
            }
            false => self.needed(p),
        };
        // What is read past it, and what a merged column read reads in turn: the columns of its
        // tables read, and the merged columns made in each row.
        let mut used: Vec<bool> = (node.at..node.at + node.width).map(read_past).collect();
        Self::merged_read(node, node.at, &mut used);
        let mut wanted: Vec<(usize, String, String)> = Vec::new();
        for l in &leaves {
            let What::Table { table, qualifier, .. } = &l.what else {
                unreachable!()
            };
            let t = &catalog.tables[*table];
            let names: Vec<String> = node_columns(t, l.width)
                .into_iter()
                .map(|c| t.column_at(c).name.clone())
                .collect();
            for p in l.at..l.at + l.width {
                if used[p - node.at] {
                    wanted.push((p, qualifier.clone(), names[p - l.at].clone()));
                }
            }
        }
        if wanted.is_empty() {
            let l = leaves[0];
            let What::Table { table, qualifier, .. } = &l.what else {
                unreachable!()
            };
            let t = &catalog.tables[*table];
            // Only how many rows there are is read: an integer column stands for each, where the
            // table has one, so no text is made for a row.
            let int = |c: usize| {
                !crate::catalog::is_system(c)
                    && matches!(
                        t.columns[c].ty,
                        ColumnType::Int2 | ColumnType::Int4 | ColumnType::Int8
                    )
            };
            let (p, c) = node_columns(t, l.width)
                .into_iter()
                .enumerate()
                .find(|&(_, c)| int(c))
                .map_or_else(|| (l.at, stored(t).next().unwrap()), |(i, c)| (l.at + i, c));
            wanted.push((p, qualifier.clone(), t.columns[c].name.clone()));
        }
        let select = wanted
            .iter()
            .map(|(p, q, n)| format!("{}.{} AS {}", quote(q), quote(n), quote(&format!("c{p}"))))
            .collect::<Vec<_>>()
            .join(", ");
        let conds: Vec<&Expr> = match preserved {
            true => self.wheres.clone(),
            false => Vec::new(),
        };
        let q = match self.parsed(&select, &from, &conds) {
            Ok(q) => q,
            Err(_) => return Ok(false),
        };
        let tables: Vec<&Table> = q.sides.iter().map(|s| &catalog.tables[s.table]).collect();
        if stopped && !super::along_orders::can_meet(&q, &tables) {
            self.accrued.hand(&leaves, catalog);
            return Ok(false);
        }
        let read = self.reads.read_join(&q, &mut |rs| {
            let mut rows = Vec::with_capacity(rs.len());
            for r in rs {
                let mut row = vec![Value::Null; node.width];
                for (v, (p, _, _)) in r.into_iter().zip(&wanted) {
                    row[p - node.at] = v;
                }
                Self::merge_read(node, node.at, &mut row, &used)?;
                rows.push(row);
            }
            let _flying = crate::room::flying(super::spill::rows_width(&rows));
            each(rows)
        });
        match read {
            Err(e) if super::join::past_the_room(&e) => {
                if let Some(r) = super::join::stopped_reads() {
                    self.accrued.add(&r);
                }
                if let Some(r) = crate::room::current() {
                    r.take_stop();
                }
                self.accrued.hand(&leaves, catalog);
                Ok(false)
            }
            read => {
                self.accrued.add(&read?);
                Ok(true)
            }
        }
    }

    /// The strand a FROM's first table is read along where it gives what the step wants, its pages
    /// fewer than the table's order of fewest with the sort it saves: its first relation a table, each
    /// join above it keeping its rows, and the strand holding what the step reads of it.
    fn choose_along(
        &self,
        first: &Node,
        wants: &super::strands::Wants,
    ) -> Result<Option<Along>> {
        let mut node = first;
        while let What::Join {
            left,
            right,
            kind,
            ..
        } = &node.what
        {
            if !matches!(kind, Kind::Inner | Kind::Left | Kind::Cross) || right.lateral() {
                return Ok(None);
            }
            node = left;
        }
        let What::Table { table, qualifier, .. } = &node.what else {
            return Ok(None);
        };
        let catalog = self.reads.catalog();
        let t = &catalog.tables[*table];
        let columns: Vec<usize> = node_columns(t, node.width);
        // Each expression a column of this table alone.
        let place = |e: &&Expr| -> Option<usize> {
            let (q, n) = pipeline::column_of(e)?;
            let found = pipeline::naming(
                self.from
                    .columns
                    .iter()
                    .map(|c| (c.qualifier.as_deref(), c.name.as_str())),
                q.as_deref(),
                &n,
            );
            match found.as_slice() {
                [p] if (node.at..node.at + node.width).contains(p) => Some(*p - node.at),
                _ => None,
            }
        };
        let at_columns = |ps: &[usize]| -> Vec<usize> { ps.iter().map(|&p| columns[p]).collect() };
        let needs: Vec<usize> = (node.at..node.at + node.width)
            .filter(|&p| self.needed(p))
            .map(|p| columns[p - node.at])
            .collect();
        // Priced as a read of what the step reads of it, by its own conditions.
        let wins = |strand: &str| -> Result<bool> {
            let names: Vec<String> = needs.iter().map(|&c| t.columns[c].name.clone()).collect();
            let select = names
                .iter()
                .map(|n| format!("{}.{}", quote(qualifier), quote(n)))
                .collect::<Vec<_>>()
                .join(", ");
            if select.is_empty() {
                return Ok(false);
            }
            let from = format!("{} {}", quote_name(&t.name), quote(qualifier));
            let conds: Vec<&Expr> = match std::ptr::eq(first, node) {
                true => self.own_wheres(node),
                false => Vec::new(),
            };
            let q = self.parsed(&select, &from, &conds)?;
            self.reads.strand_wins(&q, strand)
        };
        // A strand holds no system column.
        if needs.iter().any(|&c| crate::catalog::is_system(c)) {
            return Ok(None);
        }
        // A DISTINCT: read along the order whose leading levels lie most among its columns of this
        // table, its rows in runs of those levels' values, the items that hold them told to the step.
        if let super::strands::Led::Runs(_) = wants.led {
            let mine: Vec<(usize, usize)> = wants
                .by
                .iter()
                .zip(&wants.items)
                .filter_map(|(e, &i)| place(e).map(|p| (columns[p], i)))
                .collect();
            let Some((o, levels, items)) = super::strands::led_in_runs(t, &mine, &needs, None) else {
                return Ok(None);
            };
            let at: Option<Vec<usize>> =
                levels.iter().map(|c| columns.iter().position(|x| x == c)).collect();
            let Some(at) = at else {
                return Ok(None);
            };
            let strand = t.orders[o].name.clone();
            if !wins(&strand)? {
                return Ok(None);
            }
            if let Some(led) = self.in_order {
                led.set(Some(super::strands::Led::Runs(items)));
            }
            return Ok(Some(Along {
                node,
                strand,
                at,
                back: false,
            }));
        }
        let by: Option<Vec<usize>> = wants.by.iter().map(place).collect();
        let ordered: Option<Vec<usize>> = wants.ordered.iter().map(place).collect();
        let (Some(by), Some(ordered)) = (by, ordered) else {
            return Ok(None);
        };
        let (by_at, ordered_at) = (at_columns(&by), at_columns(&ordered));
        if by_at
            .iter()
            .chain(&ordered_at)
            .any(|&c| crate::catalog::is_system(c))
        {
            return Ok(None);
        }
        use super::strands::Led;
        // Read backward only by the snail itself.
        let backward = self.reads.snail().is_some();
        // A step's groups come along a strand read forward, its ORDER BY sorting them, only where
        // an aggregate is handed in among its items.
        let led = match wants.led {
            Led::GroupsBack(_) | Led::GroupsPart(_, true, _) if backward => wants.led,
            Led::GroupsBack(true) | Led::GroupsPart(_, true, true) => Led::Groups(false),
            Led::GroupsBack(false) | Led::GroupsPart(_, true, false) => return Ok(None),
            Led::Part(_, true) if !backward => return Ok(None),
            led => led,
        };
        // The GROUP BY's columns a unique key among them decides are left out of what it leads with.
        let by_at = match led {
            Led::Groups(_) | Led::GroupsBack(_) | Led::GroupsPart(..) => {
                super::strands::decided(t, &by_at)
            }
            _ => by_at,
        };
        let by: Vec<usize> = by.into_iter().filter(|&p| by_at.contains(&columns[p])).collect();
        let Some(o) = super::strands::led_by(t, &by_at, &ordered_at, &needs)
        else {
            // Groups whose ORDER BY's first items, GROUP BY columns each, an order leads with,
            // where none leads with all of its GROUP BY: read along it in runs of their values.
            let back = match led {
                Led::GroupsBack(_) => true,
                Led::GroupsPart(_, back, _) => back,
                _ => return Ok(None),
            };
            let firsts: Vec<usize> = (wants.sorted.iter())
                .map_while(|e| place(&e).map(|p| columns[p]))
                .take_while(|c| by_at.contains(c))
                .collect();
            let Some((k, o)) = (1..=firsts.len())
                .rev()
                .find_map(|k| super::strands::led_by(t, &[], &firsts[..k], &needs).map(|o| (k, o)))
            else {
                return Ok(None);
            };
            let at: Option<Vec<usize>> = t.orders[o].levels[..k]
                .iter()
                .map(|l| columns.iter().position(|&c| crate::catalog::Level::Column(c) == *l))
                .collect();
            let (Some(at), strand) = (at, t.orders[o].name.clone()) else {
                return Ok(None);
            };
            if !wins(&strand)? {
                return Ok(None);
            }
            if let Some(cell) = self.in_order {
                cell.set(Some(Led::GroupsIn(k, back)));
            }
            return Ok(Some(Along {
                node,
                strand,
                at,
                back,
            }));
        };
        let strand = t.orders[o].name.clone();
        let lead = by.len() + ordered.len();
        let at: Option<Vec<usize>> = t.orders[o].levels[..lead]
            .iter()
            .map(|l| columns.iter().position(|&c| crate::catalog::Level::Column(c) == *l))
            .collect();
        let Some(at) = at else {
            return Ok(None);
        };
        if !wins(&strand)? {
            return Ok(None);
        }
        // Groups that come in the order its ORDER BY asks, each of its items the strand's level in
        // turn, are sorted by nothing more; read backward only where that gives it. Those whose
        // ORDER BY's first items alone are the strand's levels in turn are sorted a run of them at
        // a time.
        let in_turn = wants
            .sorted
            .iter()
            .enumerate()
            .take_while(|(i, e)| {
                *i < by.len()
                    && place(e).is_some_and(|p| {
                        t.orders[o].levels[*i] == crate::catalog::Level::Column(columns[p])
                    })
            })
            .count();
        let given = !wants.sorted.is_empty() && in_turn == wants.sorted.len().min(by.len());
        let led = match (wants.led, led) {
            (Led::Groups(_), _) => Led::Groups(given),
            (_, Led::GroupsBack(_)) if given => led,
            (_, Led::GroupsBack(true)) => Led::Groups(false),
            (_, Led::GroupsBack(false)) => return Ok(None),
            (_, Led::GroupsPart(_, true, _)) if in_turn >= by.len() => Led::GroupsBack(false),
            (_, Led::GroupsPart(_, false, _)) if in_turn >= by.len() => Led::Groups(true),
            (_, Led::GroupsPart(_, back, f)) if in_turn > 0 => Led::GroupsPart(in_turn, back, f),
            (_, Led::GroupsPart(_, _, true)) => Led::Groups(false),
            (_, Led::GroupsPart(..)) => return Ok(None),
            (_, led) => led,
        };
        if let Some(cell) = self.in_order {
            cell.set(Some(led));
        }
        let back = matches!(led, Led::GroupsBack(_) | Led::GroupsPart(_, true, _) | Led::Part(_, true));
        Ok(Some(Along {
            node,
            strand,
            at,
            back,
        }))
    }

    /// A join of tables as the question path reads it, each USING written as its ON: none where it
    /// writes no such join. `first` where the join is the first of its FROM item.
    fn written(&self, node: &Node, _first: bool) -> Result<Option<String>> {
        let catalog = self.reads.catalog();
        Ok(Some(match &node.what {
            What::Table {
                table,
                qualifier,
                aliased: true,
                ..
            } => format!(
                "{} {}",
                quote_name(&catalog.tables[*table].name),
                quote(qualifier)
            ),
            What::Table { table, .. } => quote_name(&catalog.tables[*table].name),
            What::Join {
                left,
                right,
                kind,
                on,
                merged,
            } => {
                // The question path reads a join of a join and a table, left-deep.
                if matches!(right.what, What::Join { .. }) {
                    return Ok(None);
                }
                let Some(l) = self.written(left, false)? else {
                    return Ok(None);
                };
                let Some(r) = self.written(right, false)? else {
                    return Ok(None);
                };
                let mut conds: Vec<String> = Vec::new();
                for m in merged {
                    if !matches!(kind, Kind::Inner | Kind::Left) {
                        return Ok(None);
                    }
                    let (Some(a), Some(b)) =
                        (self.source(left, m.left), self.source(right, m.right))
                    else {
                        return Ok(None);
                    };
                    conds.push(format!("{a} = {b}"));
                }
                if let Some(on) = on {
                    // A bare name a USING merged reads the merged column, which the question path
                    // does not name, nor one named through the USING's alias.
                    let ws = words(&super::image::written(on));
                    let merged = |p: usize| self.from.aliases.iter().any(|a| a.star.contains(&p));
                    if (node.at..node.at + node.width).any(|p| {
                        let c = &self.from.columns[p];
                        (c.qualifier.is_none() || merged(p)) && ws.contains(&c.name)
                    })
                    {
                        return Ok(None);
                    }
                    conds.push(on.to_string());
                }
                let joining = match kind {
                    Kind::Inner => "JOIN",
                    Kind::Left => "LEFT JOIN",
                    Kind::Right => "RIGHT JOIN",
                    Kind::Full => "FULL JOIN",
                    Kind::Cross => "CROSS JOIN",
                };
                match (kind, conds.is_empty()) {
                    (Kind::Cross, _) => format!("{l} CROSS JOIN {r}"),
                    (_, true) => return Ok(None),
                    _ => format!("{l} {joining} {r} ON {}", conds.join(" AND ")),
                }
            }
            _ => return Ok(None),
        }))
    }

    /// The column of a table a merged column at a place holds the values of, as SQL names it: the
    /// table's own, or what a USING below it merged from the left.
    fn source(&self, node: &Node, place: usize) -> Option<String> {
        let c = &self.from.columns[place];
        if let Some(q) = &c.qualifier {
            return Some(format!(
                "{}.{}",
                quote(pipeline::unmarked(q)),
                quote(&c.name)
            ));
        }
        match &node.what {
            What::Join {
                left,
                right,
                kind: Kind::Inner | Kind::Left,
                merged,
                ..
            } => match merged.iter().find(|m| m.at == place) {
                Some(m) => self.source(left, m.left),
                None if (left.at..left.at + left.width).contains(&place) => {
                    self.source(left, place)
                }
                None => self.source(right, place),
            },
            _ => None,
        }
    }

    /// The columns a node's USINGs merge, made in a row of its values from `at`: the left side's
    /// value, the right side's for a RIGHT JOIN, the first not NULL for a FULL JOIN; each in the
    /// type the two meet in.
    fn merge(node: &Node, at: usize, row: &mut [Value]) -> Result<()> {
        Self::merge_read(node, at, row, &[])
    }

    /// Of the columns a node's USINGs merge, where `read` marks some by their place from `at`,
    /// those marked: every other column is left as it is. A merged column read reads its two.
    fn merged_read(node: &Node, at: usize, read: &mut [bool]) {
        let What::Join {
            left,
            right,
            merged,
            ..
        } = &node.what
        else {
            return;
        };
        for m in merged {
            if read[m.at - at] {
                read[m.left - at] = true;
                read[m.right - at] = true;
            }
        }
        Self::merged_read(left, at, read);
        Self::merged_read(right, at, read);
    }

    /// As `merge`, making only the merged columns `read` marks by their place from `at`; every one
    /// where it marks none.
    fn merge_read(node: &Node, at: usize, row: &mut [Value], read: &[bool]) -> Result<()> {
        let What::Join {
            left,
            right,
            kind,
            merged,
            ..
        } = &node.what
        else {
            return Ok(());
        };
        Self::merge_read(left, at, row, read)?;
        Self::merge_read(right, at, row, read)?;
        for m in merged {
            if !read.get(m.at - at).copied().unwrap_or(true) {
                continue;
            }
            let (l, r) = (&row[m.left - at], &row[m.right - at]);
            let (v, coerced) = match kind {
                Kind::Right => (r.clone(), m.coerced.1),
                Kind::Full if l.is_null() => (r.clone(), m.coerced.1),
                _ => (l.clone(), m.coerced.0),
            };
            row[m.at - at] = match m.ty {
                Some(ty) if coerced && !v.is_null() => coerce(v, ty, false)?,
                _ => v,
            };
        }
        Ok(())
    }

    /// Before a LATERAL subquery is made for the rows before it: each set of values they give it,
    /// which its tables are kept to the keys of, where they fit the room.
    fn foresee_lateral(&self, node: &Node, rows: &Rows, prefix: &[Value]) -> Result<()> {
        let What::Lateral { at, .. } = &node.what else {
            return Ok(());
        };
        let kept = &self.laterals[*at].1;
        if kept.around.borrow().is_some() {
            return Ok(());
        }
        let around: &[Value] = self.outer.map_or(&[], |o| &o.values);
        kept.foresee(rows, &mut |r| {
            let mut set = prefix.to_vec();
            set.extend(r.iter().cloned());
            set.extend(around.iter().cloned());
            set
        })
    }

    /// A LATERAL subquery's rows for the row before it, its columns and the query's around the
    /// step read as the query around it, each of its tables read from the file once.
    fn laterally(
        &mut self,
        node: &Node,
        at: usize,
        before: Option<(usize, &[Value])>,
    ) -> Result<Rows> {
        let (start, row): (usize, &[Value]) = before.unwrap_or((node.at, &[]));
        let (q, kept) = &self.laterals[at];
        let mut columns: Vec<Col> = self.from.columns[start..start + row.len()]
            .iter()
            .map(marked)
            .collect();
        let mut values = row.to_vec();
        if let Some(o) = self.outer {
            columns.extend(o.columns.iter().map(marked));
            values.extend(o.values.iter().cloned());
        }
        let outer = Outer {
            columns: columns.into(),
            values,
            kept,
            clause: None,
            unseen: Vec::new(),
        };
        let cached = super::subqueries::Cached {
            reads: self.asked.reads,
            kept,
        };
        let asked = Asked {
            reads: &cached,
            answer_kept: true,
            ..self.asked
        };
        let (m, _) = named_alike(kept, || {
            made_by(asked, q, self.made, self.casings, Some(&outer), self.accrued)
        })?;
        m.into_rows()
    }

    /// A function's rows for the row before it, or for none where nothing comes before it; in a
    /// subquery, for the row of the query around it too, whose columns its arguments may read.
    /// Several functions are read side by side, as many rows as the longest gives, a shorter one's
    /// columns NULL past its last. They are handed to `each` whole, but a lone series's a chunk at
    /// a time as it makes them, the statement's timeout read at each.
    fn called(
        &mut self,
        node: &Node,
        call: &Call,
        before: Option<(usize, &[Value])>,
        each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<()> {
        let (start, row) = before.unwrap_or((node.at, &[]));
        let mut columns = self.from.frame_columns(start, row.len());
        let mut cols = self.from.columns[start..start + row.len()].to_vec();
        let mut row = row.to_vec();
        if let Some(o) = self.outer {
            let at = self.from.outer_at;
            columns.extend(self.from.frame_columns(at, self.from.columns.len() - at));
            cols.extend_from_slice(&self.from.columns[at..]);
            row.extend(o.values.iter().cloned());
        }
        // Its arguments' scalar subqueries, read over the row before it.
        let exprs: Vec<&Expr> = call.functions.iter().map(|c| &c.expr).collect();
        let of = super::subqueries::Plans::of_exprs;
        let (plans, seeded) = of(self.asked, &exprs, &cols, self.made, self.casings)?;
        let subs = super::subqueries::Subs::new(
            &plans,
            self.asked,
            self.made,
            self.casings,
            &cols,
            self.accrued,
        );
        let mut typed = None;
        if !seeded.is_empty() {
            let mut t = self.types.clone();
            t.extend(seeded);
            typed = Some(t);
        }
        let frame = pipeline::Frame {
            found: Default::default(),
            columns,
            params: self.params,
            release: self.release,
            casings: self.casings,
            types: typed.as_ref().unwrap_or(self.types),
            now: self.now,
            subqueries: (!plans.is_empty()).then_some(&subs as &dyn pipeline::Subqueries),
            reads: Some(self.reads),
            below: None,
        };
        // A function's columns of one value it gives.
        let laid = |c: &Called, v: Value, out: &mut Vec<Value>| -> Result<()> {
            match (c.width, &v) {
                (1, _) if !c.spread => out.push(v),
                (_, Value::Null) => out.extend(vec![Value::Null; c.width]),
                (_, v) => out.extend(pipeline::record_values(v, c.width)?),
            }
            Ok(())
        };
        let counted = |i: usize, out: &mut Vec<Value>| {
            if call.ordinality {
                out.push(Value::Int(i as i64 + 1));
            }
        };
        if let [c] = call.functions.as_slice() {
            let ty = self.from.columns[node.at].ty;
            if let Some(series) = pipeline::call_series(&c.expr, &row, &frame, ty)? {
                let mut hand = |rows: Vec<Vec<Value>>| {
                    super::settings::in_time()?;
                    each(rows)
                };
                let mut chunk = Chunk::new(&mut hand);
                for (i, v) in series.enumerate() {
                    let mut out = Vec::with_capacity(node.width);
                    laid(c, v?, &mut out)?;
                    counted(i, &mut out);
                    chunk.push(out)?;
                }
                return chunk.finish();
            }
        }
        let mut values = Vec::with_capacity(call.functions.len());
        let mut at = node.at;
        for c in &call.functions {
            let ty = self.from.columns[at].ty;
            at += c.width;
            if let Some(record) = c.record {
                values.push(pipeline::defined_rows(&c.expr, &row, &frame, record)?);
                continue;
            }
            values.push(match pipeline::call_series(&c.expr, &row, &frame, ty)? {
                Some(series) => series.collect::<Result<Vec<_>>>()?,
                None => pipeline::call_rows(&c.expr, &row, &frame)?,
            });
        }
        let longest = values.iter().map(Vec::len).max().unwrap_or(0);
        let mut values: Vec<_> = values.into_iter().map(Vec::into_iter).collect();
        let mut rows = Vec::with_capacity(longest);
        for i in 0..longest {
            let mut out = Vec::with_capacity(node.width);
            for (c, vs) in call.functions.iter().zip(&mut values) {
                match vs.next() {
                    Some(v) => laid(c, v, &mut out)?,
                    None => out.extend(vec![Value::Null; c.width]),
                }
            }
            counted(i, &mut out);
            rows.push(out);
        }
        each(rows)
    }

}

/// A value in a type, as an implicit cast takes it: an oid and a reg* type, binary-coercible,
/// each the other's value relabeled.
pub(super) fn coerce(v: Value, ty: ColumnType, quoted: bool) -> Result<Value> {
    if let Value::Scalar(from, k) = &v {
        if from.is_oid() && ty.is_oid() {
            return Ok(Value::Scalar(ty, *k));
        }
    }
    Ok(pipeline::part_value(ty, &pipeline::part_of(ty, v, quoted)?))
}

/// The column holding a table's order where it carries a window: its one level, unique, a column
/// NOT NULL or holding at most one NULL, last.
fn along(table: &Table) -> Option<usize> {
    let order = table.orders.iter().find(|o| o.table_order)?;
    match (order.unique, order.levels.as_slice()) {
        (true, [crate::catalog::Level::Column(c)])
            if table.columns[*c].not_null || (!order.nulls_first[0] && !order.nulls_distinct) =>
        {
            Some(*c)
        }
        _ => None,
    }
}

/// Each bare name a step's own expressions read that no column of its FROM bears and that names one
/// of its FROM's relations, by its alias or a table's name, read as that relation's whole row, as
/// PostgreSQL's parser reads a lone name: a row of the relation's columns, of a table's row type, or
/// of a record of the columns' names and types; an item so written keeps the name as its own. A
/// name in ORDER BY or GROUP BY the select list gives an item is that item's. A relation's star
/// where an expression stands, or among a call's arguments, is its whole row too; among ROW's, its
/// columns, each an argument; and in a subquery's select list, where the subquery's own FROM names
/// no relation so, its columns as the subquery reads the query's around it. Each row made, by its
/// place, with its type. A star of a relation neither its FROM nor a query around it holds is
/// refused in PostgreSQL's words.
fn whole_rows(
    q: &mut Query,
    from: &From,
    catalog: &Catalog,
    outer: Option<&Outer>,
) -> Result<Vec<(*const Expr, ColumnType)>> {
    use sqlparser::ast::{VisitMut, VisitorMut};
    use std::ops::ControlFlow;
    let SetExpr::Select(s) = q.body.as_mut() else {
        return Ok(Vec::new());
    };
    let typed = from.typed();
    let leaves = from.named_leaves();
    // A relation an outer join may leave NULL: the place of a table's tableoid, or of the column
    // past any other's own, NULL only where the join left the relation's row NULL.
    let mut nulled = Vec::new();
    for n in &from.items {
        n.nulled(false, &mut nulled);
    }
    let unmatched = |leaf: &Node| -> Option<usize> {
        if !nulled.iter().any(|n| std::ptr::eq(*n, leaf)) {
            return None;
        }
        match &leaf.what {
            What::Table { .. } => (leaf.at..leaf.at + leaf.width)
                .find(|p| !leaf.star.contains(p) && typed[*p].1 == "tableoid"),
            _ => leaf.told.then(|| leaf.at + leaf.width - 1),
        }
    };
    // A relation's row, its type, and what tells where an outer join left it NULL.
    let row_of_leaf = |leaf: &Node| -> Option<(Expr, ColumnType, Option<Expr>)> {
        // A function's of one scalar column, that column.
        if let [p] = leaf.star.as_slice() {
            if typed[*p].0.as_deref().is_some_and(|q| q.starts_with(pipeline::SCALAR)) {
                let column = Expr::Identifier(Ident::with_quote('"', format!("{MERGED}{p}")));
                return Some((Expr::Nested(Box::new(column)), typed[*p].2?, None));
            }
        }
        let fields: Vec<crate::composed::Field> = leaf
            .star
            .iter()
            .map(|&p| Some(crate::composed::Field::new(&typed[p].1, typed[p].2?)))
            .collect::<Option<_>>()?;
        // A table read through the step computing its virtual columns is still the table.
        let computed = match &leaf.what {
            What::Made { name, .. } => name
                .strip_prefix(super::COMPUTED)
                .and_then(|i| i.parse::<usize>().ok())
                .filter(|&i| i < catalog.tables.len()),
            _ => None,
        };
        let ty = match (&leaf.what, computed.as_ref()) {
            (What::Table { table, .. }, _) | (_, Some(table)) => {
                let name = &catalog.tables[*table].name;
                super::handed::table_row(name).unwrap_or_else(|| {
                    crate::composed::type_of(crate::composed::Composed::Record {
                        name: name.clone(),
                        fields,
                    })
                })
            }
            // A view's, of the view's row type.
            (What::Made { name, .. }, _) if viewed(name).is_some() => {
                crate::composed::type_of(crate::composed::Composed::Record {
                    name: viewed(name).unwrap_or_default(),
                    fields,
                })
            }
            _ => crate::composed::type_of(crate::composed::Composed::Record {
                name: "record".into(),
                fields,
            }),
        };
        let parts = leaf
            .star
            .iter()
            .map(|p| Expr::Identifier(Ident::with_quote('"', format!("{MERGED}{p}"))))
            .collect();
        let told = unmatched(leaf)
            .map(|p| Expr::Identifier(Ident::with_quote('"', format!("{MERGED}{p}"))));
        Some((Expr::Tuple(parts), ty, told))
    };
    // A name's relation's row, its type, and what tells where an outer join left it NULL, where no
    // column bears the name.
    let row_of = |name: &str| -> Option<(Expr, ColumnType, Option<Expr>)> {
        let columns = typed.iter().map(|(q, n, _)| (q.as_deref(), n.as_str()));
        if !pipeline::naming(columns, None, name).is_empty() {
            return None;
        }
        let leaf = leaves.iter().find(|l| l.leaf_named() == Some(name))?;
        row_of_leaf(leaf)
    };
    // A name's relation's row as a query inside the step reads it, where no column bears the name:
    // a row of the relation's columns, each named through the relation; a table's of its row type,
    // NULL where an outer join left it NULL.
    let outer_row = |name: &str| -> Option<Expr> {
        let columns = typed.iter().map(|(q, n, _)| (q.as_deref(), n.as_str()));
        let borne = pipeline::naming(columns, None, name);
        // A function's of one scalar column, that column.
        if let [p] = borne.as_slice() {
            if typed[*p].0.as_deref().and_then(|q| q.strip_prefix(pipeline::SCALAR)) == Some(name) {
                return Some(Expr::Identifier(Ident::with_quote('"', name)));
            }
        }
        if !borne.is_empty() {
            return None;
        }
        let leaf = leaves.iter().find(|l| l.leaf_named() == Some(name))?;
        let column = |p: usize| {
            Expr::CompoundIdentifier(vec![
                Ident::with_quote('"', name),
                Ident::with_quote('"', typed[p].1.clone()),
            ])
        };
        let row = Expr::Tuple(leaf.star.iter().map(|&p| column(p)).collect());
        let What::Table { table, .. } = &leaf.what else {
            let row = super::typed::whole_row(leaf.star.iter().map(|&p| column(p)).collect());
            return Some(match unmatched(leaf) {
                Some(at) => unless_left_null(row, column(at)),
                None => row,
            });
        };
        // The table's row type by the table's key, as the catalog holds it.
        let key = &catalog.tables[*table].name;
        let (schema, own) = crate::path::parts(key);
        let parts = match own == key {
            true => vec![Ident::with_quote('"', own)],
            false => vec![Ident::with_quote('"', schema), Ident::with_quote('"', own)],
        };
        let row = Expr::Cast {
            kind: sqlparser::ast::CastKind::Cast,
            expr: Box::new(row),
            data_type: DataType::Custom(ObjectName::from(parts), Vec::new()),
            format: None,
        };
        Some(match unmatched(leaf) {
            Some(p) => unless_left_null(row, column(p)),
            None => row,
        })
    };
    // A star's relation's row, its type, its columns' names, and what tells where an outer join
    // left it NULL.
    let star_of = |n: &ObjectName| -> Option<(Expr, ColumnType, Vec<String>, Option<Expr>)> {
        let leaf = star_leaf(&leaves, catalog, n)?;
        let (row, ty, told) = row_of_leaf(leaf)?;
        Some((row, ty, leaf.star.iter().map(|&p| typed[p].1.clone()).collect(), told))
    };
    // The refusal of a star no relation of the FROM holds, where no query around it holds one.
    let unheld = |n: &ObjectName| -> Option<Error> {
        let q = match n.0.len() {
            1 => crate::catalog::object_name(n),
            _ => {
                let names: Vec<String> = crate::catalog::object_name(n)
                    .split('.')
                    .map(str::to_string)
                    .collect();
                pipeline::qualified(&names)
            }
        };
        if let Some(e) = pipeline::too_many_names(&q, "*") {
            return Some(e);
        }
        let around = outer.is_some_and(|o| {
            o.columns
                .iter()
                .any(|c| pipeline::answers_to(c.qualifier.as_deref(), &q))
        });
        (!around).then(|| from.no_entry(catalog, &q))
    };
    type Starred = (Expr, ColumnType, Vec<String>, Option<Expr>);
    struct Rows<'r> {
        row_of: &'r dyn Fn(&str) -> Option<(Expr, ColumnType, Option<Expr>)>,
        outer_row: &'r dyn Fn(&str) -> Option<Expr>,
        catalog: &'r Catalog,
        // The columns each subquery met so far reads in its FROM, where each is a table's or a
        // derived table's whose names its select list gives, the latter by the query that makes them.
        reads: Vec<Option<Vec<(Option<*const Query>, String)>>>,
        // The queries being met, the outermost first.
        inside: Vec<*const Query>,
        star_of: &'r dyn Fn(&ObjectName) -> Option<Starred>,
        unheld: &'r dyn Fn(&ObjectName) -> Option<Error>,
        depth: usize,
        // The names each subquery met so far binds in its FROM, the outermost first.
        bound: Vec<Vec<String>>,
        made: Vec<(*const Expr, ColumnType)>,
        refused: Option<Error>,
        // The field names a composite's fields are selected by, which name no relation.
        fields: HashSet<*const Expr>,
    }
    impl Rows<'_> {
        // In parentheses, a value compared as a composite is, not a row constructor's fields one
        // by one; NULL where `told` is.
        fn whole(&mut self, row: Expr, ty: ColumnType, told: Option<Expr>) -> Expr {
            let row = Box::new(row);
            self.made.push((row.as_ref() as *const Expr, ty));
            match told {
                Some(t) => unless_left_null(Expr::Nested(row), t),
                None => Expr::Nested(row),
            }
        }

        // Whether a bare name inside the queries met so far names one of the step's relations:
        // none of them binds it or reads a column of it, a derived table's columns no name inside
        // the query that makes them.
        fn free(&self, n: &str) -> bool {
            !self.bound.iter().flatten().any(|b| b == n)
                && self.reads.iter().all(|r| {
                    r.as_ref().is_some_and(|r| {
                        !r.iter().any(|(by, c)| {
                            c == n && !by.is_some_and(|q| self.inside.contains(&q))
                        })
                    })
                })
        }

        // A star no relation holds, refused: the first met.
        fn unheld(&mut self, n: &ObjectName) -> ControlFlow<()> {
            match (self.unheld)(n) {
                Some(e) => {
                    self.refused.get_or_insert(e);
                    ControlFlow::Break(())
                }
                None => ControlFlow::Continue(()),
            }
        }
    }
    impl VisitorMut for Rows<'_> {
        type Break = ();
        fn pre_visit_query(&mut self, q: &mut Query) -> ControlFlow<()> {
            self.depth += 1;
            self.inside.push(q as *const Query);
            let SetExpr::Select(s) = q.body.as_mut() else {
                self.bound.push(Vec::new());
                return ControlFlow::Continue(());
            };
            let mut binds = Vec::new();
            let mut reads = Some(Vec::new());
            for t in &s.from {
                bound_names(&t.relation, &mut binds);
                for j in &t.joins {
                    bound_names(&j.relation, &mut binds);
                }
                for f in std::iter::once(&t.relation).chain(t.joins.iter().map(|j| &j.relation)) {
                    let table = match f {
                        TableFactor::Table { name, args: None, .. } => {
                            self.catalog.table_named(&crate::catalog::object_name(name))
                        }
                        _ => None,
                    };
                    let derived = match f {
                        TableFactor::Derived {
                            subquery, alias, ..
                        } => derived_names(subquery, alias.as_ref())
                            .map(|n| (subquery.as_ref() as *const Query, n)),
                        _ => None,
                    };
                    match (table, derived, reads.as_mut()) {
                        (Some(t), _, Some(r)) => {
                            r.extend(t.columns.iter().map(|c| (None, c.name.clone())))
                        }
                        (None, Some((q, names)), Some(r)) => {
                            r.extend(names.into_iter().map(|n| (Some(q), n)))
                        }
                        _ => reads = None,
                    }
                }
            }
            self.bound.push(binds);
            self.reads.push(reads);
            let mut items = Vec::with_capacity(s.projection.len());
            for item in s.projection.drain(..) {
                // A bare name read as the step's relation's row still names its column.
                if let SelectItem::UnnamedExpr(Expr::Identifier(i)) = &item {
                    let n = crate::catalog::ident(i);
                    if (self.outer_row)(&n).is_some() && self.free(&n) {
                        items.push(SelectItem::ExprWithAlias {
                            expr: Expr::Identifier(i.clone()),
                            alias: i.clone(),
                        });
                        continue;
                    }
                }
                let SelectItem::QualifiedWildcard(
                    sqlparser::ast::SelectItemQualifiedWildcardKind::ObjectName(n),
                    o,
                ) = &item
                else {
                    items.push(item);
                    continue;
                };
                let last = n.0.last().and_then(|p| p.as_ident()).map(crate::catalog::ident);
                let own = last
                    .as_ref()
                    .is_some_and(|l| self.bound.iter().flatten().any(|b| b == l));
                match (self.star_of)(n).filter(|_| !own && o.to_string().is_empty()) {
                    Some((_, _, columns, _)) => items.extend(columns.into_iter().map(|c| {
                        let mut parts: Vec<Ident> =
                            n.0.iter().filter_map(|p| p.as_ident().cloned()).collect();
                        parts.push(Ident::with_quote('"', c));
                        SelectItem::UnnamedExpr(Expr::CompoundIdentifier(parts))
                    })),
                    None => items.push(item),
                }
            }
            s.projection = items;
            ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _: &mut Query) -> ControlFlow<()> {
            self.depth -= 1;
            self.inside.pop();
            self.bound.pop();
            self.reads.pop();
            ControlFlow::Continue(())
        }
        fn pre_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
            if let Expr::CompoundFieldAccess { access_chain, .. } = e {
                for a in access_chain {
                    if let sqlparser::ast::AccessExpr::Dot(x) = a {
                        self.fields.insert(x as *const Expr);
                    }
                }
            }
            ControlFlow::Continue(())
        }
        fn post_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
            // A bare name inside a query of the step's that names one of the step's relations,
            // none of the queries between binding it or reading a column of it: that relation's
            // row, read from the step around.
            if self.depth != 0 {
                let free = |rows: &Self, n: &str| rows.free(n);
                let field = self.fields.contains(&(e as *const Expr));
                match e {
                    Expr::Identifier(i) if !field => {
                        let n = crate::catalog::ident(i);
                        if let Some(row) = (self.outer_row)(&n).filter(|_| free(self, &n)) {
                            *e = row;
                        }
                    }
                    // A star of such a relation among a call's arguments, its row too.
                    Expr::Function(f) => {
                        if let FunctionArguments::List(list) = &mut f.args {
                            for a in &mut list.args {
                                let FunctionArg::Unnamed(FunctionArgExpr::QualifiedWildcard(n)) =
                                    a
                                else {
                                    continue;
                                };
                                let [part] = n.0.as_slice() else { continue };
                                let Some(name) = part.as_ident().map(crate::catalog::ident) else {
                                    continue;
                                };
                                if let Some(row) =
                                    (self.outer_row)(&name).filter(|_| free(self, &name))
                                {
                                    let row = FunctionArgExpr::Expr(row);
                                    *a = FunctionArg::Unnamed(row);
                                }
                            }
                        }
                    }
                    _ => {}
                }
                return ControlFlow::Continue(());
            }
            match e {
                Expr::Identifier(_) if self.fields.contains(&(e as *const Expr)) => {}
                Expr::Identifier(i) => {
                    if let Some((row, ty, told)) = (self.row_of)(&crate::catalog::ident(i)) {
                        *e = self.whole(row, ty, told);
                    }
                }
                Expr::QualifiedWildcard(n, _) => match (self.star_of)(n) {
                    Some((row, ty, _, told)) => *e = self.whole(row, ty, told),
                    None => return self.unheld(n),
                },
                Expr::Function(f) => {
                    let spread = crate::catalog::object_name(&f.name).eq_ignore_ascii_case("row");
                    let FunctionArguments::List(list) = &mut f.args else {
                        return ControlFlow::Continue(());
                    };
                    let mut args = Vec::with_capacity(list.args.len());
                    for a in list.args.drain(..) {
                        let FunctionArg::Unnamed(FunctionArgExpr::QualifiedWildcard(n)) = &a else {
                            args.push(a);
                            continue;
                        };
                        match ((self.star_of)(n), spread) {
                            (Some((Expr::Tuple(parts), _, _, _)), true) => args.extend(
                                parts
                                    .into_iter()
                                    .map(|p| FunctionArg::Unnamed(FunctionArgExpr::Expr(p))),
                            ),
                            (Some((row, ty, _, told)), false) => args.push(FunctionArg::Unnamed(
                                FunctionArgExpr::Expr(self.whole(row, ty, told)),
                            )),
                            (None, _) => {
                                let _ = self.unheld(n);
                                args.push(a)
                            }
                            (Some((row, _, _, _)), true) => {
                                args.push(FunctionArg::Unnamed(FunctionArgExpr::Expr(row)))
                            }
                        }
                    }
                    list.args = args;
                }
                _ => {}
            }
            ControlFlow::Continue(())
        }
    }
    // An item that is such a name, alone or cast, keeps the name.
    for item in &mut s.projection {
        let SelectItem::UnnamedExpr(e) = item else {
            continue;
        };
        let mut root = &*e;
        while let Expr::Cast { expr: x, .. } | Expr::Nested(x) = root {
            root = x;
        }
        if matches!(root, Expr::Identifier(i) if row_of(&crate::catalog::ident(i)).is_some()) {
            let alias = Ident::with_quote('"', pipeline::default_name(e));
            *item = SelectItem::ExprWithAlias {
                expr: e.clone(),
                alias,
            };
        }
    }
    let named: Vec<String> = s
        .projection
        .iter()
        .filter_map(|item| match item {
            SelectItem::UnnamedExpr(e) => Some(pipeline::default_name(e)),
            SelectItem::ExprWithAlias { alias, .. } => Some(crate::catalog::ident(alias)),
            _ => None,
        })
        .collect();
    let output =
        |e: &Expr| matches!(e, Expr::Identifier(i) if named.contains(&crate::catalog::ident(i)));
    let mut rows = Rows {
        row_of: &row_of,
        outer_row: &outer_row,
        catalog,
        reads: Vec::new(),
        inside: Vec::new(),
        star_of: &star_of,
        unheld: &unheld,
        depth: 0,
        bound: Vec::new(),
        made: Vec::new(),
        refused: None,
        fields: HashSet::new(),
    };
    for item in &mut s.projection {
        if let SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } = item {
            let _ = e.visit(&mut rows);
        }
    }
    for e in s.selection.iter_mut().chain(s.having.iter_mut()) {
        let _ = e.visit(&mut rows);
    }
    // A bare name the select list gives an item, in GROUP BY or ORDER BY, is that item.
    if let sqlparser::ast::GroupByExpr::Expressions(g, _) = &mut s.group_by {
        for e in g.iter_mut().filter(|e| !output(e)) {
            let _ = e.visit(&mut rows);
        }
    }
    if let Some(sqlparser::ast::OrderByKind::Expressions(os)) =
        q.order_by.as_mut().map(|o| &mut o.kind)
    {
        for o in os.iter_mut().filter(|o| !output(&o.expr)) {
            let _ = o.expr.visit(&mut rows);
        }
    }
    match rows.refused {
        Some(e) => Err(e),
        None => Ok(rows.made),
    }
}

/// The names of a derived table's columns, as its alias and its select list give them; none where
/// a name is not known before the table is made (a star, an item PostgreSQL names by its own rules).
fn derived_names(q: &Query, alias: Option<&TableAlias>) -> Option<Vec<String>> {
    fn named(e: &Expr) -> Option<String> {
        match e {
            Expr::Identifier(i) => Some(crate::catalog::ident(i)),
            Expr::CompoundIdentifier(parts) => parts.last().map(crate::catalog::ident),
            Expr::Function(f) => Some(pipeline::function_name(f)),
            Expr::Cast { expr, .. } | Expr::Nested(expr) => named(expr),
            _ => None,
        }
    }
    let mut names = match q.body.as_ref() {
        SetExpr::Select(s) => s
            .projection
            .iter()
            .map(|item| match item {
                SelectItem::UnnamedExpr(e) => named(e),
                SelectItem::ExprWithAlias { alias, .. } => Some(crate::catalog::ident(alias)),
                _ => None,
            })
            .collect::<Option<Vec<String>>>()?,
        SetExpr::Values(v) => {
            let width = v.rows.first().map_or(0, |r| r.len());
            (1..=width).map(|i| format!("column{i}")).collect()
        }
        _ => return None,
    };
    if let Some(a) = alias {
        for (n, c) in names.iter_mut().zip(&a.columns) {
            *n = crate::catalog::ident(&c.name);
        }
    }
    Some(names)
}

/// The names a relation of a FROM binds its columns by: its alias, or a table's or a function's
/// own name; a join's, each of its sides'.
fn bound_names(f: &TableFactor, out: &mut Vec<String>) {
    match f {
        TableFactor::NestedJoin {
            table_with_joins,
            alias,
        } => match alias {
            Some(a) => out.push(crate::catalog::ident(&a.name)),
            None => {
                bound_names(&table_with_joins.relation, out);
                for j in &table_with_joins.joins {
                    bound_names(&j.relation, out);
                }
            }
        },
        TableFactor::Table { name, alias, .. } | TableFactor::Function { name, alias, .. } => {
            out.push(match alias {
                Some(a) => crate::catalog::ident(&a.name),
                None => {
                    let full = crate::catalog::object_name(name);
                    full.rsplit('.').next().unwrap_or(&full).to_string()
                }
            })
        }
        TableFactor::Derived { alias: Some(a), .. }
        | TableFactor::UNNEST { alias: Some(a), .. }
        | TableFactor::TableFunction { alias: Some(a), .. } => {
            out.push(crate::catalog::ident(&a.name))
        }
        _ => {}
    }
}

/// Whether a step's FROM holds an outer join and the step, or a query inside it, may read the whole
/// row of a relation of that FROM: a bare name or a star of one of its names where an expression
/// stands.
fn reads_a_nulled_row(q: &Query) -> bool {
    use sqlparser::ast::{FunctionArgExpr as A, JoinOperator as J, Visit, Visitor};
    use std::ops::ControlFlow;
    let SetExpr::Select(s) = q.body.as_ref() else {
        return false;
    };
    fn outer(t: &sqlparser::ast::TableWithJoins) -> bool {
        let nested = |f: &TableFactor| {
            matches!(f, TableFactor::NestedJoin { table_with_joins, .. } if outer(table_with_joins))
        };
        nested(&t.relation)
            || t.joins.iter().any(|j| {
                nested(&j.relation)
                    || matches!(
                        j.join_operator,
                        J::Left(_)
                            | J::LeftOuter(_)
                            | J::Right(_)
                            | J::RightOuter(_)
                            | J::FullOuter(_)
                    )
            })
    }
    if !s.from.iter().any(outer) {
        return false;
    }
    fn names(f: &TableFactor, out: &mut Vec<String>) {
        bound_names(f, out);
        if let TableFactor::NestedJoin {
            table_with_joins, ..
        } = f
        {
            names(&table_with_joins.relation, out);
            for j in &table_with_joins.joins {
                names(&j.relation, out);
            }
        }
    }
    let mut bound = Vec::new();
    for t in &s.from {
        names(&t.relation, &mut bound);
        for j in &t.joins {
            names(&j.relation, &mut bound);
        }
    }
    struct Rows<'b>(&'b [String]);
    impl Rows<'_> {
        fn names(&self, n: &ObjectName) -> bool {
            n.0.last()
                .and_then(|p| p.as_ident())
                .is_some_and(|i| self.0.contains(&crate::catalog::ident(i)))
        }
    }
    impl Visitor for Rows<'_> {
        type Break = ();
        fn pre_visit_expr(&mut self, e: &Expr) -> ControlFlow<()> {
            let read = match e {
                Expr::Identifier(i) => self.0.contains(&crate::catalog::ident(i)),
                Expr::QualifiedWildcard(n, _) => self.names(n),
                Expr::Function(f) => match &f.args {
                    FunctionArguments::List(l) => l.args.iter().any(|a| {
                        matches!(a, FunctionArg::Unnamed(A::QualifiedWildcard(n)) if self.names(n))
                    }),
                    _ => false,
                },
                _ => false,
            };
            match read {
                true => ControlFlow::Break(()),
                false => ControlFlow::Continue(()),
            }
        }
    }
    q.visit(&mut Rows(&bound)).is_break()
}

/// A whole row, NULL where `told` is: `CASE WHEN told IS NOT NULL THEN row END`.
fn unless_left_null(row: Expr, told: Expr) -> Expr {
    Expr::Case {
        case_token: sqlparser::ast::helpers::attached_token::AttachedToken::empty(),
        end_token: sqlparser::ast::helpers::attached_token::AttachedToken::empty(),
        operand: None,
        conditions: vec![sqlparser::ast::CaseWhen {
            condition: Expr::IsNotNull(Box::new(told)),
            result: row,
        }],
        else_result: None,
    }
}

/// The relation a qualified star names among a FROM's, by its alias or its name, or by a table's
/// schema and name where it names no alias.
fn star_leaf<'n>(leaves: &[&'n Node], catalog: &Catalog, n: &ObjectName) -> Option<&'n Node> {
    let q = match n.0.len() {
        1 => crate::catalog::object_name(n),
        _ => {
            let names: Vec<String> = crate::catalog::object_name(n)
                .split('.')
                .map(str::to_string)
                .collect();
            pipeline::qualified(&names)
        }
    };
    leaves
        .iter()
        .find(|l| match (&l.what, q.strip_prefix(pipeline::TABLE)) {
            (
                What::Table {
                    table,
                    aliased: false,
                    ..
                },
                Some(full),
            ) => crate::oids::full(&catalog.tables[*table].name) == full,
            (_, Some(_)) => false,
            (_, None) => l.leaf_named() == Some(q.as_str()),
        })
        .copied()
}

/// A star in a select list read as the columns it names, each by its place in the FROM's row.
fn starred(projection: &mut Vec<SelectItem>, from: &From, catalog: &Catalog) -> Result<()> {
    let mut out = Vec::with_capacity(projection.len());
    let by_place = |places: Vec<usize>| -> Vec<SelectItem> {
        places
            .into_iter()
            .map(|p| SelectItem::ExprWithAlias {
                expr: Expr::Identifier(Ident::with_quote('"', format!("{MERGED}{p}"))),
                alias: Ident::with_quote('"', from.columns[p].name.clone()),
            })
            .collect()
    };
    for item in projection.drain(..) {
        match item {
            SelectItem::Wildcard(o) => {
                if o.to_string() != "" {
                    return Err(Error::new(format!("* {o} is not read")));
                }
                if from.items.is_empty() {
                    return Err(Error::new("SELECT * with no tables specified is not valid"));
                }
                out.extend(by_place(from.star()));
            }
            SelectItem::QualifiedWildcard(kind, o) => {
                if o.to_string() != "" {
                    return Err(Error::new(format!("{kind}.* {o} is not read")));
                }
                let (q, n) = match &kind {
                    sqlparser::ast::SelectItemQualifiedWildcardKind::ObjectName(n)
                        if n.0.len() > 1 =>
                    {
                        let names: Vec<String> = crate::catalog::object_name(n)
                            .split('.')
                            .map(str::to_string)
                            .collect();
                        (pipeline::qualified(&names), n)
                    }
                    sqlparser::ast::SelectItemQualifiedWildcardKind::ObjectName(n) => {
                        (crate::catalog::object_name(n), n)
                    }
                    other => return Err(Error::new(format!("{other}.* is not read"))),
                };
                if let Some(e) = pipeline::too_many_names(&q, "*") {
                    return Err(e);
                }
                let leaves = from.named_leaves();
                let found =
                    star_leaf(&leaves, catalog, n).ok_or_else(|| from.no_entry(catalog, &q))?;
                out.extend(by_place(found.star.clone()));
            }
            other => out.push(other),
        }
    }
    *projection = out;
    Ok(())
}

/// What a row's expansion, `(x).*`, stands for: a relation's star, or x's fields, each with its name.
enum Expanded {
    Star(ObjectName),
    Fields(Vec<(Expr, String)>),
}

/// Each row's expansion a step's select list holds written out, as PostgreSQL's parser writes it:
/// of a relation's name no column bears, or of its star, the relation's star; else x's fields,
/// `(x).f` named f; and each a ROW of the step holds, as those values. The stars are written before
/// the step's stars are read (`rows` none), the fields once its whole rows are (`rows` theirs), x
/// typed over the FROM's columns, those of the query around it and those rows, each whole row a
/// field reads given its type. One whose type is not known is refused: a column's by its name where
/// no one column bears it, in PostgreSQL's words.
fn rows_written_out(
    q: &mut Query,
    from: &From,
    catalog: &Catalog,
    outer: Option<&Outer>,
    release: u8,
    rows: Option<&mut Vec<(*const Expr, ColumnType)>>,
) -> Result<()> {
    use sqlparser::ast::{SelectItemQualifiedWildcardKind as Kind, VisitMut, VisitorMut};
    use std::ops::ControlFlow;
    let mut columns = from.typed();
    if let Some(o) = outer {
        columns.extend(o.columns.iter().map(|c| (c.qualifier.clone(), c.name.clone(), c.ty)));
    }
    let leaves = from.named_leaves();
    let naming = |q: Option<&str>, n: &str| {
        pipeline::naming(
            columns.iter().map(|(cq, cn, _)| (cq.as_deref(), cn.as_str())),
            q,
            n,
        )
    };
    let fields_too = rows.is_some();
    let seeded: Vec<(*const Expr, ColumnType)> = rows.as_deref().cloned().unwrap_or_default();
    // The whole rows the fields written read, each with its type.
    let held: std::cell::RefCell<Vec<(Expr, ColumnType)>> = Default::default();
    let written = |a: &FunctionArgExpr| -> Result<Option<Expanded>> {
        let x = match a {
            FunctionArgExpr::QualifiedWildcard(n) => return Ok(Some(Expanded::Star(n.clone()))),
            FunctionArgExpr::Expr(x) => x,
            other => return Err(Error::new(format!("({other}).* is not read"))),
        };
        let mut x = x;
        while let Expr::Nested(inner) = x {
            x = inner;
        }
        if let Expr::Identifier(i) = x {
            let n = crate::catalog::ident(i);
            if naming(None, &n).is_empty()
                && leaves.iter().any(|l| l.leaf_named() == Some(n.as_str()))
            {
                return Ok(Some(Expanded::Star(ObjectName::from(vec![i.clone()]))));
            }
        }
        if !fields_too {
            return Ok(None);
        }
        let mut typing = typed::Typing {
            columns: &columns,
            release,
            types: seeded.iter().copied().collect(),
        };
        let ty = typing.type_of(x)?;
        if let Some(fields) = super::image::fields_written(x, ty, &columns)? {
            let _ = sqlparser::ast::visit_expressions(x, |e| {
                let at = e as *const Expr;
                if let Some((_, t)) = seeded.iter().find(|(p, _)| *p == at) {
                    held.borrow_mut().push((e.clone(), *t));
                }
                ControlFlow::<()>::Continue(())
            });
            return Ok(Some(Expanded::Fields(fields)));
        }
        if let Some((q, n)) = pipeline::column_of(x) {
            match (naming(q.as_deref(), &n).len(), q) {
                (1, _) => {}
                (0, Some(q))
                    if !columns
                        .iter()
                        .any(|(cq, _, _)| pipeline::answers_to(cq.as_deref(), &q)) =>
                {
                    return Err(from.no_entry(catalog, &q))
                }
                (0, q) => return Err(from.no_column(catalog, q.as_deref(), &n)),
                _ => return Err(Error::new(format!("column reference \"{n}\" is ambiguous"))),
            }
        }
        Err(super::image::fields_unknown(x))
    };
    if let SetExpr::Select(s) = q.body.as_mut() {
        let mut items = Vec::with_capacity(s.projection.len());
        for item in std::mem::take(&mut s.projection) {
            let found = match &item {
                SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                    super::image::expanded(e)
                }
                _ => None,
            };
            match found.map(&written).transpose()?.flatten() {
                None => items.push(item),
                Some(Expanded::Star(n)) => items.push(SelectItem::QualifiedWildcard(
                    Kind::ObjectName(n),
                    Default::default(),
                )),
                Some(Expanded::Fields(fields)) => {
                    items.extend(fields.into_iter().map(|(expr, name)| {
                        SelectItem::ExprWithAlias {
                            expr,
                            alias: Ident::with_quote('"', name),
                        }
                    }))
                }
            }
        }
        s.projection = items;
    }
    // Each ROW of the step's own, its expansions written out as their values.
    struct Rows<'w> {
        written: &'w dyn Fn(&FunctionArgExpr) -> Result<Option<Expanded>>,
        depth: usize,
        refused: Option<Error>,
    }
    impl Rows<'_> {
        // The values an expansion stands for; none where it is left as it is, or refused.
        fn values(&mut self, a: &FunctionArgExpr) -> Result<Option<Vec<FunctionArgExpr>>> {
            Ok(match (self.written)(a)? {
                Some(Expanded::Star(n)) => Some(vec![FunctionArgExpr::QualifiedWildcard(n)]),
                Some(Expanded::Fields(f)) => {
                    Some(f.into_iter().map(|(e, _)| FunctionArgExpr::Expr(e)).collect())
                }
                None => None,
            })
        }
    }
    impl VisitorMut for Rows<'_> {
        type Break = ();
        fn pre_visit_query(&mut self, _q: &mut Query) -> ControlFlow<()> {
            self.depth += 1;
            ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _q: &mut Query) -> ControlFlow<()> {
            self.depth -= 1;
            ControlFlow::Continue(())
        }
        fn post_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
            if self.depth != 1 {
                return ControlFlow::Continue(());
            }
            match e {
                Expr::Function(f) if pipeline::function_name(f) == "row" => {
                    let FunctionArguments::List(l) = &mut f.args else {
                        return ControlFlow::Continue(());
                    };
                    let mut args = Vec::with_capacity(l.args.len());
                    for a in std::mem::take(&mut l.args) {
                        let found = match &a {
                            FunctionArg::Unnamed(FunctionArgExpr::Expr(x)) => {
                                super::image::expanded(x)
                            }
                            _ => None,
                        };
                        match found.map(|x| self.values(x)).transpose() {
                            Ok(Some(Some(v))) => {
                                args.extend(v.into_iter().map(FunctionArg::Unnamed))
                            }
                            Ok(_) => args.push(a),
                            Err(e) => {
                                self.refused.get_or_insert(e);
                                return ControlFlow::Break(());
                            }
                        }
                    }
                    l.args = args;
                }
                Expr::Tuple(xs) => {
                    let mut out = Vec::with_capacity(xs.len());
                    for x in std::mem::take(xs) {
                        let Some(a) = super::image::expanded(&x) else {
                            out.push(x);
                            continue;
                        };
                        match self.values(a) {
                            Ok(Some(v)) => out.extend(v.into_iter().map(|v| match v {
                                FunctionArgExpr::QualifiedWildcard(n) => Expr::QualifiedWildcard(
                                    n,
                                    sqlparser::ast::helpers::attached_token::AttachedToken::empty(),
                                ),
                                FunctionArgExpr::Expr(e) => e,
                                _ => unreachable!("a row's values or a star"),
                            })),
                            Ok(None) => out.push(x),
                            Err(e) => {
                                self.refused.get_or_insert(e);
                                return ControlFlow::Break(());
                            }
                        }
                    }
                    *xs = out;
                }
                _ => {}
            }
            ControlFlow::Continue(())
        }
    }
    let mut visitor = Rows {
        written: &written,
        depth: 0,
        refused: None,
    };
    let _ = q.visit(&mut visitor);
    if let Some(e) = visitor.refused {
        return Err(e);
    }
    // Each whole row a field written reads, given its type.
    let held = held.into_inner();
    if let Some(rows) = rows.filter(|_| !held.is_empty()) {
        let _ = sqlparser::ast::visit_expressions(q, |e| {
            let at = e as *const Expr;
            if !rows.iter().any(|(p, _)| *p == at) {
                if let Some((_, t)) = held.iter().find(|(h, _)| h == e) {
                    rows.push((at, *t));
                }
            }
            ControlFlow::<()>::Continue(())
        });
    }
    Ok(())
}

/// A VALUES list made: each column typed as select_common_type types its values, each value in it,
/// a scalar subquery's among them.
fn values_step(
    step: &Step,
    asked: Asked,
    made: &Steps,
    accrued: &Accrued,
    casings: &Casings,
) -> Result<Made> {
    values_into(step, asked, made, accrued, casings, None)
}

/// The same; given `out`, each row handed there as it is made, none once its `stop` is set, and
/// none kept.
fn values_into(
    step: &Step,
    asked: Asked,
    made: &Steps,
    accrued: &Accrued,
    casings: &Casings,
    mut out: Option<(Each, &Rc<std::cell::Cell<bool>>)>,
) -> Result<Made> {
    let (params, release, reads) = (asked.params, asked.release, asked.reads);
    let SetExpr::Values(v) = step.query.body.as_ref() else {
        unreachable!("a VALUES step")
    };
    let written = super::image::values_written(&v.rows, release)?;
    let rows: Vec<&Vec<Expr>> = match &written {
        Some(w) => w.iter().collect(),
        None => v.rows.iter().map(|r| &r.content).collect(),
    };
    let n = rows.first().map_or(0, |r| r.len());
    // Each row's values are read before its length is, none a set-returning function's.
    for r in &rows {
        for e in r.iter() {
            pipeline::sets_refused(e, "VALUES")?;
        }
        if r.len() != n {
            return Err(Error::new("VALUES lists must all be the same length"));
        }
    }
    let (plans, seeded) = super::subqueries::Plans::of_values(asked, &rows, made, casings)?;
    // A column of a scalar subquery's values of a domain, read once its plans stand.
    if !plans.is_empty() {
        super::handed::step_made(&step.name, typed::rows_domains(&rows));
    }
    let columns: Vec<TypedColumn> = Vec::new();
    let mut typing = typed::Typing {
        columns: &columns,
        release,
        types: seeded,
    };
    let mut types = Vec::with_capacity(n);
    for c in 0..n {
        let mut ts = Vec::with_capacity(rows.len());
        for r in &rows {
            ts.push(typing.type_of(&r[c])?);
        }
        let t = typed::common_type(&ts, "VALUES")?;
        // Its modifier kept only where every row gives that type and modifier.
        types.push(match ts.iter().all(|&x| x == Some(t)) {
            true => t,
            false => typed::unmodified(t),
        });
    }
    let subs = super::subqueries::Subs::new(&plans, asked, made, casings, &[], accrued);
    let frame = pipeline::Frame {
        found: Default::default(),
        columns: Vec::new(),
        params,
        release,
        casings,
        types: &typing.types,
        now: crate::scalars::transaction_clock(),
        subqueries: (!plans.is_empty()).then_some(&subs as &dyn pipeline::Subqueries),
        reads: Some(reads),
        below: None,
    };
    let none = pipeline::computed_none();
    let mut made = Vec::with_capacity(rows.len());
    for r in &rows {
        if out.as_ref().is_some_and(|(_, stop)| stop.get()) {
            break;
        }
        let mut row = Vec::with_capacity(n);
        for (e, &ty) in r.iter().zip(&types) {
            let x = pipeline::eval(e, &[], &frame, &none)?;
            row.push(match x.is_null() {
                true => Value::Null,
                false => coerce(x, ty, pipeline::quoted(e))?,
            });
        }
        match out.as_mut() {
            Some((each, _)) => each(vec![row], None)?,
            None => made.push(row),
        }
    }
    let names = (1..=n).map(|i| format!("column{i}")).collect();
    Ok(Made::of(
        Relation {
            names,
            rows: made,
            order: None,
        },
        types.iter().map(|&t| Some(t)).collect(),
        types.iter().map(|&t| carried_of(Some(t))).collect(),
    ))
}

/// A set operation's arms: each a step of its own, two met by their operator.
#[derive(Clone)]
enum Arm {
    /// A step, and what each of its columns is where an untyped literal or parameter makes it.
    Leaf { name: String, untyped: Vec<Untyped> },
    /// Two arms met, `enclosed` where the operation was written in parentheses of its own: a run of
    /// UNION ALL meets it as one arm, as 18.6's parser keeps it a node of its own.
    Op {
        op: SetOperator,
        all: bool,
        left: Box<Arm>,
        right: Box<Arm>,
        enclosed: bool,
    },
}

/// A column of an arm that takes the type its set operation finds: none, a NULL or a parameter, or
/// a quoted literal, read in that type; or a literal or NULL its arm's DISTINCT, GROUP BY or ORDER
/// BY sorts, which is text before the operation is typed.
#[derive(Clone, Debug)]
enum Untyped {
    No,
    Null,
    Literal(String),
    Text,
}

/// Whether a question is a set operation.
pub(super) fn is_set_operation(q: &Query) -> bool {
    matches!(q.body.as_ref(), SetExpr::SetOperation { .. })
}

/// Whether a question is a VALUES list, which these steps read as a set operation's arm is read.
pub(super) fn is_values(q: &Query) -> bool {
    matches!(q.body.as_ref(), SetExpr::Values(_))
}

/// A query of a body alone.
fn query_of(body: SetExpr) -> Query {
    let parsed =
        sqlparser::parser::Parser::parse_sql(&sqlparser::dialect::PostgreSqlDialect {}, "SELECT 1")
            .expect("a SELECT");
    let [sqlparser::ast::Statement::Query(q)] = parsed.as_slice() else {
        unreachable!("one SELECT")
    };
    let mut q = (**q).clone();
    q.body = Box::new(body);
    q
}

/// The names of a set operation's columns, its first arm's; none where that arm returns a star.
fn result_names(body: &SetExpr) -> Option<Vec<String>> {
    match body {
        SetExpr::SetOperation { left, .. } => result_names(left),
        SetExpr::Query(q) => result_names(&q.body),
        SetExpr::Select(s) => s
            .projection
            .iter()
            .map(|i| match i {
                SelectItem::UnnamedExpr(e) => Some(pipeline::default_name(e)),
                SelectItem::ExprWithAlias { alias, .. } => Some(crate::catalog::ident(alias)),
                _ => None,
            })
            .collect(),
        SetExpr::Values(v) => v
            .rows
            .first()
            .map(|r| (1..=r.len()).map(|i| format!("column{i}")).collect()),
        _ => None,
    }
}

/// Each arm's column names, the arms in their written order; none for an arm returning a star.
fn arms_names(body: &SetExpr, out: &mut Vec<Option<Vec<String>>>) {
    match body {
        SetExpr::SetOperation { left, right, .. } => {
            arms_names(left, out);
            arms_names(right, out);
        }
        SetExpr::Query(q) => arms_names(&q.body, out),
        arm => out.push(result_names(arm)),
    }
}

/// PostgreSQL's DETAIL for a name a set operation's ORDER BY reads that is no column of its result:
/// the arm after the first that returns a column of the name, `*SELECT* 2` the second; more than one,
/// with its HINT; none, no DETAIL.
fn in_later_arms(body: &SetExpr, n: &str) -> String {
    let mut arms = Vec::new();
    arms_names(body, &mut arms);
    let holding: Vec<usize> = (1..arms.len())
        .filter(|&i| arms[i].as_ref().is_some_and(|a| a.iter().any(|x| x == n)))
        .map(|i| i + 1)
        .collect();
    match holding.as_slice() {
        [] => String::new(),
        [k] => format!(
            "\nDETAIL:  There is a column named \"{n}\" in table \"*SELECT* {k}\", but it cannot \
             be referenced from this part of the query."
        ),
        _ => format!(
            "\nDETAIL:  There are columns named \"{n}\", but they are in tables that cannot be \
             referenced from this part of the query.\nHINT:  Try using a table-qualified name."
        ),
    }
}

/// A set operation as steps: each arm a step of its own, the operation one more under `name`;
/// where it is sorted or limited, the operation under a name of its own, and `name` the step that
/// sorts and limits it.
fn lift_set(
    catalog: &Catalog,
    out: &mut Vec<Step>,
    visible: &[String],
    name: String,
    query: Query,
    renames: Vec<String>,
) -> Result<()> {
    if let Some(by) = &query.order_by {
        let sqlparser::ast::OrderByKind::Expressions(items) = &by.kind else {
            return Err(Error::new(format!("{by} is not read")));
        };
        // Every item's columns read as PostgreSQL reads them, among the result's alone, its first
        // arm's names, before any item is refused for being no column of the result.
        if let Some(names) = result_names(&query.body) {
            for item in items {
                let mut read = Vec::new();
                pipeline::columns_read(&item.expr, &mut read);
                for (q, n) in read {
                    if let Some(q) = q {
                        return Err(Error::new(format!(
                            "missing FROM-clause entry for table \"{q}\""
                        )));
                    }
                    if !names.contains(&n) {
                        return Err(Error::new(format!(
                            "column \"{n}\" does not exist{}",
                            in_later_arms(&query.body, &n)
                        )));
                    }
                }
            }
        }
        for item in items {
            let named = match &item.expr {
                Expr::Identifier(_) | Expr::CompoundIdentifier(_) => true,
                Expr::Value(v) => matches!(v.value, SqlValue::Number(..)),
                _ => false,
            };
            if !named {
                return Err(Error::new(
                    "invalid UNION/INTERSECT/EXCEPT ORDER BY clause\nDETAIL:  Only result column \
                     names can be used, not expressions or functions.\nHINT:  Add the \
                     expression/function to every SELECT, or move the UNION into a FROM clause.",
                ));
            }
        }
    }
    let arm = arm_of(catalog, out, visible, &query.body)?;
    let sorted = query.order_by.is_some() || query.limit_clause.is_some() || query.fetch.is_some();
    if !sorted {
        out.push(Step {
            name,
            query,
            renames,
            origin: Origin::With,
            inside: Inside::default(),
            calls: Vec::new(),
            set: Some(arm),
            laterals: Vec::new(),
            recursion: None,
            laid: Vec::new(),
        });
        return Ok(());
    }
    let set = fresh("set");
    out.push(Step {
        name: set.clone(),
        query: query.clone(),
        renames: Vec::new(),
        origin: Origin::With,
        inside: Inside::default(),
        calls: Vec::new(),
        set: Some(arm),
        laterals: Vec::new(),
        recursion: None,
        laid: Vec::new(),
    });
    let parsed = sqlparser::parser::Parser::parse_sql(
        &sqlparser::dialect::PostgreSqlDialect {},
        "SELECT * FROM x",
    )?;
    let [sqlparser::ast::Statement::Query(star)] = parsed.as_slice() else {
        unreachable!("one SELECT")
    };
    let mut query = query;
    query.body = star.body.clone();
    if let SetExpr::Select(s) = query.body.as_mut() {
        s.from[0].relation = plain(&set, None);
    }
    out.push(Step {
        name,
        query,
        renames,
        origin: Origin::With,
        inside: Inside::default(),
        calls: Vec::new(),
        set: None,
        laterals: Vec::new(),
        recursion: None,
        laid: Vec::new(),
    });
    Ok(())
}

/// A set operation's arm: an operation met of its own arms, or a step lifted out, which meets the
/// arms before it, each by its columns' names, as tables it cannot read from, as 18.6 names them.
fn arm_of(
    catalog: &Catalog,
    out: &mut Vec<Step>,
    visible: &[String],
    body: &SetExpr,
) -> Result<Arm> {
    let mut leaves = Vec::new();
    let arm = arm_within(catalog, out, visible, body, &mut leaves)?;
    let arms: Rc<[Option<Vec<String>>]> = leaves.iter().map(|(_, names)| names.clone()).collect();
    for (before, (at, _)) in leaves.iter().enumerate().skip(1) {
        if let Some(at) = at {
            out[*at].laid.push(Laid {
                name: ARM.to_string(),
                table: None,
                renames: Vec::new(),
                lateral: false,
                arms: Some((arms.clone(), before)),
            });
        }
    }
    Ok(arm)
}

/// An arm of the operation `arm_of` reads, each leaf's step and its columns' names kept in
/// `leaves` in their order.
fn arm_within(
    catalog: &Catalog,
    out: &mut Vec<Step>,
    visible: &[String],
    body: &SetExpr,
    leaves: &mut Vec<(Option<usize>, Option<Vec<String>>)>,
) -> Result<Arm> {
    match body {
        SetExpr::SetOperation {
            left,
            op,
            set_quantifier,
            right,
        } => {
            let all = match set_quantifier {
                SetQuantifier::All => true,
                SetQuantifier::Distinct | SetQuantifier::None => false,
                q => return Err(Error::new(format!("{op} {q} is not read"))),
            };
            if matches!(op, SetOperator::Minus) {
                return Err(Error::new("MINUS is not read: write EXCEPT"));
            }
            let left = arm_within(catalog, out, visible, left, leaves)?;
            let right = arm_within(catalog, out, visible, right, leaves)?;
            Ok(Arm::Op {
                op: *op,
                all,
                left: Box::new(left),
                right: Box::new(right),
                enclosed: false,
            })
        }
        SetExpr::Query(q)
            if q.with.is_none()
                && q.order_by.is_none()
                && q.limit_clause.is_none()
                && q.fetch.is_none()
                && matches!(q.body.as_ref(), SetExpr::SetOperation { .. }) =>
        {
            let mut arm = arm_within(catalog, out, visible, &q.body, leaves)?;
            if let Arm::Op { enclosed, .. } = &mut arm {
                *enclosed = true;
            }
            Ok(arm)
        }
        _ => {
            let query = match body {
                SetExpr::Query(q) => (**q).clone(),
                b => query_of(b.clone()),
            };
            let query = super::subqueries::arm_planned_away(catalog, query);
            let untyped = untyped_of(&query);
            let names = result_names(&query.body);
            let name = fresh("arm");
            lift(catalog, out, visible, name.clone(), query, Vec::new())?;
            leaves.push((out.iter().rposition(|s| s.name == name), names));
            Ok(Arm::Leaf { name, untyped })
        }
    }
}

/// What each column of an arm's SELECT is where an untyped literal or parameter makes it, as
/// PostgreSQL leaves such an arm's output untyped; text where its DISTINCT, DISTINCT ON, GROUP BY
/// or ORDER BY sorts the column (by place, output name or the item itself), or where a CASE of them
/// stands; none where a star stands.
fn untyped_of(q: &Query) -> Vec<Untyped> {
    use sqlparser::ast::{Distinct, GroupByExpr, OrderByKind};
    let SetExpr::Select(s) = q.body.as_ref() else {
        return Vec::new();
    };
    if s.projection.iter().any(|i| {
        matches!(
            i,
            SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(..)
        )
    }) {
        return Vec::new();
    }
    let mut keys: Vec<&Expr> = Vec::new();
    if let Some(Distinct::On(on)) = &s.distinct {
        keys.extend(on);
    }
    if let GroupByExpr::Expressions(g, _) = &s.group_by {
        keys.extend(g);
    }
    if let Some(OrderByKind::Expressions(o)) = q.order_by.as_ref().map(|o| &o.kind) {
        keys.extend(o.iter().map(|x| &x.expr));
    }
    let all = matches!(s.distinct, Some(Distinct::Distinct));
    let sorted = |c: usize, e: &Expr, alias: Option<&Ident>| {
        all || keys.iter().any(|&k| {
            *k == *e
                || matches!(k, Expr::Value(v) if matches!(&v.value,
                    SqlValue::Number(n, _) if n.parse::<usize>() == Ok(c + 1)))
                || matches!((k, alias), (Expr::Identifier(i), Some(a))
                    if crate::catalog::ident(i) == crate::catalog::ident(a))
        })
    };
    fn of(e: &Expr) -> Untyped {
        match e {
            Expr::Nested(e) => of(e),
            Expr::Value(v) => match &v.value {
                SqlValue::SingleQuotedString(s) => Untyped::Literal(s.clone()),
                SqlValue::Null | SqlValue::Placeholder(_) => Untyped::Null,
                _ => Untyped::No,
            },
            // A CASE whose every result is untyped is text, as transformCaseExpr resolves it.
            Expr::Case {
                conditions,
                else_result,
                ..
            } if conditions
                .iter()
                .map(|w| &w.result)
                .chain(else_result.as_deref())
                .all(|r| !matches!(of(r), Untyped::No)) =>
            {
                Untyped::Text
            }
            _ => Untyped::No,
        }
    }
    s.projection
        .iter()
        .enumerate()
        .map(|(c, i)| {
            let (e, alias) = match i {
                SelectItem::UnnamedExpr(e) => (e, None),
                SelectItem::ExprWithAlias { expr, alias } => (expr, Some(alias)),
                _ => return Untyped::No,
            };
            match of(e) {
                Untyped::Literal(_) | Untyped::Null
                    if sorted(c, e, alias) && !matches!(e, Expr::Value(v)
                        if matches!(v.value, SqlValue::Placeholder(_))) =>
                {
                    Untyped::Text
                }
                u => u,
            }
        })
        .collect()
}

/// An arm's rows met: its columns' names, each column's type and collation, and which are untyped.
struct Met {
    names: Vec<String>,
    types: Vec<Option<ColumnType>>,
    untyped: Vec<Untyped>,
    carried: Vec<Carried>,
    rows: Rows,
}

/// A set operation made: its arms met by their operators, each column typed as select_common_type
/// types its two arms' columns, the leftmost arm's names its own.
fn set_step(arm: &Arm, made: &Steps, casings: &Casings) -> Result<Made> {
    let m = met(arm, made, casings)?;
    let mut out = Made::of(
        Relation {
            names: m.names,
            rows: Vec::new(),
            order: None,
        },
        m.types,
        m.carried,
    );
    out.kept = Some(m.rows);
    Ok(out)
}

/// The values of `row` in the types `types`, each of another type or written as a literal assigned
/// to its column's.
fn in_types(
    row: &mut [Value],
    from: &[Option<ColumnType>],
    untyped: &[Untyped],
    types: &[ColumnType],
) -> Result<()> {
    for (c, &ty) in types.iter().enumerate() {
        let quoted = !matches!(untyped[c], Untyped::No);
        if from[c] == Some(ty) && !quoted && !ty.is_oid() {
            continue;
        }
        let v = std::mem::replace(&mut row[c], Value::Null);
        row[c] = match v.is_null() {
            true => v,
            false => coerce(v, ty, quoted)?,
        };
    }
    Ok(())
}

/// An arm's rows in the operation's types: as they lie where none changes.
fn arm_in_types(m: &Met, types: &[ColumnType]) -> Result<Rows> {
    let same = types.iter().enumerate().all(|(c, &ty)| {
        m.types[c] == Some(ty) && matches!(m.untyped[c], Untyped::No) && !ty.is_oid()
    });
    if same {
        return Ok(m.rows.clone());
    }
    let run = Run::new();
    m.rows.each_chunk(&mut |c| {
        for mut row in c {
            in_types(&mut row, &m.types, &m.untyped, types)?;
            run.push(row)?;
        }
        Ok(())
    })?;
    run.seal()?;
    Ok(Rows::one(run))
}

/// Each distinct row of two arms, by its first coming, as many times as the operator keeps it from
/// how many times each arm holds it. Past the room, the rows of the keys no row held has come for
/// are written, and met in a pass of their own, each key's rows whole in one pass.
fn image(
    op: SetOperator,
    all: bool,
    under: &[Option<crate::catalog::Casing>],
    mut sides: [Rows; 2],
) -> Result<Rows> {
    if !sides.iter().all(Rows::held_whole) {
        sides.iter().try_for_each(Rows::write_held)?;
    }
    let out = Run::new();
    out.last_reader();
    // Rows alike as far as a row constructor's field of no comparison meet there, as the sort
    // that finds them alike compares them: each row met once, in the first pass.
    let mut reach = Some(pipeline::Met::default());
    let room = crate::room::current();
    loop {
        // Each distinct row, by its first coming, with how many times each arm holds it.
        let mut at = super::held::KeySet::default();
        let mut groups = super::held::Columns::default();
        let mut times: Vec<(usize, usize)> = Vec::new();
        let mut bytes = 0u64;
        let mut closed = false;
        let past = [Run::past(), Run::past()];
        for (side, rows) in sides.iter().enumerate() {
            rows.each_chunk(&mut |c| {
                for row in c {
                    if let Some(r) = reach.as_mut() {
                        r.meet(&row)?;
                    }
                    let k = pipeline::row_key(&row, under)?;
                    let i = match at.ask(&k) {
                        Some(i) => i,
                        None => {
                            let w = groups.width_of(&row)
                                + at.width()
                                + std::mem::size_of::<(usize, usize)>() as u64;
                            let fits = !closed
                                && match &room {
                                    Some(r) => {
                                        r.hold(w)
                                            || (bytes + w <= CHUNK && {
                                                r.hold_anyway(w);
                                                true
                                            })
                                    }
                                    None => true,
                                };
                            if !fits {
                                closed = true;
                                past[side].push(row)?;
                                continue;
                            }
                            bytes += w;
                            at.hold();
                            groups.push(row);
                            times.push((0, 0));
                            times.len() - 1
                        }
                    };
                    match side {
                        0 => times[i].0 += 1,
                        _ => times[i].1 += 1,
                    }
                }
                Ok(())
            })?;
        }
        reach = None;
        drop(at);
        for (i, &(x, y)) in times.iter().enumerate() {
            let row = groups.row(i);
            let times = match (op, all) {
                (SetOperator::Union, _) => 1,
                (SetOperator::Intersect, false) => usize::from(x > 0 && y > 0),
                (SetOperator::Intersect, true) => x.min(y),
                (_, false) => usize::from(x > 0 && y == 0),
                (_, true) => x.saturating_sub(y),
            };
            for _ in 1..times {
                out.push(row.clone())?;
            }
            if times > 0 {
                out.push(row)?;
            }
        }
        drop(groups);
        if let Some(r) = &room {
            r.let_go(bytes);
        }
        if past.iter().all(|p| p.len() == 0) {
            break;
        }
        let [a, b] = past;
        a.seal()?;
        b.seal()?;
        sides = [Rows::one(a), Rows::one(b)];
        // The pass to come holds its image in the room, those rows made before it written.
        out.write_held()?;
    }
    out.seal()?;
    Ok(Rows::one(out))
}

fn met(arm: &Arm, made: &Steps, casings: &Casings) -> Result<Met> {
    met_of(arm, made, casings, true)
}

/// A set operation's columns, met as `met` meets them, its rows none: its arms' shapes alone.
fn met_shape(arm: &Arm, made: &Steps, casings: &Casings) -> Result<Met> {
    met_of(arm, made, casings, false)
}

fn met_of(arm: &Arm, made: &Steps, casings: &Casings, with_rows: bool) -> Result<Met> {
    let (op, all, left, right) = match arm {
        Arm::Leaf { name, untyped } => {
            let m = made
                .get(name)
                .ok_or_else(|| Error::new("a set operation's arm was not made"))?;
            let (types, untyped) = leaf_types(m, untyped);
            return Ok(Met {
                names: m.rel.names.clone(),
                untyped,
                types,
                carried: m.carried.clone(),
                rows: match with_rows {
                    true => m.rows_of()?,
                    false => Rows::of(Vec::new())?,
                },
            });
        }
        Arm::Op {
            op,
            all,
            left,
            right,
            ..
        } => (*op, *all, left, right),
    };
    // A run of UNION ALL, however it is held, met left to right, as 18.6 meets the left-deep tree
    // its parser makes: each arm's types and literals against what the arms before it found.
    if op == SetOperator::Union && all {
        let mut arms = Vec::new();
        union_all_arms(arm, &mut arms);
        let mut arms = arms.into_iter();
        let first = arms.next().ok_or_else(|| Error::new("a UNION ALL holds no arm"))?;
        let mut met = met_of(first, made, casings, with_rows)?;
        for a in arms {
            let r = met_of(a, made, casings, with_rows)?;
            met = met_pair(op, all, met, r, casings, with_rows)?;
        }
        return Ok(met);
    }
    let l = met_of(left, made, casings, with_rows)?;
    let r = met_of(right, made, casings, with_rows)?;
    met_pair(op, all, l, r, casings, with_rows)
}

/// The arms of a run of UNION ALL, in order, an arm being anything but another UNION ALL, or one
/// written in parentheses on its right.
fn union_all_arms<'a>(arm: &'a Arm, out: &mut Vec<&'a Arm>) {
    match arm {
        Arm::Op {
            op: SetOperator::Union,
            all: true,
            left,
            right,
            ..
        } => {
            union_all_arms(left, out);
            match right.as_ref() {
                r @ Arm::Op { enclosed: true, .. } => out.push(r),
                r => union_all_arms(r, out),
            }
        }
        a => out.push(a),
    }
}

/// Two arms of a set operation met: each column's type and collation found over both, a literal
/// read in it, and their rows in those types, concatenated or met as the operation meets them.
fn met_pair(
    op: SetOperator,
    all: bool,
    l: Met,
    r: Met,
    casings: &Casings,
    with_rows: bool,
) -> Result<Met> {
    let context = match op {
        SetOperator::Union => "UNION",
        SetOperator::Intersect => "INTERSECT",
        _ => "EXCEPT",
    };
    let n = l.types.len();
    if r.types.len() != n {
        return Err(Error::new(format!(
            "each {context} query must have the same number of columns"
        )));
    }
    let concatenated = op == SetOperator::Union && all;
    let mut types = Vec::with_capacity(n);
    let mut carried = Vec::with_capacity(n);
    for c in 0..n {
        let side = |m: &Met| match m.untyped[c] {
            Untyped::No => m.types[c],
            _ => None,
        };
        let sides = [side(&l), side(&r)];
        let ty = typed::common_type(&sides, context)?;
        // Its modifier kept only where both arms give that type and modifier, as PostgreSQL's
        // select_common_typmod keeps it.
        let ty = match sides == [Some(ty), Some(ty)] {
            true => ty,
            false => typed::unmodified(ty),
        };
        // A literal is read in the type found before any row, as PostgreSQL's parser reads it.
        for m in [&l, &r] {
            if let Untyped::Literal(s) = &m.untyped[c] {
                coerce(Value::Text(s.clone().into()), ty, true)?;
            }
        }
        if !concatenated && !ty.grouped() {
            return Err(Error::new(format!(
                "could not identify an equality operator for type {}",
                ty.unequal_part().unwrap_or(ty).pg_name()
            )));
        }
        let k = carried_met(&l.carried[c], &r.carried[c], concatenated)?;
        carried.push(match k {
            Carried::None => carried_of(Some(ty)),
            k => k,
        });
        types.push(ty);
    }
    if !with_rows {
        return Ok(Met {
            names: l.names,
            types: types.into_iter().map(Some).collect(),
            untyped: vec![Untyped::No; n],
            carried,
            rows: l.rows,
        });
    }
    let lrows = arm_in_types(&l, &types)?;
    let rrows = arm_in_types(&r, &types)?;
    let rows = if concatenated {
        lrows.then(rrows)
    } else {
        let under = carried
            .iter()
            .map(|k| casings.carried_under(k))
            .collect::<Result<Vec<_>>>()?;
        image(op, all, &under, [lrows, rrows])?
    };
    Ok(Met {
        names: l.names,
        types: types.into_iter().map(Some).collect(),
        untyped: vec![Untyped::No; n],
        carried,
        rows,
    })
}

/// The collation a set operation's column carries, of its two arms' as PostgreSQL's
/// select_common_collation finds it: a collation other than the default over the default, two
/// others in conflict refused, or under UNION ALL left unsettled.
fn carried_met(a: &Carried, b: &Carried, none_ok: bool) -> Result<Carried> {
    let default = super::collate::DEFAULT;
    Ok(match (a, b) {
        (Carried::None, k) | (k, Carried::None) => k.clone(),
        (Carried::Unsettled, _) | (_, Carried::Unsettled) => Carried::Unsettled,
        (Carried::Named(x), Carried::Named(y)) if x == y || y == default => a.clone(),
        (Carried::Named(x), _) if x == default => b.clone(),
        _ if none_ok => Carried::Unsettled,
        (Carried::Named(x), Carried::Named(y)) => {
            return Err(Error::new(format!(
                "collation mismatch between implicit collations \"{x}\" and \"{y}\""
            )))
        }
    })
}

/// A question over several relations, answered: each step made in turn, its FROM met as one
/// relation, then read as the pipeline reads a step. One round, of every table read.
pub(super) fn answer(
    reads: &dyn Reads,
    q: &Query,
    params: &[Option<String>],
) -> Result<(RecordBatch, Round)> {
    let (last, held, accrued) = answered(reads, q, params, false)?;
    let batch = pipeline::batch_of(&last.rel)?;
    let mut round = accrued.round.into_inner();
    round.rows = batch.num_rows() as u64;
    round.rows_held = held as u64;
    if reads.snails() > 1 {
        round.snails = accrued.parts.into_inner();
    }
    Ok((batch, round))
}

/// The same, what it answers lying in the round's room, those rows past it written, for its caller to
/// take a chunk at a time: those rows, and their columns' names.
pub(super) fn answer_rows(
    reads: &dyn Reads,
    q: &Query,
    params: &[Option<String>],
) -> Result<(Rows, Vec<String>, Round)> {
    let (last, held, accrued) = answered(reads, q, params, true)?;
    let names = last.rel.names.clone();
    let rows = last.into_rows()?;
    let mut round = accrued.round.into_inner();
    round.rows = rows.len() as u64;
    round.rows_held = held as u64;
    if reads.snails() > 1 {
        round.snails = accrued.parts.into_inner();
    }
    Ok((rows, names, round))
}

/// The first row a question makes, none where it makes none: a call of the file's function whose
/// body reads relations takes it.
pub(super) fn first_row(reads: &dyn Reads, q: &Query) -> Result<Option<Vec<Value>>> {
    let (last, _, _) = answered(reads, q, &[], false)?;
    let mut first = None;
    last.into_rows()?.each_chunk(&mut |rows| {
        if first.is_none() {
            first = rows.into_iter().next();
        }
        Ok(())
    })?;
    Ok(first)
}

/// Every row a question makes, in its order: a call of the file's set-returning function takes
/// them.
pub(super) fn every_row(reads: &dyn Reads, q: &Query) -> Result<Vec<Vec<Value>>> {
    let (last, _, _) = answered(reads, q, &[], false)?;
    let mut all = Vec::new();
    last.into_rows()?.each_chunk(&mut |rows| {
        all.extend(rows);
        Ok(())
    })?;
    Ok(all)
}

/// Every row a question makes, in its order, with its columns' types: a question a call runs by its
/// text takes them.
#[allow(clippy::type_complexity)]
pub(super) fn every_row_typed(
    reads: &dyn Reads,
    q: &Query,
) -> Result<(Vec<Option<ColumnType>>, Vec<Vec<Value>>)> {
    let (last, _, _) = answered(reads, q, &[], false)?;
    let types = last.types.clone();
    let mut all = Vec::new();
    last.into_rows()?.each_chunk(&mut |rows| {
        all.extend(rows);
        Ok(())
    })?;
    Ok((types, all))
}

fn answered(
    reads: &dyn Reads,
    q: &Query,
    params: &[Option<String>],
    answer_kept: bool,
) -> Result<(Made, usize, Accrued)> {
    answered_into(reads, q, params, answer_kept, None)
}

/// A question's rows handed to `sink` as they are made, none kept: one round, of every table read.
pub(super) fn answer_each(
    reads: &dyn Reads,
    q: &Query,
    params: &[Option<String>],
    sink: &mut dyn Taking,
) -> Result<Round> {
    let (_, held, accrued) = answered_into(reads, q, params, false, Some(sink))?;
    let mut round = accrued.round.into_inner();
    round.rows_held = held as u64;
    Ok(round)
}

fn answered_into(
    reads: &dyn Reads,
    q: &Query,
    params: &[Option<String>],
    answer_kept: bool,
    sink: Option<&mut dyn Taking>,
) -> Result<(Made, usize, Accrued)> {
    let catalog = reads.catalog();
    let _rows = super::handed::rows_of(catalog);
    let asked = Asked {
        reads,
        params,
        release: catalog.release,
        now: crate::scalars::transaction_clock(),
        answer_kept,
    };
    let tables: Vec<&Table> = catalog.tables.iter().collect();
    let casings = Casings::of_tables(&tables, &catalog.collations);
    let accrued = Accrued {
        round: Default::default(),
        parts: std::cell::RefCell::new(vec![
            Round::default();
            if reads.snails() > 1 {
                reads.snails()
            } else {
                0
            }
        ]),
        handed: Default::default(),
    };
    if let Some(r) = super::join::stopped_reads() {
        accrued.add(&r);
    }
    let views = super::sysviews::holding();
    if views.outermost() {
        LIFTED.with(|c| c.set(0));
        VIEWED.with(|m| m.borrow_mut().clear());
    }
    // The steps its statement holds, each read as one, the WITH queries of their names taken out.
    let held = super::pulled::held_in(q);
    let q = held.as_ref().map_or(q, |(q, _)| q);
    let (mut before, unread) = catalog_steps(reads.catalog_rows(), q)?;
    for (name, p) in held.iter().flat_map(|(_, steps)| steps) {
        before.insert(name.clone(), Rc::new(Made::pulled(p.clone())));
    }
    // Refused by an object a catalog table it reads leaves out, where it may read a value of its rows.
    if !unread.is_empty() && !super::unprinted::probing() {
        for r in super::unprinted::checked(reads, q, params, &unread)? {
            accrued.add(&r);
        }
    }
    // Its own calls of information_schema's functions, read as the views read them, the tables
    // their bodies read already taken as a view's.
    let inlined = super::sysviews::inlined_calls(catalog, q)?
        .map(|q| super::spelled::between_written(&q));
    let q = inlined.as_ref().unwrap_or(q);
    // Its cut taken by a FROM subquery it reads alone, and each output of its subqueries nothing
    // reads left unmade.
    let dropped = super::outputs::holds_subqueries(q).then(|| {
        let mut q = q.clone();
        super::limited::pushed(&mut q, catalog);
        super::outputs::dropped(&mut q, catalog);
        q
    });
    // Its copy let go where they changed nothing.
    let dropped = dropped.filter(|d| d != q);
    let q = dropped.as_ref().unwrap_or(q);
    let (last, held) = made_into(asked, q, &before, &casings, None, &accrued, sink)?;
    Ok((last, held, accrued))
}

/// What a question makes: each of its steps in turn, after the relations made before it, and its
/// last returned, with the rows they made in all. A subquery's is made so, the columns of the query
/// around it read after each of its steps' own.
pub(super) fn made_by(
    asked: Asked,
    q: &Query,
    before: &Steps,
    casings: &Casings,
    outer: Option<&Outer>,
    accrued: &Accrued,
) -> Result<(Made, usize)> {
    made_into(asked, q, before, casings, outer, accrued, None)
}

/// The same, its rows handed to `sink` as its last step, a SELECT, makes them, none once the sink
/// takes no more.
pub(super) fn made_each(
    asked: Asked,
    q: &Query,
    before: &Steps,
    casings: &Casings,
    outer: Option<&Outer>,
    accrued: &Accrued,
    sink: &mut dyn Taking,
) -> Result<()> {
    made_into(asked, q, before, casings, outer, accrued, Some(sink)).map(|_| ())
}

/// The same, the question's rows handed to `sink` where one is given: as its last step makes them
/// where that step is a SELECT, else once it is made.
fn made_into(
    asked: Asked,
    q: &Query,
    before: &Steps,
    casings: &Casings,
    outer: Option<&Outer>,
    accrued: &Accrued,
    sink: Option<&mut dyn Taking>,
) -> Result<(Made, usize)> {
    let _inside = typed::question_inside(outer);
    let catalog = asked.reads.catalog();
    // A question asking only how many pairs a join on no key makes counts each side alone.
    let counted = counted::pairs_counted(q);
    let q = counted.as_ref().unwrap_or(q);
    let sequences = sequence_steps(asked.reads.catalog_rows(), q, before)?;
    // Each sequence it reads as a relation, made again before each step reading it: where the
    // draws of the steps made before it left it.
    let remade: Vec<String> = sequences
        .iter()
        .flat_map(|s| s.iter())
        .filter(|(n, m)| before.get(*n).is_none_or(|b| !Rc::ptr_eq(b, m)))
        .map(|(n, _)| n.clone())
        .collect();
    let before = sequences.as_ref().unwrap_or(before);
    let visible: Vec<String> = before.keys().cloned().collect();
    let mut steps = steps(catalog, q, &visible)?;
    // A set operation question's arms, whose domains its columns are of for what reads it.
    let question_arms = steps
        .iter()
        .find(|s| s.name.is_empty())
        .and_then(|s| s.set.as_ref())
        .map(step_words_of_arm);
    let mut arms = HashMap::new();
    for s in &steps {
        if let Some(a) = &s.set {
            kept_arms(a, &mut arms);
        }
    }
    drawing_arms_whole(&steps, &mut arms, asked.release);
    let empty = Empty(catalog);
    let mut making = Making {
        asked,
        made: before.clone(),
        casings: casings.clone(),
        outer,
        accrued,
        held: 0,
        arms,
        joined: joined_sides(&steps),
        sink,
        by_row: HashSet::new(),
    };
    // A recursion's own steps are made in each of its rounds, by the recursion.
    let theirs: Vec<usize> = steps
        .iter()
        .filter_map(|s| s.recursion.as_ref())
        .flat_map(|r| r.body.clone())
        .collect();
    // Each step's readers among the steps after it, a recursion reading what its own steps read:
    // a step is let go once the last of them is made.
    let body_of = |i: usize| -> Vec<usize> {
        steps[i]
            .recursion
            .as_ref()
            .map(|r| r.body.clone().collect())
            .unwrap_or_default()
    };
    let read: Vec<std::collections::HashSet<String>> = (0..steps.len())
        .map(|j| {
            std::iter::once(j)
                .chain(body_of(j))
                .flat_map(|k| step_words(&steps[k]))
                .collect()
        })
        .collect();
    // Each step's readers among the steps after it, counted from the words each step reads.
    let mut places: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, s) in steps.iter().enumerate() {
        if !s.name.is_empty() && !theirs.contains(&i) && !before.contains_key(&s.name) {
            places.entry(s.name.as_str()).or_default().push(i);
        }
    }
    let mut counts = vec![0usize; steps.len()];
    for (j, words) in read.iter().enumerate() {
        if theirs.contains(&j) {
            continue;
        }
        for w in words {
            for &i in places.get(w.as_str()).into_iter().flatten() {
                if i < j {
                    counts[i] += 1;
                }
            }
        }
    }
    let mut readers: HashMap<String, usize> = HashMap::new();
    for (s, &n) in steps.iter().zip(&counts) {
        if n > 0 {
            readers.insert(s.name.clone(), n);
        }
    }
    // A step that neither writes nor is read by what the question reads is laid out over tables
    // holding none, never made of the file's rows, as PostgreSQL plans no WITH query nothing reads.
    let mut needed = vec![true; steps.len()];
    // The words the needed steps after it read.
    let mut wanted: HashSet<String> = HashSet::new();
    for j in (0..steps.len()).rev() {
        let name = &steps[j].name;
        needed[j] = name.is_empty() || writes(&steps[j].query) || wanted.contains(name);
        if needed[j] && !theirs.contains(&j) {
            wanted.extend(read[j].iter().cloned());
            if let Some(r) = &steps[j].recursion {
                wanted.extend(step_words_of_arm(&r.left));
            }
        }
    }
    // A step read by one step alone, once, as its whole FROM or an arm of a UNION ALL so read, is
    // made as that step reads it, its rows handed on as they are made, as PostgreSQL's subquery
    // scan pulls them: what a cut never reaches is never made, and the draws take turns as
    // PostgreSQL's pulled rows take them. Each other step is made whole first. A
    // subquery's steps wait so only where it draws, the row of the query around it carried into
    // each.
    // A step its statement holds is made as it is read, as a step that draws is.
    let draws = may_draw(q, asked.release) || before.values().any(|m| m.pulled.is_some());
    let mut stream_into: Vec<Option<usize>> = vec![None; steps.len()];
    let mut cuts = vec![false; steps.len()];
    // The steps reading each step, in their order, and what each set operation's arms are, read
    // once for every step before them.
    let names: HashSet<&str> = steps.iter().map(|s| s.name.as_str()).collect();
    let mut read_by: HashMap<String, Vec<usize>> = HashMap::new();
    for (j, words) in read.iter().enumerate() {
        if theirs.contains(&j) {
            continue;
        }
        for w in words.iter().filter(|w| names.contains(w.as_str())) {
            read_by.entry(w.clone()).or_default().push(j);
        }
    }
    let mut arm_steps = HashMap::new();
    for i in (0..steps.len()).rev() {
        stream_into[i] = streamed_into(
            i,
            &steps,
            &readers,
            (&read_by, &mut arm_steps),
            &stream_into,
            &making.arms,
            draws,
            asked.release,
        )
        .filter(|&j| {
            (outer.is_none() || draws)
                && needed[i]
                && !theirs.contains(&i)
                && !before.contains_key(&steps[i].name)
                // One reading a sequence as a relation reads it where the steps it reads left it.
                && !remade
                    .iter()
                    .any(|n| read[j].contains(n.rsplit('.').next().unwrap_or(n)))
        });
        // Where the statement draws, or a step its rows reach cuts them and it hands each row on
        // as its FROM gives it, its rows are handed on a row at a time, before the next is made;
        // else a chunk at a time.
        let by_row = stream_into[i].is_some_and(|j| draws || cuts[j] && hands_on(&steps[i]));
        if by_row {
            making.by_row.insert(steps[i].name.clone());
        }
        let own = steps[i].set.is_none()
            && (steps[i].query.limit_clause.is_some() || steps[i].query.fetch.is_some());
        cuts[i] = own || by_row && stream_into[i].is_some_and(|j| cuts[j]);
    }
    // The steps made as each step reads them, in their order.
    let mut into: HashMap<usize, Vec<usize>> = HashMap::new();
    for (c, j) in stream_into.iter().enumerate() {
        if let Some(j) = j {
            into.entry(*j).or_default().push(c);
        }
    }
    let mut deferred: HashMap<String, Step> = HashMap::new();
    for i in 0..steps.len() {
        if theirs.contains(&i) {
            continue;
        }
        if stream_into[i].is_some() {
            let name = steps[i].name.clone();
            deferred.insert(name, taken(&mut steps[i]));
            continue;
        }
        // The steps made as this one reads them, each after those it reads, then it.
        let group = waiting_for(i, &into);
        for &k in &group {
            for (n, left) in &readers {
                if *left == 1 && read[k].contains(n) {
                    if let Some(rows) = making.made.get(n).and_then(|m| m.kept.as_ref()) {
                        rows.last_reader();
                    }
                }
            }
        }
        for n in &remade {
            let last = n.rsplit('.').next().unwrap_or(n);
            if group.iter().any(|&k| read[k].contains(last)) {
                // The writes it reads beside it made first, the draws they make among them.
                let held: Vec<_> = making
                    .made
                    .iter()
                    .filter(|(m, _)| group.iter().any(|&k| read[k].contains(*m)))
                    .filter_map(|(_, m)| m.pulled.clone())
                    .collect();
                for p in held {
                    if let Some(snail) = asked.reads.snail() {
                        p.finish(snail)?;
                    }
                }
                if let Some(rel) = super::sequences::relation(asked.reads.catalog_rows(), n)? {
                    making.made.insert(n.clone(), Rc::new(Made::of_catalog(rel)?));
                }
            }
        }
        let held = making.asked;
        if !needed[i] {
            making.asked = Asked {
                reads: &empty,
                ..held
            };
        }
        let made = if steps[i].recursion.is_some() {
            let (before, rest) = steps.split_at_mut(i);
            recursive::make(&mut making, &rest[0], before).and_then(|m| making.keep(&rest[0], m))
        } else if group.len() > 1 {
            let order: Vec<String> = group[..group.len() - 1]
                .iter()
                .map(|&k| steps[k].name.clone())
                .collect();
            let reads: Vec<&HashSet<String>> =
                group[..group.len() - 1].iter().map(|&k| &read[k]).collect();
            let step = &mut steps[i];
            making.waiting(&mut deferred, &order, &reads, &mut |m, streams| {
                m.make_with(step, Some(streams))
            })
        } else {
            making.make(&mut steps[i])
        };
        making.asked = held;
        made?;
        for &k in &group {
            making.read_by(&mut readers, &steps[k].name, &read[k]);
        }
    }
    if let Some(d) = question_arms.as_deref().and_then(super::handed::arms_agreeing) {
        typed::question_made(outer, &d);
    }
    let last = making
        .made
        .remove("")
        .ok_or_else(|| Error::new("the question returned nothing"))?;
    let mut last = Rc::try_unwrap(last).unwrap_or_else(|m| (*m).clone());
    if !asked.answer_kept {
        if let Some(rows) = last.kept.take() {
            last.rel.rows = rows.all()?;
        }
    }
    // A question its last step does not make as a SELECT hands its rows on once it is made.
    if let Some(sink) = making.sink.take() {
        sink.shape(&last.rel.names, &last.types)?;
        for r in std::mem::take(&mut last.rel.rows) {
            sink.row(r)?;
        }
    }
    Ok((last, making.held))
}

/// The column each B-tree index a table declares leads with, read whole: its primary key, the
/// index CLUSTER ON names, and each other index, but a partial one.
pub(super) fn leading_columns(t: &crate::catalog::Table) -> Vec<String> {
    t.orders
        .iter()
        .filter(|o| {
            o.method == crate::catalog::Method::Btree
                && o.predicate.is_none()
                && matches!(o.levels.first(), Some(crate::catalog::Level::Column(_)))
                && (!o.table_order || o.clustered || o.constraint.is_some())
        })
        .map(|o| t.columns[o.levels[0].column()].name.clone())
        .collect()
}

/// Whether a statement calls what may be volatile, the file's functions among them.
pub(super) fn may_draw(q: &Query, release: u8) -> bool {
    super::outputs::reaches_volatile(q, release, &[], false)
}

/// The step a step may be made as it reads: the one step that reads it, once, as its whole FROM,
/// or as an arm of a UNION ALL itself so read. The step a SELECT or a UNION ALL, writing nothing.
fn streamed_into(
    i: usize,
    steps: &[Step],
    readers: &HashMap<String, usize>,
    (read_by, arm_steps): (
        &HashMap<String, Vec<usize>>,
        &mut HashMap<usize, (HashSet<String>, HashSet<String>)>,
    ),
    stream_into: &[Option<usize>],
    arms: &HashMap<String, String>,
    draws: bool,
    release: u8,
) -> Option<usize> {
    // A SELECT, or a UNION ALL whose every arm is one, read by one step alone; not a SELECT
    // DISTINCT, whose rows 18.6 makes whole before it hands one on.
    let alike = |s: &Step| -> bool {
        s.recursion.is_none()
            && !writes(&s.query)
            && !s.name.is_empty()
            && readers.get(&s.name) == Some(&1)
            && !arms.contains_key(&s.name)
            && !arms.values().any(|l| *l == s.name)
            && match (&s.set, s.query.body.as_ref()) {
                (Some(_), _) => false,
                (None, SetExpr::Select(sel)) => {
                    !matches!(sel.distinct, Some(sqlparser::ast::Distinct::Distinct))
                }
                (None, SetExpr::Values(_)) => true,
                _ => false,
            }
    };
    let s = &steps[i];
    let kind = match &s.set {
        Some(arm) => {
            // An arm that is another set operation is made whole at its turn, of steps made before
            // it that draw nothing and of steps that draw, waiting for it.
            let appended: HashSet<String> = appended_leaves(arm).into_iter().collect();
            let mut by_name: HashMap<&str, &Step> = HashMap::new();
            for t in steps {
                by_name.entry(t.name.as_str()).or_insert(t);
            }
            let step = |leaf: &String| by_name.get(leaf.as_str()).copied();
            matches!(arm, Arm::Op { op: SetOperator::Union, all: true, .. })
                && appended.iter().all(|leaf| step(leaf).is_some_and(&alike))
                && step_words_of_arm(arm)
                    .iter()
                    .filter(|leaf| !appended.contains(*leaf))
                    .all(|leaf| {
                        step(leaf).is_some_and(|t| {
                            !writes(&t.query) && (!may_draw(&t.query, release) || alike(t))
                        })
                    })
                && s.recursion.is_none()
                && !s.name.is_empty()
                && readers.get(&s.name) == Some(&1)
        }
        None => alike(s),
    };
    if !kind {
        return None;
    }
    let by = read_by.get(&s.name)?;
    let j = *by.get(by.partition_point(|&j| j <= i))?;
    let r = &steps[j];
    let alone = match (&r.set, r.query.body.as_ref()) {
        // A step of another operation in it waits only where it draws.
        (Some(arm), _) => {
            let (appended, words) = arm_steps.entry(j).or_insert_with(|| {
                (
                    appended_leaves(arm).into_iter().collect(),
                    step_words_of_arm(arm).into_iter().collect(),
                )
            });
            stream_into[j].is_some()
                && (appended.contains(&s.name)
                    || words.contains(&s.name) && may_draw(&s.query, release))
        }
        (None, SetExpr::Select(sel)) => {
            // Read as a relation once in what the step writes, past its WITH, which lifted it.
            let mut written = r.query.clone();
            written.with = None;
            let mut relations = 0;
            let _ = sqlparser::ast::visit_relations(&written, |n| {
                if crate::catalog::object_name(n) == s.name {
                    relations += 1;
                }
                std::ops::ControlFlow::<()>::Continue(())
            });
            let named = |t: &TableFactor| {
                matches!(t, TableFactor::Table { name, args: None, .. }
                    if crate::catalog::object_name(name) == s.name)
            };
            // Its whole FROM; or, where the statement draws, one relation of a FROM of several or
            // a side of a join, which drives them as it comes where it can.
            let whole = r.calls.is_empty()
                && matches!(sel.from.as_slice(), [only] if only.joins.is_empty() && named(&only.relation));
            let beside = draws
                && sel.from.iter().any(|t| named(&t.relation) || t.joins.iter().any(|j| named(&j.relation)));
            r.recursion.is_none() && r.laterals.is_empty() && (whole || beside) && relations == 1
        }
        _ => false,
    };
    alone.then_some(j)
}

/// Whether a step hands each row on as its FROM gives it, or as its order gives them under a cut of
/// its own: it groups, folds, returns each row once or reads its windows in none, and sorts only
/// under its own cut, so a cut its rows reach stops it at the row it cuts.
fn hands_on(s: &Step) -> bool {
    if s.set.is_some() {
        return true;
    }
    match s.query.body.as_ref() {
        SetExpr::Select(sel) => {
            (s.query.order_by.is_none()
                || s.query.limit_clause.is_some()
                || s.query.fetch.is_some())
                && sel.distinct.is_none()
                && sel.having.is_none()
                && matches!(&sel.group_by, sqlparser::ast::GroupByExpr::Expressions(g, _) if g.is_empty())
                && sel.projection.iter().all(|i| match i {
                    SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                        let (folds, windows, _) = pipeline::calls_in(e);
                        !folds && !windows
                    }
                    _ => true,
                })
        }
        SetExpr::Values(_) => true,
        _ => false,
    }
}

/// The steps made as step `i` reads them, each after the steps made as it reads them, then `i`.
fn waiting_for(i: usize, into: &HashMap<usize, Vec<usize>>) -> Vec<usize> {
    let mut out = Vec::new();
    for &c in into.get(&i).into_iter().flatten() {
        out.extend(waiting_for(c, into));
    }
    out.push(i);
    out
}

/// A step moved out of the statement's steps, its name and its query left in its place, the query's
/// body moved with the step.
fn taken(step: &mut Step) -> Step {
    let empty = SetExpr::Table(Box::new(sqlparser::ast::Table {
        table_name: None,
        schema_name: None,
    }));
    let body = std::mem::replace(&mut step.query.body, Box::new(empty));
    let query = step.query.clone();
    step.query.body = body;
    let left = Step {
        name: step.name.clone(),
        query,
        renames: Vec::new(),
        origin: Origin::With,
        inside: Inside::default(),
        calls: Vec::new(),
        set: None,
        laterals: Vec::new(),
        recursion: None,
        laid: Vec::new(),
    };
    std::mem::replace(step, left)
}

/// What making a statement's steps reads, and what it keeps: each relation made, by its name.
struct Making<'a, 'o, 's> {
    asked: Asked<'a>,
    made: Steps,
    casings: Casings,
    outer: Option<&'o Outer<'o>>,
    accrued: &'o Accrued,
    held: usize,
    /// The second arm of each INTERSECT and EXCEPT of two steps, by its first: kept to its keys.
    arms: HashMap<String, String>,
    /// The steps a step after them meets as a join's right side, by name.
    joined: HashSet<String>,
    /// Where the question's rows go as they are made, rather than into its answer.
    sink: Option<&'s mut dyn Taking>,
    /// The steps made as they are read that hand their rows on a row at a time.
    by_row: HashSet<String>,
}

/// What a question's rows go to as it makes them: told its columns' names and types before any
/// row, then handed each row before the next is made.
pub(super) trait Taking {
    fn shape(&mut self, names: &[String], types: &[Option<ColumnType>]) -> Result<()>;
    fn row(&mut self, row: Vec<Value>) -> Result<()>;
    /// Whether it takes a row more: none is made once it does not.
    fn more(&self) -> bool {
        true
    }
}

/// The words a step's text names: its query's, its functions' calls', its LATERAL subqueries' and
/// its arms' steps.
fn step_words(step: &Step) -> Vec<String> {
    let mut text = super::image::written(&step.query);
    for c in step.calls.iter().flat_map(|c| &c.functions) {
        text.push(' ');
        text.push_str(&super::image::written(&c.expr));
    }
    for (q, _) in &step.laterals {
        text.push(' ');
        text.push_str(&super::image::written(q));
    }
    let mut ws = words(&text);
    if let Some(a) = &step.set {
        ws.extend(step_words_of_arm(a));
    }
    if let Some(r) = &step.recursion {
        ws.extend(step_words_of_arm(&r.right));
    }
    ws
}

/// The steps an arm of a set operation reads, by their names.
fn step_words_of_arm(a: &Arm) -> Vec<String> {
    fn leaves(a: &Arm, out: &mut Vec<String>) {
        match a {
            Arm::Leaf { name, .. } => out.push(name.clone()),
            Arm::Op { left, right, .. } => {
                leaves(left, out);
                leaves(right, out);
            }
        }
    }
    let mut out = Vec::new();
    leaves(a, &mut out);
    out
}

/// Of the arms kept to the step before them, those that may draw read whole, as 18.6 reads each arm
/// of an INTERSECT or EXCEPT whole, its conditions on each of its rows; and those whose step before
/// may draw, so that it may wait for its reader.
fn drawing_arms_whole(steps: &[Step], arms: &mut HashMap<String, String>, release: u8) {
    let draws = |n: &String| {
        steps
            .iter()
            .find(|s| s.name == *n)
            .is_some_and(|s| may_draw(&s.query, release))
    };
    arms.retain(|second, first| {
        steps
            .iter()
            .find(|s| s.name == *second)
            .is_none_or(|s| !may_draw(&s.query, release))
            && !draws(first)
    });
}

/// Each INTERSECT and EXCEPT of two steps in an arm: its second step by its first.
fn kept_arms(arm: &Arm, out: &mut HashMap<String, String>) {
    if let Arm::Op {
        op, left, right, ..
    } = arm
    {
        if matches!(op, SetOperator::Intersect | SetOperator::Except) {
            if let (Arm::Leaf { name: l, .. }, Arm::Leaf { name: r, .. }) = (&**left, &**right) {
                out.insert(r.clone(), l.clone());
            }
        }
        kept_arms(left, out);
        kept_arms(right, out);
    }
}

impl Making<'_, '_, '_> {
    /// One step made and kept.
    fn make(&mut self, step: &mut Step) -> Result<()> {
        self.make_with(step, None)
    }

    /// The steps `order` names, each made as the step after them reads it: each in turn laid and read
    /// off its text, its columns kept for the steps after it, none of its rows made; then `last`
    /// makes the step that reads them, by what finds them.
    fn waiting(
        &mut self,
        deferred: &mut HashMap<String, Step>,
        order: &[String],
        reads: &[&HashSet<String>],
        last: &mut dyn FnMut(&mut Self, &dyn Streaming) -> Result<()>,
    ) -> Result<()> {
        // Each step, its FROM and the steps made before it, held here while the steps waiting read
        // them, however many wait; the steps made before one taken again only where it reads one
        // laid since they were last taken, so the arms of one UNION ALL share them.
        let mut steps: Vec<Option<Step>> = Vec::with_capacity(order.len());
        for name in order {
            let step = deferred
                .remove(name)
                .ok_or_else(|| Error::new(format!("the step {name} is not waiting")))?;
            steps.push(Some(step));
        }
        let mut froms: Vec<Option<From>> = order.iter().map(|_| None).collect();
        let mut befores: Vec<Option<Rc<Steps>>> = order.iter().map(|_| None).collect();
        let mut taken: Option<(Rc<Steps>, Rc<Casings>)> = None;
        let mut since: HashSet<&str> = HashSet::new();
        let mut waits: Vec<(&str, Box<dyn Waits + '_>)> = Vec::with_capacity(order.len());
        let asked = self.asked;
        for ((((name, slot), from_slot), before), reads) in order
            .iter()
            .zip(steps.iter_mut())
            .zip(froms.iter_mut())
            .zip(befores.iter_mut())
            .zip(reads)
        {
            if reads.iter().any(|w| since.contains(w.as_str())) {
                taken = None;
            }
            let (made_before, casings_before) = taken
                .get_or_insert_with(|| {
                    since.clear();
                    (Rc::new(self.made.clone()), Rc::new(self.casings.clone()))
                })
                .clone();
            since.insert(name);
            let held = slot.as_ref().expect("each step waiting is held");
            let values = matches!(held.query.body.as_ref(), SetExpr::Values(_));
            match held.set.clone() {
                Some(arm) => {
                    let step = slot.as_ref().expect("each step waiting is held");
                    let shape = met_shape(&arm, &self.made, &self.casings)?;
                    let set = SetWaits {
                        arm,
                        made: self.made.clone(),
                        casings: self.casings.clone(),
                    };
                    let mut m = Made::of(
                        Relation {
                            names: shape.names,
                            rows: Vec::new(),
                            order: None,
                        },
                        shape.types,
                        shape.carried,
                    );
                    m.streamed = true;
                    self.keep(step, m)?;
                    waits.push((name, Box::new(set)));
                }
                None if values => {
                    let step = slot.take().expect("each step waiting is held");
                    // Its columns typed, no row made.
                    let none = Rc::new(std::cell::Cell::new(true));
                    let mut m = values_into(
                        &step,
                        asked,
                        &self.made,
                        self.accrued,
                        &self.casings,
                        Some((&mut |_, _| Ok(()), &none)),
                    )?;
                    m.streamed = true;
                    self.keep(&step, m)?;
                    let values = ValuesWaits {
                        step,
                        made: made_before,
                        casings: casings_before,
                    };
                    waits.push((name, Box::new(values)));
                }
                None => {
                    let step = slot.as_mut().expect("each step waiting is held");
                    let made: &Steps = before.insert(made_before);
                    let outer = self.outer;
                    let (from, rows_read) = laid(asked, step, made, &self.casings, outer)?;
                    let step: &Step = step;
                    let from: &From = from_slot.insert(from);
                    // Its casings its own, over those of the steps it reads: what it adds to them
                    // is its own, and only what a step after it reads is taken back.
                    let mut own = Casings::clone(&casings_before);
                    let mut ready = Ready::of(
                        asked,
                        step,
                        from,
                        rows_read,
                        made,
                        &mut own,
                        outer,
                        self.accrued,
                        false,
                    )?;
                    self.casings.took(&own, &step.name);
                    ready.by_row = self.by_row.contains(name);
                    let mut m = Made::of(
                        Relation {
                            names: ready.p.names(),
                            rows: Vec::new(),
                            order: None,
                        },
                        ready.p.returns.clone(),
                        ready.p.carried.clone(),
                    );
                    m.streamed = true;
                    self.keep(step, m)?;
                    waits.push((name, ready));
                }
            }
        }
        if waits.is_empty() {
            return Err(Error::new("no step waits"));
        }
        let waiting: Vec<Waiting> = waits
            .iter()
            .map(|(name, what)| Waiting {
                name,
                what: &**what,
            })
            .collect();
        let streams = Streams {
            asked: self.asked,
            accrued: self.accrued,
            outer: self.outer,
            waiting: &waiting,
            at: waiting
                .iter()
                .enumerate()
                .map(|(k, w)| (w.name, k))
                .collect(),
        };
        last(self, &streams)
    }

    /// One step made and kept, the steps `streams` holds made as it reads them.
    fn make_with(&mut self, step: &mut Step, streams: Option<&dyn Streaming>) -> Result<()> {
        let asked = self.asked;
        let m = match (&step.set, step.query.body.as_ref()) {
            (Some(arm), _) => set_step(arm, &self.made, &self.casings)?,
            (None, SetExpr::Values(_)) => {
                values_step(step, asked, &self.made, self.accrued, &self.casings)?
            }
            _ => {
                let before = self
                    .arms
                    .get(&step.name)
                    .and_then(|l| self.made.get(l))
                    .cloned();
                // The question's own SELECT hands its rows to its sink as it makes them.
                let sink = match step.name.is_empty() && step.recursion.is_none() {
                    true => self.sink.take(),
                    false => None,
                };
                select_step(
                    asked,
                    step,
                    &self.made,
                    &mut self.casings,
                    self.outer,
                    self.accrued,
                    before.as_deref(),
                    streams,
                    self.joined.contains(&step.name),
                    sink,
                )?
            }
        };
        self.keep(step, m)
    }

    /// A step's relation kept under its name, its columns under the names its alias gives them.
    fn keep(&mut self, step: &Step, mut m: Made) -> Result<()> {
        if step.renames.len() > m.rel.names.len() {
            let (what, name) = match &step.origin {
                Origin::With => ("WITH query", apart::written(&step.name).to_string()),
                Origin::Table(a) => ("table", a.clone()),
                Origin::Join(a) => ("join expression", a.clone()),
            };
            return Err(Error::new(format!(
                "{what} \"{name}\" has {} columns available but {} columns specified",
                m.rel.names.len(),
                step.renames.len()
            )));
        }
        for (n, r) in m.rel.names.iter_mut().zip(&step.renames) {
            *n = r.clone();
        }
        self.casings.renamed(&step.name, &step.renames);
        // A literal of no type it returns is text to the steps after it, as PostgreSQL resolves a
        // subquery's unknown outputs.
        if !step.name.is_empty() && step.set.is_none() {
            for (t, u) in m.types.iter_mut().zip(untyped_of(&step.query)) {
                if matches!(u, Untyped::Literal(_) | Untyped::Null) {
                    *t = t.or(Some(ColumnType::Text(None)));
                }
            }
        }
        self.held += m.rel.rows.len() + m.kept.as_ref().map_or(0, Rows::len);
        // A step the steps after it read is kept in the round's room, the rows past it written; the
        // answer is the caller's.
        if !step.name.is_empty() && m.kept.is_none() && !m.streamed {
            m.kept = Some(Rows::of(std::mem::take(&mut m.rel.rows))?);
        }
        self.made.insert(step.name.clone(), Rc::new(m));
        Ok(())
    }

    /// Lets go each step made here whose last reader is the step just made, `name`, which names
    /// `ws`.
    fn read_by(
        &mut self,
        readers: &mut HashMap<String, usize>,
        name: &str,
        ws: &std::collections::HashSet<String>,
    ) {
        let mut done: Vec<String> = Vec::new();
        for n in ws.iter().filter(|n| n.as_str() != name) {
            if let Some(left) = readers.get_mut(n) {
                *left -= 1;
                if *left == 0 {
                    done.push(n.clone());
                }
            }
        }
        for n in done {
            readers.remove(&n);
            self.made.remove(&n);
        }
    }
}

/// The =s of a subquery's WHERE that tie a column of its FROM to an expression of the query around
/// it alone, each as that column and that expression, in one type whose keys are its =.
fn ties<'e>(
    wheres: &[&'e Expr],
    from: &From,
    types: &typed::Types,
    casings: &Casings,
) -> Vec<(&'e Expr, &'e Expr)> {
    let around = |e: &Expr| -> Option<bool> {
        let mut read = Vec::new();
        pipeline::columns_read(e, &mut read);
        let mut sides = read.iter().map(|(q, n)| {
            match pipeline::naming(
                from.columns
                    .iter()
                    .map(|c| (c.qualifier.as_deref(), c.name.as_str())),
                q.as_deref(),
                n,
            )
            .as_slice()
            {
                [i] => Some(*i >= from.outer_at),
                _ => None,
            }
        });
        let first = sides.next()??;
        sides.all(|s| s == Some(first)).then_some(first)
    };
    let mut out = Vec::new();
    for &c in wheres {
        let Expr::BinaryOp {
            left: a,
            op: BinaryOperator::Eq,
            right: b,
        } = c
        else {
            continue;
        };
        let same = match (
            types.get(&(&**a as *const Expr)),
            types.get(&(&**b as *const Expr)),
        ) {
            (Some(x), Some(y)) => x == y || (x.is_integer() && y.is_integer()),
            _ => false,
        };
        if !same || casings.compared_under_library(c) {
            continue;
        }
        let column = |e: &Expr| pipeline::column_of(e).is_some();
        match (around(a), around(b)) {
            (Some(false), Some(true)) if column(a) => out.push((&**a, &**b)),
            (Some(true), Some(false)) if column(b) => out.push((&**b, &**a)),
            _ => {}
        }
    }
    out
}

/// A step's FROM read, its rows handed to `each` a chunk at a time, as the round reads the tables in
/// it, with the column holding its first table's order where its rows keep it.
#[allow(clippy::too_many_arguments)]
fn read_from(
    asked: Asked,
    from: &From,
    named: &Named,
    outside: &Named,
    wheres: Vec<&Expr>,
    casings: &Casings,
    types: &typed::Types,
    made: &Steps,
    accrued: &Accrued,
    laterals: &[(Query, super::subqueries::Kept)],
    outer: Option<&Outer>,
    ons: &Ons,
    kept: Vec<Keep>,
    rows_known: &std::cell::Cell<Option<u64>>,
    along: Option<(
        &super::strands::Wants,
        &std::cell::Cell<Option<super::strands::Led>>,
    )>,
    streams: Option<&dyn Streaming>,
    halt: Option<&Rc<std::cell::Cell<bool>>>,
    within: Option<&std::cell::Cell<bool>>,
    each: Each,
) -> Result<()> {
    let mut reading = Reading {
        streams,
        halt,
        within,
        reads: asked.reads,
        from,
        named,
        outside,
        wheres,
        ons_own: ons_own(from, asked.release),
        ons,
        params: asked.params,
        release: asked.release,
        casings,
        types,
        now: asked.now,
        made,
        accrued,
        asked,
        laterals,
        outer,
        cached: HashMap::new(),
        asked_again: from.items.iter().any(|n| {
            let mut leaves = Vec::new();
            n.leaves(&mut leaves);
            leaves.iter().any(|l| l.lateral())
        }),
        order: None,
        kept,
        in_order: along.map(|a| a.1),
        along: None,
        rows_known,
        whole_from: None,
        halts: None,
    };
    // A SELECT of no FROM makes its one row, but where its shape alone is read, over tables
    // holding none.
    let (first, rest) = match from.items.split_first() {
        None if !asked.reads.holds_rows() => return Ok(()),
        None => return each(vec![Vec::new()], None),
        Some(s) => s,
    };
    if let Some((wants, led)) = along {
        reading.along = reading.choose_along(first, wants)?;
        if reading.along.is_none() {
            led.set(None);
        }
    }
    if rest.is_empty() {
        reading.whole_from = Some(first);
        return reading.flow(first, None, true, each);
    }
    // A first relation a step makes as the step reads it drives the rest: theirs held whole first, a
    // function's made for each of its rows, each of its rows met with them and handed on before its
    // next is made.
    let streamed = match &first.what {
        What::Made { name, .. } => reading.streams.filter(|_| reading.drives(first)).map(|s| (s, name)),
        _ => None,
    };
    let joined = reading.drives(first) && rest.iter().all(|n| !n.holds_lateral());
    if streamed.is_some() || joined {
        if let Some((_, led)) = along {
            led.set(None);
        }
        reading.along = None;
        let mut held = Vec::with_capacity(rest.len());
        for item in rest {
            held.push(match item.holds_lateral() {
                true => None,
                false => Some(reading.place(item, None, true)?),
            });
        }
        let mut hand = |c: Vec<Vec<Value>>| each(c, None);
        let mut chunk = Chunk::new(&mut hand);
        let met = |reading: Option<&mut Reading>, c: Vec<Vec<Value>>, chunk: &mut Chunk| {
            let mut reading = reading;
            for r in c {
                let mut rows = vec![r];
                for (item, h) in rest.iter().zip(&held) {
                    let mut next = Vec::new();
                    for row in rows {
                        let xs = match (h, reading.as_deref_mut()) {
                            (Some(xs), _) => xs.clone(),
                            (None, Some(reading)) => reading.place(item, Some((0, &row)), true)?,
                            (None, None) => return Err(Error::new("a function after a join not read")),
                        };
                        xs.each_chunk(&mut |xc| {
                            for x in xc {
                                let mut n = row.clone();
                                n.extend(x);
                                next.push(n);
                            }
                            Ok(())
                        })?;
                    }
                    rows = next;
                }
                for row in rows {
                    chunk.push(row)?;
                }
            }
            chunk.flush()
        };
        match streamed {
            Some((streams, name)) => {
                let stop = reading.halt.cloned().unwrap_or_default();
                streams.stream(name, &stop, &mut |c, _| {
                    met(Some(&mut reading), c, &mut chunk)
                })?;
            }
            None => reading.flow(first, None, true, &mut |c, _| met(None, c, &mut chunk))?,
        }
        return chunk.finish();
    }
    // A table met by WHERE's =s with the one relation after it, a step's or a function's: that
    // relation read first, and where it is held whole the table read kept to its keys.
    if let ([item], What::Table { .. }) = (rest, &first.what) {
        let pairs = match item.holds_lateral()
            || matches!(item.what, What::Table { .. })
            || reading.drives(item)
        {
            true => Vec::new(),
            false => reading.met_before(item),
        };
        if !pairs.is_empty() {
            let xs = reading.place(item, None, true)?;
            if xs.held_whole() {
                return keyed_from(&mut reading, first, item.at, &pairs, &xs, each);
            }
            let rows = reading.place(first, None, true)?;
            let order = reading.order.filter(|_| xs.len() == 1);
            let mut hand = |c: Vec<Vec<Value>>| each(c, order);
            let mut chunk = Chunk::new(&mut hand);
            rows.each_chunk(&mut |c| {
                xs.each_chunk(&mut |xc| {
                    for r in &c {
                        for x in &xc {
                            let mut row = r.clone();
                            row.extend(x.iter().cloned());
                            chunk.push(row)?;
                        }
                    }
                    Ok(())
                })
            })?;
            return chunk.finish();
        }
        // A table crossed with one relation it meets by nothing, held whole: the table read a block
        // at a time, each of its rows crossed with that relation's and handed on, and read no
        // further once the step reads no row more.
        if pairs.is_empty()
            && !matches!(item.what, What::Table { .. })
            && !item.reads_before()
            && !reading.drives(item)
        {
            let xs = reading.place(item, None, true)?;
            let halt = reading.halt.cloned();
            let halted = || halt.as_ref().is_some_and(|h| h.get());
            let order = std::cell::Cell::new(None);
            let mut hand = |c: Vec<Vec<Value>>| each(c, order.get());
            let mut chunk = Chunk::new(&mut hand);
            reading.halts = Some(first);
            reading.flow(first, None, true, &mut |c, o| {
                order.set(o.filter(|_| xs.len() == 1));
                xs.each_chunk(&mut |xc| {
                    for r in &c {
                        for x in &xc {
                            if halted() {
                                return Ok(());
                            }
                            let mut row = r.clone();
                            row.extend(x.iter().cloned());
                            chunk.push(row)?;
                        }
                    }
                    Ok(())
                })?;
                chunk.flush()
            })?;
            return chunk.finish();
        }
    }
    let mut rows = reading.place(first, None, true)?;
    let mut order = reading.order;
    for (k, item) in rest.iter().enumerate() {
        reading.order = None;
        // The last relation a step makes as the step reads it drives the rows made before it: each
        // of its rows met with them and handed on before its next is made.
        if k + 1 == rest.len() && reading.drives(item) {
            let mut hand = |c: Vec<Vec<Value>>| each(c, None);
            let mut chunk = Chunk::new(&mut hand);
            let made = rows.clone();
            reading.flow(item, None, true, &mut |xc, _| {
                for x in xc {
                    made.each_chunk(&mut |c| {
                        for mut r in c {
                            r.extend(x.iter().cloned());
                            chunk.push(r)?;
                        }
                        Ok(())
                    })?;
                }
                chunk.flush()
            })?;
            return chunk.finish();
        }
        if item.holds_lateral() {
            reading.foresee_lateral(item, &rows, &[])?;
            let run = Run::new();
            rows.clone().each_chunk(&mut |c| {
                for r in c {
                    let xs = reading.place(item, Some((0, &r)), true)?;
                    xs.each_chunk(&mut |xc| {
                        for x in xc {
                            let mut row = r.clone();
                            row.extend(x);
                            run.push(row)?;
                        }
                        Ok(())
                    })?;
                }
                Ok(())
            })?;
            run.seal()?;
            if run.len() != rows.len() {
                order = None;
            }
            rows = Rows::one(run);
            continue;
        }
        // A table after the first, met by WHERE with the rows made before it, is kept to their keys.
        let k_item = match &item.what {
            What::Table { .. } => reading.keep_for_item(item, &rows)?,
            _ => None,
        };
        let pushed = k_item.is_some();
        reading.kept.extend(k_item);
        let xs = reading.place(item, None, true);
        if pushed {
            reading.kept.pop();
        }
        let xs = xs?;
        // The order holds where the first relation is read alone in it and the rest give one
        // row.
        if xs.len() != 1 {
            order = None;
        }
        let cross = |out: &mut dyn FnMut(Vec<Value>) -> Result<()>| -> Result<()> {
            rows.each_chunk(&mut |c| {
                xs.each_chunk(&mut |xc| {
                    for r in &c {
                        for x in &xc {
                            let mut row = r.clone();
                            row.extend(x.iter().cloned());
                            out(row)?;
                        }
                    }
                    Ok(())
                })
            })
        };
        // The last of them is handed on as it comes.
        if k + 1 == rest.len() {
            let mut hand = |c: Vec<Vec<Value>>| each(c, order);
            let mut chunk = Chunk::new(&mut hand);
            cross(&mut |row| chunk.push(row))?;
            return chunk.finish();
        }
        let run = Run::new();
        cross(&mut |row| run.push(row))?;
        run.seal()?;
        rows = Rows::one(run);
    }
    rows.each_chunk(&mut |c| each(c, order))
}

/// The FROM's first item, a table, met with the one item after it, held whole, by WHERE's =s: the
/// table read kept to the item's keys, and each of its rows met only with the item's rows of its key,
/// by a hash on them held in the round's room. `pairs` are each the item's place and the table's.
fn keyed_from(
    reading: &mut Reading,
    first: &Node,
    at: usize,
    pairs: &[(usize, usize)],
    xs: &Rows,
    each: Each,
) -> Result<()> {
    use super::held::RowsAt;
    fn keyed(row: &[Value], places: impl Iterator<Item = usize>) -> Option<Vec<pipeline::Key>> {
        places
            .map(|i| (!row[i].is_null()).then(|| pipeline::key(&row[i])))
            .collect()
    }
    let keep = reading.keep_for_first(pairs, xs, at)?;
    let pushed = keep.is_some();
    reading.kept.extend(keep);
    let met = xs.with_held(|rs| {
        let mut map = KeyRows::default();
        let mut held = crate::room::holding(rs.count() as u64);
        for i in 0..rs.count() {
            if let Some(k) = keyed(&rs.row(i), pairs.iter().map(|p| p.0 - at)) {
                held.more(map.push(&k, i as u32));
            }
        }
        let mut hand = |c: Vec<Vec<Value>>| each(c, None);
        let mut chunk = Chunk::new(&mut hand);
        reading.flow(first, None, true, &mut |c, _| {
            for r in c {
                if let Some(k) = keyed(&r, pairs.iter().map(|p| p.1 - first.at)) {
                    for i in map.rows(&k) {
                        let mut row = r.clone();
                        row.extend(rs.row(i as usize));
                        chunk.push(row)?;
                    }
                }
            }
            chunk.flush()
        })?;
        chunk.finish()
    });
    if pushed {
        reading.kept.pop();
    }
    met
}

/// Whether a subquery holds an aggregate reading only the columns of the query around it, `from`'s
/// past its own.
fn aggregate_around(q: &Query, from: &From) -> bool {
    let around = |a: &Expr| {
        let mut read = Vec::new();
        pipeline::columns_read(a, &mut read);
        !read.is_empty()
            && read.iter().all(|(q, n)| {
                pipeline::naming(
                    from.columns
                        .iter()
                        .map(|c| (c.qualifier.as_deref(), c.name.as_str())),
                    q.as_deref(),
                    n,
                )
                .first()
                .is_some_and(|&i| i >= from.outer_at)
            })
    };
    sqlparser::ast::visit_expressions(q, |e| match e {
        Expr::Function(f)
            if f.over.is_none()
                && pipeline::is_aggregate(&pipeline::function_name(f))
                && around(e) =>
        {
            std::ops::ControlFlow::Break(())
        }
        _ => std::ops::ControlFlow::Continue(()),
    })
    .is_break()
}

/// Each column a join's ON names outside its subqueries, one of the join's two sides or of the
/// query around the step, as PostgreSQL's parser reads an ON; one the FROM holds elsewhere refused
/// in its words: laid before the join, an entry it cannot reference (a bare name, a column) with
/// the DETAIL; joined after it, missing there. One the FROM holds nowhere is the step's to refuse.
fn on_names(from: &From, n: &Node, on: &Expr) -> Result<()> {
    let end = n.at + n.width;
    let found = |range: std::ops::Range<usize>, q: Option<&str>, name: &str| -> Vec<usize> {
        let cols = &from.columns[range.clone()];
        pipeline::naming(
            cols.iter()
                .map(|c| (c.qualifier.as_deref(), c.name.as_str())),
            q,
            name,
        )
        .into_iter()
        .map(|i| i + range.start)
        .collect()
    };
    // A relation's whole row by its star, alone or an argument, names that relation: one laid
    // before the join is refused as a column of it is.
    let mut stars: Vec<String> = Vec::new();
    let _ = sqlparser::ast::visit_expressions(on, |x| {
        match x {
            Expr::QualifiedWildcard(n, _) => stars.push(crate::catalog::object_name(n)),
            Expr::Identifier(i) if super::image::starred(i) => {
                stars.push(crate::catalog::ident(i))
            }
            Expr::Function(f) => {
                if let FunctionArguments::List(l) = &f.args {
                    for a in &l.args {
                        if let FunctionArg::Unnamed(FunctionArgExpr::QualifiedWildcard(n)) = a {
                            stars.push(crate::catalog::object_name(n));
                        }
                    }
                }
            }
            _ => {}
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
    let goes_by = |range: std::ops::Range<usize>, q: &str| {
        from.columns[range]
            .iter()
            .any(|c| c.qualifier.as_deref().is_some_and(|x| pipeline::answers_to(Some(x), q)))
    };
    for q in &stars {
        if !goes_by(n.at..end, q) && !goes_by(from.outer_at..from.columns.len(), q) && goes_by(0..n.at, q) {
            let r = q.rsplit('.').next().unwrap_or(q);
            return Err(Error::new(format!(
                "invalid reference to FROM-clause entry for table \"{r}\"\nDETAIL:  \
                 There is an entry for table \"{r}\", but it cannot be referenced from this part \
                 of the query."
            )));
        }
    }
    let mut read = Vec::new();
    pipeline::columns_read(on, &mut read);
    for (q, name) in read {
        let seen = from.columns[n.at..end]
            .iter()
            .chain(&from.columns[from.outer_at..]);
        match pipeline::naming(
            seen.map(|c| (c.qualifier.as_deref(), c.name.as_str())),
            q.as_deref(),
            &name,
        )
        .len()
        {
            0 => {}
            1 => continue,
            _ => {
                return Err(Error::new(format!(
                    "column reference \"{name}\" is ambiguous"
                )))
            }
        }
        let entry = |i: &usize| {
            from.columns[*i]
                .qualifier
                .as_deref()
                .map(pipeline::unmarked)
                .unwrap_or_default()
                .to_string()
        };
        let cannot = "but it cannot be referenced from this part of the query.";
        let before = found(0..n.at, q.as_deref(), &name);
        let relation = q.as_deref().map(|q| q.rsplit('.').next().unwrap_or(q));
        if let Some(first) = before.first() {
            let mut entries: Vec<String> = before.iter().map(entry).collect();
            entries.dedup();
            return Err(Error::new(match (relation, entries.as_slice()) {
                (Some(r), _) => format!(
                    "invalid reference to FROM-clause entry for table \"{r}\"\nDETAIL:  \
                     There is an entry for table \"{}\", {cannot}",
                    entry(first)
                ),
                (None, [one]) => format!(
                    "column \"{name}\" does not exist\nDETAIL:  \
                     There is a column named \"{name}\" in table \"{one}\", {cannot}"
                ),
                (None, _) => format!(
                    "column \"{name}\" does not exist\nDETAIL:  \
                     There are columns named \"{name}\", but they are in tables that cannot be \
                     referenced from this part of the query.\n\
                     HINT:  Try using a table-qualified name."
                ),
            }));
        }
        if !found(end..from.outer_at, q.as_deref(), &name).is_empty() {
            return Err(Error::new(match relation {
                Some(r) => format!("missing FROM-clause entry for table \"{r}\""),
                None => format!("column \"{name}\" does not exist"),
            }));
        }
    }
    Ok(())
}

/// One SELECT of the statement, its FROM met as one relation, then read as the pipeline reads it;
/// a subquery's with the columns of the query around it after its FROM's.
#[allow(clippy::too_many_arguments)]
fn select_step(
    asked: Asked,
    step: &mut Step,
    made: &Steps,
    casings: &mut Casings,
    outer: Option<&Outer>,
    accrued: &Accrued,
    arm_before: Option<&Made>,
    streams: Option<&dyn Streaming>,
    watching: bool,
    sink: Option<&mut dyn Taking>,
) -> Result<Made> {
    let (from, rows_read) = laid(asked, step, made, casings, outer)?;
    let mut ready = Ready::of(
        asked, step, &from, rows_read, made, casings, outer, accrued, false,
    )?;
    ready.watching = watching;
    let Some(sink) = sink else {
        return ready.run_into(asked, outer, accrued, arm_before, streams, None, None);
    };
    sink.shape(&ready.p.names(), &ready.p.returns)?;
    let stop = Rc::new(std::cell::Cell::new(false));
    let mut out = |rows: Vec<Vec<Value>>, _: Option<usize>| -> Result<()> {
        for r in rows {
            if stop.get() {
                break;
            }
            sink.row(r)?;
            stop.set(!sink.more());
        }
        Ok(())
    };
    ready.run_into(
        asked,
        outer,
        accrued,
        arm_before,
        streams,
        Some(&stop),
        Some(&mut out),
    )
}

/// The relations the statement's steps' FROMs meet as a join's right side, by name.
fn joined_sides(steps: &[Step]) -> HashSet<String> {
    let mut out = HashSet::new();
    for s in steps {
        if let SetExpr::Select(sel) = s.query.body.as_ref() {
            for j in sel.from.iter().flat_map(|item| &item.joins) {
                if let TableFactor::Table { name, .. } = &j.relation {
                    out.insert(crate::catalog::object_name(name));
                }
            }
        }
    }
    out
}

/// Where the steps a statement makes as the one step that reads each reads it are found: each laid
/// and read off its text before the step that reads it, then run as that step reads its FROM.
pub(super) trait Streaming {
    /// The rows of the step `name`, handed to `each` as they are made, none once `stop` is set.
    fn stream(&self, name: &str, stop: &Rc<std::cell::Cell<bool>>, each: Each) -> Result<()>;
}

/// A step waiting to be made as its reader reads it, under its name.
struct Waiting<'w> {
    name: &'w str,
    what: &'w dyn Waits,
}

/// What a waiting step makes as its reader reads it: a SELECT read off its text, or a UNION ALL of
/// its arms.
trait Waits {
    fn rows(&self, streams: &Streams, stop: &Rc<std::cell::Cell<bool>>, each: Each) -> Result<()>;
}

impl Waits for Ready<'_> {
    fn rows(&self, streams: &Streams, stop: &Rc<std::cell::Cell<bool>>, each: Each) -> Result<()> {
        let (asked, accrued) = (streams.asked, streams.accrued);
        // One handing its rows on a chunk at a time reads its FROM whole, as it was priced: what it
        // makes once its reader reads no row more is let go.
        let whole = Rc::new(std::cell::Cell::new(false));
        let mut kept;
        let (stop, each): (&Rc<std::cell::Cell<bool>>, Each) = match self.by_row {
            true => (stop, each),
            false => {
                kept = |rows: Vec<Vec<Value>>, at: Option<usize>| match stop.get() {
                    true => Ok(()),
                    false => each(rows, at),
                };
                (&whole, &mut kept)
            }
        };
        self.run_into(
            asked,
            streams.outer,
            accrued,
            None,
            Some(streams),
            Some(stop),
            Some(each),
        )?;
        Ok(())
    }
}

/// A UNION ALL waiting, its arms and what was made before it.
struct SetWaits {
    arm: Arm,
    made: Steps,
    casings: Casings,
}

impl Waits for SetWaits {
    fn rows(&self, streams: &Streams, stop: &Rc<std::cell::Cell<bool>>, each: Each) -> Result<()> {
        streams.arm_rows(&self.arm, &self.made, &self.casings, stop, &mut |rows| each(rows, None))
    }
}

/// A VALUES list waiting, and what was made before it.
struct ValuesWaits {
    step: Step,
    made: Rc<Steps>,
    casings: Rc<Casings>,
}

impl Waits for ValuesWaits {
    fn rows(&self, streams: &Streams, stop: &Rc<std::cell::Cell<bool>>, each: Each) -> Result<()> {
        let (asked, accrued) = (streams.asked, streams.accrued);
        values_into(&self.step, asked, &self.made, accrued, &self.casings, Some((each, stop)))?;
        Ok(())
    }
}

/// The steps waiting for the step being made, and what it reads them by.
struct Streams<'s> {
    asked: Asked<'s>,
    accrued: &'s Accrued,
    /// The row of the query around a subquery the steps are made for.
    outer: Option<&'s Outer<'s>>,
    /// The steps waiting, in the order they were laid.
    waiting: &'s [Waiting<'s>],
    /// Where each waits among them, by its name, the last laid of a name.
    at: HashMap<&'s str, usize>,
}

impl Streaming for Streams<'_> {
    fn stream(&self, name: &str, stop: &Rc<std::cell::Cell<bool>>, each: Each) -> Result<()> {
        match self.at.get(name).map(|&k| &self.waiting[k]) {
            Some(w) => w.what.rows(self, stop, each),
            None => Err(Error::new(format!("the step {name} is not waiting"))),
        }
    }
}

impl Streams<'_> {
    /// A UNION ALL's rows, arm after arm, each read in the types of the operation it is an arm of,
    /// as `met` reads them; no arm read once `stop` is set.
    fn arm_rows(
        &self,
        arm: &Arm,
        made: &Steps,
        casings: &Casings,
        stop: &Rc<std::cell::Cell<bool>>,
        each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<()> {
        let (left, right) = match arm {
            Arm::Leaf { name, .. } => {
                let m = made
                    .get(name)
                    .ok_or_else(|| Error::new("a set operation's arm was not made"))?;
                return match m.streamed {
                    true => self.stream(name, stop, &mut |rows, _| each(rows)),
                    false => m.rows_of()?.each_chunk(&mut |rows| match stop.get() {
                        true => Ok(()),
                        false => each(rows),
                    }),
                };
            }
            Arm::Op {
                op: SetOperator::Union,
                all: true,
                left,
                right,
                ..
            } => (left, right),
            // Another operation, made whole as the UNION ALL comes to it, each of its steps waiting
            // made whole then, in their order.
            Arm::Op { .. } => {
                let mut now: Option<Steps> = None;
                for leaf in step_words_of_arm(arm) {
                    if let Some(m) = made.get(&leaf).filter(|m| m.streamed) {
                        let mut rows = Vec::new();
                        let whole = Rc::new(std::cell::Cell::new(false));
                        self.stream(&leaf, &whole, &mut |r, _| {
                            rows.extend(r);
                            Ok(())
                        })?;
                        let mut m = Made::clone(m);
                        m.streamed = false;
                        m.rel.rows = rows;
                        now.get_or_insert_with(|| made.clone()).insert(leaf, Rc::new(m));
                    }
                }
                return met(arm, now.as_ref().unwrap_or(made), casings)?
                    .rows
                    .each_chunk(&mut |rows| match stop.get() {
                        true => Ok(()),
                        false => each(rows),
                    })
            }
        };
        // A run of UNION ALL down its left, met left to right as `met_of` meets it: its arms read
        // in turn, each arm's rows taken into the types of the operation it meets and then of
        // each operation above it where those change, as the pairs one under another take them.
        let mut rights: Vec<&Arm> = Vec::new();
        let mut bottom = arm;
        while let Arm::Op {
            op: SetOperator::Union,
            all: true,
            left,
            right,
            ..
        } = bottom
        {
            rights.push(&**right);
            bottom = &**left;
        }
        rights.reverse();
        let flat = !rights.iter().any(|r| {
            matches!(
                r,
                Arm::Op {
                    op: SetOperator::Union,
                    all: true,
                    enclosed: false,
                    ..
                }
            )
        });
        if flat {
            let typed = |m: &Met| (m.types.clone(), m.untyped.clone());
            let mut met = met_shape(bottom, made, casings)?;
            let mut shapes = vec![typed(&met)];
            let mut levels = vec![typed(&met)];
            let mut types: Vec<Vec<ColumnType>> = vec![Vec::new()];
            for r in &rights {
                let shape = met_shape(r, made, casings)?;
                shapes.push(typed(&shape));
                met = met_pair(SetOperator::Union, true, met, shape, casings, false)?;
                levels.push(typed(&met));
                types.push(met.types.iter().flatten().copied().collect());
            }
            // The operations whose types its rows change in.
            let changes: Vec<usize> = (2..levels.len())
                .filter(|&l| {
                    let (from, untyped) = &levels[l - 1];
                    !types[l].iter().enumerate().all(|(c, &ty)| {
                        from[c] == Some(ty) && matches!(untyped[c], Untyped::No) && !ty.is_oid()
                    })
                })
                .collect();
            for (j, a) in std::iter::once(bottom).chain(rights.iter().copied()).enumerate() {
                if stop.get() {
                    break;
                }
                let met_at = j.max(1);
                let mut steps = vec![(&shapes[j].0, &shapes[j].1, &types[met_at])];
                for &l in &changes[changes.partition_point(|&l| l <= met_at)..] {
                    steps.push((&levels[l - 1].0, &levels[l - 1].1, &types[l]));
                }
                self.arm_rows(a, made, casings, stop, &mut |mut rows| {
                    for r in &mut rows {
                        for (from, untyped, to) in &steps {
                            in_types(r, from, untyped, to)?;
                        }
                    }
                    each(rows)
                })?;
            }
            return Ok(());
        }
        let types: Vec<ColumnType> = met_shape(arm, made, casings)?
            .types
            .into_iter()
            .flatten()
            .collect();
        for side in [left, right] {
            if stop.get() {
                break;
            }
            let shape = met_shape(side, made, casings)?;
            self.arm_rows(side, made, casings, stop, &mut |mut rows| {
                for r in &mut rows {
                    in_types(r, &shape.types, &shape.untyped, &types)?;
                }
                each(rows)
            })?;
        }
        Ok(())
    }
}

/// The leaves a set operation's UNION ALLs append, those inside any other operation left out.
fn appended_leaves(arm: &Arm) -> Vec<String> {
    match arm {
        Arm::Leaf { name, .. } => vec![name.clone()],
        Arm::Op {
            op: SetOperator::Union,
            all: true,
            left,
            right,
            ..
        } => {
            let mut out = appended_leaves(left);
            out.extend(appended_leaves(right));
            out
        }
        Arm::Op { .. } => Vec::new(),
    }
}

/// A leaf's columns' types as a set operation meets them, and what each column is where an untyped
/// literal makes it: a literal its arm sorts by is text.
fn leaf_types(m: &Made, untyped: &[Untyped]) -> (Vec<Option<ColumnType>>, Vec<Untyped>) {
    let mut types = m.types.clone();
    let untyped = (0..m.rel.names.len())
        .map(|c| match untyped.get(c).cloned().unwrap_or(Untyped::No) {
            Untyped::Text => {
                types[c] = types[c].or(Some(ColumnType::Text(None)));
                Untyped::No
            }
            u => u,
        })
        .collect();
    (types, untyped)
}

/// A subquery's statement read once a round: each step before its last made, none of them reading
/// the query around it, and its last, a SELECT, laid out, to be read off its text and run for each
/// set of values that asks.
pub(super) struct Once {
    steps: Vec<Step>,
    made: Steps,
    casings: Casings,
    from: From,
    rows_read: Vec<(*const Expr, ColumnType)>,
}

impl Once {
    /// A subquery's statement, `outer` laying the query around it; none where its last step is not
    /// a SELECT or a step before it reads that query.
    pub(super) fn of(
        asked: Asked,
        q: &Query,
        before: &Steps,
        casings: &Casings,
        outer: &Outer,
        accrued: &Accrued,
    ) -> Result<Option<Once>> {
        let catalog = asked.reads.catalog();
        let visible: Vec<String> = before.keys().cloned().collect();
        let mut steps = steps(catalog, q, &visible)?;
        let selects = |s: &Step| {
            s.set.is_none()
                && s.recursion.is_none()
                && s.name.is_empty()
                && matches!(s.query.body.as_ref(), SetExpr::Select(_))
        };
        if !steps.last().is_some_and(selects) {
            return Ok(None);
        }
        let mut arms = HashMap::new();
        for s in &steps {
            if let Some(a) = &s.set {
                kept_arms(a, &mut arms);
            }
        }
        drawing_arms_whole(&steps, &mut arms, asked.release);
        let mut making = Making {
            asked,
            made: before.clone(),
            casings: casings.clone(),
            outer: None,
            accrued,
            held: 0,
            arms,
            joined: joined_sides(&steps),
            sink: None,
            by_row: HashSet::new(),
        };
        let theirs: Vec<usize> = steps
            .iter()
            .filter_map(|s| s.recursion.as_ref())
            .flat_map(|r| r.body.clone())
            .collect();
        let mut last = steps.pop().expect("a step");
        for i in 0..steps.len() {
            if theirs.contains(&i) {
                continue;
            }
            let made = match steps[i].recursion.is_some() {
                true => {
                    let (before, rest) = steps.split_at_mut(i);
                    recursive::make(&mut making, &rest[0], before)
                        .and_then(|m| making.keep(&rest[0], m))
                }
                false => making.make(&mut steps[i]),
            };
            if made.is_err() {
                return Ok(None);
            }
        }
        let (made, casings) = (making.made, making.casings);
        let (from, rows_read) = laid(asked, &mut last, &made, &casings, Some(outer))?;
        steps.push(last);
        Ok(Some(Once {
            steps,
            made,
            casings,
            from,
            rows_read,
        }))
    }

    /// Its last step read off its text, `outer` laying the query around it.
    pub(super) fn ready(
        &self,
        asked: Asked,
        outer: &Outer,
        accrued: &Accrued,
    ) -> Result<Box<Ready<'_>>> {
        let mut casings = self.casings.clone();
        Ready::of(
            asked,
            self.steps.last().expect("a step"),
            &self.from,
            self.rows_read.clone(),
            &self.made,
            &mut casings,
            Some(outer),
            accrued,
            true,
        )
    }
}

/// A SELECT step's FROM laid out, its stars read as its columns, and the type of each relation's
/// whole row it reads; the columns of the query around it after its own.
fn laid(
    asked: Asked,
    step: &mut Step,
    made: &Steps,
    casings: &Casings,
    outer: Option<&Outer>,
) -> Result<(From, Vec<(*const Expr, ColumnType)>)> {
    let catalog = asked.reads.catalog();
    let release = asked.release;
    // The FROM laid out, and its stars read as its columns.
    let mut from = {
        let SetExpr::Select(s) = step.query.body.as_ref() else {
            return Err(Error::new("a step is a SELECT"));
        };
        let systems = {
            let t = step.query.to_string().to_lowercase();
            t.contains("ctid") || t.contains("tableoid")
        };
        if systems {
            let ons = s.from.iter().flat_map(|f| &f.joins).filter_map(|j| {
                use sqlparser::ast::{JoinConstraint, JoinOperator as J};
                match &j.join_operator {
                    J::Inner(JoinConstraint::On(e))
                    | J::Join(JoinConstraint::On(e))
                    | J::Left(JoinConstraint::On(e))
                    | J::LeftOuter(JoinConstraint::On(e))
                    | J::Right(JoinConstraint::On(e))
                    | J::RightOuter(JoinConstraint::On(e))
                    | J::FullOuter(JoinConstraint::On(e)) => Some(e),
                    _ => None,
                }
            });
            for e in s.selection.iter().chain(s.having.iter()).chain(ons) {
                if let Some(x) = ctid_from_outside(e) {
                    return Err(ctid_refusal(&x));
                }
            }
        }
        // A table an outer join may leave NULL, read as a whole row, is told NULL by its tableoid;
        // any other relation by a column of its own.
        let telling = reads_a_nulled_row(&step.query);
        let systems = systems || telling;
        let mut laying = Laying {
            catalog,
            made,
            calls: &step.calls,
            laterals: &step.laterals,
            joined: &step.inside.laterals,
            asked,
            casings,
            outer,
            release,
            columns: Vec::new(),
            systems,
            telling,
            under: false,
            refused: HashMap::new(),
            aliases: Vec::new(),
            domains: Vec::new(),
        };
        let mut items = Vec::with_capacity(s.from.len());
        for item in &s.from {
            items.push(laying.item(item)?);
        }
        From {
            columns: laying.columns,
            items,
            outer_at: 0,
            refused: laying.refused,
            hidden: step.inside.hidden.clone(),
            unseen: outer.map(|o| o.unseen.clone()).unwrap_or_default(),
            laid: step.laid.clone(),
            aliases: laying.aliases,
            domains: laying.domains,
        }
    };
    {
        let leaves = from.named_leaves();
        for (i, l) in leaves.iter().enumerate() {
            let q = l.leaf_named().unwrap();
            if leaves[..i].iter().any(|x| x.leaf_named() == Some(q)) {
                return Err(Error::new(format!(
                    "table name \"{q}\" specified more than once"
                )));
            }
        }
    }
    let expands = super::image::expands_rows(&step.query);
    if expands {
        rows_written_out(&mut step.query, &from, catalog, outer, release, None)?;
    }
    if let SetExpr::Select(s) = step.query.body.as_mut() {
        starred(&mut s.projection, &from, catalog)?;
    }
    let mut rows_read = whole_rows(&mut step.query, &from, catalog, outer)?;
    if expands {
        let rows = Some(&mut rows_read);
        rows_written_out(&mut step.query, &from, catalog, outer, release, rows)?;
    }
    from.outer_at = from.columns.len();
    if let Some(o) = outer {
        from.columns.extend(o.columns.iter().cloned());
    }
    Ok((from, rows_read))
}

/// A SELECT step read off its text before any row: its subqueries' plans, its pipeline prepared,
/// the words it writes, the conjuncts of its WHERE its FROM is read by and those that tie it to the
/// query around it. A subquery's is read so once a round and run for each set of values that asks.
pub(super) struct Ready<'s> {
    step: &'s Step,
    from: &'s From,
    made: &'s Steps,
    plans: super::subqueries::Plans<'s>,
    on_plans: Vec<(*const Node, Vec<Col>, super::subqueries::Plans<'s>)>,
    p: pipeline::Prepared<'s>,
    casings: Casings,
    domains: Vec<Option<String>>,
    named: Named,
    /// What it writes outside its FROM's joins' ONs and USINGs.
    outside: Named,
    wheres: Vec<&'s Expr>,
    tied: Vec<(&'s Expr, &'s Expr)>,
    /// Whether a one-time condition of its WHERE does not hold, so its FROM gives no rows.
    shut: bool,
    /// Whether, as a subquery's, its FROM reads nothing of the query around it, read once and met
    /// with each row by the =s that tie them.
    keepable: bool,
    /// Whether a step after it meets it as a join's right side, so it watches its rows as it
    /// makes them.
    watching: bool,
    /// Whether, made as it is read, it hands each row on before the next is made.
    by_row: bool,
}

impl<'s> Ready<'s> {
    /// `made_once` where the steps before it were made once a round, reading nothing of the query
    /// around it. Held apart from the stack of the step that reads it, whose rows may call a
    /// function whose body is read in turn.
    #[allow(clippy::too_many_arguments)]
    fn of(
        asked: Asked,
        step: &'s Step,
        from: &'s From,
        rows_read: Vec<(*const Expr, ColumnType)>,
        made: &'s Steps,
        casings: &mut Casings,
        outer: Option<&Outer>,
        accrued: &Accrued,
        made_once: bool,
    ) -> Result<Box<Ready<'s>>> {
        let catalog = asked.reads.catalog();
        let (params, release, now) = (asked.params, asked.release, asked.now);
        // An aggregate of the query's around a subquery alone is that query's, wherever in the
        // subquery it stands: refused in PostgreSQL's words where the subquery stands in a clause
        // of that query no aggregate may stand in.
        if let Some(clause) = outer.and_then(|o| o.clause) {
            if aggregate_around(&step.query, from) {
                return Err(Error::new(format!(
                    "aggregate functions are not allowed in {clause}"
                )));
            }
        }
        // Each column of the FROM of the domain it was laid with, one of the query around it of the
        // one that query's is of: held for its subqueries, made over it.
        let domains: Vec<Option<String>> = {
            let columns = from.typed();
            let mut d = from.domains.clone();
            d.resize(from.outer_at, None);
            d.extend(columns[from.outer_at..].iter().map(|(q, n, _)| typed::around_domain(q.as_deref(), n)));
            d
        };
        let _around = typed::around_held(
            from.typed().into_iter().zip(&domains).map(|((q, n, _), d)| (q, n, d.clone())).collect(),
        );
        let (mut plans, mut seeded) =
            super::subqueries::Plans::of(asked, &step.query, &from.columns, made, casings)?;
        // A LIMIT's or an OFFSET's subquery reads no column of the step's own FROM.
        for (e, clause) in super::subqueries::counts(&step.query) {
            if plans.reads_own(e) {
                return Err(Error::new(format!(
                    "argument of {clause} must not contain variables"
                )));
            }
        }
        // A join met on a unique key of the step's one table, by its columns' places.
        if let [Node {
            what: What::Table { table, .. },
            at,
            ..
        }] = from.items.as_slice()
        {
            let t = &catalog.tables[*table];
            let own: Vec<usize> = stored(t).collect();
            plans.lead(&|places: &[usize]| {
                let met: Vec<usize> = places
                    .iter()
                    .filter_map(|p| own.get(p.checked_sub(*at)?).copied())
                    .collect();
                t.orders.iter().any(|o| {
                    o.unique
                        && o.predicate.is_none()
                        && !o.levels.is_empty()
                        && o.levels.iter().all(
                            |l| matches!(l, crate::catalog::Level::Column(c) if met.contains(c)),
                        )
                })
            });
        }
        // A relation's whole row is of its row type.
        seeded.extend(rows_read);
        let typed = from.typed();
        let mut keyed: Vec<(String, Vec<String>)> = Vec::new();
        let mut led: Vec<(String, Vec<String>)> = Vec::new();
        let mut joined: Vec<&Expr> = Vec::new();
        let mut joins: Vec<&Node> = Vec::new();
        {
            let mut leaves = Vec::new();
            for n in &from.items {
                n.leaves(&mut leaves);
            }
            for l in &leaves {
                match &l.what {
                    What::Table { table, qualifier, .. } => {
                        let t = &catalog.tables[*table];
                        let primary: Vec<String> = t
                            .orders
                            .iter()
                            .find(|o| o.constraint.as_ref().is_some_and(|k| k.primary))
                            .map(|o| {
                                o.levels
                                    .iter()
                                    .map(|lv| t.columns[lv.column()].name.clone())
                                    .collect()
                            })
                            .unwrap_or_default();
                        keyed.push((qualifier.clone(), primary));
                        led.push((qualifier.clone(), leading_columns(t)));
                    }
                    What::Call { call, .. } => {
                        joined.extend(call.functions.iter().map(|c| &c.expr))
                    }
                    _ => {}
                }
            }
            // A call's scalar subqueries typed by their one column, as the call was.
            let called: Vec<&Expr> = leaves
                .iter()
                .filter_map(|l| match &l.what {
                    What::Call { call, .. } => Some(call.functions.iter().map(|c| &c.expr)),
                    _ => None,
                })
                .flatten()
                .collect();
            if !called.is_empty() {
                let of = super::subqueries::Plans::of_exprs;
                seeded.extend(of(asked, &called, &from.columns, made, casings)?.1);
            }
            fn ons<'n>(n: &'n Node, out: &mut Vec<&'n Node>) {
                if let What::Join {
                    left, right, on, ..
                } = &n.what
                {
                    ons(left, out);
                    ons(right, out);
                    if on.is_some() {
                        out.push(n);
                    }
                }
            }
            for n in &from.items {
                ons(n, &mut joins);
            }
            joined.extend(joins.iter().filter_map(|n| match &n.what {
                What::Join { on, .. } => on.as_ref(),
                _ => None,
            }));
        }
        // A join's ON takes no set-returning function, refused with the FROM it is read in; and
        // names only its two sides and the query around the step.
        for n in &joins {
            if let What::Join { on: Some(on), .. } = &n.what {
                pipeline::sets_refused(on, "JOIN conditions")?;
                on_names(from, n, on)?;
            }
        }
        // Each join's ON holding a subquery: its subqueries read as the pairs it meets are, over
        // the join's two sides and the query's around the step; a FULL JOIN's checked once they
        // are.
        let mut on_plans: Vec<(*const Node, Vec<Col>, super::subqueries::Plans)> = Vec::new();
        {
            let mut leaves = Vec::new();
            for n in &from.items {
                n.leaves(&mut leaves);
            }
            for n in &joins {
                let What::Join {
                    left,
                    right,
                    kind,
                    on: Some(on),
                    ..
                } = &n.what
                else {
                    continue;
                };
                let mut found = Vec::new();
                pipeline::subqueries_in(on, &mut found);
                if found.is_empty() {
                    continue;
                }
                let columns: Vec<Col> = from.columns[n.at..n.at + left.width + right.width]
                    .iter()
                    .chain(&from.columns[from.outer_at..])
                    .cloned()
                    .collect();
                let unseen: Vec<String> = leaves
                    .iter()
                    .filter(|l| l.at < n.at)
                    .filter_map(|l| l.leaf_named().map(str::to_string))
                    .collect();
                let full = *kind == Kind::Full;
                let (p, types) = super::subqueries::Plans::of_on(
                    asked, on, &columns, made, casings, full, &unseen,
                )?;
                if full && !hashable(&from.columns, left, right, on, &|e| p.read_by(e)) {
                    return Err(Error::new(FULL_UNMET));
                }
                seeded.extend(types);
                on_plans.push((*n as *const Node, columns, p));
            }
        }
        let _domains = typed::domains_held(domains.clone());
        let mut p = pipeline::prepare(
            &step.query,
            &typed,
            &keyed,
            &led,
            release,
            now,
            &joined,
            seeded,
            plans.around(),
            Some(&plans),
            Some(&*casings),
        )?;
        // A column it returns as it reads it, or cast to a domain, is of that domain for what
        // reads it.
        if let SetExpr::Select(s) = step.query.body.as_ref() {
            let out = s
                .projection
                .iter()
                .map(|i| match i {
                    SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                        typed::domain_in(e, &typed)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            if step.name.is_empty() {
                typed::question_made(outer, &out);
            }
            super::handed::step_made(&step.name, out);
        }
        let place = |q: &Option<String>, n: &str| {
            pipeline::naming(
                from.columns
                    .iter()
                    .map(|c| (c.qualifier.as_deref(), c.name.as_str())),
                q.as_deref(),
                n,
            )
        };
        // An aggregate of the query's around a subquery alone is that query's: refused in
        // PostgreSQL's words where the subquery stands in a clause of that query no aggregate may
        // stand in.
        if let Some(o) = outer {
            for a in p.aggregates() {
                let mut read = Vec::new();
                pipeline::columns_read(a, &mut read);
                let around = |(q, n): &(Option<String>, String)| {
                    place(q, n).first().is_some_and(|&i| i >= from.outer_at)
                };
                if !read.is_empty() && read.iter().all(around) {
                    return Err(Error::new(match o.clause {
                        Some(c) => format!("aggregate functions are not allowed in {c}"),
                        None => format!(
                            "{a} is not read: an aggregate of the query around a subquery"
                        ),
                    }));
                }
            }
        }
        // Each column it reads is one of its FROM's, refused before any row as PostgreSQL's parser
        // refuses one it finds none or two of. A parse tree handed to pg_get_expr is read there
        // alone.
        let outside_trees: Vec<usize> = p
            .reads_but_trees()
            .iter()
            .filter_map(|(q, n)| match place(q, n).as_slice() {
                [one] => Some(*one),
                _ => None,
            })
            .collect();
        // A name read only in joins' ONs is the one each ON's sides hold, as `on_names` found it.
        let ons: Vec<*const Expr> = joins
            .iter()
            .filter_map(|n| match &n.what {
                What::Join { on: Some(on), .. } => Some(on as *const Expr),
                _ => None,
            })
            .collect();
        let beside = p.reads_beside(&ons);
        for (q, n) in p.reads() {
            let found = place(&q, &n);
            if found.len() > 1 && !beside.contains(&(q.clone(), n.clone())) {
                continue;
            }
            if let [one] = found.as_slice() {
                if let Some(why) = from.refused.get(one).filter(|_| outside_trees.contains(one)) {
                    return Err(Error::new(format!(
                        "{why}, only a running server's, and a snail has no server: it is not read"
                    )));
                }
            }
            if let Some(e) = q.as_deref().and_then(|q| pipeline::too_many_names(q, &n)) {
                return Err(e);
            }
            match (found.len(), q) {
                (1, _) => {}
                (0, Some(q))
                    if !from
                        .columns
                        .iter()
                        .any(|c| pipeline::answers_to(c.qualifier.as_deref(), &q)) =>
                {
                    return Err(from.no_entry(catalog, &q))
                }
                (0, Some(q)) => return Err(from.no_column(catalog, Some(&q), &n)),
                (0, None) => return Err(from.no_column(catalog, None, &n)),
                _ => return Err(Error::new(format!("column reference \"{n}\" is ambiguous"))),
            }
        }
        let carried: Vec<(Option<String>, String, Carried)> = from
            .columns
            .iter()
            .map(|c| (c.qualifier.clone(), c.name.clone(), c.carried.clone()))
            .collect();
        p.carried = casings.add_step(&step.name, &p, &carried)?;
        let casings: &Casings = casings;
        // The FROM's rows.
        // The words it writes, its functions' calls and LATERAL subqueries among them.
        let text = |query: String| {
            std::iter::once(query)
                .chain(
                    step.calls
                        .iter()
                        .flat_map(|c| &c.functions)
                        .map(|c| c.expr.to_string()),
                )
                .chain(step.laterals.iter().map(|(q, _)| q.to_string()))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let named = Named::of(&text(step.query.to_string()));
        // The same, every ON and USING of its FROM's joins left out.
        let outside = Named::of(&text(outside_joins(&step.query)));
        let mut wheres = Vec::new();
        if let SetExpr::Select(s) = step.query.body.as_ref() {
            if let Some(w) = &s.selection {
                conjuncts(w, &mut wheres);
            }
        }
        let tied = ties(&wheres, from, &p.types, casings);
        // A conjunct reading no column, its subqueries reading nothing of the query around it, is
        // read once before any row, as PostgreSQL's one-time filter is: where it does not hold, the
        // FROM gives no rows.
        // A FALSE written among them shuts it unread, as PostgreSQL's planner folds the WHERE.
        let mut shut = wheres
            .iter()
            .any(|w| pipeline::written_truth(w) == Some(false));
        let gates: Vec<&Expr> = wheres
            .iter()
            .copied()
            .filter(|w| {
                let mut read = Vec::new();
                pipeline::columns_read(w, &mut read);
                read.is_empty() && plans.only_once(w)
            })
            .collect();
        if !gates.is_empty() && !shut {
            let subs =
                super::subqueries::Subs::new(&plans, asked, made, casings, &from.columns, accrued);
            let frame = pipeline::Frame {
                found: Default::default(),
                columns: from.frame_columns(0, from.columns.len()),
                params,
                release,
                casings,
                types: &p.types,
                now,
                subqueries: Some(&subs),
                reads: Some(asked.reads),
                below: None,
            };
            let row = vec![Value::Null; from.columns.len()];
            for g in gates {
                let v = pipeline::holds(g, &row, &frame, &pipeline::computed_none())?;
                if v != Some(true) {
                    shut = true;
                    break;
                }
            }
        }
        // A conjunct naming the query around it is the pipeline's alone.
        let around: Vec<&str> = from.columns[from.outer_at..]
            .iter()
            .flat_map(|c| {
                std::iter::once(c.name.as_str())
                    .chain(c.qualifier.as_deref().map(pipeline::unmarked))
            })
            .collect();
        wheres.retain(|w| {
            !words(&super::image::written(*w))
                .iter()
                .any(|x| around.contains(&x.as_str()))
        });
        let mut leaves = Vec::new();
        for n in &from.items {
            n.leaves(&mut leaves);
        }
        // A join's ON naming the query around it meets other pairs for each row that asks.
        let on_around = joins.iter().any(|n| match &n.what {
            What::Join { on: Some(e), .. } => words(&super::image::written(e))
                .iter()
                .any(|x| around.contains(&x.as_str())),
            _ => false,
        });
        let keepable = !on_around
            && leaves.iter().all(|l| match l.what {
                What::Table { .. } => true,
                What::Made { .. } => made_once,
                _ => false,
            });
        Ok(Box::new(Ready {
            step,
            from,
            made,
            plans,
            on_plans,
            p,
            casings: casings.clone(),
            domains,
            named,
            outside,
            wheres,
            tied,
            shut,
            keepable,
            watching: false,
            by_row: true,
        }))
    }

    /// Whether, as a subquery's, its FROM is read once a round, whatever the rows asking.
    pub(super) fn reads_once(&self) -> bool {
        self.keepable
    }

    /// The bytes its FROM's rows take held column-wise, at the most its tables' directories give:
    /// each table's rows, where `conditioned` those the step's own conditions on it leave of a table
    /// nothing may leave NULL, a join's side met by a unique key of its own once for each row of the
    /// other; each column its words name at its value's width, a text column at its bytes and
    /// the end it is held with. None where a relation of its FROM is no table of the file, or a
    /// column's width is not known.
    pub(super) fn rows_most(&self, asked: Asked, conditioned: bool) -> Result<Option<u64>> {
        let mut rows = 1u64;
        let mut width = 0f64;
        for n in &self.from.items {
            let Some((r, w)) = self.node_most(n, asked, conditioned)? else {
                return Ok(None);
            };
            rows = rows.saturating_mul(r);
            width += w;
        }
        Ok(Some((rows as f64 * width).min(u64::MAX as f64) as u64))
    }

    /// Whether its subqueries' keys are read and held before its rows: every subquery reading the
    /// query around it an EXISTS read as the join it is, their keys taking fewer bytes held than
    /// its FROM's rows, each at the most the directories give, the rows at those the step's own
    /// conditions leave, and those of every one but the one taking most within half what the room
    /// has left.
    fn keys_first(&self, subs: &super::subqueries::Subs, asked: Asked) -> Result<bool> {
        let Some((keys, most)) = subs.keys_most()? else {
            return Ok(false);
        };
        let Some(rows) = self.rows_most(asked, false)? else {
            return Ok(false);
        };
        // Its tables' orders walked to the blocks the step's own conditions reach only where their
        // whole rows would take more than the keys.
        let rows = match keys < rows {
            true => self.rows_most(asked, true)?.unwrap_or(rows),
            false => rows,
        };
        let free = crate::room::current().map_or(u64::MAX, |r| r.free_bytes());
        Ok(keys < rows && keys - most <= free / 2)
    }

    /// The most rows a table of its FROM keeps under the step's own conditions on it alone, as its
    /// orders' directories bound them walked to its blocks, no column page read; none where it has
    /// none, or where they are not priced so.
    fn rows_left_of(&self, n: &Node, asked: Asked) -> Result<Option<u64>> {
        let What::Table {
            table,
            qualifier,
            aliased,
            sample: None,
        } = &n.what
        else {
            return Ok(None);
        };
        let conds = own_wheres(self.from, &self.wheres, n);
        if conds.is_empty() {
            return Ok(None);
        }
        let catalog = asked.reads.catalog();
        let t = &catalog.tables[*table];
        let Some(&first) = node_columns(t, n.width).first() else {
            return Ok(None);
        };
        let select = format!("{}.{}", quote(qualifier), quote(&t.column_at(first).name));
        let named = match aliased {
            true => format!("{} {}", quote_name(&t.name), quote(qualifier)),
            false => quote_name(&t.name),
        };
        match parsed(catalog, &select, &named, &conds) {
            Ok(q) => asked.reads.rows_left(&q),
            Err(_) => Ok(None),
        }
    }

    /// A relation of its FROM: its rows at the most, and the bytes a row of it takes held; where
    /// `conditioned`, a table's rows those the step's own conditions on it leave.
    fn node_most(&self, n: &Node, asked: Asked, conditioned: bool) -> Result<Option<(u64, f64)>> {
        let catalog = asked.reads.catalog();
        match &n.what {
            What::Table { table, .. } => {
                let Some(summed) = asked.reads.summed(*table)? else {
                    return Ok(None);
                };
                let t = &catalog.tables[*table];
                let rows = summed.rows.max(1) as f64;
                let mut width = 0f64;
                for (k, c) in stored(t).enumerate() {
                    let col = &self.from.columns[n.at + k];
                    if !self.outside.names(col.qualifier.as_deref(), &col.name) {
                        continue;
                    }
                    width += match (summed.bytes[c], held_width(col.ty)) {
                        (Some(b), _) => 4.0 + b as f64 / rows,
                        (None, Some(w)) => w as f64,
                        (None, None) => return Ok(None),
                    } + 0.125;
                }
                let rows = match conditioned {
                    true => self
                        .rows_left_of(n, asked)?
                        .map_or(summed.rows, |r| r.min(summed.rows)),
                    false => summed.rows,
                };
                Ok(Some((rows, width)))
            }
            What::Join {
                left,
                right,
                kind,
                on,
                merged,
            } => {
                // A side the join may leave NULL keeps its table's rows whole.
                let keep = |side: bool| match kind {
                    Kind::Inner | Kind::Cross => conditioned,
                    Kind::Left => conditioned && side,
                    Kind::Right => conditioned && !side,
                    Kind::Full => false,
                };
                let (Some((lr, lw)), Some((rr, rw))) = (
                    self.node_most(left, asked, keep(true))?,
                    self.node_most(right, asked, keep(false))?,
                ) else {
                    return Ok(None);
                };
                // A side met by a unique key of its own meets each row of the other once at the
                // most.
                let right_once = matches!(kind, Kind::Inner | Kind::Left)
                    && self.met_once(right, on.as_ref(), merged, catalog);
                let left_once = matches!(kind, Kind::Inner | Kind::Right)
                    && self.met_once(left, on.as_ref(), merged, catalog);
                let rows = match (right_once, left_once) {
                    (true, true) => lr.min(rr),
                    (true, false) => lr,
                    (false, true) => rr,
                    (false, false) => lr.saturating_mul(rr),
                };
                Ok(Some((rows, lw + rw)))
            }
            _ => Ok(None),
        }
    }

    /// Whether a join's side, a table, meets each row of the other side once at the most: its ON's
    /// =s, or its USING, name every column of a unique order of its own, whole.
    fn met_once(
        &self,
        side: &Node,
        on: Option<&Expr>,
        merged: &[Merged],
        catalog: &Catalog,
    ) -> bool {
        let What::Table { table, .. } = &side.what else {
            return false;
        };
        let t = &catalog.tables[*table];
        let own: Vec<usize> = stored(t).collect();
        let inside = |place: usize| (side.at..side.at + side.width).contains(&place);
        let mut met: Vec<usize> = merged
            .iter()
            .filter_map(|m| [m.left, m.right].into_iter().find(|&p| inside(p)))
            .map(|p| own[p - side.at])
            .collect();
        let mut conds = Vec::new();
        if let Some(e) = on {
            conjuncts(e, &mut conds);
        }
        let place = |e: &Expr| {
            let (q, n) = pipeline::column_of(e)?;
            match pipeline::naming(
                self.from
                    .columns
                    .iter()
                    .map(|c| (c.qualifier.as_deref(), c.name.as_str())),
                q.as_deref(),
                &n,
            )
            .as_slice()
            {
                [i] => Some(*i),
                _ => None,
            }
        };
        for c in conds {
            if let Expr::BinaryOp {
                left,
                op: BinaryOperator::Eq,
                right: r,
            } = c
            {
                match (place(left), place(r)) {
                    (Some(a), Some(b)) if inside(a) && !inside(b) => met.push(own[a - side.at]),
                    (Some(a), Some(b)) if inside(b) && !inside(a) => met.push(own[b - side.at]),
                    _ => {}
                }
            }
        }
        t.orders.iter().any(|o| {
            o.unique
                && o.predicate.is_none()
                && !o.levels.is_empty()
                && o.levels
                    .iter()
                    .all(|l| matches!(l, crate::catalog::Level::Column(c) if met.contains(c)))
        })
    }

    /// The step run: its FROM read, then each row read as the pipeline reads it; a subquery's for
    /// the values `outer` gives the query around it.
    pub(super) fn run(
        &self,
        asked: Asked,
        outer: Option<&Outer>,
        accrued: &Accrued,
        arm_before: Option<&Made>,
    ) -> Result<Made> {
        self.run_into(asked, outer, accrued, arm_before, None, None, None)
    }

    /// The same, the steps `streams` holds made as its FROM reads them; given `out`, each row it
    /// makes handed there as it is made, before the next, none once `stop` is set, and none kept.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_into(
        &self,
        asked: Asked,
        outer: Option<&Outer>,
        accrued: &Accrued,
        arm_before: Option<&Made>,
        streams: Option<&dyn Streaming>,
        stop: Option<&Rc<std::cell::Cell<bool>>>,
        out: Option<Each>,
    ) -> Result<Made> {
        let _domains = typed::domains_held(self.domains.clone());
        let _around = typed::around_held(
            self.from.typed().into_iter().zip(&self.domains).map(|((q, n, _), d)| (q, n, d.clone())).collect(),
        );
        let (params, release, made) = (asked.params, asked.release, self.made);
        let (step, from, plans, casings) = (self.step, self.from, &self.plans, &self.casings);
        let (named, tied, shut) = (&self.named, &self.tied, self.shut);
        let outside = &self.outside;
        let wheres = &self.wheres;
        let run_types = &self.p.types;
        let windowed = !self.p.windows().is_empty();
        let kept = outer.filter(|_| self.keepable);
        let names: Vec<String> = from.columns.iter().map(|c| c.name.clone()).collect();
        let columns: Columns = from
            .columns
            .iter()
            .map(|c| (c.qualifier.clone(), c.name.clone()))
            .collect();
        let types = self.p.returns.clone();
        let carried = self.p.carried.clone();
        // A step the steps after it read keeps its rows in the round's room as it makes them, those
        // past it written; the answer is the caller's. One its reader reads as it comes keeps none.
        let streaming = out.is_some();
        let mut out = out;
        let run_out = (!streaming && (!step.name.is_empty() || asked.answer_kept))
            .then(super::spill::Run::new);
        let mut gathered: Vec<Vec<Value>> = Vec::new();
        // A step a step after it meets as a join's right side, made once, watches its rows as it
        // makes them, for the orders of the tables that join may meet it with by their leading
        // levels, by its columns' names as it is read.
        let mut watches = match streaming || !self.watching || outer.is_some() {
            true => Vec::new(),
            false => {
                let mut names = self.p.names();
                for (n, r) in names.iter_mut().zip(&step.renames) {
                    *n = r.clone();
                }
                met::Watch::for_orders(asked.reads.catalog(), &names)
            }
        };
        let mut put = |rows: Vec<Vec<Value>>| -> Result<()> {
            if let Some(o) = out.as_mut() {
                return o(rows, None);
            }
            for r in &rows {
                watches.iter_mut().for_each(|w| w.see(r));
            }
            match &run_out {
                Some(run) => rows.into_iter().try_for_each(|r| run.push(r)),
                None => {
                    gathered.extend(rows);
                    Ok(())
                }
            }
        };
        let subs =
            super::subqueries::Subs::new(plans, asked, made, casings, &from.columns, accrued);
        let on_subs: Vec<(*const Node, super::subqueries::Subs)> = self
            .on_plans
            .iter()
            .map(|(n, columns, p)| {
                (
                    *n,
                    super::subqueries::Subs::new(p, asked, made, casings, columns, accrued),
                )
            })
            .collect();
        let ons: Ons = on_subs
            .iter()
            .map(|(n, s)| (*n, s as &dyn pipeline::Subqueries))
            .collect();
        let mut run = pipeline::StepRun::new(self.p.clone());
        run.hands_on = true;
        run.one_at_a_time = streaming && self.by_row;
        run.stop = stop.cloned();
        // Set once it makes no row more, its own cut ended or its reader reading none: its FROM
        // then hands it no row more.
        let halt = Rc::new(std::cell::Cell::new(false));
        let within = std::cell::Cell::new(run.takes_pieces());
        run.reads = Some(asked.reads);
        if !plans.is_empty() {
            run.subqueries = Some(&subs);
        }
        if let Some(o) = outer {
            let mut row = vec![Value::Null; from.outer_at];
            row.extend(o.values.iter().cloned());
            run.around(row);
        }
        let fed = std::cell::Cell::new(false);
        let mut order_out = None;
        // A step of its own over one relation, or a join of relations, with no subquery asked after
        // it, may have its rows come in the order a strand of its first table gives.
        let wanted_along = match (&kept, arm_before, shut) {
            (None, None, false) if from.items.len() == 1 => super::strands::wants(&step.query),
            _ => None,
        };
        let in_order: std::cell::Cell<Option<super::strands::Led>> =
            std::cell::Cell::new(wanted_along.as_ref().map(|w| w.led));
        let along_wanted = wanted_along.as_ref().map(|w| (w, &in_order));
        // A step over one table that sorts as one of its B-trees read backward.
        if kept.is_none() && arm_before.is_none() && !shut && from.items.len() == 1 {
            let mut leaves = Vec::new();
            from.items[0].leaves(&mut leaves);
            if let [Node {
                what: What::Table { table, .. },
                ..
            }] = leaves.as_slice()
            {
                let table = &asked.reads.catalog().tables[*table];
                if super::strands::backward(&step.query, table) {
                    run.backward();
                }
                if super::strands::gives_windows(&step.query, table) {
                    run.windows_given();
                }
            }
        }
        let rows_known: std::cell::Cell<Option<u64>> = std::cell::Cell::new(None);
        // The rows a step's sets make go on as they are made, a chunk at a time.
        let hands_each = streaming || run.makes_sets();
        let mut feed = |mut rows: Vec<Vec<Value>>, order: Option<usize>| -> Result<()> {
            if halt.get() && fed.get() {
                return Ok(());
            }
            if !fed.get() {
                if let Some(led) = in_order.get() {
                    run.along(led);
                }
                if let Some(n) = rows_known.get() {
                    run.expect_rows(n);
                }
            }
            fed.set(true);
            if let Some(o) = outer {
                for r in &mut rows {
                    r.extend(o.values.iter().cloned());
                }
            }
            let rel = Relation {
                names: names.clone(),
                rows,
                order,
            };
            let each: Option<&mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>> = match hands_each {
                true => Some(&mut put),
                false => None,
            };
            if let Some(out) = run.feed(rel, columns.clone(), params, release, casings, each)? {
                order_out = out.order;
                put(out.rows)?;
            }
            if run.ended() {
                halt.set(true);
            }
            Ok(())
        };
        match kept {
            _ if shut => {}
            // A subquery's FROM of tables alone reads nothing of the query around it: read once,
            // and met with each row by the =s that tie them.
            Some(o) => {
                let found = o.kept.rows.borrow().get(&step.name).cloned();
                let tie = Tie {
                    tied,
                    from,
                    asked,
                    casings,
                    types: run_types,
                };
                let parted = match found {
                    Some(p) => p,
                    None => {
                        let keeps = tied_keeps(tied, from, o, asked, casings, run_types)?;
                        let in_passes = !tied.is_empty()
                            && o.kept.in_order.get()
                            && o.kept.around.borrow().is_some()
                            && o.kept.rows.borrow().is_empty();
                        let read = |each: Each| {
                            read_from(
                                asked,
                                from,
                                named,
                                outside,
                                wheres.clone(),
                                casings,
                                run_types,
                                made,
                                accrued,
                                &step.laterals,
                                outer,
                                &ons,
                                keeps.clone(),
                                &rows_known,
                                None,
                                None,
                                None,
                                None,
                                each,
                            )
                        };
                        let parted = Rc::new(Parted::read(&tie, in_passes, &rows_known, read)?);
                        o.kept
                            .rows
                            .borrow_mut()
                            .insert(step.name.clone(), parted.clone());
                        // Past the room, the answers are made in the order of the keys' hashes:
                        // this row's among them.
                        if parted.in_passes() {
                            tie.in_hash_order(o)?;
                            o.kept.answers_now.set(true);
                            feed(Vec::new(), None)?;
                            return Ok(Made::of(
                                Relation {
                                    names: Vec::new(),
                                    rows: Vec::new(),
                                    order: None,
                                },
                                types,
                                carried,
                            ));
                        }
                        parted
                    }
                };
                parted.rows_for(&tie, o, &mut feed)?;
            }
            None => {
                let keeps = match arm_before {
                    Some(m)
                        if !windowed
                            && step.query.limit_clause.is_none()
                            && step.query.fetch.is_none() =>
                    {
                        arm_keeps(&step.query, from, m)?
                    }
                    _ => Vec::new(),
                };
                // A step holding subqueries has every row of its FROM before the first asks, and
                // reads no table while it reads its rows: any other is handed them as they come,
                // as is one whose subqueries reading the query around it are each made for each
                // row that asks it, and one whose subqueries' keys are read and held first.
                let keys_first =
                    !plans.is_empty() && !plans.each_row() && self.keys_first(&subs, asked)?;
                if keys_first {
                    subs.keys_held_first()?;
                }
                match (plans.is_empty() || plans.each_row() || keys_first, keys_first) {
                    (true, false) => read_from(
                        asked,
                        from,
                        named,
                        outside,
                        wheres.clone(),
                        casings,
                        run_types,
                        made,
                        accrued,
                        &step.laterals,
                        outer,
                        &ons,
                        keeps,
                        &rows_known,
                        along_wanted,
                        streams,
                        Some(&halt),
                        Some(&within),
                        &mut feed,
                    )?,
                    // Past the room, a row the keys held do not answer is written beside its
                    // key's part, and met with it once the part's keys are held. While an EXISTS no
                    // row may ask is unread, each row passes alone, so that none passes after the
                    // first that asks it before its keys are held.
                    (true, true) => {
                        let around: &[Value] = outer.map_or(&[], |o| &o.values);
                        read_from(
                            asked,
                            from,
                            named,
                            outside,
                            wheres.clone(),
                            casings,
                            run_types,
                            made,
                            accrued,
                            &step.laterals,
                            outer,
                            &ons,
                            keeps,
                            &rows_known,
                            along_wanted,
                            streams,
                            Some(&halt),
                            Some(&within),
                            &mut |c, at| {
                                let mut now = Vec::new();
                                for r in c {
                                    let Some(r) = subs.passes(r, around)? else {
                                        continue;
                                    };
                                    match subs.is_cut() || !subs.unasked() {
                                        true => now.push(r),
                                        false => {
                                            if !now.is_empty() {
                                                feed(std::mem::take(&mut now), at)?;
                                            }
                                            feed(vec![r], at)?;
                                        }
                                    }
                                }
                                match now.is_empty() {
                                    true => Ok(()),
                                    false => feed(now, at),
                                }
                            },
                        )?;
                        subs.met_cut(around, &mut |c| feed(c, None))?;
                    }
                    (false, _) => {
                        let place = super::spill::Run::new();
                        let mut order = None;
                        let around: &[Value] = outer.map_or(&[], |o| &o.values);
                        read_from(
                            asked,
                            from,
                            named,
                            outside,
                            wheres.clone(),
                            casings,
                            run_types,
                            made,
                            accrued,
                            &step.laterals,
                            outer,
                            &ons,
                            keeps,
                            &rows_known,
                            along_wanted,
                            streams,
                            None,
                            None,
                            &mut |c, at| {
                                order = at;
                                // Each row seen by the subqueries before it takes its room.
                                c.into_iter().try_for_each(|r| {
                                    subs.see(&r, around);
                                    place.push(r)
                                })
                            },
                        )?;
                        place.seal()?;
                        let place = super::spill::Rows::one(place);
                        rows_known.set(Some(place.len() as u64));
                        subs.placing(&place, around);
                        subs.foresee(&place, around)?;
                        let mut at = 0;
                        place.each_chunk(&mut |c| {
                            subs.read_ahead(&c, at, around)?;
                            at += c.len();
                            feed(c, order)
                        })?;
                    }
                }
            }
        }
        if !fed.get() {
            feed(Vec::new(), None)?;
        }
        let (names_out, tail_order) = run.finish_each(params, release, casings, &mut put)?;
        order_out = order_out.or(tail_order);
        let rel = Relation {
            names: names_out,
            rows: gathered,
            order: order_out,
        };
        let mut m = Made::of(rel, types, carried);
        m.watched = watches;
        if let Some(run) = run_out {
            run.seal()?;
            m.kept = Some(super::spill::Rows::one(run));
        }
        Ok(m)
    }
}

/// What the rows that ask for a subquery hold of the columns its =s tie to the query around it:
/// each set of values they give what it names, the tie's expression read on it.
fn tied_keeps(
    tied: &[(&Expr, &Expr)],
    from: &From,
    o: &Outer,
    asked: Asked,
    casings: &Casings,
    types: &typed::Types,
) -> Result<Vec<Keep>> {
    let Some(sets) = o.kept.around.borrow().clone() else {
        return Ok(Vec::new());
    };
    let mut places = Vec::new();
    let mut exprs = Vec::new();
    for (a, b) in tied {
        let Some((q, n)) = pipeline::column_of(a) else {
            continue;
        };
        let found = pipeline::naming(
            from.columns[..from.outer_at]
                .iter()
                .map(|c| (c.qualifier.as_deref(), c.name.as_str())),
            q.as_deref(),
            &n,
        );
        if let [i] = found.as_slice() {
            places.push(*i);
            exprs.push(*b);
        }
    }
    if places.is_empty() {
        return Ok(Vec::new());
    }
    let frame = pipeline::Frame {
        found: Default::default(),
        columns: from.frame_columns(0, from.columns.len()),
        params: asked.params,
        release: asked.release,
        casings,
        types,
        now: asked.now,
        subqueries: None,
        reads: Some(asked.reads),
        below: None,
    };
    let none = pipeline::computed_none();
    let set_rows = Rows::of(sets.rows().collect())?;
    Ok(Keep::of_rows(places, &set_rows, false, &mut |set| {
        let mut row = vec![Value::Null; from.outer_at];
        row.extend(set.iter().cloned());
        exprs
            .iter()
            .map(|e| pipeline::eval(e, &row, &frame, &none))
            .collect()
    })?
    .into_iter()
    .collect())
}

/// What a set operation's first arm holds of the columns of the table its second arm, a SELECT of
/// one table, returns as its own, by their places among the arm's columns. NULLs meet, as the
/// operation meets its arms' rows.
fn arm_keeps(q: &Query, from: &From, before: &Made) -> Result<Vec<Keep>> {
    let SetExpr::Select(s) = q.body.as_ref() else {
        return Ok(Vec::new());
    };
    if from.items.len() != 1 || !matches!(from.items[0].what, What::Table { .. }) {
        return Ok(Vec::new());
    }
    let mut pairs = Vec::new();
    for (i, item) in s.projection.iter().enumerate() {
        let e = match item {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => e,
            _ => return Ok(Vec::new()),
        };
        let Some((q, n)) = pipeline::column_of(e) else {
            continue;
        };
        let found = pipeline::naming(
            from.columns[..from.outer_at]
                .iter()
                .map(|c| (c.qualifier.as_deref(), c.name.as_str())),
            q.as_deref(),
            &n,
        );
        if let [p] = found.as_slice() {
            pairs.push((*p, i));
        }
    }
    if pairs.is_empty() || before.rel.names.len() != s.projection.len() {
        return Ok(Vec::new());
    }
    Ok(Keep::of_rows(
        pairs.iter().map(|p| p.0).collect(),
        &before.rows_of()?,
        true,
        &mut |r| Ok(pairs.iter().map(|p| r[p.1].clone()).collect()),
    )?
    .into_iter()
    .collect())
}

/// Whether a question reads what only the pipeline over several relations reads: no table, or more
/// than one; a view, a FROM item other than a table or a step by name, a join other than CROSS JOIN,
/// a star, or a step's columns named by its alias.
pub(super) fn several(catalog: &Catalog, q: &Query) -> bool {
    let mut tables: Vec<String> = Vec::new();
    let mut steps: Vec<String> = Vec::new();
    let mut beyond = false;
    let mut note = |body: &SetExpr, steps: &[String], tables: &mut Vec<String>| match body {
        SetExpr::Select(s) => {
            beyond |= s.projection.iter().any(|i| {
                matches!(
                    i,
                    SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(..)
                )
            });
            for item in &s.from {
                for (k, t) in std::iter::once(&item.relation)
                    .chain(item.joins.iter().map(|j| &j.relation))
                    .enumerate()
                {
                    if k > 0
                        && !matches!(
                            item.joins[k - 1].join_operator,
                            JoinOperator::CrossJoin(JoinConstraint::None)
                        )
                    {
                        beyond = true;
                    }
                    match t {
                        TableFactor::Table {
                            name, args: None, ..
                        } => {
                            let n = crate::catalog::object_name(name);
                            if steps.contains(&n) {
                                continue;
                            }
                            if catalog.view(&n).is_some() {
                                beyond = true;
                            }
                            if !tables.contains(&n) {
                                tables.push(n);
                            }
                        }
                        _ => beyond = true,
                    }
                }
            }
        }
        _ => beyond = true,
    };
    if let Some(with) = &q.with {
        if with.recursive {
            return true;
        }
        for cte in &with.cte_tables {
            // A step's own WITH makes steps of its own.
            if cte.query.with.is_some() {
                return true;
            }
            note(cte.query.body.as_ref(), &steps, &mut tables);
            steps.push(crate::catalog::ident(&cte.alias.name));
        }
    }
    note(q.body.as_ref(), &steps, &mut tables);
    let renamed = q
        .with
        .as_ref()
        .is_some_and(|w| w.cte_tables.iter().any(|c| !c.alias.columns.is_empty()));
    beyond || renamed || tables.len() != 1
}

/// Whether a question's FROM names a table under an alias that renames its columns, which only the
/// relations' reader reads.
pub(super) fn renames_columns(q: &Query) -> bool {
    fn renames(f: &TableFactor) -> bool {
        match f {
            TableFactor::Table { alias: Some(a), .. } => !a.columns.is_empty(),
            TableFactor::NestedJoin {
                table_with_joins: t,
                ..
            } => renames(&t.relation) || t.joins.iter().any(|j| renames(&j.relation)),
            _ => false,
        }
    }
    let SetExpr::Select(s) = q.body.as_ref() else {
        return false;
    };
    s.from
        .iter()
        .any(|t| renames(&t.relation) || t.joins.iter().any(|j| renames(&j.relation)))
}

/// Whether a question names a view.
pub(super) fn names_a_view(catalog: &Catalog, q: &Query) -> bool {
    if catalog.views.is_empty() {
        return false;
    }
    let mut q = q.clone();
    let mut found = false;
    super::each_table(&mut q, &mut |t| {
        if let TableFactor::Table { name, .. } = t {
            found |= catalog.view(&crate::catalog::object_name(name)).is_some();
        }
    });
    found
}

/// A catalog whose tables are read as holding no rows: what a view's question is checked over.
pub(super) struct Empty<'c>(pub(super) &'c Catalog);

impl Reads for Empty<'_> {
    fn catalog(&self) -> &Catalog {
        self.0
    }

    fn read_each(
        &self,
        _q: &Question,
        _order: Option<&str>,
        _kept: Option<&KeySet>,
        _most: &std::cell::Cell<Option<u64>>,
        _stop: Option<&std::cell::Cell<bool>>,
        _each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<Round> {
        Ok(Round::default())
    }

    fn strand_wins(&self, _q: &Question, _strand: &str) -> Result<bool> {
        Ok(false)
    }

    fn read_join(
        &self,
        _q: &Question,
        _each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<Round> {
        Ok(Round::default())
    }

    fn snails(&self) -> usize {
        1
    }

    fn holds_rows(&self) -> bool {
        false
    }
}

/// The names of the columns a question returns, read over a catalog whose tables hold no rows.
pub(super) fn checked(catalog: &Catalog, q: &Query) -> Result<Vec<String>> {
    let (batch, _) = answer(&Empty(catalog), q, &[])?;
    Ok(batch
        .schema()
        .fields()
        .iter()
        .map(|f| f.name().clone())
        .collect())
}

/// Several snails' tables, each read from the snail that holds it: `at` names, for each table of
/// the catalog, its snail and its place there.
pub(super) struct Across<'a> {
    pub snails: Vec<&'a super::Snail>,
    pub at: &'a [(usize, usize)],
    pub catalog: &'a Catalog,
    /// For each snail, the range of OIDs its session shows its objects in; none where the values
    /// are shown as the files keep them.
    pub ranges: &'a [u32],
}

impl Across<'_> {
    /// A question on the catalog's tables as the snails' files keep their OIDs, and the range of
    /// each side's snail.
    fn kept(&self, q: &Question) -> (Question, Vec<u32>) {
        let ranges: Vec<u32> = q
            .sides
            .iter()
            .map(|s| self.ranges.get(self.at[s.table].0).copied().unwrap_or(0))
            .collect();
        let tables: Vec<&Table> = q.sides.iter().map(|s| &self.catalog.tables[s.table]).collect();
        let mut kept = q.clone();
        super::across::kept_conditions(&mut kept, &tables, &|side| ranges[side]);
        (kept, ranges)
    }

    /// Rows the snails read, as the session shows their OIDs.
    fn shown(&self, rows: &mut [Vec<Value>], q: &Question, ranges: &[u32]) {
        let tables: Vec<&Table> = q.sides.iter().map(|s| &self.catalog.tables[s.table]).collect();
        super::across::shown_rows(rows, q, &tables, &|side| ranges[side]);
    }
}

impl Reads for Across<'_> {
    fn catalog(&self) -> &Catalog {
        self.catalog
    }

    fn read_join(
        &self,
        q: &Question,
        each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<Round> {
        let at: Vec<(usize, usize)> = q.sides.iter().map(|s| self.at[s.table]).collect();
        let (kept, ranges) = self.kept(q);
        super::join::read_join(&self.snails, &at, &kept, &mut |mut rows| {
            self.shown(&mut rows, q, &ranges);
            each(rows)
        })
    }

    fn strand_wins(&self, q: &Question, strand: &str) -> Result<bool> {
        let (s, t) = self.at[q.sides[0].table];
        let (mut local, _) = self.kept(q);
        local.sides[0].table = t;
        Reads::strand_wins(self.snails[s], &local, strand)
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
        let (s, t) = self.at[q.sides[0].table];
        let (mut local, ranges) = self.kept(q);
        local.sides[0].table = t;
        // Keys of OIDs the session shows are none the file keeps: the side read whole.
        let kept = match ranges[0] != 0
            && self.catalog.tables[q.sides[0].table]
                .columns
                .iter()
                .any(|c| matches!(c.ty, ColumnType::Reg(..)))
        {
            true => None,
            false => kept,
        };
        let mut r = self.snails[s].read_blocks(&local, order, kept, most, stop, &mut |mut rows| {
            self.shown(&mut rows, q, &ranges);
            each(rows)
        })?;
        let mut parts = vec![Round::default(); self.snails.len()];
        parts[s] = r.clone();
        r.snails = parts;
        Ok(r)
    }

    fn snails(&self) -> usize {
        self.snails.len()
    }

    fn summed(&self, table: usize) -> Result<Option<Summed>> {
        let (s, t) = self.at[table];
        Reads::summed(self.snails[s], t)
    }

    fn runs_of(
        &self,
        table: usize,
        order: usize,
        width: u64,
        most: u64,
    ) -> Result<Option<Vec<Vec<crate::places::KeyValue>>>> {
        let (s, t) = self.at[table];
        Reads::runs_of(self.snails[s], t, order, width, most)
    }

    fn rows_left(&self, q: &Question) -> Result<Option<u64>> {
        let (s, t) = self.at[q.sides[0].table];
        let (mut local, _) = self.kept(q);
        local.sides[0].table = t;
        Reads::rows_left(self.snails[s], &local)
    }
}

/// Each bare name a join's ON reads that names one of the relations it may read, a table of the
/// file by its alias or its name, where no column of those relations bears it, read as that table's
/// whole row; so is a star of one, alone or an argument: a row of its columns, as PostgreSQL's parser
/// reads a whole-row reference there. A relation laid before the join is none of them.
pub(super) fn whole_rows_in_ons(q: &mut Query, catalog: &Catalog) {
    use sqlparser::ast::{VisitMut, VisitorMut};
    use std::ops::ControlFlow;
    // A table of the file a FROM item reads: the name it goes by, and its columns' names.
    let seen = |f: &TableFactor| -> Option<(String, Vec<String>)> {
        let TableFactor::Table {
            name, alias, args: None, ..
        } = f
        else {
            return None;
        };
        let n = crate::catalog::object_name(name);
        let t = catalog.table_named(&n)?;
        let by = match alias {
            Some(a) => crate::catalog::ident(&a.name),
            None => n.rsplit('.').next().unwrap_or(&n).to_string(),
        };
        Some((by, t.own_columns().iter().map(|c| c.name.clone()).collect()))
    };
    // The row of a relation's columns, by the name it goes by.
    let row_of = |by: &str, columns: &[String]| -> Option<Expr> {
        let items: Vec<String> = columns
            .iter()
            .map(|c| format!("{}.{}", quote(by), quote(c)))
            .collect();
        super::image::parse_expr(&format!("ROW({})", items.join(", "))).ok()
    };
    struct OnRows<'r> {
        visible: &'r [(String, Vec<String>)],
        row_of: &'r dyn Fn(&str, &[String]) -> Option<Expr>,
        // How deep inside a subquery of the ON, whose names are its own.
        depth: usize,
    }
    impl OnRows<'_> {
        fn relation(&self, name: &str) -> Option<&(String, Vec<String>)> {
            self.visible.iter().find(|(by, _)| by == name)
        }
        fn column(&self, name: &str) -> bool {
            self.visible.iter().any(|(_, cs)| cs.iter().any(|c| c == name))
        }
    }
    impl VisitorMut for OnRows<'_> {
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
            if self.depth > 0 {
                return ControlFlow::Continue(());
            }
            let name = match e {
                Expr::Identifier(i) => {
                    let n = crate::catalog::ident(i);
                    (!self.column(&n)).then_some(n)
                }
                Expr::QualifiedWildcard(n, _) => n
                    .0
                    .last()
                    .and_then(|p| p.as_ident())
                    .map(crate::catalog::ident),
                _ => None,
            };
            if let Some((by, columns)) = name.as_deref().and_then(|n| self.relation(n)) {
                if let Some(row) = (self.row_of)(by, columns) {
                    *e = row;
                }
            }
            if let Expr::Function(f) = e {
                if let FunctionArguments::List(l) = &mut f.args {
                    for a in &mut l.args {
                        let FunctionArg::Unnamed(FunctionArgExpr::QualifiedWildcard(n)) = a else {
                            continue;
                        };
                        let last = n.0.last().and_then(|p| p.as_ident()).map(crate::catalog::ident);
                        let found = last.as_deref().and_then(|n| self.relation(n));
                        if let Some(row) = found.and_then(|(by, cs)| (self.row_of)(by, cs)) {
                            *a = FunctionArg::Unnamed(FunctionArgExpr::Expr(row));
                        }
                    }
                }
            }
            ControlFlow::Continue(())
        }
    }
    struct OnSelects<'r> {
        seen: &'r dyn Fn(&TableFactor) -> Option<(String, Vec<String>)>,
        row_of: &'r dyn Fn(&str, &[String]) -> Option<Expr>,
    }
    impl VisitorMut for OnSelects<'_> {
        type Break = ();
        fn pre_visit_query(&mut self, q: &mut Query) -> ControlFlow<()> {
            let SetExpr::Select(s) = q.body.as_mut() else {
                return ControlFlow::Continue(());
            };
            for t in &mut s.from {
                let mut visible: Vec<(String, Vec<String>)> = Vec::new();
                let mut whole = true;
                match (self.seen)(&t.relation) {
                    Some(v) => visible.push(v),
                    None => whole = false,
                }
                for j in &mut t.joins {
                    match (self.seen)(&j.relation) {
                        Some(v) => visible.push(v),
                        None => whole = false,
                    }
                    // Only over tables of the file, whose columns are known by their names.
                    if !whole {
                        continue;
                    }
                    if let Some(on) = on_of(&mut j.join_operator) {
                        let mut rows = OnRows {
                            visible: &visible,
                            row_of: self.row_of,
                            depth: 0,
                        };
                        let _ = on.visit(&mut rows);
                    }
                }
            }
            ControlFlow::Continue(())
        }
    }
    let _ = q.visit(&mut OnSelects {
        seen: &seen,
        row_of: &row_of,
    });
}

/// The ON a join meets its relations by, to write it again, where it has one.
fn on_of(j: &mut JoinOperator) -> Option<&mut Expr> {
    match j {
        JoinOperator::Join(JoinConstraint::On(e))
        | JoinOperator::Inner(JoinConstraint::On(e))
        | JoinOperator::Left(JoinConstraint::On(e))
        | JoinOperator::LeftOuter(JoinConstraint::On(e))
        | JoinOperator::Right(JoinConstraint::On(e))
        | JoinOperator::RightOuter(JoinConstraint::On(e))
        | JoinOperator::FullOuter(JoinConstraint::On(e)) => Some(e),
        _ => None,
    }
}

/// The ON a join meets its relations by, where it has one.
pub(super) fn join_on(j: &JoinOperator) -> Option<&Expr> {
    match j {
        JoinOperator::Join(JoinConstraint::On(e))
        | JoinOperator::Inner(JoinConstraint::On(e))
        | JoinOperator::Left(JoinConstraint::On(e))
        | JoinOperator::LeftOuter(JoinConstraint::On(e))
        | JoinOperator::Right(JoinConstraint::On(e))
        | JoinOperator::RightOuter(JoinConstraint::On(e))
        | JoinOperator::FullOuter(JoinConstraint::On(e)) => Some(e),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::Named;
    use crate::read::pipeline::{MERGED, OUTER};

    #[test]
    fn a_name_after_a_relation_s_name_is_that_relation_s_alone() {
        let n = Named::of("SELECT a.id, b . /* a comment */ v, s.c.w FROM a");
        assert!(n.names(Some("a"), "id"));
        assert!(!n.names(Some("b"), "id"));
        assert!(!n.names(None, "id"));
        assert!(n.names(Some("b"), "v"));
        assert!(!n.names(Some("a"), "v"));
        // A schema's name stands before a relation's.
        assert!(n.names(Some("c"), "w"));
        assert!(!n.names(Some("s"), "w"));
        // Its mark is no part of the name it goes by.
        assert!(n.names(Some(&format!("{MERGED}a")), "id"));
        assert!(n.names(Some(&format!("{OUTER}a")), "id"));
    }

    #[test]
    fn a_name_alone_is_every_relation_s_and_a_label_or_a_qualifier_is_none() {
        let n = Named::of("SELECT id, x AS y, CAST(z AS t), q.r, (u).f, \"as\" FROM a AS d");
        assert!(n.names(Some("a"), "id"));
        assert!(n.names(Some("b"), "id"));
        assert!(n.names(None, "id"));
        assert!(n.names(Some("b"), "x"));
        assert!(!n.names(Some("b"), "y"));
        assert!(!n.names(Some("b"), "d"));
        assert!(!n.names(Some("b"), "t"));
        assert!(!n.names(Some("b"), "q"));
        // What follows anything but a relation's name counts as a name alone.
        assert!(n.names(Some("b"), "f"));
        assert!(n.names(Some("b"), "u"));
        // AS only where it is the keyword.
        assert!(n.names(Some("b"), "as"));
        let n = Named::of("SELECT \"as\" y");
        assert!(n.names(Some("b"), "y"));
    }

    #[test]
    fn a_name_is_folded_where_it_is_bare_and_kept_where_it_is_quoted() {
        let n = Named::of("SELECT A.ID, \"B\".\"V\", c.\"W\", D FROM t");
        assert!(n.names(Some("a"), "id"));
        assert!(!n.names(Some("A"), "id"));
        assert!(n.names(Some("B"), "V"));
        assert!(!n.names(Some("b"), "V"));
        assert!(!n.names(Some("B"), "v"));
        assert!(n.names(Some("c"), "W"));
        assert!(!n.names(Some("c"), "w"));
        assert!(n.names(Some("x"), "d"));
        assert!(!n.names(Some("x"), "D"));
    }

    #[test]
    fn a_star_after_a_relation_s_name_is_every_column_of_it_and_any_other_star_none() {
        let n = Named::of("SELECT a.*, count(*), 2 * x.y FROM t");
        assert!(n.names(Some("a"), "anything"));
        assert!(!n.names(Some("b"), "anything"));
        assert!(!n.names(None, "anything"));
    }

    #[test]
    fn a_text_the_tokenizer_does_not_read_may_mean_any_column() {
        let n = Named::of("SELECT 'open");
        assert!(n.names(Some("a"), "id"));
        assert!(n.names(None, "id"));
    }
}
/// `q` with the derived tables 18.6 pulls up taken up, where it holds one.
pub(super) fn pulled_up(catalog: &Catalog, q: &Query) -> Option<Query> {
    let mut up = q.clone();
    pulled::up(&mut up, catalog, &[]);
    (up != *q).then_some(up)
}

/// The name a function in FROM is called by: a form PostgreSQL reads there as a function
/// (`image::VALUED`) by the name its FigureColname gives it.
fn called_name(f: &sqlparser::ast::Function) -> String {
    super::image::valued_of(f).map_or_else(|| pipeline::function_name(f), pipeline::default_name)
}
