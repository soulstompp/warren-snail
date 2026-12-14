//! A table a question makes, CREATE TABLE … AS and SELECT … INTO, made as 18.6's CreateTableAsStmt
//! makes it: the table declared with the question's columns, as its parse analysis types them, then
//! filled with its rows, one statement. A materialized view is made the same way, its question kept
//! beside the table that holds its rows, and REFRESH MATERIALIZED VIEW makes them again.

use std::cell::Cell;

use sqlparser::ast::{SetExpr, Statement as Sql};
use sqlparser::tokenizer::Token;

use super::{Done, Snail};
use crate::{Error, Result};

thread_local! {
    /// Whether the statement now run is a materialized view's own making, which writes its rows
    /// and declares its definition as a statement of the file's DDL.
    static MAKING: Cell<bool> = const { Cell::new(false) };
}

/// Whether the statement now run is a materialized view's own making: a write to its rows, or its
/// definition declared.
pub(super) fn making() -> bool {
    MAKING.with(|m| m.get())
}

/// A statement run as a materialized view's own making.
fn as_making<T>(run: impl FnOnce() -> T) -> T {
    let was = MAKING.with(|m| m.replace(true));
    let out = run();
    MAKING.with(|m| m.set(was));
    out
}

/// A table a question makes: its name as written, the names its column list gives the first of the
/// question's columns, the question, whether its rows are written (WITH DATA), and how it is made;
/// a materialized view's statement as written, which the file's DDL keeps.
pub(super) struct Made {
    name: String,
    names: Vec<String>,
    query: String,
    data: bool,
    if_not_exists: bool,
    unlogged: bool,
    materialized: Option<String>,
}

/// The statement as a table its question makes, where it is CREATE [UNLOGGED] TABLE [IF NOT EXISTS]
/// … [(names)] AS … [WITH [NO] DATA], CREATE MATERIALIZED VIEW, or a SELECT whose own INTO names a
/// table that is not TEMP. None for a materialized view's own making.
pub(super) fn read(sql: &str) -> Result<Option<Made>> {
    if making() {
        return Ok(None);
    }
    let head: String = sql.trim_start().chars().take(6).collect::<String>().to_ascii_lowercase();
    let lower = sql.to_ascii_lowercase();
    let maybe = match head.as_str() {
        "create" => true,
        "select" => lower.contains("into"),
        _ => head.starts_with("with") && lower.contains("into"),
    };
    if !maybe {
        return Ok(None);
    }
    let tokens: Vec<(Token, usize, usize)> = super::statement::spans(sql)?
        .into_iter()
        .filter(|(t, _, _)| !matches!(t, Token::Whitespace(_)))
        .collect();
    let word = |i: usize, k: &str| {
        matches!(tokens.get(i), Some((Token::Word(w), _, _)) if w.quote_style.is_none()
            && w.value.eq_ignore_ascii_case(k))
    };
    if word(0, "select") || word(0, "with") {
        return selected_into(sql);
    }
    if !word(0, "create") {
        return Ok(None);
    }
    if word(1, "materialized") && word(2, "view") {
        let dialect = sqlparser::dialect::PostgreSqlDialect {};
        let all = sqlparser::tokenizer::Tokenizer::new(&dialect, sql).tokenize()?;
        let Some(m) = crate::ddl::materialized_view(&all) else {
            return Ok(None);
        };
        let m = m?;
        return Ok(Some(Made {
            name: m.name,
            names: m.columns,
            query: m.query,
            data: m.data,
            if_not_exists: m.if_not_exists,
            unlogged: false,
            materialized: Some(sql.trim().trim_end_matches(';').trim_end().to_string()),
        }));
    }
    let mut i = 1;
    let unlogged = word(i, "unlogged");
    if unlogged {
        i += 1;
    }
    if !word(i, "table") {
        return Ok(None);
    }
    i += 1;
    let if_not_exists = word(i, "if") && word(i + 1, "not") && word(i + 2, "exists");
    if if_not_exists {
        i += 3;
    }
    // Its name, of one part or two.
    let start = match tokens.get(i) {
        Some((Token::Word(_), a, _)) => *a,
        _ => return Ok(None),
    };
    let mut end = tokens[i].2;
    i += 1;
    while matches!(tokens.get(i), Some((Token::Period, _, _)))
        && matches!(tokens.get(i + 1), Some((Token::Word(_), _, _)))
    {
        end = tokens[i + 1].2;
        i += 2;
    }
    let name = sql[start..end].to_string();
    // Its column list: names alone.
    let mut names = Vec::new();
    if matches!(tokens.get(i), Some((Token::LParen, _, _))) {
        i += 1;
        loop {
            match tokens.get(i) {
                Some((Token::Word(w), _, _)) => names.push(match w.quote_style {
                    Some(_) => w.value.clone(),
                    None => w.value.to_lowercase(),
                }),
                _ => return Ok(None),
            }
            i += 1;
            match tokens.get(i) {
                Some((Token::Comma, _, _)) => i += 1,
                Some((Token::RParen, _, _)) => {
                    i += 1;
                    break;
                }
                _ => return Ok(None),
            }
        }
    }
    if !word(i, "as") {
        return Ok(None);
    }
    let from = match tokens.get(i + 1) {
        Some((_, a, _)) => *a,
        None => return Ok(None),
    };
    // WITH [NO] DATA after the question, a semicolon after it.
    let mut last = tokens.len();
    while last > 0 && matches!(tokens[last - 1].0, Token::SemiColon) {
        last -= 1;
    }
    let (data, upto) = if last >= 3 && word(last - 3, "with") && word(last - 2, "no") && word(last - 1, "data") {
        (false, tokens[last - 3].1)
    } else if last >= 2 && word(last - 2, "with") && word(last - 1, "data") {
        (true, tokens[last - 2].1)
    } else {
        (true, tokens.get(last.saturating_sub(1)).map_or(sql.len(), |t| t.2))
    };
    if upto <= from {
        return Ok(None);
    }
    Ok(Some(Made {
        name,
        names,
        query: sql[from..upto].trim().to_string(),
        data,
        if_not_exists,
        unlogged,
        materialized: None,
    }))
}

/// A SELECT whose own INTO names a table: the question without it, and that table, plain or
/// UNLOGGED. One INTO TEMP is left to the question's reading.
fn selected_into(sql: &str) -> Result<Option<Made>> {
    // Read by sqlparser alone: the reader's own reading refuses an INTO.
    let Ok(mut parsed) = sqlparser::parser::Parser::new(&crate::grammar::POSTGRES)
        .try_with_sql(sql)
        .and_then(|mut p| p.parse_statements())
    else {
        return Ok(None);
    };
    let [Sql::Query(q)] = parsed.as_mut_slice() else {
        return Ok(None);
    };
    let SetExpr::Select(s) = q.body.as_mut() else {
        return Ok(None);
    };
    let Some(into) = s.into.take() else {
        return Ok(None);
    };
    let [name] = into.targets.as_slice() else {
        return Ok(None);
    };
    if into.temporary {
        return Ok(None);
    }
    Ok(Some(Made {
        name: name.to_string(),
        names: Vec::new(),
        query: q.to_string(),
        data: true,
        if_not_exists: false,
        unlogged: into.unlogged,
        materialized: None,
    }))
}

/// REFRESH MATERIALIZED VIEW as its grammar reads it; none for any other statement, or for a
/// materialized view's own making, which declares it to the file's DDL.
pub(super) fn refresh_read(sql: &str) -> Result<Option<crate::ddl::Refreshed>> {
    if making() || !sql.trim_start().get(..7).is_some_and(|w| w.eq_ignore_ascii_case("refresh")) {
        return Ok(None);
    }
    let tokens =
        sqlparser::tokenizer::Tokenizer::new(&sqlparser::dialect::PostgreSqlDialect {}, sql)
            .tokenize()?;
    crate::ddl::refresh(&tokens).transpose()
}

/// A relation's name of one part or two, each part quoted.
fn quoted(name: &str) -> String {
    name.split('.')
        .map(|p| format!("\"{}\"", p.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(".")
}

/// Refused as 18.6 refuses a statement that reads a materialized view whose rows are not made,
/// through the views it reads: a level whose WHERE is written FALSE or NULL reads none of its FROM.
pub(super) fn unpopulated_read(catalog: &crate::catalog::Catalog, sql: &str) -> Result<()> {
    if catalog.materialized.iter().all(|m| m.populated) {
        return Ok(());
    }
    let (mut texts, mut seen) = (vec![sql.to_string()], Vec::new());
    while let Some(text) = texts.pop() {
        for name in read_names(&text) {
            let Some(key) = catalog.relation_key(&name) else {
                continue;
            };
            if seen.contains(&key) {
                continue;
            }
            seen.push(key.clone());
            if let Some(v) = catalog.view_keyed(&key) {
                texts.push(crate::ddl::only_read(&v.query).0);
            } else if catalog.materialized(&key).is_some_and(|m| !m.populated) {
                return Err(Error::coded(
                    "55000",
                    format!(
                        "materialized view \"{}\" has not been populated\nHINT:  Use the REFRESH \
                         MATERIALIZED VIEW command.",
                        crate::path::parts(&key).1
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// The relations a statement's FROM items name at every level, each as written, but a WITH query's
/// and those of a level whose WHERE is written FALSE or NULL, which 18.6's planner reads none of.
fn read_names(sql: &str) -> Vec<String> {
    use sqlparser::ast::{Expr, Query, TableFactor, Visit, Visitor};
    use std::ops::ControlFlow;
    #[derive(Default)]
    struct Named {
        with: Vec<String>,
        names: Vec<String>,
        shut: Vec<String>,
    }
    impl Visitor for Named {
        type Break = ();
        fn pre_visit_query(&mut self, q: &Query) -> ControlFlow<()> {
            for c in q.with.iter().flat_map(|w| &w.cte_tables) {
                self.with.push(crate::deparse::analyze::folded(&c.alias.name));
            }
            if let SetExpr::Select(s) = q.body.as_ref() {
                let shut = s.selection.as_ref().is_some_and(|e| {
                    super::pipeline::written_truth(e) == Some(false)
                        || matches!(e, Expr::Value(v) if v.value == sqlparser::ast::Value::Null)
                });
                if shut {
                    for t in &s.from {
                        let joined = t.joins.iter().map(|j| &j.relation);
                        for f in std::iter::once(&t.relation).chain(joined) {
                            if let TableFactor::Table { name, args: None, .. } = f {
                                self.shut.push(crate::catalog::object_name(name));
                            }
                        }
                    }
                }
            }
            ControlFlow::Continue(())
        }
        fn pre_visit_table_factor(&mut self, t: &TableFactor) -> ControlFlow<()> {
            if let TableFactor::Table { name, args: None, .. } = t {
                self.names.push(crate::catalog::object_name(name));
            }
            ControlFlow::Continue(())
        }
    }
    let bound = crate::grammar::bound(sql);
    let Ok(parsed) = super::image::parse_sql(bound.as_deref().unwrap_or(sql)) else {
        return Vec::new();
    };
    let mut v = Named::default();
    for st in &parsed {
        let _ = st.visit(&mut v);
    }
    for s in &v.shut {
        if let Some(i) = v.names.iter().position(|n| n == s) {
            v.names.remove(i);
        }
    }
    v.names.retain(|n| !v.with.contains(n));
    v.names
}

impl Snail {
    /// A table its question makes: declared with the question's columns, each named and typed as
    /// 18.6's parse analysis gives it, the column list's names first; then, WITH DATA, filled with
    /// the question's rows; one statement, a transaction of its own outside one. Under IF NOT
    /// EXISTS a table of the name is left as it is, and said so. A materialized view is declared as
    /// written, the file's DDL typing its columns as it reads it.
    pub(super) fn made(&mut self, made: Made, params: &[Option<String>]) -> Result<Done> {
        if made.materialized.is_some() && !params.is_empty() {
            return Err(Error::coded(
                "0A000",
                "materialized views may not be defined using bound parameters",
            ));
        }
        let query = match params.is_empty() {
            true => made.query.clone(),
            false => super::statement::with_params(&made.query, params)?,
        };
        let ddl = match &made.materialized {
            Some(text) => text.clone(),
            None => self.declared_columns(&made, &query)?,
        };
        let name = match made.materialized {
            Some(_) => quoted(&made.name),
            None => made.name.clone(),
        };
        let materialized = made.materialized.is_some();
        self.on_its_own(|s| s.filled(&ddl, &name, &query, made.data, materialized))
    }

    /// CREATE TABLE of the question's columns, as `made` declares them.
    fn declared_columns(&self, made: &Made, query: &str) -> Result<String> {
        let mut columns = self.question_columns(query)?;
        if made.names.len() > columns.len() {
            return Err(Error::coded("42601", "too many column names were specified"));
        }
        for (c, n) in columns.iter_mut().zip(&made.names) {
            c.0 = n.clone();
        }
        for (k, (n, _)) in columns.iter().enumerate() {
            if columns[..k].iter().any(|(m, _)| m == n) {
                return Err(Error::coded(
                    "42701",
                    format!("column \"{n}\" specified more than once"),
                ));
            }
        }
        Ok(format!(
            "CREATE {}TABLE {}{} ({})",
            if made.unlogged { "UNLOGGED " } else { "" },
            if made.if_not_exists { "IF NOT EXISTS " } else { "" },
            made.name,
            columns
                .iter()
                .map(|(n, t)| format!("\"{}\" {t}", n.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }

    /// What `run` does, in a transaction of its own outside one: committed where it succeeds,
    /// rolled back where it fails.
    fn on_its_own(&mut self, run: impl FnOnce(&mut Self) -> Result<Done>) -> Result<Done> {
        let alone = self.begun.is_none();
        if alone {
            self.execute("BEGIN")?;
        }
        let made_now = run(self);
        match (made_now, alone) {
            (Ok(done), true) => {
                let ended = self.execute("COMMIT")?;
                Ok(Done {
                    generation: ended.generation,
                    pages_read: done.pages_read + ended.pages_read,
                    pages_written: done.pages_written + ended.pages_written,
                    pages_reused: done.pages_reused + ended.pages_reused,
                    blocks_pruned: done.blocks_pruned + ended.blocks_pruned,
                    ..done
                })
            }
            (Ok(done), false) => Ok(done),
            (Err(e), true) => {
                self.execute("ROLLBACK")?;
                Err(e)
            }
            (Err(e), false) => Err(e),
        }
    }

    /// The table declared, then filled with the question's rows where `data`: what it did, as
    /// 18.6's command tag says it, SELECT and the rows written; a materialized view made with no
    /// rows by its own tag.
    fn filled(
        &mut self,
        ddl: &str,
        name: &str,
        query: &str,
        data: bool,
        materialized: bool,
    ) -> Result<Done> {
        let run = |s: &mut Self, sql: &str| match materialized {
            true => as_making(|| s.execute(sql)),
            false => s.execute(sql),
        };
        let declared = run(self, ddl)?;
        let skipped = declared.notices.iter().any(|n| n.ends_with("already exists, skipping"));
        let written = match data && !skipped {
            true => Some(run(self, &format!("INSERT INTO {name} {query}"))?),
            false => None,
        };
        let mut done = Done {
            statement: match (materialized, &written) {
                (true, None) => "CREATE MATERIALIZED VIEW",
                _ => "SELECT",
            },
            rows: written.as_ref().map_or(0, |w| w.rows),
            generation: declared.generation,
            pages_read: declared.pages_read,
            pages_written: declared.pages_written,
            rewritten: declared.rewritten,
            blocks_pruned: declared.blocks_pruned,
            orders: declared.orders,
            pages_reused: declared.pages_reused,
            notices: declared.notices,
            ..Default::default()
        };
        if let Some(w) = written {
            done.generation = w.generation;
            done.pages_read += w.pages_read;
            done.pages_written += w.pages_written;
            done.rewritten += w.rewritten;
            done.blocks_pruned += w.blocks_pruned;
            done.orders += w.orders;
            done.pages_reused += w.pages_reused;
            done.notices.extend(w.notices);
        }
        Ok(done)
    }

    /// REFRESH MATERIALIZED VIEW: the view's rows made again from its question, or let go WITH NO
    /// DATA, one statement, a transaction of its own outside one; refused as 18.6 refuses it. Its
    /// rows are made under EXCLUSIVE, which holds off every writer and no reader; whether
    /// they are made is declared in the file's DDL where it changes.
    pub(super) fn refreshed(&mut self, r: crate::ddl::Refreshed) -> Result<Done> {
        let Some(key) = self.catalog.relation_key(&r.name) else {
            return Err(Error::coded("42P01", format!("relation \"{}\" does not exist", r.name)));
        };
        let own = crate::path::parts(&key).1.to_string();
        let Some(m) = self.catalog.materialized(&key).cloned() else {
            return Err(Error::coded("0A000", format!("\"{own}\" is not a materialized view")));
        };
        if r.concurrently && !m.populated {
            return Err(Error::coded(
                "0A000",
                "CONCURRENTLY cannot be used when the materialized view is not populated",
            ));
        }
        if r.concurrently && !r.data {
            return Err(Error::coded(
                "42601",
                "CONCURRENTLY and WITH NO DATA options cannot be used together",
            ));
        }
        let full = crate::oids::full(&key);
        let name = quoted(&full);
        if r.concurrently && !self.uniquely_keyed(&key) {
            return Err(Error::coded(
                "55000",
                format!(
                    "cannot refresh materialized view \"{full}\" concurrently\nHINT:  Create a \
                     unique index with no WHERE clause on one or more columns of the materialized \
                     view."
                ),
            ));
        }
        let place = self.catalog.tables.iter().position(|t| t.name == key);
        self.on_its_own(|s| {
            if let Some(place) = place {
                s.lock_table(place, super::tablelock::Mode::Exclusive, false)?;
            }
            if r.concurrently {
                s.duplicate_rows(&key, &m.view.query)?;
            }
            if m.populated {
                as_making(|| s.execute(&format!("DELETE FROM {name}")))?;
            }
            if r.data {
                let fill = format!("INSERT INTO {name} {}", m.view.query);
                let filled = as_making(|| s.execute(&fill));
                match (filled, r.concurrently) {
                    (Err(e), false) if e.sqlstate() == Some("23505") => {
                        return Err(index_rebuilt(e))
                    }
                    (filled, _) => filled?,
                };
            }
            if m.populated != r.data {
                let declared = format!(
                    "REFRESH MATERIALIZED VIEW {name}{}",
                    if r.data { "" } else { " WITH NO DATA" }
                );
                as_making(|| s.execute(&declared))?;
            }
            Ok(Done {
                statement: "REFRESH MATERIALIZED VIEW",
                generation: s.root.generation,
                ..Default::default()
            })
        })
    }

    /// Whether a materialized view's table holds an index REFRESH … CONCURRENTLY can match its
    /// rows by: unique, checked at once, of no predicate, its keys plain columns.
    fn uniquely_keyed(&self, key: &str) -> bool {
        self.catalog.table(key).is_some_and(|t| {
            t.orders.iter().any(|o| {
                o.unique
                    && o.predicate.is_none()
                    && o.levels.iter().all(|l| matches!(l, crate::catalog::Level::Column(_)))
                    && !o.constraint.as_ref().is_some_and(|k| k.deferrable)
            })
        })
    }

    /// Refused as 18.6 refuses REFRESH … CONCURRENTLY where the question's rows hold one twice,
    /// every column of it given: the first such row, as its text.
    fn duplicate_rows(&mut self, key: &str, query: &str) -> Result<()> {
        let Some(t) = self.catalog.table(key) else {
            return Ok(());
        };
        let columns: Vec<String> = t
            .own_columns()
            .iter()
            .enumerate()
            .map(|(i, _)| format!("c{i}"))
            .collect();
        let list = columns.join(", ");
        let given = columns
            .iter()
            .map(|c| format!("{c} IS NOT NULL"))
            .collect::<Vec<_>>()
            .join(" AND ");
        let sql = format!(
            "SELECT ROW({list})::text FROM ({query}) AS n ({list}) WHERE {given} GROUP BY {list} \
             HAVING count(*) > 1 LIMIT 1"
        );
        let Some(batch) = self.execute(&sql)?.answer.filter(|b| b.num_rows() > 0) else {
            return Ok(());
        };
        let row = arrow::util::display::array_value_to_string(batch.column(0), 0)?;
        let own = crate::path::parts(key).1;
        Err(Error::coded(
            "21000",
            format!(
                "new data for materialized view \"{own}\" contains duplicate rows without any null \
                 columns\nDETAIL:  Row: {row}"
            ),
        ))
    }

    /// A question's columns, each its name and its type as 18.6's parse analysis gives them, a
    /// type's modifier among it.
    fn question_columns(&self, query: &str) -> Result<Vec<(String, String)>> {
        // A statement of a session across snails reads the session's catalog of them all.
        let catalog = self.lent.as_ref().map_or(&self.catalog, |l| &l.catalog);
        let _named = crate::oids::named(catalog.oids.clone());
        let cat = crate::deparse::cat::Cat::of(catalog);
        let bound = crate::grammar::bound(query);
        let parsed = super::image::parse_sql(bound.as_deref().unwrap_or(query))?;
        let [Sql::Query(q)] = parsed.as_slice() else {
            return Err(Error::new(format!("{query} is no question")));
        };
        let q = crate::grammar::query(q);
        let read = crate::deparse::query::analyze(&cat, &q, None, true)?;
        Ok(read
            .columns()
            .into_iter()
            .map(|(n, t, m)| (n, crate::deparse::print::format_type(&cat, t, m)))
            .collect())
    }
}

/// A unique index's refusal of a plain REFRESH's rows in 18.6's words, which builds the index again
/// over them: *could not create unique index*, its key *is duplicated*.
fn index_rebuilt(e: Error) -> Error {
    let Some(rest) = e.0.strip_prefix("duplicate key value violates unique constraint \"") else {
        return e;
    };
    let Some((name, key)) = rest.split_once("\"\nDETAIL:  ") else {
        return e;
    };
    let key = key.strip_suffix(" already exists.").unwrap_or(key);
    Error::coded(
        "23505",
        format!("could not create unique index \"{name}\"\nDETAIL:  {key} is duplicated."),
    )
}
