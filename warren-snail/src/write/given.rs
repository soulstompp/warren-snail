//! Where a table's rows come from as it is written, a chunk at a time: rows held whole, a table's
//! Parquet files read a batch at a time, or an index's element strand made from its table's rows as
//! they come; and the checks a table's rows meet before any of its blocks is written.

use super::Rows;
use crate::catalog::{Catalog, ColumnType, Table};
use crate::values::Values;
use crate::{Error, Result};
use crate::cut::PAGE;
use crate::room::Room;
use std::path::PathBuf;
use std::rc::Rc;

/// The rows held whole a chunk hands on at most.
const HELD_ROWS: usize = 4096;

/// A table's rows, as the write is given them.
pub(crate) enum Given<'g> {
    /// Rows held whole by the caller.
    Held(&'g Rows),
    /// A table's Parquet files, read a batch at a time as `table` reads them.
    Files { table: Table, files: Vec<PathBuf> },
    /// The element strand `strand` of the table `of` names, made from that table's rows.
    Strand {
        of: String,
        rows: &'g Given<'g>,
        strand: String,
    },
    /// A partition's rows as they were routed to it from the rows handed for each partitioned
    /// table above it, with those handed for it, in the order of the tables handed.
    Routed { routing: &'g Routing<'g>, leaf: usize },
}

impl Given<'_> {
    /// Hands `each` the rows a chunk at a time, in their order.
    pub fn each(&self, catalog: &Catalog, each: &mut dyn FnMut(Rows) -> Result<()>) -> Result<()> {
        match self {
            Given::Held(rows) => {
                let n = rows.len();
                let mut a = 0;
                while a < n {
                    let b = (a + HELD_ROWS).min(n);
                    let at: Vec<usize> = (a..b).collect();
                    each(Rows {
                        columns: rows.columns.iter().map(|v| v.gather(&at)).collect(),
                    })?;
                    a = b;
                }
                Ok(())
            }
            Given::Files { table, files } => {
                use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
                for f in files {
                    let file = std::fs::File::open(f)
                        .map_err(|e| Error::new(format!("{}: {e}", f.display())))?;
                    for b in ParquetRecordBatchReaderBuilder::try_new(file)?.build()? {
                        each(Rows::from_batches(table, &[b?])?)?;
                    }
                }
                Ok(())
            }
            Given::Strand { of, rows, strand } => rows.each(catalog, &mut |chunk| {
                let made = crate::read::elements::strands_of(catalog, &[(of.clone(), chunk)])?;
                match made.into_iter().find(|(n, _)| n == strand) {
                    Some((_, r)) => each(r),
                    None => Ok(()),
                }
            }),
            Given::Routed { routing, leaf } => routing.each(catalog, *leaf, each),
        }
    }

    /// How many rows it holds, where known before they are read: rows held, or a table's files by
    /// their footers.
    pub fn rows(&self) -> Result<Option<u64>> {
        match self {
            Given::Held(rows) => Ok(Some(rows.len() as u64)),
            Given::Files { files, .. } => {
                use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
                let mut n = 0;
                for f in files {
                    let file = std::fs::File::open(f)
                        .map_err(|e| Error::new(format!("{}: {e}", f.display())))?;
                    let rows = ParquetRecordBatchReaderBuilder::try_new(file)?
                        .metadata()
                        .file_metadata()
                        .num_rows();
                    n += rows.max(0) as u64;
                }
                Ok(Some(n))
            }
            Given::Routed { routing, leaf } => routing.rows(*leaf),
            Given::Strand { .. } => Ok(None),
        }
    }

    /// Whether every value of a table's file names a column of the right type: refused as a
    /// batch of them would be, before any row is read.
    pub fn schema_checked(&self) -> Result<()> {
        let Given::Files { table, files } = self else {
            return Ok(());
        };
        use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
        for f in files {
            let file =
                std::fs::File::open(f).map_err(|e| Error::new(format!("{}: {e}", f.display())))?;
            let schema = ParquetRecordBatchReaderBuilder::try_new(file)?
                .schema()
                .clone();
            Rows::from_batches(table, &[arrow::array::RecordBatch::new_empty(schema)])?;
        }
        Ok(())
    }
}

/// `chunk`'s rows after those of `out`.
pub(crate) fn appended(out: &mut Option<Rows>, chunk: &Rows) {
    let out = out.get_or_insert_with(|| Rows {
        columns: chunk.columns.iter().map(Values::new_like).collect(),
    });
    for (o, v) in out.columns.iter_mut().zip(&chunk.columns) {
        for i in 0..v.len() {
            o.push_from(v, i);
        }
    }
}

/// What a table's rows must meet before any of its blocks is written, met a chunk at a time and
/// refused as a write of every row at once refuses them: each column in turn, its length, then a
/// varchar's longest value; then the first row its domains, NOT NULLs and CHECKs refuse, or a
/// partition's bound; then an EXCLUDE.
pub(crate) struct Checks<'c> {
    catalog: &'c Catalog,
    table: &'c Table,
    short: Vec<bool>,
    longest: Vec<usize>,
    /// Whether every row is met, or only one holding a NULL in a NOT NULL column.
    every: bool,
    nulls: bool,
    first: Option<Error>,
    rows: usize,
}

impl<'c> Checks<'c> {
    pub fn new(catalog: &'c Catalog, table: &'c Table) -> Checks<'c> {
        let composed = table
            .columns
            .iter()
            .any(|c| matches!(Values::new(c.ty), Values::Composed(_)));
        Checks {
            catalog,
            table,
            short: vec![false; table.columns.len()],
            longest: vec![0; table.columns.len()],
            every: table.checks.iter().any(|k| k.enforced)
                || table.columns.iter().any(|c| c.domain.is_some())
                || composed
                || catalog.hierarchy.bound(&table.name).is_some(),
            nulls: false,
            first: None,
            rows: 0,
        }
    }

    /// Each column's length against the rows', and a varchar's longest value.
    pub fn columns(&mut self, rows: &Rows) {
        for (ci, (c, values)) in self.table.columns.iter().zip(&rows.columns).enumerate() {
            if values.len() != rows.len() {
                self.short[ci] = true;
                continue;
            }
            if let ColumnType::Text(Some(_)) = c.ty {
                self.longest[ci] = self.longest[ci].max(values.longest());
            }
        }
    }

    /// Whether a column's length differs from the rows'.
    pub fn short(&self) -> bool {
        self.short.contains(&true)
    }

    /// Each row in turn against its columns' domains, then the table's NOT NULLs and CHECKs, then a
    /// partition's bound, as PostgreSQL's COPY checks them.
    pub fn rows(&mut self, rows: &Rows) -> Result<()> {
        let table = self.table;
        self.rows += rows.len();
        let not_null: Vec<usize> = (0..table.columns.len().min(rows.columns.len()))
            .filter(|&c| table.columns[c].not_null && rows.columns[c].nulls() > 0)
            .collect();
        self.nulls |= !not_null.is_empty();
        if self.first.is_some() || (!self.every && not_null.is_empty()) {
            return Ok(());
        }
        let _own = crate::read::own::holding(&self.catalog);
        for i in 0..rows.len() {
            if !self.every && !not_null.iter().any(|&c| rows.columns[c].is_null(i)) {
                continue;
            }
            let row: crate::read::statement::Row = table
                .columns
                .iter()
                .zip(&rows.columns)
                .map(|(c, v)| super::row_value(c.ty, v, i))
                .collect();
            let met = crate::read::fill::check_domains(&self.catalog.domains, table, &row)
                .and_then(|_| crate::read::fill::check(table, &row))
                .and_then(|_| crate::read::placed::bounds_held_in(self.catalog, table, &[&row]));
            if let Err(e) = met {
                self.first = Some(e);
                break;
            }
        }
        Ok(())
    }

    /// The first refusal, in the order a write of every row at once meets them.
    pub fn finish(self) -> Result<()> {
        let table = self.table;
        for (ci, c) in table.columns.iter().enumerate() {
            if self.short[ci] {
                return Err(Error::new(format!(
                    "{}: its columns differ in length",
                    table.name
                )));
            }
            if let ColumnType::Text(Some(n)) = c.ty {
                if self.longest[ci] > n as usize {
                    return Err(Error::new(format!(
                        "{}.{} is varchar({n}) and a row holds {} characters",
                        table.name, c.name, self.longest[ci]
                    )));
                }
            }
        }
        let met = self.nulls
            || table.checks.iter().any(|k| k.enforced)
            || table.columns.iter().any(|c| c.domain.is_some())
            || self.catalog.hierarchy.bound(&table.name).is_some();
        if let Some(e) = self.first.filter(|_| met) {
            return Err(e);
        }
        if let Some(o) = table.orders.iter().find(|o| o.exclusion.is_some()) {
            if self.rows > 0 {
                let what = if o.without_overlaps() {
                    "key WITHOUT OVERLAPS"
                } else {
                    "EXCLUDE"
                };
                return Err(Error::new(format!(
                    "{}: write does not hold its rows to the {what} {}: give them by INSERT",
                    table.name, o.name
                )));
            }
        }
        Ok(())
    }
}

/// The rows handed for partitioned tables, routed to their partitions in one reading of them, as
/// PostgreSQL's COPY routes each row once: each row after its domains and its table's own bound to
/// the partition under it that INSERT routes it to, and met against that partition's NOT NULLs and
/// CHECKs, refused at the first row refused before any table is written. A partition's rows are held
/// while the room holds them; past it the partition holding the most is written aside, and read
/// back as it is written (`Given::Routed`).
pub(crate) struct Routing<'g> {
    tables: &'g [(String, Given<'g>)],
    room: Rc<Room>,
    /// The room's bytes.
    size: u64,
    leaves: Vec<Routed>,
}

/// A partition's rows as they were routed, in the order the tables are handed.
struct Routed {
    name: String,
    /// The partition's own columns, as its rows are held and written aside.
    table: Table,
    parts: Vec<Part>,
    held: u64,
}

enum Part {
    /// Rows the room holds.
    Held(Rows),
    /// Rows written aside: the first page, the pages, the bytes and the rows.
    Aside(u64, u64, usize, u64),
    /// The rows handed for the partition itself: the place of its table among those handed.
    Own(usize),
}

impl<'g> Routing<'g> {
    /// The partitions written from rows routed to them, each with its place.
    pub(crate) fn leaves(&self) -> impl Iterator<Item = (usize, &str)> {
        self.leaves.iter().enumerate().map(|(i, l)| (i, l.name.as_str()))
    }

    pub(crate) fn writes(&self, name: &str) -> bool {
        self.leaves.iter().any(|l| l.name == name)
    }

    /// The pages written aside and read back, and the bytes held at most.
    /// The bytes of the room the rows it holds take.
    pub(crate) fn holding(&self) -> u64 {
        self.size - self.room.free_bytes()
    }

    pub(crate) fn spilled(&self) -> (u64, u64, u64) {
        let (written, read) = self.room.spill_pages();
        (written, read, self.room.most())
    }

    /// The rows of the partition `leaf` in the order they were routed, a chunk at a time.
    fn each(&self, catalog: &Catalog, leaf: usize, each: &mut dyn FnMut(Rows) -> Result<()>) -> Result<()> {
        let l = &self.leaves[leaf];
        for part in &l.parts {
            match part {
                Part::Held(rows) => each(Rows {
                    columns: rows.columns.clone(),
                })?,
                &Part::Aside(first, pages, len, _) => {
                    let mut bytes = Vec::with_capacity(pages as usize * PAGE);
                    let mut page = vec![0u8; PAGE];
                    for p in first..first + pages {
                        self.room.spilled_page(p, &mut page)?;
                        bytes.extend_from_slice(&page);
                    }
                    bytes.truncate(len);
                    each(Rows {
                        columns: super::sorting::read(&l.table, bytes.into())?,
                    })?
                }
                &Part::Own(t) => self.tables[t].1.each(catalog, each)?,
            }
        }
        Ok(())
    }

    /// How many rows the partition `leaf` is written from, where its own rows' count is known.
    fn rows(&self, leaf: usize) -> Result<Option<u64>> {
        let mut n = 0;
        for part in &self.leaves[leaf].parts {
            n += match part {
                Part::Held(rows) => rows.len() as u64,
                &Part::Aside(.., rows) => rows,
                &Part::Own(t) => match self.tables[t].1.rows()? {
                    Some(n) => n,
                    None => return Ok(None),
                },
            };
        }
        Ok(Some(n))
    }

    /// The rows of the partition holding the most written aside, a piece at a time, and let go.
    fn set_aside(&mut self) -> Result<bool> {
        let Some(l) = (0..self.leaves.len()).max_by_key(|&l| self.leaves[l].held) else {
            return Ok(false);
        };
        let room = self.room.clone();
        let quarter = self.size / 4;
        let Routed { table, parts, held, .. } = &mut self.leaves[l];
        if *held == 0 {
            return Ok(false);
        }
        let write = |piece: &mut Option<Rows>, out: &mut Vec<Part>| -> Result<()> {
            let Some(rows) = piece.take() else { return Ok(()) };
            let bytes = super::sorting::written(table, &rows.columns, rows.len())?;
            let mut first = None;
            let mut page = vec![0u8; PAGE];
            for p in bytes.chunks(PAGE) {
                page[..p.len()].copy_from_slice(p);
                page[p.len()..].fill(0);
                let at = room.spill_page(&page)?;
                first.get_or_insert(at);
            }
            out.push(Part::Aside(
                first.unwrap_or(0),
                bytes.len().div_ceil(PAGE) as u64,
                bytes.len(),
                rows.len() as u64,
            ));
            Ok(())
        };
        let mut out = Vec::with_capacity(parts.len());
        let mut piece: Option<Rows> = None;
        let mut bytes = 0;
        for part in std::mem::take(parts) {
            match part {
                Part::Held(rows) => {
                    // A piece is read back whole, so it is kept within a quarter of the room.
                    let b: u64 = rows.columns.iter().map(super::held_bytes).sum();
                    if bytes + b > quarter {
                        write(&mut piece, &mut out)?;
                        bytes = 0;
                    }
                    appended(&mut piece, &rows);
                    bytes += b;
                    if piece.as_ref().is_some_and(|p| p.len() >= HELD_ROWS) {
                        write(&mut piece, &mut out)?;
                        bytes = 0;
                    }
                }
                other => {
                    write(&mut piece, &mut out)?;
                    bytes = 0;
                    out.push(other);
                }
            }
        }
        write(&mut piece, &mut out)?;
        *parts = out;
        room.let_go(*held);
        *held = 0;
        Ok(true)
    }

    /// Rows routed to the partition `leaf`, held where the room holds them.
    fn push(&mut self, leaf: usize, rows: Rows) -> Result<()> {
        let bytes: u64 = rows.columns.iter().map(super::held_bytes).sum();
        // Rows of more than a quarter of the room are held in halves, so the room holds them.
        if bytes > self.size / 4 && rows.len() > 1 {
            let half = rows.len() / 2;
            for range in [0..half, half..rows.len()] {
                let mut part = Rows {
                    columns: rows.columns.iter().map(Values::new_like).collect(),
                };
                for (p, v) in part.columns.iter_mut().zip(&rows.columns) {
                    for i in range.clone() {
                        p.push_from(v, i);
                    }
                }
                self.push(leaf, part)?;
            }
            return Ok(());
        }
        while !self.room.hold(bytes) {
            if !self.set_aside()? {
                self.room.hold_anyway(bytes);
                break;
            }
        }
        let l = &mut self.leaves[leaf];
        l.held += bytes;
        l.parts.push(Part::Held(rows));
        Ok(())
    }
}

/// The rows handed for each partitioned table routed to the partitions under it, read once within
/// `room` bytes; and the partitions under such a table whose own rows are handed, in their place.
pub(crate) fn routed<'g>(
    catalog: &Catalog,
    tables: &'g [(String, Given<'g>)],
    room: u64,
) -> Result<Routing<'g>> {
    let h = &catalog.hierarchy;
    let mut routing = Routing {
        tables,
        room: Room::new(crate::room::Sizes::of(room)),
        size: room,
        leaves: Vec::new(),
    };
    let roots: Vec<&str> = tables
        .iter()
        .map(|(n, _)| n.as_str())
        .filter(|n| h.partitioned(n).is_some())
        .collect();
    if roots.is_empty() {
        return Ok(routing);
    }
    let leaves: Vec<String> = roots
        .iter()
        .flat_map(|r| crate::hierarchy::held_under(catalog, r))
        .collect();
    let _own = crate::read::own::holding(catalog);
    let leaf_of = |routing: &mut Routing, name: &str| -> usize {
        match routing.leaves.iter().position(|l| l.name == name) {
            Some(l) => l,
            None => {
                let t = catalog.table(name).expect("a partition of the catalog");
                routing.leaves.push(Routed {
                    name: name.to_string(),
                    table: Table {
                        columns: t.own_columns().to_vec(),
                        ..t.clone()
                    },
                    parts: Vec::new(),
                    held: 0,
                });
                routing.leaves.len() - 1
            }
        }
    };
    for (at, (name, given)) in tables.iter().enumerate() {
        let Some(table) = catalog.table(name) else {
            continue;
        };
        if h.partitioned(name).is_some() {
            given.each(catalog, &mut |chunk| {
                let mut out: Vec<(usize, Option<Rows>)> = Vec::new();
                for i in 0..chunk.len() {
                    let li = routed_row(catalog, table, &chunk, i)?;
                    let target = &catalog.tables[li];
                    let l = leaf_of(&mut routing, &target.name);
                    let k = match out.iter().position(|(x, _)| *x == l) {
                        Some(k) => k,
                        None => {
                            out.push((l, None));
                            out.len() - 1
                        }
                    };
                    pushed(&mut out[k].1, target, table, &chunk, i);
                }
                for (l, rows) in out {
                    if let Some(mut rows) = rows {
                        owned(&mut rows);
                        routing.push(l, rows)?;
                    }
                }
                Ok(())
            })?;
        } else if leaves.contains(name) {
            let l = leaf_of(&mut routing, name);
            routing.leaves[l].parts.push(Part::Own(at));
        }
    }
    // Once routed, the rows held take at most half the room, the rest left to the writes.
    while routing.holding() > routing.size / 2 && routing.set_aside()? {}
    Ok(routing)
}

/// Routed rows made to hold only their own bytes, each vector at its length: a string read from a
/// page or a dictionary shares its bytes with the whole of it, which the rows would keep as long
/// as they are held, past what the room counts of them.
fn owned(rows: &mut Rows) {
    for v in &mut rows.columns {
        owned_values(v);
    }
}

fn owned_values(v: &mut Values) {
    match v {
        Values::Utf8(x) => {
            let mut all = Vec::with_capacity(x.iter().flatten().map(|b| b.len()).sum());
            for b in x.iter().flatten() {
                all.extend_from_slice(b.data());
            }
            let all = bytes::Bytes::from(all);
            let mut at = 0;
            for b in x.iter_mut().flatten() {
                let len = b.len();
                *b = parquet::data_type::ByteArray::from(all.slice(at..at + len));
                at += len;
            }
            x.shrink_to_fit();
        }
        Values::Int(x) => x.shrink_to_fit(),
        Values::Text(x) => x.shrink_to_fit(),
        Values::Dict { codes, .. } => codes.shrink_to_fit(),
        Values::Wide(x) => x.shrink_to_fit(),
        Values::Float4(x) => x.shrink_to_fit(),
        Values::Float8(x) => x.shrink_to_fit(),
        Values::Composed(x) => x.shrink_to_fit(),
        Values::Interval(x) => x.shrink_to_fit(),
        Values::Nested(n) => {
            owned_values(&mut n.values);
            n.defs.shrink_to_fit();
            n.reps.shrink_to_fit();
            n.starts.shrink_to_fit();
        }
    }
}
/// The place among the catalog's tables of the partition the row `i` of `chunk`, rows of the
/// partitioned table `table`, is routed to, after its domains and its table's own bound, and met
/// against that partition's NOT NULLs and CHECKs.
fn routed_row(catalog: &Catalog, table: &Table, chunk: &Rows, i: usize) -> Result<usize> {
    let row: crate::read::statement::Row = table
        .columns
        .iter()
        .zip(&chunk.columns)
        .map(|(c, v)| super::row_value(c.ty, v, i))
        .collect();
    crate::read::fill::check_domains(&catalog.domains, table, &row)?;
    crate::read::placed::bounds_held_in(catalog, table, &[&row])?;
    let (li, held) = crate::read::placed::routed_in(catalog, table, &row)?;
    crate::read::fill::check(&catalog.tables[li], &held)?;
    Ok(li)
}

/// The row `i` of `chunk`, rows of `from`, put after the rows of `leaf` that `out` holds, each
/// column by its name.
fn pushed(out: &mut Option<Rows>, leaf: &Table, from: &Table, chunk: &Rows, i: usize) {
    let place = |name: &str| {
        from.own_columns()
            .iter()
            .position(|c| c.name == name)
            .expect("a partition's column, its partitioned table's")
    };
    let out = out.get_or_insert_with(|| Rows {
        columns: leaf
            .own_columns()
            .iter()
            .map(|c| Values::new_like(&chunk.columns[place(&c.name)]))
            .collect(),
    });
    for (o, c) in out.columns.iter_mut().zip(leaf.own_columns()) {
        o.push_from(&chunk.columns[place(&c.name)], i);
    }
}

impl<'g> Given<'g> {
    /// The same rows, given again.
    pub(crate) fn again(&self) -> Given<'g> {
        match self {
            Given::Held(rows) => Given::Held(rows),
            Given::Files { table, files } => Given::Files {
                table: table.clone(),
                files: files.clone(),
            },
            Given::Strand { of, rows, strand } => Given::Strand {
                of: of.clone(),
                rows,
                strand: strand.clone(),
            },
            Given::Routed { routing, leaf } => Given::Routed { routing, leaf: *leaf },
        }
    }
}
