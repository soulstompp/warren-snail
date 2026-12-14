//! Snails opened each on its own and read together, as a host that holds one handle a file reads
//! them: their roots taken at one moment, a question on their tables answered on the roots they
//! hold, and priced from their directories alone, no column page read.

use super::across::{carried_root, Snails};
use super::join::{self, ask_join_within, core_of, needed_of, read_order, reading};
use super::pipeline::{self, batch_of, relation_of, Relation};
use super::spill::{rows_width, Handed, Rows, Run};
use super::walk::Want;
use super::{computed, question, relations, row_bytes, spelled, subqueries, Round, Snail};
use crate::catalog::Table;
use crate::file::Root;
use crate::room::{Room, Sizes};
use crate::{Error, Result};
use arrow::array::RecordBatch;
use std::collections::VecDeque;
use std::rc::Rc;

/// The file a snail was opened on, as a refusal names it.
fn shown(snails: &[&Snail], i: usize) -> String {
    snails[i].reader.path().display().to_string()
}

/// Several snails, each opened on its own, their roots taken at one moment: every root was read as
/// its snail opened; each is read again, and where one changed, every one afresh and again, until
/// none changed between. A root a decision among them carries for one of them, and that snail has
/// not taken, is then read as written, where one of them alone holds the table the decision names
/// it by. The root pages each read past its open.
pub fn at_one_moment(snails: &mut [Snail]) -> Result<Vec<u64>> {
    let before: Vec<u64> = snails.iter().map(Snail::pages_read).collect();
    if snails.len() > 1 {
        loop {
            let mut again = false;
            for s in snails.iter() {
                again |= s.reader.peek_root()?.turn != s.root.turn;
            }
            if !again {
                break;
            }
            for s in snails.iter_mut() {
                s.renew()?;
            }
        }
        let roots: Vec<Root> = snails.iter().map(|s| s.root.clone()).collect();
        let owed = {
            let refs: Vec<&Snail> = snails.iter().collect();
            let holds = |name: &str| {
                let mut at = refs
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.catalog.table_named(name).is_some())
                    .map(|(i, _)| i);
                match (at.next(), at.next()) {
                    (Some(i), None) => Some(i),
                    _ => None,
                }
            };
            let mut owed = Vec::with_capacity(refs.len());
            for i in 0..refs.len() {
                let mut found = None;
                for (d, root) in roots.iter().enumerate().filter(|(d, _)| *d != i) {
                    found = carried_root(
                        &refs,
                        &holds,
                        &|k| shown(&refs, k),
                        (d, root),
                        i,
                        roots[i].turn,
                    )?;
                    if found.is_some() {
                        break;
                    }
                }
                owed.push(found);
            }
            owed
        };
        for (s, root) in snails.iter_mut().zip(owed) {
            if let Some(root) = root {
                s.adopt(root)?;
            }
        }
    }
    Ok(snails
        .iter()
        .zip(before)
        .map(|(s, b)| s.pages_read() - b)
        .collect())
}

/// A question on the tables of snails read together, each snail read on the root it holds, none
/// read again: one round. A question on one snail's tables is read as that snail reads it; one on
/// several snails' tables as a join, each table from its own snail, each snail's part in the
/// round's `snails`. Refused where the snails come from two releases, or two of them hold one
/// name.
pub fn answer_together(snails: &[&Snail], sql: &str) -> Result<(RecordBatch, Round)> {
    if let [one] = snails {
        return one.answer(sql, None);
    }
    let (catalog, at) = Snails::merged(snails, &|i| shown(snails, i), &Snails::ranges(snails))?;
    let q = question::parse(&catalog, sql)?;
    let at: Vec<(usize, usize)> = q.sides.iter().map(|s| at[s.table]).collect();
    let mut read: Vec<usize> = at.iter().map(|&(s, _)| s).collect();
    read.sort();
    read.dedup();
    match read.as_slice() {
        [one] => snails[*one].answer(sql, None),
        _ => ask_join_within(snails, &at, &q, false, None),
    }
}

/// What a round makes of its answer, as it makes it: the batches its room holds, and the rows past it
/// written, or those a pipeline left lying in the room and past it.
struct Lying {
    room: Rc<Room>,
    batches: VecDeque<(RecordBatch, u64)>,
    past: Option<Run>,
    rows: Option<Rows>,
    names: Vec<String>,
}

impl Lying {
    /// A batch of the answer: held where the room has room for it and no row before it was written;
    /// its rows written otherwise.
    fn take(&mut self, b: RecordBatch) -> Result<()> {
        if b.num_rows() == 0 {
            return Ok(());
        }
        if self.names.is_empty() {
            self.names = b
                .schema()
                .fields()
                .iter()
                .map(|f| f.name().clone())
                .collect();
        }
        let bytes = b.get_array_memory_size() as u64;
        if self.past.is_none() && self.room.hold(bytes) {
            self.batches.push_back((b, bytes));
            return Ok(());
        }
        let run = self.past.get_or_insert_with(Run::past);
        for row in relation_of(&b)?.rows {
            run.push(row)?;
        }
        Ok(())
    }

    /// Those rows written, ready to read back after the batches held.
    fn done(mut self) -> Result<Answers> {
        let mut rows = self.rows.take();
        if let Some(run) = self.past.take() {
            run.seal()?;
            rows = Some(Rows::one(run));
        }
        Ok(Answers {
            batches: self.batches,
            rows: rows.map(Rows::handed),
            names: self.names,
        })
    }
}

/// A round's answer once it is made: the batches its room holds, then its rows in the room and past
/// it, a chunk at a time.
struct Answers {
    batches: VecDeque<(RecordBatch, u64)>,
    rows: Option<Handed>,
    names: Vec<String>,
}

/// A round's answer handed out a batch at a time, its reads done: `next_batch` hands out each, read
/// back from what the round's room holds and from what it wrote past it, and `round` says what it has
/// read and written so far. The round's spill closes as this goes.
#[non_exhaustive]
pub struct Answering {
    room: Rc<Room>,
    round: Round,
    answers: Answers,
    in_hand: u64,
}

impl Answering {
    /// The next batch of the answer; none once every row has come.
    pub fn next_batch(&mut self) -> Result<Option<RecordBatch>> {
        self.room.landed(std::mem::take(&mut self.in_hand));
        if let Some((b, bytes)) = self.answers.batches.pop_front() {
            self.room.let_go(bytes);
            self.room.handed(bytes);
            self.in_hand = bytes;
            return Ok(Some(b));
        }
        let Some(rows) = self.answers.rows.as_mut() else {
            return Ok(None);
        };
        let Some(rows) = rows.next_chunk()? else {
            return Ok(None);
        };
        self.in_hand = rows_width(&rows);
        self.room.handed(self.in_hand);
        batch_of(&Relation {
            names: self.answers.names.clone(),
            rows,
            order: None,
        })
        .map(Some)
    }

    /// The rest of the answer as one batch, for a caller that holds its answer whole.
    pub fn whole(&mut self) -> Result<RecordBatch> {
        let Some(first) = self.next_batch()? else {
            return batch_of(&Relation {
                names: self.answers.names.clone(),
                rows: Vec::new(),
                order: None,
            });
        };
        let Some(second) = self.next_batch()? else {
            return Ok(first);
        };
        let mut whole = relation_of(&first)?;
        whole.rows.extend(relation_of(&second)?.rows);
        while let Some(b) = self.next_batch()? {
            whole.rows.extend(relation_of(&b)?.rows);
        }
        batch_of(&whole)
    }

    /// What the round has read, the most it has held, and the pages it has written past its room and
    /// read back.
    pub fn round(&self) -> Round {
        let mut round = self.round.clone();
        round.bytes_held = self.room.most();
        (round.spill_pages_written, round.spill_pages_read) = self.room.spill_pages();
        round
    }
}

/// A question on the tables of snails read together, on the roots they hold: one round in a room of
/// its own that `sizes` gives, read whole before this returns, what it holds of its answer counted in
/// that room and the rest written past it. A second round may begin while its answer is handed out.
pub fn begin_together(snails: &[&Snail], sql: &str, sizes: Sizes) -> Result<Answering> {
    let room = Room::new(sizes);
    room.hold_answer();
    let _rooms = InRoom::of(snails, &room);
    let entered = crate::room::entered(&room);
    let mut lying = Lying {
        room: room.clone(),
        batches: VecDeque::new(),
        past: None,
        rows: None,
        names: Vec::new(),
    };
    let round = answer_lying(snails, sql, &mut lying)?;
    let answers = lying.done()?;
    room.let_go_pages();
    drop(entered);
    Ok(Answering {
        room,
        round,
        answers,
        in_hand: 0,
    })
}

/// While it lives, snails read in a room given: each its own again as it goes.
struct InRoom<'s>(Vec<(&'s Snail, Rc<Room>)>);

impl<'s> InRoom<'s> {
    fn of(snails: &[&'s Snail], room: &Rc<Room>) -> InRoom<'s> {
        InRoom(
            snails
                .iter()
                .map(|&s| {
                    let own = s.reader.room();
                    s.reader.hold_rounds_in(room.clone());
                    (s, own)
                })
                .collect(),
        )
    }
}

impl Drop for InRoom<'_> {
    fn drop(&mut self) {
        for (s, own) in self.0.drain(..) {
            s.reader.hold_rounds_in(own);
        }
    }
}

/// A question read as the snail reads it, its answer laid in `lying`. Where it reads as a round on its
/// tables' orders it is read so, a join's rows laid out a block's at a time, and a grouping's stopping
/// should its groups pass the room; what it does not read so, and what stops, a pipeline over the
/// snails' relations reads.
fn answer_lying(snails: &[&Snail], sql: &str, lying: &mut Lying) -> Result<Round> {
    let sql = &*spelled::scanned(sql, snails[0].catalog.release)?;
    question::unlocked_words(sql)?;
    relations::unread_clauses(sql)?;
    let sql = &*spelled::spelled(sql)?;
    relations::ctid_refused(sql)?;
    let parsed = super::image::parse_sql(sql)?;
    let [sqlparser::ast::Statement::Query(asked)] = parsed.as_slice() else {
        return Err(Error::new("a question is one SELECT"));
    };
    question::unlocked(asked)?;
    let (catalog, tables_at) = Snails::merged(snails, &|i| shown(snails, i), &Snails::ranges(snails))?;
    let by_pipeline = computed(&catalog, asked)?.is_some()
        || subqueries::held(asked)
        || pipeline::is_pipeline(asked)
        || relations::is_set_operation(asked)
        || relations::is_values(asked)
        || pipeline::tests_null_by_rows(&catalog, asked)
        || pipeline::reads_per_row(&catalog, asked)
        || relations::names_a_view(&catalog, asked);
    // A grouping expected to make more groups than the room holds goes to the pipeline before it
    // reads; one that makes more than expected writes those past the room and goes on.
    let mut estimated = 0;
    if let (false, Ok(q)) = (by_pipeline, question::parse(&catalog, sql)) {
        let grouped = matches!(q.select, question::Select::Groups { .. });
        if grouped || (q.order.is_empty() && q.sides.len() > 1) {
            let at: Vec<(usize, usize)> = q.sides.iter().map(|s| tables_at[s.table]).collect();
            let past = match &q.select {
                question::Select::Groups { keys, items } => {
                    let (groups, pages) = expected_groups(snails, &at, &q)?;
                    estimated = pages;
                    let width = 32 * (keys.len() + items.len()) as u64;
                    lying.room.answer_past(groups.saturating_mul(width))
                }
                question::Select::Rows(_) => false,
            };
            if !past {
                match read_lying(snails, &at, q, grouped, lying) {
                    Err(e) if join::past_the_room(&e) => {}
                    done => return done.map(|r| with_directory_pages(r, estimated)),
                }
            }
        }
    }
    let written = pipeline::windows::written(&spelled::between_written(asked))?;
    let written = computed(&catalog, &written)?.unwrap_or(written);
    let across = relations::Across {
        snails: snails.to_vec(),
        at: &tables_at,
        catalog: &catalog,
        ranges: &[],
    };
    let (rows, names, round) = relations::answer_rows(&across, &written, &[])?;
    lying.rows = Some(rows);
    lying.names = names;
    Ok(with_directory_pages(round, estimated))
}

/// A round with `pages` more directory pages read, those its grouping's estimate read.
fn with_directory_pages(mut round: Round, pages: u64) -> Round {
    round.directory_pages += pages;
    round.directory_pages_predicted += pages;
    round
}

/// The distinct values PostgreSQL's planner takes for a column it holds no statistics of
/// (`selfuncs.h`, `DEFAULT_NUM_DISTINCT`).
pub(super) const DEFAULT_DISTINCT: u64 = 200;

/// The groups a grouping is expected to make before it reads, as PostgreSQL's planner estimates
/// them (`estimate_num_groups`): the product over its tables of its keys' distinct values among
/// each table's rows (`distinct_of`); and the directory pages read for it, each such table's top.
fn expected_groups(
    snails: &[&Snail],
    at: &[(usize, usize)],
    q: &question::Question,
) -> Result<(u64, u64)> {
    let question::Select::Groups { keys, .. } = &q.select else {
        return Ok((1, 0));
    };
    let (mut groups, mut pages) = (1u64, 0u64);
    for (side, &(s, t)) in at.iter().enumerate() {
        let mine: Vec<&question::Key> = keys.iter().filter(|k| k.col().side == side).collect();
        if mine.is_empty() {
            continue;
        }
        let table = &snails[s].catalog.tables[t];
        let o = table.orders.iter().position(|o| o.table_order).unwrap_or(0);
        let (_, entries, read) = snails[s].top(table, o)?;
        pages += read;
        let rows: u64 = entries.iter().map(|e| e.rows as u64).sum();
        let keys: Vec<(usize, bool)> = mine
            .iter()
            .map(|k| (k.col().column, matches!(k, question::Key::Month(_))))
            .collect();
        let (distinct, counted) = distinct_of(snails[s], table, &keys, rows, rows, DEFAULT_DISTINCT)?;
        pages += counted;
        groups = groups.saturating_mul(distinct.max(1));
    }
    Ok((groups, pages))
}
/// A grouping, or a join's rows, read along its tables' orders: a join's rows laid out as they are
/// made, a grouping's one batch once its groups are made.
fn read_lying(
    snails: &[&Snail],
    at: &[(usize, usize)],
    mut q: question::Question,
    grouped: bool,
    lying: &mut Lying,
) -> Result<Round> {
    let (batch, round) = match (grouped, q.sides.len()) {
        (true, 1) => {
            let (snail, table) = at[0];
            q.sides[0].table = table;
            snails[snail].ask_one(&q, None)?
        }
        (true, _) => ask_join_within(snails, at, &q, true, None)?,
        (false, _) => {
            let mut lay = |b: RecordBatch| lying.take(b);
            ask_join_within(snails, at, &q, true, Some(super::join::Hand::Batches(&mut lay)))?
        }
    };
    lying.take(batch)?;
    Ok(round)
}

/// One table's part of a round priced from its directory alone: the order it would be read along
/// by its own conditions, the directory pages the pricing read, and its column pages. A table read
/// by its own conditions is priced exactly. A table kept to the keys of a table read before it is
/// priced between the fewest pages those keys allow, none, and the most, those its own conditions
/// read; its estimate is the round of one key along the order those keys fix, once for each row
/// the counts estimate the table it is kept to holds, within the two.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct TablePrice {
    pub table: String,
    /// Its place among the question's tables, as FROM names them.
    pub side: usize,
    /// Where it is kept, the place of the table whose keys it is kept to.
    pub kept_by: Option<usize>,
    pub order: String,
    /// Whether it is kept to the keys of a table read before it, its walk narrowed by them.
    pub kept: bool,
    pub directory_pages: u64,
    /// The directory pages a round goes on to read of the maps of the blocks it reaches.
    pub map_pages: u64,
    pub column_pages_low: u64,
    pub column_pages_high: u64,
    pub column_pages_estimate: u64,
    /// The column pages of the round of one key, where it is kept.
    pub key_column_pages: Option<u64>,
    /// The rows its own conditions hold, as the counts bound and estimate them, and the table's.
    pub rows_low: u64,
    pub rows_high: u64,
    pub rows_estimate: u64,
    pub table_rows: u64,
    /// The bytes a round holds of it at most: the most rows, each at its columns' held widths, or the
    /// bytes they take in the pages it reads where those are more; none where it reads no column page.
    pub held_bytes: u64,
}

/// A question on the tables of snails read together, priced from their directories alone, on the
/// roots they hold: each table as the round would read it, in the order it would read them.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Priced {
    pub tables: Vec<TablePrice>,
}

impl Priced {
    /// The sums over its tables: directory pages, and the fewest, the most and the estimated
    /// column pages.
    pub fn directory_pages(&self) -> u64 {
        self.tables.iter().map(|t| t.directory_pages).sum()
    }

    /// The directory pages a round goes on to read of the maps of the blocks it reaches.
    pub fn map_pages(&self) -> u64 {
        self.tables.iter().map(|t| t.map_pages).sum()
    }

    pub fn column_pages(&self) -> (u64, u64, u64) {
        self.tables.iter().fold((0, 0, 0), |(l, h, e), t| {
            (
                l + t.column_pages_low,
                h + t.column_pages_high,
                e + t.column_pages_estimate,
            )
        })
    }

    /// The order each table would be read along, the first read first.
    pub fn order(&self) -> String {
        self.tables
            .iter()
            .map(|t| t.order.as_str())
            .collect::<Vec<_>>()
            .join("+")
    }
}

/// A question on the tables of snails read together priced from their directories alone, on the
/// roots they hold, no column page read: the order the round reads its tables in, and each table's
/// part. Refused as `answer_together` refuses it.
pub fn price_together(snails: &[&Snail], sql: &str) -> Result<Priced> {
    let (catalog, at) = Snails::merged(snails, &|i| shown(snails, i), &Snails::ranges(snails))?;
    let q = question::parse(&catalog, sql)?;
    let at: Vec<(usize, usize)> = q.sides.iter().map(|s| at[s.table]).collect();
    if let [(s, _)] = at.as_slice() {
        let p = snails[*s].price(sql, None)?;
        return Ok(Priced {
            tables: vec![TablePrice {
                table: catalog.tables[q.sides[0].table].name.clone(),
                side: 0,
                kept_by: None,
                order: p.order,
                kept: false,
                directory_pages: p.directory_pages,
                map_pages: p.map_pages,
                column_pages_low: p.column_pages,
                column_pages_high: p.column_pages,
                column_pages_estimate: p.column_pages,
                key_column_pages: None,
                rows_low: p.rows_low,
                rows_high: p.rows_high,
                rows_estimate: p.rows_estimate,
                table_rows: p.table_rows,
                held_bytes: p.rows_high.saturating_mul(p.row_bytes),
            }],
        });
    }
    let tables: Vec<&Table> = at
        .iter()
        .map(|&(s, t)| &snails[s].catalog.tables[t])
        .collect();
    let sides: Vec<question::Side> = q
        .sides
        .iter()
        .zip(&at)
        .map(|(side, &(_, t))| {
            let mut side = side.clone();
            side.table = t;
            side
        })
        .collect();
    let order = read_order(&q, &tables);
    let (_, stream) = core_of(&q, &order);
    let last = *order.last().unwrap();
    let (needed, _) = needed_of(&q);
    let mut rows = vec![0u64; q.sides.len()];
    let mut out = Vec::with_capacity(order.len());
    for (i, &side) in order.iter().enumerate() {
        let snail = snails[at[side].0];
        let table = tables[side];
        let r = reading(&q, &order, i, table, stream && side == last, &needed[side]);
        let want = Want {
            table,
            side: &sides[side],
            columns: r.columns.iter().map(|c| c.0).collect(),
            countable: None,
            keys: None,
        };
        let before = snail.touched();
        let part = snail.part(&want, None)?;
        let own = part.plan.column_pages;
        rows[side] = (part.plan.rows_estimate.round() as u64).clamp(part.rows.0, part.rows.1);
        let point = match (r.by.first(), r.led.as_ref()) {
            (Some(&(by, _)), Some(meets)) => {
                let given: Vec<usize> = meets.iter().map(|m| m.a.column).collect();
                snail
                    .point_of(&want, &given)?
                    .map(|p| (by, p.column_pages, p.order))
            }
            _ => None,
        };
        // Its element strands, where a round reads them first, then the rows by their keys.
        let strand = match (&point, snail.along_elements(&q, &want, None)?) {
            (None, super::elements::Along::Strands(c)) => c.strand_pages(),
            _ => 0,
        };
        let (low, estimate) = match &point {
            Some((by, one, _)) => (0, rows[*by].saturating_mul(*one).min(own)),
            None if strand > 0 => (strand.min(own), own),
            None => (own, own),
        };
        out.push(TablePrice {
            table: table.name.clone(),
            side,
            kept_by: point.as_ref().map(|p| p.0),
            order: match &point {
                Some((_, _, along)) => along.clone(),
                None => table.orders[part.plan.walk.order].name.clone(),
            },
            kept: point.is_some(),
            directory_pages: snail.touched() - before,
            map_pages: part.plan.map_pages,
            column_pages_low: low,
            column_pages_high: own + strand,
            column_pages_estimate: estimate,
            key_column_pages: point.as_ref().map(|p| p.1),
            rows_low: part.rows.0,
            rows_high: part.rows.1,
            rows_estimate: rows[side],
            table_rows: part.table_rows,
            held_bytes: part.rows.1.saturating_mul(row_bytes(
                &part.plan,
                table,
                r.columns.iter().map(|c| c.0),
            )),
        });
    }
    Ok(Priced { tables: out })
}

/// The most a round priced so reads in a room, and the directory pages this pricing read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Stopped {
    pub column_pages_most: u64,
    pub directory_pages: u64,
}

/// What a question on the tables of snails read together reads at most in a room of `room` bytes, where
/// its round may stop for that room: each table it may read before it stops, at the most `priced` gives;
/// then each table as the pipeline taking it up reads it, by the columns the question names and its own
/// conditions where no outer join may leave it NULL, at the most its orders' tops give. The last table a
/// join meets as it reads is never read before a stop, where the round is no grouping. Where the room
/// holds what the counts say the round may hold, its pages are `priced`'s; a question the pipeline reads
/// from the first is no stop, but reads as the pipeline does.
pub fn price_stopped(snails: &[&Snail], sql: &str, priced: &Priced, room: u64) -> Result<Stopped> {
    let (catalog, tables_at) = Snails::merged(snails, &|i| shown(snails, i), &Snails::ranges(snails))?;
    let q = question::parse(&catalog, sql)?;
    let at: Vec<(usize, usize)> = q.sides.iter().map(|s| tables_at[s.table]).collect();
    let tables: Vec<&Table> = at
        .iter()
        .map(|&(s, t)| &snails[s].catalog.tables[t])
        .collect();
    let order = read_order(&q, &tables);
    let (_, stream) = core_of(&q, &order);
    let last = *order.last().unwrap();
    let many = q.sides.len() > 1;
    let groups = match &q.select {
        question::Select::Groups { keys, items } => Some(32 * (keys.len() + items.len()) as u64),
        _ => None,
    };
    let before_a_stop = groups.is_some() || (q.order.is_empty() && many);
    let (rows, held) = priced.tables.iter().fold((1u64, 0u64), |(r, h), t| {
        (
            r.saturating_mul(t.rows_high.max(1)),
            h.saturating_add(t.held_bytes),
        )
    });
    let may_stop = q.sides.len() > 2
        || (many && !stream)
        || held.saturating_mul(2) > room
        || groups.is_some_and(|g| rows.saturating_mul(g) > room);
    let high = priced.column_pages().1;
    if before_a_stop && !may_stop {
        return Ok(Stopped {
            column_pages_most: high,
            directory_pages: 0,
        });
    }
    let mut most = 0u64;
    if before_a_stop {
        for t in &priced.tables {
            if !(stream && many && groups.is_none() && t.side == last) {
                most += t.column_pages_high;
            }
        }
    }
    let parsed = super::image::parse_sql(&spelled::spelled(sql)?)?;
    let named = relations::Named::of(
        &parsed
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" "),
    );
    let mut directory_pages = 0;
    for (side, &(s, t)) in at.iter().enumerate() {
        let snail = snails[s];
        let table = &snail.catalog.tables[t];
        let mut own = q.sides[side].clone();
        own.table = t;
        if q.nullable(side) {
            own = question::Side {
                table: t,
                goes_by: own.goes_by,
                conds: Vec::new(),
                texts: Vec::new(),
                nulls: Vec::new(),
                empty: false,
                ops: Vec::new(),
            };
        }
        let mut columns: Vec<usize> = relations::stored(table)
            .filter(|&c| named.names(Some(&q.sides[side].goes_by), &table.columns[c].name))
            .collect();
        if columns.is_empty() {
            columns.extend(relations::stored(table).next());
        }
        let want = Want {
            table,
            side: &own,
            columns,
            countable: None,
            keys: None,
        };
        let (pages, read) = snail.most_at_tops(&want)?;
        directory_pages += read;
        most += pages;
    }
    Ok(Stopped {
        column_pages_most: most.max(high),
        directory_pages,
    })
}

/// The directory pages an estimate of a column's distinct values reads at most of the order that
/// leads with it.
const DISTINCT_PAGES: u64 = 16;

/// The distinct values of `columns` of a table of `table_rows` rows among `rows` of them, as
/// PostgreSQL's planner estimates them (`estimate_num_groups`): `table_rows` where they hold a
/// unique order's columns; else the product of each column's (a month's twelve, a boolean's two, a
/// column an order leads with the places its directory counts, where it counts every one within
/// `DISTINCT_PAGES`, any other `unknown`), at most `table_rows`, then taken to `rows` as
/// `estimate_num_groups` takes a relation's to its rows, at most `rows`. Each column is
/// `(column, month)`. And the directory pages read.
pub(super) fn distinct_of(
    snail: &Snail,
    table: &Table,
    columns: &[(usize, bool)],
    rows: u64,
    table_rows: u64,
    unknown: u64,
) -> Result<(u64, u64)> {
    let plain: Vec<usize> = columns.iter().filter(|c| !c.1).map(|c| c.0).collect();
    let unique = table.orders.iter().any(|o| {
        o.unique
            && o.predicate.is_none()
            && !o.levels.is_empty()
            && o.levels
                .iter()
                .all(|l| matches!(l, crate::catalog::Level::Column(c) if plain.contains(c)))
    });
    let mut pages = 0;
    let mut d = 1u64;
    for &(c, month) in columns {
        let one = match month {
            true => 12,
            false if unique => 1,
            false if table.column_at(c).ty == crate::catalog::ColumnType::Boolean => 2,
            false if crate::catalog::is_system(c) => unknown,
            false => {
                let name = &table.columns[c].name;
                match snail.level_counts(&table.name, name, DISTINCT_PAGES)? {
                    Some(l) => {
                        pages += l.directory_pages;
                        match l.places {
                            Some(p) if !l.unique && l.whole => (p.len() as u64).max(1),
                            _ => unknown,
                        }
                    }
                    None => unknown,
                }
            }
        };
        d = d.saturating_mul(one);
    }
    let d = match unique {
        true => table_rows,
        false => d.min(table_rows),
    };
    // A relation's distinct values among the rows its conditions leave (`selfuncs.c`).
    let d = match (rows < table_rows, d) {
        (true, d) if d > 0 => {
            let (t, r, d) = (table_rows as f64, rows as f64, d as f64);
            (d * (1.0 - ((t - r) / t).powf(t / d))).ceil() as u64
        }
        (_, d) => d,
    };
    Ok((d.clamp(1, rows.max(1)), pages))
}
