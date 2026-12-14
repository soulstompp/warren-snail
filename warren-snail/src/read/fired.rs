//! A relation's triggers as a write fires them, as 18.6's trigger manager fires them: each at its
//! time (BEFORE or AFTER the event, a row's or the statement's), in the order of their names, where
//! the session's `session_replication_role` lets it act, its UPDATE OF columns among those the
//! statement sets and its WHEN holding; and each function the snail runs run as 18.6's runs it:
//! `suppress_redundant_updates_trigger` and `tsvector_update_trigger` with its `_column` twin, each
//! fired at a time it refuses refused in its own words.

use super::pipeline::{Casings, Value};
use super::statement::{Datum, Row};
use crate::catalog::{Catalog, ColumnType, Table, Trigger};
use crate::{Error, Result};

const ROW: u16 = 1;
const BEFORE: u16 = 1 << 1;
const INSERT: u16 = 1 << 2;
const DELETE: u16 = 1 << 3;
const UPDATE: u16 = 1 << 4;
const TRUNCATE: u16 = 1 << 5;
const INSTEAD: u16 = 1 << 6;

/// What a trigger fires on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Event {
    Insert,
    Update,
    Delete,
    Truncate,
}

impl Event {
    fn bit(self) -> u16 {
        match self {
            Event::Insert => INSERT,
            Event::Update => UPDATE,
            Event::Delete => DELETE,
            Event::Truncate => TRUNCATE,
        }
    }
}

/// When a trigger fires against its event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Timing {
    Before,
    After,
    Instead,
}

fn timing_of(t: &Trigger) -> Timing {
    match t.tgtype {
        x if x & INSTEAD != 0 => Timing::Instead,
        x if x & BEFORE != 0 => Timing::Before,
        _ => Timing::After,
    }
}

/// Whether a trigger acts under the session's replication role, as pg_trigger's tgenabled says:
/// `O` under origin and local, `R` under replica, `A` always, `D` never.
fn acts(t: &Trigger, replica: bool) -> bool {
    match t.enabled {
        'O' => !replica,
        'R' => replica,
        'A' => true,
        _ => false,
    }
}

/// A trigger fired at the time its function refuses, in the function's own words.
pub(super) fn refused_at(t: &Trigger, event: Event, row: bool, timing: Timing) -> Option<Error> {
    let protocol = |m: &str| Some(Error::coded("39P01", format!("{}: {m}", t.function)));
    let internal = |m: &str| Some(Error::coded("XX000", format!("tsvector_update_trigger: {m}")));
    match t.function.as_str() {
        "suppress_redundant_updates_trigger" => match () {
            _ if event != Event::Update => protocol("must be called on update"),
            _ if timing != Timing::Before => protocol("must be called before update"),
            _ if !row => protocol("must be called for each row"),
            _ => None,
        },
        _ => match () {
            _ if !row => internal("must be fired for row"),
            _ if timing != Timing::Before => internal("must be fired BEFORE event"),
            _ if !matches!(event, Event::Insert | Event::Update) => {
                internal("must be fired for INSERT or UPDATE")
            }
            _ => None,
        },
    }
}

/// The relation's triggers of an event, a row's or the statement's, at one time, that act under
/// the session's role and whose UPDATE OF columns the statement sets, in the order 18.6 fires them:
/// by their names' bytes.
fn listed<'c>(
    catalog: &'c Catalog,
    table: &Table,
    (event, row, timing): (Event, bool, Timing),
    set: &[usize],
    replica: bool,
) -> Vec<&'c Trigger> {
    let set: Vec<&str> = set.iter().map(|&c| table.columns[c].name.as_str()).collect();
    on_relation(catalog, &table.name, (event, row, timing), &set, replica)
}

/// A relation's triggers, by its key, as `listed` finds a table's: a view's among them. `set` holds
/// the columns an UPDATE sets, by name.
pub(super) fn on_relation<'c>(
    catalog: &'c Catalog,
    key: &str,
    (event, row, timing): (Event, bool, Timing),
    set: &[&str],
    replica: bool,
) -> Vec<&'c Trigger> {
    let mut found: Vec<&Trigger> = catalog
        .triggers
        .iter()
        .filter(|t| {
            t.table == key
                && t.tgtype & event.bit() != 0
                && (t.tgtype & ROW != 0) == row
                && timing_of(t) == timing
                && acts(t, replica)
                && (event != Event::Update
                    || t.columns.is_empty()
                    || set.iter().any(|c| t.columns.iter().any(|n| n == c)))
        })
        .collect();
    found.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
    found
}

/// Whether a relation holds a BEFORE ROW UPDATE trigger, acting under the session's role or not and
/// whatever its UPDATE OF columns: 18.6 locks each row an UPDATE changes before its triggers there.
pub(super) fn before_update_row_stands(catalog: &Catalog, key: &str) -> bool {
    catalog.triggers.iter().any(|t| {
        t.table == key
            && t.tgtype & ROW != 0
            && t.tgtype & UPDATE != 0
            && timing_of(t) == Timing::Before
    })
}

/// Whether a relation holds an INSTEAD OF row trigger of an event, acting under the session's role
/// or not: 18.6 hands the rows a write on a view meets to its triggers wherever one stands.
pub(super) fn instead_stands(catalog: &Catalog, key: &str, event: Event) -> bool {
    catalog.triggers.iter().any(|t| {
        t.table == key
            && t.tgtype & event.bit() != 0
            && t.tgtype & ROW != 0
            && timing_of(t) == Timing::Instead
    })
}

/// Whether a row trigger's WHEN holds on the row it fires for, read with `old` and `new` as the
/// event gives them.
fn when_holds(table: &Table, t: &Trigger, old: Option<&Row>, new: Option<&Row>) -> Result<bool> {
    let Some(when) = &t.when else {
        return Ok(true);
    };
    let e = super::image::parse_expr(when)?;
    let mut columns = Vec::new();
    let mut row = Vec::new();
    for (q, r) in [("old", old), ("new", new)] {
        let Some(r) = r else { continue };
        let r = super::fill::with_virtual(table, r)?;
        for (c, d) in table.columns.iter().zip(&r) {
            columns.push((Some(q.to_string()), c.name.clone(), Some(c.ty)));
            row.push(super::fill::value_of(d, c.ty));
        }
    }
    let types = super::pipeline::typed_on(&e, &columns, table.release)?;
    let v = super::pipeline::eval_typed(
        &e,
        columns.into_iter().map(|(q, n, _)| (q, n)).collect(),
        &row,
        table.release,
        &Casings::of_table(table, &[]),
        &types,
    )?;
    Ok(matches!(v, Value::Bool(true)))
}

/// The column a trigger's argument names, by the name as written, as `SPI_fnumber` finds it.
fn column_named(table: &Table, name: &str) -> Option<usize> {
    table.columns.iter().position(|c| c.name == name)
}

/// Whether two rows are one image, as `suppress_redundant_updates_trigger` compares their tuples'
/// bytes: each value as it is held, NULL against NULL.
fn same_image(table: &Table, a: &Row, b: &Row) -> bool {
    table.columns.iter().zip(a.iter().zip(b)).all(|(c, (x, y))| match (x, y) {
        (Datum::Compound(p), Datum::Compound(q)) => {
            super::image::records_same(c.ty, &p.item, c.ty, &q.item).unwrap_or(false)
        }
        (x, y) => x == y,
    })
}

/// `tsvector_update_trigger`'s row: its tsvector column made from its text columns under its
/// configuration, named (`by_column` false) or read from a regconfig column, where an INSERT fires
/// it or an UPDATE sets one of its text columns; each argument checked as 18.6 checks it.
fn tsvector_row(
    table: &Table,
    t: &Trigger,
    event: Event,
    mut row: Row,
    set: &[usize],
    by_column: bool,
) -> Result<Row> {
    let a = &t.args;
    if a.len() < 3 {
        return Err(Error::coded(
            "XX000",
            "tsvector_update_trigger: arguments must be tsvector_field, ts_config, text_field1, ...)",
        ));
    }
    let mismatch = |m: String| Error::coded("42804", m);
    let vector = column_named(table, &a[0])
        .ok_or_else(|| Error::coded("42703", format!("tsvector column \"{}\" does not exist", a[0])))?;
    if !matches!(table.columns[vector].ty, ColumnType::Textual(crate::textual::Textual::Tsvector)) {
        return Err(mismatch(format!("column \"{}\" is not of tsvector type", a[0])));
    }
    let config = match by_column {
        true => {
            let c = column_named(table, &a[1]).ok_or_else(|| {
                Error::coded("42703", format!("configuration column \"{}\" does not exist", a[1]))
            })?;
            let ColumnType::Reg(crate::regs::RegKind::Config, _) = table.columns[c].ty else {
                return Err(mismatch(format!("column \"{}\" is not of regconfig type", a[1])));
            };
            match &row[c] {
                Datum::Int(key) => {
                    let oid = crate::scalars::unsigned_of(*key, 32) as u32;
                    crate::regs::reg_text(crate::regs::RegKind::Config, oid, table.release)
                }
                _ => {
                    return Err(Error::coded(
                        "22004",
                        format!("configuration column \"{}\" must not be null", a[1]),
                    ))
                }
            }
        }
        false => {
            if crate::regs::split_name(&a[1]).is_none_or(|n| n.len() < 2) {
                return Err(Error::coded(
                    "22023",
                    format!(
                        "text search configuration name \"{}\" must be schema-qualified",
                        a[1]
                    ),
                ));
            }
            // A schema it names that does not stand is refused in reg_parse's words.
            if let Err(e) = crate::regs::reg_parse(crate::regs::RegKind::Config, &a[1], table.release)
            {
                return Err(match e.to_string().starts_with("schema ") {
                    true => e,
                    false => Error::coded(
                        "42704",
                        format!("text search configuration \"{}\" does not exist", a[1]),
                    ),
                });
            }
            a[1].clone()
        }
    };
    let mut needed = event == Event::Insert;
    let mut texts = Vec::new();
    for name in &a[2..] {
        let c = column_named(table, name)
            .ok_or_else(|| Error::coded("42703", format!("column \"{name}\" does not exist")))?;
        if !matches!(table.columns[c].ty, ColumnType::Text(_) | ColumnType::Bpchar(_)) {
            return Err(mismatch(format!("column \"{name}\" is not of a character type")));
        }
        needed |= set.contains(&c);
        if let Datum::Text(s) = &row[c] {
            texts.push(s.clone());
        }
    }
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    let made = crate::tsearch::to_tsvector_of(&config, &texts)?;
    if needed {
        row[vector] = Datum::Text(made);
    }
    Ok(row)
}

/// A row's BEFORE triggers of its event fired on it in turn, each handed the row the one before
/// gave: the row to write, or none where one suppressed it. `old` is the row an UPDATE or a DELETE
/// takes, `new` the row an INSERT or an UPDATE writes (a DELETE's, `old` again); `set` the columns
/// an UPDATE sets.
pub(super) fn before_row(
    catalog: &Catalog,
    table: &Table,
    event: Event,
    old: Option<&Row>,
    mut new: Row,
    set: &[usize],
    replica: bool,
) -> Result<Option<Row>> {
    for t in listed(catalog, table, (event, true, Timing::Before), set, replica) {
        let given = (event != Event::Delete).then_some(&new);
        if !when_holds(table, t, old, given)? {
            continue;
        }
        if let Some(e) = refused_at(t, event, true, Timing::Before) {
            return Err(e);
        }
        match t.function.as_str() {
            "suppress_redundant_updates_trigger" => {
                if old.is_some_and(|o| same_image(table, o, &new)) {
                    return Ok(None);
                }
            }
            f => new = tsvector_row(table, t, event, new, set, f.ends_with("_column"))?,
        }
    }
    Ok(Some(new))
}

/// Whether a relation holds a trigger that acts under the session's role, of any kind.
pub(super) fn holds_any(catalog: &Catalog, table: &Table, replica: bool) -> bool {
    catalog.triggers.iter().any(|t| t.table == table.name && acts(t, replica))
}

/// A statement's triggers of its event at one time fired, each refusing as its function does:
/// none of the three runs for a statement.
pub(super) fn statement(
    catalog: &Catalog,
    table: &Table,
    event: Event,
    timing: Timing,
    set: &[usize],
    replica: bool,
) -> Result<()> {
    for t in listed(catalog, table, (event, false, timing), set, replica) {
        if t.when.is_some() && !when_holds(table, t, None, None)? {
            continue;
        }
        if let Some(e) = refused_at(t, event, false, timing) {
            return Err(e);
        }
    }
    Ok(())
}

/// The first AFTER trigger a row's change fires, each refusing as its function does: its refusal,
/// and the constraint of a constraint trigger DEFERRABLE, by its name, with whether it is
/// INITIALLY DEFERRED.
pub(super) fn after_row(
    catalog: &Catalog,
    table: &Table,
    event: Event,
    (old, new): (Option<&Row>, Option<&Row>),
    set: &[usize],
    replica: bool,
) -> Result<Option<(Error, Option<(String, bool)>, String)>> {
    for t in listed(catalog, table, (event, true, Timing::After), set, replica) {
        if !when_holds(table, t, old, new)? {
            continue;
        }
        if let Some(e) = refused_at(t, event, true, Timing::After) {
            let deferrable = t
                .constraint
                .as_ref()
                .filter(|c| c.deferrable)
                .map(|c| (c.name.clone(), c.deferred));
            return Ok(Some((e, deferrable, t.name.clone())));
        }
    }
    Ok(None)
}
