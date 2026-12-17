//! A statement that writes, in PostgreSQL's SQL, as the snail reads it: rows inserted from values or
//! from a question, rows a question finds updated or deleted, and the statements that begin and end
//! a transaction.

use super::question::{instant, number, text_literal, truth_literal};
use crate::catalog::{ident, object_name, Catalog, ColumnType, Table};
use crate::error::NOT_ASSIGNED;
use crate::{Error, Result};
use sqlparser::ast::{
    AssignmentTarget, Expr, FromTable, Ident, Insert, ObjectName, ObjectNamePart, Query,
    SelectItem, SetExpr, Statement as Sql, TableFactor, TableObject, TableWithJoins, UnaryOperator,
    Value,
};
use sqlparser::dialect::PostgreSqlDialect;

/// One value of a row.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Datum {
    Null,
    /// An integer, an instant's microseconds, or a numeric's smallest units.
    Int(i64),
    Text(String),
    Bytes(Vec<u8>),
    /// A value keyed in 128 bits, as its key: a uuid's.
    Wide(i128),
    /// A real, as its own bits.
    Float4(u32),
    /// A double precision, as its own bits.
    Float8(u64),
    /// A value of a composed type, held whole.
    Compound(std::sync::Arc<crate::composed::Compound>),
    /// An interval, as its own fields.
    Interval(crate::times::Interval),
}

impl Datum {
    /// A number's value, or a wide value's or a float's key, in 128 bits.
    pub fn wide(&self) -> Option<i128> {
        match self {
            Datum::Int(v) => Some(*v as i128),
            Datum::Float4(b) => Some(crate::scalars::float4_key(*b) as i128),
            Datum::Float8(b) => Some(crate::scalars::float8_key(*b) as i128),
            Datum::Wide(k) => Some(*k),
            Datum::Interval(v) => Some(v.total()),
            _ => None,
        }
    }
}

/// A row of a table, its values in the table's column order.
pub type Row = Vec<Datum>;

/// Where an inserted row's value comes from: a literal, a column of the question's answer, or
/// the column's DEFAULT, which an identity's sequence or its DDL hands out, or else NULL; and
/// where an UPDATE sets one to an expression, the expression, read on the row's old values.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Fill {
    Literal(Datum),
    Answer(usize),
    Default,
    Expression(String),
    /// The column's DEFAULT, drawn from its sequence by the question's column at that place, in
    /// the order 18.6 draws it among the row's calls.
    Drawn(usize),
    /// A field of a row the question's answer holds at a place: an UPDATE's list of columns set
    /// from one sub-SELECT, read once a row for all of them, each column its field in turn, of the
    /// type its item was read as before any row, where it was.
    Field(usize, usize, Option<ColumnType>),
}

#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Source {
    Values(Vec<Row>),
    /// A question, and for each of the table's columns where its value comes from.
    Select {
        question: String,
        fill: Vec<Fill>,
    },
    /// A question of any other form, a set operation or VALUES with a WITH or sorted or cut, and
    /// for each of the table's columns where its value comes from: each column typed as the
    /// question types it, a column of NULLs among them.
    Query {
        question: String,
        fill: Vec<Fill>,
    },
    /// Rows given as VALUES, each cell a literal or the column's DEFAULT.
    Filled(Vec<Vec<Fill>>),
    /// Rows given as VALUES, a cell of one at least an expression: each row's cells, and the
    /// question that computes the row, asked once for it. Its columns are the row's expressions,
    /// and where the statement calls the sequence functions its DEFAULTs drawing a sequence, in the
    /// order 18.6 computes them: a row of several in the list's order, then the columns it leaves
    /// out; one row alone in the table's.
    Computed(Vec<(Vec<Fill>, Option<String>)>),
}

#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Statement {
    Begin,
    Commit,
    Rollback,
    /// An INSERT into a table, its rows from `source`; `overriding` where OVERRIDING SYSTEM VALUE
    /// gives a GENERATED ALWAYS identity column its value.
    Insert {
        table: usize,
        source: Source,
        overriding: bool,
    },
    /// The question that finds the rows, every column of the table in its order, and the values set.
    Update {
        table: usize,
        find: String,
        sets: Vec<(usize, Datum)>,
    },
    Delete {
        table: usize,
        find: String,
    },
    /// A TRUNCATE: the tables it empties in the order it takes them, the first `named` those it
    /// names and the rest those CASCADE takes with them, and whether it restarts the sequences they
    /// own.
    Truncate {
        tables: Vec<usize>,
        named: usize,
        restart: bool,
    },
    /// An INSERT, UPDATE or DELETE that returns rows of what it changed: the write, the name its
    /// table is read by, and its RETURNING list, read over the rows changed, each with its values
    /// before (`old`) and after (`new`) as PostgreSQL 18 reads them.
    Returning {
        write: Box<Statement>,
        alias: String,
        items: Vec<sqlparser::ast::SelectItem>,
    },
    /// An INSERT … ON CONFLICT: the INSERT, the name its table is read by, the orders a proposed row
    /// is looked up on (every unique one where none is named), and DO UPDATE's columns set and its
    /// WHERE, none for DO NOTHING.
    OnConflict {
        insert: Box<Statement>,
        alias: String,
        arbiter: Option<Vec<usize>>,
        update: Option<(Vec<(usize, Fill)>, Option<String>, Vec<String>)>,
    },
    /// A write through a view, as the write to the table under it, and the conditions its new rows
    /// must meet, each with the view whose CHECK OPTION it is.
    Checked {
        write: Box<Statement>,
        checks: Vec<(String, String)>,
    },
    /// A question whose WITH holds writes: each write by the name its WITH query takes, and the
    /// question. Every write finds its rows on the statement's one snapshot, none seeing another's,
    /// the question reading that snapshot and the rows each write returns.
    Writes {
        writes: Vec<(String, Statement)>,
        question: String,
    },
    /// A table, an index or a table's order declared: its DDL, and what it declares.
    Declare {
        ddl: String,
        kind: &'static str,
    },
    /// An UPDATE: the question that finds the rows, every column of the table in its order and
    /// after them each value an expression sets, and each column set, to a value written out, to
    /// its DEFAULT, or to the finder's answer after the row's columns.
    Set {
        table: usize,
        find: String,
        sets: Vec<(usize, Fill)>,
    },
    /// SET CONSTRAINTS: the foreign keys named, or ALL where none are, deferred to the commit or
    /// checked at each statement's end until the transaction ends.
    Constraints {
        names: Option<Vec<String>>,
        deferred: bool,
    },
    /// A setting set to the value the snail answers under, which changes nothing: its name.
    Setting {
        name: String,
    },
    /// What a transaction runs as, its isolation level, READ ONLY or READ WRITE, DEFERRABLE or not:
    /// named by the BEGIN or START TRANSACTION that begins it, by SET TRANSACTION for the transaction
    /// begun, or by SET SESSION CHARACTERISTICS AS TRANSACTION for the transactions after.
    Isolation {
        modes: Modes,
        at: Isolated,
    },
    /// A question asked among a writer's statements: in a transaction, it reads the transaction's own
    /// rows; with a locking clause, it locks the rows it returns.
    Question {
        question: String,
    },
    /// A statement of the session's own: a savepoint's, an end that chains the next transaction,
    /// LOCK TABLE, a setting's, a prepared statement's, a cursor's, COPY or EXPLAIN.
    Session(super::session::Said),
}

/// The isolation levels the snail runs: READ COMMITTED, which PostgreSQL also runs READ UNCOMMITTED
/// as and holds as a level of its own, REPEATABLE READ and SERIALIZABLE.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Isolation {
    ReadUncommitted,
    #[default]
    ReadCommitted,
    RepeatableRead,
    Serializable,
}

/// What a statement names of a transaction's modes, each the last it names.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Modes {
    pub level: Option<Isolation>,
    pub read_only: Option<bool>,
    pub deferrable: Option<bool>,
}

/// Where an isolation level is named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Isolated {
    Begin,
    Transaction,
    Session,
}

/// What a transaction runs as.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Mode {
    level: Isolation,
    read_only: bool,
    deferrable: bool,
}

impl Mode {
    fn with(mut self, modes: Modes) -> Mode {
        self.level = modes.level.unwrap_or(self.level);
        self.read_only = modes.read_only.unwrap_or(self.read_only);
        self.deferrable = modes.deferrable.unwrap_or(self.deferrable);
        self
    }
}

/// What a writer's transactions run as: the session's, the transaction's, and whether a statement
/// of the transaction has read, as PostgreSQL's first snapshot of a transaction is taken; and the
/// session's when the transaction began, which a ROLLBACK puts back.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Levels {
    session: Mode,
    transaction: Mode,
    read: bool,
    session_at_begin: Mode,
}

impl Levels {
    /// A transaction begun, as named or else as the session's.
    pub(crate) fn begin(&mut self, modes: Modes) {
        self.transaction = self.session.with(modes);
        self.read = false;
        self.session_at_begin = self.session;
    }

    /// A statement of the transaction that reads, or writes.
    pub(crate) fn read(&mut self) {
        self.read = true;
    }

    /// Modes named outside BEGIN, `begun` whether a transaction is: SET TRANSACTION's, which outside
    /// a transaction does nothing, and inside one, after its first read, changes neither its level
    /// nor READ ONLY to READ WRITE, and takes no [NOT] DEFERRABLE; or SET SESSION CHARACTERISTICS's.
    /// In a savepoint, `sub`, as in a subtransaction of PostgreSQL's, neither the level nor [NOT]
    /// DEFERRABLE is set, nor READ WRITE in a transaction READ ONLY.
    pub(crate) fn set(&mut self, modes: Modes, at: Isolated, begun: bool, sub: bool) -> Result<()> {
        match at {
            Isolated::Transaction if begun => {
                let level = modes.level.is_some_and(|l| l != self.transaction.level);
                if level && !self.read && sub {
                    return Err(Error::new(
                        "SET TRANSACTION ISOLATION LEVEL must not be called in a subtransaction",
                    ));
                }
                if modes.deferrable.is_some() && sub {
                    return Err(Error::new(
                        "SET TRANSACTION [NOT] DEFERRABLE cannot be called within a subtransaction",
                    ));
                }
                if modes.read_only == Some(false) && self.transaction.read_only && sub {
                    return Err(Error::new(
                        "cannot set transaction read-write mode inside a read-only transaction",
                    ));
                }
                if self.read {
                    if level {
                        return Err(Error::new(
                            "SET TRANSACTION ISOLATION LEVEL must be called before any query",
                        ));
                    }
                    if modes.read_only == Some(false) && self.transaction.read_only {
                        return Err(Error::new(
                            "transaction read-write mode must be set before any query",
                        ));
                    }
                    if modes.deferrable.is_some() {
                        return Err(Error::new(
                            "SET TRANSACTION [NOT] DEFERRABLE must be called before any query",
                        ));
                    }
                }
                self.transaction = self.transaction.with(modes);
            }
            Isolated::Session => self.session = self.session.with(modes),
            _ => {}
        }
        Ok(())
    }

    fn of(&self, begun: bool) -> Mode {
        match begun {
            true => self.transaction,
            false => self.session,
        }
    }

    /// Whether a statement reads one snapshot for its transaction's life, as REPEATABLE READ and
    /// SERIALIZABLE do: in a transaction, at the transaction's level; alone, at the session's.
    pub(crate) fn repeatable(&self, begun: bool) -> bool {
        matches!(
            self.of(begun).level,
            Isolation::RepeatableRead | Isolation::Serializable
        )
    }

    /// Whether a statement runs at SERIALIZABLE.
    pub(crate) fn serializable(&self, begun: bool) -> bool {
        self.of(begun).level == Isolation::Serializable
    }

    /// Whether a statement runs READ ONLY.
    pub(crate) fn read_only(&self, begun: bool) -> bool {
        self.of(begun).read_only
    }

    /// Whether a statement runs DEFERRABLE.
    pub(crate) fn deferrable(&self, begun: bool) -> bool {
        self.of(begun).deferrable
    }

    /// The transaction ended: committed, or rolled back, its SET SESSION undone.
    pub(crate) fn end(&mut self, committed: bool) {
        if !committed {
            self.session = self.session_at_begin;
        }
    }

    /// The modes as a savepoint kept them, put back: what SET TRANSACTION and SET SESSION
    /// CHARACTERISTICS named since is undone, and the transaction's first read stays taken.
    pub(crate) fn back_to(&mut self, kept: &Levels) {
        self.session = kept.session;
        self.transaction = kept.transaction;
    }

    /// RESET ALL: the session's modes back at their defaults.
    pub(crate) fn reset_session(&mut self) {
        self.session = Mode::default();
    }

    /// The modes the transaction under way runs as, as BEGIN would name them: what COMMIT AND
    /// CHAIN and ROLLBACK AND CHAIN begin the next with.
    pub(crate) fn chained(&self) -> Modes {
        Modes {
            level: Some(self.transaction.level),
            read_only: Some(self.transaction.read_only),
            deferrable: Some(self.transaction.deferrable),
        }
    }

    /// What `SHOW` gives for the transaction's modes and the session's defaults, by the names
    /// PostgreSQL's settings take: none for any other name.
    pub(crate) fn shown(&self, name: &str, begun: bool) -> Option<&'static str> {
        let level = |l: Isolation| match l {
            Isolation::ReadUncommitted => "read uncommitted",
            Isolation::ReadCommitted => "read committed",
            Isolation::RepeatableRead => "repeatable read",
            Isolation::Serializable => "serializable",
        };
        let truth = |b: bool| if b { "on" } else { "off" };
        let now = self.of(begun);
        Some(match name {
            "transaction_isolation" => level(now.level),
            "transaction_read_only" => truth(now.read_only),
            "transaction_deferrable" => truth(now.deferrable),
            "default_transaction_isolation" => level(self.session.level),
            "default_transaction_read_only" => truth(self.session.read_only),
            "default_transaction_deferrable" => truth(self.session.deferrable),
            _ => return None,
        })
    }
}

impl Statement {
    pub fn kind(&self) -> &'static str {
        match self {
            Statement::Begin => "BEGIN",
            Statement::Isolation {
                at: Isolated::Begin,
                ..
            } => "BEGIN",
            Statement::Isolation { .. } => "SET",
            Statement::Commit => "COMMIT",
            Statement::Rollback => "ROLLBACK",
            Statement::Insert { .. } => "INSERT",
            Statement::Update { .. } => "UPDATE",
            Statement::Delete { .. } => "DELETE",
            Statement::Truncate { .. } => "TRUNCATE TABLE",
            Statement::Declare { kind, .. } => kind,
            Statement::Set { .. } => "UPDATE",
            Statement::Constraints { .. } => "SET CONSTRAINTS",
            Statement::Setting { .. } => "SET",
            Statement::Question { .. } => "SELECT",
            Statement::Session(s) => s.kind(),
            Statement::Returning { write, .. } => write.kind(),
            Statement::Writes { .. } => "SELECT",
            Statement::OnConflict { .. } => "INSERT",
            Statement::Checked { write, .. } => write.kind(),
        }
    }

    /// The write itself, its RETURNING and its ON CONFLICT taken off; any other statement as it is.
    pub fn written(&self) -> &Statement {
        match self {
            Statement::Returning { write, .. } | Statement::Checked { write, .. } => write.written(),
            Statement::OnConflict { insert, .. } => insert,
            st => st,
        }
    }

    /// `written`, to be changed.
    fn written_mut(&mut self) -> &mut Statement {
        match self {
            Statement::Returning { write, .. } | Statement::Checked { write, .. } => {
                write.written_mut()
            }
            Statement::OnConflict { insert, .. } => insert,
            st => st,
        }
    }
}

/// The BEGIN that begins a transaction of `modes`.
pub(crate) fn begin_text(modes: Modes) -> String {
    let level = match modes.level.unwrap_or_default() {
        Isolation::ReadUncommitted => "READ UNCOMMITTED",
        Isolation::ReadCommitted => "READ COMMITTED",
        Isolation::RepeatableRead => "REPEATABLE READ",
        Isolation::Serializable => "SERIALIZABLE",
    };
    let rw = match modes.read_only {
        Some(true) => "READ ONLY",
        _ => "READ WRITE",
    };
    let deferrable = match modes.deferrable {
        Some(true) => "DEFERRABLE",
        _ => "NOT DEFERRABLE",
    };
    format!("BEGIN ISOLATION LEVEL {level}, {rw}, {deferrable}")
}

fn refused(what: &str) -> Error {
    Error::new(format!("{what} is not written"))
}

/// BEGIN, START TRANSACTION, SET TRANSACTION and SET SESSION CHARACTERISTICS with their modes, read
/// off their words as PostgreSQL's grammar takes them, sqlparser reading no [NOT] DEFERRABLE: none
/// where the words are no such statement.
fn transaction_statement(tokens: &[sqlparser::tokenizer::Token]) -> Result<Option<Statement>> {
    use sqlparser::tokenizer::Token;
    let mut words = tokens
        .iter()
        .filter(|t| !matches!(t, Token::Whitespace(_)))
        .peekable();
    let keyword = |t: Option<&&Token>| match t.copied() {
        Some(Token::Word(w)) if w.quote_style.is_none() => w.value.to_uppercase(),
        _ => String::new(),
    };
    let at = match keyword(words.peek()).as_str() {
        "BEGIN" => {
            words.next();
            if matches!(keyword(words.peek()).as_str(), "WORK" | "TRANSACTION") {
                words.next();
            }
            Isolated::Begin
        }
        "START" => {
            words.next();
            if keyword(words.peek()) != "TRANSACTION" {
                return Ok(None);
            }
            words.next();
            Isolated::Begin
        }
        "SET" => {
            words.next();
            if matches!(keyword(words.peek()).as_str(), "LOCAL" | "SESSION") {
                let mut after = words.clone();
                after.next();
                if matches!(keyword(after.peek()).as_str(), "TRANSACTION" | "SESSION") {
                    words = after;
                }
            }
            match keyword(words.peek()).as_str() {
                "TRANSACTION" => {
                    words.next();
                    if keyword(words.peek()) == "SNAPSHOT" {
                        return Ok(None);
                    }
                    Isolated::Transaction
                }
                "SESSION" => {
                    words.next();
                    if keyword(words.peek()) != "CHARACTERISTICS" {
                        return Ok(None);
                    }
                    words.next();
                    for w in ["AS", "TRANSACTION"] {
                        if keyword(words.peek()) != w {
                            return Ok(None);
                        }
                        words.next();
                    }
                    Isolated::Session
                }
                _ => return Ok(None),
            }
        }
        _ => return Ok(None),
    };
    let syntax = |t: Option<&Token>| {
        Error::new(match t {
            Some(t) => format!("syntax error at or near \"{t}\""),
            None => "syntax error at end of input".to_string(),
        })
    };
    let mut modes = Modes::default();
    let mut any = false;
    loop {
        let mut t = words.next();
        match t {
            None | Some(Token::EOF) => break,
            Some(Token::SemiColon) => {
                if words.any(|t| !matches!(t, Token::EOF)) {
                    return Err(Error::new("one statement at a time"));
                }
                break;
            }
            Some(Token::Comma) if any => t = words.next(),
            _ => {}
        }
        read_mode(t, &mut words, &mut modes, &syntax)?;
        any = true;
    }
    if !any && at != Isolated::Begin {
        return Err(syntax(None));
    }
    Ok(Some(match (any, at) {
        (false, _) => Statement::Begin,
        (true, at) => Statement::Isolation { modes, at },
    }))
}

/// One of a transaction's modes, its first word `first`.
fn read_mode<'a>(
    first: Option<&'a sqlparser::tokenizer::Token>,
    words: &mut (impl Iterator<Item = &'a sqlparser::tokenizer::Token> + Clone),
    modes: &mut Modes,
    syntax: &dyn Fn(Option<&sqlparser::tokenizer::Token>) -> Error,
) -> Result<()> {
    use sqlparser::tokenizer::Token;
    let keyword = |t: Option<&Token>| match t {
        Some(Token::Word(w)) if w.quote_style.is_none() => w.value.to_uppercase(),
        _ => String::new(),
    };
    match keyword(first).as_str() {
        "ISOLATION" => {
            let t = words.next();
            if keyword(t) != "LEVEL" {
                return Err(syntax(t));
            }
            let t = words.next();
            modes.level = Some(match keyword(t).as_str() {
                "SERIALIZABLE" => Isolation::Serializable,
                "REPEATABLE" => {
                    let r = words.next();
                    if keyword(r) != "READ" {
                        return Err(syntax(r));
                    }
                    Isolation::RepeatableRead
                }
                "READ" => {
                    let r = words.next();
                    match keyword(r).as_str() {
                        "COMMITTED" => Isolation::ReadCommitted,
                        "UNCOMMITTED" => Isolation::ReadUncommitted,
                        _ => return Err(syntax(r)),
                    }
                }
                _ => return Err(syntax(t)),
            });
        }
        "READ" => {
            let t = words.next();
            modes.read_only = Some(match keyword(t).as_str() {
                "ONLY" => true,
                "WRITE" => false,
                _ => return Err(syntax(t)),
            });
        }
        "DEFERRABLE" => modes.deferrable = Some(true),
        "NOT" => {
            let t = words.next();
            if keyword(t) != "DEFERRABLE" {
                return Err(syntax(t));
            }
            modes.deferrable = Some(false);
        }
        _ => return Err(syntax(first)),
    }
    Ok(())
}

fn table_index(catalog: &Catalog, name: &ObjectName) -> Result<usize> {
    let name = object_name(name);
    catalog
        .table_place(&name)
        .ok_or_else(|| Error::new(format!("relation \"{name}\" does not exist")))
}

fn column_index(table: &Table, name: &ObjectName) -> Result<usize> {
    let last = match name.0.last() {
        Some(ObjectNamePart::Identifier(i)) => ident(i),
        _ => return Err(Error::new(format!("{name} is not a column"))),
    };
    table
        .columns
        .iter()
        .position(|c| c.name == last)
        .ok_or_else(|| Error::new(format!(
            "column \"{last}\" of relation \"{}\" does not exist",
            table.name.rsplit('.').next().unwrap_or(&table.name)
        )))
}

/// A geometric literal cast to another geometric type inside its cast to `to`, cast as PostgreSQL
/// casts it, `CAST(CAST('(0,0),(1,1)' AS box) AS polygon)` a box's polygon; none where every cast
/// names `to`. Refused where a cast names a type no geometric value is cast to.
fn geo_cast_through(e: &Expr, to: crate::geo::GeoKind) -> Result<Option<crate::geo::Geo>> {
    let mut kinds = Vec::new();
    let mut x = e;
    loop {
        match x {
            Expr::Nested(inner) => x = inner,
            Expr::Cast {
                expr, data_type, ..
            } => {
                let name = data_type.to_string().to_lowercase();
                let name = name.strip_prefix("pg_catalog.").unwrap_or(&name);
                kinds.push(crate::geo::GeoKind::of_name(name).ok_or_else(|| {
                    Error::new(format!(
                        "{e}: a cast to {name} is not a value of {}",
                        to.name()
                    ))
                })?);
                x = expr;
            }
            _ => break,
        }
    }
    if kinds.iter().all(|&k| k == to) {
        return Ok(None);
    }
    let mut g = crate::geo::geo_in(*kinds.last().unwrap_or(&to), &text_literal(x)?)?;
    for &k in kinds.iter().rev().skip(1).chain(std::iter::once(&to)) {
        g = crate::geo::geo_cast(&g, k).ok_or_else(|| {
            Error::new(format!(
                "cannot cast type {} to {}",
                g.kind().name(),
                k.name()
            ))
        })??;
    }
    Ok(Some(g))
}

/// A literal written with its casts, read as PostgreSQL reads it: by the innermost cast's type, cast
/// outward by each in turn, then assigned to column `c` from the outermost cast's type. None where
/// it has no cast, or where every cast names the column's own type and that type cuts nothing a
/// cast would cut, so that the column's input reads it alike.
fn cast_through(e: &Expr, table: &Table, c: usize) -> Result<Option<Datum>> {
    let col = &table.columns[c];
    let own = |dt: &sqlparser::ast::DataType| {
        let name = dt.to_string().to_lowercase();
        crate::catalog::held_type(dt).is_ok_and(|ty| ty.with_monetary(table.monetary) == col.ty)
            || col.domain.as_deref() == Some(name.as_str())
            || (matches!(col.ty, ColumnType::Composed(_)) && col.ty.pg_name() == name)
    };
    let mut outermost = None;
    let mut every_own = true;
    let mut x = e;
    loop {
        match x {
            Expr::Nested(inner) => x = inner,
            // A minus sign before a cast negates the value the cast gives.
            Expr::UnaryOp {
                op: UnaryOperator::Minus,
                expr,
            } => {
                every_own = false;
                x = expr;
            }
            Expr::Cast {
                expr, data_type, ..
            } => {
                outermost.get_or_insert(data_type);
                every_own &= own(data_type);
                x = expr;
            }
            _ => break,
        }
    }
    let Some(to) = outermost else {
        return Ok(None);
    };
    let cuts = matches!(
        col.ty,
        ColumnType::Text(Some(_))
            | ColumnType::Bpchar(Some(_))
            | ColumnType::Bit(_)
            | ColumnType::Varbit(Some(_))
    );
    if every_own && !cuts {
        return Ok(None);
    }
    let v = super::pipeline::eval_on(
        e,
        &[],
        &[],
        table.release,
        &super::pipeline::Casings::under(table),
    )?;
    let held = crate::catalog::held_type(to)
        .ok()
        .or_else(|| crate::composed::resolve(to));
    let Some(from) = held.map(|ty| ty.with_monetary(table.monetary)) else {
        return super::fill::assign_value(v, col.ty, &col.name).map(Some);
    };
    if !crate::catalog::assignable(from, col.ty) {
        // An array is assigned element by element, each by its element's assignment: read from its
        // text by the column's input.
        if elements_assignable(from, col.ty) {
            return match v.text() {
                Some(t) => crate::composed::scalar_in(col.ty, &t).map(Some),
                None => Ok(Some(Datum::Null)),
            };
        }
        return Err(Error::new(format!(
            "column \"{}\" is of type {} but expression is of type {}{NOT_ASSIGNED}",
            col.name,
            super::typed::type_name(col.ty),
            super::typed::type_name(from)
        )));
    }
    let d = super::fill::assign_value(v, from, &col.name)?;
    super::fill::assign(d, from, col.ty, &col.name).map(Some)
}

/// Whether two array types' elements, or theirs in turn, are assigned one to the other.
fn elements_assignable(from: ColumnType, to: ColumnType) -> bool {
    if crate::composed::is_vector(to) {
        return false;
    }
    let element = |ty: ColumnType| match ty {
        ColumnType::Composed(r) => match r.def() {
            crate::composed::Composed::Array { element, .. }
            | crate::composed::Composed::Vector { element } => Some(*element),
            _ => None,
        },
        _ => None,
    };
    match (element(from), element(to)) {
        (Some(a), Some(b)) => crate::catalog::assignable(a, b) || elements_assignable(a, b),
        _ => false,
    }
}

/// An expression with its casts taken off.
fn uncast(e: &Expr) -> &Expr {
    match e {
        Expr::Cast { expr, .. } | Expr::Nested(expr) => uncast(expr),
        other => other,
    }
}

/// Whether an expression is the keyword DEFAULT, in parentheses or not, which takes the column's
/// DEFAULT.
fn is_default(e: &Expr) -> bool {
    match e {
        Expr::Nested(x) => is_default(x),
        Expr::Identifier(i) => i.quote_style.is_none() && i.value.eq_ignore_ascii_case("default"),
        _ => false,
    }
}

/// Whether an expression is a literal, a value written out.
pub(crate) fn is_literal(e: &Expr) -> bool {
    match uncast(e) {
        Expr::Value(_) => true,
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr,
        } => is_literal(expr),
        _ => false,
    }
}

/// A number written out, a minus sign before it or not, as its text.
pub(crate) fn number_text(e: &Expr) -> Option<String> {
    match e {
        Expr::Value(v) => match &v.value {
            Value::Number(s, _) => Some(s.clone()),
            _ => None,
        },
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr,
        } => number_text(expr).map(|s| format!("-{s}")),
        Expr::Nested(x) => number_text(x),
        _ => None,
    }
}

/// A number written out as PostgreSQL types it: an integer, a bigint past an integer's range, a
/// numeric where it has a point or an exponent or passes a bigint's range; with its value.
pub(super) fn number_datum(e: &Expr) -> Option<(Datum, ColumnType)> {
    let text = match e {
        Expr::Value(v) => match &v.value {
            Value::Number(s, _) => s.clone(),
            _ => return None,
        },
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr,
        } => match expr.as_ref() {
            Expr::Value(v) => match &v.value {
                Value::Number(s, _) => format!("-{s}"),
                _ => return None,
            },
            _ => return None,
        },
        Expr::Nested(x) => return number_datum(x),
        _ => return None,
    };
    if let Ok(v) = text.parse::<i64>() {
        return Some((
            Datum::Int(v),
            if i32::try_from(v).is_ok() {
                ColumnType::Int4
            } else {
                ColumnType::Int8
            },
        ));
    }
    let n = crate::numeric::Numeric::parse(&text).ok()?;
    Some((Datum::Text(n.to_string()), ColumnType::NumericText(None)))
}

/// A number written out, or a quoted literal, as the text a numeric's input reads.
pub(crate) fn numeric_literal_text(e: &Expr) -> Option<String> {
    match e {
        Expr::Value(v) => match &v.value {
            Value::Number(s, _) | Value::SingleQuotedString(s) => Some(s.clone()),
            _ => None,
        },
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr,
        } => match expr.as_ref() {
            Expr::Value(v) => match &v.value {
                Value::Number(s, _) => Some(format!("-{s}")),
                _ => None,
            },
            _ => None,
        },
        Expr::Nested(x) => numeric_literal_text(x),
        _ => None,
    }
}

/// A literal cell of an INSERT as a value of column `c`; none where the column's type does not
/// read it as written (a number given to a text column, a value of another type cast, an array or
/// a row built of expressions), which 18.6 types alone and assigns to the column, as the snail
/// computes an expression.
fn literal_cell(e: &Expr, table: &Table, c: usize) -> Result<Option<Datum>> {
    match datum(e, table, c) {
        Ok(d) => Ok(Some(d)),
        Err(err) if err.0.contains(" is not a value of ") => Ok(None),
        Err(err) => Err(err),
    }
}

/// A literal as a value of column `c`.
pub fn datum(e: &Expr, table: &Table, c: usize) -> Result<Datum> {
    if let ColumnType::Geometric(k) = table.columns[c].ty {
        if let Some(g) = geo_cast_through(e, k)? {
            return Ok(Datum::Bytes(crate::geo::geo_bytes(&g)));
        }
    } else if let Some(d) = cast_through(e, table, c)? {
        return Ok(d);
    }
    let e = uncast(e);
    if let Expr::Value(v) = e {
        if matches!(v.value, Value::Null) {
            return Ok(Datum::Null);
        }
    }
    let col = &table.columns[c];
    let wrong = || Error::new(format!("{e} is not a value of {}.{}", table.name, col.name));
    Ok(match col.ty {
        ty @ ColumnType::Composed(_) => crate::composed::literal(ty, e)?,
        ColumnType::Boolean => Datum::Int(truth_literal(e).map_err(|_| wrong())?),
        ColumnType::Int2 | ColumnType::Int4 | ColumnType::Int8 => {
            // A quoted literal is read by the integer's input.
            let quoted = text_literal(e)
                .ok()
                .map(|s| crate::composed::int_in(&s, col.ty.integer_bits()))
                .transpose()?;
            let (lo, hi, name) = match col.ty {
                ColumnType::Int2 => (i64::from(i16::MIN), i64::from(i16::MAX), "smallint"),
                ColumnType::Int4 => (i64::from(i32::MIN), i64::from(i32::MAX), "integer"),
                _ => (i64::MIN, i64::MAX, "bigint"),
            };
            // A number is cast to the column as its assignment casts it: an integer past the
            // column's range, or a numeric (a point, an exponent, past a bigint) rounded half away
            // from zero, refused as `smallint out of range` and the like.
            let v = match quoted.or_else(|| number(e)) {
                Some(v) => v,
                None => crate::numeric::Numeric::parse(&number_text(e).ok_or_else(wrong)?)
                    .map_err(|_| wrong())?
                    .to_integer(lo, hi, name)?,
            };
            if v < lo || v > hi {
                return Err(Error::new(format!("{name} out of range")));
            }
            Datum::Int(v)
        }
        ColumnType::Timestamptz => Datum::Int(instant(&text_literal(e).map_err(|_| wrong())?)?),
        ColumnType::TimestamptzRounded(p) => Datum::Int(crate::times::timestamptz_in(
            &text_literal(e).map_err(|_| wrong())?,
            Some(u32::from(p)),
            crate::scalars::transaction_clock(),
        )?),
        ColumnType::Interval { range, precision } => Datum::Interval(crate::times::interval_in(
            &text_literal(e).map_err(|_| wrong())?,
            range,
            precision.map(u32::from),
        )?),
        ColumnType::Uuid => Datum::Wide(crate::scalars::uuid_parse(
            &text_literal(e).map_err(|_| wrong())?,
        )?),
        ColumnType::Float4 | ColumnType::Float8 => {
            let wide = col.ty == ColumnType::Float8;
            let text = match text_literal(e) {
                Ok(s) => s,
                // A number past a bigint, or with a point or an exponent, is a numeric, cast to a
                // float through its text as numeric_float4 and numeric_float8 cast it.
                Err(_) => {
                    let t = number_text(e).ok_or_else(wrong)?;
                    match number(e) {
                        Some(_) => t,
                        None => crate::numeric::Numeric::parse(&t).map_or(t, |n| n.to_string()),
                    }
                }
            };
            let bits = crate::scalars::float_parse(&text, wide)?;
            if wide {
                Datum::Float8(bits)
            } else {
                Datum::Float4(bits as u32)
            }
        }
        ty @ (ColumnType::Oid
        | ColumnType::Reg(..)
        | ColumnType::Oid8
        | ColumnType::Xid
        | ColumnType::Cid
        | ColumnType::Xid8
        | ColumnType::PgLsn
        | ColumnType::Char
        | ColumnType::Money(_)
        | ColumnType::Macaddr
        | ColumnType::Macaddr8
        | ColumnType::Tid
        | ColumnType::Date
        | ColumnType::Time(_)
        | ColumnType::Timetz(_)
        | ColumnType::Timestamp(_)) => match text_literal(e) {
            Ok(s) => Datum::Int(crate::scalars::scalar_parse(ty, &s)?),
            Err(_) => {
                let (d, from) = number_datum(e).ok_or_else(wrong)?;
                super::fill::assign(d, from, ty, &col.name)?
            }
        },
        // A literal is held to its column's length as PostgreSQL plans the statement, before any
        // DEFAULT draws a value: its excess taken off where it is only spaces, else refused.
        ColumnType::Text(n) => super::fill::assign(
            Datum::Text(text_literal(e).map_err(|_| wrong())?),
            ColumnType::Text(None),
            ColumnType::Text(n),
            &col.name,
        )?,
        ColumnType::Bytes => Datum::Bytes(crate::strings::bytea_in(
            &text_literal(e).map_err(|_| wrong())?,
        )?),
        // A literal is read by its type's input, under the column's modifier: a bpchar padded to its
        // length or its excess blanks taken off, a name cut to 63 bytes, a bit string held to its
        // length.
        ColumnType::Bpchar(n) => Datum::Text(crate::strings::bpchar_in(
            &text_literal(e).map_err(|_| wrong())?,
            n,
            false,
        )?),
        ColumnType::Name => Datum::Text(crate::strings::name_in(
            &text_literal(e).map_err(|_| wrong())?,
        )),
        ColumnType::Bit(n) => Datum::Bytes(crate::strings::bits_parse(
            &super::question::bit_literal(e)
                .map_or_else(|| text_literal(e), Ok)
                .map_err(|_| wrong())?,
            Some(n),
            false,
        )?),
        ColumnType::Varbit(n) => Datum::Bytes(crate::strings::bits_parse(
            &super::question::bit_literal(e)
                .map_or_else(|| text_literal(e), Ok)
                .map_err(|_| wrong())?,
            n,
            true,
        )?),
        ty @ (ColumnType::Numeric { .. } | ColumnType::NumericText(_)) => {
            let text = numeric_literal_text(e).ok_or_else(wrong)?;
            super::fill::numeric_datum(crate::numeric::Numeric::parse(&text)?, ty)?
        }
        // A literal is read by its type's input into the text the snail holds.
        ColumnType::Textual(t) => Datum::Text(crate::textual::text_in(
            t,
            &text_literal(e).map_err(|_| wrong())?,
        )?),
        ColumnType::Internal(t) => return Err(t.refusal()),
        ColumnType::Geometric(k) => Datum::Bytes(crate::geo::geo_bytes(&crate::geo::geo_in(
            k,
            &text_literal(e).map_err(|_| wrong())?,
        )?)),
    })
}

/// The question that finds a table's rows, every column it stores in the table's order; where
/// blocks of that order may share a key, the row's ctid after them, which names the one block of
/// the run that holds it.
fn finder(table: &Table, relation: &dyn std::fmt::Display, selection: Option<&Expr>) -> String {
    // Its stored columns: a virtual one is computed again from them.
    let columns = table
        .columns
        .iter()
        .filter(|c| !c.is_virtual())
        .map(|c| format!("\"{}\"", c.name.replace('"', "\"\"")))
        .chain(super::change::shares_blocks(table).then(|| "ctid".to_string()))
        .collect::<Vec<_>>()
        .join(", ");
    match selection {
        Some(w) => format!("SELECT {columns} FROM {relation} WHERE {}", super::image::written(w)),
        None => format!("SELECT {columns} FROM {relation}"),
    }
}

/// The question that finds every row of a table, as `finder` writes it, the table named by its
/// schema.
pub(super) fn every_row(table: &Table) -> String {
    finder(table, &crate::path::spelled(&table.name), None)
}

/// An UPDATE or a DELETE under a WITH of questions alone, written with that WITH on each part of
/// it that reads the WITH's queries: each outermost subquery of its WHERE, its values set and its
/// RETURNING given the WITH as its own, and each relation of its FROM or USING that names one of
/// the WITH's queries read as that query under the WITH, by the name it went by, as 18.6 reads each
/// in the scope it stands in. None where the WITH writes, or where its body is no UPDATE or DELETE.
fn with_on_a_write(q: &Query) -> Option<String> {
    use sqlparser::ast::{visit_relations, TableFactor, VisitMut, VisitorMut};
    use std::ops::ControlFlow;
    let with = q.with.as_ref()?;
    if with.cte_tables.iter().any(|c| writes_query(&c.query)) {
        return None;
    }
    let names: Vec<String> = with.cte_tables.iter().map(|c| ident(&c.alias.name)).collect();
    let named = |r: &sqlparser::ast::ObjectName| match r.0.as_slice() {
        [n] => n.as_ident().map(ident).filter(|n| names.contains(n)),
        _ => None,
    };
    // Each outermost subquery that reads a query of the WITH, given the WITH as its own.
    struct Given<'w> {
        with: &'w sqlparser::ast::With,
        reads: &'w dyn Fn(&Query) -> bool,
        depth: usize,
    }
    impl VisitorMut for Given<'_> {
        type Break = ();
        fn pre_visit_query(&mut self, q: &mut Query) -> ControlFlow<()> {
            if self.depth == 0 && (self.reads)(q) {
                let mut w = self.with.clone();
                if let Some(own) = q.with.take() {
                    w.recursive |= own.recursive;
                    w.cte_tables.extend(own.cte_tables);
                }
                q.with = Some(w);
            }
            self.depth += 1;
            ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _: &mut Query) -> ControlFlow<()> {
            self.depth -= 1;
            ControlFlow::Continue(())
        }
    }
    let reads = |q: &Query| {
        visit_relations(q, |r| match named(r).is_some() {
            true => ControlFlow::Break(()),
            false => ControlFlow::Continue(()),
        })
        .is_break()
    };
    // A relation of FROM or USING naming a query of the WITH: that query under the WITH.
    let derived = |t: &mut TableFactor| -> Option<()> {
        let TableFactor::Table {
            name, alias, args: None, ..
        } = t
        else {
            return None;
        };
        let n = named(name)?;
        let by = match alias {
            Some(a) => a.to_string().trim_start_matches("AS ").to_string(),
            None => super::relations::quote(&n),
        };
        let text = format!(
            "SELECT * FROM ({with} SELECT * FROM {}) AS {by}",
            super::relations::quote(&n)
        );
        let parsed = super::image::parse_sql(&text).ok()?;
        let [Sql::Query(read)] = parsed.as_slice() else {
            return None;
        };
        let SetExpr::Select(s) = read.body.as_ref() else {
            return None;
        };
        *t = s.from.first()?.relation.clone();
        Some(())
    };
    let mut body = (*q.body).clone();
    let mut given = Given {
        with,
        reads: &reads,
        depth: 0,
    };
    let mut froms: Vec<&mut sqlparser::ast::TableWithJoins> = Vec::new();
    match &mut body {
        SetExpr::Update(Sql::Update(u)) => {
            let _ = u.selection.visit(&mut given);
            for a in &mut u.assignments {
                let _ = a.value.visit(&mut given);
            }
            let _ = u.returning.visit(&mut given);
            if let Some(
                sqlparser::ast::UpdateTableFromKind::BeforeSet(f)
                | sqlparser::ast::UpdateTableFromKind::AfterSet(f),
            ) = u.from.as_mut()
            {
                froms.extend(f.iter_mut());
            }
        }
        SetExpr::Delete(Sql::Delete(d)) => {
            let _ = d.selection.visit(&mut given);
            let _ = d.returning.visit(&mut given);
            froms.extend(d.using.iter_mut().flatten());
        }
        _ => return None,
    }
    for t in froms {
        if derived(&mut t.relation).is_none() {
            let _ = t.relation.visit(&mut given);
        }
        for j in &mut t.joins {
            if derived(&mut j.relation).is_none() {
                let _ = j.relation.visit(&mut given);
            }
            let _ = j.join_operator.visit(&mut given);
        }
    }
    Some(super::image::written(&body))
}

/// An INSERT under a WITH of questions alone, written with that WITH on each part of it that reads
/// the WITH's queries: its own question, a WITH its question has of its own following; where that
/// WITH shares a name or either is RECURSIVE, the question read as a derived table under it, as
/// 18.6 reads each in its own scope; and each subquery of its RETURNING, its ON CONFLICT, and a
/// VALUES list holding DEFAULT (which a question under a WITH may not hold) that reads one, the
/// INSERT then holding none: a query of the WITH that draws is then the one step the statement
/// holds, which each part reads. None where the WITH writes, or where the INSERT has no question.
fn with_on_its_question(q: &Query) -> Option<String> {
    use sqlparser::ast::{visit_relations, VisitMut, VisitorMut};
    use std::ops::ControlFlow;
    let with = q.with.as_ref()?;
    let SetExpr::Insert(Sql::Insert(insert)) = q.body.as_ref() else {
        return None;
    };
    if with.cte_tables.iter().any(|c| writes_query(&c.query)) {
        return None;
    }
    let mut insert = insert.clone();
    let names: Vec<String> = with.cte_tables.iter().map(|c| ident(&c.alias.name)).collect();
    let reads_one = |r: &sqlparser::ast::ObjectName| match r.0.as_slice() {
        [n] => n.as_ident().is_some_and(|i| names.contains(&ident(i))),
        _ => false,
    };
    // Each outermost subquery that reads a query of the WITH, given the WITH as its own.
    struct Given<'w> {
        with: &'w sqlparser::ast::With,
        reads: &'w dyn Fn(&Query) -> bool,
        depth: usize,
        given: usize,
    }
    impl VisitorMut for Given<'_> {
        type Break = ();
        fn pre_visit_query(&mut self, q: &mut Query) -> ControlFlow<()> {
            if self.depth == 0 && (self.reads)(q) {
                let mut w = self.with.clone();
                if let Some(own) = q.with.take() {
                    w.recursive |= own.recursive;
                    w.cte_tables.extend(own.cte_tables);
                }
                q.with = Some(w);
                self.given += 1;
            }
            self.depth += 1;
            ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _: &mut Query) -> ControlFlow<()> {
            self.depth -= 1;
            ControlFlow::Continue(())
        }
    }
    let reads = |q: &Query| {
        visit_relations(q, |r| match reads_one(r) {
            true => ControlFlow::Break(()),
            false => ControlFlow::Continue(()),
        })
        .is_break()
    };
    let mut given = Given {
        with,
        reads: &reads,
        depth: 0,
        given: 0,
    };
    let _ = insert.returning.visit(&mut given);
    let _ = insert.on.visit(&mut given);
    let source = insert.source.as_mut()?;
    let defaults = match source.body.as_ref() {
        SetExpr::Values(v) => v.rows.iter().any(|r| r.content.iter().any(is_default)),
        _ => false,
    };
    if defaults {
        if let SetExpr::Values(v) = source.body.as_mut() {
            for r in &mut v.rows {
                let _ = r.content.visit(&mut given);
            }
        }
    }
    if defaults {
        return Some(super::image::written(&Sql::Insert(insert)));
    }
    let mut merged = with.clone();
    if let Some(own) = &source.with {
        let shared = own.cte_tables.iter().any(|c| names.contains(&ident(&c.alias.name)));
        if shared || own.recursive || with.recursive {
            let wrapped = super::image::parse_sql(&format!("SELECT * FROM ({}) AS \"*SELECT*\"", super::image::written(&**source))).ok()?;
            let [sqlparser::ast::Statement::Query(q)] = wrapped.as_slice() else {
                return None;
            };
            *source = q.clone();
        } else {
            merged.cte_tables.extend(own.cte_tables.iter().cloned());
        }
    }
    source.with = Some(merged);
    Some(super::image::written(&Sql::Insert(insert)))
}

/// Each collation a statement's COLLATEs name looked up as the statement is read, before any row:
/// refused where none is found, a relation its FROM names that is not found refused first where it
/// comes before the COLLATE, as 18.6 reads a WITH, then each FROM item in turn, then the rest.
fn collations_named(catalog: &Catalog, s: &Sql) -> Result<()> {
    let columns = columns_named(catalog, s);
    let Err(e) = collations_in(catalog, &columns, s) else {
        return Ok(());
    };
    let (with, from): (Option<&sqlparser::ast::With>, Vec<&TableWithJoins>) = match s {
        Sql::Query(q) => match q.body.as_ref() {
            SetExpr::Select(sel) => (q.with.as_ref(), sel.from.iter().collect()),
            _ => return Err(e),
        },
        Sql::Update(u) => {
            let after = match &u.from {
                Some(
                    sqlparser::ast::UpdateTableFromKind::BeforeSet(f)
                    | sqlparser::ast::UpdateTableFromKind::AfterSet(f),
                ) => f.iter().collect(),
                None => Vec::new(),
            };
            (None, std::iter::once(&u.table).chain(after).collect())
        }
        Sql::Delete(d) => match &d.from {
            FromTable::WithFromKeyword(f) | FromTable::WithoutKeyword(f) => {
                (None, f.iter().chain(d.using.iter().flatten()).collect())
            }
        },
        _ => return Err(e),
    };
    if with.is_some_and(|w| collations_in(catalog, &columns, w).is_err()) {
        return Err(e);
    }
    let withs: Vec<String> =
        with.iter().flat_map(|w| w.cte_tables.iter().map(|c| ident(&c.alias.name))).collect();
    let missing = |n: &ObjectName| {
        let name = object_name(n);
        !withs.contains(&name)
            && !name.starts_with("information_schema.")
            && !name.starts_with("pg_catalog.")
            && super::sysviews::view_named(&name).is_none()
            && catalog.relation_found(&name).is_none()
    };
    for f in from {
        for (r, on) in std::iter::once((&f.relation, None))
            .chain(f.joins.iter().map(|j| (&j.relation, Some(&j.join_operator))))
        {
            match r {
                TableFactor::Table { name, args: None, .. } if missing(name) => {
                    let n = object_name(name);
                    return Err(Error::coded("42P01", format!("relation \"{n}\" does not exist")));
                }
                r if collations_in(catalog, &columns, r).is_err() => return Err(e),
                _ => {}
            }
            if on.is_some_and(|o| collations_in(catalog, &columns, o).is_err()) {
                return Err(e);
            }
        }
    }
    Err(e)
}

/// The columns of the file's tables a statement's FROM items name at any level, each by its alias or
/// its table's name, a WITH query's name passed over.
fn columns_named(catalog: &Catalog, s: &Sql) -> Vec<super::typed::TypedColumn> {
    use sqlparser::ast::Visitor;
    use std::ops::ControlFlow;
    #[derive(Default)]
    struct Named {
        with: Vec<String>,
        items: Vec<(String, String)>,
    }
    impl Visitor for Named {
        type Break = ();
        fn pre_visit_query(&mut self, q: &Query) -> ControlFlow<()> {
            self.with.extend(q.with.iter().flat_map(|w| &w.cte_tables).map(|c| ident(&c.alias.name)));
            ControlFlow::Continue(())
        }
        fn pre_visit_table_factor(&mut self, t: &TableFactor) -> ControlFlow<()> {
            if let TableFactor::Table { name, alias, args: None, .. } = t {
                let as_named = match alias {
                    Some(a) => ident(&a.name),
                    None => name.0.last().and_then(|p| p.as_ident()).map(ident).unwrap_or_default(),
                };
                self.items.push((object_name(name), as_named));
            }
            ControlFlow::Continue(())
        }
    }
    let mut v = Named::default();
    let _ = sqlparser::ast::Visit::visit(s, &mut v);
    v.items
        .iter()
        .filter(|(n, _)| !v.with.contains(n))
        .filter_map(|(n, q)| Some((catalog.table_named(n)?, q)))
        .flat_map(|(t, q)| t.columns.iter().map(|c| (Some(q.clone()), c.name.clone(), Some(c.ty))))
        .collect()
}

/// The first collation among `s`'s COLLATEs that none is found for, refused. A COLLATE over a type
/// no collation orders, as `columns` type it, is left to its type's refusal.
fn collations_in<V: sqlparser::ast::Visit>(
    catalog: &Catalog,
    columns: &[super::typed::TypedColumn],
    s: &V,
) -> Result<()> {
    let mut out = Ok(());
    let _ = sqlparser::ast::visit_expressions(s, |e| {
        let Expr::Collate { expr, collation } = e else {
            return std::ops::ControlFlow::Continue(());
        };
        let mut typing = super::typed::Typing {
            columns,
            release: catalog.release,
            types: Default::default(),
        };
        if let Ok(Some(t)) = typing.type_of(expr) {
            if !super::collate::collatable(t) {
                return std::ops::ControlFlow::Continue(());
            }
        }
        let parts: Vec<String> = collation
            .0
            .iter()
            .filter_map(|p| match p {
                ObjectNamePart::Identifier(i) => Some(ident(i)),
                _ => None,
            })
            .collect();
        out = catalog.collation_named(&parts);
        match out.is_ok() {
            true => std::ops::ControlFlow::Continue(()),
            false => std::ops::ControlFlow::Break(()),
        }
    });
    out
}

/// Whether a WITH query writes.
pub(crate) fn writes_query(q: &Query) -> bool {
    matches!(
        q.body.as_ref(),
        SetExpr::Insert(_) | SetExpr::Update(_) | SetExpr::Delete(_) | SetExpr::Merge(_)
    )
}

/// A statement whose WITH holding a write stands below its top level, refused as PostgreSQL's
/// analysis refuses it, once every relation it names is found.
pub(crate) fn nested_writes_refused(catalog: &Catalog, sql: &str) -> Result<()> {
    use sqlparser::ast::Visit;
    let lower = sql.to_ascii_lowercase();
    if !lower.contains("with") || !["update", "delete", "insert", "merge"].iter().any(|w| lower.contains(w)) {
        return Ok(());
    }
    let Ok(scanned) = super::spelled::scanned(sql, catalog.release) else {
        return Ok(());
    };
    let Ok(spelled) = super::spelled::spelled(&scanned) else {
        return Ok(());
    };
    let Ok(parsed) = super::image::parse_sql(&spelled) else {
        return Ok(());
    };
    let [statement @ (Sql::Query(_) | Sql::Insert(_) | Sql::Update(_) | Sql::Delete(_) | Sql::Merge(_))] =
        parsed.as_slice()
    else {
        return Ok(());
    };
    struct Nested {
        top: bool,
        withs: Vec<String>,
        below: bool,
    }
    impl sqlparser::ast::Visitor for Nested {
        type Break = ();
        fn pre_visit_query(&mut self, q: &Query) -> std::ops::ControlFlow<()> {
            let top = std::mem::take(&mut self.top);
            if let Some(w) = &q.with {
                self.withs.extend(w.cte_tables.iter().map(|c| ident(&c.alias.name)));
                if !top && w.cte_tables.iter().any(|c| writes_query(&c.query)) {
                    self.below = true;
                }
            }
            std::ops::ControlFlow::Continue(())
        }
    }
    let mut nested = Nested {
        top: matches!(statement, Sql::Query(_)),
        withs: Vec::new(),
        below: false,
    };
    let _ = statement.visit(&mut nested);
    if !nested.below {
        return Ok(());
    }
    // A relation it names that is not found, named first, as analysis looks each up before it.
    let mut missing = None;
    let _ = sqlparser::ast::visit_relations(statement, |n| {
        let name = object_name(n);
        match !nested.withs.contains(&name) && catalog.relation_found(&name).is_none() {
            true => {
                missing = Some(name);
                std::ops::ControlFlow::Break(())
            }
            false => std::ops::ControlFlow::Continue(()),
        }
    });
    if let Some(n) = missing {
        return Err(Error::coded("42P01", format!("relation \"{n}\" does not exist")));
    }
    Err(Error::coded(
        "0A000",
        "WITH clause containing a data-modifying statement must be at the top level",
    ))
}

/// A write's WHERE and RETURNING refused where they call a set-returning function, as PostgreSQL's
/// parser refuses one, in its order.
fn sets_refused_in(selection: Option<&Expr>, items: &Option<Vec<SelectItem>>) -> Result<()> {
    if let Some(w) = selection {
        super::pipeline::sets_refused(w, "WHERE")?;
    }
    for i in items.iter().flatten() {
        if let SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } = i {
            super::pipeline::sets_refused(e, "RETURNING")?;
        }
    }
    Ok(())
}

/// A write that returns rows where it has a RETURNING list, its table read by `alias`.
fn returning(write: Statement, alias: String, items: &Option<Vec<SelectItem>>) -> Statement {
    match items {
        Some(items) => Statement::Returning {
            write: Box::new(write),
            alias,
            items: items.clone(),
        },
        None => write,
    }
}

/// An expression an UPDATE joined with its FROM sets that draws, each column it reads of another
/// relation asked of the finder, after `asked`, and read by the name `change::ASKED` gives its
/// place, so that its draws are made as its row is written; none where it draws nothing, or reads a
/// subquery or relations through the file's functions.
fn drawn_beside(
    catalog: &Catalog,
    table: &Table,
    by: &str,
    e: &str,
    asked: &mut Vec<String>,
) -> Result<Option<String>> {
    let mut e = super::image::parse_expr(e)?;
    let mut found = Vec::new();
    super::pipeline::subqueries_in(&e, &mut found);
    if !super::pipeline::draws(&e)
        || !found.is_empty()
        || super::own::reads_relations(catalog, &e)
    {
        return Ok(None);
    }
    let own = |name: &sqlparser::ast::Ident| table.columns.iter().any(|c| c.name == ident(name));
    let _ = sqlparser::ast::visit_expressions_mut(&mut e, |x| {
        let other = match x {
            Expr::Identifier(i) => !own(i),
            Expr::CompoundIdentifier(parts) if parts.len() >= 2 => {
                ident(&parts[parts.len() - 2]) != by
            }
            _ => false,
        };
        if other {
            let named = Expr::Identifier(sqlparser::ast::Ident::with_quote(
                '"',
                format!("{}{}", super::change::ASKED, asked.len()),
            ));
            asked.push(format!("({})", super::image::written(&std::mem::replace(x, named))));
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
    Ok(Some(super::image::written(&e)))
}

/// The name a write's table is read by: its alias, or its own name without its schema.
fn read_as(t: &TableWithJoins) -> String {
    match &t.relation {
        TableFactor::Table {
            alias: Some(a), ..
        } => ident(&a.name),
        TableFactor::Table { name, .. } => {
            let n = object_name(name);
            n.rsplit('.').next().unwrap_or(&n).to_string()
        }
        _ => String::new(),
    }
}

/// The question that finds a write's rows joined with the relations its FROM or USING lists: every
/// column the table stores, read by the name it reads the table by, then each value `asked`, then
/// the row's ctid, which tells a row the join meets more than once from another holding its values.
fn joined_finder(
    table: &Table,
    relation: &TableWithJoins,
    from: &[TableWithJoins],
    asked: &[String],
    selection: Option<&Expr>,
) -> String {
    let by = format!("\"{}\"", read_as(relation).replace('"', "\"\""));
    let columns = table
        .columns
        .iter()
        .filter(|c| !c.is_virtual())
        .map(|c| format!("{by}.\"{}\"", c.name.replace('"', "\"\"")))
        .chain(asked.iter().cloned())
        .chain(std::iter::once(format!("{by}.ctid")))
        .collect::<Vec<_>>()
        .join(", ");
    let relations = std::iter::once(super::image::written(relation))
        .chain(from.iter().map(super::image::written))
        .collect::<Vec<_>>()
        .join(", ");
    match selection {
        Some(w) => format!("SELECT {columns} FROM {relations} WHERE {}", super::image::written(w)),
        None => format!("SELECT {columns} FROM {relations}"),
    }
}

/// What a finder joined with a FROM or USING asks after its own answers, so that the write's
/// RETURNING reads each relation of them it names: for each, a column named for it (`FROM_READ`
/// and the name the relation goes by), then every column of the relation. A name read alone reads
/// each relation one of whose columns bears it, and each whose columns are not known before any row
/// where no relation's known column bears it.
fn returned_from(
    catalog: &Catalog,
    from: &[TableWithJoins],
    returning: &Option<Vec<SelectItem>>,
) -> Vec<String> {
    use std::ops::ControlFlow;
    let Some(items) = returning else {
        return Vec::new();
    };
    let named = |f: &TableFactor| match f {
        TableFactor::Table { alias: Some(a), .. } | TableFactor::Derived { alias: Some(a), .. } => {
            Some(ident(&a.name))
        }
        TableFactor::Table { name, .. } => object_name(name).rsplit('.').next().map(str::to_string),
        _ => None,
    };
    // A relation's columns as its analyser reads them before any row: a table's or a derived
    // table's, or a call's column definition list; none where they are not known so.
    let columns = |f: &TableFactor| -> Option<Vec<String>> {
        let alone = [TableWithJoins {
            relation: f.clone(),
            joins: Vec::new(),
        }];
        if let Ok(Some(r)) = from_relations(catalog, &[], &alone) {
            return r.into_iter().next().map(|(_, c)| c.into_iter().map(|c| c.0).collect());
        }
        match f {
            TableFactor::Table {
                args: Some(_),
                alias: Some(a),
                ..
            } if !a.columns.is_empty() && a.columns.iter().all(|c| c.data_type.is_some()) => {
                Some(a.columns.iter().map(|c| ident(&c.name)).collect())
            }
            _ => None,
        }
    };
    let relations: Vec<(String, Option<Vec<String>>)> = from
        .iter()
        .flat_map(|t| std::iter::once(&t.relation).chain(t.joins.iter().map(|j| &j.relation)))
        .filter_map(|f| named(f).map(|n| (n, columns(f))))
        .collect();
    let names: Vec<String> = relations.iter().map(|(n, _)| n.clone()).collect();
    let mut alone = Vec::new();
    for item in items {
        if let SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } = item {
            let _ = sqlparser::ast::visit_expressions(e, |x| {
                if let Expr::Identifier(i) = x {
                    alone.push(ident(i));
                }
                ControlFlow::<()>::Continue(())
            });
        }
    }
    let known = |c: &str| {
        relations.iter().any(|(_, k)| k.as_ref().is_some_and(|k| k.iter().any(|k| k == c)))
    };
    let bears = |n: &str| {
        let own = relations.iter().find(|(m, _)| m == n).and_then(|(_, c)| c.as_ref());
        alone.iter().any(|c| match own {
            Some(own) => own.contains(c),
            None => !known(c),
        })
    };
    let reads = |n: &str| {
        bears(n) || items.iter().any(|item| match item {
            SelectItem::Wildcard(_) => true,
            SelectItem::QualifiedWildcard(
                sqlparser::ast::SelectItemQualifiedWildcardKind::ObjectName(o),
                _,
            ) => object_name(o).rsplit('.').next() == Some(n),
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                sqlparser::ast::visit_expressions(e, |x| match x {
                    Expr::CompoundIdentifier(p) if p.len() >= 2 && ident(&p[p.len() - 2]) == n => {
                        ControlFlow::Break(())
                    }
                    Expr::Identifier(i) if ident(i) == n => ControlFlow::Break(()),
                    _ => ControlFlow::Continue(()),
                })
                .is_break()
            }
            _ => false,
        })
    };
    let quoted = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    names
        .iter()
        .filter(|n| reads(n))
        .flat_map(|n| {
            let mark = format!("{}{n}", super::change::FROM_READ);
            [format!("NULL AS {}", quoted(&mark)), format!("{}.*", quoted(n))]
        })
        .collect()
}

/// An INSERT's question that asks, after the items of its row, the relations its RETURNING reads
/// (a MERGE's source, from a column named for it, `FROM_READ`): the question without them, and
/// them; none where it asks none.
fn asked_after(q: &Query) -> (Option<Query>, Vec<SelectItem>) {
    let SetExpr::Select(s) = q.body.as_ref() else {
        return (None, Vec::new());
    };
    let marked = s.projection.iter().position(|p| {
        matches!(p, SelectItem::ExprWithAlias { alias, .. }
            if alias.value.starts_with(super::change::FROM_READ))
    });
    let Some(at) = marked else {
        return (None, Vec::new());
    };
    let mut own = q.clone();
    let SetExpr::Select(s) = own.body.as_mut() else {
        unreachable!("a SELECT")
    };
    let asked = s.projection.split_off(at);
    (Some(own), asked)
}

/// The one table a statement names, read alone.
fn one_table(catalog: &Catalog, t: &TableWithJoins) -> Result<usize> {
    if !t.joins.is_empty() {
        return Err(refused("a write that joins"));
    }
    match &t.relation {
        TableFactor::Table { name, .. } => table_index(catalog, name),
        _ => Err(Error::new("a write names a table")),
    }
}

/// A TRUNCATE as 18.6's ExecuteTruncate reads it: each relation it names found along the search
/// path, a table named twice taken once, and one of another kind refused in 18.6's words; under
/// CASCADE each table whose foreign key references one taken taken with it, turn by turn, each
/// turn's in the order of their OIDs; else refused where a table not taken references one, the
/// pair named as heap_truncate_check_FKs names it. A table holding a foreign key that is checked,
/// or referenced by one, is the one whose references are looked at, as PostgreSQL looks only at
/// a table holding triggers.
/// A relation a maintenance statement or TRUNCATE names, found as the search path finds a
/// relation of any kind.
pub(super) enum Named {
    /// A table of the file, by its place.
    Table(usize),
    /// One of pg_catalog's tables.
    Catalog,
    /// A relation of another kind, the file's or the release's, by its name, and its kind as
    /// pg_class's relkind gives it.
    Other(String, char),
}

/// The relation a name finds along the search path: the file's tables, views, sequences and
/// indexes, information_schema's views, pg_catalog's tables and views; none where it finds none.
pub(super) fn named_relation(catalog: &Catalog, name: &str) -> Option<Named> {
    let index = |k: &str| {
        let (schema, own) = crate::path::parts(k);
        catalog.tables.iter().any(|t| {
            t.declared()
                && crate::path::parts(&t.name).0 == schema
                && (t.orders.iter().any(|o| !o.given() && o.name == own)
                    || t.brins.iter().any(|b| b.name == own)
                    || t.element_keys.iter().any(|e| e.index == own))
        })
    };
    let found = crate::path::found(
        name,
        |s| catalog.schema_stands(s),
        |k| {
            catalog.tables.iter().any(|t| t.name == k && t.declared())
                || catalog.views.iter().any(|v| v.name == k)
                || catalog.sequences.iter().any(|s| s.name == k)
                || index(k)
                || k.starts_with("information_schema.") && super::sysviews::view_named(k).is_some()
        },
        |n| {
            crate::pgcatalog::table_named(n).is_some()
                || super::sysviews::view_named(&format!("pg_catalog.{n}")).is_some()
        },
    )?;
    Some(match found {
        crate::path::Found::Own(k) => match catalog.tables.iter().position(|t| t.name == k) {
            Some(place) => Named::Table(place),
            None => {
                let kind = match () {
                    _ if catalog.sequences.iter().any(|s| s.name == k) => 'S',
                    _ if index(&k) => 'i',
                    _ => 'v',
                };
                Named::Other(crate::path::parts(&k).1.to_string(), kind)
            }
        },
        crate::path::Found::Release(n) => {
            let table = crate::pgcatalog::built_in("pg_class", catalog.release)
                .iter()
                .any(|r| {
                    r.get("relnamespace").cloned().flatten().as_deref() == Some("11")
                        && r.get("relname").cloned().flatten().as_deref() == Some(n.as_str())
                        && r.get("relkind").cloned().flatten().as_deref() == Some("r")
                });
            match table {
                true => Named::Catalog,
                false => Named::Other(n, 'v'),
            }
        }
    })
}

fn truncated(catalog: &Catalog, read: crate::ddl::Truncated) -> Result<Statement> {
    use crate::oids::{full, Object};
    let bare = |n: &str| crate::path::parts(n).1.to_string();
    let mut tables: Vec<usize> = Vec::new();
    for name in &read.names {
        let place = match named_relation(catalog, name) {
            Some(Named::Table(place))
                if catalog.materialized(&catalog.tables[place].name).is_some() =>
            {
                let own = bare(&catalog.tables[place].name);
                return Err(Error::coded("42809", format!("\"{own}\" is not a table")));
            }
            Some(Named::Table(place)) => place,
            Some(Named::Catalog) => {
                return Err(Error::coded(
                    "42501",
                    format!("permission denied: \"{}\" is a system catalog", bare(name)),
                ))
            }
            Some(Named::Other(n, _)) => {
                return Err(Error::coded("42809", format!("\"{n}\" is not a table")))
            }
            None => {
                return Err(Error::coded(
                    "42P01",
                    format!("relation \"{name}\" does not exist"),
                ))
            }
        };
        if !tables.contains(&place) {
            tables.push(place);
        }
    }
    let named = tables.len();
    let oid = |i: usize| {
        catalog
            .oids
            .of(&Object::Class(full(&catalog.tables[i].name)))
            .unwrap_or(0)
    };
    // The tables whose foreign keys reference one of `of`, none of `of` among them, by their OIDs.
    let referencing = |of: &[usize]| -> Vec<usize> {
        let mut out: Vec<usize> = (0..catalog.tables.len())
            .filter(|&c| !of.contains(&c))
            .filter(|&c| {
                catalog.tables[c].foreign_keys.iter().any(|k| {
                    of.iter().any(|&p| catalog.tables[p].name == k.parent)
                })
            })
            .collect();
        out.sort_by_key(|&c| oid(c));
        out
    };
    if read.cascade {
        loop {
            let more = referencing(&tables);
            if more.is_empty() {
                break;
            }
            tables.extend(more);
        }
    } else {
        let checked = |i: usize| {
            let t = &catalog.tables[i];
            t.foreign_keys.iter().any(|k| k.enforced)
                || catalog.tables.iter().any(|c| {
                    c.foreign_keys
                        .iter()
                        .any(|k| k.enforced && k.parent == t.name)
                })
        };
        let looked: Vec<usize> = tables.iter().copied().filter(|&i| checked(i)).collect();
        for &p in &looked {
            if let Some(&c) = referencing(&[p]).iter().find(|c| !looked.contains(c)) {
                let (parent, child) = (bare(&catalog.tables[p].name), bare(&catalog.tables[c].name));
                return Err(Error::coded(
                    "0A000",
                    format!(
                        "cannot truncate a table referenced in a foreign key constraint\n\
                         DETAIL:  Table \"{child}\" references \"{parent}\".\n\
                         HINT:  Truncate table \"{child}\" at the same time, or use TRUNCATE ... \
                         CASCADE."
                    ),
                ));
            }
        }
    }
    Ok(Statement::Truncate {
        tables,
        named,
        restart: read.restart,
    })
}

/// An INSERT's OVERRIDING clause read as PostgreSQL reads it: the statement written without it,
/// and whether it is SYSTEM VALUE; none where the statement holds none. Under USER VALUE the
/// statement is read with each identity column it lists given its DEFAULT at the fill
/// (`USER_VALUE`).
pub(super) fn overriding(tokens: &[sqlparser::tokenizer::Token]) -> Result<Option<(String, bool)>> {
    use sqlparser::tokenizer::Token;
    let word = |t: &Token, w: &str| matches!(t, Token::Word(x) if x.quote_style.is_none() && x.value.eq_ignore_ascii_case(w));
    let words: Vec<usize> = (0..tokens.len())
        .filter(|&i| !matches!(tokens[i], Token::Whitespace(_)))
        .collect();
    let Some(k) = words.iter().position(|&i| word(&tokens[i], "overriding")) else {
        return Ok(None);
    };
    let system = match (words.get(k + 1), words.get(k + 2)) {
        (Some(&s), Some(&v)) if word(&tokens[v], "value") && word(&tokens[s], "system") => true,
        (Some(&s), Some(&v)) if word(&tokens[v], "value") && word(&tokens[s], "user") => false,
        _ => return Err(refused("OVERRIDING but as SYSTEM VALUE or USER VALUE")),
    };
    let text: String = tokens
        .iter()
        .enumerate()
        .filter(|(i, _)| !(words[k]..=words[k + 2]).contains(i))
        .map(|(_, t)| t.to_string())
        .collect();
    Ok(Some((text, system)))
}

/// The mark that opens the name an ON CONFLICT's inference target stands under once the snail has
/// read it off the statement (`conflict_named`), the target's own words after it.
const INFERRED: &str = "\u{1}inferred";

/// An ON CONFLICT's inference target as PostgreSQL's grammar reads it: each element's expression,
/// the collation and the operator class it writes, and the WHERE after them.
#[derive(Clone, Debug)]
pub(super) struct Inference {
    elements: Vec<(String, Option<String>, Option<String>)>,
    predicate: Option<String>,
}

/// An inference target's place among a statement's solid tokens: its elements, each its tokens
/// split at the commas of the target's own depth; its WHERE's first and last token; the first token
/// after it.
struct Target {
    elements: Vec<Vec<usize>>,
    predicate: Option<(usize, usize)>,
    end: usize,
}

fn word(t: &sqlparser::tokenizer::Token, w: &str) -> bool {
    matches!(t, sqlparser::tokenizer::Token::Word(x) if x.quote_style.is_none() && x.value.eq_ignore_ascii_case(w))
}

/// The target whose parenthesis opens at `solid[open]`.
fn target_at(tokens: &[sqlparser::tokenizer::Token], solid: &[usize], open: usize) -> Option<Target> {
    use sqlparser::tokenizer::Token;
    let mut elements: Vec<Vec<usize>> = vec![Vec::new()];
    let mut depth = 0;
    let mut close = None;
    for (k, &i) in solid.iter().enumerate().skip(open + 1) {
        match tokens[i] {
            Token::LParen => depth += 1,
            Token::RParen if depth == 0 => {
                close = Some(k);
                break;
            }
            Token::RParen => depth -= 1,
            Token::Comma if depth == 0 => {
                elements.push(Vec::new());
                continue;
            }
            _ => {}
        }
        elements.last_mut().expect("an element").push(i);
    }
    let mut end = close? + 1;
    let predicate = match solid.get(end) {
        Some(&w) if word(&tokens[w], "where") => {
            let from = end + 1;
            let mut depth = 0;
            while let Some(&i) = solid.get(end) {
                match tokens[i] {
                    Token::LParen => depth += 1,
                    Token::RParen if depth == 0 => break,
                    Token::RParen => depth -= 1,
                    _ if depth == 0 && word(&tokens[i], "do") => break,
                    _ => {}
                }
                end += 1;
            }
            Some((from, end))
        }
        _ => None,
    };
    Some(Target { elements, predicate, end })
}

/// An INSERT's ON CONFLICT inference target where sqlparser reads only a list of names: one
/// holding an expression, a COLLATE, an operator class or a WHERE, at any depth. The statement
/// written with its first such target standing as a constraint's name, INFERRED then the target's
/// own words, so the target goes wherever the statement's text goes (a rule's action, a WITH's
/// write); none where the statement holds no such target.
pub(crate) fn conflict_named(tokens: &[sqlparser::tokenizer::Token]) -> Option<String> {
    use sqlparser::tokenizer::Token;
    let solid: Vec<usize> = (0..tokens.len())
        .filter(|&i| !matches!(tokens[i], Token::Whitespace(_) | Token::EOF))
        .collect();
    let mut from = 0;
    loop {
        let open = (from..solid.len()).find(|&k| {
            word(&tokens[solid[k]], "on")
                && solid.get(k + 1).is_some_and(|&j| word(&tokens[j], "conflict"))
                && solid.get(k + 2).is_some_and(|&j| tokens[j] == Token::LParen)
        })? + 2;
        let t = target_at(tokens, &solid, open)?;
        let plain = t
            .elements
            .iter()
            .all(|e| matches!(e.as_slice(), [i] if matches!(tokens[*i], Token::Word(_))));
        if plain && t.predicate.is_none() {
            from = open;
            continue;
        }
        let after = solid.get(t.end).copied().unwrap_or(tokens.len());
        let words: String = tokens[solid[open]..after].iter().map(|t| t.to_string()).collect();
        let name = format!("{INFERRED}{}", words.trim()).replace('"', "\"\"");
        return Some(
            tokens[..solid[open]]
                .iter()
                .map(|t| t.to_string())
                .chain(std::iter::once(format!("ON CONSTRAINT \"{name}\" ")))
                .chain(tokens[after..].iter().map(|t| t.to_string()))
                .collect(),
        );
    }
}

/// The inference target a constraint's name holds after INFERRED (`conflict_named`), read.
fn inference(words: &str) -> Result<Inference> {
    use sqlparser::tokenizer::Token;
    let tokens = super::image::read_plain(words)?;
    let solid: Vec<usize> = (0..tokens.len())
        .filter(|&i| !matches!(tokens[i], Token::Whitespace(_) | Token::EOF))
        .collect();
    let t = target_at(&tokens, &solid, 0)
        .ok_or_else(|| Error::new(format!("an ON CONFLICT inference {words} not read")))?;
    let text = |at: &[usize]| -> String {
        match (at.first(), at.last()) {
            (Some(&a), Some(&b)) => (a..=b).map(|i| tokens[i].to_string()).collect(),
            _ => String::new(),
        }
    };
    let mut read = Vec::with_capacity(t.elements.len());
    for e in &t.elements {
        // An operator class after the expression: a name after a parenthesis or a name, never the
        // collation COLLATE names.
        let n = e.len();
        let name_at = |k: usize| matches!(tokens[e[k]], Token::Word(_));
        let ends_expression = |k: usize| {
            tokens[e[k]] == Token::RParen || name_at(k) && !word(&tokens[e[k]], "collate")
        };
        let class_from = match n {
            _ if n >= 2 && name_at(n - 1) && ends_expression(n - 2) => Some(n - 1),
            _ if n >= 4
                && name_at(n - 1)
                && tokens[e[n - 2]] == Token::Period
                && name_at(n - 3)
                && ends_expression(n - 4) =>
            {
                Some(n - 3)
            }
            _ => None,
        };
        let (expression, class) = match class_from {
            Some(k) => (&e[..k], Some(text(&e[k..]))),
            None => (&e[..], None),
        };
        let (expression, collation) = match super::image::parse_expr(&text(expression))? {
            Expr::Collate { expr, collation } => (expr.to_string(), Some(object_name(&collation))),
            x => (x.to_string(), None),
        };
        read.push((expression, collation, class));
    }
    let predicate = t.predicate.map(|(from, end)| {
        let to = solid.get(end).copied().unwrap_or(tokens.len());
        (solid[from]..to).map(|i| tokens[i].to_string()).collect::<String>().trim().to_string()
    });
    Ok(Inference { elements: read, predicate })
}

/// The unique orders an ON CONFLICT's inference target infers, as PostgreSQL's
/// infer_arbiter_indexes infers its indexes, each of them an arbiter: each of its keys one of the
/// target's elements and each element one of its keys, a column by its name and an expression as
/// written, a collation or an operator class the element writes its key's; a partial one only
/// where the target's WHERE implies its predicate. `by` names the table's columns in the target.
fn inferred_arbiters(catalog: &Catalog, table: &Table, by: &str, inference: &Inference) -> Result<Vec<usize>> {
    use crate::catalog::{Level, KEYED};
    let none = || {
        Error::coded(
            "42P10",
            "there is no unique or exclusion constraint matching the ON CONFLICT specification",
        )
    };
    let named = |s: &str| -> String {
        let s = s.strip_prefix("pg_catalog.").unwrap_or(s);
        match s.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
            Some(q) => q.to_string(),
            None => s.to_lowercase(),
        }
    };
    let collation = |c: Option<&String>| match c.map(|c| named(c)) {
        Some(c) if c != "default" => Some(c),
        _ => None,
    };
    // Each element: the column it names alone, or its expression's text; its collation and class.
    let mut elements = Vec::with_capacity(inference.elements.len());
    for (e, c, o) in &inference.elements {
        let mut x = super::image::parse_expr(e)?;
        while let Expr::Nested(inner) = x {
            x = *inner;
        }
        let column = match &x {
            Expr::Identifier(i) => Some(ident(i)),
            Expr::CompoundIdentifier(p) if p.len() == 2 && ident(&p[0]) == by => Some(ident(&p[1])),
            _ => None,
        };
        let text = compared(&x, by);
        elements.push((column, text, collation(c.as_ref()), o.as_deref().map(named)));
    }
    let given = match &inference.predicate {
        Some(p) => super::partial::Predicate::read(catalog, table, p).ok(),
        None => None,
    };
    let matches = |o: &crate::catalog::Order, l: usize, (column, text, c, class): &(Option<String>, String, Option<String>, Option<String>)| {
        let at = o.levels[l].column();
        let keyed = table.columns[at].name.starts_with(KEYED);
        let same = match (keyed, o.levels[l]) {
            (false, Level::Column(_)) => column.as_deref() == Some(table.columns[at].name.as_str()),
            _ => super::image::parse_expr(&o.keys[l])
                .is_ok_and(|k| compared(&k, by) == *text),
        };
        same && (c.is_none() || *c == collation(table.columns[at].collation.as_ref()))
            && class.as_ref().is_none_or(|class| o.opclasses.get(l).is_some_and(|k| named(k) == *class))
    };
    let inferred: Vec<usize> = (0..table.orders.len())
        .filter(|&i| {
            let o = &table.orders[i];
            o.unique
                && catalog.hierarchy.key_valid(catalog, &table.name, &o.name)
                && (0..o.levels.len()).all(|l| elements.iter().any(|e| matches(o, l, e)))
                && elements.iter().all(|e| (0..o.levels.len()).any(|l| matches(o, l, e)))
                && o.predicate.as_deref().is_none_or(|_| {
                    let p = super::partial::Predicate::of(catalog, table, o).ok().flatten();
                    matches!((p, &given), (Some(p), Some(g)) if g.implies(&p))
                })
        })
        .collect();
    match inferred.is_empty() {
        true => Err(none()),
        false => Ok(inferred),
    }
}

/// An expression's text as a partition key's is compared (`hierarchy::expr_text`), a name quoted
/// as it is spelled unquoted read unquoted, as an index's kept key quotes its function's.
fn compared(e: &Expr, by: &str) -> String {
    use sqlparser::ast::{Ident, ObjectNamePart};
    let mut e = e.clone();
    let _ = sqlparser::ast::visit_expressions_mut(&mut e, |x| {
        let plain = |i: &mut Ident| {
            if i.quote_style == Some('"') && i.value == i.value.to_lowercase() {
                i.quote_style = None;
            }
        };
        match x {
            Expr::Identifier(i) => plain(i),
            Expr::CompoundIdentifier(p) => p.iter_mut().for_each(plain),
            Expr::Function(f) => f.name.0.iter_mut().for_each(|p| {
                if let ObjectNamePart::Identifier(i) = p {
                    plain(i)
                }
            }),
            _ => {}
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
    crate::hierarchy::expr_text(&e, by)
}

thread_local! {
    /// Whether the INSERT being read says OVERRIDING USER VALUE.
    static USER_VALUE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Puts back what USER_VALUE was before a reading set it.
struct UserValue(bool);

impl UserValue {
    fn set(on: bool) -> UserValue {
        UserValue(USER_VALUE.with(|u| u.replace(on)))
    }
}

impl Drop for UserValue {
    fn drop(&mut self) {
        USER_VALUE.with(|u| u.set(self.0));
    }
}

/// The identity columns among those an INSERT lists that OVERRIDING USER VALUE gives their
/// DEFAULT, as PostgreSQL's rewriter gives them it: none without the clause.
fn user_valued(table: &Table, columns: &[usize]) -> Vec<usize> {
    match USER_VALUE.with(|u| u.get()) {
        true => columns
            .iter()
            .copied()
            .filter(|&c| table.columns[c].identity.is_some())
            .collect(),
        false => Vec::new(),
    }
}

/// The columns an INSERT's rows of `width` values fill, as PostgreSQL's parser matches them: the
/// columns listed, each given one; with none listed, the table's first.
fn filled(columns: &[usize], width: usize, listed: bool) -> Result<Vec<usize>> {
    if width > columns.len() {
        return Err(Error::new("INSERT has more expressions than target columns"));
    }
    if width < columns.len() && listed {
        return Err(Error::new("INSERT has more target columns than expressions"));
    }
    Ok(columns[..width].to_vec())
}

/// A cell of an INSERT read as a literal of its column where it is one the column reads; none
/// where it is computed.
fn literal_or_computed(e: &Expr, table: &Table, c: usize) -> Result<Option<Datum>> {
    match is_literal(e) || crate::composed::constructs(table.columns[c].ty, e) {
        true => literal_cell(e, table, c),
        false => Ok(None),
    }
}

/// Whether a statement calls the sequence functions, itself or through a function of the file.
fn calls_sequences(catalog: &Catalog, sql: &str) -> bool {
    super::sequences::names(sql)
        || super::own::names_through(catalog, sql, super::sequences::names)
}

/// The item a question draws a column's DEFAULT by, where a sequence hands it out: nextval of the
/// sequence's OID, or of its name where the file holds no OID.
fn draw_item(catalog: &Catalog, col: &crate::catalog::Column) -> Option<String> {
    let s = super::change::sequence_of(catalog, col)?;
    Some(match super::sequences::sequence_oid(catalog, &s) {
        Some(oid) => format!("nextval({oid})"),
        None => format!("nextval('{}')", s.replace('\'', "''")),
    })
}

/// Each VALUES row's question: its expressions and, where the statement calls the sequence
/// functions or its one row holds a set, its DEFAULTs a sequence hands out, in the order 18.6
/// computes a row's. A VALUES list of several rows is read row by row, each row's list in its
/// order, a DEFAULT in its place, then the columns the list leaves out in the table's, and those
/// OVERRIDING USER VALUE gives their DEFAULT (`user`) among them, each one's value computed in its
/// place in the list; one row alone is computed in the table's order.
fn computed_rows(
    catalog: &Catalog,
    table: &Table,
    rows: Vec<Vec<Fill>>,
    listed: &[usize],
    draws: bool,
    user: &[usize],
) -> Vec<(Vec<Fill>, Option<String>)> {
    let n = table.columns.len();
    let (list, rest): (Vec<usize>, Vec<usize>) = match rows.len() {
        1 => ((0..n).collect(), Vec::new()),
        _ => (
            listed.to_vec(),
            (0..n).filter(|c| !listed.contains(c) || user.contains(c)).collect(),
        ),
    };
    let several = rows.len() > 1;
    rows.into_iter()
        .map(|mut row| {
            let mut items: Vec<String> = Vec::new();
            for (k, &c) in list.iter().chain(&rest).enumerate() {
                let given = several && k < list.len() && user.contains(&c);
                match &row[c] {
                    Fill::Expression(text) => {
                        items.push(format!("({text})"));
                        row[c] = match given {
                            true => Fill::Default,
                            false => Fill::Answer(items.len() - 1),
                        };
                    }
                    Fill::Default if draws && !given => {
                        if let Some(item) = draw_item(catalog, &table.columns[c]) {
                            items.push(item);
                            row[c] = Fill::Drawn(items.len() - 1);
                        }
                    }
                    _ => {}
                }
            }
            let question = (!items.is_empty()).then(|| format!("SELECT {}", items.join(", ")));
            (row, question)
        })
        .collect()
}

/// Whether an item is a constant of no type: a string written out, or NULL.
fn of_no_type(e: &Expr) -> bool {
    matches!(
        e,
        Expr::Value(v) if matches!(
            v.value,
            Value::SingleQuotedString(_)
                | Value::EscapedStringLiteral(_)
                | Value::DollarQuotedString(_)
                | Value::Null
        )
    )
}

/// The places of a question's items PostgreSQL's analyser makes text where they are of no type:
/// each of a DISTINCT question's, and each a DISTINCT ON, an ORDER BY or a GROUP BY names by its
/// place, or but for GROUP BY by its label.
fn made_text(q: &Query, s: &sqlparser::ast::Select) -> Vec<usize> {
    use sqlparser::ast::{Distinct, GroupByExpr, OrderByKind};
    let n = s.projection.len();
    if matches!(s.distinct, Some(Distinct::Distinct)) {
        return (0..n).collect();
    }
    let place = |e: &Expr, labels: bool| match e {
        Expr::Value(v) => match &v.value {
            Value::Number(x, _) => x
                .parse::<usize>()
                .ok()
                .filter(|k| (1..=n).contains(k))
                .map(|k| k - 1),
            _ => None,
        },
        Expr::Identifier(name) if labels => s.projection.iter().position(|p| {
            matches!(p, SelectItem::ExprWithAlias { alias, .. } if ident(alias) == ident(name))
        }),
        _ => None,
    };
    let mut out = Vec::new();
    if let Some(Distinct::On(keys)) = &s.distinct {
        out.extend(keys.iter().filter_map(|e| place(e, true)));
    }
    if let Some(OrderByKind::Expressions(o)) = q.order_by.as_ref().map(|o| &o.kind) {
        out.extend(o.iter().filter_map(|x| place(&x.expr, true)));
    }
    if let GroupByExpr::Expressions(g, _) = &s.group_by {
        out.extend(super::grouping::each_expr(g).into_iter().filter_map(|e| place(e, false)));
    }
    out
}

/// Whether an INSERT's VALUES are read as any other question's rows are: where a WITH, an ORDER BY,
/// a LIMIT, an OFFSET, a FETCH or a locking clause comes with them, as PostgreSQL reads them.
fn read_whole(q: &Query) -> bool {
    q.with.is_some()
        || q.order_by.is_some()
        || q.limit_clause.is_some()
        || q.fetch.is_some()
        || !q.locks.is_empty()
}

/// An INSERT's question with each row's expansion, `(x).*`, its SELECTs' lists and its VALUES lists
/// hold written out as PostgreSQL's parser writes it: x's fields, `(x).f` named f, x typed over the
/// file's tables a SELECT's FROM names; of a table's name no column bears, its star. A SELECT whose
/// FROM names anything else keeps its expansion; none where nothing is written out.
fn rows_named(catalog: &Catalog, q: &Query) -> Result<Option<Query>> {
    use sqlparser::ast::{FunctionArgExpr, SelectItemQualifiedWildcardKind as Kind};
    fn body(
        catalog: &Catalog,
        with: &[sqlparser::ast::Cte],
        b: &mut SetExpr,
        changed: &mut bool,
    ) -> Result<()> {
        let s = match b {
            SetExpr::SetOperation { left, right, .. } => {
                body(catalog, with, left, changed)?;
                return body(catalog, with, right, changed);
            }
            SetExpr::Query(q) => {
                let with = with_seen(q, with);
                return body(catalog, &with, &mut q.body, changed);
            }
            SetExpr::Values(v) => {
                if let Some(rows) = super::image::values_written(&v.rows, catalog.release)? {
                    for (r, written) in v.rows.iter_mut().zip(rows) {
                        r.content = written;
                    }
                    *changed = true;
                }
                return Ok(());
            }
            SetExpr::Select(s) => s,
            _ => return Ok(()),
        };
        let expansion = |i: &SelectItem| match i {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                super::image::expanded(e).cloned()
            }
            _ => None,
        };
        if !s.projection.iter().any(|i| expansion(i).is_some()) {
            return Ok(());
        }
        // Each relation of its FROM, by the name it goes by, and its columns, typed.
        let Some(relations) = from_relations(catalog, with, &s.from)? else {
            return Ok(());
        };
        let tables: Vec<String> = relations
            .iter()
            .map(|(by, _)| by.clone())
            .filter(|by| !by.is_empty())
            .collect();
        let columns: Vec<(Option<String>, String, Option<ColumnType>)> = relations
            .iter()
            .flat_map(|(by, cs)| {
                cs.iter()
                    .map(move |(n, ty)| ((!by.is_empty()).then(|| by.clone()), n.clone(), *ty))
            })
            .collect();
        let naming = |q: Option<&str>, n: &str| {
            super::pipeline::naming(
                columns.iter().map(|(cq, cn, _)| (cq.as_deref(), cn.as_str())),
                q,
                n,
            )
            .len()
        };
        let mut out = Vec::with_capacity(s.projection.len());
        for item in std::mem::take(&mut s.projection) {
            let x = match expansion(&item) {
                None => {
                    out.push(item);
                    continue;
                }
                Some(FunctionArgExpr::QualifiedWildcard(n)) => {
                    out.push(SelectItem::QualifiedWildcard(Kind::ObjectName(n), Default::default()));
                    continue;
                }
                Some(FunctionArgExpr::Expr(x)) => x,
                Some(other) => return Err(Error::new(format!("({other}).* is not read"))),
            };
            let mut x = &x;
            while let Expr::Nested(inner) = x {
                x = inner;
            }
            if let Expr::Identifier(i) = x {
                let n = ident(i);
                if naming(None, &n) == 0 && tables.contains(&n) {
                    let star = ObjectName::from(vec![i.clone()]);
                    out.push(SelectItem::QualifiedWildcard(Kind::ObjectName(star), Default::default()));
                    continue;
                }
            }
            let types = super::pipeline::typed_on(x, &columns, catalog.release)?;
            if let Some(fields) =
                super::image::fields_written(x, types.get(&(x as *const Expr)).copied(), &columns)?
            {
                out.extend(fields.into_iter().map(|(expr, name)| SelectItem::ExprWithAlias {
                    expr,
                    alias: Ident::with_quote('"', name),
                }));
                continue;
            }
            if let Some((q, n)) = super::pipeline::column_of(x) {
                match (naming(q.as_deref(), &n), q) {
                    (1, _) => {}
                    (0, Some(q)) if !tables.contains(&q) => {
                        return Err(Error::new(format!(
                            "missing FROM-clause entry for table \"{q}\""
                        )))
                    }
                    (0, Some(q)) => {
                        return Err(Error::new(format!("column {q}.{n} does not exist")))
                    }
                    (0, None) => {
                        return Err(Error::new(format!("column \"{n}\" does not exist")))
                    }
                    _ => {
                        return Err(Error::new(format!(
                            "column reference \"{n}\" is ambiguous"
                        )))
                    }
                }
            }
            return Err(super::image::fields_unknown(x));
        }
        s.projection = out;
        *changed = true;
        Ok(())
    }
    let mut q = q.clone();
    let mut changed = false;
    let with = with_seen(&q, &[]);
    body(catalog, &with, &mut q.body, &mut changed)?;
    Ok(changed.then_some(q))
}

/// An INSERT's question whose targets subscript a column, each such column's values written as the
/// value their assignments make of NULL, in turn (`image::ASSIGNED`), each column once where it is
/// first named, as PostgreSQL's parser writes them: a VALUES list's rows and a SELECT's list in
/// place, any other question read as a table of its columns. How many values it gives is checked
/// against the targets first; DEFAULT for a subscripted column refused.
fn subscripts_written(table: &Table, targets: &[(usize, Option<String>)], q: &Query) -> Result<Query> {
    use super::image::{parse_expr, ASSIGNED};
    let width = width_of(&q.body)?;
    if width > targets.len() {
        return Err(Error::new("INSERT has more expressions than target columns"));
    }
    if width < targets.len() {
        return Err(Error::new("INSERT has more target columns than expressions"));
    }
    let merged = |values: &[Expr]| -> Result<Vec<Expr>> {
        if values.len() != width {
            return Err(Error::new("VALUES lists must all be the same length"));
        }
        let mut out = Vec::with_capacity(width);
        let mut done: Vec<usize> = Vec::new();
        for (k, &(c, ref subs)) in targets.iter().enumerate() {
            if done.contains(&c) {
                continue;
            }
            done.push(c);
            if subs.is_none() {
                out.push(values[k].clone());
                continue;
            }
            let mut made = format!(
                "CAST(NULL AS {})",
                super::typed::type_name(table.columns[c].ty)
            );
            for (p, (_, s)) in targets.iter().enumerate().filter(|(_, (d, _))| *d == c) {
                if is_default(&values[p]) {
                    return Err(super::image::default_refused());
                }
                let s = s.as_deref().unwrap_or_default();
                made = format!("\"{ASSIGNED}\"({made}, {}, {s})", values[p]);
            }
            out.push(parse_expr(&made)?);
        }
        Ok(out)
    };
    let mut q = q.clone();
    let whole = read_whole(&q);
    match q.body.as_mut() {
        SetExpr::Values(v) if !whole => {
            for r in &mut v.rows {
                r.content = merged(&r.content)?;
            }
            Ok(q)
        }
        SetExpr::Select(s) => {
            let values: Vec<Expr> = s
                .projection
                .iter()
                .map(|i| match i {
                    SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                        e.clone()
                    }
                    _ => unreachable!("an item width_of takes"),
                })
                .collect();
            s.projection = merged(&values)?
                .into_iter()
                .map(SelectItem::UnnamedExpr)
                .collect();
            Ok(q)
        }
        _ => {
            let read: Vec<Expr> = (1..=width)
                .map(|k| parse_expr(&format!("\"*SELECT*\".\"{k}\"")))
                .collect::<std::result::Result<_, _>>()?;
            let items: Vec<String> = merged(&read)?.iter().map(ToString::to_string).collect();
            let names: Vec<String> = (1..=width).map(|k| format!("\"{k}\"")).collect();
            let text = format!(
                "SELECT {} FROM ({q}) AS \"*SELECT*\" ({})",
                items.join(", "),
                names.join(", ")
            );
            match super::image::parse_sql(&text)?.pop() {
                Some(Sql::Query(q)) => Ok(*q),
                _ => unreachable!("a question"),
            }
        }
    }
}

/// A relation a SELECT's FROM names: the name it goes by (empty for a derived table given none) and
/// its columns, each named and typed as PostgreSQL's parser reads them before any row.
type Relation = (String, Vec<(String, Option<ColumnType>)>);

/// The WITH queries a question sees: its own, then those of the questions around it.
fn with_seen(q: &Query, around: &[sqlparser::ast::Cte]) -> Vec<sqlparser::ast::Cte> {
    q.with
        .iter()
        .flat_map(|w| w.cte_tables.iter().cloned())
        .chain(around.iter().cloned())
        .collect()
}

/// Each relation a SELECT's FROM names, in turn, its columns read as PostgreSQL's analyser reads
/// them before any row: a table of the file's, a derived table or a WITH query, each of whose
/// select lists is named and typed in its turn; none where anything else stands there.
fn from_relations(
    catalog: &Catalog,
    with: &[sqlparser::ast::Cte],
    from: &[TableWithJoins],
) -> Result<Option<Vec<Relation>>> {
    let mut out = Vec::new();
    for t in from {
        for f in std::iter::once(&t.relation).chain(t.joins.iter().map(|j| &j.relation)) {
            let (by, columns, alias) = match f {
                TableFactor::Table {
                    name, alias, args: None, ..
                } => {
                    let n = object_name(name);
                    let short = n.rsplit('.').next().unwrap_or(&n).to_string();
                    let cte = (name.0.len() == 1)
                        .then(|| with.iter().position(|c| ident(&c.alias.name) == n))
                        .flatten();
                    let columns = match cte {
                        // A WITH query sees those named before it, never itself.
                        Some(k) => {
                            let c = &with[k];
                            let Some(mut columns) =
                                query_columns(catalog, &with[k + 1..], &c.query)?
                            else {
                                return Ok(None);
                            };
                            if !renamed(&mut columns, &c.alias.columns) {
                                return Ok(None);
                            }
                            columns
                        }
                        None => {
                            let Ok(ti) = table_index(catalog, name) else {
                                return Ok(None);
                            };
                            if alias.as_ref().is_some_and(|a| !a.columns.is_empty()) {
                                return Ok(None);
                            }
                            catalog.tables[ti]
                                .own_columns()
                                .iter()
                                .map(|c| (c.name.clone(), Some(c.ty)))
                                .collect()
                        }
                    };
                    let by = alias.as_ref().map_or(short, |a| ident(&a.name));
                    (by, columns, alias.as_ref().filter(|_| cte.is_some()))
                }
                TableFactor::Derived {
                    lateral: false,
                    subquery,
                    alias,
                    ..
                } => {
                    let Some(columns) = query_columns(catalog, with, subquery)? else {
                        return Ok(None);
                    };
                    let by = alias.as_ref().map_or_else(String::new, |a| ident(&a.name));
                    (by, columns, alias.as_ref())
                }
                _ => return Ok(None),
            };
            let mut columns = columns;
            if let Some(a) = alias {
                if !renamed(&mut columns, &a.columns) {
                    return Ok(None);
                }
            }
            out.push((by, columns));
        }
    }
    Ok(Some(out))
}

/// A relation's columns renamed by the names its alias lists, in order: false where it lists more
/// than the relation has.
fn renamed(
    columns: &mut [(String, Option<ColumnType>)],
    names: &[sqlparser::ast::TableAliasColumnDef],
) -> bool {
    if names.len() > columns.len() {
        return false;
    }
    for (c, n) in columns.iter_mut().zip(names) {
        c.0 = ident(&n.name);
    }
    true
}

/// The columns a question returns, named and typed as PostgreSQL's analyser reads its select list
/// before any row: its stars and row expansions written out over the relations its FROM names, each
/// item named as PostgreSQL names it and typed over their columns (a type not read is none); a set
/// operation's names its first arm's, a column's type where both arms give it alike; none where
/// the question is anything else, or a star stands over what these do not read.
fn query_columns(
    catalog: &Catalog,
    around: &[sqlparser::ast::Cte],
    q: &Query,
) -> Result<Option<Vec<(String, Option<ColumnType>)>>> {
    query_columns_seeing(catalog, around, &[], q)
}

/// A question's columns as `query_columns` reads them, its items seeing too the columns `outer`
/// of the query around it, as a sub-SELECT's correlated names do.
fn query_columns_seeing(
    catalog: &Catalog,
    around: &[sqlparser::ast::Cte],
    outer: &[(Option<String>, String, Option<ColumnType>)],
    q: &Query,
) -> Result<Option<Vec<(String, Option<ColumnType>)>>> {
    type Outer<'a> = &'a [(Option<String>, String, Option<ColumnType>)];
    fn body(
        catalog: &Catalog,
        with: &[sqlparser::ast::Cte],
        outer: Outer<'_>,
        b: &SetExpr,
    ) -> Result<Option<Vec<(String, Option<ColumnType>)>>> {
        let s = match b {
            SetExpr::Query(q) => return query_columns_seeing(catalog, with, outer, q),
            SetExpr::SetOperation { left, right, .. } => {
                let (Some(mut l), Some(r)) = (
                    body(catalog, with, outer, left)?,
                    body(catalog, with, outer, right)?,
                ) else {
                    return Ok(None);
                };
                if l.len() != r.len() {
                    return Ok(None);
                }
                for (a, b) in l.iter_mut().zip(r) {
                    if a.1 != b.1 {
                        a.1 = None;
                    }
                }
                return Ok(Some(l));
            }
            SetExpr::Select(s) => s,
            _ => return Ok(None),
        };
        let Some(relations) = from_relations(catalog, with, &s.from)? else {
            return Ok(None);
        };
        let columns: Vec<(Option<String>, String, Option<ColumnType>)> = relations
            .iter()
            .flat_map(|(by, cs)| {
                cs.iter()
                    .map(move |(n, ty)| ((!by.is_empty()).then(|| by.clone()), n.clone(), *ty))
            })
            .collect();
        let seen: Vec<(Option<String>, String, Option<ColumnType>)> =
            columns.iter().chain(outer).cloned().collect();
        let typed = |e: &Expr| -> Option<ColumnType> {
            super::pipeline::typed_on(e, &seen, catalog.release)
                .ok()
                .and_then(|t| t.get(&(e as *const Expr)).copied())
        };
        let mut out = Vec::new();
        for item in &s.projection {
            match item {
                SelectItem::Wildcard(o) if *o == Default::default() => {
                    out.extend(relations.iter().flat_map(|(_, cs)| cs.iter().cloned()));
                }
                SelectItem::QualifiedWildcard(
                    sqlparser::ast::SelectItemQualifiedWildcardKind::ObjectName(n),
                    o,
                ) if *o == Default::default() => {
                    let named = object_name(n);
                    let Some((_, cs)) = relations.iter().find(|(by, _)| goes_by(by, &named)) else {
                        return Ok(None);
                    };
                    out.extend(cs.iter().cloned());
                }
                SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                    match super::image::expanded(e) {
                        None => {
                            let name = match item {
                                SelectItem::ExprWithAlias { alias, .. } => ident(alias),
                                _ => super::pipeline::default_name(e),
                            };
                            out.push((name, typed(e)));
                        }
                        Some(sqlparser::ast::FunctionArgExpr::Expr(x)) => {
                            let mut x = x;
                            while let Expr::Nested(inner) = x {
                                x = inner;
                            }
                            let whole = match x {
                                Expr::Identifier(i) => relations.iter().find(|(by, _)| {
                                    *by == ident(i) && !columns.iter().any(|c| c.1 == ident(i))
                                }),
                                _ => None,
                            };
                            if let Some((_, cs)) = whole {
                                out.extend(cs.iter().cloned());
                                continue;
                            }
                            let Some(ColumnType::Composed(r)) = typed(x) else {
                                return Ok(None);
                            };
                            let crate::composed::Composed::Record { fields, .. } = r.def() else {
                                return Ok(None);
                            };
                            out.extend(fields.iter().map(|f| (f.name.clone(), Some(f.ty))));
                        }
                        Some(_) => return Ok(None),
                    }
                }
                _ => return Ok(None),
            }
        }
        Ok(Some(out))
    }
    let with = with_seen(q, around);
    body(catalog, &with, outer, &q.body)
}

/// An INSERT's question with each star of its SELECTs written as the columns it stands for, as
/// PostgreSQL's parser writes it out: `*` every column of each relation its FROM names, in turn,
/// `t.*` those of the one relation, a derived table's and a WITH query's read from its select list;
/// none where a star stands over anything else.
fn stars_named(catalog: &Catalog, q: &Query) -> Option<Query> {
    fn body(
        catalog: &Catalog,
        with: &[sqlparser::ast::Cte],
        b: &mut SetExpr,
        changed: &mut bool,
    ) -> Option<()> {
        match b {
            SetExpr::SetOperation { left, right, .. } => {
                body(catalog, with, left, changed)?;
                body(catalog, with, right, changed)
            }
            SetExpr::Query(q) => {
                let with = with_seen(q, with);
                body(catalog, &with, &mut q.body, changed)
            }
            SetExpr::Select(s) => {
                let starred = |i: &SelectItem| {
                    matches!(i, SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(..))
                };
                if !s.projection.iter().any(starred) {
                    return Some(());
                }
                // Each relation of its FROM, by the name it goes by, and its columns.
                derived_named(catalog, with, s).ok()?;
                let tables: Vec<(String, Vec<String>)> = from_relations(catalog, with, &s.from)
                    .ok()??
                    .into_iter()
                    .map(|(by, cs)| (by, cs.into_iter().map(|(n, _)| n).collect()))
                    .collect();
                let item = |by: &str, c: &str| {
                    let column = Ident::with_quote('"', c);
                    SelectItem::UnnamedExpr(match by {
                        "" => Expr::Identifier(column),
                        by => Expr::CompoundIdentifier(vec![Ident::with_quote('"', by), column]),
                    })
                };
                let mut out = Vec::new();
                for i in std::mem::take(&mut s.projection) {
                    match i {
                        SelectItem::Wildcard(o) if o == Default::default() => {
                            for (by, columns) in &tables {
                                out.extend(columns.iter().map(|c| item(by, c)));
                            }
                        }
                        SelectItem::QualifiedWildcard(
                            sqlparser::ast::SelectItemQualifiedWildcardKind::ObjectName(n),
                            o,
                        ) if o == Default::default() => {
                            let named = crate::catalog::object_name(&n);
                            let (by, columns) =
                                tables.iter().find(|(by, _)| goes_by(by, &named))?;
                            out.extend(columns.iter().map(|c| item(by, c)));
                        }
                        SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(..) => return None,
                        other => out.push(other),
                    }
                }
                s.projection = out;
                *changed = true;
                Some(())
            }
            _ => Some(()),
        }
    }
    let mut q = q.clone();
    let mut changed = false;
    let with = with_seen(&q, &[]);
    body(catalog, &with, &mut q.body, &mut changed)?;
    changed.then_some(q)
}

/// Each derived table of a SELECT's FROM that a star writes out given a name where it has none,
/// and where its columns repeat a name, one of its own for each column past the first bearing it,
/// in names no statement can write: the star takes its columns by place, its written list by name.
fn derived_named(
    catalog: &Catalog,
    with: &[sqlparser::ast::Cte],
    s: &mut sqlparser::ast::Select,
) -> Result<()> {
    use sqlparser::ast::{TableAlias, TableAliasColumnDef};
    const UNWRITTEN: char = '\u{5}';
    let listed = |names: Vec<String>| -> Vec<TableAliasColumnDef> {
        names
            .into_iter()
            .map(|n| TableAliasColumnDef {
                name: Ident::with_quote('"', n),
                data_type: None,
            })
            .collect()
    };
    let mut k = 0;
    for t in &mut s.from {
        for f in std::iter::once(&mut t.relation).chain(t.joins.iter_mut().map(|j| &mut j.relation)) {
            let TableFactor::Derived {
                subquery, alias, ..
            } = f
            else {
                continue;
            };
            let Some(columns) = query_columns(catalog, with, subquery)? else {
                continue;
            };
            let mut names: Vec<String> = columns.into_iter().map(|c| c.0).collect();
            if let Some(a) = alias.as_ref() {
                for (n, c) in names.iter_mut().zip(&a.columns) {
                    *n = ident(&c.name);
                }
            }
            let mut seen = std::collections::HashSet::new();
            let mut repeated = false;
            for (i, n) in names.iter_mut().enumerate() {
                if !seen.insert(n.clone()) {
                    *n = format!("{n}{UNWRITTEN}{i}");
                    repeated = true;
                }
            }
            match alias {
                Some(a) if repeated => a.columns = listed(names),
                Some(_) => {}
                None => {
                    k += 1;
                    *alias = Some(TableAlias {
                        explicit: true,
                        at: None,
                        name: Ident::with_quote('"', format!("{UNWRITTEN}derived{k}")),
                        columns: match repeated {
                            true => listed(names),
                            false => Vec::new(),
                        },
                    });
                }
            }
        }
    }
    Ok(())
}

/// Whether a relation going by `by` is the one a star's qualifier names: by that name, or a table
/// by its name with its schema.
fn goes_by(by: &str, named: &str) -> bool {
    !by.is_empty() && (by == named || named.rsplit('.').next() == Some(by))
}

/// A question in parentheses with nothing outside them, or nothing inside them but its body, as
/// the question it holds, with the clauses written outside.
fn bare(q: &Query) -> Option<Query> {
    let SetExpr::Query(inner) = q.body.as_ref() else {
        return None;
    };
    let b = match (read_whole(q), read_whole(inner)) {
        (false, _) => (**inner).clone(),
        (true, false) => Query {
            body: inner.body.clone(),
            ..q.clone()
        },
        (true, true) => return None,
    };
    Some(bare(&b).unwrap_or(b))
}

/// An INSERT's SELECT whose list still holds a star or a row's expansion, its FROM naming more than
/// the file's tables, refused: how many columns it gives is not known before its rows are read.
fn each_named(s: &sqlparser::ast::Select) -> Result<()> {
    let named = |p: &SelectItem| match p {
        SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
            super::image::expanded(e).is_none()
        }
        _ => false,
    };
    match s.projection.iter().all(named) {
        true => Ok(()),
        false => Err(Error::new("name each column the INSERT's question returns")),
    }
}

/// How many columns a question's rows hold: its first arm's, an arm of a set operation holding
/// another number refused as PostgreSQL's parser refuses it.
fn width_of(body: &SetExpr) -> Result<usize> {
    match body {
        SetExpr::Select(s) => {
            each_named(s)?;
            Ok(s.projection.len())
        }
        SetExpr::Values(v) => Ok(v.rows.first().map_or(0, |r| r.content.len())),
        SetExpr::Query(q) => width_of(&q.body),
        SetExpr::SetOperation {
            left, op, right, ..
        } => {
            let (l, r) = (width_of(left)?, width_of(right)?);
            if l != r {
                return Err(Error::coded(
                    "42601",
                    format!("each {op} query must have the same number of columns"),
                ));
            }
            Ok(l)
        }
        other => Err(refused(&format!("an INSERT's rows of {other}"))),
    }
}

/// How many columns a question's rows hold as PostgreSQL's parse analysis reads it, each star
/// expanded over what its FROM gives, a WITH query's named columns among them; none where that
/// reading does not read it.
fn analyzed_width(catalog: &Catalog, q: &Query) -> Option<usize> {
    let _release = super::handed::releasing(catalog);
    let _named = crate::oids::named(catalog.oids.clone());
    let cat = crate::deparse::cat::Cat::of(catalog);
    let analyzed = crate::deparse::query::statement(&cat, &Sql::Query(Box::new(q.clone()))).ok()?;
    Some(analyzed.output().count())
}

/// A DEFAULT in a VALUES list of a question, refused as PostgreSQL refuses one outside an INSERT's
/// own VALUES.
fn defaults_refused(body: &SetExpr) -> Result<()> {
    match body {
        SetExpr::Values(v) if v.rows.iter().any(|r| r.content.iter().any(is_default)) => Err(
            Error::coded("42601", "DEFAULT is not allowed in this context"),
        ),
        SetExpr::Query(q) => defaults_refused(&q.body),
        SetExpr::SetOperation { left, right, .. } => {
            defaults_refused(left)?;
            defaults_refused(right)
        }
        _ => Ok(()),
    }
}

/// An INSERT's rows as any other question gives them (a set operation, VALUES with a WITH or sorted
/// or cut), each of its columns given in turn to the columns named, typed as the question types it.
/// Where the statement calls the sequence functions, the DEFAULTs a sequence hands out are drawn by
/// the question after each row's own columns.
fn any_question(
    catalog: &Catalog,
    table: &Table,
    q: &Query,
    columns: &[usize],
    listed: bool,
    statement: &str,
) -> Result<Source> {
    let width = match width_of(&q.body) {
        Ok(width) => width,
        Err(e) => analyzed_width(catalog, q).ok_or(e)?,
    };
    let columns = filled(columns, width, listed)?;
    defaults_refused(&q.body)?;
    let mut fill = vec![Fill::Default; table.columns.len()];
    for (k, &c) in columns.iter().enumerate() {
        fill[c] = Fill::Answer(k);
    }
    let mut items: Vec<SelectItem> = Vec::new();
    if calls_sequences(catalog, statement) {
        for (c, col) in table.columns.iter().enumerate() {
            if !matches!(fill[c], Fill::Default) {
                continue;
            }
            if let Some(item) = draw_item(catalog, col) {
                fill[c] = Fill::Drawn(width + items.len());
                items.push(SelectItem::UnnamedExpr(super::image::parse_expr(&item)?));
            }
        }
    }
    // Read as a SELECT over it, so that its rows come one at a time where they can.
    let question = made_after(catalog, q, width, &items)?;
    Ok(Source::Query { question, fill })
}

/// A question making `items` after each row of `q`'s own columns, read over `q`'s rows as a table
/// of `width` columns is read. Where `q` calls the sequence functions itself and its rows come one
/// at a time from a UNION ALL of SELECTs and VALUES lists, the items are made in each arm instead,
/// so that its calls and theirs take turns row by row, as 18.6 makes them.
fn made_after(catalog: &Catalog, q: &Query, width: usize, items: &[SelectItem]) -> Result<String> {
    let mut inner = q.clone();
    let spread = calls_sequences(catalog, &q.to_string()) && appended(&mut inner, items);
    let named = width + if spread { items.len() } else { 0 };
    let mut outer: Vec<String> = (1..=width).map(|k| format!("\"*SELECT*\".\"{k}\"")).collect();
    for (j, item) in items.iter().enumerate() {
        outer.push(match (spread, item) {
            (false, _) => item.to_string(),
            (true, SelectItem::ExprWithAlias { alias, .. }) => {
                format!("\"*SELECT*\".\"{}\" AS {alias}", width + j + 1)
            }
            (true, _) => format!("\"*SELECT*\".\"{}\"", width + j + 1),
        });
    }
    let names = (1..=named)
        .map(|k| format!("\"{k}\""))
        .collect::<Vec<_>>()
        .join(", ");
    Ok(format!(
        "SELECT {} FROM ({}) AS \"*SELECT*\" ({names})",
        outer.join(", "),
        match spread {
            true => &inner,
            false => q,
        }
    ))
}

/// `items` appended to each row of a question whose rows come one at a time: a SELECT, sorted or
/// cut or not, but not DISTINCT; a VALUES list or a UNION ALL of such questions, cut but not
/// sorted; none with a WITH, an OFFSET or a FETCH. False, and the question as it may be left, where
/// it is no such question.
fn appended(q: &mut Query, items: &[SelectItem]) -> bool {
    use sqlparser::ast::LimitClause;
    let offset = match &q.limit_clause {
        Some(LimitClause::LimitOffset { offset, .. }) => offset.is_some(),
        Some(LimitClause::OffsetCommaLimit { .. }) => true,
        None => false,
    };
    let sorted = q.order_by.is_some() && !matches!(q.body.as_ref(), SetExpr::Select(_));
    !(q.with.is_some() || offset || sorted || q.fetch.is_some() || !q.locks.is_empty())
        && appended_to(&mut q.body, items)
}

/// `items` appended to each row of a body, as `appended` takes it.
fn appended_to(body: &mut SetExpr, items: &[SelectItem]) -> bool {
    use sqlparser::ast::{SetOperator, SetQuantifier};
    let expr = |i: &SelectItem| match i {
        SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => e.clone(),
        _ => unreachable!("an item of an expression"),
    };
    match body {
        SetExpr::Select(s) if s.distinct.is_none() => {
            s.projection.extend(items.iter().cloned());
            true
        }
        SetExpr::Values(v) => {
            for r in &mut v.rows {
                r.content.extend(items.iter().map(expr));
            }
            true
        }
        SetExpr::Query(q) => appended(q, items),
        SetExpr::SetOperation {
            left,
            op: SetOperator::Union,
            set_quantifier: SetQuantifier::All,
            right,
        } => appended_to(left, items) && appended_to(right, items),
        _ => false,
    }
}

fn insert(catalog: &Catalog, i: &Insert) -> Result<Statement> {
    let ti = match &i.table {
        TableObject::TableName(n) => table_index(catalog, n)?,
        _ => return Err(Error::new("an INSERT names a table")),
    };
    let table = &catalog.tables[ti];
    // The columns named, each in its turn, with a subscripted one's subscripts: refused where it is
    // not the table's, or named again but where every naming subscripts it.
    let mut targets: Vec<(usize, Option<String>)> = Vec::with_capacity(i.columns.len());
    for n in &i.columns {
        let (c, subs) = match super::image::subscripted_target(n) {
            Some((name, subs)) => (column_index(table, &ObjectName::from(vec![name]))?, Some(subs)),
            None => (column_index(table, n)?, None),
        };
        if targets
            .iter()
            .any(|(p, s)| *p == c && (s.is_none() || subs.is_none()))
        {
            return Err(Error::new(format!(
                "column \"{}\" specified more than once",
                table.columns[c].name
            )));
        }
        targets.push((c, subs));
    }
    let mut columns: Vec<usize> = Vec::with_capacity(targets.len());
    for &(c, _) in &targets {
        if !columns.contains(&c) {
            columns.push(c);
        }
    }
    if columns.is_empty() {
        columns = (0..table.own_columns().len()).collect();
    }
    let user = user_valued(table, &columns);
    // DEFAULT VALUES: one row, each column given its DEFAULT, as a VALUES row of none.
    let defaults;
    let q: &Query = match i.source.as_deref() {
        Some(q) => q,
        None => {
            let mut q = match super::image::parse_sql("VALUES (1)")?.pop() {
                Some(sqlparser::ast::Statement::Query(q)) => q,
                _ => unreachable!("a VALUES"),
            };
            if let SetExpr::Values(v) = q.body.as_mut() {
                v.rows[0].content.clear();
            }
            defaults = q;
            &defaults
        }
    };
    // A MERGE's source its RETURNING reads, asked after the row's own items: kept out of the
    // columns the row fills, asked after every item it takes.
    let (own, asked) = asked_after(q);
    let q = own.as_ref().unwrap_or(q);
    let unwrapped;
    let q = match bare(q) {
        Some(b) => {
            unwrapped = b;
            &unwrapped
        }
        None => q,
    };
    let named;
    let q = match rows_named(catalog, q)? {
        Some(n) => {
            named = n;
            &named
        }
        None => q,
    };
    let starred;
    let q = match stars_named(catalog, q) {
        Some(s) => {
            starred = s;
            &starred
        }
        None => q,
    };
    let assigned;
    let q = match targets.iter().any(|(_, s)| s.is_some()) {
        true => {
            assigned = subscripts_written(table, &targets, q)?;
            &assigned
        }
        false => q,
    };
    if q
        .with
        .as_ref()
        .is_some_and(|w| w.cte_tables.iter().any(|c| writes_query(&c.query)))
    {
        return Err(Error::coded(
            "0A000",
            "WITH clause containing a data-modifying statement must be at the top level",
        ));
    }
    let source = match q.body.as_ref() {
        SetExpr::Values(v) if !read_whole(q) => {
            let width = v.rows.first().map_or(0, |r| r.content.len());
            // A list of several rows takes no set-returning function, each row read before its
            // length is.
            for r in &v.rows {
                if v.rows.len() > 1 {
                    for e in &r.content {
                        super::pipeline::sets_refused(e, "VALUES")?;
                    }
                }
                if r.content.len() != width {
                    return Err(Error::new("VALUES lists must all be the same length"));
                }
            }
            let columns = filled(&columns, width, !i.columns.is_empty())?;
            let mut rows = Vec::with_capacity(v.rows.len());
            let mut computed = false;
            for r in &v.rows {
                let mut row = vec![Fill::Default; table.columns.len()];
                for (&c, e) in columns.iter().zip(&r.content) {
                    row[c] = if is_default(e) {
                        Fill::Default
                    } else {
                        match literal_or_computed(e, table, c)? {
                            Some(d) => Fill::Literal(d),
                            None => {
                                computed = true;
                                Fill::Expression(super::image::written(e))
                            }
                        }
                    };
                    // Under OVERRIDING USER VALUE its DEFAULT: one row's value is taken out once
                    // read for its type, a value of several rows computed in its place first.
                    if user.contains(&c)
                        && (v.rows.len() == 1 || !matches!(row[c], Fill::Expression(_)))
                    {
                        row[c] = Fill::Default;
                    }
                }
                rows.push(row);
            }
            match computed {
                false => Source::Filled(rows),
                true => {
                    // One row holding a set is a select list, as 18.6 reads it: its DEFAULTs a
                    // sequence hands out are drawn inside its question, row by row.
                    let set = v.rows.len() == 1
                        && v.rows[0].content.iter().any(super::pipeline::holds_set);
                    let draws = set || calls_sequences(catalog, &i.to_string());
                    Source::Computed(computed_rows(catalog, table, rows, &columns, draws, &user))
                }
            }
        }
        SetExpr::Select(s) if each_named(s).is_ok() || q.with.is_none() => {
            each_named(s)?;
            let columns = filled(&columns, s.projection.len(), !i.columns.is_empty())?;
            let mut fill = vec![Fill::Default; table.columns.len()];
            let mut kept = Vec::new();
            let texts = made_text(q, s);
            for (k, (&c, item)) in columns.iter().zip(&s.projection).enumerate() {
                let (SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. }) = item
                else {
                    unreachable!("an item each_named takes")
                };
                let col = &table.columns[c];
                if texts.contains(&k)
                    && of_no_type(e)
                    && !crate::catalog::assignable(ColumnType::Text(None), col.ty)
                {
                    return Err(crate::error::not_assigned(
                        &col.name,
                        &super::typed::type_name(col.ty),
                        "text",
                    ));
                }
                let given = literal_or_computed(e, table, c)?;
                // Under OVERRIDING USER VALUE its DEFAULT, its value made only where it makes a
                // set or may draw, as 18.6 leaves an output nothing reads unmade.
                if user.contains(&c) {
                    if given.is_none()
                        && (super::pipeline::holds_set(e)
                            || super::outputs::calls_volatile(e, catalog.release))
                    {
                        kept.push(item.clone());
                    }
                    continue;
                }
                match given {
                    Some(d) => fill[c] = Fill::Literal(d),
                    None => {
                        fill[c] = Fill::Answer(kept.len());
                        kept.push(item.clone());
                    }
                }
            }
            // Where the statement calls the sequence functions, each DEFAULT a sequence hands out
            // is drawn by the question too, after the row's own items, as 18.6 draws a row's
            // DEFAULTs after its question's calls for that row. A DISTINCT question makes its
            // rows whole before any is written, and its DEFAULTs are drawn after it, as 18.6
            // draws them.
            if !super::pipeline::says_distinct(s) && calls_sequences(catalog, &i.to_string()) {
                for (c, col) in table.columns.iter().enumerate() {
                    if !matches!(fill[c], Fill::Default) {
                        continue;
                    }
                    if let Some(item) = draw_item(catalog, col) {
                        fill[c] = Fill::Drawn(kept.len());
                        kept.push(SelectItem::UnnamedExpr(super::image::parse_expr(&item)?));
                    }
                }
            }
            // A question of constants alone still returns a row for each row it reads, or one
            // where it reads none: an item no column takes stands for them.
            if kept.is_empty() {
                kept.push(SelectItem::UnnamedExpr(super::image::parse_expr("NULL")?));
            }
            kept.extend(asked.iter().cloned());
            let mut reduced = q.clone();
            if let SetExpr::Select(s) = reduced.body.as_mut() {
                s.projection = kept;
            }
            Source::Select {
                question: super::image::written(&reduced),
                fill,
            }
        }
        _ => {
            let mut source = any_question(
                catalog,
                table,
                q,
                &columns,
                !i.columns.is_empty(),
                &i.to_string(),
            )?;
            if let Source::Query { fill, .. } = &mut source {
                for &c in &user {
                    fill[c] = Fill::Default;
                }
            }
            source
        }
    };
    let st = Statement::Insert {
        table: ti,
        source,
        overriding: false,
    };
    let Some(on) = &i.on else {
        return Ok(st);
    };
    let sqlparser::ast::OnInsert::OnConflict(c) = on else {
        return Err(refused("ON DUPLICATE KEY UPDATE"));
    };
    use sqlparser::ast::{ConflictTarget, OnConflictAction};
    let update = match &c.action {
        OnConflictAction::DoNothing => None,
        OnConflictAction::DoUpdate(d) => {
            // ON CONFLICT reads each value on the proposed and existing rows, no question asked; a
            // list's sub-SELECT asked once for each row it sets.
            let (sets, rows) = sets_of(catalog, table, &table.name, &d.assignments)?;
            Some((sets, d.selection.as_ref().map(super::image::written), rows))
        }
    };
    let bare = table.name.rsplit('.').next().unwrap_or(&table.name);
    // The orders a proposed row is looked up on, as PostgreSQL's parser infers them: every unique
    // one, no partial one, whose columns are the target's, or the constraint named; every unique
    // one where DO NOTHING names none.
    let arbiter = match &c.conflict_target {
        None if update.is_some() => {
            return Err(Error::new(
                "ON CONFLICT DO UPDATE requires inference specification or constraint name",
            ))
        }
        None => None,
        Some(ConflictTarget::Columns(cols)) => {
            let mut want = cols
                .iter()
                .map(|n| column_index(table, &ObjectName(vec![ObjectNamePart::Identifier(n.clone())])))
                .collect::<Result<Vec<_>>>()?;
            want.sort_unstable();
            want.dedup();
            let found: Vec<usize> = (0..table.orders.len())
                .filter(|&i| {
                    let o = &table.orders[i];
                    let mut have: Vec<usize> = o.levels.iter().map(|l| l.column()).collect();
                    have.sort_unstable();
                    o.unique && o.predicate.is_none() && have == want
                        && catalog.hierarchy.key_valid(catalog, &table.name, &o.name)
                })
                .collect();
            if found.is_empty() {
                return Err(Error::new(
                    "there is no unique or exclusion constraint matching the ON CONFLICT \
                     specification",
                ));
            }
            Some(found)
        }
        Some(ConflictTarget::OnConstraint(n)) if object_name(n).starts_with(INFERRED) => {
            let by = match &i.table_alias {
                Some(a) => ident(&a.alias),
                None => bare.to_string(),
            };
            let inference = inference(&object_name(n)[INFERRED.len()..])?;
            Some(inferred_arbiters(catalog, table, &by, &inference)?)
        }
        Some(ConflictTarget::OnConstraint(n)) => {
            let n = object_name(n);
            Some(
                table
                    .orders
                    .iter()
                    .position(|o| o.unique && o.name == n)
                    .ok_or_else(|| {
                        Error::new(format!(
                            "constraint \"{n}\" for table \"{bare}\" does not exist"
                        ))
                    })
                    .and_then(|o| match catalog.hierarchy.key_valid(catalog, &table.name, &n) {
                        true => Ok(vec![o]),
                        false => Err(Error::coded(
                            "42P10",
                            "there is no unique or exclusion constraint matching the ON CONFLICT \
                             specification",
                        )),
                    })?,
            )
        }
    };
    let alias = match &i.table_alias {
        Some(a) => ident(&a.alias),
        None => bare.to_string(),
    };
    Ok(Statement::OnConflict {
        insert: Box::new(st),
        alias,
        arbiter,
        update,
    })
}

/// The refusal of a list of columns assigned from one sub-SELECT where it is not read.
fn one_select_refused() -> Error {
    refused("a list of columns assigned from one sub-SELECT, read once a row for all of them,")
}

/// A sub-SELECT a list of `n` columns is assigned from, as the one value a row of its items makes,
/// `(SELECT ROW(x, y) …)`: read once a row, a scalar sub-SELECT's rules its own (no row NULL, more
/// than one refused); its width held to the list's first, as PostgreSQL's parser holds it. Each
/// item typed before any row, over its FROM's columns and the `outer` ones of the row it sets (a
/// type not read none). A star stands for the columns it names, an expansion `(x).*` for each
/// field of `x`, as PostgreSQL's parser writes them out.
fn one_select_row(
    catalog: &Catalog,
    outer: &[(Option<String>, String, Option<ColumnType>)],
    q: &Query,
    n: usize,
) -> Result<(String, Vec<Option<ColumnType>>)> {
    let written = stars_named(catalog, q);
    let q = written.as_ref().unwrap_or(q);
    let SetExpr::Select(s) = q.body.as_ref() else {
        return Err(one_select_refused());
    };
    let mut items = Vec::with_capacity(s.projection.len());
    for i in &s.projection {
        match i {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                match super::image::expanded(e) {
                    None => items.push(super::image::written(e)),
                    // Its fields, by the names the expansion gives them.
                    Some(sqlparser::ast::FunctionArgExpr::Expr(x)) => {
                        let mut one = q.clone();
                        if let SetExpr::Select(s) = one.body.as_mut() {
                            s.projection = vec![i.clone()];
                        }
                        let fields = query_columns_seeing(catalog, &[], outer, &one)?
                            .ok_or_else(one_select_refused)?;
                        let mut x = x;
                        while let Expr::Nested(inner) = x {
                            x = inner;
                        }
                        items.extend(fields.iter().map(|(f, _)| {
                            format!("({}).{}", super::image::written(x), super::relations::quote(f))
                        }));
                    }
                    Some(_) => return Err(one_select_refused()),
                }
            }
            _ => return Err(one_select_refused()),
        }
    }
    if items.len() != n {
        return Err(Error::coded(
            "42601",
            "number of columns does not match number of values",
        ));
    }
    let types = match query_columns_seeing(catalog, &[], outer, q)? {
        Some(columns) => columns.into_iter().map(|c| c.1).collect(),
        None => vec![None; n],
    };
    let mut row = q.clone();
    if let SetExpr::Select(s) = row.body.as_mut() {
        s.projection = vec![SelectItem::UnnamedExpr(super::image::parse_expr(&format!(
            "ROW({})",
            items.join(", ")
        ))?)];
    }
    Ok((format!("({row})"), types))
}

/// An UPDATE's SET, each column to its DEFAULT, a literal, or an expression read on the row; a
/// list of columns from one sub-SELECT each `Fill::Field` of a row among the sub-SELECTs it gives
/// after them, in turn, read once a row.
fn sets_of(
    catalog: &Catalog,
    table: &Table,
    by: &str,
    assignments: &[sqlparser::ast::Assignment],
) -> Result<(Vec<(usize, Fill)>, Vec<String>)> {
    // The row it sets, by the name the statement reads the table by, as a sub-SELECT names it.
    let outer: Vec<(Option<String>, String, Option<ColumnType>)> = table
        .own_columns()
        .iter()
        .map(|c| (Some(by.to_string()), c.name.clone(), Some(c.ty)))
        .collect();
    let mut sets: Vec<(usize, Fill)> = Vec::new();
    let mut rows: Vec<String> = Vec::new();
    let once = |sets: &[(usize, Fill)], c: usize| -> Result<()> {
        match sets.iter().any(|(s, _)| *s == c) {
            true => Err(Error::new(format!(
                "multiple assignments to same column \"{}\"",
                table.columns[c].name
            ))),
            false => Ok(()),
        }
    };
    // Each composite column some of whose fields are set, the fields with their values.
    let mut fields: Vec<(usize, Vec<(usize, &Expr)>)> = Vec::new();
    for a in assignments {
        let c = match &a.target {
            // A name of two parts is a composite column's field, as PostgreSQL reads it.
            AssignmentTarget::ColumnName(n) if n.0.len() > 1 => {
                let (c, f) = field_index(table, n)?;
                let at = match fields.iter().position(|(k, _)| *k == c) {
                    Some(at) => at,
                    None => {
                        fields.push((c, Vec::new()));
                        fields.len() - 1
                    }
                };
                // A field set twice takes the later value, as PostgreSQL's rewriter merges them.
                fields[at].1.retain(|(g, _)| *g != f);
                fields[at].1.push((f, &a.value));
                continue;
            }
            AssignmentTarget::ColumnName(n) => column_index(table, n)?,
            // A list a row of as many values assigns is read as its columns' own assignments
            // (`image::tuples_assigned`): what is left is refused as PostgreSQL refuses it, but a
            // sub-SELECT, which 18.6 reads once a row for all its columns.
            AssignmentTarget::Tuple(names) => {
                match &a.value {
                    Expr::Subquery(q) => {
                        let (row, types) = one_select_row(catalog, &outer, q, names.len())?;
                        rows.push(row);
                        for (j, n) in names.iter().enumerate() {
                            let c = column_index(table, n)?;
                            once(&sets, c)?;
                            sets.push((c, Fill::Field(rows.len() - 1, j, types[j])));
                        }
                        continue;
                    }
                    v if super::pipeline::row_parts(v).is_some() => {
                        return Err(Error::coded(
                            "42601",
                            "number of columns does not match number of values",
                        ))
                    }
                    _ => {
                        return Err(Error::coded(
                            "0A000",
                            "source for a multiple-column UPDATE item must be a sub-SELECT or \
                             ROW() expression",
                        ))
                    }
                }
            }
        };
        once(&sets, c)?;
        if is_default(&a.value) {
            sets.push((c, Fill::Default));
        } else {
            // A literal its column does not read is computed and assigned, as an INSERT's is.
            match literal_or_computed(&a.value, table, c)? {
                Some(d) => sets.push((c, Fill::Literal(d))),
                None => sets.push((c, Fill::Expression(super::image::written(&a.value)))),
            }
        }
    }
    // A composite column whose fields are set: the row of its type, each field set its value and
    // every other the one the row holds.
    for (c, set) in fields {
        once(&sets, c)?;
        let ColumnType::Composed(r) = table.columns[c].ty else {
            unreachable!("a composite's column")
        };
        let crate::composed::Composed::Record { name, fields } = r.def() else {
            unreachable!("a composite's type")
        };
        let column = super::relations::quote(&table.columns[c].name);
        let values: Vec<String> = fields
            .iter()
            .enumerate()
            .map(|(i, f)| match set.iter().find(|(g, _)| *g == i) {
                Some((_, v)) => v.to_string(),
                None => format!("({column}).{}", super::relations::quote(&f.name)),
            })
            .collect();
        let ty = name.split('.').map(super::relations::quote).collect::<Vec<_>>().join(".");
        sets.push((c, Fill::Expression(format!("ROW({})::{ty}", values.join(", ")))));
    }
    Ok((sets, rows))
}

/// A SET's column and its field, by a name of two parts: the column the first names, of a composite
/// type, and the field the second names in it; refused in PostgreSQL's words where the column is
/// no composite's or its type holds no such field, and where the name goes past a field.
fn field_index(table: &Table, name: &ObjectName) -> Result<(usize, usize)> {
    let parts: Vec<String> = name
        .0
        .iter()
        .map(|p| match p {
            ObjectNamePart::Identifier(i) => Ok(ident(i)),
            _ => Err(Error::new(format!("{name} is not a column"))),
        })
        .collect::<Result<_>>()?;
    let c = column_index(table, &ObjectName(vec![name.0[0].clone()]))?;
    let column = &table.columns[c];
    let field = &parts[1];
    let fields = match column.ty {
        ColumnType::Composed(r) => match r.def() {
            crate::composed::Composed::Record { fields, .. } => Some(fields),
            _ => None,
        },
        _ => None,
    };
    let Some(fields) = fields else {
        return Err(Error::coded(
            "42804",
            format!(
                "cannot assign to field \"{field}\" of column \"{}\" because its type {} is not a \
                 composite type",
                column.name,
                super::typed::type_name(column.ty)
            ),
        ));
    };
    let Some(f) = fields.iter().position(|f| f.name == *field) else {
        return Err(Error::coded(
            "42703",
            format!(
                "cannot assign to field \"{field}\" of column \"{}\" because there is no such \
                 column in data type {}",
                column.name,
                super::typed::type_name(column.ty)
            ),
        ));
    };
    if parts.len() > 2 {
        return Err(Error::new(format!("{name}: a field of a composite's field is not read")));
    }
    Ok((c, f))
}

/// The tokens of a statement, each with where it begins and ends in the text, in bytes.
pub(crate) fn spans(sql: &str) -> Result<Vec<(sqlparser::tokenizer::Token, usize, usize)>> {
    let tokens = super::image::read_tokens(sql)?;
    let starts: Vec<usize> = std::iter::once(0)
        .chain(sql.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    // Each place walked on from the one before it, the tokens coming in order, so the text is walked
    // once; a place before the last found from its line's start.
    let mut last = (0u64, 0u64, 0usize);
    let mut at = |l: sqlparser::tokenizer::Location| -> usize {
        let (line, column) = (l.line.saturating_sub(1), l.column.saturating_sub(1));
        if (line, column) < (last.0, last.1) || line != last.0 {
            let start = starts.get(line as usize).copied().unwrap_or(sql.len());
            last = (line, 0, start);
        }
        let (mut column_at, mut byte) = (last.1, last.2);
        let mut chars = sql[byte..].chars();
        while column_at < column {
            match chars.next() {
                Some(c) => {
                    byte += c.len_utf8();
                    column_at += 1;
                }
                None => break,
            }
        }
        last = (line, column_at, byte);
        match column_at == column && byte < sql.len() {
            true => byte,
            false => sql.len(),
        }
    };
    Ok(tokens
        .into_iter()
        .map(|t| {
            let (a, b) = (at(t.span.start), at(t.span.end));
            (t.token, a, b)
        })
        .collect())
}

/// A statement with each parameter, `$1` and on, written where it stands as a quoted literal of
/// its text, or NULL for one given as NULL: unknown-typed, as PostgreSQL types a parameter a driver
/// sends with no type, and read by its context.
pub(crate) fn with_params(sql: &str, params: &[Option<String>]) -> Result<String> {
    let mut out = String::with_capacity(sql.len());
    let mut from = 0;
    for (t, a, b) in spans(sql)? {
        let sqlparser::tokenizer::Token::Placeholder(p) = t else {
            continue;
        };
        let Some(n) = p.strip_prefix('$').and_then(|n| n.parse::<usize>().ok()) else {
            continue;
        };
        let given = params
            .get(n.wrapping_sub(1))
            .ok_or_else(|| Error::new(format!("there is no parameter ${n}")))?;
        out.push_str(&sql[from..a]);
        match given {
            Some(given) => {
                out.push('\'');
                out.push_str(&given.replace('\'', "''"));
                out.push('\'');
            }
            None => out.push_str("NULL"),
        }
        from = b;
    }
    out.push_str(&sql[from..]);
    Ok(out)
}

/// The statements of a text, each as written, split on their semicolons by sqlparser's tokenizer;
/// an interval's literal as written too, read as its cast where the statement is read. Where
/// PostgreSQL's grammar refuses one of them, each is split as written, that one refused when it is
/// read, as psql sends each alone.
pub fn split(text: &str) -> Result<Vec<String>> {
    let scanned = super::spelled::scanned_split(text, crate::regs::LATEST);
    let pieces = match scanned.and_then(|t| crate::ddl::semicolons(&t)) {
        Ok(pieces) => pieces,
        Err(_) => crate::ddl::semicolons(text)?,
    };
    Ok(pieces
        .iter()
        .map(|t| crate::ddl::written(t))
        .collect())
}

/// A write held to conditions on each new row, after those it is held to already (a table's
/// policies' before its views' CHECK OPTIONs), inside its RETURNING.
fn checked(write: Statement, mut checks: Vec<(String, String)>) -> Statement {
    match write {
        _ if checks.is_empty() => write,
        Statement::Returning { write, alias, items } => Statement::Returning {
            write: Box::new(checked(*write, checks)),
            alias,
            items,
        },
        Statement::Checked { write, checks: first } => {
            checks.splice(0..0, first);
            Statement::Checked { write, checks }
        }
        write => Statement::Checked {
            write: Box::new(write),
            checks,
        },
    }
}

pub fn parse(catalog: &Catalog, sql: &str) -> Result<Statement> {
    let sql = &*super::spelled::scanned(sql, catalog.release)?;
    if let Some(e) = crate::ddl::schema_statement(sql) {
        return Err(e);
    }
    if let Some(e) = sqlparser::tokenizer::Tokenizer::new(&PostgreSqlDialect {}, sql)
        .tokenize()
        .ok()
        .and_then(|t| crate::ddl::do_refused(&t, catalog.release))
    {
        return Err(e);
    }
    if let Some(e) = crate::ddl::rules::acting(sql, catalog) {
        return Err(e);
    }
    if let Some(e) = crate::ddl::beside_the_schemas(sql) {
        return Err(e);
    }
    // A declaration goes to the catalog as written, where the snail reads what sqlparser does not.
    if let Some(kind) = crate::ddl::declares(sql) {
        let ddl = sql.trim().trim_end_matches(';').trim_end().to_string();
        if crate::ddl::statements(&ddl)?.len() != 1 {
            return Err(Error::new("one statement at a time"));
        }
        // A body of LANGUAGE sql after AS, its labels as the file's release reads them.
        super::spelled::labels_at_release(&ddl, catalog.release)?;
        return Ok(Statement::Declare { ddl, kind });
    }
    let tokens = super::image::read_plain(sql)?;
    if let Some(st) = transaction_statement(&tokens)? {
        return Ok(st);
    }
    if let Some(read) = crate::ddl::set_constraints(&tokens) {
        let (names, deferred) = read?;
        return Ok(Statement::Constraints { names, deferred });
    }
    if let Some(read) = crate::ddl::truncate(&tokens) {
        return truncated(catalog, read?);
    }
    if let Some(said) = super::session::said(catalog, sql, &tokens)? {
        return Ok(Statement::Session(said));
    }
    if let Some((text, system)) = overriding(&tokens)? {
        let _user = UserValue::set(!system);
        let mut st = parse(catalog, &text)?;
        if let Statement::Insert { overriding, .. } = st.written_mut() {
            *overriding = system;
        }
        return Ok(st);
    }
    if let Some(text) = conflict_named(&tokens) {
        return parse(catalog, &text);
    }
    // A question with locking clauses is asked as it stands: sqlparser reads only two of them.
    let first = tokens
        .iter()
        .find(|t| !matches!(t, sqlparser::tokenizer::Token::Whitespace(_)));
    let select = matches!(first, Some(sqlparser::tokenizer::Token::Word(w)) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case("select"));
    if select && super::locking::clauses(sql)?.is_some() {
        return Ok(Statement::Question {
            question: sql.trim().trim_end_matches(';').trim_end().to_string(),
        });
    }
    super::question::unlocked_words(sql)?;
    let bound = crate::grammar::bound(sql);
    let statements =
        super::image::parse_sql(&super::spelled::spelled(bound.as_deref().unwrap_or(sql))?)?;
    let s = match statements.as_slice() {
        [s] => s,
        _ => return Err(Error::new("one statement at a time")),
    };
    collations_named(catalog, s)?;
    // A materialized view's rows are written only by its own making.
    if let Some(m) = super::updatable::materialized_written(catalog, s) {
        if !super::made::making() {
            return Err(Error::coded(
                "42809",
                format!("cannot change materialized view \"{m}\""),
            ));
        }
    }
    // A write to a view is the write to the table under it, its views' CHECK OPTIONs held to.
    if super::updatable::writes_a_view(catalog, s) {
        let (st, checks) = super::updatable::rewritten(catalog, s)?;
        let checks: Vec<(String, String)> =
            checks.into_iter().map(|(v, e)| (v, super::image::written(&e))).collect();
        return Ok(checked(parse(catalog, &super::image::written(&st))?, checks));
    }
    // A write on a table whose row-level security policies act, read through them.
    if let Some((text, checks)) = super::policed::write(catalog, s)? {
        let st = {
            let _applied = super::policed::applied();
            parse(catalog, &text)?
        };
        return Ok(checked(st, checks));
    }
    match s {
        Sql::Commit { chain: false, .. } => Ok(Statement::Commit),
        Sql::Rollback {
            chain: false,
            savepoint: None,
        } => Ok(Statement::Rollback),
        Sql::Commit { chain: true, .. } => Ok(Statement::Session(super::session::Said::Chain {
            commit: true,
        })),
        Sql::Rollback {
            chain: true,
            savepoint: None,
        } => Ok(Statement::Session(super::session::Said::Chain {
            commit: false,
        })),
        Sql::Rollback {
            chain: true,
            savepoint: Some(_),
        } => Err(Error::new("syntax error at or near \"TO\"")),
        Sql::Rollback {
            savepoint: Some(name),
            ..
        } => Ok(Statement::Session(super::session::Said::RollbackTo {
            name: ident(name),
        })),
        Sql::Savepoint { name } => Ok(Statement::Session(super::session::Said::Savepoint {
            name: ident(name),
        })),
        Sql::ReleaseSavepoint { name } => Ok(Statement::Session(super::session::Said::Release {
            name: ident(name),
        })),
        Sql::Insert(i) => {
            let alias = match (&i.table_alias, &i.table) {
                (Some(a), _) => ident(&a.alias),
                (None, TableObject::TableName(n)) => {
                    let n = object_name(n);
                    n.rsplit('.').next().unwrap_or(&n).to_string()
                }
                _ => String::new(),
            };
            let write = insert(catalog, i)?;
            sets_refused_in(None, &i.returning)?;
            Ok(returning(write, alias, &i.returning))
        }
        Sql::Update(u) => {
            if !u.order_by.is_empty() || u.limit.is_some() {
                return Err(refused("an UPDATE with ORDER BY or LIMIT"));
            }
            let ti = one_table(catalog, &u.table)?;
            // Its WHERE, its RETURNING, then the values it sets, as PostgreSQL's parser reads them.
            sets_refused_in(u.selection.as_ref(), &u.returning)?;
            for a in &u.assignments {
                super::pipeline::sets_refused(&a.value, "UPDATE")?;
            }
            let table = &catalog.tables[ti];
            let (mut sets, rows) = sets_of(catalog, table, &read_as(&u.table), &u.assignments)?;
            // A value that calls the file's VOLATILE functions reading relations beside a subquery,
            // or beside a call of another of its functions reading relations: those read on the
            // statement's snapshot as the finder's answers, the value read on each row as the write
            // comes to it, from them and the rows changed before it.
            if u.from.is_none() && rows.is_empty() {
                let mut asked: Vec<String> = Vec::new();
                let mut mixed = true;
                for (_, f) in sets.iter_mut() {
                    let Fill::Expression(text) = f else {
                        continue;
                    };
                    let mut e = super::image::parse_expr(text)?;
                    let base = asked.len();
                    let named = |i: usize| format!("{}{}", super::change::ASKED, base + i);
                    let parts = super::own::snapshot_parts(catalog, &mut e, &named);
                    if parts.is_empty() {
                        let mut found = Vec::new();
                        super::pipeline::subqueries_in(&e, &mut found);
                        mixed &= found.is_empty() && !super::own::reads_relations(catalog, &e)
                            || super::own::sees_its_write(catalog, &e);
                        continue;
                    }
                    asked.extend(parts.iter().map(|p| format!("({p})")));
                    *f = Fill::Expression(super::image::written(&e));
                }
                if !asked.is_empty() && mixed {
                    let find = joined_finder(table, &u.table, &[], &asked, u.selection.as_ref());
                    let set = Statement::Set {
                        table: ti,
                        find,
                        sets,
                    };
                    return Ok(returning(set, read_as(&u.table), &u.returning));
                }
                if !asked.is_empty() {
                    let (again, _) =
                        sets_of(catalog, table, &read_as(&u.table), &u.assignments)?;
                    sets = again;
                }
            }
            // A value set by a subquery, or by a function of the file whose body reads relations,
            // is read on the row it changes, as a FROM's are, over a FROM listing nothing more;
            // but where its values read relations through the file's volatile functions alone,
            // each row's are read once the rows before it are written.
            let reads_a_set = u.assignments.iter().any(|a| {
                let mut found = Vec::new();
                super::pipeline::subqueries_in(&a.value, &mut found);
                !found.is_empty() || super::own::reads_relations(catalog, &a.value)
            }) && !(u.from.is_none() && super::own::sees_its_write(catalog, &u.assignments));
            let none = sqlparser::ast::UpdateTableFromKind::AfterSet(Vec::new());
            let from = match (&u.from, reads_a_set) {
                (None, true) => Some(&none),
                (from, _) => from.as_ref(),
            };
            let find = match from {
                None if !rows.is_empty() => return Err(one_select_refused()),
                None => finder(table, &u.table, u.selection.as_ref()),
                // Joined with its FROM: each expression set read on the joined row, an answer of
                // the question that finds the rows, or, where it draws, made as its row is written
                // from the answers it reads; each list's sub-SELECT one answer after them.
                Some(from) => {
                    let (sqlparser::ast::UpdateTableFromKind::BeforeSet(from)
                    | sqlparser::ast::UpdateTableFromKind::AfterSet(from)) = from;
                    let mut asked = Vec::new();
                    let by = read_as(&u.table);
                    for (_, f) in sets.iter_mut() {
                        if let Fill::Expression(e) = f {
                            match drawn_beside(catalog, table, &by, e, &mut asked)? {
                                Some(drawn) => *e = drawn,
                                None => {
                                    asked.push(format!("({e})"));
                                    *f = Fill::Answer(asked.len() - 1);
                                }
                            }
                        }
                    }
                    let base = asked.len();
                    asked.extend(rows);
                    for (_, f) in sets.iter_mut() {
                        if let Fill::Field(r, _, _) = f {
                            *r += base;
                        }
                    }
                    asked.extend(returned_from(catalog, from, &u.returning));
                    joined_finder(table, &u.table, from, &asked, u.selection.as_ref())
                }
            };
            let set = Statement::Set {
                table: ti,
                find,
                sets,
            };
            Ok(returning(set, read_as(&u.table), &u.returning))
        }
        Sql::Delete(d) => {
            if !d.tables.is_empty() || !d.order_by.is_empty() || d.limit.is_some() {
                return Err(refused(
                    "a DELETE of several tables, or with ORDER BY or LIMIT",
                ));
            }
            let from = match &d.from {
                FromTable::WithFromKeyword(f) | FromTable::WithoutKeyword(f) => f,
            };
            let t = match from.as_slice() {
                [t] => t,
                _ => return Err(Error::new("a DELETE names one table")),
            };
            let ti = one_table(catalog, t)?;
            sets_refused_in(d.selection.as_ref(), &d.returning)?;
            let find = match &d.using {
                None => finder(&catalog.tables[ti], t, d.selection.as_ref()),
                Some(using) => {
                    let asked = returned_from(catalog, using, &d.returning);
                    joined_finder(&catalog.tables[ti], t, using, &asked, d.selection.as_ref())
                }
            };
            let delete = Statement::Delete { table: ti, find };
            Ok(returning(delete, read_as(t), &d.returning))
        }
        // A WITH of questions around an UPDATE or a DELETE: the write, that WITH on each part
        // reading it.
        Sql::Query(q) if with_on_a_write(q).is_some() => {
            parse(catalog, &with_on_a_write(q).expect("read in the guard"))
        }
        // A WITH of questions around an INSERT: the INSERT, that WITH on its own question.
        Sql::Query(q) if with_on_its_question(q).is_some() => {
            parse(catalog, &with_on_its_question(q).expect("read in the guard"))
        }
        // A WITH holding writes: each read as a statement of its own.
        Sql::Query(q)
            if q
                .with
                .as_ref()
                .is_some_and(|w| w.cte_tables.iter().any(|c| writes_query(&c.query))) =>
        {
            let mut writes = Vec::new();
            for c in &q.with.as_ref().unwrap().cte_tables {
                if !writes_query(&c.query) {
                    continue;
                }
                let written = match c.query.body.as_ref() {
                    SetExpr::Insert(s) | SetExpr::Update(s) | SetExpr::Delete(s)
                        if c.query.with.is_none() =>
                    {
                        super::image::written(s)
                    }
                    SetExpr::Merge(_) => return Err(refused("MERGE in a WITH")),
                    _ => return Err(refused("a WITH of its own on a write inside WITH")),
                };
                writes.push((ident(&c.alias.name), parse(catalog, &written)?));
            }
            Ok(Statement::Writes {
                writes,
                question: sql.trim().trim_end_matches(';').trim_end().to_string(),
            })
        }
        Sql::Query(_) => Ok(Statement::Question {
            question: sql.trim().trim_end_matches(';').trim_end().to_string(),
        }),
        Sql::Set(sqlparser::ast::Set::SingleAssignment {
            variable, values, ..
        }) => setting(&object_name(variable), values, catalog),
        Sql::Set(sqlparser::ast::Set::SetTimeZone { value, .. }) => {
            setting("timezone", std::slice::from_ref(value), catalog)
        }
        other => Err(Error::new(format!(
            "{other} is not a statement the snail writes"
        ))),
    }
}

/// The settings the snail answers under, each its name as PostgreSQL's SET takes it and its
/// value: what PostgreSQL's side of a certificate runs under too. lc_monetary is the one the file's
/// money was written under, C where it names no other; default_text_search_config the file's,
/// pg_catalog.simple where it names no other.
pub const SETTINGS: [(&str, &str); 10] = [
    ("timezone", "UTC"),
    ("datestyle", "ISO, MDY"),
    ("intervalstyle", "postgres"),
    ("extra_float_digits", "1"),
    ("bytea_output", "hex"),
    ("standard_conforming_strings", "on"),
    ("lc_monetary", "C"),
    ("lc_numeric", "C"),
    ("lc_time", "C"),
    ("default_text_search_config", crate::file::TEXT_SEARCH),
];

/// A SET of `name` to `values`: taken, changing nothing, where it sets the value the snail answers
/// under, the file's lc_monetary and default_text_search_config among them, and refused by name
/// where it sets another or a setting the snail does not read.
fn setting(name: &str, values: &[Expr], catalog: &Catalog) -> Result<Statement> {
    let name = name.to_lowercase();
    // Each value as SET reads it: a word, a quoted text or a number.
    let words: Vec<String> = values
        .iter()
        .map(|v| match v {
            Expr::Value(v) => match &v.value {
                Value::SingleQuotedString(s) | Value::Number(s, _) => s.clone(),
                Value::Boolean(b) => b.to_string(),
                other => other.to_string(),
            },
            Expr::Identifier(i) => i.value.clone(),
            other => other.to_string(),
        })
        .collect();
    fixed_setting(&name, &words, catalog.monetary, catalog.text_search)?;
    Ok(Statement::Setting { name })
}

/// A SET of a fixed setting `name` to `words`: taken where it sets the value the snail answers
/// under, `monetary` lc_monetary's and `text_search` default_text_search_config's, and refused by
/// name where it sets another or a setting the snail does not fix.
pub(super) fn fixed_setting(
    name: &str,
    words: &[String],
    monetary: crate::monetary::Monetary,
    text_search: crate::tsearch::TextSearch,
) -> Result<()> {
    let name = name.to_lowercase();
    let file = monetary.name();
    let Some(&(_, fixed)) = SETTINGS.iter().find(|(n, _)| *n == name) else {
        return Err(Error::new(format!(
            "SET {name} is not read: the snail answers under fixed settings"
        )));
    };
    let joined = words.join(", ");
    let same = match name.as_str() {
        "datestyle" => {
            // Each part of a DateStyle sets its output or its order of fields, as PostgreSQL's
            // check_datestyle reads it; the parts it does not name keep the fixed ones.
            let (mut style, mut order) = ("iso", "mdy");
            let mut known = true;
            for part in joined.split(',').map(|p| p.trim().to_lowercase()) {
                match part.as_str() {
                    "iso" | "sql" | "postgres" | "german" => {
                        style = if part == "iso" { "iso" } else { "other" }
                    }
                    "ymd" | "dmy" | "euro" | "european" => order = "other",
                    "mdy" | "us" | "noneuro" | "noneuropean" | "default" => {}
                    _ => known = false,
                }
            }
            known && style == "iso" && order == "mdy"
        }
        "standard_conforming_strings" => {
            matches!(
                joined.to_lowercase().as_str(),
                "on" | "true" | "yes" | "1" | "default"
            )
        }
        "lc_monetary" => {
            crate::monetary::Monetary::names_same(&joined, &file)
                || joined.eq_ignore_ascii_case("default")
        }
        "lc_numeric" | "lc_time" => {
            matches!(joined.as_str(), "C" | "POSIX") || joined.eq_ignore_ascii_case("default")
        }
        // The session's own setting, which the session takes or refuses as it sets it.
        "default_text_search_config" => true,
        _ => {
            joined.eq_ignore_ascii_case(fixed)
                || joined.eq_ignore_ascii_case("default")
                // A number or a word of a list as PostgreSQL's SET reads it: ` +1 ` is 1.
                || super::settings::find(crate::regs::LATEST, &name).is_some_and(|g| {
                    matches!(
                        (
                            super::settings::normalized(g, &joined),
                            super::settings::normalized(g, fixed)
                        ),
                        (Ok(a), Ok(b)) if a == b
                    )
                })
        }
    };
    let fixed = match name.as_str() {
        "lc_monetary" => file.as_str(),
        "default_text_search_config" => text_search.name(),
        _ => fixed,
    };
    if !same {
        return Err(Error::new(format!(
            "SET {name} to {joined} is refused: the snail answers under {name} {fixed}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> Catalog {
        Catalog::parse(
            "CREATE SCHEMA s; CREATE TABLE s.t (a integer NOT NULL, b text, at timestamptz, PRIMARY KEY (a));
             CREATE TABLE s.u (a integer NOT NULL, n smallint, PRIMARY KEY (a));",
        )
        .unwrap()
    }

    #[test]
    fn each_write_is_read_with_its_rows_or_the_question_that_finds_them() {
        let c = catalog();
        match parse(&c, "INSERT INTO s.t (b, a) VALUES ('x', 1), (NULL, -2)").unwrap() {
            Statement::Insert {
                table: 0,
                source: Source::Filled(rows),
                ..
            } => {
                // A column the INSERT leaves out, or gives DEFAULT, takes its DEFAULT.
                let shown: Vec<String> = rows.iter().map(|r| format!("{r:?}")).collect();
                assert_eq!(
                    shown,
                    [
                        "[Literal(Int(1)), Literal(Text(\"x\")), Default]",
                        "[Literal(Int(-2)), Literal(Null), Default]",
                    ]
                );
            }
            other => panic!("{other:?}"),
        }
        match parse(
            &c,
            "INSERT INTO s.t (a, b, at) SELECT u.a, 'y', '2020-01-02 03:04:05+00' FROM s.u u WHERE u.n = 3",
        )
        .unwrap()
        {
            Statement::Insert {
                source: Source::Select { question, fill },
                ..
            } => {
                assert_eq!(question, "SELECT u.a FROM s.u u WHERE u.n = 3");
                assert!(matches!(fill[0], Fill::Answer(0)));
                assert!(matches!(&fill[1], Fill::Literal(Datum::Text(s)) if s == "y"));
                assert!(matches!(fill[2], Fill::Literal(Datum::Int(1_577_934_245_000_000))));
            }
            other => panic!("{other:?}"),
        }
        match parse(&c, "UPDATE s.t SET b = 'z' WHERE a = 1").unwrap() {
            Statement::Set { table, find, sets } => {
                assert_eq!(table, 0);
                assert_eq!(find, "SELECT \"a\", \"b\", \"at\", ctid FROM s.t WHERE a = 1");
                assert!(matches!(&sets[..], [(1, Fill::Literal(Datum::Text(z)))] if z == "z"));
            }
            other => panic!("{other:?}"),
        }
        // A value an expression sets is read on the row's old values the finder finds.
        match parse(&c, "UPDATE s.t SET b = b || 'z', a = a + $1 WHERE a = 1").unwrap() {
            Statement::Set { find, sets, .. } => {
                assert_eq!(find, "SELECT \"a\", \"b\", \"at\", ctid FROM s.t WHERE a = 1");
                assert!(matches!(
                    &sets[..],
                    [(1, Fill::Expression(b)), (0, Fill::Expression(a))] if b == "b || 'z'" && a == "a + $1"
                ));
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            parse(&c, "DELETE FROM s.u").unwrap(),
            Statement::Delete { table: 1, .. }
        ));
        for (sql, kind) in [
            ("BEGIN", "BEGIN"),
            ("COMMIT", "COMMIT"),
            ("ROLLBACK", "ROLLBACK"),
            ("TRUNCATE s.t", "TRUNCATE TABLE"),
        ] {
            assert_eq!(parse(&c, sql).unwrap().kind(), kind);
        }
    }

    #[test]
    fn what_is_not_written_is_refused_with_its_reason() {
        let c = catalog();
        for (sql, why) in [
            (
                "INSERT INTO s.t (a) OVERRIDING VALUES (1)",
                "OVERRIDING",
            ),
            (
                "UPDATE s.t SET b = 'x', b = 'y' WHERE a = 1",
                "multiple assignments",
            ),
            ("INSERT INTO s.u (n, a) VALUES (70000, 1)", "out of range"),
            ("BEGIN; COMMIT", "one statement at a time"),
        ] {
            let e = parse(&c, sql).unwrap_err().to_string();
            assert!(e.contains(why), "{sql}: {e}");
        }
    }

    #[test]
    fn each_token_s_span_is_its_own_text_on_any_line_however_long() {
        // Over lines, characters of several bytes, and one line of 4,000 rows as warren-sling sends
        // its INSERTs: each token's span the place its line and column name, counted from its line's
        // start, and a token other than whitespace its text.
        use sqlparser::tokenizer::{Token, Tokenizer};
        let rows: Vec<String> = (0..4_000).map(|i| format!("({i}, 'ñ{i}')")).collect();
        for sql in [
            "SELECT 'é' AS a,\n  \"ü\" + 1\n\nFROM t -- ö\nWHERE x = 'ß'".to_string(),
            format!("INSERT INTO s.t (a, b) VALUES {}", rows.join(", ")),
        ] {
            let starts: Vec<usize> = std::iter::once(0)
                .chain(sql.match_indices('\n').map(|(i, _)| i + 1))
                .collect();
            let place = |l: sqlparser::tokenizer::Location| {
                let line = starts.get(l.line.saturating_sub(1) as usize).copied().unwrap_or(sql.len());
                sql[line..]
                    .char_indices()
                    .nth(l.column.saturating_sub(1) as usize)
                    .map_or(sql.len(), |(i, _)| line + i)
            };
            let located = Tokenizer::new(&PostgreSqlDialect {}, &sql)
                .tokenize_with_location()
                .unwrap();
            let found = spans(&sql).unwrap();
            assert_eq!(found.len(), located.len());
            for ((t, a, b), l) in found.iter().zip(&located) {
                assert_eq!((*a, *b), (place(l.span.start), place(l.span.end)), "{t:?}");
                if !matches!(t, Token::Whitespace(_) | Token::EOF) {
                    assert_eq!(&sql[*a..*b], t.to_string(), "{t:?} at {a}..{b}");
                }
            }
        }
    }
}
