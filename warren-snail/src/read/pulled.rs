//! The steps a statement that draws holds across its parts, as PostgreSQL 18.6's scans of one WITH
//! query share one store: each made a row further when one of its readers reaches the end of the
//! rows made, its rows kept as made in the statement's room, those past it written once and read
//! back by each reader that reaches them, each reader its own place in them.

use super::pipeline::Value;
use super::spill::{Cursor, Run};
use super::Snail;
use crate::catalog::ColumnType;
use crate::{Error, Result};
use sqlparser::ast::Query;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// What makes a held step's rows, one at a time.
pub(super) trait Making {
    /// Its next row, none once it has made its last.
    fn next(&mut self, snail: &Snail) -> Result<Option<Vec<Value>>>;
}

/// A step the statement holds: its columns, its rows made so far, and what makes the next.
pub(super) struct Pulled {
    pub(super) names: Vec<String>,
    pub(super) types: Vec<Option<ColumnType>>,
    rows: Run,
    ended: Cell<bool>,
    making: RefCell<Box<dyn Making>>,
}

impl Pulled {
    /// A step of these columns whose rows `making` makes, none made yet: its rows kept in the room
    /// of the round under way.
    pub(super) fn new(
        names: Vec<String>,
        types: Vec<Option<ColumnType>>,
        making: Box<dyn Making>,
    ) -> Rc<Pulled> {
        Rc::new(Pulled {
            names,
            types,
            rows: Run::new(),
            ended: Cell::new(false),
            making: RefCell::new(making),
        })
    }

    /// A step of these columns whose rows are all made, held in `rows`.
    pub(super) fn made(names: Vec<String>, types: Vec<Option<ColumnType>>, rows: Run) -> Rc<Pulled> {
        Rc::new(Pulled {
            names,
            types,
            rows,
            ended: Cell::new(true),
            making: RefCell::new(Box::new(Given(Vec::new().into_iter()))),
        })
    }

    /// One row more made and kept: false once its last is made.
    fn more(&self, snail: &Snail) -> Result<bool> {
        if self.ended.get() {
            return Ok(false);
        }
        let mut making = self
            .making
            .try_borrow_mut()
            .map_err(|_| Error::new("a step the statement holds is read as its own row is made"))?;
        match making.next(snail)? {
            Some(row) => {
                self.rows.push(row)?;
                Ok(true)
            }
            None => {
                self.ended.set(true);
                Ok(false)
            }
        }
    }

    /// Its rows handed to `each` one at a time from its first, a row made where the reader reaches
    /// the end of those made, none once `stop` is set.
    pub(super) fn read(
        &self,
        snail: &Snail,
        stop: Option<&Cell<bool>>,
        each: &mut dyn FnMut(Vec<Vec<Value>>) -> Result<()>,
    ) -> Result<()> {
        let mut at = Cursor::default();
        loop {
            if stop.is_some_and(Cell::get) {
                return Ok(());
            }
            match self.rows.read_on(&mut at)? {
                Some(row) => each(vec![row])?,
                None if self.more(snail)? => {}
                None => return Ok(()),
            }
        }
    }

    /// Made to its end: the rows no reader reached.
    pub(super) fn finish(&self, snail: &Snail) -> Result<()> {
        while self.more(snail)? {}
        Ok(())
    }
}

thread_local! {
    /// The steps the statement under way holds, by the names its parts read them by.
    static HELD: RefCell<Vec<(String, Rc<Pulled>)>> = const { RefCell::new(Vec::new()) };
}

/// Steps held for the statement's parts until dropped.
pub(super) struct Holding(usize);

/// Holds `steps` for the questions asked while the guard lives.
pub(super) fn holding(steps: Vec<(String, Rc<Pulled>)>) -> Holding {
    HELD.with(|h| {
        let mut h = h.borrow_mut();
        let before = h.len();
        h.extend(steps);
        Holding(before)
    })
}

impl Drop for Holding {
    fn drop(&mut self) {
        HELD.with(|h| h.borrow_mut().truncate(self.0));
    }
}

/// The held steps a question names, each WITH query of a held step's name taken out of it wherever
/// it stands, so that every part reads the one step: none where it names none.
pub(super) fn held_in(q: &Query) -> Option<(Query, Vec<(String, Rc<Pulled>)>)> {
    use sqlparser::ast::{visit_relations, VisitMut, VisitorMut};
    use std::ops::ControlFlow;
    let held = HELD.with(|h| h.borrow().clone());
    if held.is_empty() {
        return None;
    }
    let mut named: Vec<(String, Rc<Pulled>)> = Vec::new();
    let _ = visit_relations(q, |r| {
        let n = crate::catalog::object_name(r);
        if let Some((name, p)) = held.iter().rev().find(|(name, _)| *name == n) {
            if !named.iter().any(|(m, _)| m == name) {
                named.push((name.clone(), p.clone()));
            }
        }
        ControlFlow::<()>::Continue(())
    });
    // A WITH query of a held step's name that nothing reads is taken out too: it is the step.
    struct Withs<'h>(&'h [(String, Rc<Pulled>)], bool);
    impl sqlparser::ast::Visitor for Withs<'_> {
        type Break = ();
        fn pre_visit_query(&mut self, q: &Query) -> ControlFlow<()> {
            self.1 |= q.with.as_ref().is_some_and(|w| {
                w.cte_tables.iter().any(|c| {
                    self.0
                        .iter()
                        .any(|(n, _)| *n == crate::catalog::ident(&c.alias.name))
                })
            });
            ControlFlow::Continue(())
        }
    }
    let mut withs = Withs(&held, false);
    let _ = sqlparser::ast::Visit::visit(q, &mut withs);
    let written = withs.1;
    if named.is_empty() && !written {
        return None;
    }
    let taking: Vec<(String, Rc<Pulled>)> = held
        .iter()
        .filter(|(n, _)| !named.iter().any(|(m, _)| m == n))
        .cloned()
        .chain(named.iter().cloned())
        .collect();
    struct Taken<'n>(&'n [(String, Rc<Pulled>)]);
    impl VisitorMut for Taken<'_> {
        type Break = ();
        fn pre_visit_query(&mut self, q: &mut Query) -> ControlFlow<()> {
            if let Some(w) = q.with.as_mut() {
                w.cte_tables.retain(|c| {
                    !self
                        .0
                        .iter()
                        .any(|(n, _)| *n == crate::catalog::ident(&c.alias.name))
                });
                if w.cte_tables.is_empty() {
                    q.with = None;
                }
            }
            ControlFlow::Continue(())
        }
    }
    let mut q = q.clone();
    let _ = q.visit(&mut Taken(&taking));
    Some((q, named))
}

/// Rows given whole: a recursion's working table, or a write's rows found before the statement's
/// question.
pub(super) struct Given(pub(super) std::vec::IntoIter<Vec<Value>>);

impl Making for Given {
    fn next(&mut self, _: &Snail) -> Result<Option<Vec<Value>>> {
        Ok(self.0.next())
    }
}

/// A query made whole as its first row is reached, as 18.6 makes a query that sorts, groups or
/// folds whole before it hands a row on.
struct Whole {
    question: String,
    rows: Option<std::vec::IntoIter<Vec<Value>>>,
}

impl Making for Whole {
    fn next(&mut self, snail: &Snail) -> Result<Option<Vec<Value>>> {
        if self.rows.is_none() {
            let (batch, _) = snail.answer(&self.question, None)?;
            self.rows = Some(values_of(&batch)?.into_iter());
        }
        Ok(self.rows.as_mut().and_then(Iterator::next))
    }
}

/// A batch's rows as values of its columns' types.
pub(super) fn values_of(batch: &arrow::array::RecordBatch) -> Result<Vec<Vec<Value>>> {
    let types = super::change::answer_types(batch)?;
    Ok(super::change::rows_of(batch)?
        .iter()
        .map(|r| {
            r.iter()
                .zip(&types)
                .map(|(d, &ty)| super::fill::value_of(d, ty))
                .collect()
        })
        .collect())
}

/// A query one SELECT whose draws stand in its items alone: its rows made whole as its first is
/// reached, the items that draw left out of them, and each row's drawing items read on it as the
/// row is reached, as 18.6's scan hands each row up through the projection that draws.
struct Late {
    late: super::change::Late,
    base: Option<(
        Vec<super::statement::Row>,
        Vec<ColumnType>,
        Vec<Option<ColumnType>>,
    )>,
    at: usize,
}

impl Making for Late {
    fn next(&mut self, snail: &Snail) -> Result<Option<Vec<Value>>> {
        let (question, late, refs) = &self.late;
        if self.base.is_none() {
            let (batch, _) = snail.answer(question, None)?;
            let types = super::change::answer_types(&batch)?;
            let stated = super::change::stated_types(&snail.catalog, question);
            self.base = Some((super::change::rows_of(&batch)?, types, stated));
        }
        let (rows, types, stated) = self.base.as_ref().expect("the rows made");
        let Some(row) = rows.get(self.at) else {
            return Ok(None);
        };
        self.at += 1;
        let read = super::change::LateRead {
            list: late
                .iter()
                .map(|(_, e)| format!("({e})"))
                .collect::<Vec<_>>()
                .join(", "),
            late,
            refs,
            types,
            stated,
            width: types.len() - refs.len(),
        };
        let (a, tys) = snail.late_row(&read, row)?;
        Ok(Some(
            a.iter()
                .zip(&tys)
                .map(|(d, &ty)| super::fill::value_of(d, ty))
                .collect(),
        ))
    }
}

/// What makes a query's rows a row at a time: its drawing items read late where it is one SELECT
/// whose other parts draw nothing, else the query made whole as its first row is reached.
fn making_of(snail: &Snail, question: &str) -> Result<Box<dyn Making>> {
    Ok(
        match super::change::late_items(&snail.catalog, question, true, true)? {
            Some(late) => Box::new(Late {
                late,
                base: None,
                at: 0,
            }),
            None => Box::new(Whole {
                question: question.to_string(),
                rows: None,
            }),
        },
    )
}

/// A recursion's rows a row at a time, as 18.6's recursive union hands each up as it is made: its
/// non-recursive term's, then each run of its recursive term over the rows of the run before it,
/// that term's draws read late on each of its rows.
struct Recursing {
    name: String,
    names: Vec<String>,
    types: Vec<Option<ColumnType>>,
    seed: Option<Box<dyn Making>>,
    /// The recursive term, its drawing items left out, read over each run's working table.
    term: super::change::Late,
    working: Vec<Vec<Value>>,
    made: Vec<Vec<Value>>,
    run: Option<(
        Vec<super::statement::Row>,
        Vec<ColumnType>,
        Vec<Option<ColumnType>>,
    )>,
    at: usize,
}

impl Making for Recursing {
    fn next(&mut self, snail: &Snail) -> Result<Option<Vec<Value>>> {
        loop {
            if let Some(seed) = self.seed.as_mut() {
                match seed.next(snail)? {
                    Some(row) => {
                        self.made.push(row.clone());
                        return Ok(Some(row));
                    }
                    None => {
                        self.seed = None;
                        self.working = std::mem::take(&mut self.made);
                        continue;
                    }
                }
            }
            if self.run.is_none() {
                if self.working.is_empty() {
                    return Ok(None);
                }
                let (question, _, _) = &self.term;
                let working = Pulled::new(
                    self.names.clone(),
                    self.types.clone(),
                    Box::new(Given(std::mem::take(&mut self.working).into_iter())),
                );
                let _held = holding(vec![(self.name.clone(), working)]);
                let (batch, _) = snail.answer(question, None)?;
                let types = super::change::answer_types(&batch)?;
                let stated = super::change::stated_types(&snail.catalog, question);
                self.run = Some((super::change::rows_of(&batch)?, types, stated));
                self.at = 0;
            }
            let (rows, types, stated) = self.run.as_ref().expect("a run made");
            let Some(row) = rows.get(self.at) else {
                self.run = None;
                self.working = std::mem::take(&mut self.made);
                continue;
            };
            self.at += 1;
            let (_, late, refs) = &self.term;
            let read = super::change::LateRead {
                list: late
                    .iter()
                    .map(|(_, e)| format!("({e})"))
                    .collect::<Vec<_>>()
                    .join(", "),
                late,
                refs,
                types,
                stated,
                width: types.len() - refs.len(),
            };
            let (a, tys) = snail.late_row(&read, row)?;
            let made: Vec<Value> = a
                .iter()
                .zip(tys.iter().zip(&self.types))
                .map(|(d, (&ty, want))| {
                    let v = super::fill::value_of(d, ty);
                    match want {
                        Some(w) if *w != ty && !v.is_null() => {
                            super::relations::coerce(v, *w, false)
                        }
                        _ => Ok(v),
                    }
                })
                .collect::<Result<_>>()?;
            self.made.push(made.clone());
            return Ok(Some(made));
        }
    }
}

/// The columns a query returns and their types, read with no row made and nothing drawn.
fn shape(snail: &Snail, question: &str) -> Result<(Vec<String>, Vec<Option<ColumnType>>)> {
    let _probing = super::sequences::probing();
    let (batch, _) = snail.answer(
        &format!("SELECT * FROM ({question}) AS \"*SELECT*\" LIMIT 0"),
        None,
    )?;
    // Each column's type as the question states it, where it does; else as its first row, read
    // drawing nothing, gives it, a column of no rows giving none.
    let stated = super::change::stated_types(&snail.catalog, question);
    let mut types = super::change::answer_types(&batch)?;
    if (0..types.len()).any(|k| stated.get(k).copied().flatten().is_none()) {
        let (first, _) = snail.answer(
            &format!("SELECT * FROM ({question}) AS \"*SELECT*\" LIMIT 1"),
            None,
        )?;
        if first.num_rows() > 0 {
            types = super::change::answer_types(&first)?;
        }
    }
    Ok((
        batch
            .schema()
            .fields()
            .iter()
            .map(|f| f.name().clone())
            .collect(),
        types
            .into_iter()
            .enumerate()
            .map(|(k, t)| Some(stated.get(k).copied().flatten().unwrap_or(t)))
            .collect(),
    ))
}

/// A WITH query a statement that draws holds for its parts, `before` the WITH queries ahead of it
/// in its WITH: a recursion of UNION ALL whose recursive term's draws stand in its items made a row
/// at a time; any other query as `making_of` makes it.
pub(super) fn step_of(
    snail: &Snail,
    cte: &sqlparser::ast::Cte,
    before: &[sqlparser::ast::Cte],
    recursive: bool,
) -> Result<Rc<Pulled>> {
    use sqlparser::ast::{SetExpr, SetOperator, SetQuantifier};
    let name = crate::catalog::ident(&cte.alias.name);
    let renames: Vec<String> = cte
        .alias
        .columns
        .iter()
        .map(|c| crate::catalog::ident(&c.name))
        .collect();
    let prefix = |body: &str, rec: bool| -> String {
        match before.is_empty() && !rec {
            true => body.to_string(),
            false => {
                let mut w = before.iter().map(ToString::to_string).collect::<Vec<_>>();
                if rec {
                    w.push(cte.to_string());
                }
                format!(
                    "WITH {}{} {body}",
                    if recursive { "RECURSIVE " } else { "" },
                    w.join(", ")
                )
            }
        }
    };
    let named = |shape: (Vec<String>, Vec<Option<ColumnType>>)| {
        let (mut names, types) = shape;
        for (n, r) in names.iter_mut().zip(&renames) {
            *n = r.clone();
        }
        (names, types)
    };
    let reads_itself = recursive && {
        let mut found = false;
        let _ = sqlparser::ast::visit_relations(&cte.query, |r| {
            found |= crate::catalog::object_name(r) == name;
            std::ops::ControlFlow::<()>::Continue(())
        });
        found
    };
    if reads_itself {
        if let SetExpr::SetOperation {
            op: SetOperator::Union,
            set_quantifier: SetQuantifier::All,
            left,
            right,
        } = cte.query.body.as_ref()
        {
            let seed = prefix(&left.to_string(), false);
            let term = prefix(&right.to_string(), false);
            if let Some(late) = super::change::late_items(&snail.catalog, &term, true, true)? {
                let (names, types) = named(shape(snail, &seed)?);
                // An untyped literal of the non-recursive term is text, as the recursion types it.
                let types = types
                    .into_iter()
                    .map(|t| t.or(Some(ColumnType::Text(None))))
                    .collect::<Vec<_>>();
                let making = Recursing {
                    name: name.clone(),
                    names: names.clone(),
                    types: types.clone(),
                    seed: Some(making_of(snail, &seed)?),
                    term: late,
                    working: Vec::new(),
                    made: Vec::new(),
                    run: None,
                    at: 0,
                };
                return Ok(Pulled::new(names, types, Box::new(making)));
            }
        }
        // Any other recursion made whole as its first row is reached.
        let whole = prefix(
            &format!("SELECT * FROM {}", super::relations::quote_name(&name)),
            true,
        );
        let (names, types) = named(shape(snail, &whole)?);
        let making = Whole {
            question: whole,
            rows: None,
        };
        return Ok(Pulled::new(names, types, Box::new(making)));
    }
    let question = prefix(&cte.query.to_string(), false);
    let (names, types) = named(shape(snail, &question)?);
    Ok(Pulled::new(names, types, making_of(snail, &question)?))
}

/// The WITH queries of a write a statement that draws holds across its parts: each one that
/// draws, of the WITH around the write and of an INSERT question's own, with the queries before it in
/// its WITH and whether that WITH is RECURSIVE.
pub(super) fn drawing_withs(
    sql: &str,
) -> Vec<(sqlparser::ast::Cte, Vec<sqlparser::ast::Cte>, bool)> {
    use sqlparser::ast::{SetExpr, Statement as Sql};
    let Ok(parsed) = super::image::parse_sql(sql) else {
        return Vec::new();
    };
    let mut withs: Vec<&sqlparser::ast::With> = Vec::new();
    let insert = match parsed.first() {
        Some(Sql::Query(q)) => {
            withs.extend(q.with.as_ref());
            match q.body.as_ref() {
                SetExpr::Insert(Sql::Insert(i)) => Some(i),
                _ => None,
            }
        }
        Some(Sql::Insert(i)) => Some(i),
        _ => None,
    };
    if let Some(insert) = insert {
        withs.extend(insert.source.as_ref().and_then(|s| s.with.as_ref()));
    }
    let draws = |q: &Query| {
        sqlparser::ast::visit_expressions(q, |e| match super::pipeline::draws(e) {
            true => std::ops::ControlFlow::Break(()),
            false => std::ops::ControlFlow::Continue(()),
        })
        .is_break()
    };
    let mut out = Vec::new();
    for w in withs {
        if w.cte_tables
            .iter()
            .any(|c| super::statement::writes_query(&c.query))
        {
            continue;
        }
        for (k, cte) in w.cte_tables.iter().enumerate() {
            if draws(&cte.query) {
                out.push((cte.clone(), w.cte_tables[..k].to_vec(), w.recursive));
            }
        }
    }
    out
}

/// Whether a question names a step its statement holds, which the pipeline reads.
pub(super) fn names_held(q: &Query) -> bool {
    let held: Vec<String> = HELD.with(|h| h.borrow().iter().map(|(n, _)| n.clone()).collect());
    !held.is_empty()
        && sqlparser::ast::visit_relations(q, |r| {
            match held.contains(&crate::catalog::object_name(r)) {
                true => std::ops::ControlFlow::Break(()),
                false => std::ops::ControlFlow::Continue(()),
            }
        })
        .is_break()
}
