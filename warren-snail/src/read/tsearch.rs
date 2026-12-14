//! The functions of text search a pipeline answers by name, over `crate::tsearch`: those of
//! tsvector and tsquery, and those that read a configuration, named beside the text or the one
//! `default_text_search_config` sets, under `simple`, `english` and the file's own.

use super::pipeline::{composed, Value};
use crate::catalog::ColumnType;
use crate::composed::{Composed, Field, Item};
use crate::read::statement::Datum;
use crate::textual::Textual;
use crate::tsearch as ts;
use crate::{Error, Result};

const TSVECTOR: ColumnType = ColumnType::Textual(Textual::Tsvector);
const TSQUERY: ColumnType = ColumnType::Textual(Textual::Tsquery);
const TEXT: ColumnType = ColumnType::Text(None);

/// The set-returning functions of text search.
pub(super) const SETS: [&str; 4] = ["ts_parse", "ts_token_type", "ts_debug", "ts_stat"];

/// The functions of text search that read what the snail does not.
fn unread(name: &str, args: &[Option<ColumnType>]) -> Option<Error> {
    let json = args
        .iter()
        .any(|t| matches!(t, Some(ColumnType::Textual(Textual::Json | Textual::Jsonb))));
    match name {
        "json_to_tsvector" | "jsonb_to_tsvector" => {
            Some(Error::new(format!("{name} is not read yet")))
        }
        "to_tsvector" | "ts_headline" if json => {
            Some(Error::new(format!("{name} of a json is not read yet")))
        }
        _ => None,
    }
}

/// Whether a call names no configuration, so that it reads the file's: `ts_headline`'s forms without
/// one take the query second.
fn names_none(name: &str, types: &[Option<ColumnType>]) -> bool {
    match name {
        "to_tsvector" | "to_tsquery" | "plainto_tsquery" | "phraseto_tsquery"
        | "websearch_to_tsquery" | "ts_debug" => types.len() == 1,
        "ts_headline" => types.len() == 2 || types.get(1) == Some(&Some(TSQUERY)),
        _ => false,
    }
}

/// A call's arguments, the configuration `default_text_search_config` sets before them where it
/// names none.
pub(super) fn named_setting(
    name: &str,
    given: Vec<(Value, bool)>,
    casings: &super::pipeline::Casings,
) -> Result<Vec<(Value, bool)>> {
    let types: Vec<Option<ColumnType>> = given
        .iter()
        .map(|(v, _)| super::pipeline::type_of_value(v))
        .collect();
    if !names_none(name, &types) {
        return Ok(given);
    }
    let config = Value::Text(current(casings)?.into());
    Ok(std::iter::once((config, true)).chain(given).collect())
}

/// The configuration a call naming none reads: the one the session's `default_text_search_config`
/// sets, the file's where it sets none.
pub(super) fn current(casings: &super::pipeline::Casings) -> Result<String> {
    let set = match super::settings::handed("default_text_search_config") {
        Some(set) => set,
        None => ts::set_now(),
    };
    match set {
        Some(set) => Ok(set),
        None => Ok(casings.text_search()?.name().to_string()),
    }
}

/// `get_current_ts_config`, `current_setting` of `default_text_search_config`, and its
/// `set_config` where the session's settings are not handed to the statement: a value set to
/// another refused by name. None where a call is none of them.
pub(super) fn setting(
    name: &str,
    given: &[(Value, bool)],
    casings: &super::pipeline::Casings,
) -> Result<Option<Value>> {
    let named = |i: usize| given.get(i).and_then(|(v, _)| v.text());
    let of_setting = || {
        named(0).is_some_and(|n| n.eq_ignore_ascii_case("default_text_search_config"))
    };
    Ok(Some(match name {
        "get_current_ts_config" if given.is_empty() => {
            Value::Text(ts::config_shown(&current(casings)?)?.into())
        }
        "current_setting" if of_setting() => Value::Text(current(casings)?.into()),
        "set_config"
            if of_setting() && super::settings::handed("default_text_search_config").is_none() =>
        {
            let now = current(casings)?;
            match named(1) {
                Some(value) if ts::setting_of(&value)? == now => Value::Text(now.into()),
                Some(value) => {
                    return Err(Error::new(format!(
                        "set_config: setting \"default_text_search_config\" to \"{value}\" here: \
                         the statement answers under default_text_search_config {now} only"
                    )))
                }
                None => {
                    return Err(Error::new(format!(
                        "set_config: resetting \"default_text_search_config\" here: the \
                         statement answers under default_text_search_config {now} only"
                    )))
                }
            }
        }
        _ => return Ok(None),
    }))
}

/// The record type of a set's rows.
fn record(name: &str) -> ColumnType {
    let f = |names: &[(&str, ColumnType)]| {
        names
            .iter()
            .map(|(n, t)| Field::new(n, *t))
            .collect::<Vec<_>>()
    };
    let text_array = super::typed::array_of(TEXT);
    let fields = match name {
        "unnest" => f(&[
            ("lexeme", TEXT),
            ("positions", super::typed::array_of(ColumnType::Int2)),
            ("weights", text_array),
        ]),
        "ts_parse" => f(&[("tokid", ColumnType::Int4), ("token", TEXT)]),
        "ts_stat" => f(&[
            ("word", TEXT),
            ("ndoc", ColumnType::Int4),
            ("nentry", ColumnType::Int4),
        ]),
        "ts_token_type" => f(&[
            ("tokid", ColumnType::Int4),
            ("alias", TEXT),
            ("description", TEXT),
        ]),
        _ => f(&[
            ("alias", TEXT),
            ("description", TEXT),
            ("token", TEXT),
            ("dictionaries", text_array),
            ("dictionary", TEXT),
            ("lexemes", text_array),
        ]),
    };
    crate::composed::type_of(Composed::Record {
        name: "record".into(),
        fields,
    })
}

/// The type a function of text search returns over its arguments' types, or the refusal of one
/// the snail does not read; none where the name is not one of them.
pub(super) fn typed(name: &str, args: &[Option<ColumnType>]) -> Result<Option<Option<ColumnType>>> {
    let vector = matches!(args.first(), Some(Some(TSVECTOR)));
    if let Some(e) = unread(name, args) {
        return Err(e);
    }
    if names_none(name, args) && !args[0].is_none_or(|t| t.is_string()) {
        return Err(super::typed::no_form(name, args));
    }
    Ok(Some(Some(match name {
        "get_current_ts_config" => TEXT,
        "length" if vector => ColumnType::Int4,
        "unnest" if vector => record("unnest"),
        "numnode" => ColumnType::Int4,
        "strip" | "setweight" | "ts_delete" | "ts_filter" | "array_to_tsvector" | "to_tsvector" => {
            TSVECTOR
        }
        "tsvector_to_array" | "ts_lexize" => super::typed::array_of(TEXT),
        "querytree" | "ts_headline" => TEXT,
        "ts_rewrite"
        | "tsquery_phrase"
        | "to_tsquery"
        | "plainto_tsquery"
        | "phraseto_tsquery"
        | "websearch_to_tsquery" => TSQUERY,
        "ts_rank" | "ts_rank_cd" => ColumnType::Float4,
        "ts_parse" | "ts_token_type" | "ts_debug" | "ts_stat" => record(name),
        _ => return Ok(None),
    })))
}

/// A tsvector or tsquery argument's held text, a quoted literal read by the type's input.
fn held(v: &Value, quoted: bool, kind: Textual) -> Result<String> {
    match v {
        Value::Typed(ColumnType::Textual(k), s) if *k == kind => Ok(s.clone()),
        Value::Text(s) if quoted => crate::textual::text_in(kind, s),
        other => Err(Error::new(format!(
            "{} is no {}",
            super::pipeline::kind_name(other),
            ColumnType::Textual(kind).pg_name()
        ))),
    }
}

/// An array argument's elements as text, a quoted literal read as the array type `element[]`.
fn elements(v: &Value, element: ColumnType) -> Result<Vec<Option<String>>> {
    let item = match v {
        Value::Composed(_, c) => c.item.clone(),
        Value::Text(s) => crate::composed::text_in(super::typed::array_of(element), s)?,
        other => {
            return Err(Error::new(format!(
                "{} is no array",
                super::pipeline::kind_name(other)
            )))
        }
    };
    let Item::Array { elements, dims, .. } = item else {
        return Ok(Vec::new());
    };
    if dims.len() > 1 {
        return Err(Error::new("array must be one-dimensional"));
    }
    Ok(elements
        .iter()
        .map(|e| super::pipeline::part_value(element, e).text())
        .collect())
}

fn int(v: &Value) -> Result<i32> {
    match v {
        Value::Int(x) => i32::try_from(*x).map_err(|_| Error::new("integer out of range")),
        Value::Text(s) => s
            .trim()
            .parse()
            .map_err(|_| Error::new(format!("invalid input syntax for type integer: \"{s}\""))),
        other => Err(Error::new(format!("{other:?} is no integer"))),
    }
}

/// A `"char"` argument's byte.
fn weight(v: &Value) -> u8 {
    v.text().and_then(|t| t.bytes().next()).unwrap_or(0)
}

/// A name argument: a regconfig's, a regdictionary's, or a text's.
fn named(v: &Value) -> String {
    v.text().unwrap_or_default()
}

fn text_array(xs: Vec<String>) -> Item {
    let n = xs.len() as i32;
    Item::Array {
        elements: xs
            .into_iter()
            .map(|x| Item::Scalar(Datum::Text(x)))
            .collect(),
        dims: if n == 0 { Vec::new() } else { vec![n] },
        lower: if n == 0 { Vec::new() } else { vec![1] },
    }
}

/// The value of a function of text search over its arguments' values, each with whether it is a
/// quoted literal; none where the snail answers no function of text search by that name.
pub(super) fn call(name: &str, args: &[(Value, bool)]) -> Result<Option<Value>> {
    let types: Vec<Option<ColumnType>> = args
        .iter()
        .map(|(v, _)| super::pipeline::type_of_value(v))
        .collect();
    let vector_first = matches!(
        args.first(),
        Some((Value::Typed(ColumnType::Textual(Textual::Tsvector), _), _))
    );
    let ours = match name {
        "length" | "unnest" => vector_first,
        n => typed(n, &[]).ok().flatten().is_some() || unread(n, &types).is_some(),
    };
    if !ours || SETS.contains(&name) || name == "unnest" {
        return Ok(None);
    }
    if let Some(e) = unread(name, &types) {
        return Err(e);
    }
    // Every one is strict.
    if args.iter().any(|(v, _)| v.is_null()) {
        return Ok(Some(Value::Null));
    }
    let vec_at = |i: usize| held(&args[i].0, args[i].1, Textual::Tsvector);
    let query_at = |i: usize| held(&args[i].0, args[i].1, Textual::Tsquery);
    let vector = |s: String| Value::Typed(TSVECTOR, s);
    let query = |s: String| Value::Typed(TSQUERY, s);
    let text_at = |i: usize| args[i].0.text().unwrap_or_default();
    // A rank's weights first, where they are given.
    let ranked = |cd: bool| -> Result<Value> {
        let (weights, at) = match &args[0].0 {
            Value::Composed(..) => (Some(elements(&args[0].0, ColumnType::Float4)?), 1),
            Value::Text(_)
                if args[0].1 && args.len() >= 3 && !matches!(args[1].0, Value::Int(_)) =>
            {
                (Some(elements(&args[0].0, ColumnType::Float4)?), 1)
            }
            _ => (None, 0),
        };
        let weights: Option<Vec<Option<f32>>> = weights.map(|w| {
            w.into_iter()
                .map(|x| x.and_then(|x| x.parse().ok()))
                .collect()
        });
        let normalization = match args.get(at + 2) {
            Some((v, _)) => int(v)?,
            None => 0,
        };
        let (v, q) = (vec_at(at)?, query_at(at + 1)?);
        let r = if cd {
            ts::ts_rank_cd(weights.as_deref(), &v, &q, normalization)?
        } else {
            ts::ts_rank(weights.as_deref(), &v, &q, normalization)?
        };
        Ok(Value::Real(r))
    };
    Ok(Some(match (name, args.len()) {
        ("length", 1) => Value::Int(i64::from(ts::ts_length(&vec_at(0)?))),
        ("strip", 1) => vector(ts::strip(&vec_at(0)?)),
        ("setweight", 2) => vector(ts::setweight(&vec_at(0)?, weight(&args[1].0))?),
        ("setweight", 3) => vector(ts::setweight_lexemes(
            &vec_at(0)?,
            weight(&args[1].0),
            &elements(&args[2].0, TEXT)?,
        )?),
        ("ts_delete", 2) if matches!(args[1].0, Value::Composed(..)) => vector(
            ts::ts_delete_lexemes(&vec_at(0)?, &elements(&args[1].0, TEXT)?),
        ),
        ("ts_delete", 2) => vector(ts::ts_delete(&vec_at(0)?, &text_at(1))),
        ("ts_filter", 2) => {
            let w: Vec<Option<u8>> = elements(&args[1].0, ColumnType::Char)?
                .into_iter()
                .map(|x| x.and_then(|x| x.bytes().next()))
                .collect();
            vector(ts::ts_filter(&vec_at(0)?, &w)?)
        }
        ("tsvector_to_array", 1) => composed(
            super::typed::array_of(TEXT),
            text_array(ts::tsvector_to_array(&vec_at(0)?)),
        ),
        ("array_to_tsvector", 1) => vector(ts::array_to_tsvector(&elements(&args[0].0, TEXT)?)?),
        ("numnode", 1) => Value::Int(i64::from(ts::numnode(&query_at(0)?))),
        ("querytree", 1) => Value::Text(ts::querytree(&query_at(0)?).into()),
        ("ts_rewrite", 3) => query(ts::ts_rewrite(&query_at(0)?, &query_at(1)?, &query_at(2)?)?),
        ("tsquery_phrase", 2) => query(ts::tsquery_phrase(&query_at(0)?, &query_at(1)?)?),
        ("tsquery_phrase", 3) => query(ts::tsquery_phrase_distance(
            &query_at(0)?,
            &query_at(1)?,
            int(&args[2].0)?,
        )?),
        ("ts_rank", _) => ranked(false)?,
        ("ts_rank_cd", _) => ranked(true)?,
        ("to_tsvector", 2) => vector(ts::to_tsvector(&named(&args[0].0), &text_at(1))?),
        ("to_tsquery", 2) => query(ts::to_tsquery(&named(&args[0].0), &text_at(1))?),
        ("plainto_tsquery", 2) => query(ts::plainto_tsquery(&named(&args[0].0), &text_at(1))?),
        ("phraseto_tsquery", 2) => query(ts::phraseto_tsquery(&named(&args[0].0), &text_at(1))?),
        ("websearch_to_tsquery", 2) => {
            query(ts::websearch_to_tsquery(&named(&args[0].0), &text_at(1))?)
        }
        ("ts_lexize", 2) => match ts::ts_lexize(&named(&args[0].0), &text_at(1))? {
            Some(xs) => composed(super::typed::array_of(TEXT), text_array(xs)),
            None => Value::Null,
        },
        ("ts_headline", 3 | 4) => Value::Text(
            ts::ts_headline(
                &named(&args[0].0),
                &text_at(1),
                &query_at(2)?,
                args.get(3)
                    .map(|(v, _)| v.text().unwrap_or_default())
                    .as_deref(),
            )?
            .into(),
        ),
        _ => {
            return Err(Error::new(format!(
                "function {name}({}) does not exist",
                args.iter()
                    .map(|(v, _)| super::pipeline::kind_name(v))
                    .collect::<Vec<_>>()
                    .join(", ")
            )))
        }
    }))
}

/// The rows of a set-returning function of text search; none where the name is not one of them.
pub(super) fn sets(name: &str, args: &[(Value, bool)]) -> Result<Option<Vec<Value>>> {
    let vector_first = matches!(
        args.first(),
        Some((Value::Typed(ColumnType::Textual(Textual::Tsvector), _), _))
    );
    if !(SETS.contains(&name) || name == "unnest" && vector_first) {
        return Ok(None);
    }
    if args.iter().any(|(v, _)| v.is_null()) {
        return Ok(Some(Vec::new()));
    }
    let text = |s: String| Item::Scalar(Datum::Text(s));
    let texts = |xs: Option<Vec<String>>| xs.map_or(Item::Null, text_array);
    let int = |x: i32| Item::Scalar(Datum::Int(i64::from(x)));
    let row = |items: Vec<Item>| composed(record(name), Item::Record(items));
    let named = |i: usize| args[i].0.text().unwrap_or_default();
    // A parser by its OID, an integer or an oid: the one parser, `default`, is 3722.
    let parser = || -> Result<String> {
        let oid = match &args[0].0 {
            Value::Int(n) => Some(*n as u32),
            Value::Scalar(ColumnType::Oid, k) => Some(crate::scalars::unsigned_of(*k, 32) as u32),
            _ => None,
        };
        match oid {
            Some(3722) => Ok("default".into()),
            Some(o) => Err(Error::coded(
                "XX000",
                format!("cache lookup failed for text search parser {o}"),
            )),
            None => Ok(named(0)),
        }
    };
    Ok(Some(match (name, args.len()) {
        ("unnest", 1) => {
            let v = held(&args[0].0, args[0].1, Textual::Tsvector)?;
            ts::unnest(&v)
                .into_iter()
                .map(|u| {
                    let positions = u.positions.map_or(Item::Null, |p| {
                        let n = p.len() as i32;
                        Item::Array {
                            elements: p
                                .into_iter()
                                .map(|x| Item::Scalar(Datum::Int(i64::from(x))))
                                .collect(),
                            dims: if n == 0 { Vec::new() } else { vec![n] },
                            lower: if n == 0 { Vec::new() } else { vec![1] },
                        }
                    });
                    row(vec![text(u.lexeme), positions, texts(u.weights)])
                })
                .collect()
        }
        ("ts_parse", 2) => ts::ts_parse(&parser()?, &named(1))?
            .into_iter()
            .map(|(id, token)| row(vec![int(id), text(token)]))
            .collect(),
        ("ts_token_type", 1) => ts::ts_token_type(&parser()?)?
            .into_iter()
            .map(|(id, alias, description)| row(vec![int(id), text(alias), text(description)]))
            .collect(),
        ("ts_debug", 2) => ts::ts_debug(&named(0), &named(1))?
            .into_iter()
            .map(|d| {
                row(vec![
                    text(d.alias),
                    text(d.description),
                    text(d.token),
                    text_array(d.dictionaries),
                    d.dictionary.map_or(Item::Null, text),
                    texts(d.lexemes),
                ])
            })
            .collect(),
        _ => {
            return Err(Error::new(format!(
                "function {name}({} arguments) does not exist",
                args.len()
            )))
        }
    }))
}

/// Whether a question calls a function of text search that runs a question by its text: ts_stat,
/// and ts_rewrite of two arguments.
pub(super) fn runs_text(q: &sqlparser::ast::Query) -> bool {
    use sqlparser::ast::{Expr, FunctionArguments};
    let text = q.to_string();
    if super::relations::words(&text).iter().any(|w| w == "ts_stat") {
        return true;
    }
    sqlparser::ast::visit_expressions(q, |e| match e {
        Expr::Function(f)
            if crate::catalog::object_name(&f.name).rsplit('.').next() == Some("ts_rewrite")
                && matches!(&f.args, FunctionArguments::List(l) if l.args.len() == 2) =>
        {
            std::ops::ControlFlow::Break(())
        }
        _ => std::ops::ControlFlow::Continue(()),
    })
    .is_break()
}

/// The rows of a question a call runs by its text, with its columns' types: read on the round under
/// way, as a function's body is; refused where it writes, as 18.6 runs it read only. A text of
/// several statements is run a statement at a time where `several` (18.6's SPI_execute), the last
/// one's rows answered, and refused in 18.6's words where the call opens it as a cursor.
#[allow(clippy::type_complexity)]
pub(super) fn ran(
    text: &str,
    reads: Option<&dyn super::relations::Reads>,
    several: bool,
) -> Result<(Vec<Option<ColumnType>>, Vec<Vec<Value>>)> {
    let Some(reads) = reads else {
        return Err(Error::new(
            "a question run by its text is read only where its statement reads relations",
        ));
    };
    let catalog = reads.catalog();
    let scanned = super::spelled::scanned(text, catalog.release)?;
    let spelled = super::spelled::spelled(&scanned)?;
    let parsed = super::image::parse_sql(&spelled).map_err(syntax)?;
    if parsed.len() > 1 && !several {
        return Err(Error::coded("42P11", "cannot open multi-query plan as cursor"));
    }
    let mut answer = (Vec::new(), Vec::new());
    for s in &parsed {
        answer = ran_one(reads, s)?;
    }
    Ok(answer)
}

/// One statement of a text a call runs, read on the round under way.
#[allow(clippy::type_complexity)]
fn ran_one(
    reads: &dyn super::relations::Reads,
    s: &sqlparser::ast::Statement,
) -> Result<(Vec<Option<ColumnType>>, Vec<Vec<Value>>)> {
    use sqlparser::ast::Statement;
    let catalog = reads.catalog();
    let q = match s {
        Statement::Query(q) => q,
        s => {
            let verb = s.to_string();
            let verb = verb.split_whitespace().next().unwrap_or_default().to_uppercase();
            return Err(Error::coded(
                "0A000",
                format!("{verb} is not allowed in a non-volatile function"),
            ));
        }
    };
    let q = super::pipeline::windows::written(&super::spelled::between_written(q))?;
    let q = super::computed(catalog, &q)?.unwrap_or(q);
    super::relations::every_row_typed(reads, &q)
}

/// A question's text its parser refuses, in 18.6's words: the word it stopped at, or its end.
fn syntax(e: Error) -> Error {
    let Some((_, found)) = e.0.split_once(", found: ") else {
        return e;
    };
    let found = found.rsplit_once(" at Line: ").map_or(found, |(t, _)| t);
    Error::coded(
        "42601",
        match found {
            "EOF" => "syntax error at end of input".to_string(),
            t => format!("syntax error at or near \"{t}\""),
        },
    )
}

/// A weight's bit in ts_stat's mask, as its second argument names it.
fn weight_bit(c: char) -> u8 {
    match c {
        'A' | 'a' => 8,
        'B' | 'b' => 4,
        'C' | 'c' => 2,
        'D' | 'd' => 1,
        _ => 0,
    }
}

/// ts_stat: each lexeme of the tsvectors its question gives, how many hold it and how many times,
/// counting only positions of the weights named where its second argument names any; greatest
/// first by its bytes, as 18.6 reads its tree.
pub(super) fn stat(
    args: &[(Value, bool)],
    reads: Option<&dyn super::relations::Reads>,
) -> Result<Vec<Value>> {
    if args.iter().any(|(v, _)| v.is_null()) {
        return Ok(Vec::new());
    }
    let mask = args.get(1).map_or(0, |(w, _)| {
        w.text().unwrap_or_default().chars().fold(0, |m, c| m | weight_bit(c))
    });
    let (types, rows) = ran(&args[0].0.text().unwrap_or_default(), reads, false)?;
    if types.len() != 1 || types[0] != Some(TSVECTOR) {
        return Err(Error::coded(
            "22023",
            "ts_stat query must return one tsvector column",
        ));
    }
    let mut words: std::collections::BTreeMap<String, (i64, i64)> = Default::default();
    for r in rows {
        let Some(v) = r.into_iter().next().filter(|v| !v.is_null()) else {
            continue;
        };
        for u in ts::unnest(&held(&v, false, Textual::Tsvector)?) {
            let n = match (&u.positions, &u.weights) {
                (None, _) => i64::from(mask == 0),
                (Some(p), _) if mask == 0 => p.len() as i64,
                (Some(_), w) => w
                    .iter()
                    .flatten()
                    .filter(|w| mask & weight_bit(w.chars().next().unwrap_or('D')) != 0)
                    .count() as i64,
            };
            if n > 0 {
                let e = words.entry(u.lexeme).or_default();
                e.0 += 1;
                e.1 += n;
            }
        }
    }
    let int = |x: i64| Item::Scalar(Datum::Int(x));
    Ok(words
        .into_iter()
        .rev()
        .map(|(w, (docs, entries))| {
            let items = vec![Item::Scalar(Datum::Text(w)), int(docs), int(entries)];
            composed(record("ts_stat"), Item::Record(items))
        })
        .collect())
}

/// ts_rewrite over a question run by its text: each row's target replaced by its substitute in
/// turn (`ts_rewrite_rows`), a row holding a NULL passed over; none where the call is no such one.
pub(super) fn rewritten_by(
    name: &str,
    args: &[(Value, bool)],
    reads: Option<&dyn super::relations::Reads>,
) -> Result<Option<Value>> {
    if name != "ts_rewrite" || args.len() != 2 {
        return Ok(None);
    }
    if args.iter().any(|(v, _)| v.is_null()) {
        return Ok(Some(Value::Null));
    }
    let query = held(&args[0].0, args[0].1, Textual::Tsquery)?;
    let (types, rows) = ran(&args[1].0.text().unwrap_or_default(), reads, false)?;
    if types.len() != 2 || types.iter().any(|t| *t != Some(TSQUERY)) {
        return Err(Error::coded(
            "22023",
            "ts_rewrite query must return two tsquery columns",
        ));
    }
    let mut pairs = Vec::new();
    for r in rows {
        let (Some(t), Some(s)) = (
            r.first().filter(|v| !v.is_null()),
            r.get(1).filter(|v| !v.is_null()),
        ) else {
            continue;
        };
        pairs.push((held(t, false, Textual::Tsquery)?, held(s, false, Textual::Tsquery)?));
    }
    Ok(Some(Value::Typed(TSQUERY, ts::ts_rewrite_rows(&query, &pairs)?)))
}