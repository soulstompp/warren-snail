//! CREATE, ALTER and DROP TEXT SEARCH CONFIGURATION, read as 18.6's tsearchcmds.c reads them: a
//! configuration over the default parser, each token type it maps with its dictionaries in their
//! order, kept as pg_ts_config and pg_ts_config_map hold it.

use super::*;
use crate::catalog::TsConfig;

/// A CREATE TEXT SEARCH CONFIGURATION as written: its name and its options, each with its value.
#[derive(Clone, Debug)]
pub(crate) struct TsConfigRead {
    name: String,
    options: Vec<(String, Option<String>)>,
}

/// What an ALTER TEXT SEARCH CONFIGURATION does to its configuration.
#[derive(Clone, Debug)]
pub(crate) enum TsConfigAction {
    /// ADD MAPPING (`add`) or ALTER MAPPING FOR … WITH: the token types and the dictionaries.
    Map {
        add: bool,
        types: Vec<String>,
        dicts: Vec<String>,
    },
    /// ALTER MAPPING [FOR …] REPLACE: the token types, every one where none is named.
    Replace {
        types: Option<Vec<String>>,
        old: String,
        new: String,
    },
    /// DROP MAPPING [IF EXISTS] FOR ….
    Unmap { if_exists: bool, types: Vec<String> },
    Rename(String),
}

/// A syntax error at the token the cursor stands on.
fn syntax_at(c: &Cursor) -> Error {
    match c.peek() {
        Some(t) => Error::coded("42601", format!("syntax error at or near \"{t}\"")),
        None => Error::coded("42601", "syntax error at end of input"),
    }
}

/// Names separated by commas.
fn names(c: &mut Cursor) -> Result<Vec<String>> {
    let mut out = vec![c.name()?];
    while c.token(Token::Comma) {
        out.push(c.name()?);
    }
    Ok(out)
}

/// CREATE TEXT SEARCH CONFIGURATION name ( option [= value] [, …] ).
pub(super) fn create_config(c: &mut Cursor) -> Result<Form> {
    let name = c.name()?;
    if !c.token(Token::LParen) || c.peek() == Some(&Token::RParen) {
        return Err(syntax_at(c));
    }
    let mut options = Vec::new();
    loop {
        let key = c.ident()?;
        let value = match c.token(Token::Eq) {
            true => Some(match c.peek() {
                Some(Token::SingleQuotedString(_)) => c.string()?,
                _ => c.name()?,
            }),
            false => None,
        };
        options.push((key, value));
        if !c.token(Token::Comma) {
            break;
        }
    }
    if !c.token(Token::RParen) || !c.done() {
        return Err(syntax_at(c));
    }
    Ok(Form::CreateTsConfig(TsConfigRead { name, options }))
}

/// ALTER TEXT SEARCH CONFIGURATION name, one action.
pub(super) fn alter_config(c: &mut Cursor) -> Result<Form> {
    let name = c.name()?;
    let action = if c.kws(&["ADD", "MAPPING", "FOR"]) {
        let types = names(c)?;
        c.expect("WITH")?;
        TsConfigAction::Map {
            add: true,
            types,
            dicts: names(c)?,
        }
    } else if c.kws(&["ALTER", "MAPPING"]) {
        let types = match c.kw("FOR") {
            true => Some(names(c)?),
            false => None,
        };
        if c.kw("REPLACE") {
            let old = c.name()?;
            c.expect("WITH")?;
            TsConfigAction::Replace {
                types,
                old,
                new: c.name()?,
            }
        } else if let Some(types) = types {
            c.expect("WITH")?;
            TsConfigAction::Map {
                add: false,
                types,
                dicts: names(c)?,
            }
        } else {
            return Err(syntax_at(c));
        }
    } else if c.kws(&["DROP", "MAPPING"]) {
        let if_exists = c.kws(&["IF", "EXISTS"]);
        c.expect("FOR")?;
        TsConfigAction::Unmap {
            if_exists,
            types: names(c)?,
        }
    } else if c.kws(&["RENAME", "TO"]) {
        TsConfigAction::Rename(c.ident()?)
    } else if c.kws(&["SET", "SCHEMA"]) {
        return Err(Error::new(
            "ALTER TEXT SEARCH CONFIGURATION … SET SCHEMA is refused: a snail is exactly one \
             schema, and its text search configurations lie in it",
        ));
    } else if c.kws(&["OWNER", "TO"]) {
        return Err(Error::new(
            "ALTER TEXT SEARCH CONFIGURATION … OWNER TO is not read: a role is a running server's \
             own, and a snail has no server",
        ));
    } else {
        return Err(syntax_at(c));
    };
    if !c.done() {
        return Err(syntax_at(c));
    }
    Ok(Form::AlterTsConfig { name, action })
}

/// DROP TEXT SEARCH CONFIGURATION [IF EXISTS] name [, …] [CASCADE | RESTRICT].
pub(super) fn drop_config(c: &mut Cursor) -> Result<Form> {
    let if_exists = c.kws(&["IF", "EXISTS"]);
    let names = names(c)?;
    let cascade = c.kw("CASCADE");
    if !cascade {
        c.kw("RESTRICT");
    }
    if !c.done() {
        return Err(syntax_at(c));
    }
    Ok(Form::DropTsConfig {
        names,
        if_exists,
        cascade,
    })
}

fn no_config(written: &str) -> Error {
    Error::coded(
        "42704",
        format!("text search configuration \"{written}\" does not exist"),
    )
}

/// A token type of the default parser by its alias, as `getTokenTypes` finds it.
fn token_type(alias: &str) -> Result<i32> {
    crate::tsearch::token_type_of(alias)
        .ok_or_else(|| Error::coded("22023", format!("token type \"{alias}\" does not exist")))
}

/// A dictionary by its name, as `get_ts_dict_oid` finds it: a built-in one, in pg_catalog, the
/// file holding none of its own.
fn dictionary(written: &str, release: u8) -> Result<String> {
    let name = match written.split_once('.') {
        Some(("pg_catalog", n)) => n,
        Some(_) => written,
        None => written,
    };
    let held = crate::pgcatalog::built_in("pg_ts_dict", release)
        .iter()
        .any(|r| r.get("dictname").cloned().flatten().as_deref() == Some(name));
    match held {
        true => Ok(name.to_string()),
        false => Err(Error::coded(
            "42704",
            format!("text search dictionary \"{written}\" does not exist"),
        )),
    }
}

/// A built-in configuration's map, as pg_ts_config_map holds it: each token type with its
/// dictionaries by their names, in their order. None where pg_catalog holds no configuration of
/// the name.
fn built_in_map(name: &str, release: u8) -> Option<Vec<(i32, Vec<String>)>> {
    let num = |r: &std::collections::HashMap<&str, Option<String>>, k: &str| -> u32 {
        r.get(k).cloned().flatten().and_then(|v| v.parse().ok()).unwrap_or(0)
    };
    let oid = crate::pgcatalog::built_in("pg_ts_config", release)
        .iter()
        .find(|r| r.get("cfgname").cloned().flatten().as_deref() == Some(name))
        .map(|r| num(r, "oid"))?;
    let dicts: Vec<(u32, String)> = crate::pgcatalog::built_in("pg_ts_dict", release)
        .iter()
        .map(|r| (num(r, "oid"), r.get("dictname").cloned().flatten().unwrap_or_default()))
        .collect();
    let mut rows: Vec<(i32, u32, String)> = crate::pgcatalog::built_in("pg_ts_config_map", release)
        .iter()
        .filter(|r| num(r, "mapcfg") == oid)
        .map(|r| {
            let d = num(r, "mapdict");
            let dict = dicts.iter().find(|x| x.0 == d).map(|x| x.1.clone()).unwrap_or_default();
            (num(r, "maptokentype") as i32, num(r, "mapseqno"), dict)
        })
        .collect();
    rows.sort();
    let mut map: Vec<(i32, Vec<String>)> = Vec::new();
    for (t, _, d) in rows {
        match map.last_mut() {
            Some((at, ds)) if *at == t => ds.push(d),
            _ => map.push((t, vec![d])),
        }
    }
    Some(map)
}

impl Draft {
    /// The configuration of a qualified name, its place.
    fn config_at(&self, name: &str) -> Option<usize> {
        self.ts_configs.iter().position(|x| x.name == name)
    }

    /// A configuration's name as written, qualified: where it names no schema, by the first schema
    /// the search path finds holding one, else the snail's own; refused by name where that schema
    /// is another snail's.
    fn config_name(&self, written: &str) -> Result<String> {
        let name = match written.contains('.') {
            true => written.to_string(),
            false => crate::path::full_found(written, |f| self.config_at(f).is_some()).unwrap_or_else(|| {
                match &self.own {
                    Some(o) => format!("{o}.{written}"),
                    None => crate::oids::full(written),
                }
            }),
        };
        let schema = crate::oids::parts(&name).0;
        if is_beside(schema) || (written.contains('.') && self.own.as_deref().is_some_and(|o| o != schema)) {
            return Err(Error::new(format!(
                "text search configuration {written} is refused: it lies in the snail of schema \
                 \"{schema}\", and a snail's DDL reads its own objects"
            )));
        }
        Ok(name)
    }

    /// The OID of a configuration a statement names, as written.
    pub(super) fn config_oid(&self, written: &str) -> Result<u32> {
        let name = self.config_name(written)?;
        self.config_at(&name).ok_or_else(|| no_config(written))?;
        Ok(self.oids.of(&crate::oids::Object::TsConfig(name)).unwrap_or(0))
    }

    /// The map of a configuration a COPY names: the file's own, or a built-in one.
    fn config_copied(&self, written: &str) -> Result<Vec<(i32, Vec<String>)>> {
        let built_in = match written.split_once('.') {
            Some(("pg_catalog", n)) => Some(n),
            Some(_) => None,
            None => Some(written),
        };
        if let Some(map) = built_in.and_then(|n| built_in_map(n, self.release)) {
            return Ok(map);
        }
        let name = match written.contains('.') {
            true => Some(written.to_string()),
            false => crate::path::full_found(written, |f| self.config_at(f).is_some()),
        };
        match name.and_then(|n| self.config_at(&n)) {
            Some(at) => Ok(self.ts_configs[at].map.clone()),
            None => Err(no_config(written)),
        }
    }

    /// CREATE TEXT SEARCH CONFIGURATION, taken or refused as 18.6's DefineTSConfiguration takes it,
    /// in its order.
    pub(super) fn config_made(&mut self, r: TsConfigRead) -> Result<Vec<String>> {
        let name = self.config_name(&r.name)?;
        let (mut parser, mut copied) = (false, None);
        for (key, value) in &r.options {
            let required = || {
                value.clone().ok_or_else(|| Error::coded("42601", format!("{key} requires a parameter")))
            };
            match key.as_str() {
                "parser" => {
                    let p = required()?;
                    if !matches!(p.as_str(), "default" | "pg_catalog.default") {
                        return Err(Error::coded(
                            "42704",
                            format!("text search parser \"{p}\" does not exist"),
                        ));
                    }
                    parser = true;
                }
                "copy" => copied = Some(self.config_copied(&required()?)?),
                _ => {
                    return Err(Error::coded(
                        "42601",
                        format!("text search configuration parameter \"{key}\" not recognized"),
                    ))
                }
            }
        }
        if parser && copied.is_some() {
            return Err(Error::coded("42601", "cannot specify both PARSER and COPY options"));
        }
        if !parser && copied.is_none() {
            return Err(Error::coded("42P17", "text search parser is required"));
        }
        if self.config_at(&name).is_some() {
            let (schema, own) = crate::oids::parts(&name);
            let namespace = self.oids.of(&crate::oids::Object::Namespace(schema.to_string())).unwrap_or(0);
            return Err(Error::coded(
                "23505",
                format!(
                    "duplicate key value violates unique constraint \"pg_ts_config_cfgname_index\"\n\
                     DETAIL:  Key (cfgname, cfgnamespace)=({own}, {namespace}) already exists."
                ),
            ));
        }
        self.ts_configs.push(TsConfig {
            name,
            map: copied.unwrap_or_default(),
        });
        Ok(Vec::new())
    }

    /// ALTER TEXT SEARCH CONFIGURATION, as 18.6's AlterTSConfiguration takes it.
    pub(super) fn config_altered(&mut self, written: &str, action: TsConfigAction) -> Result<Vec<String>> {
        let name = self.config_name(written)?;
        let at = self.config_at(&name).ok_or_else(|| no_config(written))?;
        let release = self.release;
        let mut notices = Vec::new();
        match action {
            TsConfigAction::Map { add, types, dicts } => {
                let tokens = types.iter().map(|t| token_type(t)).collect::<Result<Vec<_>>>()?;
                let dicts = dicts.iter().map(|d| dictionary(d, release)).collect::<Result<Vec<_>>>()?;
                let oid = self.oids.of(&crate::oids::Object::TsConfig(name.clone())).unwrap_or(0);
                let map = &mut self.ts_configs[at].map;
                for t in tokens {
                    let held = map.iter().position(|(x, _)| *x == t);
                    match (held, add) {
                        (Some(_), true) => {
                            return Err(Error::coded(
                                "23505",
                                format!(
                                    "duplicate key value violates unique constraint \
                                     \"pg_ts_config_map_index\"\nDETAIL:  Key (mapcfg, \
                                     maptokentype, mapseqno)=({oid}, {t}, 1) already exists."
                                ),
                            ))
                        }
                        (Some(i), false) => map[i].1 = dicts.clone(),
                        (None, _) => map.push((t, dicts.clone())),
                    }
                }
                map.sort_by_key(|(t, _)| *t);
            }
            TsConfigAction::Replace { types, old, new } => {
                let tokens = match &types {
                    Some(ts) => Some(ts.iter().map(|t| token_type(t)).collect::<Result<Vec<_>>>()?),
                    None => None,
                };
                let (old, new) = (dictionary(&old, release)?, dictionary(&new, release)?);
                for (t, ds) in &mut self.ts_configs[at].map {
                    if tokens.as_ref().is_none_or(|ts| ts.contains(t)) {
                        for d in ds.iter_mut().filter(|d| **d == old) {
                            *d = new.clone();
                        }
                    }
                }
            }
            TsConfigAction::Unmap { if_exists, types } => {
                let tokens = types.iter().map(|t| token_type(t)).collect::<Result<Vec<_>>>()?;
                // Each type is looked for in the map as the statement found it: one named twice
                // is taken once.
                let map = &mut self.ts_configs[at].map;
                for (alias, t) in types.iter().zip(&tokens) {
                    if map.iter().any(|(x, _)| x == t) {
                        continue;
                    }
                    if !if_exists {
                        return Err(Error::coded(
                            "42704",
                            format!("mapping for token type \"{alias}\" does not exist"),
                        ));
                    }
                    notices.push(format!("mapping for token type \"{alias}\" does not exist, skipping"));
                }
                map.retain(|(x, _)| !tokens.contains(x));
            }
            TsConfigAction::Rename(to) => {
                let schema = crate::oids::parts(&name).0.to_string();
                let new = format!("{schema}.{to}");
                if self.config_at(&new).is_some() {
                    return Err(Error::coded(
                        "42710",
                        format!("text search configuration \"{to}\" already exists in schema \"{schema}\""),
                    ));
                }
                self.ts_configs[at].name = new.clone();
                self.renamed
                    .push((crate::oids::Object::TsConfig(name), crate::oids::Object::TsConfig(new)));
            }
        }
        Ok(notices)
    }

    /// DROP TEXT SEARCH CONFIGURATION: each configuration taken; IF EXISTS passing over one it
    /// finds none of.
    pub(super) fn configs_dropped(
        &mut self,
        names: &[String],
        if_exists: bool,
        cascade: bool,
    ) -> Result<Vec<String>> {
        let mut notices = Vec::new();
        let mut addrs = Vec::new();
        for written in names {
            let name = self.config_name(written)?;
            if self.config_at(&name).is_none() {
                if if_exists {
                    notices.push(format!(
                        "text search configuration \"{written}\" does not exist, skipping"
                    ));
                    continue;
                }
                return Err(no_config(written));
            }
            let oid = self.oids.of(&crate::oids::Object::TsConfig(name)).unwrap_or(0);
            addrs.push(crate::deparse::depend::Addr::of(crate::deparse::depend::TS_CONFIG, oid));
        }
        if addrs.is_empty() {
            return Ok(notices);
        }
        self.dropping(&addrs, cascade, notices)
    }
}
