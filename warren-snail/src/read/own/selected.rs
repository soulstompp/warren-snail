//! The record a set of records of no OUT parameters gives where a statement calls it outside a FROM:
//! its body's columns, by their names and types, read over the catalog with no row, as 18.6 reads
//! them when it makes each row.

use super::{body_read, constant, outputs_record, parameters_named, record_of_none, relations_of, Own};
use crate::catalog::ColumnType;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Each such function's record: its name, its parameters' types, and the record.
type Records = Rc<Vec<(String, Vec<ColumnType>, ColumnType)>>;

thread_local! {
    /// The records of the functions held for the statement under way on this thread.
    static RECORDS: RefCell<Records> = RefCell::new(Rc::new(Vec::new()));
    /// Whether a body's record is being read: a statement it runs holds the records as they stand.
    static READING: Cell<bool> = const { Cell::new(false) };
}

/// The records held for a statement; those before come back where it is dropped.
pub(crate) struct Selecting(Records);

impl Drop for Selecting {
    fn drop(&mut self) {
        let before = std::mem::take(&mut self.0);
        RECORDS.with(|r| *r.borrow_mut() = before);
    }
}

/// Holds the record of each held function returning a set of records of no OUT parameters whose
/// body is read over `catalog`; one whose body is not is left out, its call refused where it is.
pub(super) fn selecting(catalog: &crate::catalog::Catalog, held: &[Rc<Own>]) -> Selecting {
    if READING.with(Cell::get) {
        return Selecting(RECORDS.with(|r| r.borrow().clone()));
    }
    READING.with(|r| r.set(true));
    let records: Vec<_> = held
        .iter()
        .filter(|g| g.retset && g.outputs.is_empty() && record_of_none(g.returns) && g.refused.is_none())
        .filter_map(|g| Some((g.name.clone(), g.args.clone(), body_record(catalog, g)?)))
        .collect();
    READING.with(|r| r.set(false));
    let before = RECORDS.with(|r| r.replace(Rc::new(records)));
    Selecting(before)
}

/// The record a function's body's last question gives, each parameter a NULL of its type.
fn body_record(catalog: &crate::catalog::Catalog, g: &Own) -> Option<ColumnType> {
    let parsed = body_read(catalog, g.question.as_deref()?).ok()?;
    let [sqlparser::ast::Statement::Query(q)] = parsed.as_slice() else {
        return None;
    };
    let mut q = (**q).clone();
    let given = g
        .args
        .iter()
        .map(|&t| constant(&super::Value::Null, t))
        .collect::<crate::Result<Vec<_>>>()
        .ok()?;
    let relations = relations_of(catalog);
    parameters_named(&mut q, &g.name, &g.names, &g.args, Some(&relations), &|n| given[n - 1].clone());
    let names = super::super::relations::checked(catalog, &q).ok()?;
    let empty = super::super::relations::Empty(catalog);
    let (types, _) = super::super::relations::every_row_typed(&empty, &q).ok()?;
    let outputs: Vec<(Option<String>, ColumnType)> = names
        .into_iter()
        .zip(types)
        .map(|(n, t)| Some((Some(n), t?)))
        .collect::<Option<_>>()?;
    Some(outputs_record(&outputs))
}

/// The record a call of `g` outside a FROM gives, where its body's is held.
pub(super) fn selected(g: &Own) -> Option<ColumnType> {
    RECORDS.with(|r| {
        r.borrow()
            .iter()
            .find(|(n, a, _)| *n == g.name && *a == g.args)
            .map(|(_, _, t)| *t)
    })
}

/// Whether a call names a function of the file's returning a set of records of no OUT parameters,
/// whose rows a FROM takes only by a column definition list.
pub(in crate::read) fn records_of_none(f: &sqlparser::ast::Function) -> bool {
    super::found(&crate::catalog::object_name(&f.name))
        .is_some_and(|g| g.retset && g.outputs.is_empty() && record_of_none(g.returns))
}
