//! pg_get_publication_tables, over the catalog rows the file's own objects make, as 18.6's
//! pg_publication.c reads its own: each publication named, its tables (FOR ALL TABLES every
//! permanent table of the file, FOR TABLE and TABLES IN SCHEMA those named, a partitioned table its
//! leaves unless `publish_via_partition_root`), a partition left out under that option where one
//! above it is published; each with its column list or else every column it publishes, and its
//! WHERE.

use super::pipeline::Value;
use crate::catalog::ColumnType;
use crate::composed::{Composed, Field, Item};
use crate::textual::Internal;
use crate::{Error, Result};
use std::collections::HashMap;

/// The function's name.
pub(super) const NAME: &str = "pg_get_publication_tables";

/// What pg_publication_tables reads its rows from: the same rows, of one publication by its OID, a
/// name two snails of a round may each hold; no name a statement can write.
pub(super) const BY_OID: &str = "\u{1}pg_publication_tables";

/// The record of its rows under a release: the publication (since 16), the table, its columns'
/// numbers and its WHERE (since 15).
pub(super) fn record(release: u8) -> ColumnType {
    let mut fields = vec![Field::new("relid", ColumnType::Oid)];
    if release >= 15 {
        fields.push(Field::new("attrs", int2vector()));
        fields.push(Field::new("qual", ColumnType::Internal(Internal::NodeTree)));
    }
    if release >= 16 {
        fields.insert(0, Field::new("pubid", ColumnType::Oid));
    }
    crate::composed::type_of(Composed::Record {
        name: "record".into(),
        fields,
    })
}

fn int2vector() -> ColumnType {
    crate::composed::built_in("int2vector").unwrap()
}

type Row = HashMap<&'static str, Option<String>>;

/// A row's column as written, empty where it is NULL.
fn of<'a>(r: &'a Row, k: &str) -> &'a str {
    r.get(k).and_then(|v| v.as_deref()).unwrap_or_default()
}

/// The rows of the publications its argument names, in 18.6's order, or of the one publication
/// `BY_OID` names by its OID; none for a NULL. A name two snails of a round each hold is refused
/// by name as unresolved.
pub(super) fn rows(
    name: &str,
    args: &[(Value, bool)],
    reads: Option<&dyn super::relations::Reads>,
    release: u8,
) -> Result<Vec<Value>> {
    let Some(reads) = reads else {
        return Err(Error::new(format!(
            "{NAME} is read only where its statement reads relations"
        )));
    };
    let given: Vec<String> = match args.first().map(|(v, _)| v) {
        None => return Ok(Vec::new()),
        Some(v) if v.is_null() => return Ok(Vec::new()),
        Some(Value::Composed(_, c)) => match &c.item {
            Item::Array { elements, .. } => elements
                .iter()
                .filter_map(|e| match e {
                    Item::Scalar(crate::read::statement::Datum::Text(t)) => Some(t.to_string()),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        },
        Some(v) => vec![v.text().unwrap_or_default()],
    };
    let catalog = reads.catalog();
    let file = |t: &str| crate::pgcatalog::file_rows(catalog, t);
    let publications = file("pg_publication");
    let mut names: Vec<&Row> = Vec::new();
    for g in &given {
        let column = if name == BY_OID { "oid" } else { "pubname" };
        let found: Vec<&Row> = publications.iter().filter(|r| of(r, column) == g).collect();
        match found.as_slice() {
            [] => {
                return Err(Error::coded(
                    "42704",
                    format!("publication \"{g}\" does not exist"),
                ))
            }
            [one] => names.push(one),
            several => {
                let schema = |p: &Row| {
                    let held = catalog
                        .publications
                        .iter()
                        .find(|x| x.oid.is_some_and(|o| o.to_string() == of(p, "oid")))?;
                    let first = held.within.as_ref()?.first()?;
                    first.split_once('.').map(|(s, _)| s.to_string())
                };
                return Err(Error::new(match (schema(several[0]), schema(several[1])) {
                    (Some(a), Some(b)) => format!(
                        "publication \"{g}\" is unresolved: the snails of schemas \"{a}\" and \"{b}\" \
                         each hold one of their own"
                    ),
                    _ => format!(
                        "publication \"{g}\" is unresolved: several snails of the round each hold \
                         one of their own"
                    ),
                }));
            }
        }
    }
    // Where a round holds it, the tables of the snail that holds it, by their names.
    let within = |p: &Row| -> Option<Vec<String>> {
        catalog
            .publications
            .iter()
            .find(|x| x.oid.is_some_and(|o| o.to_string() == of(p, "oid")))
            .and_then(|x| x.within.clone())
    };
    let spaces_named: HashMap<String, String> = file("pg_namespace")
        .iter()
        .map(|r| (of(r, "oid").to_string(), of(r, "nspname").to_string()))
        .collect();
    let rels = file("pg_publication_rel");
    let spaces = file("pg_publication_namespace");
    let mut classes = file("pg_class");
    classes.sort_by_key(|r| of(r, "oid").parse::<u32>().unwrap_or(0));
    let class = |oid: &str| classes.iter().find(|r| of(r, "oid") == oid);
    let inherits = file("pg_inherits");
    let publishable = |r: &Row| {
        matches!(of(r, "relkind"), "r" | "p") && of(r, "relpersistence") == "p"
    };
    // A table, or a partitioned table's leaves where its root is not what is published.
    let parts = |oid: &str, root: bool| -> Vec<String> {
        if root || class(oid).is_none_or(|r| of(r, "relkind") != "p") {
            return vec![oid.to_string()];
        }
        let mut all = vec![oid.to_string()];
        let mut i = 0;
        while i < all.len() {
            let at = all[i].clone();
            for r in inherits.iter().filter(|r| of(r, "inhparent") == at) {
                all.push(of(r, "inhrelid").to_string());
            }
            i += 1;
        }
        all.into_iter()
            .filter(|o| class(o).is_some_and(|r| of(r, "relkind") != "p"))
            .collect()
    };
    let mut infos: Vec<(&Row, String)> = Vec::new();
    let mut via_root = false;
    for p in names {
        let pubid = of(p, "oid");
        let root = of(p, "pubviaroot") == "t";
        let mut tables: Vec<String> = Vec::new();
        if of(p, "puballtables") == "t" {
            let reached = within(p);
            let reaches = |r: &Row| {
                reached.as_ref().is_none_or(|w| {
                    let space = spaces_named.get(of(r, "relnamespace")).cloned().unwrap_or_default();
                    w.contains(&format!("{space}.{}", of(r, "relname")))
                })
            };
            for r in classes.iter().filter(|r| publishable(r) && reaches(r)) {
                let partition = of(r, "relispartition") == "t";
                if of(r, "relkind") == "r" && !(partition && root) {
                    tables.push(of(r, "oid").to_string());
                }
            }
            if root {
                for r in classes.iter().filter(|r| publishable(r) && reaches(r)) {
                    if of(r, "relkind") == "p" && of(r, "relispartition") != "t" {
                        tables.push(of(r, "oid").to_string());
                    }
                }
            }
        } else {
            let mut named: Vec<String> = rels
                .iter()
                .filter(|r| of(r, "prpubid") == pubid)
                .flat_map(|r| parts(of(r, "prrelid"), root))
                .collect();
            named.sort_by_key(|o| o.parse::<u32>().unwrap_or(0));
            named.dedup();
            tables = named;
            for s in spaces.iter().filter(|r| of(r, "pnpubid") == pubid) {
                let space = of(s, "pnnspid");
                for r in classes
                    .iter()
                    .filter(|r| of(r, "relnamespace") == space && publishable(r))
                {
                    let these = match of(r, "relkind") {
                        "r" => vec![of(r, "oid").to_string()],
                        _ => parts(of(r, "oid"), root),
                    };
                    for o in these {
                        if !tables.contains(&o) {
                            tables.push(o);
                        }
                    }
                }
            }
        }
        via_root |= root;
        infos.extend(tables.into_iter().map(|t| (p, t)));
    }
    // Under `publish_via_partition_root`, a partition one above it stands for.
    if via_root {
        let published: Vec<String> = infos.iter().map(|(_, t)| t.clone()).collect();
        infos.retain(|(_, t)| {
            let mut up = vec![t.clone()];
            let mut i = 0;
            while i < up.len() {
                let at = up[i].clone();
                for r in inherits.iter().filter(|r| of(r, "inhrelid") == at) {
                    let parent = of(r, "inhparent").to_string();
                    if published.contains(&parent) {
                        return false;
                    }
                    up.push(parent);
                }
                i += 1;
            }
            true
        });
    }
    let attributes = file("pg_attribute");
    let ty = record(release);
    infos
        .into_iter()
        .map(|(p, relid)| {
            let pubid = of(p, "oid");
            let space = class(&relid).map(|r| of(r, "relnamespace")).unwrap_or_default();
            let in_space = spaces
                .iter()
                .any(|s| of(s, "pnpubid") == pubid && of(s, "pnnspid") == space);
            let rel = (of(p, "puballtables") != "t" && !in_space)
                .then(|| {
                    rels.iter()
                        .find(|r| of(r, "prpubid") == pubid && of(r, "prrelid") == relid)
                })
                .flatten();
            let mut attrs = rel.and_then(|r| r.get("prattrs").cloned().flatten());
            let qual = rel.and_then(|r| r.get("prqual").cloned().flatten());
            if attrs.is_none() {
                let stored = of(p, "pubgencols") == "s";
                let mut numbers: Vec<i16> = attributes
                    .iter()
                    .filter(|a| of(a, "attrelid") == relid && of(a, "attisdropped") != "t")
                    .filter(|a| match of(a, "attgenerated") {
                        "" => true,
                        "s" => stored,
                        _ => false,
                    })
                    .filter_map(|a| of(a, "attnum").parse::<i16>().ok())
                    .filter(|n| *n > 0)
                    .collect();
                numbers.sort_unstable();
                attrs = (!numbers.is_empty()).then(|| {
                    numbers.iter().map(i16::to_string).collect::<Vec<_>>().join(" ")
                });
            }
            let oid = |o: &str| super::pipeline::part_of(ColumnType::Oid, Value::Text(o.into()), true);
            let mut items = vec![oid(&relid)?];
            if release >= 16 {
                items.insert(0, oid(pubid)?);
            }
            if release < 15 {
                return Ok(super::pipeline::composed(ty, Item::Record(items)));
            }
            items.extend([
                match attrs {
                    Some(a) => super::pipeline::part_of(int2vector(), Value::Text(a.into()), true)?,
                    None => Item::Null,
                },
                match qual {
                    Some(q) => super::pipeline::part_of(
                        ColumnType::Internal(Internal::NodeTree),
                        Value::Typed(ColumnType::Internal(Internal::NodeTree), q),
                        false,
                    )?,
                    None => Item::Null,
                },
            ]);
            Ok(super::pipeline::composed(ty, Item::Record(items)))
        })
        .collect()
}
