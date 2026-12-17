//! A write's round. The rows a statement inserts, deletes or replaces are routed on the table's order
//! and on every index that holds their columns, each to the block its places name. A row deleted is
//! marked dead in its block's page map; a row inserted is written into each column's last page of its
//! block, the page written afresh; a block whose last page has no room left is rewritten in order,
//! its dead rows dropped, and cut again. Every page changed is written to a fresh page, the directory
//! up to its top, and the commit is the root.

use super::fill;
use super::fired::{self, Event, Timing};
use super::foreign::Touched;
use super::statement::{self, Datum, Fill, Row, Source, Statement};
use super::{Snail, Wasted};
use crate::catalog::{assignable, Catalog, ColumnType, Level, Order, Table};
use crate::cut::ROW_GROUP_ROWS;
use crate::directory::{
    build_from, decode_page, decode_top, encode_page, encode_top, map_child, maps_held, pack,
    read_map, Entry, Head, MapPages, PageEntry, PageMap, MAP_HEAD,
};
use crate::encode::{decode_leaf, tail_pages};
use crate::file::{
    decode_free, decode_runs, encode_free, encode_runs, Extent, Place, Root, Run, Spent, Writer,
    REUSED_KEPT, STAGED,
};
use crate::lock;

/// What a transaction answers once one of its statements failed, until it ends, as PostgreSQL does.
pub(super) const ABORTED: &str =
    "current transaction is aborted, commands ignored until end of transaction block";
use crate::places::{byte_key, key, month_of, null_key, KeyValue};
use crate::values::Values;
use crate::write::{empty_head, head_of, laid_out, leaf_descriptors, write_block, Laid, Rows};
use crate::error::NOT_ASSIGNED;
use crate::{Error, Result};
use arrow::array::{
    Array, BinaryArray, BooleanArray, FixedSizeBinaryArray, Int16Array, Int32Array, Int64Array,
    RecordBatch, StringArray, TimestampMicrosecondArray,
};
use parquet::data_type::ByteArray;
use std::collections::{BTreeMap, HashMap};

mod keyed;
mod unapplied;

use unapplied::{Returns, Unapplied};

/// What a statement did.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct Done {
    pub statement: &'static str,
    /// The rows it inserted, updated or deleted.
    pub rows: u64,
    /// The generation the file stood at when it ended: a statement outside a transaction commits.
    pub generation: u64,
    pub pages_read: u64,
    /// The pages written, the root among them where the statement committed.
    pub pages_written: u64,
    /// The blocks rewritten in order.
    pub rewritten: u64,
    /// The blocks its commit pruned: those reads outside a transaction found wasted since the
    /// writer's last commit that wrote.
    pub blocks_pruned: u64,
    /// The orders it wrote: those holding a column it changed.
    pub orders: u64,
    /// Of the pages written, those written into pages freed before.
    pub pages_reused: u64,
    /// A question's answer.
    pub answer: Option<RecordBatch>,
    /// The bytes COPY … TO STDOUT wrote.
    pub copied: Option<Vec<u8>>,
    /// What it said beside its answer, each a line as PostgreSQL's client prints its WARNING or
    /// NOTICE.
    pub notices: Vec<String>,
    /// The pages it read and wrote of the session's TEMP file, a kind of their own, never among
    /// the file's above.
    pub local_pages_read: u64,
    pub local_pages_written: u64,
}

/// How a writer takes a block's lock: waiting while another writer has it, as long as it takes,
/// unless the writers waiting make a ring; or at once or not at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Waiting {
    Wait,
    Try,
}

/// How a block's rows are written: its effects on it as it stands; the block rewritten in order;
/// its effects on the version a transaction of one snapshot reads, which only that transaction reads;
/// a block that version holds, as its commit names it, rewritten only where its cut asks it; or
/// only whether its effects share a unique order's key, nothing written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Writing {
    Effects,
    Rewritten,
    Beside,
    Settled,
    Keys,
}

/// One row's change on a table.
#[derive(Clone)]
pub(super) enum Change {
    Insert(Row),
    Delete(Row),
    Replace(Row, Row),
}

/// A write inside WITH's changes to one table, held unapplied, with the blocks its finder found
/// their rows in, and whether it had a finder.
pub(super) type Held = (usize, Unapplied, bool);

/// One row's change on one order: its key there, the values the order holds, for a row replaced, the
/// key of the row that replaced it, and whether it lands a key in its block: a row inserted, or one
/// written by an UPDATE not in place; and the place of its change among the statement's.
pub(super) struct Effect {
    pub(super) key: Vec<KeyValue>,
    pub(super) values: Vec<Datum>,
    pub(super) delete: bool,
    pub(super) chain: Option<Vec<KeyValue>>,
    pub(super) lands: bool,
    pub(super) made: usize,
}

/// A block a transaction began from, by its first key and its page map then, and the entries that
/// stand for it now, their pages staged.
#[derive(Clone)]
pub(super) struct Rebased {
    first: Vec<KeyValue>,
    child: Extent,
    entries: Vec<Entry>,
    /// For an order that held no row, the head its first rows gave it.
    head: Option<Head>,
}

impl Rebased {
    /// A block a transaction began from, by its first key and its page map then, with the entries
    /// that stand for it now.
    pub(super) fn new(first: Vec<KeyValue>, child: Extent, entries: Vec<Entry>) -> Rebased {
        Rebased {
            first,
            child,
            entries,
            head: None,
        }
    }

    /// The block's first key as it began from it.
    pub(super) fn first_key(&self) -> &[KeyValue] {
        &self.first
    }

    /// The entries that stand for it now.
    pub(super) fn staged_entries(&self) -> &[Entry] {
        &self.entries
    }
}

/// The file as a write began: the root it read and what a transaction of one snapshot had changed.
pub(super) type Began = (Root, BTreeMap<String, super::beside::OwnRows>);

/// What a statement under way had staged when it began, the root it read with its writes in place,
/// what a transaction of one snapshot had changed (which its commit writes) and the tables changed
/// without being named, and what its foreign keys had recorded.
pub(super) struct Mark {
    root: Root,
    own: BTreeMap<String, super::beside::OwnRows>,
    first_bytes: BTreeMap<u64, u64>,
    unnamed: std::collections::BTreeSet<usize>,
    rebased: BTreeMap<(usize, usize), Vec<Rebased>>,
    staged: u64,
    touched: Touched,
    pending: Touched,
    modes: BTreeMap<(usize, usize), bool>,
}

/// The most times a statement's calls of the sequence functions are replayed before it is refused:
/// a run answered from its script makes the same calls unless another writer moved a sequence its
/// course turns on.
const REPLAYS: usize = 16;

/// What a statement that calls the sequence functions carries from one run to the next: what the
/// session held of them as it began, where each sequence stands, and the calls its replays made,
/// each with what it came to.
pub(super) struct Runs {
    start: super::sequences::Drawn,
    /// The values the session held when the statement began.
    held: std::collections::HashMap<String, std::collections::VecDeque<i64>>,
    stands: std::collections::HashMap<String, (i64, bool)>,
    script: Vec<(super::sequences::Op, super::sequences::Outcome)>,
    replays: usize,
}

/// The catalog a statement or a transaction declared: the catalog as committed it declared on, its
/// DDL now, its own statements, and the orders it made, each empty until rows come.
#[derive(Clone)]
pub(super) struct Declared {
    from: (Extent, u64),
    ddl: String,
    /// Its own statements, each as `fold::folded` left it, in their order: what it declares again
    /// on the catalog as committed, where another writer's commit moves it.
    own: String,
    made: Vec<(String, String)>,
    /// The sequences it made or restarted, which stand where the DDL leaves them.
    resets: Vec<String>,
    /// Where each of those it handed values out of since stands, as its commit writes it.
    restarted: Vec<crate::file::SequenceState>,
    /// The sequences an ALTER SEQUENCE of it gave an option that sets their `log_cnt` to 0, which
    /// no fetch has moved since: each stands there until one does, and its commit writes it so.
    relogged: Vec<String>,
    /// The orders a DROP of it took out, by table and name, which its commit lets go: of a table
    /// dropped, or an index a drop took with it.
    taken_out: Vec<(String, String)>,
    /// The relations it made, by name, which no other writer names until it commits: their locks
    /// are no other's to meet.
    relations: Vec<String>,
    /// The schemas it made, by name, as no other writer names them until it commits.
    schemas: Vec<String>,
    /// The types, domains and functions it made, as no other writer names them until it commits.
    objects: Vec<crate::oids::Object>,
    /// The OIDs each of its own statements took from the counter every writer of the file shares,
    /// which it keeps wherever it is declared again: in a transaction block, as each was declared.
    given: Vec<Took>,
    /// The orders it renamed, each by its table and name in the root it began on and as it now
    /// stands, which its commit carries under the new.
    moved: Vec<((String, String), (String, String))>,
    /// The tables it laid out again over the rows they held, each with its orders as the newest
    /// root named them then: its commit lays them out over no other rows.
    relaid: Vec<(String, Vec<(String, String, Extent)>)>,
    /// The sequences it renamed that the root it began on holds, each by its name there and as it
    /// now stands: their draws move them there under the old, and its commit carries them under
    /// the new.
    renamed_sequences: Vec<(String, String)>,
}

/// The values the session holds of each sequence in `moved` held under its other name.
pub(super) fn held_as(
    handed: &mut std::collections::HashMap<String, std::collections::VecDeque<i64>>,
    moved: Vec<(String, String)>,
) {
    let taken: Vec<_> = moved
        .into_iter()
        .filter_map(|(from, to)| handed.remove(&from).map(|h| (to, h)))
        .collect();
    handed.extend(taken);
}

/// The OIDs one of a transaction's own statements took from the file's counter: its place among
/// them, the first, and how many.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Took {
    pub(super) place: usize,
    pub(super) first: u32,
    pub(super) n: u32,
}

impl Declared {
    /// The sequences a transaction renamed that the session holds values of under another name
    /// than where it stood at a savepoint (`at`), or before it began: each by its name now and its
    /// name there.
    pub(super) fn renamed_back(now: Option<&Declared>, at: Option<&Declared>) -> Vec<(String, String)> {
        let named = |d: Option<&Declared>, root: &str| {
            d.and_then(|d| d.renamed_sequences.iter().find(|(r, _)| r == root))
                .map_or(root.to_string(), |(_, n)| n.clone())
        };
        let mut roots: Vec<&String> = Vec::new();
        for d in now.iter().chain(at.iter()) {
            for (r, _) in &d.renamed_sequences {
                if !roots.contains(&r) {
                    roots.push(r);
                }
            }
        }
        roots
            .into_iter()
            .map(|r| (named(now, r), named(at, r)))
            .filter(|(n, a)| n != a)
            .collect()
    }

    /// What a transaction declared as it stood at a savepoint (`at`), each sequence it had already
    /// restarted or written afresh there standing where it stands `now`, as PostgreSQL's draws on
    /// a relfilenode outlive ROLLBACK TO; with the sequences restarted or written afresh since,
    /// whose values the session holds are let go.
    pub(super) fn back_to(
        now: Option<&Declared>,
        mut at: Option<Declared>,
    ) -> (Option<Declared>, Vec<String>) {
        let Some(now) = now else {
            return (at, Vec::new());
        };
        let mut let_go = Vec::new();
        for r in &now.resets {
            match at.as_mut().filter(|a| a.resets.contains(r)) {
                Some(a) => {
                    a.restarted.retain(|x| x.0 != *r);
                    a.restarted.extend(now.restarted.iter().filter(|x| x.0 == *r).cloned());
                }
                None => let_go.push(r.clone()),
            }
        }
        (at, let_go)
    }

    /// An order of the root it began on by the table and name it now stands under.
    fn moved_to(&self, table: String, order: String) -> (String, String) {
        match self.moved.iter().find(|(from, _)| from.0 == table && from.1 == order) {
            Some((_, to)) => to.clone(),
            None => (table, order),
        }
    }

    /// Whether it made the relation of that name.
    pub(super) fn made_relation(&self, name: &str) -> bool {
        self.relations.iter().any(|r| r == name)
    }

    /// Whether it made the schema of that name.
    pub(super) fn made_schema(&self, name: &str) -> bool {
        self.schemas.iter().any(|s| s == name)
    }

    /// Whether it made the type, domain or function.
    pub(super) fn made_object(&self, o: &crate::oids::Object) -> bool {
        self.objects.contains(o)
    }

    /// The catalog as committed it declared on.
    pub(super) fn from(&self) -> (Extent, u64) {
        self.from
    }

    /// Its own statements, in their order.
    pub(super) fn own(&self) -> &str {
        &self.own
    }

    /// The OIDs its own statements took from the file's counter.
    pub(super) fn given(&self) -> &[Took] {
        &self.given
    }

    /// The orders it made, by table and name.
    pub(super) fn made(&self) -> &[(String, String)] {
        &self.made
    }

    /// The orders a DROP of it took out, by table and name.
    pub(super) fn taken_out(&self) -> &[(String, String)] {
        &self.taken_out
    }
}

/// A directory page read on the way down, and the pages under it read too.
pub(super) struct Node {
    pub(super) entries: Vec<Entry>,
    pub(super) height: u32,
    pub(super) kids: BTreeMap<usize, Node>,
    /// The page it was read from; none at the top.
    pub(super) at: Extent,
}

/// A statement's first word, in capitals.
fn first_word(sql: &str) -> String {
    sql.trim_start()
        .split(|c: char| !c.is_ascii_alphabetic())
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase()
}

/// Whether a statement is a question by its first word, which its round answers.
fn asks(sql: &str) -> bool {
    matches!(first_word(sql).as_str(), "SELECT" | "VALUES" | "TABLE")
}

/// Whether a statement may name a relation, as a transaction's end, its savepoints and the
/// session's settings do not.
fn names_relations(sql: &str) -> bool {
    let first = first_word(sql);
    !matches!(
        first.as_str(),
        "BEGIN"
            | "START"
            | "COMMIT"
            | "END"
            | "ROLLBACK"
            | "ABORT"
            | "SAVEPOINT"
            | "RELEASE"
            | "SET"
            | "RESET"
            | "SHOW"
    )
}

/// The objects `after` holds that `before` does not whose rows take a key of the catalog's unique
/// indexes (a schema, a relation, a type or an array, a function), in the order PostgreSQL writes
/// their rows: as the DDL made them, a relation's row type and its array before its pg_class row.
pub(super) fn names_made(before: &Catalog, after: &Catalog) -> Vec<crate::oids::Object> {
    use crate::oids::Object as O;
    let made: Vec<&O> = after
        .oids
        .each()
        .map(|(_, o)| o)
        .filter(|o| matches!(o, O::Namespace(_) | O::Class(_) | O::Type(_) | O::Array(_) | O::Proc(..)))
        .filter(|o| before.oids.of(o).is_none())
        .collect();
    let mut out: Vec<O> = Vec::new();
    for o in &made {
        if let O::Class(n) = o {
            for t in [O::Type(n.clone()), O::Array(n.clone())] {
                if made.contains(&&t) && !out.contains(&t) {
                    out.push(t);
                }
            }
        }
        if !out.contains(o) {
            out.push((*o).clone());
        }
    }
    out
}

/// The entry, among an ordered page's, whose rows a key belongs with: the last whose first key is at
/// most the key, or the first.
pub(super) fn pick(entries: &[Entry], key: &[KeyValue]) -> usize {
    entries
        .partition_point(|e| e.first.as_slice() <= key)
        .saturating_sub(1)
}

fn datum_at(v: &Values, i: usize) -> Datum {
    match v {
        Values::Int(x) => x[i].map_or(Datum::Null, Datum::Int),
        Values::Wide(x) => x[i].map_or(Datum::Null, Datum::Wide),
        Values::Float4(x) => x[i].map_or(Datum::Null, Datum::Float4),
        Values::Float8(x) => x[i].map_or(Datum::Null, Datum::Float8),
        Values::Composed(x) => x[i].clone().map_or(Datum::Null, Datum::Compound),
        Values::Interval(x) => x[i].map_or(Datum::Null, Datum::Interval),
        _ => v
            .text(i)
            .map_or(Datum::Null, |s| Datum::Text(s.to_string())),
    }
}

/// A value of a column of type `ty`: bytea's bytes and a bit string's key as they are, any other as
/// `datum_at` reads it.
pub(super) fn datum_typed(v: &Values, i: usize, ty: ColumnType) -> Datum {
    match ty {
        ty if ty.held_as_bytes() => v
            .text_value(i)
            .map_or(Datum::Null, |b| Datum::Bytes(b.data().to_vec())),
        _ => datum_at(v, i),
    }
}

/// A value's key on a level of `column`, from the value: a number's, a string's or bytes'; a
/// string's under a library collation, by `collator`'s key.
pub(super) fn level_key(
    column: &crate::catalog::Column,
    collator: Option<&crate::collations::Collator>,
    level: Level,
    d: &Datum,
    null: KeyValue,
) -> KeyValue {
    let ty = column.ty;
    match d {
        // An infinite instant's month is NULL, as PostgreSQL's extract gives it.
        Datum::Int(v) => match level {
            Level::MonthUtc(_) if month_of(*v).is_none() => null,
            level => key(level, *v),
        },
        Datum::Interval(v) => KeyValue::Wide(v.total()),
        Datum::Text(t) => crate::places::column_byte_key(
            column,
            &crate::strings::column_key(ty, collator, t.as_bytes()),
        ),
        Datum::Bytes(b) => match crate::plane::on_plane(ty) {
            true => KeyValue::Wide(crate::plane::key_of_bytes(ty, b).unwrap_or(i128::MAX)),
            false => byte_key(ty, b),
        },
        Datum::Wide(k) => KeyValue::Wide(*k),
        Datum::Float4(b) => key(level, crate::scalars::float4_key(*b)),
        Datum::Float8(b) => key(level, crate::scalars::float8_key(*b)),
        // A composed value by its key, written as text that sorts as the key does.
        Datum::Compound(c) => KeyValue::Text(c.hex.clone()),
        Datum::Null => null,
    }
}

pub(super) fn push(v: &mut Values, d: &Datum) {
    match (v, d) {
        (Values::Int(x), Datum::Int(n)) => x.push(Some(*n)),
        (Values::Int(x), Datum::Null) => x.push(None),
        (Values::Text(x), Datum::Text(s)) => x.push(Some(s.clone())),
        (Values::Text(x), Datum::Null) => x.push(None),
        (Values::Utf8(x), Datum::Bytes(b)) => x.push(Some(ByteArray::from(b.clone()))),
        (Values::Utf8(x), Datum::Null) => x.push(None),
        (Values::Wide(x), Datum::Wide(k)) => x.push(Some(*k)),
        (Values::Wide(x), Datum::Null) => x.push(None),
        (Values::Float4(x), Datum::Float4(b)) => x.push(Some(*b)),
        (Values::Float4(x), Datum::Null) => x.push(None),
        (Values::Float8(x), Datum::Float8(b)) => x.push(Some(*b)),
        (Values::Float8(x), Datum::Null) => x.push(None),
        (Values::Composed(x), Datum::Compound(c)) => x.push(Some(c.clone())),
        (Values::Composed(x), Datum::Null) => x.push(None),
        (Values::Interval(x), Datum::Interval(i)) => x.push(Some(*i)),
        (Values::Interval(x), Datum::Null) => x.push(None),
        _ => panic!("a value pushed onto a column of another kind"),
    }
}

/// A value of a table's column as each of the leaves it is held as holds it: the value itself
/// where the column is one leaf.
fn leaf_datums(table: &Table, column: usize, d: &Datum) -> Vec<Datum> {
    let ty = table.columns[column].ty;
    if !table.is_group(column) {
        return vec![d.clone()];
    }
    // A composed value whole, for each of its leaves, each striped from it where it is written; a
    // path, a polygon or a snapshot too.
    if ty.tree().is_some() {
        return vec![d.clone(); ty.leaf_count()];
    }
    let mut v = Values::new(ty);
    push(&mut v, d);
    v.into_leaves(ty)
        .iter()
        .zip(ty.leaves())
        .map(|(l, leaf)| datum_typed(l, 0, leaf.ty))
        .collect()
}

/// The columns of a table's first unique order of plain NOT NULL columns, which know its rows;
/// none where it has no such order.
fn unique_key(table: &Table) -> Option<Vec<usize>> {
    table.orders.iter().filter(|o| o.unique).find_map(|o| {
        o.levels
            .iter()
            .map(|l| match l {
                Level::Column(c) if table.columns[*c].not_null => Some(*c),
                _ => None,
            })
            .collect::<Option<Vec<usize>>>()
    })
}

/// A row's key among the rows a statement's writes changed: its columns on the table's first unique
/// order of plain NOT NULL columns, or else every column.
fn changed_key(table: &Table, row: &Row) -> Vec<Datum> {
    match unique_key(table) {
        Some(columns) => columns.iter().map(|&c| row[c].clone()).collect(),
        None => row.clone(),
    }
}

/// An UPDATE's or a DELETE's finder's answer as it first found it, kept while the statement may
/// run again: run again, the rows of the keys `changed` names are read again on the newest root by
/// their keys, the rest kept as found.
pub(super) struct FoundAnswer {
    table: usize,
    batch: Option<RecordBatch>,
    changed: Option<std::collections::HashSet<Vec<Datum>>>,
    /// Where the statement's staged pages began: read again in place only while it has staged none.
    staged: u64,
    /// The newest root it was read again on in place, the first generation held beside it.
    renewed: Option<(Root, Option<std::fs::File>)>,
    /// The newest root it reads again on, where a commit met it.
    newest: Option<Root>,
    /// The root it first found its rows on, where a commit met it.
    first: Option<Root>,
    /// The rows read again that the commit changed.
    again: Option<ReadAgain>,
    /// Whether the statement draws from a sequence.
    draws: bool,
}

/// The rows a commit changed of those a statement read again after it: their keys, their versions
/// as first found in the order found, and the newest root. A call of the file's VOLATILE functions
/// reads the newest root for those rows alone, and a statement that draws draws for their first
/// versions too.
#[derive(Clone)]
pub(super) struct ReadAgain {
    keys: std::collections::HashSet<Vec<Datum>>,
    firsts: Vec<(Vec<Datum>, Row)>,
    newest: Root,
    first: Root,
}

/// Whether a statement's finder's answer may be kept as it first found it: an UPDATE or a DELETE
/// of one table, through a view or not, its RETURNING beside it, whose table's order is unique on
/// columns NOT NULL, so that a key lies in one block, which calls no body of the file's that writes.
fn keeps_its_answer(catalog: &Catalog, st: &Statement, text: &str) -> Option<usize> {
    let st = match st {
        Statement::Returning { write, .. } => write.as_ref(),
        st => st,
    };
    let st = match st {
        Statement::Checked { write, .. } => write.as_ref(),
        st => st,
    };
    let (Statement::Update { table, .. }
    | Statement::Set { table, .. }
    | Statement::Delete { table, .. }) = st
    else {
        return None;
    };
    let t = &catalog.tables[*table];
    let ordered = t.orders.iter().find(|o| o.table_order)?;
    let keyed = ordered.unique
        && ordered
            .levels
            .iter()
            .all(|l| matches!(l, Level::Column(c) if t.columns[*c].not_null));
    if !keyed || unique_key(t).is_none() || catalog.hierarchy.partitioned(&t.name).is_some() {
        return None;
    }
    // An UPDATE that may change a key, whose rows' locks are each decided as the row is written,
    // names none before it writes them.
    let set: Vec<usize> = match st {
        Statement::Update { sets, .. } => sets.iter().map(|(c, _)| *c).collect(),
        Statement::Set { sets, .. } => sets.iter().map(|(c, _)| *c).collect(),
        _ => Vec::new(),
    };
    if !set.is_empty()
        && super::locking::update_lock_fixed(catalog, t, &set).is_none()
        && super::locking::sets_a_key(t, &set)
    {
        return None;
    }
    // A table under another is written by ONLY, which the parse for its calls reads without.
    let parsed = super::image::parse_sql(text)
        .or_else(|_| super::image::parse_sql(&text.replacen(" ONLY ", " ", 1)))
        .ok()?;
    let written = parsed.iter().map(super::image::written).collect::<Vec<_>>().join("; ");
    (!super::own::calls_volatile(catalog, &parsed)
        || !super::own::writing::calls_writing(catalog, &written))
    .then_some(*table)
}

/// Whether a finder's question reads its table alone: a FROM's or USING's relations beside it meet
/// a row more than once, which only the ctid tells apart.
fn reads_its_table_alone(find: &str) -> bool {
    use sqlparser::ast::{SetExpr, Statement as Sql};
    match super::image::parse_sql(find).as_deref() {
        Ok([Sql::Query(q)]) => {
            matches!(q.body.as_ref(), SetExpr::Select(s) if s.from.len() == 1 && s.from[0].joins.is_empty())
        }
        _ => false,
    }
}

/// A finder's question kept to the rows of `keys`, by its table's unique key: each key's condition
/// an arm of an OR held balanced, so that the statement does not grow a level a key.
fn narrowed(t: &Table, find: &str, keys: &std::collections::HashSet<Vec<Datum>>) -> Result<String> {
    use sqlparser::ast::{BinaryOperator, Expr, SetExpr, Statement as Sql};
    let columns = unique_key(t).ok_or_else(|| Error::new(format!("{}: no unique key", t.name)))?;
    let (_, by) = finder_relation(find)?;
    let quoted = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    let one = |k: &Vec<Datum>| {
        columns
            .iter()
            .zip(k)
            .map(|(&c, d)| {
                let col = &t.columns[c];
                format!(
                    "{}.{} = {}",
                    quoted(&by),
                    quoted(&col.name),
                    super::foreign::literal(d, col.ty)
                )
            })
            .collect::<Vec<_>>()
            .join(" AND ")
    };
    let arms = keys.iter().map(|k| format!("({})", one(k))).collect::<Vec<_>>();
    let condition = super::image::parse_expr(&either(&arms))?;
    let mut parsed = super::image::parse_sql(find)?;
    let [Sql::Query(q)] = parsed.as_mut_slice() else {
        return Err(Error::new("an UPDATE names a table"));
    };
    let SetExpr::Select(s) = q.body.as_mut() else {
        return Err(Error::new("an UPDATE names a table"));
    };
    s.selection = Some(match s.selection.take() {
        Some(w) => Expr::BinaryOp {
            left: Box::new(Expr::Nested(Box::new(w))),
            op: BinaryOperator::And,
            right: Box::new(Expr::Nested(Box::new(condition))),
        },
        None => condition,
    });
    Ok(parsed[0].to_string())
}

/// Arms joined by OR, held balanced: each half in parentheses of its own.
fn either(arms: &[String]) -> String {
    match arms {
        [] => String::new(),
        [one] => one.clone(),
        _ => {
            let (a, b) = arms.split_at(arms.len() / 2);
            format!("({} OR {})", either(a), either(b))
        }
    }
}

/// A finder's answer as first found, each row of a key in `changed` replaced in its place by the
/// rows `again` holds of that key.
fn merged(
    t: &Table,
    first: &RecordBatch,
    again: Option<&RecordBatch>,
    changed: &std::collections::HashSet<Vec<Datum>>,
) -> Result<RecordBatch> {
    let arrow_error = |e: arrow::error::ArrowError| Error::new(e.to_string());
    let firsts = found_rows(t, &stored_of(t, first)?)?;
    let n = first.num_rows() as u32;
    let mut of_key: HashMap<Vec<Datum>, Vec<u32>> = HashMap::new();
    let all = match again.filter(|a| a.num_rows() > 0) {
        Some(a) => {
            for (i, r) in found_rows(t, &stored_of(t, a)?)?.iter().enumerate() {
                of_key.entry(changed_key(t, r)).or_default().push(n + i as u32);
            }
            arrow::compute::concat_batches(&first.schema(), [first, a]).map_err(arrow_error)?
        }
        None => first.clone(),
    };
    let mut taken = Vec::with_capacity(firsts.len());
    for (i, r) in firsts.iter().enumerate() {
        let k = changed_key(t, r);
        match changed.contains(&k) {
            false => taken.push(i as u32),
            true => taken.extend(of_key.remove(&k).unwrap_or_default()),
        }
    }
    arrow::compute::take_record_batch(&all, &arrow::array::UInt32Array::from(taken))
        .map_err(arrow_error)
}

/// A row's key on an order of `table`.
pub(super) fn key_of(table: &Table, order: &Order, row: &Row) -> Result<Vec<KeyValue>> {
    order
        .levels
        .iter()
        .enumerate()
        .map(|(li, &l)| {
            let column = &table.columns[l.column()];
            Ok(level_key(
                column,
                column.orderer()?,
                l,
                &row[l.column()],
                null_key(order, li),
            ))
        })
        .collect()
}

/// The type each column a question returns takes before any row is read, as PostgreSQL types it: a
/// column's from its table, an expression's as the pipeline types it; none where it is not known.
pub(super) fn stated_types(catalog: &Catalog, question: &str) -> Vec<Option<ColumnType>> {
    use sqlparser::ast::{SelectItem, SetExpr, Statement as Sql};
    let Ok(parsed) = super::image::parse_sql(question) else {
        return Vec::new();
    };
    let [Sql::Query(q)] = parsed.as_slice() else {
        return Vec::new();
    };
    let SetExpr::Select(s) = q.body.as_ref() else {
        return Vec::new();
    };
    let columns = from_columns(catalog, s);
    let mut typing = super::typed::Typing {
        columns: &columns,
        release: catalog.release,
        types: Default::default(),
    };
    s.projection
        .iter()
        .flat_map(|p| match p {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                vec![typing.type_of(e).ok().flatten()]
            }
            // A star, each column of the relations it names.
            SelectItem::Wildcard(_) => columns.iter().map(|c| c.2).collect(),
            SelectItem::QualifiedWildcard(k, _) => {
                let named = starred(k);
                columns
                    .iter()
                    .filter(|c| c.0.as_ref().is_some_and(|q| *q == named))
                    .map(|c| c.2)
                    .collect()
            }
            _ => vec![None],
        })
        .collect()
}

/// The name of the relation a qualified star names, as its columns are qualified.
fn starred(k: &sqlparser::ast::SelectItemQualifiedWildcardKind) -> String {
    let named = match k {
        sqlparser::ast::SelectItemQualifiedWildcardKind::ObjectName(o) => {
            crate::catalog::object_name(o)
        }
        other => other.to_string(),
    };
    named.rsplit('.').next().unwrap_or(&named).to_string()
}

/// The columns a SELECT's FROM gives, each by the name of its relation and its own, of the type its
/// table or its derived table's question states.
fn from_columns(catalog: &Catalog, s: &sqlparser::ast::Select) -> Vec<super::typed::TypedColumn> {
    use sqlparser::ast::{SelectItem, SetExpr, TableFactor};
    let mut columns: Vec<super::typed::TypedColumn> = Vec::new();
    for item in &s.from {
        for f in std::iter::once(&item.relation).chain(item.joins.iter().map(|j| &j.relation)) {
            // A derived table's columns as its own question states them, each by the name it
            // returns it under or its alias gives it.
            if let TableFactor::Derived {
                subquery,
                alias: Some(a),
                ..
            } = f
            {
                let SetExpr::Select(inner) = subquery.body.as_ref() else {
                    continue;
                };
                let within = from_columns(catalog, inner);
                let names: Option<Vec<String>> = inner
                    .projection
                    .iter()
                    .map(|p| match p {
                        SelectItem::UnnamedExpr(e) => Some(vec![super::pipeline::default_name(e)]),
                        SelectItem::ExprWithAlias { alias, .. } => {
                            Some(vec![crate::catalog::ident(alias)])
                        }
                        SelectItem::Wildcard(_) => Some(within.iter().map(|c| c.1.clone()).collect()),
                        SelectItem::QualifiedWildcard(k, _) => {
                            let named = starred(k);
                            Some(
                                within
                                    .iter()
                                    .filter(|c| c.0.as_ref().is_some_and(|q| *q == named))
                                    .map(|c| c.1.clone())
                                    .collect(),
                            )
                        }
                        _ => None,
                    })
                    .collect::<Option<Vec<Vec<String>>>>()
                    .map(|n| n.concat());
                let types = stated_types(catalog, &super::image::written(subquery));
                let Some(names) = names.filter(|n| n.len() == types.len()) else {
                    continue;
                };
                let by = crate::catalog::ident(&a.name);
                for (k, (n, ty)) in names.into_iter().zip(types).enumerate() {
                    let n = a.columns.get(k).map_or(n, |c| crate::catalog::ident(&c.name));
                    columns.push((Some(by.clone()), n, ty));
                }
                continue;
            }
            // A function's one column, of the type its call is, by the name its alias gives it.
            if let TableFactor::Table {
                name,
                alias,
                args: Some(a),
                with_ordinality: false,
                ..
            } = f
            {
                if alias.as_ref().is_some_and(|a| a.columns.len() > 1) {
                    continue;
                }
                let call = super::relations::called_with(name, a.args.clone());
                let ty = super::typed::Typing {
                    columns: &columns,
                    release: catalog.release,
                    types: Default::default(),
                }
                .type_of(&call)
                .ok()
                .flatten()
                .map(super::typed::unmodified);
                if matches!(ty, Some(ColumnType::Composed(_))) {
                    continue;
                }
                let n = crate::catalog::object_name(name);
                let bare = n.rsplit('.').next().unwrap_or(&n).to_string();
                let by = alias.as_ref().map_or(bare, |a| crate::catalog::ident(&a.name));
                let column = alias
                    .as_ref()
                    .and_then(|a| a.columns.first())
                    .map_or(by.clone(), |c| crate::catalog::ident(&c.name));
                columns.push((Some(by), column, ty));
                continue;
            }
            let TableFactor::Table { name, alias, .. } = f else {
                continue;
            };
            let n = crate::catalog::object_name(name);
            let Some(t) = catalog.table(&n) else {
                continue;
            };
            let q = alias
                .as_ref()
                .map(|a| crate::catalog::ident(&a.name))
                .unwrap_or_else(|| n.rsplit('.').next().unwrap_or(&n).to_string());
            for c in &t.columns {
                columns.push((Some(q.clone()), c.name.clone(), Some(c.ty)));
            }
        }
    }
    columns
}

/// The rows of an answer whose columns are the table's, in its order.
pub(super) fn rows_of(batch: &RecordBatch) -> Result<Vec<Row>> {
    let mut rows = vec![Vec::with_capacity(batch.num_columns()); batch.num_rows()];
    let schema = batch.schema();
    for (a, field) in batch.columns().iter().zip(schema.fields()) {
        let any = a.as_any();
        let scalar = crate::scalars::field_scalar(field);
        let bits = crate::strings::field_string(field).filter(|t| t.is_bits());
        // A geometric value, an aclitem or a snapshot, its leaves made into the value a row holds.
        let group = crate::strings::field_string(field).filter(|t| t.is_group() && !t.is_bits());
        let composed = crate::composed::field_composed(field);
        for (r, row) in rows.iter_mut().enumerate() {
            row.push(if a.is_null(r) {
                Datum::Null
            } else if let Some(ColumnType::Interval { .. }) = scalar {
                Datum::Interval(
                    crate::scalars::interval_at(a.as_ref(), r).ok_or_else(|| {
                        Error::new(format!("{} is not an interval", field.name()))
                    })?,
                )
            } else if let Some(ty) = bits {
                Datum::Bytes(crate::strings::bits_key_at(ty, a.as_ref(), r).unwrap())
            } else if let Some(ty) = group {
                crate::composed::group_at(ty, a.as_ref(), r)
                    .ok_or_else(|| Error::new(format!("{} is not of its type", field.name())))?
            } else if let Some(ty) = composed {
                let c = crate::composed::compound_at(ty, a.as_ref(), r)
                    .ok_or_else(|| Error::new(format!("{} is not of its type", field.name())))?;
                match &c.item {
                    // An enum, as its rank.
                    crate::composed::Item::Scalar(d) => d.clone(),
                    _ => Datum::Compound(c),
                }
            } else if let Some(ty) = scalar {
                Datum::Int(
                    crate::scalars::scalar_key_at(ty, a.as_ref(), r).ok_or_else(|| {
                        Error::new(format!("{} is not of its type", field.name()))
                    })?,
                )
            } else if let Some(x) = any.downcast_ref::<BooleanArray>() {
                Datum::Int(x.value(r) as i64)
            } else if let Some(x) = any.downcast_ref::<Int16Array>() {
                Datum::Int(x.value(r) as i64)
            } else if let Some(x) = any.downcast_ref::<Int32Array>() {
                Datum::Int(x.value(r) as i64)
            } else if let Some(x) = any.downcast_ref::<Int64Array>() {
                Datum::Int(x.value(r))
            } else if let Some(x) = any.downcast_ref::<TimestampMicrosecondArray>() {
                Datum::Int(x.value(r))
            } else if let Some(x) = any.downcast_ref::<arrow::array::Float32Array>() {
                Datum::Float4(x.value(r).to_bits())
            } else if let Some(x) = any.downcast_ref::<arrow::array::Float64Array>() {
                Datum::Float8(x.value(r).to_bits())
            } else if let Some(x) = any.downcast_ref::<StringArray>() {
                Datum::Text(x.value(r).to_string())
            } else if let Some((m, p, _)) = crate::numeric::decimal_at(a.as_ref(), r) {
                // A numeric column's answer is its smallest units, at the column's own scale, NaN
                // at its key: in 64 bits up to 18 digits, past them in 128.
                let units = m.unwrap_or_else(|| crate::numeric::nan_units(p));
                if p > 18 {
                    Datum::Wide(units)
                } else {
                    Datum::Int(units as i64)
                }
            } else if let Some(x) = any.downcast_ref::<BinaryArray>() {
                Datum::Bytes(x.value(r).to_vec())
            } else if let Some(x) = any
                .downcast_ref::<FixedSizeBinaryArray>()
                .filter(|x| x.value_length() == 16)
            {
                Datum::Wide(crate::scalars::uuid_key(x.value(r).try_into().unwrap()))
            } else {
                return Err(Error::new(format!(
                    "an answer of {} is not read back as a row",
                    a.data_type()
                )));
            });
        }
    }
    Ok(rows)
}

/// The type of an answer's column, as the snail answers a column of that type.
fn answer_type(dt: &arrow::datatypes::DataType) -> Result<ColumnType> {
    use arrow::datatypes::DataType as A;
    Ok(match dt {
        A::Int16 => ColumnType::Int2,
        A::Int32 => ColumnType::Int4,
        A::Int64 => ColumnType::Int8,
        A::Timestamp(..) => ColumnType::Timestamptz,
        A::Utf8 | A::LargeUtf8 | A::Utf8View => ColumnType::Text(None),
        A::Binary | A::LargeBinary | A::BinaryView => ColumnType::Bytes,
        A::Boolean => ColumnType::Boolean,
        A::FixedSizeBinary(16) => ColumnType::Uuid,
        A::Float32 => ColumnType::Float4,
        A::Float64 => ColumnType::Float8,
        A::Decimal128(..) | A::Struct(_) if crate::numeric::decimal_type(dt).is_some() => {
            let (p, s) = crate::numeric::decimal_type(dt).unwrap();
            ColumnType::numeric(Some((u32::from(p), i32::from(s))))
        }
        other => {
            return Err(Error::new(format!(
                "an answer of {other} is not read back as a row"
            )))
        }
    })
}

/// The relation a finder reads, as written, and the name it reads the table by: its alias, or the
/// last part of its name.
fn finder_relation(find: &str) -> Result<(String, String)> {
    use sqlparser::ast::{ObjectNamePart, SetExpr, Statement as Sql, TableFactor};
    let parsed = super::image::parse_sql(find)?;
    if let [Sql::Query(q)] = parsed.as_slice() {
        if let SetExpr::Select(s) = q.body.as_ref() {
            if let Some(TableFactor::Table { name, alias, .. }) =
                s.from.first().map(|f| &f.relation)
            {
                let by = match alias {
                    Some(a) => crate::catalog::ident(&a.name),
                    None => match name.0.last() {
                        Some(ObjectNamePart::Identifier(i)) => crate::catalog::ident(i),
                        _ => crate::catalog::object_name(name),
                    },
                };
                return Ok((s.from[0].relation.to_string(), by));
            }
        }
    }
    Err(Error::new("an UPDATE names a table"))
}

/// The place PostgreSQL puts a row into a table's index `o` at, among its others: by the index's
/// OID, the first made first; an order with none last.
pub(super) fn index_made(catalog: &Catalog, table: &Table, o: usize) -> u32 {
    let index = crate::path::key(crate::path::parts(&table.name).0, &table.orders[o].name);
    let class = crate::oids::Object::Class(crate::oids::full(&index));
    catalog.oids.of(&class).unwrap_or(u32::MAX)
}

/// A table's rows from the values an order holds of each, its other columns NULL.
fn held_rows<'a>(table: &Table, order: &Order, held: impl Iterator<Item = &'a [Datum]> + Clone) -> Rows {
    let mut rows = Rows {
        columns: table.columns.iter().map(|c| Values::new(c.ty)).collect(),
    };
    for (c, values) in rows.columns.iter_mut().enumerate() {
        for r in held.clone() {
            push(values, order.slot(c).map_or(&Datum::Null, |s| &r[s]));
        }
    }
    rows
}

/// The orders a declaration renamed, each by its table and name in `from` and in `to`: an index
/// keeps its OID through a rename, and one held as element strands takes its strand table's name
/// with it.
fn orders_renamed(from: &Catalog, to: &Catalog) -> Vec<((String, String), (String, String))> {
    use crate::oids::{full, Object};
    let oid = |c: &Catalog, table: &str, index: &str| {
        let schema = crate::path::parts(table).0;
        c.oids
            .of(&Object::Class(full(&crate::path::key(schema, index))))
    };
    let mut out = Vec::new();
    for t in &to.tables {
        match &t.elements_of {
            None => {
                // A table renamed is found by its OID.
                let class = |c: &Catalog, n: &str| c.oids.of(&Object::Class(full(n)));
                let Some(old) = from.table(&t.name).or_else(|| {
                    let id = class(to, &t.name)?;
                    from.tables
                        .iter()
                        .find(|x| x.elements_of.is_none() && class(from, &x.name) == Some(id))
                }) else {
                    continue;
                };
                for o in &t.orders {
                    if old.orders.iter().any(|x| x.name == o.name) {
                        if old.name != t.name {
                            let was = (old.name.clone(), o.name.clone());
                            out.push((was, (t.name.clone(), o.name.clone())));
                        }
                        continue;
                    }
                    let Some(id) = oid(to, &t.name, &o.name) else {
                        continue;
                    };
                    if let Some(w) = old
                        .orders
                        .iter()
                        .find(|x| oid(from, &old.name, &x.name) == Some(id))
                    {
                        out.push(((old.name.clone(), w.name.clone()), (t.name.clone(), o.name.clone())));
                    }
                }
            }
            Some(of) => {
                if from.table(&t.name).is_some() {
                    continue;
                }
                let (Some(source), Some(was)) = (to.table(of), from.table(of)) else {
                    continue;
                };
                let Some(k) = source.element_keys.iter().find(|k| k.strand == t.name) else {
                    continue;
                };
                let Some(id) = oid(to, of, &k.index) else {
                    continue;
                };
                let old = was
                    .element_keys
                    .iter()
                    .find(|x| x.key == k.key && oid(from, of, &x.index) == Some(id))
                    .and_then(|x| from.table(&x.strand));
                if let Some(old) = old {
                    for (o, w) in t.orders.iter().zip(&old.orders) {
                        out.push(((old.name.clone(), w.name.clone()), (t.name.clone(), o.name.clone())));
                    }
                }
            }
        }
    }
    out
}

/// A finder whose WHERE calls the file's VOLATILE functions that read relations in conjuncts of
/// its own, or, in a statement that draws (`drawing`), draws in them: the finder without them, and
/// those conjuncts, each read on a row as the write comes to it, the rows it changed before
/// written. Beside a join (FROM, USING) only where each such conjunct reads no column but the
/// written table `t`'s. None where no conjunct so calls.
fn finder_split(
    catalog: &Catalog,
    t: &Table,
    find: &str,
    drawing: bool,
) -> Result<Option<(String, Vec<sqlparser::ast::Expr>)>> {
    use sqlparser::ast::{BinaryOperator, Expr, SetExpr, Statement as Sql};
    if catalog.functions.is_empty() && !drawing {
        return Ok(None);
    }
    let mut parsed = super::image::parse_sql(find)?;
    let [Sql::Query(q)] = parsed.as_mut_slice() else {
        return Ok(None);
    };
    let SetExpr::Select(s) = q.body.as_mut() else {
        return Ok(None);
    };
    let joined = s.from.len() != 1 || !s.from[0].joins.is_empty();
    fn conjuncts(e: Expr, out: &mut Vec<Expr>) {
        match e {
            Expr::BinaryOp {
                left,
                op: BinaryOperator::And,
                right,
            } => {
                conjuncts(*left, out);
                conjuncts(*right, out);
            }
            Expr::Nested(e) if matches!(*e, Expr::BinaryOp { op: BinaryOperator::And, .. }) => {
                conjuncts(*e, out)
            }
            e => out.push(e),
        }
    }
    let Some(w) = s.selection.take() else {
        return Ok(None);
    };
    let mut all = Vec::new();
    conjuncts(w.clone(), &mut all);
    let (late, kept): (Vec<Expr>, Vec<Expr>) = all
        .into_iter()
        .partition(|e| {
            super::own::sees_its_write(catalog, e)
                || drawing && super::pipeline::draws(e) && !held_subquery(e)
        });
    let (_, by) = finder_relation(find)?;
    let own = |e: &Expr| {
        let mut read = Vec::new();
        super::pipeline::columns_read(e, &mut read);
        read.iter().all(|(q, n)| {
            q.as_deref().is_none_or(|q| q.rsplit('.').next() == Some(by.as_str()))
                && t.columns.iter().any(|c| c.name == *n)
        })
    };
    if late.is_empty() || joined && !late.iter().all(own) {
        s.selection = Some(w);
        return Ok(None);
    }
    s.selection = kept.into_iter().reduce(|a, b| Expr::BinaryOp {
        left: Box::new(a),
        op: BinaryOperator::And,
        right: Box::new(b),
    });
    Ok(Some((parsed[0].to_string(), late)))
}

/// An INSERT's question with the items it reads on each row as it is written left NULL, the
/// columns they name made after its own; those items by their places; and those columns.
pub(super) type Late = (
    String,
    Vec<(usize, sqlparser::ast::Expr)>,
    Vec<(Option<String>, String)>,
);

/// Where an INSERT's question, one SELECT that is not DISTINCT, has items calling the file's
/// VOLATILE functions that read relations, or its RETURNING does (`after`): the question as `Late`
/// holds it. Where it groups, past its groups, an item naming a column only where the column is one
/// of its keys. In a statement that draws (`drawing`), its items that draw are read late beside
/// them, so that each row's draws take their turn with its write; none where any other part of it
/// draws.
pub(super) fn late_items(
    catalog: &Catalog,
    question: &str,
    drawing: bool,
    after: bool,
) -> Result<Option<Late>> {
    use sqlparser::ast::{Expr, GroupByExpr, Ident, SelectItem, SetExpr, Statement as Sql};
    if catalog.functions.is_empty() && !drawing {
        return Ok(None);
    }
    let mut parsed = super::image::parse_sql(question)?;
    let [Sql::Query(q)] = parsed.as_mut_slice() else {
        return Ok(None);
    };
    let SetExpr::Select(s) = q.body.as_mut() else {
        return Ok(None);
    };
    let columns_only = match &s.group_by {
        GroupByExpr::Expressions(v, _) => v.iter().all(|e| super::pipeline::column_of(e).is_some()),
        _ => false,
    };
    let keys: Option<Vec<(Option<String>, String)>> = match &s.group_by {
        GroupByExpr::Expressions(v, m) if v.is_empty() && m.is_empty() => {
            (s.having.is_some() || super::pipeline::aggregates(s)).then(Vec::new)
        }
        GroupByExpr::Expressions(v, m) if m.is_empty() => {
            Some(v.iter().filter_map(super::pipeline::column_of).collect())
        }
        _ => return Ok(None),
    };
    if s.distinct.is_some() {
        return Ok(None);
    }
    // Each name the late items read, and what makes it in the question: a column, or, past the
    // groups, an aggregate or a column no key is, each group's value carried after its row.
    let (mut late, mut refs, mut parts) = (Vec::new(), Vec::new(), Vec::new());
    for (j, item) in s.projection.iter_mut().enumerate() {
        let (SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. }) = item else {
            continue;
        };
        if !super::own::sees_its_write(catalog, &*e) && !(drawing && super::pipeline::draws(e)) {
            continue;
        }
        let mut written = e.clone();
        if let Some(k) = keys.as_ref() {
            match grouped_parts(&mut written, k, &mut refs, &mut parts, columns_only) {
                true => {}
                false => continue,
            }
        } else {
            let mut read = Vec::new();
            super::pipeline::columns_read(e, &mut read);
            for (q, n) in read {
                if !refs.contains(&(q.clone(), n.clone())) {
                    let name = Ident::with_quote('"', &n);
                    parts.push(match &q {
                        Some(q) => Expr::CompoundIdentifier(vec![Ident::with_quote('"', q), name]),
                        None => Expr::Identifier(name),
                    });
                    refs.push((q, n));
                }
            }
        }
        *e = Expr::Value(sqlparser::ast::Value::Null.into());
        late.push((j, written));
    }
    let sees = late.iter().any(|(_, e)| super::own::sees_its_write(catalog, e));
    if late.is_empty() || !after && !sees {
        return Ok(None);
    }
    for (i, expr) in parts.into_iter().enumerate() {
        s.projection.push(SelectItem::ExprWithAlias {
            expr,
            alias: Ident::with_quote('"', format!("\u{5}late{i}")),
        });
    }
    let written = parsed[0].to_string();
    if drawing && text_draws(&written) {
        return Ok(None);
    }
    Ok(Some((written, late, refs)))
}

/// Whether a statement's text calls what draws: a sequence function, or one drawing a random
/// number.
pub(super) fn text_draws(sql: &str) -> bool {
    use std::ops::ControlFlow;
    match super::image::parse_sql(sql) {
        Ok(parsed) => sqlparser::ast::visit_expressions(&parsed, |e| {
            match super::pipeline::draws(e) {
                true => ControlFlow::Break(()),
                false => ControlFlow::Continue(()),
            }
        })
        .is_break(),
        Err(_) => super::sequences::names(sql),
    }
}

/// A late item of a question that groups, written to read each name it reads past the groups: a
/// key's column as itself; each aggregate it calls and each column it names that is no key as a
/// name of its own (`refs`) the question makes (`parts`). False where it holds a subquery or a
/// window.
fn grouped_parts(
    item: &mut sqlparser::ast::Expr,
    keys: &[(Option<String>, String)],
    refs: &mut Vec<(Option<String>, String)>,
    parts: &mut Vec<sqlparser::ast::Expr>,
    columns_only: bool,
) -> bool {
    use sqlparser::ast::{Expr, Ident, VisitMut, VisitorMut};
    struct Parts<'p> {
        keys: &'p [(Option<String>, String)],
        refs: &'p mut Vec<(Option<String>, String)>,
        parts: &'p mut Vec<Expr>,
        columns_only: bool,
        failed: bool,
    }
    impl VisitorMut for Parts<'_> {
        type Break = ();
        fn pre_visit_expr(&mut self, e: &mut Expr) -> std::ops::ControlFlow<()> {
            use std::ops::ControlFlow;
            if super::pipeline::is_subquery(e) {
                self.failed = true;
                return ControlFlow::Break(());
            }
            let carried = match e {
                Expr::Function(f) if f.over.is_some() => {
                    self.failed = true;
                    return ControlFlow::Break(());
                }
                Expr::Function(f) => {
                    super::pipeline::is_aggregate(&super::pipeline::function_name(f))
                }
                _ => match super::pipeline::column_of(e) {
                    Some(r) if r.1.starts_with('\u{5}') => false,
                    Some(r) if self.keys.contains(&r) => {
                        if !self.refs.contains(&r) {
                            self.parts.push(e.clone());
                            self.refs.push(r);
                        }
                        false
                    }
                    Some(_) if self.columns_only => true,
                    Some(_) => {
                        self.failed = true;
                        return ControlFlow::Break(());
                    }
                    None => false,
                },
            };
            if carried {
                let name = format!("\u{5}part{}", self.refs.len());
                self.parts.push(std::mem::replace(
                    e,
                    Expr::Identifier(Ident::with_quote('"', &name)),
                ));
                self.refs.push((None, name));
            }
            ControlFlow::Continue(())
        }
    }
    let mut p = Parts {
        keys,
        refs,
        parts,
        columns_only,
        failed: false,
    };
    let _ = VisitMut::visit(item, &mut p);
    !p.failed
}

/// What reads a question's late items on each of its rows: the items, their places and the
/// columns they name, the question's answer's types and stated types, and how many of its columns
/// are its own, before the columns the items name.
pub(super) struct LateRead<'l> {
    pub(super) list: String,
    pub(super) late: &'l [(usize, sqlparser::ast::Expr)],
    pub(super) refs: &'l [(Option<String>, String)],
    pub(super) types: &'l [ColumnType],
    pub(super) stated: &'l [Option<ColumnType>],
    pub(super) width: usize,
}

/// A query of the columns `names` in `types` and no row: in a statement's text, what a step it
/// holds stands in for.
fn typed_query(names: &[String], types: &[ColumnType]) -> Result<sqlparser::ast::Query> {
    let items = names
        .iter()
        .zip(types)
        .map(|(n, t)| format!("NULL::{} AS {}", super::typed::type_name(*t), quoted(n)))
        .collect::<Vec<_>>()
        .join(", ");
    match super::image::parse_sql(&format!("SELECT {items} WHERE false"))?.pop() {
        Some(sqlparser::ast::Statement::Query(q)) => Ok(*q),
        _ => unreachable!("a question"),
    }
}

/// Whether a write is an INSERT … ON CONFLICT, through a view or not.
fn on_conflict(st: &Statement) -> bool {
    match st {
        Statement::OnConflict { .. } => true,
        Statement::Checked { write, .. } | Statement::Returning { write, .. } => on_conflict(write),
        _ => false,
    }
}

/// A RETURNING read a row at a time as one answer: a column NULL on each of a read's rows takes the
/// type a read holding a value gives it.
fn one_batch(batches: &[RecordBatch]) -> Result<RecordBatch> {
    let first = &batches[0];
    let fields: Vec<arrow::datatypes::FieldRef> = (0..first.num_columns())
        .map(|i| {
            batches
                .iter()
                .find(|b| b.column(i).null_count() < b.num_rows())
                .unwrap_or(first)
                .schema()
                .fields()[i]
                .clone()
        })
        .collect();
    let schema = std::sync::Arc::new(arrow::datatypes::Schema::new_with_metadata(
        fields,
        first.schema().metadata().clone(),
    ));
    let cast = batches
        .iter()
        .map(|b| {
            let columns = b
                .columns()
                .iter()
                .zip(schema.fields())
                .map(|(c, f)| match c.data_type() == f.data_type() {
                    true => Ok(c.clone()),
                    false => arrow::compute::cast(c, f.data_type()),
                })
                .collect::<std::result::Result<Vec<_>, _>>()?;
            RecordBatch::try_new(schema.clone(), columns)
        })
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| Error::new(e.to_string()))?;
    arrow::compute::concat_batches(&schema, &cast).map_err(|e| Error::new(e.to_string()))
}

/// A write's RETURNING rows, and its columns' types.
type Returned = (RecordBatch, Vec<ColumnType>);

/// A RETURNING read on each row before the next row is made: where its list calls the file's
/// VOLATILE functions that read relations, as the write writes the row, so each call's statement
/// sees the rows written before; where the statement draws, as 18.6's write takes its rows from the
/// top, an INSERT's row as it is made (`in_making`), before its question makes the next. The rows
/// it returned so far.
pub(super) struct Returning {
    write: Statement,
    alias: String,
    items: Vec<sqlparser::ast::SelectItem>,
    in_making: bool,
    batches: std::cell::RefCell<Vec<RecordBatch>>,
    /// What its sequence calls came to as it was read, where it is read once more as the commit
    /// lays its rows out.
    drawn: std::cell::RefCell<Vec<i64>>,
}

/// The type of each column of a question's answer, as the snail answers a column of that type;
/// refused where one that `fills` names, each a column of table `ti` and the answer's column that
/// fills it, is not assigned to its column by PostgreSQL's assignment casts. They are checked
/// before any row is read, as PostgreSQL checks them: a column of the answer holding no value,
/// every column of an answer of no rows, is given no type by its values, and takes the type its
/// question gives it, or where none is known fills only NULLs. A question whose columns its own
/// reading types, `typed`, gives each its answer's type.
fn assigned_types(
    catalog: &Catalog,
    question: &str,
    batch: &RecordBatch,
    ti: usize,
    fills: &[(usize, usize)],
    typed: bool,
) -> Result<Vec<ColumnType>> {
    let types = answer_types(batch)?;
    let stated = stated_types(catalog, question);
    let t = &catalog.tables[ti];
    for &(c, i) in fills {
        let col = &t.columns[c];
        let typed = typed || batch.column(i).null_count() < batch.num_rows();
        let from = if typed {
            Some(types[i])
        } else {
            stated.get(i).copied().flatten()
        };
        if let Some(from) = from.filter(|&from| !assignable(from, col.ty)) {
            return Err(not_assigned(col, from));
        }
    }
    Ok(types)
}

/// PostgreSQL's refusal of an expression of type `from` given to a column no assignment cast
/// reaches.
fn not_assigned(col: &crate::catalog::Column, from: ColumnType) -> Error {
    Error::new(format!(
        "column \"{}\" is of type {} but expression is of type {}{NOT_ASSIGNED}",
        col.name,
        super::typed::type_name(col.ty),
        super::typed::type_name(from)
    ))
}

/// Each column a row's question answers, with its place in the answer.
fn answered(fill: &[Fill]) -> Vec<(usize, usize)> {
    fill.iter()
        .enumerate()
        .filter_map(|(c, f)| match f {
            Fill::Answer(i) => Some((c, *i)),
            _ => None,
        })
        .collect()
}

thread_local! {
    /// Whether the INSERT under way says OVERRIDING SYSTEM VALUE.
    static OVERRIDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// While a write's RETURNING runs, each subquery of it reading nothing of its row made once, by
    /// its text: the value it made, and the name its item takes.
    static ONCE: std::cell::RefCell<Option<Vec<(String, String, String)>>> =
        const { std::cell::RefCell::new(None) };
}

/// Puts back the subqueries a RETURNING made once as they were before a write's RETURNING began.
struct MadeOnce(Option<Vec<(String, String, String)>>);

impl Drop for MadeOnce {
    fn drop(&mut self) {
        ONCE.with(|o| *o.borrow_mut() = self.0.take());
    }
}

fn made_once() -> MadeOnce {
    MadeOnce(ONCE.with(|o| o.replace(Some(Vec::new()))))
}

/// Puts back what OVERRIDING was before a write set it.
struct Overridden(bool);

impl Drop for Overridden {
    fn drop(&mut self) {
        OVERRIDING.with(|o| o.set(self.0));
    }
}

/// A value given to a generated column, or to an identity GENERATED ALWAYS but under OVERRIDING
/// SYSTEM VALUE, refused as PostgreSQL refuses it; its DEFAULT, drawn by the row's question or
/// not, taken.
fn given_refused<'a>(t: &Table, rows: impl Iterator<Item = &'a Vec<Fill>>) -> Result<()> {
    let overriding = OVERRIDING.with(|o| o.get());
    for r in rows {
        for (col, f) in t.columns.iter().zip(r) {
            let always = col.identity.as_ref().is_some_and(|i| i.always) && !overriding;
            if (col.generated.is_some() || always) && !matches!(f, Fill::Default | Fill::Drawn(_))
            {
                let hint = match col.generated.is_some() {
                    true => "",
                    false => "\nHINT:  Use OVERRIDING SYSTEM VALUE to override.",
                };
                return Err(Error::new(format!(
                    "cannot insert a non-DEFAULT value into column \"{}\"{}{hint}",
                    col.name,
                    default_only(col)
                )));
            }
        }
    }
    Ok(())
}

/// PostgreSQL's DETAIL under a value given to a column only its DEFAULT may fill: a generated
/// column, or an identity GENERATED ALWAYS.
fn default_only(col: &crate::catalog::Column) -> String {
    let why = match col.generated.is_some() {
        true => "a generated column",
        false => "an identity column defined as GENERATED ALWAYS",
    };
    format!("\nDETAIL:  Column \"{}\" is {why}.", col.name)
}

/// How many rows take each column's DEFAULT drawn for the statement, none drawn by a question.
fn defaults_taken<'a>(
    t: &Table,
    rows: impl Iterator<Item = &'a Vec<Fill>>,
) -> std::vec::IntoIter<(usize, usize)> {
    let mut counts = vec![0usize; t.columns.len()];
    for r in rows {
        for (c, f) in r.iter().enumerate() {
            if matches!(f, Fill::Default) {
                counts[c] += 1;
            }
        }
    }
    counts.into_iter().enumerate().collect::<Vec<_>>().into_iter()
}

/// Whether an INSERT's VALUES draws a DEFAULT inside its question, which only a statement run on
/// a tab answers.
fn drawn_in_its_question(st: &Statement) -> bool {
    match st.written() {
        Statement::Insert {
            source: Source::Computed(rows),
            ..
        } => rows
            .iter()
            .any(|(r, _)| r.iter().any(|f| matches!(f, Fill::Drawn(_)))),
        _ => false,
    }
}

/// Whether an INSERT in a statement's WITH leaves a column whose DEFAULT draws a sequence to that
/// DEFAULT: the statement then draws, as one calling the sequence functions does.
fn with_draws_defaults(catalog: &Catalog, st: &Statement) -> bool {
    let Statement::Writes { writes, .. } = st else {
        return false;
    };
    writes.iter().any(|(_, w)| {
        let Statement::Insert { table, source, .. } = w.written() else {
            return false;
        };
        let t = &catalog.tables[*table];
        let defaulted = |fills: &[Fill]| {
            fills.iter().zip(&t.columns).any(|(f, c)| {
                matches!(f, Fill::Default)
                    && c.generated.is_none()
                    && sequence_of(catalog, c).is_some()
            })
        };
        match source {
            Source::Select { fill, .. } | Source::Query { fill, .. } => defaulted(fill),
            Source::Filled(rows) => rows.iter().any(|r| defaulted(r)),
            Source::Computed(rows) => rows.iter().any(|(r, _)| defaulted(r)),
            Source::Values(_) => false,
        }
    })
}

/// The type of each column of an answer, as the snail answers a column of that type.
pub(super) fn answer_types(batch: &RecordBatch) -> Result<Vec<ColumnType>> {
    let types: Vec<ColumnType> = batch
        .schema()
        .fields()
        .iter()
        .map(|f| {
            match crate::composed::field_composed(f)
                .or_else(|| crate::scalars::field_scalar(f))
                .or_else(|| crate::strings::field_string(f))
            {
                Some(ty) => Ok(ty),
                None if crate::numeric::is_numeric_field(f)
                    && matches!(f.data_type(), arrow::datatypes::DataType::Utf8) =>
                {
                    Ok(ColumnType::NumericText(None))
                }
                None => answer_type(f.data_type()),
            }
        })
        .collect::<Result<_>>()?;
    Ok(types)
}

/// Rows of a table's stored columns widened to all its columns, a virtual one NULL.
pub(super) fn widen(table: &Table, rows: Vec<Row>) -> Vec<Row> {
    if !table.columns.iter().any(|c| c.is_virtual()) {
        return rows;
    }
    rows.into_iter()
        .map(|r| {
            let mut given = r.into_iter();
            table
                .columns
                .iter()
                .map(|c| {
                    if c.is_virtual() {
                        Datum::Null
                    } else {
                        given.next().unwrap_or(Datum::Null)
                    }
                })
                .collect()
        })
        .collect()
}

/// Whether a table a transaction's snapshot holds as `x`, which another's DDL changed since, has its
/// snapshot's rows read through to `t`, the table as the catalog committed since declares it: the
/// same relation, each column it keeps of the type it was, and no column added whose value the
/// ALTER wrote into every row again, as 18.6 writes an identity's, a stored generated column's, a
/// constrained domain's or a volatile DEFAULT's.
fn read_through(x: &Table, from: &Catalog, t: &Table, to: &Catalog) -> bool {
    let class = |c: &Catalog, n: &str| c.oids.of(&crate::oids::Object::Class(n.to_string()));
    if class(from, &x.name).is_none() || class(from, &x.name) != class(to, &t.name) {
        return false;
    }
    let arrival = |t: &Table| t.columns.iter().any(|c| c.is_arrival());
    if arrival(x) != arrival(t) {
        return false;
    }
    (0..t.own_columns().len()).all(|c| {
        let col = &t.columns[c];
        match x.numbered(t.number(c)) {
            Some(was) => x.columns[was].ty == col.ty && x.columns[was].is_virtual() == col.is_virtual(),
            None => {
                col.identity.is_none()
                    && !col.generated.as_ref().is_some_and(|g| g.stored)
                    && !col.domain.as_deref().is_some_and(|d| constrained(&to.domains, d))
                    && !col
                        .default
                        .as_ref()
                        .is_some_and(|e| super::outputs::calls_volatile(e, t.release))
            }
        }
    })
}

/// Whether a domain, or one it is made over, holds a NOT NULL or a CHECK.
fn constrained(domains: &[crate::catalog::Domain], name: &str) -> bool {
    domains.iter().find(|d| d.name == name).is_some_and(|d| {
        d.not_null || !d.checks.is_empty() || (d.base != d.name && constrained(domains, &d.base))
    })
}

/// Each composite both catalogs declare: for each of its fields now, the place its attribute held
/// before, none for one added since.
fn attributes_carried(was: &Catalog, now: &Catalog) -> HashMap<String, Vec<Option<usize>>> {
    use crate::catalog::{number_past, TypeKind};
    now.types
        .iter()
        .filter_map(|t| {
            let TypeKind::Composite { fields } = &t.kind else {
                return None;
            };
            let old = was.types.iter().find(|x| x.name == t.name)?;
            let TypeKind::Composite { fields: before } = &old.kind else {
                return None;
            };
            let carried = (0..fields.len())
                .map(|i| {
                    let n = number_past(&t.dropped, i);
                    (0..before.len()).find(|&j| number_past(&old.dropped, j) == n)
                })
                .collect();
            Some((t.name.clone(), carried))
        })
        .collect()
}

/// A value of `from` as `to` holds it, where the two differ by a composite's attributes: each field
/// a composite keeps carried by `carried`, one it adds NULL, one it drops left out; inside an array
/// or another composite alike.
fn item_carried(
    item: &crate::composed::Item,
    from: ColumnType,
    to: ColumnType,
    carried: &HashMap<String, Vec<Option<usize>>>,
) -> crate::composed::Item {
    use crate::composed::{Composed, Item};
    let (ColumnType::Composed(f), ColumnType::Composed(t)) = (from, to) else {
        return item.clone();
    };
    if from == to {
        return item.clone();
    }
    match (f.def(), t.def(), item) {
        (Composed::Array { element: fe, .. }, Composed::Array { element: te, .. }, Item::Array { elements, dims, lower }) => {
            Item::Array {
                elements: elements.iter().map(|e| item_carried(e, *fe, *te, carried)).collect(),
                dims: dims.clone(),
                lower: lower.clone(),
            }
        }
        (Composed::Record { name, fields: ff }, Composed::Record { fields: tf, .. }, Item::Record(values)) => {
            let by = carried.get(name);
            Item::Record(
                tf.iter()
                    .enumerate()
                    .map(|(i, f)| {
                        let j = match by {
                            Some(m) => m.get(i).copied().flatten(),
                            None => Some(i),
                        };
                        j.and_then(|j| Some((values.get(j)?, ff.get(j)?)))
                            .map_or(Item::Null, |(v, g)| item_carried(v, g.ty, f.ty, carried))
                    })
                    .collect(),
            )
        }
        _ => item.clone(),
    }
}

/// The columns of `t` that `x`, the same table as a snapshot holds it, does not: those added since.
fn added_since(x: &Table, t: &Table) -> Vec<usize> {
    (0..t.own_columns().len())
        .filter(|&c| x.numbered(t.number(c)).is_none())
        .collect()
}

/// Whether a declaration writes each row of a table again, `x` as it stood and `t` as `catalog`
/// declares it, as 18.6's ALTER TABLE does: a column added whose rows each take a value of their
/// own (an identity, a serial, a stored generation, a constrained domain, a volatile DEFAULT), or
/// one whose new type or USING writes its values again (`retyped`).
fn rewritten(
    catalog: &Catalog,
    x: &Table,
    t: &Table,
    retyped: Option<&(String, String, Option<String>)>,
) -> bool {
    let rewrites = added_since(x, t).into_iter().any(|c| {
        let col = &t.columns[c];
        col.identity.is_some()
            || sequence_of(catalog, col).is_some()
            || col.generated.as_ref().is_some_and(|g| g.stored)
            || col.domain.as_deref().is_some_and(|d| constrained(&catalog.domains, d))
            || volatile_default(col, t.release)
    });
    let retypes = (0..t.columns.len()).any(|c| {
        x.numbered(t.number(c)).is_some_and(|f| {
            crate::ddl::rewrites(x.columns[f].ty, t.columns[c].ty)
                || regenerated(&x.columns[f], &t.columns[c])
        })
    }) || retyped.is_some_and(|(k, _, u)| *k == t.name && u.is_some());
    rewrites || retypes
}

/// Whether a stored generated column's expression changed, so that each row's value is
/// computed again.
fn regenerated(was: &crate::catalog::Column, now: &crate::catalog::Column) -> bool {
    match (&was.generated, &now.generated) {
        (Some(a), Some(b)) => a.stored && b.stored && a.expr != b.expr,
        _ => false,
    }
}

/// Whether a column's DEFAULT calls a volatile function, so that 18.6 writes each row's own.
fn volatile_default(col: &crate::catalog::Column, release: u8) -> bool {
    col.default
        .as_ref()
        .is_some_and(|e| super::outputs::calls_volatile(e, release))
}

/// The missing values `from` keeps that stand in `to`: each under its table's name there, found by
/// its OID, while the column of its number stands.
fn missing_carried(from: &Catalog, to: &Catalog) -> Vec<(String, u32, Vec<u8>)> {
    use crate::oids::{full, Object};
    let class = |c: &Catalog, n: &str| c.oids.of(&Object::Class(full(n)));
    from.missing
        .iter()
        .filter_map(|(t, n, v)| {
            let id = class(from, t)?;
            let now = to.tables.iter().find(|x| class(to, &x.name) == Some(id))?;
            now.numbered(i16::try_from(*n).ok()?)?;
            Some((now.name.clone(), *n, v.clone()))
        })
        .collect()
}

/// A unique key's refusal as a declaration that lays out rows gives it: 18.6's words for an index
/// made over rows two of which share its key, no key shown where the table's policies hide its rows.
fn created_unique(e: Error) -> Error {
    let words = e.to_string();
    if let Some(rest) = words.strip_prefix("conflicting key value violates exclusion constraint ") {
        let rest = match rest.strip_suffix("\nDETAIL:  Key conflicts with existing key.") {
            Some(name) => format!("{name}\nDETAIL:  Key conflicts exist."),
            None => rest.replace(" conflicts with existing key ", " conflicts with key "),
        };
        return Error::coded("23P01", format!("could not create exclusion constraint {rest}"));
    }
    let Some(rest) = words.strip_prefix("duplicate key value violates unique constraint \"") else {
        return e;
    };
    if let Some(name) = rest.strip_suffix('"').filter(|n| !n.contains("\"\nDETAIL:  ")) {
        return Error::coded(
            "23505",
            format!("could not create unique index \"{name}\"\nDETAIL:  Duplicate keys exist."),
        );
    }
    let Some((name, detail)) = rest.split_once("\"\nDETAIL:  ") else {
        return e;
    };
    let key = detail.strip_suffix(" already exists.").unwrap_or(detail);
    Error::coded(
        "23505",
        format!("could not create unique index \"{name}\"\nDETAIL:  {key} is duplicated."),
    )
}

/// A snapshot's rows of `x` as `t` holds them: each column `t` keeps the value of the column of its
/// number, every column added since NULL, a virtual one NULL, the arrival number `x` kept or NULL.
fn carried_through(x: &Table, t: &Table, rows: &[Row]) -> Vec<Row> {
    let from: Vec<Option<usize>> = (0..t.columns.len())
        .map(|c| match t.columns[c].is_arrival() {
            true => x.arrival(),
            false if t.columns[c].is_virtual() => None,
            false => x.numbered(t.number(c)),
        })
        .collect();
    rows.iter()
        .map(|r| {
            from.iter()
                .map(|f| f.map_or(Datum::Null, |was| r[was].clone()))
                .collect()
        })
        .collect()
}

/// Whether a VALUES list's questions read relations through the file's volatile functions alone,
/// and through one at least (`own::sees_its_write`).
fn sees_its_write(catalog: &Catalog, rows: &[(Vec<Fill>, Option<String>)]) -> bool {
    let parsed: Vec<Vec<sqlparser::ast::Statement>> = rows
        .iter()
        .filter_map(|(_, q)| q.as_deref())
        .map(super::image::parse_sql)
        .collect::<Result<_>>()
        .unwrap_or_default();
    super::own::sees_its_write(catalog, &parsed)
}

/// Whether a call of the file's functions anything in `v` holds may read `t`'s rows, and so see a
/// row the write inserted or deleted before it: one reaching a body that names the table under a
/// VOLATILE call, or that may read any of its columns.
fn may_read_rows<V: sqlparser::ast::Visit>(catalog: &Catalog, v: &V, t: &Table) -> bool {
    let all: Vec<String> = t.columns.iter().map(|c| c.name.clone()).collect();
    sqlparser::ast::visit_expressions(v, |e| match e {
        sqlparser::ast::Expr::Function(_)
            if super::own::reads_written(catalog, e, &t.name).is_some()
                || super::own::may_read_columns(catalog, e, &t.name, &all) =>
        {
            std::ops::ControlFlow::Break(())
        }
        _ => std::ops::ControlFlow::Continue(()),
    })
    .is_break()
}

/// The rows a statement found, each value in the form its table holds it: an answer gives a numeric
/// at the precision the path that read it computes, which need not be its column's own.
pub(super) fn found_rows(table: &Table, batch: &RecordBatch) -> Result<Vec<Row>> {
    let mut rows = widen(table, rows_of(batch)?);
    let stored = (0..table.columns.len()).filter(|&c| !table.columns[c].is_virtual());
    for (field, c) in batch.schema().fields().iter().zip(stored) {
        let to = table.columns[c].ty;
        if !to.is_numeric() {
            continue;
        }
        let from = match crate::numeric::is_numeric_field(field)
            && matches!(field.data_type(), arrow::datatypes::DataType::Utf8)
        {
            true => ColumnType::NumericText(None),
            false => answer_type(field.data_type())?,
        };
        for row in &mut rows {
            if row[c] == Datum::Null {
                continue;
            }
            let n = fill::numeric_of(&row[c], from).ok_or_else(|| {
                Error::new(format!("{}.{}: a row found holds no numeric", table.name, field.name()))
            })?;
            row[c] = fill::numeric_datum(n, to)?;
        }
    }
    Ok(rows)
}

/// The columns of a write's finder's answer its table stores, the values a join asks and the row's
/// ctid after them left out.
fn stored_of(table: &Table, batch: &RecordBatch) -> Result<RecordBatch> {
    let stored = table.columns.iter().filter(|c| !c.is_virtual()).count();
    Ok(batch.project(&(0..stored).collect::<Vec<_>>())?)
}

/// A row's field at place `j`, the row's fields of the `types` given: read from the row's text as
/// `record_in` reads it, or from its fields where it comes typed; NULL where the row is NULL, as a
/// sub-SELECT that finds no row gives each column.
fn field_of(types: &[ColumnType], row: &Datum, j: usize) -> Result<Datum> {
    Ok(match row {
        Datum::Text(s) => crate::composed::row_text_in(types, s)?.swap_remove(j),
        Datum::Compound(c) => match &c.item {
            crate::composed::Item::Record(fields) => fields
                .get(j)
                .map_or(Datum::Null, |f| crate::composed::datum_of(types[j], f)),
            _ => Datum::Null,
        },
        _ => Datum::Null,
    })
}

/// Whether blocks of a table's order may share a key, a place past a tid's rows cut by count: an
/// order not unique, or one whose keys holding a NULL are each their own over a column that takes
/// NULL.
pub(super) fn shares_blocks(table: &Table) -> bool {
    table.orders.iter().filter(|o| o.table_order).any(|o| {
        !o.unique || (o.nulls_distinct && o.columns.iter().any(|&c| !table.columns[c].not_null))
    })
}

/// The block each row of a write's finder's answer lies in, by the ctid that ends it, where its
/// table's order may share a key among blocks; none where it may not. An answer of no rows lies in
/// no block, whatever type its columns were given with no value to type them by.
fn tid_blocks(table: &Table, batch: &RecordBatch) -> Result<Option<Vec<u32>>> {
    let stored = table.columns.iter().filter(|c| !c.is_virtual()).count();
    let n = batch.num_columns();
    if !shares_blocks(table) || n <= stored {
        return Ok(None);
    }
    if batch.num_rows() == 0 {
        return Ok(Some(Vec::new()));
    }
    let ctids = batch.column(n - 1);
    let blocks = ctids
        .as_any()
        .downcast_ref::<arrow::array::StructArray>()
        .and_then(|s| s.column_by_name("block"))
        .and_then(|b| b.as_any().downcast_ref::<arrow::array::UInt32Array>())
        .ok_or_else(|| Error::new(format!("{}: a row found holds no ctid", table.name)))?;
    Ok(Some(blocks.values().to_vec()))
}

/// The rows of a write's finder's answer the write changes, by their places in it: where its finder
/// joins, or asks the ctid, the answer's last column is each row's ctid, and a row the join meets
/// more than once is changed once, at the first place it is met; where it does not, every row, rows
/// alike each their own.
fn met_once(table: &Table, batch: &RecordBatch) -> Result<Vec<usize>> {
    let stored = table.columns.iter().filter(|c| !c.is_virtual()).count();
    let n = batch.num_columns();
    if n <= stored {
        return Ok((0..batch.num_rows()).collect());
    }
    let ctids = batch.column(n - 1);
    let mut seen = std::collections::HashSet::new();
    let mut met = Vec::new();
    for i in 0..batch.num_rows() {
        let ctid = arrow::util::display::array_value_to_string(ctids.as_ref(), i)?;
        if seen.insert(ctid) {
            met.push(i);
        }
    }
    Ok(met)
}

/// Where the rows a write's RETURNING reads the `ctid` of lie: found as the write began, each row's
/// text and table to its places; left, found once the write has written them; or held unapplied
/// as its RETURNING is read, where no place is yet known.
enum Places {
    Found(RowPlaces),
    Left,
    Held,
    /// Read once more where the commit lays its rows out: as its rows are written, its sequence
    /// calls are recorded and its places not read.
    Drawn,
}

/// Each row of a table, by the table it lies in and its columns' text, to the places it lies at, in
/// the order they are read.
type RowPlaces = std::collections::HashMap<(i64, Vec<Option<String>>), Vec<i64>>;

thread_local! {
    /// The places of the write in hand's rows, where its RETURNING reads their `ctid`.
    static PLACES: std::cell::RefCell<Option<Places>> = const { std::cell::RefCell::new(None) };
    /// The places the write in hand's rows lay at as it began, where its RETURNING reads `old.ctid`.
    static OLD_PLACES: std::cell::RefCell<Option<RowPlaces>> = const { std::cell::RefCell::new(None) };
    /// The staged pages of the blocks the write in hand rewrote that its new blocks no longer name,
    /// while it keeps them.
    static REPLACING: std::cell::RefCell<Option<Vec<Extent>>> = const { std::cell::RefCell::new(None) };
    /// Where the outermost statement under way began to stage its pages.
    static STATEMENT_STAGED: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    /// Whether the write in hand stages its rows on the blocks it first found them in, for the calls
    /// of rows a commit that met it did not change.
    static FIRST_FOUND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The place among the statement's changes of the row a block's write refused last, for a key a
    /// unique order holds.
    static SHARED_AT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    /// A FROM's or USING's values a write's RETURNING read as its rows were written, where it reads
    /// its list once more where the commit lays them out.
    static DRAWN_FROM: std::cell::RefCell<std::collections::VecDeque<Vec<super::Value>>> =
        const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
}

/// The write in hand staging on the blocks it first found its rows in while the guard says so.
struct FirstFound(());

impl FirstFound {
    fn begin() -> FirstFound {
        FIRST_FOUND.with(|f| f.set(false));
        FirstFound(())
    }

    fn on(&self, first: bool) {
        FIRST_FOUND.with(|f| f.set(first));
    }
}

impl Drop for FirstFound {
    fn drop(&mut self) {
        FIRST_FOUND.with(|f| f.set(false));
    }
}

/// The staged pages the blocks a write rewrites stood on, kept while the guard stands.
struct Replacing(());

impl Replacing {
    fn begin() -> Replacing {
        REPLACING.with(|r| *r.borrow_mut() = Some(Vec::new()));
        Replacing(())
    }

    fn end(self) -> Vec<Extent> {
        REPLACING.with(|r| r.borrow_mut().take()).unwrap_or_default()
    }
}

impl Drop for Replacing {
    fn drop(&mut self) {
        REPLACING.with(|r| r.borrow_mut().take());
    }
}

/// Where the outermost statement under way began to stage, while no statement or reading calling a
/// body stands around the write in hand.
fn statement_staged() -> Option<u64> {
    STATEMENT_STAGED
        .with(|s| s.get())
        .filter(|_| super::own::writing::outermost())
}

/// Where a statement began to stage its pages, kept while the guard stands, the outer value put
/// back after it.
struct StatementStaged(Option<u64>);

impl StatementStaged {
    fn begin(at: Option<u64>) -> StatementStaged {
        StatementStaged(STATEMENT_STAGED.with(|s| s.replace(at)))
    }
}

impl Drop for StatementStaged {
    fn drop(&mut self) {
        STATEMENT_STAGED.with(|s| s.set(self.0));
    }
}

/// Whether the write in hand keeps the staged pages its rewritten blocks stood on.
fn replacing() -> bool {
    REPLACING.with(|r| r.borrow().is_some())
}

/// Of a block's pages, those staged, kept for the write in hand.
fn replaced(extents: impl Iterator<Item = Extent>) {
    REPLACING.with(|r| {
        if let Some(v) = r.borrow_mut().as_mut() {
            v.extend(extents.filter(|e| e.start >= STAGED));
        }
    });
}

/// A statement alone's RETURNING whose list reads `ctid`: its write, the name it reads its table by,
/// its list, the rows it changed and its FROM's values for them, kept to be read once its
/// commit has laid its rows out.
struct Relaid {
    write: Statement,
    alias: String,
    items: Vec<sqlparser::ast::SelectItem>,
    kept: Vec<Change>,
    from: KeptFrom,
    old: Option<RowPlaces>,
    /// What its sequence calls came to as its rows were written, answered again.
    drawn: Vec<i64>,
}

/// Whether a RETURNING list reads the place its rows lie at as the write leaves them: `ctid` bare
/// or by any name but `old`, where its table is not read by `alias` `old`.
fn reads_ctid(items: &[sqlparser::ast::SelectItem], alias: &str) -> bool {
    reads_ctid_by(items, |q| q != Some("old") || alias == "old")
}

/// Whether a RETURNING list reads `old.ctid`, the place each row lay at as the write began, where
/// its table is not read by `alias` `old`.
fn reads_old_ctid(items: &[sqlparser::ast::SelectItem], alias: &str) -> bool {
    alias != "old" && reads_ctid_by(items, |q| q == Some("old"))
}

/// Whether a RETURNING list reads `ctid`, bare or by a name `by` takes; a bare `ctid` inside a
/// subquery is its own relation's.
fn reads_ctid_by(items: &[sqlparser::ast::SelectItem], by: impl Fn(Option<&str>) -> bool) -> bool {
    use sqlparser::ast::{Expr, Query, SelectItem, Visit, Visitor};
    use std::ops::ControlFlow;
    struct Reads<F> {
        by: F,
        depth: usize,
    }
    impl<F: Fn(Option<&str>) -> bool> Visitor for Reads<F> {
        type Break = ();

        fn pre_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
            self.depth += 1;
            ControlFlow::Continue(())
        }

        fn post_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
            self.depth -= 1;
            ControlFlow::Continue(())
        }

        fn pre_visit_expr(&mut self, x: &Expr) -> ControlFlow<()> {
            match x {
                Expr::Identifier(c)
                    if self.depth == 0 && crate::catalog::ident(c) == "ctid" && (self.by)(None) =>
                {
                    ControlFlow::Break(())
                }
                Expr::CompoundIdentifier(p)
                    if p.len() == 2
                        && crate::catalog::ident(&p[1]) == "ctid"
                        && (self.by)(Some(&crate::catalog::ident(&p[0]))) =>
                {
                    ControlFlow::Break(())
                }
                _ => ControlFlow::Continue(()),
            }
        }
    }
    let mut reads = Reads { by, depth: 0 };
    items.iter().any(|i| match i {
        SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
            e.visit(&mut reads).is_break()
        }
        _ => false,
    })
}

/// Whether a RETURNING list holds an entry whose draw turns on `ctid`: a draw beside it under a
/// CASE, a COALESCE or NULLIF, or on one side of an AND or an OR whose other side reads `ctid`, that
/// may be made or left by the row's place.
fn draw_turns_on_ctid(items: &[sqlparser::ast::SelectItem], alias: &str) -> bool {
    use sqlparser::ast::{BinaryOperator, Expr, SelectItem};
    use std::ops::ControlFlow;
    let reads = |e: &Expr| reads_ctid(&[SelectItem::UnnamedExpr(e.clone())], alias);
    let draws = |e: &Expr| {
        sqlparser::ast::visit_expressions(e, |x| match super::pipeline::draws(x) {
            false => ControlFlow::Continue(()),
            _ => ControlFlow::Break(()),
        })
        .is_break()
    };
    let turns = |e: &Expr| -> bool {
        let parts: Vec<&Expr> = match e {
            Expr::Case { .. } => vec![e],
            Expr::BinaryOp {
                op: BinaryOperator::And | BinaryOperator::Or,
                left,
                right,
            } => return (reads(left) && draws(right)) || (reads(right) && draws(left)),
            Expr::Function(f) => {
                let n = crate::catalog::object_name(&f.name).to_ascii_lowercase();
                match n.rsplit('.').next() == Some("coalesce") || n.rsplit('.').next() == Some("nullif") {
                    true => vec![e],
                    false => Vec::new(),
                }
            }
            _ => Vec::new(),
        };
        parts.into_iter().any(|p| reads(p) && draws(p))
    };
    items.iter().any(|i| match i {
        SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
            sqlparser::ast::visit_expressions(e, |x| match turns(x) {
                false => ControlFlow::Continue(()),
                _ => ControlFlow::Break(()),
            })
            .is_break()
        }
        _ => false,
    })
}

/// What marks the fields a write's rows hold `old`'s and `new`'s columns in: names no statement can
/// write.
const KEPT: char = '\u{5}';

/// What an UPDATE's value read on each row names the finder's answers by, read on the statement's
/// snapshot: this, then the answer's place among them.
pub(super) const ASKED: &str = "\u{5}asked";

/// What the finder of a write joined with its FROM or USING names the column it asks before each
/// relation of them its RETURNING reads, every column of that relation following: this, then the
/// name the relation goes by.
pub(super) const FROM_READ: &str = "\u{5}from\u{5}";

/// The relations of a write's FROM or USING its RETURNING reads, each by the name it goes by with
/// its columns and their types; and the values of them each changed row was joined with, in the
/// order its changes are kept.
pub(super) type KeptFrom = (
    Vec<(String, Vec<(String, ColumnType)>)>,
    std::collections::VecDeque<Vec<super::Value>>,
);

/// The relations of a write's FROM or USING its RETURNING reads, as its finder asked them after its
/// own answers, each after a column named for it (`FROM_READ`): each by the name it goes by with
/// its columns and their types, and each found row's values of them; none where it reads none.
/// A column holding no value takes the type the finder's question `stated` gives it, as a
/// relation's column keeps its own on an outer join's NULL side.
fn from_read(batch: &RecordBatch, stated: &[Option<ColumnType>]) -> Result<Option<KeptFrom>> {
    from_read_to(batch, batch.num_columns() - 1, stated)
}

/// `from_read` of a finder `find`'s answer, typed by what `find` states.
fn from_found(catalog: &Catalog, find: &str, batch: &RecordBatch) -> Result<Option<KeptFrom>> {
    match find.contains(FROM_READ) {
        true => from_read(batch, &stated_types(catalog, find)),
        false => Ok(None),
    }
}

/// The relations a question asked after its own columns, as `from_read` reads them, the last of
/// them ending before column `n`: an INSERT's question's (a MERGE's source) before the columns its
/// late items name, where it has any.
fn from_read_to(
    batch: &RecordBatch,
    n: usize,
    stated: &[Option<ColumnType>],
) -> Result<Option<KeptFrom>> {
    let schema = batch.schema();
    let marks: Vec<(usize, String)> = (0..n)
        .filter_map(|i| {
            let name = schema.field(i).name();
            name.strip_prefix(FROM_READ).map(|r| (i, r.to_string()))
        })
        .collect();
    if marks.is_empty() {
        return Ok(None);
    }
    let mut spans = Vec::new();
    for (k, (at, name)) in marks.iter().enumerate() {
        let end = marks.get(k + 1).map_or(n, |m| m.0);
        spans.push((name.clone(), (at + 1..end).collect::<Vec<usize>>()));
    }
    let all: Vec<usize> = spans.iter().flat_map(|(_, c)| c.iter().copied()).collect();
    let values = batch.project(&all)?;
    let mut types = answer_types(&values)?;
    // A column holding no value, or an integer the answer holds wider than the question states it,
    // of the type the question states.
    if stated.len() == batch.num_columns() {
        for (k, &c) in all.iter().enumerate() {
            let none = values.column(k).null_count() == values.num_rows();
            match stated[c] {
                Some(s) if none || s.is_integer() && types[k].is_integer() => types[k] = s,
                _ => {}
            }
        }
    }
    let mut typed = types.iter();
    let layout = spans
        .iter()
        .map(|(name, cols)| {
            let named = cols
                .iter()
                .map(|&c| (schema.field(c).name().clone(), *typed.next().expect("a type a column")))
                .collect();
            (name.clone(), named)
        })
        .collect();
    let rows = rows_of(&values)?
        .iter()
        .map(|r| r.iter().zip(&types).map(|(d, &ty)| fill::value_of(d, ty)).collect())
        .collect();
    Ok(Some((layout, rows)))
}

/// Whether an expression holds a subquery.
fn held_subquery(e: &sqlparser::ast::Expr) -> bool {
    let mut found = Vec::new();
    super::pipeline::subqueries_in(e, &mut found);
    !found.is_empty()
}

/// The field a write's row holds column `c` in: its own name for the row as the write left it,
/// marked for `old` and `new`.
fn kept_name(side: Option<&str>, c: &str) -> String {
    match side {
        None => c.to_string(),
        Some(s) => format!("{KEPT}{s}{KEPT}{c}"),
    }
}

/// Each expression of `e`, inner before outer, with how many subqueries deep it lies.
fn each_expr_deep(e: &mut sqlparser::ast::Expr, f: impl FnMut(&mut sqlparser::ast::Expr, usize)) {
    use sqlparser::ast::{Expr, Query, VisitMut, VisitorMut};
    use std::ops::ControlFlow;
    struct Deep<F> {
        f: F,
        depth: usize,
    }
    impl<F: FnMut(&mut Expr, usize)> VisitorMut for Deep<F> {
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
            (self.f)(e, self.depth);
            ControlFlow::Continue(())
        }
    }
    let _ = e.visit(&mut Deep { f, depth: 0 });
}

/// A name quoted as SQL writes one.
fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

/// A RETURNING list as a select list over a write's rows read by `alias`: `old.c` and `new.c` read
/// from their fields, `*` and `alias.*` the table's columns, `old.*` and `new.*` theirs, each item
/// named as PostgreSQL names it.
fn returning_list(
    t: &Table,
    alias: &str,
    items: &[sqlparser::ast::SelectItem],
    from: &[(String, Vec<(String, ColumnType)>)],
) -> Result<String> {
    use sqlparser::ast::{Expr, Ident, SelectItem, SelectItemQualifiedWildcardKind as Kind};
    let ident = crate::catalog::ident;
    // `old` and `new` name the rows before and after, where the table is not read by either name.
    let side_of = |name: &Ident| -> Option<&'static str> {
        match ident(name).as_str() {
            n if n == alias => None,
            "old" => Some("old"),
            "new" => Some("new"),
            _ => None,
        }
    };
    let spread = |side: Option<&str>| -> Vec<String> {
        t.own_columns()
            .iter()
            .map(|c| {
                let field = quoted(&kept_name(side, &c.name));
                format!("{}.{field} AS {}", quoted(alias), quoted(&c.name))
            })
            .collect()
    };
    // A column named by the table's schema and name, where no alias hides it, is the table's.
    let by_schema =
        |s: &Ident, tb: &Ident| crate::path::names_key(&format!("{}.{}", ident(s), ident(tb)), &t.name);
    for item in items {
        let (SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. }) = item else {
            continue;
        };
        let hidden = sqlparser::ast::visit_expressions(e, |x| match x {
            Expr::CompoundIdentifier(p) if p.len() == 3 && by_schema(&p[0], &p[1]) && ident(&p[1]) != alias => {
                std::ops::ControlFlow::Break(ident(&p[1]))
            }
            _ => std::ops::ControlFlow::Continue(()),
        });
        if let std::ops::ControlFlow::Break(tb) = hidden {
            return Err(Error::new(format!(
                "invalid reference to FROM-clause entry for table \"{tb}\"\nHINT:  Perhaps you meant \
                 to reference the table alias \"{alias}\"."
            )));
        }
    }
    // A name a column of the table or of a relation of its FROM bears.
    let named = |n: &str| {
        t.columns.iter().any(|c| c.name == n) || from.iter().any(|(_, cols)| cols.iter().any(|(c, _)| c == n))
    };
    // The whole row of `old` or `new`, of the table's own row type, NULL where that side holds none.
    let whole = |side: &str| -> Option<Expr> {
        let fields = t
            .own_columns()
            .iter()
            .map(|c| format!("{}.{}", quoted(alias), quoted(&kept_name(Some(side), &c.name))))
            .collect::<Vec<_>>()
            .join(", ");
        let row = format!("ROW({fields})::{}", crate::path::spelled(&t.name));
        let there = format!("{}.{}", quoted(alias), quoted(&kept_name(Some(side), "")));
        super::image::parse_expr(&format!("CASE WHEN {there} THEN {row} END")).ok()
    };
    // The whole row as the write left it (as it found it, for a DELETE), of the table's row type.
    let written = || -> Option<Expr> {
        let fields = t
            .own_columns()
            .iter()
            .map(|c| format!("{}.{}", quoted(alias), quoted(&c.name)))
            .collect::<Vec<_>>()
            .join(", ");
        super::image::parse_expr(&format!("ROW({fields})::{}", crate::path::spelled(&t.name))).ok()
    };
    let rewritten = |e: &Expr| -> String {
        let mut e = e.clone();
        each_expr_deep(&mut e, |x, depth| {
            // `old` or `new` bare, where no column bears the name, that side's whole row; the
            // table's name, the row the write left.
            if let Expr::Identifier(c) = &*x {
                let row = match side_of(c) {
                    Some(side) if depth == 0 && !named(&ident(c)) => whole(side),
                    None if depth == 0 && ident(c) == alias && !named(alias) => written(),
                    _ => None,
                };
                if let Some(row) = row {
                    *x = Expr::Nested(Box::new(row));
                    return;
                }
            }
            // `tableoid`, the table each row lies in, and `ctid`, the place it lies at; bare, a
            // subquery's own relation's inside it.
            let system = match &*x {
                Expr::Identifier(c) if depth == 0 => Some(ident(c)),
                Expr::CompoundIdentifier(p) if p.len() == 2 && ident(&p[0]) == alias => Some(ident(&p[1])),
                _ => None,
            };
            let system = match system.as_deref() {
                Some("tableoid") => Some(crate::hierarchy::TABLEOID),
                Some("ctid") => Some(crate::hierarchy::CTID),
                _ => None,
            };
            if let Some(system) = system {
                *x = Expr::CompoundIdentifier(vec![
                    Ident::with_quote('"', alias),
                    Ident::with_quote('"', system),
                ]);
                return;
            }
            if let Expr::CompoundIdentifier(parts) = x {
                match parts.as_slice() {
                    [q, c] => {
                        if let Some(side) = side_of(q) {
                            *x = Expr::Identifier(Ident::with_quote('"', kept_name(Some(side), &ident(c))));
                        }
                    }
                    [s, tb, c] if by_schema(s, tb) => {
                        *x = Expr::CompoundIdentifier(vec![tb.clone(), c.clone()]);
                    }
                    _ => {}
                }
            }
        });
        super::image::written(&e)
    };
    // A row's expansion of the row written, or of old's or new's, where no column bears the name:
    // its star.
    let star_of = |item: &SelectItem| -> Option<SelectItem> {
        let (SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. }) = item else {
            return None;
        };
        let n = match super::image::expanded(e)? {
            sqlparser::ast::FunctionArgExpr::QualifiedWildcard(n) => n.clone(),
            sqlparser::ast::FunctionArgExpr::Expr(x) => {
                let mut x = x;
                while let Expr::Nested(inner) = x {
                    x = inner;
                }
                let Expr::Identifier(i) = x else {
                    return None;
                };
                let named = ident(i);
                let row = named == alias || side_of(i).is_some();
                if !row || t.own_columns().iter().any(|c| c.name == named) {
                    return None;
                }
                sqlparser::ast::ObjectName::from(vec![i.clone()])
            }
            _ => return None,
        };
        Some(SelectItem::QualifiedWildcard(Kind::ObjectName(n), Default::default()))
    };
    // A relation of the write's FROM or USING, each of its columns by its own name.
    let joined = |n: &str, cols: &[(String, ColumnType)]| -> Vec<String> {
        cols.iter()
            .map(|(c, _)| format!("{}.{} AS {}", quoted(n), quoted(c), quoted(c)))
            .collect()
    };
    let of_from = |p: &sqlparser::ast::ObjectNamePart| {
        let n = p.as_ident().map(ident)?;
        from.iter().find(|(m, _)| *m == n)
    };
    let mut out = Vec::new();
    for item in items {
        let starred = star_of(item);
        let item = starred.as_ref().unwrap_or(item);
        match item {
            SelectItem::Wildcard(_) => {
                out.extend(spread(None));
                for (n, cols) in from {
                    out.extend(joined(n, cols));
                }
            }
            SelectItem::QualifiedWildcard(Kind::ObjectName(n), _) => {
                let q = crate::catalog::object_name(n);
                match n.0.as_slice() {
                    [p] if p.as_ident().and_then(side_of).is_some() => {
                        out.extend(spread(p.as_ident().and_then(side_of)))
                    }
                    _ if q == alias || q.rsplit('.').next() == Some(alias) => {
                        out.extend(spread(None))
                    }
                    [p] if of_from(p).is_some() => {
                        let (n, cols) = of_from(p).expect("a relation of its FROM");
                        out.extend(joined(n, cols));
                    }
                    _ => {
                        return Err(Error::new(format!(
                            "missing FROM-clause entry for table \"{}\"",
                            q.rsplit('.').next().unwrap_or(&q)
                        )))
                    }
                }
            }
            SelectItem::UnnamedExpr(e) => out.push(format!(
                "{} AS {}",
                rewritten(e),
                quoted(&super::pipeline::default_name(e))
            )),
            SelectItem::ExprWithAlias { expr, alias: a } => {
                out.push(format!("{} AS {}", rewritten(expr), quoted(&ident(a))))
            }
            other => return Err(Error::new(format!("RETURNING {other} is not read"))),
        }
    }
    Ok(out.join(", "))
}

/// The sequence a column's DEFAULT draws from: its identity's, or its DEFAULT's nextval.
pub(super) fn sequence_of(catalog: &Catalog, col: &crate::catalog::Column) -> Option<String> {
    if let Some(i) = &col.identity {
        return Some(i.sequence.clone());
    }
    let mut e = col.default.as_ref()?;
    while let sqlparser::ast::Expr::Nested(x) | sqlparser::ast::Expr::Cast { expr: x, .. } = e {
        e = x;
    }
    let sqlparser::ast::Expr::Function(f) = e else {
        return None;
    };
    let name = crate::catalog::object_name(&f.name).to_lowercase();
    if name != "nextval" && name != "pg_catalog.nextval" {
        return None;
    }
    let sqlparser::ast::FunctionArguments::List(l) = &f.args else {
        return None;
    };
    let mut a = match l.args.first()? {
        sqlparser::ast::FunctionArg::Unnamed(sqlparser::ast::FunctionArgExpr::Expr(a)) => a,
        _ => return None,
    };
    while let sqlparser::ast::Expr::Nested(x) | sqlparser::ast::Expr::Cast { expr: x, .. } = a {
        a = x;
    }
    let sqlparser::ast::Expr::Value(v) = a else {
        return None;
    };
    let sqlparser::ast::Value::SingleQuotedString(text) = &v.value else {
        return None;
    };
    crate::ddl::regclass(text)
        .ok()
        .filter(|n| catalog.sequence(n).is_some())
}

/// The clock a DEFAULT reads, where it reads one: now, current_timestamp, transaction_timestamp,
/// statement_timestamp or clock_timestamp.
fn clock_of(e: &sqlparser::ast::Expr) -> Option<String> {
    let mut e = e;
    while let sqlparser::ast::Expr::Nested(x) | sqlparser::ast::Expr::Cast { expr: x, .. } = e {
        e = x;
    }
    let sqlparser::ast::Expr::Function(f) = e else {
        return None;
    };
    let name = crate::catalog::object_name(&f.name).to_lowercase();
    let name = name
        .strip_prefix("pg_catalog.")
        .unwrap_or(&name)
        .to_string();
    matches!(
        name.as_str(),
        "now"
            | "current_timestamp"
            | "transaction_timestamp"
            | "statement_timestamp"
            | "clock_timestamp"
    )
    .then_some(name)
}

/// A uuid a DEFAULT hands out, where it hands one out: gen_random_uuid() and uuidv4() a version 4,
/// uuidv7() a version 7.
fn uuid_of(e: &sqlparser::ast::Expr) -> Option<Result<i128>> {
    let mut e = e;
    while let sqlparser::ast::Expr::Nested(x) | sqlparser::ast::Expr::Cast { expr: x, .. } = e {
        e = x;
    }
    let sqlparser::ast::Expr::Function(f) = e else {
        return None;
    };
    let name = crate::catalog::object_name(&f.name).to_lowercase();
    match name.strip_prefix("pg_catalog.").unwrap_or(&name) {
        "gen_random_uuid" | "uuidv4" => Some(crate::scalars::uuid_v4()),
        "uuidv7" => Some(crate::scalars::uuid_v7()),
        _ => None,
    }
}

/// The machine's clock now, in microseconds since 1970 UTC.
pub(super) fn wall_micros() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as i64)
        .unwrap_or(0)
}
/// Refuses a row a table cannot hold.
fn check(table: &Table, row: &Row) -> Result<()> {
    if row.len() != table.columns.len() {
        return Err(Error::new(format!(
            "{}: a row of {} values for {} columns",
            table.name,
            row.len(),
            table.columns.len()
        )));
    }
    for (col, d) in table.columns.iter().zip(row) {
        let what = |why: String| Error::new(format!("{}.{}: {why}", table.name, col.name));
        match (col.ty, d) {
            (_, Datum::Null) => {}
            (ColumnType::Int2, Datum::Int(v)) if i16::try_from(*v).is_err() => {
                return Err(what(format!("{v} is out of range")))
            }
            (ColumnType::Int4, Datum::Int(v)) if i32::try_from(*v).is_err() => {
                return Err(what(format!("{v} is out of range")))
            }
            (ColumnType::Text(Some(n)), Datum::Text(s)) if s.chars().count() > n as usize => {
                return Err(what(format!(
                    "is varchar({n}) and the row holds {} characters",
                    s.chars().count()
                )))
            }
            (ColumnType::Bpchar(Some(n)), Datum::Text(s)) if s.chars().count() != n as usize => {
                return Err(what(format!(
                    "is character({n}) and the row holds {} characters",
                    s.chars().count()
                )))
            }
            (ColumnType::Name, Datum::Text(s)) if s.len() > crate::strings::NAME_BYTES => {
                return Err(what(format!("is name and the row holds {} bytes", s.len())))
            }
            (ColumnType::Bit(n), Datum::Bytes(k)) if crate::strings::bits_of_key(k).0 != n => {
                return Err(what(format!(
                    "is bit({n}) and the row holds {} bits",
                    crate::strings::bits_of_key(k).0
                )))
            }
            (ColumnType::Varbit(Some(n)), Datum::Bytes(k))
                if crate::strings::bits_of_key(k).0 > n =>
            {
                return Err(what(format!(
                    "is bit varying({n}) and the row holds {} bits",
                    crate::strings::bits_of_key(k).0
                )))
            }
            (ColumnType::Numeric { precision, .. }, Datum::Int(_) | Datum::Wide(_))
                if d.wide().is_some_and(|u| {
                    u != crate::numeric::nan_units(precision)
                        && u.unsigned_abs() >= 10u128.pow(precision as u32)
                }) =>
            {
                return Err(what(format!("{d:?} has more digits than it holds")))
            }
            (ColumnType::Numeric { precision, .. }, Datum::Wide(_)) if precision > 18 => {}
            (ColumnType::NumericText(_), Datum::Text(s))
                if crate::numeric::Numeric::parse(s).is_err() =>
            {
                return Err(what(format!("'{s}' is not a numeric")))
            }
            (ColumnType::Text(_) | ColumnType::Bpchar(_) | ColumnType::Name, Datum::Text(_))
            | (ColumnType::NumericText(_), Datum::Text(_))
            | (ColumnType::Textual(_), Datum::Text(_))
            | (ColumnType::Geometric(_), Datum::Bytes(_))
            | (ColumnType::Composed(_), Datum::Compound(_))
            | (ColumnType::Bytes | ColumnType::Bit(_) | ColumnType::Varbit(_), Datum::Bytes(_)) => {
            }
            (ColumnType::Internal(t), Datum::Text(_) | Datum::Bytes(_))
                if t.copied() && t.is_bytes() == matches!(d, Datum::Bytes(_)) => {}
            (ColumnType::Uuid, Datum::Wide(_))
            | (ColumnType::Float4, Datum::Float4(_))
            | (ColumnType::Float8, Datum::Float8(_))
            | (ColumnType::Interval { .. }, Datum::Interval(_)) => {}
            (
                ColumnType::Text(_)
                | ColumnType::Bytes
                | ColumnType::Bpchar(_)
                | ColumnType::Name
                | ColumnType::Bit(_)
                | ColumnType::Varbit(_)
                | ColumnType::Uuid
                | ColumnType::Float4
                | ColumnType::Float8
                | ColumnType::Interval { .. },
                Datum::Int(_),
            )
            | (_, Datum::Text(_))
            | (_, Datum::Bytes(_))
            | (_, Datum::Wide(_))
            | (_, Datum::Float4(_))
            | (_, Datum::Float8(_))
            | (_, Datum::Compound(_))
            | (_, Datum::Interval(_)) => {
                return Err(what(format!("{d:?} is not a value of {}", col.ty.name())))
            }
            (_, Datum::Int(_)) => {}
        }
    }
    Ok(())
}

/// The keys a statement's rows are held to as each is made, as PostgreSQL's unique indexes refuse
/// a row as it is written: each unique order checked at once, against the rows before it in the
/// statement and those the table holds. One DEFERRABLE, or partial, is checked at the statement's
/// end alone.
struct RowKeys {
    orders: Vec<(usize, Vec<usize>)>,
    /// Each order's keys the statement wrote, with each row's values of them where the order
    /// holds a level under `record_image_ops`.
    seen: Vec<std::collections::HashMap<Vec<KeyValue>, Vec<Vec<Datum>>>>,
    /// Whether the table holds a row, so that a key may be held already.
    held: bool,
}

impl RowKeys {
    /// The keys checked as a statement's rows are made, none where `keyed` is not.
    fn of(snail: &Snail, t: &Table, keyed: bool) -> Result<RowKeys> {
        let mut orders: Vec<(usize, Vec<usize>)> = match keyed {
            false => Vec::new(),
            // A partitioned table's keys are each partition's, held where its rows are routed.
            true if snail.catalog.hierarchy.partitioned(&t.name).is_some() => Vec::new(),
            true => t
                .orders
                .iter()
                .enumerate()
                .filter(|(_, o)| {
                    o.unique
                        && o.predicate.is_none()
                        && !o.constraint.as_ref().is_some_and(|k| k.deferrable)
                })
                .map(|(i, o)| (i, o.levels.iter().map(|l| l.column()).collect()))
                .collect(),
        };
        // A row meets its keys as PostgreSQL puts it into its indexes, the first made first.
        orders.sort_by_key(|(i, _)| index_made(&snail.catalog, t, *i));
        let held = match orders.is_empty() {
            true => false,
            false => {
                let one = format!("SELECT 1 FROM {} LIMIT 1", crate::path::spelled(&t.name));
                snail.answer(&one, None)?.0.num_rows() > 0
            }
        };
        Ok(RowKeys {
            seen: vec![Default::default(); orders.len()],
            orders,
            held,
        })
    }

    /// Refuses a row whose key a row before it or a row the table holds holds already.
    fn check(&mut self, snail: &Snail, ti: usize, t: &Table, row: &Row) -> Result<()> {
        for ((oi, columns), seen) in self.orders.iter().zip(&mut self.seen) {
            let order = &t.orders[*oi];
            let k = key_of(t, order, row)?;
            if order.nulls_distinct && k.iter().any(KeyValue::is_null) {
                continue;
            }
            let imaged: Vec<bool> = order.opclasses.iter().map(|o| o == "record_image_ops").collect();
            let values: Vec<Datum> = columns.iter().map(|&c| row[c].clone()).collect();
            let imaged_order = crate::write::imaged(order);
            let before = seen.entry(k).or_default();
            let written = match imaged_order {
                false => !before.is_empty(),
                true => before.iter().any(|x| crate::write::images_same(t, order, x, &values)),
            };
            before.push(if imaged_order { values.clone() } else { Vec::new() });
            let shared = written
                || self.held && !snail.rows_imaged(ti, columns, &values, false, &imaged)?.is_empty();
            if shared {
                return Err(crate::write::key_shared(t, order, &values));
            }
        }
        Ok(())
    }
}

/// An INSERT's rows as its question makes them, each filled and checked, and its RETURNING read
/// where it is read as each row is made, before the next is made.
struct Each<'s> {
    snail: &'s Snail,
    table: usize,
    t: &'s Table,
    fill: Vec<Fill>,
    stated: Vec<Option<ColumnType>>,
    names: Vec<String>,
    rows: Vec<Row>,
    keys: &'s mut RowKeys,
}

impl super::relations::Taking for Each<'_> {
    fn shape(&mut self, names: &[String], types: &[Option<ColumnType>]) -> Result<()> {
        self.names = names.to_vec();
        for (c, i) in answered(&self.fill) {
            let col = &self.t.columns[c];
            let declared = types.get(i).copied().flatten();
            let from = declared.or_else(|| self.stated.get(i).copied().flatten());
            if let Some(from) = from.filter(|&from| !assignable(from, col.ty)) {
                return Err(not_assigned(col, from));
            }
        }
        Ok(())
    }

    fn row(&mut self, r: Vec<super::Value>) -> Result<()> {
        if self.rows.len() == 1 {
            self.snail.reads_its_writes(
                self.t,
                2,
                defaults_taken(self.t, std::iter::once(&self.fill)),
            )?;
        }
        let batch = super::pipeline::batch_of(&super::pipeline::Relation {
            names: self.names.clone(),
            rows: vec![r],
            order: None,
        })?;
        let types = answer_types(&batch)?;
        let a = rows_of(&batch)?.pop().expect("the row handed");
        // The DEFAULTs the question does not draw, drawn for this row on the statement's tab.
        let mut drawn: HashMap<String, std::collections::VecDeque<i64>> = HashMap::new();
        for (c, f) in self.fill.iter().enumerate() {
            if !matches!(f, Fill::Default) || self.t.columns[c].generated.is_some() {
                continue;
            }
            if let Some(s) = sequence_of(&self.snail.catalog, &self.t.columns[c]) {
                let v = super::sequences::defaults(&s, 1)
                    .ok_or_else(|| Error::new("a statement's row drawn on no tab"))??;
                drawn.entry(s).or_default().extend(v);
            }
        }
        let row = self
            .snail
            .row_filled(self.t, self.fill.clone(), &a, &types, &mut drawn)?;
        self.keys.check(self.snail, self.table, self.t, &row)?;
        if self.names.iter().any(|n| n.starts_with(FROM_READ)) {
            self.snail
                .kept_from_stated(&batch, batch.num_columns(), &self.stated)?;
        }
        self.snail.return_made(&row)?;
        self.rows.push(row);
        Ok(())
    }
}

/// An INSERT's rows as its question makes them, each its answer and the types it was answered in,
/// to be filled once the question ends or stops at an error.
struct Gathered<'s> {
    t: &'s Table,
    fill: &'s [Fill],
    stated: Vec<Option<ColumnType>>,
    names: Vec<String>,
    rows: Vec<(Row, Vec<ColumnType>)>,
}

impl super::relations::Taking for Gathered<'_> {
    fn shape(&mut self, names: &[String], types: &[Option<ColumnType>]) -> Result<()> {
        self.names = names.to_vec();
        for (c, i) in answered(self.fill) {
            let col = &self.t.columns[c];
            let declared = types.get(i).copied().flatten();
            let from = declared.or_else(|| self.stated.get(i).copied().flatten());
            if let Some(from) = from.filter(|&from| !assignable(from, col.ty)) {
                return Err(not_assigned(col, from));
            }
        }
        Ok(())
    }

    fn row(&mut self, r: Vec<super::Value>) -> Result<()> {
        let batch = super::pipeline::batch_of(&super::pipeline::Relation {
            names: self.names.clone(),
            rows: vec![r],
            order: None,
        })?;
        let types = answer_types(&batch)?;
        let a = rows_of(&batch)?.pop().expect("the row handed");
        self.rows.push((a, types));
        Ok(())
    }
}

/// Whether 18.6's planner makes an INSERT's question part of the INSERT's own plan, each row's
/// values and DEFAULTs in the table's columns' order: one SELECT that groups, sorts, cuts, folds,
/// returns each row once and makes a set or a window in none, calling nothing volatile in its
/// select list.
fn flattened(catalog: &Catalog, question: &str) -> bool {
    use sqlparser::ast::{GroupByExpr, SelectItem, SetExpr, Statement as Sql};
    let Ok(parsed) = super::image::parse_sql(question) else {
        return false;
    };
    let [Sql::Query(q)] = parsed.as_slice() else {
        return false;
    };
    let SetExpr::Select(s) = q.body.as_ref() else {
        return false;
    };
    let plain = q.with.is_none()
        && q.order_by.is_none()
        && q.limit_clause.is_none()
        && q.fetch.is_none()
        && q.locks.is_empty()
        && s.distinct.is_none()
        && s.having.is_none()
        && s.named_window.is_empty()
        && matches!(&s.group_by, GroupByExpr::Expressions(v, m) if v.is_empty() && m.is_empty());
    plain
        && !super::pipeline::aggregates(s)
        && s.projection.iter().all(|i| match i {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                !super::pipeline::folds_or_makes_sets(e)
                    && !super::outputs::calls_volatile(e, catalog.release)
            }
            _ => true,
        })
}

/// The values a statement's DEFAULTs draw from each sequence, a row at a time as its rows are
/// filled: on the statement's tab where it runs on one; else from the file as each row takes them,
/// those the session holds first, an advance each time they are spent (`Snail::draw`).
struct Defaults {
    /// Each column's sequence, where its DEFAULT draws from one.
    seqs: Vec<Option<String>>,
    on_tab: bool,
}

impl Defaults {
    /// The values one row's DEFAULTs take, each drawn on the tab or by `more`.
    fn row(
        &self,
        r: &[Fill],
        more: &mut dyn FnMut(&str) -> Result<i64>,
    ) -> Result<HashMap<String, std::collections::VecDeque<i64>>> {
        let mut out: HashMap<String, std::collections::VecDeque<i64>> = HashMap::new();
        for (f, s) in r.iter().zip(&self.seqs) {
            let (Fill::Default, Some(s)) = (f, s) else {
                continue;
            };
            let v = match self.on_tab {
                true => super::sequences::defaults(s, 1)
                    .ok_or_else(|| Error::new("a statement's row drawn on no tab"))??
                    .remove(0),
                false => more(s)?,
            };
            out.entry(s.clone()).or_default().push_back(v);
        }
        Ok(out)
    }
}

/// A WITH's INSERT a statement that draws holds for its question, each row made as one of its
/// readers reaches it, as 18.6's write in a WITH hands each row up: its question's items that draw
/// read on it, filled, its DEFAULTs drawn on the statement's tab, checked and its keys checked, and
/// its RETURNING read on it; its changes kept for the statement's end.
struct Inserting {
    table: usize,
    source: Option<Source>,
    rows: Vec<(Vec<Fill>, Row, Vec<ColumnType>)>,
    computed: Vec<(Vec<Fill>, Option<String>)>,
    /// Its question's items that draw, left out of its rows and read on each as it is reached: the
    /// question as `Late` holds it, and its answer's types and stated types.
    late: Option<(Late, Vec<ColumnType>, Vec<Option<ColumnType>>)>,
    /// The relations its RETURNING reads beside the row (a MERGE's source), each row's values.
    from: Option<KeptFrom>,
    at: usize,
    keys: Option<RowKeys>,
    returning: Option<(Statement, String, Vec<sqlparser::ast::SelectItem>)>,
    changes: std::rc::Rc<std::cell::RefCell<Vec<Change>>>,
}

impl super::pulled::Making for Inserting {
    fn next(&mut self, snail: &Snail) -> Result<Option<Vec<super::Value>>> {
        let t = &snail.catalog.tables[self.table];
        if let Some(source) = self.source.take() {
            match source {
                Source::Values(rows) => {
                    self.rows = rows
                        .into_iter()
                        .map(|r| {
                            let r: Vec<Fill> = r.into_iter().map(Fill::Literal).collect();
                            (r, Row::new(), Vec::new())
                        })
                        .collect();
                }
                Source::Filled(rows) => {
                    self.rows = rows.into_iter().map(|r| (r, Row::new(), Vec::new())).collect();
                }
                Source::Computed(rows) => {
                    snail.computed_typed(t, &rows)?;
                    self.computed = rows;
                }
                Source::Select { question, fill } | Source::Query { question, fill } => {
                    given_refused(t, std::iter::once(&fill))?;
                    // Its rows made whole drawing nothing, each row's drawing items read as the row
                    // is reached, as 18.6's scan hands each row up through the projection that
                    // draws; where any other part of it draws, made whole.
                    let late = late_items(&snail.catalog, &question, true, true)?;
                    let asked = late.as_ref().map_or(question.as_str(), |(q, _, _)| q.as_str());
                    let (batch, _) = snail.answer(asked, None)?;
                    let typed = assigned_types(
                        &snail.catalog,
                        asked,
                        &batch,
                        self.table,
                        &answered(&fill),
                        false,
                    )?;
                    let stated = stated_types(&snail.catalog, asked);
                    if asked.contains(FROM_READ) {
                        let end = batch.num_columns() - late.as_ref().map_or(0, |(_, _, r)| r.len());
                        self.from = from_read_to(&batch, end, &stated)?;
                    }
                    self.late = late.map(|l| (l, typed.clone(), stated));
                    self.rows = rows_of(&batch)?
                        .into_iter()
                        .map(|a| (fill.clone(), a, typed.clone()))
                        .collect();
                }
            }
            given_refused(t, self.rows.iter().map(|(r, _, _)| r))?;
            self.keys = Some(RowKeys::of(snail, t, true)?);
        }
        let (fill, answer, types) = match self.computed.get(self.at) {
            Some((r, q)) => match q {
                // A VALUES row's question asked as its row is reached.
                Some(q) => {
                    let (batch, _) = snail.answer(q, None)?;
                    let given = answered(r);
                    let types =
                        assigned_types(&snail.catalog, q, &batch, self.table, &given, false)?;
                    let a = rows_of(&batch)?
                        .into_iter()
                        .next()
                        .ok_or_else(|| Error::new("a VALUES row's question answers its row"))?;
                    (r.clone(), a, types)
                }
                None => (r.clone(), Row::new(), Vec::new()),
            },
            None => match self.rows.get(self.at) {
                Some(row) => row.clone(),
                None => return Ok(None),
            },
        };
        let row = self.at;
        self.at += 1;
        let (answer, types) = match &self.late {
            Some(((_, late, refs), typed, stated)) => {
                let read = LateRead {
                    list: late
                        .iter()
                        .map(|(_, e)| format!("({e})"))
                        .collect::<Vec<_>>()
                        .join(", "),
                    late,
                    refs,
                    types: typed,
                    stated,
                    width: typed.len() - refs.len(),
                };
                snail.late_row(&read, &answer)?
            }
            None => (answer, types),
        };
        // The DEFAULTs it takes, drawn on the statement's tab as its row is made.
        let mut drawn: HashMap<String, std::collections::VecDeque<i64>> = HashMap::new();
        for (c, f) in fill.iter().enumerate() {
            if !matches!(f, Fill::Default) || t.columns[c].generated.is_some() {
                continue;
            }
            if let Some(s) = sequence_of(&snail.catalog, &t.columns[c]) {
                let v = super::sequences::defaults(&s, 1)
                    .ok_or_else(|| Error::new("a statement's row drawn on no tab"))??;
                drawn.entry(s).or_default().extend(v);
            }
        }
        let made = snail.row_filled(t, fill, &answer, &types, &mut drawn)?;
        if let Some(keys) = self.keys.as_mut() {
            keys.check(snail, self.table, t, &made)?;
        }
        self.changes.borrow_mut().push(Change::Insert(made.clone()));
        let Some((write, alias, items)) = &self.returning else {
            return Ok(Some(Vec::new()));
        };
        if let Some((layout, values)) = &self.from {
            let mut kept = snail.kept_from.borrow_mut();
            kept.0 = layout.clone();
            kept.1.push_back(values[row].clone());
        }
        let b = snail.returned(write, alias, items, vec![Change::Insert(made)])?;
        let types = answer_types(&b)?;
        Ok(Some(match rows_of(&b)?.into_iter().next() {
            Some(r) => r
                .iter()
                .zip(&types)
                .map(|(d, &ty)| fill::value_of(d, ty))
                .collect(),
            None => Vec::new(),
        }))
    }
}

/// A WITH's UPDATE or DELETE a statement that draws holds for its question: its rows found whole on
/// the statement's snapshot as its first is reached, each then changed as a reader reaches it, as
/// 18.6's write in a WITH hands each row up: its values set, its DEFAULTs drawn on the statement's
/// tab, checked, and its RETURNING row read; its changes kept for the statement's end.
struct Changing {
    write: Statement,
    found: Option<ChangingRows>,
    at: usize,
    returning: Option<(Statement, String, Vec<sqlparser::ast::SelectItem>)>,
    changes: std::rc::Rc<std::cell::RefCell<Vec<Change>>>,
}

/// The rows a `Changing` found, each with its place in the finder's answer, the finder's answers
/// after the row's columns and their types, and the name the finder reads the table by; and the
/// values of its FROM's or USING's relations its RETURNING reads, each row's.
struct ChangingRows {
    old: Vec<(Row, usize)>,
    asked: Option<(Vec<ColumnType>, Vec<Row>)>,
    by: String,
    from: Option<KeptFrom>,
}

impl super::pulled::Making for Changing {
    fn next(&mut self, snail: &Snail) -> Result<Option<Vec<super::Value>>> {
        let (table, find, sets): (usize, &str, Vec<(usize, Fill)>) = match &self.write {
            Statement::Delete { table, find } => (*table, find, Vec::new()),
            Statement::Set { table, find, sets } => (*table, find, sets.clone()),
            Statement::Update { table, find, sets } => (
                *table,
                find,
                sets.iter().map(|(c, d)| (*c, Fill::Literal(d.clone()))).collect(),
            ),
            _ => {
                return Err(Error::new(
                    "a write in WITH that changes rows is an UPDATE or a DELETE",
                ))
            }
        };
        let t = &snail.catalog.tables[table];
        if self.found.is_none() {
            let (_, by) = finder_relation(find)?;
            let (batch, _) = snail.answer(find, None)?;
            let stored = t.columns.iter().filter(|c| !c.is_virtual()).count();
            let n = batch.num_columns();
            let asked = match n > stored + 1 {
                true => {
                    let values = batch.project(&(stored..n - 1).collect::<Vec<_>>())?;
                    Some((answer_types(&values)?, rows_of(&values)?))
                }
                false => None,
            };
            let rows = found_rows(t, &stored_of(t, &batch)?)?;
            let old = met_once(t, &batch)?
                .into_iter()
                .map(|i| (rows[i].clone(), i))
                .collect();
            let from = from_found(&snail.catalog, find, &batch)?;
            self.found = Some(ChangingRows {
                old,
                asked,
                by,
                from,
            });
        }
        let found = self.found.as_ref().expect("its rows found");
        let Some((o, i)) = found.old.get(self.at).cloned() else {
            return Ok(None);
        };
        self.at += 1;
        let change = match self.write {
            Statement::Delete { .. } => Change::Delete(o),
            _ => {
                let mut n = o.clone();
                let mut drawn: HashMap<String, std::collections::VecDeque<i64>> = HashMap::new();
                for (c, f) in &sets {
                    let col = &t.columns[*c];
                    n[*c] = match f {
                        Fill::Literal(d) => d.clone(),
                        Fill::Expression(text) => {
                            let e = super::image::parse_expr(text)?;
                            let e = match t.name.rsplit('.').next() == Some(found.by.as_str()) {
                                true => fill::by_its_name(t, &e, &found.by),
                                false => super::spelled::expr_written(&e),
                            };
                            match (text.contains(ASKED), &found.asked) {
                                // Beside the finder's answers its row reads by their places.
                                (true, Some((types, values))) => {
                                    let beside: Vec<(String, ColumnType)> = types
                                        .iter()
                                        .enumerate()
                                        .map(|(k, ty)| (format!("{ASKED}{k}"), *ty))
                                        .collect();
                                    let read: Vec<super::Value> = values[i]
                                        .iter()
                                        .zip(types)
                                        .map(|(d, &ty)| fill::value_of(d, ty))
                                        .collect();
                                    let typed = fill::set_typed_beside(t, &e, &found.by, &beside)?;
                                    fill::set_to_reading(
                                        t,
                                        &o,
                                        *c,
                                        &e,
                                        &found.by,
                                        &typed,
                                        snail,
                                        (&beside, &read),
                                    )?
                                }
                                _ => {
                                    let typed = fill::set_typed(t, &e, &found.by)?;
                                    fill::set_to(t, &o, *c, &e, &found.by, &typed)?
                                }
                            }
                        }
                        Fill::Answer(k) => {
                            let (types, values) =
                                found.asked.as_ref().ok_or_else(|| Error::new("values asked"))?;
                            fill::assign(values[i][*k].clone(), types[*k], col.ty, &col.name)?
                        }
                        Fill::Default => {
                            if let Some(s) = sequence_of(&snail.catalog, col) {
                                let v = super::sequences::defaults(&s, 1).ok_or_else(|| {
                                    Error::new("a statement's row drawn on no tab")
                                })??;
                                drawn.entry(s).or_default().extend(v);
                            }
                            snail.default_of(t, *c, &mut drawn)?
                        }
                        _ => {
                            return Err(Error::new(
                                "a list of columns set from one sub-SELECT in a WITH's UPDATE of a \
                                 statement that draws is not read",
                            ))
                        }
                    };
                }
                fill::generate(t, &mut n)?;
                fill::check_domains_reading(&snail.catalog.domains, t, &n, Some(snail))?;
                snail.bounds_held(t, &[&n])?;
                fill::check_reading(t, &n, Some(snail))?;
                fill::without_overlaps(t, &n)?;
                Change::Replace(o, n)
            }
        };
        self.changes.borrow_mut().push(change.clone());
        let Some((write, alias, items)) = &self.returning else {
            return Ok(Some(Vec::new()));
        };
        if let Some((layout, values)) = &found.from {
            let mut kept = snail.kept_from.borrow_mut();
            kept.0 = layout.clone();
            kept.1.push_back(values[i].clone());
        }
        let b = snail.returned(write, alias, items, vec![change])?;
        Ok(Some(super::pulled::values_of(&b)?.into_iter().next().unwrap_or_default()))
    }
}

impl Snail {
    /// Runs one statement that writes, or begins or ends a transaction. Outside a transaction a
    /// statement commits; inside one, its pages wait for the COMMIT, and its rows are what the
    /// transaction's later statements read.
    pub fn execute(&mut self, sql: &str) -> Result<Done> {
        self.executed_given(sql, &[])
    }

    /// Runs one statement with its parameters, `$1` and on, each given as text, read as a quoted
    /// literal is, by its context, or as NULL (`Param`). A question among the statements is
    /// answered as `ask_with` answers it, its answer in what it did. What PostgreSQL warns of a
    /// time type's precision past 6 as it reads the statement comes before what it says as it runs
    /// it.
    pub fn execute_with<P: super::Param>(&mut self, sql: &str, params: &[P]) -> Result<Done> {
        self.executed_given(sql, &super::given(params))
    }

    /// A statement run as `execute_with` runs it, its parameters as the round reads them. A table
    /// its question makes is made as `made` makes it, a materialized view's rows made again as
    /// `refreshed` makes them, a MERGE run as `merged` runs it, and a CALL as `called` runs it.
    fn executed_given(&mut self, sql: &str, params: &[Option<String>]) -> Result<Done> {
        // Each table's row type, as the statement's expressions read it by the table's name.
        let _rows = super::handed::rows_of(&self.catalog);
        let _shown = self.showing(sql);
        // A WITH holding a write below the top level, refused before any table is read through,
        // its names found along the session's search path.
        {
            let _zoned = self.in_zone();
            super::statement::nested_writes_refused(&self.catalog, sql)?;
        }
        // Each name found along the session's search path.
        let (through, split) = {
            let _zoned = self.in_zone();
            let merge = sql.trim_start().get(..5).is_some_and(|w| w.eq_ignore_ascii_case("merge"));
            match crate::hierarchy::with_per_table(&self.catalog, sql) {
                // A WITH's UPDATE or DELETE of a table heading others, one on each table under it.
                Some((roots, written)) => (None, Some((roots, vec![written]))),
                // A MERGE's writes and its questions, each read through as it is made (`merged`).
                None if merge => (None, None),
                None => {
                    let through = crate::hierarchy::through_split(&self.catalog, sql)?;
                    let split = crate::hierarchy::per_table(
                        &self.catalog,
                        through.as_deref().unwrap_or(sql),
                    )
                    .map(|(root, statements)| (vec![root], statements));
                    (through, split)
                }
            }
        };
        let sql = through.as_deref().unwrap_or(sql);
        // An UPDATE or a DELETE of a table heading others runs on each table under it.
        if let Some((roots, statements)) = split {
            return self.written_per_table(&roots, statements, params);
        }
        // The session's TEMP objects lie in a snail of their own, which a statement making the
        // first of them makes: from then on its statements run across this one and it.
        if self.across.is_some() || self.makes_temp(sql) {
            return self.across_temp(|s| s.execute_given(sql, params));
        }
        if let Some(d) = super::temp::discarded(sql) {
            return self.discarded_alone(d?);
        }
        if let Some(call) = super::own::call::read(sql) {
            return self.called(call?, params);
        }
        if let Some(made) = super::made::read(sql)? {
            return self.made(made, params);
        }
        if let Some(r) = super::made::refresh_read(sql)? {
            if self.aborted {
                return Err(Error::new(ABORTED));
            }
            let done = self.refreshed(r);
            if done.is_err() && self.begun.is_some() && !self.aborted {
                self.failed()?;
            }
            return done;
        }
        // Its target found along the session's search path.
        let merged = {
            let _zoned = self.in_zone();
            super::merged::read(&self.catalog, sql)?
        };
        if let Some(merged) = merged {
            return self.merged(merged, params);
        }
        // A write its rules act on, rewritten by them.
        let replica = self.replica_role();
        let read = {
            let _zoned = self.in_zone();
            super::ruled::read(&self.catalog, sql, replica)
        };
        let ruled = match read {
            Err(e) if self.begun.is_some() && !self.aborted && self.ruling.is_empty() => {
                self.failed()?;
                return Err(e);
            }
            r => r?,
        };
        if let Some(r) = ruled {
            return self.ruled(r, params);
        }
        // A WITH whose writes rules act on, each rewritten by them.
        match self.ruled_with(sql, params) {
            Err(e) if self.begun.is_some() && !self.aborted && self.ruling.is_empty() => {
                self.failed()?;
                return Err(e);
            }
            Err(e) => return Err(e),
            Ok(Some(done)) => return Ok(done),
            Ok(None) => {}
        }
        // A write on a view its INSTEAD OF triggers take.
        let instead = {
            let _zoned = self.in_zone();
            super::ruled::instead(&self.catalog, sql)
        };
        let instead = match instead {
            Err(e) if self.begun.is_some() && !self.aborted && self.ruling.is_empty() => {
                self.failed()?;
                return Err(e);
            }
            r => r?,
        };
        if let Some(r) = instead {
            return self.instead_fired(r, params);
        }
        let mut done = {
            let _ruling = crate::ddl::rules::ruling(replica, false);
            self.executed_with(sql, params)?
        };
        let warned = super::spelled::precisions_reduced(&self.catalog.functions, sql);
        done.notices.splice(0..0, warned);
        Ok(done)
    }

    /// A statement run as `execute_with` runs it, without what PostgreSQL warns as it reads it: a
    /// prepared statement's, read where it was prepared.
    pub(super) fn executed_with(&mut self, sql: &str, params: &[Option<String>]) -> Result<Done> {
        if self.writer.is_none() {
            return Err(Error::new(
                "this snail was opened to read; open it to write",
            ));
        }
        self.pulled = false;
        let _writing = super::own::writing::writing(true);
        // The clock now() reads is the transaction's, begun at BEGIN or with a statement alone, and
        // so is a literal's `now` from the statement's first word.
        let at = wall_micros();
        self.clock.1 = at;
        if self.begun.is_none() {
            self.clock.0 = at;
        }
        // In a transaction of one snapshot a statement names as committed, before anything reads
        // its names; a question does as its round begins.
        if !self.aborted && names_relations(sql) && !asks(sql) {
            if let Err(e) = self.named_as_committed() {
                self.failed()?;
                return Err(e);
            }
            // At READ COMMITTED it names as committed when its round renews, which is before it is
            // read where another's commit moved the catalog.
            if let Err(e) = self.renewed_where_declared_since() {
                if self.begun.is_some() {
                    self.failed()?;
                }
                return Err(e);
            }
        }
        let _handed = super::handed::holding(&self.functions);
        let _own = super::own::holding(&self.catalog);
        let _clocked = crate::scalars::clocked(self.clock.0, self.clock.1);
        let _zoned = self.in_zone();
        let _securing = super::policed::securing(self.row_security());
        let _named = crate::oids::named(self.catalog.oids.clone());
        let _deparsing = crate::deparse::holding(&self.catalog, sql);
        let _configs = crate::tsearch::holding(&self.catalog.ts_configs);
        let _standing =
            super::sequences::standing(&self.catalog, sql, || self.sequences_newest())?;
        let _drawing = super::prng::lending(&self.drawing);
        let _timing = self.timing();
        let written_out;
        let text = match params.is_empty() {
            true => sql,
            false => {
                written_out = statement::with_params(sql, params)?;
                written_out.as_str()
            }
        };
        // A statement refused fails its transaction, as one that fails as it runs does.
        if !self.aborted {
            if let Err(e) = self.parameters_read(sql, params) {
                if self.begun.is_some() {
                    self.failed()?;
                }
                return Err(e);
            }
        }
        // WHERE CURRENT OF a cursor finds the row it stands on by the table's key.
        let current;
        let text = match super::cursor::mentions_current_of(text) {
            true => match self.current_of(text) {
                Ok(t) => {
                    current = t;
                    current.as_str()
                }
                Err(e) => {
                    if self.begun.is_some() && !self.aborted {
                        self.failed()?;
                    }
                    return Err(e);
                }
            },
            false => text,
        };
        let st = match statement::parse(&self.catalog, text) {
            Ok(st) => st,
            // In a failed transaction only a statement's grammar is read before it is refused,
            // as PostgreSQL reads no name of it.
            Err(e) if self.aborted && e.sqlstate() != Some("42601") => {
                return Err(Error::new(ABORTED))
            }
            Err(e) => {
                if self.begun.is_some() && !self.aborted {
                    self.failed()?;
                }
                return Err(e);
            }
        };
        // A transaction one of whose statements failed takes no statement but its end, which rolls
        // it back, or a ROLLBACK TO one of its savepoints, as PostgreSQL does.
        if self.aborted {
            match st {
                Statement::Commit | Statement::Rollback => {
                    if let Some((began, _)) = self.begun.take() {
                        self.root = began;
                    }
                    self.abandon()?;
                    self.aborted = false;
                    self.ended(false);
                    self.let_go_ended()?;
                    return Ok(Done {
                        statement: "ROLLBACK",
                        generation: self.root.generation,
                        ..Default::default()
                    });
                }
                Statement::Session(
                    super::session::Said::RollbackTo { .. } | super::session::Said::Chain { .. },
                ) => {}
                _ => return Err(Error::new(ABORTED)),
            }
        }
        if let Statement::Question { .. } = st {
            // One calling a body that writes runs as the transaction's, its calls' writes staged.
            if super::own::writing::calls_writing(&self.catalog, text) {
                return self.answered_writing(sql, params);
            }
            return self.answered(sql, params);
        }
        if let Statement::Session(said) = st {
            return self.said(said, sql);
        }
        // One whose own expressions call a body that writes runs each call as the transaction's own
        // as it reaches it.
        if !super::own::writing::calling()
            && matches!(
                st,
                Statement::Insert { .. }
                    | Statement::Update { .. }
                    | Statement::Delete { .. }
                    | Statement::Set { .. }
                    | Statement::Returning { .. }
                    | Statement::Checked { .. }
                    | Statement::Writes { .. }
            )
            && super::own::writing::calls_writing(&self.catalog, text)
        {
            return self.written_calling(sql, params);
        }
        // A write reading a materialized view whose rows are not made is refused before it runs.
        if !matches!(st, Statement::Declare { .. } | Statement::Truncate { .. }) {
            if let Err(e) = super::made::unpopulated_read(&self.catalog, text) {
                if self.begun.is_some() {
                    self.failed()?;
                }
                return Err(e);
            }
        }
        // A transaction READ ONLY takes no write, in PostgreSQL's words.
        let begun = self.begun.is_some();
        if self.levels.read_only(begun) {
            let what = match st.written() {
                Statement::Writes { writes, .. } => writes.first().map(|(_, w)| w.kind()),
                Statement::Insert { .. } => Some("INSERT"),
                Statement::Update { .. } | Statement::Set { .. } => Some("UPDATE"),
                Statement::Delete { .. } => Some("DELETE"),
                Statement::Truncate { .. } => Some("TRUNCATE TABLE"),
                Statement::Declare { kind, .. } => Some(*kind),
                _ => None,
            };
            if let Some(what) = what {
                if begun {
                    self.failed()?;
                }
                return Err(Error::new(format!(
                    "cannot execute {what} in a read-only transaction"
                )));
            }
        }
        if let Some(e) = super::across::crossing_unheld(&self.catalog, &st) {
            if begun {
                self.failed()?;
            }
            return Err(e);
        }
        let writes = !matches!(
            st,
            Statement::Begin
                | Statement::Commit
                | Statement::Rollback
                | Statement::Isolation { .. }
        );
        let snapshot = writes
            && !matches!(
                st,
                Statement::Setting { .. } | Statement::Constraints { .. }
            );
        // Each statement reads what was committed when it began; in a transaction, with the
        // transaction's own changes in place (PostgreSQL's READ COMMITTED). At SERIALIZABLE the first
        // that reads takes the transaction's snapshot, its marks with it.
        let read_on = self.root.catalog_named();
        if snapshot && self.levels.serializable(begun) {
            if let Err(e) = self.serial_snapshot(begun) {
                self.failed()?;
                return Err(e);
            }
            self.held = begun;
        } else if self.begun.is_none() {
            self.renew()?;
        } else if self.begun.is_some() && writes && !self.held {
            // A table under a split statement reads on the root its first table read.
            match self.split.clone().flatten() {
                Some(root) => self.split_on(&root)?,
                None => {
                    self.renew_in_transaction()?;
                }
            }
            if matches!(self.split, Some(None)) {
                self.split = Some(Some(self.root.clone()));
            }
            // At REPEATABLE READ, the generation the first read takes is the transaction's.
            self.held = self.levels.repeatable(true)
                && !matches!(
                    st,
                    Statement::Setting { .. } | Statement::Constraints { .. }
                );
        }
        // Where another's DDL committed after it was read and before its round renewed, it is read
        // again on the catalog as committed.
        let st = match self.root.catalog_named() == read_on {
            true => st,
            false => match statement::parse(&self.catalog, text) {
                Ok(again) => again,
                Err(e) => {
                    self.failed()?;
                    return Err(e);
                }
            },
        };
        self.rounds += 1;
        let (read0, written0, reused0) = (self.reader.pages_read(), self.written(), self.reused);
        let mut done = Done {
            statement: st.kind(),
            ..Default::default()
        };
        let _prepared = super::prepared::viewing(&self.session.prepared);
        let viewing = super::settings::viewing(self.settings_view());
        // A statement alone's RETURNING whose list reads `ctid`, read once its commit lays
        // its rows out.
        let mut relaid = None;
        let changed = match st {
            Statement::Setting { .. } => false,
            Statement::Begin
            | Statement::Isolation {
                at: statement::Isolated::Begin,
                ..
            } => {
                let modes = match st {
                    Statement::Isolation { modes, .. } => modes,
                    _ => Default::default(),
                };
                // BEGIN in a transaction warns and goes on, its modes set for the transaction, as
                // PostgreSQL's does.
                if self.begun.is_some() {
                    done.notices
                        .push("WARNING:  there is already a transaction in progress".into());
                    if modes != Default::default() {
                        let sub = !self.savepoints.is_empty();
                        if let Err(e) =
                            self.levels
                                .set(modes, statement::Isolated::Transaction, true, sub)
                        {
                            self.failed()?;
                            return Err(e);
                        }
                    }
                    done.generation = self.root.generation;
                    return Ok(done);
                }
                if modes.level == Some(statement::Isolation::Serializable) {
                    self.serial_allowed(true)?;
                }
                self.begun = Some((self.root.clone(), false));
                self.levels.begin(modes);
                false
            }
            // Modes named for the transaction or the session; a level changed after the
            // transaction's first read fails the transaction, as PostgreSQL's does.
            Statement::Isolation { modes, at } => {
                let begun = self.begun.is_some();
                let set = (if modes.level == Some(statement::Isolation::Serializable) {
                    self.serial_allowed(at == statement::Isolated::Transaction && begun)
                } else {
                    Ok(())
                })
                .and_then(|_| {
                    self.levels
                        .set(modes, at, begun, !self.savepoints.is_empty())
                });
                if let Err(e) = set {
                    self.aborted = begun;
                    return Err(e);
                }
                false
            }
            Statement::Commit if self.begun.is_none() => {
                done.notices
                    .push("WARNING:  there is no transaction in progress".into());
                false
            }
            Statement::Rollback if self.begun.is_none() => {
                done.notices
                    .push("WARNING:  there is no transaction in progress".into());
                false
            }
            Statement::Commit => {
                // The foreign keys deferred to the commit are checked on the newest root, and a
                // transaction of one snapshot's rows written there; one that fails rolls the
                // transaction back, as PostgreSQL's COMMIT does.
                if let Err(e) = self.commit_checked() {
                    let (began, _) = self.begun.take().expect("a transaction begun");
                    self.root = began;
                    self.ended(false);
                    self.abandon()?;
                    return Err(e);
                }
                let (_, changed) = self.begun.take().expect("a transaction begun");
                self.ended(true);
                changed
            }
            Statement::Rollback => {
                let (root, _) = self
                    .begun
                    .take()
                    .ok_or_else(|| Error::new("no transaction is begun"))?;
                self.root = root;
                self.ended(false);
                self.abandon()?;
                false
            }
            mut st => {
                // A snail marked a replica takes writes from the applier presenting its source
                // alone.
                if !matches!(st, Statement::Constraints { .. }) {
                    if let Err(e) = self.writes_marked(&self.root) {
                        self.failed()?;
                        return Err(e);
                    }
                }
                // A statement that reads and writes takes the transaction's first snapshot; SET
                // CONSTRAINTS takes none.
                if self.begun.is_some() && !matches!(st, Statement::Constraints { .. }) {
                    self.levels.read();
                }
                // Its constants folded before any row is read, as PostgreSQL's planner folds them.
                if matches!(
                    st,
                    Statement::Insert { .. }
                        | Statement::Update { .. }
                        | Statement::Delete { .. }
                        | Statement::Set { .. }
                        | Statement::Returning { .. }
                        | Statement::OnConflict { .. }
                        | Statement::Checked { .. }
                        | Statement::Writes { .. }
                ) {
                    if let Err(e) = super::folded::folded(&self.catalog, text, Some(&*self)) {
                        self.failed()?;
                        return Err(e);
                    }
                }
                self.touched = Touched::default();
                let mark = self.mark();
                // A page it stages and replaces itself is dropped as it is replaced.
                let _staging =
                    StatementStaged::begin(super::own::writing::outermost().then_some(mark.staged));
                // The rows the statement found when it began, which it keeps to if it runs again.
                let mut found = None;
                // A statement that calls the sequence functions runs on a tab, as does an INSERT
                // whose VALUES draws its DEFAULTs inside its question, or one in WITH drawing its
                // DEFAULTs; a run that owes the file is undone, its calls replayed on the file, and
                // the statement runs again over what they came to.
                let drawn = drawn_in_its_question(&st) || with_draws_defaults(&self.catalog, &st);
                let runs = match drawn {
                    true => self.runs().map(Some),
                    false => self.sequence_runs(text),
                };
                let mut runs = match runs {
                    Ok(r) => r,
                    Err(e) => {
                        self.failed()?;
                        return Err(e);
                    }
                };
                // Each run draws from where the statement began; a statement that draws takes its
                // parts from the top a row at a time.
                let began = self.drawing.stands();
                self.pulled = text_draws(text) || with_draws_defaults(&self.catalog, &st);
                // An INSERT's WITH queries that draw, each a step the statement holds across its
                // parts.
                let withs = match self.pulled {
                    true => super::spelled::scanned(text, self.catalog.release)
                        .and_then(|s| super::spelled::spelled(&s).map(|s| s.to_string()))
                        .map(|s| super::pulled::drawing_withs(&s))
                        .unwrap_or_default(),
                    false => Vec::new(),
                };
                // Read again where it met another writer's commit: the newest root, as it holds
                // the tables the statement writes.
                let mut newest: Option<Root> = None;
                let mut _kept = None;
                self.wrote.clear();
                // Its finder's answer kept as it first found it, where it may be: run again, only
                // the rows a commit met are read again.
                self.found_answer = (!drawn)
                    .then(|| keeps_its_answer(&self.catalog, &st, text))
                    .flatten()
                    .map(|table| FoundAnswer {
                        table,
                        batch: None,
                        changed: None,
                        staged: mark.staged,
                        renewed: None,
                        newest: None,
                        first: None,
                        again: None,
                        draws: runs.is_some(),
                    });
                loop {
                    self.stale = false;
                    self.drawing.put_back(began);
                    let tabbing = runs.as_ref().map(|r| self.tab_for(r));
                    let _round =
                        (!withs.is_empty()).then(|| self.entered_round(&self.reader.room()));
                    let mut holding = Vec::new();
                    for (cte, before, recursive) in &withs {
                        match super::pulled::step_of(&*self, cte, before, *recursive) {
                            Ok(p) => holding.push(super::pulled::holding(vec![(
                                crate::catalog::ident(&cte.alias.name),
                                p,
                            )])),
                            Err(e) => {
                                drop(holding);
                                drop(tabbing);
                                self.failed()?;
                                return Err(e);
                            }
                        }
                    }
                    // Its foreign keys are checked as it ends, their actions written first; its
                    // statement's triggers fired as it begins and as it ends, after its rows'.
                    self.fired = None;
                    self.truncating = false;
                    self.locks_fixed = None;
                    let written = self
                        .statement_fired(&st, Timing::Before)
                        .and_then(|_| self.write_rows(st.clone(), &mut done, &mut found))
                        .inspect(|_| {
                            // Read again in place on the newest root: its checks read it as a run
                            // again would.
                            let renewed = match self.stale {
                                true => None,
                                false => self.found_answer.as_mut().and_then(|f| f.renewed.take()),
                            };
                            if let Some((root, held)) = renewed {
                                newest = Some(root);
                                _kept = _kept.take().or(held);
                            }
                        })
                        .and_then(|changed| match self.stale {
                            true => Ok(changed),
                            false => {
                                // Its checks and its triggers read the newest committed rows, as
                                // 18.6's do, then its RETURNING the rows as it found them.
                                let found_as = newest.as_ref().map(|root| {
                                    let found_as = self.root.clone();
                                    self.read_as_written(root);
                                    found_as
                                });
                                let checked = self
                                    .exclusions_checked()
                                    .and_then(|fresh| match fresh {
                                        true => self.keys_at_statement_end(),
                                        false => Ok(false),
                                    })
                                    .and_then(|_| match self.stale {
                                        true => Ok(()),
                                        false => self.fired_at_end(&st),
                                    })
                                    .map(|_| changed);
                                if let Some(found_as) = found_as.filter(|_| !self.stale) {
                                    self.read_as_written(&found_as);
                                }
                                checked
                            }
                        });
                    // A write's RETURNING, read over the rows it changed as it ran last.
                    relaid = None;
                    let returned = match (&written, &st) {
                        (Ok(_), Statement::Returning { write, alias, items }) if !self.stale => {
                            let kept = self.kept.take().unwrap_or_default();
                            // Read on each row as it was written, where the write took its rows
                            // one at a time.
                            let (batches, drawn) = self
                                .returning
                                .take()
                                .map(|r| (r.batches.into_inner(), r.drawn.into_inner()))
                                .unwrap_or_default();
                            let left = PLACES.with(|p| matches!(*p.borrow(), Some(Places::Left)));
                            let unplaced = PLACES.with(|p| matches!(*p.borrow(), Some(Places::Drawn)));
                            match batches.is_empty() {
                                // A write alone that draws reads its list once more where its
                                // commit lays its rows out, each call answered as it first came.
                                // A FROM's or USING's values beside its rows as they first came.
                                false if unplaced => {
                                    let from = (
                                        self.kept_from.borrow().0.clone(),
                                        DRAWN_FROM.with(|d| std::mem::take(&mut *d.borrow_mut())),
                                    );
                                    relaid = Some(Relaid {
                                        write: (**write).clone(),
                                        alias: alias.clone(),
                                        items: items.clone(),
                                        kept,
                                        from,
                                        old: OLD_PLACES.with(|p| p.borrow().clone()),
                                        drawn,
                                    });
                                    None
                                }
                                false => Some(one_batch(&batches)),
                                // A write alone whose list reads `ctid` reads it once, where its
                                // commit lays its rows out.
                                true if left && self.begun.is_none() => {
                                    relaid = Some(Relaid {
                                        write: (**write).clone(),
                                        alias: alias.clone(),
                                        items: items.clone(),
                                        kept,
                                        from: self.kept_from.borrow().clone(),
                                        old: OLD_PLACES.with(|p| p.borrow().clone()),
                                        drawn: Vec::new(),
                                    });
                                    None
                                }
                                true => {
                                    let _once = made_once();
                                    Some(self.returned(write, alias, items, kept))
                                }
                            }
                        }
                        _ => None,
                    };
                    self.returning = None;
                    PLACES.with(|p| p.borrow_mut().take());
                    OLD_PLACES.with(|p| p.borrow_mut().take());
                    let tab = tabbing.map(super::sequences::Tabbing::ended);
                    if let (Some(r), Some(tab)) = (runs.as_mut(), tab) {
                        if !(self.stale && written.is_ok()) {
                            if tab.owes() {
                                // Run again on the same root, it finds the same rows and makes
                                // them again over what its calls came to.
                                self.back_to(&mark);
                                // Where its finder read again in place after a commit met it, on
                                // the newest root, the relations it only reads as it found them.
                                if let Some(root) = &newest {
                                    self.root = root.clone();
                                    self.read_as_written(&mark.root);
                                }
                                self.kept = None;
                                found = None;
                                if let Err(e) = self.replay_run(r, &tab) {
                                    self.failed()?;
                                    return Err(e);
                                }
                                continue;
                            }
                            self.took_tab(tab);
                        }
                    }
                    if let Some(root) = newest.take().filter(|_| !self.stale) {
                        self.read_as_written(&root);
                    }
                    match written {
                        Ok(_) if self.stale => {
                            // A block the statement locked was written since the root it read: it
                            // runs again on the newest root, kept to the rows it found, each in its
                            // newest version and still meeting its conditions, as PostgreSQL checks
                            // a row changed meanwhile again. The blocks it locked stay locked.
                            // A transaction of one snapshot, whose rows are written beside the
                            // newest, comes here only by a key's check it reads no newer than its
                            // block, and is refused.
                            self.back_to(&mark);
                            if self.held {
                                self.failed()?;
                                return Err(super::beside::concurrent_update());
                            }
                            let named = self.root.catalog_named();
                            let first = self.root.clone();
                            if _kept.is_none() {
                                // Held already where its finder read it again in place.
                                _kept = match self.found_answer.as_mut().and_then(|f| f.renewed.take()) {
                                    Some((_, held)) => held,
                                    None => self.reader.generation_kept()?,
                                };
                            }
                            if self.begun.is_some() {
                                self.renew_in_transaction()?;
                            } else {
                                self.renew()?;
                            }
                            // A relation it only reads is read as it found it, as 18.6 reads the
                            // rows a write joins to a row it reads again.
                            if self.root.catalog_named() == named {
                                newest = Some(self.root.clone());
                                self.read_as_written(&first);
                                // Its answer as found kept but for the rows in the blocks the
                                // commit wrote.
                                let changed = match self.found_answer.take() {
                                    Some(FoundAnswer {
                                        table,
                                        batch: Some(b),
                                        staged,
                                        draws,
                                        ..
                                    }) => match self.changed_in_blocks(table, &first, &self.root.clone(), &b) {
                                        Ok(c) => c.map(|c| FoundAnswer {
                                            table,
                                            batch: Some(b),
                                            changed: Some(c),
                                            staged,
                                            renewed: None,
                                            newest: newest.clone(),
                                            first: Some(first.clone()),
                                            again: None,
                                            draws,
                                        }),
                                        Err(e) => {
                                            self.failed()?;
                                            return Err(e);
                                        }
                                    },
                                    _ => None,
                                };
                                self.found_answer = changed;
                            } else {
                                self.found_answer = None;
                            }
                            // Where another writer's DDL moved the catalog, it is read again on
                            // the catalog as committed, finding its rows afresh.
                            if self.root.catalog_named() != named {
                                match statement::parse(&self.catalog, text) {
                                    Ok(again) => (st, found) = (again, None),
                                    Err(e) => {
                                        self.failed()?;
                                        return Err(e);
                                    }
                                }
                            }
                        }
                        Ok(changed) => {
                            match returned {
                                Some(Ok(b)) => done.answer = Some(b),
                                Some(Err(e)) => {
                                    self.failed()?;
                                    return Err(e);
                                }
                                None => {}
                            }
                            self.found_answer = None;
                            break changed;
                        }
                        Err(e) => {
                            self.found_answer = None;
                            self.kept = None;
                            // A statement alone reads on as its round began: a declaration's root,
                            // which names the pages it staged, goes with them.
                            if self.begun.is_none() {
                                self.back_to(&mark)
                            }
                            self.failed()?;
                            return Err(e);
                        }
                    }
                }
            }
        };
        // What set_config set as the statement ran stands for the session once it has.
        self.met_kept(viewing.met());
        for (name, taken, local) in viewing.changed() {
            self.take_setting(&name, taken, local)?;
        }
        if let Some((_, any)) = self.begun.as_mut() {
            *any |= changed;
            // A statement that writes in a transaction prunes what reads found wasted since.
            if changed {
                match self.prune_unpruned() {
                    Ok(pruned) => done.blocks_pruned = pruned,
                    Err(e) => {
                        self.failed()?;
                        return Err(e);
                    }
                }
            }
            // The pages it replaced go, but where a statement or a reading it stands in may read
            // them again.
            if super::own::writing::outermost() {
                self.reader.drop_replaced(self.savepoint_staged());
            }
        } else if changed || self.serial_records()? {
            // A commit that writes prunes what reads outside a transaction found wasted since.
            if changed {
                match self.prune_unpruned() {
                    Ok(pruned) => done.blocks_pruned = pruned,
                    Err(e) => {
                        self.abandon()?;
                        return Err(e);
                    }
                }
            }
            if let Some(b) = self.commit_reading(relaid)? {
                done.answer = Some(b);
            }
        } else {
            // A write alone that changed no row reads its RETURNING over none.
            let returned = relaid.map(|r| self.relaid(r)).transpose();
            // A statement alone, or a transaction's end, that wrote nothing lets go of what it
            // locked, tested first at SERIALIZABLE.
            let tested = self.serial_tested_alone();
            self.let_go_blocks()?;
            self.serial_end()?;
            tested?;
            if let Some(b) = returned? {
                done.answer = Some(b);
            }
        }
        self.let_go_ended()?;
        done.generation = self.root.generation;
        done.pages_read = self.reader.pages_read() - read0;
        done.pages_written = self.written() - written0;
        done.pages_reused = self.reused - reused0;
        Ok(done)
    }

    /// A session's transaction ended, one it began or its statement's own, or a statement of a
    /// transaction that holds no snapshot between its statements (at READ COMMITTED, or before its
    /// first read) that has written nothing: the generation its round holds let go, where no
    /// statement stands around it, as 18.6's session then holds back no one's dead rows.
    pub(super) fn let_go_ended(&mut self) -> Result<()> {
        let wrote = !self.rebased.is_empty() || self.declared.is_some();
        let between = self.begun.is_none() || (!self.held && !wrote);
        if between && super::own::writing::outermost() && self.ruling.is_empty() {
            self.reader.let_go_round()?;
        }
        Ok(())
    }

    /// Begins a transaction that reads one snapshot, as REPEATABLE READ does, on the root `other`
    /// reads: inside a host, a writer's transaction on the generation the host's transaction holds.
    pub fn begin_on(&mut self, other: &Snail) -> Result<Done> {
        let done = self.execute("BEGIN ISOLATION LEVEL REPEATABLE READ")?;
        self.root = other.root.clone();
        self.catalog = other.catalog.clone();
        if let Some((began, _)) = self.begun.as_mut() {
            *began = other.root.clone();
        }
        self.held = true;
        self.levels.read();
        Ok(done)
    }

    /// A question among a writer's statements, answered as `ask_with` answers it; in a
    /// transaction, one that fails fails the transaction.
    fn answered(&mut self, sql: &str, params: &[Option<String>]) -> Result<Done> {
        let (read0, written0, reused0) = (self.reader.pages_read(), self.written(), self.reused);
        let question = sql.trim().trim_end_matches(';').trim_end();
        let batch = match self.ask_given(question, None, params) {
            Ok((batch, _)) => batch,
            Err(e) => {
                if self.begun.is_some() && !self.aborted {
                    self.failed()?;
                }
                return Err(e);
            }
        };
        self.let_go_ended()?;
        Ok(Done {
            statement: "SELECT",
            rows: batch.num_rows() as u64,
            generation: self.root.generation,
            pages_read: self.reader.pages_read() - read0,
            pages_written: self.written() - written0,
            pages_reused: self.reused - reused0,
            answer: Some(batch),
            ..Default::default()
        })
    }

    /// Marks the snail a replica of `source`, or clears the mark with `None`: a commit of its own,
    /// or the transaction's under way, at its COMMIT. While the mark stands, every writer but the
    /// one presenting itself as `source`'s applier is refused. A snail marked a replica of another
    /// source is refused a mark until it is cleared; marking it as it is marked, or clearing a mark
    /// it does not hold, writes nothing.
    pub fn mark_replica(&mut self, source: Option<&str>) -> Result<Done> {
        if self.writer.is_none() {
            return Err(Error::new(
                "this snail was opened to read; open it to write",
            ));
        }
        if self.aborted {
            return Err(Error::new(ABORTED));
        }
        // Refused in a transaction, it fails the transaction, as a statement refused does.
        let marked = self.marked(source);
        if marked.is_err() && self.begun.is_some() {
            self.failed()?;
        }
        marked
    }

    fn marked(&mut self, source: Option<&str>) -> Result<Done> {
        if source == Some("") {
            return Err(Error::new("a replica's source is named: the name is empty"));
        }
        if self.begun.is_none() && self.rounds > 0 {
            self.renew()?;
        } else if self.begun.is_some() {
            self.renew_in_transaction()?;
        }
        self.rounds += 1;
        let (read0, written0, reused0) = (self.reader.pages_read(), self.written(), self.reused);
        let stands = match &self.marking {
            Some(m) => m.clone(),
            None => self.root.replica.clone(),
        };
        let wanted = source.map(str::to_string);
        if let (Some(stands), Some(new)) = (&stands, &wanted) {
            if stands != new {
                return Err(Error::new(format!(
                    "this snail is marked a replica of '{stands}': clear the mark before marking it \
                     a replica of '{new}'"
                )));
            }
        }
        if stands != wanted {
            self.marking = Some(wanted);
            match self.begun.as_mut() {
                Some((_, any)) => *any = true,
                None => self.commit()?,
            }
        }
        Ok(Done {
            statement: "REPLICA",
            generation: self.root.generation,
            pages_read: self.reader.pages_read() - read0,
            pages_written: self.written() - written0,
            pages_reused: self.reused - reused0,
            ..Default::default()
        })
    }

    /// Refuses a write on a snail marked a replica of a source whose applier this writer does not
    /// present itself as: the mark `root` holds, or the one the statement or the transaction under
    /// way sets or clears.
    pub(super) fn writes_marked(&self, root: &Root) -> Result<()> {
        let mark = match &self.marking {
            Some(m) => m.as_ref(),
            None => root.replica.as_ref(),
        };
        match mark {
            Some(source) if self.applier.as_ref() != Some(source) => Err(Error::new(format!(
                "this snail is marked a replica of '{source}': only the applier presenting \
                 '{source}' writes it, until the mark is cleared"
            ))),
            _ => Ok(()),
        }
    }

    /// The rows an INSERT, UPDATE or DELETE writes, staged. Returns whether it changed any. `found`
    /// is the rows the statement found when it began: given, an INSERT writes them again, and an
    /// UPDATE or a DELETE keeps to the rows it finds now that are those, by the table's key.
    fn write_rows(
        &mut self,
        st: Statement,
        done: &mut Done,
        found: &mut Option<Vec<Row>>,
    ) -> Result<bool> {
        let before = OVERRIDING.with(|o| {
            o.replace(matches!(st.written(), Statement::Insert { overriding: true, .. }))
        });
        let _back = Overridden(before);
        Ok(match st {
            // VALUES rows read through the file's volatile functions alone, each such call's
            // statement seeing the rows written before its own: each row written as it is made.
            Statement::Insert {
                table,
                source: Source::Computed(rows),
                ..
            } if found.is_none()
                && (sees_its_write(&self.catalog, &rows)
                    || self.returning.as_ref().is_some_and(|r| !r.in_making)) =>
            {
                let t = self.catalog.tables[table].clone();
                self.computed_typed(&t, &rows)?;
                let one = rows.len() == 1;
                // Where no RETURNING reads each row as it is written, no row draws a sequence, and
                // no call writes or may read the table, nor a CHECK or domain reads each row as it
                // is written: the rows held a chunk at a time, as an UPDATE's are, and put together.
                let room = self.reader.room();
                let chunked = self.returning.is_none()
                    && !super::sequences::on_tab()
                    && self.defaults_drawn(&t, rows.iter().map(|(r, _)| r))?.is_none()
                    && !rows.iter().filter_map(|(_, q)| q.as_deref()).any(|q| {
                        super::own::writing::calls_writing(&self.catalog, q)
                            || super::image::parse_sql(q)
                                .map_or(true, |p| may_read_rows(&self.catalog, &p, &t))
                    })
                    && !t
                        .checks
                        .iter()
                        .any(|k| k.enforced && super::own::reads_relations(&self.catalog, &k.expr))
                    && t.columns.iter().all(|c| c.domain.is_none());
                let _round = chunked.then(|| self.entered_round(&room));
                let chunk = chunked.then(|| crate::room::HeldIn::new(room));
                let mut held = Vec::new();
                let mut all = Vec::new();
                for row in rows {
                    let made = self.calling(|s| s.computed(table, vec![row.clone()], one, true))?;
                    for r in &made {
                        let change = Change::Insert(r.clone());
                        let Some(c) = &chunk else {
                            self.put_each(table, vec![change], done)?;
                            continue;
                        };
                        let w = unapplied::change_bytes(&change);
                        held.push(change);
                        if !c.fits(w) {
                            c.more(w);
                            if super::spill::CHUNK <= c.holds() {
                                self.put_each(table, std::mem::take(&mut held), done)?;
                                c.less(c.holds());
                            }
                        }
                    }
                    all.extend(made);
                }
                if !held.is_empty() {
                    self.put_each(table, held, done)?;
                }
                done.rows = all.len() as u64;
                *found = Some(all);
                done.rows > 0
            }
            // A question whose select list calls the file's VOLATILE functions reading relations:
            // those items read on each row as it is written, the rows written before it in place;
            // in a statement that draws, its items that draw beside them, where nothing else of it
            // draws.
            Statement::Insert {
                table,
                source: Source::Select { question, fill },
                ..
            } if found.is_none() && (self.pulled || !super::sequences::on_tab()) => {
                let after = self.returning.as_ref().is_some_and(|r| !r.in_making);
                match late_items(&self.catalog, &question, self.pulled, after)? {
                    Some(late) => self.inserted_late(table, fill, late, done, found)?,
                    None => {
                        let source = Source::Select { question, fill };
                        self.inserted(table, source, done, found)?
                    }
                }
            }
            Statement::Insert { table, source, .. } => self.inserted(table, source, done, found)?,
            Statement::OnConflict {
                insert,
                alias,
                arbiter,
                update,
            } => {
                let Statement::Insert { table, source, .. } = *insert else {
                    unreachable!("ON CONFLICT is an INSERT's")
                };
                let rows = self.proposed(table, source, found, false)?;
                self.conflicted(table, &alias, arbiter, update.as_ref(), rows, done)?;
                done.rows > 0
            }
            Statement::Update { table, find, sets } => {
                let sets = sets
                    .into_iter()
                    .map(|(c, d)| (c, Fill::Literal(d)))
                    .collect();
                self.set(table, find, sets, done, found)?
            }
            Statement::Set { table, find, sets } => self.set(table, find, sets, done, found)?,
            // The write's changes to its own table kept for its RETURNING, afresh each time it runs.
            Statement::Returning { write, alias, items } => {
                if draw_turns_on_ctid(&items, &alias) {
                    return Err(Error::new(
                        "a RETURNING entry whose draw turns on ctid is not read: a row's place is \
                         known only once the write's draws are made",
                    ));
                }
                self.kept = Some(Vec::new());
                *self.kept_from.get_mut() = Default::default();
                DRAWN_FROM.with(|d| d.borrow_mut().clear());
                // A list calling the file's VOLATILE functions that read relations is read on each
                // row as it is written. In a statement that draws, each row's is read before the
                // next row is made: an INSERT's as the row is made; ON CONFLICT's over the rows it
                // wrote.
                let sees = super::own::sees_its_write(&self.catalog, &items);
                let pulled = self.pulled && !on_conflict(&write);
                // ON CONFLICT's is read over the rows it wrote, never as each row is proposed.
                let inserts = matches!(write.written(), Statement::Insert { .. }) && !on_conflict(&write);
                // A list holding a subquery reads the statement's snapshot, as 18.6's does: the
                // write's changes held unapplied until it is read, where nothing of the write reads
                // its own rows.
                let mut subqueries = Vec::new();
                for i in &items {
                    if let sqlparser::ast::SelectItem::UnnamedExpr(e)
                    | sqlparser::ast::SelectItem::ExprWithAlias { expr: e, .. } = i
                    {
                        super::pipeline::subqueries_in(e, &mut subqueries);
                    }
                }
                let snapshot = !subqueries.is_empty()
                    && !sees
                    && self.dry.is_none()
                    && !self.reads_its_write(&write);
                // A subquery reading nothing of its row is made once, where the first row's
                // RETURNING stands; one reading a sequence then reads it after that row's draws.
                let drawn = subqueries
                    .iter()
                    .any(|q| super::sequences::reads_standing(&self.catalog, &q.to_string()));
                let _once = made_once();
                self.returning = (sees || pulled || drawn).then(|| Returning {
                    write: (*write).clone(),
                    alias: alias.clone(),
                    items: items.clone(),
                    in_making: (pulled || drawn) && !sees && inserts,
                    batches: Default::default(),
                    drawn: Default::default(),
                });
                // Where the rows whose ctid it reads lie: a DELETE's where it finds them, as it
                // begins; an INSERT's or an UPDATE's where they land, once it has written them.
                let placed = match reads_ctid(&items, &alias) {
                    false => None,
                    true => Some(match write.written() {
                        Statement::Delete { table, .. } => {
                            Places::Found(self.places(&self.catalog.tables[*table])?)
                        }
                        _ if !snapshot && self.returning.is_none() => Places::Left,
                        // A write alone that draws reads it once more where its commit lays its
                        // rows out, its draws answered as they first came.
                        _ if !snapshot && !sees && !drawn && pulled && self.begun.is_none() => {
                            Places::Drawn
                        }
                        _ => Places::Held,
                    }),
                };
                // Where the rows whose `old.ctid` it reads lie as it begins.
                let old_placed = match (reads_old_ctid(&items, &alias), &placed) {
                    (false, _) => None,
                    (true, Some(Places::Found(m))) => Some(m.clone()),
                    (true, _) => match write.written() {
                        Statement::Insert { table, .. }
                        | Statement::Set { table, .. }
                        | Statement::Update { table, .. }
                        | Statement::Delete { table, .. } => Some(self.places(&self.catalog.tables[*table])?),
                        _ => None,
                    },
                };
                PLACES.with(|p| *p.borrow_mut() = placed);
                OLD_PLACES.with(|p| *p.borrow_mut() = old_placed);
                if !snapshot {
                    return self.write_rows(*write, done, found);
                }
                self.dry = Some(Vec::new());
                let wrote = self.write_rows((*write).clone(), done, found);
                let held = self.dry.take().unwrap_or_default();
                let wrote = wrote?;
                // Read over the rows it kept, where it was not read on each.
                if self.returning.as_ref().is_none_or(|r| r.batches.borrow().is_empty()) {
                    let kept = self.kept.clone().unwrap_or_default();
                    let b = self.returned(&write, &alias, &items, kept)?;
                    self.returning = Some(Returning {
                        write: (*write).clone(),
                        alias: alias.clone(),
                        items: items.clone(),
                        in_making: false,
                        batches: std::cell::RefCell::new(vec![b]),
                        drawn: Default::default(),
                    });
                }
                for h in held {
                    let (rewritten, orders) = self.apply_held(h)?;
                    done.rewritten += rewritten;
                    done.orders = done.orders.max(orders);
                }
                wrote
            }
            Statement::Writes { writes, question } => self.written_with(writes, &question, done)?,
            // A write through a view: each new row of its table held to the views' CHECK OPTIONs.
            Statement::Checked { write, checks } => {
                let (Statement::Insert { table, .. }
                | Statement::Set { table, .. }
                | Statement::Update { table, .. }
                | Statement::Delete { table, .. }) = write.written()
                else {
                    unreachable!("a write through a view")
                };
                let conditions = checks
                    .iter()
                    .map(|(v, c)| Ok((v.clone(), super::image::parse_expr(c)?)))
                    .collect::<Result<Vec<_>>>()?;
                let began = (self.root.clone(), self.own.clone());
                let outer = self.checking.replace((*table, conditions, began));
                let wrote = self.write_rows(*write, done, found);
                self.checking = outer;
                wrote?
            }
            Statement::Delete { table, find } => {
                // Its WHERE's conjuncts that call the file's VOLATILE functions reading relations,
                // read on each row as the write comes to it, the rows deleted before it gone.
                let written = &self.catalog.tables[table];
                let (find, late) = match finder_split(&self.catalog, written, &find, self.pulled)? {
                    Some((f, late)) => (f, late),
                    None => (find, Vec::new()),
                };
                let batch = self.finder_answer(table, &find, true)?;
                if self.stale {
                    return Ok(false);
                }
                // The values of its USING's relations its RETURNING reads, each row's kept
                // beside its change.
                let from = from_found(&self.catalog, &find, &batch)?;
                if let Some((layout, _)) = &from {
                    self.kept_from.get_mut().0 = layout.clone();
                }
                let t = self.catalog.tables[table].clone();
                // A row that USING meets more than once is deleted once.
                let rows = found_rows(&t, &stored_of(&t, &batch)?)?;
                let met = met_once(&t, &batch)?;
                let blocks = tid_blocks(&t, &batch)?;
                let once: Vec<Row> = met.iter().map(|&i| rows[i].clone()).collect();
                let kept = self.kept_to(table, &once, found)?;
                let at: Option<Vec<(Row, u32)>> = blocks.map(|b| {
                    kept.iter()
                        .map(|&k| (once[k].clone(), b[met[k]]))
                        .collect()
                });
                let met: Vec<usize> = kept.iter().map(|&k| met[k]).collect();
                let old: Vec<Row> = kept.into_iter().map(|k| once[k].clone()).collect();
                if !late.is_empty() || self.returning.is_some() {
                    let (_, by) = finder_relation(&find)?;
                    done.rows = 0;
                    // Where no RETURNING reads each row as it is deleted, and no call of its WHERE
                    // writes, is met by a commit or may read the table: the rows held a chunk at a
                    // time, as an UPDATE's are, and put together.
                    let room = self.reader.room();
                    let chunked = self.returning.is_none()
                        && self.found_answer.as_ref().is_none_or(|f| f.table != table)
                        && !late.iter().any(|e| {
                            let q = format!("SELECT {e}");
                            super::own::writing::calls_writing(&self.catalog, &q)
                                || may_read_rows(&self.catalog, e, &t)
                        });
                    let _round = chunked.then(|| self.entered_round(&room));
                    let chunk = chunked.then(|| crate::room::HeldIn::new(room));
                    let (mut held, mut held_at) = (Vec::new(), Vec::new());
                    for (i, o) in old.into_iter().enumerate() {
                        if !late.is_empty() && !self.calling(|s| s.holds_each(&t, &o, &late, &by))? {
                            continue;
                        }
                        self.deleted_fired(&t, &o)?;
                        if let Some((_, values)) = &from {
                            self.kept_from.get_mut().1.push_back(values[met[i]].clone());
                        }
                        done.rows += 1;
                        let Some(c) = &chunk else {
                            self.found_at = at.as_ref().map(|a| vec![a[i].clone()]);
                            self.put_each(table, vec![Change::Delete(o)], done)?;
                            continue;
                        };
                        let change = Change::Delete(o);
                        let w = unapplied::change_bytes(&change);
                        held_at.extend(at.as_ref().map(|a| a[i].clone()));
                        held.push(change);
                        if !c.fits(w) {
                            c.more(w);
                            if super::spill::CHUNK <= c.holds() {
                                self.found_at = at.as_ref().map(|_| std::mem::take(&mut held_at));
                                self.put_each(table, std::mem::take(&mut held), done)?;
                                c.less(c.holds());
                            }
                        }
                    }
                    if !held.is_empty() {
                        self.found_at = at.as_ref().map(|_| held_at);
                        self.put_each(table, held, done)?;
                    }
                    return Ok(done.rows > 0);
                }
                for o in &old {
                    self.deleted_fired(&t, o)?;
                }
                if let Some((_, values)) = &from {
                    let kept = &mut self.kept_from.get_mut().1;
                    kept.extend(met.iter().map(|&i| values[i].clone()));
                }
                done.rows = old.len() as u64;
                let changes: Vec<Change> = old.into_iter().map(Change::Delete).collect();
                self.keep(&changes);
                self.found_at = at;
                (done.rewritten, done.orders) = self.put(table, changes)?;
                done.rows > 0
            }
            Statement::Truncate {
                tables,
                named,
                restart,
            } => self.truncate(&tables, named, restart, done)?,
            Statement::Declare { ddl, .. } => {
                let said = self.declare(&ddl)?;
                done.notices.extend(noticed(&said));
                true
            }
            Statement::Constraints { names, deferred } => {
                self.constrained(names, deferred)?;
                false
            }
            Statement::Begin
            | Statement::Commit
            | Statement::Rollback
            | Statement::Setting { .. }
            | Statement::Isolation { .. }
            | Statement::Question { .. }
            | Statement::Session(_) => {
                unreachable!(
                    "a transaction's own statements, a setting and a question write no rows"
                )
            }
        })
    }

    /// A TRUNCATE, as 18.6's ExecuteTruncateGuts runs it: each table CASCADE took said in a
    /// NOTICE; each table locked ACCESS EXCLUSIVE, and refused where a cursor of the session still
    /// reads it or a check of it waits for the commit; every row of each deleted, no foreign key
    /// acting or checked on them; then, under RESTART IDENTITY, each sequence they own restarted as
    /// ALTER SEQUENCE … RESTART restarts it.
    fn truncate(
        &mut self,
        tables: &[usize],
        named: usize,
        restart: bool,
        done: &mut Done,
    ) -> Result<bool> {
        let mut waited = false;
        for (i, &t) in tables.iter().enumerate() {
            waited |= self.lock_table(t, super::tablelock::Mode::AccessExclusive, false)?;
            let name = self.catalog.tables[t].name.clone();
            if i >= named {
                let bare = crate::path::parts(&name).1;
                done.notices
                    .push(format!("NOTICE:  truncate cascades to table \"{bare}\""));
            }
            let full = crate::oids::Object::Class(crate::oids::full(&name));
            if let Some(oid) = self.catalog.oids.of(&full) {
                self.unused("TRUNCATE", oid, &name).map_err(|e| e.after(&done.notices))?;
            }
        }
        // Its locks taken after a wait, it reads the newest root, so that every row a writer it
        // waited for committed goes too, as PostgreSQL's TRUNCATE gives each table a new file once
        // it holds its lock.
        let tables = match waited && !self.held {
            true => {
                let names: Vec<String> =
                    tables.iter().map(|&t| self.catalog.tables[t].name.clone()).collect();
                match self.begun.is_some() {
                    true => self.renew_in_transaction()?,
                    false => self.renew()?,
                };
                names
                    .iter()
                    .map(|n| {
                        self.catalog.tables.iter().position(|t| t.name == *n).ok_or_else(|| {
                            let shown = crate::path::parts(n).1;
                            Error::coded("42P01", format!("relation \"{shown}\" does not exist"))
                        })
                    })
                    .collect::<Result<Vec<usize>>>()?
            }
            false => tables.to_vec(),
        };
        let tables = tables.as_slice();
        let mut changed = false;
        for &t in tables {
            let find = statement::every_row(&self.catalog.tables[t]);
            self.truncating = true;
            let deleted = self.write_rows(Statement::Delete { table: t, find }, done, &mut None);
            self.truncating = false;
            changed |= deleted?;
            if self.stale {
                return Ok(changed);
            }
        }
        self.touched = Touched::default();
        done.rows = 0;
        if restart {
            let owned: Vec<String> = self
                .catalog
                .sequences
                .iter()
                .filter(|s| {
                    s.owned_by.as_ref().is_some_and(|(table, _)| {
                        tables.iter().any(|&t| self.catalog.tables[t].name == *table)
                    })
                })
                .map(|s| s.name.clone())
                .collect();
            for s in owned {
                self.declare(&format!("ALTER SEQUENCE {} RESTART", crate::path::spelled(&s)))?;
                changed = true;
            }
        }
        Ok(changed)
    }

    /// VACUUM, ANALYZE, REINDEX and CLUSTER, each answered its command tag: VACUUM prunes every
    /// block of the tables it names (every table, where it names none) holding a dead row or a row
    /// past its sorted ones, along each of their orders and strands; CLUSTER prunes them too, along
    /// the order of the index it names, which it declares the table's order where it is not yet;
    /// ANALYZE and REINDEX have nothing to do, the counts always exact and every strand written
    /// with its rows. Each names its relations, and refuses, in 18.6's words, a relation of the
    /// file's other kinds VACUUM and ANALYZE pass over with a WARNING.
    pub(super) fn maintain(&mut self, m: crate::ddl::Maintained) -> Result<Done> {
        use super::statement::{named_relation, Named};
        use crate::ddl::Maintained as M;
        let outside = |what: &str| {
            Error::coded(
                "25001",
                format!("{what} cannot run inside a transaction block"),
            )
        };
        let missing = |name: &str| {
            Error::coded("42P01", format!("relation \"{name}\" does not exist"))
        };
        let begun = self.begun.is_some();
        let mut done = Done {
            statement: m.kind(),
            ..Default::default()
        };
        // The tables whose blocks it prunes, by their places.
        let mut pruned: Vec<usize> = Vec::new();
        // Whether it writes them afresh, as CLUSTER and VACUUM FULL do.
        let afresh = matches!(m, M::Cluster { .. } | M::Vacuum { full: true, .. });
        match m {
            M::Vacuum { tables, .. } | M::Analyze { tables } => {
                let vacuum = done.statement == "VACUUM";
                if vacuum && begun {
                    return Err(outside("VACUUM"));
                }
                let word = if vacuum { "vacuum" } else { "analyze" };
                for (name, columns) in &tables {
                    match named_relation(&self.catalog, name).ok_or_else(|| missing(name))? {
                        Named::Table(t) => {
                            let table = &self.catalog.tables[t];
                            let relation = crate::path::parts(&table.name).1;
                            for (i, c) in columns.iter().enumerate() {
                                if !table.columns.iter().any(|x| x.name == *c) {
                                    return Err(Error::coded(
                                        "42703",
                                        format!(
                                            "column \"{c}\" of relation \"{relation}\" does not \
                                             exist"
                                        ),
                                    ));
                                }
                                if columns[..i].contains(c) {
                                    return Err(Error::coded(
                                        "42701",
                                        format!(
                                            "column \"{c}\" of relation \"{relation}\" appears \
                                             more than once"
                                        ),
                                    ));
                                }
                            }
                            pruned.push(t);
                        }
                        Named::Catalog => {}
                        Named::Other(n, _) => done.notices.push(format!(
                            "WARNING:  skipping \"{n}\" --- cannot {word} non-tables or special \
                             system tables"
                        )),
                    }
                }
                if !vacuum {
                    return Ok(done);
                }
                if tables.is_empty() {
                    pruned = (0..self.catalog.tables.len())
                        .filter(|&t| self.catalog.tables[t].declared())
                        .collect();
                }
            }
            M::Reindex {
                of,
                name,
                concurrently,
                tablespace,
            } => {
                if begun && matches!(of, "SCHEMA" | "DATABASE" | "SYSTEM") {
                    return Err(outside(&format!("REINDEX {of}")));
                }
                if begun && concurrently {
                    return Err(outside("REINDEX CONCURRENTLY"));
                }
                match tablespace.as_deref() {
                    None | Some("pg_default") => {}
                    Some(t) => {
                        return Err(Error::coded(
                            "42704",
                            format!("tablespace \"{t}\" does not exist"),
                        ))
                    }
                }
                match (of, name) {
                    ("INDEX", Some(n)) => match named_relation(&self.catalog, &n) {
                        None => return Err(missing(&n)),
                        Some(Named::Other(_, 'i')) => {}
                        Some(Named::Table(t)) => {
                            let bare = crate::path::parts(&self.catalog.tables[t].name).1;
                            return Err(Error::coded("42809", format!("\"{bare}\" is not an index")));
                        }
                        Some(Named::Catalog) => {
                            let bare = crate::path::parts(&n).1.to_string();
                            return Err(Error::coded("42809", format!("\"{bare}\" is not an index")));
                        }
                        Some(Named::Other(r, _)) => {
                            return Err(Error::coded("42809", format!("\"{r}\" is not an index")))
                        }
                    },
                    ("TABLE", Some(n)) => match named_relation(&self.catalog, &n) {
                        None => return Err(missing(&n)),
                        Some(Named::Table(_) | Named::Catalog) => {}
                        Some(Named::Other(r, _)) => {
                            return Err(Error::coded(
                                "42809",
                                format!("\"{r}\" is not a table or materialized view"),
                            ))
                        }
                    },
                    ("SCHEMA", Some(n)) => {
                        if !self.catalog.schema_stands(&n) {
                            return Err(Error::coded(
                                "3F000",
                                format!("schema \"{n}\" does not exist"),
                            ));
                        }
                    }
                    (_, Some(n)) => {
                        return Err(Error::new(format!(
                            "REINDEX {of} {n} is refused: a snail is no server's database, so \
                             there is no name of its own for the statement's to match"
                        )))
                    }
                    (_, None) => {}
                }
                return Ok(done);
            }
            M::Cluster { table: None, .. } => {
                if begun {
                    return Err(outside("CLUSTER"));
                }
                pruned = (0..self.catalog.tables.len())
                    .filter(|&t| {
                        let t = &self.catalog.tables[t];
                        t.declared() && t.orders.iter().any(|o| o.table_order && o.clustered)
                    })
                    .collect();
            }
            M::Cluster {
                table: Some(name),
                index,
            } => {
                let t = match named_relation(&self.catalog, &name).ok_or_else(|| missing(&name))? {
                    Named::Table(t) => t,
                    Named::Catalog => {
                        return Err(Error::new(format!(
                            "CLUSTER {name} is refused: PostgreSQL's own relations are the \
                             release's, which a snail carries beside its file, not objects its DDL \
                             made"
                        )))
                    }
                    Named::Other(r, _) => {
                        return Err(Error::coded(
                            "42809",
                            format!("\"{r}\" is not a table or materialized view"),
                        ))
                    }
                };
                let table = self.catalog.tables[t].clone();
                let relation = crate::path::parts(&name).1.to_string();
                let clustered = table.orders.iter().find(|o| o.table_order && o.clustered);
                match index {
                    None if clustered.is_none() => {
                        return Err(Error::coded(
                            "42704",
                            format!(
                                "there is no previously clustered index for table \"{relation}\""
                            ),
                        ))
                    }
                    Some(i) if clustered.is_none_or(|o| o.name != i) => {
                        let schema = crate::path::parts(&table.name).0;
                        let stands = table.orders.iter().any(|o| !o.given() && o.name == i)
                            || table.brins.iter().any(|b| b.name == i)
                            || table.element_keys.iter().any(|e| e.index == i);
                        if !stands {
                            let other = named_relation(
                                &self.catalog,
                                &format!("{schema}.{i}"),
                            );
                            return Err(match other {
                                Some(_) => Error::coded(
                                    "42809",
                                    format!("\"{i}\" is not an index for table \"{relation}\""),
                                ),
                                None => Error::coded(
                                    "42704",
                                    format!(
                                        "index \"{i}\" for table \"{relation}\" does not exist"
                                    ),
                                ),
                            });
                        }
                        self.clustered_unused(&table.name)?;
                        // The index declared the table's order, as ALTER TABLE … CLUSTER ON
                        // declares it.
                        let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
                        self.execute(&format!(
                            "ALTER TABLE {} CLUSTER ON {}",
                            crate::path::spelled(&table.name),
                            quote(&i)
                        ))?;
                    }
                    _ => {}
                }
                self.clustered_unused(&table.name)?;
                pruned.push(t);
            }
        }
        // Every order of each table, and of its strands, pruned where a block holds a row it
        // need not; under CLUSTER every block of them written again, as `recut` cuts a table
        // afresh.
        if self.begun.is_none() && self.rounds > 0 {
            self.renew()?;
        }
        self.rounds += 1;
        let cluster = done.statement == "CLUSTER";
        // A table written afresh keeps no missing value, as 18.6's finish_heap_swap clears them
        // (`cluster.c:1630`); its commit clears them in the root.
        let afresh: Vec<String> = match afresh {
            true => pruned.iter().map(|&t| self.catalog.tables[t].name.clone()).collect(),
            false => Vec::new(),
        };
        let had = self.catalog.missing.len();
        self.catalog.missing.retain(|(t, _, _)| !afresh.contains(t));
        let cleared = self.catalog.missing.len() < had;
        if let (true, Some((_, any))) = (cleared, self.begun.as_mut()) {
            *any = true;
        }
        let mut wasted = Vec::new();
        for t in pruned {
            let name = self.catalog.tables[t].name.clone();
            let held: Vec<usize> = (0..self.catalog.tables.len())
                .filter(|&s| {
                    s == t || self.catalog.tables[s].elements_of.as_deref() == Some(name.as_str())
                })
                .collect();
            for s in held {
                for o in 0..self.catalog.tables[s].orders.len() {
                    wasted.extend(self.unclean(s, o, cluster)?);
                }
            }
        }
        let read = self.reader.pages_read();
        let (rewritten, written) = self.prune(wasted)?;
        let writes = self.writer.is_some() && self.writes_marked(&self.root).is_ok() && !self.held;
        if cleared && rewritten == 0 && self.begun.is_none() && writes {
            self.commit()?;
        }
        done.rewritten = rewritten;
        done.pages_written = written;
        done.pages_read = self.reader.pages_read() - read;
        Ok(done)
    }

    /// An UPDATE: each row found given its columns set, to a value or to its DEFAULT, its stored
    /// generated columns computed again, and its CHECKs checked.
    fn set(
        &mut self,
        table: usize,
        find: String,
        sets: Vec<(usize, Fill)>,
        done: &mut Done,
        found: &mut Option<Vec<Row>>,
    ) -> Result<bool> {
        let t = self.catalog.tables[table].clone();
        self.setting = sets.iter().map(|(c, _)| *c).collect();
        self.locks_fixed = super::locking::update_lock_fixed(&self.catalog, &t, &self.setting)
            .map(|strong| (table, strong));
        for (c, f) in &sets {
            let col = &t.columns[*c];
            let always = col.identity.as_ref().is_some_and(|i| i.always);
            if (col.generated.is_some() || always) && !matches!(f, Fill::Default) {
                return Err(Error::new(format!(
                    "column \"{}\" can only be updated to DEFAULT{}",
                    col.name,
                    default_only(col)
                )));
            }
        }
        // Each expression a column is set to, typed before any row is read, as PostgreSQL types it
        // against the column: read on the finder's relation, by the name it reads the table by.
        let (relation, by) = finder_relation(&find)?;
        // Each written as the pipeline writes a statement's, and typed once, each item in turn,
        // before its type is held to its column's.
        let mut computed: Vec<(usize, sqlparser::ast::Expr)> = Vec::new();
        for (c, f) in &sets {
            if let Fill::Expression(text) = f {
                let e = super::image::parse_expr(text)?;
                // The table named by its schema, where no alias hides it, is the row set.
                let e = match t.name.rsplit('.').next() == Some(by.as_str()) {
                    true => fill::by_its_name(&t, &e, &by),
                    false => super::spelled::expr_written(&e),
                };
                computed.push((*c, e));
            }
        }
        let mut typed = Vec::with_capacity(computed.len());
        if !computed.is_empty() {
            let typing = format!(
                "SELECT {} FROM {relation}",
                computed
                    .iter()
                    .map(|(_, e)| format!("({})", super::image::written(e)))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            let stated = stated_types(&self.catalog, &typing);
            for (k, (c, e)) in computed.iter().enumerate() {
                // One that reads the finder's answers is typed once they are known.
                typed.push(match e.to_string().contains(ASKED) {
                    true => Default::default(),
                    false => fill::set_typed(&t, e, &by)?,
                });
                let col = &t.columns[*c];
                let from = stated.get(k).copied().flatten();
                if let Some(from) = from.filter(|&from| !assignable(from, col.ty)) {
                    return Err(Error::new(format!(
                        "column \"{}\" is of type {} but expression is of type {}{NOT_ASSIGNED}",
                        col.name,
                        super::typed::type_name(col.ty),
                        super::typed::type_name(from)
                    )));
                }
            }
        }
        // A list's sub-SELECT's fields each held to its column before any row, as PostgreSQL's
        // parser holds them; each row's fields read as those types, a field not typed as its
        // column's.
        let mut fields: HashMap<usize, Vec<ColumnType>> = HashMap::new();
        for (c, f) in &sets {
            if let Fill::Field(k, j, ty) = f {
                let col = &t.columns[*c];
                if let Some(from) = ty.filter(|&from| !assignable(from, col.ty)) {
                    return Err(Error::new(format!(
                        "column \"{}\" is of type {} but expression is of type {}{NOT_ASSIGNED}",
                        col.name,
                        super::typed::type_name(col.ty),
                        super::typed::type_name(from)
                    )));
                }
                let row = fields.entry(*k).or_default();
                if row.len() <= *j {
                    row.resize(*j + 1, col.ty);
                }
                row[*j] = ty.unwrap_or(col.ty);
            }
        }
        // Its WHERE's conjuncts that call the file's VOLATILE functions reading relations, read on
        // each row as the write comes to it.
        let (find, late) = match finder_split(&self.catalog, &t, &find, self.pulled)? {
            Some((f, late)) => (f, late),
            None => (find, Vec::new()),
        };
        let batch = self.finder_answer(table, &find, self.locks_fixed == Some((table, true)))?;
        if self.stale {
            return Ok(false);
        }
        // The values of its FROM's relations its RETURNING reads, each row's kept beside its change.
        let from = from_found(&self.catalog, &find, &batch)?;
        if let Some((layout, _)) = &from {
            self.kept_from.get_mut().0 = layout.clone();
        }
        // Under FROM the values set are the answer's columns after the table's, before the row's
        // ctid, each row's paired with it; a row the join meets more than once changed once, by
        // the first values it meets.
        let stored = t.columns.iter().filter(|c| !c.is_virtual()).count();
        let n = batch.num_columns();
        let asked = match n > stored + 1 {
            true => {
                let values = batch.project(&(stored..n - 1).collect::<Vec<_>>())?;
                Some((answer_types(&values)?, rows_of(&values)?))
            }
            false => None,
        };
        // The finder's answers an expression read on each row names, by their places, typed as answered.
        let beside: Vec<(String, ColumnType)> = asked
            .iter()
            .flat_map(|(types, _)| types.iter().enumerate())
            .map(|(k, ty)| (format!("{ASKED}{k}"), *ty))
            .collect();
        for (at, (_, e)) in computed.iter().enumerate() {
            if e.to_string().contains(ASKED) {
                typed[at] = fill::set_typed_beside(&t, e, &by, &beside)?;
            }
        }
        let rows = found_rows(&t, &stored_of(&t, &batch)?)?;
        let met = met_once(&t, &batch)?;
        let once: Vec<Row> = met.iter().map(|&i| rows[i].clone()).collect();
        let kept = self.kept_to(table, &once, found)?;
        let old: Vec<(Row, usize)> = kept
            .into_iter()
            .map(|k| (once[k].clone(), met[k]))
            .collect();
        // Each row's block by its ctid, where blocks of the table's order may share a key.
        let blocks = tid_blocks(&t, &batch)?;
        let mut at: Option<Vec<(Row, u32)>> = blocks.as_ref().map(|_| Vec::new());
        done.rows = old.len() as u64;
        let defaults: Vec<usize> = sets
            .iter()
            .filter(|(_, f)| matches!(f, Fill::Default))
            .map(|(c, _)| *c)
            .collect();
        self.reads_its_writes(&t, old.len(), defaults.iter().map(|&c| (c, old.len())))?;
        let mut drawn = self.draws(&t, defaults.iter().map(|&c| (c, old.len())))?;
        // Values read through the file's functions whose bodies read relations, each call's
        // statement asked as the row comes to it; through a VOLATILE one, each such call's
        // statement seeing the rows written before its own: each row written as its values are
        // made.
        let reading = computed
            .iter()
            .any(|(_, e)| super::own::reads_relations(&self.catalog, e));
        // Values read beside the finder's answers, each its row's, as the row is written.
        let asked_beside: Vec<bool> =
            computed.iter().map(|(_, e)| e.to_string().contains(ASKED)).collect();
        let stepwise = computed.iter().any(|(_, e)| {
            super::own::reads_relations(&self.catalog, e)
                && super::own::calls_volatile(&self.catalog, e)
        })
            || !late.is_empty()
            || self.returning.is_some();
        let set: Vec<usize> = sets.iter().map(|(c, _)| *c).collect();
        let replica = self.replica_role();
        let mut changes = Vec::with_capacity(old.len());
        let mut left = 0;
        // Met by a commit, the rows it changed call the file's VOLATILE functions on the newest
        // root, every other row on the root the statement found them on; where the statement
        // draws, each of those rows' first versions draws first, in its place, as found.
        let (read_again, spends) = match self.found_answer.as_ref().filter(|f| f.table == table) {
            Some(f) => (f.again.clone(), f.draws),
            None => (None, false),
        };
        let mut firsts = read_again
            .iter()
            .flat_map(|a| a.firsts.iter())
            .filter(|_| spends && beside.is_empty())
            .peekable();
        // Met by a commit, a call reading the table written sees it, for a row the commit did not
        // change, as first found with the rows the statement wrote before it; for a row it changed,
        // as the newest root holds it with them.
        let flips = read_again
            .as_ref()
            .filter(|_| stepwise && reading && blocks.is_none())
            .filter(|_| {
                computed
                    .iter()
                    .map(|(_, e)| e)
                    .chain(late.iter())
                    .any(|e| super::own::reads_written(&self.catalog, e, &t.name).is_some())
            })
            .cloned();
        let laying = flips
            .as_ref()
            .map(|_| (self.mark(), self.queue, self.fired.clone()));
        let first_found = FirstFound::begin();
        let mut on_first = false;
        let mut applied: Vec<Change> = Vec::new();
        // Row by row, where no RETURNING, call reading the table met by a commit, call that writes,
        // CHECK or domain reads each row as it is written: the rows' changes held in the
        // statement's round a chunk at a time, as ON CONFLICT's, and put together, the held ones put
        // first wherever a row's calls, or its WHERE's, may read a column they changed.
        let room = self.reader.room();
        let chunked = stepwise
            && self.returning.is_none()
            && flips.is_none()
            && !computed
                .iter()
                .map(|(_, e)| e)
                .chain(late.iter())
                .any(|e| super::own::writing::calls_writing(&self.catalog, &format!("SELECT {e}")))
            && !t
                .checks
                .iter()
                .any(|k| k.enforced && super::own::reads_relations(&self.catalog, &k.expr))
            && t.columns.iter().all(|c| c.domain.is_none());
        let _round = chunked.then(|| self.entered_round(&room));
        let chunk = chunked.then(|| crate::room::HeldIn::new(room));
        let mut held_changed: Vec<String> = Vec::new();
        let (mut sees_held, mut full) = (false, false);
        for (o, i) in old {
            if sees_held || full {
                let row = std::mem::take(&mut changes);
                self.found_at = at.as_mut().map(std::mem::take);
                self.put_each(table, row, done)?;
                chunk.iter().for_each(|c| c.less(c.holds()));
                (held_changed, sees_held, full) = (Vec::new(), false, false);
            }
            let key = changed_key(&t, &o);
            if firsts.peek().is_some() && read_again.as_ref().is_some_and(|a| a.keys.contains(&key)) {
                for (k, f) in firsts.by_ref() {
                    self.drawn_for(&t, f, &sets, &computed, &by, &typed, reading)?;
                    if *k == key {
                        break;
                    }
                }
            }
            if let (Some(a), Some(laying)) = (&flips, &laying) {
                let first = !a.keys.contains(&key);
                if first != on_first {
                    self.laid_again(table, laying, a, first, &applied, &first_found)?;
                    on_first = first;
                }
            }
            let found_as = match &read_again {
                Some(a) if stepwise && reading && a.keys.contains(&key) => {
                    let found_as = self.root.clone();
                    self.read_as_written(&a.newest);
                    Some(found_as)
                }
                _ => None,
            };
            if !late.is_empty() && !self.calling(|s| s.holds_each(&t, &o, &late, &by))? {
                if let Some(found_as) = &found_as {
                    self.read_as_written(found_as);
                }
                left += 1;
                continue;
            }
            let mut n = o.clone();
            for (c, f) in &sets {
                n[*c] = match f {
                    Fill::Literal(d) => d.clone(),
                    Fill::Expression(_) => {
                        let at = computed
                            .iter()
                            .position(|(k, _)| k == c)
                            .expect("an expression");
                        match reading || asked_beside[at] {
                            true => {
                                let read: Vec<super::Value> = match &asked {
                                    Some((types, values)) if !beside.is_empty() => values[i]
                                        .iter()
                                        .zip(types)
                                        .map(|(d, &ty)| fill::value_of(d, ty))
                                        .collect(),
                                    _ => Vec::new(),
                                };
                                self.calling(|s| {
                                    fill::set_to_reading(
                                        &t,
                                        &o,
                                        *c,
                                        &computed[at].1,
                                        &by,
                                        &typed[at],
                                        &*s,
                                        (&beside, &read),
                                    )
                                })?
                            }
                            false => fill::set_to(&t, &o, *c, &computed[at].1, &by, &typed[at])?,
                        }
                    }
                    Fill::Answer(k) => {
                        let (types, values) = asked.as_ref().expect("values asked");
                        let col = &t.columns[*c];
                        fill::assign(values[i][*k].clone(), types[*k], col.ty, &col.name)?
                    }
                    Fill::Field(k, j, _) => {
                        let (_, values) = asked.as_ref().expect("values asked");
                        let col = &t.columns[*c];
                        let types = &fields[k];
                        let ty = types[*j];
                        fill::assign(field_of(types, &values[i][*k], *j)?, ty, col.ty, &col.name)?
                    }
                    _ => self.default_of(&t, *c, &mut drawn)?,
                };
            }
            if let Some(found_as) = &found_as {
                self.read_as_written(found_as);
            }
            // Its BEFORE UPDATE triggers, a row one suppresses left unwritten.
            let Some(mut n) =
                fired::before_row(&self.catalog, &t, Event::Update, Some(&o), n, &set, replica)?
            else {
                left += 1;
                continue;
            };
            fill::generate(&t, &mut n)?;
            fill::check_domains_reading(&self.catalog.domains, &t, &n, Some(self))?;
            // A row an UPDATE through its partitioned table moves out is checked where it is moved;
            // one an UPDATE of a partition keeps is held to its bound before its CHECKs.
            if !self.leaves_bound(&t, &n)? {
                self.bounds_held(&t, &[&n])?;
                fill::check_reading(&t, &n, Some(self))?;
                fill::without_overlaps(&t, &n)?;
            }
            if let (Some(at), Some(b)) = (at.as_mut(), blocks.as_ref()) {
                at.push((o.clone(), b[i]));
            }
            if let Some((_, values)) = &from {
                self.kept_from.get_mut().1.push_back(values[i].clone());
            }
            if let Some(c) = &chunk {
                let w = unapplied::change_bytes(&Change::Replace(o.clone(), n.clone()));
                if !c.fits(w) {
                    c.more(w);
                    full = super::spill::CHUNK <= c.holds();
                }
                // The columns the held rows changed, and whether a later row's calls may read one.
                let grew = t.columns.iter().zip(o.iter().zip(&n)).fold(false, |grew, (col, (a, b))| {
                    let moved = a != b && !held_changed.contains(&col.name);
                    if moved {
                        held_changed.push(col.name.clone());
                    }
                    grew || moved
                });
                if grew {
                    sees_held = computed.iter().map(|(_, e)| e).chain(late.iter()).any(|e| {
                        super::own::may_read_columns(&self.catalog, e, &t.name, &held_changed)
                    });
                }
            }
            changes.push(Change::Replace(o, n));
            if stepwise && !chunked {
                let row = std::mem::take(&mut changes);
                self.found_at = at.as_mut().map(std::mem::take);
                if flips.is_some() {
                    applied.extend(row.iter().cloned());
                }
                first_found.on(on_first);
                let put = self.put_each(table, row, done);
                first_found.on(false);
                put?;
            }
        }
        if let (Some(a), Some(laying), true) = (&flips, &laying, on_first) {
            self.laid_again(table, laying, a, false, &applied, &first_found)?;
        }
        drop(first_found);
        for (_, f) in firsts {
            self.drawn_for(&t, f, &sets, &computed, &by, &typed, reading)?;
        }
        done.rows -= left;
        if chunked && !changes.is_empty() {
            self.found_at = at;
            self.put_each(table, changes, done)?;
        } else if !stepwise {
            self.keep(&changes);
            self.found_at = at;
            (done.rewritten, done.orders) = self.put(table, changes)?;
        }
        Ok(done.rows > 0)
    }

    /// An UPDATE's expressions made on a row's version as first found and let go: what they draw
    /// is drawn.
    #[allow(clippy::too_many_arguments)]
    fn drawn_for(
        &mut self,
        t: &Table,
        row: &Row,
        sets: &[(usize, Fill)],
        computed: &[(usize, sqlparser::ast::Expr)],
        by: &str,
        typed: &[super::typed::Types],
        reading: bool,
    ) -> Result<()> {
        for (c, f) in sets {
            if !matches!(f, Fill::Expression(_)) {
                continue;
            }
            let at = computed
                .iter()
                .position(|(k, _)| k == c)
                .expect("an expression");
            match reading {
                true => {
                    self.calling(|s| {
                        fill::set_to_reading(t, row, *c, &computed[at].1, by, &typed[at], &*s, (&[], &[]))
                    })?;
                }
                false => {
                    fill::set_to(t, row, *c, &computed[at].1, by, &typed[at])?;
                }
            }
        }
        Ok(())
    }

    /// A write met by a commit laid again from where it began to write its rows: on the blocks it
    /// first found them in (`first`), each row the commit changed taken in its first version, or on
    /// the newest root's; its rows written so far put there again.
    fn laid_again(
        &mut self,
        table: usize,
        (mark, queue, fired): &(Mark, u64, Option<(Error, u64)>),
        again: &ReadAgain,
        first: bool,
        applied: &[Change],
        first_found: &FirstFound,
    ) -> Result<()> {
        self.back_to(mark);
        self.queue = *queue;
        self.fired = fired.clone();
        let t = self.catalog.tables[table].clone();
        let changes: Vec<Change> = match first {
            true => {
                for (n, o, top) in &mut self.root.orders {
                    let was = again.first.orders.iter().find(|(rn, ro, _)| rn == n && ro == o);
                    if let Some((_, _, at)) = was.filter(|_| *n == t.name) {
                        *top = *at;
                    }
                }
                let firsts: HashMap<&Vec<Datum>, &Row> =
                    again.firsts.iter().map(|(k, r)| (k, r)).collect();
                applied
                    .iter()
                    .map(|c| match c {
                        Change::Replace(o, n) => match firsts.get(&changed_key(&t, o)) {
                            Some(f) => Change::Replace((*f).clone(), n.clone()),
                            None => c.clone(),
                        },
                        c => c.clone(),
                    })
                    .collect()
            }
            false => applied.to_vec(),
        };
        if changes.is_empty() {
            return Ok(());
        }
        self.found_at = None;
        first_found.on(first);
        let put = self.put(table, changes);
        first_found.on(false);
        put.map(|_| ())
    }

    /// Keeps a write's changes to its own table where its statement returns rows of them.
    fn keep(&mut self, changes: &[Change]) {
        if let Some(k) = self.kept.as_mut() {
            k.extend_from_slice(changes);
        }
    }

    /// The values an INSERT's question asked after its own columns of the relations its RETURNING
    /// reads (a MERGE's source), each row's kept in the order its rows are made, so that each row
    /// written is returned with the source's row it was made from; the columns from `end` on are
    /// its late items' names.
    fn kept_from_question(&self, question: &str, batch: &RecordBatch, end: usize) -> Result<()> {
        if !question.contains(FROM_READ) {
            return Ok(());
        }
        self.kept_from_stated(batch, end, &stated_types(&self.catalog, question))
    }

    /// `kept_from_question` of a question whose columns' types `stated` gives.
    fn kept_from_stated(
        &self,
        batch: &RecordBatch,
        end: usize,
        stated: &[Option<ColumnType>],
    ) -> Result<()> {
        if let Some((layout, rows)) = from_read_to(batch, end, stated)? {
            let mut kept = self.kept_from.borrow_mut();
            kept.0 = layout;
            kept.1.extend(rows);
        }
        Ok(())
    }

    /// A RETURNING read on each row as it is written, the rows written before it in place: those
    /// changes, put, read now.
    fn return_each(&mut self, changes: &[Change]) -> Result<()> {
        let Some(r) = self.returning.as_ref().filter(|r| !r.in_making) else {
            return Ok(());
        };
        let recording = super::sequences::recording();
        let b = self.returned(&r.write, &r.alias, &r.items, changes.to_vec())?;
        r.drawn.borrow_mut().extend(recording.taken());
        r.batches.borrow_mut().push(b);
        Ok(())
    }

    /// An INSERT's RETURNING read on a row as it is made, where it is read so, before the next row
    /// is made.
    fn return_made(&self, row: &Row) -> Result<()> {
        let Some(r) = self.returning.as_ref().filter(|r| r.in_making) else {
            return Ok(());
        };
        let recording = super::sequences::recording();
        let b = self.returned(&r.write, &r.alias, &r.items, vec![Change::Insert(row.clone())])?;
        r.drawn.borrow_mut().extend(recording.taken());
        r.batches.borrow_mut().push(b);
        Ok(())
    }

    /// An INSERT's rows proposed and written: at once, or one at a time where its RETURNING is read
    /// on each as it is written.
    fn inserted(
        &mut self,
        table: usize,
        source: Source,
        done: &mut Done,
        found: &mut Option<Vec<Row>>,
    ) -> Result<bool> {
        let rows = self.proposed(table, source, found, true)?;
        done.rows = rows.len() as u64;
        let changes: Vec<Change> = rows.into_iter().map(Change::Insert).collect();
        if self.returning.as_ref().is_some_and(|r| !r.in_making) {
            for c in changes {
                self.put_each(table, vec![c], done)?;
            }
            return Ok(done.rows > 0);
        }
        self.keep(&changes);
        (done.rewritten, done.orders) = self.put(table, changes)?;
        Ok(done.rows > 0)
    }

    /// An INSERT … SELECT whose select list calls the file's VOLATILE functions that read relations:
    /// its question's rows made on the statement's snapshot, those items each read on its row as it
    /// is written, by a question of their own over the values of the columns they name, as a VALUES
    /// row's are, the rows written before it in place.
    fn inserted_late(
        &mut self,
        table: usize,
        fill: Vec<Fill>,
        (question, late, refs): Late,
        done: &mut Done,
        found: &mut Option<Vec<Row>>,
    ) -> Result<bool> {
        let t = self.catalog.tables[table].clone();
        given_refused(&t, std::iter::once(&fill))?;
        // Its RETURNING read on each row as it is written.
        if let Some(r) = self.returning.as_mut() {
            r.in_making = false;
        }
        let (batch, _) = self.answer(&question, None)?;
        let types = assigned_types(&self.catalog, &question, &batch, table, &answered(&fill), false)?;
        let width = batch.num_columns() - refs.len();
        self.kept_from_question(&question, &batch, width)?;
        // Each column named by the type its question states it in, an integer column's its own.
        let stated = stated_types(&self.catalog, &question);
        let list = late
            .iter()
            .map(|(_, e)| format!("({e})"))
            .collect::<Vec<_>>()
            .join(", ");
        // In a statement that draws, each row's keys checked before it is written.
        let mut keys = RowKeys::of(&*self, &t, self.pulled)?;
        // Where no RETURNING reads each row as it is written, nothing draws, and no late item writes
        // or may read the table, nor a CHECK or domain reads each row as it is written: the rows
        // held a chunk at a time, as a VALUES list's are, and put together.
        let room = self.reader.room();
        let chunked = self.returning.is_none()
            && !self.pulled
            && !super::sequences::on_tab()
            && self.defaults_drawn(&t, std::iter::once(&fill))?.is_none()
            && !late.iter().any(|(_, e)| {
                super::own::writing::calls_writing(&self.catalog, &format!("SELECT {e}"))
                    || may_read_rows(&self.catalog, e, &t)
            })
            && !t
                .checks
                .iter()
                .any(|k| k.enforced && super::own::reads_relations(&self.catalog, &k.expr))
            && t.columns.iter().all(|c| c.domain.is_none());
        let _round = chunked.then(|| self.entered_round(&room));
        let chunk = chunked.then(|| crate::room::HeldIn::new(room));
        let mut held = Vec::new();
        let mut all = Vec::new();
        let read = LateRead {
            list,
            late: &late,
            refs: &refs,
            types: &types,
            stated: &stated,
            width,
        };
        for row in rows_of(&batch)? {
            let (a, tys) = self.calling(|s| s.late_row(&read, &row))?;
            let mut drawn = self.draws(&t, defaults_taken(&t, std::iter::once(&fill)))?;
            let made = self.row_filled(&t, fill.clone(), &a, &tys, &mut drawn)?;
            keys.check(&*self, table, &t, &made)?;
            all.push(made.clone());
            let change = Change::Insert(made);
            let Some(c) = &chunk else {
                self.put_each(table, vec![change], done)?;
                continue;
            };
            let w = unapplied::change_bytes(&change);
            held.push(change);
            if !c.fits(w) {
                c.more(w);
                if super::spill::CHUNK <= c.holds() {
                    self.put_each(table, std::mem::take(&mut held), done)?;
                    c.less(c.holds());
                }
            }
        }
        if !held.is_empty() {
            self.put_each(table, held, done)?;
        }
        done.rows = all.len() as u64;
        *found = Some(all);
        Ok(done.rows > 0)
    }

    /// A row of a question whose items are read late, each such item read on it by a question of
    /// its own over the values of the columns it names, by the names it names them by: the row's
    /// own columns, those items in their places, and their types.
    pub(super) fn late_row(
        &self,
        r: &LateRead,
        row: &[Datum],
    ) -> Result<(Vec<Datum>, Vec<ColumnType>)> {
        let width = r.width;
        let mut froms: Vec<(Option<&String>, Vec<String>)> = Vec::new();
        for (k, ((q, n), &ty)) in r.refs.iter().zip(&r.types[width..]).enumerate() {
            let named = r.stated.get(width + k).copied().flatten().unwrap_or(ty);
            let named = super::typed::type_name(named);
            let item = match fill::text_of(&row[width + k], ty) {
                Some(s) => format!("'{}'::{named} AS {}", s.replace('\'', "''"), quoted(n)),
                None => format!("NULL::{named} AS {}", quoted(n)),
            };
            match froms.iter_mut().find(|(x, _)| *x == q.as_ref()) {
                Some((_, items)) => items.push(item),
                None => froms.push((q.as_ref(), vec![item])),
            }
        }
        let from = froms
            .iter()
            .map(|(q, items)| {
                let by = q.map_or("\u{5}late", |q| q.as_str());
                format!("(SELECT {}) AS {}", items.join(", "), quoted(by))
            })
            .collect::<Vec<_>>()
            .join(", ");
        let list = &r.list;
        let asked = match from.is_empty() {
            true => format!("SELECT {list}"),
            false => format!("SELECT {list} FROM {from}"),
        };
        let (b, _) = self.answer(&asked, None)?;
        let (got, got_types) = (rows_of(&b)?, answer_types(&b)?);
        let (mut a, mut tys) = (row[..width].to_vec(), r.types[..width].to_vec());
        for (m, (j, _)) in r.late.iter().enumerate() {
            a[*j] = got.first().map_or(Datum::Null, |g| g[m].clone());
            tys[*j] = got_types[m];
        }
        Ok((a, tys))
    }

    /// Whether each of a write's conjuncts read row by row holds of a row it found.
    fn holds_each(
        &self,
        t: &Table,
        row: &Row,
        late: &[sqlparser::ast::Expr],
        by: &str,
    ) -> Result<bool> {
        for e in late {
            if !fill::holds_reading(t, row, e, by, self)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// A row's changes written as the write comes to it, before the next row's values are made, and
    /// a RETURNING read on each row read on them.
    fn put_each(&mut self, table: usize, changes: Vec<Change>, done: &mut Done) -> Result<()> {
        self.keep(&changes);
        let (rewritten, orders) = self.put(table, changes.clone())?;
        done.rewritten += rewritten;
        done.orders = done.orders.max(orders);
        self.return_each(&changes)
    }

    /// The rows an INSERT proposes: its VALUES or its question's rows, each column filled, kept
    /// where it runs again. Where it draws, each row's keys are checked as it is made (`keyed`),
    /// but for ON CONFLICT, which looks each up on its arbiter.
    fn proposed(
        &mut self,
        table: usize,
        source: Source,
        found: &mut Option<Vec<Row>>,
        keyed: bool,
    ) -> Result<Vec<Row>> {
        let typed = matches!(source, Source::Query { .. });
        let rows = match (source, found.as_ref()) {
            (_, Some(rows)) => {
                for r in rows {
                    self.return_made(r)?;
                }
                rows.clone()
            }
            (Source::Values(rows), None) => {
                let given = rows
                    .into_iter()
                    .map(|r| (r.into_iter().map(Fill::Literal).collect(), Row::new()))
                    .collect();
                self.filled_from(table, given, &[], keyed)?
            }
            (Source::Filled(rows), None) => {
                let given = rows.into_iter().map(|r| (r, Row::new())).collect();
                self.filled_from(table, given, &[], keyed)?
            }
            (Source::Computed(rows), None) => {
                let one = rows.len() == 1;
                self.computed(table, rows, one, keyed)?
            }
            // A question that draws on the statement's tab hands each row to be filled and checked
            // as it is made, so a row refused stops its draws where 18.6's do.
            (Source::Select { question, fill } | Source::Query { question, fill }, None)
                if super::sequences::on_tab() =>
            {
                let mut keys = RowKeys::of(&*self, &self.catalog.tables[table], keyed)?;
                self.drawn_each(table, &question, fill, &mut keys)?
            }
            // A question that draws nothing, where a row takes a sequence's DEFAULT: its rows made
            // as it hands them, each filled and checked in turn, so a row refused comes before an
            // error a later row raises, and its DEFAULTs drawn as it is filled.
            (Source::Select { question, fill } | Source::Query { question, fill }, None)
                if self
                    .defaults_drawn(&self.catalog.tables[table], std::iter::once(&fill))?
                    .is_some() =>
            {
                self.gathered_then_filled(table, &question, fill, keyed, !typed)?
            }
            (Source::Select { question, fill } | Source::Query { question, fill }, None) => {
                let (batch, _) = match self.answer(&question, None) {
                    Ok(answered) => answered,
                    Err(e) => return Err(self.refused_before(table, &question, &fill, keyed, e)),
                };
                // The relations its RETURNING reads beside each row (a MERGE's source), each
                // row's values kept in the order its rows are made.
                self.kept_from_question(&question, &batch, batch.num_columns())?;
                let types = assigned_types(
                    &self.catalog,
                    &question,
                    &batch,
                    table,
                    &answered(&fill),
                    typed,
                )?;
                let given: Vec<(Vec<Fill>, Row)> = rows_of(&batch)?
                    .into_iter()
                    .map(|a| (fill.clone(), a))
                    .collect();
                self.filled_from(table, given, &types, keyed)?
            }
        };
        *found = Some(rows.clone());
        Ok(rows)
    }

    /// An INSERT's rows its question makes on the statement's tab, each filled and checked as it is
    /// made, before the next: its columns typed against the table's before any row, as PostgreSQL's
    /// parser types them; each row's DEFAULTs the question does not draw drawn on the tab in turn.
    fn drawn_each(
        &self,
        table: usize,
        question: &str,
        fill: Vec<Fill>,
        keys: &mut RowKeys,
    ) -> Result<Vec<Row>> {
        let t = &self.catalog.tables[table];
        given_refused(t, std::iter::once(&fill))?;
        let mut each = Each {
            snail: self,
            table,
            t,
            fill,
            stated: stated_types(&self.catalog, question),
            names: Vec::new(),
            rows: Vec::new(),
            keys,
        };
        self.answer_each(question, &mut each)?;
        Ok(each.rows)
    }

    /// An INSERT's rows its question, drawing nothing, makes, each then filled and checked in the
    /// order made, its DEFAULTs drawn from the file as it is filled: a row refused stops the draws
    /// before the error a later row of the question raised, which comes after the rows before it.
    /// Where 18.6 makes a question of the INSERT's own SELECT (`plain`) part of the INSERT
    /// (`flattened`), the row it erred on first takes the DEFAULTs of the columns before every
    /// column the question fills.
    fn gathered_then_filled(
        &mut self,
        table: usize,
        question: &str,
        fill: Vec<Fill>,
        keyed: bool,
        plain: bool,
    ) -> Result<Vec<Row>> {
        let t = self.catalog.tables[table].clone();
        given_refused(&t, std::iter::once(&fill))?;
        let mut gathered = Gathered {
            t: &t,
            fill: &fill,
            stated: stated_types(&self.catalog, question),
            names: Vec::new(),
            rows: Vec::new(),
        };
        let made = self.answer_each(question, &mut gathered);
        let answers = std::mem::take(&mut gathered.rows);
        self.reads_its_writes(&t, answers.len(), defaults_taken(&t, std::iter::once(&fill)))?;
        let defaults = self
            .defaults_drawn(&t, std::iter::once(&fill))?
            .expect("a row taking a sequence's DEFAULT");
        let mut keys = RowKeys::of(&*self, &t, keyed)?;
        let mut out = Vec::with_capacity(answers.len());
        for (a, types) in answers {
            let mut drawn = defaults.row(&fill, &mut |s| self.draw(s, 1).map(|v| v[0]))?;
            let row = self.row_filled(&t, fill.clone(), &a, &types, &mut drawn)?;
            keys.check(&*self, table, &t, &row)?;
            self.return_made(&row)?;
            out.push(row);
        }
        if let Err(e) = made {
            if plain && flattened(&self.catalog, question) {
                let erring = self.erring_column(question, &fill, out.len())?;
                for (c, f) in fill.iter().enumerate().take(erring) {
                    if let (Fill::Default, Some(s)) = (f, defaults.seqs[c].as_ref()) {
                        self.draw(s, 1)?;
                    }
                }
            }
            return Err(e);
        }
        Ok(out)
    }

    /// The refusal a row before the one a question drawing nothing erred on meets, where one does,
    /// as 18.6 fills and checks each row as it is made: the question asked again, its rows handed
    /// on as made, each filled and checked in turn up to the error; else the question's error.
    fn refused_before(
        &self,
        table: usize,
        question: &str,
        fill: &[Fill],
        keyed: bool,
        erred: Error,
    ) -> Error {
        let t = &self.catalog.tables[table];
        let mut gathered = Gathered {
            t,
            fill,
            stated: stated_types(&self.catalog, question),
            names: Vec::new(),
            rows: Vec::new(),
        };
        if self.answer_each(question, &mut gathered).is_ok() {
            return erred;
        }
        let checked = (|| -> Result<()> {
            let mut keys = RowKeys::of(self, t, keyed)?;
            for (a, types) in std::mem::take(&mut gathered.rows) {
                let mut drawn = HashMap::new();
                let row = self.row_filled(t, fill.to_vec(), &a, &types, &mut drawn)?;
                keys.check(self, table, t, &row)?;
            }
            Ok(())
        })();
        checked.err().unwrap_or(erred)
    }

    /// The column, in the table's order, whose value a flattened question erred on in the row after
    /// its first `before`, as 18.6 reads that row's values column by column: the question asked
    /// again over the values of its first columns in that order, one more each time, until it errs
    /// after as many rows; none (0) where it errs over none, its FROM or WHERE erring.
    fn erring_column(&self, question: &str, fill: &[Fill], before: usize) -> Result<usize> {
        use sqlparser::ast::{SelectItem, SetExpr, Statement as Sql};
        struct Counted(usize);
        impl super::relations::Taking for Counted {
            fn shape(&mut self, _: &[String], _: &[Option<ColumnType>]) -> Result<()> {
                Ok(())
            }
            fn row(&mut self, _: Vec<super::Value>) -> Result<()> {
                self.0 += 1;
                Ok(())
            }
        }
        let parsed = super::image::parse_sql(question)?;
        let [Sql::Query(q)] = parsed.as_slice() else {
            return Ok(0);
        };
        let SetExpr::Select(s) = q.body.as_ref() else {
            return Ok(0);
        };
        let columns = answered(fill);
        for k in 0..=columns.len() {
            let mut asked = (**q).clone();
            let SetExpr::Select(over) = asked.body.as_mut() else {
                return Ok(0);
            };
            over.projection = match k {
                0 => vec![SelectItem::UnnamedExpr(super::image::parse_expr("NULL")?)],
                _ => columns[..k]
                    .iter()
                    .filter_map(|&(_, i)| s.projection.get(i).cloned())
                    .collect(),
            };
            let mut counted = Counted(0);
            if self.answer_each(&asked.to_string(), &mut counted).is_err() && counted.0 == before {
                return Ok(match k {
                    0 => 0,
                    _ => columns[k - 1].0,
                });
            }
        }
        Ok(columns.first().map_or(0, |c| c.0))
    }

    /// An INSERT … ON CONFLICT's changes, as PostgreSQL makes them row by row: a proposed row
    /// looked up on its arbiters, in turn, among the rows the statement wrote and the rows held;
    /// inserted where none holds its key; where one does, passed over by DO NOTHING, or set by DO
    /// UPDATE over the row held and EXCLUDED, the proposed one, where its WHERE holds. A row the
    /// statement wrote met again by DO UPDATE is refused. Each row is written before the next is
    /// looked up, the rows written before it found in place, but where the write is held unapplied
    /// (in WITH) or routed to its partition: there its changes are written together at the end.
    fn conflicted(
        &mut self,
        table: usize,
        alias: &str,
        arbiter: Option<Vec<usize>>,
        update: Option<&(Vec<(usize, Fill)>, Option<String>, Vec<String>)>,
        rows: Vec<Row>,
        done: &mut Done,
    ) -> Result<()> {
        let t = self.catalog.tables[table].clone();
        self.held_in.clear();
        self.setting = update.map(|u| u.0.iter().map(|(c, _)| *c).collect()).unwrap_or_default();
        // A row DO UPDATE meets is locked as 18.6 locks it before its WHERE, once for the statement.
        self.locks_fixed = update.map(|_| (table, super::locking::sets_a_key(&t, &self.setting)));
        let orders: Vec<usize> = match arbiter {
            Some(o) => o,
            None => (0..t.orders.len()).filter(|&o| t.orders[o].unique).collect(),
        };
        // A key of an order, none where it holds a NULL its order keeps distinct.
        let key = |r: &Row, o: &Order| -> Option<Vec<Datum>> {
            let k: Vec<Datum> = o.levels.iter().map(|l| r[l.column()].clone()).collect();
            (!o.nulls_distinct || !k.iter().any(|d| matches!(d, Datum::Null))).then_some(k)
        };
        let mut sets: Vec<(usize, Fill, Option<sqlparser::ast::Expr>)> = Vec::new();
        let mut selection = None;
        // Each list's sub-SELECT, and the types its fields are read as, each held to its column
        // before any row, as PostgreSQL's parser holds them.
        let mut lists: Vec<sqlparser::ast::Expr> = Vec::new();
        let mut fields: HashMap<usize, Vec<ColumnType>> = HashMap::new();
        if let Some((given, w, asked)) = update {
            lists = asked.iter().map(|q| Ok(super::image::parse_expr(q)?)).collect::<Result<_>>()?;
            for (c, f) in given {
                let col = &t.columns[*c];
                let always = col.identity.as_ref().is_some_and(|i| i.always);
                if (col.generated.is_some() || always) && !matches!(f, Fill::Default) {
                    return Err(Error::new(format!(
                        "column \"{}\" can only be updated to DEFAULT{}",
                        col.name,
                        default_only(col)
                    )));
                }
                if let Fill::Field(k, j, ty) = f {
                    if let Some(from) = ty.filter(|&t| !assignable(t, col.ty)) {
                        return Err(Error::new(format!(
                            "column \"{}\" is of type {} but expression is of type {}{NOT_ASSIGNED}",
                            col.name,
                            super::typed::type_name(col.ty),
                            super::typed::type_name(from)
                        )));
                    }
                    let row = fields.entry(*k).or_default();
                    if row.len() <= *j {
                        row.resize(*j + 1, col.ty);
                    }
                    row[*j] = ty.unwrap_or(col.ty);
                }
                let e = match f {
                    Fill::Expression(text) => Some(super::image::parse_expr(text)?),
                    Fill::Literal(_) | Fill::Default | Fill::Field(..) => None,
                    _ => return Err(Error::new("DEFAULT in ON CONFLICT DO UPDATE is not written")),
                };
                sets.push((*c, f.clone(), e));
            }
            selection = w.as_deref().map(super::image::parse_expr).transpose()?;
        }
        // A partial arbiter holds the rows its predicate admits, and meets a proposed row only where
        // it admits that row too.
        let predicates = orders
            .iter()
            .map(|&o| super::partial::Predicate::of(&self.catalog, &t, &t.orders[o]))
            .collect::<Result<Vec<_>>>()?;
        let routed = self.catalog.hierarchy.partitioned(&t.name).is_some();
        let by_row = self.dry.is_none() && !routed;
        // Row by row, the table locked before the first row is written, so a statement read again
        // for a lock it waited on has written none.
        if by_row
            && update.is_some()
            && self.lock_table(table, super::tablelock::Mode::RowExclusive, false)?
            && self.catalog_moved(&self.reader.peek_root()?)
        {
            self.stale = true;
            return Ok(());
        }
        // Row by row, the file as the write began, by which a row found is known as one the
        // statement wrote; and the rows DO UPDATE set to what they held, which it cannot tell so.
        let mut began = by_row.then(|| (self.root.clone(), self.own.clone()));
        let mut same: Vec<Row> = Vec::new();
        let mut changes = Vec::new();
        let mut written: Vec<Row> = Vec::new();
        let mut replaced: Vec<Row> = Vec::new();
        // Row by row, a chunk of rows at a time: their changes held in the statement's round while it
        // has room and up to a chunk past it, each row's lookup a round within it, and written before
        // the next row is looked up.
        let room = self.reader.room();
        let _round = by_row.then(|| self.entered_round(&room));
        let chunk = by_row.then(|| crate::room::HeldIn::new(room));
        let (mut counted, mut full) = (0, false);
        for r in rows {
            if full {
                self.put_chunk(table, std::mem::take(&mut changes), done)?;
                (written, replaced) = (Vec::new(), Vec::new());
                chunk.iter().for_each(|c| c.less(c.holds()));
                (counted, full) = (0, false);
            }
            let mut hit: Option<Option<Row>> = None;
            for (&oi, p) in orders.iter().zip(&predicates) {
                let o = &t.orders[oi];
                let admitted = |row: &Row| p.as_ref().is_none_or(|p| p.admits(&t, row));
                let Some(k) = key(&r, o).filter(|_| admitted(&r)) else {
                    continue;
                };
                // Under record_image_ops, one key where the fields' images are.
                let one = |w: &Row| match crate::write::imaged(o) {
                    true => key(w, o).is_some_and(|x| crate::write::images_same(&t, o, &x, &k)),
                    false => key(w, o).as_ref() == Some(&k),
                };
                if written.iter().any(|w| admitted(w) && one(w)) {
                    hit = Some(None);
                    break;
                }
                let columns: Vec<usize> = o.levels.iter().map(|l| l.column()).collect();
                // A partitioned table's row is held in the partition it is routed to.
                let imaged: Vec<bool> = o.opclasses.iter().map(|x| x == "record_image_ops").collect();
                let held = match routed {
                    true => self.held_routed(&t, &columns, &r, &k)?,
                    false => self.rows_imaged(table, &columns, &k, false, &imaged)?,
                };
                if let Some(h) = held.into_iter().find(|h| !replaced.contains(h) && admitted(h)) {
                    let ours = match began.as_mut() {
                        Some(b) => {
                            same.contains(&h) || !self.held_as_began(b, table, &columns, &k, &imaged, &h)?
                        }
                        None => false,
                    };
                    hit = Some((!ours).then_some(h));
                    break;
                }
            }
            match (hit, update) {
                (None, _) => {
                    written.push(r.clone());
                    changes.push(Change::Insert(r));
                }
                (Some(_), None) => {}
                (Some(None), Some(_)) => {
                    return Err(Error::new(
                        "ON CONFLICT DO UPDATE command cannot affect row a second time",
                    ))
                }
                (Some(Some(h)), Some(_)) => {
                    // The row held is locked before its WHERE is read, in the statement's one
                    // strength, as 18.6 locks it, its table's lock first; a partition's row is named
                    // by its partition, as it is written.
                    if !routed
                        && !by_row
                        && self.lock_table(table, super::tablelock::Mode::RowExclusive, false)?
                        && self.catalog_moved(&self.reader.peek_root()?)
                    {
                        self.stale = true;
                        return Ok(());
                    }
                    if !routed {
                        let strong = self.locks_fixed == Some((table, true));
                        self.name_rows(table, &[(&h, strong)])?;
                    }
                    if let Some(w) = &selection {
                        let holds = match held_subquery(w) {
                            true => self.on_conflict_asked(&t, &h, &r, w, alias)?,
                            false => fill::on_conflict(&t, &h, &r, w, alias)?,
                        };
                        if !matches!(holds, super::Value::Bool(true)) {
                            continue;
                        }
                    }
                    self.checks_held(table, &[(&h, super::policed::MET)])?;
                    let mut n = h.clone();
                    // Each DEFAULT drawn for the row it sets, as the row comes to it.
                    let defaults: Vec<usize> = sets
                        .iter()
                        .filter(|(_, f, _)| matches!(f, Fill::Default))
                        .map(|(c, _, _)| *c)
                        .collect();
                    let mut drawn = self.draws(&t, defaults.iter().map(|&c| (c, 1)))?;
                    let mut rows_asked: Vec<Option<Datum>> = vec![None; lists.len()];
                    for (c, f, e) in &sets {
                        n[*c] = match (f, e) {
                            (Fill::Literal(d), _) => d.clone(),
                            (Fill::Default, _) => self.default_of(&t, *c, &mut drawn)?,
                            (Fill::Field(k, j, _), _) => {
                                if rows_asked[*k].is_none() {
                                    rows_asked[*k] =
                                        Some(self.on_conflict_row(&t, &h, &r, &lists[*k], alias)?);
                                }
                                let col = &t.columns[*c];
                                let (types, row) = (&fields[k], rows_asked[*k].as_ref().expect("asked"));
                                fill::assign(field_of(types, row, *j)?, types[*j], col.ty, &col.name)?
                            }
                            (_, Some(e)) if held_subquery(e) => {
                                let col = &t.columns[*c];
                                let v = self.on_conflict_asked(&t, &h, &r, e, alias)?;
                                fill::assign_value(v, col.ty, &col.name)?
                            }
                            (_, Some(e)) => fill::on_conflict_set(&t, &h, &r, *c, e, alias)?,
                            _ => unreachable!("a value or an expression"),
                        };
                    }
                    // Its BEFORE UPDATE triggers, a row one suppresses left as it is.
                    let set: Vec<usize> =
                        update.map(|u| u.0.iter().map(|(c, _)| *c).collect()).unwrap_or_default();
                    let replica = self.replica_role();
                    let Some(mut n) =
                        fired::before_row(&self.catalog, &t, Event::Update, Some(&h), n, &set, replica)?
                    else {
                        continue;
                    };
                    fill::generate(&t, &mut n)?;
                    fill::check_domains_reading(&self.catalog.domains, &t, &n, Some(self))?;
                    // A partitioned table's row is checked in its partition; a partition's, held
                    // within its bound before its CHECKs.
                    if self.catalog.hierarchy.partitioned(&t.name).is_none() {
                        if self.outside_bound(&t, &n)? {
                            return Err(super::placed::moved_on_conflict());
                        }
                        fill::check_reading(&t, &n, Some(self))?;
                        fill::without_overlaps(&t, &n)?;
                    }
                    if by_row && n == h {
                        same.push(n.clone());
                    }
                    replaced.push(h.clone());
                    written.push(n.clone());
                    changes.push(Change::Replace(h, n));
                }
            }
            if let Some(c) = chunk.as_ref().filter(|_| changes.len() > counted) {
                let w = unapplied::change_bytes(&changes[counted]);
                if !c.fits(w) {
                    c.more(w);
                    full = c.holds() >= super::spill::CHUNK;
                }
                counted = changes.len();
            }
        }
        if !by_row {
            done.rows = changes.len() as u64;
            self.keep(&changes);
            (done.rewritten, done.orders) = self.put(table, changes)?;
        } else {
            self.put_chunk(table, changes, done)?;
        }
        Ok(())
    }

    /// A chunk of rows' changes written as the write comes to them, kept for its RETURNING.
    fn put_chunk(&mut self, table: usize, changes: Vec<Change>, done: &mut Done) -> Result<()> {
        if changes.is_empty() {
            return Ok(());
        }
        done.rows += changes.len() as u64;
        self.keep(&changes);
        let (rewritten, orders) = self.put(table, changes)?;
        done.rewritten += rewritten;
        done.orders = done.orders.max(orders);
        Ok(())
    }

    /// Whether `row` is among a table's rows holding a key as the file stood when the write began.
    fn held_as_began(
        &mut self,
        began: &mut Began,
        table: usize,
        columns: &[usize],
        key: &[Datum],
        imaged: &[bool],
        row: &Row,
    ) -> Result<bool> {
        std::mem::swap(&mut self.root, &mut began.0);
        std::mem::swap(&mut self.own, &mut began.1);
        let held = self.rows_imaged(table, columns, key, false, imaged);
        std::mem::swap(&mut self.root, &mut began.0);
        std::mem::swap(&mut self.own, &mut began.1);
        Ok(held?.contains(row))
    }

    /// Each row a write lands in a table with no column of a B-tree numbered as it arrives: the
    /// table's last number's plus one, in the statement's order. A row an UPDATE writes is numbered
    /// so too, its new version landing past the rows the statement leaves.
    fn arrived(&mut self, table: usize, changes: &mut [Change]) -> Result<()> {
        let t = &self.catalog.tables[table];
        let Some(a) = t.arrival() else {
            return Ok(());
        };
        let lands = |c: &Change| match c {
            Change::Insert(r) => r[a] == Datum::Null,
            Change::Replace(..) => true,
            Change::Delete(_) => false,
        };
        if !changes.iter().any(lands) {
            return Ok(());
        }
        let last = format!(
            "SELECT max(\"{}\") FROM {}",
            crate::catalog::ARRIVAL,
            crate::path::spelled(&t.name)
        );
        let (b, _) = self.answer(&last, None)?;
        let mut next = match rows_of(&b)?.first().map(|r| &r[0]) {
            Some(Datum::Int(n)) => *n,
            _ => 0,
        };
        for c in changes {
            if lands(&*c) {
                next += 1;
                if let Change::Insert(r) | Change::Replace(_, r) = c {
                    r[a] = Datum::Int(next);
                }
            }
        }
        Ok(())
    }

    /// A new row held to a check reading other relations, asked as a question over the row on the
    /// file as the write began, as 18.6 runs a check's subqueries for each row it writes on the
    /// statement's snapshot: none of the write's own rows are seen.
    fn check_asked(
        &mut self,
        t: &Table,
        row: &Row,
        view: &str,
        condition: &sqlparser::ast::Expr,
        began: &mut Began,
    ) -> Result<()> {
        let full = fill::with_virtual(t, row)?;
        let bare = t.name.rsplit_once('.').map_or(t.name.as_str(), |(_, n)| n);
        let quote = |n: &str| format!("\"{}\"", n.replace('"', "\"\""));
        let values: Vec<String> = t
            .columns
            .iter()
            .zip(&full)
            .map(|(c, d)| match fill::text_of(d, c.ty) {
                Some(s) => format!("CAST('{}' AS {})", s.replace('\'', "''"), c.ty.pg_name()),
                None => format!("CAST(NULL AS {})", c.ty.pg_name()),
            })
            .collect();
        let names: Vec<String> = t.columns.iter().map(|c| quote(&c.name)).collect();
        let sql = format!(
            "SELECT ({condition}) IS TRUE FROM (VALUES ({})) AS {}({})",
            values.join(", "),
            quote(bare),
            names.join(", ")
        );
        std::mem::swap(&mut self.root, &mut began.0);
        std::mem::swap(&mut self.own, &mut began.1);
        let asked = self.answer(&sql, None);
        std::mem::swap(&mut self.root, &mut began.0);
        std::mem::swap(&mut self.own, &mut began.1);
        let (b, _) = asked?;
        let held = b
            .column(0)
            .as_any()
            .downcast_ref::<arrow::array::BooleanArray>()
            .is_some_and(|a| a.len() == 1 && a.value(0));
        match held {
            true => Ok(()),
            false => Err(fill::check_failed(t, row, view)),
        }
    }

    /// Rows of `table` held to the checks the write in hand carries for rows of their kind (each
    /// `policed::holds`), as the write began reads the file.
    fn checks_held(&mut self, table: usize, rows: &[(&Row, char)]) -> Result<()> {
        let Some(mut checking) = self.checking.take_if(|c| c.0 == table) else {
            return Ok(());
        };
        let t = self.catalog.tables[table].clone();
        let checked = rows.iter().try_for_each(|&(row, kind)| {
            checking
                .1
                .iter()
                .filter(|(view, _)| super::policed::holds(view, kind))
                .try_for_each(|(view, condition)| match asks_a_question(condition) {
                    true => self.check_asked(&t, row, view, condition, &mut checking.2),
                    false => fill::check_option(&t, row, view, condition),
                })
        });
        self.checking = Some(checking);
        checked
    }

    /// A write's changes applied, or held unapplied for a write inside WITH until every write of
    /// its statement has found its rows.
    fn put(&mut self, table: usize, mut changes: Vec<Change>) -> Result<(u64, u64)> {
        if self.catalog.hierarchy.partitioned(&self.catalog.tables[table].name).is_some() {
            return self.put_routed(table, changes);
        }
        self.arrived(table, &mut changes)?;
        // Each new row written through a view meets the conditions of its CHECK OPTIONs.
        let rows: Vec<(&Row, char)> = changes
            .iter()
            .filter_map(|c| match c {
                Change::Insert(n) => Some((n, super::policed::INSERTED)),
                Change::Replace(_, n) => Some((n, super::policed::SET)),
                Change::Delete(_) => None,
            })
            .collect();
        self.checks_held(table, &rows)?;
        let found = self.found_at.take();
        match self.dry.as_mut() {
            Some(_) => {
                // The rows it changed, left by the writes after it.
                if let Some(seen) = self.seen_changed.as_mut() {
                    let t = &self.catalog.tables[table];
                    for c in &changes {
                        if let Change::Delete(o) | Change::Replace(o, _) = c {
                            seen.insert((table, changed_key(t, o)));
                        }
                    }
                }
                let types = self.catalog.tables[table].columns.iter().map(|c| c.ty).collect();
                let mut u = Unapplied::new(types);
                for c in changes {
                    u.push(unapplied::Item::Change(c))?;
                }
                let finder = found.is_some();
                for (r, b) in found.into_iter().flatten() {
                    u.push(unapplied::Item::Found(r, b))?;
                }
                self.dry.as_mut().expect("held").push((table, u, finder));
                Ok((0, 0))
            }
            None => self.apply_found(table, changes, found),
        }
    }

    /// A partitioned table's new rows, each routed to the partition its keys lie in as 18.6 routes
    /// it, then held to that partition's NOT NULLs, CHECKs and unique keys, row by row, and written
    /// there.
    fn put_routed(&mut self, table: usize, changes: Vec<Change>) -> Result<(u64, u64)> {
        let root = self.catalog.tables[table].clone();
        let mut by: Vec<(usize, Vec<Change>)> = Vec::new();
        let mut keys: HashMap<usize, RowKeys> = HashMap::new();
        for c in changes {
            let (li, change) = match c {
                Change::Insert(r) => {
                    let (li, row) = self.routed(&root, &r)?;
                    (li, Change::Insert(row))
                }
                // An ON CONFLICT DO UPDATE's, on the row it found held in its partition.
                Change::Replace(o, n) => {
                    let (li, held) = self
                        .held_in
                        .iter()
                        .find(|(r, _, _)| *r == o)
                        .map(|(_, li, h)| (*li, h.clone()))
                        .ok_or_else(|| {
                            Error::new(format!(
                                "{}: a row changed is held in none of its partitions",
                                root.name
                            ))
                        })?;
                    (li, Change::Replace(held.clone(), self.as_held(&root, &n, li, &held)?))
                }
                Change::Delete(_) => {
                    return Err(Error::new(format!(
                        "{}: a partitioned table holds no row of its own to delete",
                        root.name
                    )))
                }
            };
            let (Change::Insert(row) | Change::Replace(_, row)) = &change else {
                unreachable!("a row written")
            };
            let row = row.clone();
            let leaf = self.catalog.tables[li].clone();
            fill::check_reading(&leaf, &row, Some(self))?;
            // A new row's keys held to its partition's, a row set in place left to `put`.
            if matches!(change, Change::Insert(_)) {
                if !keys.contains_key(&li) {
                    keys.insert(li, RowKeys::of(self, &leaf, true)?);
                }
                let mut k = keys.remove(&li).expect("its keys");
                let checked = k.check(self, li, &leaf, &row);
                keys.insert(li, k);
                checked?;
            }
            match by.iter_mut().find(|(t, _)| *t == li) {
                Some((_, cs)) => cs.push(change),
                None => by.push((li, vec![change])),
            }
        }
        let mut done = (0, 0);
        for (li, cs) in by {
            let (rewritten, orders) = self.put(li, cs)?;
            done = (done.0 + rewritten, done.1.max(orders));
        }
        Ok(done)
    }

    /// A write's changes held unapplied inside WITH, applied.
    fn apply_held(&mut self, (table, held, finder): Held) -> Result<(u64, u64)> {
        let (changes, found) = held.taken()?;
        self.apply_found(table, changes, finder.then_some(found))
    }

    /// A statement's changes applied, each row it deletes or replaces on the table's order sent to
    /// the block its ctid named where `found` gives it.
    pub(super) fn apply_found(
        &mut self,
        table: usize,
        changes: Vec<Change>,
        found: Option<Vec<(Row, u32)>>,
    ) -> Result<(u64, u64)> {
        self.routed = found.map(|f| (table, f));
        let applied = self.apply(table, changes);
        self.routed = None;
        applied
    }

    /// The blocks a statement's finder found the rows it deletes or replaces in, by the values the
    /// table's order holds of each, where `order` is that order of the table `ti` the statement
    /// writes.
    pub(super) fn routed_on(
        &self,
        ti: usize,
        order: &Order,
    ) -> Option<HashMap<Vec<Datum>, Vec<u32>>> {
        let (_, found) = self
            .routed
            .as_ref()
            .filter(|(t, _)| *t == ti && order.table_order)?;
        let mut by: HashMap<Vec<Datum>, Vec<u32>> = HashMap::new();
        for (row, block) in found {
            let held = order.columns.iter().map(|&c| row[c].clone()).collect();
            by.entry(held).or_default().push(*block);
        }
        Some(by)
    }

    /// A question whose WITH holds writes, in a statement that draws: each write a step the
    /// statement holds, read by the question a row at a time, as 18.6 pulls a write in a WITH as
    /// its reader reads it (an INSERT's rows each made as reached, an UPDATE's or a DELETE's rows
    /// found as its first is reached and each changed as reached; any other write's found and made
    /// whole first, on the statement's snapshot); what no reader finished made to its end after the
    /// question, the WITH's last first; then every write's changes apply.
    fn written_pulled(
        &mut self,
        writes: Vec<(String, Statement)>,
        question: &str,
        done: &mut Done,
    ) -> Result<bool> {
        let _round = self.entered_round(&self.reader.room());
        let mut held = Vec::new();
        let mut steps: Vec<(String, std::rc::Rc<super::pulled::Pulled>)> = Vec::new();
        let mut returning: Vec<(String, bool)> = Vec::new();
        let mut inserting: Vec<(usize, std::rc::Rc<std::cell::RefCell<Vec<Change>>>)> = Vec::new();
        for (name, st) in writes {
            let (insert, ret) = match &st {
                Statement::Returning { write, alias, items } => {
                    (&**write, Some((write.as_ref().clone(), alias.clone(), items.clone())))
                }
                st => (st, None),
            };
            if let Statement::Insert { table, source, .. } = insert {
                let changes = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
                let (names, types) = match &ret {
                    Some((w, a, i)) => {
                        // The relations its RETURNING reads beside the row (a MERGE's source), by
                        // their columns, its question read for them alone.
                        *self.kept_from.get_mut() = Default::default();
                        if let Source::Select { question, .. } = source {
                            if question.contains(FROM_READ) {
                                let _probing = super::sequences::probing();
                                let (none, _) = self.answer(&format!("{question} LIMIT 0"), None)?;
                                let stated = stated_types(&self.catalog, question);
                                let layout = from_read_to(&none, none.num_columns(), &stated)?
                                    .map(|f| f.0)
                                    .unwrap_or_default();
                                self.kept_from.get_mut().0 = layout;
                            }
                        }
                        let b = self.returned(w, a, i, Vec::new())?;
                        let mut types = answer_types(&b)?;
                        for (t, s) in types.iter_mut().zip(self.returning_types(w, a, i)) {
                            *t = s.unwrap_or(*t);
                        }
                        (
                            b.schema().fields().iter().map(|f| f.name().clone()).collect(),
                            types.into_iter().map(Some).collect(),
                        )
                    }
                    None => (Vec::new(), Vec::new()),
                };
                let making = Inserting {
                    table: *table,
                    source: Some(source.clone()),
                    rows: Vec::new(),
                    computed: Vec::new(),
                    late: None,
                    from: None,
                    at: 0,
                    keys: None,
                    returning: ret,
                    changes: changes.clone(),
                };
                returning.push((name.clone(), !names.is_empty()));
                steps.push((name, super::pulled::Pulled::new(names, types, Box::new(making))));
                inserting.push((*table, changes));
                continue;
            }
            if let Statement::Set { table, .. }
            | Statement::Update { table, .. }
            | Statement::Delete { table, .. } = insert
            {
                let changes = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
                let (names, types) = match &ret {
                    Some((w, a, i)) => {
                        // The relations of its FROM or USING RETURNING reads, by their columns.
                        if let Statement::Set { find, .. } | Statement::Delete { find, .. } =
                            insert
                        {
                            if find.contains(FROM_READ) {
                                let (none, _) = self.answer(&format!("{find} LIMIT 0"), None)?;
                                let layout = from_found(&self.catalog, find, &none)?
                                    .map(|f| f.0)
                                    .unwrap_or_default();
                                *self.kept_from.get_mut() = (layout, Default::default());
                            }
                        }
                        let b = self.returned(w, a, i, Vec::new())?;
                        let mut types = answer_types(&b)?;
                        for (t, s) in types.iter_mut().zip(self.returning_types(w, a, i)) {
                            *t = s.unwrap_or(*t);
                        }
                        (
                            b.schema().fields().iter().map(|f| f.name().clone()).collect(),
                            types.into_iter().map(Some).collect(),
                        )
                    }
                    None => (Vec::new(), Vec::new()),
                };
                let making = Changing {
                    write: insert.clone(),
                    found: None,
                    at: 0,
                    returning: ret,
                    changes: changes.clone(),
                };
                returning.push((name.clone(), !names.is_empty()));
                steps.push((name, super::pulled::Pulled::new(names, types, Box::new(making))));
                inserting.push((*table, changes));
                continue;
            }
            let mut own = Done::default();
            self.dry = Some(Vec::new());
            let ran = match &st {
                Statement::Returning { write, alias, items } => {
                    self.kept = Some(Vec::new());
                    *self.kept_from.get_mut() = Default::default();
                    let ran = self.write_rows((**write).clone(), &mut own, &mut None);
                    let kept = self.kept.take().unwrap_or_default();
                    ran.and_then(|_| self.returned(write, alias, items, kept).map(Some))
                }
                st => self.write_rows(st.clone(), &mut own, &mut None).map(|_| None),
            };
            held.extend(self.dry.take().unwrap_or_default());
            let (names, types, rows) = match ran? {
                Some(b) => (
                    b.schema().fields().iter().map(|f| f.name().clone()).collect(),
                    answer_types(&b)?.into_iter().map(Some).collect(),
                    super::pulled::values_of(&b)?,
                ),
                None => (Vec::new(), Vec::new(), Vec::new()),
            };
            returning.push((name.clone(), !names.is_empty()));
            let given = super::pulled::Given(rows.into_iter());
            let step = super::pulled::Pulled::new(names, types, Box::new(given));
            steps.push((name, step));
        }
        // Each write's query read as the step the statement holds, of the rows it returns; one
        // returning none refused where the question reads it, as PostgreSQL's parser refuses it.
        let mut q = match super::image::parse_sql(question)?.pop() {
            Some(sqlparser::ast::Statement::Query(q)) => q,
            _ => unreachable!("a question"),
        };
        let mut read: Vec<String> = Vec::new();
        let _ = sqlparser::ast::visit_relations(&q, |n| {
            read.push(crate::catalog::object_name(n));
            std::ops::ControlFlow::<()>::Continue(())
        });
        let with = q.with.as_mut().expect("a WITH");
        let mut kept_ctes = Vec::new();
        for mut cte in std::mem::take(&mut with.cte_tables) {
            let name = crate::catalog::ident(&cte.alias.name);
            let Some((_, returns)) = returning
                .iter()
                .find(|(n, _)| *n == name)
                .filter(|_| statement::writes_query(&cte.query))
            else {
                kept_ctes.push(cte);
                continue;
            };
            if !read.iter().any(|r| *r == name) {
                continue;
            }
            if !returns {
                return Err(Error::coded("0A000", format!(
                    "WITH query \"{name}\" does not have a RETURNING clause"
                )));
            }
            // In the question's text a query of its columns and types alone, which the held step
            // stands in for.
            let p = &steps.iter().find(|(n, _)| *n == name).expect("a step").1;
            let items = p
                .names
                .iter()
                .zip(&p.types)
                .map(|(n, t)| match t {
                    Some(t) => format!("NULL::{} AS {}", super::typed::type_name(*t), quoted(n)),
                    None => format!("NULL AS {}", quoted(n)),
                })
                .collect::<Vec<_>>()
                .join(", ");
            match super::image::parse_sql(&format!("SELECT {items} WHERE false"))?.pop() {
                Some(sqlparser::ast::Statement::Query(b)) => cte.query = b,
                _ => unreachable!("a question"),
            }
            cte.materialized = Some(sqlparser::ast::CteAsMaterialized::Materialized);
            kept_ctes.push(cte);
        }
        with.cte_tables = kept_ctes;
        if with.cte_tables.is_empty() {
            q.with = None;
        }
        {
            let _held = super::pulled::holding(steps.clone());
            let (batch, _) = self.answer(&super::image::written(&q), None)?;
            done.rows = batch.num_rows() as u64;
            done.answer = Some(batch);
            // What no reader finished, the WITH's last write first, as 18.6 shuts its writes down.
            for (_, p) in steps.iter().rev() {
                p.finish(&*self)?;
            }
        }
        let mut changed = false;
        for h in held {
            changed |= !h.1.is_empty();
            let (rewritten, orders) = self.apply_held(h)?;
            done.rewritten += rewritten;
            done.orders += orders;
        }
        for (table, changes) in inserting {
            let changes = std::mem::take(&mut *changes.borrow_mut());
            changed |= !changes.is_empty();
            let (rewritten, orders) = self.apply_found(table, changes, None)?;
            done.rewritten += rewritten;
            done.orders += orders;
        }
        Ok(changed)
    }

    /// A statement whose WITH holds writes: each write finds its rows and makes its changes on the
    /// statement's one snapshot, held unapplied, its RETURNING read over them, those its own part
    /// reads first, in the WITH's order, a row an earlier write changed left by a later one; its
    /// own part, a question or a write, read on that snapshot, each write's query read as the rows
    /// it returns, before the writes it does not read, the WITH's last first; then every change
    /// applies, in that order.
    fn written_with(
        &mut self,
        writes: Vec<(String, Statement)>,
        question: &str,
        done: &mut Done,
    ) -> Result<bool> {
        let q = match super::image::parse_sql(question)?.pop() {
            Some(sqlparser::ast::Statement::Query(q)) => q,
            _ => unreachable!("a question"),
        };
        let writing = matches!(
            q.body.as_ref(),
            sqlparser::ast::SetExpr::Insert(_)
                | sqlparser::ast::SetExpr::Update(_)
                | sqlparser::ast::SetExpr::Delete(_)
        );
        if self.pulled && super::sequences::on_tab() && !writing {
            return self.written_pulled(writes, question, done);
        }
        // One round for the statement, its writes' held changes in its room.
        let _round = self.entered_round(&self.reader.room());
        self.seen_changed = Some(Default::default());
        let wrote = self.written_whole(writes, q, writing, done);
        self.seen_changed = None;
        wrote
    }

    /// A write in WITH found and made on the statement's snapshot, its changes held: those changes,
    /// its RETURNING's rows, and how many rows it wrote. The rows it changed are left by the writes
    /// after it.
    fn written_dry(&mut self, st: &Statement) -> Result<(Vec<Held>, Option<Returned>, u64)> {
        let mut own = Done::default();
        self.dry = Some(Vec::new());
        let ran = match st {
            Statement::Returning { alias, items, .. } if draw_turns_on_ctid(items, alias) => {
                Err(Error::new(
                    "a RETURNING entry whose draw turns on ctid is not read: a row's place is \
                     known only once the write's draws are made",
                ))
            }
            Statement::Returning { write, alias, items } => {
                self.kept = Some(Vec::new());
                *self.kept_from.get_mut() = Default::default();
                let ran = self.write_rows((**write).clone(), &mut own, &mut None);
                let kept = self.kept.take().unwrap_or_default();
                ran.and_then(|_| self.returned(write, alias, items, kept)).and_then(|b| {
                    // Each column's type as its list types it over its table and the relations it
                    // was joined with, where no row it returned holds a value to type it by, or an
                    // integer the answer holds wider than the list states it.
                    let mut types = answer_types(&b)?;
                    let stated = self.returning_types(write, alias, items);
                    let whole = stated.len() == types.len();
                    for (k, (t, s)) in types.iter_mut().zip(stated).enumerate() {
                        let none = b.num_rows() == 0 || whole && b.column(k).null_count() == b.num_rows();
                        let narrower = whole && t.is_integer() && s.is_some_and(|s| s.is_integer());
                        if none || narrower {
                            *t = s.unwrap_or(*t);
                        }
                    }
                    Ok(Some((b, types)))
                })
            }
            st => self.write_rows(st.clone(), &mut own, &mut None).map(|_| None),
        };
        let held = self.dry.take().unwrap_or_default();
        let batch = ran?;
        Ok((held, batch, own.rows))
    }

    /// Whether a write reads its own rows through the file's VOLATILE functions that read
    /// relations: in its question, its VALUES rows, its values set or its finder.
    fn reads_its_write(&self, st: &Statement) -> bool {
        if self.catalog.functions.is_empty() {
            return false;
        }
        let mut questions: Vec<&str> = Vec::new();
        let mut values: Vec<&str> = Vec::new();
        match st.written() {
            Statement::Insert { source, .. } => match source {
                Source::Select { question, .. } | Source::Query { question, .. } => {
                    questions.push(question)
                }
                Source::Computed(rows) => {
                    questions.extend(rows.iter().filter_map(|(_, q)| q.as_deref()));
                    for (r, _) in rows {
                        values.extend(r.iter().filter_map(|f| match f {
                            Fill::Expression(e) => Some(e.as_str()),
                            _ => None,
                        }));
                    }
                }
                _ => {}
            },
            Statement::Set { find, sets, .. } => {
                questions.push(find);
                values.extend(sets.iter().filter_map(|(_, f)| match f {
                    Fill::Expression(e) => Some(e.as_str()),
                    _ => None,
                }));
            }
            Statement::Update { find, .. } | Statement::Delete { find, .. } => questions.push(find),
            _ => {}
        }
        questions.iter().any(|q| {
            super::image::parse_sql(q).is_ok_and(|p| super::own::sees_its_write(&self.catalog, &p))
        }) || values.iter().any(|v| {
            super::image::parse_expr(v).is_ok_and(|e| super::own::sees_its_write(&self.catalog, &e))
        })
    }

    /// A RETURNING list's columns' types as it types them over its table, read by the name the
    /// write reads it by: none where it does not type so.
    fn returning_types(
        &self,
        write: &Statement,
        alias: &str,
        items: &[sqlparser::ast::SelectItem],
    ) -> Vec<Option<ColumnType>> {
        let (Statement::Insert { table, .. }
        | Statement::Set { table, .. }
        | Statement::Update { table, .. }
        | Statement::Delete { table, .. }) = write.written()
        else {
            return Vec::new();
        };
        let list = items
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let t = &self.catalog.tables[*table];
        // Each relation of its FROM or USING it reads, by its columns' types.
        let from: String = self
            .kept_from
            .borrow()
            .0
            .iter()
            .map(|(n, cols)| {
                let read = cols
                    .iter()
                    .map(|(c, ty)| format!("NULL::{} AS {}", super::typed::type_name(*ty), quoted(c)))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(", (SELECT {read}) AS {}", quoted(n))
            })
            .collect();
        stated_types(
            &self.catalog,
            &format!(
                "SELECT {list} FROM {} AS {}{from}",
                crate::path::spelled(&t.name),
                quoted(alias)
            ),
        )
    }

    /// `written_with`'s writes found and made whole before its own part.
    fn written_whole(
        &mut self,
        writes: Vec<(String, Statement)>,
        mut q: Box<sqlparser::ast::Query>,
        writing: bool,
        done: &mut Done,
    ) -> Result<bool> {
        // What its own part reads, the WITH's writes taken out of it.
        let mut read: Vec<String> = Vec::new();
        {
            let mut own = (*q).clone();
            if let Some(w) = own.with.as_mut() {
                w.cte_tables.retain(|c| !statement::writes_query(&c.query));
            }
            let _ = sqlparser::ast::visit_relations(&own, |n| {
                read.push(crate::catalog::object_name(n));
                std::ops::ControlFlow::<()>::Continue(())
            });
        }
        let (first, after): (Vec<_>, Vec<_>) =
            writes.into_iter().partition(|(name, _)| read.contains(name));
        let mut held = Vec::new();
        let mut returned: Vec<(String, Option<Returns>)> = Vec::new();
        for (name, st) in first {
            let (h, b, _) = self.written_dry(&st)?;
            held.extend(h);
            returned.push((name, b.map(Returns::of).transpose()?));
        }
        if writing {
            // Its own write, read on the snapshot: each write's query it reads the step the
            // statement holds of the rows it returned, standing in the text of each part for a
            // query of its columns and types alone; the WITH's questions on its parts.
            let _round = self.entered_round(&self.reader.room());
            let mut steps = Vec::new();
            let with = q.with.as_mut().expect("a WITH");
            let mut kept_ctes = Vec::new();
            for mut cte in std::mem::take(&mut with.cte_tables) {
                let name = crate::catalog::ident(&cte.alias.name);
                if !statement::writes_query(&cte.query) {
                    kept_ctes.push(cte);
                    continue;
                }
                match returned.iter_mut().find(|(n, _)| *n == name).and_then(|(_, b)| b.take()) {
                    Some(r) => {
                        cte.query = Box::new(typed_query(&r.names, &r.types)?);
                        cte.materialized = Some(sqlparser::ast::CteAsMaterialized::Materialized);
                        kept_ctes.push(cte);
                        let types = r.types.iter().map(|&t| Some(t)).collect();
                        steps.push((name, super::pulled::Pulled::made(r.names, types, r.rows)));
                    }
                    None if read.contains(&name) => {
                        return Err(Error::coded(
                            "0A000",
                            format!("WITH query \"{name}\" does not have a RETURNING clause"),
                        ))
                    }
                    None => {}
                }
            }
            with.cte_tables = kept_ctes;
            let text = match with.cte_tables.is_empty() {
                true => super::image::written(&*q.body),
                false => super::image::written(&q),
            };
            let st = statement::parse(&self.catalog, &text)?;
            let _held = super::pulled::holding(steps);
            let (h, b, rows) = self.written_dry(&st)?;
            held.extend(h);
            done.statement = st.kind();
            done.rows = rows;
            done.answer = b.map(|(b, _)| b);
        }
        // The writes it does not read, the WITH's last first, as 18.6 shuts its writes down.
        for (name, st) in after.into_iter().rev() {
            let (h, b, _) = self.written_dry(&st)?;
            held.extend(h);
            returned.push((name, b.map(Returns::of).transpose()?));
        }
        if !writing {
            self.asked_with(q, returned, &read, done)?;
        }
        let mut changed = false;
        for h in held {
            changed |= !h.1.is_empty();
            let (rewritten, orders) = self.apply_held(h)?;
            done.rewritten += rewritten;
            done.orders += orders;
        }
        Ok(changed)
    }

    /// A statement's question over its WITH's writes, each write's query read as a function
    /// handed for the question alone, of the rows it returns; one returning none refused where the
    /// question reads it, as PostgreSQL's parser refuses it.
    fn asked_with(
        &mut self,
        mut q: Box<sqlparser::ast::Query>,
        mut returned: Vec<(String, Option<Returns>)>,
        read: &[String],
        done: &mut Done,
    ) -> Result<()> {
        let mut handed = self.functions.clone();
        let with = q.with.as_mut().expect("a WITH");
        let mut kept_ctes = Vec::new();
        for (k, mut cte) in std::mem::take(&mut with.cte_tables).into_iter().enumerate() {
            let Some((name, held)) = returned
                .iter_mut()
                .find(|(n, _)| *n == crate::catalog::ident(&cte.alias.name))
                .filter(|_| statement::writes_query(&cte.query))
            else {
                kept_ctes.push(cte);
                continue;
            };
            let Some(r) = held.take() else {
                if read.iter().any(|r| r == name) {
                    return Err(Error::coded(
                        "0A000",
                        format!("WITH query \"{name}\" does not have a RETURNING clause"),
                    ));
                }
                continue;
            };
            let named: Vec<(&str, ColumnType)> =
                r.names.iter().map(String::as_str).zip(r.types.iter().copied()).collect();
            let row = super::handed::row_type(&format!("{KEPT}with{k}"), &named);
            // Its rows read back each time the question reads them.
            let rows = std::rc::Rc::new(r.rows);
            let each = move |_: &[super::Value]| {
                let mut out = Vec::with_capacity(rows.len());
                rows.each_chunk(&mut |c| {
                    for v in c {
                        out.push(super::Value::row(row, v)?);
                    }
                    Ok(())
                })?;
                Ok(out)
            };
            let f = format!("{KEPT}with{k}");
            super::handed::hand(
                &mut handed,
                &self.catalog,
                super::handed::Function::set_returning(&f, &[], row, each),
            )?;
            let body = format!("SELECT * FROM {}()", quoted(&f));
            match super::image::parse_sql(&body)?.pop() {
                Some(sqlparser::ast::Statement::Query(b)) => cte.query = b,
                _ => unreachable!("a question"),
            }
            kept_ctes.push(cte);
        }
        with.cte_tables = kept_ctes;
        if with.cte_tables.is_empty() {
            q.with = None;
        }
        let _held = super::handed::holding(&handed);
        let (batch, _) = self.answer(&super::image::written(&q), None)?;
        done.rows = batch.num_rows() as u64;
        done.answer = Some(batch);
        Ok(())
    }

    /// A RETURNING list with each subquery reading nothing of its row in the value it made at the
    /// first row it was read on, as 18.6 makes such a subquery once; a subquery that reads the row
    /// is left to each row.
    fn made_once_in(
        &self,
        items: &[sqlparser::ast::SelectItem],
    ) -> Result<Vec<sqlparser::ast::SelectItem>> {
        use sqlparser::ast::{Expr, Ident, SelectItem};
        if ONCE.with(|o| o.borrow().is_none()) {
            return Ok(items.to_vec());
        }
        let mut subqueries = Vec::new();
        for i in items {
            if let SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } = i {
                super::pipeline::subqueries_in(e, &mut subqueries);
            }
        }
        for q in subqueries {
            let Expr::Subquery(_) = q else { continue };
            let key = super::image::written(q);
            if ONCE.with(|o| o.borrow().iter().flatten().any(|(k, ..)| *k == key)) {
                continue;
            }
            // One that names its row is refused where it is asked alone.
            let Ok((b, _)) = self.answer(&format!("SELECT {key}"), None) else {
                continue;
            };
            let ty = answer_types(&b)?[0];
            let v = rows_of(&b)?.into_iter().next().map_or(Datum::Null, |r| r[0].clone());
            let named = super::typed::type_name(ty);
            let value = match fill::text_of(&v, ty) {
                Some(s) => format!("'{}'::{named}", s.replace('\'', "''")),
                None => format!("NULL::{named}"),
            };
            let name = b.schema().field(0).name().clone();
            ONCE.with(|o| o.borrow_mut().as_mut().map(|v| v.push((key, value, name))));
        }
        let made = ONCE.with(|o| o.borrow().clone().unwrap_or_default());
        let value_of = |e: &Expr| -> Option<(Result<Expr>, String)> {
            let key = e.to_string();
            made.iter().find(|(k, ..)| *k == key).map(|(_, v, n)| {
                let v = super::image::parse_expr(v)
                    .map(|v| Expr::Nested(Box::new(v)))
                    .map_err(|e| Error::new(e.to_string()));
                (v, n.clone())
            })
        };
        let mut out = Vec::with_capacity(items.len());
        for i in items {
            out.push(match i {
                SelectItem::UnnamedExpr(e @ Expr::Subquery(_)) => match value_of(e) {
                    Some((v, name)) => SelectItem::ExprWithAlias {
                        expr: v?,
                        alias: Ident::with_quote('"', name),
                    },
                    None => i.clone(),
                },
                _ => {
                    let mut i = i.clone();
                    let mut failed = None;
                    let _ = sqlparser::ast::visit_expressions_mut(&mut i, |e| {
                        if let Expr::Subquery(_) = e {
                            match value_of(e) {
                                Some((Ok(v), _)) => *e = v,
                                Some((Err(x), _)) => failed = Some(x),
                                None => {}
                            }
                        }
                        std::ops::ControlFlow::<()>::Continue(())
                    });
                    if let Some(x) = failed {
                        return Err(x);
                    }
                    i
                }
            });
        }
        Ok(out)
    }

    /// A write's RETURNING: its list read as a question over the rows it changed, by the name
    /// `alias` reads its table, each row its table's columns as the write left them (as it found
    /// them, for a DELETE) and, under `old` and `new`, as it found them and as it left them, NULL
    /// where it found none or left none, as PostgreSQL 18 reads them; and each relation of its
    /// FROM or USING it reads, by the name that relation goes by, as the row was joined with it.
    pub(super) fn returned(
        &self,
        write: &Statement,
        alias: &str,
        items: &[sqlparser::ast::SelectItem],
        kept: Vec<Change>,
    ) -> Result<RecordBatch> {
        let (Statement::Insert { table, .. }
        | Statement::Set { table, .. }
        | Statement::Update { table, .. }
        | Statement::Delete { table, .. }) = write.written()
        else {
            unreachable!("a write returns rows")
        };
        let t = &self.catalog.tables[*table];
        let deleting = matches!(write.written(), Statement::Delete { .. });
        // Its FROM's or USING's values for these rows, in the order they were kept.
        let (from, mut joined) = {
            let mut k = self.kept_from.borrow_mut();
            let take = match k.0.is_empty() {
                true => 0,
                false => kept.len().min(k.1.len()),
            };
            let drained = k.1.drain(..take).collect::<Vec<_>>();
            // Read only for its draws, its FROM's values kept for its reading once more.
            if PLACES.with(|p| matches!(*p.borrow(), Some(Places::Drawn))) {
                DRAWN_FROM.with(|d| d.borrow_mut().extend(drained.iter().cloned()));
            }
            (k.0.clone(), drained.into_iter())
        };
        let from_name = |n: &str, c: &str| format!("{FROM_READ}{n}{KEPT}{c}");
        let mut fields: Vec<(String, ColumnType)> = Vec::new();
        for side in [None, Some("old"), Some("new")] {
            for c in &t.columns {
                fields.push((kept_name(side, &c.name), c.ty));
            }
        }
        for (n, cols) in &from {
            fields.extend(cols.iter().map(|(c, ty)| (from_name(n, c), *ty)));
        }
        // The table each row lies in, its `tableoid`.
        fields.push((crate::hierarchy::TABLEOID.to_string(), ColumnType::Oid));
        // The place each row lies at, its `ctid`, where the list reads it.
        fields.push((crate::hierarchy::CTID.to_string(), ColumnType::Tid));
        // The places it lay at as the write began and lies at as the write left it, `old.ctid` and
        // `new.ctid`.
        for side in ["old", "new"] {
            fields.push((kept_name(Some(side), "ctid"), ColumnType::Tid));
        }
        // Whether the write found a row and left one, `old` and `new` there.
        for side in ["old", "new"] {
            fields.push((kept_name(Some(side), ""), ColumnType::Boolean));
        }
        // Read only for its draws, its places read once more where the commit lays them out.
        let unplaced = PLACES.with(|p| matches!(*p.borrow(), Some(Places::Drawn)));
        let mut places = match reads_ctid(items, alias) {
            false => None,
            true => match PLACES.with(|p| p.borrow_mut().take()) {
                Some(Places::Found(m)) => Some(m),
                Some(Places::Left) => Some(self.places(t)?),
                Some(Places::Drawn) => None,
                _ => {
                    return Err(Error::new(
                        "RETURNING ctid is not read where its write's rows are held unapplied as \
                         it is read: a write inside WITH, or a RETURNING holding a subquery",
                    ))
                }
            },
        };
        // Its rows' places as it began: found then, or now where its rows are held unapplied.
        let kept_olds = OLD_PLACES.with(|p| p.borrow_mut().take());
        let from_kept = kept_olds.is_some();
        let mut olds = match (reads_old_ctid(items, alias), kept_olds) {
            (true, None) if self.dry.is_some() => Some(self.places(t)?),
            (true, None) => {
                return Err(Error::new(
                    "RETURNING old.ctid is not read where its write's rows are made a row at a time \
                     inside WITH",
                ))
            }
            (_, kept) => kept,
        };
        let width = from.iter().map(|(_, c)| c.len()).sum::<usize>();
        let named: Vec<(&str, ColumnType)> = fields.iter().map(|(n, ty)| (n.as_str(), *ty)).collect();
        let row = super::handed::row_type(&format!("{KEPT}returned"), &named);
        let values = |r: Option<&Row>| -> Result<Vec<super::Value>> {
            Ok(match r {
                None => vec![super::Value::Null; t.columns.len()],
                Some(r) => fill::with_virtual(t, r)?
                    .iter()
                    .zip(&t.columns)
                    .map(|(d, c)| fill::value_of(d, c.ty))
                    .collect(),
            })
        };
        let mut rows = Vec::with_capacity(kept.len());
        for c in &kept {
            let (old, new) = match c {
                Change::Insert(n) => (None, Some(n)),
                Change::Delete(o) => (Some(o), None),
                Change::Replace(o, n) => (Some(o), Some(n)),
            };
            let mut v = values(if deleting { old } else { new })?;
            v.extend(values(old)?);
            v.extend(values(new)?);
            if !from.is_empty() {
                v.extend(joined.next().unwrap_or_else(|| vec![super::Value::Null; width]));
            }
            let lies = self.lies_in(t, if deleting { old } else { new })?;
            let key = crate::scalars::unsigned_key(u64::from(lies), 32);
            v.push(fill::value_of(&Datum::Int(key), ColumnType::Oid));
            let at = match places.as_mut() {
                None => None,
                Some(m) => {
                    let row = self.row_text(t, if deleting { old } else { new })?;
                    m.get_mut(&(key, row)).filter(|at| !at.is_empty()).map(|at| at.remove(0))
                }
            };
            let old_at = match (olds.as_mut(), old) {
                (Some(m), Some(o)) => {
                    let lay = self.lies_in(t, Some(o))?;
                    let lay = crate::scalars::unsigned_key(u64::from(lay), 32);
                    let row = self.row_text(t, Some(o))?;
                    m.get_mut(&(lay, row)).filter(|at| !at.is_empty()).map(|at| at.remove(0))
                }
                _ => None,
            };
            let new_at = new.and(at).filter(|_| !deleting);
            for at in [at, old_at, new_at] {
                v.push(match at {
                    Some(at) => fill::value_of(&Datum::Int(at), ColumnType::Tid),
                    None => super::Value::Null,
                });
            }
            v.extend([super::Value::Bool(old.is_some()), super::Value::Bool(new.is_some())]);
            rows.push(super::Value::row(row, v)?);
        }
        // A write that returns its rows one at a time finds the next row's place where it left it.
        PLACES.with(|p| {
            *p.borrow_mut() = match unplaced {
                true => Some(Places::Drawn),
                false => places.map(Places::Found),
            }
        });
        if from_kept {
            OLD_PLACES.with(|p| *p.borrow_mut() = olds);
        }
        let items = &self.made_once_in(items)?;
        let list = returning_list(t, alias, items, &from)?;
        let name = format!("{KEPT}returned");
        let f = super::handed::Function::set_returning(&name, &[], row, move |_| Ok(rows.clone()));
        let mut handed = self.functions.clone();
        super::handed::hand(&mut handed, &self.catalog, f)?;
        let _held = super::handed::holding(&handed);
        // Each relation of its FROM or USING read from the row's own fields, by its own name.
        let laterals: String = from
            .iter()
            .map(|(n, cols)| {
                let read = cols
                    .iter()
                    .map(|(c, _)| {
                        format!("{}.{} AS {}", quoted(alias), quoted(&from_name(n, c)), quoted(c))
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(", LATERAL (SELECT {read}) AS {}", quoted(n))
            })
            .collect();
        let (batch, _) = self.answer(
            &format!("SELECT {list} FROM {}() AS {}{laterals}", quoted(&name), quoted(alias)),
            None,
        )?;
        Ok(batch)
    }

    /// A statement alone's RETURNING whose list reads `ctid`, read whole once over the rows it
    /// changed, each at the place the next question finds it: on the root its commit has laid out
    /// before that root is written, or, where it changed none, on the round's own.
    fn relaid(&self, r: Relaid) -> Result<RecordBatch> {
        *self.kept_from.borrow_mut() = r.from;
        PLACES.with(|p| *p.borrow_mut() = Some(Places::Left));
        OLD_PLACES.with(|p| *p.borrow_mut() = r.old);
        let read = {
            let _once = made_once();
            let _answering = super::sequences::answering(r.drawn);
            self.returned(&r.write, &r.alias, &r.items, r.kept)
        };
        PLACES.with(|p| p.borrow_mut().take());
        OLD_PLACES.with(|p| p.borrow_mut().take());
        read
    }

    /// Each row of a table as the file holds it now, by the table it lies in and its columns' text,
    /// to the places it lies at, in the order they are read.
    fn places(
        &self,
        t: &Table,
    ) -> Result<std::collections::HashMap<(i64, Vec<Option<String>>), Vec<i64>>> {
        let columns: String = t
            .columns
            .iter()
            .map(|c| format!(", CAST({} AS text)", quoted(&c.name)))
            .collect();
        let (b, _) = self.answer(
            &format!("SELECT ctid, tableoid{columns} FROM {}", crate::path::spelled(&t.name)),
            None,
        )?;
        let mut out: std::collections::HashMap<_, Vec<i64>> = Default::default();
        for r in 0..b.num_rows() {
            let at = crate::scalars::scalar_key_at(ColumnType::Tid, b.column(0).as_ref(), r);
            let lies = crate::scalars::scalar_key_at(ColumnType::Oid, b.column(1).as_ref(), r);
            let (Some(at), Some(lies)) = (at, lies) else {
                continue;
            };
            let text = (2..b.num_columns())
                .map(|c| {
                    let a = b.column(c);
                    match a.is_null(r) {
                        true => Ok(None),
                        false => arrow::util::display::array_value_to_string(a.as_ref(), r).map(Some),
                    }
                })
                .collect::<std::result::Result<Vec<_>, _>>()?;
            out.entry((lies, text)).or_default().push(at);
        }
        Ok(out)
    }

    /// A row's columns' text, as `places` reads them, its virtual columns among them.
    fn row_text(&self, t: &Table, row: Option<&Row>) -> Result<Vec<Option<String>>> {
        let Some(row) = row else {
            return Ok(Vec::new());
        };
        Ok(fill::with_virtual(t, row)?
            .iter()
            .zip(&t.columns)
            .map(|(d, c)| fill::text_of(d, c.ty))
            .collect())
    }

    /// A list's sub-SELECT in ON CONFLICT DO UPDATE asked as `on_conflict_asked` asks a value: its
    /// one row's value as the answer holds it, NULL where it gives none.
    fn on_conflict_row(
        &self,
        t: &Table,
        held: &Row,
        proposed: &Row,
        e: &sqlparser::ast::Expr,
        alias: &str,
    ) -> Result<Datum> {
        let (_, rows) = self.on_conflict_answer(t, held, proposed, e, alias)?;
        Ok(rows.first().map_or(Datum::Null, |r| r[0].clone()))
    }

    /// An ON CONFLICT DO UPDATE's value or condition that holds a subquery, asked as a question over
    /// the row held, by the name the table goes by, and the row proposed, as `excluded`.
    fn on_conflict_asked(
        &self,
        t: &Table,
        held: &Row,
        proposed: &Row,
        e: &sqlparser::ast::Expr,
        alias: &str,
    ) -> Result<super::Value> {
        let (types, rows) = self.on_conflict_answer(t, held, proposed, e, alias)?;
        Ok(match rows.first() {
            Some(r) => fill::value_of(&r[0], types[0]),
            None => super::Value::Null,
        })
    }

    /// `on_conflict_asked`'s question, its answer's types and rows.
    fn on_conflict_answer(
        &self,
        t: &Table,
        held: &Row,
        proposed: &Row,
        e: &sqlparser::ast::Expr,
        alias: &str,
    ) -> Result<(Vec<ColumnType>, Vec<Vec<Datum>>)> {
        let named: Vec<(&str, ColumnType)> =
            t.columns.iter().map(|c| (c.name.as_str(), c.ty)).collect();
        let mut handed = self.functions.clone();
        let mut from = Vec::new();
        for (side, r, by) in [("held", held, alias), ("excluded", proposed, "excluded")] {
            let name = format!("{KEPT}{side}");
            let row = super::handed::row_type(&name, &named);
            let values: Vec<super::Value> = fill::with_virtual(t, r)?
                .iter()
                .zip(&t.columns)
                .map(|(d, c)| fill::value_of(d, c.ty))
                .collect();
            let one = super::Value::row(row, values)?;
            let f = super::handed::Function::set_returning(&name, &[], row, move |_| {
                Ok(vec![one.clone()])
            });
            super::handed::hand(&mut handed, &self.catalog, f)?;
            from.push(format!("{}() AS {}", quoted(&name), quoted(by)));
        }
        let _held = super::handed::holding(&handed);
        let e = fill::by_its_name(t, e, alias);
        let (batch, _) = self.answer(&format!("SELECT ({e}) FROM {}", from.join(", ")), None)?;
        Ok((answer_types(&batch)?, rows_of(&batch)?))
    }

    /// The rows an INSERT gives, each cell a value or its column's DEFAULT: the DEFAULTs filled,
    /// the stored generated columns computed and the CHECKs checked, each row beside the row its
    /// question answered, of the answer's `types`: a cell the question answers, or a DEFAULT it
    /// drew, read from it. A value given to a generated column, or to an identity GENERATED ALWAYS,
    /// is refused, as PostgreSQL refuses it. Where a row takes a sequence's DEFAULT, each row
    /// is filled and checked, its keys among them (`keyed`), before the next, and a sequence hands
    /// the statement only the values the rows before a refused one and it took.
    fn filled_from(
        &mut self,
        table: usize,
        rows: Vec<(Vec<Fill>, Row)>,
        types: &[ColumnType],
        keyed: bool,
    ) -> Result<Vec<Row>> {
        let t = self.catalog.tables[table].clone();
        given_refused(&t, rows.iter().map(|(r, _)| r))?;
        self.reads_its_writes(&t, rows.len(), defaults_taken(&t, rows.iter().map(|(r, _)| r)))?;
        let Some(defaults) = self.defaults_drawn(&t, rows.iter().map(|(r, _)| r))? else {
            let mut drawn = self.draws(&t, defaults_taken(&t, rows.iter().map(|(r, _)| r)))?;
            // Where RETURNING is read as each row is made, the row is checked first.
            let made = self.returning.as_ref().is_some_and(|r| r.in_making);
            let mut keys = RowKeys::of(&*self, &t, keyed && made)?;
            let mut out = Vec::with_capacity(rows.len());
            for (r, a) in rows {
                let row = self.row_filled(&t, r, &a, types, &mut drawn)?;
                keys.check(&*self, table, &t, &row)?;
                self.return_made(&row)?;
                out.push(row);
            }
            return Ok(out);
        };
        let mut keys = RowKeys::of(&*self, &t, keyed)?;
        let mut out = Vec::with_capacity(rows.len());
        for (r, a) in &rows {
            let mut drawn = defaults.row(r, &mut |s| self.draw(s, 1).map(|v| v[0]))?;
            let row = self.row_filled(&t, r.clone(), a, types, &mut drawn)?;
            keys.check(&*self, table, &t, &row)?;
            self.return_made(&row)?;
            out.push(row);
        }
        Ok(out)
    }

    /// The rows a VALUES list gives where a cell is an expression, as 18.6 makes them row by row:
    /// every row's expressions typed against their columns first; then each row's question answered
    /// as the reader answers one, its expressions computed and its DEFAULTs drawn in their order
    /// among its calls, and the row filled and checked before the next is computed. One row is a
    /// select list (`one`): each row its question answers is a row given, none where it answers none.
    fn computed(
        &mut self,
        table: usize,
        rows: Vec<(Vec<Fill>, Option<String>)>,
        one: bool,
        keyed: bool,
    ) -> Result<Vec<Row>> {
        let t = self.catalog.tables[table].clone();
        self.computed_typed(&t, &rows)?;
        self.reads_its_writes(&t, rows.len(), defaults_taken(&t, rows.iter().map(|(r, _)| r)))?;
        let on_tab = super::sequences::on_tab();
        let mut defaults = self.defaults_drawn(&t, rows.iter().map(|(r, _)| r))?;
        let mut drawn = match defaults {
            Some(_) => HashMap::new(),
            None => self.draws(&t, defaults_taken(&t, rows.iter().map(|(r, _)| r)))?,
        };
        let draws = on_tab || defaults.is_some();
        let made = self.returning.as_ref().is_some_and(|r| r.in_making);
        let mut keys = RowKeys::of(&*self, &t, keyed && (draws || made))?;
        let mut out = Vec::with_capacity(rows.len());
        for (r, q) in &rows {
            let row = (&t, table, &r[..], q.as_deref(), one);
            out.extend(self.computed_row(row, on_tab, defaults.as_mut(), &mut drawn, &mut keys)?);
        }
        Ok(out)
    }

    /// One row of a VALUES list, as `computed` makes it: the rows its question answers, each filled
    /// and checked, and its RETURNING read where it is read as each row is made.
    #[allow(clippy::type_complexity)]
    fn computed_row(
        &mut self,
        (t, table, r, q, one): (&Table, usize, &[Fill], Option<&str>, bool),
        on_tab: bool,
        mut defaults: Option<&mut Defaults>,
        drawn: &mut HashMap<String, std::collections::VecDeque<i64>>,
        keys: &mut RowKeys,
    ) -> Result<Vec<Row>> {
        // A question that draws on the statement's tab: each row it makes filled as it is made.
        if let (Some(q), true) = (q, on_tab) {
            let mut made = self.drawn_each(table, q, r.to_vec(), keys)?;
            if !one {
                made.truncate(1);
                if made.is_empty() {
                    return Err(Error::new("a VALUES row's question answers its row"));
                }
            }
            return Ok(made);
        }
        let (answers, types) = match q {
            None => (vec![Row::new()], Vec::new()),
            Some(q) => {
                let (batch, _) = self.answer(q, None)?;
                let types = assigned_types(&self.catalog, q, &batch, table, &answered(r), false)?;
                let mut answers = rows_of(&batch)?;
                if !one {
                    answers.truncate(1);
                    if answers.is_empty() {
                        return Err(Error::new("a VALUES row's question answers its row"));
                    }
                }
                (answers, types)
            }
        };
        let mut out = Vec::new();
        for a in answers {
            let row = match defaults.as_deref_mut() {
                Some(d) => {
                    let mut mine = d.row(r, &mut |s| self.draw(s, 1).map(|v| v[0]))?;
                    self.row_filled(t, r.to_vec(), &a, &types, &mut mine)?
                }
                None => self.row_filled(t, r.to_vec(), &a, &types, drawn)?,
            };
            keys.check(&*self, table, t, &row)?;
            self.return_made(&row)?;
            out.push(row);
        }
        Ok(out)
    }

    /// Where a row of `rows` takes a sequence's DEFAULT, how the statement's DEFAULTs draw, a row
    /// at a time: on the tab where it runs on one, else from the file as each row is filled.
    fn defaults_drawn<'r>(
        &self,
        t: &Table,
        rows: impl Iterator<Item = &'r Vec<Fill>>,
    ) -> Result<Option<Defaults>> {
        let seqs: Vec<Option<String>> = t
            .columns
            .iter()
            .map(|c| match c.generated {
                Some(_) => None,
                None => sequence_of(&self.catalog, c),
            })
            .collect();
        let mut takes = false;
        for r in rows {
            takes |= r.iter().zip(&seqs).any(|(f, s)| matches!(f, Fill::Default) && s.is_some());
        }
        Ok(takes.then(|| Defaults {
            seqs,
            on_tab: super::sequences::on_tab(),
        }))
    }

    /// Refuses a write of several rows into `t` whose CHECK, domain, or DEFAULT of a column in
    /// `defaults` (each column and the rows taking it) calls a function whose statement reads `t`
    /// from a VOLATILE function: 18.6's sees the rows the write made before each, which the snail
    /// writes once every row is made.
    fn reads_its_writes(
        &self,
        t: &Table,
        rows: usize,
        defaults: impl Iterator<Item = (usize, usize)>,
    ) -> Result<()> {
        if rows < 2 || self.catalog.functions.is_empty() {
            return Ok(());
        }
        let taking: Vec<usize> = defaults.filter(|&(_, n)| n > 0).map(|(c, _)| c).collect();
        let mut exprs: Vec<&sqlparser::ast::Expr> =
            t.checks.iter().filter(|k| k.enforced).map(|k| &k.expr).collect();
        for (c, col) in t.columns.iter().enumerate() {
            let takes = taking.contains(&c);
            if takes {
                exprs.extend(col.default.as_ref());
            }
            let mut named = col.domain.as_deref();
            while let Some(d) = named.and_then(|n| self.catalog.domains.iter().find(|d| d.name == n)) {
                exprs.extend(d.checks.iter().map(|k| &k.check));
                exprs.extend(d.default.as_ref().filter(|_| takes && col.default.is_none()));
                named = Some(&d.base);
            }
        }
        match exprs
            .into_iter()
            .find_map(|e| super::own::reads_written(&self.catalog, e, &t.name))
        {
            Some(g) => Err(Error::new(format!(
                "{g} reads {}, which the statement writes: a VOLATILE function's statement in a \
                 CHECK, a domain or a DEFAULT sees the rows written before its own, and is called \
                 only where the statement writes one row",
                t.name
            ))),
            None => Ok(()),
        }
    }

    /// A VALUES list's rows given and typed against their columns, as `computed` reads them before
    /// any row is computed.
    fn computed_typed(&self, t: &Table, rows: &[(Vec<Fill>, Option<String>)]) -> Result<()> {
        given_refused(t, rows.iter().map(|(r, _)| r))?;
        for (r, q) in rows {
            let Some(q) = q else {
                continue;
            };
            let stated = stated_types(&self.catalog, q);
            for (c, k) in answered(r) {
                let col = &t.columns[c];
                if let Some(from) = stated
                    .get(k)
                    .copied()
                    .flatten()
                    .filter(|&from| !assignable(from, col.ty))
                {
                    return Err(not_assigned(col, from));
                }
            }
        }
        Ok(())
    }

    /// One row an INSERT gives, each cell filled: a value; the column of `answer`, of `types`, its
    /// question gave it, or the DEFAULT the question drew; else its DEFAULT, with the values drawn
    /// for the statement (`drawn`). Its stored generated columns are computed, and its domains,
    /// CHECKs and temporal keys checked.
    fn row_filled(
        &self,
        t: &Table,
        r: Vec<Fill>,
        answer: &[Datum],
        types: &[ColumnType],
        drawn: &mut std::collections::HashMap<String, std::collections::VecDeque<i64>>,
    ) -> Result<Row> {
        let mut row = Vec::with_capacity(r.len());
        for (c, f) in r.into_iter().enumerate() {
            let col = &t.columns[c];
            row.push(match f {
                Fill::Literal(d) => d,
                Fill::Answer(k) | Fill::Drawn(k) => {
                    fill::assign(answer[k].clone(), types[k], col.ty, &col.name)?
                }
                _ => self.default_of(t, c, drawn)?,
            });
        }
        // Its BEFORE INSERT triggers; a partitioned table's row meets its partition's.
        row = self.inserted_fired(t, row)?;
        fill::generate(t, &mut row)?;
        fill::check_domains_reading(&self.catalog.domains, t, &row, Some(self))?;
        // A row of a partitioned table is checked in the partition it is routed to; one written
        // into a partition, held to its bound after its CHECKs.
        if self.catalog.hierarchy.partitioned(&t.name).is_none() {
            fill::check_reading(t, &row, Some(self))?;
            self.bounds_held(t, &[&row])?;
        }
        fill::without_overlaps(t, &row)?;
        Ok(row)
    }

    /// A row a DELETE takes met by the table's BEFORE DELETE triggers, none of which a TRUNCATE
    /// fires.
    fn deleted_fired(&self, t: &Table, old: &Row) -> Result<()> {
        let replica = self.replica_role();
        if self.truncating || !fired::holds_any(&self.catalog, t, replica) {
            return Ok(());
        }
        fired::before_row(&self.catalog, t, Event::Delete, Some(old), old.clone(), &[], replica)?;
        Ok(())
    }

    /// The statement's triggers at one time, each table it writes in turn: an INSERT's, an
    /// UPDATE's (ON CONFLICT DO UPDATE's after its INSERT's), a DELETE's, a TRUNCATE's, each
    /// write of a WITH.
    fn statement_fired(&self, st: &Statement, timing: Timing) -> Result<()> {
        let replica = self.replica_role();
        let mut events: Vec<(usize, Event, Vec<usize>)> = Vec::new();
        fn of(st: &Statement, events: &mut Vec<(usize, Event, Vec<usize>)>) {
            match st {
                Statement::Insert { table, .. } => events.push((*table, Event::Insert, Vec::new())),
                Statement::Update { table, sets, .. } => {
                    events.push((*table, Event::Update, sets.iter().map(|(c, _)| *c).collect()))
                }
                Statement::Set { table, sets, .. } => {
                    events.push((*table, Event::Update, sets.iter().map(|(c, _)| *c).collect()))
                }
                Statement::Delete { table, .. } => events.push((*table, Event::Delete, Vec::new())),
                Statement::Truncate { tables, .. } => {
                    events.extend(tables.iter().map(|&t| (t, Event::Truncate, Vec::new())))
                }
                Statement::Returning { write, .. } | Statement::Checked { write, .. } => {
                    of(write, events)
                }
                Statement::OnConflict { insert, update, .. } => {
                    of(insert, events);
                    if let (Statement::Insert { table, .. }, Some(u)) = (&**insert, update) {
                        events.push((*table, Event::Update, u.0.iter().map(|(c, _)| *c).collect()));
                    }
                }
                Statement::Writes { writes, .. } => {
                    for (_, w) in writes {
                        of(w, events);
                    }
                }
                _ => {}
            }
        }
        of(st, &mut events);
        for (ti, event, set) in events {
            let t = &self.catalog.tables[ti];
            if fired::holds_any(&self.catalog, t, replica) {
                fired::statement(&self.catalog, t, event, timing, &set, replica)?;
            }
        }
        Ok(())
    }

    /// A table's changes queued for their AFTER events, each in its place: the foreign keys they
    /// touch, the EXCLUDE strands they write, and the AFTER ROW triggers they fire.
    pub(super) fn queued(&mut self, ti: usize, changes: &[Change]) -> Result<()> {
        let from = self.queue;
        self.queue += changes.len() as u64;
        self.touch(ti, changes, from);
        self.touch_exclusions(ti, changes);
        self.after_fired(ti, changes, from)
    }

    /// The AFTER ROW triggers a table's changes fire, each change in its place in the queue from
    /// `from` on: the first refusal kept for the statement's end, or, a constraint trigger's
    /// deferred, for the commit, with the place before which the keys' checks fire before it (a
    /// key's trigger fires before a trigger named after it, as 18.6 orders a row's by name).
    fn after_fired(&mut self, ti: usize, changes: &[Change], from: u64) -> Result<()> {
        let replica = self.replica_role();
        let t = &self.catalog.tables[ti];
        if self.truncating || self.committing || !fired::holds_any(&self.catalog, t, replica) {
            return Ok(());
        }
        for (q, c) in (from..).zip(changes) {
            let (event, old, new) = match c {
                Change::Insert(n) => (Event::Insert, None, Some(n)),
                Change::Delete(o) => (Event::Delete, Some(o), None),
                Change::Replace(o, n) => (Event::Update, Some(o), Some(n)),
            };
            let Some((e, deferrable, name)) =
                fired::after_row(&self.catalog, t, event, (old, new), &self.setting, replica)?
            else {
                continue;
            };
            let place = q + u64::from(name.as_str() > "RI_ConstraintTrigger");
            let deferred = deferrable.as_ref().is_some_and(|(name, initially)| {
                let key = (t.name.clone(), name.clone());
                self.begun.is_some() && *self.pending.trigger_modes.get(&key).unwrap_or(initially)
            });
            let at = deferrable.map(|(name, _)| (t.name.clone(), name));
            match deferred {
                true => self.pending.fired.push((e, at, place)),
                false if self.fired.is_none() => self.fired = Some((e, place)),
                false => {}
            }
        }
        Ok(())
    }

    /// Where a statement ends: the first AFTER ROW trigger its rows fired refused, then its AFTER
    /// statement triggers fired.
    fn fired_at_end(&mut self, st: &Statement) -> Result<()> {
        if let Some((e, _)) = self.fired.take() {
            return Err(e);
        }
        self.statement_fired(st, Timing::After)
    }

    /// A new row as the table's BEFORE INSERT triggers hand it on.
    fn inserted_fired(&self, t: &Table, row: Row) -> Result<Row> {
        let replica = self.replica_role();
        let suppressed = || Error::new("a BEFORE INSERT trigger suppressed its row");
        if self.catalog.hierarchy.partitioned(&t.name).is_none() {
            if !fired::holds_any(&self.catalog, t, replica) {
                return Ok(row);
            }
            return fired::before_row(&self.catalog, t, Event::Insert, None, row, &[], replica)?
                .ok_or_else(suppressed);
        }
        // A partitioned table's row meets the triggers of the partition it is routed to, its
        // columns found there by their names.
        // A row routed nowhere is refused where it is put, in its place among the checks.
        if self.catalog.triggers.is_empty() {
            return Ok(row);
        }
        let Ok((li, held)) = self.routed(t, &row) else {
            return Ok(row);
        };
        let leaf = &self.catalog.tables[li];
        if !fired::holds_any(&self.catalog, leaf, replica) {
            return Ok(row);
        }
        let met = fired::before_row(&self.catalog, leaf, Event::Insert, None, held, &[], replica)?
            .ok_or_else(suppressed)?;
        let mut out = row;
        for (c, col) in t.columns.iter().enumerate() {
            if let Some(l) = leaf.columns.iter().position(|x| x.name == col.name) {
                out[c] = met[l].clone();
            }
        }
        Ok(out)
    }

    /// The values each column's sequence hands out for the statement, drawn at once: `counts` the
    /// rows that take each column's DEFAULT.
    pub(super) fn draws(
        &mut self,
        t: &Table,
        counts: impl Iterator<Item = (usize, usize)>,
    ) -> Result<std::collections::HashMap<String, std::collections::VecDeque<i64>>> {
        let mut need: Vec<(String, usize)> = Vec::new();
        for (c, n) in counts {
            if n == 0 {
                continue;
            }
            if let Some(s) = sequence_of(&self.catalog, &t.columns[c]) {
                match need.iter_mut().find(|(x, _)| *x == s) {
                    Some(e) => e.1 += n,
                    None => need.push((s, n)),
                }
            }
        }
        let mut out = std::collections::HashMap::new();
        for (s, n) in need {
            // A statement that calls the sequence functions draws on its tab, in its calls' order.
            let values = match super::sequences::defaults(&s, n) {
                Some(drawn) => drawn?,
                None => self.draw(&s, n)?,
            };
            out.insert(s, values.into());
        }
        Ok(out)
    }

    /// A column's DEFAULT for one row: its identity's or its nextval's next value drawn, the clock,
    /// a literal, or an expression computed; NULL where it has none.
    pub(super) fn default_of(
        &self,
        t: &Table,
        c: usize,
        drawn: &mut std::collections::HashMap<String, std::collections::VecDeque<i64>>,
    ) -> Result<Datum> {
        let col = &t.columns[c];
        if col.generated.is_some() {
            return Ok(Datum::Null);
        }
        if let Some(s) = sequence_of(&self.catalog, col) {
            let v = drawn
                .get_mut(&s)
                .and_then(|q| q.pop_front())
                .expect("a value drawn for each DEFAULT");
            return fill::assign(Datum::Int(v), ColumnType::Int8, col.ty, &col.name);
        }
        // A column of a domain with no DEFAULT of its own takes the domain's.
        let domain_default = col
            .domain
            .as_ref()
            .and_then(|d| fill::domain_default(&self.catalog.domains, d));
        let Some(e) = col.default.as_ref().or(domain_default) else {
            return Ok(Datum::Null);
        };
        if let Some(name) = clock_of(e) {
            let at = match name.as_str() {
                "statement_timestamp" => self.clock.1,
                "clock_timestamp" => wall_micros(),
                _ => self.clock.0,
            };
            return fill::assign(Datum::Int(at), ColumnType::Timestamptz, col.ty, &col.name);
        }
        if let Some(v) = uuid_of(e) {
            return fill::assign(Datum::Wide(v?), ColumnType::Uuid, col.ty, &col.name);
        }
        if statement::is_literal(e) || crate::composed::constructs(col.ty, e) {
            return statement::datum(e, t, c);
        }
        // A call of the file's function whose body reads relations asks the snail written.
        fill::assign_value(
            super::pipeline::eval_on_reading(
                e,
                &[],
                &[],
                t.release,
                &super::pipeline::Casings::under(t),
                Some(self),
            )?,
            col.ty,
            &col.name,
        )
    }

    /// The values a sequence hands this writer: those its cache holds first, then a run of CACHE
    /// values at a time drawn at the root's turn, never given back.
    fn draw(&mut self, name: &str, n: usize) -> Result<Vec<i64>> {
        match self.draw_upto(name, n)? {
            (values, None) => {
                // What reads it as a relation after reads where the draw left it.
                if super::sequences::standing_held() {
                    if let Some(at) = self.sequences_newest()?.get(name) {
                        super::sequences::stands_at(name, *at);
                    }
                }
                Ok(values)
            }
            (_, Some(refused)) => Err(Error::new(refused)),
        }
    }

    /// `n` values drawn as `draw` draws them; where the sequence runs out first, those it handed
    /// before its end, with the words the next was refused in. Every value handed is used up, and
    /// the sequence stands at its end, as PostgreSQL's statement leaves it.
    fn draw_upto(&mut self, name: &str, n: usize) -> Result<(Vec<i64>, Option<String>)> {
        let s = self
            .catalog
            .sequence(name)
            .cloned()
            .ok_or_else(|| Error::new(format!("relation \"{name}\" does not exist")))?;
        // One the transaction restarted, or wrote afresh, hands its values out from where that
        // left it, held in the transaction until its commit writes where it stands, as
        // PostgreSQL's ALTER SEQUENCE draws on a new relfilenode its rollback lets go: those the
        // session holds of it first, then a run of CACHE values at a time.
        if let Some(d) = self.declared.as_mut().filter(|d| d.resets.iter().any(|r| r == name)) {
            let mut at = d
                .restarted
                .iter()
                .find(|x| x.0 == name)
                .map_or((s.last_value, s.is_called, 0), |x| (x.1, x.2, x.3));
            let held = self.handed.entry(name.to_string()).or_default();
            let (mut out, mut refused) = (Vec::with_capacity(n), None);
            while out.len() < n {
                match held.pop_front() {
                    Some(v) => out.push(v),
                    None => break,
                }
            }
            while out.len() < n {
                match super::sequences::next(&s, (at.0, at.1)) {
                    Ok(first) => {
                        let run = super::sequences::run_from(&s, first);
                        let log = super::sequences::logged(&s, at.1, at.2, first);
                        at = (*run.last().expect("a run holds its first value"), true, log);
                        let used = (n - out.len()).min(run.len());
                        out.extend_from_slice(&run[..used]);
                        held.extend(run[used..].iter().copied());
                    }
                    Err(e) if out.is_empty() => return Err(Error::new(e)),
                    Err(e) => {
                        refused = Some(e);
                        break;
                    }
                }
            }
            d.restarted.retain(|x| x.0 != name);
            d.restarted.push((name.to_string(), at.0, at.1, at.2));
            if let Some(&last) = out.last() {
                let oid = super::sequences::sequence_oid(&self.catalog, name).unwrap_or(0);
                self.drawn.drew(oid, last);
            }
            return Ok((out, refused));
        }
        let held = self.handed.entry(name.to_string()).or_default();
        let mut out: Vec<i64> = Vec::with_capacity(n);
        while out.len() < n {
            match held.pop_front() {
                Some(v) => out.push(v),
                None => break,
            }
        }
        let mut refused = None;
        if out.len() < n {
            let missing = n - out.len();
            match self.advance(&s, missing) {
                Ok((fetched, ended)) => {
                    let used = missing.min(fetched.len());
                    out.extend_from_slice(&fetched[..used]);
                    self.handed
                        .entry(name.to_string())
                        .or_default()
                        .extend(fetched[used..].iter().copied());
                    refused = ended;
                }
                Err(e) if e.0.starts_with("nextval: reached ") => refused = Some(e.0),
                Err(e) => {
                    // The values held stay held where the file could not be written.
                    let held = self.handed.entry(name.to_string()).or_default();
                    for v in out.into_iter().rev() {
                        held.push_front(v);
                    }
                    return Err(e);
                }
            }
        }
        if let Some(&v) = out.last() {
            let oid = super::sequences::sequence_oid(&self.catalog, name).unwrap_or(0);
            self.drawn.drew(oid, v);
        }
        Ok((out, refused))
    }

    /// setval at the root's turn, a commit of its own never rolled back: the sequence stands on
    /// `v`, handed out where `called`, and the values it handed this writer are thrown away.
    pub(super) fn set_sequence(&mut self, name: &str, v: i64, called: bool) -> Result<()> {
        // One the transaction restarted or wrote afresh is set there, as its draws are.
        if let Some(d) = self.declared.as_mut().filter(|d| d.resets.iter().any(|r| r == name)) {
            d.restarted.retain(|x| x.0 != name);
            d.restarted.push((name.to_string(), v, called, 0));
        } else {
            let at_root = self.named_at_root(name);
            self.at_sequences_turn(|states| {
                states.retain(|x| x.0 != at_root);
                states.push((at_root, v, called, 0));
                Ok(())
            })?;
        }
        self.handed.remove(name);
        if let Some(d) = self.declared.as_mut() {
            d.relogged.retain(|r| r != name);
        }
        Ok(())
    }

    /// The calls a statement's run made that only the file could answer, made on the file in their
    /// order, each draw from what the session holds and then at the root's turn, each set committed:
    /// what each came to, up to and with the first refused or the first that came to other than the
    /// run was answered, after which the statement's course may be another. A draw's values past
    /// that one stay the session's, as its CACHE's do. `stands` keeps where each stands after.
    fn replayed(
        &mut self,
        fresh: &[super::sequences::Fresh],
        stands: &mut std::collections::HashMap<String, (i64, bool)>,
    ) -> Result<Vec<(super::sequences::Op, super::sequences::Outcome)>> {
        use super::sequences::Op;
        let mut out = Vec::with_capacity(fresh.len());
        let mut i = 0;
        while i < fresh.len() {
            let f = &fresh[i];
            match &f.op {
                Op::Draw(s) => {
                    // Draws of one sequence in a row, drawn at once.
                    let n = fresh[i..].iter().take_while(|g| g.op == f.op).count();
                    let (values, refused) = self.drawn_on_file(s, n)?;
                    let parted = values
                        .iter()
                        .zip(&fresh[i..])
                        .position(|(v, g)| g.outcome != Ok(*v));
                    let used = parted.map_or(values.len(), |k| k + 1);
                    out.extend(values[..used].iter().map(|&v| (f.op.clone(), Ok(v))));
                    let held = self.handed.entry(s.clone()).or_default();
                    for &v in values[used..].iter().rev() {
                        held.push_front(v);
                    }
                    // The file stands on the last value it handed the session.
                    if let Some(&v) = held.back().or(values.last()) {
                        stands.insert(s.clone(), (v, true));
                    }
                    if parted.is_some() {
                        return Ok(out);
                    }
                    if let Some(e) = refused {
                        out.push((f.op.clone(), Err(e)));
                        return Ok(out);
                    }
                    i += n;
                    continue;
                }
                Op::Set(s, v, called) => {
                    self.set_sequence(s, *v, *called)?;
                    stands.insert(s.clone(), (*v, *called));
                    out.push((f.op.clone(), Ok(*v)));
                }
            }
            i += 1;
        }
        Ok(out)
    }

    /// `n` values of a sequence drawn for a replay, at once; where it runs out first, those drawn
    /// before its end stand, with the words it was refused in.
    pub(super) fn drawn_on_file(&mut self, s: &str, n: usize) -> Result<(Vec<i64>, Option<String>)> {
        self.draw_upto(s, n)
    }

    /// The runs of a statement whose text names the sequence functions, itself or through a
    /// function of the file it calls; none for any other.
    pub(super) fn sequence_runs(&self, sql: &str) -> Result<Option<Runs>> {
        if !super::sequences::names(sql)
            && !super::own::names_through(&self.catalog, sql, super::sequences::names)
        {
            return Ok(None);
        }
        self.runs().map(Some)
    }

    /// A statement's runs on a tab, from what the session holds.
    fn runs(&self) -> Result<Runs> {
        Ok(Runs {
            start: self.drawn.clone(),
            held: self.handed.clone(),
            stands: self.sequences_standing()?,
            script: Vec::new(),
            replays: 0,
        })
    }

    /// The tab a run of the statement is lent: what the session holds, and what the replays so
    /// far came to.
    pub(super) fn tab_for(&self, r: &Runs) -> super::sequences::Tabbing {
        let read_only = (self.writer.is_none() && !super::own::writing::beside_a_writer())
            || self.levels.read_only(self.begun.is_some());
        super::sequences::tabbing(super::sequences::Tab::lent(super::sequences::Lent {
            drawn: r.start.clone(),
            held: &self.handed,
            held_at_start: &r.held,
            stands: &r.stands,
            catalog: &self.catalog,
            read_only,
            script: r.script.clone(),
        }))
    }

    /// A run's calls that only the file can answer, replayed on it: the next run answers them from
    /// what they came to.
    pub(super) fn replay_run(&mut self, r: &mut Runs, tab: &super::sequences::Tab) -> Result<()> {
        r.replays += 1;
        if r.replays > REPLAYS {
            return Err(Error::new(format!(
                "the sequences this statement draws from moved under it on each of {REPLAYS} \
                 runs; run it again"
            )));
        }
        let replayed = self.replayed(tab.fresh(), &mut r.stands)?;
        r.script.truncate(tab.matched());
        r.script.extend(replayed);
        Ok(())
    }

    /// Where each sequence stands as pg_sequence_last_value reads it: on the newest root, as
    /// PostgreSQL reads a sequence's own row whatever the transaction's snapshot.
    pub(super) fn sequences_newest(
        &self,
    ) -> Result<std::collections::HashMap<String, (i64, bool, i64)>> {
        let newest = self.reader.peek_root()?;
        Ok(self.restarts_in_place(self.reader.sequence_states(&newest)?))
    }

    /// The name the root the transaction began on holds a sequence by, where it renamed it since.
    fn named_at_root(&self, name: &str) -> String {
        self.declared
            .iter()
            .flat_map(|d| &d.renamed_sequences)
            .find(|(_, now)| now == name)
            .map_or(name.to_string(), |(at, _)| at.clone())
    }

    /// Where each sequence stands as `states` gives it, one the transaction under way restarted
    /// where its restart and the values it handed out since leave it, one it gave an option that
    /// sets `log_cnt` to 0 with its `log_cnt` 0.
    fn restarts_in_place(
        &self,
        states: Vec<crate::file::SequenceState>,
    ) -> std::collections::HashMap<String, (i64, bool, i64)> {
        let declared = self.declared.as_ref();
        let reset = |n: &str| declared.is_some_and(|d| d.resets.iter().any(|r| r == n));
        // One it renamed stands where the root holds it by its old name.
        let now = |n: String| match declared
            .and_then(|d| d.renamed_sequences.iter().find(|(at, _)| *at == n))
        {
            Some((_, now)) => now.clone(),
            None => n,
        };
        let mut out: std::collections::HashMap<String, (i64, bool, i64)> = states
            .into_iter()
            .map(|(n, v, c, l)| (now(n), v, c, l))
            .filter(|(n, ..)| !reset(n))
            .map(|(n, v, c, l)| (n, (v, c, l)))
            .collect();
        for (n, v, c, l) in declared.iter().flat_map(|d| &d.restarted) {
            out.insert(n.clone(), (*v, *c, *l));
        }
        for n in declared.iter().flat_map(|d| &d.relogged) {
            if let Some(x) = out.get_mut(n) {
                x.2 = 0;
            }
        }
        out
    }

    /// What the run that stands left the session: its `currval`s, the sequence it drew from last,
    /// and the values it drew of those the session held.
    pub(super) fn took_tab(&mut self, tab: super::sequences::Tab) {
        self.drawn = tab.drawn().clone();
        self.handed = tab.held();
    }

    /// Where each sequence stands on the root this statement reads, those no draw has moved
    /// standing where the DDL leaves them.
    pub(super) fn sequences_standing(
        &self,
    ) -> Result<std::collections::HashMap<String, (i64, bool)>> {
        Ok(self
            .restarts_in_place(self.reader.sequence_states(&self.root)?)
            .into_iter()
            .map(|(n, (v, c, _))| (n, (v, c)))
            .collect())
    }

    /// Advances a sequence at the root's turn, a commit of its own, as PostgreSQL's nextval is never
    /// rolled back: a run at a time, as nextval fetches one (`sequences::run_from`), until the runs
    /// hold `need` values; the sequence stands on the last value fetched, its `log_cnt` as each
    /// fetch moves it. Where it runs out first, the runs before its end, with the words the next
    /// was refused in; refused where it runs out before any.
    fn advance(
        &mut self,
        s: &crate::catalog::Sequence,
        need: usize,
    ) -> Result<(Vec<i64>, Option<String>)> {
        let relogged = self
            .declared
            .as_ref()
            .is_some_and(|d| d.relogged.contains(&s.name));
        let at_root = self.named_at_root(&s.name);
        let advanced = self.at_sequences_turn(|states| {
            let (mut last, mut called, mut log) = states
                .iter()
                .find(|x| x.0 == at_root)
                .map(|x| (x.1, x.2, x.3))
                .unwrap_or((s.last_value, s.is_called, 0));
            if relogged {
                log = 0;
            }
            let mut out = Vec::with_capacity(need);
            let mut ended = None;
            while out.len() < need {
                match super::sequences::next(s, (last, called)) {
                    Ok(first) => {
                        let run = super::sequences::run_from(s, first);
                        log = super::sequences::logged(s, called, log, first);
                        last = *run.last().expect("a run holds the value it begins with");
                        called = true;
                        out.extend(run);
                    }
                    Err(e) if out.is_empty() => return Err(Error::new(e)),
                    Err(e) => {
                        ended = Some(e);
                        break;
                    }
                }
            }
            states.retain(|x| x.0 != at_root);
            states.push((at_root, last, true, log));
            Ok((out, ended))
        })?;
        if let Some(d) = self.declared.as_mut() {
            d.relogged.retain(|r| *r != s.name);
        }
        Ok(advanced)
    }

    /// Moves where the sequences stand at the root's turn, a commit of its own: `f` is given their
    /// states on the newest root to move.
    fn at_sequences_turn<T>(
        &mut self,
        f: impl FnOnce(&mut Vec<crate::file::SequenceState>) -> Result<T>,
    ) -> Result<T> {
        let mut w = self
            .writer
            .take()
            .ok_or_else(|| Error::new("this snail was opened to read; open it to write"))?;
        let turn = lock::take_root_turn(w.file());
        let moved = turn.and_then(|_| {
            let root = self.reader.peek_root()?;
            let mut states = self.reader.sequence_states(&root)?;
            let out = f(&mut states)?;
            self.advancing = Some(states);
            let rebased = std::mem::take(&mut self.rebased);
            let declared = self.declared.take();
            let committed = self.commit_with(&mut w);
            self.rebased = rebased;
            self.declared = declared;
            self.advancing = None;
            committed.map(|_| out)
        });
        let given = lock::give_root_turn(w.file());
        self.writer = Some(w);
        let out = moved?;
        given?;
        Ok(out)
    }

    /// Takes `n` OIDs from the counter every writer of the file shares, at the root's turn, a commit
    /// of its own, as PostgreSQL's are never given back: from the newest root's counter, or where it
    /// names none from where its catalog's text goes on, `on` where that is the catalog `from` the
    /// statement was declared on. Returns the first.
    fn at_oids_turn(&mut self, n: u32, from: (Extent, u64), on: u32) -> Result<u32> {
        let mut w = self
            .writer
            .take()
            .ok_or_else(|| Error::new("this snail was opened to read; open it to write"))?;
        let turn = lock::take_root_turn(w.file());
        let taken = turn.and_then(|_| {
            let root = self.reader.peek_root()?;
            let first = match root.next_oid {
                0 if root.catalog_named() == from => on,
                0 => Snail::catalog(&self.reader, &root)?.oids.next(),
                next => next,
            };
            self.taking = Some(first + n);
            let rebased = std::mem::take(&mut self.rebased);
            let declared = self.declared.take();
            let committed = self.commit_with(&mut w);
            self.rebased = rebased;
            self.declared = declared;
            self.taking = None;
            committed.map(|_| first)
        });
        let given = lock::give_root_turn(w.file());
        self.writer = Some(w);
        let first = taken?;
        given?;
        Ok(first)
    }

    /// An UPDATE's or a DELETE's finder's answer: where the statement keeps it, as first found;
    /// run again after a commit met it, the rows in the blocks that commit wrote read again by
    /// their keys on the newest root, the rest as first found, each in its place.
    fn finder_answer(&mut self, table: usize, find: &str, strong: bool) -> Result<RecordBatch> {
        let kept = match self.found_answer.take() {
            Some(k) if k.table == table => k,
            other => {
                self.found_answer = other;
                return Ok(self.answer(find, None)?.0);
            }
        };
        // Run again over its calls' replays, the rows it read again after a commit kept as read.
        if let (Some(b), None, Some(_)) = (&kept.batch, &kept.changed, &kept.again) {
            let b = b.clone();
            self.found_answer = Some(kept);
            return Ok(b);
        }
        let t = self.catalog.tables[table].clone();
        // Its rows by their keys alone: a key lies in one block, so no ctid is needed to find it.
        // Read beside a FROM's or USING's relations, or asking values of its rows, its answer keeps
        // those values and its ctid.
        let stored = t.columns.iter().filter(|c| !c.is_virtual()).count();
        let alone = reads_its_table_alone(find);
        let own = |b: RecordBatch| -> Result<RecordBatch> {
            let ctid = alone
                && b.num_columns() == stored + 1
                && matches!(b.column(stored).data_type(), arrow::datatypes::DataType::Struct(f)
                    if f.iter().any(|f| f.name() == "block"));
            match ctid {
                true => b
                    .project(&(0..stored).collect::<Vec<_>>())
                    .map_err(|e| Error::new(e.to_string())),
                false => Ok(b),
            }
        };
        let (staged, renewed, draws) = (kept.staged, kept.renewed, kept.draws);
        let first_root = kept.first.clone();
        let newest = kept
            .newest
            .or_else(|| renewed.as_ref().map(|(root, _)| root.clone()));
        let first_found = kept.changed.is_none();
        let mut read_again = None;
        let batch = match (kept.batch, kept.changed) {
            (Some(first), Some(changed)) => {
                let again = match changed.is_empty() {
                    true => None,
                    false => Some(own(self.answer(&narrowed(&t, find, &changed)?, None)?.0)?),
                };
                // Under a partitioned table, a row gone that an UPDATE took to another partition is
                // refused, as 18.6 refuses to lock it.
                if self.catalog.hierarchy.bound(&t.name).is_some() {
                    let kept: std::collections::HashSet<Vec<Datum>> = match &again {
                        Some(a) => found_rows(&t, &stored_of(&t, a)?)?
                            .iter()
                            .map(|r| changed_key(&t, r))
                            .collect(),
                        None => Default::default(),
                    };
                    let gone: Vec<Row> = found_rows(&t, &stored_of(&t, &first)?)?
                        .into_iter()
                        .filter(|r| {
                            let k = changed_key(&t, r);
                            changed.contains(&k) && !kept.contains(&k)
                        })
                        .collect();
                    if !gone.is_empty() && self.moved_since(table, &gone)? {
                        return Err(super::placed::moved_concurrently());
                    }
                }
                // Of the rows read again, those the commit changed.
                if let (Some(root), Some(first_root)) = (&newest, first_root) {
                    let mut firsts: Vec<(Vec<Datum>, Row)> = found_rows(&t, &stored_of(&t, &first)?)?
                        .into_iter()
                        .map(|r| (changed_key(&t, &r), r))
                        .filter(|(k, _)| changed.contains(k))
                        .collect();
                    if let Some(a) = &again {
                        let now: HashMap<Vec<Datum>, Row> = found_rows(&t, &stored_of(&t, a)?)?
                            .into_iter()
                            .map(|r| (changed_key(&t, &r), r))
                            .collect();
                        firsts.retain(|(k, r)| now.get(k) != Some(r));
                    }
                    read_again = Some(ReadAgain {
                        keys: firsts.iter().map(|(k, _)| k.clone()).collect(),
                        firsts,
                        newest: root.clone(),
                        first: first_root,
                    });
                }
                merged(&t, &first, again.as_ref(), &changed)?
            }
            _ => own(self.answer(find, None)?.0)?,
        };
        self.found_answer = Some(FoundAnswer {
            table,
            batch: Some(batch.clone()),
            changed: None,
            staged,
            renewed,
            newest: None,
            first: None,
            again: read_again,
            draws,
        });
        // Found the first time, its rows' blocks are locked at once, as 18.6 locks each row it
        // changes; where a commit wrote one since its root, and the statement has staged nothing,
        // the rows of those blocks are read again by key on the newest root, here, and the
        // statement goes on from them, never run again.
        if !first_found || batch.num_rows() == 0 || self.held || self.reader.staged_mark() != staged
        {
            return Ok(batch);
        }
        if self.found_blocks_locked(table, &batch, strong)? {
            return Ok(batch);
        }
        let first = self.root.clone();
        let held = self.reader.generation_kept()?;
        if self.begun.is_some() {
            self.renew_in_transaction()?;
        } else {
            self.renew()?;
        }
        let now = self.root.clone();
        let changed = match now.catalog_named() == first.catalog_named() {
            true => self.changed_in_blocks(table, &first, &now, &batch)?,
            false => None,
        };
        // Where it cannot, it runs again as a whole, the first generation held for it.
        let Some(changed) = changed else {
            self.stale = true;
            if let Some(f) = self.found_answer.as_mut() {
                f.renewed = Some((first, held));
            }
            return Ok(batch);
        };
        // A relation it only reads is read as it found it.
        self.read_as_written(&first);
        self.found_answer = Some(FoundAnswer {
            table,
            batch: Some(batch),
            changed: Some(changed),
            staged,
            renewed: Some((now, held)),
            newest: None,
            first: Some(first),
            again: None,
            draws,
        });
        self.finder_answer(table, find, strong)
    }

    /// Locks the blocks of the table's order the rows of a finder's answer lie in, its table's lock
    /// and its rows' first, as the write takes them: `strong` where they are locked as rows whose key
    /// changes, once for the statement. False where a commit wrote one of them since the root the
    /// statement reads, or moved the catalog while it waited for the table.
    fn found_blocks_locked(&mut self, ti: usize, batch: &RecordBatch, strong: bool) -> Result<bool> {
        let waited = self.lock_table(ti, super::tablelock::Mode::RowExclusive, false)?;
        if waited && self.catalog_moved(&self.reader.peek_root()?) {
            return Ok(false);
        }
        let table = self.catalog.tables[ti].clone();
        let Some(oi) = table.orders.iter().position(|o| o.table_order) else {
            return Ok(true);
        };
        let order = &table.orders[oi];
        let Some(at) = self
            .root
            .orders
            .iter()
            .position(|(t, o, _)| *t == table.name && *o == order.name)
        else {
            return Ok(true);
        };
        let (head, entries) = crate::write::top_read(
            &table,
            order,
            &self.reader.read_extent(self.root.orders[at].2)?,
        )?;
        if entries.is_empty() {
            return Ok(true);
        }
        let mut top = Node {
            entries,
            height: head.height,
            kids: BTreeMap::new(),
            at: Extent::default(),
        };
        let rows = found_rows(&table, &stored_of(&table, batch)?)?;
        let named: Vec<(&Row, bool)> = rows.iter().map(|r| (r, strong)).collect();
        self.name_rows(ti, &named)?;
        let mut paths = std::collections::BTreeSet::new();
        for row in &rows {
            let mut path = Vec::new();
            self.locate(&mut top, &head, &key_of(&table, order, row)?, &mut path)?;
            paths.insert(path);
        }
        let blocks: Vec<Entry> = paths.iter().map(|p| entry_at(&top, p).clone()).collect();
        self.lock_blocks(ti, oi, blocks, Waiting::Wait)
    }

    /// The keys of the rows of a finder's answer kept as found that lie in a block of their
    /// table's order `now` names otherwise than `first` did; none where the order is
    /// not named in both.
    fn changed_in_blocks(
        &self,
        ti: usize,
        first: &Root,
        now: &Root,
        batch: &RecordBatch,
    ) -> Result<Option<std::collections::HashSet<Vec<Datum>>>> {
        let table = self.catalog.tables[ti].clone();
        let Some(order) = table.orders.iter().find(|o| o.table_order) else {
            return Ok(None);
        };
        let top_of = |root: &Root| -> Result<Option<(Head, Node)>> {
            let Some(at) = root
                .orders
                .iter()
                .position(|(t, o, _)| *t == table.name && *o == order.name)
            else {
                return Ok(None);
            };
            let (head, entries) = crate::write::top_read(
                &table,
                order,
                &self.reader.read_extent(root.orders[at].2)?,
            )?;
            let height = head.height;
            Ok((!entries.is_empty()).then(|| {
                (
                    head,
                    Node {
                        entries,
                        height,
                        kids: BTreeMap::new(),
                        at: Extent::default(),
                    },
                )
            }))
        };
        let (Some((was_head, mut was)), Some((now_head, mut now))) =
            (top_of(first)?, top_of(now)?)
        else {
            return Ok(None);
        };
        let mut changed = std::collections::HashSet::new();
        for row in found_rows(&table, &stored_of(&table, batch)?)? {
            let key = key_of(&table, order, &row)?;
            let (mut a, mut b) = (Vec::new(), Vec::new());
            self.locate(&mut was, &was_head, &key, &mut a)?;
            self.locate(&mut now, &now_head, &key, &mut b)?;
            if entry_at(&was, &a).child != entry_at(&now, &b).child {
                changed.insert(changed_key(&table, &row));
            }
        }
        Ok(Some(changed))
    }

    /// The rows an UPDATE or a DELETE finds, by their places in `now`: the first time, every one,
    /// kept as `found`; run again, only those whose key, on the table's first unique order of plain
    /// NOT NULL columns or else every column, is a key it found the first time, and of the rows
    /// sharing a key no more than it found then: a row alike written since is not one it found.
    /// With no unique key, a row found that an update replaced since is followed to a row standing
    /// in its place, one for each replaced.
    fn kept_to(&self, ti: usize, now: &[Row], found: &mut Option<Vec<Row>>) -> Result<Vec<usize>> {
        let mut kept = self.kept_found(ti, now, found)?;
        // A row another write of the statement changed before it is left, as 18.6's write leaves
        // a row its own command changed.
        if let Some(seen) = &self.seen_changed {
            let table = &self.catalog.tables[ti];
            kept.retain(|&i| !seen.contains(&(ti, changed_key(table, &now[i]))));
        }
        Ok(kept)
    }

    /// The rows found as `kept_to` keeps them, before the rows another write changed are left.
    fn kept_found(
        &self,
        ti: usize,
        now: &[Row],
        found: &mut Option<Vec<Row>>,
    ) -> Result<Vec<usize>> {
        let Some(first) = found.as_ref() else {
            *found = Some(now.to_vec());
            return Ok((0..now.len()).collect());
        };
        let table = &self.catalog.tables[ti];
        let unique = unique_key(table);
        let keyed = unique.is_some();
        let columns: Vec<usize> = unique.unwrap_or_else(|| (0..table.columns.len()).collect());
        let key = |r: &Row| -> Vec<Datum> { columns.iter().map(|&c| r[c].clone()).collect() };
        // How many rows it found the first time holding each key.
        let mut owed: std::collections::HashMap<Vec<Datum>, usize> = Default::default();
        for f in first {
            *owed.entry(key(f)).or_default() += 1;
        }
        // At REPEATABLE READ a row found that another transaction changed or deleted since the
        // transaction's generation is refused, in PostgreSQL's words, SQLSTATE 40001: one of rows
        // alike is gone where fewer of them stand now than it found.
        if self.levels.repeatable(self.begun.is_some()) {
            let width = table.columns.len();
            let mut newest: std::collections::HashMap<Vec<Datum>, Vec<&Row>> = Default::default();
            for r in now {
                newest.entry(key(r)).or_default().push(r);
            }
            for f in first {
                let k = key(f);
                match newest.get(&k) {
                    Some(rs) if rs.len() >= owed[&k] && rs[0][..width] != f[..width] => {
                        return Err(Error::new(
                            "could not serialize access due to concurrent update",
                        ))
                    }
                    Some(rs) if rs.len() >= owed[&k] => {}
                    _ => {
                        return Err(Error::new(
                            "could not serialize access due to concurrent delete",
                        ))
                    }
                }
            }
        }
        // Rows found that no longer stand alike, as many of each as are gone: where an update
        // replaced them, the keys on the table's order of the rows that replaced them.
        let mut replaced: std::collections::HashMap<Vec<KeyValue>, usize> = Default::default();
        if !keyed {
            let mut standing: std::collections::HashMap<Vec<Datum>, usize> = Default::default();
            for r in now {
                *standing.entry(key(r)).or_default() += 1;
            }
            let mut gone: Vec<(&Row, usize)> = Vec::new();
            let mut met: std::collections::HashSet<Vec<Datum>> = Default::default();
            for f in first {
                let k = key(f);
                let n = owed[&k].saturating_sub(standing.get(&k).copied().unwrap_or(0));
                if n > 0 && met.insert(k) {
                    gone.push((f, n));
                }
            }
            if !gone.is_empty() {
                for to in self.chained_from(ti, &gone)? {
                    *replaced.entry(to).or_default() += 1;
                }
            }
        }
        let order = table
            .orders
            .iter()
            .find(|o| o.table_order)
            .or(table.orders.first());
        let mut kept = Vec::new();
        for (i, r) in now.iter().enumerate() {
            if let Some(n) = owed.get_mut(&key(r)).filter(|n| **n > 0) {
                *n -= 1;
                kept.push(i);
                continue;
            }
            let Some(order) = order.filter(|_| !replaced.is_empty()) else {
                continue;
            };
            if let Some(n) = replaced
                .get_mut(&key_of(table, order, r)?)
                .filter(|n| **n > 0)
            {
                *n -= 1;
                kept.push(i);
            }
        }
        Ok(kept)
    }

    /// Where the statement under way began: what it had staged and the root it read, so that it
    /// can run again from there.
    pub(super) fn mark(&self) -> Mark {
        Mark {
            root: self.root.clone(),
            own: self.own.clone(),
            first_bytes: self.first_bytes.clone(),
            unnamed: self.unnamed.clone(),
            rebased: self.rebased.clone(),
            staged: self.reader.staged_mark(),
            touched: self.touched.clone(),
            pending: self.pending.clone(),
            modes: self.modes.clone(),
        }
    }

    pub(super) fn back_to(&mut self, mark: &Mark) {
        self.root = mark.root.clone();
        self.own = mark.own.clone();
        self.first_bytes = mark.first_bytes.clone();
        self.unnamed = mark.unnamed.clone();
        self.rebased = mark.rebased.clone();
        self.reader.staged_back_to(mark.staged);
        self.touched = mark.touched.clone();
        self.pending = mark.pending.clone();
        self.modes = mark.modes.clone();
    }

    /// What a statement of a transaction reads: the newest root, with the transaction's own changes
    /// in place of the blocks it changed, each still the block it began from, since the
    /// transaction holds its lock. Returns the pages it read.
    pub(super) fn renew_in_transaction(&mut self) -> Result<u64> {
        let before = self.reader.pages_read();
        let root = self.reader.begin_round()?;
        self.in_transaction_on(root)?;
        Ok(self.reader.pages_read() - before)
    }

    /// What a statement on a table under a split statement reads: the newest root, its round still
    /// holding the generation the split began on, with the transaction's own changes in place, and
    /// every order of a table it has not written as `split`, the root the split's first table read,
    /// holds it.
    fn split_on(&mut self, split: &Root) -> Result<()> {
        let newest = self.reader.peek_root()?;
        self.in_transaction_on(newest)?;
        if split.catalog_named() != self.root.catalog_named() {
            return Ok(());
        }
        let written: std::collections::HashSet<String> =
            self.rebased.keys().map(|(t, _)| self.catalog.tables[*t].name.clone()).collect();
        for (t, o, top) in self.root.orders.iter_mut().filter(|(t, _, _)| !written.contains(t)) {
            if let Some((_, _, was)) = split.orders.iter().find(|(st, so, _)| st == t && so == o) {
                self.split_tops |= *top != *was;
                *top = *was;
            }
        }
        Ok(())
    }

    /// What a statement of a transaction reads on `root`: the transaction's own changes in place of
    /// the blocks it changed. A transaction that declared reads the catalog as committed with its
    /// own statements declared on it (`declared_on`).
    pub(super) fn in_transaction_on(&mut self, mut root: Root) -> Result<()> {
        if root.turn == self.root.turn && !self.split_tops {
            return Ok(());
        }
        self.split_tops = false;
        if self.declared.is_some() {
            self.declared_on(&mut root)?;
        } else if self.catalog_moved(&root) {
            // What it holds of each table by its place follows the table where another's DDL
            // moved it.
            let catalog = Snail::catalog(&self.reader, &root)?;
            self.renumbered(&catalog);
            self.catalog = catalog;
        }
        let mut stage = self.reader.stage();
        for ((ti, oi), blocks) in self.rebased.clone() {
            let table = &self.catalog.tables[ti];
            let order = &table.orders[oi];
            let at = root
                .orders
                .iter()
                .position(|(t, o, _)| *t == table.name && *o == order.name)
                .ok_or_else(|| {
                    Error::new(format!("{}: the root names no {}", table.name, order.name))
                })?;
            let (mut head, entries) =
                crate::write::top_read(table, order, &self.reader.read_extent(root.orders[at].2)?)?;
            let mut top = Node {
                entries,
                height: head.height,
                kids: BTreeMap::new(),
                at: Extent::default(),
            };
            let mut replaced: BTreeMap<Vec<usize>, Vec<Entry>> = BTreeMap::new();
            // An order a declaration wrote every block of again under a new head (`keyed`): read
            // under the head it holds, built under the new.
            let mut built: Option<Head> = None;
            for b in blocks {
                match (&b.head, b.child == Extent::default()) {
                    (Some(first), true) => head = first.clone(),
                    (Some(first), false) => built = Some(first.clone()),
                    (None, _) => {}
                }
                if b.child == Extent::default() {
                    top.entries = b.entries;
                    top.height = 1;
                    continue;
                }
                let mut path = Vec::new();
                self.locate_block(&mut top, &head, &b.first, b.child, &mut path)?;
                if entry_at(&top, &path).child != b.child {
                    return Err(Error::new(format!(
                        "{}: a block of {} the transaction holds was written by another writer",
                        table.name, order.name
                    )));
                }
                replaced.insert(path, b.entries);
            }
            let head = built.unwrap_or(head);
            settle(
                &mut top,
                &mut Vec::new(),
                &replaced,
                &mut stage,
                &mut Vec::new(),
                &head,
            )?;
            let (bytes, _) = build_from(head, top.entries, top.height, &mut |x| stage.place(x))?;
            root.orders[at].2 = stage.place(&bytes)?;
        }
        self.root = root;
        Ok(())
    }

    /// Drops what the statement or the transaction staged, the catalog it declared among it, and
    /// lets go of the blocks it locked.
    pub(super) fn abandon(&mut self) -> Result<()> {
        self.rebased.clear();
        self.savepoints.clear();
        self.own.clear();
        self.own_from = None;
        self.first_bytes.clear();
        self.deciding = None;
        self.marking = None;
        self.reader.clear_staged();
        self.touched = Touched::default();
        self.pending = Touched::default();
        self.modes.clear();
        self.seen = None;
        let laid = self.snapshot_catalog.take().is_some();
        // The values the session holds of a sequence restarted or written afresh are let go with
        // it, as PostgreSQL's session lets go those of a relfilenode no longer the sequence's.
        for r in self.declared.iter().flat_map(|d| &d.resets) {
            self.handed.remove(r);
        }
        // Those of a sequence it renamed are held under the name it goes back to.
        let back = Declared::renamed_back(self.declared.as_ref(), None);
        held_as(&mut self.handed, back);
        if self.declared.take().is_some() || laid {
            self.catalog = Snail::catalog(&self.reader, &self.root)?;
        }
        self.let_go_blocks()?;
        self.serial_end()
    }

    /// Lets go of every block and row it locked, and of its marks on the tables whose rows it
    /// locked or changed.
    pub(super) fn let_go_blocks(&mut self) -> Result<()> {
        for b in std::mem::take(&mut self.locks) {
            self.unlock_byte(b)?;
        }
        for b in std::mem::take(&mut self.row_locks).into_keys() {
            self.unlock_byte(b)?;
        }
        self.let_go_tables()?;
        self.unnamed.clear();
        self.held = false;
        self.comparing.set(false);
        Ok(())
    }

    /// Lets go of one block's lock, no longer marked held first.
    pub(super) fn unlock_byte(&self, b: u64) -> Result<()> {
        if let Some(w) = self.writer.as_ref() {
            lock::mark_held(w.file(), self.slot, b, false)?;
            lock::unlock_block(w.file(), b)?;
        }
        Ok(())
    }

    /// Takes one block's lock and marks it held. Where another writer holds it, `Try` returns false
    /// at once; `Wait` marks that it waits, follows the writers each waiting for a block the next
    /// holds, and waits as long as it takes unless they come back to a block this writer holds: a
    /// ring, which PostgreSQL ends by failing one of its transactions, as this one fails.
    pub(super) fn lock_byte(&self, b: u64, waiting: Waiting) -> Result<bool> {
        self.lock_byte_as(b, false, waiting)
    }

    /// Takes one byte's lock, shared or alone, and marks it held, as `lock_byte` takes a block's.
    pub(super) fn lock_byte_as(&self, b: u64, shared: bool, waiting: Waiting) -> Result<bool> {
        if waiting == Waiting::Wait {
            self.lock_byte_for(b, shared, "a block")?;
            return Ok(true);
        }
        let file = self.writer.as_ref().expect("a snail open to write").file();
        if !lock::lock_as(file, b, shared, false)? {
            return Ok(false);
        }
        lock::mark_held(file, self.slot, b, true)?;
        Ok(true)
    }

    /// Takes one byte's lock, shared or alone, waiting while another writer holds it, as long as it
    /// takes, unless the writers waiting make a ring, refused in words naming `what` it waits for;
    /// marked held once taken.
    pub(super) fn lock_byte_for(&self, b: u64, shared: bool, what: &str) -> Result<()> {
        let file = self.writer.as_ref().expect("a snail open to write").file();
        if !lock::lock_as(file, b, shared, false)? {
            lock::mark_waiting(file, self.slot, b, true)?;
            let (group, me) = self.group.as_ref().expect("a snail open to write");
            let ring = group.ring(*me, b);
            if !matches!(ring, Ok(false)) {
                lock::mark_waiting(file, self.slot, b, false)?;
                ring?;
                return Err(Error::new(format!(
                    "deadlock detected: this writer waits for {what} held by a writer that waits, \
                     in a ring, for a lock this writer holds"
                )));
            }
            let writer = self.writer.as_ref().expect("a snail open to write");
            let since = std::time::Instant::now();
            let taken = (|| -> Result<bool> {
                loop {
                    if lock::lock_as(file, b, shared, false)? {
                        return Ok(true);
                    }
                    match writer.host_wait(&lock::holders(file, b)?, since) {
                        Some(waited) => waited?,
                        None => {
                            return super::settings::wait_for_lock(|w| {
                                lock::lock_as(file, b, shared, w)
                            })
                        }
                    }
                }
            })();
            lock::mark_waiting(file, self.slot, b, false)?;
            taken?;
        }
        lock::mark_held(file, self.slot, b, true)
    }

    pub(super) fn written(&self) -> u64 {
        self.writer.as_ref().map_or(0, Writer::pages_written) + self.reader.staged_filed()
    }

    /// Commits what the statement, or the transaction, staged: each block it wrote spliced into the
    /// newest directory in place of the block it began from, its staged pages written into the file,
    /// the directory pages above them afresh, then the root.
    pub(super) fn commit(&mut self) -> Result<()> {
        self.commit_reading(None).map(|_| ())
    }

    /// The commit, a write alone's RETURNING read over the rows it changed once the commit's pages
    /// are laid out and before its root is written, so that an error there leaves it uncommitted.
    fn commit_reading(&mut self, relaid: Option<Relaid>) -> Result<Option<RecordBatch>> {
        let mut w = self.writer.take().expect("a snail open to write");
        let turn = lock::take_root_turn(w.file());
        let mut returned = None;
        let committed = turn
            .and_then(|_| self.serial_tested())
            .and_then(|_| self.commit_returning(&mut w, relaid, &mut returned));
        let given = lock::give_root_turn(w.file());
        self.writer = Some(w);
        match committed {
            Ok(root) => self.root = root,
            Err(e) => {
                // A commit that fails lets go of what it held, as one that holds; one that declared
                // reads the catalog again on the newest root, since its own names pages it staged.
                if self.declared.is_some() || self.snapshot_catalog.is_some() {
                    if let Ok(newest) = self.reader.peek_root() {
                        self.root = newest;
                    }
                }
                self.abandon()?;
                return Err(e);
            }
        }
        given?;
        self.abandon()?;
        Ok(returned)
    }

    /// The commit, at the root's turn: it begins from the newest root.
    pub(super) fn commit_with(&mut self, w: &mut Writer) -> Result<Root> {
        self.commit_returning(w, None, &mut None)
    }

    /// The commit, at the root's turn, a write alone's RETURNING read into `returned` on the root
    /// its pages make before that root is written.
    fn commit_returning(
        &mut self,
        w: &mut Writer,
        relaid: Option<Relaid>,
        returned: &mut Option<RecordBatch>,
    ) -> Result<Root> {
        // A transaction's root carries its host's tag; a take lands at once.
        let advance = self.is_take();
        let mut root = self.commit_pages(w, &[])?;
        if let Some(r) = relaid {
            match self.on_root(&root, |s| s.relaid(r)) {
                Ok(b) => *returned = Some(b),
                Err(e) => {
                    // The pages it wrote, which no root names, held no longer.
                    for (start, pages) in w.runs_written() {
                        self.reader.forget(start, pages);
                    }
                    return Err(e);
                }
            }
        }
        root.host = match w.host_tag() {
            Some(_) if advance => Some(crate::carry::AT_ONCE),
            tag => tag,
        };
        // The root goes into the copy that does not hold the root it begins from.
        w.commit_into(&mut root, 1 - self.reader.root_copy())?;
        Ok(root)
    }

    /// `read` answered on `root`, one a commit has laid out and not yet written, as the next
    /// round will read it; the round's own root back after it.
    fn on_root<T>(&mut self, root: &Root, read: impl FnOnce(&Self) -> Result<T>) -> Result<T> {
        let was = std::mem::replace(&mut self.root, root.clone());
        let read = read(self);
        self.root = was;
        read
    }

    /// Whether the root written now is a take, no commit: a sequence's move, OIDs taken, or the
    /// transactions a rollback doomed.
    fn is_take(&self) -> bool {
        self.advancing.is_some() || self.taking.is_some() || self.ending.is_some()
    }

    /// The commit but its root, at the root's turn: every page written, and the root that names
    /// them, less the decisions across snails `landed` names by their generations, whose pages it
    /// frees. A snail whose other copy of the root waits on a transaction across snails takes no
    /// commit until a round across them finishes it or lets it go.
    pub(super) fn commit_pages(&mut self, w: &mut Writer, landed: &[u64]) -> Result<Root> {
        let mut root = self.reader.peek_root()?;
        if let Some(p) = self.reader.pending_copy().and_then(|r| r.pending) {
            return Err(Error::new(format!(
                "this snail holds a root written for a transaction across snails, decided by the \
                 snail that holds {} at its generation {}: open the two together to write it",
                p.decider, p.at
            )));
        }
        // A snail written through a host is written only through it; and a host's transaction
        // commits it once, besides the advances of its sequences and the OIDs it takes.
        if !self.reader.judged() && (root.host.is_some() || self.reader.waiting_on().is_some()) {
            return Err(Error::new(
                "this snail is written through its host, which decides which of its roots is \
                 taken: write it through its host",
            ));
        }
        let at_once = self.advancing.is_some() || self.taking.is_some();
        if let Some(t) = w.host_tag().filter(|&t| t != crate::carry::AT_ONCE) {
            let lies = root.host == Some(t) || self.reader.waiting_on() == Some(t);
            if lies && !at_once {
                return Err(Error::new(format!(
                    "the host's transaction {t} commits this snail once, and its commit lies on \
                     the root already"
                )));
            }
        }
        // A snail marked a replica is written by the applier presenting its source alone, but for
        // the commit that sets or clears the mark, at the root's turn; a sequence's advance lands
        // ahead of the transaction that sets it.
        if self.marking.is_none() {
            self.writes_marked(&root)?;
        }
        if !at_once {
            if let Some(m) = self.marking.take() {
                if let (Some(stands), Some(new)) = (&root.replica, &m) {
                    if stands != new {
                        return Err(Error::new(format!(
                            "this snail is marked a replica of '{stands}': clear the mark before \
                             marking it a replica of '{new}'"
                        )));
                    }
                }
                root.replica = m;
            }
        }
        root.host = None;
        w.begin_commit(&root);
        w.fence()?;
        let turn = root.turn + 1;
        let take = self.is_take();
        // Where the root is a take's: its owed runs name what it wrote before them, and the root
        // names them and its free map, which it wrote after.
        let tail: Vec<Run> = if root.takes > 0 {
            [root.owed, root.free]
                .into_iter()
                .filter(|e| e.bytes > 0)
                .map(|e| Run {
                    start: e.start,
                    pages: e.pages().max(1),
                    tag: 0,
                })
                .collect()
        } else {
            Vec::new()
        };
        // A commit carries the pages the takes since the last wrote: those their owed runs name, and
        // the last one's owed runs and free map.
        if !take && root.takes > 0 && w.is_carried() {
            let mut runs = if root.owed.bytes > 0 {
                decode_runs(&self.reader.read_extent(root.owed)?)?
            } else {
                Vec::new()
            };
            runs.extend_from_slice(&tail);
            let mut pages = Vec::new();
            for r in runs {
                let bytes = self.reader.read(r.start, r.pages)?;
                for (i, page) in bytes.chunks(crate::cut::PAGE).enumerate() {
                    pages.push((r.start + i as u64, page.to_vec()));
                }
            }
            w.carries_also(pages);
        }
        // The free map: its runs whose tag no older round still runs under are free now, and the
        // commit takes pages from the free runs first.
        let (mut runs, mut spent) = if root.free.bytes > 0 {
            decode_free(&self.reader.read_extent(root.free)?)?
        } else {
            (Vec::new(), Vec::new())
        };
        let mut maps = MapPages::new(true);
        let mut gone: Vec<Extent> = Vec::new();
        if root.free.bytes > 0 {
            gone.push(root.free);
        }
        for d in &root.decided {
            if landed.contains(&d.at) && d.carried.bytes > 0 {
                gone.push(d.carried);
            }
        }
        root.decided.retain(|d| !landed.contains(&d.at));
        let mut tags: Vec<u64> = runs.iter().map(|r| r.tag).filter(|&t| t > 0).collect();
        tags.sort_unstable();
        tags.dedup();
        // A run a take freed waits for a commit.
        let committed = root.turn - root.takes;
        let mut freed = 0;
        for t in tags {
            if t > committed || lock::older_held(self.reader.file(), t)? {
                break;
            }
            freed = t;
        }
        for r in &mut runs {
            if r.tag > 0 && r.tag <= freed {
                r.tag = 0;
            }
        }
        let free: Vec<(u64, u64)> = runs
            .iter()
            .filter(|r| r.tag == 0)
            .map(|r| (r.start, r.pages))
            .collect();
        for &(start, pages) in &free {
            self.reader.forget(start, pages);
        }
        w.use_free(free);
        let waiting: Vec<Run> = runs.into_iter().filter(|r| r.tag > 0).collect();
        // The catalog declared: its statements declared again where another writer's commit moved
        // the catalog since, then written afresh, each table it touches given the orders it
        // declares, those it made empty.
        self.replayed_on(&root)?;
        // An order made on a table that rows another writer committed since now fill is refused,
        // as one made on a table that holds rows is.
        if let Some(d) = self.declared.as_ref() {
            for (t, _) in &d.made {
                // A table it laid out again over the rows the newest root names still.
                let still = |was: &Vec<(String, String, Extent)>| {
                    let now: Vec<(String, String, Extent)> = root
                        .orders
                        .iter()
                        .filter(|(a, _, _)| was.iter().any(|(w, _, _)| w == a))
                        .cloned()
                        .collect();
                    now == *was
                };
                let laid = d.relaid.iter().any(|(n, was)| {
                    (n == t || was.iter().any(|(a, _, _)| a == t)) && still(was)
                });
                if laid {
                    continue;
                }
                for (a, b, top) in &root.orders {
                    if a != t || d.taken_out.contains(&(a.clone(), b.clone())) {
                        continue;
                    }
                    let (_, entries) = decode_top(&self.reader.read_extent(*top)?)?;
                    if entries.iter().any(|e| e.rows > 0) {
                        return Err(Error::new(format!(
                            "{t}: it holds rows, so its columns and orders stay as written"
                        )));
                    }
                }
            }
        }
        self.oids_at_commit(&mut root, w, &mut gone)?;
        // OIDs a statement took from the counter, at the root's turn.
        if let Some(next) = self.taking.take() {
            root.next_oid = next;
        }
        // The missing values a table written afresh let go since the root it read, let go in the
        // newest.
        let kept = &self.catalog.missing;
        let cleared: Vec<_> =
            self.root.missing.iter().filter(|m| !kept.contains(m)).cloned().collect();
        root.missing.retain(|m| !cleared.contains(m));
        if let Some(d) = self.declared.take() {
            self.reader
                .put_catalog(&mut root, d.ddl.as_bytes(), turn, w, &mut gone)?;
            root.monetary = crate::file::monetary_of(&self.catalog, &root.monetary);
            root.missing = self.catalog.missing.clone();
            let moved = !d.resets.is_empty()
                || !d.relogged.is_empty()
                || !d.renamed_sequences.is_empty();
            if moved && (root.sequences.bytes > 0 || !d.restarted.is_empty()) {
                let mut states = self.reader.sequence_states(&root)?;
                for s in &mut states {
                    if let Some((_, now)) = d.renamed_sequences.iter().find(|(at, _)| *at == s.0) {
                        s.0 = now.clone();
                    }
                }
                states.retain(|s| !d.resets.contains(&s.0));
                states.extend(d.restarted.iter().cloned());
                for s in states.iter_mut().filter(|s| d.relogged.contains(&s.0)) {
                    s.3 = 0;
                }
                self.reader
                    .put_sequences(&mut root, &states, turn, w, &mut gone)?;
            }
            let touched: Vec<&String> = d.made.iter().map(|(t, _)| t).collect();
            let mut orders = Vec::new();
            for (t, o, e) in std::mem::take(&mut root.orders) {
                let (t, o) = d.moved_to(t, o);
                let made = d.made.contains(&(t.clone(), o.clone()));
                let declared = self
                    .catalog
                    .table(&t)
                    .is_some_and(|x| x.orders.iter().any(|y| y.name == o));
                let taken_out = d.taken_out.contains(&(t.clone(), o.clone()));
                // An order made again or taken out lets every page of it go: a table laid out
                // again, or dropped, with its rows.
                if (touched.contains(&&t) && (made || !declared)) || taken_out {
                    self.order_pages(e, &mut gone, &mut spent)?;
                } else {
                    orders.push((t, o, e));
                }
            }
            for (tn, on) in &d.made {
                if let Some(t) = self.catalog.table(tn) {
                    if let Some(o) = t.orders.iter().find(|x| x.name == *on) {
                        let top = w.place(&encode_top(&empty_head(t, o), &[]))?;
                        orders.push((tn.clone(), on.clone(), top));
                    }
                }
            }
            root.orders = orders;
        }
        // The sequences a statement advanced, at the root's turn, each where it stands now.
        if let Some(states) = self.advancing.take() {
            self.reader
                .put_sequences(&mut root, &states, turn, w, &mut gone)?;
        }
        // A transaction across snails this commit decides: the roots it writes into the others,
        // carried.
        if let Some((roots, bytes)) = self.deciding.take() {
            let carried = w.place(&bytes)?;
            root.decided.push(crate::file::Decision {
                at: turn,
                roots,
                carried,
            });
        }
        // The serializable transactions' records, and what the host's monitor is told of its cuts.
        self.tell_cuts()?;
        self.records_at_commit(w, &mut root, turn, &mut gone)?;
        let rebased = std::mem::take(&mut self.rebased);
        for ((ti, oi), blocks) in rebased {
            let table = &self.catalog.tables[ti];
            let order = &table.orders[oi];
            let at = root
                .orders
                .iter()
                .position(|(t, o, _)| *t == table.name && *o == order.name)
                .ok_or_else(|| {
                    Error::new(format!("{}: the root names no {}", table.name, order.name))
                })?;
            let (mut head, entries) =
                crate::write::top_read(table, order, &self.reader.read_extent(root.orders[at].2)?)?;
            let mut top = Node {
                entries,
                height: head.height,
                kids: BTreeMap::new(),
                at: Extent::default(),
            };
            let mut replaced: BTreeMap<Vec<usize>, Vec<Entry>> = BTreeMap::new();
            // An order a declaration wrote every block of again under a new head (`keyed`): read
            // under the head it holds, built under the new.
            let mut built: Option<Head> = None;
            for b in blocks {
                match (&b.head, b.child == Extent::default()) {
                    (Some(first), true) => head = first.clone(),
                    (Some(first), false) => built = Some(first.clone()),
                    (None, _) => {}
                }
                let (entries, held): (Vec<Entry>, Vec<Vec<Extent>>) = b
                    .entries
                    .into_iter()
                    .map(|e| self.relocate(w, &head, e, &mut maps, turn))
                    .collect::<Result<Vec<_>>>()?
                    .into_iter()
                    .unzip();
                if b.child == Extent::default() {
                    if !top.entries.is_empty() {
                        return Err(Error::new(format!(
                            "{}: {} was written since by another writer",
                            table.name, order.name
                        )));
                    }
                    top.entries = entries;
                    top.height = 1;
                    continue;
                }
                let mut path = Vec::new();
                self.locate_block(&mut top, &head, &b.first, b.child, &mut path)?;
                let was = entry_at(&top, &path).clone();
                if was.child != b.child {
                    return Err(Error::new(format!(
                        "{}: a block of {} the statement wrote was written since by another writer",
                        table.name, order.name
                    )));
                }
                // The block's pages the entries standing for it now no longer name.
                let kept: std::collections::HashSet<u64> =
                    held.into_iter().flatten().map(|e| e.start).collect();
                gone.extend(
                    self.extents(&head, &was)?
                        .into_iter()
                        .filter(|e| !kept.contains(&e.start)),
                );
                // A page of packed maps is freed once the last of its maps is replaced.
                if let Some((page, n)) = self.shared_map(&was)? {
                    if !entries.iter().any(|e| e.child == was.child) {
                        let i = match spent.iter().position(|&(p, _)| p == page) {
                            Some(i) => i,
                            None => {
                                spent.push((page, 0));
                                spent.len() - 1
                            }
                        };
                        spent[i].1 += 1;
                        if spent[i].1 == n {
                            spent.remove(i);
                            gone.push(Extent {
                                start: page,
                                bytes: crate::cut::PAGE as u64,
                            });
                        }
                    }
                }
                replaced.insert(path, entries);
            }
            let head = built.unwrap_or(head);
            settle(&mut top, &mut Vec::new(), &replaced, w, &mut gone, &head)?;
            gone.push(root.orders[at].2);
            let (bytes, _) = build_from(head, top.entries, top.height, &mut |x| w.place(x))?;
            root.orders[at].2 = w.place(&bytes)?;
        }
        maps.finish(w)?;
        self.reader.settle(&mut root, turn, w, &mut gone)?;
        // What the takes since the last commit wrote, for the next commit to carry.
        if root.owed.bytes > 0 {
            gone.push(root.owed);
        }
        if take {
            let mut owed = if root.owed.bytes > 0 {
                decode_runs(&self.reader.read_extent(root.owed)?)?
            } else {
                Vec::new()
            };
            // After a take, that take's owed runs and free map among them.
            owed.extend(tail);
            owed.extend(w.runs_written().into_iter().map(|(start, pages)| Run {
                start,
                pages,
                tag: 0,
            }));
            root.owed = match owed.is_empty() {
                true => Extent::default(),
                false => w.place(&encode_runs(&owed))?,
            };
            root.takes += 1;
        } else {
            root.owed = Extent::default();
            root.takes = 0;
            root.generation += 1;
        }
        // The runs taken for the staged pages: the pages its blocks stand in named, the rest free; a
        // run another writer took that a commit passed over, free once that writer let it go.
        let (own, named) = self.reader.staged_runs();
        let mut unheld: Vec<(u64, u64)> = Vec::new();
        let mut lent = Vec::new();
        for &(s, n) in &root.lent {
            for (s, n) in crate::file::gaps(s, s + n, &own) {
                match lock::pages_taken(w.file(), s, n)? {
                    true => lent.push((s, n)),
                    false => unheld.push((s, n)),
                }
            }
        }
        for &(s, n) in &own {
            unheld.extend(crate::file::gaps(s, s + n, &named));
            w.cover(s + n);
        }
        if w.is_carried() {
            let mut pages = Vec::new();
            for &(s, n) in &named {
                let bytes = self.reader.read(s, n)?;
                for (i, page) in bytes.chunks(crate::cut::PAGE).enumerate() {
                    pages.push((s + i as u64, page.to_vec()));
                }
            }
            w.carries_also(pages);
        }
        spent.sort_unstable();
        // The free map as it stands now: the runs left free, those still waiting, and the pages
        // this generation stops naming, tagged with it.
        let mut map: Vec<Run> = w
            .left_free()
            .into_iter()
            .map(|(start, pages)| Run {
                start,
                pages,
                tag: 0,
            })
            .chain(waiting)
            .chain(unheld.iter().map(|&(start, pages)| Run {
                start,
                pages,
                tag: 0,
            }))
            .chain(gone.iter().map(|e| Run {
                start: e.start,
                pages: e.pages().max(1),
                tag: turn,
            }))
            .collect();
        map.sort_by_key(|r| r.start);
        let mut runs: Vec<Run> = Vec::with_capacity(map.len());
        for r in map {
            match runs.last_mut() {
                Some(l) if l.tag == r.tag && l.start + l.pages == r.start => l.pages += r.pages,
                _ => runs.push(r),
            }
        }
        root.free = if runs.is_empty() && spent.is_empty() {
            Extent::default()
        } else {
            w.place_end(&encode_free(&runs, &spent))?
        };
        // The runs other writers took that this commit passed over, and the pages its free map passed
        // over, lent until each is let go; the commit's last page past every run it passed into.
        let began = w.began();
        let mut end = w.next();
        let others: Vec<(u64, u64)> = w
            .fences()
            .iter()
            .flat_map(|&(s, n)| crate::file::gaps(s, s + n, &own))
            .collect();
        for &(s, n) in &others {
            if s >= began && s < end {
                end = end.max(s + n);
                lent.push((s, n));
            }
        }
        lent.extend(w.take_passed());
        w.cover(end);
        root.lent = lent;
        self.reader.sync_staged()?;
        for (start, pages) in w.taken() {
            self.reused += pages;
            root.reused.push((turn, start, pages));
        }
        while root.reused.len() > REUSED_KEPT {
            let (g, _, _) = root.reused.remove(0);
            root.reused_from = root.reused_from.max(g);
        }
        root.turn = turn;
        Ok(root)
    }

    /// Every page an entry's block holds alone: its page map's run where the map lies alone in it, and
    /// each column's dictionary and pages.
    fn extents(&self, head: &Head, e: &Entry) -> Result<Vec<Extent>> {
        let (run, at) = e.map_run();
        let buf = self.reader.read_extent(run)?;
        let map = PageMap::decode(&buf[at..], &head.level_text)?;
        let mut out = Vec::new();
        if maps_held(&buf, at) == 1 {
            out.push(run);
        }
        for c in &map.columns {
            out.extend(c.dictionary);
            out.extend(c.pages.iter().map(|p| p.at));
        }
        Ok(out)
    }

    /// Every page an order holds let go: its top, each directory page below it, each block's pages
    /// (`extents`), and a page of packed maps once the last of its maps is let go, as a block
    /// replaced lets its map go.
    fn order_pages(&self, top: Extent, gone: &mut Vec<Extent>, spent: &mut Spent) -> Result<()> {
        let (head, entries) = decode_top(&self.reader.read_extent(top)?)?;
        let mut node = Node {
            entries,
            height: head.height,
            kids: BTreeMap::new(),
            at: top,
        };
        gone.push(top);
        self.pages_under(&mut node, &head, gone, spent)
    }

    fn pages_under(
        &self,
        node: &mut Node,
        head: &Head,
        gone: &mut Vec<Extent>,
        spent: &mut Spent,
    ) -> Result<()> {
        for i in 0..node.entries.len() {
            if node.height > 1 {
                self.read_kid(node, head, i)?;
                gone.push(node.entries[i].child);
                let kid = node.kids.get_mut(&i).expect("a page read");
                self.pages_under(kid, head, gone, spent)?;
                continue;
            }
            let e = &node.entries[i];
            gone.extend(self.extents(head, e)?);
            if let Some((page, n)) = self.shared_map(e)? {
                let at = match spent.iter().position(|&(p, _)| p == page) {
                    Some(at) => at,
                    None => {
                        spent.push((page, 0));
                        spent.len() - 1
                    }
                };
                spent[at].1 += 1;
                if spent[at].1 == n {
                    spent.remove(at);
                    gone.push(Extent {
                        start: page,
                        bytes: crate::cut::PAGE as u64,
                    });
                }
            }
        }
        Ok(())
    }

    /// The page a block's page map shares with others, and how many maps it holds; none where the
    /// map lies alone in its run.
    fn shared_map(&self, e: &Entry) -> Result<Option<(u64, u32)>> {
        let (run, at) = e.map_run();
        if at == 0 {
            return Ok(None);
        }
        let first = self.reader.read_extent(Extent {
            start: run.start,
            bytes: MAP_HEAD as u64,
        })?;
        Ok(match maps_held(&first, at) {
            1 => None,
            n => Some((run.start, n)),
        })
    }

    /// An entry whose pages are staged, its pages written into the file and its page map with them:
    /// packed with the other maps the commit writes, where the snail packs its maps. Returns the
    /// entry, and the pages its block holds alone, as `extents` gives them.
    fn relocate(
        &self,
        w: &mut Writer,
        head: &Head,
        mut e: Entry,
        maps: &mut MapPages,
        turn: u64,
    ) -> Result<(Entry, Vec<Extent>)> {
        if e.child.start < STAGED {
            let held = self.extents(head, &e)?;
            return Ok((e, held));
        }
        let mut map = read_map(&self.reader, &e, &head.level_text)?;
        // The rows it left dead die at the commit's turn, named now.
        let named = map.died.contains(&crate::directory::THIS_COMMIT);
        for d in map.died.iter_mut().filter(|d| **d == crate::directory::THIS_COMMIT) {
            *d = turn;
        }
        let whole = map.columns.iter().all(|c| {
            c.dictionary.is_none_or(|d| d.start >= STAGED)
                && c.pages.iter().all(|p| p.at.start >= STAGED)
        }) && !map.columns.iter().any(|c| {
            c.dictionary.into_iter().chain(c.pages.iter().map(|p| p.at)).any(|x| self.reader.is_filed(x))
        });
        if whole {
            // A block written whole lies in one file, its columns in one run, as a write lays a
            // block out: its page map packed with the commit's other maps where the snail packs them,
            // else alone at the run's start.
            let bytes = map.encode().len();
            let data: u64 = map
                .columns
                .iter()
                .flat_map(|c| c.dictionary.into_iter().chain(c.pages.iter().map(|p| p.at)))
                .map(|x| x.pages().max(1))
                .sum();
            let (child, mut at) = maps.place(w, bytes, data, true)?;
            let mut copy = |x: Extent| -> Result<Extent> {
                w.write_at(at, &self.reader.read_extent(x)?)?;
                let moved = Extent {
                    start: at,
                    bytes: x.bytes,
                };
                at += x.pages().max(1);
                Ok(moved)
            };
            for c in &mut map.columns {
                if let Some(d) = c.dictionary {
                    c.dictionary = Some(copy(d)?);
                }
                for p in &mut c.pages {
                    p.at = copy(p.at)?;
                }
            }
            let encoded = map.encode();
            if encoded.len() != bytes {
                return Err(Error::new(
                    "a page map changed its size when its block moved",
                ));
            }
            maps.write(w, child, &encoded)?;
            e.child = child;
            let held = map
                .columns
                .iter()
                .flat_map(|c| c.dictionary.into_iter().chain(c.pages.iter().map(|p| p.at)))
                .chain((e.map_run().1 == 0).then(|| e.map_run().0))
                .collect();
            return Ok((e, held));
        }
        // A map the clock sweep sent once every page it names lay in the file names them there, and
        // stands where it lies, unless the commit names its deaths' turn in it.
        let (run, at) = e.map_run();
        let stands = at == 0 && !named && self.reader.staged_map_stands(run);
        let mut copy = |x: Extent| -> Result<Extent> {
            if x.start < STAGED {
                Ok(x)
            } else if let Some(at) = self.reader.staged_in_file(x) {
                Ok(at)
            } else if stands {
                Err(Error::new("a page map sent names a page that is not in the file"))
            } else {
                w.place(&self.reader.read_extent(x)?)
            }
        };
        for c in &mut map.columns {
            if let Some(d) = c.dictionary {
                c.dictionary = Some(copy(d)?);
            }
            for p in &mut c.pages {
                p.at = copy(p.at)?;
            }
        }
        if stands {
            let lies = self
                .reader
                .staged_in_file(run)
                .ok_or_else(|| Error::new("a page map sent is not in the file"))?;
            e.child = map_child(lies.start, 0, run.bytes as usize);
            let held = map
                .columns
                .iter()
                .flat_map(|c| c.dictionary.into_iter().chain(c.pages.iter().map(|p| p.at)))
                .chain(std::iter::once(lies))
                .collect();
            return Ok((e, held));
        }
        let encoded = map.encode();
        let (child, _) = maps.place(w, encoded.len(), 0, false)?;
        maps.write(w, child, &encoded)?;
        e.child = child;
        let held = map
            .columns
            .iter()
            .flat_map(|c| c.dictionary.into_iter().chain(c.pages.iter().map(|p| p.at)))
            .chain((e.map_run().1 == 0).then(|| e.map_run().0))
            .collect();
        Ok((e, held))
    }

    /// Notes that a block of an order is replaced by `new`: either a block the transaction began from,
    /// or one it staged itself, found among those that stand for a block it began from.
    fn rebase(&mut self, key: (usize, usize), old: &Entry, new: &[Entry]) -> Result<()> {
        let log = self.rebased.entry(key).or_default();
        if old.child.start < STAGED {
            log.push(Rebased {
                first: old.first.clone(),
                child: old.child,
                entries: new.to_vec(),
                head: None,
            });
            return Ok(());
        }
        for r in log.iter_mut() {
            if let Some(i) = r.entries.iter().position(|e| e.child == old.child) {
                r.entries.splice(i..i + 1, new.iter().cloned());
                return Ok(());
            }
        }
        Err(Error::new(
            "a block staged is none of the blocks the transaction wrote",
        ))
    }

    #[doc(hidden)]
    pub fn stop_at(&mut self, stop: Option<crate::file::Stop>) {
        if let Some(w) = self.writer.as_mut() {
            w.stop_at(stop);
        }
    }

    /// Reads each table the statement under way has not written on `root`'s orders, those it wrote
    /// on the root it reads.
    pub(super) fn read_as_written(&mut self, root: &Root) {
        for (t, o, top) in &mut self.root.orders {
            if self.wrote.contains(t) {
                continue;
            }
            if let Some((_, _, at)) = root.orders.iter().find(|(rt, ro, _)| rt == t && ro == o) {
                *top = *at;
            }
        }
    }

    /// Applies one statement's changes to every order of a table. Returns the blocks rewritten in
    /// order, and the orders written.
    pub(super) fn apply(&mut self, ti: usize, changes: Vec<Change>) -> Result<(u64, u64)> {
        let table = self.catalog.tables[ti].clone();
        self.wrote.insert(table.name.clone());
        let changes = self.moved_out(&table, changes)?;
        for c in &changes {
            match c {
                Change::Insert(r) | Change::Replace(_, r) => {
                    check(&table, r)?;
                }
                Change::Delete(_) => {}
            }
        }
        // A row written into a partition lies within its bound.
        let written: Vec<&Row> = changes
            .iter()
            .filter_map(|c| match c {
                Change::Insert(r) | Change::Replace(_, r) => Some(r),
                Change::Delete(_) => None,
            })
            .collect();
        self.bounds_held(&table, &written)?;
        // The rows it deletes or replaces, named before any block is locked.
        let named: Vec<(&Row, bool)> = changes
            .iter()
            .filter_map(|c| match c {
                Change::Replace(o, n) => Some((
                    o,
                    self.locks_fixed == Some((ti, true))
                        || super::locking::key_changed(&table, o, n),
                )),
                Change::Delete(r) => Some((r, true)),
                Change::Insert(_) => None,
            })
            .collect();
        // A writer of the table holds its lock in ROW EXCLUSIVE, as PostgreSQL's does; where it
        // waited for another writer's DDL, whose commit moved the catalog, the statement is read
        // again on the catalog as committed.
        if self.lock_table(ti, super::tablelock::Mode::RowExclusive, false)?
            && self.catalog_moved(&self.reader.peek_root()?)
        {
            self.stale = true;
            return Ok((0, 0));
        }
        self.name_rows(ti, &named)?;
        // A transaction of one snapshot writes the version it reads; its commit writes the newest.
        if self.held {
            return self.apply_beside(ti, &table, changes);
        }
        let mut stage = self.reader.stage();
        let mut applied: Vec<u64> = Vec::new();
        for oi in 0..table.orders.len() {
            SHARED_AT.with(|s| s.set(None));
            match self.apply_order(&mut stage, ti, &table, oi, &changes) {
                Ok(a) => applied.extend(a),
                // A key a unique order holds: the statement names the first row it refuses.
                Err(e) => match SHARED_AT.with(|s| s.take()) {
                    Some(at) => {
                        return Err(self.shared_across(&mut stage, &table, oi, (at, e), &changes)?)
                    }
                    None => return Err(e),
                },
            }
        }
        let (rewritten, orders) = self.apply_to_strands(&table, &changes)?;
        if !self.stale {
            self.queued(ti, &changes)?;
        }
        Ok((
            applied.iter().sum::<u64>() + rewritten,
            applied.len() as u64 + orders,
        ))
    }

    /// What a statement's changes come to on one order: for each row, the row taken from it and the
    /// row written into it, keys and values as the order holds them. A partial strand takes the rows
    /// its predicate admits: a row replaced by one it does not admit leaves it, and one it did not
    /// admit comes in when its replacement passes.
    pub(super) fn effects_on(
        &self,
        table: &Table,
        order: &Order,
        changes: &[Change],
    ) -> Result<Vec<Effect>> {
        let held =
            |r: &Row| -> Vec<Datum> { order.columns.iter().map(|&c| r[c].clone()).collect() };
        let predicate = super::partial::Predicate::of(&self.catalog, table, order)?;
        let admits = |r: &Row| predicate.as_ref().is_none_or(|p| p.admits(table, r));
        // Each change by its place among the statement's.
        let changes: Vec<(usize, std::borrow::Cow<Change>)> = changes
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                let routed = match c {
                    _ if predicate.is_none() => std::borrow::Cow::Borrowed(c),
                    Change::Insert(r) | Change::Delete(r) if !admits(r) => return None,
                    Change::Replace(o, n) => match (admits(o), admits(n)) {
                        (true, true) => std::borrow::Cow::Borrowed(c),
                        (true, false) => std::borrow::Cow::Owned(Change::Delete(o.clone())),
                        (false, true) => std::borrow::Cow::Owned(Change::Insert(n.clone())),
                        (false, false) => return None,
                    },
                    c => std::borrow::Cow::Borrowed(c),
                };
                Some((i, routed))
            })
            .collect();
        // A row replaced in place, as 18.6's UPDATE is HOT where its page has room: its key on the
        // table's order the same, and every strand holding the same values of it.
        let in_place = |o: &Row, n: &Row| -> Result<bool> {
            for x in &table.orders {
                let alike = if x.table_order {
                    key_of(table, x, o)? == key_of(table, x, n)?
                } else {
                    let held_x = |r: &Row| -> Vec<Datum> {
                        x.columns.iter().map(|&c| r[c].clone()).collect()
                    };
                    super::image::held_alike(&held_x(o), &held_x(n))
                };
                if !alike {
                    return Ok(false);
                }
            }
            Ok(true)
        };
        let mut effects = Vec::new();
        for (made, c) in &changes {
            let made = *made;
            match c.as_ref() {
                Change::Insert(r) => effects.push(Effect {
                    key: key_of(table, order, r)?,
                    values: held(r),
                    delete: false,
                    chain: None,
                    lands: true,
                    made,
                }),
                Change::Delete(r) => effects.push(Effect {
                    key: key_of(table, order, r)?,
                    values: held(r),
                    delete: true,
                    // A row an UPDATE took to another partition names none in its place.
                    chain: self
                        .moved_from
                        .iter()
                        .any(|(t, m)| *t == table.name && m == r)
                        .then(Vec::new),
                    lands: false,
                    made,
                }),
                Change::Replace(o, n) => {
                    if super::image::held_alike(&held(o), &held(n)) {
                        continue;
                    }
                    let to = key_of(table, order, n)?;
                    effects.push(Effect {
                        key: key_of(table, order, o)?,
                        values: held(o),
                        delete: true,
                        chain: Some(to.clone()),
                        lands: false,
                        made,
                    });
                    effects.push(Effect {
                        key: to,
                        values: held(n),
                        delete: false,
                        chain: None,
                        lands: !order.table_order || !in_place(o, n)?,
                        made,
                    });
                }
            }
        }
        Ok(effects)
    }

    /// What a write of one order marks for a serializable round: each block it changes, by its byte;
    /// on the table's own order, each row's key it changes; and each block a key lands in, a block the
    /// transaction already staged by the block it began from.
    pub(super) fn written_of(
        &self,
        ti: usize,
        oi: usize,
        order: &Order,
        blocks: &[(Entry, bool)],
        effects: &[&Effect],
    ) -> super::serial::Written {
        let key = self.lock_key(ti);
        let byte = |e: &Entry| lock::block_byte_of(key, oi, &e.first);
        let begun = |e: &Entry| {
            self.rebased
                .get(&(ti, oi))
                .and_then(|rs| {
                    rs.iter()
                        .find(|r| r.entries.iter().any(|x| x.child.start == e.child.start))
                })
                .map_or_else(|| byte(e), |r| lock::block_byte_of(key, oi, &r.first))
        };
        super::serial::Written {
            blocks: blocks
                .iter()
                .filter(|(e, _)| e.child.start < STAGED)
                .map(|(e, _)| byte(e))
                .collect(),
            rows: match order.table_order {
                true => effects
                    .iter()
                    .map(|e| lock::row_byte(key, oi, &e.key))
                    .collect(),
                false => Vec::new(),
            },
            landed: blocks
                .iter()
                .filter(|(_, lands)| *lands)
                .map(|(e, _)| match e.child.start < STAGED {
                    true => byte(e),
                    false => begun(e),
                })
                .collect(),
        }
    }

    /// One order's part of a statement: its effects routed to their blocks, each block written
    /// afresh, then the directory above them up to a new top. Returns the blocks rewritten in order,
    /// or none where the order holds no column the statement changed.
    pub(super) fn apply_order(
        &mut self,
        w: &mut dyn Place,
        ti: usize,
        table: &Table,
        oi: usize,
        changes: &[Change],
    ) -> Result<Option<u64>> {
        if self.stale {
            return Ok(None);
        }
        let order = &table.orders[oi];
        let effects = self.effects_on(table, order, changes)?;
        if effects.is_empty() {
            return Ok(None);
        }
        // At a transaction of one snapshot's commit, the blocks of its version nobody wrote
        // meanwhile are named as it staged them, and only the rest routed.
        let effects = match self.committing {
            true => match self.named_as_staged(w, ti, table, oi, effects)? {
                Ok(done) => return Ok(done),
                Err(effects) => effects,
            },
            false => effects,
        };
        self.apply_effects(w, ti, table, oi, effects)
    }

    /// One order's effects routed to their blocks, each block written afresh, then the directory
    /// above them up to a new top. Returns the blocks rewritten in order.
    pub(super) fn apply_effects(
        &mut self,
        w: &mut dyn Place,
        ti: usize,
        table: &Table,
        oi: usize,
        effects: Vec<Effect>,
    ) -> Result<Option<u64>> {
        let order = &table.orders[oi];
        // In a transaction of one snapshot the root it began its own rows on names its staged pages.
        let replacing = self.own_from.is_none().then(Replacing::begin);
        let at = self
            .root
            .orders
            .iter()
            .position(|(t, o, _)| *t == table.name && *o == order.name)
            .ok_or_else(|| {
                Error::new(format!("{}: the root names no {}", table.name, order.name))
            })?;
        let (mut head, entries) = crate::write::top_read(
            table,
            order,
            &self.reader.read_extent(self.root.orders[at].2)?,
        )?;
        let mut top = Node {
            entries,
            height: head.height,
            kids: BTreeMap::new(),
            at: Extent::default(),
        };
        let mut pruned = 0;
        let mut replaced: BTreeMap<Vec<usize>, Vec<Entry>> = BTreeMap::new();
        if top.entries.is_empty() {
            if effects.iter().any(|e| e.delete) {
                return Err(Error::new(format!("{} holds no row to delete", order.name)));
            }
            // The order's first rows: its lock taken, as a block's is, and the order still empty.
            let b = lock::block_byte_of(self.lock_key(ti), oi, &[]);
            if !self.locks.contains(&b) {
                self.lock_byte(b, Waiting::Wait)?;
                self.locks.insert(b);
                if !self.empty_in_newest(table, order)? {
                    self.stale = true;
                    return Ok(None);
                }
            }
            let mut written = super::serial::Written::blocks(vec![b]);
            written.landed.push(b);
            if order.table_order {
                let key = self.lock_key(ti);
                written.rows = effects
                    .iter()
                    .map(|e| lock::row_byte(key, oi, &e.key))
                    .collect();
            }
            self.mark_wrote(ti, oi, &written)?;
            let made: Vec<usize> = effects.iter().map(|e| e.made).collect();
            let rows: Vec<Vec<Datum>> = effects.into_iter().map(|e| e.values).collect();
            let (entries, first) = self.written_in_order(w, table, order, rows, &made)?;
            top.entries = entries;
            top.height = 1;
            head = first;
            self.rebased.entry((ti, oi)).or_default().push(Rebased {
                first: Vec::new(),
                child: Extent::default(),
                entries: top.entries.clone(),
                head: Some(head.clone()),
            });
        } else {
            let mut by_block: BTreeMap<Vec<usize>, Vec<Effect>> = BTreeMap::new();
            let mut taken = BTreeMap::new();
            let mut found = self.routed_on(ti, order);
            for e in effects {
                let mut path = Vec::new();
                if e.delete {
                    path = self.holding(
                        &mut top,
                        &head,
                        (table, order),
                        &e,
                        &mut taken,
                        found.as_mut(),
                    )?;
                } else {
                    self.locate(&mut top, &head, &e.key, &mut path)?;
                }
                // A row written is checked against the block after its own, where glibc orders it.
                if let (false, Some(next)) = (e.delete, following(&top, &path)) {
                    crate::write::agreed_beside(table, order, &e.key, next)?;
                }
                by_block.entry(path).or_default().push(e);
            }
            let blocks: Vec<Entry> = by_block.keys().map(|p| entry_at(&top, p).clone()).collect();
            let landing: Vec<(Entry, bool)> = by_block
                .iter()
                .map(|(p, es)| (entry_at(&top, p).clone(), es.iter().any(|e| e.lands)))
                .collect();
            let all: Vec<&Effect> = by_block.values().flatten().collect();
            let written = self.written_of(ti, oi, order, &landing, &all);
            if !self.lock_blocks(ti, oi, blocks, Waiting::Wait)? {
                self.stale = true;
                return Ok(None);
            }
            self.mark_wrote(ti, oi, &written)?;
            let mut by_block = by_block.into_iter();
            while let Some((path, effects)) = by_block.next() {
                let entry = entry_at(&top, &path).clone();
                let wrote = self.write_block_afresh(
                    w,
                    table,
                    order,
                    &head,
                    &entry,
                    effects,
                    Writing::Effects,
                );
                let (new, rewrote) = match wrote {
                    Ok(wrote) => wrote,
                    // A key a unique order holds: the blocks after it read for the first row the
                    // statement made that it refuses.
                    Err(e) => {
                        let Some(at) = SHARED_AT.with(|s| s.get()) else {
                            return Err(e);
                        };
                        let later = self.keys_first(w, table, order, &head, &top, by_block, at)?;
                        let (at, e) = later.unwrap_or((at, e));
                        SHARED_AT.with(|s| s.set(Some(at)));
                        return Err(e);
                    }
                };
                pruned += rewrote as u64;
                self.rebase((ti, oi), &entry, &new)?;
                replaced.insert(path, new);
            }
        }
        let mut path = Vec::new();
        let mut gone = Vec::new();
        settle(&mut top, &mut path, &replaced, w, &mut gone, &head)?;
        let (bytes, _) = build_from(head, top.entries, top.height, &mut |b| w.place(b))?;
        let extent = w.place(&bytes)?;
        gone.push(std::mem::replace(&mut self.root.orders[at].2, extent));
        // The staged pages it no longer names: those the outermost statement staged itself dropped
        // now, the rest as it ends.
        if let Some(r) = replacing {
            gone.extend(r.end());
            self.reader.staged_replaced_from(&gone, statement_staged());
        }
        Ok(Some(pruned))
    }

    /// Of the blocks given, those holding a row the statement made before the change `at`, read for
    /// their keys alone: the first such row whose key a unique order holds, by its place, with its
    /// refusal.
    #[allow(clippy::too_many_arguments)]
    fn keys_first(
        &self,
        w: &mut dyn Place,
        table: &Table,
        order: &Order,
        head: &Head,
        top: &Node,
        blocks: impl Iterator<Item = (Vec<usize>, Vec<Effect>)>,
        mut at: usize,
    ) -> Result<Option<(usize, Error)>> {
        let mut first = None;
        for (path, effects) in blocks {
            if !effects.iter().any(|e| !e.delete && e.made < at) {
                continue;
            }
            SHARED_AT.with(|s| s.set(None));
            let entry = entry_at(top, &path).clone();
            let Err(e) =
                self.write_block_afresh(w, table, order, head, &entry, effects, Writing::Keys)
            else {
                continue;
            };
            match SHARED_AT.with(|s| s.take()) {
                Some(m) if m < at => {
                    at = m;
                    first = Some((m, e));
                }
                Some(_) => {}
                None => return Err(e),
            }
        }
        Ok(first)
    }

    /// A statement's changes refused on the order `oi` for the key of its change `at`: each unique
    /// order after it, which no row reached, read for its keys alone, of the rows made before `at`, and
    /// of `at`'s where its index was made before; the first refused named, as PostgreSQL puts each row
    /// into its indexes in turn, the first made first.
    fn shared_across(
        &self,
        w: &mut dyn Place,
        table: &Table,
        oi: usize,
        shared: (usize, Error),
        changes: &[Change],
    ) -> Result<Error> {
        let made_at = |o: usize| index_made(&self.catalog, table, o);
        let (mut at, mut on, mut first) = (shared.0, oi, shared.1);
        for (o, order) in table.orders.iter().enumerate().skip(oi + 1) {
            if !order.unique {
                continue;
            }
            let below = at + usize::from(made_at(o) < made_at(on));
            let effects: Vec<Effect> = self
                .effects_on(table, order, changes)?
                .into_iter()
                .filter(|e| e.delete || e.made < below)
                .collect();
            if !effects.iter().any(|e| !e.delete) {
                continue;
            }
            let held = self
                .root
                .orders
                .iter()
                .find(|(t, n, _)| *t == table.name && *n == order.name)
                .ok_or_else(|| {
                    Error::new(format!("{}: the root names no {}", table.name, order.name))
                })?;
            let (head, entries) =
                crate::write::top_read(table, order, &self.reader.read_extent(held.2)?)?;
            let met = if entries.is_empty() {
                // An empty order: the rows the statement brings, against each other.
                let brought: Vec<&Effect> = effects.iter().filter(|e| !e.delete).collect();
                let rows = held_rows(table, order, brought.iter().map(|e| e.values.as_slice()));
                crate::write::laid_out_or_shared(table, order, &rows, None)?
                    .err()
                    .map(|r| (brought[r].made, crate::write::key_shared_by(table, order, &rows, r)))
            } else {
                let mut top = Node {
                    entries,
                    height: head.height,
                    kids: BTreeMap::new(),
                    at: Extent::default(),
                };
                let mut by_block: BTreeMap<Vec<usize>, Vec<Effect>> = BTreeMap::new();
                for e in effects {
                    let mut path = Vec::new();
                    self.locate(&mut top, &head, &e.key, &mut path)?;
                    by_block.entry(path).or_default().push(e);
                }
                self.keys_first(w, table, order, &head, &top, by_block.into_iter(), below)?
            };
            if let Some((m, e)) = met {
                (at, on, first) = (m, o, e);
            }
        }
        Ok(first)
    }

    /// Locks the blocks a statement changes before it reads them: each block the transaction began
    /// from, by its table, order and first key, in the order of their locks; a block the transaction
    /// staged lies under the lock of the block it began from. Returns false where a lock was not
    /// taken, under `Waiting::Try`, or where a block was written since the root the round reads.
    pub(super) fn lock_blocks(
        &mut self,
        ti: usize,
        oi: usize,
        blocks: Vec<Entry>,
        waiting: Waiting,
    ) -> Result<bool> {
        self.wrote.insert(self.catalog.tables[ti].name.clone());
        let key = self.lock_key(ti);
        let mut want: Vec<(u64, Entry)> = blocks
            .into_iter()
            .filter(|e| e.child.start < STAGED)
            .map(|e| (lock::block_byte_of(key, oi, &e.first), e))
            .collect();
        // Blocks sharing a byte, a place cut by count among them, take it once, and each is checked.
        want.sort_by_key(|x| x.0);
        let mut got = Vec::new();
        for (b, _) in &want {
            if self.locks.contains(b) || got.contains(b) {
                continue;
            }
            if !self.lock_byte(*b, waiting)? {
                for &g in &got {
                    self.unlock_byte(g)?;
                    self.locks.remove(&g);
                }
                return Ok(false);
            }
            got.push(*b);
            self.locks.insert(*b);
        }
        // Blocks it held locked already were the newest under the root it reads, and nobody has
        // written them since: no root is read again for them.
        // Blocks staged on as first found are never the commit's: no root is read again for them.
        if got.is_empty() || FIRST_FOUND.with(|f| f.get()) {
            self.locks.extend(got);
            return Ok(true);
        }
        self.locks.extend(got);
        // Each block, under its lock, is the block the newest root names at its first key.
        let blocks: Vec<Entry> = want.into_iter().map(|(_, e)| e).collect();
        self.newest_names(ti, oi, &blocks)
    }

    /// Whether the newest root names each block the round reads, by its first key: a block the
    /// transaction staged lies under the lock of the block it began from, and is its own. An order
    /// the newest root does not name yet, one the transaction declared, holds only blocks of its own.
    pub(super) fn newest_names(&self, ti: usize, oi: usize, blocks: &[Entry]) -> Result<bool> {
        let blocks: Vec<&Entry> = blocks.iter().filter(|e| e.child.start < STAGED).collect();
        let root = self.reader.peek_root()?;
        let table = &self.catalog.tables[ti];
        let order = &table.orders[oi];
        let Some(at) = root
            .orders
            .iter()
            .position(|(t, o, _)| *t == table.name && *o == order.name)
        else {
            return Ok(blocks.is_empty());
        };
        let (head, entries) =
            crate::write::top_read(table, order, &self.reader.read_extent(root.orders[at].2)?)?;
        if entries.is_empty() && !blocks.is_empty() {
            return Ok(false);
        }
        let mut top = Node {
            entries,
            height: head.height,
            kids: BTreeMap::new(),
            at: Extent::default(),
        };
        for e in blocks {
            let mut path = Vec::new();
            self.locate_block(&mut top, &head, &e.first, e.child, &mut path)?;
            if entry_at(&top, &path).child != e.child {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether an order holds no row in the newest root, or is one the newest root does not name yet.
    pub(super) fn empty_in_newest(&self, table: &Table, order: &Order) -> Result<bool> {
        // A table the transaction laid out again holds, in the newest root, only the rows it laid.
        let of = table.elements_of.as_deref().unwrap_or(&table.name);
        if self.declared.as_ref().is_some_and(|d| d.relaid.iter().any(|(n, _)| n == of)) {
            return Ok(true);
        }
        let root = self.reader.peek_root()?;
        match root
            .orders
            .iter()
            .find(|(t, o, _)| *t == table.name && *o == order.name)
        {
            Some((_, _, top)) => Ok(decode_top(&self.reader.read_extent(*top)?)?.1.is_empty()),
            None => Ok(true),
        }
    }

    /// Reads down the directory to the block a key belongs with, keeping the pages read.
    pub(super) fn locate(
        &self,
        node: &mut Node,
        head: &Head,
        key: &[KeyValue],
        path: &mut Vec<usize>,
    ) -> Result<()> {
        let i = pick(&node.entries, key);
        path.push(i);
        if node.height > 1 {
            self.read_kid(node, head, i)?;
            self.locate(node.kids.get_mut(&i).unwrap(), head, key, path)?;
        }
        Ok(())
    }

    /// The directory page under entry `i` of `node`, read where it is not yet.
    fn read_kid(&self, node: &mut Node, head: &Head, i: usize) -> Result<()> {
        if !node.kids.contains_key(&i) {
            let entries = decode_page(
                &self.reader.read_extent(node.entries[i].child)?,
                head,
                node.entries[i].bound(),
            )?;
            node.kids.insert(
                i,
                Node {
                    entries,
                    height: node.height - 1,
                    kids: BTreeMap::new(),
                    at: node.entries[i].child,
                },
            );
        }
        Ok(())
    }

    /// Moves a path to the block before the one it names, reading the directory pages on the way;
    /// false where it names the first.
    fn back(&self, node: &mut Node, head: &Head, path: &mut Vec<usize>) -> Result<bool> {
        let Some(d) = path.iter().rposition(|&i| i > 0) else {
            return Ok(false);
        };
        path.truncate(d + 1);
        path[d] -= 1;
        let mut at: &mut Node = node;
        for i in &path[..d] {
            at = at.kids.get_mut(i).expect("a page read on the way down");
        }
        while at.height > 1 {
            let i = *path.last().expect("a path names an entry");
            self.read_kid(at, head, i)?;
            at = at.kids.get_mut(&i).expect("a page just read");
            path.push(at.entries.len() - 1);
        }
        Ok(true)
    }

    /// Every block a key may lie in, first to last: the block it belongs with, and before it each
    /// block the next one shares its first key with, while that key is the key.
    pub(super) fn blocks_of_key(
        &self,
        node: &mut Node,
        head: &Head,
        key: &[KeyValue],
    ) -> Result<Vec<Vec<usize>>> {
        let mut path = Vec::new();
        self.locate(node, head, key, &mut path)?;
        let mut run = vec![path.clone()];
        loop {
            let e = entry_at(node, &path);
            if !e.shared || e.first.as_slice() != key || !self.back(node, head, &mut path)? {
                break;
            }
            run.push(path.clone());
        }
        run.reverse();
        Ok(run)
    }

    /// Reads down the directory to the block whose first key is `first` and whose page map is
    /// `child`: of blocks sharing their first key, the one `child` names; where none is, the block
    /// the key belongs with.
    pub(super) fn locate_block(
        &self,
        node: &mut Node,
        head: &Head,
        first: &[KeyValue],
        child: Extent,
        path: &mut Vec<usize>,
    ) -> Result<()> {
        self.locate(node, head, first, path)?;
        let mut at = path.clone();
        loop {
            let e = entry_at(node, &at);
            if e.child == child {
                *path = at;
                return Ok(());
            }
            if !e.shared || e.first.as_slice() != first || !self.back(node, head, &mut at)? {
                return Ok(());
            }
        }
    }

    /// The block a row a change deletes or replaces lies in: the block its key belongs with; where
    /// blocks share the key, the one the ctid its finder found it by names, `found` holding those
    /// of each row's values not yet routed; where none is found, the first of them holding a live
    /// row of its values that no change routed before it has taken, `taken` counting each block's.
    pub(super) fn holding(
        &self,
        top: &mut Node,
        head: &Head,
        on: (&Table, &Order),
        e: &Effect,
        taken: &mut BTreeMap<Vec<usize>, HashMap<Vec<Datum>, usize>>,
        found: Option<&mut HashMap<Vec<Datum>, Vec<u32>>>,
    ) -> Result<Vec<usize>> {
        let mut run = self.blocks_of_key(top, head, &e.key)?;
        if run.len() > 1 {
            if let Some(blocks) = found.and_then(|f| f.get_mut(&e.values)) {
                for path in &run {
                    let map = read_map(&self.reader, entry_at(top, path), &head.level_text)?;
                    let at = super::walk::tid_block(&map, self.root.pages)
                        .and_then(|b| blocks.iter().position(|&f| u64::from(f) == b));
                    if let Some(at) = at {
                        blocks.swap_remove(at);
                        if let Some(n) = taken.get_mut(path).and_then(|t| t.get_mut(&e.values)) {
                            *n = n.saturating_sub(1);
                        }
                        return Ok(path.clone());
                    }
                }
            }
            for path in &run {
                if !taken.contains_key(path) {
                    let live = self.live_alike(on, head, entry_at(top, path))?;
                    taken.insert(path.clone(), live);
                }
                let live = taken.get_mut(path).expect("counted just now");
                if let Some(n) = live.get_mut(&e.values).filter(|n| **n > 0) {
                    *n -= 1;
                    return Ok(path.clone());
                }
            }
        }
        Ok(run.pop().expect("a key belongs with a block"))
    }

    /// How many live rows of a block hold each row's values, as its order holds them.
    pub(super) fn live_alike(
        &self,
        (table, order): (&Table, &Order),
        head: &Head,
        entry: &Entry,
    ) -> Result<HashMap<Vec<Datum>, usize>> {
        let map = read_map(&self.reader, entry, &head.level_text)?;
        let columns = self.block_columns(table, order, &map)?;
        let types: Vec<ColumnType> = order.columns.iter().map(|&c| table.columns[c].ty).collect();
        let dead: std::collections::HashSet<u32> = map.dead.iter().copied().collect();
        let mut live: HashMap<Vec<Datum>, usize> = HashMap::new();
        for p in (0..map.rows() as usize).filter(|p| !dead.contains(&(*p as u32))) {
            let row = columns
                .iter()
                .zip(&types)
                .map(|(v, &ty)| datum_typed(v, p, ty))
                .collect();
            *live.entry(row).or_default() += 1;
        }
        Ok(live)
    }

    /// What a round found wasted, as it ends: kept for the writer's next statement that writes, in a
    /// transaction, or its next commit that writes outside one, so that a read moves no row; the
    /// round committing nothing. Returns the blocks pruned and the pages written.
    pub(super) fn round_wasted(&mut self, wasted: Vec<Wasted>) -> Result<(u64, u64)> {
        // A reading of a statement calling a body that writes reads an older generation than the
        // one its calls staged: nothing it found is pruned over theirs.
        if super::own::writing::reading() {
            return Ok((0, 0));
        }
        // A snail marked a replica is pruned by its applier's reads alone.
        if self.writes_marked(&self.root).is_err() {
            return Ok((0, 0));
        }
        let named = self.root.catalog_named();
        let mut kept = match self.unpruned.take() {
            Some((at, kept)) if at == named => kept,
            _ => Vec::new(),
        };
        for b in wasted {
            let known = kept
                .iter()
                .any(|k| k.table == b.table && k.order == b.order && k.child == b.child);
            if !known {
                kept.push(b);
            }
        }
        self.unpruned = Some((named, kept));
        Ok((0, 0))
    }

    /// Stages into the commit of a statement or a transaction that wrote the blocks rounds outside a
    /// transaction found wasted since, pruned as a transaction's prune stages them: one it wrote
    /// itself as it stands staged, one cut as it was written left so; one another writer has
    /// written since, or holds, left as it is. The list is let go either way; it is kept only for
    /// the catalog it was read under. Returns the blocks pruned.
    pub(super) fn prune_unpruned(&mut self) -> Result<u64> {
        let Some((named, wasted)) = self.unpruned.take() else {
            return Ok(0);
        };
        if named != self.root.catalog_named()
            || self.declared.is_some()
            || self.held
            || self.writes_marked(&self.root).is_err()
        {
            return Ok(0);
        }
        let wasted = wasted
            .into_iter()
            .map(|mut b| {
                let staged = self
                    .rebased
                    .get(&(b.table, b.order))
                    .and_then(|log| log.iter().find(|r| r.child == b.child));
                if let Some([e]) = staged.map(|r| r.entries.as_slice()) {
                    b.first = e.first.clone();
                    b.child = e.child;
                }
                b
            })
            .collect();
        let mut stage = self.reader.stage();
        self.prune_with(&mut stage, wasted)
    }

    /// Prunes the blocks a round found a page or more of waste in: each rewritten in order, its dead
    /// rows dropped, and cut again; then committed as a write is, or within the transaction begun.
    /// Returns the blocks pruned and the pages written.
    pub(super) fn prune(&mut self, wasted: Vec<Wasted>) -> Result<(u64, u64)> {
        // A snail marked a replica is pruned by its applier's reads alone; the version a transaction of
        // one snapshot reads goes with it unpruned.
        if self.writes_marked(&self.root).is_err() || self.held {
            return Ok((0, 0));
        }
        let written = self.written();
        let mut stage = self.reader.stage();
        let pruned = self.prune_with(&mut stage, wasted)?;
        match self.begun.as_mut() {
            Some((_, any)) => *any |= pruned > 0,
            None if pruned > 0 => self.commit()?,
            None => self.abandon()?,
        }
        Ok((pruned, self.written() - written))
    }

    fn prune_with(&mut self, w: &mut dyn Place, wasted: Vec<Wasted>) -> Result<u64> {
        let mut by_order: BTreeMap<(usize, usize), Vec<Wasted>> = BTreeMap::new();
        for b in wasted {
            by_order.entry((b.table, b.order)).or_default().push(b);
        }
        let mut pruned = 0;
        for ((ti, oi), blocks) in by_order {
            let table = self.catalog.tables[ti].clone();
            let order = &table.orders[oi];
            let at = self
                .root
                .orders
                .iter()
                .position(|(t, o, _)| *t == table.name && *o == order.name)
                .expect("a block read lies in an order the root names");
            let (head, entries) = crate::write::top_read(
                &table,
                order,
                &self.reader.read_extent(self.root.orders[at].2)?,
            )?;
            let mut top = Node {
                entries,
                height: head.height,
                kids: BTreeMap::new(),
                at: Extent::default(),
            };
            let mut replaced: BTreeMap<Vec<usize>, Vec<Entry>> = BTreeMap::new();
            for b in blocks {
                let mut path = Vec::new();
                self.locate_block(&mut top, &head, &b.first, b.child, &mut path)?;
                let entry = entry_at(&top, &path).clone();
                if entry.child != b.child || replaced.contains_key(&path) {
                    continue;
                }
                // A block another writer has locked, or has written since, is read as it is; and so, in a
                // transaction, is one the transaction does not hold, so that its read holds no writer
                // to its end.
                let held = self
                    .locks
                    .contains(&lock::block_byte_of(self.lock_key(ti), oi, &entry.first));
                if self.begun.is_some() && !held {
                    continue;
                }
                // A block this writer staged, of a table with no unique key, holding rows its
                // updates replaced, is left for a later prune: a writer waiting on those rows
                // follows each to the row that replaced it.
                let staged = self.rebased.get(&(ti, oi)).is_some_and(|log| {
                    log.iter()
                        .any(|r| r.entries.iter().any(|e| e.child == entry.child))
                });
                if staged
                    && unique_key(&table).is_none()
                    && read_map(&self.reader, &entry, &head.level_text)?.chained()
                {
                    continue;
                }
                if !self.lock_blocks(ti, oi, vec![entry.clone()], Waiting::Try)? {
                    continue;
                }
                let (new, _) = self.write_block_afresh(
                    w,
                    &table,
                    order,
                    &head,
                    &entry,
                    Vec::new(),
                    Writing::Rewritten,
                )?;
                self.rebase((ti, oi), &entry, &new)?;
                replaced.insert(path, new);
                pruned += 1;
            }
            if replaced.is_empty() {
                continue;
            }
            settle(
                &mut top,
                &mut Vec::new(),
                &replaced,
                w,
                &mut Vec::new(),
                &head,
            )?;
            let (bytes, _) = build_from(head, top.entries, top.height, &mut |x| w.place(x))?;
            self.root.orders[at].2 = w.place(&bytes)?;
        }
        Ok(pruned)
    }

    /// Every column of a block, whole: each of its leaves decoded, and the column made of them, in
    /// the order's columns' order.
    pub(super) fn block_columns(
        &self,
        table: &Table,
        order: &Order,
        map: &PageMap,
    ) -> Result<Vec<Values>> {
        let positions = map.rows() as usize;
        let leaves = order.leaves(table);
        let descs = leaf_descriptors(table, order)?;
        let mut columns = Vec::with_capacity(order.columns.len());
        for &c in &order.columns {
            let mut parts = Vec::new();
            for s in order.slots(table, c).unwrap() {
                let cp = &map.columns[s];
                let dictionary = cp
                    .dictionary
                    .map(|d| self.reader.read_extent(d))
                    .transpose()?;
                let pages = cp
                    .pages
                    .iter()
                    .map(|p| self.reader.read_extent(p.at))
                    .collect::<Result<Vec<_>>>()?;
                let slices: Vec<&[u8]> = pages.iter().map(Vec::as_slice).collect();
                parts.push(decode_leaf(
                    &descs[s],
                    &leaves[s].1,
                    dictionary.as_deref(),
                    &slices,
                    positions,
                )?);
            }
            columns.push(Values::from_leaves(table.columns[c].ty, parts));
        }
        Ok(columns)
    }

    /// One block's effects written: the dead marked and the new rows written after each column's
    /// last rows; or the block rewritten in order, where `writing` asks it, where it would hold more
    /// rows than a row group, or where rows come and the cut of its rows would make it more than one
    /// block. On the version a transaction of one snapshot reads, its rows stay after the block's
    /// last, whatever its cut, and the newest version alone says whether a unique key is shared; at
    /// its commit, a block of that version is cut where its rows after its last would cut it.
    /// Returns the entries that stand for it now, and whether it was rewritten.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn write_block_afresh(
        &self,
        w: &mut dyn Place,
        table: &Table,
        order: &Order,
        head: &Head,
        entry: &Entry,
        effects: Vec<Effect>,
        writing: Writing,
    ) -> Result<(Vec<Entry>, bool)> {
        let mut map = read_map(&self.reader, entry, &head.level_text)?;
        // The block's staged pages, where the write in hand keeps those it stops naming.
        let was: Vec<Extent> = match replacing() && entry.child.start >= STAGED {
            true => {
                let (run, at) = entry.map_run();
                let pages = map.columns.iter().flat_map(|c| {
                    c.dictionary.into_iter().chain(c.pages.iter().map(|p| p.at))
                });
                (at == 0).then_some(run).into_iter().chain(pages).collect()
            }
            false => Vec::new(),
        };
        let positions = map.rows() as usize;
        let leaves = order.leaves(table);
        let descs = leaf_descriptors(table, order)?;
        let columns = self.block_columns(table, order, &map)?;
        let mut dead: std::collections::BTreeSet<u32> = map.dead.iter().copied().collect();
        let types: Vec<ColumnType> = order.columns.iter().map(|&c| table.columns[c].ty).collect();
        let holds = |p: usize, values: &[Datum]| -> bool {
            columns.iter().zip(values).zip(&types).all(|((v, d), &ty)| {
                super::image::held_alike(&[datum_typed(v, p, ty)], std::slice::from_ref(d))
            })
        };
        let level_slots: Vec<usize> = order
            .levels
            .iter()
            .map(|l| order.slot(l.column()).unwrap())
            .collect();
        let mut gone: Vec<(usize, Vec<Datum>)> = Vec::new();
        let mut added: Vec<(Vec<KeyValue>, Vec<Datum>)> = Vec::new();
        let mut made: Vec<usize> = Vec::new();
        for e in effects {
            if e.delete {
                let found = (0..positions)
                    .find(|&p| !dead.contains(&(p as u32)) && holds(p, &e.values));
                // Read for its keys alone, a block is given the rows a statement takes by their keys.
                if found.is_none() && writing == Writing::Keys {
                    continue;
                }
                let p = found.ok_or_else(|| {
                    // A commit's rows, found on its snapshot, met one changed since by a writer it
                    // did not wait for.
                    if self.committing {
                        return super::beside::concurrent_update();
                    }
                    Error::new(format!(
                        "{}: a row the statement found is not in {}",
                        table.name, order.name
                    ))
                })?;
                dead.insert(p as u32);
                match e.chain {
                    // A replacement holding the dead row's own key is named by the row's columns.
                    Some(to) if to == e.key => map.own_chains.push(p as u32),
                    Some(to) => map.chains.push((p as u32, to)),
                    None => {}
                }
                gone.push((p, e.values));
            } else {
                added.push((e.key, e.values));
                made.push(e.made);
            }
        }
        // The block's live rows, and the new ones. Where rows come, they are laid out as a write lays
        // them out, which refuses two that share a unique order's key.
        let rows_now = || {
            let mut rows = Rows {
                columns: table.columns.iter().map(|c| Values::new(c.ty)).collect(),
            };
            let live: Vec<usize> = (0..positions)
                .filter(|p| !dead.contains(&(*p as u32)))
                .collect();
            let n = live.len() + added.len();
            for c in 0..table.columns.len() {
                match order.slot(c) {
                    Some(s) => {
                        for &p in &live {
                            push(&mut rows.columns[c], &datum_typed(&columns[s], p, types[s]));
                        }
                        for (_, row) in &added {
                            push(&mut rows.columns[c], &row[s]);
                        }
                    }
                    None => {
                        for _ in 0..n {
                            push(&mut rows.columns[c], &Datum::Null);
                        }
                    }
                }
            }
            rows
        };
        let mut rows = None;
        let grown = !added.is_empty()
            || (writing == Writing::Settled && (map.sorted as usize) < positions);
        let split = grown && writing != Writing::Beside && {
            let r = rows_now();
            let laid = crate::write::laid_out_or_shared(table, order, &r, Some(&head.level_text))?;
            let laid = laid.map_err(|at| {
                // The live rows come first: the row refused is one the statement brought.
                let brought = at.checked_sub(r.len() - added.len()).and_then(|a| made.get(a));
                SHARED_AT.with(|s| s.set(brought.copied()));
                crate::write::key_shared_by(table, order, &r, at)
            })?;
            rows = Some(r);
            laid.blocks.len() > 1
        };
        if writing == Writing::Keys {
            return Ok((Vec::new(), false));
        }
        if writing == Writing::Rewritten
            || split
            || (writing != Writing::Beside && positions + added.len() > ROW_GROUP_ROWS)
        {
            // Written in order, and cut by the counts as a block written afresh is.
            let rows = rows.unwrap_or_else(rows_now);
            let mut written = self.blocks_written(w, table, order, head, &rows)?;
            crate::directory::separate(
                &mut written,
                &head.level_text,
                Some(&entry.first),
                Some(entry.bound()),
            );
            // The first keeps the block's first key, and with it what the block before shares.
            if let Some(first) = written.first_mut() {
                first.shared = entry.shared;
            }
            replaced(was.into_iter());
            return Ok((written, true));
        }
        if writing == Writing::Settled {
            return Ok((vec![entry.clone()], false));
        }
        // The new rows go after the block's last, into its tail: plain pages of one disk page, each
        // written afresh as rows come, the k-page pages before them left as they lie.
        let orderers = order
            .levels
            .iter()
            .map(|l| table.columns[l.column()].orderer())
            .collect::<Result<Vec<_>>>()?;
        let key_at = |p: usize| -> Vec<KeyValue> {
            order
                .levels
                .iter()
                .zip(&level_slots)
                .enumerate()
                .map(|(li, (&l, &s))| {
                    let column = &table.columns[l.column()];
                    let d = datum_typed(&columns[s], p, column.ty);
                    level_key(column, orderers[li], l, &d, null_key(order, li))
                })
                .collect()
        };
        // Each row added and each row gone, its values as the order's leaves hold them.
        let in_leaves = |values: &[Datum]| -> Vec<Datum> {
            order
                .columns
                .iter()
                .zip(values)
                .flat_map(|(&c, d)| leaf_datums(table, c, d))
                .collect()
        };
        let added_leaves: Vec<Vec<Datum>> = added.iter().map(|(_, r)| in_leaves(r)).collect();
        let gone_leaves: Vec<Vec<Datum>> = gone.iter().map(|(_, r)| in_leaves(r)).collect();
        if !added.is_empty() {
            for (s, (_, leaf)) in leaves.iter().enumerate() {
                let ty = leaf.ty;
                let cp = &map.columns[s];
                let last = cp
                    .pages
                    .last()
                    .expect("a block's column holds a page")
                    .clone();
                // The tail's last page is written afresh with the new rows; a page of rows in the
                // order's order stays, and the tail begins after it.
                let in_tail = last.first_row >= map.sorted;
                let mut values = Values::new(ty);
                let held = if in_tail {
                    let dictionary = cp
                        .dictionary
                        .map(|d| self.reader.read_extent(d))
                        .transpose()?;
                    let bytes = self.reader.read_extent(last.at)?;
                    Some(decode_leaf(
                        &descs[s],
                        leaf,
                        dictionary.as_deref(),
                        &[bytes.as_slice()],
                        last.rows as usize,
                    )?)
                } else {
                    None
                };
                if let Some((r, index)) = leaf.nested {
                    // A leaf of a composed column, or of a path's, a polygon's or a snapshot's
                    // tree: the rows held, then the new rows striped onto it.
                    let mut new = match r.def() {
                        crate::composed::Composed::Held(held) => {
                            let values: Vec<Datum> =
                                added_leaves.iter().map(|row| row[s].clone()).collect();
                            crate::composed::stripe_held(*held, &values)
                        }
                        _ => {
                            let whole: Vec<Option<std::sync::Arc<crate::composed::Compound>>> =
                                added_leaves
                                    .iter()
                                    .map(|row| match &row[s] {
                                        Datum::Compound(c) => Some(c.clone()),
                                        _ => None,
                                    })
                                    .collect();
                            crate::composed::stripe(r, &whole)
                        }
                    };
                    let new = new.swap_remove(index as usize);
                    let mut leaf_values = match held {
                        Some(Values::Nested(n)) => *n,
                        _ => crate::composed::Nested::empty(&new),
                    };
                    for row in 0..new.rows() {
                        leaf_values.push_from(&new, row);
                    }
                    values = Values::Nested(Box::new(leaf_values));
                } else {
                    if let Some(held) = held {
                        for i in 0..held.len() {
                            push(&mut values, &datum_typed(&held, i, ty));
                        }
                    }
                    for row in &added_leaves {
                        push(&mut values, &row[s]);
                    }
                }
                let base = if in_tail {
                    last.first_row
                } else {
                    last.first_row + last.rows
                } as usize;
                let mut fresh = Vec::new();
                // A value wider than the block's unit takes the page it needs, within the caps.
                for p in tail_pages(&descs[s], ty, &values, crate::cut::DATA_PAGE_PAGES)?.pages {
                    let row = base + p.first_row;
                    fresh.push(PageEntry {
                        at: w.place(&p.bytes)?,
                        first_row: row as u32,
                        rows: p.rows as u32,
                        first: if row < positions {
                            key_at(row)
                        } else {
                            added[row - positions].0.clone()
                        },
                    });
                }
                let pages = &mut map.columns[s].pages;
                if in_tail {
                    pages.pop();
                }
                pages.extend(fresh);
            }
        }
        // The page map and the entry as they stand now.
        let mut entry = entry.clone();
        // Each dead row with the turn it died at: a row this write leaves dead at its commit's, named
        // when it commits, one dead before at the turn its map kept.
        let deaths: HashMap<u32, u64> = map.dead.iter().copied().zip(map.died.iter().copied()).collect();
        let now: std::collections::HashSet<u32> = gone.iter().map(|(p, _)| *p as u32).collect();
        map.dead = dead.iter().copied().collect();
        map.own_chains.sort_unstable();
        map.died = map
            .dead
            .iter()
            .map(|p| match now.contains(p) {
                true => crate::directory::THIS_COMMIT,
                false => deaths.get(p).copied().unwrap_or(0),
            })
            .collect();
        if map.died.iter().all(|&d| d == 0) {
            map.died.clear();
        }
        // Where no row of the block held a value of a column, live or dead, its least and greatest
        // mean nothing yet.
        let valueless: Vec<bool> = entry
            .columns
            .iter()
            .map(|sum| sum.nulls == entry.rows && entry.dead == 0)
            .collect();
        entry.rows = entry.rows + added.len() as u32 - gone.len() as u32;
        entry.dead += gone.len() as u32;
        for (key, _) in &added {
            crate::directory::widened(&mut entry, key);
        }
        let mut tails = std::mem::take(&mut entry.tails);
        for s in 0..leaves.len() {
            let sum = &mut entry.columns[s];
            let mut first_value = valueless[s];
            for row in &added_leaves {
                if row[s] == Datum::Null {
                    sum.nulls += 1;
                } else if let Some(v) = row[s]
                    .wide()
                    .filter(|_| !head.bound_slots.contains(&(s as u32)))
                {
                    if first_value {
                        sum.min = v;
                        sum.max = v;
                        first_value = false;
                    } else {
                        sum.min = sum.min.min(v);
                        sum.max = sum.max.max(v);
                    }
                }
            }
            for values in &gone_leaves {
                if values[s] == Datum::Null {
                    sum.nulls -= 1;
                }
            }
            // A column keyed by its bytes widens its bounds, its first 8 bytes kept in its first leaf's,
            // by each row added.
            if let Some(k) = head.bound_slots.iter().position(|&x| x as usize == s) {
                let ci = order
                    .columns
                    .iter()
                    .position(|&c| order.leaf_slot(table, c) == Some(s))
                    .unwrap();
                let column = &table.columns[order.columns[ci]];
                let orderer = column.orderer()?;
                let mut first_value = valueless[s];
                for (_, row) in &added {
                    let key = match &row[ci] {
                        Datum::Compound(c) => Some(c.key.to_vec()),
                        Datum::Text(t) => Some(
                            crate::strings::column_key(column.ty, orderer, t.as_bytes())
                                .into_owned(),
                        ),
                        Datum::Bytes(b) => {
                            Some(crate::strings::column_key(column.ty, orderer, b).into_owned())
                        }
                        _ => None,
                    };
                    if let Some(v) = key {
                        if tails.len() <= k {
                            tails.resize(head.bound_slots.len(), Default::default());
                        }
                        if first_value {
                            tails[k] = crate::directory::bounds_of(sum, &v, &v);
                            first_value = false;
                        } else {
                            crate::directory::bounds_widened(sum, &mut tails[k], &v);
                        }
                    }
                }
            }
            let cp = &map.columns[s];
            sum.pages = (cp.dictionary.map_or(0, Extent::pages)
                + cp.pages.iter().map(|p| p.at.pages()).sum::<u64>())
                as u32;
            if let Some(mi) = head.month_slots.iter().position(|&x| x as usize == s) {
                // A month's count, or an infinite instant's at its end.
                let count = |d: &Datum, entry: &mut Entry, by: i64| {
                    if let Datum::Int(v) = d {
                        let n = match month_of(*v) {
                            Some(m) => &mut entry.months[mi][m as usize - 1],
                            None => &mut entry.ends[mi][(*v > 0) as usize],
                        };
                        *n = (*n as i64 + by) as u32;
                    }
                };
                for row in &added_leaves {
                    count(&row[s], &mut entry, 1);
                }
                for values in &gone_leaves {
                    count(&values[s], &mut entry, -1);
                }
            }
            if let Some(t) = head.text_slots.iter().position(|&x| x as usize == s) {
                let bytes = |d: &Datum| match d {
                    Datum::Text(x) => x.len() as u32,
                    Datum::Bytes(x) => x.len() as u32,
                    _ => 0,
                };
                for row in &added_leaves {
                    entry.bytes[t] += bytes(&row[s]);
                }
                for values in &gone_leaves {
                    entry.bytes[t] -= bytes(&values[s]);
                }
            }
        }
        // A spanned column's span widens to hold each row added; a row gone leaves it as it was.
        for (k, c) in crate::spans::columns(table, order).into_iter().enumerate() {
            let at = order.slot(c).unwrap();
            for (_, values) in &added {
                crate::spans::widen(&mut entry.spans[k], table.columns[c].ty, &values[at]);
            }
        }
        // A BRIN summary sums each row added; a row gone leaves it as it was.
        for (k, (level, kind)) in crate::brin::kept(table, order).into_iter().enumerate() {
            let at = order.slot(level.column()).unwrap();
            for (_, values) in &added {
                crate::brin::add_row(
                    &mut entry.summed[k],
                    table,
                    level,
                    kind,
                    &values[at],
                    entry.rows,
                )?;
            }
        }
        entry.tails = tails;
        entry.child = w.place(&map.encode())?;
        let kept: std::collections::HashSet<u64> = map
            .columns
            .iter()
            .flat_map(|c| c.dictionary.into_iter().chain(c.pages.iter().map(|p| p.at)))
            .map(|e| e.start)
            .collect();
        replaced(was.into_iter().filter(|e| !kept.contains(&e.start)));
        Ok((vec![entry], false))
    }

    /// Rows of an order written as new blocks, cut by the counts at each sublevel of the order's key.
    fn blocks_written(
        &self,
        w: &mut dyn Place,
        table: &Table,
        order: &Order,
        head: &Head,
        rows: &Rows,
    ) -> Result<Vec<Entry>> {
        let Laid {
            perm,
            keys,
            blocks,
            widths,
            ..
        } = laid_out(table, order, rows, Some(&head.level_text))?;
        let descs = leaf_descriptors(table, order)?;
        // Each block takes the unit of its own furthest-out place.
        let block_units: Vec<Vec<usize>> =
            crate::cut::largest_places(&keys, &blocks, order, table, &widths)
                .iter()
                .map(|m| {
                    (0..widths.0.len())
                        .map(|s| widths.unit(s, m[s], rows.len()))
                        .collect()
                })
                .collect();
        let month_slots: Vec<usize> = head.month_slots.iter().map(|&s| s as usize).collect();
        let text_slots: Vec<usize> = head.text_slots.iter().map(|&s| s as usize).collect();
        let mut entries = Vec::with_capacity(blocks.len());
        for (b, units) in blocks.iter().zip(&block_units) {
            let (entry, _, _) = write_block(
                w,
                table,
                order,
                rows,
                &perm,
                &keys,
                b,
                &descs,
                units,
                &month_slots,
                &text_slots,
                &[],
                &mut MapPages::new(false),
            )?;
            entries.push(entry);
        }
        Ok(entries)
    }

    /// The rows an empty order is given, as its first blocks, and the head they give the order: its
    /// units and its text levels' sublevels, as a snail written from them would hold. `made` gives
    /// each row's place among the statement's changes, where a statement brings them.
    pub(super) fn written_in_order(
        &self,
        w: &mut dyn Place,
        table: &Table,
        order: &Order,
        held: Vec<Vec<Datum>>,
        made: &[usize],
    ) -> Result<(Vec<Entry>, Head)> {
        let rows = held_rows(table, order, held.iter().map(Vec::as_slice));
        let laid = crate::write::laid_out_or_shared(table, order, &rows, None)?.map_err(|at| {
            SHARED_AT.with(|s| s.set(made.get(at).copied()));
            crate::write::key_shared_by(table, order, &rows, at)
        })?;
        let head = head_of(table, order, &laid, held.len());
        let mut written = self.blocks_written(w, table, order, &head, &rows)?;
        crate::directory::separate(&mut written, &head.level_text, None, None);
        Ok((written, head))
    }

    /// A table, an index or a table's order declared: the catalog read again with it, and each order
    /// it adds or changes empty, until rows come. A table that holds rows keeps its columns and
    /// orders as written.
    /// Refuses a domain's NOT NULL set, or a CHECK of its added valid or validated, that a value one
    /// of its columns holds, or a column of a domain over it, does not meet, as PostgreSQL's ALTER
    /// DOMAIN validates them: each table in turn, each row, each of its columns, in PostgreSQL's
    /// words. `catalog` is the catalog the DDL declares; the rows are the file's.
    fn domains_validated(&mut self, catalog: &Catalog) -> Result<()> {
        fn derives(domains: &[crate::catalog::Domain], name: &str, of: &str) -> bool {
            name == of
                || domains
                    .iter()
                    .find(|d| d.name == name)
                    .is_some_and(|d| derives(domains, &d.base, of))
        }
        for d in &catalog.domains {
            let was = self.catalog.domains.iter().find(|x| x.name == d.name);
            let not_null = d.not_null && !was.is_some_and(|w| w.not_null);
            let checks: Vec<&crate::catalog::DomainCheck> = d
                .checks
                .iter()
                .filter(|k| k.valid)
                .filter(|k| {
                    !was.is_some_and(|w| w.checks.iter().any(|x| x.name == k.name && x.valid))
                })
                .collect();
            if !not_null && checks.is_empty() {
                continue;
            }
            let held: Vec<(Table, Vec<usize>)> = self
                .catalog
                .tables
                .iter()
                .filter_map(|t| {
                    let cols: Vec<usize> = (0..t.columns.len())
                        .filter(|&c| {
                            t.columns[c]
                                .domain
                                .as_deref()
                                .is_some_and(|n| derives(&catalog.domains, n, &d.name))
                        })
                        .collect();
                    (!cols.is_empty()).then(|| (t.clone(), cols))
                })
                .collect();
            for (t, cols) in held {
                let names = cols
                    .iter()
                    .map(|&c| format!("\"{}\"", t.columns[c].name.replace('"', "\"\"")))
                    .collect::<Vec<_>>()
                    .join(", ");
                let (b, _) = self.answer(&format!("SELECT {names} FROM {}", crate::path::spelled(&t.name)), None)?;
                let bare = t.name.rsplit('.').next().unwrap_or(&t.name);
                for r in rows_of(&b)? {
                    for (k, &c) in cols.iter().enumerate() {
                        let col = &t.columns[c];
                        if not_null && r[k] == Datum::Null {
                            return Err(Error::new(format!(
                                "column \"{}\" of table \"{bare}\" contains null values",
                                col.name
                            )));
                        }
                        for check in &checks {
                            if !fill::check_holds(&check.check, col.ty, &r[k], &t)? {
                                return Err(Error::new(format!(
                                    "column \"{}\" of table \"{bare}\" contains values that \
                                     violate the new constraint",
                                    col.name
                                )));
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// A declaration: the catalog read again with the statement after its DDL, each order it makes
    /// or changes laid out, each a DROP takes out let go. Returns what PostgreSQL says of it.
    fn declare(&mut self, ddl: &str) -> Result<Vec<String>> {
        self.declare_after(ddl, &[])
    }

    /// A declaration, as `declare`, begun again after waiting for another writer's lock on each
    /// type or function of `waited` its new objects depend on: refused, as PostgreSQL refuses it
    /// once it holds the lock, where that writer's end took one out.
    fn declare_after(&mut self, ddl: &str, waited: &[crate::oids::Object]) -> Result<Vec<String>> {
        if self.begun.is_some() && crate::ddl::detaches_concurrently(ddl) {
            return Err(Error::coded(
                "25001",
                "ALTER TABLE ... DETACH CONCURRENTLY cannot run inside a transaction block",
            ));
        }
        // Its names are looked up, and its relations made, on the catalog as committed now: where
        // another writer's commit moved it past the catalog the transaction declares on, the
        // transaction's own statements are declared again on it first.
        self.snapshot_kept();
        let newest = self.reader.peek_root()?;
        let locks_held = self.session.table_locks.len();
        let from = self
            .declared
            .as_ref()
            .map_or(self.root.catalog_named(), |d| d.from);
        let own = self.declared.as_ref().map_or("", |d| d.own.as_str());
        let given = self.declared.as_ref().map_or(&[][..], |d| d.given.as_slice());
        if let Some(committed) = self.committed_ddl(&newest, from, own, given)? {
            self.lay_over(committed)?;
        }
        let stands = |o: &crate::oids::Object| self.catalog.oids.of(o).is_some();
        if !waited.iter().all(stands) {
            let what = match waited.iter().find(|o| !stands(o)) {
                Some(crate::oids::Object::Proc(..)) => "function",
                _ => "type",
            };
            return Err(Error::new(format!("referenced {what} was concurrently dropped")));
        }
        // The relations it changes are locked in PostgreSQL's modes; where it waited for another
        // writer's, it begins again on the catalog that writer's end leaves.
        if self.ddl_locked(ddl)? {
            return self.declare_after(ddl, waited);
        }
        // A table a cursor of the session still reads, or holding a foreign key's check deferred to
        // the commit, is refused here, as 18.6 refuses it once it holds the lock, before anything
        // else of the statement is read.
        self.named_unused(ddl)?;
        let from = newest.catalog_named();
        // A routine's custom settings spelled as the session first met them, those it meets here
        // met from now on; each SET … FROM CURRENT the session's value now.
        let view = self.settings_view();
        let current = |name: &str, _: &crate::ddl::Before| super::settings::current_shown(&view, name);
        let spelled = crate::ddl::settings_spelled(ddl, &mut self.session.met, Some(&current))?;
        let ddl = spelled.as_ref();
        // Joined to the kept text's last statement ended, as psql ends a file's last statement.
        let base = format!("{}\n", crate::ddl::ended(&self.catalog.ddl)?.trim_end());
        let on = self.session.settings.all().get("check_function_bodies").is_none_or(|v| v != "off");
        let (as_kept, before) = crate::ddl::kept_statement(ddl, on)?;
        let text = format!("{base}{as_kept}");
        let kept = Catalog::statements_in(&self.catalog.ddl)?;
        let its_place = kept + before;
        let (release, monetary) = (self.root.release, self.root.monetary.clone());
        let searched = self.root.text_search().to_string();
        let prepared = |catalog: &mut Catalog| -> Result<()> {
            catalog.with_release(release)?;
            catalog.with_monetary(&crate::file::monetary_of(catalog, &monetary))?;
            catalog.with_text_search(&searched)
        };
        // Each literal PostgreSQL keeps as its value where the statement is declared, kept so,
        // under the statement's zone and on its clock.
        let text = crate::deparse::fold::folded(&text, kept, kept, &prepared)?.into_owned();
        let stated = text
            .strip_prefix(base.as_str())
            .ok_or_else(|| Error::new("the catalog's text moved as its last statement was read"))?
            .to_string();
        // The statements before it keep the OIDs they were given; it goes on from them for now.
        let record = self.catalog.oids.departures();
        // What an ALTER of a routine met stands for the session, read or refused.
        let alters = crate::ddl::routine_alters();
        let _checked = crate::ddl::bodies_checked(on);
        let parsed = Catalog::parse_declared(&text, kept, &record);
        self.met_kept(alters.met());
        let (mut catalog, said) = match parsed {
            Ok(read) => read,
            Err(e) => {
                // A DROP refused under RESTRICT for what depends on it locks what its CASCADE
                // would take out, as 18.6 locks each dependent as its walk reaches it; where that
                // waited for another writer's, it begins again on the catalog that writer's end
                // leaves, and names every dependent standing then.
                if let Some(cascaded) = cascaded(&stated, &e) {
                    if let Ok((mut c, _)) = Catalog::parse_declared(&format!("{base}{cascaded}"), kept, &record) {
                        prepared(&mut c)?;
                        if self.depended_locked(&c)?.is_some() {
                            return self.declare_after(ddl, waited);
                        }
                    }
                }
                return Err(self.reached_holding_rows(e, &newest)?);
            }
        };
        prepared(&mut catalog)?;
        // The relations it reads are locked as PostgreSQL's parse analysis locks them; where it
        // waited for another writer's, it begins again on the catalog that writer's end leaves.
        if self.reads_locked(&catalog)? {
            return self.declare_after(ddl, waited);
        }
        // The types and functions it takes out, and those its new objects depend on, likewise.
        if let Some(read) = self.depended_locked(&catalog)? {
            let mut waited = waited.to_vec();
            waited.extend(read);
            return self.declare_after(ddl, &waited);
        }
        // The relations its walks reached past those it names, likewise.
        if self.reached_locked(&catalog, ddl)? {
            return self.declare_after(ddl, waited);
        }
        // A name another writer is making and has not committed is waited for; where its end
        // leaves the name standing, refused there, and else the declaration begins again on the
        // catalog its end leaves.
        if self.names_taken(&catalog, from)? {
            return self.declare_after(ddl, waited);
        }
        // A lock taken at once, let go by a commit since the catalog it declares on was read: it
        // begins again on the catalog that commit leaves, as 18.6 reads what changed once it holds
        // its locks.
        if self.session.table_locks.len() > locks_held
            && self.reader.peek_root()?.catalog_named() != from
        {
            return self.declare_after(ddl, waited);
        }
        // What it takes out, refused where a cursor still reads it or a check of it is pending, after
        // what its CASCADE said.
        self.dropped_unused(&catalog).map_err(|e| e.after(&noticed(&said)))?;
        self.referenced_unused(ddl).map_err(|e| e.after(&noticed(&said)))?;
        // The orders it renamed, each keeping its pages under its new name.
        let moved = orders_renamed(&self.catalog, &catalog);
        let was_named = |t: &str, o: &str| -> (String, String) {
            moved
                .iter()
                .find(|(_, to)| to.0 == t && to.1 == o)
                .map_or_else(|| (t.to_string(), o.to_string()), |(from, _)| from.clone())
        };
        let mut made: Vec<(String, String)> = Vec::new();
        let mut kept: Vec<(String, String)> = Vec::new();
        // The tables holding rows whose columns or orders it changes, under their new names, each
        // with the table as it stood and its rows as the statement reads them: laid out again.
        let mut relaid: Vec<(String, Table, Vec<Row>)> = Vec::new();
        // The column an ALTER COLUMN … TYPE retypes, by its table's key, with its USING: its table
        // is laid out again whatever the types.
        let retyped = crate::ddl::retyped(ddl)
            .and_then(|(n, c, u)| Some((catalog.relation_key(&n)?, c, u)));
        // The tables whose columns it changes, under their new names, each as it stood.
        let mut reshaped: Vec<(String, Table)> = Vec::new();
        for t in &catalog.tables {
            let old = self.catalog.tables.iter().find(|x| x.name == t.name).or_else(|| {
                let first = t.orders.first().map_or("", |o| o.name.as_str());
                self.catalog.table(&was_named(&t.name, first).0)
            });
            // A strand made new is a change to the table it is of.
            if let (None, Some(of)) = (old, &t.elements_of) {
                if let Some(source) = self.catalog.table(of) {
                    if self.holds_rows_now(source, &newest)?
                        && !relaid.iter().any(|(n, _, _)| n == of)
                    {
                        self.relaid_unread(source, &newest)?;
                        relaid.push((of.clone(), source.clone(), Vec::new()));
                    }
                }
            }
            // A column renamed changes no row: its number and type are what the rows are laid by.
            let columns_same = old.is_some_and(|o| {
                o.columns.len() == t.columns.len()
                    && o.dropped == t.dropped
                    && o.columns
                        .iter()
                        .zip(&t.columns)
                        .all(|(a, b)| a.ty == b.ty && a.not_null == b.not_null && !regenerated(a, b))
            }) && retyped.as_ref().is_none_or(|(k, _, _)| *k != t.name);
            if let (false, Some(o)) = (columns_same, old) {
                reshaped.push((t.name.clone(), o.clone()));
            }
            let mut changed = false;
            // A BRIN index's summaries are kept whatever its name and storage parameters.
            let summed = |b: &[crate::catalog::Brin]| -> Vec<_> {
                b.iter()
                    .map(|x| {
                        let mut y = x.clone();
                        y.name.clear();
                        y.options.clear();
                        y
                    })
                    .collect()
            };
            for o in &t.orders {
                let named = was_named(&t.name, &o.name).1;
                let was = old.and_then(|x| x.orders.iter().find(|y| y.name == named));
                let same = columns_same
                    && was.is_some_and(|w| {
                        w.levels == o.levels
                            && w.columns == o.columns
                            && w.unique == o.unique
                            && w.table_order == o.table_order
                            && (!o.table_order
                                || old.is_some_and(|x| summed(&x.brins) == summed(&t.brins)))
                    });
                if same {
                    kept.push((t.name.clone(), o.name.clone()));
                } else {
                    made.push((t.name.clone(), o.name.clone()));
                    changed = true;
                }
            }
            if let (true, Some(o)) = (changed, old) {
                if self.holds_rows_now(o, &newest)? && !relaid.iter().any(|(n, _, _)| *n == t.name)
                {
                    self.relaid_unread(o, &newest)?;
                    relaid.push((t.name.clone(), o.clone(), Vec::new()));
                }
            }
            // A CHECK added valid, or validated, is checked against the rows the table holds; on a
            // table laid out again, against its rows as they are laid.
            if relaid.iter().any(|(n, _, _)| *n == t.name) {
                continue;
            }
            if let Some(o) = old {
                for k in t.checks.iter().filter(|k| k.valid && k.enforced) {
                    if o.checks.iter().any(|x| x.name == k.name && x.valid) {
                        continue;
                    }
                    // A column added or dropped lays a table holding rows out again, so one not laid
                    // out holds none; its columns are read by their old names under their new.
                    if o.columns.len() != t.columns.len() {
                        continue;
                    }
                    let quoted = |n: &str| format!("\"{}\"", n.replace('"', "\"\""));
                    let columns = o
                        .columns
                        .iter()
                        .zip(&t.columns)
                        .map(|(a, b)| format!("{} AS {}", quoted(&a.name), quoted(&b.name)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let q = format!(
                        "WITH r AS (SELECT {columns} FROM {}) SELECT count(*) AS n FROM r WHERE ({}) IS FALSE",
                        t.name, super::image::written(&k.expr)
                    );
                    let (b, _) = self.answer(&q, None)?;
                    let n = b
                        .column(0)
                        .as_any()
                        .downcast_ref::<Int64Array>()
                        .map_or(0, |a| a.value(0));
                    if n > 0 {
                        return Err(Error::new(format!(
                            "check constraint \"{}\" of relation \"{}\" is violated by some row",
                            k.name,
                            t.name.rsplit('.').next().unwrap_or(&t.name)
                        )));
                    }
                }
            }
        }
        self.partitions_checked(&catalog)?;
        // A table whose change is a column an index keeps its expression in, added or taken out, is
        // laid along its blocks: its order and the strands it keeps stand, those it makes made.
        let mut along: Vec<String> = Vec::new();
        for (name, x, _) in &relaid {
            let Some(t) = catalog.table(name) else { continue };
            if self.lays_along(&catalog, x, t, &newest)? {
                for o in &t.orders {
                    let m = (t.name.clone(), o.name.clone());
                    if o.table_order || x.orders.iter().any(|y| y.name == o.name) {
                        made.retain(|k| *k != m);
                        kept.push(m);
                    }
                }
                along.push(name.clone());
            }
        }
        // Each table laid out again: its rows read; of one laid along, only where it makes a strand.
        // Those a transaction of one snapshot lays again for its commit, by its table.
        let mut committed: HashMap<String, Vec<Row>> = HashMap::new();
        for r in relaid.iter_mut() {
            let makes = catalog.table(&r.0).is_some_and(|t| {
                t.orders.iter().any(|o| !r.1.orders.iter().any(|y| y.name == o.name))
            });
            if along.contains(&r.0) && !makes {
                continue;
            }
            let rewrites = catalog
                .table(&r.0)
                .is_some_and(|t| rewritten(&catalog, &r.1, t, retyped.as_ref()));
            let (read, again) = self.relaid_rows(&r.1, &newest, along.contains(&r.0), rewrites)?;
            r.2 = read;
            if let Some(again) = again {
                committed.insert(r.0.clone(), again);
            }
        }
        // A composite's attributes changed: each value of it carried to its fields now, by their
        // attribute numbers, the table as it stood taking its columns' types now.
        if ddl.trim_start().get(..10).is_some_and(|h| h.eq_ignore_ascii_case("ALTER TYPE")) {
            let carried = attributes_carried(&self.catalog, &catalog);
            for (name, x, rows) in relaid.iter_mut() {
                let Some(t) = catalog.tables.iter().find(|t| t.name == *name) else {
                    continue;
                };
                let mut at = 0;
                for c in 0..x.columns.len() {
                    if x.columns[c].is_virtual() {
                        continue;
                    }
                    at += 1;
                    let was = x.columns[c].ty;
                    let Some(now) = t.numbered(x.number(c)).map(|i| t.columns[i].ty) else {
                        continue;
                    };
                    if was == now {
                        continue;
                    }
                    let again = committed.get_mut(name.as_str()).into_iter().flatten();
                    for r in rows.iter_mut().chain(again) {
                        if let Some(Datum::Compound(v)) = r.get(at - 1) {
                            let item = item_carried(&v.item, was, now, &carried);
                            r[at - 1] = Datum::Compound(std::sync::Arc::new(crate::composed::Compound::new(now, item)));
                        }
                    }
                    x.columns[c].ty = now;
                }
            }
        }
        // A table laid out again has every order made again, and every order of its strands.
        for t in &catalog.tables {
            let of = t.elements_of.as_deref().unwrap_or(&t.name);
            if relaid.iter().any(|(n, _, _)| n == of) && !along.iter().any(|a| a == of) {
                for o in &t.orders {
                    let m = (t.name.clone(), o.name.clone());
                    kept.retain(|k| *k != m);
                    if !made.contains(&m) {
                        made.push(m);
                    }
                }
            }
        }
        self.domains_validated(&catalog)?;
        // A foreign key added valid, or validated, on a table that holds rows is checked against
        // every row, as the catalog declared reads it; on a table laid out again, as its rows are
        // written.
        let mut validated: Vec<(usize, usize)> = Vec::new();
        for (ci, t) in catalog.tables.iter().enumerate() {
            let Some(o) = self.catalog.tables.iter().find(|x| x.name == t.name) else {
                continue;
            };
            if relaid.iter().any(|(n, _, _)| *n == t.name) {
                continue;
            }
            for (fi, k) in t.foreign_keys.iter().enumerate() {
                let was = o.foreign_keys.iter().any(|x| x.name == k.name && x.valid);
                if k.valid && k.enforced && !was && self.holds_rows(o)? {
                    validated.push((ci, fi));
                }
            }
        }
        if !validated.is_empty() {
            let before = std::mem::replace(&mut self.catalog, catalog.clone());
            let mut checked = Ok(true);
            for &(ci, fi) in &validated {
                checked = self.key_validated(ci, fi);
                if !matches!(checked, Ok(true)) {
                    break;
                }
            }
            self.catalog = before;
            if !checked? {
                return Ok(Vec::new());
            }
        }
        // Its objects take their OIDs from the counter every writer of the file shares: in a
        // transaction block at once, at the root's turn, as PostgreSQL's are never given back;
        // else at its commit. Where it takes others than the text went on to, it is read again
        // with them.
        let mut took = None;
        if self.begun.is_some() {
            if let Some(run) = catalog.oids.run_at(its_place) {
                let place = match self.declared.as_ref() {
                    Some(d) => Catalog::statements_in(&d.own)?,
                    None => 0,
                } + before;
                let on = catalog.oids.going_on_at(its_place - place);
                let first = self.at_oids_turn(run.n, from, on)?;
                if first != run.first {
                    let mut record = record;
                    record.push((its_place as u32, first));
                    (catalog, _) = Catalog::parse_declared(&text, its_place, &record)?;
                    prepared(&mut catalog)?;
                }
                took = Some(Took {
                    place,
                    first,
                    n: run.n,
                });
            }
        }
        // Where a table laid out again refuses its rows, the statement leaves all as it found it.
        let as_found = (!relaid.is_empty() || !reshaped.is_empty()).then(|| {
            (
                self.mark(),
                self.catalog.clone(),
                self.declared.clone(),
                self.handed.clone(),
            )
        });
        let mut stage = self.reader.stage();
        let mut orders: Vec<(String, String, Extent)> = self
            .root
            .orders
            .iter()
            .map(|(t, o, e)| match moved.iter().find(|(from, _)| from.0 == *t && from.1 == *o) {
                Some((_, (nt, no))) => (nt.clone(), no.clone(), *e),
                None => (t.clone(), o.clone(), *e),
            })
            .filter(|(t, o, _)| kept.contains(&(t.clone(), o.clone())))
            .collect();
        for (tn, on) in &made {
            let t = catalog.table(tn).expect("a table the catalog names");
            let o = t.orders.iter().find(|x| x.name == *on).unwrap();
            let top = stage.place(&encode_top(&empty_head(t, o), &[]))?;
            orders.push((tn.clone(), on.clone(), top));
        }
        self.root.catalog = stage.place(text.as_bytes())?;
        if let Some(cut) = self.root.cut.as_mut() {
            cut.catalog_at = None;
        }
        self.root.orders = orders;
        // A sequence made or restarted stands where its DDL leaves it, whatever the file kept: one
        // an ALTER SEQUENCE restarts at the value its DDL stood at before among them.
        let restarted = crate::ddl::restarted(ddl, &catalog);
        // A sequence renamed keeps where it stands under its new name.
        let renamed = crate::ddl::renamed_relation(ddl).and_then(|(n, to)| {
            let from = self.catalog.relation_key(&n)?;
            self.catalog.sequence(&from)?;
            let to = crate::path::key(crate::path::parts(&from).0, &to);
            catalog.sequence(&to).map(|_| (from, to))
        });
        let was = |n: &str| match &renamed {
            Some((from, to)) if to == n => from.clone(),
            _ => n.to_string(),
        };
        let resets: Vec<String> = catalog
            .sequences
            .iter()
            .filter(|s| {
                restarted.as_deref() == Some(s.name.as_str())
                    || self.catalog.sequence(&was(&s.name)).is_none_or(|o| {
                        (o.last_value, o.is_called) != (s.last_value, s.is_called)
                    })
            })
            .map(|s| s.name.clone())
            // A sequence dropped keeps no state either.
            .chain(
                self.catalog
                    .sequences
                    .iter()
                    .filter(|s| catalog.sequence(&s.name).is_none())
                    .filter(|s| renamed.as_ref().is_none_or(|(from, _)| *from != s.name))
                    .map(|s| s.name.clone()),
            )
            .collect();
        // One an ALTER SEQUENCE gives an option that sets its log_cnt to 0 stands where it stood.
        let relogged = crate::ddl::relogged(ddl, &catalog).and_then(|(key, by_as)| {
            let o = self.catalog.sequence(&key)?;
            (!by_as || o.max == o.ty.max() || o.min == o.ty.min()).then_some(key)
        });
        // One an ALTER SEQUENCE writes afresh without restarting it is held in the transaction
        // from where it stands, as a restarted one is, its values drawn since let go with it; and
        // any option lets go the values the session holds of it.
        let altered = crate::ddl::altered(ddl, &catalog);
        let afresh = match &altered {
            Some((n, true)) if !resets.contains(n) => {
                let stands = self.sequences_newest()?.get(n).copied();
                let o = self.catalog.sequence(n);
                stands
                    .or_else(|| o.map(|o| (o.last_value, o.is_called, 0)))
                    .map(|(v, c, l)| (n.clone(), v, c, l))
            }
            _ => None,
        };
        if let Some((n, _)) = &altered {
            self.handed.remove(n);
        }
        // The orders a DROP took out: of a table it dropped, or an index it took with it.
        let mut taken_out: Vec<(String, String)> = Vec::new();
        for t in &self.catalog.tables {
            for o in &t.orders {
                let stands = catalog
                    .table(&t.name)
                    .is_some_and(|x| x.orders.iter().any(|y| y.name == o.name));
                let renamed = moved.iter().any(|(from, _)| from.0 == t.name && from.1 == o.name);
                if !stands && !renamed {
                    taken_out.push((t.name.clone(), o.name.clone()));
                }
            }
        }
        // The relations it made, and those it dropped.
        let relations = |c: &Catalog| -> Vec<String> {
            c.tables
                .iter()
                .filter(|t| t.declared())
                .map(|t| t.name.clone())
                .chain(c.views.iter().map(|v| v.name.clone()))
                .chain(c.sequences.iter().map(|s| s.name.clone()))
                .collect()
        };
        let (before, after) = (relations(&self.catalog), relations(&catalog));
        // The schemas it made, and those it dropped.
        let schemas = |c: &Catalog| -> Vec<String> {
            c.oids
                .each()
                .filter_map(|(_, o)| match o {
                    crate::oids::Object::Namespace(n) => Some(n.clone()),
                    _ => None,
                })
                .collect()
        };
        let (had, has) = (schemas(&self.catalog), schemas(&catalog));
        // The types, domains and functions it made, and those it dropped.
        let objects = |c: &Catalog| -> Vec<crate::oids::Object> {
            use crate::oids::{full, Object as O};
            c.types
                .iter()
                .map(|t| O::Type(full(&t.name)))
                .chain(c.domains.iter().map(|d| O::Type(full(&d.name))))
                .chain(c.functions.iter().map(crate::pgcatalog::function_object))
                .collect()
        };
        let (had_objects, objects_now) = (objects(&self.catalog), objects(&catalog));
        catalog.missing = missing_carried(&self.catalog, &catalog);
        self.renumbered(&catalog);
        // The values the session holds of a sequence renamed are held under its new name.
        if let Some((from, to)) = &renamed {
            if let Some(held) = self.handed.remove(from) {
                self.handed.insert(to.clone(), held);
            }
        }
        self.sequences_redeclared(&catalog);
        self.catalog = catalog;
        let d = self.declared.get_or_insert(Declared {
            from,
            ddl: String::new(),
            own: String::new(),
            made: Vec::new(),
            resets: Vec::new(),
            restarted: Vec::new(),
            relogged: Vec::new(),
            taken_out: Vec::new(),
            relations: Vec::new(),
            schemas: Vec::new(),
            objects: Vec::new(),
            given: Vec::new(),
            moved: Vec::new(),
            relaid: Vec::new(),
            renamed_sequences: Vec::new(),
        });
        d.given.extend(took);
        for r in resets {
            d.restarted.retain(|s| s.0 != r);
            if !d.resets.contains(&r) {
                d.resets.push(r);
            }
        }
        if let Some(s) = afresh.filter(|s| !d.resets.contains(&s.0)) {
            d.resets.push(s.0.clone());
            d.restarted.push(s);
        }
        if let Some((from, to)) = renamed {
            for r in d.resets.iter_mut().chain(d.relogged.iter_mut()).filter(|r| **r == from) {
                *r = to.clone();
            }
            for s in d.restarted.iter_mut().filter(|s| s.0 == from) {
                s.0 = to.clone();
            }
            // One the root it began on holds is drawn there by the name the root holds it by.
            if !d.resets.contains(&to) {
                match d.renamed_sequences.iter_mut().find(|(_, now)| *now == from) {
                    Some(r) => r.1 = to,
                    None => d.renamed_sequences.push((from, to)),
                }
                d.renamed_sequences.retain(|(at, now)| at != now);
            }
        }
        if let Some(n) = relogged {
            match d.restarted.iter_mut().find(|s| s.0 == n) {
                Some(s) => s.3 = 0,
                None if d.resets.contains(&n) || d.relogged.contains(&n) => {}
                None => d.relogged.push(n),
            }
        }
        d.relations.retain(|r| after.contains(r));
        d.relations
            .extend(after.into_iter().filter(|r| !before.contains(r)));
        d.schemas.retain(|s| has.contains(s));
        d.schemas.extend(has.into_iter().filter(|s| !had.contains(s)));
        d.objects.retain(|o| objects_now.contains(o));
        d.objects.extend(objects_now.into_iter().filter(|o| !had_objects.contains(o)));
        d.from = from;
        d.ddl = text;
        d.own.push_str(&stated);
        // An order made and then taken out is made no more; one taken out and made again is made.
        d.made.retain(|m| !taken_out.contains(m));
        for t in taken_out {
            if !d.taken_out.contains(&t) {
                d.taken_out.push(t);
            }
        }
        for m in made {
            if !d.made.contains(&m) {
                d.made.push(m);
            }
        }
        // An order it renamed: under its new name where it made it, else carried from the name
        // the root it began on holds it by.
        for (from, to) in moved {
            if let Some(m) = d.made.iter_mut().find(|m| **m == from) {
                *m = to;
            } else if let Some(r) = d.moved.iter_mut().find(|(_, r)| *r == from) {
                r.1 = to;
            } else {
                d.moved.push((from, to));
            }
        }
        for (name, x, _) in &relaid {
            // Its orders and its strands' as the newest root names them.
            let strands: Vec<&String> = self
                .catalog
                .tables
                .iter()
                .filter(|s| s.elements_of.as_deref() == Some(name.as_str()))
                .map(|s| &s.name)
                .collect();
            let held: Vec<(String, String, Extent)> = newest
                .orders
                .iter()
                .filter(|(t, _, _)| *t == x.name || strands.contains(&t))
                .cloned()
                .collect();
            if !d.relaid.iter().any(|(n, _)| n == name) {
                d.relaid.push((name.clone(), held));
            }
        }
        // Each table laid out again: its rows written into the orders made again, each column it
        // adds given its missing value first.
        // A table's row type, which an index keeping its whole row casts to, and the functions over
        // it, as they stand now.
        let _rows = super::handed::rows_of(&self.catalog);
        let _functions = super::own::holding(&self.catalog);
        let laid = self.missing_made(&reshaped, retyped.as_ref()).and_then(|_| {
            relaid
                .into_iter()
                .try_for_each(|(name, x, rows)| match (along.contains(&name), committed.remove(&name)) {
                    (true, _) => self.lay_along(&name, &x, rows),
                    (false, Some(again)) => self.relay_twice(&name, &x, rows, again, retyped.as_ref()),
                    (false, None) => self.relay(&name, &x, rows, retyped.as_ref()),
                })
        });
        if let Err(e) = laid {
            let (mark, catalog, declared, handed) = as_found.expect("a state kept");
            self.back_to(&mark);
            self.catalog = catalog;
            self.declared = declared;
            self.handed = handed;
            return Err(e);
        }
        Ok(said)
    }

    /// Takes, alone and to the transaction's end, the byte of each key of the catalog's unique
    /// indexes that an object `catalog` makes takes, in the order PostgreSQL writes their rows,
    /// waiting where another writer making the same key holds it. Returns whether it waited:
    /// refused, in PostgreSQL's words for the index, where that writer's commit leaves the key
    /// standing on the catalog as committed, which moved past `from`.
    fn names_taken(&mut self, catalog: &Catalog, from: (Extent, u64)) -> Result<bool> {
        if self.writer.is_none() {
            return Ok(false);
        }
        for o in names_made(&self.catalog, catalog) {
            let Some(key) = crate::pgcatalog::name_key(catalog, &o) else {
                continue;
            };
            let b = lock::name_byte(key.index, &key.names);
            if self.locks.contains(&b) {
                continue;
            }
            if self.lock_byte(b, Waiting::Try)? {
                self.locks.insert(b);
                continue;
            }
            self.lock_byte_for(b, false, "a name another writer is making")?;
            self.locks.insert(b);
            let newest = self.reader.peek_root()?;
            if let Some(committed) = self.committed_ddl(&newest, from, "", &[])? {
                let standing = committed.oids.each().find_map(|(_, x)| {
                    crate::pgcatalog::name_key(&committed, x)
                        .filter(|k| k.index == key.index && k.names == key.names)
                });
                if let Some(k) = standing {
                    return Err(k.duplicate());
                }
            }
            return Ok(true);
        }
        Ok(false)
    }

    /// A statement of a transaction of one snapshot names as committed: where another writer's
    /// commit moved the catalog past the one it reads, the transaction is laid over the catalog as
    /// committed, its own statements declared on it, reading its snapshot's rows (`lay_over`); and
    /// its catalog tables' rows are made of its snapshot's objects and its own.
    pub(super) fn named_as_committed(&mut self) -> Result<()> {
        if self.begun.is_none() || !self.held {
            return Ok(());
        }
        let newest = self.reader.peek_root()?;
        let from = self
            .declared
            .as_ref()
            .map_or(self.root.catalog_named(), |d| d.from);
        let own = self.declared.as_ref().map_or(String::new(), |d| d.own.clone());
        let given = self.declared.as_ref().map_or(Vec::new(), |d| d.given.clone());
        let Some(committed) = self.committed_ddl(&newest, from, &own, &given)? else {
            self.seen = self.catalog_seen(&newest)?;
            return Ok(());
        };
        self.snapshot_kept();
        self.lay_over(committed)?;
        match self.declared.as_mut() {
            Some(d) => {
                d.from = newest.catalog_named();
                d.ddl = self.catalog.ddl.clone();
            }
            // Its root names the catalog it now reads, as committed.
            None => {
                self.root.catalog = newest.catalog;
                if let (Some(c), Some(n)) = (self.root.cut.as_mut(), newest.cut.as_ref()) {
                    c.catalog_at = n.catalog_at;
                }
            }
        }
        self.seen = self.catalog_seen(&newest)?;
        Ok(())
    }

    /// A statement whose round renews, alone or in a transaction at READ COMMITTED, names as
    /// committed: where another writer's commit moved the catalog past the one the snail read last,
    /// or the one a transaction that declared declared on, its round renews before the statement
    /// is read.
    fn renewed_where_declared_since(&mut self) -> Result<()> {
        if self.held {
            return Ok(());
        }
        let read = self
            .declared
            .as_ref()
            .map_or(self.root.catalog_named(), |d| d.from);
        if self.reader.peek_root()?.catalog_named() == read {
            return Ok(());
        }
        match self.begun.is_some() {
            true => self.renew_in_transaction()?,
            false => self.renew()?,
        };
        Ok(())
    }

    /// Keeps, once, the catalog of a transaction of one snapshot as its snapshot names it, before
    /// its own DDL or another's moves it.
    fn snapshot_kept(&mut self) {
        if self.held && self.snapshot_catalog.is_none() {
            self.snapshot_catalog = Some((self.catalog.clone(), self.root.catalog_named()));
        }
    }

    /// The catalog a transaction of one snapshot makes its catalog tables' rows from, where another
    /// writer's DDL moved the catalog since its snapshot: its snapshot's, where it declared nothing;
    /// else its own less what another made since, with what another dropped since. None where
    /// nothing moved it.
    fn catalog_seen(&self, newest: &Root) -> Result<Option<Catalog>> {
        let Some((snapshot, at)) = self.snapshot_catalog.as_ref() else {
            return Ok(None);
        };
        if newest.catalog_named() == *at {
            return Ok(None);
        }
        if self.declared.as_ref().is_none_or(|d| d.own.is_empty()) {
            return Ok(Some(snapshot.clone()));
        }
        let Some(committed) = self.committed_ddl(newest, *at, "", &[])? else {
            return Ok(None);
        };
        Ok(Some(crate::pgcatalog::seen(&self.catalog, &committed, snapshot)))
    }

    /// The transaction on `to`, the catalog as committed with its own statements declared on it:
    /// its root given an order for each `to` declares, its own staged and its snapshot's where the
    /// table stands as it read it, and empty, staged, where another writer made the table since, so
    /// that it reads none of their rows; a table another dropped since given none. Where another
    /// changed a table's columns or orders since, its snapshot's rows are read under the
    /// declaration they were written under and laid out, staged, as `to` declares the table
    /// (`read_through`); none where the change wrote its rows again. Refused where another's DDL
    /// since dropped or changed a table it wrote rows of, as its commit is.
    fn lay_over(&mut self, to: Catalog) -> Result<()> {
        self.wrote_stand(&to)?;
        let mut through: Vec<(usize, Table, Vec<Row>)> = Vec::new();
        for (ti, t) in to.tables.iter().enumerate() {
            let Some(xi) = self.catalog.tables.iter().position(|x| x.name == t.name) else {
                continue;
            };
            let x = &self.catalog.tables[xi];
            if x.same_shape(t) || !read_through(x, &self.catalog, t, &to) {
                continue;
            }
            let rows = self.rows_where(xi, &[], &[], false)?;
            if !rows.is_empty() {
                through.push((ti, x.clone(), carried_through(x, t, &rows)));
            }
        }
        let mut stage = self.reader.stage();
        let mut orders: Vec<(String, String, Extent)> = Vec::new();
        for t in &to.tables {
            let same = self.catalog.table(&t.name).is_some_and(|x| x.same_shape(t));
            for o in &t.orders {
                let held = self
                    .root
                    .orders
                    .iter()
                    .find(|(a, b, _)| *a == t.name && *b == o.name)
                    .filter(|_| same);
                match held {
                    Some(h) => orders.push(h.clone()),
                    None => {
                        let head = empty_head(t, o);
                        let top = stage.place(&encode_top(&head, &[]))?;
                        orders.push((t.name.clone(), o.name.clone(), top));
                    }
                }
            }
        }
        self.root.orders = orders;
        self.renumbered(&to);
        self.sequences_redeclared(&to);
        self.catalog = to;
        for (ti, x, mut rows) in through {
            let t = self.catalog.tables[ti].clone();
            // A column added since reads the missing value its ALTER made, kept beside it; else its
            // DEFAULT, made once, where one is given.
            let mut drawn = HashMap::new();
            for c in added_since(&x, &t) {
                let number = t.number(c) as u32;
                let kept = self.catalog.missing.iter().find(|(n, k, _)| *n == t.name && *k == number);
                let missing = match kept {
                    Some((_, _, v)) => crate::write::missing_value(&t, c, v)?,
                    None if t.columns[c].default.is_some() => self.default_of(&t, c, &mut drawn)?,
                    None => continue,
                };
                for r in rows.iter_mut() {
                    r[c] = missing.clone();
                }
            }
            let changes: Vec<Change> = rows.into_iter().map(Change::Insert).collect();
            for o in &t.orders {
                let held: Vec<Vec<Datum>> = self
                    .effects_on(&t, o, &changes)?
                    .into_iter()
                    .map(|e| e.values)
                    .collect();
                let (entries, head) = self.written_in_order(&mut stage, &t, o, held, &[])?;
                let (bytes, _) = build_from(head, entries, 1, &mut |b| stage.place(b))?;
                let top = stage.place(&bytes)?;
                if let Some(named) = self
                    .root
                    .orders
                    .iter_mut()
                    .find(|(a, b, _)| *a == t.name && *b == o.name)
                {
                    named.2 = top;
                }
            }
        }
        Ok(())
    }

    /// Refuses a catalog in which a table the transaction wrote rows of no longer stands as it
    /// wrote them: dropped since, or its columns or orders changed.
    fn wrote_stand(&self, to: &Catalog) -> Result<()> {
        let rebased: Vec<&str> = self
            .rebased
            .keys()
            .map(|&(ti, _)| self.catalog.tables[ti].name.as_str())
            .collect();
        for t in &self.catalog.tables {
            let wrote = self.own.get(&t.name).is_some_and(|o| o.changed())
                || rebased.contains(&t.name.as_str());
            if wrote && !to.table(&t.name).is_some_and(|x| x.same_shape(t)) {
                return Err(super::beside::concurrent_update());
            }
        }
        Ok(())
    }

    /// The transaction's own statements declared again on the catalog the newest root names, which
    /// another writer's commit moved past the one it declared on, as its commit writes them there:
    /// refused in the words of the first refused, and where a table it wrote rows of no longer
    /// stands as it wrote them.
    fn replayed_on(&mut self, root: &Root) -> Result<()> {
        let Some(d) = self.declared.as_ref() else {
            return Ok(());
        };
        let Some(catalog) = self.committed_ddl(root, d.from, &d.own, &d.given)? else {
            return Ok(());
        };
        let own: Vec<String> = d.made.iter().map(|(t, _)| t.clone()).collect();
        self.wrote_stand(&catalog)?;
        self.renumbered(&catalog);
        self.sequences_redeclared(&catalog);
        // The missing values of the tables it declared on are its own; the rest as committed.
        let mut catalog = catalog;
        catalog.missing.retain(|(t, _, _)| !own.contains(t));
        let kept = missing_carried(&self.catalog, &catalog);
        catalog.missing.extend(kept.into_iter().filter(|(t, _, _)| own.contains(t)));
        let d = self.declared.as_mut().expect("a transaction that declared");
        d.from = root.catalog_named();
        d.ddl = catalog.ddl.clone();
        self.catalog = catalog;
        Ok(())
    }

    /// The OIDs a commit that declared leaves its root, at the root's turn: each of its own
    /// statements that took none from the counter every writer of the file shares takes its own
    /// now, its statements read again where one takes others than the text went on to; the record
    /// of the statements whose OIDs depart from the text's order written where it changed; and the
    /// counter kept only where it is past where the text goes on.
    fn oids_at_commit(&mut self, root: &mut Root, w: &mut Writer, gone: &mut Vec<Extent>) -> Result<()> {
        let Some(d) = self.declared.as_ref() else {
            return Ok(());
        };
        let mine = Catalog::statements_in(&d.own)?;
        let committed = Catalog::statements_in(&self.catalog.ddl)? - mine;
        let mut given = d.given.clone();
        let mut next = match root.next_oid {
            0 => self.catalog.oids.going_on_at(committed),
            next => next,
        };
        let mut moved = false;
        for place in 0..mine {
            if given.iter().any(|t| t.place == place) {
                continue;
            }
            let Some(run) = self.catalog.oids.run_at(committed + place) else {
                continue;
            };
            moved |= run.first != next;
            given.push(Took {
                place,
                first: next,
                n: run.n,
            });
            next += run.n;
        }
        if moved {
            given.sort_by_key(|t| t.place);
            let catalog = self.own_on(root, &d.own, &given)?;
            self.sequences_redeclared(&catalog);
            self.catalog = catalog;
        }
        if let Some(d) = self.declared.as_mut() {
            d.given = given;
        }
        let record = self.catalog.oids.departures();
        if record != self.reader.oid_record(root)? {
            self.reader.put_oid_record(root, &record, w, gone)?;
        }
        let next = next.max(root.next_oid);
        root.next_oid = if next > self.catalog.oids.next() { next } else { 0 };
        Ok(())
    }

    /// What a statement of a transaction that declared reads on `root`, as its commit writes it
    /// there: its own statements declared again where another writer's commit moved the catalog
    /// since (`replayed_on`), the root's orders but those of a table its DDL made or changed and
    /// those a DROP of it took out, and each order it made empty, its own rows to come.
    fn declared_on(&mut self, root: &mut Root) -> Result<()> {
        let moved = self
            .declared
            .as_ref()
            .is_some_and(|d| root.catalog_named() != d.from);
        self.replayed_on(root)?;
        let d = self.declared.as_ref().expect("a transaction that declared");
        let mut stage = self.reader.stage();
        let touched: Vec<&String> = d.made.iter().map(|(t, _)| t).collect();
        let mut orders = Vec::new();
        for (t, o, e) in std::mem::take(&mut root.orders) {
            let (t, o) = d.moved_to(t, o);
            let made = d.made.contains(&(t.clone(), o.clone()));
            let declared = self
                .catalog
                .table(&t)
                .is_some_and(|x| x.orders.iter().any(|y| y.name == o));
            let taken_out = d.taken_out.contains(&(t.clone(), o.clone()));
            if !((touched.contains(&&t) && (made || !declared)) || taken_out) {
                orders.push((t, o, e));
            }
        }
        for (tn, on) in &d.made {
            if let Some(t) = self.catalog.table(tn) {
                if let Some(o) = t.orders.iter().find(|x| x.name == *on) {
                    let head = empty_head(t, o);
                    orders.push((tn.clone(), on.clone(), stage.place(&encode_top(&head, &[]))?));
                }
            }
        }
        root.orders = orders;
        // Its root names the catalog it declared, as a declaration stages it.
        root.catalog = match moved {
            true => stage.place(d.ddl.as_bytes())?,
            false => self.root.catalog,
        };
        if let Some(c) = root.cut.as_mut() {
            c.catalog_at = None;
        }
        Ok(())
    }

    /// What the statement or the transaction under way holds of each table by its place, and of
    /// each order and foreign key by its place in its table, moved to their places in the catalog
    /// `to` declares; what it held of one the declaration took out let go, its rows with it.
    fn renumbered(&mut self, to: &Catalog) {
        let from = &self.catalog;
        // An order renamed is found by its new name, and a strand table by its index's.
        let moved = orders_renamed(from, to);
        let now_named = |t: &str, o: &str| -> (String, String) {
            moved
                .iter()
                .find(|(was, _)| was.0 == t && was.1 == o)
                .map_or_else(|| (t.to_string(), o.to_string()), |(_, now)| now.clone())
        };
        let tables: Vec<Option<usize>> = from
            .tables
            .iter()
            .map(|t| {
                let first = t.orders.first().map_or("", |o| o.name.as_str());
                let name = now_named(&t.name, first).0;
                to.tables.iter().position(|x| x.name == name)
            })
            .collect();
        let orders: Vec<Vec<Option<usize>>> = from
            .tables
            .iter()
            .zip(&tables)
            .map(|(t, at)| {
                t.orders
                    .iter()
                    .map(|o| {
                        let name = now_named(&t.name, &o.name).1;
                        at.and_then(|i| to.tables[i].orders.iter().position(|y| y.name == name))
                    })
                    .collect()
            })
            .collect();
        let keys: Vec<Vec<Option<usize>>> = from
            .tables
            .iter()
            .zip(&tables)
            .map(|(t, at)| {
                t.foreign_keys
                    .iter()
                    .map(|k| {
                        at.and_then(|i| to.tables[i].foreign_keys.iter().position(|y| y.name == k.name))
                    })
                    .collect()
            })
            .collect();
        let unmoved = tables.iter().enumerate().all(|(i, t)| *t == Some(i))
            && orders.iter().all(|os| os.iter().enumerate().all(|(i, o)| *o == Some(i)))
            && keys.iter().all(|ks| ks.iter().enumerate().all(|(i, k)| *k == Some(i)));
        if unmoved {
            return;
        }
        let order = |(t, o): (usize, usize)| -> Option<(usize, usize)> {
            Some((tables.get(t).copied().flatten()?, orders.get(t)?.get(o).copied().flatten()?))
        };
        let key = |(t, k): (usize, usize)| -> Option<(usize, usize)> {
            Some((tables.get(t).copied().flatten()?, keys.get(t)?.get(k).copied().flatten()?))
        };
        let gone: Vec<String> = from
            .tables
            .iter()
            .zip(&tables)
            .filter(|(_, at)| at.is_none())
            .map(|(t, _)| t.name.clone())
            .collect();
        self.rebased = std::mem::take(&mut self.rebased)
            .into_iter()
            .filter_map(|(at, v)| Some((order(at)?, v)))
            .collect();
        self.unnamed = std::mem::take(&mut self.unnamed)
            .into_iter()
            .filter_map(|t| tables.get(t).copied().flatten())
            .collect();
        self.modes = std::mem::take(&mut self.modes)
            .into_iter()
            .filter_map(|(at, v)| Some((key(at)?, v)))
            .collect();
        self.touched = std::mem::take(&mut self.touched).renumbered(&key, &order);
        self.pending = std::mem::take(&mut self.pending).renumbered(&key, &order);
        self.own.retain(|t, _| !gone.contains(t));
    }

    /// What the session holds of a sequence a declaration took out or made again: the values its
    /// cache held, given up, as PostgreSQL's session gives up a dropped sequence's.
    fn sequences_redeclared(&mut self, to: &Catalog) {
        let oid = |c: &Catalog, name: &str| {
            c.oids
                .of(&crate::oids::Object::Class(crate::oids::full(name)))
        };
        let from = &self.catalog;
        self.handed.retain(|name, _| {
            from.sequence(name).is_none() || oid(from, name) == oid(to, name)
        });
    }

    /// Whether any order of a table holds a live row, as the round reads the file.
    fn holds_rows(&self, table: &Table) -> Result<bool> {
        self.orders_hold_rows(&self.root, &table.name)
    }

    /// A declaration's refusal, as the catalog gave it; where a drop reaches a column of a table
    /// that holds rows, refused as any change to such a table's columns is.
    fn reached_holding_rows(&self, e: Error, newest: &Root) -> Result<Error> {
        let Some(name) = crate::ddl::reached_table(&e) else {
            return Ok(e);
        };
        let table = self
            .catalog
            .tables
            .iter()
            .find(|t| crate::oids::full(&t.name) == name);
        match table {
            Some(t) if self.holds_rows_now(t, newest)? => Ok(Error::new(format!(
                "{}: it holds rows, so its columns and orders stay as written",
                t.name
            ))),
            _ => Ok(e),
        }
    }

    /// Whether any order of a table holds a live row, as the round reads the file or as `newest`
    /// names it: rows committed since the transaction's snapshot among them.
    fn holds_rows_now(&self, table: &Table, newest: &Root) -> Result<bool> {
        Ok(self.holds_rows(table)? || self.orders_hold_rows(newest, &table.name)?)
    }

    /// Whether another writer committed rows of a table the declaration lays out again since the
    /// statement read it, the declaration now holding its lock (`written_since`). Its rows are then
    /// read on the newest root, as 18.6 reads the rows of the writer it waited for; refused where
    /// a transaction reading each statement's own root wrote a block of the table, whose rows the
    /// newest root does not hold.
    fn relaid_unread(&self, table: &Table, newest: &Root) -> Result<bool> {
        let ti = self.catalog.tables.iter().position(|x| x.name == table.name);
        let wrote = ti.is_some_and(|ti| self.rebased.keys().any(|(a, _)| *a == ti));
        let since = self.written_since(table, newest)?;
        if since && wrote && !self.held {
            return Err(super::beside::concurrent_update());
        }
        Ok(since)
    }

    /// A table's live rows for the relay: as the statement reads them, or on the newest root where
    /// another writer committed rows of it since (`relaid_unread`). A transaction of one snapshot
    /// reads them as its snapshot does where the table is laid `along` its blocks, which it lays
    /// again on the newest root for its commit (`lay_along`). Laid out again whole, it reads the
    /// newest root's rows with its own changes in place where the declaration `rewrites` each row;
    /// else its snapshot's, the newest root's with its own changes given beside them for its
    /// commit (`relay_twice`).
    fn relaid_rows(
        &mut self,
        table: &Table,
        newest: &Root,
        along: bool,
        rewrites: bool,
    ) -> Result<(Vec<Row>, Option<Vec<Row>>)> {
        let since = self.relaid_unread(table, newest)?;
        let xi = self
            .catalog
            .tables
            .iter()
            .position(|x| x.name == table.name)
            .expect("a table laid out again stands");
        if since && !self.held {
            return Ok((self.on_newest(|s| s.rows_where(xi, &[], &[], false))?, None));
        }
        let read = self.rows_where(xi, &[], &[], false)?;
        if !since || along {
            return Ok((read, None));
        }
        let committed = self.newest_with_own(xi, &read)?;
        match rewrites {
            true => Ok((committed, None)),
            false => Ok((read, Some(committed))),
        }
    }

    /// Each column a declaration adds given its missing value, as 18.6's ATExecAddColumn makes it
    /// once: its DEFAULT where it is not volatile and the column is neither generated, an identity
    /// nor of a constrained domain. Where any column it adds is one 18.6 writes each row again for,
    /// or a column it retypes is written again (`ddl::rewrites`, or its USING), the table keeps
    /// none, as a rewrite clears them.
    fn missing_made(
        &mut self,
        reshaped: &[(String, Table)],
        retyped: Option<&(String, String, Option<String>)>,
    ) -> Result<()> {
        for (name, x) in reshaped {
            let Some(t) = self.catalog.table(name).cloned() else {
                continue;
            };
            if rewritten(&self.catalog, x, &t, retyped) {
                self.catalog.missing.retain(|(n, _, _)| n != name);
                continue;
            }
            for c in added_since(x, &t).into_iter().filter(|&c| t.columns[c].generated.is_none()) {
                let v = self.default_of(&t, c, &mut HashMap::new())?;
                if v == Datum::Null {
                    continue;
                }
                let bytes = crate::write::missing_bytes(&t, c, &v)?;
                self.catalog.missing.push((name.clone(), t.number(c) as u32, bytes));
            }
        }
        Ok(())
    }

    /// A table a declaration lays out again (`declare_after`): its rows as they stood under `x`,
    /// carried by number to the table as declared now, each column added given its DEFAULT, made
    /// once, or drawn for each row where 18.6 writes each row again (a volatile DEFAULT, a serial,
    /// an identity), its stored generations computed, and every check refused in ALTER TABLE's
    /// words; then written into the orders the declaration made again as the transaction's own
    /// rows, what it had written of the table among them. A column whose type changed takes each
    /// row's value as `fill::retyped` makes it, by the statement's USING where `retyped` gives one.
    fn relay(
        &mut self,
        name: &str,
        x: &Table,
        rows: Vec<Row>,
        retyped: Option<&(String, String, Option<String>)>,
    ) -> Result<()> {
        let ti = self
            .catalog
            .tables
            .iter()
            .position(|t| t.name == name)
            .expect("a table laid out again stands");
        let t = self.catalog.tables[ti].clone();
        let bare = t.name.rsplit('.').next().unwrap_or(&t.name).to_string();
        // Each row read holds the stored columns alone; a virtual one's place NULL.
        let rows: Vec<Row> = rows
            .into_iter()
            .map(|r| {
                let mut stored = r.into_iter();
                x.columns
                    .iter()
                    .map(|c| match c.is_virtual() {
                        true => Datum::Null,
                        false => stored.next().unwrap_or(Datum::Null),
                    })
                    .collect()
            })
            .collect();
        // Each column whose type changed, or that a USING makes again: its place now and as it
        // stood.
        let mut retypes: Vec<(usize, usize, Option<sqlparser::ast::Expr>)> = Vec::new();
        for (c, col) in t.columns.iter().enumerate() {
            // A column an index keeps is made again from its generation below, of its type now.
            if col.is_arrival() || col.is_virtual() || col.is_keyed() {
                continue;
            }
            let Some(from) = x.numbered(t.number(c)) else {
                continue;
            };
            let using = retyped
                .filter(|(k, n, _)| *k == t.name && *n == col.name)
                .and_then(|(_, _, u)| u.as_deref());
            if x.columns[from].ty == col.ty && using.is_none() {
                continue;
            }
            let using = match using {
                Some(u) => {
                    let dialect = sqlparser::dialect::PostgreSqlDialect {};
                    let tokens = sqlparser::tokenizer::Tokenizer::new(&dialect, u).tokenize()?;
                    Some(crate::ddl::expression(&tokens)?)
                }
                None => None,
            };
            retypes.push((c, from, using));
        }
        let was = match retypes.is_empty() {
            true => Vec::new(),
            false => rows.clone(),
        };
        let mut rows = carried_through(x, &t, &rows);
        // A table laid out along its arrival only now: its rows numbered in the order they stood.
        if let (Some(a), None) = (t.arrival(), x.arrival()) {
            for (n, r) in rows.iter_mut().enumerate() {
                r[a] = Datum::Int(n as i64 + 1);
            }
        }
        for (r, old) in rows.iter_mut().zip(&was) {
            for (c, from, using) in &retypes {
                r[*c] = fill::retyped(x, old, *from, using.as_ref(), &t.columns[*c])?;
            }
        }
        let added = added_since(x, &t);
        let each: Vec<bool> = (0..t.columns.len())
            .map(|c| {
                let col = &t.columns[c];
                col.identity.is_some()
                    || sequence_of(&self.catalog, col).is_some()
                    || volatile_default(col, t.release)
            })
            .collect();
        let each = |c: usize| each[c];
        // Each sequence's values drawn at once, never on the statement's tab: a declaration is not
        // run again over what its calls came to.
        let mut drawn: HashMap<String, std::collections::VecDeque<i64>> = HashMap::new();
        for &c in added.iter().filter(|&&c| t.columns[c].generated.is_none() && each(c)) {
            if let Some(s) = sequence_of(&self.catalog, &t.columns[c]) {
                let values = self.draw(&s, rows.len())?;
                drawn.entry(s).or_default().extend(values);
            }
        }
        for &c in &added {
            if t.columns[c].generated.is_some() {
                continue;
            }
            if each(c) {
                for r in rows.iter_mut() {
                    r[c] = self.default_of(&t, c, &mut drawn)?;
                }
            } else {
                let number = t.number(c) as u32;
                let kept = self.catalog.missing.iter().find(|(n, k, _)| *n == t.name && *k == number);
                let missing = match kept {
                    Some((_, _, bytes)) => crate::write::missing_value(&t, c, bytes)?,
                    None => self.default_of(&t, c, &mut drawn)?,
                };
                for r in rows.iter_mut() {
                    r[c] = missing.clone();
                }
            }
        }
        let altered = |e: Error| -> Error {
            let words = e.to_string();
            if let Some(rest) = words.strip_prefix("new row for relation ") {
                let k = rest
                    .split("violates check constraint \"")
                    .nth(1)
                    .and_then(|r| r.split('"').next());
                if let Some(k) = k {
                    return Error::coded(
                        "23514",
                        format!(
                            "check constraint \"{k}\" of relation \"{bare}\" is violated by some row"
                        ),
                    );
                }
            }
            if let Some(rest) = words.strip_prefix("null value in column \"") {
                if let Some(c) = rest.split('"').next() {
                    return Error::coded(
                        "23502",
                        format!("column \"{c}\" of relation \"{bare}\" contains null values"),
                    );
                }
            }
            e
        };
        for r in rows.iter_mut() {
            fill::generate(&t, r)?;
            fill::check_domains_reading(&self.catalog.domains, &t, r, Some(self)).map_err(altered)?;
            fill::check_reading(&t, r, Some(self)).map_err(altered)?;
        }
        // What the transaction had staged of the table and its strands is in the rows read.
        let strands: Vec<usize> = (0..self.catalog.tables.len())
            .filter(|&s| s == ti || self.catalog.tables[s].elements_of.as_deref() == Some(name))
            .collect();
        self.rebased.retain(|(s, _), _| !strands.contains(s));
        for s in &strands {
            let n = self.catalog.tables[*s].name.clone();
            self.own.remove(&n);
        }
        let changes: Vec<Change> = rows.into_iter().map(Change::Insert).collect();
        self.apply(ti, changes).map_err(created_unique)?;
        // Its keys and EXCLUDEs checked on the rows laid, inside the declaration.
        if self.exclusions_checked().map_err(created_unique)? {
            self.keys_at_statement_end().map_err(created_unique)?;
        }
        Ok(())
    }

    /// Whether any order of the table of that name holds a live row on `root`.
    fn orders_hold_rows(&self, root: &Root, table: &str) -> Result<bool> {
        for (t, _, top) in &root.orders {
            if t == table {
                let (_, entries) = decode_top(&self.reader.read_extent(*top)?)?;
                if entries.iter().any(|e| e.rows > 0) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

pub(super) fn entry_at<'a>(node: &'a Node, path: &[usize]) -> &'a Entry {
    match path {
        [i] => &node.entries[*i],
        [i, rest @ ..] => entry_at(&node.kids[i], rest),
        [] => unreachable!("a path names a block"),
    }
}

/// The first key of the block after the one a path names, where one follows: the entry beside the
/// path's on the lowest page that has one.
fn following<'a>(node: &'a Node, path: &[usize]) -> Option<&'a [KeyValue]> {
    let (&i, rest) = path.split_first()?;
    let here = node.entries.get(i + 1).map(|e| e.first.as_slice());
    match rest {
        [] => here,
        _ => following(&node.kids[&i], rest).or(here),
    }
}

/// Writes the directory pages under `node` that changed, from the blocks up: each block replaced by
/// the entries that stand for it now, and each page read on the way down written afresh, split where
/// it no longer fits a page. Leaves `node`'s own entries as they stand now; the pages written over
/// are added to `gone`.
pub(super) fn settle(
    node: &mut Node,
    path: &mut Vec<usize>,
    replaced: &BTreeMap<Vec<usize>, Vec<Entry>>,
    w: &mut dyn Place,
    gone: &mut Vec<Extent>,
    head: &Head,
) -> Result<()> {
    let kids: Vec<usize> = node.kids.keys().rev().copied().collect();
    for i in kids {
        let mut kid = node.kids.remove(&i).unwrap();
        path.push(i);
        settle(&mut kid, path, replaced, w, gone, head)?;
        path.pop();
        gone.push(kid.at);
        let mut parents = Vec::new();
        for page in pack(kid.entries)? {
            let at = w.place(&encode_page(&page))?;
            parents.push(Entry::over(&page, at, &head.bound_slots)?);
        }
        node.entries.splice(i..i + 1, parents);
    }
    if node.height == 1 {
        let here: Vec<(usize, &Vec<Entry>)> = replaced
            .iter()
            .filter(|(p, _)| p.len() == path.len() + 1 && p[..path.len()] == path[..])
            .map(|(p, e)| (p[path.len()], e))
            .collect();
        for (i, entries) in here.into_iter().rev() {
            node.entries.splice(i..i + 1, entries.iter().cloned());
        }
    }
    Ok(())
}

/// A DROP TYPE, DROP DOMAIN or DROP FUNCTION refused under RESTRICT for what depends on it, written
/// with CASCADE.
fn cascaded(stated: &str, e: &Error) -> Option<String> {
    if !e.to_string().contains("because other objects depend on it") {
        return None;
    }
    let s = stated.trim_end().trim_end_matches(';').trim_end();
    let upper = s.to_ascii_uppercase();
    let dropping = ["DROP TYPE", "DROP DOMAIN", "DROP FUNCTION"].iter().any(|w| upper.starts_with(w));
    if !dropping || upper.ends_with("CASCADE") {
        return None;
    }
    let s = match upper.ends_with(" RESTRICT") {
        true => s[..s.len() - "RESTRICT".len()].trim_end(),
        false => s,
    };
    Some(format!("{s} CASCADE;\n"))
}

/// What a declaration said, each a line as PostgreSQL's client prints its WARNING or NOTICE.
fn noticed(said: &[String]) -> Vec<String> {
    said.iter()
        .map(|n| match n.starts_with("WARNING:  ") {
            true => n.clone(),
            false => format!("NOTICE:  {n}"),
        })
        .collect()
}

/// Whether a check reads another relation: a subquery in it.
fn asks_a_question(condition: &sqlparser::ast::Expr) -> bool {
    let mut found = false;
    let _ = sqlparser::ast::visit_expressions(condition, |e| {
        use sqlparser::ast::Expr;
        found |= matches!(e, Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. });
        std::ops::ControlFlow::<()>::Continue(())
    });
    found
}
