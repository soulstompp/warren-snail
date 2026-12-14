//! A derived table in a FROM: the conditions of the query around it that read only its columns
//! written into each of its SELECTs, and, where it is read alone, a column nothing around it reads
//! made NULL in each, as PostgreSQL pushes quals into a subquery and empties the outputs it does not
//! need. It is a SELECT of the file's tables or a UNION ALL of SELECTs of one table each. A SELECT
//! alone may hold other items beside its tables' columns, each read by a condition as its
//! expression but a volatile call, a window or a set, and may group, be DISTINCT or hold windows,
//! a condition then reading only the columns PostgreSQL's planner lets one read there.

use super::conjuncts;
use crate::catalog::{held_type, ident, Catalog, Column, ColumnType, Table};
use sqlparser::ast::{
    BinaryOperator, CastKind, DataType, Distinct, Expr, GroupByExpr, Ident, JoinConstraint, JoinOperator,
    NamedWindowExpr, Query, Select, SelectItem, SetExpr, SetOperator, SetQuantifier, TableAlias,
    TableFactor, UnaryOperator, Value, WindowFrameBound, WindowFrameUnits, WindowSpec, WindowType,
};
use std::ops::ControlFlow;

/// A SELECT of the derived table: its columns as it writes them, one to a column of a table or a
/// cast of one, or, in a SELECT alone, any other item, which has no type here.
struct Leaf<'q> {
    columns: Vec<&'q Expr>,
    types: Vec<Option<Typed<'q>>>,
    /// Whether a condition may read each column inside the SELECT.
    open: Vec<bool>,
    /// Whether a condition reading each column goes into the HAVING.
    having: Vec<bool>,
    /// Whether each column is read only by a condition comparing it directly (`direct`).
    compared: Vec<bool>,
    /// Whether a condition reading such a column otherwise goes into the HAVING.
    held: bool,
    /// Whether a column nothing around reads may be made NULL in it.
    emptied: bool,
    /// Whether a condition calling a volatile function may go in: it neither returns each row once,
    /// makes a window nor makes a set among its items.
    steady: bool,
}

/// The type a SELECT's column comes out in: its table column's, or the type it is cast to.
#[derive(PartialEq)]
struct Typed<'q> {
    ty: ColumnType,
    collation: Option<&'q str>,
    domain: Option<&'q str>,
    dims: i16,
}

/// A derived table conditions were written into: its columns' names, which of them are a table's,
/// and whether those nothing around reads may be made NULL.
struct Shape {
    names: Vec<String>,
    typed: Vec<bool>,
    emptied: bool,
}

/// Writes the conditions of `query` on a derived table in its FROM into each of its SELECTs, and,
/// where it is read alone, empties each column of it nothing in `query` reads; `visible` names the
/// steps a table's name may find before the catalog.
pub(super) fn into_derived(catalog: &Catalog, visible: &[String], query: &mut Query) {
    if !query.locks.is_empty() {
        return;
    }
    let SetExpr::Select(s) = query.body.as_mut() else {
        return;
    };
    if !matches!(s.from.as_slice(), [from] if from.joins.is_empty()) {
        return joined(catalog, visible, s);
    }
    let TableFactor::Derived {
        lateral: false,
        subquery,
        alias,
        sample: None,
    } = &mut s.from[0].relation
    else {
        return;
    };
    let mut all = Vec::new();
    if let Some(w) = &s.selection {
        conjuncts(w, &mut all);
    }
    let all = all.into_iter().cloned().collect();
    let (kept, Some(shape)) = written_into(catalog, visible, subquery, alias.as_ref(), true, all) else {
        return;
    };
    let Shape { names, typed, emptied } = shape;
    let bound = alias.as_ref().map(|a| ident(&a.name));
    s.selection = kept.into_iter().reduce(and);
    // The columns the query around reads, by name; none emptied where it reads a whole row of it.
    let mut read = vec![false; names.len()];
    let mut whole = s
        .projection
        .iter()
        .any(|i| matches!(i, SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(..)));
    let mut note = |e: &Expr| {
        match e {
            Expr::Identifier(i) if bound.as_deref() == Some(&ident(i)) => whole = true,
            Expr::Identifier(i) => mark(&names, &ident(i), &mut read),
            Expr::CompoundIdentifier(p) => p.iter().for_each(|i| mark(&names, &ident(i), &mut read)),
            _ => {}
        }
        ControlFlow::<()>::Continue(())
    };
    let _ = sqlparser::ast::visit_expressions(&s.projection, &mut note);
    let _ = sqlparser::ast::visit_expressions(&s.selection, &mut note);
    let _ = sqlparser::ast::visit_expressions(&s.group_by, &mut note);
    let _ = sqlparser::ast::visit_expressions(&s.having, &mut note);
    let _ = sqlparser::ast::visit_expressions(&s.qualify, &mut note);
    let _ = sqlparser::ast::visit_expressions(&s.named_window, &mut note);
    let _ = sqlparser::ast::visit_expressions(&s.distinct, &mut note);
    let _ = sqlparser::ast::visit_expressions(&query.order_by, &mut note);
    let _ = sqlparser::ast::visit_expressions(&query.limit_clause, &mut note);
    let _ = sqlparser::ast::visit_expressions(&query.fetch, &mut note);
    drop(note);
    // A star of it, `x.*`, in what the query around reads reads it whole.
    let mut written: Vec<String> = s.projection.iter().map(|i| i.to_string()).collect();
    written.extend(s.selection.iter().chain(&s.having).chain(&s.qualify).map(|e| e.to_string()));
    written.extend(query.order_by.iter().map(|o| o.to_string()));
    // An ORDER BY inside may sort on a column nothing around reads; a grouping or a DISTINCT may
    // name one by its place.
    if whole || written.iter().any(|w| w.contains(".*")) || subquery.order_by.is_some() || !emptied {
        return;
    }
    let SetExpr::Select(s) = query.body.as_mut() else {
        return;
    };
    let TableFactor::Derived { subquery, .. } = &mut s.from[0].relation else {
        return;
    };
    let mut first = true;
    each_leaf(subquery.body.as_mut(), &mut |leaf| {
        for (i, item) in leaf.projection.iter_mut().enumerate() {
            // An item other than a table's column is left to the outputs, which keep a volatile one.
            if read[i] || !typed[i] {
                continue;
            }
            let null = Expr::Value(Value::Null.into());
            *item = match (first, &*item) {
                (true, SelectItem::ExprWithAlias { alias, .. }) => SelectItem::ExprWithAlias {
                    expr: null,
                    alias: alias.clone(),
                },
                (true, _) => SelectItem::ExprWithAlias {
                    expr: null,
                    alias: Ident::with_quote('"', names[i].clone()),
                },
                (false, _) => SelectItem::UnnamedExpr(null),
            };
        }
        first = false;
    });
}

/// Writes into the WHERE of `query`, after its own conditions, each conjunct of its HAVING that
/// folds nothing, calls nothing that may be volatile, holds no subquery and reads a GROUP BY's
/// column of a nondeterministic collation only as `direct` reads it, where it groups by one set and
/// its FROM holds a derived table, so that the conjunct goes into the derived table as the WHERE's
/// do, as 18.6 moves it; `visible` names the steps a table's name may find before the catalog.
pub(super) fn having_into_where(catalog: &Catalog, visible: &[String], query: &mut Query) {
    let SetExpr::Select(s) = query.body.as_mut() else {
        return;
    };
    let GroupByExpr::Expressions(by, modifiers) = &s.group_by else {
        return;
    };
    let one_set = !by.is_empty()
        && modifiers.is_empty()
        && !by
            .iter()
            .any(|e| matches!(e, Expr::Rollup(_) | Expr::Cube(_) | Expr::GroupingSets(_)));
    let derived = s.from.iter().any(|f| {
        std::iter::once(&f.relation)
            .chain(f.joins.iter().map(|j| &j.relation))
            .any(|r| matches!(r, TableFactor::Derived { .. }))
    });
    if !one_set || !derived {
        return;
    }
    // Each GROUP BY column's collation: whether it may call two values equal that differ, and its
    // name; one not known taken as such where the file makes a nondeterministic collation.
    let apart_any = catalog.collations.iter().any(|c| !c.deterministic);
    let grouping: Vec<Option<(Option<String>, String)>> =
        by.iter().map(super::super::pipeline::column_of).collect();
    let (mut compared, mut collations) = (Vec::new(), Vec::new());
    for g in &grouping {
        let known = g.as_ref().and_then(|(q, n)| collation_in(catalog, visible, s, q.as_deref(), n));
        compared.push(match &known {
            None => apart_any,
            Some(c) => c.as_deref().is_some_and(|c| nondeterministic(catalog, c)),
        });
        collations.push(known.flatten().map(|c| crate::oids::full(&c)));
    }
    let at = |e: &Expr| -> Option<usize> {
        let (q, n) = super::super::pipeline::column_of(e)?;
        grouping.iter().position(|g| {
            g.as_ref()
                .is_some_and(|(gq, gn)| *gn == n && (gq.is_none() || q.is_none() || *gq == q))
        })
    };
    let Some(h) = s.having.take() else {
        return;
    };
    // A column it reads that is no GROUP BY column, under a collation known to call two values
    // equal only where they are.
    let others_plain = |c: &Expr| {
        let mut plain = true;
        let _ = sqlparser::ast::visit_expressions(c, |x| {
            if let (None, Some((q, n))) = (at(x), super::super::pipeline::column_of(x)) {
                plain &= collation_in(catalog, visible, s, q.as_deref(), &n)
                    .is_some_and(|k| k.is_none_or(|k| !nondeterministic(catalog, &k)));
            }
            ControlFlow::<()>::Continue(())
        });
        plain
    };
    let mut all = Vec::new();
    conjuncts(&h, &mut all);
    let (moved, kept): (Vec<Expr>, Vec<Expr>) = all.into_iter().cloned().partition(|c| {
        let mut held = Vec::new();
        super::super::pipeline::subqueries_in(c, &mut held);
        held.is_empty()
            && !super::super::pipeline::folds_or_makes_sets(c)
            && !super::super::outputs::calls_volatile(c, catalog.release)
            && !conflicts(c, &at, &compared, &collations, &catalog.collations)
            && (!apart_any || others_plain(c))
    });
    if moved.is_empty() {
        s.having = Some(h);
        return;
    }
    s.selection = s
        .selection
        .take()
        .map(nested)
        .into_iter()
        .chain(moved.into_iter().map(nested))
        .reduce(and);
    s.having = kept.into_iter().map(nested).reduce(and);
}

/// Whether a collation of the file's, by its name, calls two values equal that differ.
fn nondeterministic(catalog: &Catalog, name: &str) -> bool {
    catalog
        .collations
        .iter()
        .any(|k| crate::oids::full(&k.name) == crate::oids::full(name) && !k.deterministic)
}

/// The collation of the column a SELECT's FROM reads by a qualifier and a name: its name, none
/// where it carries none; not known where no one table or derived table there holds it plainly.
fn collation_in(
    catalog: &Catalog,
    visible: &[String],
    s: &Select,
    q: Option<&str>,
    name: &str,
) -> Option<Option<String>> {
    let mut found = Vec::new();
    for r in s
        .from
        .iter()
        .flat_map(|f| std::iter::once(&f.relation).chain(f.joins.iter().map(|j| &j.relation)))
    {
        match r {
            TableFactor::Derived { subquery, alias, .. } => {
                let Some(alias) = alias else {
                    match q {
                        Some(_) => continue,
                        None => return None,
                    }
                };
                if q.is_some_and(|q| q != ident(&alias.name)) {
                    continue;
                }
                let leaves = leaves_of(catalog, visible, subquery)?;
                let names = names_of(&leaves, subquery, Some(&alias.columns))?;
                let Some(i) = names.iter().position(|n| n == name) else {
                    continue;
                };
                // A column of a table, or one its SELECT collates by name.
                let of = |l: &Leaf| match (&l.types[i], l.columns[i]) {
                    (Some(t), _) => Some(t.collation.map(str::to_string)),
                    (None, Expr::Collate { collation, .. }) => {
                        let n = crate::catalog::object_name(collation);
                        Some(Some(crate::catalog::declared_collation_key(&n, &catalog.collations).unwrap_or(n)))
                    }
                    _ => None,
                };
                let all: Vec<Option<String>> = leaves.iter().map(of).collect::<Option<_>>()?;
                if all.windows(2).any(|w| w[0] != w[1]) {
                    return None;
                }
                found.push(all.into_iter().next()?);
            }
            r => {
                let (bound, table) = table_of(catalog, visible, r)?;
                if q.is_some_and(|q| q != bound) {
                    continue;
                }
                if let Some(c) = table.columns.iter().find(|c| c.name == name) {
                    found.push(c.collation.clone());
                }
            }
        }
    }
    match <[Option<String>; 1]>::try_from(found) {
        Ok([c]) => Some(c),
        Err(_) => None,
    }
}

/// Whether `c` reads a column of `compared` other than as `direct` reads it: inside a call, or
/// beside a column `at` finds none of.
pub(in crate::read) fn conflicts(
    c: &Expr,
    at: &dyn Fn(&Expr) -> Option<usize>,
    compared: &[bool],
    collations: &[Option<String>],
    declared: &[crate::catalog::Collation],
) -> bool {
    let mut reads = false;
    let _ = sqlparser::ast::visit_expressions(c, |x| {
        reads |= at(x).is_some_and(|i| compared[i]);
        ControlFlow::<()>::Continue(())
    });
    reads && !(pushable(c, at, &mut Vec::new()) && direct(c, at, compared, collations, declared, false))
}

/// The derived tables of a FROM of joins or commas, each taking the conditions read only on its
/// columns, named by its alias: the WHERE's where it is no outer join's nullable side, and the ON's
/// of the inner join or LEFT JOIN that brings it in, or of an inner first join where it is first.
fn joined(catalog: &Catalog, visible: &[String], s: &mut Select) {
    use JoinOperator as J;
    let read = |op: &JoinOperator| {
        matches!(
            op,
            J::Join(_) | J::Inner(_) | J::Left(_) | J::LeftOuter(_) | J::Right(_) | J::RightOuter(_)
                | J::FullOuter(_) | J::CrossJoin(_)
        )
    };
    if !s.from.iter().all(|f| f.joins.iter().all(|j| read(&j.join_operator))) {
        return;
    }
    let inner = |op: &JoinOperator| matches!(op, J::Join(_) | J::Inner(_));
    let left = |op: &JoinOperator| matches!(op, J::Left(_) | J::LeftOuter(_));
    // An operator that keeps its right side whole makes all before it nullable.
    let keeps_right = |op: &JoinOperator| matches!(op, J::Right(_) | J::RightOuter(_) | J::FullOuter(_));
    let mut wheres: Vec<Expr> = Vec::new();
    if let Some(w) = &s.selection {
        let mut all = Vec::new();
        conjuncts(w, &mut all);
        wheres = all.into_iter().cloned().collect();
    }
    let before = wheres.len();
    for from in &mut s.from {
        reduced(from, &wheres);
        let ops: Vec<JoinOperator> = from.joins.iter().map(|j| j.join_operator.clone()).collect();
        let nullable = ops.iter().any(keeps_right);
        let on = match from.joins.first_mut() {
            Some(j) if inner(&j.join_operator) => on_of(&mut j.join_operator),
            _ => None,
        };
        into_joined(catalog, visible, &mut from.relation, on, (!nullable).then_some(&mut wheres));
        for (k, j) in from.joins.iter_mut().enumerate() {
            let nullable = matches!(ops[k], J::Left(_) | J::LeftOuter(_) | J::FullOuter(_))
                || ops[k + 1..].iter().any(keeps_right);
            let on = match inner(&ops[k]) || left(&ops[k]) {
                true => on_of(&mut j.join_operator),
                false => None,
            };
            into_joined(catalog, visible, &mut j.relation, on, (!nullable).then_some(&mut wheres));
        }
    }
    if wheres.len() < before {
        s.selection = wheres.into_iter().reduce(and);
    }
}

/// The outer joins of `from` a WHERE conjunct makes inner on a side, as 18.6 reduces them
/// (`reduce_outer_joins`): where a conjunct rejects the NULL a derived table read under its alias
/// would take there, that side keeps no row the join made NULL on it.
fn reduced(from: &mut sqlparser::ast::TableWithJoins, wheres: &[Expr]) {
    use JoinOperator as J;
    let kept = |r: &TableFactor| match r {
        TableFactor::Derived { alias: Some(a), .. } => {
            let name = ident(&a.name);
            let of = |e: &Expr| matches!(e, Expr::CompoundIdentifier(p) if p.len() == 2 && ident(&p[0]) == name);
            wheres.iter().any(|c| rejects(c, &of))
        }
        _ => false,
    };
    let mut sides: Vec<bool> = vec![kept(&from.relation)];
    sides.extend(from.joins.iter().map(|j| kept(&j.relation)));
    if !sides.contains(&true) {
        return;
    }
    for (k, j) in from.joins.iter_mut().enumerate() {
        let (left, right) = (sides[..=k].contains(&true), sides[k + 1]);
        j.join_operator = match std::mem::replace(&mut j.join_operator, J::CrossJoin(JoinConstraint::None)) {
            J::Left(c) | J::LeftOuter(c) if right => J::Inner(c),
            J::Right(c) | J::RightOuter(c) if left => J::Inner(c),
            J::FullOuter(c) if left && right => J::Inner(c),
            J::FullOuter(c) if left => J::LeftOuter(c),
            J::FullOuter(c) if right => J::RightOuter(c),
            op => op,
        };
    }
}

/// Whether a WHERE conjunct is never true where every column `of` names is NULL.
fn rejects(e: &Expr, of: &dyn Fn(&Expr) -> bool) -> bool {
    match e {
        Expr::BinaryOp { left, op: BinaryOperator::And, right } => rejects(left, of) || rejects(right, of),
        Expr::BinaryOp { left, op: BinaryOperator::Or, right } => rejects(left, of) && rejects(right, of),
        Expr::Nested(x) => rejects(x, of),
        Expr::IsNotNull(x) | Expr::IsTrue(x) | Expr::IsFalse(x) | Expr::IsNotUnknown(x) => strict(x, of),
        e => strict(e, of),
    }
}

/// Whether an expression is NULL where every column `of` names is NULL: those columns, through
/// strict operators, casts, IN, BETWEEN and LIKE.
fn strict(e: &Expr, of: &dyn Fn(&Expr) -> bool) -> bool {
    use BinaryOperator as B;
    match e {
        e if of(e) => true,
        Expr::Nested(x) | Expr::Cast { expr: x, .. } | Expr::UnaryOp { expr: x, .. } => strict(x, of),
        Expr::BinaryOp { left, op, right }
            if matches!(
                op,
                B::Eq | B::NotEq | B::Lt | B::LtEq | B::Gt | B::GtEq | B::Plus | B::Minus | B::Multiply
                    | B::Divide | B::Modulo
            ) =>
        {
            strict(left, of) || strict(right, of)
        }
        Expr::InList { expr, .. } | Expr::Between { expr, .. } => strict(expr, of),
        Expr::Like { expr, pattern, .. } | Expr::ILike { expr, pattern, .. } => {
            strict(expr, of) || strict(pattern, of)
        }
        _ => false,
    }
}

fn on_of(op: &mut JoinOperator) -> Option<&mut Expr> {
    match op {
        JoinOperator::Join(JoinConstraint::On(e))
        | JoinOperator::Inner(JoinConstraint::On(e))
        | JoinOperator::Left(JoinConstraint::On(e))
        | JoinOperator::LeftOuter(JoinConstraint::On(e)) => Some(e),
        _ => None,
    }
}

/// A relation of a join, where it is a derived table with an alias, taking the conditions of `on`
/// and of `wheres` that read only its columns.
fn into_joined(
    catalog: &Catalog,
    visible: &[String],
    relation: &mut TableFactor,
    on: Option<&mut Expr>,
    wheres: Option<&mut Vec<Expr>>,
) {
    let TableFactor::Derived {
        lateral: false,
        subquery,
        alias: alias @ Some(_),
        sample: None,
    } = relation
    else {
        return;
    };
    if let Some(on) = on {
        let mut all = Vec::new();
        conjuncts(on, &mut all);
        let all: Vec<Expr> = all.into_iter().cloned().collect();
        let n = all.len();
        let (kept, _) = written_into(catalog, visible, subquery, alias.as_ref(), false, all);
        if kept.len() < n {
            *on = kept.into_iter().reduce(and).unwrap_or(Expr::Value(Value::Boolean(true).into()));
        }
    }
    if let Some(wheres) = wheres {
        let all = std::mem::take(wheres);
        *wheres = written_into(catalog, visible, subquery, alias.as_ref(), false, all).0;
    }
}

/// Writes each of `conditions` that reads only the columns of `subquery`, read under `alias`, and
/// that may go in into each of its SELECTs, after their own conditions; the rest given back, with the
/// derived table's shape where it is one conditions are written into. `bare`: its columns may be
/// named alone.
fn written_into(
    catalog: &Catalog,
    visible: &[String],
    subquery: &mut Query,
    alias: Option<&TableAlias>,
    bare: bool,
    conditions: Vec<Expr>,
) -> (Vec<Expr>, Option<Shape>) {
    let Some(leaves) = leaves_of(catalog, visible, subquery) else {
        return (conditions, None);
    };
    let Some(names) = names_of(&leaves, subquery, alias.map(|a| &a.columns)) else {
        return (conditions, None);
    };
    let bound = alias.map(|a| ident(&a.name));
    // A column whose type differs among the SELECTs is read in the type they meet in, never pushed;
    // nor is one a SELECT keeps from conditions.
    let alike: Vec<bool> = (0..names.len())
        .map(|i| {
            leaves.iter().all(|l| l.open[i])
                && leaves.windows(2).all(|w| w[0].types[i] == w[1].types[i])
        })
        .collect();
    let shape = Shape {
        typed: (0..names.len()).map(|i| leaves[0].types[i].is_some()).collect(),
        emptied: leaves.iter().all(|l| l.emptied),
        names,
    };
    let having: Vec<bool> = leaves[0].having.clone();
    let compared: Vec<bool> = (0..shape.names.len()).map(|i| leaves.iter().any(|l| l.compared[i])).collect();
    let collations: Vec<Option<String>> = leaves[0]
        .types
        .iter()
        .map(|t| t.as_ref().and_then(|t| t.collation).map(crate::oids::full))
        .collect();
    let held = leaves.iter().all(|l| l.held);
    let steady = leaves.iter().all(|l| l.steady);
    let leaf_columns: Vec<Vec<Expr>> = leaves
        .iter()
        .map(|l| {
            l.columns
                .iter()
                .zip(&l.types)
                .map(|(&e, t)| match t {
                    Some(_) => e.clone(),
                    None => written_as(e),
                })
                .collect()
        })
        .collect();
    drop(leaves);
    let at = |e: &Expr| -> Option<usize> {
        let name = match e {
            Expr::Identifier(i) if bare => ident(i),
            Expr::CompoundIdentifier(p) if p.len() == 2 && bound.as_deref() == Some(&ident(&p[0])) => {
                ident(&p[1])
            }
            _ => return None,
        };
        shape.names.iter().position(|n| *n == name)
    };
    // The conditions to push: each reads at least one of its columns, only its columns, and
    // nothing but operators over them and constants; one reading an aggregate goes into the HAVING,
    // as does one reading a compared column other than directly, where the SELECT groups alone.
    let mut pushed: Vec<(Expr, bool)> = Vec::new();
    let mut kept: Vec<Expr> = Vec::new();
    for c in conditions {
        let mut read = Vec::new();
        // Calls among them, where none folds rows or makes a set; a volatile one only into SELECTs that
        // neither return each row once nor make a window or a set, and into the HAVING where they
        // group, as 18.6 pushes them.
        let volatile = super::super::outputs::calls_volatile(&c, catalog.release);
        let goes = pushable_in(&c, &at, &mut read, true)
            && !read.is_empty()
            && read.iter().all(|&i| alike[i])
            && !super::super::pipeline::folds_or_makes_sets(&c)
            && (!volatile || steady);
        let conflicts = goes && read.iter().any(|&i| compared[i]) && !direct(&c, &at, &compared, &collations, &catalog.collations, false);
        match goes && (!conflicts || held) {
            true => pushed.push((c, conflicts || volatile && held || read.iter().any(|&i| having[i]))),
            false => kept.push(c),
        }
    }
    if !pushed.is_empty() {
        let mut arm = 0;
        each_leaf(subquery.body.as_mut(), &mut |leaf| {
            let mut own = leaf.selection.take().map(nested).into_iter().collect::<Vec<_>>();
            let mut held = leaf.having.take().map(nested).into_iter().collect::<Vec<_>>();
            for (c, late) in &pushed {
                let mut c = c.clone();
                let _ = sqlparser::ast::visit_expressions_mut(&mut c, |e| {
                    if let Some(i) = at(e) {
                        *e = leaf_columns[arm][i].clone();
                    }
                    ControlFlow::<()>::Continue(())
                });
                match late {
                    true => held.push(nested(c)),
                    false => own.push(nested(c)),
                }
            }
            leaf.selection = own.into_iter().reduce(and);
            leaf.having = held.into_iter().reduce(and);
            arm += 1;
        });
    }
    // A condition kept above a window item may still end the window's run.
    if let SetExpr::Select(s) = subquery.body.as_mut() {
        if s.qualify.is_none() {
            let alone = |q: &Query| reads_nothing_around(catalog, visible, q);
            let run = run_of(s, &kept, &at, &alone);
            s.qualify = run;
        }
    }
    (kept, Some(shape))
}


/// Whether `c` reads each column of `compared` only as a direct operand of `=`, `<`, `<=`, `>`,
/// `>=`, an IN list or a BETWEEN against constants, under the column's own collation, the
/// comparisons a nondeterministic collation's equal values give one answer under (18.6's
/// `expression_has_grouping_conflict`): a COLLATE among its operands naming `collations`' own.
/// `negated` where a `NOT` stands over it, which 18.6 reads into what it negates: `NOT (s = 'a')`
/// as `s <> 'a'`, `NOT (s IN (…))` as `s <> ALL (…)`.
fn direct(
    c: &Expr,
    at: &dyn Fn(&Expr) -> Option<usize>,
    compared: &[bool],
    collations: &[Option<String>],
    declared: &[crate::catalog::Collation],
    negated: bool,
) -> bool {
    use BinaryOperator as B;
    let compared_of = |e: &Expr| at(uncollated(e)).filter(|&i| compared[i]);
    let compared_at = |e: &Expr| compared_of(e).is_some();
    // The collation a comparison of the column at `i` is made under is its own: any COLLATE among
    // its operands names it.
    let own = |i: Option<usize>, operands: &[&Expr]| {
        let named = i.and_then(|i| collations[i].as_deref());
        operands.iter().all(|e| {
            let mut ok = true;
            let _ = sqlparser::ast::visit_expressions(*e, |x| {
                if let Expr::Collate { collation, .. } = x {
                    // The name found along the search path, as 18.6 finds it.
                    let n = crate::catalog::declared_collation_key(
                        &crate::catalog::object_name(collation),
                        declared,
                    );
                    ok &= named.is_some() && n.map(|n| crate::oids::full(&n)).as_deref() == named;
                }
                ControlFlow::<()>::Continue(())
            });
            ok
        })
    };
    let constant = |e: &Expr| {
        let mut read = Vec::new();
        pushable(e, at, &mut read) && read.is_empty()
    };
    let reads = |e: &Expr| {
        let mut reads = false;
        let _ = sqlparser::ast::visit_expressions(e, |x| {
            reads |= compared_at(x);
            ControlFlow::<()>::Continue(())
        });
        reads
    };
    match c {
        Expr::Nested(e) => direct(e, at, compared, collations, declared, negated),
        Expr::UnaryOp { op: UnaryOperator::Not, expr } => direct(expr, at, compared, collations, declared, !negated),
        Expr::BinaryOp { left, op: B::And | B::Or, right } => {
            direct(left, at, compared, collations, declared, negated)
                && direct(right, at, compared, collations, declared, negated)
        }
        Expr::BinaryOp { op: B::Eq, .. } if negated => !reads(c),
        Expr::BinaryOp { left, op: B::Eq | B::Lt | B::LtEq | B::Gt | B::GtEq, right } => {
            match (compared_at(left), compared_at(right)) {
                (true, false) => constant(right) && own(compared_of(left), &[left, right]),
                (false, true) => constant(left) && own(compared_of(right), &[left, right]),
                _ => !reads(c),
            }
        }
        Expr::InList { expr, list, negated: not } if compared_at(expr) && *not == negated => {
            list.iter().all(|e| constant(e))
                && own(compared_of(expr), &std::iter::once(&**expr).chain(list).collect::<Vec<_>>())
        }
        Expr::Between { expr, low, high, .. } if compared_at(expr) => {
            constant(low) && constant(high) && own(compared_of(expr), &[expr, low, high])
        }
        e => !reads(e),
    }
}

/// The run condition of a derived table's window, as 18.6 finds one (`find_window_run_conditions`):
/// a condition kept above it comparing, by `<`, `<=`, `>`, `>=` or `=`, a constant with an item
/// that is a window call that only rises or only falls along its window, written with the item
/// by its name on the left; `=` as the bound it holds the call to. A scalar subquery `alone` holds
/// is a constant.
fn run_of(
    s: &Select,
    kept: &[Expr],
    at: &dyn Fn(&Expr) -> Option<usize>,
    alone: &dyn Fn(&Query) -> bool,
) -> Option<Expr> {
    use BinaryOperator as B;
    let constant = |e: &Expr| {
        let mut read = Vec::new();
        pushable(e, at, &mut read) && read.is_empty() || matches!(e, Expr::Subquery(q) if alone(q))
    };
    for c in kept {
        let Expr::BinaryOp { left, op, right } = c else {
            continue;
        };
        let (i, other, op) = match (at(left), at(right)) {
            (Some(i), None) => (i, right, op.clone()),
            (None, Some(i)) => (i, left, match op {
                B::Lt => B::Gt,
                B::LtEq => B::GtEq,
                B::Gt => B::Lt,
                B::GtEq => B::LtEq,
                op => op.clone(),
            }),
            _ => continue,
        };
        let (name, call) = match s.projection.get(i)? {
            SelectItem::ExprWithAlias { expr, alias } => (ident(alias), expr),
            SelectItem::UnnamedExpr(e @ Expr::Function(f)) => (f.name.0.last()?.as_ident().map(ident)?, e),
            _ => continue,
        };
        let Expr::Function(f) = call else {
            continue;
        };
        if !constant(other) {
            continue;
        }
        let spec = match f.over.as_ref() {
            Some(WindowType::WindowSpec(spec)) => spec,
            Some(WindowType::NamedWindow(n)) => match named(s, n, 0) {
                Some(spec) => spec,
                None => continue,
            },
            None => continue,
        };
        let (rises, falls) = match ident(f.name.0.last()?.as_ident()?).as_str() {
            "row_number" | "rank" | "dense_rank" | "percent_rank" | "cume_dist" | "ntile" => (true, false),
            "count" if spec.window_name.is_none() => match &spec.window_frame {
                None if spec.order_by.is_empty() => (true, true),
                None => (true, false),
                Some(w) if spec.order_by.is_empty() && w.units != WindowFrameUnits::Rows => (true, true),
                Some(w) => (
                    matches!(w.start_bound, WindowFrameBound::Preceding(None)),
                    matches!(w.end_bound, Some(WindowFrameBound::Following(None))),
                ),
            },
            _ => continue,
        };
        let op = match op {
            B::Lt | B::LtEq if rises => op,
            B::Gt | B::GtEq if falls => op,
            B::Eq if rises && falls => op,
            B::Eq if rises => B::LtEq,
            B::Eq if falls => B::GtEq,
            _ => continue,
        };
        return Some(Expr::BinaryOp {
            left: Box::new(Expr::Identifier(Ident::new(name))),
            op,
            right: Box::new(other.as_ref().clone()),
        });
    }
    None
}

/// Whether a subquery reads nothing around it: a SELECT of the file's tables alone, each column it
/// names one of theirs, holding no query of its own and calling nothing that may be volatile.
fn reads_nothing_around(catalog: &Catalog, visible: &[String], q: &Query) -> bool {
    let SetExpr::Select(s) = q.body.as_ref() else {
        return false;
    };
    if q.with.is_some() {
        return false;
    }
    let mut tables = Vec::new();
    for t in &s.from {
        if !t.joins.is_empty() {
            return false;
        }
        match table_of(catalog, visible, &t.relation) {
            Some(table) => tables.push(table),
            None => return false,
        }
    }
    let mut alone = true;
    let _ = sqlparser::ast::visit_expressions(q, |e| {
        alone &= match e {
            Expr::Identifier(_) | Expr::CompoundIdentifier(_) => column_of(e, &tables, &[]).is_some(),
            Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } => false,
            e => !super::super::outputs::calls_volatile(e, catalog.release),
        };
        ControlFlow::<()>::Continue(())
    });
    alone
}

/// A computed item as a condition written in its place reads it: a literal of no type of its own as
/// the text the derived table gives it out as, any other in parentheses.
fn written_as(e: &Expr) -> Expr {
    match e {
        Expr::Value(v)
            if matches!(
                v.value,
                Value::SingleQuotedString(_)
                    | Value::EscapedStringLiteral(_)
                    | Value::DollarQuotedString(_)
                    | Value::Null
            ) =>
        {
            Expr::Cast {
                kind: CastKind::DoubleColon,
                expr: Box::new(e.clone()),
                data_type: DataType::Text,
                format: None,
            }
        }
        e => nested(e.clone()),
    }
}

fn mark(names: &[String], n: &str, read: &mut [bool]) {
    for (i, m) in names.iter().enumerate() {
        if m == n {
            read[i] = true;
        }
    }
}

fn nested(e: Expr) -> Expr {
    match e {
        e @ (Expr::Nested(_) | Expr::Identifier(_) | Expr::CompoundIdentifier(_)) => e,
        e => Expr::Nested(Box::new(e)),
    }
}

fn and(a: Expr, b: Expr) -> Expr {
    Expr::BinaryOp {
        left: Box::new(a),
        op: BinaryOperator::And,
        right: Box::new(b),
    }
}

/// Whether `e` is operators over the derived table's columns and constants alone, each column it
/// reads put in `read`.
/// An expression with the COLLATEs and parentheses around it taken off.
fn uncollated(e: &Expr) -> &Expr {
    match e {
        Expr::Nested(x) | Expr::Collate { expr: x, .. } => uncollated(x),
        e => e,
    }
}

fn pushable(e: &Expr, at: &dyn Fn(&Expr) -> Option<usize>, read: &mut Vec<usize>) -> bool {
    pushable_in(e, at, read, false)
}

/// As `pushable`, and where `calls`, calls of functions given their arguments by place, and
/// `= ANY`, `<> ALL` and arrays, over them.
fn pushable_in(e: &Expr, at: &dyn Fn(&Expr) -> Option<usize>, read: &mut Vec<usize>, calls: bool) -> bool {
    use sqlparser::ast::{FunctionArg, FunctionArgExpr, FunctionArguments};
    let mut go = |x: &Expr| pushable_in(x, at, read, calls);
    match e {
        Expr::Function(f) if calls => {
            let plain = f.over.is_none()
                && f.filter.is_none()
                && f.null_treatment.is_none()
                && f.within_group.is_empty()
                && matches!(f.parameters, FunctionArguments::None);
            plain
                && match &f.args {
                    FunctionArguments::None => true,
                    FunctionArguments::List(l) if l.duplicate_treatment.is_none() && l.clauses.is_empty() => {
                        l.args.iter().all(|a| match a {
                            FunctionArg::Unnamed(FunctionArgExpr::Expr(x)) => go(x),
                            _ => false,
                        })
                    }
                    _ => false,
                }
        }
        Expr::AnyOp { left, right, .. } | Expr::AllOp { left, right, .. } if calls => go(left) && go(right),
        Expr::Array(a) if calls => a.elem.iter().all(go),
        Expr::Identifier(_) | Expr::CompoundIdentifier(_) => match at(e) {
            Some(i) => {
                read.push(i);
                true
            }
            None => false,
        },
        Expr::Value(_) | Expr::TypedString { .. } => true,
        Expr::Nested(x)
        | Expr::UnaryOp { expr: x, .. }
        | Expr::Cast { expr: x, .. }
        | Expr::Collate { expr: x, .. }
        | Expr::IsNull(x)
        | Expr::IsNotNull(x)
        | Expr::IsTrue(x)
        | Expr::IsNotTrue(x)
        | Expr::IsFalse(x)
        | Expr::IsNotFalse(x)
        | Expr::IsUnknown(x)
        | Expr::IsNotUnknown(x) => go(x),
        Expr::BinaryOp { left, right, .. }
        | Expr::IsDistinctFrom(left, right)
        | Expr::IsNotDistinctFrom(left, right) => go(left) && go(right),
        Expr::InList { expr, list, .. } => go(expr) && list.iter().all(go),
        Expr::Between { expr, low, high, .. } => go(expr) && go(low) && go(high),
        Expr::Like { expr, pattern, escape_char: None, any: false, .. }
        | Expr::ILike { expr, pattern, escape_char: None, any: false, .. } => go(expr) && go(pattern),
        _ => false,
    }
}

/// The derived table's names: its alias's, else its first SELECT's.
fn names_of(leaves: &[Leaf], q: &Query, renamed: Option<&Vec<sqlparser::ast::TableAliasColumnDef>>) -> Option<Vec<String>> {
    let first = first_leaf(q.body.as_ref())?;
    let mut names: Vec<String> = first
        .projection
        .iter()
        .map(|item| match item {
            SelectItem::ExprWithAlias { alias, .. } => Some(ident(alias)),
            SelectItem::UnnamedExpr(Expr::Identifier(i)) => Some(ident(i)),
            SelectItem::UnnamedExpr(Expr::CompoundIdentifier(p)) => p.last().map(ident),
            // A call takes the name of its function.
            SelectItem::UnnamedExpr(Expr::Function(f)) => f.name.0.last()?.as_ident().map(ident),
            // A cast takes the name of what it casts.
            SelectItem::UnnamedExpr(Expr::Cast { expr, .. }) => match &**expr {
                Expr::Identifier(i) => Some(ident(i)),
                Expr::CompoundIdentifier(p) => p.last().map(ident),
                _ => None,
            },
            _ => None,
        })
        .collect::<Option<_>>()?;
    for (n, c) in names.iter_mut().zip(renamed.into_iter().flatten()) {
        *n = ident(&c.name);
    }
    if leaves.iter().any(|l| l.columns.len() != names.len()) {
        return None;
    }
    // A name written twice reads neither.
    let mut sorted = names.clone();
    sorted.sort();
    sorted.dedup();
    (sorted.len() == names.len()).then_some(names)
}

fn first_leaf(b: &SetExpr) -> Option<&Select> {
    match b {
        SetExpr::Select(s) => Some(s),
        SetExpr::SetOperation { left, .. } => first_leaf(left),
        _ => None,
    }
}

fn each_leaf(b: &mut SetExpr, f: &mut dyn FnMut(&mut Select)) {
    match b {
        SetExpr::Select(s) => f(s),
        SetExpr::SetOperation { left, right, .. } => {
            each_leaf(left, f);
            each_leaf(right, f);
        }
        _ => {}
    }
}

/// The derived table's SELECTs, in order, where it is one or a UNION ALL of them: a SELECT alone of
/// the file's tables, joined or not, its items any; each arm of a UNION ALL of one table, its
/// columns that table's own. None otherwise. A SELECT alone may be ordered.
fn leaves_of<'q>(catalog: &'q Catalog, visible: &[String], q: &'q Query) -> Option<Vec<Leaf<'q>>> {
    let alone = matches!(q.body.as_ref(), SetExpr::Select(_));
    if q.with.is_some()
        || (q.order_by.is_some() && !alone)
        || q.limit_clause.is_some()
        || q.fetch.is_some()
        || !q.locks.is_empty()
    {
        return None;
    }
    let mut out = Vec::new();
    leaves_into(catalog, visible, q.body.as_ref(), alone, &mut out)?;
    Some(out)
}

fn leaves_into<'q>(
    catalog: &'q Catalog,
    visible: &[String],
    b: &'q SetExpr,
    alone: bool,
    out: &mut Vec<Leaf<'q>>,
) -> Option<()> {
    match b {
        SetExpr::SetOperation {
            op: SetOperator::Union,
            set_quantifier: SetQuantifier::All,
            left,
            right,
        } => {
            leaves_into(catalog, visible, left, alone, out)?;
            leaves_into(catalog, visible, right, alone, out)
        }
        SetExpr::Select(s) => {
            out.push(leaf(catalog, visible, s, alone)?);
            Some(())
        }
        _ => None,
    }
}

/// One SELECT of the derived table, `alone` where it is the whole of it.
fn leaf<'q>(catalog: &'q Catalog, visible: &[String], s: &'q Select, alone: bool) -> Option<Leaf<'q>> {
    let GroupByExpr::Expressions(keys, modifiers) = &s.group_by else {
        return None;
    };
    // Grouping sets keep every condition above, as 18.6 does.
    if !modifiers.is_empty()
        || keys.iter().any(|k| matches!(k, Expr::Rollup(_) | Expr::Cube(_) | Expr::GroupingSets(_)))
    {
        return None;
    }
    let grouped = !keys.is_empty();
    let bare = s.top.is_none()
        && s.into.is_none()
        && s.lateral_views.is_empty()
        && s.prewhere.is_none()
        && s.connect_by.is_empty()
        && s.cluster_by.is_empty()
        && s.distribute_by.is_empty()
        && s.sort_by.is_empty()
        && s.qualify.is_none();
    let plain = s.distinct.is_none() && !grouped && s.having.is_none() && s.named_window.is_empty();
    if !bare || !(plain || alone) {
        return None;
    }
    // A fold over the whole table is one row no condition reads through.
    if !grouped && (s.having.is_some() || super::super::pipeline::aggregates(s)) {
        return None;
    }
    // Its tables, by the name each is read under, and the names an inner join's USING merges.
    let mut tables: Vec<(String, &'q Table)> = Vec::new();
    let mut using: Vec<String> = Vec::new();
    for from in &s.from {
        tables.push(table_of(catalog, visible, &from.relation)?);
        for j in &from.joins {
            match &j.join_operator {
                JoinOperator::Join(c) | JoinOperator::Inner(c) => {
                    if let JoinConstraint::Using(names) = c {
                        using.extend(names.iter().filter_map(|n| n.0.last()?.as_ident().map(ident)));
                    }
                }
                JoinOperator::Left(_)
                | JoinOperator::LeftOuter(_)
                | JoinOperator::Right(_)
                | JoinOperator::RightOuter(_)
                | JoinOperator::FullOuter(_)
                | JoinOperator::CrossJoin(_) => {}
                _ => return None,
            }
            tables.push(table_of(catalog, visible, &j.relation)?);
        }
    }
    if !alone && tables.len() != 1 {
        return None;
    }
    let windows = windows_of(s)?;
    let distinct_on = match &s.distinct {
        Some(Distinct::On(on)) => Some(on),
        _ => None,
    };
    // Where the SELECT groups rows, a column under a nondeterministic collation is read by no
    // condition inside it.
    let groups = grouped || s.distinct.is_some() || !windows.is_empty();
    let plainly = |c: &Column| {
        c.collation.as_deref().is_none_or(|n| {
            !catalog
                .collations
                .iter()
                .any(|k| crate::oids::full(&k.name) == crate::oids::full(n) && !k.deterministic)
        })
    };
    let mut columns = Vec::new();
    let mut types = Vec::new();
    let mut open = Vec::new();
    let mut compared = Vec::new();
    let mut having = Vec::new();
    let mut made_sets = false;
    for item in &s.projection {
        let e = match item {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => e,
            _ => return None,
        };
        // A column left unmade, read as the one it leaves unmade.
        let e = match e {
            Expr::Case {
                operand: None,
                conditions,
                else_result: None,
                ..
            } if conditions.len() == 1
                && super::super::pipeline::written_truth(&conditions[0].condition) == Some(false) =>
            {
                &conditions[0].result
            }
            e => e,
        };
        // A column, or a column cast as PostgreSQL casts it.
        let (c, cast) = match e {
            Expr::Cast {
                kind: CastKind::Cast | CastKind::DoubleColon,
                expr,
                data_type,
                format: None,
            } if !matches!(data_type, DataType::Array(_)) => (&**expr, Some(data_type)),
            _ => (e, None),
        };
        let found = column_of(c, &tables, &using);
        let typed = found.and_then(|(_, col)| match cast {
            None => Some(Typed {
                ty: col.ty,
                collation: col.collation.as_deref(),
                domain: col.domain.as_deref(),
                dims: col.dims,
            }),
            Some(_) if col.collation.is_some() || col.dims != 0 => None,
            Some(dt) => Some(Typed {
                ty: held_type(dt).ok()?,
                collation: None,
                domain: None,
                dims: 0,
            }),
        });
        // Any other item stands beside them in a SELECT alone.
        if typed.is_none() && !alone {
            return None;
        }
        // Any other item a condition reads as its expression, where it calls nothing volatile, no
        // window and no set, and folds rows only in a grouping, the condition then in the HAVING.
        let (folds, windowed, sets) = super::super::pipeline::calls_in(e);
        made_sets |= sets;
        let computed = typed.is_none()
            && !windowed
            && !sets
            && (!folds || grouped)
            && !super::super::pipeline::holds_set(e)
            && !super::super::outputs::calls_volatile(e, catalog.release)
            && !matches!(e, Expr::Value(v) if matches!(v.value, Value::Placeholder(_)));
        let mut unplain = false;
        let _ = sqlparser::ast::visit_expressions(e, |x| {
            unplain |= column_of(x, &tables, &using).is_some_and(|(_, col)| !plainly(col));
            ControlFlow::<()>::Continue(())
        });
        let place = |f: Option<(usize, &Column)>| f.map(|(i, col)| (i, col.name.clone()));
        let same = |d: &Expr| {
            d == c || d == e || (found.is_some() && place(column_of(d, &tables, &using)) == place(found))
        };
        // A column of its own under a nondeterministic collation is read by a condition comparing
        // it directly (`direct`).
        let own = groups && unplain && cast.is_none() && found.is_some();
        open.push(
            (typed.is_some() || computed)
                && distinct_on.is_none_or(|on| on.iter().any(|d| same(d)))
                && windows.iter().all(|partition| partition.iter().any(|d| same(d)))
                && (!(groups && unplain) || own),
        );
        compared.push(own);
        having.push(computed && folds);
        types.push(typed);
        columns.push(e);
    }
    Some(Leaf {
        columns,
        types,
        open,
        having,
        compared,
        held: grouped && s.distinct.is_none() && windows.is_empty(),
        emptied: !grouped && s.distinct.is_none(),
        steady: s.distinct.is_none() && windows.is_empty() && !made_sets,
    })
}

/// A relation of a SELECT's FROM where it is a table of the file's, by the name it is read under.
fn table_of<'q>(catalog: &'q Catalog, visible: &[String], r: &TableFactor) -> Option<(String, &'q Table)> {
    let TableFactor::Table {
        name,
        alias,
        args: None,
        sample: None,
        ..
    } = r
    else {
        return None;
    };
    let last = name.0.last()?.as_ident().map(ident)?;
    // A step's name finds the step before the catalog.
    if name.0.len() == 1 && visible.contains(&last) {
        return None;
    }
    let table = &catalog.tables[catalog.table_place(&crate::catalog::object_name(name))?];
    Some((alias.as_ref().map_or(last, |a| ident(&a.name)), table))
}

/// The table, by its place among `tables`, and its column, a column named in a SELECT reads: by its
/// qualifier, or alone by the one table holding it or the first of the tables an inner join's USING
/// merges it on.
fn column_of<'q>(e: &Expr, tables: &[(String, &'q Table)], using: &[String]) -> Option<(usize, &'q Column)> {
    let (q, c) = match e {
        Expr::Identifier(i) => (None, ident(i)),
        Expr::CompoundIdentifier(p) if p.len() == 2 => (Some(ident(&p[0])), ident(&p[1])),
        _ => return None,
    };
    let mut found = tables
        .iter()
        .enumerate()
        .filter(|(_, (n, _))| q.as_ref().is_none_or(|q| q == n))
        .filter_map(|(i, (_, t))| Some((i, t.own_columns().iter().find(|col| col.name == c)?)));
    let first = found.next()?;
    match (found.next(), q) {
        (None, _) => Some(first),
        (Some(_), None) if using.contains(&c) => Some(first),
        _ => None,
    }
}

/// Each window a SELECT that calls a window function defines, as its PARTITION BY: the windows its
/// calls name and those its WINDOW clause names. None where one names a window it does not define.
fn windows_of(s: &Select) -> Option<Vec<Vec<Expr>>> {
    let mut calls: Vec<WindowType> = Vec::new();
    for item in &s.projection {
        let _ = sqlparser::ast::visit_expressions(item, |e| {
            if let Expr::Function(f) = e {
                calls.extend(f.over.clone());
            }
            ControlFlow::<()>::Continue(())
        });
    }
    if calls.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    for over in &calls {
        out.push(match over {
            WindowType::WindowSpec(spec) => partition_of(s, spec, 0)?,
            WindowType::NamedWindow(n) => partition_of(s, named(s, n, 0)?, 0)?,
        });
    }
    for w in &s.named_window {
        out.push(match &w.1 {
            NamedWindowExpr::WindowSpec(spec) => partition_of(s, spec, 0)?,
            NamedWindowExpr::NamedWindow(n) => partition_of(s, named(s, n, 0)?, 0)?,
        });
    }
    Some(out)
}

/// A window's PARTITION BY, its own or the window's it names.
fn partition_of(s: &Select, spec: &WindowSpec, depth: usize) -> Option<Vec<Expr>> {
    match &spec.window_name {
        Some(n) if spec.partition_by.is_empty() => partition_of(s, named(s, n, depth + 1)?, depth + 1),
        _ => Some(spec.partition_by.clone()),
    }
}

fn named<'q>(s: &'q Select, n: &Ident, depth: usize) -> Option<&'q WindowSpec> {
    if depth > s.named_window.len() {
        return None;
    }
    match &s.named_window.iter().find(|w| ident(&w.0) == ident(n))?.1 {
        NamedWindowExpr::WindowSpec(spec) => Some(spec),
        NamedWindowExpr::NamedWindow(m) => named(s, m, depth + 1),
    }
}
