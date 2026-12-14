//! Two tables met along the orders both arrive in. Where a join's equalities lead an order of each
//! table, in the same order and compared alike, each table is read block by block along its order,
//! each block's rows put in their order, and the two met as their keys come: a run of one key held
//! on each side, a run crossing a block's end holding the blocks it lies in, never a table whole.

use super::answer::{Answer, Cell, Dict};
use super::held::{At, Cells};
use super::join::{compares, part_at, passes};
use super::question::{Cmp, Key, Meet, Question, Side, Test};
use super::walk::{Sink, Want};
use super::{Part, Round, Snail};
use crate::catalog::{Column, ColumnType, Level, Table};
use crate::{Error, Result};
use std::cmp::Ordering;
use std::collections::VecDeque;

/// A join two tables' orders meet along.
pub(super) struct Shape {
    /// The table every row of which the join reads on: a LEFT JOIN's kept table, an inner join's
    /// first; and the other.
    first: usize,
    second: usize,
    /// Whether a row of the first that meets none is kept, the second NULL.
    outer: bool,
    /// The equalities, written from the first, in the order of the levels they lead.
    keys: Vec<Meet>,
    /// What a pair is read on besides: its other comparisons, and its ON's tests.
    tests: Vec<Test>,
    /// The order of each table the equalities lead, by side.
    orders: [usize; 2],
}

/// Whether two columns' values are met by `=` as the orders they lead order them: integers among
/// themselves, or text with no collation of its own; each column of no domain, library or array.
pub(super) fn alike(a: &Column, b: &Column) -> bool {
    let plain = |c: &Column| {
        c.collation.is_none() && c.library.is_none() && c.domain.is_none() && c.dims == 0
    };
    let int = |t: ColumnType| matches!(t, ColumnType::Int2 | ColumnType::Int4 | ColumnType::Int8);
    let text = |t: ColumnType| matches!(t, ColumnType::Text(None));
    plain(a) && plain(b) && ((int(a.ty) && int(b.ty)) || (text(a.ty) && text(b.ty)))
}

/// The orders of a table whose leading levels are these columns, each once, ascending, holding
/// every row: each with the place among `columns` of each level, outermost first; the table's own
/// order first.
fn led_by(table: &Table, columns: &[usize]) -> Vec<(usize, Vec<usize>)> {
    let k = columns.len();
    let own = table.orders.iter().position(|o| o.table_order);
    let each = own
        .into_iter()
        .chain((0..table.orders.len()).filter(|&o| Some(o) != own));
    let mut out = Vec::new();
    for oi in each {
        let o = &table.orders[oi];
        if o.levels.len() < k || o.predicate.is_some() || o.desc[..k].iter().any(|&d| d) {
            continue;
        }
        let places: Option<Vec<usize>> = o.levels[..k]
            .iter()
            .map(|l| match l {
                Level::Column(c) => columns.iter().position(|x| x == c),
                _ => None,
            })
            .collect();
        if let Some(p) = places {
            let mut seen = p.clone();
            seen.sort_unstable();
            seen.dedup();
            if seen.len() == k {
                out.push((oi, p));
            }
        }
    }
    out
}

/// The join a question on two tables makes, where its equalities lead an order of each table in the
/// same order: an inner join, a LEFT JOIN or a RIGHT JOIN; none for any other.
pub(super) fn shape(q: &Question, tables: &[&Table]) -> Option<Shape> {
    if q.sides.len() != 2 || q.full || q.sample.is_some() {
        return None;
    }
    let (first, outer, meets, mut tests) = match q.outer.as_slice() {
        [] => (0, false, q.meets.clone(), Vec::new()),
        [o] if q.meets.is_empty() => (1 - o.side, true, o.meets.clone(), o.tests.clone()),
        _ => return None,
    };
    let second = 1 - first;
    let mut keys = Vec::new();
    for m in meets {
        let m = m.seen_from(first);
        if m.a.side != first || m.b.side != second {
            return None;
        }
        match m.op {
            Cmp::Eq => keys.push(m),
            _ => tests.push(Test::Two(m)),
        }
    }
    let system = |c: usize| crate::catalog::is_system(c);
    if keys.is_empty()
        || keys
            .iter()
            .any(|m| system(m.a.column) || system(m.b.column))
    {
        return None;
    }
    let differ = |m: &Meet| {
        !alike(
            &tables[first].columns[m.a.column],
            &tables[second].columns[m.b.column],
        )
    };
    if keys.iter().any(differ) {
        return None;
    }
    let a: Vec<usize> = keys.iter().map(|m| m.a.column).collect();
    let b: Vec<usize> = keys.iter().map(|m| m.b.column).collect();
    for (oa, pa) in led_by(tables[first], &a) {
        if let Some((ob, _)) = led_by(tables[second], &b)
            .into_iter()
            .find(|(_, pb)| *pb == pa)
        {
            let mut orders = [0; 2];
            orders[first] = oa;
            orders[second] = ob;
            return Some(Shape {
                first,
                second,
                outer,
                keys: pa.iter().map(|&i| keys[i]).collect(),
                tests,
                orders,
            });
        }
    }
    None
}

/// Whether a question's two tables can be met along their orders: its join has a shape, and each
/// order holds every column the join reads of its table.
pub(super) fn can_meet(q: &Question, tables: &[&Table]) -> bool {
    let Some(shape) = shape(q, tables) else {
        return false;
    };
    let (needed, _) = super::join::needed_of(q);
    [shape.first, shape.second].into_iter().all(|side| {
        let order = &tables[side].orders[shape.orders[side]];
        shape
            .keys
            .iter()
            .map(|m| match side == shape.first {
                true => m.a.column,
                false => m.b.column,
            })
            .chain(needed[side].iter().map(|c| c.0))
            .all(|c| order.holds(c))
    })
}

/// A key's value as the orders compare it, where the join meets it so.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Plain<'a> {
    Int(i64),
    Bytes(&'a [u8]),
}

fn plain(a: At<'_>) -> Option<Plain<'_>> {
    match a {
        At::Int(x) => Some(Plain::Int(x)),
        At::Text(t) => Some(Plain::Bytes(t)),
        At::Cell(Cell::Int(x)) => Some(Plain::Int(*x)),
        At::Cell(Cell::Text(t)) => Some(Plain::Bytes(t.0.data())),
        _ => None,
    }
}

/// The same, held past its block.
enum Owned {
    Int(i64),
    Bytes(Vec<u8>),
}

impl Plain<'_> {
    fn owned(&self) -> Owned {
        match self {
            Plain::Int(x) => Owned::Int(*x),
            Plain::Bytes(b) => Owned::Bytes(b.to_vec()),
        }
    }

    fn against(&self, o: &Owned) -> Ordering {
        match (self, o) {
            (Plain::Int(x), Owned::Int(y)) => x.cmp(y),
            (Plain::Bytes(x), Owned::Bytes(y)) => (*x).cmp(&y[..]),
            (Plain::Int(_), Owned::Bytes(_)) => Ordering::Less,
            (Plain::Bytes(_), Owned::Int(_)) => Ordering::Greater,
        }
    }
}

/// How two key values compare, neither NULL: as their orders order them.
fn key_cmp(a: At<'_>, b: At<'_>, ty: ColumnType) -> Ordering {
    match (plain(a), plain(b)) {
        (Some(x), Some(y)) => x.cmp(&y),
        _ => part_at(a, ty).cmp(&part_at(b, ty)),
    }
}

/// A row of a read: its block's place in the read, and its own in the block.
type Row = (usize, u32);

/// One block's rows as read, held column-wise: those whose key holds no NULL, in the key's order.
struct Block {
    cells: Cells,
    sorted: Vec<u32>,
    /// For each of its sorted rows, whether its key differs from the one before it there: where a
    /// run of one key begins.
    starts: Vec<bool>,
    /// How many rows each of its rows stands for, where they were given held as one; else one each.
    weights: Option<Vec<u64>>,
    _held: crate::room::Holding,
}

/// Takes one block's rows as they come; set to stop, it takes none and its read reaches no block.
struct Taking {
    cells: Cells,
    dicts: Vec<Dict>,
    rows: u32,
    stop: bool,
}

impl Taking {
    fn new(stop: bool) -> Taking {
        Taking {
            cells: Cells::default(),
            dicts: Vec::new(),
            rows: 0,
            stop,
        }
    }
}

impl Sink for Taking {
    fn dictionaries(&mut self, dicts: &[Dict]) {
        self.dicts = dicts.to_vec();
    }

    fn row(&mut self, cells: &[Cell]) {
        self.cells.push(cells, &self.dicts);
        self.rows += 1;
    }

    fn stopped(&self) -> bool {
        self.stop
    }
}

/// A table's rows a join's round already holds, read with its own conditions: their cells, how
/// many, the columns they are of, and where its alike rows are held as one, how many rows each
/// stands for.
pub(super) struct Given {
    pub(super) cells: Cells,
    pub(super) rows: u32,
    pub(super) columns: Vec<(usize, bool)>,
    pub(super) weights: Option<Vec<u64>>,
}

/// One table read along its order a block at a time, the blocks a run still needs held; or the rows
/// the round already holds of it, as one block put in the key's order, read from no file.
struct Stream<'a> {
    snail: &'a Snail,
    side: usize,
    /// What it reads of the file; none where its rows are given.
    part: Option<Part>,
    /// The rows given, until it takes them as its one block.
    given: Option<Given>,
    want: Want<'a>,
    columns: Vec<(usize, bool)>,
    /// How many of the columns are the key's, and where each of the key's lies among them.
    k: usize,
    keys: Vec<usize>,
    name: String,
    /// The directory pages its pricing touched, and those found held.
    directory: (u64, u64),
    /// The next block of the plan to read; the blocks held, and the first's place in the read; and
    /// where the read stands: a block and a place among its sorted rows.
    next: usize,
    blocks: VecDeque<Block>,
    front: usize,
    at: (usize, usize),
    /// Whether the rows whose key holds a NULL are kept, and those of the blocks read not yet taken.
    keeps_nulls: bool,
    nulls: Vec<Row>,
    /// The last key of the last block that held one, which the next block's first may not lie
    /// before.
    last: Option<Vec<Owned>>,
    /// The pages its reads read from the file, its page maps' among them.
    read: u64,
    done: bool,
}

impl Stream<'_> {
    fn blocks(&self) -> usize {
        self.part
            .as_ref()
            .map_or(0, |p| p.plan.blocks_read() as usize)
    }

    fn at(&self, (b, r): Row, i: usize) -> At<'_> {
        self.blocks[b - self.front].cells.at(r as usize, i)
    }

    fn cell(&self, (b, r): Row, i: usize) -> Cell {
        self.blocks[b - self.front].cells.cell(r as usize, i)
    }

    /// How many rows a row stands for.
    fn weight(&self, (b, r): Row) -> u64 {
        self.blocks[b - self.front]
            .weights
            .as_ref()
            .map_or(1, |w| w[r as usize])
    }

    /// How many rows the rows `rows` stand for.
    fn weights(&self, rows: &[Row]) -> u64 {
        rows.iter().map(|&r| self.weight(r)).sum()
    }

    fn ty(&self, i: usize) -> ColumnType {
        self.want.table.column_at(self.columns[i].0).ty
    }

    /// The `i`-th of the key's values of a row, and its type.
    fn key(&self, row: Row, i: usize) -> At<'_> {
        self.at(row, self.keys[i])
    }

    fn key_ty(&self, i: usize) -> ColumnType {
        self.ty(self.keys[i])
    }

    /// How two rows' keys compare.
    fn rows_cmp(&self, x: Row, y: Row) -> Ordering {
        (0..self.k)
            .map(|i| key_cmp(self.key(x, i), self.key(y, i), self.key_ty(i)))
            .find(|o| *o != Ordering::Equal)
            .unwrap_or(Ordering::Equal)
    }

    /// Reads the next block of its plan, its rows put in the key's order, or takes the rows given as
    /// its one block: whether there was one.
    fn pull(&mut self) -> Result<bool> {
        if let Some(given) = self.given.take() {
            self.place(given.cells, given.rows, given.weights)?;
            return Ok(true);
        }
        let Some(part) = self.part.as_ref().filter(|_| !self.done && self.next < self.blocks())
        else {
            self.done = true;
            return Ok(false);
        };
        let mut taking = Taking::new(false);
        let before = self.snail.reader.pages_read();
        let i = self.next;
        self.snail.scan_blocks(
            &part.plan,
            &self.want,
            &self.columns,
            &mut taking,
            i..i + 1,
        )?;
        self.read += self.snail.reader.pages_read() - before;
        // The block's pages are read into its cells: the room has them back for rows.
        self.snail.reader.read_done();
        self.next += 1;
        self.place(taking.cells, taking.rows, None)?;
        Ok(true)
    }

    /// Lays one block's rows out in the key's order, after the blocks it holds.
    fn place(&mut self, mut cells: Cells, rows: u32, weights: Option<Vec<u64>>) -> Result<()> {
        cells.shut();
        let id = self.front + self.blocks.len();
        let held = crate::room::holding(cells.bytes() + 4 * u64::from(rows));
        self.blocks.push_back(Block {
            cells,
            sorted: Vec::new(),
            starts: Vec::new(),
            weights,
            _held: held,
        });
        let mut sorted = Vec::with_capacity(rows as usize);
        for r in 0..rows {
            match (0..self.k).any(|i| matches!(self.key((id, r), i), At::Null)) {
                true if self.keeps_nulls => self.nulls.push((id, r)),
                true => {}
                false => sorted.push(r),
            }
        }
        // A block's rows written after its sorted ones lie past them: each put in its place. Each
        // row's key is compared with the one before it once, and where a run of one key begins kept.
        let starts = |sorted: &[u32]| -> Option<Vec<bool>> {
            let mut starts = Vec::with_capacity(sorted.len());
            for (i, &r) in sorted.iter().enumerate() {
                starts.push(match i {
                    0 => true,
                    _ => match self.rows_cmp((id, sorted[i - 1]), (id, r)) {
                        Ordering::Less => true,
                        Ordering::Equal => false,
                        Ordering::Greater => return None,
                    },
                });
            }
            Some(starts)
        };
        let starts = match starts(&sorted) {
            Some(s) => s,
            None => {
                sorted.sort_by(|&x, &y| self.rows_cmp((id, x), (id, y)));
                starts(&sorted).expect("rows sorted by their keys")
            }
        };
        // The blocks come in the order: a block's first key lies at or past the last block's last.
        if let (Some(last), Some(&f)) = (&self.last, sorted.first()) {
            let order = (0..self.k)
                .map(|i| {
                    plain(self.key((id, f), i)).map_or(Ordering::Equal, |p| p.against(&last[i]))
                })
                .find(|o| *o != Ordering::Equal);
            if order == Some(Ordering::Less) {
                return Err(Error::new(format!(
                    "{}: a block read along {} holds a key before the last block's",
                    self.want.table.name, self.name
                )));
            }
        }
        if let Some(&z) = sorted.last() {
            self.last = (0..self.k)
                .map(|i| plain(self.key((id, z), i)).map(|p| p.owned()))
                .collect();
        }
        let block = self.blocks.back_mut().unwrap();
        block.sorted = sorted;
        block.starts = starts;
        Ok(())
    }

    /// The row the read stands at, the next blocks read where those held are done.
    fn head(&mut self) -> Result<Option<Row>> {
        loop {
            let (b, p) = self.at;
            let end = self.front + self.blocks.len();
            if b < end {
                let sorted = &self.blocks[b - self.front].sorted;
                if p < sorted.len() {
                    return Ok(Some((b, sorted[p])));
                }
                if b + 1 == end && !self.pull()? {
                    return Ok(None);
                }
                self.at = (b + 1, 0);
            } else if !self.pull()? {
                return Ok(None);
            }
        }
    }

    /// The rows from where the read stands that hold its key, the read past them.
    fn run(&mut self, out: &mut Vec<Row>) -> Result<()> {
        out.clear();
        let Some(first) = self.head()? else {
            return Ok(());
        };
        out.push(first);
        self.at.1 += 1;
        loop {
            // Within a block, the run goes on to where the next begins.
            let (b, p) = self.at;
            let blk = &self.blocks[b - self.front];
            if p < blk.sorted.len() {
                if blk.starts[p] {
                    break;
                }
                out.push((b, blk.sorted[p]));
                self.at.1 += 1;
                continue;
            }
            // At a block's end, on into the next where its first row holds the key.
            match self.head()? {
                Some(q) if self.rows_cmp(first, q) == Ordering::Equal => {
                    out.push(q);
                    self.at.1 += 1;
                }
                _ => break,
            }
        }
        Ok(())
    }

    /// Lets go the blocks before the one the read stands at: none of their rows is met again.
    fn let_go(&mut self) {
        while self.front < self.at.0 && !self.blocks.is_empty() {
            self.blocks.pop_front();
            self.front += 1;
        }
    }

    /// Leaves the blocks it has not read unread, its reader reading no more.
    fn stop(&mut self) -> Result<()> {
        let (i, n) = (self.next, self.blocks());
        let Some(part) = self.part.as_ref().filter(|_| !self.done && i < n) else {
            return Ok(());
        };
        self.snail.scan_blocks(
            &part.plan,
            &self.want,
            &self.columns,
            &mut Taking::new(true),
            i..n,
        )?;
        self.done = true;
        Ok(())
    }

    /// What it read, as one table's part of a join's round. Stopped for its room partway, it
    /// predicted what it read, as C1's join counts a read stopped so. None where its rows were
    /// given: the round counted them where it read them.
    fn round(&self, past_the_room: bool) -> Option<Round> {
        let part = self.part.as_ref()?;
        let plan = &part.plan;
        let maps = plan.maps_read();
        let w = &plan.walk;
        let column_pages_read = self.read - maps.file;
        let (column_pages_predicted, directory_pages_predicted) = match past_the_room {
            true => (
                column_pages_read + plan.held_read(),
                self.directory.0 + maps.touched,
            ),
            false => (plan.column_pages, self.directory.0 + plan.map_pages),
        };
        let (blocks_read, column_pages_unread, directory_pages_unread) = match plan.stopped() {
            Some(s) => {
                self.snail.wasted.borrow_mut().retain(|x| {
                    !(x.table == self.want.side.table
                        && x.order == w.order
                        && s.left.contains(&x.child))
                });
                (s.blocks_read, s.column_pages, s.map_pages)
            }
            None => (plan.blocks_read(), 0, 0),
        };
        Some(Round {
            consulted: part.consulted.clone(),
            directory_pages: self.directory.0 + maps.touched,
            directory_pages_held: self.directory.1 + maps.held,
            directory_pages_predicted,
            column_pages_top_low: w.top.0,
            column_pages_top_high: w.top.1,
            column_pages_low: w.low,
            column_pages_high: w.high,
            column_pages_predicted,
            column_pages_held: plan.held_read(),
            column_pages_read,
            column_pages_unread,
            directory_pages_unread,
            entries: w.statuses.0 + w.statuses.1 + w.statuses.2,
            entries_none: w.statuses.0,
            entries_may: w.statuses.1,
            entries_must: w.statuses.2,
            blocks_read,
            ..Default::default()
        })
    }
}

/// Where the join reads: each table's snail and its place among that snail's tables, the tables,
/// each one's own conditions, and the columns the join reads of each.
pub(super) struct Sources<'r> {
    pub(super) snails: &'r [&'r Snail],
    pub(super) at: &'r [(usize, usize)],
    pub(super) tables: &'r [&'r Table],
    pub(super) sides: &'r [Side],
    pub(super) needed: &'r [Vec<(usize, bool)>],
}

/// Where the rows met go: the answer, what hands it on, and the rows made and handed so far.
struct Out<'o, 'h> {
    answer: &'o mut Answer,
    hand_on: Option<&'h mut (dyn FnMut(&mut Answer) -> Result<()> + 'h)>,
    /// For each of the answer's inputs, whether the first table gives it, and its place among that
    /// table's columns read.
    given: Vec<(bool, usize)>,
    cells: Vec<Cell>,
    made: u64,
    handed: u64,
    /// Where the answer folds what it is given and nothing is read of a pair but its cells: for the
    /// first table and the second, whether it reads a column of that table's beyond the key. A run
    /// of one key is then taken by its counts, never pair by pair.
    by_runs: Option<[bool; 2]>,
}

/// The value a test reads of a pair, NULL where its table's row is.
fn value<'v>(
    s: [&'v Stream; 2],
    rows: [Option<Row>; 2],
    first: usize,
    side: usize,
    column: usize,
    month: bool,
) -> (At<'v>, ColumnType) {
    let i = usize::from(side != first);
    let ty = s[i].want.table.column_at(column).ty;
    let at = s[i].columns.iter().position(|&c| c == (column, month));
    match (rows[i], at) {
        (Some(p), Some(c)) => (s[i].at(p, c), ty),
        _ => (At::Null, ty),
    }
}

/// Whether a pair, or a row of the first with the second NULL, passes a test.
fn holds(s: [&Stream; 2], rows: [Option<Row>; 2], first: usize, t: &Test) -> bool {
    let v = |side, column, month| value(s, rows, first, side, column, month);
    match t {
        Test::One(side, p) => match p.column() {
            Some((c, month)) => {
                let (at, ty) = v(*side, c, month);
                passes(p, at, ty)
            }
            None => passes(p, At::Null, ColumnType::Int8),
        },
        Test::Two(m) => {
            let (x, tx) = v(m.a.side, m.a.column, false);
            let (y, ty) = v(m.b.side, m.b.column, false);
            compares(m.op, &part_at(x, tx), &part_at(y, ty))
        }
    }
}

impl Out<'_, '_> {
    /// A row of the answer from a pair met, or a row of the first alone, where WHERE keeps it.
    fn add(&mut self, s: [&Stream; 2], rows: [Option<Row>; 2], q: &Question, first: usize) {
        if !q.after.iter().all(|t| holds(s, rows, first, t)) {
            return;
        }
        let n = (0..2).filter_map(|i| rows[i].map(|r| s[i].weight(r))).product();
        self.add_times(s, rows, n);
    }

    /// `n` rows of the answer alike: a pair's, or a row of the first alone, given `n` times over.
    fn add_times(&mut self, s: [&Stream; 2], rows: [Option<Row>; 2], n: u64) {
        for (cell, &(mine, i)) in self.cells.iter_mut().zip(&self.given) {
            let j = usize::from(!mine);
            *cell = rows[j].map_or(Cell::Null, |p| s[j].cell(p, i));
        }
        self.answer.add_times(&self.cells, n);
        self.made += 1;
    }

    /// A run of the first and a run of the second, of one key, met where the fold takes runs: each
    /// pair's cells are those of a row of the first and a row of the second the answer reads, its
    /// key alike in both. Where it reads no table's columns beyond the key, the runs are one row
    /// `|xs| × |ys|` times over; beyond the key of one table only, each of that table's rows the
    /// other's count times. False where it reads beyond the key of both, nothing added.
    fn add_runs(&mut self, s: [&Stream; 2], xs: &[Row], ys: &[Row]) -> bool {
        let (nx, ny) = (s[0].weights(xs), s[1].weights(ys));
        match self.by_runs {
            Some([false, false]) => self.add_times(s, [Some(xs[0]), Some(ys[0])], nx * ny),
            Some([true, false]) => {
                for &x in xs {
                    self.add_times(s, [Some(x), Some(ys[0])], s[0].weight(x) * ny);
                }
            }
            Some([false, true]) => {
                for &y in ys {
                    self.add_times(s, [Some(xs[0]), Some(y)], nx * s[1].weight(y));
                }
            }
            _ => return false,
        }
        true
    }

    /// Hands on the rows made since it last did, a thousand or more; with nothing to hand them on
    /// to, sees that the answer fits the room.
    fn hand(&mut self) -> Result<()> {
        if self.made - self.handed < 1024 {
            return Ok(());
        }
        self.handed = self.made;
        match &mut self.hand_on {
            Some(h) => h(self.answer),
            None => self.answer.within_room(),
        }
    }
}

/// The two tables met along their orders, the rows given to `out`.
fn meet_rows(
    a: &mut Stream,
    b: &mut Stream,
    shape: &Shape,
    q: &Question,
    out: &mut Out<'_, '_>,
) -> Result<()> {
    let first = shape.first;
    let (mut xs, mut ys): (Vec<Row>, Vec<Row>) = (Vec::new(), Vec::new());
    loop {
        let Some(x) = a.head()? else {
            break;
        };
        let y = b.head()?;
        let ord = match y {
            // The second is done: a row of the first meets none more.
            None if !shape.outer => break,
            None => Ordering::Less,
            Some(y) => (0..a.k)
                .map(|i| key_cmp(a.key(x, i), b.key(y, i), a.key_ty(i)))
                .find(|o| *o != Ordering::Equal)
                .unwrap_or(Ordering::Equal),
        };
        match ord {
            Ordering::Less => {
                a.run(&mut xs)?;
                match (shape.outer, out.by_runs) {
                    (false, _) => {}
                    // The run's rows meet none: kept alike, the second's columns NULL in each.
                    (true, Some([false, _])) => {
                        out.add_times([&*a, &*b], [Some(xs[0]), None], a.weights(&xs))
                    }
                    (true, _) => {
                        for &x in &xs {
                            out.add([&*a, &*b], [Some(x), None], q, first);
                        }
                    }
                }
            }
            Ordering::Greater => b.run(&mut ys)?,
            Ordering::Equal => {
                a.run(&mut xs)?;
                b.run(&mut ys)?;
                // Nothing tested of a pair, each row of the first meets every row of the second.
                if !out.add_runs([&*a, &*b], &xs, &ys) {
                    for &x in &xs {
                        let mut met = false;
                        for &y in &ys {
                            let pair = [Some(x), Some(y)];
                            if shape
                                .tests
                                .iter()
                                .all(|t| holds([&*a, &*b], pair, first, t))
                            {
                                out.add([&*a, &*b], pair, q, first);
                                met = true;
                            }
                        }
                        if shape.outer && !met {
                            out.add([&*a, &*b], [Some(x), None], q, first);
                        }
                    }
                }
            }
        }
        // A row of the first whose key holds a NULL meets none: kept where the first is.
        for x in std::mem::take(&mut a.nulls) {
            out.add([&*a, &*b], [Some(x), None], q, first);
        }
        a.let_go();
        b.let_go();
        out.hand()?;
    }
    for x in std::mem::take(&mut a.nulls) {
        out.add([&*a, &*b], [Some(x), None], q, first);
    }
    Ok(())
}

/// The join read along both orders, its rows added to `answer` and handed on by `hand_on` as they
/// are made, each table's part added to `round`, to its snail's in `parts` and its order to
/// `names`. A table whose rows the round already holds, `given` by its place, holding every column
/// the join reads of it, is met as it is held and read from no file, its part and its order the
/// round's already. False, nothing read, where an order the join meets along does not hold every
/// column it reads of its table. Where nothing hands its rows on, it stops once the answer holds
/// past the room.
#[allow(clippy::too_many_arguments)]
pub(super) fn meet<'h>(
    r: &Sources,
    q: &Question,
    shape: &Shape,
    given: Vec<Option<Given>>,
    answer: &mut Answer,
    hand_on: Option<&'h mut (dyn FnMut(&mut Answer) -> Result<()> + 'h)>,
    round: &mut Round,
    parts: &mut [Round],
    names: &mut Vec<String>,
) -> Result<bool> {
    // The key's columns first, in the order's order, then every other the join reads.
    let columns_of = |side: usize| -> Vec<(usize, bool)> {
        let mut columns: Vec<(usize, bool)> = shape
            .keys
            .iter()
            .map(|m| match side == shape.first {
                true => (m.a.column, false),
                false => (m.b.column, false),
            })
            .collect();
        for c in &r.needed[side] {
            if !columns.contains(c) {
                columns.push(*c);
            }
        }
        columns
    };
    let mut given: Vec<Option<Given>> = given
        .into_iter()
        .enumerate()
        .map(|(side, g)| g.filter(|g| columns_of(side).iter().all(|c| g.columns.contains(c))))
        .collect();
    for side in [shape.first, shape.second] {
        let order = &r.tables[side].orders[shape.orders[side]];
        if given[side].is_none() && !columns_of(side).iter().all(|&(c, _)| order.holds(c)) {
            return Ok(false);
        }
    }
    let k = shape.keys.len();
    let mut streams: Vec<Stream> = Vec::with_capacity(2);
    for side in [shape.first, shape.second] {
        let snail = r.snails[r.at[side].0];
        let table = r.tables[side];
        let name = table.orders[shape.orders[side]].name.clone();
        let wanted = columns_of(side);
        let (part, given, columns, directory) = match given[side].take() {
            Some(mut g) => {
                let columns = std::mem::take(&mut g.columns);
                (None, Some(g), columns, (0, 0))
            }
            None => {
                let want = Want {
                    table,
                    side: &r.sides[side],
                    columns: wanted.iter().map(|c| c.0).collect(),
                    countable: None,
                    keys: None,
                };
                let (before, held_before) = (snail.touched(), snail.pages_held());
                let part = snail.part(&want, Some(&name))?;
                snail.mark_read(want.side.table, &part.plan.walk)?;
                let directory = (snail.touched() - before, snail.pages_held() - held_before);
                (Some(part), None, wanted.clone(), directory)
            }
        };
        let keys = wanted[..k]
            .iter()
            .map(|c| columns.iter().position(|x| x == c).expect("the key is read"))
            .collect();
        let want = Want {
            table,
            side: &r.sides[side],
            columns: columns.iter().map(|c| c.0).collect(),
            countable: None,
            keys: None,
        };
        streams.push(Stream {
            snail,
            side,
            part,
            given,
            want,
            columns,
            k,
            keys,
            name,
            directory,
            next: 0,
            blocks: VecDeque::new(),
            front: 0,
            at: (0, 0),
            keeps_nulls: shape.outer && side == shape.first,
            nulls: Vec::new(),
            last: None,
            read: 0,
            done: false,
        });
    }
    let mut b = streams.pop().unwrap();
    let mut a = streams.pop().unwrap();
    let given: Vec<(bool, usize)> = q
        .select
        .inputs()
        .iter()
        .map(|k| {
            let c = k.col();
            let s = if c.side == shape.first { &a } else { &b };
            let month = matches!(k, Key::Month(_));
            let at = s.columns.iter().position(|&x| x == (c.column, month));
            (
                c.side == shape.first,
                at.expect("a column the join reads is read"),
            )
        })
        .collect();
    // A fold with nothing to test of a pair takes each run of one key by its counts; the key's
    // columns come first among those each table is read for, or held for.
    let beyond = |first: bool| given.iter().any(|&(mine, at)| mine == first && at >= k);
    let by_runs = (answer.folds() && q.after.is_empty() && shape.tests.is_empty())
        .then(|| [beyond(true), beyond(false)]);
    let mut out = Out {
        answer,
        hand_on,
        cells: vec![Cell::Null; given.len()],
        given,
        made: 0,
        handed: 0,
        by_runs,
    };
    let met = meet_rows(&mut a, &mut b, shape, q, &mut out);
    // A side the other ended before leaves its later blocks unread; a read stopped for its room
    // is taken up again whole.
    let past = met.as_ref().err().is_some_and(super::join::past_the_room);
    if !past {
        a.stop()?;
        b.stop()?;
    }
    a.snail.reader.read_done();
    b.snail.reader.read_done();
    for s in [&a, &b] {
        if let Some(mine) = s.round(past) {
            round.add_table(&mine, &s.name);
            parts[r.at[s.side].0].add_table(&mine, &s.name);
            names.push(s.name.clone());
        }
    }
    met.map(|_| true)
}
