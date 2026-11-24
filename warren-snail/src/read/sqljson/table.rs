//! JSON_TABLE, as PostgreSQL 18's grammar reads it and its executor answers it
//! (`JsonTablePlanScanNextRow`): written by the scanner as a LATERAL derived table over its row
//! pattern's items, each column JSON_VALUE, JSON_QUERY or JSON_EXISTS of its level's item as
//! `transformJsonTableColumn` makes it, each NESTED path's rows joined to its parent's as an outer
//! join, the rows of a level's NESTED paths one after another.

use crate::{Error, Result};
use sqlparser::tokenizer::Token;

/// The name a level's items are read under: `ITEM` the item, `ORDINAL` its place among them.
const ITEM: &str = "\u{1d}i";
const ORDINAL: &str = "\u{1d}o";

/// A token of the call, where it starts and where it ends in its text.
type Span = (Token, usize, usize);

/// A column of a level, as written.
enum Column {
    Ordinality {
        name: String,
    },
    /// A regular column: its type, its path, the clauses after them, and whether JSON_QUERY reads
    /// it (FORMAT JSON, a WRAPPER or QUOTES clause, or a type JSON_VALUE does not return).
    Regular {
        name: String,
        ty: String,
        path: Option<String>,
        format: String,
        clauses: String,
        query: bool,
    },
    Exists {
        name: String,
        ty: String,
        path: Option<String>,
        clauses: String,
    },
    Nested {
        path: String,
        name: Option<String>,
        columns: Vec<Column>,
    },
}

/// What every level's paths read: the PASSING clause as written, and the variables it names as a
/// jsonb object; and whether a row pattern's error is raised (ERROR ON ERROR) or leaves no row.
struct Reading {
    passing: String,
    vars: String,
    silent: bool,
}

fn syntax(at: &str) -> Error {
    Error::coded("42601", format!("syntax error at or near \"{at}\""))
}

/// The word a token is, upper-cased, where it is one unquoted.
fn word(t: Option<&Span>) -> Option<String> {
    match t.map(|s| &s.0) {
        Some(Token::Word(w)) if w.quote_style.is_none() => Some(w.value.to_ascii_uppercase()),
        _ => None,
    }
}

/// The tokens of a text that are not whitespace.
fn solid(text: &str) -> Result<Vec<Span>> {
    Ok(super::super::statement::spans(text)?
        .into_iter()
        .filter(|t| !matches!(t.0, Token::Whitespace(_) | Token::EOF))
        .collect())
}

/// The place of the parenthesis closing the one opened at `open`.
fn closing(t: &[Span], open: usize) -> Option<usize> {
    let mut depth = 0i32;
    for (j, s) in t.iter().enumerate().skip(open) {
        match s.0 {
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

/// The first place from `from` on, outside any parentheses, where `stop` holds.
fn until(t: &[Span], from: usize, stop: impl Fn(&[Span], usize) -> bool) -> usize {
    let mut depth = 0i32;
    let mut i = from;
    while i < t.len() {
        match t[i].0 {
            Token::LParen | Token::LBracket => depth += 1,
            Token::RParen | Token::RBracket => depth -= 1,
            _ if depth == 0 && stop(t, i) => return i,
            _ => {}
        }
        i += 1;
    }
    t.len()
}

/// The text of the tokens `from..to`.
fn text<'s>(src: &'s str, t: &[Span], from: usize, to: usize) -> &'s str {
    match from < to {
        true => &src[t[from].1..t[to - 1].2],
        false => "",
    }
}

/// A name as the column it names is matched by: a quoted name as written, any other folded.
fn folded(s: &Span) -> String {
    match &s.0 {
        Token::Word(w) if w.quote_style.is_some() => w.value.clone(),
        Token::Word(w) => w.value.to_lowercase(),
        other => other.to_string(),
    }
}

/// JSON_TABLE's arguments, as written between its parentheses, written as the derived table that
/// answers it, its alias for the caller to write; and how many columns it gives.
pub(super) fn written(inner: &str) -> Result<(String, usize)> {
    let t = solid(inner)?;
    let comma = until(&t, 0, |t, i| t[i].0 == Token::Comma);
    if comma == 0 || comma >= t.len() {
        return Err(syntax(t.get(comma).map_or(")".to_string(), |s| s.0.to_string()).as_str()));
    }
    let context = text(inner, &t, 0, comma);
    let ends_path = |t: &[Span], i: usize| {
        matches!(word(t.get(i)).as_deref(), Some("AS" | "PASSING" | "COLUMNS"))
    };
    let path_end = until(&t, comma + 1, ends_path);
    let path = text(inner, &t, comma + 1, path_end);
    let string = matches!(
        t.get(comma + 1).map(|s| &s.0),
        Some(
            Token::SingleQuotedString(_)
                | Token::EscapedStringLiteral(_)
                | Token::DollarQuotedString(_)
                | Token::UnicodeStringLiteral(_)
        )
    );
    if !string || path_end != comma + 2 {
        return Err(Error::coded(
            "0A000",
            "only string constants are supported in JSON_TABLE path specification",
        ));
    }
    let mut names: Vec<String> = Vec::new();
    let mut i = path_end;
    if word(t.get(i)).as_deref() == Some("AS") {
        let n = t.get(i + 1).ok_or_else(|| syntax(")"))?;
        names.push(folded(n));
        i += 2;
    }
    // PASSING's values, each by the name it gives it.
    let mut passing = String::new();
    let mut vars: Vec<(String, String)> = Vec::new();
    if word(t.get(i)).as_deref() == Some("PASSING") {
        let start = i;
        i += 1;
        loop {
            let as_at = until(&t, i, |t, k| word(t.get(k)).as_deref() == Some("AS"));
            let name = t.get(as_at + 1).ok_or_else(|| syntax(")"))?;
            vars.push((folded(name), text(inner, &t, i, as_at).to_string()));
            i = as_at + 2;
            match t.get(i).map(|s| &s.0) {
                Some(Token::Comma) => i += 1,
                _ => break,
            }
        }
        passing = format!(" {}", text(inner, &t, start, i));
    }
    if word(t.get(i)).as_deref() != Some("COLUMNS") || t.get(i + 1).map(|s| &s.0) != Some(&Token::LParen) {
        return Err(syntax(t.get(i).map_or(")".to_string(), |s| s.0.to_string()).as_str()));
    }
    let close = closing(&t, i + 1).ok_or_else(|| syntax(")"))?;
    let columns = read_columns(inner, &t[i + 2..close])?;
    // The top level's ON ERROR: EMPTY [ARRAY] or ERROR alone.
    let rest: Vec<String> = t[close + 1..]
        .iter()
        .map(|s| word(Some(s)).unwrap_or_else(|| s.0.to_string()))
        .collect();
    let silent = match rest.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] | ["EMPTY", "ON", "ERROR"] | ["EMPTY", "ARRAY", "ON", "ERROR"] => true,
        ["ERROR", "ON", "ERROR"] => false,
        [.., "ON", "ERROR"] => {
            return Err(Error::coded(
                "42601",
                "invalid ON ERROR behavior\nDETAIL:  Only EMPTY [ ARRAY ] or ERROR is allowed in the \
                 top-level ON ERROR clause.",
            ))
        }
        [first, ..] => return Err(syntax(first)),
    };
    named_once(&columns, &mut names)?;
    let vars = match vars.is_empty() {
        true => "'{}'::jsonb".to_string(),
        false => format!(
            "jsonb_build_object({})",
            vars.iter()
                .map(|(n, v)| format!("'{}', {v}", n.replace('\'', "''")))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    let reading = Reading {
        passing,
        vars,
        silent,
    };
    let mut made = 0;
    let level = level(
        &format!("CAST({context} AS jsonb)"),
        path,
        &columns,
        &reading,
        &[],
        &[],
        &mut made,
    )?;
    let mut shaped = Vec::new();
    shape(&columns, &mut shaped);
    Ok((format!("({level})"), shaped.len()))
}

/// Each name a level and its NESTED paths give a column or a path, once among them all, in the
/// order written; and one FOR ORDINALITY a level.
fn named_once(columns: &[Column], names: &mut Vec<String>) -> Result<()> {
    let once = |key: String, names: &mut Vec<String>| match names.contains(&key) {
        true => Err(Error::coded(
            "42712",
            format!("duplicate JSON_TABLE column or path name: {key}"),
        )),
        false => {
            names.push(key);
            Ok(())
        }
    };
    for c in columns {
        match c {
            Column::Ordinality { name }
            | Column::Regular { name, .. }
            | Column::Exists { name, .. } => once(folded_name(name), names)?,
            Column::Nested { name, columns, .. } => {
                if let Some(n) = name {
                    once(n.clone(), names)?;
                }
                named_once(columns, names)?;
            }
        }
    }
    let ordinals = columns
        .iter()
        .filter(|c| matches!(c, Column::Ordinality { .. }))
        .count();
    match ordinals > 1 {
        true => Err(Error::coded("42601", "only one FOR ORDINALITY column is allowed")),
        false => Ok(()),
    }
}

/// A column's name as written, as the name it gives.
fn folded_name(written: &str) -> String {
    match written.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        Some(q) => q.replace("\"\"", "\""),
        None => written.to_lowercase(),
    }
}

/// A level's columns as written between its COLUMNS' parentheses.
fn read_columns(src: &str, t: &[Span]) -> Result<Vec<Column>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < t.len() {
        let end = until(t, i, |t, k| t[k].0 == Token::Comma);
        out.push(read_column(src, &t[i..end])?);
        i = end + 1;
    }
    Ok(out)
}

/// The words that end a column's type.
const AFTER_TYPE: &[&str] = &[
    "FORMAT", "PATH", "EXISTS", "WITH", "WITHOUT", "KEEP", "OMIT", "ERROR", "NULL", "EMPTY",
    "DEFAULT", "TRUE", "FALSE", "UNKNOWN",
];

fn read_column(src: &str, t: &[Span]) -> Result<Column> {
    let first = t.first().ok_or_else(|| syntax(")"))?;
    let at = |i: usize| word(t.get(i));
    // A string's text as a path, the grammar's refusal at any other token.
    let path_at = |i: usize| -> Result<String> {
        match t.get(i).map(|s| &s.0) {
            Some(
                Token::SingleQuotedString(_)
                | Token::EscapedStringLiteral(_)
                | Token::DollarQuotedString(_)
                | Token::UnicodeStringLiteral(_),
            ) => Ok(text(src, t, i, i + 1).to_string()),
            Some(other) => Err(syntax(&other.to_string())),
            None => Err(syntax(")")),
        }
    };
    if at(0).as_deref() == Some("NESTED") {
        let mut i = 1;
        if at(i).as_deref() == Some("PATH") {
            i += 1;
        }
        let path = path_at(i)?;
        i += 1;
        let mut name = None;
        if at(i).as_deref() == Some("AS") {
            name = t.get(i + 1).map(folded);
            i += 2;
        }
        if at(i).as_deref() != Some("COLUMNS") || t.get(i + 1).map(|s| &s.0) != Some(&Token::LParen) {
            return Err(syntax(&t.get(i).map_or(")".to_string(), |s| s.0.to_string())));
        }
        let close = closing(t, i + 1).ok_or_else(|| syntax(")"))?;
        let columns = read_columns(src, &t[i + 2..close])?;
        return Ok(Column::Nested {
            path,
            name,
            columns,
        });
    }
    let name = text(src, t, 0, 1).to_string();
    if !matches!(first.0, Token::Word(_)) {
        return Err(syntax(&first.0.to_string()));
    }
    if at(1).as_deref() == Some("FOR") && at(2).as_deref() == Some("ORDINALITY") {
        return Ok(Column::Ordinality { name });
    }
    // Its type, up to the first clause: WITH or WITHOUT TIME ZONE among its words.
    let type_end = until(t, 1, |t, k| {
        word(t.get(k)).is_some_and(|w| {
            AFTER_TYPE.contains(&w.as_str())
                && !(matches!(w.as_str(), "WITH" | "WITHOUT") && word(t.get(k + 1)).as_deref() == Some("TIME"))
        })
    });
    let ty = text(src, t, 1, type_end).to_string();
    if ty.is_empty() {
        return Err(syntax(&t.get(1).map_or(")".to_string(), |s| s.0.to_string())));
    }
    let mut i = type_end;
    if at(i).as_deref() == Some("EXISTS") {
        i += 1;
        let mut path = None;
        if at(i).as_deref() == Some("PATH") {
            path = Some(path_at(i + 1)?);
            i += 2;
        }
        let clauses = text(src, t, i, t.len()).to_string();
        return Ok(Column::Exists {
            name,
            ty,
            path,
            clauses,
        });
    }
    let mut format = String::new();
    if at(i).as_deref() == Some("FORMAT") {
        let end = until(t, i, |t, k| word(t.get(k)).as_deref() == Some("PATH")
            || word(t.get(k)).is_some_and(|w| AFTER_TYPE[3..].contains(&w.as_str())));
        format = format!(" {}", text(src, t, i, end));
        i = end;
    }
    let mut path = None;
    if at(i).as_deref() == Some("PATH") {
        path = Some(path_at(i + 1)?);
        i += 2;
    }
    let clauses = text(src, t, i, t.len()).to_string();
    let shaped = t[i..].iter().any(|s| {
        matches!(word(Some(s)).as_deref(), Some("WRAPPER" | "QUOTES"))
    });
    let lower = ty.to_ascii_lowercase();
    let composite = lower.ends_with(']')
        || lower.split_whitespace().any(|w| w == "array")
        || matches!(lower.as_str(), "json" | "jsonb" | "record" | "pg_catalog.json" | "pg_catalog.jsonb");
    Ok(Column::Regular {
        name,
        query: !format.is_empty() || shaped || composite,
        ty,
        path,
        format,
        clauses,
    })
}

/// A column's path: as written, or `$."name"` where none is.
fn path_of(path: &Option<String>, name: &str) -> String {
    match path {
        Some(p) => p.clone(),
        None => {
            let key = folded_name(name).replace('\\', "\\\\").replace('"', "\\\"");
            format!("'$.\"{}\"'", key.replace('\'', "''"))
        }
    }
}

/// Each column a level and its NESTED paths give, by its name and its type.
fn shape(columns: &[Column], out: &mut Vec<(String, String)>) {
    for c in columns {
        match c {
            Column::Ordinality { name } => out.push((name.clone(), "integer".to_string())),
            Column::Regular { name, ty, .. } | Column::Exists { name, ty, .. } => {
                out.push((name.clone(), ty.clone()))
            }
            Column::Nested { .. } => {}
        }
    }
    for c in columns {
        if let Column::Nested { columns, .. } = c {
            shape(columns, out);
        }
    }
}

/// NULLs of each column's type, by its name.
fn nulls(shaped: &[(String, String)]) -> Vec<String> {
    shaped
        .iter()
        .map(|(n, ty)| format!("CAST(NULL AS {ty}) AS {n}"))
        .collect()
}

/// One level as a question: its items of `context` along `path`, each row its own columns, then its
/// NESTED paths' rows joined to it, one after another, each NULL where none is; `before` and
/// `after` the NULLs of its siblings' columns around its own.
fn level(
    context: &str,
    path: &str,
    columns: &[Column],
    reading: &Reading,
    before: &[String],
    after: &[String],
    made: &mut usize,
) -> Result<String> {
    let by = format!("\"\u{1d}jt{}\"", *made);
    *made += 1;
    let item = format!("{by}.\"{ITEM}\"");
    let passing = &reading.passing;
    let mut items: Vec<String> = before.to_vec();
    for c in columns {
        items.push(match c {
            Column::Ordinality { name } => format!("CAST({by}.\"{ORDINAL}\" AS integer) AS {name}"),
            Column::Regular {
                name,
                ty,
                path,
                format,
                clauses,
                query,
            } => {
                let kind = match *query {
                    true => super::Kind::Query,
                    false => super::Kind::Value,
                };
                let args = format!(
                    "{item}, {}{passing} RETURNING {ty}{format} {clauses}",
                    path_of(path, name)
                );
                let call = super::written_for(kind, &args, Some(folded_name(name).as_str()))?;
                format!("{call} AS {name}")
            }
            Column::Exists {
                name,
                ty,
                path,
                clauses,
            } => {
                let args = format!("{item}, {}{passing} {clauses}", path_of(path, name));
                let call = super::written_for(super::Kind::Exists, &args, Some(folded_name(name).as_str()))?;
                format!("CAST({call} AS {ty}) AS {name}")
            }
            Column::Nested { .. } => continue,
        });
    }
    let (paths, nested): (Vec<&str>, Vec<&[Column]>) = columns
        .iter()
        .filter_map(|c| match c {
            Column::Nested { path, columns, .. } => Some((path.as_str(), columns.as_slice())),
            _ => None,
        })
        .unzip();
    let mut joined = String::new();
    if !nested.is_empty() {
        let shapes: Vec<Vec<(String, String)>> = nested
            .iter()
            .map(|cols| {
                let mut s = Vec::new();
                shape(cols, &mut s);
                s
            })
            .collect();
        let mut arms = Vec::new();
        for (k, cols) in nested.iter().enumerate() {
            let before: Vec<String> = shapes[..k].iter().flat_map(|s| nulls(s)).collect();
            let after: Vec<String> = shapes[k + 1..].iter().flat_map(|s| nulls(s)).collect();
            arms.push(level(&item, paths[k], cols, reading, &before, &after, made)?);
        }
        let k = format!("\"\u{1d}jt{}\"", *made);
        *made += 1;
        items.push(format!("{k}.*"));
        joined = format!(" LEFT JOIN LATERAL ({}) AS {k} ON true", arms.join(" UNION ALL "));
    }
    items.extend(after.iter().cloned());
    Ok(format!(
        "SELECT {} FROM jsonb_path_query_tz({context}, {path}, {}, {}) WITH ORDINALITY AS \
         {by}(\"{ITEM}\", \"{ORDINAL}\"){joined}",
        items.join(", "),
        reading.vars,
        reading.silent,
    ))
}
