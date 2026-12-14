//! Windows over a relation held whole, on any order: each call's rows cut into its partitions, each
//! partition sorted on the window's own ORDER BY, its peers the rows equal on every item, and its
//! frame carried along it, as PostgreSQL's WindowAgg reads them (`nodeWindowAgg.c`,
//! `windowfuncs.c`); and before a step is read, each named window written into the calls that name
//! it, as PostgreSQL's parser merges them (`transformWindowDefinitions`).

use super::{
    args, column_of, columns_read, compare, computed_none, eval, function_name, grouped_key, ident,
    is_aggregate, is_count_star, key_under, kind_name, naming, Acc, Computed, Folds, Frame, Key,
    Relation, Value,
};
use crate::read::held::Columns;
use crate::read::spill::{row_width, Cursor, Run, Tape, CHUNK};
use crate::catalog::{Casing, ColumnType};
use crate::{Error, Result};
use sqlparser::ast::{
    BinaryOperator, Expr, FunctionArg, FunctionArgExpr, FunctionArgumentClause, FunctionArguments,
    Ident, NamedWindowExpr, NullTreatment, OrderByExpr, OrderByKind, Query, Select,
    SelectItem, SetExpr, TableFactor, WindowFrameBound, WindowFrameUnits, WindowSpec, WindowType,
};
use std::cmp::Ordering;
use std::collections::HashMap;

use super::super::spelled::EXCLUDED;

/// The rows a frame leaves out around the current row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Exclusion {
    NoOthers,
    CurrentRow,
    Group,
    Ties,
}

/// The window a spec names, and the exclusion its frame carries in its name (`spelled::EXCLUDED`).
fn named(spec: &WindowSpec) -> (Option<String>, Exclusion) {
    let Some(i) = &spec.window_name else {
        return (None, Exclusion::NoOthers);
    };
    let Some(rest) = i.value.strip_prefix(EXCLUDED) else {
        return (Some(ident(i)), Exclusion::NoOthers);
    };
    let (kind, name) = rest.split_once(EXCLUDED).unwrap_or((rest, ""));
    let exclusion = match kind {
        "current row" => Exclusion::CurrentRow,
        "group" => Exclusion::Group,
        "ties" => Exclusion::Ties,
        _ => Exclusion::NoOthers,
    };
    ((!name.is_empty()).then(|| name.to_string()), exclusion)
}

/// The name a spec carries for its exclusion alone, where it has one.
fn marked(exclusion: Exclusion) -> Option<Ident> {
    let kind = match exclusion {
        Exclusion::NoOthers => return None,
        Exclusion::CurrentRow => "current row",
        Exclusion::Group => "group",
        Exclusion::Ties => "ties",
    };
    Some(Ident::with_quote(
        '"',
        format!("{EXCLUDED}{kind}{EXCLUDED}"),
    ))
}

/// A question with each window its calls name written into them: `OVER w` the definition itself,
/// `OVER (w ORDER BY …)` the definition's partitions with the call's order and frame; each SELECT's
/// WINDOW clause then dropped.
pub(in crate::read) fn written(q: &Query) -> Result<Query> {
    let mut q = q.clone();
    query(&mut q)?;
    Ok(q)
}

fn query(q: &mut Query) -> Result<()> {
    if let Some(w) = &mut q.with {
        for c in &mut w.cte_tables {
            query(&mut c.query)?;
        }
    }
    let defined = match q.body.as_mut() {
        SetExpr::Select(s) => select(s)?,
        other => {
            set_expr(other)?;
            HashMap::new()
        }
    };
    if let Some(OrderByKind::Expressions(os)) = q.order_by.as_mut().map(|o| &mut o.kind) {
        for o in os {
            expr(&mut o.expr, &defined)?;
        }
    }
    Ok(())
}

fn set_expr(s: &mut SetExpr) -> Result<()> {
    match s {
        SetExpr::Select(s) => {
            select(s)?;
        }
        SetExpr::Query(q) => query(q)?,
        SetExpr::SetOperation { left, right, .. } => {
            set_expr(left)?;
            set_expr(right)?;
        }
        _ => {}
    }
    Ok(())
}

/// A SELECT's windows written into its calls, and the windows it defines.
fn select(s: &mut Select) -> Result<HashMap<String, WindowSpec>> {
    let mut defined: HashMap<String, WindowSpec> = HashMap::new();
    for d in &s.named_window {
        let name = ident(&d.0);
        if defined.contains_key(&name) {
            return Err(Error::new(format!("window \"{name}\" is already defined")));
        }
        let spec = match &d.1 {
            NamedWindowExpr::WindowSpec(w) => merged(w, &defined, false)?,
            NamedWindowExpr::NamedWindow(r) => {
                return Err(Error::new(format!("syntax error at or near \"{r}\"")))
            }
        };
        defined.insert(name, spec);
    }
    for item in &mut s.projection {
        if let SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } = item {
            expr(e, &defined)?;
        }
    }
    for e in s.selection.iter_mut().chain(s.having.iter_mut()) {
        expr(e, &defined)?;
    }
    for t in &mut s.from {
        for f in std::iter::once(&mut t.relation).chain(t.joins.iter_mut().map(|j| &mut j.relation))
        {
            if let TableFactor::Derived { subquery, .. } = f {
                query(subquery)?;
            }
        }
    }
    s.named_window.clear();
    Ok(defined)
}

/// A spec with the window it names merged in, as PostgreSQL merges them; `over` where it is an
/// OVER clause's, not a WINDOW clause's.
fn merged(w: &WindowSpec, defined: &HashMap<String, WindowSpec>, over: bool) -> Result<WindowSpec> {
    let (name, exclusion) = named(w);
    let Some(name) = name else {
        return Ok(w.clone());
    };
    let Some(r) = defined.get(&name) else {
        return Err(Error::new(format!("window \"{name}\" does not exist")));
    };
    if !w.partition_by.is_empty() {
        return Err(Error::new(format!(
            "cannot override PARTITION BY clause of window \"{name}\""
        )));
    }
    if !w.order_by.is_empty() && !r.order_by.is_empty() {
        return Err(Error::new(format!(
            "cannot override ORDER BY clause of window \"{name}\""
        )));
    }
    if r.window_frame.is_some() {
        return Err(Error::new(format!(
            "cannot copy window \"{name}\" because it has a frame clause{}",
            match over {
                true => "\nHINT:  Omit the parentheses in this OVER clause.",
                false => "",
            }
        )));
    }
    Ok(WindowSpec {
        window_name: marked(exclusion),
        partition_by: r.partition_by.clone(),
        order_by: match w.order_by.is_empty() {
            true => r.order_by.clone(),
            false => w.order_by.clone(),
        },
        window_frame: w.window_frame.clone(),
    })
}

/// Each window call inside `e` with the window it names written in.
fn expr(e: &mut Expr, defined: &HashMap<String, WindowSpec>) -> Result<()> {
    let each = |x: &mut Expr| expr(x, defined);
    match e {
        Expr::Function(f) => {
            match &f.over {
                Some(WindowType::NamedWindow(n)) => {
                    let name = ident(n);
                    let spec = defined
                        .get(&name)
                        .cloned()
                        .ok_or_else(|| Error::new(format!("window \"{name}\" does not exist")))?;
                    f.over = Some(WindowType::WindowSpec(spec));
                }
                Some(WindowType::WindowSpec(w)) => {
                    f.over = Some(WindowType::WindowSpec(merged(w, defined, true)?));
                }
                None => {}
            }
            if let FunctionArguments::List(l) = &mut f.args {
                for a in &mut l.args {
                    if let FunctionArg::Unnamed(FunctionArgExpr::Expr(x))
                    | FunctionArg::Named {
                        arg: FunctionArgExpr::Expr(x),
                        ..
                    } = a
                    {
                        each(x)?;
                    }
                }
            }
        }
        Expr::BinaryOp { left, right, .. }
        | Expr::IsDistinctFrom(left, right)
        | Expr::IsNotDistinctFrom(left, right) => {
            each(left)?;
            each(right)?;
        }
        Expr::UnaryOp { expr: x, .. }
        | Expr::Nested(x)
        | Expr::Cast { expr: x, .. }
        | Expr::Collate { expr: x, .. }
        | Expr::IsNull(x)
        | Expr::IsNotNull(x)
        | Expr::IsTrue(x)
        | Expr::IsFalse(x)
        | Expr::IsNotTrue(x)
        | Expr::IsNotFalse(x)
        | Expr::IsUnknown(x)
        | Expr::IsNotUnknown(x)
        | Expr::IsNormalized { expr: x, .. }
        | Expr::IsJson { expr: x, .. }
        | Expr::Extract { expr: x, .. } => each(x)?,
        Expr::InList { expr: x, list, .. } => {
            each(x)?;
            for y in list {
                each(y)?;
            }
        }
        Expr::Case {
            operand,
            conditions,
            else_result,
            ..
        } => {
            if let Some(x) = operand {
                each(x)?;
            }
            for c in conditions {
                each(&mut c.condition)?;
                each(&mut c.result)?;
            }
            if let Some(x) = else_result {
                each(x)?;
            }
        }
        Expr::Tuple(xs) => {
            for x in xs {
                each(x)?;
            }
        }
        Expr::Subquery(q) | Expr::Exists { subquery: q, .. } => query(q)?,
        Expr::InSubquery {
            expr: x, subquery, ..
        } => {
            each(x)?;
            query(subquery)?;
        }
        _ => {}
    }
    Ok(())
}

/// Each window call refused where PostgreSQL's parser refuses it, before any row: its frame's
/// bounds, a FILTER, DISTINCT or ORDER BY it cannot take, RESPECT or IGNORE NULLS where its release
/// has none or the function takes none, GROUPS with no ORDER BY, and a RANGE offset its ORDER BY
/// cannot be stepped by.
pub(super) fn checked(
    calls: &[&Expr],
    items: &[&Expr],
    typing: &mut super::super::typed::Typing,
    release: u8,
) -> Result<()> {
    for &call in calls {
        let Expr::Function(f) = call else {
            continue;
        };
        // A plain function over a window: refused where its call is typed.
        if super::super::own::plain_called(f, &function_name(f), release) {
            typing.type_of(call)?;
        }
        let spec = match &f.over {
            Some(WindowType::WindowSpec(s)) => s,
            _ => {
                return Err(Error::new(format!(
                    "{call}: a named window is not read here"
                )))
            }
        };
        if let (Some(name), _) = named(spec) {
            return Err(Error::new(format!("window \"{name}\" does not exist")));
        }
        if let Some(fr) = &spec.window_frame {
            use WindowFrameBound as B;
            match (&fr.start_bound, &fr.end_bound) {
                (B::Following(None), _) => {
                    return Err(Error::new("frame start cannot be UNBOUNDED FOLLOWING"))
                }
                (B::Following(Some(_)), None) => {
                    return Err(Error::new(
                        "frame starting from following row cannot end with current row",
                    ))
                }
                (_, Some(B::Preceding(None))) => {
                    return Err(Error::new("frame end cannot be UNBOUNDED PRECEDING"))
                }
                (B::CurrentRow, Some(B::Preceding(Some(_)))) => {
                    return Err(Error::new(
                        "frame starting from current row cannot have preceding rows",
                    ))
                }
                (B::Following(Some(_)), Some(B::Preceding(Some(_)) | B::CurrentRow)) => {
                    return Err(Error::new(
                        "frame starting from following row cannot have preceding rows",
                    ))
                }
                _ => {}
            }
        }
        let name = function_name(f);
        let aggregate = is_aggregate(&name) || is_count_star(f);
        if f.null_treatment.is_some() {
            if release < 19 {
                let word = match (items.iter().any(|i| bare(i, call)), f.null_treatment) {
                    (true, _) => "NULLS",
                    (false, Some(NullTreatment::RespectNulls)) => "RESPECT",
                    (false, _) => "IGNORE",
                };
                return Err(Error::new(format!("syntax error at or near \"{word}\"")));
            }
            if aggregate {
                return Err(Error::new(
                    "aggregate functions do not accept RESPECT/IGNORE NULLS",
                ));
            }
        }
        if let FunctionArguments::List(l) = &f.args {
            if l.duplicate_treatment == Some(sqlparser::ast::DuplicateTreatment::Distinct) {
                return Err(Error::new(
                    "DISTINCT is not implemented for window functions",
                ));
            }
            if l.clauses
                .iter()
                .any(|c| matches!(c, FunctionArgumentClause::OrderBy(_)))
            {
                return Err(Error::new(
                    "aggregate ORDER BY is not implemented for window functions",
                ));
            }
        }
        if !aggregate && f.filter.is_some() {
            return Err(Error::new(
                "FILTER is not implemented for non-aggregate window functions",
            ));
        }
        // Its ORDER BY's operators found before any row, then its PARTITION BY's, as PostgreSQL's
        // parser reads a window's definition.
        for o in &spec.order_by {
            super::sort_item(o, typing.type_of(&o.expr)?)?;
        }
        for e in &spec.partition_by {
            super::grouped_type(typing.type_of(e)?)?;
        }
        let Some(fr) = &spec.window_frame else {
            continue;
        };
        let units = match fr.units {
            WindowFrameUnits::Rows => "ROWS",
            WindowFrameUnits::Range => "RANGE",
            WindowFrameUnits::Groups => "GROUPS",
        };
        let offsets: Vec<&Expr> = [Some(&fr.start_bound), fr.end_bound.as_ref()]
            .into_iter()
            .flatten()
            .filter_map(|b| match b {
                WindowFrameBound::Preceding(Some(x)) | WindowFrameBound::Following(Some(x)) => {
                    Some(&**x)
                }
                _ => None,
            })
            .collect();
        if fr.units == WindowFrameUnits::Range && !offsets.is_empty() && spec.order_by.len() != 1 {
            return Err(Error::new(
                "RANGE with offset PRECEDING/FOLLOWING requires exactly one ORDER BY column",
            ));
        }
        if fr.units == WindowFrameUnits::Groups && spec.order_by.is_empty() {
            return Err(Error::new("GROUPS mode requires an ORDER BY clause"));
        }
        for x in &offsets {
            super::sets_refused(x, "window definitions")?;
            let mut read = Vec::new();
            columns_read(x, &mut read);
            if !read.is_empty() {
                return Err(Error::new(format!(
                    "argument of {units} must not contain variables"
                )));
            }
        }
        if fr.units != WindowFrameUnits::Range {
            for x in offsets.iter().filter(|x| untyped(x).is_none()) {
                if let Some(t) = typing.type_of(x)? {
                    if !crate::catalog::assignable(t, ColumnType::Int8) {
                        return Err(Error::new(format!(
                            "argument of {units} must be type bigint, not type {}",
                            t.pg_name()
                        )));
                    }
                }
            }
            continue;
        }
        if offsets.is_empty() {
            continue;
        }
        let Some(column) = typing.type_of(&spec.order_by[0].expr)? else {
            continue;
        };
        for x in offsets {
            let offset = match untyped(x) {
                Some(_) => None,
                None => typing.type_of(x)?,
            };
            if let Err(e) = stepped_by(column, offset) {
                return Err(e);
            }
        }
    }
    Ok(())
}

/// A frame offset written as a string of no type, in parentheses or not: its text.
fn untyped(x: &Expr) -> Option<&str> {
    use sqlparser::ast::Value as V;
    match x {
        Expr::Nested(x) => untyped(x),
        Expr::Value(v) => match &v.value {
            V::SingleQuotedString(s) | V::EscapedStringLiteral(s) => Some(s),
            V::DollarQuotedString(d) => Some(&d.value),
            _ => None,
        },
        _ => None,
    }
}

/// Whether a RANGE offset of type `offset` steps an ORDER BY column of type `column`, as
/// PostgreSQL's in_range support functions do; refused in its words where none does.
fn stepped_by(column: ColumnType, offset: Option<ColumnType>) -> Result<()> {
    use ColumnType as C;
    let name = |t: ColumnType| match t {
        C::Numeric { .. } | C::NumericText(_) => "numeric".to_string(),
        C::Timestamp(_) => "timestamp without time zone".to_string(),
        C::Timestamptz | C::TimestamptzRounded(_) => "timestamp with time zone".to_string(),
        C::Time(_) => "time without time zone".to_string(),
        C::Timetz(_) => "time with time zone".to_string(),
        C::Interval { .. } => "interval".to_string(),
        C::Text(_) => "text".to_string(),
        t => t.pg_name(),
    };
    let takes: fn(ColumnType) -> bool = match column {
        C::Int2 | C::Int4 | C::Int8 => |t| matches!(t, C::Int2 | C::Int4 | C::Int8),
        C::Numeric { .. } | C::NumericText(_) => |t| {
            matches!(
                t,
                C::Int2 | C::Int4 | C::Int8 | C::Numeric { .. } | C::NumericText(_)
            )
        },
        C::Float4 | C::Float8 => |t| {
            matches!(
                t,
                C::Int2
                    | C::Int4
                    | C::Int8
                    | C::Numeric { .. }
                    | C::NumericText(_)
                    | C::Float4
                    | C::Float8
            )
        },
        C::Date
        | C::Timestamp(_)
        | C::Timestamptz
        | C::TimestamptzRounded(_)
        | C::Time(_)
        | C::Timetz(_)
        | C::Interval { .. } => |t| matches!(t, C::Interval { .. }),
        _ => {
            return Err(Error::new(format!(
                "RANGE with offset PRECEDING/FOLLOWING is not supported for column type {}",
                name(column)
            )))
        }
    };
    match offset {
        Some(t) if !takes(t) => Err(Error::new(format!(
            "RANGE with offset PRECEDING/FOLLOWING is not supported for column type {} and \
             offset type {}",
            name(column),
            name(t)
        ))),
        _ => Ok(()),
    }
}

/// The item of a window's ORDER BY that is a column, ascending, its NULLs last.
fn plain_column(o: &OrderByExpr) -> Option<(Option<String>, String)> {
    if !crate::read::ordering::ascending(&o.options) {
        return None;
    }
    column_of(&o.expr)
}

/// Whether every window a step calls folds along the relation's order as the rows come: each one
/// ordered by the column holding the order alone, ascending, its NULLs last. Its columns are
/// found by `find`.
fn along_by(
    calls: &[&Expr],
    order: Option<usize>,
    find: impl Fn(Option<&str>, &str) -> Option<usize>,
) -> bool {
    let Some(order) = order else {
        return calls.is_empty();
    };
    calls.iter().all(|call| {
        let Expr::Function(f) = call else {
            return false;
        };
        let Some(WindowType::WindowSpec(spec)) = &f.over else {
            return false;
        };
        match spec.order_by.as_slice() {
            [o] => plain_column(o).is_some_and(|(q, n)| find(q.as_deref(), &n) == Some(order)),
            _ => false,
        }
    })
}

/// The PARTITION BY every window a step calls shares, none where they part their rows otherwise.
pub(super) fn shared_partition<'q>(calls: &[&'q Expr]) -> &'q [Expr] {
    let by = |call: &&'q Expr| -> Option<&'q [Expr]> {
        let Expr::Function(f) = call else {
            return None;
        };
        match &f.over {
            Some(WindowType::WindowSpec(spec)) => Some(&spec.partition_by),
            _ => None,
        }
    };
    let Some(first) = calls.first().and_then(by) else {
        return &[];
    };
    let text = |p: &[Expr]| p.iter().map(|e| e.to_string()).collect::<Vec<_>>();
    match calls.iter().all(|c| by(c).is_some_and(|p| text(p) == text(first))) {
        true => first,
        false => &[],
    }
}

/// The PARTITION BY and ORDER BY every window a step calls shares, or has neither of, where all
/// share one: the last window's sort, which 18.6's rows come in from beneath every WindowAgg.
pub(super) fn leading_spec<'q>(calls: &[&'q Expr]) -> Option<&'q WindowSpec> {
    let spec = |call: &'q Expr| -> Option<&'q WindowSpec> {
        let Expr::Function(f) = call else {
            return None;
        };
        match &f.over {
            Some(WindowType::WindowSpec(s)) if s.window_name.is_none() => Some(s),
            _ => None,
        }
    };
    let specs = calls.iter().map(|c| spec(c)).collect::<Option<Vec<_>>>()?;
    let bare = |s: &WindowSpec| s.partition_by.is_empty() && s.order_by.is_empty();
    let text = |s: &WindowSpec| {
        (
            s.partition_by.iter().map(|e| e.to_string()).collect::<Vec<_>>(),
            s.order_by.iter().map(|o| o.to_string()).collect::<Vec<_>>(),
        )
    };
    let first = *specs.iter().find(|s| !bare(s)).or(specs.first())?;
    specs
        .iter()
        .all(|s| bare(s) || text(s) == text(first))
        .then_some(first)
}

/// The order 18.6's rows leave its last WindowAgg in, where a step's windows stand with nothing
/// grouping or sorting them after: its windows ordered as `select_active_windows` orders them, each
/// expression numbered as it is first sorted on, the last's PARTITION BY ascending and then its ORDER
/// BY. None where a window is named.
pub(super) fn last_sorted(calls: &[&Expr]) -> Option<Vec<OrderByExpr>> {
    use super::super::ordering::descends;
    let specs = calls
        .iter()
        .map(|c| match c {
            Expr::Function(f) => match &f.over {
                Some(WindowType::WindowSpec(s)) if s.window_name.is_none() => Some(s),
                _ => None,
            },
            _ => None,
        })
        .collect::<Option<Vec<&WindowSpec>>>()?;
    let mut seen: Vec<String> = Vec::new();
    let mut place = |e: &Expr| {
        let t = e.to_string();
        seen.iter().position(|s| *s == t).unwrap_or_else(|| {
            seen.push(t);
            seen.len() - 1
        })
    };
    // Each window's sort: (the place, descending, NULLs first) of each item, none twice.
    let mut sorts: Vec<(Vec<(usize, bool, bool)>, &WindowSpec)> = Vec::new();
    for s in specs {
        let mut k: Vec<(usize, bool, bool)> = Vec::new();
        for e in &s.partition_by {
            let x = (place(e), false, false);
            if !k.contains(&x) {
                k.push(x);
            }
        }
        for o in &s.order_by {
            let down = descends(&o.options);
            let x = (place(&o.expr), down, o.options.nulls_first.unwrap_or(down));
            if !k.contains(&x) {
                k.push(x);
            }
        }
        sorts.push((k, s));
    }
    let before = |a: &[(usize, bool, bool)], b: &[(usize, bool, bool)]| {
        for (x, y) in a.iter().zip(b) {
            match x.0.cmp(&y.0).reverse().then(y.1.cmp(&x.1)).then(y.2.cmp(&x.2)) {
                Ordering::Equal => continue,
                o => return o,
            }
        }
        b.len().cmp(&a.len())
    };
    let (_, last) = sorts.iter().max_by(|a, b| before(&a.0, &b.0))?;
    let ascending = |e: &Expr| OrderByExpr {
        expr: e.clone(),
        options: sqlparser::ast::OrderByOptions {
            sort: None,
            nulls_first: None,
        },
        with_fill: None,
    };
    Some(last.partition_by.iter().map(ascending).chain(last.order_by.iter().cloned()).collect())
}

/// Whether every window call reads no row past the current one, as PostgreSQL's WindowAgg makes it
/// as the row comes: row_number, rank and dense_rank, lag of one argument, first_value over the
/// frame it is given when none is written.
pub(super) fn reads_no_row_ahead(calls: &[&Expr]) -> bool {
    calls.iter().all(|c| match c {
        Expr::Function(f) if f.filter.is_none() => {
            let n = args(f).map_or(usize::MAX, |a| a.len());
            let framed = matches!(&f.over, Some(WindowType::WindowSpec(s)) if s.window_frame.is_some());
            match function_name(f).as_str() {
                "row_number" | "rank" | "dense_rank" => n == 0,
                "lag" => n == 1,
                "first_value" => n == 1 && !framed,
                _ => false,
            }
        }
        _ => false,
    })
}

/// Rows sorted on `items` as a window's ORDER BY sorts them, ties in the order they came.
pub(super) fn sorted_on(
    rows: Vec<Vec<Value>>,
    items: &[OrderByExpr],
    frame: &Frame,
) -> Result<Vec<Vec<Value>>> {
    if items.is_empty() {
        return Ok(rows);
    }
    let none = computed_none();
    let under = items
        .iter()
        .map(|o| frame.casings.keyed(&o.expr))
        .collect::<Result<Vec<_>>>()?;
    let mut keyed = rows
        .into_iter()
        .map(|r| {
            let k = items
                .iter()
                .zip(&under)
                .map(|(o, &u)| sort_key(eval(&o.expr, &r, frame, &none)?, u))
                .collect::<Result<Vec<_>>>()?;
            Ok((k, r))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut failed = None;
    keyed.sort_by(|a, b| {
        ordered(&a.0, &b.0, items).unwrap_or_else(|e| {
            failed.get_or_insert(e);
            Ordering::Equal
        })
    });
    if let Some(e) = failed {
        return Err(e);
    }
    Ok(keyed.into_iter().map(|(_, r)| r).collect())
}

/// A tape's rows sorted on `items` as `sorted_on` sorts rows held, onto a tape of their own.
pub(super) fn tape_sorted_on(tape: Tape, items: &[OrderByExpr], frame: &Frame) -> Result<Tape> {
    if items.is_empty() || tape.len() == 0 {
        return Ok(tape);
    }
    let none = computed_none();
    let under = items
        .iter()
        .map(|o| frame.casings.keyed(&o.expr))
        .collect::<Result<Vec<_>>>()?;
    let sorted_by = |r: &[Value]| -> Result<(Vec<Value>, Vec<Value>)> {
        let k = items
            .iter()
            .zip(&under)
            .map(|(o, &u)| sort_key(eval(&o.expr, r, frame, &none)?, u))
            .collect::<Result<Vec<_>>>()?;
        Ok((Vec::new(), k))
    };
    sorted_tape(&tape, &sorted_by, items, None)
}

/// Whether the windows fold along the order a relation's rows come in.
pub(super) fn along(calls: &[&Expr], rel: &Relation, frame: &Frame) -> bool {
    along_by(calls, rel.order, |q, n| frame.find(q, n).ok())
}

/// Whether the windows fold along the order of a relation whose columns are `columns`, its order
/// held by the column `order`, before any row comes.
pub(super) fn along_columns(
    calls: &[&Expr],
    columns: &[super::super::typed::TypedColumn],
    order: Option<usize>,
) -> bool {
    along_by(calls, order, |q, n| {
        match naming(
            columns.iter().map(|(q, n, _)| (q.as_deref(), n.as_str())),
            q,
            n,
        )
        .as_slice()
        {
            [i] => Some(*i),
            _ => None,
        }
    })
}

/// A frame's bound, its offset read once for the call.
#[derive(Clone, Debug)]
enum Bound {
    Unbounded,
    Current,
    Preceding(Value),
    Following(Value),
}

/// A window's frame: its units, its two bounds and what it leaves out.
struct Shape {
    units: WindowFrameUnits,
    start: Bound,
    end: Bound,
    exclusion: Exclusion,
}

impl Shape {
    /// The frame a spec gives, its offsets read once, as PostgreSQL reads them before the first
    /// partition: by default from the partition's first row to the current row's last peer.
    fn of(spec: &WindowSpec, frame: &Frame) -> Result<Shape> {
        let (_, exclusion) = named(spec);
        let Some(fr) = &spec.window_frame else {
            return Ok(Shape {
                units: WindowFrameUnits::Range,
                start: Bound::Unbounded,
                end: Bound::Current,
                exclusion,
            });
        };
        let column = spec
            .order_by
            .first()
            .and_then(|o| frame.types.get(&(&o.expr as *const Expr)).copied());
        let bound = |b: &WindowFrameBound, what: &str| -> Result<Bound> {
            Ok(match b {
                WindowFrameBound::CurrentRow => Bound::Current,
                WindowFrameBound::Preceding(None) | WindowFrameBound::Following(None) => {
                    Bound::Unbounded
                }
                WindowFrameBound::Preceding(Some(x)) => {
                    Bound::Preceding(offset(x, fr.units, what, frame, column)?)
                }
                WindowFrameBound::Following(Some(x)) => {
                    Bound::Following(offset(x, fr.units, what, frame, column)?)
                }
            })
        };
        let start = bound(&fr.start_bound, "starting")?;
        let end = match &fr.end_bound {
            None => Bound::Current,
            Some(b) => bound(b, "ending")?,
        };
        Ok(Shape {
            units: fr.units,
            start,
            end,
            exclusion,
        })
    }
}

/// A frame's offset: a RANGE's as it is, a string of no type read as the type the in_range function
/// of its ORDER BY `column` steps by; a count of rows or peer groups as a bigint not below zero.
fn offset(
    x: &Expr,
    units: WindowFrameUnits,
    what: &str,
    frame: &Frame,
    column: Option<ColumnType>,
) -> Result<Value> {
    if let (WindowFrameUnits::Range, Some(s), Some(c)) = (units, untyped(x), column) {
        let ty = match c {
            ColumnType::Int2 | ColumnType::Int4 | ColumnType::Int8 => c,
            ColumnType::Numeric { .. } | ColumnType::NumericText(_) => ColumnType::NumericText(None),
            ColumnType::Float4 | ColumnType::Float8 => ColumnType::Float8,
            _ => ColumnType::Interval {
                range: crate::times::INTERVAL_FULL_RANGE,
                precision: None,
            },
        };
        return Ok(crate::read::fill::value_of(&crate::composed::scalar_in(ty, s)?, ty));
    }
    let v = eval(x, &[], frame, &computed_none())?;
    if v.is_null() {
        return Err(Error::new(format!("frame {what} offset must not be null")));
    }
    if units == WindowFrameUnits::Range {
        return Ok(v);
    }
    let k = match &v {
        Value::Int(k) => *k,
        Value::Num(..) | Value::Numeric(_) => {
            v.to_numeric()
                .unwrap()
                .to_integer(i64::MIN, i64::MAX, "bigint")?
        }
        Value::Double(d) => rounded(*d)?,
        Value::Real(r) => rounded(f64::from(*r))?,
        Value::Text(s) => s
            .trim()
            .parse::<i64>()
            .map_err(|_| Error::new(format!("invalid input syntax for type bigint: \"{s}\"")))?,
        other => {
            return Err(Error::new(format!(
                "argument of {} must be type bigint, not type {}",
                match units {
                    WindowFrameUnits::Rows => "ROWS",
                    _ => "GROUPS",
                },
                kind_name(other)
            )))
        }
    };
    if k < 0 {
        return Err(Error::new(format!(
            "frame {what} offset must not be negative"
        )));
    }
    Ok(Value::Int(k))
}

/// A float as a bigint, rounded half to even as PostgreSQL's dtoi8 rounds it.
fn rounded(d: f64) -> Result<i64> {
    let r = d.round_ties_even();
    if r.is_nan() || r < -9.223_372_036_854_776e18 || r >= 9.223_372_036_854_776e18 {
        return Err(Error::new("bigint out of range"));
    }
    Ok(r as i64)
}

/// Whether `val` lies on the frame's side of `base` moved by `offset`, as PostgreSQL's in_range
/// support functions decide: `sub` moves back, `less` asks `val <= base ± offset`.
fn in_range(val: &Value, base: &Value, offset: &Value, sub: bool, less: bool) -> Result<bool> {
    let refused = || Error::new("invalid preceding or following size in window function");
    match (val, base, offset) {
        (Value::Int(v), Value::Int(b), Value::Int(o)) => {
            if *o < 0 {
                return Err(refused());
            }
            let sum = match sub {
                true => i128::from(*b) - i128::from(*o),
                false => i128::from(*b) + i128::from(*o),
            };
            let v = i128::from(*v);
            Ok(if less { v <= sum } else { v >= sum })
        }
        (Value::Real(_) | Value::Double(_), _, _) | (_, Value::Real(_) | Value::Double(_), _) => {
            let f = |x: &Value| super::as_double(x).ok_or_else(refused);
            let (v, b, o) = (f(val)?, f(base)?, f(offset)?);
            if o.is_nan() || o < 0.0 {
                return Err(refused());
            }
            if v.is_nan() {
                return Ok(if b.is_nan() { true } else { !less });
            }
            if b.is_nan() {
                return Ok(less);
            }
            if o.is_infinite() && b.is_infinite() && (if sub { b > 0.0 } else { b < 0.0 }) {
                return Ok(true);
            }
            let sum = if sub { b - o } else { b + o };
            Ok(if less { v <= sum } else { v >= sum })
        }
        (Value::Interval(_) | Value::Scalar(..), _, Value::Interval(o)) => {
            if o.total() < 0 {
                return Err(refused());
            }
            if *o == crate::times::Interval::INFINITY {
                let end = match base {
                    Value::Interval(b) => {
                        if sub {
                            *b == crate::times::Interval::INFINITY
                        } else {
                            *b == crate::times::Interval::NEG_INFINITY
                        }
                    }
                    Value::Scalar(_, b) => {
                        if sub {
                            *b == i64::MAX || *b == i64::from(i32::MAX)
                        } else {
                            *b == i64::MIN || *b == i64::from(i32::MIN)
                        }
                    }
                    _ => false,
                };
                if end {
                    return Ok(true);
                }
            }
            let op = if sub {
                BinaryOperator::Minus
            } else {
                BinaryOperator::Plus
            };
            let sum = super::super::clock::arith(&op, base, offset)?
                .ok_or_else(|| Error::new("in_range: no operator moves the bound"))?;
            let ord = compare(val, &sum)?.unwrap_or(Ordering::Equal);
            Ok(if less {
                ord != Ordering::Greater
            } else {
                ord != Ordering::Less
            })
        }
        _ => {
            let (Some(v), Some(b), Some(o)) =
                (val.to_numeric(), base.to_numeric(), offset.to_numeric())
            else {
                return Err(Error::new(format!(
                    "RANGE with offset PRECEDING/FOLLOWING is not supported for column type {} \
                     and offset type {}",
                    kind_name(val),
                    kind_name(offset)
                )));
            };
            if o.is_nan() || o.sign() < 0 {
                return Err(refused());
            }
            if v.is_nan() {
                return Ok(if b.is_nan() { true } else { !less });
            }
            if b.is_nan() {
                return Ok(less);
            }
            let pinf = |n: &crate::numeric::Numeric| n.is_infinite() && n.sign() > 0;
            let ninf = |n: &crate::numeric::Numeric| n.is_infinite() && n.sign() < 0;
            if o.is_infinite() {
                return Ok(if if sub { pinf(&b) } else { ninf(&b) } {
                    true
                } else if sub {
                    if less {
                        ninf(&v)
                    } else {
                        true
                    }
                } else if less {
                    true
                } else {
                    pinf(&v)
                });
            }
            if v.is_infinite() {
                return Ok(if pinf(&v) {
                    if pinf(&b) {
                        true
                    } else {
                        !less
                    }
                } else if ninf(&b) {
                    true
                } else {
                    less
                });
            }
            if b.is_infinite() {
                return Ok(if ninf(&b) { !less } else { less });
            }
            let sum = if sub { b.sub(&o)? } else { b.add(&o)? };
            Ok(if less { v <= sum } else { v >= sum })
        }
    }
}

/// One partition of a window, sorted: its rows, the values of its ORDER BY on each, and each peer
/// group's first row.
struct Sorted {
    rows: Vec<usize>,
    keys: Vec<Vec<Value>>,
    starts: Vec<usize>,
}

/// Two rows' ORDER BY values compared as the window's ORDER BY sorts them.
fn ordered(a: &[Value], b: &[Value], items: &[OrderByExpr]) -> Result<Ordering> {
    for (i, o) in items.iter().enumerate() {
        let desc = crate::read::ordering::descends(&o.options);
        let nulls_first = o.options.nulls_first.unwrap_or(desc);
        let ord = match (a[i].is_null(), b[i].is_null()) {
            (true, true) => Ordering::Equal,
            (true, false) if nulls_first => Ordering::Less,
            (true, false) => Ordering::Greater,
            (false, true) if nulls_first => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => {
                let o = compare(&a[i], &b[i])?.unwrap_or(Ordering::Equal);
                if desc {
                    o.reverse()
                } else {
                    o
                }
            }
        };
        if ord != Ordering::Equal {
            return Ok(ord);
        }
    }
    Ok(Ordering::Equal)
}

/// A value a window sorts by: refused where its type has no ordering, a string under a library
/// collation by the collation's key.
fn sort_key(v: Value, under: Option<Casing>) -> Result<Value> {
    match v {
        Value::Scalar(ty, _) | Value::Composed(ty, _) | Value::Typed(ty, _) if !ty.ordered() => {
            Err(super::unordered(&ty.pg_name()))
        }
        Value::Geometric(g) => Err(super::unordered(g.kind().name())),
        v => Ok(match (under, v.string_key()) {
            (Some(Casing::Library(id)), Some(s)) => Value::Bytes(crate::collations::get(id).key(s)),
            _ => v,
        }),
    }
}

/// Each window call's value on each row of a relation read whole, on any order: each partition
/// sorted on the window's ORDER BY, ties in the order the rows came, and its frame carried along.
/// Where the rows are groups, `given` holds each one's values (its aggregates' among them).
pub(super) fn values(
    calls: &[&Expr],
    rel: &Relation,
    frame: &Frame,
    given: Option<&[Computed]>,
) -> Result<Vec<HashMap<*const Expr, Value>>> {
    let row = |r: usize| std::borrow::Cow::Borrowed(rel.rows[r].as_slice());
    values_by(calls, rel.rows.len(), &row, frame, given)
}

/// The same over `n` rows each made by `row` as it is read: rows held column-wise, none in hand.
pub(super) fn values_by<'r>(
    calls: &[&Expr],
    n: usize,
    row: &dyn Fn(usize) -> std::borrow::Cow<'r, [Value]>,
    frame: &Frame,
    given: Option<&[Computed]>,
) -> Result<Vec<HashMap<*const Expr, Value>>> {
    let mut out: Vec<HashMap<*const Expr, Value>> = vec![HashMap::new(); n];
    for &call in calls {
        call_values(call, n, row, frame, given, &mut |r, v| {
            out[r].insert(call as *const Expr, v);
            Ok(())
        })?;
    }
    Ok(out)
}

/// The same handed to `each` a row at a time, with every call's value, as the last call makes them:
/// the values of the calls before it held a column a call, counted in the room, the last's not held
/// at all. Whether every row was handed, `each` saying whether it takes more.
pub(super) fn values_each<'r>(
    calls: &[&Expr],
    n: usize,
    row: &dyn Fn(usize) -> std::borrow::Cow<'r, [Value]>,
    frame: &Frame,
    each: &mut dyn FnMut(usize, HashMap<*const Expr, Value>) -> Result<bool>,
) -> Result<bool> {
    let Some((&last, before)) = calls.split_last() else {
        return Ok(true);
    };
    // The values of the calls before the last, each held column-wise as it is made, beside the
    // place each row's value lies at.
    let mut held = crate::room::holding(0);
    let mut columns: Vec<(Columns, Vec<u32>)> = Vec::with_capacity(before.len());
    for &call in before {
        let (mut column, mut place) = (Columns::default(), vec![0u32; n]);
        held.more(n as u64 * 4);
        call_values(call, n, row, frame, None, &mut |r, v| {
            place[r] = column.len() as u32;
            held.more(column.hold(vec![v]));
            Ok(())
        })?;
        columns.push((column, place));
    }
    let mut going = true;
    call_values(last, n, row, frame, None, &mut |r, v| {
        if !going {
            return Ok(());
        }
        let mut w = HashMap::with_capacity(calls.len());
        for (&c, (column, place)) in before.iter().zip(&columns) {
            w.insert(c as *const Expr, column.value(place[r] as usize, 0));
        }
        w.insert(last as *const Expr, v);
        going = each(r, w)?;
        Ok(())
    })?;
    Ok(going)
}

/// The rows a window call's run condition leaves unmade, as 18.6's WindowAgg stops a partition once
/// its run condition fails (`nodeWindowAgg.c`): with no PARTITION BY, every row after the first,
/// along the call's order, the condition (`holds`) fails on; with one, in each partition every row
/// after that one and after those the call had read ahead by then: none for `row_number`, `rank`
/// and `dense_rank`; the partition for `percent_rank`, `cume_dist` and `ntile`; for an aggregate,
/// the row after its frame's end, the partition where the frame ends with it.
pub(super) fn past_run(
    call: &Expr,
    rel: &Relation,
    frame: &Frame,
    given: Option<&[Computed]>,
    values: &[HashMap<*const Expr, Value>],
    holds: &dyn Fn(&Value) -> Result<bool>,
) -> Result<Vec<bool>> {
    let n = rel.rows.len();
    let none = computed_none();
    let at = |e: &Expr, r: usize| eval(e, &rel.rows[r], frame, given.map_or(&none, |g| &g[r]));
    let mut past = vec![false; n];
    let Expr::Function(f) = call else {
        return Ok(past);
    };
    let Some(WindowType::WindowSpec(spec)) = &f.over else {
        return Ok(past);
    };
    let mut parts: Vec<Vec<usize>> = Vec::new();
    let mut index: crate::read::hash::WordMap<Vec<Key>, usize> = Default::default();
    let parted_under = spec
        .partition_by
        .iter()
        .map(|p| frame.casings.keyed(p))
        .collect::<Result<Vec<_>>>()?;
    for r in 0..n {
        let mut k = Vec::with_capacity(spec.partition_by.len());
        for (p, &u) in spec.partition_by.iter().zip(&parted_under) {
            k.push(key_under(&at(p, r)?, u));
        }
        let i = *index.entry(k).or_insert_with(|| {
            parts.push(Vec::new());
            parts.len() - 1
        });
        parts[i].push(r);
    }
    let ordered_under = spec
        .order_by
        .iter()
        .map(|o| match crate::read::ordering::by_bytes(&o.options) {
            true => Ok(None),
            false => frame.casings.keyed(&o.expr),
        })
        .collect::<Result<Vec<_>>>()?;
    let name = function_name(f);
    let ended = spec.window_frame.as_ref().is_some_and(|w| {
        matches!(w.end_bound, Some(WindowFrameBound::Following(None)))
    }) || spec.order_by.is_empty()
        && spec.window_frame.as_ref().is_none_or(|w| w.units != WindowFrameUnits::Rows);
    let rows = spec.window_frame.as_ref().is_some_and(|w| w.units == WindowFrameUnits::Rows);
    for ix in parts {
        let s = sorted(spec, &ix, &ordered_under, &at)?;
        let mut failed = None;
        for (i, &r) in s.rows.iter().enumerate() {
            let v = values[r].get(&(call as *const Expr)).cloned().unwrap_or(Value::Null);
            if !holds(&v)? {
                failed = Some(i);
                break;
            }
        }
        let Some(i) = failed else {
            continue;
        };
        let read = match name.as_str() {
            _ if spec.partition_by.is_empty() => i + 1,
            "row_number" | "rank" | "dense_rank" => i + 1,
            "percent_rank" | "cume_dist" | "ntile" => s.rows.len(),
            _ if ended => s.rows.len(),
            _ if rows => i + 2,
            _ => s.starts.iter().copied().find(|&g| g > i).unwrap_or(s.rows.len()) + 1,
        };
        for &r in s.rows.iter().skip(read) {
            past[r] = true;
        }
    }
    Ok(past)
}

/// One window call's value on each of `n` rows, handed to `hand` by the row, a partition at a time,
/// each partition along the call's order.
fn call_values<'r>(
    call: &Expr,
    n: usize,
    row: &dyn Fn(usize) -> std::borrow::Cow<'r, [Value]>,
    frame: &Frame,
    given: Option<&[Computed]>,
    hand: &mut dyn FnMut(usize, Value) -> Result<()>,
) -> Result<()> {
    let none = computed_none();
    let at = |e: &Expr, r: usize| eval(e, &row(r), frame, given.map_or(&none, |g| &g[r]));
    let Expr::Function(f) = call else {
        unreachable!()
    };
    let Some(WindowType::WindowSpec(spec)) = &f.over else {
        return Err(Error::new(format!(
            "{call}: a named window is not read here"
        )));
    };
    let name = function_name(f);
    let a = if is_count_star(f) {
        Vec::new()
    } else {
        args(f)?
    };
    let aggregate = is_aggregate(&name) || is_count_star(f);
    let ignore = matches!(f.null_treatment, Some(NullTreatment::IgnoreNulls));
    let shape = Shape::of(spec, frame)?;
    // The partitions, each its rows in the order they came.
    let parted_under = spec
        .partition_by
        .iter()
        .map(|p| frame.casings.keyed(p))
        .collect::<Result<Vec<_>>>()?;
    let mut parts: Vec<Vec<usize>> = Vec::new();
    let mut index: crate::read::hash::WordMap<Vec<Key>, usize> = Default::default();
    for r in 0..n {
        let mut k = Vec::with_capacity(spec.partition_by.len());
        for (p, &u) in spec.partition_by.iter().zip(&parted_under) {
            let v = at(p, r)?;
            grouped_key(&v)?;
            k.push(key_under(&v, u));
        }
        let i = *index.entry(k).or_insert_with(|| {
            parts.push(Vec::new());
            parts.len() - 1
        });
        parts[i].push(r);
    }
    let ordered_under = spec
        .order_by
        .iter()
        .map(|o| match crate::read::ordering::by_bytes(&o.options) {
            true => Ok(None),
            false => frame.casings.keyed(&o.expr),
        })
        .collect::<Result<Vec<_>>>()?;
    let folding = if aggregate {
        let (acc, folds) = Acc::of(call, frame.types, frame.now)?;
        let (under, refused) = frame.casings.folded(call, &folds.args)?;
        Some((acc, folds, under, refused))
    } else {
        None
    };
    for ix in parts {
        if f.null_treatment.is_some()
            && !aggregate
            && !matches!(
                name.as_str(),
                "lag" | "lead" | "first_value" | "last_value" | "nth_value"
            )
        {
            return Err(Error::new(format!(
                "function {name} does not allow RESPECT/IGNORE NULLS"
            )));
        }
        let s = sorted(spec, &ix, &ordered_under, &at)?;
        let along = Along {
            n: s.rows.len(),
            peers: &s.starts,
            at: &|e: &Expr, pos: usize| at(e, s.rows[pos]),
            first_key: &|pos: usize| Ok(s.keys[pos][0].clone()),
            reads: frame.reads,
        };
        let mut put = |i: usize, v: Value| -> Result<()> {
            hand(s.rows[i], v)
        };
        made(
            call,
            &name,
            &a,
            ignore,
            &shape,
            spec,
            folding.as_ref(),
            &along,
            &mut put,
        )?;
    }
    Ok(())
}

/// A partition's rows sorted on the window's ORDER BY, ties in the order they came, and its peer
/// groups.
fn sorted(
    spec: &WindowSpec,
    ix: &[usize],
    under: &[Option<Casing>],
    at: &dyn Fn(&Expr, usize) -> Result<Value>,
) -> Result<Sorted> {
    let mut keyed: Vec<(Vec<Value>, Vec<Value>, usize)> = Vec::with_capacity(ix.len());
    for &r in ix {
        let mut raw = Vec::with_capacity(spec.order_by.len());
        let mut sort = Vec::with_capacity(spec.order_by.len());
        for (o, &u) in spec.order_by.iter().zip(under) {
            let v = at(&o.expr, r)?;
            sort.push(sort_key(v.clone(), u)?);
            raw.push(v);
        }
        keyed.push((sort, raw, r));
    }
    let mut failed = None;
    keyed.sort_by(|a, b| match ordered(&a.0, &b.0, &spec.order_by) {
        Ok(o) => o,
        Err(e) => {
            failed.get_or_insert(e);
            Ordering::Equal
        }
    });
    if let Some(e) = failed {
        return Err(e);
    }
    let mut starts = Vec::new();
    for i in 0..keyed.len() {
        let peer =
            i > 0 && ordered(&keyed[i - 1].0, &keyed[i].0, &spec.order_by)? == Ordering::Equal;
        if !peer {
            starts.push(i);
        }
    }
    let (keys, rows) = keyed.into_iter().map(|(_, raw, r)| (raw, r)).unzip();
    Ok(Sorted { rows, keys, starts })
}

/// One partition read in its window's order: how many rows, where each peer group begins, the
/// value of an expression on the row at a place, and the first ORDER BY value there.
struct Along<'a> {
    n: usize,
    peers: &'a dyn Peers,
    at: &'a dyn Fn(&Expr, usize) -> Result<Value>,
    first_key: &'a dyn Fn(usize) -> Result<Value>,
    /// The round an aggregate of the file's calls its functions in.
    reads: Option<&'a dyn super::super::relations::Reads>,
}

impl Along<'_> {
    /// The place peer group `g` begins at; past the partition's last row where there is none.
    fn start(&self, g: usize) -> Result<usize> {
        Ok(self.peers.start(g)?.unwrap_or(self.n))
    }

    /// The place after peer group `g`'s last row.
    fn end(&self, g: usize) -> Result<usize> {
        self.start(g.saturating_add(1))
    }
}

/// Where a partition's peer groups begin.
trait Peers {
    /// The place peer group `g` begins at; none past its last group.
    fn start(&self, g: usize) -> Result<Option<usize>>;

    /// No group before `g` is asked for again.
    fn behind(&self, _g: usize) {}
}

impl Peers for Vec<usize> {
    fn start(&self, g: usize) -> Result<Option<usize>> {
        Ok(self.get(g).copied())
    }
}

/// Where the peer groups of a partition on a tape begin, found as they are asked for by reading its
/// rows along it: those of the groups behind the ones still asked for let go, so that what is held
/// is the groups a frame spans, not one place for each group. A group behind them asked for again
/// is found again from the partition's first row.
struct Found<'f> {
    n: usize,
    key: &'f dyn Fn(usize) -> Result<Vec<Value>>,
    same: &'f dyn Fn(&[Value], &[Value]) -> Result<bool>,
    seen: std::cell::RefCell<Seen>,
}

/// The groups found so far from group `base` on, where each begins; the row read next, and the
/// key of the row before it.
struct Seen {
    base: usize,
    starts: std::collections::VecDeque<usize>,
    next: usize,
    last: Vec<Value>,
    held: crate::room::Holding,
    most: usize,
}

impl<'f> Found<'f> {
    fn new(
        n: usize,
        key: &'f dyn Fn(usize) -> Result<Vec<Value>>,
        same: &'f dyn Fn(&[Value], &[Value]) -> Result<bool>,
    ) -> Result<Found<'f>> {
        let seen = Seen {
            base: 0,
            starts: std::collections::VecDeque::from([0]),
            next: 1,
            last: key(0)?,
            held: crate::room::holding(8),
            most: 1,
        };
        Ok(Found {
            n,
            key,
            same,
            seen: std::cell::RefCell::new(seen),
        })
    }
}

impl Peers for Found<'_> {
    fn start(&self, g: usize) -> Result<Option<usize>> {
        let mut s = self.seen.borrow_mut();
        if g < s.base {
            s.base = 0;
            s.starts = std::collections::VecDeque::from([0]);
            s.next = 1;
            s.last = (self.key)(0)?;
        }
        while s.base + s.starts.len() <= g && s.next < self.n {
            let k = (self.key)(s.next)?;
            if !(self.same)(&s.last, &k)? {
                let at = s.next;
                s.starts.push_back(at);
            }
            s.last = k;
            s.next += 1;
        }
        if s.starts.len() > s.most {
            let more = (s.starts.len() - s.most) as u64 * 8;
            s.held.more(more);
            s.most = s.starts.len();
        }
        Ok(s.starts.get(g - s.base).copied())
    }

    fn behind(&self, g: usize) {
        let mut s = self.seen.borrow_mut();
        while s.base < g && s.starts.len() > 1 {
            s.starts.pop_front();
            s.base += 1;
        }
    }
}

/// A window call's value on each row of one partition read along its order, handed to `put` by
/// the row's place, a row at a time in that order.
#[allow(clippy::too_many_arguments)]
fn made(
    call: &Expr,
    name: &str,
    a: &[&Expr],
    ignore: bool,
    shape: &Shape,
    spec: &WindowSpec,
    folding: Option<&(Acc, Folds, Vec<Option<Casing>>, Option<String>)>,
    along: &Along,
    put: &mut dyn FnMut(usize, Value) -> Result<()>,
) -> Result<()> {
    let n = along.n;
    let at = along.at;
    let mut framer = Framer::default();
    let mut g = 0;
    // The groups a frame reaches back to, behind the row's own.
    let back = match shape.units {
        WindowFrameUnits::Groups => [&shape.start, &shape.end]
            .into_iter()
            .map(|b| match b {
                Bound::Preceding(Value::Int(k)) => usize::try_from(*k).unwrap_or(0),
                _ => 0,
            })
            .max()
            .unwrap_or(0),
        _ => 0,
    };
    // The peer group of each row in turn, where it begins and the place after its last row, and
    // the row's frame.
    let mut step = |i: usize, g: &mut usize| -> Result<((usize, usize), (usize, usize))> {
        while along.start(*g + 1)? <= i {
            *g += 1;
        }
        along.peers.behind(g.saturating_sub(back));
        let frame = framer.at(shape, along, spec, i, *g)?;
        Ok((frame, (along.start(*g)?, along.end(*g)?)))
    };
    let in_frame = |pos: usize, i: usize, (head, tail): (usize, usize), peers: (usize, usize)| -> bool {
        if pos < head || pos >= tail {
            return false;
        }
        let peer = spec.order_by.is_empty() || (peers.0 <= pos && pos < peers.1);
        match shape.exclusion {
            Exclusion::NoOthers => true,
            Exclusion::CurrentRow => pos != i,
            Exclusion::Group => !peer,
            Exclusion::Ties => pos == i || !peer,
        }
    };
    if let Some((empty, folds, under, refused)) = folding {
        // Folded along the frame: a frame whose head holds and whose tail moves on takes the
        // rows it gains; any other is folded again from its head, as PostgreSQL restarts it.
        let mut held: Option<(usize, usize, Acc)> = None;
        for i in 0..n {
            let ((head, tail), peers) = step(i, &mut g)?;
            let fold = |acc: &mut Acc, pos: usize| -> Result<()> {
                if let Some(w) = folds.filter {
                    if super::truth_of(w, at(w, pos)?)? != Some(true) {
                        return Ok(());
                    }
                }
                let values: Vec<Value> = folds
                    .args
                    .iter()
                    .map(|x| at(x, pos))
                    .collect::<Result<_>>()?;
                if let Some(e) = refused.as_ref().filter(|_| acc.compares(&values)) {
                    return Err(Error::new(e.clone()));
                }
                acc.add_row(values, under, along.reads)
            };
            let value = if shape.exclusion == Exclusion::NoOthers {
                match &mut held {
                    Some((h, t, acc)) if *h == head && *t <= tail => {
                        for pos in *t..tail {
                            fold(acc, pos)?;
                        }
                        *t = tail;
                        acc.value(along.reads)?
                    }
                    _ => {
                        let mut acc = empty.clone();
                        for pos in head..tail.max(head) {
                            fold(&mut acc, pos)?;
                        }
                        let v = acc.value(along.reads)?;
                        held = Some((head, tail.max(head), acc));
                        v
                    }
                }
            } else {
                let mut acc = empty.clone();
                for pos in head..tail.max(head) {
                    if in_frame(pos, i, (head, tail), peers) {
                        fold(&mut acc, pos)?;
                    }
                }
                acc.value(along.reads)?
            };
            put(i, value)?;
        }
        return Ok(());
    }
    let mut ntile: Option<(i64, i64, i64, i64)> = None;
    for i in 0..n {
        let (bounds, peers) = step(i, &mut g)?;
        let in_frame = |pos: usize, i: usize| in_frame(pos, i, bounds, peers);
        let value = match (name, a) {
            ("row_number", []) => Value::Int(i as i64 + 1),
            ("rank", []) => Value::Int(peers.0 as i64 + 1),
            ("dense_rank", []) => Value::Int(g as i64 + 1),
            ("percent_rank", []) => Value::Double(if n > 1 {
                peers.0 as f64 / (n - 1) as f64
            } else {
                0.0
            }),
            ("cume_dist", []) => Value::Double(peers.1 as f64 / n as f64),
            ("ntile", [k]) => {
                if ntile.is_none() {
                    match at(k, i)? {
                        Value::Null => {
                            put(i, Value::Null)?;
                            continue;
                        }
                        Value::Int(b) if b <= 0 => {
                            return Err(Error::new(
                                "argument of ntile must be greater than zero",
                            ))
                        }
                        Value::Int(b) => {
                            let total = n as i64;
                            let mut boundary = total / b;
                            let mut remainder = 0;
                            if boundary <= 0 {
                                boundary = 1;
                            } else {
                                remainder = total % b;
                                if remainder != 0 {
                                    boundary += 1;
                                }
                            }
                            ntile = Some((1, 0, boundary, remainder));
                        }
                        other => {
                            return Err(Error::new(format!(
                                "function ntile({}) does not exist",
                                kind_name(&other)
                            )))
                        }
                    }
                }
                let (tile, per, boundary, remainder) = ntile.as_mut().unwrap();
                *per += 1;
                if *boundary < *per {
                    if *remainder != 0 && *tile == *remainder {
                        *remainder = 0;
                        *boundary -= 1;
                    }
                    *tile += 1;
                    *per = 1;
                }
                Value::Int(*tile)
            }
            ("lag" | "lead", [x, rest @ ..]) if rest.len() <= 2 => {
                let k = match rest.first() {
                    None => 1,
                    Some(k) => match at(k, i)? {
                        Value::Null => {
                            put(i, Value::Null)?;
                            continue;
                        }
                        Value::Int(k) => k,
                        other => {
                            return Err(Error::new(format!(
                                "function {name}(…, {}) does not exist",
                                kind_name(&other)
                            )))
                        }
                    },
                };
                let relpos = if name == "lag" { -k } else { k };
                let found = if !ignore || relpos == 0 {
                    let target = i as i64 + relpos;
                    match (0..n as i64).contains(&target) {
                        true => Some(at(x, target as usize)?),
                        false => None,
                    }
                } else {
                    // The relpos-th row past the current whose value is not NULL.
                    let step = relpos.signum();
                    let mut pos = i as i64;
                    let mut seen = 0;
                    loop {
                        pos += step;
                        if !(0..n as i64).contains(&pos) {
                            break None;
                        }
                        let v = at(x, pos as usize)?;
                        if !v.is_null() {
                            seen += 1;
                            if seen == relpos.abs() {
                                break Some(v);
                            }
                        }
                    }
                };
                match (found, rest.get(1)) {
                    (Some(v), _) => v,
                    (None, Some(d)) => at(d, i)?,
                    (None, None) => Value::Null,
                }
            }
            ("first_value", [x]) => {
                seek(along, bounds, peers, shape, i, 0, true, ignore, x, &in_frame)?
            }
            ("last_value", [x]) => {
                seek(along, bounds, peers, shape, i, 0, false, ignore, x, &in_frame)?
            }
            ("nth_value", [x, k]) => match at(k, i)? {
                Value::Null => Value::Null,
                Value::Int(k) if k <= 0 => {
                    return Err(Error::new(
                        "argument of nth_value must be greater than zero",
                    ))
                }
                Value::Int(k) => {
                    seek(along, bounds, peers, shape, i, k - 1, true, ignore, x, &in_frame)?
                }
                other => {
                    return Err(Error::new(format!(
                        "function nth_value(…, {}) does not exist",
                        kind_name(&other)
                    )))
                }
            },
            _ => return Err(Error::new(format!("the window {call} is not read"))),
        };
        put(i, value)?;
    }
    Ok(())
}

/// Where a RANGE frame's head and tail stand, moved only forward along the partition.
#[derive(Default)]
struct Framer {
    head_at: usize,
    tail_at: usize,
}

impl Framer {
    /// Row `i`'s frame in a sorted partition, `g` its peer group: its head and the row after its
    /// tail, before any row is left out, as PostgreSQL's update_frameheadpos and
    /// update_frametailpos find them. A RANGE bound an offset away moves only forward.
    fn at(
        &mut self,
        shape: &Shape,
        along: &Along,
        spec: &WindowSpec,
        i: usize,
        g: usize,
    ) -> Result<(usize, usize)> {
        let n = along.n;
        let desc = spec
            .order_by
            .first()
            .is_some_and(|o| crate::read::ordering::descends(&o.options));
        let nulls_first = spec
            .order_by
            .first()
            .map(|o| o.options.nulls_first.unwrap_or(desc))
            .unwrap_or(false);
        let rows = |i: usize, k: i64, forward: bool| -> usize {
            let at = if forward {
                (i as i128) + i128::from(k)
            } else {
                (i as i128) - i128::from(k)
            };
            at.clamp(0, n as i128) as usize
        };
        let first_of_group = |g: i128| -> Result<usize> {
            match g <= 0 {
                true => Ok(0),
                false => along.start(usize::try_from(g).unwrap_or(usize::MAX)),
            }
        };
        let end_of_group = |g: i128| -> Result<usize> {
            match g < 0 {
                true => Ok(0),
                false => along.end(usize::try_from(g).unwrap_or(usize::MAX)),
            }
        };
        let k_of = |v: &Value| match v {
            Value::Int(k) => *k,
            _ => 0,
        };
        let gi = g as i128;
        let head = match (&shape.start, shape.units) {
            (Bound::Unbounded, _) => 0,
            (Bound::Current, WindowFrameUnits::Rows) => i,
            (Bound::Current, _) => along.start(g)?,
            (Bound::Preceding(k), WindowFrameUnits::Rows) => rows(i, k_of(k), false),
            (Bound::Following(k), WindowFrameUnits::Rows) => rows(i, k_of(k), true),
            (Bound::Preceding(k), WindowFrameUnits::Groups) => {
                first_of_group(gi - i128::from(k_of(k)))?
            }
            (Bound::Following(k), WindowFrameUnits::Groups) => {
                first_of_group(gi + i128::from(k_of(k)))?
            }
            (Bound::Preceding(o) | Bound::Following(o), WindowFrameUnits::Range) => {
                let (mut sub, mut less) = (matches!(shape.start, Bound::Preceding(_)), false);
                if desc {
                    sub = !sub;
                    less = true;
                }
                let curr = (along.first_key)(i)?;
                while self.head_at < n {
                    let h = (along.first_key)(self.head_at)?;
                    let stop = match (h.is_null(), curr.is_null()) {
                        (false, false) => in_range(&h, &curr, o, sub, less)?,
                        (hn, cn) if nulls_first => !hn || cn,
                        (hn, cn) => hn || !cn,
                    };
                    if stop {
                        break;
                    }
                    self.head_at += 1;
                }
                self.head_at
            }
        };
        let tail = match (&shape.end, shape.units) {
            (Bound::Unbounded, _) => n,
            (Bound::Current, WindowFrameUnits::Rows) => i + 1,
            (Bound::Current, _) => along.end(g)?,
            (Bound::Preceding(k), WindowFrameUnits::Rows) => rows(i + 1, k_of(k), false),
            (Bound::Following(k), WindowFrameUnits::Rows) => rows(i + 1, k_of(k), true),
            (Bound::Preceding(k), WindowFrameUnits::Groups) => {
                end_of_group(gi - i128::from(k_of(k)))?
            }
            (Bound::Following(k), WindowFrameUnits::Groups) => {
                end_of_group(gi + i128::from(k_of(k)))?
            }
            (Bound::Preceding(o) | Bound::Following(o), WindowFrameUnits::Range) => {
                let (mut sub, mut less) = (matches!(shape.end, Bound::Preceding(_)), true);
                if desc {
                    sub = !sub;
                    less = false;
                }
                let curr = (along.first_key)(i)?;
                while self.tail_at < n {
                    let t = (along.first_key)(self.tail_at)?;
                    let stop = match (t.is_null(), curr.is_null()) {
                        (false, false) => !in_range(&t, &curr, o, sub, less)?,
                        (tn, _) if nulls_first => !tn,
                        (_, cn) => !cn,
                    };
                    if stop {
                        break;
                    }
                    self.tail_at += 1;
                }
                self.tail_at
            }
        };
        Ok((head, tail))
    }
}

/// The value of `x` on the row `relpos` rows into the frame from its head (`from_head`) or back
/// from its tail, as PostgreSQL's WinGetFuncArgInFrame finds it: past the rows the frame leaves
/// out, by its arithmetic; or under IGNORE NULLS the `relpos + 1`-th row whose value is not NULL.
/// NULL where no such row lies in the frame.
#[allow(clippy::too_many_arguments)]
fn seek(
    along: &Along,
    bounds: (usize, usize),
    peers: (usize, usize),
    shape: &Shape,
    i: usize,
    relpos: i64,
    from_head: bool,
    ignore: bool,
    x: &Expr,
    in_frame: &dyn Fn(usize, usize) -> bool,
) -> Result<Value> {
    let n = along.n as i64;
    let (head, tail) = (bounds.0 as i64, bounds.1 as i64);
    let cur = i as i64;
    if ignore {
        let (mut pos, step) = if from_head { (head, 1) } else { (tail - 1, -1) };
        let mut seen = 0;
        loop {
            if pos < 0 || pos >= n || (from_head && pos >= tail) {
                return Ok(Value::Null);
            }
            if pos < head && !from_head {
                return Ok(Value::Null);
            }
            if in_frame(pos as usize, i) {
                let v = (along.at)(x, pos as usize)?;
                if !v.is_null() {
                    if seen == relpos {
                        return Ok(v);
                    }
                    seen += 1;
                }
            }
            pos += step;
        }
    }
    let (gh, gt) = (peers.0 as i64, peers.1 as i64);
    let pos = if from_head {
        let mut pos = head + relpos;
        match shape.exclusion {
            Exclusion::NoOthers => {}
            Exclusion::CurrentRow => {
                if pos >= cur && cur >= head {
                    pos += 1;
                }
            }
            Exclusion::Group => {
                if pos >= gh && gt > head {
                    pos += gt - gh.max(head);
                }
            }
            Exclusion::Ties => {
                if pos >= gh && gt > head {
                    let overlap = gh.max(head);
                    if pos == overlap {
                        pos = cur;
                    } else {
                        pos += gt - overlap - 1;
                    }
                }
            }
        }
        pos
    } else {
        let mut pos = tail - 1 + relpos;
        match shape.exclusion {
            Exclusion::NoOthers => {}
            Exclusion::CurrentRow => {
                if pos <= cur && cur < tail {
                    pos -= 1;
                }
            }
            Exclusion::Group => {
                if pos < gt && gh < tail {
                    pos -= gt.min(tail) - gh;
                }
            }
            Exclusion::Ties => {
                if pos < gt && gh < tail {
                    let overlap = gt.min(tail);
                    if pos == overlap - 1 {
                        pos = cur;
                    } else {
                        pos -= overlap - 1 - gh;
                    }
                }
            }
        }
        if shape.exclusion != Exclusion::NoOthers && pos < head {
            return Ok(Value::Null);
        }
        pos
    };
    if pos < 0 || pos >= n || !in_frame(pos as usize, i) {
        return Ok(Value::Null);
    }
    (along.at)(x, pos as usize)
}

/// Each window call's value on each row of a partition past the room, its rows on a tape in the
/// order they came, each row's own values made whole by `split`: for each call the rows sorted on
/// its PARTITION BY and ORDER BY, ties in the order they came, in runs of what the room leaves
/// free, merged; then read along that order a partition at a time, its value written beside each
/// row. The rows are handed to `each` in the order they came, as the rows held are, sorted back on
/// their places where a call sorted them, with every call's value, while it takes them.
pub(super) fn values_past<'q>(
    calls: &[&Expr],
    tape: Tape,
    frame: &Frame,
    split: &dyn Fn(Vec<Value>) -> (Vec<Value>, Computed<'q>),
    each: &mut dyn FnMut(Vec<Value>, Computed<'q>) -> Result<bool>,
) -> Result<()> {
    values_on(calls, tape, false, frame, split, each)
}

/// The same, over rows that came along a strand in their windows' PARTITION BY and ORDER BY: read
/// once to see that they did, and sorted only where they did not.
pub(super) fn values_along<'q>(
    calls: &[&Expr],
    tape: Tape,
    frame: &Frame,
    split: &dyn Fn(Vec<Value>) -> (Vec<Value>, Computed<'q>),
    each: &mut dyn FnMut(Vec<Value>, Computed<'q>) -> Result<bool>,
) -> Result<()> {
    values_on(calls, tape, true, frame, split, each)
}

/// Each window call's value on each row of a tape, as `values_past` makes them; with `came_sorted`,
/// the rows sorted only where they do not come sorted already.
fn values_on<'q>(
    calls: &[&Expr],
    tape: Tape,
    came_sorted: bool,
    frame: &Frame,
    split: &dyn Fn(Vec<Value>) -> (Vec<Value>, Computed<'q>),
    each: &mut dyn FnMut(Vec<Value>, Computed<'q>) -> Result<bool>,
) -> Result<()> {
    if tape.len() == 0 {
        return Ok(());
    }
    let width = tape.row(0)?.len();
    let at_row = |e: &Expr, row: &[Value]| -> Result<Value> {
        let (row, given) = split(row[..width].to_vec());
        eval(e, &row, frame, &given)
    };
    let mut tape = tape;
    // Whether the rows carry their places, beside their own values, once a call sorts them.
    let mut numbered = false;
    for &call in calls {
        let Expr::Function(f) = call else {
            unreachable!()
        };
        let Some(WindowType::WindowSpec(spec)) = &f.over else {
            return Err(Error::new(format!(
                "{call}: a named window is not read here"
            )));
        };
        let name = function_name(f);
        let a = if is_count_star(f) {
            Vec::new()
        } else {
            args(f)?
        };
        let aggregate = is_aggregate(&name) || is_count_star(f);
        let ignore = matches!(f.null_treatment, Some(NullTreatment::IgnoreNulls));
        let shape = Shape::of(spec, frame)?;
        let parted_under = spec
            .partition_by
            .iter()
            .map(|p| frame.casings.keyed(p))
            .collect::<Result<Vec<_>>>()?;
        let ordered_under = spec
            .order_by
            .iter()
            .map(|o| match crate::read::ordering::by_bytes(&o.options) {
                true => Ok(None),
                false => frame.casings.keyed(&o.expr),
            })
            .collect::<Result<Vec<_>>>()?;
        let folding = if aggregate {
            let (acc, folds) = Acc::of(call, frame.types, frame.now)?;
            let (under, refused) = frame.casings.folded(call, &folds.args)?;
            Some((acc, folds, under, refused))
        } else {
            None
        };
        // A row's partition, as the partitions are told apart, and the values it is sorted by: its
        // partition's, then its ORDER BY's.
        let part_of = |row: &[Value]| -> Result<Vec<Key>> {
            let mut k = Vec::with_capacity(spec.partition_by.len());
            for (p, &u) in spec.partition_by.iter().zip(&parted_under) {
                let v = at_row(p, row)?;
                grouped_key(&v)?;
                k.push(key_under(&v, u));
            }
            Ok(k)
        };
        let sorted_by = |row: &[Value]| -> Result<(Vec<Value>, Vec<Value>)> {
            let mut part = Vec::with_capacity(spec.partition_by.len());
            for (p, &u) in spec.partition_by.iter().zip(&parted_under) {
                part.push(sort_key(at_row(p, row)?, u)?);
            }
            let mut order = Vec::with_capacity(spec.order_by.len());
            for (o, &u) in spec.order_by.iter().zip(&ordered_under) {
                order.push(sort_key(at_row(&o.expr, row)?, u)?);
            }
            Ok((part, order))
        };
        let given = spec.partition_by.is_empty() && spec.order_by.is_empty()
            || came_sorted && sorted_already(&tape, &sorted_by, &spec.order_by)?;
        let sorted = match given {
            true => tape,
            false => {
                let place = (!numbered).then_some(width);
                numbered = true;
                sorted_tape(&tape, &sorted_by, &spec.order_by, place)?
            }
        };
        let mut next = Tape::new();
        let n = sorted.len();
        let mut from = 0;
        while from < n {
            if f.null_treatment.is_some()
                && !aggregate
                && !matches!(
                    name.as_str(),
                    "lag" | "lead" | "first_value" | "last_value" | "nth_value"
                )
            {
                return Err(Error::new(format!(
                    "function {name} does not allow RESPECT/IGNORE NULLS"
                )));
            }
            // The partition's rows read along it, its peer groups found as its windows ask for them.
            let first = sorted.row(from)?;
            let part = part_of(&first)?;
            let mut to = from + 1;
            while to < n {
                if part_of(&sorted.row(to)?)? != part {
                    break;
                }
                to += 1;
            }
            let key = |i: usize| -> Result<Vec<Value>> { Ok(sorted_by(&sorted.row(from + i)?)?.1) };
            let same = |a: &[Value], b: &[Value]| -> Result<bool> {
                Ok(ordered(a, b, &spec.order_by)? == Ordering::Equal)
            };
            let one = vec![0];
            let found;
            let peers: &dyn Peers = match spec.order_by.is_empty() {
                true => &one,
                false => {
                    found = Found::new(to - from, &key, &same)?;
                    &found
                }
            };
            let at = |e: &Expr, i: usize| at_row(e, &sorted.row(from + i)?);
            let first_key = |i: usize| at_row(&spec.order_by[0].expr, &sorted.row(from + i)?);
            let along = Along {
                n: to - from,
                peers,
                at: &at,
                first_key: &first_key,
                reads: frame.reads,
            };
            made(
                call,
                &name,
                &a,
                ignore,
                &shape,
                spec,
                folding.as_ref(),
                &along,
                &mut |i, v| {
                    let mut row = sorted.row(from + i)?;
                    row.push(v);
                    next.push(row)
                },
            )?;
            from = to;
        }
        next.seal()?;
        tape = next;
    }
    if numbered {
        let place = |r: &[Value]| -> Result<(Vec<Value>, Vec<Value>)> {
            Ok((vec![r[width].clone()], Vec::new()))
        };
        tape = sorted_tape(&tape, &place, &[], None)?;
    }
    for i in 0..tape.len() {
        let mut row = tape.row(i)?;
        let mut values = row.split_off(width);
        if numbered {
            values.remove(0);
        }
        let (row, mut given) = split(row);
        given
            .calls
            .extend(calls.iter().map(|&c| c as *const Expr).zip(values));
        if !each(row, given)? {
            break;
        }
    }
    Ok(())
}

/// Whether a tape's rows come sorted as `sorted_tape` sorts them: read once along it.
fn sorted_already(
    tape: &Tape,
    sorted_by: &dyn Fn(&[Value]) -> Result<(Vec<Value>, Vec<Value>)>,
    order: &[OrderByExpr],
) -> Result<bool> {
    let mut last: Option<(Vec<Value>, Vec<Value>)> = None;
    for i in 0..tape.len() {
        let next = sorted_by(&tape.row(i)?)?;
        if let Some(last) = &last {
            let mut o = Ordering::Equal;
            for (x, y) in last.0.iter().zip(&next.0) {
                o = match (x.is_null(), y.is_null()) {
                    (true, true) => Ordering::Equal,
                    (true, false) => Ordering::Greater,
                    (false, true) => Ordering::Less,
                    (false, false) => compare(x, y)?.unwrap_or(Ordering::Equal),
                };
                if o != Ordering::Equal {
                    break;
                }
            }
            if o == Ordering::Equal {
                o = ordered(&last.1, &next.1, order)?;
            }
            if o == Ordering::Greater {
                return Ok(false);
            }
        }
        last = Some(next);
    }
    Ok(true)
}

/// A tape's rows sorted on the values `sorted_by` gives each, its partition's first and then its
/// ORDER BY's as `order` sorts them, ties in their places: runs of what half the room leaves free,
/// each sorted in it and written, then merged onto a tape of their own. With `place`, each row
/// carries its place on `tape` at that column.
fn sorted_tape(
    tape: &Tape,
    sorted_by: &dyn Fn(&[Value]) -> Result<(Vec<Value>, Vec<Value>)>,
    order: &[OrderByExpr],
    place: Option<usize>,
) -> Result<Tape> {
    type Keyed = ((Vec<Value>, Vec<Value>), usize, Vec<Value>);
    let cmp = |a: &Keyed, b: &Keyed| -> Result<Ordering> {
        for (x, y) in a.0 .0.iter().zip(&b.0 .0) {
            let o = match (x.is_null(), y.is_null()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => compare(x, y)?.unwrap_or(Ordering::Equal),
            };
            if o != Ordering::Equal {
                return Ok(o);
            }
        }
        Ok(ordered(&a.0 .1, &b.0 .1, order)?.then(a.1.cmp(&b.1)))
    };
    let free = crate::room::current()
        .map_or(u64::MAX, |r| r.free_bytes())
        .max(CHUNK);
    let mut runs: Vec<Run> = Vec::new();
    let mut held: Vec<Keyed> = Vec::new();
    let mut bytes = 0;
    let write = |held: &mut Vec<Keyed>, runs: &mut Vec<Run>| -> Result<()> {
        let mut failed = None;
        held.sort_by(|a, b| match cmp(a, b) {
            Ok(o) => o,
            Err(e) => {
                failed.get_or_insert(e);
                Ordering::Equal
            }
        });
        if let Some(e) = failed {
            return Err(e);
        }
        let run = Run::past();
        for (_, seq, mut row) in held.drain(..) {
            row.push(Value::Int(seq as i64));
            run.push(row)?;
        }
        run.seal()?;
        runs.push(run);
        Ok(())
    };
    // The rows sorted in the room, each with the values it is sorted by, counted as they come.
    let mut holding = crate::room::holding(0);
    for i in 0..tape.len() {
        let mut row = tape.row(i)?;
        if let Some(at) = place {
            row.insert(at, Value::Int(i as i64));
        }
        let keyed = (sorted_by(&row)?, i, row);
        let w = row_width(&keyed.2) + row_width(&keyed.0 .0) + row_width(&keyed.0 .1);
        bytes += w;
        holding.more(w);
        held.push(keyed);
        if bytes > free / 2 {
            write(&mut held, &mut runs)?;
            bytes = 0;
            holding = crate::room::holding(0);
        }
    }
    if !held.is_empty() {
        write(&mut held, &mut runs)?;
    }
    drop(holding);
    let mut cursors: Vec<Cursor> = runs.iter().map(|_| Cursor::default()).collect();
    let mut heads: Vec<Option<Keyed>> = Vec::with_capacity(runs.len());
    let read = |run: &Run, c: &mut Cursor| -> Result<Option<Keyed>> {
        Ok(match run.read_on(c)? {
            Some(mut row) => {
                let seq = match row.pop() {
                    Some(Value::Int(s)) => s as usize,
                    _ => unreachable!(),
                };
                Some((sorted_by(&row)?, seq, row))
            }
            None => None,
        })
    };
    for (run, c) in runs.iter().zip(cursors.iter_mut()) {
        heads.push(read(run, c)?);
    }
    let mut out = Tape::new();
    loop {
        let mut least: Option<usize> = None;
        for (i, h) in heads.iter().enumerate() {
            let Some(h) = h else { continue };
            least = match least {
                Some(l) if cmp(heads[l].as_ref().expect("a head"), h)? != Ordering::Greater => {
                    Some(l)
                }
                _ => Some(i),
            };
        }
        let Some(l) = least else { break };
        let (_, _, row) = heads[l].take().expect("a head");
        out.push(row)?;
        heads[l] = read(&runs[l], &mut cursors[l])?;
    }
    out.seal()?;
    Ok(out)
}

/// Whether a call stands in a select list's item outside any parentheses, a CASE or a call's
/// arguments, where PostgreSQL 18's grammar reads a word after it as the item's alias.
fn bare(e: &Expr, call: &Expr) -> bool {
    if std::ptr::eq(e, call) {
        return true;
    }
    match e {
        Expr::BinaryOp { left, right, .. }
        | Expr::IsDistinctFrom(left, right)
        | Expr::IsNotDistinctFrom(left, right) => bare(left, call) || bare(right, call),
        Expr::Cast {
            kind: sqlparser::ast::CastKind::DoubleColon,
            expr,
            ..
        }
        | Expr::UnaryOp { expr, .. }
        | Expr::Collate { expr, .. }
        | Expr::InList { expr, .. }
        | Expr::IsNull(expr)
        | Expr::IsNotNull(expr)
        | Expr::IsTrue(expr)
        | Expr::IsFalse(expr)
        | Expr::IsNotTrue(expr)
        | Expr::IsNotFalse(expr)
        | Expr::IsUnknown(expr)
        | Expr::IsNotUnknown(expr)
        | Expr::IsNormalized { expr, .. }
        | Expr::IsJson { expr, .. } => bare(expr, call),
        Expr::Between {
            expr, low, high, ..
        } => bare(expr, call) || bare(low, call) || bare(high, call),
        _ => false,
    }
}
