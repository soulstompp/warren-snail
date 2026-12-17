//! pg_settings' values carried through the steps that only hand them on (a derived table, a view, a
//! WITH query, a UNION ALL arm, a join's side), each step that uses one reading it through its
//! refusal by its row's name: a server's own setting refused only where a statement uses its value.

use super::settings::{CARRY, VALUE};
use crate::catalog::{ident, object_name};
use sqlparser::ast::{
    Expr, Function, FunctionArg, FunctionArgExpr, FunctionArguments, GroupByExpr, Ident,
    ObjectName, Query, SelectItem, SetExpr, TableFactor, VisitMut, VisitorMut,
};
use std::collections::HashMap;
use std::ops::ControlFlow;

/// A step as `carried` reads it.
pub(crate) struct Carrier<'a> {
    pub(crate) name: &'a str,
    pub(crate) query: &'a mut Query,
    /// The names an alias gives its columns.
    pub(crate) renames: &'a [String],
    /// Where it is a set operation: whether every operation is UNION ALL, and its arms' steps.
    pub(crate) arms: Option<(bool, Vec<String>)>,
    /// Whether it reads what its question does not hold: a function in its FROM, a LATERAL item, a
    /// join named by an alias.
    pub(crate) beside: bool,
}

/// A column a step carries: its place, its row's name's place, and pg_settings' column it holds.
#[derive(Clone)]
struct Held {
    at: usize,
    name: usize,
    column: String,
}

/// A name as written in quotes.
pub(crate) fn named(n: &str) -> ObjectName {
    ObjectName::from(vec![Ident::with_quote('"', n)])
}

fn parts(e: &Expr) -> Option<Vec<String>> {
    match e {
        Expr::Identifier(i) => Some(vec![ident(i)]),
        Expr::CompoundIdentifier(p) => Some(p.iter().map(ident).collect()),
        Expr::Nested(x) => parts(x),
        _ => None,
    }
}

/// Whether two expressions name one column: alike, or one bare and the other after a name.
pub(crate) fn same_column(a: &Expr, b: &Expr) -> bool {
    match (parts(a), parts(b)) {
        (Some(a), Some(b)) => {
            a == b || (a.len() == 1 && b.last() == a.last()) || (b.len() == 1 && a.last() == b.last())
        }
        _ => false,
    }
}

fn args(f: &Function) -> Vec<&Expr> {
    match &f.args {
        FunctionArguments::List(l) => l
            .args
            .iter()
            .filter_map(|a| match a {
                FunctionArg::Unnamed(FunctionArgExpr::Expr(x)) => Some(x),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn item_expr(i: &SelectItem) -> Option<&Expr> {
    match i {
        SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => Some(e),
        _ => None,
    }
}

/// Its output columns' names, where its select list names them.
fn outputs(q: &Query, renames: &[String]) -> Option<Vec<String>> {
    let SetExpr::Select(s) = q.body.as_ref() else {
        return None;
    };
    let mut out = Vec::new();
    for (i, item) in s.projection.iter().enumerate() {
        let own = match item {
            SelectItem::ExprWithAlias { alias, .. } => ident(alias),
            SelectItem::UnnamedExpr(e) => parts(e).and_then(|p| p.last().cloned()).unwrap_or_default(),
            _ => return None,
        };
        out.push(renames.get(i).cloned().unwrap_or(own));
    }
    Some(out)
}

/// Its output columns' names, a VALUES' among them, `column1` on where nothing renames them.
fn columns_of(q: &Query, renames: &[String]) -> Option<Vec<String>> {
    match q.body.as_ref() {
        SetExpr::Values(v) => Some(
            (0..v.rows.first()?.content.len())
                .map(|i| renames.get(i).cloned().unwrap_or_else(|| format!("column{}", i + 1)))
                .collect(),
        ),
        _ => outputs(q, renames),
    }
}

/// The columns its select list carries.
fn held(q: &Query) -> Vec<Held> {
    let SetExpr::Select(s) = q.body.as_ref() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (at, item) in s.projection.iter().enumerate() {
        let Some(Expr::Function(f)) = item_expr(item) else {
            continue;
        };
        if object_name(&f.name) != CARRY {
            continue;
        }
        let a = args(f);
        let (Some(n), Some(Expr::Value(v))) = (a.first(), a.get(1)) else {
            continue;
        };
        let sqlparser::ast::Value::SingleQuotedString(column) = &v.value else {
            continue;
        };
        let name = s
            .projection
            .iter()
            .position(|j| item_expr(j).is_some_and(|e| same_column(e, n)));
        if let Some(name) = name {
            out.push(Held {
                at,
                name,
                column: column.clone(),
            });
        }
    }
    out
}

/// Its carried values read through their refusal where it stands.
fn uncarry(q: &mut Query) {
    if let SetExpr::Select(s) = q.body.as_mut() {
        for item in &mut s.projection {
            if let SelectItem::UnnamedExpr(Expr::Function(f))
            | SelectItem::ExprWithAlias {
                expr: Expr::Function(f),
                ..
            } = item
            {
                if object_name(&f.name) == CARRY {
                    f.name = named(VALUE);
                }
            }
        }
    }
}

/// `function(by.name, 'column', e)`.
fn call(function: &str, by: &str, name: &str, column: &str, e: &Expr) -> Option<Expr> {
    let text = format!(
        "SELECT \"{function}\"({}.{}, '{column}', {e})",
        super::relations::quote(by),
        super::relations::quote(name)
    );
    let parsed = super::image::parse_sql(&text).ok()?;
    let [sqlparser::ast::Statement::Query(q)] = parsed.as_slice() else {
        return None;
    };
    let SetExpr::Select(s) = q.body.as_ref() else {
        return None;
    };
    item_expr(s.projection.first()?).cloned()
}

fn grouped(s: &sqlparser::ast::Select) -> bool {
    s.distinct.is_some()
        || s.having.is_some()
        || !matches!(&s.group_by, GroupByExpr::Expressions(g, _) if g.is_empty())
}

/// A relation its FROM reads at its own level that carries: the name it goes by, and per carried
/// column its name, its row's name's column and pg_settings' column.
struct Read {
    by: String,
    step: String,
    columns: Vec<(String, String, String)>,
}

impl Read {
    /// The carried column an expression names, and its row's name's column.
    fn of(&self, e: &Expr, alone: bool) -> Option<(&str, &str)> {
        let p = parts(e)?;
        let c = match p.as_slice() {
            [r, c] if *r == self.by => c,
            [c] if alone => c,
            _ => return None,
        };
        self.columns
            .iter()
            .find(|(n, ..)| n == c)
            .map(|(_, name, column)| (name.as_str(), column.as_str()))
    }
}

/// Each use of a carried column read through its refusal.
struct Wrap<'r> {
    reads: &'r [Read],
    alone: bool,
    /// The output names an ORDER BY's bare name reads.
    outputs: &'r [String],
    inside: usize,
}

impl VisitorMut for Wrap<'_> {
    type Break = ();

    fn pre_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
        if let Expr::Function(f) = e {
            if super::sysviews::read_through(f) {
                self.inside += 1;
            }
        }
        ControlFlow::Continue(())
    }

    fn post_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
        if let Expr::Function(f) = e {
            if super::sysviews::read_through(f) {
                self.inside -= 1;
                return ControlFlow::Continue(());
            }
        }
        if self.inside > 0 {
            return ControlFlow::Continue(());
        }
        if let Expr::Identifier(i) = e {
            if self.outputs.contains(&ident(i)) {
                return ControlFlow::Continue(());
            }
        }
        for r in self.reads {
            if let Some((name, column)) = r.of(e, self.alone) {
                if let Some(x) = call(VALUE, &r.by, name, column, e) {
                    *e = x;
                }
                break;
            }
        }
        ControlFlow::Continue(())
    }
}

/// The steps a question makes, in their order: a step reading a carried column carries it on where
/// its select list hands it on alone beside its row's name, neither grouping nor dropping a
/// duplicate, and is no question's last; any other use reads it through its refusal. A set
/// operation carries a column its UNION ALL arms carry with their names in one place. Where a step
/// is read other than as a relation of a FROM's own level, or as a whole row or a star, or by a bare
/// name another relation could give, it reads its values through their refusal itself.
pub(crate) fn carried(steps: &mut [Carrier<'_>], opaque: bool) {
    if opaque {
        steps.iter_mut().for_each(|s| uncarry(s.query));
        return;
    }
    let place: HashMap<String, usize> = steps
        .iter()
        .enumerate()
        .map(|(i, s)| (s.name.to_string(), i))
        .collect();
    let mut carrying: HashMap<String, (Vec<String>, Vec<Held>)> = HashMap::new();
    // Each step's columns by its name, as a star over it reads them.
    let known: HashMap<String, Vec<String>> = steps
        .iter()
        .filter_map(|s| Some((s.name.to_string(), columns_of(s.query, s.renames)?)))
        .collect();
    for i in 0..steps.len() {
        if let Some((all, arms)) = steps[i].arms.clone() {
            let mut held: Vec<Held> = Vec::new();
            let mut alike = all;
            for h in arms.iter().filter_map(|a| carrying.get(a)).flat_map(|c| &c.1) {
                match held.iter().find(|x| x.at == h.at) {
                    Some(x) if x.name != h.name => alike = false,
                    Some(_) => {}
                    None => held.push(h.clone()),
                }
            }
            let first = arms.first().and_then(|a| place.get(a));
            let names = first.and_then(|&j| outputs(steps[j].query, steps[i].renames));
            match (alike, names) {
                (true, Some(names)) if !held.is_empty() && !steps[i].name.is_empty() => {
                    carrying.insert(steps[i].name.to_string(), (names, held));
                }
                _ => {
                    for a in &arms {
                        if let (Some(&j), Some(_)) = (place.get(a), carrying.remove(a)) {
                            uncarry(steps[j].query);
                        }
                    }
                }
            }
            continue;
        }
        starred(steps[i].query, &carrying, &known);
        let (reads, dropped, alone) = {
            let step = &steps[i];
            let mut dropped: Vec<String> = Vec::new();
            let mut reads: Vec<Read> = Vec::new();
            let mut factors = 0;
            let mut nested = false;
            if let SetExpr::Select(s) = step.query.body.as_ref() {
                for t in &s.from {
                    for f in std::iter::once(&t.relation).chain(t.joins.iter().map(|j| &j.relation)) {
                        factors += 1;
                        let TableFactor::Table {
                            name,
                            alias,
                            args: None,
                            ..
                        } = f
                        else {
                            continue;
                        };
                        let n = object_name(name);
                        let Some((names, held)) = carrying.get(&n) else {
                            continue;
                        };
                        let by = alias.as_ref().map_or_else(|| n.clone(), |a| ident(&a.name));
                        let columns = held
                            .iter()
                            .filter_map(|h| {
                                Some((
                                    names.get(h.at)?.clone(),
                                    names.get(h.name)?.clone(),
                                    h.column.clone(),
                                ))
                            })
                            .collect();
                        reads.push(Read { by, step: n, columns });
                    }
                }
            }
            // A carried step named anywhere but at the FROM's own level.
            let mut times: HashMap<String, usize> = HashMap::new();
            let _ = sqlparser::ast::visit_relations(&*step.query, |r| {
                *times.entry(object_name(r)).or_default() += 1;
                ControlFlow::<()>::Continue(())
            });
            for (n, t) in &times {
                if carrying.contains_key(n) && *t > reads.iter().filter(|r| r.step == *n).count() {
                    dropped.push(n.clone());
                }
            }
            let _ = sqlparser::ast::visit_expressions(&*step.query, |e| {
                nested |= matches!(
                    e,
                    Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. }
                );
                ControlFlow::<()>::Continue(())
            });
            let alone = factors == 1 && !nested;
            let star = |r: &Read| {
                let SetExpr::Select(s) = step.query.body.as_ref() else {
                    return true;
                };
                s.projection.iter().any(|i| match i {
                    SelectItem::Wildcard(_) => true,
                    // Another relation's own star reads none of this one's columns.
                    SelectItem::QualifiedWildcard(
                        sqlparser::ast::SelectItemQualifiedWildcardKind::ObjectName(n),
                        _,
                    ) => object_name(n) == r.by,
                    SelectItem::QualifiedWildcard(_, _) => true,
                    _ => false,
                }) || {
                    let mut whole = false;
                    let _ = sqlparser::ast::visit_expressions(&*step.query, |e| {
                        whole |= match e {
                            Expr::Identifier(x) => {
                                ident(x) == r.by
                                    || (!alone && r.columns.iter().any(|(c, ..)| *c == ident(x)))
                            }
                            Expr::QualifiedWildcard(..) => true,
                            _ => false,
                        };
                        ControlFlow::<()>::Continue(())
                    });
                    whole
                }
            };
            for r in &reads {
                if step.beside || !matches!(step.query.body.as_ref(), SetExpr::Select(_)) || star(r) {
                    dropped.push(r.step.clone());
                }
            }
            (reads, dropped, alone)
        };
        for n in &dropped {
            if let (Some(&j), Some(_)) = (place.get(n), carrying.remove(n)) {
                uncarry(steps[j].query);
            }
        }
        let reads: Vec<Read> = reads.into_iter().filter(|r| !dropped.contains(&r.step)).collect();
        let step = &mut steps[i];
        let last = step.name.is_empty();
        if last {
            uncarry(step.query);
        }
        if reads.is_empty() && last {
            continue;
        }
        let SetExpr::Select(s) = step.query.body.as_mut() else {
            continue;
        };
        // Its items handing a carried column on alone, beside its row's name.
        if !last && !grouped(s) {
            let exprs: Vec<Expr> = s.projection.iter().filter_map(item_expr).cloned().collect();
            for item in &mut s.projection {
                let Some(e) = item_expr(item).cloned() else {
                    continue;
                };
                let Some((r, (name, column))) =
                    reads.iter().find_map(|r| r.of(&e, alone).map(|x| (r, x)))
                else {
                    continue;
                };
                let named = exprs
                    .iter()
                    .any(|x| r.of(x, alone).is_none() && parts(x).is_some_and(|p| {
                        p.last().map(String::as_str) == Some(name)
                            && (p.len() == 1 && alone || p.first() == Some(&r.by))
                    }));
                if !named {
                    continue;
                }
                let Some(x) = call(CARRY, &r.by, name, column, &e) else {
                    continue;
                };
                *item = match item {
                    SelectItem::ExprWithAlias { alias, .. } => SelectItem::ExprWithAlias {
                        expr: x,
                        alias: alias.clone(),
                    },
                    _ => SelectItem::ExprWithAlias {
                        expr: x,
                        alias: Ident::new(parts(&e).and_then(|p| p.last().cloned()).unwrap_or_default()),
                    },
                };
            }
        }
        let outputs = outputs(step.query, &[]).unwrap_or_default();
        let mut wrap = Wrap {
            reads: &reads,
            alone,
            outputs: &[],
            inside: 0,
        };
        if let SetExpr::Select(s) = step.query.body.as_mut() {
            let _ = s.visit(&mut wrap);
        }
        wrap.outputs = &outputs;
        let _ = step.query.order_by.visit(&mut wrap);
        let held = held(step.query);
        if !last && !held.is_empty() {
            match outputs_of(step) {
                Some(names) => {
                    carrying.insert(step.name.to_string(), (names, held));
                }
                None => uncarry(step.query),
            }
        }
    }
}

/// A star over a relation that carries written as its columns, each named through the relation:
/// a star where it is the FROM's one relation, or the relation's own star; a star over several,
/// one of which carries, written as each relation's own star in their order, where each has a name
/// and no join merges their columns; a star over joins that merge columns by USING or NATURAL, as
/// `merged_star` writes it out.
fn starred(
    q: &mut Query,
    carrying: &HashMap<String, (Vec<String>, Vec<Held>)>,
    known: &HashMap<String, Vec<String>>,
) {
    let SetExpr::Select(s) = q.body.as_mut() else {
        return;
    };
    let mut relations: Vec<(String, &Vec<String>)> = Vec::new();
    for t in &s.from {
        for f in std::iter::once(&t.relation).chain(t.joins.iter().map(|j| &j.relation)) {
            if let TableFactor::Table {
                name,
                alias,
                args: None,
                ..
            } = f
            {
                let n = object_name(name);
                let Some((names, _)) = carrying.get(&n) else {
                    continue;
                };
                if alias.as_ref().is_some_and(|a| !a.columns.is_empty())
                    || names.iter().enumerate().any(|(i, c)| names[..i].contains(c))
                {
                    continue;
                }
                let by = alias.as_ref().map_or(n, |a| ident(&a.name));
                relations.push((by, names));
            }
        }
    }
    let one = s.from.len() == 1 && s.from[0].joins.is_empty();
    // Each relation of the FROM by its name, in order, where every one has one and no USING or
    // NATURAL merges two.
    let mut named: Option<Vec<String>> = Some(Vec::new());
    let mut merging = false;
    for t in &s.from {
        for f in std::iter::once(&t.relation).chain(t.joins.iter().map(|j| &j.relation)) {
            let by = match f {
                TableFactor::Table { name, alias, .. } => Some(alias.as_ref().map_or_else(
                    || {
                        let n = object_name(name);
                        n.rsplit('.').next().unwrap_or(&n).to_string()
                    },
                    |a| ident(&a.name),
                )),
                TableFactor::Derived { alias: Some(a), .. }
                | TableFactor::Function { alias: Some(a), .. }
                | TableFactor::UNNEST { alias: Some(a), .. } => Some(ident(&a.name)),
                _ => None,
            };
            match (by, named.as_mut()) {
                (Some(by), Some(n)) => n.push(by),
                _ => named = None,
            }
        }
        let merged = t.joins.iter().any(|j| {
            use sqlparser::ast::{JoinConstraint as C, JoinOperator as O};
            match &j.join_operator {
                O::Join(c) | O::Inner(c) | O::Left(c) | O::LeftOuter(c) | O::CrossJoin(c)
                | O::Right(c) | O::RightOuter(c) | O::FullOuter(c) => {
                    matches!(c, C::Using(_) | C::Natural)
                }
                _ => true,
            }
        });
        if merged {
            named = None;
            merging = true;
        }
    }
    // Where a join merges columns, a star written out as 18.6 writes it.
    let merged = match merging && !relations.is_empty() {
        true => merged_star(s, &relations, known),
        false => None,
    };
    let several = named.filter(|n| {
        !one && relations.iter().any(|(by, _)| n.contains(by))
            && n.iter().enumerate().all(|(i, by)| !n[..i].contains(by))
    });
    let plain = |o: &sqlparser::ast::WildcardAdditionalOptions| {
        o.opt_ilike.is_none()
            && o.opt_exclude.is_none()
            && o.opt_except.is_none()
            && o.opt_replace.is_none()
            && o.opt_rename.is_none()
            && o.opt_alias.is_none()
    };
    let mut items = Vec::new();
    for item in std::mem::take(&mut s.projection) {
        let of = match &item {
            SelectItem::Wildcard(o) if plain(o) && merged.is_some() => {
                items.extend(merged.iter().flatten().cloned());
                continue;
            }
            SelectItem::Wildcard(o) if plain(o) && several.is_some() => {
                for by in several.iter().flatten() {
                    match relations.iter().find(|(r, _)| r == by) {
                        Some((by, names)) => items.extend(names.iter().map(|c| {
                            SelectItem::UnnamedExpr(Expr::CompoundIdentifier(vec![
                                Ident::with_quote('"', by.as_str()),
                                Ident::with_quote('"', c.as_str()),
                            ]))
                        })),
                        None => items.push(SelectItem::QualifiedWildcard(
                            sqlparser::ast::SelectItemQualifiedWildcardKind::ObjectName(ObjectName::from(
                                vec![Ident::with_quote('"', by.as_str())],
                            )),
                            Default::default(),
                        )),
                    }
                }
                continue;
            }
            SelectItem::Wildcard(o) if one && plain(o) => relations.first(),
            SelectItem::QualifiedWildcard(
                sqlparser::ast::SelectItemQualifiedWildcardKind::ObjectName(n),
                o,
            ) if plain(o) => relations.iter().find(|(by, _)| *by == object_name(n)),
            _ => None,
        };
        match of {
            Some((by, names)) => items.extend(names.iter().map(|c| {
                SelectItem::UnnamedExpr(Expr::CompoundIdentifier(vec![
                    Ident::with_quote('"', by.as_str()),
                    Ident::with_quote('"', c.as_str()),
                ]))
            })),
            None => items.push(item),
        }
    }
    s.projection = items;
}


/// A star over a FROM whose joins merge columns by USING or NATURAL, written out as 18.6 writes it:
/// each join's merged columns first (a FULL join's the first of its two sides not NULL), then the rest
/// of each side's in order, a relation whose columns are not known by its star; none where no join
/// merges or a merged column's side is not known. A step's columns are `known` by its name.
fn merged_star(
    s: &sqlparser::ast::Select,
    relations: &[(String, &Vec<String>)],
    known: &HashMap<String, Vec<String>>,
) -> Option<Vec<SelectItem>> {
    use sqlparser::ast::{JoinConstraint as C, JoinOperator as O};
    enum Col {
        Named(String, Expr),
        Star(String),
    }
    let columns_of = |f: &TableFactor| -> Option<Vec<Col>> {
        let step = match f {
            TableFactor::Table { name, .. } => known.get(&object_name(name)),
            _ => None,
        };
        let (by, listed) = match f {
            TableFactor::Table { name, alias, .. } => (
                alias.as_ref().map_or_else(
                    || {
                        let n = object_name(name);
                        n.rsplit('.').next().unwrap_or(&n).to_string()
                    },
                    |a| ident(&a.name),
                ),
                alias.as_ref().map(|a| &a.columns),
            ),
            TableFactor::Derived { alias: Some(a), .. }
            | TableFactor::Function { alias: Some(a), .. }
            | TableFactor::UNNEST { alias: Some(a), .. } => (ident(&a.name), Some(&a.columns)),
            _ => return None,
        };
        let names: Vec<String> = match relations.iter().find(|(r, _)| *r == by) {
            Some((_, names)) => names.to_vec(),
            None => match listed {
                Some(c) if !c.is_empty() => c.iter().map(|c| ident(&c.name)).collect(),
                _ => match step {
                    Some(names) => names.clone(),
                    None => return Some(vec![Col::Star(by)]),
                },
            },
        };
        Some(
            names
                .into_iter()
                .map(|c| {
                    let e = Expr::CompoundIdentifier(vec![
                        Ident::with_quote('"', by.as_str()),
                        Ident::with_quote('"', c.as_str()),
                    ]);
                    Col::Named(c, e)
                })
                .collect(),
        )
    };
    let named = |cols: &[Col], u: &str| cols.iter().filter(|c| matches!(c, Col::Named(n, _) if n == u)).count();
    let take = |cols: &mut Vec<Col>, u: &str| -> Option<Expr> {
        let at = cols.iter().position(|c| matches!(c, Col::Named(n, _) if n == u))?;
        match cols.remove(at) {
            Col::Named(_, e) => Some(e),
            Col::Star(_) => None,
        }
    };
    let mut all = Vec::new();
    let mut merging = false;
    for t in &s.from {
        let mut cols = columns_of(&t.relation)?;
        for j in &t.joins {
            let mut right = columns_of(&j.relation)?;
            let (c, from_right, full) = match &j.join_operator {
                O::Join(c) | O::Inner(c) | O::Left(c) | O::LeftOuter(c) | O::CrossJoin(c) => (c, false, false),
                O::Right(c) | O::RightOuter(c) => (c, true, false),
                O::FullOuter(c) => (c, false, true),
                _ => return None,
            };
            let using: Vec<String> = match c {
                C::Using(list) => super::spelled::using_list(list).0,
                C::Natural => {
                    if cols.iter().chain(&right).any(|c| matches!(c, Col::Star(_))) {
                        return None;
                    }
                    cols.iter()
                        .filter_map(|c| match c {
                            Col::Named(n, _) if named(&right, n) > 0 => Some(n.clone()),
                            _ => None,
                        })
                        .collect()
                }
                _ => {
                    cols.append(&mut right);
                    continue;
                }
            };
            merging = true;
            let mut merged = Vec::new();
            for u in &using {
                if named(&cols, u) != 1 || named(&right, u) != 1 {
                    return None;
                }
                let l = take(&mut cols, u)?;
                let r = take(&mut right, u)?;
                let e = match (full, from_right) {
                    (true, _) => super::image::parse_expr(&format!("COALESCE({}, {})", super::image::written(&l), super::image::written(&r))).ok()?,
                    (false, true) => r,
                    (false, false) => l,
                };
                merged.push(Col::Named(u.clone(), e));
            }
            merged.append(&mut cols);
            merged.append(&mut right);
            cols = merged;
        }
        all.append(&mut cols);
    }
    merging.then(|| {
        all.into_iter()
            .map(|c| match c {
                Col::Named(_, e @ Expr::CompoundIdentifier(_)) => SelectItem::UnnamedExpr(e),
                Col::Named(n, e) => SelectItem::ExprWithAlias {
                    expr: e,
                    alias: Ident::with_quote('"', n.as_str()),
                },
                Col::Star(by) => SelectItem::QualifiedWildcard(
                    sqlparser::ast::SelectItemQualifiedWildcardKind::ObjectName(ObjectName::from(vec![
                        Ident::with_quote('"', by.as_str()),
                    ])),
                    Default::default(),
                ),
            })
            .collect()
    })
}

fn outputs_of(step: &Carrier<'_>) -> Option<Vec<String>> {
    outputs(step.query, step.renames)
}
