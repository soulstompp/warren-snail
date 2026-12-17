//! A step's subqueries: a scalar subquery, EXISTS, and IN, ANY or ALL over a subquery, in its select
//! list, WHERE, HAVING, GROUP BY, ORDER BY or a join's ON. One that reads nothing of the query
//! around it is a step run once, the first time a row asks for it. One that reads that query is
//! answered for each set of values a row gives what it names, its tables read from the file once,
//! its FROM's rows kept where they read nothing of the query around it, and met with each row by the
//! =s of its WHERE that tie a column of its own to that query; where none ties them, every kept row
//! is read for each. An ON's are answered for each pair of rows its join meets.

use super::pipeline::{self, Casings, Computed, Frame, Key, Value};
use super::question::Question;
use super::relations::{self, Accrued, Asked, Col, Made, Outer, Reads, Steps};
use super::held::{Columns, KeyRows, KeySet};
use super::spill::{Rows, Run};
use super::typed::Types;
use super::Round;
use crate::catalog::{Catalog, ColumnType};
use crate::places::KeyValue;
use crate::{Error, Result};
use sqlparser::ast::{
    BinaryOperator, Expr, GroupByExpr, OrderByKind, Query, SelectItem, SetExpr, TableFactor,
};
use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

/// What a subquery's reads keep between the rows it is answered for: each question the question
/// path read, and each of its steps' FROM rows where they read nothing of the query around it.
#[derive(Default)]
pub(super) struct Kept {
    pub(super) rows: RefCell<HashMap<String, Rc<relations::Parted>>>,
    /// Each set of values the rows that may ask for it give what it names, where they are known
    /// before the first asks: its tables are kept to their keys.
    pub(super) around: RefCell<Option<super::held::Columns>>,
    around_held: RefCell<Option<crate::room::Holding>>,
    /// Each question's rows, kept in the round's room as they are read.
    places: RefCell<HashMap<String, Rows>>,
    /// Whether its answers may be made in the order of a hash of what ties it to the query around
    /// it: it is one step, answered for each set of values once.
    pub(super) in_order: std::cell::Cell<bool>,
    /// Whether a kept table found past the room asks for that: its rows of the keys that hash lowest
    /// are held, so the answers are made now, lowest first.
    pub(super) answers_now: std::cell::Cell<bool>,
    /// Where the statement's count of lifted relations stood when it was first made for a row, so
    /// that each row's making names its steps as the first's did.
    pub(super) lifted_from: std::cell::Cell<Option<usize>>,
}

/// The snail's tables read through what a subquery keeps: each question from the file once, then
/// as it was read.
pub(super) struct Cached<'a> {
    pub(super) reads: &'a dyn Reads,
    pub(super) kept: &'a Kept,
}

impl Reads for Cached<'_> {
    fn catalog(&self) -> &Catalog {
        self.reads.catalog()
    }

    fn catalog_rows(&self) -> &Catalog {
        self.reads.catalog_rows()
    }

    fn read_join(
        &self,
        q: &Question,
        each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<Round> {
        let key = format!("{q:?}");
        let found = self.kept.places.borrow().get(&key).cloned();
        if let Some(rows) = found {
            rows.each_chunk(each)?;
            return Ok(Round::default());
        }
        let run = Run::new();
        let round = self.reads.read_join(q, &mut |rows| {
            for r in &rows {
                run.push(r.clone())?;
            }
            each(rows)
        })?;
        run.seal()?;
        self.kept.places.borrow_mut().insert(key, Rows::one(run));
        Ok(round)
    }

    fn strand_wins(&self, q: &Question, strand: &str) -> Result<bool> {
        self.reads.strand_wins(q, strand)
    }

    fn read_each(
        &self,
        q: &Question,
        order: Option<&str>,
        kept: Option<&super::walk::KeySet>,
        most: &std::cell::Cell<Option<u64>>,
        stop: Option<&std::cell::Cell<bool>>,
        each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<Round> {
        if kept.is_some() || order.is_some() {
            return self.reads.read_each(q, order, kept, most, stop, each);
        }
        let key = format!("{q:?}");
        let found = self.kept.places.borrow().get(&key).cloned();
        if let Some(rows) = found {
            most.set(Some(rows.len() as u64));
            rows.each_chunk(each)?;
            return Ok(Round::default());
        }
        // Kept for every set of values that asks, it is read whole whatever one of them stops.
        let run = Run::new();
        let round = self.reads.read_each(q, None, None, most, None, &mut |rows| {
            let mut copy = Vec::with_capacity(rows.len());
            for r in &rows {
                copy.push(r.clone());
            }
            copy.into_iter().try_for_each(|r| run.push(r))?;
            each(rows)
        })?;
        run.seal()?;
        self.kept.places.borrow_mut().insert(key, Rows::one(run));
        Ok(round)
    }

    fn snails(&self) -> usize {
        self.reads.snails()
    }

    fn snail(&self) -> Option<&super::Snail> {
        self.reads.snail()
    }

    fn holds_rows(&self) -> bool {
        self.reads.holds_rows()
    }

    fn summed(&self, table: usize) -> Result<Option<relations::Summed>> {
        self.reads.summed(table)
    }

    fn runs_of(
        &self,
        table: usize,
        order: usize,
        width: u64,
        most: u64,
    ) -> Result<Option<Vec<Vec<KeyValue>>>> {
        self.reads.runs_of(table, order, width, most)
    }

    fn rows_left(&self, q: &Question) -> Result<Option<u64>> {
        self.reads.rows_left(q)
    }
}

/// What a subquery's place asks of its rows.
enum Asks<'q> {
    /// A scalar subquery: its one row's one value, NULL where it returns none.
    Scalar,
    /// ARRAY of a subquery: its rows' one value each, an array of them, empty where it returns none.
    Array,
    Exists {
        negated: bool,
    },
    /// `x op ANY (…)`, IN as `= ANY (…)`, and `x op ALL (…)`; NOT IN is `NOT (x = ANY (…))`.
    Compared {
        left: &'q Expr,
        op: BinaryOperator,
        any: bool,
        negated: bool,
    },
    /// A row compared by `op` with the subquery's one row, NULL where it returns none.
    Row {
        left: &'q Expr,
        op: BinaryOperator,
    },
}

/// The rows a subquery returned: those its place reads, held; past the room, in a place of their own,
/// read a chunk at a time by each row that asks; and the keys of its one column, where an = compares
/// by them and they fit the room.
struct Returned {
    rows: Vec<Vec<Value>>,
    past: Option<Rows>,
    keys: OnceCell<Option<(KeySet, bool, crate::room::Holding)>>,
    /// What they hold in the round's room.
    _held: crate::room::Holding,
}

impl Returned {
    fn of(asks: &Asks, m: Made) -> Result<Rc<Returned>> {
        let rows = m.into_rows()?;
        let most = match asks {
            Asks::Exists { .. } => Some(1),
            Asks::Scalar | Asks::Row { .. } => Some(2),
            Asks::Array => None,
            Asks::Compared { .. } => None,
        };
        let (held, past) = match most {
            Some(n) => (rows.first(n)?, None),
            None if rows.held_whole() => (rows.all()?, None),
            None => (Vec::new(), Some(rows)),
        };
        Ok(Rc::new(Returned {
            _held: crate::room::holding(super::spill::rows_width(&held)),
            rows: held,
            past,
            keys: OnceCell::new(),
        }))
    }

    fn of_rows(rows: Vec<Vec<Value>>) -> Rc<Returned> {
        Rc::new(Returned {
            _held: crate::room::holding(super::spill::rows_width(&rows)),
            rows,
            past: None,
            keys: OnceCell::new(),
        })
    }

    fn is_empty(&self) -> bool {
        self.rows.is_empty() && self.past.is_none()
    }

    /// The keys of its first `width` columns, and whether a NULL lies among them; none where they do
    /// not fit the room.
    fn keys(&self, width: usize) -> Option<(&KeySet, bool)> {
        let built = self.keys.get_or_init(|| {
            let mut held = crate::room::holding(0);
            let mut keys = KeySet::default();
            let mut nulls = false;
            let mut add = |c: &[Vec<Value>]| -> bool {
                for r in c {
                    match r[..width].iter().any(Value::is_null) {
                        true => nulls = true,
                        false => {
                            if keys.ask(&keys_of(&r[..width])).is_some() {
                                continue;
                            }
                            if !held.fits(keys.width()) {
                                return false;
                            }
                            keys.hold();
                        }
                    }
                }
                true
            };
            let fits = match &self.past {
                None => {
                    // Held already: its keys are counted beside its rows.
                    add(&self.rows)
                }
                Some(rows) => {
                    let mut fits = true;
                    let read = rows.each_chunk(&mut |c| {
                        fits = fits && add(&c);
                        Ok(())
                    });
                    fits && read.is_ok()
                }
            };
            fits.then_some((keys, nulls, held))
        });
        built.as_ref().map(|(k, n, _)| (k, *n))
    }

    /// `one` read on its rows, chunk by chunk past the room: as `any` or all of its rows comparing so
    /// would be.
    fn compared(
        &self,
        any: bool,
        one: &mut dyn FnMut(&[Vec<Value>]) -> Result<Value>,
    ) -> Result<Value> {
        let Some(rows) = &self.past else {
            return one(&self.rows);
        };
        let mut unknown = false;
        let mut decided = None;
        rows.each_chunk(&mut |c| {
            if decided.is_none() {
                match one(&c)? {
                    Value::Bool(b) if b == any => decided = Some(b),
                    Value::Bool(_) => {}
                    _ => unknown = true,
                }
            }
            Ok(())
        })?;
        Ok(match decided {
            Some(b) => Value::Bool(b),
            None if unknown => Value::Null,
            None => Value::Bool(!any),
        })
    }
}

/// Answers past the room, a subquery's for each set of values, where its kept table's rows are
/// gone by the time a row asks: written once, and read back for each row that asks.
#[derive(Default)]
struct Answers {
    run: Option<Run>,
    at: HashMap<String, (u64, u32)>,
    _held: Option<crate::room::Holding>,
}

/// A subquery's last step read off its text once a round and, where it is an EXISTS read as the
/// join it is, how it meets the query around it and what it met.
struct Readied<'a> {
    ready: Box<relations::Ready<'a>>,
    joined: Option<relations::Joined<'a>>,
    met: RefCell<Option<Met>>,
}

/// An EXISTS read as the join it is, made once a round: the values its subquery's rows give its
/// ties, by their keys, held in the round's room, each with its rows where a pair is met by more.
/// Where they pass the room before any row asks, the truth of each row of the step found ahead,
/// both sides cut on their keys' hash, by its place among them; those of the rows being read held
/// by their keys.
#[derive(Default)]
struct Met {
    keys: KeySet,
    rows: KeyRows,
    pairs: Columns,
    held: Option<crate::room::Holding>,
    /// Whether they passed the room: a row whose truth is not held is answered as a subquery's.
    past: bool,
    ahead: Option<(Vec<u64>, crate::room::Holding)>,
    reading: super::hash::WordMap<Vec<Key>, bool>,
}

/// An EXISTS whose rows passed the room before any row asked: the rows it held, its parts, the
/// parts of the step's rows asking beside them, and each row's truth found so far.
struct Ahead<'a> {
    places: &'a [usize],
    readied: Rc<Readied<'a>>,
    met: Met,
    theirs: super::spill::Parts,
    asking: super::spill::Parts,
    bits: Vec<u64>,
    bits_held: crate::room::Holding,
}

/// An EXISTS read as the join it is whose subquery's keys, read before any row asks, passed the
/// room: its plan, and its subquery read off its text, the keys the room had room for held.
pub(super) struct Past<'a, 'q> {
    plan: &'a Plan<'q>,
    readied: Rc<Readied<'a>>,
}

/// How many times a part of an EXISTS's rows past the room is cut again before it is held whole, as
/// a join's batch is.
const CUTS: u32 = 8;

/// How many parts an EXISTS's rows past the room are cut into where how many there are is not
/// known.
const PARTS_UNKNOWN: u64 = 16;

impl Met {
    /// The bytes a row of the subquery's more adds held.
    fn width(&self, key: &[Key], row: &[Value], by_pairs: bool) -> u64 {
        match by_pairs {
            true => self.rows.width_of(key) + self.pairs.width_of(row),
            false => self.keys.width_of(key),
        }
    }

    /// A row of the subquery's more, by the values it gives its ties.
    fn hold(&mut self, key: Vec<Key>, row: Vec<Value>, by_pairs: bool) {
        match by_pairs {
            true => {
                self.rows.push(&key, self.pairs.len() as u32);
                self.pairs.push(row);
            }
            false => {
                self.keys.insert(&key);
            }
        }
    }

    /// Whether a row it holds meets the values a row asking gives, by the keys of its ties and by
    /// `pair` where a pair is met by more.
    fn meets(
        &self,
        key: &[Key],
        by_pairs: bool,
        pair: &mut dyn FnMut(&[Value]) -> Result<bool>,
    ) -> Result<bool> {
        if !by_pairs {
            return Ok(self.keys.contains(key));
        }
        for i in self.rows.rows(key) {
            if pair(&self.pairs.row(i as usize))? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// The keys of values.
fn keys_of(values: &[Value]) -> Vec<Key> {
    values.iter().map(pipeline::key).collect()
}

/// The keys of values as they are held.
fn held_of(values: &[Value]) -> Vec<Key> {
    values.iter().map(pipeline::held_key).collect()
}

/// What a row asking an EXISTS read as a join is told its truth by while it is read: the keys of
/// its ties' values, and of every value it gives as it is held where a pair is met by more.
fn reading_key(tie: &[Key], values: &[Value], by_pairs: bool) -> Vec<Key> {
    let mut k = tie.to_vec();
    if by_pairs {
        k.extend(values.iter().map(pipeline::held_key));
    }
    k
}

/// The value at a place of a step's columns of one of its FROM's rows, those of the query around it
/// after them.
fn value_at(row: &[Value], at: usize, around: &[Value]) -> Value {
    match row.get(at) {
        Some(v) => v.clone(),
        None => around.get(at - row.len()).cloned().unwrap_or(Value::Null),
    }
}

/// A subquery of a step, as its place asks it.
struct Plan<'q> {
    /// Its query as written, or with each aggregate of the query around it it calls read as a column
    /// that query hands it.
    query: std::borrow::Cow<'q, Query>,
    /// Those aggregates, by their places in the query around it, which computes them on each of its
    /// groups; and the columns they are handed as, in their order.
    lifted: Vec<*const Expr>,
    lifted_columns: Vec<Col>,
    asks: Asks<'q>,
    /// The type of its first column.
    first: Option<ColumnType>,
    /// The domain its first column is of, where it is a scalar subquery or ARRAY of one, its
    /// column of a domain.
    domain: Option<String>,
    /// Where it stands, a scalar subquery whose domain is kept while it stands.
    held: Option<*const Expr>,
    /// The types of its columns.
    types: Vec<Option<ColumnType>>,
    /// Where it reads the query around it: the places of that query's columns its words name.
    around: Option<Vec<usize>>,
    /// Of those, the ones it cannot be read without, where it is read on each group or stands in a
    /// FULL JOIN's ON.
    reads_around: Vec<usize>,
    /// What it returned: once, where it reads nothing of the query around it; else for each set of
    /// values of what it names.
    once: RefCell<Option<Rc<Returned>>>,
    by_values: RefCell<HashMap<String, Rc<Returned>>>,
    /// Those past the room, and each refused for a set of values, said when a row asks.
    written: RefCell<Answers>,
    refused: RefCell<HashMap<String, String>>,
    kept: Kept,
    /// Its statement read once a round, where it is one SELECT after steps reading nothing of the
    /// query around it; and the columns of that query as it reads them.
    read: OnceCell<Option<relations::Once>>,
    around_columns: OnceCell<Vec<Col>>,
    /// Whether, as a LIMIT's or an OFFSET's, it reads a column of the step's own FROM.
    reads_own: bool,
    /// Whether it may be read as the join it is: an EXISTS reading the query around it, one SELECT
    /// handed no aggregate of that query.
    joinable: bool,
    /// Whether it is made for each row that asks it, as its place reads it: it reads the query
    /// around it and calls what may be volatile, or, a scalar one, reads a sequence as a relation.
    each_row: bool,
    /// Whether its query is one SELECT reading no relation, 18.6's Result alone.
    bare: bool,
    /// Where an IN or an EXISTS's query restricts its one table by an `=` with a value reading no
    /// column, the places of the step's columns it meets by `=`.
    meets: Option<Vec<usize>>,
    /// Whether an IN's rows, as the directories bound those its one table's conditions leave, fit
    /// the hash memory.
    hash_fits: bool,
    /// Whether its own conditions shut every row it could give, whatever the row around it holds
    /// (`shut_alone`): 18.6 plans it as a Result its one-time filter shuts, priced at nothing.
    shut: bool,
    /// Whether it stands as a conjunct of the step's WHERE, or of the ON it is read in, which each
    /// row the step reads that far asks; any other, under an OR, a CASE or in a select list, is
    /// read at the first row that asks it.
    conjoined: bool,
}

/// A step's subqueries, by their places in its query.
#[derive(Default)]
pub(super) struct Plans<'q> {
    plans: HashMap<*const Expr, Plan<'q>>,
    around: Vec<usize>,
    /// Those read first as the joins they are: each meets a unique key of the step's one table.
    led: std::collections::HashSet<*const Expr>,
}

impl<'q> Plans<'q> {
    pub(super) fn is_empty(&self) -> bool {
        self.plans.is_empty()
    }

    /// Each subquery a step's query holds outside any other, read over tables holding no rows before
    /// any row, as PostgreSQL's parser reads it: refused where it returns columns its place does not
    /// take, and read as reading the query around it where it names a column only that query has.
    /// With the type each scalar subquery takes.
    pub(super) fn of(
        asked: Asked,
        q: &'q Query,
        columns: &[Col],
        made: &Steps,
        casings: &Casings,
    ) -> Result<(Plans<'q>, Types)> {
        // Those read on each group where the step groups, and those read before it groups, each
        // with the clause it stands in where an aggregate of the step's may not: WHERE, GROUP BY.
        let mut after = Vec::new();
        let mut before = Vec::new();
        let mut clauses: Vec<Option<&'static str>> = Vec::new();
        if let SetExpr::Select(s) = q.body.as_ref() {
            for item in &s.projection {
                if let SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } = item
                {
                    on_groups(e, &mut after, &mut before);
                }
            }
            if let Some(e) = &s.having {
                on_groups(e, &mut after, &mut before);
            }
            clauses.resize(before.len(), None);
            if let Some(e) = &s.selection {
                pipeline::subqueries_in(e, &mut before);
            }
            clauses.resize(before.len(), Some("WHERE"));
            if let GroupByExpr::Expressions(g, _) = &s.group_by {
                for e in g {
                    pipeline::subqueries_in(e, &mut before);
                }
            }
            clauses.resize(before.len(), Some("GROUP BY"));
            // A window's run condition the query around gives it (`pushed::run_of`).
            if let Some(e) = &s.qualify {
                pipeline::subqueries_in(e, &mut before);
            }
            clauses.resize(before.len(), None);
        }
        if let Some(OrderByKind::Expressions(os)) = q.order_by.as_ref().map(|o| &o.kind) {
            for o in os {
                on_groups(&o.expr, &mut after, &mut before);
            }
        }
        clauses.resize(before.len(), None);
        // Those of its LIMIT and OFFSET, made once before its first row is handed on.
        for (e, clause) in counts(q) {
            pipeline::subqueries_in(e, &mut before);
            clauses.resize(before.len(), Some(clause));
        }
        let mut plans = Plans::default();
        let mut seeded = Types::default();
        // The conjuncts of its WHERE, which every row it reads that far asks.
        let mut conjoined = Vec::new();
        if let SetExpr::Select(s) = q.body.as_ref() {
            if let Some(w) = &s.selection {
                relations::conjuncts(w, &mut conjoined);
            }
        }
        let found = after
            .into_iter()
            .map(|e| (e, true, None))
            .chain(before.into_iter().zip(clauses).map(|(e, c)| (e, false, c)));
        for (e, grouped, clause) in found {
            let mut plan = Plan::of(asked, e, columns, made, casings, grouped, clause, None)?;
            plan.conjoined = conjoined.iter().any(|c| std::ptr::eq(*c, e));
            if let Some(t) = plan.typed() {
                seeded.insert(e as *const Expr, t);
            }
            plans.around.extend(plan.reads_around.iter().copied());
            plans.plans.insert(e as *const Expr, plan);
        }
        Ok((plans, seeded))
    }

    /// Each subquery a join's ON holds outside any other, read as a WHERE's are, over `columns`: the
    /// join's two sides', then the query's around the step. Its refusals name the ON, and the
    /// relations `unseen` of the FROM it cannot reference. Where `sided`, each is read again with one
    /// column hidden at a time, so the columns it cannot be read without are known.
    pub(super) fn of_on(
        asked: Asked,
        on: &'q Expr,
        columns: &[Col],
        made: &Steps,
        casings: &Casings,
        sided: bool,
        unseen: &[String],
    ) -> Result<(Plans<'q>, Types)> {
        let mut found = Vec::new();
        pipeline::subqueries_in(on, &mut found);
        let mut plans = Plans::default();
        let mut seeded = Types::default();
        let mut conjoined = Vec::new();
        relations::conjuncts(on, &mut conjoined);
        for e in found {
            let mut plan = Plan::of(
                asked,
                e,
                columns,
                made,
                casings,
                sided,
                Some("JOIN conditions"),
                Some(unseen),
            )?;
            plan.conjoined = conjoined.iter().any(|c| std::ptr::eq(*c, e));
            if let Some(t) = plan.typed() {
                seeded.insert(e as *const Expr, t);
            }
            plans.plans.insert(e as *const Expr, plan);
        }
        Ok((plans, seeded))
    }

    /// Each subquery a VALUES list's values hold outside any other, read over no columns.
    pub(super) fn of_values(
        asked: Asked,
        rows: &[&'q Vec<Expr>],
        made: &Steps,
        casings: &Casings,
    ) -> Result<(Plans<'q>, Types)> {
        let exprs: Vec<&'q Expr> = rows.iter().flat_map(|r| r.iter()).collect();
        Plans::of_exprs(asked, &exprs, &[], made, casings)
    }

    /// Those of expressions read over `columns`, a FROM call's arguments.
    pub(super) fn of_exprs(
        asked: Asked,
        exprs: &[&'q Expr],
        columns: &[Col],
        made: &Steps,
        casings: &Casings,
    ) -> Result<(Plans<'q>, Types)> {
        let mut found = Vec::new();
        for &e in exprs {
            pipeline::subqueries_in(e, &mut found);
        }
        let mut plans = Plans::default();
        let mut seeded = Types::default();
        for e in found {
            let plan = Plan::of(asked, e, columns, made, casings, false, None, None)?;
            if let Some(t) = plan.typed() {
                seeded.insert(e as *const Expr, t);
            }
            plans.plans.insert(e as *const Expr, plan);
        }
        Ok((plans, seeded))
    }

    /// Whether every one reading the query around it, one at least, is made for each row that
    /// asks it, none holding what the rows asking give.
    pub(super) fn each_row(&self) -> bool {
        let mut around = self
            .plans
            .values()
            .filter(|p| p.around.is_some())
            .peekable();
        around.peek().is_some() && around.all(|p| p.each_row)
    }

    /// The columns of the step its subqueries read on each group, where it groups.
    pub(super) fn around(&self) -> &[usize] {
        &self.around
    }

    /// Whether a subquery is read once, reading nothing of the query around it.
    pub(super) fn read_once(&self, e: &Expr) -> bool {
        self.plans
            .get(&(e as *const Expr))
            .is_some_and(|p| p.around.is_none())
    }

    /// Whether a subquery's own conditions shut every row it could give (`shut_alone`).
    pub(super) fn shut(&self, e: &Expr) -> bool {
        self.plans.get(&(e as *const Expr)).is_some_and(|p| p.shut)
    }

    /// Whether a condition is an EXISTS read as the join it is.
    pub(super) fn semi_join(&self, e: &Expr) -> bool {
        matches!(e, Expr::Exists { negated: false, .. })
            && self
                .plans
                .get(&(e as *const Expr))
                .is_some_and(|p| p.joinable)
    }

    /// Whether a condition is an IN or an `= ANY` read once, standing alone: 18.6's semi-join.
    pub(super) fn in_join(&self, e: &Expr) -> bool {
        let compared = match e {
            Expr::InSubquery { negated: false, .. } => true,
            Expr::AnyOp {
                compare_op: BinaryOperator::Eq,
                right,
                ..
            } => matches!(right.as_ref(), Expr::Subquery(_)),
            _ => false,
        };
        compared && self.read_once(e)
    }

    /// Whether a condition is a NOT EXISTS read as the join it is.
    pub(super) fn anti_join(&self, e: &Expr) -> bool {
        matches!(e, Expr::Exists { negated: true, .. })
            && self
                .plans
                .get(&(e as *const Expr))
                .is_some_and(|p| p.joinable)
    }

    /// Whether a condition holds a subquery 18.6 runs for each row as more than a Result alone:
    /// one made for each row, or a scalar subquery reading the query around it, whose query is not
    /// one SELECT reading no relation.
    pub(super) fn run_each_row(&self, e: &Expr) -> bool {
        let mut found = Vec::new();
        pipeline::subqueries_in(e, &mut found);
        found.iter().any(|s| {
            self.plans.get(&(*s as *const Expr)).is_some_and(|p| {
                p.around.is_some() && (p.each_row || matches!(p.asks, Asks::Scalar)) && !p.bare
            })
        })
    }

    /// Marks the joins read first: each IN or EXISTS whose query restricts its one table and that
    /// meets the step's one table on a unique key of it (`unique`), as 18.6's plan reads such a
    /// semi-join first, the step's table by that key.
    pub(super) fn lead(&mut self, unique: &dyn Fn(&[usize]) -> bool) {
        self.led = self
            .plans
            .iter()
            .filter(|(_, p)| p.meets.as_deref().is_some_and(unique))
            .map(|(e, _)| *e)
            .collect();
    }

    /// Whether a condition is a join read first (`lead`).
    pub(super) fn led(&self, e: &Expr) -> bool {
        self.led.contains(&(e as *const Expr))
    }

    /// Whether an IN's rows fit the hash memory, as 18.6 hashes it only then.
    pub(super) fn hash_fits(&self, e: &Expr) -> bool {
        self.plans
            .get(&(e as *const Expr))
            .is_none_or(|p| p.hash_fits)
    }

    /// Whether an expression holds a subquery made for each row that asks it.
    pub(super) fn made_each_row(&self, e: &Expr) -> bool {
        let mut found = Vec::new();
        pipeline::subqueries_in(e, &mut found);
        found
            .iter()
            .any(|s| self.plans.get(&(*s as *const Expr)).is_some_and(|p| p.each_row))
    }

    /// The places of the columns a subquery cannot be read without, where it was read so.
    pub(super) fn read_by(&self, e: &Expr) -> &[usize] {
        self.plans
            .get(&(e as *const Expr))
            .map_or(&[], |p| p.reads_around.as_slice())
    }
}

impl<'q> Plan<'q> {
    /// The type its value takes, where it is a value: a scalar subquery's its column's; ARRAY of
    /// one an array of it, or the column's own where that is an array.
    fn typed(&self) -> Option<ColumnType> {
        let t = self.first?;
        match self.asks {
            Asks::Scalar => Some(t),
            Asks::Array if super::typed::element_of(t).is_some() && !crate::composed::is_vector(t) => {
                Some(t)
            }
            Asks::Array => Some(crate::composed::type_of(crate::composed::Composed::Array {
                element: t,
                domain: self.domain.clone(),
            })),
            _ => None,
        }
    }

    /// `clause` the clause of the step it stands in, where an aggregate of the step's may not; where
    /// `on` holds the relations it cannot reference, it stands in a join's ON.
    #[allow(clippy::too_many_arguments)]
    fn of(
        asked: Asked,
        e: &'q Expr,
        columns: &[Col],
        made: &Steps,
        casings: &Casings,
        grouped: bool,
        clause: Option<&'static str>,
        on: Option<&[String]>,
    ) -> Result<Plan<'q>> {
        let arity = |x: &Expr| match x {
            Expr::Tuple(xs) => xs.len(),
            _ => 1,
        };
        let (query, asks, wants): (&Query, Asks, Option<usize>) = match e {
            Expr::Subquery(q) => (q, Asks::Scalar, None),
            Expr::Function(sqlparser::ast::Function {
                args: sqlparser::ast::FunctionArguments::Subquery(q),
                ..
            }) => (q, Asks::Array, None),
            Expr::Exists { subquery, negated } => {
                (subquery, Asks::Exists { negated: *negated }, None)
            }
            Expr::InSubquery {
                expr,
                subquery,
                negated,
            } => (
                subquery,
                Asks::Compared {
                    left: expr,
                    op: BinaryOperator::Eq,
                    any: true,
                    negated: *negated,
                },
                Some(arity(expr)),
            ),
            Expr::AnyOp {
                left,
                compare_op,
                right,
                ..
            }
            | Expr::AllOp {
                left,
                compare_op,
                right,
            } => {
                let Expr::Subquery(q) = right.as_ref() else {
                    unreachable!("a subquery")
                };
                (
                    q,
                    Asks::Compared {
                        left,
                        op: compare_op.clone(),
                        any: matches!(e, Expr::AnyOp { .. }),
                        negated: false,
                    },
                    Some(arity(left)),
                )
            }
            _ => {
                let Some((left, op, Expr::Subquery(q))) = pipeline::row_and_subquery(e) else {
                    unreachable!("a subquery")
                };
                let fields = pipeline::cast_row_parts(left).and_then(|r| r.ok()).map_or(1, |r| r.len());
                (q, Asks::Row { left, op }, Some(fields))
            }
        };
        super::question::unlocked(query)?;
        // Read on each group, an aggregate it calls over the step's columns alone is the step's,
        // handed to it as a column of its own on each group.
        let own: Vec<(Option<&str>, &str)> = columns
            .iter()
            .filter(|c| pipeline::outer_level(c.qualifier.as_deref()) == 0)
            .map(|c| (c.qualifier.as_deref(), c.name.as_str()))
            .collect();
        let around =
            |q: &str, n: &str| !pipeline::naming(own.iter().copied(), Some(q), n).is_empty();
        let lifted_calls = match grouped {
            true => lifted(query, &around),
            false => Vec::new(),
        };
        let typed: Vec<super::typed::TypedColumn> = columns
            .iter()
            .map(|c| (c.qualifier.clone(), c.name.clone(), c.ty))
            .collect();
        let lifted_columns: Vec<Col> = lifted_calls
            .iter()
            .enumerate()
            .map(|(k, a)| {
                let ty = pipeline::typed_on(a, &typed, asked.release)
                    .ok()
                    .and_then(|t| t.get(&(*a as *const Expr)).copied());
                Col::handed(handed_name(k), ty)
            })
            .collect();
        let query: std::borrow::Cow<'q, Query> = match lifted_calls.is_empty() {
            true => std::borrow::Cow::Borrowed(query),
            false => {
                let mut q = query.clone();
                let mut handing = Handing {
                    lifted: &lifted_calls,
                    named: Vec::new(),
                };
                let _ = sqlparser::ast::VisitMut::visit(&mut q, &mut handing);
                std::borrow::Cow::Owned(q)
            }
        };
        let lifted: Vec<*const Expr> = lifted_calls.iter().map(|a| *a as *const Expr).collect();
        // Read for its columns alone: a sequence it draws from is drawn only as rows ask it.
        let _probing = super::sequences::probing();
        let empty = relations::Empty(asked.reads.catalog());
        let probe = Asked {
            reads: &empty,
            ..asked
        };
        // Read with `columns` as the query around it, the domains its question's columns come to
        // kept.
        let made_domains = RefCell::new(None);
        let asked_over = |query_read: &Query, columns: Vec<Col>| {
            let kept = Kept::default();
            let columns: Vec<Col> = columns.iter().map(relations::marked).collect();
            let outer = Outer {
                values: vec![Value::Null; columns.len()],
                columns: columns.into(),
                kept: &kept,
                clause,
                unseen: on.map(<[String]>::to_vec).unwrap_or_default(),
            };
            let question = super::typed::question_over(&outer);
            let m = relations::made_by(
                probe,
                query_read,
                made,
                casings,
                Some(&outer),
                &Accrued::default(),
            );
            *made_domains.borrow_mut() = question.made();
            m
        };
        // Read with the step's columns as the query around it, all of them, or all but one.
        let asked_around = |query_read: &Query, hidden: Option<usize>| {
            let mut columns: Vec<Col> = columns.iter().chain(&lifted_columns).cloned().collect();
            if let Some(i) = hidden {
                columns[i].name.insert(0, '\u{3}');
            }
            asked_over(query_read, columns)
        };
        // An EXISTS reads whether its query makes a row, its select list never made where nothing
        // in the query counts its rows; read first as written, as PostgreSQL's parser reads it.
        let query = match (&asks, &query) {
            (Asks::Exists { .. }, std::borrow::Cow::Borrowed(q)) => {
                match exists_read(q, asked.release, casings) {
                    Some(read) => {
                        if relations::made_by(probe, q, made, casings, None, &Accrued::default())
                            .is_err()
                        {
                            asked_around(q, None)?;
                        }
                        std::borrow::Cow::Owned(read)
                    }
                    None => query,
                }
            }
            _ => query,
        };
        let query_read: &Query = &query;
        let alone = super::typed::question_alone();
        let none = relations::made_by(probe, query_read, made, casings, None, &Accrued::default());
        let made_alone = alone.made();
        drop(alone);
        let (m, around, reads_around, domains) = match none {
            Ok((m, _)) => (m, None, Vec::new(), made_alone),
            Err(_) => {
                let (m, _) = asked_around(query_read, None)?;
                let domains = made_domains.take();
                let ws = relations::words(&super::image::written(query_read));
                let named: Vec<usize> = (0..columns.len())
                    .filter(|&i| ws.contains(&columns[i].name))
                    .collect();
                // Where it is read on each group, or stands in a FULL JOIN's ON, the columns it
                // cannot be read without.
                let reads: Vec<usize> = match grouped {
                    true => named
                        .iter()
                        .copied()
                        .filter(|&i| asked_around(query_read, Some(i)).is_err())
                        .collect(),
                    false => Vec::new(),
                };
                (m, Some(named), reads, domains)
            }
        };
        // A LIMIT's or an OFFSET's reads a column of the step's own FROM where it cannot be read
        // with those columns hidden and each column of the query around it of one of their names
        // given a twin, so that a bare name that found the step's column is ambiguous there.
        let own = |c: &Col| pipeline::outer_level(c.qualifier.as_deref()) == 0;
        let reads_own = match (clause, &around) {
            (Some("LIMIT" | "OFFSET"), Some(named)) if named.iter().any(|&i| own(&columns[i])) => {
                let twins: Vec<Col> = columns
                    .iter()
                    .filter(|c| !own(c) && columns.iter().any(|o| own(o) && o.name == c.name))
                    .map(|c| {
                        let level = pipeline::outer_level(c.qualifier.as_deref());
                        let mut q: String = std::iter::repeat_n(pipeline::OUTER, level).collect();
                        q.push('\u{3}');
                        let mut twin = c.clone();
                        twin.qualifier = Some(q);
                        twin
                    })
                    .collect();
                let hidden: Vec<Col> = columns
                    .iter()
                    .map(|c| {
                        let mut c = c.clone();
                        if own(&c) {
                            c.name.insert(0, '\u{3}');
                        }
                        c
                    })
                    .chain(lifted_columns.iter().cloned())
                    .chain(twins)
                    .collect();
                asked_over(query_read, hidden).is_err()
            }
            _ => false,
        };
        let width = m.rel.names.len();
        match (&asks, wants) {
            (Asks::Scalar | Asks::Array, _) if width != 1 => {
                return Err(Error::new("subquery must return only one column"))
            }
            (_, Some(n)) if width > n => return Err(Error::new("subquery has too many columns")),
            (_, Some(n)) if width < n => return Err(Error::new("subquery has too few columns")),
            _ => {}
        }
        // A column of a literal of no type is text.
        let types: Vec<Option<ColumnType>> = (m.types.iter().enumerate())
            .map(|(k, t)| t.or_else(|| untyped_output(query_read, k).then_some(ColumnType::Text(None))))
            .collect();
        // Each column met by the row's field or the value beside it, by its operator, before any row.
        let lefts: Option<Vec<&Expr>> = match &asks {
            Asks::Compared { left: Expr::Tuple(xs), .. } => Some(xs.iter().collect()),
            Asks::Compared { left, .. } => Some(vec![*left]),
            Asks::Row { left, .. } => pipeline::cast_row_parts(left).and_then(|r| r.ok()),
            _ => None,
        };
        if let (Some(lefts), Asks::Compared { op, .. } | Asks::Row { op, .. }) = (lefts, &asks) {
            operators_taken(op, &lefts, &types, &typed, asked.release)?;
        }
        let first = types.first().copied().flatten();
        let domain = match asks {
            Asks::Scalar | Asks::Array => domains.and_then(|d| d.into_iter().next().flatten()),
            _ => None,
        };
        let held = match (&asks, &domain) {
            (Asks::Scalar, Some(d)) => {
                super::typed::returned_held(e, d.clone());
                Some(e as *const Expr)
            }
            _ => None,
        };
        // One reading the query around it that draws, or a scalar one that reads a sequence as a
        // relation, is made for each row asking it, as PostgreSQL runs its subplan for each, its rows
        // taken only as its place reads them: the sequence read as that row's draws left it.
        let each_row = around.is_some()
            && (relations::may_draw(query_read, asked.release)
                || matches!(asks, Asks::Scalar)
                    && relations::names_a_sequence(asked.reads.catalog_rows(), query_read));
        let in_order = !each_row
            && query_read.with.is_none()
            && matches!(query_read.body.as_ref(), SetExpr::Select(_));
        let joinable = in_order
            && matches!(asks, Asks::Exists { .. })
            && around.is_some()
            && lifted.is_empty();
        let bare = bare(query_read);
        let catalog = asked.reads.catalog();
        let table = one_table(query_read, made, catalog);
        let meets = table
            .as_ref()
            .filter(|t| restricts(query_read, t, catalog))
            .and_then(|t| meets_on(&asks, query_read, t, catalog, columns));
        // Its rows as the directories bound them: the table's whole, else those its own conditions
        // leave along its orders.
        let hash_fits = match (&asks, &table) {
            (Asks::Compared { .. }, Some(t)) => {
                let fits = |rows: u64| rows.saturating_mul(hashed_width(&m.types)) <= HASH_MEMORY;
                match asked.reads.summed(t.0)? {
                    Some(s) if fits(s.rows) => true,
                    Some(_) => match super::question::parse(catalog, &super::image::written(query_read)) {
                        Ok(q) if q.sides.len() == 1 => asked.reads.rows_left(&q)?.is_some_and(fits),
                        _ => false,
                    },
                    None => true,
                }
            }
            _ => true,
        };
        drop(m);
        let shut = shut_alone(catalog, &query);
        // An EXISTS no row asking it reads into reads its query's rows only until the first, as
        // PostgreSQL's subplan stops at its first row.
        let query = match (&asks, &around) {
            (Asks::Exists { .. }, None) => first_row(query),
            _ if each_row => one_select(query)?,
            _ => query,
        };
        Ok(Plan {
            query,
            lifted,
            lifted_columns,
            asks,
            first,
            domain,
            held,
            types,
            around,
            reads_around,
            once: RefCell::new(None),
            by_values: RefCell::new(HashMap::new()),
            written: RefCell::default(),
            refused: RefCell::default(),
            kept: Kept {
                in_order: std::cell::Cell::new(in_order),
                ..Kept::default()
            },
            read: OnceCell::new(),
            around_columns: OnceCell::new(),
            reads_own,
            joinable,
            each_row,
            bare,
            meets,
            hash_fits,
            shut,
            conjoined: false,
        })
    }
}

impl Drop for Plan<'_> {
    fn drop(&mut self) {
        if let Some(e) = self.held {
            super::typed::returned_let_go(e);
        }
    }
}

/// The memory a hashed IN's rows are held in: `work_mem` × `hash_mem_multiplier`, 4 MiB × 2.
const HASH_MEMORY: u64 = 8 << 20;

/// The bytes 18.6 prices a hashed IN's row at: its columns' widths aligned to 8, and a tuple's
/// header, 24 aligned (`subplan_is_hashable`); a value of no fixed width 32, as `get_typavgwidth`
/// gives one with no length declared.
fn hashed_width(types: &[Option<ColumnType>]) -> u64 {
    let width: u64 = types
        .iter()
        .map(|t| match t {
            Some(ColumnType::Boolean) => 1,
            Some(ColumnType::Int2) => 2,
            Some(t) => t.width().map_or(32, |w| w as u64),
            None => 32,
        })
        .sum();
    width.div_ceil(8) * 8 + 24
}

/// A query's one table, where it is one SELECT whose FROM is one table of the file and nothing
/// else: its place in the catalog and the qualifier its columns go by.
fn one_table(q: &Query, made: &Steps, catalog: &Catalog) -> Option<(usize, String)> {
    let SetExpr::Select(s) = q.body.as_ref() else {
        return None;
    };
    let [only] = s.from.as_slice() else {
        return None;
    };
    let TableFactor::Table {
        name, alias, args: None, ..
    } = &only.relation
    else {
        return None;
    };
    let n = crate::catalog::object_name(name);
    if !only.joins.is_empty() || q.with.is_some() || made.contains_key(&n) {
        return None;
    }
    let at = relations::table_of(catalog, &n).ok()?;
    let qualifier = match alias {
        Some(a) => crate::catalog::ident(&a.name),
        None => n.rsplit('.').next().unwrap_or(&n).to_string(),
    };
    Some((at, qualifier))
}

/// Whether a name is of the one table's columns, as the nearest query finds it.
fn of_table(q: Option<&str>, n: &str, (at, qualifier): &(usize, String), catalog: &Catalog) -> bool {
    let t = &catalog.tables[*at];
    q.is_none_or(|q| q == qualifier || (q.contains('.') && crate::path::names_key(q, &t.name)))
        && t.columns.iter().any(|c| c.name == n)
}

/// Whether an expression is a column of the one table.
fn column_of_table(e: &Expr, t: &(usize, String), catalog: &Catalog) -> bool {
    pipeline::column_of(e).is_some_and(|(q, n)| of_table(q.as_deref(), &n, t, catalog))
}

/// Whether a query's WHERE restricts its one table: an `=` between an expression of its columns
/// alone and a value reading no column, neither holding a subquery.
fn restricts(q: &Query, t: &(usize, String), catalog: &Catalog) -> bool {
    let SetExpr::Select(s) = q.body.as_ref() else {
        return false;
    };
    let mut conds = Vec::new();
    if let Some(w) = &s.selection {
        relations::conjuncts(w, &mut conds);
    }
    let reads = |e: &Expr| {
        let mut read = Vec::new();
        pipeline::columns_read(e, &mut read);
        let mut held = Vec::new();
        pipeline::subqueries_in(e, &mut held);
        held.is_empty().then_some(read)
    };
    let own = |e: &Expr| {
        reads(e).is_some_and(|r| {
            !r.is_empty() && r.iter().all(|(q, n)| of_table(q.as_deref(), n, t, catalog))
        })
    };
    let none = |e: &Expr| reads(e).is_some_and(|r| r.is_empty());
    conds.iter().any(|c| match c {
        Expr::BinaryOp {
            left,
            op: BinaryOperator::Eq,
            right,
        } => own(left) && none(right) || none(left) && own(right),
        _ => false,
    })
}

/// The places of the step's columns an IN's left side names, or an EXISTS's `=`s tie its one
/// table's columns to; none where one is no plain column of the step.
fn meets_on(
    asks: &Asks,
    q: &Query,
    t: &(usize, String),
    catalog: &Catalog,
    columns: &[Col],
) -> Option<Vec<usize>> {
    let place = |e: &Expr| -> Option<usize> {
        let (q, n) = pipeline::column_of(e)?;
        let found = pipeline::naming(
            columns.iter().map(|c| (c.qualifier.as_deref(), c.name.as_str())),
            q.as_deref(),
            &n,
        );
        match found.as_slice() {
            [i] if pipeline::outer_level(columns[*i].qualifier.as_deref()) == 0 => Some(*i),
            _ => None,
        }
    };
    match asks {
        Asks::Compared {
            left,
            op: BinaryOperator::Eq,
            any: true,
            negated: false,
        } => match left {
            Expr::Tuple(xs) => xs.iter().map(place).collect(),
            x => place(x).map(|i| vec![i]),
        },
        Asks::Exists { negated: false } => {
            let SetExpr::Select(s) = q.body.as_ref() else {
                return None;
            };
            let mut conds = Vec::new();
            if let Some(w) = &s.selection {
                relations::conjuncts(w, &mut conds);
            }
            let tied: Vec<usize> = conds
                .iter()
                .filter_map(|c| match c {
                    Expr::BinaryOp {
                        left,
                        op: BinaryOperator::Eq,
                        right,
                    } => match (column_of_table(left, t, catalog), column_of_table(right, t, catalog)) {
                        (true, false) => place(right),
                        (false, true) => place(left),
                        _ => None,
                    },
                    _ => None,
                })
                .collect();
            (!tied.is_empty()).then_some(tied)
        }
        _ => None,
    }
}

/// What answers a step's subqueries, for each row it reads them on.
pub(super) struct Subs<'a, 'q> {
    plans: &'a Plans<'q>,
    asked: Asked<'a>,
    made: &'a Steps,
    casings: &'a Casings,
    /// The step's columns, those of the query around it among them.
    columns: &'a [Col],
    accrued: &'a Accrued,
    /// Each subquery's last step read off its text, once a round, by its plan.
    ready: RefCell<HashMap<*const Plan<'q>, Option<Rc<Readied<'a>>>>>,
    /// The sets of values the step's rows give its subqueries, seen as those rows are placed.
    foreseeing: RefCell<Option<Vec<Seeing<'a>>>>,
    /// The step's rows placed before any row asks, and the values of the query around them: an
    /// EXISTS no row may ask finds each one's truth ahead at the first that asks it.
    placed: RefCell<Option<(Rows, Vec<Value>)>>,
    /// The chunk of the placed rows being read, by the place of its first, while such an EXISTS
    /// is unread.
    chunk: RefCell<Option<(usize, Vec<Vec<Value>>)>>,
    /// Whether its subqueries' keys are held first and its rows pass them.
    keys_first: std::cell::Cell<bool>,
    /// An EXISTS whose keys, held first, passed the room.
    cut: RefCell<Option<Cut<'a, 'q>>>,
    /// Whether the rows passing may still be cut beside such an EXISTS: not once they have passed.
    cuttable: std::cell::Cell<bool>,
}

/// An EXISTS read as the join it is whose keys pass the room: how they are cut, and the step's rows
/// those held did not answer, written beside their parts.
pub(super) struct Cut<'a, 'q> {
    past: Past<'a, 'q>,
    cutting: Cutting,
    asking: super::spill::Parts,
}

/// How an EXISTS's keys past the room are cut.
pub(super) enum Cutting {
    /// The rest of its keys, past those held, on their hash and written; the rows asking beside
    /// them by the hash of their keys.
    Hashed(super::spill::Parts),
    /// Along the order of its table its one tie leads, its first run held; the rows asking beside
    /// the run of their keys, each run after the first read from the file in turn.
    Along(Along),
}

/// An EXISTS's keys cut along the order of its table its one tie's column leads: the table and the
/// column, where each run of the order's blocks after the first begins, as the column keys it and
/// as a literal of it, the tie's own side, and whether the first run's keys are held already.
pub(super) struct Along {
    table: usize,
    column: usize,
    at: Vec<KeyValue>,
    bounds: Vec<Expr>,
    tie: Expr,
    first_held: bool,
}

impl Along {
    /// The conditions keeping the tie's own side to its `run`th run.
    fn within(&self, run: usize) -> Vec<Expr> {
        let side = |op, bound: &Expr| Expr::BinaryOp {
            left: Box::new(self.tie.clone()),
            op,
            right: Box::new(bound.clone()),
        };
        let mut out = Vec::new();
        if let Some(lower) = run.checked_sub(1).and_then(|i| self.bounds.get(i)) {
            out.push(side(BinaryOperator::GtEq, lower));
        }
        if let Some(upper) = self.bounds.get(run) {
            out.push(side(BinaryOperator::Lt, upper));
        }
        out
    }

    /// The rows asking, written beside their runs.
    fn asking(&self) -> super::spill::Parts {
        let n = self.at.len() as u64 + 1;
        super::spill::Parts::of_count(0, n, n)
    }
}

/// A subquery's kept table, the places of the values a row asks it by, and the sets seen so far.
type Seeing<'a> = (&'a Kept, &'a [usize], Foreseen);

/// Each set of values rows give, gathered while they fit the room.
struct Foreseen {
    seen: KeySet,
    sets: super::held::Columns,
    held: crate::room::Holding,
    over: bool,
}

impl Foreseen {
    fn new() -> Foreseen {
        Foreseen {
            seen: KeySet::default(),
            sets: Default::default(),
            held: crate::room::holding(0),
            over: false,
        }
    }

    /// The set of values a row more gives.
    fn see(&mut self, set: Vec<Value>) {
        if self.over {
            return;
        }
        if self.seen.ask(&held_of(&set)).is_some() {
            return;
        }
        let w = self.sets.width_of(&set) + self.seen.width();
        self.seen.hold();
        match self.held.fits(w) {
            true => self.sets.push(set),
            false => self.over = true,
        }
    }

    /// The sets kept where they all fit.
    fn kept_in(self, kept: &Kept) {
        if !self.over {
            *kept.around.borrow_mut() = Some(self.sets);
            *kept.around_held.borrow_mut() = Some(self.held);
        }
    }
}

impl Kept {
    /// Each set of values `rows` give, `of` read on each, where they fit the room.
    pub(super) fn foresee(
        &self,
        rows: &Rows,
        of: &mut dyn FnMut(&[Value]) -> Vec<Value>,
    ) -> Result<()> {
        let mut foreseen = Foreseen::new();
        rows.each_chunk(&mut |c| {
            for r in &c {
                if foreseen.over {
                    break;
                }
                foreseen.see(of(r));
            }
            Ok(())
        })?;
        foreseen.kept_in(self);
        Ok(())
    }

    /// Lets go the sets of values foreseen, once its tables are read.
    fn let_go_around(&self) {
        *self.around.borrow_mut() = None;
        *self.around_held.borrow_mut() = None;
    }
}

impl<'a, 'q> Subs<'a, 'q> {
    pub(super) fn new(
        plans: &'a Plans<'q>,
        asked: Asked<'a>,
        made: &'a Steps,
        casings: &'a Casings,
        columns: &'a [Col],
        accrued: &'a Accrued,
    ) -> Subs<'a, 'q> {
        Subs {
            plans,
            asked,
            made,
            casings,
            columns,
            accrued,
            ready: RefCell::default(),
            foreseeing: RefCell::default(),
            placed: RefCell::default(),
            chunk: RefCell::default(),
            keys_first: std::cell::Cell::new(false),
            cut: RefCell::default(),
            cuttable: std::cell::Cell::new(false),
        }
    }

    /// Whether an EXISTS read as the join it is that no row may ask (`conjoined`) is not read yet:
    /// none whose subquery is read off its text otherwise than as a join.
    pub(super) fn unasked(&self) -> bool {
        let ready = self.ready.borrow();
        self.plans
            .plans
            .values()
            .filter(|p| p.joinable && p.around.is_some() && !p.conjoined)
            .any(|p| match ready.get(&(p as *const Plan)) {
                None => true,
                Some(None) => false,
                Some(Some(r)) => r.joined.is_some() && r.met.borrow().is_none(),
            })
    }

    /// The step's rows placed before any row asks, read as they are, and the values of the query
    /// around them.
    pub(super) fn placing(&self, rows: &Rows, around: &[Value]) {
        *self.placed.borrow_mut() = Some((rows.clone(), around.to_vec()));
    }

    /// Before any row: each EXISTS that each row asks holds its keys, as `hold_keys`; one whose keys
    /// pass the room has them cut along its order or on their hash, and the rows passing are cut
    /// beside them.
    pub(super) fn keys_held_first(&self) -> Result<()> {
        self.keys_first.set(true);
        self.cuttable.set(true);
        if let Some((past, cutting)) = self.hold_keys()? {
            let asking = match &cutting {
                Cutting::Hashed(theirs) => theirs.like(),
                Cutting::Along(along) => along.asking(),
            };
            *self.cut.borrow_mut() = Some(Cut {
                past,
                cutting,
                asking,
            });
        }
        Ok(())
    }

    /// A row of the step passing the keys held first: whether it goes on now, those held answering
    /// it; otherwise it is written beside the part of its key's hash, or of its key's run.
    pub(super) fn passes(&self, r: Vec<Value>, around: &[Value]) -> Result<Option<Vec<Value>>> {
        let cut = self.cut.borrow();
        let Some(cut) = cut.as_ref() else {
            return Ok(Some(r));
        };
        match &cut.cutting {
            Cutting::Hashed(_) => {
                if self.held_answers(&cut.past, &r, around)? {
                    return Ok(Some(r));
                }
                cut.asking.push(self.hash_of(&cut.past, &r, around)?, r)?;
            }
            Cutting::Along(along) => match self.run_of(&cut.past, along, &r, around)? {
                0 if along.first_held => return Ok(Some(r)),
                run => cut.asking.push(run as u64, r)?,
            },
        }
        Ok(None)
    }

    /// Whether an EXISTS's keys held first passed the room.
    pub(super) fn is_cut(&self) -> bool {
        self.cut.borrow().is_some()
    }

    /// Once the step's rows have passed: those written beside the parts of an EXISTS's keys past
    /// the room met with them, part by part (`meet_past`), or run by run (`meet_along`).
    pub(super) fn met_cut(
        &self,
        around: &[Value],
        each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<()> {
        self.cuttable.set(false);
        let Some(cut) = self.cut.borrow_mut().take() else {
            return Ok(());
        };
        match cut.cutting {
            Cutting::Hashed(theirs) => self.meet_past(&cut.past, theirs, cut.asking, around, each),
            Cutting::Along(along) => self.meet_along(&cut.past, along, cut.asking, around, each),
        }
    }

    /// Each subquery reading the query around it, whose sets of values the step's rows give are
    /// seen: one handed an aggregate of the step's reads values no row gives before it groups.
    fn seeing(&self) -> Vec<Seeing<'a>> {
        let plans: &'a Plans<'q> = self.plans;
        plans
            .plans
            .values()
            .filter(|p| p.lifted.is_empty())
            .filter_map(|p| Some((&p.kept, p.around.as_deref()?, Foreseen::new())))
            .collect()
    }

    /// A row of the step's FROM as it is placed: the set of values it gives each subquery reading
    /// the query around it seen then, before the rows placed take the room.
    pub(super) fn see(&self, r: &[Value], around: &[Value]) {
        let mut seeing = self.foreseeing.borrow_mut();
        let seeing = seeing.get_or_insert_with(|| self.seeing());
        for (_, places, f) in seeing.iter_mut().filter(|f| !f.2.over) {
            f.see(places.iter().map(|&i| value_at(r, i, around)).collect());
        }
    }

    /// Before any row asks: each set of values `rows` give what each subquery reading the query
    /// around it names (seen as they were placed, else now), `around` the values of that query
    /// after each row's; then each EXISTS read as the join it is made, and where its rows pass the
    /// room, the truth of each of `rows` found.
    pub(super) fn foresee(&self, rows: &Rows, around: &[Value]) -> Result<()> {
        let plans: &'a Plans<'q> = self.plans;
        let seen = self.foreseeing.borrow_mut().take();
        let foreseen = match seen {
            Some(seen) => seen,
            None => {
                let mut foreseen = self.seeing();
                if !foreseen.is_empty() {
                    rows.each_chunk(&mut |c| {
                        for r in &c {
                            for (_, places, f) in foreseen.iter_mut().filter(|f| !f.2.over) {
                                f.see(places.iter().map(|&i| value_at(r, i, around)).collect());
                            }
                        }
                        Ok(())
                    })?;
                }
                foreseen
            }
        };
        for (kept, _, f) in foreseen {
            f.kept_in(kept);
        }
        if rows.len() == 0 {
            return Ok(());
        }
        // Each EXISTS read as the join it is that each row asks: its rows read; those past the room
        // cut on their keys' hash, and the step's rows no row held meets cut beside them, in one
        // pass of all. Any other is read at the first row that asks it (`exists`).
        let mut ahead = Vec::new();
        for plan in plans.plans.values().filter(|p| p.conjoined) {
            let Some(readied) = self.joining(plan)? else {
                continue;
            };
            if readied.met.borrow().is_some() {
                continue;
            }
            match self.theirs(plan, &readied, true)? {
                (met, None) => *readied.met.borrow_mut() = Some(met),
                (met, Some(parts)) => ahead.push(Ahead {
                    places: plan.around.as_deref().expect("a subquery reading around it"),
                    asking: parts.like(),
                    theirs: parts,
                    bits: vec![0u64; rows.len().div_ceil(64)],
                    bits_held: crate::room::holding(rows.len().div_ceil(64) as u64 * 8),
                    readied,
                    met,
                }),
            }
        }
        if ahead.is_empty() {
            return Ok(());
        }
        let mut seq = 0usize;
        rows.each_chunk(&mut |c| {
            for r in c {
                for a in ahead.iter_mut() {
                    self.asks(a, seq, &r, around)?;
                }
                seq += 1;
            }
            Ok(())
        })?;
        // Every row held let go before any part is met.
        for a in ahead.iter_mut() {
            a.met.keys = KeySet::default();
            a.met.rows = KeyRows::default();
            a.met.pairs = Columns::default();
            a.met.held = None;
        }
        for mut a in ahead {
            let theirs = a.theirs.into_parts(u64::MAX)?;
            let ours = a.asking.into_parts(u64::MAX)?;
            for ((lo, hi, t), (_, _, o)) in theirs.into_iter().zip(ours) {
                self.meet_part(&a.readied, t, o, (lo, hi), 0, &mut a.bits)?;
            }
            a.met.ahead = Some((a.bits, a.bits_held));
            *a.readied.met.borrow_mut() = Some(a.met);
        }
        Ok(())
    }

    /// An EXISTS no row may ask, first asked while the step reads the rows it placed (`placed`):
    /// its rows read; where they pass the room, the truth of each placed row found ahead as
    /// `foresee` finds it, and that of the chunk being read made ready.
    fn foresee_one(&self, plan: &'a Plan<'q>, readied: &Rc<Readied<'a>>) -> Result<()> {
        let placed = self.placed.borrow();
        let Some((rows, around)) = placed.as_ref() else {
            let (met, _) = self.theirs(plan, readied, false)?;
            *readied.met.borrow_mut() = Some(met);
            return Ok(());
        };
        let (met, parts) = self.theirs(plan, readied, true)?;
        let Some(parts) = parts else {
            *readied.met.borrow_mut() = Some(met);
            return Ok(());
        };
        let mut a = Ahead {
            places: plan.around.as_deref().expect("a subquery reading around it"),
            asking: parts.like(),
            theirs: parts,
            bits: vec![0u64; rows.len().div_ceil(64)],
            bits_held: crate::room::holding(rows.len().div_ceil(64) as u64 * 8),
            readied: readied.clone(),
            met,
        };
        let mut seq = 0usize;
        rows.each_chunk(&mut |c| {
            for r in c {
                self.asks(&mut a, seq, &r, around)?;
                seq += 1;
            }
            Ok(())
        })?;
        a.met.keys = KeySet::default();
        a.met.rows = KeyRows::default();
        a.met.pairs = Columns::default();
        a.met.held = None;
        let theirs = a.theirs.into_parts(u64::MAX)?;
        let ours = a.asking.into_parts(u64::MAX)?;
        for ((lo, hi, t), (_, _, o)) in theirs.into_iter().zip(ours) {
            self.meet_part(&a.readied, t, o, (lo, hi), 0, &mut a.bits)?;
        }
        a.met.ahead = Some((a.bits, a.bits_held));
        if let Some((at, chunk)) = self.chunk.borrow().as_ref() {
            self.reading_of(plan, readied, &mut a.met, chunk, *at, around)?;
        }
        *readied.met.borrow_mut() = Some(a.met);
        Ok(())
    }

    /// What the step's subqueries hold where each reads its subquery's keys first, at the most the
    /// directories give: every one's keys summed, and the most one takes alone. None where one
    /// reading the query around it is not an EXISTS read as the join it is, or where its keys are
    /// not priced so.
    pub(super) fn keys_most(&self) -> Result<Option<(u64, u64)>> {
        let plans: &'a Plans<'q> = self.plans;
        let (mut sum, mut most, mut any) = (0u64, 0u64, false);
        for plan in plans.plans.values().filter(|p| p.around.is_some()) {
            let Some(readied) = self.joining(plan)? else {
                return Ok(None);
            };
            let joined = readied.joined.as_ref().expect("read as a join");
            let Some(b) = readied.ready.keys_most(joined, self.asked)? else {
                return Ok(None);
            };
            sum = sum.saturating_add(b);
            most = most.max(b);
            any = true;
        }
        Ok(any.then_some((sum, most)))
    }

    /// Before any row: each EXISTS read as the join it is that each row asks reads its subquery's
    /// rows whole and holds their keys, the fewest first. The first whose keys may pass the room is
    /// cut along the order of its table its one tie leads, where one does, its first run held;
    /// otherwise the first whose keys pass it has the rest cut on their hash and written. One after
    /// it holds what the room has left.
    pub(super) fn hold_keys(&self) -> Result<Option<(Past<'a, 'q>, Cutting)>> {
        let plans: &'a Plans<'q> = self.plans;
        let mut held = Vec::new();
        for plan in plans.plans.values().filter(|p| p.conjoined) {
            if let Some(readied) = self.joining(plan)? {
                let joined = readied.joined.as_ref().expect("read as a join");
                let most = readied.ready.keys_most(joined, self.asked)?;
                held.push((most.unwrap_or(u64::MAX), plan, readied));
            }
        }
        held.sort_by_key(|h| h.0);
        let mut past = None;
        for (most, plan, readied) in held {
            if readied.met.borrow().is_some() {
                continue;
            }
            if past.is_none() {
                if let Some((met, along)) = self.along(plan, &readied, most)? {
                    *readied.met.borrow_mut() = Some(met);
                    past = Some((Past { plan, readied }, Cutting::Along(along)));
                    continue;
                }
            }
            let (met, parts) = self.theirs(plan, &readied, past.is_none())?;
            *readied.met.borrow_mut() = Some(met);
            if let Some(theirs) = parts {
                past = Some((Past { plan, readied }, Cutting::Hashed(theirs)));
            }
        }
        Ok(past)
    }

    /// An EXISTS whose keys, `most` held at the most, may pass the room left, where an order of
    /// its one table leads with its one tie's column: that order's runs of blocks, each run's keys
    /// within half the room by its directory, the run of each place a literal of the column keys as
    /// it is; its first run's keys read and held where they fit. None where it is not cut so.
    fn along(
        &self,
        plan: &'a Plan<'q>,
        readied: &Readied<'a>,
        most: u64,
    ) -> Result<Option<(Met, Along)>> {
        let joined = readied.joined.as_ref().expect("read as a join");
        let Some((table, column, tie)) = readied.ready.tied_column(joined, self.asked) else {
            return Ok(None);
        };
        let catalog = self.asked.reads.catalog();
        let t = &catalog.tables[table];
        let leads = crate::catalog::Level::Column(column);
        let Some(order) = t.orders.iter().position(|o| o.levels.first() == Some(&leads)) else {
            return Ok(None);
        };
        let room = crate::room::current();
        let free = room.as_ref().map_or(u64::MAX, |r| r.free_bytes());
        if most <= free {
            return Ok(None);
        }
        let half = free / 2;
        let c = &t.columns[column];
        let width = KeySet::BESIDE + if c.ty.is_integer() { 9 } else { 2 };
        let Some(starts) = self.asked.reads.runs_of(table, order, width, half)? else {
            return Ok(None);
        };
        let (mut at, mut bounds) = (Vec::new(), Vec::new());
        for start in starts {
            let Some(k) = start.into_iter().next() else {
                return Ok(None);
            };
            if at.last() == Some(&k) {
                continue;
            }
            let (value, literal) = match &k {
                KeyValue::Int(x) => (
                    Value::Int(*x),
                    sqlparser::ast::Value::Number(x.to_string(), false),
                ),
                KeyValue::Text(s) => (
                    Value::Text(s.as_ref().into()),
                    sqlparser::ast::Value::SingleQuotedString(s.to_string()),
                ),
                KeyValue::Null { .. } => break,
                _ => return Ok(None),
            };
            if relations::kept_value(&value, c).as_ref() != Some(&k) {
                return Ok(None);
            }
            at.push(k);
            bounds.push(Expr::value(literal));
        }
        let most_parts = room
            .as_ref()
            .map_or(1, |r| r.sizes().bytes / (2 * crate::cut::PAGE as u64))
            .max(8);
        if at.is_empty() || at.len() as u64 >= most_parts {
            return Ok(None);
        }
        let mut along = Along {
            table,
            column,
            at,
            bounds,
            tie: tie.clone(),
            first_held: true,
        };
        // A first run whose keys pass the room alone is met as the others are, after the rows.
        let (met, _, _) = self.theirs_asked(plan, readied, false, None, &along.within(0))?;
        if met.past {
            along.first_held = false;
            return Ok(Some((Met::default(), along)));
        }
        Ok(Some((met, along)))
    }

    /// The run of an EXISTS's keys cut along its order a row of the step asks of, by the place its
    /// value of the tie keys on the order's leading column: the first where its tie is NULL, or no
    /// value of the column is it.
    fn run_of(
        &self,
        past: &Past<'a, 'q>,
        along: &Along,
        r: &[Value],
        around: &[Value],
    ) -> Result<usize> {
        let joined = past.readied.joined.as_ref().expect("read as a join");
        let places = past
            .plan
            .around
            .as_deref()
            .expect("a subquery reading around it");
        let values: Vec<Value> = places.iter().map(|&i| value_at(r, i, around)).collect();
        let Some(tie) = past.readied.ready.joined_values(joined, self.asked, &values)? else {
            return Ok(0);
        };
        let c = &self.asked.reads.catalog().tables[along.table].columns[along.column];
        Ok(match relations::kept_value(&tie[0], c) {
            Some(k) => along.at.partition_point(|a| *a <= k),
            None => 0,
        })
    }

    /// The rows of the step the first run did not answer, written beside the runs of an EXISTS's
    /// keys cut along its order (`asking`): each run's keys read from the file and held in turn,
    /// its rows read back and handed to `each`; a run whose keys pass the room cut again on their
    /// hash, as `meet_past` meets them.
    fn meet_along(
        &self,
        past: &Past<'a, 'q>,
        along: Along,
        asking: super::spill::Parts,
        around: &[Value],
        each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<()> {
        let runs = asking.into_parts(along.at.len() as u64)?;
        for (run, _, ours) in runs {
            if ours.len() == 0 {
                continue;
            }
            let within = along.within(run as usize);
            let (met, theirs, _) = self.theirs_asked(past.plan, &past.readied, true, None, &within)?;
            *past.readied.met.borrow_mut() = Some(met);
            let Some(theirs) = theirs else {
                ours.each_chunk(each)?;
                continue;
            };
            let again = theirs.like();
            ours.each_chunk(&mut |c| {
                let mut going = Vec::new();
                for r in c {
                    match self.held_answers(past, &r, around)? {
                        true => going.push(r),
                        false => again.push(self.hash_of(past, &r, around)?, r)?,
                    }
                }
                match going.is_empty() {
                    true => Ok(()),
                    false => each(going),
                }
            })?;
            self.meet_past(past, theirs, again, around, each)?;
        }
        Ok(())
    }

    /// The values a row of the step gives an EXISTS's ties; none where one is NULL.
    fn tie_of(
        &self,
        past: &Past<'a, 'q>,
        r: &[Value],
        around: &[Value],
    ) -> Result<Option<Vec<Key>>> {
        let joined = past.readied.joined.as_ref().expect("read as a join");
        let places = past
            .plan
            .around
            .as_deref()
            .expect("a subquery reading around it");
        let values: Vec<Value> = places.iter().map(|&i| value_at(r, i, around)).collect();
        let tie = past
            .readied
            .ready
            .joined_values(joined, self.asked, &values)?;
        Ok(tie.as_deref().map(keys_of))
    }

    /// Whether the keys an EXISTS whose keys passed the room holds answer a row of the step: one of
    /// them meets it, or a NULL it gives meets none.
    pub(super) fn held_answers(
        &self,
        past: &Past<'a, 'q>,
        r: &[Value],
        around: &[Value],
    ) -> Result<bool> {
        let Some(key) = self.tie_of(past, r, around)? else {
            return Ok(true);
        };
        let met = past.readied.met.borrow();
        Ok(met.as_ref().is_some_and(|m| m.keys.contains(&key)))
    }

    /// The hash a row of the step is cut by beside an EXISTS's keys past the room.
    pub(super) fn hash_of(
        &self,
        past: &Past<'a, 'q>,
        r: &[Value],
        around: &[Value],
    ) -> Result<u64> {
        let key = self.tie_of(past, r, around)?.unwrap_or_default();
        Ok(pipeline::parted::key_hash(&key, 0))
    }

    /// The rows of the step the keys held did not answer, written beside the parts of an EXISTS's
    /// keys past the room by their hash (`asking`): each part's keys held in turn, its rows read
    /// back and handed to `each`, the EXISTS answered for them by that part.
    pub(super) fn meet_past(
        &self,
        past: &Past<'a, 'q>,
        theirs: super::spill::Parts,
        asking: super::spill::Parts,
        around: &[Value],
        each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<()> {
        *past.readied.met.borrow_mut() = Some(Met::default());
        let theirs = theirs.into_parts(u64::MAX)?;
        let ours = asking.into_parts(u64::MAX)?;
        for ((lo, hi, t), (_, _, o)) in theirs.into_iter().zip(ours) {
            self.fed_part(past, t, o, (lo, hi), 0, around, each)?;
        }
        Ok(())
    }

    /// One part of an EXISTS's keys past the room and the rows of the step of the same hashes: its
    /// keys held and its rows handed to `each`; where its keys pass the room, both cut again on
    /// their hashes.
    #[allow(clippy::too_many_arguments)]
    fn fed_part(
        &self,
        past: &Past<'a, 'q>,
        theirs: Run,
        ours: Run,
        (lo, hi): (u64, u64),
        cut: u32,
        around: &[Value],
        each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<()> {
        if ours.len() == 0 {
            return Ok(());
        }
        let k = past.readied.joined.as_ref().expect("read as a join").ties();
        let free = crate::room::current()
            .map_or(u64::MAX, |r| r.free_bytes())
            .max(super::spill::CHUNK);
        if theirs.total() > free && cut < CUTS && hi > lo {
            let n = theirs.total() / free.div_ceil(2) + 1;
            let again = super::spill::Parts::of_count(lo, hi, n);
            let asking = again.like();
            theirs.each_chunk(&mut |c| {
                for r in c {
                    again.push(pipeline::parted::key_hash(&keys_of(&r[..k]), 0), r)?;
                }
                Ok(())
            })?;
            ours.each_chunk(&mut |c| {
                for r in c {
                    asking.push(self.hash_of(past, &r, around)?, r)?;
                }
                Ok(())
            })?;
            drop((theirs, ours));
            let theirs = again.into_parts(hi)?;
            let ours = asking.into_parts(hi)?;
            for ((lo, hi, t), (_, _, o)) in theirs.into_iter().zip(ours) {
                self.fed_part(past, t, o, (lo, hi), cut + 1, around, each)?;
            }
            return Ok(());
        }
        let mut met = Met {
            held: Some(crate::room::holding(theirs.total())),
            ..Met::default()
        };
        theirs.each_chunk(&mut |c| {
            for mut r in c {
                r.truncate(k);
                met.hold(keys_of(&r), Vec::new(), false);
            }
            Ok(())
        })?;
        drop(theirs);
        *past.readied.met.borrow_mut() = Some(met);
        ours.each_chunk(each)
    }

    /// A row of the step, its `seq`th, asking an EXISTS whose rows passed the room: true where a
    /// row it holds meets it; else written by its key's hash beside its place, to meet the rows of
    /// the part of that hash.
    fn asks(&self, a: &mut Ahead<'a>, seq: usize, r: &[Value], around: &[Value]) -> Result<()> {
        let joined = a.readied.joined.as_ref().expect("read as a join");
        let ready = &a.readied.ready;
        let values: Vec<Value> = a.places.iter().map(|&i| value_at(r, i, around)).collect();
        let Some(tie) = ready.joined_values(joined, self.asked, &values)? else {
            return Ok(());
        };
        let key = keys_of(&tie);
        let found = a.met.meets(&key, joined.by_pairs(), &mut |h| {
            ready.pair_holds(joined, self.asked, h, &values)
        })?;
        if found {
            a.bits[seq / 64] |= 1 << (seq % 64);
            return Ok(());
        }
        let mut out = vec![Value::Int(seq as i64)];
        out.extend(tie);
        if joined.by_pairs() {
            out.extend(values);
        }
        a.asking.push(pipeline::parted::key_hash(&key, 0), out)
    }

    /// While the step reads the chunk of `rows` from its `at`th row: the truth found ahead of each,
    /// by its keys, for each EXISTS read as the join it is whose rows passed the room.
    pub(super) fn read_ahead(
        &self,
        rows: &[Vec<Value>],
        at: usize,
        around: &[Value],
    ) -> Result<()> {
        // An EXISTS no row may ask, still unread, finds the truth of this chunk's rows ahead once
        // one of them asks it.
        if self.placed.borrow().is_some() && self.unasked() {
            *self.chunk.borrow_mut() = Some((at, rows.to_vec()));
        }
        for plan in self.plans.plans.values() {
            let found = self.ready.borrow().get(&(plan as *const Plan)).cloned();
            let Some(Some(readied)) = found else {
                continue;
            };
            let mut met = readied.met.borrow_mut();
            let Some(m) = met.as_mut() else {
                continue;
            };
            self.reading_of(plan, &readied, m, rows, at, around)?;
        }
        Ok(())
    }

    /// The truth found ahead of each row of the chunk of `rows` from the step's `at`th, by its
    /// keys, where an EXISTS's rows passed the room.
    fn reading_of(
        &self,
        plan: &Plan,
        readied: &Readied<'a>,
        m: &mut Met,
        rows: &[Vec<Value>],
        at: usize,
        around: &[Value],
    ) -> Result<()> {
        let Some(joined) = &readied.joined else {
            return Ok(());
        };
        let Some((bits, _)) = &m.ahead else {
            return Ok(());
        };
        let places = plan.around.as_ref().expect("a subquery reading around it");
        let mut reading =
            super::hash::WordMap::with_capacity_and_hasher(rows.len(), Default::default());
        for (j, r) in rows.iter().enumerate() {
            let values: Vec<Value> = places.iter().map(|&i| value_at(r, i, around)).collect();
            if let Some(tie) = readied.ready.joined_values(joined, self.asked, &values)? {
                let seq = at + j;
                let truth = bits.get(seq / 64).is_some_and(|w| w >> (seq % 64) & 1 == 1);
                reading.insert(reading_key(&keys_of(&tie), &values, joined.by_pairs()), truth);
            }
        }
        m.reading = reading;
        Ok(())
    }

    /// What a subquery returns for a row: once, where it reads nothing of the query around it; else
    /// for the values the row gives what it names, and the group the aggregates of the step's it is
    /// handed, the query around it read from those alone.
    fn returned(
        &self,
        plan: &'a Plan<'q>,
        row: &[Value],
        computed: &Computed,
    ) -> Result<Rc<Returned>> {
        let asked = Asked {
            answer_kept: true,
            ..self.asked
        };
        let Some(places) = &plan.around else {
            if let Some(r) = plan.once.borrow().as_ref() {
                return Ok(r.clone());
            }
            // Its one-time conditions first, as its plan starts: where they shut out every row, it
            // is read over tables holding none.
            let text = super::image::written(plan.query.as_ref());
            let shut = super::folded::gated(
                self.asked.reads.catalog(),
                &text,
                Some(self.asked.reads),
            )? && !crate::pgcatalog::names_catalog(&text);
            let empty = relations::Empty(self.asked.reads.catalog());
            let asked = match shut {
                true => Asked {
                    reads: &empty,
                    ..asked
                },
                false => asked,
            };
            let (m, _) = relations::made_by(
                asked,
                &plan.query,
                self.made,
                self.casings,
                None,
                self.accrued,
            )?;
            let r = Returned::of(&plan.asks, m)?;
            *plan.once.borrow_mut() = Some(r.clone());
            return Ok(r);
        };
        let mut values: Vec<Value> = places.iter().map(|&i| row[i].clone()).collect();
        for &a in &plan.lifted {
            values.push(computed.of(a).ok_or_else(|| {
                Error::new("an aggregate of the query around a subquery is not read here")
            })?);
        }
        let key = values_key(&values);
        if let Some(r) = self.answered(plan, &key)? {
            return Ok(r);
        }
        let r = self.answer_for(plan, values)?;
        if plan.kept.answers_now.replace(false) {
            // Its table lies past the room: every answer is made now, in the order of its rows.
            let sets = plan.kept.around.borrow().clone().unwrap_or_default();
            for set in sets.rows() {
                let k = values_key(&set);
                match self.answer_for(plan, set) {
                    Ok(r) => self.keep_answer(plan, k, r, true)?,
                    Err(e) => {
                        plan.refused.borrow_mut().insert(k, e.to_string());
                    }
                }
            }
            return self
                .answered(plan, &key)?
                .ok_or_else(|| Error::new("a subquery's answer was not foreseen"));
        }
        self.keep_answer(plan, key, r.clone(), false)?;
        Ok(r)
    }

    /// A subquery made for each row that asks it, made for `row`: its rows handed one at a time
    /// while `takes` takes the next, none made after, nothing kept for another row.
    fn made_for_row(
        &self,
        plan: &'a Plan<'q>,
        row: &[Value],
        computed: &Computed,
        takes: &mut dyn FnMut(&[Value]) -> Result<bool>,
    ) -> Result<Vec<Vec<Value>>> {
        let places = plan.around.as_ref().expect("a subquery reading around it");
        let mut values: Vec<Value> = places.iter().map(|&i| row[i].clone()).collect();
        for &a in &plan.lifted {
            values.push(computed.of(a).ok_or_else(|| {
                Error::new("an aggregate of the query around a subquery is not read here")
            })?);
        }
        let outer = Outer {
            columns: std::borrow::Cow::Borrowed(self.around_columns(plan)),
            values,
            kept: &plan.kept,
            clause: None,
            unseen: Vec::new(),
        };
        let cached = Cached {
            reads: self.asked.reads,
            kept: &plan.kept,
        };
        let asked = Asked {
            reads: &cached,
            answer_kept: true,
            ..self.asked
        };
        let mut taken = Taken {
            rows: Vec::new(),
            takes,
            more: true,
        };
        relations::made_each(
            asked,
            &plan.query,
            self.made,
            self.casings,
            Some(&outer),
            self.accrued,
            &mut taken,
        )?;
        Ok(taken.rows)
    }

    /// What a subquery made for each row that asks it gives `row`: an EXISTS its first row, a
    /// scalar subquery its first two, a comparison its rows until one decides it.
    fn value_for_row(
        &self,
        plan: &'a Plan<'q>,
        row: &[Value],
        frame: &Frame,
        computed: &Computed,
    ) -> Result<Value> {
        match &plan.asks {
            Asks::Exists { negated } => {
                let rows = self.made_for_row(plan, row, computed, &mut |_| Ok(false))?;
                Ok(Value::Bool(rows.is_empty() == *negated))
            }
            Asks::Array => {
                let rows = self.made_for_row(plan, row, computed, &mut |_| Ok(true))?;
                pipeline::array_of_rows(plan.first, rows.into_iter().map(|mut r| r.swap_remove(0)).collect())
            }
            Asks::Scalar => {
                let mut n = 0;
                let rows = self.made_for_row(plan, row, computed, &mut |_| {
                    n += 1;
                    Ok(n < 2)
                })?;
                match rows.as_slice() {
                    [] => Ok(Value::Null),
                    [one] => Ok(one[0].clone()),
                    _ => Err(Error::new(
                        "more than one row returned by a subquery used as an expression",
                    )),
                }
            }
            Asks::Row { left, op } => {
                let mut n = 0;
                let rows = self.made_for_row(plan, row, computed, &mut |_| {
                    n += 1;
                    Ok(n < 2)
                })?;
                row_answered(left, op, &rows, row, frame, computed)
            }
            Asks::Compared {
                left,
                op,
                any,
                negated,
            } => {
                let one: Box<dyn Fn(&[Value]) -> Result<Value>> = match left {
                    Expr::Tuple(lefts) => {
                        let xs = lefts
                            .iter()
                            .map(|x| pipeline::eval(x, row, frame, computed))
                            .collect::<Result<Vec<_>>>()?;
                        Box::new(move |r| rows_compared(op, &xs, lefts, &[r.to_vec()], *any))
                    }
                    _ => {
                        let x = pipeline::eval(left, row, frame, computed)?;
                        Box::new(move |r| {
                            pipeline::compared_each(
                                op,
                                x.clone(),
                                std::iter::once(r[0].clone()),
                                left,
                                *any,
                            )
                        })
                    }
                };
                let (mut decided, mut unknown) = (None, false);
                self.made_for_row(plan, row, computed, &mut |r| match one(r)? {
                    Value::Bool(b) if b == *any => {
                        decided = Some(b);
                        Ok(false)
                    }
                    Value::Bool(_) => Ok(true),
                    _ => {
                        unknown = true;
                        Ok(true)
                    }
                })?;
                let v = match decided {
                    Some(b) => Value::Bool(b),
                    None if unknown => Value::Null,
                    None => Value::Bool(!any),
                };
                Ok(match negated {
                    true => not(v),
                    false => v,
                })
            }
        }
    }

    /// The answer kept for a set of values, read back where it was written.
    fn answered(&self, plan: &Plan, key: &str) -> Result<Option<Rc<Returned>>> {
        if let Some(r) = plan.by_values.borrow().get(key) {
            return Ok(Some(r.clone()));
        }
        if let Some(e) = plan.refused.borrow().get(key) {
            return Err(Error::new(e.clone()));
        }
        let written = plan.written.borrow();
        let (Some(run), Some(&(at, n))) = (&written.run, written.at.get(key)) else {
            return Ok(None);
        };
        Ok(Some(Returned::of_rows(run.read_at(at, n)?)))
    }

    /// The subquery made for a set of values: its last step run for them, where its statement is
    /// read once a round; else its statement made for them.
    fn answer_for(&self, plan: &'a Plan<'q>, values: Vec<Value>) -> Result<Rc<Returned>> {
        let outer = Outer {
            columns: std::borrow::Cow::Borrowed(self.around_columns(plan)),
            values,
            kept: &plan.kept,
            clause: None,
            unseen: Vec::new(),
        };
        // A FROM read once a round is read from the file; one made for each set of values from what
        // its first making read.
        let cached = Cached {
            reads: self.asked.reads,
            kept: &plan.kept,
        };
        if let Some(readied) = self.ready(plan)? {
            let reads: &dyn Reads = match readied.ready.reads_once() {
                true => self.asked.reads,
                false => &cached,
            };
            let asked = Asked {
                reads,
                answer_kept: true,
                ..self.asked
            };
            let m = readied.ready.run(asked, Some(&outer), self.accrued, None)?;
            return Returned::of(&plan.asks, m);
        }
        let asked = Asked {
            reads: &cached,
            answer_kept: true,
            ..self.asked
        };
        // Its steps named as its first making named them, so what an earlier row kept is found.
        let (m, _) = relations::named_alike(&plan.kept, || {
            relations::made_by(asked, &plan.query, self.made, self.casings, Some(&outer), self.accrued)
        })?;
        Returned::of(&plan.asks, m)
    }

    /// The columns of the query around a subquery reading it, as the subquery reads them.
    fn around_columns(&self, plan: &'a Plan<'q>) -> &'a [Col] {
        plan.around_columns.get_or_init(|| {
            let places = plan.around.as_ref().expect("a subquery reading around it");
            places
                .iter()
                .map(|&i| &self.columns[i])
                .chain(&plan.lifted_columns)
                .map(relations::marked)
                .collect()
        })
    }

    /// The query around a subquery as it reads it, before any row gives it values.
    fn outer_unvalued(&self, plan: &'a Plan<'q>) -> Outer<'a> {
        let columns = self.around_columns(plan);
        Outer {
            columns: std::borrow::Cow::Borrowed(columns),
            values: vec![Value::Null; columns.len()],
            kept: &plan.kept,
            clause: None,
            unseen: Vec::new(),
        }
    }

    /// A subquery's last step read off its text, once a round; none where its statement is not
    /// read so.
    fn ready(&self, plan: &'a Plan<'q>) -> Result<Option<Rc<Readied<'a>>>> {
        let at = plan as *const Plan<'q>;
        if let Some(r) = self.ready.borrow().get(&at) {
            return Ok(r.clone());
        }
        let outer = self.outer_unvalued(plan);
        let asked = Asked {
            answer_kept: true,
            ..self.asked
        };
        if plan.read.get().is_none() {
            let once = relations::Once::of(
                asked,
                &plan.query,
                self.made,
                self.casings,
                &outer,
                self.accrued,
            )?;
            let _ = plan.read.set(once);
        }
        let readied = match plan.read.get() {
            Some(Some(once)) => {
                let ready = once.ready(asked, &outer, self.accrued)?;
                let joined = match plan.joinable {
                    true => ready.joined(self.asked.release),
                    false => None,
                };
                Some(Rc::new(Readied {
                    ready,
                    joined,
                    met: RefCell::new(None),
                }))
            }
            _ => None,
        };
        self.ready.borrow_mut().insert(at, readied.clone());
        Ok(readied)
    }

    /// An EXISTS's subquery read off its text, where it is read as the join it is.
    fn joining(&self, plan: &'a Plan<'q>) -> Result<Option<Rc<Readied<'a>>>> {
        if !plan.joinable {
            return Ok(None);
        }
        Ok(self.ready(plan)?.filter(|r| r.joined.is_some()))
    }

    /// Where an EXISTS is read as the join it is: whether a row of its subquery meets the row
    /// asking; none where it is not read so, or where its rows passed the room and none it holds
    /// meets this row.
    fn exists(&self, plan: &'a Plan<'q>, row: &[Value]) -> Result<Option<bool>> {
        let Some(readied) = self.joining(plan)? else {
            return Ok(None);
        };
        let joined = readied.joined.as_ref().expect("read as a join");
        let places = plan.around.as_ref().expect("a subquery reading around it");
        let values: Vec<Value> = places.iter().map(|&i| row[i].clone()).collect();
        let Some(tie) = readied.ready.joined_values(joined, self.asked, &values)? else {
            return Ok(Some(false));
        };
        let key = keys_of(&tie);
        // Unread until now, as an EXISTS no row may ask is: read as the first row asks it, keys
        // first or the rows placed first as the step priced them. Past the room, the rows placed
        // have their truth found ahead; the keys held first are cut on their hash, this row
        // answered as they were read and the rows passing after it cut beside them.
        if readied.met.borrow().is_none() {
            if self.placed.borrow().is_some() {
                self.foresee_one(plan, &readied)?;
            } else {
                let cuts = self.cuttable.get() && self.cut.borrow().is_none();
                let (met, parts, found) =
                    self.theirs_asked(plan, &readied, cuts, Some((&key, &values)), &[])?;
                let past = met.past;
                *readied.met.borrow_mut() = Some(met);
                if let Some(theirs) = parts {
                    *self.cut.borrow_mut() = Some(Cut {
                        past: Past {
                            plan,
                            readied: readied.clone(),
                        },
                        asking: theirs.like(),
                        cutting: Cutting::Hashed(theirs),
                    });
                }
                if past {
                    return Ok(Some(found));
                }
            }
        }
        let met = readied.met.borrow();
        let met = met.as_ref().expect("met");
        if met.ahead.is_some() {
            let k = reading_key(&key, &values, joined.by_pairs());
            return Ok(met.reading.get(&k).copied());
        }
        let ready = &readied.ready;
        let met_here = met.meets(&key, joined.by_pairs(), &mut |r| {
            ready.pair_holds(joined, self.asked, r, &values)
        })?;
        Ok(match met.past {
            true => met_here.then_some(true),
            false => Some(met_here),
        })
    }

    /// An EXISTS's subquery's rows, read as the join it is: held where the room holds them. Where
    /// they pass it and the step's rows are read ahead (`ahead`), the rest cut on their keys' hash,
    /// each written once, to be read back once with the part of the step's rows of those hashes.
    fn theirs(
        &self,
        plan: &'a Plan<'q>,
        readied: &Readied<'a>,
        ahead: bool,
    ) -> Result<(Met, Option<super::spill::Parts>)> {
        let (met, parts, _) = self.theirs_asked(plan, readied, ahead, None, &[])?;
        Ok((met, parts))
    }

    /// `theirs`, read as a row asks it (`asking`: the keys of the row's ties and its values): with
    /// whether a row of the subquery meets that row, held or not; its rows those `within` keeps.
    fn theirs_asked(
        &self,
        plan: &'a Plan<'q>,
        readied: &Readied<'a>,
        ahead: bool,
        asking: Option<(&[Key], &[Value])>,
        within: &[Expr],
    ) -> Result<(Met, Option<super::spill::Parts>, bool)> {
        let joined = readied.joined.as_ref().expect("read as a join");
        let ready = &readied.ready;
        let by_pairs = joined.by_pairs();
        let outer = self.outer_unvalued(plan);
        let asked = Asked {
            answer_kept: true,
            ..self.asked
        };
        let mut met = Met::default();
        let mut held = crate::room::holding(0);
        let mut parts: Option<super::spill::Parts> = None;
        let (mut n, mut bytes, mut held_bytes) = (0u64, 0u64, 0u64);
        let most = std::cell::Cell::new(None);
        let mut found = false;
        ready.joined_rows(joined, asked, &outer, self.accrued, &most, within, &mut |tie, row| {
            let w = super::spill::row_width(&tie) + super::spill::row_width(&row);
            n += 1;
            bytes += w;
            let key = keys_of(&tie);
            if let Some((k, values)) = asking {
                found = found
                    || key.as_slice() == k
                        && (!by_pairs || ready.pair_holds(joined, self.asked, &row, values)?);
            }
            if parts.is_none() {
                if met.past {
                    return Ok(());
                }
                let h = met.width(&key, &row, by_pairs);
                if held.fits(h) {
                    held_bytes += h;
                    met.hold(key, row, by_pairs);
                    return Ok(());
                }
                met.past = true;
                if !ahead {
                    return Ok(());
                }
                // The rows to come cut into parts each of which fits half the room the rows held
                // leave once let go, as a join's batches are.
                let room = crate::room::current();
                let free = room.as_ref().map_or(u64::MAX, |r| r.free_bytes()) + held_bytes;
                let most_parts = room
                    .as_ref()
                    .map_or(1, |r| r.sizes().bytes / (2 * crate::cut::PAGE as u64))
                    .max(8);
                let count = match most.get() {
                    Some(m) => {
                        let to_come = m.saturating_sub(n - 1).saturating_mul(bytes / n);
                        to_come / free.max(super::spill::CHUNK).div_ceil(2) + 1
                    }
                    None => PARTS_UNKNOWN,
                };
                parts = Some(super::spill::Parts::of_count(
                    0,
                    u64::MAX,
                    count.min(most_parts),
                ));
            }
            let mut out = tie;
            out.extend(row);
            parts
                .as_ref()
                .expect("parts")
                .push(pipeline::parted::key_hash(&key, 0), out)
        })?;
        plan.kept.let_go_around();
        met.held = Some(held);
        Ok((met, parts, found))
    }

    /// One part of an EXISTS's rows met with the part of the step's rows that asks of the same
    /// hashes: its rows held and the step's read back, each one's truth found; where its rows pass
    /// the room, both parts cut again on their hashes.
    fn meet_part(
        &self,
        readied: &Readied<'a>,
        theirs: super::spill::Run,
        ours: super::spill::Run,
        (lo, hi): (u64, u64),
        cut: u32,
        bits: &mut [u64],
    ) -> Result<()> {
        if ours.len() == 0 || theirs.len() == 0 {
            return Ok(());
        }
        let joined = readied.joined.as_ref().expect("read as a join");
        let ready = &readied.ready;
        let (k, by_pairs) = (joined.ties(), joined.by_pairs());
        let free = crate::room::current()
            .map_or(u64::MAX, |r| r.free_bytes())
            .max(super::spill::CHUNK);
        if theirs.total() > free && cut < CUTS && hi > lo {
            let n = theirs.total() / free.div_ceil(2) + 1;
            let again = super::spill::Parts::of_count(lo, hi, n);
            let asking = again.like();
            theirs.each_chunk(&mut |c| {
                for r in c {
                    again.push(pipeline::parted::key_hash(&keys_of(&r[..k]), 0), r)?;
                }
                Ok(())
            })?;
            ours.each_chunk(&mut |c| {
                for r in c {
                    asking.push(pipeline::parted::key_hash(&keys_of(&r[1..1 + k]), 0), r)?;
                }
                Ok(())
            })?;
            drop((theirs, ours));
            let theirs = again.into_parts(hi)?;
            let ours = asking.into_parts(hi)?;
            for ((lo, hi, t), (_, _, o)) in theirs.into_iter().zip(ours) {
                self.meet_part(readied, t, o, (lo, hi), cut + 1, bits)?;
            }
            return Ok(());
        }
        let mut met = Met {
            held: Some(crate::room::holding(theirs.total())),
            ..Met::default()
        };
        theirs.each_chunk(&mut |c| {
            for mut r in c {
                let row = r.split_off(k);
                met.hold(keys_of(&r), row, by_pairs);
            }
            Ok(())
        })?;
        drop(theirs);
        ours.each_chunk(&mut |c| {
            for r in c {
                let Value::Int(seq) = r[0] else {
                    continue;
                };
                let seq = seq as usize;
                let values = &r[1 + k..];
                let found = met.meets(&keys_of(&r[1..1 + k]), by_pairs, &mut |h| {
                    ready.pair_holds(joined, self.asked, h, values)
                })?;
                if found {
                    bits[seq / 64] |= 1 << (seq % 64);
                }
            }
            Ok(())
        })
    }

    /// An answer kept for the rows that ask for its values again, where the room has room for it;
    /// past it, written where nothing could make it again, else made again for each that asks.
    fn keep_answer(&self, plan: &Plan, key: String, r: Rc<Returned>, must: bool) -> Result<()> {
        if crate::room::current().is_none_or(|room| !room.over()) {
            plan.by_values.borrow_mut().insert(key, r);
            return Ok(());
        }
        if !must {
            return Ok(());
        }
        let mut written = plan.written.borrow_mut();
        let w = &mut *written;
        let run = w.run.get_or_insert_with(Run::past);
        let rows = match &r.past {
            Some(p) => p.all()?,
            None => r.rows.clone(),
        };
        let at = run.write_at(&rows)?;
        w._held
            .get_or_insert_with(|| crate::room::holding(0))
            .more(key.len() as u64 + 12);
        w.at.insert(key, (at, rows.len() as u32));
        Ok(())
    }
}

/// A query cut to its first row: LIMIT 1 where it has no LIMIT, or one of a positive count, its
/// OFFSET kept; as it is under FETCH or a locking clause, or any other LIMIT.
fn first_row(q: std::borrow::Cow<'_, Query>) -> std::borrow::Cow<'_, Query> {
    use sqlparser::ast::{LimitClause, Value as Literal};
    let one = || Expr::Value(Literal::Number("1".into(), false).into());
    let counts = |limit: &Option<Expr>| match limit {
        None => true,
        Some(Expr::Value(v)) => match &v.value {
            Literal::Number(n, _) => n.parse::<u64>().is_ok_and(|n| n >= 1),
            Literal::Null => true,
            _ => false,
        },
        Some(_) => false,
    };
    let cut = match &q.limit_clause {
        _ if q.fetch.is_some() || !q.locks.is_empty() => return q,
        None => LimitClause::LimitOffset {
            limit: Some(one()),
            offset: None,
            limit_by: Vec::new(),
        },
        Some(LimitClause::LimitOffset {
            limit,
            offset,
            limit_by,
        }) if limit_by.is_empty() && counts(limit) => LimitClause::LimitOffset {
            limit: Some(one()),
            offset: offset.clone(),
            limit_by: Vec::new(),
        },
        Some(_) => return q,
    };
    let mut q = q.into_owned();
    q.limit_clause = Some(cut);
    std::borrow::Cow::Owned(q)
}

/// A query whose last step is a SELECT: as it is where its body is one, else a SELECT of every
/// column of it, so that its rows come to its reader one at a time.
fn one_select(q: std::borrow::Cow<'_, Query>) -> Result<std::borrow::Cow<'_, Query>> {
    if matches!(q.body.as_ref(), SetExpr::Select(_)) {
        return Ok(q);
    }
    let text = format!("SELECT * FROM ({q}) AS \"*SELECT*\"");
    let parsed =
        sqlparser::parser::Parser::parse_sql(&sqlparser::dialect::PostgreSqlDialect {}, &text)?;
    match parsed.into_iter().next() {
        Some(sqlparser::ast::Statement::Query(s)) => Ok(std::borrow::Cow::Owned(*s)),
        _ => Err(Error::new(format!("{q} is not read as one SELECT"))),
    }
}

/// Whether a query is one SELECT 18.6 plans as a Result alone: no WITH, ORDER BY, grouping,
/// aggregate, window or DISTINCT, its FROM empty or derived tables each such a SELECT or a VALUES
/// list of one row.
fn bare(q: &Query) -> bool {
    let SetExpr::Select(s) = q.body.as_ref() else {
        return false;
    };
    let grouped = !matches!(&s.group_by, GroupByExpr::Expressions(g, _) if g.is_empty());
    let folds = s.projection.iter().any(|item| {
        sqlparser::ast::visit_expressions(item, |x| match x {
            Expr::Function(f)
                if f.over.is_some() || pipeline::is_aggregate(&pipeline::function_name(f)) =>
            {
                std::ops::ControlFlow::Break(())
            }
            _ => std::ops::ControlFlow::Continue(()),
        })
        .is_break()
    });
    let derived = |t: &sqlparser::ast::TableWithJoins| {
        t.joins.is_empty()
            && match &t.relation {
                TableFactor::Derived { subquery, .. } => match subquery.body.as_ref() {
                    SetExpr::Values(v) => v.rows.len() == 1 && subquery.with.is_none(),
                    _ => bare(subquery),
                },
                _ => false,
            }
    };
    q.with.is_none()
        && q.order_by.is_none()
        && !grouped
        && s.having.is_none()
        && s.distinct.is_none()
        && s.named_window.is_empty()
        && !folds
        && s.from.iter().all(derived)
}

/// What a subquery made for one row hands its rows to: each taken while `takes` says it takes the
/// next.
struct Taken<'t> {
    rows: Vec<Vec<Value>>,
    takes: &'t mut dyn FnMut(&[Value]) -> Result<bool>,
    more: bool,
}

impl relations::Taking for Taken<'_> {
    fn shape(&mut self, _: &[String], _: &[Option<ColumnType>]) -> Result<()> {
        Ok(())
    }

    fn row(&mut self, row: Vec<Value>) -> Result<()> {
        self.more = (self.takes)(&row)?;
        self.rows.push(row);
        Ok(())
    }

    fn more(&self) -> bool {
        self.more
    }
}

/// An EXISTS's query as PostgreSQL's planner reads it before it plans it (simplify_EXISTS_query):
/// one SELECT that folds nothing, makes no set, has no HAVING, OFFSET or locking clause, writes
/// nothing, and whose LIMIT cuts no row, read without its select list, its GROUP BY, WINDOW,
/// DISTINCT, ORDER BY and LIMIT; none where it is any other.
fn exists_read(q: &Query, release: u8, casings: &Casings) -> Option<Query> {
    let SetExpr::Select(s) = q.body.as_ref() else {
        return None;
    };
    if s.having.is_some() || !q.locks.is_empty() || q.for_clause.is_some() {
        return None;
    }
    if q.with
        .as_ref()
        .is_some_and(|w| w.cte_tables.iter().any(|c| relations::writes(&c.query)))
    {
        return None;
    }
    let GroupByExpr::Expressions(grouped, modifiers) = &s.group_by else {
        return None;
    };
    if !modifiers.is_empty()
        || grouped.iter().any(|g| {
            matches!(g, Expr::Rollup(_) | Expr::Cube(_) | Expr::GroupingSets(_))
        })
    {
        return None;
    }
    let items = s.projection.iter().filter_map(|i| match i {
        SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => Some(e),
        _ => None,
    });
    let sorted = match q.order_by.as_ref().map(|o| &o.kind) {
        Some(OrderByKind::Expressions(os)) => os.iter().map(|o| &o.expr).collect(),
        _ => Vec::new(),
    };
    if items.chain(sorted).any(pipeline::folds_or_makes_sets)
        || !pipeline::cuts_no_row(q, release, casings)
    {
        return None;
    }
    let mut read = q.clone();
    read.order_by = None;
    read.limit_clause = None;
    read.fetch = None;
    if let SetExpr::Select(s) = read.body.as_mut() {
        s.projection = vec![SelectItem::UnnamedExpr(Expr::Value(
            sqlparser::ast::Value::Boolean(true).into(),
        ))];
        s.group_by = GroupByExpr::Expressions(Vec::new(), Vec::new());
        s.named_window = Vec::new();
        s.distinct = None;
    }
    // Its whole FROM a DISTINCT of one table's columns: repeats change no row's existence, so the
    // table itself is read under the derived table's name, nothing made to drop them.
    if let Some(table) = distinct_as_table(&read) {
        if let SetExpr::Select(s) = read.body.as_mut() {
            s.from[0].relation = table;
        }
    }
    Some(read)
}

/// Where an EXISTS's FROM is one derived table alone, `(SELECT DISTINCT cols FROM t) l`, its query
/// a DISTINCT of `t`'s columns each under its own name and nothing else (no WHERE, grouping,
/// order, limit, WITH, nor LATERAL or columns renamed), and every bare name the EXISTS reads one of
/// those columns: `t` under the name `l`. None for any other FROM.
fn distinct_as_table(q: &Query) -> Option<TableFactor> {
    use crate::catalog::ident;
    let SetExpr::Select(s) = q.body.as_ref() else {
        return None;
    };
    let [only] = s.from.as_slice() else {
        return None;
    };
    let TableFactor::Derived {
        lateral: false,
        subquery,
        alias: Some(alias),
        sample: None,
    } = &only.relation
    else {
        return None;
    };
    if !only.joins.is_empty() || !alias.columns.is_empty() {
        return None;
    }
    let d = subquery.as_ref();
    if d.with.is_some()
        || d.order_by.is_some()
        || d.limit_clause.is_some()
        || d.fetch.is_some()
        || !d.locks.is_empty()
    {
        return None;
    }
    let SetExpr::Select(ds) = d.body.as_ref() else {
        return None;
    };
    let ungrouped = matches!(&ds.group_by, GroupByExpr::Expressions(g, m) if g.is_empty() && m.is_empty());
    if !matches!(ds.distinct, Some(sqlparser::ast::Distinct::Distinct))
        || ds.selection.is_some()
        || ds.having.is_some()
        || ds.qualify.is_some()
        || ds.into.is_some()
        || !ds.named_window.is_empty()
        || !ungrouped
    {
        return None;
    }
    let [inner] = ds.from.as_slice() else {
        return None;
    };
    if !inner.joins.is_empty() || !matches!(inner.relation, TableFactor::Table { args: None, .. }) {
        return None;
    }
    let mut names = Vec::new();
    for item in &ds.projection {
        let (e, named) = match item {
            SelectItem::UnnamedExpr(e) => (e, None),
            SelectItem::ExprWithAlias { expr, alias } => (expr, Some(ident(alias))),
            _ => return None,
        };
        let name = match e {
            Expr::Identifier(i) => ident(i),
            Expr::CompoundIdentifier(p) => ident(p.last()?),
            _ => return None,
        };
        if named.is_some_and(|n| n != name) {
            return None;
        }
        names.push(name);
    }
    // A bare name the derived table does not give could mean another of `t`'s columns.
    let bare = sqlparser::ast::visit_expressions(q, |e| match e {
        Expr::Identifier(i) if !names.contains(&ident(i)) => std::ops::ControlFlow::Break(()),
        _ => std::ops::ControlFlow::Continue(()),
    });
    if bare.is_break() {
        return None;
    }
    let mut table = inner.relation.clone();
    if let TableFactor::Table { alias: a, .. } = &mut table {
        *a = Some(alias.clone());
    }
    Some(table)
}

/// A set of values, as answers are kept by.
fn values_key(values: &[Value]) -> String {
    values
        .iter()
        .map(|v| format!("{v:?}"))
        .collect::<Vec<_>>()
        .join("\0")
}

/// A truth's negation, NULL staying NULL.
fn not(v: Value) -> Value {
    match v {
        Value::Bool(b) => Value::Bool(!b),
        other => other,
    }
}

/// Whether an = between values of two types holds exactly where their keys are one.
fn keyed_alike(a: Option<ColumnType>, b: Option<ColumnType>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => {
            (a.is_integer() && b.is_integer())
                || matches!((a, b), (ColumnType::Text(_), ColumnType::Text(_)))
                || (a == b && a == ColumnType::Uuid)
        }
        _ => false,
    }
}

/// Whether a query's `k`th column is a literal of no type wherever it is made: a quoted string or
/// NULL, in each arm of a set operation and each row of a VALUES.
fn untyped_output(q: &Query, k: usize) -> bool {
    fn bare(e: &Expr) -> bool {
        matches!(e, Expr::Value(v) if matches!(
            v.value,
            sqlparser::ast::Value::SingleQuotedString(_) | sqlparser::ast::Value::Null
        ))
    }
    fn of(s: &SetExpr, k: usize) -> bool {
        match s {
            SetExpr::Select(s) if !s.projection.iter().any(|i| {
                matches!(i, SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(..))
            }) =>
            {
                match s.projection.get(k) {
                    Some(SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. }) => bare(e),
                    _ => false,
                }
            }
            SetExpr::SetOperation { left, right, .. } => of(left, k) && of(right, k),
            SetExpr::Values(v) => v.rows.iter().all(|r| r.get(k).is_some_and(bare)),
            SetExpr::Query(q) => of(&q.body, k),
            _ => false,
        }
    }
    of(&q.body, k)
}

/// The operator a value, or each field of a row, meets a subquery's column by, as 18.6's parser
/// finds it before any row: a form of it taking the two types, yielding a truth; over two fields or
/// more, one an index's ordering or equality reads. A field the step's columns do not type alone is
/// left to the rows.
fn operators_taken(
    op: &BinaryOperator,
    lefts: &[&Expr],
    types: &[Option<ColumnType>],
    columns: &[super::typed::TypedColumn],
    release: u8,
) -> Result<()> {
    for (k, (left, ty)) in lefts.iter().zip(types).enumerate() {
        if pipeline::typed_on(left, columns, release).is_err() {
            continue;
        }
        let name = format!("\u{3}{k}");
        let mut beside = columns.to_vec();
        beside.push((None, name.clone(), *ty));
        let (left, right) = (
            Box::new((*left).clone()),
            Box::new(Expr::Identifier(sqlparser::ast::Ident::new(name))),
        );
        let like = |negated| (left.clone(), negated, right.clone());
        let met = match op {
            BinaryOperator::PGLikeMatch | BinaryOperator::PGNotLikeMatch => {
                let (expr, negated, pattern) = like(*op == BinaryOperator::PGNotLikeMatch);
                Expr::Like { negated, any: false, expr, pattern, escape_char: None }
            }
            BinaryOperator::PGILikeMatch | BinaryOperator::PGNotILikeMatch => {
                let (expr, negated, pattern) = like(*op == BinaryOperator::PGNotILikeMatch);
                Expr::ILike { negated, any: false, expr, pattern, escape_char: None }
            }
            _ => Expr::BinaryOp { left, op: op.clone(), right },
        };
        let yields = pipeline::typed_on(&met, &beside, release)?
            .get(&(&met as *const Expr))
            .copied();
        if let Some(t) = yields.filter(|&t| t != ColumnType::Boolean) {
            return Err(Error::coded(
                "42804",
                format!(
                    "row comparison operator must yield type boolean, not type {}",
                    super::typed::type_name(t)
                ),
            ));
        }
    }
    let ordered = matches!(
        op,
        BinaryOperator::Eq
            | BinaryOperator::NotEq
            | BinaryOperator::Lt
            | BinaryOperator::LtEq
            | BinaryOperator::Gt
            | BinaryOperator::GtEq
    ) || ["~<~", "~<=~", "~>=~", "~>~"].contains(&op.to_string().as_str());
    if lefts.len() > 1 && !ordered {
        return Err(Error::coded(
            "0A000",
            format!(
                "could not determine interpretation of row comparison operator {op}\nHINT:  Row \
                 comparison operators must be associated with btree operator families."
            ),
        ));
    }
    Ok(())
}

/// A row compared with each row a subquery returned, by = or <>, field by field: true where one (or
/// each) holds, NULL where none (or not every one) holds and one compared NULL.
fn rows_compared(
    op: &BinaryOperator,
    xs: &[Value],
    lefts: &[Expr],
    rows: &[Vec<Value>],
    any: bool,
) -> Result<Value> {
    if !matches!(op, BinaryOperator::Eq | BinaryOperator::NotEq) {
        return Err(Error::new(format!(
            "a row compared by {op} with a subquery is not read"
        )));
    }
    let mut unknown = false;
    for r in rows {
        let mut row = Some(true);
        for ((x, left), v) in xs.iter().zip(lefts).zip(r) {
            match pipeline::compared_each(
                &BinaryOperator::Eq,
                x.clone(),
                std::iter::once(v.clone()),
                left,
                true,
            )? {
                Value::Bool(false) => {
                    row = Some(false);
                    break;
                }
                Value::Bool(true) => {}
                _ => row = None,
            }
        }
        if *op == BinaryOperator::NotEq {
            row = row.map(|b| !b);
        }
        match row {
            Some(true) if any => return Ok(Value::Bool(true)),
            Some(false) if !any => return Ok(Value::Bool(false)),
            None => unknown = true,
            _ => {}
        }
    }
    Ok(match unknown {
        true => Value::Null,
        false => Value::Bool(!any),
    })
}

/// A row compared by `op` with a subquery's `rows`: NULL where there are none, its one row
/// compared as 18.6 compares two rows, refused where there are more.
fn row_answered(
    left: &Expr,
    op: &BinaryOperator,
    rows: &[Vec<Value>],
    row: &[Value],
    frame: &Frame,
    computed: &Computed,
) -> Result<Value> {
    let Some(r) = rows.first() else {
        return Ok(Value::Null);
    };
    let lefts = pipeline::cast_row_parts(left).ok_or_else(|| Error::new(format!("{left} is no row")))??;
    let xs = lefts
        .iter()
        .map(|x| pipeline::eval(x, row, frame, computed))
        .collect::<Result<Vec<_>>>()?;
    if rows.len() > 1 {
        return Err(Error::new(
            "more than one row returned by a subquery used as an expression",
        ));
    }
    let pair = |op: &BinaryOperator, i: usize| {
        pipeline::compared_each(op, xs[i].clone(), std::iter::once(r[i].clone()), lefts[i], true)
    };
    match op {
        // `=` every pair, `<>` any.
        BinaryOperator::Eq | BinaryOperator::NotEq => {
            let all = *op == BinaryOperator::Eq;
            let mut unknown = false;
            for i in 0..xs.len() {
                match pair(op, i)? {
                    Value::Bool(b) if b != all => return Ok(Value::Bool(b)),
                    Value::Bool(_) => {}
                    _ => unknown = true,
                }
            }
            Ok(match unknown {
                true => Value::Null,
                false => Value::Bool(all),
            })
        }
        // An ordering by the first pair not equal, NULL at a pair holding a NULL before it.
        _ => {
            for i in 0..xs.len() {
                if xs[i].is_null() || r[i].is_null() {
                    return Ok(Value::Null);
                }
                if i + 1 < xs.len() && matches!(pair(&BinaryOperator::Eq, i)?, Value::Bool(true)) {
                    continue;
                }
                return pair(op, i);
            }
            Ok(Value::Null)
        }
    }
}

impl pipeline::Subqueries for Subs<'_, '_> {
    fn value(&self, e: &Expr, row: &[Value], frame: &Frame, computed: &Computed) -> Result<Value> {
        let plan = self
            .plans
            .plans
            .get(&(e as *const Expr))
            .ok_or_else(|| Error::new(format!("{e} is not read here")))?;
        if plan.each_row {
            return self.value_for_row(plan, row, frame, computed);
        }
        if let Asks::Exists { negated } = &plan.asks {
            if let Some(found) = self.exists(plan, row)? {
                return Ok(Value::Bool(found != *negated));
            }
        }
        let returned = self.returned(plan, row, computed)?;
        let rows = &returned.rows;
        match &plan.asks {
            Asks::Array => {
                let mut values: Vec<Value> = rows.iter().map(|r| r[0].clone()).collect();
                if let Some(past) = &returned.past {
                    past.each_chunk(&mut |c| {
                        values.extend(c.into_iter().map(|mut r| r.swap_remove(0)));
                        Ok(())
                    })?;
                }
                pipeline::array_of_rows(plan.first, values)
            }
            Asks::Scalar => match rows.as_slice() {
                [] => Ok(Value::Null),
                [r] => Ok(r[0].clone()),
                _ => Err(Error::new(
                    "more than one row returned by a subquery used as an expression",
                )),
            },
            Asks::Exists { negated } => Ok(Value::Bool(returned.is_empty() == *negated)),
            Asks::Row { left, op } => row_answered(left, op, rows, row, frame, computed),
            Asks::Compared {
                left,
                op,
                any,
                negated,
            } => {
                let v = match left {
                    Expr::Tuple(lefts) => {
                        let xs = lefts
                            .iter()
                            .map(|x| pipeline::eval(x, row, frame, computed))
                            .collect::<Result<Vec<_>>>()?;
                        // Its rows' keys where every field keys alike: a row of no NULL found among
                        // them, or among none where no row holds a NULL; else compared row by row.
                        let keyed = (*op == BinaryOperator::Eq
                            && *any
                            && lefts.len() == plan.types.len()
                            && lefts.iter().zip(&plan.types).all(|(l, &t)| {
                                keyed_alike(frame.types.get(&(l as *const Expr)).copied(), t)
                            })
                            && !xs.iter().any(Value::is_null))
                        .then(|| returned.keys(lefts.len()))
                        .flatten();
                        match keyed {
                            Some((keys, _)) if keys.contains(&keys_of(&xs)) => Value::Bool(true),
                            Some((_, false)) => Value::Bool(false),
                            _ => returned
                                .compared(*any, &mut |c| rows_compared(op, &xs, lefts, c, *any))?,
                        }
                    }
                    _ => {
                        let x = pipeline::eval(left, row, frame, computed)?;
                        let left_type = frame.types.get(&(*left as *const Expr)).copied();
                        let keyed = (*op == BinaryOperator::Eq
                            && *any
                            && keyed_alike(left_type, plan.first))
                        .then(|| returned.keys(1))
                        .flatten();
                        if let Some((keys, nulls)) = keyed {
                            match () {
                                _ if returned.is_empty() => Value::Bool(false),
                                _ if x.is_null() => Value::Null,
                                _ if keys.contains(&[pipeline::key(&x)]) => Value::Bool(true),
                                _ if nulls => Value::Null,
                                _ => Value::Bool(false),
                            }
                        } else {
                            returned.compared(*any, &mut |c| {
                                pipeline::compared_each(
                                    op,
                                    x.clone(),
                                    c.iter().map(|r| r[0].clone()),
                                    left,
                                    *any,
                                )
                            })?
                        }
                    }
                };
                Ok(match negated {
                    true => not(v),
                    false => v,
                })
            }
        }
    }
}

/// A query's LIMIT and FETCH FIRST counts and its OFFSET, each with the clause PostgreSQL names it
/// by.
pub(super) fn counts(q: &Query) -> impl Iterator<Item = (&Expr, &'static str)> {
    let (limit, offset) = match &q.limit_clause {
        Some(sqlparser::ast::LimitClause::LimitOffset { limit, offset, .. }) => {
            (limit.as_ref(), offset.as_ref().map(|o| &o.value))
        }
        _ => (None, None),
    };
    let fetch = q.fetch.as_ref().and_then(|f| f.quantity.as_ref());
    limit
        .into_iter()
        .chain(fetch)
        .map(|e| (e, "LIMIT"))
        .chain(offset.map(|e| (e, "OFFSET")))
}

/// Whether a question holds a subquery: in an expression of any of its steps, its LIMIT and OFFSET
/// among them, or as a LATERAL subquery in a FROM.
pub(super) fn held(q: &Query) -> bool {
    fn expr(e: &Expr) -> bool {
        let mut found = Vec::new();
        pipeline::subqueries_in(e, &mut found);
        !found.is_empty()
    }
    fn factor(t: &TableFactor) -> bool {
        match t {
            TableFactor::Derived { lateral: true, .. } => true,
            TableFactor::Derived { subquery, .. } => held(subquery),
            TableFactor::NestedJoin {
                table_with_joins, ..
            } => {
                factor(&table_with_joins.relation)
                    || table_with_joins.joins.iter().any(|j| factor(&j.relation))
            }
            _ => false,
        }
    }
    fn body(b: &SetExpr) -> bool {
        match b {
            SetExpr::Select(s) => {
                s.projection.iter().any(|i| match i {
                    SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                        expr(e)
                    }
                    _ => false,
                }) || s.selection.as_ref().is_some_and(expr)
                    || s.having.as_ref().is_some_and(expr)
                    || matches!(&s.group_by, GroupByExpr::Expressions(g, _) if g.iter().any(expr))
                    || s.from.iter().any(|t| {
                        factor(&t.relation)
                            || t.joins.iter().any(|j| {
                                factor(&j.relation)
                                    || relations::join_on(&j.join_operator).is_some_and(expr)
                            })
                    })
            }
            SetExpr::Query(q) => held(q),
            SetExpr::SetOperation { left, right, .. } => body(left) || body(right),
            _ => false,
        }
    }
    q.with
        .as_ref()
        .is_some_and(|w| w.cte_tables.iter().any(|c| held(&c.query)))
        || body(&q.body)
        || matches!(
            q.order_by.as_ref().map(|o| &o.kind),
            Some(OrderByKind::Expressions(os)) if os.iter().any(|o| expr(&o.expr))
        )
        || counts(q).any(|(e, _)| expr(e))
}

/// The subqueries an expression read after its step groups holds, those inside an aggregate's
/// arguments read on each row before it.
fn on_groups<'q>(e: &'q Expr, after: &mut Vec<&'q Expr>, before: &mut Vec<&'q Expr>) {
    match e {
        Expr::Function(f)
            if f.over.is_none()
                && (pipeline::is_aggregate(&pipeline::function_name(f))
                    || !f.within_group.is_empty()) =>
        {
            pipeline::subqueries_in(e, before)
        }
        e if pipeline::is_subquery(e) => {
            if let Expr::InSubquery { expr, .. }
            | Expr::AnyOp { left: expr, .. }
            | Expr::AllOp { left: expr, .. }
            | Expr::BinaryOp { left: expr, .. } = e
            {
                on_groups(expr, after, before);
            }
            after.push(e);
        }
        e => {
            let mut parts = pipeline::parts_of(e);
            if parts.is_empty() {
                parts = super::collate::children(e);
            }
            for p in parts {
                on_groups(p, after, before);
            }
        }
    }
}

/// The name of the column the `k`th aggregate of the query around a subquery is handed to it as,
/// one no query can write.
fn handed_name(k: usize) -> String {
    format!("\u{e}around{k}")
}

/// The subqueries an expression holds that its step reads on each group.
pub(super) fn read_on_groups(e: &Expr) -> Vec<&Expr> {
    let (mut after, mut before) = (Vec::new(), Vec::new());
    on_groups(e, &mut after, &mut before);
    after
}

/// The query a subquery expression asks.
pub(super) fn asked_query(e: &Expr) -> Option<&Query> {
    match e {
        Expr::Subquery(q)
        | Expr::Exists { subquery: q, .. }
        | Expr::InSubquery { subquery: q, .. } => Some(q),
        Expr::AnyOp { right, .. } | Expr::AllOp { right, .. } => match right.as_ref() {
            Expr::Subquery(q) => Some(q),
            _ => None,
        },
        _ => match pipeline::row_and_subquery(e) {
            Some((_, _, Expr::Subquery(q))) => Some(q),
            _ => None,
        },
    }
}

/// The aggregates a subquery's own clauses call over the query around it alone, which that query
/// computes on each of its groups and hands the subquery, as PostgreSQL's parser gives an aggregate
/// to the query its columns are of: each column it reads qualified by a name `around` gives a
/// relation of that query, and by none of the subquery's FROM. In the order its words hold them.
pub(super) fn lifted<'q>(q: &'q Query, around: &dyn Fn(&str, &str) -> bool) -> Vec<&'q Expr> {
    let SetExpr::Select(s) = q.body.as_ref() else {
        return Vec::new();
    };
    let mut own: Vec<String> = Vec::new();
    from_names(&s.from, &mut own);
    let mut ons: Vec<&Expr> = Vec::new();
    for t in &s.from {
        for j in &t.joins {
            if let Some(sqlparser::ast::JoinConstraint::On(e)) = join_on(&j.join_operator) {
                ons.push(e);
            }
        }
    }
    let of_around = |e: &Expr| {
        let mut read = Vec::new();
        pipeline::columns_read(e, &mut read);
        !read.is_empty()
            && read.iter().all(|(q, n)| {
                q.as_deref().is_some_and(|q| {
                    let last = q.rsplit('.').next().unwrap_or(q);
                    !own.iter().any(|o| o == last) && around(q, n)
                })
            })
    };
    let mut roots: Vec<&Expr> = Vec::new();
    for item in &s.projection {
        if let SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } = item {
            roots.push(e);
        }
    }
    roots.extend(ons);
    roots.extend(s.selection.as_ref());
    if let GroupByExpr::Expressions(g, _) = &s.group_by {
        roots.extend(g);
    }
    roots.extend(s.having.as_ref());
    if let Some(OrderByKind::Expressions(os)) = q.order_by.as_ref().map(|o| &o.kind) {
        roots.extend(os.iter().map(|o| &o.expr));
    }
    let mut out = Vec::new();
    for r in roots {
        aggregates_of(r, &of_around, &mut out);
    }
    out
}

/// The aggregates an expression calls, a subquery's apart, that `keep` keeps.
fn aggregates_of<'q>(e: &'q Expr, keep: &dyn Fn(&Expr) -> bool, out: &mut Vec<&'q Expr>) {
    match e {
        Expr::Function(f)
            if f.over.is_none()
                && (pipeline::is_aggregate(&pipeline::function_name(f))
                    || !f.within_group.is_empty()) =>
        {
            if keep(e) {
                out.push(e);
            }
        }
        e => {
            let mut parts = pipeline::parts_of(e);
            if parts.is_empty() {
                parts = super::collate::children(e);
            }
            for p in parts {
                aggregates_of(p, keep, out);
            }
        }
    }
}

/// The names a FROM's relations go by, those of a parenthesized join with no alias among them.
fn from_names(from: &[sqlparser::ast::TableWithJoins], out: &mut Vec<String>) {
    for t in from {
        for f in std::iter::once(&t.relation).chain(t.joins.iter().map(|j| &j.relation)) {
            match f {
                TableFactor::NestedJoin {
                    table_with_joins,
                    alias: None,
                } => from_names(std::slice::from_ref(table_with_joins.as_ref()), out),
                f => out.extend(relation_name(f)),
            }
        }
    }
}

/// The names the relations of a query's own FROM go by, each arm's of a set operation.
fn query_names(q: &Query) -> Vec<String> {
    fn of_body(b: &SetExpr, out: &mut Vec<String>) {
        match b {
            SetExpr::Select(s) => from_names(&s.from, out),
            SetExpr::SetOperation { left, right, .. } => {
                of_body(left, out);
                of_body(right, out);
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    of_body(&q.body, &mut out);
    out
}

/// A subquery's query with each aggregate of the query around it written as the column it is
/// handed as: in its own clauses, and in a query inside it whose relations hide none of the
/// aggregate's.
struct Handing<'a, 'q> {
    lifted: &'a [&'q Expr],
    /// The names of each query's relations the walk is inside, the subquery's first.
    named: Vec<Vec<String>>,
}

impl sqlparser::ast::VisitorMut for Handing<'_, '_> {
    type Break = ();

    fn pre_visit_query(&mut self, q: &mut Query) -> std::ops::ControlFlow<()> {
        self.named.push(query_names(q));
        std::ops::ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, _: &mut Query) -> std::ops::ControlFlow<()> {
        self.named.pop();
        std::ops::ControlFlow::Continue(())
    }

    fn post_visit_expr(&mut self, e: &mut Expr) -> std::ops::ControlFlow<()> {
        let Some(k) = self.lifted.iter().position(|a| **a == *e) else {
            return std::ops::ControlFlow::Continue(());
        };
        let mut read = Vec::new();
        pipeline::columns_read(e, &mut read);
        let hidden = self.named.iter().skip(1).flatten().any(|n| {
            read.iter().any(|(q, _)| {
                q.as_deref()
                    .is_some_and(|q| q.rsplit('.').next().unwrap_or(q) == n)
            })
        });
        if !hidden {
            *e = Expr::Identifier(sqlparser::ast::Ident::with_quote('"', handed_name(k)));
        }
        std::ops::ControlFlow::Continue(())
    }
}

/// The name a FROM item goes by: its alias, or a table's own name.
fn relation_name(f: &TableFactor) -> Option<String> {
    match f {
        TableFactor::Table { alias: Some(a), .. }
        | TableFactor::Derived { alias: Some(a), .. }
        | TableFactor::Function { alias: Some(a), .. }
        | TableFactor::TableFunction { alias: Some(a), .. }
        | TableFactor::UNNEST { alias: Some(a), .. }
        | TableFactor::NestedJoin { alias: Some(a), .. } => Some(crate::catalog::ident(&a.name)),
        TableFactor::Table { name, .. } => {
            let n = crate::catalog::object_name(name);
            Some(n.rsplit('.').next().unwrap_or(&n).to_string())
        }
        _ => None,
    }
}

/// A join's constraint, where its kind has one.
fn join_on(j: &sqlparser::ast::JoinOperator) -> Option<&sqlparser::ast::JoinConstraint> {
    use sqlparser::ast::JoinOperator as J;
    match j {
        J::Join(c)
        | J::Inner(c)
        | J::Left(c)
        | J::LeftOuter(c)
        | J::Right(c)
        | J::RightOuter(c)
        | J::FullOuter(c)
        | J::CrossJoin(c) => Some(c),
        _ => None,
    }
}

/// Calls `f` on each subquery an expression holds outside any other.
pub(super) fn each_query_mut(e: &mut Expr, f: &mut dyn FnMut(&mut Query)) {
    use sqlparser::ast::{FunctionArg, FunctionArgExpr, FunctionArguments};
    match e {
        Expr::Subquery(q) | Expr::Exists { subquery: q, .. } => f(q),
        Expr::InSubquery { expr, subquery, .. } => {
            each_query_mut(expr, f);
            f(subquery);
        }
        Expr::BinaryOp { left, right, .. }
        | Expr::AnyOp { left, right, .. }
        | Expr::AllOp { left, right, .. }
        | Expr::IsDistinctFrom(left, right)
        | Expr::IsNotDistinctFrom(left, right)
        | Expr::Like {
            expr: left,
            pattern: right,
            ..
        }
        | Expr::ILike {
            expr: left,
            pattern: right,
            ..
        } => {
            each_query_mut(left, f);
            each_query_mut(right, f);
        }
        Expr::UnaryOp { expr, .. }
        | Expr::Nested(expr)
        | Expr::Cast { expr, .. }
        | Expr::Collate { expr, .. }
        | Expr::IsNull(expr)
        | Expr::IsNotNull(expr)
        | Expr::IsTrue(expr)
        | Expr::IsNotTrue(expr)
        | Expr::IsFalse(expr)
        | Expr::IsNotFalse(expr)
        | Expr::IsUnknown(expr)
        | Expr::IsNotUnknown(expr)
        | Expr::IsNormalized { expr, .. }
        | Expr::IsJson { expr, .. } => each_query_mut(expr, f),
        Expr::InList { expr, list, .. } => {
            each_query_mut(expr, f);
            list.iter_mut().for_each(|x| each_query_mut(x, f));
        }
        Expr::Between {
            expr, low, high, ..
        } => {
            each_query_mut(expr, f);
            each_query_mut(low, f);
            each_query_mut(high, f);
        }
        Expr::Case {
            operand,
            conditions,
            else_result,
            ..
        } => {
            if let Some(o) = operand {
                each_query_mut(o, f);
            }
            for c in conditions {
                each_query_mut(&mut c.condition, f);
                each_query_mut(&mut c.result, f);
            }
            if let Some(x) = else_result {
                each_query_mut(x, f);
            }
        }
        Expr::Function(fun) => {
            if let FunctionArguments::List(l) = &mut fun.args {
                for a in &mut l.args {
                    if let FunctionArg::Unnamed(FunctionArgExpr::Expr(x))
                    | FunctionArg::Named {
                        arg: FunctionArgExpr::Expr(x),
                        ..
                    } = a
                    {
                        each_query_mut(x, f);
                    }
                }
            }
            if let Some(x) = &mut fun.filter {
                each_query_mut(x, f);
            }
        }
        Expr::Tuple(xs) => xs.iter_mut().for_each(|x| each_query_mut(x, f)),
        Expr::Array(a) => a.elem.iter_mut().for_each(|x| each_query_mut(x, f)),
        _ => {}
    }
}

impl Plans<'_> {
    /// Whether a subquery a LIMIT or an OFFSET holds reads a column of the step's own FROM.
    pub(super) fn reads_own(&self, e: &Expr) -> bool {
        let mut found = Vec::new();
        pipeline::subqueries_in(e, &mut found);
        found.iter().any(|s| {
            self.plans
                .get(&(*s as *const Expr))
                .is_some_and(|p| p.reads_own)
        })
    }

    /// Whether an expression holds a subquery, each reading nothing of the query around it.
    pub(super) fn only_once(&self, e: &Expr) -> bool {
        let mut found = Vec::new();
        pipeline::subqueries_in(e, &mut found);
        !found.is_empty()
            && found.iter().all(|s| {
                self.plans
                    .get(&(*s as *const Expr))
                    .is_some_and(|p| p.around.is_none())
            })
    }
}

/// A set operation's arm whose WHERE holds, as one of its conditions, an EXISTS, an IN or an `= ANY`
/// of a subquery its own conditions shut (`shut_alone`), which 18.6's planner makes a semi-join of
/// and plans away with the arm: its WHERE written FALSE, so that none of its rows is read and
/// nothing beside the subquery is called. One the planner does not join so stands as written: a
/// subquery with a LIMIT, an OFFSET or a WITH, or one calling a function, and an IN whose left side
/// calls one.
pub(super) fn arm_planned_away(catalog: &Catalog, mut q: Query) -> Query {
    let calls = |e: &Expr| {
        sqlparser::ast::visit_expressions(e, |x| match x {
            Expr::Function(_) => std::ops::ControlFlow::Break(()),
            _ => std::ops::ControlFlow::Continue(()),
        })
        .is_break()
    };
    let joined = |sub: &Query| {
        sub.limit_clause.is_none()
            && sub.fetch.is_none()
            && sub.with.is_none()
            && !sqlparser::ast::visit_expressions(sub, |x| match x {
                Expr::Function(_) => std::ops::ControlFlow::Break(()),
                _ => std::ops::ControlFlow::Continue(()),
            })
            .is_break()
            && shut_alone(catalog, sub)
    };
    let SetExpr::Select(s) = q.body.as_mut() else {
        return q;
    };
    let Some(w) = &s.selection else {
        return q;
    };
    let mut conds = Vec::new();
    relations::conjuncts(w, &mut conds);
    let shut = conds.iter().any(|c| match c {
        Expr::Exists {
            subquery,
            negated: false,
        } => joined(subquery),
        Expr::InSubquery {
            expr,
            subquery,
            negated: false,
        } => !calls(expr) && joined(subquery),
        Expr::AnyOp {
            left,
            compare_op: BinaryOperator::Eq,
            right,
            ..
        } => match right.as_ref() {
            Expr::Subquery(sub) => !calls(left) && joined(sub),
            _ => false,
        },
        _ => false,
    });
    if shut {
        s.selection = Some(Expr::Value(sqlparser::ast::Value::Boolean(false).into()));
    }
    q
}

/// Whether a subquery's own conditions shut every row it could give, whatever the row around it
/// holds, as 18.6's planner plans its relations away by rule: one SELECT over the file's tables,
/// grouping nothing, whose WHERE holds a FALSE or a NULL, `col IS NULL` on a NOT NULL column of one
/// of them, or `=`s holding one of their columns to two constants, whatever its LIMIT. A LIMIT of
/// none alone does not: 18.6 prices that subquery as any other.
fn shut_alone(catalog: &Catalog, q: &Query) -> bool {
    use sqlparser::ast::Value as V;
    let SetExpr::Select(s) = q.body.as_ref() else {
        return false;
    };
    let grouped = !matches!(&s.group_by, GroupByExpr::Expressions(g, _) if g.is_empty())
        || s.having.is_some()
        || s.projection.iter().any(|i| match i {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                sqlparser::ast::visit_expressions(e, |x| match x {
                    Expr::Function(f) if pipeline::is_aggregate(&pipeline::function_name(f)) => {
                        std::ops::ControlFlow::Break(())
                    }
                    _ => std::ops::ControlFlow::Continue(()),
                })
                .is_break()
            }
            _ => false,
        });
    if grouped || q.with.is_some() || s.from.is_empty() {
        return false;
    }
    let fold = |i: &sqlparser::ast::Ident| match i.quote_style {
        None => i.value.to_lowercase(),
        Some(_) => i.value.clone(),
    };
    // Each table by the name its columns are named by.
    let mut tables = Vec::new();
    for f in &s.from {
        let TableFactor::Table {
            name, alias, args: None, ..
        } = &f.relation
        else {
            return false;
        };
        if !f.joins.is_empty() {
            return false;
        }
        let Some(t) = catalog.table_named(&crate::catalog::object_name(name)) else {
            return false;
        };
        let written = crate::catalog::object_name(name);
        let called = match alias {
            Some(a) => fold(&a.name),
            None => written.rsplit('.').next().unwrap_or_default().to_string(),
        };
        tables.push((called, t));
    }
    let column = |e: &Expr| -> Option<(usize, usize)> {
        let (on, c) = match e {
            Expr::Identifier(c) => (None, fold(c)),
            Expr::CompoundIdentifier(p) if p.len() == 2 => (Some(fold(&p[0])), fold(&p[1])),
            _ => return None,
        };
        let mut found = tables
            .iter()
            .enumerate()
            .filter(|(_, (n, _))| on.as_ref().is_none_or(|o| o == n))
            .filter_map(|(i, (_, t))| {
                t.columns.iter().position(|col| col.name == c).map(|k| (i, k))
            });
        let one = found.next()?;
        found.next().is_none().then_some(one)
    };
    let Some(w) = &s.selection else {
        return false;
    };
    let mut conds = Vec::new();
    relations::conjuncts(w, &mut conds);
    let mut held: HashMap<(usize, usize), String> = HashMap::new();
    for c in conds {
        match c {
            Expr::Value(v) if matches!(v.value, V::Boolean(false) | V::Null) => return true,
            Expr::IsNull(x) => {
                if column(x).is_some_and(|(i, k)| tables[i].1.columns[k].not_null) {
                    return true;
                }
            }
            Expr::BinaryOp {
                left,
                op: BinaryOperator::Eq,
                right,
            } => {
                let constant = |e: &Expr| match e {
                    Expr::Value(v) => match &v.value {
                        V::Number(n, _) => n.parse::<f64>().ok().map(|x| x.to_string()),
                        _ => None,
                    },
                    _ => None,
                };
                let pair = match (column(left), constant(right)) {
                    (Some(c), Some(v)) => Some((c, v)),
                    _ => column(right).zip(constant(left)),
                };
                if let Some((c, v)) = pair {
                    if held.insert(c, v.clone()).is_some_and(|was| was != v) {
                        return true;
                    }
                }
            }
            _ => {}
        }
    }
    false
}
