//! CREATE STATISTICS, ALTER STATISTICS and DROP STATISTICS, read as 18.6's statscmds.c reads them:
//! a statistics object over a table's columns and expressions, kept as pg_statistic_ext holds it
//! and printed as pg_get_statisticsobjdef prints it. What ANALYZE gathers for it is a running
//! server's own.

use super::*;
use crate::catalog::Statistics;

/// The most columns and expressions a statistics object takes, as STATS_MAX_DIMENSIONS.
const MAX_DIMENSIONS: usize = 8;

/// The kinds a CREATE STATISTICS may name, each with its stxkind.
const KINDS: [(&str, char); 3] = [("ndistinct", 'd'), ("dependencies", 'f'), ("mcv", 'm')];

/// One item of a CREATE STATISTICS's ON: a column by its name, or an expression as written.
#[derive(Clone, Debug)]
pub(crate) enum Item {
    Column(String),
    Expr(String),
}

/// A CREATE STATISTICS as written.
#[derive(Clone, Debug)]
pub(crate) struct StatisticsRead {
    name: Option<String>,
    if_not_exists: bool,
    kinds: Option<Vec<String>>,
    items: Vec<Item>,
    table: String,
}

/// What an ALTER STATISTICS does to its object.
#[derive(Clone, Debug)]
pub(crate) enum StatisticsAction {
    Rename(String),
    /// SET STATISTICS: its target as written, none for DEFAULT.
    Target(Option<i64>),
}

/// A syntax error at the token the cursor stands on.
fn syntax_at(c: &Cursor) -> Error {
    match c.peek() {
        Some(t) => Error::coded("42601", format!("syntax error at or near \"{t}\"")),
        None => Error::coded("42601", "syntax error at end of input"),
    }
}

/// The tokens of one ON item: up to the first comma or FROM outside parentheses.
fn item_tokens(c: &mut Cursor) -> Vec<Token> {
    let start = c.i;
    let mut depth = 0;
    while let Some(t) = c.peek() {
        match t {
            Token::LParen | Token::LBracket => depth += 1,
            Token::RParen | Token::RBracket => depth -= 1,
            Token::Comma if depth == 0 => break,
            _ if depth == 0 && c.is("FROM") => break,
            _ => {}
        }
        c.i += 1;
    }
    c.t[start..c.i].to_vec()
}

/// An item as transformStatsStmt reads it: a name alone, or one in parentheses, a column.
fn item_of(tokens: &[Token]) -> Result<Item> {
    let mut inner = tokens;
    while let [Token::LParen, rest @ .., Token::RParen] = inner {
        let mut depth = 0;
        let whole = rest.iter().all(|t| {
            match t {
                Token::LParen => depth += 1,
                Token::RParen => depth -= 1,
                _ => {}
            }
            depth >= 0
        });
        if !whole {
            break;
        }
        inner = rest;
    }
    match inner {
        [] => Err(Error::coded("42601", "syntax error at or near \"FROM\"")),
        [Token::Word(w)] => Ok(Item::Column(folded(w))),
        _ => Ok(Item::Expr(text(inner))),
    }
}

/// CREATE STATISTICS, from after its two words, as 18.6's grammar reads it.
pub(super) fn create_statistics(c: &mut Cursor) -> Result<Form> {
    let if_not_exists = c.kws(&["IF", "NOT", "EXISTS"]);
    let name = match !if_not_exists && (c.is("ON") || c.peek() == Some(&Token::LParen)) {
        true => None,
        false => Some(c.name()?),
    };
    let kinds = match c.peek() == Some(&Token::LParen) {
        true => Some(
            c.items()?
                .iter()
                .map(|k| match k.as_slice() {
                    [Token::Word(w)] => Ok(folded(w)),
                    _ => Err(Error::coded("42601", format!("syntax error at or near \"{}\"", text(k)))),
                })
                .collect::<Result<Vec<_>>>()?,
        ),
        false => None,
    };
    if !c.kw("ON") {
        return Err(syntax_at(c));
    }
    let mut items = Vec::new();
    loop {
        items.push(item_of(&item_tokens(c))?);
        if !c.token(Token::Comma) {
            break;
        }
    }
    if !c.kw("FROM") {
        return Err(syntax_at(c));
    }
    let table = c.name()?;
    if c.token(Token::Comma) {
        return Err(Error::coded(
            "0A000",
            "only a single relation is allowed in CREATE STATISTICS",
        ));
    }
    if !c.done() {
        return Err(syntax_at(c));
    }
    Ok(Form::CreateStatistics(StatisticsRead {
        name,
        if_not_exists,
        kinds,
        items,
        table,
    }))
}

/// ALTER STATISTICS name RENAME TO new, or [IF EXISTS] name SET STATISTICS n | DEFAULT; SET SCHEMA
/// and OWNER TO refused by name.
pub(super) fn alter_statistics(c: &mut Cursor) -> Result<Form> {
    let if_exists = c.kws(&["IF", "EXISTS"]);
    let name = c.name()?;
    let action = if !if_exists && c.kws(&["RENAME", "TO"]) {
        StatisticsAction::Rename(c.ident()?)
    } else if c.kws(&["SET", "STATISTICS"]) {
        match c.kw("DEFAULT") {
            true => StatisticsAction::Target(None),
            false => {
                let minus = c.token(Token::Minus);
                let n = c.integer()?;
                StatisticsAction::Target(Some(if minus { -n } else { n }))
            }
        }
    } else if !if_exists && c.kws(&["SET", "SCHEMA"]) {
        return Err(Error::new(
            "ALTER STATISTICS … SET SCHEMA is refused: a snail is exactly one schema, and its \
             statistics objects lie in it",
        ));
    } else if !if_exists && c.kws(&["OWNER", "TO"]) {
        return Err(Error::new(
            "ALTER STATISTICS … OWNER TO is not read: a role is a running server's own, and a \
             snail has no server",
        ));
    } else {
        return Err(syntax_at(c));
    };
    if !c.done() {
        return Err(syntax_at(c));
    }
    Ok(Form::AlterStatistics {
        name,
        if_exists,
        action,
    })
}

/// DROP STATISTICS [IF EXISTS] name [, …] [CASCADE | RESTRICT].
pub(super) fn drop_statistics(c: &mut Cursor) -> Result<Form> {
    let if_exists = c.kws(&["IF", "EXISTS"]);
    let mut names = vec![c.name()?];
    while c.token(Token::Comma) {
        names.push(c.name()?);
    }
    let cascade = c.kw("CASCADE");
    if !cascade {
        c.kw("RESTRICT");
    }
    if !c.done() {
        return Err(syntax_at(c));
    }
    Ok(Form::DropStatistics {
        names,
        if_exists,
        cascade,
    })
}

/// An expression of a statistics object read over its table, as the parser leaves it.
pub(crate) fn expr_tree(catalog: &Catalog, key: &str, expr: &str) -> Result<crate::deparse::analyze::Node> {
    super::policies::condition_tree(catalog, key, expr)
}

/// The words errdetail_relkind_not_supported gives a relation of kind `kind`.
fn not_supported(kind: char) -> &'static str {
    match kind {
        'v' => "This operation is not supported for views.",
        'S' => "This operation is not supported for sequences.",
        'c' => "This operation is not supported for composite types.",
        'i' | 'I' => "This operation is not supported for indexes.",
        _ => "This operation is not supported for this relation.",
    }
}

impl Draft {
    /// The statistics object of a qualified name, its place.
    fn statistics_at(&self, name: &str) -> Option<usize> {
        self.statistics.iter().position(|x| x.name == name)
    }

    /// A statistics object's name as written, qualified as its schema holds it; refused by name
    /// where that schema is another snail's.
    fn statistics_name(&self, written: &str) -> Result<String> {
        let name = crate::oids::full(written);
        let schema = crate::oids::parts(&name).0;
        if is_beside(schema) || (written.contains('.') && self.own.as_deref().is_some_and(|o| o != schema)) {
            return Err(Error::new(format!(
                "statistics object {written} is refused: it lies in the snail of schema \
                 \"{schema}\", and a snail's DDL reads its own tables"
            )));
        }
        Ok(name)
    }

    /// CREATE STATISTICS, taken or refused as 18.6's CreateStatistics takes it, in its order.
    pub(super) fn statistics_made(&mut self, s: StatisticsRead) -> Result<Vec<String>> {
        if let Some((schema, _)) = s.table.rsplit_once('.') {
            if is_beside(schema) || self.own.as_deref().is_some_and(|o| o != schema) {
                return Err(Error::new(format!(
                    "statistics on {} are refused: it lies in the snail of schema \"{schema}\", \
                     and a snail's DDL reads its own tables",
                    s.table
                )));
            }
        }
        let (key, kind) = self.trigger_relation(&s.table)?;
        if !matches!(kind, 'r' | 'p' | 'm' | 'f') {
            return Err(Error::coded(
                "42809",
                format!(
                    "cannot define statistics for relation \"{}\"\nDETAIL:  {}",
                    bare(&key),
                    not_supported(kind)
                ),
            ));
        }
        let table_schema = crate::oids::parts(&crate::oids::full(&key)).0.to_string();
        let table = self
            .tables
            .iter()
            .find(|t| crate::oids::full(&t.name) == crate::oids::full(&key))
            .cloned()
            .ok_or_else(|| Error::coded("42P01", format!("relation \"{}\" does not exist", s.table)))?;
        let name = match &s.name {
            Some(n) => self.statistics_name(n)?,
            None => {
                let addition: Vec<String> = s
                    .items
                    .iter()
                    .map(|i| match i {
                        Item::Column(c) => c.clone(),
                        Item::Expr(_) => "expr".to_string(),
                    })
                    .collect();
                let taken = |n: &str| self.statistics_at(&format!("{table_schema}.{n}")).is_some();
                let own = choose(bare(&key), Some(&name_addition(&addition)), "stat", &taken);
                format!("{table_schema}.{own}")
            }
        };
        if self.statistics_at(&name).is_some() {
            let own = crate::oids::parts(&name).1;
            if s.if_not_exists {
                return Ok(vec![format!("statistics object \"{own}\" already exists, skipping")]);
            }
            return Err(Error::coded(
                "42710",
                format!("statistics object \"{own}\" already exists"),
            ));
        }
        let catalog = Catalog {
            release: self.release,
            ..self.so_far()
        };
        let mut columns: Vec<usize> = Vec::new();
        let mut exprs: Vec<String> = Vec::new();
        let own = table.own_columns();
        for (n, item) in s.items.iter().enumerate() {
            if n >= MAX_DIMENSIONS {
                return Err(Error::coded(
                    "54011",
                    format!("cannot have more than {MAX_DIMENSIONS} columns in statistics"),
                ));
            }
            match item {
                Item::Column(c) => {
                    let Some(at) = own.iter().position(|x| x.name == *c) else {
                        if crate::oids::SYSTEM_COLUMNS.contains(&c.as_str()) {
                            return Err(Error::coded(
                                "0A000",
                                "statistics creation on system columns is not supported",
                            ));
                        }
                        return Err(Error::coded("42703", format!("column \"{c}\" does not exist")));
                    };
                    if !own[at].ty.ordered() {
                        return Err(Error::coded(
                            "0A000",
                            format!(
                                "column \"{c}\" cannot be used in statistics because its type {} \
                                 has no default btree operator class",
                                own[at].ty.pg_name()
                            ),
                        ));
                    }
                    columns.push(at);
                }
                Item::Expr(e) => {
                    for w in Tokenizer::new(&PostgreSqlDialect {}, e)
                        .tokenize()?
                        .iter()
                        .filter(|t| !matches!(t, Token::Whitespace(_)))
                        .collect::<Vec<_>>()
                        .windows(2)
                    {
                        if let (Token::Word(x), Token::Period) = (w[0], w[1]) {
                            if is_beside(&folded(x)) {
                                return Err(Error::new(format!(
                                    "statistics on {} are refused: an expression names the snail \
                                     of schema \"{}\", and a snail's DDL reads its own tables",
                                    s.table,
                                    folded(x)
                                )));
                            }
                        }
                    }
                    expr_tree(&catalog, &key, e)?;
                    exprs.push(e.clone());
                }
            }
        }
        let mut kinds: Vec<char> = Vec::new();
        if exprs.len() == 1 && columns.is_empty() {
            if s.kinds.is_some() {
                return Err(Error::coded(
                    "0A000",
                    "when building statistics on a single expression, statistics kinds may not \
                     be specified",
                ));
            }
        } else {
            match &s.kinds {
                Some(named) => {
                    for k in named {
                        let Some((_, x)) = KINDS.iter().find(|(w, _)| w == k) else {
                            return Err(Error::coded(
                                "42601",
                                format!("unrecognized statistics kind \"{k}\""),
                            ));
                        };
                        kinds.push(*x);
                    }
                }
                None => kinds.extend(KINDS.iter().map(|(_, x)| *x)),
            }
            if columns.len() + exprs.len() < 2 {
                return Err(Error::coded(
                    "42P17",
                    "extended statistics require at least 2 columns",
                ));
            }
        }
        let mut sorted = columns.clone();
        sorted.sort_unstable();
        if sorted.windows(2).any(|w| w[0] == w[1]) {
            return Err(Error::coded(
                "42701",
                "duplicate column name in statistics definition",
            ));
        }
        let printed: Vec<String> = exprs
            .iter()
            .map(|e| crate::deparse::condition_text(&crate::deparse::cat::Cat::of(&catalog), &key, e))
            .collect::<Result<_>>()?;
        if printed.iter().enumerate().any(|(i, p)| printed[..i].contains(p)) {
            return Err(Error::coded(
                "42701",
                "duplicate expression in statistics definition",
            ));
        }
        let mut stxkind: Vec<char> = KINDS
            .iter()
            .map(|(_, x)| *x)
            .filter(|x| kinds.contains(x))
            .collect();
        if !exprs.is_empty() {
            stxkind.push('e');
        }
        self.statistics.push(Statistics {
            name,
            table: key,
            columns: sorted.iter().map(|&c| own[c].name.clone()).collect(),
            exprs,
            kinds: stxkind,
            target: None,
        });
        Ok(Vec::new())
    }

    /// ALTER STATISTICS: renamed in its schema, keeping its OID, or its target set.
    pub(super) fn statistics_altered(
        &mut self,
        written: &str,
        if_exists: bool,
        action: StatisticsAction,
    ) -> Result<Vec<String>> {
        let name = self.statistics_name(written)?;
        let Some(at) = self.statistics_at(&name) else {
            if if_exists {
                return Ok(vec![format!(
                    "statistics object \"{written}\" does not exist, skipping"
                )]);
            }
            return Err(Error::coded(
                "42704",
                format!("statistics object \"{written}\" does not exist"),
            ));
        };
        match action {
            StatisticsAction::Rename(to) => {
                let schema = crate::oids::parts(&name).0.to_string();
                let new = format!("{schema}.{to}");
                if self.statistics_at(&new).is_some() {
                    return Err(Error::coded(
                        "42710",
                        format!("statistics object \"{to}\" already exists in schema \"{schema}\""),
                    ));
                }
                self.statistics[at].name = new.clone();
                self.renamed
                    .push((crate::oids::Object::StatisticExt(name), crate::oids::Object::StatisticExt(new)));
                Ok(Vec::new())
            }
            StatisticsAction::Target(n) => {
                let mut notices = Vec::new();
                let target = match n {
                    None | Some(-1) => None,
                    Some(n) if n < -1 => {
                        return Err(Error::coded(
                            "22023",
                            format!("statistics target {n} is too low"),
                        ))
                    }
                    Some(n) if n > 10000 => {
                        notices.push("WARNING:  lowering statistics target to 10000".to_string());
                        Some(10000)
                    }
                    Some(n) => Some(n as i16),
                };
                self.statistics[at].target = target;
                Ok(notices)
            }
        }
    }

    /// DROP STATISTICS: each object taken; IF EXISTS passing over one it finds none of.
    pub(super) fn statistics_dropped(
        &mut self,
        names: &[String],
        if_exists: bool,
        cascade: bool,
    ) -> Result<Vec<String>> {
        let mut notices = Vec::new();
        let mut addrs = Vec::new();
        for written in names {
            let name = self.statistics_name(written)?;
            if self.statistics_at(&name).is_none() {
                if if_exists {
                    notices.push(format!(
                        "statistics object \"{written}\" does not exist, skipping"
                    ));
                    continue;
                }
                return Err(Error::coded(
                    "42704",
                    format!("statistics object \"{written}\" does not exist"),
                ));
            }
            let oid = self.oids.of(&crate::oids::Object::StatisticExt(name)).unwrap_or(0);
            addrs.push(crate::deparse::depend::Addr::of(crate::deparse::depend::STATISTIC_EXT, oid));
        }
        if addrs.is_empty() {
            return Ok(notices);
        }
        self.dropping(&addrs, cascade, notices)
    }

    /// A table renamed: its statistics objects with it, their expressions naming it by its new name.
    pub(super) fn statistics_followed(&mut self, from: &str, to: &str, renamed: &crate::pinned::Renamed) {
        for x in &mut self.statistics {
            if x.table == from {
                x.table = to.to_string();
            }
            for e in &mut x.exprs {
                *e = crate::pinned::text_renamed(renamed, e);
            }
        }
    }
}

impl Draft {
    /// A column of `table` renamed: its name in each statistics object that names it.
    pub(super) fn statistics_column_renamed(&mut self, table: &str, from: &str, to: &str) {
        for x in self.statistics.iter_mut().filter(|x| x.table == table) {
            for c in x.columns.iter_mut().filter(|c| *c == from) {
                *c = to.to_string();
            }
        }
    }
}
