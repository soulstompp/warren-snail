//! The search path: the schemas a name no schema qualifies is looked for in, in turn, as the
//! session's `search_path` names them, and the schema a CREATE makes such a name in. Every name a
//! statement reads, writes or makes is found here, as PostgreSQL's namespace.c finds it.
//!
//! The catalog keys an object of `public` by its own name and any other by its schema and name;
//! `key` writes that key, and `found` reads a name as a statement writes it to the key of the
//! object it names.

use crate::{Error, Result};
use std::cell::RefCell;
use std::rc::Rc;

/// The search path a session begins with, as SHOW writes it.
pub(crate) const DEFAULT: &str = "\"$user\", public";

thread_local! {
    /// The search path the statement running reads its names under, as written; none for the
    /// default.
    static HELD: RefCell<Option<Rc<str>>> = const { RefCell::new(None) };
    /// The schema of the session's TEMP objects, `pg_temp_N`, where its first CREATE TEMP has made
    /// it: searched first for a relation or a type, never for a function or an operator.
    static TEMP: RefCell<Option<Rc<str>>> = const { RefCell::new(None) };
}

/// The session's TEMP schema held while a statement runs; the one before it put back after.
pub(crate) struct Temp(Option<Rc<str>>);

/// Holds `schema` as the session's TEMP schema until the guard goes; none where it has made none.
pub(crate) fn temp_held(schema: Option<&str>) -> Temp {
    Temp(TEMP.with(|t| t.replace(schema.map(Rc::from))))
}

impl Drop for Temp {
    fn drop(&mut self) {
        TEMP.with(|t| *t.borrow_mut() = self.0.take());
    }
}

/// The session's TEMP schema held, where it has made one.
pub(crate) fn temp() -> Option<Rc<str>> {
    TEMP.with(|t| t.borrow().clone())
}

/// Whether a schema is a session's TEMP schema, `pg_temp_` and its number.
pub(crate) fn is_temp(schema: &str) -> bool {
    schema
        .strip_prefix("pg_temp_")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The search path a statement reads under, held while it runs; the one before it put back after.
pub(crate) struct Held(Option<Rc<str>>);

/// Holds `value` as the search path of what runs until the guard goes; none for the default.
pub(crate) fn held(value: Option<&str>) -> Held {
    let value = value.filter(|v| *v != DEFAULT).map(Rc::from);
    Held(HELD.with(|h| h.replace(value)))
}

impl Drop for Held {
    fn drop(&mut self) {
        HELD.with(|h| *h.borrow_mut() = self.0.take());
    }
}

/// The search path held, as written; none where it is the default.
pub(crate) fn value() -> Option<Rc<str>> {
    HELD.with(|h| h.borrow().clone())
}

/// A search path's names, as PostgreSQL's SplitIdentifierString reads a list of them: separated by
/// commas and white space, a name in double quotes kept as written with each doubled quote one,
/// any other folded to lower case; each cut to the 63 bytes a name holds. None where the list is
/// not one.
pub(crate) fn listed(value: &str) -> Option<Vec<String>> {
    split(value, true)
}

/// A list setting's values as PostgreSQL's SplitGUCList reads one kept on a routine: as
/// SplitIdentifierString does, but each name kept as written, uncut. None where the list is not one.
pub(crate) fn values_listed(value: &str) -> Option<Vec<String>> {
    split(value, false)
}

fn split(value: &str, names: bool) -> Option<Vec<String>> {
    let space = |c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c');
    let mut out = Vec::new();
    let mut rest = value.trim_start_matches(space);
    if rest.is_empty() {
        return Some(out);
    }
    loop {
        let name = if let Some(after) = rest.strip_prefix('"') {
            let mut name = String::new();
            let mut at = after;
            loop {
                let end = at.find('"')?;
                name.push_str(&at[..end]);
                at = &at[end + 1..];
                match at.strip_prefix('"') {
                    Some(more) => {
                        name.push('"');
                        at = more;
                    }
                    None => break,
                }
            }
            rest = at;
            name
        } else {
            let end = rest.find(|c: char| c == ',' || space(c)).unwrap_or(rest.len());
            if end == 0 {
                return None;
            }
            let name = match names {
                true => rest[..end].to_ascii_lowercase(),
                false => rest[..end].to_string(),
            };
            rest = &rest[end..];
            name
        };
        out.push(if names { truncated(name) } else { name });
        rest = rest.trim_start_matches(space);
        match rest.strip_prefix(',') {
            Some(more) => rest = more.trim_start_matches(space),
            None if rest.is_empty() => return Some(out),
            None => return None,
        }
    }
}

/// A search path as set_config and the DDL take it, refused in PostgreSQL's words where it is no
/// list of names.
pub(crate) fn checked(value: &str) -> Result<&str> {
    match listed(value) {
        Some(_) => Ok(value),
        None => Err(Error::new(format!(
            "invalid value for parameter \"search_path\": \"{value}\"\nDETAIL:  List syntax is \
             invalid."
        ))),
    }
}

/// A name cut to the 63 bytes a name holds, at a character's end.
fn truncated(mut s: String) -> String {
    let mut at = crate::strings::NAME_BYTES.min(s.len());
    while !s.is_char_boundary(at) {
        at -= 1;
    }
    s.truncate(at);
    s
}

/// The schemas a name no schema qualifies is looked for in, in turn: the session's TEMP schema
/// first where it has one and the path does not name `pg_temp`, then `pg_catalog` where the path
/// does not name it, then each schema the path names that stands, once, `pg_temp` the TEMP
/// schema. `$user` names the role's own schema, and a snail has no role: it finds none.
pub(crate) fn searched(stands: impl Fn(&str) -> bool) -> Vec<String> {
    let named = named();
    let temp = temp();
    let mut out: Vec<String> = Vec::new();
    for n in named {
        let n = match (n.as_str(), &temp) {
            ("pg_temp", Some(t)) => t.to_string(),
            ("pg_temp", None) => continue,
            _ => n,
        };
        if n != "$user" && (stands(&n) || temp.as_deref() == Some(&*n)) && !out.contains(&n) {
            out.push(n);
        }
    }
    if !out.iter().any(|s| s == "pg_catalog") {
        out.insert(0, "pg_catalog".to_string());
    }
    if let Some(t) = temp {
        if !out.iter().any(|s| **s == *t) {
            out.insert(0, t.to_string());
        }
    }
    out
}

/// The schemas a function's or an operator's name is looked for in: those `searched` gives but the
/// session's TEMP schema, which a call finds a function in only by naming it.
pub(crate) fn searched_for_calls(stands: impl Fn(&str) -> bool) -> Vec<String> {
    let mut out = searched(stands);
    out.retain(|s| !is_temp(s));
    out
}

/// The schemas the search path names that stand, each once, in its order: what
/// current_schemas(false) answers, current_schema() its first. Refused by name where it names
/// pg_temp first, where PostgreSQL makes the session's own schema to answer, which a snail does
/// not hold.
pub(crate) fn explicit(what: &str, stands: impl Fn(&str) -> bool) -> Result<Vec<String>> {
    let named = named();
    let temp = temp();
    if temp.is_none() && named.first().is_some_and(|n| n == "pg_temp") {
        return Err(Error::new(format!(
            "{what} is refused: the search path names pg_temp first, a session's own schema, \
             which PostgreSQL makes to answer it, and this session has made none"
        )));
    }
    let mut out: Vec<String> = Vec::new();
    for n in named {
        let n = match (n.as_str(), &temp) {
            ("pg_temp", Some(t)) => t.to_string(),
            ("pg_temp", None) => continue,
            _ => n,
        };
        if n != "$user" && (stands(&n) || temp.as_deref() == Some(&*n)) && !out.contains(&n) {
            out.push(n);
        }
    }
    Ok(out)
}

/// The names the search path held lists, as written.
fn named() -> Vec<String> {
    match value() {
        Some(v) => listed(&v).unwrap_or_default(),
        None => vec!["$user".to_string(), "public".to_string()],
    }
}

/// The schema a CREATE makes an object its statement names with no schema in: the first schema
/// the path names that stands, `pg_temp` the session's TEMP schema. Refused where none does, in
/// PostgreSQL's words; and where `pg_temp` comes first and no session's TEMP schema is held, as in
/// a snail's own DDL, whose objects are kept in its file.
pub(crate) fn creation(what: &str, stands: impl Fn(&str) -> bool) -> Result<String> {
    for n in named() {
        if n == "pg_temp" {
            return match temp() {
                Some(t) => Ok(t.to_string()),
                None => Err(Error::new(format!(
                    "{what} is refused: the search path makes it in pg_temp first, a session's \
                     own schema, where an object is TEMP, and a snail's objects are kept in its \
                     file"
                ))),
            };
        }
        if n != "$user" && stands(&n) {
            return Ok(n);
        }
    }
    Err(Error::new("no schema has been selected to create in"))
}

/// The key the catalog holds an object of `schema` named `name` by: its own name in `public`, its
/// schema and name in any other, `pg_temp` the session's TEMP schema where it has one.
pub(crate) fn key(schema: &str, name: &str) -> String {
    match schema {
        "public" => name.to_string(),
        "pg_temp" => match temp() {
            Some(t) => format!("{t}.{name}"),
            None => format!("{schema}.{name}"),
        },
        _ => format!("{schema}.{name}"),
    }
}

/// The key of a name of the file's written by its schema, as `key` writes it; a name of one part
/// as written.
pub(crate) fn keyed(written: &str) -> String {
    match written.split_once('.') {
        Some((schema, name)) => key(schema, name),
        None => written.to_string(),
    }
}

/// A key written as a name the search path finds whatever it is: by its schema, each part
/// quoted. A statement the snail writes for itself names the file's objects so.
pub(crate) fn spelled(key: &str) -> String {
    let (schema, name) = parts(key);
    let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    format!("{}.{}", quote(schema), quote(name))
}

/// What a name a statement writes finds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Found {
    /// An object of the file, by the key the catalog holds it by.
    Own(String),
    /// One of PostgreSQL's own in `pg_catalog`, by its name.
    Release(String),
}

impl Found {
    /// The key of the file's object it finds.
    pub(crate) fn own(self) -> Option<String> {
        match self {
            Found::Own(k) => Some(k),
            Found::Release(_) => None,
        }
    }
}

/// The object a name a statement writes finds, its parts folded and joined by dots: by its schema
/// where it names one, else in each schema the search path searches in turn, the first that holds
/// one of that name. `stands` says whether a schema stands, `own` whether the file holds an
/// object of the kind by a key, `release` whether `pg_catalog` holds one by a name. None where
/// none is found, or the name has more than two parts.
pub(crate) fn found(
    written: &str,
    stands: impl Fn(&str) -> bool,
    own: impl Fn(&str) -> bool,
    release: impl Fn(&str) -> bool,
) -> Option<Found> {
    let in_schema = |schema: &str, name: &str| match schema {
        "pg_catalog" => release(name).then(|| Found::Release(name.to_string())),
        _ => {
            let k = key(schema, name);
            own(&k).then_some(Found::Own(k))
        }
    };
    match written.split_once('.') {
        Some((schema, name)) if !name.contains('.') => in_schema(schema, name),
        Some(_) => None,
        None => searched(stands)
            .iter()
            .find_map(|s| in_schema(s, written)),
    }
}

/// The function a call's name finds, as `found` finds an object, the session's TEMP schema searched
/// only where the call names it.
pub(crate) fn found_call(
    written: &str,
    stands: impl Fn(&str) -> bool,
    own: impl Fn(&str) -> bool,
    release: impl Fn(&str) -> bool,
) -> Option<Found> {
    match written.contains('.') || temp().is_none() {
        true => found(written, stands, own, release),
        false => searched_for_calls(stands).iter().find_map(|s| match s.as_str() {
            "pg_catalog" => release(written).then(|| Found::Release(written.to_string())),
            _ => {
                let k = key(s, written);
                own(&k).then_some(Found::Own(k))
            }
        }),
    }
}

/// The full name, schema then name, of an object a name a statement writes finds among those
/// `holds` says stand by their full names: in its schema where it names one, else in the first
/// schema the search path searches after pg_catalog holding it. None where none does.
pub(crate) fn full_found(written: &str, holds: impl Fn(&str) -> bool) -> Option<String> {
    match written.split_once('.') {
        Some(_) => holds(written).then(|| written.to_string()),
        None => searched(|_| true)
            .into_iter()
            .filter(|s| s != "pg_catalog")
            .map(|s| format!("{s}.{written}"))
            .find(|f| holds(f)),
    }
}

/// Whether a name a statement writes names the object the catalog keys by `key`, where the
/// statement reads that object alone: by its schema and name, or by its own name.
pub(crate) fn names_key(written: &str, key: &str) -> bool {
    match written.split_once('.') {
        Some((schema, name)) => self::key(schema, name) == key,
        None => parts(key).1 == written,
    }
}

/// The schema and name of a catalog's key.
pub(crate) fn parts(key: &str) -> (&str, &str) {
    key.rsplit_once('.').unwrap_or(("public", key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_path_is_read_as_postgresql_reads_its_list() {
        let l = |v: &str| listed(v);
        assert_eq!(l(""), Some(vec![]));
        assert_eq!(l("  "), Some(vec![]));
        assert_eq!(l("A,  b , \"C\""), Some(vec!["a".into(), "b".into(), "C".into()]));
        assert_eq!(l("\"$user\", public"), Some(vec!["$user".into(), "public".into()]));
        assert_eq!(l("\"a\"\"b\""), Some(vec!["a\"b".into()]));
        assert_eq!(l("a\"b"), Some(vec!["a\"b".into()]));
        assert_eq!(l("\"\""), Some(vec!["".into()]));
        assert_eq!(l("a b"), None);
        assert_eq!(l(",a"), None);
        assert_eq!(l("a,"), None);
        assert_eq!(l("\"a"), None);
        assert_eq!(l(&"x".repeat(70)), Some(vec!["x".repeat(63)]));
    }

    #[test]
    fn a_name_is_found_by_its_schema_or_along_the_path() {
        let stands = |s: &str| matches!(s, "public" | "s" | "pg_catalog");
        let own = |k: &str| matches!(k, "a" | "s.a" | "s.z");
        let release = |n: &str| n == "pg_class";
        let f = |w: &str| found(w, stands, own, release);
        assert_eq!(f("a"), Some(Found::Own("a".into())));
        assert_eq!(f("public.a"), Some(Found::Own("a".into())));
        assert_eq!(f("s.a"), Some(Found::Own("s.a".into())));
        assert_eq!(f("z"), None);
        assert_eq!(f("pg_class"), Some(Found::Release("pg_class".into())));
        assert_eq!(f("pg_catalog.pg_class"), Some(Found::Release("pg_class".into())));
        assert_eq!(f("x.y.a"), None);
        {
            let _p = held(Some("s, public"));
            assert_eq!(f("a"), Some(Found::Own("s.a".into())));
            assert_eq!(f("z"), Some(Found::Own("s.z".into())));
            assert_eq!(f("public.a"), Some(Found::Own("a".into())));
            assert_eq!(creation("CREATE TABLE q", stands).unwrap(), "s");
        }
        {
            let _p = held(Some("nosuch, \"$user\""));
            assert_eq!(f("a"), None);
            assert_eq!(f("pg_class"), Some(Found::Release("pg_class".into())));
            assert!(creation("CREATE TABLE q", stands).is_err());
        }
        {
            let _p = held(Some("pg_temp, public"));
            assert!(creation("CREATE TABLE q", stands).is_err());
        }
        assert_eq!(creation("CREATE TABLE q", stands).unwrap(), "public");
    }
}
