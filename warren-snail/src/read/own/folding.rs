//! An aggregate of the file's folded as 18.6's nodeAgg folds an ordinary one: its state from its
//! initial value, its transition function called with the state and each row's arguments, a
//! strict one passing over a row with a NULL argument and taking the first row's argument as the
//! state where it has no initial value, then its final function called with the state, a strict
//! one answering NULL for a NULL state.

use super::super::pipeline::{Casings, Frame, Value};
use super::super::relations::Reads;
use super::super::typed::Types;
use crate::catalog::{AggregateFunction, ColumnType, Function};
use crate::{Error, Result};
use sqlparser::ast::Expr;

/// A call of one of an aggregate's functions, typed over its parameters `$1`, `$2` and on.
struct Called {
    expr: Expr,
    types: Types,
    strict: bool,
    arity: usize,
    /// The support function of pg_catalog's it runs as 18.6 runs it, in place of the expression.
    native: Option<String>,
}

/// An aggregate of the file's made ready to fold.
pub(crate) struct Folding {
    name: String,
    stype: ColumnType,
    returns: ColumnType,
    step: Called,
    last: Option<Called>,
    /// Its state's first value; none for NULL, where a strict transition function takes the first
    /// row's argument as the state.
    init: Option<Value>,
    release: u8,
}

impl std::fmt::Debug for Folding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.name)
    }
}

/// An aggregate's state over a group so far: its value, and whether no row has given it one yet
/// where it had no first value.
#[derive(Clone, Debug)]
pub(crate) struct State {
    value: Value,
    empty: bool,
}

/// A value written as text read as a type's input function reads it.
fn input(text: &str, ty: ColumnType, release: u8) -> Result<Value> {
    let e = super::super::image::parse_expr(&format!("CAST('{}' AS {})", text.replace('\'', "''"), ty.pg_name()))?;
    let types = super::super::pipeline::typed_on(&e, &[], release)?;
    ran(&Called { expr: e, types, strict: false, arity: 0, native: None }, &[], 0, release, None)
}

/// A state's first value read as CREATE AGGREGATE reads it: refused where the type's input
/// function refuses it.
pub(crate) fn input_checked(text: &str, ty: ColumnType, release: u8) -> Result<()> {
    input(text, ty, release).map(|_| ())
}

/// One call on its parameters' values, a body that reads relations asking `reads`, the round's.
fn ran(c: &Called, row: &[Value], now: i64, release: u8, reads: Option<&dyn Reads>) -> Result<Value> {
    if let Some(own) = &c.native {
        return super::super::calls::float8_support(own, row, true)?
            .ok_or_else(|| Error::new(format!("pg_catalog.{own} is not read")));
    }
    let casings = Casings::default();
    let frame = Frame {
        found: Default::default(),
        columns: (1..=c.arity).map(|n| (None, format!("${n}"))).collect(),
        params: &[],
        release,
        casings: &casings,
        types: &c.types,
        now,
        subqueries: None,
        reads,
        below: None,
    };
    super::super::pipeline::eval(&c.expr, row, &frame, &super::super::pipeline::computed_none())
}

/// A call of a function an aggregate names, over `$1` and on in the types it takes: the file's by
/// its name, pg_catalog's by the operator it is the function of where it is one, else by its
/// name; with whether it is strict.
fn called(g: &AggregateFunction, functions: &[Function], release: u8) -> Result<Called> {
    let (name, args) = g;
    let params: Vec<String> = (1..=args.len()).map(|n| format!("\"${n}\"")).collect();
    let (text, strict) = match name.strip_prefix("pg_catalog.") {
        Some(own) => {
            let joined = args.iter().map(|t| t.pg_name()).collect::<Vec<_>>().join(",");
            let oid = crate::regs::reg_parse(
                crate::regs::RegKind::Procedure,
                &format!("pg_catalog.{own}({joined})"),
                release,
            )?;
            let c = super::carried(release);
            let strict = c.by_oid.get(&oid).is_none_or(|p| p.strict);
            let operator = c
                .operators
                .iter()
                .filter(|(_, all)| all.iter().any(|(_, _, f)| *f == oid))
                .map(|(n, _)| n.clone())
                .min();
            let text = match (operator, params.as_slice()) {
                (Some(op), [l, r]) => format!("({l} {op} {r})"),
                (Some(op), [x]) => format!("({op} {x})"),
                // A support function no operator calls, as the expression it is.
                (None, [x]) if own == "int4inc" => format!("({x} + 1)"),
                (None, [x]) if own == "int8inc" => format!("({x} + 1::int8)"),
                (None, p) if super::super::calls::is_float8_support(own) => {
                    let expr = Expr::Value(sqlparser::ast::Value::Null.into());
                    return Ok(Called {
                        types: super::super::pipeline::typed_on(&expr, &[], release)?,
                        expr,
                        strict,
                        arity: p.len(),
                        native: Some(own.to_string()),
                    });
                }
                (None, p) => format!("pg_catalog.{own}({})", p.join(", ")),
                _ => format!("pg_catalog.{own}({})", params.join(", ")),
            };
            (text, strict)
        }
        None => {
            let f = functions
                .iter()
                .find(|f| crate::oids::full(&f.name) == crate::oids::full(name) && f.args == *args);
            let quoted: Vec<String> = name.split('.').map(|p| format!("\"{p}\"")).collect();
            (format!("{}({})", quoted.join("."), params.join(", ")), f.is_none_or(|f| f.strict))
        }
    };
    let expr = super::super::image::parse_expr(&text)?;
    let columns: Vec<(Option<String>, String, Option<ColumnType>)> = args
        .iter()
        .enumerate()
        .map(|(i, t)| (None, format!("${}", i + 1), Some(*t)))
        .collect();
    let types = super::super::pipeline::typed_on(&expr, &columns, release)?;
    Ok(Called {
        expr,
        types,
        strict,
        arity: args.len(),
        native: None,
    })
}

impl Folding {
    /// An aggregate of the file's made ready: its calls typed with the file's functions held.
    pub(super) fn made(f: &Function, functions: &[Function], release: u8) -> Result<Option<Folding>> {
        let Some(a) = &f.aggregate else {
            return Ok(None);
        };
        let init = match &a.initcond {
            Some(t) => Some(input(t, a.stype, release)?),
            None => None,
        };
        Ok(Some(Folding {
            name: f.name.clone(),
            stype: a.stype,
            returns: f.returns,
            step: called(&a.transfn, functions, release)?,
            last: a.finalfn.as_ref().map(|g| called(g, functions, release)).transpose()?,
            init,
            release,
        }))
    }

    /// A group's state before its first row.
    pub(crate) fn start(&self) -> State {
        State {
            value: self.init.clone().unwrap_or(Value::Null),
            empty: self.init.is_none(),
        }
    }

    /// One row's arguments folded into the state, in the round `reads` reads.
    pub(in crate::read) fn add(&self, s: &mut State, args: &[Value], now: i64, reads: Option<&dyn Reads>) -> Result<()> {
        if self.step.strict {
            if args.iter().any(Value::is_null) {
                return Ok(());
            }
            if s.empty {
                let first = args.first().cloned().ok_or_else(|| Error::new("no argument"))?;
                s.value = super::super::handed::fitted(first, self.stype, false)?;
                s.empty = false;
                return Ok(());
            }
            if s.value.is_null() {
                return Ok(());
            }
        }
        let mut row = Vec::with_capacity(args.len() + 1);
        row.push(s.value.clone());
        row.extend(args.iter().cloned());
        let v = ran(&self.step, &row, now, self.release, reads)?;
        s.value = super::super::handed::fitted(v, self.stype, false)?;
        s.empty = false;
        Ok(())
    }

    /// The aggregate's value over the rows folded, in the round `reads` reads.
    pub(in crate::read) fn value(&self, s: &State, now: i64, reads: Option<&dyn Reads>) -> Result<Value> {
        match &self.last {
            None => Ok(s.value.clone()),
            Some(l) if l.strict && s.value.is_null() => Ok(Value::Null),
            Some(l) => {
                let v = ran(l, std::slice::from_ref(&s.value), now, self.release, reads)?;
                super::super::handed::fitted(v, self.returns, false)
            }
        }
    }
}
