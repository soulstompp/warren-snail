//! A partition placed under its partitioned table, by ATTACH PARTITION or by a CREATE TABLE beside
//! a default partition, held to its bound against the rows it and its siblings hold.

use super::change::Change;
use super::pipeline::Value;
use super::statement::Row;
use super::Snail;
use crate::catalog::{Catalog, Table};
use crate::hierarchy::{Bound, Partitioned};
use crate::{Error, Result};
use arrow::array::{Array, Int64Array};

impl Snail {
    /// Refused where a partition the declaration places holds a row outside its bound, or where its
    /// partitioned table's default partition holds a row the new bound takes, each in 18.6's words.
    pub(super) fn partitions_checked(&self, after: &Catalog) -> Result<()> {
        let (before, now) = (&self.catalog.hierarchy, &after.hierarchy);
        for i in now.inherits.iter().filter(|i| i.bound.is_some()) {
            if before.bound(&i.child).is_some() {
                continue;
            }
            let shown = |t: &str| crate::path::parts(t).1.to_string();
            // Its own rows, where it stood before as a table of its own.
            if self.catalog.table(&i.child).is_some() {
                for leaf in crate::hierarchy::leaves(&self.catalog, &i.child) {
                    let outside = match crate::hierarchy::partition_condition(after, &i.child) {
                        Some(condition) => {
                            self.counted(&leaf, &format!("({condition}) IS FALSE"))? > 0
                        }
                        None => self.hashed_outside(after, &i.parent, &leaf, i.bound.as_ref())?,
                    };
                    if outside {
                        return Err(Error::coded(
                            "23514",
                            format!(
                                "partition constraint of relation \"{}\" is violated by some row",
                                shown(&leaf)
                            ),
                        ));
                    }
                }
            }
            // The default partition's rows the new bound takes.
            let Some(default) = now.default_of(&i.parent).filter(|d| *d != i.child) else {
                continue;
            };
            if self.catalog.table(default).is_none() {
                continue;
            }
            let p = now.partitioned(&i.parent).expect("a partitioned parent");
            let Some(condition) = crate::hierarchy::bound_condition(p, i.bound.as_ref().unwrap())
            else {
                continue;
            };
            for leaf in crate::hierarchy::leaves(&self.catalog, default) {
                if self.counted(&leaf, &format!("({condition}) IS TRUE"))? > 0 {
                    return Err(Error::coded(
                        "23514",
                        format!(
                            "updated partition constraint for default partition \"{}\" would be \
                             violated by some row",
                            shown(default)
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    /// The rows of a table that meet a condition on its columns.
    fn counted(&self, table: &str, condition: &str) -> Result<i64> {
        let Some(t) = self.catalog.table(table) else {
            return Ok(0);
        };
        let columns = t
            .own_columns()
            .iter()
            .map(|c| format!("\"{}\"", c.name.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(", ");
        let q = format!(
            "WITH r AS (SELECT {columns} FROM ONLY {}) SELECT count(*) AS n FROM r WHERE {condition}",
            crate::path::spelled(&t.name)
        );
        let (b, _) = self.answer(&q, None)?;
        Ok(b.column(0)
            .as_any()
            .downcast_ref::<Int64Array>()
            .map_or(0, |a| a.value(0)))
    }
}

impl Snail {
    /// Refused where a row written into a partition lies outside its bound, or outside the bound of
    /// a partition it lies under, in 18.6's words.
    pub(super) fn bounds_held(&self, table: &Table, rows: &[&Row]) -> Result<()> {
        bounds_held_in(&self.catalog, table, rows)
    }

    /// Whether a row of `table` lies within the bound of the partition `child` (`within_in`).
    pub(super) fn within<'s>(
        &'s self,
        child: &str,
        table: &'s Table,
    ) -> Result<Box<dyn Fn(&Row) -> Result<bool> + 's>> {
        within_in(&self.catalog, child, table)
    }
}

/// `Snail::bounds_held`, over a catalog.
pub(crate) fn bounds_held_in(catalog: &Catalog, table: &Table, rows: &[&Row]) -> Result<()> {
    if rows.is_empty() || catalog.hierarchy.bound(&table.name).is_none() {
        return Ok(());
    }
    let mut child = table.name.clone();
    while let Some((parent, _)) = catalog.hierarchy.bound(&child) {
        let parent = parent.to_string();
        let within = within_in(catalog, &child, table)?;
        for r in rows {
            if !within(r)? {
                return Err(Error::coded(
                    "23514",
                    format!(
                        "new row for relation \"{}\" violates partition constraint{}",
                        crate::path::parts(&table.name).1,
                        super::fill::failing(table, r)
                    ),
                ));
            }
        }
        child = parent;
    }
    Ok(())
}

/// Whether a row of `table` lies within the bound of the partition `child`, `table` itself or
/// a table under it: a hash partition's by the hash of its keys, any other's by its condition,
/// a NULL condition taking the row as 18.6's check takes it.
pub(crate) fn within_in<'s>(
    catalog: &'s Catalog,
    child: &str,
    table: &'s Table,
) -> Result<Box<dyn Fn(&Row) -> Result<bool> + 's>> {
    let h = &catalog.hierarchy;
    let Some((parent, bound)) = h.bound(child) else {
        return Ok(Box::new(|_| Ok(true)));
    };
    let p = h.partitioned(parent).expect("a partitioned parent").clone();
    if let Bound::Hash { modulus, remainder } = *bound {
        let collators = collators_in(catalog, &p)?;
        return Ok(Box::new(move |r| {
            let texts = key_texts(table, &p, r)?;
            let keys: Vec<crate::hashed::Keyed> = p
                .keys
                .iter()
                .zip(&texts)
                .zip(&collators)
                .map(|((k, v), by)| (k.ty, v.as_deref(), *by))
                .collect();
            crate::hashed::satisfies(&keys, modulus, remainder)
        }));
    }
    let condition = crate::hierarchy::partition_condition(catalog, child)
        .unwrap_or_else(|| "true".to_string());
    let e = super::image::parse_expr(&condition).map_err(|e| Error::new(e.to_string()))?;
    let names: Vec<String> = table.columns.iter().map(|c| c.name.clone()).collect();
    Ok(Box::new(move |r| {
        let full = super::fill::with_virtual(table, r)?;
        let vals: Vec<Value> = full
            .iter()
            .zip(&table.columns)
            .map(|(d, c)| super::fill::value_of(d, c.ty))
            .collect();
        let v = super::pipeline::eval_on(
            &e,
            &names,
            &vals,
            table.release,
            &super::pipeline::Casings::of_table(table, &catalog.collations),
        )?;
        Ok(!matches!(v, Value::Bool(false)))
    }))
}

/// The collator of each key of a partitioned table keyed under a nondeterministic collation.
fn collators_in(catalog: &Catalog, p: &Partitioned) -> Result<Vec<Option<&'static crate::collations::Collator>>> {
    p.keys
        .iter()
        .map(|k| {
            let declared = k.collated.as_deref().and_then(|n| {
                catalog
                    .collations
                    .iter()
                    .find(|c| crate::oids::full(&c.name) == crate::oids::full(n))
                    .filter(|c| !c.deterministic)
            });
            let Some(c) = declared else {
                return Ok(None);
            };
            let spec = crate::catalog::library_spec(&c.name, &catalog.collations)
                .ok_or_else(|| crate::collations::unbuilt(&c.name))?;
            crate::collations::open(&spec, &c.name).map(|(_, by)| Some(by))
        })
        .collect()
}

impl Snail {
    /// Whether a table holds a row whose keys' hash lies outside a hash partition's bound.
    fn hashed_outside(
        &self,
        after: &Catalog,
        parent: &str,
        table: &str,
        bound: Option<&crate::hierarchy::Bound>,
    ) -> Result<bool> {
        let (Some(p), Some(crate::hierarchy::Bound::Hash { modulus, remainder })) =
            (after.hierarchy.partitioned(parent), bound)
        else {
            return Ok(false);
        };
        let Some(t) = self.catalog.table(table) else {
            return Ok(false);
        };
        // A key under a nondeterministic collation hashes the bytes its collator keys it by.
        let collators = p
            .keys
            .iter()
            .map(|k| {
                let declared = k.collated.as_deref().and_then(|n| {
                    self.catalog
                        .collations
                        .iter()
                        .find(|c| crate::oids::full(&c.name) == crate::oids::full(n))
                        .filter(|c| !c.deterministic)
                });
                let Some(c) = declared else {
                    return Ok(None);
                };
                let spec = crate::catalog::library_spec(&c.name, &self.catalog.collations)
                    .ok_or_else(|| crate::collations::unbuilt(&c.name))?;
                crate::collations::open(&spec, &c.name).map(|(_, by)| Some(by))
            })
            .collect::<Result<Vec<_>>>()?;
        let columns = t
            .own_columns()
            .iter()
            .map(|c| format!("\"{}\"", c.name.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(", ");
        let keys = p
            .keys
            .iter()
            .map(|k| format!("({})::text", k.read()))
            .collect::<Vec<_>>()
            .join(", ");
        let q = format!(
            "WITH r AS (SELECT {columns} FROM ONLY {}) SELECT {keys} FROM r",
            crate::path::spelled(&t.name)
        );
        let (b, _) = self.answer(&q, None)?;
        let texts = b
            .columns()
            .iter()
            .map(|c| arrow::compute::cast(c, &arrow::datatypes::DataType::Utf8))
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| Error::new(e.to_string()))?;
        let texts: Vec<&arrow::array::StringArray> =
            texts.iter().map(|c| c.as_any().downcast_ref().expect("cast to text")).collect();
        for r in 0..b.num_rows() {
            let row: Vec<_> = p
                .keys
                .iter()
                .zip(&texts)
                .zip(&collators)
                .map(|((k, c), by)| (k.ty, (!c.is_null(r)).then(|| c.value(r)), *by))
                .collect();
            if !crate::hashed::satisfies(&row, *modulus, *remainder)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// ON CONFLICT DO UPDATE's refusal of a row it would set outside its partition, in 18.6's words.
/// 18.6's refusal of a row to be written that a commit moved to another partition since it was
/// found.
pub(super) fn moved_concurrently() -> Error {
    Error::coded(
        "40001",
        "tuple to be locked was already moved to another partition due to concurrent update",
    )
}

pub(super) fn moved_on_conflict() -> Error {
    Error::coded(
        "0A000",
        "invalid ON UPDATE specification\nDETAIL:  The result tuple would appear in a \
         different partition than the original tuple.",
    )
}

/// Each key of a partitioned table on a row of a table under it, as its type writes it: a column
/// by its name, an expression read on the row; NULL as none.
pub(super) fn key_texts(table: &Table, p: &Partitioned, row: &Row) -> Result<Vec<Option<String>>> {
    let names: Vec<String> = table.columns.iter().map(|c| c.name.clone()).collect();
    p.keys
        .iter()
        .map(|k| {
            let d = match (&k.column, &k.expr) {
                (Some(c), _) => {
                    let at = names
                        .iter()
                        .position(|n| n == c)
                        .ok_or_else(|| Error::new(format!("no column {c} in {}", table.name)))?;
                    row[at].clone()
                }
                (None, Some(e)) => {
                    let e = super::image::parse_expr(e).map_err(|e| Error::new(e.to_string()))?;
                    let full = super::fill::with_virtual(table, row)?;
                    let vals: Vec<Value> = full
                        .iter()
                        .zip(&table.columns)
                        .map(|(d, c)| super::fill::value_of(d, c.ty))
                        .collect();
                    let v = super::pipeline::eval_on(
                        &e,
                        &names,
                        &vals,
                        table.release,
                        &super::pipeline::Casings::of_table(table, &[]),
                    )?;
                    super::fill::assign_value(v, k.ty, "")?
                }
                _ => super::statement::Datum::Null,
            };
            Ok(match d {
                super::statement::Datum::Null => None,
                d => Some(crate::composed::scalar_out(k.ty, &d)),
            })
        })
        .collect()
}

impl Snail {
    /// A statement's own UPDATE or DELETE of a table heading others, run as 18.6 runs it on each
    /// table under it: each table's statement in turn, in one transaction where none is open, its
    /// rows and its RETURNING's together; a row an UPDATE moves past its partition's bound taken
    /// from it and written again from the top once every table's statement has run, as 18.6 moves
    /// it, and so read by none of them again, each met against its partition's rows as the next
    /// table's statement begins (`moved_tried`).
    pub(super) fn written_per_table(
        &mut self,
        roots: &[String],
        statements: Vec<String>,
        params: &[Option<String>],
    ) -> Result<super::Done> {
        let alone = self.begun.is_none();
        if alone {
            self.execute("BEGIN")?;
        }
        self.moving = Some(Vec::new());
        self.moving_roots = roots.to_vec();
        self.split = Some(None);
        let run = self.per_table_run(&statements, params);
        self.split = None;
        self.split_tops = false;
        self.moved_from = Vec::new();
        self.moving = None;
        self.moving_roots = Vec::new();
        match run {
            Ok(mut done) => {
                if alone {
                    let c = self.execute("COMMIT")?;
                    done.generation = c.generation;
                    done.pages_written += c.pages_written;
                    done.pages_reused += c.pages_reused;
                }
                Ok(done)
            }
            Err(e) => {
                if alone {
                    let _ = self.execute("ROLLBACK");
                }
                Err(e)
            }
        }
    }

    fn per_table_run(
        &mut self,
        statements: &[String],
        params: &[Option<String>],
    ) -> Result<super::Done> {
        let mut done: Option<super::Done> = None;
        let mut answers = Vec::new();
        for (i, s) in statements.iter().enumerate() {
            let d = self.execute_with(s, params)?;
            // The rows moved so far meet what their partitions hold before the next table's
            // statement runs, as 18.6 writes each as its scan reaches it.
            if i + 1 < statements.len() && self.moving.as_ref().is_some_and(|m| !m.is_empty()) {
                self.moved_tried()?;
            }
            if let Some(a) = &d.answer {
                answers.push(a.clone());
            }
            done = Some(match done {
                None => d,
                Some(mut all) => {
                    all.rows += d.rows;
                    all.pages_read += d.pages_read;
                    all.pages_written += d.pages_written;
                    all.rewritten += d.rewritten;
                    all.blocks_pruned += d.blocks_pruned;
                    all.orders = all.orders.max(d.orders);
                    all.pages_reused += d.pages_reused;
                    all.notices.extend(d.notices);
                    all
                }
            });
        }
        let mut done = done.expect("a table holds the subtree's rows");
        // The tables' RETURNING rows together, typed as the first that returned any.
        let held: Vec<&arrow::record_batch::RecordBatch> =
            answers.iter().filter(|a| a.num_rows() > 0).collect();
        if let Some(first) = held.first().copied().or(answers.first()) {
            done.answer = Some(
                arrow::compute::concat_batches(&first.schema(), held)
                    .map_err(|e| Error::new(e.to_string()))?,
            );
        }
        let moved = self.moving.replace(Vec::new()).unwrap_or_default();
        for insert in self.moved_inserts(&moved) {
            let d = self.execute_with(&insert, &[] as &[Option<String>])?;
            done.pages_read += d.pages_read;
            done.pages_written += d.pages_written;
        }
        Ok(done)
    }

    /// For each table UPDATEs through which moved rows, the INSERT from its top writing them, each
    /// as its own values.
    fn moved_inserts(&self, moved: &[(String, Row)]) -> Vec<String> {
        self.moving_roots
            .iter()
            .filter_map(|root| {
                let under: Vec<(String, Row)> = moved
                    .iter()
                    .filter(|(from, _)| self.moving_root_of(from) == Some(root.as_str()))
                    .cloned()
                    .collect();
                (!under.is_empty()).then(|| self.moved_insert(root, &under))
            })
            .collect()
    }

    /// The table of `moving_roots` a partition lies under.
    fn moving_root_of(&self, table: &str) -> Option<&str> {
        let mut at = table;
        loop {
            if let Some(r) = self.moving_roots.iter().find(|r| r.as_str() == at) {
                return Some(r);
            }
            at = self.catalog.hierarchy.bound(at)?.0;
        }
    }

    /// The INSERT from the top of `root` writing the rows an UPDATE through it moved, each as its
    /// own values.
    fn moved_insert(&self, root: &str, moved: &[(String, Row)]) -> String {
        let to = self.catalog.table(root).expect("the table written");
        let columns: Vec<&crate::catalog::Column> =
            to.own_columns().iter().filter(|c| c.generated.is_none()).collect();
        let rows: Vec<String> = moved
            .iter()
            .map(|(from, r)| {
                let from = self.catalog.table(from).expect("a partition written");
                let values: Vec<String> = columns
                    .iter()
                    .map(|c| {
                        let at = from.columns.iter().position(|x| x.name == c.name);
                        match at.map(|a| &r[a]) {
                            None | Some(super::statement::Datum::Null) => {
                                format!("CAST(NULL AS {})", c.ty.pg_name())
                            }
                            Some(d) => format!(
                                "CAST('{}' AS {})",
                                crate::composed::scalar_out(c.ty, d).replace('\'', "''"),
                                c.ty.pg_name()
                            ),
                        }
                    })
                    .collect();
                format!("({})", values.join(", "))
            })
            .collect();
        let names: Vec<String> =
            columns.iter().map(|c| super::calls::quote_ident(&c.name)).collect();
        format!(
            "INSERT INTO {} ({}) OVERRIDING SYSTEM VALUE VALUES {}",
            crate::path::spelled(root),
            names.join(", "),
            rows.join(", ")
        )
    }

    /// The rows UPDATEs through their tables have moved so far, written into their partitions under
    /// a savepoint no statement can name and taken back: refused where 18.6 refuses one as its
    /// scan reaches it, a key one of those partitions still holds among them.
    fn moved_tried(&mut self) -> Result<()> {
        const TRIED: &str = "\0moved";
        let moved = self.moving.clone().unwrap_or_default();
        let inserts = self.moved_inserts(&moved);
        self.savepoint(TRIED)?;
        let tried = inserts
            .iter()
            .try_for_each(|i| self.execute_with(i, &[] as &[Option<String>]).map(drop));
        match tried {
            Ok(_) => {
                self.rollback_to(TRIED)?;
                self.release_savepoint(TRIED)
            }
            Err(e) => {
                let _ = self.release_savepoint(TRIED);
                Err(e)
            }
        }
    }

    /// Whether a partition's new row leaves its bound, or a bound it lies under, while an UPDATE
    /// through its partitioned table runs.
    pub(super) fn leaves_bound(&self, table: &Table, row: &Row) -> Result<bool> {
        match self.moving {
            None => Ok(false),
            Some(_) => self.outside_bound(table, row),
        }
    }

    /// A partition's changes while an UPDATE through its partitioned table runs: each row whose new
    /// version leaves the partition's bound, or a bound it lies under, taken from it, its new
    /// version kept to be written again from the top.
    pub(super) fn moved_out(&mut self, table: &Table, changes: Vec<Change>) -> Result<Vec<Change>> {
        if self.moving.is_none() || self.catalog.hierarchy.bound(&table.name).is_none() {
            return Ok(changes);
        }
        let mut out = Vec::with_capacity(changes.len());
        let mut moved = Vec::new();
        for c in changes {
            match c {
                Change::Replace(o, n) => match self.leaves_bound(table, &n)? {
                    false => out.push(Change::Replace(o, n)),
                    true => {
                        out.push(Change::Delete(o.clone()));
                        self.moved_from.push((table.name.clone(), o));
                        moved.push((table.name.clone(), n));
                    }
                },
                c => out.push(c),
            }
        }
        if let Some(m) = self.moving.as_mut() {
            m.extend(moved);
        }
        Ok(out)
    }
}

impl Snail {
    /// The partition a new row of a partitioned table lies in, at any depth, and the row as that
    /// partition holds it, its generated columns computed; refused where no partition takes it,
    /// in 18.6's words.
    pub(super) fn routed(&self, root: &Table, row: &Row) -> Result<(usize, Row)> {
        routed_in(&self.catalog, root, row)
    }
}

/// `Snail::routed`, over a catalog.
pub(crate) fn routed_in(catalog: &Catalog, root: &Table, row: &Row) -> Result<(usize, Row)> {
    let h = &catalog.hierarchy;
    let mut at = root.name.clone();
    while let Some(p) = h.partitioned(&at) {
        let mut found = None;
        for i in h.children(&at).filter(|i| i.bound != Some(Bound::Default)) {
            if within_in(catalog, &i.child, root)?(row)? {
                found = Some(i.child.clone());
                break;
            }
        }
        let Some(next) = found.or_else(|| h.default_of(&at).map(str::to_string)) else {
            let texts = key_texts(root, p, row)?;
            let names: Vec<String> = p
                .keys
                .iter()
                .map(|k| match (&k.column, &k.expr) {
                    (Some(c), _) => c.clone(),
                    (None, Some(e)) => e.clone(),
                    _ => String::new(),
                })
                .collect();
            let values: Vec<String> = texts
                .into_iter()
                .map(|v| v.unwrap_or_else(|| "null".to_string()))
                .collect();
            return Err(Error::coded(
                "23514",
                format!(
                    "no partition of relation \"{}\" found for row\nDETAIL:  Partition key of the \
                     failing row contains ({}) = ({}).",
                    crate::path::parts(&at).1,
                    names.join(", "),
                    values.join(", ")
                ),
            ));
        };
        at = next;
    }
    let li = catalog
        .tables
        .iter()
        .position(|t| t.name == at)
        .ok_or_else(|| Error::new(format!("the partition {at} is not in the file")))?;
    let leaf = &catalog.tables[li];
    let mut out: Row = leaf
        .columns
        .iter()
        .map(|c| {
            root.own_columns()
                .iter()
                .position(|x| x.name == c.name)
                .map_or(super::statement::Datum::Null, |a| row[a].clone())
        })
        .collect();
    super::fill::generate(leaf, &mut out)?;
    Ok((li, out))
}

impl Snail {
    /// Whether a row of a partition lies outside its bound, or outside a bound it lies under.
    pub(super) fn outside_bound(&self, table: &Table, row: &Row) -> Result<bool> {
        let mut child = table.name.clone();
        while let Some((parent, _)) = self.catalog.hierarchy.bound(&child) {
            if !self.within(&child, table)?(row)? {
                return Ok(true);
            }
            child = parent.to_string();
        }
        Ok(false)
    }

    /// The rows of a partitioned table whose columns `columns` hold `key`, looked for in the
    /// partition a proposed row `row` is routed to, each as the partitioned table reads it; each
    /// kept with its partition and the row as that partition holds it (`held_in`).
    pub(super) fn held_routed(
        &mut self,
        root: &Table,
        columns: &[usize],
        row: &Row,
        key: &[super::statement::Datum],
    ) -> Result<Vec<Row>> {
        let (li, _) = self.routed(root, row)?;
        let leaf = self.catalog.tables[li].clone();
        let at = |name: &str| leaf.columns.iter().position(|c| c.name == name);
        let leaf_columns: Vec<usize> = columns
            .iter()
            .map(|&c| at(&root.columns[c].name).expect("a partition holds its table's columns"))
            .collect();
        let held = self.rows_where(li, &leaf_columns, key, false)?;
        let mut out = Vec::with_capacity(held.len());
        for h in held {
            let r: Row = root
                .columns
                .iter()
                .map(|c| at(&c.name).map_or(super::statement::Datum::Null, |a| h[a].clone()))
                .collect();
            self.held_in.push((r.clone(), li, h));
            out.push(r);
        }
        Ok(out)
    }

    /// A partitioned table's row set in place of `held`, a row of its partition `li`, as that
    /// partition holds it: each of its columns by name, those past its own as `held` holds them;
    /// refused where it would leave the partition, as 18.6 refuses ON CONFLICT DO UPDATE's.
    pub(super) fn as_held(&self, root: &Table, row: &Row, li: usize, held: &Row) -> Result<Row> {
        let leaf = &self.catalog.tables[li];
        let own = leaf.own_columns().len();
        let mut out = held.clone();
        for (i, c) in leaf.columns.iter().enumerate().take(own) {
            if let Some(a) = root.columns.iter().position(|x| x.name == c.name) {
                out[i] = row[a].clone();
            }
        }
        super::fill::generate(leaf, &mut out)?;
        if self.outside_bound(leaf, &out)? {
            return Err(moved_on_conflict());
        }
        Ok(out)
    }
}

impl Snail {
    /// The OID of the table a row written to `table` lies in: the partition a partitioned table's
    /// row is routed to, or an UPDATE through one moves it to; else `table`.
    pub(super) fn lies_in(&self, table: &Table, row: Option<&Row>) -> Result<u32> {
        let mut name = table.name.clone();
        if let Some(row) = row {
            let from = match self.catalog.hierarchy.partitioned(&table.name) {
                Some(_) => Some(table.name.as_str()),
                None => match self.leaves_bound(table, row)? {
                    true => self.moving_root_of(&table.name),
                    false => None,
                },
            };
            if let Some(root) = from {
                let root = self.catalog.table(root).expect("the table written").clone();
                let mapped: Row = root
                    .columns
                    .iter()
                    .map(|c| {
                        table
                            .columns
                            .iter()
                            .position(|x| x.name == c.name)
                            .map_or(super::statement::Datum::Null, |a| row[a].clone())
                    })
                    .collect();
                let (li, _) = self.routed(&root, &mapped)?;
                name = self.catalog.tables[li].name.clone();
            }
        }
        let class = crate::oids::Object::Class(crate::oids::full(&name));
        Ok(self.catalog.oids.of(&class).unwrap_or(0))
    }
}
