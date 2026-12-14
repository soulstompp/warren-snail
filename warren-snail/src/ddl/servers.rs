//! CREATE, ALTER, DROP and COMMENT ON a SERVER, and CREATE, ALTER and DROP USER MAPPING, read as
//! 18.6's foreigncmds.c reads them: a server a row of pg_foreign_server over a wrapper the file
//! holds, a user mapping a row of pg_user_mapping for PUBLIC or a role of the release. A foreign
//! table over a server is refused by name (`beside_the_schemas`), its read being its wrapper's
//! handler's.

use super::wrappers::{options, options_applied, syntax_at, OptionItem};
use super::*;
use crate::catalog::{Mapping, Server};

/// A CREATE SERVER as written.
#[derive(Clone, Debug)]
pub(crate) struct ServerRead {
    name: String,
    if_not_exists: bool,
    kind: Option<String>,
    version: Option<String>,
    wrapper: String,
    options: Vec<OptionItem>,
}

/// What an ALTER SERVER does to its server.
#[derive(Clone, Debug)]
pub(crate) enum ServerAction {
    /// VERSION (none where not written, an inner none for NULL), then OPTIONS.
    Change(Option<Option<String>>, Vec<OptionItem>),
    Rename(String),
}

/// The role a user mapping is FOR: PUBLIC, or a role by its name.
#[derive(Clone, Debug)]
pub(crate) enum Role {
    Public,
    Named(String),
}

/// A CREATE, ALTER or DROP USER MAPPING as written.
#[derive(Clone, Debug)]
pub(crate) struct MappingRead {
    role: Role,
    server: String,
    options: Vec<OptionItem>,
    /// IF NOT EXISTS in a CREATE, IF EXISTS in a DROP.
    if_exists: bool,
}

/// A string constant, or NULL where `null` allows it.
fn text_or_null(c: &mut Cursor, null: bool) -> Result<Option<String>> {
    if null && c.kw("NULL") {
        return Ok(None);
    }
    c.string().map(Some)
}

/// CREATE SERVER [IF NOT EXISTS] name [TYPE '…'] [VERSION '…' | VERSION NULL] FOREIGN DATA WRAPPER
/// name [OPTIONS (…)].
pub(super) fn create_server(c: &mut Cursor) -> Result<Form> {
    let if_not_exists = c.kws(&["IF", "NOT", "EXISTS"]);
    let name = c.ident()?;
    let kind = match c.kw("TYPE") {
        true => Some(c.string()?),
        false => None,
    };
    let version = match c.kw("VERSION") {
        true => text_or_null(c, true)?,
        false => None,
    };
    if !c.kws(&["FOREIGN", "DATA", "WRAPPER"]) {
        return Err(syntax_at(c));
    }
    let wrapper = c.ident()?;
    let options = options(c, false)?;
    if !c.done() {
        return Err(syntax_at(c));
    }
    Ok(Form::CreateServer(ServerRead {
        name,
        if_not_exists,
        kind,
        version,
        wrapper,
        options,
    }))
}

/// ALTER SERVER name, its VERSION and its OPTIONS, or RENAME TO; OWNER TO refused by name.
pub(super) fn alter_server(c: &mut Cursor) -> Result<Form> {
    let name = c.ident()?;
    let action = if c.kws(&["RENAME", "TO"]) {
        ServerAction::Rename(c.ident()?)
    } else if c.kws(&["OWNER", "TO"]) {
        return Err(Error::new(
            "ALTER SERVER … OWNER TO is not read: a role is a running server's own, and a snail \
             has no server",
        ));
    } else {
        let version = match c.kw("VERSION") {
            true => Some(text_or_null(c, true)?),
            false => None,
        };
        let options = options(c, true)?;
        if version.is_none() && options.is_empty() {
            return Err(syntax_at(c));
        }
        ServerAction::Change(version, options)
    };
    if !c.done() {
        return Err(syntax_at(c));
    }
    Ok(Form::AlterServer { name, action })
}

/// DROP SERVER [IF EXISTS] name [, …] [CASCADE | RESTRICT].
pub(super) fn drop_server(c: &mut Cursor) -> Result<Form> {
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
    Ok(Form::DropServer {
        names,
        if_exists,
        cascade,
    })
}

/// FOR role SERVER name: PUBLIC (`"public"` too, as 18.6 reads it), or a role's name; the session's own role (USER, CURRENT_USER,
/// CURRENT_ROLE, SESSION_USER) refused by name.
fn role_and_server(c: &mut Cursor) -> Result<(Role, String)> {
    if !c.kw("FOR") {
        return Err(syntax_at(c));
    }
    let role = match c.peek() {
        Some(Token::Word(w)) if w.quote_style.is_none() => match w.value.to_lowercase().as_str() {
            "public" => {
                c.ident()?;
                Role::Public
            }
            k @ ("user" | "current_user" | "current_role" | "session_user") => {
                return Err(Error::new(format!(
                    "a user mapping FOR {} is refused: the session's role is the server's own, \
                     and its name is the server's",
                    k.to_uppercase()
                )));
            }
            _ => Role::Named(c.ident()?),
        },
        Some(Token::Word(w)) if w.value == "public" => {
            c.ident()?;
            Role::Public
        }
        _ => Role::Named(c.ident()?),
    };
    if !c.kw("SERVER") {
        return Err(syntax_at(c));
    }
    Ok((role, c.ident()?))
}

/// CREATE USER MAPPING [IF NOT EXISTS] FOR role SERVER name [OPTIONS (…)].
pub(super) fn create_mapping(c: &mut Cursor) -> Result<Form> {
    let if_exists = c.kws(&["IF", "NOT", "EXISTS"]);
    let (role, server) = role_and_server(c)?;
    let options = options(c, false)?;
    if !c.done() {
        return Err(syntax_at(c));
    }
    Ok(Form::CreateMapping(MappingRead {
        role,
        server,
        options,
        if_exists,
    }))
}

/// ALTER USER MAPPING FOR role SERVER name OPTIONS (…).
pub(super) fn alter_mapping(c: &mut Cursor) -> Result<Form> {
    let (role, server) = role_and_server(c)?;
    let options = options(c, true)?;
    if options.is_empty() || !c.done() {
        return Err(syntax_at(c));
    }
    Ok(Form::AlterMapping(MappingRead {
        role,
        server,
        options,
        if_exists: false,
    }))
}

/// DROP USER MAPPING [IF EXISTS] FOR role SERVER name.
pub(super) fn drop_mapping(c: &mut Cursor) -> Result<Form> {
    let if_exists = c.kws(&["IF", "EXISTS"]);
    let (role, server) = role_and_server(c)?;
    if !c.done() {
        return Err(syntax_at(c));
    }
    Ok(Form::DropMapping(MappingRead {
        role,
        server,
        options: Vec::new(),
        if_exists,
    }))
}

pub(super) fn server_not_found(name: &str) -> Error {
    Error::coded("42704", format!("server \"{name}\" does not exist"))
}

/// A role's name as MappingUserName gives it: `public` for PUBLIC.
pub(crate) fn role_name(user: u32, release: u8) -> String {
    match user {
        0 => "public".to_string(),
        oid => crate::textual::built_in_roles_of(release)
            .find(|r| r.0 == oid)
            .map_or_else(|| oid.to_string(), |r| r.1.to_string()),
    }
}

/// How 18.6's getObjectDescription names a user mapping.
pub(crate) fn mapping_words(m: &Mapping, release: u8) -> String {
    format!("user mapping for {} on server {}", role_name(m.user, release), m.server)
}

impl Draft {
    fn server_at(&self, name: &str) -> Option<usize> {
        self.servers.iter().position(|x| x.name == name)
    }

    /// The OID of a server, as COMMENT ON names it.
    pub(super) fn server_oid(&self, name: &str) -> Result<u32> {
        self.oids
            .of(&crate::oids::Object::Server(name.to_string()))
            .ok_or_else(|| server_not_found(name))
    }

    /// CREATE SERVER, in 18.6's order: its name, its wrapper, then its options.
    pub(super) fn server_made(&mut self, s: ServerRead) -> Result<Vec<String>> {
        if self.server_at(&s.name).is_some() {
            return match s.if_not_exists {
                true => Ok(vec![format!("server \"{}\" already exists, skipping", s.name)]),
                false => Err(Error::coded("42710", format!("server \"{}\" already exists", s.name))),
            };
        }
        if !self.wrappers.iter().any(|w| w.name == s.wrapper) {
            return Err(Error::coded(
                "42704",
                format!("foreign-data wrapper \"{}\" does not exist", s.wrapper),
            ));
        }
        let options = options_applied(Vec::new(), s.options)?;
        self.servers.push(Server {
            name: s.name,
            wrapper: s.wrapper,
            kind: s.kind,
            version: s.version,
            options,
            oid: None,
            on: None,
        });
        Ok(Vec::new())
    }

    /// ALTER SERVER: its version and options changed, or renamed keeping its OID, its user
    /// mappings following it.
    pub(super) fn server_altered(&mut self, name: &str, action: ServerAction) -> Result<Vec<String>> {
        use crate::oids::Object as O;
        let at = self.server_at(name).ok_or_else(|| server_not_found(name))?;
        match action {
            ServerAction::Rename(to) => {
                if self.server_at(&to).is_some() {
                    return Err(Error::coded("42710", format!("server \"{to}\" already exists")));
                }
                self.servers[at].name = to.clone();
                self.renamed.push((O::Server(name.to_string()), O::Server(to.clone())));
                let release = self.release;
                for m in self.mappings.iter_mut().filter(|m| m.server == name) {
                    let user = role_name(m.user, release);
                    self.renamed.push((
                        O::Mapping(name.to_string(), user.clone()),
                        O::Mapping(to.clone(), user),
                    ));
                    m.server = to.clone();
                }
            }
            ServerAction::Change(version, items) => {
                let now = self.servers[at].options.clone();
                let options = options_applied(now, items)?;
                let s = &mut self.servers[at];
                if let Some(v) = version {
                    s.version = v;
                }
                s.options = options;
            }
        }
        Ok(Vec::new())
    }

    /// DROP SERVER: each server named, refused where a user mapping depends on one unless CASCADE
    /// takes them too; IF EXISTS passing over one it finds none of.
    pub(super) fn server_dropped(&mut self, names: &[String], if_exists: bool, cascade: bool) -> Result<Vec<String>> {
        let mut notices = Vec::new();
        let mut taken: Vec<String> = Vec::new();
        for n in names {
            match self.server_at(n) {
                Some(_) => taken.push(n.clone()),
                None if if_exists => notices.push(format!("server \"{n}\" does not exist, skipping")),
                None => return Err(server_not_found(n)),
            }
        }
        let release = self.release;
        let lines: Vec<(String, String)> = self
            .mappings
            .iter()
            .filter(|m| taken.contains(&m.server))
            .map(|m| (mapping_words(m, release), format!("server {}", m.server)))
            .collect();
        notices.extend(dependents_said(&lines, &taken, cascade, |n| format!("server {n}"))?);
        self.mappings.retain(|m| !taken.contains(&m.server));
        self.servers.retain(|s| !taken.contains(&s.name));
        Ok(notices)
    }

    /// The servers and user mappings a wrapper's DROP takes, each with what it depends on, as 18.6
    /// reports them: each server in the order made, its user mappings after it.
    pub(super) fn on_wrappers(&self, wrappers: &[String]) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for s in self.servers.iter().filter(|s| wrappers.contains(&s.wrapper)) {
            out.push((format!("server {}", s.name), format!("foreign-data wrapper {}", s.wrapper)));
            for m in self.mappings.iter().filter(|m| m.server == s.name) {
                out.push((mapping_words(m, self.release), format!("server {}", s.name)));
            }
        }
        out
    }

    /// The servers on wrappers a DROP takes, and their user mappings, taken.
    pub(super) fn wrappers_dependents_taken(&mut self, wrappers: &[String]) {
        let servers: Vec<String> = self
            .servers
            .iter()
            .filter(|s| wrappers.contains(&s.wrapper))
            .map(|s| s.name.clone())
            .collect();
        self.mappings.retain(|m| !servers.contains(&m.server));
        self.servers.retain(|s| !servers.contains(&s.name));
    }

    /// The role a user mapping is FOR, by its OID: 0 for PUBLIC, a role of the release by its
    /// name, refused as 18.6 refuses one it does not hold.
    fn mapping_user(&self, role: &Role) -> Result<u32> {
        match role {
            Role::Public => Ok(0),
            Role::Named(name) => crate::textual::built_in_roles_of(self.release)
                .find(|r| r.1 == name)
                .map(|r| r.0)
                .ok_or_else(|| Error::coded("42704", format!("role \"{name}\" does not exist"))),
        }
    }

    fn mapping_at(&self, user: u32, server: &str) -> Option<usize> {
        self.mappings.iter().position(|m| m.user == user && m.server == server)
    }

    fn mapping_missing(&self, user: u32, server: &str) -> String {
        format!(
            "user mapping for \"{}\" does not exist for server \"{server}\"",
            role_name(user, self.release)
        )
    }

    /// CREATE USER MAPPING, in 18.6's order: its role, its server, one already there, its options.
    pub(super) fn mapping_made(&mut self, m: MappingRead) -> Result<Vec<String>> {
        let user = self.mapping_user(&m.role)?;
        if self.server_at(&m.server).is_none() {
            return Err(server_not_found(&m.server));
        }
        if self.mapping_at(user, &m.server).is_some() {
            let said = format!(
                "user mapping for \"{}\" already exists for server \"{}\"",
                role_name(user, self.release),
                m.server
            );
            return match m.if_exists {
                true => Ok(vec![format!("{said}, skipping")]),
                false => Err(Error::coded("42710", said)),
            };
        }
        let options = options_applied(Vec::new(), m.options)?;
        self.mappings.push(Mapping {
            user,
            server: m.server,
            options,
            oid: None,
            on: None,
        });
        Ok(Vec::new())
    }

    /// ALTER USER MAPPING: its options changed.
    pub(super) fn mapping_altered(&mut self, m: MappingRead) -> Result<Vec<String>> {
        let user = self.mapping_user(&m.role)?;
        if self.server_at(&m.server).is_none() {
            return Err(server_not_found(&m.server));
        }
        let at = self
            .mapping_at(user, &m.server)
            .ok_or_else(|| Error::coded("42704", self.mapping_missing(user, &m.server)))?;
        let now = self.mappings[at].options.clone();
        self.mappings[at].options = options_applied(now, m.options)?;
        Ok(Vec::new())
    }

    /// DROP USER MAPPING, as 18.6's RemoveUserMapping reads it: its role, its server, then the
    /// mapping, IF EXISTS passing over whichever it finds none of.
    pub(super) fn mapping_dropped(&mut self, m: MappingRead) -> Result<Vec<String>> {
        let user = match (self.mapping_user(&m.role), m.if_exists) {
            (Ok(u), _) => u,
            (Err(_), true) => {
                let Role::Named(n) = &m.role else { unreachable!() };
                return Ok(vec![format!("role \"{n}\" does not exist, skipping")]);
            }
            (Err(e), false) => return Err(e),
        };
        if self.server_at(&m.server).is_none() {
            return match m.if_exists {
                true => Ok(vec![format!("server \"{}\" does not exist, skipping", m.server)]),
                false => Err(server_not_found(&m.server)),
            };
        }
        let Some(at) = self.mapping_at(user, &m.server) else {
            let said = self.mapping_missing(user, &m.server);
            return match m.if_exists {
                true => Ok(vec![format!("{said}, skipping")]),
                false => Err(Error::coded("42704", said)),
            };
        };
        self.mappings.remove(at);
        Ok(Vec::new())
    }
}

/// What a DROP says of the objects depending on those it names, each with what it depends on: a
/// refusal naming each without CASCADE, with it a notice of what it takes. `of` names one named.
pub(super) fn dependents_said(
    lines: &[(String, String)],
    named: &[String],
    cascade: bool,
    of: impl Fn(&str) -> String,
) -> Result<Vec<String>> {
    if lines.is_empty() {
        return Ok(Vec::new());
    }
    if !cascade {
        let detail: Vec<String> = lines.iter().map(|(it, on)| format!("{it} depends on {on}")).collect();
        let what = match named {
            [one] => format!("cannot drop {} because other objects depend on it", of(one)),
            _ => "cannot drop desired object(s) because other objects depend on them".to_string(),
        };
        return Err(Error::coded(
            "2BP01",
            format!(
                "{what}\nDETAIL:  {}\nHINT:  Use DROP ... CASCADE to drop the dependent objects \
                 too.",
                detail.join("\n")
            ),
        ));
    }
    let detail: Vec<String> = lines.iter().map(|(it, _)| format!("drop cascades to {it}")).collect();
    Ok(vec![match detail.len() {
        1 => detail[0].clone(),
        n => format!("drop cascades to {n} other objects\nDETAIL:  {}", detail.join("\n")),
    }])
}

impl ServerRead {
    /// The wrapper it is over, as written.
    pub(super) fn wrapper_named(&self) -> &str {
        &self.wrapper
    }
}

impl MappingRead {
    /// The server it is on, as written.
    pub(super) fn server_named(&self) -> &str {
        &self.server
    }
}
