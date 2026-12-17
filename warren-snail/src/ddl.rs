//! The DDL the snail reads itself, token by token, where sqlparser 0.63 reads it otherwise than it is
//! written, or not at all: CREATE TYPE and ALTER TYPE, CREATE DOMAIN and ALTER DOMAIN, CREATE
//! SEQUENCE and ALTER SEQUENCE, CREATE COLLATION; and, inside a CREATE TABLE, a column's identity, its
//! generation expression and its UNIQUE NULLS [NOT] DISTINCT, taken out before sqlparser reads the
//! rest. Each form refuses by name what it does not know.

use crate::catalog::{
    assignable, format_type, held_type, BodyForm, ident, level, object_name, shape, Action, Brin, Catalog,
    Check, Collation, Column, ColumnType, Crossing, Domain, DomainCheck, Fact, ForeignKey, Function,
    Generated, Identity, KeyConstraint, Level, Materialized, Method, Order, Reading, Sequence,
    SequenceType,
    Shape, StatementRead, Table, Trigger, TriggerConstraint, Type, TypeKind, View, TEXT_OPCLASSES,
};
use crate::{Error, Result};
use sqlparser::ast::helpers::stmt_create_table::CreateTableBuilder;
use std::collections::HashMap;
use sqlparser::ast::{
    ColumnOption, ConstraintCharacteristics, CreateFunctionBody, DataType, DeferrableInitial, Expr,
    FunctionArg, FunctionArgExpr, FunctionArguments, NullsDistinctOption, ObjectNamePart,
    OrderBySort, SelectItem, SetExpr, Statement, TableConstraint, Value,
};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Token, Tokenizer, Whitespace};

mod hierarchy;
mod composites;
pub(crate) mod triggers;
pub(crate) mod rules;
pub(crate) mod policies;
pub(crate) mod statistics;
pub(crate) mod tsconfigs;
pub(crate) mod wrappers;
pub(crate) mod servers;
pub(crate) mod publications;
pub(crate) mod aggregates;
pub(crate) mod operators;

/// A statement's tokens without their white space and comments, read in turn.
pub(crate) struct Cursor {
    t: Vec<Token>,
    i: usize,
}

/// An identifier as PostgreSQL keeps it: folded to lower case unless quoted.
fn folded(w: &sqlparser::tokenizer::Word) -> String {
    if w.quote_style.is_some() {
        w.value.clone()
    } else {
        w.value.to_lowercase()
    }
}

impl Cursor {
    pub(crate) fn new(tokens: &[Token]) -> Cursor {
        Cursor {
            t: tokens
                .iter()
                .filter(|t| !matches!(t, Token::Whitespace(_)))
                .cloned()
                .collect(),
            i: 0,
        }
    }

    fn peek(&self) -> Option<&Token> {
        self.t.get(self.i)
    }

    fn peek_at(&self, k: usize) -> Option<&Token> {
        self.t.get(self.i + k)
    }

    pub(crate) fn done(&self) -> bool {
        self.i >= self.t.len()
    }

    fn word_is(t: Option<&Token>, k: &str) -> bool {
        matches!(t, Some(Token::Word(w)) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(k))
    }

    pub(crate) fn is(&self, k: &str) -> bool {
        Self::word_is(self.peek(), k)
    }

    /// Takes the keyword where it comes next.
    pub(crate) fn kw(&mut self, k: &str) -> bool {
        if self.is(k) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    /// Takes the keywords where all of them come next, in turn.
    pub(crate) fn kws(&mut self, ks: &[&str]) -> bool {
        if ks
            .iter()
            .enumerate()
            .all(|(n, k)| Self::word_is(self.peek_at(n), k))
        {
            self.i += ks.len();
            true
        } else {
            false
        }
    }

    pub(crate) fn expect(&mut self, k: &str) -> Result<()> {
        if self.kw(k) {
            Ok(())
        } else {
            Err(self.wanted(k))
        }
    }

    fn wanted(&self, what: &str) -> Error {
        match self.peek() {
            Some(t) => Error::new(format!("{what} is wanted where {t} is written")),
            None => Error::new(format!("{what} is wanted where the statement ends")),
        }
    }

    fn token(&mut self, t: Token) -> bool {
        if self.peek() == Some(&t) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn expect_token(&mut self, t: Token) -> Result<()> {
        if self.token(t.clone()) {
            Ok(())
        } else {
            Err(self.wanted(&t.to_string()))
        }
    }

    /// One identifier, folded unless quoted.
    pub(crate) fn ident(&mut self) -> Result<String> {
        match self.peek() {
            Some(Token::Word(w)) => {
                let s = folded(w);
                self.i += 1;
                Ok(s)
            }
            _ => Err(self.wanted("a name")),
        }
    }

    /// A name, qualified or not, its parts folded unless quoted and joined by a period.
    pub(crate) fn name(&mut self) -> Result<String> {
        let mut parts = vec![self.ident()?];
        while self.peek() == Some(&Token::Period) {
            self.i += 1;
            parts.push(self.ident()?);
        }
        Ok(parts.join("."))
    }

    pub(crate) fn string(&mut self) -> Result<String> {
        match self.peek() {
            Some(Token::SingleQuotedString(s)) => {
                let s = s.clone();
                self.i += 1;
                Ok(s)
            }
            _ => Err(self.wanted("a quoted string")),
        }
    }

    /// A whole number, signed or not.
    pub(crate) fn integer(&mut self) -> Result<i64> {
        let neg = if self.token(Token::Minus) {
            true
        } else {
            self.token(Token::Plus);
            false
        };
        match self.peek() {
            Some(Token::Number(n, _)) => {
                let text = if neg { format!("-{n}") } else { n.clone() };
                let v = text
                    .parse::<i64>()
                    .map_err(|_| Error::new(format!("{text} is not a bigint")))?;
                self.i += 1;
                Ok(v)
            }
            _ => Err(self.wanted("a number")),
        }
    }

    /// A value an option is set to: a name, a quoted string or a number, as its text.
    fn option_value(&mut self) -> Result<String> {
        match self.peek() {
            Some(Token::SingleQuotedString(_)) => self.string(),
            Some(Token::Number(..)) | Some(Token::Minus) | Some(Token::Plus) => {
                Ok(self.integer()?.to_string())
            }
            _ => self.name(),
        }
    }

    /// The tokens inside the parentheses that come next, the parentheses taken.
    pub(crate) fn group(&mut self) -> Result<Vec<Token>> {
        self.expect_token(Token::LParen)?;
        let start = self.i;
        let mut depth = 1;
        while let Some(t) = self.peek() {
            match t {
                Token::LParen => depth += 1,
                Token::RParen => {
                    depth -= 1;
                    if depth == 0 {
                        let inner = self.t[start..self.i].to_vec();
                        self.i += 1;
                        return Ok(inner);
                    }
                }
                _ => {}
            }
            self.i += 1;
        }
        Err(Error::new("a parenthesis is left open"))
    }

    /// The tokens up to the first comma outside parentheses, or the end; the comma taken.
    fn item(&mut self) -> Vec<Token> {
        let start = self.i;
        let mut depth = 0;
        while let Some(t) = self.peek() {
            match t {
                Token::LParen | Token::LBracket => depth += 1,
                Token::RParen | Token::RBracket => depth -= 1,
                Token::Comma if depth == 0 => {
                    let out = self.t[start..self.i].to_vec();
                    self.i += 1;
                    return out;
                }
                _ => {}
            }
            self.i += 1;
        }
        self.t[start..self.i].to_vec()
    }

    /// The comma-separated items of the parentheses that come next.
    fn items(&mut self) -> Result<Vec<Vec<Token>>> {
        let inner = self.group()?;
        let mut c = Cursor { t: inner, i: 0 };
        let mut out = Vec::new();
        while !c.done() {
            out.push(c.item());
        }
        Ok(out)
    }

    /// An expression, read by sqlparser up to the first of `stops` standing outside parentheses
    /// after its first token, or the end; all of it must be read.
    pub(crate) fn expr_until(&mut self, stops: &[&str]) -> Result<Expr> {
        let start = self.i;
        let mut depth = 0;
        let mut end = self.t.len();
        for (k, t) in self.t.iter().enumerate().skip(start) {
            match t {
                Token::LParen | Token::LBracket => depth += 1,
                Token::RParen | Token::RBracket => depth -= 1,
                _ if depth == 0 && k > start && stops.iter().any(|s| Self::word_is(Some(t), s)) => {
                    end = k;
                    break;
                }
                _ => {}
            }
        }
        let e = expression(&self.t[start..end])?;
        self.i = end;
        Ok(e)
    }

    /// A data type, read by sqlparser from the tokens up to the first comma or the end.
    fn data_type_item(tokens: &[Token]) -> Result<DataType> {
        let mut p = Parser::new(&PostgreSqlDialect {}).with_tokens(tokens.to_vec());
        let dt = p.parse_data_type()?;
        if p.index() < tokens.len() {
            return Err(Error::new(format!(
                "{} is read after the type {dt}",
                text(&tokens[p.index()..])
            )));
        }
        Ok(dt)
    }

    /// A data type, read by sqlparser from where the cursor stands.
    fn data_type(&mut self) -> Result<DataType> {
        let mut p = Parser::new(&PostgreSqlDialect {}).with_tokens(self.t[self.i..].to_vec());
        let dt = p.parse_data_type()?;
        self.i += p.index();
        Ok(dt)
    }

    pub(crate) fn rest(&self) -> String {
        text(&self.t[self.i.min(self.t.len())..])
    }
}

/// Tokens as text, a space between each.
pub(crate) fn text(tokens: &[Token]) -> String {
    tokens
        .iter()
        .map(token_written)
        .collect::<Vec<_>>()
        .join(" ")
}

/// An expression read by sqlparser from tokens, every one of them read.
pub(crate) fn expression(tokens: &[Token]) -> Result<Expr> {
    if tokens.is_empty() {
        return Err(Error::new("an expression is wanted"));
    }
    let mut p = Parser::new(&crate::grammar::POSTGRES).with_tokens(tokens.to_vec());
    let e = crate::read::image::balanced(p.parse_expr()?);
    if p.index() < tokens.len() {
        return Err(Error::new(format!(
            "{} is read after the expression {e}",
            text(&tokens[p.index()..])
        )));
    }
    Ok(crate::grammar::expression_of(tokens).unwrap_or(e))
}

/// A statement the snail reads itself.
pub(crate) enum Form {
    /// COMMENT ON: the object described, and its text, none for IS NULL.
    Comment {
        target: Commented,
        text: Option<String>,
    },
    CreateType(Type),
    AlterType(String, AlterType),
    CreateDomain(Domain),
    AlterDomain(String, AlterDomain),
    CreateSequence {
        sequence: Sequence,
        if_not_exists: bool,
        options: Vec<SequenceOption>,
    },
    AlterSequence {
        name: String,
        if_exists: bool,
        options: Vec<SequenceOption>,
    },
    CreateCollation {
        collation: Collation,
        if_not_exists: bool,
    },
    CreateSchema {
        name: String,
        if_not_exists: bool,
    },
    DropRelations {
        kind: Dropped,
        /// Each relation named: its schema where the name gives one, and its own name.
        names: Vec<(Option<String>, String)>,
        if_exists: bool,
        cascade: bool,
    },
    /// DROP TYPE, or DROP DOMAIN where `domain`.
    DropTypes {
        domain: bool,
        names: Vec<TypeNamed>,
        if_exists: bool,
        cascade: bool,
    },
    /// DROP FUNCTION, PROCEDURE or ROUTINE, by `what` it says.
    DropFunctions {
        what: &'static str,
        names: Vec<FunctionNamed>,
        if_exists: bool,
        cascade: bool,
    },
    /// ALTER FUNCTION, PROCEDURE or ROUTINE, by `what` it says: the routine named, and what it
    /// does to its settings, in order.
    AlterRoutine {
        what: &'static str,
        routine: FunctionNamed,
        settings: Vec<Configured>,
    },
    /// DROP COLLATION: each name as written, its schema where it gives one.
    DropCollations {
        names: Vec<String>,
        if_exists: bool,
        cascade: bool,
    },
    /// ALTER INDEX: the relation named, as written, and what is done to it.
    AlterIndex {
        name: String,
        if_exists: bool,
        action: IndexAction,
    },
    /// ALTER SEQUENCE … RENAME TO: the sequence named, as written, and its new name.
    RenameSequence {
        name: String,
        if_exists: bool,
        to: String,
    },
    /// ALTER VIEW … RENAME TO: the view named, as written, and its new name.
    RenameView {
        name: String,
        if_exists: bool,
        to: String,
    },
    /// ALTER VIEW … RENAME [COLUMN] a TO b: the view named, as written, and its column's names.
    RenameViewColumn {
        name: String,
        if_exists: bool,
        from: String,
        to: String,
    },
    CreateTrigger(triggers::TriggerRead),
    /// DROP TRIGGER: the trigger's name and its relation's, as written.
    DropTrigger {
        name: String,
        table: String,
        if_exists: bool,
        cascade: bool,
    },
    /// ALTER TRIGGER … RENAME TO: the trigger's name, its relation's as written, and its new name.
    RenameTrigger {
        name: String,
        table: String,
        to: String,
    },
    CreateRule(rules::RuleRead),
    /// DROP RULE: the rule's name and its relation's, as written.
    DropRule {
        name: String,
        table: String,
        if_exists: bool,
        cascade: bool,
    },
    /// ALTER RULE … RENAME TO: the rule's name, its relation's as written, and its new name.
    RenameRule {
        name: String,
        table: String,
        to: String,
    },
    CreatePolicy(policies::PolicyRead),
    AlterPolicy(policies::PolicyRead),
    /// DROP POLICY: the policy's name and its table's, as written.
    DropPolicy {
        name: String,
        table: String,
        if_exists: bool,
        cascade: bool,
    },
    /// ALTER POLICY … RENAME TO: the policy's name, its table's as written, and its new name.
    RenamePolicy {
        name: String,
        table: String,
        to: String,
    },
    /// CREATE TEXT SEARCH CONFIGURATION as written.
    CreateTsConfig(tsconfigs::TsConfigRead),
    /// ALTER TEXT SEARCH CONFIGURATION: the configuration named, as written, and what is done to it.
    AlterTsConfig {
        name: String,
        action: tsconfigs::TsConfigAction,
    },
    /// DROP TEXT SEARCH CONFIGURATION: the configurations named, as written.
    DropTsConfig {
        names: Vec<String>,
        if_exists: bool,
        cascade: bool,
    },
    CreateStatistics(statistics::StatisticsRead),
    CreateAggregate(aggregates::AggregateRead),
    CreateOperator(operators::OperatorRead),
    /// DROP OPERATOR: the operators named, with their arguments' types.
    DropOperators {
        names: Vec<operators::OperatorNamed>,
        if_exists: bool,
        cascade: bool,
    },
    /// ALTER STATISTICS: the object named, as written, and what is done to it.
    AlterStatistics {
        name: String,
        if_exists: bool,
        action: statistics::StatisticsAction,
    },
    /// DROP STATISTICS: the objects named, as written.
    DropStatistics {
        names: Vec<String>,
        if_exists: bool,
        cascade: bool,
    },
    CreateWrapper(wrappers::WrapperRead),
    /// ALTER FOREIGN DATA WRAPPER: the wrapper named, and what is done to it.
    AlterWrapper {
        name: String,
        action: wrappers::WrapperAction,
    },
    /// DROP FOREIGN DATA WRAPPER: the wrappers named.
    DropWrapper {
        names: Vec<String>,
        if_exists: bool,
        cascade: bool,
    },
    CreateServer(servers::ServerRead),
    /// ALTER SERVER: the server named, and what is done to it.
    AlterServer {
        name: String,
        action: servers::ServerAction,
    },
    /// DROP SERVER: the servers named.
    DropServer {
        names: Vec<String>,
        if_exists: bool,
        cascade: bool,
    },
    CreateMapping(servers::MappingRead),
    AlterMapping(servers::MappingRead),
    DropMapping(servers::MappingRead),
    CreatePublication(publications::PublicationRead),
    /// ALTER PUBLICATION: the publication named, and what is done to it.
    AlterPublication {
        name: String,
        action: publications::PublicationAction,
    },
    /// DROP PUBLICATION: the publications named.
    DropPublication {
        names: Vec<String>,
        if_exists: bool,
        cascade: bool,
    },
}

/// What an ALTER INDEX does to its index.
#[derive(Clone, Debug)]
pub(crate) enum IndexAction {
    Rename(String),
    Tablespace(String),
    /// SET of storage parameters, each its name and its value as written, none for a name alone.
    Set(Vec<(String, Option<String>)>),
    Reset(Vec<String>),
    /// ATTACH PARTITION of a partition's index, as written.
    Attach(String),
}

/// A type a DROP TYPE or DROP DOMAIN names: its words, as a type's name is read; its schema where
/// the name gives one; and the name as PostgreSQL shows it, its parts unquoted and `[]` where it
/// names an array.
#[derive(Clone, Debug)]
pub(crate) struct TypeNamed {
    words: String,
    schema: Option<String>,
    shown: String,
}

/// The kind of relation a DROP names: DROP TABLE, VIEW, SEQUENCE or INDEX.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Dropped {
    Table,
    View,
    Materialized,
    Sequence,
    Index,
}

impl Dropped {
    /// The kind as pg_class's relkind gives it.
    fn relkind(self) -> char {
        match self {
            Dropped::Table => 'r',
            Dropped::View => 'v',
            Dropped::Materialized => 'm',
            Dropped::Sequence => 'S',
            Dropped::Index => 'i',
        }
    }

    /// The word PostgreSQL's DROP names the kind by.
    fn word(self) -> &'static str {
        match self {
            Dropped::Table => "table",
            Dropped::View => "view",
            Dropped::Materialized => "materialized view",
            Dropped::Sequence => "sequence",
            Dropped::Index => "index",
        }
    }

    fn one(self) -> &'static str {
        match self {
            Dropped::Index => "an index",
            Dropped::Table => "a table",
            Dropped::View => "a view",
            Dropped::Materialized => "a materialized view",
            Dropped::Sequence => "a sequence",
        }
    }
}

/// The HINT 18.6 gives a DROP naming a relation of another kind: the statement that drops one of
/// the kind it is.
fn drop_hint(kind: char) -> &'static str {
    match kind {
        'r' => "\nHINT:  Use DROP TABLE to remove a table.",
        'v' => "\nHINT:  Use DROP VIEW to remove a view.",
        'm' => "\nHINT:  Use DROP MATERIALIZED VIEW to remove a materialized view.",
        'S' => "\nHINT:  Use DROP SEQUENCE to remove a sequence.",
        'i' => "\nHINT:  Use DROP INDEX to remove an index.",
        'c' => "\nHINT:  Use DROP TYPE to remove a type.",
        _ => "",
    }
}

pub(crate) enum AlterType {
    AddValue {
        label: String,
        if_not_exists: bool,
        /// The label it goes before (true) or after (false).
        beside: Option<(bool, String)>,
    },
    RenameValue {
        from: String,
        to: String,
    },
    /// ADD, DROP and ALTER ATTRIBUTE of a composite, in the order written.
    Attributes(Vec<Attribute>),
    /// RENAME ATTRIBUTE a TO b.
    RenameAttribute {
        from: String,
        to: String,
    },
}

/// One of ALTER TYPE's actions on a composite's attributes.
pub(crate) enum Attribute {
    /// ADD ATTRIBUTE: its name, its type as written and its COLLATE.
    Add(String, String, Option<String>),
    /// DROP ATTRIBUTE [IF EXISTS] name, and whether CASCADE.
    Drop(String, bool, bool),
    /// ALTER ATTRIBUTE name [SET DATA] TYPE: its new type as written and its COLLATE.
    Retype(String, String, Option<String>),
}

pub(crate) enum AlterDomain {
    SetDefault(Expr),
    DropDefault,
    SetNotNull,
    DropNotNull,
    AddCheck {
        name: Option<String>,
        check: Expr,
        valid: bool,
    },
    AddNotNull {
        name: Option<String>,
    },
    DropConstraint {
        name: String,
        if_exists: bool,
    },
    RenameConstraint {
        from: String,
        to: String,
    },
    ValidateConstraint(String),
}

/// One option of a sequence, as CREATE SEQUENCE, ALTER SEQUENCE and an identity column write it.
#[derive(Clone, Debug)]
pub(crate) enum SequenceOption {
    As(SequenceType),
    Increment(i64),
    MinValue(Option<i64>),
    MaxValue(Option<i64>),
    Start(i64),
    Restart(Option<i64>),
    Cache(i64),
    Cycle(bool),
    OwnedBy(Option<(String, String)>),
    /// An identity column's sequence named.
    SequenceName(String),
}

/// Reads a statement the snail reads itself; none where it is no such form.
pub(crate) fn read(tokens: &[Token]) -> Option<Result<Form>> {
    let mut c = Cursor::new(tokens);
    if c.kws(&["CREATE", "TRIGGER"]) {
        return Some(triggers::create_trigger(&mut c, false, false));
    }
    if c.kws(&["CREATE", "OR", "REPLACE", "TRIGGER"]) {
        return Some(triggers::create_trigger(&mut c, true, false));
    }
    if c.kws(&["CREATE", "CONSTRAINT", "TRIGGER"]) {
        return Some(triggers::create_trigger(&mut c, false, true));
    }
    if c.kws(&["CREATE", "OR", "REPLACE", "CONSTRAINT", "TRIGGER"]) {
        return Some(triggers::create_trigger(&mut c, true, true));
    }
    if c.kws(&["CREATE", "RULE"]) {
        return Some(rules::create_rule(&mut c, false));
    }
    if c.kws(&["CREATE", "OR", "REPLACE", "RULE"]) {
        return Some(rules::create_rule(&mut c, true));
    }
    if c.kws(&["CREATE", "POLICY"]) {
        return Some(policies::create_policy(&mut c));
    }
    if c.kws(&["ALTER", "POLICY"]) {
        return Some(policies::alter_policy(&mut c));
    }
    if c.kws(&["DROP", "POLICY"]) {
        return Some(policies::drop_policy(&mut c));
    }
    if c.kws(&["CREATE", "TEXT", "SEARCH", "CONFIGURATION"]) {
        return Some(tsconfigs::create_config(&mut c));
    }
    if c.kws(&["ALTER", "TEXT", "SEARCH", "CONFIGURATION"]) {
        return Some(tsconfigs::alter_config(&mut c));
    }
    if c.kws(&["DROP", "TEXT", "SEARCH", "CONFIGURATION"]) {
        return Some(tsconfigs::drop_config(&mut c));
    }
    if c.kws(&["CREATE", "STATISTICS"]) {
        return Some(statistics::create_statistics(&mut c));
    }
    if c.kws(&["CREATE", "AGGREGATE"]) {
        return Some(aggregates::create_aggregate(&mut c, false));
    }
    if c.kws(&["CREATE", "OR", "REPLACE", "AGGREGATE"]) {
        return Some(aggregates::create_aggregate(&mut c, true));
    }
    if c.kws(&["DROP", "AGGREGATE"]) {
        return Some(aggregates::drop_aggregates(&mut c));
    }
    let plain_operator = Cursor::word_is(c.peek_at(1), "OPERATOR")
        && !Cursor::word_is(c.peek_at(2), "CLASS")
        && !Cursor::word_is(c.peek_at(2), "FAMILY");
    if plain_operator && c.kws(&["CREATE", "OPERATOR"]) {
        return Some(operators::create_operator(&mut c));
    }
    if plain_operator && c.kws(&["DROP", "OPERATOR"]) {
        return Some(operators::drop_operators(&mut c));
    }
    if c.kws(&["ALTER", "STATISTICS"]) {
        return Some(statistics::alter_statistics(&mut c));
    }
    if c.kws(&["DROP", "STATISTICS"]) {
        return Some(statistics::drop_statistics(&mut c));
    }
    if c.kws(&["CREATE", "FOREIGN", "DATA", "WRAPPER"]) {
        return Some(wrappers::create_wrapper(&mut c));
    }
    if c.kws(&["ALTER", "FOREIGN", "DATA", "WRAPPER"]) {
        return Some(wrappers::alter_wrapper(&mut c));
    }
    if c.kws(&["DROP", "FOREIGN", "DATA", "WRAPPER"]) {
        return Some(wrappers::drop_wrapper(&mut c));
    }
    if c.kws(&["CREATE", "SERVER"]) {
        return Some(servers::create_server(&mut c));
    }
    if c.kws(&["ALTER", "SERVER"]) {
        return Some(servers::alter_server(&mut c));
    }
    if c.kws(&["DROP", "SERVER"]) {
        return Some(servers::drop_server(&mut c));
    }
    if c.kws(&["CREATE", "USER", "MAPPING"]) {
        return Some(servers::create_mapping(&mut c));
    }
    if c.kws(&["ALTER", "USER", "MAPPING"]) {
        return Some(servers::alter_mapping(&mut c));
    }
    if c.kws(&["DROP", "USER", "MAPPING"]) {
        return Some(servers::drop_mapping(&mut c));
    }
    if c.kws(&["CREATE", "PUBLICATION"]) {
        return Some(publications::create_publication(&mut c));
    }
    if c.kws(&["ALTER", "PUBLICATION"]) {
        return Some(publications::alter_publication(&mut c));
    }
    if c.kws(&["DROP", "PUBLICATION"]) {
        return Some(publications::drop_publication(&mut c));
    }
    if c.kws(&["DROP", "RULE"]) {
        return Some(rules::drop_rule(&mut c));
    }
    if c.kws(&["ALTER", "RULE"]) {
        return Some(rules::alter_rule(&mut c));
    }
    if c.kws(&["DROP", "TRIGGER"]) {
        return Some(triggers::drop_trigger(&mut c));
    }
    if c.kws(&["ALTER", "TRIGGER"]) {
        return Some(triggers::alter_trigger(&mut c));
    }
    if c.kws(&["CREATE", "TYPE"]) {
        return Some(create_type(&mut c));
    }
    if c.kws(&["ALTER", "TYPE"]) {
        return Some(alter_type(&mut c));
    }
    if c.kws(&["CREATE", "DOMAIN"]) {
        return Some(create_domain(&mut c));
    }
    if c.kws(&["ALTER", "DOMAIN"]) {
        return Some(alter_domain(&mut c));
    }
    for kind in ["TEMP", "TEMPORARY"] {
        if c.kws(&["CREATE", kind, "SEQUENCE"]) {
            return Some(Err(Error::new(format!(
                "CREATE {kind} SEQUENCE: a snail's sequences are kept in its file, so none is \
                 temporary"
            ))));
        }
    }
    if c.kws(&["CREATE", "UNLOGGED", "SEQUENCE"]) {
        let mut made = create_sequence(&mut c);
        if let Ok(Form::CreateSequence { sequence, .. }) = &mut made {
            sequence.unlogged = true;
        }
        return Some(made);
    }
    if c.kws(&["CREATE", "SEQUENCE"]) {
        return Some(create_sequence(&mut c));
    }
    if c.kws(&["ALTER", "SEQUENCE"]) {
        return Some(alter_sequence(&mut c));
    }
    if c.kws(&["ALTER", "INDEX"]) {
        return Some(alter_index(&mut c));
    }
    if c.kws(&["ALTER", "VIEW"]) {
        return Some(alter_view(&mut c));
    }
    if c.kws(&["CREATE", "COLLATION"]) {
        return Some(create_collation(&mut c));
    }
    if c.kws(&["CREATE", "SCHEMA"]) {
        return Some(create_schema(&mut c));
    }
    for (word, domain) in [("TYPE", false), ("DOMAIN", true)] {
        if c.kws(&["DROP", word]) {
            return Some(drop_types(&mut c, domain));
        }
    }
    for what in ["FUNCTION", "PROCEDURE", "ROUTINE"] {
        if c.kws(&["DROP", what]) {
            return Some(drop_functions(&mut c, what));
        }
    }
    for routine in ["FUNCTION", "PROCEDURE", "ROUTINE"] {
        if c.kws(&["ALTER", routine]) {
            return Some(alter_routine(&mut c, routine));
        }
    }
    if c.kws(&["DROP", "COLLATION"]) {
        return Some(drop_collations(&mut c));
    }
    if c.kws(&["COMMENT", "ON"]) {
        return Some(comment_on(&mut c));
    }
    if c.kws(&["DROP", "MATERIALIZED", "VIEW"]) {
        return Some(drop_relations(&mut c, Dropped::Materialized));
    }
    for (word, kind) in [
        ("TABLE", Dropped::Table),
        ("VIEW", Dropped::View),
        ("SEQUENCE", Dropped::Sequence),
        ("INDEX", Dropped::Index),
    ] {
        if c.kws(&["DROP", word]) {
            return Some(drop_relations(&mut c, kind));
        }
    }
    None
}

/// DROP { TABLE | VIEW | SEQUENCE | INDEX [CONCURRENTLY] } [IF EXISTS] name [, …] [CASCADE |
/// RESTRICT]. CONCURRENTLY is read, and drops the index as DROP INDEX does: a snail lays an index
/// out in one round, and takes it out in one.
fn drop_relations(c: &mut Cursor, kind: Dropped) -> Result<Form> {
    let concurrently = kind == Dropped::Index && c.kw("CONCURRENTLY");
    let if_exists = c.kws(&["IF", "EXISTS"]);
    let mut names = Vec::new();
    loop {
        let first = c.ident()?;
        let name = match c.token(Token::Period) {
            true => (Some(first), c.ident()?),
            false => (None, first),
        };
        if c.peek() == Some(&Token::Period) {
            return Err(Error::new(
                "DROP TABLE names a table by its database: cross-database references are not \
                 implemented",
            ));
        }
        names.push(name);
        if !c.token(Token::Comma) {
            break;
        }
    }
    let cascade = c.kw("CASCADE");
    if !cascade {
        c.kw("RESTRICT");
    }
    end(c, &format!("DROP {}", kind.word().to_uppercase()))?;
    if concurrently && names.len() > 1 {
        return Err(Error::new(
            "DROP INDEX CONCURRENTLY does not support dropping multiple objects",
        ));
    }
    if concurrently && cascade {
        return Err(Error::new("DROP INDEX CONCURRENTLY does not support CASCADE"));
    }
    Ok(Form::DropRelations {
        kind,
        names,
        if_exists,
        cascade,
    })
}

/// CREATE SCHEMA [IF NOT EXISTS] name. AUTHORIZATION names a role, and the statements a schema is
/// made with read their names by a search path that begins with it: each refused by name.
fn create_schema(c: &mut Cursor) -> Result<Form> {
    let if_not_exists = c.kws(&["IF", "NOT", "EXISTS"]);
    let authorization = || {
        Error::new(
            "CREATE SCHEMA … AUTHORIZATION is refused: roles and privileges are the server's own, \
             and a snail has none",
        )
    };
    if c.is("AUTHORIZATION") {
        return Err(authorization());
    }
    let name = c.ident()?;
    if c.is("AUTHORIZATION") {
        return Err(authorization());
    }
    if c.is("CREATE") || c.is("GRANT") {
        return Err(Error::new(format!(
            "CREATE SCHEMA {name} {} is refused: the statements a schema is made with read their \
             names by a search path that begins with it, and a snail names each table by its \
             schema, and has no search path",
            c.rest()
        )));
    }
    end(c, "CREATE SCHEMA")?;
    Ok(Form::CreateSchema {
        name,
        if_not_exists,
    })
}

/// CREATE MATERIALIZED VIEW as its grammar reads it: its name, the names its column list gives the
/// first of its question's columns, the question as written, whether its rows are made (WITH DATA,
/// unless WITH NO DATA), and IF NOT EXISTS.
#[derive(Clone, Debug)]
pub(crate) struct MaterializedRead {
    pub(crate) name: String,
    pub(crate) columns: Vec<String>,
    pub(crate) query: String,
    pub(crate) data: bool,
    pub(crate) if_not_exists: bool,
}

/// CREATE MATERIALIZED VIEW [IF NOT EXISTS] name [(column, …)] AS question [WITH [NO] DATA]; none
/// where the words are no such statement. USING, WITH ( … ) and TABLESPACE are refused by name.
pub(crate) fn materialized_view(tokens: &[Token]) -> Option<Result<MaterializedRead>> {
    let mut c = Cursor::new(tokens);
    if !c.kws(&["CREATE", "MATERIALIZED", "VIEW"]) {
        return None;
    }
    let what = "CREATE MATERIALIZED VIEW";
    let read = (|| {
        let if_not_exists = c.kws(&["IF", "NOT", "EXISTS"]);
        let name = c.name()?;
        let mut columns = Vec::new();
        if c.peek() == Some(&Token::LParen) {
            let inner = c.group()?;
            let mut g = Cursor::new(&inner);
            loop {
                columns.push(g.ident()?);
                if !g.token(Token::Comma) {
                    break;
                }
            }
            end(&g, what)?;
        }
        if let Some(clause) = ["USING", "WITH", "TABLESPACE"].into_iter().find(|k| c.is(k)) {
            return Err(Error::new(format!("{what} {name}: {clause} is not read")));
        }
        c.expect("AS")?;
        // The question's words as written, white space among them, WITH [NO] DATA taken off its
        // end.
        let solid: Vec<usize> = (0..tokens.len())
            .filter(|&i| !matches!(tokens[i], Token::Whitespace(_)))
            .collect();
        let mut upto = solid.len();
        while upto > c.i && matches!(tokens[solid[upto - 1]], Token::SemiColon) {
            upto -= 1;
        }
        let at = |k: usize, w: &str| {
            upto >= c.i + k && Cursor::word_is(Some(&tokens[solid[upto - k]]), w)
        };
        let data = if at(3, "WITH") && at(2, "NO") && at(1, "DATA") {
            upto -= 3;
            false
        } else if at(2, "WITH") && at(1, "DATA") {
            upto -= 2;
            true
        } else {
            true
        };
        if upto <= c.i {
            return Err(Error::new(format!("{what} {name}: its question is missing")));
        }
        let query = written(&tokens[solid[c.i]..=solid[upto - 1]]);
        Ok(MaterializedRead {
            name,
            columns,
            query,
            data,
            if_not_exists,
        })
    })();
    Some(read)
}

/// REFRESH MATERIALIZED VIEW as its grammar reads it: the view's name as written, CONCURRENTLY,
/// and whether its rows are made (WITH DATA, unless WITH NO DATA).
#[derive(Clone, Debug)]
pub(crate) struct Refreshed {
    pub(crate) name: String,
    pub(crate) concurrently: bool,
    pub(crate) data: bool,
}

/// REFRESH MATERIALIZED VIEW [CONCURRENTLY] name [WITH [NO] DATA]; none where the words are no
/// such statement.
pub(crate) fn refresh(tokens: &[Token]) -> Option<Result<Refreshed>> {
    let mut c = Cursor::new(tokens);
    if !c.kws(&["REFRESH", "MATERIALIZED", "VIEW"]) {
        return None;
    }
    let read = (|| {
        let concurrently = c.kw("CONCURRENTLY");
        let name = c.name()?;
        let data = match (c.kws(&["WITH", "NO", "DATA"]), c.kws(&["WITH", "DATA"])) {
            (true, _) => false,
            _ => true,
        };
        while c.token(Token::SemiColon) {}
        end(&c, "REFRESH MATERIALIZED VIEW")?;
        Ok(Refreshed {
            name,
            concurrently,
            data,
        })
    })();
    Some(read)
}

/// DROP COLLATION [IF EXISTS] name [, …] [CASCADE | RESTRICT].
fn drop_collations(c: &mut Cursor) -> Result<Form> {
    let if_exists = c.kws(&["IF", "EXISTS"]);
    let (items, cascade) = dropped_list(c)?;
    let mut names = Vec::new();
    for item in items {
        names.push(Cursor { t: item, i: 0 }.name()?);
    }
    Ok(Form::DropCollations {
        names,
        if_exists,
        cascade,
    })
}

/// DROP { TYPE | DOMAIN } [IF EXISTS] name [, …] [CASCADE | RESTRICT]: each name a type's, as
/// PostgreSQL's grammar takes a type name, array bounds and all.
fn drop_types(c: &mut Cursor, domain: bool) -> Result<Form> {
    let if_exists = c.kws(&["IF", "EXISTS"]);
    let (items, cascade) = dropped_list(c)?;
    Ok(Form::DropTypes {
        domain,
        names: items.iter().map(|item| type_named(item)).collect(),
        if_exists,
        cascade,
    })
}

/// The objects a DROP names, each its tokens up to a comma outside parentheses, and whether CASCADE
/// closes the list; RESTRICT read and taken. The rest of the statement is taken.
fn dropped_list(c: &mut Cursor) -> Result<(Vec<Vec<Token>>, bool)> {
    let last = c.t.len().saturating_sub(1);
    let cascade = c.t.len() > c.i && Cursor::word_is(c.t.get(last), "CASCADE");
    let end = match cascade || (c.t.len() > c.i && Cursor::word_is(c.t.get(last), "RESTRICT")) {
        true => last,
        false => c.t.len(),
    };
    let mut list = Cursor {
        t: c.t[c.i..end].to_vec(),
        i: 0,
    };
    c.i = c.t.len();
    let mut items = Vec::new();
    loop {
        let item = list.item();
        if item.is_empty() {
            return Err(match list.peek() {
                Some(t) => Error::new(format!("syntax error at or near \"{t}\"")),
                None => Error::new("syntax error at end of input"),
            });
        }
        items.push(item);
        if list.done() && list.t.last() != Some(&Token::Comma) {
            break;
        }
    }
    Ok((items, cascade))
}

/// A function a DROP FUNCTION names: its name, and its arguments' types where it lists them, an OUT
/// argument's left out as PostgreSQL leaves it out of a function's identity; and where no argument
/// is written with a mode, every argument's type, which a DROP PROCEDURE or ROUTINE matches too.
#[derive(Clone, Debug)]
pub(crate) struct FunctionNamed {
    name: String,
    args: Option<Vec<DataType>>,
    every: Option<Vec<DataType>>,
}

/// DROP FUNCTION, PROCEDURE or ROUTINE (`what`) [IF EXISTS] name [( [[mode] [name] type [, …]] )]
/// [, …] [CASCADE | RESTRICT].
fn drop_functions(c: &mut Cursor, what: &'static str) -> Result<Form> {
    let if_exists = c.kws(&["IF", "EXISTS"]);
    let (items, cascade) = dropped_list(c)?;
    let mut names = Vec::new();
    for item in items {
        let mut f = Cursor { t: item, i: 0 };
        let name = f.name()?;
        let (args, every) = match f.peek() == Some(&Token::LParen) {
            true => {
                let (args, every) = function_arguments(&f.group()?)?;
                (Some(args), every)
            }
            false => (None, None),
        };
        if let Some(t) = f.peek() {
            return Err(Error::new(format!("syntax error at or near \"{t}\"")));
        }
        names.push(FunctionNamed { name, args, every });
    }
    Ok(Form::DropFunctions {
        what,
        names,
        if_exists,
        cascade,
    })
}

/// What an ALTER of a routine does to its settings, in its order.
#[derive(Clone, Debug)]
pub(crate) enum Configured {
    /// SET of a setting to its value; SET … TO DEFAULT and RESET of it take it out (none).
    Set(String, Option<String>),
    /// RESET ALL.
    ResetAll,
}

/// ALTER FUNCTION, PROCEDURE or ROUTINE (`what`) name [( [[mode] [name] type [, …]] )] action
/// [ … ] [RESTRICT], each action a SET or a RESET; any other refused by name.
fn alter_routine(c: &mut Cursor, what: &'static str) -> Result<Form> {
    // 18.6's grammar has no IF EXISTS here.
    if c.is("IF") && Cursor::word_is(c.peek_at(1), "EXISTS") {
        return Err(Error::coded("42601", "syntax error at or near \"EXISTS\""));
    }
    let name = c.name()?;
    let (args, every) = match c.peek() == Some(&Token::LParen) {
        true => {
            let (args, every) = function_arguments(&c.group()?)?;
            (Some(args), every)
        }
        false => (None, None),
    };
    let solid: Vec<usize> = (0..c.t.len()).collect();
    let mut settings = Vec::new();
    while !c.done() {
        if c.is("SET") && !Cursor::word_is(c.peek_at(1), "SCHEMA") {
            let (n, _, value, after) = set_clause(&c.t, &solid, c.i)?;
            settings.push(Configured::Set(n, value));
            c.i = after;
        } else if c.kw("RESET") {
            if c.kw("ALL") {
                settings.push(Configured::ResetAll);
                continue;
            }
            if !matches!(c.peek(), Some(Token::Word(_))) {
                return Err(Error::coded("42601", match c.peek() {
                    Some(t) => format!("syntax error at or near \"{t}\""),
                    None => "syntax error at end of input".to_string(),
                }));
            }
            let (n, last) = setting_named(&c.t, &solid, c.i);
            settings.push(Configured::Set(n, None));
            c.i = last + 1;
        } else if c.is("RESTRICT") && c.peek_at(1).is_none() && !settings.is_empty() {
            c.i += 1;
        } else {
            return Err(Error::new(format!(
                "ALTER {what} {name} {}: of ALTER {what}, only SET and RESET are read",
                c.rest()
            )));
        }
    }
    if settings.is_empty() {
        return Err(Error::coded("42601", "syntax error at end of input"));
    }
    Ok(Form::AlterRoutine {
        what,
        routine: FunctionNamed { name, args, every },
        settings,
    })
}

/// Whether a statement is an ALTER FUNCTION, PROCEDURE or ROUTINE.
fn alters_a_routine(tokens: &[Token]) -> bool {
    let mut words = tokens.iter().filter(|t| !matches!(t, Token::Whitespace(_))).map(|t| match t {
        Token::Word(w) if w.quote_style.is_none() => w.value.to_ascii_uppercase(),
        _ => String::new(),
    });
    words.next().as_deref() == Some("ALTER")
        && matches!(words.next().as_deref(), Some("FUNCTION" | "PROCEDURE" | "ROUTINE"))
}

/// Where a routine's statement names a setting: each SET's and RESET's name, as it reads, and the
/// places among `tokens` of its first and last word; none of another statement.
fn settings_named(tokens: &[Token]) -> Vec<(String, usize, usize)> {
    let solid: Vec<usize> =
        (0..tokens.len()).filter(|&i| !matches!(tokens[i], Token::Whitespace(_))).collect();
    let word = |k: usize| match solid.get(k).map(|&i| &tokens[i]) {
        Some(Token::Word(w)) if w.quote_style.is_none() => w.value.to_ascii_uppercase(),
        _ => String::new(),
    };
    let is = |k: usize, t: &Token| solid.get(k).map(|&i| &tokens[i]) == Some(t);
    let words: Vec<String> = (0..solid.len().min(4)).map(|k| word(k).to_lowercase()).collect();
    if routine(&words) {
        return function_clauses(tokens).map(|(_, c)| c.named).unwrap_or_default();
    }
    if word(0) != "ALTER" || !matches!(word(1).as_str(), "FUNCTION" | "PROCEDURE" | "ROUTINE") {
        return Vec::new();
    }
    // The routine's name, then its arguments' list where it gives one.
    let mut k = 2;
    while is(k + 1, &Token::Period) {
        k += 2;
    }
    k += 1;
    if is(k, &Token::LParen) {
        let mut depth = 0i64;
        while k < solid.len() {
            match tokens[solid[k]] {
                Token::LParen => depth += 1,
                Token::RParen => depth -= 1,
                _ => {}
            }
            k += 1;
            if depth == 0 {
                break;
            }
        }
    }
    let mut named = Vec::new();
    loop {
        match word(k).as_str() {
            "SET" if word(k + 1) != "SCHEMA" => match set_clause(tokens, &solid, k) {
                Ok((name, last, _, after)) => {
                    named.push((name, solid[k + 1], solid[last]));
                    k = after;
                }
                Err(_) => break,
            },
            "RESET" if word(k + 1) == "ALL" => k += 2,
            "RESET" if solid.get(k + 1).is_some() => {
                let (name, last) = setting_named(tokens, &solid, k + 1);
                named.push((name, solid[k + 1], solid[last]));
                k = last + 1;
            }
            _ => break,
        }
    }
    named
}

/// What the statements of a DDL before one leave for its SET … FROM CURRENT: the custom settings
/// they met, each spelled as first met, and the search path a line of them set, none for the
/// default; none where no line set it.
#[derive(Default)]
pub(crate) struct Before {
    pub(crate) met: std::collections::BTreeMap<String, String>,
    pub(crate) path: Option<Option<String>>,
}

/// A DDL with each custom setting a routine's SET or RESET names spelled as `met` first met it, as
/// 18.6's placeholder names it in `proconfig`; one `met` has not met kept there under the spelling
/// written. The DDL as it was where nothing is spelled otherwise.
pub(crate) fn settings_spelled<'a>(
    ddl: &'a str,
    met: &mut std::collections::BTreeMap<String, String>,
    current: Option<&dyn Fn(&str, &Before) -> Result<String>>,
) -> Result<std::borrow::Cow<'a, str>> {
    let ddl = match current {
        Some(current) => currents_written(ddl, current)?,
        None => std::borrow::Cow::Borrowed(ddl),
    };
    let respelled = match settings_respelled(&ddl, met)? {
        std::borrow::Cow::Owned(r) => Some(r),
        std::borrow::Cow::Borrowed(_) => None,
    };
    Ok(respelled.map_or(ddl, std::borrow::Cow::Owned))
}

/// Each SET … FROM CURRENT of a routine's CREATE or ALTER written as SET … = the value `current`
/// gives the setting now, after what the statements before it left, as 18.6 stores it: a list of
/// names as SHOW writes it, any other value quoted.
fn currents_written<'a>(
    ddl: &'a str,
    current: &dyn Fn(&str, &Before) -> Result<String>,
) -> Result<std::borrow::Cow<'a, str>> {
    let spans = crate::read::statement::spans(ddl)?;
    let mut written: Vec<(usize, usize, String)> = Vec::new();
    let mut before = Before::default();
    for piece in cut_by(spans, |(t, _, _)| t) {
        let tokens: Vec<Token> = piece.iter().map(|(t, _, _)| t.clone()).collect();
        // A line setting the search path the statements after it read under.
        if let Some(Ok(Some(path))) = crate::read::path_set(&tokens, crate::regs::LATEST) {
            before.path = Some(path);
            continue;
        }
        let solid: Vec<usize> =
            (0..tokens.len()).filter(|&i| !matches!(tokens[i], Token::Whitespace(_))).collect();
        let word = |k: usize| match solid.get(k).map(|&i| &tokens[i]) {
            Some(Token::Word(w)) if w.quote_style.is_none() => w.value.to_ascii_uppercase(),
            _ => String::new(),
        };
        let words: Vec<String> = (0..solid.len().min(4)).map(|k| word(k).to_lowercase()).collect();
        let altered = word(0) == "ALTER" && matches!(word(1).as_str(), "FUNCTION" | "PROCEDURE" | "ROUTINE");
        if !routine(&words) && !altered {
            continue;
        }
        let mut depth = 0i64;
        for k in 0..solid.len() {
            match tokens[solid[k]] {
                Token::LParen => depth += 1,
                Token::RParen => depth -= 1,
                _ => {}
            }
            // A body of words ends the clauses.
            if depth == 0 && matches!(word(k).as_str(), "BEGIN" | "RETURN") {
                break;
            }
            if depth != 0 || word(k) != "SET" {
                continue;
            }
            let (name, n) = setting_named(&tokens, &solid, k + 1);
            if word(n + 1) != "FROM" || word(n + 2) != "CURRENT" {
                continue;
            }
            let value = current(&name, &before)?;
            let value = match crate::read::settings::quotes_a_list(&name.to_lowercase()) {
                true => value,
                false => format!("'{}'", value.replace('\'', "''")),
            };
            written.push((piece[solid[n + 1]].1, piece[solid[n + 2]].2, format!("= {value}")));
        }
        for (name, _, _) in settings_named(&tokens) {
            crate::read::settings::meets(&mut before.met, &name);
        }
    }
    if written.is_empty() {
        return Ok(std::borrow::Cow::Borrowed(ddl));
    }
    let mut out = ddl.to_string();
    for (a, b, w) in written.into_iter().rev() {
        out.replace_range(a..b, &w);
    }
    Ok(std::borrow::Cow::Owned(out))
}

/// A routine's custom settings spelled as `met` first spelled them, those a CREATE meets here added;
/// an ALTER's met only once it finds its routine (`routine_configured`).
fn settings_respelled<'a>(
    ddl: &'a str,
    met: &mut std::collections::BTreeMap<String, String>,
) -> Result<std::borrow::Cow<'a, str>> {
    let spans = crate::read::statement::spans(ddl)?;
    let mut respelled: Vec<(usize, usize, String)> = Vec::new();
    for piece in cut_by(spans, |(t, _, _)| t) {
        let tokens: Vec<Token> = piece.iter().map(|(t, _, _)| t.clone()).collect();
        let mut altering = alters_a_routine(&tokens).then(|| met.clone());
        let into = altering.as_mut().unwrap_or(&mut *met);
        for (name, first, last) in settings_named(&tokens) {
            if !name.contains('.') {
                continue;
            }
            let spelled = into.entry(name.to_lowercase()).or_insert_with(|| name.clone());
            if *spelled != name {
                let written: Vec<String> =
                    spelled.split('.').map(crate::read::calls::quote_ident).collect();
                respelled.push((piece[first].1, piece[last].2, written.join(".")));
            }
        }
    }
    if respelled.is_empty() {
        return Ok(std::borrow::Cow::Borrowed(ddl));
    }
    let mut out = ddl.to_string();
    for (a, b, written) in respelled.into_iter().rev() {
        out.replace_range(a..b, &written);
    }
    Ok(std::borrow::Cow::Owned(out))
}


/// A function's arguments as a DROP lists them: each its type, after its mode and its name where
/// it writes them; an OUT argument none. Beside them, where none is written with a mode, every
/// argument's type.
fn function_arguments(tokens: &[Token]) -> Result<(Vec<DataType>, Option<Vec<DataType>>)> {
    let mut list = Cursor {
        t: tokens.to_vec(),
        i: 0,
    };
    let (mut out, mut every, mut marked) = (Vec::new(), Vec::new(), false);
    while !list.done() {
        let piece = list.item();
        let mut p = Cursor { t: piece, i: 0 };
        let out_only = p.kw("OUT");
        marked |= out_only || p.kw("INOUT") || p.kw("IN") || p.kw("VARIADIC");
        let rest = &p.t[p.i..];
        let ty = Cursor::data_type_item(rest).or_else(|e| match rest.len() > 1 {
            true => Cursor::data_type_item(&rest[1..]),
            false => Err(e),
        })?;
        every.push(ty.clone());
        if !out_only {
            out.push(ty);
        }
    }
    Ok((out, (!marked).then_some(every)))
}

/// A type's name as PostgreSQL's TypeNameToString writes one a statement gives: a type the SQL
/// standard's words name as `pg_catalog`'s, any other as written, `[]` for an array.
fn type_name_written(dt: &DataType) -> String {
    use sqlparser::ast::TimezoneInfo as Tz;
    let standard = match dt {
        DataType::Array(sqlparser::ast::ArrayElemTypeDef::SquareBracket(e, _))
        | DataType::Array(sqlparser::ast::ArrayElemTypeDef::AngleBracket(e)) => {
            return format!("{}[]", type_name_written(e))
        }
        DataType::Int(_) | DataType::Integer(_) => "int4",
        DataType::SmallInt(_) => "int2",
        DataType::BigInt(_) => "int8",
        DataType::Real => "float4",
        DataType::DoublePrecision | DataType::Float(_) => "float8",
        DataType::Numeric(_) | DataType::Decimal(_) | DataType::Dec(_) => "numeric",
        DataType::Boolean => "bool",
        DataType::Char(_) | DataType::Character(_) => "bpchar",
        DataType::Varchar(_) | DataType::CharacterVarying(_) | DataType::CharVarying(_) => {
            "varchar"
        }
        DataType::Timestamp(_, Tz::Tz | Tz::WithTimeZone) => "timestamptz",
        DataType::Timestamp(..) => "timestamp",
        DataType::Time(_, Tz::Tz | Tz::WithTimeZone) => "timetz",
        DataType::Time(..) => "time",
        DataType::Interval { .. } => "interval",
        DataType::Bit(_) => "bit",
        DataType::BitVarying(_) => "varbit",
        DataType::JSON => "json",
        _ => return dt.to_string().to_lowercase(),
    };
    format!("pg_catalog.{standard}")
}

/// A type's name as a DROP names it, its schema and its shown form read off a name's parts; any
/// other spelling, one of the SQL standard's, shown as written.
fn type_named(item: &[Token]) -> TypeNamed {
    let words = text(item);
    let mut c = Cursor {
        t: item.to_vec(),
        i: 0,
    };
    let mut parts = Vec::new();
    while let Ok(p) = c.ident() {
        parts.push(p);
        if !c.token(Token::Period) {
            break;
        }
    }
    let mut array = false;
    while c.token(Token::LBracket) {
        if matches!(c.peek(), Some(Token::Number(..))) {
            c.i += 1;
        }
        array = c.token(Token::RBracket);
    }
    if !c.done() || parts.is_empty() {
        return TypeNamed {
            shown: words.clone(),
            words,
            schema: None,
        };
    }
    let schema = (parts.len() > 1).then(|| parts[..parts.len() - 1].join("."));
    let shown = format!("{}{}", parts.join("."), if array { "[]" } else { "" });
    TypeNamed {
        words,
        schema,
        shown,
    }
}

fn end(c: &Cursor, what: &str) -> Result<()> {
    if c.done() {
        Ok(())
    } else {
        Err(Error::new(format!("{what}: {} is not read", c.rest())))
    }
}

/// The object a COMMENT ON names, as its grammar names each kind the file makes.
#[derive(Clone, Debug)]
pub(crate) enum Commented {
    /// A TABLE, VIEW, INDEX or SEQUENCE, by its word, with its schema where the name gives one.
    Relation {
        word: &'static str,
        schema: Option<String>,
        own: String,
    },
    /// A COLUMN: its relation's name's parts, then its own.
    Column(Vec<String>),
    /// A TYPE, or a DOMAIN where it says so.
    Type { name: String, domain: bool },
    /// A FUNCTION, PROCEDURE or ROUTINE, by name, with its arguments' types where it lists them.
    Function {
        name: String,
        args: Option<Vec<sqlparser::ast::DataType>>,
        /// Whether it is named as an AGGREGATE.
        aggregate: bool,
    },
    /// A CONSTRAINT of a table, or of a DOMAIN where it says so.
    Constraint {
        name: String,
        on: String,
        domain: bool,
    },
    /// A RULE or a TRIGGER of a relation.
    OnRelation {
        word: &'static str,
        name: String,
        on: String,
    },
    Schema(String),
    Collation(String),
    Statistics(String),
    TsConfig(String),
    Wrapper(String),
    Server(String),
    Publication(String),
    /// An OPERATOR, by its name and its arguments' types.
    Operator(operators::OperatorNamed),
    /// A kind of object the file makes none of, by its words and why.
    Refused(String),
}

/// COMMENT ON: the object, by its kind's words, IS a text or NULL.
fn comment_on(c: &mut Cursor) -> Result<Form> {
    let what = "COMMENT ON";
    let server = |kind: &str| {
        Commented::Refused(format!(
            "{what} {kind} is not read: a {} is a running server's own, and a snail has no server",
            kind.to_lowercase()
        ))
    };
    let target = if c.kws(&["MATERIALIZED", "VIEW"]) || c.kws(&["FOREIGN", "TABLE"]) {
        let own = c.name()?;
        Commented::Refused(format!(
            "{what}: relation \"{own}\" does not exist, a snail holding no materialized view or \
             foreign table"
        ))
    } else if let Some(word) = ["TABLE", "VIEW", "INDEX", "SEQUENCE"]
        .into_iter()
        .find(|w| c.kw(w))
    {
        let first = c.ident()?;
        let (schema, own) = match c.token(Token::Period) {
            true => (Some(first), c.ident()?),
            false => (None, first),
        };
        Commented::Relation { word, schema, own }
    } else if c.kw("COLUMN") {
        let mut parts = vec![c.ident()?];
        while c.token(Token::Period) {
            parts.push(c.ident()?);
        }
        Commented::Column(parts)
    } else if c.kw("TYPE") || c.is("DOMAIN") {
        let domain = c.kw("DOMAIN");
        Commented::Type {
            name: c.name()?,
            domain,
        }
    } else if c.kw("FUNCTION") || c.kw("PROCEDURE") || c.kw("ROUTINE") {
        let name = c.name()?;
        let args = match c.peek() == Some(&Token::LParen) {
            true => Some(argument_types(&c.group()?)?),
            false => None,
        };
        Commented::Function { name, args, aggregate: false }
    } else if c.kw("AGGREGATE") {
        let name = c.name()?;
        let inner = c.group()?;
        let args = match inner.as_slice() {
            [Token::Mul] => Vec::new(),
            _ => argument_types(&inner)?,
        };
        Commented::Function { name, args: Some(args), aggregate: true }
    } else if c.is("OPERATOR") && !Cursor::word_is(c.peek_at(1), "CLASS") && !Cursor::word_is(c.peek_at(1), "FAMILY") {
        c.i += 1;
        Commented::Operator(operators::operator_with_args(c)?)
    } else if c.kw("CONSTRAINT") {
        let name = c.ident()?;
        c.expect("ON")?;
        let domain = c.kw("DOMAIN");
        Commented::Constraint {
            name,
            on: c.name()?,
            domain,
        }
    } else if let Some(word) = ["RULE", "TRIGGER", "POLICY"].into_iter().find(|w| c.kw(w)) {
        let name = c.ident()?;
        c.expect("ON")?;
        Commented::OnRelation {
            word,
            name,
            on: c.name()?,
        }
    } else if c.kw("SCHEMA") {
        Commented::Schema(c.ident()?)
    } else if c.kw("COLLATION") {
        Commented::Collation(c.name()?)
    } else if c.kw("STATISTICS") {
        Commented::Statistics(c.name()?)
    } else if c.kws(&["TEXT", "SEARCH", "CONFIGURATION"]) {
        Commented::TsConfig(c.name()?)
    } else if c.kws(&["FOREIGN", "DATA", "WRAPPER"]) {
        Commented::Wrapper(c.ident()?)
    } else if c.kw("SERVER") {
        Commented::Server(c.ident()?)
    } else if c.kw("PUBLICATION") {
        Commented::Publication(c.ident()?)
    } else if let Some(kind) = ["DATABASE", "ROLE", "TABLESPACE", "SUBSCRIPTION"]
        .into_iter()
        .find(|w| c.is(w))
    {
        c.kw(kind);
        c.name()?;
        server(kind)
    } else {
        let kind = c.rest();
        let kind = kind.split(" IS ").next().unwrap_or(&kind).to_string();
        return Err(Error::new(format!(
            "{what} {kind} is not read: the snail describes the objects its file makes, its \
             tables, columns, views, indexes, sequences, types, domains, functions, constraints, \
             rules, triggers, schemas and collations"
        )));
    };
    c.expect("IS")?;
    let text = match c.peek() {
        Some(Token::SingleQuotedString(s)) | Some(Token::EscapedStringLiteral(s)) => Some(s.clone()),
        Some(Token::DollarQuotedString(d)) => Some(d.value.clone()),
        Some(Token::Word(w)) if w.value.eq_ignore_ascii_case("NULL") && w.quote_style.is_none() => {
            None
        }
        _ => return Err(c.wanted("a quoted string or NULL")),
    };
    c.i += 1;
    end(c, what)?;
    Ok(Form::Comment { target, text })
}

/// The types of a function's arguments as a COMMENT ON lists them, each read as a data type.
fn argument_types(tokens: &[Token]) -> Result<Vec<sqlparser::ast::DataType>> {
    let mut out = Vec::new();
    let mut piece: Vec<Token> = Vec::new();
    let mut depth = 0;
    let mut pieces = Vec::new();
    for t in tokens {
        match t {
            Token::LParen | Token::LBracket => depth += 1,
            Token::RParen | Token::RBracket => depth -= 1,
            Token::Comma if depth == 0 => {
                pieces.push(std::mem::take(&mut piece));
                continue;
            }
            _ => {}
        }
        piece.push(t.clone());
    }
    if piece.iter().any(|t| !matches!(t, Token::Whitespace(_))) {
        pieces.push(piece);
    }
    for p in pieces {
        let dt = Parser::new(&PostgreSqlDialect {})
            .with_tokens(p)
            .parse_data_type()
            .map_err(|e| Error::new(format!("COMMENT ON FUNCTION: an argument is no type ({e})")))?;
        out.push(dt);
    }
    Ok(out)
}

/// A CREATE VIEW's tokens without the WITH [CASCADED | LOCAL] CHECK OPTION that ends it, and that
/// option as PostgreSQL's reloptions write it, CASCADED where it names neither.
fn check_option(tokens: &[Token]) -> (Vec<Token>, Option<&'static str>) {
    let words: Vec<usize> = (0..tokens.len())
        .filter(|&i| !matches!(tokens[i], Token::Whitespace(_) | Token::SemiColon))
        .collect();
    let word = |i: usize, w: &str| {
        matches!(&tokens[i], Token::Word(x) if x.quote_style.is_none() && x.value.eq_ignore_ascii_case(w))
    };
    let n = words.len();
    if n < 4 || !word(words[n - 1], "OPTION") || !word(words[n - 2], "CHECK") {
        return (tokens.to_vec(), None);
    }
    let (start, option) = if word(words[n - 3], "WITH") {
        (words[n - 3], "cascaded")
    } else if word(words[n - 4], "WITH") && word(words[n - 3], "CASCADED") {
        (words[n - 4], "cascaded")
    } else if word(words[n - 4], "WITH") && word(words[n - 3], "LOCAL") {
        (words[n - 4], "local")
    } else {
        return (tokens.to_vec(), None);
    };
    (tokens[..start].to_vec(), Some(option))
}

/// A CREATE VIEW's WITH ( … ) options taken out of its words, each a name and its value as
/// reloptions keeps it, checked as PostgreSQL's view options are: check_option `local` or
/// `cascaded`, security_barrier and security_invoker a boolean, `true` where given none.
fn view_options(tokens: &[Token]) -> Result<(Vec<Token>, Vec<(String, String)>)> {
    let c = Cursor::new(tokens);
    let mut head = Cursor { t: c.t.clone(), i: 0 };
    while !head.done() && !head.is("VIEW") {
        head.i += 1;
    }
    head.kw("VIEW");
    if head.name().is_err() {
        return Ok((tokens.to_vec(), Vec::new()));
    }
    if head.peek() == Some(&Token::LParen) {
        head.group()?;
    }
    if !(head.is("WITH") && head.peek_at(1) == Some(&Token::LParen)) {
        return Ok((tokens.to_vec(), Vec::new()));
    }
    let start = head.i;
    head.kw("WITH");
    let mut options: Vec<(String, String)> = Vec::new();
    for item in head.items()? {
        let mut i = Cursor { t: item, i: 0 };
        let key = i.ident()?;
        let value = match i.token(Token::Eq) {
            true => i.option_value()?.to_lowercase(),
            false => "true".to_string(),
        };
        end(&i, "CREATE VIEW")?;
        match key.as_str() {
            "check_option" if !matches!(value.as_str(), "local" | "cascaded") => {
                return Err(Error::new(format!(
                    "invalid value for enum option \"check_option\": {value}\nDETAIL:  Valid \
                     values are \"local\" and \"cascaded\"."
                )))
            }
            "check_option" => {}
            "security_barrier" | "security_invoker" if crate::read::truth(&value).is_none() => {
                return Err(Error::new(format!(
                    "invalid value for boolean option \"{key}\": {value}"
                )))
            }
            "security_barrier" | "security_invoker" => {}
            _ => return Err(Error::new(format!("unrecognized parameter \"{key}\""))),
        }
        if options.iter().any(|(k, _)| *k == key) {
            return Err(Error::new(format!(
                "parameter \"{key}\" specified more than once"
            )));
        }
        options.push((key, value));
    }
    let kept = text(&[&head.t[..start], &head.t[head.i..]].concat());
    Ok((crate::read::image::read_plain(&kept)?, options))
}

/// CREATE [OR REPLACE] RECURSIVE VIEW name (columns) [WITH ( … )] AS question, written as
/// PostgreSQL's grammar writes it (`makeRecursiveViewSelect`): CREATE VIEW name (columns) AS WITH
/// RECURSIVE its own name (columns) AS (question) SELECT columns FROM its own name. A CHECK OPTION
/// is refused as PostgreSQL refuses it.
fn recursive_view(tokens: &[Token]) -> Result<Vec<Token>> {
    let mut c = Cursor::new(tokens);
    let stop = |c: &Cursor| match c.peek() {
        Some(t) => Error::new(format!("syntax error at or near \"{t}\"")),
        None => Error::new("syntax error at end of input"),
    };
    c.kw("CREATE");
    let replace = c.kws(&["OR", "REPLACE"]);
    c.kw("RECURSIVE");
    c.expect("VIEW")?;
    let named = c.i;
    c.name()?;
    let name = text(&c.t[named..c.i]);
    let own = c.t[c.i - 1].to_string();
    if c.peek() != Some(&Token::LParen) {
        return Err(stop(&c));
    }
    let columns = text(&c.group()?);
    let options = c.i;
    if c.is("WITH") && c.peek_at(1) == Some(&Token::LParen) {
        c.kw("WITH");
        c.group()?;
    }
    let options = text(&c.t[options..c.i]);
    if !c.kw("AS") {
        return Err(stop(&c));
    }
    let (body, check) = check_option(&c.t[c.i..]);
    if check.is_some() {
        return Err(Error::coded(
            "0A000",
            "WITH CHECK OPTION not supported on recursive views",
        ));
    }
    let body: Vec<Token> = body.into_iter().filter(|t| *t != Token::SemiColon).collect();
    let written = format!(
        "CREATE {}VIEW {name} ({columns}) {options} AS WITH RECURSIVE {own} ({columns}) AS ({}) \
         SELECT {columns} FROM {own}",
        if replace { "OR REPLACE " } else { "" },
        text(&body)
    );
    Ok(crate::read::image::read_plain(&written)?)
}

/// Whether an expression is a constant written out: a literal, signed or cast, or a typed string.
fn constant(e: &Expr) -> bool {
    match e {
        Expr::Value(_) | Expr::TypedString(_) => true,
        Expr::UnaryOp { expr, .. } | Expr::Nested(expr) | Expr::Cast { expr, .. } => constant(expr),
        _ => false,
    }
}

/// The multirange PostgreSQL names for a range where its DDL names none: "multi" put before the
/// first "range" in its name, or "_multirange" after it.
pub(crate) fn multirange_name(range: &str) -> String {
    let (schema, bare) = match range.rsplit_once('.') {
        Some((s, b)) => (Some(s), b),
        None => (None, range),
    };
    let name = match bare.find("range") {
        Some(at) => format!("{}multi{}", &bare[..at], &bare[at..]),
        None => format!("{bare}_multirange"),
    };
    match schema {
        Some(s) => format!("{s}.{name}"),
        None => name,
    }
}

fn create_type(c: &mut Cursor) -> Result<Form> {
    let name = c.name()?;
    if c.done() {
        return Err(Error::new(format!(
            "CREATE TYPE {name}: a shell type stands for a base type, written in C, which a snail does not run"
        )));
    }
    if c.is("(") || c.peek() == Some(&Token::LParen) {
        return Err(Error::new(format!(
            "CREATE TYPE {name} (…): a base type is written in C, which a snail does not run"
        )));
    }
    c.expect("AS")?;
    let kind = if c.kw("ENUM") {
        let mut labels: Vec<String> = Vec::new();
        for item in c.items()? {
            let mut i = Cursor { t: item, i: 0 };
            let label = i.string()?;
            end(&i, &format!("{name}'s label"))?;
            if labels.contains(&label) {
                return Err(Error::new(format!(
                    "{name}: the label \"{label}\" is written twice"
                )));
            }
            labels.push(label);
        }
        TypeKind::Enum { labels }
    } else if c.kw("RANGE") {
        let mut subtype = None;
        let mut range = crate::catalog::RangeType::default();
        for item in c.items()? {
            let mut i = Cursor { t: item, i: 0 };
            let key = i.ident()?;
            i.expect_token(Token::Eq)?;
            match key.as_str() {
                "subtype" => subtype = Some(format_type(&Cursor::data_type_item(&i.t[i.i..])?)),
                "subtype_opclass" => range.opclass = Some(i.name()?),
                "collation" => range.collation = Some(i.name()?),
                "canonical" => range.canonical = Some(i.name()?),
                "subtype_diff" => range.subtype_diff = Some(i.name()?),
                "multirange_type_name" => range.multirange = i.name()?,
                other => {
                    return Err(Error::new(format!(
                        "CREATE TYPE {name} AS RANGE: {other} is no option of a range"
                    )))
                }
            }
            if key != "subtype" {
                end(&i, &format!("{name}'s {key}"))?;
            }
        }
        range.subtype = subtype.ok_or_else(|| {
            Error::new(format!(
                "CREATE TYPE {name} AS RANGE: its SUBTYPE is wanted"
            ))
        })?;
        if range.multirange.is_empty() {
            range.multirange = multirange_name(&name);
        } else if !range.multirange.contains('.') {
            if let Some((schema, _)) = name.rsplit_once('.') {
                range.multirange = format!("{schema}.{}", range.multirange);
            }
        }
        TypeKind::Range(range)
    } else if c.peek() == Some(&Token::LParen) {
        let mut fields = Vec::new();
        for item in c.items()? {
            if item.is_empty() {
                continue;
            }
            let mut i = Cursor { t: item, i: 0 };
            let field = i.ident()?;
            let dt = i.data_type()?;
            let collation = if i.kw("COLLATE") {
                Some(i.name()?)
            } else {
                None
            };
            end(&i, &format!("{name}.{field}"))?;
            fields.push((field, format_type(&dt), collation));
        }
        TypeKind::Composite { fields }
    } else {
        return Err(Error::new(format!(
            "CREATE TYPE {name} AS {}: only ENUM, RANGE and a composite are read",
            c.rest()
        )));
    };
    end(c, &format!("CREATE TYPE {name}"))?;
    Ok(Form::CreateType(Type {
        name,
        kind,
        dropped: Vec::new(),
    }))
}

fn alter_type(c: &mut Cursor) -> Result<Form> {
    let name = c.name()?;
    let change = if c.kws(&["ADD", "VALUE"]) {
        let if_not_exists = c.kws(&["IF", "NOT", "EXISTS"]);
        let label = c.string()?;
        let beside = if c.kw("BEFORE") {
            Some((true, c.string()?))
        } else if c.kw("AFTER") {
            Some((false, c.string()?))
        } else {
            None
        };
        AlterType::AddValue {
            label,
            if_not_exists,
            beside,
        }
    } else if c.kws(&["RENAME", "VALUE"]) {
        let from = c.string()?;
        c.expect("TO")?;
        AlterType::RenameValue {
            from,
            to: c.string()?,
        }
    } else if c.kws(&["RENAME", "ATTRIBUTE"]) {
        let from = c.ident()?;
        c.expect("TO")?;
        let to = c.ident()?;
        if !c.kw("CASCADE") {
            c.kw("RESTRICT");
        }
        AlterType::RenameAttribute { from, to }
    } else if c.is("ADD") || c.is("DROP") || c.is("ALTER") {
        let mut actions = Vec::new();
        loop {
            let item = c.item();
            let mut i = Cursor { t: item, i: 0 };
            let at = |i: &Cursor| match i.peek() {
                Some(t) => Error::coded("42601", format!("syntax error at or near \"{t}\"")),
                None => Error::coded("42601", "syntax error at end of input"),
            };
            let typed = |i: &mut Cursor| -> Result<(String, Option<String>)> {
                let dt = i.data_type()?;
                let collation = if i.kw("COLLATE") { Some(i.name()?) } else { None };
                if !i.kw("CASCADE") {
                    i.kw("RESTRICT");
                }
                Ok((format_type(&dt), collation))
            };
            let action = if i.kws(&["ADD", "ATTRIBUTE"]) {
                let n = i.ident()?;
                let (t, k) = typed(&mut i)?;
                Attribute::Add(n, t, k)
            } else if i.kws(&["DROP", "ATTRIBUTE"]) {
                let if_exists = i.kws(&["IF", "EXISTS"]);
                let n = i.ident()?;
                let cascade = i.kw("CASCADE");
                if !cascade {
                    i.kw("RESTRICT");
                }
                Attribute::Drop(n, if_exists, cascade)
            } else if i.kws(&["ALTER", "ATTRIBUTE"]) {
                let n = i.ident()?;
                i.kws(&["SET", "DATA"]);
                if !i.kw("TYPE") {
                    return Err(at(&i));
                }
                let (t, k) = typed(&mut i)?;
                Attribute::Retype(n, t, k)
            } else {
                return Err(at(&i));
            };
            if !i.done() {
                return Err(at(&i));
            }
            actions.push(action);
            if c.done() {
                break;
            }
        }
        AlterType::Attributes(actions)
    } else {
        return Err(Error::new(format!(
            "ALTER TYPE {name} {}: only ADD VALUE, RENAME VALUE and a composite's ADD, DROP, \
             ALTER and RENAME ATTRIBUTE are read",
            c.rest()
        )));
    };
    end(c, &format!("ALTER TYPE {name}"))?;
    Ok(Form::AlterType(name, change))
}

/// The keywords that end a DEFAULT's expression in a domain or a column, as PostgreSQL's b_expr
/// does: an expression there holds no NOT, NULL, CHECK or constraint of its own.
const AFTER_DEFAULT: [&str; 12] = [
    "CONSTRAINT",
    "NOT",
    "NULL",
    "CHECK",
    "COLLATE",
    "DEFAULT",
    "PRIMARY",
    "UNIQUE",
    "REFERENCES",
    "GENERATED",
    "DEFERRABLE",
    "INITIALLY",
];

fn create_domain(c: &mut Cursor) -> Result<Form> {
    let name = c.name()?;
    c.kw("AS");
    let dt = c.data_type()?;
    let mut d = Domain {
        name: name.clone(),
        base: format_type(&dt),
        base_type: crate::catalog::held_type(&dt).ok(),
        collation: None,
        default: None,
        not_null: false,
        not_null_name: None,
        checks: Vec::new(),
        default_path: None,
    };
    let mut nullness: Option<bool> = None;
    while !c.done() {
        if c.kw("COLLATE") {
            d.collation = Some(c.name()?);
            continue;
        }
        if c.kw("DEFAULT") {
            if d.default.is_some() {
                return Err(Error::new(format!(
                    "CREATE DOMAIN {name}: multiple default expressions"
                )));
            }
            d.default = Some(c.expr_until(&AFTER_DEFAULT)?);
            continue;
        }
        let constraint = if c.kw("CONSTRAINT") {
            Some(c.ident()?)
        } else {
            None
        };
        if c.kws(&["NOT", "NULL"]) {
            if nullness == Some(false) {
                return Err(Error::new(format!(
                    "CREATE DOMAIN {name}: conflicting NULL/NOT NULL constraints"
                )));
            }
            nullness = Some(true);
            d.not_null = true;
            d.not_null_name = constraint;
        } else if c.kw("NULL") {
            if nullness == Some(true) {
                return Err(Error::new(format!(
                    "CREATE DOMAIN {name}: conflicting NULL/NOT NULL constraints"
                )));
            }
            nullness = Some(false);
        } else if c.kw("CHECK") {
            let check = expression(&c.group()?)?;
            if c.kws(&["NO", "INHERIT"]) {
                return Err(Error::new(format!(
                    "CREATE DOMAIN {name}: a domain's CHECK is never NO INHERIT"
                )));
            }
            d.checks.push(DomainCheck {
                name: constraint.unwrap_or_default(),
                check,
                valid: true,
            });
        } else {
            return Err(Error::new(format!(
                "CREATE DOMAIN {name}: {} is not read: a domain takes COLLATE, DEFAULT, NOT NULL, \
                 NULL and CHECK",
                c.rest()
            )));
        }
    }
    Ok(Form::CreateDomain(d))
}

fn alter_domain(c: &mut Cursor) -> Result<Form> {
    let name = c.name()?;
    let change = if c.kws(&["SET", "DEFAULT"]) {
        AlterDomain::SetDefault(c.expr_until(&[])?)
    } else if c.kws(&["DROP", "DEFAULT"]) {
        AlterDomain::DropDefault
    } else if c.kws(&["SET", "NOT", "NULL"]) {
        AlterDomain::SetNotNull
    } else if c.kws(&["DROP", "NOT", "NULL"]) {
        AlterDomain::DropNotNull
    } else if c.kw("ADD") {
        let constraint = if c.kw("CONSTRAINT") {
            Some(c.ident()?)
        } else {
            None
        };
        if c.kw("CHECK") {
            let check = expression(&c.group()?)?;
            let valid = !c.kws(&["NOT", "VALID"]);
            AlterDomain::AddCheck {
                name: constraint,
                check,
                valid,
            }
        } else if c.kws(&["NOT", "NULL"]) {
            AlterDomain::AddNotNull { name: constraint }
        } else {
            return Err(Error::new(format!(
                "ALTER DOMAIN {name} ADD {}: a domain's constraint is a CHECK or NOT NULL",
                c.rest()
            )));
        }
    } else if c.kws(&["DROP", "CONSTRAINT"]) {
        let if_exists = c.kws(&["IF", "EXISTS"]);
        let constraint = c.ident()?;
        if !c.kw("RESTRICT") {
            c.kw("CASCADE");
        }
        AlterDomain::DropConstraint {
            name: constraint,
            if_exists,
        }
    } else if c.kws(&["RENAME", "CONSTRAINT"]) {
        let from = c.ident()?;
        c.expect("TO")?;
        AlterDomain::RenameConstraint {
            from,
            to: c.ident()?,
        }
    } else if c.kws(&["VALIDATE", "CONSTRAINT"]) {
        AlterDomain::ValidateConstraint(c.ident()?)
    } else {
        return Err(Error::new(format!(
            "ALTER DOMAIN {name} {}: only its default, NOT NULL and its constraints are read",
            c.rest()
        )));
    };
    end(c, &format!("ALTER DOMAIN {name}"))?;
    Ok(Form::AlterDomain(name, change))
}

/// The options of a sequence, until the end or a closing parenthesis. `identity` reads SEQUENCE
/// NAME, which only an identity column's options may give.
pub(crate) fn sequence_options(
    c: &mut Cursor,
    what: &str,
    identity: bool,
) -> Result<Vec<SequenceOption>> {
    let mut out = Vec::new();
    while !c.done() {
        let o = if c.kw("AS") {
            let dt = c.data_type()?;
            SequenceOption::As(SequenceType::of(&dt).ok_or_else(|| {
                Error::new(format!(
                    "{what}: sequence type must be smallint, integer, or bigint"
                ))
            })?)
        } else if c.kw("INCREMENT") {
            c.kw("BY");
            SequenceOption::Increment(c.integer()?)
        } else if c.kw("MINVALUE") {
            SequenceOption::MinValue(Some(c.integer()?))
        } else if c.kws(&["NO", "MINVALUE"]) {
            SequenceOption::MinValue(None)
        } else if c.kw("MAXVALUE") {
            SequenceOption::MaxValue(Some(c.integer()?))
        } else if c.kws(&["NO", "MAXVALUE"]) {
            SequenceOption::MaxValue(None)
        } else if c.kw("START") {
            c.kw("WITH");
            SequenceOption::Start(c.integer()?)
        } else if c.kw("RESTART") {
            let with = c.kw("WITH");
            if with
                || matches!(
                    c.peek(),
                    Some(Token::Number(..) | Token::Minus | Token::Plus)
                )
            {
                SequenceOption::Restart(Some(c.integer()?))
            } else {
                SequenceOption::Restart(None)
            }
        } else if c.kw("CACHE") {
            SequenceOption::Cache(c.integer()?)
        } else if c.kw("CYCLE") {
            SequenceOption::Cycle(true)
        } else if c.kws(&["NO", "CYCLE"]) {
            SequenceOption::Cycle(false)
        } else if c.kws(&["OWNED", "BY"]) {
            if c.kw("NONE") {
                SequenceOption::OwnedBy(None)
            } else {
                let full = c.name()?;
                let (table, column) = full.rsplit_once('.').ok_or_else(|| {
                    Error::new(format!("{what}: OWNED BY names a table's column"))
                })?;
                SequenceOption::OwnedBy(Some((table.to_string(), column.to_string())))
            }
        } else if identity && c.kws(&["SEQUENCE", "NAME"]) {
            SequenceOption::SequenceName(c.name()?)
        } else if c.is("LOGGED") || c.is("UNLOGGED") {
            return Err(Error::new(format!(
                "{what}: {} is not read: a snail's sequences are kept in its file",
                c.rest()
            )));
        } else {
            return Err(Error::new(format!(
                "{what}: {} is no option of a sequence the snail reads",
                c.rest()
            )));
        };
        out.push(o);
    }
    Ok(out)
}

fn create_sequence(c: &mut Cursor) -> Result<Form> {
    let if_not_exists = c.kws(&["IF", "NOT", "EXISTS"]);
    let name = c.name()?;
    let what = format!("CREATE SEQUENCE {name}");
    let options = sequence_options(c, &what, false)?;
    let sequence = Sequence::made(&name, &options)?;
    Ok(Form::CreateSequence {
        sequence,
        if_not_exists,
        options,
    })
}

fn alter_sequence(c: &mut Cursor) -> Result<Form> {
    let if_exists = c.kws(&["IF", "EXISTS"]);
    let name = c.name()?;
    if c.kws(&["RENAME", "TO"]) {
        let to = renamed_to(c, &format!("ALTER SEQUENCE {name}"))?;
        return Ok(Form::RenameSequence {
            name,
            if_exists,
            to,
        });
    }
    if c.is("RENAME") || c.is("OWNER") || (c.is("SET") && !c.is("SEQUENCE")) {
        return Err(Error::new(format!(
            "ALTER SEQUENCE {name} {}: only a sequence's options are read",
            c.rest()
        )));
    }
    let options = sequence_options(c, &format!("ALTER SEQUENCE {name}"), false)?;
    Ok(Form::AlterSequence {
        name,
        if_exists,
        options,
    })
}

/// The name RENAME TO gives: one identifier, a schema before it refused at its period as
/// PostgreSQL's grammar refuses it.
fn renamed_to(c: &mut Cursor, what: &str) -> Result<String> {
    let to = c.ident()?;
    if c.peek() == Some(&Token::Period) {
        return Err(Error::new("syntax error at or near \".\""));
    }
    end(c, what)?;
    Ok(to)
}

/// A SET's or RESET's list of storage parameters, `( p [= v] [, …] )`, each name with its value as
/// written; a RESET's values refused as PostgreSQL's grammar refuses them. A `dotted` name is read
/// whole, as a table's `toast.` parameters are.
fn parameters(
    c: &mut Cursor,
    reset: bool,
    dotted: bool,
    what: &str,
) -> Result<Vec<(String, Option<String>)>> {
    let mut set = Vec::new();
    for item in c.items()? {
        let mut i = Cursor { t: item, i: 0 };
        let key = match dotted {
            true => i.name()?,
            false => i.ident()?,
        };
        let value = match i.token(Token::Eq) {
            true if reset => {
                return Err(Error::coded(
                    "42601",
                    "RESET must not include values for parameters",
                ))
            }
            true => Some(match i.peek().cloned() {
                Some(Token::SingleQuotedString(s)) => {
                    i.i += 1;
                    s
                }
                Some(Token::Number(n, _)) => {
                    i.i += 1;
                    n
                }
                Some(Token::Minus) => {
                    i.i += 1;
                    match i.peek().cloned() {
                        Some(Token::Number(n, _)) => {
                            i.i += 1;
                            format!("-{n}")
                        }
                        _ => return Err(i.wanted("a number")),
                    }
                }
                _ => i.ident()?,
            }),
            false => None,
        };
        end(&i, what)?;
        set.push((key, value));
    }
    end(c, what)?;
    Ok(set)
}

/// ALTER INDEX [IF EXISTS] name { RENAME TO new | SET TABLESPACE t | SET ( p [= v] [, …] ) |
/// RESET ( p [, …] ) }; any other form refused by name.
fn alter_index(c: &mut Cursor) -> Result<Form> {
    let if_exists = c.kws(&["IF", "EXISTS"]);
    let name = c.name()?;
    let what = format!("ALTER INDEX {name}");
    let options = |c: &mut Cursor| c.peek_at(1) == Some(&Token::LParen);
    let action = if c.kws(&["RENAME", "TO"]) {
        IndexAction::Rename(renamed_to(c, &what)?)
    } else if c.kws(&["SET", "TABLESPACE"]) {
        let t = c.ident()?;
        end(c, &what)?;
        IndexAction::Tablespace(t)
    } else if c.kws(&["ATTACH", "PARTITION"]) {
        let child = c.name()?;
        end(c, &what)?;
        IndexAction::Attach(child)
    } else if (c.is("SET") || c.is("RESET")) && options(c) {
        let reset = c.kw("RESET");
        c.kw("SET");
        let set = parameters(c, reset, false, &what)?;
        match reset {
            true => IndexAction::Reset(set.into_iter().map(|(k, _)| k).collect()),
            false => IndexAction::Set(set),
        }
    } else {
        return Err(Error::new(format!(
            "{what} {}: of ALTER INDEX, only RENAME TO, ATTACH PARTITION, SET TABLESPACE, SET \
             and RESET are read",
            c.rest()
        )));
    };
    Ok(Form::AlterIndex {
        name,
        if_exists,
        action,
    })
}

/// ALTER VIEW [IF EXISTS] name RENAME TO new; any other form refused by name.
fn alter_view(c: &mut Cursor) -> Result<Form> {
    let if_exists = c.kws(&["IF", "EXISTS"]);
    let name = c.name()?;
    let what = format!("ALTER VIEW {name}");
    if c.is("RENAME") && !Cursor::word_is(c.peek_at(1), "TO") {
        c.kw("RENAME");
        c.kw("COLUMN");
        let from = c.ident()?;
        if !c.kw("TO") {
            return Err(c.wanted("TO"));
        }
        let to = c.ident()?;
        end(c, &what)?;
        return Ok(Form::RenameViewColumn {
            name,
            if_exists,
            from,
            to,
        });
    }
    if !c.kws(&["RENAME", "TO"]) {
        return Err(Error::new(format!(
            "{what} {}: of ALTER VIEW, only RENAME TO is read",
            c.rest()
        )));
    }
    let to = renamed_to(c, &what)?;
    Ok(Form::RenameView {
        name,
        if_exists,
        to,
    })
}

fn create_collation(c: &mut Cursor) -> Result<Form> {
    let if_not_exists = c.kws(&["IF", "NOT", "EXISTS"]);
    let name = c.name()?;
    let mut k = Collation {
        name: name.clone(),
        provider: "libc".into(),
        locale: None,
        lc_collate: None,
        lc_ctype: None,
        deterministic: true,
        rules: None,
        from: None,
    };
    if c.kw("FROM") {
        k.from = Some(c.name()?);
    } else {
        for item in c.items()? {
            let mut i = Cursor { t: item, i: 0 };
            let key = i.ident()?;
            i.expect_token(Token::Eq)?;
            let value = i.option_value()?;
            end(&i, &format!("CREATE COLLATION {name}'s {key}"))?;
            match key.as_str() {
                "provider" => k.provider = value.to_lowercase(),
                "locale" => k.locale = Some(value),
                "lc_collate" => k.lc_collate = Some(value),
                "lc_ctype" => k.lc_ctype = Some(value),
                "deterministic" => {
                    k.deterministic = match value.to_lowercase().as_str() {
                        "true" | "on" | "yes" | "1" => true,
                        "false" | "off" | "no" | "0" => false,
                        _ => {
                            return Err(Error::new(format!(
                            "CREATE COLLATION {name}: deterministic is true or false, not {value}"
                        )))
                        }
                    }
                }
                "rules" => k.rules = Some(value),
                other => {
                    return Err(Error::new(format!(
                        "CREATE COLLATION {name}: {other} is not read"
                    )))
                }
            }
        }
    }
    end(c, &format!("CREATE COLLATION {name}"))?;
    Ok(Form::CreateCollation {
        collation: k,
        if_not_exists,
    })
}

/// A collation CREATE COLLATION makes, checked as PostgreSQL checks it: one of byte order as it is;
/// one that calls a library only with the feature `collations`, an ICU locale given in the
/// standard form of a language tag, as PostgreSQL stores it, with its notice.
fn made_collation(k: &mut Collation, declared: &[Collation]) -> Result<Vec<String>> {
    if k.rules.is_some() && k.provider != "icu" && k.from.is_none() {
        return Err(Error::coded(
            "42P17",
            "ICU rules cannot be specified unless locale provider is ICU",
        ));
    }
    if k.bytes_casing(declared).is_some() {
        return Ok(Vec::new());
    }
    if let Some(f) = &k.from {
        crate::catalog::collation_casing(f, declared)
            .map_err(|e| Error::new(format!("CREATE COLLATION {}: {e}", k.name)))?;
        return Ok(Vec::new());
    }
    if !k.deterministic && k.provider != "icu" {
        return Err(Error::new(
            "nondeterministic collations not supported with this provider",
        ));
    }
    if k.rules.is_some() && k.provider != "icu" {
        return Err(Error::new(
            "ICU rules cannot be specified unless locale provider is ICU",
        ));
    }
    if !cfg!(feature = "collations") {
        return Err(Error::new(format!(
            "CREATE COLLATION {}: {}",
            k.name,
            crate::catalog::NOT_HELD
        )));
    }
    let mut notices = Vec::new();
    if k.provider == "icu" {
        let locale = k
            .locale
            .clone()
            .ok_or_else(|| Error::new("parameter \"locale\" must be specified"))?;
        let tag = crate::collations::language_tag(&locale)?;
        if tag != locale {
            notices.push(format!(
                "using standard form \"{tag}\" for ICU locale \"{locale}\""
            ));
            k.locale = Some(tag);
        }
    }
    let spec = k
        .spec(declared)
        .ok_or_else(|| Error::new(format!("CREATE COLLATION {}: {}", k.name, NOT_READ)))?;
    crate::collations::open(&spec, &k.name)?;
    Ok(notices)
}

/// Why a collation of a provider the snail does not read is refused.
const NOT_READ: &str = "its provider is not read";

/// A FOREIGN KEY as written, before its names are found: in a column's REFERENCES, a table's
/// FOREIGN KEY, or ALTER TABLE … ADD.
#[derive(Clone, Debug)]
pub(crate) struct KeyReference {
    pub name: Option<String>,
    pub columns: Vec<String>,
    /// Its last column written PERIOD.
    pub period: bool,
    pub parent: String,
    /// The parent's columns, where written; else its primary key's.
    pub parent_columns: Option<Vec<String>>,
    /// The parent's last column written PERIOD.
    pub parent_period: bool,
    pub full: bool,
    /// Each action as PostgreSQL's catalog codes it (`a`, `r`, `c`, `n`, `d`), with the columns
    /// SET NULL or SET DEFAULT lists.
    pub on_delete: (char, Vec<String>),
    pub on_update: (char, Vec<String>),
    pub deferrable: bool,
    pub deferred: bool,
    pub enforced: bool,
    pub not_valid: bool,
}

/// The attributes written after a constraint, as PostgreSQL's grammar reads them: [NOT]
/// DEFERRABLE, INITIALLY DEFERRED or IMMEDIATE, [NOT] ENFORCED, and where `table`, NOT VALID and
/// NO INHERIT. Returns (deferrable, deferred, enforced, not valid), each as written.
fn constraint_attributes(
    c: &mut Cursor,
    table: bool,
    what: &str,
) -> Result<(Option<bool>, Option<bool>, Option<bool>, bool)> {
    let (mut deferrable, mut deferred, mut enforced, mut not_valid) = (None, None, None, false);
    let set = |slot: &mut Option<bool>, v: bool| -> Result<()> {
        if slot.is_some_and(|s| s != v) {
            return Err(Error::coded("42601", "conflicting constraint properties"));
        }
        *slot = Some(v);
        Ok(())
    };
    loop {
        if c.kws(&["NOT", "DEFERRABLE"]) {
            set(&mut deferrable, false)?;
        } else if c.kw("DEFERRABLE") {
            set(&mut deferrable, true)?;
        } else if c.kws(&["INITIALLY", "DEFERRED"]) {
            set(&mut deferred, true)?;
        } else if c.kws(&["INITIALLY", "IMMEDIATE"]) {
            set(&mut deferred, false)?;
        } else if c.kws(&["NOT", "ENFORCED"]) {
            set(&mut enforced, false)?;
        } else if c.kw("ENFORCED") {
            set(&mut enforced, true)?;
        } else if table && c.kws(&["NOT", "VALID"]) {
            not_valid = true;
        } else if table && c.kws(&["NO", "INHERIT"]) {
            return Err(Error::new(format!(
                "{what}: FOREIGN KEY constraints cannot be marked NO INHERIT"
            )));
        } else {
            break;
        }
        if deferrable == Some(false) && deferred == Some(true) {
            return Err(Error::new(format!(
                "{what}: constraint declared INITIALLY DEFERRED must be DEFERRABLE"
            )));
        }
    }
    Ok((deferrable, deferred, enforced, not_valid))
}

/// One referential action, after ON DELETE or ON UPDATE: its code, and the columns SET NULL or SET
/// DEFAULT lists, only ON DELETE's.
fn referential_action(c: &mut Cursor, delete: bool, what: &str) -> Result<(char, Vec<String>)> {
    let code = if c.kws(&["NO", "ACTION"]) {
        'a'
    } else if c.kw("RESTRICT") {
        'r'
    } else if c.kw("CASCADE") {
        'c'
    } else if c.kws(&["SET", "NULL"]) {
        'n'
    } else if c.kws(&["SET", "DEFAULT"]) {
        'd'
    } else {
        return Err(c.wanted("NO ACTION, RESTRICT, CASCADE, SET NULL or SET DEFAULT"));
    };
    let mut columns = Vec::new();
    if matches!(code, 'n' | 'd') && c.peek() == Some(&Token::LParen) {
        let set = if code == 'n' {
            "SET NULL"
        } else {
            "SET DEFAULT"
        };
        if !delete {
            return Err(Error::new(format!(
                "{what}: a column list with {set} is only supported for ON DELETE actions"
            )));
        }
        let mut g = Cursor {
            t: c.group()?,
            i: 0,
        };
        loop {
            columns.push(g.ident()?);
            if !g.token(Token::Comma) {
                break;
            }
        }
        end(&g, what)?;
    }
    Ok((code, columns))
}

/// A foreign key's REFERENCES and what follows it, the cursor standing at REFERENCES: the parent,
/// its columns, MATCH, the actions and the attributes. `table` where it is a table's constraint.
fn key_reference(
    c: &mut Cursor,
    name: Option<String>,
    (columns, period): (Vec<String>, bool),
    table: bool,
    what: &str,
) -> Result<KeyReference> {
    c.expect("REFERENCES")?;
    let parent = c.name()?;
    let (parent_columns, parent_period) = if c.peek() == Some(&Token::LParen) {
        let (out, period) = period_columns(c, what)?;
        (Some(out), period)
    } else {
        (None, false)
    };
    let full = if c.kw("MATCH") {
        if c.kw("FULL") {
            true
        } else if c.kw("SIMPLE") {
            false
        } else if c.kw("PARTIAL") {
            return Err(Error::new(format!(
                "{what}: MATCH PARTIAL not yet implemented"
            )));
        } else {
            return Err(c.wanted("FULL, PARTIAL or SIMPLE"));
        }
    } else {
        false
    };
    let (mut on_delete, mut on_update) = (None, None);
    loop {
        if on_delete.is_none() && c.kws(&["ON", "DELETE"]) {
            on_delete = Some(referential_action(c, true, what)?);
        } else if on_update.is_none() && c.kws(&["ON", "UPDATE"]) {
            on_update = Some(referential_action(c, false, what)?);
        } else {
            break;
        }
    }
    let (deferrable, deferred, enforced, not_valid) = constraint_attributes(c, table, what)?;
    let deferred = deferred.unwrap_or(false);
    Ok(KeyReference {
        name,
        columns,
        period,
        parent,
        parent_columns,
        parent_period,
        full,
        on_delete: on_delete.unwrap_or(('a', Vec::new())),
        on_update: on_update.unwrap_or(('a', Vec::new())),
        // INITIALLY DEFERRED makes it DEFERRABLE, as PostgreSQL's grammar does.
        deferrable: deferrable.unwrap_or(false) || deferred,
        deferred,
        enforced: enforced.unwrap_or(true),
        not_valid,
    })
}

/// A table's FOREIGN KEY constraint, the cursor standing at its first word: [CONSTRAINT name]
/// FOREIGN KEY (columns) REFERENCES …; none where it is another constraint.
fn table_key_reference(c: &mut Cursor, what: &str) -> Result<Option<KeyReference>> {
    let start = c.i;
    let name = if c.kw("CONSTRAINT") {
        Some(c.ident()?)
    } else {
        None
    };
    if !c.kws(&["FOREIGN", "KEY"]) {
        c.i = start;
        return Ok(None);
    }
    let columns = period_columns(c, what)?;
    key_reference(c, name, columns, true, what).map(Some)
}

/// A foreign key's columns in parentheses, the cursor standing at the parenthesis, as PostgreSQL's
/// grammar reads them: one or more, and PERIOD before the last where there are two or more.
/// Returns the columns, and whether the last is PERIOD.
fn period_columns(c: &mut Cursor, what: &str) -> Result<(Vec<String>, bool)> {
    let mut g = Cursor {
        t: c.group()?,
        i: 0,
    };
    let mut columns = Vec::new();
    let mut period = false;
    loop {
        // PERIOD before a name; a column named period stands alone.
        if g.is("PERIOD") && matches!(g.peek_at(1), Some(Token::Word(_))) {
            if columns.is_empty() {
                return Err(Error::new(format!(
                    "{what}: PERIOD is read only before the last of two or more columns"
                )));
            }
            g.i += 1;
            period = true;
        }
        columns.push(g.ident()?);
        if !g.token(Token::Comma) {
            break;
        }
        if period {
            return Err(Error::new(format!(
                "{what}: PERIOD is read only before the last of two or more columns"
            )));
        }
    }
    end(&g, what)?;
    Ok((columns, period))
}

/// What a column of a CREATE TABLE writes that sqlparser 0.63 does not read, taken out of its
/// tokens: its identity and the sequence's options, its generation expression, NULLS [NOT]
/// DISTINCT on its UNIQUE, its STORAGE and COMPRESSION as written, and the index of each PRIMARY
/// KEY and UNIQUE it writes, in turn.
#[derive(Default)]
pub(crate) struct ColumnExtras {
    pub identity: Option<(bool, Vec<SequenceOption>)>,
    pub generated: Option<Generated>,
    pub unique_nulls_distinct: Option<bool>,
    pub storage: Option<String>,
    pub compression: Option<String>,
    pub keys: Vec<KeyIndex>,
}

/// What a key writes of its index: its storage parameters, each name with its value as written,
/// and the tablespace USING INDEX TABLESPACE names.
#[derive(Clone, Debug, Default)]
pub(crate) struct KeyIndex {
    pub options: Vec<(String, Option<String>)>,
    pub tablespace: Option<String>,
}

/// What a CREATE TABLE writes outside its columns that sqlparser 0.63 does not read: the index of
/// each table PRIMARY KEY and UNIQUE, counted in the order written, and of each EXCLUDE; then the
/// access method USING names, the storage parameters WITH gives, each name with its value as
/// written, and the tablespace TABLESPACE names.
#[derive(Default)]
pub(crate) struct TableClauses {
    pub keys: Vec<KeyIndex>,
    pub excludes: Vec<KeyIndex>,
    pub using: Option<String>,
    pub options: Vec<(String, Option<String>)>,
    pub tablespace: Option<String>,
}

/// A CREATE TABLE's tokens with what sqlparser does not read taken out, what each column wrote, its
/// foreign keys, in the order written, which of its PRIMARY KEYs and UNIQUEs, counted in the
/// order written, are WITHOUT OVERLAPS, and what it writes outside its columns.
pub(crate) type TableExtras = (
    Vec<Token>,
    Vec<(String, ColumnExtras)>,
    Vec<KeyReference>,
    Vec<usize>,
    TableClauses,
);

/// A table's storage parameters as written, as 18.6 keeps them in its reloptions: in the order
/// written, a name given twice refused, one given no value `true`; a TOAST table's checked and kept
/// nowhere, since a snail keeps no TOAST table. Where the table is `made`, `oids` false is taken
/// and kept nowhere, and true refused, as CREATE TABLE refuses it.
fn table_options(
    set: Vec<(String, Option<String>)>,
    made: bool,
) -> Result<Vec<(String, String)>> {
    let mut seen: Vec<String> = Vec::new();
    let mut given: Vec<(String, String)> = Vec::new();
    for (k, v) in set {
        if seen.contains(&k) {
            return Err(Error::coded(
                "22023",
                format!("parameter \"{k}\" specified more than once"),
            ));
        }
        seen.push(k.clone());
        let v = v.unwrap_or_else(|| "true".to_string());
        if made && k == "oids" {
            match crate::read::truth(&v) {
                Some(false) => continue,
                Some(true) => {
                    return Err(Error::coded("0A000", "tables declared WITH OIDS are not supported"))
                }
                None => return Err(Error::coded("42601", "oids requires a Boolean value")),
            }
        }
        let v = crate::methods::table_param(&k, &format!("'{}'", v.replace('\'', "''")))?;
        given.push((k, v));
    }
    given.retain(|(k, _)| !k.starts_with("toast."));
    Ok(given)
}

/// The access method a CREATE TABLE names: `heap`, as every table of 18.6's is; an index's refused
/// in 18.6's words, as any other is.
fn table_method(name: &str) -> Result<()> {
    match name {
        "heap" => Ok(()),
        _ if Method::of_name(name).is_some() => Err(Error::coded(
            "42809",
            format!("access method \"{name}\" is not of type TABLE"),
        )),
        _ => Err(Error::coded("42704", format!("access method \"{name}\" does not exist"))),
    }
}

/// A column's STORAGE as written, for a column of type `ty` its type stores as `typed`: the
/// attstorage it sets, none for DEFAULT; refused in 18.6's words.
fn storage_set(word: &str, typed: char, ty: ColumnType) -> Result<Option<char>> {
    let set = match word {
        "plain" => Some('p'),
        "external" => Some('e'),
        "extended" => Some('x'),
        "main" => Some('m'),
        "default" => None,
        _ => return Err(Error::coded("22023", format!("invalid storage type \"{word}\""))),
    };
    if set.is_some_and(|x| x != 'p') && typed == 'p' {
        return Err(Error::coded(
            "0A000",
            format!(
                "column data type {} can only have storage PLAIN",
                crate::read::typed::type_name(ty)
            ),
        ));
    }
    Ok(set)
}

/// A column's COMPRESSION as written, for a column of type `ty` its type stores as `typed`: the
/// attcompression it sets, none for DEFAULT; refused in 18.6's words, lz4 as a server built without
/// it refuses it.
fn compression_set(word: &str, typed: char, ty: ColumnType) -> Result<Option<char>> {
    match word {
        "default" => Ok(None),
        _ if typed == 'p' => Err(Error::coded(
            "0A000",
            format!(
                "column data type {} does not support compression",
                crate::read::typed::type_name(ty)
            ),
        )),
        "pglz" => Ok(Some('p')),
        "lz4" => Err(Error::coded(
            "0A000",
            "compression method lz4 not supported\nDETAIL:  This functionality requires the \
             server to be built with lz4 support.",
        )),
        _ => Err(Error::coded("22023", format!("invalid compression method \"{word}\""))),
    }
}

/// What a key writes of its index, read as CREATE INDEX reads it on the key's access method: its
/// tablespace, then its storage parameters, as reloptions holds them.
fn key_options(index: &KeyIndex, method: Method) -> Result<Vec<(String, String)>> {
    if let Some(s) = &index.tablespace {
        tablespace(s)?;
    }
    let mut options: Vec<(String, String)> = Vec::new();
    for (k, v) in &index.options {
        if options.iter().any(|(x, _)| x == k) {
            return Err(Error::coded(
                "22023",
                format!("parameter \"{k}\" specified more than once"),
            ));
        }
        let v = v.clone().unwrap_or_else(|| "true".to_string());
        let v = crate::methods::storage_param(method, k, &format!("'{}'", v.replace('\'', "''")))?;
        options.push((k.clone(), v));
    }
    Ok(options)
}

/// A tablespace a statement places a relation in: `pg_default`, where every relation of a snail
/// lies; `pg_global` and any other refused in 18.6's words.
fn tablespace(name: &str) -> Result<()> {
    match name {
        "pg_default" => Ok(()),
        "pg_global" => Err(Error::coded(
            "22023",
            "only shared relations can be placed in pg_global tablespace",
        )),
        _ => Err(Error::coded("42704", format!("tablespace \"{name}\" does not exist"))),
    }
}

/// LIKE's options, each a bit in the order written here; ALL is every one.
const LIKE_OPTIONS: [&str; 9] = [
    "comments",
    "compression",
    "constraints",
    "defaults",
    "generated",
    "identity",
    "indexes",
    "statistics",
    "storage",
];

/// What a CREATE TABLE's LIKE items write besides their columns: the names of the columns they
/// copy, the CHECKs they copy, and the statements 18.6 runs once the table is made, each with the
/// comment on the index it makes.
#[derive(Default)]
struct Liked {
    columns: Vec<String>,
    checks: Vec<String>,
    after: Vec<(String, Option<String>)>,
}

/// A column's type as a DDL writes it again: its domain, or its type as PostgreSQL names it with
/// its modifiers, one of the file's by its schema, each part quoted where it needs it.
fn written_type(c: &Column) -> String {
    use crate::read::calls::quote_ident as q;
    let n = c.domain.clone().unwrap_or_else(|| c.ty.pg_name());
    let base = n.trim_end_matches("[]");
    let arrays = &n[base.len()..];
    match base.split_once('.') {
        Some((s, o)) if !base.contains(['(', ' ', '"']) => format!("{}.{}{arrays}", q(s), q(o)),
        _ => n,
    }
}

/// A key's `[WITH ( p [= v] [, …] )] [USING INDEX TABLESPACE t]`, read where the cursor stands, as
/// PostgreSQL's grammar reads them: a WITH after the tablespace stops it there.
fn key_index(c: &mut Cursor, what: &str) -> Result<KeyIndex> {
    let mut k = KeyIndex::default();
    if c.is("WITH") && c.peek_at(1) == Some(&Token::LParen) {
        c.i += 1;
        k.options = parameter_list(c, false, what)?;
    }
    if c.kws(&["USING", "INDEX", "TABLESPACE"]) {
        k.tablespace = Some(c.ident()?);
        if c.is("WITH") {
            return Err(Error::new("syntax error at or near \"WITH\""));
        }
    }
    Ok(k)
}

/// A storage parameter list, `( p [= v] [, …] )`, where the cursor stands, as `parameters` reads
/// it, the cursor left after it.
fn parameter_list(
    c: &mut Cursor,
    dotted: bool,
    what: &str,
) -> Result<Vec<(String, Option<String>)>> {
    let start = c.i;
    c.group()?;
    let mut list = Cursor {
        t: c.t[start..c.i].to_vec(),
        i: 0,
    };
    parameters(&mut list, false, dotted, what)
}

/// A table key's or EXCLUDE's tokens with what it writes of its index taken out, and that; a WITH
/// or a USING INDEX TABLESPACE inside parentheses is the key's own.
fn key_index_out(element: Vec<Token>, what: &str) -> Result<(Vec<Token>, KeyIndex)> {
    let mut e = Cursor { t: element, i: 0 };
    let mut out = Vec::new();
    let mut k = KeyIndex::default();
    while !e.done() {
        if (e.is("WITH") && e.peek_at(1) == Some(&Token::LParen))
            || (e.is("USING") && Cursor::word_is(e.peek_at(1), "INDEX"))
        {
            if !k.options.is_empty() || k.tablespace.is_some() {
                return Err(Error::new(format!("syntax error at or near \"{}\"", e.t[e.i])));
            }
            k = key_index(&mut e, what)?;
            continue;
        }
        if e.peek() == Some(&Token::LParen) {
            let start = e.i;
            e.group()?;
            out.extend_from_slice(&e.t[start..e.i]);
            continue;
        }
        out.push(e.t[e.i].clone());
        e.i += 1;
    }
    Ok((out, k))
}

/// A CREATE TABLE's clauses after its parenthesis, `[USING m] [WITH ( … ) | WITHOUT OIDS]
/// [TABLESPACE t]`, as PostgreSQL's grammar orders them, read into `clauses`; the cursor left at
/// the first token it does not read, refused where it is one of them out of its place.
fn table_clauses(c: &mut Cursor, clauses: &mut TableClauses, what: &str) -> Result<()> {
    if c.kw("USING") {
        clauses.using = Some(c.ident()?);
    }
    if c.kws(&["WITHOUT", "OIDS"]) {
    } else if c.is("WITH") && c.peek_at(1) == Some(&Token::LParen) {
        c.i += 1;
        clauses.options = parameter_list(c, true, what)?;
    } else if c.kw("WITH") {
        return Err(match c.peek() {
            Some(t) => Error::new(format!("syntax error at or near \"{t}\"")),
            None => Error::new("syntax error at end of input"),
        });
    }
    if c.kw("TABLESPACE") {
        clauses.tablespace = Some(c.ident()?);
    }
    if ["USING", "WITH", "WITHOUT", "TABLESPACE"].iter().any(|w| c.is(w)) {
        return Err(Error::new(format!("syntax error at or near \"{}\"", c.t[c.i])));
    }
    Ok(())
}

/// A CREATE INDEX's tokens with its operator classes' parameters, ONLY and its TABLESPACE taken
/// out, those parameters, by key, and the tablespace.
pub(crate) type IndexExtras = (Vec<Token>, Vec<(usize, String)>, Option<String>);

/// A CREATE TABLE's tokens with what sqlparser does not read taken out, and what was taken, by
/// column name. Refuses by name the forms of a key or a column the snail does not hold.
pub(crate) fn create_table_extras(tokens: &[Token]) -> Result<Option<TableExtras>> {
    let c = Cursor::new(tokens);
    let mut head = Cursor {
        t: c.t.clone(),
        i: 0,
    };
    if !head.kw("CREATE") {
        return Ok(None);
    }
    for kind in ["TEMP", "TEMPORARY", "UNLOGGED", "GLOBAL", "LOCAL"] {
        if head.is(kind) {
            return Err(Error::new(format!(
                "CREATE {kind} TABLE: a snail's tables are kept in its file, each one logged and lasting"
            )));
        }
    }
    if !head.kw("TABLE") {
        return Ok(None);
    }
    head.kws(&["IF", "NOT", "EXISTS"]);
    let table = head.name()?;
    let open = head.i;
    if head.peek() != Some(&Token::LParen) {
        return Ok(None);
    }
    let elements = head.items()?;
    let close = head.i;
    let what = format!("CREATE TABLE {table}");
    let mut clauses = TableClauses::default();
    table_clauses(&mut head, &mut clauses, &what)?;
    let mut extras = Vec::new();
    let mut references = Vec::new();
    let mut kept_elements: Vec<Vec<Token>> = Vec::new();
    let (mut keys, mut without_overlaps) = (0, Vec::new());
    for element in elements {
        let mut e = Cursor { t: element, i: 0 };
        let first = matches!(e.peek(), Some(Token::Word(w)) if w.quote_style.is_none()
            && ["CONSTRAINT", "PRIMARY", "UNIQUE", "CHECK", "FOREIGN", "EXCLUDE", "LIKE"]
                .iter()
                .any(|k| w.value.eq_ignore_ascii_case(k)));
        if first {
            if let Some(r) = table_key_reference(&mut e, &table)? {
                end(&e, &format!("{table}'s FOREIGN KEY"))?;
                references.push(r);
                continue;
            }
            // A PRIMARY KEY or a UNIQUE whose last column is WITHOUT OVERLAPS: the two words taken
            // out, and the key counted among the table's PRIMARY KEYs and UNIQUEs.
            let mut k = Cursor {
                t: e.t.clone(),
                i: 0,
            };
            if k.kw("CONSTRAINT") {
                k.ident()?;
            }
            let keyed = k.kws(&["PRIMARY", "KEY"]) || k.kw("UNIQUE");
            // What a key or an EXCLUDE writes of its index, taken out.
            if keyed || k.is("EXCLUDE") {
                let (t, index) = key_index_out(std::mem::take(&mut e.t), &what)?;
                e.t = t;
                match keyed {
                    true => clauses.keys.push(index),
                    false => clauses.excludes.push(index),
                }
            }
            // A CHECK's NOT VALID after its expression, which the table made empty validates at
            // once, as 18.6 does.
            if k.kw("CHECK") && k.group().is_ok() {
                let after = k.i;
                let not_valid = e.t[after..].windows(2).position(|w| {
                    Cursor::word_is(Some(&w[0]), "NOT") && Cursor::word_is(Some(&w[1]), "VALID")
                });
                if let Some(at) = not_valid {
                    e.t.drain(after + at..after + at + 2);
                }
            }
            let written = e.t.windows(2).position(|w| {
                Cursor::word_is(Some(&w[0]), "WITHOUT") && Cursor::word_is(Some(&w[1]), "OVERLAPS")
            });
            if let Some(at) = written {
                let closes = keyed && {
                    let _ = k.kws(&["NULLS", "NOT", "DISTINCT"]) || k.kws(&["NULLS", "DISTINCT"]);
                    k.peek() == Some(&Token::LParen) && k.group().is_ok() && at + 3 == k.i
                };
                if !closes {
                    return Err(Error::new(format!(
                        "{table}: WITHOUT OVERLAPS is read only after the last column of a \
                         PRIMARY KEY's or a UNIQUE's columns"
                    )));
                }
                without_overlaps.push(keys);
                let mut t = e.t;
                t.drain(at..at + 2);
                kept_elements.push(t);
            } else {
                kept_elements.push(e.t);
            }
            keys += usize::from(keyed);
            continue;
        }
        let column = e.ident()?;
        let mut x = ColumnExtras::default();
        let mut out: Vec<Token> = e.t[..e.i].to_vec();
        // Whether a constraint or a COLLATE is written yet: STORAGE and COMPRESSION come before.
        let mut qualified = false;
        while !e.done() {
            qualified |= [
                "COLLATE",
                "CONSTRAINT",
                "NOT",
                "NULL",
                "DEFAULT",
                "CHECK",
                "PRIMARY",
                "UNIQUE",
                "REFERENCES",
                "GENERATED",
            ]
            .iter()
            .any(|w| e.is(w));
            // STORAGE, then COMPRESSION, after the column's type.
            if (e.is("STORAGE") || e.is("COMPRESSION"))
                && out.len() > 1
                && matches!(e.peek_at(1), Some(Token::Word(_)))
            {
                let storage = e.is("STORAGE");
                let placed = match storage {
                    true => x.storage.is_none() && x.compression.is_none(),
                    false => x.compression.is_none(),
                };
                if qualified || !placed {
                    return Err(Error::new(format!("syntax error at or near \"{}\"", e.t[e.i])));
                }
                e.i += 1;
                let word = e.ident()?;
                match storage {
                    true => x.storage = Some(word),
                    false => x.compression = Some(word),
                }
                continue;
            }
            if e.kws(&["PRIMARY", "KEY"]) {
                out.extend_from_slice(&e.t[e.i - 2..e.i]);
                x.keys.push(key_index(&mut e, &what)?);
                continue;
            }
            // A REFERENCES, named or not, with its MATCH, actions and attributes.
            if e.is("REFERENCES")
                || (e.is("CONSTRAINT") && Cursor::word_is(e.peek_at(2), "REFERENCES"))
            {
                let name = if e.kw("CONSTRAINT") {
                    Some(e.ident()?)
                } else {
                    None
                };
                let what = format!("{table}.{column}");
                references.push(key_reference(
                    &mut e,
                    name,
                    (vec![column.clone()], false),
                    false,
                    &what,
                )?);
                continue;
            }
            if e.kws(&["GENERATED", "ALWAYS", "AS", "IDENTITY"])
                || e.kws(&["GENERATED", "BY", "DEFAULT", "AS", "IDENTITY"])
            {
                let always = Cursor::word_is(e.t.get(e.i - 3), "ALWAYS");
                let options = if e.peek() == Some(&Token::LParen) {
                    let inner = e.group()?;
                    let mut o = Cursor { t: inner, i: 0 };
                    sequence_options(&mut o, &format!("{table}.{column}'s identity"), true)?
                } else {
                    Vec::new()
                };
                x.identity = Some((always, options));
                continue;
            }
            if e.kws(&["GENERATED", "ALWAYS", "AS"]) {
                let expr = expression(&e.group()?)?;
                let stored = if e.kw("STORED") {
                    true
                } else {
                    e.kw("VIRTUAL");
                    false
                };
                x.generated = Some(Generated { expr, stored });
                continue;
            }
            if e.kw("UNIQUE") {
                out.push(e.t[e.i - 1].clone());
                if e.kws(&["NULLS", "NOT", "DISTINCT"]) {
                    x.unique_nulls_distinct = Some(false);
                } else if e.kws(&["NULLS", "DISTINCT"]) {
                    x.unique_nulls_distinct = Some(true);
                }
                x.keys.push(key_index(&mut e, &what)?);
                continue;
            }
            if e.is("NATIONAL")
                && (Cursor::word_is(e.peek_at(1), "CHARACTER")
                    || Cursor::word_is(e.peek_at(1), "CHAR"))
            {
                // PostgreSQL reads NATIONAL CHARACTER as CHARACTER.
                e.i += 1;
                continue;
            }
            if e.peek() == Some(&Token::LParen) {
                let start = e.i;
                e.group()?;
                out.extend_from_slice(&e.t[start..e.i]);
                continue;
            }
            out.push(e.t[e.i].clone());
            e.i += 1;
        }
        kept_elements.push(out);
        extras.push((column, x));
    }
    let mut kept: Vec<Token> = c.t[..open + 1].to_vec();
    for (n, element) in kept_elements.into_iter().enumerate() {
        if n > 0 {
            kept.push(Token::Comma);
        }
        kept.extend(element);
    }
    kept.push(c.t[close - 1].clone());
    kept.extend_from_slice(&c.t[head.i..]);
    Ok(Some((kept, extras, references, without_overlaps, clauses)))
}

/// A CREATE INDEX's tokens with each operator class's parameters taken out, and those taken, by
/// the position of the key they follow; ONLY before its table, which names no table but the one
/// it names, and its TABLESPACE taken out, and the tablespace.
pub(crate) fn index_extras(tokens: &[Token]) -> Result<IndexExtras> {
    let c = Cursor::new(tokens);
    let mut head = Cursor {
        t: c.t.clone(),
        i: 0,
    };
    // The key list is the first parenthesis after ON's table.
    while !head.done() && !head.is("ON") {
        head.i += 1;
    }
    if head.done() {
        return Ok((c.t, Vec::new(), None));
    }
    head.i += 1;
    let only = head.kw("ONLY").then_some(head.i - 1);
    head.name()?;
    if head.kw("USING") {
        head.ident()?;
    }
    if head.peek() != Some(&Token::LParen) {
        return Ok((c.t, Vec::new(), None));
    }
    let open = head.i;
    let keys = head.items()?;
    let close = head.i;
    let mut kept: Vec<Token> = c.t[..open + 1]
        .iter()
        .enumerate()
        .filter(|(i, _)| Some(*i) != only)
        .map(|(_, t)| t.clone())
        .collect();
    let mut params = Vec::new();
    for (n, key) in keys.into_iter().enumerate() {
        if n > 0 {
            kept.push(Token::Comma);
        }
        if key.iter().any(|t| Cursor::word_is(Some(t), "OVER")) {
            return Err(Error::coded(
                "42P20",
                "window functions are not allowed in index expressions",
            ));
        }
        // An operator class's parameters: a parenthesis after a name, past the key's expression.
        let mut k = Cursor { t: key, i: 0 };
        let mut out = Vec::new();
        while !k.done() {
            let after_word = k.i > 0 && matches!(k.t.get(k.i - 1), Some(Token::Word(_)));
            if k.peek() == Some(&Token::LParen) && after_word && !out.is_empty() && k.i > 1 {
                let start = k.i;
                let inner = k.group()?;
                // A function's arguments follow its name with nothing between; an operator class
                // follows the key's expression, so a parenthesis after a word that follows another
                // word or a closing parenthesis is the operator class's.
                let before = &k.t[start - 2];
                if matches!(before, Token::Word(_) | Token::RParen) {
                    params.push((n, text(&inner)));
                    continue;
                }
                out.extend_from_slice(&k.t[start..k.i]);
                continue;
            }
            out.push(k.t[k.i].clone());
            k.i += 1;
        }
        kept.extend(out);
    }
    kept.push(c.t[close - 1].clone());
    // TABLESPACE after the keys, their INCLUDE and WITH, before WHERE.
    let mut tail = Cursor {
        t: c.t[close..].to_vec(),
        i: 0,
    };
    let mut tablespace = None;
    while !tail.done() && !tail.is("WHERE") {
        // INCLUDE names columns alone.
        if tail.is("INCLUDE") && tail.peek_at(1) == Some(&Token::LParen) {
            let at = tail.i;
            tail.i += 1;
            let named = tail.items()?;
            let column = |x: &Vec<Token>| {
                let mut words = x.iter().filter(|t| !matches!(t, Token::Whitespace(_)));
                matches!((words.next(), words.next()), (Some(Token::Word(_)), None))
            };
            if !named.iter().all(column) {
                return Err(Error::coded(
                    "0A000",
                    "expressions are not supported in included columns",
                ));
            }
            kept.extend_from_slice(&tail.t[at..tail.i]);
            continue;
        }
        if tail.peek() == Some(&Token::LParen) {
            let start = tail.i;
            tail.group()?;
            kept.extend_from_slice(&tail.t[start..tail.i]);
            continue;
        }
        if tail.kw("TABLESPACE") {
            tablespace = Some(tail.ident()?);
            if tail.is("WITH") {
                return Err(Error::new("syntax error at or near \"WITH\""));
            }
            continue;
        }
        kept.push(tail.t[tail.i].clone());
        tail.i += 1;
    }
    kept.extend_from_slice(&tail.t[tail.i..]);
    Ok((kept, params, tablespace))
}

/// Whether a statement's first words, lower case, are CREATE [OR REPLACE] FUNCTION or PROCEDURE.
pub(crate) fn routine(words: &[String]) -> bool {
    let made = |x: Option<&String>| matches!(x.map(String::as_str), Some("function" | "procedure"));
    words.first().map(String::as_str) == Some("create")
        && (made(words.get(1))
            || words.get(1).map(String::as_str) == Some("or")
                && words.get(2).map(String::as_str) == Some("replace")
                && made(words.get(3)))
}

/// The statements of a DDL, split on their semicolons by sqlparser's PostgreSQL tokenizer.
pub(crate) fn statements(ddl: &str) -> Result<Vec<Vec<Token>>> {
    Ok(pieces(ddl)?.into_iter().filter(|s| said(s)).collect())
}

/// A statement as the kept text holds it, and the lines before it there: a routine made under
/// check_function_bodies off between a line setting it off and one setting it back, as a dump sets
/// it, so the text is read again, and loads in PostgreSQL, as the routine was made.
pub(crate) fn kept_statement(ddl: &str, checked: bool) -> Result<(String, usize)> {
    let kind = statements(ddl)?.first().map(|t| head(t).0).unwrap_or_default();
    let routine = kind.starts_with("CREATE") && (kind.ends_with("FUNCTION") || kind.ends_with("PROCEDURE"));
    Ok(match routine && !checked {
        true => (format!("SET check_function_bodies = off;\n{ddl};\nRESET check_function_bodies;\n"), 1),
        false => (format!("{ddl};\n"), 0),
    })
}

/// A DDL's text with its last statement ended, as psql ends a file's last statement: as written
/// where a `;` ends it, a comment after the last `;` being no statement; else with a `;` after it,
/// on a line of its own where a comment to the line's end follows the statement.
pub(crate) fn ended(ddl: &str) -> Result<std::borrow::Cow<'_, str>> {
    let last = pieces(ddl)?.pop().unwrap_or_default();
    if !said(&last) {
        return Ok(std::borrow::Cow::Borrowed(ddl));
    }
    let to_line_end = last
        .iter()
        .rev()
        .find(|t| {
            !matches!(
                t,
                Token::Whitespace(Whitespace::Space | Whitespace::Tab | Whitespace::Newline)
            )
        })
        .is_some_and(|t| matches!(t, Token::Whitespace(Whitespace::SingleLineComment { .. })));
    let end = if to_line_end { "\n;\n" } else { ";\n" };
    Ok(std::borrow::Cow::Owned(format!("{}{end}", ddl.trim_end())))
}

/// Whether a piece of a DDL between its semicolons holds more than whitespace and comments.
fn said(piece: &[Token]) -> bool {
    piece.iter().any(|t| {
        !matches!(
            t,
            Token::Whitespace(
                Whitespace::Space
                    | Whitespace::Tab
                    | Whitespace::Newline
                    | Whitespace::SingleLineComment { .. }
                    | Whitespace::MultiLineComment(_)
            )
        )
    })
}

/// A DDL split on its semicolons, the piece after the last among them: whitespace and comments
/// only where a `;` ends the last statement.
fn pieces(ddl: &str) -> Result<Vec<Vec<Token>>> {
    cut(&crate::read::scanned_unseeded(ddl, crate::regs::LATEST)?)
}

/// A CREATE VIEW's words as `scanned_view` reads its text, where `statements` leaves them as written,
/// each ONLY taken off (`only_read`).
fn view_scanned(tokens: &[Token]) -> Result<Vec<Token>> {
    let text = only_read(&written(tokens)).0;
    let text = crate::read::scanned_view(&text, crate::regs::LATEST)?;
    Ok(crate::read::image::tokens(&text)?
        .into_iter()
        .map(|t| t.token)
        .collect())
}

/// Among the relations a view's question names, in the order written, the places of those it
/// names after ONLY (`FROM ONLY t`, `JOIN ONLY ( t )`), which `scanned_view` takes off.
fn only_named(tokens: &[Token]) -> Vec<usize> {
    let solid: Vec<&Token> = tokens.iter().filter(|t| !matches!(t, Token::Whitespace(_))).collect();
    only_places(&solid).into_iter().map(|(at, _)| at).collect()
}

/// A view's text as the parser reads it, each ONLY `only_named` finds written as blanks, with the
/// places among its relations of those so named.
pub(crate) fn only_read(text: &str) -> (String, Vec<usize>) {
    if !text.to_ascii_lowercase().contains("only") {
        return (text.to_string(), Vec::new());
    }
    let Ok(spans) = crate::read::statement::spans(text) else {
        return (text.to_string(), Vec::new());
    };
    let solid: Vec<&(Token, usize, usize)> = spans
        .iter()
        .filter(|t| !matches!(t.0, Token::Whitespace(_) | Token::EOF))
        .collect();
    let places = only_places(&solid.iter().map(|t| &t.0).collect::<Vec<_>>());
    let mut out = text.as_bytes().to_vec();
    for i in places.iter().flat_map(|(_, blank)| blank) {
        out[solid[*i].1..solid[*i].2].fill(b' ');
    }
    match String::from_utf8(out) {
        Ok(read) => (read, places.into_iter().map(|(at, _)| at).collect()),
        Err(_) => (text.to_string(), Vec::new()),
    }
}

/// Each relation named after ONLY among the solid tokens of a view's question: its place among the
/// relations named, in the order written, and the tokens of ONLY and its parentheses.
fn only_places(solid: &[&Token]) -> Vec<(usize, Vec<usize>)> {
    let word = |i: usize| match solid.get(i) {
        Some(Token::Word(w)) if w.quote_style.is_none() => Some(w.value.to_ascii_uppercase()),
        _ => None,
    };
    let mut out = Vec::new();
    let mut named = 0;
    // At each depth of parentheses, whether a FROM list is read there, and whether the parenthesis
    // is a call whose grammar writes FROM inside it.
    let (mut listing, mut calls) = (vec![false], vec![false]);
    // The token where a FROM item begins, next.
    let mut item = None;
    for i in 0..solid.len() {
        let before = i.checked_sub(1).and_then(word);
        match solid[i] {
            Token::LParen => {
                calls.push(matches!(before.as_deref(), Some("SUBSTRING" | "EXTRACT" | "TRIM" | "OVERLAY")));
                listing.push(false);
            }
            Token::RParen if listing.len() > 1 => {
                calls.pop();
                listing.pop();
            }
            _ => {}
        }
        let w = word(i);
        if matches!(
            w.as_deref(),
            Some(
                "WHERE" | "GROUP" | "HAVING" | "ORDER" | "LIMIT" | "OFFSET" | "WINDOW" | "UNION"
                    | "INTERSECT" | "EXCEPT" | "FETCH" | "FOR" | "SELECT" | "VALUES"
            )
        ) {
            *listing.last_mut().expect("a depth") = false;
        }
        if item == Some(i) {
            match solid[i] {
                // A parenthesized join's first item begins inside it.
                Token::LParen => item = Some(i + 1),
                Token::Word(_) if w.as_deref() == Some("ONLY") => {
                    let paren = solid.get(i + 1) == Some(&&Token::LParen);
                    let at = i + 1 + usize::from(paren);
                    if matches!(solid.get(at), Some(Token::Word(_))) {
                        let mut blank = vec![i];
                        if paren {
                            let mut end = at + 1;
                            while solid.get(end) == Some(&&Token::Period) && matches!(solid.get(end + 1), Some(Token::Word(_))) {
                                end += 2;
                            }
                            if solid.get(end) == Some(&&Token::RParen) {
                                blank.extend([i + 1, end]);
                            }
                        }
                        out.push((named, blank));
                        named += 1;
                    }
                }
                Token::Word(_) if !matches!(w.as_deref(), Some("LATERAL" | "ROWS" | "SELECT" | "WITH" | "VALUES" | "TABLE")) => named += 1,
                _ => {}
            }
        }
        let from = w.as_deref() == Some("FROM")
            && !calls.last().expect("a depth")
            && !matches!(before.as_deref(), Some("DISTINCT" | "ROWS"));
        if from {
            *listing.last_mut().expect("a depth") = true;
        }
        if from || w.as_deref() == Some("JOIN") || (*solid[i] == Token::Comma && *listing.last().expect("a depth")) {
            item = Some(i + 1);
        }
    }
    out
}

/// A view's text with the names `renamed` changes changed in it, each ONLY it writes kept.
fn view_text_renamed(renamed: &crate::pinned::Renamed, text: &str) -> String {
    let (read, only) = only_read(text);
    let r = crate::pinned::text_renamed(renamed, &read);
    if only.is_empty() || r == read {
        return match only.is_empty() {
            true => r,
            false => text.to_string(),
        };
    }
    match crate::read::image::parse_sql(&r).as_deref() {
        Ok([Statement::Query(q)]) => only_kept(q, &only),
        _ => r,
    }
}

/// A view's question as its text keeps it, each relation `only_named` places written after ONLY.
fn only_kept(q: &sqlparser::ast::Query, only: &[usize]) -> String {
    if only.is_empty() {
        return crate::read::image::written(q);
    }
    let mut marked = q.clone();
    let mut written = Vec::new();
    let mut at = 0;
    let _ = sqlparser::ast::visit_relations_mut(&mut marked, |name| {
        if only.contains(&at) {
            let mark = format!("\u{5}only {at}");
            written.push((format!("\"{mark}\""), format!("ONLY {name}")));
            *name = sqlparser::ast::ObjectName::from(vec![sqlparser::ast::Ident::with_quote('"', mark)]);
        }
        at += 1;
        std::ops::ControlFlow::<()>::Continue(())
    });
    let mut text = crate::read::image::written(&marked);
    for (mark, name) in written {
        text = text.replacen(&mark, &name, 1);
    }
    text
}

/// The statements of a text as written, split on their semicolons as `statements` splits a DDL's.
pub(crate) fn semicolons(ddl: &str) -> Result<Vec<Vec<Token>>> {
    Ok(cut(ddl)?.into_iter().filter(|s| said(s)).collect())
}

/// A text split on its semicolons as it is given, every piece kept, the one after the last `;`
/// among them.
fn cut(ddl: &str) -> Result<Vec<Vec<Token>>> {
    let tokens = crate::read::image::tokens(ddl)?;
    Ok(cut_by(tokens.into_iter().map(|t| t.token).collect(), |t| t))
}

/// `items` split on their semicolons as `cut` splits a text's tokens, each item's token read by
/// `token`.
fn cut_by<T>(items: Vec<T>, token: impl Fn(&T) -> &Token) -> Vec<Vec<T>> {
    let mut out = vec![Vec::new()];
    // A routine's BEGIN … END keeps the semicolons inside it, as psql keeps them: in a statement
    // that begins CREATE [OR REPLACE] FUNCTION or PROCEDURE, each BEGIN outside parentheses opens
    // a block, a CASE inside one opens another, and END closes the last.
    // A semicolon inside parentheses stays in its statement, as psql keeps a rule's actions.
    let (mut words, mut depth, mut parens) = (Vec::<String>::new(), 0usize, 0i64);
    for item in items {
        let t = token(&item);
        if *t == Token::SemiColon && depth == 0 && parens <= 0 {
            out.push(Vec::new());
            words.clear();
            parens = 0;
            continue;
        }
        match t {
            Token::LParen => parens += 1,
            Token::RParen => parens -= 1,
            Token::Word(w) if w.quote_style.is_none() => {
                let word = w.value.to_ascii_lowercase();
                if words.len() < 4 {
                    words.push(word.clone());
                }
                if parens == 0 && routine(&words) {
                    match word.as_str() {
                        "begin" => depth += 1,
                        "case" if depth >= 1 => depth += 1,
                        "end" if depth > 0 => depth -= 1,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        out.last_mut().unwrap().push(item);
    }
    out
}

/// A statement as written, without the comments before it.
pub(crate) fn written(tokens: &[Token]) -> String {
    let start = tokens
        .iter()
        .position(|t| !matches!(t, Token::Whitespace(_)))
        .unwrap_or(tokens.len());
    tokens[start..]
        .iter()
        .map(token_written)
        .collect::<String>()
        .trim()
        .to_string()
}

/// A token as it reads again as itself: a quoted string, or a quoted name, its quotes inside it
/// doubled, or escaped in an E'' string, where sqlparser 0.63 prints them bare.
pub(crate) fn token_written(t: &Token) -> String {
    match t {
        Token::SingleQuotedString(s) => format!("'{}'", s.replace('\'', "''")),
        Token::NationalStringLiteral(s) => format!("N'{}'", s.replace('\'', "''")),
        Token::EscapedStringLiteral(s) => {
            format!("E'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
        }
        Token::Word(w) if w.quote_style == Some('"') => {
            format!("\"{}\"", w.value.replace('"', "\"\""))
        }
        other => other.to_string(),
    }
}

/// Whether a statement is an ALTER TABLE … DETACH PARTITION … CONCURRENTLY, which 18.6 runs only
/// outside a transaction block.
pub(crate) fn detaches_concurrently(ddl: &str) -> bool {
    let Ok(all) = statements(ddl) else {
        return false;
    };
    all.iter().any(|tokens| {
        let mut c = Cursor::new(tokens);
        if !c.kws(&["ALTER", "TABLE"]) {
            return false;
        }
        c.kws(&["IF", "EXISTS"]);
        c.kw("ONLY");
        if c.name().is_err() {
            return false;
        }
        c.token(Token::Mul);
        c.kws(&["DETACH", "PARTITION"]) && c.name().is_ok() && c.kw("CONCURRENTLY")
    })
}

/// `ALTER TABLE <table> CLUSTER ON <index>`, which sqlparser does not parse: (table, index).
pub(crate) fn cluster_on(tokens: &[Token]) -> Option<(String, String)> {
    let mut c = Cursor::new(tokens);
    if !c.kws(&["ALTER", "TABLE"]) {
        return None;
    }
    c.kw("ONLY");
    let table = c.name().ok()?;
    if !c.kws(&["CLUSTER", "ON"]) {
        return None;
    }
    let index = c.ident().ok()?;
    c.done().then_some((table, index))
}

/// What a statement's first words say it is, and the name it gives, as best its tokens tell.
pub(crate) fn head(tokens: &[Token]) -> (String, String) {
    let c = Cursor::new(tokens);
    let mut kind = Vec::new();
    let mut i = 0;
    let skip = [
        "OR",
        "REPLACE",
        "CONSTRAINT",
        "MATERIALIZED",
        "UNIQUE",
        "TEMP",
        "TEMPORARY",
        "UNLOGGED",
        "GLOBAL",
        "LOCAL",
    ];
    let objects = [
        "TABLE",
        "INDEX",
        "TYPE",
        "DOMAIN",
        "SEQUENCE",
        "COLLATION",
        "FUNCTION",
        "VIEW",
        "SCHEMA",
        "EXTENSION",
        "TRIGGER",
        "PROCEDURE",
        "AGGREGATE",
        "OPERATOR",
        "POLICY",
        "RULE",
    ];
    while let Some(Token::Word(w)) = c.t.get(i) {
        let v = w.value.to_uppercase();
        if w.quote_style.is_some() {
            break;
        }
        // UNLOGGED marks the relation a CREATE makes, and RECURSIVE how a view's question is
        // written: neither is part of what it makes.
        let made = kind.len() == 1 || kind.len() == 3 && kind[1] == "OR";
        if (v == "UNLOGGED" || v == "RECURSIVE") && made {
            i += 1;
            continue;
        }
        kind.push(v.clone());
        i += 1;
        // A foreign-data wrapper is named by three words.
        if v == "FOREIGN" && Cursor::word_is(c.t.get(i), "DATA") && Cursor::word_is(c.t.get(i + 1), "WRAPPER") {
            kind.extend(["DATA".to_string(), "WRAPPER".to_string()]);
            i += 2;
            break;
        }
        if v == "TEXT" && Cursor::word_is(c.t.get(i), "SEARCH") && Cursor::word_is(c.t.get(i + 1), "CONFIGURATION") {
            kind.extend(["SEARCH".to_string(), "CONFIGURATION".to_string()]);
            i += 2;
            break;
        }
        if v == "USER" && Cursor::word_is(c.t.get(i), "MAPPING") {
            kind.push("MAPPING".to_string());
            i += 1;
            break;
        }
        if objects.contains(&v.as_str()) {
            break;
        }
        if i > 1 && !skip.contains(&v.as_str()) {
            break;
        }
    }
    let mut c = Cursor { t: c.t, i };
    c.kws(&["IF", "NOT", "EXISTS"]);
    c.kws(&["IF", "EXISTS"]);
    c.kw("CONCURRENTLY");
    c.kw("ONLY");
    if kind.last().is_some_and(|k| k == "INDEX") && c.is("ON") {
        // An index the DDL leaves unnamed: named for its table.
        c.kw("ON");
        c.kw("ONLY");
        return (
            kind.join(" "),
            format!("an index on {}", c.name().unwrap_or_default()),
        );
    }
    let object = c.name().unwrap_or_default();
    (kind.join(" "), object)
}

/// A routine refused as it is made: for what its body returns, with the CONTEXT 18.6 gives a body
/// it checks, the routine by its name alone; for a place its body names, placed in the statement.
fn made_refused(tokens: &[Token], e: Error) -> Error {
    let (kind, object) = head(tokens);
    let routine = kind.starts_with("CREATE") && (kind.ends_with("FUNCTION") || kind.ends_with("PROCEDURE"));
    match routine && e.0.starts_with("return type mismatch in function declared to return ") {
        true => checked_in(e, &object),
        false if routine => placed_in_statement(tokens, e),
        false => e,
    }
}

/// A refusal of a routine's body as it is checked, where it names a place in the body, placed in
/// the CREATE statement as 18.6's client shows it: a LINE of the statement with a caret under the
/// place, the body found where the statement writes it. A quoted body written more than once in
/// the statement, or not found there, keeps its LINE in the body and its QUERY.
fn placed_in_statement(tokens: &[Token], mut e: Error) -> Error {
    if ["\nLINE ", "\nQUERY:  ", "\nCONTEXT:  "].iter().any(|w| e.0.contains(w)) {
        return e;
    }
    let text = format!("{};", written(tokens));
    let bodies: Vec<(String, bool)> = match sql_body(tokens) {
        Ok((_, Some(SqlBody::Return(t)))) => vec![(t, false)],
        Ok((_, Some(SqlBody::Atomic(all)))) => all.into_iter().map(|s| (s, false)).collect(),
        _ => quoted_body(tokens).into_iter().map(|s| (s, true)).collect(),
    };
    for (body, quoted) in bodies {
        let Some(at) = place(&e.0, &body) else {
            continue;
        };
        let found = match quoted {
            true => literal_in(&text, &body, at),
            false => {
                let mut all = text.match_indices(body.as_str());
                match (all.next(), all.next()) {
                    (Some((i, _)), None) => Some(text[..i].chars().count() + at),
                    _ => None,
                }
            }
        };
        let (first, rest) = e.0.split_once('\n').unwrap_or((&e.0, ""));
        e.0 = match found {
            Some(p) => format!("{first}\n{}{rest}", line_at(&text, p)).trim_end().to_string(),
            None if quoted => placed(&e.0, &body),
            None => return e,
        };
        return e;
    }
    e
}

/// The string after a CREATE FUNCTION's or PROCEDURE's AS, its body as pg_proc's prosrc holds it.
fn quoted_body(tokens: &[Token]) -> Option<String> {
    let solid: Vec<&Token> = tokens.iter().filter(|t| !matches!(t, Token::Whitespace(_))).collect();
    solid.windows(2).find_map(|w| match (w[0], w[1]) {
        (Token::Word(a), b) if a.quote_style.is_none() && a.value.eq_ignore_ascii_case("as") => match b {
            Token::SingleQuotedString(s) | Token::EscapedStringLiteral(s) => Some(s.clone()),
            Token::DollarQuotedString(d) => Some(d.value.clone()),
            _ => None,
        },
        _ => None,
    })
}

/// The character (from 0) of `text` that character `at` of `body` is written at, where `text`
/// writes `body` once, between dollar quotes or as a quoted string, a doubled quote or a backslash
/// in it counted as 18.6 counts them; none where it is written otherwise or more than once.
fn literal_in(text: &str, body: &str, at: usize) -> Option<usize> {
    let (t, b): (Vec<char>, Vec<char>) = (text.chars().collect(), body.chars().collect());
    let quoted = |from: usize| -> Option<usize> {
        let (mut i, mut moved) = (from, at);
        for (k, &c) in b.iter().enumerate() {
            match t.get(i) {
                Some('\\') => {
                    i += 1;
                    moved += usize::from(k < at);
                }
                Some('\'') if t.get(i + 1) == Some(&'\'') => {
                    i += 1;
                    moved += usize::from(k < at);
                }
                Some('\'') => return None,
                _ => {}
            }
            if t.get(i) != Some(&c) {
                return None;
            }
            i += 1;
        }
        (t.get(i) == Some(&'\'') && t.get(i + 1) != Some(&'\'')).then_some(from + moved)
    };
    let mut found = None;
    for cur in 0..t.len().saturating_sub(b.len()) {
        let here = match t[cur] {
            '$' if t[cur + 1..].starts_with(&b) && t.get(cur + 1 + b.len()) == Some(&'$') => Some(cur + 1 + at),
            '\'' => quoted(cur + 1),
            _ => None,
        };
        if here.is_some() {
            if found.is_some() {
                return None;
            }
            found = here;
        }
    }
    found
}

/// A refusal of the body of the routine `name` as it is checked, naming no place in it, with the
/// CONTEXT 18.6 gives it.
fn checked_in(mut e: Error, name: &str) -> Error {
    if e.sqlstate().is_some() && !e.0.contains("\nCONTEXT:  ") {
        e.0 = format!("{}\nCONTEXT:  SQL function \"{}\"", e.0, bare(name));
    }
    e
}

/// The words of a statement, white space and comments left out, unquoted words folded: what
/// sqlparser's own printing of it must give back.
fn words(tokens: &[Token]) -> Vec<String> {
    let mut out: Vec<String> = tokens
        .iter()
        .filter(|t| !matches!(t, Token::Whitespace(_)))
        .map(|t| match t {
            Token::Word(w) if w.quote_style.is_none() => w.value.to_lowercase(),
            Token::Word(w) => format!("\"{}\"", w.value),
            other => other.to_string(),
        })
        .collect();
    out.sort();
    out
}

/// Refuses a statement sqlparser read otherwise than it is written: one whose printing back holds
/// other words than it, so nothing it declares is dropped without a word. The words are compared
/// as a whole, in any order, since sqlparser prints a statement's clauses in an order of its own.
pub(crate) fn read_as_written(tokens: &[Token], st: &Statement, what: &str) -> Result<()> {
    read_as_labelled(tokens, st, what, 0)
}

/// `read_as_written` of a statement writing `bare` labels without AS, which sqlparser prints after
/// one.
fn read_as_labelled(tokens: &[Token], st: &Statement, what: &str, bare: usize) -> Result<()> {
    let back: Vec<Token> = crate::read::image::tokens(&crate::read::image::written(st))?
        .into_iter()
        .map(|t| t.token)
        .collect();
    let (a, b) = (words(tokens), words(&back));
    if a == b {
        return Ok(());
    }
    // Each word counted as often as it is written.
    let less = |x: &[String], y: &[String]| {
        let mut y = y.to_vec();
        let mut out = Vec::new();
        for w in x {
            match y.iter().position(|v| v == w) {
                Some(i) => {
                    y.remove(i);
                }
                None => out.push(w.clone()),
            }
        }
        out
    };
    let lost = less(&a, &b);
    let mut more = less(&b, &a);
    // A COLLATE after an operand that binds tighter is read with that operand in parentheses
    // (`grammar::POSTGRES`): a pair of them for each such COLLATE is no change.
    let mut wrapped = 0;
    let _ = sqlparser::ast::visit_expressions(st, |e| {
        if matches!(e, Expr::Collate { expr, .. } if matches!(**expr, Expr::Nested(_))) {
            wrapped += 1;
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
    for paren in ["(", ")"] {
        for _ in 0..wrapped {
            if let Some(i) = more.iter().position(|w| w == paren) {
                more.remove(i);
            }
        }
    }
    // IS JSON's WITH or WITHOUT UNIQUE is printed with the KEYS it may leave out.
    let mut unique = 0;
    let _ = sqlparser::ast::visit_expressions(st, |e| {
        if matches!(e, Expr::IsJson { unique_keys: Some(_), .. }) {
            unique += 1;
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
    for _ in 0..unique {
        if let Some(i) = more.iter().position(|w| w == "keys") {
            more.remove(i);
        }
    }
    if lost.is_empty() && more.len() == bare && more.iter().all(|w| w == "as") {
        return Ok(());
    }
    Err(Error::new(format!(
        "{what}: sqlparser 0.63 reads it otherwise than it is written ({}{})",
        if lost.is_empty() {
            String::new()
        } else {
            format!(
                "it drops {}",
                lost.iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            )
        },
        if more.is_empty() {
            String::new()
        } else {
            format!(
                "{}it adds {}",
                if lost.is_empty() { "" } else { "; " },
                more.iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            )
        }
    )))
}

/// The table an added column is read on before it joins its own, of letters no DDL of a snail's
/// names a table by, so that what is made with it is named as for that table and renamed after.
const STAND_IN: &str = "ⱥadded";

const NAMEDATALEN: usize = 64;

/// The longest prefix of `s` of at most `n` bytes that ends on a character.
fn clip(s: &str, n: usize) -> &str {
    let mut n = n.min(s.len());
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    &s[..n]
}

/// A name made of two names and a label, as PostgreSQL's makeObjectName makes it: the longer name
/// cut first until the whole fits 63 bytes.
fn object_name_of(name1: &str, name2: Option<&str>, label: &str) -> String {
    let mut overhead = label.len() + 1;
    if name2.is_some() {
        overhead += 1;
    }
    let avail = NAMEDATALEN - 1 - overhead;
    let (mut n1, mut n2) = (name1.len(), name2.map_or(0, str::len));
    while n1 + n2 > avail {
        if n1 > n2 {
            n1 -= 1;
        } else {
            n2 -= 1;
        }
    }
    let mut out = clip(name1, n1).to_string();
    if let Some(n) = name2 {
        out.push('_');
        out.push_str(clip(n, n2));
    }
    out.push('_');
    out.push_str(label);
    out
}

/// A name no other in the schema holds, as PostgreSQL's ChooseRelationName and
/// ChooseConstraintName choose one: the label, then the label and 1, 2 and on; no label, 1 first.
fn choose(name1: &str, name2: Option<&str>, label: &str, taken: &dyn Fn(&str) -> bool) -> String {
    let mut pass = usize::from(label.is_empty());
    let mut modlabel = match pass {
        0 => label.to_string(),
        _ => format!("{label}{pass}"),
    };
    loop {
        let n = object_name_of(name1, name2, &modlabel);
        if !taken(&n) {
            return n;
        }
        pass += 1;
        modlabel = format!("{label}{pass}");
    }
}

/// The names of an index's columns joined for its name, as PostgreSQL's ChooseIndexNameAddition
/// joins them.
fn name_addition(names: &[String]) -> String {
    let mut buf = String::new();
    for n in names {
        if !buf.is_empty() {
            buf.push('_');
        }
        let room = NAMEDATALEN - 1 - buf.len();
        buf.push_str(clip(n, room));
        if buf.len() >= NAMEDATALEN - 1 {
            break;
        }
    }
    buf
}

/// The name of the next column a table keeps an index's expression in.
fn keyed_name(columns: &[Column]) -> String {
    let name = |n: usize| format!("{}{n}", crate::catalog::KEYED);
    let n = (1..).find(|&n| !columns.iter().any(|c| c.name == name(n))).unwrap_or(1);
    name(n)
}

/// Whether an index's key is its table's whole row: the table's name where no column of its own
/// bears it, or its star, in parentheses.
fn whole_row(e: &Expr, table: &str, own: &[Column]) -> bool {
    let name = match e {
        Expr::Nested(x) => return whole_row(x, table, own),
        Expr::Identifier(i) => ident(i),
        Expr::QualifiedWildcard(n, _) => match n.0.as_slice() {
            [p] => p.as_ident().map(ident).unwrap_or_default(),
            _ => return false,
        },
        _ => return false,
    };
    name == bare(table) && !own.iter().any(|c| c.name == name)
}

/// The table's whole row inside an expression, by its name or its star, given as `made`.
fn whole_row_made_of(e: &mut Expr, table: &str, own: &[Column], made: &Expr) {
    use sqlparser::ast::{FunctionArg, FunctionArgExpr, FunctionArguments};
    let _ = sqlparser::ast::visit_expressions_mut(e, |x| {
        if whole_row(x, table, own) {
            *x = made.clone();
        } else if let Expr::Function(f) = x {
            if let FunctionArguments::List(l) = &mut f.args {
                for a in &mut l.args {
                    let (FunctionArg::Unnamed(v) | FunctionArg::Named { arg: v, .. }) = a else {
                        continue;
                    };
                    let star = match v {
                        FunctionArgExpr::QualifiedWildcard(n) => Expr::QualifiedWildcard(
                            n.clone(),
                            sqlparser::ast::helpers::attached_token::AttachedToken::empty(),
                        ),
                        _ => continue,
                    };
                    if whole_row(&star, table, own) {
                        *v = FunctionArgExpr::Expr(made.clone());
                    }
                }
            }
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
}

/// Whether a column is one an index keeps its table's whole row in.
fn keeps_whole_row(c: &Column, table: &str) -> bool {
    let ColumnType::Composed(r) = c.ty else { return false };
    c.is_keyed() && matches!(r.def(), crate::composed::Composed::Record { name, .. } if name == table)
}

/// The column an index's key names as a field of its table's whole row, `((t).a)`.
fn whole_field(e: &Expr, table: &str, own: &[Column]) -> Option<String> {
    match e {
        Expr::Nested(x) => whole_field(x, table, own),
        Expr::CompoundFieldAccess { root, access_chain } if whole_row(root, table, own) => {
            match access_chain.as_slice() {
                [sqlparser::ast::AccessExpr::Dot(Expr::Identifier(f))] => {
                    Some(ident(f)).filter(|f| own.iter().any(|c| c.name == *f))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Whether an index's key is an expression rather than a column named, alone, in parentheses or
/// under a COLLATE.
fn an_expression(e: &Expr) -> bool {
    match e {
        Expr::Nested(x) => an_expression(x),
        Expr::Identifier(_) | Expr::CompoundIdentifier(_) | Expr::Collate { .. } => false,
        _ => true,
    }
}

/// The name PostgreSQL gives an index's key in its name: a column's own, a function's, the type of
/// a cast, or "expr"; a name given twice takes a number.
pub(crate) fn key_names(keys: &[Expr]) -> Vec<String> {
    fn figure(e: &Expr) -> Option<String> {
        match e {
            Expr::Identifier(i) => Some(ident(i)),
            Expr::CompoundIdentifier(p) => p.last().map(ident),
            Expr::QualifiedWildcard(n, _) => n.0.last().and_then(|p| p.as_ident()).map(ident),
            Expr::Nested(x) | Expr::Collate { expr: x, .. } => figure(x),
            Expr::Function(f) => f.name.0.last().map(|p| match p {
                ObjectNamePart::Identifier(i) => ident(i),
                other => other.to_string(),
            }),
            Expr::Extract { .. } => Some("extract".into()),
            Expr::Cast {
                expr, data_type, ..
            } => figure(expr).or_else(|| {
                Some(
                    format_type(data_type)
                        .split(['(', ' '])
                        .next()
                        .unwrap_or("expr")
                        .to_string(),
                )
            }),
            _ => None,
        }
    }
    let mut out: Vec<String> = Vec::new();
    for k in keys {
        let orig = figure(k).unwrap_or_else(|| "expr".into());
        let mut name = orig.clone();
        let mut i = 1;
        while out.contains(&name) {
            let suffix = i.to_string();
            name = format!("{}{suffix}", clip(&orig, NAMEDATALEN - 1 - suffix.len()));
            i += 1;
        }
        out.push(name);
    }
    out
}

fn schema_of(name: &str) -> &str {
    name.rsplit_once('.').map_or("", |(s, _)| s)
}

/// The name of the table standing in for one of `schema`, a table of no schema written bare.
fn stand_in_of(schema: &str) -> String {
    match schema.is_empty() {
        true => STAND_IN.to_string(),
        false => format!("{schema}.{STAND_IN}"),
    }
}

fn bare(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

thread_local! {
    /// The schemas of the snails opened beside the one a statement runs on, in a round across
    /// several; none for a snail read alone.
    static BESIDE: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The schemas of the snails beside the one a statement runs on, held while it runs; the ones
/// before put back after.
pub(crate) struct Beside(Vec<String>);

/// Holds `schemas` as those of the snails beside the one what runs until the guard goes reads.
pub(crate) fn beside(schemas: Vec<String>) -> Beside {
    Beside(BESIDE.with(|b| b.replace(schemas)))
}

impl Drop for Beside {
    fn drop(&mut self) {
        BESIDE.with(|b| *b.borrow_mut() = std::mem::take(&mut self.0));
    }
}

thread_local! {
    /// Whether the session stating a DDL has check_function_bodies on.
    static BODIES_CHECKED: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// The session's check_function_bodies, held for the DDL read until the guard goes; the one
/// before put back after.
pub(crate) struct BodiesChecked(bool);

/// Holds `on` as the session's check_function_bodies until the guard goes.
pub(crate) fn bodies_checked(on: bool) -> BodiesChecked {
    BodiesChecked(BODIES_CHECKED.with(|c| c.replace(on)))
}

impl Drop for BodiesChecked {
    fn drop(&mut self) {
        BODIES_CHECKED.with(|c| c.set(self.0));
    }
}

thread_local! {
    /// The custom settings a session's ALTER of a routine met, in order, once it found the routine;
    /// none where no session collects them.
    static ALTERED: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

/// The custom settings a session's ALTER of a routine meets, collected while the guard stands; the
/// collection before put back after.
pub(crate) struct RoutineAlters(Option<Vec<String>>);

/// Collects the custom settings an ALTER of a routine the session states meets until the guard goes.
pub(crate) fn routine_alters() -> RoutineAlters {
    RoutineAlters(ALTERED.with(|a| a.replace(Some(Vec::new()))))
}

impl RoutineAlters {
    /// Those met, each spelled as first met; the guard gone.
    pub(crate) fn met(self) -> std::collections::BTreeMap<String, String> {
        let mut met = std::collections::BTreeMap::new();
        for name in ALTERED.with(|a| a.borrow().clone()).unwrap_or_default() {
            crate::read::settings::meets(&mut met, &name);
        }
        met
    }
}

impl Drop for RoutineAlters {
    fn drop(&mut self) {
        ALTERED.with(|a| *a.borrow_mut() = self.0.take());
    }
}

/// Whether a snail opened beside the one a statement runs on is of `schema`.
pub(crate) fn is_beside(schema: &str) -> bool {
    BESIDE.with(|b| b.borrow().iter().any(|s| s == schema))
}

thread_local! {
    /// The catalog of a round across several snails, its objects as the session numbers them, and
    /// the range of the snail a statement runs on: what a DROP there reaches in the others.
    static ROUND: std::cell::RefCell<Option<(std::rc::Rc<Catalog>, u32)>> =
        const { std::cell::RefCell::new(None) };
}

/// The round's catalog across several snails, held while a statement on one of them runs; the one
/// before put back after.
pub(crate) struct Round(Option<(std::rc::Rc<Catalog>, u32)>);

/// Holds `catalog`, the round's across its snails, and `range`, the snail's a statement runs on,
/// until the guard goes.
pub(crate) fn round(catalog: Catalog, range: u32) -> Round {
    Round(ROUND.with(|r| r.replace(Some((std::rc::Rc::new(catalog), range)))))
}

impl Drop for Round {
    fn drop(&mut self) {
        ROUND.with(|r| *r.borrow_mut() = self.0.take());
    }
}

/// A DROP of the objects `named`, as the file keeps their OIDs, walked over the round's catalog
/// where one is held: refused as PostgreSQL refuses it where another snail's object depends on
/// one without CASCADE, its words naming each; refused by name where CASCADE would take one,
/// since a statement writes its own snail alone. What it takes, as the file keeps their OIDs; none
/// where no round is held.
fn dropped_across(
    named: &[crate::deparse::depend::Addr],
    cascade: bool,
) -> Result<Option<crate::cascade::Dropped>> {
    let Some((catalog, range)) = ROUND.with(|r| r.borrow().clone()) else {
        return Ok(None);
    };
    let shown: Vec<crate::deparse::depend::Addr> = named
        .iter()
        .map(|a| crate::deparse::depend::Addr {
            oid: crate::oids::shown(a.oid, range),
            ..*a
        })
        .collect();
    let _own = crate::read::own::holding(&catalog);
    let dropped = crate::cascade::dropped_on(&catalog, &shown, cascade, Some(range))?;
    let elsewhere = |t: &&crate::cascade::Taken| {
        t.addr.oid >= crate::oids::FIRST && crate::oids::range_of(t.addr.oid, &[range]).is_none()
    };
    let reached = (dropped.taken.iter().filter(elsewhere).find(|t| t.reported()))
        .or_else(|| dropped.taken.iter().find(elsewhere));
    match reached {
        None => Ok(Some(dropped.kept_in(range))),
        Some(t) => Err(Error::new(format!(
            "DROP … CASCADE is refused: it would drop {}, of another snail, and a statement writes \
             its own snail alone",
            crate::cascade::described(&catalog, t.addr)
        ))),
    }
}

/// The schema and name of the function each call `analyze` resolves chose, by the call's place
/// (`pinned::placed`) and its name, read over `catalog`: of a place read twice choosing apart,
/// none; none at all where the analysis does not read the whole of what it is given.
pub(crate) fn chosen_over(
    catalog: &Catalog,
    analyze: impl FnOnce(&crate::deparse::cat::Cat) -> Result<()>,
) -> Vec<(u64, String, (String, String))> {
    let _named = crate::oids::named(catalog.oids.clone());
    let cat = crate::deparse::cat::Cat::of(catalog);
    let (read, calls) = crate::deparse::analyze::calls_kept(|| analyze(&cat));
    if read.is_err() {
        return Vec::new();
    }
    let mut out: Vec<(u64, String, Option<(String, String)>)> = Vec::new();
    for (place, name, oid) in calls {
        let chosen = cat
            .proc(oid)
            .map(|p| (cat.namespace(p.namespace), p.name.clone()));
        match out.iter_mut().find(|(p, n, _)| *p == place && *n == name) {
            Some((.., c)) if *c != chosen => *c = None,
            Some(_) => {}
            None => out.push((place, name, chosen)),
        }
    }
    out.into_iter()
        .filter_map(|(p, n, c)| Some((p, n, c?)))
        .collect()
}

/// The types a catalog's DDL declares, each by its key as it now stands: its enums, composites and
/// ranges, and each range's multirange. One whose type the snail does not hold is left out.
pub(crate) fn declared_types(catalog: &Catalog) -> Vec<(String, ColumnType)> {
    use crate::composed::{type_of, Composed};
    if catalog.types.is_empty() {
        return Vec::new();
    }
    let draft = Draft {
        release: catalog.release,
        types: catalog.types.clone(),
        domains: catalog.domains.clone(),
        collations: catalog.collations.clone(),
        ..Draft::default()
    };
    let mut out = Vec::new();
    for t in &catalog.types {
        let Ok(ty) = draft.declared_type(t, &t.name) else {
            continue;
        };
        out.push((t.name.clone(), ty));
        if let TypeKind::Range(r) = &t.kind {
            let name = r.multirange.clone();
            out.push((name.clone(), type_of(Composed::Multirange { name, range: ty })));
        }
    }
    out
}

/// `chosen_over` `catalog` for the body in SQL's own words of the function a CREATE FUNCTION makes,
/// each call's place counted from the statement's first call, as `pinned::statement_text` counts
/// it; none where the statement makes no such function, or its parameters or body are not read.
pub(crate) fn body_chosen(catalog: &Catalog, sql: &str) -> Vec<(u64, String, (String, String))> {
    let Ok(all) = statements(sql) else {
        return Vec::new();
    };
    let [tokens] = all.as_slice() else {
        return Vec::new();
    };
    let Ok((tokens, clauses)) = function_clauses(tokens) else {
        return Vec::new();
    };
    let Ok((tokens, body)) = sql_body(&tokens) else {
        return Vec::new();
    };
    let parsed = Parser::new(&crate::grammar::POSTGRES)
        .with_tokens(tokens)
        .parse_statement()
        .map(crate::read::image::balanced);
    let Ok(Statement::CreateFunction(made)) = parsed else {
        return Vec::new();
    };
    let draft = Draft {
        release: catalog.release,
        types: catalog.types.clone(),
        domains: catalog.domains.clone(),
        collations: catalog.collations.clone(),
        ..Draft::default()
    };
    let name = object_name(&made.name);
    let held = |dt: &DataType| draft.held(dt, &name);
    let relations = crate::read::own::relations_of(catalog);
    let Ok(f) = function(&made, body, &held, &relations, false, &clauses, false) else {
        return Vec::new();
    };
    // The calls its parameters' DEFAULTs make come first, but before a body inside BEGIN ATOMIC,
    // whose statement is placed alone (`atomic_parts`): each chosen by its arguments' types, as
    // the body's are.
    let mut before = 0;
    let mut defaults = Vec::new();
    for a in made.args.iter().flatten().filter(|_| f.form != BodyForm::Atomic) {
        if let Some(e) = &a.default_expr {
            each_expr(e, &mut |x| before += u64::from(matches!(x, Expr::Function(_))));
            defaults.push(crate::read::image::written(e));
        }
    }
    let mut chosen = Vec::new();
    if before > 0 {
        if let Ok(mut parsed) = crate::read::image::parse_sql(&format!("SELECT {}", defaults.join(", "))) {
            if let [Statement::Query(q)] = parsed.as_mut_slice() {
                crate::pinned::placed(q.as_mut());
                chosen = chosen_over(catalog, |cat| {
                    crate::deparse::query::analyze(cat, q, None, true).map(|_| ())
                });
            }
        }
    }
    if f.form == BodyForm::Quoted {
        return chosen;
    }
    chosen.extend(
        chosen_over(catalog, |cat| {
            crate::deparse::funcs::body_query(cat, &f).map(|_| ())
        })
        .into_iter()
        .map(|(p, n, c)| (p + before, n, c)),
    );
    chosen
}

/// A CREATE FUNCTION whose body is BEGIN ATOMIC, which sqlparser does not read: its words before
/// the body, and the body's statements; none for any other statement.
pub(crate) fn atomic_parts(sql: &str) -> Option<(String, Vec<String>)> {
    let all = statements(sql).ok()?;
    let [tokens] = all.as_slice() else {
        return None;
    };
    match sql_body(tokens).ok()? {
        (head, Some(SqlBody::Atomic(body))) => Some((written(&head).trim_end().to_string(), body)),
        _ => None,
    }
}

/// Whether a text names an object by a schema `named` takes: each word before a dot, folded as a
/// name is, with whether it was quoted.
fn names_schema(text: &str, named: impl Fn(&str, bool) -> bool) -> bool {
    let Ok(tokens) = crate::read::image::read_plain(text) else {
        return false;
    };
    tokens.windows(2).any(|w| match (&w[0], &w[1]) {
        (Token::Word(s), Token::Period) => match s.quote_style {
            Some(_) => named(&s.value, true),
            None => named(&s.value.to_lowercase(), false),
        },
        _ => false,
    })
}

/// Refused by name where `ty`, a type as written, is a type of a snail opened beside: a snail
/// reads its own rows alone, so none of its columns, domains or fields is another snail's type.
fn own_rows(what: &str, ty: &str) -> Result<()> {
    let n = ty.trim_end_matches("[]").trim();
    match n.rsplit_once('.') {
        Some((s, _)) if is_beside(s.trim_matches('"')) => Err(Error::new(format!(
            "{what} is refused: it is typed {n}, of the snail of schema \"{}\", and a snail reads \
             its own rows alone",
            s.trim_matches('"')
        ))),
        _ => Ok(()),
    }
}

/// Whether `default_text_search_config` set to `name` names a configuration none holds.
fn unfound_configuration(name: &str) -> bool {
    crate::tsearch::setting_of(name).is_err_and(|e| e.to_string().starts_with("invalid value"))
}

/// Why an object made beside other snails is not read where its snail is read alone.
fn elsewhere(e: &Error) -> String {
    format!(
        "it names what another snail holds, and is read only in a round holding that snail beside \
         its own: {e}"
    )
}

/// The refusal of an object made in a schema the snail is not.
fn second_schema(kind: &str, object: &str, own: &str, schema: &str) -> Error {
    Error::new(format!(
        "{kind} {object} is refused: a snail is one schema, and this one's is \"{own}\"; \
         \"{schema}\" is a snail of its own"
    ))
}

/// The refusal of a statement that makes, drops or alters a schema, by its first words: a schema
/// is a snail, made by `write` or the library's create, removed by removing its file, its name the
/// file's; none for any other statement.
pub(crate) fn schema_refused(kind: &str) -> Option<Error> {
    let why = match kind {
        "CREATE SCHEMA" => "made by `write` or the library's create, never by a statement",
        "DROP SCHEMA" => "removed by removing its file, never by a statement",
        "ALTER SCHEMA" => "its name the file's, never changed by a statement",
        _ => return None,
    };
    Some(Error::new(format!("{kind} is refused: a schema is a snail, {why}")))
}

/// PostgreSQL's refusal of a type of a name a type stands under.
fn type_taken(name: &str) -> Error {
    Error::new(format!("type \"{}\" already exists", bare(name)))
}

/// PostgreSQL's refusal of a relation whose row type would take the name a type stands under.
fn row_type_taken(name: &str) -> Error {
    Error::new(format!(
        "type \"{}\" already exists\nHINT:  A relation has an associated type of the same name, so \
         you must use a name that doesn't conflict with any existing type.",
        bare(name)
    ))
}

fn qualified(schema: &str, name: &str) -> String {
    if schema.is_empty() {
        name.to_string()
    } else {
        format!("{schema}.{name}")
    }
}

/// What a stored expression's calls read their arguments over where `pin` chooses a function by
/// their types: its relation's columns, each by its name, type and domain; a domain's VALUE; a
/// function's parameters, `$1` and on; and the schema and name each call of a question chose as
/// PostgreSQL's parse analysis read the whole question, by the call's text.
#[derive(Default)]
struct Over {
    columns: Vec<(String, ColumnType, Option<String>)>,
    value: Option<ColumnType>,
    params: Vec<ColumnType>,
    chosen: Vec<(u64, String, (String, String))>,
}

impl Over {
    /// A relation's columns.
    fn columns(columns: &[Column]) -> Over {
        Over {
            columns: columns
                .iter()
                .map(|c| (c.name.clone(), c.ty, c.domain.clone()))
                .collect(),
            ..Over::default()
        }
    }
}

/// The schema and name of the function a call of `called` finds by its arguments' types, each
/// argument read by PostgreSQL's parse analysis over what `over` gives; none where one is not read.
fn chosen_by_types(
    catalog: &Catalog,
    over: &Over,
    f: &sqlparser::ast::Function,
    called: &str,
) -> Option<(String, String)> {
    use crate::deparse::analyze::{Analyzer, Column, Node};
    use sqlparser::ast::{FunctionArg, FunctionArgExpr, FunctionArguments};
    let _named = crate::oids::named(catalog.oids.clone());
    let cat = crate::deparse::cat::Cat::of(catalog);
    let oid = |t: ColumnType, d: Option<&str>| crate::pgcatalog::type_oid_of(catalog, t, d);
    let a = Analyzer {
        cat: &cat,
        columns: over
            .columns
            .iter()
            .enumerate()
            .map(|(i, (name, t, d))| Column {
                name: name.clone(),
                attno: i as i16 + 1,
                ty: oid(*t, d.as_deref()),
                typmod: -1,
            })
            .collect(),
        value: over.value.map(|t| (oid(t, None), -1)),
        scope: None,
    };
    let _declared =
        crate::deparse::params::declared(over.params.iter().map(|t| oid(*t, None)).collect());
    let list = match &f.args {
        FunctionArguments::None => &Vec::new(),
        FunctionArguments::List(l) => &l.args,
        FunctionArguments::Subquery(_) => return None,
    };
    let (mut args, mut names) = (Vec::new(), Vec::new());
    for arg in list {
        let (name, x) = match arg {
            FunctionArg::Unnamed(FunctionArgExpr::Expr(x)) => (None, x),
            FunctionArg::Named {
                name,
                arg: FunctionArgExpr::Expr(x),
                ..
            } => (Some(crate::catalog::ident(name)), x),
            FunctionArg::ExprNamed {
                name: Expr::Identifier(name),
                arg: FunctionArgExpr::Expr(x),
                ..
            } => (Some(crate::catalog::ident(name)), x),
            _ => return None,
        };
        args.push(a.expr(x).ok()?);
        names.push(name);
    }
    let node = match names.iter().any(Option::is_some) {
        true => a.func_call_named(called, None, args, names, crate::read::image::marked_variadic(f)),
        false => a.func_call_as(called, None, args, crate::read::image::marked_variadic(f)),
    };
    let Ok(Node::Func { oid, .. }) = node else {
        return None;
    };
    let p = cat.proc(oid)?;
    Some((cat.namespace(p.namespace), p.name.clone()))
}

/// An index of a table, read as an order.
#[derive(Clone, Debug)]
struct Keyed {
    name: String,
    method: Method,
    predicate: Option<String>,
    /// The columns its predicate reads, which its strand carries.
    predicate_columns: Vec<usize>,
    exclusion: Option<crate::catalog::Exclusion>,
    levels: Vec<Level>,
    include: Vec<usize>,
    unique: bool,
    nulls_first: Vec<bool>,
    nulls_distinct: bool,
    desc: Vec<bool>,
    keys: Vec<String>,
    /// Each key's operator class's parameters, as written.
    params: Vec<Option<String>>,
    opclasses: Vec<String>,
    options: Vec<(String, String)>,
    constraint: Option<KeyConstraint>,
}

/// A table as the DDL has declared it so far.
#[derive(Clone, Debug)]
struct Declared {
    name: String,
    columns: Vec<Column>,
    primary: Option<Keyed>,
    uniques: Vec<Keyed>,
    checks: Vec<Check>,
    indexes: Vec<Keyed>,
    clustered: Option<String>,
    foreign_keys: Vec<ForeignKey>,
    crossing: Vec<crate::catalog::Crossing>,
    /// The places its columns were dropped from, with what pg_attribute keeps there.
    dropped: Vec<crate::catalog::Dropped>,
    /// The names its NOT NULL constraints were made with, by their columns' names.
    not_null_names: Vec<(String, String)>,
    /// What ALTER TABLE set of it that no row reads.
    settings: crate::catalog::Settings,
}

impl Declared {
    /// The columns its DDL declares: every one but those its indexes key expressions in and the
    /// number a table with no column of a B-tree is laid out along, which lie past them.
    fn own_columns(&self) -> &[Column] {
        let own = self.columns.iter().position(|c| c.is_keyed() || c.is_arrival()).unwrap_or(self.columns.len());
        &self.columns[..own]
    }

    fn keys(&self) -> impl Iterator<Item = &Keyed> {
        self.primary
            .iter()
            .chain(self.uniques.iter())
            .chain(self.indexes.iter())
    }

    fn keys_mut(&mut self) -> impl Iterator<Item = &mut Keyed> {
        self.primary.iter_mut().chain(self.uniques.iter_mut()).chain(self.indexes.iter_mut())
    }

    /// The name of the NOT NULL constraint of the column at place `c`: the one it was made with,
    /// or where none is kept, the one its table and column give it.
    fn not_null_name(&self, c: usize) -> String {
        let column = &self.columns[c].name;
        match self.not_null_names.iter().find(|(x, _)| x == column) {
            Some((_, name)) => name.clone(),
            None => format!("{}_{column}_not_null", bare(&self.name)),
        }
    }
}

/// The catalog as the DDL has declared it so far.
#[derive(Clone, Debug, Default)]
struct Draft {
    /// The search path the DDL's lines leave for its next statement, as written; none for the
    /// default.
    path: Option<String>,
    /// The table a table standing in for another is made for: its CHECKs and generated columns
    /// name that table.
    stood_for: Option<String>,
    /// Whether a routine's body is left unread as it is made, and its SET clauses unapplied: by
    /// the session's check_function_bodies, then as the DDL's lines set it.
    unchecked: bool,
    functions: Vec<Function>,
    views: Vec<View>,
    /// The materialized views, each over the table of `tables` its name keys.
    materialized: Vec<Materialized>,
    tables: Vec<Declared>,
    types: Vec<Type>,
    domains: Vec<Domain>,
    sequences: Vec<Sequence>,
    collations: Vec<Collation>,
    /// The CHECKs' and the foreign keys' names, each schema-qualified, which PostgreSQL chooses
    /// unique in a schema beside the keys' names.
    check_names: Vec<String>,
    /// Whether the statement now read is the file's own, which a build without the feature
    /// `collations` reads naming a library collation, refusing that collation only where used.
    kept: bool,
    /// Each index held as element strands, with the number of tables declared before it: its
    /// strands lie among the tables where its statement stands, so that no later statement moves a
    /// table. A DROP that takes a table out moves those after it down.
    strands_at: Vec<(usize, String, String)>,
    /// The schema CREATE SCHEMA made, the snail's or the session's TEMP one; or the one a file's
    /// kept statement names that no statement made.
    schema: Option<String>,
    /// The schema the snail is: the first a statement makes an object in, none before.
    own: Option<String>,
    /// The release whose operator classes are each type's defaults.
    release: u8,
    /// Each table's place in `tables`, by its name.
    table_at: HashMap<String, usize>,
    /// The relations of each name in each schema, counted: the tables, their keys, the sequences
    /// and the views, as `relation` finds them.
    relations: HashMap<(String, String), usize>,
    /// The primary and unique keys of each name in each schema, counted, as `constraint` finds
    /// them beside `check_names`.
    key_constraints: HashMap<(String, String), usize>,
    /// `check_names`, counted.
    check_named: HashMap<String, usize>,
    /// The OIDs the statements read so far have handed out.
    oids: crate::oids::Oids,
    /// The objects the statement now read renamed, each keeping its OID.
    renamed: Vec<(crate::oids::Object, crate::oids::Object)>,
    /// The tables under the one the statement now read names that it reached, each a partition or
    /// a child whose objects it made.
    reached: Vec<String>,
    /// The keys of the tables made or set UNLOGGED.
    unlogged: Vec<String>,
    /// The descriptions COMMENT ON gave, each object by its OID, so that one dropped takes its own
    /// and one made again under its name has none.
    described: Vec<Description>,
    /// The COMMENT ON statements a LIKE copies, read once the statement that made their objects has
    /// given them their OIDs.
    copied_comments: Vec<String>,
    /// The place of the statement now read among those taken.
    at: usize,
    /// The statements whose OIDs depart from the text's order, as the file's root records them.
    record: Vec<(u32, u32)>,
    /// The partitioned and inherited tables.
    hierarchy: crate::hierarchy::Hierarchy,
    /// The triggers, each partition's clones after the trigger they are cloned from.
    triggers: Vec<Trigger>,
    /// The rules.
    rules: Vec<crate::catalog::Rule>,
    /// The policies.
    policies: Vec<crate::catalog::Policy>,
    /// The statistics objects.
    statistics: Vec<crate::catalog::Statistics>,
    /// The foreign-data wrappers.
    wrappers: Vec<crate::catalog::Wrapper>,
    /// The foreign servers.
    servers: Vec<crate::catalog::Server>,
    /// The user mappings.
    mappings: Vec<crate::catalog::Mapping>,
    /// The publications.
    publications: Vec<crate::catalog::Publication>,
    /// The text search configurations.
    ts_configs: Vec<crate::catalog::TsConfig>,
    /// The operators.
    operators: Vec<crate::catalog::Operator>,
}

/// What a COMMENT ON names: its object's OID, the catalog that holds it, and its column by name and
/// number.
type Target = (u32, u32, Option<(String, i32)>);

/// A description COMMENT ON gave: the object by its OID and the catalog that holds it, a column by
/// its name, its number read where the description is.
#[derive(Clone, Debug)]
struct Description {
    objoid: u32,
    classoid: u32,
    column: Option<(String, i32)>,
    text: String,
}

/// How many of each kind of object a draft holds, before a statement is read.
#[derive(Clone, Copy)]
struct Lens {
    tables: usize,
    types: usize,
    domains: usize,
    sequences: usize,
    collations: usize,
    views: usize,
    functions: usize,
    triggers: usize,
    rules: usize,
    policies: usize,
    statistics: usize,
    wrappers: usize,
    servers: usize,
    mappings: usize,
    publications: usize,
    ts_configs: usize,
    operators: usize,
    schema: bool,
}

/// One more of a name.
fn count_in<K: std::hash::Hash + Eq>(names: &mut HashMap<K, usize>, name: K) {
    *names.entry(name).or_default() += 1;
}

/// One fewer of a name.
fn count_out<K: std::hash::Hash + Eq>(names: &mut HashMap<K, usize>, name: &K) {
    if let Some(n) = names.get_mut(name) {
        *n -= 1;
        if *n == 0 {
            names.remove(name);
        }
    }
}

/// A name in its schema, as `relation` and `constraint` compare it: one written with no schema is
/// public's, as `public.x` is.
fn in_schema(schema: &str, name: &str) -> (String, String) {
    let schema = if schema.is_empty() { "public" } else { schema };
    (schema.to_string(), name.to_string())
}

/// A key a CREATE TABLE writes, before its name is chosen.
struct KeySpec {
    name: Option<String>,
    primary: bool,
    columns: Vec<String>,
    include: Vec<String>,
    nulls_distinct: bool,
    deferrable: bool,
    /// Its last column WITHOUT OVERLAPS.
    without_overlaps: bool,
    /// Its index's storage parameters, as reloptions holds them.
    options: Vec<(String, String)>,
}

impl Draft {
    /// The tables and views made so far, as a function body's subqueries read them.
    fn relations_read(&self) -> crate::read::own::Relations {
        use crate::read::own::Readable;
        let tables = self.tables.iter().map(|t| {
            let columns = t.columns.iter().map(|c| c.name.clone()).collect();
            let types = t.columns.iter().map(|c| Some(c.ty)).collect();
            (crate::oids::full(&t.name), Readable { columns, types, table: true })
        });
        let views = self.views.iter().map(|v| {
            let columns = v.columns.clone();
            let types = vec![None; v.columns.len()];
            (crate::oids::full(&v.name), Readable { columns, types, table: false })
        });
        tables.chain(views).collect()
    }

    /// The table a name a statement writes finds, as the search path finds it.
    fn table(&self, name: &str) -> Option<&Declared> {
        let key = self.relation_key(name);
        let found = self.table_at.get(&key).map(|&i| &self.tables[i]);
        debug_assert_eq!(
            found.map(|t| &t.name),
            self.tables.iter().find(|t| t.name == key).map(|t| &t.name)
        );
        found
    }

    fn table_mut(&mut self, name: &str) -> Option<&mut Declared> {
        let i = *self.table_at.get(&self.relation_key(name))?;
        Some(&mut self.tables[i])
    }

    /// A CREATE's words with the name of the object it makes written as the catalog keys it: in the
    /// schema the search path makes it in where the statement names none, and by its own name
    /// alone where it names `public`; none where they need no change, or the statement makes none.
    /// An index lies in its table's schema, and a TEMP object is refused as before.
    fn made_in_path(&self, tokens: &[Token]) -> Result<Option<Vec<Token>>> {
        let (kind, _) = head(tokens);
        let w: Vec<&str> = kind.split(' ').collect();
        let made = w.first() == Some(&"CREATE")
            && !w.iter().any(|k| matches!(*k, "TEMP" | "TEMPORARY"))
            && matches!(
                w.last().copied(),
                Some(
                    "TABLE" | "TYPE" | "DOMAIN" | "SEQUENCE" | "VIEW" | "FUNCTION" | "PROCEDURE"
                        | "COLLATION" | "AGGREGATE"
                )
            );
        if !made {
            return Ok(None);
        }
        let mut c = Cursor::new(tokens);
        // UNLOGGED and RECURSIVE stand among the words, though `head` reads past them.
        let marks = tokens
            .iter()
            .filter(|t| !matches!(t, Token::Whitespace(_)))
            .take(w.len() + 1)
            .filter(|t| Cursor::word_is(Some(*t), "UNLOGGED") || Cursor::word_is(Some(*t), "RECURSIVE"))
            .count();
        c.i = w.len() + marks;
        c.kws(&["IF", "NOT", "EXISTS"]);
        // The words' places among the tokens, white space between them.
        let places: Vec<usize> = (0..tokens.len())
            .filter(|&i| !matches!(tokens[i], Token::Whitespace(_)))
            .collect();
        let Some(&at) = places.get(c.i) else {
            return Ok(None);
        };
        let next = |k: usize| places.get(c.i + k).and_then(|&i| tokens.get(i));
        let Some(Token::Word(first)) = next(0) else {
            return Ok(None);
        };
        let qualified = matches!(next(1), Some(Token::Period));
        let mut out = tokens.to_vec();
        if qualified {
            let own = matches!(next(2), Some(Token::Word(_)))
                && !matches!(next(3), Some(Token::Period));
            let public = match first.quote_style {
                Some(_) => first.value == "public",
                None => first.value.eq_ignore_ascii_case("public"),
            };
            if !own || !public || !self.schema_stands("public") {
                return Ok(None);
            }
            out.drain(at..places[c.i + 2]);
            return Ok(Some(out));
        }
        let what = format!("{kind} {}", first.value);
        let schema = crate::path::creation(&what, |s| self.schema_stands(s))?;
        if schema == "public" {
            return Ok(None);
        }
        out.splice(at..at, [Token::make_word(&schema, Some('"')), Token::Period]);
        Ok(Some(out))
    }

    /// A view whose question names each relation, function, type, collation and sequence of the
    /// DDL's by the schema the search path finds it in, as PostgreSQL fixes a view's objects as it
    /// is made: a WITH query's name left as written.
    fn pinned(&self, v: &sqlparser::ast::CreateView) -> sqlparser::ast::CreateView {
        let mut v = v.clone();
        v.query = Box::new(self.pinned_query(&v.query));
        v
    }

    /// A view's question pinned as `pinned` pins it.
    fn pinned_query(&self, q: &sqlparser::ast::Query) -> sqlparser::ast::Query {
        let mut q = q.clone();
        if !self.operators.is_empty() {
            let catalog = Catalog {
                release: self.release,
                ..self.so_far()
            };
            operators::pinned(&catalog, &mut q);
        }
        crate::pinned::placed(&mut q);
        let over = Over {
            chosen: self.chosen_in(|cat| {
                crate::deparse::query::analyze(cat, &q, None, true).map(|_| ())
            }),
            ..self.over_from(&q)
        };
        self.pinning_over(&over, |names| crate::pinned::query(names, &mut q));
        q
    }

    /// `chosen_over` the catalog so far; in a round across several snails, over the round's, which
    /// holds every snail's functions.
    fn chosen_in(
        &self,
        analyze: impl FnOnce(&crate::deparse::cat::Cat) -> Result<()>,
    ) -> Vec<(u64, String, (String, String))> {
        if let Some((round, _)) = ROUND.with(|r| r.borrow().clone()) {
            return chosen_over(&round, analyze);
        }
        let catalog = Catalog {
            release: self.release,
            ..self.so_far()
        };
        chosen_over(&catalog, analyze)
    }

    /// What a question's calls read their arguments over: the columns of each table its FROM
    /// names, each by its name.
    fn over_from(&self, q: &sqlparser::ast::Query) -> Over {
        use sqlparser::ast::{SetExpr, TableFactor};
        let SetExpr::Select(s) = q.body.as_ref() else {
            return Over::default();
        };
        let mut columns = Vec::new();
        for f in &s.from {
            for r in std::iter::once(&f.relation).chain(f.joins.iter().map(|j| &j.relation)) {
                if let TableFactor::Table { name, .. } = r {
                    if let Some(t) = self.table(&object_name(name)) {
                        columns.extend(Over::columns(&t.columns).columns);
                    }
                }
            }
        }
        Over {
            columns,
            ..Over::default()
        }
    }

    /// `pin` given what the DDL's names find now, under the search path held: the DDL's functions,
    /// types, relations and collations by their keys, pg_catalog's beside them.
    fn pinning<R>(&self, pin: impl FnOnce(&crate::pinned::Names) -> R) -> R {
        self.pinning_over(&Over::default(), pin)
    }

    /// `pinning`, a call of a name several functions share read over what `over` gives.
    fn pinning_over<R>(&self, over: &Over, pin: impl FnOnce(&crate::pinned::Names) -> R) -> R {
        use crate::pinned::{Kind, Names};
        let last = |k: &str| crate::path::parts(k).1.to_string();
        let stands = |s: &str| self.schema_stands(s);
        let function = |k: &str| self.functions.iter().any(|f| f.name == k);
        let release_function = |n: &str| crate::read::own::built_in_name(n);
        let type_keys = || {
            self.types
                .iter()
                .flat_map(|t| {
                    let multi = match &t.kind {
                        TypeKind::Range(r) => Some(r.multirange.as_str()),
                        _ => None,
                    };
                    std::iter::once(t.name.as_str()).chain(multi)
                })
                .chain(self.domains.iter().map(|d| d.name.as_str()))
                .chain(self.tables.iter().map(|t| t.name.as_str()))
                .chain(self.views.iter().map(|v| v.name.as_str()))
        };
        let ty = |k: &str| type_keys().any(|t| t == k);
        let release_type = |n: &str| crate::regs::release_type(n, self.release);
        let relation = |k: &str| {
            self.relation(schema_of(k), bare(k)) || self.views.iter().any(|v| v.name == k)
        };
        let release_relation = |n: &str| crate::pgcatalog::table_named(n).is_some();
        let collation = |k: &str| self.collations.iter().any(|c| c.name == k);
        let none = |_: &str| false;
        let made: std::cell::OnceCell<Catalog> = std::cell::OnceCell::new();
        let call = |f: &sqlparser::ast::Function| {
            let called = crate::catalog::object_name(&f.name);
            let place = crate::pinned::place_of(f);
            let at = |(p, n, _): &&(u64, String, (String, String))| Some(*p) == place && *n == called;
            // In a round across several snails, the round chose among every snail's functions.
            let across = ROUND.with(|r| r.borrow().is_some());
            if let Some((.., chosen)) = over.chosen.iter().find(at).filter(|_| across) {
                return Some(chosen.clone());
            }
            let of_name = self.functions.iter().filter(|g| last(&g.name) == called).count();
            let shared = !called.contains('.')
                && of_name > 0
                && (of_name > 1 || release_function(&called));
            if !shared {
                return None;
            }
            if let Some((.., chosen)) = over.chosen.iter().find(at) {
                return Some(chosen.clone());
            }
            let catalog = made.get_or_init(|| Catalog {
                release: self.release,
                ..self.so_far()
            });
            chosen_by_types(catalog, over, f, &called)
        };
        pin(&Names {
            stands: &stands,
            functions: Kind {
                own: &function,
                release: &release_function,
            },
            types: Kind {
                own: &ty,
                release: &release_type,
            },
            relations: Kind {
                own: &relation,
                release: &release_relation,
            },
            collations: Kind {
                own: &collation,
                release: &none,
            },
            call: &call,
            release_written: true,
        })
    }

    /// A body in SQL's own words with its expression's and its statement's names fixed by the
    /// schemas the search path finds them in, as CREATE FUNCTION fixes them; one written as a
    /// string left as written.
    fn pin_body(&self, f: &mut Function) {
        if f.form == BodyForm::Quoted {
            return;
        }
        let over = Over {
            columns: f
                .arg_names
                .iter()
                .zip(&f.args)
                .filter_map(|(n, t)| n.clone().map(|n| (n, *t, None)))
                .collect(),
            params: f.args.clone(),
            chosen: self.chosen_in(|cat| crate::deparse::funcs::body_query(cat, f).map(|_| ())),
            ..Over::default()
        };
        self.pin_over(&mut f.body, &over);
        f.statement = match (f.form, returned(&f.statement)) {
            (BodyForm::Return, _) => self.pin_text_over(&f.statement, &over),
            (_, Some(e)) => format!("RETURN {}", self.pin_text_over(e, &over)),
            _ => self.pinning_over(&over, |n| crate::pinned::statement_text(n, &f.statement)),
        };
        f.before = f
            .before
            .iter()
            .map(|s| self.pinning_over(&over, |n| crate::pinned::statement_text(n, s)))
            .collect();
    }

    /// A stored expression with its names fixed by the schemas the search path finds them in.
    fn pin(&self, e: &mut Expr) {
        self.pinning(|names| crate::pinned::expr(names, e));
    }

    /// `pin`, its calls' arguments read over what `over` gives.
    fn pin_over(&self, e: &mut Expr, over: &Over) {
        self.pinning_over(over, |names| crate::pinned::expr(names, e));
    }

    /// A stored expression kept as text, its names fixed as `pin` fixes them, its calls' arguments
    /// read over what `over` gives.
    fn pin_text_over(&self, text: &str, over: &Over) -> String {
        self.pinning_over(over, |names| crate::pinned::expr_text(names, text))
    }

    /// The key of the collation a name a statement writes finds along the search path among the
    /// DDL's; the name as written where it finds none; pg_catalog's by its schema where it finds
    /// pg_catalog's first and the DDL holds one of its name.
    fn collation_key(&self, written: &str) -> String {
        match crate::path::found(
            written,
            |s| self.schema_stands(s),
            |k| self.collations.iter().any(|c| c.name == k),
            crate::catalog::released_collation,
        ) {
            Some(crate::path::Found::Own(k)) => k,
            Some(crate::path::Found::Release(n)) if self.collations.iter().any(|c| bare(&c.name) == n) => {
                format!("pg_catalog.{n}")
            }
            _ => written.to_string(),
        }
    }

    /// The schema of the relation a name with no schema finds along the search path, after
    /// pg_catalog: the first that holds a relation of that name; `public` where none does.
    fn relation_schema(&self, own: &str) -> String {
        crate::path::searched(|s| self.schema_stands(s))
            .into_iter()
            .filter(|s| s != "pg_catalog")
            .find(|s| self.relation_kind(s, own).is_some())
            .unwrap_or_else(|| "public".to_string())
    }

    /// The key of the relation a name a statement writes finds along the search path: a table, an
    /// index, a sequence or a view of the DDL's; the name as written where it finds none.
    fn relation_key(&self, written: &str) -> String {
        crate::path::found(
            written,
            |s| self.schema_stands(s),
            |k| self.relation(schema_of(k), bare(k)) || self.views.iter().any(|v| v.name == k),
            |n| crate::pgcatalog::table_named(n).is_some(),
        )
        .and_then(crate::path::Found::own)
        .unwrap_or_else(|| written.to_string())
    }

    /// The key of the type a name a statement writes finds along the search path: a type, a
    /// multirange, a domain, or a table's or a view's row type of the DDL's; the name as written
    /// where it finds none, or finds one of pg_catalog's.
    fn type_key(&self, written: &str) -> String {
        crate::path::found(
            written,
            |s| self.schema_stands(s),
            |k| {
                self.types.iter().any(|t| {
                    t.name == k || matches!(&t.kind, TypeKind::Range(r) if r.multirange == k)
                }) || self.domains.iter().any(|d| d.name == k)
                    || self.table_at.contains_key(k)
                    || self.views.iter().any(|v| v.name == k)
            },
            |n| crate::regs::release_type(n, self.release),
        )
        .and_then(crate::path::Found::own)
        .unwrap_or_else(|| written.to_string())
    }

    /// A table declared, its name and its keys' names counted.
    fn push_table(&mut self, table: Declared) {
        self.table_at
            .entry(table.name.clone())
            .or_insert(self.tables.len());
        let schema = schema_of(&table.name);
        count_in(&mut self.relations, in_schema(schema, bare(&table.name)));
        for k in table.keys() {
            count_in(&mut self.relations, in_schema(schema, &k.name));
        }
        for k in table.primary.iter().chain(table.uniques.iter()) {
            count_in(&mut self.key_constraints, in_schema(schema, &k.name));
        }
        self.tables.push(table);
    }

    /// The tables, sequences and constraints' names past the counts given taken back, as a
    /// statement refused leaves them.
    fn take_back(&mut self, tables: usize, sequences: usize, check_names: usize) {
        for t in self.tables.drain(tables..) {
            let schema = schema_of(&t.name);
            count_out(&mut self.relations, &in_schema(schema, bare(&t.name)));
            for k in t.keys() {
                count_out(&mut self.relations, &in_schema(schema, &k.name));
            }
            for k in t.primary.iter().chain(t.uniques.iter()) {
                count_out(&mut self.key_constraints, &in_schema(schema, &k.name));
            }
        }
        self.table_at.retain(|_, &mut i| i < tables);
        for s in self.sequences.drain(sequences..) {
            count_out(
                &mut self.relations,
                &in_schema(schema_of(&s.name), bare(&s.name)),
            );
        }
        for q in self.check_names.drain(check_names..) {
            count_out(&mut self.check_named, &q);
        }
    }

    /// A sequence declared, its name counted.
    fn push_sequence(&mut self, sequence: Sequence) {
        count_in(
            &mut self.relations,
            in_schema(schema_of(&sequence.name), bare(&sequence.name)),
        );
        self.sequences.push(sequence);
    }

    /// A CHECK's or a foreign key's name, schema-qualified, taken and counted.
    fn push_check_name(&mut self, q: String) {
        count_in(&mut self.check_named, q.clone());
        self.check_names.push(q);
    }

    /// Whether a relation of that name lies in the schema: a table, an index or a sequence.
    fn relation(&self, schema: &str, name: &str) -> bool {
        let found = self.relations.contains_key(&in_schema(schema, name));
        debug_assert_eq!(found, self.relation_walked(schema, name), "{schema}.{name}");
        found
    }

    /// `relation`, every table, sequence and view walked.
    fn relation_walked(&self, schema: &str, name: &str) -> bool {
        let schema = in_schema(schema, "").0;
        let of = |n: &str| in_schema(schema_of(n), "").0;
        self.tables.iter().any(|t| {
            (of(&t.name) == schema && bare(&t.name) == name)
                || (of(&t.name) == schema && t.keys().any(|k| k.name == name))
        }) || self
            .sequences
            .iter()
            .any(|s| of(&s.name) == schema && bare(&s.name) == name)
            || self
                .views
                .iter()
                .any(|v| of(&v.name) == schema && bare(&v.name) == name)
    }

    /// Whether a constraint of that name lies in the schema: a key's or a CHECK's.
    fn constraint(&self, schema: &str, name: &str) -> bool {
        let found = self.check_named.contains_key(&qualified(schema, name))
            || self.key_constraints.contains_key(&in_schema(schema, name));
        debug_assert_eq!(found, self.constraint_walked(schema, name), "{schema}.{name}");
        found
    }

    /// `constraint`, every name and table walked.
    fn constraint_walked(&self, schema: &str, name: &str) -> bool {
        self.check_names.contains(&qualified(schema, name))
            || self.tables.iter().any(|t| {
                in_schema(schema_of(&t.name), "") == in_schema(schema, "")
                    && t.primary
                        .iter()
                        .chain(t.uniques.iter())
                        .any(|k| k.name == name)
            })
    }

    fn lens(&self) -> Lens {
        Lens {
            tables: self.tables.len(),
            types: self.types.len(),
            domains: self.domains.len(),
            sequences: self.sequences.len(),
            collations: self.collations.len(),
            views: self.views.len(),
            functions: self.functions.len(),
            triggers: self.triggers.len(),
            rules: self.rules.len(),
            policies: self.policies.len(),
            statistics: self.statistics.len(),
            wrappers: self.wrappers.len(),
            servers: self.servers.len(),
            mappings: self.mappings.len(),
            publications: self.publications.len(),
            ts_configs: self.ts_configs.len(),
            operators: self.operators.len(),
            schema: self.schema.is_some(),
        }
    }

    /// The objects a table makes, in the order it makes them: the relation, its row type and the
    /// type's array, each DEFAULT, each NOT NULL, each key and its index, each CHECK, each foreign
    /// key, then each index and the EXCLUDE it stands for; each after a constraint its triggers.
    fn table_objects(t: &Declared, out: &mut Vec<crate::oids::Object>) {
        use crate::oids::{trigger, Object as O};
        let name = crate::oids::full(&t.name);
        let schema = crate::oids::parts(&name).0.to_string();
        let deferrable = |k: &Keyed| {
            k.constraint.as_ref().is_some_and(|c| c.deferrable)
                || k.exclusion.as_ref().is_some_and(|x| x.deferrable)
        };
        out.push(O::Class(name.clone()));
        out.push(O::Type(name.clone()));
        out.push(O::Array(name.clone()));
        for c in t
            .columns
            .iter()
            .filter(|c| !c.is_keyed() && (c.default.is_some() || c.generated.is_some()))
        {
            out.push(O::Default(name.clone(), c.name.clone()));
        }
        for (c, _) in t.columns.iter().enumerate().filter(|(_, c)| c.not_null) {
            out.push(O::Constraint(name.clone(), t.not_null_name(c)));
        }
        for k in t.primary.iter().chain(&t.uniques) {
            out.push(O::Constraint(name.clone(), k.name.clone()));
            out.push(O::Class(format!("{schema}.{}", k.name)));
            if deferrable(k) {
                out.push(O::Trigger(name.clone(), k.name.clone(), trigger::RECHECK));
            }
        }
        for c in &t.checks {
            out.push(O::Constraint(name.clone(), c.name.clone()));
        }
        // A foreign key on another snail's table checks its rows as one on the file's.
        let crossing = t.crossing.iter().map(|x| (&x.name, true));
        for (f, enforced) in t.foreign_keys.iter().map(|f| (&f.name, f.enforced)).chain(crossing) {
            out.push(O::Constraint(name.clone(), f.clone()));
            if enforced {
                for place in [
                    trigger::ACTION_DELETE,
                    trigger::ACTION_UPDATE,
                    trigger::CHECK_INSERT,
                    trigger::CHECK_UPDATE,
                ] {
                    out.push(O::Trigger(name.clone(), f.clone(), place));
                }
            }
        }
        for k in &t.indexes {
            if k.exclusion.is_some() {
                out.push(O::Constraint(name.clone(), k.name.clone()));
            }
            out.push(O::Class(format!("{schema}.{}", k.name)));
            if k.exclusion.is_some() && deferrable(k) {
                out.push(O::Trigger(name.clone(), k.name.clone(), trigger::RECHECK));
            }
        }
    }

    /// The objects a type makes: the type and its array, an enum's labels, a composite's relation,
    /// a range's multirange and its array, the functions that construct each, and the range's cast
    /// to its multirange.
    fn type_objects(t: &Type, out: &mut Vec<crate::oids::Object>) {
        use crate::oids::Object as O;
        let name = crate::oids::full(&t.name);
        out.push(O::Type(name.clone()));
        out.push(O::Array(name.clone()));
        match &t.kind {
            TypeKind::Enum { labels } => {
                for l in labels {
                    out.push(O::Label(name.clone(), l.clone()));
                }
            }
            TypeKind::Composite { .. } => out.push(O::Class(name.clone())),
            TypeKind::Range(r) => {
                let m = crate::oids::full(&r.multirange);
                out.push(O::Type(m.clone()));
                out.push(O::Array(m.clone()));
                let sub = crate::regs::type_oid(&r.subtype, crate::regs::LATEST)
                    .map(|o| crate::regs::reg_text(crate::regs::RegKind::Type, o, crate::regs::LATEST))
                    .unwrap_or_else(|_| r.subtype.clone());
                out.push(O::Proc(name.clone(), format!("{sub},{sub}")));
                out.push(O::Proc(name.clone(), format!("{sub},{sub},text")));
                let shown = match crate::oids::parts(&name) {
                    ("public", n) => n.to_string(),
                    _ => name.clone(),
                };
                out.push(O::Proc(m.clone(), String::new()));
                out.push(O::Proc(m.clone(), shown.clone()));
                out.push(O::Proc(m, format!("{shown}[]")));
                out.push(O::Cast(name.clone()));
            }
        }
    }

    fn domain_objects(d: &Domain, out: &mut Vec<crate::oids::Object>) {
        use crate::oids::Object as O;
        let name = crate::oids::full(&d.name);
        out.push(O::Type(name.clone()));
        out.push(O::Array(name.clone()));
        if d.not_null {
            let own = crate::oids::parts(&name).1;
            let n = d
                .not_null_name
                .clone()
                .unwrap_or_else(|| format!("{own}_not_null"));
            out.push(O::Constraint(name.clone(), n));
        }
        for k in &d.checks {
            out.push(O::Constraint(name.clone(), k.name.clone()));
        }
    }

    fn view_objects(v: &View, out: &mut Vec<crate::oids::Object>) {
        use crate::oids::Object as O;
        let name = crate::oids::full(&v.name);
        out.push(O::Class(name.clone()));
        out.push(O::Type(name.clone()));
        out.push(O::Array(name.clone()));
        out.push(O::Rule(name));
    }

    fn function_object(f: &Function) -> crate::oids::Object {
        let args = f.arg_types_named();
        crate::oids::Object::Proc(crate::oids::full(&f.name), args.join(","))
    }

    /// Every object the draft holds that PostgreSQL gives an OID, each schema before its first.
    fn objects(&self) -> Vec<crate::oids::Object> {
        let all = Lens {
            tables: 0,
            types: 0,
            domains: 0,
            sequences: 0,
            collations: 0,
            views: 0,
            functions: 0,
            triggers: 0,
            rules: 0,
            policies: 0,
            statistics: 0,
            wrappers: 0,
            servers: 0,
            mappings: 0,
            publications: 0,
            ts_configs: 0,
            operators: 0,
            schema: false,
        };
        self.objects_since(all, &[])
    }

    /// The objects past `before` of each kind, and those of the tables, types and domains named, each
    /// schema before its first.
    fn objects_since(&self, before: Lens, touched: &[&str]) -> Vec<crate::oids::Object> {
        use crate::oids::Object as O;
        let mut out = Vec::new();
        if let Some(s) = self.schema.as_ref().filter(|_| !before.schema) {
            out.push(O::Namespace(s.clone()));
        }
        for c in &self.collations[before.collations.min(self.collations.len())..] {
            out.push(O::Collation(crate::oids::full(&c.name)));
        }
        let types = self.types.iter().enumerate().filter(|(i, t)| {
            *i >= before.types || touched.contains(&t.name.as_str())
        });
        for (_, t) in types {
            Self::type_objects(t, &mut out);
        }
        let domains = self.domains.iter().enumerate().filter(|(i, d)| {
            *i >= before.domains || touched.contains(&d.name.as_str())
        });
        for (_, d) in domains {
            Self::domain_objects(d, &mut out);
        }
        for s in &self.sequences[before.sequences.min(self.sequences.len())..] {
            out.push(O::Class(crate::oids::full(&s.name)));
        }
        for t in &self.tables[before.tables.min(self.tables.len())..] {
            Self::table_objects(t, &mut out);
            if self.materialized.iter().any(|m| m.view.name == t.name) {
                out.push(O::Rule(crate::oids::full(&t.name)));
            }
        }
        for name in touched {
            if let Some(t) = self.table(name) {
                Self::table_objects(t, &mut out);
            }
        }
        for v in &self.views[before.views.min(self.views.len())..] {
            Self::view_objects(v, &mut out);
        }
        for f in &self.functions[before.functions.min(self.functions.len())..] {
            out.push(Self::function_object(f));
        }
        for t in &self.triggers[before.triggers.min(self.triggers.len())..] {
            if let Some(c) = &t.constraint {
                out.push(O::Constraint(crate::oids::full(&t.table), c.name.clone()));
            }
            out.push(O::Trigger(
                crate::oids::full(&t.table),
                t.name.clone(),
                crate::oids::trigger::USER,
            ));
        }
        for r in &self.rules[before.rules.min(self.rules.len())..] {
            out.push(O::Rewrite(crate::oids::full(&r.table), r.name.clone()));
        }
        for p in &self.policies[before.policies.min(self.policies.len())..] {
            out.push(O::Policy(crate::oids::full(&p.table), p.name.clone()));
        }
        for s in &self.statistics[before.statistics.min(self.statistics.len())..] {
            out.push(O::StatisticExt(s.name.clone()));
        }
        for w in &self.wrappers[before.wrappers.min(self.wrappers.len())..] {
            out.push(O::Wrapper(w.name.clone()));
        }
        for s in &self.servers[before.servers.min(self.servers.len())..] {
            out.push(O::Server(s.name.clone()));
        }
        for m in &self.mappings[before.mappings.min(self.mappings.len())..] {
            out.push(O::Mapping(m.server.clone(), servers::role_name(m.user, self.release)));
        }
        for c in &self.ts_configs[before.ts_configs.min(self.ts_configs.len())..] {
            out.push(O::TsConfig(c.name.clone()));
        }
        for o in &self.operators[before.operators.min(self.operators.len())..] {
            out.push(O::Operator(o.name.clone(), o.args_key()));
        }
        let publications = self.publications.iter().enumerate().filter(|(i, p)| {
            *i >= before.publications || touched.contains(&p.name.as_str())
        });
        for (_, p) in publications {
            out.push(O::Publication(p.name.clone()));
            for t in &p.tables {
                out.push(O::PublicationRel(p.name.clone(), t.table.clone()));
            }
            for s in &p.schemas {
                out.push(O::PublicationNamespace(p.name.clone(), s.clone()));
            }
        }
        let mut seen: Vec<String> = Vec::new();
        let mut with_schemas = Vec::with_capacity(out.len());
        for o in out {
            if o.beside_schemas() {
                with_schemas.push(o);
                continue;
            }
            if let O::Namespace(n) = &o {
                if !seen.contains(n) {
                    seen.push(n.clone());
                    with_schemas.push(o);
                }
                continue;
            }
            let schema = crate::oids::parts(o.name()).0;
            if schema != "public" && schema != "pg_catalog" && !seen.iter().any(|s| s == schema) {
                seen.push(schema.to_string());
                with_schemas.push(O::Namespace(schema.to_string()));
            }
            with_schemas.push(o);
        }
        with_schemas
    }

    /// The OIDs a statement just read hands out: to each object it made or touched, from where the
    /// text goes on, or from the first the file's record gives the statement. A statement that drops
    /// or renames settles every object, those no longer standing giving their OIDs up.
    fn settle(&mut self, before: Lens, kind: &str, object: &str, tokens: &[Token]) {
        let recorded = self
            .record
            .binary_search_by_key(&(self.at as u32), |r| r.0)
            .ok()
            .map(|i| self.record[i].1);
        let begun = self.oids.begin(recorded);
        self.settled(before, kind, object, tokens);
        self.oids.end(self.at, begun, recorded.is_some());
    }

    fn settled(&mut self, before: Lens, kind: &str, object: &str, tokens: &[Token]) {
        self.name_not_nulls();
        let renamed = std::mem::take(&mut self.renamed);
        let reached = std::mem::take(&mut self.reached);
        let ws = words(tokens);
        let wide = !renamed.is_empty()
            || kind.starts_with("DROP")
            || (kind.starts_with("ALTER") && ws.iter().any(|w| w == "drop" || w == "rename"));
        if wide {
            let all = self.objects();
            self.oids.settle(&all, &renamed);
        } else {
            let on = if kind.contains("INDEX") {
                index_on(&written(tokens))
            } else {
                None
            };
            let mut touched: Vec<&str> = Vec::new();
            if kind.starts_with("ALTER") {
                touched.push(object);
            }
            if let Some(t) = on.as_deref() {
                touched.push(t);
            }
            touched.extend(reached.iter().map(String::as_str));
            let made = self.objects_since(before, &touched);
            self.oids.give(&made);
        }
        // The comments a LIKE copies, on the objects the statement made, now they have OIDs.
        for statement in std::mem::take(&mut self.copied_comments) {
            if let Some(tokens) = statements(&statement).ok().and_then(|s| s.into_iter().next()) {
                self.apply(&tokens).ok();
            }
        }
        self.publish_descriptions();
    }

    /// Each NOT NULL a statement made named as 18.6 names it, for its table and column, a number
    /// after the name where another constraint of the schema holds it, and kept from then on; the
    /// name of one whose column holds no NOT NULL now let go.
    fn name_not_nulls(&mut self) {
        for at in 0..self.tables.len() {
            let t = &self.tables[at];
            let holding: Vec<String> =
                t.columns.iter().filter(|c| c.not_null).map(|c| c.name.clone()).collect();
            let (schema, own) = (schema_of(&t.name).to_string(), bare(&t.name).to_string());
            let names = &mut self.tables[at].not_null_names;
            names.retain(|(c, _)| holding.contains(c));
            for column in holding {
                if self.tables[at].not_null_names.iter().any(|(x, _)| *x == column) {
                    continue;
                }
                let taken = |name: &str| {
                    self.constraint(&schema, name)
                        || self.tables.iter().any(|t| {
                            schema_of(&t.name) == schema
                                && t.not_null_names.iter().any(|(_, x)| x == name)
                        })
                };
                let name = choose(&own, Some(&column), "not_null", &taken);
                self.tables[at].not_null_names.push((column, name));
            }
        }
    }

    /// The object a COMMENT ON names: its OID, the catalog that holds it and its column, found as
    /// PostgreSQL's search path finds a name with no schema, refused in PostgreSQL's words where
    /// it names none or one of another kind; PostgreSQL's own objects refused by name.
    fn commented(&self, target: &Commented) -> Result<Target> {
        use crate::deparse::depend as d;
        use crate::oids::{full, parts, Object as O};
        fn own_refused<T>(what: &str) -> Result<T> {
            Err(Error::new(format!(
                "COMMENT ON {what} is refused: PostgreSQL's own objects are the release's, which \
                 a snail carries beside its file, not objects its DDL made"
            )))
        }
        let catalog_schema =
            |s: &str| matches!(s, "pg_catalog" | "information_schema" | "pg_toast");
        // A relation by its schema and its own name: its OID and kind.
        let relation = |word: &str, schema: Option<&str>, own: &str, shown: &str| -> Result<(u32, char)> {
            if let Some(s) = schema.filter(|s| catalog_schema(s)) {
                return own_refused(&format!("{word} {s}.{own}"));
            }
            if schema.is_none() && self.built_in_relation(own).is_some() {
                return own_refused(&format!("{word} {own}"));
            }
            let found = self.relation_schema(own);
            let s = schema.unwrap_or(&found);
            if schema.is_some() && !self.schema_stands(s) {
                return Err(Error::new(format!("schema \"{s}\" does not exist")));
            }
            let kind = self.relation_kind(s, own).ok_or_else(|| {
                Error::new(format!("relation \"{shown}\" does not exist"))
            })?;
            let oid = self.oids.of(&O::Class(format!("{s}.{own}"))).unwrap_or(0);
            Ok((oid, kind))
        };
        // A type of the file's by its name: PostgreSQL's own refused, one of no name refused.
        let type_oid = |name: &str| -> Result<u32> {
            let f = full(name);
            let (s, _) = parts(&f);
            if catalog_schema(s) || (!name.contains('.') && self.built_in_type(name)) {
                return own_refused(&format!("TYPE {name}"));
            }
            self.oids
                .of(&O::Type(full(name)))
                .ok_or_else(|| Error::new(format!("type \"{name}\" does not exist")))
        };
        let shown_type = |name: &str| match parts(&full(name)) {
            ("public", own) => own.to_string(),
            _ => full(name),
        };
        Ok(match target {
            Commented::Refused(why) => return Err(Error::new(why.clone())),
            Commented::Relation { word, schema, own } => {
                let shown = match schema {
                    Some(s) => format!("{s}.{own}"),
                    None => own.clone(),
                };
                let (oid, kind) = relation(word, schema.as_deref(), own, &shown)?;
                let (wanted, one) = match *word {
                    "TABLE" => ('r', "a table"),
                    "VIEW" => ('v', "a view"),
                    "INDEX" => ('i', "an index"),
                    _ => ('S', "a sequence"),
                };
                if kind != wanted {
                    return Err(Error::new(format!("\"{own}\" is not {one}")));
                }
                (oid, d::CLASS, None)
            }
            Commented::Column(names) => {
                let (schema, own, column) = match names.as_slice() {
                    [_] => return Err(Error::new("column name must be qualified")),
                    [r, c] => (None, r, c),
                    [s, r, c] => (Some(s.as_str()), r, c),
                    _ => {
                        return Err(Error::new(format!(
                            "cross-database references are not implemented: {}",
                            names.join(".")
                        )))
                    }
                };
                let shown = match schema {
                    Some(s) => format!("{s}.{own}"),
                    None => own.clone(),
                };
                let (oid, kind) = relation("COLUMN", schema, own, &shown)?;
                let found = self.relation_schema(own);
                let rel = format!("{}.{own}", schema.unwrap_or(&found));
                let number = match kind {
                    'v' => self.view_column_number(&rel, column)?,
                    _ => self.column_number(&rel, column),
                };
                let number = number.ok_or_else(|| {
                    Error::new(format!(
                        "column \"{column}\" of relation \"{shown}\" does not exist"
                    ))
                })?;
                (oid, d::CLASS, Some((column.clone(), number)))
            }
            Commented::Type { name, domain } => {
                let oid = type_oid(name)?;
                let is_domain = self.domains.iter().any(|x| full(&x.name) == full(name));
                if *domain && !is_domain {
                    return Err(Error::new(format!("\"{}\" is not a domain", shown_type(name))));
                }
                (oid, d::TYPE, None)
            }
            Commented::Function { name, args, aggregate } => {
                let f = full(name);
                let (s, own) = parts(&f);
                let bare = !name.contains('.');
                if catalog_schema(s) {
                    return own_refused(&format!("FUNCTION {name}"));
                }
                let oid = match args {
                    Some(args) => {
                        let mut texts = Vec::new();
                        for a in args {
                            let ty = crate::catalog::held_type(a).map_err(|e| {
                                Error::new(format!("COMMENT ON FUNCTION {name}: {e}"))
                            })?;
                            texts.push(ty.pg_name());
                        }
                        let joined = texts.join(",");
                        // pg_catalog's of that signature, which the search path finds first.
                        let built_in = crate::regs::reg_parse(
                            crate::regs::RegKind::Procedure,
                            &format!("pg_catalog.{own}({joined})"),
                            self.release,
                        );
                        if bare && built_in.is_ok() {
                            return own_refused(&format!("FUNCTION {name}({joined})"));
                        }
                        let shown = texts.join(", ");
                        let oid = self.oids.of(&O::Proc(full(name), joined.clone()));
                        if *aggregate {
                            let shown = if texts.is_empty() { "*" } else { shown.as_str() };
                            let kind = self
                                .functions
                                .iter()
                                .find(|g| {
                                    full(&g.name) == full(name)
                                        && g.arg_types_named().join(",")
                                            == joined
                                })
                                .map(|g| g.kind);
                            match kind {
                                None => {
                                    return Err(Error::coded(
                                        "42883",
                                        format!("aggregate {name}({shown}) does not exist"),
                                    ))
                                }
                                Some(k) if k != 'a' => {
                                    return Err(Error::coded(
                                        "42809",
                                        format!("function {name}({shown}) is not an aggregate"),
                                    ))
                                }
                                _ => {}
                            }
                        }
                        oid.ok_or_else(|| {
                            Error::new(format!("function {name}({shown}) does not exist"))
                        })?
                    }
                    None => {
                        let named: Vec<u32> = self
                            .oids
                            .each()
                            .filter(|(_, o)| matches!(o, O::Proc(n, _) if *n == full(name)))
                            .map(|(oid, _)| oid)
                            .collect();
                        let built_in = if bare { self.built_in_functions(own) } else { 0 };
                        match (named.as_slice(), built_in) {
                            ([oid], 0) => *oid,
                            ([], 0) => {
                                return Err(Error::new(format!(
                                    "could not find a function named \"{name}\""
                                )))
                            }
                            ([], 1) => return own_refused(&format!("FUNCTION {name}")),
                            _ => {
                                return Err(Error::new(format!(
                                    "function name \"{name}\" is not unique\nHINT:  Specify the \
                                     argument list to select the function unambiguously."
                                )))
                            }
                        }
                    }
                };
                (oid, d::PROC, None)
            }
            Commented::Constraint { name, on, domain: true } => {
                type_oid(on)?;
                if !self.domains.iter().any(|x| full(&x.name) == full(on)) {
                    return Err(Error::new(format!("\"{}\" is not a domain", shown_type(on))));
                }
                let k = self.oids.of(&O::Constraint(full(on), name.clone())).ok_or_else(|| {
                    Error::new(format!(
                        "constraint \"{name}\" for domain {} does not exist",
                        shown_type(on)
                    ))
                })?;
                (k, d::CONSTRAINT, None)
            }
            Commented::Constraint { name, on, domain: false } => {
                let f = full(on);
                let (s, own) = parts(&f);
                let schema = on.contains('.').then_some(s);
                relation("CONSTRAINT ON", schema, own, on)?;
                // A table named alone is the one the search path finds.
                let found = self.relation_schema(own);
                let key = format!("{}.{own}", schema.unwrap_or(&found));
                let k = self
                    .oids
                    .of(&O::Constraint(key, name.clone()))
                    .ok_or_else(|| {
                        Error::new(format!(
                            "constraint \"{name}\" for table \"{own}\" does not exist"
                        ))
                    })?;
                (k, d::CONSTRAINT, None)
            }
            Commented::OnRelation { word, name, on } => {
                let f = full(on);
                let (s, own) = parts(&f);
                let schema = on.contains('.').then_some(s);
                relation(word, schema, own, on)?;
                match *word {
                    "POLICY" => {
                        let made = O::Policy(full(&self.relation_key(on)), name.clone());
                        let policy = self.oids.of(&made).ok_or_else(|| {
                            Error::coded(
                                "42704",
                                format!("policy \"{name}\" for table \"{own}\" does not exist"),
                            )
                        })?;
                        (policy, d::POLICY, None)
                    }
                    "RULE" => {
                        let made = O::Rewrite(full(&self.relation_key(on)), name.clone());
                        let rule = match name == "_RETURN" {
                            true => self.oids.of(&O::Rule(full(on))),
                            false => self.oids.of(&made),
                        }
                            .ok_or_else(|| {
                                Error::new(format!(
                                    "rule \"{name}\" for relation \"{own}\" does not exist"
                                ))
                            })?;
                        (rule, d::REWRITE, None)
                    }
                    _ if self.holds_trigger(&self.relation_key(on), name) => {
                        let key = full(&self.relation_key(on));
                        let made = O::Trigger(key, name.clone(), crate::oids::trigger::USER);
                        (self.oids.of(&made).unwrap_or(0), d::TRIGGER, None)
                    }
                    _ => {
                        // A trigger is named by its own OID, after its kind's prefix.
                        let digits = name.trim_start_matches(|c: char| !c.is_ascii_digit());
                        let found = digits.parse::<u32>().ok().filter(|oid| {
                            matches!(self.oids.object(*oid),
                                Some(O::Trigger(t, _, _)) if *t == full(on))
                        });
                        let oid = found.ok_or_else(|| {
                            Error::new(format!(
                                "trigger \"{name}\" for table \"{own}\" does not exist"
                            ))
                        })?;
                        (oid, d::TRIGGER, None)
                    }
                }
            }
            Commented::Schema(name) => {
                if catalog_schema(name) {
                    return own_refused(&format!("SCHEMA {name}"));
                }
                let oid = match self.oids.of(&O::Namespace(name.clone())) {
                    Some(oid) => oid,
                    None if name == "public" && !self.oids.public_dropped() => crate::oids::PUBLIC,
                    None => return Err(Error::new(format!("schema \"{name}\" does not exist"))),
                };
                (oid, d::NAMESPACE, None)
            }
            Commented::Statistics(name) => {
                let oid = self.oids.of(&O::StatisticExt(full(name))).ok_or_else(|| {
                    Error::coded(
                        "42704",
                        format!("statistics object \"{name}\" does not exist"),
                    )
                })?;
                (oid, d::STATISTIC_EXT, None)
            }
            Commented::TsConfig(name) => (self.config_oid(name)?, d::TS_CONFIG, None),
            Commented::Wrapper(name) => (self.wrapper_oid(name)?, d::FOREIGN_DATA_WRAPPER, None),
            Commented::Server(name) => (self.server_oid(name)?, d::FOREIGN_SERVER, None),
            Commented::Publication(name) => (self.publication_oid(name)?, d::PUBLICATION, None),
            Commented::Operator(named) => (self.commented_operator(named)?, d::OPERATOR, None),
            Commented::Collation(name) => {
                let f = full(name);
                let (s, _) = parts(&f);
                if catalog_schema(s)
                    || (!name.contains('.')
                        && crate::pgcatalog::is_built_in_collation(name, self.release))
                {
                    return own_refused(&format!("COLLATION {name}"));
                }
                let oid = self.oids.of(&O::Collation(full(name))).ok_or_else(|| {
                    Error::new(format!(
                        "collation \"{name}\" for encoding \"UTF8\" does not exist"
                    ))
                })?;
                (oid, d::COLLATION, None)
            }
        })
    }

    /// Whether a type's name with no schema names one of PostgreSQL's, which the search path finds
    /// first.
    fn built_in_type(&self, name: &str) -> bool {
        crate::regs::type_oid(name, self.release).is_ok_and(|oid| oid < crate::oids::FIRST)
    }

    /// How many of PostgreSQL's functions bear a name, which the search path finds first.
    fn built_in_functions(&self, name: &str) -> usize {
        self.built_in_function_oids(name).len()
    }

    /// The OIDs of PostgreSQL's functions that bear a name.
    fn built_in_function_oids(&self, name: &str) -> Vec<u32> {
        crate::pgcatalog::built_in("pg_proc", self.release)
            .iter()
            .filter(|r| {
                r.get("proname").cloned().flatten().as_deref() == Some(name)
                    && r.get("pronamespace").cloned().flatten().as_deref() == Some("11")
            })
            .filter_map(|r| r.get("oid").cloned().flatten()?.parse().ok())
            .collect()
    }

    /// The descriptions as pg_description holds them once a statement is read: those of objects
    /// no longer standing, or of columns gone, given up; each column's by its number now.
    fn publish_descriptions(&mut self) {
        use crate::oids::Object as O;
        let mut rows = Vec::new();
        let mut kept = Vec::new();
        for d in std::mem::take(&mut self.described) {
            let standing = match self.oids.object(d.objoid) {
                Some(_) => true,
                None => d.objoid == crate::oids::PUBLIC && !self.oids.public_dropped(),
            };
            let objsubid = match (&d.column, self.oids.object(d.objoid)) {
                (None, _) => Some(0),
                (Some((c, n)), Some(O::Class(rel))) => match self.tables.iter().any(|t| crate::oids::full(&t.name) == *rel) {
                    true => self.column_number(rel, c),
                    false => Some(*n),
                },
                _ => None,
            };
            let (true, Some(objsubid)) = (standing, objsubid) else {
                continue;
            };
            rows.push(crate::oids::Described {
                objoid: d.objoid,
                classoid: d.classoid,
                objsubid,
                text: d.text.clone(),
            });
            kept.push(d);
        }
        rows.sort_by_key(|r| (r.objoid, r.classoid, r.objsubid));
        self.described = kept;
        self.oids.describe(rows);
    }

    /// A view's column's number, from 1, its names those its question gives under its column list.
    fn view_column_number(&self, relation: &str, column: &str) -> Result<Option<i32>> {
        let Some(v) = self.views.iter().find(|v| crate::oids::full(&v.name) == relation) else {
            return Ok(None);
        };
        let text = only_read(&v.query).0;
        let bound = crate::grammar::bound(&text);
        let parsed = crate::read::image::parse_sql(bound.as_deref().unwrap_or(&text))?;
        let [Statement::Query(q)] = parsed.as_slice() else {
            return Ok(None);
        };
        let mut names = crate::read::view_columns(&self.so_far(), q)?;
        for (n, c) in names.iter_mut().zip(&v.columns) {
            *n = c.clone();
        }
        Ok(names.iter().position(|n| n == column).map(|i| i as i32 + 1))
    }

    /// A column's number in its relation, from 1, where the relation holds it: a table's, a
    /// composite's field or a sequence's.
    fn column_number(&self, relation: &str, column: &str) -> Option<i32> {
        use crate::oids::full;
        let at = |names: Vec<&str>| names.iter().position(|n| *n == column).map(|i| i as i32 + 1);
        if let Some(t) = self.tables.iter().find(|t| full(&t.name) == relation) {
            let place = t.columns.iter().position(|c| c.name == column)?;
            return Some(crate::catalog::number_past(&t.dropped, place).into());
        }
        if self.sequences.iter().any(|s| full(&s.name) == relation) {
            return at(vec!["last_value", "log_cnt", "is_called"]);
        }
        self.types.iter().find(|t| full(&t.name) == relation).and_then(|t| match &t.kind {
            TypeKind::Composite { fields } => at(fields.iter().map(|f| f.0.as_str()).collect()),
            _ => None,
        })
    }

    /// Whether a type of the name stands: a type the DDL declares, a range's multirange, a domain,
    /// or the row type of a table or a view.
    fn type_named(&self, name: &str) -> bool {
        self.types.iter().any(|t| {
            t.name == name || matches!(&t.kind, TypeKind::Range(r) if r.multirange == name)
        }) || self.domains.iter().any(|d| d.name == name)
            || self.table(name).is_some()
            || self.views.iter().any(|v| v.name == name)
    }

    /// Whether a composite type of the name stands, which PostgreSQL keeps as a relation too.
    fn composite_named(&self, name: &str) -> bool {
        self.types
            .iter()
            .any(|t| t.name == name && matches!(t.kind, TypeKind::Composite { .. }))
    }

    /// A type as the DDL names it, and the domain it names where it names one, whose base type it
    /// is held as: a type built in, an array of any type held, an enum, a composite or a range the
    /// DDL declares, a range's multirange, or a table's row type.
    fn held(&self, dt: &DataType, what: &str) -> Result<(ColumnType, Option<String>)> {
        use crate::composed::{type_of, Composed};
        let refused = |why: String| Error::new(format!("{what}: {why}"));
        if let DataType::Array(def) = dt {
            let inner = match def {
                sqlparser::ast::ArrayElemTypeDef::SquareBracket(t, _)
                | sqlparser::ast::ArrayElemTypeDef::AngleBracket(t)
                | sqlparser::ast::ArrayElemTypeDef::Parenthesis(t)
                | sqlparser::ast::ArrayElemTypeDef::Qualified(t, _) => t,
                sqlparser::ast::ArrayElemTypeDef::None => {
                    return Err(refused("an array names its element's type".into()))
                }
            };
            let (element, domain) = self.held(inner, what)?;
            // PostgreSQL holds an array of any number of dimensions as one type.
            if let ColumnType::Composed(r) = element {
                if domain.is_none() && matches!(r.def(), Composed::Array { .. }) {
                    return Ok((element, None));
                }
            }
            return Ok((type_of(Composed::Array { element, domain }), None));
        }
        if let DataType::Custom(name, args) = dt {
            if args.is_empty() {
                let n = object_name(name);
                own_rows(what, &n)?;
                // pg_catalog's where it is named so; else the type the search path finds first,
                // pg_catalog's where the path searches pg_catalog before the file's schema.
                let n = match n.strip_prefix("pg_catalog.") {
                    Some(b) => b.to_string(),
                    None => self.type_key(&n),
                };
                // As PostgreSQL searches pg_catalog first.
                if let Some(t) = crate::rowtypes::row_type(&n)
                    .map_err(|e| Error::new(format!("{what}: {e}")))?
                {
                    return Ok((t, None));
                }
                if let Some(t) = self.types.iter().find(|t| t.name == n) {
                    return Ok((self.declared_type(t, what)?, None));
                }
                if let Some(t) = self.types.iter().find(|t| match &t.kind {
                    TypeKind::Range(r) => r.multirange == n,
                    _ => false,
                }) {
                    let range = self.declared_type(t, what)?;
                    return Ok((type_of(Composed::Multirange { name: n, range }), None));
                }
                if let Some(t) = crate::composed::built_in(&n) {
                    return Ok((t, None));
                }
                if let Some(d) = self.domains.iter().find(|d| d.name == n) {
                    let (base, _) = self.held(&parse_type(&d.base)?, what)?;
                    return Ok((base, Some(d.name.clone())));
                }
                if let Some(t) = self.tables.iter().find(|t| t.name == n) {
                    return Ok((hierarchy::row_type(t), None));
                }
                if let Some(e) = n.strip_prefix('_') {
                    if let Ok(inner) = parse_type(e) {
                        if let Ok((element, domain)) = self.held(&inner, what) {
                            return Ok((type_of(Composed::Array { element, domain }), None));
                        }
                    }
                }
                // A type named in a schema of the file's that declares none of that name, as
                // PostgreSQL's lookup refuses it: the schema first.
                if let Some((schema, _)) = n.rsplit_once('.') {
                    if !self.kept && !self.schema_stands(schema) {
                        return Err(Error::new(format!("schema \"{schema}\" does not exist")));
                    }
                    return Err(Error::new(format!("type \"{n}\" does not exist")));
                }
            }
        }
        match held_type(dt) {
            // The name carries no length: a bit string of any, which no column holds.
            Ok(ColumnType::Bit(0)) => Err(refused(format!(
                "{dt}, a bit string of any length, is not held as a column's type"
            ))),
            held => held
                .map(|t| (t, None))
                .map_err(|e| Error::new(format!("{what}: {e}"))),
        }
    }

    /// A type the DDL declares, as the snail holds it.
    fn declared_type(&self, t: &Type, what: &str) -> Result<ColumnType> {
        use crate::composed::{type_of, Composed, Field};
        let refused = |why: String| Error::new(format!("{what}: {}, {why}", t.name));
        Ok(match &t.kind {
            TypeKind::Enum { labels } => type_of(Composed::Enum {
                name: t.name.clone(),
                labels: labels.clone(),
            }),
            TypeKind::Composite { fields } => {
                let fields = fields
                    .iter()
                    .map(|(name, ty, collation)| {
                        let casing = match collation {
                            Some(k) => match crate::catalog::collation_held(k, &self.collations) {
                                Some(c) => Some(c),
                                None => {
                                    return Err(refused(format!(
                                        "its field {name} names COLLATE {k}: text is compared by its bytes"
                                    )))
                                }
                            },
                            None => None,
                        };
                        let (ty, domain) = self.held(&parse_type(ty)?, what)?;
                        Ok(Field {
                            name: name.clone(),
                            ty,
                            domain,
                            collation: match casing {
                                Some(crate::catalog::Casing::Library(id)) => Some(id),
                                _ => None,
                            },
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                type_of(Composed::Record {
                    name: t.name.clone(),
                    fields,
                })
            }
            TypeKind::Range(r) => {
                if let Some(c) = &r.canonical {
                    return Err(refused(format!(
                        "a range whose CANONICAL is {c}, a function the snail does not run"
                    )));
                }
                if let Some(k) = &r.collation {
                    if crate::catalog::collation_held(k, &self.collations).is_none() {
                        return Err(refused(format!(
                            "a range under COLLATE {k}: text is compared by its bytes"
                        )));
                    }
                }
                let (subtype, domain) = self.held(&parse_type(&r.subtype)?, what)?;
                if domain.is_some() || subtype.is_nested() || subtype.is_bits() {
                    return Err(refused(format!(
                        "a range of {}, which is not held",
                        r.subtype
                    )));
                }
                if let Some(o) = &r.opclass {
                    if *o != subtype.default_opclass() {
                        return Err(refused(format!(
                            "a range on the operator class {o}, where only {}'s default is read",
                            r.subtype
                        )));
                    }
                }
                if !subtype.ordered() {
                    return Err(refused(format!(
                        "a range of {}, which has no B-tree",
                        r.subtype
                    )));
                }
                type_of(Composed::Range {
                    name: t.name.clone(),
                    subtype,
                    discrete: false,
                })
            }
        })
    }

    /// A sequence named as nextval's argument names it, `'s.seq'` or `'s.seq'::regclass`.
    fn nextval_of(&self, e: &Expr) -> Result<String> {
        let text = match e {
            Expr::Value(v) => match &v.value {
                Value::SingleQuotedString(s) => s.clone(),
                _ => return Err(Error::new(format!("nextval({e}) names no sequence"))),
            },
            Expr::Cast { expr, .. } | Expr::Nested(expr) => return self.nextval_of(expr),
            _ => return Err(Error::new(format!("nextval({e}) names no sequence"))),
        };
        let tokens = crate::read::image::read_plain(&text)?;
        let mut c = Cursor::new(&tokens);
        let name = c
            .name()
            .map_err(|_| Error::new(format!("nextval('{text}') names no sequence")))?;
        if !c.done() {
            return Err(Error::new(format!("nextval('{text}') names no sequence")));
        }
        let key = self.relation_key(&name);
        if !self.sequences.iter().any(|s| s.name == key) {
            return Err(Error::new(format!("relation \"{name}\" does not exist")));
        }
        Ok(key)
    }

    /// Refuses a DEFAULT the snail cannot fill a column of type `ty` with: one that reads a column,
    /// calls what it does not read, or hands out a value PostgreSQL would not assign to the column.
    fn check_default(&self, e: &Expr, ty: ColumnType, what: &str) -> Result<()> {
        // A sequence's value or the clock is a DEFAULT alone, or cast; never computed with.
        let mut top = e;
        while let Expr::Nested(x) | Expr::Cast { expr: x, .. } = top {
            top = x;
        }
        let mut within = false;
        each_expr(e, &mut |x| {
            within |= !std::ptr::eq(x, top) && crate::catalog::hands_out(x)
        });
        if within && !crate::catalog::hands_out(top)
            || (within && !matches!(top, Expr::Function(_)))
        {
            return Err(Error::new(format!(
                "{what}: a DEFAULT that computes with nextval or the clock is not read: give it alone"
            )));
        }
        let given = self.default_type(e, what)?;
        if let Some(g) = given {
            if !assignable(g, ty) {
                return Err(Error::new(format!(
                    "{what} is of type {} but default expression is of type {}",
                    ty.pg_name(),
                    g.pg_name()
                )));
            }
        }
        Ok(())
    }

    /// The type a DEFAULT hands out where a function decides it; none for an expression of
    /// literals, whose type its column decides.
    fn default_type(&self, e: &Expr, what: &str) -> Result<Option<ColumnType>> {
        Ok(match e {
            Expr::Value(_) => None,
            Expr::Nested(x) | Expr::UnaryOp { expr: x, .. } => self.default_type(x, what)?,
            Expr::Cast { expr, .. } => {
                self.default_type(expr, what)?;
                None
            }
            Expr::BinaryOp { left, right, .. } => {
                self.default_type(left, what)?;
                self.default_type(right, what)?;
                None
            }
            Expr::IsJson { expr, .. } => {
                self.default_type(expr, what)?;
                Some(ColumnType::Boolean)
            }
            Expr::Identifier(_) | Expr::CompoundIdentifier(_) => {
                return Err(Error::new(format!(
                    "{what}: cannot use column reference in DEFAULT expression"
                )))
            }
            Expr::Function(f) => {
                let name = object_name(&f.name).to_lowercase();
                let name = name.strip_prefix("pg_catalog.").unwrap_or(&name);
                let args: Vec<&Expr> = match &f.args {
                    FunctionArguments::List(l) => l
                        .args
                        .iter()
                        .map(|a| match a {
                            FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) => Ok(e),
                            other => Err(Error::new(format!(
                                "{what}: the argument {other} is not read"
                            ))),
                        })
                        .collect::<Result<_>>()?,
                    _ => Vec::new(),
                };
                match (name, args.as_slice()) {
                    ("nextval", [s]) => {
                        // A sequence that does not exist in PostgreSQL's words, as it says them.
                        self.nextval_of(s).map_err(|e| match e.sqlstate() {
                            Some(_) => e,
                            None => Error::new(format!("{what}: {e}")),
                        })?;
                        Some(ColumnType::Int8)
                    }
                    (
                        "now"
                        | "current_timestamp"
                        | "transaction_timestamp"
                        | "statement_timestamp"
                        | "clock_timestamp",
                        [],
                    ) => Some(ColumnType::Timestamptz),
                    ("gen_random_uuid" | "uuidv7" | "uuidv4", []) => Some(ColumnType::Uuid),
                    // Of a text and its form, NORMALIZE(…)'s a keyword.
                    ("normalize" | "is_normalized", [_] | [_, _]) => {
                        for (i, a) in args.iter().enumerate() {
                            if crate::normalize::keyword_at(f, i, a).is_none() {
                                self.default_type(a, what)?;
                            }
                        }
                        Some(match name {
                            "normalize" => ColumnType::Text(None),
                            _ => ColumnType::Boolean,
                        })
                    }
                    ("uuidv7", [_]) => {
                        return Err(Error::new(format!(
                            "{what}: {e} shifts its instant by an interval, which is not held"
                        )))
                    }
                    ("mod" | "abs", _) => {
                        for a in args {
                            self.default_type(a, what)?;
                        }
                        None
                    }
                    // Of any arguments, an ARRAY written VARIADIC among them.
                    ("concat" | "concat_ws", [_, ..]) => {
                        for a in args {
                            let parts = match crate::read::image::variadic_of(a) {
                                Some(Expr::Array(xs)) => xs.elem.iter().collect(),
                                Some(x) => vec![x],
                                None => vec![a],
                            };
                            for x in parts {
                                self.default_type(x, what)?;
                            }
                        }
                        Some(ColumnType::Text(None))
                    }
                    // A function the DDL declares, called as a statement calls it: by its key where
                    // the call names its schema.
                    _ if self.functions.iter().any(|g| {
                        g.name == crate::path::keyed(name)
                            || !name.contains('.')
                                && g.name.strip_prefix("public.").unwrap_or(&g.name) == name
                    }) =>
                    {
                        for a in &args {
                            self.default_type(a, what)?;
                        }
                        self.functions
                            .iter()
                            .find(|g| {
                                g.name == crate::path::keyed(name)
                                    || g.name.strip_prefix("public.").unwrap_or(&g.name) == name
                            })
                            .map(|g| g.returns)
                    }
                    _ => {
                        return Err(Error::new(format!(
                            "{what}: the DEFAULT calls {}, which the snail does not read",
                            f.name
                        )))
                    }
                }
            }
            Expr::Case {
                conditions,
                else_result,
                ..
            } => {
                for c in conditions {
                    self.default_type(&c.condition, what)?;
                    self.default_type(&c.result, what)?;
                }
                if let Some(x) = else_result {
                    self.default_type(x, what)?;
                }
                None
            }
            other => {
                return Err(Error::new(format!(
                    "{what}: the DEFAULT {other} is not read"
                )))
            }
        })
    }

    /// The sequence a name a statement writes finds, as the search path finds it.
    fn sequence_mut(&mut self, name: &str) -> Option<&mut Sequence> {
        let key = self.relation_key(name);
        self.sequences.iter_mut().find(|s| s.name == key)
    }

    /// An identity's sequence, its identity dropped: dropped with it once no column's identity
    /// holds it.
    fn identity_let_go(&mut self, sequence: &str) {
        let held = self.tables.iter().any(|t| {
            t.columns.iter().any(|c| c.identity.as_ref().is_some_and(|i| i.sequence == sequence))
        });
        if !held {
            count_out(&mut self.relations, &in_schema(schema_of(sequence), bare(sequence)));
            self.sequences.retain(|x| x.name != sequence);
        }
    }

    /// A sequence a serial or an identity column makes: named for its table and column, in the
    /// table's schema, unless it is named.
    fn column_sequence(
        &mut self,
        table: &str,
        column: &str,
        ty: SequenceType,
        options: &[SequenceOption],
        identity: bool,
    ) -> Result<String> {
        let schema = schema_of(table).to_string();
        let named = options.iter().find_map(|o| match o {
            SequenceOption::SequenceName(n) => Some(n.clone()),
            _ => None,
        });
        let name = match named {
            Some(n) if n.contains('.') => n,
            Some(n) => qualified(&schema, &n),
            None => {
                let t = bare(table).to_string();
                qualified(
                    &schema,
                    &choose(&t, Some(column), "seq", &|n| self.relation(&schema, n)),
                )
            }
        };
        if self.relation(schema_of(&name), bare(&name)) {
            return Err(Error::new(format!("relation \"{}\" already exists", bare(&name))));
        }
        let mut given: Vec<SequenceOption> = vec![SequenceOption::As(ty)];
        given.extend(
            options
                .iter()
                .filter(|o| !matches!(o, SequenceOption::SequenceName(_)))
                .cloned(),
        );
        let mut s = Sequence::made(&name, &given)?;
        s.owned_by = Some((table.to_string(), column.to_string()));
        s.identity = identity;
        self.push_sequence(s);
        Ok(name)
    }

    /// Reads one statement into the draft, or refuses it by name; every function and domain over a
    /// table's row type or a type the DDL declares then holds it as it stands after it. Returns what
    /// it says of what it read and did nothing with.
    fn apply(&mut self, tokens: &[Token]) -> Result<Vec<String>> {
        let notices = self.applied(tokens).map_err(|e| made_refused(tokens, e))?;
        self.row_types_followed(&[]);
        Ok(notices)
    }

    /// Each function's parameters and results, and each domain's base, of a table's row type, a
    /// composite or an enum the DDL declares, made of it as it now stands, as PostgreSQL holds them
    /// by its OID: a renamed one's by its new name, the statement's renames and `also`'s followed, each
    /// function keeping its OID.
    fn row_types_followed(&mut self, also: &[(String, String)]) {
        use crate::oids::Object as O;
        let renamed: Vec<(String, String)> = self
            .renamed
            .iter()
            .filter_map(|(a, b)| match (a, b) {
                (O::Type(a), O::Type(b)) => Some((a.clone(), b.clone())),
                _ => None,
            })
            .chain(also.iter().cloned())
            .collect();
        let mut functions = std::mem::take(&mut self.functions);
        for f in &mut functions {
            let was = Self::function_object(f);
            let outputs = f.outputs.iter_mut().map(|o| &mut o.1);
            for t in f.args.iter_mut().chain(outputs).chain(std::iter::once(&mut f.returns)) {
                *t = self.standing(*t, &renamed);
            }
            let now = Self::function_object(f);
            if now != was {
                self.renamed.push((was, now));
            }
        }
        self.functions = functions;
        let mut domains = std::mem::take(&mut self.domains);
        for d in &mut domains {
            if let Some(t) = d.base_type.as_mut() {
                *t = self.standing(*t, &renamed);
            }
        }
        self.domains = domains;
    }

    /// A type as the table or the type the DDL declares it of now stands, followed through the
    /// statement's renames; any other as it is.
    fn standing(&self, ty: ColumnType, renamed: &[(String, String)]) -> ColumnType {
        use crate::composed::{type_of, Composed};
        use crate::oids::full;
        let ColumnType::Composed(r) = ty else {
            return ty;
        };
        let name = match r.def() {
            Composed::Array { element, domain } => {
                let now = self.standing(*element, renamed);
                return match now == *element {
                    true => ty,
                    false => type_of(Composed::Array {
                        element: now,
                        domain: domain.clone(),
                    }),
                };
            }
            Composed::Record { name, .. } | Composed::Enum { name, .. } => full(name),
            _ => return ty,
        };
        let name = renamed
            .iter()
            .fold(name, |n, (from, to)| if n == *from { to.clone() } else { n });
        if let Some(t) = self.tables.iter().find(|t| full(&t.name) == name) {
            return hierarchy::row_type(t);
        }
        self.types
            .iter()
            .find(|t| {
                full(&t.name) == name
                    && matches!(t.kind, TypeKind::Composite { .. } | TypeKind::Enum { .. })
            })
            .and_then(|t| self.declared_type(t, &name).ok())
            .unwrap_or(ty)
    }

    fn applied(&mut self, tokens: &[Token]) -> Result<Vec<String>> {
        if let Some(e) = do_refused(tokens, self.release) {
            return Err(e);
        }
        // A line setting the search path its later statements read under, as a dump writes it.
        if let Some(set) = crate::read::path_set(tokens, self.release) {
            if let Some(path) = set? {
                self.path = path;
            }
            return Ok(Vec::new());
        }
        // Likewise a line setting check_function_bodies, as a dump writes it.
        if let Some(set) = crate::read::bodies_checked_set(tokens, self.release) {
            if let Some(on) = set? {
                self.unchecked = !on;
            }
            return Ok(Vec::new());
        }
        let _path = crate::path::held(self.path.as_deref());
        let made;
        let tokens = match self.made_in_path(tokens)? {
            Some(t) => {
                made = t;
                made.as_slice()
            }
            None => tokens,
        };
        {
            let (kind, object) = head(tokens);
            // The DDL names the snail's schema by CREATE SCHEMA; none drops or alters one.
            if let Some(e) = (kind != "CREATE SCHEMA").then(|| schema_refused(&kind)).flatten() {
                return Err(e);
            }
            self.schema_named(&kind, &object, tokens)?;
        }
        if let Some(m) = materialized_view(tokens) {
            return self.create_materialized(m?);
        }
        if let Some(r) = refresh(tokens) {
            return self.refreshed(r?);
        }
        if let Some((table, index)) = cluster_on(tokens) {
            // A partitioned table holds no rows of its own to order, as 18.6 refuses it.
            if self.table(&table).is_some_and(|t| self.hierarchy.partitioned(&t.name).is_some()) {
                return Err(Error::coded(
                    "0A000",
                    "cannot mark index clustered in partitioned table",
                ));
            }
            let t = self.table_mut(&table).ok_or_else(|| {
                Error::new(format!(
                    "CLUSTER ON names {table}, which the DDL does not create"
                ))
            })?;
            // A table clustered on another index is clustered on this one instead.
            match t.keys().find(|k| k.name == index) {
                None => {
                    return Err(Error::new(format!(
                        "{table} is clustered on {index}, which is no index of it"
                    )))
                }
                Some(k) if !k.method.clusters() => {
                    return Err(Error::new(format!(
                        "cannot cluster on index \"{index}\" because access method does not \
                         support clustering"
                    )))
                }
                Some(k) if k.predicate.is_some() => {
                    return Err(Error::new(format!(
                        "cannot cluster on partial index \"{index}\""
                    )))
                }
                Some(k)
                    if k.opclasses
                        .iter()
                        .any(|o| crate::methods::holds_elements(k.method, o)) =>
                {
                    return Err(Error::new(format!(
                        "{table} cannot be clustered on {index}: its strand holds a row once per \
                         element, and the table's order holds it once"
                    )))
                }
                Some(_) => {}
            }
            t.clustered = Some(index);
            return Ok(Vec::new());
        }
        if let Some(form) = read(tokens) {
            return self.form(form?);
        }
        // CREATE UNLOGGED TABLE: made as CREATE TABLE makes it, then it and the sequences it owns
        // marked UNLOGGED.
        let mut words = tokens.iter().filter(|t| !matches!(t, Token::Whitespace(_)));
        let unlogged = Cursor::word_is(words.next(), "CREATE")
            && Cursor::word_is(words.next(), "UNLOGGED")
            && Cursor::word_is(words.next(), "TABLE");
        let logged: Vec<Token>;
        let tokens = match unlogged {
            true => {
                let at = tokens
                    .iter()
                    .position(|t| Cursor::word_is(Some(t), "UNLOGGED"))
                    .expect("UNLOGGED");
                logged = [&tokens[..at], &tokens[at + 1..]].concat();
                logged.as_slice()
            }
            false => tokens,
        };
        // A table under parents written as the plain table of the columns it takes and writes, placed
        // in its hierarchy once made.
        let under;
        let (tokens, placed, mut merged) = match self.placed(tokens)? {
            Some((t, placed, notices)) => {
                if unlogged && placed.partitioned() {
                    return Err(Error::coded("0A000", "partitioned tables cannot be unlogged"));
                }
                under = t;
                (under.as_slice(), Some(placed), notices)
            }
            None => (tokens, None, Vec::new()),
        };
        // A LIKE written out as the columns it copies, what else it copies made once the table is.
        let copied;
        let (tokens, liked) = match self.liked(tokens)? {
            Some((t, liked)) => {
                copied = t;
                (copied.as_slice(), liked)
            }
            None => (tokens, Liked::default()),
        };
        if let Some((kept, extras, fks, temporal, clauses)) = create_table_extras(tokens)? {
            let before = self.tables.len();
            let mut notices = self.create_table(&kept, extras, fks, &temporal, clauses)?;
            if self.tables.len() > before {
                let key = self.tables[self.tables.len() - 1].name.clone();
                notices.extend(self.like_made(&key, liked)?);
                if let Some(placed) = placed {
                    notices.extend(self.place(&key, placed)?);
                }
                merged.append(&mut notices);
                notices = merged;
            }
            if unlogged && self.tables.len() > before {
                let key = self.tables[self.tables.len() - 1].name.clone();
                for s in &mut self.sequences {
                    if s.owned_by.as_ref().is_some_and(|(t, _)| *t == key) {
                        s.unlogged = true;
                    }
                }
                self.unlogged.push(key);
            }
            self.references_permanent()?;
            return Ok(notices);
        }
        let (kind, object) = head(tokens);
        if kind == "CREATE INDEX" || kind == "CREATE UNIQUE INDEX" {
            if let Some(notices) = self.index_through(tokens)? {
                return Ok(notices);
            }
            return self.create_index(tokens);
        }
        if kind == "ALTER TABLE" {
            if let Some(notices) = self.hierarchy_altered(tokens)? {
                return Ok(notices);
            }
            return self.alter_table(tokens, &object);
        }
        // A view's body read as a statement's is, its ROWS FROM and its functions' column
        // definition lists as `spelled` writes them; its WITH CHECK OPTION, which sqlparser drops,
        // read here.
        let view = kind == "CREATE VIEW" || kind == "CREATE OR REPLACE VIEW";
        let recursive;
        let head_words = Cursor::new(tokens).t;
        let is_recursive = head_words
            .iter()
            .take(4)
            .any(|t| Cursor::word_is(Some(t), "RECURSIVE"));
        let tokens = match view && is_recursive {
            true => {
                recursive = recursive_view(tokens)?;
                recursive.as_slice()
            }
            false => tokens,
        };
        let (tokens, reloptions) = match view {
            true => view_options(tokens)?,
            false => (tokens.to_vec(), Vec::new()),
        };
        // The relations its question names after ONLY, which its text keeps as written.
        let only = match view {
            true => only_named(&tokens),
            false => Vec::new(),
        };
        let (tokens, check) = match view {
            true => check_option(&view_scanned(&tokens)?),
            false => (tokens, None),
        };
        // A procedure, which sqlparser reads as another dialect's, read as the function it is made
        // as, its RETURNS refused where 18.6's grammar refuses it.
        let procedure = kind.starts_with("CREATE") && kind.ends_with("PROCEDURE");
        let tokens = match procedure {
            true => procedure_words(&tokens)?,
            false => tokens,
        };
        // A function's body in SQL's own words, and the clauses sqlparser reads otherwise or not at
        // all, taken out of the words here.
        let routine = kind.starts_with("CREATE") && (kind.ends_with("FUNCTION") || procedure);
        let (tokens, clauses) = match routine {
            true => function_clauses(&tokens)?,
            false => (tokens, Clauses::default()),
        };
        let (tokens, sql) = match routine {
            true => sql_body(&tokens)?,
            false => (tokens, None),
        };
        let tokens = tokens.as_slice();
        let st = Parser::new(&crate::grammar::POSTGRES)
            .with_tokens(tokens.to_vec())
            .parse_statement()
            .map(crate::read::image::balanced)
            .map_err(|e| {
                Error::new(format!(
                    "{kind} {object}: sqlparser 0.63 reads no such statement ({e})"
                ))
            })?;
        match &st {
            Statement::CreateFunction(f) => {
                // sqlparser writes a parameter's DEFAULT as `=`.
                let compared: Vec<Token> = tokens
                    .iter()
                    .map(|t| match t {
                        Token::Word(w)
                            if w.quote_style.is_none() && w.value.eq_ignore_ascii_case("default") =>
                        {
                            Token::Eq
                        }
                        t => t.clone(),
                    })
                    .collect();
                read_as_written(&compared, &st, &format!("{kind} {object}"))?;
                let name = object_name(&f.name);
                let held = |dt: &DataType| self.held(dt, &name);
                let or_replace = f.or_replace;
                let mut f = function(f, sql, &held, &self.relations_read(), procedure, &clauses, self.unchecked)?;
                if let Some(s) = &clauses.support {
                    f.support = self.support_function(s)?;
                }
                let mut notices = Vec::new();
                f.config = self.function_settings(Vec::new(), &clauses.set, true, &mut notices)?;
                // Under check_function_bodies off a quoted body is left unread, the settings
                // unapplied and the type returned unchecked until it is called, as 18.6's validator
                // leaves them; a statement of the file's own is read as it was made.
                let checked = !(self.unchecked || self.kept);
                if checked {
                    // Refused after what reading them said, as 18.6 says it.
                    crate::read::settings::held_locally(&f.config).map_err(|e| e.after(&notices))?;
                }
                // Its DEFAULTs read first, then a body in SQL's own words, with the functions made
                // before it; then the function of its name and arguments, replaced where OR
                // REPLACE takes it; then a quoted body, once the function is made, typed with the
                // functions made before it and itself, its own row in the catalog a call is
                // chosen against; then its type against what RETURNS takes. Its subqueries' names
                // over the relations made before it.
                self.parameter_defaults(&f)?;
                let relations = self.relations_read();
                // A body in SQL's own words naming what another snail holds is made where that
                // snail is opened beside, and stands in until a round holds both; a quoted one is
                // read under its caller's path where it is called.
                // Its statements before the last among it: one writing another snail's relation.
                let named = f.form != BodyForm::Quoted
                    && (self.names_elsewhere(&f.statement)
                        || f.before.iter().any(|b| self.names_elsewhere(b))
                        || self.reads_elsewhere(&f));
                let early = match f.form {
                    BodyForm::Quoted => None,
                    _ => Some(self.function_body_type(&f, &relations)),
                };
                let early = match early {
                    // With the check off, what it returns is held to RETURNS where it is called.
                    Some(Err(e)) if !checked && e.0.starts_with("return type mismatch") => Some(Ok(None)),
                    Some(Err(e)) if !(named || self.kept) => return Err(e),
                    early => early,
                };
                let at = self.replaced_function(&f, or_replace)?;
                let replaced = at.map(|i| (i, self.functions.remove(i)));
                let body = match early {
                    Some(body) => body,
                    None if !checked => Ok(None),
                    None => self.function_body_type(&f, &relations),
                };
                let body = match body {
                    Ok(_) if named => Err(Error::new("its body names it")),
                    typed => typed,
                };
                let body = match body {
                    Ok(body) => body,
                    Err(e) if named || self.kept => {
                        let mut f = f;
                        f.elsewhere = Some(elsewhere(&e));
                        self.function_made(at, f);
                        return Ok(notices);
                    }
                    Err(e) => {
                        if let Some((i, g)) = replaced {
                            self.functions.insert(i, g);
                        }
                        return Err(e);
                    }
                };
                // Its statements rewritten by the rules made before it.
                if let Err(e) = self.body_rewritten(&f) {
                    if let Some((i, g)) = replaced {
                        self.functions.insert(i, g);
                    }
                    return Err(checked_in(e, &f.name));
                }
                // Of a routine returning void, the last statement may be any.
                // Of one returning records of no OUT parameters, any question; its call's column
                // definition list is checked against it.
                let free = f.returns == VOID || crate::read::own::record_of_none(f.returns);
                if let Some(t) = body.filter(|_| !free && checked) {
                    if t != f.returns && !crate::catalog::assignable(t, f.returns) {
                        if let Some((i, g)) = replaced {
                            self.functions.insert(i, g);
                        }
                        return Err(Error::new(format!(
                            "return type mismatch in function declared to return {}\nDETAIL:  \
                             Actual return type is {}.",
                            crate::regs::type_shown(f.returns),
                            crate::regs::type_shown(t)
                        )));
                    }
                }
                // Its DEFAULTs, and a body in SQL's own words, with their names fixed as it is
                // made; a quoted body is read under its caller's search path.
                let mut f = f;
                for e in &mut f.defaults {
                    self.pin(e);
                }
                self.pin_body(&mut f);
                self.function_made(at, f);
                Ok(notices)
            }
            Statement::CreateView(v) => {
                // Its labels as PostgreSQL's grammar reads them, a label without AS sqlparser
                // prints after one.
                let bare = crate::read::ddl_labels(&written(tokens))?;
                read_as_labelled(tokens, &st, &format!("{kind} {object}"), bare)?;
                let catalog = Catalog {
                    release: self.release,
                    ..self.so_far()
                };
                let _own = crate::read::own::holding(&catalog);
                self.create_view(&self.pinned(v), check, reloptions, &only)
            }
            _ => Err(Error::new(format!(
                "the statement {kind} {object} is not read"
            ))),
        }
    }

    /// A new function's body rewritten by the rules made so far, as 18.6 rewrites it when the
    /// function is made: its statements in order, the last one's tag deciding what it returns.
    fn body_rewritten(&self, f: &Function) -> Result<()> {
        if self.rules.is_empty() || self.kept || self.unchecked || f.form == BodyForm::Return {
            return Ok(());
        }
        let catalog = Catalog {
            release: self.release,
            ..self.so_far()
        };
        let statements: Vec<&str> =
            f.before.iter().map(String::as_str).chain([f.statement.as_str()]).collect();
        rules::body_rewritten(&catalog, &statements, (f.returns != VOID).then_some(f.returns))
    }

    /// A new function's body typed over the catalog so far: a quoted one with the function's own
    /// row among it, one in SQL's own words without.
    fn function_body_type(
        &self,
        f: &Function,
        relations: &crate::read::own::Relations,
    ) -> Result<Option<ColumnType>> {
        let catalog = || {
            let mut c = Catalog {
                release: self.release,
                ..self.so_far()
            };
            if f.form == BodyForm::Quoted {
                let mut oids = (*c.oids).clone();
                oids.give(&[Self::function_object(f)]);
                c.oids = std::sync::Arc::new(oids);
                c.functions.push(f.clone());
            }
            c
        };
        // Its relations found as the statement reads them; a file's kept statement as it was made.
        let finder = (!self.kept).then(|| self.relation_finder());
        crate::read::own::body_type(&self.functions, f, self.release, relations, finder, catalog)
    }

    /// The planner support function a SUPPORT clause names: of one internal argument, among the
    /// release's functions, as 18.6's interpret_func_support finds it.
    fn support_function(&self, name: &str) -> Result<u32> {
        let signed = format!("{name}(internal)");
        crate::regs::reg_parse(crate::regs::RegKind::Procedure, &signed, self.release)
            .map_err(|_| Error::coded("42883", format!("function {signed} does not exist")))
    }

    /// A function's SET clauses as pg_proc's proconfig keeps them, after the settings `out` it holds:
    /// each setting by the name 18.6 writes it and its value as written, a later one of a name in
    /// the earlier's place, and SET … TO DEFAULT or RESET taking it out; refused where a session's
    /// SET of it is refused. A name is met in any case among one statement's clauses, read in one
    /// session, and by its spelling alone among those held, which another session may have made.
    fn function_settings(
        &self,
        mut out: Vec<(String, String)>,
        set: &[(String, Option<String>)],
        any_case: bool,
        notices: &mut Vec<String>,
    ) -> Result<Vec<(String, String)>> {
        use crate::read::settings::Taken;
        for (written, value) in set {
            let name = crate::read::settings::find(self.release, written)
                .map_or(written.clone(), |g| g.name.to_string());
            let value = value.clone();
            // seed read as SET reads it, kept as written.
            if written.eq_ignore_ascii_case("seed") {
                crate::read::settings::seed_value(value.as_deref())?;
                let v = value.unwrap_or_default();
                match out.iter().position(|(n, _)| n == "seed") {
                    Some(i) => out[i].1 = v,
                    None => out.push(("seed".into(), v)),
                }
                continue;
            }
            // A text search configuration none holds kept, as 18.6's check takes a value it only
            // tests, with its NOTICE; refused where the routine is made with its settings applied.
            let missing = (name == "default_text_search_config")
                .then_some(value.as_deref())
                .flatten()
                .filter(|v| unfound_configuration(v));
            let taken = match missing {
                Some(v) => {
                    notices.push(format!("text search configuration \"{v}\" does not exist"));
                    Taken::Stored(Some(v.to_string()))
                }
                // lc_monetary to any locale the library opens, as 18.6's check takes it; a kept one
                // as the file took it.
                None if self.kept && name == "lc_monetary" => Taken::Nothing,
                None => crate::read::settings::taken(
                    self.release,
                    match value.as_deref().filter(|_| name == "lc_monetary") {
                        Some(v) => crate::monetary::Monetary::open(v)?,
                        None => Default::default(),
                    },
                    Default::default(),
                    &written,
                    value.as_deref(),
                )?,
            };
            let at = (out.iter())
                .position(|(n, _)| *n == name || any_case && n.eq_ignore_ascii_case(&name));
            // Kept as written, as 18.6's proconfig keeps it.
            let kept = match (taken, value) {
                (Taken::Stored(_) | Taken::Nothing, Some(v)) => Some(v),
                (Taken::Stored(_) | Taken::Nothing, None) => None,
                (Taken::Mode(_), _) => {
                    return Err(Error::new(format!(
                        "SET {written} in a function is not read: it sets a transaction's mode"
                    )))
                }
            };
            match (kept, at) {
                (Some(v), Some(i)) => out[i].1 = v,
                (Some(v), None) => out.push((name, v)),
                (None, Some(i)) => {
                    out.remove(i);
                }
                (None, None) => {}
            }
        }
        Ok(out)
    }

    /// ALTER FUNCTION, PROCEDURE or ROUTINE (`what`): the routine found as `routine_found` finds it,
    /// an aggregate refused as 18.6's AlterFunction refuses it, PostgreSQL's own refused by name; its
    /// settings changed left to right as `function_settings` changes them, RESET ALL taking every one
    /// out.
    fn routine_configured(
        &mut self,
        what: &str,
        routine: &FunctionNamed,
        settings: &[Configured],
    ) -> Result<Vec<String>> {
        let oid = self
            .routine_found(what, routine, false, &mut Vec::new(), false)?
            .expect("a routine found where IF EXISTS is not written");
        let at = (self.functions.iter())
            .position(|g| self.oids.of(&Self::function_object(g)) == Some(oid))
            .ok_or_else(|| {
                Error::new(format!(
                    "ALTER {what} {}: it is PostgreSQL's own, and a snail keeps its release's \
                     catalog as it stands",
                    routine.name
                ))
            })?;
        if self.functions[at].kind == 'a' {
            return Err(Error::coded(
                "42809",
                format!("\"{}\" is an aggregate function", routine.name),
            ));
        }
        let mut config = self.functions[at].config.clone();
        let mut notices = Vec::new();
        for s in settings {
            config = match s {
                Configured::ResetAll => Vec::new(),
                Configured::Set(name, value) => {
                    self.function_settings(config, &[(name.clone(), value.clone())], false, &mut notices)?
                }
            };
            // Each setting met once read, the routine found, as 18.6's AlterFunction meets it.
            if let (Configured::Set(name, _), false) = (s, self.kept) {
                ALTERED.with(|a| a.borrow_mut().as_mut().map(|met| met.push(name.clone())));
            }
        }
        self.functions[at].config = config;
        Ok(notices)
    }

    /// Where the function a CREATE makes stands among the functions: in the place of the one of its
    /// name and arguments it replaces, as OR REPLACE takes it; none where there is none. Refused in
    /// PostgreSQL's words where one stands and OR REPLACE is not written, or where it changes what
    /// a call of the one it replaces reads: its result, an input parameter's name, a DEFAULT
    /// (`ProcedureCreate`).
    fn replaced_function(&self, f: &Function, or_replace: bool) -> Result<Option<usize>> {
        // Another of its name and other arguments' types stands beside it.
        let Some(at) = self
            .functions
            .iter()
            .position(|g| g.name == f.name && g.args == f.args && g.arg_domains == f.arg_domains)
        else {
            return Ok(None);
        };
        let g = &self.functions[at];
        let last = f.name.rsplit('.').next().unwrap_or(&f.name);
        if !or_replace {
            return Err(Error::new(format!(
                "function \"{last}\" already exists with same argument types"
            )));
        }
        if g.kind != f.kind {
            let is = match g.kind {
                'p' => "a procedure",
                'a' => "an aggregate function",
                'w' => "a window function",
                _ => "a function",
            };
            return Err(Error::new(format!(
                "cannot change routine kind\nDETAIL:  \"{last}\" is {is}."
            )));
        }
        let refused = |what: String| {
            let _held = crate::oids::named(std::sync::Arc::new(self.oids.clone()));
            let shown = match self.oids.of(&Self::function_object(g)) {
                Some(oid) => crate::regs::reg_text(crate::regs::RegKind::Procedure, oid, self.release),
                None => g.name.clone(),
            };
            let drop = match f.kind {
                'p' => "PROCEDURE",
                'a' => "AGGREGATE",
                _ => "FUNCTION",
            };
            Err(Error::new(format!(
                "{what}\nHINT:  Use DROP {drop} {shown} first."
            )))
        };
        if g.returns != f.returns || g.retset != f.retset {
            return refused(match g.outputs.len() > 1 && f.outputs.len() > 1 && g.retset == f.retset {
                true => "cannot change return type of existing function\nDETAIL:  Row type \
                         defined by OUT parameters is different."
                    .into(),
                false => "cannot change return type of existing function".into(),
            });
        }
        for (j, old) in g.arg_names.iter().enumerate() {
            let Some(old) = old else {
                continue;
            };
            if f.arg_names.get(j).cloned().flatten().as_ref() != Some(old) {
                return refused(format!("cannot change name of input parameter \"{old}\""));
            }
        }
        if f.defaults.len() < g.defaults.len() {
            return refused("cannot remove parameter defaults from existing function".into());
        }
        Ok(Some(at))
    }

    /// A function made: in the place of the one it replaces, or after those made before it.
    fn function_made(&mut self, at: Option<usize>, f: Function) {
        match at {
            Some(i) => self.functions.insert(i, f),
            None => self.functions.push(f),
        }
    }

    /// Each DEFAULT of a function's parameters read as PostgreSQL's parse analysis reads it when
    /// the function is made, over the objects made before it: no subquery, aggregate, window or
    /// set-returning function, no column, and a value its parameter takes by assignment.
    fn parameter_defaults(&self, f: &Function) -> Result<()> {
        use crate::deparse::analyze::{Analyzer, Context, Form};
        if f.defaults.is_empty() {
            return Ok(());
        }
        let catalog = Catalog {
            release: self.release,
            ..self.so_far()
        };
        let _named = crate::oids::named(catalog.oids.clone());
        let cat = crate::deparse::cat::Cat::of(&catalog);
        let a = Analyzer {
            cat: &cat,
            columns: Vec::new(),
            value: None,
            scope: None,
        };
        for (e, &ty) in f.defaults.iter().zip(&f.args[f.required()..]) {
            let mut why = None;
            let _ = sqlparser::ast::visit_expressions(e, |x| {
                let found = match x {
                    Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } => {
                        Some("cannot use subquery in DEFAULT expression")
                    }
                    Expr::Function(g) if g.over.is_some() => {
                        Some("window functions are not allowed in DEFAULT expressions")
                    }
                    Expr::Function(g) => {
                        let n = object_name(&g.name);
                        let n = n.strip_prefix("pg_catalog.").unwrap_or(&n);
                        if crate::read::pipeline::is_aggregate(n) {
                            Some("aggregate functions are not allowed in DEFAULT expressions")
                        } else if crate::read::pipeline::is_set_returning(n) || crate::read::own::returns_set(n, self.release) {
                            Some("set-returning functions are not allowed in DEFAULT expressions")
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                match found {
                    Some(w) => {
                        why = Some(w);
                        std::ops::ControlFlow::Break(())
                    }
                    None => std::ops::ControlFlow::Continue(()),
                }
            });
            if let Some(w) = why {
                return Err(Error::new(w));
            }
            let node = a.expr(e)?;
            let target = crate::pgcatalog::type_oid_of(&catalog, ty, None);
            if !a.can_coerce_all(&[node.ty()], &[target], Context::Assignment) {
                return Err(Error::new(format!(
                    "argument of DEFAULT must be type {}, not type {}",
                    a.type_name(target),
                    a.type_name(node.ty())
                )));
            }
            a.coerce_to_target(node, target, -1, Context::Assignment, Form::Implicit)?;
        }
        Ok(())
    }

    /// A view: its question read over the tables and the views declared before it, as
    /// PostgreSQL's parser reads it when the view is made, and kept as written.
    fn create_view(
        &mut self,
        v: &sqlparser::ast::CreateView,
        check_option: Option<&'static str>,
        reloptions: Vec<(String, String)>,
        only: &[usize],
    ) -> Result<Vec<String>> {
        let name = object_name(&v.name);
        let what = format!("CREATE VIEW {name}");
        let refused = |clause: &str| Err(Error::new(format!("{what}: {clause} is not read")));
        if v.materialized {
            return refused("MATERIALIZED");
        }
        if v.temporary {
            return refused("TEMPORARY");
        }
        if v.or_alter
            || v.secure
            || v.to.is_some()
            || v.params.is_some()
            || !v.cluster_by.is_empty()
            || v.comment.is_some()
            || v.with_no_schema_binding
            || v.copy_grants
            || v.if_not_exists
            || !matches!(v.options, sqlparser::ast::CreateTableOptions::None)
        {
            return refused("a clause beside its name, its columns and its question");
        }
        if self.relation(schema_of(&name), bare(&name)) || self.composite_named(&name) {
            if v.or_replace && self.views.iter().any(|x| x.name == name) {
                return refused("OR REPLACE of a view that exists");
            }
            return Err(Error::new(format!("relation \"{}\" already exists", bare(&name))));
        }
        if self.type_named(&name) {
            return Err(row_type_taken(&name));
        }
        let columns = v
            .columns
            .iter()
            .map(|c| match (&c.data_type, &c.options) {
                (None, None) => Ok(ident(&c.name)),
                _ => Err(Error::new(format!("{what}: the column {c} is not read"))),
            })
            .collect::<Result<Vec<String>>>()?;
        // Its WITH ( … ) options in the order written, and a CHECK OPTION clause's after them, as
        // reloptions holds them; WITH (check_option = …) is that clause.
        let given = reloptions.iter().find(|(k, _)| k == "check_option");
        let check_option = check_option.or(match given.map(|(_, v)| v.as_str()) {
            Some("local") => Some("local"),
            Some(_) => Some("cascaded"),
            None => None,
        });
        let mut options = reloptions;
        if let (Some(o), false) = (check_option, options.iter().any(|(k, _)| k == "check_option")) {
            options.push(("check_option".into(), o.into()));
        }
        // A view naming what another snail holds is made where that snail is opened beside, and
        // stands in until a round holds both.
        let made = match crate::read::view_columns(&self.so_far(), &crate::grammar::query(&v.query))
        {
            Ok(made) => made,
            Err(e) if self.kept || self.names_elsewhere(&crate::read::image::written(&*v.query)) => {
                count_in(&mut self.relations, in_schema(schema_of(&name), bare(&name)));
                self.views.push(View {
                    name,
                    columns,
                    query: only_kept(&v.query, only),
                    check_option,
                    options,
                    elsewhere: Some(elsewhere(&e)),
                });
                return Ok(Vec::new());
            }
            Err(e) => return Err(e),
        };
        if columns.len() > made.len() {
            return Err(Error::new(
                "CREATE VIEW specifies more column names than columns",
            ));
        }
        let mut named = made;
        for (n, c) in named.iter_mut().zip(&columns) {
            *n = c.clone();
        }
        if let Some(n) =
            (0..named.len()).find_map(|i| named[..i].contains(&named[i]).then_some(&named[i]))
        {
            return Err(Error::new(format!(
                "column \"{n}\" specified more than once"
            )));
        }
        let view = View {
            name,
            columns,
            query: only_kept(&v.query, only),
            check_option,
            options,
            elsewhere: None,
        };
        // A CHECK OPTION stands only on a view a write can go through.
        if check_option.is_some()
            && crate::read::updatable::through(&self.so_far(), &view)?.is_err()
        {
            return Err(Error::new(
                "WITH CHECK OPTION is supported only on automatically updatable views",
            ));
        }
        count_in(&mut self.relations, in_schema(schema_of(&view.name), bare(&view.name)));
        self.views.push(view);
        Ok(Vec::new())
    }

    /// A materialized view: its question read over what is declared before it as a view's is, its
    /// columns typed as 18.6's parse analysis types them, the column list's names over the first; a
    /// table of those columns made to hold its rows, and its definition kept beside it.
    fn create_materialized(&mut self, m: MaterializedRead) -> Result<Vec<String>> {
        let name = m.name;
        if self.relation(schema_of(&name), bare(&name)) || self.composite_named(&name) {
            let taken = format!("relation \"{}\" already exists", bare(&name));
            return match m.if_not_exists {
                true => Ok(vec![format!("{taken}, skipping")]),
                false => Err(Error::coded("42P07", taken)),
            };
        }
        let what = format!("CREATE MATERIALIZED VIEW {name}");
        let text = format!("CREATE VIEW {name} AS {}", m.query);
        let st = Parser::new(&crate::grammar::POSTGRES)
            .try_with_sql(&text)
            .and_then(|mut p| p.parse_statement())
            .map(crate::read::image::balanced)
            .map_err(|e| {
                Error::new(format!("{what}: sqlparser 0.63 reads no such statement ({e})"))
            })?;
        let Statement::CreateView(v) = &st else {
            return Err(Error::new(format!("{what}: its question is not read")));
        };
        let catalog = Catalog {
            release: self.release,
            ..self.so_far()
        };
        let _own = crate::read::own::holding(&catalog);
        let v = self.pinned(v);
        let mut columns: Vec<(String, String)> = {
            let _named = crate::oids::named(catalog.oids.clone());
            let cat = crate::deparse::cat::Cat::of(&catalog);
            let q = crate::grammar::query(&v.query);
            crate::deparse::query::analyze(&cat, &q, None, true)?
                .columns()
                .into_iter()
                .map(|(n, t, md)| (n, crate::deparse::print::format_type(&cat, t, md)))
                .collect()
        };
        if m.columns.len() > columns.len() {
            return Err(Error::coded("42601", "too many column names were specified"));
        }
        for (c, n) in columns.iter_mut().zip(&m.columns) {
            c.0 = n.clone();
        }
        if let Some(n) = (0..columns.len())
            .find_map(|i| columns[..i].iter().any(|c| c.0 == columns[i].0).then_some(&columns[i].0))
        {
            return Err(Error::coded("42701", format!("column \"{n}\" specified more than once")));
        }
        let table = format!(
            "CREATE TABLE {name} ({})",
            columns
                .iter()
                .map(|(n, t)| format!("\"{}\" {t}", n.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let tokens = crate::read::image::read_plain(&table)?;
        let before = self.tables.len();
        let notices = self.apply(&tokens)?;
        let Some(made) = self.tables.get(before) else {
            return Err(Error::new(format!("{what}: no table was made for its rows")));
        };
        self.materialized.push(Materialized {
            view: View {
                name: made.name.clone(),
                columns: m.columns,
                query: crate::read::image::written(&*v.query),
                check_option: None,
                options: Vec::new(),
                elsewhere: None,
            },
            populated: m.data,
        });
        Ok(notices)
    }

    /// REFRESH MATERIALIZED VIEW as the file keeps it: whether the view's rows are made.
    fn refreshed(&mut self, r: Refreshed) -> Result<Vec<String>> {
        let key = crate::oids::full(&r.name);
        match self
            .materialized
            .iter_mut()
            .find(|m| crate::oids::full(&m.view.name) == key)
        {
            Some(m) => {
                m.populated = r.data;
                Ok(Vec::new())
            }
            None => Err(Error::coded(
                "0A000",
                format!("\"{}\" is not a materialized view", bare(&r.name)),
            )),
        }
    }

    /// The catalog as the DDL has declared it so far: the tables that are whole, and every other
    /// object.
    fn so_far(&self) -> Catalog {
        Catalog {
            ddl: String::new(),
            tables: self.finish().into_iter().filter_map(|t| t.ok()).collect(),
            functions: self.functions.clone(),
            types: self.types.clone(),
            domains: self.domains.clone(),
            sequences: self.sequences.clone(),
            collations: self.collations.clone(),
            views: self.views.clone(),
            materialized: self.materialized.clone(),
            release: crate::regs::LATEST,
            monetary: crate::monetary::Monetary::C,
            text_search: crate::tsearch::TextSearch::Simple,
            collation: String::new(),
            oids: std::sync::Arc::new(self.oids.clone()),
            unlogged: self.unlogged.clone(),
            beside: Vec::new(),
            missing: Vec::new(),
            hierarchy: self.hierarchy.clone(),
            triggers: self.triggers.clone(),
            rules: self.rules.clone(),
            policies: self.policies.clone(),
            statistics: self.statistics.clone(),
            wrappers: self.wrappers.clone(),
            servers: self.servers.clone(),
            mappings: self.mappings.clone(),
            publications: self.publications.clone(),
            ts_configs: self.ts_configs.clone(),
            operators: self.operators.clone(),
        }
    }

    /// Refused where a collation a statement names is not in the file, neither PostgreSQL's own
    /// under the file's release nor one its DDL made, as PostgreSQL refuses a name it does not find.
    fn collation_exists(&self, name: &str) -> Result<()> {
        let key = self.collation_key(name);
        let declared = self.collations.iter().any(|c| c.name == key)
            || crate::catalog::bytes_casing(name, &self.collations).is_some();
        if declared || crate::pgcatalog::is_built_in_collation(name, self.release) {
            return Ok(());
        }
        Err(Error::new(format!(
            "collation \"{name}\" for encoding \"UTF8\" does not exist"
        )))
    }

    fn form(&mut self, form: Form) -> Result<Vec<String>> {
        let mut notices = Vec::new();
        match form {
            Form::AlterIndex {
                name,
                if_exists,
                action,
            } => return self.alter_index(&name, if_exists, action),
            Form::CreateTrigger(t) => return self.trigger_made(t),
            Form::DropTrigger {
                name,
                table,
                if_exists,
                cascade,
            } => return self.trigger_dropped(&name, &table, if_exists, cascade),
            Form::RenameTrigger { name, table, to } => return self.trigger_renamed(&name, &table, &to),
            Form::CreateRule(r) => return self.rule_made(r),
            Form::DropRule {
                name,
                table,
                if_exists,
                cascade,
            } => return self.rule_dropped(&name, &table, if_exists, cascade),
            Form::RenameRule { name, table, to } => return self.rule_renamed(&name, &table, &to),
            Form::CreatePolicy(p) => return self.policy_made(p),
            Form::AlterPolicy(p) => return self.policy_altered(p),
            Form::CreateTsConfig(r) => return self.config_made(r),
            Form::AlterTsConfig { name, action } => return self.config_altered(&name, action),
            Form::DropTsConfig { names, if_exists, cascade } => {
                return self.configs_dropped(&names, if_exists, cascade)
            }
            Form::CreateStatistics(s) => return self.statistics_made(s),
            Form::CreateAggregate(a) => return self.aggregate_made(a),
            Form::CreateOperator(o) => return self.operator_made(o),
            Form::DropOperators { names, if_exists, cascade } => {
                return self.operators_dropped(&names, if_exists, cascade)
            }
            Form::AlterStatistics { name, if_exists, action } => {
                return self.statistics_altered(&name, if_exists, action)
            }
            Form::DropStatistics { names, if_exists, cascade } => {
                return self.statistics_dropped(&names, if_exists, cascade)
            }
            Form::CreateWrapper(w) => return self.wrapper_made(w),
            Form::AlterWrapper { name, action } => return self.wrapper_altered(&name, action),
            Form::DropWrapper { names, if_exists, cascade } => {
                return self.wrapper_dropped(&names, if_exists, cascade)
            }
            Form::CreateServer(s) => return self.server_made(s),
            Form::AlterServer { name, action } => return self.server_altered(&name, action),
            Form::DropServer { names, if_exists, cascade } => {
                return self.server_dropped(&names, if_exists, cascade)
            }
            Form::CreateMapping(m) => return self.mapping_made(m),
            Form::AlterMapping(m) => return self.mapping_altered(m),
            Form::DropMapping(m) => return self.mapping_dropped(m),
            Form::CreatePublication(p) => return self.publication_made(p),
            Form::AlterPublication { name, action } => return self.publication_altered(&name, action),
            Form::DropPublication { names, if_exists, cascade } => {
                return self.publication_dropped(&names, if_exists, cascade)
            }
            Form::DropPolicy {
                name,
                table,
                if_exists,
                cascade,
            } => return self.policy_dropped(&name, &table, if_exists, cascade),
            Form::RenamePolicy { name, table, to } => return self.policy_renamed(&name, &table, &to),
            Form::RenameViewColumn {
                name,
                if_exists,
                from,
                to,
            } => {
                let key = self.relation_key(&name);
                match self.views.iter().position(|v| v.name == key) {
                    Some(at) => self.rename_view_column(at, &from, &to)?,
                    None if if_exists => notices.push(format!(
                        "relation \"{}\" does not exist, skipping",
                        bare(&name)
                    )),
                    None => return Err(Error::new(format!("relation \"{name}\" does not exist"))),
                }
            }
            Form::RenameView {
                name,
                if_exists,
                to,
            } => return self.altered_relation(&name, if_exists, 'v', IndexAction::Rename(to)),
            Form::RenameSequence {
                name,
                if_exists,
                to,
            } => return self.altered_relation(&name, if_exists, 'S', IndexAction::Rename(to)),
            Form::Comment { target, text } => {
                let (objoid, classoid, column) = self.commented(&target)?;
                self.described.retain(|d| {
                    !(d.objoid == objoid && d.classoid == classoid && d.column == column)
                });
                // An empty text removes the description, as NULL does.
                if let Some(text) = text.filter(|t| !t.is_empty()) {
                    self.described.push(Description {
                        objoid,
                        classoid,
                        column,
                        text,
                    });
                }
            }
            Form::CreateType(t) => {
                if self.type_named(&t.name) {
                    return Err(type_taken(&t.name));
                }
                if let TypeKind::Enum { labels } = &t.kind {
                    if let Some(l) = labels.iter().find(|l| l.len() > NAMEDATALEN - 1) {
                        return Err(Error::new(format!(
                            "{}: invalid enum label \"{l}\": labels must be {} bytes or less",
                            t.name,
                            NAMEDATALEN - 1
                        )));
                    }
                }
                if let TypeKind::Range(r) = &t.kind {
                    if self.type_named(&r.multirange) {
                        return Err(type_taken(&r.multirange));
                    }
                    if let Some(k) = &r.collation {
                        self.collation_exists(k)?;
                    }
                }
                if let TypeKind::Composite { fields } = &t.kind {
                    for f in fields {
                        own_rows(&format!("{}.{}", t.name, f.0), &f.1)?;
                    }
                    for k in fields.iter().filter_map(|f| f.2.as_ref()) {
                        self.collation_exists(k)?;
                    }
                }
                self.types.push(t);
            }
            Form::AlterType(name, change) => {
                if matches!(change, AlterType::Attributes(_) | AlterType::RenameAttribute { .. }) {
                    return self.composite_altered(&name, change);
                }
                let key = self.type_key(&name);
                let t = self
                    .types
                    .iter_mut()
                    .find(|t| t.name == key)
                    .ok_or_else(|| Error::new(format!("type \"{name}\" does not exist")))?;
                let TypeKind::Enum { labels } = &mut t.kind else {
                    return Err(Error::new(format!("{name} is not an enum")));
                };
                let was = crate::composed::type_of(crate::composed::Composed::Enum {
                    name: key.clone(),
                    labels: labels.clone(),
                });
                match change {
                    AlterType::AddValue {
                        label,
                        if_not_exists,
                        beside,
                    } => {
                        if labels.contains(&label) {
                            if if_not_exists {
                                notices.push(format!(
                                    "enum label \"{label}\" already exists, skipping"
                                ));
                                return Ok(notices);
                            }
                            return Err(Error::new(format!(
                                "enum label \"{label}\" already exists"
                            )));
                        }
                        if label.len() > NAMEDATALEN - 1 {
                            return Err(Error::new(format!("invalid enum label \"{label}\"")));
                        }
                        let at = match beside {
                            None => labels.len(),
                            Some((before, other)) => {
                                let i =
                                    labels.iter().position(|l| *l == other).ok_or_else(|| {
                                        Error::new(format!(
                                            "\"{other}\" is not an existing enum label"
                                        ))
                                    })?;
                                if before {
                                    i
                                } else {
                                    i + 1
                                }
                            }
                        };
                        labels.insert(at, label);
                    }
                    AlterType::Attributes(_) | AlterType::RenameAttribute { .. } => unreachable!(),
                    AlterType::RenameValue { from, to } => {
                        if labels.contains(&to) {
                            return Err(Error::new(format!("enum label \"{to}\" already exists")));
                        }
                        let i = labels.iter().position(|l| *l == from).ok_or_else(|| {
                            Error::new(format!("\"{from}\" is not an existing enum label"))
                        })?;
                        let enum_name = crate::oids::full(&key);
                        self.renamed.push((
                            crate::oids::Object::Label(enum_name.clone(), from.clone()),
                            crate::oids::Object::Label(enum_name, to.clone()),
                        ));
                        labels[i] = to;
                    }
                }
                // Every column of the enum, or of a type holding it, takes its labels as they now stand.
                let now = crate::composed::type_of(crate::composed::Composed::Enum {
                    name: key.clone(),
                    labels: labels.clone(),
                });
                for t in &mut self.tables {
                    for c in &mut t.columns {
                        c.ty = crate::composed::replace(c.ty, was, now);
                    }
                }
            }
            Form::CreateDomain(mut d) => {
                own_rows(&format!("domain {}", d.name), &d.base)?;
                // Its DEFAULT and CHECKs with their names fixed as it is made.
                let over = Over {
                    value: d.base_type,
                    ..Over::default()
                };
                if let Some(e) = &mut d.default {
                    self.pin(e);
                    d.default_path = self.path.clone();
                }
                for k in &mut d.checks {
                    self.pin_over(&mut k.check, &over);
                }
                if self.type_named(&d.name) {
                    return Err(type_taken(&d.name));
                }
                if let Some(k) = &d.collation {
                    self.collation_exists(k)?;
                }
                let schema = schema_of(&d.name).to_string();
                let domain = bare(&d.name).to_string();
                let mut used: Vec<String> = Vec::new();
                for k in &mut d.checks {
                    if k.name.is_empty() {
                        k.name = choose(&domain, None, "check", &|n| {
                            self.constraint(&schema, n) || used.iter().any(|u| u == n)
                        });
                    } else if used.contains(&k.name) {
                        return Err(Error::new(format!(
                            "constraint \"{}\" for domain \"{}\" already exists",
                            k.name, d.name
                        )));
                    }
                    used.push(k.name.clone());
                }
                for n in used {
                    self.push_check_name(qualified(&schema, &n));
                }
                self.domains.push(d);
            }
            Form::AlterDomain(name, mut change) => {
                let path = self.path.clone();
                let over = Over {
                    value: self.domains.iter().find(|d| d.name == name).and_then(|d| d.base_type),
                    ..Over::default()
                };
                if let AlterDomain::SetDefault(e) | AlterDomain::AddCheck { check: e, .. } = &mut change {
                    self.pin_over(e, &over);
                }
                let schema = schema_of(&name).to_string();
                let domain = bare(&name).to_string();
                let taken: Vec<String> = self.check_names.clone();
                let tables_taken = |n: &str| {
                    taken.contains(&qualified(&schema, n))
                        || self.tables.iter().any(|t| {
                            schema_of(&t.name) == schema
                                && t.primary
                                    .iter()
                                    .chain(t.uniques.iter())
                                    .any(|k| k.name == n)
                        })
                };
                let chosen = choose(&domain, None, "check", &tables_taken);
                let d = self
                    .domains
                    .iter_mut()
                    .find(|d| d.name == name)
                    .ok_or_else(|| Error::new(format!("type \"{name}\" does not exist")))?;
                match change {
                    AlterDomain::SetDefault(e) => {
                        d.default = Some(e);
                        d.default_path = path;
                    }
                    AlterDomain::DropDefault => d.default = None,
                    AlterDomain::SetNotNull => d.not_null = true,
                    AlterDomain::DropNotNull => {
                        d.not_null = false;
                        d.not_null_name = None;
                    }
                    AlterDomain::AddNotNull { name: n } => {
                        d.not_null = true;
                        d.not_null_name = n;
                    }
                    AlterDomain::AddCheck {
                        name: n,
                        check,
                        valid,
                    } => {
                        let n = match n {
                            Some(n) => {
                                if d.checks.iter().any(|k| k.name == n) {
                                    return Err(Error::new(format!(
                                        "constraint \"{n}\" for domain \"{name}\" already exists"
                                    )));
                                }
                                n
                            }
                            None => chosen,
                        };
                        self.push_check_name(qualified(&schema, &n));
                        let d = self.domains.iter_mut().find(|d| d.name == name).unwrap();
                        d.checks.push(DomainCheck {
                            name: n,
                            check,
                            valid,
                        });
                    }
                    AlterDomain::DropConstraint { name: n, if_exists } => {
                        match d.checks.iter().position(|k| k.name == n) {
                            Some(i) => {
                                d.checks.remove(i);
                                let q = qualified(&schema, &n);
                                let before = self.check_names.len();
                                self.check_names.retain(|x| *x != q);
                                for _ in self.check_names.len()..before {
                                    count_out(&mut self.check_named, &q);
                                }
                            }
                            None if d.not_null_name.as_deref() == Some(n.as_str()) => {
                                d.not_null = false;
                                d.not_null_name = None;
                            }
                            None if if_exists => notices.push(format!(
                                "constraint \"{n}\" of domain \"{name}\" does not exist, skipping"
                            )),
                            None => {
                                return Err(Error::new(format!(
                                    "constraint \"{n}\" of domain \"{name}\" does not exist"
                                )))
                            }
                        }
                    }
                    AlterDomain::RenameConstraint { from, to } => {
                        if d.checks.iter().any(|k| k.name == to) {
                            return Err(Error::new(format!(
                                "constraint \"{to}\" for domain \"{name}\" already exists"
                            )));
                        }
                        let k = d
                            .checks
                            .iter_mut()
                            .find(|k| k.name == from)
                            .ok_or_else(|| {
                                Error::new(format!(
                                    "constraint \"{from}\" of domain \"{name}\" does not exist"
                                ))
                            })?;
                        k.name = to.clone();
                        let q = qualified(&schema, &from);
                        for x in &mut self.check_names {
                            if *x == q {
                                count_out(&mut self.check_named, &q);
                                *x = qualified(&schema, &to);
                                count_in(&mut self.check_named, x.clone());
                            }
                        }
                        let domain_name = crate::oids::full(&name);
                        self.renamed.push((
                            crate::oids::Object::Constraint(domain_name.clone(), from.clone()),
                            crate::oids::Object::Constraint(domain_name, to.clone()),
                        ));
                    }
                    AlterDomain::ValidateConstraint(n) => {
                        let k = d.checks.iter_mut().find(|k| k.name == n).ok_or_else(|| {
                            Error::new(format!(
                                "constraint \"{n}\" of domain \"{name}\" does not exist"
                            ))
                        })?;
                        k.valid = true;
                    }
                }
            }
            Form::CreateSequence {
                mut sequence,
                if_not_exists,
                options,
            } => {
                if self.relation(schema_of(&sequence.name), bare(&sequence.name))
                    || self.composite_named(&sequence.name)
                {
                    if if_not_exists {
                        notices.push(format!(
                            "relation \"{}\" already exists, skipping",
                            bare(&sequence.name)
                        ));
                        return Ok(notices);
                    }
                    return Err(Error::new(format!(
                        "relation \"{}\" already exists",
                        bare(&sequence.name)
                    )));
                }
                if self.type_named(&sequence.name) {
                    return Err(row_type_taken(&sequence.name));
                }
                sequence.owned_by = self.owner(&sequence.name, &options, None)?;
                self.push_sequence(sequence);
            }
            Form::AlterSequence {
                name,
                if_exists,
                options,
            } => {
                let key = self.relation_key(&name);
                let owned = self
                    .sequences
                    .iter()
                    .find(|s| s.name == key)
                    .map(|s| s.owned_by.clone());
                let Some(owned) = owned else {
                    if if_exists {
                        notices.push(format!("relation \"{name}\" does not exist, skipping"));
                        return Ok(notices);
                    }
                    return Err(Error::new(format!("relation \"{name}\" does not exist")));
                };
                let owned_by = self.owner(&key, &options, owned)?;
                let s = self.sequence_mut(&name).unwrap();
                s.alter(&options)?;
                s.owned_by = owned_by;
            }
            Form::CreateCollation {
                collation,
                if_not_exists,
            } => {
                if self.collations.iter().any(|c| c.name == collation.name) {
                    // A libc collation is the database encoding's, and said so.
                    let encoding = match collation.provider.as_str() {
                        "icu" | "builtin" => "",
                        _ => " for encoding \"UTF8\"",
                    };
                    if if_not_exists {
                        notices.push(format!(
                            "collation \"{}\"{encoding} already exists, skipping",
                            collation.name
                        ));
                        return Ok(notices);
                    }
                    return Err(Error::coded(
                        "42710",
                        format!("collation \"{}\"{encoding} already exists", collation.name),
                    ));
                }
                let mut collation = collation;
                if !self.kept {
                    notices.extend(made_collation(&mut collation, &self.collations)?);
                }
                self.collations.push(collation);
            }
            Form::CreateSchema {
                name,
                if_not_exists,
            } => {
                // The session's TEMP schema alone, which its TEMP file is made of.
                if name.starts_with("pg_") && crate::path::temp().as_deref() != Some(name.as_str()) {
                    return Err(Error::new(format!(
                        "unacceptable schema name \"{name}\"\nDETAIL:  The prefix \"pg_\" is \
                         reserved for system schemas."
                    )));
                }
                if self.schema_stands(&name) {
                    if if_not_exists {
                        notices.push(format!("schema \"{name}\" already exists, skipping"));
                        return Ok(notices);
                    }
                    return Err(Error::new(format!("schema \"{name}\" already exists")));
                }
                if let Some(made) = &self.schema {
                    let own = self.own.as_deref().unwrap_or(made);
                    return Err(second_schema("CREATE SCHEMA", &name, own, &name));
                }
                self.schema = Some(name);
            }
            Form::DropRelations {
                kind,
                names,
                if_exists,
                cascade,
            } => return self.drop_relations(kind, &names, if_exists, cascade),
            Form::DropTypes {
                domain,
                names,
                if_exists,
                cascade,
            } => return self.drop_types(domain, &names, if_exists, cascade),
            Form::DropFunctions {
                what,
                names,
                if_exists,
                cascade,
            } => return self.drop_functions(what, &names, if_exists, cascade),
            Form::DropCollations {
                names,
                if_exists,
                cascade,
            } => return self.drop_collations(&names, if_exists, cascade),
            Form::AlterRoutine {
                what,
                routine,
                settings,
            } => notices.extend(self.routine_configured(what, &routine, &settings)?),
        }
        Ok(notices)
    }

    /// What a relation a new function's body names finds as CREATE FUNCTION reads the body, its
    /// parts folded: its kind, as `relation_kind` gives it, by its schema or along the search path;
    /// `?` where it lies where the DDL does not see (the session's TEMP schema, a snail opened
    /// beside, information_schema); none where nothing of that name stands.
    fn relation_finder(&self) -> crate::read::own::Finder {
        use crate::oids::full;
        let mut kinds: Vec<(String, char)> = Vec::new();
        kinds.extend(self.materialized.iter().map(|m| (full(&m.view.name), 'm')));
        kinds.extend(self.tables.iter().map(|t| (full(&t.name), 'r')));
        kinds.extend(self.views.iter().map(|v| (full(&v.name), 'v')));
        kinds.extend(self.sequences.iter().map(|s| (full(&s.name), 'S')));
        for t in &self.tables {
            let schema = crate::path::parts(&t.name).0.to_string();
            kinds.extend(t.keys().map(|k| (format!("{schema}.{}", k.name), 'i')));
        }
        kinds.extend(
            (self.types.iter())
                .filter(|t| matches!(t.kind, TypeKind::Composite { .. }))
                .map(|t| (full(&t.name), 'c')),
        );
        let release: Vec<String> = crate::pgcatalog::built_in("pg_class", self.release)
            .iter()
            .filter(|r| r.get("relnamespace").cloned().flatten().as_deref() == Some("11"))
            .filter_map(|r| r.get("relname").cloned().flatten())
            .collect();
        let path = crate::path::searched(|s| self.schema_stands(s) || is_beside(s));
        std::rc::Rc::new(move |parts: &[String]| {
            let unseen = |s: &str| {
                s == "information_schema" || s == "pg_temp" || crate::path::is_temp(s) || is_beside(s)
            };
            let kind = |s: &str, n: &str| match s {
                "pg_catalog" => release.iter().any(|r| r == n).then_some('r'),
                _ if unseen(s) => Some('?'),
                _ => {
                    let key = format!("{s}.{n}");
                    kinds.iter().find(|(k, _)| *k == key).map(|&(_, c)| c)
                }
            };
            match parts {
                [n] => path.iter().find_map(|s| kind(s, n)),
                [s, n] => kind(s, n),
                _ => Some('?'),
            }
        })
    }

    /// One of pg_catalog's relations of that name, as the release's catalog holds it: its OID and
    /// its kind.
    fn built_in_relation(&self, name: &str) -> Option<(u32, char)> {
        crate::pgcatalog::built_in("pg_class", self.release)
            .iter()
            .find(|r| {
                r.get("relnamespace").cloned().flatten().as_deref() == Some("11")
                    && r.get("relname").cloned().flatten().as_deref() == Some(name)
            })
            .and_then(|r| {
                let oid = r.get("oid").cloned().flatten()?.parse().ok()?;
                Some((oid, r.get("relkind").cloned().flatten()?.chars().next()?))
            })
    }

    /// The kind of the file's relation of that name in that schema, as pg_class's relkind gives it.
    fn relation_kind(&self, schema: &str, own: &str) -> Option<char> {
        use crate::oids::full;
        let name = format!("{schema}.{own}");
        if self.materialized.iter().any(|m| full(&m.view.name) == name) {
            return Some('m');
        }
        if self.tables.iter().any(|t| full(&t.name) == name) {
            return Some('r');
        }
        if self.views.iter().any(|v| full(&v.name) == name) {
            return Some('v');
        }
        if self.sequences.iter().any(|x| full(&x.name) == name) {
            return Some('S');
        }
        if self
            .tables
            .iter()
            .any(|t| crate::path::parts(&t.name).0 == schema && t.keys().any(|k| k.name == own))
        {
            return Some('i');
        }
        self.types
            .iter()
            .any(|t| full(&t.name) == name && matches!(t.kind, TypeKind::Composite { .. }))
            .then_some('c')
    }

    fn alter_index(
        &mut self,
        name: &str,
        if_exists: bool,
        action: IndexAction,
    ) -> Result<Vec<String>> {
        self.altered_relation(name, if_exists, 'i', action)
    }

    /// ALTER INDEX (`kind` 'i') or ALTER VIEW (`kind` 'v') of the relation a name finds as the
    /// search path finds it, in 18.6's words where it finds none or one of another kind: RENAME TO
    /// of an index or a view, whichever names it; SET TABLESPACE, SET and RESET of an index alone.
    /// PostgreSQL's own relations are the release's, which the file carries and does not change; a
    /// table and a sequence are renamed by ALTER TABLE and ALTER SEQUENCE, which read no RENAME.
    fn altered_relation(
        &mut self,
        name: &str,
        if_exists: bool,
        kind: char,
        action: IndexAction,
    ) -> Result<Vec<String>> {
        let word = match kind {
            'v' => "VIEW",
            'S' => "SEQUENCE",
            _ => "INDEX",
        };
        let (schema, own) = match name.rsplit_once('.') {
            Some((s, n)) => (Some(s.to_string()), n.to_string()),
            None => (None, name.to_string()),
        };
        if schema.as_deref().is_none_or(|s| s == "pg_catalog") {
            if let Some((oid, _)) = self.built_in_relation(&own) {
                return Err(Error::new(match oid < 12000 {
                    true => format!("permission denied: \"{own}\" is a system catalog"),
                    false => format!(
                        "ALTER {word} pg_catalog.{own} is refused: PostgreSQL's own relations are \
                         the release's, which a snail carries beside its file, not objects its DDL \
                         made"
                    ),
                }));
            }
        }
        if schema.as_deref() == Some("information_schema") {
            return Err(Error::new(format!(
                "ALTER {word} of information_schema's is refused: its relations are the release's \
                 own, which a snail carries beside its file, not objects its DDL made"
            )));
        }
        let mut notices = Vec::new();
        let s = schema.clone().unwrap_or_else(|| self.relation_schema(&own));
        let found = match self.schema_stands(&s) {
            true => self.relation_kind(&s, &own),
            false if !if_exists => {
                return Err(Error::new(format!("schema \"{s}\" does not exist")))
            }
            false => None,
        };
        let Some(found) = found else {
            if if_exists {
                notices.push(format!("relation \"{own}\" does not exist, skipping"));
                return Ok(notices);
            }
            return Err(Error::new(format!("relation \"{name}\" does not exist")));
        };
        let rename = matches!(action, IndexAction::Rename(_));
        if kind == 'v' && found != 'v' {
            return Err(Error::coded("42809", format!("\"{own}\" is not a view")));
        }
        if kind == 'S' && found != 'S' {
            return Err(Error::coded("42809", format!("\"{own}\" is not a sequence")));
        }
        if found == 'c' {
            return Err(Error::coded(
                "42809",
                format!("\"{own}\" is a composite type\nHINT:  Use ALTER TYPE instead."),
            ));
        }
        if !rename && found != 'i' {
            return Err(Error::coded("42809", format!("\"{own}\" is not an index")));
        }
        match action {
            IndexAction::Rename(to) => match found {
                'i' => self.rename_index(&s, &own, &to)?,
                'v' => self.rename_view(&s, &own, &to)?,
                'S' => self.rename_sequence(&s, &own, &to)?,
                _ => {
                    return Err(Error::new(format!(
                        "ALTER {word} {name} RENAME TO {to}: \"{own}\" is a table, renamed by ALTER \
                         TABLE, whose RENAME is not read"
                    )))
                }
            },
            IndexAction::Tablespace(t) => tablespace(&t)?,
            IndexAction::Attach(child) => self.index_attached(&s, &own, &child)?,
            IndexAction::Set(set) => {
                let key = self.index_mut(&s, &own).expect("an index of the draft");
                let method = key.method;
                let mut given: Vec<(String, String)> = Vec::new();
                for (k, v) in set {
                    let v = v.unwrap_or_else(|| "true".to_string());
                    if given.iter().any(|(x, _)| *x == k) {
                        return Err(Error::coded(
                            "22023",
                            format!("parameter \"{k}\" specified more than once"),
                        ));
                    }
                    let v = crate::methods::storage_param(method, &k, &format!("'{}'", v.replace('\'', "''")))?;
                    given.push((k, v));
                }
                key.options.retain(|(k, _)| !given.iter().any(|(x, _)| x == k));
                key.options.extend(given);
            }
            IndexAction::Reset(names) => {
                let key = self.index_mut(&s, &own).expect("an index of the draft");
                key.options.retain(|(k, _)| !names.contains(k));
            }
        }
        Ok(notices)
    }

    /// The index of a schema's tables by its own name.
    fn index_mut(&mut self, schema: &str, own: &str) -> Option<&mut Keyed> {
        self.tables
            .iter_mut()
            .filter(|t| crate::path::parts(&t.name).0 == schema)
            .flat_map(|t| {
                t.primary
                    .iter_mut()
                    .chain(t.uniques.iter_mut())
                    .chain(t.indexes.iter_mut())
            })
            .find(|k| k.name == own)
    }

    /// ALTER INDEX … RENAME TO: the index renamed in its schema, refused where the schema holds a
    /// relation of the name; the constraint it stands for renamed with it, refused where its table
    /// holds another of the name; its table's CLUSTER ON and each foreign key referencing it
    /// following it, its OIDs kept.
    fn rename_index(&mut self, schema: &str, own: &str, to: &str) -> Result<()> {
        use crate::oids::{full, trigger, Object as O};
        let schema = in_schema(schema, "").0;
        let schema = schema.as_str();
        if self.relation_kind(schema, to).is_some() {
            return Err(Error::coded("42P07", format!("relation \"{to}\" already exists")));
        }
        let at = self
            .tables
            .iter()
            .position(|t| crate::path::parts(&t.name).0 == schema && t.keys().any(|k| k.name == own))
            .expect("the index's table");
        let table = self.tables[at].name.clone();
        let t = &mut self.tables[at];
        let key = t
            .primary
            .iter_mut()
            .chain(t.uniques.iter_mut())
            .chain(t.indexes.iter_mut())
            .find(|k| k.name == own)
            .expect("the index");
        let constraint = key.constraint.is_some() || key.exclusion.is_some();
        let deferrable = key.constraint.as_ref().is_some_and(|c| c.deferrable)
            || key.exclusion.as_ref().is_some_and(|x| x.deferrable);
        let taken = |t: &Declared| {
            t.checks.iter().any(|c| c.name == to)
                || t.foreign_keys.iter().any(|k| k.name == to)
                || t.keys().any(|k| k.name == to)
        };
        if constraint && taken(t) {
            return Err(Error::new(format!(
                "constraint \"{to}\" for relation \"{}\" already exists",
                bare(&table)
            )));
        }
        let t = &mut self.tables[at];
        for k in t
            .primary
            .iter_mut()
            .chain(t.uniques.iter_mut())
            .chain(t.indexes.iter_mut())
            .filter(|k| k.name == own)
        {
            k.name = to.to_string();
        }
        if t.clustered.as_deref() == Some(own) {
            t.clustered = Some(to.to_string());
        }
        count_out(&mut self.relations, &in_schema(schema, own));
        count_in(&mut self.relations, in_schema(schema, to));
        self.hierarchy.index_renamed(&table, own, to);
        for (_, on, index) in &mut self.strands_at {
            if *on == table && *index == own {
                *index = to.to_string();
            }
        }
        for c in &mut self.tables {
            for k in c.foreign_keys.iter_mut().filter(|k| k.parent == table && k.key == own) {
                k.key = to.to_string();
            }
        }
        let class = |n: &str| O::Class(format!("{schema}.{n}"));
        self.renamed.push((class(own), class(to)));
        if constraint {
            let t = full(&table);
            self.renamed.push((
                O::Constraint(t.clone(), own.to_string()),
                O::Constraint(t.clone(), to.to_string()),
            ));
            if deferrable {
                self.renamed.push((
                    O::Trigger(t.clone(), own.to_string(), trigger::RECHECK),
                    O::Trigger(t, to.to_string(), trigger::RECHECK),
                ));
            }
        }
        Ok(())
    }

    /// ALTER SEQUENCE … RENAME TO, or ALTER TABLE or ALTER INDEX naming a sequence: the sequence
    /// renamed in its schema, refused where the schema holds a relation of the name; each identity
    /// drawing on it, and each DEFAULT, view and body in SQL's own words naming it, by name or as a
    /// regclass, following it, as PostgreSQL's parse trees hold it by its OID; its OID kept. A body
    /// quoted as a string keeps the old name, as PostgreSQL's does.
    fn rename_sequence(&mut self, schema: &str, own: &str, to: &str) -> Result<()> {
        use crate::oids::Object as O;
        if self.relation_kind(schema, to).is_some() {
            return Err(Error::coded("42P07", format!("relation \"{to}\" already exists")));
        }
        let (from_key, to_key) = (crate::path::key(schema, own), crate::path::key(schema, to));
        for s in self.sequences.iter_mut().filter(|s| s.name == from_key) {
            s.name = to_key.clone();
        }
        count_out(&mut self.relations, &in_schema(schema, own));
        count_in(&mut self.relations, in_schema(schema, to));
        let renamed = crate::pinned::Renamed {
            schema,
            from: own,
            to,
        };
        for t in &mut self.tables {
            for c in &mut t.columns {
                if let Some(i) = c.identity.as_mut().filter(|i| i.sequence == from_key) {
                    i.sequence = to_key.clone();
                }
                if let Some(d) = c.default.as_mut() {
                    crate::pinned::expr_renamed(&renamed, d);
                }
            }
        }
        for v in self.views.iter_mut().chain(self.materialized.iter_mut().map(|m| &mut m.view)) {
            v.query = view_text_renamed(&renamed, &v.query);
        }
        for f in self.functions.iter_mut().filter(|f| f.form != BodyForm::Quoted) {
            crate::pinned::expr_renamed(&renamed, &mut f.body);
            f.statement = crate::pinned::text_renamed(&renamed, &f.statement);
        }
        let (old, new) = (format!("{schema}.{own}"), format!("{schema}.{to}"));
        self.renamed.push((O::Class(old), O::Class(new)));
        Ok(())
    }

    /// ALTER VIEW … RENAME TO, or ALTER INDEX naming a view: the view renamed in its schema with its
    /// row type and that type's array, refused where the schema holds a relation or a type of the
    /// name; every view and body in SQL's own words that reads it reading it by its new name, a
    /// column each qualifies by the old name among them, as PostgreSQL's parse trees hold it by its
    /// OID; its OIDs kept.
    fn rename_view(&mut self, schema: &str, own: &str, to: &str) -> Result<()> {
        use crate::oids::{full, Object as O};
        if self.relation_kind(schema, to).is_some() {
            return Err(Error::coded("42P07", format!("relation \"{to}\" already exists")));
        }
        let typed = format!("{schema}.{to}");
        if self.types.iter().any(|t| full(&t.name) == typed)
            || self.domains.iter().any(|d| full(&d.name) == typed)
        {
            return Err(Error::coded("42710", format!("type \"{to}\" already exists")));
        }
        let (from_key, to_key) = (crate::path::key(schema, own), crate::path::key(schema, to));
        for v in self.views.iter_mut().filter(|v| v.name == from_key) {
            v.name = to_key.clone();
        }
        let renamed = crate::pinned::Renamed {
            schema,
            from: own,
            to,
        };
        for v in self.views.iter_mut().chain(self.materialized.iter_mut().map(|m| &mut m.view)) {
            v.query = view_text_renamed(&renamed, &v.query);
        }
        for f in self.functions.iter_mut().filter(|f| f.form != BodyForm::Quoted) {
            crate::pinned::expr_renamed(&renamed, &mut f.body);
            f.statement = crate::pinned::text_renamed(&renamed, &f.statement);
        }
        let (old, new) = (format!("{schema}.{own}"), typed);
        for o in [O::Class as fn(String) -> O, O::Type, O::Array, O::Rule] {
            self.renamed.push((o(old.clone()), o(new.clone())));
        }
        let moved: Vec<(O, O)> = self
            .triggers
            .iter()
            .filter(|x| x.table == from_key)
            .map(|x| {
                let t = |r: &str| O::Trigger(r.to_string(), x.name.clone(), crate::oids::trigger::USER);
                (t(&old), t(&new))
            })
            .collect();
        self.renamed.extend(moved);
        self.triggers_moved(&from_key, &to_key);
        let moved: Vec<(O, O)> = self
            .rules
            .iter()
            .filter(|x| x.table == from_key)
            .map(|x| (O::Rewrite(old.clone(), x.name.clone()), O::Rewrite(new.clone(), x.name.clone())))
            .collect();
        self.renamed.extend(moved);
        let moved: Vec<(O, O)> = self
            .policies
            .iter()
            .filter(|x| x.table == from_key)
            .map(|x| (O::Policy(old.clone(), x.name.clone()), O::Policy(new.clone(), x.name.clone())))
            .collect();
        self.renamed.extend(moved);
        self.rules_followed(&from_key, &to_key, &renamed);
        self.policies_followed(&from_key, &to_key, &renamed);
        self.statistics_followed(&from_key, &to_key, &renamed);
        self.publications_followed(&from_key, &to_key);
        Ok(())
    }

    /// ALTER TABLE … RENAME TO: the table renamed in its schema with its row type and that type's
    /// array, refused where the schema holds a relation or a type of the name; its indexes,
    /// constraints and sequences keeping their names; each foreign key referencing it, each
    /// sequence it owns, and every view and body in SQL's own words that reads it following it, as
    /// PostgreSQL's parse trees hold it by its OID; its OIDs kept.
    fn rename_table(&mut self, name: &str, to: &str) -> Result<()> {
        use crate::oids::{full, Object as O};
        let key = self.table(name).expect("the table renamed").name.clone();
        let (schema, own) = crate::path::parts(&key);
        let (schema, own) = (schema.to_string(), own.to_string());
        if self.relation_kind(&schema, to).is_some() {
            return Err(Error::coded("42P07", format!("relation \"{to}\" already exists")));
        }
        let typed = format!("{schema}.{to}");
        if self.types.iter().any(|t| full(&t.name) == typed)
            || self.domains.iter().any(|d| full(&d.name) == typed)
        {
            return Err(Error::coded("42710", format!("type \"{to}\" already exists")));
        }
        let to_key = crate::path::key(&schema, to);
        let at = self.tables.iter().position(|t| t.name == key).expect("the table renamed");
        self.tables[at].name = to_key.clone();
        // An index's key of the whole row is of the table's row type, which takes the new name,
        // and is written by it.
        let (was, now) = (format!("{}.*", crate::read::calls::quote_ident(&own)), format!("{}.*", crate::read::calls::quote_ident(to)));
        let made = self.whole_row_made(&self.tables[at])?;
        let tb = &mut self.tables[at];
        let typed = hierarchy::row_type(tb);
        for c in tb.columns.iter_mut().filter(|c| keeps_whole_row(c, &key)) {
            c.ty = typed;
            c.generated = Some(Generated { expr: made.clone(), stored: true });
        }
        for k in tb.keys_mut().flat_map(|o| o.keys.iter_mut()).filter(|k| **k == was) {
            *k = now.clone();
        }
        // A key reading the whole row inside an expression reads it by the new name.
        if !tb.own_columns().iter().any(|c| c.name == own) {
            for k in tb.keys_mut().flat_map(|o| o.keys.iter_mut()) {
                *k = crate::hierarchy::row_renamed(k, &key, &to_key);
            }
        }
        self.row_types_followed(&[(full(&key), full(&to_key))]);
        self.inner_whole_rows_kept(at)?;
        self.table_at.remove(&key);
        self.table_at.insert(to_key.clone(), at);
        count_out(&mut self.relations, &in_schema(&schema, &own));
        count_in(&mut self.relations, in_schema(&schema, to));
        for t in &mut self.tables {
            for k in t.foreign_keys.iter_mut().filter(|k| k.parent == key) {
                k.parent = to_key.clone();
            }
        }
        for s in &mut self.sequences {
            if let Some((t, _)) = s.owned_by.as_mut().filter(|(t, _)| *t == key) {
                *t = to_key.clone();
            }
        }
        for (_, on, _) in &mut self.strands_at {
            if *on == key {
                *on = to_key.clone();
            }
        }
        for u in self.unlogged.iter_mut().filter(|u| **u == key) {
            *u = to_key.clone();
        }
        self.hierarchy.renamed(&key, &to_key);
        self.triggers_moved(&key, &to_key);
        let renamed = crate::pinned::Renamed {
            schema: &schema,
            from: &own,
            to,
        };
        self.rules_followed(&key, &to_key, &renamed);
        self.policies_followed(&key, &to_key, &renamed);
        self.statistics_followed(&key, &to_key, &renamed);
        self.publications_followed(&key, &to_key);
        let views = self.views.iter_mut().chain(self.materialized.iter_mut().map(|m| &mut m.view));
        for view in views {
            view.query = view_text_renamed(&renamed, &view.query);
        }
        let bodies = self.functions.iter_mut().filter(|f| f.form != BodyForm::Quoted);
        for function in bodies {
            crate::pinned::expr_renamed(&renamed, &mut function.body);
            function.statement = crate::pinned::text_renamed(&renamed, &function.statement);
        }
        // Every object of the table's keeps its OID under the new name.
        let (old, new) = (full(&key), full(&to_key));
        let moved: Vec<(O, O)> = self
            .oids
            .each()
            .filter_map(|(_, o)| {
                let to = match o {
                    O::Class(n) if *n == old => O::Class(new.clone()),
                    O::Type(n) if *n == old => O::Type(new.clone()),
                    O::Array(n) if *n == old => O::Array(new.clone()),
                    O::Constraint(t, c) if *t == old => O::Constraint(new.clone(), c.clone()),
                    O::Default(t, c) if *t == old => O::Default(new.clone(), c.clone()),
                    O::Trigger(t, c, i) if *t == old => O::Trigger(new.clone(), c.clone(), *i),
                    O::Rewrite(t, r) if *t == old => O::Rewrite(new.clone(), r.clone()),
                    O::Policy(t, p) if *t == old => O::Policy(new.clone(), p.clone()),
                    _ => return None,
                };
                Some((o.clone(), to))
            })
            .collect();
        self.renamed.extend(moved);
        Ok(())
    }

    /// ALTER TABLE … RENAME [COLUMN] a TO b: the column renamed where it stands, its NOT NULL's
    /// name and its DEFAULT's OID kept, and every stored expression that reads it written again by
    /// scope, as 18.6's trees read it by its number: a view's question and a body in SQL's own words
    /// printed again as pg_get_viewdef and pg_get_functiondef print them, each output name kept; a
    /// CHECK, a generation and an index's keys and predicate over the table's own columns; an OWNED
    /// BY and a comment. Refused in 18.6's words: a column of none, a system column, a name standing.
    fn rename_column(&mut self, name: &str, from: &str, to: &str) -> Result<()> {
        use crate::oids::{full, Object as O};
        let t = self.table(name).expect("the table renamed");
        let key = t.name.clone();
        let (schema, own) = (schema_of(&key).to_string(), bare(&key).to_string());
        let Some(place) = t.columns.iter().position(|c| c.name == from) else {
            if crate::oids::SYSTEM_COLUMNS.contains(&from) {
                return Err(Error::coded(
                    "0A000",
                    format!("cannot rename system column \"{from}\""),
                ));
            }
            return Err(Error::coded("42703", format!("column \"{from}\" does not exist")));
        };
        if crate::oids::SYSTEM_COLUMNS.contains(&to) {
            return Err(Error::coded(
                "42701",
                format!("column name \"{to}\" conflicts with a system column name"),
            ));
        }
        if t.columns.iter().any(|c| c.name == to) {
            return Err(Error::coded(
                "42701",
                format!("column \"{to}\" of relation \"{own}\" already exists"),
            ));
        }
        let printed = self.readers_printed(&schema, &own, place, to)?;
        let reprinted = self.rules_printed(&schema, &own, place, to)?;
        let t = self.table_mut(name).expect("the table renamed");
        t.columns[place].name = to.to_string();
        let renamed = |e: &mut Expr| crate::pinned::column_renamed(e, &own, from, to);
        for k in &mut t.checks {
            renamed(&mut k.expr);
        }
        for c in &mut t.columns {
            if let Some(g) = c.generated.as_mut() {
                renamed(&mut g.expr);
            }
        }
        let texts = |s: &str| crate::pinned::column_text_renamed(s, &own, from, to);
        for k in t.primary.iter_mut().chain(t.uniques.iter_mut()).chain(t.indexes.iter_mut()) {
            for x in &mut k.keys {
                *x = texts(x);
            }
            if let Some(p) = k.predicate.as_mut() {
                *p = texts(p);
            }
        }
        if let Some(n) = t.not_null_names.iter_mut().find(|(c, _)| c == from) {
            n.0 = to.to_string();
        }
        let has_default = t.columns[place].default.is_some() || t.columns[place].generated.is_some();
        for s in &mut self.sequences {
            if let Some((_, c)) = s.owned_by.as_mut().filter(|(o, c)| *o == key && c == from) {
                *c = to.to_string();
            }
        }
        let oid = self.oids.of(&O::Class(full(&key)));
        for d in &mut self.described {
            if let (Some(o), Some((c, _))) = (oid, d.column.as_mut()) {
                if d.objoid == o && *c == from {
                    *c = to.to_string();
                }
            }
        }
        if has_default {
            let default = |c: &str| O::Default(full(&key), c.to_string());
            self.renamed.push((default(from), default(to)));
        }
        self.rules_kept(reprinted);
        self.statistics_column_renamed(&key, from, to);
        self.publications_column_renamed(&key, from, to);
        self.trigger_column_renamed(&key, from, to)?;
        self.readers_kept(printed)
    }

    /// The views and bodies in SQL's own words that read the column at place `at` of the relation
    /// `own` of `schema`, each printed as pg_get_viewdef and pg_get_functiondef print it over the
    /// catalog as it stands, the column under the name `to`, every name of the file's by its
    /// schema: each view's place, whether it is a materialized view's, and its print; each body's.
    #[allow(clippy::type_complexity)]
    fn readers_printed(
        &self,
        schema: &str,
        own: &str,
        at: usize,
        to: &str,
    ) -> Result<(Vec<(usize, bool, String)>, Vec<(usize, String)>)> {
        let catalog = Catalog {
            release: self.release,
            ..self.so_far()
        };
        let _path = crate::path::held(Some("pg_catalog"));
        let _own = crate::read::own::holding(&catalog);
        let cat = crate::deparse::cat::Cat::of(&catalog);
        let ns = crate::deparse::query::namespace_oid(&cat, schema);
        let again = |print: &dyn Fn() -> Result<String>| -> Result<Option<String>> {
            let Ok(before) = print() else {
                return Ok(None);
            };
            let after = {
                let _renamed = crate::deparse::viewdef::renaming(own, ns, at, to);
                print()?
            };
            Ok((after != before).then_some(after))
        };
        let mut views = Vec::new();
        for (i, v) in self.views.iter().enumerate() {
            if let Some(text) = again(&|| crate::deparse::viewdef::view_text(&cat, v))? {
                views.push((i, false, text));
            }
        }
        for (i, m) in self.materialized.iter().enumerate() {
            if let Some(text) = again(&|| crate::deparse::viewdef::view_text(&cat, &m.view))? {
                views.push((i, true, text));
            }
        }
        let mut bodies = Vec::new();
        for (i, f) in self.functions.iter().enumerate() {
            if f.form == BodyForm::Quoted {
                continue;
            }
            if let Some(text) = again(&|| crate::deparse::funcs::body_text(&cat, f))? {
                bodies.push((i, text));
            }
        }
        Ok((views, bodies))
    }

    /// What `readers_printed` printed kept, under the path that printed it: each view's question
    /// and each body pinned as CREATE VIEW and CREATE FUNCTION pin theirs.
    #[allow(clippy::type_complexity)]
    fn readers_kept(
        &mut self,
        (views, bodies): (Vec<(usize, bool, String)>, Vec<(usize, String)>),
    ) -> Result<()> {
        let _path = crate::path::held(Some("pg_catalog"));
        for (i, materialized, text) in views {
            let (read, only) = only_read(&text);
            let parsed = crate::read::image::parse_sql(&read)?;
            let [Statement::Query(q)] = parsed.as_slice() else {
                return Err(Error::new(format!(
                    "{text}: a view's question printed again is no question"
                )));
            };
            let query = self.pinned_query(q);
            let v = match materialized {
                true => &mut self.materialized[i].view,
                false => &mut self.views[i],
            };
            v.query = only_kept(&query, &only);
        }
        let relations = self.relations_read();
        for (i, text) in bodies {
            let mut f = self.functions[i].clone();
            let (statement, selected) = match (f.form, returned(&f.statement)) {
                (BodyForm::Return, _) => (text.clone(), format!("SELECT {text}")),
                (_, Some(_)) => (format!("RETURN {text}"), format!("SELECT {text}")),
                _ => (text.clone(), text),
            };
            f.body = match crate::read::own::result_fields(&f.outputs, f.returns).len() {
                0 => body_expression(&f.name, &selected, f.returns, &relations, true)?,
                n => outputs_body(&f.name, &selected, n, f.returns, f.outputs.is_empty(), &relations, true)?,
            };
            f.statement = statement;
            self.pin_body(&mut f);
            self.functions[i] = f;
        }
        Ok(())
    }

    /// ALTER VIEW … RENAME [COLUMN] a TO b, or ALTER TABLE naming a view: the view's output column
    /// renamed, kept in its column list, and every view and body that reads it printed again as
    /// `rename_column` prints them; refused in 18.6's words where it has no such column, or one of
    /// the new name.
    fn rename_view_column(&mut self, at: usize, from: &str, to: &str) -> Result<()> {
        let key = self.views[at].name.clone();
        let (schema, own) = (schema_of(&key).to_string(), bare(&key).to_string());
        let names: Vec<String> = {
            let catalog = Catalog {
                release: self.release,
                ..self.so_far()
            };
            let _own = crate::read::own::holding(&catalog);
            let cat = crate::deparse::cat::Cat::of(&catalog);
            let (_, cols) = crate::deparse::query::view_query(&cat, &self.views[at])?;
            cols.into_iter().map(|c| c.0).collect()
        };
        let Some(place) = names.iter().position(|n| n == from) else {
            return Err(Error::coded("42703", format!("column \"{from}\" does not exist")));
        };
        if names.iter().any(|n| n == to) {
            return Err(Error::coded(
                "42701",
                format!("column \"{to}\" of relation \"{own}\" already exists"),
            ));
        }
        let printed = self.readers_printed(&schema, &own, place, to)?;
        let reprinted = self.rules_printed(&schema, &own, place, to)?;
        let v = &mut self.views[at];
        let given = v.columns.len();
        if given <= place {
            v.columns.extend(names[given..=place].iter().cloned());
        }
        v.columns[place] = to.to_string();
        self.rules_kept(reprinted);
        self.readers_kept(printed)
    }

    /// DROP TABLE, VIEW, SEQUENCE or INDEX: each relation named, found as PostgreSQL's search path
    /// finds a name with no schema (pg_catalog's own first, then public), refused where it is of
    /// another kind; and under CASCADE every object that depends on one, refused under RESTRICT
    /// where an object depends on one.
    fn drop_relations(
        &mut self,
        kind: Dropped,
        names: &[(Option<String>, String)],
        if_exists: bool,
        cascade: bool,
    ) -> Result<Vec<String>> {
        use crate::oids::Object as O;
        let (word, one) = (kind.word(), kind.one());
        let mut notices = Vec::new();
        let mut named = Vec::new();
        let mut tables = Vec::new();
        let mut indexes: Vec<(String, String)> = Vec::new();
        for (schema, own) in names {
            if schema.as_deref().is_none_or(|s| s == "pg_catalog") {
                if let Some((oid, k)) = self.built_in_relation(own) {
                    return Err(Error::new(match k == kind.relkind() {
                        false => format!("\"{own}\" is not {one}{}", drop_hint(k)),
                        true if oid < 12000 => {
                            format!("permission denied: \"{own}\" is a system catalog")
                        }
                        true => format!(
                            "DROP {} pg_catalog.{own} is refused: PostgreSQL's own relations are \
                             the release's, which a snail carries beside its file, not objects its \
                             DDL made",
                            word.to_uppercase()
                        ),
                    }));
                }
            }
            if schema.as_deref() == Some("information_schema") {
                return Err(Error::new(format!(
                    "DROP {} of information_schema's is refused: its relations are the release's \
                     own, which a snail carries beside its file, not objects its DDL made",
                    word.to_uppercase()
                )));
            }
            let s = schema.clone().unwrap_or_else(|| self.relation_schema(own));
            if schema.is_some() && !self.schema_stands(&s) {
                if !if_exists {
                    return Err(Error::new(format!("schema \"{s}\" does not exist")));
                }
                notices.push(format!("schema \"{s}\" does not exist, skipping"));
                continue;
            }
            match self.relation_kind(&s, own) {
                Some(k) if k == kind.relkind() => {
                    let oid = self.oids.of(&O::Class(format!("{s}.{own}"))).unwrap_or(0);
                    named.push(crate::deparse::depend::Addr::of(
                        crate::deparse::depend::CLASS,
                        oid,
                    ));
                    if kind.relkind() == 'r' {
                        tables.push(crate::path::key(&s, own));
                    }
                    if kind.relkind() == 'i' {
                        indexes.push((s.clone(), own.clone()));
                    }
                }
                Some(k) => {
                    return Err(Error::coded(
                        "42809",
                        format!("\"{own}\" is not {one}{}", drop_hint(k)),
                    ))
                }
                None if if_exists => {
                    notices.push(format!("{word} \"{own}\" does not exist, skipping"))
                }
                None => return Err(Error::new(format!("{word} \"{own}\" does not exist"))),
            }
        }
        named.extend(self.indexes_under_dropped(&indexes)?);
        let (under, cascaded) = self.under_dropped(&tables, cascade)?;
        notices.extend(cascaded);
        for t in under {
            let oid = self.oids.of(&O::Class(crate::oids::full(&t))).unwrap_or(0);
            named.push(crate::deparse::depend::Addr::of(crate::deparse::depend::CLASS, oid));
            tables.push(t);
        }
        let notices = self.dropping(&named, cascade, notices)?;
        for t in &tables {
            self.hierarchy.dropped(t);
        }
        Ok(notices)
    }

    /// DROP TYPE or DROP DOMAIN: each type named, found as a type's name is read (pg_catalog's own
    /// first, then the file's), a DROP DOMAIN's refused where it is no domain; and under CASCADE
    /// every object that depends on one, refused under RESTRICT where an object depends on one.
    /// PostgreSQL's own types, an array and a table's row type are refused as PostgreSQL refuses
    /// them, by what requires them.
    fn drop_types(
        &mut self,
        domain: bool,
        names: &[TypeNamed],
        if_exists: bool,
        cascade: bool,
    ) -> Result<Vec<String>> {
        use crate::oids::{full, Object as O};
        let mut notices = Vec::new();
        let mut named = Vec::new();
        let held = crate::oids::named(std::sync::Arc::new(self.oids.clone()));
        for n in names {
            if let Some(s) = n.schema.as_deref().filter(|s| !self.schema_stands(s)) {
                if !if_exists {
                    return Err(Error::new(format!("schema \"{s}\" does not exist")));
                }
                notices.push(format!("schema \"{s}\" does not exist, skipping"));
                continue;
            }
            let oid = match crate::regs::type_oid(&n.words, self.release) {
                Ok(oid) => oid,
                Err(e) if e.sqlstate() == Some("42704") => {
                    if !if_exists {
                        return Err(Error::new(format!("type \"{}\" does not exist", n.shown)));
                    }
                    notices.push(format!("type \"{}\" does not exist, skipping", n.shown));
                    continue;
                }
                Err(e) => return Err(e),
            };
            let is_domain = self.domains.iter().any(|x| {
                self.oids.of(&O::Type(full(&x.name))) == Some(oid)
            });
            if domain && !is_domain {
                return Err(Error::new(format!("\"{}\" is not a domain", n.shown)));
            }
            named.push(crate::deparse::depend::Addr::of(crate::deparse::depend::TYPE, oid));
        }
        drop(held);
        self.dropping(&named, cascade, notices)
    }

    /// DROP COLLATION: each collation named, found as PostgreSQL's search path finds a name with
    /// no schema, pg_catalog's own first; and under CASCADE every object that depends on one, each
    /// column it collates among them, refused under RESTRICT where an object depends on one.
    /// PostgreSQL's own collations are refused as the system's.
    fn drop_collations(
        &mut self,
        names: &[String],
        if_exists: bool,
        cascade: bool,
    ) -> Result<Vec<String>> {
        use crate::oids::{full, parts, Object as O};
        let mut notices = Vec::new();
        let mut named = Vec::new();
        for n in names {
            let qualified = n.contains('.');
            let f = full(n);
            let (s, own) = parts(&f);
            if !self.schema_stands(s) && qualified {
                if !if_exists {
                    return Err(Error::new(format!("schema \"{s}\" does not exist")));
                }
                notices.push(format!("schema \"{s}\" does not exist, skipping"));
                continue;
            }
            let system = (!qualified || s == "pg_catalog")
                && crate::pgcatalog::built_in("pg_collation", self.release).iter().any(|r| {
                    r.get("collname").cloned().flatten().as_deref() == Some(own)
                        && r.get("collnamespace").cloned().flatten().as_deref() == Some("11")
                });
            if system {
                return Err(Error::coded(
                    "2BP01",
                    format!(
                        "cannot drop collation \"{own}\" because it is required by the database \
                         system"
                    ),
                ));
            }
            match self.oids.of(&O::Collation(f.clone())) {
                Some(oid) => named.push(crate::deparse::depend::Addr::of(
                    crate::deparse::depend::COLLATION,
                    oid,
                )),
                None if if_exists => {
                    notices.push(format!("collation \"{n}\" does not exist, skipping"))
                }
                None => {
                    return Err(Error::coded(
                        "42704",
                        format!("collation \"{n}\" for encoding \"UTF8\" does not exist"),
                    ))
                }
            }
        }
        self.dropping(&named, cascade, notices)
    }

    /// DROP FUNCTION: each function named, found as `routine_found` finds it; and under CASCADE
    /// every object that depends on one, refused under RESTRICT where an object depends on one.
    /// PostgreSQL's own functions are refused as the system's.
    fn drop_functions(
        &mut self,
        what: &str,
        names: &[FunctionNamed],
        if_exists: bool,
        cascade: bool,
    ) -> Result<Vec<String>> {
        let mut notices = Vec::new();
        let mut named = Vec::new();
        for n in names {
            if let Some(oid) = self.routine_found(what, n, if_exists, &mut notices, true)? {
                named.push(crate::deparse::depend::Addr::of(crate::deparse::depend::PROC, oid));
            }
        }
        self.dropping(&named, cascade, notices)
    }

    /// The OID of the routine a DROP or an ALTER of `what` names, found as PostgreSQL's search
    /// path finds a name with no schema (pg_catalog's own first, then the file's): by its
    /// arguments' types where it lists them, else the one function of its name, refused where none
    /// or several bear it; none where IF EXISTS passes over it, with what it says beside `notices`.
    /// A DROP FUNCTION of an aggregate is refused here, `dropped`.
    fn routine_found(
        &self,
        what: &str,
        n: &FunctionNamed,
        if_exists: bool,
        notices: &mut Vec<String>,
        dropped: bool,
    ) -> Result<Option<u32>> {
        use crate::oids::{full, parts, Object as O};
        // What each OID the file gives a function names is: a procedure, or a function; a built-in
        // a function.
        let kind_of = |oid: u32| {
            self.functions
                .iter()
                .find(|g| self.oids.of(&Self::function_object(g)) == Some(oid))
                .map_or('f', |g| g.kind)
        };
        let word = match what {
            "PROCEDURE" => "procedure",
            "ROUTINE" => "routine",
            "AGGREGATE" => "aggregate",
            _ => "function",
        };
        // DROP FUNCTION passes over a procedure, DROP PROCEDURE over anything else.
        let kept = |kind: char| match what {
            "FUNCTION" => kind != 'p',
            "PROCEDURE" => kind == 'p',
            _ => true,
        };
        let qualified = n.name.contains('.');
        // A name with no schema names the file's functions of it in the first schema the path
        // searches that holds one.
        let f = match qualified {
            true => full(&n.name),
            false => crate::path::searched_for_calls(|_| true)
                .iter()
                .filter(|s| *s != "pg_catalog")
                .map(|s| full(&crate::path::key(s, &n.name)))
                .find(|k| self.functions.iter().any(|g| full(&g.name) == *k))
                .unwrap_or_else(|| full(&n.name)),
        };
        let (s, own) = parts(&f);
        if qualified && !self.schema_stands(s) {
            if !if_exists {
                return Err(Error::new(format!("schema \"{s}\" does not exist")));
            }
            notices.push(format!("schema \"{s}\" does not exist, skipping"));
            return Ok(None);
        }
        // pg_catalog's, which the search path finds first; the file's own in its schema.
        let system = !qualified || s == "pg_catalog";
        let file = s != "pg_catalog";
        let oid = match &n.args {
            Some(args) => {
                let mut types = Vec::new();
                for a in args {
                    types.push(self.held(a, "DROP FUNCTION")?.0.pg_name());
                }
                let joined = types.join(",");
                let built_in = system
                    .then(|| {
                        crate::regs::reg_parse(
                            crate::regs::RegKind::Procedure,
                            &format!("pg_catalog.{own}({joined})"),
                            self.release,
                        )
                        .ok()
                    })
                    .flatten();
                let found = built_in.or_else(|| {
                    file.then(|| self.oids.of(&O::Proc(f.clone(), joined.clone())))
                        .flatten()
                });
                // A list written with no mode names a procedure's every parameter too, its
                // OUT ones among them, where the DROP says PROCEDURE or ROUTINE.
                let mut also = None;
                if let (Some(every), "PROCEDURE" | "ROUTINE", true) = (&n.every, what, file) {
                    let mut all = Vec::new();
                    for a in every {
                        all.push(crate::read::own::parameter_type(self.held(a, "DROP PROCEDURE")?.0));
                    }
                    also = self
                        .functions
                        .iter()
                        .filter(|g| full(&g.name) == f && kept(g.kind))
                        .find(|g| every_type(g) == all)
                        .and_then(|g| self.oids.of(&Self::function_object(g)));
                }
                let shown = match (what, types.is_empty()) {
                    ("AGGREGATE", true) => format!("{}(*)", n.name),
                    _ => format!("{}({})", n.name, types.join(", ")),
                };
                let found = match (found, also) {
                    (Some(a), Some(b)) if a != b => {
                        return Err(Error::new(format!(
                            "{} name \"{}\" is not unique",
                            if what == "PROCEDURE" { "procedure" } else { "function" },
                            n.name
                        )))
                    }
                    (a, b) => a.or(b),
                };
                match found {
                    Some(oid) => match (what, kind_of(oid)) {
                        ("FUNCTION", 'p') => {
                            return Err(Error::coded("42809", format!("{shown} is not a function")))
                        }
                        ("PROCEDURE", k) if k != 'p' => {
                            return Err(Error::coded("42809", format!("{shown} is not a procedure")))
                        }
                        ("FUNCTION", 'a') if dropped => {
                            return Err(Error::coded(
                                "42809",
                                format!(
                                    "\"{}\" is an aggregate function\nHINT:  Use DROP \
                                     AGGREGATE to drop aggregate functions.",
                                    n.name
                                ),
                            ))
                        }
                        ("AGGREGATE", k) if k != 'a' => {
                            return Err(Error::coded(
                                "42809",
                                format!("function {shown} is not an aggregate"),
                            ))
                        }
                        _ => oid,
                    },
                    None if if_exists => {
                        let written: Vec<String> = args.iter().map(type_name_written).collect();
                        let written = match (what, written.is_empty()) {
                            ("AGGREGATE", true) => "*".to_string(),
                            _ => written.join(","),
                        };
                        notices.push(format!(
                            "{word} {}({written}) does not exist, skipping",
                            n.name,
                        ));
                        return Ok(None);
                    }
                    None if what == "AGGREGATE" => {
                        return Err(Error::coded("42883", format!("aggregate {shown} does not exist")))
                    }
                    None => {
                        return Err(Error::new(format!(
                            "{} {shown} does not exist",
                            if what == "PROCEDURE" { "procedure" } else { "function" },
                        )))
                    }
                }
            }
            None => {
                let mut found: Vec<u32> = match system && kept('f') {
                    true => self.built_in_function_oids(own),
                    false => Vec::new(),
                };
                if file {
                    found.extend(
                        self.oids
                            .each()
                            .filter(|(_, o)| matches!(o, O::Proc(x, _) if *x == f))
                            .map(|(oid, _)| oid)
                            .filter(|&oid| kept(kind_of(oid))),
                    );
                }
                let one = match what {
                    "PROCEDURE" => "procedure",
                    _ => "function",
                };
                match found.as_slice() {
                    [oid] => *oid,
                    [] if if_exists => {
                        notices.push(format!("{word} {}() does not exist, skipping", n.name));
                        return Ok(None);
                    }
                    [] => {
                        return Err(Error::new(format!(
                            "could not find a {one} named \"{}\"",
                            n.name
                        )))
                    }
                    _ => {
                        return Err(Error::new(format!(
                            "{one} name \"{}\" is not unique\nHINT:  Specify the argument \
                             list to select the {one} unambiguously.",
                            n.name
                        )))
                    }
                }
            }
        };
        Ok(Some(oid))
    }

    /// What a DROP of the objects named takes, as PostgreSQL's dependency walk finds it over
    /// pg_depend's rows, taken out of the draft; with what it says beside `notices`.
    fn dropping(
        &mut self,
        named: &[crate::deparse::depend::Addr],
        cascade: bool,
        mut notices: Vec<String>,
    ) -> Result<Vec<String>> {
        if named.is_empty() {
            return Ok(notices);
        }
        let across = dropped_across(named, cascade)?;
        let catalog = Catalog {
            release: self.release,
            ..self.so_far()
        };
        let dropped = match across {
            Some(d) => d,
            None => crate::cascade::dropped(&catalog, named, cascade)?,
        };
        self.take_out(&catalog, &dropped.taken)?;
        notices.extend(dropped.notice);
        self.indexes_standing();
        Ok(notices)
    }

    /// Whether a view's question or a body names what another snail holds: by the schema of a
    /// snail opened beside, as a round across them writes each name it finds there before the
    /// statement reaches its own snail; in a file's kept statement, by a schema written quoted, as
    /// those names are, that is neither the snail's nor the release's.
    fn names_elsewhere(&self, text: &str) -> bool {
        names_schema(text, |s, quoted| {
            is_beside(s)
                || (self.kept
                    && quoted
                    && self.own.as_deref() != Some(s)
                    && !matches!(s, "pg_catalog" | "information_schema"))
        })
    }

    /// Whether a body in SQL's own words, as a file keeps it, reads a relation by a schema that is
    /// neither the snail's nor the release's: another snail's, written so where a round across
    /// them made it.
    fn reads_elsewhere(&self, f: &Function) -> bool {
        if !self.kept {
            return false;
        }
        let text = match f.form {
            BodyForm::Return => format!("SELECT {}", f.statement),
            _ => f.statement.clone(),
        };
        // The statements before its last among it, a write of another snail's among them.
        let parsed: Vec<_> = std::iter::once(&text)
            .chain(&f.before)
            .filter_map(|t| crate::read::image::parse_sql(t).ok())
            .flatten()
            .collect();
        sqlparser::ast::visit_relations(&parsed, |n| {
            match crate::catalog::object_name(n).rsplit_once('.') {
                Some((s, _))
                    if self.own.as_deref() != Some(s)
                        && !matches!(s, "pg_catalog" | "information_schema") =>
                {
                    std::ops::ControlFlow::Break(())
                }
                _ => std::ops::ControlFlow::Continue(()),
            }
        })
        .is_break()
    }

    /// The objects a statement just read made, each in the snail's schema: the first schema one
    /// lies in is the snail's, and `public` is given up once it is another; an object in any other
    /// schema is refused by name.
    fn one_schema(&mut self, before: Lens, kind: &str, object: &str) -> Result<()> {
        for o in self.objects_since(before, &[]) {
            let s = match &o {
                crate::oids::Object::Namespace(n) => n.clone(),
                o if o.beside_schemas() => continue,
                other => crate::oids::parts(other.name()).0.to_string(),
            };
            if s.starts_with("pg_") {
                continue;
            }
            match self.own.as_deref() {
                None => {
                    if s != "public" {
                        self.oids.drop_public();
                    }
                    self.own = Some(s);
                }
                Some(own) if own == s => {}
                Some(own) => return Err(second_schema(kind, object, own, &s)),
            }
        }
        Ok(())
    }

    /// Whether a schema of that name stands: the one CREATE SCHEMA made, or a file's kept statement
    /// named; or PostgreSQL's own, `public` among them until the snail is another.
    fn schema_stands(&self, name: &str) -> bool {
        self.schema.as_deref() == Some(name)
            || ((name != "public" || !self.oids.public_dropped())
                && self.built_in_schema(name).is_some())
    }

    /// The schema a statement makes its object in, or finds the table it indexes or alters in,
    /// refused where none of that name stands, as PostgreSQL refuses it before it reads the rest:
    /// one no statement made, or `public` dropped where a name has no schema. A file's own kept
    /// statements are read as they were written.
    fn schema_named(&self, kind: &str, object: &str, tokens: &[Token]) -> Result<()> {
        if self.kept {
            return Ok(());
        }
        let w: Vec<&str> = kind.split(' ').collect();
        let temporary = w.iter().any(|k| matches!(*k, "TEMP" | "TEMPORARY"));
        let made = w.first() == Some(&"CREATE")
            && !temporary
            && matches!(
                w.last().copied(),
                Some(
                    "TABLE" | "TYPE" | "DOMAIN" | "SEQUENCE" | "VIEW" | "FUNCTION" | "PROCEDURE"
                        | "COLLATION" | "AGGREGATE"
                )
            );
        let named = if made {
            Some(object.to_string())
        } else if w.first() == Some(&"CREATE") && w.last() == Some(&"INDEX") {
            index_on(&written(tokens))
        } else if kind == "ALTER TABLE" && !alters_if_exists(tokens) {
            Some(object.to_string())
        } else {
            None
        };
        // A snail is one schema: an object made in another is refused by name, whether or not a
        // schema of that name stands.
        if let (true, Some(own), Some(Some((s, _)))) = (
            made,
            self.own.as_deref(),
            named.as_deref().map(|n| n.rsplit_once('.')),
        ) {
            if s != own && !s.starts_with("pg_") {
                return Err(second_schema(kind, object, own, s));
            }
        }
        match named.as_deref().map(|n| n.rsplit_once('.')) {
            Some(Some((s, _))) if !self.schema_stands(s) => {
                Err(Error::new(format!("schema \"{s}\" does not exist")))
            }
            Some(None) if made && !self.schema_stands("public") => {
                Err(Error::new("no schema has been selected to create in"))
            }
            _ => Ok(()),
        }
    }

    /// Refuses a statement whose objects lie in a schema that stands nowhere, as PostgreSQL refuses
    /// it: a name another clause gives an object, a multirange's among them. A file's own kept
    /// statements are read as they were written.
    fn no_schema_implied(&self, before: Lens) -> Result<()> {
        if self.kept {
            return Ok(());
        }
        for o in self.objects_since(before, &[]) {
            let s = match &o {
                crate::oids::Object::Namespace(n) => n.as_str(),
                o if o.beside_schemas() => continue,
                other => crate::oids::parts(other.name()).0,
            };
            if s != "pg_catalog" && !self.schema_stands(s) {
                return Err(Error::new(format!("schema \"{s}\" does not exist")));
            }
        }
        Ok(())
    }

    /// The schema a file's own kept statement named that no statement made: it stands from it on,
    /// as one made, whether or not an object still lies in it.
    fn keep_named_schema(&mut self) {
        if !self.kept || self.schema.is_some() {
            return;
        }
        self.schema = self.oids.each().find_map(|(_, o)| match o {
            crate::oids::Object::Namespace(n) => Some(n.clone()),
            _ => None,
        });
    }

    /// The OID of one of PostgreSQL's own schemas, as the release's catalog holds it.
    fn built_in_schema(&self, name: &str) -> Option<u32> {
        crate::pgcatalog::built_in("pg_namespace", self.release)
            .iter()
            .find(|r| r.get("nspname").cloned().flatten().as_deref() == Some(name))
            .and_then(|r| r.get("oid").cloned().flatten()?.parse().ok())
    }

    /// What a DROP takes, taken out of the draft: each whole object, and each part of an object it
    /// leaves that stands alone (a DEFAULT, a CHECK, a foreign key, an index, a key with its index,
    /// a domain's constraint), and each column of a table it leaves, its place kept. A column of a
    /// view or a composite type it leaves is refused by name.
    fn take_out(&mut self, catalog: &Catalog, taken: &[crate::cascade::Taken]) -> Result<()> {
        use crate::deparse::depend as d;
        use crate::oids::{full, Object as O};
        let whole = |class: u32, oid: u32| {
            taken
                .iter()
                .any(|t| t.addr.class == class && t.addr.oid == oid && t.addr.sub == 0)
        };
        let of_table = |name: &str| catalog.oids.of(&O::Class(name.to_string())).unwrap_or(0);
        let mut tables: Vec<String> = Vec::new();
        let mut sequences: Vec<String> = Vec::new();
        let mut views: Vec<String> = Vec::new();
        let mut types: Vec<String> = Vec::new();
        let mut functions: Vec<(String, String)> = Vec::new();
        let mut collations: Vec<String> = Vec::new();
        let mut triggers: Vec<(String, String)> = Vec::new();
        let mut rules: Vec<(String, String)> = Vec::new();
        let mut policies: Vec<(String, String)> = Vec::new();
        let mut statistics: Vec<String> = Vec::new();
        let mut ts_configs: Vec<String> = Vec::new();
        let mut operators: Vec<(String, String)> = Vec::new();
        let mut publications: Vec<String> = Vec::new();
        let mut published: Vec<(String, String)> = Vec::new();
        let mut published_schemas: Vec<(String, String)> = Vec::new();
        // The parts of objects left standing: (table or domain, name).
        let mut defaults: Vec<(String, String)> = Vec::new();
        let mut constraints: Vec<(String, String)> = Vec::new();
        let mut indexes: Vec<(String, String)> = Vec::new();
        let mut keys: Vec<(String, String)> = Vec::new();
        // The columns of tables left standing: (table, the number the catalog gave it).
        let mut columns: Vec<(String, i32)> = Vec::new();
        // The attributes of composites left standing: (type, the number the catalog gave it).
        let mut attributes: Vec<(String, i32)> = Vec::new();
        for t in taken {
            let Some(o) = catalog.oids.object(t.addr.oid) else {
                continue;
            };
            match (t.addr.class, o) {
                (d::CLASS, O::Class(n)) if t.addr.sub != 0 => {
                    if t.part_of_whole() || whole(d::CLASS, t.addr.oid) {
                        continue;
                    }
                    let composite = self.types.iter().any(|x| {
                        full(&x.name) == *n && matches!(x.kind, TypeKind::Composite { .. })
                    });
                    let what = match self.views.iter().any(|v| full(&v.name) == *n) {
                        true => "view",
                        false if composite => "composite type",
                        false => "table",
                    };
                    if what == "table" && self.tables.iter().any(|x| full(&x.name) == *n) {
                        columns.push((n.clone(), t.addr.sub));
                        continue;
                    }
                    if composite {
                        attributes.push((n.clone(), t.addr.sub));
                        continue;
                    }
                    let column = crate::pgcatalog::file_rows(catalog, "pg_attribute")
                        .iter()
                        .find(|r| {
                            r.get("attrelid").cloned().flatten() == Some(t.addr.oid.to_string())
                                && r.get("attnum").cloned().flatten()
                                    == Some(t.addr.sub.to_string())
                        })
                        .and_then(|r| r.get("attname").cloned().flatten())
                        .unwrap_or_default();
                    let by = match composite {
                        true => "an attribute is dropped by ALTER TYPE … DROP ATTRIBUTE",
                        false => "a column is dropped by ALTER TABLE … DROP COLUMN",
                    };
                    return Err(Error::new(format!(
                        "the drop reaches column {column} of {what} {n}{REACHED}{by}, which the \
                         snail does not write"
                    )));
                }
                (d::CLASS, O::Class(n)) => {
                    if self.tables.iter().any(|x| full(&x.name) == *n) {
                        tables.push(n.clone());
                    } else if self.sequences.iter().any(|x| full(&x.name) == *n) {
                        sequences.push(n.clone());
                    } else if self.views.iter().any(|x| full(&x.name) == *n) {
                        views.push(n.clone());
                    } else if let Some(x) = self.tables.iter().find(|x| {
                        let (s, own) = crate::oids::parts(n);
                        schema_of(&full(&x.name)) == s && x.indexes.iter().any(|k| k.name == own)
                    }) {
                        // An index of a table: with it where the table goes; a key's or an
                        // EXCLUDE's goes with its constraint.
                        let own = crate::oids::parts(n).1.to_string();
                        let k = x.indexes.iter().find(|k| k.name == own).unwrap();
                        if k.exclusion.is_none() && !whole(d::CLASS, of_table(&full(&x.name))) {
                            indexes.push((x.name.clone(), own));
                        }
                    }
                }
                (d::TYPE, O::Type(n)) => {
                    let declared = self.types.iter().any(|x| full(&x.name) == *n)
                        || self.domains.iter().any(|x| full(&x.name) == *n);
                    if declared {
                        types.push(n.clone());
                    }
                }
                (d::PROC, O::Proc(n, args)) => {
                    if self.functions.iter().any(|f| full(&f.name) == *n) {
                        functions.push((n.clone(), args.clone()));
                    }
                }
                (d::COLLATION, O::Collation(n)) => collations.push(n.clone()),
                (d::TRIGGER, O::Trigger(on, n, crate::oids::trigger::USER)) => {
                    triggers.push((on.clone(), n.clone()));
                }
                (d::REWRITE, O::Rewrite(on, n)) => rules.push((on.clone(), n.clone())),
                (d::POLICY, O::Policy(on, n)) => policies.push((on.clone(), n.clone())),
                (d::STATISTIC_EXT, O::StatisticExt(n)) => statistics.push(n.clone()),
                (d::TS_CONFIG, O::TsConfig(n)) => ts_configs.push(n.clone()),
                (d::OPERATOR, O::Operator(n, a)) => operators.push((n.clone(), a.clone())),
                (d::PUBLICATION, O::Publication(n)) => publications.push(n.clone()),
                (d::PUBLICATION_REL, O::PublicationRel(p, t)) => published.push((p.clone(), t.clone())),
                (d::PUBLICATION_NAMESPACE, O::PublicationNamespace(p, s)) => {
                    published_schemas.push((p.clone(), s.clone()))
                }
                (d::CONSTRAINT, O::Constraint(on, n)) => {
                    if let Some(x) = self.tables.iter().find(|x| full(&x.name) == *on) {
                        if whole(d::CLASS, of_table(on)) {
                            continue;
                        }
                        // A constraint trigger's goes with its trigger.
                        let of_trigger = |x: &Trigger| {
                            full(&x.table) == *on && x.constraint.as_ref().is_some_and(|c| c.name == *n)
                        };
                        if self.triggers.iter().any(of_trigger) {
                            continue;
                        }
                        // A key goes with its index.
                        if x.primary.iter().chain(&x.uniques).any(|k| k.name == *n) {
                            keys.push((x.name.clone(), n.clone()));
                            continue;
                        }
                        // An EXCLUDE goes with its index.
                        if x.indexes.iter().any(|k| k.name == *n && k.exclusion.is_some()) {
                            indexes.push((x.name.clone(), n.clone()));
                            continue;
                        }
                        constraints.push((x.name.clone(), n.clone()));
                    } else if let Some(x) = self.domains.iter().find(|x| full(&x.name) == *on) {
                        let oid = catalog.oids.of(&O::Type(full(&x.name))).unwrap_or(0);
                        if !whole(d::TYPE, oid) {
                            constraints.push((x.name.clone(), n.clone()));
                        }
                    }
                }
                (d::ATTRDEF, O::Default(on, c)) if !whole(d::CLASS, of_table(on)) => {
                    if let Some(x) = self.tables.iter().find(|x| full(&x.name) == *on) {
                        defaults.push((x.name.clone(), c.clone()));
                    }
                }
                _ => {}
            }
        }
        // The names of constraints that go, each taken back once from those a schema holds.
        let mut gone: Vec<String> = Vec::new();
        let mut removed_at: Vec<usize> = Vec::new();
        for (i, x) in self.tables.iter().enumerate() {
            if tables.contains(&full(&x.name)) {
                removed_at.push(i);
                let s = schema_of(&x.name);
                gone.extend(x.checks.iter().map(|k| qualified(s, &k.name)));
                gone.extend(x.foreign_keys.iter().map(|k| qualified(s, &k.name)));
            }
        }
        for x in &self.domains {
            if types.contains(&full(&x.name)) {
                let s = schema_of(&x.name);
                gone.extend(x.checks.iter().map(|k| qualified(s, &k.name)));
                gone.extend(x.not_null_name.iter().map(|k| qualified(s, k)));
            }
        }
        for (on, n) in &constraints {
            gone.push(qualified(schema_of(on), n));
            if let Some(x) = self.table_mut(on) {
                x.checks.retain(|k| k.name != *n);
                x.foreign_keys.retain(|k| k.name != *n);
                // A NOT NULL's column holds NULLs again.
                let held = (0..x.columns.len())
                    .find(|&c| x.columns[c].not_null && x.not_null_name(c) == *n);
                if let Some(c) = held {
                    let column = x.columns[c].name.clone();
                    x.columns[c].not_null = false;
                    x.not_null_names.retain(|(y, _)| *y != column);
                }
            } else if let Some(x) = self.domains.iter_mut().find(|x| x.name == *on) {
                x.checks.retain(|k| k.name != *n);
                if x.not_null_name.as_deref() == Some(n.as_str()) {
                    x.not_null = false;
                    x.not_null_name = None;
                }
            }
        }
        for (on, c) in &defaults {
            if let Some(col) = self
                .table_mut(on)
                .and_then(|x| x.columns.iter_mut().find(|y| y.name == *c))
            {
                col.default = None;
            }
        }
        for (on, k) in &indexes {
            if let Some(x) = self.table_mut(on) {
                x.indexes.retain(|y| y.name != *k);
                if x.clustered.as_ref() == Some(k) {
                    x.clustered = None;
                }
            }
        }
        for (on, k) in &keys {
            if let Some(x) = self.table_mut(on) {
                if x.primary.as_ref().is_some_and(|y| y.name == *k) {
                    x.primary = None;
                }
                x.uniques.retain(|y| y.name != *k);
                if x.clustered.as_ref() == Some(k) {
                    x.clustered = None;
                }
            }
        }
        for (on, _) in indexes.iter().chain(&keys) {
            if let Some(x) = self.table_mut(on) {
                unkeyed(x);
            }
        }
        // Each column once what read it is gone, the places past it moved down.
        for (rel, number) in &columns {
            self.drop_column(catalog, rel, *number)?;
        }
        for (ty, number) in &attributes {
            self.attribute_dropped(catalog, ty, *number);
        }
        self.strands_at.retain(|(_, on, k)| {
            !tables.contains(&full(on))
                && !indexes.iter().chain(&keys).any(|(t, i)| t == on && i == k)
        });
        for s in &mut self.strands_at {
            s.0 -= removed_at.iter().filter(|&&r| r < s.0).count();
        }
        self.tables.retain(|x| !tables.contains(&full(&x.name)));
        self.materialized.retain(|m| !tables.contains(&full(&m.view.name)));
        self.sequences.retain(|x| !sequences.contains(&full(&x.name)));
        self.views.retain(|x| !views.contains(&full(&x.name)));
        self.types.retain(|x| !types.contains(&full(&x.name)));
        self.domains.retain(|x| !types.contains(&full(&x.name)));
        self.functions.retain(|f| {
            let args = f.arg_types_named();
            !functions.contains(&(full(&f.name), args.join(",")))
        });
        self.collations.retain(|x| !collations.contains(&full(&x.name)));
        self.triggers.retain(|x| {
            !triggers.contains(&(full(&x.table), x.name.clone()))
                && !tables.contains(&full(&x.table))
                && !views.contains(&full(&x.table))
        });
        self.rules.retain(|x| {
            !rules.contains(&(full(&x.table), x.name.clone()))
                && !tables.contains(&full(&x.table))
                && !views.contains(&full(&x.table))
        });
        self.policies.retain(|x| {
            !policies.contains(&(full(&x.table), x.name.clone())) && !tables.contains(&full(&x.table))
        });
        self.ts_configs.retain(|x| !ts_configs.contains(&x.name));
        // Each operator dropped, in turn, lets go its commutator's commutator and its negator's
        // negator, whatever they name, as RemoveOperatorById does; any other link to it stays on
        // its OID.
        let at = |o: &crate::catalog::Operator| (o.name.clone(), o.args_key());
        for k in &operators {
            let Some(gone) = self.operators.iter().find(|o| at(o) == *k).cloned() else {
                continue;
            };
            for o in &mut self.operators {
                if gone.commutator.as_ref().and_then(|l| l.key()) == Some(&at(o)) {
                    o.commutator = None;
                }
                if gone.negator.as_ref().and_then(|l| l.key()) == Some(&at(o)) {
                    o.negator = None;
                }
            }
        }
        self.operators.retain(|x| !operators.contains(&at(x)));
        for o in &mut self.operators {
            for link in [&mut o.commutator, &mut o.negator] {
                if let Some(k) = link.as_ref().and_then(|l| l.key()).filter(|k| operators.contains(k)) {
                    let oid = catalog.oids.of(&O::Operator(k.0.clone(), k.1.clone())).unwrap_or(0);
                    *link = Some(crate::catalog::Linked::Dropped(oid));
                }
            }
        }
        self.publications.retain(|x| !publications.contains(&x.name));
        for p in &mut self.publications {
            let name = p.name.clone();
            p.tables.retain(|t| !published.contains(&(name.clone(), t.table.clone())) && !tables.contains(&full(&t.table)));
            p.schemas.retain(|s| !published_schemas.contains(&(name.clone(), s.clone())));
        }
        self.statistics
            .retain(|x| !statistics.contains(&x.name) && !tables.contains(&full(&x.table)));
        for q in gone {
            if let Some(i) = self.check_names.iter().position(|x| *x == q) {
                self.check_names.remove(i);
            }
        }
        self.recount();
        Ok(())
    }

    /// A column of a table dropped, its place kept: taken out of the columns the table holds, its
    /// number kept with what pg_attribute held there, every place past it moved down one in the
    /// table's keys and foreign keys and in the foreign keys referencing it, its description gone
    /// with it. Refused by name where anything left still reads it.
    fn drop_column(&mut self, catalog: &Catalog, rel: &str, number: i32) -> Result<()> {
        use crate::oids::full;
        let oid = catalog
            .oids
            .of(&crate::oids::Object::Class(rel.to_string()))
            .unwrap_or(0);
        let rows = {
            let _named = crate::oids::named(catalog.oids.clone());
            crate::pgcatalog::file_rows_read(catalog, "pg_attribute")?
        };
        let row = rows
            .iter()
            .find(|r| {
                r.get("attrelid").cloned().flatten() == Some(oid.to_string())
                    && r.get("attnum").cloned().flatten() == Some(number.to_string())
            })
            .ok_or_else(|| Error::new(format!("{rel}: no column is numbered {number}")))?;
        let fact = |k: &str| r_text(row, k);
        let int = |k: &str| fact(k).parse::<i64>().unwrap_or(0);
        let char_of = |k: &str| fact(k).chars().next().unwrap_or(' ');
        let place = crate::catalog::Dropped::new(
            number as i16,
            int("attlen") as i16,
            fact("attbyval") == "t",
            char_of("attalign"),
            char_of("attstorage"),
            &fact("attcompression"),
            int("attcollation") as u32,
            int("atttypmod") as i32,
            int("attndims") as i16,
        );
        let at = self
            .tables
            .iter()
            .position(|x| full(&x.name) == rel)
            .ok_or_else(|| Error::new(format!("relation \"{rel}\" does not exist")))?;
        let t = &mut self.tables[at];
        let before = t.dropped.iter().filter(|d| i32::from(d.number) < number).count();
        let gone = (number as usize)
            .checked_sub(1 + before)
            .filter(|&c| c < t.columns.len())
            .ok_or_else(|| Error::new(format!("{rel}: no column is numbered {number}")))?;
        let name = t.columns[gone].name.clone();
        t.settings.columns.retain(|s| i32::from(s.number) != number);
        let leaves = |what: &str| {
            Error::new(format!(
                "{rel}: column {name} is dropped, and {what} still reads it"
            ))
        };
        for k in t.primary.iter_mut().chain(t.uniques.iter_mut()).chain(t.indexes.iter_mut()) {
            let reads = k.levels.iter().any(|l| l.column() == gone)
                || k.include.contains(&gone)
                || k.predicate_columns.contains(&gone);
            if reads {
                return Err(leaves(&format!("index {}", k.name)));
            }
            for l in &mut k.levels {
                let (Level::Column(c) | Level::MonthUtc(c) | Level::Scaled(c, _)) = l;
                moved_down(c, gone);
            }
            k.include.iter_mut().chain(&mut k.predicate_columns).for_each(|c| moved_down(c, gone));
        }
        for k in &mut t.foreign_keys {
            if k.columns.contains(&gone) {
                return Err(leaves(&format!("foreign key {}", k.name)));
            }
            k.columns.iter_mut().for_each(|c| moved_down(c, gone));
            for a in [&mut k.on_delete, &mut k.on_update] {
                if let Action::SetNull(cs) | Action::SetDefault(cs) = a {
                    cs.iter_mut().for_each(|c| moved_down(c, gone));
                }
            }
        }
        t.columns.remove(gone);
        t.dropped.push(place);
        t.dropped.sort_by_key(|d| d.number);
        for x in &mut self.tables {
            for k in x.foreign_keys.iter_mut().filter(|k| full(&k.parent) == rel) {
                if k.parent_columns.contains(&gone) {
                    return Err(leaves(&format!("foreign key {}", k.name)));
                }
                k.parent_columns.iter_mut().for_each(|c| moved_down(c, gone));
            }
        }
        self.described
            .retain(|d| !(d.objoid == oid && d.column.as_ref().is_some_and(|(c, _)| *c == name)));
        Ok(())
    }

    /// The counts and places `relation`, `constraint` and `table` read, made again from what the
    /// draft holds, once a DROP has taken objects out of it.
    fn recount(&mut self) {
        self.table_at.clear();
        self.relations.clear();
        self.key_constraints.clear();
        for t in std::mem::take(&mut self.tables) {
            self.push_table(t);
        }
        for s in &self.sequences {
            count_in(
                &mut self.relations,
                in_schema(schema_of(&s.name), bare(&s.name)),
            );
        }
        for v in &self.views {
            count_in(
                &mut self.relations,
                in_schema(schema_of(&v.name), bare(&v.name)),
            );
        }
        self.check_named.clear();
        for q in &self.check_names {
            count_in(&mut self.check_named, q.clone());
        }
    }

    /// The table and column a sequence's OWNED BY names, checked; or what it was owned by before.
    fn owner(
        &self,
        sequence: &str,
        options: &[SequenceOption],
        before: Option<(String, String)>,
    ) -> Result<Option<(String, String)>> {
        let Some(owned) = options.iter().rev().find_map(|o| match o {
            SequenceOption::OwnedBy(x) => Some(x.clone()),
            _ => None,
        }) else {
            return Ok(before);
        };
        let Some((table, column)) = owned else {
            return Ok(None);
        };
        let t = self
            .table(&table)
            .ok_or_else(|| Error::new(format!("relation \"{table}\" does not exist")))?;
        if !t.columns.iter().any(|c| c.name == column) {
            return Err(Error::new(format!(
                "column \"{column}\" of relation \"{table}\" does not exist"
            )));
        }
        let table = t.name.clone();
        if schema_of(&table) != schema_of(sequence) {
            return Err(Error::new(format!(
                "{sequence}: sequence must be in same schema as table it is linked to"
            )));
        }
        Ok(Some((table, column)))
    }

    /// ALTER TABLE … ADD [COLUMN] a column, ADD [CONSTRAINT n] CHECK (…) [NOT VALID], ADD [CONSTRAINT
    /// n] FOREIGN KEY …,
    /// VALIDATE CONSTRAINT, and ALTER [COLUMN] … SET DEFAULT or DROP DEFAULT; CLUSTER ON is read
    /// before. Any other form is refused by name.
    fn alter_table(&mut self, tokens: &[Token], object: &str) -> Result<Vec<String>> {
        let notices = self.altered(tokens, object)?;
        self.references_permanent()?;
        self.whole_rows_kept()?;
        Ok(notices)
    }

    /// Each column an index keeps a table's whole row in, of the table's row type as it stands
    /// now and made of its columns as they stand, as 18.6 builds the index again.
    fn whole_rows_kept(&mut self) -> Result<()> {
        for at in 0..self.tables.len() {
            let t = &self.tables[at];
            let now = hierarchy::row_type(t);
            if !t.columns.iter().any(|c| keeps_whole_row(c, &t.name) && c.ty != now) {
                continue;
            }
            let made = self.whole_row_made(t)?;
            let t = &mut self.tables[at];
            let name = t.name.clone();
            for c in t.columns.iter_mut().filter(|c| keeps_whole_row(c, &name) && c.ty != now) {
                c.ty = now;
                c.generated = Some(Generated { expr: made.clone(), stored: true });
            }
        }
        for at in 0..self.tables.len() {
            self.inner_whole_rows_kept(at)?;
        }
        Ok(())
    }

    /// Each column an index keeps an expression reading its table's whole row in, made again of
    /// the table's columns as they stand, where they changed.
    fn inner_whole_rows_kept(&mut self, at: usize) -> Result<()> {
        self.row_types_followed(&[]);
        let t = &self.tables[at];
        let mut made: Vec<(usize, Expr)> = Vec::new();
        for o in t.keys() {
            for (l, k) in o.levels.iter().zip(&o.keys) {
                let c = l.column();
                if !t.columns[c].is_keyed() || keeps_whole_row(&t.columns[c], &t.name) {
                    continue;
                }
                let Ok(mut e) = crate::deparse::parse_expr(k) else { continue };
                let mut inside = false;
                let _ = sqlparser::ast::visit_expressions(&e, |x| {
                    inside |= whole_row(x, &t.name, t.own_columns());
                    if let Expr::Function(f) = x {
                        if let sqlparser::ast::FunctionArguments::List(l) = &f.args {
                            inside |= l.args.iter().any(|a| {
                                matches!(a, sqlparser::ast::FunctionArg::Unnamed(
                                    sqlparser::ast::FunctionArgExpr::QualifiedWildcard(n)
                                ) if whole_row(&Expr::QualifiedWildcard(
                                    n.clone(),
                                    sqlparser::ast::helpers::attached_token::AttachedToken::empty(),
                                ), &t.name, t.own_columns()))
                            });
                        }
                    }
                    std::ops::ControlFlow::<()>::Continue(())
                });
                if !inside {
                    continue;
                }
                whole_row_made_of(&mut e, &t.name, t.own_columns(), &self.whole_row_made(t)?);
                // Its row type held, and given an OID for the reading alone where the statement
                // has not given it one yet (a table renamed).
                let _ = hierarchy::row_type(t);
                let mut oids = self.oids.clone();
                oids.give(&self.objects());
                let against = Catalog {
                    oids: std::sync::Arc::new(oids),
                    ..self.over_columns(&t.name, &t.columns)
                };
                let _named = crate::oids::named(against.oids.clone());
                let kept = crate::read::partial::keyed(&against, &t.name, &e, &t.columns[c].name, false)?;
                let Some(mut g) = kept.generated else { continue };
                self.pin_over(&mut g.expr, &Over::columns(&t.columns));
                let same = t.columns[c].generated.as_ref().is_some_and(|x| x.expr.to_string() == g.expr.to_string());
                if !same {
                    made.push((c, g.expr));
                }
            }
        }
        for (c, e) in made {
            self.tables[at].columns[c].generated = Some(Generated { expr: e, stored: true });
        }
        Ok(())
    }

    /// The expression an index keeping a table's whole row makes it by: its own columns, cast to
    /// its row type.
    fn whole_row_made(&self, t: &Declared) -> Result<Expr> {
        let row: Vec<String> = t.own_columns().iter().map(|x| crate::read::calls::quote_ident(&x.name)).collect();
        let made = format!("CAST(ROW({}) AS {})", row.join(", "), crate::path::spelled(&t.name));
        let mut e = crate::deparse::parse_expr(&made)?;
        self.pin_over(&mut e, &Over::columns(&t.columns));
        Ok(e)
    }

    /// Refused where a table not UNLOGGED holds a foreign key referencing an UNLOGGED one, as 18.6
    /// refuses such a key on a permanent table.
    fn references_permanent(&self) -> Result<()> {
        for t in self.tables.iter().filter(|t| !self.unlogged.contains(&t.name)) {
            if t.foreign_keys.iter().any(|k| k.parent != t.name && self.unlogged.contains(&k.parent)) {
                return Err(Error::new(
                    "constraints on permanent tables may reference only permanent tables",
                ));
            }
        }
        Ok(())
    }

    /// ALTER TABLE … SET LOGGED or SET UNLOGGED: the table, its indexes and the sequences it owns,
    /// nothing done where it stands so already; refused where a foreign key between it and another
    /// table would then hold a permanent table to an UNLOGGED one, as 18.6's
    /// ATPrepChangePersistence refuses it, a key referencing its own table passed over.
    fn set_persistence(&mut self, name: &str, logged: bool) -> Result<()> {
        let key = self.table(name).expect("the table altered").name.clone();
        if logged != self.unlogged.contains(&key) {
            return Ok(());
        }
        let t = self.table(&key).expect("the table altered");
        if logged {
            if let Some(p) = t
                .foreign_keys
                .iter()
                .map(|k| &k.parent)
                .find(|p| **p != key && self.unlogged.contains(p))
            {
                return Err(Error::new(format!(
                    "could not change table \"{}\" to logged because it references unlogged \
                     table \"{}\"",
                    bare(&key),
                    bare(p)
                )));
            }
            self.unlogged.retain(|k| *k != key);
        } else {
            let logged_child = self.tables.iter().find(|c| {
                c.name != key
                    && !self.unlogged.contains(&c.name)
                    && c.foreign_keys.iter().any(|k| k.parent == key)
            });
            if let Some(c) = logged_child {
                return Err(Error::new(format!(
                    "could not change table \"{}\" to unlogged because it references logged \
                     table \"{}\"",
                    bare(&key),
                    bare(&c.name)
                )));
            }
            self.unlogged.push(key.clone());
        }
        for s in &mut self.sequences {
            if s.owned_by.as_ref().is_some_and(|(t, _)| *t == key) {
                s.unlogged = !logged;
            }
        }
        Ok(())
    }

    /// ALTER TABLE … DROP [COLUMN] [IF EXISTS] c [RESTRICT | CASCADE]: the column walked as
    /// PostgreSQL's dependency walk finds it, what goes with it taken and its place kept; a name
    /// the table holds no column of refused, or said skipped under IF EXISTS; a system column
    /// refused by name.
    fn drop_named_column(
        &mut self,
        name: &str,
        column: &str,
        if_exists: bool,
        cascade: bool,
        mut notices: Vec<String>,
    ) -> Result<Vec<String>> {
        let t = self.table(name).expect("the table altered");
        let Some(place) = t.columns.iter().position(|c| c.name == column) else {
            if crate::oids::SYSTEM_COLUMNS.contains(&column) {
                return Err(Error::coded(
                    "0A000",
                    format!("cannot drop system column \"{column}\""),
                ));
            }
            let missing = format!(
                "column \"{column}\" of relation \"{}\" does not exist",
                bare(name)
            );
            if if_exists {
                notices.push(format!("{missing}, skipping"));
                return Ok(notices);
            }
            return Err(Error::new(missing));
        };
        let number = crate::catalog::number_past(&t.dropped, place);
        let oid = self
            .oids
            .of(&crate::oids::Object::Class(crate::oids::full(&t.name)))
            .unwrap_or(0);
        let column = crate::deparse::depend::Addr::column(oid, number.into());
        self.dropping(&[column], cascade, notices)
    }

    /// ALTER TABLE … ADD [COLUMN] [IF NOT EXISTS] and a column's definition: read as CREATE TABLE
    /// reads one, over a copy of the catalog so far, and put at the table's end, with what is
    /// written with it: its key, UNIQUE, CHECK and REFERENCES under the names 18.6 gives them for
    /// the table, and the sequence of its serial or identity. The rows a table holds are laid out
    /// again with it as the writer declares it.
    fn add_column(
        &mut self,
        name: &str,
        definition: &str,
        if_not_exists: bool,
        mut notices: Vec<String>,
    ) -> Result<Vec<String>> {
        let relation = bare(name).to_string();
        let what = format!("ALTER TABLE {name} ADD COLUMN {definition}");
        let unread = || Error::new(format!("{what}: its column is not read"));
        let written = crate::read::image::read_plain(definition)?;
        let named = Cursor::new(&written).ident().map_err(|_| unread())?;
        let key = self.table(name).expect("the table altered").name.clone();
        if self.table(name).unwrap().columns.iter().any(|x| x.name == named) {
            if if_not_exists {
                notices.push(format!(
                    "column \"{named}\" of relation \"{relation}\" already exists, skipping"
                ));
                return Ok(notices);
            }
            return Err(Error::new(format!(
                "column \"{named}\" of relation \"{relation}\" already exists"
            )));
        }
        let schema = schema_of(name).to_string();
        let made = stand_in_of(&schema);
        // Its place: past the table's own columns, before those its indexes key expressions in.
        let at = self.table(name).unwrap().columns.iter().filter(|c| !c.is_keyed()).count();
        let copy = self.stand_in(name, definition)?.ok_or_else(unread)?;
        let t = copy.table(&made).ok_or_else(unread)?;
        if t.columns.len() != at + 1 {
            return Err(Error::new(format!("{what}: one column is added at a time")));
        }
        let col = &t.columns[at];
        if !t.indexes.is_empty() {
            return Err(unread());
        }
        if t.primary.is_some() && self.table(name).unwrap().primary.is_some() {
            return Err(Error::coded(
                "42P16",
                format!("multiple primary keys for table \"{relation}\" are not allowed"),
            ));
        }
        // What 18.6 names for the table, named for the stand-in table here.
        let renamed = |s: &str| s.replace(STAND_IN, &relation);
        let mut col = col.clone();
        if let Some(i) = col.identity.as_mut() {
            i.sequence = renamed(&i.sequence);
        }
        if let Some(e) = col.default.as_mut().filter(|e| e.to_string().contains(STAND_IN)) {
            let text = renamed(&e.to_string());
            *e = expression(&crate::read::image::read_plain(&text)?)?;
        }
        let sequences: Vec<Sequence> = copy
            .sequences
            .iter()
            .filter(|s| !self.sequences.iter().any(|x| x.name == s.name))
            .cloned()
            .map(|mut s| {
                s.name = renamed(&s.name);
                if let Some((t, _)) = s.owned_by.as_mut().filter(|(t, _)| *t == made) {
                    *t = key.clone();
                }
                s
            })
            .collect();
        let placed = |k: &mut Keyed| k.name = renamed(&k.name);
        let mut primary = t.primary.clone();
        primary.iter_mut().for_each(placed);
        let mut uniques = t.uniques.clone();
        uniques.iter_mut().for_each(placed);
        let mut checks = t.checks.clone();
        for k in &mut checks {
            k.name = renamed(&k.name);
        }
        let mut fks = t.foreign_keys.clone();
        for k in &mut fks {
            k.name = renamed(&k.name);
            if k.parent == made {
                k.parent = key.clone();
            }
        }
        for s in sequences {
            self.push_sequence(s);
        }
        for k in primary.iter().chain(&uniques) {
            count_in(&mut self.relations, in_schema(&schema, &k.name));
            count_in(&mut self.key_constraints, in_schema(&schema, &k.name));
        }
        for k in &checks {
            self.push_check_name(qualified(&schema, &k.name));
        }
        for k in &fks {
            self.push_check_name(qualified(&schema, &k.name));
        }
        // Its STORAGE, COMPRESSION and NOT NULL's name, as the stand-in was given them.
        let set = t.settings.column(at as i16 + 1).cloned();
        let not_null_name = t.not_null_names.iter().find(|(c, _)| *c == named).cloned();
        let table = self.table_mut(name).expect("the table altered");
        table.columns.insert(at, col);
        for k in table.primary.iter_mut().chain(table.uniques.iter_mut()).chain(table.indexes.iter_mut()) {
            for l in &mut k.levels {
                let (Level::Column(c) | Level::MonthUtc(c) | Level::Scaled(c, _)) = l;
                moved_up(c, at);
            }
            k.include.iter_mut().chain(&mut k.predicate_columns).for_each(|c| moved_up(c, at));
        }
        if let Some(set) = set {
            let number = crate::catalog::number_past(&table.dropped, at);
            *table.settings.column_mut(number) = crate::catalog::ColumnSettings { number, ..set };
        }
        table.not_null_names.extend(not_null_name);
        if primary.is_some() {
            table.primary = primary;
        }
        table.uniques.extend(uniques);
        table.checks.extend(checks);
        table.foreign_keys.extend(fks);
        Ok(notices)
    }

    /// A copy of the catalog so far holding a table standing in for the table `name` names: its
    /// columns, then `tail` (a column's definition or a table's constraint), read as CREATE TABLE
    /// reads them, so that what `tail` writes reads the table's columns and is named as for a table.
    /// None where CREATE TABLE's reading takes it otherwise.
    fn stand_in(&self, name: &str, tail: &str) -> Result<Option<Self>> {
        let schema = schema_of(name);
        let beside: String = self
            .table(name)
            .expect("the table altered")
            .columns
            .iter()
            .filter(|c| !c.is_keyed())
            .map(|c| {
                let ty = c.domain.clone().unwrap_or_else(|| crate::read::typed::type_name(c.ty));
                format!("\"{}\" {ty}, ", c.name.replace('"', "\"\""))
            })
            .collect();
        let at = match schema.is_empty() {
            true => String::new(),
            false => format!("\"{schema}\"."),
        };
        let text = format!("CREATE TABLE {at}\"{STAND_IN}\" ({beside}{tail})");
        let tokens = crate::read::image::read_plain(&text)?;
        let Some((kept, extras, fks, temporal, clauses)) = create_table_extras(&tokens)? else {
            return Ok(None);
        };
        let mut copy = self.clone();
        copy.stood_for = Some(name.to_string());
        copy.create_table(&kept, extras, fks, &temporal, clauses)?;
        Ok(Some(copy))
    }

    /// ALTER TABLE … ADD [CONSTRAINT n] UNIQUE, PRIMARY KEY or EXCLUDE: read as CREATE TABLE reads
    /// a table's key, on a table standing in for this one, and named as 18.6 names it for the
    /// table; a second primary key refused, and a primary key's columns made NOT NULL. The rows a
    /// table holds are laid out again with it.
    fn add_key(&mut self, name: &str, constraint: &str) -> Result<()> {
        // The table by its key, as its stand-in is made beside it.
        let key = self.table(name).map(|t| t.name.clone()).unwrap_or_else(|| name.to_string());
        let name = key.as_str();
        let relation = bare(name).to_string();
        let schema = schema_of(name).to_string();
        let made = stand_in_of(&schema);
        let unread = || Error::new(format!("ALTER TABLE {name} ADD {constraint}: it is not read"));
        let copy = self.stand_in(name, constraint)?.ok_or_else(unread)?;
        let t = copy.table(&made).ok_or_else(unread)?;
        if t.primary.is_some() && self.table(name).unwrap().primary.is_some() {
            return Err(Error::coded(
                "42P16",
                format!("multiple primary keys for table \"{relation}\" are not allowed"),
            ));
        }
        let renamed = |k: &Keyed| {
            let mut k = k.clone();
            k.name = k.name.replace(STAND_IN, &relation);
            k
        };
        let primary = t.primary.as_ref().map(renamed);
        let uniques: Vec<Keyed> = t.uniques.iter().map(renamed).collect();
        let excludes: Vec<Keyed> =
            t.indexes.iter().filter(|k| k.exclusion.is_some()).map(renamed).collect();
        let not_null: Vec<bool> = t.columns.iter().map(|c| c.not_null).collect();
        for k in primary.iter().chain(&uniques).chain(&excludes) {
            if !self.relation(&schema, &k.name) && self.trigger_constraint(name, &k.name).is_some() {
                return Err(Error::coded(
                    "42710",
                    format!("constraint \"{}\" for relation \"{relation}\" already exists", k.name),
                ));
            }
        }
        for k in primary.iter().chain(&uniques).chain(&excludes) {
            count_in(&mut self.relations, in_schema(&schema, &k.name));
            count_in(&mut self.key_constraints, in_schema(&schema, &k.name));
        }
        let table = self.table_mut(name).expect("the table altered");
        if primary.is_some() {
            for (c, n) in table.columns.iter_mut().zip(not_null) {
                c.not_null |= n;
            }
            table.primary = primary;
        }
        table.uniques.extend(uniques);
        table.indexes.extend(excludes);
        Ok(())
    }

    /// The place of the column of the table `name` names that an ALTER TABLE alters, refused in
    /// 18.6's words where the table holds none of that name or it is a system column.
    fn column_altered(&self, name: &str, column: &str) -> Result<usize> {
        let t = self.table(name).expect("the table altered");
        if let Some(at) = t.columns.iter().position(|x| x.name == column) {
            return Ok(at);
        }
        if crate::oids::SYSTEM_COLUMNS.contains(&column) {
            return Err(Error::coded(
                "0A000",
                format!("cannot alter system column \"{column}\""),
            ));
        }
        Err(Error::coded(
            "42703",
            format!("column \"{column}\" of relation \"{}\" does not exist", bare(name)),
        ))
    }

    /// The forms of ALTER TABLE that change what of a table no row reads, or its constraints by
    /// name: SET and RESET of its storage parameters, its row security, SET TABLESPACE, SET WITHOUT
    /// CLUSTER, ENABLE and DISABLE TRIGGER, RENAME CONSTRAINT and DROP CONSTRAINT, each in 18.6's
    /// words; OWNER TO and SET SCHEMA refused by name. None where the form is another.
    fn altered_table(
        &mut self,
        name: &str,
        c: &mut Cursor,
        mut notices: Vec<String>,
    ) -> Result<Option<Vec<String>>> {
        let what = format!("ALTER TABLE {name}");
        let relation = bare(name).to_string();
        let key = self.table(name).expect("the table altered").name.clone();
        if (c.is("SET") || c.is("RESET")) && c.peek_at(1) == Some(&Token::LParen) {
            let reset = c.kw("RESET");
            c.kw("SET");
            let set = parameters(c, reset, true, &what)?;
            let t = self.table_mut(name).unwrap();
            if reset {
                t.settings.options.retain(|(k, _)| !set.iter().any(|(x, _)| x == k));
                return Ok(Some(notices));
            }
            let given = table_options(set, false)?;
            t.settings.options.retain(|(k, _)| !given.iter().any(|(x, _)| x == k));
            t.settings.options.extend(given);
            return Ok(Some(notices));
        }
        let security: [(&[&str], Option<bool>, Option<bool>); 4] = [
            (&["ENABLE", "ROW", "LEVEL", "SECURITY"], Some(true), None),
            (&["DISABLE", "ROW", "LEVEL", "SECURITY"], Some(false), None),
            (&["FORCE", "ROW", "LEVEL", "SECURITY"], None, Some(true)),
            (&["NO", "FORCE", "ROW", "LEVEL", "SECURITY"], None, Some(false)),
        ];
        for (words, on, force) in security {
            if c.kws(words) {
                end(c, &what)?;
                let s = &mut self.table_mut(name).unwrap().settings;
                if let Some(on) = on {
                    s.row_security = on;
                }
                if let Some(force) = force {
                    s.force_row_security = force;
                }
                return Ok(Some(notices));
            }
        }
        if c.kws(&["OWNER", "TO"]) {
            return Err(Error::new(format!(
                "{what} OWNER TO {}: a snail has no roles, and its tables no owner but whoever \
                 opens its file",
                c.rest()
            )));
        }
        if c.kws(&["SET", "SCHEMA"]) {
            return Err(Error::new(format!(
                "{what} SET SCHEMA {}: a snail is one schema, and a table of it moves to no other",
                c.rest()
            )));
        }
        if c.kws(&["SET", "TABLESPACE"]) {
            let t = c.ident()?;
            end(c, &what)?;
            tablespace(&t)?;
            return Ok(Some(notices));
        }
        if c.kws(&["SET", "WITHOUT", "CLUSTER"]) {
            end(c, &what)?;
            self.table_mut(name).unwrap().clustered = None;
            return Ok(Some(notices));
        }
        if c.is("ENABLE") || c.is("DISABLE") {
            let disable = c.kw("DISABLE");
            c.kw("ENABLE");
            let to = match () {
                _ if disable => 'D',
                _ if c.kw("REPLICA") => 'R',
                _ if c.kw("ALWAYS") => 'A',
                _ => 'O',
            };
            let mode = to == 'R' || to == 'A';
            if c.kw("RULE") {
                let rule = c.ident()?;
                end(c, &what)?;
                self.rule_enabled(&key, &rule, to)?;
                return Ok(Some(notices));
            }
            if !c.kw("TRIGGER") {
                return Ok(None);
            }
            let keyword = matches!(c.peek(), Some(Token::Word(w)) if w.quote_style.is_none());
            let trigger = c.ident()?;
            end(c, &what)?;
            let recurse = !c.t.iter().take(5).any(|t| Cursor::word_is(Some(t), "ONLY"));
            if trigger == "user" && keyword {
                self.triggers_enabled(&key, None, to, recurse);
                return Ok(Some(notices));
            }
            if trigger != "all" || !keyword {
                if !self.holds_trigger(&key, &trigger) {
                    return Err(Error::coded(
                        "42704",
                        format!("trigger \"{trigger}\" for table \"{relation}\" does not exist"),
                    ));
                }
                self.triggers_enabled(&key, Some(&trigger), to, recurse);
                return Ok(Some(notices));
            }
            // A table's internal triggers are a foreign key's checks and a deferrable key's
            // recheck, which the snail makes at the round's end and keeps no switch for.
            let internal = self.tables.iter().any(|o| {
                o.foreign_keys
                    .iter()
                    .any(|f| f.enforced && (o.name == key || f.parent == key))
            }) || self.table(name).unwrap().keys().any(|k| {
                k.constraint.as_ref().is_some_and(|x| x.deferrable)
                    || k.exclusion.as_ref().is_some_and(|x| x.deferrable)
            });
            if (disable || mode) && internal {
                return Err(Error::new(format!(
                    "{what} {} TRIGGER ALL: the table's internal triggers are its foreign keys' \
                     checks and its deferrable keys' rechecks, which a snail makes at the round's \
                     end and never switches off",
                    if disable { "DISABLE" } else { "ENABLE" }
                )));
            }
            self.triggers_enabled(&key, None, to, recurse);
            return Ok(Some(notices));
        }
        if c.kws(&["RENAME", "CONSTRAINT"]) {
            let from = c.ident()?;
            if !c.kw("TO") {
                return Err(c.wanted("TO"));
            }
            let to = c.ident()?;
            end(c, &what)?;
            self.rename_constraint(name, &from, &to)?;
            return Ok(Some(notices));
        }
        if c.kws(&["DROP", "CONSTRAINT"]) {
            let if_exists = c.kws(&["IF", "EXISTS"]);
            let n = c.ident()?;
            let cascade = c.kw("CASCADE");
            if !cascade {
                c.kw("RESTRICT");
            }
            end(c, &what)?;
            let t = self.table(name).unwrap();
            let not_null =
                (0..t.columns.len()).find(|&x| t.columns[x].not_null && t.not_null_name(x) == n);
            let found = not_null.is_some()
                || self.trigger_constraint(&key, &n).is_some()
                || t.checks.iter().any(|k| k.name == n)
                || t.foreign_keys.iter().any(|k| k.name == n)
                || t.keys()
                    .any(|k| k.name == n && (k.constraint.is_some() || k.exclusion.is_some()));
            if !found {
                let missing =
                    format!("constraint \"{n}\" of relation \"{relation}\" does not exist");
                if if_exists {
                    let skipped = format!("{missing}, skipping");
                    notices.push(skipped);
                    return Ok(Some(notices));
                }
                return Err(Error::coded("42704", missing));
            }
            if let Some(x) = not_null {
                let column = &t.columns[x].name;
                if t.primary.as_ref().is_some_and(|k| k.keys.iter().any(|y| y == column)) {
                    return Err(Error::coded(
                        "42P16",
                        format!("column \"{column}\" is in a primary key"),
                    ));
                }
            }
            let object = crate::oids::Object::Constraint(crate::oids::full(&key), n.clone());
            let oid = self.oids.of(&object).unwrap_or(0);
            let addr = crate::deparse::depend::Addr::of(crate::deparse::depend::CONSTRAINT, oid);
            return self.dropping(&[addr], cascade, notices).map(Some);
        }
        Ok(None)
    }

    /// ALTER TABLE … RENAME CONSTRAINT: a key's or an EXCLUDE's with its index, a CHECK's, a
    /// foreign key's or a NOT NULL's, each keeping its OID and its triggers'; refused in 18.6's
    /// words where the table holds no constraint of the name, or another of the new name.
    fn rename_constraint(&mut self, name: &str, from: &str, to: &str) -> Result<()> {
        use crate::oids::{full, trigger, Object as O};
        let schema = schema_of(name).to_string();
        let relation = bare(name).to_string();
        let t = self.table(name).expect("the table altered");
        let table = t.name.clone();
        let constraint_of = |t: &Declared, n: &str| {
            let not_null =
                (0..t.columns.len()).find(|&x| t.columns[x].not_null && t.not_null_name(x) == n);
            let key = t
                .keys()
                .any(|k| k.name == n && (k.constraint.is_some() || k.exclusion.is_some()));
            let check = t.checks.iter().any(|k| k.name == n);
            let fk = t.foreign_keys.iter().any(|k| k.name == n);
            (key || check || fk || not_null.is_some()).then_some((key, check, fk, not_null))
        };
        if let Some(at) = self.trigger_constraint(&table, from) {
            if self.constraint_named(&table, to) {
                return Err(Error::coded(
                    "42710",
                    format!("constraint \"{to}\" for relation \"{relation}\" already exists"),
                ));
            }
            if let Some(c) = self.triggers[at].constraint.as_mut() {
                c.name = to.to_string();
            }
            let t = full(&table);
            self.renamed.push((
                O::Constraint(t.clone(), from.to_string()),
                O::Constraint(t, to.to_string()),
            ));
            return Ok(());
        }
        let Some((key, check, fk, not_null)) = constraint_of(t, from) else {
            return Err(Error::coded(
                "42704",
                format!("constraint \"{from}\" for table \"{relation}\" does not exist"),
            ));
        };
        if constraint_of(t, to).is_some() || self.trigger_constraint(&table, to).is_some() {
            return Err(Error::coded(
                "42710",
                format!("constraint \"{to}\" for relation \"{relation}\" already exists"),
            ));
        }
        if key {
            return self.rename_index(&schema, from, to);
        }
        // A partition's foreign key made from its partitioned table's, renamed on the partition alone,
        // still stands for that one by its link.
        let t = self.table_mut(name).unwrap();
        for k in t.checks.iter_mut().filter(|k| k.name == from) {
            k.name = to.to_string();
        }
        for k in t.foreign_keys.iter_mut().filter(|k| k.name == from) {
            k.name = to.to_string();
        }
        // A partition's foreign key linked to it keeps its own name, and stands for it under the new.
        if fk {
            let parts: Vec<String> = self
                .hierarchy
                .children(&table)
                .filter(|i| i.bound.is_some())
                .map(|i| i.child.clone())
                .collect();
            for p in parts {
                if let Some(c) = self.table_mut(&p) {
                    for g in c.foreign_keys.iter_mut().filter(|g| g.stands_for(from)) {
                        g.from = Some(to.to_string());
                    }
                }
            }
        }
        let t = self.table_mut(name).unwrap();
        if let Some(x) = not_null {
            let column = t.columns[x].name.clone();
            t.not_null_names.retain(|(c, _)| *c != column);
            t.not_null_names.push((column, to.to_string()));
        }
        if check || fk {
            let (was, now) = (qualified(&schema, from), qualified(&schema, to));
            if let Some(q) = self.check_names.iter_mut().find(|q| **q == was) {
                *q = now;
            }
            self.recount();
        }
        let t = full(&table);
        self.renamed.push((
            O::Constraint(t.clone(), from.to_string()),
            O::Constraint(t.clone(), to.to_string()),
        ));
        if fk {
            for place in [
                trigger::ACTION_DELETE,
                trigger::ACTION_UPDATE,
                trigger::CHECK_INSERT,
                trigger::CHECK_UPDATE,
            ] {
                self.renamed.push((
                    O::Trigger(t.clone(), from.to_string(), place),
                    O::Trigger(t.clone(), to.to_string(), place),
                ));
            }
        }
        Ok(())
    }

    /// ALTER TABLE … ALTER [COLUMN] c and a form other than SET or DROP DEFAULT: SET and DROP NOT
    /// NULL, ADD GENERATED … AS IDENTITY, SET STATISTICS, SET STORAGE and SET COMPRESSION, each
    /// refused in 18.6's words; any other form refused by name.
    fn alter_column(
        &mut self,
        name: &str,
        column: &str,
        c: &mut Cursor,
        object: &str,
        mut notices: Vec<String>,
    ) -> Result<Vec<String>> {
        let what = format!("ALTER TABLE {name}");
        let relation = bare(name).to_string();
        let at = self.column_altered(name, column)?;
        let t = self.table(name).unwrap();
        let key = t.name.clone();
        let number = crate::catalog::number_past(&t.dropped, at);
        let col = t.columns[at].clone();
        let storage = || {
            crate::pgcatalog::type_storage_of(&self.so_far(), col.ty, col.domain.as_deref())
        };
        if c.kws(&["SET", "NOT", "NULL"]) {
            end(c, &what)?;
            self.table_mut(name).unwrap().columns[at].not_null = true;
            return Ok(notices);
        }
        if c.kws(&["DROP", "NOT", "NULL"]) {
            end(c, &what)?;
            if col.identity.is_some() {
                return Err(Error::coded(
                    "42601",
                    format!("column \"{column}\" of relation \"{relation}\" is an identity column"),
                ));
            }
            if t.primary.as_ref().is_some_and(|k| k.keys.iter().any(|y| y == column)) {
                return Err(Error::coded(
                    "42P16",
                    format!("column \"{column}\" is in a primary key"),
                ));
            }
            self.table_mut(name).unwrap().columns[at].not_null = false;
            return Ok(notices);
        }
        if c.kws(&["ADD", "GENERATED"]) {
            let always = if c.kw("ALWAYS") {
                true
            } else if c.kws(&["BY", "DEFAULT"]) {
                false
            } else {
                return Err(c.wanted("ALWAYS or BY DEFAULT"));
            };
            if !c.kws(&["AS", "IDENTITY"]) {
                return Err(c.wanted("AS IDENTITY"));
            }
            let options = match c.peek() {
                Some(Token::LParen) => {
                    let group = c.group()?;
                    sequence_options(&mut Cursor::new(&group), &what, true)?
                }
                _ => Vec::new(),
            };
            end(c, &what)?;
            let named = format!("column \"{column}\" of relation \"{relation}\"");
            if !col.not_null {
                return Err(Error::coded(
                    "55000",
                    format!("{named} must be declared NOT NULL before identity can be added"),
                ));
            }
            if col.identity.is_some() {
                return Err(Error::coded("55000", format!("{named} is already an identity column")));
            }
            if col.default.is_some() || col.generated.is_some() {
                return Err(Error::coded("55000", format!("{named} already has a default value")));
            }
            let s = match col.ty {
                ColumnType::Int2 => SequenceType::Int2,
                ColumnType::Int4 => SequenceType::Int4,
                ColumnType::Int8 => SequenceType::Int8,
                _ => {
                    return Err(Error::coded(
                        "22023",
                        "identity column type must be smallint, integer, or bigint",
                    ))
                }
            };
            let sequence = self.column_sequence(&key, column, s, &options, true)?;
            let col = &mut self.table_mut(name).unwrap().columns[at];
            col.identity = Some(Identity { always, sequence });
            return Ok(notices);
        }
        let named = format!("column \"{column}\" of relation \"{relation}\"");
        // An identity's SET GENERATED, RESTART and SET of a sequence's option, any number in turn,
        // each option given to its sequence as ALTER SEQUENCE gives it.
        if let Some(read) = identity_altered(c, &what) {
            let (generated, options) = read?;
            if options.iter().any(|o| matches!(o, SequenceOption::OwnedBy(_))) {
                return Err(Error::new(format!("{what}: OWNED BY of an identity's sequence is not read")));
            }
            let Some(identity) = col.identity.clone() else {
                return Err(Error::coded("55000", format!("{named} is not an identity column")));
            };
            if let Some(always) = generated {
                let col = &mut self.table_mut(name).unwrap().columns[at];
                col.identity = Some(Identity { always, ..identity.clone() });
            }
            if !options.is_empty() {
                let s = self
                    .sequences
                    .iter_mut()
                    .find(|s| s.name == identity.sequence)
                    .ok_or_else(|| Error::new(format!("{what}: its identity's sequence is not held")))?;
                s.alter(&options)?;
            }
            return Ok(notices);
        }
        if c.kws(&["DROP", "IDENTITY"]) {
            let if_exists = c.kws(&["IF", "EXISTS"]);
            end(c, &what)?;
            let Some(identity) = col.identity.clone() else {
                if if_exists {
                    notices.push(format!("{named} is not an identity column, skipping"));
                    return Ok(notices);
                }
                return Err(Error::coded("55000", format!("{named} is not an identity column")));
            };
            self.table_mut(name).unwrap().columns[at].identity = None;
            self.identity_let_go(&identity.sequence);
            return Ok(notices);
        }
        if c.kws(&["SET", "EXPRESSION"]) {
            c.kw("AS");
            let mut expr = expression(&c.group()?)?;
            end(c, &what)?;
            let Some(g) = col.generated.clone() else {
                return Err(Error::coded("55000", format!("{named} is not a generated column")));
            };
            if !g.stored && !t.checks.is_empty() {
                return Err(Error::coded(
                    "0A000",
                    format!(
                        "ALTER TABLE / SET EXPRESSION is not supported for virtual generated columns in \
                         tables with check constraints\nDETAIL:  Column \"{column}\" of relation \
                         \"{relation}\" is a virtual generated column."
                    ),
                ));
            }
            named_in(name, &expr, &|c| t.columns.iter().any(|x| x.name == c))?;
            unqualified(&mut expr);
            for r in references(&expr) {
                match t.columns.iter().find(|x| x.name == r) {
                    None => return Err(Error::coded("42703", format!("column \"{r}\" does not exist"))),
                    Some(x) if x.generated.is_some() => {
                        return Err(Error::coded(
                            "42P17",
                            format!(
                                "cannot use generated column \"{r}\" in column generation expression\n\
                                 DETAIL:  A generated column cannot reference another generated column."
                            ),
                        ))
                    }
                    Some(_) => {}
                }
            }
            self.pin_over(&mut expr, &Over::columns(&t.columns));
            let col = &mut self.table_mut(name).unwrap().columns[at];
            col.generated = Some(Generated { expr, stored: g.stored });
            return Ok(notices);
        }
        if c.kws(&["DROP", "EXPRESSION"]) {
            let if_exists = c.kws(&["IF", "EXISTS"]);
            end(c, &what)?;
            match &col.generated {
                Some(g) if !g.stored => {
                    return Err(Error::coded(
                        "0A000",
                        format!(
                            "ALTER TABLE / DROP EXPRESSION is not supported for virtual generated \
                             columns\nDETAIL:  Column \"{column}\" of relation \"{relation}\" is a \
                             virtual generated column."
                        ),
                    ))
                }
                Some(_) => self.table_mut(name).unwrap().columns[at].generated = None,
                None if if_exists => notices.push(format!("{named} is not a generated column, skipping")),
                None => return Err(Error::coded("55000", format!("{named} is not a generated column"))),
            }
            return Ok(notices);
        }
        if c.kws(&["SET", "STATISTICS"]) {
            let n = match c.kw("DEFAULT") {
                true => -1,
                false => c.integer()?,
            };
            end(c, &what)?;
            if n < -1 {
                return Err(Error::coded("22023", format!("statistics target {n} is too low")));
            }
            let n = match n > 10000 {
                true => {
                    notices.push("WARNING:  lowering statistics target to 10000".to_string());
                    10000
                }
                false => n,
            };
            let s = &mut self.table_mut(name).unwrap().settings;
            s.column_mut(number).statistics = (n >= 0).then_some(n as i16);
            return Ok(notices);
        }
        if c.kws(&["SET", "STORAGE"]) {
            let word = c.ident()?;
            end(c, &what)?;
            let set = storage_set(&word, storage(), col.ty)?;
            self.table_mut(name).unwrap().settings.column_mut(number).storage = set;
            return Ok(notices);
        }
        if c.kws(&["SET", "COMPRESSION"]) {
            let word = c.ident()?;
            end(c, &what)?;
            let set = compression_set(&word, storage(), col.ty)?;
            self.table_mut(name).unwrap().settings.column_mut(number).compression = set;
            return Ok(notices);
        }
        if c.kw("TYPE") || c.kws(&["SET", "DATA", "TYPE"]) {
            let start = c.i;
            while !c.done() && !c.is("USING") {
                c.i += 1;
            }
            let written = text(&c.t[start..c.i]);
            let using = match c.kw("USING") {
                true => Some(c.expr_until(&[])?),
                false => None,
            };
            end(c, &what)?;
            self.retype_column(name, at, written.trim(), using.as_ref())?;
            return Ok(notices);
        }
        Err(Error::new(format!(
            "ALTER TABLE {object}: of ALTER COLUMN, only SET and DROP DEFAULT, SET and DROP NOT \
             NULL, ADD GENERATED AS IDENTITY, SET STATISTICS, SET STORAGE, SET COMPRESSION and \
             TYPE are read"
        )))
    }

    /// ALTER TABLE … ALTER [COLUMN] c [SET DATA] TYPE t [USING e]: the column given the type
    /// `written` names, as CREATE TABLE reads it, keeping its number, NOT NULL, DEFAULT and
    /// statistics target; each index keying it under its type's default operator class keyed under
    /// the new type's. Refused in 18.6's words where its values are not assigned to the new type
    /// and no USING is given, where a view, a body or another column's generation reads it, where a
    /// foreign key on it would compare two types no value of which meet, and where its DEFAULT is
    /// not assigned; by name where an index keys it otherwise. The rows a table holds are laid out
    /// again, each value made from its row as it stood (`read/change.rs`).
    fn retype_column(
        &mut self,
        name: &str,
        at: usize,
        written: &str,
        using: Option<&Expr>,
    ) -> Result<()> {
        use crate::read::typed::type_name;
        let t = self.table(name).expect("the table altered");
        let key = t.name.clone();
        let col = t.columns[at].clone();
        let column = col.name.clone();
        let what = format!("ALTER TABLE {name} ALTER COLUMN {column} TYPE {written}");
        if col.generated.is_some() && using.is_some() {
            return Err(Error::coded(
                "42611",
                format!(
                    "cannot specify USING when altering type of generated column\nDETAIL:  Column \
                     \"{column}\" is a generated column."
                ),
            ));
        }
        let made = stand_in_of(schema_of(name));
        let unread = || Error::new(format!("{what}: its type is not read"));
        // Refused as the stand-in refuses it, in the words of the column it stands for.
        let (standing, stood) = (format!("{made}.{STAND_IN}"), format!("{name}.{column}"));
        let copy = self
            .stand_in(name, &format!("\"{STAND_IN}\" {written}"))
            .map_err(|e| Error::new(e.to_string().replace(&standing, &stood)))?
            .ok_or_else(unread)?;
        let new = copy.table(&made).and_then(|x| x.columns.last()).cloned().ok_or_else(unread)?;
        let named = new.domain.clone().unwrap_or_else(|| type_name(new.ty));
        if using.is_none() && !assignable(col.ty, new.ty) {
            let hint = match col.generated {
                Some(_) => String::new(),
                None => format!(
                    "\nHINT:  You might need to specify \"USING {}::{}\".",
                    crate::read::calls::quote_ident(&column),
                    new.domain.clone().unwrap_or_else(|| new.ty.pg_name())
                ),
            };
            return Err(Error::coded(
                "42804",
                format!("column \"{column}\" cannot be cast automatically to type {named}{hint}"),
            ));
        }
        // What reads the column by its type: a view, a body, another column's generation.
        let catalog = self.so_far();
        let oid = catalog
            .oids
            .of(&crate::oids::Object::Class(crate::oids::full(&key)))
            .unwrap_or(0);
        let number = crate::catalog::number_past(&t.dropped, at);
        let addr = crate::deparse::depend::Addr::column(oid, number.into());
        crate::cascade::retype_refused(&catalog, addr, &column)?;
        if let Some(e) = &col.default {
            if self.default_type(e, &what)?.is_some_and(|g| !assignable(g, new.ty)) {
                return Err(Error::coded(
                    "42804",
                    format!(
                        "default for column \"{column}\" cannot be cast automatically to type \
                         {named}"
                    ),
                ));
            }
        }
        // Each foreign key on it, either side, compared under the new type.
        for child in &self.tables {
            for k in &child.foreign_keys {
                let Some(parent) = self.table(&k.parent) else {
                    continue;
                };
                for (&cc, &pc) in k.columns.iter().zip(&k.parent_columns) {
                    let mine = child.name == key && cc == at;
                    let theirs = parent.name == key && pc == at;
                    if !mine && !theirs {
                        continue;
                    }
                    let a = if mine { new.ty } else { child.columns[cc].ty };
                    let b = if theirs { new.ty } else { parent.columns[pc].ty };
                    if comparable(a, b) {
                        continue;
                    }
                    let (x, y) = (&child.columns[cc].name, &parent.columns[pc].name);
                    return Err(Error::coded(
                        "42804",
                        match category(a) != category(b) {
                            true => format!(
                                "foreign key constraint \"{}\" cannot be implemented\nDETAIL:  Key \
                                 columns \"{x}\" of the referencing table and \"{y}\" of the \
                                 referenced table are of incompatible types: {} and {}.",
                                k.name,
                                type_name(a),
                                type_name(b)
                            ),
                            false => format!(
                                "foreign key constraint \"{}\" cannot be implemented: key columns \
                                 \"{x}\" of the referencing table and \"{y}\" of the referenced \
                                 table are of types {} and {}, and the snail compares a reference \
                                 with a key of its own type only, an integer with any integer",
                                k.name,
                                a.pg_name(),
                                b.pg_name()
                            ),
                        },
                    ));
                }
            }
        }
        // Each index keying it under its type's default operator class keys it under the new
        // type's; any other is refused by name.
        let (was, now) = (col.ty.default_opclass(), new.ty.default_opclass());
        for k in t.keys() {
            for (l, level) in k.levels.iter().enumerate() {
                let (Level::Column(c) | Level::MonthUtc(c) | Level::Scaled(c, _)) = level;
                let plain = matches!(level, Level::Column(_))
                    && matches!(k.method, Method::Btree | Method::Hash)
                    && k.opclasses.get(l).is_some_and(|o| o == was);
                if *c == at && !plain {
                    return Err(Error::new(format!(
                        "{what}: index \"{}\" keys the column otherwise than by its type's default \
                         B-tree or hash operator class, which the snail does not carry to another \
                         type",
                        k.name
                    )));
                }
            }
        }
        // Each expression an index keys over the column typed again over its new type.
        let rekeyed: Vec<(usize, Column)> = {
            let mut columns = t.columns.clone();
            columns[at].ty = new.ty;
            columns[at].domain = new.domain.clone();
            columns[at].collation = new.collation.clone();
            columns[at].library = new.library.clone();
            let column = columns[at].name.clone();
            let mut out = Vec::new();
            for (h, x) in columns.iter().enumerate() {
                let Some(g) = x.generated.as_ref().filter(|_| x.is_keyed()) else {
                    continue;
                };
                // The whole row is made again of the table's columns once the change is done.
                if keeps_whole_row(x, &t.name) {
                    continue;
                }
                if !references(&g.expr).contains(&column) {
                    continue;
                }
                let over = self.over_columns(&t.name, &columns);
                let mut kept = crate::read::partial::keyed(&over, &t.name, &g.expr, &x.name, false)?;
                kept.generated = x.generated.clone();
                for k in t.keys() {
                    for (l, level) in k.levels.iter().enumerate() {
                        let keys_it = matches!(level, Level::Column(c) if *c == h);
                        if keys_it && kept.ty != x.ty && k.opclasses.get(l).map(String::as_str) != Some(x.ty.default_opclass()) {
                            return Err(Error::new(format!(
                                "{what}: index \"{}\" keys an expression of the column otherwise than \
                                 by its type's default B-tree or hash operator class, which the snail \
                                 does not carry to another type",
                                k.name
                            )));
                        }
                    }
                }
                out.push((h, kept));
            }
            out
        };
        let t = self.table_mut(name).unwrap();
        for k in t
            .primary
            .iter_mut()
            .chain(t.uniques.iter_mut())
            .chain(t.indexes.iter_mut())
        {
            for (l, level) in k.levels.iter().enumerate() {
                if matches!(level, Level::Column(c) if *c == at) {
                    k.opclasses[l] = now.to_string();
                }
                let retyped = rekeyed.iter().find(|(h, kept)| {
                    matches!(level, Level::Column(c) if c == h) && kept.ty != t.columns[*h].ty
                });
                if let Some((_, kept)) = retyped {
                    k.opclasses[l] = kept.ty.default_opclass().to_string();
                }
            }
        }
        for (h, kept) in rekeyed.iter().cloned() {
            if t.columns[h].ty != kept.ty || t.columns[h].collation != kept.collation {
                t.columns[h] = kept;
            }
        }
        let c = &mut t.columns[at];
        c.ty = new.ty;
        c.domain = new.domain;
        c.collation = new.collation;
        c.library = new.library;
        c.dims = new.dims;
        // Its storage and compression are the new type's.
        let s = t.settings.column_mut(number);
        s.storage = None;
        s.compression = None;
        Ok(())
    }

    /// The forms of ALTER TABLE, as `alter_table` names them.
    fn altered(&mut self, tokens: &[Token], object: &str) -> Result<Vec<String>> {
        let mut c = Cursor::new(tokens);
        c.kws(&["ALTER", "TABLE"]);
        let if_exists = c.kws(&["IF", "EXISTS"]);
        c.kw("ONLY");
        let name = c.name()?;
        let schema = schema_of(&name).to_string();
        let mut notices = Vec::new();
        // ALTER TABLE renames a sequence as ALTER SEQUENCE does.
        let sequence = self.sequences.iter().any(|s| s.name == self.relation_key(&name));
        if sequence && c.kws(&["RENAME", "TO"]) {
            let to = renamed_to(&mut c, &format!("ALTER TABLE {name}"))?;
            return self.altered_relation(&name, if_exists, 'S', IndexAction::Rename(to));
        }
        let view = self.views.iter().position(|v| v.name == self.relation_key(&name));
        if let (Some(at), true) = (view, c.is("RENAME")) {
            if !Cursor::word_is(c.peek_at(1), "TO") && !Cursor::word_is(c.peek_at(1), "CONSTRAINT") {
                c.kw("RENAME");
                c.kw("COLUMN");
                let from = c.ident()?;
                if !c.kw("TO") {
                    return Err(c.wanted("TO"));
                }
                let to = c.ident()?;
                end(&c, &format!("ALTER TABLE {name}"))?;
                self.rename_view_column(at, &from, &to)?;
                return Ok(notices);
            }
        }
        if self.table(&name).is_none() {
            let persistence = c.is("SET")
                && (Cursor::word_is(c.peek_at(1), "LOGGED")
                    || Cursor::word_is(c.peek_at(1), "UNLOGGED"));
            if persistence && self.views.iter().any(|v| v.name == self.relation_key(&name)) {
                return Err(Error::coded(
                    "42809",
                    format!(
                        "ALTER action {} cannot be performed on relation \"{}\"\nDETAIL:  This \
                         operation is not supported for views.",
                        c.rest().to_uppercase(),
                        bare(&name)
                    ),
                ));
            }
            if if_exists {
                notices.push(format!("relation \"{}\" does not exist, skipping", bare(&name)));
                return Ok(notices);
            }
            return Err(Error::new(format!("relation \"{name}\" does not exist")));
        }
        for (words, logged) in [(["SET", "LOGGED"], true), (["SET", "UNLOGGED"], false)] {
            if c.kws(&words) {
                end(&c, &format!("ALTER TABLE {name}"))?;
                self.set_persistence(&name, logged)?;
                return Ok(notices);
            }
        }
        if c.kws(&["RENAME", "TO"]) {
            let to = renamed_to(&mut c, &format!("ALTER TABLE {name}"))?;
            self.rename_table(&name, &to)?;
            return Ok(notices);
        }
        if c.is("RENAME") && !Cursor::word_is(c.peek_at(1), "CONSTRAINT") {
            c.kw("RENAME");
            c.kw("COLUMN");
            let from = c.ident()?;
            if !c.kw("TO") {
                return Err(c.wanted("TO"));
            }
            let to = c.ident()?;
            end(&c, &format!("ALTER TABLE {name}"))?;
            self.rename_column(&name, &from, &to)?;
            return Ok(notices);
        }
        if c.kws(&["VALIDATE", "CONSTRAINT"]) {
            let n = c.ident()?;
            end(&c, &format!("ALTER TABLE {name}"))?;
            let t = self.table_mut(&name).unwrap();
            if let Some(k) = t.foreign_keys.iter_mut().find(|k| k.name == n) {
                if !k.enforced {
                    return Err(Error::new(format!(
                        "cannot validate NOT ENFORCED constraint \"{n}\" of relation \"{}\"",
                        bare(&name)
                    )));
                }
                k.valid = true;
                return Ok(notices);
            }
            let k = t.checks.iter_mut().find(|k| k.name == n).ok_or_else(|| {
                Error::new(format!(
                    "constraint \"{n}\" of relation \"{name}\" does not exist"
                ))
            })?;
            k.valid = true;
            return Ok(notices);
        }
        // A foreign key's deferrability or enforceability changed, or a not-null's inheritability,
        // as 18.6's ATExecAlterConstraint changes it.
        if c.is("ALTER") && Cursor::word_is(c.peek_at(1), "CONSTRAINT") {
            c.kws(&["ALTER", "CONSTRAINT"]);
            let n = c.ident()?;
            let what = format!("ALTER TABLE {name} ALTER CONSTRAINT {n}");
            // INHERIT is a form of its own; NO INHERIT one of the attributes.
            let inherit = match &c.t[c.i..] {
                [t] if Cursor::word_is(Some(t), "INHERIT") => {
                    c.i += 1;
                    Some(true)
                }
                rest => rest
                    .windows(2)
                    .position(|w| Cursor::word_is(Some(&w[0]), "NO") && Cursor::word_is(Some(&w[1]), "INHERIT"))
                    .map(|p| {
                        c.t.drain(c.i + p..c.i + p + 2);
                        false
                    }),
            };
            let (deferrable, deferred, enforced, not_valid) = constraint_attributes(&mut c, true, &what)?;
            if not_valid {
                return Err(Error::coded("0A000", "constraints cannot be altered to be NOT VALID"));
            }
            end(&c, &what)?;
            let relation = bare(&name).to_string();
            let t = self.table(&name).unwrap();
            let foreign = t.foreign_keys.iter().any(|k| k.name == n);
            let held = foreign
                || t.checks.iter().any(|k| k.name == n)
                || t.keys().any(|k| k.name == n && (k.constraint.is_some() || k.exclusion.is_some()))
                || (0..t.columns.len()).any(|i| t.columns[i].not_null && t.not_null_name(i) == n);
            if !held {
                return Err(Error::coded(
                    "42704",
                    format!("constraint \"{n}\" of relation \"{relation}\" does not exist"),
                ));
            }
            let deferring = deferrable.is_some() || deferred.is_some();
            if deferring && !foreign {
                return Err(Error::coded(
                    "42809",
                    format!("constraint \"{n}\" of relation \"{relation}\" is not a foreign key constraint"),
                ));
            }
            if enforced.is_some() && !foreign {
                return Err(Error::coded(
                    "42809",
                    format!("cannot alter enforceability of constraint \"{n}\" of relation \"{relation}\""),
                ));
            }
            if let Some(inherit) = inherit {
                let not_null = (0..t.columns.len()).any(|i| t.columns[i].not_null && t.not_null_name(i) == n);
                if !not_null {
                    return Err(Error::coded(
                        "42809",
                        format!("constraint \"{n}\" of relation \"{relation}\" is not a not-null constraint"),
                    ));
                }
                let key = t.name.clone();
                let was = self.hierarchy.no_inherits(&key, &n);
                // NO INHERIT leaves each child's constraint of the name its own.
                if !inherit && !was {
                    let children: Vec<String> = self
                        .hierarchy
                        .inherits
                        .iter()
                        .filter(|i| i.parent == key)
                        .map(|i| i.child.clone())
                        .collect();
                    for c in children {
                        match self.hierarchy.local.iter_mut().find(|l| l.table == c) {
                            Some(l) if l.constraints.contains(&n) => {}
                            Some(l) => l.constraints.push(n.clone()),
                            None => self.hierarchy.local.push(crate::hierarchy::Local {
                                table: c,
                                columns: Vec::new(),
                                constraints: vec![n.clone()],
                            }),
                        }
                    }
                }
                self.hierarchy.no_inherit.retain(|(t, k)| !(*t == key && *k == n));
                if !inherit {
                    self.hierarchy.no_inherit.push((key, n.clone()));
                }
            }
            let t = self.table_mut(&name).unwrap();
            let Some(k) = t.foreign_keys.iter_mut().find(|k| k.name == n) else {
                return Ok(notices);
            };
            // NOT ENFORCED leaves the key unvalidated; ENFORCED again validates it over the rows.
            if let Some(e) = enforced.filter(|e| *e != k.enforced) {
                k.enforced = e;
                k.valid = e;
            }
            if deferring {
                k.deferrable = deferrable == Some(true) || deferred == Some(true);
                k.deferred = deferred == Some(true);
            }
            return Ok(notices);
        }
        if let Some(said) = self.altered_table(&name, &mut c, notices.clone())? {
            return Ok(said);
        }
        // A column's default set or dropped: what fills it where a row gives it none, no row held
        // moving.
        if c.kw("ALTER") {
            c.kw("COLUMN");
            let column = c.ident()?;
            let set = if c.kws(&["SET", "DEFAULT"]) {
                let mut e = c.expr_until(&[])?;
                let over = Over::columns(self.table(&name).map_or(&[][..], |t| &t.columns));
                self.pin_over(&mut e, &over);
                Some(e)
            } else if c.kws(&["DROP", "DEFAULT"]) {
                None
            } else {
                return self.alter_column(&name, &column, &mut c, object, notices);
            };
            end(&c, &format!("ALTER TABLE {name}"))?;
            let relation = bare(&name).to_string();
            let t = self.table_mut(&name).unwrap();
            let at = t.columns.iter().position(|x| x.name == column).ok_or_else(|| {
                Error::new(format!(
                    "column \"{column}\" of relation \"{relation}\" does not exist"
                ))
            })?;
            // A constant is cast to the column's type as it is set, as PostgreSQL's parser casts
            // it: refused where the column's input refuses it. A fold's copy of the statement is
            // read by the literal each mark stands for.
            if let (Some(e), Ok(table)) = (set.as_ref().filter(|e| constant(e)), finish_table(t)) {
                let e = crate::deparse::analyze::unmarked_expr(e);
                let e = e.as_ref().or(set.as_ref()).unwrap();
                if let Err(why) = crate::read::statement::datum(e, &table, at) {
                    if why.sqlstate().is_some_and(|code| code.starts_with("22")) {
                        return Err(why);
                    }
                }
            }
            let col = &mut t.columns[at];
            if col.identity.is_some() {
                return Err(Error::new(format!(
                    "column \"{column}\" of relation \"{relation}\" is an identity column"
                )));
            }
            if col.generated.is_some() {
                return Err(Error::new(format!(
                    "column \"{column}\" of relation \"{relation}\" is a generated column"
                )));
            }
            col.default = set;
            return Ok(notices);
        }
        let constraint = |c: &Cursor| {
            ["CONSTRAINT", "CHECK", "FOREIGN", "PRIMARY", "UNIQUE", "EXCLUDE", "NOT"]
                .iter()
                .any(|k| c.is(k))
        };
        // Columns dropped, alone or beside columns added, a comma apart: every DROP before every
        // ADD, as PostgreSQL's passes run them.
        let start = c.i;
        let mut actions = Vec::new();
        while !c.done() {
            actions.push(c.item());
        }
        c.i = start;
        let drops_column =
            |t: &[Token]| Cursor::word_is(t.first(), "DROP") && !Cursor::word_is(t.get(1), "CONSTRAINT");
        if actions.iter().any(|t| drops_column(t)) {
            let mut dropped = Vec::new();
            let mut added = Vec::new();
            for action in actions {
                let mut a = Cursor { t: action, i: 0 };
                if a.kw("DROP") {
                    a.kw("COLUMN");
                    dropped.push(a);
                } else if a.kw("ADD") && (a.kw("COLUMN") || !constraint(&a)) {
                    added.push(a);
                } else {
                    return Err(Error::new(format!(
                        "ALTER TABLE {object}: a DROP COLUMN beside an action other than ADD \
                         COLUMN is not read"
                    )));
                }
            }
            for mut a in dropped {
                let if_exists = a.kws(&["IF", "EXISTS"]);
                let column = a.ident()?;
                let cascade = a.kw("CASCADE");
                if !cascade {
                    a.kw("RESTRICT");
                }
                end(&a, &format!("ALTER TABLE {name} DROP COLUMN {column}"))?;
                notices = self.drop_named_column(&name, &column, if_exists, cascade, notices)?;
            }
            for mut a in added {
                let if_not_exists = a.kws(&["IF", "NOT", "EXISTS"]);
                notices = self.add_column(&name, &a.rest(), if_not_exists, notices)?;
            }
            return Ok(notices);
        }
        if !c.kw("ADD") {
            return Err(Error::new(format!(
                "ALTER TABLE {object}: only ADD COLUMN, DROP COLUMN, ADD CHECK, ADD FOREIGN KEY, \
                 VALIDATE CONSTRAINT, CLUSTER ON, and ALTER COLUMN's SET DEFAULT and DROP DEFAULT \
                 are read"
            )));
        }
        // Columns added, each with COLUMN or with no constraint's word after ADD, one or several a
        // comma apart.
        if c.is("COLUMN") || !constraint(&c) {
            c.i -= 1;
            let mut actions = Vec::new();
            while !c.done() {
                actions.push(c.item());
            }
            for action in actions {
                let mut a = Cursor { t: action, i: 0 };
                if !a.kw("ADD") || !(a.kw("COLUMN") || !constraint(&a)) {
                    return Err(Error::new(format!(
                        "ALTER TABLE {object}: an ADD COLUMN beside another action is not read"
                    )));
                }
                let if_not_exists = a.kws(&["IF", "NOT", "EXISTS"]);
                notices = self.add_column(&name, &a.rest(), if_not_exists, notices)?;
            }
            return Ok(notices);
        }
        let at = c.i;
        if let Some(r) = table_key_reference(&mut c, &format!("ALTER TABLE {name}"))? {
            end(&c, &format!("ALTER TABLE {name} ADD FOREIGN KEY"))?;
            if let Some(k) = self.crossing(&name, &r)? {
                self.push_check_name(qualified(&schema, &k.name));
                self.table_mut(&name).unwrap().crossing.push(k);
                return Ok(notices);
            }
            let k = self.reference(&name, r, false)?;
            parting(&name, &self.table(&name).unwrap().foreign_keys, &k)?;
            self.push_check_name(qualified(&schema, &k.name));
            self.table_mut(&name).unwrap().foreign_keys.push(k);
            return Ok(notices);
        }
        c.i = at;
        let given = if c.kw("CONSTRAINT") {
            Some(c.ident()?)
        } else {
            None
        };
        // A NOT NULL under a name or none: its column's, as SET NOT NULL gives it, the name given
        // kept; on a column holding one, refused where the name or NO INHERIT differ.
        if c.kws(&["NOT", "NULL"]) {
            let column = c.ident()?;
            let no_inherit = c.kws(&["NO", "INHERIT"]);
            end(&c, &format!("ALTER TABLE {name} ADD NOT NULL"))?;
            let relation = bare(&name).to_string();
            let t = self.table(&name).unwrap();
            let key = t.name.clone();
            let Some(at) = t.columns.iter().position(|x| x.name == column && !x.is_keyed()) else {
                return Err(Error::coded(
                    "42703",
                    format!("column \"{column}\" of relation \"{relation}\" does not exist"),
                ));
            };
            if t.columns[at].not_null {
                let held = t.not_null_name(at);
                if self.hierarchy.no_inherits(&key, &held) != no_inherit {
                    return Err(Error::coded(
                        "55000",
                        format!(
                            "cannot change NO INHERIT status of NOT NULL constraint \"{held}\" on \
                             relation \"{relation}\"\nHINT:  You might need to make the existing \
                             constraint inheritable using ALTER TABLE ... ALTER CONSTRAINT ... INHERIT."
                        ),
                    ));
                }
                if let Some(n) = given.filter(|n| *n != held) {
                    return Err(Error::coded(
                        "55000",
                        format!(
                            "cannot create not-null constraint \"{n}\" on column \"{column}\" of table \
                             \"{relation}\"\nDETAIL:  A not-null constraint named \"{held}\" already \
                             exists for this column."
                        ),
                    ));
                }
                return Ok(notices);
            }
            let taken = |n: &str| {
                self.constraint(&schema, n)
                    || self.tables.iter().any(|t| {
                        schema_of(&t.name) == schema && t.not_null_names.iter().any(|(_, x)| x == n)
                    })
            };
            if let Some(n) = given.as_ref().filter(|n| taken(n)) {
                return Err(Error::coded(
                    "42710",
                    format!("constraint \"{n}\" for relation \"{relation}\" already exists"),
                ));
            }
            let t = self.table_mut(&name).unwrap();
            t.columns[at].not_null = true;
            if let Some(n) = given {
                t.not_null_names.retain(|(c, _)| *c != column);
                t.not_null_names.push((column.clone(), n));
            }
            Self::name_not_nulls(self);
            if no_inherit {
                let n = self.table(&name).unwrap().not_null_name(at);
                self.hierarchy.no_inherit.push((key, n));
            }
            return Ok(notices);
        }
        if c.is("UNIQUE") || c.is("PRIMARY") || c.is("EXCLUDE") {
            let named = given.map_or(String::new(), |n| {
                format!("CONSTRAINT \"{}\" ", n.replace('"', "\"\""))
            });
            self.add_key(&name, &format!("{named}{}", c.rest()))?;
            return Ok(notices);
        }
        if !c.kw("CHECK") {
            return Err(Error::new(format!(
                "ALTER TABLE {object} ADD {}: only a CHECK, a FOREIGN KEY, a UNIQUE or a PRIMARY \
                 KEY is added",
                c.rest()
            )));
        }
        let mut expr = expression(&c.group()?)?;
        let over = Over::columns(self.table(&name).map_or(&[][..], |t| &t.columns));
        self.pin_over(&mut expr, &over);
        let mut valid = true;
        let mut enforced = true;
        let mut no_inherit = false;
        while !c.done() {
            if c.kws(&["NOT", "VALID"]) {
                valid = false;
            } else if c.kws(&["NOT", "ENFORCED"]) {
                enforced = false;
            } else if c.kw("ENFORCED") {
            } else if c.kws(&["NO", "INHERIT"]) {
                no_inherit = true;
            } else {
                return Err(Error::new(format!(
                    "ALTER TABLE {name} ADD CHECK: {} is not read",
                    c.rest()
                )));
            }
        }
        let t = self.table(&name).unwrap();
        named_in(&name, &expr, &|c| t.columns.iter().any(|x| x.name == c))?;
        unqualified(&mut expr);
        let n = match given {
            Some(n) => {
                if t.checks.iter().any(|k| k.name == n)
                    || t.primary.iter().chain(&t.uniques).any(|k| k.name == n)
                    || t.indexes.iter().any(|k| k.exclusion.is_some() && k.name == n)
                    || t.foreign_keys.iter().any(|k| k.name == n)
                    || (0..t.columns.len()).any(|c| t.columns[c].not_null && t.not_null_name(c) == n)
                    || self.trigger_constraint(&t.name, &n).is_some()
                {
                    return Err(Error::new(format!(
                        "constraint \"{n}\" for relation \"{}\" already exists", bare(&name)
                    )));
                }
                n
            }
            None => {
                let refs = references(&expr);
                let col = match refs.as_slice() {
                    [one] => Some(one.as_str()),
                    _ => None,
                };
                choose(bare(&name), col, "check", &|n| self.constraint(&schema, n))
            }
        };
        self.push_check_name(qualified(&schema, &n));
        if no_inherit {
            let key = self.table(&name).unwrap().name.clone();
            self.hierarchy.no_inherit.push((key, n.clone()));
        }
        self.table_mut(&name).unwrap().checks.push(Check {
            name: n,
            expr,
            enforced,
            valid: valid && enforced,
        });
        Ok(notices)
    }

    /// A CREATE TABLE's LIKE items written out, as 18.6's transformTableLikeClause writes them in
    /// their places among its columns: its tokens with each written out, and what `like_written`
    /// gives besides. None where it holds no LIKE. Where IF NOT EXISTS finds the table, its LIKE
    /// items are left out unread, as 18.6 skips the statement before it opens their tables.
    fn liked(&self, tokens: &[Token]) -> Result<Option<(Vec<Token>, Liked)>> {
        let mut c = Cursor::new(tokens);
        if !c.kws(&["CREATE", "TABLE"]) {
            return Ok(None);
        }
        let if_not_exists = c.kws(&["IF", "NOT", "EXISTS"]);
        let table = c.name()?;
        if c.peek() != Some(&Token::LParen) {
            return Ok(None);
        }
        let open = c.i;
        let items = c.items()?;
        let like = |t: &[Token]| Cursor::word_is(t.first(), "LIKE");
        if !items.iter().any(|t| like(t)) {
            return Ok(None);
        }
        let standing = self.table(&table).is_some()
            || self.relation(schema_of(&table), bare(&table))
            || self.composite_named(&table);
        let mut liked = Liked::default();
        let mut elements: Vec<Vec<Token>> = Vec::new();
        for item in items {
            if !like(&item) {
                elements.push(item);
                continue;
            }
            if if_not_exists && standing {
                continue;
            }
            let mut l = Cursor { t: item, i: 1 };
            let source = l.name()?;
            let mut options = 0u16;
            loop {
                let including = match (l.kw("INCLUDING"), l.kw("EXCLUDING")) {
                    (true, _) => true,
                    (_, true) => false,
                    _ => break,
                };
                let word = match l.peek() {
                    Some(Token::Word(w)) if w.quote_style.is_none() => w.value.to_lowercase(),
                    Some(t) => return Err(Error::new(format!("syntax error at or near \"{t}\""))),
                    None => return Err(Error::new("syntax error at end of input")),
                };
                let bits = match LIKE_OPTIONS.iter().position(|o| *o == word) {
                    Some(at) => 1 << at,
                    None if word == "all" => u16::MAX,
                    None => {
                        return Err(Error::new(format!("syntax error at or near \"{}\"", l.t[l.i])))
                    }
                };
                l.i += 1;
                options = match including {
                    true => options | bits,
                    false => options & !bits,
                };
            }
            if !l.done() {
                return Err(Error::new(format!("syntax error at or near \"{}\"", l.t[l.i])));
            }
            for column in self.like_written(&table, &source, options, &mut liked)? {
                let tokens = crate::read::image::read_plain(&column)?;
                elements.push(Cursor::new(&tokens).t);
            }
        }
        // The CHECKs it copies, after every column and constraint written.
        for check in &liked.checks {
            let tokens = crate::read::image::read_plain(check)?;
            elements.push(Cursor::new(&tokens).t);
        }
        let mut out: Vec<Token> = c.t[..open + 1].to_vec();
        for (n, element) in elements.into_iter().enumerate() {
            if n > 0 {
                out.push(Token::Comma);
            }
            out.extend(element);
        }
        out.push(Token::RParen);
        out.extend_from_slice(&c.t[c.i..]);
        Ok(Some((out, liked)))
    }

    /// What a CREATE TABLE's LIKE items copy once the table `table` is made: its columns' array
    /// dimensions none, as 18.6's copy keeps none; then each statement in turn, and the comment
    /// on the index it makes.
    fn like_made(&mut self, table: &str, liked: Liked) -> Result<Vec<String>> {
        use crate::read::calls::quote_ident as q;
        let t = self.table_mut(table).expect("the table made");
        for c in t.columns.iter_mut().filter(|c| liked.columns.contains(&c.name)) {
            c.dims = 0;
        }
        let mut notices = Vec::new();
        for (statement, comment) in liked.after {
            // A comment is read once the statement has given its objects their OIDs.
            if statement.starts_with("COMMENT ON") {
                self.copied_comments.push(statement);
                continue;
            }
            let names = |d: &Self| -> Vec<String> {
                d.table(table).map_or_else(Vec::new, |t| t.keys().map(|k| k.name.clone()).collect())
            };
            let had = names(self);
            let tokens = statements(&statement)?.into_iter().next().unwrap_or_default();
            notices.extend(self.apply(&tokens)?);
            let made = names(self).into_iter().find(|n| !had.contains(n));
            if let (Some(text), Some(index)) = (comment, made) {
                self.copied_comments.push(format!(
                    "COMMENT ON INDEX {}.{} IS '{}'",
                    q(schema_of(table)),
                    q(&index),
                    text.replace('\'', "''")
                ));
            }
        }
        Ok(notices)
    }

    /// The columns a CREATE TABLE of `table` writes for `LIKE source` with `options`
    /// (`LIKE_OPTIONS`' bits), as 18.6 copies them: each of the source's columns by its name and
    /// type, its collation and its NOT NULL by its name, then what the options take, its DEFAULT,
    /// generation, identity with a sequence of its own, STORAGE and COMPRESSION. Into `liked` go
    /// its CHECKs by their names, and the statements 18.6 runs once the table is made: the
    /// comments, and the keys and indexes, named for the new table, each with its index's comment.
    /// A composite type gives its fields alone. Refused as 18.6 refuses a relation of another kind,
    /// or none; a view by name.
    fn like_written(
        &self,
        table: &str,
        source: &str,
        options: u16,
        liked: &mut Liked,
    ) -> Result<Vec<String>> {
        use crate::read::calls::quote_ident as q;
        let bit = |o: &str| LIKE_OPTIONS.iter().position(|x| *x == o).unwrap();
        let has = |o: &str| options & (1 << bit(o)) != 0;
        let named = |key: &str| match key.split_once('.') {
            Some((s, o)) => format!("{}.{}", q(s), q(o)),
            None => q(key),
        };
        let quoted = |text: &str| format!("'{}'", text.replace('\'', "''"));
        let new = named(table);
        let key = self.relation_key(source);
        let Some(t) = self.table(&key) else {
            let typed = self.type_key(source);
            if let Some(TypeKind::Composite { fields }) =
                self.types.iter().find(|t| t.name == typed).map(|t| &t.kind)
            {
                liked.columns.extend(fields.iter().map(|f| f.0.clone()));
                return Ok(fields
                    .iter()
                    .map(|(n, ty, collation)| {
                        let collate =
                            collation.as_deref().map(|k| format!(" COLLATE {}", named(k)));
                        format!("{} {ty}{}", q(n), collate.unwrap_or_default())
                    })
                    .collect());
            }
            let (schema, own) = (schema_of(&key), bare(&key));
            let refused = |kind: &str| {
                Error::coded(
                    "42809",
                    format!(
                        "relation \"{own}\" is invalid in LIKE clause\nDETAIL:  This operation is \
                         not supported for {kind}."
                    ),
                )
            };
            return Err(match self.relation_kind(schema, own) {
                Some('S') => refused("sequences"),
                Some('i') => refused("indexes"),
                Some('v') => Error::new(format!(
                    "LIKE {source} is refused: a view's columns are typed by its question as it is \
                     read, and the snail keeps no types of them to copy"
                )),
                _ if source.contains('.') && is_beside(schema) => Error::new(format!(
                    "LIKE {source} is refused: it names a table of the snail of schema \
                     \"{schema}\", and a snail's DDL reads its own tables alone"
                )),
                _ => Error::new(format!("relation \"{source}\" does not exist")),
            });
        };
        let description = |target: Commented| -> Option<String> {
            let found = self.commented(&target).ok()?;
            self.described
                .iter()
                .find(|d| (d.objoid, d.classoid, d.column.clone()) == found)
                .map(|d| d.text.clone())
        };
        let (schema, own) = (schema_of(&t.name).to_string(), bare(&t.name).to_string());
        // The comment on a constraint of the source, on the new table's of that name.
        let constraint_comment = |n: &str| {
            let on = t.name.clone();
            let target = Commented::Constraint { name: n.to_string(), on, domain: false };
            description(target).map(|text| {
                (format!("COMMENT ON CONSTRAINT {} ON {new} IS {}", q(n), quoted(&text)), None)
            })
        };
        let mut columns = Vec::new();
        for (i, c) in t.columns.iter().enumerate() {
            let set = t.settings.column(crate::catalog::number_past(&t.dropped, i));
            let mut d = format!("{} {}", q(&c.name), written_type(c));
            if let Some(s) = set.and_then(|s| s.storage).filter(|_| has("storage")) {
                let word = match s {
                    'p' => "plain",
                    'e' => "external",
                    'm' => "main",
                    _ => "extended",
                };
                d.push_str(&format!(" STORAGE {word}"));
            }
            if set.and_then(|s| s.compression).is_some() && has("compression") {
                d.push_str(" COMPRESSION pglz");
            }
            if let Some(k) = &c.collation {
                d.push_str(&format!(" COLLATE {}", named(k)));
            }
            if c.not_null {
                d.push_str(&format!(" CONSTRAINT {} NOT NULL", q(&t.not_null_name(i))));
            }
            match (&c.default, &c.generated, &c.identity) {
                (Some(e), None, None) if has("defaults") => {
                    d.push_str(&format!(" DEFAULT {}", crate::read::image::written(e)))
                }
                (_, Some(g), _) if has("generated") => d.push_str(&format!(
                    " GENERATED ALWAYS AS ({}) {}",
                    crate::read::image::written(&g.expr),
                    if g.stored { "STORED" } else { "VIRTUAL" }
                )),
                (_, _, Some(id)) if has("identity") => {
                    let s = self.sequences.iter().find(|s| s.name == id.sequence);
                    let given = s.map_or_else(String::new, |s| {
                        format!(
                            " (INCREMENT BY {} MINVALUE {} MAXVALUE {} START WITH {} CACHE {} \
                             {}CYCLE)",
                            s.increment,
                            s.min,
                            s.max,
                            s.start,
                            s.cache,
                            if s.cycle { "" } else { "NO " }
                        )
                    });
                    let always = if id.always { "ALWAYS" } else { "BY DEFAULT" };
                    d.push_str(&format!(" GENERATED {always} AS IDENTITY{given}"));
                }
                _ => {}
            }
            columns.push(d);
            liked.columns.push(c.name.clone());
            if has("comments") {
                let parts = vec![schema.clone(), own.clone(), c.name.clone()];
                if let Some(text) = description(Commented::Column(parts)) {
                    let column = format!("{new}.{}", q(&c.name));
                    let comment = format!("COMMENT ON COLUMN {column} IS {}", quoted(&text));
                    liked.after.push((comment, None));
                }
                if c.not_null {
                    liked.after.extend(constraint_comment(&t.not_null_name(i)));
                }
            }
        }
        if has("constraints") {
            for k in &t.checks {
                let unenforced = if k.enforced { "" } else { " NOT ENFORCED" };
                let check = format!(
                    "CONSTRAINT {} CHECK ({}){unenforced}",
                    q(&k.name),
                    crate::read::image::written(&k.expr)
                );
                liked.checks.push(check);
                if has("comments") {
                    liked.after.extend(constraint_comment(&k.name));
                }
            }
        }
        if has("indexes") {
            for k in t.keys() {
                let comment = match has("comments") {
                    true => description(Commented::Relation {
                        word: "INDEX",
                        schema: Some(schema.clone()),
                        own: k.name.clone(),
                    }),
                    false => None,
                };
                liked.after.push((self.key_written(t, k, &new), comment));
            }
        }
        Ok(columns)
    }

    /// The statement that makes the key or index `k` of the table `t` again on the table `new`, as
    /// 18.6's generateClonedIndexStmt makes it, its name left for the new table's to be chosen: a
    /// key or an EXCLUDE added to it, any other index made on it.
    fn key_written(&self, t: &Declared, k: &Keyed, new: &str) -> String {
        use crate::read::calls::quote_ident as q;
        let column = |c: usize| q(&t.columns[c].name);
        let mut levels = Vec::new();
        for (i, l) in k.levels.iter().enumerate() {
            // A column by its name; an expression, or a column with a collation, as written.
            let mut level = match (l, k.keys.get(i)) {
                (Level::Column(c), Some(key)) if *key != t.columns[*c].name => key.clone(),
                (Level::Column(c), _) => column(*c),
                (_, key) => key.cloned().unwrap_or_default(),
            };
            if k.constraint.is_none() {
                let ty = t.columns[l.column()].ty;
                let default = match k.method {
                    Method::Btree => Some(ty.default_opclass().to_string()),
                    m => crate::methods::opclass(m, ty, None, self.release).ok(),
                };
                let params = k.params.get(i).cloned().flatten();
                if matches!(l, Level::Column(_))
                    && (params.is_some() || default.as_ref() != Some(&k.opclasses[i]))
                {
                    level.push_str(&format!(" {}", k.opclasses[i]));
                }
                if let Some(p) = params {
                    level.push_str(&format!("({p})"));
                }
                if k.desc[i] {
                    level.push_str(" DESC");
                }
                if k.nulls_first[i] {
                    level.push_str(if k.desc[i] { " NULLS LAST" } else { " NULLS FIRST" });
                }
            }
            if let Some(x) = &k.exclusion {
                match &k.constraint {
                    Some(_) if i + 1 == k.levels.len() => level.push_str(" WITHOUT OVERLAPS"),
                    Some(_) => {}
                    None => level.push_str(&format!(" WITH {}", x.operators[i])),
                }
            }
            levels.push(level);
        }
        let include = match k.include.is_empty() {
            true => String::new(),
            false => {
                let include: Vec<String> = k.include.iter().map(|c| column(*c)).collect();
                format!(" INCLUDE ({})", include.join(", "))
            }
        };
        let with = match k.options.is_empty() {
            true => String::new(),
            false => {
                let options: Vec<String> = k
                    .options
                    .iter()
                    .map(|(n, v)| format!("{} = '{}'", q(n), v.replace('\'', "''")))
                    .collect();
                format!(" WITH ({})", options.join(", "))
            }
        };
        let distinct = if k.nulls_distinct { "" } else { " NULLS NOT DISTINCT" };
        let deferrable = |d: bool| if d { " DEFERRABLE" } else { "" };
        let levels = levels.join(", ");
        match (&k.constraint, &k.exclusion) {
            (Some(c), _) => format!(
                "ALTER TABLE {new} ADD {}{distinct} ({levels}){include}{with}{}",
                if c.primary { "PRIMARY KEY" } else { "UNIQUE" },
                deferrable(c.deferrable)
            ),
            (None, Some(x)) => format!(
                "ALTER TABLE {new} ADD EXCLUDE USING {} ({levels}){include}{with}{}{}",
                k.method.name(),
                k.predicate.as_ref().map(|p| format!(" WHERE ({p})")).unwrap_or_default(),
                deferrable(x.deferrable)
            ),
            (None, None) => format!(
                "CREATE {}INDEX ON {new} USING {} ({levels}){include}{distinct}{with}{}",
                if k.unique { "UNIQUE " } else { "" },
                k.method.name(),
                k.predicate.as_ref().map(|p| format!(" WHERE {p}")).unwrap_or_default()
            ),
        }
    }

    fn create_table(
        &mut self,
        kept: &[Token],
        mut extras: Vec<(String, ColumnExtras)>,
        fks: Vec<KeyReference>,
        without_overlaps: &[usize],
        clauses: TableClauses,
    ) -> Result<Vec<String>> {
        let mut notices = Vec::new();
        let st = Parser::new(&crate::grammar::POSTGRES)
            .with_tokens(kept.to_vec())
            .parse_statement()
            .map(crate::read::image::balanced)?;
        let Statement::CreateTable(t) = &st else {
            return Err(Error::new(
                "CREATE TABLE: sqlparser reads another statement",
            ));
        };
        let name = object_name(&t.name);
        let what = format!("CREATE TABLE {name}");
        read_as_written(kept, &st, &what)?;
        let plain = Statement::CreateTable(
            CreateTableBuilder::new(t.name.clone())
                .columns(t.columns.clone())
                .constraints(t.constraints.clone())
                .if_not_exists(t.if_not_exists)
                .build(),
        );
        if plain.to_string() != st.to_string() {
            let spoken = |s: &Statement| -> Result<Vec<Token>> {
                Ok(crate::read::image::tokens(&crate::read::image::written(s))?
                    .into_iter()
                    .map(|t| t.token)
                    .collect())
            };
            let (a, b) = (spoken(&st)?, spoken(&plain)?);
            let (a, b) = (Cursor::new(&a).t, Cursor::new(&b).t);
            let at = a
                .iter()
                .zip(&b)
                .position(|(x, y)| x != y)
                .unwrap_or(b.len());
            return Err(Error::new(format!(
                "{what}: {} is not read: only a table's columns, its constraints and IF NOT \
                 EXISTS are",
                text(&a[at..(at + 8).min(a.len())])
            )));
        }
        let schema = schema_of(&name).to_string();
        let standing = self.table(&name).is_some()
            || self.relation(&schema, bare(&name))
            || self.composite_named(&name);
        if standing && t.if_not_exists {
            notices.push(format!("relation \"{}\" already exists, skipping", bare(&name)));
            return Ok(notices);
        }
        // Where the table lies, its storage parameters and its access method, in 18.6's order.
        if let Some(s) = &clauses.tablespace {
            tablespace(s)?;
        }
        let options = table_options(clauses.options, true)?;
        if let Some(m) = &clauses.using {
            table_method(m)?;
        }
        if standing {
            return Err(Error::new(format!("relation \"{}\" already exists", bare(&name))));
        }
        if self.type_named(&name) {
            return Err(row_type_taken(&name));
        }
        let mut columns: Vec<Column> = Vec::new();
        let mut keys: Vec<KeySpec> = Vec::new();
        // Each CHECK: its name where written, its expression, NOT ENFORCED, and the column it is
        // written on.
        let mut checks: Vec<(Option<String>, Expr, bool)> = Vec::new();
        // The CHECKs written NO INHERIT, by their places among `checks`.
        let mut uninherited: Vec<usize> = Vec::new();
        let mut excludes: Vec<(sqlparser::ast::ExcludeConstraint, KeyIndex)> = Vec::new();
        let mut serials: Vec<(String, SequenceType)> = Vec::new();
        let mut identities: Vec<(String, SequenceType, bool, Vec<SequenceOption>)> = Vec::new();
        // What it sets of its columns that no row reads, and the names its NOT NULLs are given.
        let mut settings = crate::catalog::Settings {
            options,
            ..Default::default()
        };
        let mut not_null_names: Vec<(String, String)> = Vec::new();
        for c in &t.columns {
            let cname = ident(&c.name);
            let cwhat = format!("{name}.{cname}");
            if columns.iter().any(|x| x.name == cname) {
                return Err(Error::new(format!(
                    "column \"{cname}\" specified more than once"
                )));
            }
            if crate::oids::SYSTEM_COLUMNS.contains(&cname.as_str()) {
                return Err(Error::new(format!(
                    "column name \"{cname}\" conflicts with a system column name"
                )));
            }
            let mut x = match extras.iter().position(|(n, _)| *n == cname) {
                Some(i) => extras.remove(i).1,
                None => ColumnExtras::default(),
            };
            // What each of its keys writes of its index, in turn.
            let mut indexed = std::mem::take(&mut x.keys).into_iter();
            let serial = match &c.data_type {
                DataType::Custom(n, args) if args.is_empty() => match object_name(n).as_str() {
                    "serial" | "serial4" => Some(SequenceType::Int4),
                    "smallserial" | "serial2" => Some(SequenceType::Int2),
                    "bigserial" | "serial8" => Some(SequenceType::Int8),
                    _ => None,
                },
                _ => None,
            };
            let (ty, domain) = match serial {
                Some(s) => (s.column(), None),
                None => self.held(&c.data_type, &cwhat)?,
            };
            let mut col = Column {
                name: cname.clone(),
                ty,
                not_null: false,
                default: None,
                generated: None,
                identity: None,
                collation: None,
                domain,
                library: None,
                dims: crate::pgcatalog::array_dims(&c.data_type),
            };
            let mut nullness: Option<bool> = None;
            for o in &c.options {
                let given = o.name.as_ref().map(ident);
                match &o.option {
                    ColumnOption::NotNull | ColumnOption::Null => {
                        let not = matches!(o.option, ColumnOption::NotNull);
                        if nullness.is_some_and(|n| n != not) {
                            return Err(Error::new(format!(
                                "conflicting NULL/NOT NULL declarations for column \"{cname}\" of table \"{name}\""
                            )));
                        }
                        nullness = Some(not);
                        col.not_null |= not;
                        if let (true, Some(n)) = (not, given) {
                            match not_null_names.iter().find(|(c, _)| *c == cname) {
                                Some((_, m)) if *m != n => {
                                    return Err(Error::coded(
                                        "XX000",
                                        format!(
                                            "conflicting not-null constraint names \"{m}\" and \
                                             \"{n}\""
                                        ),
                                    ))
                                }
                                Some(_) => {}
                                None => not_null_names.push((cname.clone(), n)),
                            }
                        }
                    }
                    ColumnOption::Default(e) => {
                        if col.default.is_some() {
                            return Err(Error::new(format!(
                                "multiple default values specified for column \"{cname}\" of table \"{name}\""
                            )));
                        }
                        col.default = Some(crate::grammar::expression(e.clone()));
                    }
                    ColumnOption::PrimaryKey(p) => keys.push(KeySpec {
                        name: given.or_else(|| p.name.as_ref().map(ident)),
                        primary: true,
                        columns: vec![cname.clone()],
                        include: Vec::new(),
                        nulls_distinct: true,
                        deferrable: deferrable(p.characteristics.as_ref(), &cwhat)?,
                        without_overlaps: false,
                        options: key_options(&indexed.next().unwrap_or_default(), Method::Btree)?,
                    }),
                    ColumnOption::Unique(u) => keys.push(KeySpec {
                        name: given.or_else(|| u.name.as_ref().map(ident)),
                        primary: false,
                        columns: vec![cname.clone()],
                        include: Vec::new(),
                        nulls_distinct: x.unique_nulls_distinct.unwrap_or(true),
                        deferrable: deferrable(u.characteristics.as_ref(), &cwhat)?,
                        without_overlaps: false,
                        options: key_options(&indexed.next().unwrap_or_default(), Method::Btree)?,
                    }),
                    ColumnOption::Check(k) => {
                        if k.no_inherit {
                            uninherited.push(checks.len());
                        }
                        checks.push((
                            given.or_else(|| k.name.as_ref().map(ident)),
                            crate::grammar::expression((*k.expr).clone()),
                            k.enforced != Some(false),
                        ));
                    }
                    ColumnOption::Collation(n) => {
                        let collation = self.collation_key(&object_name(n));
                        if !collatable(ty) {
                            return Err(Error::new(format!(
                                "{cwhat}: COLLATE {collation} on a column that is not text"
                            )));
                        }
                        if !self.kept {
                            match crate::catalog::collation_casing(&collation, &self.collations) {
                                Ok(_) => {}
                                Err(_) if !cfg!(feature = "collations") => {
                                    return Err(Error::new(format!(
                                        "{cwhat}: COLLATE {collation}: {}",
                                        crate::catalog::NOT_HELD
                                    )))
                                }
                                Err(e) => return Err(Error::new(format!("{cwhat}: {e}"))),
                            }
                        }
                        col.library = crate::catalog::library_spec(&collation, &self.collations);
                        col.collation = Some(collation);
                    }
                    ColumnOption::ForeignKey(_) => {
                        return Err(Error::new(format!(
                            "{cwhat}: a FOREIGN KEY is not held yet"
                        )))
                    }
                    other => {
                        return Err(Error::new(format!(
                            "{cwhat}: the option {other} is not read"
                        )))
                    }
                }
            }
            // Its STORAGE and COMPRESSION, as ALTER COLUMN sets them.
            if x.storage.is_some() || x.compression.is_some() {
                let (ty, domain) = (col.ty, col.domain.as_deref());
                let typed = crate::pgcatalog::type_storage_of(&self.so_far(), ty, domain);
                let storage = match &x.storage {
                    Some(w) => storage_set(w, typed, col.ty)?,
                    None => None,
                };
                let compression = match &x.compression {
                    Some(w) => compression_set(w, typed, col.ty)?,
                    None => None,
                };
                if storage.is_some() || compression.is_some() {
                    let s = settings.column_mut(columns.len() as i16 + 1);
                    s.storage = storage;
                    s.compression = compression;
                }
            }
            if let Some(s) = serial {
                if col.default.is_some() {
                    return Err(Error::new(format!(
                        "multiple default values specified for column \"{cname}\" of table \"{name}\""
                    )));
                }
                col.not_null = true;
                serials.push((cname.clone(), s));
            }
            if let Some((always, options)) = x.identity {
                if col.default.is_some() {
                    return Err(Error::new(format!(
                        "both default and identity specified for column \"{cname}\" of table \"{name}\""
                    )));
                }
                let s = match ty {
                    ColumnType::Int2 => SequenceType::Int2,
                    ColumnType::Int4 => SequenceType::Int4,
                    ColumnType::Int8 => SequenceType::Int8,
                    _ => {
                        return Err(Error::new(format!(
                            "{cwhat}: identity column type must be smallint, integer, or bigint"
                        )))
                    }
                };
                col.not_null = true;
                identities.push((cname.clone(), s, always, options));
            }
            if let Some(g) = x.generated {
                if col.default.is_some() {
                    return Err(Error::new(format!(
                        "both default and generation expression specified for column \"{cname}\" of table \"{name}\""
                    )));
                }
                if !identities.iter().all(|(n, ..)| *n != cname) {
                    return Err(Error::new(format!(
                        "both identity and generation expression specified for column \"{cname}\" of table \"{name}\""
                    )));
                }
                col.generated = Some(g);
            }
            columns.push(col);
        }
        // The table's PRIMARY KEYs and UNIQUEs, counted in the order written: whether each is
        // WITHOUT OVERLAPS, and what it writes of its index, read on its access method.
        let mut table_keys = 0;
        let mut overlapping = || -> Result<(bool, Vec<(String, String)>)> {
            table_keys += 1;
            let overlaps = without_overlaps.contains(&(table_keys - 1));
            let method = if overlaps { Method::Gist } else { Method::Btree };
            let index = clauses.keys.get(table_keys - 1).cloned().unwrap_or_default();
            Ok((overlaps, key_options(&index, method)?))
        };
        let mut excluded = clauses.excludes.into_iter();
        for k in &t.constraints {
            match k {
                TableConstraint::PrimaryKey(p) => {
                    let (without_overlaps, options) = overlapping()?;
                    keys.push(KeySpec {
                        name: p.name.as_ref().map(ident),
                        primary: true,
                        columns: key_columns(&p.columns, &name)?,
                        include: p.include.iter().map(ident).collect(),
                        nulls_distinct: true,
                        deferrable: deferrable(p.characteristics.as_ref(), &name)?,
                        without_overlaps,
                        options,
                    })
                }
                TableConstraint::Unique(u) => {
                    if u.index_name.is_some()
                        || u.index_type.is_some()
                        || !u.index_options.is_empty()
                    {
                        return Err(Error::new(format!(
                            "{name}: the constraint {k} is not read"
                        )));
                    }
                    let (without_overlaps, options) = overlapping()?;
                    keys.push(KeySpec {
                        name: u.name.as_ref().map(ident),
                        primary: false,
                        columns: key_columns(&u.columns, &name)?,
                        include: u.include.iter().map(ident).collect(),
                        nulls_distinct: u.nulls_distinct != NullsDistinctOption::NotDistinct,
                        deferrable: deferrable(u.characteristics.as_ref(), &name)?,
                        without_overlaps,
                        options,
                    })
                }
                TableConstraint::Check(c) => {
                    if c.no_inherit {
                        uninherited.push(checks.len());
                    }
                    checks.push((
                        c.name.as_ref().map(ident),
                        crate::grammar::expression((*c.expr).clone()),
                        c.enforced != Some(false),
                    ))
                }
                TableConstraint::ForeignKey(_) => {
                    return Err(Error::new(format!("{name}: a FOREIGN KEY is not held yet")))
                }
                TableConstraint::Exclude(x) => {
                    excludes.push((x.clone(), excluded.next().unwrap_or_default()))
                }
                other => {
                    return Err(Error::new(format!(
                        "{name}: the constraint {other} is not read"
                    )))
                }
            }
        }
        if keys.iter().filter(|k| k.primary).count() > 1 {
            return Err(Error::new(format!(
                "multiple primary keys for table \"{name}\" are not allowed"
            )));
        }
        // The draft's own view of the table, so that the columns' defaults and the sequences their
        // serials and identities make are checked against it.
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        let column_index = |n: &str| names.iter().position(|c| c == n);
        for k in &keys {
            for n in k.columns.iter().chain(&k.include) {
                let Some(i) = column_index(n) else {
                    return Err(Error::new(format!(
                        "column \"{n}\" named in key does not exist"
                    )));
                };
                if columns[i].is_virtual() {
                    return Err(Error::new(format!(
                        "{name}.{n}: a key on a virtual generated column is not supported"
                    )));
                }
            }
            if k.without_overlaps {
                let last = k.columns.last().expect("a key names a column");
                let ty = columns[column_index(last).unwrap()].ty;
                if !crate::spans::is_period(ty) {
                    return Err(Error::new(format!(
                        "column \"{last}\" in WITHOUT OVERLAPS is not a range or multirange type"
                    )));
                }
                if k.columns.len() < 2 {
                    return Err(Error::new(
                        "constraint using WITHOUT OVERLAPS needs at least two columns",
                    ));
                }
            }
        }
        for k in keys.iter().filter(|k| k.primary) {
            for n in &k.columns {
                let i = column_index(n).unwrap();
                columns[i].not_null = true;
            }
        }
        // What a CHECK or a generated column names, read over the table alone.
        let named = self.stood_for.clone().unwrap_or_else(|| name.clone());
        let holds = |c: &str| columns.iter().any(|x| x.name == c);
        for col in &columns {
            if let Some(g) = &col.generated {
                named_in(&named, &g.expr, &holds)?;
                for r in references(&g.expr) {
                    match columns.iter().find(|c| c.name == r) {
                        None => {
                            return Err(Error::new(format!(
                                "{name}.{}: column \"{r}\" does not exist",
                                col.name
                            )))
                        }
                        Some(c) if c.generated.is_some() => {
                            return Err(Error::new(format!(
                                "{name}.{}: cannot use generated column \"{r}\" in column \
                                 generation expression",
                                col.name
                            )))
                        }
                        Some(_) => {}
                    }
                }
            }
        }
        for (_, e, _) in &checks {
            named_in(&named, e, &holds)?;
        }
        for col in &mut columns {
            if let Some(g) = col.generated.as_mut() {
                unqualified(&mut g.expr);
            }
        }
        for (_, e, _) in &mut checks {
            unqualified(e);
        }
        // A field's notation on a column or a literal naming no field, read as a call (W415).
        let typed: Vec<_> = columns.iter().map(|c| (None, c.name.clone(), Some(c.ty))).collect();
        for c in &mut columns {
            if let Some(e) = &mut c.default {
                crate::read::own::noted_expr(e, &[], self.release);
            }
            if let Some(g) = &mut c.generated {
                crate::read::own::noted_expr(&mut g.expr, &typed, self.release);
            }
        }
        for (_, e, _) in &mut checks {
            crate::read::own::noted_expr(e, &typed, self.release);
        }
        // Each DEFAULT, generation and CHECK with its names fixed as the table is made.
        let over = Over::columns(&columns);
        for c in &mut columns {
            if let Some(e) = &mut c.default {
                self.pin(e);
            }
            if let Some(g) = &mut c.generated {
                self.pin_over(&mut g.expr, &over);
            }
        }
        for (_, e, _) in &mut checks {
            self.pin_over(e, &over);
        }
        // The table made whole or not at all: where it is refused, what it added is taken back. The
        // sequences, then the defaults that read them.
        let undo = (
            self.tables.len(),
            self.sequences.len(),
            self.check_names.len(),
            self.strands_at.len(),
        );
        let next = &mut *self;
        let made = (move || -> Result<Vec<String>> {
            next.push_table(Declared {
                name: name.clone(),
                columns: columns.clone(),
                primary: None,
                uniques: Vec::new(),
                checks: Vec::new(),
                indexes: Vec::new(),
                clustered: None,
                foreign_keys: Vec::new(),
                crossing: Vec::new(),
                dropped: Vec::new(),
                not_null_names,
                settings,
            });
            for (cname, s) in serials {
                let seq = next.column_sequence(&name, &cname, s, &[], false)?;
                let i = columns.iter().position(|c| c.name == cname).unwrap();
                columns[i].default = Some(nextval_expr(&seq));
            }
            for (cname, s, always, options) in identities {
                let seq = next.column_sequence(&name, &cname, s, &options, true)?;
                let i = columns.iter().position(|c| c.name == cname).unwrap();
                columns[i].identity = Some(Identity {
                    always,
                    sequence: seq,
                });
            }
            for col in &columns {
                if let Some(e) = &col.default {
                    next.check_default(e, col.ty, &format!("column \"{}\"", col.name))?;
                }
            }
            // The keys, named as PostgreSQL names them: the primary key first, then each UNIQUE in the
            // order written, one written twice made once.
            keys.sort_by_key(|k| !k.primary);
            let mut made: Vec<Keyed> = Vec::new();
            // Whether each key's name was chosen rather than written.
            let mut chosen: Vec<bool> = Vec::new();
            for k in keys {
                let levels: Vec<Level> = k
                    .columns
                    .iter()
                    .map(|n| Level::Column(column_index(n).unwrap()))
                    .collect();
                let include: Vec<usize> =
                    k.include.iter().map(|n| column_index(n).unwrap()).collect();
                let method = if k.without_overlaps {
                    Method::Gist
                } else {
                    Method::Btree
                };
                if let Some(at) = made.iter().position(|m| {
                    m.levels == levels
                        && m.include == include
                        && m.nulls_distinct == k.nulls_distinct
                        && m.constraint.as_ref().map(|c| c.deferrable) == Some(k.deferrable)
                        && m.method == method
                }) {
                    if let Some(c) = made[at].constraint.as_mut() {
                        c.primary |= k.primary;
                    }
                    // A name written takes the place of one chosen, as PostgreSQL's
                    // transformIndexConstraints gives it to the key it keeps.
                    if let (true, Some(n)) = (chosen[at], &k.name) {
                        if next.relation(&schema, n) || made.iter().any(|m| &m.name == n) {
                            return Err(Error::new(format!("relation \"{n}\" already exists")));
                        }
                        made[at].name = n.clone();
                        chosen[at] = false;
                    }
                    continue;
                }
                let kname = match &k.name {
                    Some(n) => {
                        if next.relation(&schema, n) || made.iter().any(|m| &m.name == n) {
                            return Err(Error::new(format!("relation \"{n}\" already exists")));
                        }
                        n.clone()
                    }
                    None => {
                        // PostgreSQL names a key for its columns and those it includes.
                        let all: Vec<String> =
                            k.columns.iter().chain(&k.include).cloned().collect();
                        let addition = name_addition(&all);
                        choose(
                            bare(&name),
                            if k.primary { None } else { Some(&addition) },
                            if k.primary { "pkey" } else { "key" },
                            &|n| {
                                next.relation(&schema, n)
                                    || next.constraint(&schema, n)
                                    || made.iter().any(|m| m.name == n)
                            },
                        )
                    }
                };
                // A key WITHOUT OVERLAPS is an EXCLUDE on GiST: `=` on each column but its last, `&&`
                // on its last, as PostgreSQL's ComputeIndexAttrs finds them in each column's operator
                // class.
                let (opclasses, exclusion) = if k.without_overlaps {
                    let mut opclasses = Vec::new();
                    let mut operators = Vec::new();
                    for (i, l) in levels.iter().enumerate() {
                        let ty = columns[l.column()].ty;
                        let op = crate::methods::opclass(Method::Gist, ty, None, next.release)?;
                        let operator = if i + 1 == levels.len() { "&&" } else { "=" };
                        if crate::methods::exclusion_operator(Method::Gist, &op, ty, operator)
                            .is_err()
                        {
                            return Err(Error::new(format!(
                                "could not identify an equality operator for type {}",
                                crate::methods::bare_name(ty)
                            )));
                        }
                        if !crate::methods::held(Method::Gist, &op) {
                            return Err(Error::new(format!(
                                "{name}: a key WITHOUT OVERLAPS on {}: USING gist with the operator \
                                 class {op} is not held yet",
                                columns[l.column()].name
                            )));
                        }
                        opclasses.push(op);
                        operators.push(operator.to_string());
                    }
                    let exclusion = crate::catalog::Exclusion {
                        operators,
                        deferrable: k.deferrable,
                    };
                    (opclasses, Some(exclusion))
                } else {
                    let opclasses = levels
                        .iter()
                        .map(|l| columns[l.column()].ty.default_opclass().to_string())
                        .collect();
                    (opclasses, None)
                };
                chosen.push(k.name.is_none());
                made.push(Keyed {
                    name: kname,
                    method,
                    predicate: None,
                    predicate_columns: Vec::new(),
                    // A key WITHOUT OVERLAPS refuses what overlaps, the same key among it, by its
                    // EXCLUDE.
                    unique: exclusion.is_none(),
                    exclusion,
                    nulls_first: vec![false; levels.len()],
                    desc: vec![false; levels.len()],
                    keys: k.columns.clone(),
                    opclasses,
                    levels,
                    include,
                    nulls_distinct: k.nulls_distinct,
                    options: k.options,
                    params: Vec::new(),
                    constraint: Some(KeyConstraint {
                        primary: k.primary,
                        deferrable: k.deferrable,
                    }),
                });
            }
            let mut used: Vec<String> = Vec::new();
            let mut table_checks = Vec::new();
            for (at, (given, expr, enforced)) in checks.into_iter().enumerate() {
                let n = match given {
                    Some(n) => {
                        if used.contains(&n) || table_checks.iter().any(|c: &Check| c.name == n) {
                            return Err(Error::new(format!(
                                "constraint \"{n}\" for relation \"{}\" already exists", bare(&name)
                            )));
                        }
                        n
                    }
                    None => {
                        let refs = references(&expr);
                        let col = match refs.as_slice() {
                            [one] => Some(one.as_str()),
                            _ => None,
                        };
                        choose(bare(&name), col, "check", &|n| {
                            next.constraint(&schema, n)
                                || made.iter().any(|m| m.name == n)
                                || used.iter().any(|u| u == n)
                        })
                    }
                };
                if uninherited.contains(&at) {
                    next.hierarchy.no_inherit.push((name.clone(), n.clone()));
                }
                used.push(n.clone());
                // PostgreSQL marks a CHECK NOT ENFORCED never validated.
                table_checks.push(Check {
                    name: n,
                    expr,
                    enforced,
                    valid: enforced,
                });
            }
            for n in &used {
                next.push_check_name(qualified(&schema, n));
            }
            let d = next.tables.last_mut().unwrap();
            d.columns = columns;
            let mut made = made.into_iter();
            let first = made.next();
            match first {
                Some(k) if k.constraint.as_ref().is_some_and(|c| c.primary) => {
                    d.primary = Some(k);
                    d.uniques = made.collect();
                }
                Some(k) => {
                    d.uniques = std::iter::once(k).chain(made).collect();
                }
                None => {}
            }
            for k in d.primary.iter().chain(d.uniques.iter()) {
                let named = in_schema(schema_of(&d.name), &k.name);
                count_in(&mut next.relations, named.clone());
                count_in(&mut next.key_constraints, named);
            }
            d.checks = table_checks;
            for (x, index) in excludes {
                notices.extend(next.exclude(&name, &x, &index)?);
            }
            // The foreign keys, named as PostgreSQL names them, in the order written: once the table's
            // own keys and EXCLUDEs are made, so that it may reference itself. Each is valid, the table
            // being empty.
            for r in fks {
                if let Some(k) = next.crossing(&name, &r)? {
                    next.push_check_name(qualified(&schema, &k.name));
                    next.table_mut(&name).unwrap().crossing.push(k);
                    continue;
                }
                let k = next.reference(&name, r, true)?;
                parting(&name, &next.table(&name).unwrap().foreign_keys, &k)?;
                next.push_check_name(qualified(&schema, &k.name));
                next.table_mut(&name).unwrap().foreign_keys.push(k);
            }
            Ok(notices)
        })();
        if made.is_err() {
            self.take_back(undo.0, undo.1, undo.2);
            self.strands_at.truncate(undo.3);
        }
        made
    }

    /// An EXCLUDE constraint of a table: the index of its method that stands for it, read as its
    /// CREATE INDEX would be, with what `index` writes of it, each element's operator commutative
    /// and of its operator class.
    fn exclude(
        &mut self,
        table: &str,
        x: &sqlparser::ast::ExcludeConstraint,
        index: &KeyIndex,
    ) -> Result<Vec<String>> {
        let schema = schema_of(table).to_string();
        let method = match &x.index_method {
            None => Method::Btree,
            Some(m) => {
                let m = ident(m).to_lowercase();
                Method::of_name(&m)
                    .ok_or_else(|| Error::new(format!("access method \"{m}\" does not exist")))?
            }
        };
        let am = method.name();
        if matches!(method, Method::Gin | Method::Brin) {
            return Err(Error::new(format!(
                "access method \"{am}\" does not support exclusion constraints"
            )));
        }
        let keys: Vec<Expr> = x
            .elements
            .iter()
            .map(|e| e.column.column.expr.clone())
            .collect();
        let name = match &x.name {
            Some(n) => ident(n),
            None => {
                let addition = name_addition(&key_names(&keys));
                choose(bare(table), Some(&addition), "excl", &|n| {
                    self.relation(&schema, n) || self.constraint(&schema, n)
                })
            }
        };
        let deferrable = deferrable(x.characteristics.as_ref(), &name)?;
        // The table as its key, quoted, so that a stand-in's name reads as written.
        use crate::read::calls::quote_ident as q;
        let on = match table.split_once('.') {
            Some((s, o)) => format!("{}.{}", q(s), q(o)),
            None => q(table),
        };
        let mut text = format!(
            "CREATE INDEX \"{}\" ON {on} USING {am} ({})",
            name.replace('"', "\"\""),
            x.elements
                .iter()
                .map(|e| e.column.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );
        if !x.include.is_empty() {
            let include: Vec<String> = x.include.iter().map(|i| i.to_string()).collect();
            text.push_str(&format!(" INCLUDE ({})", include.join(", ")));
        }
        if !index.options.is_empty() {
            let written: Vec<String> = index
                .options
                .iter()
                .map(|(k, v)| {
                    let v = v.as_deref().unwrap_or("true").replace('\'', "''");
                    format!("{} = '{v}'", crate::read::calls::quote_ident(k))
                })
                .collect();
            text.push_str(&format!(" WITH ({})", written.join(", ")));
        }
        if let Some(s) = &index.tablespace {
            text.push_str(&format!(" TABLESPACE {}", crate::read::calls::quote_ident(s)));
        }
        if let Some(p) = &x.where_clause {
            text.push_str(&format!(" WHERE ({p})"));
        }
        let tokens = statements(&text)?.into_iter().next().unwrap_or_default();
        let notices = self.create_index(&tokens)?;
        let t = self.table_mut(table).unwrap();
        let columns = t.columns.clone();
        let k = t.indexes.last_mut().unwrap();
        let mut operators = Vec::new();
        for (i, e) in x.elements.iter().enumerate() {
            let op = e.operator.to_string();
            let ty = columns[k.levels[i].column()].ty;
            crate::methods::exclusion_operator(method, &k.opclasses[i], ty, &op)?;
            operators.push(op);
        }
        k.exclusion = Some(crate::catalog::Exclusion {
            operators,
            deferrable,
        });
        Ok(notices)
    }

    /// A foreign key of the table `child` whose parent lies in a snail opened beside, or that a
    /// file's kept statement made so: its columns found and its name chosen, its parent as written,
    /// standing in until a round holds both. None where the draft holds its parent, or its
    /// parent's schema is no other snail's. It checks its rows and acts on none, so an action, a
    /// deferral, NOT ENFORCED, NOT VALID or PERIOD is refused by name.
    fn crossing(&self, child: &str, r: &KeyReference) -> Result<Option<Crossing>> {
        let Some((schema, _)) = r.parent.rsplit_once('.') else {
            return Ok(None);
        };
        let beside = self.kept || is_beside(schema);
        if !beside || self.table(&r.parent).is_some() || self.own.as_deref() == Some(schema) {
            return Ok(None);
        }
        let acts = |a: &(char, Vec<String>)| !matches!(a.0, 'a' | 'r');
        if acts(&r.on_delete)
            || acts(&r.on_update)
            || r.deferrable
            || !r.enforced
            || r.not_valid
            || r.period
            || r.parent_period
        {
            return Err(Error::new(format!(
                "a foreign key of {child} on {} is refused: across snails a foreign key checks its \
                 rows at each statement and acts on none, so an action, a deferral, NOT ENFORCED, \
                 NOT VALID and PERIOD are not read",
                r.parent
            )));
        }
        let t = self.table(child).expect("the child the draft holds");
        let columns = r
            .columns
            .iter()
            .map(|n| {
                t.columns.iter().position(|c| c.name == *n).ok_or_else(|| {
                    Error::new(format!(
                        "column \"{n}\" referenced in foreign key constraint does not exist"
                    ))
                })
            })
            .collect::<Result<Vec<usize>>>()?;
        let own_schema = schema_of(child);
        let name = match &r.name {
            Some(n) => n.clone(),
            None => choose(
                bare(child),
                Some(&name_addition(&r.columns)),
                "fkey",
                &|n| {
                    self.constraint(own_schema, n)
                        || t.foreign_keys.iter().any(|k| k.name == n)
                        || t.crossing.iter().any(|k| k.name == n)
                },
            ),
        };
        Ok(Some(Crossing {
            name,
            columns,
            parent: r.parent.clone(),
            parent_columns: r.parent_columns.clone(),
            full: r.full,
        }))
    }

    /// A foreign key of the table `child` as written, its columns and its parent's key found: the
    /// parent a table the draft holds, the child itself among them. `made` where the child is made
    /// by the statement, so that NOT VALID has nothing to pass over.
    fn reference(&self, child: &str, r: KeyReference, made: bool) -> Result<ForeignKey> {
        let t = self.table(child).expect("the child the draft holds");
        let schema = schema_of(child);
        let column_of = |d: &Declared, n: &str| -> Result<usize> {
            d.columns.iter().position(|c| c.name == n).ok_or_else(|| {
                Error::new(format!(
                    "column \"{n}\" referenced in foreign key constraint does not exist"
                ))
            })
        };
        let columns: Vec<usize> = r
            .columns
            .iter()
            .map(|n| column_of(t, n))
            .collect::<Result<_>>()?;
        let parent = self.table(&r.parent).ok_or_else(|| match r.parent.rsplit_once('.') {
            // As PostgreSQL's lookup of the referenced table refuses a schema first.
            Some((s, _)) if !self.kept && !self.schema_stands(s) => {
                Error::new(format!("schema \"{s}\" does not exist"))
            }
            _ => Error::new(format!("relation \"{}\" does not exist", r.parent)),
        })?;
        let pname = bare(&parent.name);
        let with_period = r.period || r.parent_period;
        let referenced_only = || {
            Error::new(
                "foreign key uses PERIOD on the referenced table but not the referencing table",
            )
        };
        if with_period && !r.period {
            return Err(referenced_only());
        }
        // The key referenced: the primary key where no columns are written, else the first unique
        // key on those columns, as PostgreSQL's transformFkeyCheckAttrs finds it; with PERIOD, the
        // first EXCLUDE, a key WITHOUT OVERLAPS among them, whose last column is the PERIOD.
        let (key, parent_columns) = match &r.parent_columns {
            None => {
                let p = parent.primary.as_ref().ok_or_else(|| {
                    Error::new(format!(
                        "there is no primary key for referenced table \"{pname}\""
                    ))
                })?;
                if p.constraint.as_ref().is_some_and(|k| k.deferrable) {
                    return Err(Error::new(format!(
                        "cannot use a deferrable primary key for referenced table \"{pname}\""
                    )));
                }
                if p.exclusion.is_some() && !r.period {
                    return Err(referenced_only());
                }
                (p, p.levels.iter().map(|l| l.column()).collect::<Vec<_>>())
            }
            Some(names) => {
                let wanted: Vec<usize> = names
                    .iter()
                    .map(|n| column_of(parent, n))
                    .collect::<Result<_>>()?;
                if dedup(wanted.iter().copied()).len() != wanted.len() {
                    return Err(Error::new(
                        "foreign key referenced-columns list must not contain duplicates",
                    ));
                }
                if with_period && !r.parent_period {
                    return Err(Error::new(
                        "foreign key uses PERIOD on the referencing table but not the referenced \
                         table",
                    ));
                }
                let mut deferrable = false;
                let mut found = None;
                let candidate = |k: &&Keyed| {
                    k.predicate.is_none()
                        && if with_period {
                            k.exclusion.is_some()
                        } else {
                            k.unique || (k.exclusion.is_some() && k.constraint.is_some())
                        }
                };
                for k in parent.keys().filter(candidate) {
                    let mut on: Vec<usize> = Vec::new();
                    for l in &k.levels {
                        match l {
                            Level::Column(c) => on.push(*c),
                            Level::MonthUtc(_) | Level::Scaled(..) => on.clear(),
                        }
                    }
                    let mut a = on.clone();
                    let mut b = wanted.clone();
                    a.sort_unstable();
                    b.sort_unstable();
                    if on.len() != k.levels.len() || a != b {
                        continue;
                    }
                    if with_period && on.last() != wanted.last() {
                        continue;
                    }
                    if k.constraint.as_ref().is_some_and(|c| c.deferrable) {
                        deferrable = true;
                        continue;
                    }
                    found = Some(k);
                    break;
                }
                match found {
                    Some(k) => (k, wanted),
                    None if deferrable => {
                        return Err(Error::new(format!(
                            "cannot use a deferrable unique constraint for referenced table \
                             \"{pname}\""
                        )))
                    }
                    None => {
                        return Err(Error::new(format!(
                            "there is no unique constraint matching given keys for referenced \
                             table \"{pname}\""
                        )))
                    }
                }
            }
        };
        if key.exclusion.is_some() && !with_period {
            return Err(Error::new(
                "foreign key must use PERIOD when referencing a primary key using WITHOUT OVERLAPS",
            ));
        }
        if r.period {
            for (when, (code, _)) in [("ON UPDATE", &r.on_update), ("ON DELETE", &r.on_delete)] {
                if *code != 'a' {
                    return Err(Error::new(format!(
                        "unsupported {when} action for foreign key constraint using PERIOD"
                    )));
                }
            }
        }
        if columns.len() != parent_columns.len() {
            return Err(Error::new(
                "number of referencing and referenced columns for foreign key disagree",
            ));
        }
        // A PERIOD is compared by its key's `&&`, and is a range or a multirange.
        if with_period {
            let last = key.opclasses.len() - 1;
            if key.method != Method::Gist
                || crate::methods::exclusion_operator(
                    key.method,
                    &key.opclasses[last],
                    parent.columns[key.levels[last].column()].ty,
                    "&&",
                )
                .is_err()
            {
                return Err(Error::new(
                    "could not identify an overlaps operator for foreign key",
                ));
            }
        }
        let name = match &r.name {
            Some(n) => {
                let own = t
                    .keys()
                    .filter(|k| k.constraint.is_some())
                    .map(|k| k.name.as_str())
                    .chain(t.checks.iter().map(|k| k.name.as_str()))
                    .chain(t.foreign_keys.iter().map(|k| k.name.as_str()));
                if own.into_iter().any(|x| x == n) || self.trigger_constraint(&t.name, n).is_some() {
                    return Err(Error::new(format!(
                        "constraint \"{n}\" for relation \"{}\" already exists",
                        bare(child)
                    )));
                }
                n.clone()
            }
            None => choose(
                bare(child),
                Some(&name_addition(&r.columns)),
                "fkey",
                &|n| self.constraint(schema, n) || t.foreign_keys.iter().any(|k| k.name == n),
            ),
        };
        for (&c, &p) in columns.iter().zip(&parent_columns) {
            let (a, b) = (t.columns[c].ty, parent.columns[p].ty);
            if !comparable(a, b) {
                return Err(Error::new(format!(
                    "foreign key constraint \"{name}\" cannot be implemented: key columns \"{}\" \
                     of the referencing table and \"{}\" of the referenced table are of types {} \
                     and {}, and the snail compares a reference with a key of its own type only, \
                     an integer with any integer",
                    t.columns[c].name,
                    parent.columns[p].name,
                    a.pg_name(),
                    b.pg_name()
                )));
            }
        }
        if with_period {
            let p = parent_columns[parent_columns.len() - 1];
            if !crate::spans::is_period(parent.columns[p].ty) {
                return Err(Error::new(
                    "invalid type for PERIOD part of foreign key: only range and multirange are \
                     supported",
                ));
            }
        }
        let action = |(code, listed): (char, Vec<String>)| -> Result<Action> {
            let mut set: Vec<usize> = Vec::new();
            for n in &listed {
                match column_of(t, n) {
                    Ok(c) if columns.contains(&c) => {
                        if !set.contains(&c) {
                            set.push(c);
                        }
                    }
                    _ => {
                        return Err(Error::new(format!(
                            "column \"{n}\" referenced in ON DELETE SET action must be part of \
                             foreign key"
                        )))
                    }
                }
            }
            Ok(match code {
                'r' => Action::Restrict,
                'c' => Action::Cascade,
                'n' => Action::SetNull(set),
                'd' => Action::SetDefault(set),
                _ => Action::NoAction,
            })
        };
        let on_delete = action(r.on_delete)?;
        let on_update = action(r.on_update)?;
        for &c in &columns {
            match &t.columns[c].generated {
                Some(g) if !g.stored => {
                    return Err(Error::new(
                        "foreign key constraints on virtual generated columns are not supported",
                    ))
                }
                Some(_) => {
                    for (when, a) in [("ON UPDATE", &on_update), ("ON DELETE", &on_delete)] {
                        let refused = match a {
                            Action::SetNull(_) | Action::SetDefault(_) => true,
                            Action::Cascade => when == "ON UPDATE",
                            _ => false,
                        };
                        if refused {
                            return Err(Error::new(format!(
                                "invalid {when} action for foreign key constraint containing \
                                 generated column"
                            )));
                        }
                    }
                }
                None => {}
            }
        }
        Ok(ForeignKey {
            name,
            columns,
            parent: parent.name.clone(),
            parent_columns,
            key: key.name.clone(),
            full: r.full,
            on_delete,
            on_update,
            deferrable: r.deferrable,
            deferred: r.deferred,
            enforced: r.enforced,
            valid: r.enforced && (made || !r.not_valid),
            period: with_period,
            from: None,
            taken: false,
            cloned: false,
        })
    }

    fn create_index(&mut self, tokens: &[Token]) -> Result<Vec<String>> {
        let mut notices = Vec::new();
        let (kept, params, placed) = index_extras(tokens)?;
        let st = Parser::new(&crate::grammar::POSTGRES)
            .with_tokens(kept.clone())
            .parse_statement()
            .map(crate::read::image::balanced)?;
        let Statement::CreateIndex(i) = &st else {
            return Err(Error::new(
                "CREATE INDEX: sqlparser reads another statement",
            ));
        };
        let table_name = object_name(&i.table_name);
        let shown = i
            .name
            .as_ref()
            .map(object_name)
            .unwrap_or_else(|| format!("an index on {table_name}"));
        read_as_written(&kept, &st, &format!("CREATE INDEX {shown}"))?;
        let schema = schema_of(&table_name).to_string();
        let functions = self.functions.clone();
        let t = self
            .table(&table_name)
            .ok_or_else(|| Error::new(format!("relation \"{table_name}\" does not exist")))?;
        if let Some(s) = &placed {
            tablespace(s)?;
        }
        let over = Over::columns(&t.columns);
        // A key calling another snail's function is refused by name: the snail's DDL reads its own.
        for c in &i.columns {
            let mut elsewhere = None;
            let _ = sqlparser::ast::visit_expressions(&c.column.expr, |e| {
                if let Expr::Function(f) = e {
                    let called = object_name(&f.name);
                    if let Some((s, _)) = called.rsplit_once('.').filter(|(s, _)| is_beside(s)) {
                        elsewhere = Some((called.clone(), s.to_string()));
                        return std::ops::ControlFlow::Break(());
                    }
                }
                std::ops::ControlFlow::Continue(())
            });
            if let Some((called, s)) = elsewhere {
                return Err(Error::new(format!(
                    "CREATE INDEX {shown} is refused: it calls {called}, a function of the snail of \
                     schema \"{s}\", and a snail's DDL reads its own tables"
                )));
            }
        }
        if i.r#async || !i.index_options.is_empty() || !i.alter_options.is_empty() {
            return Err(Error::new(format!("{shown}: {st} is not read")));
        }
        let method = match &i.using {
            None => Method::Btree,
            Some(m) => {
                let m = m.to_string().to_lowercase();
                Method::of_name(&m)
                    .ok_or_else(|| Error::new(format!("access method \"{m}\" does not exist")))?
            }
        };
        let am = method.name();
        if i.unique && !method.unique() {
            return Err(Error::new(format!(
                "access method \"{am}\" does not support unique indexes"
            )));
        }
        if !i.include.is_empty() && !method.includes() {
            return Err(Error::new(format!(
                "access method \"{am}\" does not support included columns"
            )));
        }
        if i.columns.len() > 1 && !method.several_keys() {
            return Err(Error::new(format!(
                "access method \"{am}\" does not support multicolumn indexes"
            )));
        }
        // The table's columns, and past them one for each expression a key or the predicate
        // compares that no column of the table keeps yet.
        let mut columns = t.columns.clone();
        let (predicate, predicate_columns) = match &i.predicate {
            None => (None, Vec::new()),
            Some(p) => {
                for x in crate::read::partial::compared(p) {
                    if shape(&x, &table_name, None, &columns, &functions, &self.collations, &[]).is_ok() {
                        continue;
                    }
                    let against = self.over_columns(&t.name, &columns);
                    let name = keyed_name(&columns);
                    let mut kept = crate::read::partial::keyed(&against, &t.name, &x, &name, true)?;
                    if let Some(g) = kept.generated.as_mut() {
                        self.pin_over(&mut g.expr, &over);
                    }
                    columns.push(kept);
                }
                // The predicate is read as a question's WHERE on the table alone.
                let alone = self.alone(&t.name, &columns);
                let text = crate::read::image::written(p);
                // A fold's copy of the statement is read by the literal each mark stands for.
                let read_as = crate::deparse::analyze::unmarked(&text);
                let read = crate::read::partial::Predicate::read(&alone, &alone.tables[0], &read_as)
                    .map_err(
                    |e| match e.sqlstate() {
                        Some("42P17") => e,
                        _ => Error::new(format!(
                            "{shown}: its predicate, WHERE {text}, is read only as comparisons of \
                             its columns with values, IS NULL and IS NOT NULL, and the truth tests: \
                             {e}"
                        ))
                    })?;
                (Some(self.pin_text_over(&text, &over)), read.columns())
            }
        };
        let mut levels = Vec::new();
        let mut desc = Vec::new();
        let mut nulls_first = Vec::new();
        let mut opclasses = Vec::new();
        let mut written = Vec::new();
        let mut keys: Vec<Expr> = Vec::new();
        // A field of the whole row is the column of that name, as 18.6 reads it.
        let mut columned = i.columns.clone();
        for c in &mut columned {
            if let Some(f) = whole_field(&c.column.expr, &t.name, t.own_columns()) {
                c.column.expr = crate::deparse::parse_expr(&crate::read::calls::quote_ident(&f))?;
            }
        }
        for (n, c) in columned.iter().enumerate() {
            let whole = whole_row(&c.column.expr, &t.name, t.own_columns());
            // A row of no named type is a record, which no index column holds.
            let mut bare_key = &c.column.expr;
            while let Expr::Nested(x) = bare_key {
                bare_key = x;
            }
            let row = match bare_key {
                Expr::Tuple(_) => true,
                Expr::Function(f) => object_name(&f.name).eq_ignore_ascii_case("row"),
                _ => false,
            };
            if row {
                let named = key_names(std::slice::from_ref(bare_key)).pop().unwrap_or_default();
                return Err(Error::coded("42P16", format!("column \"{named}\" has pseudo-type record")));
            }
            // The whole row inside an expression is made of the table's columns, cast to its row
            // type, as a key of the whole row is; the key is printed as written.
            let computed = match whole {
                true => c.column.expr.clone(),
                false => {
                    let mut e = c.column.expr.clone();
                    whole_row_made_of(&mut e, &t.name, t.own_columns(), &self.whole_row_made(t)?);
                    e
                }
            };
            let read = shape(
                &computed,
                &table_name,
                None,
                &columns,
                &functions,
                &self.collations,
                &[],
            );
            let read = match whole {
                true => Err(Error::new("the whole row")),
                false => read,
            };
            let s = match read {
                Ok(s) => s,
                // The table's whole row is kept in a column of its own, of the table's row type,
                // as a key's expression is.
                Err(_) if whole => {
                    let row: Vec<String> = t.own_columns().iter().map(|x| crate::read::calls::quote_ident(&x.name)).collect();
                    let mut kept = Column {
                        name: keyed_name(&columns),
                        ty: hierarchy::row_type(t),
                        not_null: false,
                        default: None,
                        generated: Some(Generated {
                            expr: crate::deparse::parse_expr(&format!("CAST(ROW({}) AS {})", row.join(", "), crate::path::spelled(&t.name)))?,
                            stored: true,
                        }),
                        identity: None,
                        collation: None,
                        domain: None,
                        library: None,
                        dims: 0,
                    };
                    if let Some(g) = kept.generated.as_mut() {
                        self.pin_over(&mut g.expr, &over);
                    }
                    columns.push(kept);
                    Shape::Column(columns.len() - 1)
                }
                // An expression no level the snail reads is kept in a column of its own, which
                // each method keys as any column.
                Err(_) if an_expression(&c.column.expr) => {
                    let against = self.over_columns(&t.name, &columns);
                    let name = keyed_name(&columns);
                    let mut kept = crate::read::partial::keyed(&against, &t.name, &computed, &name, false)?;
                    if let Some(g) = kept.generated.as_mut() {
                        self.pin_over(&mut g.expr, &over);
                    }
                    columns.push(kept);
                    Shape::Column(columns.len() - 1)
                }
                Err(e) => return Err(Error::new(format!("{shown}: {e}"))),
            };
            if let Shape::Column(k) = s {
                if columns[k].is_virtual() {
                    return Err(Error::new(format!(
                        "{shown}: indexes on virtual generated columns are not supported"
                    )));
                }
            }
            let d = match &c.column.options.sort {
                None | Some(OrderBySort::Asc) => false,
                Some(OrderBySort::Desc) => true,
                Some(OrderBySort::Using(other)) => {
                    return Err(Error::new(format!(
                        "{shown}: {} USING {other} is not read",
                        c.column.expr
                    )))
                }
            };
            let default = match s {
                Shape::Column(k) => columns[k].ty.default_opclass(),
                Shape::Clock(_) => "timestamp_ops",
                Shape::MonthUtc(_) => "int2_ops",
                Shape::Scaled(..) => "float8_ops",
            };
            let key_type = match s {
                Shape::Column(k) => columns[k].ty,
                Shape::Clock(_) => ColumnType::Timestamp(None),
                Shape::MonthUtc(_) => ColumnType::Int2,
                Shape::Scaled(..) => ColumnType::Float8,
            };
            let named = c.operator_class.as_ref().map(|o| {
                let o = object_name(o);
                o.strip_prefix("pg_catalog.").unwrap_or(&o).to_string()
            });
            let op = match &c.operator_class {
                _ if method != Method::Btree => {
                    crate::methods::opclass(method, key_type, named.as_deref(), self.release)?
                }
                None => default.to_string(),
                Some(o) => {
                    let o = object_name(o);
                    let o = o.strip_prefix("pg_catalog.").unwrap_or(&o).to_string();
                    let text = matches!(s, Shape::Column(k) if crate::methods::read_as_text(columns[k].ty));
                    let bpchar = matches!(s, Shape::Column(k) if matches!(columns[k].ty, ColumnType::Bpchar(_)));
                    let image = o == "record_image_ops";
                    if image {
                        crate::read::image::image_keyed(key_type)?;
                    }
                    if (TEXT_OPCLASSES.contains(&o.as_str()) && !text)
                        || (o == "bpchar_pattern_ops" && !bpchar)
                    {
                        return Err(Error::coded(
                            "42804",
                            format!(
                                "operator class \"{o}\" does not accept data type {}",
                                crate::read::typed::type_name(key_type)
                            ),
                        ));
                    }
                    if o != default
                        && !image
                        && !(text && TEXT_OPCLASSES.contains(&o.as_str()))
                        && !(bpchar && o == "bpchar_pattern_ops")
                        && !(o == "array_ops" && crate::composed::is_vector(key_type))
                        && !(o == "cidr_ops" && crate::methods::is_inet(key_type))
                    {
                        return Err(Error::new(format!(
                            "{shown}: the operator class {o} is not read on {}",
                            c.column.expr
                        )));
                    }
                    o
                }
            };
            // A pattern class over a column a library collation orders keys the column's bytes: the
            // column under "C", kept in a column of its own as a key's expression is.
            let s = match s {
                Shape::Column(k) if columns[k].collated() && op.ends_with("_pattern_ops") => {
                    let bytes = Expr::Collate {
                        expr: Box::new(Expr::Identifier(sqlparser::ast::Ident::with_quote(
                            '"',
                            columns[k].name.clone(),
                        ))),
                        collation: sqlparser::ast::ObjectName(vec![ObjectNamePart::Identifier(
                            sqlparser::ast::Ident::with_quote('"', "C"),
                        )]),
                    };
                    let against = self.over_columns(&t.name, &columns);
                    let name = keyed_name(&columns);
                    let mut kept = crate::read::partial::keyed(&against, &t.name, &bytes, &name, false)?;
                    if let Some(g) = kept.generated.as_mut() {
                        self.pin_over(&mut g.expr, &over);
                    }
                    columns.push(kept);
                    Shape::Column(columns.len() - 1)
                }
                s => s,
            };
            if !method.orders() {
                if c.column.options.sort.is_some() {
                    return Err(Error::new(format!(
                        "access method \"{am}\" does not support ASC/DESC options"
                    )));
                }
                if c.column.options.nulls_first.is_some() {
                    return Err(Error::new(format!(
                        "access method \"{am}\" does not support NULLS FIRST/LAST options"
                    )));
                }
            }
            for (_, p) in params.iter().filter(|(k, _)| *k == n) {
                crate::methods::opclass_params(method, &op, p)?;
            }
            written.push(params.iter().find(|(k, _)| *k == n).map(|(_, p)| p.clone()));
            if d {
                notices.push(format!(
                    "{shown}: {} DESC is held rising, its NULLs where PostgreSQL's index read \
                     backwards holds them",
                    c.column.expr
                ));
            }
            nulls_first.push(c.column.options.nulls_first.unwrap_or(d) != d);
            desc.push(d);
            opclasses.push(op);
            levels.push(level(s));
            // A column in parentheses is the column, as 18.6 reads a key that is one.
            let mut key = &c.column.expr;
            while let Expr::Nested(x) = key {
                if !matches!(x.as_ref(), Expr::Nested(_) | Expr::Identifier(_) | Expr::CompoundIdentifier(_)) {
                    break;
                }
                key = x;
            }
            match whole {
                // The whole row written as 18.6 prints it, by the table's name and its star.
                true => keys.push(crate::deparse::parse_expr(&format!(
                    "{}.*",
                    crate::read::calls::quote_ident(bare(&t.name))
                ))?),
                false => keys.push(key.clone()),
            }
        }
        let mut include = Vec::new();
        for c in &i.include {
            let c = ident(c);
            let k =
                t.columns.iter().position(|x| x.name == c).ok_or_else(|| {
                    Error::new(format!("column \"{c}\" does not exist"))
                })?;
            if t.columns[k].is_virtual() {
                return Err(Error::new(format!(
                    "{shown}: indexes on virtual generated columns are not supported"
                )));
            }
            include.push(k);
        }
        let mut options = Vec::new();
        for w in &i.with {
            let (k, v) = match w {
                Expr::BinaryOp {
                    left,
                    op: sqlparser::ast::BinaryOperator::Eq,
                    right,
                } => (left.to_string().to_lowercase(), right.to_string()),
                other => return Err(Error::new(format!("{shown}: WITH ({other}) is not read"))),
            };
            let v = crate::methods::storage_param(method, &k, &v)
                .map_err(|e| Error::new(format!("{shown}: {e}")))?;
            if options.iter().any(|(x, _)| *x == k) {
                return Err(Error::new(format!(
                    "{shown}: parameter \"{k}\" specified more than once"
                )));
            }
            options.push((k, v));
        }
        if !options.is_empty() {
            notices.push(format!(
                "{shown}: WITH ({}) is read, and does nothing: a snail's blocks are cut by their \
                 counts",
                options
                    .iter()
                    .map(|(k, v)| format!("{k} = {v}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if i.concurrently {
            notices.push(format!(
                "{shown}: CONCURRENTLY is read, and does nothing: a snail lays an index out in one \
                 round"
            ));
        }
        let name = match &i.name {
            Some(n) => {
                n.0.last()
                    .map(|p| match p {
                        ObjectNamePart::Identifier(id) => ident(id),
                        other => other.to_string(),
                    })
                    .unwrap_or_default()
            }
            None => {
                let mut all = keys.clone();
                all.extend(i.include.iter().map(|c| Expr::Identifier(c.clone())));
                let addition = name_addition(&key_names(&all));
                choose(bare(&table_name), Some(&addition), "idx", &|n| {
                    self.relation(&schema, n)
                })
            }
        };
        if self.relation(&schema, &name) {
            if i.if_not_exists {
                notices.push(format!("relation \"{name}\" already exists, skipping"));
                return Ok(notices);
            }
            return Err(Error::new(format!("relation \"{name}\" already exists")));
        }
        if let Some(o) = opclasses.iter().find(|o| !crate::methods::held(method, o)) {
            return Err(Error::new(format!(
                "{shown}: USING {am} with the operator class {o} is not held yet"
            )));
        }
        for (o, l) in opclasses.iter().zip(&levels) {
            if let Some(e) = crate::methods::elements_refused(method, o, columns[l.column()].ty) {
                return Err(e);
            }
        }
        let elements = opclasses
            .iter()
            .filter(|o| crate::methods::holds_elements(method, o))
            .count();
        if elements > 0 {
            if !include.is_empty() {
                notices.push(format!(
                    "{shown}: INCLUDE is read, and does nothing: an element strand ends in the \
                     table's key, and its rows are found by it"
                ));
            }
            self.strands_at
                .push((self.tables.len(), table_name.clone(), name.clone()));
        }
        let keyed = Keyed {
            name,
            method,
            predicate,
            predicate_columns,
            exclusion: None,
            levels,
            include,
            unique: i.unique,
            nulls_first,
            nulls_distinct: i.nulls_distinct != Some(false),
            desc,
            keys: keys.iter().map(|k| self.pin_text_over(&k.to_string(), &over)).collect(),
            opclasses,
            options,
            params: written,
            constraint: None,
        };
        count_in(
            &mut self.relations,
            in_schema(schema_of(&table_name), &keyed.name),
        );
        let table = self.table_mut(&table_name).unwrap();
        table.columns = columns;
        table.indexes.push(keyed);
        Ok(notices)
    }

    /// The catalog so far, under the file's release, its table `name` over `columns`: what an
    /// index's expression of that table is read against.
    fn over_columns(&self, name: &str, columns: &[Column]) -> Catalog {
        let mut catalog = Catalog {
            release: self.release,
            ..self.so_far()
        };
        if let Some(t) = catalog.tables.iter_mut().find(|t| t.name == name) {
            t.columns = columns.to_vec();
        }
        catalog
    }

    /// A catalog of the table `name` alone over `columns`, with the objects made so far beside it,
    /// as a question on that table reads it.
    fn alone(&self, name: &str, columns: &[Column]) -> Catalog {
        Catalog {
            ddl: String::new(),
            tables: vec![Table {
                name: name.to_string(),
                columns: columns.to_vec(),
                orders: Vec::new(),
                checks: Vec::new(),
                release: crate::regs::LATEST,
                foreign_keys: Vec::new(),
                crossing: Vec::new(),
                monetary: crate::monetary::Monetary::C,
                brins: Vec::new(),
                text_search: crate::tsearch::TextSearch::Simple,
                element_keys: Vec::new(),
                elements_of: None,
                dropped: Vec::new(),
                not_null_names: Vec::new(),
                settings: Default::default(),
            }],
            functions: self.functions.clone(),
            types: self.types.clone(),
            domains: self.domains.clone(),
            sequences: self.sequences.clone(),
            collations: self.collations.clone(),
            views: Vec::new(),
            materialized: Vec::new(),
            release: crate::regs::LATEST,
            monetary: crate::monetary::Monetary::C,
            text_search: crate::tsearch::TextSearch::Simple,
            collation: String::new(),
            oids: Default::default(),
            unlogged: Vec::new(),
            beside: Vec::new(),
            missing: Vec::new(),
            hierarchy: Default::default(),
            triggers: Vec::new(),
            rules: Vec::new(),
            policies: Vec::new(),
            statistics: Vec::new(),
            wrappers: Vec::new(),
            servers: Vec::new(),
            mappings: Vec::new(),
            publications: Vec::new(),
            ts_configs: Vec::new(),
            operators: Vec::new(),
        }
    }

    /// The tables, each given its order and its indexes.
    fn finish(&self) -> Vec<std::result::Result<Table, (String, Error)>> {
        let tables: Vec<_> = self
            .tables
            .iter()
            .map(|d| finish_table(d).map_err(|e| (d.name.clone(), e)))
            .collect();
        let mut strands: Vec<(usize, Table)> = Vec::new();
        for (at, on, index) in &self.strands_at {
            let finished = tables.iter().filter_map(|t| t.as_ref().ok());
            let Some(t) = finished.into_iter().find(|t| t.name == *on) else {
                continue;
            };
            for k in t.element_keys.iter().filter(|k| k.index == *index) {
                strands.push((*at, crate::read::elements::strand_table(t, k)));
            }
        }
        let mut strands = strands.into_iter().peekable();
        let mut out = Vec::new();
        for (i, t) in tables.into_iter().enumerate() {
            while let Some((_, s)) = strands.next_if(|(at, _)| *at <= i) {
                out.push(Ok(s));
            }
            out.push(t);
        }
        out.extend(strands.map(|(_, s)| Ok(s)));
        out
    }
}

/// The order a table is given where its DDL names none, neither a primary key nor CLUSTER ON: every
/// column it stores whose type has a B-tree, in the columns' order, ascending, NULLs last, each
/// under its type's default operator class, as an index of them all names them; not unique, so
/// equal rows share a place. A column whose text a collation library orders is no level of it, so
/// that the order is the same in every build. With no such column the table lies as its rows
/// arrive: along a number of its own past its columns, its one level.
fn given(columns: &mut Vec<Column>) -> Keyed {
    let mut levels: Vec<usize> = (0..columns.len())
        .filter(|&c| {
            let col = &columns[c];
            !col.is_virtual() && !col.is_keyed() && col.ty.ordered() && !col.keyed_under_a_library()
        })
        .collect();
    if levels.is_empty() {
        levels.push(columns.len());
        columns.push(Column::arrival());
    }
    let n = levels.len();
    Keyed {
        name: crate::catalog::GIVEN.to_string(),
        method: Method::Btree,
        predicate: None,
        predicate_columns: Vec::new(),
        exclusion: None,
        keys: levels.iter().map(|&c| columns[c].name.clone()).collect(),
        opclasses: levels
            .iter()
            .map(|&c| columns[c].ty.default_opclass().to_string())
            .collect(),
        levels: levels.into_iter().map(Level::Column).collect(),
        include: Vec::new(),
        unique: false,
        nulls_first: vec![false; n],
        nulls_distinct: true,
        desc: vec![false; n],
        params: vec![None; n],
        options: Vec::new(),
        constraint: None,
    }
}

fn finish_table(d: &Declared) -> Result<Table> {
    let name = &d.name;
    let mut columns = d.columns.clone();
    let given = (d.clustered.is_none() && d.primary.is_none()).then(|| given(&mut columns));
    let columns = &columns;
    let all: Vec<usize> = (0..columns.len())
        .filter(|&c| !columns[c].is_virtual())
        .collect();
    let mut strands: Vec<Keyed> = d.uniques.iter().chain(d.indexes.iter()).cloned().collect();
    let brins = strands
        .iter()
        .filter(|s| s.method == Method::Brin)
        .map(|s| Brin {
            name: s.name.clone(),
            levels: s.levels.clone(),
            keys: s.keys.clone(),
            opclasses: s.opclasses.clone(),
            params: s.params.clone(),
            options: s.options.clone(),
            predicate: s.predicate.clone(),
        })
        .collect();
    strands.retain(|s| s.method != Method::Brin);
    let ordered = match &d.clustered {
        Some(c) if d.primary.as_ref().is_some_and(|p| &p.name == c) => d.primary.clone().unwrap(),
        Some(c) => {
            let pos = strands.iter().position(|s| &s.name == c).ok_or_else(|| {
                Error::new(format!(
                    "{name} is clustered on {c}, which is no index of it"
                ))
            })?;
            // The order holds every column, so what its index includes adds nothing.
            let mut s = strands.remove(pos);
            s.unique = s.unique
                || d.primary
                    .as_ref()
                    .is_some_and(|p| p.unique && p.levels == s.levels);
            s
        }
        None => match (&d.primary, given) {
            (Some(p), _) => p.clone(),
            (None, given) => given.expect("the order a table with no key is given"),
        },
    };
    if d.clustered.is_some() {
        if let Some(p) = &d.primary {
            if p.levels != ordered.levels {
                strands.insert(0, p.clone());
            }
        }
    }
    let mut element_keys = Vec::new();
    strands.retain_mut(|s| {
        let holds: Vec<bool> = s
            .opclasses
            .iter()
            .map(|o| crate::methods::holds_elements(s.method, o))
            .collect();
        if !holds.contains(&true) {
            return true;
        }
        for (n, (l, o)) in s.levels.iter().zip(&s.opclasses).enumerate() {
            if holds[n] {
                element_keys.push(crate::catalog::ElementKey {
                    index: s.name.clone(),
                    method: s.method,
                    column: l.column(),
                    written: s.keys.get(n).cloned().unwrap_or_else(|| columns[l.column()].name.clone()),
                    opclass: o.clone(),
                    params: s.params.get(n).cloned().flatten(),
                    include: s.include.clone(),
                    options: s.options.clone(),
                    predicate: s.predicate.clone(),
                    strand: crate::read::elements::strand_name(name, &s.name, n),
                    key: n,
                });
            }
        }
        // Keys of another kind beside them are a strand of their own.
        let others: Vec<usize> = (0..holds.len()).filter(|&n| !holds[n]).collect();
        fn kept<T: Clone>(v: &[T], at: &[usize]) -> Vec<T> {
            at.iter().map(|&n| v[n].clone()).collect()
        }
        s.levels = kept(&s.levels, &others);
        s.keys = kept(&s.keys, &others);
        s.opclasses = kept(&s.opclasses, &others);
        s.params = kept(&s.params, &others);
        s.nulls_first = kept(&s.nulls_first, &others);
        s.desc = kept(&s.desc, &others);
        !others.is_empty()
    });
    let key: Vec<usize> = dedup(ordered.levels.iter().map(|l| l.column()));
    let mut orders = vec![Order {
        name: ordered.name,
        method: ordered.method,
        levels: ordered.levels,
        columns: all,
        unique: ordered.unique,
        table_order: true,
        nulls_first: ordered.nulls_first,
        nulls_distinct: ordered.nulls_distinct,
        desc: ordered.desc,
        keys: ordered.keys,
        opclasses: ordered.opclasses,
        params: ordered.params,
        include: ordered.include,
        options: ordered.options,
        constraint: ordered.constraint,
        clustered: d.clustered.is_some(),
        predicate: None,
        exclusion: ordered.exclusion,
    }];
    for s in strands {
        let held = dedup(
            s.levels
                .iter()
                .map(|l| l.column())
                .chain(s.include.iter().copied())
                .chain(key.iter().copied())
                .chain(s.predicate_columns.iter().copied()),
        );
        orders.push(Order {
            name: s.name,
            method: s.method,
            levels: s.levels,
            columns: held,
            unique: s.unique,
            table_order: false,
            nulls_first: s.nulls_first,
            nulls_distinct: s.nulls_distinct,
            desc: s.desc,
            keys: s.keys,
            opclasses: s.opclasses,
            params: s.params,
            include: s.include.clone(),
            options: s.options,
            constraint: s.constraint,
            clustered: false,
            predicate: s.predicate,
            exclusion: s.exclusion,
        });
    }
    for o in &orders {
        // xid and cid have only a hash operator class, so PostgreSQL keys no B-tree on them; a
        // record under record_image_ops is ordered by its fields' images whatever they hold.
        let unordered = |(i, l): &(usize, &Level)| {
            o.method == Method::Btree
                && !columns[l.column()].ty.ordered()
                && o.opclasses.get(*i).is_none_or(|c| c != "record_image_ops")
        };
        if let Some((_, l)) = o.levels.iter().enumerate().find(unordered) {
            return Err(Error::new(format!(
                "data type {} has no default operator class for access method \"btree\"\nHINT:  \
                 You must specify an operator class for the index or define a default operator \
                 class for the data type.",
                columns[l.column()].ty.pg_name()
            )));
        }
    }
    Ok(Table {
        name: name.clone(),
        columns: columns.clone(),
        orders,
        checks: d.checks.clone(),
        release: crate::regs::LATEST,
        foreign_keys: d.foreign_keys.clone(),
        crossing: d.crossing.clone(),
        monetary: crate::monetary::Monetary::C,
        text_search: crate::tsearch::TextSearch::Simple,
        element_keys,
        elements_of: None,
        dropped: d.dropped.clone(),
        not_null_names: d.not_null_names.clone(),
        settings: d.settings.clone(),
        brins,
    })
}

/// Whether a reference of type `a` is compared with a key of type `b` as the snail compares a key:
/// of one type, an integer with any integer, text with text, a numeric with one of its scale.
fn comparable(a: ColumnType, b: ColumnType) -> bool {
    use ColumnType::*;
    match (a, b) {
        (Int2 | Int4 | Int8, Int2 | Int4 | Int8) | (Text(_), Text(_)) => true,
        (Numeric { scale: x, .. }, Numeric { scale: y, .. }) => x == y,
        _ => a == b,
    }
}

/// A type's category as pg_type's typcategory gives it, for the numbers and the strings; none for
/// any other, whose operators the snail does not weigh across types.
fn category(t: ColumnType) -> Option<char> {
    use ColumnType::*;
    match t {
        Int2 | Int4 | Int8 | Numeric { .. } | NumericText(_) | Float4 | Float8 | Oid | Money(_) => {
            Some('N')
        }
        Text(_) | Bpchar(_) | Name => Some('S'),
        _ => None,
    }
}

/// Whether a column's values are written again where its type goes from `from` to `to`, as 18.6's
/// ATColumnChangeRequiresRewrite decides: never between the string types where every value of the
/// one is a value of the other, as text or an unbounded or no shorter character varying.
pub(crate) fn rewrites(from: ColumnType, to: ColumnType) -> bool {
    use ColumnType::Text;
    let unbounded = |n: Option<u32>| n.is_none_or(|n| n == ColumnType::VARCHAR);
    match (from, to) {
        (Text(a), Text(b)) => !(unbounded(b) || (!unbounded(a) && a <= b)),
        _ => from != to,
    }
}

/// The table an ALTER TABLE … ALTER [COLUMN] c [SET DATA] TYPE names, as written, its column and
/// its USING's text; none for any other statement.
pub(crate) fn retyped(sql: &str) -> Option<(String, String, Option<String>)> {
    let tokens = crate::read::image::read_plain(sql).ok()?;
    let mut c = Cursor::new(&tokens);
    if !c.kws(&["ALTER", "TABLE"]) {
        return None;
    }
    c.kws(&["IF", "EXISTS"]);
    c.kw("ONLY");
    let table = c.name().ok()?;
    if !c.kw("ALTER") {
        return None;
    }
    c.kw("COLUMN");
    let column = c.ident().ok()?;
    if !(c.kw("TYPE") || c.kws(&["SET", "DATA", "TYPE"])) {
        return None;
    }
    while !c.done() && !c.is("USING") {
        c.i += 1;
    }
    let using = c.kw("USING").then(|| text(&c.t[c.i..]));
    Some((table, column, using))
}

fn dedup(items: impl Iterator<Item = usize>) -> Vec<usize> {
    let mut out = Vec::new();
    for i in items {
        if !out.contains(&i) {
            out.push(i);
        }
    }
    out
}

/// The names of a key's columns, each written plain.
fn key_columns(columns: &[sqlparser::ast::IndexColumn], table: &str) -> Result<Vec<String>> {
    columns
        .iter()
        .map(|c| match &c.column.expr {
            Expr::Identifier(i) if c.operator_class.is_none() => Ok(ident(i)),
            other => Err(Error::new(format!("{table}: a key on {other} is not read"))),
        })
        .collect()
}

/// Whether a key is DEFERRABLE; refused where it is INITIALLY DEFERRED, which checks it at the
/// commit, or NOT ENFORCED, which PostgreSQL refuses on a key.
fn deferrable(c: Option<&ConstraintCharacteristics>, what: &str) -> Result<bool> {
    let Some(c) = c else { return Ok(false) };
    if c.initially == Some(DeferrableInitial::Deferred) {
        return Err(Error::new(format!(
            "{what}: a key INITIALLY DEFERRED is not held: the snail checks a key at each \
             statement's end"
        )));
    }
    if c.enforced.is_some() {
        return Err(Error::new(format!(
            "{what}: a key is always enforced, so ENFORCED and NOT ENFORCED are not read on one"
        )));
    }
    Ok(c.deferrable == Some(true))
}

fn truth(b: bool) -> String {
    if b { "true" } else { "false" }.to_string()
}

/// An expression as 18.6's pg_get_expr writes it under an empty search path: a function of
/// pg_catalog by its name alone, any other by its schema and name, a quoted name quoted only where
/// it must be and a keyword's form (CURRENT_TIMESTAMP) as written.
fn listed(e: &Expr) -> String {
    let mut e = e.clone();
    let _ = sqlparser::ast::visit_expressions_mut(&mut e, |x| {
        if let Expr::Function(f) = x {
            let parts = &mut f.name.0;
            if parts.len() == 2
                && matches!(&parts[0], ObjectNamePart::Identifier(i) if i.value == "pg_catalog")
            {
                parts.remove(0);
            }
            for p in parts.iter_mut() {
                if let ObjectNamePart::Identifier(i) = p {
                    if i.quote_style.is_none() {
                        continue;
                    }
                    i.quote_style =
                        (crate::read::calls::quote_ident(&i.value) != i.value).then_some('"');
                }
            }
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
    e.to_string()
}

/// An index's keys as `listed` writes each, where it is an expression.
fn listed_keys(keys: &[String]) -> String {
    keys.iter()
        .map(|k| crate::deparse::parse_expr(k).map_or_else(|_| k.clone(), |e| listed(&e)))
        .collect::<Vec<_>>()
        .join(",")
}

/// Every fact of a catalog: its tables' columns, keys, CHECKs and indexes, and its types, domains,
/// sequences and collations, a materialized view's table no table, as 18.6's pg_class holds it.
/// An expression is given as 18.6's pg_get_expr writes it; the comparison reads both sides' alike.
pub(crate) fn facts(c: &Catalog) -> Vec<Fact> {
    let mut out = Vec::new();
    let mut fact = |kind: &str, object: &str, fact: &str, value: String| {
        out.push(Fact {
            kind: kind.into(),
            object: object.into(),
            fact: fact.into(),
            value,
        })
    };
    for t in c.tables.iter().filter(|t| t.declared()) {
        let table = c.materialized(&t.name).is_none();
        if table {
            fact("table", &t.name, "columns", t.own_columns().len().to_string());
        }
        for (i, col) in t.own_columns().iter().enumerate().filter(|_| table) {
            let o = format!("{}.{}", t.name, col.name);
            fact("column", &o, "position", t.number(i).to_string());
            fact(
                "column",
                &o,
                "type",
                col.domain.clone().unwrap_or_else(|| col.ty.pg_name()),
            );
            fact("column", &o, "not_null", truth(col.not_null));
            if let Some(d) = &col.default {
                fact("column", &o, "default", listed(d));
            }
            if let Some(g) = &col.generated {
                let s = if g.stored { "stored" } else { "virtual" };
                fact("column", &o, "generated", s.into());
                fact("column", &o, "generation", listed(&g.expr));
            }
            if let Some(id) = &col.identity {
                let s = if id.always { "always" } else { "by default" };
                fact("column", &o, "identity", s.into());
            }
            if let Some(own) = collation_of(col.ty) {
                // A column of a domain naming no COLLATE takes its domain's, or its base domain's.
                let mut by_domain = None;
                let mut at = col.domain.clone();
                for _ in 0..32 {
                    let Some(n) = at.take() else { break };
                    let Some(d) = c.domains.iter().find(|x| crate::oids::full(&x.name) == crate::oids::full(&n)) else {
                        break;
                    };
                    if d.collation.is_some() {
                        by_domain = d.collation.clone();
                        break;
                    }
                    at = Some(d.base.clone());
                }
                fact(
                    "column",
                    &o,
                    "collation",
                    col.collation.clone().or(by_domain).unwrap_or_else(|| own.into()),
                );
            }
        }
        let names = |levels: &[Level]| {
            levels
                .iter()
                .map(|l| t.columns[l.column()].name.clone())
                .collect::<Vec<_>>()
                .join(",")
        };
        // The order a table is given where its DDL names none is no index of PostgreSQL's.
        for o in t
            .orders
            .iter()
            .filter(|o| !o.given() && !t.element_keys.iter().any(|k| k.index == o.name))
        {
            let obj = format!("{}.{}", t.name, o.name);
            if let Some(k) = &o.constraint {
                let ty = if k.primary { "p" } else { "u" };
                fact("constraint", &obj, "type", ty.into());
                fact("constraint", &obj, "columns", names(&o.levels));
                fact("constraint", &obj, "deferrable", truth(k.deferrable));
                fact("constraint", &obj, "period", truth(o.without_overlaps()));
                if !k.primary {
                    fact(
                        "constraint",
                        &obj,
                        "nulls_distinct",
                        truth(o.nulls_distinct),
                    );
                }
            }
            fact("index", &obj, "method", o.method.name().into());
            // PostgreSQL marks a key WITHOUT OVERLAPS's index unique, its EXCLUDE refusing the
            // same key.
            fact(
                "index",
                &obj,
                "unique",
                truth(o.unique || o.without_overlaps()),
            );
            fact(
                "index",
                &obj,
                "primary",
                truth(o.constraint.as_ref().is_some_and(|k| k.primary)),
            );
            fact("index", &obj, "keys", listed_keys(&o.keys));
            fact(
                "index",
                &obj,
                "desc",
                o.desc
                    .iter()
                    .map(|&d| truth(d))
                    .collect::<Vec<_>>()
                    .join(","),
            );
            // PostgreSQL's NULLS FIRST is in the index's own direction; the order's, as its values
            // lie rising.
            fact(
                "index",
                &obj,
                "nulls_first",
                o.nulls_first
                    .iter()
                    .zip(&o.desc)
                    .map(|(&f, &d)| truth(f != d))
                    .collect::<Vec<_>>()
                    .join(","),
            );
            fact("index", &obj, "opclasses", o.opclasses.join(","));
            let include: Vec<String> = o
                .include
                .iter()
                .map(|&i| t.columns[i].name.clone())
                .collect();
            fact("index", &obj, "include", include.join(","));
            fact(
                "index",
                &obj,
                "options",
                o.options
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join(","),
            );
            fact("index", &obj, "nulls_distinct", truth(o.nulls_distinct));
            fact("index", &obj, "clustered", truth(o.clustered));
        }
        let mut told: Vec<&str> = Vec::new();
        for k in &t.element_keys {
            if told.contains(&k.index.as_str()) {
                continue;
            }
            told.push(&k.index);
            let all: Vec<_> = t
                .element_keys
                .iter()
                .filter(|x| x.index == k.index)
                .collect();
            let obj = format!("{}.{}", t.name, k.index);
            let names = |c: &[usize]| {
                let n: Vec<&str> = c.iter().map(|&i| t.columns[i].name.as_str()).collect();
                n.join(",")
            };
            // Each key in its place: the elements', and those of another kind beside them.
            let other = t.orders.iter().find(|o| o.name == k.index);
            let mut others = other.iter().flat_map(|o| o.levels.iter().zip(&o.opclasses));
            let total = all.len() + other.map_or(0, |o| o.levels.len());
            let each = |v: &str| vec![v; total].join(",");
            let (mut keys, mut classes): (Vec<usize>, Vec<&str>) = (Vec::new(), Vec::new());
            for n in 0..total {
                match all.iter().find(|x| x.key == n) {
                    Some(x) => {
                        keys.push(x.column);
                        classes.push(&x.opclass);
                    }
                    None => {
                        let (l, o) = others.next().expect("a key of another kind in its place");
                        keys.push(l.column());
                        classes.push(o);
                    }
                }
            }
            let options: Vec<String> = k.options.iter().map(|(a, b)| format!("{a}={b}")).collect();
            fact("index", &obj, "method", k.method.name().into());
            fact("index", &obj, "unique", truth(false));
            fact("index", &obj, "primary", truth(false));
            fact("index", &obj, "keys", names(&keys));
            fact("index", &obj, "desc", each("false"));
            fact("index", &obj, "nulls_first", each("false"));
            fact("index", &obj, "opclasses", classes.join(","));
            fact("index", &obj, "include", names(&k.include));
            fact("index", &obj, "options", options.join(","));
            fact("index", &obj, "nulls_distinct", truth(true));
            fact("index", &obj, "clustered", truth(false));
        }
        for b in &t.brins {
            let obj = format!("{}.{}", t.name, b.name);
            let none = || vec![truth(false); b.levels.len()].join(",");
            fact("index", &obj, "method", Method::Brin.name().into());
            fact("index", &obj, "unique", truth(false));
            fact("index", &obj, "primary", truth(false));
            fact("index", &obj, "keys", listed_keys(&b.keys));
            fact("index", &obj, "desc", none());
            fact("index", &obj, "nulls_first", none());
            fact("index", &obj, "opclasses", b.opclasses.join(","));
            fact("index", &obj, "include", String::new());
            fact(
                "index",
                &obj,
                "options",
                b.options
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join(","),
            );
            fact("index", &obj, "nulls_distinct", truth(true));
            fact("index", &obj, "clustered", truth(false));
        }
        for k in &t.checks {
            let obj = format!("{}.{}", t.name, k.name);
            fact("constraint", &obj, "type", "c".into());
            fact("constraint", &obj, "check", listed(&k.expr));
            fact("constraint", &obj, "enforced", truth(k.enforced));
            fact("constraint", &obj, "validated", truth(k.valid));
        }
        let names_of = |table: &Table, columns: &[usize]| {
            columns
                .iter()
                .map(|&i| table.columns[i].name.clone())
                .collect::<Vec<_>>()
                .join(",")
        };
        for k in &t.foreign_keys {
            let obj = format!("{}.{}", t.name, k.name);
            let code = |a: &Action| match a {
                Action::NoAction => "a",
                Action::Restrict => "r",
                Action::Cascade => "c",
                Action::SetNull(_) => "n",
                Action::SetDefault(_) => "d",
            };
            fact("constraint", &obj, "type", "f".into());
            fact("constraint", &obj, "columns", names_of(t, &k.columns));
            if let Some(p) = c.table(&k.parent) {
                fact(
                    "constraint",
                    &obj,
                    "references",
                    format!("{}({})", p.name, names_of(p, &k.parent_columns)),
                );
            }
            fact("constraint", &obj, "key", k.key.clone());
            fact(
                "constraint",
                &obj,
                "match",
                if k.full { "f" } else { "s" }.into(),
            );
            fact("constraint", &obj, "on_delete", code(&k.on_delete).into());
            fact("constraint", &obj, "on_update", code(&k.on_update).into());
            let listed = match &k.on_delete {
                Action::SetNull(c) | Action::SetDefault(c) => names_of(t, c),
                _ => String::new(),
            };
            fact("constraint", &obj, "delete_columns", listed);
            fact("constraint", &obj, "deferrable", truth(k.deferrable));
            fact("constraint", &obj, "period", truth(k.period));
            fact("constraint", &obj, "deferred", truth(k.deferred));
            fact("constraint", &obj, "enforced", truth(k.enforced));
            fact("constraint", &obj, "validated", truth(k.valid));
        }
    }
    for ty in &c.types {
        match &ty.kind {
            TypeKind::Enum { labels } => {
                fact("type", &ty.name, "kind", "enum".into());
                fact(
                    "type",
                    &ty.name,
                    "labels",
                    labels
                        .iter()
                        .map(|l| format!("'{}'", l.replace('\'', "''")))
                        .collect::<Vec<_>>()
                        .join(","),
                );
            }
            TypeKind::Composite { fields } => {
                fact("type", &ty.name, "kind", "composite".into());
                fact(
                    "type",
                    &ty.name,
                    "fields",
                    fields
                        .iter()
                        .map(|(n, t, k)| match k {
                            Some(k) => format!("{n} {t} COLLATE {k}"),
                            None => format!("{n} {t}"),
                        })
                        .collect::<Vec<_>>()
                        .join(","),
                );
            }
            TypeKind::Range(r) => {
                fact("type", &ty.name, "kind", "range".into());
                fact("type", &ty.name, "subtype", r.subtype.clone());
                fact("type", &ty.name, "multirange", r.multirange.clone());
                for (f, v) in [
                    ("opclass", &r.opclass),
                    ("collation", &r.collation),
                    ("canonical", &r.canonical),
                    ("subtype_diff", &r.subtype_diff),
                ] {
                    if let Some(v) = v {
                        fact("type", &ty.name, f, v.clone());
                    }
                }
                fact("type", &r.multirange, "kind", "multirange".into());
                fact("type", &r.multirange, "range", ty.name.clone());
            }
        }
    }
    for d in &c.domains {
        fact("domain", &d.name, "base", d.base.clone());
        fact("domain", &d.name, "not_null", truth(d.not_null));
        if let Some(e) = &d.default {
            fact("domain", &d.name, "default", listed(e));
        }
        if let Some(k) = &d.collation {
            fact("domain", &d.name, "collation", k.clone());
        }
        for k in &d.checks {
            let obj = format!("{}.{}", d.name, k.name);
            fact("domain constraint", &obj, "check", listed(&k.check));
            fact("domain constraint", &obj, "validated", truth(k.valid));
        }
    }
    for s in &c.sequences {
        let n = &s.name;
        fact("sequence", n, "type", s.ty.column().pg_name());
        fact("sequence", n, "start", s.start.to_string());
        fact("sequence", n, "increment", s.increment.to_string());
        fact("sequence", n, "min", s.min.to_string());
        fact("sequence", n, "max", s.max.to_string());
        fact("sequence", n, "cache", s.cache.to_string());
        fact("sequence", n, "cycle", truth(s.cycle));
        fact("sequence", n, "last_value", s.last_value.to_string());
        fact("sequence", n, "is_called", truth(s.is_called));
        fact(
            "sequence",
            n,
            "owned_by",
            s.owned_by
                .as_ref()
                .map(|(t, c)| format!("{t}.{c}"))
                .unwrap_or_default(),
        );
        fact("sequence", n, "identity", truth(s.identity));
    }
    for k in &c.collations {
        fact("collation", &k.name, "provider", k.provider.clone());
        if k.provider == "libc" {
            let base = k.locale.clone().unwrap_or_default();
            fact(
                "collation",
                &k.name,
                "collate",
                k.lc_collate.clone().unwrap_or(base.clone()),
            );
            fact(
                "collation",
                &k.name,
                "ctype",
                k.lc_ctype.clone().unwrap_or(base),
            );
        } else {
            fact(
                "collation",
                &k.name,
                "locale",
                k.locale.clone().unwrap_or_default(),
            );
        }
        fact(
            "collation",
            &k.name,
            "deterministic",
            truth(k.deterministic),
        );
        if let Some(r) = &k.rules {
            fact("collation", &k.name, "rules", r.clone());
        }
    }
    // Each view's columns, by the names its column list gives and its question returns.
    for v in &c.views {
        let text = only_read(&v.query).0;
        let bound = crate::grammar::bound(&text);
        let parsed = crate::read::image::parse_sql(bound.as_deref().unwrap_or(&text));
        let made = match parsed.as_deref() {
            Ok([Statement::Query(q)]) => crate::read::view_columns(c, q).unwrap_or_default(),
            _ => Vec::new(),
        };
        let named: Vec<String> = made
            .iter()
            .enumerate()
            .map(|(i, n)| v.columns.get(i).unwrap_or(n).clone())
            .collect();
        fact("view", &v.name, "columns", named.join(","));
    }
    out.sort();
    out
}
/// Calls `f` on an expression and on each expression inside it that the snail reads.
pub(crate) fn each_expr(e: &Expr, f: &mut dyn FnMut(&Expr)) {
    f(e);
    match e {
        Expr::BinaryOp { left, right, .. }
        | Expr::IsDistinctFrom(left, right)
        | Expr::IsNotDistinctFrom(left, right) => {
            each_expr(left, f);
            each_expr(right, f);
        }
        Expr::UnaryOp { expr, .. }
        | Expr::Nested(expr)
        | Expr::Cast { expr, .. }
        | Expr::Collate { expr, .. }
        | Expr::Extract { expr, .. }
        | Expr::IsNull(expr)
        | Expr::IsNotNull(expr)
        | Expr::IsTrue(expr)
        | Expr::IsNotTrue(expr)
        | Expr::IsFalse(expr)
        | Expr::IsNotFalse(expr)
        | Expr::IsUnknown(expr)
        | Expr::IsNotUnknown(expr)
        | Expr::IsNormalized { expr, .. }
        | Expr::IsJson { expr, .. } => each_expr(expr, f),
        Expr::Between {
            expr, low, high, ..
        } => {
            each_expr(expr, f);
            each_expr(low, f);
            each_expr(high, f);
        }
        Expr::InList { expr, list, .. } => {
            each_expr(expr, f);
            for x in list {
                each_expr(x, f);
            }
        }
        Expr::Like { expr, pattern, .. } | Expr::ILike { expr, pattern, .. } => {
            each_expr(expr, f);
            each_expr(pattern, f);
        }
        Expr::AtTimeZone {
            timestamp,
            time_zone,
        } => {
            each_expr(timestamp, f);
            each_expr(time_zone, f);
        }
        Expr::Case {
            operand,
            conditions,
            else_result,
            ..
        } => {
            if let Some(x) = operand {
                each_expr(x, f);
            }
            for c in conditions {
                each_expr(&c.condition, f);
                each_expr(&c.result, f);
            }
            if let Some(x) = else_result {
                each_expr(x, f);
            }
        }
        Expr::Function(func) => {
            if let FunctionArguments::List(l) = &func.args {
                for a in &l.args {
                    if let FunctionArg::Unnamed(FunctionArgExpr::Expr(x))
                    | FunctionArg::Named {
                        arg: FunctionArgExpr::Expr(x),
                        ..
                    } = a
                    {
                        each_expr(x, f);
                    }
                }
            }
        }
        Expr::AnyOp { left, right, .. } | Expr::AllOp { left, right, .. } => {
            each_expr(left, f);
            each_expr(right, f);
        }
        Expr::Array(a) => {
            for x in &a.elem {
                each_expr(x, f);
            }
        }
        Expr::Tuple(xs) => {
            for x in xs {
                each_expr(x, f);
            }
        }
        Expr::SimilarTo { expr, pattern, .. } => {
            each_expr(expr, f);
            each_expr(pattern, f);
        }
        Expr::Substring {
            expr,
            substring_from,
            substring_for,
            ..
        } => {
            each_expr(expr, f);
            for x in [substring_from, substring_for].into_iter().flatten() {
                each_expr(x, f);
            }
        }
        Expr::Trim {
            expr, trim_what, ..
        } => {
            each_expr(expr, f);
            if let Some(x) = trim_what {
                each_expr(x, f);
            }
        }
        Expr::Position { expr, r#in } => {
            each_expr(expr, f);
            each_expr(r#in, f);
        }
        Expr::Ceil { expr, .. } | Expr::Floor { expr, .. } => each_expr(expr, f),
        Expr::Overlay {
            expr,
            overlay_what,
            overlay_from,
            overlay_for,
        } => {
            each_expr(expr, f);
            each_expr(overlay_what, f);
            each_expr(overlay_from, f);
            if let Some(x) = overlay_for {
                each_expr(x, f);
            }
        }
        _ => {}
    }
}

/// What a foreign key's action writes where a parent's row is deleted or its key updated: nothing,
/// the rows that reference it, or the columns it sets in them.
enum Writes {
    Nothing,
    Rows,
    Columns(Vec<usize>),
}

fn writes(k: &ForeignKey, action: &Action, deleting: bool) -> Writes {
    match action {
        Action::NoAction | Action::Restrict => Writes::Nothing,
        Action::Cascade if deleting => Writes::Rows,
        _ => Writes::Columns(k.set_by(action)),
    }
}

/// Whether two keys on one parent, acting on one of its rows deleted or updated, meet: one writes
/// rows or columns the other reads or writes, and the two are not one key written twice.
fn meet(k: &ForeignKey, a: &Action, o: &ForeignKey, b: &Action, deleting: bool) -> bool {
    let pairs = |f: &ForeignKey| {
        let mut p: Vec<(usize, usize)> = f
            .columns
            .iter()
            .copied()
            .zip(f.parent_columns.iter().copied())
            .collect();
        p.sort();
        p
    };
    if a == b && pairs(k) == pairs(o) {
        return false;
    }
    let reads = |set: &[usize], f: &ForeignKey| set.iter().any(|c| f.columns.contains(c));
    match (writes(k, a, deleting), writes(o, b, deleting)) {
        (Writes::Nothing, Writes::Nothing) | (Writes::Rows, Writes::Rows) => false,
        (Writes::Rows, Writes::Nothing) | (Writes::Nothing, Writes::Rows) => true,
        (Writes::Rows, Writes::Columns(c)) | (Writes::Nothing, Writes::Columns(c)) => reads(&c, k),
        (Writes::Columns(c), Writes::Rows) | (Writes::Columns(c), Writes::Nothing) => reads(&c, o),
        (Writes::Columns(c), Writes::Columns(d)) => reads(&c, o) || reads(&d, k),
    }
}

/// A place past `gone` moved down one, as the column at `gone` is taken out.
fn moved_down(c: &mut usize, gone: usize) {
    if *c > gone {
        *c -= 1;
    }
}

/// A place at `at` or past it moved up one, as a column is put in at `at`.
fn moved_up(c: &mut usize, at: usize) {
    if *c >= at {
        *c += 1;
    }
}

/// Takes out each column a table keeps an expression in that no index keys or reads any more, the
/// places past it moved down.
fn unkeyed(t: &mut Declared) {
    for c in (0..t.columns.len()).rev() {
        if !t.columns[c].is_keyed() {
            continue;
        }
        let read = t.primary.iter().chain(&t.uniques).chain(&t.indexes).any(|k| {
            k.levels.iter().any(|l| l.column() == c)
                || k.include.contains(&c)
                || k.predicate_columns.contains(&c)
        });
        if read {
            continue;
        }
        t.columns.remove(c);
        for k in t.primary.iter_mut().chain(t.uniques.iter_mut()).chain(t.indexes.iter_mut()) {
            for l in &mut k.levels {
                let (Level::Column(x) | Level::MonthUtc(x) | Level::Scaled(x, _)) = l;
                moved_down(x, c);
            }
            k.include.iter_mut().chain(&mut k.predicate_columns).for_each(|x| moved_down(x, c));
        }
    }
}

/// A catalog row's value as text, empty where it is NULL.
fn r_text(row: &HashMap<&'static str, Option<String>>, k: &str) -> String {
    row.get(k).cloned().flatten().unwrap_or_default()
}

/// Refuses a foreign key that meets another enforced key of its table on the same parent, ON
/// DELETE or ON UPDATE: PostgreSQL acts on the two in the order its names for their triggers sort.
fn parting(child: &str, keys: &[ForeignKey], k: &ForeignKey) -> Result<()> {
    if !k.enforced {
        return Ok(());
    }
    for o in keys.iter().filter(|o| o.enforced && o.parent == k.parent) {
        for (a, b, deleting) in [
            (&k.on_delete, &o.on_delete, true),
            (&k.on_update, &o.on_update, false),
        ] {
            if meet(k, a, o, b, deleting) {
                return Err(Error::new(format!(
                    "foreign keys \"{}\" and \"{}\" of relation \"{}\" both act ON {} of \"{}\", \
                     one writing what the other reads, and PostgreSQL's answer follows the order \
                     their triggers fire in: such a pair is not read",
                    o.name,
                    k.name,
                    bare(child),
                    if deleting { "DELETE" } else { "UPDATE" },
                    bare(&k.parent)
                )));
            }
        }
    }
    Ok(())
}

/// The columns an expression reads, each once, in the order it first reads them.
pub(crate) fn references(e: &Expr) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    each_expr(e, &mut |x| {
        let n = match x {
            Expr::Identifier(i) => Some(ident(i)),
            Expr::CompoundIdentifier(p) => p.last().map(ident),
            _ => None,
        };
        if let Some(n) = n {
            if !out.contains(&n) {
                out.push(n);
            }
        }
    });
    out
}

/// An expression of a CHECK or a generated column of the table `table` read over the table alone,
/// as 18.6 reads it: refused where it names a column the table does not hold, or a relation but the
/// table, in 18.6's words. `holds` says whether the table holds a column.
fn named_in(table: &str, e: &Expr, holds: &dyn Fn(&str) -> bool) -> Result<()> {
    let (schema, own) = (schema_of(table), bare(table));
    let ours = |s: &str| s == schema || (schema.is_empty() && s == "public");
    let missing = |t: &str| Error::coded("42P01", format!("missing FROM-clause entry for table \"{t}\""));
    let absent = |t: Option<&str>, c: &str| match t {
        Some(t) => Error::coded("42703", format!("column {t}.{c} does not exist")),
        None => Error::coded("42703", format!("column \"{c}\" does not exist")),
    };
    let mut refused = None;
    each_expr(e, &mut |x| {
        let names: Vec<String> = match x {
            Expr::Identifier(i) => vec![ident(i)],
            Expr::CompoundIdentifier(p) => p.iter().map(ident).collect(),
            _ => return,
        };
        let why = match names.as_slice() {
            [c] => (!holds(c)).then(|| absent(None, c)),
            [t, c] if t == own => (!holds(c)).then(|| absent(Some(t), c)),
            [t, _] => Some(missing(t)),
            [s, t, c] if ours(s) && t == own => (!holds(c)).then(|| absent(Some(t), c)),
            [_, t, _] if t == own => Some(Error::coded(
                "42P01",
                format!(
                    "invalid reference to FROM-clause entry for table \"{t}\"\nDETAIL:  There is an \
                     entry for table \"{t}\", but it cannot be referenced from this part of the query."
                ),
            )),
            [_, t, _] => Some(missing(t)),
            _ => None,
        };
        if refused.is_none() {
            refused = why;
        }
    });
    refused.map_or(Ok(()), Err)
}

/// An expression `named_in` took, each of its names its column's alone, as 18.6 keeps it.
fn unqualified(e: &mut Expr) {
    let _ = sqlparser::ast::visit_expressions_mut(e, |x| {
        if let Expr::CompoundIdentifier(p) = x {
            if let Some(c) = p.last().cloned() {
                *x = Expr::Identifier(c);
            }
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
}

/// `nextval('<sequence>'::regclass)`, as PostgreSQL writes a serial's DEFAULT.
fn nextval_expr(sequence: &str) -> Expr {
    expression(
        &Tokenizer::new(
            &PostgreSqlDialect {},
            &format!("nextval('{}'::regclass)", sequence.replace('\'', "''")),
        )
        .tokenize()
        .unwrap(),
    )
    .unwrap()
}

/// A routine's body written in SQL's own words, taken out of its statement's words before
/// sqlparser reads the rest: the expression after RETURN, or the statements of BEGIN ATOMIC.
pub(crate) enum SqlBody {
    Return(String),
    Atomic(Vec<String>),
}

/// A CREATE FUNCTION's words without its body in SQL's own words, and that body: RETURN to the
/// statement's end, or BEGIN ATOMIC to its END, each found outside parentheses.
pub(crate) fn sql_body(tokens: &[Token]) -> Result<(Vec<Token>, Option<SqlBody>)> {
    let word = |t: Option<&Token>| match t {
        Some(Token::Word(w)) if w.quote_style.is_none() => w.value.to_ascii_uppercase(),
        _ => String::new(),
    };
    let solid = |from: usize| {
        tokens
            .get(from..)
            .unwrap_or(&[])
            .iter()
            .position(|t| !matches!(t, Token::Whitespace(_)))
            .map(|i| from + i)
    };
    let mut parens = 0i64;
    for (i, t) in tokens.iter().enumerate() {
        match t {
            Token::LParen => parens += 1,
            Token::RParen => parens -= 1,
            Token::Word(_) if parens == 0 => match word(Some(t)).as_str() {
                "RETURN" => {
                    let text = written(&tokens[i + 1..]);
                    return Ok((tokens[..i].to_vec(), Some(SqlBody::Return(text))));
                }
                "BEGIN" if solid(i + 1).is_some_and(|j| word(tokens.get(j)) == "ATOMIC") => {
                    let start = solid(i + 1).unwrap_or(i) + 1;
                    let (mut depth, mut inner) = (1usize, 0i64);
                    let mut statements: Vec<Vec<Token>> = vec![Vec::new()];
                    let mut end = None;
                    for (j, u) in tokens.iter().enumerate().skip(start) {
                        match u {
                            Token::LParen => inner += 1,
                            Token::RParen => inner -= 1,
                            Token::SemiColon if depth == 1 => {
                                statements.push(Vec::new());
                                continue;
                            }
                            Token::Word(_) if inner == 0 => match word(Some(u)).as_str() {
                                "BEGIN" | "CASE" => depth += 1,
                                "END" => {
                                    depth -= 1;
                                    if depth == 0 {
                                        end = Some(j);
                                        break;
                                    }
                                }
                                _ => {}
                            },
                            _ => {}
                        }
                        statements.last_mut().expect("a statement").push(u.clone());
                    }
                    let Some(end) = end else {
                        return Err(Error::new("syntax error at end of input"));
                    };
                    if let Some(k) = solid(end + 1) {
                        return Err(Error::new(format!(
                            "syntax error at or near \"{}\"",
                            tokens[k]
                        )));
                    }
                    let statements = statements
                        .iter()
                        .map(|s| written(s))
                        .filter(|s| !s.is_empty())
                        .collect();
                    return Ok((tokens[..i].to_vec(), Some(SqlBody::Atomic(statements))));
                }
                _ => {}
            },
            _ => {}
        }
    }
    Ok((tokens.to_vec(), None))
}

/// An expression written to the end of its text, refused as PostgreSQL's grammar refuses a word
/// after it.
fn whole_expression(text: &str) -> Result<()> {
    let tokens = crate::read::image::tokens(text)?;
    let mut p = Parser::new(&crate::grammar::POSTGRES).with_tokens_with_locations(tokens);
    p.parse_expr()?;
    match p.next_token().token {
        Token::EOF => Ok(()),
        t => Err(Error::new(format!("syntax error at or near \"{t}\""))),
    }
}

/// A body's one statement read: a SELECT of one expression and nothing else, its expression; any
/// other question, as a subquery of it, which a call runs as its statement. A question of other
/// than one column is refused as PostgreSQL refuses it when the function is made, where its
/// body is `checked`.
fn body_expression(
    name: &str,
    text: &str,
    returns: ColumnType,
    relations: &crate::read::own::Relations,
    checked: bool,
) -> Result<Expr> {
    let refused = |e: Error| body_refused(name, text, checked, e);
    // Its words as a statement's are read, then its operators as PostgreSQL's grammar binds them.
    let text = crate::read::scanned_unseeded(text, crate::regs::LATEST).map_err(refused)?;
    // ONLY before a table read as the statement run reads it.
    let only = crate::read::spelled::grammar_spelled(&text, crate::regs::LATEST).map_err(refused)?;
    let text = only.map(std::borrow::Cow::Owned).unwrap_or(text);
    let bound = crate::grammar::bound(&text);
    let parsed =
        crate::read::image::parse_sql(bound.as_deref().unwrap_or(&text)).map_err(refused)?;
    let q = last_question(name, &parsed, returns)?;
    let alone = q.with.is_none()
        && q.order_by.is_none()
        && q.limit_clause.is_none()
        && q.fetch.is_none()
        && q.locks.is_empty();
    if let SetExpr::Select(s) = q.body.as_ref() {
        for item in &s.projection {
            if let SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } = item {
                if checked {
                    one_column_subqueries(e, relations)?;
                }
            }
        }
        let grouped = !matches!(
            &s.group_by,
            sqlparser::ast::GroupByExpr::Expressions(g, m) if g.is_empty() && m.is_empty()
        );
        if alone
            && s.from.is_empty()
            && s.selection.is_none()
            && s.having.is_none()
            && s.distinct.is_none()
            && !grouped
            && s.projection.len() == 1
        {
            return match &s.projection[0] {
                SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                    Ok(e.clone())
                }
                _ => Err(Error::new(format!("{name}: its body is not one expression"))),
            };
        }
    }
    // A set of records of no OUT parameters gives any number; its call's list is held to them.
    let any = crate::read::own::record_of_none(returns);
    if checked && !any && crate::read::own::columns_written(&q, relations).is_some_and(|n| n != 1) {
        return Err(one_column(returns));
    }
    Ok(Expr::Subquery(q.clone()))
}

/// A body's last statement as its question: a write's RETURNING as the question of its relations
/// that types it, any other statement as PostgreSQL refuses a function's final statement that
/// returns nothing.
fn last_question(
    name: &str,
    parsed: &[Statement],
    returns: ColumnType,
) -> Result<Box<sqlparser::ast::Query>> {
    use sqlparser::ast::FromTable;
    let mismatch = || {
        Error::new(format!(
            "return type mismatch in function declared to return {}\nDETAIL:  Function's final \
             statement must be SELECT or INSERT/UPDATE/DELETE/MERGE RETURNING.",
            crate::regs::type_shown(returns)
        ))
    };
    let shown = |items: &[SelectItem]| {
        items.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
    };
    let (items, from) = match parsed {
        [Statement::Query(q)] => return Ok(q.clone()),
        [Statement::Insert(i)] => {
            let alias = i.table_alias.as_ref().map(|a| format!(" AS {}", a.alias)).unwrap_or_default();
            (i.returning.as_deref(), format!("{}{alias}", i.table))
        }
        [Statement::Update(u)] => {
            let mut from = vec![u.table.to_string()];
            if let Some(
                sqlparser::ast::UpdateTableFromKind::BeforeSet(f)
                | sqlparser::ast::UpdateTableFromKind::AfterSet(f),
            ) = &u.from
            {
                from.extend(f.iter().map(ToString::to_string));
            }
            (u.returning.as_deref(), from.join(", "))
        }
        [Statement::Delete(d)] => {
            let (FromTable::WithFromKeyword(t) | FromTable::WithoutKeyword(t)) = &d.from;
            let from: Vec<String> =
                t.iter().chain(d.using.iter().flatten()).map(ToString::to_string).collect();
            (d.returning.as_deref(), from.join(", "))
        }
        [Statement::Merge { .. }] => {
            return Err(Error::new(format!("{name}: a body whose last statement is a MERGE is not read")))
        }
        [_] => return Err(mismatch()),
        [] => return Err(mismatch()),
        _ => return Err(Error::new(format!("{name}: its body is not one SELECT"))),
    };
    let Some(items) = items else {
        return Err(mismatch());
    };
    let text = format!("SELECT {} FROM {from}", shown(items));
    match crate::read::image::parse_sql(&text)?.pop() {
        Some(Statement::Query(q)) => Ok(q),
        _ => Err(mismatch()),
    }
}

/// The body of a function of several OUT parameters, or of a composite result, read: its one
/// question, which a call runs as its statement and whose first row is the record. One of other
/// than a column for each field is refused as PostgreSQL refuses it when the function is made; a
/// composite's may be its one column, the whole row, which its type then decides; where its body is
/// `checked`.
fn outputs_body(
    name: &str,
    text: &str,
    outputs: usize,
    returns: ColumnType,
    composite: bool,
    relations: &crate::read::own::Relations,
    checked: bool,
) -> Result<Expr> {
    let refused = |e: Error| body_refused(name, text, checked, e);
    let text = crate::read::scanned_unseeded(text, crate::regs::LATEST).map_err(refused)?;
    // ONLY before a table read as the statement run reads it.
    let only = crate::read::spelled::grammar_spelled(&text, crate::regs::LATEST).map_err(refused)?;
    let text = only.map(std::borrow::Cow::Owned).unwrap_or(text);
    let bound = crate::grammar::bound(&text);
    let parsed =
        crate::read::image::parse_sql(bound.as_deref().unwrap_or(&text)).map_err(refused)?;
    let q = last_question(name, &parsed, returns)?;
    if !checked {
        return Ok(Expr::Subquery(q));
    }
    let mismatch = |why: &str| {
        Error::new(format!(
            "return type mismatch in function declared to return {}\nDETAIL:  Final \
             statement returns {why} columns.",
            crate::regs::type_shown(returns)
        ))
    };
    match crate::read::own::columns_written(&q, relations) {
        Some(1) if composite => Ok(Expr::Subquery(q.clone())),
        Some(n) if n < outputs => Err(mismatch("too few")),
        Some(n) if n > outputs => Err(mismatch("too many")),
        _ => Ok(Expr::Subquery(q.clone())),
    }
}

/// Refuses a subquery of `e` whose value stands where an expression's does, and that returns other
/// than one column, as PostgreSQL's parser refuses it; one beside a row is a row's.
fn one_column_subqueries(e: &Expr, relations: &crate::read::own::Relations) -> Result<()> {
    use sqlparser::ast::{FunctionArg, FunctionArgExpr, FunctionArguments};
    match e {
        Expr::Subquery(q) => match crate::read::own::columns_written(q, relations) {
            Some(n) if n != 1 => Err(Error::new("subquery must return only one column")),
            _ => Ok(()),
        },
        Expr::Nested(x)
        | Expr::UnaryOp { expr: x, .. }
        | Expr::Cast { expr: x, .. }
        | Expr::IsNull(x)
        | Expr::IsNotNull(x) => one_column_subqueries(x, relations),
        Expr::BinaryOp { left, right, .. }
            if !matches!(left.as_ref(), Expr::Tuple(_)) && !matches!(right.as_ref(), Expr::Tuple(_)) =>
        {
            one_column_subqueries(left, relations)?;
            one_column_subqueries(right, relations)
        }
        Expr::Function(f) => match &f.args {
            FunctionArguments::List(l) => l.args.iter().try_for_each(|a| match a {
                FunctionArg::Unnamed(FunctionArgExpr::Expr(x)) => one_column_subqueries(x, relations),
                _ => Ok(()),
            }),
            _ => Ok(()),
        },
        _ => Ok(()),
    }
}

/// PostgreSQL's refusal of a function whose last statement returns other than one column.
pub(crate) fn one_column(returns: ColumnType) -> Error {
    Error::new(format!(
        "return type mismatch in function declared to return {}\nDETAIL:  Final statement must \
         return exactly one column.",
        crate::regs::type_shown(returns)
    ))
}

/// A function written in SQL: its name, its parameters' types, names and DEFAULTs, and its body's
/// one expression, written after AS, after RETURN or inside BEGIN ATOMIC (`sql`, taken out of its
/// words). Refused in PostgreSQL's words where its CREATE FUNCTION refuses it. A `procedure`
/// returns the record of its INOUT and OUT parameters, or void where it has none, and its last
/// statement may be any where it returns void.
fn function(
    f: &sqlparser::ast::CreateFunction,
    sql: Option<SqlBody>,
    held: &dyn Fn(&DataType) -> Result<(ColumnType, Option<String>)>,
    relations: &crate::read::own::Relations,
    procedure: bool,
    clauses: &Clauses,
    unchecked: bool,
) -> Result<Function> {
    let name = object_name(&f.name);
    // A procedure takes SECURITY and SET alone of a function's attributes.
    let attributes = f.behavior.is_some()
        || f.called_on_null.is_some()
        || f.parallel.is_some()
        || clauses.cost.is_some()
        || clauses.rows.is_some()
        || clauses.leakproof.is_some()
        || clauses.window
        || clauses.support.is_some();
    if procedure && attributes {
        return Err(Error::new("invalid attribute in procedure definition"));
    }
    if clauses.cost.is_some_and(|c| c <= 0.0) {
        return Err(Error::coded("22023", "COST must be positive"));
    }
    if clauses.rows.is_some_and(|r| r <= 0.0) {
        return Err(Error::coded("22023", "ROWS must be positive"));
    }
    let language = f.language.as_ref().map(ident);
    let quoted = match &f.function_body {
        None => None,
        Some(
            CreateFunctionBody::AsBeforeOptions {
                body: Expr::Value(v),
                link_symbol: None,
            }
            | CreateFunctionBody::AsAfterOptions(Expr::Value(v)),
        ) => match &v.value {
            Value::DollarQuotedString(s) => Some(s.value.clone()),
            Value::SingleQuotedString(s) => Some(s.clone()),
            _ => return Err(Error::new(format!("{name}: its body is not read"))),
        },
        Some(_) => return Err(Error::new(format!("{name}: its body is not read"))),
    };
    match (&language, &sql) {
        (None, None) => return Err(Error::new("no language specified")),
        (Some(l), None) if l != "sql" && !language_held(l, crate::regs::LATEST) => {
            return Err(Error::coded("42704", format!("language \"{l}\" does not exist")))
        }
        (Some(l), None) if l != "sql" => {
            return Err(Error::new(format!(
                "{name}: LANGUAGE {l} is not read: a snail's functions and procedures are written \
                 in SQL alone"
            )))
        }
        _ => {}
    }
    let (mut args, mut arg_names, mut defaults) = (Vec::new(), Vec::new(), Vec::new());
    let (mut outputs, mut modes) = (Vec::new(), Vec::new());
    let (mut arg_domains, mut output_domains) = (Vec::new(), Vec::new());
    // Each parameter's name and mode, as the parameters before it hold them.
    let mut written: Vec<(Option<String>, char)> = Vec::new();
    // A trigger's function, which 18.6 refuses written in SQL.
    if let Some(Some(t)) = match &f.return_type {
        Some(sqlparser::ast::FunctionReturnType::DataType(dt))
        | Some(sqlparser::ast::FunctionReturnType::SetOf(dt)) => Some(trigger_type(dt)),
        None => None,
    } {
        return Err(Error::new(format!("SQL functions cannot return type {t}")));
    }
    for a in f.args.as_deref().unwrap_or(&[]) {
        if let Some(t) = trigger_type(&a.data_type) {
            return Err(Error::new(format!("SQL functions cannot have arguments of type {t}")));
        }
        let (ty, domain) = held(&a.data_type)?;
        let ty = crate::read::own::parameter_type(ty);
        let mode = match &a.mode {
            None | Some(sqlparser::ast::ArgMode::In) => 'i',
            Some(sqlparser::ast::ArgMode::Out) => 'o',
            Some(sqlparser::ast::ArgMode::InOut) => 'b',
            Some(sqlparser::ast::ArgMode::Variadic) => 'v',
        };
        // No input after a VARIADIC one, which takes an array.
        if mode != 'o' && modes.contains(&'v') {
            return Err(Error::coded(
                "42P13",
                "VARIADIC parameter must be the last input parameter",
            ));
        }
        // Nor, in a procedure, an output.
        if procedure && mode == 'o' && modes.contains(&'v') {
            return Err(Error::coded("42P13", "VARIADIC parameter must be the last parameter"));
        }
        if mode == 'v' && crate::read::typed::element_of(ty).is_none() {
            return Err(Error::coded("42P13", "VARIADIC parameter must be an array"));
        }
        let named = a.name.as_ref().map(ident);
        // An IN parameter and an OUT one may share a name.
        if let Some(n) = &named {
            let apart = |m: char| matches!((mode, m), ('i' | 'v', 'o') | ('o', 'i' | 'v'));
            if written.iter().any(|(x, m)| x.as_ref() == Some(n) && !apart(*m)) {
                return Err(Error::new(format!(
                    "parameter name \"{n}\" used more than once"
                )));
            }
        }
        written.push((named.clone(), mode));
        let input = mode != 'o';
        match &a.default_expr {
            Some(_) if !input => {
                return Err(Error::new("only input parameters can have default values"))
            }
            Some(e) => defaults.push(e.clone()),
            None if input && !defaults.is_empty() => {
                return Err(Error::new(
                    "input parameters after one with a default value must also have defaults",
                ))
            }
            None => {}
        }
        if input {
            args.push(ty);
            arg_names.push(named.clone());
            arg_domains.push(domain.clone());
        }
        if !matches!(mode, 'i' | 'v') {
            outputs.push((named, ty));
            output_domains.push(domain);
        }
        modes.push(mode);
    }
    if f.temporary
        || f.or_alter
        || f.using.is_some()
        || f.determinism_specifier.is_some()
        || f.options.is_some()
        || f.remote_connection.is_some()
    {
        return Err(Error::new(format!(
            "{name}: only its arguments, RETURNS, LANGUAGE, its attributes and its body are read"
        )));
    }
    // RETURNS TABLE's columns are parameters of their own mode after the others, as 18.6's grammar
    // makes them, and the function returns a set of them.
    use sqlparser::ast::FunctionReturnType as R;
    let table = match &f.return_type {
        Some(R::DataType(DataType::Table(Some(columns)))) => Some(columns),
        _ => None,
    };
    if let Some(columns) = table {
        if !outputs.is_empty() {
            return Err(Error::new(
                "OUT and INOUT arguments aren't allowed in TABLE functions",
            ));
        }
        for c in columns {
            let n = ident(&c.name);
            if written.iter().any(|(x, m)| x.as_ref() == Some(&n) && !matches!(*m, 'i' | 'v')) {
                return Err(Error::new(format!("parameter name \"{n}\" used more than once")));
            }
            written.push((Some(n.clone()), 't'));
            let (ty, domain) = held(&c.data_type)?;
            outputs.push((Some(n), crate::read::own::parameter_type(ty)));
            output_domains.push(domain);
            modes.push('t');
        }
    }
    // What its OUT parameters make it return: the one's type, or a record of them all; a
    // procedure's a record of them however many, or void.
    let required = match outputs.as_slice() {
        [] if procedure => Some(VOID),
        [] => None,
        [(_, t)] if !procedure => Some(*t),
        many => Some(crate::read::own::outputs_record(many)),
    };
    let record = |dt: &DataType| {
        matches!(dt, DataType::Custom(n, m) if m.is_empty() && object_name(n).eq_ignore_ascii_case("record"))
    };
    let declared = |dt: &DataType, r: ColumnType| -> Result<ColumnType> {
        let declared = match record(dt) {
            true => (outputs.len() > 1).then_some(r),
            false => held(dt).ok().map(|(t, _)| t),
        };
        if declared != Some(r) {
            let shown = match outputs.len() {
                1 => r.pg_name(),
                _ => "record".into(),
            };
            return Err(Error::new(format!(
                "function result type must be {shown} because of OUT parameters"
            )));
        }
        Ok(r)
    };
    let retset = table.is_some() || matches!(f.return_type, Some(R::SetOf(_)));
    if clauses.rows.is_some() && !retset {
        return Err(Error::coded(
            "22023",
            "ROWS is not applicable when function does not return a set",
        ));
    }
    let returns = match (&f.return_type, required) {
        (Some(R::DataType(_)), Some(r)) if table.is_some() => r,
        (Some(R::DataType(dt) | R::SetOf(dt)), Some(r)) => declared(dt, r)?,
        // A function returning void, as a procedure does: its last statement's rows let go; a set
        // of void, no row.
        (Some(R::DataType(DataType::Custom(n, m)) | R::SetOf(DataType::Custom(n, m))), None)
            if m.is_empty() && matches!(object_name(n).as_str(), "void" | "pg_catalog.void") =>
        {
            VOID
        }
        (Some(R::DataType(dt) | R::SetOf(dt)), None) if !record(dt) => held(dt)?.0,
        // A set of records of no OUT parameters, its columns those a call's column definition list
        // names.
        (Some(R::SetOf(_)), None) => crate::read::own::outputs_record(&[]),
        (Some(R::DataType(dt)), None) => {
            return Err(Error::new(format!("{name}: RETURNS {dt} of no OUT parameters is not read")))
        }
        (None, Some(r)) => r,
        (None, None) => return Err(Error::new("function result type must be specified")),
    };
    // The domain it returns: RETURNS's, or its one OUT parameter's.
    let returns_domain = match (&f.return_type, output_domains.as_slice()) {
        (Some(R::DataType(dt) | R::SetOf(dt)), []) if !record(dt) && returns != VOID => held(dt)?.1,
        (_, [one]) if !procedure => one.clone(),
        _ => None,
    };
    let volatility = match f.behavior {
        Some(sqlparser::ast::FunctionBehavior::Immutable) => 'i',
        Some(sqlparser::ast::FunctionBehavior::Stable) => 's',
        Some(sqlparser::ast::FunctionBehavior::Volatile) | None => 'v',
    };
    let strict = matches!(
        f.called_on_null,
        Some(
            sqlparser::ast::FunctionCalledOnNull::ReturnsNullOnNullInput
                | sqlparser::ast::FunctionCalledOnNull::Strict
        )
    );
    let parallel = match f.parallel {
        Some(sqlparser::ast::FunctionParallel::Safe) => 's',
        Some(sqlparser::ast::FunctionParallel::Restricted) => 'r',
        Some(sqlparser::ast::FunctionParallel::Unsafe) | None => 'u',
    };
    if sql.is_some() && quoted.is_some() {
        return Err(Error::new("duplicate function body specified"));
    }
    if sql.is_some() && language.as_deref().is_some_and(|l| l != "sql") {
        return Err(Error::new(
            "inline SQL function body only valid for language SQL",
        ));
    }
    // The statement as written, and as read: the string after AS; RETURN's expression, read as a
    // SELECT of it; or BEGIN ATOMIC's one statement, a RETURN or a SELECT.
    // Of several statements, the last is read so and those before it are kept as written.
    // With the check off, a quoted body that does not read is made, and refused where it is called.
    let mut unread = None;
    let (form, statement, selected, before, source) = match (sql, quoted) {
        // The string read as a statement, as CREATE FUNCTION checks it, its labels among it.
        (None, Some(text)) => {
            let read = crate::read::ddl_labels(&text).and_then(|_| statements(&text));
            let read = read.and_then(|s| if unchecked { body_parsed(&text).map(|()| s) } else { Ok(s) });
            let parts = match read {
                Ok(parts) => parts,
                Err(e) if unchecked => {
                    unread = Some(e);
                    Vec::new()
                }
                Err(e) => return Err(unparsed(&name, &text, e)),
            };
            let mut parts: Vec<String> = parts.iter().map(|s| crate::ddl::written(s)).collect();
            match parts.pop() {
                Some(last) if !parts.is_empty() => {
                    (BodyForm::Quoted, last.clone(), last, parts, text)
                }
                _ => (BodyForm::Quoted, text.clone(), text.clone(), Vec::new(), text),
            }
        }
        (Some(SqlBody::Return(text)), None) => {
            whole_expression(&text)?;
            let selected = format!("SELECT {text}");
            (BodyForm::Return, text, selected, Vec::new(), String::new())
        }
        (Some(SqlBody::Atomic(statements)), None) => match statements.split_last() {
            None if returns == VOID => {
                (BodyForm::Atomic, String::new(), String::new(), Vec::new(), String::new())
            }
            None => {
                return Err(Error::new(format!(
                    "return type mismatch in function declared to return {}\nDETAIL:  Function's \
                     final statement must be SELECT or INSERT/UPDATE/DELETE/MERGE RETURNING.",
                    crate::regs::type_shown(returns)
                )))
            }
            Some((one, before)) => match returned(one) {
                Some(text) => {
                    whole_expression(text)?;
                    let selected = format!("SELECT {text}");
                    (BodyForm::Atomic, one.clone(), selected, before.to_vec(), String::new())
                }
                None => (BodyForm::Atomic, one.clone(), one.clone(), before.to_vec(), String::new()),
            },
        },
        _ => return Err(Error::new("no function body specified")),
    };
    let fields = crate::read::own::result_fields(&outputs, returns).len();
    let body = match fields > 0 {
        _ if unread.is_some() => Ok(Expr::value(Value::Null)),
        _ if returns == VOID => Ok(void_body(&selected)),
        true => outputs_body(&name, &selected, fields, returns, outputs.is_empty(), relations, !unchecked),
        false => body_expression(&name, &selected, returns, relations, !unchecked),
    };
    let body = match body {
        Ok(body) => body,
        Err(e) if unchecked && form == BodyForm::Quoted => {
            unread = Some(e);
            Expr::value(Value::Null)
        }
        Err(e) if form == BodyForm::Quoted => return Err(unparsed(&name, &source, e)),
        Err(e) => return Err(e),
    };
    let unread = unread.map(|e| unread_words(&name, &source, e));
    Ok(Function {
        name,
        args,
        arg_names,
        arg_domains,
        outputs,
        output_domains,
        modes,
        retset,
        defaults,
        body,
        form,
        statement,
        before,
        returns,
        returns_domain,
        volatility,
        strict,
        parallel,
        kind: match (procedure, clauses.window) {
            (true, _) => 'p',
            (_, true) => 'w',
            _ => 'f',
        },
        cost: clauses.cost.unwrap_or(100.0),
        rows: clauses.rows.unwrap_or(if retset { 1000.0 } else { 0.0 }),
        definer: matches!(f.security, Some(sqlparser::ast::FunctionSecurity::Definer)),
        leakproof: clauses.leakproof.unwrap_or(false),
        config: Vec::new(),
        support: 0,
        source,
        elsewhere: None,
        unchecked,
        unread,
        aggregate: None,
    })
}

/// Every parameter's type of a function in the order written, its OUT ones among them, as
/// pg_proc's proallargtypes holds them; a column of RETURNS TABLE none.
fn every_type(g: &Function) -> Vec<ColumnType> {
    let (mut inputs, mut outputs) = (g.args.iter(), g.outputs.iter());
    let mut out = Vec::new();
    for &m in &g.modes {
        match m {
            'o' => out.extend(outputs.next().map(|(_, t)| *t)),
            'b' => {
                outputs.next();
                out.extend(inputs.next().copied());
            }
            't' => {}
            _ => out.extend(inputs.next().copied()),
        }
    }
    out
}

/// What a routine returning void returns: nothing, whatever its last statement gives.
const VOID: ColumnType = ColumnType::Internal(crate::textual::Internal::Void);

/// A body's text read as a statement's is, refused where its words do not parse.
fn body_parsed(text: &str) -> Result<()> {
    let text = crate::read::scanned_unseeded(text, crate::regs::LATEST)?;
    let only = crate::read::spelled::grammar_spelled(&text, crate::regs::LATEST)?;
    let text = only.map(std::borrow::Cow::Owned).unwrap_or(text);
    let bound = crate::grammar::bound(&text);
    crate::read::image::parse_sql(bound.as_deref().unwrap_or(&text)).map(|_| ())
}

/// Why a body `text` does not read, as CREATE refuses it: sqlparser's words as 18.6's syntax error,
/// 18.6's own refusal in its words and code, with the CONTEXT 18.6 gives where its error names no
/// place in the body and the body is `checked`; the snail's own under the function's name.
fn body_refused(name: &str, text: &str, checked: bool, e: Error) -> Error {
    if e.0.starts_with("sql parser error: ") || e.0.starts_with("Unterminated string literal") {
        return Error::coded("42601", unread_words(name, text, e));
    }
    let Some(code) = e.sqlstate() else {
        return Error::new(format!("{name}: its body: {e}"));
    };
    let alone = name.rsplit('.').next().unwrap_or(name);
    match checked && e.0.starts_with("record type has not been registered") {
        true => Error::coded(code, format!("{}\nCONTEXT:  SQL function \"{alone}\"", e.0)),
        false => Error::coded(code, e.0),
    }
}

/// Why a body `text` made unread does not read, in 18.6's words where sqlparser's are its own: a word
/// it did not expect a syntax error at or near it, a string not ended unterminated at or near the
/// rest of the text from its quote.
fn unread_words(name: &str, text: &str, e: Error) -> String {
    let why = e.0.strip_prefix(&format!("{name}: its body: ")).unwrap_or(&e.0);
    let unterminated = why.strip_prefix("Unterminated string literal at Line: ").and_then(|at| {
        let (line, column) = at.split_once(", Column: ")?;
        let (line, column): (usize, usize) = (line.parse().ok()?, column.parse().ok()?);
        let start: usize = text.split_inclusive('\n').take(line.saturating_sub(1)).map(str::len).sum();
        let rest = text.get(start..)?;
        let at = rest.char_indices().nth(column.saturating_sub(1))?.0;
        Some(format!("unterminated quoted string at or near \"{}\"", &rest[at..]))
    });
    if let Some(words) = unterminated {
        return words;
    }
    let found = why
        .strip_prefix("sql parser error: ")
        .and_then(|w| w.split_once("found: "))
        .map(|(_, f)| f.split(" at Line: ").next().unwrap_or(f));
    match found {
        Some("EOF") => "syntax error at end of input".into(),
        Some(t) => format!("syntax error at or near \"{t}\""),
        None => why.to_string(),
    }
}

/// A quoted body read as it is made that does not parse, refused in 18.6's words; any other
/// refusal as it is.
fn unparsed(name: &str, text: &str, e: Error) -> Error {
    let why = unread_words(name, text, e.clone());
    match why.starts_with("syntax error") || why.starts_with("unterminated") {
        true => Error::coded("42601", why),
        false => e,
    }
}

/// A routine made unread refused where it is called, with the CONTEXT 18.6 gives: a body that does
/// not parse read while inlining it where 18.6 inlines it, else as its call starts.
pub(crate) fn unread_refused(f: &Function, why: &str) -> String {
    let parse = why.starts_with("syntax error") || why.starts_with("unterminated");
    let inlined = f.kind == 'f' && !f.definer && !f.retset && f.config.is_empty() && f.outputs.len() < 2;
    let stage = match parse && inlined {
        true => "during inlining",
        false => "during startup",
    };
    let name = f.name.rsplit('.').next().unwrap_or(&f.name);
    placed(&format!("{why}\nCONTEXT:  SQL function \"{name}\" {stage}"), &f.source)
}

/// A refusal of a body `source` placed in it as 18.6's client shows it, where it names a place in
/// it: a LINE of the body with a caret under the place after its first line, and QUERY, the body,
/// before its CONTEXT. As it is where it names none, holds a QUERY already, or the body is in SQL's
/// own words.
pub(crate) fn placed(why: &str, source: &str) -> String {
    if source.trim().is_empty() || why.contains("\nQUERY:  ") || why.contains("\nLINE ") {
        return why.to_string();
    }
    let Some(at) = place(why, source) else {
        return why.to_string();
    };
    let (first, rest) = why.split_once('\n').unwrap_or((why, ""));
    let (said, context) = match rest.find("CONTEXT:  ") {
        Some(i) if i == 0 || rest[..i].ends_with('\n') => rest.split_at(i),
        _ => (rest, ""),
    };
    let said = match said.is_empty() || said.ends_with('\n') {
        true => said.to_string(),
        false => format!("{said}\n"),
    };
    let context = match context.is_empty() {
        true => String::new(),
        false => format!("\n{context}"),
    };
    format!("{first}\n{}{said}QUERY:  {source}{context}", line_at(source, at))
}

/// The LINE of `source` holding character `at` (from 0), cut to 60 characters around it, and a
/// caret under it, as 18.6's client writes them.
fn line_at(source: &str, at: usize) -> String {
    let chars: Vec<char> = source.chars().map(|c| if c == '\t' { ' ' } else { c }).collect();
    let (mut line, mut begin, mut end) = (1, 0, chars.len());
    for (i, &c) in chars.iter().enumerate() {
        if c != '\r' && c != '\n' {
            continue;
        }
        if i >= at {
            end = i;
            break;
        }
        if c == '\r' || i == 0 || chars[i - 1] != '\r' {
            line += 1;
        }
        begin = i + 1;
    }
    let (mut cut_begin, mut cut_end) = (false, false);
    if end - begin > 60 {
        if begin + 60 >= at + 10 {
            end = begin + 60;
            cut_end = true;
        } else {
            if at + 10 < end {
                end = at + 10;
                cut_end = true;
            }
            if end - begin > 60 {
                begin = end - 60;
                cut_begin = true;
            }
        }
    }
    let head = format!("LINE {line}: {}", if cut_begin { "..." } else { "" });
    let text: String = chars[begin..end].iter().collect();
    let tail = if cut_end { "..." } else { "" };
    let under = " ".repeat(head.chars().count() + at - begin);
    format!("{head}{text}{tail}\n{under}^\n")
}

/// The character (from 0) of `source` a refusal names, as 18.6's parser places it: the token a
/// syntax error stands at, the end of the text, the quote an unended string begins at, the name a
/// column, relation, FROM entry or function is not found by, an operator not found, a literal its
/// type does not take, or the subquery of other than one column. None for a refusal that names no
/// place.
fn place(why: &str, source: &str) -> Option<usize> {
    let first = why.lines().next().unwrap_or_default();
    if first == "syntax error at end of input" {
        return Some(source.chars().count());
    }
    let chars = |byte: usize| source[..byte].chars().count();
    if let Some(quoted) = first.strip_prefix("unterminated quoted string at or near \"") {
        let quoted = quoted.strip_suffix('"')?;
        return source.ends_with(quoted).then(|| chars(source.len() - quoted.len()));
    }
    let spans: Vec<(Token, usize)> = crate::read::statement::spans(source)
        .ok()?
        .into_iter()
        .filter(|(t, ..)| !matches!(t, Token::Whitespace(_) | Token::EOF))
        .map(|(t, at, _)| (t, chars(at)))
        .collect();
    let word = |t: &Token, w: &str| match t {
        Token::Word(x) if x.quote_style == Some('"') => x.value == w,
        Token::Word(x) if x.quote_style.is_none() => x.value.to_lowercase() == w,
        _ => false,
    };
    // The first run of names joined by dots that spells `names`.
    let dotted = |names: &[&str]| {
        spans.windows(names.len() * 2 - 1).find_map(|run| {
            let fits = names.iter().enumerate().all(|(i, name)| {
                word(&run[i * 2].0, name) && (i == 0 || run[i * 2 - 1].0 == Token::Period)
            });
            fits.then_some(run[0].1)
        })
    };
    let named = |n: &str| n.split('.').map(str::to_string).collect::<Vec<_>>();
    let between = |a: &str, b: &str| first.strip_prefix(a).and_then(|r| r.strip_suffix(b));
    let names = if let Some(t) = between("syntax error at or near \"", "\"") {
        return syntax_at(source, &spans, t).or_else(|| spans.iter().find(|x| x.0.to_string() == t).map(|x| x.1));
    } else if let Some((n, _)) = first.strip_prefix("column \"").and_then(|r| r.split_once("\" of relation \"")) {
        vec![n.to_string()]
    } else if let Some(n) = between("column \"", "\" does not exist") {
        vec![n.to_string()]
    } else if let Some(n) = between("column ", " does not exist") {
        named(n)
    } else if let Some(n) = between("relation \"", "\" does not exist") {
        named(n)
    } else if let Some(n) = between("missing FROM-clause entry for table \"", "\"") {
        vec![n.to_string()]
    } else if let Some((n, _)) = first.strip_prefix("function ").and_then(|r| r.split_once('(')) {
        named(n)
    } else if let Some((_, v)) = first.strip_prefix("invalid input syntax for type ").and_then(|r| r.split_once(": \"")) {
        let v = v.strip_suffix('"')?;
        return spans.iter().find(|x| x.0 == Token::SingleQuotedString(v.to_string())).map(|x| x.1);
    } else if let Some(r) = first.strip_prefix("operator does not exist: ") {
        let symbol = |w: &&str| w.chars().all(|c| "+-*/<>=~!@#%^&|`?".contains(c));
        let op = r.split_whitespace().find(symbol)?;
        return spans.iter().find(|x| x.0.to_string() == op).map(|x| x.1);
    } else if first == "subquery must return only one column" {
        return spans
            .windows(2)
            .find_map(|w| (w[0].0 == Token::LParen && word(&w[1].0, "select")).then_some(w[0].1));
    } else {
        return None;
    };
    let at = dotted(&names.iter().map(String::as_str).collect::<Vec<_>>())?;
    // A name is placed at its first part, the schema written before it where the words leave it out.
    let mut i = spans.iter().position(|x| x.1 == at)?;
    while i >= 2 && spans[i - 1].0 == Token::Period && matches!(spans[i - 2].0, Token::Word(_)) {
        i -= 2;
    }
    Some(spans[i].1)
}

/// Where sqlparser stops reading `source`, where the token it stops at is `t`.
fn syntax_at(source: &str, spans: &[(Token, usize)], t: &str) -> Option<usize> {
    let e = body_parsed(source).err()?;
    let (_, at) = e.0.rsplit_once(" at Line: ")?;
    let (line, column) = at.split_once(", Column: ")?;
    let (line, column): (usize, usize) = (line.trim().parse().ok()?, column.trim().parse().ok()?);
    let start: usize = source.split_inclusive('\n').take(line - 1).map(|l| l.chars().count()).sum();
    let at = start + column - 1;
    spans.iter().find(|x| x.1 == at && x.0.to_string() == t).map(|x| x.1)
}

/// The body of a routine returning void: its last statement's question where it is one, whose
/// names CREATE reads as it reads a statement before the last; NULL for any other statement, taken
/// as written.
fn void_body(text: &str) -> Expr {
    let parsed = crate::read::scanned_unseeded(text, crate::regs::LATEST).ok().and_then(|t| {
        let bound = crate::grammar::bound(&t);
        crate::read::image::parse_sql(bound.as_deref().unwrap_or(&t)).ok()
    });
    match parsed.as_deref() {
        Some([Statement::Query(q)]) => Expr::Subquery(q.clone()),
        _ => Expr::value(Value::Null),
    }
}

/// A CREATE [OR REPLACE] PROCEDURE's words as the CREATE FUNCTION sqlparser reads, its PROCEDURE a
/// FUNCTION; a RETURNS of other than NULL ON NULL INPUT refused where 18.6's grammar stops at the
/// word after it.
fn procedure_words(tokens: &[Token]) -> Result<Vec<Token>> {
    let mut out = tokens.to_vec();
    let at = out
        .iter()
        .position(|t| Cursor::word_is(Some(t), "PROCEDURE"))
        .expect("a CREATE PROCEDURE");
    out[at] = Token::make_keyword("FUNCTION");
    let solid: Vec<(usize, &Token)> = tokens
        .iter()
        .enumerate()
        .skip(at + 1)
        .filter(|(_, t)| !matches!(t, Token::Whitespace(_)))
        .collect();
    let mut parens = 0i64;
    for (k, (_, t)) in solid.iter().enumerate() {
        match t {
            Token::LParen => parens += 1,
            Token::RParen => parens -= 1,
            _ if parens != 0 => {}
            Token::Word(w) if w.quote_style.is_none() => {
                match w.value.to_ascii_uppercase().as_str() {
                    "AS" | "RETURN" => break,
                    "BEGIN" => break,
                    "RETURNS" => match solid.get(k + 1) {
                        Some((_, n)) if Cursor::word_is(Some(n), "NULL") => {}
                        Some((_, n)) => {
                            return Err(Error::new(format!("syntax error at or near \"{n}\"")))
                        }
                        None => return Err(Error::new("syntax error at end of input")),
                    },
                    _ => {}
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// What a CREATE FUNCTION or PROCEDURE says in the clauses sqlparser 0.63 does not read: COST,
/// ROWS, [NOT] LEAKPROOF, WINDOW and SUPPORT.
#[derive(Clone, Debug, Default)]
pub(crate) struct Clauses {
    cost: Option<f32>,
    rows: Option<f32>,
    leakproof: Option<bool>,
    window: bool,
    support: Option<String>,
    /// Each SET clause in its order: the setting's name, and its value, none for DEFAULT.
    set: Vec<(String, Option<String>)>,
    /// Each SET clause's name, and the places among the statement's tokens of its first and last
    /// word.
    named: Vec<(String, usize, usize)>,
}

/// A CREATE FUNCTION's or PROCEDURE's words with the clauses sqlparser does not read taken out, an
/// EXTERNAL before SECURITY among them, and what they say; a clause of one kind written twice
/// refused as 18.6's compute_function_attributes refuses it (SET alone may be), and TRANSFORM as
/// 18.6 refuses it for LANGUAGE sql.
pub(crate) fn function_clauses(tokens: &[Token]) -> Result<(Vec<Token>, Clauses)> {
    let solid: Vec<usize> =
        (0..tokens.len()).filter(|&i| !matches!(tokens[i], Token::Whitespace(_))).collect();
    let word = |k: usize| match solid.get(k).map(|&i| &tokens[i]) {
        Some(Token::Word(w)) if w.quote_style.is_none() => w.value.to_ascii_uppercase(),
        _ => String::new(),
    };
    let is = |k: usize, t: &Token| solid.get(k).map(|&i| &tokens[i]) == Some(t);
    // The options begin after the parameters' list.
    let Some(open) = solid.iter().position(|&i| tokens[i] == Token::LParen) else {
        return Ok((tokens.to_vec(), Clauses::default()));
    };
    let mut depth = 0i64;
    let mut k = open;
    while k < solid.len() {
        match tokens[solid[k]] {
            Token::LParen => depth += 1,
            Token::RParen => depth -= 1,
            _ => {}
        }
        k += 1;
        if depth == 0 {
            break;
        }
    }
    let number = |k: usize| -> Result<(f32, usize)> {
        let (sign, at) = match is(k, &Token::Minus) {
            true => (-1.0, k + 1),
            false => (1.0, k),
        };
        match solid.get(at).map(|&i| &tokens[i]) {
            Some(Token::Number(n, _)) => n
                .parse::<f32>()
                .map(|x| (sign * x, at + 1))
                .map_err(|_| Error::new(format!("syntax error at or near \"{n}\""))),
            Some(t) => Err(Error::new(format!("syntax error at or near \"{t}\""))),
            None => Err(Error::new("syntax error at end of input")),
        }
    };
    let (mut clauses, mut seen, mut dropped) = (Clauses::default(), Vec::<&str>::new(), Vec::new());
    let mut once = |kind: &'static str| -> Result<()> {
        if seen.contains(&kind) {
            return Err(Error::new("conflicting or redundant options"));
        }
        seen.push(kind);
        Ok(())
    };
    let mut depth = 0i64;
    while k < solid.len() {
        match tokens[solid[k]] {
            Token::LParen => depth += 1,
            Token::RParen => depth -= 1,
            _ => {}
        }
        if depth != 0 {
            k += 1;
            continue;
        }
        let mut next = k + 1;
        match word(k).as_str() {
            // A body in SQL's own words is the statement's last part.
            "RETURN" => break,
            "BEGIN" if word(k + 1) == "ATOMIC" => break,
            "AS" => {
                once("as")?;
                next = k + 2;
                while is(next, &Token::Comma) {
                    next += 2;
                }
            }
            "LANGUAGE" => {
                once("language")?;
                next = k + 2;
            }
            "IMMUTABLE" | "STABLE" | "VOLATILE" => once("volatility")?,
            "STRICT" => once("strict")?,
            "CALLED" => {
                once("strict")?;
                next = k + 4;
            }
            "RETURNS" if word(k + 1) == "NULL" => {
                once("strict")?;
                next = k + 5;
            }
            "PARALLEL" => {
                once("parallel")?;
                next = k + 2;
            }
            "EXTERNAL" if word(k + 1) == "SECURITY" => {
                once("security")?;
                dropped.push(solid[k]);
                next = k + 3;
            }
            "SECURITY" => {
                once("security")?;
                next = k + 2;
            }
            "LEAKPROOF" => {
                once("leakproof")?;
                clauses.leakproof = Some(true);
                dropped.push(solid[k]);
            }
            "NOT" if word(k + 1) == "LEAKPROOF" => {
                once("leakproof")?;
                clauses.leakproof = Some(false);
                dropped.extend([solid[k], solid[k + 1]]);
                next = k + 2;
            }
            "WINDOW" => {
                once("window")?;
                clauses.window = true;
                dropped.push(solid[k]);
            }
            w @ ("COST" | "ROWS") => {
                once(if w == "COST" { "cost" } else { "rows" })?;
                let (x, after) = number(k + 1)?;
                match w {
                    "COST" => clauses.cost = Some(x),
                    _ => clauses.rows = Some(x),
                }
                dropped.extend(solid[k..after].iter().copied());
                next = after;
            }
            "SUPPORT" => {
                once("support")?;
                next = k + 2;
                while is(next, &Token::Period) {
                    next += 2;
                }
                let end = solid.get(next - 1).copied().unwrap_or(tokens.len() - 1);
                clauses.support = Some(written(&tokens[solid[k + 1].min(end)..=end]));
                dropped.extend(solid[k..next.min(solid.len())].iter().copied());
            }
            "TRANSFORM" => {
                let ty = solid.get(k + 3).map(|&i| tokens[i].to_string().to_lowercase());
                return Err(Error::coded(
                    "42704",
                    format!(
                        "transform for type {} language \"sql\" does not exist",
                        ty.unwrap_or_default()
                    ),
                ));
            }
            // SET name { = | TO } { value [, …] | DEFAULT }.
            "SET" => {
                let (name, last, value, after) = set_clause(tokens, &solid, k)?;
                clauses.named.push((name.clone(), solid[k + 1], solid[last]));
                clauses.set.push((name, value));
                dropped.extend(solid[k..after.min(solid.len())].iter().copied());
                next = after;
            }
            _ => {}
        }
        k = next;
    }
    let kept = tokens
        .iter()
        .enumerate()
        .filter(|(i, _)| !dropped.contains(i))
        .map(|(_, t)| t.clone())
        .collect();
    Ok((kept, clauses))
}

/// A setting's name at `k` among `solid`, the places of `tokens` that are not white space: each
/// word folded to lower case, a quoted one as written, a custom name's two words or more a period
/// between each. The name, and the place of its last word.
fn setting_named(tokens: &[Token], solid: &[usize], k: usize) -> (String, usize) {
    let part = |i: usize| match &tokens[i] {
        Token::Word(w) if w.quote_style.is_none() => w.value.to_lowercase(),
        Token::Word(w) => w.value.clone(),
        t => t.to_string(),
    };
    let is = |k: usize, t: &Token| solid.get(k).map(|&i| &tokens[i]) == Some(t);
    let mut name = solid.get(k).map(|&i| part(i)).unwrap_or_default();
    let mut n = k;
    while is(n + 1, &Token::Period)
        && solid.get(n + 2).is_some_and(|&i| matches!(tokens[i], Token::Word(_)))
    {
        name.push('.');
        name.push_str(&part(solid[n + 2]));
        n += 2;
    }
    (name, n)
}

/// A routine's SET clause at `k` among `solid`, the places of `tokens` that are not white space:
/// SET name { = | TO } { value [, …] | DEFAULT }, each of its values one word, which sqlparser
/// prints otherwise; FROM CURRENT refused by name. The setting's name, the place of its last word,
/// its value, none for DEFAULT, and the place after the clause.
fn set_clause(
    tokens: &[Token],
    solid: &[usize],
    k: usize,
) -> Result<(String, usize, Option<String>, usize)> {
    let word = |k: usize| match solid.get(k).map(|&i| &tokens[i]) {
        Some(Token::Word(w)) if w.quote_style.is_none() => w.value.to_ascii_uppercase(),
        _ => String::new(),
    };
    let is = |k: usize, t: &Token| solid.get(k).map(|&i| &tokens[i]) == Some(t);
    let (name, n) = setting_named(tokens, solid, k + 1);
    if word(n + 1) == "FROM" {
        return Err(Error::new(format!(
            "SET {name} FROM CURRENT is not read: the file keeps no session's settings, and its \
             DDL is read again at each open"
        )));
    }
    // Each value as 18.6 keeps it: a word folded to lower case, a quoted one as written; a value
    // of a list of names quoted where it needs it. DEFAULT stands alone.
    let quotes = crate::read::settings::quotes_a_list(&name);
    let named = |v: &str| match quotes {
        true => crate::read::calls::quote_ident(v),
        false => v.to_string(),
    };
    let mut values = Vec::new();
    let mut next = n + 2;
    loop {
        let alone = |w: &sqlparser::tokenizer::Word| {
            w.quote_style.is_none() && w.value.eq_ignore_ascii_case("DEFAULT")
        };
        values.push(match solid.get(next).map(|&i| &tokens[i]) {
            Some(Token::Word(w)) if alone(w) && !values.is_empty() => {
                return Err(Error::coded("42601", "syntax error at or near \"DEFAULT\""));
            }
            Some(Token::Word(w)) if alone(w) && is(next + 1, &Token::Comma) => {
                return Err(Error::coded("42601", "syntax error at or near \",\""));
            }
            Some(Token::SingleQuotedString(s)) => named(s),
            Some(Token::Word(w)) if w.quote_style.is_none() => named(&w.value.to_lowercase()),
            Some(Token::Word(w)) => named(&w.value),
            Some(t) => t.to_string(),
            None => return Err(Error::new("syntax error at end of input")),
        });
        next += 1;
        if is(next, &Token::Period) {
            return Err(Error::coded("42601", "syntax error at or near \".\""));
        }
        if !is(next, &Token::Comma) {
            break;
        }
        next += 1;
    }
    // A setting takes one value unless 18.6 takes a list for it.
    if values.len() > 1 && !crate::read::settings::takes_a_list(&name) {
        return Err(Error::coded("22023", format!("SET {name} takes only one argument")));
    }
    let default = values.len() == 1 && word(n + 2) == "DEFAULT";
    Ok((name, n, (!default).then(|| values.join(", ")), next))
}

/// The expression of a RETURN statement, as written after its first word; none for another.
pub(crate) fn returned(statement: &str) -> Option<&str> {
    let t = statement.trim_start();
    let head = t.get(..6)?;
    let rest = &t[6..];
    (head.eq_ignore_ascii_case("return") && rest.starts_with(|c: char| c.is_whitespace() || c == '('))
        .then(|| rest.trim())
}

/// Reads a DDL a statement at a time. `strict` stops at the first statement refused, as a file's
/// own DDL is read.
pub(crate) fn read_ddl(ddl: &str, strict: bool) -> Result<Reading> {
    read_ddl_kept(ddl, strict, 0)
}

/// Reads a DDL as `read_ddl` does, its first `kept` statements as the file's own: a library
/// collation they name taken by a build without the feature `collations`.
pub(crate) fn read_ddl_kept(ddl: &str, strict: bool, kept: usize) -> Result<Reading> {
    read_ddl_at(ddl, strict, kept, crate::regs::LATEST)
}

/// Reads a DDL as `read_ddl_kept` does, each type's default operator classes `release`'s.
pub(crate) fn read_ddl_at(ddl: &str, strict: bool, kept: usize, release: u8) -> Result<Reading> {
    read_ddl_given(ddl, strict, kept, release, &[])
}

/// Reads a file's DDL as `read_ddl_at` does, strictly, each statement `record` names taking its
/// OIDs from the first it gives: refused where the record does not fit the text.
pub(crate) fn read_ddl_recorded(
    ddl: &str,
    kept: usize,
    record: &crate::oids::Record,
) -> Result<Reading> {
    read_ddl_given(ddl, true, kept, crate::regs::LATEST, record)
}

fn read_ddl_given(
    ddl: &str,
    strict: bool,
    kept: usize,
    release: u8,
    record: &crate::oids::Record,
) -> Result<Reading> {
    let unchecked = !BODIES_CHECKED.with(std::cell::Cell::get);
    let mut draft = Draft {
        release,
        record: record.to_vec(),
        ..Draft::default()
    };
    let mut statements: Vec<StatementRead> = Vec::new();
    let all = statements_of(ddl)?;
    // The statements taken so far, by their place.
    let mut taken: Vec<usize> = Vec::new();
    for (at, tokens) in all.iter().enumerate() {
        draft.kept = at < kept;
        // The file's own statements read under the lines setting check_function_bodies among them;
        // the new ones under the session's, then their own.
        if at == kept {
            draft.unchecked = unchecked;
        }
        let (kind, object) = head(tokens);
        // A round across several snails is the last statement's alone, the one a session declares:
        // those before it are read again as their snail made them.
        let _alone = (at + 1 < all.len()).then(|| Round(ROUND.with(|r| r.replace(None))));
        // Each statement is applied in place. Read strictly, the DDL stops at its first refusal;
        // otherwise a statement refused leaves the draft as the statements taken before it make it.
        let before = draft.lens();
        let applied = draft
            .apply(tokens)
            .and_then(|n| draft.no_schema_implied(before).map(|()| n))
            .and_then(|n| draft.one_schema(before, &kind, &object).map(|()| n));
        match &applied {
            Ok(_) => {
                draft.at = taken.len();
                draft.settle(before, &kind, &object, tokens);
                draft.keep_named_schema();
                taken.push(at)
            }
            Err(_) if !strict => {
                let mut again = Draft {
                    release,
                    ..Draft::default()
                };
                let _alone = Round(ROUND.with(|r| r.replace(None)));
                for (place, &i) in taken.iter().enumerate() {
                    again.at = place;
                    again.kept = i < kept;
                    if i >= kept && (place == 0 || taken[place - 1] < kept) {
                        again.unchecked = unchecked;
                    }
                    let (k, o) = head(&all[i]);
                    let before = again.lens();
                    again
                        .apply(&all[i])
                        .and_then(|_| again.one_schema(before, &k, &o))
                        .map_err(|e| {
                            Error::new(format!(
                                "{}: taken once and refused read again: {}",
                                written(&all[i]),
                                e.0
                            ))
                        })?;
                    again.settle(before, &k, &o, &all[i]);
                    again.keep_named_schema();
                }
                draft = again;
            }
            Err(_) => draft.renamed.clear(),
        }
        let read = match applied {
            Ok(notices) => StatementRead {
                text: written(&tokens),
                kind,
                object,
                refused: None,
                notices,
            },
            Err(e) => {
                // A statement on a table refused before it is refused for that.
                let said = e.notices().to_vec();
                let on = if kind.contains("INDEX") {
                    index_on(&written(&tokens))
                } else if kind == "ALTER TABLE" {
                    Some(object.clone())
                } else {
                    None
                };
                let why = match on {
                    Some(t)
                        if draft.table(&t).is_none()
                            && statements
                                .iter()
                                .any(|s| s.refused.is_some() && s.object == t) =>
                    {
                        format!("{object} is on {t}, which is refused")
                    }
                    _ => e.0,
                };
                StatementRead {
                    text: written(&tokens),
                    kind,
                    object,
                    refused: Some(why),
                    notices: said,
                }
            }
        };
        let stop = strict && read.refused.is_some();
        statements.push(read);
        if stop {
            break;
        }
    }
    // A record that does not fit the text: the file's root and its catalog disagree.
    let whole = statements.iter().all(|s| s.refused.is_none());
    let past = draft
        .record
        .last()
        .filter(|r| whole && r.0 as usize >= taken.len())
        .map(|r| format!("it names a statement at {}, past the text's {}", r.0, taken.len()));
    if let Some(why) = draft.oids.misfit().map(str::to_string).or(past) {
        return Err(Error::new(format!(
            "the file's record of its OIDs does not fit its catalog: {why}"
        )));
    }
    // Each type the DDL declares is held whether a column names it or not, so a cast can name it.
    for t in &draft.types {
        let _ = draft.declared_type(t, &t.name);
    }
    let mut finished = draft.finish();
    // A table whose foreign key references a table refused is refused for it, in turn.
    loop {
        let refused: Vec<String> = finished
            .iter()
            .filter_map(|r| r.as_ref().err().map(|(n, _)| n.clone()))
            .collect();
        let mut more = false;
        for r in &mut finished {
            if let Ok(t) = r {
                if let Some(k) = t.foreign_keys.iter().find(|k| refused.contains(&k.parent)) {
                    let e = Error::new(format!(
                        "{}: its foreign key {} references {}, which is refused",
                        t.name, k.name, k.parent
                    ));
                    *r = Err((t.name.clone(), e));
                    more = true;
                }
            }
        }
        if !more {
            break;
        }
    }
    let mut tables = Vec::new();
    // A table refused once every statement is read was given OIDs as it was read: the OIDs are
    // then those the DDL kept hands out, read again whole.
    let refused_late = finished.iter().any(|r| r.is_err());
    for r in finished {
        match r {
            Ok(t) => tables.push(t),
            Err((name, e)) => {
                // The table and every statement that names it are refused.
                for s in &mut statements {
                    if s.refused.is_none()
                        && (s.object == name
                            || (s.kind.contains("INDEX")
                                && index_on(&s.text) == Some(name.clone())))
                    {
                        s.refused = Some(if s.object == name {
                            e.0.clone()
                        } else {
                            format!("{} is on {name}, which is refused", s.object)
                        });
                    }
                }
            }
        }
    }
    let names: Vec<String> = tables.iter().map(|t: &Table| t.name.clone()).collect();
    tables.retain(|t| t.elements_of.as_ref().is_none_or(|of| names.contains(of)));
    let taken: Vec<String> = statements
        .iter()
        .filter(|s| s.refused.is_none())
        .map(|s| format!("{};", s.text))
        .collect();
    let ddl = if taken.is_empty() {
        String::new()
    } else {
        format!("{}\n", taken.join("\n"))
    };
    let oids = if refused_late && !strict {
        read_ddl_at(&ddl, true, kept, release)?.catalog.oids
    } else {
        std::sync::Arc::new(draft.oids)
    };
    let materialized = draft
        .materialized
        .into_iter()
        .filter(|m| tables.iter().any(|t| t.name == m.view.name))
        .collect();
    let unlogged = draft
        .unlogged
        .into_iter()
        .filter(|k| tables.iter().any(|t| t.name == *k))
        .collect();
    Ok(Reading {
        catalog: Catalog {
            ddl,
            tables,
            functions: draft.functions,
            types: draft.types,
            domains: draft.domains,
            sequences: draft.sequences,
            collations: draft.collations,
            views: draft.views,
            materialized,
            release: crate::regs::LATEST,
            monetary: crate::monetary::Monetary::C,
            text_search: crate::tsearch::TextSearch::Simple,
            collation: String::new(),
            oids,
            unlogged,
            beside: Vec::new(),
            missing: Vec::new(),
            hierarchy: draft.hierarchy,
            triggers: draft.triggers,
            rules: draft.rules,
            policies: draft.policies,
            statistics: draft.statistics,
            wrappers: draft.wrappers,
            servers: draft.servers,
            mappings: draft.mappings,
            publications: draft.publications,
            ts_configs: draft.ts_configs,
            operators: draft.operators,
        },
        statements,
    })
}

/// The search path the lines of a DDL before its `at`th statement leave, as written; none for the
/// default.
pub(crate) fn path_before(ddl: &str, at: usize) -> Result<Option<String>> {
    let mut path = None;
    for tokens in statements_of(ddl)?.iter().take(at) {
        if let Some(Ok(Some(p))) = crate::read::path_set(tokens, crate::regs::LATEST) {
            path = p;
        }
    }
    Ok(path.filter(|p| p != crate::path::DEFAULT))
}

/// The number of statements a DDL holds.
pub(crate) fn statements_in(ddl: &str) -> Result<usize> {
    Ok(statements_of(ddl)?.len())
}

fn statements_of(ddl: &str) -> Result<Vec<Vec<Token>>> {
    statements(ddl)
}

/// A TRUNCATE as written: the relations it names, in turn, and whether it says RESTART IDENTITY
/// and CASCADE.
#[derive(Clone, Debug)]
pub(crate) struct Truncated {
    pub(crate) names: Vec<String>,
    pub(crate) restart: bool,
    pub(crate) cascade: bool,
}

/// TRUNCATE [TABLE] { [ONLY] name [*] | ONLY ( name ) } [, …] [RESTART IDENTITY | CONTINUE
/// IDENTITY] [CASCADE | RESTRICT], read as PostgreSQL's grammar reads it, refused at the token
/// where it stops; none where the statement is another.
pub(crate) fn truncate(tokens: &[Token]) -> Option<Result<Truncated>> {
    let mut c = Cursor::new(tokens);
    if !c.kw("TRUNCATE") {
        return None;
    }
    let stop = |c: &Cursor| match c.peek() {
        Some(t) => Error::new(format!("syntax error at or near \"{t}\"")),
        None => Error::new("syntax error at end of input"),
    };
    let read = |c: &mut Cursor| -> Result<Truncated> {
        c.kw("TABLE");
        let mut names = Vec::new();
        loop {
            let name = match c.kw("ONLY") {
                true if c.token(Token::LParen) => {
                    let n = c.name().map_err(|_| stop(c))?;
                    if !c.token(Token::RParen) {
                        return Err(stop(c));
                    }
                    n
                }
                true => c.name().map_err(|_| stop(c))?,
                false => {
                    let n = c.name().map_err(|_| stop(c))?;
                    c.token(Token::Mul);
                    n
                }
            };
            names.push(name);
            if !c.token(Token::Comma) {
                break;
            }
        }
        let restart = c.kws(&["RESTART", "IDENTITY"]);
        if !restart {
            c.kws(&["CONTINUE", "IDENTITY"]);
        }
        let cascade = c.kw("CASCADE");
        if !cascade {
            c.kw("RESTRICT");
        }
        c.token(Token::SemiColon);
        if !c.done() {
            return Err(stop(c));
        }
        Ok(Truncated {
            names,
            restart,
            cascade,
        })
    };
    Some(read(&mut c))
}

/// What VACUUM, ANALYZE, REINDEX or CLUSTER names, as written.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Maintained {
    /// VACUUM: each table with the columns its ANALYZE names, none for every table, and whether
    /// FULL, which writes each table afresh.
    Vacuum {
        tables: Vec<(String, Vec<String>)>,
        full: bool,
    },
    Analyze {
        tables: Vec<(String, Vec<String>)>,
    },
    /// REINDEX: what it names (INDEX, TABLE, SCHEMA, DATABASE or SYSTEM), the name, whether
    /// CONCURRENTLY, and the tablespace its option names.
    Reindex {
        of: &'static str,
        name: Option<String>,
        concurrently: bool,
        tablespace: Option<String>,
    },
    /// CLUSTER: its table, none for every table clustered, and the index USING names.
    Cluster {
        table: Option<String>,
        index: Option<String>,
    },
}

impl Maintained {
    /// Its command tag.
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Maintained::Vacuum { .. } => "VACUUM",
            Maintained::Analyze { .. } => "ANALYZE",
            Maintained::Reindex { .. } => "REINDEX",
            Maintained::Cluster { .. } => "CLUSTER",
        }
    }
}

/// VACUUM, ANALYZE (or ANALYSE), REINDEX and CLUSTER as PostgreSQL's grammar reads them, each
/// option list's names checked as its command checks them, refused at the token where the grammar
/// stops; VERBOSE refused by name, since what it prints is a server's counts of its pages, row
/// versions, transaction IDs and WAL. None where the statement is another.
pub(crate) fn maintenance(tokens: &[Token]) -> Option<Result<Maintained>> {
    let mut c = Cursor::new(tokens);
    let command = ["VACUUM", "ANALYZE", "ANALYSE", "REINDEX", "CLUSTER"]
        .into_iter()
        .find(|w| c.is(w))?;
    c.i += 1;
    let command = if command == "ANALYSE" { "ANALYZE" } else { command };
    Some(maintained(&mut c, command))
}

fn maintained(c: &mut Cursor, command: &'static str) -> Result<Maintained> {
    let stop = |c: &Cursor| match c.peek() {
        Some(t) => Error::new(format!("syntax error at or near \"{t}\"")),
        None => Error::new("syntax error at end of input"),
    };
    let verbose = || {
        Error::new(format!(
            "{command} VERBOSE is refused: what it prints is a server's counts of its pages, row \
             versions, transaction IDs and WAL, which a snail has none of"
        ))
    };
    let truth = |v: &Option<String>| v.as_deref().is_none_or(|v| crate::read::truth(v) != Some(false));
    // Its options in parentheses, each a name and its value where it gives one.
    let mut options: Vec<(String, Option<String>)> = Vec::new();
    if c.peek() == Some(&Token::LParen) {
        for item in c.items()? {
            let mut i = Cursor { t: item, i: 0 };
            let name = i.ident().map_err(|_| stop(&i))?;
            let value = (!i.done()).then(|| i.rest().replace(' ', ""));
            let known: &[&str] = match command {
                "VACUUM" => &[
                    "full", "freeze", "verbose", "analyze", "disable_page_skipping",
                    "skip_locked", "index_cleanup", "process_main", "process_toast", "truncate",
                    "parallel", "skip_database_stats", "only_database_stats", "buffer_usage_limit",
                ],
                "ANALYZE" => &["verbose", "skip_locked", "buffer_usage_limit"],
                "REINDEX" => &["concurrently", "tablespace", "verbose"],
                _ => &["verbose"],
            };
            if !known.contains(&name.as_str()) {
                return Err(Error::coded(
                    "42601",
                    format!("unrecognized {command} option \"{name}\""),
                ));
            }
            options.push((name, value));
        }
    }
    let option = |n: &str| options.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone());
    if option("verbose").is_some_and(|v| truth(&v)) {
        return Err(verbose());
    }
    // The tables and the columns each names, separated by commas, to the end.
    let tables = |c: &mut Cursor| -> Result<Vec<(String, Vec<String>)>> {
        let mut out = Vec::new();
        while !c.done() && c.peek() != Some(&Token::SemiColon) {
            let name = c.name().map_err(|_| stop(c))?;
            let mut columns = Vec::new();
            if c.peek() == Some(&Token::LParen) {
                for item in c.items()? {
                    let mut i = Cursor { t: item, i: 0 };
                    columns.push(i.ident().map_err(|_| stop(&i))?);
                    end(&i, command)?;
                }
            }
            out.push((name, columns));
            if !c.token(Token::Comma) {
                break;
            }
        }
        c.token(Token::SemiColon);
        if !c.done() {
            return Err(stop(c));
        }
        Ok(out)
    };
    match command {
        "VACUUM" | "ANALYZE" => {
            let mut analyze = command == "ANALYZE" || option("analyze").is_some_and(|v| truth(&v));
            let mut full = option("full").is_some_and(|v| truth(&v));
            if options.is_empty() {
                let words: &[&str] = match command {
                    "VACUUM" => &["FULL", "FREEZE", "VERBOSE", "ANALYZE", "ANALYSE"],
                    _ => &["VERBOSE"],
                };
                for w in words {
                    if c.kw(w) {
                        match *w {
                            "VERBOSE" => return Err(verbose()),
                            "ANALYZE" | "ANALYSE" => analyze = true,
                            "FULL" => full = true,
                            _ => {}
                        }
                    }
                }
            }
            let tables = tables(c)?;
            if !analyze && tables.iter().any(|(_, columns)| !columns.is_empty()) {
                return Err(Error::coded(
                    "0A000",
                    "ANALYZE option must be specified when a column list is provided",
                ));
            }
            Ok(match command {
                "VACUUM" => Maintained::Vacuum { tables, full },
                _ => Maintained::Analyze { tables },
            })
        }
        "REINDEX" => {
            let of = ["INDEX", "TABLE", "SCHEMA", "DATABASE", "SYSTEM"]
                .into_iter()
                .find(|w| c.kw(w))
                .ok_or_else(|| stop(c))?;
            let concurrently = c.kw("CONCURRENTLY") || option("concurrently").is_some_and(|v| truth(&v));
            let name = match c.done() || c.peek() == Some(&Token::SemiColon) {
                true if matches!(of, "DATABASE" | "SYSTEM") => None,
                true => return Err(stop(c)),
                false => Some(c.name().map_err(|_| stop(c))?),
            };
            c.token(Token::SemiColon);
            if !c.done() {
                return Err(stop(c));
            }
            Ok(Maintained::Reindex {
                of,
                name,
                concurrently,
                tablespace: option("tablespace").flatten(),
            })
        }
        _ => {
            if options.is_empty() && c.kw("VERBOSE") {
                return Err(verbose());
            }
            let table = match c.done() || c.peek() == Some(&Token::SemiColon) {
                true => None,
                false => Some(c.name().map_err(|_| stop(c))?),
            };
            let index = match table.is_some() && c.kw("USING") {
                true => Some(c.ident().map_err(|_| stop(c))?),
                false => None,
            };
            c.token(Token::SemiColon);
            if !c.done() {
                return Err(stop(c));
            }
            Ok(Maintained::Cluster { table, index })
        }
    }
}

/// The relation an ALTER SEQUENCE, ALTER TABLE or ALTER INDEX renames, as written, and its new
/// name: none for any other statement.
pub(crate) fn renamed_relation(sql: &str) -> Option<(String, String)> {
    let tokens = crate::read::image::read_plain(sql).ok()?;
    let mut c = Cursor::new(&tokens);
    if !c.kw("ALTER") || !(c.kw("SEQUENCE") || c.kw("TABLE") || c.kw("INDEX")) {
        return None;
    }
    c.kws(&["IF", "EXISTS"]);
    c.kw("ONLY");
    let name = c.name().ok()?;
    if !c.kws(&["RENAME", "TO"]) {
        return None;
    }
    let to = renamed_to(&mut c, "").ok()?;
    Some((name, to))
}

/// An identity's ALTER COLUMN forms, the cursor past its column: SET GENERATED, RESTART and SET of
/// a sequence's option, any number in turn. The kind SET GENERATED gives, where it does, and the
/// options; none where the form is another.
fn identity_altered(
    c: &mut Cursor,
    what: &str,
) -> Option<Result<(Option<bool>, Vec<SequenceOption>)>> {
    let words = ["AS", "INCREMENT", "MINVALUE", "MAXVALUE", "NO", "START", "CACHE", "CYCLE", "OWNED", "SEQUENCE", "GENERATED"];
    let set = c.is("SET") && c.peek_at(1).is_some_and(|t| words.iter().any(|w| Cursor::word_is(Some(t), w)));
    if !c.is("RESTART") && !set {
        return None;
    }
    let mut read = || -> Result<(Option<bool>, Vec<SequenceOption>)> {
        let mut generated: Option<bool> = None;
        let mut options = Vec::new();
        while !c.done() {
            if c.kws(&["SET", "GENERATED"]) {
                let always = if c.kw("ALWAYS") {
                    true
                } else if c.kws(&["BY", "DEFAULT"]) {
                    false
                } else {
                    return Err(c.wanted("ALWAYS or BY DEFAULT"));
                };
                if generated.replace(always).is_some() {
                    return Err(Error::coded("42601", "conflicting or redundant options"));
                }
                continue;
            }
            if !c.is("RESTART") && !c.kw("SET") {
                return Err(c.wanted("SET or RESTART"));
            }
            let from = c.i;
            c.i += 1;
            while !c.done() && !c.is("SET") && !c.is("RESTART") {
                c.i += 1;
            }
            let words = c.t[from..c.i].to_vec();
            options.extend(sequence_options(&mut Cursor::new(&words), what, false)?);
        }
        Ok((generated, options))
    };
    Some(read())
}

/// The sequence an ALTER SEQUENCE, or an ALTER TABLE's ALTER COLUMN of an identity, gives options,
/// by its key in `catalog`, and the options; none where the statement gives none.
fn options_given(sql: &str, catalog: &crate::catalog::Catalog) -> Option<(String, Vec<SequenceOption>)> {
    let tokens = crate::read::image::read_plain(sql).ok()?;
    let mut c = Cursor::new(&tokens);
    if c.kws(&["ALTER", "SEQUENCE"]) {
        let Form::AlterSequence { name, options, .. } = alter_sequence(&mut c).ok()? else {
            return None;
        };
        return Some((catalog.relation_key(&name)?, options));
    }
    if !c.kws(&["ALTER", "TABLE"]) {
        return None;
    }
    c.kws(&["IF", "EXISTS"]);
    c.kw("ONLY");
    let table = c.name().ok()?;
    c.token(Token::Mul);
    if !c.kw("ALTER") {
        return None;
    }
    c.kw("COLUMN");
    let column = c.ident().ok()?;
    let (_, options) = identity_altered(&mut c, "").and_then(Result::ok)?;
    let t = catalog.table(&catalog.relation_key(&table)?)?;
    let identity = t.columns.iter().find(|x| x.name == column)?.identity.as_ref()?;
    Some((identity.sequence.clone(), options))
}

/// The sequence an ALTER SEQUENCE, or an identity's ALTER COLUMN, restarts, by its key in
/// `catalog`; none where the statement restarts none.
pub(crate) fn restarted(sql: &str, catalog: &crate::catalog::Catalog) -> Option<String> {
    let (key, options) = options_given(sql, catalog)?;
    options
        .iter()
        .any(|o| matches!(o, SequenceOption::Restart(_)))
        .then_some(key)
}

/// The sequence an ALTER SEQUENCE, or an identity's ALTER COLUMN, gives any option, by its key in
/// `catalog`, and whether one of them writes the sequence afresh as PostgreSQL's AlterSequence does
/// (every option but OWNED BY): none where the statement gives none.
pub(crate) fn altered(sql: &str, catalog: &crate::catalog::Catalog) -> Option<(String, bool)> {
    let (key, options) = options_given(sql, catalog)?;
    let afresh = options
        .iter()
        .any(|o| !matches!(o, SequenceOption::OwnedBy(_) | SequenceOption::SequenceName(_)));
    (!options.is_empty()).then_some((key, afresh))
}

/// The sequence an ALTER SEQUENCE, or an identity's ALTER COLUMN, gives an option that sets its
/// `log_cnt` to 0 as PostgreSQL's init_params does, by its key in `catalog`, and whether that option
/// is AS alone, which does so only where the sequence's MAXVALUE or MINVALUE was its type's own:
/// INCREMENT, MINVALUE, MAXVALUE, CACHE, CYCLE and RESTART do so wherever it stood. None where the
/// statement gives none.
pub(crate) fn relogged(sql: &str, catalog: &crate::catalog::Catalog) -> Option<(String, bool)> {
    let (key, options) = options_given(sql, catalog)?;
    use SequenceOption as O;
    let always = options.iter().any(|o| {
        matches!(
            o,
            O::Increment(_)
                | O::MinValue(_)
                | O::MaxValue(_)
                | O::Cache(_)
                | O::Cycle(_)
                | O::Restart(_)
        )
    });
    let by_as = options.iter().any(|o| matches!(o, O::As(_)));
    (always || by_as).then_some((key, !always))
}

/// SET CONSTRAINTS { ALL | name [, …] } { DEFERRED | IMMEDIATE }: the names, none for ALL, and
/// whether deferred; none where the statement is another.
pub(crate) fn set_constraints(tokens: &[Token]) -> Option<Result<(Option<Vec<String>>, bool)>> {
    let mut c = Cursor::new(tokens);
    if !c.kws(&["SET", "CONSTRAINTS"]) {
        return None;
    }
    let read = (|| {
        let names = if c.kw("ALL") {
            None
        } else {
            let mut out = vec![c.name()?];
            while c.token(Token::Comma) {
                out.push(c.name()?);
            }
            Some(out)
        };
        let deferred = if c.kw("DEFERRED") {
            true
        } else if c.kw("IMMEDIATE") {
            false
        } else {
            return Err(c.wanted("DEFERRED or IMMEDIATE"));
        };
        end(&c, "SET CONSTRAINTS")?;
        Ok((names, deferred))
    })();
    Some(read)
}

/// What a declaration locks, as it names it: a relation by its name, a schema itself, or a type by
/// the words that name it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Locked {
    Relation(String),
    Namespace(String),
    Type(String),
}

/// The relations a declaration locks while it runs, in the modes PostgreSQL 18.6 takes: a DROP's,
/// ACCESS EXCLUSIVE, a DROP TYPE's or DROP DOMAIN's on each type it names; ALTER TABLE's, the
/// strongest its actions take (`AlterTableGetLockLevel`), and SHARE ROW EXCLUSIVE on a table a
/// foreign key references;
/// CREATE INDEX's table, SHARE, or SHARE UPDATE EXCLUSIVE CONCURRENTLY; ALTER SEQUENCE's, SHARE ROW
/// EXCLUSIVE; COMMENT ON a relation or its column or constraint, SHARE UPDATE EXCLUSIVE; and a view
/// CREATE OR REPLACE VIEW replaces, ACCESS EXCLUSIVE. Any other declaration locks no relation.
pub(crate) fn locked(sql: &str) -> Vec<(Locked, crate::read::tablelock::Mode)> {
    use crate::read::tablelock::Mode;
    let Ok(tokens) = crate::read::image::read_plain(sql) else {
        return Vec::new();
    };
    let mut c = Cursor::new(&tokens);
    let mut out = Vec::new();
    // Every table a REFERENCES names from here on.
    let referenced = |c: &Cursor, out: &mut Vec<(Locked, Mode)>| {
        for k in c.i..c.t.len() {
            if Cursor::word_is(c.t.get(k), "REFERENCES") {
                let mut r = Cursor {
                    t: c.t[k + 1..].to_vec(),
                    i: 0,
                };
                if let Ok(name) = r.name() {
                    out.push((Locked::Relation(name), Mode::ShareRowExclusive));
                }
            }
        }
    };
    let names = |c: &mut Cursor| -> Vec<String> {
        let mut names = Vec::new();
        while let Ok(n) = c.name() {
            names.push(n);
            if !c.token(Token::Comma) {
                break;
            }
        }
        names
    };
    if c.kw("DROP") {
        for (word, domain) in [("TYPE", false), ("DOMAIN", true)] {
            if c.kw(word) {
                if let Ok(Form::DropTypes { names, .. }) = drop_types(&mut c, domain) {
                    for n in names {
                        out.push((Locked::Type(n.words), Mode::AccessExclusive));
                    }
                }
                return out;
            }
        }
        let relation = c.kw("TABLE")
            || c.kw("VIEW")
            || c.kws(&["MATERIALIZED", "VIEW"])
            || c.kw("SEQUENCE")
            || c.kw("INDEX");
        if !relation {
            return out;
        }
        c.kw("CONCURRENTLY");
        c.kws(&["IF", "EXISTS"]);
        for n in names(&mut c) {
            out.push((Locked::Relation(n), Mode::AccessExclusive));
        }
    } else if c.kws(&["ALTER", "TABLE"]) {
        c.kws(&["IF", "EXISTS"]);
        c.kw("ONLY");
        let Ok(table) = c.name() else {
            return out;
        };
        c.token(Token::Mul);
        let mut mode = Mode::ShareUpdateExclusive;
        while !c.done() {
            let action = Cursor {
                t: c.item(),
                i: 0,
            };
            let first = |w: &[&str]| w.iter().any(|k| action.is(k));
            let words = |w: &[&str]| {
                (0..action.t.len()).any(|k| {
                    w.iter()
                        .enumerate()
                        .all(|(n, x)| Cursor::word_is(action.t.get(k + n), x))
                })
            };
            // SET ( … ) or RESET ( … ): a table's or a column's options.
            let options = (0..action.t.len()).any(|k| {
                (Cursor::word_is(action.t.get(k), "SET") || Cursor::word_is(action.t.get(k), "RESET"))
                    && action.t.get(k + 1) == Some(&Token::LParen)
            });
            let foreign = first(&["ADD"]) && words(&["FOREIGN", "KEY"]);
            let taken = if foreign {
                Mode::ShareRowExclusive
            } else if first(&["VALIDATE", "CLUSTER", "ATTACH"])
                || words(&["SET", "WITHOUT", "CLUSTER"])
                || words(&["SET", "STATISTICS"])
                || options
            {
                Mode::ShareUpdateExclusive
            } else if first(&["ENABLE", "DISABLE"]) && words(&["TRIGGER"]) {
                Mode::ShareRowExclusive
            } else {
                Mode::AccessExclusive
            };
            mode = mode.max(taken);
            referenced(&action, &mut out);
        }
        out.insert(0, (Locked::Relation(table), mode));
    } else if c.kws(&["ALTER", "SEQUENCE"]) {
        c.kws(&["IF", "EXISTS"]);
        if let Ok(s) = c.name() {
            out.push((Locked::Relation(s), Mode::ShareRowExclusive));
        }
    } else if c.kws(&["ALTER", "INDEX"]) || c.kws(&["ALTER", "VIEW"]) {
        let index = Cursor::word_is(c.t.get(1), "INDEX");
        c.kws(&["IF", "EXISTS"]);
        if let Ok(r) = c.name() {
            let mode = match index && !c.kws(&["SET", "TABLESPACE"]) {
                true => Mode::ShareUpdateExclusive,
                false => Mode::AccessExclusive,
            };
            out.push((Locked::Relation(r), mode));
        }
    } else if c.kw("CREATE") {
        let replace = c.kws(&["OR", "REPLACE"]);
        c.kw("UNIQUE");
        if c.kw("INDEX") {
            let mode = match c.kw("CONCURRENTLY") {
                true => Mode::ShareUpdateExclusive,
                false => Mode::Share,
            };
            if let Some(t) = index_on(sql) {
                out.push((Locked::Relation(t), mode));
            }
        } else if replace && (c.kw("VIEW") || c.kws(&["RECURSIVE", "VIEW"])) {
            if let Ok(v) = c.name() {
                out.push((Locked::Relation(v), Mode::AccessExclusive));
            }
        } else {
            while c.kw("UNLOGGED") || c.kw("TEMP") || c.kw("TEMPORARY") {}
            if c.kw("TABLE") {
                c.kws(&["IF", "NOT", "EXISTS"]);
                let made = c.name().unwrap_or_default();
                referenced(&c, &mut out);
                out.retain(|(l, _)| *l != Locked::Relation(made.clone()));
            }
        }
    } else if c.kws(&["COMMENT", "ON"]) {
        let relation = if c.kw("TABLE") || c.kw("VIEW") || c.kw("SEQUENCE") || c.kw("INDEX") {
            c.name().ok()
        } else if c.kw("COLUMN") {
            c.name()
                .ok()
                .and_then(|n| n.rsplit_once('.').map(|(r, _)| r.to_string()))
        } else if c.kw("CONSTRAINT") {
            let _ = c.ident();
            c.kw("ON").then(|| c.name().ok()).flatten()
        } else {
            None
        };
        if let Some(r) = relation {
            out.push((Locked::Relation(r), Mode::ShareUpdateExclusive));
        }
    }
    out
}

/// The relation 18.6 refuses a statement on while a query of the session still reads it, as it
/// checks before reading anything else of the statement (CheckTableNotInUse), and the statement's
/// words in its refusal: ALTER TABLE's, but for RENAME and SET SCHEMA, which run apart from its
/// actions; CREATE INDEX's table. None for any other statement.
pub(crate) fn checked_unused(sql: &str) -> Option<(&'static str, String)> {
    let tokens = crate::read::image::read_plain(sql).ok()?;
    let mut c = Cursor::new(&tokens);
    if c.kws(&["ALTER", "TABLE"]) {
        c.kws(&["IF", "EXISTS"]);
        c.kw("ONLY");
        let table = c.name().ok()?;
        c.token(Token::Mul);
        if c.is("RENAME") || (c.is("SET") && Cursor::word_is(c.t.get(c.i + 1), "SCHEMA")) {
            return None;
        }
        return Some(("ALTER TABLE", table));
    }
    if c.kw("CREATE") && (c.kw("INDEX") || c.kws(&["UNIQUE", "INDEX"])) {
        return index_on(sql).map(|t| ("CREATE INDEX", t));
    }
    None
}

/// An ALTER TABLE's table and the constraints its DROP CONSTRAINT actions name; none for any other
/// statement.
pub(crate) fn constraints_dropped(sql: &str) -> Option<(String, Vec<String>)> {
    let tokens = crate::read::image::read_plain(sql).ok()?;
    let mut c = Cursor::new(&tokens);
    if !c.kws(&["ALTER", "TABLE"]) {
        return None;
    }
    c.kws(&["IF", "EXISTS"]);
    c.kw("ONLY");
    let table = c.name().ok()?;
    let mut dropped = Vec::new();
    while !c.done() {
        if c.kws(&["DROP", "CONSTRAINT"]) {
            c.kws(&["IF", "EXISTS"]);
            dropped.push(c.ident().ok()?);
        } else {
            c.i += 1;
        }
    }
    Some((table, dropped))
}

/// A session's CREATE, DROP or ALTER SCHEMA, refused by name: a schema is a snail.
pub(crate) fn schema_statement(sql: &str) -> Option<Error> {
    let tokens = crate::read::image::read_plain(sql).ok()?;
    schema_refused(&head(&tokens).0)
}

/// A DO statement refused: in 18.6's words where it names LANGUAGE sql, which runs no block, or a
/// language its release does not hold; by name for any other, since a snail's functions and
/// procedures are written in SQL alone. None for any other statement.
pub(crate) fn do_refused(tokens: &[Token], release: u8) -> Option<Error> {
    let mut c = Cursor::new(tokens);
    if !c.kw("DO") {
        return None;
    }
    let mut language = "plpgsql".to_string();
    while !c.done() {
        if c.kw("LANGUAGE") {
            match c.peek() {
                Some(Token::Word(w)) => {
                    language = match w.quote_style {
                        Some(_) => w.value.clone(),
                        None => w.value.to_lowercase(),
                    }
                }
                Some(Token::SingleQuotedString(s)) => language = s.clone(),
                _ => {}
            }
        }
        c.i += 1;
    }
    Some(match language.as_str() {
        "sql" => Error::coded("0A000", "language \"sql\" does not support inline code execution"),
        l if !language_held(l, release) => {
            Error::coded("42704", format!("language \"{l}\" does not exist"))
        }
        l => Error::new(format!(
            "DO is not read: it runs a block of LANGUAGE {l}, and a snail's functions and \
             procedures are written in SQL alone"
        )),
    })
}

/// trigger or event_trigger, where a type written is one: what only a trigger's function returns.
fn trigger_type(dt: &DataType) -> Option<&'static str> {
    let DataType::Custom(n, m) = dt else {
        return matches!(dt, DataType::Trigger).then_some("trigger");
    };
    let n = object_name(n).to_lowercase();
    match (m.is_empty(), n.strip_prefix("pg_catalog.").unwrap_or(&n)) {
        (true, "trigger") => Some("trigger"),
        (true, "event_trigger") => Some("event_trigger"),
        _ => None,
    }
}

/// Whether the release's pg_language holds a language of the name.
fn language_held(name: &str, release: u8) -> bool {
    crate::pgcatalog::built_in("pg_language", release)
        .iter()
        .any(|r| r.get("lanname").cloned().flatten().as_deref() == Some(name))
}

/// The refusal of a statement over an object whose work is a function written in C: CREATE, ALTER
/// or DROP of an extension, an access method or a foreign table, and IMPORT FOREIGN SCHEMA. A
/// foreign-data wrapper with neither handler nor validator, a server and a user mapping are the
/// catalog's (`wrappers`, `servers`). None for any other statement.
pub(crate) fn beside_the_schemas(sql: &str) -> Option<Error> {
    let tokens = crate::read::image::read_plain(sql).ok()?;
    let mut c = Cursor::new(&tokens);
    if c.kws(&["IMPORT", "FOREIGN", "SCHEMA"]) {
        return Some(Error::new(
            "IMPORT FOREIGN SCHEMA is refused: a foreign schema is read through a foreign-data \
             wrapper's handler, a function written in C, which a snail does not run",
        ));
    }
    let verb = ["CREATE", "ALTER", "DROP"].into_iter().find(|v| c.kw(v))?;
    let (what, why) = if c.kw("EXTENSION") {
        ("EXTENSION", "an extension's objects are written in C, which a snail does not run")
    } else if c.kws(&["ACCESS", "METHOD"]) {
        ("ACCESS METHOD", "an access method's handler is a function written in C, which a snail does not run")
    } else if c.kws(&["FOREIGN", "TABLE"]) {
        (
            "FOREIGN TABLE",
            "a foreign table is read through its foreign-data wrapper's handler, a function \
             written in C, which a snail does not run",
        )
    } else {
        return None;
    };
    Some(Error::new(format!("{verb} {what} is refused: {why}")))
}

/// What a statement declares, where it declares something the catalog holds: CREATE TABLE, INDEX,
/// SEQUENCE, TYPE, DOMAIN, COLLATION, VIEW, FUNCTION or SCHEMA, ALTER TABLE, SEQUENCE, TYPE or
/// DOMAIN, a DROP of a schema, a relation, a type or a domain, or COMMENT ON.
pub(crate) fn declares(sql: &str) -> Option<&'static str> {
    let tokens = crate::read::image::read_plain(sql).ok()?;
    let (kind, _) = head(&tokens);
    Some(match kind.as_str() {
        "CREATE TABLE" => "CREATE TABLE",
        "CREATE INDEX" | "CREATE UNIQUE INDEX" => "CREATE INDEX",
        "CREATE SEQUENCE" => "CREATE SEQUENCE",
        "CREATE TYPE" => "CREATE TYPE",
        "CREATE DOMAIN" => "CREATE DOMAIN",
        "CREATE COLLATION" => "CREATE COLLATION",
        "ALTER TABLE" => "ALTER TABLE",
        "ALTER SEQUENCE" => "ALTER SEQUENCE",
        "ALTER TYPE" => "ALTER TYPE",
        "ALTER DOMAIN" => "ALTER DOMAIN",
        "ALTER INDEX" => "ALTER INDEX",
        "ALTER VIEW" => "ALTER VIEW",
        "CREATE TRIGGER" | "CREATE OR REPLACE TRIGGER" | "CREATE CONSTRAINT TRIGGER"
        | "CREATE OR REPLACE CONSTRAINT TRIGGER" => "CREATE TRIGGER",
        "DROP TRIGGER" => "DROP TRIGGER",
        "ALTER TRIGGER" => "ALTER TRIGGER",
        "CREATE RULE" | "CREATE OR REPLACE RULE" => "CREATE RULE",
        "DROP RULE" => "DROP RULE",
        "ALTER RULE" => "ALTER RULE",
        "CREATE POLICY" => "CREATE POLICY",
        "DROP POLICY" => "DROP POLICY",
        "ALTER POLICY" => "ALTER POLICY",
        "CREATE STATISTICS" => "CREATE STATISTICS",
        "CREATE AGGREGATE" | "CREATE OR REPLACE AGGREGATE" => "CREATE AGGREGATE",
        "DROP AGGREGATE" => "DROP AGGREGATE",
        "CREATE OPERATOR" if operators::plain(&tokens) => "CREATE OPERATOR",
        "DROP OPERATOR" if operators::plain(&tokens) => "DROP OPERATOR",
        "ALTER STATISTICS" => "ALTER STATISTICS",
        "DROP STATISTICS" => "DROP STATISTICS",
        "CREATE FOREIGN DATA WRAPPER" => "CREATE FOREIGN DATA WRAPPER",
        "ALTER FOREIGN DATA WRAPPER" => "ALTER FOREIGN DATA WRAPPER",
        "DROP FOREIGN DATA WRAPPER" => "DROP FOREIGN DATA WRAPPER",
        "CREATE SERVER" => "CREATE SERVER",
        "ALTER SERVER" => "ALTER SERVER",
        "DROP SERVER" => "DROP SERVER",
        "CREATE USER MAPPING" => "CREATE USER MAPPING",
        "ALTER USER MAPPING" => "ALTER USER MAPPING",
        "DROP USER MAPPING" => "DROP USER MAPPING",
        "CREATE PUBLICATION" => "CREATE PUBLICATION",
        "ALTER PUBLICATION" => "ALTER PUBLICATION",
        "DROP PUBLICATION" => "DROP PUBLICATION",
        "CREATE TEXT SEARCH CONFIGURATION" => "CREATE TEXT SEARCH CONFIGURATION",
        "ALTER TEXT SEARCH CONFIGURATION" => "ALTER TEXT SEARCH CONFIGURATION",
        "DROP TEXT SEARCH CONFIGURATION" => "DROP TEXT SEARCH CONFIGURATION",
        "CREATE VIEW" | "CREATE OR REPLACE VIEW" => "CREATE VIEW",
        "CREATE MATERIALIZED VIEW" => "CREATE MATERIALIZED VIEW",
        "REFRESH MATERIALIZED VIEW" => "REFRESH MATERIALIZED VIEW",
        "CREATE FUNCTION" | "CREATE OR REPLACE FUNCTION" => "CREATE FUNCTION",
        "CREATE PROCEDURE" | "CREATE OR REPLACE PROCEDURE" => "CREATE PROCEDURE",
        "CREATE SCHEMA" => "CREATE SCHEMA",
        "DROP SCHEMA" => "DROP SCHEMA",
        "DROP TABLE" => "DROP TABLE",
        "DROP VIEW" => "DROP VIEW",
        "DROP MATERIALIZED VIEW" => "DROP MATERIALIZED VIEW",
        "DROP SEQUENCE" => "DROP SEQUENCE",
        "DROP INDEX" => "DROP INDEX",
        "DROP TYPE" => "DROP TYPE",
        "DROP DOMAIN" => "DROP DOMAIN",
        "ALTER FUNCTION" => "ALTER FUNCTION",
        "ALTER PROCEDURE" => "ALTER PROCEDURE",
        "ALTER ROUTINE" => "ALTER ROUTINE",
        "DROP FUNCTION" => "DROP FUNCTION",
        "DROP PROCEDURE" => "DROP PROCEDURE",
        "DROP ROUTINE" => "DROP ROUTINE",
        "DROP COLLATION" => "DROP COLLATION",
        "COMMENT ON" => "COMMENT",
        _ => return None,
    })
}

/// Whether a statement's notice is PostgreSQL's own, which a session hears as PostgreSQL's NOTICE:
/// what IF [NOT] EXISTS passed over, what a DROP took with it, an ICU locale's standard form, and a
/// WARNING it gives. The others are the snail's word on what it reads and does nothing with.
pub(crate) fn said_by_postgresql(notice: &str) -> bool {
    notice.ends_with(", skipping")
        || notice.starts_with("WARNING:  ")
        || notice.starts_with("drop cascades to ")
        || notice.starts_with("using standard form ")
        || notice.starts_with("merging column ")
        || notice.starts_with("moving and merging column ")
        || notice.starts_with("merging multiple inherited definitions of column ")
        || notice.starts_with("merging constraint ")
        || notice.starts_with("merging definition of column ")
        || (notice.starts_with("text search configuration \"") && notice.ends_with("\" does not exist"))
}

/// Where a DROP's refusal of a column it reaches turns from the relation it names to why.
const REACHED: &str = ", which it leaves: ";

/// The table a DROP's refusal names where the drop reaches a column of a table it leaves; none for
/// any other refusal.
pub(crate) fn reached_table(e: &Error) -> Option<String> {
    let first = e.0.lines().next()?;
    let rest = first.strip_prefix("the drop reaches column ")?;
    let (_, table) = rest.rsplit_once(" of table ")?;
    Some(table.split_once(REACHED)?.0.to_string())
}

/// A relation's name as text, as PostgreSQL's regclass reads it: its parts folded unless quoted,
/// one written by its schema as the catalog keys it.
pub(crate) fn regclass(text: &str) -> Result<String> {
    let tokens = crate::read::image::read_plain(text)?;
    let mut c = Cursor::new(&tokens);
    let name = c.name()?;
    if !c.done() {
        return Err(Error::new(format!("'{text}' is no relation's name")));
    }
    Ok(crate::path::keyed(&name))
}

/// The objects a DROP of relations, types, domains, functions or collations names, and the object
/// a COMMENT ON names (the relation of a column, a constraint, a rule or a trigger), each as
/// written, a type's array brackets taken off; none for any other statement.
pub(crate) fn objects_named(tokens: &[Token]) -> Vec<String> {
    let Some(Ok(form)) = read(tokens) else {
        return Vec::new();
    };
    match form {
        Form::DropRelations { names, .. } => names
            .into_iter()
            .map(|(s, n)| qualified(s.as_deref().unwrap_or(""), &n))
            .collect(),
        Form::DropTypes { names, .. } => names
            .into_iter()
            .map(|t| t.shown.trim_end_matches("[]").to_string())
            .collect(),
        Form::DropFunctions { names, .. } => names.into_iter().map(|f| f.name).collect(),
        Form::DropCollations { names, .. } => names,
        Form::CreateTrigger(t) => {
            let mut named = vec![t.table_written().to_string()];
            named.extend(t.from_written().map(str::to_string));
            named
        }
        Form::DropTrigger { table, .. } | Form::RenameTrigger { table, .. } => vec![table],
        Form::CreateRule(r) => vec![r.table_written().to_string()],
        Form::CreatePolicy(p) | Form::AlterPolicy(p) => vec![p.table_written().to_string()],
        Form::DropPolicy { table, .. } | Form::RenamePolicy { table, .. } => vec![table],
        Form::DropRule { table, .. } | Form::RenameRule { table, .. } => vec![table],
        Form::Comment { target, .. } => match target {
            Commented::Relation { schema, own, .. } => {
                vec![qualified(schema.as_deref().unwrap_or(""), &own)]
            }
            Commented::Column(parts) => vec![parts[..parts.len().saturating_sub(1)].join(".")],
            Commented::Type { name, .. }
            | Commented::Function { name, .. }
            | Commented::Collation(name)
            | Commented::Constraint { on: name, .. }
            | Commented::OnRelation { on: name, .. } => vec![name],
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// The table a CREATE INDEX is on.
pub(crate) fn index_on(text: &str) -> Option<String> {
    let tokens = Tokenizer::new(&PostgreSqlDialect {}, text)
        .tokenize()
        .ok()?;
    let mut c = Cursor::new(&tokens);
    while !c.done() && !c.is("ON") {
        c.i += 1;
    }
    c.kw("ON");
    c.kw("ONLY");
    c.name().ok()
}

/// Whether an ALTER TABLE drops a column among its actions.
fn alter_drops(tokens: &[Token]) -> bool {
    let mut c = Cursor::new(tokens);
    if !c.kws(&["ALTER", "TABLE"]) {
        return false;
    }
    c.kws(&["IF", "EXISTS"]);
    c.kw("ONLY");
    if c.name().is_err() {
        return false;
    }
    while !c.done() {
        if Cursor::word_is(c.item().first(), "DROP") {
            return true;
        }
    }
    false
}

/// Whether an ALTER TABLE says IF EXISTS.
fn alters_if_exists(tokens: &[Token]) -> bool {
    let mut c = Cursor::new(tokens);
    c.kws(&["ALTER", "TABLE"]) && c.kws(&["IF", "EXISTS"])
}

/// The statements of a DDL that declare its functions, as they are written.
pub(crate) fn function_statements(ddl: &str) -> Result<Vec<String>> {
    Ok(statements(ddl)?
        .iter()
        .filter(|t| {
            matches!(
                head(t).0.as_str(),
                "CREATE FUNCTION" | "CREATE OR REPLACE FUNCTION"
            )
        })
        .map(|t| format!("{};", written(t)))
        .collect())
}

/// The statements that declare a table, as they are written: the table, its indexes and its order,
/// with every function, procedure, type, domain and collation of the DDL, and the sequences its
/// columns take values from. Where the DDL drops anything, an ALTER TABLE's DROP COLUMN among them,
/// alters an index or a view, or makes a table LIKE another, every statement of it: a statement
/// after a DROP or a RENAME may stand on what it took or named, a drop may take what another table
/// holds, and only the whole reads to the catalog.
pub(crate) fn ddl_of(catalog: &Catalog, table: &str) -> Result<String> {
    let t = catalog
        .table(table)
        .ok_or_else(|| Error::new(format!("{table} is not in the snail")))?;
    let all = statements(&catalog.ddl)?;
    let moves = |s: &Vec<Token>| matches!(head(s).0.as_str(), "ALTER INDEX" | "ALTER VIEW");
    // A table made LIKE another reads that one where it is made.
    let copies = |s: &Vec<Token>| {
        head(s).0 == "CREATE TABLE"
            && Cursor::new(s).t.windows(2).any(|w| {
                matches!(w[0], Token::LParen | Token::Comma) && Cursor::word_is(Some(&w[1]), "LIKE")
            })
    };
    if all
        .iter()
        .any(|s| head(s).0.starts_with("DROP") || alter_drops(s) || moves(s) || copies(s))
    {
        return Ok(with_schemas(&all, &all));
    }
    let mut sequences: Vec<String> = catalog
        .sequences
        .iter()
        .filter(|s| s.owned_by.as_ref().is_some_and(|(o, _)| o == table))
        .map(|s| s.name.clone())
        .collect();
    let draft = Draft {
        sequences: catalog.sequences.clone(),
        ..Draft::default()
    };
    for c in &t.columns {
        if let Some(e) = &c.default {
            each_expr(e, &mut |x| {
                if let Expr::Function(f) = x {
                    if object_name(&f.name).to_lowercase().ends_with("nextval") {
                        if let FunctionArguments::List(l) = &f.args {
                            if let Some(FunctionArg::Unnamed(FunctionArgExpr::Expr(a))) =
                                l.args.first()
                            {
                                if let Ok(n) = draft.nextval_of(a) {
                                    if !sequences.contains(&n) {
                                        sequences.push(n);
                                    }
                                }
                            }
                        }
                    }
                }
            });
        }
    }
    let mut out = Vec::new();
    for tokens in statements(&catalog.ddl)? {
        let (kind, object) = head(&tokens);
        let keep = match kind.as_str() {
            "CREATE FUNCTION"
            | "CREATE OR REPLACE FUNCTION"
            | "CREATE PROCEDURE"
            | "CREATE OR REPLACE PROCEDURE"
            | "CREATE TYPE"
            | "ALTER TYPE"
            | "CREATE DOMAIN"
            | "ALTER DOMAIN"
            | "CREATE COLLATION" => true,
            "CREATE SEQUENCE" | "ALTER SEQUENCE" => sequences.contains(&object),
            "CREATE TABLE" => object == table,
            "CREATE INDEX" | "CREATE UNIQUE INDEX" => {
                index_on(&written(&tokens)).as_deref() == Some(table)
            }
            "ALTER TABLE" => object == table,
            // A routine made under check_function_bodies off between the lines that set it.
            _ if crate::read::bodies_checked_set(&tokens, catalog.release).is_some() => true,
            _ => false,
        };
        if keep {
            out.push(tokens);
        }
    }
    Ok(with_schemas(&out, &all))
}

/// A TEMP table's CREATE TABLE, as the TEMP snail of `temp` declares it, whose LIKE items name
/// tables of the snail `catalog` holds, another of the session's, written out as 18.6 copies them:
/// the statement with the columns and CHECKs in their places, and the statements to run once it is
/// made. None where it holds no LIKE, or a LIKE of a table `catalog` does not hold, or one the TEMP
/// snail holds, which the path finds first.
pub(crate) fn temp_liked(
    catalog: &Catalog,
    temp: &Catalog,
    sql: &str,
) -> Result<Option<(String, Vec<String>)>> {
    let tokens = crate::read::image::read_plain(sql)?;
    let mut c = Cursor::new(&tokens);
    if !c.kws(&["CREATE", "TABLE"]) {
        return Ok(None);
    }
    c.kws(&["IF", "NOT", "EXISTS"]);
    c.name()?;
    if c.peek() != Some(&Token::LParen) {
        return Ok(None);
    }
    let sources: Vec<String> = c
        .items()?
        .into_iter()
        .filter(|t| Cursor::word_is(t.first(), "LIKE"))
        .map(|t| Cursor { t, i: 1 }.name())
        .collect::<Result<_>>()?;
    let held = |s: &String| catalog.table_place(s).is_some() && temp.table_place(s).is_none();
    if sources.is_empty() || !sources.iter().all(held) {
        return Ok(None);
    }
    // The snail's DDL read again, the statement's LIKE items read on what it declares.
    let mut draft = Draft {
        release: catalog.release,
        // Its routines as they were made.
        unchecked: true,
        ..Draft::default()
    };
    for statement in statements_of(&catalog.ddl)? {
        let (kind, object) = head(&statement);
        let before = draft.lens();
        draft.apply(&statement)?;
        draft.settle(before, &kind, &object, &statement);
        draft.keep_named_schema();
    }
    let Some((written_out, liked)) = draft.liked(&tokens)? else {
        return Ok(None);
    };
    let spaced: Vec<Token> = written_out
        .into_iter()
        .flat_map(|t| [t, Token::Whitespace(sqlparser::tokenizer::Whitespace::Space)])
        .collect();
    let after = liked.after.into_iter().map(|(s, _)| s).collect();
    Ok(Some((written(&spaced), after)))
}

/// Statements of a DDL handed out of a snail, each schema their objects lie in made first, as
/// PostgreSQL needs: by the DDL's own CREATE SCHEMA as written where it has one, and otherwise by
/// one of its own, where a file's kept statements make an object in a schema no statement made: a
/// DROP … IF EXISTS of a schema none made makes none.
fn with_schemas(kept: &[Vec<Token>], all: &[Vec<Token>]) -> String {
    let made = |s: &str| {
        all.iter().find(|t| {
            let (kind, object) = head(t);
            kind == "CREATE SCHEMA" && object == s
        })
    };
    let mut schemas: Vec<String> = Vec::new();
    for t in kept {
        let (kind, object) = head(t);
        let name = match kind.ends_with("INDEX") {
            true => index_on(&written(t)).unwrap_or_default(),
            false => object,
        };
        if kind.starts_with("CREATE") && kind != "CREATE SCHEMA" {
            if let Some((s, _)) = name.rsplit_once('.') {
                if !matches!(s, "public" | "pg_catalog") && !schemas.iter().any(|x| x == s) {
                    schemas.push(s.to_string());
                }
            }
        }
    }
    let mut out: Vec<String> = Vec::new();
    for s in &schemas {
        // A schema the kept statements make where they stand needs none ahead of them.
        if kept.iter().any(|t| head(t) == ("CREATE SCHEMA".to_string(), s.clone())) {
            continue;
        }
        out.push(match made(s) {
            Some(t) => format!("{};", written(t)),
            None => format!("CREATE SCHEMA {};", crate::read::calls::quote_ident(s)),
        });
    }
    out.extend(kept.iter().map(|t| format!("{};", written(t))));
    out.join("\n")
}
#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(s: &str) -> Vec<Token> {
        crate::read::image::read_plain(s).unwrap()
    }

    fn form(s: &str) -> Result<Form> {
        read(&tokens(s)).expect("a form the snail reads")
    }

    #[test]
    fn a_key_past_a_dropped_column_keeps_its_column() {
        let c = Catalog::parse(
            "CREATE TABLE p (id integer, gone integer, k integer, PRIMARY KEY (k));
             CREATE INDEX p_by ON p (id) INCLUDE (k) WHERE k > 0;
             CREATE TABLE c (x integer PRIMARY KEY, gone integer, r integer, s integer,
               CONSTRAINT c_up FOREIGN KEY (s) REFERENCES c (x) ON DELETE SET NULL (s),
               CONSTRAINT c_p FOREIGN KEY (r) REFERENCES p (k));
             ALTER TABLE p DROP COLUMN gone;
             ALTER TABLE c DROP COLUMN gone;",
        )
        .unwrap();
        let p = c.table("p").unwrap();
        let held: Vec<&str> = p.own_columns().iter().map(|x| x.name.as_str()).collect();
        assert_eq!(held, ["id", "k"]);
        assert_eq!(p.dropped.iter().map(|d| d.number).collect::<Vec<_>>(), [2]);
        assert_eq!((p.number(0), p.number(1), p.numbered(2)), (1, 3, None));
        let order = |t: &Table, n: &str| t.orders.iter().find(|o| o.name == n).cloned().unwrap();
        assert_eq!(order(p, "p_pkey").levels, [Level::Column(1)]);
        assert_eq!(order(p, "p_by").levels, [Level::Column(0)]);
        assert_eq!(order(p, "p_by").include, [1]);
        let child = c.table("c").unwrap();
        let key = |n: &str| child.foreign_keys.iter().find(|k| k.name == n).cloned().unwrap();
        assert_eq!((key("c_up").columns, key("c_up").parent_columns), (vec![2], vec![0]));
        assert_eq!(key("c_up").on_delete, Action::SetNull(vec![2]));
        assert_eq!((key("c_p").columns, key("c_p").parent_columns), (vec![1], vec![1]));
    }

    #[test]
    fn a_name_taken_in_a_schema_is_refused_again_as_postgresql_refuses_it() {
        // Each statement as PostgreSQL 18.6 took or refused it, the colliding names among them.
        let read: [(&str, bool); 23] = [
            ("CREATE TABLE s.a (x bigint PRIMARY KEY)", true),
            ("CREATE TABLE s.a_pkey (x bigint PRIMARY KEY)", false),
            ("CREATE SEQUENCE s.q", true),
            ("CREATE SEQUENCE s.q", false),
            ("CREATE TABLE s.b (id bigint PRIMARY KEY, CONSTRAINT a_pkey UNIQUE (id))", false),
            ("CREATE TABLE s.b (id serial PRIMARY KEY, v bigint REFERENCES s.nowhere (x))", false),
            ("CREATE TABLE s.b (id serial PRIMARY KEY)", true),
            ("CREATE SEQUENCE s.b_id_seq", false),
            ("CREATE TABLE s.c (id serial PRIMARY KEY, w serial)", true),
            ("CREATE VIEW s.v AS SELECT x FROM s.a", true),
            ("CREATE TABLE s.v (x bigint PRIMARY KEY)", false),
            ("CREATE INDEX a_x ON s.a (x)", true),
            ("CREATE TABLE s.a_x (y bigint PRIMARY KEY)", false),
            ("CREATE TABLE s.k (x bigint, y bigint, PRIMARY KEY (x), UNIQUE (y), UNIQUE (x, y))", true),
            ("CREATE TABLE s.k_y_key (x bigint PRIMARY KEY)", false),
            ("CREATE DOMAIN s.d AS integer CONSTRAINT d_pos CHECK (VALUE > 0)", true),
            ("ALTER DOMAIN s.d RENAME CONSTRAINT d_pos TO d_big", true),
            ("ALTER DOMAIN s.d ADD CONSTRAINT d_pos CHECK (VALUE < 100)", true),
            ("ALTER DOMAIN s.d DROP CONSTRAINT d_big", true),
            ("ALTER DOMAIN s.d ADD CONSTRAINT d_big CHECK (VALUE <> 5)", true),
            ("ALTER DOMAIN s.d ADD CONSTRAINT d_pos CHECK (VALUE <> 6)", false),
            ("CREATE TABLE s.e (x bigint PRIMARY KEY, CHECK (x > 0), CHECK (x < 9))", true),
            ("CREATE TABLE s.f (x bigint PRIMARY KEY REFERENCES s.e (x), y bigint REFERENCES s.e (x))", true),
        ];
        let ddl: String = read.iter().map(|(s, _)| format!("{s};\n")).collect();
        let reading = read_ddl(&format!("CREATE SCHEMA s;\n{ddl}"), false).unwrap();
        // The schema's statement first, then the ones the test is about.
        let taken: Vec<bool> =
            reading.statements.iter().skip(1).map(|s| s.refused.is_none()).collect();
        assert_eq!(taken, read.iter().map(|r| r.1).collect::<Vec<_>>(), "{:#?}", reading.statements);
        // A key written twice is made once, under the name written where the other's was chosen.
        let reading = read_ddl(
            "CREATE SCHEMA s; CREATE TABLE s.t (id bigint PRIMARY KEY, CONSTRAINT t_named UNIQUE (id));\n\
             CREATE TABLE s.t_pkey (x bigint PRIMARY KEY);\n\
             CREATE TABLE s.u (id bigint, CONSTRAINT u_first PRIMARY KEY (id), CONSTRAINT u_second UNIQUE (id));\n\
             CREATE TABLE s.u_second (x bigint PRIMARY KEY);\n",
            false,
        )
        .unwrap();
        let refused: Vec<bool> = reading.statements.iter().map(|s| s.refused.is_some()).collect();
        assert_eq!(refused, [false, false, false, false, false]);
        let names = |t: &str| -> Vec<String> {
            let t = reading.catalog.tables.iter().find(|x| x.name == t).unwrap();
            t.orders.iter().map(|o| o.name.clone()).collect()
        };
        assert_eq!(names("s.t"), ["t_named"]);
        assert_eq!(names("s.u"), ["u_first"]);
    }

    #[test]
    fn an_expression_stops_where_a_domain_s_next_clause_begins() {
        let mut c = Cursor::new(&tokens("1 NOT NULL CHECK (VALUE > 0)"));
        assert_eq!(c.expr_until(&AFTER_DEFAULT).unwrap().to_string(), "1");
        assert!(c.kws(&["NOT", "NULL"]));
        let mut c = Cursor::new(&tokens("(1 + 2) * 3 CONSTRAINT x"));
        assert_eq!(
            c.expr_until(&AFTER_DEFAULT).unwrap().to_string(),
            "(1 + 2) * 3"
        );
        assert!(c.is("CONSTRAINT"));
    }

    #[test]
    fn a_domain_is_read_whole_where_sqlparser_drops_its_clauses() {
        let Form::CreateDomain(d) =
            form("CREATE DOMAIN s.q AS integer NOT NULL DEFAULT 1 CHECK (VALUE > 0)").unwrap()
        else {
            panic!()
        };
        assert_eq!((d.base.as_str(), d.not_null), ("integer", true));
        assert_eq!(d.default.unwrap().to_string(), "1");
        assert_eq!(d.checks[0].check.to_string(), "VALUE > 0");
        let Form::CreateDomain(d) =
            form("CREATE DOMAIN s.e text NOT NULL CHECK (position('@' in VALUE) > 1)").unwrap()
        else {
            panic!()
        };
        assert_eq!((d.base.as_str(), d.not_null), ("text", true));
        let Form::CreateDomain(d) =
            form("CREATE DOMAIN s.p AS smallint CHECK (VALUE BETWEEN 0 AND 100) DEFAULT 0")
                .unwrap()
        else {
            panic!()
        };
        assert_eq!(d.default.unwrap().to_string(), "0");
        let Form::CreateDomain(d) = form("CREATE DOMAIN s.f AS text COLLATE s.ci").unwrap() else {
            panic!()
        };
        assert_eq!(d.collation.as_deref(), Some("s.ci"));
        for (sql, why) in [
            ("CREATE DOMAIN s.x AS int NULL NOT NULL", "conflicting"),
            (
                "CREATE DOMAIN s.x AS int DEFAULT 1 DEFAULT 2",
                "multiple default",
            ),
            ("CREATE DOMAIN s.x AS int UNIQUE", "UNIQUE is not read"),
        ] {
            let e = form(sql).err().unwrap().to_string();
            assert!(e.contains(why), "{sql}: {e}");
        }
    }

    #[test]
    fn a_range_names_its_multirange_as_postgresql_does() {
        assert_eq!(multirange_name("s.floatrange"), "s.floatmultirange");
        assert_eq!(multirange_name("s.timeslot"), "s.timeslot_multirange");
        assert_eq!(multirange_name("rangeish"), "multirangeish");
        let Form::CreateType(t) = form(
            "CREATE TYPE s.c AS RANGE (SUBTYPE = text, SUBTYPE_OPCLASS = text_pattern_ops, \
             COLLATION = \"C\", MULTIRANGE_TYPE_NAME = codes)",
        )
        .unwrap() else {
            panic!()
        };
        let TypeKind::Range(r) = t.kind else { panic!() };
        assert_eq!(
            (
                r.subtype.as_str(),
                r.multirange.as_str(),
                r.collation.as_deref()
            ),
            ("text", "s.codes", Some("C"))
        );
        let Form::CreateType(t) =
            form("CREATE TYPE s.ts AS RANGE (SUBTYPE = timestamp with time zone)").unwrap()
        else {
            panic!()
        };
        let TypeKind::Range(r) = t.kind else { panic!() };
        assert_eq!(r.subtype, "timestamp with time zone");
    }

    #[test]
    fn an_identity_and_a_generation_are_taken_out_of_a_create_table() {
        let (kept, extras, _, _, _) = create_table_extras(&tokens(
            "CREATE TABLE s.t (id bigint GENERATED BY DEFAULT AS IDENTITY (START WITH 10 \
             INCREMENT BY 5), q int NOT NULL, n numeric(12,2) GENERATED ALWAYS AS (q * 2) VIRTUAL, \
             s int GENERATED ALWAYS AS (q + 1) STORED, u int UNIQUE NULLS NOT DISTINCT, \
             PRIMARY KEY (id))",
        ))
        .unwrap()
        .unwrap();
        assert_eq!(
            text(&kept),
            "CREATE TABLE s . t ( id bigint , q int NOT NULL , n numeric ( 12 , 2 ) , s int , u int \
             UNIQUE , PRIMARY KEY ( id ) )"
        );
        let (always, options) = extras[0].1.identity.as_ref().unwrap();
        assert!(!always);
        assert!(matches!(
            options[..],
            [SequenceOption::Start(10), SequenceOption::Increment(5)]
        ));
        let g = extras[2].1.generated.as_ref().unwrap();
        assert_eq!((g.expr.to_string().as_str(), g.stored), ("q * 2", false));
        assert!(extras[3].1.generated.as_ref().unwrap().stored);
        assert_eq!(extras[4].1.unique_nulls_distinct, Some(false));
    }

    #[test]
    fn without_overlaps_is_taken_out_of_a_key_and_its_key_counted() {
        let (kept, _, _, temporal, _) = create_table_extras(&tokens(
            "CREATE TABLE s.r (room int4range, valid daterange, UNIQUE (room), CHECK (true), \
             CONSTRAINT r_k UNIQUE NULLS NOT DISTINCT (room, valid WITHOUT OVERLAPS), \
             PRIMARY KEY (room, valid WITHOUT OVERLAPS) INCLUDE (room))",
        ))
        .unwrap()
        .unwrap();
        assert_eq!(
            text(&kept),
            "CREATE TABLE s . r ( room int4range , valid daterange , UNIQUE ( room ) , CHECK ( \
             true ) , CONSTRAINT r_k UNIQUE NULLS NOT DISTINCT ( room , valid ) , PRIMARY KEY ( \
             room , valid ) INCLUDE ( room ) )"
        );
        assert_eq!(temporal, [1, 2]);
        for ddl in [
            "CREATE TABLE s.r (room int4range, valid daterange, UNIQUE (valid WITHOUT OVERLAPS, room))",
            "CREATE TABLE s.r (room int4range, valid daterange, CHECK (valid WITHOUT OVERLAPS))",
        ] {
            let e = create_table_extras(&tokens(ddl)).err().unwrap().to_string();
            assert!(e.contains("after the last column"), "{ddl}: {e}");
        }
    }

    #[test]
    fn a_foreign_key_is_taken_out_of_a_create_table_whole_in_the_order_written() {
        let (kept, _, keys, _, _) = create_table_extras(&tokens(
            "CREATE TABLE s.t (id int PRIMARY KEY, a int NOT NULL CONSTRAINT ta REFERENCES s.u \
             MATCH FULL ON UPDATE CASCADE ON DELETE SET NULL (a) DEFERRABLE INITIALLY DEFERRED \
             DEFAULT 1, CONSTRAINT tb FOREIGN KEY (b, a) REFERENCES s.v (x, y) NOT ENFORCED NOT \
             VALID, b int REFERENCES s.v (x))",
        ))
        .unwrap()
        .unwrap();
        assert_eq!(
            text(&kept),
            "CREATE TABLE s . t ( id int PRIMARY KEY , a int NOT NULL DEFAULT 1 , b int )"
        );
        let read: Vec<_> = keys
            .iter()
            .map(|k| {
                (
                    k.name.as_deref(),
                    k.columns.join(","),
                    k.parent.as_str(),
                    k.parent_columns.as_ref().map(|c| c.join(",")),
                    k.full,
                    k.on_delete.clone(),
                    k.on_update.clone(),
                    (k.deferrable, k.deferred, k.enforced, k.not_valid),
                )
            })
            .collect();
        assert_eq!(
            read[0],
            (
                Some("ta"),
                "a".into(),
                "s.u",
                None,
                true,
                ('n', vec!["a".to_string()]),
                ('c', vec![]),
                (true, true, true, false)
            )
        );
        assert_eq!(read[1].0, Some("tb"));
        assert_eq!(
            (read[1].1.as_str(), read[1].7),
            ("b,a", (false, false, false, true))
        );
        assert_eq!((read[2].0, read[2].3.as_deref()), (None, Some("x")));
        let (_, _, keys, _, _) = create_table_extras(&tokens(
            "CREATE TABLE s.t (a int, r int4range, period int, FOREIGN KEY (a, PERIOD r) \
             REFERENCES s.u (b, PERIOD q), FOREIGN KEY (a, period) REFERENCES s.v)",
        ))
        .unwrap()
        .unwrap();
        let read: Vec<_> = keys
            .iter()
            .map(|k| (k.columns.join(","), k.period, k.parent_period))
            .collect();
        assert_eq!(
            read,
            [
                ("a,r".to_string(), true, true),
                ("a,period".to_string(), false, false)
            ]
        );
        for (ddl, why) in [
            ("CREATE TABLE s.t (a int REFERENCES s.u ON UPDATE SET DEFAULT (a))", "only supported for ON DELETE"),
            ("CREATE TABLE s.t (a int REFERENCES s.u MATCH PARTIAL)", "MATCH PARTIAL not yet implemented"),
            ("CREATE TABLE s.t (a int REFERENCES s.u NOT DEFERRABLE INITIALLY DEFERRED)", "must be DEFERRABLE"),
            ("CREATE TABLE s.t (a int REFERENCES s.u DEFERRABLE NOT DEFERRABLE)", "conflicting constraint properties"),
            ("CREATE TABLE s.t (a int, r int, FOREIGN KEY (PERIOD r) REFERENCES s.u (a, PERIOD r))", "PERIOD is read only before the last"),
            ("CREATE TABLE s.t (a int, r int, FOREIGN KEY (PERIOD a, r) REFERENCES s.u (a, PERIOD r))", "PERIOD is read only before the last"),
            ("CREATE TABLE s.t (a int, r int, FOREIGN KEY (a, PERIOD r) REFERENCES s.u (PERIOD a, r))", "PERIOD is read only before the last"),
            ("CREATE TABLE s.t (a int, FOREIGN KEY (a) REFERENCES s.u NO INHERIT)", "NO INHERIT"),
        ] {
            let e = create_table_extras(&tokens(ddl)).err().unwrap().to_string();
            assert!(e.contains(why), "{ddl}: {e}");
        }
    }

    #[test]
    fn an_operator_class_s_parameters_are_taken_out_of_a_create_index() {
        let (kept, params, _) = index_extras(&tokens(
            "CREATE INDEX i ON s.t USING gist (body tsvector_ops (siglen = 100), lower(x), y)",
        ))
        .unwrap();
        assert_eq!(
            text(&kept),
            "CREATE INDEX i ON s . t USING gist ( body tsvector_ops , lower ( x ) , y )"
        );
        assert_eq!(params, [(0, "siglen = 100".to_string())]);
    }

    #[test]
    fn the_order_reads_cluster_on_through_the_tokenizer() {
        assert_eq!(
            cluster_on(&tokens("ALTER TABLE \"S\".t CLUSTER ON \"Ix\"")),
            Some(("S.t".to_string(), "Ix".to_string()))
        );
        assert_eq!(
            cluster_on(&tokens("ALTER TABLE s.t ADD COLUMN x int")),
            None
        );
    }

    #[test]
    fn a_statement_as_written_reads_again_as_its_own_tokens() {
        let sql = "INSERT INTO \"Mixed\"\"Case\".t (a, \"b\"\"c\") VALUES ('it''s', E'back\\\\slash \\'quote\\'', N'n''s', '')";
        let once = tokens(sql);
        let again = tokens(&written(&once));
        assert_eq!(
            Cursor::new(&again).t,
            Cursor::new(&once).t,
            "{}",
            written(&once)
        );
        assert!(written(&once).contains("'it''s'"), "{}", written(&once));
    }
}

/// A type written as text, as sqlparser reads it: a composite's field's, a domain's base, a range's
/// subtype.
pub(crate) fn parse_type(text: &str) -> Result<DataType> {
    let tokens = crate::read::image::read_plain(text)?;
    let tokens: Vec<Token> = tokens
        .into_iter()
        .filter(|t| !matches!(t, Token::Whitespace(_)))
        .collect();
    let mut p = Parser::new(&crate::grammar::POSTGRES).with_tokens(tokens.clone());
    let dt = p.parse_data_type()?;
    if p.index() < tokens.len() && !matches!(tokens[p.index()], Token::EOF) {
        return Err(Error::new(format!("{text} is not one type")));
    }
    Ok(dt)
}

/// Whether a column of the type has a collation, as PostgreSQL gives one: a string type, or an array
/// of a type that has one.
fn collatable(ty: ColumnType) -> bool {
    collation_of(ty).is_some()
}

/// The collation a column of the type takes where its DDL names none: name's own, C; any other
/// string type's the database's default, and pg_node_tree's, the planner's statistics' and the BRIN
/// summaries'; an array's its element's.
fn collation_of(ty: ColumnType) -> Option<&'static str> {
    match ty {
        ColumnType::Internal(crate::textual::Internal::Gtsvector) => None,
        ColumnType::Internal(_) => Some("default"),
        ColumnType::Composed(r) => match r.def() {
            crate::composed::Composed::Array { element, .. } => collation_of(*element),
            _ => None,
        },
        ColumnType::Name => Some("C"),
        ty if ty.is_string() => Some("default"),
        _ => None,
    }
}
