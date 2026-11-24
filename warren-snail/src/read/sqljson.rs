//! SQL/JSON's query functions, JSON_VALUE, JSON_QUERY and JSON_EXISTS, as PostgreSQL 18's grammar
//! reads them and its executor answers them (`ExecEvalJsonExprPath`): each written by the scanner as
//! a call of one name the reader takes, its clauses its arguments, and answered over the crate's
//! jsonpath and jsonb. A behavior's DEFAULT is made only where the behavior is taken.

use super::pipeline::{self, Computed, Frame, Value};
use crate::catalog::ColumnType;
use crate::textual::Textual;
use crate::{Error, Result};
use sqlparser::ast::{Expr, Function};
use sqlparser::tokenizer::Token;

pub(super) mod made;
mod table;

/// The name the three are called by once written: `(context, path, CAST(NULL AS returning),
/// 'clauses', ON EMPTY's DEFAULT, ON ERROR's DEFAULT, then each PASSING's name and value)`.
pub(super) const QUERIED: &str = "\u{1d}json";

pub(super) const JSONB: ColumnType = ColumnType::Textual(Textual::Jsonb);
pub(super) const JSON: ColumnType = ColumnType::Textual(Textual::Json);

/// A syntax error at a word, in PostgreSQL's words.
fn syntax(at: &str) -> Error {
    Error::coded("42601", format!("syntax error at or near \"{at}\""))
}

/// The statement with each JSON_VALUE, JSON_QUERY and JSON_EXISTS written as the call of
/// `QUERIED`, and each of SQL/JSON's constructors as `made` writes it; none where it holds none.
pub(crate) fn spelled(sql: &str) -> Result<Option<String>> {
    let lower = sql.to_ascii_lowercase();
    if !lower.contains("json") {
        return Ok(None);
    }
    let Ok(tokens) = super::statement::spans(sql) else {
        return Ok(None);
    };
    let solid: Vec<&(Token, usize, usize)> = tokens
        .iter()
        .filter(|t| !matches!(t.0, Token::Whitespace(_) | Token::EOF))
        .collect();
    let mut out = String::with_capacity(sql.len() + 64);
    let mut at = 0;
    let mut i = 0;
    let mut changed = false;
    while i < solid.len() {
        let (kind, made) = match &solid[i].0 {
            Token::Word(w) if w.quote_style.is_none() => {
                match w.value.to_ascii_uppercase().as_str() {
                    "JSON_VALUE" => (Some(Kind::Value), None),
                    "JSON_QUERY" => (Some(Kind::Query), None),
                    "JSON_EXISTS" => (Some(Kind::Exists), None),
                    other => (None, made::Made::named(other)),
                }
            }
            _ => (None, None),
        };
        let after_period = i > 0 && solid[i - 1].0 == Token::Period;
        let opened = solid.get(i + 1).map(|t| &t.0) == Some(&Token::LParen);
        let table = word_is(&solid[i].0, "json_table");
        if after_period || !opened || (kind.is_none() && made.is_none() && !table) {
            i += 1;
            continue;
        }
        let Some(close) = closing(&solid, i + 1) else {
            return Ok(None);
        };
        // Its arguments are written in turn, so a call inside one is written as its own.
        let inner_start = solid[i + 1].2;
        let inner_end = solid[close].1;
        let inner = &sql[inner_start..inner_end];
        let inner = match spelled(inner)? {
            Some(s) => s,
            None => inner.to_string(),
        };
        let (call, end) = match (kind, made) {
            // JSON_TABLE in FROM: a LATERAL derived table, named `json_table` where nothing after
            // it names it.
            _ if table => {
                let (made, width) = table::written(&inner)?;
                let lateral = i > 0 && word_is(&solid[i - 1].0, "lateral");
                let named = match solid.get(close + 1).map(|t| &t.0) {
                    Some(Token::Word(w)) if w.quote_style.is_some() => true,
                    Some(Token::Word(w)) => !UNNAMED.contains(&w.value.to_ascii_uppercase().as_str()),
                    _ => false,
                };
                // An alias's column list naming more columns than it gives.
                let mut at = close + 1;
                if named && word_is(&solid[at].0, "as") {
                    at += 1;
                }
                if named && solid.get(at + 1).map(|t| &t.0) == Some(&Token::LParen) {
                    let end = closing(&solid, at + 1).unwrap_or(solid.len() - 1);
                    let listed = 1 + solid[at + 2..end]
                        .iter()
                        .filter(|t| t.0 == Token::Comma)
                        .count();
                    if listed > width {
                        return Err(Error::coded(
                            "42P10",
                            format!(
                                "JSON_TABLE function has {width} columns available but {listed} \
                                 columns specified"
                            ),
                        ));
                    }
                }
                let call = format!(
                    "{}{made}{}",
                    if lateral { "" } else { "LATERAL " },
                    if named { "" } else { " AS json_table" }
                );
                (call, close)
            }
            (Some(kind), _) => (written(kind, &inner)?, close),
            (None, Some(m)) => {
                // An aggregate's FILTER and OVER after it.
                let end = made::beside(&solid, close, m);
                let beside = match end > close {
                    true => {
                        let text = &sql[solid[close].2..solid[end].2];
                        spelled(text)?.unwrap_or_else(|| text.to_string())
                    }
                    false => String::new(),
                };
                match made::written(m, &inner, &beside)? {
                    Some(call) => (call, end),
                    // JSON_OBJECT's own form, the function of its name.
                    None => (format!("{}({inner})", &sql[solid[i].1..solid[i].2]), close),
                }
            }
            (None, None) => unreachable!("a kind or a constructor"),
        };
        out.push_str(&sql[at..solid[i].1]);
        out.push_str(&call);
        at = solid[end].2;
        i = end + 1;
        changed = true;
    }
    if !changed {
        return Ok(None);
    }
    out.push_str(&sql[at..]);
    Ok(Some(out))
}

/// The words after a FROM item that begin what follows it, where no alias names it.
const UNNAMED: &[&str] = &[
    "WHERE", "JOIN", "INNER", "LEFT", "RIGHT", "FULL", "CROSS", "NATURAL", "ON", "USING", "GROUP",
    "HAVING", "ORDER", "LIMIT", "OFFSET", "FETCH", "FOR", "WINDOW", "UNION", "INTERSECT", "EXCEPT",
    "RETURNING", "TABLESAMPLE",
];

/// Whether a token is the word `w`, unquoted.
fn word_is(t: &Token, w: &str) -> bool {
    matches!(t, Token::Word(x) if x.quote_style.is_none() && x.value.eq_ignore_ascii_case(w))
}

/// The place of the parenthesis that closes the one opened at `open`.
fn closing(solid: &[&(Token, usize, usize)], open: usize) -> Option<usize> {
    let mut depth = 0i32;
    for (j, t) in solid.iter().enumerate().skip(open) {
        match t.0 {
            Token::LParen | Token::LBracket => depth += 1,
            Token::RParen | Token::RBracket => {
                depth -= 1;
                if depth == 0 {
                    return Some(j);
                }
            }
            _ => {}
        }
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Value,
    Query,
    Exists,
}

/// One call's arguments, as written between its parentheses, written as `QUERIED`'s.
fn written(kind: Kind, inner: &str) -> Result<String> {
    written_for(kind, inner, None)
}

/// `written`, for JSON_TABLE's `column` where it reads one, its errors naming it.
fn written_for(kind: Kind, inner: &str, column: Option<&str>) -> Result<String> {
    let tokens = super::statement::spans(inner)?;
    let t: Vec<&(Token, usize, usize)> = tokens
        .iter()
        .filter(|t| !matches!(t.0, Token::Whitespace(_) | Token::EOF))
        .collect();
    let word = |i: usize| match t.get(i).map(|x| &x.0) {
        Some(Token::Word(w)) if w.quote_style.is_none() => Some(w.value.to_ascii_uppercase()),
        _ => None,
    };
    let is = |i: usize, w: &str| word(i).as_deref() == Some(w);
    // Each token's depth in parentheses, those of the call's own arguments 0.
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
    let top = |i: usize| depth.get(i) == Some(&0);
    let text = |a: usize, b: usize| -> String {
        match a < b {
            true => inner[t[a].1..t[b - 1].2].to_string(),
            false => String::new(),
        }
    };
    // Where a behavior begins at `i`: the place after its ON EMPTY or ON ERROR, and which.
    let behavior = |i: usize| -> Option<(usize, bool)> {
        if !top(i) {
            return None;
        }
        let on = |j: usize| -> Option<(usize, bool)> {
            match (is(j, "ON"), word(j + 1).as_deref()) {
                (true, Some("EMPTY")) => Some((j + 2, true)),
                (true, Some("ERROR")) => Some((j + 2, false)),
                _ => None,
            }
        };
        match word(i)?.as_str() {
            "ERROR" | "NULL" | "TRUE" | "FALSE" | "UNKNOWN" => on(i + 1),
            "EMPTY" => match word(i + 1).as_deref() {
                Some("ARRAY") | Some("OBJECT") => on(i + 2),
                _ => on(i + 1),
            },
            "DEFAULT" => (i + 1..t.len()).filter(|&j| top(j)).find_map(on),
            _ => None,
        }
    };
    let clause = |i: usize| {
        top(i)
            && (matches!(
                word(i).as_deref(),
                Some("PASSING" | "RETURNING" | "WITHOUT" | "KEEP" | "OMIT")
            ) || (is(i, "WITH")
                && matches!(
                    word(i + 1).as_deref(),
                    Some("CONDITIONAL" | "UNCONDITIONAL" | "ARRAY" | "WRAPPER")
                ))
                || behavior(i).is_some())
    };
    // The context item, its FORMAT JSON taken off.
    let comma = (0..t.len())
        .find(|&i| top(i) && t[i].0 == Token::Comma)
        .ok_or_else(|| syntax(")"))?;
    let mut ctx_end = comma;
    if comma >= 2 && is(comma - 2, "FORMAT") && is(comma - 1, "JSON") {
        ctx_end = comma - 2;
    } else if comma >= 4 && is(comma - 4, "FORMAT") && is(comma - 3, "JSON") && is(comma - 2, "ENCODING") {
        ctx_end = comma - 4;
    }
    let ctx = text(0, ctx_end);
    let mut i = comma + 1;
    let path_start = i;
    while i < t.len() && !clause(i) {
        i += 1;
    }
    let path = text(path_start, i);
    if path.is_empty() {
        return Err(syntax(")"));
    }
    let mut passing: Vec<(String, String)> = Vec::new();
    let mut returning: Option<String> = None;
    let mut format_json = false;
    let mut wrapper: Option<&str> = None;
    let mut quotes: Option<&str> = None;
    let mut on_empty: Option<(String, Option<String>)> = None;
    let mut on_error: Option<(String, Option<String>)> = None;
    while i < t.len() {
        let w = word(i).unwrap_or_default();
        if let Some((end, empty)) = behavior(i) {
            let on_at = end - 2;
            let (name, default) = match w.as_str() {
                "DEFAULT" => ("default".to_string(), Some(text(i + 1, on_at))),
                "EMPTY" if is(i + 1, "OBJECT") => ("object".to_string(), None),
                "EMPTY" => ("array".to_string(), None),
                other => (other.to_ascii_lowercase(), None),
            };
            // ON EMPTY comes before ON ERROR, each once.
            let error_given = on_error.is_some();
            let slot = match empty {
                true => &mut on_empty,
                false => &mut on_error,
            };
            if slot.is_some() || (empty && error_given) {
                return Err(syntax(&w.to_ascii_lowercase()));
            }
            *slot = Some((name, default));
            i = end;
            continue;
        }
        match w.as_str() {
            "PASSING" => {
                i += 1;
                loop {
                    let start = i;
                    while i < t.len() && !(top(i) && is(i, "AS")) && !clause(i) {
                        i += 1;
                    }
                    if !is(i, "AS") {
                        return Err(syntax(&word(i).unwrap_or_else(|| ")".into()).to_ascii_lowercase()));
                    }
                    let value = text(start, i);
                    let name = match t.get(i + 1).map(|x| &x.0) {
                        Some(Token::Word(w)) => crate::catalog::ident(&sqlparser::ast::Ident {
                            value: w.value.clone(),
                            quote_style: w.quote_style,
                            span: sqlparser::tokenizer::Span::empty(),
                        }),
                        _ => return Err(syntax(")")),
                    };
                    passing.push((name, value));
                    i += 2;
                    if i < t.len() && top(i) && t[i].0 == Token::Comma {
                        i += 1;
                        continue;
                    }
                    break;
                }
            }
            "RETURNING" if kind == Kind::Exists => return Err(syntax("RETURNING")),
            "RETURNING" => {
                i += 1;
                let start = i;
                while i < t.len() && !clause(i) && !(top(i) && is(i, "FORMAT")) {
                    i += 1;
                }
                returning = Some(text(start, i));
                if is(i, "FORMAT") && is(i + 1, "JSON") {
                    format_json = true;
                    i += 2;
                    if is(i, "ENCODING") {
                        i += 2;
                    }
                }
            }
            "WITH" | "WITHOUT" if kind == Kind::Query => {
                let without = w == "WITHOUT";
                i += 1;
                let mut unconditional = true;
                match word(i).as_deref() {
                    Some("CONDITIONAL") => {
                        unconditional = false;
                        i += 1;
                    }
                    Some("UNCONDITIONAL") => i += 1,
                    _ => {}
                }
                if is(i, "ARRAY") {
                    i += 1;
                }
                if !is(i, "WRAPPER") {
                    return Err(syntax(&word(i).unwrap_or_else(|| ")".into()).to_ascii_lowercase()));
                }
                i += 1;
                wrapper = Some(match (without, unconditional) {
                    (true, _) => "without",
                    (false, true) => "unconditional",
                    (false, false) => "conditional",
                });
            }
            "KEEP" | "OMIT" if kind == Kind::Query => {
                quotes = Some(if w == "KEEP" { "keep" } else { "omit" });
                i += 1;
                if !is(i, "QUOTES") {
                    return Err(syntax(&word(i).unwrap_or_else(|| ")".into()).to_ascii_lowercase()));
                }
                i += 1;
                if is(i, "ON") && is(i + 1, "SCALAR") && is(i + 2, "STRING") {
                    i += 3;
                }
            }
            _ => {
                let at = match &t[i].0 {
                    Token::Word(w) => w.value.clone(),
                    other => other.to_string(),
                };
                return Err(syntax(&at));
            }
        }
    }
    // Each behavior its function takes, else refused in PostgreSQL's words.
    let allowed: &[&str] = match kind {
        Kind::Value => &["error", "null", "default"],
        Kind::Query => &["error", "null", "default", "array", "object"],
        Kind::Exists => &["error", "true", "false", "unknown"],
    };
    // A JSON_TABLE column's refusal names it and says what its kind of column takes.
    let invalid = |on: &str| match column {
        None => Error::coded("42601", format!("invalid {on} behavior")),
        Some(c) => Error::coded(
            "42601",
            format!(
                "invalid {on} behavior for column \"{c}\"\nDETAIL:  Only {} is allowed in {on} for \
                 {} columns.",
                match kind {
                    Kind::Value => "ERROR, NULL, or DEFAULT expression",
                    Kind::Query => "ERROR, NULL, EMPTY ARRAY, EMPTY OBJECT, or DEFAULT expression",
                    Kind::Exists => "ERROR, TRUE, FALSE, or UNKNOWN",
                },
                match kind {
                    Kind::Value => "scalar",
                    Kind::Query => "formatted",
                    Kind::Exists => "EXISTS",
                }
            ),
        ),
    };
    if let Some((b, _)) = &on_empty {
        if kind == Kind::Exists {
            return Err(syntax("ON"));
        }
        if !allowed.contains(&b.as_str()) {
            return Err(invalid("ON EMPTY"));
        }
    }
    if let Some((b, _)) = &on_error {
        if !allowed.contains(&b.as_str()) {
            return Err(invalid("ON ERROR"));
        }
    }
    if kind == Kind::Value && format_json {
        return Err(Error::coded(
            "42601",
            "cannot specify FORMAT JSON in RETURNING clause of JSON_VALUE()",
        ));
    }
    if quotes.is_some() && matches!(wrapper, Some("conditional" | "unconditional")) {
        return Err(Error::coded(
            "42601",
            "SQL/JSON QUOTES behavior must not be specified when WITH WRAPPER is used",
        ));
    }
    let returning = returning.unwrap_or_else(|| {
        match kind {
            Kind::Value => "text",
            Kind::Query => "jsonb",
            Kind::Exists => "boolean",
        }
        .to_string()
    });
    let (empty, empty_default) = on_empty.unwrap_or(("null".into(), None));
    let (error, error_default) = on_error.unwrap_or_else(|| {
        let b = match kind {
            Kind::Exists => "false",
            _ => "null",
        };
        (b.into(), None)
    });
    let clauses = format!(
        "{};{empty};{error};{};{}{}",
        match kind {
            Kind::Value => "value",
            Kind::Query => "query",
            Kind::Exists => "exists",
        },
        wrapper.unwrap_or("without"),
        quotes.unwrap_or("keep"),
        column.map_or(String::new(), |c| format!(";{}", c.replace('\'', "''"))),
    );
    let mut call = format!(
        "\"{QUERIED}\"({ctx}, {path}, CAST(NULL AS {returning}), '{clauses}', {}, {}",
        empty_default.as_deref().map_or("NULL".into(), |d| format!("({d})")),
        error_default.as_deref().map_or("NULL".into(), |d| format!("({d})")),
    );
    for (name, value) in &passing {
        call.push_str(&format!(", '{}', ({value})", name.replace('\'', "''")));
    }
    call.push(')');
    Ok(call)
}

/// The clauses a call of `QUERIED` was written with.
struct Clauses<'c> {
    kind: &'c str,
    empty: &'c str,
    error: &'c str,
    wrapper: &'c str,
    quotes: &'c str,
    /// JSON_TABLE's column it reads, which its errors name.
    column: Option<&'c str>,
}

/// A call's arguments, each an expression; none where one is not.
fn args_of(f: &Function) -> Vec<&Expr> {
    let sqlparser::ast::FunctionArguments::List(l) = &f.args else {
        return Vec::new();
    };
    l.args
        .iter()
        .filter_map(|a| match a {
            sqlparser::ast::FunctionArg::Unnamed(sqlparser::ast::FunctionArgExpr::Expr(e)) => {
                Some(e)
            }
            _ => None,
        })
        .collect()
}

/// A call of `QUERIED`'s arguments, and its clauses' text.
fn clauses_of(f: &Function) -> Option<(Vec<&Expr>, String)> {
    let args = args_of(f);
    let text = match args.get(3) {
        Some(Expr::Value(v)) => match &v.value {
            sqlparser::ast::Value::SingleQuotedString(s) => s.clone(),
            _ => return None,
        },
        _ => return None,
    };
    Some((args, text))
}

fn read_clauses(text: &str) -> Option<Clauses<'_>> {
    let mut p = text.splitn(6, ';');
    Some(Clauses {
        kind: p.next()?,
        empty: p.next()?,
        error: p.next()?,
        wrapper: p.next()?,
        quotes: p.next()?,
        column: p.next(),
    })
}

/// The type a call of `QUERIED` returns, its RETURNING clause's, and its behaviors' DEFAULTs read
/// against it as PostgreSQL's parser reads them; none where the call is not one.
pub(super) fn typed(
    f: &Function,
    name: &str,
    types: &[Option<ColumnType>],
) -> Result<Option<ColumnType>> {
    if name != QUERIED {
        return match name.starts_with('\u{1d}') {
            true => made::typed(f, name, types),
            false => Ok(None),
        };
    }
    let Some((args, text)) = clauses_of(f) else {
        return Ok(None);
    };
    let Some(c) = read_clauses(&text) else {
        return Ok(None);
    };
    let ty = match args.get(2) {
        Some(Expr::Cast { data_type, .. }) => returning(data_type)?,
        _ => return Ok(None),
    };
    // The context item is a json, a jsonb or a string read as one.
    match types.first().copied().flatten() {
        None | Some(JSON) | Some(JSONB) => {}
        Some(t) if t.is_string() => {}
        Some(t) => {
            return Err(Error::coded(
                "42846",
                format!("cannot cast type {} to jsonb", t.pg_name()),
            ))
        }
    }
    // A DEFAULT reads no column, and is cast to the type returned.
    for (at, behavior, on) in [(4, c.empty, "EMPTY"), (5, c.error, "ERROR")] {
        let default = args.get(at).copied();
        if behavior == "default" {
            let mut read = Vec::new();
            if let Some(d) = default {
                pipeline::columns_read(d, &mut read);
            }
            if !read.is_empty() {
                return Err(Error::coded(
                    "42804",
                    "can only specify a constant, non-aggregate function, or operator expression \
                     for DEFAULT",
                ));
            }
            if let Some(Some(d)) = types.get(at) {
                let json = ty == JSON || ty == JSONB;
                if json && !(d.is_string() || *d == JSON || *d == JSONB) {
                    return Err(Error::coded(
                        "42846",
                        format!(
                            "cannot cast behavior expression of type {} to {}",
                            d.pg_name(),
                            ty.pg_name()
                        ),
                    ));
                }
            }
        }
        if matches!(behavior, "array" | "object")
            && !(ty == JSON || ty == JSONB || ty.is_string())
        {
            let which = if behavior == "array" { "EMPTY ARRAY" } else { "EMPTY OBJECT" };
            return Err(Error::coded(
                "42804",
                format!("could not coerce ON {on} expression ({which}) to the RETURNING type"),
            ));
        }
    }
    let _ = c.kind;
    Ok(Some(ty))
}

/// What a path's run gave: its items, or an error a behavior ON ERROR takes.
enum Ran {
    Items(Vec<String>),
    Failed(Error),
}

/// A call of `QUERIED` answered; none where the call is not one.
pub(super) fn call(
    e: &Expr,
    f: &Function,
    row: &[Value],
    frame: &Frame,
    computed: &Computed,
) -> Result<Option<Value>> {
    let name = pipeline::function_name(f);
    if name != QUERIED {
        return match name.starts_with('\u{1d}') {
            true => made::call(e, f, &name, row, frame, computed),
            false => Ok(None),
        };
    }
    let Some((args, text)) = clauses_of(f) else {
        return Ok(None);
    };
    let Some(c) = read_clauses(&text) else {
        return Ok(None);
    };
    let ty = frame
        .type_of(e)
        .or_else(|| match args.get(2) {
            Some(Expr::Cast { data_type, .. }) => returning(data_type).ok(),
            _ => None,
        })
        .unwrap_or(ColumnType::Text(None));
    let ev = |x: &Expr| pipeline::eval(x, row, frame, computed);
    let target = ev(args[0])?;
    let path = ev(args[1])?;
    let mut vars = String::from("{");
    for (k, pair) in args[6..].chunks(2).enumerate() {
        let [name, value] = pair else { break };
        let name = match ev(name)? {
            Value::Text(t) => t.to_string(),
            _ => continue,
        };
        let value = jsonb_of(ev(value)?)?;
        if k > 0 {
            vars.push_str(", ");
        }
        crate::jsonb::escape_json(&mut vars, &name);
        vars.push_str(": ");
        vars.push_str(value.as_deref().unwrap_or("null"));
    }
    vars.push('}');
    if target.is_null() || path.is_null() {
        return Ok(Some(Value::Null));
    }
    let doc = match &target {
        Value::Typed(JSONB, s) => s.to_string(),
        Value::Typed(JSON, s) => crate::jsonb::jsonb_in(s)?,
        other => crate::jsonb::jsonb_in(&other.text().unwrap_or_default())?,
    };
    let path = path.text().unwrap_or_default();
    let vars = crate::jsonb::jsonb_in(&vars)?;
    let run = |silent: bool| crate::jsonpath::jsonb_path_query(&doc, &path, &vars, silent, true);
    // An error the path's own run makes, which its silent run passes over, is a behavior's to take;
    // any other is raised.
    let ran = match run(false) {
        Ok(items) => Ran::Items(items),
        Err(e) => match run(true) {
            Ok(_) => Ran::Failed(e),
            Err(_) => return Err(e),
        },
    };
    let made = |default: usize| -> Result<Value> {
        let v = ev(args[default])?;
        coerce(v, ty)
    };
    let on_error = |failed: Error| -> Result<Value> {
        match c.error {
            "error" => Err(failed),
            "default" => made(5),
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            "array" => document("[]", ty),
            "object" => document("{}", ty),
            _ => Ok(Value::Null),
        }
    };
    // A JSON_TABLE column's errors name it.
    let of_column = c.column.map_or(String::new(), |n| format!(" of column \"{n}\""));
    let scalar_required = match c.column {
        Some(n) => format!("JSON path expression for column \"{n}\" must return single scalar item"),
        None => "JSON path expression in JSON_VALUE must return single scalar item".to_string(),
    };
    let on_empty = || -> Result<Value> {
        match c.empty {
            "error" => Err(Error::coded(
                "22035",
                format!("no SQL/JSON item found for specified path{of_column}"),
            )),
            "default" => made(4),
            "array" => document("[]", ty),
            "object" => document("{}", ty),
            _ => Ok(Value::Null),
        }
    };
    let items = match ran {
        Ran::Items(items) => items,
        Ran::Failed(e) => return on_error(e).map(Some),
    };
    let answered = match c.kind {
        "exists" => Ok(Value::Bool(!items.is_empty())),
        "value" => match items.as_slice() {
            [] => return on_empty().map(Some),
            [item] if item.starts_with('{') || item.starts_with('[') => {
                Err(Error::coded("2203F", scalar_required.clone()))
            }
            [item] if item == "null" => Ok(Value::Null),
            [item] => scalar(item, ty),
            _ => Err(Error::coded("22034", scalar_required.clone())),
        },
        _ => {
            let wrapped = match c.wrapper {
                "unconditional" => true,
                "conditional" => items.len() > 1,
                _ => false,
            };
            match (items.as_slice(), wrapped) {
                ([], _) => return on_empty().map(Some),
                (items, true) => document(&format!("[{}]", items.join(", ")), ty),
                ([item], false) => match (c.quotes, item.starts_with('"')) {
                    ("omit", true) => {
                        let unquoted = crate::jsonb::jsonb_path_text(item, &[])?.unwrap_or_default();
                        unquoted_document(&unquoted, ty)
                    }
                    _ => document(item, ty),
                },
                _ => Err(Error::coded(
                    "22034",
                    match c.column {
                        Some(n) => format!(
                            "JSON path expression for column \"{n}\" must return single item when \
                             no wrapper is requested\nHINT:  Use the WITH WRAPPER clause to wrap \
                             SQL/JSON items into an array."
                        ),
                        None => "JSON path expression in JSON_QUERY must return single item when \
                                 no wrapper is requested"
                            .to_string(),
                    },
                )),
            }
        }
    };
    match answered {
        Ok(v) => Ok(Some(v)),
        Err(e) => on_error(e).map(Some),
    }
}

/// A value as the jsonb a PASSING clause hands its path: a jsonb as it is, a json read as one,
/// any other as `to_jsonb` makes it.
fn jsonb_of(v: Value) -> Result<Option<String>> {
    Ok(match v {
        Value::Null => None,
        Value::Typed(JSONB, s) => Some(s.to_string()),
        Value::Typed(JSON, s) => Some(crate::jsonb::jsonb_in(&s)?),
        v => match super::json::call("to_jsonb", &[(v, false)])? {
            Some(Value::Typed(JSONB, s)) => Some(s.to_string()),
            _ => None,
        },
    })
}

/// A scalar item, as JSON_VALUE returns it in `ty`: a json or a jsonb as the item, any other by
/// the type's input of the item's text, a string's unquoted.
fn scalar(item: &str, ty: ColumnType) -> Result<Value> {
    if ty == JSON || ty == JSONB {
        return document(item, ty);
    }
    let text = crate::jsonb::jsonb_path_text(item, &[])?.unwrap_or_default();
    coerce(Value::Text(text.into()), ty)
}

/// A document's text, as JSON_QUERY returns it in `ty`: a jsonb or a json read by its input, a
/// string as written, an array or a composite made from it as json_populate_type makes it, any
/// other scalar by the type's input of the text.
fn document(text: &str, ty: ColumnType) -> Result<Value> {
    match ty {
        JSONB => Ok(Value::Typed(JSONB, crate::jsonb::jsonb_in(text)?.into())),
        JSON => {
            crate::jsonb::json_check(text)?;
            Ok(Value::Typed(JSON, text.into()))
        }
        ColumnType::Composed(_) => super::populate::of_document(ty, text),
        ty => coerce(Value::Text(text.into()), ty),
    }
}

/// A string scalar's text with its quotes taken off, as JSON_QUERY's OMIT QUOTES returns it.
fn unquoted_document(text: &str, ty: ColumnType) -> Result<Value> {
    match ty {
        JSONB | JSON => document(text, ty),
        ColumnType::Composed(_) => coerce(Value::Text(text.into()), ty),
        ty => coerce(Value::Text(text.into()), ty),
    }
}

/// A value in the type returned, by its input where it is text, as an assignment takes it.
fn coerce(v: Value, ty: ColumnType) -> Result<Value> {
    if v.is_null() {
        return Ok(Value::Null);
    }
    let quoted = matches!(v, Value::Text(_));
    Ok(pipeline::part_value(ty, &pipeline::part_of(ty, v, quoted)?))
}

/// The type a RETURNING clause names: a built-in, an array or a composite of the file's.
fn returning(dt: &sqlparser::ast::DataType) -> Result<ColumnType> {
    crate::catalog::held_type(dt).or_else(|e| crate::composed::resolve(dt).ok_or(e))
}
