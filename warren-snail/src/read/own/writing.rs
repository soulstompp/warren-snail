//! A statement calling a body that writes, as 18.6 runs one: the statement takes the writer as an
//! INSERT does and reads the generation it began on throughout, and each call's statements run in
//! its transaction against what is staged as the call is reached, each seeing the writes before it.
//! The statement is read once, on a snail beside the writer that shares its staged pages, and each
//! call it reaches runs on the writer lent to it, its rows going into the reading, as each sequence
//! call it makes does. A question a session across snails reads, or one a session reads beside a
//! lent snail, stops where it reaches a call it has no answer for instead: the call's statements
//! run as the transaction's own, and the statement is
//! read again from its start, each call it reached before answered as it was. A call of a VOLATILE
//! body that reads relations is answered the same way where the statement calls one that writes, so
//! that it reads what the calls before it wrote.

use super::{constant, parameters_named, relations_of, Own};
use crate::read::pipeline::Value;
use crate::read::sequences::{Op, Outcome};
use crate::read::{Done, Snail};
use crate::{Error, Result};
use sqlparser::ast::{Expr, Statement};
use std::cell::RefCell;
use std::ops::ControlFlow;
use std::rc::Rc;

/// The words a reading stopped at a call it has no answer for ends with.
const OWED: &str = "a call of a body that writes is run before the statement is read again";

/// A call reached and run: its function, its arguments' values as text, the rows it gave, and
/// where the session's random draws stood once it ran and the sequence values it handed the
/// session, put back there each time it is reached again.
struct Answered {
    name: String,
    values: Vec<Option<String>>,
    rows: Vec<Vec<Value>>,
    drawing: Option<Option<crate::read::prng::State>>,
    drawn: Option<crate::read::sequences::Drawn>,
}

/// A call reached that has no answer yet: its function, its arguments, and whether its first row
/// alone is fetched.
pub(in crate::read) struct Owed {
    g: Rc<Own>,
    values: Vec<Value>,
    one: bool,
}

/// What one statement calling a body that writes holds across its readings: each call's answer, in
/// the order its readings reach them; where the reading under way stands among them; the call it
/// stopped at; and the sequence calls its readings made, each made once, in order, where the
/// reading under way stands among them, and how many the readings before it made.
#[derive(Default)]
struct Tab {
    answered: Vec<Answered>,
    at: usize,
    reading: bool,
    owed: Option<Owed>,
    drawn: Vec<(Op, Outcome)>,
    drawn_at: usize,
    drawn_before: usize,
}

thread_local! {
    static TABS: RefCell<Vec<Tab>> = const { RefCell::new(Vec::new()) };
    /// Whether the statement under way runs on a snail's writer.
    static WRITING: RefCell<Vec<bool>> = const { RefCell::new(Vec::new()) };
    /// Whether the write under way calls a body that writes in its own expressions.
    static CALLING: RefCell<Vec<bool>> = const { RefCell::new(Vec::new()) };
    /// The writers lent to the readings beside them, each with the tab its reading reads on.
    static LENT: RefCell<Vec<(usize, Rc<RefCell<Snail>>)>> = const { RefCell::new(Vec::new()) };
}

/// A writer lent to the reading beside it while it stands.
struct Lent(Option<Rc<RefCell<Snail>>>);

fn lend(writer: Snail) -> Lent {
    let w = Rc::new(RefCell::new(writer));
    let tab = TABS.with(|t| t.borrow().len());
    LENT.with(|l| l.borrow_mut().push((tab, w.clone())));
    Lent(Some(w))
}

impl Lent {
    /// The writer, given back once the reading ends.
    fn back(mut self) -> Snail {
        LENT.with(|l| l.borrow_mut().pop());
        let w = self.0.take().expect("a writer lent");
        match Rc::try_unwrap(w) {
            Ok(w) => w.into_inner(),
            Err(_) => unreachable!("a writer given back while a call holds it"),
        }
    }
}

impl Drop for Lent {
    fn drop(&mut self) {
        if self.0.is_some() {
            LENT.with(|l| l.borrow_mut().pop());
        }
    }
}

/// How many tabs stand: the depth a reading lent a writer reads on.
pub(in crate::read) fn tabs() -> usize {
    TABS.with(|t| t.borrow().len())
}

/// The writer lent to the reading on the innermost tab, where one is.
fn lent() -> Option<Rc<RefCell<Snail>>> {
    let tab = TABS.with(|t| t.borrow().len());
    LENT.with(|l| l.borrow().last().filter(|(at, _)| *at == tab).map(|(_, w)| w.clone()))
}

/// The writer lent to the reading under way, where the reading stands beside one and no call it
/// reached holds the writer.
fn lent_to_reading() -> Option<Rc<RefCell<Snail>>> {
    let reading = TABS.with(|t| t.borrow().last().is_some_and(|tab| tab.reading));
    lent().filter(|_| reading)
}

/// Whether the statement under way is a reading beside a writer lent to it, whose sequence calls
/// the writer makes.
pub(in crate::read) fn beside_a_writer() -> bool {
    lent_to_reading().is_some()
}

/// Where the file's sequences stand on the newest root, read only where the statement under way
/// holds them for what reads a sequence as it stands.
fn newest_read(w: &Snail) -> Option<std::collections::HashMap<String, (i64, bool, i64)>> {
    match crate::read::sequences::standing_held() {
        true => w.sequences_newest().ok(),
        false => None,
    }
}

/// A sequence call the reading beside a writer makes, made at once on the writer lent to it, at the
/// root's turn as the writer's own statement makes one: what it came to, and where the file's
/// sequences stand after it. None where no writer is lent to the reading under way.
pub(in crate::read) fn made_on_lent(
    op: &Op,
) -> Option<(Outcome, Option<std::collections::HashMap<String, (i64, bool, i64)>>)> {
    let writer = lent_to_reading()?;
    let mut w = writer.borrow_mut();
    let outcome = match op {
        Op::Draw(s) => match w.drawn_on_file(s, 1) {
            Ok((values, refused)) => match (values.first(), refused) {
                (Some(&v), _) => Ok(v),
                (None, Some(e)) => Err(e),
                (None, None) => Err(format!("nextval: {s} handed out no value")),
            },
            Err(e) => Err(e.0),
        },
        Op::Set(s, v, called) => w.set_sequence(s, *v, *called).map(|_| *v).map_err(|e| e.0),
    };
    Some((outcome, newest_read(&w)))
}

/// What set_config set in the reading beside a writer since its last call, taken on the writer
/// lent to it as the reading ends, none left for the reading; where no writer is lent, all of it.
pub(in crate::read) fn set_on_writer(
    changed: Vec<(String, crate::read::settings::Taken, bool)>,
) -> Result<Vec<(String, crate::read::settings::Taken, bool)>> {
    let Some(writer) = lent_to_reading() else {
        return Ok(changed);
    };
    let mut w = writer.borrow_mut();
    for (name, taken, local) in changed {
        w.take_setting(&name, taken, local)?;
    }
    Ok(Vec::new())
}

/// The tab's reading set aside while a call runs on the writer lent to it, and back.
fn reading_set(on: bool) {
    TABS.with(|t| {
        if let Some(tab) = t.borrow_mut().last_mut() {
            tab.reading = on;
        }
    });
}

/// The tab of a statement calling a body that writes, held while it is read; let go as it ends.
pub(in crate::read) struct Tabbed(());

impl Drop for Tabbed {
    fn drop(&mut self) {
        TABS.with(|t| t.borrow_mut().pop());
    }
}

/// Opens the tab of a statement calling a body that writes.
pub(in crate::read) fn tabbed() -> Tabbed {
    TABS.with(|t| t.borrow_mut().push(Tab::default()));
    Tabbed(())
}

/// A reading of the statement begins: each call it reaches answered in turn from the tab.
pub(in crate::read) fn reading_begins() {
    TABS.with(|t| {
        if let Some(tab) = t.borrow_mut().last_mut() {
            tab.at = 0;
            tab.drawn_at = 0;
            tab.drawn_before = tab.drawn.len();
            tab.reading = true;
            tab.owed = None;
        }
    });
}

/// A reading under way read again from its start within one reading, as a statement that draws
/// on a sequence is: its calls answered from the first again, the sequence calls it made since it
/// began made again.
pub(in crate::read) fn read_again() {
    TABS.with(|t| {
        if let Some(tab) = t.borrow_mut().last_mut().filter(|tab| tab.reading) {
            tab.at = 0;
            tab.drawn_at = 0;
            tab.drawn.truncate(tab.drawn_before);
            tab.owed = None;
        }
    });
}

/// A sequence call a reading makes that a reading before it made: what it came to then, the
/// sequence moved no further; none where no earlier reading made it.
pub(in crate::read) fn drawn_before(op: &Op) -> Option<Outcome> {
    TABS.with(|t| {
        let mut t = t.borrow_mut();
        let tab = t.last_mut().filter(|tab| tab.reading)?;
        let (made, outcome) = tab.drawn.get(tab.drawn_at)?;
        tab.drawn_at += 1;
        Some(match made == op {
            true => outcome.clone(),
            false => Err(
                "the statement calling a body that writes reached its sequence calls otherwise \
                 when read again"
                    .to_string(),
            ),
        })
    })
}

/// A sequence call a reading made past those a reading before it made, kept for the readings
/// after it.
pub(in crate::read) fn drew(op: &Op, outcome: &Outcome) {
    TABS.with(|t| {
        if let Some(tab) = t.borrow_mut().last_mut().filter(|tab| tab.reading) {
            tab.drawn_at += 1;
            tab.drawn.push((op.clone(), outcome.clone()));
        }
    });
}

/// A reading of the statement ends: the call it stopped at, where it stopped at one.
pub(in crate::read) fn reading_ends() -> Option<Owed> {
    TABS.with(|t| {
        let mut t = t.borrow_mut();
        let tab = t.last_mut()?;
        tab.reading = false;
        tab.owed.take()
    })
}

/// A call's rows kept on the tab, for the readings after it.
pub(in crate::read) fn answered(owed: &Owed, rows: Vec<Vec<Value>>) {
    answered_drawing(owed, rows, None, None);
}

/// A call's rows kept on the tab, with where the session's random draws stood once it ran and the
/// sequence values it handed the session, which each later reading reaching it puts back.
pub(in crate::read) fn answered_drawing(
    owed: &Owed,
    rows: Vec<Vec<Value>>,
    drawing: Option<Option<crate::read::prng::State>>,
    drawn: Option<crate::read::sequences::Drawn>,
) {
    TABS.with(|t| {
        if let Some(tab) = t.borrow_mut().last_mut() {
            tab.answered.push(Answered {
                name: owed.g.name.clone(),
                values: owed.values.iter().map(Value::text).collect(),
                rows,
                drawing,
                drawn,
            });
        }
    });
}

/// Marks the statement under way as one on a writer while the guard stands.
pub(in crate::read) struct Writing(());

impl Drop for Writing {
    fn drop(&mut self) {
        WRITING.with(|w| w.borrow_mut().pop());
    }
}

pub(in crate::read) fn writing(on_writer: bool) -> Writing {
    WRITING.with(|w| w.borrow_mut().push(on_writer));
    Writing(())
}

/// Whether the statement under way is the outermost: no statement and no reading calling a body
/// stands around it.
pub(in crate::read) fn outermost() -> bool {
    WRITING.with(|w| w.borrow().len() <= 1) && TABS.with(|t| t.borrow().is_empty())
}

/// Marks the write under way as one whose own expressions call a body that writes, or a statement a
/// call of such a write runs as not, while the guard stands.
pub(in crate::read) struct Calling(());

impl Drop for Calling {
    fn drop(&mut self) {
        CALLING.with(|c| c.borrow_mut().pop());
    }
}

pub(in crate::read) fn calling_writing(on: bool) -> Calling {
    CALLING.with(|c| c.borrow_mut().push(on));
    Calling(())
}

/// Whether the write under way calls a body that writes in its own expressions.
pub(in crate::read) fn calling() -> bool {
    CALLING.with(|c| c.borrow().last().copied().unwrap_or(false))
}

/// The kind of the first statement of a body that writes, as 18.6 names it refusing one; none for a
/// body that writes nothing.
fn written_kind(g: &Own) -> Option<&'static str> {
    g.before
        .iter()
        .chain(g.question.as_ref())
        .find_map(|s| kind_of(s))
}

pub(super) fn kind_of(text: &str) -> Option<&'static str> {
    let first = text
        .trim_start()
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .next()?;
    match first.to_ascii_uppercase().as_str() {
        "INSERT" => Some("INSERT"),
        "UPDATE" => Some("UPDATE"),
        "DELETE" => Some("DELETE"),
        "MERGE" => Some("MERGE"),
        "SELECT" | "VALUES" | "TABLE" | "WITH" | "" => writing_with(text),
        _ => crate::ddl::declares(text),
    }
}

/// The kind of the first write a question's WITH holds.
fn writing_with(text: &str) -> Option<&'static str> {
    let parsed = crate::read::image::parse_sql(text).ok()?;
    let [Statement::Query(q)] = parsed.as_slice() else {
        return None;
    };
    q.with
        .as_ref()?
        .cte_tables
        .iter()
        .find_map(|c| match c.query.body.as_ref() {
            sqlparser::ast::SetExpr::Insert(_) => Some("INSERT"),
            sqlparser::ast::SetExpr::Update(_) => Some("UPDATE"),
            sqlparser::ast::SetExpr::Delete(_) => Some("DELETE"),
            sqlparser::ast::SetExpr::Merge(_) => Some("MERGE"),
            _ => None,
        })
}

/// Whether a body writes: one of its statements, or a body it calls.
pub(in crate::read) fn writes(g: &Own) -> bool {
    written_kind(g).is_some()
}

/// Whether a statement calls a body of the file's that writes, itself or through a body it calls.
pub(in crate::read) fn calls_writing(catalog: &crate::catalog::Catalog, sql: &str) -> bool {
    if catalog.functions.is_empty() {
        return false;
    }
    let Ok(parsed) = crate::read::image::parse_sql(sql) else {
        return false;
    };
    let _own = super::holding(catalog);
    calls_in(&parsed, &mut Vec::new())
}

fn calls_in<V: sqlparser::ast::Visit>(v: &V, seen: &mut Vec<String>) -> bool {
    use sqlparser::ast::{ObjectName, TableFactor, Visitor};
    // A call in an expression, or a set-returning one in FROM.
    struct Calls<'a>(&'a mut Vec<String>);
    impl Calls<'_> {
        fn called(&mut self, name: &ObjectName) -> ControlFlow<()> {
            match super::found(&crate::catalog::object_name(name)) {
                Some(g) if !self.0.contains(&g.name) => {
                    self.0.push(g.name.clone());
                    match writes(&g) || body_calls(&g, self.0) {
                        true => ControlFlow::Break(()),
                        false => ControlFlow::Continue(()),
                    }
                }
                _ => ControlFlow::Continue(()),
            }
        }
    }
    impl Visitor for Calls<'_> {
        type Break = ();
        fn pre_visit_expr(&mut self, e: &Expr) -> ControlFlow<()> {
            match e {
                Expr::Function(f) => self.called(&f.name),
                _ => ControlFlow::Continue(()),
            }
        }
        fn pre_visit_table_factor(&mut self, t: &TableFactor) -> ControlFlow<()> {
            match t {
                TableFactor::Table {
                    name,
                    args: Some(_),
                    ..
                } => self.called(name),
                _ => ControlFlow::Continue(()),
            }
        }
    }
    v.visit(&mut Calls(seen)).is_break()
}

fn body_calls(g: &Own, seen: &mut Vec<String>) -> bool {
    g.before
        .iter()
        .chain(g.question.as_ref())
        .any(|s| crate::read::image::parse_sql(s).is_ok_and(|p| calls_in(&p, seen)))
        || calls_in(&*g.body, seen)
}

/// A call of a body the tab answers: its rows where the statement reading it calls a body that
/// writes and this one writes or is VOLATILE; none where it is read in the round, as any other.
/// A reading that reaches a call it has no answer for stops there. A body that writes, called
/// where no statement on a writer reads it, is refused: in 18.6's words where the snail is opened
/// to read.
pub(super) fn ran(
    g: &Rc<Own>,
    values: &[Value],
    one: bool,
    frame: &crate::read::pipeline::Frame,
) -> Result<Option<Vec<Vec<Value>>>> {
    let kind = written_kind(g);
    if let Some(kind) = kind {
        if g.volatility != 'v' {
            return Err(Error::coded(
                "0A000",
                format!("{kind} is not allowed in a non-volatile function"),
            ));
        }
    }
    // Where a question's shape is found over tables holding no rows, nothing is asked of them.
    if frame.reads.is_some_and(|r| !r.holds_rows()) {
        return Ok(kind.map(|_| Vec::new()));
    }
    let reading = TABS.with(|t| t.borrow().last().is_some_and(|tab| tab.reading));
    if !reading {
        let Some(kind) = kind else {
            return Ok(None);
        };
        let on_writer = WRITING.with(|w| w.borrow().last().copied().unwrap_or(false));
        return Err(match on_writer {
            true => Error::new(format!(
                "{}: a body that writes is called by a question alone, or by a body such a \
                 question calls",
                g.name
            )),
            false => Error::coded(
                "25006",
                format!("cannot execute {kind} in a read-only transaction"),
            ),
        });
    }
    if kind.is_none() && g.volatility != 'v' {
        return Ok(None);
    }
    let texts: Vec<Option<String>> = values.iter().map(Value::text).collect();
    let writer = lent();
    let across = writer.is_none().then(crate::read::across::lent_across).flatten();
    let owed = TABS.with(|t| {
        let mut t = t.borrow_mut();
        let tab = t.last_mut().expect("a tab read");
        Ok(match tab.answered.get(tab.at) {
            Some(a) if a.name == g.name && a.values == texts => {
                tab.at += 1;
                if let Some(at) = a.drawing {
                    crate::read::prng::lent_stands_at(at);
                }
                if let Some(d) = &a.drawn {
                    crate::read::sequences::drawn_again(d);
                }
                Ok(Some(a.rows.clone()))
            }
            Some(_) => Err(Error::new(format!(
                "{}: the statement calling it reached its calls otherwise when read again",
                g.name
            ))),
            None => {
                let owed = Owed {
                    g: g.clone(),
                    values: values.to_vec(),
                    one,
                };
                if writer.is_some() || across.is_some() {
                    return Err(owed);
                }
                tab.owed = Some(owed);
                Err(Error::new(OWED))
            }
        })
    });
    let owed = match owed {
        Ok(answered) => return answered,
        Err(owed) => owed,
    };
    // Reached by a reading across several snails, it runs across them, lent to the reading.
    if let Some(w) = across {
        reading_set(false);
        let view = crate::read::settings::view_taken();
        let ran = w.borrow_mut().call_across(&owed, view.map(|v| v.changed));
        reading_set(true);
        let rows = ran?;
        answered(&owed, rows.clone());
        TABS.with(|t| {
            if let Some(tab) = t.borrow_mut().last_mut() {
                tab.at = tab.answered.len();
            }
        });
        return Ok(Some(rows));
    }
    // A call reached with no answer runs on the writer lent to the reading, its rows the reading's.
    let writer = writer.expect("a writer lent");
    reading_set(false);
    // The session's one set of settings: what the reading set before the call is the call's, what
    // the call set is the reading's after it.
    let view = crate::read::settings::view_taken();
    let ran = {
        let mut w = writer.borrow_mut();
        let before = w.drawn.clone();
        let ran = w.call_beside(&owed, view.map(|v| v.changed));
        let newest = newest_read(&w);
        // The zone, search path and text search configuration the call left are the reading's
        // from here on; the reading's own hold puts back the session's as it ends.
        if ran.is_ok() {
            std::mem::forget(w.in_zone());
        }
        ran.map(|rows| (rows, w.drawing.stands(), w.drawn.since(&before), newest))
    };
    reading_set(true);
    let (rows, drawing, drawn, newest) = ran?;
    // What the call drew is the session's for the rest of the reading, and where it left the
    // sequences is where the reading finds them.
    crate::read::sequences::drawn_again(&drawn);
    crate::read::sequences::moved_on_file(newest);
    answered_drawing(&owed, rows.clone(), Some(drawing), Some(drawn));
    TABS.with(|t| {
        if let Some(tab) = t.borrow_mut().last_mut() {
            tab.at = tab.answered.len();
        }
    });
    Ok(Some(rows))
}

impl Snail {
    /// A question calling a body that writes: in a transaction of its own outside a block, read on
    /// the generation it began on until every call it reaches is answered.
    pub(in crate::read) fn answered_writing(
        &mut self,
        sql: &str,
        params: &[Option<String>],
    ) -> Result<Done> {
        self.in_its_own(|s| s.read_writing(sql, params))
    }

    /// A write whose own expressions call a body that writes: in a transaction of its own outside a
    /// block, each call run as the transaction's own as the write reaches it, the rows the write
    /// changed before it in place.
    pub(in crate::read) fn written_calling(
        &mut self,
        sql: &str,
        params: &[Option<String>],
    ) -> Result<Done> {
        self.in_its_own(|s| {
            let _calling = calling_writing(true);
            s.executed_with(sql, params)
        })
    }

    /// A statement run in a transaction of its own outside a block: committed where it is answered,
    /// rolled back where it fails; inside one, a failure fails the block.
    fn in_its_own(&mut self, run: impl FnOnce(&mut Snail) -> Result<Done>) -> Result<Done> {
        let alone = self.begun.is_none();
        if alone {
            self.executed_with("BEGIN", &[])?;
        }
        let answered = run(self);
        match answered {
            Ok(done) if alone => {
                let end = self.executed_with("COMMIT", &[])?;
                Ok(Done {
                    generation: end.generation,
                    ..done
                })
            }
            Ok(done) => Ok(done),
            Err(e) => {
                if alone && self.begun.is_some() {
                    self.executed_with("ROLLBACK", &[])?;
                } else if !alone && !self.aborted {
                    self.failed()?;
                }
                Err(e)
            }
        }
    }

    fn read_writing(&mut self, sql: &str, params: &[Option<String>]) -> Result<Done> {
        let _tab = tabbed();
        let (read0, written0, reused0) = (self.reader.pages_read(), self.written(), self.reused);
        // The generation the statement reads: the newest, with the transaction's own changes.
        if !self.held {
            self.renew_in_transaction()?;
        }
        let began = self.root.clone();
        let drawing = self.drawing.stands();
        let question = sql.trim().trim_end_matches(';').trim_end();
        let draws = crate::read::sequences::names(question)
            || super::names_through(&self.catalog, question, crate::read::sequences::names);
        if self.lent.is_none() {
            // Read once beside the writer, which each call it reaches, and each sequence call it
            // makes, runs on.
            let reading = self.reading_beside(began)?;
            let writer = lend(std::mem::replace(self, reading));
            reading_begins();
            let asked = self.round_asked(question, None, params);
            reading_ends();
            let reading = std::mem::replace(self, writer.back());
            self.took_beside(&reading);
            if draws {
                self.drawn = reading.drawn.clone();
            }
            let (batch, _) = asked?;
            self.serial_alone_ends()?;
            return Ok(Done {
                statement: "SELECT",
                rows: batch.num_rows() as u64,
                generation: self.root.generation,
                pages_read: self.reader.pages_read() - read0,
                pages_written: self.written() - written0,
                pages_reused: self.reused - reused0,
                answer: Some(batch),
                ..Default::default()
            });
        }
        loop {
            let newest = std::mem::replace(&mut self.root, began.clone());
            self.drawing.put_back(drawing);
            reading_begins();
            let asked = self.round_asked(question, None, params);
            let owed = reading_ends();
            self.root = newest;
            match (asked, owed) {
                (_, Some(owed)) => {
                    let before = self.drawn.clone();
                    let rows = self.call_run(&owed)?;
                    let drawn = self.drawn.since(&before);
                    answered_drawing(&owed, rows, Some(self.drawing.stands()), Some(drawn));
                }
                (Ok((batch, _)), None) => {
                    self.serial_alone_ends()?;
                    return Ok(Done {
                        statement: "SELECT",
                        rows: batch.num_rows() as u64,
                        generation: self.root.generation,
                        pages_read: self.reader.pages_read() - read0,
                        pages_written: self.written() - written0,
                        pages_reused: self.reused - reused0,
                        answer: Some(batch),
                        ..Default::default()
                    });
                }
                (Err(e), None) => return Err(e),
            }
        }
    }

    /// A call reached by a reading beside the writer, `set` what the reading set since it began or
    /// since the last call: taken first, and the settings the call leaves handed back to the reading.
    fn call_beside(
        &mut self,
        owed: &Owed,
        set: Option<Vec<(String, crate::read::settings::Taken, bool)>>,
    ) -> Result<Vec<Vec<Value>>> {
        let handed = set.is_some();
        for (name, taken, local) in set.into_iter().flatten() {
            self.take_setting(&name, taken, local)?;
        }
        let ran = self.call_run(owed);
        if handed {
            crate::read::settings::view_handed(self.settings_view());
        }
        ran
    }

    /// A call's statements run in turn as the transaction's own; the last one's rows.
    fn call_run(&mut self, owed: &Owed) -> Result<Vec<Vec<Value>>> {
        let mut answer = None;
        for (at, statement) in statements_of(owed, &self.catalog)?.iter().enumerate() {
            let done = super::planned::in_statement(self.execute(statement), &owed.g.name, &owed.g.source, at + 1);
            answer = done?.answer;
        }
        rows_of(owed, answer.as_ref())
    }

    /// What a write makes of a row, `f`, where its own expressions call a body that writes: each
    /// call `f` reaches with no answer run as the transaction's own, the rows the write changed
    /// before it in place, and `f` made again with it answered.
    pub(in crate::read) fn calling<T>(
        &mut self,
        mut f: impl FnMut(&mut Snail) -> Result<T>,
    ) -> Result<T> {
        if !calling() {
            return f(self);
        }
        let _tab = tabbed();
        let drawing = self.drawing.stands();
        loop {
            self.drawing.put_back(drawing);
            reading_begins();
            let made = f(self);
            match reading_ends() {
                Some(owed) => {
                    let before = self.drawn.clone();
                    let rows = self.called_inside(&owed)?;
                    let drawn = self.drawn.since(&before);
                    answered_drawing(&owed, rows, Some(self.drawing.stands()), Some(drawn));
                }
                None => return made,
            }
        }
    }

    /// A call run while the write reaching it stands: what the write holds for its own statement
    /// set aside while the call's statements run, and put back after them.
    fn called_inside(&mut self, owed: &Owed) -> Result<Vec<Vec<Value>>> {
        let clock = self.clock;
        let stale = std::mem::take(&mut self.stale);
        let pulled = std::mem::take(&mut self.pulled);
        let kept = self.kept.take();
        let kept_from = self.kept_from.take();
        let returning = self.returning.take();
        let seen_changed = self.seen_changed.take();
        let dry = self.dry.take();
        let found_at = self.found_at.take();
        let routed = self.routed.take();
        let checking = self.checking.take();
        let touched = std::mem::take(&mut self.touched);
        let ran = {
            let _not = calling_writing(false);
            self.call_run(owed)
        };
        self.clock = clock;
        self.stale = stale;
        self.pulled = pulled;
        self.kept = kept;
        self.kept_from.replace(kept_from);
        self.returning = returning;
        self.seen_changed = seen_changed;
        self.dry = dry;
        self.found_at = found_at;
        self.routed = routed;
        self.checking = checking;
        self.touched = touched;
        ran
    }
}

/// A call's statements as the transaction runs them, each argument a constant in them, the last
/// one's first row alone fetched where its first row alone is the answer.
pub(in crate::read) fn statements_of(
    owed: &Owed,
    catalog: &crate::catalog::Catalog,
) -> Result<Vec<String>> {
    let g = &owed.g;
    let given = owed
        .values
        .iter()
        .zip(&g.args)
        .map(|(v, &t)| constant(v, t))
        .collect::<Result<Vec<Expr>>>()?;
    let relations = relations_of(catalog);
    let texts: Vec<&String> = g.before.iter().chain(g.question.as_ref()).collect();
    let mut out = Vec::with_capacity(texts.len());
    for (at, text) in texts.iter().enumerate() {
        if let Some(command) = super::call::transaction_command(text) {
            return Err(Error::coded(
                "0A000",
                format!("{command} is not allowed in an SQL function"),
            ));
        }
        // Each table it reads without ONLY read with every table under it; its own write of a
        // table heading others, or its WITH's, run on each table under it as the statement's is.
        let through = match crate::hierarchy::with_per_table(catalog, text) {
            Some(_) => None,
            None => crate::hierarchy::through_split(catalog, text)?,
        };
        let text = through.as_deref().unwrap_or(text);
        // ONLY before a table heading others kept in the statement run.
        let (marked, only) = only_marked(catalog, text);
        let text = marked.as_deref().unwrap_or(text);
        let scanned = crate::read::spelled::scanned(text, catalog.release)?;
        let spelled = crate::read::spelled::spelled(&scanned)?;
        let mut parsed = crate::read::image::parse_sql(&spelled)?;
        for st in &mut parsed {
            parameters_named(st, &g.name, &g.names, &g.args, Some(&relations), &|n| {
                given[n - 1].clone()
            });
        }
        // One row is fetched of a question: where it says no more, and may give more, it is told so.
        let last = at + 1 == texts.len();
        if let ([Statement::Query(q)], true, true) = (parsed.as_mut_slice(), last, owed.one) {
            if q.limit_clause.is_none() && q.fetch.is_none() && !one_row(q) {
                q.limit_clause = Some(sqlparser::ast::LimitClause::LimitOffset {
                    limit: Some(crate::read::image::parse_expr("1")?),
                    offset: None,
                    limit_by: Vec::new(),
                });
            }
        }
        let mut statement = parsed
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; ");
        for (mark, written) in &only {
            statement = statement.replace(mark, written);
        }
        out.push(statement);
    }
    Ok(out)
}

/// Whether a question gives one row at most: a SELECT of aggregates alone, grouped by nothing.
fn one_row(q: &sqlparser::ast::Query) -> bool {
    use sqlparser::ast::{GroupByExpr, SelectItem, SetExpr};
    let SetExpr::Select(s) = q.body.as_ref() else {
        return false;
    };
    let aggregate = |e: &Expr| match e {
        Expr::Function(f) => {
            f.over.is_none()
                && f.name.0.last().and_then(|p| p.as_ident()).is_some_and(|i| {
                    crate::read::pipeline::is_aggregate(&i.value.to_lowercase())
                })
        }
        _ => false,
    };
    matches!(&s.group_by, GroupByExpr::Expressions(g, _) if g.is_empty())
        && !s.projection.is_empty()
        && s.projection.iter().all(|item| match item {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => aggregate(e),
            _ => false,
        })
}

/// A body's statement with each table heading others that it names after ONLY written as one
/// quoted name, which the reading of the statement keeps; and each such name with its words.
fn only_marked(
    catalog: &crate::catalog::Catalog,
    text: &str,
) -> (Option<String>, Vec<(String, String)>) {
    use sqlparser::tokenizer::Token;
    if !text.to_ascii_lowercase().contains("only") {
        return (None, Vec::new());
    }
    let Ok(spans) = crate::read::statement::spans(text) else {
        return (None, Vec::new());
    };
    let solid: Vec<&(Token, usize, usize)> = spans
        .iter()
        .filter(|t| !matches!(t.0, Token::Whitespace(_) | Token::EOF))
        .collect();
    let word = |i: usize| match solid.get(i).map(|t| &t.0) {
        Some(Token::Word(w)) if w.quote_style.is_none() => Some(w.value.to_ascii_uppercase()),
        _ => None,
    };
    let mut swaps: Vec<(usize, usize, String, String)> = Vec::new();
    for i in 1..solid.len() {
        if word(i).as_deref() != Some("ONLY")
            || !matches!(word(i - 1).as_deref(), Some("FROM" | "JOIN" | "UPDATE"))
        {
            continue;
        }
        let paren = solid.get(i + 1).map(|t| &t.0) == Some(&Token::LParen);
        let mut parts = Vec::new();
        let mut j = i + 1 + usize::from(paren);
        while let Some(Token::Word(w)) = solid.get(j).map(|t| &t.0) {
            parts.push(crate::catalog::ident(&sqlparser::ast::Ident {
                value: w.value.clone(),
                quote_style: w.quote_style,
                span: sqlparser::tokenizer::Span::empty(),
            }));
            if solid.get(j + 1).map(|t| &t.0) != Some(&Token::Period) {
                break;
            }
            j += 2;
        }
        if parts.is_empty() || (paren && solid.get(j + 1).map(|t| &t.0) != Some(&Token::RParen)) {
            continue;
        }
        let end = j + usize::from(paren);
        let heads = match catalog.relation_found(&parts.join(".")) {
            Some(crate::path::Found::Own(key)) => catalog.hierarchy.heads(&key),
            _ => false,
        };
        if heads {
            let mark = format!("\"\u{5}only {}\"", swaps.len());
            swaps.push((solid[i].1, solid[end].2, mark, text[solid[i].1..solid[end].2].to_string()));
        }
    }
    if swaps.is_empty() {
        return (None, Vec::new());
    }
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for (from, to, mark, _) in &swaps {
        out.push_str(&text[copied..*from]);
        out.push_str(mark);
        copied = *to;
    }
    out.push_str(&text[copied..]);
    (Some(out), swaps.into_iter().map(|(_, _, m, w)| (m, w)).collect())
}

/// A call's rows: its last statement's answer, its first row alone where that is the answer.
pub(in crate::read) fn rows_of(
    owed: &Owed,
    answer: Option<&arrow::array::RecordBatch>,
) -> Result<Vec<Vec<Value>>> {
    let mut rows = match answer {
        Some(b) => crate::read::pipeline_rows(b)?,
        None => Vec::new(),
    };
    if owed.one {
        rows.truncate(1);
    }
    Ok(rows)
}

/// Whether a reading of a statement calling a body that writes is under way: one on the generation
/// the statement began on, its calls' writes staged past it.
pub(in crate::read) fn reading() -> bool {
    TABS.with(|t| t.borrow().last().is_some_and(|tab| tab.reading))
}

/// Whether the reading under way stopped at a call it has no answer for.
pub(in crate::read) fn owing() -> bool {
    TABS.with(|t| t.borrow().last().is_some_and(|tab| tab.owed.is_some()))
}
