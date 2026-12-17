//! The reg* types: an oid that PostgreSQL prints and reads as the name of the object it names. The
//! snail carries the built-in objects of each release from 16 to 19, the OIDs below 12000 each
//! release fixes the same on every machine (`regs.txt`), and names them by the release the file's
//! OIDs came from; the file's own objects it names by the names its DDL gave them (`crate::oids`).
//! Any other OID, every role's among them, prints bare, and a name neither holds is refused.

use crate::{Error, Result};
use std::collections::HashMap;
use std::sync::OnceLock;

/// The releases whose built-in objects the snail carries.
pub const RELEASES: std::ops::RangeInclusive<u8> = 16..=19;

/// The release a file's OIDs came from unless it names another: the newest.
pub const LATEST: u8 = 19;

/// The OIDs below this one each release fixes the same on every machine (`FirstUnpinnedObjectId`);
/// initdb hands out those from it on as it goes, so they differ from machine to machine.
pub const FIXED_BELOW: u32 = 12000;

/// Which catalog a reg* type names its objects from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RegKind {
    Proc,
    Procedure,
    Oper,
    Operator,
    Class,
    Type,
    Role,
    Namespace,
    Collation,
    Config,
    Dictionary,
    Database,
}

impl RegKind {
    pub const ALL: [RegKind; 12] = [
        RegKind::Proc,
        RegKind::Procedure,
        RegKind::Oper,
        RegKind::Operator,
        RegKind::Class,
        RegKind::Type,
        RegKind::Role,
        RegKind::Namespace,
        RegKind::Collation,
        RegKind::Config,
        RegKind::Dictionary,
        RegKind::Database,
    ];

    /// The type's name in PostgreSQL.
    pub fn type_name(self) -> &'static str {
        match self {
            RegKind::Proc => "regproc",
            RegKind::Procedure => "regprocedure",
            RegKind::Oper => "regoper",
            RegKind::Operator => "regoperator",
            RegKind::Class => "regclass",
            RegKind::Type => "regtype",
            RegKind::Role => "regrole",
            RegKind::Namespace => "regnamespace",
            RegKind::Collation => "regcollation",
            RegKind::Config => "regconfig",
            RegKind::Dictionary => "regdictionary",
            RegKind::Database => "regdatabase",
        }
    }

    /// The kind whose type PostgreSQL names `name`.
    pub fn of_type_name(name: &str) -> Option<RegKind> {
        RegKind::ALL.into_iter().find(|k| k.type_name() == name)
    }

    /// The first release that has the type: regdatabase is 19's.
    pub fn since(self) -> u8 {
        match self {
            RegKind::Database => 19,
            _ => 16,
        }
    }

    /// Its section of the carried catalog: none for roles, which the snail never names.
    fn section(self) -> Option<&'static str> {
        Some(match self {
            RegKind::Proc => "proc",
            RegKind::Procedure => "procedure",
            RegKind::Oper => "oper",
            RegKind::Operator => "operator",
            RegKind::Class => "class",
            RegKind::Type => "type",
            RegKind::Role => return None,
            RegKind::Namespace => "namespace",
            RegKind::Collation => "collation",
            RegKind::Config => "config",
            RegKind::Dictionary => "dictionary",
            RegKind::Database => "database",
        })
    }

    /// What its objects are called in PostgreSQL's messages.
    fn object(self) -> &'static str {
        match self {
            RegKind::Proc | RegKind::Procedure => "function",
            RegKind::Oper | RegKind::Operator => "operator",
            RegKind::Class => "relation",
            RegKind::Type => "type",
            RegKind::Role => "role",
            RegKind::Namespace => "schema",
            RegKind::Collation => "collation",
            RegKind::Config => "text search configuration",
            RegKind::Dictionary => "text search dictionary",
            RegKind::Database => "database",
        }
    }
}

/// Whether PostgreSQL casts one reg* type to another: a function's two and an operator's two, each
/// to the other, binary-coercible.
pub fn casts_between(a: RegKind, b: RegKind) -> bool {
    use RegKind::*;
    matches!(
        (a, b),
        (Proc, Procedure) | (Procedure, Proc) | (Oper, Operator) | (Operator, Oper)
    )
}

/// Refuses a release the snail does not read or write, or one a kind is not yet in.
pub fn check_release(kind: Option<RegKind>, release: u8) -> Result<()> {
    if !RELEASES.contains(&release) {
        return Err(Error::new(format!(
            "PostgreSQL {release}: the snail reads and writes {} to {} only",
            RELEASES.start(),
            RELEASES.end()
        )));
    }
    match kind {
        Some(k) if release < k.since() => Err(Error::new(format!(
            "{} is PostgreSQL {}'s, and this file's OIDs came from {release}",
            k.type_name(),
            k.since()
        ))),
        _ => Ok(()),
    }
}

/// One row of the carried catalog: an OID, the releases that print it so, a bit a release from 16,
/// and its text.
struct Row {
    oid: u32,
    releases: u8,
    text: &'static str,
}

/// The releases a row's header names: all of them, or ranges such as `16-17,19`.
pub(crate) fn releases_of(spec: Option<&str>) -> u8 {
    let bit = |r: u8| 1u8 << (r - RELEASES.start());
    match spec {
        None => RELEASES.map(bit).fold(0, |a, b| a | b),
        Some(s) => s
            .split(',')
            .map(|part| match part.split_once('-') {
                Some((a, b)) => {
                    let (a, b): (u8, u8) = (a.parse().unwrap(), b.parse().unwrap());
                    (a..=b).map(bit).fold(0, |x, y| x | y)
                }
                None => bit(part.parse().unwrap()),
            })
            .fold(0, |a, b| a | b),
    }
}

/// The carried catalog, each section's rows by OID.
fn carried() -> &'static HashMap<&'static str, Vec<Row>> {
    static CARRIED: OnceLock<HashMap<&'static str, Vec<Row>>> = OnceLock::new();
    CARRIED.get_or_init(|| {
        let mut sections: HashMap<&'static str, Vec<Row>> = HashMap::new();
        let mut at = "";
        for line in include_str!("regs.txt").lines() {
            if let Some(name) = line.strip_prefix("= ") {
                at = name;
                continue;
            }
            let (head, text) = line
                .split_once('\t')
                .expect("a row of regs.txt holds a tab");
            let (oid, spec) = match head.split_once(' ') {
                Some((o, s)) => (o, Some(s)),
                None => (head, None),
            };
            sections.entry(at).or_default().push(Row {
                oid: oid.parse().expect("a row of regs.txt begins with an OID"),
                releases: releases_of(spec),
                text,
            });
        }
        for (section, row) in initdb_rows(&sections) {
            sections.entry(section).or_default().push(row);
        }
        for rows in sections.values_mut() {
            rows.sort_by_key(|r| r.oid);
        }
        sections
    })
}

/// The first OID initdb gives, from which the census reads nothing, and the first a database's own
/// objects take.
const INITDB_FIRST: u32 = 12000;
const INITDB_LAST: u32 = 16384;

/// The objects initdb makes from 12000 on, under each release, as the reg* types write them, drawn
/// from the carried catalog's rows: pg_catalog's views, its row types, its language and
/// dictionary functions and its text search configurations and dictionaries bare, as the search
/// path finds them; information_schema's and pg_toast's qualified by their schema, which it does
/// not search.
fn initdb_rows(census: &HashMap<&'static str, Vec<Row>>) -> Vec<(&'static str, Row)> {
    use crate::deparse::print::quote;
    type Fields = HashMap<&'static str, Option<String>>;
    let get = |r: &Fields, k: &str| r.get(k).cloned().flatten().unwrap_or_default();
    let num = |r: &Fields, k: &str| -> u32 { get(r, k).parse().unwrap_or(0) };
    let made = |oid: u32| (INITDB_FIRST..INITDB_LAST).contains(&oid);
    let mut out: Vec<(&'static str, Row)> = Vec::new();
    for release in RELEASES {
        let bit = 1u8 << (release - RELEASES.start());
        let mut add = |section: &'static str, oid: u32, text: String| {
            let text: &'static str = Box::leak(text.into_boxed_str());
            out.push((section, Row { oid, releases: bit, text }));
        };
        let schemas: HashMap<u32, String> = crate::pgcatalog::built_in("pg_namespace", release)
            .iter()
            .map(|r| (num(r, "oid"), get(r, "nspname")))
            .collect();
        let in_catalog = |schema: u32| schemas.get(&schema).is_none_or(|s| s == "pg_catalog");
        let named = |schema: u32, name: &str| match in_catalog(schema) {
            true => quote(name),
            false => format!("{}.{}", quote(&schemas[&schema]), quote(name)),
        };
        let mut spaces: Vec<(&u32, &String)> = schemas.iter().filter(|(o, _)| made(**o)).collect();
        spaces.sort();
        for (oid, name) in spaces {
            add("namespace", *oid, quote(name));
        }
        for r in crate::pgcatalog::built_in("pg_class", release) {
            if made(num(&r, "oid")) {
                add("class", num(&r, "oid"), named(num(&r, "relnamespace"), &get(&r, "relname")));
            }
        }
        let types = crate::pgcatalog::built_in("pg_type", release);
        let own: HashMap<u32, String> = types
            .iter()
            .filter(|r| made(num(r, "oid")))
            .map(|r| (num(r, "oid"), named(num(r, "typnamespace"), &get(r, "typname"))))
            .collect();
        for r in &types {
            let oid = num(r, "oid");
            if !made(oid) {
                continue;
            }
            // An array is written as its element's name and `[]`.
            let text = match (get(r, "typcategory").as_str(), own.get(&num(r, "typelem"))) {
                ("A", Some(element)) => format!("{element}[]"),
                _ => own[&oid].clone(),
            };
            add("type", oid, text);
            if in_catalog(num(r, "typnamespace")) {
                add("typname", oid, get(r, "typname"));
            }
            if num(r, "typarray") != 0 {
                add("array", oid, num(r, "typarray").to_string());
            }
        }
        // A function's arguments as the type section writes them.
        let census_type = |oid: u32| -> Option<String> {
            let rows = census.get("type")?;
            let from = rows.partition_point(|r| r.oid < oid);
            rows[from..]
                .iter()
                .take_while(|r| r.oid == oid)
                .find(|r| r.releases & bit != 0)
                .map(|r| r.text.to_string())
        };
        for r in crate::pgcatalog::built_in("pg_proc", release) {
            let oid = num(&r, "oid");
            if !made(oid) {
                continue;
            }
            let name = named(num(&r, "pronamespace"), &get(&r, "proname"));
            let args: Option<Vec<String>> = get(&r, "proargtypes")
                .split_whitespace()
                .map(|a| {
                    let t = a.parse().unwrap_or(0);
                    census_type(t).or_else(|| own.get(&t).cloned())
                })
                .collect();
            if let Some(args) = args {
                add("procedure", oid, format!("{name}({})", args.join(",")));
            }
            add("proc", oid, name);
        }
        let searched = [("pg_ts_config", "config", "cfg"), ("pg_ts_dict", "dictionary", "dict")];
        for (table, section, prefix) in searched {
            for r in crate::pgcatalog::built_in(table, release) {
                let oid = num(&r, "oid");
                if made(oid) {
                    let schema = num(&r, &format!("{prefix}namespace"));
                    add(section, oid, named(schema, &get(&r, &format!("{prefix}name"))));
                }
            }
        }
    }
    out
}

/// A section's text for an OID under a release, where the carried catalog holds one.
fn carried_text(section: &str, oid: u32, release: u8) -> Option<&'static str> {
    let rows = carried().get(section)?;
    let bit = 1u8 << release.checked_sub(*RELEASES.start())?;
    let from = rows.partition_point(|r| r.oid < oid);
    rows[from..]
        .iter()
        .take_while(|r| r.oid == oid)
        .find(|r| r.releases & bit != 0)
        .map(|r| r.text)
}

/// Every row of a section under a release: its OID and text.
fn carried_rows(section: &str, release: u8) -> impl Iterator<Item = (u32, &'static str)> + '_ {
    let bit = 1u8 << (release - RELEASES.start());
    carried()
        .get(section)
        .into_iter()
        .flatten()
        .filter(move |r| r.releases & bit != 0)
        .map(|r| (r.oid, r.text))
}

/// An OID of `kind` as PostgreSQL's output function writes it under `release`: a built-in object's
/// name from the carried catalog, by `pg_catalog` where a schema the search path searches before
/// it holds the held file's object of that name; an object of the file held its own name; 0 as
/// `-`, or `0` for an operator; any other OID bare.
pub fn reg_text(kind: RegKind, oid: u32, release: u8) -> String {
    if oid == 0 {
        return if matches!(kind, RegKind::Oper | RegKind::Operator) {
            "0".into()
        } else {
            "-".into()
        };
    }
    if oid >= crate::oids::FIRST {
        if let Ok(Some(o)) = crate::oids::held_object(oid) {
            if let Some(t) = file_text(kind, &o, release) {
                return t;
            }
        }
    }
    if kind == RegKind::Role {
        if let Some((_, name)) = crate::textual::built_in_roles_of(release).find(|r| r.0 == oid) {
            return name.to_string();
        }
    }
    let Some(text) = kind.section().and_then(|s| carried_text(s, oid, release)) else {
        return oid.to_string();
    };
    let make: fn(String) -> crate::oids::Object = match kind {
        RegKind::Type => crate::oids::Object::Type,
        RegKind::Class => crate::oids::Object::Class,
        RegKind::Collation => crate::oids::Object::Collation,
        _ => return text.to_string(),
    };
    let own = text.strip_suffix("[]").unwrap_or(text);
    let plain = !own.is_empty() && own.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    match plain && hidden_built_in(own, make) {
        true => format!("pg_catalog.{text}"),
        false => text.to_string(),
    }
}

/// Whether a schema the search path searches before pg_catalog holds the held file's object of a
/// built-in one's name, `make` making the object of a name in each: the built-in one is then
/// written by its schema.
fn hidden_built_in(own: &str, make: fn(String) -> crate::oids::Object) -> bool {
    for s in crate::path::searched(|_| true) {
        if s == "pg_catalog" {
            return false;
        }
        if crate::oids::held_oid(&make(format!("{s}.{own}"))).ok().flatten().is_some() {
            return true;
        }
    }
    false
}

/// Whether the search path finds the held file's object of the full name `name` by its own name
/// alone: no schema searched before its own holding one of that name, pg_catalog among them where
/// it holds one (`shadowed`), `make` making the object of a name in each.
fn found_alone(name: &str, shadowed: bool, make: impl Fn(String) -> crate::oids::Object) -> bool {
    let (schema, own) = crate::oids::parts(name);
    for s in crate::path::searched(|_| true) {
        if s == schema {
            return true;
        }
        if s == "pg_catalog" {
            if shadowed {
                return false;
            }
            continue;
        }
        if !schema_stands(&s).unwrap_or(false) {
            continue;
        }
        if crate::oids::held_oid(&make(format!("{s}.{own}"))).ok().flatten().is_some() {
            return false;
        }
    }
    false
}

/// A file's object named as PostgreSQL's output functions name it: bare where the search path
/// finds it by its name alone; otherwise qualified by its schema. None where it is no object of
/// `kind`.
fn file_text(kind: RegKind, o: &crate::oids::Object, release: u8) -> Option<String> {
    use crate::oids::Object as O;
    let q = crate::read::calls::quote_ident;
    let n = names(release);
    let shown = |name: &str, shadowed: bool| -> String {
        let (schema, own) = crate::oids::parts(name);
        let alone = match o {
            O::Class(_) => found_alone(name, shadowed, O::Class),
            O::Type(_) | O::Array(_) => found_alone(name, shadowed, O::Type),
            O::Collation(_) => found_alone(name, shadowed, O::Collation),
            O::TsConfig(_) => found_alone(name, shadowed, O::TsConfig),
            O::Proc(_, args) if kind == RegKind::Procedure => {
                found_alone(name, shadowed, |m| O::Proc(m, args.clone()))
            }
            // regproc by its name alone, whatever its arguments.
            _ => !shadowed && path_schemas().unwrap_or_default().into_iter().find(|s| {
                let m = format!("{s}.{own}");
                crate::oids::held_each(|oids| {
                    oids.each().any(|(_, x)| matches!(x, O::Proc(f, _) if *f == m))
                })
                .unwrap_or(false)
            }).as_deref() == Some(schema),
        };
        if alone {
            q(own)
        } else {
            format!("{}.{}", q(schema), q(own))
        }
    };
    let own = |name: &str| crate::oids::parts(name).1.to_string();
    let in_catalog = |section: &'static str, name: &str| {
        n.named
            .contains_key(&(section, "pg_catalog".to_string(), own(name)))
    };
    Some(match (kind, o) {
        (RegKind::Class, O::Class(name)) => shown(name, in_catalog("class", name)),
        (RegKind::Type, O::Type(name)) => shown(name, n.typnames.contains_key(&own(name))),
        (RegKind::Type, O::Array(name)) => {
            format!("{}[]", shown(name, n.typnames.contains_key(&own(name))))
        }
        (RegKind::Namespace, O::Namespace(name)) => q(name),
        (RegKind::Collation, O::Collation(name)) => shown(name, in_catalog("collation", name)),
        (RegKind::Config, O::TsConfig(name)) => shown(name, in_catalog("config", name)),
        (RegKind::Oper | RegKind::Operator, O::Operator(name, args)) => {
            // A symbol is never quoted; its schema is where the search path does not find it.
            let (schema, symbol) = crate::oids::parts(name);
            let alone = match kind {
                RegKind::Operator => {
                    let shadowed = n.signed.contains_key(&("operator", symbol.to_string(), args.clone()));
                    found_alone(name, shadowed, |m| O::Operator(m, args.clone()))
                }
                _ => {
                    !n.shared.contains_key(&("oper", symbol.to_string()))
                        && path_schemas().unwrap_or_default().into_iter().find(|s| {
                            let m = format!("{s}.{symbol}");
                            crate::oids::held_each(|oids| {
                                oids.each().any(|(_, x)| matches!(x, O::Operator(f, _) if *f == m))
                            })
                            .unwrap_or(false)
                        })
                        .as_deref()
                            == Some(schema)
                }
            };
            let named = match alone {
                true => symbol.to_string(),
                false => format!("{}.{symbol}", q(schema)),
            };
            match kind {
                // A type of the file's its key names written as regtype writes it.
                RegKind::Operator => format!("{named}({})", file_types_shown(args, release)),
                _ => named,
            }
        }
        (RegKind::Proc | RegKind::Procedure, O::Proc(name, args)) => {
            // regproc qualifies a name the search path finds more than one function of.
            let several = crate::oids::held_each(|oids| {
                oids.each()
                    .filter(|(_, x)| matches!(x, O::Proc(m, _) if m == name))
                    .count()
                    > 1
            })
            .unwrap_or(false);
            let shadowed = n.shared.contains_key(&("proc", own(name)));
            match kind {
                RegKind::Proc => shown(name, shadowed || several),
                // regprocedure qualifies a function pg_catalog holds one of its name and
                // arguments before.
                _ => format!(
                    "{}({})",
                    shown(name, in_catalog_signed(&own(name), args, release)),
                    file_types_shown(args, release)
                ),
            }
        }
        _ => return None,
    })
}

/// Arguments' types as a key names them, a type of the file's by its qualified name, each written
/// as regtype writes it.
fn file_types_shown(args: &str, release: u8) -> String {
    if args.is_empty() {
        return String::new();
    }
    args.split(',')
        .map(|a| match crate::oids::held_oid(&crate::oids::Object::Type(a.to_string())) {
            Ok(Some(oid)) => reg_text(RegKind::Type, oid, release),
            _ => a.to_string(),
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// Whether pg_catalog holds a function of the name and the arguments' types, written as
/// regprocedure writes them: one the search path finds before any of `public`'s.
fn in_catalog_signed(name: &str, args: &str, release: u8) -> bool {
    names(release)
        .signed
        .get(&("procedure", name.to_string(), args.to_string()))
        .and_then(|&oid| carried_text("procedure", oid, release))
        .and_then(signature)
        .is_some_and(|(f, _)| !f.contains('.'))
}

/// Whether pg_catalog holds a type of that name, under a release.
pub(crate) fn release_type(name: &str, release: u8) -> bool {
    names(release).typnames.contains_key(name)
}

/// The OID of pg_catalog's relation of exactly that name, under a release.
pub(crate) fn catalog_class(name: &str, release: u8) -> Option<u32> {
    names(release)
        .named
        .get(&("class", "pg_catalog".to_string(), name.to_string()))
        .copied()
}

/// The kind of object `pg_table_is_visible`, `pg_type_is_visible` and `pg_function_is_visible`
/// each ask of.
pub(crate) fn visibility_kind(name: &str) -> Option<RegKind> {
    match name {
        "pg_table_is_visible" => Some(RegKind::Class),
        "pg_type_is_visible" => Some(RegKind::Type),
        "pg_function_is_visible" => Some(RegKind::Procedure),
        _ => None,
    }
}

/// Whether the search path finds the relation, the type or the function an OID names by its name
/// alone, as PostgreSQL's visibility tests answer; none where the OID names no object of `kind`.
/// A built-in object is visible where it is pg_catalog's, by its carried row; a file's where
/// pg_catalog holds none of its name and no schema the path searches before its own holds one: a
/// type's array by the array's own name, `_` before its type's, and a function by its name and
/// its arguments.
pub(crate) fn is_visible(kind: RegKind, oid: u32, release: u8) -> Option<bool> {
    use crate::oids::Object as O;
    if oid >= crate::oids::FIRST {
        let o = crate::oids::held_object(oid).ok().flatten()?;
        let n = names(release);
        let own = |name: &str| crate::oids::parts(name).1.to_string();
        return match (kind, &o) {
            (RegKind::Class, O::Class(name)) => Some(found_alone(
                name,
                n.named
                    .contains_key(&("class", "pg_catalog".to_string(), own(name))),
                O::Class,
            )),
            (RegKind::Type, O::Type(name)) => Some(found_alone(
                name,
                n.typnames.contains_key(&own(name)),
                O::Type,
            )),
            (RegKind::Type, O::Array(name)) => Some(found_alone(
                name,
                n.typnames.contains_key(&format!("_{}", own(name))),
                O::Type,
            )),
            (RegKind::Procedure, O::Proc(name, args)) => Some(found_alone(
                name,
                in_catalog_signed(&own(name), args, release),
                |m| O::Proc(m, args.clone()),
            )),
            _ => None,
        };
    }
    let (table, namespace) = match kind {
        RegKind::Class => ("pg_class", "relnamespace"),
        RegKind::Type => ("pg_type", "typnamespace"),
        _ => ("pg_proc", "pronamespace"),
    };
    let row = crate::pgcatalog::built_in_by(table, "oid", oid, release)?;
    Some(row.get(namespace).cloned().flatten().as_deref() == Some(PG_CATALOG))
}

/// pg_catalog's OID, as a carried row writes it.
const PG_CATALOG: &str = "11";

/// A name the carried catalog does not hold, looked for among the held file's objects: in its
/// schema, or in each schema the search path searches after `pg_catalog` where it names none. A
/// schema that stands nowhere is refused first, as PostgreSQL's lookup of every kind of name but a
/// relation's refuses it.
fn file_named(
    parts: &[String],
    make: impl Fn(String) -> crate::oids::Object,
) -> Result<Option<u32>> {
    // `pg_temp` names the session's TEMP schema.
    let temp;
    let parts = match (parts, crate::path::temp()) {
        ([s, n], Some(t)) if s == "pg_temp" => {
            temp = [t.to_string(), n.clone()];
            &temp[..]
        }
        _ => parts,
    };
    match parts {
        [n] => {
            for s in path_schemas()? {
                let made = make(format!("{s}.{n}"));
                if let Some(oid) = crate::oids::held_oid(&made)? {
                    return Ok(Some(oid));
                }
                crate::oids::of_another_snail(&made)?;
            }
            Ok(None)
        }
        [s, n] if s != "pg_catalog" => {
            let made = make(format!("{s}.{n}"));
            let held = crate::oids::held_oid(&made)?;
            if held.is_none() {
                crate::oids::of_another_snail(&made)?;
            }
            if !matches!(made, crate::oids::Object::Class(_)) {
                schema_found(s)?;
            }
            Ok(held)
        }
        _ => Ok(None),
    }
}

/// A type of the file's a name of one part finds along the search path, pg_catalog in its place,
/// ahead of pg_catalog's of that name: none where pg_catalog comes first or the file holds none.
fn file_type_first(name: &str) -> Result<Option<u32>> {
    for s in crate::path::searched(|_| true) {
        if s == "pg_catalog" {
            return Ok(None);
        }
        if !schema_stands(&s)? {
            continue;
        }
        if let Some(oid) = crate::oids::held_oid(&crate::oids::Object::Type(format!("{s}.{name}")))? {
            return Ok(Some(oid));
        }
        if let Some(oid) = file_array_named(&[s.clone(), name.to_string()])? {
            return Ok(Some(oid));
        }
    }
    Ok(None)
}

/// The schema a type of the file's a name of one part finds along the search path, pg_catalog in
/// its place, ahead of pg_catalog's of that name: none where pg_catalog holds none of the name or
/// comes first, the file holds none, or no one file is held.
pub(crate) fn file_type_schema(name: &str) -> Option<String> {
    if !release_type(name, crate::read::handed::release_held()) {
        return None;
    }
    for s in crate::path::searched(|_| true) {
        if s == "pg_catalog" {
            return None;
        }
        if !schema_stands(&s).ok()? {
            continue;
        }
        let held = crate::oids::held_oid(&crate::oids::Object::Type(format!("{s}.{name}")));
        if held.ok()?.is_some() {
            return Some(s);
        }
    }
    None
}

/// A file's array type by the name PostgreSQL gives it, an underscore before its element's name;
/// none where the name holds no underscore first, or the file no such element.
fn file_array_named(parts: &[String]) -> Result<Option<u32>> {
    let Some((last, before)) = parts.split_last() else {
        return Ok(None);
    };
    let Some(element) = last.strip_prefix('_') else {
        return Ok(None);
    };
    let mut named = before.to_vec();
    named.push(element.to_string());
    file_named(&named, crate::oids::Object::Array)
}

/// The schemas current_schemas answers under the search path held: those it names that stand, in
/// its order, and pg_catalog first where `implicit` asks for every schema searched and the path
/// does not name it.
pub(crate) fn current_schemas(what: &str, implicit: bool) -> Result<Vec<String>> {
    let mut out = crate::path::explicit(what, |s| schema_stands(s).unwrap_or(false))?;
    if implicit && !out.iter().any(|s| s == "pg_catalog") {
        out.insert(0, "pg_catalog".to_string());
    }
    // The session's TEMP schema is searched first where the path does not name it.
    if let Some(t) = crate::path::temp().filter(|_| implicit) {
        if !out.iter().any(|s| **s == *t) {
            out.insert(0, t.to_string());
        }
    }
    Ok(out)
}

/// The schemas the search path searches for a name of the held file's, after `pg_catalog`.
fn path_schemas() -> Result<Vec<String>> {
    let mut stands = Vec::new();
    for s in crate::path::searched(|_| true) {
        if s != "pg_catalog" && schema_stands(&s)? {
            stands.push(s);
        }
    }
    Ok(stands)
}

/// Refuses a name in a schema that stands nowhere, as PostgreSQL's lookup of a type's, a function's
/// or a collation's name does, where a file is held to say which of its schemas stand.
pub(crate) fn schema_found(schema: &str) -> Result<()> {
    if crate::oids::held_each(|_| ()).is_none() || schema_stands(schema)? {
        return Ok(());
    }
    Err(no_schema(schema))
}

/// Whether a schema stands for a name to be found in: one of the release's, `public` until the
/// held file drops it; one the held file made; or the schema of a snail beside it in a session.
fn schema_stands(schema: &str) -> Result<bool> {
    let dropped = crate::oids::held_each(|o| o.public_dropped()).unwrap_or(false);
    let release = matches!(schema, "pg_catalog" | "pg_toast" | "information_schema")
        || (schema == "public" && !dropped);
    Ok(release
        || crate::ddl::is_beside(schema)
        || (schema == "pg_temp" && crate::path::temp().is_some())
        || crate::oids::held_oid(&crate::oids::Object::Namespace(schema.into()))?.is_some())
}

/// The refusal of a schema that stands nowhere, in PostgreSQL's words.
fn no_schema(schema: &str) -> Error {
    Error::new(format!("schema \"{schema}\" does not exist"))
}

/// White space as PostgreSQL's scanner takes it.
fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0b' | b'\x0c')
}

/// An identifier cut to the 63 bytes a name holds, at a character's end.
fn truncated(mut s: String) -> String {
    if s.len() > 63 {
        let mut at = 63;
        while !s.is_char_boundary(at) {
            at -= 1;
        }
        s.truncate(at);
    }
    s
}

/// A qualified name split as PostgreSQL's `SplitIdentifierString` splits it on dots: white space
/// around each part passed over, a quoted part kept as written with `""` as one quote, an unquoted
/// one lower-cased in ASCII; each cut to 63 bytes. None where the syntax is wrong or nothing is
/// named.
pub fn split_name(s: &str) -> Option<Vec<String>> {
    let b = s.as_bytes();
    let mut at = 0;
    while at < b.len() && is_space(b[at]) {
        at += 1;
    }
    if at == b.len() {
        return None;
    }
    let mut parts = Vec::new();
    loop {
        let part = if b[at] == b'"' {
            let mut name = Vec::new();
            at += 1;
            loop {
                let close = at + b[at..].iter().position(|&c| c == b'"')?;
                name.extend_from_slice(&b[at..close]);
                if b.get(close + 1) == Some(&b'"') {
                    name.push(b'"');
                    at = close + 2;
                } else {
                    at = close + 1;
                    break;
                }
            }
            String::from_utf8(name).ok()?
        } else {
            let start = at;
            while at < b.len() && b[at] != b'.' && !is_space(b[at]) {
                at += 1;
            }
            if at == start {
                return None;
            }
            s[start..at].to_ascii_lowercase()
        };
        parts.push(truncated(part));
        while at < b.len() && is_space(b[at]) {
            at += 1;
        }
        match b.get(at) {
            None => return Some(parts),
            Some(b'.') => {
                at += 1;
                while at < b.len() && is_space(b[at]) {
                    at += 1;
                }
            }
            Some(_) => return None,
        }
    }
}

/// What the carried catalog of one release answers names by.
#[derive(Default)]
struct Names {
    /// (section, schema, name) to its OID: the objects of one schema each name is unique in.
    named: HashMap<(&'static str, String, String), u32>,
    /// A function's or an operator's name to its OID, or none where several share it.
    shared: HashMap<(&'static str, String), Option<u32>>,
    /// (section, name, the argument types as their texts) to a function's or an operator's OID.
    signed: HashMap<(&'static str, String, String), u32>,
    /// A type's name to its OID, and each type's array.
    typnames: HashMap<String, u32>,
    arrays: HashMap<u32, u32>,
}

/// The name and the argument types of a function's or an operator's text, as `name(a,b)`.
fn signature(text: &str) -> Option<(String, String)> {
    let mut quoted = false;
    let open = text.bytes().position(|c| {
        if c == b'"' {
            quoted = !quoted;
        }
        c == b'(' && !quoted
    })?;
    let args = text[open + 1..].strip_suffix(')')?;
    Some((text[..open].to_string(), args.to_string()))
}

fn names(release: u8) -> &'static Names {
    static NAMES: OnceLock<Vec<Names>> = OnceLock::new();
    let all = NAMES.get_or_init(|| {
        RELEASES
            .map(|r| {
                let mut n = Names::default();
                for section in [
                    "class",
                    "collation",
                    "config",
                    "dictionary",
                    "namespace",
                    "database",
                ] {
                    for (oid, text) in carried_rows(section, r) {
                        let mut parts = split_name(text).expect("a carried name splits");
                        let name = parts.pop().unwrap();
                        let schema = parts.pop().unwrap_or_else(|| "pg_catalog".into());
                        n.named.insert((section, schema, name), oid);
                    }
                }
                for section in ["proc", "oper"] {
                    for (oid, text) in carried_rows(section, r) {
                        let parts = if section == "oper" {
                            text.split_once('.')
                                .map_or(vec![text.to_string()], |(s, o)| {
                                    vec![split_name(s).unwrap().remove(0), o.to_string()]
                                })
                        } else {
                            split_name(text).expect("a carried name splits")
                        };
                        // A function of a schema the search path does not find, by that schema.
                        if let [schema, own] = parts.as_slice() {
                            if section == "proc" && schema != "pg_catalog" {
                                n.named.insert((section, schema.clone(), own.clone()), oid);
                                continue;
                            }
                        }
                        let name = parts.last().unwrap().clone();
                        let e = n.shared.entry((section, name)).or_insert(Some(oid));
                        if parts.len() > 1 {
                            *e = None;
                        }
                    }
                }
                for section in ["procedure", "operator"] {
                    for (oid, text) in carried_rows(section, r) {
                        let (name, args) = signature(text).expect("a carried signature");
                        let name = if section == "procedure" {
                            let mut parts = split_name(&name).unwrap();
                            if let [schema, own] = parts.as_slice() {
                                if schema != "pg_catalog" {
                                    let signed = format!("{own}({args})");
                                    n.named.insert((section, schema.clone(), signed), oid);
                                    continue;
                                }
                            }
                            parts.pop().unwrap()
                        } else {
                            name
                        };
                        n.signed.insert((section, name, args), oid);
                    }
                }
                // A type of a schema the search path does not find, by that schema.
                for (oid, text) in carried_rows("type", r) {
                    if oid < INITDB_FIRST || text.ends_with("[]") {
                        continue;
                    }
                    if let Some([schema, own]) = split_name(text).as_deref() {
                        n.named.insert(("type", schema.clone(), own.clone()), oid);
                    }
                }
                for (oid, text) in carried_rows("typname", r) {
                    n.typnames.insert(text.to_string(), oid);
                }
                for (oid, text) in carried_rows("array", r) {
                    n.arrays.insert(oid, text.parse().unwrap());
                }
                n
            })
            .collect()
    });
    &all[(release - RELEASES.start()) as usize]
}

/// The refusal of a name neither the carried catalog nor the file holds.
fn unknown(kind: RegKind, name: &str, release: u8) -> Error {
    Error::new(format!(
        "{} \"{name}\" does not exist, among PostgreSQL {release}'s built-in objects and the file's \
         own",
        kind.object()
    ))
}

/// A value of `kind` read as PostgreSQL's input function reads it, under the catalog of `release`:
/// `-` as 0 (to regoper and regoperator an operator's name), all digits as an oid, any other text as
/// a built-in object's name.
pub fn reg_parse(kind: RegKind, s: &str, release: u8) -> Result<u32> {
    check_release(Some(kind), release)?;
    let operator = matches!(kind, RegKind::Oper | RegKind::Operator);
    if s == "-" && !operator {
        return Ok(0);
    }
    if s.as_bytes().first().is_some_and(u8::is_ascii_digit) && s.bytes().all(|c| c.is_ascii_digit())
    {
        return Ok(crate::scalars::unsigned_in(s, 32, "oid")? as u32);
    }
    let n = names(release);
    let syntax = || Error::new("invalid name syntax");
    match kind {
        RegKind::Type => typed_along_path(s, release),
        RegKind::Procedure | RegKind::Operator => {
            let (parts, args) = name_and_args(s, operator, release)?;
            // A built-in function of a schema the search path does not find, by that schema.
            if let ([schema, own], false) = (parts.as_slice(), operator) {
                let texts: Option<Vec<&str>> = args
                    .iter()
                    .map(|a| a.and_then(|t| carried_text("type", t, release)))
                    .collect();
                let signed = texts.map(|t| format!("{own}({})", t.join(",")));
                if let Some(oid) = signed.and_then(|g| n.named.get(&("procedure", schema.clone(), g))) {
                    return Ok(*oid);
                }
            }
            if !operator {
                // A function of the file's, by its name and its arguments' types, a type of the
                // file's by its qualified name.
                let texts: Option<Vec<String>> = args
                    .iter()
                    .map(|a| {
                        a.map(|t| match crate::oids::held_object(t) {
                            Ok(Some(crate::oids::Object::Type(full))) => full,
                            _ => reg_text(RegKind::Type, t, release),
                        })
                    })
                    .collect();
                if let Some(texts) = texts {
                    let joined = texts.join(",");
                    if let Some(oid) =
                        file_named(&parts, |n| crate::oids::Object::Proc(n, joined.clone()))?
                    {
                        return Ok(oid);
                    }
                }
            }
            if operator && args.len() == 2 {
                // An operator of the file's, by its symbol and its arguments' types.
                // A type of the file's by its qualified name, as the operator's key names it.
                let texts: Vec<String> = args
                    .iter()
                    .map(|a| {
                        a.map_or("NONE".to_string(), |t| match crate::oids::held_object(t) {
                            Ok(Some(crate::oids::Object::Type(full))) => full,
                            _ => reg_text(RegKind::Type, t, release),
                        })
                    })
                    .collect();
                let joined = texts.join(",");
                if let Some(oid) = file_named(&parts, |n| crate::oids::Object::Operator(n, joined.clone()))? {
                    return Ok(oid);
                }
            }
            let name = in_catalog(&parts).ok_or_else(|| unknown(kind, s, release))?;
            if operator {
                if args.len() == 1 {
                    return Err(Error::new("missing argument"));
                }
                if args.len() != 2 {
                    return Err(Error::new("too many arguments"));
                }
            }
            let texts: Vec<String> = args
                .iter()
                .map(|a| match a {
                    None => Some("NONE".to_string()),
                    Some(t) => carried_text("type", *t, release).map(str::to_string),
                })
                .collect::<Option<_>>()
                .ok_or_else(|| unknown(kind, s, release))?;
            let section = if operator { "operator" } else { "procedure" };
            n.signed
                .get(&(section, name, texts.join(",")))
                .copied()
                .ok_or_else(|| unknown(kind, s, release))
        }
        RegKind::Proc | RegKind::Oper => {
            let parts = split_name(s).ok_or_else(syntax)?;
            let section = if operator { "oper" } else { "proc" };
            if let [schema, own] = parts.as_slice() {
                if let Some(oid) = n.named.get(&(section, schema.clone(), own.clone())) {
                    return Ok(*oid);
                }
            }
            let carried = in_catalog(&parts).and_then(|name| n.shared.get(&(section, name)));
            match carried {
                Some(Some(oid)) => Ok(*oid),
                Some(None) if operator => {
                    Err(Error::new(format!("more than one operator named {s}")))
                }
                Some(None) => Err(Error::new(format!("more than one function named \"{s}\""))),
                None if !operator => match file_procs(&parts)?.as_slice() {
                    [oid] => Ok(*oid),
                    [] => Err(unknown(kind, s, release)),
                    _ => Err(Error::new(format!("more than one function named \"{s}\""))),
                },
                None => match file_opers(&parts)?.as_slice() {
                    [oid] => Ok(*oid),
                    [] => Err(unknown(kind, s, release)),
                    _ => Err(Error::new(format!("more than one operator named {s}"))),
                },
            }
        }
        RegKind::Role => {
            let parts = split_name(s).ok_or_else(syntax)?;
            if parts.len() != 1 {
                return Err(syntax());
            }
            if let Some((oid, _)) = crate::textual::built_in_roles_of(release).find(|r| r.1 == parts[0]) {
                return Ok(oid);
            }
            Err(Error::coded("42704", format!("role \"{}\" does not exist", parts[0])))
        }
        RegKind::Namespace | RegKind::Database => {
            let parts = split_name(s).ok_or_else(syntax)?;
            if parts.len() != 1 {
                return Err(syntax());
            }
            let section = kind.section().unwrap();
            if kind == RegKind::Namespace && parts[0] == "public" {
                // public as the held file has it: the release's, or the one made again; the
                // release's where the snail is another schema, as a built-in object is named.
                if let Some(Some(public)) = crate::oids::held_each(|o| o.public()) {
                    return Ok(public);
                }
            }
            if let Some(oid) = n
                .named
                .get(&(section, "pg_catalog".to_string(), parts[0].clone()))
            {
                return Ok(*oid);
            }
            if kind == RegKind::Namespace {
                if let Some(oid) =
                    crate::oids::held_oid(&crate::oids::Object::Namespace(parts[0].clone()))?
                {
                    return Ok(oid);
                }
                return Err(no_schema(&parts[0]));
            }
            Err(unknown(kind, &parts[0], release))
        }
        RegKind::Class | RegKind::Collation | RegKind::Config | RegKind::Dictionary => {
            qualified(kind, s, release)
        }
    }
}

/// Whether the release holds a built-in object of the kind by its schema and name.
pub(crate) fn built_in(kind: RegKind, schema: &str, name: &str, release: u8) -> bool {
    kind.section().is_some_and(|section| {
        names(release)
            .named
            .contains_key(&(section, schema.to_string(), name.to_string()))
    })
}

/// An object named by a name its schema may qualify, unqualified found in pg_catalog, where every
/// built-in one the search path finds lies.
fn qualified(kind: RegKind, s: &str, release: u8) -> Result<u32> {
    let mut parts = split_name(s).ok_or_else(|| Error::new("invalid name syntax"))?;
    let shown = parts.join(".");
    if parts.len() > 2 {
        return Err(unknown(kind, &shown, release));
    }
    let given = parts.clone();
    let name = parts.pop().unwrap();
    let schema = parts.pop().unwrap_or_else(|| "pg_catalog".into());
    if let Some(oid) = names(release)
        .named
        .get(&(kind.section().unwrap(), schema, name))
    {
        return Ok(*oid);
    }
    let made = match kind {
        RegKind::Class => file_named(&given, crate::oids::Object::Class)?,
        RegKind::Collation => file_named(&given, crate::oids::Object::Collation)?,
        RegKind::Config => file_named(&given, crate::oids::Object::TsConfig)?,
        _ => None,
    };
    made.ok_or_else(|| unknown(kind, &shown, release))
}

/// The file's functions of a name, in its schema, or in the first schema the search path searches
/// that holds one where it names none.
fn file_procs(parts: &[String]) -> Result<Vec<u32>> {
    file_of(parts, false)
}

/// The file's operators of a symbol, found as `file_procs` finds functions.
fn file_opers(parts: &[String]) -> Result<Vec<u32>> {
    file_of(parts, true)
}

fn file_of(parts: &[String], operator: bool) -> Result<Vec<u32>> {
    let names = match parts {
        [n] => path_schemas()?.iter().map(|s| format!("{s}.{n}")).collect(),
        [s, n] if s != "pg_catalog" => vec![format!("{s}.{n}")],
        _ => return Ok(Vec::new()),
    };
    // Several snails name no object of theirs.
    crate::oids::held_oid(&crate::oids::Object::Namespace(String::new()))?;
    if let [s, _] = parts {
        schema_found(s)?;
    }
    for name in names {
        let found: Vec<u32> = crate::oids::held_each(|o| {
            o.each()
                .filter(|(_, x)| match x {
                    crate::oids::Object::Proc(m, _) => !operator && *m == name,
                    crate::oids::Object::Operator(m, _) => operator && *m == name,
                    _ => false,
                })
                .map(|(oid, _)| oid)
                .collect()
        })
        .unwrap_or_default();
        if !found.is_empty() {
            return Ok(found);
        }
    }
    Ok(Vec::new())
}

/// A text cast to a regclass, as PostgreSQL's `text_regclass` reads it: a relation's name alone,
/// never `-` or a number.
pub fn class_of_text(s: &str, release: u8) -> Result<u32> {
    qualified(RegKind::Class, s, release)
}

/// A function's or an operator's name as the carried catalog names it: unqualified, or qualified
/// by pg_catalog, where every built-in function and operator lies.
fn in_catalog(parts: &[String]) -> Option<String> {
    match parts {
        [name] => Some(name.clone()),
        [schema, name] if schema == "pg_catalog" => Some(name.clone()),
        _ => None,
    }
}

/// A function's or an operator's name and its argument types, as PostgreSQL's
/// `parseNameAndArgTypes` reads them: `name(type, …)`, `NONE` for an operator's missing side.
fn name_and_args(s: &str, operator: bool, release: u8) -> Result<(Vec<String>, Vec<Option<u32>>)> {
    let wrong = |m: &str| Error::new(m.to_string());
    let b = s.as_bytes();
    let mut quoted = false;
    let open = b
        .iter()
        .position(|&c| {
            if c == b'"' {
                quoted = !quoted;
            }
            c == b'(' && !quoted
        })
        .ok_or_else(|| wrong("expected a left parenthesis"))?;
    let parts = split_name(&s[..open]).ok_or_else(|| wrong("invalid name syntax"))?;
    let rest = s[open + 1..].trim_end_matches(|c: char| c.is_ascii() && is_space(c as u8));
    let inner = rest
        .strip_suffix(')')
        .ok_or_else(|| wrong("expected a right parenthesis"))?;
    let mut args = Vec::new();
    let ib = inner.as_bytes();
    let mut at = 0;
    let mut had_comma = false;
    loop {
        while at < ib.len() && is_space(ib[at]) {
            at += 1;
        }
        if at == ib.len() {
            if had_comma {
                return Err(wrong("expected a type name"));
            }
            break;
        }
        let start = at;
        let (mut quoted, mut depth) = (false, 0i32);
        while at < ib.len() {
            match ib[at] {
                b'"' => quoted = !quoted,
                b',' if !quoted && depth == 0 => break,
                b'(' | b'[' if !quoted => depth += 1,
                b')' | b']' if !quoted => depth -= 1,
                _ => {}
            }
            at += 1;
        }
        if quoted || depth != 0 {
            return Err(wrong("improper type name"));
        }
        let name = inner[start..at].trim_end_matches(|c: char| c.is_ascii() && is_space(c as u8));
        had_comma = at < ib.len();
        if had_comma {
            at += 1;
        }
        args.push(if operator && name.eq_ignore_ascii_case("none") {
            None
        } else {
            Some(type_oid(name, release)?)
        });
    }
    Ok((parts, args))
}

/// PostgreSQL's reserved keywords: never a type's name unquoted.
const RESERVED: &[&str] = &[
    "all",
    "analyse",
    "analyze",
    "and",
    "any",
    "array",
    "as",
    "asc",
    "asymmetric",
    "both",
    "case",
    "cast",
    "check",
    "collate",
    "column",
    "constraint",
    "create",
    "current_catalog",
    "current_date",
    "current_role",
    "current_time",
    "current_timestamp",
    "current_user",
    "default",
    "deferrable",
    "desc",
    "distinct",
    "do",
    "else",
    "end",
    "except",
    "false",
    "fetch",
    "for",
    "foreign",
    "from",
    "grant",
    "group",
    "having",
    "in",
    "initially",
    "intersect",
    "into",
    "lateral",
    "leading",
    "limit",
    "localtime",
    "localtimestamp",
    "not",
    "null",
    "offset",
    "on",
    "only",
    "or",
    "order",
    "placing",
    "primary",
    "references",
    "returning",
    "select",
    "session_user",
    "some",
    "symmetric",
    "system_user",
    "table",
    "then",
    "to",
    "trailing",
    "true",
    "union",
    "unique",
    "user",
    "using",
    "variadic",
    "when",
    "where",
    "window",
    "with",
];

/// PostgreSQL's keywords that may name a column but not a type unquoted, past those that begin a
/// type's own spelling.
const COLUMN_NAMES: &[&str] = &[
    "between",
    "coalesce",
    "exists",
    "extract",
    "greatest",
    "grouping",
    "inout",
    "json_array",
    "json_arrayagg",
    "json_exists",
    "json_object",
    "json_objectagg",
    "json_query",
    "json_scalar",
    "json_serialize",
    "json_table",
    "json_value",
    "least",
    "merge_action",
    "none",
    "normalize",
    "nullif",
    "out",
    "overlay",
    "position",
    "precision",
    "row",
    "setof",
    "substring",
    "treat",
    "trim",
    "values",
    "xmlattributes",
    "xmlconcat",
    "xmlelement",
    "xmlexists",
    "xmlforest",
    "xmlnamespaces",
    "xmlparse",
    "xmlpi",
    "xmlroot",
    "xmlserialize",
    "xmltable",
];

#[derive(Clone, Debug, PartialEq)]
enum Token {
    /// A name: lower-cased where unquoted, and whether it was quoted.
    Word(String, bool),
    Int(i64),
    Other(u8),
}

/// A type's name cut into words, numbers and marks as PostgreSQL's scanner cuts it.
fn tokens(s: &str) -> Result<Vec<Token>> {
    let invalid = || Error::new(format!("invalid type name \"{s}\""));
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < b.len() {
        let c = b[at];
        if is_space(c) {
            at += 1;
        } else if c == b'"' {
            let mut name = Vec::new();
            at += 1;
            loop {
                let close = at
                    + b[at..]
                        .iter()
                        .position(|&x| x == b'"')
                        .ok_or_else(invalid)?;
                name.extend_from_slice(&b[at..close]);
                if b.get(close + 1) == Some(&b'"') {
                    name.push(b'"');
                    at = close + 2;
                } else {
                    at = close + 1;
                    break;
                }
            }
            if name.is_empty() {
                return Err(Error::new("zero-length delimited identifier"));
            }
            out.push(Token::Word(
                truncated(String::from_utf8(name).map_err(|_| invalid())?),
                true,
            ));
        } else if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 {
            let start = at;
            while at < b.len()
                && (b[at].is_ascii_alphanumeric()
                    || b[at] == b'_'
                    || b[at] == b'$'
                    || b[at] >= 0x80)
            {
                at += 1;
            }
            out.push(Token::Word(
                truncated(s[start..at].to_ascii_lowercase()),
                false,
            ));
        } else if c.is_ascii_digit() {
            let start = at;
            while at < b.len() && b[at].is_ascii_digit() {
                at += 1;
            }
            if b.get(at)
                .is_some_and(|&x| x == b'.' || x.is_ascii_alphabetic())
            {
                return Err(Error::new(format!(
                    "{s}: a type modifier other than an integer is not read"
                )));
            }
            out.push(Token::Int(s[start..at].parse().map_err(|_| invalid())?));
        } else {
            out.push(Token::Other(c));
            at += 1;
        }
    }
    Ok(out)
}

/// A type of the file's by its key, as `format_type_be` writes it along the session's search path.
pub(crate) fn file_type_shown(key: &str) -> String {
    file_types_shown(key, crate::read::handed::release_held())
}

/// A type's name as `format_type_be` writes it along the session's search path: a file's type by its
/// name alone where the path finds it so, a built-in one by pg_catalog's where a file's type of its
/// name stands before it; the catalog's key where no OID is known.
pub(crate) fn type_shown(t: crate::catalog::ColumnType) -> String {
    let release = crate::read::handed::release_held();
    let n = t.pg_name();
    let oid = match n.contains('.') {
        true => crate::oids::held_oid(&crate::oids::Object::Type(n.clone())).ok().flatten(),
        false => names(release)
            .typnames
            .get(&n)
            .copied()
            .or_else(|| type_oid(&n, release).ok()),
    };
    oid.map_or(n, |o| reg_text(RegKind::Type, o, release))
}

/// A type's name read as PostgreSQL's `parseTypeString` reads it, under the catalog of `release`:
/// the SQL standard's spellings, a type's own name, qualified or not, its modifiers checked as its
/// type checks them, and array bounds. Its OID.
pub fn type_oid(s: &str, release: u8) -> Result<u32> {
    type_read(s, release, false)
}

/// A type's name read as `type_oid` reads it, but as regtype's input reads it: a name of one part
/// along the search path, pg_catalog in its place.
fn typed_along_path(s: &str, release: u8) -> Result<u32> {
    type_read(s, release, true)
}

fn type_read(s: &str, release: u8, along_path: bool) -> Result<u32> {
    let toks = tokens(s)?;
    if toks.is_empty() {
        return Err(Error::new(format!("invalid type name \"{s}\"")));
    }
    let mut p = TypeReader {
        toks: &toks,
        at: 0,
        text: s,
        release,
        along_path,
    };
    let oid = p.type_name()?;
    if p.at != toks.len() {
        return Err(p.syntax());
    }
    Ok(oid)
}

struct TypeReader<'a> {
    toks: &'a [Token],
    at: usize,
    text: &'a str,
    release: u8,
    /// Whether a name of one part is read along the search path, the file's type ahead of
    /// pg_catalog's where the path names its schema first; else pg_catalog's first.
    along_path: bool,
}

/// The built-in types PostgreSQL's spellings name, by their OIDs.
mod oids {
    pub const BOOL: u32 = 16;
    pub const INT8: u32 = 20;
    pub const INT2: u32 = 21;
    pub const INT4: u32 = 23;
    pub const JSON: u32 = 114;
    pub const FLOAT4: u32 = 700;
    pub const FLOAT8: u32 = 701;
    pub const BPCHAR: u32 = 1042;
    pub const VARCHAR: u32 = 1043;
    pub const TIME: u32 = 1083;
    pub const TIMESTAMP: u32 = 1114;
    pub const TIMESTAMPTZ: u32 = 1184;
    pub const INTERVAL: u32 = 1186;
    pub const TIMETZ: u32 = 1266;
    pub const BIT: u32 = 1560;
    pub const VARBIT: u32 = 1562;
    pub const NUMERIC: u32 = 1700;
}

/// How a type checks its modifiers: the types that take any, and their arrays.
#[derive(Clone, Copy, PartialEq)]
enum Modifiers {
    Characters(&'static str),
    Bits(&'static str),
    Numeric,
    Precision,
    Interval,
}

fn modifiers_of(oid: u32, release: u8) -> Option<Modifiers> {
    use oids::*;
    let of = |t: u32| match t {
        BPCHAR => Some(Modifiers::Characters("char")),
        VARCHAR => Some(Modifiers::Characters("varchar")),
        BIT => Some(Modifiers::Bits("bit")),
        VARBIT => Some(Modifiers::Bits("varbit")),
        NUMERIC => Some(Modifiers::Numeric),
        TIME | TIMETZ | TIMESTAMP | TIMESTAMPTZ => Some(Modifiers::Precision),
        INTERVAL => Some(Modifiers::Interval),
        _ => None,
    };
    of(oid).or_else(|| {
        let n = names(release);
        n.arrays
            .iter()
            .find(|(_, &a)| a == oid)
            .and_then(|(&e, _)| of(e))
    })
}

impl TypeReader<'_> {
    fn syntax(&self) -> Error {
        Error::new(format!("syntax error in the type name \"{}\"", self.text))
    }

    fn peek(&self) -> Option<&Token> {
        self.toks.get(self.at)
    }

    /// Whether the next token is the keyword `word`, unquoted; taken if so.
    fn keyword(&mut self, word: &str) -> bool {
        if matches!(self.peek(), Some(Token::Word(w, false)) if w == word) {
            self.at += 1;
            return true;
        }
        false
    }

    fn mark(&mut self, c: u8) -> bool {
        if self.peek() == Some(&Token::Other(c)) {
            self.at += 1;
            return true;
        }
        false
    }

    fn expect(&mut self, c: u8) -> Result<()> {
        if self.mark(c) {
            Ok(())
        } else {
            Err(self.syntax())
        }
    }

    fn int(&mut self) -> Result<i64> {
        match self.peek() {
            Some(Token::Int(n)) => {
                let n = *n;
                self.at += 1;
                Ok(n)
            }
            _ => Err(self.syntax()),
        }
    }

    /// `(n)`, where it follows.
    fn length(&mut self) -> Result<Option<i64>> {
        if !self.mark(b'(') {
            return Ok(None);
        }
        let n = self.int()?;
        self.expect(b')')?;
        Ok(Some(n))
    }

    /// `(a, b, …)`, where it follows: each an integer, or one negated.
    fn modifier_list(&mut self) -> Result<Option<Vec<i64>>> {
        if !self.mark(b'(') {
            return Ok(None);
        }
        let mut list = Vec::new();
        loop {
            let negative = self.mark(b'-');
            let n = match self.peek() {
                Some(Token::Int(n)) => *n,
                Some(_) => {
                    return Err(Error::new(format!(
                        "{}: a type modifier other than an integer is not read",
                        self.text
                    )))
                }
                None => return Err(self.syntax()),
            };
            self.at += 1;
            list.push(if negative { -n } else { n });
            if self.mark(b')') {
                return Ok(Some(list));
            }
            self.expect(b',')?;
        }
    }

    fn type_name(&mut self) -> Result<u32> {
        if self.keyword("setof") {
            return Err(Error::new(format!("invalid type name \"{}\"", self.text)));
        }
        let oid = self.simple()?;
        let mut array = false;
        while self.mark(b'[') {
            if matches!(self.peek(), Some(Token::Int(_))) {
                self.at += 1;
            }
            self.expect(b']')?;
            array = true;
        }
        if !array && self.keyword("array") {
            if self.mark(b'[') {
                self.int()?;
                self.expect(b']')?;
            }
            array = true;
        }
        if !array {
            return Ok(oid);
        }
        if let Some(crate::oids::Object::Type(n)) = crate::oids::held_object(oid)? {
            if let Some(a) = crate::oids::held_oid(&crate::oids::Object::Array(n))? {
                return Ok(a);
            }
        }
        names(self.release)
            .arrays
            .get(&oid)
            .copied()
            .ok_or_else(|| {
                Error::new(format!(
                    "could not find array type for data type {}",
                    reg_text(RegKind::Type, oid, self.release)
                ))
            })
    }

    /// The type `oid`'s modifiers checked as its type checks them.
    fn modified(&self, oid: u32, list: &[i64]) -> Result<u32> {
        let invalid = || Error::new("invalid type modifier");
        match modifiers_of(oid, self.release) {
            None => Err(Error::new(format!(
                "type modifier is not allowed for type \"{}\"",
                reg_text(RegKind::Type, oid, self.release)
            ))),
            Some(Modifiers::Characters(name)) | Some(Modifiers::Bits(name)) => {
                let most = if matches!(modifiers_of(oid, self.release), Some(Modifiers::Bits(_))) {
                    10_485_760 * 8
                } else {
                    10_485_760
                };
                match list {
                    [n] if *n < 1 => Err(Error::new(format!(
                        "length for type {name} must be at least 1"
                    ))),
                    [n] if *n > most => Err(Error::new(format!(
                        "length for type {name} cannot exceed {most}"
                    ))),
                    [_] => Ok(oid),
                    _ => Err(invalid()),
                }
            }
            Some(Modifiers::Numeric) => {
                let precision = |p: i64| {
                    if (1..=1000).contains(&p) {
                        Ok(())
                    } else {
                        Err(Error::new(format!(
                            "NUMERIC precision {p} must be between 1 and 1000"
                        )))
                    }
                };
                match list {
                    [p] => precision(*p).map(|_| oid),
                    [p, s] => {
                        precision(*p)?;
                        if (-1000..=1000).contains(s) {
                            Ok(oid)
                        } else {
                            Err(Error::new(format!(
                                "NUMERIC scale {s} must be between -1000 and 1000"
                            )))
                        }
                    }
                    _ => Err(Error::new("invalid NUMERIC type modifier")),
                }
            }
            Some(Modifiers::Precision) => match list {
                [p] if *p < 0 => Err(Error::new(format!(
                    "{}({p}) precision must not be negative",
                    reg_text(RegKind::Type, oid, self.release)
                ))),
                [_] => Ok(oid),
                _ => Err(invalid()),
            },
            Some(Modifiers::Interval) => Err(Error::new(format!(
                "{}: an interval's modifiers written as a type's own are not read",
                self.text
            ))),
        }
    }

    fn simple(&mut self) -> Result<u32> {
        use oids::*;
        let (word, quoted) = match self.peek() {
            Some(Token::Word(w, q)) => (w.clone(), *q),
            _ => return Err(self.syntax()),
        };
        if !quoted {
            let at = self.at;
            self.at += 1;
            match word.as_str() {
                "int" | "integer" => return Ok(INT4),
                "smallint" => return Ok(INT2),
                "bigint" => return Ok(INT8),
                "real" => return Ok(FLOAT4),
                "boolean" => return Ok(BOOL),
                "json" => return Ok(JSON),
                "float" => {
                    return match self.length()? {
                        None => Ok(FLOAT8),
                        Some(p) if p < 1 => Err(Error::new(
                            "precision for type float must be at least 1 bit",
                        )),
                        Some(p) if p <= 24 => Ok(FLOAT4),
                        Some(p) if p <= 53 => Ok(FLOAT8),
                        Some(_) => Err(Error::new(
                            "precision for type float must be less than 54 bits",
                        )),
                    }
                }
                "double" if self.keyword("precision") => return Ok(FLOAT8),
                "decimal" | "dec" | "numeric" => {
                    return match self.modifier_list()? {
                        None => Ok(NUMERIC),
                        Some(list) => self.modified(NUMERIC, &list),
                    }
                }
                "bit" => {
                    let oid = if self.keyword("varying") { VARBIT } else { BIT };
                    return match self.modifier_list()? {
                        None => Ok(oid),
                        Some(list) => self.modified(oid, &list),
                    };
                }
                "character" | "char" | "nchar" | "national" | "varchar" => {
                    if word == "national" && !(self.keyword("character") || self.keyword("char")) {
                        return Err(self.syntax());
                    }
                    let oid = if word == "varchar" || self.keyword("varying") {
                        VARCHAR
                    } else {
                        BPCHAR
                    };
                    return match self.length()? {
                        None => Ok(oid),
                        Some(n) => self.modified(oid, &[n]),
                    };
                }
                "timestamp" | "time" => {
                    let precision = self.length()?;
                    let zoned = if self.keyword("with") {
                        true
                    } else if self.keyword("without") {
                        false
                    } else {
                        let oid = if word == "time" { TIME } else { TIMESTAMP };
                        return precision.map_or(Ok(oid), |p| self.modified(oid, &[p]));
                    };
                    if !(self.keyword("time") && self.keyword("zone")) {
                        return Err(self.syntax());
                    }
                    let oid = match (word.as_str(), zoned) {
                        ("time", false) => TIME,
                        ("time", true) => TIMETZ,
                        (_, false) => TIMESTAMP,
                        (_, true) => TIMESTAMPTZ,
                    };
                    return precision.map_or(Ok(oid), |p| self.modified(oid, &[p]));
                }
                "interval" => {
                    if self.length()?.is_some() {
                        return Ok(INTERVAL);
                    }
                    self.interval_fields()?;
                    return Ok(INTERVAL);
                }
                w if RESERVED.contains(&w) || COLUMN_NAMES.contains(&w) => {
                    return Err(self.syntax())
                }
                _ => self.at = at,
            }
        }
        // A type's own name, qualified or not, with any modifiers.
        let mut parts = vec![word];
        self.at += 1;
        while self.mark(b'.') {
            match self.peek() {
                Some(Token::Word(w, _)) => {
                    parts.push(w.clone());
                    self.at += 1;
                }
                _ => return Err(self.syntax()),
            }
        }
        if self.mark(b'%') {
            return Err(Error::new(format!(
                "{}: a type named by a column's %TYPE is not read",
                self.text
            )));
        }
        let shown = parts.join(".");
        let carried = match parts.as_slice() {
            [name] => match self.along_path.then(|| file_type_first(name)).transpose()?.flatten() {
                Some(oid) => return self.modified_or(oid),
                None => names(self.release).typnames.get(name).copied(),
            },
            [schema, name] if schema == "pg_catalog" => {
                names(self.release).typnames.get(name).copied()
            }
            // A built-in type of a schema the search path does not find, by that schema.
            [schema, name] => names(self.release)
                .named
                .get(&("type", schema.clone(), name.clone()))
                .copied(),
            _ => None,
        };
        let oid = match carried {
            Some(oid) => oid,
            None => match file_named(&parts, crate::oids::Object::Type)? {
                Some(oid) => oid,
                None => file_array_named(&parts)?
                    .ok_or_else(|| unknown(RegKind::Type, &shown, self.release))?,
            },
        };
        self.modified_or(oid)
    }

    /// A type's OID, with the modifiers written after its name.
    fn modified_or(&mut self, oid: u32) -> Result<u32> {
        match self.modifier_list()? {
            None => Ok(oid),
            Some(list) => self.modified(oid, &list),
        }
    }

    /// An interval's fields: `year`, `year to month`, `day to second(3)` and the rest.
    fn interval_fields(&mut self) -> Result<()> {
        let second = |p: &mut Self| -> Result<()> {
            p.length()?;
            Ok(())
        };
        if self.keyword("year") {
            if self.keyword("to") && !self.keyword("month") {
                return Err(self.syntax());
            }
        } else if self.keyword("month") {
        } else if self.keyword("day") {
            if self.keyword("to") {
                if self.keyword("second") {
                    second(self)?;
                } else if !(self.keyword("hour") || self.keyword("minute")) {
                    return Err(self.syntax());
                }
            }
        } else if self.keyword("hour") {
            if self.keyword("to") {
                if self.keyword("second") {
                    second(self)?;
                } else if !self.keyword("minute") {
                    return Err(self.syntax());
                }
            }
        } else if self.keyword("minute") {
            if self.keyword("to") {
                if !self.keyword("second") {
                    return Err(self.syntax());
                }
                second(self)?;
            }
        } else if self.keyword("second") {
            second(self)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_built_in_object_prints_its_name_and_any_other_oid_bare() {
        assert_eq!(reg_text(RegKind::Class, 1259, 19), "pg_class");
        assert_eq!(reg_text(RegKind::Class, 99_999_999, 19), "99999999");
        assert_eq!(reg_text(RegKind::Class, 0, 19), "-");
        assert_eq!(reg_text(RegKind::Oper, 0, 19), "0");
        assert_eq!(reg_text(RegKind::Role, 10, 19), "10");
        assert_eq!(reg_text(RegKind::Role, 3373, 19), "pg_monitor");
        assert_eq!(reg_text(RegKind::Role, 6337, 16), "6337");
        assert_eq!(reg_text(RegKind::Database, 5, 19), "postgres");
        assert_eq!(reg_text(RegKind::Proc, 1394, 19), "pg_catalog.abs");
        assert_eq!(reg_text(RegKind::Procedure, 3813, 16), "3813");
        assert_eq!(reg_text(RegKind::Procedure, 3813, 19), "xmltext(text)");
    }

    #[test]
    fn a_name_reads_back_as_its_oid() {
        let r = |k, s| reg_parse(k, s, 19);
        assert_eq!(r(RegKind::Class, "pg_class").unwrap(), 1259);
        assert_eq!(r(RegKind::Class, " PG_CLASS ").unwrap(), 1259);
        assert_eq!(r(RegKind::Class, "\"pg_class\"").unwrap(), 1259);
        assert_eq!(r(RegKind::Class, "pg_catalog.pg_proc").unwrap(), 1255);
        assert!(r(RegKind::Class, "\"PG_CLASS\"").is_err());
        assert!(r(RegKind::Class, "pg_toast_1255").is_err());
        assert_eq!(r(RegKind::Class, "pg_toast.pg_toast_1255").unwrap(), 2836);
        assert_eq!(r(RegKind::Class, "-").unwrap(), 0);
        assert_eq!(r(RegKind::Class, "4294967295").unwrap(), u32::MAX);
        assert!(r(RegKind::Class, "4294967296").is_err());
        assert!(r(RegKind::Class, " 7").is_err());
        assert_eq!(r(RegKind::Proc, "now").unwrap(), 1299);
        assert!(r(RegKind::Proc, "abs").is_err());
        assert!(r(RegKind::Proc, "pg_catalog.abs").is_err());
        assert!(r(RegKind::Proc, "public.now").is_err());
        assert_eq!(r(RegKind::Procedure, "abs(int4)").unwrap(), 1397);
        assert_eq!(
            r(RegKind::Procedure, "pg_catalog.abs( integer )").unwrap(),
            1397
        );
        assert_eq!(r(RegKind::Oper, "||/").unwrap(), 597);
        assert!(r(RegKind::Oper, "-").is_err());
        assert_eq!(r(RegKind::Operator, "+(int4,int4)").unwrap(), 551);
        assert_eq!(r(RegKind::Operator, "-(NONE,integer)").unwrap(), 558);
        assert!(r(RegKind::Operator, "-(integer)").is_err());
        assert_eq!(r(RegKind::Namespace, "pg_catalog").unwrap(), 11);
        assert!(r(RegKind::Namespace, "a.b").is_err());
        assert_eq!(r(RegKind::Collation, "\"C\"").unwrap(), 950);
        assert!(r(RegKind::Collation, "C").is_err());
        assert_eq!(r(RegKind::Config, "simple").unwrap(), 3748);
        // initdb's own configurations by the OIDs it gives them.
        assert_eq!(r(RegKind::Config, "english").unwrap(), 13291);
        assert_eq!(reg_parse(RegKind::Config, "english", 18).unwrap(), 13264);
        assert_eq!(r(RegKind::Dictionary, "english_stem").unwrap(), 13290);
        assert_eq!(r(RegKind::Role, "pg_monitor").unwrap(), 3373);
        assert!(r(RegKind::Role, "nobody").is_err());
        assert!(reg_parse(RegKind::Role, "pg_maintain", 16).is_err());
        assert_eq!(r(RegKind::Role, "3373").unwrap(), 3373);
        assert!(reg_parse(RegKind::Database, "postgres", 18).is_err());
    }

    #[test]
    fn a_type_name_reads_as_parse_type_string_reads_it() {
        let t = |s| type_oid(s, 19);
        for (s, oid) in [
            ("integer", 23),
            ("int4", 23),
            ("pg_catalog.int4", 23),
            ("character varying(10)", 1043),
            ("char", 1042),
            ("\"char\"", 18),
            ("_int4", 1007),
            ("int4[]", 1007),
            ("int4 [3][]", 1007),
            ("integer ARRAY", 1007),
            ("double precision", 701),
            ("float(24)", 700),
            ("float(25)", 701),
            ("timestamp(3) with time zone", 1184),
            ("time without time zone", 1083),
            ("interval day to second(3)", 1186),
            ("bit varying(5)", 1562),
            ("numeric(5,-2)", 1700),
            ("national character varying", 1043),
            ("\"any\"", 2276),
        ] {
            assert_eq!(t(s).unwrap(), oid, "{s}");
        }
        for s in [
            "any",
            "setof int4",
            "varchar(0)",
            "int4(3)",
            "float(54)",
            "float(0)",
            "_int4[]",
            "nosuch",
            "public.int4",
            "",
            "double",
            "int4 extra",
            "numeric(1001)",
        ] {
            assert!(t(s).is_err(), "{s}");
        }
    }

    #[test]
    fn a_name_splits_as_split_identifier_string_splits_it() {
        assert_eq!(split_name(" a . \"B\"\"c\" ").unwrap(), ["a", "B\"c"]);
        assert_eq!(split_name("\"\"").unwrap(), [""]);
        assert!(split_name("a..b").is_none());
        assert!(split_name("a b").is_none());
        assert!(split_name("  ").is_none());
        assert!(split_name("\"a").is_none());
        assert_eq!(split_name(&"x".repeat(70)).unwrap(), ["x".repeat(63)]);
        assert_eq!(split_name(&"x".repeat(64)).unwrap(), ["x".repeat(63)]);
    }
}
