//! A partial index's predicate: read as a question's WHERE on its table alone, it says which rows the
//! strand holds, routed there at the write, and whether a question's conditions imply it, so that the
//! strand serves the question. And an index's key on an expression, read as the column its strand
//! keeps it in.

use super::question::{self, Cond, Side, TextCond};
use super::statement::{Datum, Row};
use crate::catalog::{Catalog, Column, ColumnType, Generated, Order, Shape, Table};
use crate::places::month_of;
use crate::values::Values;
use crate::write::Rows;
use crate::{Error, Result};
use sqlparser::ast::Expr;
use std::ops::Bound::{self, Excluded, Included, Unbounded};
use std::ops::ControlFlow;

/// The rows a partial strand holds, as conditions on its table's columns.
#[derive(Clone, Debug)]
pub(crate) struct Predicate {
    side: Side,
}

impl Predicate {
    /// A predicate as written, read as the question path reads a WHERE on `table` alone: comparisons
    /// of a column with a value, ranges, IS NULL and IS NOT NULL, the truth tests.
    pub(crate) fn read(catalog: &Catalog, table: &Table, predicate: &str) -> Result<Predicate> {
        let folded = folded(catalog, predicate)?;
        let predicate = folded.as_deref().unwrap_or(predicate);
        let q = question::parse(
            catalog,
            &format!("SELECT count(*) FROM {} WHERE {predicate}", crate::path::spelled(&table.name)),
        )?;
        match q.sides.as_slice() {
            [side] if !side.ops.is_empty() => Err(Error::new(
                "a condition by an operator a GiST or SP-GiST strand answers, or by a pattern, is not \
                 read in a predicate",
            )),
            [side] if q.meets.is_empty() && q.after.is_empty() => {
                Ok(Predicate { side: side.clone() })
            }
            _ => Err(Error::new("a predicate reads its own table alone")),
        }
    }

    /// The predicate of an order, where its index has one.
    pub(crate) fn of(catalog: &Catalog, table: &Table, order: &Order) -> Result<Option<Predicate>> {
        order
            .predicate
            .as_deref()
            .map(|p| Predicate::read(catalog, table, p))
            .transpose()
    }

    /// The columns it reads, each once, in the table's order.
    pub(crate) fn columns(&self) -> Vec<usize> {
        let mut out: Vec<usize> = self
            .side
            .conds
            .iter()
            .map(|c| super::walk::s_column(c.shape))
            .chain(self.side.texts.iter().map(|t| t.column))
            .chain(self.side.nulls.iter().map(|n| n.0))
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Whether a row whose column `c` is `value(c)`, row `i` of the values given, passes it.
    fn admits_by<'v>(&self, table: &Table, value: &dyn Fn(usize) -> (&'v Values, usize)) -> bool {
        if self.side.empty {
            return false;
        }
        let conds = self.side.conds.iter().all(|c| {
            let (v, i) = value(super::walk::s_column(c.shape));
            let x = match c.shape {
                Shape::MonthUtc(_) => v.int(i).and_then(month_of).map(i128::from),
                Shape::Scaled(_, k) => v
                    .int(i)
                    .map(|x| i128::from(crate::places::scaled_key(x, k))),
                _ => v.wide(i),
            };
            c.holds(x)
        });
        let texts = self.side.texts.iter().all(|t| {
            let (v, i) = value(t.column);
            let column = &table.columns[t.column];
            let Ok(coll) = column.orderer() else {
                return false;
            };
            v.text_value(i)
                .is_some_and(|x| t.holds(&crate::strings::column_key(column.ty, coll, x.data())))
        });
        let nulls = self.side.nulls.iter().all(|&(c, null)| {
            let (v, i) = value(c);
            v.is_null(i) == null
        });
        conds && texts && nulls
    }

    /// Whether row `r` of rows given column by column passes it.
    pub(crate) fn admits_at(&self, table: &Table, rows: &Rows, r: usize) -> bool {
        self.admits_by(table, &|c| (&rows.columns[c], r))
    }

    /// Whether a row a statement writes passes it.
    pub(crate) fn admits(&self, table: &Table, row: &Row) -> bool {
        let one: Vec<Values> = table
            .columns
            .iter()
            .zip(row)
            .map(|(col, d)| one_value(col.ty, d))
            .collect();
        self.admits_by(table, &|c| (&one[c], 0))
    }

    /// Whether every row it keeps, `p` keeps.
    pub(crate) fn implies(&self, p: &Predicate) -> bool {
        p.implied_by(&self.side)
    }

    /// Whether every row a question's conditions keep passes it: each of its conditions is implied
    /// by one of the question's on the same column, a range within its range, a NULL kept only where
    /// it keeps one.
    pub(crate) fn implied_by(&self, q: &Side) -> bool {
        if q.empty {
            return true;
        }
        if self.side.empty {
            return false;
        }
        let conds = self.side.conds.iter().all(|p| {
            q.conds
                .iter()
                .any(|c| c.shape == p.shape && cond_within(c, p))
        });
        let texts = self.side.texts.iter().all(|p| {
            q.texts
                .iter()
                .any(|t| t.column == p.column && text_within(t, p))
        });
        // IS NOT NULL is implied by any comparison of the column, which no NULL passes.
        let nulls = self.side.nulls.iter().all(|&(c, null)| {
            q.nulls.contains(&(c, null))
                || (!null
                    && (q
                        .conds
                        .iter()
                        .any(|x| super::walk::s_column(x.shape) == c && !x.nulls)
                        || q.texts.iter().any(|t| t.column == c)))
        });
        conds && texts && nulls
    }
}

/// A row's value of a column, as one value of that column's kind.
/// A predicate with each part that reads no column and is no value as written (a call, an operator
/// over values) written as the value it gives, as 18.6's planner folds an index predicate's
/// constants before it reads it; refused, as 18.6 refuses it, where such a part may give another
/// value another time. None where no part moved.
fn folded(catalog: &Catalog, predicate: &str) -> Result<Option<String>> {
    use sqlparser::ast::{Expr, UnaryOperator, VisitMut, VisitorMut};
    use std::ops::ControlFlow;
    fn written_value(e: &Expr) -> bool {
        match e {
            Expr::Value(_) | Expr::TypedString(_) => true,
            Expr::Nested(x)
            | Expr::Cast { expr: x, .. }
            | Expr::UnaryOp {
                op: UnaryOperator::Minus | UnaryOperator::Plus,
                expr: x,
            } => written_value(x),
            _ => false,
        }
    }
    struct Folding<'c> {
        catalog: &'c Catalog,
        moved: bool,
        failed: Option<Error>,
    }
    impl Folding<'_> {
        fn fold(&mut self, e: &mut Expr) -> Result<()> {
            let release = self.catalog.release;
            let _own = super::own::holding(self.catalog);
            let types = super::pipeline::typed_on(e, &[], release)?;
            let type_of = |x: &Expr| types.get(&(x as *const Expr)).copied();
            if !super::own::immutable(e, &type_of, release) {
                return Err(Error::coded(
                    "42P17",
                    "functions in index predicate must be marked IMMUTABLE",
                ));
            }
            let Some(ty) = type_of(e) else {
                return Ok(());
            };
            let casings = super::pipeline::Casings::of_file(
                self.catalog.monetary,
                self.catalog.text_search,
            );
            let v = super::pipeline::eval_reading(e, None, release, &casings, &types)?;
            *e = super::own::constant(&v, ty)?;
            self.moved = true;
            Ok(())
        }
    }
    impl VisitorMut for Folding<'_> {
        type Break = ();
        fn pre_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
            let mut read = Vec::new();
            super::pipeline::columns_read(e, &mut read);
            let mut queries = Vec::new();
            super::pipeline::subqueries_in(e, &mut queries);
            if read.is_empty() && queries.is_empty() && !written_value(e) {
                if let Err(why) = self.fold(e) {
                    self.failed = Some(why);
                    return ControlFlow::Break(());
                }
            }
            ControlFlow::Continue(())
        }
    }
    let mut e = super::image::parse_expr(predicate)?;
    let mut folding = Folding {
        catalog,
        moved: false,
        failed: None,
    };
    let _ = e.visit(&mut folding);
    if let Some(why) = folding.failed {
        return Err(why);
    }
    Ok(folding.moved.then(|| e.to_string()))
}

/// An index's key that is an expression of its table's columns, or one its predicate compares
/// where `in_predicate`, read as 18.6's DefineIndex reads it: no subquery, aggregate, window or
/// set-returning call, each refused in its words; typed over the table's own columns; nothing
/// called but what is immutable. The column named `name` a strand keeps it in, past the table's
/// own, its value computed at each write as a stored generation's is, under the collation the
/// expression takes.
pub(crate) fn keyed(
    catalog: &Catalog,
    table: &str,
    e: &Expr,
    name: &str,
    in_predicate: bool,
) -> Result<Column> {
    let words = match in_predicate {
        true => ("index predicate", "index predicates"),
        false => ("index expression", "index expressions"),
    };
    keyed_as(catalog, table, e, name, words)
}

/// `keyed`, its refusals naming what it is in `words`: one, then many. Typed over the catalog's
/// own functions and row types, as they stand where the expression is declared.
pub(crate) fn keyed_as(
    catalog: &Catalog,
    table: &str,
    e: &Expr,
    name: &str,
    (one, many): (&str, &str),
) -> Result<Column> {
    use super::collate::{collatable, Carried, Deriving, DEFAULT};
    let _functions = super::own::holding(catalog);
    let _rows = super::handed::rows_of(catalog);
    let table = catalog
        .table(table)
        .ok_or_else(|| Error::new(format!("relation \"{table}\" does not exist")))?;
    let mut why = None;
    let _ = sqlparser::ast::visit_expressions(e, |x| {
        let found = match x {
            Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } => {
                Some(("0A000", format!("cannot use subquery in {one}")))
            }
            Expr::Function(g) if g.over.is_some() => {
                Some(("42P20", format!("window functions are not allowed in {many}")))
            }
            Expr::Function(g) => {
                let n = crate::catalog::object_name(&g.name);
                let n = n.strip_prefix("pg_catalog.").unwrap_or(&n);
                if super::pipeline::is_aggregate(n) {
                    Some(("42803", format!("aggregate functions are not allowed in {many}")))
                } else if super::pipeline::is_set_returning(n)
                    || super::own::returns_set(n, catalog.release)
                {
                    Some(("0A000", format!("set-returning functions are not allowed in {many}")))
                } else {
                    None
                }
            }
            _ => None,
        };
        match found {
            Some(w) => {
                why = Some(w);
                ControlFlow::Break(())
            }
            None => ControlFlow::Continue(()),
        }
    });
    if let Some((code, w)) = why {
        return Err(Error::coded(code, w));
    }
    // Its columns, calls, operators, casts and literals read as PostgreSQL's parse analysis reads
    // them, each refusal in its words, and the type it gives.
    let analyzed = {
        let _named = crate::oids::named(catalog.oids.clone());
        let cat = crate::deparse::cat::Cat::of(catalog);
        let a = crate::deparse::analyze::Analyzer {
            cat: &cat,
            columns: crate::deparse::columns_of(&cat, table),
            value: None,
            scope: None,
        };
        let node = a.expr(e).map_err(|why| {
            let w = why.to_string();
            let column = w
                .strip_prefix("column \"")
                .and_then(|rest| rest.split_once("\" does not exist"))
                .map(|(c, _)| c.to_string());
            match column {
                Some(c) => Error::coded("42703", format!("column \"{c}\" does not exist")),
                None if w.starts_with("function ") && w.ends_with(" does not exist") => {
                    Error::coded("42883", format!("{w}{}", crate::error::NO_FUNCTION))
                }
                None => why,
            }
        })?;
        crate::deparse::params::type_names(catalog, &[node.ty()]).pop()
    };
    let _own = super::own::holding(catalog);
    let own = table.own_columns();
    let columns: Vec<(Option<String>, String, Option<ColumnType>)> =
        own.iter().map(|c| (None, c.name.clone(), Some(c.ty))).collect();
    let types = super::pipeline::typed_on(e, &columns, catalog.release)?;
    let type_of = |x: &Expr| types.get(&(x as *const Expr)).copied();
    let ty = match (type_of(e), analyzed) {
        (Some(t), _) => t,
        (None, Some(n)) => super::handed::type_named(&n)?,
        (None, None) => return Err(Error::new(format!("{e}: no type is read for it"))),
    };
    if !super::own::immutable(e, &type_of, catalog.release) {
        return Err(Error::coded(
            "42P17",
            format!("functions in {one} must be marked IMMUTABLE"),
        ));
    }
    let carried: Vec<(Option<String>, String, Carried)> = own
        .iter()
        .map(|c| {
            let held = match (&c.collation, c.ty) {
                (Some(n), t) if collatable(t) => Carried::Named(super::collate::named(n)),
                (_, ColumnType::Name) => Carried::Named("C".into()),
                (_, t) if collatable(t) => Carried::Named(DEFAULT.into()),
                _ => Carried::None,
            };
            (None, c.name.clone(), held)
        })
        .collect();
    let mut deriving = Deriving {
        columns: &carried,
        types: &types,
        nodes: Default::default(),
    };
    let collation = match deriving.derive(e)?.carried(collatable(ty)) {
        Carried::Named(c) if c != DEFAULT => Some(c),
        Carried::Unsettled => {
            return Err(Error::coded(
                "42P22",
                "could not determine which collation to use for index expression",
            ))
        }
        _ => None,
    };
    let library = collation
        .as_deref()
        .and_then(|c| crate::catalog::library_spec(c, &catalog.collations));
    Ok(Column {
        name: name.to_string(),
        ty,
        not_null: false,
        default: None,
        generated: Some(Generated {
            expr: e.clone(),
            stored: true,
        }),
        identity: None,
        collation,
        domain: None,
        library,
        dims: 0,
    })
}

/// The expressions of its table's columns a partial index's predicate compares, each once: a side
/// of a comparison, of IS [NOT] NULL or a truth test, of BETWEEN, of IN or of LIKE, that is no
/// column alone and reads one, and an IS JSON whole, read as its truth, under AND, OR and NOT.
pub(crate) fn compared(predicate: &Expr) -> Vec<Expr> {
    use sqlparser::ast::{BinaryOperator as B, UnaryOperator};
    fn side(e: &Expr, out: &mut Vec<Expr>) {
        let mut e = e;
        while let Expr::Nested(x) = e {
            e = x;
        }
        if matches!(e, Expr::Identifier(_) | Expr::CompoundIdentifier(_)) {
            return;
        }
        let mut read = Vec::new();
        super::pipeline::columns_read(e, &mut read);
        if !read.is_empty() && !out.contains(e) {
            out.push(e.clone());
        }
    }
    fn walk(p: &Expr, out: &mut Vec<Expr>) {
        match p {
            Expr::Nested(x)
            | Expr::UnaryOp {
                op: UnaryOperator::Not,
                expr: x,
            } => walk(x, out),
            Expr::BinaryOp {
                left,
                op: B::And | B::Or,
                right,
            } => {
                walk(left, out);
                walk(right, out);
            }
            Expr::BinaryOp {
                left,
                op: B::Eq | B::NotEq | B::Lt | B::LtEq | B::Gt | B::GtEq,
                right,
            } => {
                side(left, out);
                side(right, out);
            }
            Expr::IsNull(x)
            | Expr::IsNotNull(x)
            | Expr::IsTrue(x)
            | Expr::IsNotTrue(x)
            | Expr::IsFalse(x)
            | Expr::IsNotFalse(x)
            | Expr::IsUnknown(x)
            | Expr::IsNotUnknown(x)
            | Expr::Between { expr: x, .. }
            | Expr::InList { expr: x, .. }
            | Expr::Like { expr: x, .. }
            | Expr::ILike { expr: x, .. } => side(x, out),
            Expr::IsJson { .. } => side(p, out),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(predicate, &mut out);
    out
}

fn one_value(ty: ColumnType, d: &Datum) -> Values {
    let mut v = Values::new(ty);
    match d {
        Datum::Null => v.push_null(),
        d => super::change::push(&mut v, d),
    }
    v
}

/// Whether every value `c` keeps, `p` keeps.
fn cond_within(c: &Cond, p: &Cond) -> bool {
    if c.nulls && !p.nulls {
        return false;
    }
    if c.kept.lo > c.kept.hi {
        return true;
    }
    c.kept.lo >= p.kept.lo
        && c.kept.hi <= p.kept.hi
        && p.except
            .iter()
            .all(|x| !c.kept.holds(*x) || c.except.contains(x))
        && p.gaps
            .iter()
            .all(|g| g.hi < c.kept.lo || c.kept.hi < g.lo || c.gap_holds(g.lo, g.hi))
}

/// Whether a lower bound `a` keeps no value `b` leaves out: `a` at or above `b`.
fn lower_within(a: &Bound<Vec<u8>>, b: &Bound<Vec<u8>>) -> bool {
    match (a, b) {
        (_, Unbounded) => true,
        (Unbounded, _) => false,
        (Included(x), Included(y)) | (Excluded(x), Excluded(y)) | (Excluded(x), Included(y)) => {
            x >= y
        }
        (Included(x), Excluded(y)) => x > y,
    }
}

/// Whether an upper bound `a` keeps no value `b` leaves out: `a` at or below `b`.
fn upper_within(a: &Bound<Vec<u8>>, b: &Bound<Vec<u8>>) -> bool {
    match (a, b) {
        (_, Unbounded) => true,
        (Unbounded, _) => false,
        (Included(x), Included(y)) | (Excluded(x), Excluded(y)) | (Excluded(x), Included(y)) => {
            x <= y
        }
        (Included(x), Excluded(y)) => x < y,
    }
}

/// Whether every value `t` keeps, `p` keeps.
fn text_within(t: &TextCond, p: &TextCond) -> bool {
    lower_within(&t.lo, &p.lo)
        && upper_within(&t.hi, &p.hi)
        && p.except.iter().all(|x| !t.holds(x) || t.except.contains(x))
        && p.gaps.iter().all(|g| t.gaps.contains(g))
}
