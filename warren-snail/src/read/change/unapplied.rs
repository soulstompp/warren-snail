//! A write's changes held unapplied inside WITH until every write of its statement has found its
//! rows, and the rows its RETURNING gives until the statement's question reads them: counted in the
//! round's room while it has room, and past it written to the round's spill once, a page at a time,
//! and read back as they are applied or read.

use super::Change;
use super::super::fill;
use super::super::spill::Run;
use super::super::statement::{Datum, Row};
use crate::catalog::ColumnType;
use crate::cut::PAGE;
use crate::room::{current, Room};
use crate::{Error, Result};
use std::rc::Rc;

const NULL: u8 = 0;
const INT: u8 = 1;
const TEXT: u8 = 2;
const BYTES: u8 = 3;
const WIDE: u8 = 4;
const FLOAT4: u8 = 5;
const FLOAT8: u8 = 6;
const COMPOUND: u8 = 7;
const INTERVAL: u8 = 8;

const INSERT: u8 = 0;
const DELETE: u8 = 1;
const REPLACE: u8 = 2;
const FOUND: u8 = 3;

/// One thing held: a row's change, or a row its finder found with the block it lay in.
pub(in crate::read) enum Item {
    Change(Change),
    Found(Row, u32),
}

/// What a write holds unapplied, in the order it was made: those the room holds, then those
/// written past it.
pub(in crate::read) struct Unapplied {
    room: Option<Rc<Room>>,
    /// Each column's type, a compound value's read back by it.
    types: Vec<ColumnType>,
    held: Vec<Item>,
    bytes: u64,
    pages: Vec<u64>,
    tail: Vec<u8>,
    spilled: usize,
}

fn datum_bytes(d: &Datum) -> u64 {
    let held = match d {
        Datum::Text(s) => s.len(),
        Datum::Bytes(b) => b.len(),
        Datum::Compound(c) => c.key.len() + c.hex.len(),
        _ => 0,
    };
    (std::mem::size_of::<Datum>() + held) as u64
}

fn row_bytes(r: &Row) -> u64 {
    (std::mem::size_of::<Row>() as u64) + r.iter().map(datum_bytes).sum::<u64>()
}

fn item_bytes(i: &Item) -> u64 {
    match i {
        Item::Change(c) => change_bytes(c),
        Item::Found(r, _) => std::mem::size_of::<Item>() as u64 + row_bytes(r),
    }
}

/// The bytes a change is held at.
pub(in crate::read) fn change_bytes(c: &Change) -> u64 {
    std::mem::size_of::<Item>() as u64
        + match c {
            Change::Insert(r) | Change::Delete(r) => row_bytes(r),
            Change::Replace(o, n) => row_bytes(o) + row_bytes(n),
        }
}

fn bytes_of(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&(b.len() as u32).to_le_bytes());
    out.extend_from_slice(b);
}

fn encode_row(r: &Row, types: &[ColumnType], out: &mut Vec<u8>) -> Result<()> {
    out.extend_from_slice(&(r.len() as u32).to_le_bytes());
    for (k, d) in r.iter().enumerate() {
        match d {
            Datum::Null => out.push(NULL),
            Datum::Int(v) => {
                out.push(INT);
                out.extend_from_slice(&v.to_le_bytes());
            }
            Datum::Text(s) => {
                out.push(TEXT);
                bytes_of(out, s.as_bytes());
            }
            Datum::Bytes(b) => {
                out.push(BYTES);
                bytes_of(out, b);
            }
            Datum::Wide(v) => {
                out.push(WIDE);
                out.extend_from_slice(&v.to_le_bytes());
            }
            Datum::Float4(b) => {
                out.push(FLOAT4);
                out.extend_from_slice(&b.to_le_bytes());
            }
            Datum::Float8(b) => {
                out.push(FLOAT8);
                out.extend_from_slice(&b.to_le_bytes());
            }
            Datum::Compound(c) => {
                let ty = types
                    .get(k)
                    .ok_or_else(|| Error::new("a held row's value has no column"))?;
                out.push(COMPOUND);
                bytes_of(out, crate::composed::text_out(*ty, &c.item).as_bytes());
            }
            Datum::Interval(v) => {
                out.push(INTERVAL);
                out.extend_from_slice(&v.to_bytes());
            }
        }
    }
    Ok(())
}

fn encode(i: &Item, types: &[ColumnType], out: &mut Vec<u8>) -> Result<()> {
    match i {
        Item::Change(Change::Insert(r)) => {
            out.push(INSERT);
            encode_row(r, types, out)
        }
        Item::Change(Change::Delete(r)) => {
            out.push(DELETE);
            encode_row(r, types, out)
        }
        Item::Change(Change::Replace(o, n)) => {
            out.push(REPLACE);
            encode_row(o, types, out)?;
            encode_row(n, types, out)
        }
        Item::Found(r, b) => {
            out.push(FOUND);
            out.extend_from_slice(&b.to_le_bytes());
            encode_row(r, types, out)
        }
    }
}

/// The spill's bytes read back in order: its pages, then the tail still held.
struct Reader<'u> {
    u: &'u Unapplied,
    room: &'u Room,
    page: usize,
    buf: Vec<u8>,
    at: usize,
    tail: bool,
}

impl Reader<'_> {
    fn more(&mut self) -> Result<bool> {
        self.buf.drain(..self.at);
        self.at = 0;
        if let Some(&p) = self.u.pages.get(self.page) {
            let mut b = vec![0u8; PAGE];
            self.room.spilled_page(p, &mut b)?;
            self.buf.extend_from_slice(&b);
            self.page += 1;
            return Ok(true);
        }
        if !self.tail {
            self.tail = true;
            self.buf.extend_from_slice(&self.u.tail);
            return Ok(true);
        }
        Ok(false)
    }

    fn take(&mut self, n: usize) -> Result<&[u8]> {
        while self.buf.len() - self.at < n {
            if !self.more()? {
                return Err(Error::new("a held change of the round's spill is cut short"));
            }
        }
        self.at += n;
        Ok(&self.buf[self.at - n..self.at])
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().expect("4 bytes")))
    }

    fn bytes(&mut self) -> Result<Vec<u8>> {
        let n = self.u32()? as usize;
        Ok(self.take(n)?.to_vec())
    }

    fn row(&mut self, types: &[ColumnType]) -> Result<Row> {
        let n = self.u32()? as usize;
        let mut r = Vec::with_capacity(n);
        for k in 0..n {
            r.push(match self.byte()? {
                NULL => Datum::Null,
                INT => Datum::Int(i64::from_le_bytes(self.take(8)?.try_into().expect("8 bytes"))),
                TEXT => Datum::Text(
                    String::from_utf8(self.bytes()?)
                        .map_err(|_| Error::new("a held text of the round's spill is not one"))?,
                ),
                BYTES => Datum::Bytes(self.bytes()?),
                WIDE => Datum::Wide(i128::from_le_bytes(self.take(16)?.try_into().expect("16 bytes"))),
                FLOAT4 => Datum::Float4(u32::from_le_bytes(self.take(4)?.try_into().expect("4 bytes"))),
                FLOAT8 => Datum::Float8(u64::from_le_bytes(self.take(8)?.try_into().expect("8 bytes"))),
                COMPOUND => {
                    let ty = types[k];
                    let text = String::from_utf8(self.bytes()?)
                        .map_err(|_| Error::new("a held value of the round's spill is not one"))?;
                    let item = crate::composed::text_in(ty, &text)?;
                    Datum::Compound(std::sync::Arc::new(crate::composed::Compound::new(ty, item)))
                }
                INTERVAL => Datum::Interval(
                    crate::times::Interval::from_bytes(self.take(16)?)
                        .ok_or_else(|| Error::new("an interval of the round's spill is not one"))?,
                ),
                _ => return Err(Error::new("a held value of the round's spill is not one")),
            });
        }
        Ok(r)
    }

    fn item(&mut self, types: &[ColumnType]) -> Result<Item> {
        Ok(match self.byte()? {
            INSERT => Item::Change(Change::Insert(self.row(types)?)),
            DELETE => Item::Change(Change::Delete(self.row(types)?)),
            REPLACE => {
                let o = self.row(types)?;
                Item::Change(Change::Replace(o, self.row(types)?))
            }
            FOUND => {
                let b = self.u32()?;
                Item::Found(self.row(types)?, b)
            }
            _ => return Err(Error::new("a held change of the round's spill is not one")),
        })
    }
}

impl Unapplied {
    /// An empty hold, in the room of the round under way, for rows of columns of `types`.
    pub(in crate::read) fn new(types: Vec<ColumnType>) -> Unapplied {
        Unapplied {
            room: current(),
            types,
            held: Vec::new(),
            bytes: 0,
            pages: Vec::new(),
            tail: Vec::new(),
            spilled: 0,
        }
    }

    /// One more: held where the room has room for it and nothing before it was written, so they
    /// keep their order; written otherwise.
    pub(in crate::read) fn push(&mut self, i: Item) -> Result<()> {
        let Some(room) = self.room.clone() else {
            self.held.push(i);
            return Ok(());
        };
        let w = item_bytes(&i);
        if self.spilled == 0 && room.hold(w) {
            self.bytes += w;
            self.held.push(i);
            return Ok(());
        }
        encode(&i, &self.types, &mut self.tail)?;
        self.spilled += 1;
        while self.tail.len() >= PAGE {
            self.pages.push(room.spill_page(&self.tail[..PAGE])?);
            self.tail.drain(..PAGE);
        }
        Ok(())
    }

    /// How many it holds.
    pub(in crate::read) fn len(&self) -> usize {
        self.held.len() + self.spilled
    }

    pub(in crate::read) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Those written, read back in turn, a page at a time.
    fn written(&self, f: &mut dyn FnMut(Item) -> Result<()>) -> Result<()> {
        if self.spilled == 0 {
            return Ok(());
        }
        let room = self.room.clone().expect("a spill is the room's");
        let mut r = Reader {
            u: self,
            room: &room,
            page: 0,
            buf: Vec::new(),
            at: 0,
            tail: false,
        };
        for _ in 0..self.spilled {
            f(r.item(&self.types)?)?;
        }
        Ok(())
    }

    /// The changes and the rows found it holds, in order, those written read back, the room let
    /// go of them.
    pub(in crate::read) fn taken(mut self) -> Result<(Vec<Change>, Vec<(Row, u32)>)> {
        let mut changes = Vec::new();
        let mut found = Vec::new();
        let mut put = |i: Item| {
            match i {
                Item::Change(c) => changes.push(c),
                Item::Found(r, b) => found.push((r, b)),
            }
            Ok(())
        };
        for i in std::mem::take(&mut self.held) {
            put(i)?;
        }
        self.written(&mut put)?;
        Ok((changes, found))
    }
}

impl Drop for Unapplied {
    fn drop(&mut self) {
        if let Some(r) = &self.room {
            r.let_go(self.bytes);
        }
    }
}

/// A write's RETURNING rows inside WITH, held until its statement's question reads them: its
/// columns' names and types, and its rows, each column a value of its type, as a place's rows are
/// held in the round's room.
pub(in crate::read) struct Returns {
    pub(in crate::read) names: Vec<String>,
    pub(in crate::read) types: Vec<ColumnType>,
    pub(in crate::read) rows: Run,
}

impl Returns {
    pub(in crate::read) fn of((batch, types): super::Returned) -> Result<Returns> {
        let names = batch.schema().fields().iter().map(|f| f.name().clone()).collect();
        let rows = Run::new();
        for r in super::rows_of(&batch)? {
            rows.push(r.iter().zip(&types).map(|(d, &ty)| fill::value_of(d, ty)).collect())?;
        }
        rows.seal()?;
        Ok(Returns { names, types, rows })
    }
}
