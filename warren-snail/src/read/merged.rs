//! MERGE, as 18.6's ExecMerge runs it: its target joined to its source on the statement's one
//! snapshot, each pair, and each row of either side the join leaves alone where a clause names it,
//! taking the first WHEN clause of its kind whose condition holds; read as the writes of one WITH,
//! one a clause, each finding its rows on that snapshot.

use sqlparser::ast::{
    Expr, MergeAction, MergeClauseKind, MergeInsertKind, MergeUpdateKind, OutputClause, SelectItem,
    Statement as Sql, TableFactor, VisitMut, VisitorMut,
};

use super::{Done, Snail};
use crate::{Error, Result};

/// A MERGE as the snail runs it: the WITH of its clauses' writes, its question reading what they
/// returned; the question that finds a target row two of its source's rows would change; the
/// questions that find a row an UPDATE or a DELETE of its meets failing its table's policies, each
/// with its refusal; and whether it returns rows.
pub(super) struct Merged {
    writes: String,
    twice: Option<String>,
    met: Vec<(String, Error)>,
    returning: bool,
}

/// The statement as a MERGE the snail runs, where it is one.
pub(super) fn read(catalog: &crate::catalog::Catalog, sql: &str) -> Result<Option<Merged>> {
    let head: String = sql.trim_start().chars().take(5).collect();
    if !head.eq_ignore_ascii_case("merge") {
        return Ok(None);
    }
    let parsed = super::image::parse_sql(sql)?;
    let [Sql::Merge(m)] = parsed.as_slice() else {
        return Ok(None);
    };
    let (target, alias) = match &m.table {
        TableFactor::Table { name, alias, .. } => {
            let by = match alias {
                Some(a) => a.name.to_string(),
                None => name.0.last().map(|p| p.to_string()).unwrap_or_default(),
            };
            (name.to_string(), by)
        }
        other => {
            return Err(Error::new(format!(
                "MERGE INTO {other} is not read: a MERGE's target is one table"
            )))
        }
    };
    // A materialized view's rows are written only by its own making.
    if let Some(key) = catalog.relation_key(&target) {
        if catalog.materialized(&key).is_some() {
            return Err(Error::coded(
                "0A000",
                format!(
                    "cannot execute MERGE on relation \"{}\"\nDETAIL:  This operation is not \
                     supported for materialized views.",
                    crate::path::parts(&key).1
                ),
            ));
        }
    }
    // The target's columns, which its star in RETURNING writes out.
    let columns: Vec<String> = catalog
        .relation_key(&target)
        .and_then(|k| catalog.table(&k))
        .map(|t| t.columns.iter().map(|c| c.name.clone()).collect())
        .unwrap_or_default();
    let source = super::image::written(&m.source);
    let from = match &m.source {
        TableFactor::Table { name, alias, .. } => match alias {
            Some(a) => a.name.to_string(),
            None => name.0.last().map(|p| p.to_string()).unwrap_or_default(),
        },
        TableFactor::Derived { alias: Some(a), .. } => a.name.to_string(),
        other => return Err(Error::new(format!("MERGE … USING {other} is not read"))),
    };
    // The name the source goes by, as a column's qualifier reads it.
    let from_name = match super::image::parse_expr(&from) {
        Ok(Expr::Identifier(i)) => crate::catalog::ident(&i),
        _ => from.clone(),
    };
    let on = super::image::written(&*m.on);
    let returned: Option<Vec<SelectItem>> = match &m.output {
        None => None,
        Some(OutputClause::Returning { select_items, .. }) => Some(select_items.clone()),
        Some(other) => return Err(Error::new(format!("{other} is not read"))),
    };
    // Whether its RETURNING reads its source: read through the write each clause runs as, which
    // joins the target with the source, or under NOT MATCHED BY SOURCE with none of its rows.
    let reads_source = returned
        .as_ref()
        .is_some_and(|items| reads_relation(items, &from_name));
    // Each clause's rows: its kind's, its own condition, and none an earlier clause of its kind took.
    let mut writes = Vec::new();
    let mut matched: Vec<(Option<String>, bool)> = Vec::new();
    let mut taken: [Vec<String>; 3] = Default::default();
    let mut closed = [false; 3];
    let mut met = Vec::new();
    for c in &m.clauses {
        let kind = match c.clause_kind {
            MergeClauseKind::Matched => 0,
            MergeClauseKind::NotMatched | MergeClauseKind::NotMatchedByTarget => 1,
            MergeClauseKind::NotMatchedBySource => 2,
        };
        if closed[kind] {
            continue;
        }
        let own = c.predicate.as_ref().map(super::image::written);
        let mut cond: Vec<String> = taken[kind].iter().map(|p| format!("({p}) IS NOT TRUE")).collect();
        if let Some(p) = &own {
            cond.push(format!("({p})"));
        }
        match &own {
            Some(p) => taken[kind].push(p.clone()),
            None => closed[kind] = true,
        }
        let and = |base: String| -> String {
            std::iter::once(base).chain(cond.iter().cloned()).collect::<Vec<_>>().join(" AND ")
        };
        let action = match &c.action {
            MergeAction::Update(_) => "UPDATE",
            MergeAction::Delete { .. } => "DELETE",
            MergeAction::Insert(_) => "INSERT",
            MergeAction::DoNothing { .. } => "NOTHING",
        };
        if kind == 0 {
            matched.push((own.clone(), action == "UPDATE" || action == "DELETE"));
        }
        let ret = match &returned {
            Some(items) => acted(items, action, &alias, &from, &columns),
            None => format!("1 AS \"{}\"", super::policed::UNASKED),
        };
        // A target row no source row meets returns the source's columns NULL.
        let unmet = match reads_source {
            true => format!(" (SELECT 1) AS \"merge none\" LEFT JOIN {source} ON false"),
            false => String::new(),
        };
        // The rows an UPDATE or a DELETE meets, each held to its command's policies before it
        // is changed.
        let command = match &c.action {
            MergeAction::Update(_) => Some('w'),
            MergeAction::Delete { .. } => Some('d'),
            _ => None,
        };
        if let Some(command) = command.filter(|_| kind != 1) {
            let rows = match kind {
                0 => format!("EXISTS (SELECT 1 FROM {source} WHERE {})", and(format!("({on})"))),
                _ => and(format!("NOT EXISTS (SELECT 1 FROM {source} WHERE {on})")),
            };
            for (condition, refusal) in super::policed::merge_met(catalog, &target, command) {
                met.push((
                    format!(
                        "SELECT 1 FROM {target} AS {alias} WHERE {rows} AND ({condition}) IS NOT \
                         TRUE LIMIT 1"
                    ),
                    refusal,
                ));
            }
        }
        let write = match (&c.action, kind) {
            (MergeAction::DoNothing { .. }, _) => continue,
            (MergeAction::Update(u), 0) => format!(
                "UPDATE {target} AS {alias} SET {} FROM {source} WHERE {} RETURNING {ret}",
                sets(&u.kind)?,
                and(format!("({on})"))
            ),
            (MergeAction::Update(u), 2) => format!(
                "UPDATE {target} AS {alias} SET {}{} WHERE {} RETURNING {ret}",
                sets(&u.kind)?,
                if reads_source { format!(" FROM{unmet}") } else { String::new() },
                and(format!("NOT EXISTS (SELECT 1 FROM {source} WHERE {on})"))
            ),
            (MergeAction::Delete { .. }, 0) => format!(
                "DELETE FROM {target} AS {alias} USING {source} WHERE {} RETURNING {ret}",
                and(format!("({on})"))
            ),
            (MergeAction::Delete { .. }, 2) => format!(
                "DELETE FROM {target} AS {alias}{} WHERE {} RETURNING {ret}",
                if reads_source { format!(" USING{unmet}") } else { String::new() },
                and(format!("NOT EXISTS (SELECT 1 FROM {source} WHERE {on})"))
            ),
            (MergeAction::Insert(i), 1) => {
                let columns = match i.columns.is_empty() {
                    true => String::new(),
                    false => format!(
                        " ({})",
                        i.columns.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(", ")
                    ),
                };
                let values = match &i.kind {
                    MergeInsertKind::Values(v) if v.rows.len() == 1 => {
                        if v.rows[0].content.iter().any(is_default) {
                            return Err(Error::new(
                                "DEFAULT among a MERGE's INSERT values is not read",
                            ));
                        }
                        v.rows[0].content.iter().map(super::image::written).collect::<Vec<_>>().join(", ")
                    }
                    other => return Err(Error::new(format!("a MERGE's INSERT {other} is not read"))),
                };
                // The source's row each inserted row was made from, asked after its values, which
                // its RETURNING reads by the source's name.
                let asked = match reads_source {
                    true => format!(
                        ", NULL AS \"{}{}\", {from}.*",
                        super::change::FROM_READ,
                        from_name.replace('"', "\"\"")
                    ),
                    false => String::new(),
                };
                format!(
                    "INSERT INTO {target} AS {alias}{columns} SELECT {values}{asked} FROM {source} \
                     WHERE {} RETURNING {ret}",
                    and(format!("NOT EXISTS (SELECT 1 FROM {target} AS {alias} WHERE {on})"))
                )
            }
            (action, _) => return Err(Error::new(format!("{action} is not read in this WHEN clause"))),
        };
        writes.push(write);
    }
    let writes = match writes.is_empty() {
        true => String::new(),
        false => {
            let named: Vec<String> = writes
                .iter()
                .enumerate()
                .map(|(k, w)| format!("\"merge {}\" AS ({w})", k + 1))
                .collect();
            let read: Vec<String> = (1..=writes.len())
                .map(|k| format!("SELECT * FROM \"merge {k}\""))
                .collect();
            format!("WITH {} {}", named.join(", "), read.join(" UNION ALL "))
        }
    };
    // A target row two source rows would change: the first matched clause each pair takes, where it
    // changes the row, a row of a table under the target known by its table too.
    let heads = catalog.relation_key(&target).is_some_and(|k| catalog.hierarchy.heads(&k));
    let row = match heads {
        true => format!("{alias}.tableoid, {alias}.ctid"),
        false => format!("{alias}.ctid"),
    };
    let twice = matched.iter().any(|(_, changes)| *changes).then(|| {
        let arms: Vec<String> = matched
            .iter()
            .map(|(p, changes)| {
                format!(
                    "WHEN {} THEN {}",
                    p.as_deref().unwrap_or("true"),
                    if *changes { 1 } else { 0 }
                )
            })
            .collect();
        format!(
            "SELECT 1 FROM {target} AS {alias} JOIN {source} ON {on} WHERE CASE {} ELSE 0 END = 1 \
             GROUP BY {row} HAVING count(*) > 1",
            arms.join(" ")
        )
    });
    Ok(Some(Merged {
        writes,
        twice,
        met,
        returning: returned.is_some(),
    }))
}

/// An UPDATE's SET list, as written.
fn sets(kind: &MergeUpdateKind) -> Result<String> {
    match kind {
        MergeUpdateKind::Set(a) => Ok(a.iter().map(super::image::written).collect::<Vec<_>>().join(", ")),
        #[allow(unreachable_patterns)]
        other => Err(Error::new(format!("UPDATE {other} in a MERGE is not read"))),
    }
}

/// Whether an INSERT's value is DEFAULT.
fn is_default(e: &Expr) -> bool {
    matches!(e, Expr::Identifier(i) if i.quote_style.is_none() && i.value.eq_ignore_ascii_case("default"))
}

/// RETURNING's list for one clause's write: each `merge_action()` the clause's action, the target's
/// star its columns written out, a star the source's and then the target's.
fn acted(
    items: &[SelectItem],
    action: &str,
    alias: &str,
    from: &str,
    columns: &[String],
) -> String {
    struct Acted<'a>(&'a str);
    impl VisitorMut for Acted<'_> {
        type Break = ();
        fn post_visit_expr(&mut self, e: &mut Expr) -> std::ops::ControlFlow<()> {
            if let Expr::Function(f) = e {
                if f.name.to_string().eq_ignore_ascii_case("merge_action") {
                    *e = super::image::parse_expr(&format!("'{}'::text", self.0))
                        .expect("a literal");
                }
            }
            std::ops::ControlFlow::Continue(())
        }
    }
    let mut items = items.to_vec();
    let _ = items.visit(&mut Acted(action));
    items
        .iter()
        .flat_map(|i| match i {
            SelectItem::Wildcard(_) => std::iter::once(format!("{from}.*"))
                .chain(columns.iter().map(|c| format!("{alias}.\"{}\"", c.replace('"', "\"\""))))
                .collect(),
            SelectItem::QualifiedWildcard(k, _) if k.to_string() == format!("{alias}.*") => columns
                .iter()
                .map(|c| format!("{alias}.\"{}\"", c.replace('"', "\"\"")))
                .collect(),
            other => vec![super::image::written(other)],
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether a RETURNING list names a relation's columns, by its name, its star or its whole row, or
/// every relation's by a star alone.
fn reads_relation(items: &[SelectItem], name: &str) -> bool {
    use std::ops::ControlFlow;
    let ident = crate::catalog::ident;
    items.iter().any(|i| match i {
        SelectItem::Wildcard(_) => true,
        SelectItem::QualifiedWildcard(
            sqlparser::ast::SelectItemQualifiedWildcardKind::ObjectName(o),
            _,
        ) => crate::catalog::object_name(o).rsplit('.').next() == Some(name),
        SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
            sqlparser::ast::visit_expressions(e, |x| match x {
                Expr::CompoundIdentifier(p) if p.len() >= 2 && ident(&p[p.len() - 2]) == name => {
                    ControlFlow::Break(())
                }
                Expr::Identifier(i) if ident(i) == name => ControlFlow::Break(()),
                _ => ControlFlow::Continue(()),
            })
            .is_break()
        }
        _ => false,
    })
}

impl Snail {
    /// A MERGE: refused where a target row two of its source's rows would change, as 18.6 refuses
    /// it; else its clauses' writes, its command tag MERGE and the rows they wrote, the rows its
    /// RETURNING returns among them.
    pub(super) fn merged(&mut self, merged: Merged, params: &[Option<String>]) -> Result<Done> {
        let bind = |t: &str| match params.is_empty() {
            true => Ok(t.to_string()),
            false => super::statement::with_params(t, params),
        };
        if let Some(twice) = &merged.twice {
            let (b, _) = self.ask_given(&bind(twice)?, None, &[])?;
            if b.num_rows() > 0 {
                return Err(Error::coded(
                    "21000",
                    "MERGE command cannot affect row a second time\nHINT:  Ensure that not more \
                     than one source row matches any one target row.",
                ));
            }
        }
        for (question, refusal) in &merged.met {
            let (failing, _) = self.ask_given(&bind(question)?, None, &[])?;
            if failing.num_rows() > 0 {
                return Err(refusal.clone());
            }
        }
        if merged.writes.is_empty() {
            return Ok(Done {
                statement: "MERGE",
                ..Default::default()
            });
        }
        // Its UPDATE or DELETE of a table heading others runs on each table under it, and the
        // rest read through the hierarchy as a statement is.
        let writes = bind(&merged.writes)?;
        let split = {
            let _zoned = self.in_zone();
            crate::hierarchy::with_per_table(&self.catalog, &writes)
        };
        let mut done = match split {
            Some((roots, written)) => self.written_per_table(&roots, vec![written], &[])?,
            None => {
                let through = {
                    let _zoned = self.in_zone();
                    crate::hierarchy::through_split(&self.catalog, &writes)?
                };
                self.executed_with(through.as_deref().unwrap_or(&writes), &[])?
            }
        };
        done.statement = "MERGE";
        if !merged.returning {
            done.answer = None;
        }
        Ok(done)
    }
}
