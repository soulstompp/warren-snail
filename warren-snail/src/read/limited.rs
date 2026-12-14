//! A LIMIT over a FROM subquery, read as PostgreSQL 18.6's plan reads it: where the query around
//! the subquery only names its columns, its rows are the subquery's own, so its LIMIT, OFFSET or
//! FETCH, its ORDER BY by the subquery's columns and a WHERE on them are the subquery's, which then
//! makes no row past the last its LIMIT keeps. The query around keeps its select list and its ORDER
//! BY, and reads the rows the subquery returns. A subquery of one SELECT that reads no condition
//! and computes no column, or of a set operation, keeps its rows as they are.

use super::{outputs, pipeline};
use crate::catalog::ident;
use sqlparser::ast::{
    BinaryOperator, Distinct, Expr, GroupByExpr, LimitClause, OrderBy, OrderByExpr, OrderByKind,
    Query, Select, SelectItem, SetExpr, SetOperator, TableFactor, Value, VisitMut, VisitorMut,
};
use std::ops::ControlFlow;

/// Each query level of a statement whose cut its FROM subquery can take, so written.
pub(super) fn pushed(q: &mut Query, catalog: &crate::catalog::Catalog) {
    let _ = VisitMut::visit(
        q,
        &mut Pushing {
            release: catalog.release,
            catalog,
        },
    );
}

struct Pushing<'c> {
    release: u8,
    catalog: &'c crate::catalog::Catalog,
}

impl VisitorMut for Pushing<'_> {
    type Break = ();

    fn pre_visit_query(&mut self, q: &mut Query) -> ControlFlow<()> {
        // A star over pg_settings alone is its columns, each of which is computed.
        if let SetExpr::Select(s) = q.body.as_mut() {
            for t in &mut s.from {
                if let TableFactor::Derived { subquery, .. } = &mut t.relation {
                    if let SetExpr::Select(inner) = subquery.body.as_mut() {
                        outputs::settings_starred(inner);
                    }
                }
            }
        }
        // A drawing condition on one table of several read by that table.
        drawn_to_relations(q, self.catalog);
        if cut_in_cut(q, self.release) {
            // Its cut taken into the cut of the subquery it reads.
        } else if let Some(m) = what_moves(q, self.release) {
            moved(q, m);
        } else if into_arms(q, self.catalog) {
            // Its WHERE moved into the arms of the set operation it reads.
        } else if let Some(mut inlined) = inlined(q, self.release) {
            // Read in its place, whether or not anything of its reader's moves into it.
            if !cut_in_cut(&mut inlined, self.release) {
                if let Some(m) = what_moves(&inlined, self.release) {
                    moved(&mut inlined, m);
                }
            }
            *q = inlined;
        }
        ControlFlow::Continue(())
    }
}

/// What of a query moves into the subquery it reads alone: its cut, where it has one, its ORDER BY
/// by the subquery's columns' places, where it moves with the cut, and its WHERE's condition.
struct Moves {
    cut: bool,
    sorted: Vec<OrderByExpr>,
    condition: Option<Expr>,
    /// Into a subquery that groups: the conjuncts its HAVING takes, and those that stay.
    having: Option<(Expr, Option<Expr>)>,
}

/// A query reading a WITH query alone, the WITH query read in its place as a subquery, as
/// PostgreSQL's planner reads one read once and not MATERIALIZED, writing nothing and calling
/// nothing that may be volatile; none for any other.
fn inlined(q: &Query, release: u8) -> Option<Query> {
    let with = q.with.as_ref().filter(|w| !w.recursive)?;
    let SetExpr::Select(s) = q.body.as_ref() else {
        return None;
    };
    if s.from.len() != 1 || !s.from[0].joins.is_empty() {
        return None;
    }
    let TableFactor::Table {
        name,
        alias,
        args: None,
        sample: None,
        ..
    } = &s.from[0].relation
    else {
        return None;
    };
    let [sqlparser::ast::ObjectNamePart::Identifier(n)] = name.0.as_slice() else {
        return None;
    };
    let named = ident(n);
    // A table read through the step computing its virtual columns stays the table, its whole row
    // of the table's row type.
    if named.starts_with(super::COMPUTED) {
        return None;
    }
    let at = with
        .cte_tables
        .iter()
        .position(|c| ident(&c.alias.name) == named)?;
    let cte = &with.cte_tables[at];
    let SetExpr::Select(body) = cte.query.body.as_ref() else {
        return None;
    };
    if cte.materialized.is_some() {
        return None;
    }
    // Its column names past the columns it makes are refused in its own words, where it stands.
    let unnamed = body
        .projection
        .iter()
        .any(|i| !matches!(i, SelectItem::UnnamedExpr(_) | SelectItem::ExprWithAlias { .. }));
    if !cte.alias.columns.is_empty() && (unnamed || cte.alias.columns.len() > body.projection.len()) {
        return None;
    }
    // Read once in the whole statement.
    let mut times = 0;
    let _ = sqlparser::ast::visit_relations(q, |r| {
        if matches!(r.0.as_slice(), [sqlparser::ast::ObjectNamePart::Identifier(i)] if ident(i) == named)
        {
            times += 1;
        }
        ControlFlow::<()>::Continue(())
    });
    let volatile = outputs::cte_reaches_volatile(&cte.query, release, &with.cte_tables[..at], true);
    // A name it reads that a later WITH query of its list takes is no WITH query where it stands.
    // Nor is one of a list that names two queries alike, which PostgreSQL refuses.
    let later = &with.cte_tables[at + 1..];
    let mut forward = with.cte_tables.iter().enumerate().any(|(i, c)| {
        with.cte_tables[..i]
            .iter()
            .any(|d| ident(&d.alias.name) == ident(&c.alias.name))
    });
    let _ = sqlparser::ast::visit_relations(&cte.query, |r| {
        if let [sqlparser::ast::ObjectNamePart::Identifier(i)] = r.0.as_slice() {
            forward |= later.iter().any(|c| ident(&c.alias.name) == ident(i));
        }
        ControlFlow::<()>::Continue(())
    });
    if times != 1 || volatile || forward {
        return None;
    }
    let mut out = q.clone();
    let columns = match alias.as_ref().filter(|a| !a.columns.is_empty()) {
        Some(a) => a.columns.clone(),
        None => cte.alias.columns.clone(),
    };
    let alias = sqlparser::ast::TableAlias {
        explicit: true,
        name: alias.as_ref().map_or_else(|| n.clone(), |a| a.name.clone()),
        columns,
        at: None,
    };
    let subquery = cte.query.clone();
    if let Some(w) = out.with.as_mut() {
        w.cte_tables.remove(at);
        if w.cte_tables.is_empty() {
            out.with = None;
        }
    }
    let SetExpr::Select(s) = out.body.as_mut() else {
        return None;
    };
    s.from[0].relation = TableFactor::Derived {
        lateral: false,
        subquery,
        alias: Some(alias),
        sample: None,
    };
    Some(out)
}

/// Whether a SELECT groups, returns each row once or makes a window or a set: any of which its
/// rows are not its FROM's, one for one.
fn folds(s: &Select) -> bool {
    s.distinct.is_some()
        || s.top.is_some()
        || s.having.is_some()
        || !s.named_window.is_empty()
        || s.qualify.is_some()
        || s.prewhere.is_some()
        || !s.connect_by.is_empty()
        || s.into.is_some()
        || !s.lateral_views.is_empty()
        || !matches!(&s.group_by, GroupByExpr::Expressions(v, m) if v.is_empty() && m.is_empty())
        || pipeline::aggregates(s)
        || s.projection.iter().any(|i| match i {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                pipeline::folds_or_makes_sets(e)
            }
            _ => false,
        })
}

/// The subquery a SELECT reads alone, with the alias it goes by and the names that alias gives its
/// columns.
fn alone(s: &Select) -> Option<(&Query, Option<String>, Vec<String>)> {
    if s.from.len() != 1 || !s.from[0].joins.is_empty() {
        return None;
    }
    match &s.from[0].relation {
        TableFactor::Derived {
            lateral: false,
            subquery,
            alias,
            ..
        } => Some((
            subquery,
            alias.as_ref().map(|a| ident(&a.name)),
            alias
                .iter()
                .flat_map(|a| &a.columns)
                .map(|c| ident(&c.name))
                .collect(),
        )),
        _ => None,
    }
}

/// What of a query moves into the subquery it reads alone (`Moves`); none where nothing moves.
/// With no cut, its WHERE alone moves, and only into a subquery that computes what it reads.
fn what_moves(q: &Query, release: u8) -> Option<Moves> {
    let cuts = match &q.limit_clause {
        Some(LimitClause::LimitOffset {
            limit: Some(l),
            limit_by,
            ..
        }) => limit_by.is_empty() && !matches!(l, Expr::Value(v) if matches!(v.value, Value::Null)),
        Some(LimitClause::OffsetCommaLimit { .. }) => false,
        _ => q.fetch.is_some(),
    };
    let fetch_ties = q.fetch.as_ref().is_some_and(|f| f.with_ties || f.percent);
    if q.limit_clause.is_some() && !cuts
        || fetch_ties
        || !q.locks.is_empty()
        || q.for_clause.is_some()
        || q.settings.is_some()
        || q.format_clause.is_some()
        || !q.pipe_operators.is_empty()
    {
        return None;
    }
    let SetExpr::Select(s) = q.body.as_ref() else {
        return None;
    };
    // A select list that may draw is made for every row the cut reads, its OFFSET's among them: the
    // cut stays its own, and stops the subquery as it reads its rows.
    let cuts = cuts
        && !s.projection.iter().any(|i| match i {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                outputs::calls_volatile(e, release)
            }
            _ => false,
        });
    let folded = folds(s);
    if !cuts && s.selection.is_none() || folded && s.selection.is_none() {
        return None;
    }
    let (sub, alias, renames) = alone(s)?;
    // Under a fold its WHERE alone moves, and only into a subquery reading pg_settings, so that a
    // setting's value is read only for the rows it keeps, as 18.6 reads it.
    if folded && !outputs::settings_read(sub) {
        return None;
    }
    let cuts = cuts && !folded;
    if sub.limit_clause.is_some()
        || sub.fetch.is_some()
        || !sub.locks.is_empty()
        || !sub.pipe_operators.is_empty()
    {
        return None;
    }
    // Only a subquery that reads a condition, computes a column or orders its rows makes anything
    // its cut saves: one ordering its rows reads or sorts them only as far as the cut, as 18.6 plans
    // it for the rows its reader keeps.
    let computes = match sub.body.as_ref() {
        SetExpr::Select(inner) => {
            inner.selection.is_some()
                || inner.projection.iter().any(|i| match i {
                    SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                        !outputs::read_as_written(e)
                    }
                    _ => false,
                })
        }
        _ => false,
    } || outputs::settings_read(sub);
    // A WHERE that may be volatile moves for where it is read: the subquery reads it before what it
    // makes of each row.
    let drawn = s
        .selection
        .as_ref()
        .is_some_and(|w| outputs::calls_volatile(w, release));
    let ordered = cuts && sub.order_by.is_some();
    if !computes && !drawn && !ordered && (s.selection.is_none() || !cuts) {
        return None;
    }
    // The subquery's columns, by the names they go by, and what makes each where it is one SELECT.
    let made: Option<Vec<(String, Expr)>> = match sub.body.as_ref() {
        SetExpr::Select(inner) => inner
            .projection
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let (own, e) = match item {
                    SelectItem::UnnamedExpr(e) => (pipeline::default_name(e), e),
                    SelectItem::ExprWithAlias { expr, alias } => (ident(alias), expr),
                    _ => return None,
                };
                Some((renames.get(i).cloned().unwrap_or(own), e.clone()))
            })
            .collect(),
        _ => None,
    };
    let names: Vec<String> = match &made {
        Some(m) => m.iter().map(|(n, _)| n.clone()).collect(),
        None => outputs::names_of(sub, &renames)?,
    };
    // The place among the subquery's columns of one an expression of the query around names.
    let place = |e: &Expr| column_place(e, &alias, &names);
    let by_item = |item: &SelectItem| match item {
        SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => place(e),
        _ => None,
    };
    // Its ORDER BY, each key one of the subquery's columns by its name or by its place in the
    // select list, made the subquery's by that column's place.
    let sorted: Vec<OrderByExpr> = match &q.order_by {
        _ if !cuts => Vec::new(),
        None => Vec::new(),
        Some(OrderBy {
            kind: OrderByKind::Expressions(os),
            interpolate: None,
        }) => os
            .iter()
            .map(|o| {
                if o.with_fill.is_some() {
                    return None;
                }
                let at = match &o.expr {
                    Expr::Value(v) => match &v.value {
                        Value::Number(n, _) => {
                            let i: usize = n.parse().ok()?;
                            by_item(s.projection.get(i.checked_sub(1)?)?)?
                        }
                        _ => return None,
                    },
                    Expr::Identifier(i) => {
                        let n = ident(i);
                        // A name an item takes as its alias reads that item.
                        match s.projection.iter().find(|it| {
                            matches!(it, SelectItem::ExprWithAlias { alias, .. } if ident(alias) == n)
                        }) {
                            Some(it) => by_item(it)?,
                            None => place(&o.expr)?,
                        }
                    }
                    e => place(e)?,
                };
                // A column the subquery returns as it is is sorted by by its name, where no other
                // column the subquery returns takes that name; any other by its place.
                let column = made
                    .as_ref()
                    .map(|m| &m[at].1)
                    .and_then(|e| pipeline::column_of(e).map(|(_, n)| (e, n)))
                    .filter(|(_, n)| names.iter().enumerate().all(|(i, x)| x != n || i == at));
                Some(OrderByExpr {
                    expr: match column {
                        Some((e, _)) => e.clone(),
                        None => Expr::Value(Value::Number((at + 1).to_string(), false).into()),
                    },
                    options: o.options.clone(),
                    with_fill: None,
                })
            })
            .collect::<Option<_>>()?,
        Some(_) => return None,
    };
    let distinct_on = matches!(sub.body.as_ref(),
        SetExpr::Select(i) if matches!(i.distinct, Some(Distinct::On(_))));
    if !sorted.is_empty() && distinct_on {
        return None;
    }
    // Its WHERE, each name of the subquery's columns read as what makes it: only where the subquery
    // is one plain SELECT and nothing it reads may be volatile, but a conjunct that names no column
    // and holds no subquery, which moves as it is, after the rest. A subquery that groups takes as
    // HAVING the conjuncts whose every draw is a key it groups by (`keyed_having`).
    let condition = match &s.selection {
        None => None,
        Some(w) => {
            let made = made.as_ref()?;
            let SetExpr::Select(inner) = sub.body.as_ref() else {
                return None;
            };
            if folds(inner) {
                return Some(Moves {
                    cut: cuts,
                    sorted,
                    condition: None,
                    having: Some(keyed_having(inner, w, release)?),
                });
            }
            let mut parts = Vec::new();
            super::relations::conjuncts(w, &mut parts);
            let (drawn, plain): (Vec<&Expr>, Vec<&Expr>) = parts
                .into_iter()
                .partition(|c| outputs::calls_volatile(c, release));
            if !drawn.iter().all(|c| names_nothing(c)) {
                return None;
            }
            let mut w = match drawn.is_empty() {
                true => Some(w.clone()),
                false => all_of(plain.into_iter().cloned()),
            };
            if let Some(w) = w.as_mut() {
                let mut by = Substitute {
                    alias: &alias,
                    made,
                    release,
                    failed: false,
                    written: None,
                };
                let _ = VisitMut::visit(w, &mut by);
                if by.failed {
                    return None;
                }
            }
            match drawn.is_empty() {
                true => w,
                false => all_of(w.into_iter().chain(drawn.into_iter().cloned())),
            }
        }
    };
    Some(Moves {
        cut: cuts,
        sorted,
        condition,
        having: None,
    })
}

/// A grouped subquery's part of a WHERE around it, as 18.6 moves a condition into HAVING: the
/// conjuncts that may be volatile, naming no column, every volatile call of which lies in a part
/// written as a key it groups by is, which HAVING reads as that key; and the conjuncts that stay.
/// None where it groups by sets, returns each row once or makes a window or a set, or where a
/// conjunct that may be volatile draws apart from its keys.
fn keyed_having(inner: &Select, w: &Expr, release: u8) -> Option<(Expr, Option<Expr>)> {
    let GroupByExpr::Expressions(by, modifiers) = &inner.group_by else {
        return None;
    };
    let sets = by
        .iter()
        .any(|e| matches!(e, Expr::Rollup(_) | Expr::Cube(_) | Expr::GroupingSets(_)));
    fn item(i: &SelectItem) -> Option<&Expr> {
        match i {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => Some(e),
            _ => None,
        }
    }
    if by.is_empty()
        || !modifiers.is_empty()
        || sets
        || inner.distinct.is_some()
        || inner.top.is_some()
        || !inner.named_window.is_empty()
        || inner.qualify.is_some()
        || inner.prewhere.is_some()
        || !inner.connect_by.is_empty()
        || inner.into.is_some()
        || !inner.lateral_views.is_empty()
        || inner.projection.iter().any(|i| item(i).is_none_or(|e| windowed_or_set(e, release)))
    {
        return None;
    }
    // Each key as written: the item its place or its alias names, where it names one.
    let keys: Vec<String> = by
        .iter()
        .map(|g| {
            let named = match g {
                Expr::Value(v) => match &v.value {
                    Value::Number(n, _) => n
                        .parse::<usize>()
                        .ok()
                        .and_then(|i| inner.projection.get(i.checked_sub(1)?))
                        .and_then(item),
                    _ => None,
                },
                Expr::Identifier(i) => inner
                    .projection
                    .iter()
                    .find(|it| {
                        matches!(it, SelectItem::ExprWithAlias { alias, .. } if ident(alias) == ident(i))
                    })
                    .and_then(item),
                _ => None,
            };
            named.unwrap_or(g).to_string()
        })
        .collect();
    let mut parts = Vec::new();
    super::relations::conjuncts(w, &mut parts);
    let (drawn, plain): (Vec<&Expr>, Vec<&Expr>) = parts
        .into_iter()
        .partition(|c| outputs::calls_volatile(c, release));
    let keyed = |c: &Expr| {
        let mut read = c.clone();
        let _ = VisitMut::visit(&mut read, &mut AsKeys { keys: &keys });
        names_nothing(c) && !outputs::calls_volatile(&read, release)
    };
    if drawn.is_empty() || !drawn.iter().all(|c| keyed(c)) {
        return None;
    }
    Some((
        all_of(drawn.into_iter().cloned())?,
        all_of(plain.into_iter().cloned()),
    ))
}

/// Each part of a condition written as one of `keys` is, read as a value of its own.
struct AsKeys<'k> {
    keys: &'k [String],
}

impl VisitorMut for AsKeys<'_> {
    type Break = ();

    fn pre_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
        if self.keys.contains(&e.to_string()) {
            *e = Expr::Value(Value::Null.into());
        }
        ControlFlow::Continue(())
    }
}

/// Whether a condition names no column and holds no subquery.
fn names_nothing(e: &Expr) -> bool {
    let mut read = Vec::new();
    pipeline::columns_read(e, &mut read);
    let mut asked = Vec::new();
    pipeline::subqueries_in(e, &mut asked);
    read.is_empty() && asked.is_empty()
}

/// Conditions joined by AND, in their order; none where there are none.
fn all_of(conditions: impl Iterator<Item = Expr>) -> Option<Expr> {
    conditions
        .map(|c| Expr::Nested(Box::new(c)))
        .reduce(|left, right| Expr::BinaryOp {
            left: Box::new(left),
            op: BinaryOperator::And,
            right: Box::new(right),
        })
}

/// The place of the subquery's column an expression names, alone or after the subquery's alias;
/// none where it names another or more than one.
fn column_place(e: &Expr, alias: &Option<String>, names: &[String]) -> Option<usize> {
    let n = match e {
        Expr::Nested(x) => return column_place(x, alias, names),
        Expr::Identifier(i) => ident(i),
        Expr::CompoundIdentifier(parts) if parts.len() == 2 => {
            if alias.as_deref() != Some(ident(&parts[0]).as_str()) {
                return None;
            }
            ident(&parts[1])
        }
        _ => return None,
    };
    let mut at = names.iter().enumerate().filter(|(_, x)| **x == n).map(|(i, _)| i);
    match (at.next(), at.next()) {
        (Some(i), None) => Some(i),
        _ => None,
    }
}

/// Each name of the subquery's columns in a condition, written as what makes it; failed where the
/// condition names anything else, holds a subquery, or names a column made by what may be volatile.
struct Substitute<'s> {
    alias: &'s Option<String>,
    made: &'s [(String, Expr)],
    release: u8,
    failed: bool,
    /// The expression written as what makes a column, whose words are the subquery's own.
    written: Option<*const Expr>,
}

impl VisitorMut for Substitute<'_> {
    type Break = ();

    fn pre_visit_query(&mut self, _q: &mut Query) -> ControlFlow<()> {
        if self.written.is_some() {
            return ControlFlow::Continue(());
        }
        self.failed = true;
        ControlFlow::Break(())
    }

    fn pre_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
        if self.written.is_some() {
            return ControlFlow::Continue(());
        }
        if matches!(e, Expr::Identifier(_) | Expr::CompoundIdentifier(_)) {
            let names: Vec<String> = self.made.iter().map(|(n, _)| n.clone()).collect();
            match column_place(e, self.alias, &names) {
                Some(i)
                    if !outputs::calls_volatile(&self.made[i].1, self.release)
                        && !pipeline::folds_or_makes_sets(&self.made[i].1) =>
                {
                    *e = Expr::Nested(Box::new(self.made[i].1.clone()));
                    self.written = Some(e as *const Expr);
                }
                _ => {
                    self.failed = true;
                    return ControlFlow::Break(());
                }
            }
        }
        ControlFlow::Continue(())
    }

    fn post_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
        if self.written == Some(e as *const Expr) {
            self.written = None;
        }
        ControlFlow::Continue(())
    }
}

/// What moves of a query, moved into the subquery it reads alone.
fn moved(q: &mut Query, m: Moves) {
    let Moves {
        cut,
        sorted,
        condition,
        having,
    } = m;
    let (limit, fetch) = match cut {
        true => (q.limit_clause.take(), q.fetch.take()),
        false => (None, None),
    };
    let SetExpr::Select(s) = q.body.as_mut() else {
        return;
    };
    if condition.is_some() {
        s.selection = None;
    }
    if let Some((_, stays)) = &having {
        s.selection = stays.clone();
    }
    let TableFactor::Derived { subquery, .. } = &mut s.from[0].relation else {
        return;
    };
    if let (Some((h, _)), SetExpr::Select(inner)) = (having, subquery.body.as_mut()) {
        inner.having = Some(match inner.having.take() {
            Some(own) => Expr::BinaryOp {
                left: Box::new(Expr::Nested(Box::new(own))),
                op: BinaryOperator::And,
                right: Box::new(Expr::Nested(Box::new(h))),
            },
            None => h,
        });
    }
    if cut {
        subquery.limit_clause = limit;
        subquery.fetch = fetch;
    }
    if !sorted.is_empty() {
        subquery.order_by = Some(OrderBy {
            kind: OrderByKind::Expressions(sorted),
            interpolate: None,
        });
    }
    if let (Some(w), SetExpr::Select(inner)) = (condition, subquery.body.as_mut()) {
        inner.selection = Some(match inner.selection.take() {
            Some(own) => Expr::BinaryOp {
                left: Box::new(Expr::Nested(Box::new(own))),
                op: BinaryOperator::And,
                right: Box::new(Expr::Nested(Box::new(w))),
            },
            None => w,
        });
    }
}

/// A query whose cut, a LIMIT and an OFFSET each a number written, stands over the cut of the
/// subquery it reads alone, naming its columns and nothing more: the two cuts made the subquery's
/// one, so that it reads only the rows its reader keeps, as 18.6's Limit over a Limit stops the
/// one beneath at the last row it pulls. False where it stands otherwise.
fn cut_in_cut(q: &mut Query, release: u8) -> bool {
    // A LIMIT's or an OFFSET's count where it is a number written.
    fn count(e: &Expr) -> Option<u64> {
        match e {
            Expr::Value(v) => match &v.value {
                Value::Number(n, _) => n.parse::<u64>().ok().filter(|&n| n <= i64::MAX as u64),
                _ => None,
            },
            _ => None,
        }
    }
    // A cut's OFFSET and its LIMIT, where it has one; none where it is not a plain cut of numbers.
    fn cut_of(q: &Query) -> Option<(u64, Option<u64>)> {
        if q.fetch.is_some() || !q.locks.is_empty() || !q.pipe_operators.is_empty() {
            return None;
        }
        match &q.limit_clause {
            Some(LimitClause::LimitOffset {
                limit,
                offset,
                limit_by,
            }) if limit_by.is_empty() => Some((
                match offset {
                    Some(o) => count(&o.value)?,
                    None => 0,
                },
                match limit {
                    Some(l) => Some(count(l)?),
                    None => None,
                },
            )),
            _ => None,
        }
    }
    let Some((offset, Some(limit))) = cut_of(q) else {
        return false;
    };
    if q.order_by.is_some()
        || q.for_clause.is_some()
        || q.settings.is_some()
        || q.format_clause.is_some()
    {
        return false;
    }
    let SetExpr::Select(s) = q.body.as_ref() else {
        return false;
    };
    let draws = |i: &SelectItem| match i {
        SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
            outputs::calls_volatile(e, release)
        }
        _ => false,
    };
    if s.selection.is_some() || folds(s) || s.projection.iter().any(draws) {
        return false;
    }
    let Some((sub, _, _)) = alone(s) else {
        return false;
    };
    let Some((own_offset, own_limit)) = cut_of(sub) else {
        return false;
    };
    // The rows it keeps: those past both OFFSETs, as many as its LIMIT and the subquery's leave.
    let kept = own_limit.map_or(limit, |l| l.saturating_sub(offset).min(limit));
    let number = |n: u64| Expr::Value(Value::Number(n.to_string(), false).into());
    let SetExpr::Select(s) = q.body.as_mut() else {
        return false;
    };
    let TableFactor::Derived { subquery, .. } = &mut s.from[0].relation else {
        return false;
    };
    subquery.limit_clause = Some(LimitClause::LimitOffset {
        limit: Some(number(kept)),
        offset: Some(own_offset.saturating_add(offset))
            .filter(|&o| o > 0)
            .map(|o| sqlparser::ast::Offset {
                value: number(o),
                rows: sqlparser::ast::OffsetRows::None,
            }),
        limit_by: Vec::new(),
    });
    q.limit_clause = None;
    true
}

/// A WHERE moved into the arms of the set operation a query reads alone, as 18.6 pushes a
/// condition into each arm where no EXCEPT stands among them: a conjunct that may be volatile and
/// names no column into every arm, but where an arm returns each row once, makes a window or a
/// set; any other conjunct into every arm where each column it names is one each arm makes of
/// nothing volatile, written there as what makes it. An arm that groups takes them as HAVING. A
/// conjunct that does not move stays. False where nothing moves.
fn into_arms(q: &mut Query, catalog: &crate::catalog::Catalog) -> bool {
    let release = catalog.release;
    let around = q.with.clone();
    if !q.locks.is_empty()
        || q.for_clause.is_some()
        || q.settings.is_some()
        || q.format_clause.is_some()
        || !q.pipe_operators.is_empty()
    {
        return false;
    }
    let SetExpr::Select(s) = q.body.as_mut() else {
        return false;
    };
    if s.selection.is_none() {
        return false;
    }
    let Some((sub, alias, renames)) = alone(s) else {
        return false;
    };
    if sub.with.is_some()
        || sub.order_by.is_some()
        || sub.limit_clause.is_some()
        || sub.fetch.is_some()
        || !sub.locks.is_empty()
        || !matches!(sub.body.as_ref(), SetExpr::SetOperation { .. })
    {
        return false;
    }
    let Some(names) = outputs::names_of(sub, &renames) else {
        return false;
    };
    // A VALUES arm is read as a SELECT over it, as 18.6's parser reads it as a subquery of its own;
    // a column some arm types otherwise than the operation takes no condition naming it.
    let apart = outputs::columns_typed_apart(&sub.body, catalog, around.as_ref());
    let Some(body) = values_selected(&sub.body) else {
        return false;
    };
    let mut arms = Vec::new();
    if !arms_of(&body, &mut arms) {
        return false;
    }
    // Where an arm returns each row once or makes a window or a set, 18.6 moves nothing that may be
    // volatile.
    let unsafe_volatile = arms.iter().any(|a| {
        a.distinct.is_some()
            || !a.named_window.is_empty()
            || a.projection.iter().any(|i| match i {
                SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                    windowed_or_set(e, release)
                }
                _ => true,
            })
    });
    // A column every arm makes of a literal of no type is the operation's text, as 18.6 types it
    // before the WHERE: written so in each arm.
    fn item(a: &Select, c: usize) -> Option<&Expr> {
        match a.projection.get(c) {
            Some(SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. }) => Some(e),
            _ => None,
        }
    }
    let text: Vec<bool> = (0..names.len())
        .map(|c| arms.iter().all(|a| item(a, c).is_some_and(untyped_literal)))
        .collect();
    // Each arm's columns, by the names the set operation gives them, and what makes each.
    let made: Vec<Option<Vec<(String, Expr)>>> = arms
        .iter()
        .map(|a| {
            (a.projection.len() == names.len())
                .then(|| {
                    a.projection
                        .iter()
                        .zip(&names)
                        .enumerate()
                        .filter(|(c, _)| !apart.get(*c).copied().unwrap_or(false))
                        .map(|(c, (i, n))| match i {
                            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                                Some((n.clone(), match text[c] {
                                    true => Expr::Cast {
                                        kind: sqlparser::ast::CastKind::DoubleColon,
                                        expr: Box::new(e.clone()),
                                        data_type: sqlparser::ast::DataType::Text,
                                        format: None,
                                    },
                                    false => e.clone(),
                                }))
                            }
                            _ => None,
                        })
                        .collect::<Option<Vec<_>>>()
                })
                .flatten()
        })
        .collect();
    let mut parts = Vec::new();
    super::relations::conjuncts(s.selection.as_ref().expect("a WHERE"), &mut parts);
    let (drawn, plain): (Vec<&Expr>, Vec<&Expr>) = parts
        .into_iter()
        .partition(|c| outputs::calls_volatile(c, release));
    if !drawn.iter().all(|c| names_nothing(c)) {
        return false;
    }
    // Each conjunct that moves, written for each arm; those that stay.
    let mut moving: Vec<Vec<Expr>> = vec![Vec::new(); arms.len()];
    let mut stays: Vec<Expr> = Vec::new();
    for c in plain {
        let written: Option<Vec<Expr>> = made
            .iter()
            .map(|m| {
                let m = m.as_ref()?;
                let mut w = c.clone();
                let mut by = Substitute {
                    alias: &alias,
                    made: m,
                    release,
                    failed: false,
                    written: None,
                };
                let _ = VisitMut::visit(&mut w, &mut by);
                (!by.failed).then_some(w)
            })
            .collect();
        match written {
            Some(w) => {
                for (into, e) in moving.iter_mut().zip(w) {
                    into.push(e);
                }
            }
            None => stays.push(c.clone()),
        }
    }
    for c in drawn {
        match unsafe_volatile {
            true => stays.push(c.clone()),
            false => {
                for into in &mut moving {
                    into.push(c.clone());
                }
            }
        }
    }
    if moving.iter().all(Vec::is_empty) {
        return false;
    }
    s.selection = all_of(stays.into_iter());
    let TableFactor::Derived { subquery, .. } = &mut s.from[0].relation else {
        return false;
    };
    *subquery.body = body;
    let mut arms = Vec::new();
    arms_of_mut(subquery.body.as_mut(), &mut arms);
    for (arm, conditions) in arms.into_iter().zip(moving) {
        let Some(w) = all_of(conditions.into_iter()) else {
            continue;
        };
        let grouped = arm.having.is_some()
            || !matches!(&arm.group_by,
                GroupByExpr::Expressions(v, m) if v.is_empty() && m.is_empty())
            || pipeline::aggregates(arm);
        let into = match grouped {
            true => &mut arm.having,
            false => &mut arm.selection,
        };
        *into = Some(match into.take() {
            Some(own) => Expr::BinaryOp {
                left: Box::new(Expr::Nested(Box::new(own))),
                op: BinaryOperator::And,
                right: Box::new(Expr::Nested(Box::new(w))),
            },
            None => w,
        });
    }
    true
}

/// Whether an item is a literal of no type of its own: a string, or NULL.
fn untyped_literal(e: &Expr) -> bool {
    matches!(e, Expr::Value(v) if matches!(v.value,
        Value::SingleQuotedString(_) | Value::EscapedStringLiteral(_)
            | Value::DollarQuotedString(_) | Value::Null))
}

/// The SELECTs a set operation's arms are, in their order; false where one is anything else, an arm
/// is a query of its own clauses, an EXCEPT stands among them, or an arm groups by sets.
fn arms_of<'a>(body: &'a SetExpr, out: &mut Vec<&'a Select>) -> bool {
    match body {
        SetExpr::Select(s) => {
            let sets = matches!(&s.group_by, GroupByExpr::Expressions(v, m) if !m.is_empty()
                || v.iter().any(|e| {
                    matches!(e, Expr::Rollup(_) | Expr::Cube(_) | Expr::GroupingSets(_))
                }));
            out.push(s);
            !sets && !matches!(s.group_by, GroupByExpr::All(_))
        }
        SetExpr::Query(q) => {
            q.with.is_none()
                && q.order_by.is_none()
                && q.limit_clause.is_none()
                && q.fetch.is_none()
                && q.locks.is_empty()
                && arms_of(&q.body, out)
        }
        SetExpr::SetOperation {
            op, left, right, ..
        } => {
            !matches!(op, SetOperator::Except | SetOperator::Minus)
                && arms_of(left, out)
                && arms_of(right, out)
        }
        _ => false,
    }
}

/// A set operation's body with each VALUES arm read as a SELECT of its columns over it; none where
/// one is not read back so.
fn values_selected(body: &SetExpr) -> Option<SetExpr> {
    let mut out = body.clone();
    fn each(b: &mut SetExpr) -> Option<()> {
        match b {
            SetExpr::Values(v) => {
                let width = v.rows.first()?.len();
                let columns = (1..=width)
                    .map(|i| format!("\"*VALUES*\".column{i}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let text = format!("SELECT {columns} FROM ({v}) AS \"*VALUES*\"");
                let parsed = sqlparser::parser::Parser::parse_sql(
                    &sqlparser::dialect::PostgreSqlDialect {},
                    &text,
                )
                .ok()?;
                match parsed.into_iter().next() {
                    Some(sqlparser::ast::Statement::Query(q)) => *b = *q.body,
                    _ => return None,
                }
            }
            SetExpr::Query(q) => each(q.body.as_mut())?,
            SetExpr::SetOperation { left, right, .. } => {
                each(left)?;
                each(right)?;
            }
            _ => {}
        }
        Some(())
    }
    each(&mut out)?;
    Some(out)
}

/// The SELECTs a set operation's arms are, as `arms_of` finds them, to write.
fn arms_of_mut<'a>(body: &'a mut SetExpr, out: &mut Vec<&'a mut Select>) {
    match body {
        SetExpr::Select(s) => out.push(s),
        SetExpr::Query(q) => arms_of_mut(q.body.as_mut(), out),
        SetExpr::SetOperation { left, right, .. } => {
            arms_of_mut(left, out);
            arms_of_mut(right, out);
        }
        _ => {}
    }
}

/// Whether an expression makes a window or calls what returns a set.
fn windowed_or_set(e: &Expr, release: u8) -> bool {
    sqlparser::ast::visit_expressions(e, |x| match x {
        Expr::Function(f)
            if f.over.is_some() || super::own::returns_set(&pipeline::function_name(f), release) =>
        {
            ControlFlow::Break(())
        }
        _ => ControlFlow::Continue(()),
    })
    .is_break()
}

/// A FROM of several relations or of joins whose WHERE, or an inner join's ON or a LEFT JOIN's ON,
/// holds a conjunct that may be volatile and names the columns of one table of it alone, read under
/// its alias or its own name: that table read as a subquery over it taking those conjuncts, as 18.6
/// reads such a condition on each row its scan of the table reads, before any join meets the row.
/// A table on a LEFT JOIN's right takes them from its ON alone. Beside derived tables and function
/// calls, a table they meet by an `=` keeps its conjuncts on the pairs, as 18.6 reads it for each
/// of their rows by its index; no FROM holding a RIGHT or FULL JOIN, a system column or a bare
/// name another relation's column might be, is read so.
fn drawn_to_relations(read: &mut Query, catalog: &crate::catalog::Catalog) -> bool {
    use sqlparser::ast::{Ident, JoinConstraint, JoinOperator as J};
    let mut q = read.clone();
    let SetExpr::Select(s) = q.body.as_mut() else {
        return false;
    };
    let release = catalog.release;
    let text = s.to_string().to_lowercase();
    if ["ctid", "tableoid", "xmin", "xmax", "cmin", "cmax"]
        .iter()
        .any(|w| text.contains(w))
    {
        return false;
    }
    // The name a table of the file is read by: its alias, or its own name past its schema.
    let read_by = |f: &TableFactor| -> Option<String> {
        match f {
            TableFactor::Table {
                name,
                alias,
                args: None,
                ..
            } if alias.as_ref().is_none_or(|a| a.columns.is_empty()) => Some(match alias {
                Some(a) => ident(&a.name),
                None => {
                    let n = crate::catalog::object_name(name);
                    n.rsplit('.').next().unwrap_or(&n).to_string()
                }
            }),
            _ => None,
        }
    };
    // Each table of the FROM by the name it is read by, with whether a WHERE may move into it;
    // every name a relation of the FROM goes by; and the derived tables' and calls' names.
    let mut tables: Vec<(String, bool)> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    let mut others: Vec<String> = Vec::new();
    let mut columns: Vec<String> = Vec::new();
    let mut seen = |f: &TableFactor, preserved: bool, tables: &mut Vec<(String, bool)>| -> bool {
        if let (Some(by), TableFactor::Table { name, .. }) = (read_by(f), f) {
            let Some(t) = catalog.table(&crate::catalog::object_name(name)) else {
                return false;
            };
            if names.contains(&by) {
                return false;
            }
            columns.extend(t.columns.iter().map(|c| c.name.clone()));
            tables.push((by.clone(), preserved));
            names.push(by);
            return true;
        }
        let by = match f {
            TableFactor::Derived { alias: Some(a), .. }
            | TableFactor::Function { alias: Some(a), .. }
            | TableFactor::Table {
                alias: Some(a),
                args: Some(_),
                ..
            } => ident(&a.name),
            TableFactor::Function { name, .. } | TableFactor::Table { name, args: Some(_), .. } => {
                let n = crate::catalog::object_name(name);
                n.rsplit('.').next().unwrap_or(&n).to_string()
            }
            _ => return false,
        };
        others.push(by.clone());
        names.push(by);
        true
    };
    for t in &s.from {
        if !seen(&t.relation, true, &mut tables) {
            return false;
        }
        for j in &t.joins {
            let preserved = match &j.join_operator {
                J::Inner(_) | J::Join(_) | J::CrossJoin(_) => true,
                J::Left(_) | J::LeftOuter(_) => false,
                _ => return false,
            };
            if !seen(&j.relation, preserved, &mut tables) {
                return false;
            }
        }
    }
    if tables.is_empty() || tables.len() + others.len() < 2 {
        return false;
    }
    // The relations an expression names under their names, and whether it names a column bare.
    let naming = |e: &Expr| -> (Vec<String>, bool) {
        let mut by: Vec<String> = Vec::new();
        let mut bare = false;
        let _ = sqlparser::ast::visit_expressions(e, |x| {
            match x {
                Expr::CompoundIdentifier(parts) if parts.len() == 2 => {
                    let q = ident(&parts[0]);
                    if names.contains(&q) && !by.contains(&q) {
                        by.push(q);
                    }
                }
                Expr::CompoundIdentifier(_) => bare = true,
                Expr::Identifier(i)
                    if !others.is_empty()
                        || columns.contains(&ident(i))
                        || names.contains(&ident(i)) =>
                {
                    bare = true
                }
                _ => {}
            }
            ControlFlow::<()>::Continue(())
        });
        (by, bare)
    };
    // The one table a conjunct names, where it names one alone.
    let named = |e: &Expr| -> Option<String> {
        match naming(e) {
            (by, false) if by.len() == 1 => Some(by[0].clone()),
            _ => None,
        }
    };
    // The tables a derived table or a call meets by an `=`, in the WHERE or an ON.
    let mut keyed: Vec<String> = Vec::new();
    {
        let mut conditions: Vec<&Expr> = Vec::new();
        if let Some(w) = &s.selection {
            super::relations::conjuncts(w, &mut conditions);
        }
        for t in &s.from {
            for j in &t.joins {
                if let J::Inner(JoinConstraint::On(e))
                | J::Join(JoinConstraint::On(e))
                | J::Left(JoinConstraint::On(e))
                | J::LeftOuter(JoinConstraint::On(e)) = &j.join_operator
                {
                    super::relations::conjuncts(e, &mut conditions);
                }
            }
        }
        for c in conditions {
            if let Expr::BinaryOp {
                left,
                op: BinaryOperator::Eq,
                right,
            } = c
            {
                let (l, r) = (naming(left).0, naming(right).0);
                for (a, b) in [(&l, &r), (&r, &l)] {
                    if a.iter().any(|n| others.contains(n)) {
                        keyed.extend(b.iter().filter(|n| !others.contains(n)).cloned());
                    }
                }
            }
        }
    }
    let takes = |r: &String| !keyed.contains(r);
    let drawn = |e: &Expr| outputs::calls_volatile(e, release);
    let mut taken: Vec<(String, Expr)> = Vec::new();
    // From the WHERE, into a table no outer join nulls.
    if let Some(w) = s.selection.take() {
        let mut parts = Vec::new();
        super::relations::conjuncts(&w, &mut parts);
        let mut stays = Vec::new();
        for c in parts {
            match named(c)
                .filter(|r| drawn(c) && takes(r) && tables.iter().any(|(t, p)| t == r && *p))
            {
                Some(r) => taken.push((r, c.clone())),
                None => stays.push(c.clone()),
            }
        }
        s.selection = match taken.is_empty() {
            true => Some(w),
            false => all_of(stays.into_iter()),
        };
    }
    // From an inner join's ON into either side, from a LEFT JOIN's ON into its right.
    for t in &mut s.from {
        let mut before: Vec<String> = Vec::new();
        if let Some(by) = read_by(&t.relation) {
            before.push(by);
        }
        for j in &mut t.joins {
            let Some(right) = read_by(&j.relation) else {
                continue;
            };
            let (on, inner) = match &mut j.join_operator {
                J::Inner(JoinConstraint::On(e)) | J::Join(JoinConstraint::On(e)) => (e, true),
                J::Left(JoinConstraint::On(e)) | J::LeftOuter(JoinConstraint::On(e)) => (e, false),
                _ => {
                    before.push(right);
                    continue;
                }
            };
            let mut parts = Vec::new();
            super::relations::conjuncts(on, &mut parts);
            let mut stays = Vec::new();
            let mut moved = false;
            for c in parts {
                let into = named(c).filter(|r| {
                    let ahead = inner
                        && before.contains(r)
                        && tables.iter().any(|(t, p)| t == r && *p);
                    drawn(c) && takes(r) && (*r == right || ahead)
                });
                match into {
                    Some(r) => {
                        taken.push((r, c.clone()));
                        moved = true;
                    }
                    None => stays.push(c.clone()),
                }
            }
            if moved {
                *on = all_of(stays.into_iter()).unwrap_or(Expr::Value(Value::Boolean(true).into()));
            }
            before.push(right);
        }
    }
    if taken.is_empty() {
        return false;
    }
    // Each table taking some read as a subquery over it under the name it is read by.
    let into = |f: &mut TableFactor| -> bool {
        let Some(by) = read_by(f) else {
            return true;
        };
        let TableFactor::Table { name, .. } = f else {
            return true;
        };
        let Some(w) = all_of(taken.iter().filter(|(r, _)| *r == by).map(|(_, c)| c.clone())) else {
            return true;
        };
        let alias = Ident::with_quote('"', by.clone());
        let text = format!("SELECT * FROM (SELECT * FROM {name} AS {alias} WHERE {w}) AS {alias}");
        let Ok(parsed) = sqlparser::parser::Parser::parse_sql(
            &sqlparser::dialect::PostgreSqlDialect {},
            &text,
        ) else {
            return false;
        };
        match parsed.into_iter().next() {
            Some(sqlparser::ast::Statement::Query(q)) => match *q.body {
                SetExpr::Select(mut sel) if sel.from.len() == 1 => {
                    *f = sel.from.remove(0).relation;
                    true
                }
                _ => false,
            },
            _ => false,
        }
    };
    for t in &mut s.from {
        if !into(&mut t.relation) {
            return false;
        }
        for j in &mut t.joins {
            if !into(&mut j.relation) {
                return false;
            }
        }
    }
    *read = q;
    true
}
