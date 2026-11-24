//! A question reading one table under an alias that renames its columns, asked along an order:
//! asked again with the table's own names, each output keeping the name the question gives it.

use std::collections::HashMap;
use std::ops::ControlFlow;

use sqlparser::ast::{Expr, Ident, OrderBy, OrderByKind, Query, SelectItem, SetExpr, TableFactor};

use crate::catalog::{ident, Catalog};
use crate::Result;

/// The question with its one table's own names put back where its alias renames them, each output
/// named as the question names it; none where it reads anything but one table of the file under
/// such an alias. PostgreSQL's refusals of the names it reads come first.
pub(super) fn named_back(catalog: &Catalog, q: &Query) -> Result<Option<Query>> {
    let SetExpr::Select(s) = q.body.as_ref() else {
        return Ok(None);
    };
    let [t] = s.from.as_slice() else {
        return Ok(None);
    };
    let TableFactor::Table {
        name,
        alias: Some(alias),
        args: None,
        ..
    } = &t.relation
    else {
        return Ok(None);
    };
    if q.with.is_some() || !t.joins.is_empty() || alias.columns.is_empty() {
        return Ok(None);
    }
    let n = crate::catalog::object_name(name);
    let Some(table) = catalog.table_named(&n) else {
        return Ok(None);
    };
    let names = super::view_columns(catalog, q)?;
    let own: Vec<&str> = table.own_columns().iter().map(|c| c.name.as_str()).collect();
    let by = ident(&alias.name);
    let back: HashMap<String, Ident> = alias
        .columns
        .iter()
        .zip(&own)
        .map(|(r, c)| (ident(&r.name), Ident::with_quote('"', *c)))
        .collect();
    let mut out = q.clone();
    let SetExpr::Select(s) = out.body.as_mut() else {
        return Ok(None);
    };
    let _ = sqlparser::ast::visit_expressions_mut(s.as_mut(), |e| put_back(e, &back, &by));
    let mut projection = Vec::with_capacity(names.len());
    for item in std::mem::take(&mut s.projection) {
        let at = projection.len();
        match item {
            SelectItem::UnnamedExpr(expr) => {
                let Some(n) = names.get(at) else {
                    return Ok(None);
                };
                projection.push(match n.as_str() {
                    "?column?" => SelectItem::UnnamedExpr(expr),
                    n => SelectItem::ExprWithAlias {
                        expr,
                        alias: Ident::with_quote('"', n),
                    },
                });
            }
            item @ SelectItem::ExprWithAlias { .. } => projection.push(item),
            SelectItem::ExprWithAliases { .. } => return Ok(None),
            SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(..) => {
                for (i, c) in own.iter().enumerate() {
                    let Some(n) = names.get(at + i) else {
                        return Ok(None);
                    };
                    projection.push(SelectItem::ExprWithAlias {
                        expr: Expr::CompoundIdentifier(vec![
                            alias.name.clone(),
                            Ident::with_quote('"', *c),
                        ]),
                        alias: Ident::with_quote('"', n.as_str()),
                    });
                }
            }
        }
    }
    if projection.len() != names.len() {
        return Ok(None);
    }
    s.projection = projection;
    if let TableFactor::Table { alias: Some(a), .. } = &mut s.from[0].relation {
        a.columns.clear();
    }
    // A bare name in ORDER BY that an output gives is that output's, as PostgreSQL reads it first.
    if let Some(OrderBy {
        kind: OrderByKind::Expressions(os),
        ..
    }) = &mut out.order_by
    {
        for o in os {
            if !matches!(&o.expr, Expr::Identifier(i) if names.contains(&ident(i))) {
                let _ = sqlparser::ast::visit_expressions_mut(&mut o.expr, |e| put_back(e, &back, &by));
            }
        }
    }
    Ok(Some(out))
}

/// A name the alias gives, bare or under the alias, as its column's own.
fn put_back(e: &mut Expr, back: &HashMap<String, Ident>, by: &str) -> ControlFlow<()> {
    match e {
        Expr::Identifier(i) => {
            if let Some(c) = back.get(&ident(i)) {
                *i = c.clone();
            }
        }
        Expr::CompoundIdentifier(parts) => {
            if let [x, i] = parts.as_mut_slice() {
                if ident(x) == by {
                    if let Some(c) = back.get(&ident(i)) {
                        *i = c.clone();
                    }
                }
            }
        }
        _ => {}
    }
    ControlFlow::Continue(())
}
