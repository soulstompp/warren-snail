//! CREATE TRIGGER, DROP TRIGGER and ALTER TRIGGER … RENAME TO, read as 18.6 reads them: a trigger
//! over one of PostgreSQL's built-in trigger functions made on a table or a view, a partitioned
//! table's row triggers cloned onto each of its partitions; a trigger over any other function
//! refused by name. Their firing is the writes'.

use super::*;


/// The built-in trigger functions a user attaches, which the snail runs.
pub(crate) const FUNCTIONS: [&str; 3] = [
    "suppress_redundant_updates_trigger",
    "tsvector_update_trigger",
    "tsvector_update_trigger_column",
];

/// pg_trigger.tgtype's bits, as trigger.h numbers them.
pub(crate) const ROW: u16 = 1;
pub(crate) const BEFORE: u16 = 2;
pub(crate) const INSERT: u16 = 4;
pub(crate) const DELETE: u16 = 8;
pub(crate) const UPDATE: u16 = 16;
pub(crate) const TRUNCATE: u16 = 32;
pub(crate) const INSTEAD: u16 = 64;

/// A CREATE TRIGGER as written.
pub(crate) struct TriggerRead {
    replace: bool,
    name: String,
    tgtype: u16,
    columns: Vec<String>,
    /// Its relation's name, as written.
    table: String,
    /// REFERENCING's items: OLD or NEW, TABLE or ROW, and the name.
    referencing: Vec<(bool, bool, String)>,
    when: Option<String>,
    /// Its function's name, as written.
    function: String,
    args: Vec<String>,
    /// CREATE CONSTRAINT TRIGGER's DEFERRABLE, INITIALLY DEFERRED and FROM, FROM's relation as
    /// written.
    constraint: Option<(bool, bool, Option<String>)>,
}

impl TriggerRead {
    /// Its relation's name, as written.
    pub(crate) fn table_written(&self) -> &str {
        &self.table
    }

    /// CREATE CONSTRAINT TRIGGER's FROM relation, as written.
    pub(crate) fn from_written(&self) -> Option<&str> {
        self.constraint.as_ref()?.2.as_deref()
    }
}

/// A syntax error at the token the cursor stands on.
fn syntax_at(c: &Cursor) -> Error {
    match c.peek() {
        Some(t) => Error::coded("42601", format!("syntax error at or near \"{t}\"")),
        None => Error::coded("42601", "syntax error at end of input"),
    }
}

/// CREATE [OR REPLACE] [CONSTRAINT] TRIGGER, from its name on, as 18.6's grammar reads it: a
/// constraint trigger AFTER and FOR EACH ROW only, with FROM and its constraint's attributes and
/// no REFERENCING, never replaced.
pub(super) fn create_trigger(c: &mut Cursor, replace: bool, constraint: bool) -> Result<Form> {
    let name = c.ident()?;
    if c.peek() == Some(&Token::Period) {
        return Err(syntax_at(c));
    }
    let timing = if !constraint && c.kw("BEFORE") {
        BEFORE
    } else if c.kw("AFTER") {
        0
    } else if !constraint && c.kws(&["INSTEAD", "OF"]) {
        INSTEAD
    } else {
        return Err(syntax_at(c));
    };
    let mut tgtype = timing;
    let mut columns = Vec::new();
    loop {
        let event = if c.kw("INSERT") {
            INSERT
        } else if c.kw("DELETE") {
            DELETE
        } else if c.kw("TRUNCATE") {
            TRUNCATE
        } else if c.kw("UPDATE") {
            if c.kw("OF") {
                loop {
                    columns.push(c.ident()?);
                    if !c.token(Token::Comma) {
                        break;
                    }
                }
            }
            UPDATE
        } else {
            return Err(syntax_at(c));
        };
        if tgtype & event != 0 {
            let at = match c.peek() {
                Some(t) => format!("at or near \"{t}\""),
                None => "at end of input".to_string(),
            };
            return Err(Error::coded(
                "42601",
                format!("duplicate trigger events specified {at}"),
            ));
        }
        tgtype |= event;
        if !c.kw("OR") {
            break;
        }
    }
    if !c.kw("ON") {
        return Err(syntax_at(c));
    }
    let table = c.name()?;
    let mut referencing = Vec::new();
    let mut attributes = None;
    if constraint {
        let from = match c.kw("FROM") {
            true => Some(c.name()?),
            false => None,
        };
        let (cas, deferred) = constraint_attributes(c)?;
        if !c.kws(&["FOR", "EACH", "ROW"]) {
            if c.kw("FOR") {
                c.kw("EACH");
            }
            return Err(syntax_at(c));
        }
        tgtype |= ROW;
        attributes = Some((cas, deferred, from));
    } else if c.kw("REFERENCING") {
        loop {
            let old = if c.kw("OLD") {
                true
            } else if c.kw("NEW") {
                false
            } else {
                break;
            };
            let table = if c.kw("TABLE") {
                true
            } else if c.kw("ROW") {
                false
            } else {
                return Err(syntax_at(c));
            };
            c.kw("AS");
            referencing.push((old, table, c.ident()?));
        }
        if referencing.is_empty() {
            return Err(syntax_at(c));
        }
    }
    if !constraint && c.kw("FOR") {
        c.kw("EACH");
        if c.kw("ROW") {
            tgtype |= ROW;
        } else if !c.kw("STATEMENT") {
            return Err(syntax_at(c));
        }
    }
    let when = match c.kw("WHEN") {
        true => {
            if c.peek() != Some(&Token::LParen) {
                return Err(syntax_at(c));
            }
            Some(text(&c.group()?))
        }
        false => None,
    };
    if !c.kw("EXECUTE") || !(c.kw("FUNCTION") || c.kw("PROCEDURE")) {
        return Err(syntax_at(c));
    }
    let function = c.name()?;
    if c.peek() != Some(&Token::LParen) {
        return Err(syntax_at(c));
    }
    let inside = c.group()?;
    let mut a = Cursor::new(&inside);
    let mut args = Vec::new();
    while !a.done() {
        let arg = match a.peek() {
            Some(Token::Number(n, _)) => match n.parse::<i32>() {
                Ok(i) if !n.contains(['.', 'e', 'E']) => i.to_string(),
                _ => n.clone(),
            },
            Some(Token::SingleQuotedString(s)) | Some(Token::EscapedStringLiteral(s)) => s.clone(),
            Some(Token::Word(w)) => folded(w),
            _ => return Err(syntax_at(&a)),
        };
        a.i += 1;
        args.push(arg);
        if !a.done() && !a.token(Token::Comma) {
            return Err(syntax_at(&a));
        }
    }
    if !c.done() {
        return Err(syntax_at(c));
    }
    let constraint = match attributes {
        Some((cas, deferred, from)) => {
            if replace {
                return Err(Error::coded("0A000", "CREATE OR REPLACE CONSTRAINT TRIGGER is not supported"));
            }
            let refused = [
                (cas.not_valid, "NOT VALID"),
                (cas.no_inherit, "NO INHERIT"),
                (cas.enforced == Some(false), "NOT ENFORCED"),
                (cas.enforced == Some(true), "ENFORCED"),
            ];
            if let Some((_, what)) = refused.into_iter().find(|(r, _)| *r) {
                return Err(Error::coded("0A000", format!("TRIGGER constraints cannot be marked {what}")));
            }
            Some((cas.deferrable == Some(true) || deferred, deferred, from))
        }
        None => None,
    };
    Ok(Form::CreateTrigger(TriggerRead {
        replace,
        name,
        tgtype,
        columns,
        table,
        referencing,
        when,
        function,
        args,
        constraint,
    }))
}

/// A constraint's attributes as written, INITIALLY DEFERRED apart.
struct Attributes {
    deferrable: Option<bool>,
    enforced: Option<bool>,
    not_valid: bool,
    no_inherit: bool,
}

/// A constraint's attributes as ConstraintAttributeSpec reads them, each conflict refused where
/// it is met; whether it is INITIALLY DEFERRED beside them.
fn constraint_attributes(c: &mut Cursor) -> Result<(Attributes, bool)> {
    let mut a = Attributes {
        deferrable: None,
        enforced: None,
        not_valid: false,
        no_inherit: false,
    };
    let mut initially: Option<bool> = None;
    let conflict = || Error::coded("42601", "conflicting constraint properties");
    loop {
        let (slot, value) = if c.kws(&["NOT", "DEFERRABLE"]) {
            (&mut a.deferrable, false)
        } else if c.kw("DEFERRABLE") {
            (&mut a.deferrable, true)
        } else if c.kws(&["INITIALLY", "DEFERRED"]) {
            (&mut initially, true)
        } else if c.kws(&["INITIALLY", "IMMEDIATE"]) {
            (&mut initially, false)
        } else if c.kws(&["NOT", "ENFORCED"]) {
            (&mut a.enforced, false)
        } else if c.kw("ENFORCED") {
            (&mut a.enforced, true)
        } else if c.kws(&["NOT", "VALID"]) {
            a.not_valid = true;
            continue;
        } else if c.kws(&["NO", "INHERIT"]) {
            a.no_inherit = true;
            continue;
        } else {
            break;
        };
        let other = slot.is_some_and(|s| s != value);
        *slot = Some(value);
        if a.deferrable == Some(false) && initially == Some(true) {
            return Err(Error::coded(
                "42601",
                "constraint declared INITIALLY DEFERRED must be DEFERRABLE",
            ));
        }
        if other {
            return Err(conflict());
        }
    }
    Ok((a, initially == Some(true)))
}

/// DROP TRIGGER [IF EXISTS] name ON table [CASCADE | RESTRICT].
pub(super) fn drop_trigger(c: &mut Cursor) -> Result<Form> {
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
    Ok(Form::DropTrigger {
        name,
        table,
        if_exists,
        cascade,
    })
}

/// ALTER TRIGGER name ON table RENAME TO new; the extension's forms refused by name.
pub(super) fn alter_trigger(c: &mut Cursor) -> Result<Form> {
    let name = c.ident()?;
    if !c.kw("ON") {
        return Err(syntax_at(c));
    }
    let table = c.name()?;
    if c.kws(&["RENAME", "TO"]) {
        let to = c.ident()?;
        if !c.done() {
            return Err(syntax_at(c));
        }
        return Ok(Form::RenameTrigger { name, table, to });
    }
    if c.is("DEPENDS") || c.is("NO") {
        return Err(Error::new(format!(
            "ALTER TRIGGER {name} ON {table} {}: an extension is written in C, which a snail does \
             not run, so nothing depends on one",
            c.rest()
        )));
    }
    Err(syntax_at(c))
}

/// The words errdetail_relkind_not_supported gives a kind of relation.
pub(super) fn kind_words(kind: char) -> &'static str {
    match kind {
        'S' => "sequences",
        'm' => "materialized views",
        'c' => "composite types",
        'i' => "indexes",
        _ => "this kind of relation",
    }
}

impl Draft {
    /// The kind of relation a key names, as pg_class's relkind gives it, a partitioned table `p`.
    pub(super) fn trigger_relation_kind(&self, key: &str) -> Option<char> {
        if self.table(key).is_some() {
            if self.materialized.iter().any(|m| m.view.name == key) {
                return Some('m');
            }
            return Some(match self.hierarchy.partitioned(key) {
                Some(_) => 'p',
                None => 'r',
            });
        }
        let f = crate::oids::full(key);
        self.relation_kind(schema_of(&f), bare(&f))
    }

    /// The relation a trigger statement names, as 18.6 opens it: its key and its kind; refused in
    /// 18.6's words where it is none, an index, or PostgreSQL's own.
    pub(super) fn trigger_relation(&self, written: &str) -> Result<(String, char)> {
        let key = self.relation_key(written);
        match self.trigger_relation_kind(&key) {
            Some('i') => Err(Error::coded(
                "42809",
                format!(
                    "cannot open relation \"{}\"\nDETAIL:  This operation is not supported for \
                     indexes.",
                    bare(&key)
                ),
            )),
            Some(k) => Ok((key, k)),
            None if crate::pgcatalog::table_named(written).is_some() => Err(Error::coded(
                "42501",
                format!("permission denied: \"{}\" is a system catalog", bare(written)),
            )),
            None => {
                if let Some((schema, _)) = written.rsplit_once('.') {
                    if is_beside(schema) || self.own.as_deref().is_some_and(|o| o != schema) {
                        return Err(Error::new(format!(
                            "a trigger on {written} is refused: it lies in the snail of schema \
                             \"{schema}\", and a snail's DDL reads its own tables"
                        )));
                    }
                }
                Err(Error::coded("42P01", format!("relation \"{written}\" does not exist")))
            }
        }
    }

    /// FROM's relation of a constraint trigger, as 18.6 opens it: any relation of the schema's,
    /// refused in 18.6's words where it is none.
    fn constraint_relation(&self, written: &str) -> Result<String> {
        let key = self.relation_key(written);
        match self.trigger_relation_kind(&key) {
            Some(_) => Ok(key),
            None => self.trigger_relation(written).map(|(k, _)| k),
        }
    }

    /// Whether a table holds a constraint of the name among pg_constraint's rows for it.
    pub(super) fn constraint_named(&self, key: &str, name: &str) -> bool {
        let held = self.table(key).is_some_and(|t| {
            (0..t.columns.len()).any(|x| t.columns[x].not_null && t.not_null_name(x) == name)
                || t.checks.iter().any(|k| k.name == name)
                || t.foreign_keys.iter().any(|k| k.name == name)
                || t.keys()
                    .any(|k| k.name == name && (k.constraint.is_some() || k.exclusion.is_some()))
        });
        held || self.trigger_constraint(key, name).is_some()
    }

    /// The constraint trigger whose constraint on a table has the name.
    pub(super) fn trigger_constraint(&self, key: &str, name: &str) -> Option<usize> {
        self.triggers
            .iter()
            .position(|x| x.table == key && x.constraint.as_ref().is_some_and(|c| c.name == name))
    }

    /// Refused in 18.6's words where a relation of its kind has no triggers.
    fn trigger_kind_refused(key: &str, kind: char) -> Result<()> {
        if !matches!(kind, 'r' | 'p' | 'v') {
            return Err(Error::coded(
                "42809",
                format!(
                    "relation \"{}\" cannot have triggers\nDETAIL:  This operation is not \
                     supported for {}.",
                    bare(key),
                    kind_words(kind)
                ),
            ));
        }
        Ok(())
    }

    /// CREATE TRIGGER, as 18.6's CreateTrigger takes it: checked in its order, then made on the
    /// relation, and on a partitioned table's partitions where it is FOR EACH ROW.
    pub(super) fn trigger_made(&mut self, t: TriggerRead) -> Result<Vec<String>> {
        let (key, kind) = self.trigger_relation(&t.table)?;
        let rel = bare(&key).to_string();
        let row = t.tgtype & ROW != 0;
        let instead = t.tgtype & INSTEAD != 0;
        Self::trigger_kind_refused(&key, kind)?;
        match kind {
            'r' | 'p' if instead => {
                return Err(Error::coded(
                    "42809",
                    format!("\"{rel}\" is a table\nDETAIL:  Tables cannot have INSTEAD OF triggers."),
                ))
            }
            'p' if row && !t.referencing.is_empty() => {
                return Err(Error::coded(
                    "0A000",
                    format!(
                        "\"{rel}\" is a partitioned table\nDETAIL:  ROW triggers with transition \
                         tables are not supported on partitioned tables."
                    ),
                ))
            }
            'v' if !instead && row => {
                return Err(Error::coded(
                    "42809",
                    format!(
                        "\"{rel}\" is a view\nDETAIL:  Views cannot have row-level BEFORE or \
                         AFTER triggers."
                    ),
                ))
            }
            'v' if t.tgtype & TRUNCATE != 0 => {
                return Err(Error::coded(
                    "42809",
                    format!("\"{rel}\" is a view\nDETAIL:  Views cannot have TRUNCATE triggers."),
                ))
            }
            _ => {}
        }
        let from = match t.from_written() {
            Some(w) => Some(self.constraint_relation(w)?),
            None => None,
        };
        if t.tgtype & TRUNCATE != 0 && row {
            return Err(Error::coded("0A000", "TRUNCATE FOR EACH ROW triggers are not supported"));
        }
        if instead {
            if !row {
                return Err(Error::coded("0A000", "INSTEAD OF triggers must be FOR EACH ROW"));
            }
            if t.when.is_some() {
                return Err(Error::coded("0A000", "INSTEAD OF triggers cannot have WHEN conditions"));
            }
            if !t.columns.is_empty() {
                return Err(Error::coded("0A000", "INSTEAD OF triggers cannot have column lists"));
            }
        }
        let (old_table, new_table) = self.transition_tables(&t, &key, kind)?;
        if let Some(w) = &t.when {
            self.trigger_when(&key, w, t.tgtype)?;
        }
        let function = self.trigger_function(&t.function)?;
        let standing = self.triggers.iter().position(|x| x.table == key && x.name == t.name);
        if let Some(at) = standing {
            if !t.replace {
                return Err(Error::coded(
                    "42710",
                    format!("trigger \"{}\" for relation \"{rel}\" already exists", t.name),
                ));
            }
            if self.triggers[at].parent.is_some() {
                return Err(Error::coded(
                    "42710",
                    format!(
                        "trigger \"{}\" for relation \"{rel}\" is an internal or a child trigger",
                        t.name
                    ),
                ));
            }
            if self.triggers[at].constraint.is_some() {
                return Err(Error::coded(
                    "42710",
                    format!("trigger \"{}\" for relation \"{rel}\" is a constraint trigger", t.name),
                ));
            }
        }
        let constraint = match &t.constraint {
            Some((deferrable, deferred, _)) => {
                if self.constraint_named(&key, &t.name) {
                    let class = crate::oids::Object::Class(crate::oids::full(&key));
                    let oid = self.oids.of(&class).unwrap_or(0);
                    return Err(Error::coded(
                        "23505",
                        format!(
                            "duplicate key value violates unique constraint \
                             \"pg_constraint_conrelid_contypid_conname_index\"\nDETAIL:  Key \
                             (conrelid, contypid, conname)=({oid}, 0, {}) already exists.",
                            t.name
                        ),
                    ));
                }
                Some(TriggerConstraint {
                    name: t.name.clone(),
                    deferrable: *deferrable,
                    deferred: *deferred,
                    from: from.clone(),
                })
            }
            None => None,
        };
        self.trigger_columns(&key, &t.columns)?;
        let made = Trigger {
            name: t.name.clone(),
            table: key.clone(),
            function,
            tgtype: t.tgtype,
            columns: t.columns.clone(),
            when: t.when.clone(),
            args: t.args.clone(),
            enabled: 'O',
            old_table,
            new_table,
            parent: None,
            constraint,
        };
        match standing {
            Some(at) => self.triggers[at] = made.clone(),
            None => self.triggers.push(made.clone()),
        }
        if kind == 'p' && row {
            self.cloned_down(&made, t.replace)?;
        }
        Ok(Vec::new())
    }

    /// REFERENCING's transition tables, checked as 18.6 checks them: OLD TABLE's name and NEW
    /// TABLE's.
    fn transition_tables(
        &self,
        t: &TriggerRead,
        key: &str,
        kind: char,
    ) -> Result<(Option<String>, Option<String>)> {
        let rel = bare(key);
        let (mut old, mut new) = (None, None);
        let tg = t.tgtype;
        for (is_old, is_table, name) in &t.referencing {
            if !is_table {
                return Err(Error::coded(
                    "0A000",
                    "ROW variable naming in the REFERENCING clause is not supported\nHINT:  Use \
                     OLD TABLE or NEW TABLE for naming transition tables.",
                ));
            }
            if kind == 'v' {
                return Err(Error::coded(
                    "42809",
                    format!(
                        "\"{rel}\" is a view\nDETAIL:  Triggers on views cannot have transition \
                         tables."
                    ),
                ));
            }
            if tg & ROW != 0 && self.hierarchy.parents(key).next().is_some() {
                return Err(Error::coded(
                    "0A000",
                    match self.hierarchy.bound(key) {
                        Some(_) => "ROW triggers with transition tables are not supported on partitions",
                        None => {
                            "ROW triggers with transition tables are not supported on inheritance \
                             children"
                        }
                    },
                ));
            }
            if tg & (BEFORE | INSTEAD) != 0 {
                return Err(Error::coded(
                    "42P17",
                    "transition table name can only be specified for an AFTER trigger",
                ));
            }
            if tg & TRUNCATE != 0 {
                return Err(Error::coded(
                    "0A000",
                    "TRUNCATE triggers with transition tables are not supported",
                ));
            }
            if [INSERT, UPDATE, DELETE].iter().filter(|&&e| tg & e != 0).count() != 1 {
                return Err(Error::coded(
                    "0A000",
                    "transition tables cannot be specified for triggers with more than one event",
                ));
            }
            if !t.columns.is_empty() {
                return Err(Error::coded(
                    "0A000",
                    "transition tables cannot be specified for triggers with column lists",
                ));
            }
            if !is_old {
                if tg & (INSERT | UPDATE) == 0 {
                    return Err(Error::coded(
                        "42P17",
                        "NEW TABLE can only be specified for an INSERT or UPDATE trigger",
                    ));
                }
                if new.is_some() {
                    return Err(Error::coded("42P17", "NEW TABLE cannot be specified multiple times"));
                }
                new = Some(name.clone());
            } else {
                if tg & (DELETE | UPDATE) == 0 {
                    return Err(Error::coded(
                        "42P17",
                        "OLD TABLE can only be specified for a DELETE or UPDATE trigger",
                    ));
                }
                if old.is_some() {
                    return Err(Error::coded("42P17", "OLD TABLE cannot be specified multiple times"));
                }
                old = Some(name.clone());
            }
        }
        if old.is_some() && old == new {
            return Err(Error::coded(
                "42P17",
                "OLD TABLE name and NEW TABLE name cannot be the same",
            ));
        }
        Ok((old, new))
    }

    /// WHEN's condition read as 18.6 reads it, over the relation as `old` and as `new`: no
    /// subquery, aggregate or window, a boolean, and OLD and NEW where the trigger's events have
    /// them.
    fn trigger_when(&self, key: &str, when: &str, tgtype: u16) -> Result<()> {
        let catalog = Catalog {
            release: self.release,
            ..self.so_far()
        };
        // A column named alone is both `old`'s and `new`'s.
        let names: Vec<String> = match self.table(key) {
            Some(t) => t.own_columns().iter().map(|c| c.name.clone()).collect(),
            None => self.views.iter().find(|v| v.name == key).map(|v| v.columns.clone()).unwrap_or_default(),
        };
        let tokens: Vec<Token> = Tokenizer::new(&PostgreSqlDialect {}, when)
            .tokenize()?
            .into_iter()
            .filter(|t| !matches!(t, Token::Whitespace(_)))
            .collect();
        for (i, t) in tokens.iter().enumerate() {
            let Token::Word(w) = t else { continue };
            let qualified = i > 0 && tokens[i - 1] == Token::Period;
            let by_new = i > 1 && matches!(&tokens[i - 2], Token::Word(q) if folded(q) == "new");
            if qualified && by_new && tgtype & BEFORE != 0 && crate::oids::SYSTEM_COLUMNS.contains(&folded(w).as_str()) {
                return Err(Error::coded(
                    "0A000",
                    "BEFORE trigger's WHEN condition cannot reference NEW system columns",
                ));
            }
            let called = matches!(tokens.get(i + 1), Some(Token::Period | Token::LParen));
            if !qualified && !called && names.contains(&folded(w)) {
                return Err(Error::coded(
                    "42702",
                    format!("column reference \"{}\" is ambiguous", folded(w)),
                ));
            }
        }
        let node = when_tree(&catalog, key, when)?;
        let mut refused: Option<Error> = None;
        node.walk(&mut |n| {
            if refused.is_some() {
                return;
            }
            use crate::deparse::analyze::Node as N;
            refused = match n {
                N::SubLink { .. } => Some(Error::coded(
                    "0A000",
                    "cannot use subquery in trigger WHEN condition",
                )),
                N::Agg { .. } => Some(Error::coded(
                    "42803",
                    "aggregate functions are not allowed in trigger WHEN conditions",
                )),
                N::Window { .. } => Some(Error::coded(
                    "42P20",
                    "window functions are not allowed in trigger WHEN conditions",
                )),
                _ => None,
            };
        });
        if let Some(e) = refused {
            return Err(e);
        }
        let cat = crate::deparse::cat::Cat::of(&catalog);
        let ty = node.ty();
        if ty != crate::deparse::cat::BOOL && ty != crate::deparse::cat::UNKNOWN {
            return Err(Error::coded(
                "42804",
                format!(
                    "argument of WHEN must be type boolean, not type {}",
                    crate::deparse::print::format_type_be(&cat, ty)
                ),
            ));
        }
        let t = self.table(key);
        let mut refused: Option<Error> = None;
        node.walk(&mut |n| {
            let crate::deparse::analyze::Node::Var { attno, rel, up: 0, .. } = n else {
                return;
            };
            if refused.is_some() {
                return;
            }
            let row = tgtype & ROW != 0;
            let e = |code: &'static str, m: &str| Some(Error::coded(code, m.to_string()));
            refused = match rel {
                1 if !row => e("42P17", "statement trigger's WHEN condition cannot reference column values"),
                1 if tgtype & INSERT != 0 => {
                    e("42P17", "INSERT trigger's WHEN condition cannot reference OLD values")
                }
                2 if !row => e("42P17", "statement trigger's WHEN condition cannot reference column values"),
                2 if tgtype & DELETE != 0 => {
                    e("42P17", "DELETE trigger's WHEN condition cannot reference NEW values")
                }
                2 if *attno < 0 && tgtype & BEFORE != 0 => {
                    e("0A000", "BEFORE trigger's WHEN condition cannot reference NEW system columns")
                }
                2 if tgtype & BEFORE != 0 => {
                    let own = t.map(|t| t.own_columns()).unwrap_or_default();
                    let generated = |c: &Column| c.generated.is_some();
                    match *attno {
                        0 if own.iter().any(generated) => e(
                            "42P17",
                            "BEFORE trigger's WHEN condition cannot reference NEW generated \
                             columns\nDETAIL:  A whole-row reference is used and the table contains \
                             generated columns.",
                        ),
                        a if a > 0 && own.get(a as usize - 1).is_some_and(|c| generated(c)) => {
                            let c = &own[a as usize - 1].name;
                            e(
                                "42P17",
                                &format!(
                                    "BEFORE trigger's WHEN condition cannot reference NEW \
                                     generated columns\nDETAIL:  Column \"{c}\" is a generated \
                                     column."
                                ),
                            )
                        }
                        _ => None,
                    }
                }
                _ => None,
            };
        });
        match refused {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// The trigger function a name finds with no arguments: one of the three a snail runs, by its
    /// name; refused in 18.6's words where it finds none or one returning another type, and by
    /// name where it finds another trigger function.
    fn trigger_function(&self, written: &str) -> Result<String> {
        let own = match written.split_once('.') {
            Some(("pg_catalog", n)) => n,
            Some(_) => written,
            None => written,
        };
        if FUNCTIONS.contains(&own) {
            return Ok(own.to_string());
        }
        let shown = written.to_string();
        // The file's own functions of the name with no arguments, then PostgreSQL's.
        let found = self.functions.iter().find(|f| {
            f.args.is_empty()
                && (f.name == self.function_key(written) || crate::oids::full(&f.name) == written)
        });
        if let Some(f) = found {
            let _ = f;
            return Err(Error::coded(
                "42P17",
                format!("function {} must return type trigger", shown),
            ));
        }
        let built = (!written.contains('.') || written.starts_with("pg_catalog."))
            .then(|| {
                crate::pgcatalog::built_in("pg_proc", self.release)
                    .into_iter()
                    .find(|r| {
                        r.get("proname").cloned().flatten().as_deref() == Some(own)
                            && r.get("pronargs").cloned().flatten().as_deref() == Some("0")
                            && r.get("pronamespace").cloned().flatten().as_deref() == Some("11")
                    })
            })
            .flatten();
        match built {
            None => Err(Error::coded("42883", format!("function {shown}() does not exist"))),
            Some(r) if r.get("prorettype").cloned().flatten().as_deref() != Some("2279") => {
                Err(Error::coded("42P17", format!("function {shown} must return type trigger")))
            }
            Some(_) => Err(Error::new(format!(
                "CREATE TRIGGER … EXECUTE FUNCTION {shown}() is refused: a trigger needs a \
                 function the snail runs, and of PostgreSQL's trigger functions it runs \
                 suppress_redundant_updates_trigger, tsvector_update_trigger and \
                 tsvector_update_trigger_column"
            ))),
        }
    }

    /// The key a function's name finds along the search path among the file's own.
    fn function_key(&self, written: &str) -> String {
        crate::path::found(
            written,
            |s| self.schema_stands(s),
            |k| self.functions.iter().any(|f| f.name == k),
            |_| false,
        )
        .and_then(crate::path::Found::own)
        .unwrap_or_else(|| written.to_string())
    }

    /// UPDATE OF's columns, each a column of the relation, none twice, in 18.6's words.
    fn trigger_columns(&self, key: &str, columns: &[String]) -> Result<()> {
        let names: Vec<String> = match self.table(key) {
            Some(t) => t.own_columns().iter().map(|c| c.name.clone()).collect(),
            None => self
                .views
                .iter()
                .find(|v| v.name == key)
                .map(|v| v.columns.clone())
                .unwrap_or_default(),
        };
        for (i, c) in columns.iter().enumerate() {
            if !names.contains(c) {
                return Err(Error::coded(
                    "42703",
                    format!("column \"{c}\" of relation \"{}\" does not exist", bare(key)),
                ));
            }
            if columns[..i].contains(c) {
                return Err(Error::coded("42701", format!("column \"{c}\" specified more than once")));
            }
        }
        Ok(())
    }

    /// A partitioned table's row trigger cloned onto each partition under it, at every depth, as
    /// 18.6 recurses: refused where a partition holds a trigger of its name that is its own,
    /// replaced where OR REPLACE says so.
    fn cloned_down(&mut self, parent: &Trigger, replace: bool) -> Result<()> {
        let partitions: Vec<String> = self
            .hierarchy
            .children(&parent.table)
            .filter(|i| i.bound.is_some())
            .map(|i| i.child.clone())
            .collect();
        for child in partitions {
            self.clone_onto(parent, &child, replace, false)?;
        }
        Ok(())
    }

    /// One trigger cloned onto one partition, and on down; `made` where the partition is being made.
    fn clone_onto(&mut self, parent: &Trigger, child: &str, replace: bool, made: bool) -> Result<()> {
        let standing = self.triggers.iter().position(|x| x.table == child && x.name == parent.name);
        if standing.is_some_and(|at| !replace && self.triggers[at].parent.is_none()) || (standing.is_some() && !replace) {
            return Err(Error::coded(
                "42710",
                format!(
                    "trigger \"{}\" for relation \"{}\" already exists",
                    parent.name,
                    bare(child)
                ),
            ));
        }
        // A clone's constraint takes the trigger's name, as CreateTrigger names it.
        if parent.constraint.is_some() && standing.is_none() && self.constraint_named(child, &parent.name) {
            if made {
                return Err(Error::coded(
                    "42710",
                    format!("constraint \"{}\" for relation \"{}\" already exists", parent.name, bare(child)),
                ));
            }
            let oid = self.oids.of(&crate::oids::Object::Class(crate::oids::full(child))).unwrap_or(0);
            return Err(Error::coded(
                "23505",
                format!(
                    "duplicate key value violates unique constraint \
                     \"pg_constraint_conrelid_contypid_conname_index\"\nDETAIL:  Key \
                     (conrelid, contypid, conname)=({oid}, 0, {}) already exists.",
                    parent.name
                ),
            ));
        }
        let constraint = parent.constraint.clone().map(|c| TriggerConstraint {
            name: parent.name.clone(),
            ..c
        });
        let clone = Trigger {
            table: child.to_string(),
            parent: Some(parent.table.clone()),
            constraint,
            ..parent.clone()
        };
        match standing {
            Some(at) => self.triggers[at] = clone.clone(),
            None => self.triggers.push(clone.clone()),
        }
        if self.hierarchy.partitioned(child).is_some() {
            self.cloned_down(&clone, replace)?;
        }
        Ok(())
    }

    /// A partition taking its partitioned table's row triggers, as it is made or attached.
    pub(super) fn triggers_cloned(&mut self, parent: &str, child: &str, made: bool) -> Result<()> {
        let rows: Vec<Trigger> = self
            .triggers
            .iter()
            .filter(|x| x.table == parent && x.tgtype & ROW != 0)
            .cloned()
            .collect();
        for t in rows {
            self.clone_onto(&t, child, false, made)?;
        }
        Ok(())
    }

    /// Refused in 18.6's words where a table about to stand under a parent has a row trigger with
    /// transition tables.
    pub(super) fn transition_refused(&self, child: &str, partition: bool) -> Result<()> {
        let found = self.triggers.iter().find(|x| {
            x.table == child && x.tgtype & ROW != 0 && (x.old_table.is_some() || x.new_table.is_some())
        });
        let Some(x) = found else {
            return Ok(());
        };
        let (what, detail) = match partition {
            true => ("a partition", "ROW triggers with transition tables are not supported on partitions."),
            false => (
                "an inheritance child",
                "ROW triggers with transition tables are not supported in inheritance hierarchies.",
            ),
        };
        Err(Error::coded(
            "0A000",
            format!(
                "trigger \"{}\" prevents table \"{}\" from becoming {what}\nDETAIL:  {detail}",
                x.name,
                bare(child)
            ),
        ))
    }

    /// A partition detached from `parent` giving up the triggers cloned onto it from there, and
    /// theirs on the partitions below it.
    pub(super) fn clones_dropped(&mut self, parent: &str, child: &str) {
        self.clones_dropped_of(parent, child, None)
    }

    fn clones_dropped_of(&mut self, parent: &str, child: &str, only: Option<&[String]>) {
        let of = |x: &Trigger| {
            x.table == child
                && x.parent.as_deref() == Some(parent)
                && only.is_none_or(|n| n.contains(&x.name))
        };
        let gone: Vec<String> = self
            .triggers
            .iter()
            .filter(|x| of(x))
            .map(|x| x.name.clone())
            .collect();
        if gone.is_empty() {
            return;
        }
        self.triggers.retain(|x| !of(x));
        let under: Vec<String> = self
            .hierarchy
            .children(child)
            .filter(|i| i.bound.is_some())
            .map(|i| i.child.clone())
            .collect();
        for u in under {
            let held = self
                .triggers
                .iter()
                .any(|x| x.table == u && x.parent.as_deref() == Some(child) && gone.contains(&x.name));
            if held {
                self.clones_dropped_of(child, &u, Some(&gone));
            }
        }
    }

    /// The trigger a statement names on a relation: its place; refused in 18.6's words where the
    /// relation holds none of the name.
    fn trigger_at(&self, key: &str, name: &str) -> Result<usize> {
        self.triggers
            .iter()
            .position(|x| x.table == key && x.name == name)
            .ok_or_else(|| {
                Error::coded(
                    "42704",
                    format!("trigger \"{name}\" for table \"{}\" does not exist", bare(key)),
                )
            })
    }

    /// DROP TRIGGER: the trigger and what depends on it, a partition's clones among them, taken as
    /// 18.6's dependencies take them; IF EXISTS passing over a relation or a trigger it finds none
    /// of.
    pub(super) fn trigger_dropped(
        &mut self,
        name: &str,
        table: &str,
        if_exists: bool,
        cascade: bool,
    ) -> Result<Vec<String>> {
        let key = self.relation_key(table);
        if self.trigger_relation_kind(&key).is_none() && if_exists {
            return Ok(vec![format!("relation \"{}\" does not exist, skipping", table)]);
        }
        let (key, kind) = self.trigger_relation(table)?;
        Self::trigger_kind_refused(&key, kind)?;
        let found = self.triggers.iter().any(|x| x.table == key && x.name == name);
        if !found {
            let missing = format!("trigger \"{name}\" for relation \"{}\" does not exist", table);
            if if_exists {
                return Ok(vec![format!("{missing}, skipping")]);
            }
            return Err(Error::coded(
                "42704",
                format!("trigger \"{name}\" for table \"{}\" does not exist", bare(&key)),
            ));
        }
        let object = crate::oids::Object::Trigger(
            crate::oids::full(&key),
            name.to_string(),
            crate::oids::trigger::USER,
        );
        let oid = self.oids.of(&object).unwrap_or(0);
        let addr = crate::deparse::depend::Addr::of(crate::deparse::depend::TRIGGER, oid);
        self.dropping(&[addr], cascade, Vec::new())
    }

    /// ALTER TRIGGER … RENAME TO: the trigger and its partitions' clones renamed, each keeping its
    /// OID; refused in 18.6's words where it is a clone, or the relation holds the new name.
    pub(super) fn trigger_renamed(&mut self, name: &str, table: &str, to: &str) -> Result<Vec<String>> {
        let (key, kind) = self.trigger_relation(table)?;
        Self::trigger_kind_refused(&key, kind)?;
        let at = self.trigger_at(&key, name)?;
        if let Some(parent) = &self.triggers[at].parent {
            return Err(Error::coded(
                "0A000",
                format!(
                    "cannot rename trigger \"{name}\" on table \"{}\"\nHINT:  Rename the trigger on \
                     the partitioned table \"{}\" instead.",
                    bare(&key),
                    bare(parent)
                ),
            ));
        }
        self.rename_one(&key, name, to)?;
        Ok(Vec::new())
    }

    fn rename_one(&mut self, key: &str, name: &str, to: &str) -> Result<()> {
        use crate::oids::{full, trigger::USER, Object as O};
        if name == to {
            return Ok(());
        }
        if self.triggers.iter().any(|x| x.table == key && x.name == to) {
            return Err(Error::coded(
                "42710",
                format!("trigger \"{to}\" for relation \"{}\" already exists", bare(key)),
            ));
        }
        let at = self.trigger_at(key, name)?;
        self.triggers[at].name = to.to_string();
        self.renamed.push((
            O::Trigger(full(key), name.to_string(), USER),
            O::Trigger(full(key), to.to_string(), USER),
        ));
        let under: Vec<String> = self
            .triggers
            .iter()
            .filter(|x| x.parent.as_deref() == Some(key) && x.name == name)
            .map(|x| x.table.clone())
            .collect();
        for u in under {
            self.rename_one(&u, name, to)?;
        }
        Ok(())
    }

    /// ALTER TABLE … ENABLE [REPLICA | ALWAYS] TRIGGER and DISABLE TRIGGER, of one trigger, ALL or
    /// USER: each set as 18.6's EnableDisableTrigger sets it, the clones on a partitioned table's
    /// partitions with it unless ONLY says otherwise. Whether any trigger is named is the caller's.
    pub(super) fn triggers_enabled(&mut self, key: &str, which: Option<&str>, to: char, recurse: bool) {
        let names: Vec<String> = self
            .triggers
            .iter()
            .filter(|x| x.table == key && which.is_none_or(|n| x.name == n))
            .map(|x| x.name.clone())
            .collect();
        for x in self.triggers.iter_mut().filter(|x| x.table == key && names.contains(&x.name)) {
            x.enabled = to;
        }
        if !recurse || self.hierarchy.partitioned(key).is_none() {
            return;
        }
        let under: Vec<String> = self
            .hierarchy
            .children(key)
            .filter(|i| i.bound.is_some())
            .map(|i| i.child.clone())
            .collect();
        for u in under {
            for n in &names {
                let cloned = self.triggers.iter().any(|x| x.table == u && x.name == *n && x.parent.as_deref() == Some(key));
                if cloned {
                    self.triggers_enabled(&u, Some(n), to, true);
                }
            }
        }
    }

    /// Whether a relation holds a trigger of the name.
    pub(super) fn holds_trigger(&self, key: &str, name: &str) -> bool {
        self.triggers.iter().any(|x| x.table == key && x.name == name)
    }

    /// A table renamed: its triggers with it.
    pub(super) fn triggers_moved(&mut self, from: &str, to: &str) {
        for x in &mut self.triggers {
            if x.table == from {
                x.table = to.to_string();
            }
            if x.parent.as_deref() == Some(from) {
                x.parent = Some(to.to_string());
            }
            if let Some(c) = x.constraint.as_mut().filter(|c| c.from.as_deref() == Some(from)) {
                c.from = Some(to.to_string());
            }
        }
    }

    /// A column renamed: UPDATE OF's lists and WHEN's conditions that name it through `old` or
    /// `new` written with the new name.
    pub(super) fn trigger_column_renamed(&mut self, table: &str, from: &str, to: &str) -> Result<()> {
        for x in self.triggers.iter_mut().filter(|x| x.table == table) {
            for c in x.columns.iter_mut().filter(|c| **c == from) {
                *c = to.to_string();
            }
            if let Some(w) = &x.when {
                x.when = Some(when_renamed(w, from, to)?);
            }
        }
        Ok(())
    }
}

/// A trigger's WHEN read as a question over its relation as `old` and as `new`, its one target the
/// condition as the parser leaves it.
pub(crate) fn when_query(catalog: &Catalog, key: &str, when: &str) -> Result<crate::deparse::query::Query> {
    let rel = {
        let f = crate::oids::full(key);
        let (s, o) = crate::oids::parts(&f);
        format!("{}.{}", crate::deparse::print::quote(s), crate::deparse::print::quote(o))
    };
    let sql = format!("SELECT ({when}) FROM {rel} AS old, {rel} AS new");
    let parsed = crate::read::image::parse_sql(&sql)?;
    let [sqlparser::ast::Statement::Query(query)] = parsed.as_slice() else {
        return Err(Error::new(format!("WHEN ({when}) is no expression")));
    };
    let query = crate::grammar::query(query);
    let cat = crate::deparse::cat::Cat::of(catalog);
    crate::deparse::query::analyze(&cat, &query, None, false)
}

/// A trigger's WHEN read over its relation as `old` and as `new`, as the parser leaves it.
pub(crate) fn when_tree(catalog: &Catalog, key: &str, when: &str) -> Result<crate::deparse::analyze::Node> {
    when_query(catalog, key, when)?
        .targets
        .into_iter()
        .next()
        .map(|t| t.expr)
        .ok_or_else(|| Error::new(format!("WHEN ({when}) is no expression")))
}

/// WHEN's text with a column renamed where `old` or `new` names it.
fn when_renamed(when: &str, from: &str, to: &str) -> Result<String> {
    let tokens = crate::read::image::read_plain(when)?;
    let mut out = tokens.clone();
    // The places of the tokens that are not whitespace.
    let seen: Vec<usize> = (0..tokens.len())
        .filter(|&i| !matches!(tokens[i], Token::Whitespace(_)))
        .collect();
    let qualifier = |t: &Token| matches!(t, Token::Word(w) if matches!(folded(w).as_str(), "old" | "new"));
    for k in 2..seen.len() {
        let (i, dot, q) = (seen[k], seen[k - 1], seen[k - 2]);
        let is_from = matches!(&tokens[i], Token::Word(w) if folded(w) == from);
        if is_from && tokens[dot] == Token::Period && qualifier(&tokens[q]) {
            out[i] = Token::make_word(to, Some('"'));
        }
    }
    Ok(out.iter().map(super::token_written).collect())
}
