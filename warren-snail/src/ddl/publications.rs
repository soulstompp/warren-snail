//! CREATE, ALTER, DROP and COMMENT ON a PUBLICATION, read as 18.6's publicationcmds.c reads them:
//! a publication a row of pg_publication, each table it names a row of pg_publication_rel with its
//! column list and its WHERE, each schema a row of pg_publication_namespace. A snail has no
//! wal_level, so no publication is warned of one.

use super::wrappers::syntax_at;
use super::*;
use crate::catalog::{Publication, PublishedTable};

/// What a publication names: its tables, each with its column list and its WHERE, and its schemas.
#[derive(Clone, Debug, Default)]
pub(crate) struct Objects {
    tables: Vec<TableRead>,
    schemas: Vec<String>,
}

#[derive(Clone, Debug)]
struct TableRead {
    name: String,
    columns: Vec<String>,
    filter: Option<String>,
}

/// A CREATE PUBLICATION as written.
#[derive(Clone, Debug)]
pub(crate) struct PublicationRead {
    name: String,
    all_tables: bool,
    objects: Objects,
    options: Vec<(String, Option<String>)>,
}

/// What an ALTER PUBLICATION does to its publication.
#[derive(Clone, Debug)]
pub(crate) enum PublicationAction {
    Add(Objects),
    Set(Objects),
    Drop(Objects),
    Options(Vec<(String, Option<String>)>),
    Rename(String),
}

/// FOR ALL TABLES, or FOR TABLE … and TABLES IN SCHEMA …, each item after a comma of the kind
/// before it.
fn objects(c: &mut Cursor) -> Result<Objects> {
    let mut out = Objects::default();
    let mut in_schema = None;
    loop {
        if c.kw("TABLE") {
            in_schema = Some(false);
        } else if c.kws(&["TABLES", "IN", "SCHEMA"]) {
            in_schema = Some(true);
        }
        match in_schema {
            None => return Err(syntax_at(c)),
            Some(true) => {
                let schema = match c.kw("CURRENT_SCHEMA") {
                    true => crate::path::creation("SCHEMA", |_| true).unwrap_or_default(),
                    false => c.ident()?,
                };
                out.schemas.push(schema);
            }
            Some(false) => {
                c.kw("ONLY");
                let name = c.name()?;
                c.token(Token::Mul);
                let columns = match c.peek() {
                    Some(Token::LParen) => {
                        let inner = c.group()?;
                        let mut g = Cursor::new(&inner);
                        let mut names = vec![g.ident()?];
                        while g.token(Token::Comma) {
                            names.push(g.ident()?);
                        }
                        if !g.done() {
                            return Err(syntax_at(&g));
                        }
                        names
                    }
                    _ => Vec::new(),
                };
                let filter = match c.kw("WHERE") {
                    true => Some(text(&c.group()?)),
                    false => None,
                };
                out.tables.push(TableRead { name, columns, filter });
            }
        }
        if !c.token(Token::Comma) {
            return Ok(out);
        }
    }
}

/// WITH ( name [= value] , … ), each value as written.
fn with_options(c: &mut Cursor) -> Result<Vec<(String, Option<String>)>> {
    let inner = c.group()?;
    let mut g = Cursor::new(&inner);
    let mut out = Vec::new();
    loop {
        let name = g.ident()?;
        let value = match g.token(Token::Eq) {
            true => Some(g.option_value()?),
            false => None,
        };
        out.push((name, value));
        if !g.token(Token::Comma) {
            break;
        }
    }
    if !g.done() {
        return Err(syntax_at(&g));
    }
    Ok(out)
}

/// CREATE PUBLICATION name [FOR ALL TABLES | FOR …] [WITH (…)].
pub(super) fn create_publication(c: &mut Cursor) -> Result<Form> {
    let name = c.ident()?;
    let mut all_tables = false;
    let mut objs = Objects::default();
    if c.kw("FOR") {
        if c.kws(&["ALL", "TABLES"]) {
            all_tables = true;
        } else {
            objs = objects(c)?;
        }
    }
    let options = match c.kw("WITH") {
        true => with_options(c)?,
        false => Vec::new(),
    };
    if !c.done() {
        return Err(syntax_at(c));
    }
    Ok(Form::CreatePublication(PublicationRead {
        name,
        all_tables,
        objects: objs,
        options,
    }))
}

/// ALTER PUBLICATION name ADD | SET | DROP …, SET (…), RENAME TO; OWNER TO refused by name.
pub(super) fn alter_publication(c: &mut Cursor) -> Result<Form> {
    let name = c.ident()?;
    let action = if c.kws(&["RENAME", "TO"]) {
        PublicationAction::Rename(c.ident()?)
    } else if c.kws(&["OWNER", "TO"]) {
        return Err(Error::new(
            "ALTER PUBLICATION … OWNER TO is not read: a role is a running server's own, and a \
             snail has no server",
        ));
    } else if c.kw("ADD") {
        PublicationAction::Add(objects(c)?)
    } else if c.kw("DROP") {
        PublicationAction::Drop(objects(c)?)
    } else if c.kw("SET") {
        match c.peek() {
            Some(Token::LParen) => PublicationAction::Options(with_options(c)?),
            _ => PublicationAction::Set(objects(c)?),
        }
    } else {
        return Err(syntax_at(c));
    };
    if !c.done() {
        return Err(syntax_at(c));
    }
    Ok(Form::AlterPublication { name, action })
}

/// DROP PUBLICATION [IF EXISTS] name [, …] [CASCADE | RESTRICT].
pub(super) fn drop_publication(c: &mut Cursor) -> Result<Form> {
    let if_exists = c.kws(&["IF", "EXISTS"]);
    let mut names = vec![c.ident()?];
    while c.token(Token::Comma) {
        names.push(c.ident()?);
    }
    let cascade = c.kw("CASCADE");
    if !cascade {
        c.kw("RESTRICT");
    }
    if !c.done() {
        return Err(syntax_at(c));
    }
    Ok(Form::DropPublication {
        names,
        if_exists,
        cascade,
    })
}

pub(super) fn publication_not_found(name: &str) -> Error {
    Error::coded("42704", format!("publication \"{name}\" does not exist"))
}

/// The tables and schemas a publication statement names, by what each is: for the round to find
/// the snail it runs on.
pub(crate) fn named_schemas(form: &Form) -> Vec<String> {
    let of = |o: &Objects| -> Vec<String> {
        let tables = o.tables.iter().filter_map(|t| t.name.rsplit_once('.').map(|(s, _)| s.to_string()));
        tables.chain(o.schemas.iter().cloned()).collect()
    };
    match form {
        Form::CreatePublication(p) => of(&p.objects),
        Form::AlterPublication {
            action: PublicationAction::Add(o) | PublicationAction::Set(o) | PublicationAction::Drop(o),
            ..
        } => of(o),
        _ => Vec::new(),
    }
}

/// How 18.6's getObjectDescription names a publication's table or schema.
pub(crate) fn rel_words(publication: &str, relation: &str) -> String {
    format!("publication of {relation} in publication {publication}")
}

/// The options as 18.6's parse_publication_options takes them, from the publication's own.
fn options_applied(p: &mut Publication, options: &[(String, Option<String>)]) -> Result<()> {
    let mut seen: Vec<&str> = Vec::new();
    for (name, value) in options {
        if seen.contains(&name.as_str()) {
            return Err(Error::coded("42601", "conflicting or redundant options"));
        }
        let truth = |v: &Option<String>| -> Result<bool> {
            match v.as_deref().map(str::to_lowercase).as_deref() {
                None | Some("true" | "on" | "1" | "yes") => Ok(true),
                Some("false" | "off" | "0" | "no") => Ok(false),
                Some(_) => Err(Error::coded("22023", format!("{name} requires a Boolean value"))),
            }
        };
        match name.as_str() {
            "publish" => {
                let mut publish = [false; 4];
                for word in value.as_deref().unwrap_or_default().split(',') {
                    let word = word.trim();
                    match ["insert", "update", "delete", "truncate"].iter().position(|w| *w == word) {
                        Some(i) => publish[i] = true,
                        None if word.is_empty() && value.as_deref().unwrap_or_default().trim().is_empty() => {}
                        None => {
                            return Err(Error::coded(
                                "22023",
                                format!("unrecognized value for publication option \"publish\": \"{word}\""),
                            ))
                        }
                    }
                }
                p.publish = publish;
            }
            "publish_via_partition_root" => p.via_root = truth(value)?,
            "publish_generated_columns" => {
                p.generated = match value.as_deref().map(str::to_lowercase).as_deref() {
                    Some("none") => 'n',
                    Some("stored") => 's',
                    v => {
                        return Err(Error::coded(
                            "22023",
                            format!(
                                "invalid value for publication parameter \"publish_generated_columns\": \"{}\"\nDETAIL:  Valid values are \"none\" and \"stored\".",
                                v.unwrap_or_default()
                            ),
                        ))
                    }
                };
            }
            _ => {
                return Err(Error::coded(
                    "42601",
                    format!("unrecognized publication parameter: \"{name}\""),
                ))
            }
        }
        seen.push(name);
    }
    Ok(())
}

impl Draft {
    pub(super) fn publication_at(&self, name: &str) -> Option<usize> {
        self.publications.iter().position(|x| x.name == name)
    }

    /// The OID of a publication, as COMMENT ON names it.
    pub(super) fn publication_oid(&self, name: &str) -> Result<u32> {
        self.oids
            .of(&crate::oids::Object::Publication(name.to_string()))
            .ok_or_else(|| publication_not_found(name))
    }

    /// A table a publication names, as publication_add_relation takes it: its key, refused in
    /// 18.6's words where it is no table a publication can hold, or another snail's.
    fn published_table(&self, t: &TableRead) -> Result<String> {
        if let Some((schema, _)) = t.name.rsplit_once('.') {
            if is_beside(schema) || self.own.as_deref().is_some_and(|o| o != schema) {
                return Err(Error::new(format!(
                    "a publication of {} is refused: it lies in the snail of schema \"{schema}\", \
                     and a snail's DDL reads its own tables",
                    t.name
                )));
            }
        }
        let key = self.relation_key(&t.name);
        let refused = |what: &str| {
            Err(Error::coded(
                "22023",
                format!(
                    "cannot add relation \"{}\" to publication\nDETAIL:  This operation is not \
                     supported for {what}.",
                    bare(&key)
                ),
            ))
        };
        match self.trigger_relation_kind(&key) {
            None => Err(Error::coded("42P01", format!("relation \"{}\" does not exist", t.name))),
            Some('r' | 'p') if self.unlogged.contains(&key) => refused("unlogged tables"),
            Some('r' | 'p') => Ok(key),
            Some('v') => refused("views"),
            Some('m') => refused("materialized views"),
            Some('S') => refused("sequences"),
            Some('i' | 'I') => refused("indexes"),
            Some('f') => refused("foreign tables"),
            Some(_) => refused("this relation kind"),
        }
    }

    /// A table's column list and WHERE checked as 18.6 checks them over its table.
    fn published_parts(&self, key: &str, t: &TableRead) -> Result<PublishedTable> {
        let columns: Vec<String> = self
            .table(key)
            .map(|x| x.own_columns().iter().map(|c| c.name.clone()).collect())
            .unwrap_or_default();
        for (i, c) in t.columns.iter().enumerate() {
            if !columns.contains(c) {
                return Err(Error::coded(
                    "42703",
                    format!("column \"{c}\" of relation \"{}\" does not exist", bare(key)),
                ));
            }
            if t.columns[..i].contains(c) {
                return Err(Error::coded(
                    "42701",
                    format!("duplicate column \"{c}\" in publication column list"),
                ));
            }
        }
        if let Some(f) = &t.filter {
            self.filter_checked(key, f)?;
        }
        Ok(PublishedTable {
            table: key.to_string(),
            columns: t.columns.clone(),
            filter: t.filter.clone(),
        })
    }

    /// A WHERE read over its table, refused as transformPubWhereClauses and
    /// check_simple_rowfilter_expr refuse it.
    fn filter_checked(&self, key: &str, filter: &str) -> Result<()> {
        use crate::deparse::analyze::Node as N;
        let catalog = Catalog {
            release: self.release,
            ..self.so_far()
        };
        let node = super::policies::condition_tree(&catalog, key, filter)?;
        let cat = crate::deparse::cat::Cat::of(&catalog);
        let ty = node.ty();
        if ty != crate::deparse::cat::BOOL && ty != crate::deparse::cat::UNKNOWN {
            return Err(Error::coded(
                "42804",
                format!(
                    "argument of PUBLICATION WHERE must be type boolean, not type {}",
                    crate::deparse::print::format_type_be(&cat, ty)
                ),
            ));
        }
        let mut refused: Option<Error> = None;
        node.walk(&mut |n| {
            if refused.is_some() {
                return;
            }
            let proc = match n {
                N::Func { oid, .. } => Some(*oid),
                N::Op { oid, .. } => cat.oper(*oid).map(|o| o.code),
                _ => None,
            };
            refused = match n {
                N::SubLink { .. } => Some(Error::coded(
                    "0A000",
                    "cannot use subquery in publication WHERE expression",
                )),
                N::Agg { .. } => Some(Error::coded(
                    "42803",
                    "aggregate functions are not allowed in publication WHERE expression",
                )),
                N::Var { attno, .. } if *attno < 0 => Some(Error::coded(
                    "0A000",
                    "invalid publication WHERE expression\nDETAIL:  System columns are not allowed.",
                )),
                _ => None,
            };
            let mutable = proc.is_some_and(|p| {
                p >= 16384 || cat.proc(p).is_none_or(|x| x.volatility != 'i')
            });
            if refused.is_none() && mutable {
                refused = Some(Error::coded(
                    "0A000",
                    "invalid publication WHERE expression\nDETAIL:  User-defined or built-in \
                     mutable functions are not allowed.",
                ));
            }
        });
        refused.map_or(Ok(()), Err)
    }

    /// What a publication statement names, read as publicationcmds.c reads it: its tables, each
    /// once, a WHERE on one named twice refused; its schemas, each standing and none a system one.
    fn objects_read(&self, publication: &str, o: &Objects, dropping: bool) -> Result<(Vec<PublishedTable>, Vec<String>)> {
        let mut tables: Vec<PublishedTable> = Vec::new();
        for t in &o.tables {
            if dropping && t.filter.is_some() {
                return Err(Error::coded(
                    "42601",
                    "cannot use a WHERE clause when removing a table from a publication",
                ));
            }
            if dropping && !t.columns.is_empty() {
                return Err(Error::coded(
                    "42601",
                    "column list must not be specified in ALTER PUBLICATION ... DROP",
                ));
            }
            let key = self.published_table(t)?;
            if let Some(at) = tables.iter().position(|x| x.table == key) {
                if t.filter.is_some() || tables[at].filter.is_some() {
                    return Err(Error::coded(
                        "42710",
                        format!("conflicting or redundant WHERE clauses for table \"{}\"", bare(&key)),
                    ));
                }
                if !t.columns.is_empty() || !tables[at].columns.is_empty() {
                    return Err(Error::coded(
                        "42710",
                        format!("conflicting or redundant column lists for table \"{}\"", bare(&key)),
                    ));
                }
                continue;
            }
            tables.push(self.published_parts(&key, t)?);
        }
        let mut schemas: Vec<String> = Vec::new();
        for s in &o.schemas {
            if matches!(s.as_str(), "pg_catalog" | "information_schema" | "pg_toast") {
                return Err(Error::coded(
                    "22023",
                    format!(
                        "cannot add schema \"{s}\" to publication\nDETAIL:  This operation is not \
                         supported for system schemas."
                    ),
                ));
            }
            if !self.schema_stands(s) {
                return Err(Error::coded("3F000", format!("schema \"{s}\" does not exist")));
            }
            if !schemas.contains(s) {
                schemas.push(s.clone());
            }
        }
        if !schemas.is_empty() {
            if let Some(t) = tables.iter().find(|t| !t.columns.is_empty()) {
                return Err(Error::coded(
                    "0A000",
                    format!(
                        "cannot use column list for relation \"{}\" in publication \"{publication}\"\nDETAIL:  \
                         Column lists cannot be specified in publications containing FOR TABLES IN \
                         SCHEMA elements.",
                        t.table
                    ),
                ));
            }
        }
        Ok((tables, schemas))
    }

    /// CREATE PUBLICATION, in 18.6's order: its name, its options, then what it names.
    pub(super) fn publication_made(&mut self, p: PublicationRead) -> Result<Vec<String>> {
        if self.publication_at(&p.name).is_some() {
            return Err(Error::coded("42710", format!("publication \"{}\" already exists", p.name)));
        }
        let mut made = Publication {
            name: p.name.clone(),
            all_tables: p.all_tables,
            publish: [true; 4],
            via_root: false,
            generated: 'n',
            tables: Vec::new(),
            schemas: Vec::new(),
            oid: None,
            rows: None,
            within: None,
        };
        options_applied(&mut made, &p.options)?;
        let (tables, schemas) = self.objects_read(&p.name, &p.objects, false)?;
        made.tables = tables;
        made.schemas = schemas;
        self.publications.push(made);
        Ok(Vec::new())
    }

    /// ALTER PUBLICATION, as AlterPublication takes it.
    pub(super) fn publication_altered(&mut self, name: &str, action: PublicationAction) -> Result<Vec<String>> {
        let at = self.publication_at(name).ok_or_else(|| publication_not_found(name))?;
        let all = self.publications[at].all_tables;
        let objects = match &action {
            PublicationAction::Add(o) | PublicationAction::Set(o) | PublicationAction::Drop(o) => Some(o),
            _ => None,
        };
        if all && objects.is_some_and(|o| !o.tables.is_empty() || !o.schemas.is_empty()) {
            let what = match objects.is_some_and(|o| o.tables.is_empty()) {
                true => "Schemas cannot be added to or dropped from FOR ALL TABLES publications.",
                false => "Tables cannot be added to or dropped from FOR ALL TABLES publications.",
            };
            return Err(Error::coded(
                "0A000",
                format!("publication \"{name}\" is defined as FOR ALL TABLES\nDETAIL:  {what}"),
            ));
        }
        match action {
            PublicationAction::Rename(to) => {
                if self.publication_at(&to).is_some() {
                    return Err(Error::coded("42710", format!("publication \"{to}\" already exists")));
                }
                use crate::oids::Object as O;
                let p = &self.publications[at];
                let mut moved = vec![(O::Publication(name.to_string()), O::Publication(to.clone()))];
                for t in &p.tables {
                    moved.push((
                        O::PublicationRel(name.to_string(), t.table.clone()),
                        O::PublicationRel(to.clone(), t.table.clone()),
                    ));
                }
                for s in &p.schemas {
                    moved.push((
                        O::PublicationNamespace(name.to_string(), s.clone()),
                        O::PublicationNamespace(to.clone(), s.clone()),
                    ));
                }
                self.renamed.extend(moved);
                self.publications[at].name = to;
            }
            PublicationAction::Options(options) => {
                let mut p = self.publications[at].clone();
                p.publish = [true; 4];
                options_applied(&mut p, &options)?;
                let given = |n: &str| options.iter().any(|(x, _)| x == n);
                let was = &self.publications[at];
                if !given("publish") {
                    p.publish = was.publish;
                }
                if !given("publish_via_partition_root") {
                    p.via_root = was.via_root;
                }
                if !given("publish_generated_columns") {
                    p.generated = was.generated;
                }
                self.publications[at] = p;
            }
            PublicationAction::Add(o) => {
                let (tables, schemas) = self.objects_read(name, &o, false)?;
                let p = &self.publications[at];
                if let Some(t) = tables.iter().find(|t| p.tables.iter().any(|x| x.table == t.table)) {
                    return Err(Error::coded(
                        "42710",
                        format!("relation \"{}\" is already member of publication \"{name}\"", bare(&t.table)),
                    ));
                }
                if let Some(s) = schemas.iter().find(|s| p.schemas.contains(s)) {
                    return Err(Error::coded(
                        "42710",
                        format!("schema \"{s}\" is already member of publication \"{name}\""),
                    ));
                }
                let p = &mut self.publications[at];
                p.tables.extend(tables);
                p.schemas.extend(schemas);
            }
            PublicationAction::Set(o) => {
                let (tables, schemas) = self.objects_read(name, &o, false)?;
                let p = &mut self.publications[at];
                // A table kept as it was keeps its row; one changed is made again.
                let kept: Vec<PublishedTable> =
                    p.tables.iter().filter(|x| tables.contains(x)).cloned().collect();
                let mut next = kept.clone();
                next.extend(tables.into_iter().filter(|t| !kept.contains(t)));
                p.tables = next;
                p.schemas = schemas;
            }
            PublicationAction::Drop(o) => {
                let (tables, schemas) = self.objects_read(name, &o, true)?;
                let p = &self.publications[at];
                if let Some(t) = tables.iter().find(|t| !p.tables.iter().any(|x| x.table == t.table)) {
                    return Err(Error::coded(
                        "42704",
                        format!("relation \"{}\" is not part of the publication", bare(&t.table)),
                    ));
                }
                if let Some(s) = schemas.iter().find(|s| !p.schemas.contains(s)) {
                    return Err(Error::coded(
                        "42704",
                        format!("tables from schema \"{s}\" are not part of the publication"),
                    ));
                }
                let p = &mut self.publications[at];
                p.tables.retain(|x| !tables.iter().any(|t| t.table == x.table));
                p.schemas.retain(|x| !schemas.contains(x));
            }
        }
        Ok(Vec::new())
    }

    /// DROP PUBLICATION, each publication taken with its rows.
    pub(super) fn publication_dropped(&mut self, names: &[String], if_exists: bool, cascade: bool) -> Result<Vec<String>> {
        use crate::deparse::depend::{Addr, PUBLICATION};
        let mut notices = Vec::new();
        let mut addrs = Vec::new();
        for name in names {
            if self.publication_at(name).is_none() {
                if if_exists {
                    notices.push(format!("publication \"{name}\" does not exist, skipping"));
                    continue;
                }
                return Err(publication_not_found(name));
            }
            addrs.push(Addr::of(PUBLICATION, self.publication_oid(name)?));
        }
        if addrs.is_empty() {
            return Ok(notices);
        }
        self.dropping(&addrs, cascade, notices)
    }

    /// A table renamed: each publication's row of it with it.
    pub(super) fn publications_followed(&mut self, from: &str, to: &str) {
        use crate::oids::Object as O;
        let mut moved = Vec::new();
        for p in &mut self.publications {
            for t in p.tables.iter_mut().filter(|t| t.table == from) {
                moved.push((O::PublicationRel(p.name.clone(), from.to_string()), O::PublicationRel(p.name.clone(), to.to_string())));
                t.table = to.to_string();
            }
        }
        self.renamed.extend(moved);
    }

    /// A column of `table` renamed: its name in each publication's column list.
    pub(super) fn publications_column_renamed(&mut self, table: &str, from: &str, to: &str) {
        for p in &mut self.publications {
            for t in p.tables.iter_mut().filter(|t| t.table == table) {
                for c in t.columns.iter_mut().filter(|c| *c == from) {
                    *c = to.to_string();
                }
            }
        }
    }
}
