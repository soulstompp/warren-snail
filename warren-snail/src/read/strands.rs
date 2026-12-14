//! The strand a question's rows read along where it gives the order a step would hold them to get:
//! one the DDL declares whose levels lead with its windows' PARTITION BY's columns, then their ORDER
//! BY's; with its ORDER BY's columns; or with its GROUP BY's columns, then the ORDER BY of an
//! aggregate a caller handed in; and that holds every column the step reads. Taken where its pages
//! from the file are fewer than another order's with the sort it saves.

use super::walk::Want;
use super::{Part, Snail};
use crate::catalog::{ColumnType, Level, Method, Order, Table};
use crate::cut::PAGE;
use crate::Result;
use sqlparser::ast::{
    Expr, FunctionArgumentClause, FunctionArguments, GroupByExpr, OrderByExpr, OrderByKind,
    Query, Select, SelectItem, SetExpr, WindowType,
};

/// The bytes a value of a column is held at, at least: a fixed type's as the spill writes it, any
/// other's its length's.
pub(super) fn held_width(ty: ColumnType) -> u64 {
    match ty {
        ColumnType::Int2 | ColumnType::Int4 | ColumnType::Int8 | ColumnType::Timestamptz => 9,
        ColumnType::Float8 => 9,
        ColumnType::Float4 => 5,
        ColumnType::Uuid => 17,
        _ => 5,
    }
}

/// What a step does with rows that come in a strand's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Led {
    /// Its windows fold each partition once its rows have come.
    Partitions,
    /// Its ORDER BY holds nothing, its rows handed on as they come.
    Ordered,
    /// Its aggregates end each group as its key changes; its ORDER BY holding nothing where its
    /// groups come in its order.
    Groups(bool),
    /// Its aggregates end each group as its key changes, the order read backward, its groups coming
    /// in its ORDER BY's order; whether, read forward, its groups may still come along it, an
    /// aggregate handed in among its items.
    GroupsBack(bool),
    /// Its aggregates end each group as its key changes, the order read forward, or backward where
    /// it says so; its ORDER BY's first items, as many as it says, coming in their order, and its
    /// groups sorted a run of those items' values at a time, as 18.6's Incremental Sort sorts them;
    /// whether, sorted whole, its groups may still come along it read forward.
    GroupsPart(usize, bool, bool),
    /// Its rows, grouping none, come along an order read forward, or backward where it says so,
    /// its ORDER BY's first items, as many as it says, coming in their order; sorted a run of those
    /// items' values at a time, as 18.6's Incremental Sort sorts them.
    Part(usize, bool),
    /// Its groups' rows come along an order whose levels are its ORDER BY's first items, as many as
    /// it says, read forward or backward where it says so: the groups of a batch of 32 rows or more
    /// ended where a run of those items' values ends, then sorted a run at a time, as 18.6's
    /// Incremental Sort beneath its Group sorts them.
    GroupsIn(usize, bool),
    /// Its DISTINCT holds one run's rows at a time: a row repeats only rows of its run, the values
    /// of the items a bit each names here, which an order's leading levels give.
    Runs(u64),
}

/// What a step's rows would come in the order of: the expressions they lead by in any order among
/// themselves, then those they lead by in turn. For a DISTINCT, `by` are the columns its select
/// list names, any of which an order may lead with, and `items` each one's place among its items.
pub(super) struct Wants<'q> {
    pub(super) led: Led,
    pub(super) by: Vec<&'q Expr>,
    pub(super) ordered: Vec<&'q Expr>,
    pub(super) items: Vec<usize>,
    /// For its groups, what its ORDER BY sorts by, each ascending with its NULLs last, an ordinal or
    /// an item's alias read as that item: none where one is otherwise.
    pub(super) sorted: Vec<&'q Expr>,
}

/// Each ascending column of an ORDER BY, NULLs last; none where one is otherwise.
fn ascending(es: &[OrderByExpr]) -> Option<Vec<&Expr>> {
    es.iter()
        .map(|o| {
            super::ordering::ascending(&o.options).then_some(&o.expr)
        })
        .collect()
}

/// What an ORDER BY sorts by, each ascending with its NULLs last, or with `back` each descending with
/// its NULLs first: an ordinal read as the item at its place, a name an item takes as its alias as
/// that item; none where one is otherwise.
fn sorted_items<'q>(s: &'q Select, os: &'q [OrderByExpr], back: bool) -> Option<Vec<&'q Expr>> {
    os.iter()
        .map(|o| {
            let fits = match back {
                false => super::ordering::ascending(&o.options),
                true => {
                    matches!(o.options.sort, Some(sqlparser::ast::OrderBySort::Desc))
                        && o.options.nulls_first != Some(false)
                }
            };
            if !fits {
                return None;
            }
            sorted_item(s, &o.expr)
        })
        .collect()
}

/// What one key of an ORDER BY sorts by: an ordinal read as the item at its place, a name an item
/// takes as its alias as that item; none for an ordinal at no expression.
fn sorted_item<'q>(s: &'q Select, e: &'q Expr) -> Option<&'q Expr> {
    let item = |i: &'q SelectItem| match i {
        SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => Some(e),
        _ => None,
    };
    match e {
        Expr::Value(v) => match &v.value {
            sqlparser::ast::Value::Number(n, _) => {
                let n = n.parse::<usize>().ok()?;
                item(s.projection.get(n.checked_sub(1)?)?)
            }
            _ => None,
        },
        Expr::Identifier(id) => Some(
            s.projection
                .iter()
                .find_map(|i| match i {
                    SelectItem::ExprWithAlias { expr, alias }
                        if crate::catalog::ident(alias) == crate::catalog::ident(id) =>
                    {
                        Some(expr)
                    }
                    _ => None,
                })
                .unwrap_or(e),
        ),
        e => Some(e),
    }
}

/// The windows' one PARTITION BY and ORDER BY, where every window shares them and none lies inside
/// an expression.
fn of_windows(s: &Select) -> Option<Wants<'_>> {
    let mut specs = Vec::new();
    for item in &s.projection {
        let e = match item {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => e,
            _ => continue,
        };
        match e {
            Expr::Function(f) if matches!(f.over, Some(WindowType::WindowSpec(_))) => {
                let Some(WindowType::WindowSpec(spec)) = &f.over else {
                    unreachable!()
                };
                specs.push(spec);
            }
            e if e.to_string().to_uppercase().contains(" OVER ") => return None,
            _ => {}
        }
    }
    let first = *specs.first()?;
    let text = |es: &mut dyn Iterator<Item = String>| es.collect::<Vec<_>>();
    let parts =
        |s: &sqlparser::ast::WindowSpec| text(&mut s.partition_by.iter().map(|e| e.to_string()));
    let orders =
        |s: &sqlparser::ast::WindowSpec| text(&mut s.order_by.iter().map(|e| e.to_string()));
    if specs
        .iter()
        .any(|s| parts(s) != parts(first) || orders(s) != orders(first))
        || first.partition_by.is_empty()
    {
        return None;
    }
    Some(Wants {
        led: Led::Partitions,
        by: first.partition_by.iter().collect(),
        ordered: ascending(&first.order_by)?,
        items: Vec::new(),
        sorted: Vec::new(),
    })
}

/// The GROUP BY's columns, and the ORDER BY of the aggregate a caller handed in among the step's
/// items, where one is; every such aggregate sharing it.
fn of_groups<'q>(
    s: &'q Select,
    grouping: &'q [Expr],
    order: Option<&'q [OrderByExpr]>,
    limited: bool,
) -> Option<Wants<'q>> {
    let mut ordered: Option<Vec<&Expr>> = None;
    for item in &s.projection {
        let e = match item {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => e,
            _ => continue,
        };
        let Expr::Function(f) = e else {
            continue;
        };
        if !super::handed::is_aggregate(&super::pipeline::function_name(f)) {
            continue;
        }
        let FunctionArguments::List(l) = &f.args else {
            continue;
        };
        let mut this = Vec::new();
        for c in &l.clauses {
            if let FunctionArgumentClause::OrderBy(os) = c {
                this = ascending(os)?;
            }
        }
        match &ordered {
            Some(o)
                if o.iter()
                    .map(|e| e.to_string())
                    .ne(this.iter().map(|e| e.to_string())) =>
            {
                return None
            }
            _ => ordered = Some(this),
        }
    }
    let sorted = match order {
        None => Some(Vec::new()),
        Some(os) => sorted_items(s, os, false),
    };
    // Under a LIMIT, groups whose ORDER BY is each descending with its NULLs first come along an
    // order read backward, where no aggregate handed in orders its rows.
    let back = match (order, &sorted) {
        (Some(os), None) if limited && ordered.as_ref().is_none_or(|o| o.is_empty()) => {
            sorted_items(s, os, true)
        }
        _ => None,
    };
    if let Some(sorted) = back {
        return Some(Wants {
            led: Led::GroupsBack(ordered.is_some()),
            items: Vec::new(),
            by: grouping.iter().collect(),
            ordered: Vec::new(),
            sorted,
        });
    }
    // Under a LIMIT, groups whose ORDER BY's first items are each ascending with their NULLs last,
    // or each descending with their NULLs first, come along an order read forward or backward, the
    // rest sorted a run at a time, where no aggregate handed in orders its rows; read forward and
    // sorted whole otherwise, where groups beside an aggregate with no HAVING are.
    if let (Some(os), None, true) = (order, &sorted, ordered.as_ref().is_none_or(|o| o.is_empty())) {
        let part = (1..os.len()).rev().find_map(|k| {
            [false, true]
                .into_iter()
                .find_map(|back| sorted_items(s, &os[..k], back).map(|sorted| (k, back, sorted)))
        });
        if let (Some((k, back, sorted)), true) = (part, limited) {
            return Some(Wants {
                led: Led::GroupsPart(k, back, ordered.is_some() && s.having.is_none()),
                items: Vec::new(),
                by: grouping.iter().collect(),
                ordered: Vec::new(),
                sorted,
            });
        }
    }
    // Groups beside no aggregate handed in, or with a HAVING, come along an order only under a
    // LIMIT, their ORDER BY, if any, ascending.
    if (ordered.is_none() || s.having.is_some()) && (!limited || sorted.is_none()) {
        return None;
    }
    Some(Wants {
        led: Led::Groups(false),
        items: Vec::new(),
        by: grouping.iter().collect(),
        ordered: ordered.unwrap_or_default(),
        sorted: sorted.unwrap_or_default(),
    })
}

/// A plain DISTINCT's columns, each with its place among the step's items: where it groups nothing
/// and calls no aggregate nor window, every item an expression and one at least a column.
fn of_distinct(s: &Select) -> Option<Wants<'_>> {
    if !matches!(s.distinct, Some(sqlparser::ast::Distinct::Distinct))
        || !matches!(&s.group_by, GroupByExpr::Expressions(v, _) if v.is_empty())
        || super::pipeline::aggregates(s)
    {
        return None;
    }
    let (mut by, mut items) = (Vec::new(), Vec::new());
    for (i, item) in s.projection.iter().enumerate() {
        let e = match item {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => e,
            _ => return None,
        };
        if e.to_string().to_uppercase().contains(" OVER ") {
            return None;
        }
        if i < 64 && super::pipeline::column_of(e).is_some() {
            by.push(e);
            items.push(i);
        }
    }
    (!by.is_empty()).then_some(Wants {
        led: Led::Runs(0),
        by,
        ordered: Vec::new(),
        items,
        sorted: Vec::new(),
    })
}

/// What a SELECT's rows would come in the order of, where a strand may give it.
pub(super) fn wants(q: &Query) -> Option<Wants<'_>> {
    let SetExpr::Select(s) = q.body.as_ref() else {
        return None;
    };
    if s.from.len() != 1 {
        return None;
    }
    let grouped = matches!(&s.group_by, GroupByExpr::Expressions(v, _) if !v.is_empty());
    if s.having.is_some() && (!grouped || super::pipeline::says_distinct(s)) {
        return None;
    }
    if super::pipeline::says_distinct(s) {
        return of_distinct(s);
    }
    let grouping: &[Expr] = match &s.group_by {
        // Grouping sets come in the order of none of their sets.
        GroupByExpr::Expressions(v, _) if !super::grouping::written(v) => v,
        _ => return None,
    };
    if !grouping.is_empty() {
        let order = match q.order_by.as_ref().map(|o| &o.kind) {
            Some(OrderByKind::Expressions(os)) => Some(os.as_slice()),
            _ => None,
        };
        return of_groups(s, grouping, order, q.limit_clause.is_some() || q.fetch.is_some());
    }
    if super::pipeline::aggregates(s) {
        return None;
    }
    if let Some(w) = of_windows(s) {
        return Some(w);
    }
    let Some(OrderByKind::Expressions(os)) = q.order_by.as_ref().map(|o| &o.kind) else {
        return None;
    };
    // A name an item takes as its alias reads that item, not the column.
    let aliased = |n: &str| {
        s.projection.iter().any(|i| match i {
            SelectItem::ExprWithAlias { alias, .. } => crate::catalog::ident(alias) == n,
            _ => false,
        })
    };
    let column = |e: &Expr| super::pipeline::column_of(e).is_some_and(|(_, n)| !aliased(&n));
    // One key alone, an ordinal or a name an item takes as its alias, reads that item.
    let one = || {
        sorted_items(s, os, false)
            .filter(|o| o.len() == 1 && super::pipeline::column_of(o[0]).is_some())
    };
    let Some(ordered) = ascending(os).filter(|o| o.iter().all(|e| column(e))).or_else(one) else {
        // Under a LIMIT, rows whose ORDER BY's first items are columns each ascending with their
        // NULLs last, or each descending with their NULLs first, come along an order read forward
        // or backward, the rest sorted a run at a time; not beside a window.
        let limited = q.limit_clause.is_some() || q.fetch.is_some();
        let windowed = s.projection.iter().any(|i| i.to_string().to_uppercase().contains(" OVER "));
        if !limited || windowed {
            return None;
        }
        let (k, back, ordered) = (1..os.len()).rev().find_map(|k| {
            [false, true].into_iter().find_map(|back| {
                let items = sorted_items(s, &os[..k], back)?;
                let columns = items.iter().all(|e| super::pipeline::column_of(e).is_some());
                columns.then_some((k, back, items))
            })
        })?;
        return Some(Wants {
            led: Led::Part(k, back),
            by: Vec::new(),
            ordered,
            items: Vec::new(),
            sorted: Vec::new(),
        });
    };
    Some(Wants {
        led: Led::Ordered,
        by: Vec::new(),
        ordered,
        items: Vec::new(),
        sorted: Vec::new(),
    })
}

/// The strand a declared B-tree gives what a step wants: `by` the columns it leads with in any order
/// among themselves, then `ordered` in turn, each ascending, and holding each of `needs`.
pub(super) fn led_by(
    table: &Table,
    by: &[usize],
    ordered: &[usize],
    needs: &[usize],
) -> Option<usize> {
    let lead = by.len() + ordered.len();
    if lead == 0 {
        return None;
    }
    let fits = |o: &Order| -> bool {
        o.method == Method::Btree
            && o.predicate.is_none()
            && o.levels.len() >= lead
            && (0..lead).all(|i| {
                !o.desc[i] && !o.nulls_first[i] && !table.columns[o.levels[i].column()].collated()
            })
            && o.levels[..by.len()].iter().all(|l| match l {
                Level::Column(c) => by.contains(c),
                _ => false,
            })
            && (0..by.len()).all(|i| (0..i).all(|j| o.levels[i] != o.levels[j]))
            && o.levels[by.len()..lead]
                .iter()
                .zip(ordered)
                .all(|(l, &c)| *l == Level::Column(c))
            && needs.iter().all(|&c| o.holds(c))
    };
    (0..table.orders.len()).find(|&i| fits(&table.orders[i]))
}

/// Whether a SELECT over one table sorts as one of the table's declared B-trees read backward: each
/// key a column of the table, in a level's turn, each direction and NULLs' place every one the
/// opposite of the level's, as 18.6's plan reads such an index backward for it.
pub(super) fn backward(q: &Query, table: &Table) -> bool {
    table.orders.iter().any(|o| backward_on(q, table, o))
}

/// Whether a SELECT over one table sorts as its order `o` read backward, as `backward` reads it.
pub(super) fn backward_on(q: &Query, table: &Table, o: &Order) -> bool {
    sorted_on(q, table, o, true)
}

/// Whether a SELECT over one table sorts as its order `o` reads, each key a level's column in its
/// turn, its direction and NULLs' place the level's.
pub(super) fn forward_on(q: &Query, table: &Table, o: &Order) -> bool {
    sorted_on(q, table, o, false)
}

/// Whether a SELECT over one table sorts as its order `o` read forward, or backward.
fn sorted_on(q: &Query, table: &Table, o: &Order, backward: bool) -> bool {
    let SetExpr::Select(s) = q.body.as_ref() else {
        return false;
    };
    if q.with.is_some() || s.from.len() != 1 || !s.from[0].joins.is_empty() {
        return false;
    }
    let Some(OrderByKind::Expressions(os)) = q.order_by.as_ref().map(|o| &o.kind) else {
        return false;
    };
    // An ordinal, or a name an item takes as its alias, reads that item.
    let keys: Option<Vec<(usize, bool, bool)>> = os
        .iter()
        .map(|by| {
            let (_, n) = super::pipeline::column_of(sorted_item(s, &by.expr)?)?;
            let c = table.columns.iter().position(|c| c.name == n)?;
            let desc = super::ordering::descends(&by.options);
            Some((c, desc, by.options.nulls_first.unwrap_or(desc)))
        })
        .collect();
    let Some(keys) = keys.filter(|k| !k.is_empty()) else {
        return false;
    };
    o.method == Method::Btree
        && o.predicate.is_none()
        && o.levels.len() >= keys.len()
        && keys.iter().enumerate().all(|(i, &(c, desc, first))| {
            o.levels[i] == Level::Column(c)
                && (desc != o.desc[i]) == backward
                && (first != o.nulls_first[i]) == backward
                && !table.columns[c].collated()
        })
}

/// The rows a query's LIMIT and OFFSET, numbers both, let it read; none where it has no LIMIT.
pub(super) fn first_rows(q: &Query) -> Option<u64> {
    let number = |e: &Expr| match e {
        Expr::Value(v) => match &v.value {
            sqlparser::ast::Value::Number(n, _) => n.parse::<u64>().ok(),
            _ => None,
        },
        _ => None,
    };
    match &q.limit_clause {
        Some(sqlparser::ast::LimitClause::LimitOffset {
            limit: Some(l),
            offset,
            limit_by,
        }) if limit_by.is_empty() => {
            let skip = match offset {
                Some(o) => number(&o.value)?,
                None => 0,
            };
            number(l)?.checked_add(skip)
        }
        _ => None,
    }
}

/// Another order than `own` a SELECT over one table sorts as read backward (`backward_on`), its
/// levels ascending with NULLs last as a block's rows are sorted along it, and holding each of
/// `stored`: the order, and the places among `stored` of the levels its ORDER BY reads.
pub(super) fn backward_along(
    q: &Query,
    table: &Table,
    own: &Order,
    stored: &[usize],
) -> Option<(usize, Vec<usize>, Led)> {
    let Some(OrderByKind::Expressions(os)) = q.order_by.as_ref().map(|o| &o.kind) else {
        return None;
    };
    let oi = (0..table.orders.len()).find(|&i| {
        let o = &table.orders[i];
        o.name != own.name
            && backward_on(q, table, o)
            && (0..os.len()).all(|i| !o.desc[i] && !o.nulls_first[i])
            && stored.iter().all(|&c| o.holds(c))
    })?;
    let at = table.orders[oi].levels[..os.len()]
        .iter()
        .map(|l| stored.iter().position(|&c| *l == Level::Column(c)))
        .collect::<Option<Vec<usize>>>()?;
    Some((oi, at, Led::Ordered))
}

/// Whether a SELECT over one table has its windows' rows come in the order the windows read them
/// with no sort, as 18.6's plan reads the table beneath its WindowAgg: every window sharing one
/// PARTITION BY and ORDER BY, its keys (each PARTITION BY key ascending) the columns of one of the
/// table's B-trees in its levels' turn, a key a column gives before it dropped, read forward or
/// backward; windows that order nothing take the query's ORDER BY, and with none the rows come as
/// the FROM gives them. An ORDER BY of the query beside windows that order their rows is theirs
/// alone where they partition by nothing, and leads their keys where they partition.
pub(super) fn gives_windows(q: &Query, table: &Table) -> bool {
    let SetExpr::Select(s) = q.body.as_ref() else {
        return false;
    };
    if q.with.is_some() || s.from.len() != 1 || !s.from[0].joins.is_empty() {
        return false;
    }
    let mut specs = Vec::new();
    for item in &s.projection {
        let e = match item {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => e,
            _ => continue,
        };
        match e {
            Expr::Function(f) if f.over.is_some() => match &f.over {
                Some(WindowType::WindowSpec(spec)) if spec.window_name.is_none() => specs.push(spec),
                _ => return false,
            },
            e if e.to_string().to_uppercase().contains(" OVER ") => return false,
            _ => {}
        }
    }
    // The windows share one PARTITION BY and ORDER BY, or have neither.
    let bare = |s: &sqlparser::ast::WindowSpec| s.partition_by.is_empty() && s.order_by.is_empty();
    let Some(&first) = specs.iter().find(|s| !bare(s)).or(specs.first()) else {
        return false;
    };
    let parts = |s: &sqlparser::ast::WindowSpec| -> Vec<String> {
        s.partition_by.iter().map(|e| e.to_string()).collect()
    };
    let orders = |os: &[OrderByExpr]| -> Vec<String> { os.iter().map(|o| o.to_string()).collect() };
    if specs.iter().any(|s| {
        !bare(s) && (parts(s) != parts(first) || orders(&s.order_by) != orders(&first.order_by))
    }) {
        return false;
    }
    let query: &[OrderByExpr] = match q.order_by.as_ref().map(|o| &o.kind) {
        None => &[],
        Some(OrderByKind::Expressions(os)) => os,
        Some(_) => return false,
    };
    let ordered = !first.partition_by.is_empty() || !first.order_by.is_empty();
    if ordered
        && !query.is_empty()
        && first.partition_by.is_empty()
        && orders(query) != orders(&first.order_by)
    {
        return false;
    }
    // A name an item takes as its alias reads that item, not the column.
    let aliased = |n: &str| {
        s.projection.iter().any(|i| match i {
            SelectItem::ExprWithAlias { alias, .. } => crate::catalog::ident(alias) == n,
            _ => false,
        })
    };
    let column = |e: &Expr| -> Option<usize> {
        let (_, n) = super::pipeline::column_of(e)?;
        if aliased(&n) {
            return None;
        }
        table.columns.iter().position(|c| c.name == n)
    };
    let key = |o: &OrderByExpr| -> Option<(usize, bool, bool)> {
        let desc = super::ordering::descends(&o.options);
        Some((column(&o.expr)?, desc, o.options.nulls_first.unwrap_or(desc)))
    };
    let keys: Option<Vec<(usize, bool, bool)>> = match ordered {
        true => first
            .partition_by
            .iter()
            .map(|e| Some((column(e)?, false, false)))
            .chain(first.order_by.iter().map(key))
            .collect(),
        false => query.iter().map(key).collect(),
    };
    let Some(mut keys) = keys else {
        return false;
    };
    // A key a column already gives before it orders nothing more, as 18.6's pathkeys drop it.
    let mut seen = Vec::new();
    keys.retain(|&(c, _, _)| match seen.contains(&c) {
        true => false,
        false => {
            seen.push(c);
            true
        }
    });
    // Beside windows that partition, the query's ORDER BY is theirs where it leads their keys.
    if ordered && !first.partition_by.is_empty() && !query.is_empty() {
        let Some(mut asked) = query.iter().map(key).collect::<Option<Vec<_>>>() else {
            return false;
        };
        let mut seen = Vec::new();
        asked.retain(|&(c, _, _)| match seen.contains(&c) {
            true => false,
            false => {
                seen.push(c);
                true
            }
        });
        if asked.len() > keys.len() || asked[..] != keys[..asked.len()] {
            return false;
        }
    }
    keys.is_empty()
        || table.orders.iter().any(|o| {
            o.method == Method::Btree
                && o.predicate.is_none()
                && o.levels.len() >= keys.len()
                && [false, true].into_iter().any(|back| {
                    keys.iter().enumerate().all(|(i, &(c, desc, first))| {
                        o.levels[i] == Level::Column(c)
                            && (desc != o.desc[i]) == back
                            && (first != o.nulls_first[i]) == back
                            && !table.columns[c].collated()
                    })
                })
        })
}

/// The strand a question on one table may read along, the places among the columns the table stores
/// of the columns its levels lead with, and what its rows coming so do for it.
/// For a DISTINCT, the B-tree whose leading levels lie most among its columns of `table`, each
/// ascending with its NULLs last and of no collation, holding every column of `needs`, the table's
/// own order first among equals; with those levels' columns and the run's items, a bit each. `mine`
/// is each of its columns with its place among the items. None where no order leads with one.
pub(super) fn led_in_runs(
    table: &Table,
    mine: &[(usize, usize)],
    needs: &[usize],
    sorted: Option<usize>,
) -> Option<(usize, Vec<usize>, u64)> {
    let mine: Vec<(usize, usize)> = mine
        .iter()
        .copied()
        .filter(|&(c, _)| !crate::catalog::is_system(c))
        .collect();
    let lead = |o: &Order| -> usize {
        let mut seen: Vec<usize> = Vec::new();
        for (i, l) in o.levels.iter().enumerate() {
            let Level::Column(c) = *l else { break };
            if !mine.iter().any(|m| m.0 == c)
                || seen.contains(&c)
                || o.desc[i]
                || o.nulls_first[i]
                || table.columns[c].collated()
            {
                break;
            }
            seen.push(c);
        }
        seen.len()
    };
    let usable = |o: &Order| {
        o.method == Method::Btree && o.predicate.is_none() && needs.iter().all(|&c| o.holds(c))
    };
    let o = (0..table.orders.len())
        .filter(|&o| usable(&table.orders[o]))
        .max_by_key(|&o| {
            let o = &table.orders[o];
            let sorts = lead(o) > 0 && sorted.is_some_and(|c| o.levels[0] == Level::Column(c));
            (sorts, lead(o), o.table_order)
        })
        .filter(|&o| lead(&table.orders[o]) > 0)?;
    let k = lead(&table.orders[o]);
    let levels: Vec<usize> = table.orders[o].levels[..k].iter().map(|l| l.column()).collect();
    let items = mine
        .iter()
        .filter(|(c, _)| levels.contains(c))
        .fold(0u64, |m, &(_, i)| m | 1 << i);
    Some((o, levels, items))
}

pub(super) fn of_step(
    q: &Query,
    table: &Table,
    stored: &[usize],
) -> Option<(usize, Vec<usize>, Led)> {
    if q.with.is_some() {
        return None;
    }
    let w = wants(q)?;
    let SetExpr::Select(s) = q.body.as_ref() else {
        return None;
    };
    if !s.from[0].joins.is_empty() {
        return None;
    }
    let column = |e: &&Expr| -> Option<usize> {
        let (_, n) = super::pipeline::column_of(e)?;
        table.columns.iter().position(|c| c.name == n)
    };
    // A DISTINCT along the order whose leading levels lie most among its columns.
    if let Led::Runs(_) = w.led {
        let mine: Vec<(usize, usize)> = w
            .by
            .iter()
            .zip(&w.items)
            .filter_map(|(e, &i)| column(e).map(|c| (c, i)))
            .collect();
        // The order an ORDER BY leading with one of its columns sorts by first, as 18.6 reads it.
        let sorted = match q.order_by.as_ref().map(|o| &o.kind) {
            Some(OrderByKind::Expressions(os)) => ascending(&os[..os.len().min(1)])
                .and_then(|e| e.first().and_then(column)),
            _ => None,
        };
        let (oi, levels, items) = led_in_runs(table, &mine, stored, sorted)?;
        let at = levels
            .iter()
            .map(|c| stored.iter().position(|x| x == c))
            .collect::<Option<Vec<usize>>>()?;
        return Some((oi, at, Led::Runs(items)));
    }
    let by: Vec<usize> = w.by.iter().map(column).collect::<Option<_>>()?;
    let by = match w.led {
        Led::Groups(_) | Led::GroupsBack(_) | Led::GroupsPart(..) => decided(table, &by),
        _ => by,
    };
    let ordered: Vec<usize> = w.ordered.iter().map(column).collect::<Option<_>>()?;
    let Some(oi) = led_by(table, &by, &ordered, stored) else {
        // Groups under a LIMIT whose ORDER BY's first items, GROUP BY columns each, are an order's
        // leading levels where no order leads with all of its GROUP BY: read along it in runs.
        let back = match w.led {
            Led::GroupsBack(_) => true,
            Led::GroupsPart(_, back, _) => back,
            _ => return None,
        };
        let firsts: Vec<usize> =
            w.sorted.iter().map_while(column).take_while(|c| by.contains(c)).collect();
        let (k, oi) = (1..=firsts.len())
            .rev()
            .find_map(|k| led_by(table, &[], &firsts[..k], stored).map(|o| (k, o)))?;
        let at = table.orders[oi].levels[..k]
            .iter()
            .map(|l| stored.iter().position(|&c| *l == Level::Column(c)))
            .collect::<Option<Vec<usize>>>()?;
        return Some((oi, at, Led::GroupsIn(k, back)));
    };
    let lead = by.len() + ordered.len();
    let at = table.orders[oi].levels[..lead]
        .iter()
        .map(|l| stored.iter().position(|&c| *l == Level::Column(c)))
        .collect::<Option<Vec<usize>>>()?;
    // Groups that come in the order its ORDER BY asks, each of its items the order's level in turn;
    // or its first items alone, the rest sorted a run of them at a time.
    let in_turn = w
        .sorted
        .iter()
        .enumerate()
        .take_while(|(i, e)| {
            *i < by.len()
                && column(e).is_some_and(|c| table.orders[oi].levels[*i] == Level::Column(c))
        })
        .count();
    let given = !w.sorted.is_empty() && in_turn == w.sorted.len().min(by.len());
    let led = match w.led {
        Led::Groups(_) => Led::Groups(given),
        // Read backward only where that gives its ORDER BY; else forward as before, its ORDER BY
        // sorting.
        Led::GroupsBack(true) if !given => Led::Groups(false),
        Led::GroupsBack(false) if !given => return None,
        Led::GroupsPart(_, true, _) if in_turn >= by.len() => Led::GroupsBack(false),
        Led::GroupsPart(_, false, _) if in_turn >= by.len() => Led::Groups(true),
        Led::GroupsPart(_, back, f) if in_turn > 0 => Led::GroupsPart(in_turn, back, f),
        Led::GroupsPart(_, _, true) => Led::Groups(false),
        Led::GroupsPart(..) => return None,
        led => led,
    };
    Some((oi, at, led))
}

/// A GROUP BY's columns less those a unique key among them decides, as 18.6 leaves them out of its
/// grouping: a B-tree's key of columns alone, each NOT NULL or its NULLs not distinct, checked at
/// each statement and admitting every row, its columns fewer than the GROUP BY's; the key of fewest
/// columns.
pub(super) fn decided(table: &Table, by: &[usize]) -> Vec<usize> {
    let mut held = by.to_vec();
    held.sort_unstable();
    held.dedup();
    let key = table
        .orders
        .iter()
        .filter(|o| {
            o.unique
                && o.method == Method::Btree
                && o.predicate.is_none()
                && o.constraint.as_ref().is_none_or(|k| !k.deferrable)
                && !o.levels.is_empty()
                && o.levels.len() < held.len()
                && o.levels.iter().all(|l| match l {
                    Level::Column(c) => {
                        held.contains(c) && (table.columns[*c].not_null || !o.nulls_distinct)
                    }
                    _ => false,
                })
        })
        .min_by_key(|o| o.levels.len());
    match key {
        Some(o) => by
            .iter()
            .filter(|&&c| o.levels.contains(&Level::Column(c)))
            .copied()
            .collect(),
        None => by.to_vec(),
    }
}

impl Snail {
    /// Whether a strand's pages from the file, with what its walk writes, are fewer than another
    /// order's together with the sort the strand saves: `own` where the round reads along it else, or
    /// the order of fewest pages. What fits the round's room costs no page; past it, the rows past
    /// what it holds are written and read back, priced from the rows the counts give the question:
    /// a sort's at the bytes it holds a row at, a nearest walk's at a whole row each.
    pub(super) fn strand_wins(
        &self,
        q: &super::question::Question,
        table: &Table,
        strand: usize,
        own: Option<&str>,
    ) -> Result<bool> {
        self.strand_wins_for(q, table, strand, own, None)
    }

    /// Whether a strand wins as `strand_wins` prices it, where it is read no further than `first`
    /// rows: its pages for those rows alone, at least one.
    pub(super) fn strand_wins_for(
        &self,
        q: &super::question::Question,
        table: &Table,
        strand: usize,
        own: Option<&str>,
        first: Option<u64>,
    ) -> Result<bool> {
        if table.orders[strand].table_order {
            return Ok(true);
        }
        let (want, _): (Want, _) = self.want_of(q);
        let along = self.part(&want, own)?;
        if table.orders[along.plan.walk.order].name == table.orders[strand].name {
            return Ok(true);
        }
        let by = self.part(&want, Some(&table.orders[strand].name))?;
        let from_file = |p: &Part| p.plan.column_pages - p.plan.held;
        let width: u64 = want
            .columns
            .iter()
            .map(|&c| held_width(table.columns[c].ty))
            .sum();
        let room = self.reader.room().sizes().bytes;
        let rows = along.rows.1;
        let past = |held: u64| {
            2 * (rows.saturating_sub(room / held.max(1)) * width).div_ceil(PAGE as u64)
        };
        let sort = past(super::pipeline::sort_held_bytes(width, width));
        let walk = match table.orders[strand].method {
            Method::Gist | Method::Spgist => super::nearest::walk_spill_pages(rows, room, width),
            _ => 0,
        };
        let by = match first {
            Some(k) if rows > 0 => (from_file(&by) * k.min(rows)).div_ceil(rows).max(1),
            _ => from_file(&by),
        };
        Ok(by + walk < from_file(&along) + sort)
    }
}
