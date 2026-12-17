//! CREATE RULE, DROP RULE and ALTER RULE … RENAME TO, read as 18.6 reads them: a rule on a table
//! or a view, its WHERE and its actions read over its relation as `old` and as `new`, kept and
//! printed as pg_rewrite holds it. Its acting is the writes'.

use super::*;
use crate::catalog::Rule;

/// A CREATE RULE as written.
pub(crate) struct RuleRead {
    replace: bool,
    name: String,
    /// pg_rewrite's ev_type: 1 for SELECT, 2 UPDATE, 3 INSERT, 4 DELETE.
    event: char,
    /// Its relation's name, as written.
    table: String,
    qual: Option<String>,
    instead: bool,
    actions: Vec<String>,
}

impl RuleRead {
    /// Its relation's name, as written.
    pub(crate) fn table_written(&self) -> &str {
        &self.table
    }
}

/// A syntax error at the token the cursor stands on.
fn syntax_at(c: &Cursor) -> Error {
    match c.peek() {
        Some(t) => Error::coded("42601", format!("syntax error at or near \"{t}\"")),
        None => Error::coded("42601", "syntax error at end of input"),
    }
}

/// CREATE [OR REPLACE] RULE, from its name on, as 18.6's grammar reads it.
pub(super) fn create_rule(c: &mut Cursor, replace: bool) -> Result<Form> {
    let name = c.ident()?;
    if !c.kw("AS") || !c.kw("ON") {
        return Err(syntax_at(c));
    }
    let event = match () {
        _ if c.kw("SELECT") => '1',
        _ if c.kw("UPDATE") => '2',
        _ if c.kw("INSERT") => '3',
        _ if c.kw("DELETE") => '4',
        _ => return Err(syntax_at(c)),
    };
    if !c.kw("TO") {
        return Err(syntax_at(c));
    }
    let table = c.name()?;
    let qual = match c.kw("WHERE") {
        true => {
            let start = c.i;
            let mut depth = 0;
            while let Some(t) = c.peek() {
                match t {
                    Token::LParen | Token::LBracket => depth += 1,
                    Token::RParen | Token::RBracket => depth -= 1,
                    _ if depth == 0 && c.is("DO") => break,
                    _ => {}
                }
                c.i += 1;
            }
            if c.i == start {
                return Err(syntax_at(c));
            }
            Some(text(&c.t[start..c.i]))
        }
        false => None,
    };
    if !c.kw("DO") {
        return Err(syntax_at(c));
    }
    let instead = c.kw("INSTEAD");
    if !instead {
        c.kw("ALSO");
    }
    let mut actions = Vec::new();
    if c.kw("NOTHING") {
    } else if c.peek() == Some(&Token::LParen) {
        let inside = c.group()?;
        let mut depth = 0;
        let mut start = 0;
        for (k, t) in inside.iter().enumerate() {
            match t {
                Token::LParen => depth += 1,
                Token::RParen => depth -= 1,
                Token::SemiColon if depth == 0 => {
                    if k > start {
                        actions.push(text(&inside[start..k]));
                    }
                    start = k + 1;
                }
                _ => {}
            }
        }
        if inside.len() > start {
            actions.push(text(&inside[start..]));
        }
    } else {
        if c.done() {
            return Err(syntax_at(c));
        }
        actions.push(c.rest());
        c.i = c.t.len();
    }
    if !c.done() {
        return Err(syntax_at(c));
    }
    Ok(Form::CreateRule(RuleRead {
        replace,
        name,
        event,
        table,
        qual,
        instead,
        actions,
    }))
}

/// DROP RULE [IF EXISTS] name ON table [CASCADE | RESTRICT].
pub(super) fn drop_rule(c: &mut Cursor) -> Result<Form> {
    let if_exists = c.kws(&["IF", "EXISTS"]);
    let name = c.ident()?;
    if !c.kw("ON") {
        return Err(syntax_at(c));
    }
    let table = c.name()?;
    let cascade = c.kw("CASCADE");
    if !cascade {
        c.kw("RESTRICT");
    }
    if !c.done() {
        return Err(syntax_at(c));
    }
    Ok(Form::DropRule {
        name,
        table,
        if_exists,
        cascade,
    })
}

/// ALTER RULE name ON table RENAME TO new.
pub(super) fn alter_rule(c: &mut Cursor) -> Result<Form> {
    let name = c.ident()?;
    if !c.kw("ON") {
        return Err(syntax_at(c));
    }
    let table = c.name()?;
    if !c.kws(&["RENAME", "TO"]) {
        return Err(syntax_at(c));
    }
    let to = c.ident()?;
    if !c.done() {
        return Err(syntax_at(c));
    }
    Ok(Form::RenameRule { name, table, to })
}

/// The relation's name as a question writes it, quoted where it must be.
fn written_relation(key: &str) -> String {
    let f = crate::oids::full(key);
    let (s, o) = crate::oids::parts(&f);
    format!("{}.{}", crate::deparse::print::quote(s), crate::deparse::print::quote(o))
}

/// A rule's WHERE and its actions read as transformRuleStmt reads them, over its relation as each
/// of `seen` (`old`, `new`): the level holding them, its one target the WHERE (or `true`), and
/// each action's query a level below it.
fn queries_over(
    catalog: &Catalog,
    key: &str,
    qual: Option<&str>,
    actions: &[String],
    seen: &[&str],
) -> Result<(crate::deparse::query::Query, Vec<crate::deparse::query::Query>)> {
    let rel = written_relation(key);
    let from: Vec<String> = seen.iter().map(|a| format!("{rel} AS {a}")).collect();
    let sql = format!("SELECT ({}) FROM {}", qual.unwrap_or("true"), from.join(", "));
    let parsed = crate::read::image::parse_sql(&sql)?;
    let [sqlparser::ast::Statement::Query(level)] = parsed.as_slice() else {
        return Err(Error::new(format!("WHERE {} is no expression", qual.unwrap_or("true"))));
    };
    let level = crate::grammar::query(level);
    let mut statements = Vec::new();
    for a in actions {
        let parsed = crate::read::image::parse_sql(a)?;
        let [st] = parsed.as_slice() else {
            return Err(Error::new(format!("a rule's action {a} is no one statement")));
        };
        statements.push(match st {
            sqlparser::ast::Statement::Query(q) => {
                sqlparser::ast::Statement::Query(Box::new(crate::grammar::query(q)))
            }
            other => other.clone(),
        });
    }
    let cat = crate::deparse::cat::Cat::of(catalog);
    crate::deparse::query::under_level(&cat, &level, &statements)
}

/// A rule's WHERE and its actions read over its relation as `old` and as `new`.
pub(crate) fn queries(
    catalog: &Catalog,
    r: &Rule,
) -> Result<(crate::deparse::query::Query, Vec<crate::deparse::query::Query>)> {
    queries_over(catalog, &r.table, r.qual.as_deref(), &r.actions, &["old", "new"])
}

/// What a rule names, as pg_depend records it: its actions' objects, then its WHERE's.
pub(crate) fn depends(catalog: &Catalog, r: &Rule) -> Result<Vec<crate::deparse::depend::Addr>> {
    let (level, actions) = queries(catalog, r)?;
    let cat = crate::deparse::cat::Cat::of(catalog);
    let mut out = crate::deparse::depend::of_rule(&cat, &level, &actions);
    if r.qual.is_some() {
        if let Some(t) = level.targets.first() {
            out.extend(crate::deparse::depend::of_level_expr(&cat, &level, &t.expr));
        }
    }
    Ok(out)
}

impl Draft {
    /// A rule's action with each relation it names along the search path written with the schema
    /// it was found in, as 18.6 binds an action's relations when the rule is made.
    pub(super) fn action_bound(&self, action: &str) -> Result<String> {
        let mut parsed = crate::read::image::parse_sql(action)?;
        let mut changed = false;
        let _ = sqlparser::ast::visit_relations_mut(&mut parsed, |n| {
            if n.0.len() == 1 {
                let written = n.to_string();
                let key = self.relation_key(&written);
                if key != written && key.contains('.') {
                    let part = |p: &str| match p.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
                        && !p.starts_with(|c: char| c.is_ascii_digit())
                    {
                        true => sqlparser::ast::Ident::new(p),
                        false => sqlparser::ast::Ident::with_quote('"', p),
                    };
                    let (schema, name) = key.rsplit_once('.').unwrap_or_default();
                    *n = sqlparser::ast::ObjectName::from(vec![part(schema), part(name)]);
                    changed = true;
                }
            }
            std::ops::ControlFlow::<()>::Continue(())
        });
        Ok(match changed {
            true => parsed.iter().map(crate::read::image::written).collect::<Vec<_>>().join("; "),
            false => action.to_string(),
        })
    }

    /// The rule a relation holds by a name, its place.
    fn rule_at(&self, key: &str, name: &str) -> Option<usize> {
        self.rules.iter().position(|x| x.table == key && x.name == name)
    }

    /// CREATE RULE, as 18.6's transformRuleStmt and DefineQueryRewrite take it: checked in their
    /// order, then kept.
    pub(super) fn rule_made(&mut self, r: RuleRead) -> Result<Vec<String>> {
        if let Some((schema, _)) = r.table.rsplit_once('.') {
            if is_beside(schema) || self.own.as_deref().is_some_and(|o| o != schema) {
                return Err(Error::new(format!(
                    "a rule on {} is refused: it lies in the snail of schema \"{schema}\", and a \
                     snail's DDL reads its own tables",
                    r.table
                )));
            }
        }
        let (key, kind) = self.trigger_relation(&r.table)?;
        let rel = bare(&key).to_string();
        // Each relation its actions name, bound as the search path finds it as the rule is made.
        let mut r = r;
        r.actions = r.actions.iter().map(|a| self.action_bound(a)).collect::<Result<_>>()?;
        if kind == 'm' {
            return Err(Error::coded("0A000", "rules on materialized views are not supported"));
        }
        // Another snail's relation an action names.
        for a in &r.actions {
            let tokens = crate::read::image::read_plain(a)?;
            let solid: Vec<&Token> = tokens.iter().filter(|t| !matches!(t, Token::Whitespace(_))).collect();
            for w in solid.windows(3) {
                if let (Token::Word(s), Token::Period, Token::Word(_)) = (w[0], w[1], w[2]) {
                    let schema = folded(s);
                    if is_beside(&schema) {
                        return Err(Error::new(format!(
                            "a rule on {} is refused: its action names the snail of schema \
                             \"{schema}\", and a snail's DDL reads its own tables",
                            r.table
                        )));
                    }
                }
            }
        }
        let catalog = Catalog {
            release: self.release,
            ..self.so_far()
        };
        let (_, actions) = queries_over(&catalog, &key, r.qual.as_deref(), &r.actions, &["old", "new"])?;
        // The WHERE sees only the rows the event has.
        let visible: &[&str] = match r.event {
            '3' => &["new"],
            '4' => &["old"],
            _ => &["old", "new"],
        };
        if visible.len() == 1 {
            // The row the event lacks is in the range table, out of the WHERE's reach.
            if queries_over(&catalog, &key, r.qual.as_deref(), &[], visible).is_err() {
                let lacking = if visible[0] == "new" { "old" } else { "new" };
                return Err(Error::coded(
                    "42P01",
                    format!(
                        "invalid reference to FROM-clause entry for table \"{lacking}\"\nDETAIL:  \
                         There is an entry for table \"{lacking}\", but it cannot be referenced \
                         from this part of the query."
                    ),
                ));
            }
            if queries_over(&catalog, &key, r.qual.as_deref(), &r.actions, visible).is_err() {
                let (event, used) = match r.event {
                    '3' => ("INSERT", "OLD"),
                    _ => ("DELETE", "NEW"),
                };
                return Err(Error::coded("42P17", format!("ON {event} rule cannot use {used}")));
            }
        }
        if !matches!(kind, 'r' | 'p' | 'v') {
            return Err(Error::coded(
                "42809",
                format!(
                    "relation \"{rel}\" cannot have rules\nDETAIL:  This operation is not \
                     supported for {}.",
                    triggers::kind_words(kind)
                ),
            ));
        }
        for a in &r.actions {
            let parsed = crate::read::image::parse_sql(a)?;
            use sqlparser::ast::{FromTable, Statement as S, TableFactor, TableObject};
            let target = match parsed.first() {
                Some(S::Insert(i)) => match &i.table {
                    TableObject::TableName(n) => Some(n.to_string()),
                    _ => None,
                },
                Some(S::Update(u)) => match &u.table.relation {
                    TableFactor::Table { name, .. } => Some(name.to_string()),
                    _ => None,
                },
                Some(S::Delete(d)) => match &d.from {
                    FromTable::WithFromKeyword(f) | FromTable::WithoutKeyword(f) => match f.first().map(|t| &t.relation) {
                        Some(TableFactor::Table { name, .. }) => Some(name.to_string()),
                        _ => None,
                    },
                },
                _ => None,
            };
            match target.map(|t| t.to_lowercase()).as_deref() {
                Some("old") => {
                    return Err(Error::coded(
                        "0A000",
                        "rule actions on OLD are not implemented\nHINT:  Use views or triggers instead.",
                    ))
                }
                Some("new") => {
                    return Err(Error::coded(
                        "0A000",
                        "rule actions on NEW are not implemented\nHINT:  Use triggers instead.",
                    ))
                }
                _ => {}
            }
        }
        if r.event == '1' {
            if kind == 'v' {
                return Err(Error::new(format!(
                    "CREATE RULE {} AS ON SELECT TO {}: a view's question is its own ON SELECT \
                     rule, which CREATE VIEW makes",
                    r.name, r.table
                )));
            }
            return Err(Error::coded(
                "42809",
                format!(
                    "relation \"{rel}\" cannot have ON SELECT rules\nDETAIL:  This operation is \
                     not supported for {}.",
                    match kind {
                        'p' => "partitioned tables",
                        _ => "tables",
                    }
                ),
            ));
        }
        let returning: Vec<&crate::deparse::query::Query> =
            actions.iter().filter(|q| q.write.is_some() && !q.targets.is_empty()).collect();
        if returning.len() > 1 {
            return Err(Error::coded("0A000", "cannot have multiple RETURNING lists in a rule"));
        }
        if let Some(q) = returning.first() {
            if r.qual.is_some() {
                return Err(Error::coded("0A000", "RETURNING lists are not supported in conditional rules"));
            }
            if !r.instead {
                return Err(Error::coded("0A000", "RETURNING lists are not supported in non-INSTEAD rules"));
            }
            self.rule_returning(&catalog, &key, q)?;
        }
        if r.name == "_RETURN" {
            return Err(Error::coded(
                "42P17",
                format!("non-view rule for \"{rel}\" must not be named \"_RETURN\""),
            ));
        }
        let made = Rule {
            name: r.name.clone(),
            table: key.clone(),
            event: r.event,
            instead: r.instead,
            qual: r.qual,
            actions: r.actions,
            enabled: 'O',
        };
        match self.rule_at(&key, &r.name) {
            Some(_) if !r.replace => Err(Error::coded(
                "42710",
                format!("rule \"{}\" for relation \"{rel}\" already exists", r.name),
            )),
            Some(at) => {
                self.rules[at] = made;
                Ok(Vec::new())
            }
            None => {
                self.rules.push(made);
                Ok(Vec::new())
            }
        }
    }

    /// checkRuleResultList over a RETURNING list: an entry for each column of the relation, each
    /// of its column's type.
    fn rule_returning(&self, catalog: &Catalog, key: &str, q: &crate::deparse::query::Query) -> Result<()> {
        let cat = crate::deparse::cat::Cat::of(catalog);
        let sql = format!("SELECT * FROM {}", written_relation(key));
        let parsed = crate::read::image::parse_sql(&sql)?;
        let [sqlparser::ast::Statement::Query(star)] = parsed.as_slice() else {
            return Ok(());
        };
        let star = crate::deparse::query::analyze(&cat, &crate::grammar::query(star), None, true)?;
        let columns: Vec<(String, u32)> = star.targets.iter().map(|t| (t.name.clone().unwrap_or_default(), t.expr.ty())).collect();
        let entries: Vec<u32> = q.targets.iter().filter(|t| !t.junk).map(|t| t.expr.ty()).collect();
        for (i, ty) in entries.iter().enumerate() {
            let Some((name, column)) = columns.get(i) else {
                return Err(Error::coded("42P17", "RETURNING list has too many entries"));
            };
            if ty != column {
                return Err(Error::coded(
                    "42P17",
                    format!(
                        "RETURNING list's entry {} has different type from column \"{name}\"\n\
                         DETAIL:  RETURNING list entry has type {}, but column has type {}.",
                        i + 1,
                        crate::deparse::print::format_type_be(&cat, *ty),
                        crate::deparse::print::format_type_be(&cat, *column)
                    ),
                ));
            }
        }
        if entries.len() != columns.len() {
            return Err(Error::coded("42P17", "RETURNING list has too few entries"));
        }
        Ok(())
    }

    /// DROP RULE: the rule and what depends on it, taken as 18.6's dependencies take them; IF
    /// EXISTS passing over a relation or a rule it finds none of.
    pub(super) fn rule_dropped(
        &mut self,
        name: &str,
        table: &str,
        if_exists: bool,
        cascade: bool,
    ) -> Result<Vec<String>> {
        let key = self.relation_key(table);
        if self.trigger_relation_kind(&key).is_none() && if_exists {
            return Ok(vec![format!("relation \"{table}\" does not exist, skipping")]);
        }
        let (key, _) = self.trigger_relation(table)?;
        if self.rule_at(&key, name).is_none() {
            if if_exists {
                return Ok(vec![format!(
                    "rule \"{name}\" for relation \"{table}\" does not exist, skipping"
                )]);
            }
            return Err(Error::coded(
                "42704",
                format!("rule \"{name}\" for relation \"{}\" does not exist", bare(&key)),
            ));
        }
        let object = crate::oids::Object::Rewrite(crate::oids::full(&key), name.to_string());
        let oid = self.oids.of(&object).unwrap_or(0);
        let addr = crate::deparse::depend::Addr::of(crate::deparse::depend::REWRITE, oid);
        self.dropping(&[addr], cascade, Vec::new())
    }

    /// ALTER RULE … RENAME TO: the rule renamed, keeping its OID; refused in 18.6's words where
    /// the relation holds none of the name, or holds the new one.
    pub(super) fn rule_renamed(&mut self, name: &str, table: &str, to: &str) -> Result<Vec<String>> {
        use crate::oids::{full, Object as O};
        let (key, _) = self.trigger_relation(table)?;
        let rel = bare(&key).to_string();
        if name == "_RETURN" && self.views.iter().any(|v| v.name == key) {
            return Err(Error::coded("42P17", "renaming an ON SELECT rule is not allowed"));
        }
        let Some(at) = self.rule_at(&key, name) else {
            return Err(Error::coded(
                "42704",
                format!("rule \"{name}\" for relation \"{rel}\" does not exist"),
            ));
        };
        if self.rule_at(&key, to).is_some() {
            return Err(Error::coded(
                "42710",
                format!("rule \"{to}\" for relation \"{rel}\" already exists"),
            ));
        }
        if to == "_RETURN" {
            return Err(Error::coded(
                "42P17",
                format!("non-view rule for \"{rel}\" must not be named \"_RETURN\""),
            ));
        }
        self.rules[at].name = to.to_string();
        self.renamed.push((
            O::Rewrite(full(&key), name.to_string()),
            O::Rewrite(full(&key), to.to_string()),
        ));
        Ok(Vec::new())
    }

    /// ALTER TABLE … ENABLE [REPLICA | ALWAYS] RULE and DISABLE RULE: the rule's ev_enabled set as
    /// 18.6's EnableDisableRule sets it.
    pub(super) fn rule_enabled(&mut self, key: &str, name: &str, to: char) -> Result<()> {
        let Some(at) = self.rule_at(key, name) else {
            return Err(Error::coded(
                "42704",
                format!("rule \"{name}\" for table \"{}\" does not exist", bare(key)),
            ));
        };
        self.rules[at].enabled = to;
        Ok(())
    }

    /// A relation renamed: its rules with it, and every rule's WHERE and actions naming it
    /// under the new name.
    pub(super) fn rules_followed(&mut self, from: &str, to: &str, renamed: &crate::pinned::Renamed) {
        for x in &mut self.rules {
            if x.table == from {
                x.table = to.to_string();
            }
            if let Some(q) = x.qual.as_mut() {
                *q = crate::pinned::text_renamed(renamed, q);
            }
            for a in &mut x.actions {
                *a = crate::pinned::text_renamed(renamed, a);
            }
        }
    }
}

thread_local! {
    /// The session's role as a write meets its rules (whether `session_replication_role` is
    /// `replica`), and whether the write in hand is one its rules were already applied to.
    static RULING: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((false, false)) };
}

/// The session's role and whether the write's rules are applied, held while a write runs.
pub(crate) struct Ruling((bool, bool));

pub(crate) fn ruling(replica: bool, applied: bool) -> Ruling {
    Ruling(RULING.with(|r| r.replace((replica, applied))))
}

impl Drop for Ruling {
    fn drop(&mut self) {
        RULING.with(|r| r.set(self.0));
    }
}

/// Whether a rule acts under the session's role, as pg_rewrite's ev_enabled says: `O` under origin
/// and local, `R` under replica, `A` always, `D` never.
pub(crate) fn acts(enabled: char, replica: bool) -> bool {
    match enabled {
        'O' => !replica,
        'R' => replica,
        'A' => true,
        _ => false,
    }
}

/// A write a rule acts on that reaches the reader whole, refused by name: INSERT, UPDATE or DELETE
/// of a relation holding a rule on that event that acts under the session's role, where the write
/// is not one whose rules were applied.
pub(crate) fn acting(sql: &str, catalog: &Catalog) -> Option<Error> {
    let (replica, applied) = RULING.with(|r| r.get());
    if catalog.rules.is_empty() || applied {
        return None;
    }
    let tokens = crate::read::image::read_plain(sql).ok()?;
    let mut c = Cursor::new(&tokens);
    let (event, word) = match () {
        _ if c.kws(&["INSERT", "INTO"]) => ('3', "INSERT"),
        _ if c.kw("UPDATE") => ('2', "UPDATE"),
        _ if c.kws(&["DELETE", "FROM"]) => ('4', "DELETE"),
        _ => return None,
    };
    c.kw("ONLY");
    let name = c.name().ok()?;
    let key = catalog.relation_key(&name)?;
    let r = catalog
        .rules
        .iter()
        .find(|r| r.table == key && r.event == event && acts(r.enabled, replica))?;
    Some(Error::new(format!(
        "{word} on {name} is refused: rule \"{}\" on it acts on the write, and the snail does not \
         run a rule's actions",
        r.name
    )))
}

/// A routine's body rewritten by its rules as 18.6 rewrites it when the routine is made, under the
/// session's role, its statements in order: each statement's rules read as a write's are, and
/// each write rewritten by the rules acting on it and on each action's relation in turn; then, of a
/// routine returning `returns`, the last statement's: where an unconditional INSTEAD rule takes
/// the write's place, the last query of the write's kind an INSTEAD rule made returns for it, and
/// only where it returns.
pub(crate) fn body_rewritten(
    catalog: &Catalog,
    statements: &[&str],
    returns: Option<ColumnType>,
) -> Result<()> {
    let (replica, _) = RULING.with(|r| r.get());
    for (i, text) in statements.iter().enumerate() {
        crate::read::rules_checked(catalog, text, replica)?;
        let Some(st) = crate::read::image::parse_sql(text).ok().and_then(|mut p| p.pop()) else {
            continue;
        };
        let Some((event, _)) = write_of(catalog, &st) else {
            continue;
        };
        let queries = rewritten(catalog, &st, Source::Original, returned(&st), replica, &mut Vec::new())?;
        let (Some(t), true) = (returns, i + 1 == statements.len()) else {
            continue;
        };
        if queries.iter().any(|q| q.1 == Source::Original) {
            continue;
        }
        let tagged = queries.iter().filter(|q| q.0 == event && q.1 == Source::Instead).last();
        if !tagged.is_some_and(|q| q.2) {
            return Err(Error::coded(
                "42P13",
                format!(
                    "return type mismatch in function declared to return {}\nDETAIL:  Function's \
                     final statement must be SELECT or INSERT/UPDATE/DELETE/MERGE RETURNING.",
                    crate::regs::type_shown(t)
                ),
            ));
        }
    }
    Ok(())
}

/// Where a query a write is rewritten to came from, as 18.6's querySource tells: the write itself,
/// an INSTEAD rule's action, or another rule's.
#[derive(Clone, Copy, PartialEq)]
enum Source {
    Original,
    Instead,
    Also,
}

/// The queries a write comes to once the rules acting on it under the session's role have
/// rewritten it, and those acting on each action's relation the action, in 18.6's order: each its
/// event, where it came from, and whether it returns rows. A write returning rows that an INSTEAD
/// rule acts on, with no unconditional INSTEAD action returning, is refused.
fn rewritten(
    catalog: &Catalog,
    st: &Statement,
    source: Source,
    returning: bool,
    replica: bool,
    chain: &mut Vec<(char, String)>,
) -> Result<Vec<(char, Source, bool)>> {
    let Some((event, key)) = write_of(catalog, st) else {
        return Ok(vec![('1', source, false)]);
    };
    let mut rules: Vec<&Rule> = (catalog.rules.iter())
        .filter(|r| r.table == key && r.event == event && acts(r.enabled, replica))
        .collect();
    if rules.is_empty() || chain.contains(&(event, key.clone())) {
        return Ok(vec![(event, source, returning)]);
    }
    rules.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
    let actions = |r: &Rule| -> Vec<Statement> {
        (r.actions.iter())
            .filter_map(|a| crate::read::image::parse_sql(a).ok()?.pop())
            .collect()
    };
    let unconditional = |r: &Rule| r.instead && r.qual.is_none();
    let through = (rules.iter().filter(|r| unconditional(r)))
        .flat_map(|r| actions(r))
        .any(|a| returned(&a));
    if returning && rules.iter().any(|r| r.instead) && !through {
        let word = match event {
            '3' => "INSERT",
            '2' => "UPDATE",
            _ => "DELETE",
        };
        let name = key.rsplit_once('.').map_or(key.as_str(), |(_, n)| n);
        return Err(Error::coded(
            "0A000",
            format!(
                "cannot perform {word} RETURNING on relation \"{name}\"\nHINT:  You need an \
                 unconditional ON {word} DO INSTEAD rule with a RETURNING clause."
            ),
        ));
    }
    chain.push((event, key));
    let mut queries = Vec::new();
    for r in &rules {
        let from = match r.instead {
            true => Source::Instead,
            false => Source::Also,
        };
        for a in actions(r) {
            queries.extend(rewritten(catalog, &a, from, returning && returned(&a), replica, chain)?);
        }
    }
    chain.pop();
    // The write itself, where no unconditional INSTEAD rule takes its place: first for an INSERT,
    // last otherwise.
    if !rules.iter().any(|r| unconditional(r)) {
        match event {
            '3' => queries.insert(0, (event, source, returning)),
            _ => queries.push((event, source, returning)),
        }
    }
    Ok(queries)
}

/// The event a write is, as pg_rewrite's ev_type names it, and its relation's key.
fn write_of(catalog: &Catalog, st: &Statement) -> Option<(char, String)> {
    use sqlparser::ast::{FromTable, TableFactor, TableObject};
    let (event, written) = match st {
        Statement::Insert(i) => match &i.table {
            TableObject::TableName(n) => ('3', n.to_string()),
            _ => return None,
        },
        Statement::Update(u) => match &u.table.relation {
            TableFactor::Table { name, .. } => ('2', name.to_string()),
            _ => return None,
        },
        Statement::Delete(d) => match &d.from {
            FromTable::WithFromKeyword(t) | FromTable::WithoutKeyword(t) => {
                match t.first().map(|t| &t.relation) {
                    Some(TableFactor::Table { name, .. }) => ('4', name.to_string()),
                    _ => return None,
                }
            }
        },
        _ => return None,
    };
    Some((event, catalog.relation_key(&written)?))
}

/// Whether a write returns rows.
fn returned(st: &Statement) -> bool {
    match st {
        Statement::Insert(i) => i.returning.is_some(),
        Statement::Update(u) => u.returning.is_some(),
        Statement::Delete(d) => d.returning.is_some(),
        _ => false,
    }
}
