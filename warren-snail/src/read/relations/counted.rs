//! A question that asks only how many pairs a join on no key makes: each side's rows counted alone,
//! by the conjuncts of its own, and the counts multiplied, no pair made.

use crate::catalog::ident;
use sqlparser::ast::{
    BinaryOperator, Expr, FunctionArg, FunctionArgExpr, FunctionArguments, JoinConstraint,
    JoinOperator, Query, SelectItem, SetExpr, Statement, TableFactor,
};
use std::ops::ControlFlow;

/// A side of the join: the relation as written, its name, and the conjuncts of its own.
struct Side {
    written: String,
    name: String,
    own: Vec<String>,
}

/// Whether an item is `count(*)`, plain.
fn counts_rows(e: &Expr) -> bool {
    let Expr::Function(f) = e else {
        return false;
    };
    let FunctionArguments::List(l) = &f.args else {
        return false;
    };
    crate::read::pipeline::function_name(f) == "count"
        && f.name.0.len() == 1
        && l.duplicate_treatment.is_none()
        && l.clauses.is_empty()
        && matches!(l.args.as_slice(), [FunctionArg::Unnamed(FunctionArgExpr::Wildcard)])
        && f.filter.is_none()
        && f.over.is_none()
        && f.within_group.is_empty()
}

/// The names of the relations a conjunct reads its columns by; none where it reads a column by no
/// relation's name, by more than one, or reads anything but columns and values through operators.
fn named_by(e: &Expr) -> Option<Vec<String>> {
    let mut names = Vec::new();
    let mut plain = true;
    let _ = sqlparser::ast::visit_expressions(e, |x| {
        match x {
            Expr::CompoundIdentifier(p) if p.len() == 2 => names.push(ident(&p[0])),
            Expr::Identifier(_)
            | Expr::CompoundIdentifier(_)
            | Expr::Function(_)
            | Expr::Subquery(_)
            | Expr::Exists { .. }
            | Expr::InSubquery { .. }
            | Expr::Wildcard(_)
            | Expr::QualifiedWildcard(..) => plain = false,
            Expr::Value(v) if matches!(v.value, sqlparser::ast::Value::Placeholder(_)) => {
                plain = false
            }
            _ => {}
        }
        ControlFlow::<()>::Continue(())
    });
    names.dedup();
    plain.then_some(names)
}

/// Its conjuncts.
fn conjuncts(e: &Expr, out: &mut Vec<Expr>) {
    match e {
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And,
            right,
        } => {
            conjuncts(left, out);
            conjuncts(right, out);
        }
        Expr::Nested(x) => conjuncts(x, out),
        _ => out.push(e.clone()),
    }
}

/// A plain table in FROM: its text as written and the name its columns go by.
fn side(f: &TableFactor) -> Option<Side> {
    let TableFactor::Table {
        name,
        alias,
        args: None,
        with_hints,
        version: None,
        partitions,
        sample: None,
        ..
    } = f
    else {
        return None;
    };
    if !with_hints.is_empty() || !partitions.is_empty() {
        return None;
    }
    let by = match alias {
        Some(a) if a.columns.is_empty() => ident(&a.name),
        Some(_) => return None,
        None => ident(name.0.last()?.as_ident()?),
    };
    Some(Side {
        written: f.to_string(),
        name: by,
        own: Vec::new(),
    })
}

/// `q` asked as the product of its sides' counts, where it asks only `count(*)` of tables met on
/// no key: each conjunct of its ONs and its WHERE reads the columns of one side alone, by that
/// side's name, or none; an outer join of two sides only its NULL side's in its ON, and no WHERE.
/// Each side's count of its rows its own conjuncts keep, the outer join's NULL side's at least one;
/// a conjunct reading no column the first side's, or the NULL side's. None where it is not asked so.
pub(super) fn pairs_counted(q: &Query) -> Option<Query> {
    if q.with.is_some()
        || q.order_by.is_some()
        || q.limit_clause.is_some()
        || q.fetch.is_some()
        || !q.locks.is_empty()
        || q.for_clause.is_some()
    {
        return None;
    }
    let SetExpr::Select(s) = q.body.as_ref() else {
        return None;
    };
    if s.distinct.is_some()
        || s.top.is_some()
        || s.into.is_some()
        || s.having.is_some()
        || s.qualify.is_some()
        || s.prewhere.is_some()
        || s.exclude.is_some()
        || s.select_modifiers.is_some()
        || s.value_table_mode.is_some()
        || !s.optimizer_hints.is_empty()
        || !s.connect_by.is_empty()
        || !s.cluster_by.is_empty()
        || !s.distribute_by.is_empty()
        || !s.sort_by.is_empty()
        || !s.named_window.is_empty()
        || !s.lateral_views.is_empty()
        || !matches!(&s.group_by, sqlparser::ast::GroupByExpr::Expressions(g, m) if g.is_empty() && m.is_empty())
    {
        return None;
    }
    let mut names = Vec::new();
    for item in &s.projection {
        match item {
            SelectItem::UnnamedExpr(e) if counts_rows(e) => names.push("count".to_string()),
            SelectItem::ExprWithAlias { expr, alias } if counts_rows(expr) => {
                names.push(ident(alias))
            }
            _ => return None,
        }
    }
    let mut sides: Vec<Side> = Vec::new();
    let mut ons: Vec<Expr> = Vec::new();
    // The side an outer join may leave NULL, where its two sides are met so.
    let mut nulled: Option<usize> = None;
    for twj in &s.from {
        sides.push(side(&twj.relation)?);
        for j in &twj.joins {
            sides.push(side(&j.relation)?);
            let (constraint, outer) = match &j.join_operator {
                JoinOperator::Join(c) | JoinOperator::Inner(c) | JoinOperator::CrossJoin(c) => {
                    (c, None)
                }
                JoinOperator::Left(c) | JoinOperator::LeftOuter(c) => (c, Some(sides.len() - 1)),
                JoinOperator::Right(c) | JoinOperator::RightOuter(c) => (c, Some(sides.len() - 2)),
                _ => return None,
            };
            if let Some(n) = outer {
                if s.from.len() != 1 || twj.joins.len() != 1 || s.selection.is_some() {
                    return None;
                }
                nulled = Some(n);
            }
            match constraint {
                JoinConstraint::On(e) => conjuncts(e, &mut ons),
                JoinConstraint::None => {}
                _ => return None,
            }
        }
    }
    if sides.len() < 2 {
        return None;
    }
    let mut names_seen: Vec<&str> = sides.iter().map(|s| s.name.as_str()).collect();
    names_seen.sort_unstable();
    names_seen.dedup();
    if names_seen.len() != sides.len() {
        return None;
    }
    let mut wheres = Vec::new();
    if let Some(w) = &s.selection {
        conjuncts(w, &mut wheres);
    }
    for (c, on) in ons
        .iter()
        .map(|c| (c, true))
        .chain(wheres.iter().map(|c| (c, false)))
    {
        let read = named_by(c)?;
        let at = match read.as_slice() {
            [] => nulled.unwrap_or(0),
            [n] => sides.iter().position(|s| &s.name == n)?,
            _ => return None,
        };
        // An outer join's ON keeps its NULL side alone.
        if on && nulled.is_some_and(|n| n != at) {
            return None;
        }
        sides[at].own.push(c.to_string());
    }
    let counted: Vec<String> = sides
        .iter()
        .enumerate()
        .map(|(i, side)| {
            let kept = match side.own.is_empty() {
                true => String::new(),
                false => format!(" WHERE {}", side.own.join(" AND ")),
            };
            let count = format!("(SELECT count(*) FROM {}{kept})", side.written);
            match nulled == Some(i) {
                true => format!("greatest(1, {count})"),
                false => count,
            }
        })
        .collect();
    let product = counted.join(" * ");
    let items: Vec<String> = names
        .iter()
        .map(|n| format!("{product} AS {}", super::quote(n)))
        .collect();
    let text = format!("SELECT {}", items.join(", "));
    match crate::read::image::parse_sql(&text).ok()?.pop()? {
        Statement::Query(q) => Some(*q),
        _ => None,
    }
}
