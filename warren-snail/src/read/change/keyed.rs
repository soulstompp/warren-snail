//! A declaration that adds or takes out the column an index keeps its expression in, on a table that
//! holds rows: the table's order keeps its blocks, each block's page map and entry written again with
//! that column's pages added or left out, its other columns' pages named as they lie; only the
//! strands it makes are laid from the table's rows.

use super::{carried_through, created_unique, datum_typed, push, settle, Change, Node, Replacing};
use super::super::statement::{Datum, Row};
use super::super::{fill, Snail};
use crate::catalog::{Catalog, Level, Order, Table};
use crate::directory::{build_from, read_map, ColumnPages, Entry, Head, PageEntry, Summary, Tail};
use crate::file::{Extent, Place, Root};
use crate::places::{month_of, KeyValue};
use crate::values::Values;
use crate::write::{empty_head, leaf_descriptors, top_read};
use crate::{Error, Result};
use std::collections::{BTreeMap, HashMap};

/// For each column of `t`, the column of `x` it was: by its number, one an index keeps its expression
/// in by its name and expression, the arrival number as itself; none where `t` adds it. None where
/// the two differ in anything else: a column of the table's own added, dropped or retyped.
pub(super) fn columns_from(x: &Table, t: &Table) -> Option<Vec<Option<usize>>> {
    if x.dropped != t.dropped {
        return None;
    }
    let generated = |c: &crate::catalog::Column| c.generated.as_ref().map(|g| g.expr.to_string());
    let mut from = Vec::with_capacity(t.columns.len());
    for (c, col) in t.columns.iter().enumerate() {
        let was = if col.is_arrival() {
            Some(x.arrival()?)
        } else if col.is_keyed() {
            x.columns.iter().position(|y| {
                y.name == col.name && y.ty == col.ty && generated(y) == generated(col)
            })
        } else {
            let was = x.numbered(t.number(c))?;
            let y = &x.columns[was];
            if y.ty != col.ty || y.is_virtual() != col.is_virtual() {
                return None;
            }
            Some(was)
        };
        from.push(was);
    }
    // Every column of its own it held stands.
    let held = |c: usize| !x.columns[c].is_keyed();
    if (0..x.columns.len()).filter(|&c| held(c)).any(|c| !from.contains(&Some(c))) {
        return None;
    }
    Some(from)
}

/// Whether two orders of a table are the same order, each column the one it was (`columns_from`),
/// wherever it stands among the table's columns now.
fn same_order(x: &Order, t: &Order, from: &[Option<usize>]) -> bool {
    let was = |c: usize| from.get(c).copied().flatten();
    let level = |l: Level| -> Option<Level> {
        Some(match l {
            Level::Column(c) => Level::Column(was(c)?),
            Level::MonthUtc(c) => Level::MonthUtc(was(c)?),
            Level::Scaled(c, p) => Level::Scaled(was(c)?, p),
        })
    };
    x.columns.len() == t.columns.len()
        && t.columns.iter().zip(&x.columns).all(|(&c, &y)| was(c) == Some(y))
        && x.levels.len() == t.levels.len()
        && t.levels.iter().zip(&x.levels).all(|(&l, &y)| level(l) == Some(y))
        && x.unique == t.unique
        && x.table_order == t.table_order
        && x.method == t.method
        && x.desc == t.desc
        && x.nulls_first == t.nulls_first
}

impl Snail {
    /// Whether a declaration's change to a table holding rows, `x` as it stood and `t` as `catalog`
    /// declares it, is laid along its blocks (`lay_along`): a column an index keeps its expression in
    /// added or taken out, or a strand made, its own columns, its order and its other strands as they
    /// stood, every strand it makes a B-tree or the like (no element strand, no BRIN, no EXCLUDE);
    /// and no row of it committed since by another writer, but where the transaction holds one
    /// snapshot and wrote none of its blocks (`lay_along`). Any other is laid out again whole.
    pub(super) fn lays_along(
        &self,
        catalog: &Catalog,
        x: &Table,
        t: &Table,
        newest: &Root,
    ) -> Result<bool> {
        if self.own.contains_key(&x.name) || x.elements_of.is_some() || t.elements_of.is_some() {
            return Ok(false);
        }
        let Some(from) = columns_from(x, t) else {
            return Ok(false);
        };
        let added = (0..t.columns.len()).any(|c| t.columns[c].is_keyed() && from[c].is_none());
        let kept: Vec<usize> = from.iter().flatten().copied().collect();
        let taken = (0..x.columns.len()).any(|c| x.columns[c].is_keyed() && !kept.contains(&c));
        let makes = t
            .orders
            .iter()
            .any(|o| !o.table_order && !x.orders.iter().any(|y| y.name == o.name));
        if !added && !taken && !makes {
            return Ok(false);
        }
        let brins = |b: &[crate::catalog::Brin]| -> Vec<_> {
            b.iter()
                .map(|x| {
                    let mut y = x.clone();
                    y.name.clear();
                    y.options.clear();
                    y
                })
                .collect()
        };
        if brins(&x.brins) != brins(&t.brins) {
            return Ok(false);
        }
        let (Some(xo), Some(to)) = (
            x.orders.iter().find(|o| o.table_order),
            t.orders.iter().find(|o| o.table_order),
        ) else {
            return Ok(false);
        };
        let unmoved = |c: usize| from.get(c).copied().flatten() == Some(c);
        if xo.name != to.name
            || xo.levels != to.levels
            || !to.levels.iter().all(|l| unmoved(l.column()))
            || xo.unique != to.unique
        {
            return Ok(false);
        }
        for o in t.orders.iter().filter(|o| !o.table_order) {
            let fits = match x.orders.iter().find(|y| y.name == o.name) {
                Some(y) => same_order(y, o, &from),
                None => o.exclusion.is_none(),
            };
            if !fits {
                return Ok(false);
            }
        }
        // An element strand it makes lays the table out again.
        let strands_made = catalog.tables.iter().any(|s| {
            s.elements_of.as_deref() == Some(t.name.as_str()) && self.catalog.table(&s.name).is_none()
        });
        // Where another writer committed rows of it since, a transaction of one snapshot still lays
        // it along, again on the newest root for its commit (`lay_along`).
        if strands_made || (self.relaid_unread(x, newest)? && !self.held) {
            return Ok(false);
        }
        Ok(true)
    }

    /// Whether another writer committed a block of `table` since the root the statement read, or
    /// the snapshot a transaction of one snapshot took: an order's top on `newest` other than the
    /// one read, where the statement or the transaction wrote none of its blocks; where it wrote
    /// some, a block of `newest` other than the one each of its own stands in for, or one it read,
    /// in place.
    pub(super) fn written_since(&self, table: &Table, newest: &Root) -> Result<bool> {
        let ti = self.catalog.tables.iter().position(|x| x.name == table.name);
        let from = match self.held {
            true => self.own_from.as_ref().unwrap_or(&self.root),
            false => &self.root,
        };
        for (t, o, e) in newest.orders.iter().filter(|(t, _, _)| *t == table.name) {
            let Some((_, _, read)) = from.orders.iter().find(|(a, b, _)| a == t && b == o) else {
                return Ok(true);
            };
            if read == e {
                continue;
            }
            let own = ti.and_then(|ti| {
                let oi = self.catalog.tables[ti].orders.iter().position(|x| x.name == *o)?;
                self.rebased.get(&(ti, oi))
            });
            let Some(own) = own else {
                return Ok(true);
            };
            if newest.turn == from.turn {
                continue;
            }
            let mut stands: Vec<Extent> = Vec::new();
            for c in self.blocks_under(*e)? {
                match own.iter().find(|b| b.child == c) {
                    Some(b) => stands.extend(b.entries.iter().map(|x| x.child)),
                    None => stands.push(c),
                }
            }
            if let Some(b) = own.iter().find(|b| b.child == Extent::default()) {
                if !stands.is_empty() {
                    return Ok(true);
                }
                stands.extend(b.entries.iter().map(|x| x.child));
            }
            if stands != self.blocks_under(*read)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// A transaction of one snapshot's commit root with the blocks its declarations laid along in
    /// place of those they stand for, so that its rows are written into them.
    pub(in crate::read) fn laid_on(&mut self, root: &mut Root) -> Result<()> {
        let mut stage = self.reader.stage();
        for ((ti, oi), blocks) in self.rebased.clone() {
            let table = &self.catalog.tables[ti];
            let order = &table.orders[oi];
            let at = root
                .orders
                .iter()
                .position(|(t, o, _)| *t == table.name && *o == order.name)
                .ok_or_else(|| Error::new(format!("{}: the root names no {}", table.name, order.name)))?;
            let (mut head, entries) = top_read(table, order, &self.reader.read_extent(root.orders[at].2)?)?;
            let mut top = Node {
                entries,
                height: head.height,
                kids: BTreeMap::new(),
                at: Extent::default(),
            };
            let mut replaced: BTreeMap<Vec<usize>, Vec<Entry>> = BTreeMap::new();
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
                if super::entry_at(&top, &path).child != b.child {
                    return Err(super::super::beside::concurrent_update());
                }
                replaced.insert(path, b.entries);
            }
            let head = built.unwrap_or(head);
            settle(&mut top, &mut Vec::new(), &replaced, &mut stage, &mut Vec::new(), &head)?;
            let (bytes, _) = build_from(head, top.entries, top.height, &mut |x| stage.place(x))?;
            root.orders[at].2 = stage.place(&bytes)?;
        }
        Ok(())
    }

    /// The block each entry of the order under `top` names, first to last.
    fn blocks_under(&self, top: Extent) -> Result<Vec<Extent>> {
        let (head, entries) = crate::directory::decode_top(&self.reader.read_extent(top)?)?;
        let mut node = Node {
            entries,
            height: head.height,
            kids: BTreeMap::new(),
            at: Extent::default(),
        };
        let mut paths = Vec::new();
        self.every_block(&mut node, &head, &mut Vec::new(), &mut paths)?;
        Ok(paths.iter().map(|p| super::entry_at(&node, p).child).collect())
    }

    /// A table a declaration lays along its blocks (`lays_along`), `x` as it stood, from `rows`, the
    /// table's live rows as `x` held them (`lay_rows_along`). A transaction of one snapshot laying a
    /// table another writer committed rows of since lays it on its snapshot for its own reads, and
    /// again on the newest root for its commit (`laid_on_newest`).
    pub(super) fn lay_along(&mut self, name: &str, x: &Table, rows: Vec<Row>) -> Result<()> {
        let newest = self.reader.peek_root()?;
        let kept = match self.held && self.written_since(x, &newest)? {
            true => Some(self.rebased.clone()),
            false => None,
        };
        self.lay_rows_along(name, x, rows)?;
        match kept {
            Some(kept) => self.laid_on_newest(name, x, &newest, kept),
            None => Ok(()),
        }
    }

    /// A table laid along again for a transaction of one snapshot's commit (`lay_along`): on the
    /// newest root, its orders the declaration makes empty there, from the table's rows there read
    /// as `x` held them; what the transaction staged for its commit before the declaration, `kept`,
    /// with what this lays, the version the transaction reads left as its snapshot's laying made it.
    fn laid_on_newest(
        &mut self,
        name: &str,
        x: &Table,
        newest: &Root,
        kept: BTreeMap<(usize, usize), Vec<super::Rebased>>,
    ) -> Result<()> {
        let ti = self
            .catalog
            .tables
            .iter()
            .position(|t| t.name == name)
            .expect("a table laid along stands");
        let mut stage = self.reader.stage();
        let mut on = self.root.clone();
        for (tn, on_name, e) in on.orders.iter_mut().filter(|(tn, _, _)| tn == name) {
            match newest.orders.iter().find(|(a, b, _)| a == tn && b == on_name) {
                Some((_, _, n)) => *e = *n,
                None => {
                    let t = &self.catalog.tables[ti];
                    let o = t
                        .orders
                        .iter()
                        .find(|o| o.name == *on_name)
                        .expect("an order the declaration made");
                    *e = stage.place(&crate::directory::encode_top(&empty_head(t, o), &[]))?;
                }
            }
        }
        let mut as_held = self.catalog.clone();
        as_held.tables[ti] = x.clone();
        let declared = std::mem::replace(&mut self.catalog, as_held);
        let rows = self.on_newest(|s| s.rows_where(ti, &[], &[], false));
        self.catalog = declared;
        let rows = rows?;
        let view = std::mem::replace(&mut self.root, on);
        self.rebased = kept;
        let laid = self.lay_rows_along(name, x, rows);
        self.root = view;
        laid
    }

    /// A table's live rows on the newest root with what the transaction of one snapshot changed of
    /// it in place: the newest root's, less each row of its snapshot that `read`, its rows as the
    /// transaction reads them, no longer holds, with each `read` holds that its snapshot did not.
    pub(super) fn newest_with_own(&mut self, ti: usize, read: &[Row]) -> Result<Vec<Row>> {
        let mut rows = self.on_newest(|s| s.rows_where(ti, &[], &[], false))?;
        let Some(from) = self.own_from.clone() else {
            return Ok(rows);
        };
        let seen = std::mem::replace(&mut self.root, from);
        let was = self.comparing.replace(true);
        let snapshot = self.rows_where(ti, &[], &[], false);
        self.comparing.set(was);
        self.root = seen;
        let snapshot = snapshot?;
        let mut owed: std::collections::HashMap<&Row, i64> = std::collections::HashMap::new();
        for r in read {
            *owed.entry(r).or_default() += 1;
        }
        for r in &snapshot {
            *owed.entry(r).or_default() -= 1;
        }
        let mut taken: std::collections::HashMap<Row, i64> = std::collections::HashMap::new();
        let mut added = Vec::new();
        for (r, n) in owed {
            match n < 0 {
                true => {
                    taken.insert(r.clone(), -n);
                }
                false => added.extend(std::iter::repeat_n(r.clone(), n as usize)),
            }
        }
        rows.retain(|r| match taken.get_mut(r) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        });
        rows.extend(added);
        Ok(rows)
    }

    /// A table a transaction of one snapshot lays out again whole where another writer committed
    /// rows of it since (`relaid_rows`): laid from `read`, its rows as the transaction reads them,
    /// for its own reads; then again from `committed`, the newest root's with its own changes in
    /// place, on the orders as the declaration made them, for its commit, which writes what that
    /// laying holds as its own.
    pub(super) fn relay_twice(
        &mut self,
        name: &str,
        x: &Table,
        read: Vec<Row>,
        committed: Vec<Row>,
        retyped: Option<&(String, String, Option<String>)>,
    ) -> Result<()> {
        let made = self.root.clone();
        self.relay(name, x, read, retyped)?;
        let view = std::mem::replace(&mut self.root, made);
        let laid = self.relay(name, x, committed, retyped);
        self.root = view;
        laid
    }

    /// A table laid along (`lay_along`) on the root the round reads: where a column moves, every
    /// block of its order written again with the columns an index keeps its expression in that it
    /// adds, computed from each live row and each dead row a round may still read, and without those
    /// it takes out; then each strand it makes laid from `rows`, the table's live rows as `x` held
    /// them.
    fn lay_rows_along(&mut self, name: &str, x: &Table, rows: Vec<Row>) -> Result<()> {
        let ti = self
            .catalog
            .tables
            .iter()
            .position(|t| t.name == name)
            .expect("a table laid along stands");
        let t = self.catalog.tables[ti].clone();
        let from = columns_from(x, &t).expect("a table laid along keeps its columns");
        let oi = t.orders.iter().position(|o| o.table_order).expect("a table's order");
        self.own.remove(name);
        // Its order's blocks stand as they lie where no column moves among them.
        let moves = from.len() != x.columns.len() || from.iter().enumerate().any(|(c, f)| *f != Some(c));
        if moves {
            self.blocks_along(ti, oi, x, &from)?;
        }
        let made: Vec<usize> = (0..t.orders.len())
            .filter(|&i| !t.orders[i].table_order)
            .filter(|&i| !x.orders.iter().any(|y| y.name == t.orders[i].name))
            .collect();
        if made.is_empty() {
            return Ok(());
        }
        let mut rows = carried_through(x, &t, &rows);
        for r in rows.iter_mut() {
            fill::generate(&t, r)?;
        }
        let changes: Vec<Change> = rows.into_iter().map(Change::Insert).collect();
        let mut stage = self.reader.stage();
        for i in made {
            self.apply_order(&mut stage, ti, &t, i, &changes).map_err(created_unique)?;
        }
        Ok(())
    }

    /// Every block of order `oi` of table `ti` written again: its page map and entry with the leaves
    /// of the columns it adds and without those it takes out, the pages of the leaves it keeps named
    /// as they lie; the directory above them written afresh under the order's new head.
    fn blocks_along(
        &mut self,
        ti: usize,
        oi: usize,
        x: &Table,
        from: &[Option<usize>],
    ) -> Result<()> {
        let t = self.catalog.tables[ti].clone();
        let to = &t.orders[oi];
        let xo = x
            .orders
            .iter()
            .find(|o| o.table_order)
            .expect("a table's order");
        let at = self
            .root
            .orders
            .iter()
            .position(|(a, b, _)| *a == t.name && *b == to.name)
            .ok_or_else(|| Error::new(format!("{}: the root names no {}", t.name, to.name)))?;
        let (was, entries) = top_read(x, xo, &self.reader.read_extent(self.root.orders[at].2)?)?;
        let mut top = Node {
            entries,
            height: was.height,
            kids: BTreeMap::new(),
            at: Extent::default(),
        };
        let mut paths = Vec::new();
        self.every_block(&mut top, &was, &mut Vec::new(), &mut paths)?;
        // Each leaf the order holds now, by the leaf it was, where it held it.
        let slot_from: Vec<Option<usize>> = to
            .columns
            .iter()
            .flat_map(|&c| {
                let n = t.leaf_count(c);
                let start = from[c].and_then(|o| xo.slots(x, o)).map(|r| r.start);
                (0..n).map(move |i| start.map(|s| s + i))
            })
            .collect();
        let mut head = empty_head(&t, to);
        head.level_text = was.level_text.clone();
        head.cut_under = was.cut_under.clone();
        head.height = was.height;
        for (s, f) in slot_from.iter().enumerate() {
            if let Some(o) = f {
                head.units[s] = was.units[*o];
            }
        }
        let replacing = self.own_from.is_none().then(Replacing::begin);
        let mut stage = self.reader.stage();
        let mut replaced: BTreeMap<Vec<usize>, Vec<Entry>> = BTreeMap::new();
        for path in paths {
            let old = super::entry_at(&top, &path).clone();
            let new = self.block_along(&mut stage, &t, to, x, xo, from, &slot_from, &was, &mut head, &old)?;
            self.rebase((ti, oi), &old, std::slice::from_ref(&new))?;
            replaced.insert(path, vec![new]);
        }
        // The commit reads the order under the head it holds, and builds it under this one.
        if let Some(first) = self.rebased.get_mut(&(ti, oi)).and_then(|l| l.first_mut()) {
            first.head = Some(head.clone());
        }
        let mut gone = Vec::new();
        settle(&mut top, &mut Vec::new(), &replaced, &mut stage, &mut gone, &head)?;
        let (bytes, _) = build_from(head, top.entries, top.height, &mut |b| stage.place(b))?;
        let extent = stage.place(&bytes)?;
        gone.push(std::mem::replace(&mut self.root.orders[at].2, extent));
        if let Some(r) = replacing {
            gone.extend(r.end());
            self.reader.staged_replaced(&gone);
        }
        Ok(())
    }

    /// The path to every block under `node`, first to last, reading each directory page on the way.
    fn every_block(
        &self,
        node: &mut Node,
        head: &Head,
        path: &mut Vec<usize>,
        out: &mut Vec<Vec<usize>>,
    ) -> Result<()> {
        for i in 0..node.entries.len() {
            path.push(i);
            if node.height > 1 {
                self.read_kid(node, head, i)?;
                let kid = node.kids.get_mut(&i).expect("a page just read");
                self.every_block(kid, head, path, out)?;
            } else {
                out.push(path.clone());
            }
            path.pop();
        }
        Ok(())
    }

    /// The rows of a block the transaction wrote, `old` under `map`, that were dead before it wrote
    /// it: those dead in the one committed block it stands for, where every row of that block lies
    /// where it lay and stays dead; none where the order held no row. None where it cannot tell: the
    /// block stands for several, or with others for one, or its rows were laid out again.
    fn dead_before(
        &self,
        old: &Entry,
        was: &Head,
        map: &crate::directory::PageMap,
    ) -> Result<Option<std::collections::BTreeSet<u32>>> {
        let Some(r) = self
            .rebased
            .values()
            .flatten()
            .find(|r| r.entries.iter().any(|e| e.child == old.child))
        else {
            return Ok(None);
        };
        if r.child == Extent::default() {
            return Ok(Some(Default::default()));
        }
        if r.entries.len() != 1 {
            return Ok(None);
        }
        let mut stood = old.clone();
        stood.child = r.child;
        let before = read_map(&self.reader, &stood, &was.level_text)?;
        let dead: std::collections::BTreeSet<u32> = before.dead.iter().copied().collect();
        let kept = before.sorted == map.sorted
            && before.rows() <= map.rows()
            && dead.iter().all(|p| map.dead.binary_search(p).is_ok());
        Ok(kept.then_some(dead))
    }

    /// One block of the table's order written again (`blocks_along`): its page map with the leaves
    /// the order holds now, a leaf it adds written from the block's rows, sorted rows in pages of its
    /// unit and the tail's in pages of one disk page, a dead row's as a live row's where a round may
    /// still read it (a row the transaction left dead, or one a round holding a generation older than
    /// its death reads), NULL where none can; its entry with what it keeps of each leaf. Widens `head`'s
    /// unit of a leaf it adds to the block's.
    #[allow(clippy::too_many_arguments)]
    fn block_along(
        &self,
        w: &mut dyn Place,
        t: &Table,
        to: &Order,
        x: &Table,
        xo: &Order,
        from: &[Option<usize>],
        slot_from: &[Option<usize>],
        was: &Head,
        head: &mut Head,
        old: &Entry,
    ) -> Result<Entry> {
        let map = read_map(&self.reader, old, &was.level_text)?;
        let positions = map.rows() as usize;
        let older = crate::lock::older_held(self.reader.file(), self.root.turn)?;
        let staged = old.child.start >= crate::file::STAGED;
        let dead_before = match staged {
            true => self.dead_before(old, was, &map)?,
            false => None,
        };
        // A committed dead row a round may read: one holding a generation older than its death,
        // or older than this one where its death is not known.
        let mut held_before: HashMap<u64, bool> = HashMap::new();
        for &d in map.died.iter().filter(|&&d| d != 0) {
            if let std::collections::hash_map::Entry::Vacant(v) = held_before.entry(d) {
                v.insert(crate::lock::older_held(self.reader.file(), d)?);
            }
        }
        let died: HashMap<u32, u64> = map.dead.iter().copied().zip(map.died.iter().copied()).collect();
        let readable = |p: usize| {
            (staged && dead_before.as_ref().is_none_or(|b| !b.contains(&(p as u32))))
                || match died.get(&(p as u32)) {
                    Some(d) if *d != 0 => held_before[d],
                    _ => older,
                }
        };
        let sorted = map.sorted as usize;
        let dead: std::collections::BTreeSet<u32> = map.dead.iter().copied().collect();
        let live: Vec<usize> = (0..positions).filter(|p| !dead.contains(&(*p as u32))).collect();
        let adds = slot_from.iter().any(Option::is_none);
        // The block's columns as the order holds them now, a column it adds computed from each row
        // (`block_along`); read only where it adds one.
        let mut columns: Vec<Values> = Vec::new();
        if adds {
            let held = self.block_columns(x, xo, &map)?;
            columns = t
                .columns
                .iter()
                .enumerate()
                .map(|(c, col)| match from[c].and_then(|o| xo.slot(o)) {
                    Some(s) => held[s].clone(),
                    None => Values::new(col.ty),
                })
                .collect();
            let added: Vec<usize> = (0..t.columns.len())
                .filter(|&c| from[c].and_then(|o| xo.slot(o)).is_none())
                .collect();
            for p in 0..positions {
                let mut row: Vec<Datum> = t
                    .columns
                    .iter()
                    .enumerate()
                    .map(|(c, col)| match added.contains(&c) {
                        true => Datum::Null,
                        false => datum_typed(&columns[c], p, col.ty),
                    })
                    .collect();
                if !dead.contains(&(p as u32)) || readable(p) {
                    fill::generate(t, &mut row)?;
                }
                for &c in &added {
                    let d = match t.columns[c].is_virtual() || !t.columns[c].is_keyed() {
                        true => Datum::Null,
                        false => row[c].clone(),
                    };
                    push(&mut columns[c], &d);
                }
            }
        }
        let keys: Vec<Vec<KeyValue>> = if adds {
            let orderers = to
                .levels
                .iter()
                .map(|l| t.columns[l.column()].orderer())
                .collect::<Result<Vec<_>>>()?;
            (0..positions)
                .map(|p| {
                    let mut out = Vec::with_capacity(to.levels.len());
                    crate::write::key_of(t, to, &columns, p, &orderers, None, &mut out)?;
                    Ok(out)
                })
                .collect::<Result<_>>()?
        } else {
            Vec::new()
        };
        let leaves = to.leaves(t);
        let descs = leaf_descriptors(t, to)?;
        let mut pages: Vec<ColumnPages> = Vec::with_capacity(leaves.len());
        let mut sums: Vec<Summary> = Vec::with_capacity(leaves.len());
        let mut entry = old.clone();
        let mut leaf_values: Vec<Option<Values>> = vec![None; leaves.len()];
        for (s, (c, leaf)) in leaves.iter().enumerate() {
            if let Some(o) = slot_from[s] {
                pages.push(map.columns[o].clone());
                sums.push(old.columns[o]);
                continue;
            }
            let first = to.leaf_slot(t, *c).expect("a column the order holds");
            let values = t
                .split_leaves(*c, columns[*c].clone())
                .swap_remove(s - first);
            // The leaf's unit from its furthest-out place in the block, as the cut weighs it.
            let mut sum = vec![0u64];
            for p in 0..positions {
                sum.push(sum[p] + values.plain(p, leaf.ty) * 8);
            }
            let widths = crate::cut::Widths(vec![crate::cut::Width::Bits(sum)]);
            let block = [crate::cut::Block {
                place: Vec::new(),
                start: 0,
                end: positions,
            }];
            let keyed = crate::places::Keys {
                stride: to.levels.len(),
                data: keys.iter().flatten().cloned().collect(),
            };
            let most = crate::cut::largest_places(&keyed, &block, to, t, &widths);
            let k = widths.unit(0, most[0][0], positions);
            head.units[s] = head.units[s].max(k as u32);
            let place = |e: crate::encode::Encoded, base: usize, w: &mut dyn Place| -> Result<(Option<Extent>, Vec<PageEntry>)> {
                let dictionary = e.dictionary.map(|d| w.place(&d)).transpose()?;
                let pages = e
                    .pages
                    .iter()
                    .map(|p| {
                        Ok(PageEntry {
                            at: w.place(&p.bytes)?,
                            first_row: (base + p.first_row) as u32,
                            rows: p.rows as u32,
                            first: keys[base + p.first_row].clone(),
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok((dictionary, pages))
            };
            let ordered: Vec<usize> = (0..sorted).collect();
            let (dictionary, mut written) = match sorted {
                0 => (None, Vec::new()),
                _ => place(crate::encode::encode(&descs[s], leaf.ty, &values.gather(&ordered), k)?, 0, &mut *w)?,
            };
            if positions > sorted {
                let tail: Vec<usize> = (sorted..positions).collect();
                let e = crate::encode::tail_pages(
                    &descs[s],
                    leaf.ty,
                    &values.gather(&tail),
                    crate::cut::DATA_PAGE_PAGES,
                )?;
                written.extend(place(e, sorted, &mut *w)?.1);
            }
            let cp = ColumnPages {
                dictionary,
                pages: written,
                unit: k as u32,
            };
            let held = values.gather(&live);
            let present: Vec<i128> = (0..held.len()).filter_map(|i| held.wide(i)).collect();
            sums.push(Summary {
                nulls: held.nulls() as u32,
                min: present.iter().copied().min().unwrap_or(0),
                max: present.iter().copied().max().unwrap_or(0),
                pages: (cp.dictionary.map_or(0, Extent::pages)
                    + cp.pages.iter().map(|p| p.at.pages()).sum::<u64>()) as u32,
                wide: leaf.ty.is_wide() && leaf.nested.is_none(),
            });
            pages.push(cp);
            leaf_values[s] = Some(held);
        }
        // What the entry keeps of a slot list's leaves: each as it was, or for a leaf it adds, made.
        let old_at = |list: &[u32], s: u32| -> Option<usize> {
            let o = slot_from[s as usize]? as u32;
            list.iter().position(|&x| x == o)
        };
        entry.months = Vec::with_capacity(head.month_slots.len());
        entry.ends = Vec::with_capacity(head.month_slots.len());
        for &s in &head.month_slots {
            match old_at(&was.month_slots, s) {
                Some(i) => {
                    entry.months.push(old.months[i]);
                    entry.ends.push(old.ends[i]);
                }
                None => {
                    let (mut months, mut ends) = ([0u32; 12], [0u32; 2]);
                    let held = leaf_values[s as usize].as_ref().expect("a leaf it adds");
                    for v in held.ints().map_or(Vec::new(), |v| v.iter().flatten().copied().collect()) {
                        match month_of(v) {
                            Some(m) => months[m as usize - 1] += 1,
                            None => ends[(v > 0) as usize] += 1,
                        }
                    }
                    entry.months.push(months);
                    entry.ends.push(ends);
                }
            }
        }
        entry.bytes = head
            .text_slots
            .iter()
            .map(|&s| match old_at(&was.text_slots, s) {
                Some(i) => Ok(old.bytes[i]),
                None => {
                    let held = leaf_values[s as usize].as_ref().expect("a leaf it adds");
                    u32::try_from(held.bytes()).map_err(|_| {
                        Error::new(format!("{}: a block holds more text than its count", t.name))
                    })
                }
            })
            .collect::<Result<_>>()?;
        let mut tails: Vec<Tail> = Vec::with_capacity(head.bound_slots.len());
        for &s in &head.bound_slots {
            let tail = match old_at(&was.bound_slots, s) {
                Some(i) => old.tails.get(i).cloned().unwrap_or_default(),
                None => {
                    let c = to.columns[to
                        .columns
                        .iter()
                        .position(|&c| to.leaf_slot(t, c) == Some(s as usize))
                        .expect("a bounded column")];
                    let ty = t.columns[c].ty;
                    let orderer = t.columns[c].orderer()?;
                    let bounds = live
                        .iter()
                        .filter_map(|&r| crate::write::compared_key(ty, orderer, &columns[c], r))
                        .fold(None, |m: Option<(Vec<u8>, Vec<u8>)>, v| {
                            Some(match m {
                                None => (v.clone(), v),
                                Some((lo, hi)) if v < lo => (v, hi),
                                Some((lo, hi)) if v > hi => (lo, v),
                                kept => kept.unwrap(),
                            })
                        });
                    match bounds {
                        Some((lo, hi)) => crate::directory::bounds_of(&mut sums[s as usize], &lo, &hi),
                        None => Tail::default(),
                    }
                }
            };
            tails.push(tail);
        }
        if tails.iter().all(|x| *x == Tail::default()) {
            tails.clear();
        }
        let spanned_before = crate::spans::columns(x, xo);
        entry.spans = crate::spans::columns(t, to)
            .into_iter()
            .map(|c| match from[c].and_then(|o| spanned_before.iter().position(|&y| y == o)) {
                Some(i) => old.spans[i].clone(),
                None => crate::spans::of_rows(t.columns[c].ty, &columns[c], &live),
            })
            .collect();
        entry.tails = tails;
        entry.columns = sums;
        let map = crate::directory::PageMap {
            columns: pages,
            ..map
        };
        entry.child = w.place(&map.encode())?;
        Ok(entry)
    }
}
