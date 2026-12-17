//! The types a step's expressions take, read before any row: a column's from the relation it comes
//! from, a literal's as PostgreSQL types it, an operator's and a function's as PostgreSQL resolves
//! them. An aggregate or a function PostgreSQL has no form of for its arguments is refused here,
//! over no rows too, as is a function of the server's own; an expression whose type the snail does
//! not resolve is read as before, a row at a time.

use crate::catalog::ColumnType;
use crate::error::{FUNCTION_NOT_UNIQUE, NO_OPERATOR};
use crate::{Error, Result};
use sqlparser::ast::{
    BinaryOperator, CastKind, CeilFloorKind, DateTimeField, Expr, FunctionArg, FunctionArgExpr,
    FunctionArguments, UnaryOperator, Value as SqlValue,
};

/// Each expression's type, by place, where it is resolved: looked up on every value a step reads,
/// so hashed a word at a time.
pub(super) type Types = super::hash::WordMap<*const Expr, ColumnType>;

/// A column a step reads: its qualifier, its name, and its type where it is known.
pub(super) type TypedColumn = (Option<String>, String, Option<ColumnType>);

/// An unconstrained numeric, the type of what numeric's operators and functions return.
pub(super) const NUMERIC: ColumnType = ColumnType::NumericText(None);

thread_local! {
    /// The domain each column of the step being typed is of, by its place, where its table's DDL
    /// gives it one.
    static DOMAINS: std::cell::RefCell<Vec<Option<String>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The domains of a step's columns, held while it is typed.
pub(super) struct Domains(Vec<Option<String>>);

/// Holds the domains of the columns of the step about to be typed.
pub(super) fn domains_held(domains: Vec<Option<String>>) -> Domains {
    Domains(DOMAINS.with(|d| d.replace(domains)))
}

/// The domains of the columns of the step under way.
pub(super) fn domains_now() -> Vec<Option<String>> {
    DOMAINS.with(|d| d.borrow().clone())
}

impl Drop for Domains {
    fn drop(&mut self) {
        let before = std::mem::take(&mut self.0);
        DOMAINS.with(|d| *d.borrow_mut() = before);
    }
}

/// A column by its qualifier and name, and the domain it is of.
pub(super) type NamedDomain = (Option<String>, String, Option<String>);

thread_local! {
    /// The domain each column of the query whose subqueries and LATERAL subqueries are being made
    /// is of, by its name as that query names it.
    static AROUND: std::cell::RefCell<Vec<NamedDomain>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The query a LATERAL subquery is made over, by its place, and the domains its question's
    /// columns come to once made.
    static QUESTION: std::cell::RefCell<Option<(usize, Option<Vec<Option<String>>>)>> =
        const { std::cell::RefCell::new(None) };
}

/// The domains of the columns of a query around the subqueries being made, held while they are.
pub(super) struct Around(Vec<NamedDomain>);

/// Holds the domain of each column of the query whose subqueries are about to be made.
pub(super) fn around_held(columns: Vec<NamedDomain>) -> Around {
    Around(AROUND.with(|a| a.replace(columns)))
}

impl Drop for Around {
    fn drop(&mut self) {
        let before = std::mem::take(&mut self.0);
        AROUND.with(|a| *a.borrow_mut() = before);
    }
}

/// The domain of a column of the query around, named as a subquery names it, its qualifier marked
/// once more than that query's.
pub(super) fn around_domain(qualifier: Option<&str>, name: &str) -> Option<String> {
    let q = qualifier?.strip_prefix(super::pipeline::OUTER)?;
    let q = (!q.is_empty()).then_some(q);
    AROUND.with(|a| {
        let a = a.borrow();
        let mut found = a
            .iter()
            .filter(|(cq, cn, _)| cn == name && cq.as_deref().filter(|c| !c.is_empty()) == q);
        match (found.next(), found.next()) {
            (Some((_, _, d)), None) => d.clone(),
            _ => None,
        }
    })
}

/// The LATERAL subquery made over `outer` while the guard stands, whose question's domains it keeps.
pub(super) struct Question(Option<(usize, Option<Vec<Option<String>>>)>);

pub(super) fn question_over(outer: &super::relations::Outer) -> Question {
    let at = outer as *const _ as usize;
    Question(QUESTION.with(|q| q.replace(Some((at, None)))))
}

impl Question {
    /// The domain each column of the question made over it is of, where one was made.
    pub(super) fn made(&self) -> Option<Vec<Option<String>>> {
        QUESTION.with(|q| q.borrow().as_ref().and_then(|(_, d)| d.clone()))
    }
}

impl Drop for Question {
    fn drop(&mut self) {
        let before = self.0.take();
        QUESTION.with(|q| *q.borrow_mut() = before);
    }
}

/// What a guard over no query around names until a question made over none takes it (`ALONE`),
/// and once one has (`TAKEN`): no `Outer` lies at either.
const ALONE: usize = 1;
const TAKEN: usize = 2;

/// The subquery made over no query around it while the guard stands, whose question's domains it
/// keeps: the first question made over none takes it, those made inside that one keeping none.
pub(super) fn question_alone() -> Question {
    Question(QUESTION.with(|q| q.replace(Some((ALONE, None)))))
}

/// Held while a question is made over `outer`: a question over none takes a guard `question_alone`
/// holds, and one made inside a question that took it sees no guard until it is made.
pub(super) struct Inside(Option<Option<(usize, Option<Vec<Option<String>>>)>>);

pub(super) fn question_inside(outer: Option<&super::relations::Outer>) -> Inside {
    if outer.is_some() {
        return Inside(None);
    }
    QUESTION.with(|q| {
        let mut q = q.borrow_mut();
        match q.as_mut() {
            Some(held) if held.0 == ALONE => {
                held.0 = TAKEN;
                Inside(None)
            }
            Some(held) if held.0 == TAKEN => Inside(Some(q.take())),
            _ => Inside(None),
        }
    })
}

impl Drop for Inside {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            QUESTION.with(|q| *q.borrow_mut() = before);
        }
    }
}

/// Keeps the domains of a question's columns where it is made over the query a guard names, or
/// over none where a guard over none was taken.
pub(super) fn question_made(outer: Option<&super::relations::Outer>, domains: &[Option<String>]) {
    let at = outer.map_or(TAKEN, |o| o as *const _ as usize);
    QUESTION.with(|q| {
        if let Some((_, d)) = q.borrow_mut().as_mut().filter(|(held, _)| *held == at) {
            *d = Some(domains.to_vec());
        }
    });
}

thread_local! {
    /// The domain each scalar subquery of the steps being made returns, by its place in its query,
    /// while its plan stands.
    static RETURNED: std::cell::RefCell<Vec<(usize, String)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Keeps the domain a scalar subquery returns while its plan stands.
pub(super) fn returned_held(e: &Expr, domain: String) {
    RETURNED.with(|r| r.borrow_mut().push((e as *const Expr as usize, domain)));
}

/// Lets go the domain a scalar subquery returns, its plan let go.
pub(super) fn returned_let_go(e: *const Expr) {
    let at = e as usize;
    RETURNED.with(|r| {
        let mut r = r.borrow_mut();
        if let Some(k) = r.iter().rposition(|(p, _)| *p == at) {
            r.remove(k);
        }
    });
}

/// The domain a scalar subquery returns, where its plan stands and it returns one.
fn returned_domain(e: &Expr) -> Option<String> {
    let at = e as *const Expr as usize;
    RETURNED.with(|r| r.borrow().iter().rev().find(|(p, _)| *p == at).map(|(_, d)| d.clone()))
}

/// The domain the value of an expression over a step's columns is of: a column's of a domain, a
/// cast to one, a call of the file's function returning one, a scalar subquery returning one, or
/// an element of an array of one; none for anything else.
pub(super) fn domain_in(e: &Expr, columns: &[TypedColumn]) -> Option<String> {
    domain_among(e, columns.iter().map(|(cq, cn, _)| (cq.as_deref(), cn.as_str())), columns.len())
        .or_else(|| element_domain(e, &|x| array_domain_in(x, columns)))
}

/// The domain an element read out of an array of a domain is of: a subscript with no slice, or
/// unnest of one array; `array` the domain of the array it reads, where it is of one.
pub(super) fn element_domain(e: &Expr, array: &dyn Fn(&Expr) -> Option<String>) -> Option<String> {
    use sqlparser::ast::{AccessExpr, Subscript};
    match e {
        Expr::Nested(x) => element_domain(x, array),
        Expr::CompoundFieldAccess { root, access_chain }
            if access_chain.iter().all(|a| matches!(a, AccessExpr::Subscript(Subscript::Index { .. }))) =>
        {
            array(root)
        }
        Expr::Function(f) if super::pipeline::function_name(f) == "unnest" => match call_args(f)?.as_slice() {
            [x] => array(x),
            _ => None,
        },
        _ => None,
    }
}

/// The domain an array type is an array of.
pub(super) fn array_domain(t: Option<ColumnType>) -> Option<String> {
    match t? {
        ColumnType::Composed(r) => match r.def() {
            crate::composed::Composed::Array { domain, .. } => domain.clone(),
            _ => None,
        },
        _ => None,
    }
}

/// The domain an array over a step's columns is an array of, read off its words: a column of an
/// array of a domain, or ARRAY[…] of one domain's values.
fn array_domain_in(e: &Expr, columns: &[TypedColumn]) -> Option<String> {
    let named = || columns.iter().map(|(cq, cn, _)| (cq.as_deref(), cn.as_str()));
    match e {
        Expr::Nested(x) => array_domain_in(x, columns),
        Expr::Array(a) => one_domain(a.elem.iter(), named(), columns.len()),
        Expr::Cast {
            kind: CastKind::Cast | CastKind::DoubleColon,
            data_type:
                sqlparser::ast::DataType::Array(sqlparser::ast::ArrayElemTypeDef::SquareBracket(element, _)),
            ..
        } => super::handed::domain_named(element).map(|(d, _)| d.name),
        _ => {
            let (q, n) = super::pipeline::column_of(e)?;
            match super::pipeline::naming(named(), q.as_deref(), &n).as_slice() {
                [i] => array_domain(columns[*i].2),
                _ => None,
            }
        }
    }
}

/// `domain_in` over columns by their qualifiers and names, `n` of them.
pub(super) fn domain_among<'a>(
    e: &Expr,
    columns: impl Iterator<Item = (Option<&'a str>, &'a str)> + Clone,
    n_columns: usize,
) -> Option<String> {
    match e {
        Expr::Nested(x) => return domain_among(x, columns, n_columns),
        Expr::Cast {
            kind: CastKind::Cast | CastKind::DoubleColon,
            data_type,
            ..
        } => return super::handed::domain_named(data_type).map(|(d, _)| d.name),
        // A common type of values all of one domain is that domain, as 18.6's select_common_type
        // keeps a type every input shares: COALESCE, GREATEST and LEAST, and a CASE's results with
        // its ELSE.
        Expr::Function(f) if common_of_args(f) => {
            let args = call_args(f)?;
            return one_domain(args.into_iter(), columns, n_columns);
        }
        Expr::Function(f) => return super::own::result_domain(f),
        Expr::Subquery(_) => return returned_domain(e),
        Expr::Case {
            conditions,
            else_result: Some(x),
            ..
        } => {
            let results = conditions.iter().map(|c| &c.result).chain(std::iter::once(&**x));
            return one_domain(results, columns, n_columns);
        }
        _ => {}
    }
    let (q, n) = super::pipeline::column_of(e)?;
    let found = super::pipeline::naming(columns, q.as_deref(), &n);
    let [i] = found.as_slice() else {
        return None;
    };
    DOMAINS.with(|d| {
        let d = d.borrow();
        match d.len() == n_columns {
            true => d[*i].clone(),
            false => None,
        }
    })
}

/// Whether a call's result takes its arguments' common type: COALESCE, GREATEST, LEAST.
fn common_of_args(f: &sqlparser::ast::Function) -> bool {
    let n = crate::catalog::object_name(&f.name);
    matches!(
        n.strip_prefix("pg_catalog.").unwrap_or(&n),
        "coalesce" | "greatest" | "least"
    ) && f.over.is_none()
}

/// The domain every one of some values is of, where they are all of one.
fn one_domain<'a, 'e>(
    mut es: impl Iterator<Item = &'e Expr>,
    columns: impl Iterator<Item = (Option<&'a str>, &'a str)> + Clone,
    n_columns: usize,
) -> Option<String> {
    let first = domain_among(es.next()?, columns.clone(), n_columns)?;
    es.all(|e| domain_among(e, columns.clone(), n_columns).as_deref() == Some(first.as_str()))
        .then_some(first)
}

/// The domain each column of a VALUES list is of: the one every row's value is of.
pub(super) fn values_domains(rows: &[sqlparser::ast::Parens<Vec<Expr>>]) -> Vec<Option<String>> {
    rows_domains(&rows.iter().map(|r| &r.content).collect::<Vec<_>>())
}

/// `values_domains` of a VALUES list's rows as its step reads them.
pub(super) fn rows_domains(rows: &[&Vec<Expr>]) -> Vec<Option<String>> {
    let width = rows.first().map_or(0, |r| r.len());
    let none = std::iter::empty::<(Option<&str>, &str)>;
    (0..width)
        .map(|i| one_domain(rows.iter().filter_map(|r| r.get(i)), none(), 0))
        .collect()
}

/// What the typing of a step reads: its columns, and the release whose functions it resolves.
pub(super) struct Typing<'a> {
    pub columns: &'a [TypedColumn],
    pub release: u8,
    pub types: Types,
}

/// How an argument stands for overload resolution: an integer of its width, a numeric, a float of
/// its width, a quoted literal or NULL of no type yet, or another type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arg {
    Int(ColumnType),
    Numeric,
    Float(ColumnType),
    Unknown,
    Other(ColumnType),
}

fn arg_of(t: Option<ColumnType>) -> Arg {
    match t {
        None => Arg::Unknown,
        Some(t) if t.is_integer() => Arg::Int(t),
        Some(t) if t.is_numeric() => Arg::Numeric,
        Some(t) if t.is_float() => Arg::Float(t),
        Some(t) => Arg::Other(t),
    }
}

/// The name an argument's type is written under in PostgreSQL's errors.
pub(super) fn arg_name(t: Option<ColumnType>) -> String {
    match t {
        None => "unknown".into(),
        Some(ColumnType::NumericText(_) | ColumnType::Numeric { .. }) => "numeric".into(),
        // A table's, a view's or a composite's row type, as the search path finds it.
        Some(t @ ColumnType::Composed(r))
            if matches!(r.def(), crate::composed::Composed::Record { name, .. } if name != "record") =>
        {
            crate::regs::type_shown(t)
        }
        Some(t) => t
            .pg_name()
            .split('(')
            .next()
            .unwrap_or_default()
            .trim()
            .to_string(),
    }
}

pub(super) use crate::error::NO_FUNCTION;

/// PostgreSQL's refusal of a call no form of the function takes, the function named as the call
/// names it.
pub(super) fn no_form(name: &str, args: &[Option<ColumnType>]) -> Error {
    Error::new(format!(
        "function {name}({}) does not exist{NO_FUNCTION}",
        args.iter()
            .map(|t| arg_name(*t))
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

/// Whether pg_catalog holds an operator of the symbol of the kind (`b` between two operands, `l`
/// before one) in the release.
fn catalog_holds(symbol: &str, kind: char, release: u8) -> bool {
    crate::pgcatalog::built_in("pg_operator", release).iter().any(|r| {
        r.get("oprname").cloned().flatten().as_deref() == Some(symbol)
            && r.get("oprkind").cloned().flatten().as_deref() == Some(&kind.to_string()[..])
    })
}

/// Whether a type is of PostgreSQL's numeric category that a number written as one takes: an
/// integer, a numeric or a float.
fn numeric(t: ColumnType) -> bool {
    t.is_integer() || t.is_numeric() || t.is_float()
}

/// Whether pg_catalog holds an infix operator `symbol` whose operands are both of the numeric
/// category, the only types a number casts to without being told.
fn numeric_operator(symbol: &str, release: u8) -> bool {
    let of_numbers = |oid: Option<String>| {
        oid.and_then(|o| o.parse().ok())
            .and_then(|o| crate::pgcatalog::built_in_by("pg_type", "oid", o, release))
            .is_some_and(|t| t.get("typcategory").cloned().flatten().as_deref() == Some("N"))
    };
    crate::pgcatalog::built_in("pg_operator", release).iter().any(|r| {
        r.get("oprname").cloned().flatten().as_deref() == Some(symbol)
            && r.get("oprkind").cloned().flatten().as_deref() == Some("b")
            && of_numbers(r.get("oprleft").cloned().flatten())
            && of_numbers(r.get("oprright").cloned().flatten())
    })
}

/// PostgreSQL's refusal of an operator no form of it takes, each side by its type's name.
pub(super) fn no_operator(left: &str, op: &str, right: &str) -> Error {
    crate::error::no_operator(Some(left), op, right)
}

/// A refusal of a call no form of a function takes, the function named as the call writes it, in
/// its schema where it names one; any other refusal as it is.
fn named_as_written(e: Error, name: &str, written: &str) -> Error {
    let bare = format!("function {name}(");
    match e.0.strip_prefix(&bare) {
        Some(rest) if written != name && e.sqlstate() == Some("42883") => {
            Error::new(format!("function {written}({rest}"))
        }
        _ => e,
    }
}

/// The wider of two integers, as PostgreSQL's operators across integer widths return.
pub(super) fn wider(a: ColumnType, b: ColumnType) -> ColumnType {
    let rank = |t: ColumnType| match t {
        ColumnType::Int2 => 0,
        ColumnType::Int4 => 1,
        _ => 2,
    };
    if rank(a) >= rank(b) {
        a
    } else {
        b
    }
}

/// A number literal's type: an integer of the narrowest of integer and bigint that holds it, else
/// a numeric.
fn number_type(s: &str) -> ColumnType {
    let t = s.trim();
    let digits = t.strip_prefix(['-', '+']).unwrap_or(t);
    if !digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit()) {
        if t.parse::<i32>().is_ok() {
            return ColumnType::Int4;
        }
        if t.parse::<i64>().is_ok() {
            return ColumnType::Int8;
        }
    }
    NUMERIC
}

/// The type an instant's, a date's, a clock's or an interval's sum or difference returns, as
/// pg_operator gives it; an untyped literal added to an instant read as an interval.
fn clock_arithmetic(
    op: &BinaryOperator,
    a: Option<ColumnType>,
    b: Option<ColumnType>,
) -> Option<ColumnType> {
    use ColumnType as C;
    let plus = *op == BinaryOperator::Plus;
    let interval = |t: &C| matches!(t, C::Interval { .. });
    let instant = |t: &C| matches!(t, C::Timestamptz | C::Timestamp(_));
    Some(match (a.map(super::clock::base), b.map(super::clock::base)) {
        (Some(t), Some(i)) if instant(&t) && interval(&i) => t,
        (Some(t), None) if plus && instant(&t) => t,
        (Some(i), Some(t)) if plus && instant(&t) && interval(&i) => t,
        (Some(C::Date), Some(i)) if interval(&i) => C::Timestamp(None),
        (Some(i), Some(C::Date)) if plus && interval(&i) => C::Timestamp(None),
        (Some(C::Date), Some(n)) if n.is_integer() => C::Date,
        (Some(n), Some(C::Date)) if plus && n.is_integer() => C::Date,
        (Some(C::Date), Some(C::Date)) if !plus => C::Int4,
        (Some(t), Some(u)) if !plus && instant(&t) && t == u => C::Interval {
            range: crate::times::INTERVAL_FULL_RANGE,
            precision: None,
        },
        (Some(i), Some(j)) if interval(&i) && interval(&j) => i,
        (Some(t @ (C::Time(_) | C::Timetz(_))), Some(i)) if interval(&i) => t,
        _ => return None,
    })
}

/// The type an arithmetic operator returns over two numbers, where both are resolved.
fn arithmetic(a: Option<ColumnType>, b: Option<ColumnType>) -> Option<ColumnType> {
    match (arg_of(a), arg_of(b)) {
        (Arg::Int(x), Arg::Int(y)) => Some(wider(x, y)),
        (Arg::Int(x), Arg::Unknown) | (Arg::Unknown, Arg::Int(x)) => Some(x),
        (Arg::Numeric, Arg::Int(_) | Arg::Numeric | Arg::Unknown)
        | (Arg::Int(_) | Arg::Unknown, Arg::Numeric) => Some(NUMERIC),
        (Arg::Float(ColumnType::Float4), Arg::Float(ColumnType::Float4))
        | (Arg::Float(ColumnType::Float4), Arg::Unknown)
        | (Arg::Unknown, Arg::Float(ColumnType::Float4)) => Some(ColumnType::Float4),
        (Arg::Float(_), Arg::Int(_) | Arg::Numeric | Arg::Float(_) | Arg::Unknown)
        | (Arg::Int(_) | Arg::Numeric | Arg::Unknown, Arg::Float(_)) => Some(ColumnType::Float8),
        _ => None,
    }
}

/// The type PostgreSQL's select_common_type finds for expressions read together, `context` naming
/// them in its refusal: an untyped literal takes the others' type, text where every one is untyped;
/// of two numbers, or two instants, the one the other is implicitly cast to; of two strings, the
/// first's, but `name` over a varchar or a bpchar, which casts to it unasked where it casts back only
/// on assignment; any other two only where they are one. Types that differ only in their modifier
/// take none.
pub(super) fn common_type(ts: &[Option<ColumnType>], context: &str) -> Result<ColumnType> {
    use ColumnType as C;
    let place = |t: ColumnType| -> Option<(u8, u8)> {
        Some(match t {
            C::Int2 => (0, 0),
            C::Int4 => (0, 1),
            C::Int8 => (0, 2),
            t if t.is_numeric() => (0, 3),
            C::Float4 => (0, 4),
            C::Float8 => (0, 5),
            C::Text(_) | C::Bpchar(_) | C::Name => (1, 0),
            C::Date => (2, 0),
            C::Timestamp(_) => (2, 1),
            C::Timestamptz | C::TimestamptzRounded(_) => (2, 2),
            C::Time(_) => (3, 0),
            C::Timetz(_) => (3, 1),
            _ => return None,
        })
    };
    let unmodified = |t: ColumnType| match t {
        C::Text(Some(_)) => C::Text(Some(C::VARCHAR)),
        C::Bpchar(_) => C::Bpchar(None),
        t if t.is_numeric() => NUMERIC,
        t => super::clock::base(t),
    };
    let mut out: Option<ColumnType> = None;
    for &t in ts.iter().flatten() {
        let Some(p) = out else {
            out = Some(t);
            continue;
        };
        if p == t {
            continue;
        }
        if t == C::Name && matches!(p, C::Text(Some(_)) | C::Bpchar(_)) {
            out = Some(t);
            continue;
        }
        // An oid is the preferred type its integers are cast to; a reg* type takes them too,
        // and an oid and a reg* type each the other's, so the first stands.
        if p.is_oid() && (t.is_integer() || t.is_oid()) {
            continue;
        }
        if t.is_oid() && p.is_integer() {
            out = Some(t);
            continue;
        }
        // A vector meets its elements' array as that array.
        if crate::composed::array_type(p) == t {
            out = Some(t);
            continue;
        }
        if crate::composed::array_type(t) == p {
            continue;
        }
        // Arrays of one element, of a domain or of none, meet as the first: each casts to the other
        // unasked.
        let vector = crate::composed::is_vector;
        if element_of(p).zip(element_of(t)).is_some_and(|(x, y)| x == y) && !vector(p) && !vector(t) {
            continue;
        }
        match (place(p), place(t)) {
            (Some((a, x)), Some((b, y))) if a == b && y > x => out = Some(unmodified(t)),
            (Some((a, x)), Some((b, y))) if a == b && (y < x || a == 1) => {
                out = Some(unmodified(p))
            }
            _ if unmodified(p) == unmodified(t) => out = Some(unmodified(p)),
            _ => {
                // A composite of the file's named as the search path finds it.
                let named = |t: ColumnType| match t {
                    C::Composed(r) => match r.def() {
                        crate::composed::Composed::Record { name, .. } if name != "record" => {
                            crate::regs::file_type_shown(name)
                        }
                        _ => t.pg_name(),
                    },
                    _ => t.pg_name(),
                };
                return Err(Error::new(format!(
                    "{context} types {} and {} cannot be matched",
                    named(p),
                    named(t)
                )))
            }
        }
    }
    Ok(out.unwrap_or(C::Text(None)))
}

/// What names a row constructor whose fields are named by the columns its values read: a
/// relation's whole row read from a query inside the step that reads the relation.
pub(super) const WHOLE: &str = "\u{3}whole";

/// A relation's whole row read from a query inside its step: a row of its columns, each field
/// named by its column.
pub(super) fn whole_row(columns: Vec<Expr>) -> Expr {
    let name = sqlparser::ast::Ident::with_quote('"', WHOLE);
    let args = columns
        .into_iter()
        .map(|c| sqlparser::ast::FunctionArg::Unnamed(sqlparser::ast::FunctionArgExpr::Expr(c)))
        .collect();
    super::relations::called_with(&vec![name].into(), args)
}

/// A record of no declared type, each field named by the column its value reads.
fn fields_named(t: ColumnType, parts: &[&Expr]) -> ColumnType {
    use crate::composed::Composed;
    let ColumnType::Composed(r) = t else {
        return t;
    };
    let Composed::Record { fields, .. } = r.def() else {
        return t;
    };
    let fields = fields
        .iter()
        .zip(parts)
        .map(|(f, x)| {
            let mut f = f.clone();
            if let Some((_, n)) = super::pipeline::column_of(x) {
                f.name = n;
            }
            f
        })
        .collect();
    crate::composed::type_of(Composed::Record {
        name: "record".into(),
        fields,
    })
}

/// The type an ARRAY's elements take, as PostgreSQL's transformArrayExpr finds it: their common
/// type, row constructors' records that differ all `record`, alone or in arrays, each element then
/// held as one of them.
pub(super) fn array_element_type(ts: &[Option<ColumnType>]) -> Result<ColumnType> {
    use crate::composed::{is_vector, shapes, Composed, SHAPED};
    let anonymous = |t: ColumnType| {
        matches!(t, ColumnType::Composed(r)
            if matches!(r.def(), Composed::Record { name, .. } if name == "record" || name == SHAPED))
    };
    let own = |t: ColumnType| element_of(t).filter(|_| !is_vector(t)).unwrap_or(t);
    let mut held: Vec<ColumnType> = Vec::new();
    for t in ts.iter().flatten().map(|&t| own(t)).filter(|&t| anonymous(t)) {
        for s in shapes(t).unwrap_or_else(|| vec![t]) {
            if !held.contains(&s) {
                held.push(s);
            }
        }
    }
    let Some(&first) = held.first().filter(|_| held.len() > 1) else {
        return common_type(ts, "ARRAY");
    };
    let met: Vec<Option<ColumnType>> = ts
        .iter()
        .map(|t| {
            t.map(|t| match own(t) {
                e if e != t && anonymous(e) => array_of(first),
                e if anonymous(e) => first,
                _ => t,
            })
        })
        .collect();
    let t = common_type(&met, "ARRAY")?;
    let shaped = crate::composed::shaped_of(&held);
    Ok(if t == first {
        shaped
    } else if t == array_of(first) {
        array_of(shaped)
    } else {
        t
    })
}

/// An array of a type.
pub(crate) fn array_of(element: ColumnType) -> ColumnType {
    crate::composed::type_of(crate::composed::Composed::Array {
        element,
        domain: None,
    })
}

/// An array type's element type.
pub(crate) fn element_of(ty: ColumnType) -> Option<ColumnType> {
    match ty {
        ColumnType::Composed(r) => match r.def() {
            crate::composed::Composed::Array { element, .. }
            | crate::composed::Composed::Vector { element } => Some(*element),
            _ => None,
        },
        _ => None,
    }
}

/// The element a fixed-length type's subscript gives, as PostgreSQL's raw subscripting gives it:
/// a point's or a line's double precision, an lseg's or a box's point, a name's `"char"`.
pub(crate) fn raw_element_of(ty: ColumnType) -> Option<ColumnType> {
    use crate::geo::GeoKind;
    Some(match ty {
        ColumnType::Geometric(GeoKind::Point | GeoKind::Line) => ColumnType::Float8,
        ColumnType::Geometric(GeoKind::Lseg | GeoKind::Box) => {
            ColumnType::Geometric(GeoKind::Point)
        }
        ColumnType::Name => ColumnType::Char,
        _ => return None,
    })
}

/// The arguments of a call as expressions; none where they are not plain.
fn call_args(f: &sqlparser::ast::Function) -> Option<Vec<&Expr>> {
    match &f.args {
        FunctionArguments::None => Some(Vec::new()),
        FunctionArguments::List(l) => l
            .args
            .iter()
            .map(|a| match a {
                FunctionArg::Unnamed(FunctionArgExpr::Expr(x)) => Some(x),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

impl Typing<'_> {
    fn column(&self, e: &Expr) -> Option<ColumnType> {
        let (q, n) = super::pipeline::column_of(e)?;
        match super::pipeline::naming(
            self.columns
                .iter()
                .map(|(cq, cn, _)| (cq.as_deref(), cn.as_str())),
            q.as_deref(),
            &n,
        )
        .as_slice()
        {
            [i] => self.columns.get(*i)?.2,
            _ => None,
        }
    }

    /// The domain a column an expression names is of, where its table's DDL gives it one.
    fn domain(&self, e: &Expr) -> Option<String> {
        domain_in(e, self.columns)
    }

    /// An expression's type, where the snail resolves it, each sub-expression's recorded.
    pub fn type_of(&mut self, e: &Expr) -> Result<Option<ColumnType>> {
        let t = self.resolve(e)?;
        let t = self.of_domain(e, t);
        if let Some(t) = t {
            self.types.insert(e as *const Expr, t);
        }
        Ok(t)
    }

    /// An array a call or `||` makes, of a domain as 18.6's resolution of polymorphic types keeps
    /// it: array_agg's and array_fill's of a value of a domain; `||`'s, array_append's,
    /// array_prepend's, array_cat's, array_remove's and array_replace's where every argument is of
    /// the one domain, an array of it or a value of it, else of the base type; a slice's of an
    /// array of a domain.
    fn of_domain(&self, e: &Expr, t: Option<ColumnType>) -> Option<ColumnType> {
        use sqlparser::ast::AccessExpr;
        let Some(element) = t.filter(|t| !crate::composed::is_vector(*t)).and_then(element_of) else {
            return t;
        };
        let typed = |x: &Expr| self.types.get(&(x as *const Expr)).copied();
        let of = |x: &Expr| array_domain(typed(x)).or_else(|| self.domain(x));
        let made = |d: Option<String>| match d {
            Some(d) => crate::composed::type_of(crate::composed::Composed::Array {
                element,
                domain: Some(d),
            }),
            None => array_of(element),
        };
        let shared = |xs: &[&Expr]| {
            let first = of(xs.first()?)?;
            xs.iter().all(|x| of(x).as_deref() == Some(first.as_str())).then_some(first)
        };
        match e {
            // ARRAY(SELECT c FROM t): of the domain t's column c is of.
            Expr::Function(f) if matches!(f.args, FunctionArguments::Subquery(_)) => {
                use sqlparser::ast::{SelectItem, SetExpr, TableFactor};
                let FunctionArguments::Subquery(q) = &f.args else {
                    return t;
                };
                let SetExpr::Select(s) = q.body.as_ref() else {
                    return t;
                };
                let column = match s.projection.as_slice() {
                    [SelectItem::UnnamedExpr(c) | SelectItem::ExprWithAlias { expr: c, .. }] => {
                        super::pipeline::column_of(c).map(|(_, n)| n)
                    }
                    _ => None,
                };
                match (s.from.as_slice(), column) {
                    ([one], Some(c)) if one.joins.is_empty() => match &one.relation {
                        TableFactor::Table { name, args: None, .. } => {
                            let table = crate::catalog::object_name(name);
                            super::handed::column_domain(&table, &c).map_or(t, |d| Some(made(Some(d))))
                        }
                        _ => t,
                    },
                    _ => t,
                }
            }
            Expr::Function(f) => {
                let args = call_args(f).unwrap_or_default();
                match (super::pipeline::function_name(f).as_str(), args.as_slice()) {
                    ("array_agg" | "array_fill", [x, ..]) if typed(x).and_then(element_of).is_none() => {
                        self.domain(x).map_or(t, |d| Some(made(Some(d))))
                    }
                    (
                        "array_append" | "array_prepend" | "array_cat" | "array_remove" | "array_replace",
                        [_, _, ..],
                    ) => Some(made(shared(&args))),
                    _ => t,
                }
            }
            Expr::BinaryOp {
                left,
                op: BinaryOperator::StringConcat,
                right,
            } => Some(made(shared(&[left.as_ref(), right.as_ref()]))),
            Expr::CompoundFieldAccess { root, access_chain }
                if access_chain.iter().all(|a| matches!(a, AccessExpr::Subscript(_))) =>
            {
                array_domain(typed(root)).and(typed(root)).or(t)
            }
            _ => t,
        }
    }

    /// An expression standing where a truth stands, typed as PostgreSQL's coerce_to_boolean types
    /// it, `clause` naming where: a quoted literal read by boolean's input before any row, refused
    /// where it reads as none; an expression of another type refused in PostgreSQL's words.
    pub fn condition(&mut self, e: &Expr, clause: &str) -> Result<()> {
        if let Some(Some(s)) = untyped(e) {
            return match super::question::truth(s) {
                Some(_) => Ok(()),
                None => Err(Error::new(format!(
                    "invalid input syntax for type boolean: \"{s}\""
                ))),
            };
        }
        match self.type_of(e)? {
            Some(t) if t != ColumnType::Boolean => Err(Error::new(format!(
                "argument of {clause} must be type boolean, not type {}",
                type_name(t)
            ))),
            _ => Ok(()),
        }
    }

    /// A subscripted column's assignment (`image::ASSIGNED`), its column's type: the value taken by
    /// assignment as an element of a type PostgreSQL subscripts from 0, or as the type itself for a
    /// slice; each subscript an integer.
    fn assigned(&mut self, parts: Vec<&Expr>) -> Result<Option<ColumnType>> {
        let [column, value, subs @ ..] = parts.as_slice() else {
            return Ok(None);
        };
        if matches!(value, Expr::Function(f) if super::pipeline::function_name(f) == super::image::DEFAULTED) {
            return Err(super::image::default_refused());
        }
        let ty = self.type_of(column)?;
        let given = self.type_of(value)?;
        let mut sliced = false;
        for s in subs {
            let bounds = match s {
                Expr::Function(f) if super::pipeline::function_name(f) == super::image::SLICED => {
                    sliced = true;
                    super::pipeline::parts_of(s)
                }
                s => vec![*s],
            };
            for b in bounds {
                if matches!(b, Expr::Function(f) if super::pipeline::function_name(f) == super::image::OMITTED) {
                    continue;
                }
                match self.type_of(b)? {
                    Some(t) if !t.is_integer() && !crate::catalog::assignable(t, ColumnType::Int4) => {
                        return Err(Error::coded("42804", "array subscript must have type integer"))
                    }
                    _ => {}
                }
            }
        }
        let Some(ty) = ty else {
            return Ok(None);
        };
        let named = super::pipeline::column_of(column).map(|(_, n)| n).unwrap_or_default();
        let array = matches!(ty, ColumnType::Composed(r)
            if matches!(r.def(), crate::composed::Composed::Array { .. }));
        let wanted = match (raw_element_of(ty), element_of(ty)) {
            (Some(el), _) => match sliced {
                true => ty,
                false => el,
            },
            (None, Some(el)) if array => match sliced {
                true => ty,
                false => el,
            },
            (None, Some(_)) => {
                return Err(Error::new(format!(
                    "an element of the array \"{named}\" assigned is not read"
                )))
            }
            (None, None) => {
                return Err(Error::coded(
                    "42804",
                    format!(
                        "cannot subscript type {} because it does not support subscripting",
                        type_name(ty)
                    ),
                ))
            }
        };
        if let Some(g) = given.filter(|&g| g != wanted && !crate::catalog::assignable(g, wanted)) {
            return Err(Error::coded(
                "42804",
                format!(
                    "subscripted assignment to \"{named}\" requires type {} but expression is of \
                     type {}\nHINT:  You will need to rewrite or cast the expression.",
                    type_name(wanted),
                    type_name(g)
                ),
            ));
        }
        Ok(Some(ty))
    }

    fn resolve(&mut self, e: &Expr) -> Result<Option<ColumnType>> {
        Ok(match e {
            // A scalar subquery's type is its column's, given before the step is typed, and ARRAY of
            // one an array of it; EXISTS, and IN, ANY or ALL over a subquery, are truths.
            Expr::Subquery(_) => self.types.get(&(e as *const Expr)).copied(),
            Expr::Function(f) if super::pipeline::is_array_of(f) => {
                self.types.get(&(e as *const Expr)).copied()
            }
            Expr::Exists { .. } => Some(ColumnType::Boolean),
            Expr::InSubquery { expr, .. } => {
                self.type_of(expr)?;
                Some(ColumnType::Boolean)
            }
            Expr::AnyOp { left, right, .. } | Expr::AllOp { left, right, .. }
                if super::image::marked(right).is_some() =>
            {
                let (name, array) = super::image::marked(right).unwrap();
                // LIKE's operator asks each element as its pattern.
                if super::image::like_named(name).is_some() {
                    let (a, b) = (self.type_of(left)?, self.type_of(array)?);
                    let element = match b {
                        Some(t) => match element_of(t) {
                            Some(e) => Some(e),
                            None => {
                                return Err(Error::new(
                                    "op ANY/ALL (array) requires array on right side",
                                ))
                            }
                        },
                        None => None,
                    };
                    statistics_operator(name, a, element)?;
                    super::ops::like_form(name, a, element, left, array)?;
                    return Ok(Some(ColumnType::Boolean));
                }
                let (a, b) = (self.type_of(left)?, self.type_of(array)?);
                super::image::over_array_operands(name, a, b, left, array)?;
                Some(ColumnType::Boolean)
            }
            Expr::AnyOp { left, right, .. } | Expr::AllOp { left, right, .. }
                if matches!(right.as_ref(), Expr::Subquery(_)) =>
            {
                self.type_of(left)?;
                Some(ColumnType::Boolean)
            }
            _ if super::pipeline::row_against_subquery(e) => {
                self.type_of(super::pipeline::row_and_subquery(e).unwrap().0)?;
                Some(ColumnType::Boolean)
            }
            Expr::AnyOp {
                left,
                compare_op,
                right,
                ..
            }
            | Expr::AllOp {
                left,
                compare_op,
                right,
            } => {
                let a = self.type_of(left)?;
                // A record beside an array's element of another type, its elements or none.
                if let Some(element) = self.type_of(right)?.and_then(element_of) {
                    record_beside(&compare_op.to_string(), a, Some(element))?;
                }
                Some(ColumnType::Boolean)
            }
            Expr::Identifier(_) | Expr::CompoundIdentifier(_) => self.column(e),
            Expr::Nested(x) => self.type_of(x)?,
            // A COLLATE over a type no collation orders is refused as it is typed, before the
            // collation's name is looked up; an untyped literal is let go.
            Expr::Collate { expr, .. } => match self.type_of(expr)? {
                Some(t) if !super::collate::collatable(t) => {
                    let named = self.domain(expr).unwrap_or_else(|| type_name(t));
                    return Err(Error::new(format!(
                        "collations are not supported by type {named}"
                    )));
                }
                t => t,
            },
            Expr::Value(v) => match &v.value {
                SqlValue::Number(s, _) => Some(number_type(s)),
                SqlValue::Boolean(_) => Some(ColumnType::Boolean),
                _ => None,
            },
            Expr::Cast {
                kind: CastKind::Cast | CastKind::DoubleColon,
                expr,
                data_type,
                ..
            } if empty_records(expr, data_type).is_some() => empty_records(expr, data_type),
            Expr::Cast {
                kind: CastKind::Cast | CastKind::DoubleColon,
                expr,
                data_type,
                ..
            } if names_records(data_type) => Some(records_cast(self.type_of(expr)?)?),
            Expr::Cast {
                kind: CastKind::Cast | CastKind::DoubleColon,
                expr,
                data_type,
                ..
            } => {
                let from = self.type_of(expr)?;
                let to = crate::catalog::held_type(data_type)
                    .ok()
                    .or_else(|| crate::composed::resolve(data_type))
                    .or_else(|| super::handed::domain_named(data_type).and_then(|(d, _)| d.base_type))
                    .or_else(|| super::prng::is_void(data_type).then_some(super::prng::VOID));
                if to != from && to != Some(ColumnType::Bytes) {
                    written(from)?;
                }
                to
            }
            Expr::TypedString(t) => crate::catalog::held_type(&t.data_type).ok(),
            Expr::Interval(_) => Some(super::calls::full_interval()),
            // A field of a composite by its name.
            Expr::CompoundFieldAccess { root, access_chain }
                if matches!(
                    access_chain.as_slice(),
                    [sqlparser::ast::AccessExpr::Dot(Expr::Identifier(_))]
                ) =>
            {
                let t = self.type_of(root)?;
                let [sqlparser::ast::AccessExpr::Dot(Expr::Identifier(i))] = access_chain.as_slice()
                else {
                    unreachable!()
                };
                // A record no type names, of a call of a set of records of no OUT parameters or of
                // a subquery, has no field 18.6's parser knows.
                let mut bare = root.as_ref();
                while let Expr::Nested(x) = bare {
                    bare = x;
                }
                let unknown = match bare {
                    Expr::Function(f) if super::own::selected::records_of_none(f) => true,
                    Expr::Subquery(_) => true,
                    _ => super::image::nameless(root, self.columns),
                };
                match t {
                    Some(ColumnType::Composed(r)) => match r.def() {
                        crate::composed::Composed::Record { name, fields } => {
                            let n = crate::catalog::ident(i);
                            // One of several records has no field the parser knows either.
                            let shaped = name == crate::composed::SHAPED;
                            let anonymous = name == "record" || shaped;
                            match fields
                                .iter()
                                .find(|f| f.name == n)
                                .filter(|_| !(anonymous && unknown || shaped))
                            {
                                Some(f) => Some(f.ty),
                                None if anonymous => {
                                    return Err(Error::coded(
                                        "42703",
                                        format!("could not identify column \"{n}\" in record data type"),
                                    ))
                                }
                                None => {
                                    return Err(Error::new(format!(
                                        "column \"{n}\" not found in data type {}",
                                        crate::regs::file_type_shown(name)
                                    )))
                                }
                            }
                        }
                        _ => return Err(not_composite(i, self.domain(root), t)),
                    },
                    Some(_) => return Err(not_composite(i, self.domain(root), t)),
                    None => None,
                }
            }
            // A field of a field, refused where the record before a name is one no type names.
            Expr::CompoundFieldAccess { root, access_chain }
                if access_chain.len() > 1
                    && access_chain
                        .iter()
                        .all(|a| matches!(a, sqlparser::ast::AccessExpr::Dot(Expr::Identifier(_)))) =>
            {
                let mut t = self.type_of(root)?;
                let mut unknown = super::image::nameless(root, self.columns);
                // A field of a relation's whole row is its column.
                let whole = super::image::whole_row(root, self.columns);
                for (k, a) in access_chain.iter().enumerate() {
                    let sqlparser::ast::AccessExpr::Dot(Expr::Identifier(i)) = a else {
                        unreachable!()
                    };
                    let Some(ColumnType::Composed(r)) = t else {
                        break;
                    };
                    let crate::composed::Composed::Record { name, fields } = r.def() else {
                        break;
                    };
                    let n = crate::catalog::ident(i);
                    let anonymous = name == "record" || name == crate::composed::SHAPED;
                    if anonymous && (unknown || name == crate::composed::SHAPED) {
                        return Err(Error::coded(
                            "42703",
                            format!("could not identify column \"{n}\" in record data type"),
                        ));
                    }
                    t = fields.iter().find(|f| f.name == n).map(|f| f.ty);
                    unknown = !(k == 0 && whole);
                }
                None
            }
            // An element of an array by its subscripts; a slice among them, the array.
            Expr::CompoundFieldAccess { root, access_chain }
                if access_chain
                    .iter()
                    .all(|a| matches!(a, sqlparser::ast::AccessExpr::Subscript(_))) =>
            {
                let t = self.type_of(root)?;
                // Each subscript is coerced to integer by assignment: refused before any row where
                // its type has no such cast, as PostgreSQL's parser refuses it.
                for x in super::pipeline::subscripts(access_chain) {
                    if self.type_of(x)?.is_some_and(|s| {
                        !(s.is_integer() || s.is_numeric() || s.is_float() || s.is_oid())
                    }) {
                        return Err(Error::new("array subscript must have type integer"));
                    }
                }
                let sliced = access_chain.iter().any(|a| {
                    matches!(
                        a,
                        sqlparser::ast::AccessExpr::Subscript(
                            sqlparser::ast::Subscript::Slice { .. }
                        )
                    )
                });
                match (t.and_then(element_of), t.and_then(raw_element_of)) {
                    (Some(e), _) if sliced => Some(array_of(e)),
                    (Some(e), _) => Some(e),
                    (None, Some(_)) if sliced => t,
                    (None, raw) => raw,
                }
            }
            // An ARRAY's elements take one type; an array among them is a dimension of it.
            Expr::Array(a) => {
                let mut ts = Vec::with_capacity(a.elem.len());
                for x in &a.elem {
                    ts.push(self.type_of(x)?);
                }
                if a.elem.is_empty() {
                    None
                } else {
                    let t = array_element_type(&ts)?;
                    let columns = self.columns.iter().map(|(cq, cn, _)| (cq.as_deref(), cn.as_str()));
                    // A vector among them is an element, as PostgreSQL's parser takes it; values
                    // all of one domain make an array of the domain.
                    Some(if element_of(t).is_some() && !crate::composed::is_vector(t) {
                        t
                    } else if let Some(d) = one_domain(a.elem.iter(), columns, self.columns.len()) {
                        crate::composed::type_of(crate::composed::Composed::Array {
                            element: t,
                            domain: Some(d),
                        })
                    } else {
                        array_of(t)
                    })
                }
            }
            // A number written with its minus is one constant, as PostgreSQL's grammar folds it.
            Expr::UnaryOp {
                op: UnaryOperator::Minus,
                expr,
            } if matches!(expr.as_ref(), Expr::Value(v) if matches!(v.value, SqlValue::Number(..))) =>
            {
                let Expr::Value(v) = expr.as_ref() else {
                    unreachable!()
                };
                let SqlValue::Number(s, _) = &v.value else {
                    unreachable!()
                };
                Some(number_type(&format!("-{s}")))
            }
            Expr::UnaryOp {
                op:
                    op @ (UnaryOperator::Plus
                    | UnaryOperator::PGAbs
                    | UnaryOperator::PGSquareRoot
                    | UnaryOperator::PGCubeRoot
                    | UnaryOperator::BitwiseNot),
                expr,
            } => {
                let t = self.type_of(expr)?;
                super::ops::prefix_type(op, t, expr)?
            }
            Expr::UnaryOp {
                op: UnaryOperator::Minus,
                expr,
            } => {
                let t = self.type_of(expr)?;
                t.filter(|t| t.is_integer() || t.is_numeric() || t.is_float())
                    .map(|t| if t.is_numeric() { NUMERIC } else { t })
            }
            Expr::UnaryOp {
                op: UnaryOperator::Not,
                expr,
            } => {
                self.condition(expr, "NOT")?;
                Some(ColumnType::Boolean)
            }
            Expr::IsNull(x) | Expr::IsNotNull(x) => {
                self.type_of(x)?;
                Some(ColumnType::Boolean)
            }
            // A call of pg_catalog's is_normalized, of the text and the form it names.
            Expr::IsNormalized { expr, form, .. } => {
                let mut args = vec![self.type_of(expr)?];
                if form.is_some() {
                    args.push(None);
                }
                strings("is_normalized", &args).map_err(|e| {
                    named_as_written(e, "is_normalized", "pg_catalog.is_normalized")
                })?;
                Some(ColumnType::Boolean)
            }
            // IS JSON of a string, a json, a jsonb or a bytea.
            Expr::IsJson { expr, .. } => {
                use crate::textual::Textual;
                match self.type_of(expr)? {
                    None
                    | Some(
                        ColumnType::Text(_)
                        | ColumnType::Bpchar(_)
                        | ColumnType::Name
                        | ColumnType::Bytes
                        | ColumnType::Textual(Textual::Json | Textual::Jsonb),
                    ) => {}
                    Some(t) => {
                        return Err(Error::new(format!(
                            "cannot use type {} in IS JSON predicate",
                            type_name(t)
                        )))
                    }
                }
                Some(ColumnType::Boolean)
            }
            Expr::IsTrue(x)
            | Expr::IsNotTrue(x)
            | Expr::IsFalse(x)
            | Expr::IsNotFalse(x)
            | Expr::IsUnknown(x)
            | Expr::IsNotUnknown(x) => {
                let clause = match e {
                    Expr::IsTrue(_) => "IS TRUE",
                    Expr::IsNotTrue(_) => "IS NOT TRUE",
                    Expr::IsFalse(_) => "IS FALSE",
                    Expr::IsNotFalse(_) => "IS NOT FALSE",
                    Expr::IsUnknown(_) => "IS UNKNOWN",
                    _ => "IS NOT UNKNOWN",
                };
                self.condition(x, clause)?;
                Some(ColumnType::Boolean)
            }
            Expr::InList { expr, list, negated } => {
                let t = self.type_of(expr)?;
                // A row IN a list as PostgreSQL's parser refuses it, where it is not written as the
                // OR of its rows' comparisons (`spelled::rows_in`).
                if super::pipeline::row_parts(expr).is_some() {
                    super::spelled::rows_in_refused(e, &mut |x, with| {
                        let u = self.type_of(x)?;
                        match (with, u) {
                            (Some((op, field)), u) => {
                                let f = self.type_of(field)?;
                                compared(&op.to_string(), (f, field), (u, x))
                            }
                            (None, _) if super::image::unknown(x) => Err(Error::new(
                                "input of anonymous composite types is not implemented",
                            )),
                            (None, Some(u)) => Err(Error::new(format!(
                                "operator does not exist: record {} {}{NO_OPERATOR}",
                                if *negated { "<>" } else { "=" },
                                type_name(u)
                            ))),
                            (None, None) => Ok(()),
                        }
                    })?;
                }
                let row = super::pipeline::row_parts(expr).is_some();
                for x in list {
                    let u = self.type_of(x)?;
                    // Each member compared as `=` is, or `<>` under NOT IN, as 18.6 reads a list of
                    // no common type.
                    if !row {
                        compared(if *negated { "<>" } else { "=" }, (t, expr), (u, x))?;
                    }
                    arrays_met("=", t, u)?;
                    statistics_operator("=", t, u)?;
                }
                Some(ColumnType::Boolean)
            }
            Expr::SimilarTo {
                expr,
                pattern,
                escape_char,
                ..
            } => {
                let (t, u) = (self.type_of(expr)?, self.type_of(pattern)?);
                if let Some(c) = escape_char {
                    self.type_of(c)?;
                }
                statistics_operator("~", t, u)?;
                Some(ColumnType::Boolean)
            }
            // A pattern of LIKE, or of ILIKE, is `~~` or `~~*`.
            Expr::Like {
                negated,
                expr,
                pattern,
                escape_char,
                ..
            }
            | Expr::ILike {
                negated,
                expr,
                pattern,
                escape_char,
                ..
            } => {
                let (t, u) = (self.type_of(expr)?, self.type_of(pattern)?);
                if let Some(c) = escape_char {
                    self.type_of(c)?;
                }
                let op = match (matches!(e, Expr::ILike { .. }), *negated) {
                    (false, false) => "~~",
                    (false, true) => "!~~",
                    (true, false) => "~~*",
                    (true, true) => "!~~*",
                };
                statistics_operator(op, t, u)?;
                super::ops::like_form(op, t, u, expr, pattern)?;
                Some(ColumnType::Boolean)
            }
            Expr::IsDistinctFrom(a, b) | Expr::IsNotDistinctFrom(a, b) => {
                let (t, u) = (self.type_of(a)?, self.type_of(b)?);
                arrays_met("=", t, u)?;
                // Two rows of one length are compared column by column, as the statement is
                // written before it is typed (`spelled::between_written`); of two lengths, refused
                // as make_row_distinct_op refuses them.
                if let (Some(Ok(x)), Some(Ok(y))) =
                    (super::pipeline::row_parts(a), super::pipeline::row_parts(b))
                {
                    if x.len() != y.len() {
                        return Err(Error::new("unequal number of entries in row expressions"));
                    }
                }
                statistics_operator("=", t, u)?;
                compared("=", (t, a), (u, b))?;
                Some(ColumnType::Boolean)
            }
            // Untyped NULL beside ends of more than one type leaves PostgreSQL more than one form.
            Expr::BinaryOp {
                left,
                op: BinaryOperator::Overlaps,
                right,
            } => {
                let mut ends = Vec::new();
                for side in [left, right] {
                    if let Expr::Tuple(xs) = side.as_ref() {
                        for x in xs {
                            ends.push(self.type_of(x)?);
                        }
                    }
                }
                let known: Vec<ColumnType> = ends
                    .iter()
                    .flatten()
                    .map(|t| super::clock::base(*t))
                    .collect();
                if ends.iter().any(Option::is_none) && known.windows(2).any(|w| w[0] != w[1]) {
                    return Err(Error::new(format!(
                        "function pg_catalog.overlaps({}) is not unique{FUNCTION_NOT_UNIQUE}",
                        ends.iter()
                            .map(|t| arg_name(*t))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )));
                }
                Some(ColumnType::Boolean)
            }
            Expr::BinaryOp { left, op, right } if super::image::operator(op).is_some() => {
                let name = super::image::operator(op).unwrap_or_default();
                if let (Some(l), Some(r)) = (
                    super::pipeline::row_parts(left),
                    super::pipeline::row_parts(right),
                ) {
                    let (l, r) = (l?, r?);
                    super::image::rows_agree(l.len(), r.len())?;
                    for (x, y) in l.iter().zip(&r) {
                        let (a, b) = (self.type_of(x)?, self.type_of(y)?);
                        super::image::operands(name, a, b, x, y)?;
                    }
                } else {
                    let (a, b) = (self.type_of(left)?, self.type_of(right)?);
                    super::image::operands(name, a, b, left, right)?;
                }
                Some(ColumnType::Boolean)
            }
            // `@@@`, which sqlparser reads as `@@` and a prefix `@`: the match `@@` is, its prefix
            // `@` none of its own.
            Expr::BinaryOp {
                left,
                op: BinaryOperator::AtAt,
                right,
            } if super::spelled::right_of_three_ats(right).is_some() => {
                self.type_of(left)?;
                if let Some(inner) = super::spelled::right_of_three_ats(right) {
                    self.type_of(inner)?;
                }
                Some(ColumnType::Boolean)
            }
            Expr::BinaryOp {
                left,
                op: op @ (BinaryOperator::And | BinaryOperator::Or),
                right,
            } => {
                let clause = match op {
                    BinaryOperator::And => "AND",
                    _ => "OR",
                };
                self.condition(left, clause)?;
                self.condition(right, clause)?;
                Some(ColumnType::Boolean)
            }
            Expr::BinaryOp { left, op, right } => {
                let (a, b) = (self.type_of(left)?, self.type_of(right)?);
                arrays_met(&op.to_string(), a, b)?;
                if let Some(t) = statistics_operator(&op.to_string(), a, b)? {
                    return Ok(Some(t));
                }
                if let Some(t) = range_operator(&op.to_string(), a, b)? {
                    return Ok(Some(t));
                }
                if let Some(t) = super::ops::binary_type(op, a, b, left, right)? {
                    return Ok(Some(t));
                }
                if *op == BinaryOperator::StringConcat {
                    return concatenated(a, b, left, right);
                }
                match op {
                    BinaryOperator::Plus
                    | BinaryOperator::Minus
                    | BinaryOperator::Multiply
                    | BinaryOperator::Divide
                    | BinaryOperator::Modulo => {
                        // A string and a number, which no operator of these takes.
                        let number = |t: ColumnType| t.is_integer() || t.is_numeric() || t.is_float();
                        if let (Some(x), Some(y)) = (a, b) {
                            if x.is_string() && number(y) || number(x) && y.is_string() {
                                return Err(Error::new(format!(
                                    "operator does not exist: {} {op} {}{NO_OPERATOR}",
                                    type_name(x),
                                    type_name(y)
                                )));
                            }
                        }
                        match op {
                            BinaryOperator::Plus | BinaryOperator::Minus => {
                                clock_arithmetic(op, a, b).or_else(|| arithmetic(a, b))
                            }
                            _ => arithmetic(a, b),
                        }
                    }
                    BinaryOperator::Eq
                    | BinaryOperator::NotEq
                    | BinaryOperator::Lt
                    | BinaryOperator::LtEq
                    | BinaryOperator::Gt
                    | BinaryOperator::GtEq => {
                        // Two rows compared, of two widths or of none, as make_row_comparison_op
                        // refuses them.
                        // Two rows of one width, each pair by the operator.
                        if let (Some(l), Some(r)) = (
                            super::pipeline::row_parts(left),
                            super::pipeline::row_parts(right),
                        ) {
                            let (l, r) = (l?, r?);
                            super::image::rows_agree(l.len(), r.len())?;
                            for (x, y) in l.iter().zip(&r) {
                                let (t, u) = (self.type_of(x)?, self.type_of(y)?);
                                compared(&op.to_string(), (t, *x), (u, *y))?;
                            }
                            return Ok(Some(ColumnType::Boolean));
                        }
                        compared(&op.to_string(), (a, left), (b, right))?;
                        Some(ColumnType::Boolean)
                    }
                    BinaryOperator::And
                    | BinaryOperator::Or
                    | BinaryOperator::Overlaps
                    | BinaryOperator::PGRegexMatch
                    | BinaryOperator::PGRegexIMatch
                    | BinaryOperator::PGRegexNotMatch
                    | BinaryOperator::PGRegexNotIMatch => Some(ColumnType::Boolean),
                    BinaryOperator::Custom(name) if !catalog_holds(name, 'b', self.release) => {
                        // A bit string written as one is a bit.
                        let bit = |t: Option<ColumnType>, e: &Expr| {
                            t.or_else(|| super::question::bit_literal(e).map(|_| ColumnType::Bit(0)))
                        };
                        return Err(no_operator(&arg_name(bit(a, left)), name, &arg_name(bit(b, right))));
                    }
                    _ if [a, b].iter().all(|t| t.is_some_and(numeric))
                        && op.to_string().chars().all(|c| "+-*/<>=~!@#%^&|`?".contains(c))
                        && !numeric_operator(&op.to_string(), self.release) =>
                    {
                        return Err(no_operator(&arg_name(a), &op.to_string(), &arg_name(b)));
                    }
                    _ => None,
                }
            }
            // A prefix operator of a symbol pg_catalog holds no prefix operator of.
            Expr::Prefixed { prefix, value }
                if prefix.value.chars().all(|c| "+-*/<>=~!@#%^&|`?".contains(c))
                    && !catalog_holds(&prefix.value, 'l', self.release) =>
            {
                let t = self.type_of(value)?;
                return Err(crate::error::no_operator(None, &prefix.value, &arg_name(t)));
            }
            Expr::Case {
                operand,
                conditions,
                else_result,
                ..
            } => {
                let compared_to = match operand {
                    Some(o) => self.type_of(o)?,
                    None => None,
                };
                let mut arms = Vec::with_capacity(conditions.len() + 1);
                for c in conditions {
                    match operand {
                        None => self.condition(&c.condition, "CASE/WHEN")?,
                        // Each WHEN is the operand's `=`, which void has none of.
                        Some(_) => {
                            let t = self.type_of(&c.condition)?;
                            void_compared(compared_to, t)?;
                        }
                    }
                    arms.push((&c.result, self.type_of(&c.result)?));
                }
                if let Some(x) = else_result {
                    arms.push((x.as_ref(), self.type_of(x)?));
                }
                case_type(&arms, else_result.is_some())?
            }
            Expr::Extract { expr, .. } => {
                self.type_of(expr)?;
                Some(NUMERIC)
            }
            // TRIM, SUBSTRING and OVERLAY give a bytea of a bytea and a text of a string,
            // POSITION an integer; a bit string's, none.
            Expr::Position { expr, r#in } => {
                self.type_of(expr)?;
                self.type_of(r#in)?;
                Some(ColumnType::Int4)
            }
            Expr::Trim { expr, .. } | Expr::Substring { expr, .. } | Expr::Overlay { expr, .. } => {
                match self.type_of(expr)? {
                    Some(ColumnType::Bytes) => Some(ColumnType::Bytes),
                    None | Some(ColumnType::Text(_) | ColumnType::Bpchar(_) | ColumnType::Name) => {
                        Some(ColumnType::Text(None))
                    }
                    _ => None,
                }
            }
            Expr::Ceil {
                expr,
                field: CeilFloorKind::DateTimeField(DateTimeField::NoDateTime),
            }
            | Expr::Floor {
                expr,
                field: CeilFloorKind::DateTimeField(DateTimeField::NoDateTime),
            } => {
                let t = self.type_of(expr)?;
                let name = if matches!(e, Expr::Ceil { .. }) {
                    "ceil"
                } else {
                    "floor"
                };
                numbers(name, &[t])?.flatten()
            }
            Expr::Tuple(_) | Expr::Function(_) if super::pipeline::row_parts(e).is_some() => {
                let parts = super::pipeline::row_parts(e).unwrap()?;
                let mut types = Vec::with_capacity(parts.len());
                for x in &parts {
                    types.push(self.type_of(x)?);
                }
                // A relation's whole row, its type given before the step is typed.
                if let (Expr::Tuple(_), Some(&t)) = (e, self.types.get(&(e as *const Expr))) {
                    return Ok(Some(t));
                }
                let domains: Vec<Option<String>> = parts.iter().map(|x| self.domain(x)).collect();
                let ty = super::image::field_types(&parts, &types)
                    .map(|f| super::image::anonymous_of(&f, &domains));
                match (e, ty) {
                    (Expr::Function(f), Some(t)) if super::pipeline::function_name(f) == WHOLE => {
                        Some(fields_named(t, &parts))
                    }
                    (_, ty) => ty,
                }
            }
            Expr::Function(f) if super::pipeline::function_name(f) == super::image::ASSIGNED => {
                self.assigned(super::pipeline::parts_of(e))?
            }
            // A row's expansion no list of values holds: its row typed first.
            Expr::Function(f) if super::pipeline::function_name(f) == super::image::EXPANDED => {
                for x in super::pipeline::parts_of(e) {
                    self.type_of(x)?;
                }
                return Err(super::image::expansion_refused());
            }
            // An argument written VARIADIC: its value.
            Expr::Function(_) if super::image::variadic_of(e).is_some() => {
                return self.type_of(super::image::variadic_of(e).unwrap());
            }
            // A form read in FROM as a function: its value.
            Expr::Function(f) if super::image::valued_of(f).is_some() => {
                return self.type_of(super::image::valued_of(f).unwrap());
            }
            Expr::Function(f) => {
                let name = super::pipeline::function_name(f);
                // GROUPING (…): an integer, a bit for each argument.
                if super::pipeline::is_grouping_call(f) {
                    for a in super::pipeline::parts_of(e) {
                        self.type_of(a)?;
                    }
                    return Ok(Some(ColumnType::Int4));
                }
                if let Some(e) = type_keyword(f) {
                    return Err(e);
                }
                // A function named in a schema that stands nowhere, refused as PostgreSQL's lookup
                // refuses it, before its arguments.
                if let [sqlparser::ast::ObjectNamePart::Identifier(s), _] = f.name.0.as_slice() {
                    let s = crate::catalog::ident(s);
                    if s != "pg_catalog" {
                        crate::regs::schema_found(&s)?;
                    }
                }
                // An aggregate's FILTER stands where a truth stands.
                if let Some(w) = &f.filter {
                    self.condition(w, "FILTER")?;
                }
                // count(*) counts rows, a bigint, as an aggregate and as a window.
                if name == "count" && f.args_star() {
                    return Ok(Some(ColumnType::Int8));
                }
                // A function of the file's, its arguments by place or by name.
                let columns = self.columns;
                if let Some(t) = super::own::typed(f, &mut |x| self.type_of(x), &|x| domain_in(x, columns))? {
                    return Ok(Some(t));
                }
                // A built-in called by its parameters' names: its arguments in their places, or
                // refused where no form takes them.
                let placed = match super::named::is_named(f) {
                    true => match super::named::positional(f, self.release)? {
                        Some(args) => Some(args),
                        None => {
                            let mut written = Vec::new();
                            for a in super::named::written_args(f) {
                                written.push(self.type_of(a)?);
                            }
                            return Err(super::named::no_form(f, &written));
                        }
                    },
                    false => None,
                };
                let by_place = placed.is_none();
                // A plain function's call written with an aggregate's or a window's clauses: looked
                // up without them, a star as no argument and WITHIN GROUP's after the call's own,
                // then refused.
                let plain = super::own::plain_called(f, &name, self.release);
                let Some(mut args) = placed
                    .or_else(|| call_args(f))
                    .or_else(|| (plain && f.args_star()).then(Vec::new))
                else {
                    return Ok(None);
                };
                if plain {
                    args.extend(f.within_group.iter().map(|o| &o.expr));
                }
                // NORMALIZE(…)'s form is a keyword, a literal of no type.
                let mut types = Vec::with_capacity(args.len());
                for (i, a) in args.iter().enumerate() {
                    types.push(match crate::normalize::keyword_at(f, i, a) {
                        Some(_) => None,
                        None => self.type_of(a)?,
                    });
                }
                // A call named in a schema calls a function of that schema: PostgreSQL's own only in
                // pg_catalog, and there only of a name it defines a function of; NORMALIZE(…)
                // pg_catalog's.
                let as_written = match crate::normalize::spelled(f) {
                    true => "pg_catalog.normalize".to_string(),
                    false => crate::catalog::object_name(&f.name),
                };
                // A variadic built-in's last argument written VARIADIC: its array's elements its
                // arguments, the array by place after the others.
                if super::image::marked_variadic(f) {
                    if let Some(at) = super::calls::variadic_place(&name) {
                        if args.len() != at + 1 {
                            return Err(no_form(&as_written, &types));
                        }
                        let element = types[at].and_then(element_of);
                        let casts = |t, e| super::handed::implicit(Some(t), e).is_some();
                        types[at] = match super::calls::variadic_element(&name) {
                            None if element.is_none() => {
                                return Err(Error::coded("42804", "VARIADIC argument must be an array"))
                            }
                            None => element,
                            // jsonb_delete's VARIADIC of no array: its form of one key or index.
                            Some(_) if name == "jsonb_delete" && element.is_none() => types[at],
                            // A literal of no type yet, an array of the element.
                            Some(e) if element == Some(e) || types[at].is_none() => Some(e),
                            Some(e) if element.is_some_and(|t| casts(t, e)) => Some(e),
                            Some(_) => return Err(no_form(&as_written, &types)),
                        };
                    }
                }
                if let [sqlparser::ast::ObjectNamePart::Identifier(s), _] = f.name.0.as_slice() {
                    let built_in = match crate::catalog::ident(s).as_str() {
                        "pg_catalog" => super::own::built_in_name(&name),
                        "information_schema" => true,
                        _ => false,
                    };
                    if !built_in && !super::handed::is_handed(f) {
                        return Err(no_form(&as_written, &types));
                    }
                }
                // A bare name of no function: none of PostgreSQL's, no word of its grammar, none
                // handed in.
                if let [sqlparser::ast::ObjectNamePart::Identifier(_)] = f.name.0.as_slice() {
                    let word = name.chars().all(|c| c.is_alphanumeric() || c == '_');
                    if word
                        && !super::own::built_in_name(&name)
                        && !super::calls::reserved().contains(name.as_str())
                        && !super::handed::is_handed(f)
                        && super::pipeline::cast_named(f).is_none()
                    {
                        return Err(no_form(&as_written, &types));
                    }
                }
                // A built-in no form of which takes as many arguments by place, a type's name of
                // one its cast.
                if by_place
                    && f.within_group.is_empty()
                    && !super::handed::is_handed(f)
                    && !(args.len() == 1 && super::pipeline::cast_named(f).is_some())
                    && super::own::takes_arguments(&name, args.len(), self.release) == Some(false)
                {
                    return Err(no_form(&as_written, &types));
                }
                // count's form of no argument called without its star.
                if by_place && args.is_empty() && name == "count" && !super::handed::is_handed(f) {
                    return Err(Error::coded(
                        "42809",
                        format!("{as_written}(*) must be used to call a parameterless aggregate function"),
                    ));
                }
                // Its refusals of no form name the function as the call writes it.
                let typed = (|| -> Result<Option<ColumnType>> {
                    if let Some(t) = super::sqljson::typed(f, &name, &types)? {
                        return Ok(Some(t));
                    }
                    if WRITING.contains(&name.as_str()) {
                        for t in &types {
                            written(*t)?;
                        }
                    }
                    if super::handed::is_handed(f) {
                        if let Some(t) = super::handed::typed(f, &types)? {
                            return Ok(Some(t));
                        }
                    }
                    if let Some(t) = super::populate::typed(&name, &types, self.release)? {
                        return Ok(t);
                    }
                    if f.name.0.len() == 1 && (f.over.is_none() || plain) {
                        if let Some(t) = chosen(&name, &args, &types)? {
                            return Ok(Some(t));
                        }
                    }
                    if f.over.is_none() && !f.within_group.is_empty() && !plain {
                        let mut within = Vec::with_capacity(f.within_group.len());
                        for o in &f.within_group {
                            within.push(self.type_of(&o.expr)?);
                        }
                        return ordered_set(&name, &types, &within);
                    }
                    // A name both a window function's and a hypothetical-set aggregate's, with no
                    // OVER: of no argument the window function, else the aggregate, which takes
                    // WITHIN GROUP; refused as 18.6's parser refuses each.
                    let hypothetical = matches!(name.as_str(), "rank" | "dense_rank" | "percent_rank" | "cume_dist");
                    if f.over.is_none() && hypothetical {
                        return Err(Error::coded("42809", match args.is_empty() {
                            true => format!("window function {as_written} requires an OVER clause"),
                            false => format!("WITHIN GROUP is required for ordered-set aggregate {as_written}"),
                        }));
                    }
                    if f.over.is_none() && super::pipeline::is_aggregate(&name) {
                        return aggregate(&name, &types, f.args_star());
                    }
                    if f.over.is_some() && !plain {
                        return window(&name, &types, f.args_star());
                    }
                    // A window function called with no OVER, refused as 18.6's parser refuses it.
                    if f.over.is_none() && super::own::window_only(&name, self.release) {
                        return Err(Error::coded(
                            "42809",
                            format!("window function {name} requires an OVER clause"),
                        ));
                    }
                    if let Some(t) = super::rest::typed(&name, &types)? {
                        return Ok(t);
                    }
                    if let Some(t) = numbers(&name, &types)? {
                        return Ok(t);
                    }
                    // The abbreviations' function is pg_timezone_abbrevs before 18, and from 18 on
                    // the set's and the zone's apart.
                    let abbreviations = match name.as_str() {
                        "pg_timezone_abbrevs" => Some(self.release < 18),
                        "pg_timezone_abbrevs_abbrevs" | "pg_timezone_abbrevs_zone" => {
                            Some(self.release >= 18)
                        }
                        _ => None,
                    };
                    if abbreviations == Some(false) {
                        return Err(no_form(&name, &types));
                    }
                    if let Some(t) = time(&name, &types)? {
                        return Ok(t);
                    }
                    if name == super::settings::ROWS && types.is_empty() {
                        return Ok(Some(super::settings::record()));
                    }
                    if let Some(t) = super::tsearch::typed(&name, &types)? {
                        return Ok(t);
                    }
                    if let Some(t) = super::ranges::typed(&name, &types)? {
                        return Ok(t);
                    }
                    if let Some(t) = strings(&name, &types)? {
                        return Ok(t);
                    }
                    if let Some(t) = regexps(&name, &types)? {
                        return Ok(t);
                    }
                    // unnest of a quoted literal or a NULL: an array's, a multirange's and a
                    // tsvector's forms all take it.
                    let literal = |e: &Expr| {
                        matches!(untyped(e), Some(Some(_)))
                            || matches!(e, Expr::Value(v) if v.value == SqlValue::Null)
                    };
                    if name == "unnest" && types == [None] && literal(args[0]) {
                        return Err(Error::new(format!(
                            "function {name}({}) is not unique{FUNCTION_NOT_UNIQUE}",
                            arg_name(None)
                        )));
                    }
                    if let Some(t) = arrays(&name, &types)? {
                        return Ok(t);
                    }
                    if let Some(t) = super::arrays::typed(&name, &types)? {
                        return Ok(t);
                    }
                    if let Some(t) = super::json::typed(&name, &types)? {
                        return Ok(t);
                    }
                    if let Some(t) = super::updatable::typed(&name) {
                        return Ok(Some(t));
                    }
                    if let Some(t) = super::sequences::typed(&name) {
                        return Ok(Some(t));
                    }
                    if let Some(t) = super::prepared::typed(&name, self.release) {
                        if !types.is_empty() {
                            return Err(no_form(&name, &types));
                        }
                        return Ok(Some(t));
                    }
                    if let Some(t) = crate::deparse::typed(&name) {
                        return Ok(Some(t));
                    }
                    if crate::regs::visibility_kind(&name).is_some() {
                        return Ok(Some(ColumnType::Boolean));
                    }
                    if name == "obj_description" || name == "col_description" {
                        return Ok(Some(ColumnType::Text(None)));
                    }
                    // A call of one argument by a type's name, a cast to it.
                    if let Some(to) = super::pipeline::cast_named(f) {
                        let to = crate::catalog::held_type(&to).ok();
                        // A row to a string type is no cast by a type's name.
                        let row = matches!(types.first(), Some(Some(ColumnType::Composed(c)))
                            if matches!(c.def(), crate::composed::Composed::Record { .. }));
                        let string = matches!(
                            to,
                            Some(ColumnType::Text(_) | ColumnType::Bpchar(_) | ColumnType::Name)
                        );
                        if row && string {
                            return Err(no_form(&name, &types));
                        }
                        // A geometric type's name over a value no cast takes to it, a number to a
                        // point, is no cast either: only a string or a geometric type pg_cast holds.
                        if let (Some(ColumnType::Geometric(k)), Some(Some(t))) = (to, types.first()) {
                            let cast = match t {
                                ColumnType::Geometric(g) => crate::geo::casts_to(*g, k),
                                t => t.is_string(),
                            };
                            if !cast {
                                return Err(no_form(&name, &types));
                            }
                        }
                        return Ok(to);
                    }
                    if name == "pg_listening_channels" && types.is_empty() {
                        return Ok(Some(ColumnType::Text(None)));
                    }
                    if name == super::published::NAME || name == super::published::BY_OID {
                        return Ok(Some(super::published::record()));
                    }
                    if name == super::image::SYSTEM_USER && types.is_empty() {
                        return Ok(Some(ColumnType::Text(None)));
                    }
                    crate::functions::refuse_server(&name, self.release)?;
                    Ok(None)
                })();
                let typed = typed.map_err(|e| named_as_written(e, &name, &as_written))?;
                if plain {
                    return Err(super::own::plain_refused(f, &as_written));
                }
                typed
            }
            _ => None,
        })
    }
}

/// A side written as a quoted literal, NULL or a parameter, of no type yet: the literal's text, where
/// it has one. None where the side is written any other way.
pub(super) fn untyped(e: &Expr) -> Option<Option<&str>> {
    match e {
        Expr::Nested(e) => untyped(e),
        Expr::Value(v) => match &v.value {
            SqlValue::SingleQuotedString(s) | SqlValue::EscapedStringLiteral(s) => Some(Some(s)),
            SqlValue::DollarQuotedString(d) => Some(Some(&d.value)),
            SqlValue::Null | SqlValue::Placeholder(_) => Some(None),
            _ => None,
        },
        _ => None,
    }
}

/// The form of `||` a type has of its own, where it has one: what that form returns.
pub(super) fn concat_form(t: ColumnType) -> Option<ColumnType> {
    use crate::textual::Textual;
    match t {
        ColumnType::Bytes
        | ColumnType::Textual(Textual::Jsonb | Textual::Tsvector | Textual::Tsquery) => Some(t),
        ColumnType::Bit(_) | ColumnType::Varbit(_) => Some(ColumnType::Varbit(None)),
        t if element_of(t).is_some() => Some(crate::composed::array_type(t)),
        _ => None,
    }
}

/// The type `||` returns over its sides, as PostgreSQL resolves its forms: beside a literal, a
/// type's own form with the literal read in that type before any row, else text's; two arrays, or an
/// array and an element, in the array of their common type; two of one type's own form, that form;
/// a string beside anything else, text's. `"char"` casts to text unasked, so where text's form and a
/// string's both take it PostgreSQL cannot choose. Refused where no form takes them; none where a
/// side is not resolved.
fn concatenated(
    a: Option<ColumnType>,
    b: Option<ColumnType>,
    left: &Expr,
    right: &Expr,
) -> Result<Option<ColumnType>> {
    use ColumnType as C;
    let (l, r) = (untyped(left), untyped(right));
    if (a.is_none() && l.is_none()) || (b.is_none() && r.is_none()) {
        return Ok(None);
    }
    let refused = |why: &str| {
        Err(Error::new(format!(
            "operator {why}: {} || {}{}",
            arg_name(a),
            arg_name(b),
            super::ops::hint_of(why, crate::error::NO_OPERATOR)
        )))
    };
    Ok(Some(match (a, b) {
        (Some(t), None) | (None, Some(t)) => {
            if t == C::Char {
                return refused("is not unique");
            }
            match concat_form(t) {
                Some(form) => {
                    if let Some(Some(s)) = l.or(r) {
                        super::pipeline::part_of(
                            form,
                            super::pipeline::Value::Text(s.to_string().into()),
                            true,
                        )?;
                    }
                    form
                }
                None => C::Text(None),
            }
        }
        (Some(x), Some(y)) => {
            let (ex, ey) = (element_of(x), element_of(y));
            if ex.is_some() || ey.is_some() {
                return match common_type(&[ex.or(a), ey.or(b)], "||") {
                    Ok(t) => Ok(Some(array_of(t))),
                    Err(_) => refused("does not exist"),
                };
            }
            let string = |t: ColumnType| t.is_string() || t == C::Char;
            match (concat_form(x), concat_form(y)) {
                (Some(p), Some(q)) if p == q => p,
                _ if string(x) && string(y) && (x == C::Char || y == C::Char) => {
                    return refused("is not unique")
                }
                _ if string(x) || string(y) => C::Text(None),
                _ => return refused("does not exist"),
            }
        }
        (None, None) => C::Text(None),
    }))
}

/// Whether a call is `f(*)`.
trait Star {
    fn args_star(&self) -> bool;
}

impl Star for sqlparser::ast::Function {
    fn args_star(&self) -> bool {
        matches!(&self.args, FunctionArguments::List(l)
            if matches!(l.args.as_slice(), [FunctionArg::Unnamed(FunctionArgExpr::Wildcard)]))
    }
}

/// The type an aggregate the types carry returns over its argument's, or PostgreSQL's refusal where
/// it has no form for it.
fn aggregate(name: &str, args: &[Option<ColumnType>], star: bool) -> Result<Option<ColumnType>> {
    if let Some(t) = super::sqljson::made::aggregate_type(name, args) {
        return Ok(Some(t));
    }
    if super::json::AGGREGATES.contains(&name) {
        return Ok(super::json::typed(name, args)?.flatten());
    }
    if name == "count" {
        return Ok(Some(ColumnType::Int8));
    }
    if star {
        return Ok(None);
    }
    if let Some(t) = further(name, args)? {
        return Ok(t);
    }
    let [t] = args else {
        return Ok(None);
    };
    let Some(ty) = *t else {
        return Ok(None);
    };
    let refused = || Err(no_form(name, args));
    Ok(Some(match name {
        "sum" => match ty {
            ColumnType::Int2 | ColumnType::Int4 => ColumnType::Int8,
            ColumnType::Int8 => NUMERIC,
            t if t.is_numeric() => NUMERIC,
            ColumnType::Float4 | ColumnType::Float8 | ColumnType::Money(_) => ty,
            ColumnType::Interval { .. } | ColumnType::Time(_) => ColumnType::Interval {
                range: crate::times::INTERVAL_FULL_RANGE,
                precision: None,
            },
            _ => return refused(),
        },
        "avg" => match ty {
            t if t.is_integer() || t.is_numeric() => NUMERIC,
            ColumnType::Float4 | ColumnType::Float8 => ColumnType::Float8,
            ColumnType::Interval { .. } | ColumnType::Time(_) => ColumnType::Interval {
                range: crate::times::INTERVAL_FULL_RANGE,
                precision: None,
            },
            _ => return refused(),
        },
        "min" | "max" => match ty {
            ColumnType::Boolean
            | ColumnType::Uuid
            | ColumnType::Xid
            | ColumnType::Cid
            | ColumnType::Bit(_)
            | ColumnType::Varbit(_)
            | ColumnType::Macaddr
            | ColumnType::Macaddr8
            | ColumnType::Geometric(_)
            | ColumnType::Textual(
                crate::textual::Textual::Json
                | crate::textual::Textual::Jsonb
                | crate::textual::Textual::Jsonpath
                | crate::textual::Textual::Xml
                | crate::textual::Textual::Tsvector
                | crate::textual::Textual::Tsquery
                | crate::textual::Textual::Aclitem,
            ) => return refused(),
            // An array or a row of a type with no order is refused only where two are compared.
            ColumnType::Composed(r)
                if matches!(
                    r.def(),
                    crate::composed::Composed::Range { .. }
                        | crate::composed::Composed::Multirange { .. }
                ) =>
            {
                return refused()
            }
            t if t.is_numeric() => NUMERIC,
            t => t,
        },
        "bool_and" | "bool_or" | "every" => match ty {
            ColumnType::Boolean => ColumnType::Boolean,
            _ => return refused(),
        },
        _ => return Ok(None),
    }))
}

/// The type a window function returns, an aggregate's as over groups, where the snail resolves
/// it; PostgreSQL's refusal where an aggregate has no form for its arguments.
fn window(name: &str, args: &[Option<ColumnType>], star: bool) -> Result<Option<ColumnType>> {
    Ok(match (name, args) {
        ("row_number" | "rank" | "dense_rank", []) => Some(ColumnType::Int8),
        ("ntile", [_]) => Some(ColumnType::Int4),
        ("percent_rank" | "cume_dist", []) => Some(ColumnType::Float8),
        ("lag" | "lead" | "first_value" | "last_value" | "nth_value", [t, ..]) => *t,
        (n, _) if super::pipeline::is_aggregate(n) => aggregate(n, args, star)?,
        _ => None,
    })
}

/// The type a function of the numbers returns, as PostgreSQL resolves its forms, or its refusal
/// where none takes the arguments; none where the name is no function of the numbers the snail
/// answers.
pub(super) fn numbers(
    name: &str,
    args: &[Option<ColumnType>],
) -> Result<Option<Option<ColumnType>>> {
    use ColumnType as C;
    let a: Vec<Arg> = args.iter().map(|t| arg_of(*t)).collect();
    let refused = || Err(no_form(name, args));
    let numberish =
        |x: &Arg| matches!(x, Arg::Int(_) | Arg::Numeric | Arg::Float(_) | Arg::Unknown);
    // A function of double precision alone: every number goes to it.
    let doubles = |n: usize| -> Result<Option<Option<ColumnType>>> {
        if a.len() == n && a.iter().all(numberish) {
            Ok(Some(Some(C::Float8)))
        } else {
            refused()
        }
    };
    // A function of double precision and of numeric: numeric where an argument is one and none is a
    // float, else double precision.
    let either = |n: usize| -> Result<Option<Option<ColumnType>>> {
        if a.len() != n || !a.iter().all(numberish) {
            return refused();
        }
        let numeric = a.contains(&Arg::Numeric) && !a.iter().any(|x| matches!(x, Arg::Float(_)));
        Ok(Some(Some(if numeric { NUMERIC } else { C::Float8 })))
    };
    // A function of numeric alone: integers and numerics go to it.
    let numerics = |n: usize, ret: ColumnType| -> Result<Option<Option<ColumnType>>> {
        if a.len() == n
            && a.iter()
                .all(|x| matches!(x, Arg::Int(_) | Arg::Numeric | Arg::Unknown))
        {
            Ok(Some(Some(ret)))
        } else {
            refused()
        }
    };
    Ok(match name {
        "cbrt" | "degrees" | "radians" | "sin" | "cos" | "tan" | "cot" | "asin" | "acos"
        | "atan" | "sind" | "cosd" | "tand" | "cotd" | "asind" | "acosd" | "atand" | "sinh"
        | "cosh" | "tanh" | "asinh" | "acosh" | "atanh" | "erf" | "erfc" | "gamma" | "lgamma"
        | "dround" | "dtrunc" | "dexp" | "dlog1" | "dlog10" => return doubles(1),
        "atan2" | "atan2d" => return doubles(2),
        "pi" | "random" if args.is_empty() => Some(Some(C::Float8)),
        // random's forms of two integers, two bigints and two numerics, found as gcd's are.
        "random" if args.len() == 2 => match a.as_slice() {
            [Arg::Unknown, Arg::Unknown]
            | [Arg::Int(C::Int2), Arg::Int(C::Int2) | Arg::Unknown]
            | [Arg::Unknown, Arg::Int(C::Int2)] => {
                return Err(Error::new(format!(
                    "function {name}({}, {}) is not unique{FUNCTION_NOT_UNIQUE}",
                    arg_name(args[0]),
                    arg_name(args[1])
                )))
            }
            [Arg::Int(x), Arg::Int(y)] => Some(Some(wider(*x, *y).max_int4())),
            [Arg::Int(x), Arg::Unknown] | [Arg::Unknown, Arg::Int(x)] => Some(Some(x.max_int4())),
            [Arg::Numeric, Arg::Int(_) | Arg::Numeric | Arg::Unknown]
            | [Arg::Int(_) | Arg::Unknown, Arg::Numeric] => Some(Some(NUMERIC)),
            _ => return refused(),
        },
        "random_normal" if args.len() <= 2 => return doubles(args.len()),
        "setseed" if args.len() == 1 && a.iter().all(numberish) => {
            Some(Some(C::Internal(crate::textual::Internal::Void)))
        }
        "random" | "random_normal" | "setseed" => return refused(),
        "ceil" | "ceiling" | "floor" | "sign" | "sqrt" | "exp" | "ln" | "log10" => {
            return either(1)
        }
        "round" | "trunc" if args.len() == 1 => return either(1),
        "round" | "trunc" => match a.as_slice() {
            [Arg::Int(_) | Arg::Numeric | Arg::Unknown, Arg::Int(C::Int2 | C::Int4) | Arg::Unknown] => {
                Some(Some(NUMERIC))
            }
            _ => return refused(),
        },
        "log" if args.len() == 1 => return either(1),
        "log" => return numerics(2, NUMERIC),
        "pow" | "power" => return either(2),
        "div" | "numeric_div_trunc" | "numeric_log" => return numerics(2, NUMERIC),
        "numeric_sqrt" | "numeric_exp" | "numeric_ln" | "trim_scale" => {
            return numerics(1, NUMERIC)
        }
        "scale" | "min_scale" => return numerics(1, C::Int4),
        "abs" => match a.as_slice() {
            [Arg::Int(t)] => Some(Some(*t)),
            [Arg::Numeric] => Some(Some(NUMERIC)),
            [Arg::Float(t)] => Some(Some(*t)),
            [Arg::Unknown] => Some(Some(C::Float8)),
            _ => return refused(),
        },
        "mod" => match a.as_slice() {
            [Arg::Int(x), Arg::Int(y)] => Some(Some(wider(*x, *y))),
            [Arg::Int(x), Arg::Unknown] | [Arg::Unknown, Arg::Int(x)] => Some(Some(*x)),
            [Arg::Numeric, Arg::Int(_) | Arg::Numeric | Arg::Unknown]
            | [Arg::Int(_) | Arg::Unknown, Arg::Numeric] => Some(Some(NUMERIC)),
            [Arg::Unknown, Arg::Unknown] => {
                return Err(Error::new(format!(
                    "function mod(unknown, unknown) is not unique{FUNCTION_NOT_UNIQUE}"
                )))
            }
            _ => return refused(),
        },
        "gcd" | "lcm" => match a.as_slice() {
            [Arg::Int(C::Int2), Arg::Int(C::Int2)] => {
                return Err(Error::new(format!(
                    "function {name}(smallint, smallint) is not unique{FUNCTION_NOT_UNIQUE}"
                )))
            }
            [Arg::Int(x), Arg::Int(y)] => Some(Some(wider(*x, *y).max_int4())),
            [Arg::Int(x), Arg::Unknown] | [Arg::Unknown, Arg::Int(x)] => Some(Some(x.max_int4())),
            [Arg::Numeric, Arg::Int(_) | Arg::Numeric | Arg::Unknown]
            | [Arg::Int(_) | Arg::Unknown, Arg::Numeric] => Some(Some(NUMERIC)),
            _ => return refused(),
        },
        "factorial" => match a.as_slice() {
            [Arg::Int(_) | Arg::Unknown] => Some(Some(NUMERIC)),
            _ => return refused(),
        },
        "width_bucket" if args.len() == 4 => {
            if !a[..3].iter().all(numberish)
                || !matches!(a[3], Arg::Int(C::Int2 | C::Int4) | Arg::Unknown)
            {
                return refused();
            }
            Some(Some(C::Int4))
        }
        "to_hex" | "to_oct" | "to_bin" => match a.as_slice() {
            [Arg::Int(C::Int2) | Arg::Unknown] => {
                return Err(Error::new(format!(
                    "function {name}({}) is not unique{FUNCTION_NOT_UNIQUE}",
                    arg_name(args[0])
                )))
            }
            [Arg::Int(_)] => Some(Some(C::Text(None))),
            _ => return refused(),
        },
        "num_nulls" | "num_nonnulls" => Some(Some(C::Int4)),
        // generate_series of numbers: numeric where an argument is one, else the widest integer;
        // its forms of time are time's.
        "generate_series" if matches!(args.len(), 2 | 3) && !args.iter().any(|t| of_time(*t)) => {
            if !a.iter().all(|x| matches!(x, Arg::Int(_) | Arg::Numeric | Arg::Unknown)) {
                return refused();
            }
            if a.contains(&Arg::Numeric) {
                return Ok(Some(Some(NUMERIC)));
            }
            let widest = a
                .iter()
                .filter_map(|x| match x {
                    Arg::Int(t) => Some(*t),
                    _ => None,
                })
                .reduce(wider);
            match widest {
                Some(t) if t != C::Int2 => Some(Some(t)),
                _ => {
                    return Err(Error::new(format!(
                        "function {name}({}) is not unique{FUNCTION_NOT_UNIQUE}",
                        args.iter().map(|t| arg_name(*t)).collect::<Vec<_>>().join(", ")
                    )))
                }
            }
        }
        _ => None,
    })
}

/// Whether a type is a date, a timestamp, a timestamptz or an interval.
fn of_time(t: Option<ColumnType>) -> bool {
    use ColumnType as C;
    matches!(
        t.map(super::clock::base),
        Some(C::Date | C::Timestamp(_) | C::Timestamptz | C::Interval { .. })
    )
}

trait AtLeastInt4 {
    fn max_int4(self) -> ColumnType;
}

impl AtLeastInt4 for ColumnType {
    /// An integer of at least integer's width: gcd and lcm have no smallint form.
    fn max_int4(self) -> ColumnType {
        if self == ColumnType::Int2 {
            ColumnType::Int4
        } else {
            self
        }
    }
}

/// The type a function of time returns, as PostgreSQL resolves its forms, or its refusal where
/// none takes the arguments or more than one does; none where the name is no function of time the
/// snail answers.
pub(super) fn time(name: &str, args: &[Option<ColumnType>]) -> Result<Option<Option<ColumnType>>> {
    use ColumnType as C;
    let base = |t: Option<ColumnType>| t.map(super::clock::base);
    let interval = super::calls::full_interval();
    let not_unique = || {
        Err(Error::new(format!(
            "function {name}({}) is not unique{FUNCTION_NOT_UNIQUE}",
            args.iter()
                .map(|t| arg_name(*t))
                .collect::<Vec<_>>()
                .join(", ")
        )))
    };
    let refused = || Err(no_form(name, args));
    let instant = |t: Option<ColumnType>| {
        matches!(
            base(t),
            Some(C::Date | C::Timestamp(_) | C::Timestamptz) | None
        )
    };
    Ok(Some(Some(match (name, args) {
        (
            "now"
            | "transaction_timestamp"
            | "statement_timestamp"
            | "clock_timestamp"
            | "current_timestamp",
            [],
        ) => C::Timestamptz,
        ("timeofday", []) => C::Text(None),
        ("pg_timezone_names", []) => super::clock::zones_record(true),
        ("pg_timezone_abbrevs" | "pg_timezone_abbrevs_abbrevs" | "pg_timezone_abbrevs_zone", []) => {
            super::clock::zones_record(false)
        }
        ("current_date", []) => C::Date,
        ("localtimestamp", []) => C::Timestamp(None),
        ("current_time", []) => C::Timetz(None),
        ("localtime", []) => C::Time(None),
        // With a precision.
        ("current_timestamp", [_]) => C::Timestamptz,
        ("localtimestamp", [_]) => C::Timestamp(None),
        ("current_time", [_]) => C::Timetz(None),
        ("localtime", [_]) => C::Time(None),
        ("date_part", [_, t]) => match base(*t) {
            None => return not_unique(),
            Some(
                C::Date
                | C::Timestamp(_)
                | C::Timestamptz
                | C::Time(_)
                | C::Timetz(_)
                | C::Interval { .. },
            ) => C::Float8,
            _ => return refused(),
        },
        ("date_trunc", [_, t]) => match base(*t) {
            None => return not_unique(),
            Some(C::Timestamp(_)) => C::Timestamp(None),
            Some(C::Timestamptz | C::Date) => C::Timestamptz,
            Some(C::Interval { .. }) => interval,
            _ => return refused(),
        },
        ("date_trunc", [_, t, _]) if instant(*t) => C::Timestamptz,
        ("age", [t]) => match base(*t) {
            None => return not_unique(),
            Some(C::Timestamp(_) | C::Timestamptz | C::Date) => interval,
            _ => return Ok(None),
        },
        ("age", [a, b]) if instant(*a) && instant(*b) => interval,
        ("make_date", [_, _, _]) => C::Date,
        ("make_time", [_, _, _]) => C::Time(None),
        ("make_timestamp", [_, _, _, _, _, _]) => C::Timestamp(None),
        ("make_timestamptz", [_, _, _, _, _, _] | [_, _, _, _, _, _, _]) => C::Timestamptz,
        ("make_interval", a) if a.len() <= 7 => interval,
        ("date_bin", [_, s, o]) if instant(*s) && instant(*o) => {
            if matches!(
                (base(*s), base(*o)),
                (Some(C::Timestamp(_)), Some(C::Timestamp(_)) | None)
                    | (None, Some(C::Timestamp(_)))
            ) {
                C::Timestamp(None)
            } else {
                C::Timestamptz
            }
        }
        ("to_timestamp", [_] | [_, _]) => C::Timestamptz,
        ("to_char", [_, _]) => C::Text(None),
        ("to_number", [_, _]) => NUMERIC,
        ("to_date", [_, _]) => C::Date,
        ("isfinite", [t]) => match base(*t) {
            None => return not_unique(),
            Some(C::Date | C::Timestamp(_) | C::Timestamptz | C::Interval { .. }) => C::Boolean,
            _ => return refused(),
        },
        ("justify_days" | "justify_hours" | "justify_interval", [_]) => interval,
        ("date_add" | "date_subtract", [_, _]) => C::Timestamptz,
        ("timestamp", [_, _]) => C::Timestamp(None),
        ("timestamptz", [_, _]) => C::Timestamptz,
        // generate_series of instants: a timestamp where its bounds are more timestamps than
        // timestamptzs and it names no zone, else a timestamptz, a date read as one.
        ("generate_series", [s, e, step, zone @ ..]) if zone.len() <= 1 => {
            let named = zone.iter().all(|z| {
                matches!(
                    z.map(super::clock::base),
                    None | Some(C::Text(_) | C::Bpchar(_) | C::Name)
                )
            });
            if !instant(*s)
                || !instant(*e)
                || !matches!(base(*step), Some(C::Interval { .. }) | None)
                || !named
            {
                return refused();
            }
            let count = |want: fn(&ColumnType) -> bool| {
                [*s, *e]
                    .iter()
                    .filter(|t| base(**t).as_ref().is_some_and(want))
                    .count()
            };
            let plain = count(|t| matches!(t, C::Timestamp(_)));
            let zoned = count(|t| matches!(t, C::Timestamptz));
            match zone.is_empty() && plain > zoned {
                true => C::Timestamp(None),
                false => C::Timestamptz,
            }
        }
        ("generate_series", _) => return refused(),
        _ => return Ok(None),
    })))
}

/// The type an aggregate past those the types carry returns, or its refusal where it has no form
/// for its arguments; none where the name is none of them.
fn further(name: &str, args: &[Option<ColumnType>]) -> Result<Option<Option<ColumnType>>> {
    use ColumnType as C;
    let refused = || Err(no_form(name, args));
    let numberish = |t: &Option<ColumnType>| {
        matches!(
            arg_of(*t),
            Arg::Int(_) | Arg::Numeric | Arg::Float(_) | Arg::Unknown
        )
    };
    Ok(Some(match (name, args) {
        ("var_pop" | "var_samp" | "variance" | "stddev" | "stddev_pop" | "stddev_samp", [t]) => {
            match arg_of(*t) {
                Arg::Int(_) | Arg::Numeric => Some(NUMERIC),
                Arg::Float(_) => Some(C::Float8),
                Arg::Unknown => None,
                Arg::Other(_) => return refused(),
            }
        }
        ("regr_count", [_, _]) if args.iter().all(numberish) => Some(C::Int8),
        (
            "covar_pop" | "covar_samp" | "corr" | "regr_sxx" | "regr_syy" | "regr_sxy"
            | "regr_avgx" | "regr_avgy" | "regr_r2" | "regr_slope" | "regr_intercept"
            | "regr_count",
            [_, _],
        ) => {
            if !args.iter().all(numberish) {
                return refused();
            }
            Some(C::Float8)
        }
        ("bit_and" | "bit_or" | "bit_xor", [t]) => match t {
            Some(t) if t.is_integer() => Some(*t),
            Some(C::Bit(_) | C::Varbit(_)) => Some(C::Bit(0)),
            None => None,
            Some(_) => return refused(),
        },
        ("any_value", [t]) => *t,
        ("range_agg", [t]) => match t {
            Some(t) if multirange_range(*t).is_some() => Some(*t),
            Some(t) if crate::composed::range_of(*t).is_some() => {
                crate::composed::multirange_of(*t)
            }
            None => None,
            Some(_) => return refused(),
        },
        ("range_intersect_agg", [t]) => match t {
            Some(t) if crate::composed::range_of(*t).is_some() => Some(*t),
            None => None,
            Some(_) => return refused(),
        },
        // An array of its argument's type, one more dimension of an array's.
        ("array_agg", [t]) => match t {
            Some(t) if element_of(*t).is_some() => Some(*t),
            Some(t) => Some(array_of(*t)),
            None => None,
        },
        ("string_agg", [t, _]) => match t {
            Some(C::Bytes) => Some(C::Bytes),
            None | Some(C::Text(_) | C::Bpchar(_) | C::Name) => Some(C::Text(None)),
            Some(_) => return refused(),
        },
        _ => return Ok(None),
    }))
}

/// The type an ordered-set or hypothetical-set aggregate returns over its direct arguments and the
/// columns its WITHIN GROUP orders by.
fn ordered_set(
    name: &str,
    direct: &[Option<ColumnType>],
    within: &[Option<ColumnType>],
) -> Result<Option<ColumnType>> {
    use ColumnType as C;
    let refused = || {
        Err(Error::new(format!(
            "function {name}({}) does not exist",
            direct
                .iter()
                .chain(within)
                .map(|t| arg_name(*t))
                .collect::<Vec<_>>()
                .join(", ")
        )))
    };
    Ok(match (name, direct, within) {
        ("mode", [], [t]) => *t,
        // Of an array of fractions, an array.
        ("percentile_disc", [Some(f)], [t]) if element_of(*f).is_some() => t.map(array_of),
        ("percentile_disc", [_], [t]) => *t,
        ("percentile_cont", [f], [t]) => {
            let one = match t.map(super::clock::base) {
                Some(C::Interval { .. }) => Some(super::calls::full_interval()),
                Some(t) if t.is_integer() || t.is_numeric() || t.is_float() => Some(C::Float8),
                None => None,
                Some(_) => return refused(),
            };
            match f {
                Some(f) if element_of(*f).is_some() => one.map(array_of),
                _ => one,
            }
        }
        ("rank" | "dense_rank", d, w) if d.len() == w.len() => Some(C::Int8),
        ("percent_rank" | "cume_dist", d, w) if d.len() == w.len() => Some(C::Float8),
        _ => return refused(),
    })
}

/// The type a function of strings returns, or its refusal where its first argument is no string;
/// none where the name is no function of strings the snail answers.
pub(super) fn strings(
    name: &str,
    args: &[Option<ColumnType>],
) -> Result<Option<Option<ColumnType>>> {
    use ColumnType as C;
    // Of a text and its form, each a string or a "char", which cast to text.
    if matches!(name, "normalize" | "is_normalized") {
        let texty = |t: &Option<ColumnType>| {
            matches!(
                t,
                None | Some(C::Text(_) | C::Bpchar(_) | C::Name | C::Char)
            )
        };
        return match args {
            [_] | [_, _] if args.iter().all(texty) => Ok(Some(Some(match name {
                "normalize" => C::Text(None),
                _ => C::Boolean,
            }))),
            _ => Err(no_form(name, args)),
        };
    }
    if matches!(name, "upper" | "lower") {
        return match args {
            [None] => Ok(Some(Some(C::Text(None)))),
            [Some(t)] if t.is_string() || *t == C::Char => Ok(Some(Some(C::Text(None)))),
            _ => Err(no_form(name, args)),
        };
    }
    if !super::calls::is_string_function(name) {
        return Ok(None);
    }
    let stringy = |t: &Option<ColumnType>| {
        matches!(
            t,
            None | Some(C::Text(_) | C::Bpchar(_) | C::Name | C::Bytes)
        )
    };
    let bytes = matches!(args.first(), Some(Some(C::Bytes)));
    Ok(Some(match name {
        "concat" | "concat_ws" | "format" if args.is_empty() => return Err(no_form(name, args)),
        "concat" | "concat_ws" | "format" | "quote_literal" | "quote_nullable" => {
            Some(C::Text(None))
        }
        "pg_encoding_to_char" => Some(C::Name),
        "pg_encoding_max_length" | "pg_char_to_encoding" | "get_byte" | "get_bit" => Some(C::Int4),
        "crc32" | "crc32c" | "bit_count" => Some(C::Int8),
        "md5" | "encode" | "convert_from" | "to_ascii" => Some(C::Text(None)),
        "sha224" | "sha256" | "sha384" | "sha512" | "decode" | "set_byte" | "set_bit"
        | "convert" | "convert_to" => Some(C::Bytes),
        "chr" => match args {
            [Some(t)] if t.is_integer() => Some(C::Text(None)),
            [None] => Some(C::Text(None)),
            _ => return Err(no_form(name, args)),
        },
        _ if !args.first().is_none_or(stringy) => return Err(no_form(name, args)),
        "length" | "char_length" | "character_length" | "textlen" | "octet_length"
        | "bit_length" | "ascii" | "strpos" => Some(C::Int4),
        "like" | "notlike" | "starts_with" => Some(C::Boolean),
        "substr" | "reverse" | "btrim" | "ltrim" | "rtrim" if bytes => Some(C::Bytes),
        _ => Some(C::Text(None)),
    }))
}

/// The type a regular expression's function returns, in the form PostgreSQL resolves for its
/// arguments, or its refusal where it has no such form or returns a set; none where the name is
/// none of them.
pub(super) fn regexps(
    name: &str,
    args: &[Option<ColumnType>],
) -> Result<Option<Option<ColumnType>>> {
    use ColumnType as C;
    if !super::calls::is_regexp_function(name) {
        return Ok(None);
    }
    // Each form, a letter an argument: t a string, i an integer.
    let forms: &[&str] = match name {
        "regexp_count" => &["tt", "tti", "ttit"],
        "regexp_instr" => &["tt", "tti", "ttii", "ttiii", "ttiiit", "ttiiiti"],
        "regexp_like"
        | "regexp_match"
        | "regexp_split_to_array"
        | "regexp_matches"
        | "regexp_split_to_table" => &["tt", "ttt"],
        "regexp_replace" => &["ttt", "tttt", "ttti", "tttii", "tttiit"],
        "regexp_substr" => &["tt", "tti", "ttii", "ttiit", "ttiiti"],
        "similar_escape" => &["tt"],
        _ => &["t", "tt"],
    };
    let fits = |form: &str| {
        form.len() == args.len()
            && form.chars().zip(args).all(|(k, t)| match (k, t) {
                (_, None) => true,
                ('t', Some(t)) => matches!(t, C::Text(_) | C::Bpchar(_) | C::Name),
                (_, Some(t)) => matches!(t, C::Int2 | C::Int4),
            })
    };
    if !forms.iter().any(|f| fits(f)) {
        return Err(no_form(name, args));
    }
    Ok(Some(Some(match name {
        "regexp_count" | "regexp_instr" => C::Int4,
        "regexp_like" => C::Boolean,
        "regexp_match" | "regexp_split_to_array" | "regexp_matches" => super::calls::text_array(),
        _ => C::Text(None),
    })))
}

/// The type a function of arrays returns, or its refusal where it has no form for its arguments;
/// none where the name is no function of arrays the snail answers.
pub(super) fn arrays(
    name: &str,
    args: &[Option<ColumnType>],
) -> Result<Option<Option<ColumnType>>> {
    let array = |t: &Option<ColumnType>| t.and_then(element_of);
    Ok(Some(match (name, args) {
        ("unnest", [None]) => None,
        ("unnest", [t]) => match (array(t), t.and_then(multirange_range)) {
            (Some(e), _) | (_, Some(e)) => Some(e),
            _ => return Err(no_form(name, args)),
        },
        ("range_minus_multi" | "multirange_minus_multi", [a, _]) => *a,
        _ => return Ok(None),
    }))
}

/// A multirange type's range type.
pub(super) fn multirange_range(ty: ColumnType) -> Option<ColumnType> {
    match ty {
        ColumnType::Composed(r) => match r.def() {
            crate::composed::Composed::Multirange { range, .. } => Some(*range),
            _ => None,
        },
        _ => None,
    }
}

/// An `=` of two values, refused as PostgreSQL's parser refuses it where either is void.
fn void_compared(a: Option<ColumnType>, b: Option<ColumnType>) -> Result<()> {
    if [a, b].contains(&Some(super::prng::VOID)) {
        statistics_operator("=", a, b)?;
    }
    Ok(())
}

/// The type a comparison, a pattern or `||` returns beside a value of the planner's statistics
/// types, as PostgreSQL resolves it: they have no operator of their own, and each casts implicitly
/// to text, through its output, and to bytea, as its bytes. Beside bytea, bytea's form; beside a
/// string or an untyped literal, text's for a comparison or a pattern, `||` no unique one; beside
/// another of them, no unique form; beside any other type, none. Their kin that hold only NULL
/// cast to neither, and have no comparison, nor has void, what a function of no value answers.
/// None where neither side is one, or the operator is none of these.
pub(super) fn statistics_operator(
    op: &str,
    a: Option<ColumnType>,
    b: Option<ColumnType>,
) -> Result<Option<ColumnType>> {
    let statistics = |t: Option<ColumnType>| match t {
        Some(ColumnType::Internal(i)) if i.is_bytes() || i == crate::textual::Internal::Void => {
            Some(i)
        }
        _ => None,
    };
    let (x, y) = (statistics(a), statistics(b));
    let Some(s) = x.or(y) else {
        return Ok(None);
    };
    let compare = ["=", "<>", "<", "<=", ">", ">="].contains(&op);
    let like = ["~~", "!~~"].contains(&op);
    let pattern = like || ["~~*", "!~~*", "~", "~*", "!~", "!~*"].contains(&op);
    let concat = op == "||";
    let refused = |why: &str| {
        Err(Error::new(format!(
            "operator {why}: {} {op} {}{}",
            arg_name(a),
            arg_name(b),
            super::ops::hint_of(why, crate::error::NO_OPERATOR)
        )))
    };
    if !s.casts() {
        return match compare || pattern {
            true => refused("does not exist"),
            false => Ok(None),
        };
    }
    if !compare && !pattern && !concat {
        return Ok(None);
    }
    if x.is_some() && y.is_some() {
        return refused("is not unique");
    }
    match if x.is_some() { b } else { a } {
        Some(ColumnType::Bytes) if compare || like => Ok(Some(ColumnType::Boolean)),
        Some(ColumnType::Bytes) if concat => Ok(Some(ColumnType::Bytes)),
        o if o.is_none_or(|t| t.is_string()) => {
            if concat {
                return refused("is not unique");
            }
            written(Some(ColumnType::Internal(s)))?;
            Ok(Some(ColumnType::Boolean))
        }
        _ => refused("does not exist"),
    }
}

/// The functions that write an argument of any type as its type's output writes it.
const WRITING: [&str; 22] = [
    "concat",
    "concat_ws",
    "format",
    "string_agg",
    "to_json",
    "to_jsonb",
    "json_build_array",
    "json_build_object",
    "jsonb_build_array",
    "jsonb_build_object",
    "json_agg",
    "jsonb_agg",
    "json_agg_strict",
    "jsonb_agg_strict",
    "json_object_agg",
    "jsonb_object_agg",
    "json_object_agg_strict",
    "jsonb_object_agg_strict",
    "json_object_agg_unique",
    "jsonb_object_agg_unique",
    "json_object_agg_unique_strict",
    "jsonb_object_agg_unique_strict",
];

/// Refused where an expression writes a value of a type as its output does, and the snail does not
/// write that type's output as PostgreSQL's.
fn written(t: Option<ColumnType>) -> Result<()> {
    match t {
        Some(ColumnType::Internal(i)) => i.unwritten().map_or(Ok(()), Err),
        _ => Ok(()),
    }
}

/// A type without its modifier, as PostgreSQL's polymorphic forms match it.
pub(crate) fn unmodified(ty: ColumnType) -> ColumnType {
    match super::clock::base(ty) {
        t if t.is_numeric() => NUMERIC,
        ColumnType::Text(Some(_)) => ColumnType::Text(Some(ColumnType::VARCHAR)),
        ColumnType::Bpchar(_) => ColumnType::Bpchar(None),
        ColumnType::Varbit(_) => ColumnType::Varbit(None),
        t => t,
    }
}

/// The type a range's or a multirange's operator returns over its two sides, as PostgreSQL resolves
/// its polymorphic forms: `@>`, `<@`, `&&`, `<<`, `>>`, `&<`, `&>` and `-|-` beside a range or a
/// multirange over the same range type; `@>` with an element of the subtype on its right, `<@` on
/// its left; `+`, `*`, `-` and the comparisons beside the same type; an untyped literal or NULL as
/// the other side's type. Refused where PostgreSQL finds no operator; none where neither side is a
/// range or a multirange, or the operator is none of theirs.
pub(super) fn range_operator(
    op: &str,
    a: Option<ColumnType>,
    b: Option<ColumnType>,
) -> Result<Option<ColumnType>> {
    use crate::composed::Composed;
    // The range type a side stands on, and whether it is a multirange of it.
    let ranged = |t: ColumnType| match t {
        ColumnType::Composed(r) => match r.def() {
            Composed::Range { .. } => Some((t, false)),
            Composed::Multirange { range, .. } => Some((*range, true)),
            _ => None,
        },
        _ => None,
    };
    let (x, y) = (a.and_then(ranged), b.and_then(ranged));
    if x.is_none() && y.is_none() {
        return Ok(None);
    }
    let truth = ["@>", "<@", "&&", "<<", ">>", "&<", "&>", "-|-"].contains(&op);
    let same = ["+", "*", "-", "=", "<>", "<", "<=", ">", ">="].contains(&op);
    if !truth && !same {
        return Ok(None);
    }
    let subtype = |r: ColumnType| crate::composed::range_of(r).map(|(s, _)| unmodified(s));
    let fits = match (a, b, x, y) {
        (None, _, _, _) | (_, None, _, _) => true,
        (_, _, Some(rx), Some(ry)) if truth => rx.0 == ry.0,
        (Some(s), Some(t), Some(_), Some(_)) => s == t,
        (_, Some(e), Some(rx), None) => op == "@>" && subtype(rx.0) == Some(unmodified(e)),
        (Some(e), _, None, Some(ry)) => op == "<@" && subtype(ry.0) == Some(unmodified(e)),
        _ => false,
    };
    if !fits {
        return Err(no_operator(&arg_name(a), op, &arg_name(b)));
    }
    let comparison = ["=", "<>", "<", "<=", ">", ">="].contains(&op);
    Ok(Some(if truth || comparison {
        ColumnType::Boolean
    } else {
        a.or(b).unwrap()
    }))
}

/// The keywords PostgreSQL's grammar reads as a type's, or as a clause's, never as a function's
/// name where they are written unquoted: the column-name keywords that have no call syntax of their
/// own.
const TYPE_KEYWORDS: [&str; 26] = [
    "between",
    "bigint",
    "bit",
    "boolean",
    "char",
    "character",
    "dec",
    "decimal",
    "float",
    "inout",
    "int",
    "integer",
    "interval",
    "national",
    "nchar",
    "none",
    "numeric",
    "out",
    "precision",
    "real",
    "setof",
    "smallint",
    "time",
    "timestamp",
    "values",
    "varchar",
];

/// The refusal of a call named by a type's keyword written unquoted (`timestamp(d, t)`), which
/// PostgreSQL's grammar takes for no function; quoted (`"timestamp"(d, t)`) it is one.
pub(super) fn type_keyword(f: &sqlparser::ast::Function) -> Option<Error> {
    let [sqlparser::ast::ObjectNamePart::Identifier(i)] = f.name.0.as_slice() else {
        return None;
    };
    let name = i.value.to_lowercase();
    (i.quote_style.is_none() && TYPE_KEYWORDS.contains(&name.as_str())).then(|| {
        Error::new(format!(
            "syntax error at or near \"(\": {name}, written unquoted, is a type's keyword and names \
             no function"
        ))
    })
}

/// The refusal of a field read of a value of no composite type, `domain` the domain it is of where
/// it is of one, as 18.6's parser refuses it before any row.
fn not_composite(field: &sqlparser::ast::Ident, domain: Option<String>, t: Option<ColumnType>) -> Error {
    let named = domain
        .map(|d| crate::regs::file_type_shown(&d))
        .or_else(|| t.map(type_name))
        .unwrap_or_default();
    Error::coded(
        "42809",
        format!(
            "column notation .{} applied to type {named}, which is not a composite type",
            crate::catalog::ident(field)
        ),
    )
}

/// A type's name as PostgreSQL's format_type_be writes it in an error: without its modifier.
pub(crate) fn type_name(t: ColumnType) -> String {
    // An array of a domain is named by the domain as the search path finds it.
    let (element, domain) = match t {
        ColumnType::Composed(r) => match r.def() {
            crate::composed::Composed::Array {
                element,
                domain: None,
            } => (Some(*element), None),
            crate::composed::Composed::Array { domain: Some(d), .. } => (None, Some(d.clone())),
            _ => (None, None),
        },
        _ => (None, None),
    };
    match (t, element, domain) {
        (ColumnType::Bit(_), _, _) => "bit".into(),
        (_, Some(e), _) => format!("{}[]", type_name(e)),
        (_, _, Some(d)) => format!("{}[]", crate::regs::file_type_shown(&d)),
        _ => unmodified(t).pg_name(),
    }
}

/// Two arrays of one element type met by an operator over any array, one of a domain and the other
/// of another domain or of none: refused in 18.6's words, as its operator over any array takes two
/// of one array type.
fn arrays_met(op: &str, a: Option<ColumnType>, b: Option<ColumnType>) -> Result<()> {
    let array = |t: Option<ColumnType>| match t? {
        ColumnType::Composed(r) => match r.def() {
            crate::composed::Composed::Array { element, domain } => Some((*element, domain.clone())),
            _ => None,
        },
        _ => None,
    };
    let any_array = ["=", "<>", "<", "<=", ">", ">=", "@>", "<@", "&&"].contains(&op);
    match (a, b, array(a), array(b)) {
        (Some(a), Some(b), Some((x, d)), Some((y, e))) if any_array && x == y && d != e => Err(Error::new(format!(
            "operator does not exist: {} {op} {}{NO_OPERATOR}",
            type_name(a),
            type_name(b)
        ))),
        _ => Ok(()),
    }
}

/// A comparison typed as PostgreSQL's parser chooses its operator: a quoted literal beside a number
/// or a truth read by that type's input, and a string compared with a number, which PostgreSQL has
/// no operator for and casts neither to the other of unasked, refused in its words; each before any
/// row. Any other two types are left to the comparison.
fn compared(
    op: &str,
    (a, left): (Option<ColumnType>, &Expr),
    (b, right): (Option<ColumnType>, &Expr),
) -> Result<()> {
    let number = |t: ColumnType| t.is_integer() || t.is_numeric() || t.is_float();
    // A quoted literal beside a number or a truth is read by that type's input as the operator is
    // chosen, each side in turn.
    for (t, other) in [(a, right), (b, left)] {
        if let (Some(t), Some(Some(s))) = (t, untyped(other)) {
            if number(t) || t == ColumnType::Boolean {
                super::pipeline::part_of(
                    unmodified(t),
                    super::pipeline::Value::Text(s.to_string().into()),
                    true,
                )?;
            }
        }
    }
    record_beside(op, a, b)?;
    match (a, b) {
        (Some(x), Some(y)) if x.is_string() && number(y) || number(x) && y.is_string() => {
            Err(Error::new(format!(
                "operator does not exist: {} {op} {}{NO_OPERATOR}",
                type_name(x),
                type_name(y)
            )))
        }
        // Two kinds no operator compares and neither casts to unasked, named as written.
        (Some(x), Some(y)) if kind_of(x).zip(kind_of(y)).is_some_and(|(p, q)| p != q) => {
            Err(Error::new(format!(
                "operator does not exist: {} {op} {}{NO_OPERATOR}",
                type_name(x),
                type_name(y)
            )))
        }
        _ => Ok(()),
    }
}

/// A record, a row's or a composite's, beside a value of a type that is not one: no operator of
/// PostgreSQL's takes the two, so refused in its words before any row, whether or not a row is
/// ever compared.
fn record_beside(op: &str, a: Option<ColumnType>, b: Option<ColumnType>) -> Result<()> {
    let record = |t: ColumnType| {
        matches!(t, ColumnType::Composed(r) if matches!(r.def(), crate::composed::Composed::Record { .. }))
    };
    let shown = |t: ColumnType| match record(t) {
        true => arg_name(Some(t)),
        false => type_name(t),
    };
    match (a, b) {
        (Some(x), Some(y)) if record(x) != record(y) => Err(Error::new(format!(
            "operator does not exist: {} {op} {}{NO_OPERATOR}",
            shown(x),
            shown(y)
        ))),
        _ => Ok(()),
    }
}

/// The kind of value a type compares within: two types of one kind are compared, one cast to the
/// other unasked where they differ; two of two kinds have no operator between them.
fn kind_of(t: ColumnType) -> Option<&'static str> {
    Some(match t {
        ColumnType::Int2
        | ColumnType::Int4
        | ColumnType::Int8
        | ColumnType::Numeric { .. }
        | ColumnType::NumericText(_)
        | ColumnType::Float4
        | ColumnType::Float8
        | ColumnType::Oid => "number",
        ColumnType::Text(_) | ColumnType::Bpchar(_) | ColumnType::Char | ColumnType::Name => "string",
        ColumnType::Date
        | ColumnType::Timestamp(_)
        | ColumnType::Timestamptz
        | ColumnType::TimestamptzRounded(_) => "instant",
        ColumnType::Time(_) | ColumnType::Timetz(_) => "clock",
        ColumnType::Interval { .. } => "interval",
        ColumnType::Boolean => "boolean",
        ColumnType::Uuid => "uuid",
        ColumnType::Bytes => "bytea",
        ColumnType::Textual(crate::textual::Textual::Jsonb) => "jsonb",
        _ => return None,
    })
}

/// A CASE's type, as transformCaseExpr gives it: its arms' as select_common_type finds it, each
/// quoted literal among them read in it before any row and refused here where it reads as none; its
/// modifier kept only where it has an ELSE and every arm is of that type and modifier, as exprTypmod
/// reads a CASE. None where no arm is typed; the first typed arm's where the arms' types are not
/// matched here.
fn case_type(arms: &[(&Expr, Option<ColumnType>)], has_else: bool) -> Result<Option<ColumnType>> {
    let types: Vec<Option<ColumnType>> = arms.iter().map(|(_, t)| *t).collect();
    let Some(first) = types.iter().flatten().next().copied() else {
        return Ok(None);
    };
    // The ELSE read first, as transformCaseExpr lists it.
    let mut read = types.clone();
    if has_else {
        read.rotate_right(1);
    }
    let Ok(t) = common_type(&read, "CASE") else {
        return Ok(Some(first));
    };
    let t = match has_else && types.iter().all(|a| *a == Some(t)) {
        true => t,
        false => unmodified(t),
    };
    if !t.is_string() && !matches!(t, ColumnType::Composed(_)) {
        for (x, ty) in arms {
            if let (None, Some(Some(s))) = (ty, untyped(x)) {
                super::pipeline::part_of(
                    t,
                    super::pipeline::Value::Text(s.to_string().into()),
                    true,
                )?;
            }
        }
    }
    Ok(Some(t))
}

/// The type COALESCE, LEAST, GREATEST and NULLIF take, as PostgreSQL's parser types them: the
/// first three their arguments' as select_common_type finds it, its modifier kept only where every
/// argument is of that type and modifier, as exprTypmod reads them; NULLIF the type of the left side
/// of the = it compares by, its first argument's, a number promoted to the other's where it is wider
/// in kind. A quoted literal among them is read in that type, refused here where it reads as none.
/// None for any other call.
fn chosen(name: &str, args: &[&Expr], types: &[Option<ColumnType>]) -> Result<Option<ColumnType>> {
    // NULLIF compares by `=`, which void has none of.
    if let ("nullif", [a, b]) = (name, types) {
        void_compared(*a, *b)?;
    }
    let ty = match (name, types) {
        ("coalesce" | "least" | "greatest", _) => {
            let t = common_type(types, &name.to_uppercase())?;
            match types.iter().all(|a| *a == Some(t)) {
                true => t,
                false => unmodified(t),
            }
        }
        ("nullif", [a, b]) => match (*a, *b) {
            (Some(x), Some(y))
                if x == y
                    || (x.is_integer() && y.is_integer())
                    || (x.is_float() && y.is_float()) =>
            {
                x
            }
            (Some(x), None) => x,
            (None, Some(y)) => y,
            (None, None) => ColumnType::Text(None),
            (Some(x), Some(y)) => common_type(&[Some(x), Some(y)], "NULLIF").map_err(|_| {
                Error::new(format!(
                    "operator does not exist: {} = {}{NO_OPERATOR}",
                    arg_name(Some(x)),
                    arg_name(Some(y))
                ))
            })?,
        },
        _ => return Ok(None),
    };
    for (a, t) in args.iter().zip(types) {
        if let (None, Expr::Value(v)) = (t, a) {
            if let SqlValue::SingleQuotedString(s) = &v.value {
                super::pipeline::part_of(ty, super::pipeline::Value::Text(s.clone().into()), true)?;
            }
        }
    }
    Ok(Some(ty))
}
/// An ARRAY of no elements cast to `record[]`: an array of a record no type names, holding none, as
/// 18.6 takes it.
pub(super) fn empty_records(expr: &Expr, data_type: &sqlparser::ast::DataType) -> Option<ColumnType> {
    let empty = matches!(expr, Expr::Array(a) if a.elem.is_empty());
    (empty && names_records(data_type)).then(|| array_of(super::image::anonymous(&[])))
}

/// Whether a type is named `record[]`, an array of records no type names.
pub(super) fn names_records(data_type: &sqlparser::ast::DataType) -> bool {
    data_type.to_string().eq_ignore_ascii_case("record[]")
}

/// The type a cast to `record[]` gives a value of type `from`: an array of records its own; a
/// string, or a literal of no type, an array of a record no type names. Refused for any other, in
/// 18.6's words.
pub(super) fn records_cast(from: Option<ColumnType>) -> Result<ColumnType> {
    let record = |t: ColumnType| {
        matches!(t, ColumnType::Composed(r)
            if matches!(r.def(), crate::composed::Composed::Record { .. }))
    };
    match from {
        None => Ok(array_of(super::image::anonymous(&[]))),
        Some(t) if t.is_string() => Ok(array_of(super::image::anonymous(&[]))),
        Some(t) => match element_of(t) {
            Some(e) if record(e) => Ok(t),
            Some(e) => Err(Error::new(format!(
                "cannot cast type {} to record",
                e.pg_name()
            ))),
            None => Err(Error::new(format!(
                "cannot cast type {} to record[]",
                t.pg_name()
            ))),
        },
    }
}
