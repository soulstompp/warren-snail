//! The definitions of a file's constraints and indexes, as pg_get_constraintdef_worker and
//! pg_get_indexdef_worker print them.

use super::analyze::{Analyzer, Context, Form, Node};
use super::cat::Cat;
use super::print::{format_type, quote, Printer};
use crate::catalog::{Action, Method, Table};
use crate::oids::{full, parts, Object};
use crate::Result;

/// One key of an index as its definition prints it.
struct Key {
    /// A column's number, or none for an expression.
    column: Option<usize>,
    /// The expression as written, where it is one.
    expr: Option<String>,
    collation: Option<String>,
    opclass: String,
    params: Option<String>,
    desc: bool,
    nulls_first: bool,
}

/// An index as its definition prints it.
struct Index<'c> {
    table: &'c Table,
    name: String,
    method: Method,
    keys: Vec<Key>,
    include: Vec<usize>,
    unique: bool,
    nulls_distinct: bool,
    options: Vec<(String, String)>,
    predicate: Option<String>,
    exclusion: Option<Vec<String>>,
}

fn method_name(m: Method) -> &'static str {
    match m {
        Method::Btree => "btree",
        Method::Hash => "hash",
        Method::Gist => "gist",
        Method::Gin => "gin",
        Method::Spgist => "spgist",
        Method::Brin => "brin",
    }
}

pub(crate) fn method_oid(m: Method) -> u32 {
    match m {
        Method::Btree => 403,
        Method::Hash => 405,
        Method::Gist => 783,
        Method::Gin => 2742,
        Method::Spgist => 4000,
        Method::Brin => 3580,
    }
}

/// The collation a key's COLLATE names, where it names one.
pub(crate) fn key_collation(key: &str) -> Option<String> {
    split_collate(key).1
}

/// An operator class's OID by its name under an access method, pg_catalog's.
pub(crate) fn opclass_oid(release: u8, name: &str, am: u32) -> u32 {
    crate::pgcatalog::built_in("pg_opclass", release)
        .iter()
        .find(|r| {
            r.get("opcname").cloned().flatten().as_deref() == Some(name)
                && r.get("opcmethod").cloned().flatten().and_then(|s| s.parse::<u32>().ok()) == Some(am)
        })
        .and_then(|r| r.get("oid").cloned().flatten()?.parse().ok())
        .unwrap_or(0)
}

/// The default B-tree operator class of a type, by its OID; 0 where it has none.
pub(crate) fn default_btree_opclass(cat: &Cat, ty: u32) -> u32 {
    default_opclass(cat, ty, 403).map_or(0, |n| opclass_oid(cat.release, &n, 403))
}

/// The family and input type of a type's default B-tree operator class.
pub(crate) fn default_btree_family(cat: &Cat, ty: u32) -> Option<(u32, u32)> {
    let name = default_opclass(cat, ty, 403)?;
    crate::pgcatalog::built_in("pg_opclass", cat.release).iter().find_map(|r| {
        let get = |k: &str| r.get(k).cloned().flatten();
        if get("opcname").as_deref() != Some(name.as_str()) || get("opcmethod").as_deref() != Some("403") {
            return None;
        }
        Some((get("opcfamily")?.parse().ok()?, get("opcintype")?.parse().ok()?))
    })
}

/// The right types of a B-tree family's in_range support functions for a left type, in the order
/// of their OIDs, as the catalog's cache lists them.
pub(crate) fn in_range_types(cat: &Cat, family: u32, left: u32) -> Vec<u32> {
    let mut out: Vec<u32> = crate::pgcatalog::built_in("pg_amproc", cat.release)
        .iter()
        .filter_map(|r| {
            let get = |k: &str| r.get(k).cloned().flatten().and_then(|v| v.parse::<u32>().ok());
            if get("amprocfamily")? != family || get("amproclefttype")? != left || get("amprocnum")? != 3 {
                return None;
            }
            get("amprocrighttype")
        })
        .collect();
    out.sort_unstable();
    out
}

/// A key written with a COLLATE: the key, and the collation.
fn split_collate(key: &str) -> (String, Option<String>) {
    match super::parse_expr(key) {
        Ok(sqlparser::ast::Expr::Collate { expr, collation }) => (
            expr.to_string(),
            Some(crate::catalog::object_name(&collation)),
        ),
        _ => (key.to_string(), None),
    }
}

/// The index of the file an OID names, gathered from the order, BRIN index or element keys that
/// hold it.
fn index_of(catalog: &crate::catalog::Catalog, oid: u32) -> Option<Index<'_>> {
    let Object::Class(n) = catalog.oids.object(oid)? else {
        return None;
    };
    let (schema, own) = parts(n);
    for t in &catalog.tables {
        if parts(&full(&t.name)).0 != schema {
            continue;
        }
        let key_of = |level: Option<usize>, written: &str, opclass: &str, params: Option<String>, desc: bool, nulls_first: bool| {
            let (written, collation) = split_collate(written);
            let level = level.map(|c| t.keyed_as(c).unwrap_or(c));
            let column = level.filter(|&c| t.columns.get(c).is_some_and(|x| quote(&x.name) == written || x.name == written));
            Key {
                column,
                expr: column.is_none().then_some(written),
                collation,
                opclass: opclass.to_string(),
                params,
                desc,
                nulls_first,
            }
        };
        let order = t.orders.iter().find(|o| o.name == own);
        let elements: Vec<&crate::catalog::ElementKey> = t.element_keys.iter().filter(|e| e.index == own).collect();
        if order.is_some() || !elements.is_empty() {
            let mut keys: Vec<(usize, Key)> = elements
                .iter()
                .map(|e| (e.key, key_of(Some(e.column), &e.written, &e.opclass, e.params.clone(), false, false)))
                .collect();
            if let Some(o) = order {
                let mut at = 0;
                for (i, l) in o.levels.iter().enumerate() {
                    while keys.iter().any(|(k, _)| *k == at) {
                        at += 1;
                    }
                    let desc = o.desc.get(i).copied().unwrap_or(false);
                    let nf = o.nulls_first.get(i).copied().unwrap_or(false);
                    let declared_first = if desc { !nf } else { nf };
                    let column = match l {
                        crate::catalog::Level::Column(c) => Some(*c),
                        _ => None,
                    };
                    keys.push((
                        at,
                        key_of(
                            column,
                            o.keys.get(i).map(String::as_str).unwrap_or(""),
                            o.opclasses.get(i).map(String::as_str).unwrap_or(""),
                            o.params.get(i).cloned().flatten(),
                            desc,
                            declared_first,
                        ),
                    ));
                    at += 1;
                }
            }
            keys.sort_by_key(|k| k.0);
            let e = elements.first();
            return Some(Index {
                table: t,
                name: own.to_string(),
                method: order.map_or_else(|| e.map_or(Method::Gin, |e| e.method), |o| o.method),
                keys: keys.into_iter().map(|k| k.1).collect(),
                include: order.map_or_else(|| e.map_or_else(Vec::new, |e| e.include.clone()), |o| o.include.clone()),
                unique: order.is_some_and(|o| (o.unique && o.exclusion.is_none()) || o.constraint.is_some()),
                nulls_distinct: order.is_none_or(|o| o.nulls_distinct),
                options: order.map_or_else(|| e.map_or_else(Vec::new, |e| e.options.clone()), |o| o.options.clone()),
                predicate: order.map_or_else(|| e.and_then(|e| e.predicate.clone()), |o| o.predicate.clone()),
                exclusion: order.and_then(|o| o.exclusion.as_ref().map(|x| x.operators.clone())),
            });
        }
        if let Some(b) = t.brins.iter().find(|b| b.name == own) {
            let keys = b
                .levels
                .iter()
                .enumerate()
                .map(|(i, l)| {
                    let column = match l {
                        crate::catalog::Level::Column(c) => Some(*c),
                        _ => None,
                    };
                    key_of(
                        column,
                        b.keys.get(i).map(String::as_str).unwrap_or(""),
                        b.opclasses.get(i).map(String::as_str).unwrap_or(""),
                        b.params.get(i).cloned().flatten(),
                        false,
                        false,
                    )
                })
                .collect();
            return Some(Index {
                table: t,
                name: own.to_string(),
                method: Method::Brin,
                keys,
                include: Vec::new(),
                unique: false,
                nulls_distinct: true,
                options: b.options.clone(),
                predicate: b.predicate.clone(),
                exclusion: None,
            });
        }
    }
    None
}

/// Whether a value of `src` is binary coercible to `target`, as IsBinaryCoercible reads it.
fn binary_coercible(cat: &Cat, src: u32, target: u32) -> bool {
    use super::cat as c;
    let src = cat.base(src);
    if src == target || target == c::ANY || target == c::ANYELEMENT {
        return true;
    }
    let ty = cat.ty(src);
    match target {
        c::ANYARRAY | c::ANYCOMPATIBLEARRAY => return cat.element(src) != 0,
        c::ANYNONARRAY | c::ANYCOMPATIBLENONARRAY => return cat.element(src) == 0,
        c::ANYENUM => return ty.is_some_and(|t| t.typtype == 'e'),
        c::ANYRANGE | c::ANYCOMPATIBLERANGE => return ty.is_some_and(|t| t.typtype == 'r'),
        c::ANYMULTIRANGE | c::ANYCOMPATIBLEMULTIRANGE => return ty.is_some_and(|t| t.typtype == 'm'),
        c::RECORD => return cat.complex(src),
        _ => {}
    }
    cat.cast(src, target)
        .is_some_and(|k| k.method == 'b' && k.context == 'i')
}

/// The default operator class of a type under a method, as GetDefaultOpClass finds it.
fn default_opclass(cat: &Cat, ty: u32, am: u32) -> Option<String> {
    let ty = cat.base(ty);
    let category = cat.category(ty);
    let (mut exact, mut preferred, mut compatible) = (Vec::new(), Vec::new(), Vec::new());
    for r in crate::pgcatalog::built_in("pg_opclass", cat.release) {
        let get = |k: &str| r.get(k).cloned().flatten().unwrap_or_default();
        if get("opcmethod").parse::<u32>().ok() != Some(am) || get("opcdefault") != "t" {
            continue;
        }
        let input: u32 = get("opcintype").parse().unwrap_or(0);
        let name = get("opcname");
        if input == ty {
            exact.push(name);
        } else if exact.is_empty() && binary_coercible(cat, ty, input) {
            if cat.category(input) == category && cat.preferred(input) {
                preferred.push(name);
            } else {
                compatible.push(name);
            }
        }
    }
    match (exact.len(), preferred.len(), compatible.len()) {
        (1, _, _) => exact.pop(),
        (0, 1, _) => preferred.pop(),
        (0, 0, 1) => compatible.pop(),
        _ => None,
    }
}

/// A reloption's value as get_reloptions writes it: bare where it is an identifier needing no
/// quotes, quoted otherwise.
fn reloption(name: &str, value: &str) -> String {
    let v = value.trim_matches('\'');
    if quote(v) == v {
        format!("{name}={v}")
    } else {
        format!("{name}={}", super::print::literal(v))
    }
}

/// An expression of a table's printed as deparse_expression_pretty prints it.
fn printed(cat: &Cat, t: &Table, rel: u32, node: &Node, pretty: bool) -> Result<String> {
    let _ = rel;
    let mut p = Printer {
        cat,
        paren: pretty,
        indent: true,
        level: 0,
        buf: String::new(),
        relations: vec![(t.columns.iter().map(|c| c.name.clone()).collect(), None)],
        q: Default::default(),
    };
    p.expr(node, false)?;
    Ok(p.buf)
}

fn analyzer<'c, 'a>(cat: &'c Cat<'a>, t: &Table) -> Analyzer<'c, 'a> {
    // Past its columns, the table's whole row by its name, of its row type.
    let mut columns = super::columns_of(cat, t);
    let rel = cat.catalog.oids.of(&Object::Class(full(&t.name))).unwrap_or(0);
    if let Some(ty) = cat.row_type(rel) {
        columns.push(super::analyze::Column { name: parts(&full(&t.name)).1.to_string(), attno: 0, ty, typmod: -1 });
    }
    Analyzer {
        cat,
        columns,
        value: None,
        scope: None,
    }
}

/// Whether an expression prints as a function call does, so that an index key needs no
/// parentheses around it.
fn looks_like_function(n: &Node) -> bool {
    matches!(
        n,
        Node::Func { form: Form::Call | Form::Sql, .. }
            | Node::NullIf { .. }
            | Node::Coalesce { .. }
            | Node::MinMax { .. }
            | Node::SqlValue { .. }
    )
}

/// pg_get_indexdef_worker: the whole definition, or one column's (`colno` from 1), or an EXCLUDE's.
fn index_text(cat: &Cat, ix: &Index, colno: usize, pretty: bool) -> Result<String> {
    let t = ix.table;
    let rel = cat.catalog.oids.of(&Object::Class(full(&t.name))).unwrap_or(0);
    let a = analyzer(cat, t);
    let attrs_only = colno != 0;
    let constraint = ix.exclusion.is_some() && colno == 0;
    let mut buf = String::new();
    if !attrs_only {
        if constraint {
            buf.push_str(&format!("EXCLUDE USING {} (", method_name(ix.method)));
        } else {
            let relname = if pretty {
                crate::regs::reg_text(crate::regs::RegKind::Class, rel, cat.release)
            } else {
                let n = full(&t.name);
                let (s, o) = parts(&n);
                // The session's own TEMP schema is written as its alias, as
                // get_namespace_name_or_temp writes it.
                let s = if crate::path::is_temp(s) { "pg_temp" } else { s };
                format!("{}.{}", quote(s), quote(o))
            };
            let only = cat.catalog.hierarchy.partitioned(&t.name).is_some();
            buf.push_str(&format!(
                "CREATE {}INDEX {} ON {}{relname} USING {} (",
                if ix.unique { "UNIQUE " } else { "" },
                quote(&ix.name),
                if only { "ONLY " } else { "" },
                method_name(ix.method)
            ));
        }
    }
    let nkeys = ix.keys.len();
    let all: Vec<Option<&Key>> = ix.keys.iter().map(Some).chain(ix.include.iter().map(|_| None)).collect();
    let mut sep = "";
    for (keyno, key) in all.iter().enumerate() {
        if colno == 0 && keyno == nkeys {
            buf.push_str(") INCLUDE (");
            sep = "";
        }
        if colno == 0 {
            buf.push_str(sep);
        }
        sep = ", ";
        let shown = colno == 0 || colno == keyno + 1;
        let (keytype, keycol) = match key {
            None => {
                let c = &t.columns[ix.include[keyno - nkeys]];
                if shown {
                    buf.push_str(&quote(&c.name));
                }
                (super::column_type(cat, c).0, Some(c))
            }
            Some(k) => match (k.column, &k.expr) {
                (Some(c), _) => {
                    let col = &t.columns[c];
                    if shown {
                        buf.push_str(&quote(&col.name));
                    }
                    (super::column_type(cat, col).0, Some(col))
                }
                (None, Some(e)) => {
                    let node = a.expr(&super::parse_expr(e)?)?;
                    let s = printed(cat, t, rel, &node, pretty)?;
                    if shown {
                        if looks_like_function(&node) {
                            buf.push_str(&s);
                        } else {
                            buf.push_str(&format!("({s})"));
                        }
                    }
                    (node.ty(), None)
                }
                _ => (0, None),
            },
        };
        let Some(k) = key else {
            continue;
        };
        if attrs_only || !shown {
            continue;
        }
        // Its COLLATE, where it is another than its column's own: the one the column's DDL names,
        // else its type's.
        if let Some(c) = &k.collation {
            if !keycol.is_some_and(|col| crate::catalog::own_collation(col, c)) {
                buf.push_str(&format!(" COLLATE {}", collation_shown(c)));
            }
        }
        let default = default_opclass(cat, keytype, method_oid(ix.method));
        if (k.params.is_some() || default.as_deref() != Some(k.opclass.as_str())) && !k.opclass.is_empty() {
            buf.push_str(&format!(" {}", quote(&k.opclass)));
        }
        if let Some(p) = &k.params {
            let opts: Vec<String> = p
                .trim_matches(|c| c == '(' || c == ')')
                .split(',')
                .filter_map(|o| o.split_once('=').map(|(n, v)| reloption(n.trim(), v.trim())))
                .collect();
            buf.push_str(&format!(" ({})", opts.join(", ")));
        }
        if matches!(ix.method, Method::Btree) {
            if k.desc {
                buf.push_str(" DESC");
                if !k.nulls_first {
                    buf.push_str(" NULLS LAST");
                }
            } else if k.nulls_first {
                buf.push_str(" NULLS FIRST");
            }
        }
        if let Some(ops) = &ix.exclusion {
            if let Some(op) = ops.get(keyno) {
                let p = Printer {
                    cat,
                    paren: false,
                    indent: false,
                    level: 0,
                    buf: String::new(),
                    relations: Vec::new(),
                    q: Default::default(),
                };
                let found = a.op_lookup(op, 'b', keytype, keytype);
                let shown = found.map_or_else(|| op.clone(), |o| p.operator_name(o, keytype, keytype));
                buf.push_str(&format!(" WITH {shown}"));
            }
        }
    }
    if !attrs_only {
        buf.push(')');
        if !ix.nulls_distinct {
            buf.push_str(" NULLS NOT DISTINCT");
        }
        if !ix.options.is_empty() {
            let opts: Vec<String> = ix.options.iter().map(|(n, v)| reloption(n, v)).collect();
            buf.push_str(&format!(" WITH ({})", opts.join(", ")));
        }
        if let Some(pred) = &ix.predicate {
            let node = a.boolean(a.expr(&super::parse_expr(pred)?)?)?;
            let s = printed(cat, t, rel, &node, pretty)?;
            if constraint {
                buf.push_str(&format!(" WHERE ({s})"));
            } else {
                buf.push_str(&format!(" WHERE {s}"));
            }
        }
    }
    Ok(buf)
}

fn collation_shown(c: &str) -> String {
    let n = full(c);
    let (s, o) = parts(&n);
    if s == "public" || s == "pg_catalog" || !c.contains('.') {
        quote(o)
    } else {
        format!("{}.{}", quote(s), quote(o))
    }
}

/// pg_get_indexdef.
pub(crate) fn indexdef(cat: &Cat, oid: u32, colno: usize, pretty: bool) -> Result<Option<String>> {
    match index_of(cat.catalog, oid) {
        Some(ix) => {
            if colno > ix.keys.len() + ix.include.len() {
                return Ok(Some(String::new()));
            }
            let ix = Index { exclusion: None, ..ix };
            index_text(cat, &ix, colno, pretty).map(Some)
        }
        None => Ok(None),
    }
}

fn names(t: &Table, cols: &[usize]) -> Vec<String> {
    cols.iter().map(|&c| quote(&t.columns[c].name)).collect()
}

/// decompile_column_index_array: the names, PERIOD before the last where it is one.
fn column_list(t: &Table, cols: &[usize], period: bool) -> String {
    let mut n = names(t, cols);
    if period {
        if let Some(last) = n.last_mut() {
            *last = format!("PERIOD {last}");
        }
    }
    n.join(", ")
}

/// pg_get_constraintdef.
pub(crate) fn constraintdef(cat: &Cat, oid: u32, pretty: bool) -> Result<Option<String>> {
    let catalog = cat.catalog;
    let Some(Object::Constraint(owner, name)) = catalog.oids.object(oid) else {
        return released_constraintdef(cat, oid, pretty);
    };
    let mut tail = String::new();
    let body = if let Some(t) = catalog.tables.iter().find(|t| full(&t.name) == *owner) {
        let rel = catalog.oids.of(&Object::Class(owner.clone())).unwrap_or(0);
        if let Some(o) = t.orders.iter().find(|o| o.name == *name && (o.constraint.is_some() || o.exclusion.is_some())) {
            match (&o.constraint, &o.exclusion) {
                (Some(k), _) => {
                    let cols: Vec<usize> = o.levels.iter().map(|l| l.column()).collect();
                    let mut s = String::from(if k.primary { "PRIMARY KEY " } else { "UNIQUE " });
                    if !k.primary && !o.nulls_distinct {
                        s.push_str("NULLS NOT DISTINCT ");
                    }
                    s.push_str(&format!("({}", names(t, &cols).join(", ")));
                    if o.without_overlaps() {
                        s.push_str(" WITHOUT OVERLAPS");
                    }
                    s.push(')');
                    if !o.include.is_empty() {
                        s.push_str(&format!(" INCLUDE ({})", names(t, &o.include).join(", ")));
                    }
                    if k.deferrable {
                        tail.push_str(" DEFERRABLE");
                    }
                    s
                }
                (None, Some(x)) => {
                    let ix = index_of(catalog, catalog.oids.of(&Object::Class(format!("{}.{}", parts(owner).0, o.name))).unwrap_or(0));
                    let Some(ix) = ix else {
                        return Ok(None);
                    };
                    if x.deferrable {
                        tail.push_str(" DEFERRABLE");
                    }
                    index_text(cat, &ix, 0, pretty)?
                }
                _ => return Ok(None),
            }
        } else if let Some((i, k)) = t.checks.iter().enumerate().find(|(_, k)| k.name == *name) {
            let a = analyzer(cat, t);
            let node = a.boolean(a.expr(&k.expr)?)?;
            let _ = i;
            if !k.enforced {
                tail.push_str(" NOT ENFORCED");
            } else if !k.valid {
                tail.push_str(" NOT VALID");
            }
            format!("CHECK ({})", printed(cat, t, rel, &node, pretty)?)
        } else if let Some(f) = t.foreign_keys.iter().find(|f| f.name == *name) {
            let parent = catalog.tables.iter().find(|p| full(&p.name) == full(&f.parent));
            let Some(parent) = parent else {
                return Ok(None);
            };
            let poid = catalog.oids.of(&Object::Class(full(&f.parent))).unwrap_or(0);
            let mut s = format!(
                "FOREIGN KEY ({}) REFERENCES {}({})",
                column_list(t, &f.columns, f.period),
                crate::regs::reg_text(crate::regs::RegKind::Class, poid, cat.release),
                column_list(parent, &f.parent_columns, f.period)
            );
            if f.full {
                s.push_str(" MATCH FULL");
            }
            let word = |a: &Action| match a {
                Action::NoAction => None,
                Action::Restrict => Some("RESTRICT"),
                Action::Cascade => Some("CASCADE"),
                Action::SetNull(_) => Some("SET NULL"),
                Action::SetDefault(_) => Some("SET DEFAULT"),
            };
            if let Some(w) = word(&f.on_update) {
                s.push_str(&format!(" ON UPDATE {w}"));
            }
            if let Some(w) = word(&f.on_delete) {
                s.push_str(&format!(" ON DELETE {w}"));
            }
            if let Action::SetNull(cols) | Action::SetDefault(cols) = &f.on_delete {
                if !cols.is_empty() {
                    s.push_str(&format!(" ({})", names(t, cols).join(", ")));
                }
            }
            if f.deferrable {
                tail.push_str(" DEFERRABLE");
            }
            if f.deferred {
                tail.push_str(" INITIALLY DEFERRED");
            }
            if !f.enforced {
                tail.push_str(" NOT ENFORCED");
            } else if !f.valid {
                tail.push_str(" NOT VALID");
            }
            s
        } else if let Some(c) = (0..t.columns.len())
            .find(|&c| t.columns[c].not_null && t.not_null_name(c) == *name)
        {
            if catalog.hierarchy.no_inherits(&t.name, name) {
                tail.push_str(" NO INHERIT");
            }
            format!("NOT NULL {}", quote(&t.columns[c].name))
        } else if let Some(k) = catalog
            .triggers
            .iter()
            .filter(|x| full(&x.table) == *owner)
            .find_map(|x| x.constraint.as_ref().filter(|k| k.name == *name))
        {
            if k.deferrable {
                tail.push_str(" DEFERRABLE");
            }
            if k.deferred {
                tail.push_str(" INITIALLY DEFERRED");
            }
            "TRIGGER".to_string()
        } else {
            return Ok(None);
        }
    } else if let Some(d) = catalog.domains.iter().find(|d| full(&d.name) == *owner) {
        let ty = catalog.oids.of(&Object::Type(owner.clone())).unwrap_or(0);
        if let Some(k) = d.checks.iter().find(|k| k.name == *name) {
            let (base, typmod) = cat.base_and_typmod(ty, -1);
            let a = Analyzer {
                cat,
                columns: Vec::new(),
                value: Some((base, typmod)),
                scope: None,
            };
            let node = a.boolean(a.expr(&k.check)?)?;
            if !k.valid {
                tail.push_str(" NOT VALID");
            }
            let mut p = Printer {
                cat,
                paren: pretty,
                indent: true,
                level: 0,
                buf: String::new(),
                relations: Vec::new(),
                q: Default::default(),
            };
            p.expr(&node, false)?;
            format!("CHECK ({})", p.buf)
        } else if d.not_null_name.as_deref() == Some(name.as_str()) || d.not_null {
            "NOT NULL".to_string()
        } else {
            return Ok(None);
        }
    } else {
        return Ok(None);
    };
    let _ = (Context::Implicit, format_type);
    Ok(Some(format!("{body}{tail}")))
}

/// information_schema's two domain CHECKs in the words each release's information_schema.sql
/// writes them in, by release.
const INFORMATION_SCHEMA_CHECKS: &[(u8, &str, &str)] = &[
    (14, "cardinal_number_domain_check", "value >= 0"),
    (14, "yes_or_no_check", "value IN ('YES', 'NO')"),
    (15, "cardinal_number_domain_check", "value >= 0"),
    (15, "yes_or_no_check", "value IN ('YES', 'NO')"),
    (16, "cardinal_number_domain_check", "value >= 0"),
    (16, "yes_or_no_check", "value IN ('YES', 'NO')"),
    (17, "cardinal_number_domain_check", "value >= 0"),
    (17, "yes_or_no_check", "value IN ('YES', 'NO')"),
    (18, "cardinal_number_domain_check", "value >= 0"),
    (18, "yes_or_no_check", "value IN ('YES', 'NO')"),
    (19, "cardinal_number_domain_check", "value >= 0"),
    (19, "yes_or_no_check", "value IN ('YES', 'NO')"),
];

/// pg_get_constraintdef of a constraint of the release's own catalog: a NOT NULL, a PRIMARY KEY or
/// a UNIQUE by its columns' names, and information_schema's two domain CHECKs read from the words
/// the release's information_schema.sql writes them in.
fn released_constraintdef(cat: &Cat, oid: u32, pretty: bool) -> Result<Option<String>> {
    let field = |r: &std::collections::HashMap<&str, Option<String>>, k: &str| {
        r.get(k).cloned().flatten().unwrap_or_default()
    };
    let rows = crate::pgcatalog::built_in("pg_constraint", cat.release);
    let Some(r) = rows.iter().find(|r| field(r, "oid") == oid.to_string()) else {
        return Ok(None);
    };
    let columns = || {
        let relid = field(r, "conrelid");
        let attributes = crate::pgcatalog::built_in("pg_attribute", cat.release);
        super::cat::text_elements(&field(r, "conkey"))
            .iter()
            .filter_map(|k| {
                attributes
                    .iter()
                    .find(|a| field(a, "attrelid") == relid && field(a, "attnum") == *k)
                    .map(|a| quote(&field(a, "attname")))
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    Ok(Some(match field(r, "contype").as_str() {
        "n" => format!("NOT NULL {}", columns()),
        "p" => format!("PRIMARY KEY ({})", columns()),
        "u" => format!("UNIQUE ({})", columns()),
        "c" => {
            let name = field(r, "conname");
            let Some((_, _, written)) = INFORMATION_SCHEMA_CHECKS
                .iter()
                .find(|(release, n, _)| *release == cat.release && *n == name)
            else {
                return Ok(None);
            };
            let ty = field(r, "contypid").parse::<u32>().unwrap_or(0);
            let a = Analyzer {
                cat,
                columns: Vec::new(),
                value: Some(cat.base_and_typmod(ty, -1)),
                scope: None,
            };
            let node = a.boolean(a.expr(&super::parse_expr(written)?)?)?;
            let mut p = Printer {
                cat,
                paren: pretty,
                indent: true,
                level: 0,
                buf: String::new(),
                relations: Vec::new(),
                q: Default::default(),
            };
            p.expr(&node, false)?;
            format!("CHECK ({})", p.buf)
        }
        _ => return Ok(None),
    }))
}

/// An index's trees as pg_index keeps them: its key expressions as one list, none where it has
/// none, and its predicate; with the table they read.
/// An index's key expressions as one list, its predicate, and the table they read.
type Trees = (Option<Node>, Option<Node>, u32);

pub(crate) fn index_trees(cat: &Cat, oid: u32) -> Result<Option<Trees>> {
    let Some(ix) = index_of(cat.catalog, oid) else {
        return Ok(None);
    };
    let t = ix.table;
    let rel = cat.catalog.oids.of(&Object::Class(full(&t.name))).unwrap_or(0);
    let a = analyzer(cat, t);
    let mut exprs = Vec::new();
    for k in &ix.keys {
        if let (None, Some(e)) = (k.column, &k.expr) {
            exprs.push(a.expr(&super::parse_expr(e)?)?);
        }
    }
    let pred = match &ix.predicate {
        Some(p) => Some(a.boolean(a.expr(&super::parse_expr(p)?)?)?),
        None => None,
    };
    Ok(Some(((!exprs.is_empty()).then_some(Node::List(exprs)), pred, rel)))
}

/// pg_get_triggerdef: a trigger of the file's as pg_get_triggerdef_worker writes it, as the
/// statement that would make it: its table schema-qualified, or where pretty named as the search
/// path finds it, the table its constraint names after FROM so in either, its function by its
/// name; none for an OID that names no trigger.
pub(crate) fn triggerdef(cat: &Cat, oid: u32, pretty: bool) -> Result<Option<String>> {
    use crate::regs::{reg_text, RegKind};
    let catalog = cat.catalog;
    if !matches!(catalog.oids.object(oid), Some(Object::Trigger(..))) {
        return Ok(None);
    }
    let own = oid.to_string();
    let Some(row) = crate::pgcatalog::file_rows(catalog, "pg_trigger")
        .into_iter()
        .find(|r| r.get("oid").cloned().flatten().as_deref() == Some(own.as_str()))
    else {
        return Ok(None);
    };
    let text = |c: &str| row.get(c).cloned().flatten().unwrap_or_default();
    let number = |c: &str| text(c).parse::<u32>().unwrap_or(0);
    let tgtype = number("tgtype");
    let constraint = number("tgconstraint") != 0;
    let mut s = format!(
        "CREATE {}TRIGGER {} ",
        if constraint { "CONSTRAINT " } else { "" },
        quote(&text("tgname"))
    );
    s.push_str(match (tgtype & TRIGGER_BEFORE != 0, tgtype & TRIGGER_INSTEAD != 0) {
        (true, _) => "BEFORE",
        (_, true) => "INSTEAD OF",
        _ => "AFTER",
    });
    // A trigger CREATE TRIGGER made, as the catalog keeps it.
    let made = match catalog.oids.object(oid) {
        Some(Object::Trigger(t, n, crate::oids::trigger::USER)) => {
            catalog.triggers.iter().find(|x| full(&x.table) == *t && x.name == *n)
        }
        _ => None,
    };
    let events: Vec<String> = [
        (TRIGGER_INSERT, "INSERT"),
        (TRIGGER_DELETE, "DELETE"),
        (TRIGGER_UPDATE, "UPDATE"),
        (TRIGGER_TRUNCATE, "TRUNCATE"),
    ]
    .into_iter()
    .filter(|(bit, _)| tgtype & bit != 0)
    .map(|(bit, e)| match made {
        Some(x) if bit == TRIGGER_UPDATE && !x.columns.is_empty() => {
            let cols: Vec<String> = x.columns.iter().map(|c| quote(c)).collect();
            format!("{e} OF {}", cols.join(", "))
        }
        _ => e.to_string(),
    })
    .collect();
    let rel = number("tgrelid");
    let on = match (pretty, catalog.oids.object(rel)) {
        (false, Some(Object::Class(name))) => {
            let (schema, table) = parts(name);
            format!("{}.{}", quote(schema), quote(table))
        }
        _ => reg_text(RegKind::Class, rel, cat.release),
    };
    s.push_str(&format!(" {} ON {on} ", events.join(" OR ")));
    if constraint {
        let other = number("tgconstrrelid");
        if other != 0 {
            s.push_str(&format!("FROM {} ", reg_text(RegKind::Class, other, cat.release)));
        }
        if text("tgdeferrable") != "t" {
            s.push_str("NOT ");
        }
        s.push_str("DEFERRABLE INITIALLY ");
        s.push_str(if text("tginitdeferred") == "t" { "DEFERRED " } else { "IMMEDIATE " });
    }
    if let Some(x) = made.filter(|x| x.old_table.is_some() || x.new_table.is_some()) {
        s.push_str("REFERENCING ");
        if let Some(t) = &x.old_table {
            s.push_str(&format!("OLD TABLE AS {} ", quote(t)));
        }
        if let Some(t) = &x.new_table {
            s.push_str(&format!("NEW TABLE AS {} ", quote(t)));
        }
    }
    s.push_str(if tgtype & TRIGGER_ROW != 0 { "FOR EACH ROW " } else { "FOR EACH STATEMENT " });
    if let Some((x, when)) = made.and_then(|x| Some((x, x.when.as_ref()?))) {
        let q = crate::ddl::triggers::when_query(catalog, &x.table, when)?;
        let node = q.targets.first().map(|t| t.expr.clone());
        let q = std::rc::Rc::new(q);
        let dpns = std::rc::Rc::new(super::viewdef::Dpns::of(q, &[]));
        let mut p = Printer {
            cat,
            paren: pretty,
            indent: true,
            level: 0,
            buf: String::new(),
            relations: Vec::new(),
            q: super::viewdef::Ctx {
                ns: vec![dpns],
                varprefix: true,
                ..Default::default()
            },
        };
        if let Some(node) = node {
            p.expr(&node, false)?;
        }
        s.push_str(&format!("WHEN ({}) ", p.buf));
    }
    let args: Vec<String> = made
        .map(|x| x.args.iter().map(|a| super::print::literal(a)).collect())
        .unwrap_or_default();
    s.push_str(&format!(
        "EXECUTE FUNCTION {}({})",
        reg_text(RegKind::Proc, number("tgfoid"), cat.release),
        args.join(", ")
    ));
    Ok(Some(s))
}

/// pg_trigger.tgtype's bits, as trigger.h numbers them.
const TRIGGER_ROW: u32 = 1;
const TRIGGER_BEFORE: u32 = 2;
const TRIGGER_INSERT: u32 = 4;
const TRIGGER_DELETE: u32 = 8;
const TRIGGER_UPDATE: u32 = 16;
const TRIGGER_TRUNCATE: u32 = 32;
const TRIGGER_INSTEAD: u32 = 64;

/// Whether an index of the file has expression keys, and whether it has a predicate.
pub(crate) fn index_has_trees(catalog: &crate::catalog::Catalog, oid: u32) -> (bool, bool) {
    match index_of(catalog, oid) {
        Some(ix) => (
            ix.keys.iter().any(|k| k.column.is_none()),
            ix.predicate.is_some(),
        ),
        None => (false, false),
    }
}

const INDOPTION_DESC: i16 = 1;
const INDOPTION_NULLS_FIRST: i16 = 2;

/// Each key of a file's index as pg_index's `indclass` and `indoption` hold it: the OID of the
/// operator class it names, else of its type's default under the method; DESC and NULLS FIRST as
/// their bits where the method orders, as a B-tree alone does. None for an OID no index of the
/// file's has.
pub(crate) fn index_classes(cat: &Cat, oid: u32) -> Result<Option<(Vec<u32>, Vec<i16>)>> {
    let Some(ix) = index_of(cat.catalog, oid) else {
        return Ok(None);
    };
    let t = ix.table;
    let a = analyzer(cat, t);
    let am = method_oid(ix.method);
    let mut classes = Vec::new();
    let mut options = Vec::new();
    for k in &ix.keys {
        let named = k.opclass.strip_prefix("pg_catalog.").unwrap_or(&k.opclass);
        let class = match named.is_empty() {
            false => Some(named.to_string()),
            true => {
                let keytype = match (k.column, &k.expr) {
                    (Some(c), _) => super::column_type(cat, &t.columns[c]).0,
                    (None, Some(e)) => a.expr(&super::parse_expr(e)?)?.ty(),
                    _ => 0,
                };
                default_opclass(cat, keytype, am)
            }
        };
        classes.push(class.map_or(0, |n| opclass_oid(cat.release, &n, am)));
        options.push(match ix.method {
            Method::Btree => {
                (if k.desc { INDOPTION_DESC } else { 0 })
                    | (if k.nulls_first { INDOPTION_NULLS_FIRST } else { 0 })
            }
            _ => 0,
        });
    }
    Ok(Some((classes, options)))
}

/// pg_get_partkeydef: a partitioned table's key as 18.6's pg_get_partkeydef_worker prints it,
/// each key a column by its name or an expression, its COLLATE where it is another than the key's
/// own and its operator class where it is another than its type's default; none for any other
/// relation.
pub(crate) fn partkeydef(cat: &Cat, oid: u32) -> Result<Option<String>> {
    use crate::hierarchy::Strategy;
    let Some(t) = super::table_of(cat.catalog, oid) else {
        return Ok(None);
    };
    let Some(p) = cat.catalog.hierarchy.partitioned(&t.name) else {
        return Ok(None);
    };
    let a = analyzer(cat, t);
    let am = method_oid(match p.strategy {
        Strategy::Hash => Method::Hash,
        _ => Method::Btree,
    });
    let mut buf = format!("{} (", p.strategy.word());
    for (n, k) in p.keys.iter().enumerate() {
        if n > 0 {
            buf.push_str(", ");
        }
        let (keytype, keycol) = match (&k.column, &k.expr) {
            _ if k.whole => {
                buf.push_str(&format!("({}.*)", quote(parts(&full(&t.name)).1)));
                (crate::pgcatalog::type_oid_of(cat.catalog, k.ty, None), None)
            }
            (Some(c), _) => {
                let col = t.columns.iter().find(|x| x.name == *c);
                buf.push_str(&quote(c));
                (col.map_or(0, |col| super::column_type(cat, col).0), col)
            }
            (None, Some(e)) => {
                let node = a.expr(&super::parse_expr(e)?)?;
                let s = printed(cat, t, oid, &node, false)?;
                match looks_like_function(&node) {
                    true => buf.push_str(&s),
                    false => buf.push_str(&format!("({s})")),
                }
                (node.ty(), None)
            }
            _ => (0, None),
        };
        if let Some(c) = &k.collation {
            if !keycol.is_some_and(|x| crate::catalog::own_collation(x, c)) {
                buf.push_str(&format!(" COLLATE {}", collation_shown(c)));
            }
        }
        if default_opclass(cat, keytype, am).as_deref() != Some(k.opclass.as_str()) {
            buf.push_str(&format!(" {}", quote(&k.opclass)));
        }
    }
    buf.push(')');
    Ok(Some(buf))
}

/// A partitioned table's key expressions as pg_get_expr prints its partexprs list: each printed
/// as a lone expression, a comma between them; none where its key holds none.
pub(crate) fn partexprs(cat: &Cat, oid: u32) -> Result<Option<String>> {
    let Some(t) = super::table_of(cat.catalog, oid) else {
        return Ok(None);
    };
    let Some(p) = cat.catalog.hierarchy.partitioned(&t.name) else {
        return Ok(None);
    };
    let a = analyzer(cat, t);
    let mut shown = Vec::new();
    for k in p.keys.iter().filter(|k| k.expressed()) {
        let Some(e) = &k.expr else {
            shown.push(format!("{}.*", quote(parts(&full(&t.name)).1)));
            continue;
        };
        let node = a.expr(&super::parse_expr(e)?)?;
        shown.push(printed(cat, t, oid, &node, false)?);
    }
    Ok((!shown.is_empty()).then(|| shown.join(", ")))
}

/// pg_get_statisticsobjdef, or with `columns_only` pg_get_statisticsobjdef_columns: its columns in
/// the table's order, then its expressions; its kinds where it names some and not all.
pub(crate) fn statisticsdef(cat: &Cat, oid: u32, columns_only: bool) -> Result<Option<String>> {
    let catalog = cat.catalog;
    let Some(Object::StatisticExt(name)) = catalog.oids.object(oid) else {
        return Ok(None);
    };
    let Some(s) = catalog.statistics.iter().find(|s| s.name == *name) else {
        return Ok(None);
    };
    let Some(t) = catalog.tables.iter().find(|t| full(&t.name) == full(&s.table)) else {
        return Ok(None);
    };
    let rel = catalog.oids.of(&Object::Class(full(&t.name))).unwrap_or(0);
    let mut items: Vec<String> = s.columns.iter().map(|c| quote(c)).collect();
    for e in &s.exprs {
        let node = crate::ddl::statistics::expr_tree(catalog, &s.table, e)?;
        let text = printed(cat, t, rel, &node, true)?;
        items.push(match looks_like_function(&node) {
            true => text,
            false => format!("({text})"),
        });
    }
    if columns_only {
        return Ok(Some(items.join(", ")));
    }
    let (schema, own) = parts(name);
    let mut out = format!("CREATE STATISTICS {}.{}", quote(schema), quote(own));
    let named: Vec<&str> = [('d', "ndistinct"), ('f', "dependencies"), ('m', "mcv")]
        .into_iter()
        .filter(|(k, _)| s.kinds.contains(k))
        .map(|(_, w)| w)
        .collect();
    if named.len() < 3 && items.len() > 1 {
        out.push_str(&format!(" ({})", named.join(", ")));
    }
    out.push_str(&format!(
        " ON {} FROM {}",
        items.join(", "),
        crate::regs::reg_text(crate::regs::RegKind::Class, rel, cat.release)
    ));
    Ok(Some(out))
}
