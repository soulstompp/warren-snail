//! CREATE POLICY, ALTER POLICY and DROP POLICY, read as 18.6 reads them: a policy on a table, its
//! USING and WITH CHECK read over the table, kept and printed as pg_policy holds it. When a policy
//! acts is the reads' and the writes'.

use super::*;
use crate::catalog::Policy;

/// A CREATE POLICY or an ALTER POLICY as written: for ALTER, what it names, the rest kept.
pub(crate) struct PolicyRead {
    name: String,
    /// Its table's name, as written.
    table: String,
    permissive: bool,
    /// pg_policy's polcmd: `*`, `r`, `a`, `w` or `d`.
    command: char,
    using: Option<String>,
    check: Option<String>,
    /// TO's roles as written, PUBLIC as none; none where TO is not written.
    roles: Option<Vec<Option<String>>>,
}

impl PolicyRead {
    /// Its table's name, as written.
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

/// TO's roles in their order, PUBLIC as none.
fn roles(c: &mut Cursor) -> Result<Vec<Option<String>>> {
    let mut out = Vec::new();
    loop {
        let keyword = match c.peek() {
            Some(Token::Word(w)) if w.quote_style.is_none() => Some(w.value.to_lowercase()),
            _ => None,
        };
        match keyword.as_deref() {
            Some("public") => {
                c.ident()?;
                out.push(None);
            }
            Some(k @ ("current_user" | "current_role" | "session_user")) => {
                return Err(Error::new(format!(
                    "a policy TO {} is refused: the session's role is the server's own, and its name \
                     is the server's",
                    k.to_uppercase()
                )));
            }
            _ => out.push(Some(c.ident()?)),
        }
        if !c.token(Token::Comma) {
            return Ok(out);
        }
    }
}

/// USING ( … ) and WITH CHECK ( … ), each where written.
fn clauses(c: &mut Cursor) -> Result<(Option<String>, Option<String>)> {
    let using = match c.kw("USING") {
        true => Some(text(&c.group()?)),
        false => None,
    };
    let check = match c.kws(&["WITH", "CHECK"]) {
        true => Some(text(&c.group()?)),
        false => None,
    };
    if !c.done() {
        return Err(syntax_at(c));
    }
    Ok((using, check))
}

/// CREATE POLICY, from its name on, as 18.6's grammar reads it.
pub(super) fn create_policy(c: &mut Cursor) -> Result<Form> {
    let name = c.ident()?;
    if !c.kw("ON") {
        return Err(syntax_at(c));
    }
    let table = c.name()?;
    let mut permissive = true;
    if c.kw("AS") {
        permissive = match () {
            _ if c.kw("PERMISSIVE") => true,
            _ if c.kw("RESTRICTIVE") => false,
            _ => {
                let at = c.peek().map(|t| t.to_string()).unwrap_or_default();
                return Err(Error::coded(
                    "42601",
                    format!("unrecognized row security option \"{}\"\nHINT:  Only PERMISSIVE or \
                             RESTRICTIVE policies are supported currently.", at.to_lowercase()),
                ));
            }
        };
    }
    let command = match c.kw("FOR") {
        true => match () {
            _ if c.kw("ALL") => '*',
            _ if c.kw("SELECT") => 'r',
            _ if c.kw("INSERT") => 'a',
            _ if c.kw("UPDATE") => 'w',
            _ if c.kw("DELETE") => 'd',
            _ => return Err(syntax_at(c)),
        },
        false => '*',
    };
    let roles = match c.kw("TO") {
        true => Some(roles(c)?),
        false => None,
    };
    let (using, check) = clauses(c)?;
    Ok(Form::CreatePolicy(PolicyRead {
        name,
        table,
        permissive,
        command,
        using,
        check,
        roles,
    }))
}

/// ALTER POLICY name ON table, then RENAME TO new, or its TO, USING and WITH CHECK.
pub(super) fn alter_policy(c: &mut Cursor) -> Result<Form> {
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
        return Ok(Form::RenamePolicy { name, table, to });
    }
    let roles = match c.kw("TO") {
        true => Some(roles(c)?),
        false => None,
    };
    let (using, check) = clauses(c)?;
    Ok(Form::AlterPolicy(PolicyRead {
        name,
        table,
        permissive: true,
        command: '*',
        using,
        check,
        roles,
    }))
}

/// DROP POLICY [IF EXISTS] name ON table [CASCADE | RESTRICT].
pub(super) fn drop_policy(c: &mut Cursor) -> Result<Form> {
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
    Ok(Form::DropPolicy {
        name,
        table,
        if_exists,
        cascade,
    })
}

/// A policy's USING or WITH CHECK read over its table, as transformWhereClause reads it: its one
/// target the condition.
pub(crate) fn condition_query(catalog: &Catalog, key: &str, condition: &str) -> Result<crate::deparse::query::Query> {
    let rel = {
        let f = crate::oids::full(key);
        let (s, o) = crate::oids::parts(&f);
        format!("{}.{}", crate::deparse::print::quote(s), crate::deparse::print::quote(o))
    };
    let sql = format!("SELECT ({condition}) FROM {rel}");
    let parsed = crate::read::image::parse_sql(&sql)?;
    let [sqlparser::ast::Statement::Query(query)] = parsed.as_slice() else {
        return Err(Error::new(format!("({condition}) is no expression")));
    };
    let query = crate::grammar::query(query);
    let cat = crate::deparse::cat::Cat::of(catalog);
    crate::deparse::query::analyze(&cat, &query, None, false)
}

/// A policy's USING or WITH CHECK, as the parser leaves it.
pub(crate) fn condition_tree(catalog: &Catalog, key: &str, condition: &str) -> Result<crate::deparse::analyze::Node> {
    condition_query(catalog, key, condition)?
        .targets
        .into_iter()
        .next()
        .map(|t| t.expr)
        .ok_or_else(|| Error::new(format!("({condition}) is no expression")))
}

impl Draft {
    /// The policy a table holds by a name, its place.
    fn policy_at(&self, key: &str, name: &str) -> Option<usize> {
        self.policies.iter().position(|x| x.table == key && x.name == name)
    }

    /// The table a policy statement names, as RangeVarCallbackForPolicy opens it: its key;
    /// refused in 18.6's words where it is no table.
    fn policy_table(&self, written: &str) -> Result<String> {
        if let Some((schema, _)) = written.rsplit_once('.') {
            if is_beside(schema) || self.own.as_deref().is_some_and(|o| o != schema) {
                return Err(Error::new(format!(
                    "a policy on {written} is refused: it lies in the snail of schema \
                     \"{schema}\", and a snail's DDL reads its own tables"
                )));
            }
        }
        let (key, kind) = self.trigger_relation(written)?;
        if !matches!(kind, 'r' | 'p') {
            return Err(Error::coded("42809", format!("\"{}\" is not a table", bare(&key))));
        }
        Ok(key)
    }

    /// Each condition read over the table, refused where 18.6's analysis refuses it, and another
    /// snail's relation a subquery names refused by name.
    fn policy_conditions(&self, key: &str, p: &PolicyRead) -> Result<()> {
        let catalog = Catalog {
            release: self.release,
            ..self.so_far()
        };
        for condition in [&p.using, &p.check].into_iter().flatten() {
            let tokens = crate::read::image::read_plain(condition)?;
            let solid: Vec<&Token> = tokens.iter().filter(|t| !matches!(t, Token::Whitespace(_))).collect();
            for w in solid.windows(2) {
                if let (Token::Word(s), Token::Period) = (w[0], w[1]) {
                    let schema = folded(s);
                    if is_beside(&schema) {
                        return Err(Error::new(format!(
                            "a policy on {} is refused: it names the snail of schema \
                             \"{schema}\", and a snail's DDL reads its own tables",
                            p.table
                        )));
                    }
                }
            }
            condition_tree(&catalog, key, condition)?;
        }
        Ok(())
    }

    /// TO's roles as policy_role_list_to_array takes them, in their order: each role the snail
    /// holds by its OID, a missing one refused; PUBLIC among others warned of and alone kept.
    fn policy_roles(&self, written: &[Option<String>]) -> Result<(Vec<u32>, Vec<String>)> {
        let mut oids = Vec::new();
        for role in written {
            let Some(name) = role else {
                let notices = match written.len() {
                    1 => Vec::new(),
                    _ => vec!["WARNING:  ignoring specified roles other than PUBLIC\nHINT:  All roles \
                               are members of the PUBLIC role."
                        .to_string()],
                };
                return Ok((vec![0], notices));
            };
            let Some((oid, _)) = crate::textual::built_in_roles_of(self.release).find(|r| r.1 == name) else {
                return Err(Error::coded("42704", format!("role \"{name}\" does not exist")));
            };
            oids.push(oid);
        }
        Ok((oids, Vec::new()))
    }

    /// A policy's conditions with each relation they name along the search path written with the
    /// schema it was found in, as 18.6 binds them when the policy is made.
    fn policy_bound(&self, mut p: PolicyRead) -> Result<PolicyRead> {
        for c in [&mut p.using, &mut p.check].into_iter().flatten() {
            let bound = self.action_bound(&format!("SELECT {c}"))?;
            if let Some(b) = bound.strip_prefix("SELECT ") {
                *c = b.to_string();
            }
        }
        Ok(p)
    }

    /// CREATE POLICY, as 18.6's CreatePolicy takes it: checked in its order, then kept.
    pub(super) fn policy_made(&mut self, p: PolicyRead) -> Result<Vec<String>> {
        let p = self.policy_bound(p)?;
        if p.command == 'a' && p.using.is_some() {
            return Err(Error::coded("42601", "only WITH CHECK expression allowed for INSERT"));
        }
        if matches!(p.command, 'r' | 'd') && p.check.is_some() {
            return Err(Error::coded("42601", "WITH CHECK cannot be applied to SELECT or DELETE"));
        }
        let (roles, notices) = self.policy_roles(p.roles.as_deref().unwrap_or(&[None]))?;
        let key = self.policy_table(&p.table)?;
        self.policy_conditions(&key, &p)?;
        if self.policy_at(&key, &p.name).is_some() {
            return Err(Error::coded(
                "42710",
                format!("policy \"{}\" for table \"{}\" already exists", p.name, bare(&key)),
            ));
        }
        self.policies.push(Policy {
            name: p.name,
            table: key,
            command: p.command,
            permissive: p.permissive,
            using: p.using,
            check: p.check,
            roles,
        });
        Ok(notices)
    }

    /// ALTER POLICY's TO, USING and WITH CHECK, each written replacing the policy's own, refused as
    /// 18.6's AlterPolicy refuses them.
    pub(super) fn policy_altered(&mut self, p: PolicyRead) -> Result<Vec<String>> {
        let p = self.policy_bound(p)?;
        let roles = p.roles.as_deref().map(|r| self.policy_roles(r)).transpose()?;
        let key = self.policy_table(&p.table)?;
        let Some(at) = self.policy_at(&key, &p.name) else {
            return Err(Error::coded(
                "42704",
                format!("policy \"{}\" for table \"{}\" does not exist", p.name, bare(&key)),
            ));
        };
        let command = self.policies[at].command;
        if command == 'a' && p.using.is_some() {
            return Err(Error::coded("42601", "only WITH CHECK expression allowed for INSERT"));
        }
        if matches!(command, 'r' | 'd') && p.check.is_some() {
            return Err(Error::coded("42601", "WITH CHECK cannot be applied to SELECT or DELETE"));
        }
        self.policy_conditions(&key, &p)?;
        let x = &mut self.policies[at];
        if p.using.is_some() {
            x.using = p.using;
        }
        if p.check.is_some() {
            x.check = p.check;
        }
        match roles {
            Some((roles, notices)) => {
                x.roles = roles;
                Ok(notices)
            }
            None => Ok(Vec::new()),
        }
    }

    /// ALTER POLICY … RENAME TO: the policy renamed, keeping its OID.
    pub(super) fn policy_renamed(&mut self, name: &str, table: &str, to: &str) -> Result<Vec<String>> {
        use crate::oids::{full, Object as O};
        let key = self.policy_table(table)?;
        let rel = bare(&key).to_string();
        if self.policy_at(&key, to).is_some() {
            return Err(Error::coded(
                "42710",
                format!("policy \"{to}\" for table \"{rel}\" already exists"),
            ));
        }
        let Some(at) = self.policy_at(&key, name) else {
            return Err(Error::coded(
                "42704",
                format!("policy \"{name}\" for table \"{rel}\" does not exist"),
            ));
        };
        self.policies[at].name = to.to_string();
        self.renamed.push((
            O::Policy(full(&key), name.to_string()),
            O::Policy(full(&key), to.to_string()),
        ));
        Ok(Vec::new())
    }

    /// DROP POLICY: the policy taken; IF EXISTS passing over a table or a policy it finds none of.
    pub(super) fn policy_dropped(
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
        let key = self.policy_table(table)?;
        if self.policy_at(&key, name).is_none() {
            if if_exists {
                return Ok(vec![format!(
                    "policy \"{name}\" for relation \"{table}\" does not exist, skipping"
                )]);
            }
            return Err(Error::coded(
                "42704",
                format!("policy \"{name}\" for table \"{}\" does not exist", bare(&key)),
            ));
        }
        let object = crate::oids::Object::Policy(crate::oids::full(&key), name.to_string());
        let oid = self.oids.of(&object).unwrap_or(0);
        let addr = crate::deparse::depend::Addr::of(crate::deparse::depend::POLICY, oid);
        self.dropping(&[addr], cascade, Vec::new())
    }

    /// A table renamed: its policies with it, and every policy's conditions naming it under the
    /// new name.
    pub(super) fn policies_followed(&mut self, from: &str, to: &str, renamed: &crate::pinned::Renamed) {
        for x in &mut self.policies {
            if x.table == from {
                x.table = to.to_string();
            }
            for c in [&mut x.using, &mut x.check].into_iter().flatten() {
                *c = crate::pinned::text_renamed(renamed, c);
            }
        }
    }
}

/// What a column renamed makes of the rules' and policies' texts that read it: each rule's place,
/// its WHERE and its actions; each policy's place, its USING and its WITH CHECK.
#[allow(clippy::type_complexity)]
pub(super) struct Reprinted {
    rules: Vec<(usize, Option<String>, Vec<String>)>,
    policies: Vec<(usize, Option<String>, Option<String>)>,
    /// Each statistics object's place and its expressions.
    statistics: Vec<(usize, Vec<String>)>,
    /// Each publication's place, its table's place, and that table's WHERE.
    publications: Vec<(usize, usize, String)>,
}

impl Draft {
    /// The rules and policies that read the column at place `at` of the relation `own` of
    /// `schema`, each printed as pg_get_ruledef and pg_get_expr print it over the catalog as it
    /// stands, the column under the name `to`: only those whose print changes.
    pub(super) fn rules_printed(&self, schema: &str, own: &str, at: usize, to: &str) -> Result<Reprinted> {
        let mut out = Reprinted {
            rules: Vec::new(),
            policies: Vec::new(),
            statistics: Vec::new(),
            publications: Vec::new(),
        };
        let filters = self.publications.iter().any(|p| p.tables.iter().any(|t| t.filter.is_some()));
        if self.rules.is_empty() && self.policies.is_empty() && self.statistics.is_empty() && !filters {
            return Ok(out);
        }
        let catalog = Catalog {
            release: self.release,
            ..self.so_far()
        };
        let _path = crate::path::held(Some("pg_catalog"));
        let _own = crate::read::own::holding(&catalog);
        let cat = crate::deparse::cat::Cat::of(&catalog);
        let ns = crate::deparse::query::namespace_oid(&cat, schema);
        let renaming = || crate::deparse::viewdef::renaming(own, ns, at, to);
        for (i, r) in self.rules.iter().enumerate() {
            let Ok(before) = crate::deparse::viewdef::rule_texts(&cat, r) else {
                continue;
            };
            let (qual, actions) = {
                let _renamed = renaming();
                crate::deparse::viewdef::rule_texts(&cat, r)?
            };
            if (&qual, &actions) != (&before.0, &before.1) {
                out.rules.push((i, qual, actions));
            }
        }
        for (i, p) in self.policies.iter().enumerate() {
            let print = |c: &Option<String>| -> Result<Option<String>> {
                c.as_ref()
                    .map(|c| crate::deparse::condition_text(&cat, &p.table, c))
                    .transpose()
            };
            let Ok(before) = print(&p.using).and_then(|u| Ok((u, print(&p.check)?))) else {
                continue;
            };
            let after = {
                let _renamed = renaming();
                (print(&p.using)?, print(&p.check)?)
            };
            if after != before {
                out.policies.push((i, after.0, after.1));
            }
        }
        for (i, s) in self.statistics.iter().enumerate() {
            let print = || -> Result<Vec<String>> {
                s.exprs
                    .iter()
                    .map(|e| crate::deparse::condition_text(&cat, &s.table, e))
                    .collect()
            };
            let Ok(before) = print() else {
                continue;
            };
            let after = {
                let _renamed = renaming();
                print()?
            };
            if after != before {
                out.statistics.push((i, after));
            }
        }
        for (i, p) in self.publications.iter().enumerate() {
            for (k, t) in p.tables.iter().enumerate() {
                let Some(f) = &t.filter else { continue };
                let Ok(before) = crate::deparse::condition_text(&cat, &t.table, f) else {
                    continue;
                };
                let after = {
                    let _renamed = renaming();
                    crate::deparse::condition_text(&cat, &t.table, f)?
                };
                if after != before {
                    out.publications.push((i, k, after));
                }
            }
        }
        Ok(out)
    }

    /// What `rules_printed` printed kept as each rule's and policy's texts.
    pub(super) fn rules_kept(&mut self, printed: Reprinted) {
        for (i, qual, actions) in printed.rules {
            self.rules[i].qual = qual;
            self.rules[i].actions = actions;
        }
        for (i, using, check) in printed.policies {
            self.policies[i].using = using;
            self.policies[i].check = check;
        }
        for (i, exprs) in printed.statistics {
            self.statistics[i].exprs = exprs;
        }
        for (i, k, filter) in printed.publications {
            self.publications[i].tables[k].filter = Some(filter);
        }
    }
}
