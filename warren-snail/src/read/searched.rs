//! A recursive WITH query's SEARCH and CYCLE clauses, which sqlparser does not read, written as
//! PostgreSQL 18.6's rewriter writes them (rewriteSearchAndCycle) before the statement is read: each
//! of the query's two terms read through a derived table of the WITH query's columns, the columns
//! each clause adds made there, a cycle's mark stopping the recursive term where it is set; each
//! clause checked first as 18.6's parse analysis checks it.

use crate::{Error, Result};
use sqlparser::ast::{Expr, Ident, SelectItem, SetExpr, SetOperator, SetQuantifier, TableFactor};
use sqlparser::tokenizer::Token;

/// SEARCH { DEPTH | BREADTH } FIRST BY column [, …] SET column.
struct Search {
    breadth: bool,
    by: Vec<String>,
    set: String,
}

/// CYCLE column [, …] SET column [TO value DEFAULT value] USING column.
struct Cycle {
    by: Vec<String>,
    mark: String,
    to: String,
    default: String,
    path: String,
}

type Spans<'s> = Vec<&'s (Token, usize, usize)>;

/// The statement with each recursive WITH query's SEARCH and CYCLE clauses written out; none where
/// it holds none.
pub(super) fn written(sql: &str) -> Result<Option<String>> {
    let lower = sql.to_ascii_lowercase();
    if !lower.contains("with") || !(lower.contains("search") || lower.contains("cycle")) {
        return Ok(None);
    }
    let spans = super::statement::spans(sql)?;
    let t: Spans = spans
        .iter()
        .filter(|(t, _, _)| !matches!(t, Token::Whitespace(_) | Token::EOF))
        .collect();
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut i = 0;
    while i < t.len() {
        if word(&t, i).as_deref() != Some("WITH") {
            i += 1;
            continue;
        }
        let recursive = word(&t, i + 1).as_deref() == Some("RECURSIVE");
        let mut j = i + 1 + usize::from(recursive);
        while let Some((end, edit)) = query(sql, &t, j, recursive)? {
            if let Some(edit) = edit {
                edits.push(edit);
            }
            j = end;
            if !matches!(t.get(j).map(|x| &x.0), Some(Token::Comma)) {
                break;
            }
            j += 1;
        }
        i = j.max(i + 1);
    }
    if edits.is_empty() {
        return Ok(None);
    }
    let mut out = sql.to_string();
    for (start, end, text) in edits.into_iter().rev() {
        out.replace_range(start..end, &text);
    }
    Ok(Some(out))
}

/// The word at `i`, upper-cased where it is not quoted.
fn word(t: &Spans, i: usize) -> Option<String> {
    match t.get(i).map(|x| &x.0) {
        Some(Token::Word(w)) if w.quote_style.is_none() => Some(w.value.to_ascii_uppercase()),
        _ => None,
    }
}

/// The name at `i`, folded unless quoted.
fn name(t: &Spans, i: usize) -> Option<String> {
    match t.get(i).map(|x| &x.0) {
        Some(Token::Word(w)) => Some(match w.quote_style {
            Some(_) => w.value.clone(),
            None => w.value.to_lowercase(),
        }),
        _ => None,
    }
}

fn is(t: &Spans, i: usize, token: &Token) -> bool {
    t.get(i).map(|x| &x.0) == Some(token)
}

/// Names separated by commas from `i`, and where they end.
fn names(t: &Spans, mut i: usize) -> (Vec<String>, usize) {
    let mut out = Vec::new();
    while let Some(n) = name(t, i) {
        out.push(n);
        i += 1;
        if !is(t, i, &Token::Comma) {
            break;
        }
        i += 1;
    }
    (out, i)
}

/// One WITH query from `i`: where it ends, and its text written out where it holds a SEARCH or
/// CYCLE clause (its bytes' start and end, and the text); none where `i` starts no WITH query. A
/// clause on a WITH not RECURSIVE refused as 18.6 refuses it.
#[allow(clippy::type_complexity)]
fn query(sql: &str, t: &Spans, i: usize, recursive: bool) -> Result<Option<(usize, Option<(usize, usize, String)>)>> {
    let Some(cte) = name(t, i) else {
        return Ok(None);
    };
    let mut j = i + 1;
    let mut listed = Vec::new();
    if is(t, j, &Token::LParen) {
        let (cols, at) = names(t, j + 1);
        if !is(t, at, &Token::RParen) {
            return Ok(None);
        }
        listed = cols;
        j = at + 1;
    }
    if word(t, j).as_deref() != Some("AS") {
        return Ok(None);
    }
    j += 1;
    let mut materialized = "";
    if word(t, j).as_deref() == Some("NOT") && word(t, j + 1).as_deref() == Some("MATERIALIZED") {
        materialized = "NOT MATERIALIZED ";
        j += 2;
    } else if word(t, j).as_deref() == Some("MATERIALIZED") {
        materialized = "MATERIALIZED ";
        j += 1;
    }
    if !is(t, j, &Token::LParen) {
        return Ok(None);
    }
    let open = j;
    let mut depth = 0;
    let close = loop {
        match t.get(j).map(|x| &x.0) {
            Some(Token::LParen) => depth += 1,
            Some(Token::RParen) => {
                depth -= 1;
                if depth == 0 {
                    break j;
                }
            }
            None => return Ok(None),
            _ => {}
        }
        j += 1;
    };
    j = close + 1;
    let search = match word(t, j).as_deref() {
        Some("SEARCH") => {
            let breadth = match word(t, j + 1).as_deref() {
                Some("BREADTH") => true,
                Some("DEPTH") => false,
                _ => return Ok(Some((j, None))),
            };
            if word(t, j + 2).as_deref() != Some("FIRST") || word(t, j + 3).as_deref() != Some("BY")
            {
                return Ok(Some((j, None)));
            }
            let (by, at) = names(t, j + 4);
            let (true, Some(set)) = (word(t, at).as_deref() == Some("SET"), name(t, at + 1)) else {
                return Ok(Some((j, None)));
            };
            j = at + 2;
            Some(Search { breadth, by, set })
        }
        _ => None,
    };
    let cycle = match word(t, j).as_deref() {
        Some("CYCLE") => {
            let (by, at) = names(t, j + 1);
            let (true, Some(mark)) = (word(t, at).as_deref() == Some("SET"), name(t, at + 1)) else {
                return Ok(Some((j, None)));
            };
            let mut k = at + 2;
            let (mut to, mut default) = ("true".to_string(), "false".to_string());
            if word(t, k).as_deref() == Some("TO") {
                let d = (k + 1..t.len()).find(|&x| word(t, x).as_deref() == Some("DEFAULT"));
                let u = d.and_then(|d| (d + 1..t.len()).find(|&x| word(t, x).as_deref() == Some("USING")));
                let (Some(d), Some(u)) = (d, u) else {
                    return Ok(Some((j, None)));
                };
                to = sql[t[k + 1].1..t[d - 1].2].to_string();
                default = sql[t[d + 1].1..t[u - 1].2].to_string();
                k = u;
            }
            let (true, Some(path)) = (word(t, k).as_deref() == Some("USING"), name(t, k + 1)) else {
                return Ok(Some((j, None)));
            };
            j = k + 2;
            Some(Cycle { by, mark, to, default, path })
        }
        _ => None,
    };
    if search.is_none() && cycle.is_none() {
        return Ok(Some((j, None)));
    }
    if !recursive {
        return Err(syntax("WITH query is not recursive".into()));
    }
    let body = &sql[t[open].2..t[close].1];
    let text = rewritten(&cte, listed, materialized, body, search, cycle)?;
    Ok(Some((j, Some((t[i].1, t[j - 1].2, text)))))
}

fn quoted(n: &str) -> String {
    format!("\"{}\"", n.replace('"', "\"\""))
}

fn syntax(words: String) -> Error {
    Error::coded("42601", words)
}

/// The WITH query `cte` written as 18.6's rewriter writes it, its clauses checked first.
fn rewritten(
    cte: &str,
    listed: Vec<String>,
    materialized: &str,
    body: &str,
    search: Option<Search>,
    cycle: Option<Cycle>,
) -> Result<String> {
    let parsed = super::image::parse_sql(body)?;
    let [sqlparser::ast::Statement::Query(q)] = parsed.as_slice() else {
        return Err(Error::new(format!("the WITH query {cte} is not read")));
    };
    // A query that never reads itself is no recursion, whatever its WITH says.
    let reads_itself = sqlparser::ast::visit_relations(q.as_ref(), |r| match r.0.as_slice() {
        [n] if n.as_ident().is_some_and(|i| crate::catalog::ident(i) == cte) => {
            std::ops::ControlFlow::Break(())
        }
        _ => std::ops::ControlFlow::Continue(()),
    })
    .is_break();
    if !reads_itself {
        return Err(syntax("WITH query is not recursive".into()));
    }
    let SetExpr::SetOperation {
        op: SetOperator::Union,
        set_quantifier,
        left,
        right,
    } = q.body.as_ref()
    else {
        return Err(Error::coded(
            "42P19",
            format!(
                "recursive query \"{cte}\" does not have the form non-recursive-term UNION [ALL] \
                 recursive-term"
            ),
        ));
    };
    if q.order_by.is_some() {
        return Err(Error::coded(
            "0A000",
            "ORDER BY in a recursive query is not implemented",
        ));
    }
    // The first term a SELECT, or a VALUES list, which 18.6's analysis reads as one.
    let first = match left.as_ref() {
        SetExpr::Select(s) => Some(s),
        SetExpr::Values(_) => None,
        _ => {
            return Err(Error::coded(
                "0A000",
                "with a SEARCH or CYCLE clause, the left side of the UNION must be a SELECT",
            ))
        }
    };
    let SetExpr::Select(second) = right.as_ref() else {
        return Err(syntax(
            "with a SEARCH or CYCLE clause, the right side of the UNION must be a SELECT".into(),
        ));
    };
    // The WITH query's columns: those its name lists, else its first term's names.
    let unlisted = || Error::new(format!("the WITH query {cte}'s columns are not read: list them"));
    let cols: Vec<String> = match (listed.is_empty(), first, left.as_ref()) {
        (false, _, _) => listed,
        (true, Some(first), _) => first
            .projection
            .iter()
            .map(|p| match p {
                SelectItem::ExprWithAlias { alias, .. } => Some(crate::catalog::ident(alias)),
                SelectItem::UnnamedExpr(Expr::Identifier(i)) => Some(crate::catalog::ident(i)),
                SelectItem::UnnamedExpr(Expr::CompoundIdentifier(p)) => {
                    p.last().map(crate::catalog::ident)
                }
                SelectItem::UnnamedExpr(_) => Some("?column?".to_string()),
                _ => None,
            })
            .collect::<Option<_>>()
            .ok_or_else(unlisted)?,
        (true, None, SetExpr::Values(v)) => {
            let width = v.rows.first().map_or(0, |r| r.content.len());
            (1..=width).map(|k| format!("column{k}")).collect()
        }
        _ => return Err(unlisted()),
    };
    let checked = |kind: &str, by: &[String]| -> Result<()> {
        let mut seen: Vec<&String> = Vec::new();
        for c in by {
            if !cols.contains(c) {
                return Err(syntax(format!("{kind} column \"{c}\" not in WITH query column list")));
            }
            if seen.contains(&c) {
                return Err(Error::coded(
                    "42701",
                    format!("{kind} column \"{c}\" specified more than once"),
                ));
            }
            seen.push(c);
        }
        Ok(())
    };
    // A column added under a name the query's own bear is met as 18.6 meets it: its reference made
    // ambiguous where the query is written out.
    if let Some(s) = &search {
        checked("search", &s.by)?;
    }
    if let Some(c) = &cycle {
        checked("cycle", &c.by)?;
        if c.mark == c.path {
            return Err(syntax(
                "cycle mark column name and cycle path column name are the same".into(),
            ));
        }
    }
    if let (Some(s), Some(c)) = (&search, &cycle) {
        for (what, n) in [("cycle mark", &c.mark), ("cycle path", &c.path)] {
            if s.set == *n {
                return Err(syntax(format!(
                    "search sequence column name and {what} column name are the same"
                )));
            }
        }
    }
    let row = |by: &[String]| {
        format!("ROW({})", by.iter().map(|c| quoted(c)).collect::<Vec<_>>().join(", "))
    };
    let mut added: Vec<String> = Vec::new();
    let (mut firsts, mut seconds): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    if let Some(s) = &search {
        let set = quoted(&s.set);
        added.push(s.set.clone());
        match s.breadth {
            true => {
                let by = s.by.iter().map(|c| quoted(c)).collect::<Vec<_>>().join(", ");
                firsts.push(format!("ROW(0::bigint, {by})"));
                seconds.push(format!("ROW(({set}).f1 + 1, {by})"));
            }
            false => {
                firsts.push(format!("ARRAY[{}]", row(&s.by)));
                seconds.push(format!("{set} || ARRAY[{}]", row(&s.by)));
            }
        }
    }
    let mut stop = String::new();
    if let Some(c) = &cycle {
        let (path, r) = (quoted(&c.path), row(&c.by));
        added.push(c.mark.clone());
        added.push(c.path.clone());
        firsts.push(c.default.clone());
        firsts.push(format!("ARRAY[{r}]"));
        seconds.push(format!(
            "CASE WHEN {r} = ANY ({path}) THEN {} ELSE {} END",
            c.to, c.default
        ));
        seconds.push(format!("{path} || ARRAY[{r}]"));
        stop = format!(" WHERE {} <> {}", quoted(&c.mark), c.to);
    }
    // The recursive term reads the columns added beside its own, from its reference to the query.
    let mut second = (**second).clone();
    let reference = second
        .from
        .iter()
        .flat_map(|f| std::iter::once(&f.relation).chain(f.joins.iter().map(|j| &j.relation)))
        .find_map(|r| match r {
            TableFactor::Table { name, alias, .. } if name.0.len() == 1 => {
                let n = name.0[0].as_ident()?;
                (crate::catalog::ident(n) == cte).then(|| match alias {
                    Some(a) => a.name.clone(),
                    None => n.clone(),
                })
            }
            _ => None,
        })
        .ok_or_else(|| Error::new(format!("the recursive term of {cte} does not read it in its FROM")))?;
    for a in &added {
        second.projection.push(SelectItem::UnnamedExpr(Expr::CompoundIdentifier(vec![
            reference.clone(),
            Ident::with_quote('"', a.clone()),
        ])));
    }
    let list = cols.iter().map(|c| quoted(c)).collect::<Vec<_>>().join(", ");
    let more = added.iter().map(|c| quoted(c)).collect::<Vec<_>>().join(", ");
    let union = match set_quantifier {
        SetQuantifier::All => "UNION ALL",
        _ => "UNION",
    };
    Ok(format!(
        "{} ({list}, {more}) AS {materialized}(SELECT {list}, {} FROM ({left}) AS \"*TLOCRN*\" \
         ({list}) {union} SELECT {list}, {} FROM ({second}) AS \"*TROCRN*\" ({list}, {more}){stop})",
        quoted(cte),
        firsts.join(", "),
        seconds.join(", "),
    ))
}
