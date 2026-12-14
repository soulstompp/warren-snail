//! CREATE, ALTER, DROP and COMMENT ON a FOREIGN DATA WRAPPER, read as 18.6's foreigncmds.c reads
//! them, for a wrapper with no handler and no validator: a row of pg_foreign_data_wrapper and its
//! options. A handler or a validator is a function written in C, which a snail does not run.

use super::*;
use crate::catalog::Wrapper;

/// One item of an OPTIONS list: what it does, the option's name, and its value.
#[derive(Clone, Debug)]
pub(crate) enum OptionItem {
    Add(String, String),
    Set(String, String),
    Drop(String),
}

/// A CREATE FOREIGN DATA WRAPPER as written.
#[derive(Clone, Debug)]
pub(crate) struct WrapperRead {
    name: String,
    functions: Functions,
    options: Vec<OptionItem>,
}

/// What a HANDLER, NO HANDLER, VALIDATOR and NO VALIDATOR name: for each, none where it is not
/// written, an empty name for NO.
#[derive(Clone, Debug, Default)]
pub(crate) struct Functions {
    handler: Option<String>,
    validator: Option<String>,
    /// Whether one of the two is written twice.
    conflicting: bool,
}

/// What an ALTER FOREIGN DATA WRAPPER does to its wrapper.
#[derive(Clone, Debug)]
pub(crate) enum WrapperAction {
    Change(Functions, Vec<OptionItem>),
    Rename(String),
}

/// A syntax error at the token the cursor stands on.
pub(super) fn syntax_at(c: &Cursor) -> Error {
    match c.peek() {
        Some(t) => Error::coded("42601", format!("syntax error at or near \"{t}\"")),
        None => Error::coded("42601", "syntax error at end of input"),
    }
}

/// The HANDLER, NO HANDLER, VALIDATOR and NO VALIDATOR written, in any order.
fn functions(c: &mut Cursor) -> Result<Functions> {
    let mut f = Functions::default();
    loop {
        let no = c.is("NO");
        let (handler, word) = match (c.peek_at(usize::from(no)), no) {
            (t, _) if Cursor::word_is(t, "HANDLER") => (true, "HANDLER"),
            (t, _) if Cursor::word_is(t, "VALIDATOR") => (false, "VALIDATOR"),
            _ => return Ok(f),
        };
        if no {
            c.kw("NO");
        }
        c.kw(word);
        let name = match no {
            true => String::new(),
            false => c.name()?,
        };
        let slot = if handler { &mut f.handler } else { &mut f.validator };
        f.conflicting |= slot.is_some();
        *slot = Some(name);
    }
}

/// An OPTIONS list, where one is written: in CREATE each item a name and its value; in ALTER each
/// may say ADD, SET or DROP.
pub(super) fn options(c: &mut Cursor, alter: bool) -> Result<Vec<OptionItem>> {
    if !c.kw("OPTIONS") {
        return Ok(Vec::new());
    }
    c.expect_token(Token::LParen)?;
    let mut items = Vec::new();
    loop {
        let verb = match alter {
            true => ["ADD", "SET", "DROP"].into_iter().find(|v| {
                c.is(v) && matches!(c.peek_at(1), Some(Token::Word(_)))
            }),
            false => None,
        };
        if let Some(v) = verb {
            c.kw(v);
        }
        let name = c.ident()?;
        items.push(match verb {
            Some("DROP") => OptionItem::Drop(name),
            Some("SET") => OptionItem::Set(name, c.string()?),
            _ => OptionItem::Add(name, c.string()?),
        });
        if !c.token(Token::Comma) {
            break;
        }
    }
    if !c.token(Token::RParen) {
        return Err(syntax_at(c));
    }
    Ok(items)
}

/// CREATE FOREIGN DATA WRAPPER name [HANDLER … | NO HANDLER] [VALIDATOR … | NO VALIDATOR]
/// [OPTIONS (…)].
pub(super) fn create_wrapper(c: &mut Cursor) -> Result<Form> {
    let name = c.ident()?;
    let functions = functions(c)?;
    let options = options(c, false)?;
    if !c.done() {
        return Err(syntax_at(c));
    }
    Ok(Form::CreateWrapper(WrapperRead {
        name,
        functions,
        options,
    }))
}

/// ALTER FOREIGN DATA WRAPPER name, its functions and its OPTIONS, or RENAME TO; OWNER TO refused
/// by name.
pub(super) fn alter_wrapper(c: &mut Cursor) -> Result<Form> {
    let name = c.ident()?;
    let action = if c.kws(&["RENAME", "TO"]) {
        WrapperAction::Rename(c.ident()?)
    } else if c.kws(&["OWNER", "TO"]) {
        return Err(Error::new(
            "ALTER FOREIGN DATA WRAPPER … OWNER TO is not read: a role is a running server's own, \
             and a snail has no server",
        ));
    } else {
        let functions = functions(c)?;
        let options = options(c, true)?;
        if functions.handler.is_none() && functions.validator.is_none() && options.is_empty() {
            return Err(syntax_at(c));
        }
        WrapperAction::Change(functions, options)
    };
    if !c.done() {
        return Err(syntax_at(c));
    }
    Ok(Form::AlterWrapper { name, action })
}

/// DROP FOREIGN DATA WRAPPER [IF EXISTS] name [, …] [CASCADE | RESTRICT].
pub(super) fn drop_wrapper(c: &mut Cursor) -> Result<Form> {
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
    Ok(Form::DropWrapper {
        names,
        if_exists,
        cascade,
    })
}

/// A wrapper's functions as 18.6's parse_func_options reads them: each written once; a handler or
/// a validator a function refused by name, NO HANDLER and NO VALIDATOR what a snail's wrapper
/// holds already. True where NO HANDLER is written.
fn no_functions(f: &Functions, verb: &str) -> Result<bool> {
    if f.conflicting {
        return Err(Error::coded("42601", "conflicting or redundant options"));
    }
    for (what, named) in [("HANDLER", &f.handler), ("VALIDATOR", &f.validator)] {
        if let Some(n) = named.as_deref().filter(|n| !n.is_empty()) {
            return Err(Error::new(format!(
                "{verb} FOREIGN DATA WRAPPER … {what} {n} is refused: a wrapper's {} is a \
                 function written in C, which a snail does not run",
                what.to_lowercase()
            )));
        }
    }
    Ok(f.handler.is_some())
}

/// A wrapper's options once each item is read in its order, as 18.6's transformGenericOptions reads
/// them: ADD where the option is not there, SET and DROP where it is.
pub(super) fn options_applied(mut now: Vec<(String, String)>, items: Vec<OptionItem>) -> Result<Vec<(String, String)>> {
    for item in items {
        let at = |now: &[(String, String)], n: &str| now.iter().position(|(k, _)| k == n);
        match item {
            OptionItem::Add(n, v) => {
                if at(&now, &n).is_some() {
                    return Err(Error::coded("42710", format!("option \"{n}\" provided more than once")));
                }
                now.push((n, v));
            }
            OptionItem::Set(n, v) => match at(&now, &n) {
                Some(i) => now[i].1 = v,
                None => return Err(Error::coded("42704", format!("option \"{n}\" not found"))),
            },
            OptionItem::Drop(n) => match at(&now, &n) {
                Some(i) => {
                    now.remove(i);
                }
                None => return Err(Error::coded("42704", format!("option \"{n}\" not found"))),
            },
        }
    }
    Ok(now)
}

fn not_found(name: &str) -> Error {
    Error::coded("42704", format!("foreign-data wrapper \"{name}\" does not exist"))
}

impl Draft {
    /// The wrapper of a name, its place.
    fn wrapper_at(&self, name: &str) -> Option<usize> {
        self.wrappers.iter().position(|x| x.name == name)
    }

    /// The OID of a wrapper, as COMMENT ON names it.
    pub(super) fn wrapper_oid(&self, name: &str) -> Result<u32> {
        self.oids.of(&crate::oids::Object::Wrapper(name.to_string())).ok_or_else(|| not_found(name))
    }

    /// CREATE FOREIGN DATA WRAPPER, in 18.6's order: its name, then its functions, then its options.
    pub(super) fn wrapper_made(&mut self, w: WrapperRead) -> Result<Vec<String>> {
        if self.wrapper_at(&w.name).is_some() {
            return Err(Error::coded(
                "42710",
                format!("foreign-data wrapper \"{}\" already exists", w.name),
            ));
        }
        no_functions(&w.functions, "CREATE")?;
        let options = options_applied(Vec::new(), w.options)?;
        self.wrappers.push(Wrapper {
            name: w.name,
            options,
            oid: None,
        });
        Ok(Vec::new())
    }

    /// ALTER FOREIGN DATA WRAPPER: its options changed, or renamed keeping its OID.
    pub(super) fn wrapper_altered(&mut self, name: &str, action: WrapperAction) -> Result<Vec<String>> {
        let at = self.wrapper_at(name).ok_or_else(|| not_found(name))?;
        match action {
            WrapperAction::Rename(to) => {
                if self.wrapper_at(&to).is_some() {
                    return Err(Error::coded(
                        "42710",
                        format!("foreign-data wrapper \"{to}\" already exists"),
                    ));
                }
                self.wrappers[at].name = to.clone();
                for s in self.servers.iter_mut().filter(|s| s.wrapper == name) {
                    s.wrapper = to.clone();
                }
                self.renamed.push((
                    crate::oids::Object::Wrapper(name.to_string()),
                    crate::oids::Object::Wrapper(to),
                ));
                Ok(Vec::new())
            }
            WrapperAction::Change(functions, items) => {
                let no_handler = no_functions(&functions, "ALTER")?;
                let now = self.wrappers[at].options.clone();
                self.wrappers[at].options = options_applied(now, items)?;
                Ok(match no_handler {
                    true => vec![
                        "WARNING:  changing the foreign-data wrapper handler can change behavior \
                         of existing foreign tables"
                            .to_string(),
                    ],
                    false => Vec::new(),
                })
            }
        }
    }

    /// DROP FOREIGN DATA WRAPPER: each wrapper taken, refused where a server is over one unless
    /// CASCADE takes the servers and their user mappings too; IF EXISTS passing over one it finds
    /// none of.
    pub(super) fn wrapper_dropped(&mut self, names: &[String], if_exists: bool, cascade: bool) -> Result<Vec<String>> {
        let mut notices = Vec::new();
        for n in names {
            if self.wrapper_at(n).is_none() {
                if !if_exists {
                    return Err(not_found(n));
                }
                notices.push(format!("foreign-data wrapper \"{n}\" does not exist, skipping"));
            }
        }
        let taken: Vec<String> = names.iter().filter(|n| self.wrapper_at(n).is_some()).cloned().collect();
        let lines = self.on_wrappers(&taken);
        notices.extend(super::servers::dependents_said(&lines, &taken, cascade, |n| {
            format!("foreign-data wrapper {n}")
        })?);
        self.wrappers_dependents_taken(&taken);
        self.wrappers.retain(|x| !names.contains(&x.name));
        Ok(notices)
    }
}

/// The objects a statement names that a snail holds as its own beside its schema, each by what it
/// is and its name: none for one it makes. None for a statement naming no such object.
pub(crate) fn own_named(tokens: &[Token]) -> Option<Vec<(&'static str, String)>> {
    let Some(Ok(form)) = read(tokens) else {
        return None;
    };
    let wrapper = |n: String| ("foreign-data wrapper", n);
    let server = |n: String| ("server", n);
    Some(match form {
        Form::CreateWrapper(_) => Vec::new(),
        Form::CreateServer(s) => vec![wrapper(s.wrapper_named().to_string())],
        Form::AlterServer { name, .. } => vec![server(name)],
        Form::DropServer { names, .. } => names.into_iter().map(server).collect(),
        Form::CreateMapping(m) | Form::AlterMapping(m) | Form::DropMapping(m) => {
            vec![server(m.server_named().to_string())]
        }
        Form::Comment {
            target: Commented::Server(n),
            ..
        } => vec![server(n)],
        Form::CreatePublication(_) | Form::AlterPublication { .. } => {
            let mut named: Vec<(&'static str, String)> =
                super::publications::named_schemas(&form).into_iter().map(|s| ("schema", s)).collect();
            if let Form::AlterPublication { name, .. } = &form {
                named.push(("publication", name.clone()));
            }
            named
        }
        Form::DropPublication { names, .. } => names.into_iter().map(|n| ("publication", n)).collect(),
        Form::Comment {
            target: Commented::Publication(n),
            ..
        } => vec![("publication", n)],
        Form::AlterWrapper { name, .. } => vec![wrapper(name)],
        Form::DropWrapper { names, .. } => names.into_iter().map(wrapper).collect(),
        Form::Comment {
            target: Commented::Wrapper(n),
            ..
        } => vec![wrapper(n)],
        _ => return None,
    })
}

/// Whether a catalog holds an object `own_named` names.
pub(crate) fn holds_own(catalog: &crate::catalog::Catalog, what: &str, name: &str) -> bool {
    match what {
        "foreign-data wrapper" => catalog.wrappers.iter().any(|w| w.name == name),
        "server" => catalog.servers.iter().any(|s| s.name == name),
        "publication" => catalog.publications.iter().any(|p| p.name == name),
        "schema" => catalog.schema() == name,
        _ => false,
    }
}
