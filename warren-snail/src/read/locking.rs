//! A question that locks the rows it returns: `FOR UPDATE`, `FOR NO KEY UPDATE`, `FOR SHARE` and
//! `FOR KEY SHARE`, with `OF`, `NOWAIT` and `SKIP LOCKED`, read from its words as PostgreSQL's
//! grammar reads them. Each row is locked by two bytes of the file, its key's and the rest's, held
//! shared or alone as the strength takes them, to the transaction's end; the writers of a table
//! whose rows are locked name the rows they change by the same bytes.

use super::change::{rows_of, widen, Waiting};
use super::statement::{Datum, Row};
use super::{Round, Snail};
use crate::catalog::Table;
use crate::lock;
use crate::{Error, Result};
use arrow::array::RecordBatch;
use sqlparser::ast::{
    Expr, JoinOperator, LimitClause, ObjectNamePart, SelectItem, SetExpr, Statement as Sql,
    TableFactor, UnaryOperator, Value,
};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::tokenizer::Token;
use std::collections::HashSet;

/// How strongly a row is locked, weakest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Strength {
    KeyShare,
    Share,
    NoKeyUpdate,
    Update,
}

impl Strength {
    pub(crate) fn words(self) -> &'static str {
        match self {
            Strength::KeyShare => "FOR KEY SHARE",
            Strength::Share => "FOR SHARE",
            Strength::NoKeyUpdate => "FOR NO KEY UPDATE",
            Strength::Update => "FOR UPDATE",
        }
    }

    /// The bytes of a row's lock this strength takes, of its key's and the rest's, each with
    /// whether it is shared.
    fn bytes(self, (key, rest): (u64, u64)) -> Vec<(u64, bool)> {
        match self {
            Strength::KeyShare => vec![(key, true)],
            Strength::Share => vec![(key, true), (rest, true)],
            Strength::NoKeyUpdate => vec![(rest, false)],
            Strength::Update => vec![(key, false), (rest, false)],
        }
    }
}

/// What a locking clause does where another holds a row: waits, skips the row, or fails; a table
/// several clauses name takes the last of these any names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Waits {
    Wait,
    SkipLocked,
    NoWait,
}

/// One locking clause: its strength, the relations its OF names, and how it waits.
#[derive(Clone, Debug)]
pub(crate) struct Clause {
    pub(crate) strength: Strength,
    pub(crate) of: Vec<String>,
    pub(crate) waits: Waits,
}

/// A question's locking clauses, and the question without them.
#[derive(Clone, Debug)]
pub(crate) struct Locking {
    pub(crate) question: String,
    pub(crate) clauses: Vec<Clause>,
}

/// The locking clauses at the top of a question, read from its words, and the question without
/// them; none where it has none there. A clause inside parentheses is the question's to refuse.
pub(crate) fn clauses(sql: &str) -> Result<Option<Locking>> {
    let lower = sql.to_ascii_lowercase();
    if !lower.contains("for") {
        return Ok(None);
    }
    let Ok(tokens) = super::statement::spans(sql) else {
        return Ok(None);
    };
    // Each word at its depth in parentheses, with where it begins and ends.
    let words: Vec<(usize, Option<String>, usize, usize)> = {
        let mut depth = 0usize;
        let mut out = Vec::new();
        for (t, a, b) in &tokens {
            match t {
                Token::Whitespace(_) => continue,
                Token::LParen | Token::LBracket => depth += 1,
                Token::RParen | Token::RBracket => depth = depth.saturating_sub(1),
                _ => {}
            }
            let word = match t {
                Token::Word(w) if w.quote_style.is_none() => Some(w.value.to_ascii_uppercase()),
                Token::Word(w) => Some(format!("\"{}", w.value)),
                Token::Comma => Some(",".into()),
                Token::Period => Some(".".into()),
                Token::SemiColon => Some(";".into()),
                _ => None,
            };
            out.push((depth, word, *a, *b));
        }
        out
    };
    let at = |i: usize, w: &str| {
        words
            .get(i)
            .is_some_and(|x| x.0 == 0 && x.1.as_deref() == Some(w))
    };
    let mut clauses = Vec::new();
    let mut cut: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        if !at(i, "FOR") {
            i += 1;
            continue;
        }
        let (strength, after) = if at(i + 1, "UPDATE") {
            (Strength::Update, i + 2)
        } else if at(i + 1, "NO") && at(i + 2, "KEY") && at(i + 3, "UPDATE") {
            (Strength::NoKeyUpdate, i + 4)
        } else if at(i + 1, "SHARE") {
            (Strength::Share, i + 2)
        } else if at(i + 1, "KEY") && at(i + 2, "SHARE") {
            (Strength::KeyShare, i + 3)
        } else {
            i += 1;
            continue;
        };
        let mut j = after;
        let mut of = Vec::new();
        if at(j, "OF") {
            j += 1;
            loop {
                let mut name = Vec::new();
                loop {
                    match words.get(j).and_then(|x| x.1.clone()) {
                        Some(w) if w != "," && w != "." && w != ";" => {
                            name.push(match w.strip_prefix('"') {
                                Some(q) => q.to_string(),
                                None => w.to_lowercase(),
                            });
                            j += 1;
                        }
                        _ => break,
                    }
                    if at(j, ".") {
                        j += 1;
                    } else {
                        break;
                    }
                }
                if name.is_empty() {
                    return Err(Error::new(format!(
                        "syntax error at or near the end of {}'s OF",
                        strength.words()
                    )));
                }
                if name.len() > 1 {
                    return Err(Error::new(format!(
                        "{} must specify unqualified relation names",
                        strength.words()
                    )));
                }
                of.push(name.remove(0));
                if at(j, ",") {
                    j += 1;
                } else {
                    break;
                }
            }
        }
        let waits = if at(j, "NOWAIT") {
            j += 1;
            Waits::NoWait
        } else if at(j, "SKIP") && at(j + 1, "LOCKED") {
            j += 2;
            Waits::SkipLocked
        } else {
            Waits::Wait
        };
        cut.push((words[i].2, words[j - 1].3));
        clauses.push(Clause {
            strength,
            of,
            waits,
        });
        i = j;
    }
    if clauses.is_empty() {
        return Ok(None);
    }
    let mut question = String::with_capacity(sql.len());
    let mut from = 0;
    for (a, b) in cut {
        question.push_str(&sql[from..a]);
        from = b;
    }
    question.push_str(&sql[from..]);
    Ok(Some(Locking {
        question: question.trim().trim_end_matches(';').trim_end().to_string(),
        clauses,
    }))
}

/// A table a question locks: its place in the catalog, the name its rows are read by, its name
/// as PostgreSQL's words give it, the strength and the waiting its clauses take, the columns the
/// question reads of it after those it returns, and among them the places of those that know its
/// rows.
struct Locked {
    table: usize,
    name: String,
    /// The name the question reads its rows by.
    by: String,
    strength: Strength,
    waits: Waits,
    read: Vec<usize>,
    key: Vec<usize>,
    /// Where the table is one arm of a table's subtree, its place among the arms, read first.
    arm: Option<i64>,
}

impl Locked {
    /// The columns the question reads past those it returns for this table.
    fn width(&self) -> usize {
        self.read.len() + usize::from(self.arm.is_some())
    }

    /// The columns of this table's row among those read past the question's own, from `at`: none
    /// where the row is another arm's.
    fn of<'a>(&self, row: &'a [Datum], at: usize) -> Option<&'a [Datum]> {
        match self.arm {
            None => Some(&row[at..at + self.read.len()]),
            Some(m) => (row[at] == Datum::Int(m)).then(|| &row[at + 1..at + 1 + self.read.len()]),
        }
    }
}

/// The tables a derived table reads, an arm apiece, where it is the rows of a table and of every
/// table under it as a question reads them (`hierarchy::subtree`, each arm giving its `tableoid`).
fn subtree_arms(q: &sqlparser::ast::Query) -> Option<Vec<sqlparser::ast::ObjectName>> {
    fn arms(e: &SetExpr, out: &mut Vec<sqlparser::ast::ObjectName>) -> bool {
        match e {
            SetExpr::SetOperation {
                left,
                op: sqlparser::ast::SetOperator::Union,
                set_quantifier: sqlparser::ast::SetQuantifier::All,
                right,
            } => arms(left, out) && arms(right, out),
            SetExpr::Select(s) => {
                let oid = s.projection.iter().any(|p| {
                    matches!(p, SelectItem::ExprWithAlias { alias, .. } if alias.value == crate::hierarchy::TABLEOID)
                });
                match s.from.as_slice() {
                    [f] if oid && f.joins.is_empty() => match &f.relation {
                        TableFactor::Table { name, .. } => {
                            out.push(name.clone());
                            true
                        }
                        _ => false,
                    },
                    _ => false,
                }
            }
            _ => false,
        }
    }
    let mut out = Vec::new();
    (q.with.is_none() && arms(&q.body, &mut out)).then_some(out)
}

/// The arms of a table's subtree, in order.
fn arms_of<'a>(e: &'a mut SetExpr, out: &mut Vec<&'a mut sqlparser::ast::Select>) {
    match e {
        SetExpr::SetOperation { left, right, .. } => {
            arms_of(left, out);
            arms_of(right, out);
        }
        SetExpr::Select(s) => out.push(s),
        _ => {}
    }
}

/// What a locking question asks: the question without its limits, every locked table's key after
/// the columns it returns, then the key of each table it reads and does not lock; how many columns
/// its answer holds past those it returns, a `*` among them standing for every column of its
/// relations; its locked tables; the tables it does not lock, each by the name it reads them by
/// with its key's columns, where every one has a key and no locked table is one arm of a subtree's;
/// its OFFSET and LIMIT; and, where it reads one table under a LIMIT, the question kept to the rows
/// its OFFSET and LIMIT reach.
struct Plan {
    asked: String,
    appended: usize,
    locked: Vec<Locked>,
    pinned: Option<Vec<(String, Vec<usize>, usize)>>,
    offset: u64,
    limit: Option<u64>,
    capped: Option<String>,
}

impl Plan {
    /// What tells a row of the answer from every other: the keys of its locked relations, then the
    /// keys of the rows it joined of the tables it does not lock.
    fn identity(&self, row: &[Datum]) -> Vec<Datum> {
        let mut out = self.keys(row);
        let locked = self.locked.iter().map(Locked::width).sum::<usize>();
        out.extend(row[locked..].iter().cloned());
        out
    }

    /// The question kept to the rows `rows` give: each locked relation's row by its key, each
    /// relation it does not lock to the row it joined as first read; none where a relation is not
    /// known by a key.
    fn narrowed(&self, catalog: &crate::catalog::Catalog, rows: &[&Row]) -> Result<Option<String>> {
        let Some(pinned) = &self.pinned else {
            return Ok(None);
        };
        let quoted = |n: &str| format!("\"{}\"", n.replace('"', "\"\""));
        let equal = |by: &str, table: usize, c: usize, d: &Datum| {
            let column = &catalog.tables[table].columns[c];
            let named = format!("{}.{}", quoted(by), quoted(&column.name));
            match d {
                Datum::Null => format!("{named} IS NULL"),
                d => format!("{named} = {}", super::foreign::literal(d, column.ty)),
            }
        };
        let mut each = Vec::with_capacity(rows.len());
        for row in rows {
            let mut parts = Vec::new();
            let mut at = 0;
            for t in &self.locked {
                for &k in &t.key {
                    parts.push(equal(&t.by, t.table, t.read[k], &row[at + k]));
                }
                at += t.width();
            }
            for (by, key, table) in pinned {
                for &c in key {
                    parts.push(equal(by, *table, c, &row[at]));
                    at += 1;
                }
            }
            each.push(format!("({})", parts.join(" AND ")));
        }
        let condition = super::image::parse_expr(&each.join(" OR "))?;
        let mut parsed = super::image::parse_sql(&self.asked)?;
        let [Sql::Query(q)] = parsed.as_mut_slice() else {
            return Ok(None);
        };
        let SetExpr::Select(s) = q.body.as_mut() else {
            return Ok(None);
        };
        s.selection = Some(match s.selection.take() {
            Some(w) => Expr::BinaryOp {
                left: Box::new(Expr::Nested(Box::new(w))),
                op: sqlparser::ast::BinaryOperator::And,
                right: Box::new(Expr::Nested(Box::new(condition))),
            },
            None => condition,
        });
        Ok(Some(super::image::written(&parsed[0])))
    }

    /// The keys of a row's locked relations among the columns read past the question's own, each
    /// relation's marked present or not.
    fn keys(&self, row: &[Datum]) -> Vec<Datum> {
        let mut at = 0;
        let mut out = Vec::new();
        for t in &self.locked {
            let read = t.of(row, at);
            out.push(Datum::Int(i64::from(read.is_some())));
            out.extend(read.into_iter().flat_map(|r| t.key.iter().map(|&i| r[i].clone())));
            at += t.width();
        }
        out
    }
}

/// The columns of a table's first unique order of plain NOT NULL columns, where it has one.
fn unique_columns(table: &Table) -> Option<Vec<usize>> {
    table.orders.iter().filter(|o| o.unique).find_map(|o| {
        o.levels
            .iter()
            .map(|l| match l {
                crate::catalog::Level::Column(c) if table.columns[*c].not_null => Some(*c),
                _ => None,
            })
            .collect::<Option<Vec<usize>>>()
    })
}

/// The columns that know a table's rows: its first unique order of plain NOT NULL columns, or
/// else every column it stores.
pub fn key_columns(table: &Table) -> Vec<usize> {
    unique_columns(table).unwrap_or_else(|| {
        (0..table.columns.len())
            .filter(|&c| !table.columns[c].is_virtual())
            .collect()
    })
}

/// A column's type as a cast names it: its domain, or its type as PostgreSQL names it.
fn typed(c: &crate::catalog::Column) -> String {
    match &c.domain {
        Some(d) => crate::path::spelled(d),
        None => c.ty.pg_name(),
    }
}

/// The bytes a row's key is hashed from, the same in every build of this version.
fn key_bytes(key: &[Datum]) -> Vec<u8> {
    let mut out = Vec::new();
    for d in key {
        match d {
            Datum::Null => out.push(0),
            Datum::Int(v) => {
                out.push(1);
                out.extend_from_slice(&v.to_le_bytes());
            }
            Datum::Text(s) => {
                out.push(2);
                out.extend_from_slice(&(s.len() as u64).to_le_bytes());
                out.extend_from_slice(s.as_bytes());
            }
            Datum::Bytes(b) => {
                out.push(3);
                out.extend_from_slice(&(b.len() as u64).to_le_bytes());
                out.extend_from_slice(b);
            }
            Datum::Wide(v) => {
                out.push(4);
                out.extend_from_slice(&v.to_le_bytes());
            }
            Datum::Float4(b) => {
                out.push(5);
                out.extend_from_slice(&b.to_le_bytes());
            }
            Datum::Float8(b) => {
                out.push(6);
                out.extend_from_slice(&b.to_le_bytes());
            }
            other => {
                let s = format!("{other:?}");
                out.push(7);
                out.extend_from_slice(&(s.len() as u64).to_le_bytes());
                out.extend_from_slice(s.as_bytes());
            }
        }
    }
    out
}

/// Whether a LIMIT's or an OFFSET's expression is one `count` reads off its text.
fn written_out(e: &Expr) -> bool {
    match e {
        Expr::Value(v) => matches!(v.value, Value::Number(..) | Value::Null | Value::Placeholder(_)),
        Expr::Identifier(i) => i.value.eq_ignore_ascii_case("all"),
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr,
        } => matches!(expr.as_ref(), Expr::Value(v) if matches!(v.value, Value::Number(..))),
        _ => false,
    }
}

/// A number a LIMIT or an OFFSET gives: written out, or a parameter; none for NULL or ALL.
fn count(e: &Expr, params: &[Option<String>], what: &str) -> Result<Option<u64>> {
    let text = match e {
        Expr::Value(v) => match &v.value {
            Value::Number(s, _) => s.clone(),
            Value::Null => return Ok(None),
            Value::Placeholder(p) => {
                let n: usize = p.trim_start_matches('$').parse().unwrap_or(0);
                match params.get(n.wrapping_sub(1)) {
                    Some(Some(given)) => given.clone(),
                    Some(None) => return Ok(None),
                    None => return Err(Error::new(format!("there is no parameter {p}"))),
                }
            }
            _ => {
                return Err(Error::new(format!(
                    "{what} {e} is not read beside a locking clause"
                )))
            }
        },
        Expr::Identifier(i) if i.value.eq_ignore_ascii_case("all") => return Ok(None),
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr,
        } if matches!(expr.as_ref(), Expr::Value(v) if matches!(v.value, Value::Number(..))) => {
            format!("-{expr}")
        }
        _ => {
            return Err(Error::new(format!(
                "{what} {e} is not read beside a locking clause"
            )))
        }
    };
    let n: i64 = text
        .trim()
        .parse()
        .map_err(|_| Error::new(format!("invalid input syntax for type bigint: \"{text}\"")))?;
    if n < 0 {
        return Err(Error::new(format!("{what} must not be negative")));
    }
    Ok(Some(n as u64))
}

impl Snail {
    /// A locking question's LIMIT and OFFSET where one is no number written out: each read as the
    /// question reads it, over none of its rows, refused in its words where it refuses them and
    /// its calls moving no sequence; then each made once.
    fn counts_asked(
        &self,
        written: &sqlparser::ast::Query,
        limit: Option<&Expr>,
        offset: Option<&Expr>,
        params: &[Option<String>],
    ) -> Result<(Option<u64>, u64)> {
        let mut shut = written.clone();
        if let SetExpr::Select(s) = shut.body.as_mut() {
            s.selection = Some(Expr::Value(Value::Boolean(false).into()));
        }
        {
            let _probing = super::sequences::probing();
            self.answer_with(&super::image::written(&shut), None, params)?;
        }
        let item = |e: Option<&Expr>| match e {
            Some(e) if !written_out(e) => format!("CAST(({}) AS bigint)", super::image::written(e)),
            _ => "NULL".to_string(),
        };
        let (b, _) =
            self.answer_with(&format!("SELECT {}, {}", item(limit), item(offset)), None, params)?;
        let made = self.text_of(&b)?;
        let read = |e: Option<&Expr>, at: usize, what: &str| -> Result<Option<u64>> {
            let Some(e) = e else { return Ok(None) };
            if written_out(e) {
                return count(e, params, what);
            }
            match made.first().and_then(|r| r.get(at)).cloned().flatten() {
                None => Ok(None),
                Some(t) => match t.parse::<i64>() {
                    Ok(n) if n < 0 => Err(Error::new(format!("{what} must not be negative"))),
                    Ok(n) => Ok(Some(n as u64)),
                    Err(_) => Err(Error::new(format!(
                        "invalid input syntax for type bigint: \"{t}\""
                    ))),
                },
            }
        };
        Ok((read(limit, 0, "LIMIT")?, read(offset, 1, "OFFSET")?.unwrap_or(0)))
    }

    /// The plan of a locking question, refused in PostgreSQL's words where PostgreSQL refuses it.
    fn lock_plan(&self, l: &Locking, params: &[Option<String>]) -> Result<Plan> {
        let first = l.clauses[0].strength.words();
        // ONLY before a table, and the grammar's other spellings, read as the question reads them.
        let spelled = super::spelled::grammar_spelled(&l.question, self.catalog.release)?;
        let question = spelled.as_deref().unwrap_or(&l.question);
        let bound = crate::grammar::bound(question);
        let parsed = super::image::parse_sql(bound.as_deref().unwrap_or(question))?;
        let mut q = match parsed.as_slice() {
            [Sql::Query(q)] => (**q).clone(),
            _ => return Err(Error::new(format!("{first} is read only on a SELECT"))),
        };
        let written = q.clone();
        // A VALUES list is read whole, its lengths, its values' types, its ORDER BY and its LIMIT,
        // before its locking clause is refused; read so, its calls move no sequence.
        if let SetExpr::Values(_) = q.body.as_ref() {
            let _probing = super::sequences::probing();
            self.answer_with(&l.question, None, params)?;
            return Err(Error::coded(
                "0A000",
                format!("{first} cannot be applied to VALUES"),
            ));
        }
        if q.with.is_some() {
            return Err(Error::new(format!(
                "{first} beside WITH is not read: lock the rows of a question on tables"
            )));
        }
        if q.fetch.is_some() {
            return Err(Error::new(format!("FETCH is not read beside {first}")));
        }
        let s = match q.body.as_mut() {
            SetExpr::Select(s) => s,
            SetExpr::SetOperation { .. } => {
                return Err(Error::new(format!(
                    "{first} is not allowed with UNION/INTERSECT/EXCEPT"
                )))
            }
            _ => return Err(Error::new(format!("{first} is read only on a SELECT"))),
        };
        // FROM's tables are looked up before the locking clause is read, as PostgreSQL reads them.
        for item in &s.from {
            let sides = std::iter::once(&item.relation).chain(item.joins.iter().map(|j| &j.relation));
            for f in sides {
                if let TableFactor::Table { name, .. } = f {
                    let n = crate::catalog::object_name(name);
                    if self.catalog.table_named(&n).is_none() {
                        return Err(Error::new(format!("relation \"{n}\" does not exist")));
                    }
                }
            }
        }
        if super::pipeline::says_distinct(s) {
            return Err(Error::new(format!(
                "{first} is not allowed with DISTINCT clause"
            )));
        }
        let grouped = !matches!(
            &s.group_by,
            sqlparser::ast::GroupByExpr::Expressions(e, m) if e.is_empty() && m.is_empty()
        );
        if grouped {
            return Err(Error::new(format!(
                "{first} is not allowed with GROUP BY clause"
            )));
        }
        if s.having.is_some() {
            return Err(Error::new(format!(
                "{first} is not allowed with HAVING clause"
            )));
        }
        let items: Vec<&Expr> = s
            .projection
            .iter()
            .filter_map(|p| match p {
                SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => Some(e),
                _ => None,
            })
            .collect();
        let calls: Vec<(bool, bool, bool)> =
            items.iter().map(|e| super::pipeline::calls_in(e)).collect();
        if calls.iter().any(|c| c.0) {
            return Err(Error::new(format!(
                "{first} is not allowed with aggregate functions"
            )));
        }
        if calls.iter().any(|c| c.1) {
            return Err(Error::new(format!(
                "{first} is not allowed with window functions"
            )));
        }
        if calls.iter().any(|c| c.2) {
            return Err(Error::new(format!(
                "{first} is not allowed with set-returning functions in the target list"
            )));
        }
        // The relations of its FROM: the tables each reads, the name its rows are read by, and
        // whether an outer join makes its side nullable. A table read with every table under it
        // reads each of those, an arm apiece (`hierarchy::subtree`).
        let mut relations: Vec<(Vec<usize>, String, bool, bool)> = Vec::new();
        for item in &s.from {
            let mut sides = vec![(&item.relation, false)];
            for j in &item.joins {
                let (left_nullable, right_nullable) = match &j.join_operator {
                    JoinOperator::Left(_) | JoinOperator::LeftOuter(_) => (false, true),
                    JoinOperator::Right(_) | JoinOperator::RightOuter(_) => (true, false),
                    JoinOperator::FullOuter(_) => (true, true),
                    _ => (false, false),
                };
                if left_nullable {
                    for s in &mut sides {
                        s.1 = true;
                    }
                }
                sides.push((&j.relation, right_nullable));
            }
            for (f, nullable) in sides {
                if let TableFactor::Derived {
                    subquery,
                    alias: Some(a),
                    ..
                } = f
                {
                    if let Some(arms) = subtree_arms(subquery) {
                        let mut tables = Vec::new();
                        for n in arms {
                            let n = crate::catalog::object_name(&n);
                            tables.push(self.catalog.table_place(&n).ok_or_else(|| {
                                Error::new(format!("relation \"{n}\" does not exist"))
                            })?);
                        }
                        relations.push((tables, crate::catalog::ident(&a.name), nullable, true));
                        continue;
                    }
                }
                let TableFactor::Table { name, alias, .. } = f else {
                    return Err(Error::new(format!("{first} over {f} is not read")));
                };
                let n = crate::catalog::object_name(name);
                let ti = self
                    .catalog
                    .table_place(&n)
                    .ok_or_else(|| Error::new(format!("relation \"{n}\" does not exist")))?;
                let by = match alias {
                    Some(a) => crate::catalog::ident(&a.name),
                    None => match name.0.last() {
                        Some(ObjectNamePart::Identifier(i)) => crate::catalog::ident(i),
                        _ => n.clone(),
                    },
                };
                relations.push((vec![ti], by, nullable, false));
            }
        }
        let one_table = matches!(relations.as_slice(), [(tables, _, _, false)] if tables.len() == 1);
        if relations.is_empty() {
            return Err(Error::new(format!("{first} reads the rows of a table")));
        }
        let mut locked: Vec<Locked> = Vec::new();
        for c in &l.clauses {
            for o in &c.of {
                if !relations.iter().any(|(_, by, _, _)| by == o) {
                    return Err(Error::new(format!(
                        "relation \"{o}\" in {} clause not found in FROM clause",
                        c.strength.words()
                    )));
                }
            }
        }
        // Each arm of a table's subtree: the columns it gives the rows it locks, by name.
        let mut armed: Vec<(String, Vec<Vec<(String, String)>>)> = Vec::new();
        // Each table it reads and does not lock, by the name it reads it by, with its key; none
        // where one has no key, or a locked table is one arm of a subtree's.
        let mut pinned = Some(Vec::new());
        for (tables, by, nullable, subtree) in &relations {
            let named: Vec<&Clause> = l
                .clauses
                .iter()
                .filter(|c| c.of.is_empty() || c.of.contains(by))
                .collect();
            let Some(strength) = named.iter().map(|c| c.strength).max() else {
                match (*subtree, unique_columns(&self.catalog.tables[tables[0]])) {
                    (false, Some(key)) => {
                        if let Some(p) = pinned.as_mut() {
                            p.push((by.clone(), key, tables[0]));
                        }
                    }
                    _ => pinned = None,
                }
                continue;
            };
            if *subtree {
                pinned = None;
            }
            if *nullable {
                return Err(Error::new(format!(
                    "{} cannot be applied to the nullable side of an outer join",
                    strength.words()
                )));
            }
            let mut given: Vec<Vec<(String, String)>> = vec![Vec::new(); tables.len()];
            for (m, ti) in tables.iter().enumerate() {
                let table = &self.catalog.tables[*ti];
                // Every column a locked relation stores is read after the columns the question
                // returns, so that a row changed since is known; its key among them.
                let key = key_columns(table);
                let read: Vec<usize> = (0..table.columns.len())
                    .filter(|&c| !table.columns[c].is_virtual())
                    .collect();
                if unique_columns(table).is_none() {
                    pinned = None;
                }
                locked.push(Locked {
                    table: *ti,
                    by: by.clone(),
                    name: table
                        .name
                        .rsplit('.')
                        .next()
                        .unwrap_or(&table.name)
                        .to_string(),
                    strength,
                    waits: named.iter().map(|c| c.waits).max().unwrap_or(Waits::Wait),
                    key: key
                        .iter()
                        .map(|c| read.iter().position(|r| r == c).expect("a key column read"))
                        .collect(),
                    arm: subtree.then(|| m as i64),
                    read,
                });
                let k = locked.len() - 1;
                let quoted = |n: &str| format!("\"{}\"", n.replace('"', "\"\""));
                let mut items = Vec::new();
                if *subtree {
                    items.push(format!(
                        "{}.{} AS {}",
                        quoted(by),
                        quoted(crate::hierarchy::LOCKED),
                        quoted(&format!("?lock{k}"))
                    ));
                }
                for (j, &c) in locked[k].read.iter().enumerate() {
                    let column = &table.columns[c].name;
                    let from = match *subtree {
                        true => {
                            let given_as = format!("{} {k}.{j}", crate::hierarchy::LOCKED);
                            // NULL in the other arms, of the column's type, which a UNION's
                            // arms resolve their columns' types by.
                            let own = quoted(column);
                            let null = format!("CAST(NULL AS {})", typed(&table.columns[c]));
                            for (a, g) in given.iter_mut().enumerate() {
                                g.push((given_as.clone(), if a == m { own.clone() } else { null.clone() }));
                            }
                            given_as
                        }
                        false => column.clone(),
                    };
                    items.push(format!(
                        "{}.{} AS {}",
                        quoted(by),
                        quoted(&from),
                        quoted(&format!("?lock{k}.{j}"))
                    ));
                }
                for item in items {
                    let e = sqlparser::parser::Parser::new(&PostgreSqlDialect {})
                        .try_with_sql(&item)?
                        .parse_select_item()?;
                    s.projection.push(e);
                }
            }
            if *subtree {
                armed.push((by.clone(), given));
            }
        }
        // The arms give those columns: each its own, NULL in every other arm, and its place.
        for (by, given) in armed {
            for f in s
                .from
                .iter_mut()
                .flat_map(|i| std::iter::once(&mut i.relation).chain(i.joins.iter_mut().map(|j| &mut j.relation)))
            {
                let TableFactor::Derived {
                    subquery,
                    alias: Some(a),
                    ..
                } = f
                else {
                    continue;
                };
                if crate::catalog::ident(&a.name) != by {
                    continue;
                }
                let mut arms = Vec::new();
                arms_of(subquery.body.as_mut(), &mut arms);
                for (m, (arm, g)) in arms.into_iter().zip(&given).enumerate() {
                    let mut items = vec![format!("{m} AS \"{}\"", crate::hierarchy::LOCKED)];
                    items.extend(g.iter().map(|(name, value)| format!("{value} AS \"{name}\"")));
                    for item in items {
                        let e = sqlparser::parser::Parser::new(&PostgreSqlDialect {})
                            .try_with_sql(&item)?
                            .parse_select_item()?;
                        arm.projection.push(e);
                    }
                }
            }
        }
        // The keys of the tables it does not lock, after the locked tables' columns.
        for (p, (by, key, table)) in pinned.iter().flatten().enumerate() {
            for (j, &c) in key.iter().enumerate() {
                let quoted = |n: &str| format!("\"{}\"", n.replace('"', "\"\""));
                let item = format!(
                    "{}.{} AS {}",
                    quoted(by),
                    quoted(&self.catalog.tables[*table].columns[c].name),
                    quoted(&format!("?pin{p}.{j}"))
                );
                let e = sqlparser::parser::Parser::new(&PostgreSqlDialect {})
                    .try_with_sql(&item)?
                    .parse_select_item()?;
                s.projection.push(e);
            }
        }
        let appended = locked.iter().map(|t| t.width()).sum::<usize>()
            + pinned.iter().flatten().map(|(_, key, _)| key.len()).sum::<usize>();
        let (mut offset, mut limit) = (0, None);
        match q.limit_clause.take() {
            None => {}
            Some(LimitClause::LimitOffset {
                limit: l,
                offset: o,
                limit_by,
            }) if limit_by.is_empty() => {
                let o = o.as_ref().map(|o| &o.value);
                if l.iter().chain(o).all(written_out) {
                    if let Some(e) = &l {
                        limit = count(e, params, "LIMIT")?;
                    }
                    if let Some(o) = o {
                        offset = count(o, params, "OFFSET")?.unwrap_or(0);
                    }
                } else {
                    (limit, offset) = self.counts_asked(&written, l.as_ref(), o, params)?;
                }
            }
            Some(other) => return Err(Error::new(format!("{other} is not read beside {first}"))),
        }
        let asked = super::image::written(&q);
        let capped = limit
            .filter(|_| one_table)
            .map(|n| format!("{asked} LIMIT {}", offset.saturating_add(n)));
        Ok(Plan {
            asked,
            appended,
            locked,
            pinned,
            offset,
            limit,
            capped,
        })
    }

    /// Answers a question with locking clauses, as PostgreSQL's READ COMMITTED does: its rows found
    /// as the round began, each locked in the strength its clauses take, waiting for, skipping or
    /// failing on a row another transaction holds; where a commit landed meanwhile and changed a row
    /// it locked, found again on the newest root, kept to the rows first found, in their newest
    /// versions. The locks are held to the transaction's end, or the statement's where it stands
    /// alone.
    pub(super) fn ask_locking(
        &mut self,
        l: Locking,
        order: Option<&str>,
        params: &[Option<String>],
    ) -> Result<(RecordBatch, Round)> {
        if self.writer.is_none() {
            return Err(Error::new(format!(
                "{} is not read on a snail opened to read: open it to write, and its rows are \
                 locked",
                l.clauses[0].strength.words()
            )));
        }
        let answered = match self.levels.read_only(self.begun.is_some()) {
            true => Err(Error::new(format!(
                "cannot execute SELECT {} in a read-only transaction",
                l.clauses[0].strength.words()
            ))),
            false => self.locked_answer(&l, order, params),
        };
        if answered.is_err() && self.begun.is_some() {
            self.failed()?;
        } else if self.begun.is_none() {
            self.let_go_blocks()?;
        }
        answered
    }

    fn locked_answer(
        &mut self,
        l: &Locking,
        order: Option<&str>,
        params: &[Option<String>],
    ) -> Result<(RecordBatch, Round)> {
        let repeatable = self.levels.repeatable(self.begun.is_some());
        let plan = self.lock_plan(l, params)?;
        let file = self
            .writer
            .as_ref()
            .expect("a snail open to write")
            .file()
            .try_clone()?;
        for t in &plan.locked {
            self.lock_table(t.table, super::tablelock::Mode::RowShare, false)?;
        }
        for t in &plan.locked {
            let lockers = lock::lockers_byte(self.lock_key(t.table));
            self.take_bytes(&[(lockers, true)], Waiting::Try)?;
        }
        // The keys of the rows first found.
        let mut found: Option<HashSet<Vec<Datum>>> = None;
        // Read again where a row it locked changed: the newest root, as it holds the tables the
        // question locks, and the tables the statement wrote before it; the generation first read
        // kept.
        let mut newest: Option<(crate::file::Root, std::collections::BTreeSet<String>)> = None;
        let mut _kept = None;
        // The answer as last read, and the rows of it a commit changed, to be read again.
        let mut current: Option<RecordBatch> = None;
        let mut again: Option<Vec<Row>> = None;
        // Under a LIMIT, one table's rows read no further than its OFFSET and LIMIT reach, its sort
        // a run at a time unbounded, as 18.6's LockRows hands its sort no bound; read whole again,
        // on the same root, where a row it locked waits, changed, or the rows locked come short.
        let mut capped = plan.capped.as_deref();
        let reach = plan.offset.saturating_add(plan.limit.unwrap_or(0));
        'round: loop {
            let base = self.root.turn;
            let read = match (current.as_ref(), again.take()) {
                (Some(cur), Some(changed)) => self.read_again(&plan, cur, &changed, order, params)?,
                _ => None,
            };
            let (batch, round) = match (read, capped) {
                (Some(read), _) => read,
                (None, Some(c)) => {
                    let _unbounded = super::pipeline::batches_unbounded();
                    self.answer_with(c, order, params)?
                }
                (None, None) => self.answer_with(&plan.asked, order, params)?,
            };
            current = Some(batch.clone());
            let width = batch.num_columns() - plan.appended;
            let rows: Vec<Row> =
                rows_of(&batch.project(&(width..batch.num_columns()).collect::<Vec<_>>())?)?;
            let kept: Vec<usize> = match &found {
                None => {
                    found = Some(rows.iter().map(|r| plan.keys(r)).collect());
                    (0..rows.len()).collect()
                }
                Some(first) => (0..rows.len())
                    .filter(|&r| first.contains(&plan.keys(&rows[r])))
                    .collect(),
            };
            // A table a writer changed rows of without naming them: its rows wait for that writer.
            let mut skipped = vec![false; plan.locked.len()];
            for (k, t) in plan.locked.iter().enumerate() {
                let unnamed = lock::unnamed_byte(self.lock_key(t.table));
                if !lock::held_by_other(&file, unnamed)? {
                    continue;
                }
                match t.waits {
                    Waits::NoWait => return Err(not_obtained(&t.name)),
                    Waits::SkipLocked => skipped[k] = true,
                    Waits::Wait if capped.take().is_some() => {
                        (found, current) = (None, None);
                        continue 'round;
                    }
                    Waits::Wait => {
                        let own = self.row_locks.get(&unnamed).copied();
                        self.lock_byte_as(unnamed, false, Waiting::Wait)?;
                        self.unlock_byte(unnamed)?;
                        if own.is_some() {
                            self.lock_byte_as(unnamed, true, Waiting::Wait)?;
                        }
                        if !repeatable {
                            if let Some((root, wrote)) = newest.take() {
                                self.read_as_written(&root);
                                self.wrote = wrote;
                            }
                            self.renew_for_question()?;
                        }
                        continue 'round;
                    }
                }
            }
            let mut chosen = Vec::new();
            let mut locked_rows = Vec::new();
            'rows: for r in kept {
                if plan
                    .limit
                    .is_some_and(|n| locked_rows.len() as u64 >= plan.offset + n)
                {
                    break;
                }
                let mut at = 0;
                for (k, t) in plan.locked.iter().enumerate() {
                    let read = t.of(&rows[r], at);
                    at += t.width();
                    let Some(read) = read else { continue };
                    if skipped[k] {
                        continue 'rows;
                    }
                    let key: Vec<Datum> = t.key.iter().map(|&i| read[i].clone()).collect();
                    let row = lock::row_bytes(self.lock_key(t.table), &key_bytes(&key));
                    let bytes = t.strength.bytes(row);
                    let waiting = match t.waits {
                        Waits::Wait => Waiting::Wait,
                        _ => Waiting::Try,
                    };
                    if !self.take_bytes(&bytes, waiting)? {
                        match t.waits {
                            Waits::NoWait => return Err(not_obtained(&t.name)),
                            _ => continue 'rows,
                        }
                    }
                }
                locked_rows.push(r);
                if locked_rows.len() as u64 > plan.offset {
                    chosen.push(r as u32);
                }
            }
            // A commit since the round's root that changed a row it locked: at READ COMMITTED the
            // rows are found again on the newest root; at REPEATABLE READ the question is refused.
            // One that changed none leaves the answer as found.
            let changed = match self.reader.peek_root()?.turn != base {
                true => self.locked_changed(&plan, &rows, &locked_rows, repeatable)?,
                false => Vec::new(),
            };
            let short = (locked_rows.len() as u64) < reach && batch.num_rows() as u64 >= reach;
            if capped.is_some() && (short || !changed.is_empty()) {
                (capped, found, current) = (None, None, None);
                continue 'round;
            }
            if !changed.is_empty() {
                if !repeatable {
                    let first = self.root.clone();
                    if _kept.is_none() {
                        _kept = self.reader.generation_kept()?;
                    }
                    let wrote = match newest.take() {
                        Some((_, wrote)) => wrote,
                        None => self.wrote.clone(),
                    };
                    self.renew_for_question()?;
                    // A relation it does not lock is read as it found it, as 18.6 reads the rows
                    // it joins to a locked row it reads again.
                    if self.root.catalog_named() == first.catalog_named() {
                        newest = Some((self.root.clone(), wrote.clone()));
                        self.wrote = wrote;
                        for t in &plan.locked {
                            self.wrote.insert(self.catalog.tables[t.table].name.clone());
                        }
                        self.read_as_written(&first);
                        again = Some(changed.iter().map(|&r| rows[r].clone()).collect());
                    } else {
                        self.wrote = wrote;
                    }
                    continue;
                }
                return Err(super::beside::concurrent_update());
            }
            if let Some((root, wrote)) = newest.take() {
                self.read_as_written(&root);
                self.wrote = wrote;
            }
            let picked = arrow::array::UInt32Array::from(chosen);
            let columns = (0..width)
                .map(|c| arrow::compute::take(batch.column(c), &picked, None))
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let schema =
                std::sync::Arc::new(batch.schema().project(&(0..width).collect::<Vec<_>>())?);
            return Ok((RecordBatch::try_new(schema, columns)?, round));
        }
    }

    /// The rows of `locked` one of whose locked relations' rows is not, column for column, as the
    /// newest root holds it: another transaction changed it since the generation the round read;
    /// only the first where `first` says so. A row the transaction wrote lies only in the version
    /// it reads.
    fn locked_changed(
        &mut self,
        plan: &Plan,
        rows: &[Row],
        locked: &[usize],
        first: bool,
    ) -> Result<Vec<usize>> {
        let mut changed = std::collections::BTreeSet::new();
        let mut at = 0;
        for t in &plan.locked {
            let table = &self.catalog.tables[t.table];
            let own = self.own.get(&table.name);
            let (of, given): (Vec<usize>, Vec<Row>) = locked
                .iter()
                .filter_map(|&r| t.of(&rows[r], at).map(|x| (r, x.to_vec())))
                .unzip();
            let (of, full): (Vec<usize>, Vec<Row>) = of
                .into_iter()
                .zip(widen(table, given))
                .filter(|(_, r)| !own.is_some_and(|o| o.holds(r)))
                .unzip();
            at += t.width();
            let found: Vec<&Row> = full.iter().collect();
            for (i, _) in self.rows_changed_since(t.table, &found, first)? {
                changed.insert(of[i]);
                if first {
                    return Ok(changed.into_iter().collect());
                }
            }
        }
        Ok(changed.into_iter().collect())
    }

    /// The answer `current` with each of its rows `changed` gives read again on the root as it
    /// stands, the question kept to those rows, in its place; none where the question cannot be so
    /// kept.
    fn read_again(
        &mut self,
        plan: &Plan,
        current: &RecordBatch,
        changed: &[Row],
        order: Option<&str>,
        params: &[Option<String>],
    ) -> Result<Option<(RecordBatch, Round)>> {
        let Some(asked) = plan.narrowed(&self.catalog, &changed.iter().collect::<Vec<_>>())? else {
            return Ok(None);
        };
        let (read, round) = self.answer_with(&asked, order, params)?;
        let appended = |b: &RecordBatch| -> Result<Vec<Row>> {
            let width = b.num_columns() - plan.appended;
            rows_of(&b.project(&(width..b.num_columns()).collect::<Vec<_>>())?)
        };
        let Ok(all) = arrow::compute::concat_batches(&current.schema(), [current, &read]) else {
            return Ok(None);
        };
        let n = current.num_rows() as u32;
        let mut of: std::collections::HashMap<Vec<Datum>, Vec<u32>> =
            std::collections::HashMap::new();
        for (i, r) in appended(&read)?.iter().enumerate() {
            of.entry(plan.identity(r)).or_default().push(n + i as u32);
        }
        let changed: HashSet<Vec<Datum>> = changed.iter().map(|r| plan.identity(r)).collect();
        let mut taken = Vec::with_capacity(current.num_rows());
        for (i, r) in appended(current)?.iter().enumerate() {
            let id = plan.identity(r);
            match changed.contains(&id) {
                false => taken.push(i as u32),
                true => taken.extend(of.remove(&id).unwrap_or_default()),
            }
        }
        let picked = arrow::array::UInt32Array::from(taken);
        let batch = arrow::compute::take_record_batch(&all, &picked)?;
        Ok(Some((batch, round)))
    }

    /// The rows of a parent a foreign key's check found held against a writer that would take their
    /// key, as PostgreSQL's FOR KEY SHARE holds them, to the transaction's end; while the transaction
    /// names at most `NAMED` bytes: past them, its commit checks the key under the parent's block.
    pub(super) fn key_shared(&mut self, ti: usize, rows: &[Row]) -> Result<()> {
        let table = self.catalog.tables[ti].clone();
        let key = key_columns(&table);
        let locked = self.lock_key(ti);
        for r in rows {
            if self.row_locks.len() >= NAMED {
                return Ok(());
            }
            let k: Vec<Datum> = key.iter().map(|&c| r[c].clone()).collect();
            self.take_bytes(
                &Strength::KeyShare.bytes(lock::row_bytes(locked, &key_bytes(&k))),
                Waiting::Wait,
            )?;
        }
        Ok(())
    }

    /// The root a question reads again: the newest, in a transaction with its own blocks in place.
    fn renew_for_question(&mut self) -> Result<()> {
        if self.begun.is_some() {
            self.renew_in_transaction()?;
        } else {
            self.renew()?;
        }
        Ok(())
    }

    /// Takes the bytes of one row's lock, each shared or alone, as `waiting` says; a byte held
    /// already in that strength or a stronger one is taken again by nothing. Where one is not
    /// taken, those taken here are let go, and it returns false.
    pub(super) fn take_bytes(&mut self, bytes: &[(u64, bool)], waiting: Waiting) -> Result<bool> {
        let mut got = Vec::new();
        for &(b, shared) in bytes {
            let held = self.row_locks.get(&b).copied();
            if held == Some(false) || (held == Some(true) && shared) {
                continue;
            }
            if !self.lock_byte_as(b, shared, waiting)? {
                for g in got {
                    self.unlock_byte(g)?;
                    self.row_locks.remove(&g);
                }
                return Ok(false);
            }
            if held.is_none() {
                got.push(b);
            }
            self.row_locks.insert(b, shared);
        }
        Ok(true)
    }

    /// The rows a statement changes in table `ti`, each with whether it is deleted or its key
    /// changed: each named by its bytes, waiting for any other that holds one, while the
    /// transaction names at most `NAMED` bytes of rows, or past them where a question has locked
    /// rows of the table; else the table is marked as one whose changed rows are not named, and a
    /// locking question waits for it whole.
    pub(super) fn name_rows(&mut self, ti: usize, rows: &[(&Row, bool)]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let locked = self.lock_key(ti);
        let lockers = lock::lockers_byte(locked);
        let unnamed = lock::unnamed_byte(locked);
        let fits = self.row_locks.len() + 2 * rows.len() <= NAMED;
        if !fits {
            // Marked first, so that a question that locks rows of the table from here on finds
            // the mark, or is found by the test below.
            self.take_bytes(&[(unnamed, true)], Waiting::Wait)?;
            let file = self.writer.as_ref().expect("a snail open to write").file();
            if !lock::held_by_other(file, lockers)? && !self.row_locks.contains_key(&lockers) {
                self.unnamed.insert(ti);
                return Ok(());
            }
        }
        let table = self.catalog.tables[ti].clone();
        let key = key_columns(&table);
        for (row, strong) in rows {
            let k: Vec<Datum> = key.iter().map(|&c| row[c].clone()).collect();
            let strength = if *strong {
                Strength::Update
            } else {
                Strength::NoKeyUpdate
            };
            self.take_bytes(
                &strength.bytes(lock::row_bytes(locked, &key_bytes(&k))),
                Waiting::Wait,
            )?;
        }
        if !fits && !self.unnamed.contains(&ti) {
            self.unlock_byte(unnamed)?;
            self.row_locks.remove(&unnamed);
        }
        Ok(())
    }
}

/// The bytes of rows a transaction names, at most, beside a table no question locks rows of.
pub(super) const NAMED: usize = 512;

/// PostgreSQL's words where NOWAIT finds a row locked, SQLSTATE 55P03.
fn not_obtained(relation: &str) -> Error {
    Error::new(format!(
        "could not obtain lock on row in relation \"{relation}\""
    ))
}

/// Whether a row replaced changes a column of one of its table's unique keys: PostgreSQL's key
/// columns, which a write that changes them locks as FOR UPDATE does, where any other takes
/// FOR NO KEY UPDATE.
pub(crate) fn key_changed(table: &Table, old: &Row, new: &Row) -> bool {
    key_columns_locked(table).iter().any(|&c| old[c] != new[c])
}

/// The columns of a table's keys as its rows' locks read them: each column of a unique index
/// that has no predicate and keys no expression.
fn key_columns_locked(table: &Table) -> HashSet<usize> {
    use crate::catalog::Level;
    let plain = |o: &crate::catalog::Order| {
        o.levels.iter().enumerate().all(|(i, l)| match l {
            Level::Column(c) => {
                let col = &table.columns[*c];
                let written = o.keys.get(i).map(|k| k.trim_matches('"'));
                !col.is_keyed() && written.is_none_or(|k| k == col.name)
            }
            _ => false,
        })
    };
    table
        .orders
        .iter()
        .filter(|o| o.unique && o.predicate.is_none() && plain(o))
        .flat_map(|o| o.levels.iter().map(|l| l.column()))
        .collect()
}

/// Whether an UPDATE setting the columns `set` may change a key's column: one it sets, or a
/// stored generated column reading one it sets.
pub(crate) fn sets_a_key(table: &Table, set: &[usize]) -> bool {
    let keys = key_columns_locked(table);
    let mut touched: HashSet<usize> = set.iter().copied().collect();
    for (c, col) in table.columns.iter().enumerate() {
        let Some(g) = col.generated.as_ref().filter(|g| g.stored) else {
            continue;
        };
        let mut read = Vec::new();
        super::pipeline::columns_read(&g.expr, &mut read);
        if read
            .iter()
            .any(|(_, n)| set.iter().any(|&s| table.columns[s].name == *n))
        {
            touched.insert(c);
        }
    }
    touched.iter().any(|c| keys.contains(c))
}

/// The strength an UPDATE locks each of its rows in where it is decided once for the statement:
/// where the table holds a BEFORE ROW UPDATE trigger of any state or columns, its rows are locked
/// before the triggers, as changing a key wherever the statement may (true). None where each
/// row's lock is decided as it is written, by whether its key changed.
pub(crate) fn update_lock_fixed(
    catalog: &crate::catalog::Catalog,
    table: &Table,
    set: &[usize],
) -> Option<bool> {
    super::fired::before_update_row_stands(catalog, &table.name).then(|| sets_a_key(table, set))
}
