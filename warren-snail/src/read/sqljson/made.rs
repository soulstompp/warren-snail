//! SQL/JSON's constructors, JSON_OBJECT, JSON_ARRAY (of values and of a query), JSON_OBJECTAGG,
//! JSON_ARRAYAGG, JSON(), JSON_SCALAR and JSON_SERIALIZE, as PostgreSQL 18's grammar reads them and
//! its executor answers them (`ExecEvalJsonConstructor`): each written by the scanner as a call of
//! a name the reader takes, an aggregate as one that folds as json's or jsonb's own, and its
//! RETURNING as its value's coercion to the type it names.

use super::super::pipeline::{self, Computed, Frame, Value};
use super::{JSON, JSONB};
use crate::catalog::ColumnType;
use crate::jsonb::JsonValue;
use crate::{Error, Result};
use sqlparser::ast::{Expr, Function};
use sqlparser::tokenizer::Token;

/// JSON_OBJECT: `('flags', CAST(NULL AS returning), key, value, …)`.
const OBJECT: &str = "\u{1d}json_object";
/// JSON_ARRAY of values: `('flags', CAST(NULL AS returning), value, …)`.
const ARRAY: &str = "\u{1d}json_array";
/// A value written FORMAT JSON: `(value)`.
const FORMATTED: &str = "\u{1d}json_formatted";
/// An aggregate's value in the type its RETURNING names: `(value, CAST(NULL AS returning))`.
const COERCED: &str = "\u{1d}json_coerced";
/// JSON(): `(value, 'unique' or 'plain')`.
const PARSED: &str = "\u{1d}json_parsed";
/// JSON_SCALAR: `(value)`.
const SCALAR: &str = "\u{1d}json_scalar";
/// JSON_SERIALIZE: `(value, CAST(NULL AS returning))`.
const SERIALIZED: &str = "\u{1d}json_serialized";
/// JSON_ARRAYAGG, then `;` and its ON NULL (`absent` or `null`) and what it returns (`json`,
/// `jsonb`, or `derived` from its value's type).
const ARRAYAGG: &str = "\u{1d}json_arrayagg";
/// JSON_OBJECTAGG, then `;` and its ON NULL, its keys (`unique` or `plain`) and what it returns.
const OBJECTAGG: &str = "\u{1d}json_objectagg";
/// The name JSON_ARRAY's query is read under, its one column `a`.
pub(crate) const QUERY: &str = "\u{1d}q";

/// The constructors, by the word that calls each.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Made {
    Object,
    Array,
    ObjectAgg,
    ArrayAgg,
    Parse,
    Scalar,
    Serialize,
}

impl Made {
    pub(crate) fn named(upper: &str) -> Option<Made> {
        Some(match upper {
            "JSON_OBJECT" => Made::Object,
            "JSON_ARRAY" => Made::Array,
            "JSON_OBJECTAGG" => Made::ObjectAgg,
            "JSON_ARRAYAGG" => Made::ArrayAgg,
            "JSON" => Made::Parse,
            "JSON_SCALAR" => Made::Scalar,
            "JSON_SERIALIZE" => Made::Serialize,
            _ => return None,
        })
    }
}

/// A syntax error at a word, in PostgreSQL's words.
fn syntax(at: &str) -> Error {
    Error::coded("42601", format!("syntax error at or near \"{at}\""))
}

/// The tokens of a call's arguments, with each one's depth in parentheses.
struct Toks<'s> {
    text: &'s str,
    t: Vec<(Token, usize, usize)>,
    depth: Vec<i32>,
}

impl<'s> Toks<'s> {
    fn of(text: &'s str) -> Result<Toks<'s>> {
        let t: Vec<(Token, usize, usize)> = super::super::statement::spans(text)?
            .into_iter()
            .filter(|t| !matches!(t.0, Token::Whitespace(_) | Token::EOF))
            .collect();
        let mut depth = Vec::with_capacity(t.len());
        let mut d = 0i32;
        for x in &t {
            if matches!(x.0, Token::RParen | Token::RBracket) {
                d -= 1;
            }
            depth.push(d);
            if matches!(x.0, Token::LParen | Token::LBracket) {
                d += 1;
            }
        }
        Ok(Toks { text, t, depth })
    }

    fn len(&self) -> usize {
        self.t.len()
    }

    fn word(&self, i: usize) -> Option<String> {
        match self.t.get(i).map(|x| &x.0) {
            Some(Token::Word(w)) if w.quote_style.is_none() => Some(w.value.to_ascii_uppercase()),
            _ => None,
        }
    }

    fn is(&self, i: usize, w: &str) -> bool {
        self.top(i) && self.word(i).as_deref() == Some(w)
    }

    fn top(&self, i: usize) -> bool {
        self.depth.get(i) == Some(&0)
    }

    fn text(&self, a: usize, b: usize) -> String {
        match a < b {
            true => self.text[self.t[a].1..self.t[b - 1].2].to_string(),
            false => String::new(),
        }
    }

    /// The token at a place as a syntax error names it.
    fn at(&self, i: usize) -> String {
        match self.t.get(i) {
            Some((Token::Word(w), ..)) => w.value.clone(),
            Some((t, ..)) => t.to_string(),
            None => ")".into(),
        }
    }

    /// NULL ON NULL or ABSENT ON NULL at `i`: where it ends, and whether it is ABSENT.
    fn on_null(&self, i: usize) -> Option<(usize, bool)> {
        let absent = match self.word(i).as_deref() {
            Some("NULL") => false,
            Some("ABSENT") => true,
            _ => return None,
        };
        (self.is(i, "NULL") || self.is(i, "ABSENT"))
            .then_some(())
            .filter(|_| self.is(i + 1, "ON") && self.is(i + 2, "NULL"))
            .map(|_| (i + 3, absent))
    }

    /// WITH or WITHOUT UNIQUE [KEYS] at `i`: where it ends, and whether it is WITH.
    fn uniqueness(&self, i: usize) -> Option<(usize, bool)> {
        let with = match self.word(i).as_deref() {
            Some("WITH") => true,
            Some("WITHOUT") => false,
            _ => return None,
        };
        if !self.top(i) || !self.is(i + 1, "UNIQUE") {
            return None;
        }
        Some(match self.is(i + 2, "KEYS") {
            true => (i + 3, with),
            false => (i + 2, with),
        })
    }

    /// FORMAT JSON [ENCODING name] at `i`: where it ends.
    fn format(&self, i: usize) -> Option<usize> {
        (self.is(i, "FORMAT") && self.is(i + 1, "JSON")).then(|| match self.is(i + 2, "ENCODING") {
            true => i + 4,
            false => i + 2,
        })
    }

    /// RETURNING type [FORMAT JSON] at `i`: where it ends, and the type as written.
    fn returning(&self, i: usize) -> Option<(usize, String)> {
        if !self.is(i, "RETURNING") {
            return None;
        }
        let mut j = i + 1;
        while j < self.len() && self.format(j).is_none() {
            j += 1;
        }
        let ty = self.text(i + 1, j);
        Some((self.format(j).unwrap_or(j), ty))
    }

    /// Whether one of a constructor's closing clauses begins at `i`.
    fn closing(&self, i: usize) -> bool {
        self.on_null(i).is_some() || self.uniqueness(i).is_some() || self.returning(i).is_some()
    }

    /// Where a name and its value part between `a` and `b`: the colon, else the word VALUE after
    /// the name.
    fn named_value(&self, a: usize, b: usize) -> Option<usize> {
        (a..b)
            .find(|&i| self.top(i) && self.t[i].0 == Token::Colon)
            .or_else(|| (a + 1..b).find(|&i| self.is(i, "VALUE")))
    }

    /// The place of each comma at depth 0 before `end`.
    fn commas(&self, end: usize) -> Vec<usize> {
        (0..end)
            .filter(|&i| self.top(i) && self.t[i].0 == Token::Comma)
            .collect()
    }
}

/// A constructor's closing clauses, read in the order its grammar writes them.
#[derive(Default)]
struct Closing {
    absent: Option<bool>,
    unique: Option<bool>,
    returning: Option<String>,
}

/// Its closing clauses from `i` to the end, in order, each once; a syntax error at what follows.
fn closing(t: &Toks, mut i: usize, nulls: bool, keys: bool) -> Result<Closing> {
    let mut c = Closing::default();
    if let (true, Some((end, absent))) = (nulls, t.on_null(i)) {
        c.absent = Some(absent);
        i = end;
    }
    if let (true, Some((end, with))) = (keys, t.uniqueness(i)) {
        c.unique = Some(with);
        i = end;
    }
    if let Some((end, ty)) = t.returning(i) {
        c.returning = Some(ty);
        i = end;
    }
    if i < t.len() {
        return Err(syntax(&t.at(i)));
    }
    Ok(c)
}

/// A value as written, FORMAT JSON after it read as `FORMATTED`'s call.
fn valued(t: &Toks, a: usize, b: usize) -> Result<String> {
    let mut end = b;
    let mut formatted = false;
    for j in a..b {
        if let Some(e) = t.format(j) {
            if e != b {
                return Err(syntax(&t.at(e)));
            }
            end = j;
            formatted = true;
            break;
        }
    }
    if a >= end {
        return Err(syntax(&t.at(a)));
    }
    let v = t.text(a, end);
    Ok(match formatted {
        true => format!("\"{FORMATTED}\"(({v}))"),
        false => format!("({v})"),
    })
}

/// What a RETURNING names, and the name an aggregate's suffix gives it: json or jsonb as itself,
/// any other folded as json and coerced after.
fn returned_as(returning: &Option<String>) -> (&'static str, Option<String>) {
    match returning.as_deref().map(|t| t.trim().to_ascii_lowercase()) {
        None => ("derived", None),
        Some(t) if t == "jsonb" || t == "pg_catalog.jsonb" => ("jsonb", None),
        Some(t) if t == "json" || t == "pg_catalog.json" => ("json", None),
        Some(_) => ("json", returning.clone()),
    }
}

/// Where an aggregate's FILTER and OVER after its call end: the place of their last token, else
/// `close` itself.
pub(crate) fn beside(solid: &[&(Token, usize, usize)], close: usize, m: Made) -> usize {
    if !matches!(m, Made::ObjectAgg | Made::ArrayAgg) {
        return close;
    }
    let word = |i: usize| match solid.get(i).map(|t| &t.0) {
        Some(Token::Word(w)) if w.quote_style.is_none() => Some(w.value.to_ascii_uppercase()),
        _ => None,
    };
    let mut end = close;
    if word(end + 1).as_deref() == Some("FILTER") && solid.get(end + 2).map(|t| &t.0) == Some(&Token::LParen) {
        match super::closing(solid, end + 2) {
            Some(c) => end = c,
            None => return close,
        }
    }
    if word(end + 1).as_deref() == Some("OVER") {
        match solid.get(end + 2).map(|t| &t.0) {
            Some(Token::LParen) => match super::closing(solid, end + 2) {
                Some(c) => end = c,
                None => return close,
            },
            Some(Token::Word(_)) => end += 2,
            _ => {}
        }
    }
    end
}

/// A constructor's call as the reader takes it, its arguments as written between its
/// parentheses and its aggregate's FILTER and OVER (`beside`) after them; none for JSON_OBJECT's
/// own form, the function `json_object`.
pub(crate) fn written(m: Made, inner: &str, beside: &str) -> Result<Option<String>> {
    let t = Toks::of(inner)?;
    let flag = |b: bool, yes: &str, no: &str| if b { yes.to_string() } else { no.to_string() };
    Ok(Some(match m {
        Made::Object | Made::Array => {
            let start = (0..t.len()).find(|&i| t.top(i) && t.closing(i)).unwrap_or(t.len());
            // JSON_ARRAY of a query, as PostgreSQL writes it: the aggregate of its one column.
            let queried = m == Made::Array
                && matches!(t.word(0).as_deref(), Some("SELECT" | "VALUES" | "WITH" | "TABLE"));
            if queried {
                // Its grammar writes no ON NULL beside a query.
                if t.on_null(start).is_some() {
                    return Err(syntax(&t.at(start)));
                }
                let mut end = start;
                let mut format = String::new();
                if let Some(f) = (0..start).find(|&i| t.format(i) == Some(start)) {
                    end = f;
                    format = " FORMAT JSON".into();
                }
                let rest = t.text(start, t.len());
                let agg = written(
                    Made::ArrayAgg,
                    &format!("\"{QUERY}\".a{format} {rest}"),
                    "",
                )?
                .expect("an aggregate");
                return Ok(Some(format!(
                    "(SELECT {agg} FROM ({}) AS \"{QUERY}\"(a))",
                    t.text(0, end)
                )));
            }
            let c = closing(&t, start, true, m == Made::Object)?;
            let mut parts: Vec<String> = Vec::new();
            if start > 0 {
                let mut bounds = vec![0];
                for comma in t.commas(start) {
                    bounds.push(comma);
                    bounds.push(comma + 1);
                }
                bounds.push(start);
                for pair in bounds.chunks(2) {
                    let (a, b) = (pair[0], pair[1]);
                    match m {
                        Made::Object => {
                            let Some(k) = t.named_value(a, b) else {
                                // JSON_OBJECT of no name and value: its own form.
                                if parts.is_empty() && c.returning.is_none() && c.absent.is_none() && c.unique.is_none() {
                                    return Ok(None);
                                }
                                return Err(syntax(&t.at(b)));
                            };
                            if a >= k {
                                return Err(syntax(&t.at(k)));
                            }
                            parts.push(format!("({})", t.text(a, k)));
                            parts.push(valued(&t, k + 1, b)?);
                        }
                        _ => parts.push(valued(&t, a, b)?),
                    }
                }
            }
            let absent = c.absent.unwrap_or(m == Made::Array);
            let flags = format!(
                "{};{};{}",
                flag(absent, "absent", "null"),
                flag(c.unique.unwrap_or(false), "unique", "plain"),
                flag(c.returning.is_some(), "returning", "derived"),
            );
            let name = if m == Made::Object { OBJECT } else { ARRAY };
            let mut call = format!(
                "\"{name}\"('{flags}', CAST(NULL AS {})",
                c.returning.as_deref().unwrap_or("json")
            );
            for p in parts {
                call.push_str(", ");
                call.push_str(&p);
            }
            call.push(')');
            call
        }
        Made::ArrayAgg | Made::ObjectAgg => {
            let start = (0..t.len()).find(|&i| t.top(i) && t.closing(i)).unwrap_or(t.len());
            let objects = m == Made::ObjectAgg;
            let c = closing(&t, start, true, objects)?;
            // Its ORDER BY, JSON_ARRAYAGG's alone.
            let order = match objects {
                false => (0..start).find(|&i| t.is(i, "ORDER") && t.is(i + 1, "BY")),
                true => None,
            };
            let value_end = order.unwrap_or(start);
            if value_end == 0 {
                return Err(syntax(&t.at(0)));
            }
            if t.is(0, "DISTINCT") || t.is(0, "ALL") {
                return Err(syntax(&t.at(0)));
            }
            let args = match objects {
                true => {
                    let k = t
                        .named_value(0, value_end)
                        .ok_or_else(|| syntax(&t.at(value_end)))?;
                    if k == 0 {
                        return Err(syntax(&t.at(0)));
                    }
                    format!("({}), {}", t.text(0, k), valued(&t, k + 1, value_end)?)
                }
                false => valued(&t, 0, value_end)?,
            };
            let order = order.map_or(String::new(), |o| format!(" {}", t.text(o, start)));
            let (returns, coerced) = returned_as(&c.returning);
            let absent = c.absent.unwrap_or(!objects);
            let name = match objects {
                true => format!(
                    "{OBJECTAGG};{};{};{returns}",
                    flag(absent, "absent", "null"),
                    flag(c.unique.unwrap_or(false), "unique", "plain"),
                ),
                false => format!("{ARRAYAGG};{};{returns}", flag(absent, "absent", "null")),
            };
            let call = format!("\"{name}\"({args}{order}){beside}");
            match coerced {
                Some(ty) => format!("\"{COERCED}\"({call}, CAST(NULL AS {ty}))"),
                None => call,
            }
        }
        Made::Parse => {
            let mut end = t.len();
            let mut unique = false;
            if let Some(j) = (0..t.len()).find(|&i| t.top(i) && t.uniqueness(i).is_some()) {
                let (e, with) = t.uniqueness(j).unwrap();
                if e < t.len() {
                    return Err(syntax(&t.at(e)));
                }
                unique = with;
                end = j;
            }
            if let Some(j) = (0..end).find(|&i| t.top(i) && t.returning(i).is_some()) {
                return Err(syntax(&t.at(j)));
            }
            let value_end = (0..end).find(|&i| t.format(i) == Some(end)).unwrap_or(end);
            if value_end == 0 {
                return Err(syntax(&t.at(0)));
            }
            format!(
                "\"{PARSED}\"(({}), '{}')",
                t.text(0, value_end),
                flag(unique, "unique", "plain")
            )
        }
        Made::Scalar => {
            if let Some(&comma) = t.commas(t.len()).first() {
                return Err(syntax(&t.at(comma)));
            }
            if t.len() == 0 {
                return Err(syntax(")"));
            }
            format!("\"{SCALAR}\"(({inner}))")
        }
        Made::Serialize => {
            let start = (0..t.len()).find(|&i| t.top(i) && t.returning(i).is_some()).unwrap_or(t.len());
            let c = closing(&t, start, false, false)?;
            if start == 0 {
                return Err(syntax(&t.at(0)));
            }
            format!(
                "\"{SERIALIZED}\"({}, CAST(NULL AS {}))",
                valued(&t, 0, start)?,
                c.returning.as_deref().unwrap_or("text")
            )
        }
    }))
}

/// Whether a name is one of the aggregates the scanner writes.
pub(crate) fn is_aggregate(name: &str) -> bool {
    name.starts_with(ARRAYAGG) || name.starts_with(OBJECTAGG)
}

/// The aggregate of json or jsonb one of the scanner's folds as, by the type it returns.
pub(crate) fn folded_as(name: &str, ty: Option<ColumnType>) -> Option<String> {
    let mut p = name.split(';');
    let kind = p.next()?;
    let object = match kind {
        ARRAYAGG => false,
        OBJECTAGG => true,
        _ => return None,
    };
    let absent = p.next()? == "absent";
    let unique = object && p.next()? == "unique";
    let base = match ty == Some(JSONB) {
        true => "jsonb",
        false => "json",
    };
    Some(format!(
        "{base}_{}{}{}",
        if object { "object_agg" } else { "agg" },
        if unique { "_unique" } else { "" },
        if absent { "_strict" } else { "" },
    ))
}

/// The type one of the scanner's aggregates returns over its arguments' types.
pub(crate) fn aggregate_type(name: &str, args: &[Option<ColumnType>]) -> Option<ColumnType> {
    if !is_aggregate(name) {
        return None;
    }
    let value = match name.starts_with(OBJECTAGG) {
        true => args.get(1),
        false => args.first(),
    };
    Some(match name.rsplit(';').next() {
        Some("jsonb") => JSONB,
        Some("json") => JSON,
        _ if value == Some(&Some(JSONB)) => JSONB,
        _ => JSON,
    })
}

/// The type a RETURNING clause's carrier names.
fn carried(e: Option<&Expr>) -> Result<Option<ColumnType>> {
    match e {
        Some(Expr::Cast { data_type, .. }) => super::returning(data_type).map(Some),
        _ => Ok(None),
    }
}

/// The type `from`, json or jsonb, is coerced to, refused as PostgreSQL's coerceJsonFuncExpr
/// refuses one it has no assignment cast to.
fn coercible(from: ColumnType, to: ColumnType) -> Result<ColumnType> {
    match to {
        JSON | JSONB | ColumnType::Bytes => Ok(to),
        t if t.is_string() => Ok(to),
        t => Err(Error::coded(
            "42846",
            format!("cannot cast type {} to {}", from.pg_name(), t.pg_name()),
        )),
    }
}

/// The type a call of one of the scanner's names returns over its arguments' types, refused as
/// PostgreSQL's parser refuses it; none where the call is not one.
pub(crate) fn typed(f: &Function, name: &str, types: &[Option<ColumnType>]) -> Result<Option<ColumnType>> {
    let args = super::args_of(f);
    let flags = || match args.first() {
        Some(Expr::Value(v)) => match &v.value {
            sqlparser::ast::Value::SingleQuotedString(s) => s.clone(),
            _ => String::new(),
        },
        _ => String::new(),
    };
    Ok(Some(match name {
        OBJECT | ARRAY => {
            let values: Vec<Option<ColumnType>> = match name {
                OBJECT => types.iter().skip(2).skip(1).step_by(2).copied().collect(),
                _ => types.iter().skip(2).copied().collect(),
            };
            let derived = match values.contains(&Some(JSONB)) {
                true => JSONB,
                false => JSON,
            };
            match flags().ends_with(";returning") {
                true => {
                    let to = carried(args.get(1).copied())?.unwrap_or(JSON);
                    let from = if to == JSONB { JSONB } else { JSON };
                    coercible(from, to)?
                }
                false => derived,
            }
        }
        FORMATTED => match types.first().copied().flatten() {
            Some(t @ (JSON | JSONB)) => t,
            None | Some(ColumnType::Bytes) => JSON,
            Some(t) if t.is_string() => JSON,
            Some(_) => {
                return Err(Error::coded(
                    "42804",
                    "cannot use non-string types with explicit FORMAT JSON clause",
                ))
            }
        },
        COERCED => {
            let from = types.first().copied().flatten().unwrap_or(JSON);
            let to = carried(args.get(1).copied())?.unwrap_or(JSON);
            coercible(from, to)?
        }
        PARSED => {
            let unique = matches!(args.get(1), Some(Expr::Value(v))
                if v.value == sqlparser::ast::Value::SingleQuotedString("unique".into()));
            match (types.first().copied().flatten(), unique) {
                (None | Some(ColumnType::Bytes), _) => {}
                (Some(t), _) if t.is_string() => {}
                (Some(JSON | JSONB), false) => {}
                (Some(_), true) => {
                    return Err(Error::coded(
                        "42804",
                        "cannot use non-string types with WITH UNIQUE KEYS clause",
                    ))
                }
                (Some(t), false) => {
                    return Err(Error::coded(
                        "42846",
                        format!("cannot cast type {} to json", t.pg_name()),
                    ))
                }
            }
            JSON
        }
        SCALAR => JSON,
        SERIALIZED => {
            match types.first().copied().flatten() {
                None | Some(JSON | JSONB | ColumnType::Bytes) => {}
                Some(t) if t.is_string() => {}
                Some(_) => {
                    return Err(Error::coded(
                        "42804",
                        "cannot use non-string types with implicit FORMAT JSON clause",
                    ))
                }
            }
            match carried(args.get(1).copied())?.unwrap_or(ColumnType::Text(None)) {
                t @ ColumnType::Bytes => t,
                t if t.is_string() => t,
                t => {
                    return Err(Error::coded(
                        "42804",
                        format!(
                            "cannot use type {} in RETURNING clause of JSON_SERIALIZE()\nHINT:  \
                             Try returning a string type or bytea.",
                            t.pg_name()
                        ),
                    ))
                }
            }
        }
        _ => match aggregate_type(name, types) {
            Some(t) => t,
            None => return Ok(None),
        },
    }))
}

/// A json's or a jsonb's text in the type `to`: json and jsonb read by their input, a string type
/// as an assignment takes the text, bytea its bytes.
fn returned(v: Value, to: ColumnType) -> Result<Value> {
    let (from, text) = match v {
        Value::Null => return Ok(Value::Null),
        Value::Typed(t @ (JSON | JSONB), s) => (t, s),
        other => return Ok(other),
    };
    Ok(match to {
        _ if to == from => Value::Typed(from, text),
        JSONB => Value::Typed(JSONB, crate::jsonb::jsonb_in(&text)?),
        JSON => Value::Typed(JSON, text),
        ColumnType::Bytes => Value::Bytes(text.into_bytes()),
        to => super::coerce(Value::Text(text.into()), to)?,
    })
}

/// A string's or a bytea's text as json, read by json's input; a json or a jsonb as it is.
fn formatted(v: Value) -> Result<Value> {
    Ok(match v {
        Value::Null => Value::Null,
        v @ Value::Typed(JSON | JSONB, _) => v,
        Value::Bytes(b) => {
            let text = crate::bytes::convert_from(&b, "UTF8")?;
            crate::jsonb::json_check(&text)?;
            Value::Typed(JSON, text)
        }
        v => {
            let text = v.text().unwrap_or_default();
            crate::jsonb::json_check(&text)?;
            Value::Typed(JSON, text)
        }
    })
}

/// A jsonb's bytes as PostgreSQL 18's JSON_SERIALIZE reads them as json's text: its root's header,
/// the count of its pairs or elements beside its kind's flag, little-endian, up to its first zero
/// byte.
fn serialized_jsonb(doc: &str) -> Result<Vec<u8>> {
    let (count, flag): (u32, u32) = match crate::jsonb::jsonb_typeof(doc)? {
        "object" => (crate::jsonb::jsonb_object_keys(doc)?.len() as u32, 0x2000_0000),
        "array" => (crate::jsonb::jsonb_array_length(doc)? as u32, 0x4000_0000),
        _ => (1, 0x5000_0000),
    };
    Ok((count | flag)
        .to_le_bytes()
        .into_iter()
        .take_while(|&b| b != 0)
        .collect())
}

/// A call of one of the scanner's names answered; none where the call is not one.
pub(crate) fn call(
    e: &Expr,
    f: &Function,
    name: &str,
    row: &[Value],
    frame: &Frame,
    computed: &Computed,
) -> Result<Option<Value>> {
    if !matches!(name, OBJECT | ARRAY | FORMATTED | COERCED | PARSED | SCALAR | SERIALIZED) {
        return Ok(None);
    }
    let args = super::args_of(f);
    let ev = |x: &Expr| pipeline::eval(x, row, frame, computed);
    let ty = frame.type_of(e);
    Ok(Some(match name {
        OBJECT | ARRAY => {
            let flags = ev(args[0])?.text().unwrap_or_default();
            let mut p = flags.split(';');
            let absent = p.next() == Some("absent");
            let unique = p.next() == Some("unique");
            let returning = p.next() == Some("returning");
            let to = match returning {
                true => carried(args.get(1).copied())?.unwrap_or(JSON),
                false => ty.unwrap_or(JSON),
            };
            let values = args[2..]
                .iter()
                .map(|x| ev(x).map(|v| super::super::json::json_value(&v)))
                .collect::<Result<Vec<JsonValue>>>()?;
            let jsonb = to == JSONB || (!returning && ty == Some(JSONB));
            let built = match (name, jsonb) {
                (OBJECT, false) => Value::Typed(JSON, crate::jsonb::json_object_worker(&values, absent, unique)?),
                (OBJECT, true) => Value::Typed(JSONB, crate::jsonb::jsonb_object_worker(&values, absent, unique)?),
                (_, false) => Value::Typed(JSON, crate::jsonb::json_array_worker(&values, absent)?),
                (_, true) => Value::Typed(JSONB, crate::jsonb::jsonb_array_worker(&values, absent)?),
            };
            returned(built, to)?
        }
        FORMATTED => formatted(ev(args[0])?)?,
        COERCED => {
            let to = carried(args.get(1).copied())?.unwrap_or(JSON);
            returned(ev(args[0])?, to)?
        }
        PARSED => {
            let unique = matches!(ev(args[1])?.text().as_deref(), Some("unique"));
            match ev(args[0])? {
                Value::Null => Value::Null,
                Value::Typed(JSONB, s) => Value::Typed(JSON, s),
                v @ Value::Typed(JSON, _) => v,
                v => {
                    let text = match v {
                        Value::Bytes(b) => crate::bytes::convert_from(&b, "UTF8")?,
                        v => v.text().unwrap_or_default(),
                    };
                    crate::jsonb::json_check(&text)?;
                    if unique && !crate::jsonb::is_json(&text, crate::jsonb::JsonShape::Value, true) {
                        return Err(Error::coded("22030", "duplicate JSON object key value"));
                    }
                    Value::Typed(JSON, text)
                }
            }
        }
        SCALAR => match ev(args[0])? {
            Value::Null => Value::Null,
            v => super::super::json::call("to_json", &[(v, false)])?.unwrap_or(Value::Null),
        },
        _ => {
            let to = carried(args.get(1).copied())?.unwrap_or(ColumnType::Text(None));
            let bytes = match ev(args[0])? {
                Value::Null => return Ok(Some(Value::Null)),
                Value::Typed(JSONB, s) => serialized_jsonb(&s)?,
                v => match formatted(v)? {
                    Value::Typed(_, s) => s.into_bytes(),
                    _ => return Ok(Some(Value::Null)),
                },
            };
            match to {
                ColumnType::Bytes => Value::Bytes(bytes),
                to => {
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    super::coerce(Value::Text(text.into()), to)?
                }
            }
        }
    }))
}
