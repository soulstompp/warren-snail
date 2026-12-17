//! The session's TEMP objects: `pg_temp`'s snail, a file of the session's own that its first CREATE
//! TEMP makes and unlinks as it makes it, so that nothing of it outlives the session. Its schema is
//! `pg_temp_N`, N taken from a queue the process keeps as PostgreSQL keeps its backends' slots: the
//! front of the queue taken, a session's own put at its back as the session ends. Its pages are held
//! up to `temp_buffers`' 8 MB and read from the file past them, and its OIDs are shown from the top
//! of the space down, apart from every snail's range.

// Without `standalone` no TEMP file is made, and what makes one stands unused.
#![cfg_attr(not(feature = "standalone"), allow(dead_code))]

use sqlparser::tokenizer::Token;

use crate::{Error, Result};

/// The numbers the queue begins with, as PostgreSQL's `max_connections` gives its slots.
const SLOTS: u32 = 100;

/// The pages a session's TEMP file holds between its rounds, as PostgreSQL's `temp_buffers`.
#[cfg(feature = "standalone")]
const HELD_BYTES: usize = 8 * 1024 * 1024;

/// The pages a TEMP file's span holds, so that the whole of it lies in the one file it unlinked.
#[cfg(feature = "standalone")]
const SPAN: u64 = 1 << 40;

/// The numbers no session of the process holds, the next first, and the next past them all.
static QUEUE: std::sync::Mutex<Option<(std::collections::VecDeque<u32>, u32)>> =
    std::sync::Mutex::new(None);

fn taken() -> u32 {
    let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let (free, past) = q.get_or_insert_with(|| ((0..SLOTS).collect(), SLOTS));
    match free.pop_front() {
        Some(n) => n,
        None => {
            *past += 1;
            *past - 1
        }
    }
}

fn given_back(n: u32) {
    let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((free, _)) = q.as_mut() {
        free.push_back(n);
    }
}

/// What a TEMP table does as its transaction commits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OnCommit {
    DeleteRows,
    Drop,
}

/// The session's TEMP schema: its number, given back to the queue as the session ends, what each
/// TEMP table's ON COMMIT does, by the table's key, and the pages its file took as it was made,
/// until the statement that made it counts them.
pub(super) struct Temp {
    number: u32,
    pub(super) schema: String,
    pub(super) on_commit: std::collections::BTreeMap<String, OnCommit>,
    pub(super) made_pages: u64,
}

impl Drop for Temp {
    fn drop(&mut self) {
        given_back(self.number);
    }
}

/// The session's TEMP snail made: its schema, the snail opened to write, holding up to 8 MB of its
/// pages, and the same file opened again to read, which stands in a session's place among its
/// snails while it runs a statement across them; the file unlinked once both are open. Its OIDs
/// come from PostgreSQL `release`, as the session's own snails' do.
#[cfg(feature = "standalone")]
pub(super) fn made(release: u8) -> Result<(Temp, super::Snail, super::Snail)> {
    static MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let number = taken();
    let mut temp = Temp {
        number,
        schema: format!("pg_temp_{number}"),
        on_commit: Default::default(),
        made_pages: 0,
    };
    let path = std::env::temp_dir().join(format!(
        "warren-snail-temp-{}-{number}-{}",
        std::process::id(),
        MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let opened = (|| -> Result<(super::Snail, super::Snail, u64)> {
        let _temp = crate::path::temp_held(Some(&temp.schema));
        let catalog = crate::catalog::Catalog::parse(&format!("CREATE SCHEMA {}", temp.schema))?;
        let made = crate::write::write_empty(&path, &catalog, SPAN, release)?;
        let snail = super::Snail::open_writing_holding(&path, HELD_BYTES)?;
        let stand_in = super::Snail::open_holding(&path, 0)?;
        Ok((snail, stand_in, made))
    })();
    let _ = std::fs::remove_file(&path);
    let (snail, stand_in, made) = opened?;
    temp.made_pages = made;
    Ok((temp, snail, stand_in))
}

/// Built without `standalone`, as inside PostgreSQL, a session makes no TEMP file: a TEMP table is
/// the server's own.
#[cfg(not(feature = "standalone"))]
pub(super) fn made(_release: u8) -> Result<(Temp, super::Snail, super::Snail)> {
    Err(Error::new(
        "a snail built without `standalone` makes no TEMP file: inside PostgreSQL a TEMP table is \
         the server's own",
    ))
}

/// A statement's words, white space left out, each with where it lies in the text.
fn words(sql: &str) -> Vec<(Token, usize, usize)> {
    super::statement::spans(sql)
        .unwrap_or_default()
        .into_iter()
        .filter(|(t, _, _)| !matches!(t, Token::Whitespace(_) | Token::EOF))
        .collect()
}

fn is(w: &[(Token, usize, usize)], i: usize, k: &str) -> bool {
    matches!(w.get(i), Some((Token::Word(x), _, _)) if x.quote_style.is_none()
        && x.value.eq_ignore_ascii_case(k))
}

/// A name's part as PostgreSQL folds it.
fn folded(t: &Token) -> Option<String> {
    match t {
        Token::Word(x) => Some(match x.quote_style {
            Some(_) => x.value.clone(),
            None => x.value.to_lowercase(),
        }),
        _ => None,
    }
}

/// Whether a statement makes a TEMP object: CREATE [GLOBAL | LOCAL] TEMP or TEMPORARY, a relation
/// made in `pg_temp` by its name, one made with no schema under a search path that names `pg_temp`
/// first, or SELECT … INTO TEMP.
pub(super) fn makes(sql: &str) -> bool {
    // A statement making one names TEMP, TEMPORARY or pg_temp, or runs under a path naming it.
    let bytes = sql.as_bytes();
    let word = |k: usize| bytes.get(k).is_some_and(|b| b.is_ascii_alphanumeric());
    let named = (0..bytes.len().saturating_sub(3)).any(|k| {
        bytes[k..k + 4].eq_ignore_ascii_case(b"temp")
            && (k == 0 || !word(k - 1))
            && (!word(k + 4)
                || bytes
                    .get(k + 4..k + 9)
                    .is_some_and(|r| r.eq_ignore_ascii_case(b"orary")))
    });
    if !named && !crate::path::value().is_some_and(|v| v.contains("pg_temp")) {
        return false;
    }
    let w = words(sql);
    if is(&w, 0, "select") || is(&w, 0, "with") {
        let lower = sql.to_ascii_lowercase();
        // current_schema() under a path naming pg_temp first, which makes the schema to answer.
        if lower.contains("current_schema") && pg_temp_first() {
            return true;
        }
        return lower.contains("into") && lower.contains("temp") && selected_into(sql).is_some();
    }
    if !is(&w, 0, "create") {
        return false;
    }
    let mut i = 1;
    if is(&w, i, "or") && is(&w, i + 1, "replace") {
        i += 2;
    }
    if is(&w, i, "global") || is(&w, i, "local") {
        i += 1;
    }
    if is(&w, i, "temp") || is(&w, i, "temporary") {
        return true;
    }
    if is(&w, i, "unlogged") || is(&w, i, "recursive") {
        i += 1;
    }
    if !["table", "view", "sequence"].iter().any(|k| is(&w, i, k)) {
        return false;
    }
    i += 1;
    if is(&w, i, "if") {
        i += 3;
    }
    match (w.get(i).and_then(|t| folded(&t.0)), w.get(i + 1)) {
        (Some(s), Some((Token::Period, _, _))) => s == "pg_temp",
        (Some(_), _) => pg_temp_first(),
        _ => false,
    }
}

/// Whether the session's search path names `pg_temp` before any other schema.
fn pg_temp_first() -> bool {
    crate::path::value()
        .and_then(|v| crate::path::listed(&v))
        .and_then(|l| l.into_iter().find(|n| n != "$user"))
        .is_some_and(|n| n == "pg_temp")
}

/// A CREATE of a TEMP relation as the session's TEMP snail makes it, and what its ON COMMIT does.
pub(super) struct Declared {
    /// The statement without TEMP, its relation named in the TEMP schema, its ON COMMIT left out.
    pub(super) text: String,
    /// The key of the relation it makes, in the TEMP schema.
    pub(super) key: String,
    pub(super) on_commit: Option<OnCommit>,
    /// What PostgreSQL warns of as it reads it.
    pub(super) notices: Vec<String>,
}

/// A CREATE [OR REPLACE] [GLOBAL | LOCAL] TEMP TABLE, VIEW or SEQUENCE as the TEMP snail of schema
/// `schema` makes it: TEMP and GLOBAL or LOCAL left out, its relation named in `schema`, its ON
/// COMMIT read and left out. A name in another schema is refused as PostgreSQL refuses it; none
/// where the statement is no such CREATE.
pub(super) fn declared(sql: &str, schema: &str) -> Result<Option<Declared>> {
    let head: String = sql.trim_start().chars().take(6).collect();
    if !head.eq_ignore_ascii_case("create") {
        return Ok(None);
    }
    let w = words(sql);
    if !is(&w, 0, "create") {
        return Ok(None);
    }
    let mut cut: Vec<(usize, usize)> = Vec::new();
    let mut notices = Vec::new();
    let mut i = 1;
    if is(&w, i, "or") && is(&w, i + 1, "replace") {
        i += 2;
    }
    if is(&w, i, "global") || is(&w, i, "local") {
        if is(&w, i, "global") {
            notices.push("WARNING:  GLOBAL is deprecated in temporary table creation".to_string());
        }
        cut.push((w[i].1, w[i + 1].1));
        i += 1;
    }
    let temp = is(&w, i, "temp") || is(&w, i, "temporary");
    if temp {
        cut.push((w[i].1, w.get(i + 1).map_or(sql.len(), |t| t.1)));
        i += 1;
    }
    if is(&w, i, "recursive") {
        i += 1;
    }
    // A relation may be TEMP; any other object only made in pg_temp by its name.
    let Some(kind) = [
        "table", "view", "sequence", "function", "procedure", "type", "domain", "collation",
        "aggregate",
    ]
    .into_iter()
    .find(|k| is(&w, i, k)) else {
        return Ok(None);
    };
    let relation = matches!(kind, "table" | "view" | "sequence");
    if temp && !relation {
        return Ok(None);
    }
    i += 1;
    if kind != "view" && is(&w, i, "if") && is(&w, i + 1, "not") && is(&w, i + 2, "exists") {
        i += 3;
    }
    let Some(first) = w.get(i).and_then(|t| folded(&t.0)) else {
        return Ok(None);
    };
    let (named_schema, name, from, to) = match (w.get(i + 1), w.get(i + 2)) {
        (Some((Token::Period, _, _)), Some(t)) => match folded(&t.0) {
            Some(n) => (Some(first), n, w[i].1, t.2),
            None => return Ok(None),
        },
        _ => (None, first, w[i].1, w[i].2),
    };
    let in_temp = match named_schema.as_deref() {
        Some(s) => s == "pg_temp" || s == schema,
        None => relation && !temp && crate::path::creation("", |_| false).is_ok_and(|s| s == schema),
    };
    if !temp && !in_temp {
        return Ok(None);
    }
    if temp && named_schema.is_some() && !in_temp {
        return Err(Error::coded(
            "42P16",
            "cannot create temporary relation in non-temporary schema",
        ));
    }
    // ON COMMIT and its action, at the top level of what follows the name.
    let mut on_commit = None;
    let mut depth = 0i32;
    let mut k = i + 1;
    while k < w.len() {
        match &w[k].0 {
            Token::LParen => depth += 1,
            Token::RParen => depth -= 1,
            _ if depth == 0 && kind == "table" && is(&w, k, "on") && is(&w, k + 1, "commit") => {
                let (action, n) = if is(&w, k + 2, "preserve") && is(&w, k + 3, "rows") {
                    (None, 4)
                } else if is(&w, k + 2, "delete") && is(&w, k + 3, "rows") {
                    (Some(OnCommit::DeleteRows), 4)
                } else if is(&w, k + 2, "drop") {
                    (Some(OnCommit::Drop), 3)
                } else {
                    k += 1;
                    continue;
                };
                on_commit = action;
                cut.push((w[k].1, w.get(k + n).map_or(sql.len(), |t| t.1)));
                k += n;
                continue;
            }
            _ => {}
        }
        k += 1;
    }
    let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    let mut text = String::with_capacity(sql.len() + schema.len());
    let mut at = 0;
    let mut edits: Vec<(usize, usize, String)> =
        cut.into_iter().map(|(a, b)| (a, b, String::new())).collect();
    edits.push((from, to, format!("{}.{}", quote(schema), quote(&name))));
    edits.sort_by_key(|e| e.0);
    for (a, b, with) in edits {
        text.push_str(&sql[at..a]);
        text.push_str(&with);
        at = b;
    }
    text.push_str(&sql[at..]);
    Ok(Some(Declared {
        text,
        key: crate::path::key(schema, &name),
        on_commit,
        notices,
    }))
}

/// ON COMMIT on a table that is not TEMP, refused as PostgreSQL refuses it.
pub(super) fn on_commit_refused(sql: &str) -> Result<()> {
    let head: String = sql.trim_start().chars().take(6).collect();
    if !head.eq_ignore_ascii_case("create") || !sql.to_ascii_lowercase().contains("commit") {
        return Ok(());
    }
    let w = words(sql);
    if !is(&w, 0, "create") || !(1..w.len()).any(|k| is(&w, k, "table")) {
        return Ok(());
    }
    let mut depth = 0i32;
    for k in 0..w.len() {
        match &w[k].0 {
            Token::LParen => depth += 1,
            Token::RParen => depth -= 1,
            _ if depth == 0 && is(&w, k, "on") && is(&w, k + 1, "commit") => {
                return Err(Error::coded(
                    "42P16",
                    "ON COMMIT can only be used on temporary tables",
                ))
            }
            _ => {}
        }
    }
    Ok(())
}

/// A SELECT whose own INTO names a TEMP table, written as the CREATE TEMP TABLE … AS that makes it
/// as 18.6's CreateTableAsStmt does: the question without its INTO.
pub(super) fn selected_into(sql: &str) -> Option<String> {
    use sqlparser::ast::{SetExpr, Statement as Sql};
    let w = words(sql);
    if !(is(&w, 0, "select") || is(&w, 0, "with")) || !sql.to_ascii_lowercase().contains("temp") {
        return None;
    }
    // INTO LOCAL or GLOBAL TEMP, which sqlparser does not read, read as INTO TEMP.
    let scope = (0..w.len()).find(|&k| {
        is(&w, k, "into")
            && (is(&w, k + 1, "local") || is(&w, k + 1, "global"))
            && (is(&w, k + 2, "temp") || is(&w, k + 2, "temporary"))
    });
    let global = scope.is_some_and(|k| is(&w, k + 1, "global"));
    let written;
    let sql = match scope {
        Some(k) => {
            written = format!("{}{}", &sql[..w[k + 1].1], &sql[w[k + 2].1..]);
            written.as_str()
        }
        None => sql,
    };
    let mut parsed = sqlparser::parser::Parser::new(&crate::grammar::POSTGRES)
        .try_with_sql(sql)
        .and_then(|mut p| p.parse_statements())
        .ok()?;
    let [Sql::Query(q)] = parsed.as_mut_slice() else {
        return None;
    };
    let SetExpr::Select(s) = q.body.as_mut() else {
        return None;
    };
    let into = s.into.take()?;
    let [name] = into.targets.as_slice() else {
        return None;
    };
    let global = if global { "GLOBAL " } else { "" };
    into.temporary
        .then(|| format!("CREATE {global}TEMP TABLE {name} AS {q}"))
}

/// DISCARD's forms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Discard {
    All,
    Plans,
    Sequences,
    Temp,
}

impl Discard {
    pub(super) fn tag(self) -> &'static str {
        match self {
            Discard::All => "DISCARD ALL",
            Discard::Plans => "DISCARD PLANS",
            Discard::Sequences => "DISCARD SEQUENCES",
            Discard::Temp => "DISCARD TEMP",
        }
    }
}

/// DISCARD ALL, PLANS, SEQUENCES, TEMP or TEMPORARY, where the statement is one; a DISCARD of any
/// other word refused in PostgreSQL's words.
pub(super) fn discarded(sql: &str) -> Option<Result<Discard>> {
    let head: String = sql.trim_start().chars().take(7).collect();
    if !head.eq_ignore_ascii_case("discard") {
        return None;
    }
    let mut w = words(sql);
    if matches!(w.last(), Some((Token::SemiColon, _, _))) {
        w.pop();
    }
    if !is(&w, 0, "discard") {
        return None;
    }
    let form = [
        ("all", Discard::All),
        ("plans", Discard::Plans),
        ("sequences", Discard::Sequences),
        ("temp", Discard::Temp),
        ("temporary", Discard::Temp),
    ]
    .into_iter()
    .find(|(k, _)| is(&w, 1, k));
    Some(match (form, w.get(2)) {
        (Some((_, d)), None) => Ok(d),
        (Some(_), Some((t, _, _))) | (None, Some((t, _, _))) => Err(Error::coded(
            "42601",
            format!("syntax error at or near \"{t}\""),
        )),
        (None, None) => Err(Error::coded(
            "42601",
            match w.get(1) {
                Some((t, _, _)) => format!("syntax error at or near \"{t}\""),
                None => "syntax error at end of input".to_string(),
            },
        )),
    })
}

/// The statements that drop every object of the TEMP snail's catalog, with what depends on each:
/// its views, its tables, its sequences, its functions, its types and domains.
pub(super) fn dropped_all(catalog: &crate::catalog::Catalog) -> Vec<String> {
    let names = |keys: Vec<&String>| {
        keys.into_iter()
            .map(|k| crate::path::spelled(k))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut out = Vec::new();
    let views: Vec<&String> = catalog.views.iter().map(|v| &v.name).collect();
    if !views.is_empty() {
        out.push(format!("DROP VIEW IF EXISTS {} CASCADE", names(views)));
    }
    let tables: Vec<&String> = catalog
        .tables
        .iter()
        .filter(|t| t.declared())
        .map(|t| &t.name)
        .collect();
    if !tables.is_empty() {
        out.push(format!("DROP TABLE IF EXISTS {} CASCADE", names(tables)));
    }
    let sequences: Vec<&String> = catalog.sequences.iter().map(|s| &s.name).collect();
    if !sequences.is_empty() {
        out.push(format!("DROP SEQUENCE IF EXISTS {} CASCADE", names(sequences)));
    }
    for f in &catalog.functions {
        let args = f.arg_types_named();
        out.push(format!(
            "DROP FUNCTION IF EXISTS {}({}) CASCADE",
            crate::path::spelled(&f.name),
            args.join(", ")
        ));
    }
    let types: Vec<&String> = catalog
        .domains
        .iter()
        .map(|d| &d.name)
        .chain(catalog.types.iter().map(|t| &t.name))
        .collect();
    if !types.is_empty() {
        out.push(format!("DROP TYPE IF EXISTS {} CASCADE", names(types)));
    }
    out
}

impl super::Snail {
    /// Whether a statement makes the session's first TEMP object, read under the session's search
    /// path: never while it runs on a session across snails, which holds its TEMP schema.
    pub(super) fn makes_temp(&self, sql: &str) -> bool {
        if crate::path::temp().is_some() {
            return false;
        }
        let _zoned = self.in_zone();
        makes(sql)
    }

    /// DISCARD on a session that holds no TEMP snail: ALL, outside a transaction, closes every
    /// cursor, deallocates every prepared statement, resets every setting and forgets what the
    /// sequences handed it; SEQUENCES that alone; PLANS and TEMP have nothing to let go.
    pub(super) fn discarded_alone(&mut self, d: Discard) -> Result<super::Done> {
        if d == Discard::All && self.begun.is_some() {
            return Err(Error::coded(
                "25001",
                "DISCARD ALL cannot run inside a transaction block",
            ));
        }
        if d == Discard::All {
            super::cursor::close(&mut self.session.cursors, None)?;
            super::prepared::deallocate(std::rc::Rc::make_mut(&mut self.session.prepared), None)?;
            self.session.settings.reset_all(false);
            self.levels.reset_session();
        }
        if matches!(d, Discard::All | Discard::Sequences) {
            self.sequences_discarded();
        }
        Ok(super::Done {
            statement: d.tag(),
            generation: self.root.generation,
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sessions_number_is_the_queues_first_and_goes_to_its_back_as_it_ends() {
        let a = taken();
        let b = taken();
        assert_eq!(b, a + 1);
        given_back(a);
        let c = taken();
        assert_ne!(c, a, "a closed session's number is handed out last");
        given_back(b);
        given_back(c);
    }
}
