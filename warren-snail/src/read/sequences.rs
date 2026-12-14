//! The sequence functions a statement calls, as PostgreSQL's sequence.c answers them for a session:
//! `nextval`, `currval`, `setval` and `lastval`, each read from a tab the session lends the
//! statement while it runs, and `pg_get_serial_sequence`, from the catalog. A call that moves a
//! sequence is recorded on the tab in the order the statement makes it. Where the tab could not
//! answer one from what the session holds, the session replays them at the root's turn, as
//! PostgreSQL's never roll back, and runs the statement again over what they came to.

use super::pipeline::Value;
use crate::catalog::{Catalog, ColumnType, Sequence};
use crate::oids::{full, Object};
use crate::{Error, Result};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};

/// What a session holds of its sequences beside the values they handed it and it has not used:
/// the value each last gave it, which `currval` reads, and the sequence it drew from last, whose
/// value `lastval` reads. Neither is rolled back. Each is held by the sequence's OID, as
/// PostgreSQL's session holds it by the relation: a sequence dropped and made again under the name
/// has handed this session nothing, one a rollback brings back has, and one renamed keeps them.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Drawn {
    current: HashMap<u32, i64>,
    last: Option<u32>,
}

impl Drawn {
    /// A value the sequence of that OID handed the session: its `currval`, and the sequence
    /// `lastval` reads.
    pub(super) fn drew(&mut self, oid: u32, v: i64) {
        self.current.insert(oid, v);
        self.last = Some(oid);
    }

    /// The value the sequence of that OID last handed the session.
    fn current(&self, oid: Option<u32>) -> Option<i64> {
        self.current.get(&oid?).copied()
    }

    /// What the session came to hold since `before`: each value handed since, and the sequence
    /// drawn from last where another was.
    pub(super) fn since(&self, before: &Drawn) -> Drawn {
        Drawn {
            current: self
                .current
                .iter()
                .filter(|(o, v)| before.current.get(*o) != Some(*v))
                .map(|(o, v)| (*o, *v))
                .collect(),
            last: self.last.filter(|l| before.last != Some(*l)),
        }
    }
}

/// What a call the statement under way reaches again left the session, put on the statement's own
/// as the call left it when it ran.
pub(super) fn drawn_again(since: &Drawn) {
    TAB.with(|t| {
        if let Some(tab) = t.borrow_mut().as_mut() {
            tab.drawn.current.extend(since.current.iter().map(|(o, v)| (*o, *v)));
            if since.last.is_some() {
                tab.drawn.last = since.last;
            }
        }
    });
}

/// Where the file's sequences stand once a call the statement under way reached moved them on the
/// file, for what the statement reads after it.
pub(super) fn moved_on_file(newest: Option<HashMap<String, (i64, bool, i64)>>) {
    TAB.with(|t| match t.borrow_mut().as_mut() {
        Some(tab) => tab.on_file(newest),
        None => {
            if let Some(newest) = newest {
                STANDING.with(|st| {
                    if let Some(st) = st.borrow_mut().as_mut() {
                        st.stands = newest;
                    }
                });
            }
        }
    });
}

/// A sequence's OID, where the catalog holds it.
pub(super) fn sequence_oid(catalog: &Catalog, name: &str) -> Option<u32> {
    catalog.oids.of(&Object::Class(full(name)))
}

/// A call that moves a sequence, as the statement made it: a value drawn, or the sequence set to a
/// value, handed out or not.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Op {
    Draw(String),
    Set(String, i64, bool),
}

/// What a call came to: its value, or the words it was refused in.
pub(super) type Outcome = std::result::Result<i64, String>;

/// A call the script did not answer: what it was, what the run was answered, and whether only the
/// file can say what it came to, a value the session did not hold drawn or a sequence set.
#[derive(Clone, Debug)]
pub(super) struct Fresh {
    pub(super) op: Op,
    pub(super) outcome: Outcome,
    pub(super) owed: bool,
}

/// The file's sequences, as a call's argument names one.
#[derive(Clone)]
struct Names {
    sequences: Vec<Sequence>,
    /// Each sequence's OID, by its name.
    oids: HashMap<String, u32>,
    /// The file's relations that are no sequence, by their full names, each with the words
    /// PostgreSQL names its kind by.
    others: HashMap<String, &'static str>,
    release: u8,
}

impl Names {
    fn of(catalog: &Catalog) -> Names {
        let mut others: HashMap<String, &'static str> = HashMap::new();
        for t in &catalog.tables {
            others.insert(full(&t.name), "tables");
        }
        for v in &catalog.views {
            others.insert(full(&v.name), "views");
        }
        for t in &catalog.types {
            others.entry(full(&t.name)).or_insert("composite types");
        }
        let oids = catalog
            .sequences
            .iter()
            .filter_map(|s| Some((s.name.clone(), sequence_oid(catalog, &s.name)?)))
            .collect();
        Names {
            sequences: catalog.sequences.clone(),
            oids,
            others,
            release: catalog.release,
        }
    }
}

/// What a statement's calls read and record while it runs.
pub(super) struct Tab {
    drawn: Drawn,
    /// The values each sequence handed the session, those its draws take first.
    held: HashMap<String, VecDeque<i64>>,
    /// Where each sequence stands in the file as the run goes on: the value it handed out last, or
    /// hands out next where none was, and whether it has handed it out.
    stands: HashMap<String, (i64, bool)>,
    names: Names,
    /// Where each sequence this run moved stands after its last call, as PostgreSQL's session
    /// moves it, with the values its session then holds of it: a value the session held moves
    /// nothing, any other begins a run the sequence stands at the end of (`run_from`), its
    /// `log_cnt` moved as the fetch moves it (`logged`), and a set stands where it set it, its
    /// `log_cnt` 0.
    moved: HashMap<String, (i64, bool, i64)>,
    cached: HashMap<String, VecDeque<i64>>,
    /// Whether nothing may be written: a READ ONLY transaction, or a snail opened to read.
    read_only: bool,
    /// The calls a replay made, each with what it came to, which a run answers in order while it
    /// makes the same calls.
    script: Vec<(Op, Outcome)>,
    at: usize,
    diverged: bool,
    fresh: Vec<Fresh>,
}

/// What a statement's tab is made of.
pub(super) struct Lent<'a> {
    pub(super) drawn: Drawn,
    pub(super) held: &'a HashMap<String, VecDeque<i64>>,
    /// What the session held when the statement began, from which `moved` is told.
    pub(super) held_at_start: &'a HashMap<String, VecDeque<i64>>,
    pub(super) stands: &'a HashMap<String, (i64, bool)>,
    pub(super) catalog: &'a Catalog,
    pub(super) read_only: bool,
    pub(super) script: Vec<(Op, Outcome)>,
}

impl Tab {
    pub(super) fn lent(l: Lent<'_>) -> Tab {
        Tab {
            drawn: l.drawn,
            held: l.held.clone(),
            stands: l.stands.clone(),
            names: Names::of(l.catalog),
            moved: HashMap::new(),
            cached: l.held_at_start.clone(),
            read_only: l.read_only,
            script: l.script,
            at: 0,
            diverged: false,
            fresh: Vec::new(),
        }
    }

    /// What the run left the session: its `currval`s and the sequence it drew from last.
    pub(super) fn drawn(&self) -> &Drawn {
        &self.drawn
    }

    /// The values each sequence handed the session, as the run's draws left them.
    pub(super) fn held(self) -> HashMap<String, VecDeque<i64>> {
        self.held
    }

    /// The calls the script did not answer, in order.
    pub(super) fn fresh(&self) -> &[Fresh] {
        &self.fresh
    }

    /// How many of the script's calls the run made before it made another.
    pub(super) fn matched(&self) -> usize {
        self.at
    }

    /// Whether only a replay can say what the run's calls came to.
    pub(super) fn owes(&self) -> bool {
        self.fresh.iter().any(|f| f.owed)
    }

    fn sequence(&self, name: &str) -> &Sequence {
        self.names.sequence(name)
    }

    /// The call's outcome, from the script where it is the script's next, else as the tab answers it.
    fn made(&mut self, op: Op, fresh: impl FnOnce(&mut Tab) -> (Outcome, bool)) -> Outcome {
        if let Some(earlier) = super::own::writing::drawn_before(&op) {
            return earlier;
        }
        // Read beside a writer, the call is made on the writer where it is reached.
        if let Some((outcome, newest)) = super::own::writing::made_on_lent(&op) {
            if let Ok(v) = outcome {
                let (Op::Draw(s) | Op::Set(s, ..)) = &op;
                let oid = self.names.oids.get(s).copied().unwrap_or(0);
                match &op {
                    Op::Draw(_) => self.drawn.drew(oid, v),
                    Op::Set(_, _, true) => {
                        self.drawn.current.insert(oid, v);
                    }
                    Op::Set(..) => {}
                }
            }
            self.on_file(newest);
            super::own::writing::drew(&op, &outcome);
            return outcome;
        }
        if !self.diverged {
            if let Some((o, out)) = self.script.get(self.at) {
                if *o == op {
                    self.at += 1;
                    let out = out.clone();
                    if let Ok(v) = out {
                        self.took(&op, v);
                    }
                    super::own::writing::drew(&op, &out);
                    return out;
                }
            }
            self.diverged = !self.script.is_empty();
        }
        let (outcome, owed) = fresh(self);
        if let Ok(v) = outcome {
            self.took(&op, v);
        }
        super::own::writing::drew(&op, &outcome);
        self.fresh.push(Fresh {
            op,
            outcome: outcome.clone(),
            owed,
        });
        outcome
    }

    /// Where the file's sequences stand once a call was made on the file itself: read from it, no
    /// longer as the tab moved them.
    fn on_file(&mut self, newest: Option<HashMap<String, (i64, bool, i64)>>) {
        let Some(newest) = newest else {
            return;
        };
        self.moved.clear();
        STANDING.with(|st| {
            if let Some(st) = st.borrow_mut().as_mut() {
                st.stands = newest;
            }
        });
    }

    /// What a call that came to `v` leaves the session, and where it leaves the sequence standing.
    fn took(&mut self, op: &Op, v: i64) {
        let oid = |s: &String| self.names.oids.get(s).copied().unwrap_or(0);
        match op {
            Op::Draw(s) => {
                let o = oid(s);
                self.drawn.drew(o, v);
                let cached = self.cached.entry(s.clone()).or_default();
                if cached.front() == Some(&v) {
                    cached.pop_front();
                } else {
                    let seq = self.names.sequence(s);
                    let (_, called, log) = match self.moved.get(s) {
                        Some(m) => *m,
                        None => stood(seq),
                    };
                    let log = logged(seq, called, log, v);
                    let run = run_from(seq, v);
                    let last = *run.last().expect("a run holds the value it begins with");
                    *cached = run.into_iter().skip(1).collect();
                    self.moved.insert(s.clone(), (last, true, log));
                }
            }
            Op::Set(s, _, called) => {
                if *called {
                    let o = oid(s);
                    self.drawn.current.insert(o, v);
                }
                self.cached.remove(s);
                self.moved.insert(s.clone(), (v, *called, 0));
            }
        }
    }

    /// nextval: the value the session holds first; else the one the sequence's own arithmetic gives
    /// next from where the file stands, which only a replay can confirm.
    fn draw(&mut self, name: &str) -> Outcome {
        self.made(Op::Draw(name.to_string()), |tab| {
            if let Some(v) = tab.held.get_mut(name).and_then(VecDeque::pop_front) {
                return (Ok(v), false);
            }
            let s = tab.sequence(name).clone();
            let stands = tab
                .stands
                .get(name)
                .copied()
                .unwrap_or((s.last_value, s.is_called));
            match next(&s, stands) {
                Ok(v) => {
                    tab.stands.insert(name.to_string(), (v, true));
                    (Ok(v), true)
                }
                Err(e) => (Err(e), true),
            }
        })
    }

    /// setval: the sequence set to `v`, the values the session held of it thrown away.
    fn set(&mut self, name: &str, v: i64, called: bool) -> Outcome {
        self.made(Op::Set(name.to_string(), v, called), |tab| {
            tab.held.remove(name);
            tab.stands.insert(name.to_string(), (v, called));
            (Ok(v), true)
        })
    }
}

impl Names {
    fn sequence(&self, name: &str) -> &Sequence {
        self.sequences
            .iter()
            .find(|s| s.name == name)
            .expect("a sequence the file holds")
    }

    /// The sequence a regclass argument names, or none for a NULL; refused in PostgreSQL's words
    /// where it names no relation, or one that is no sequence.
    fn named(&self, v: &Value) -> Result<Option<String>> {
        let oid = match v {
            Value::Null => return Ok(None),
            Value::Text(s) => self.by_text(s)?,
            Value::Str(_, s) => self.by_text(s)?,
            v @ Value::Scalar(ColumnType::Oid | ColumnType::Reg(..), _) => {
                crate::deparse::oid_of(v).unwrap_or(0)
            }
            Value::Int(n) => u32::try_from(*n).unwrap_or(0),
            other => {
                return Err(Error::new(format!(
                    "a {} names no sequence",
                    super::pipeline::kind_name(other)
                )))
            }
        };
        self.by_oid(oid).map(Some)
    }

    /// A relation's name as regclass's input reads it: folded unless quoted, a name alone found on
    /// the search path.
    fn by_text(&self, s: &str) -> Result<u32> {
        let parts = crate::regs::split_name(s).ok_or_else(|| Error::new("invalid name syntax"))?;
        match parts.len() {
            1 | 2 => {}
            3 => {
                return Err(Error::new(format!(
                    "cross-database references are not implemented: \"{}\"",
                    parts.join(".")
                )))
            }
            _ => {
                return Err(Error::new(format!(
                    "improper relation name (too many dotted names): {}",
                    parts.join(".")
                )))
            }
        }
        let joined = parts.join(".");
        crate::regs::class_of_text(s, self.release).map_err(|_| {
            match super::sysviews::view_named(&joined) {
                Some(_) => Error::new(format!(
                    "cannot open relation \"{}\"\nDETAIL:  This operation is not supported for \
                     views.",
                    parts.last().expect("a name")
                )),
                None => Error::new(format!("relation \"{joined}\" does not exist")),
            }
        })
    }

    /// The sequence an OID names, or PostgreSQL's words for what it names instead.
    fn by_oid(&self, oid: u32) -> Result<String> {
        let refused = |name: &str, kind: &str| {
            Error::new(format!(
                "cannot open relation \"{}\"\nDETAIL:  This operation is not supported for \
                 {kind}.",
                name.rsplit('.').next().unwrap_or(name)
            ))
        };
        if let Some(Object::Class(n)) = crate::oids::held_object(oid)? {
            if let Some(s) = self.sequences.iter().find(|s| full(&s.name) == n) {
                return Ok(s.name.clone());
            }
            return Err(refused(&n, self.others.get(&n).copied().unwrap_or("indexes")));
        }
        let text = crate::regs::reg_text(crate::regs::RegKind::Class, oid, self.release);
        // OID 0 names no relation, though regclass writes it `-`.
        if oid == 0 || text.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::new(format!("could not open relation with OID {oid}")));
        }
        let kind = match super::sysviews::view_named(&text) {
            Some(_) => "views",
            None => "tables",
        };
        Err(refused(&text, kind))
    }
}

/// The value a sequence hands out after where it stands: the one it stands on where it has not
/// handed that out, else the next by its increment, from its other end where it cycles; refused in
/// PostgreSQL's words where it runs out.
pub(super) fn next(s: &Sequence, (last, called): (i64, bool)) -> Outcome {
    if !called {
        return Ok(last);
    }
    if let Some(v) = last.checked_add(s.increment).filter(|v| *v >= s.min && *v <= s.max) {
        return Ok(v);
    }
    if s.cycle {
        return Ok(if s.increment > 0 { s.min } else { s.max });
    }
    let (end, bound) = if s.increment > 0 {
        ("maximum", s.max)
    } else {
        ("minimum", s.min)
    };
    Err(format!(
        "nextval: reached {end} value of sequence \"{}\" ({bound})",
        s.name.rsplit('.').next().unwrap_or(&s.name)
    ))
}

/// The values one fetch of nextval takes, the first `v`, the value it hands out: up to CACHE of
/// them, as PostgreSQL's sequence.c fetches them, the run ending at the sequence's end even where
/// it cycles, the fetch after it cycling. The sequence stands on the run's last value.
pub(super) fn run_from(s: &Sequence, v: i64) -> Vec<i64> {
    let mut run = vec![v];
    let mut last = v;
    while run.len() < s.cache.max(1) as usize {
        match last.checked_add(s.increment).filter(|n| *n >= s.min && *n <= s.max) {
            Some(n) => {
                run.push(n);
                last = n;
            }
            None => break,
        }
    }
    run
}

/// The values past those it takes that PostgreSQL's nextval logs a sequence's row ahead by.
const SEQ_LOG_VALS: i64 = 32;

/// Where a sequence's `log_cnt` stands after a fetch whose first value is `first`, from where it
/// stood (whether it had handed that out, and its `log_cnt`), as sequence.c's nextval_internal
/// moves it on a server that never checkpoints: where it had not, or fewer than CACHE values were
/// left logged, the fetch logs SEQ_LOG_VALS values more than CACHE, none past the sequence's end,
/// and those past CACHE are left; else CACHE of those left are taken.
pub(super) fn logged(s: &Sequence, called: bool, log: i64, first: i64) -> i64 {
    let cache = i128::from(s.cache.max(1));
    if called && i128::from(log) >= cache {
        return (i128::from(log) - cache) as i64;
    }
    // The values the sequence holds after `first`, before its end.
    let after = match s.increment > 0 {
        true => (i128::from(s.max) - i128::from(first)) / i128::from(s.increment),
        false => (i128::from(first) - i128::from(s.min)) / -i128::from(s.increment),
    };
    let fetched = (1 + after).min(cache + i128::from(SEQ_LOG_VALS));
    (fetched - cache).max(0) as i64
}

/// Where a sequence stood when the statement under way began, its `log_cnt` among it: as the
/// file holds it where the statement may read it as a relation, else where its DDL leaves it.
fn stood(s: &Sequence) -> (i64, bool, i64) {
    STANDING.with(|st| {
        st.borrow()
            .as_ref()
            .and_then(|st| st.stands.get(&s.name).copied())
            .unwrap_or((s.last_value, s.is_called, 0))
    })
}

/// Whether where the file's sequences stand is held for the statement under way.
pub(super) fn standing_held() -> bool {
    STANDING.with(|s| s.borrow().is_some())
}

/// Where a sequence stands once the statement drew on it off its tab, for what reads it after.
pub(super) fn stands_at(name: &str, at: (i64, bool, i64)) {
    STANDING.with(|st| {
        if let Some(st) = st.borrow_mut().as_mut() {
            st.stands.insert(name.to_string(), at);
        }
    });
}

/// setval's refusal of a value past a sequence's bounds, in PostgreSQL's words.
pub(super) fn out_of_bounds(s: &Sequence, v: i64) -> Option<String> {
    (v < s.min || v > s.max).then(|| {
        format!(
            "setval: value {v} is out of bounds for sequence \"{}\" ({}..{})",
            s.name.rsplit('.').next().unwrap_or(&s.name),
            s.min,
            s.max
        )
    })
}

thread_local! {
    /// The tab of the statement under way on this thread, where it calls the sequence functions.
    static TAB: RefCell<Option<Tab>> = const { RefCell::new(None) };
    /// Where the file's sequences stood when the statement under way began, where it may call
    /// pg_sequence_last_value.
    static STANDING: RefCell<Option<Standing>> = const { RefCell::new(None) };
    /// Whether a question is read only for what it returns, its rows thrown away: a subquery's
    /// columns learnt before any row asks it.
    static PROBING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A question read only for the columns it returns, until dropped: its calls move no sequence and
/// answer a bigint of no account.
pub(super) struct Probing(bool);

pub(super) fn probing() -> Probing {
    Probing(PROBING.with(|p| p.replace(true)))
}

/// Whether the question under way is read only for the columns it returns.
pub(super) fn probing_now() -> bool {
    PROBING.with(std::cell::Cell::get)
}

impl Drop for Probing {
    fn drop(&mut self) {
        PROBING.with(|p| p.set(self.0));
    }
}

/// Where the file's sequences stand, each by its name: its last value, whether it was handed out,
/// and its `log_cnt`.
struct Standing {
    names: Names,
    stands: HashMap<String, (i64, bool, i64)>,
}

/// Where the file's sequences stand held for pg_sequence_last_value until dropped.
pub(super) struct Standings(Option<Option<Standing>>);

/// Whether a statement may call pg_sequence_last_value or read a sequence as a relation: its text
/// names the function, pg_sequences or one of the file's sequences, or a view or function of the
/// file whose text does.
pub(super) fn reads_standing(catalog: &Catalog, sql: &str) -> bool {
    let sequences: Vec<String> = catalog
        .sequences
        .iter()
        .map(|s| s.name.rsplit('.').next().unwrap_or(&s.name).to_lowercase())
        .collect();
    let names = |t: &str| {
        let lower = t.to_lowercase();
        lower.contains("pg_sequence_last_value")
            || lower.contains("pg_sequences")
            || !sequences.is_empty()
                && lower
                    .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
                    .any(|w| sequences.iter().any(|s| s == w))
    };
    names(sql)
        || catalog.views.iter().any(|v| names(&v.query))
        || catalog.functions.iter().any(|f| names(&super::own::written_text(f)))
}

/// Holds where the file's sequences stand, as `stands` gives those the file holds a place of, the
/// rest where the DDL leaves them; none held where the statement may not call
/// pg_sequence_last_value.
pub(super) fn standing(
    catalog: &Catalog,
    sql: &str,
    stands: impl FnOnce() -> Result<HashMap<String, (i64, bool, i64)>>,
) -> Result<Standings> {
    if !reads_standing(catalog, sql) {
        return Ok(Standings(None));
    }
    let held = Standing {
        names: Names::of(catalog),
        stands: stands()?,
    };
    Ok(Standings(Some(STANDING.with(|s| s.replace(Some(held))))))
}

impl Drop for Standings {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            STANDING.with(|s| *s.borrow_mut() = before);
        }
    }
}

/// pg_sequence_last_value: the last value the sequence handed out, as the file stands where the
/// statement began, moved by the statement's own calls before this one; NULL where it has handed
/// out none since it was made or set without being called.
fn last_value(arg: &Value) -> Result<Value> {
    let moved = TAB.with(|t| -> Result<Option<(i64, bool)>> {
        let t = t.borrow();
        let Some(tab) = t.as_ref() else {
            return Ok(None);
        };
        let s = tab.names.named(arg)?.expect("an argument not NULL");
        Ok(tab.moved.get(&s).map(|m| (m.0, m.1)))
    })?;
    let (v, called) = match moved {
        Some(m) => m,
        None => STANDING.with(|st| -> Result<(i64, bool)> {
            let st = st.borrow();
            let st = st.as_ref().ok_or_else(|| {
                Error::new(
                    "pg_sequence_last_value reads where the file's sequences stand, which only a \
                     statement run on one snail holds",
                )
            })?;
            let s = st.names.named(arg)?.expect("an argument not NULL");
            let seq = st.names.sequence(&s);
            Ok(st
                .stands
                .get(&s)
                .map_or((seq.last_value, seq.is_called), |x| (x.0, x.1)))
        })?,
    };
    Ok(match called {
        true => Value::Int(v),
        false => Value::Null,
    })
}

/// A sequence of the file read as a relation, by the name a FROM reads it by: its one row as
/// PostgreSQL's sequence holds it, where it stands for the statement (as pg_sequence_last_value
/// reads it, a CACHE's reserved values' end among them), its `log_cnt` as the file keeps it. None
/// where the name is no sequence's.
pub(super) fn relation(
    catalog: &Catalog,
    name: &str,
) -> Result<Option<crate::pgcatalog::Relation>> {
    let Some(seq) = catalog.sequence_named(name) else {
        return Ok(None);
    };
    let moved = TAB.with(|t| {
        t.borrow()
            .as_ref()
            .and_then(|tab| tab.moved.get(&seq.name).copied())
    });
    let (v, called, log) = match moved {
        Some(m) => m,
        None => STANDING.with(|st| -> Result<(i64, bool, i64)> {
            let st = st.borrow();
            let st = st.as_ref().ok_or_else(|| {
                Error::new(format!(
                    "{name} read as a relation reads where the file's sequences stand, which only \
                     a statement run on one snail holds"
                ))
            })?;
            Ok(st
                .stands
                .get(&seq.name)
                .copied()
                .unwrap_or((seq.last_value, seq.is_called, 0)))
        })?,
    };
    Ok(Some(crate::pgcatalog::Relation {
        names: vec!["last_value".into(), "log_cnt".into(), "is_called".into()],
        types: vec![ColumnType::Int8, ColumnType::Int8, ColumnType::Boolean],
        refused: vec![None, None, None],
        unread: Vec::new(),
        rows: vec![vec![
            Some(v.to_string()),
            Some(log.to_string()),
            Some(if called { "t" } else { "f" }.to_string()),
        ]],
    }))
}

/// A statement's tab lent until it ends or is dropped.
pub(super) struct Tabbing(Option<Option<Tab>>);

pub(super) fn tabbing(tab: Tab) -> Tabbing {
    Tabbing(Some(TAB.with(|t| t.replace(Some(tab)))))
}

impl Tabbing {
    /// The tab as the statement left it.
    pub(super) fn ended(mut self) -> Tab {
        let before = self.0.take().expect("a tab lent");
        TAB.with(|t| std::mem::replace(&mut *t.borrow_mut(), before))
            .expect("the statement's tab")
    }
}

impl Drop for Tabbing {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            TAB.with(|t| *t.borrow_mut() = before);
        }
    }
}

/// Whether a statement's text names one of the functions a tab answers.
pub(super) fn names(sql: &str) -> bool {
    let lower = sql.to_ascii_lowercase();
    ["nextval", "setval", "currval", "lastval"]
        .iter()
        .any(|n| lower.contains(n))
}

/// Whether the statement runs on a tab.
pub(super) fn on_tab() -> bool {
    TAB.with(|t| t.borrow().is_some())
}

/// Draws `n` values of a sequence for a column's DEFAULT on the statement's tab, where it has one.
pub(super) fn defaults(name: &str, n: usize) -> Option<Result<Vec<i64>>> {
    TAB.with(|t| {
        let mut t = t.borrow_mut();
        let tab = t.as_mut()?;
        Some(
            (0..n)
                .map(|_| tab.draw(name).map_err(Error::new))
                .collect(),
        )
    })
}

/// What `call` answers in: a bigint, or text for `pg_get_serial_sequence`.
pub(super) fn typed(name: &str) -> Option<ColumnType> {
    match name {
        "nextval" | "currval" | "setval" | "lastval" | "pg_sequence_last_value" => {
            Some(ColumnType::Int8)
        }
        "pg_get_serial_sequence" => Some(ColumnType::Text(None)),
        _ => None,
    }
}

thread_local! {
    /// The values a reading's sequence calls came to as it read, recorded, or handed again in
    /// order where it is read once more.
    static ANSWERS: RefCell<Option<Answers>> = const { RefCell::new(None) };
}

/// The values a reading's sequence calls came to.
enum Answers {
    Recording(Vec<i64>),
    Answering(VecDeque<i64>),
}

/// Held while a reading's sequence calls are recorded.
pub(super) struct Recording(());

/// Records the values the sequence calls come to until `taken`.
pub(super) fn recording() -> Recording {
    ANSWERS.with(|a| *a.borrow_mut() = Some(Answers::Recording(Vec::new())));
    Recording(())
}

impl Recording {
    /// The values recorded, in the order called.
    pub(super) fn taken(self) -> Vec<i64> {
        ANSWERS.with(|a| match a.borrow_mut().take() {
            Some(Answers::Recording(v)) => v,
            _ => Vec::new(),
        })
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        ANSWERS.with(|a| a.borrow_mut().take());
    }
}

/// Held while a reading's sequence calls are answered by the values a reading of it recorded.
pub(super) struct Answering(());

/// Answers each sequence call by the next of `values`, in order, while held.
pub(super) fn answering(values: Vec<i64>) -> Answering {
    ANSWERS.with(|a| *a.borrow_mut() = Some(Answers::Answering(values.into())));
    Answering(())
}

impl Drop for Answering {
    fn drop(&mut self) {
        ANSWERS.with(|a| a.borrow_mut().take());
    }
}

/// A call of one of the sequence functions, as PostgreSQL answers it; none for any other.
pub(super) fn call(name: &str, args: &[Value]) -> Result<Option<Value>> {
    match (name, args.len()) {
        ("nextval" | "currval" | "pg_sequence_last_value", 1)
        | ("lastval", 0)
        | ("setval", 2 | 3) => {}
        ("pg_get_serial_sequence", 2) => return serial(args).map(Some),
        _ => return Ok(None),
    }
    // Each is strict: a NULL argument answers NULL, and moves nothing.
    if args.iter().any(Value::is_null) {
        return Ok(Some(Value::Null));
    }
    if PROBING.with(std::cell::Cell::get) {
        return Ok(Some(Value::Int(0)));
    }
    if name == "pg_sequence_last_value" {
        return last_value(&args[0]).map(Some);
    }
    let answered = ANSWERS.with(|a| match a.borrow_mut().as_mut() {
        Some(Answers::Answering(values)) => values.pop_front(),
        _ => None,
    });
    if let Some(v) = answered {
        return Ok(Some(Value::Int(v)));
    }
    let set_to = match args.get(1).filter(|_| name == "setval") {
        Some(Value::Int(v)) => Some(*v),
        Some(v @ (Value::Text(_) | Value::Str(..))) => {
            Some(crate::composed::int_in(&v.text().unwrap_or_default(), 64)?)
        }
        Some(other) => {
            return Err(Error::new(format!(
                "function setval(unknown, {}) does not exist",
                super::pipeline::kind_name(other)
            )))
        }
        None => None,
    };
    let called = match args.get(2) {
        None | Some(Value::Bool(true)) => true,
        Some(Value::Bool(false)) => false,
        Some(v) => {
            let t = v.text().unwrap_or_default();
            match crate::read::truth(&t) {
                Some(b) => b,
                None => {
                    return Err(Error::new(format!(
                        "invalid input syntax for type boolean: \"{t}\""
                    )))
                }
            }
        }
    };
    TAB.with(|t| {
        let mut t = t.borrow_mut();
        let Some(tab) = t.as_mut() else {
            return Err(Error::new(format!(
                "{name}() reads the session's sequences, which only a statement run whole on one \
                 snail lends it"
            )));
        };
        let v = match name {
            "lastval" => {
                // The sequence drawn last, where it stands still.
                let last = tab.drawn.last.filter(|l| tab.names.oids.values().any(|o| o == l));
                match tab.drawn.current(last) {
                    Some(v) => v,
                    None => return Err(Error::new("lastval is not yet defined in this session")),
                }
            }
            _ => {
                let s = tab.names.named(&args[0])?.expect("an argument not NULL");
                match name {
                    "currval" => match tab.drawn.current(tab.names.oids.get(&s).copied()) {
                        Some(v) => v,
                        None => {
                            return Err(Error::new(format!(
                                "currval of sequence \"{}\" is not yet defined in this session",
                                s.rsplit('.').next().unwrap_or(&s)
                            )))
                        }
                    },
                    _ if tab.read_only => {
                        return Err(Error::new(format!(
                            "cannot execute {name}() in a read-only transaction"
                        )))
                    }
                    "nextval" => tab.draw(&s).map_err(Error::new)?,
                    _ => {
                        let v = set_to.expect("setval's value");
                        if let Some(e) = out_of_bounds(tab.sequence(&s), v) {
                            return Err(Error::new(e));
                        }
                        tab.set(&s, v, called).map_err(Error::new)?
                    }
                }
            }
        };
        ANSWERS.with(|a| {
            if let Some(Answers::Recording(values)) = a.borrow_mut().as_mut() {
                values.push(v);
            }
        });
        Ok(Some(Value::Int(v)))
    })
}

/// pg_get_serial_sequence(table, column): the sequence the column owns, a serial's, an identity's
/// or one OWNED BY it, schema-qualified and quoted as quote_ident quotes; NULL where none. The
/// table's name is read as regclass reads it, the column's taken as written.
fn serial(args: &[Value]) -> Result<Value> {
    let (Some(table), Some(column)) = (args[0].text(), args[1].text()) else {
        return Ok(Value::Null);
    };
    let catalog = crate::deparse::held()?;
    let parts = crate::regs::split_name(&table).ok_or_else(|| Error::new("invalid name syntax"))?;
    let missing = || Error::new(format!("relation \"{}\" does not exist", parts.join(".")));
    let oid = match parts.len() {
        1 | 2 => crate::regs::class_of_text(&table, catalog.release).map_err(|_| missing())?,
        3 => {
            return Err(Error::new(format!(
                "cross-database references are not implemented: \"{}\"",
                parts.join(".")
            )))
        }
        _ => {
            return Err(Error::new(format!(
                "improper relation name (too many dotted names): {}",
                parts.join(".")
            )))
        }
    };
    let Some(Object::Class(named)) = crate::oids::held_object(oid)? else {
        return Ok(Value::Null);
    };
    let bare = named.rsplit('.').next().unwrap_or(&named).to_string();
    let columns: Option<Vec<&str>> = match catalog.tables.iter().find(|t| full(&t.name) == named) {
        Some(t) => Some(t.columns.iter().map(|c| c.name.as_str()).collect()),
        None => catalog
            .views
            .iter()
            .find(|v| full(&v.name) == named)
            .map(|v| v.columns.iter().map(String::as_str).collect()),
    };
    if !columns.is_some_and(|cs| cs.contains(&column.as_str())) {
        return Err(Error::new(format!(
            "column \"{column}\" of relation \"{bare}\" does not exist"
        )));
    }
    let owned = catalog.sequences.iter().find(|s| {
        s.owned_by
            .as_ref()
            .is_some_and(|(t, c)| full(t) == named && *c == column)
    });
    Ok(match owned {
        Some(s) => {
            let named = full(&s.name);
            let (schema, name) = crate::oids::parts(&named);
            Value::Text(
                format!(
                    "{}.{}",
                    super::calls::quote_ident(schema),
                    super::calls::quote_ident(name)
                )
                .into(),
            )
        }
        None => Value::Null,
    })
}