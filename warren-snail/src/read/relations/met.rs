//! Two relations met: each pair of their rows the ON holds of, or every pair; a row of the side an
//! outer join keeps that meets none, beside NULLs; then the columns the USING merges. The ON reads a
//! pair with the query's around the step after it, its subqueries answered for each pair. Where the
//! ON compares a column of each side by =, a hash on one side's keys, the other's rows reading it a
//! chunk at a time. Where neither side's rows are held whole, each side's are written into batches by
//! a hash of their keys, and each batch met in turn.

use super::{conjuncts, Kind, Merged, Node, Reading, What};
use crate::read::pipeline::{self, parted, Key, Value};
use crate::read::held::{Columns, KeyRows, RowsAt};
use crate::read::spill::{Chunk, Rows, Run, CHUNK};
use crate::{Error, Result};
use sqlparser::ast::{BinaryOperator, Expr};
use std::borrow::Cow;
use std::cmp::Ordering;

/// Two values of an order's level compared as the order compares them: integers as numbers, text
/// of no collation by its bytes; none where either is of another kind or NULL.
fn plain_cmp(a: &Value, b: &Value) -> Option<Ordering> {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => Some(x.cmp(y)),
        (Value::Text(x), Value::Text(y)) => Some(x.as_bytes().cmp(y.as_bytes())),
        _ => None,
    }
}

/// A join's left side, a table, met with its right side by the leading levels of the table's own
/// order: the order, and for each level, outermost first, its place in the left side's rows, the
/// right side's column it is met with by `=`, and the pair of places the join's keys hold them at.
pub(super) struct Lined {
    strand: String,
    left: Vec<usize>,
    right: Vec<usize>,
    pairs: Vec<(usize, usize)>,
}

impl Lined {
    /// What watches the right side's rows as they are placed.
    pub(super) fn watch(&self) -> Watch {
        Watch {
            places: self.right.clone(),
            last: Vec::new(),
            seen: false,
            levels: self.right.len(),
        }
    }
}

/// Rows watched as they are made or placed: the longest prefix of the levels at `places` they come
/// in, in the order an order's levels keep, none past a NULL.
#[derive(Clone)]
pub(super) struct Watch {
    places: Vec<usize>,
    last: Vec<Value>,
    seen: bool,
    levels: usize,
}

impl Watch {
    /// What a step's rows are watched for as it makes them, its columns named `names`: for each
    /// table's own order, the places of the columns of the same names its leading levels hold, as
    /// far as each is one the order compares alike and the step names once.
    pub(super) fn for_orders(catalog: &crate::catalog::Catalog, names: &[String]) -> Vec<Watch> {
        let mut out: Vec<Watch> = Vec::new();
        for t in &catalog.tables {
            let Some(o) = t.orders.iter().find(|o| o.table_order) else {
                continue;
            };
            if o.predicate.is_some() {
                continue;
            }
            let mut places = Vec::new();
            for (li, level) in o.levels.iter().enumerate() {
                let crate::catalog::Level::Column(c) = level else {
                    break;
                };
                if o.desc[li] || crate::catalog::is_system(*c) {
                    break;
                }
                let col = &t.columns[*c];
                if !crate::read::along_orders::alike(col, col) {
                    break;
                }
                let mut named = names.iter().enumerate().filter(|(_, n)| **n == col.name);
                match (named.next(), named.next()) {
                    (Some((p, _)), None) => places.push(p),
                    _ => break,
                }
            }
            if !places.is_empty() && out.iter().all(|w| w.places != places) {
                let levels = places.len();
                out.push(Watch {
                    places,
                    last: Vec::new(),
                    seen: false,
                    levels,
                });
            }
        }
        out
    }

    /// One row more. The levels before the first the row differs from the last row at are kept
    /// as they are; those from it on are the row's.
    pub(super) fn see(&mut self, row: &[Value]) {
        let mut j = self.levels;
        if let Some(n) = self.places[..j]
            .iter()
            .position(|&p| row.get(p).is_none_or(Value::is_null))
        {
            j = n;
        }
        let mut from = 0;
        if self.seen {
            while from < j {
                match plain_cmp(&self.last[from], &row[self.places[from]]) {
                    Some(Ordering::Equal) => from += 1,
                    Some(Ordering::Less) => break,
                    _ => {
                        j = from;
                        break;
                    }
                }
            }
        }
        self.levels = j;
        self.last.truncate(from.min(j));
        let kept = self.last.len();
        self.last
            .extend(self.places[kept..j].iter().map(|&p| row[p].clone()));
        self.seen = true;
    }

    /// Rows it did not see: in no order it knows.
    pub(super) fn blind(&mut self) {
        self.levels = 0;
    }

    /// Rows made before, watched by `seen` as they were made: the levels of its own they came in,
    /// the longest prefix of its places one of those watched holds as far as it came in order.
    pub(super) fn adopt(&mut self, seen: &[Watch]) {
        let mut best = 0;
        for s in seen {
            let common = self
                .places
                .iter()
                .zip(&s.places)
                .take_while(|(a, b)| a == b)
                .count();
            best = best.max(common.min(s.levels));
        }
        self.levels = self.levels.min(best);
    }

    /// How many levels the rows came in.
    pub(super) fn levels(&self) -> usize {
        self.levels
    }
}

/// The keys a hash meets two sides' rows by: each pair the left side's column and the right side's,
/// by their places in the pair. A side's row is read as a pair is, the values of the query around
/// the step after it.
/// The place a key computed from its side's row stands at among a pair's: past every place.
const MADE: usize = usize::MAX;

struct JoinKeys<'f> {
    pairs: Vec<(usize, usize)>,
    /// Of each pair, the expression each side's key is computed by where it is not a column, and
    /// what reads it.
    made: Vec<[Option<&'f Expr>; 2]>,
    frame: Option<&'f pipeline::Frame<'f>>,
    lw: usize,
    rw: usize,
    around: &'f [Value],
    /// The conjuncts of the ON taken as keys: each holds of every pair the keys meet.
    taken: Vec<*const Expr>,
}

impl<'f> JoinKeys<'f> {
    /// The conjuncts of `on` the keys do not take, which a pair the keys meet is still read by.
    fn rest_of(&self, on: Option<&'f Expr>) -> Vec<&'f Expr> {
        let mut cs = Vec::new();
        if let Some(e) = on {
            conjuncts(e, &mut cs);
        }
        cs.into_iter()
            .filter(|c| !self.taken.contains(&(*c as *const Expr)))
            .collect()
    }
}

impl JoinKeys<'_> {
    fn key(&self, pair: &[Value], right: bool) -> Result<Option<Vec<Key>>> {
        let mut k = Vec::with_capacity(self.pairs.len());
        for i in 0..self.pairs.len() {
            let v = self.value(i, pair, right)?;
            if v.is_null() {
                return Ok(None);
            }
            k.push(pipeline::key(&v));
        }
        Ok(Some(k))
    }

    /// The value one side gives pair `i`'s key in `pair`: its column's, or what its expression
    /// computes from it.
    fn value<'p>(&self, i: usize, pair: &'p [Value], right: bool) -> Result<Cow<'p, Value>> {
        let (a, b) = self.pairs[i];
        match (self.made.get(i).and_then(|m| m[usize::from(right)]), self.frame) {
            (Some(e), Some(frame)) => Ok(Cow::Owned(pipeline::eval(
                e,
                pair,
                frame,
                &pipeline::computed_none(),
            )?)),
            _ => Ok(Cow::Borrowed(&pair[if right { b } else { a }])),
        }
    }

    /// A side's key read straight from its own row, where each of that side's keys is one of its
    /// columns, in the order `key` reads them and none past a NULL; none where one is not, and the
    /// key is read from the pair.
    fn at_places(&self, row: &[Value], right: bool) -> Option<Option<Vec<Key>>> {
        let mut k = Vec::with_capacity(self.pairs.len());
        for (a, b) in &self.pairs {
            let i = if right { b } else { a };
            let at = match right {
                false if *i < self.lw => *i,
                true if (self.lw..self.lw + self.rw).contains(i) => *i - self.lw,
                _ => return None,
            };
            let v = row.get(at)?;
            if v.is_null() {
                return Some(None);
            }
            k.push(pipeline::key(v));
        }
        Some(Some(k))
    }

    /// A side's key as the values of its own row, none copied, held keys finding them by the bytes
    /// their keys encode to; none past a NULL. None where a key lies outside the side's row.
    fn values<'r>(&self, row: &'r [Value], right: bool) -> Option<Option<Vec<&'r Value>>> {
        let mut k = Vec::with_capacity(self.pairs.len());
        for (a, b) in &self.pairs {
            let i = if right { b } else { a };
            let at = match right {
                false if *i < self.lw => *i,
                true if (self.lw..self.lw + self.rw).contains(i) => *i - self.lw,
                _ => return None,
            };
            let v = row.get(at)?;
            if v.is_null() {
                return Some(None);
            }
            k.push(v);
        }
        Some(Some(k))
    }

    /// A left row's key; none where a NULL among its values meets nothing.
    fn left(&self, l: &[Value]) -> Result<Option<Vec<Key>>> {
        if let Some(k) = self.at_places(l, false) {
            return Ok(k);
        }
        let mut pair = l.to_vec();
        pair.resize(self.lw + self.rw, Value::Null);
        pair.extend_from_slice(self.around);
        self.key(&pair, false)
    }

    /// A right row's key.
    fn right(&self, r: &[Value]) -> Result<Option<Vec<Key>>> {
        if let Some(k) = self.at_places(r, true) {
            return Ok(k);
        }
        let mut pair = vec![Value::Null; self.lw];
        pair.extend(r.iter().cloned());
        pair.extend_from_slice(self.around);
        self.key(&pair, true)
    }

    fn side(&self, row: &[Value], right: bool) -> Result<Option<Vec<Key>>> {
        match right {
            true => self.right(row),
            false => self.left(row),
        }
    }
}

/// What every row a join makes passes through: whether a pair holds, and the row it makes.
struct Pairs<'p> {
    holds: &'p dyn Fn(&[Value]) -> Result<bool>,
    finish: &'p dyn Fn(Vec<Value>) -> Result<Vec<Value>>,
    lw: usize,
    width: usize,
}

impl Pairs<'_> {
    fn pair(&self, l: &[Value], r: &[Value]) -> Vec<Value> {
        let mut pair = Vec::with_capacity(self.width);
        pair.extend_from_slice(l);
        pair.extend_from_slice(r);
        pair
    }

    /// A pair whose row of the held side was made whole for it: that row's values moved in, the
    /// other's copied. `held_right` where the held row is the right side's.
    fn with_held(&self, row: &[Value], held: Vec<Value>, held_right: bool) -> Vec<Value> {
        let mut pair = Vec::with_capacity(self.width);
        match held_right {
            true => {
                pair.extend_from_slice(row);
                pair.extend(held);
            }
            false => {
                pair.extend(held);
                pair.extend_from_slice(row);
            }
        }
        pair
    }

    fn left_alone(&self, l: &[Value]) -> Result<Vec<Value>> {
        let mut pair = l.to_vec();
        pair.resize(self.width, Value::Null);
        (self.finish)(pair)
    }

    fn right_alone(&self, r: &[Value]) -> Result<Vec<Value>> {
        let mut pair = vec![Value::Null; self.lw];
        pair.extend_from_slice(r);
        (self.finish)(pair)
    }
}

/// One pass of a hash join: `build`'s rows hashed, `probe`'s read a chunk at a time. Where `stops`,
/// the map stops once it passes what the room left free, a chunk at least as the batches count it,
/// before a row is met, and the pass gives the bytes its map took a row so far, none where it met.
#[allow(clippy::too_many_arguments)]
fn probe_pass(
    keys: &JoinKeys,
    pairs: &Pairs,
    build: &dyn RowsAt,
    build_right: bool,
    probe: &Rows,
    keeps_probe: bool,
    keeps_build: bool,
    out: &mut Chunk,
    stops: bool,
) -> Result<Option<u64>> {
    let left = match stops {
        true => crate::room::current().map_or(u64::MAX, |r| r.free_bytes().max(CHUNK)),
        false => u64::MAX,
    };
    let mut map = KeyRows::default();
    let mut held = crate::room::holding(build.count() as u64);
    let mut mapped = build.count() as u64;
    for i in 0..build.count() {
        let r = build.row(i);
        let more = match keys.values(&r, build_right) {
            Some(Some(k)) => map.push(&k, i as u32),
            Some(None) => 0,
            None => match keys.side(&r, build_right)? {
                Some(k) => map.push(&k, i as u32),
                None => 0,
            },
        };
        held.more(more);
        mapped += more;
        if mapped > left {
            let rows = i as u64 + 1;
            return Ok(Some((mapped - build.count() as u64).div_ceil(rows) + 1));
        }
    }
    let mut met = vec![false; build.count()];
    probe.each_chunk(&mut |c| {
        for p in c {
            let mut any = false;
            let mut meet = |i: u32| -> Result<()> {
                let i = i as usize;
                let pair = pairs.with_held(&p, build.row(i), build_right);
                if (pairs.holds)(&pair)? {
                    any = true;
                    met[i] = true;
                    out.push((pairs.finish)(pair)?)?;
                }
                Ok(())
            };
            match keys.values(&p, !build_right) {
                Some(Some(k)) => {
                    for i in map.rows(&k) {
                        meet(i)?;
                    }
                }
                Some(None) => {}
                None => {
                    if let Some(k) = keys.side(&p, !build_right)? {
                        for i in map.rows(&k) {
                            meet(i)?;
                        }
                    }
                }
            }
            if !any && keeps_probe {
                out.push(match build_right {
                    true => pairs.left_alone(&p)?,
                    false => pairs.right_alone(&p)?,
                })?;
            }
        }
        Ok(())
    })?;
    if keeps_build {
        for (i, m) in met.iter().enumerate() {
            if !m {
                let r = build.row(i);
                out.push(match build_right {
                    true => pairs.right_alone(&r)?,
                    false => pairs.left_alone(&r)?,
                })?;
            }
        }
    }
    Ok(None)
}

/// The bytes a row of a side hashed adds to its map where the row is the first of its key: its place
/// in the chain of its key, the first and last row of its key, the end and slot of its key, and the key,
/// a kind byte and 16 for a number a column.
fn map_row(columns: usize) -> u64 {
    4 + 8 + 8 + crate::read::held::SLOT + 17 * columns as u64
}

/// How many times a batch past the room is cut into batches again, before it is held whole: its rows
/// are then one key's, past the room by itself.
const CUTS: u32 = 8;

/// Two sides past the room met in batches: the side of fewer bytes hashed where the room holds it
/// with its map, at `share` bytes a row; else both written again into batches by a hash of their
/// keys, each batch met in turn, so each row is written once more and read back once where its
/// batch fits. A map that passes the room as it is made gives its own bytes a row, its rows held are
/// written into the batches from where they lie, and the batches are as many as those bytes need.
#[allow(clippy::too_many_arguments)]
fn batches(
    keys: &JoinKeys,
    pairs: &Pairs,
    keeps_left: bool,
    keeps_right: bool,
    lrows: &Rows,
    rrows: &Rows,
    cut: u32,
    share: u64,
    out: &mut Chunk,
) -> Result<()> {
    let build_right = rrows.bytes() <= lrows.bytes();
    let (build, probe, keeps_probe, keeps_build) = match build_right {
        true => (rrows, lrows, keeps_left, keeps_right),
        false => (lrows, rrows, keeps_right, keeps_left),
    };
    let free = crate::room::current()
        .map_or(u64::MAX, |r| r.free_bytes())
        .max(CHUNK);
    let mut share = share;
    let mut held = build.bytes() + build.len() as u64 * share;
    let mut holding = None;
    let mut kept = None;
    if held <= free || cut == CUTS {
        holding = Some(crate::room::holding(build.bytes()));
        let mut rows = Columns::default();
        build.each_chunk(&mut |c| {
            c.into_iter().for_each(|r| rows.push(r));
            Ok(())
        })?;
        let stops = cut < CUTS;
        match probe_pass(
            keys,
            pairs,
            &rows,
            build_right,
            probe,
            keeps_probe,
            keeps_build,
            out,
            stops,
        )? {
            None => return Ok(()),
            Some(s) => {
                share = share.max(s);
                held = build.bytes() + build.len() as u64 * share;
                kept = Some(rows);
            }
        }
    }
    let n = ((held / free.div_ceil(2)).max(1) as usize + 1).max(2);
    let route = |r: Vec<Value>, right: bool, keeps: bool, runs: &[Run], out: &mut Chunk| {
        match keys.side(&r, right)? {
            Some(k) => runs[parted::key_hash(&k, cut) as usize % n].push(r),
            None if keeps => out.push(match right {
                true => pairs.right_alone(&r)?,
                false => pairs.left_alone(&r)?,
            }),
            None => Ok(()),
        }
    };
    let of_side = |rows: &Rows, right: bool, keeps: bool, out: &mut Chunk| -> Result<Vec<Run>> {
        let runs: Vec<Run> = (0..n).map(|_| Run::past()).collect();
        match (&kept, right == build_right) {
            (Some(held), true) => held
                .rows()
                .try_for_each(|r| route(r, right, keeps, &runs, out))?,
            _ => rows.each_chunk(&mut |c| {
                c.into_iter()
                    .try_for_each(|r| route(r, right, keeps, &runs, out))
            })?,
        }
        runs.iter().try_for_each(Run::seal)?;
        Ok(runs)
    };
    let ls = of_side(lrows, false, keeps_left, out)?;
    let rs = of_side(rrows, true, keeps_right, out)?;
    drop(kept);
    drop(holding);
    for (l, r) in ls.into_iter().zip(rs) {
        batches(
            keys,
            pairs,
            keeps_left,
            keeps_right,
            &Rows::one(l),
            &Rows::one(r),
            cut + 1,
            share,
            out,
        )?;
    }
    Ok(())
}

/// The two sides met by a hash: on the side the room holds whole, the right side's first; where
/// neither is, in batches.
fn hash_join(
    keys: &JoinKeys,
    pairs: &Pairs,
    kind: Kind,
    lrows: &Rows,
    rrows: &Rows,
    out: &mut Chunk,
) -> Result<()> {
    let keeps_left = matches!(kind, Kind::Left | Kind::Full);
    let keeps_right = matches!(kind, Kind::Right | Kind::Full);
    // A side held whole is hashed where its map, priced at a key a row before it is made, fits what
    // the room leaves free, and stays within it as it is made.
    let (kl, kr) = (keeps_left, keeps_right);
    let mut share = map_row(keys.pairs.len());
    let free = crate::room::current().map_or(u64::MAX, |r| r.free_bytes());
    let fits = |rows: &Rows, share: u64| rows.held_whole() && rows.len() as u64 * share <= free;
    if fits(rrows, share) {
        match rrows.with_held(|rs| probe_pass(keys, pairs, rs, true, lrows, kl, kr, out, true))? {
            None => return Ok(()),
            Some(s) => share = share.max(s),
        }
    }
    if fits(lrows, share) {
        match lrows.with_held(|ls| probe_pass(keys, pairs, ls, false, rrows, kr, kl, out, true))? {
            None => return Ok(()),
            Some(s) => share = share.max(s),
        }
    }
    lrows.write_held()?;
    rrows.write_held()?;
    batches(keys, pairs, keeps_left, keeps_right, lrows, rrows, 0, share, out)
}

/// A FROM's first item, a table, met by WHERE's =s with the one relation after it where the room
/// does not hold that relation whole: by a hash of their keys, in batches where neither side fits,
/// as a JOIN … ON meets its sides. `pairs` each the relation's place and the table's among the
/// FROM's; a pair of rows is handed on as the two make it, WHERE read on it after, as on each pair
/// the two crossed would make.
pub(super) fn keyed_past_the_room(
    first: &Node,
    item: &Node,
    pairs: &[(usize, usize)],
    rows: &Rows,
    xs: &Rows,
    each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
) -> Result<()> {
    let keys = JoinKeys {
        pairs: pairs
            .iter()
            .map(|&(x, t)| (t - first.at, first.width + x - item.at))
            .collect(),
        made: Vec::new(),
        frame: None,
        lw: first.width,
        rw: item.width,
        around: &[],
        taken: Vec::new(),
    };
    let holds = |_: &[Value]| -> Result<bool> { Ok(true) };
    let finish = |pair: Vec<Value>| -> Result<Vec<Value>> { Ok(pair) };
    let pairs = Pairs {
        holds: &holds,
        finish: &finish,
        lw: first.width,
        width: first.width + item.width,
    };
    let mut out = Chunk::new(each);
    hash_join(&keys, &pairs, Kind::Inner, rows, xs, &mut out)?;
    out.finish()
}

/// The two sides met pair by pair: each chunk of the left with each of the right, the right's rows
/// in one where the room holds them.
fn nested_loop(
    pairs: &Pairs,
    kind: Kind,
    lrows: &Rows,
    rrows: &Rows,
    out: &mut Chunk,
) -> Result<()> {
    let keeps_left = matches!(kind, Kind::Left | Kind::Full);
    let keeps_right = matches!(kind, Kind::Right | Kind::Full);
    let mut right_met = vec![false; rrows.len()];
    if rrows.held_whole() {
        rrows.with_held(|rs| {
            lrows.each_chunk(&mut |c| {
                for l in c {
                    let mut any = false;
                    for i in 0..rs.count() {
                        let pair = pairs.pair(&l, &rs.row(i));
                        if (pairs.holds)(&pair)? {
                            any = true;
                            right_met[i] = true;
                            out.push((pairs.finish)(pair)?)?;
                        }
                    }
                    if !any && keeps_left {
                        out.push(pairs.left_alone(&l)?)?;
                    }
                }
                Ok(())
            })
        })?;
    } else {
        lrows.each_chunk(&mut |c| {
            let mut left_met = vec![false; c.len()];
            let mut at = 0;
            rrows.each_chunk(&mut |rc| {
                for (i, r) in rc.iter().enumerate() {
                    for (k, l) in c.iter().enumerate() {
                        let pair = pairs.pair(l, r);
                        if (pairs.holds)(&pair)? {
                            left_met[k] = true;
                            right_met[at + i] = true;
                            out.push((pairs.finish)(pair)?)?;
                        }
                    }
                }
                at += rc.len();
                Ok(())
            })?;
            if keeps_left {
                for (l, m) in c.iter().zip(&left_met) {
                    if !m {
                        out.push(pairs.left_alone(l)?)?;
                    }
                }
            }
            Ok(())
        })?;
    }
    if keeps_right {
        let mut at = 0;
        rrows.each_chunk(&mut |c| {
            for (r, m) in c.iter().zip(&right_met[at..]) {
                if !m {
                    out.push(pairs.right_alone(r)?)?;
                }
            }
            at += c.len();
            Ok(())
        })?;
    }
    Ok(())
}

impl<'a> Reading<'a> {
    /// What a join's ON reads a pair of rows by: the pair's columns, then the query's around the
    /// step, where it is a subquery's; and what answers the subqueries it holds.
    fn on_frame(&self, node: &Node, width: usize) -> pipeline::Frame<'a> {
        let mut columns = self.from.frame_columns(node.at, width);
        if self.outer.is_some() {
            let at = self.from.outer_at;
            columns.extend(self.from.frame_columns(at, self.from.columns.len() - at));
        }
        let ons: &'a super::Ons<'a> = self.ons;
        pipeline::Frame {
            found: Default::default(),
            columns,
            params: self.params,
            release: self.release,
            casings: self.casings,
            types: self.types,
            now: self.now,
            subqueries: ons.get(&(node as *const Node)).copied(),
            reads: Some(self.reads),
            below: None,
        }
    }

    /// The values of the query around the step a pair is read with, where it is a subquery's.
    fn around(&self) -> &'a [Value] {
        self.outer.map_or(&[], |o| o.values.as_slice())
    }
}

impl Reading<'_> {
    /// Two relations met, the rows they make handed to `each` a chunk at a time. The right side's
    /// rows are made for each row of the left where it is lateral.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn met(
        &mut self,
        node: &Node,
        left: &Node,
        right: &Node,
        kind: Kind,
        on: Option<&Expr>,
        merged: &[Merged],
        lrows: Rows,
        rrows: Option<Rows>,
        before: Option<(usize, &[Value])>,
        each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<()> {
        let frame = self.on_frame(node, left.width + right.width);
        let around = self.around();
        let none = pipeline::computed_none();
        // The pairs of places a USING meets, compared by =.
        let usings: Vec<(usize, usize)> = merged
            .iter()
            .map(|m| (m.left - node.at, m.right - node.at))
            .collect();
        let width = left.width + right.width;
        let reads = |e: &Expr, pair: &[Value]| -> Result<bool> {
            match around.is_empty() {
                true => Ok(pipeline::holds(e, pair, &frame, &none)? == Some(true)),
                false => {
                    let mut row = pair.to_vec();
                    row.extend_from_slice(around);
                    Ok(pipeline::holds(e, &row, &frame, &none)? == Some(true))
                }
            }
        };
        let holds = |pair: &[Value]| -> Result<bool> {
            for &(a, b) in &usings {
                if pipeline::equal(&pair[a], &pair[b])? != Some(true) {
                    return Ok(false);
                }
            }
            match on {
                Some(e) => reads(e, pair),
                None => Ok(true),
            }
        };
        let finish = |mut pair: Vec<Value>| -> Result<Vec<Value>> {
            pair.resize(node.width, Value::Null);
            Self::merge(node, node.at, &mut pair)?;
            Ok(pair)
        };
        let pairs = Pairs {
            holds: &holds,
            finish: &finish,
            lw: left.width,
            width,
        };
        let mut out = Chunk::new(each);
        // A LATERAL right side of a RIGHT or FULL JOIN reads nothing of its left side: made once,
        // over the rows before the join, its left side's columns NULL, and met as a side made whole.
        let rrows = match (rrows, kind) {
            (None, Kind::Right | Kind::Full) => {
                let start = before.map_or(left.at, |(s, _)| s);
                let mut ctx: Vec<Value> = before.map(|(_, r)| r.to_vec()).unwrap_or_default();
                ctx.resize(ctx.len() + left.width, Value::Null);
                Some(self.place(right, Some((start, &ctx)), false)?)
            }
            (r, _) => r,
        };
        match rrows {
            Some(rrows) => match self.join_keys(left, right, on, &usings, &frame, around) {
                Some(keys) => {
                    // A pair the keys meet holds the USING and every conjunct they take: it is
                    // read by the rest of the ON alone.
                    let rest = keys.rest_of(on);
                    let rest_holds = |pair: &[Value]| -> Result<bool> {
                        for c in &rest {
                            if !reads(c, pair)? {
                                return Ok(false);
                            }
                        }
                        Ok(true)
                    };
                    let keyed = Pairs {
                        holds: &rest_holds,
                        finish: &finish,
                        lw: left.width,
                        width,
                    };
                    hash_join(&keys, &keyed, kind, &lrows, &rrows, &mut out)?
                }
                None => nested_loop(&pairs, kind, &lrows, &rrows, &mut out)?,
            },
            None => {
                self.foresee_lateral(right, &lrows, before.map_or(&[], |(_, r)| r))?;
                lrows.each_chunk(&mut |c| {
                    for l in c {
                        // The rows before it, and the left side's.
                        let mut ctx: Vec<Value> =
                            before.map(|(_, r)| r.to_vec()).unwrap_or_default();
                        let start = before.map_or(left.at, |(s, _)| s);
                        ctx.extend(l.iter().cloned());
                        let rs = self.place(right, Some((start, &ctx)), false)?;
                        let mut any = false;
                        rs.each_chunk(&mut |rc| {
                            for r in rc {
                                let pair = pairs.pair(&l, &r);
                                if holds(&pair)? {
                                    any = true;
                                    out.push(finish(pair)?)?;
                                }
                            }
                            Ok(())
                        })?;
                        if !any && kind == Kind::Left {
                            out.push(pairs.left_alone(&l)?)?;
                        }
                    }
                    Ok(())
                })?;
            }
        }
        out.finish()
    }

    /// A join's left side handed through as it comes, the right side's rows held whole: its rows
    /// come as the left side's do.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn met_flowing(
        &mut self,
        node: &Node,
        left: &Node,
        right: &Node,
        kind: Kind,
        on: Option<&Expr>,
        merged: &[Merged],
        rrows: Rows,
        before: Option<(usize, &[Value])>,
        preserved: bool,
        each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<()> {
        let frame = self.on_frame(node, left.width + right.width);
        let around = self.around();
        let none = pipeline::computed_none();
        let usings: Vec<(usize, usize)> = merged
            .iter()
            .map(|m| (m.left - node.at, m.right - node.at))
            .collect();
        let width = left.width + right.width;
        let reads = |e: &Expr, pair: &[Value]| -> Result<bool> {
            match around.is_empty() {
                true => Ok(pipeline::holds(e, pair, &frame, &none)? == Some(true)),
                false => {
                    let mut row = pair.to_vec();
                    row.extend_from_slice(around);
                    Ok(pipeline::holds(e, &row, &frame, &none)? == Some(true))
                }
            }
        };
        let keys = self.join_keys(left, right, on, &usings, &frame, around);
        // A pair the keys meet holds the USING and every conjunct they take: it is read by the rest
        // of the ON alone. With no keys every pair is read by all of it.
        let rest = keys.as_ref().map(|k| k.rest_of(on));
        let holds = |pair: &[Value]| -> Result<bool> {
            if let Some(rest) = &rest {
                for c in rest {
                    if !reads(c, pair)? {
                        return Ok(false);
                    }
                }
                return Ok(true);
            }
            for &(a, b) in &usings {
                if pipeline::equal(&pair[a], &pair[b])? != Some(true) {
                    return Ok(false);
                }
            }
            match on {
                Some(e) => reads(e, pair),
                None => Ok(true),
            }
        };
        let finish = |mut pair: Vec<Value>| -> Result<Vec<Value>> {
            pair.resize(node.width, Value::Null);
            Self::merge(node, node.at, &mut pair)?;
            Ok(pair)
        };
        let pairs = Pairs {
            holds: &holds,
            finish: &finish,
            lw: left.width,
            width,
        };
        let keeps_left = kind == Kind::Left;
        let keep_left = matches!(kind, Kind::Inner | Kind::Cross | Kind::Left) && preserved;
        let mut out = Chunk::new(each);
        rrows.with_held(|rs| -> Result<()> {
            let mut map = KeyRows::default();
            let mut held = crate::room::holding(0);
            if let Some(keys) = &keys {
                for i in 0..rs.count() {
                    let r = rs.row(i);
                    let more = match keys.values(&r, true) {
                        Some(Some(k)) => map.push(&k, i as u32),
                        Some(None) => 0,
                        None => match keys.right(&r)? {
                            Some(k) => map.push(&k, i as u32),
                            None => 0,
                        },
                    };
                    held.more(more);
                }
            }
            self.flow(left, before, keep_left, &mut |c, _| {
                for l in c {
                    let mut any = false;
                    let mut meet = |r: Vec<Value>, out: &mut Chunk| -> Result<()> {
                        let pair = pairs.with_held(&l, r, true);
                        if (pairs.holds)(&pair)? {
                            any = true;
                            out.push((pairs.finish)(pair)?)?;
                        }
                        Ok(())
                    };
                    match &keys {
                        Some(keys) => match keys.values(&l, false) {
                            Some(Some(k)) => {
                                for i in map.rows(&k) {
                                    meet(rs.row(i as usize), &mut out)?;
                                }
                            }
                            Some(None) => {}
                            None => {
                                if let Some(k) = keys.left(&l)? {
                                    for i in map.rows(&k) {
                                        meet(rs.row(i as usize), &mut out)?;
                                    }
                                }
                            }
                        },
                        None => {
                            for i in 0..rs.count() {
                                meet(rs.row(i), &mut out)?;
                            }
                        }
                    }
                    if !any && keeps_left {
                        out.push(pairs.left_alone(&l)?)?;
                    }
                }
                Ok(())
            })
        })?;
        out.finish()
    }

    /// A join one side of which a step makes as the join reads it, the right side where
    /// `right_drives`: the other side's rows placed first, the step's met with them as they come,
    /// each row's pairs handed on before its next is made; past the room, the other side read back
    /// for each of the step's rows.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn met_driven(
        &mut self,
        node: &Node,
        left: &Node,
        right: &Node,
        kind: Kind,
        on: Option<&Expr>,
        merged: &[Merged],
        held: Rows,
        right_drives: bool,
        before: Option<(usize, &[Value])>,
        preserved: bool,
        each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<()> {
        let frame = self.on_frame(node, left.width + right.width);
        let around = self.around();
        let none = pipeline::computed_none();
        let usings: Vec<(usize, usize)> = merged
            .iter()
            .map(|m| (m.left - node.at, m.right - node.at))
            .collect();
        let width = left.width + right.width;
        let reads = |e: &Expr, pair: &[Value]| -> Result<bool> {
            match around.is_empty() {
                true => Ok(pipeline::holds(e, pair, &frame, &none)? == Some(true)),
                false => {
                    let mut row = pair.to_vec();
                    row.extend_from_slice(around);
                    Ok(pipeline::holds(e, &row, &frame, &none)? == Some(true))
                }
            }
        };
        let keys = self.join_keys(left, right, on, &usings, &frame, around);
        let rest = keys.as_ref().map(|k| k.rest_of(on));
        let holds = |pair: &[Value]| -> Result<bool> {
            if let Some(rest) = &rest {
                for c in rest {
                    if !reads(c, pair)? {
                        return Ok(false);
                    }
                }
                return Ok(true);
            }
            for &(a, b) in &usings {
                if pipeline::equal(&pair[a], &pair[b])? != Some(true) {
                    return Ok(false);
                }
            }
            match on {
                Some(e) => reads(e, pair),
                None => Ok(true),
            }
        };
        let finish = |mut pair: Vec<Value>| -> Result<Vec<Value>> {
            pair.resize(node.width, Value::Null);
            Self::merge(node, node.at, &mut pair)?;
            Ok(pair)
        };
        let pairs = Pairs {
            holds: &holds,
            finish: &finish,
            lw: left.width,
            width,
        };
        let (driver, keeps_driver) = match right_drives {
            true => (right, kind == Kind::Right),
            false => (left, kind == Kind::Left),
        };
        let mut out = Chunk::new(each);
        // Past the room the other side's rows are read back for each of the step's rows, as 18.6's
        // nested loop reads its inner side again for each outer row.
        if !held.held_whole() {
            let met = |pair: &[Value]| -> Result<bool> {
                for &(a, b) in &usings {
                    if pipeline::equal(&pair[a], &pair[b])? != Some(true) {
                        return Ok(false);
                    }
                }
                match on {
                    Some(e) => reads(e, pair),
                    None => Ok(true),
                }
            };
            self.flow(driver, before, preserved, &mut |c, _| {
                for d in c {
                    let mut any = false;
                    held.each_chunk(&mut |hc| {
                        for h in hc {
                            let pair = pairs.with_held(&d, h, !right_drives);
                            if met(&pair)? {
                                any = true;
                                out.push((pairs.finish)(pair)?)?;
                            }
                        }
                        Ok(())
                    })?;
                    if !any && keeps_driver {
                        out.push(match right_drives {
                            true => pairs.right_alone(&d)?,
                            false => pairs.left_alone(&d)?,
                        })?;
                    }
                }
                out.flush()
            })?;
            return out.finish();
        }
        held.with_held(|hs| -> Result<()> {
            let mut map = KeyRows::default();
            let mut room = crate::room::holding(0);
            if let Some(keys) = &keys {
                for i in 0..hs.count() {
                    let r = hs.row(i);
                    let more = match keys.values(&r, !right_drives) {
                        Some(Some(k)) => map.push(&k, i as u32),
                        Some(None) => 0,
                        None => match keys.side(&r, !right_drives)? {
                            Some(k) => map.push(&k, i as u32),
                            None => 0,
                        },
                    };
                    room.more(more);
                }
            }
            self.flow(driver, before, preserved, &mut |c, _| {
                for d in c {
                    let mut any = false;
                    let mut meet = |h: Vec<Value>, out: &mut Chunk| -> Result<()> {
                        let pair = pairs.with_held(&d, h, !right_drives);
                        if (pairs.holds)(&pair)? {
                            any = true;
                            out.push((pairs.finish)(pair)?)?;
                        }
                        Ok(())
                    };
                    match &keys {
                        Some(keys) => match keys.values(&d, right_drives) {
                            Some(Some(k)) => {
                                for i in map.rows(&k) {
                                    meet(hs.row(i as usize), &mut out)?;
                                }
                            }
                            Some(None) => {}
                            None => {
                                if let Some(k) = keys.side(&d, right_drives)? {
                                    for i in map.rows(&k) {
                                        meet(hs.row(i as usize), &mut out)?;
                                    }
                                }
                            }
                        },
                        None => {
                            for i in 0..hs.count() {
                                meet(hs.row(i), &mut out)?;
                            }
                        }
                    }
                    if !any && keeps_driver {
                        out.push(match right_drives {
                            true => pairs.right_alone(&d)?,
                            false => pairs.left_alone(&d)?,
                        })?;
                    }
                }
                out.flush()
            })
        })?;
        out.finish()
    }

    /// Where a join's left side is a table met with its right side by the leading levels of the
    /// table's own order: each level a column the step reads, ascending, compared alike, met by a
    /// key of the join with a column of the right side of its own type; none where not its first.
    pub(super) fn lined(
        &self,
        node: &Node,
        left: &Node,
        right: &Node,
        on: Option<&Expr>,
        merged: &[Merged],
    ) -> Option<Lined> {
        let What::Table {
            table,
            sample: None,
            ..
        } = &left.what
        else {
            return None;
        };
        let catalog = self.reads.catalog();
        let t = &catalog.tables[*table];
        let o = t.orders.iter().find(|o| o.table_order)?;
        if o.predicate.is_some() {
            return None;
        }
        let columns = super::node_columns(t, left.width);
        let frame = self.on_frame(node, left.width + right.width);
        let usings: Vec<(usize, usize)> = merged
            .iter()
            .map(|m| (m.left - node.at, m.right - node.at))
            .collect();
        let keys = self.join_keys(left, right, on, &usings, &frame, self.around())?;
        // A USING's pair, where neither side is coerced to the merged type; any key of the ON.
        let of_own_type = |i: usize| i >= merged.len() || merged[i].coerced == (false, false);
        let mut lined = Lined {
            strand: o.name.clone(),
            left: Vec::new(),
            right: Vec::new(),
            pairs: Vec::new(),
        };
        for (li, level) in o.levels.iter().enumerate() {
            let crate::catalog::Level::Column(c) = level else {
                break;
            };
            if o.desc[li] || crate::catalog::is_system(*c) {
                break;
            }
            let col = &t.columns[*c];
            if !crate::read::along_orders::alike(col, col) {
                break;
            }
            let Some(p) = columns.iter().position(|x| x == c) else {
                break;
            };
            if !self.needed(left.at + p) {
                break;
            }
            let Some(&(a, b)) = keys
                .pairs
                .iter()
                .enumerate()
                .find(|&(i, &(a, b))| a == p && b != MADE && of_own_type(i))
                .map(|(_, pair)| pair)
            else {
                break;
            };
            lined.left.push(p);
            lined.right.push(b - left.width);
            lined.pairs.push((a, b));
        }
        (!lined.left.is_empty()).then_some(lined)
    }

    /// A join's left side, a table, read along its own order and met with its right side, placed,
    /// whose rows came in the order of that order's leading `levels` levels: a run of one key of the
    /// right side's rows held while the left side's rows of that key pass, the rows before it let
    /// go, each pair read by the join's other keys and the rest of its ON. Nothing of the left side
    /// is held past its block, nothing of the right past its run; the rows come in the table's
    /// order. An inner join or a LEFT JOIN.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn met_along(
        &mut self,
        node: &Node,
        left: &Node,
        right: &Node,
        kind: Kind,
        on: Option<&Expr>,
        merged: &[Merged],
        rrows: Rows,
        lined: &Lined,
        levels: usize,
        before: Option<(usize, &[Value])>,
        preserved: bool,
        each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<()> {
        let frame = self.on_frame(node, left.width + right.width);
        let around = self.around();
        let none = pipeline::computed_none();
        let usings: Vec<(usize, usize)> = merged
            .iter()
            .map(|m| (m.left - node.at, m.right - node.at))
            .collect();
        let width = left.width + right.width;
        let reads = |e: &Expr, pair: &[Value]| -> Result<bool> {
            match around.is_empty() {
                true => Ok(pipeline::holds(e, pair, &frame, &none)? == Some(true)),
                false => {
                    let mut row = pair.to_vec();
                    row.extend_from_slice(around);
                    Ok(pipeline::holds(e, &row, &frame, &none)? == Some(true))
                }
            }
        };
        let keys = self
            .join_keys(left, right, on, &usings, &frame, around)
            .ok_or_else(|| Error::new("a join met along an order has keys"))?;
        // A pair a run meets holds the keys of the levels it is met along; the join's other keys
        // are read as a hash reads them, then the rest of the ON.
        let along = &lined.pairs[..levels];
        let others: Vec<usize> = (0..keys.pairs.len())
            .filter(|&i| !along.contains(&keys.pairs[i]))
            .collect();
        let rest = keys.rest_of(on);
        let holds = |pair: &[Value]| -> Result<bool> {
            for &i in &others {
                let (x, y) = (keys.value(i, pair, false)?, keys.value(i, pair, true)?);
                if x.is_null() || y.is_null() || pipeline::key(&x) != pipeline::key(&y) {
                    return Ok(false);
                }
            }
            for c in &rest {
                if !reads(c, pair)? {
                    return Ok(false);
                }
            }
            Ok(true)
        };
        let finish = |mut pair: Vec<Value>| -> Result<Vec<Value>> {
            pair.resize(node.width, Value::Null);
            Self::merge(node, node.at, &mut pair)?;
            Ok(pair)
        };
        let pairs = Pairs {
            holds: &holds,
            finish: &finish,
            lw: left.width,
            width,
        };
        let keeps_left = kind == Kind::Left;
        let keep_left = matches!(kind, Kind::Inner | Kind::Left) && preserved;
        let (lat, rat) = (&lined.left[..levels], &lined.right[..levels]);
        // A row's key against a key held, level by level.
        let against = |row: &[Value], at: &[usize], key: &[Value]| -> Result<Ordering> {
            for (&p, k) in at.iter().zip(key) {
                match plain_cmp(&row[p], k) {
                    Some(Ordering::Equal) => {}
                    Some(o) => return Ok(o),
                    None => return Err(Error::new("a key met along an order is of another kind")),
                }
            }
            Ok(Ordering::Equal)
        };
        let mut right_rows = rrows.handed();
        let mut ahead: std::collections::VecDeque<Vec<Value>> = Default::default();
        let mut run: Vec<Vec<Value>> = Vec::new();
        let mut run_key: Option<Vec<Value>> = None;
        let mut held = crate::room::holding(0);
        let mut out = Chunk::new(each);
        let was = self.along.replace(super::Along {
            node: left,
            strand: lined.strand.clone(),
            at: lat.to_vec(),
            back: false,
        });
        let flowed = self.flow(left, before, keep_left, &mut |c, _| {
            for l in c {
                let mut any = false;
                if !lat.iter().any(|&p| l[p].is_null()) {
                    let same = match &run_key {
                        Some(k) => match against(&l, lat, k)? {
                            Ordering::Equal => true,
                            Ordering::Greater => false,
                            Ordering::Less => {
                                return Err(Error::new(
                                    "a table's rows came out of its order as a join met them",
                                ))
                            }
                        },
                        None => false,
                    };
                    if !same {
                        let key: Vec<Value> = lat.iter().map(|&p| l[p].clone()).collect();
                        run.clear();
                        held = crate::room::holding(0);
                        loop {
                            if ahead.is_empty() {
                                match right_rows.next_chunk()? {
                                    Some(rc) => ahead.extend(rc),
                                    None => break,
                                }
                            }
                            let r = ahead.front().expect("a row ahead");
                            match against(r, rat, &key)? {
                                Ordering::Less => {
                                    ahead.pop_front();
                                }
                                Ordering::Equal => {
                                    let r = ahead.pop_front().expect("a row ahead");
                                    held.more(crate::read::spill::row_width(&r));
                                    run.push(r);
                                }
                                Ordering::Greater => break,
                            }
                        }
                        run_key = Some(key);
                    }
                    for r in &run {
                        let pair = pairs.pair(&l, r);
                        if (pairs.holds)(&pair)? {
                            any = true;
                            out.push((pairs.finish)(pair)?)?;
                        }
                    }
                }
                // A row of the table that meets none, kept by a LEFT JOIN beside NULLs.
                if keeps_left && !any {
                    out.push(pairs.left_alone(&l)?)?;
                }
            }
            Ok(())
        });
        self.along = was;
        self.order = None;
        flowed?;
        drop(held);
        out.finish()
    }

    /// The key each conjunct of the ON comparing a column of each side by = gives, with the USING's;
    /// none where no conjunct is one, or one of them compares under a library's collation or across
    /// types whose keys differ.
    fn join_keys<'f>(
        &self,
        left: &Node,
        right: &Node,
        on: Option<&'f Expr>,
        usings: &[(usize, usize)],
        frame: &'f pipeline::Frame<'f>,
        around: &'f [Value],
    ) -> Option<JoinKeys<'f>> {
        let (lw, rw) = (left.width, right.width);
        // Whether a column is the left side's, and its place in the pair; a column of the query
        // around the step is neither side's. A key so named is read at its place, as a pair reads
        // it, from its side's own row.
        let side = |e: &Expr| -> Option<(bool, usize)> {
            let (q, n) = pipeline::column_of(e)?;
            let found = pipeline::naming(
                frame
                    .columns
                    .iter()
                    .map(|(q, n)| (q.as_deref(), n.as_str())),
                q.as_deref(),
                &n,
            );
            match found.as_slice() {
                [i] if *i < lw + rw => Some((*i < lw, *i)),
                _ => None,
            }
        };
        // A side's key: one of its columns, at its place; or an expression of its columns alone,
        // reading no subquery and calling nothing volatile, computed from its row.
        let of_side = |e: &'f Expr| -> Option<(bool, usize, Option<&'f Expr>)> {
            if let Some((left, i)) = side(e) {
                return Some((left, i, None));
            }
            let mut read = Vec::new();
            pipeline::columns_read(e, &mut read);
            let mut left = None;
            for (q, n) in &read {
                let found = pipeline::naming(
                    frame
                        .columns
                        .iter()
                        .map(|(q, n)| (q.as_deref(), n.as_str())),
                    q.as_deref(),
                    n,
                );
                let l = match found.as_slice() {
                    [i] if *i < lw + rw => *i < lw,
                    [_] => continue,
                    _ => return None,
                };
                if left.is_some_and(|was| was != l) {
                    return None;
                }
                left = Some(l);
            }
            let reads_query = sqlparser::ast::visit_expressions(e, |x| match x {
                Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } => {
                    std::ops::ControlFlow::Break(())
                }
                _ => std::ops::ControlFlow::Continue(()),
            })
            .is_break();
            if reads_query || crate::read::outputs::calls_volatile(e, frame.release) {
                return None;
            }
            left.map(|l| (l, MADE, Some(e)))
        };
        // Each pair: the left side's place, the right side's.
        let mut pairs: Vec<(usize, usize)> = usings.to_vec();
        let mut made: Vec<[Option<&'f Expr>; 2]> = vec![[None, None]; pairs.len()];
        let mut cs = Vec::new();
        if let Some(e) = on {
            conjuncts(e, &mut cs);
        }
        let mut taken = Vec::new();
        for c in cs {
            let Expr::BinaryOp {
                left: a,
                op: BinaryOperator::Eq,
                right: b,
            } = c
            else {
                continue;
            };
            let (ta, tb) = (
                self.types.get(&(&**a as *const Expr)),
                self.types.get(&(&**b as *const Expr)),
            );
            let same = match (ta, tb) {
                (Some(x), Some(y)) => x == y || (x.is_integer() && y.is_integer()),
                _ => false,
            };
            if !same || self.casings.compared_under_library(c) {
                continue;
            }
            match (of_side(a), of_side(b)) {
                (Some((true, i, x)), Some((false, j, y)))
                | (Some((false, j, y)), Some((true, i, x))) => {
                    pairs.push((i, j));
                    made.push([x, y]);
                }
                _ => continue,
            }
            taken.push(c as *const Expr);
        }
        if pairs.is_empty() {
            return None;
        }
        Some(JoinKeys {
            pairs,
            made,
            frame: Some(frame),
            lw,
            rw,
            around,
            taken,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_side_s_key_read_from_its_own_row_is_the_key_read_from_the_pair() {
        let around: Vec<Value> = Vec::new();
        let text = |s: &str| Value::Text(s.to_string().into());
        // A left side three wide and a right side four: its third column met with the right's
        // second, its first with the right's fourth.
        let keys = JoinKeys {
            pairs: vec![(2, 4), (0, 6)],
            made: Vec::new(),
            frame: None,
            lw: 3,
            rw: 4,
            around: &around,
            taken: Vec::new(),
        };
        let lefts = [
            vec![Value::Int(7), text("x"), text("k")],
            vec![Value::Int(8), Value::Null, text("")],
            vec![Value::Null, text("y"), text("k")],
            vec![Value::Int(9), text("z"), Value::Null],
        ];
        let rights = [
            vec![text("a"), text("k"), Value::Null, Value::Int(7)],
            vec![Value::Null, text(""), text("b"), Value::Int(8)],
            vec![text("a"), Value::Null, text("b"), Value::Int(7)],
        ];
        for l in &lefts {
            let mut pair = l.clone();
            pair.resize(7, Value::Null);
            assert_eq!(keys.at_places(l, false), Some(keys.key(&pair, false).unwrap()), "{l:?}");
        }
        for r in &rights {
            let mut pair = vec![Value::Null; 3];
            pair.extend(r.iter().cloned());
            assert_eq!(keys.at_places(r, true), Some(keys.key(&pair, true).unwrap()), "{r:?}");
        }
    }
}