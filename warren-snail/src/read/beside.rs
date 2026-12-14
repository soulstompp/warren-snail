//! A transaction of one snapshot, at REPEATABLE READ or SERIALIZABLE, on two versions of each block it
//! writes. Its statements write the version its snapshot reads, its rows after the block's last, and
//! keep what its rows came to; nothing else reads that version, and it locks no block for it. Each
//! statement holds its rows to the newest root as it stands: a row found that another changed since
//! is refused, as a key another holds now is, and the monitor is told of the newest blocks. Its commit
//! names each block it wrote that nobody wrote meanwhile as it staged it, and writes its rows of the
//! others into the newest root, as a statement at READ COMMITTED writes them, under the blocks'
//! locks, tables and orders in their order and each order's locks in theirs.

use super::change::{datum_typed, entry_at, key_of, level_key, settle, Change, Node, Writing};
use super::change::{Effect, Rebased, Waiting};
use super::statement::{Datum, Row};
use super::Snail;
use crate::catalog::{Order, Table};
use crate::directory::{build_from, encode_top, read_map, Entry, Head};
use crate::file::{Extent, Place, Root, STAGED};
use crate::lock;
use crate::places::{null_key, KeyValue};
use crate::values::Values;
use crate::write::empty_head;
use crate::{Error, Result};
use std::collections::{BTreeMap, HashMap, HashSet};

/// PostgreSQL's words for a row another changed since the transaction's snapshot.
pub(super) fn concurrent_update() -> Error {
    Error::new("could not serialize access due to concurrent update")
}

/// PostgreSQL's words for a row another deleted since the transaction's snapshot.
pub(super) fn concurrent_delete() -> Error {
    Error::new("could not serialize access due to concurrent delete")
}

/// What a commit's key checks find on the newest root: a statement's own check passed on its snapshot,
/// so another's commit moved it.
fn met_since(e: Error) -> Error {
    let said = e.to_string();
    let moved = said.starts_with("insert or update on table")
        || said.starts_with("update or delete on table")
        || said.starts_with("conflicting key value");
    match moved {
        true => concurrent_update(),
        false => e,
    }
}

/// What a transaction's rows on one table have come to so far: each row of its snapshot it took, each
/// row it wrote, a row it wrote and took again gone from them.
#[derive(Clone, Default)]
pub(super) struct OwnRows {
    changes: Vec<Option<Change>>,
    /// Where each row it wrote lies among them.
    written: HashMap<Row, Vec<usize>>,
    /// How many of the rows it wrote hold each key of a unique order, by the order's place.
    keys: HashMap<(usize, Vec<KeyValue>), i64>,
    /// The bytes of its rows' values, for the room.
    bytes: u64,
    /// For each change, the block of the snapshot its row taken lay in, as a ctid numbers it, where
    /// its finder found it by its ctid.
    tids: Vec<Option<u32>>,
    /// Each block the transaction wrote of its table's order, as a ctid numbers it, and the block
    /// of the snapshot it stands for.
    were: HashMap<u64, u64>,
    /// Each block of the snapshot the transaction wrote, by the table (its own or a strand of it)
    /// and the order.
    blocks: BTreeMap<(String, String), Vec<Wrote>>,
}

/// A block of the snapshot a transaction of one snapshot wrote: its entry then, where known, the
/// entries that stand for it on the version the transaction reads, whether rows came into it, and
/// whether a key landed in it. One it wrote that no block of the snapshot stands behind, laid by a
/// declaration, or the first rows of an order that held none, is known by no entry then.
#[derive(Clone)]
pub(super) struct Wrote {
    was: Option<Entry>,
    now: Vec<Entry>,
    grew: bool,
    lands: bool,
}

impl Wrote {
    fn unknown() -> Wrote {
        Wrote {
            was: None,
            now: Vec::new(),
            grew: true,
            lands: true,
        }
    }
}

impl OwnRows {
    /// The block of the snapshot that a block of the transaction's version stands for, both as a
    /// ctid numbers them.
    pub(super) fn snapshot_tid(&self, b: u64) -> u64 {
        self.were.get(&b).copied().unwrap_or(b)
    }

    /// Each row of the snapshot the transaction took, with the block it lay in, where its finder
    /// found it by its ctid.
    fn found_at(&self) -> Option<Vec<(Row, u32)>> {
        let found: Vec<(Row, u32)> = self
            .changes
            .iter()
            .zip(&self.tids)
            .filter_map(|(c, t)| match (c, t) {
                (Some(Change::Delete(o) | Change::Replace(o, _)), Some(t)) => Some((o.clone(), *t)),
                _ => None,
            })
            .collect();
        (!found.is_empty()).then_some(found)
    }

    /// Whether a row is one the transaction wrote.
    pub(super) fn holds(&self, r: &Row) -> bool {
        self.written.get(r).is_some_and(|at| !at.is_empty())
    }

    /// Whether it holds a change still standing.
    pub(super) fn changed(&self) -> bool {
        self.changes.iter().any(Option::is_some)
    }

    /// A statement's change added, with the block of the snapshot its row taken lay in, where
    /// known.
    fn add(&mut self, c: Change, tid: Option<u32>) {
        let weigh = |r: &Row| r.iter().map(datum_bytes).sum::<u64>();
        self.bytes += match &c {
            Change::Insert(r) | Change::Delete(r) => weigh(r),
            Change::Replace(o, n) => weigh(o) + weigh(n),
        };
        let (from, to) = match c {
            Change::Insert(n) => (None, Some(n)),
            Change::Delete(o) => (Some(o), None),
            Change::Replace(o, n) => (Some(o), Some(n)),
        };
        let at = from
            .as_ref()
            .and_then(|o| self.written.get_mut(o))
            .and_then(Vec::pop);
        let (base, at) = match at {
            Some(i) => match self.changes[i].take() {
                Some(Change::Replace(f, _)) => (Some(f), i),
                _ => (None, i),
            },
            None => {
                self.changes.push(None);
                self.tids.push(tid.filter(|_| from.is_some()));
                (from, self.changes.len() - 1)
            }
        };
        if let Some(n) = &to {
            self.written.entry(n.clone()).or_default().push(at);
        }
        self.changes[at] = match (base, to) {
            (None, None) => None,
            (None, Some(n)) => Some(Change::Insert(n)),
            (Some(o), None) => Some(Change::Delete(o)),
            (Some(o), Some(n)) => Some(Change::Replace(o, n)),
        };
    }

    /// A block of the version the transaction reads replaced by `new`: one of its snapshot, or one
    /// it staged itself, found among those that stand for a block of its snapshot.
    fn wrote_block(
        &mut self,
        at: (String, String),
        old: &Entry,
        new: &[Entry],
        grew: bool,
        lands: bool,
    ) {
        let log = self.blocks.entry(at).or_default();
        if old.child.start < STAGED {
            log.push(Wrote {
                was: Some(old.clone()),
                now: new.to_vec(),
                grew,
                lands,
            });
            return;
        }
        for b in log.iter_mut() {
            if let Some(i) = b.now.iter().position(|e| e.child == old.child) {
                b.now.splice(i..i + 1, new.iter().cloned());
                b.grew |= grew;
                b.lands |= lands;
                return;
            }
        }
        log.push(Wrote::unknown());
    }

    fn came_to(&self) -> Vec<Change> {
        self.changes.iter().flatten().cloned().collect()
    }

    /// The rows of its snapshot the transaction took.
    pub(super) fn taken(&self) -> impl Iterator<Item = &Row> {
        self.changes.iter().flatten().filter_map(|c| match c {
            Change::Delete(o) | Change::Replace(o, _) => Some(o),
            Change::Insert(_) => None,
        })
    }

    /// The rows the transaction wrote.
    pub(super) fn wrote(&self) -> impl Iterator<Item = &Row> {
        self.changes.iter().flatten().filter_map(|c| match c {
            Change::Insert(n) | Change::Replace(_, n) => Some(n),
            Change::Delete(_) => None,
        })
    }
}

/// The bytes a value of a row takes.
fn datum_bytes(d: &Datum) -> u64 {
    let held = match d {
        Datum::Text(s) => s.len(),
        Datum::Bytes(b) => b.len(),
        _ => 0,
    };
    std::mem::size_of::<Datum>() as u64 + held as u64
}

/// What became of a row since the transaction's snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Since {
    Same,
    Updated,
    Deleted,
}

/// A key of a block's row at a position, on the order the block lies on.
fn key_at(table: &Table, order: &Order, columns: &[Values], p: usize) -> Result<Vec<KeyValue>> {
    order
        .levels
        .iter()
        .enumerate()
        .map(|(li, &l)| {
            let column = &table.columns[l.column()];
            let d = datum_typed(&columns[order.slot(l.column()).unwrap()], p, column.ty);
            Ok(level_key(
                column,
                column.orderer()?,
                l,
                &d,
                null_key(order, li),
            ))
        })
        .collect()
}

impl Snail {
    /// Whether the transaction laid an order of the table along its blocks (`keyed`), none of them
    /// written by another writer since its snapshot: the newest root holds them as they stood
    /// before, and its commit is refused where another writer has written one since (`laid_on`).
    fn laid_along(&self, table: &Table, order: &Order) -> bool {
        let ti = self.catalog.tables.iter().position(|t| t.name == table.name);
        let oi = table.orders.iter().position(|o| o.name == order.name);
        ti.zip(oi).is_some_and(|k| self.rebased.contains_key(&k))
    }

    /// A round's order as a root names it: none where the root names none, or where the order is
    /// one the transaction made, which no root before its commit holds, whatever an order of the
    /// name dropped since holds there.
    fn top_on(&self, root: &Root, table: &Table, order: &Order) -> Result<Option<(Head, Node)>> {
        let made = self.declared.as_ref().is_some_and(|d| {
            d.made()
                .iter()
                .any(|(t, o)| *t == table.name && *o == order.name)
        });
        if made {
            return Ok(None);
        }
        let Some((_, _, top)) = root
            .orders
            .iter()
            .find(|(t, o, _)| *t == table.name && *o == order.name)
        else {
            return Ok(None);
        };
        let (head, entries) =
            crate::write::top_read(table, order, &self.reader.read_extent(*top)?)?;
        let node = Node {
            entries,
            height: head.height,
            kids: BTreeMap::new(),
            at: Extent::default(),
        };
        Ok(Some((head, node)))
    }

    /// Enters the round's room, what the transaction of one snapshot keeps of its own rows counted in
    /// it: their values, and the pages of the version it reads that hold them.
    pub(super) fn entered_round(
        &self,
        room: &std::rc::Rc<crate::room::Room>,
    ) -> crate::room::Entered {
        let entered = crate::room::entered(room);
        if entered.outermost() {
            room.hold_anyway(self.own_bytes());
        }
        entered
    }

    /// What a transaction of one snapshot keeps of its own rows.
    pub(super) fn own_bytes(&self) -> u64 {
        match self.own.is_empty() {
            true => 0,
            false => {
                self.own.values().map(|o| o.bytes).sum::<u64>()
                    + self.reader.staged_mark() * crate::cut::PAGE as u64
            }
        }
    }

    /// Runs `f` reading the newest root as it stands, nothing of the transaction's own in it and
    /// nothing marked.
    pub(super) fn on_newest<T>(&mut self, f: impl FnOnce(&mut Snail) -> Result<T>) -> Result<T> {
        let newest = self.reader.peek_root()?;
        let seen = std::mem::replace(&mut self.root, newest);
        let was = self.comparing.replace(true);
        let done = f(self);
        self.comparing.set(was);
        self.root = seen;
        done
    }

    /// One statement's rows at REPEATABLE READ or SERIALIZABLE: each row it found held to the newest
    /// root, the monitor told of the blocks they fall in there, each key it writes held to what the
    /// newest root and the transaction hold, then written into the version the transaction reads.
    pub(super) fn apply_beside(
        &mut self,
        ti: usize,
        table: &Table,
        changes: Vec<Change>,
    ) -> Result<(u64, u64)> {
        if self.own_from.is_none() {
            self.own_from = Some(self.root.clone());
        }
        let found: Vec<&Row> = {
            let own = self.own.get(&table.name);
            changes
                .iter()
                .filter_map(|c| match c {
                    Change::Delete(o) | Change::Replace(o, _) => Some(o),
                    Change::Insert(_) => None,
                })
                .filter(|o| !own.is_some_and(|x| x.holds(o)))
                .collect()
        };
        match self.changed_since(ti, &found)? {
            Since::Same => {}
            Since::Updated => return Err(concurrent_update()),
            Since::Deleted => return Err(concurrent_delete()),
        }
        self.told_of_writes(ti, table, &changes)?;
        self.keys_named(ti, table, &changes)?;
        let mut tids: HashMap<Row, Vec<u32>> = HashMap::new();
        if let Some((_, found)) = self.routed.as_ref().filter(|(t, _)| *t == ti) {
            for (row, b) in found {
                tids.entry(row.clone()).or_default().push(*b);
            }
        }
        self.rows_kept(table, &changes, tids)?;
        self.keys_unique(table, &changes)?;
        let mut stage = self.reader.stage();
        let mut orders = 0;
        for oi in 0..table.orders.len() {
            orders += u64::from(self.view_order(&mut stage, ti, table, oi, &changes)?);
        }
        orders += self.apply_to_strands(table, &changes)?.1;
        self.queued(ti, &changes)?;
        Ok((0, orders))
    }

    /// What became of rows of a table since the transaction's snapshot, by the newest root: the first
    /// row that is no longer as it is given. A row lies where its key on the table's order puts it;
    /// where the block there is the block the snapshot names, it is as it was.
    pub(super) fn changed_since(&self, ti: usize, rows: &[&Row]) -> Result<Since> {
        Ok(self
            .rows_changed_since(ti, rows, true)?
            .first()
            .map_or(Since::Same, |&(_, since)| since))
    }

    /// `changed_since` of each row given: the place among `rows` of each row no longer as it is
    /// given, with what became of it; only the first where `first` says so.
    pub(super) fn rows_changed_since(
        &self,
        ti: usize,
        rows: &[&Row],
        first: bool,
    ) -> Result<Vec<(usize, Since)>> {
        let mut changed = Vec::new();
        if rows.is_empty() {
            return Ok(changed);
        }
        let from = self.own_from.as_ref().unwrap_or(&self.root);
        let newest = self.reader.peek_root()?;
        if newest.turn == from.turn {
            return Ok(changed);
        }
        let table = &self.catalog.tables[ti];
        let order = table
            .orders
            .iter()
            .find(|o| o.table_order)
            .unwrap_or(&table.orders[0]);
        if self.laid_along(table, order) {
            return Ok(changed);
        }
        let gone = || match first {
            true => vec![(0, Since::Deleted)],
            false => (0..rows.len()).map(|i| (i, Since::Deleted)).collect(),
        };
        let Some((head, mut top)) = self.top_on(&newest, table, order)? else {
            return Ok(gone());
        };
        if top.entries.is_empty() {
            return Ok(gone());
        }
        let mut seen = self.top_on(from, table, order)?;
        // A key lies in each block of its run, one block but where blocks share it.
        let mut by_run: BTreeMap<Vec<Vec<usize>>, Vec<(usize, &Row)>> = BTreeMap::new();
        for (i, r) in rows.iter().enumerate() {
            let key = key_of(table, order, r)?;
            let run = self.blocks_of_key(&mut top, &head, &key)?;
            if let Some((sh, st)) = seen.as_mut().filter(|(_, st)| !st.entries.is_empty()) {
                let was = self.blocks_of_key(st, sh, &key)?;
                let same = was.len() == run.len()
                    && was
                        .iter()
                        .zip(&run)
                        .all(|(w, p)| entry_at(st, w).child == entry_at(&top, p).child);
                if same {
                    continue;
                }
            }
            by_run.entry(run).or_default().push((i, r));
        }
        let held =
            |r: &Row| -> Vec<Datum> { order.columns.iter().map(|&c| r[c].clone()).collect() };
        let identity: Vec<usize> = super::locking::key_columns(table)
            .into_iter()
            .filter_map(|c| order.slot(c))
            .collect();
        let types: Vec<_> = order.columns.iter().map(|&c| table.columns[c].ty).collect();
        for (run, rows) in by_run {
            let mut blocks = Vec::with_capacity(run.len());
            for path in &run {
                let map = read_map(&self.reader, entry_at(&top, path), &head.level_text)?;
                let columns = self.block_columns(table, order, &map)?;
                let gone: HashSet<u32> = map.dead.iter().copied().collect();
                blocks.push((map, columns, gone));
            }
            let at = |b: usize, p: usize| -> Vec<Datum> {
                blocks[b]
                    .1
                    .iter()
                    .zip(&types)
                    .map(|(v, &ty)| datum_typed(v, p, ty))
                    .collect()
            };
            let dead = |b: usize, p: usize| blocks[b].2.contains(&(p as u32));
            let each = || {
                (0..blocks.len()).flat_map(|b| (0..blocks[b].0.rows() as usize).map(move |p| (b, p)))
            };
            // How many live rows hold each row's values: of rows alike, each found is one of them.
            let mut live: HashMap<Vec<Datum>, usize> = HashMap::new();
            for (b, p) in each().filter(|&(b, p)| !dead(b, p)) {
                *live.entry(at(b, p)).or_default() += 1;
            }
            for (i, r) in rows {
                let values = held(r);
                if let Some(n) = live.get_mut(&values).filter(|n| **n > 0) {
                    *n -= 1;
                    continue;
                }
                let same_key = |b: usize, p: usize| {
                    let a = at(b, p);
                    identity.iter().all(|&s| a[s] == values[s]) && a != values
                };
                let chained = |b: usize, p: usize| {
                    let map = &blocks[b].0;
                    map.chains.iter().any(|(c, _)| *c as usize == p)
                        || map.own_chains.binary_search(&(p as u32)).is_ok()
                };
                let updated = each().any(|(b, p)| !dead(b, p) && same_key(b, p))
                    || each().any(|(b, p)| dead(b, p) && chained(b, p) && at(b, p) == values);
                changed.push((i, if updated { Since::Updated } else { Since::Deleted }));
                if first {
                    return Ok(changed);
                }
            }
        }
        changed.sort_by_key(|&(i, _)| i);
        Ok(changed)
    }

    /// The keys on the table's order of the rows updates wrote in place of rows given, by the
    /// newest root: a dead row an update left holding a given row's values names the key of the
    /// row that replaced it. Each row is given with how many rows alike it stands for, and names
    /// at most as many keys.
    pub(super) fn chained_from(&self, ti: usize, rows: &[(&Row, usize)]) -> Result<Vec<Vec<KeyValue>>> {
        let table = &self.catalog.tables[ti];
        let order = table
            .orders
            .iter()
            .find(|o| o.table_order)
            .unwrap_or(&table.orders[0]);
        let newest = self.reader.peek_root()?;
        let Some((head, mut top)) = self.top_on(&newest, table, order)? else {
            return Ok(Vec::new());
        };
        if top.entries.is_empty() {
            return Ok(Vec::new());
        }
        let mut by_run: BTreeMap<Vec<Vec<usize>>, Vec<(&Row, usize)>> = BTreeMap::new();
        for &(r, n) in rows {
            let key = key_of(table, order, r)?;
            let run = self.blocks_of_key(&mut top, &head, &key)?;
            by_run.entry(run).or_default().push((r, n));
        }
        let held =
            |r: &Row| -> Vec<Datum> { order.columns.iter().map(|&c| r[c].clone()).collect() };
        let types: Vec<_> = order.columns.iter().map(|&c| table.columns[c].ty).collect();
        let mut keys = Vec::new();
        for (run, mut rows) in by_run {
            for path in &run {
                let map = read_map(&self.reader, entry_at(&top, path), &head.level_text)?;
                if !map.chained() {
                    continue;
                }
                let columns = self.block_columns(table, order, &map)?;
                let dead: HashSet<u32> = map.dead.iter().copied().collect();
                let at = |p: usize| -> Vec<Datum> {
                    columns
                        .iter()
                        .zip(&types)
                        .map(|(v, &ty)| datum_typed(v, p, ty))
                        .collect()
                };
                for (r, n) in rows.iter_mut() {
                    let values = held(r);
                    let before = keys.len();
                    // A chain kept without its key names the dead row's own, the row's.
                    let own = key_of(table, order, r)?;
                    keys.extend(
                        map.chains
                            .iter()
                            .filter(|(_, to)| !to.is_empty())
                            .map(|(p, to)| (p, to))
                            .chain(map.own_chains.iter().map(|p| (p, &own)))
                            .filter(|(p, _)| dead.contains(*p) && at(**p as usize) == values)
                            .take(*n)
                            .map(|(_, to)| to.clone()),
                    );
                    *n -= keys.len() - before;
                }
            }
        }
        Ok(keys)
    }

    /// Whether an UPDATE took any of `rows` to another partition since they were found, by the
    /// newest root: a dead row on the table's order holding a row's values that names no row in
    /// its place.
    pub(super) fn moved_since(&self, ti: usize, rows: &[Row]) -> Result<bool> {
        let table = &self.catalog.tables[ti];
        let order = table
            .orders
            .iter()
            .find(|o| o.table_order)
            .unwrap_or(&table.orders[0]);
        let newest = self.reader.peek_root()?;
        let Some((head, mut top)) = self.top_on(&newest, table, order)? else {
            return Ok(false);
        };
        if top.entries.is_empty() {
            return Ok(false);
        }
        let held =
            |r: &Row| -> Vec<Datum> { order.columns.iter().map(|&c| r[c].clone()).collect() };
        let types: Vec<_> = order.columns.iter().map(|&c| table.columns[c].ty).collect();
        for r in rows {
            let key = key_of(table, order, r)?;
            let values = held(r);
            for path in self.blocks_of_key(&mut top, &head, &key)? {
                let map = read_map(&self.reader, entry_at(&top, &path), &head.level_text)?;
                if !map.chains.iter().any(|(_, to)| to.is_empty()) {
                    continue;
                }
                let columns = self.block_columns(table, order, &map)?;
                let dead: HashSet<u32> = map.dead.iter().copied().collect();
                let at = |p: usize| -> Vec<Datum> {
                    columns
                        .iter()
                        .zip(&types)
                        .map(|(v, &ty)| datum_typed(v, p, ty))
                        .collect()
                };
                if map
                    .chains
                    .iter()
                    .any(|(p, to)| to.is_empty() && dead.contains(p) && at(*p as usize) == values)
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Tells the monitor of the blocks a statement's rows fall in on the newest root, on each order
    /// holding a column they change.
    pub(super) fn told_of_writes(
        &self,
        ti: usize,
        table: &Table,
        changes: &[Change],
    ) -> Result<()> {
        if !self.marking() {
            return Ok(());
        }
        let newest = self.reader.peek_root()?;
        let key = self.lock_key(ti);
        for (oi, order) in table.orders.iter().enumerate() {
            let effects = self.effects_on(table, order, changes)?;
            if effects.is_empty() {
                continue;
            }
            let mut w = super::serial::Written::default();
            match self.top_on(&newest, table, order)? {
                Some((head, mut top)) if !top.entries.is_empty() => {
                    for e in &effects {
                        // A row deleted may lie in any block of its key's run.
                        let mut run = self.blocks_of_key(&mut top, &head, &e.key)?;
                        if !e.delete {
                            run.drain(..run.len() - 1);
                        }
                        for path in &run {
                            let b = lock::block_byte_of(key, oi, &entry_at(&top, path).first);
                            w.blocks.push(b);
                            if e.lands {
                                w.landed.push(b);
                            }
                        }
                    }
                }
                _ => {
                    let b = lock::block_byte_of(key, oi, &[]);
                    w.blocks.push(b);
                    w.landed.push(b);
                }
            }
            if order.table_order {
                w.rows = effects
                    .iter()
                    .map(|e| lock::row_byte(key, oi, &e.key))
                    .collect();
            }
            for v in [&mut w.blocks, &mut w.rows, &mut w.landed] {
                v.sort_unstable();
                v.dedup();
            }
            self.mark_wrote(ti, oi, &w)?;
        }
        Ok(())
    }

    /// Each key of a unique order that a statement's rows write or take, named until the transaction
    /// ends, waiting for any other that holds it, as PostgreSQL's unique check waits for a writer of
    /// that key; while the transaction names at most `NAMED` bytes: past them, its commit meets the
    /// key.
    fn keys_named(&mut self, ti: usize, table: &Table, changes: &[Change]) -> Result<()> {
        for (oi, order) in table.orders.iter().enumerate().filter(|(_, o)| o.unique) {
            let predicate = super::partial::Predicate::of(&self.catalog, table, order)?;
            let admits = |r: &Row| predicate.as_ref().is_none_or(|p| p.admits(table, r));
            for c in changes {
                let (old, new) = match c {
                    Change::Insert(n) => (None, Some(n)),
                    Change::Delete(o) => (Some(o), None),
                    Change::Replace(o, n) => (Some(o), Some(n)),
                };
                let of = |r: Option<&Row>| -> Result<Option<Vec<KeyValue>>> {
                    r.filter(|x| admits(x))
                        .map(|x| key_of(table, order, x))
                        .transpose()
                };
                let (from, to) = (of(old)?, of(new)?);
                if from == to {
                    continue;
                }
                for k in [from, to].into_iter().flatten() {
                    if order.nulls_distinct && k.iter().any(KeyValue::is_null) {
                        continue;
                    }
                    if self.row_locks.len() >= super::locking::NAMED {
                        return Ok(());
                    }
                    let byte = lock::key_byte(self.lock_key(ti), oi, &k);
                    self.take_bytes(&[(byte, false)], super::change::Waiting::Wait)?;
                }
            }
        }
        Ok(())
    }

    /// A statement's rows added to what the transaction's rows have come to, each row of the
    /// snapshot it takes with the block of the snapshot it lay in, from the block of the
    /// transaction's version `tids` gives it by its ctid.
    fn rows_kept(
        &mut self,
        table: &Table,
        changes: &[Change],
        mut tids: HashMap<Row, Vec<u32>>,
    ) -> Result<()> {
        let unique: Vec<(usize, &Order, Option<super::partial::Predicate>)> = table
            .orders
            .iter()
            .enumerate()
            .filter(|(_, o)| o.unique)
            .map(|(oi, o)| {
                Ok((
                    oi,
                    o,
                    super::partial::Predicate::of(&self.catalog, table, o)?,
                ))
            })
            .collect::<Result<_>>()?;
        let own = self.own.entry(table.name.clone()).or_default();
        for c in changes {
            let (old, new) = match c {
                Change::Insert(n) => (None, Some(n)),
                Change::Delete(o) => (Some(o), None),
                Change::Replace(o, n) => (Some(o), Some(n)),
            };
            for (oi, order, predicate) in &unique {
                let admits = |r: &Row| predicate.as_ref().is_none_or(|p| p.admits(table, r));
                if let Some(o) = old.filter(|o| own.holds(o) && admits(o)) {
                    *own.keys.entry((*oi, key_of(table, order, o)?)).or_default() -= 1;
                }
                if let Some(n) = new.filter(|n| admits(n)) {
                    *own.keys.entry((*oi, key_of(table, order, n)?)).or_default() += 1;
                }
            }
            let tid = old
                .and_then(|o| tids.get_mut(o))
                .and_then(Vec::pop)
                .and_then(|b| u32::try_from(own.snapshot_tid(u64::from(b))).ok());
            own.add(c.clone(), tid);
        }
        Ok(())
    }

    /// Refuses a key a statement writes on a unique order where the transaction's own rows hold it
    /// twice, or the newest root holds it in a row the transaction did not take, as PostgreSQL's unique
    /// check sees what is committed whatever the snapshot: the first row the statement brings whose
    /// key another holds, in the statement's order, on the index made first.
    fn keys_unique(&self, table: &Table, changes: &[Change]) -> Result<()> {
        let own = &self.own[&table.name];
        // The row refused so far: its place among the changes, its index's place, and the refusal.
        let mut first: Option<(usize, u32, Error)> = None;
        for (oi, order) in table.orders.iter().enumerate().filter(|(_, o)| o.unique) {
            let predicate = super::partial::Predicate::of(&self.catalog, table, order)?;
            let admits = |r: &Row| predicate.as_ref().is_none_or(|p| p.admits(table, r));
            // The refusal names the order's columns of the row that brought the key.
            let shared = |new: &Row| {
                let values: Vec<Datum> =
                    order.levels.iter().map(|l| new[l.column()].clone()).collect();
                crate::write::key_shared(table, order, &values)
            };
            let made = super::change::index_made(&self.catalog, table, oi);
            let bound = first.as_ref().map(|(at, m, _)| (*at, *m));
            let before = |at: usize| bound.is_none_or(|b| (at, made) < b);
            // Each key the statement brings, with the rows that bring it by their places.
            let mut asked: Vec<Vec<KeyValue>> = Vec::new();
            let mut brought: HashMap<Vec<KeyValue>, Vec<(usize, &Row)>> = HashMap::new();
            for (at, c) in changes.iter().enumerate() {
                let (old, new) = match c {
                    Change::Insert(n) => (None, n),
                    Change::Replace(o, n) => (Some(o), n),
                    Change::Delete(_) => continue,
                };
                if !admits(new) {
                    continue;
                }
                let k = key_of(table, order, new)?;
                if order.nulls_distinct && k.iter().any(KeyValue::is_null) {
                    continue;
                }
                if let Some(o) = old.filter(|o| admits(o)) {
                    if key_of(table, order, o)? == k {
                        continue;
                    }
                }
                let rows = brought.entry(k.clone()).or_default();
                if rows.is_empty() {
                    asked.push(k);
                }
                rows.push((at, new));
            }
            // A key the transaction's rows hold twice: the first row bringing it where a row of an
            // earlier statement holds it, else the second.
            let mut met: Option<(usize, &Row)> = None;
            for k in &asked {
                let rows = &brought[k];
                let held = own.keys.get(&(oi, k.clone())).copied().unwrap_or(0);
                if held > 1 {
                    let r = rows[usize::from(held <= rows.len() as i64).min(rows.len() - 1)];
                    met = met.filter(|m| m.0 < r.0).or(Some(r));
                }
            }
            // The newest root read only for keys brought before the row refused.
            asked.retain(|k| {
                let at = brought[k][0].0;
                before(at) && met.is_none_or(|m| at < m.0)
            });
            if !asked.is_empty() && !self.laid_along(table, order) {
                let newest = self.reader.peek_root()?;
                if let Some((head, mut top)) = self.top_on(&newest, table, order)? {
                    let mut by_block: BTreeMap<Vec<usize>, Vec<Vec<KeyValue>>> = BTreeMap::new();
                    if !top.entries.is_empty() {
                        for k in asked {
                            let mut path = Vec::new();
                            self.locate(&mut top, &head, &k, &mut path)?;
                            by_block.entry(path).or_default().push(k);
                        }
                    }
                    for (path, keys) in by_block {
                        let map = read_map(&self.reader, entry_at(&top, &path), &head.level_text)?;
                        let columns = self.block_columns(table, order, &map)?;
                        let gone: HashSet<u32> = map.dead.iter().copied().collect();
                        let asked: HashSet<&Vec<KeyValue>> = keys.iter().collect();
                        let mut live: HashMap<Vec<KeyValue>, i64> = HashMap::new();
                        for p in 0..map.rows() as usize {
                            if !gone.contains(&(p as u32)) {
                                let k = key_at(table, order, &columns, p)?;
                                if asked.contains(&k) {
                                    *live.entry(k).or_default() += 1;
                                }
                            }
                        }
                        for (k, n) in live {
                            let mut took = 0;
                            for o in own.taken().filter(|o| admits(o)) {
                                took += i64::from(key_of(table, order, o)? == k);
                            }
                            let r = brought[&k][0];
                            if n > took && met.is_none_or(|m| r.0 < m.0) {
                                met = Some(r);
                            }
                        }
                    }
                }
            }
            if let Some((at, row)) = met.filter(|m| before(m.0)) {
                first = Some((at, made, shared(row)));
            }
        }
        match first {
            Some((_, _, e)) => Err(e),
            None => Ok(()),
        }
    }

    /// One order's part of a statement on the version the transaction reads. Returns whether the
    /// statement changed a column it holds.
    pub(super) fn view_order(
        &mut self,
        w: &mut dyn Place,
        ti: usize,
        table: &Table,
        oi: usize,
        changes: &[Change],
    ) -> Result<bool> {
        let order = &table.orders[oi];
        let effects = self.effects_on(table, order, changes)?;
        if effects.is_empty() {
            return Ok(false);
        }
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
        let mut replaced = BTreeMap::new();
        if top.entries.is_empty() {
            if effects.iter().any(|e| e.delete) {
                return Err(Error::new(format!("{} holds no row to delete", order.name)));
            }
            let rows: Vec<Vec<Datum>> = effects.into_iter().map(|e| e.values).collect();
            let (entries, first) = self.written_in_order(w, table, order, rows, &[])?;
            top.entries = entries;
            top.height = 1;
            head = first;
            self.own_of(table)
                .blocks
                .entry((table.name.clone(), order.name.clone()))
                .or_default()
                .push(Wrote::unknown());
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
                by_block.entry(path).or_default().push(e);
            }
            let linked = order.table_order && super::change::shares_blocks(table);
            for (path, effects) in by_block {
                let entry = entry_at(&top, &path).clone();
                let was = match linked {
                    true => self.tid_of_block(&entry, &head)?,
                    false => None,
                };
                let grew = effects.iter().any(|e| !e.delete);
                let lands = effects.iter().any(|e| e.lands);
                let (new, _) = self.write_block_afresh(
                    w,
                    table,
                    order,
                    &head,
                    &entry,
                    effects,
                    Writing::Beside,
                )?;
                // Each block written stands for the block of the snapshot the one it replaces did,
                // so that a row a later statement finds in it is taken from that block at commit.
                if let Some(was) = was {
                    let mut now = Vec::with_capacity(new.len());
                    for n in &new {
                        now.extend(self.tid_of_block(n, &head)?);
                    }
                    let own = self.own.entry(table.name.clone()).or_default();
                    let snapshot = own.snapshot_tid(was);
                    own.were.extend(now.into_iter().map(|b| (b, snapshot)));
                }
                if let Some(n) = new.first().filter(|n| n.first != entry.first) {
                    let was = self.block_read_byte(ti, oi, &entry.first);
                    self.first_bytes
                        .insert(lock::block_byte_of(self.lock_key(ti), oi, &n.first), was);
                }
                self.own_of(table).wrote_block(
                    (table.name.clone(), order.name.clone()),
                    &entry,
                    &new,
                    grew,
                    lands,
                );
                replaced.insert(path, new);
            }
        }
        settle(
            &mut top,
            &mut Vec::new(),
            &replaced,
            w,
            &mut Vec::new(),
            &head,
        )?;
        let (bytes, _) = build_from(head, top.entries, top.height, &mut |b| w.place(b))?;
        self.root.orders[at].2 = w.place(&bytes)?;
        Ok(true)
    }

    /// What the transaction of one snapshot has changed of a table, or of the table a strand is of.
    fn own_of(&mut self, table: &Table) -> &mut OwnRows {
        let of = table.elements_of.clone().unwrap_or_else(|| table.name.clone());
        self.own.entry(of).or_default()
    }

    /// At a transaction of one snapshot's commit, one order's effects: each block of the snapshot
    /// the transaction wrote that the newest root still names as the snapshot named it is locked, its
    /// marks tested, and named as the transaction staged it, cut where the rows that came into it cut
    /// it; what it changed of each other, one another writer wrote meanwhile, routed onto its newest
    /// version. Returns what was done; or the effects to route onto the newest whole, where another
    /// wrote every block it wrote, or it wrote a block no block of its snapshot stands behind.
    pub(super) fn named_as_staged(
        &mut self,
        w: &mut dyn Place,
        ti: usize,
        table: &Table,
        oi: usize,
        effects: Vec<Effect>,
    ) -> Result<std::result::Result<Option<u64>, Vec<Effect>>> {
        let order = &table.orders[oi];
        let Some(log) = self.splicing.get(&(table.name.clone(), order.name.clone())) else {
            return Ok(Err(effects));
        };
        if self.rebased.contains_key(&(ti, oi)) || log.iter().any(|b| b.was.is_none()) {
            return Ok(Err(effects));
        }
        let log = log.clone();
        let Some(at) = self
            .root
            .orders
            .iter()
            .position(|(t, o, _)| *t == table.name && *o == order.name)
        else {
            return Ok(Err(effects));
        };
        let (head, entries) = crate::write::top_read(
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
        let (mut paths, mut landing) = (Vec::new(), Vec::new());
        let (mut unmet, mut met) = (Vec::new(), Vec::new());
        for b in log {
            let was = b.was.clone().expect("a block of the snapshot");
            let mut path = Vec::new();
            self.locate_block(&mut top, &head, &was.first, was.child, &mut path)?;
            match entry_at(&top, &path).child == was.child {
                true => {
                    paths.push(path);
                    landing.push((was, b.lands));
                    unmet.push(b);
                }
                false => met.push(b),
            }
        }
        // Every block met, or one met whose version is not one block: the order routed whole.
        if unmet.is_empty() || met.iter().any(|b| b.now.len() != 1) {
            return Ok(Err(effects));
        }
        let mut routed = Vec::new();
        for b in &met {
            routed.extend(self.met_effects(table, order, &head, b)?);
        }
        let all: Vec<&Effect> = effects.iter().collect();
        let written = self.written_of(ti, oi, order, &landing, &all);
        let blocks = landing.into_iter().map(|(e, _)| e).collect();
        if !self.lock_blocks(ti, oi, blocks, Waiting::Wait)? {
            self.stale = true;
            return Ok(Ok(None));
        }
        self.mark_wrote(ti, oi, &written)?;
        let mut replaced = BTreeMap::new();
        let mut cut = 0;
        for (path, b) in paths.into_iter().zip(unmet) {
            let mut now = Vec::with_capacity(b.now.len());
            for e in &b.now {
                match b.grew {
                    true => {
                        let (new, rewrote) = self.write_block_afresh(
                            w,
                            table,
                            order,
                            &head,
                            e,
                            Vec::new(),
                            Writing::Settled,
                        )?;
                        cut += u64::from(rewrote);
                        now.extend(new);
                    }
                    false => now.push(e.clone()),
                }
            }
            let was = b.was.expect("a block of the snapshot");
            self.rebased
                .entry((ti, oi))
                .or_default()
                .push(Rebased::new(was.first, was.child, now.clone()));
            replaced.insert(path, now);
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
        // What it changed of the blocks another wrote meanwhile, routed onto their newest version.
        if routed.is_empty() {
            return Ok(Ok(Some(cut)));
        }
        Ok(Ok(self
            .apply_effects(w, ti, table, oi, routed)?
            .map(|n| n + cut)))
    }

    /// What a transaction of one snapshot changed of a block another writer wrote meanwhile, as
    /// effects to route onto its newest version: each row of the snapshot's block it left dead, with
    /// the key its chain names, and each row it wrote after the block's last. Its version holds the
    /// snapshot's rows at their places, its own after them.
    fn met_effects(
        &self,
        table: &Table,
        order: &Order,
        head: &Head,
        b: &Wrote,
    ) -> Result<Vec<Effect>> {
        let was = b.was.as_ref().expect("a block of the snapshot");
        let x = read_map(&self.reader, was, &head.level_text)?;
        let s = read_map(&self.reader, &b.now[0], &head.level_text)?;
        let (xc, sc) = (
            self.block_columns(table, order, &x)?,
            self.block_columns(table, order, &s)?,
        );
        let x_dead: HashSet<u32> = x.dead.iter().copied().collect();
        let s_dead: HashSet<u32> = s.dead.iter().copied().collect();
        let chains: HashMap<u32, &Vec<KeyValue>> =
            s.chains.iter().map(|(p, k)| (*p, k)).collect();
        let values = |columns: &[Values], p: usize| -> Vec<Datum> {
            order
                .columns
                .iter()
                .zip(columns)
                .map(|(&c, v)| datum_typed(v, p, table.columns[c].ty))
                .collect()
        };
        let mut effects = Vec::new();
        for p in (0..x.rows()).filter(|p| !x_dead.contains(p) && s_dead.contains(p)) {
            let key = key_at(table, order, &xc, p as usize)?;
            // A chain kept without its key names the dead row's own.
            let chain = match chains.get(&p) {
                Some(k) => Some((*k).clone()),
                None => s.own_chains.binary_search(&p).is_ok().then(|| key.clone()),
            };
            effects.push(Effect {
                key,
                values: values(&xc, p as usize),
                delete: true,
                chain,
                lands: false,
                made: p as usize,
            });
        }
        for p in (x.rows()..s.rows()).filter(|p| !s_dead.contains(p)) {
            effects.push(Effect {
                key: key_at(table, order, &sc, p as usize)?,
                values: values(&sc, p as usize),
                delete: false,
                chain: None,
                lands: b.lands,
                made: p as usize,
            });
        }
        Ok(effects)
    }

    /// A block's number as a ctid gives it on the version the transaction reads.
    fn tid_of_block(&self, entry: &crate::directory::Entry, head: &Head) -> Result<Option<u64>> {
        let map = read_map(&self.reader, entry, &head.level_text)?;
        Ok(super::walk::tid_block(&map, self.root.pages))
    }

    /// The lock byte a read of a block marks: the first key the transaction's snapshot gives it,
    /// where its rows lowered it.
    pub(super) fn block_read_byte(&self, ti: usize, oi: usize, first: &[KeyValue]) -> u64 {
        let b = lock::block_byte_of(self.lock_key(ti), oi, first);
        self.first_bytes.get(&b).copied().unwrap_or(b)
    }

    /// Where a transaction commits: the foreign keys deferred to its commit checked, and a transaction
    /// of one snapshot's rows written into the newest root.
    pub(super) fn commit_checked(&mut self) -> Result<()> {
        // The deferred AFTER events fire in the order they were queued: the keys' checks before
        // the first constraint trigger refusing, then its refusal.
        if let Some((e, _, place)) = std::mem::take(&mut self.pending.fired).into_iter().next() {
            if !self.pending.is_empty() {
                if !self.held {
                    self.renew_in_transaction()?;
                }
                self.keys_at_commit(Some(place))?;
            }
            return Err(e);
        }
        if !self.held {
            if self.pending.is_empty() {
                return Ok(());
            }
            self.renew_in_transaction()?;
            return self.keys_at_commit(None);
        }
        if !self.pending.is_empty() {
            self.keys_at_commit(None)?;
        }
        let own = std::mem::take(&mut self.own);
        self.held = false;
        if own.values().all(|o| o.changes.iter().all(Option::is_none)) {
            return Ok(());
        }
        self.committing = true;
        self.splicing = own
            .values()
            .flat_map(|o| o.blocks.iter().map(|(k, v)| (k.clone(), v.clone())))
            .collect();
        let written = self.rows_into_newest(&own);
        self.splicing.clear();
        self.committing = false;
        written
    }

    /// A transaction's rows written into the newest root, as a statement at READ COMMITTED writes them,
    /// and its keys checked there: run again from the newest root where a block it locks was written
    /// meanwhile.
    fn rows_into_newest(&mut self, own: &BTreeMap<String, OwnRows>) -> Result<()> {
        let mark = self.mark();
        let seen_catalog = self.root.catalog_named();
        loop {
            self.stale = false;
            self.touched = Default::default();
            let mut root = self.root_for_commit(seen_catalog, own)?;
            self.laid_on(&mut root)?;
            self.root = root;
            for (name, rows) in own {
                let ti = self
                    .catalog
                    .tables
                    .iter()
                    .position(|t| t.name == *name)
                    .ok_or_else(concurrent_update)?;
                self.apply_found(ti, rows.came_to(), rows.found_at())?;
                if self.stale {
                    break;
                }
            }
            if !self.stale && self.exclusions_checked().map_err(met_since)? && !self.stale {
                let touched = std::mem::take(&mut self.touched);
                self.keys_checked(&touched).map_err(met_since)?;
            }
            if !self.stale {
                self.pending = Default::default();
                return Ok(());
            }
            self.back_to(&mark);
        }
    }

    /// The root a transaction's commit writes its rows on: the newest, with each order it declared as
    /// it declared it; refused where another's DDL since changed a table it wrote.
    fn root_for_commit(
        &mut self,
        seen_catalog: (Extent, u64),
        own: &BTreeMap<String, OwnRows>,
    ) -> Result<Root> {
        let mut root = self.reader.peek_root()?;
        match &self.declared {
            Some(d) => {
                // Where another writer's commit moved the catalog since, its statements are
                // declared again there, and a table it wrote rows of stands as it wrote them.
                if let Some(catalog) = self.committed_ddl(&root, d.from(), d.own(), d.given())? {
                    for name in own.keys() {
                        let (Some(a), Some(b)) = (self.catalog.table(name), catalog.table(name))
                        else {
                            return Err(concurrent_update());
                        };
                        if !a.same_shape(b) {
                            return Err(concurrent_update());
                        }
                    }
                }
                let mut stage = self.reader.stage();
                // What a DROP of it took out goes; what it made, made again, is laid down after.
                root.orders
                    .retain(|(t, o, _)| !d.taken_out().contains(&(t.clone(), o.clone())));
                for (tn, on) in d.made() {
                    let t = self.catalog.table(tn).expect("a table it declared");
                    let o = t
                        .orders
                        .iter()
                        .find(|x| x.name == *on)
                        .expect("an order it declared");
                    let top = stage.place(&encode_top(&empty_head(t, o), &[]))?;
                    match root.orders.iter_mut().find(|(a, b, _)| a == tn && b == on) {
                        Some(named) => named.2 = top,
                        None => root.orders.push((tn.clone(), on.clone(), top)),
                    }
                }
            }
            None if root.catalog_named() != seen_catalog => {
                let catalog = Snail::catalog(&self.reader, &root)?;
                for name in own.keys() {
                    let (Some(a), Some(b)) = (self.catalog.table(name), catalog.table(name)) else {
                        return Err(concurrent_update());
                    };
                    if !a.same_shape(b) {
                        return Err(concurrent_update());
                    }
                }
                self.catalog = catalog;
            }
            None => {}
        }
        Ok(root)
    }
}
