//! A question ordered by its distance from a point, read along a strand on the plane: the strand's
//! blocks nearest first by the least distance from the point to each block's box, each read's pages
//! known before it is read, stopping once the rows asked for lie nearer than the next block's box. A
//! column the strand does not hold is read after, the table kept to the keys of the rows found. Where
//! the table's own read and its sort come to no more pages, the question is left to them.
//! A scan of such a question hands its rows out a frontier at a time, each set of rows as soon as the
//! walk has found them nearer than any block it has left, and is priced from the directory alone.

use super::answer::Answer;
use super::pipeline::{self, Casings, Relation, Stream, Value};
use super::question::Question;
use super::relations::{self, Keep, Kept};
use super::spill::{Back, Packed, Packer, Run, CHUNK};
use super::strands::{held_width, Led};
use super::walk::{Best, Want};
use super::{order_tag, spelled, Blocks, Consulted, Round, Snail};
use crate::catalog::{Catalog, Method, Table};
use crate::cut::PAGE;
use crate::geo::{Geo, GeoKind};
use crate::plane::Near;
use crate::room::Room;
use crate::{Error, Result};
use arrow::array::RecordBatch;
use sqlparser::ast::{
    Expr, GroupByExpr, Ident, OrderByKind, OrderBySort, Query, Select, SelectItem,
    SelectItemQualifiedWildcardKind, SetExpr, TableFactor, Value as SqlValue,
};
use std::collections::BTreeMap;
use std::rc::Rc;

/// What became of a question asked of the plane's distances.
pub(super) enum Nearest {
    /// It orders by no distance a strand can give, or names an order the walk does not read.
    Not,
    /// The table's own read and its sort are the fewer pages: the directory pages and those of them
    /// found held the pricing touched.
    Table(u64, u64),
    Answered(RecordBatch, Round),
}

/// What a question orders by: its table and the name its FROM gives it, the column of the plane, the
/// value it stands from, the distance as written, and whether its ORDER BY goes on past that.
struct Asked<'q> {
    table: usize,
    qualifier: String,
    column: usize,
    value: &'q Expr,
    distance: &'q Expr,
    more: bool,
}

/// What an item of an ORDER BY sorts by: an item of the select list, by its alias or its place,
/// once; the item's expression reads the FROM's columns, and a name in it is never the select
/// list's again.
fn sorted_by<'q>(e: &'q Expr, s: &'q Select) -> &'q Expr {
    let bare = |mut x: &'q Expr| {
        while let Expr::Nested(inner) = x {
            x = inner;
        }
        x
    };
    let e = bare(e);
    let item = match e {
        Expr::Identifier(i) => s.projection.iter().find_map(|p| match p {
            SelectItem::ExprWithAlias { expr, alias }
                if crate::catalog::ident(alias) == crate::catalog::ident(i) =>
            {
                Some(expr)
            }
            _ => None,
        }),
        Expr::Value(v) => match &v.value {
            SqlValue::Number(n, _) => n
                .parse::<usize>()
                .ok()
                .and_then(|k| s.projection.get(k.checked_sub(1)?))
                .and_then(|i| match i {
                    SelectItem::UnnamedExpr(x) | SelectItem::ExprWithAlias { expr: x, .. } => {
                        Some(x)
                    }
                    _ => None,
                }),
            _ => None,
        },
        _ => None,
    };
    item.map_or(e, bare)
}

/// Whether an expression comes to one value whatever the row: no column, and nothing a statement
/// draws.
fn fixed(e: &Expr) -> bool {
    match e {
        Expr::Value(_) | Expr::TypedString(_) => true,
        Expr::Nested(x) | Expr::Cast { expr: x, .. } | Expr::UnaryOp { expr: x, .. } => fixed(x),
        Expr::BinaryOp { left, right, .. } => fixed(left) && fixed(right),
        Expr::Function(f) if crate::catalog::object_name(&f.name).to_lowercase() == "point" => {
            pipeline::parts_of(e).into_iter().all(fixed)
        }
        _ => false,
    }
}

/// What a question asks of a distance: one SELECT on one table, ordered first by a column of the
/// plane's distance from a value, rising, its NULLs last. None for any other.
fn asked<'q>(catalog: &Catalog, q: &'q Query) -> Option<Asked<'q>> {
    let Some(OrderByKind::Expressions(os)) = q.order_by.as_ref().map(|o| &o.kind) else {
        return None;
    };
    let first = os.first()?;
    if q.with.is_some()
        || matches!(first.options.sort, Some(OrderBySort::Desc))
        || first.options.nulls_first == Some(true)
    {
        return None;
    }
    let SetExpr::Select(s) = q.body.as_ref() else {
        return None;
    };
    let [from] = s.from.as_slice() else {
        return None;
    };
    let plain = matches!(&s.group_by, GroupByExpr::Expressions(g, _) if g.is_empty());
    if !plain
        || !from.joins.is_empty()
        || super::pipeline::says_distinct(s)
        || s.having.is_some()
    {
        return None;
    }
    let TableFactor::Table {
        name,
        alias,
        args: None,
        ..
    } = &from.relation
    else {
        return None;
    };
    let n = crate::catalog::object_name(name);
    let table = catalog.table_place(&n)?;
    let qualifier = match alias {
        Some(a) => crate::catalog::ident(&a.name),
        None => n.rsplit('.').next().unwrap_or(&n).to_string(),
    };
    let distance = sorted_by(&first.expr, s);
    let Expr::BinaryOp { left, op, right } = distance else {
        return None;
    };
    if op.to_string() != "<->" {
        return None;
    }
    let t = &catalog.tables[table];
    let column_of = |e: &Expr| {
        let (by, name) = pipeline::column_of(e)?;
        if by.is_some_and(|b| b != qualifier) {
            return None;
        }
        t.columns.iter().position(|c| c.name == name)
    };
    let (column, value) = match (column_of(left), column_of(right)) {
        (Some(c), None) => (c, &**right),
        (None, Some(c)) => (c, &**left),
        _ => return None,
    };
    if !crate::plane::on_plane(t.columns[column].ty) || !fixed(value) {
        return None;
    }
    Some(Asked {
        table,
        qualifier,
        column,
        value,
        distance,
        more: os.len() > 1,
    })
}

/// The question with each star of its select list written as the table's columns; none where a star
/// says anything more, or names another relation.
fn stars_written(q: &Query, table: &Table, qualifier: &str) -> Option<Query> {
    let mut q = q.clone();
    let SetExpr::Select(s) = q.body.as_mut() else {
        return None;
    };
    let columns = || {
        let own = table.own_columns().len();
        relations::stored(table).filter(move |&c| c < own).map(|c| {
            SelectItem::UnnamedExpr(Expr::Identifier(Ident::with_quote(
                '"',
                table.columns[c].name.clone(),
            )))
        })
    };
    let mut out = Vec::with_capacity(s.projection.len());
    for item in s.projection.drain(..) {
        match item {
            SelectItem::Wildcard(o) if o.to_string().is_empty() => out.extend(columns()),
            SelectItem::QualifiedWildcard(SelectItemQualifiedWildcardKind::ObjectName(n), o)
                if o.to_string().is_empty()
                    && crate::catalog::object_name(&n) == qualifier =>
            {
                out.extend(columns());
            }
            SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(..) => return None,
            other => out.push(other),
        }
    }
    s.projection = out;
    Some(q)
}

/// A distance as it sorts; refused where the expression came to no distance.
fn near_of(v: &Value) -> Result<Near> {
    match v {
        Value::Null => Ok(Near::NULL),
        Value::Double(d) => Ok(Near::of(*d)),
        other => Err(Error::new(format!("a distance came to {other:?}"))),
    }
}

/// The bytes a walk holds a row at whose values take `row` bytes as the spill writes them: its
/// distance and place beside them, one string of bytes.
pub(super) fn ring_row_bytes(row: u64) -> u64 {
    (std::mem::size_of::<(Near, u64)>() + std::mem::size_of::<Packed>()) as u64 + row
}

/// The pages a walk of `rows` rows of `width` bytes writes past `room` and reads back: the farthest
/// half of what it holds written at a time, each row beside its distance.
pub(super) fn walk_spill_pages(rows: u64, room: u64, width: u64) -> u64 {
    let held = ring_row_bytes(width).max(1);
    let written = width + std::mem::size_of::<f64>() as u64;
    2 * (rows.saturating_sub(room / 2 / held) * written).div_ceil(PAGE as u64)
}

/// The rows a walk has read and not yet handed on, nearest first, in the round's room, each held as
/// one string of bytes: where they do not fit, the farthest of those held are written as a run in
/// their order, half of what it holds, and each run is read back a row at a time as the walk hands
/// its rows on, so that a row is written once and read back once. Past as many runs as the room
/// has two pages each for, those written are merged into one.
struct Frontier {
    room: Option<Rc<Room>>,
    rows: BTreeMap<(Near, u64), Packed>,
    packer: Packer,
    bytes: u64,
    runs: Vec<Written>,
    seq: u64,
    most: usize,
}

/// A run of rows the walk wrote, read back a row at a time: the next, its distance beside it.
struct Written {
    back: Back,
    next: Option<(Near, Vec<Value>)>,
}

impl Written {
    fn of(run: &Run) -> Result<Written> {
        run.seal()?;
        let mut w = Written {
            back: run.back(),
            next: None,
        };
        w.advance()?;
        Ok(w)
    }

    fn advance(&mut self) -> Result<()> {
        self.next = match self.back.next_row()? {
            Some(mut row) => {
                let at = near_of(&row.pop().expect("a row written keeps its distance"))?;
                Some((at, row))
            }
            None => None,
        };
        Ok(())
    }
}

impl Frontier {
    fn new() -> Frontier {
        Frontier {
            room: crate::room::current(),
            rows: BTreeMap::new(),
            packer: Packer::default(),
            bytes: 0,
            runs: Vec::new(),
            seq: 0,
            most: 0,
        }
    }

    /// A row more: held where the room has room for it, or while it holds less than a chunk; else the
    /// farthest half of those held written as a run first.
    fn push(&mut self, at: Near, row: Vec<Value>) -> Result<()> {
        let packed = self.packer.pack(&row);
        let bytes = ring_row_bytes(packed.len() as u64);
        self.seq += 1;
        if let Some(room) = self.room.clone() {
            loop {
                if room.hold(bytes) {
                    break;
                }
                if self.bytes + bytes <= CHUNK || self.rows.is_empty() {
                    room.hold_anyway(bytes);
                    break;
                }
                self.write_run(&room)?;
            }
        }
        self.bytes += bytes;
        self.rows.insert((at, self.seq), packed);
        self.most = self.most.max(self.rows.len());
        Ok(())
    }

    /// The farthest half of the rows held written as a run, nearest first, and their room let go;
    /// past as many runs as the room has two pages each for, the runs merged into one.
    fn write_run(&mut self, room: &Rc<Room>) -> Result<()> {
        let half = self.bytes / 2;
        let mut out = Vec::new();
        let mut freed = 0;
        while freed < half.max(1) {
            let Some(((at, _), p)) = self.rows.pop_last() else {
                break;
            };
            freed += ring_row_bytes(p.len() as u64);
            out.push((at, p));
        }
        self.bytes -= freed;
        room.let_go(freed);
        let run = Run::past();
        for (at, p) in out.into_iter().rev() {
            let mut row = self.packer.unpack(&p)?;
            row.push(at.distance().map_or(Value::Null, Value::Double));
            run.push(row)?;
        }
        room.hold_anyway(PAGE as u64);
        self.runs.push(Written::of(&run)?);
        let most = (room.sizes().bytes / (2 * PAGE as u64)).max(8) as usize;
        if self.runs.len() > most {
            self.merge_runs(room)?;
        }
        Ok(())
    }

    /// Every run written merged into one, each row of them written once more.
    fn merge_runs(&mut self, room: &Rc<Room>) -> Result<()> {
        let run = Run::past();
        while let Some(i) = self.nearest_run() {
            let w = &mut self.runs[i];
            let (at, mut row) = w.next.take().expect("a run's next row");
            w.advance()?;
            row.push(at.distance().map_or(Value::Null, Value::Double));
            run.push(row)?;
        }
        room.let_go(self.runs.len() as u64 * PAGE as u64);
        self.runs.clear();
        room.hold_anyway(PAGE as u64);
        self.runs.push(Written::of(&run)?);
        Ok(())
    }

    /// The run whose next row is nearest, where one has a row left.
    fn nearest_run(&self) -> Option<usize> {
        self.runs
            .iter()
            .enumerate()
            .filter_map(|(i, w)| w.next.as_ref().map(|(at, _)| (*at, i)))
            .min()
            .map(|(_, i)| i)
    }

    /// The rows that sort before `next`, or with it where no row of its distance need follow them,
    /// those held and those written in one order, and no more than `most` but those a row before
    /// them ties; with the distance of the last, `last` where it hands on none.
    fn release(
        &mut self,
        next: Near,
        strict: bool,
        most: Option<u64>,
        mut last: Option<Near>,
    ) -> Result<(Vec<Vec<Value>>, Option<Near>)> {
        let mut out = Vec::new();
        loop {
            let held = self.rows.first_key_value().map(|(k, _)| k.0);
            let run = self
                .nearest_run()
                .map(|i| (self.runs[i].next.as_ref().expect("a run's next row").0, i));
            let (at, from) = match (held, run) {
                (Some(h), Some((r, i))) if r < h => (r, Some(i)),
                (Some(h), _) => (h, None),
                (None, Some((r, i))) => (r, Some(i)),
                (None, None) => break,
            };
            let before = at < next || (!strict && at == next);
            if !before {
                break;
            }
            let enough = most.is_some_and(|m| out.len() as u64 >= m);
            if enough && !(strict && last == Some(at)) {
                break;
            }
            match from {
                Some(i) => {
                    let w = &mut self.runs[i];
                    let (_, row) = w.next.take().expect("a run's next row");
                    w.advance()?;
                    if w.next.is_none() {
                        self.runs.swap_remove(i);
                        if let Some(room) = &self.room {
                            room.let_go(PAGE as u64);
                        }
                    }
                    out.push(row);
                }
                None => {
                    let (_, row) = self.rows.pop_first().expect("a row is held");
                    let width = ring_row_bytes(row.len() as u64);
                    self.bytes -= width;
                    if let Some(room) = &self.room {
                        room.let_go(width);
                    }
                    out.push(self.packer.unpack(&row)?);
                }
            }
            last = Some(at);
        }
        Ok((out, last))
    }

    /// The nearest it holds or wrote.
    fn nearest(&self) -> Near {
        let held = self.rows.first_key_value().map_or(Near::PAST, |(k, _)| k.0);
        let run = self
            .nearest_run()
            .map_or(Near::PAST, |i| self.runs[i].next.as_ref().expect("a run's next row").0);
        held.min(run)
    }
}

impl Drop for Frontier {
    fn drop(&mut self) {
        if let Some(room) = &self.room {
            room.let_go(self.bytes + self.runs.len() as u64 * PAGE as u64);
        }
    }
}

/// What a walk read.
#[derive(Default)]
struct Walked {
    touched: u64,
    touched_held: u64,
    predicted: u64,
    column_predicted: u64,
    column_held: u64,
    column_read: u64,
    blocks: u64,
    rows_held: usize,
}

/// A question's own columns on the strand: the values of its rows at their places among the table's.
struct Columns<'a> {
    at: &'a [usize],
    width: usize,
}

impl Columns<'_> {
    fn row(&self, values: Vec<Value>) -> Vec<Value> {
        let mut row = vec![Value::Null; self.width];
        for (v, &p) in values.into_iter().zip(self.at) {
            row[p] = v;
        }
        row
    }
}

/// How a walk's rows are handed on: to the question's stream, or their keys kept for the table's read.
enum Hand<'a> {
    Stream(Vec<String>),
    Keys(&'a [usize], &'a mut Vec<Vec<Value>>),
}

impl Snail {
    /// A question asked of a distance, along the strand named or the one whose pages are fewest: its
    /// answer, or what leaves it to the rest of the read.
    pub(super) fn ask_nearest(
        &self,
        q: &Query,
        order: Option<&str>,
        params: &[Option<String>],
    ) -> Result<Nearest> {
        let Some(a) = asked(&self.catalog, q) else {
            return Ok(Nearest::Not);
        };
        // A table's whole row is the relations' reader's to make.
        if pipeline::reads_whole_rows(&self.catalog, q) {
            return Ok(Nearest::Not);
        }
        let table = &self.catalog.tables[a.table];
        let Some(q) = stars_written(q, table, &a.qualifier) else {
            return Ok(Nearest::Not);
        };
        let q = &pipeline::windows::written(&spelled::between_written(&q))?;
        let Some(a) = asked(&self.catalog, q) else {
            return Ok(Nearest::Not);
        };
        let Some(own) = table.orders.iter().position(|o| o.table_order) else {
            return Ok(Nearest::Not);
        };
        let SetExpr::Select(s) = q.body.as_ref() else {
            return Ok(Nearest::Not);
        };
        let stored: Vec<usize> = relations::stored(table).collect();
        let names: Vec<String> = stored
            .iter()
            .map(|&c| table.columns[c].name.clone())
            .collect();
        let Ok(mut stream) = self.near_stream(q, table, params) else {
            return Ok(Nearest::Not);
        };
        if !stream.one_row_each() {
            return Ok(Nearest::Not);
        }
        let kind = match table.columns[a.column].ty {
            crate::catalog::ColumnType::Geometric(k) => k,
            _ => return Ok(Nearest::Not),
        };
        let is_strand = |o: usize| {
            let order = &table.orders[o];
            matches!(order.method, Method::Gist | Method::Spgist)
                && crate::spans::columns(table, order).contains(&a.column)
        };
        match order {
            Some(n) if table.orders[own].name == n && !is_strand(own) => {
                return Ok(Nearest::Table(0, 0))
            }
            Some(n) if !table.orders.iter().any(|o| o.name == n) => return Ok(Nearest::Not),
            _ => {}
        }
        let point = match stream.constant(a.value) {
            Ok(Value::Geometric(Geo::Point(p))) => p,
            Ok(Value::Text(t)) if kind == GeoKind::Point => match crate::geo::geo_in(kind, &t) {
                Ok(Geo::Point(p)) => p,
                _ => return Ok(Nearest::Not),
            },
            _ => return Ok(Nearest::Not),
        };
        let Ok((reached, ties)) = stream.rows_reached() else {
            return Ok(Nearest::Not);
        };
        if !point.x.is_finite() || !point.y.is_finite() {
            return Ok(Nearest::Not);
        }
        let strict = a.more || ties;
        let named = |o: usize| order.is_none_or(|n| table.orders[o].name == n);

        // What the question can mean of the table, on the conditions the question path reads.
        let (before, held_before) = (self.touched(), self.pages_held());
        let words = relations::Named::of(&q.to_string());
        let wanted: Vec<usize> = stored
            .iter()
            .copied()
            .filter(|&c| words.names(Some(&a.qualifier), &table.columns[c].name))
            .collect();
        let mut conds = Vec::new();
        if let Some(w) = &s.selection {
            relations::conjuncts(w, &mut conds);
        }
        conds.retain(|c| !c.to_string().contains('$'));
        let from = format!(
            "{} {}",
            relations::quote_name(&table.name),
            relations::quote(&a.qualifier)
        );
        let select = |cs: &[usize]| {
            cs.iter()
                .map(|&c| {
                    format!(
                        "{}.{}",
                        relations::quote(&a.qualifier),
                        relations::quote(&table.columns[c].name)
                    )
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        let Ok(asked_wanted) = relations::parsed(&self.catalog, &select(&wanted), &from, &conds)
        else {
            return Ok(Nearest::Not);
        };
        let strands_of = |want: &Want| -> Result<Vec<usize>> {
            Ok(self
                .serving(want)?
                .into_iter()
                .filter(|&o| is_strand(o) && named(o))
                .collect())
        };
        let (want, _) = self.want_of(&asked_wanted);
        let mut strands = strands_of(&want)?;

        // A column the strand does not hold: its keys found along it, for what the conditions read
        // and the distance, the table then read kept to them.
        let keys_at: Vec<usize> = {
            let mut levels = Vec::new();
            for l in &table.orders[own].levels {
                if !levels.contains(&l.column()) {
                    levels.push(l.column());
                }
            }
            levels
        };
        let mut walked_columns = wanted.clone();
        let keyed = strands.is_empty();
        let along: Question;
        let walked_q = if keyed {
            let conditions = s
                .selection
                .as_ref()
                .map_or(relations::Named::of(""), |w| relations::Named::of(&w.to_string()));
            walked_columns = stored
                .iter()
                .copied()
                .filter(|&c| {
                    c == a.column
                        || keys_at.contains(&c)
                        || conditions.names(Some(&a.qualifier), &table.columns[c].name)
                })
                .collect();
            let Ok(q) = relations::parsed(&self.catalog, &select(&walked_columns), &from, &conds)
            else {
                return Ok(Nearest::Not);
            };
            along = q;
            &along
        } else {
            &asked_wanted
        };
        let (want, columns) = self.want_of(walked_q);
        if keyed {
            strands = strands_of(&want)?;
        }
        // No strand to read along, or with no LIMIT every row's key, which is the table's own read.
        if strands.is_empty() || (keyed && reached.is_none()) {
            return Ok(match order {
                Some(_) => Nearest::Not,
                None => Nearest::Table(self.touched() - before, self.pages_held() - held_before),
            });
        }
        let mut best: Option<(usize, Best)> = None;
        for o in strands {
            let b = self.best_first(o, &want, a.column, point)?;
            if best
                .as_ref()
                .is_none_or(|(_, x)| b.walk().top.1 < x.walk().top.1)
            {
                best = Some((o, b));
            }
        }
        let (oi, mut best) = best.expect("a strand serves");
        let table_rows = best.walk().table_rows;
        let need = reached.filter(|&n| n < table_rows);
        let tag = order_tag(a.table, oi);
        let fewest = match need {
            Some(n) => self.best_fewest(&mut best, &want, n)?,
            None => 0,
        };

        // Priced against the table's own read, every column it stores, and its sort.
        let mut consulted = Vec::new();
        if order.is_none() && !table.orders[oi].table_order {
            let every = relations::parsed(&self.catalog, &select(&stored), &from, &[])?;
            let all = Want {
                table,
                side: &every.sides[0],
                columns: stored.clone(),
                countable: None,
                keys: None,
            };
            let whole = self.start(own, &all)?;
            let held = self.reader.held_under(order_tag(a.table, own));
            let whole_file = whole.top.1.saturating_sub(held);
            let width: u64 = stored
                .iter()
                .map(|&c| held_width(table.columns[c].ty))
                .sum();
            // What the sort and the walk write past the room, each written and read back.
            let room = self.reader.room().sizes().bytes;
            let past = |rows: u64, held: u64| {
                2 * (rows.saturating_sub(room / held.max(1)) * width).div_ceil(PAGE as u64)
            };
            let sort = past(whole.table_rows, pipeline::sort_held_bytes(width, width));
            let walk = walk_spill_pages(
                need.unwrap_or(whole.table_rows).min(whole.table_rows),
                room,
                width,
            );
            let held = self.reader.held_under(tag);
            let along = match need {
                Some(n) => {
                    let read = fewest.saturating_sub(held);
                    match keyed {
                        true => {
                            let leaves: usize = wanted
                                .iter()
                                .map(|&c| table.orders[own].slots(table, c).map_or(0, |s| s.len()))
                                .sum();
                            read + whole.top.1.min(n.saturating_mul(leaves as u64))
                        }
                        false => read,
                    }
                }
                None if want.side.is_whole() => best.walk().top.1.saturating_sub(held),
                None => {
                    let part = self.part(&want, Some(&table.orders[oi].name))?;
                    part.plan.column_pages - part.plan.held
                }
            };
            consulted.push(Consulted {
                order: table.orders[own].name.clone(),
                directory_pages: whole.directory_pages,
                low: whole.top.0,
                high: whole.top.1,
                exact: None,
                held: 0,
            });
            if along + walk >= whole_file + sort {
                return Ok(Nearest::Table(
                    self.touched() - before,
                    self.pages_held() - held_before,
                ));
            }
        }

        // Rows that come nearest first sort with nothing more where the distance is all it orders by.
        if !a.more && !keyed {
            stream.along(Led::Ordered);
        }
        self.mark_read(a.table, best.mark_whole())?;
        let (walk_rows, walk_taken) = (self.walked.get(), self.taken.get());
        let on_strand = Columns {
            at: &walked_columns
                .iter()
                .map(|c| stored.iter().position(|x| x == c).expect("a stored column"))
                .collect::<Vec<_>>(),
            width: stored.len(),
        };
        let key_places: Vec<usize> = keys_at
            .iter()
            .filter_map(|c| stored.iter().position(|x| x == c))
            .collect();
        let mut keys: Vec<Vec<Value>> = Vec::new();
        let hand = match keyed {
            true => Hand::Keys(&key_places, &mut keys),
            false => Hand::Stream(names.clone()),
        };
        let mut read = Walked {
            touched: self.touched() - before,
            touched_held: self.pages_held() - held_before,
            ..Default::default()
        };
        read.predicted = read.touched;
        self.read_nearest(
            &mut best,
            &want,
            &columns,
            &on_strand,
            walked_q,
            a.distance,
            &mut stream,
            need,
            strict,
            hand,
            &mut read,
        )?;
        let w = best.walk();
        let mut round = Round {
            order: table.orders[oi].name.clone(),
            served: vec![table.orders[oi].name.clone()],
            consulted,
            directory_pages: read.touched,
            directory_pages_held: read.touched_held,
            directory_pages_predicted: read.predicted,
            column_pages_top_low: w.top.0,
            column_pages_top_high: w.top.1,
            column_pages_low: if want.side.is_whole() { fewest } else { 0 },
            column_pages_high: w.top.1,
            column_pages_predicted: read.column_predicted,
            column_pages_held: read.column_held,
            column_pages_read: read.column_read,
            entries: w.statuses.0 + w.statuses.1 + w.statuses.2,
            entries_none: w.statuses.0,
            entries_may: w.statuses.1,
            entries_must: w.statuses.2,
            blocks_read: read.blocks,
            rows_held: read.rows_held as u64,
            rows_walked: self.walked.get() - walk_rows,
            rows_taken: self.taken.get() - walk_taken,
            ..Default::default()
        };
        round.consulted.push(Consulted {
            order: table.orders[oi].name.clone(),
            directory_pages: w.directory_pages,
            low: round.column_pages_low,
            high: w.top.1,
            exact: Some(read.column_predicted),
            held: read.column_held,
        });
        drop(best);
        if keyed && !keys.is_empty() {
            let keep = Keep::of_values(key_places.clone(), std::mem::take(&mut keys));
            let kept = Kept::of(&keep, 0, table);
            let most = std::cell::Cell::new(None);
            let on_table = Columns {
                at: &wanted
                    .iter()
                    .map(|c| stored.iter().position(|x| x == c).expect("a stored column"))
                    .collect::<Vec<_>>(),
                width: stored.len(),
            };
            let walk = round.clone();
            let r = self.read_blocks(
                &asked_wanted,
                None,
                kept.set.as_ref(),
                &most,
                None,
                &mut |rows| {
                    let rows: Vec<Vec<Value>> = rows
                        .into_iter()
                        .map(|r| on_table.row(r))
                        .filter(|row| kept.admits(row))
                        .collect();
                    stream.feed(Relation {
                        names: names.clone(),
                        rows,
                        order: None,
                    })
                },
            )?;
            let name = r.order.clone();
            round.add_table(&r, &name);
            round.rows_walked += r.rows_walked;
            round.rows_taken += r.rows_taken;
            round.reads = vec![walk, r];
        }
        round.rows_held = round.rows_held.max(stream.most_held() as u64);
        let out = stream.finish()?;
        let batch = pipeline::batch_of(&out)?;
        round.rows = batch.num_rows() as u64;
        Ok(Nearest::Answered(batch, round))
    }

    /// A strand's blocks nearest first: each entry's directory page, or each block's rows once its
    /// pages are known, while the rows asked for may yet lie nearer than the next entry's box.
    #[allow(clippy::too_many_arguments)]
    fn read_nearest(
        &self,
        best: &mut Best,
        want: &Want,
        columns: &[(usize, bool)],
        on_strand: &Columns,
        q: &Question,
        distance: &Expr,
        stream: &mut Stream,
        need: Option<u64>,
        strict: bool,
        mut hand: Hand,
        read: &mut Walked,
    ) -> Result<()> {
        if need == Some(0) {
            return Ok(());
        }
        let mut frontier = Frontier::new();
        let (mut handed, mut last, mut unsorted) = (0u64, None::<Near>, false);
        loop {
            let next = best.next().unwrap_or(Near::PAST);
            let most = need.map(|n| n.saturating_sub(handed));
            let (rows, at) = frontier.release(next, strict, most, last)?;
            last = at;
            if !rows.is_empty() {
                handed += rows.len() as u64;
                unsorted = true;
                match &mut hand {
                    Hand::Stream(names) => stream.feed(Relation {
                        names: names.clone(),
                        rows,
                        order: None,
                    })?,
                    Hand::Keys(at, keys) => keys.extend(rows.into_iter().map(|row| {
                        at.iter().map(|&p| row[p].clone()).collect::<Vec<Value>>()
                    })),
                }
            }
            let ended = last.is_none_or(|g| frontier.nearest().min(next) > g);
            if ended && unsorted {
                stream.sort_so_far()?;
                unsorted = false;
            }
            if need.is_some_and(|n| handed >= n) && (ended || !strict) {
                break;
            }
            if best.next().is_some() {
                let step = Step {
                    want,
                    columns,
                    on_strand,
                    q,
                    distance,
                };
                self.near_step(best, &step, stream, &mut frontier, read)?;
                continue;
            }
            break;
        }
        read.rows_held = frontier.most;
        Ok(())
    }

    /// The stream a question on one table of the plane reads its rows through, on the table's
    /// stored columns.
    fn near_stream<'q>(
        &self,
        q: &'q Query,
        table: &Table,
        params: &[Option<String>],
    ) -> Result<Stream<'q>> {
        let stored: Vec<usize> = relations::stored(table).collect();
        let names: Vec<String> = stored
            .iter()
            .map(|&c| table.columns[c].name.clone())
            .collect();
        let types = stored.iter().map(|&c| Some(table.columns[c].ty)).collect();
        let primary: Vec<String> = table
            .orders
            .iter()
            .find(|o| o.constraint.as_ref().is_some_and(|k| k.primary))
            .map(|o| {
                o.levels
                    .iter()
                    .map(|l| table.columns[l.column()].name.clone())
                    .collect()
            })
            .unwrap_or_default();
        let casings = Casings::of_table(table, &self.catalog.collations);
        Stream::new(
            q,
            &table.name,
            names,
            types,
            None,
            &primary,
            &super::relations::leading_columns(table),
            params,
            table.release,
            casings,
            None,
        )
    }

    /// The walk's next step: the directory page under the nearest entry, read; or the nearest block
    /// read, its pages known first, each of its rows the question's WHERE keeps put in the frontier
    /// at its distance.
    fn near_step(
        &self,
        best: &mut Best,
        step: &Step,
        stream: &Stream,
        frontier: &mut Frontier,
        read: &mut Walked,
    ) -> Result<()> {
        let (want, table, q) = (step.want, step.want.table, step.q);
        let (touched, held) = (self.touched(), self.pages_held());
        let plan = self.best_step(best, want)?;
        read.touched += self.touched() - touched;
        read.touched_held += self.pages_held() - held;
        read.predicted += self.touched() - touched;
        let Some(plan) = plan else {
            return Ok(());
        };
        read.predicted += plan.map_pages;
        read.column_predicted += plan.column_pages;
        read.blocks += plan.blocks_read();
        self.keep_held(&plan, want)?;
        let pages = self.reader.pages_read();
        let mut blocks = Blocks {
            table,
            q,
            answer: Answer::new(&q.select).typed(&[table]),
            most: None,
            stop: None,
            backward: None,
            feed: |batch: RecordBatch| {
                let rows = pipeline::relation_of(&batch)?
                    .rows
                    .into_iter()
                    .map(|r| step.on_strand.row(r))
                    .collect();
                for (d, row) in stream.kept_with(rows, step.distance)? {
                    frontier.push(near_of(&d)?, row)?;
                }
                Ok(())
            },
        };
        let done = self.scan_blocks(&plan, want, step.columns, &mut blocks, 0..1);
        self.reader.read_done();
        drop(blocks);
        done?;
        let maps = plan.maps_read();
        read.touched += maps.touched;
        read.touched_held += maps.held;
        read.column_read += self.reader.pages_read() - pages - maps.file;
        read.column_held += plan.held_read();
        best.read(plan);
        Ok(())
    }

    /// What a question ordered by a distance alone reads along a strand holding every column it
    /// reads; none for any other question, or one no such strand holds. A point past the finite, or
    /// none, is walked from the origin where `any` says, and is none else.
    fn on_strand(&self, sql: &str, order: Option<&str>, any: bool) -> Result<Option<OnStrand>> {
        let sql = &*spelled::scanned(sql, self.catalog.release)?;
        let sql = &*spelled::spelled(sql)?;
        let parsed = super::image::parse_sql(sql)?;
        let [sqlparser::ast::Statement::Query(q)] = parsed.as_slice() else {
            return Ok(None);
        };
        let Some(a) = asked(&self.catalog, q) else {
            return Ok(None);
        };
        if a.more || pipeline::reads_whole_rows(&self.catalog, q) {
            return Ok(None);
        }
        let table = &self.catalog.tables[a.table];
        let Some(q) = stars_written(q, table, &a.qualifier) else {
            return Ok(None);
        };
        let q = pipeline::windows::written(&spelled::between_written(&q))?;
        let Some(a) = asked(&self.catalog, &q) else {
            return Ok(None);
        };
        let (at, column, qualifier) = (a.table, a.column, a.qualifier.clone());
        let distance = a.distance.clone();
        let SetExpr::Select(s) = q.body.as_ref() else {
            return Ok(None);
        };
        let Ok(stream) = self.near_stream(&q, table, &[]) else {
            return Ok(None);
        };
        if !stream.one_row_each() {
            return Ok(None);
        }
        let kind = match table.columns[column].ty {
            crate::catalog::ColumnType::Geometric(k) => k,
            _ => return Ok(None),
        };
        let origin = crate::geo::Point { x: 0.0, y: 0.0 };
        let point = match stream.constant(a.value) {
            Ok(Value::Geometric(Geo::Point(p))) => Some(p),
            Ok(Value::Text(t)) if kind == GeoKind::Point => match crate::geo::geo_in(kind, &t) {
                Ok(Geo::Point(p)) => Some(p),
                _ => return Ok(None),
            },
            Ok(Value::Null) => None,
            _ => return Ok(None),
        };
        let Ok((reached, strict)) = stream.rows_reached() else {
            return Ok(None);
        };
        let point = point.filter(|p| p.x.is_finite() && p.y.is_finite());
        if point.is_none() && !any {
            return Ok(None);
        }
        let stored: Vec<usize> = relations::stored(table).collect();
        let words = relations::Named::of(&q.to_string());
        let wanted: Vec<usize> = stored
            .iter()
            .copied()
            .filter(|&c| words.names(Some(&qualifier), &table.columns[c].name))
            .collect();
        // The select list: each item a column of the table.
        let mut out = Vec::with_capacity(s.projection.len());
        for item in &s.projection {
            let (SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. }) = item
            else {
                return Ok(None);
            };
            let Some((by, name)) = pipeline::column_of(e) else {
                return Ok(None);
            };
            let place = stored.iter().position(|&c| table.columns[c].name == name);
            match place {
                Some(p) if by.is_none_or(|b| b == qualifier) => out.push(p),
                _ => return Ok(None),
            }
        }
        let mut conds = Vec::new();
        if let Some(w) = &s.selection {
            relations::conjuncts(w, &mut conds);
        }
        conds.retain(|c| !c.to_string().contains('$'));
        let from = format!(
            "{} {}",
            relations::quote_name(&table.name),
            relations::quote(&qualifier)
        );
        let select = wanted
            .iter()
            .map(|&c| {
                format!(
                    "{}.{}",
                    relations::quote(&qualifier),
                    relations::quote(&table.columns[c].name)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let Ok(walked) = relations::parsed(&self.catalog, &select, &from, &conds) else {
            return Ok(None);
        };
        let (want, _) = self.want_of(&walked);
        let strands: Vec<usize> = self
            .serving(&want)?
            .into_iter()
            .filter(|&o| {
                let strand = &table.orders[o];
                matches!(strand.method, Method::Gist | Method::Spgist)
                    && crate::spans::columns(table, strand).contains(&column)
                    && order.is_none_or(|n| strand.name == n)
            })
            .collect();
        drop(want);
        drop(stream);
        if strands.is_empty() {
            return Ok(None);
        }
        Ok(Some(OnStrand {
            q,
            table: at,
            column,
            distance,
            point: point.unwrap_or(origin),
            reached,
            strict,
            stored,
            wanted,
            out,
            walked,
            strands,
        }))
    }

    /// Of the strands that hold what a question reads, the one whose most pages are fewest, walked
    /// nearest first from its point, begun at its top.
    fn nearest_strand(&self, a: &OnStrand, want: &Want) -> Result<(usize, Best)> {
        let mut best: Option<(usize, Best)> = None;
        for &o in &a.strands {
            let b = self.best_first(o, want, a.column, a.point)?;
            if best
                .as_ref()
                .is_none_or(|(_, x)| b.walk().top.1 < x.walk().top.1)
            {
                best = Some((o, b));
            }
        }
        Ok(best.expect("a strand serves"))
    }

    /// A question on one table ordered by its distance from a point alone, priced along the strand
    /// named, or the one whose most pages are fewest, from its directory alone: none where no strand
    /// holds every column it reads, or it is ordered by more.
    pub fn price_distance(&self, sql: &str, order: Option<&str>) -> Result<Option<DistancePrice>> {
        let before = self.touched();
        let Some(a) = self.on_strand(sql, order, false)? else {
            return Ok(None);
        };
        let (want, _) = self.want_of(&a.walked);
        let (oi, mut best) = self.nearest_strand(&a, &want)?;
        let first = self.best_fewest(&mut best, &want, 1)?;
        let rows = best.walk().table_rows;
        let limited = match a.reached.filter(|&n| n < rows) {
            Some(n) => Some(self.best_fewest(&mut best, &want, n)?),
            None => None,
        };
        drop(best);
        let name = &want.table.orders[oi].name;
        let whole = self.part(&want, Some(name))?;
        Ok(Some(DistancePrice {
            order: name.clone(),
            directory_pages: self.touched() - before,
            first_pages: first,
            limited_pages: limited,
            column_pages: whole.plan.column_pages,
            map_pages: whole.plan.map_pages,
        }))
    }

    /// Begins a round on one table ordered by its distance from a point alone, along the strand
    /// named or the one whose most pages are fewest, on the root the snail last read, its rows
    /// handed out nearest first by `next_nearest`: none where no strand holds every column it reads,
    /// or it is ordered by more; from a point past the finite, or none, as from the origin.
    pub fn scan_distance(&self, sql: &str, order: Option<&str>) -> Result<Option<DistanceScan>> {
        let (before, held_before) = (self.touched(), self.pages_held());
        let Some(a) = self.on_strand(sql, order, true)? else {
            return Ok(None);
        };
        let (want, columns) = self.want_of(&a.walked);
        let (oi, mut best) = self.nearest_strand(&a, &want)?;
        let order = want.table.orders[oi].name.clone();
        let rows = best.walk().table_rows;
        self.mark_read(a.table, best.mark_whole())?;
        drop(want);
        let touched = self.touched() - before;
        let read = Walked {
            touched,
            touched_held: self.pages_held() - held_before,
            predicted: touched,
            ..Default::default()
        };
        Ok(Some(DistanceScan {
            need: a.reached.filter(|&n| n < rows),
            along: a,
            order,
            best,
            columns,
            frontier: Frontier::new(),
            handed: 0,
            last: None,
            read,
            rows_walked: 0,
            rows_taken: 0,
            turn: self.root.turn,
            done: false,
        }))
    }

    /// The next rows of a round `scan_distance` began, nearest first: those the walk has found nearer
    /// than any block it has left, as soon as there are any; none once it has handed out every row,
    /// or those its LIMIT reaches.
    pub fn next_nearest(&self, scan: &mut DistanceScan) -> Result<Option<RecordBatch>> {
        if scan.done {
            return Ok(None);
        }
        if scan.turn != self.root.turn {
            return Err(Error::new("a scan goes on only on the root it began on"));
        }
        let table = &self.catalog.tables[scan.along.table];
        let stream = self.near_stream(&scan.along.q, table, &[])?;
        let (want, _) = self.want_of(&scan.along.walked);
        let places: Vec<usize> = scan
            .along
            .wanted
            .iter()
            .map(|c| scan.along.stored.iter().position(|x| x == c).expect("a stored column"))
            .collect();
        let on_strand = Columns {
            at: &places,
            width: scan.along.stored.len(),
        };
        let step = Step {
            want: &want,
            columns: &scan.columns,
            on_strand: &on_strand,
            q: &scan.along.walked,
            distance: &scan.along.distance,
        };
        let (walked, taken) = (self.walked.get(), self.taken.get());
        let strict = scan.along.strict;
        let rows = loop {
            let next = scan.best.next().unwrap_or(Near::PAST);
            let most = scan.need.map(|n| n.saturating_sub(scan.handed));
            let (rows, at) = scan.frontier.release(next, strict, most, scan.last)?;
            scan.last = at;
            if !rows.is_empty() {
                break Some(rows);
            }
            let ended = scan
                .last
                .is_none_or(|g| scan.frontier.nearest().min(next) > g);
            if scan.need.is_some_and(|n| scan.handed >= n) && (ended || !strict) {
                break None;
            }
            if scan.best.next().is_some() {
                self.near_step(&mut scan.best, &step, &stream, &mut scan.frontier, &mut scan.read)?;
                continue;
            }
            break None;
        };
        scan.rows_walked += self.walked.get() - walked;
        scan.rows_taken += self.taken.get() - taken;
        scan.read.rows_held = scan.frontier.most;
        let Some(rows) = rows else {
            scan.done = true;
            return Ok(None);
        };
        scan.handed += rows.len() as u64;
        let a = &scan.along;
        let names = a
            .out
            .iter()
            .map(|&p| table.columns[a.stored[p]].name.clone())
            .collect();
        let rows = rows
            .into_iter()
            .map(|row| a.out.iter().map(|&p| row[p].clone()).collect())
            .collect();
        pipeline::batch_of(&Relation {
            names,
            rows,
            order: None,
        })
        .map(Some)
    }
}

/// What a step of the walk reads by: the question the strand is walked by and its columns, where
/// each lies among the table's, and the distance.
struct Step<'s> {
    want: &'s Want<'s>,
    columns: &'s [(usize, bool)],
    on_strand: &'s Columns<'s>,
    q: &'s Question,
    distance: &'s Expr,
}

/// What a question ordered by a distance alone reads along a strand holding every column it reads:
/// the question as the walk reads it, its table, the column of the plane and the distance, the point
/// it stands from, the rows its LIMIT and OFFSET reach and whether it keeps the ties of its last, the
/// table's stored columns, those the question names and the select list's places among them, the
/// question the strand is walked by, and the strands that hold it.
struct OnStrand {
    q: Query,
    table: usize,
    column: usize,
    distance: Expr,
    point: crate::geo::Point,
    reached: Option<u64>,
    strict: bool,
    stored: Vec<usize>,
    wanted: Vec<usize>,
    out: Vec<usize>,
    walked: Question,
    strands: Vec<usize>,
}

/// A question ordered by its distance from a point alone, priced along a strand from its directory,
/// no column page read: the strand; the directory pages the pricing read; the column pages of the
/// nearest block holding a row, and of the nearest blocks holding the rows its LIMIT and OFFSET reach,
/// where it has one; and the column pages of the strand read whole by its conditions, with the
/// directory pages of their blocks' page maps.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct DistancePrice {
    pub order: String,
    pub directory_pages: u64,
    pub first_pages: u64,
    pub limited_pages: Option<u64>,
    pub column_pages: u64,
    pub map_pages: u64,
}

/// A round along a strand on the plane, its rows handed out nearest first a frontier at a time:
/// `Snail::scan_distance` begins it, `Snail::next_nearest` hands out each set of rows the walk has
/// found nearer than any block it has left, and `round` says what it has read so far.
pub struct DistanceScan {
    along: OnStrand,
    order: String,
    need: Option<u64>,
    best: Best,
    columns: Vec<(usize, bool)>,
    frontier: Frontier,
    handed: u64,
    last: Option<Near>,
    read: Walked,
    rows_walked: u64,
    rows_taken: u64,
    turn: u64,
    done: bool,
}

impl DistanceScan {
    /// What the round has read so far, and the rows it has handed out.
    pub fn round(&self) -> Round {
        let w = self.best.walk();
        let read = &self.read;
        Round {
            order: self.order.clone(),
            served: vec![self.order.clone()],
            consulted: vec![Consulted {
                order: self.order.clone(),
                directory_pages: w.directory_pages,
                low: 0,
                high: w.top.1,
                exact: Some(read.column_predicted),
                held: read.column_held,
            }],
            directory_pages: read.touched,
            directory_pages_held: read.touched_held,
            directory_pages_predicted: read.predicted,
            column_pages_top_low: w.top.0,
            column_pages_top_high: w.top.1,
            column_pages_high: w.top.1,
            column_pages_predicted: read.column_predicted,
            column_pages_held: read.column_held,
            column_pages_read: read.column_read,
            entries: w.statuses.0 + w.statuses.1 + w.statuses.2,
            entries_none: w.statuses.0,
            entries_may: w.statuses.1,
            entries_must: w.statuses.2,
            blocks_read: read.blocks,
            rows: self.handed,
            rows_held: read.rows_held as u64,
            rows_walked: self.rows_walked,
            rows_taken: self.rows_taken,
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expr(text: &str) -> Expr {
        sqlparser::parser::Parser::new(&sqlparser::dialect::PostgreSqlDialect {})
            .try_with_sql(text)
            .unwrap()
            .parse_expr()
            .unwrap()
    }

    #[test]
    fn a_value_is_fixed_where_it_reads_no_column_and_nothing_a_statement_draws() {
        for text in [
            "point '(1,2)'",
            "'(1,2)'::point",
            "(point '(1,2)')",
            "point(1, 2)",
            "point(1 + 1, -2)",
            "$1",
        ] {
            assert!(fixed(&expr(text)), "{text}");
        }
        for text in ["v", "t.v", "point(id, 0)", "point(random(), 0)", "clock_timestamp()"] {
            assert!(!fixed(&expr(text)), "{text}");
        }
    }
}
