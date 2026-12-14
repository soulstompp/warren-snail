//! What sqlparser's PostgreSQL dialect takes of a statement past what PostgreSQL's grammar takes, or
//! reads into a field of a query no path of the snail reads: each refused by name, in PostgreSQL's
//! words where its grammar refuses it. A string where a label stands is read as PostgreSQL's grammar
//! reads it: after a name, the name a type's and the string its literal.

use crate::{Error, Result};
use sqlparser::ast::{
    ArrayElemTypeDef, DataType,
    Expr, FunctionArg, FunctionArgExpr, FunctionArgumentClause, FunctionArguments, GroupByExpr,
    Ident, JoinConstraint, JoinOperator, LimitClause, NamedWindowExpr, ObjectName, OrderBy,
    OrderByExpr, OrderByKind, Query, Select, SelectFlavor, SelectItem, SetExpr, Statement,
    TableAlias, TableFactor, TableWithJoins, WindowFrameBound, WindowSpec, WindowType,
};
use sqlparser::tokenizer::Location;

/// Each statement's queries, wherever they stand, as PostgreSQL's grammar reads them.
pub(crate) fn checked(sql: &str, statements: &mut [Statement]) -> Result<()> {
    let walk = Walk { sql };
    for s in statements {
        walk.statement(s)?;
        defaults_placed(s)?;
    }
    Ok(())
}

/// DEFAULT, which PostgreSQL's grammar reads anywhere an expression stands, taken by its parse
/// analysis only as an INSERT's VALUES item or an assigned value, each whole; refused anywhere
/// else, where its parse analysis reaches it: after the relations the statement names, a missing
/// one refused first.
fn defaults_placed(s: &Statement) -> Result<()> {
    fn bare(e: &Expr) -> &Expr {
        match e {
            Expr::Nested(x) => bare(x),
            e => e,
        }
    }
    let is_default = |e: &Expr| {
        matches!(e, Expr::Identifier(i) if i.quote_style.is_none() && i.value.eq_ignore_ascii_case("default"))
    };
    fn assigned<'a>(placed: &mut Vec<*const Expr>, values: impl Iterator<Item = &'a Expr>) {
        for v in values {
            match bare(v) {
                Expr::Tuple(xs) => placed.extend(xs.iter().map(|x| bare(x) as *const Expr)),
                v => placed.push(v),
            }
        }
    }
    if !matches!(
        s,
        Statement::Query(_) | Statement::Insert(_) | Statement::Update(_) | Statement::Delete(_)
    ) {
        return Ok(());
    }
    // Each write's own places, a WITH's among them.
    let mut placed: Vec<*const Expr> = Vec::new();
    let _ = sqlparser::ast::visit_statements(s, |w| {
        match w {
            Statement::Insert(i) => {
                if let Some(q) = &i.source {
                    if let (SetExpr::Values(v), None, None, None) =
                        (q.body.as_ref(), &q.with, &q.order_by, &q.limit_clause)
                    {
                        for row in &v.rows {
                            placed.extend(row.iter().map(|x| bare(x) as *const Expr));
                        }
                    }
                }
                if let Some(sqlparser::ast::OnInsert::OnConflict(c)) = &i.on {
                    if let sqlparser::ast::OnConflictAction::DoUpdate(u) = &c.action {
                        assigned(&mut placed, u.assignments.iter().map(|a| &a.value));
                    }
                }
            }
            Statement::Update(u) => assigned(&mut placed, u.assignments.iter().map(|a| &a.value)),
            _ => {}
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
    let mut stray = false;
    let _ = sqlparser::ast::visit_expressions(s, |e| {
        stray |= is_default(e) && !placed.contains(&(e as *const Expr));
        std::ops::ControlFlow::<()>::Continue(())
    });
    if !stray {
        return Ok(());
    }
    let mut with: Vec<String> = Vec::new();
    let _ = sqlparser::ast::visit_statements(s, |w| {
        if let Statement::Query(q) = w {
            with.extend(q.with.iter().flat_map(|w| &w.cte_tables).map(|c| crate::catalog::ident(&c.alias.name)));
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
    let mut missing = None;
    let _ = sqlparser::ast::visit_relations(s, |name| {
        let n = crate::catalog::object_name(name);
        let stands = |f: &str| {
            crate::oids::held_oid(&crate::oids::Object::Class(f.to_string()))
                .map_or(true, |o| o.is_some())
        };
        let found = with.contains(&n)
            || crate::pgcatalog::table_named(&n).is_some()
            || crate::oids::held_each(|_| ()).is_none()
            || crate::path::full_found(&n, stands).is_some();
        match found {
            true => std::ops::ControlFlow::Continue(()),
            false => {
                missing = Some(n);
                std::ops::ControlFlow::Break(())
            }
        }
    });
    Err(match missing {
        Some(n) => Error::new(format!("relation \"{n}\" does not exist")),
        None => Error::new("DEFAULT is not allowed in this context"),
    })
}

fn near(what: impl std::fmt::Display) -> Error {
    Error::new(format!("syntax error at or near \"{what}\""))
}

/// Whether an expression holds a COLLATE outside any parentheses, a call or a subquery: through
/// its operators and `::` casts alone.
fn collated_bare(e: &Expr) -> bool {
    match e {
        Expr::Collate { .. } => true,
        Expr::BinaryOp { left, right, .. } => collated_bare(left) || collated_bare(right),
        Expr::UnaryOp { expr, .. } => collated_bare(expr),
        Expr::Cast {
            kind: sqlparser::ast::CastKind::DoubleColon,
            expr,
            ..
        } => collated_bare(expr),
        _ => false,
    }
}

/// The syntax error PostgreSQL's grammar gives a NORMALIZE call whose argument begins with a query
/// in no parentheses, which sqlparser refuses in its own words: at the query's first word, as
/// written. None where the text holds no such call.
pub(crate) fn query_in_normalize(sql: &str) -> Option<Error> {
    use sqlparser::tokenizer::{Token, Tokenizer};
    let tokens = Tokenizer::new(&sqlparser::dialect::PostgreSqlDialect {}, sql)
        .tokenize()
        .ok()?;
    let w: Vec<&Token> = tokens.iter().filter(|t| !matches!(t, Token::Whitespace(_))).collect();
    let word = |t: &Token, v: &str| {
        matches!(t, Token::Word(x) if x.quote_style.is_none() && x.value.eq_ignore_ascii_case(v))
    };
    w.windows(3).find_map(|t| match (t[0], t[1], t[2]) {
        (n, Token::LParen, Token::Word(q))
            if word(n, "normalize")
                && q.quote_style.is_none()
                && ["select", "with", "table"]
                    .iter()
                    .any(|k| q.value.eq_ignore_ascii_case(k)) =>
        {
            Some(near(&q.value))
        }
        _ => None,
    })
}

/// NORMALIZE(…) as PostgreSQL's grammar takes it: a text, then at most a form's keyword, and no
/// clause an aggregate's or a window's call takes.
fn normalize_written(f: &sqlparser::ast::Function) -> Result<()> {
    if f.over.is_some() {
        return Err(near("OVER"));
    }
    if f.filter.is_some() {
        return Err(near("FILTER"));
    }
    if !f.within_group.is_empty() {
        return Err(near("WITHIN"));
    }
    if f.null_treatment.is_some() {
        return Err(near("NULLS"));
    }
    let l = match &f.args {
        FunctionArguments::List(l) => l,
        FunctionArguments::Subquery(_) => return Err(near("SELECT")),
        FunctionArguments::None => return Ok(()),
    };
    match l.duplicate_treatment {
        Some(sqlparser::ast::DuplicateTreatment::Distinct) => return Err(near("DISTINCT")),
        Some(sqlparser::ast::DuplicateTreatment::All) => return Err(near("ALL")),
        None => {}
    }
    if let Some(c) = l.clauses.first() {
        let text = c.to_string();
        return Err(near(text.split_whitespace().next().unwrap_or(")")));
    }
    fn plain(a: &FunctionArg) -> Result<&Expr> {
        match a {
            FunctionArg::Unnamed(FunctionArgExpr::Expr(x)) => Ok(x),
            _ => Err(near("=>")),
        }
    }
    match l.args.as_slice() {
        [] => Err(near(")")),
        [a] => plain(a).map(|_| ()),
        [a, k, rest @ ..] => {
            plain(a)?;
            let k = plain(k)?;
            if crate::normalize::keyword(k).is_some() {
                return match rest.is_empty() {
                    true => Ok(()),
                    false => Err(near(",")),
                };
            }
            // The first word past the keyword where the argument begins with one, else its first.
            let tokens: Vec<String> = super::image::tokens(&k.to_string())
                .map(|t| {
                    t.into_iter()
                        .filter(|t| !matches!(t.token, sqlparser::tokenizer::Token::Whitespace(_)))
                        .map(|t| t.token.to_string())
                        .collect()
                })
                .unwrap_or_default();
            let keyword = tokens
                .first()
                .is_some_and(|w| crate::normalize::Form::named(w).is_ok());
            Err(near(
                tokens.get(usize::from(keyword)).map_or(")", String::as_str),
            ))
        }
    }
}

fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

struct Walk<'s> {
    sql: &'s str,
}

/// Where a place of a text lies in its bytes.
fn offset_of(text: &str, at: Location) -> Option<usize> {
    let mut offset = 0;
    for (n, line) in text.split_inclusive('\n').enumerate() {
        if n + 1 == at.line as usize {
            let at = line
                .char_indices()
                .nth((at.column as usize).saturating_sub(1))
                .map_or(line.len(), |(i, _)| i);
            return Some(offset + at);
        }
        offset += line.len();
    }
    None
}

impl Walk<'_> {
    /// The statement's text from a place of it on.
    fn after(&self, from: Location) -> &str {
        offset_of(self.sql, from).map_or("", |at| &self.sql[at..])
    }

    /// The token, as the statement writes it, at which PostgreSQL's grammar stops reading a
    /// NORMALIZE(…) call: `NORMALIZE ( a_expr [, form] )`, then nothing a call's clauses begin with.
    /// None where its text does not show where.
    fn normalize_stop(&self, f: &sqlparser::ast::Function) -> Option<String> {
        use sqlparser::tokenizer::Token;
        let name = match f.name.0.as_slice() {
            [sqlparser::ast::ObjectNamePart::Identifier(i)] => i,
            _ => return None,
        };
        let text = self.after(name.span.start);
        let tokens: Vec<_> = super::image::tokens(text)
            .ok()?
            .into_iter()
            .filter(|t| !matches!(t.token, Token::Whitespace(_)))
            .collect();
        let written = |i: usize| -> Option<String> {
            let t = tokens.get(i)?;
            let from = offset_of(text, t.span.start)?;
            let to = offset_of(text, t.span.end).unwrap_or(text.len());
            Some(text.get(from..to)?.to_string())
        };
        if tokens.get(1).map(|t| &t.token) != Some(&Token::LParen) {
            return None;
        }
        let l = match &f.args {
            FunctionArguments::List(l) if l.duplicate_treatment.is_none() && !l.args.is_empty() => l,
            _ => return written(2),
        };
        if !matches!(l.args[0], FunctionArg::Unnamed(_)) {
            return written(3);
        }
        // The first argument read as an expression, from its first token on.
        let mut p = sqlparser::parser::Parser::new(&crate::grammar::POSTGRES)
            .with_tokens_with_locations(tokens[2..].to_vec());
        p.parse_expr().ok()?;
        let mut at = 2 + p.index();
        if tokens.get(at).map(|t| &t.token) == Some(&Token::Comma) {
            let form = matches!(&tokens.get(at + 1)?.token,
                Token::Word(w) if w.quote_style.is_none() && crate::normalize::Form::named(&w.value).is_ok());
            if !form {
                return written(at + 1);
            }
            at += 2;
        }
        if tokens.get(at).map(|t| &t.token) != Some(&Token::RParen) {
            return written(at);
        }
        match (f.over.is_some() || f.filter.is_some() || !f.within_group.is_empty(), f.null_treatment.is_some()) {
            (true, _) => written(at + 1),
            (false, true) => written(at + 2),
            (false, false) => None,
        }
    }

    /// The word, as the statement writes it, at which PostgreSQL's grammar stops reading a
    /// COALESCE, GREATEST, LEAST or NULLIF written with an aggregate's or a window's clause: its
    /// grammar takes a list of expressions alone. None for any other call.
    fn form_clause(&self, f: &sqlparser::ast::Function) -> Option<String> {
        use sqlparser::ast::DuplicateTreatment;
        use sqlparser::tokenizer::Token;
        let [sqlparser::ast::ObjectNamePart::Identifier(name)] = f.name.0.as_slice() else {
            return None;
        };
        let form = ["coalesce", "greatest", "least", "nullif"]
            .iter()
            .any(|w| name.value.eq_ignore_ascii_case(w));
        if name.quote_style.is_some() || !form {
            return None;
        }
        let list = match &f.args {
            FunctionArguments::List(l) => Some(l),
            _ => None,
        };
        let word = if let Some(d) = list.and_then(|l| l.duplicate_treatment) {
            match d {
                DuplicateTreatment::Distinct => "distinct",
                DuplicateTreatment::All => "all",
            }
        } else if list.is_some_and(|l| {
            l.args.iter().any(|a| matches!(a, FunctionArg::Unnamed(FunctionArgExpr::Wildcard)))
        }) {
            return Some("*".into());
        } else if let Some(c) = list.and_then(|l| l.clauses.first()) {
            match c {
                FunctionArgumentClause::OrderBy(_) => "order",
                FunctionArgumentClause::Limit(_) => "limit",
                FunctionArgumentClause::IgnoreOrRespectNulls(n) => match n {
                    sqlparser::ast::NullTreatment::IgnoreNulls => "ignore",
                    sqlparser::ast::NullTreatment::RespectNulls => "respect",
                },
                _ => return None,
            }
        } else if !f.within_group.is_empty() {
            "within"
        } else if f.filter.is_some() {
            "filter"
        } else if f.over.is_some() {
            "over"
        } else {
            return None;
        };
        // The word as written: the first of its spelling inside the call's parentheses or after
        // them.
        let tokens = super::image::tokens(self.after(name.span.start)).ok()?;
        let same = |w: &sqlparser::tokenizer::Word| {
            w.quote_style.is_none() && w.value.eq_ignore_ascii_case(word)
        };
        let mut depth = 0i32;
        let written = tokens.iter().find_map(|t| {
            match &t.token {
                Token::LParen => depth += 1,
                Token::RParen => depth -= 1,
                Token::Word(w) if depth <= 1 && same(w) => return Some(w.value.clone()),
                _ => {}
            }
            None
        });
        Some(written.unwrap_or_else(|| word.to_ascii_uppercase()))
    }

    fn statement(&self, s: &mut Statement) -> Result<()> {
        match s {
            Statement::Query(q) => {
                if let SetExpr::Select(s) = q.body.as_ref() {
                    if let Some(into) = &s.into {
                        return Err(made_into(into));
                    }
                }
                self.query(q)
            }
            Statement::Insert(i) => match &mut i.source {
                Some(q) => self.query(q),
                None => Ok(()),
            },
            Statement::Update(u) => {
                if !u.order_by.is_empty() {
                    return Err(near("ORDER"));
                }
                if u.limit.is_some() {
                    return Err(near("LIMIT"));
                }
                if u.or.is_some() {
                    return Err(near("OR"));
                }
                if u.output.is_some() {
                    return Err(near("OUTPUT"));
                }
                self.joined(&mut u.table)?;
                for a in &mut u.assignments {
                    self.expr(&mut a.value)?;
                }
                if let Some(e) = &mut u.selection {
                    self.expr(e)?;
                }
                Ok(())
            }
            Statement::Delete(d) => {
                if !d.order_by.is_empty() {
                    return Err(near("ORDER"));
                }
                if d.limit.is_some() {
                    return Err(near("LIMIT"));
                }
                if d.output.is_some() {
                    return Err(near("OUTPUT"));
                }
                if let Some(t) = d.tables.first() {
                    return Err(near(t));
                }
                for t in d.using.iter_mut().flatten() {
                    self.joined(t)?;
                }
                if let Some(e) = &mut d.selection {
                    self.expr(e)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn query(&self, q: &mut Query) -> Result<()> {
        if let Some(w) = &mut q.with {
            for c in &mut w.cte_tables {
                if let Some(f) = &c.from {
                    return Err(near(f));
                }
                self.alias(&c.alias)?;
                self.query(&mut c.query)?;
            }
        }
        self.body(&mut q.body)?;
        if let Some(o) = &mut q.order_by {
            self.order_by(o)?;
        }
        match &mut q.limit_clause {
            Some(LimitClause::LimitOffset {
                limit,
                offset,
                limit_by,
            }) => {
                if !limit_by.is_empty() {
                    return Err(near("BY"));
                }
                if let Some(l) = limit {
                    self.expr(l)?;
                }
                if let Some(o) = offset {
                    self.expr(&mut o.value)?;
                }
            }
            Some(LimitClause::OffsetCommaLimit { .. }) => return Err(near(",")),
            None => {}
        }
        if let Some(f) = &mut q.fetch {
            if f.percent {
                return Err(near("PERCENT"));
            }
            if let Some(e) = &mut f.quantity {
                self.expr(e)?;
            }
        }
        if let Some(f) = &q.for_clause {
            let what = f.to_string();
            return Err(near(what.split_whitespace().nth(1).unwrap_or("FOR")));
        }
        if q.settings.is_some() {
            return Err(near("SETTINGS"));
        }
        if q.format_clause.is_some() {
            return Err(near("FORMAT"));
        }
        if !q.pipe_operators.is_empty() {
            return Err(near("|>"));
        }
        Ok(())
    }

    fn body(&self, b: &mut SetExpr) -> Result<()> {
        match b {
            SetExpr::Select(s) => self.select(s),
            SetExpr::Query(q) => self.query(q),
            SetExpr::SetOperation { left, right, .. } => {
                self.body(left)?;
                self.body(right)
            }
            SetExpr::Values(v) => {
                if v.value_keyword {
                    return Err(near("VALUE"));
                }
                if v.explicit_row {
                    return Err(Error::new(
                        "VALUES ROW(…) is not read: PostgreSQL reads ROW(…) as one value of a \
                         record; write each row in parentheses",
                    ));
                }
                for row in &mut v.rows {
                    for e in row.iter_mut() {
                        self.expr(e)?;
                    }
                }
                Ok(())
            }
            SetExpr::Table(_) => Err(Error::new("TABLE … is not read: write SELECT * FROM …")),
            SetExpr::Insert(s) | SetExpr::Update(s) | SetExpr::Delete(s) | SetExpr::Merge(s) => {
                self.statement(s)
            }
        }
    }

    fn select(&self, s: &mut Select) -> Result<()> {
        if let Some(t) = &s.top {
            return Err(match &t.quantity {
                Some(sqlparser::ast::TopQuantity::Constant(n)) => near(n),
                Some(sqlparser::ast::TopQuantity::Expr(_)) => near("("),
                None => near("TOP"),
            });
        }
        if s.select_modifiers.is_some() {
            return Err(Error::new(format!("{s}: its modifiers are not PostgreSQL's")));
        }
        if s.exclude.is_some() {
            return Err(near("EXCLUDE"));
        }
        if s.into.is_some() {
            return Err(Error::new("SELECT ... INTO is not allowed here"));
        }
        if let Some(v) = s.lateral_views.first() {
            let _ = v;
            return Err(near("LATERAL"));
        }
        if s.prewhere.is_some() {
            return Err(near("PREWHERE"));
        }
        if !s.connect_by.is_empty() {
            return Err(near("BY"));
        }
        if !s.cluster_by.is_empty() || !s.distribute_by.is_empty() || !s.sort_by.is_empty() {
            return Err(near("BY"));
        }
        if let Some(q) = &s.qualify {
            return Err(Error::new(format!(
                "QUALIFY {q} is not read: PostgreSQL has no QUALIFY; filter the windowed rows in \
                 an outer query"
            )));
        }
        if s.value_table_mode.is_some() {
            return Err(near("AS"));
        }
        if s.flavor != SelectFlavor::Standard {
            return Err(near("FROM"));
        }
        for item in &mut s.projection {
            self.item(item)?;
        }
        for t in &mut s.from {
            self.joined(t)?;
        }
        if let Some(e) = &mut s.selection {
            self.expr(e)?;
        }
        match &mut s.group_by {
            GroupByExpr::Expressions(es, modifiers) => {
                if !modifiers.is_empty() {
                    return Err(near("WITH"));
                }
                for e in es {
                    self.expr(e)?;
                }
            }
            GroupByExpr::All(_) => {}
        }
        if let Some(e) = &mut s.having {
            self.expr(e)?;
        }
        for w in &mut s.named_window {
            if let NamedWindowExpr::WindowSpec(spec) = &mut w.1 {
                self.window(spec)?;
            }
        }
        Ok(())
    }

    fn item(&self, item: &mut SelectItem) -> Result<()> {
        match item {
            SelectItem::UnnamedExpr(e) => self.expr(e),
            SelectItem::ExprWithAlias { expr, alias } if alias.quote_style == Some('\'') => {
                // The string's own place is not kept: the words between the name and the next quote.
                let written_as = self
                    .after(expr_end(expr))
                    .split('\'')
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .any(|w| w.eq_ignore_ascii_case("as"));
                let name = match expr {
                    Expr::Identifier(i) if !written_as => vec![i.clone()],
                    Expr::CompoundIdentifier(is) if !written_as => is.clone(),
                    _ => return Err(near(quoted(&alias.value))),
                };
                // A name and a string: the string a literal of the type the name names.
                let text = format!(
                    "{}::{}",
                    quoted(&alias.value),
                    ObjectName::from(name)
                );
                let mut cast = super::image::parse_expr(&text).map_err(|e| Error::new(e.to_string()))?;
                self.expr(&mut cast)?;
                *item = SelectItem::UnnamedExpr(cast);
                Ok(())
            }
            SelectItem::ExprWithAlias { expr, .. } => self.expr(expr),
            SelectItem::ExprWithAliases { aliases, .. } => Err(near(
                aliases.get(1).map(|a| a.to_string()).unwrap_or_else(|| "(".into()),
            )),
            SelectItem::QualifiedWildcard(_, o) | SelectItem::Wildcard(o) => {
                if o.opt_ilike.is_some() {
                    return Err(near("ILIKE"));
                }
                if o.opt_exclude.is_some() {
                    return Err(near("EXCLUDE"));
                }
                if o.opt_except.is_some() {
                    return Err(near("EXCEPT"));
                }
                if o.opt_replace.is_some() {
                    return Err(near("REPLACE"));
                }
                if o.opt_rename.is_some() {
                    return Err(near("RENAME"));
                }
                Ok(())
            }
        }
    }

    fn alias(&self, a: &TableAlias) -> Result<()> {
        if a.name.quote_style == Some('\'') {
            return Err(near(quoted(&a.name.value)));
        }
        if let Some(at) = &a.at {
            return Err(near(at));
        }
        Ok(())
    }

    fn joined(&self, t: &mut TableWithJoins) -> Result<()> {
        // PostgreSQL's grammar reads SEMI or ANTI before JOIN as the alias of the relation before it.
        for i in 0..t.joins.len() {
            let word = match &t.joins[i].join_operator {
                JoinOperator::Semi(_) => "semi",
                JoinOperator::Anti(_) => "anti",
                _ => continue,
            };
            let before = match i {
                0 => &mut t.relation,
                _ => &mut t.joins[i - 1].relation,
            };
            match alias_of(before) {
                Some(a @ None) => {
                    *a = Some(TableAlias {
                        explicit: false,
                        name: Ident::new(word),
                        columns: Vec::new(),
                        at: None,
                    })
                }
                _ => return Err(near(word.to_uppercase())),
            }
            let op = std::mem::replace(&mut t.joins[i].join_operator, JoinOperator::CrossApply);
            t.joins[i].join_operator = match op {
                JoinOperator::Semi(c) | JoinOperator::Anti(c) => JoinOperator::Join(c),
                other => other,
            };
        }
        self.factor(&mut t.relation)?;
        for j in &mut t.joins {
            if j.global {
                return Err(near("GLOBAL"));
            }
            self.factor(&mut j.relation)?;
            let c = match &mut j.join_operator {
                JoinOperator::Join(c)
                | JoinOperator::Inner(c)
                | JoinOperator::Left(c)
                | JoinOperator::LeftOuter(c)
                | JoinOperator::Right(c)
                | JoinOperator::RightOuter(c)
                | JoinOperator::FullOuter(c)
                | JoinOperator::CrossJoin(c) => c,
                JoinOperator::Semi(_) => return Err(near("SEMI")),
                JoinOperator::Anti(_) => return Err(near("ANTI")),
                JoinOperator::LeftSemi(_)
                | JoinOperator::RightSemi(_) => return Err(near("SEMI")),
                JoinOperator::LeftAnti(_)
                | JoinOperator::RightAnti(_) => return Err(near("ANTI")),
                JoinOperator::CrossApply => return Err(near("APPLY")),
                JoinOperator::OuterApply => return Err(near("OUTER")),
                JoinOperator::AsOf { .. } => return Err(near("MATCH_CONDITION")),
                JoinOperator::StraightJoin(_) => return Err(near("STRAIGHT_JOIN")),
                JoinOperator::ArrayJoin
                | JoinOperator::LeftArrayJoin
                | JoinOperator::InnerArrayJoin => return Err(near("ARRAY")),
            };
            if let JoinConstraint::On(e) = c {
                self.expr(e)?;
            }
        }
        Ok(())
    }

    fn factor(&self, t: &mut TableFactor) -> Result<()> {
        let alias = match t {
            TableFactor::Table {
                alias,
                args,
                with_hints,
                version,
                partitions,
                json_path,
                sample,
                index_hints,
                ..
            } => {
                if !with_hints.is_empty() {
                    return Err(near("WITH"));
                }
                if version.is_some() {
                    return Err(near("FOR"));
                }
                if !partitions.is_empty() {
                    return Err(near("PARTITION"));
                }
                if json_path.is_some() {
                    return Err(near("["));
                }
                if !index_hints.is_empty() {
                    return Err(near("USE"));
                }
                if let Some(a) = args {
                    if sample.is_some() {
                        return Err(near("TABLESAMPLE"));
                    }
                    if a.settings.is_some() {
                        return Err(near("SETTINGS"));
                    }
                    for x in &mut a.args {
                        self.arg(x)?;
                    }
                }
                alias
            }
            TableFactor::Derived {
                subquery,
                alias,
                sample,
                ..
            } => {
                if sample.is_some() {
                    return Err(near("TABLESAMPLE"));
                }
                self.query(subquery)?;
                alias
            }
            TableFactor::Function { args, alias, .. } => {
                for x in args {
                    self.arg(x)?;
                }
                alias
            }
            TableFactor::UNNEST {
                alias,
                array_exprs,
                with_offset,
                with_offset_alias,
                ..
            } => {
                if *with_offset || with_offset_alias.is_some() {
                    return Err(near("OFFSET"));
                }
                for e in array_exprs {
                    self.expr(e)?;
                }
                alias
            }
            TableFactor::NestedJoin {
                table_with_joins,
                alias,
            } => {
                self.joined(table_with_joins)?;
                alias
            }
            TableFactor::JsonTable { .. } => {
                return Err(Error::new("JSON_TABLE in FROM is not read"))
            }
            TableFactor::XmlTable { .. } => {
                return Err(Error::new("XMLTABLE in FROM is not read"))
            }
            TableFactor::TableFunction { .. } => return Err(near("TABLE")),
            TableFactor::OpenJsonTable { .. } => return Err(near("OPENJSON")),
            TableFactor::Pivot { .. } => return Err(near("PIVOT")),
            TableFactor::Unpivot { .. } | TableFactor::UnpivotExpr { .. } => {
                return Err(near("UNPIVOT"))
            }
            TableFactor::MatchRecognize { .. } => return Err(near("MATCH_RECOGNIZE")),
            TableFactor::SemanticView { .. } => return Err(near("SEMANTIC_VIEW")),
        };
        match alias {
            Some(a) => self.alias(a),
            None => Ok(()),
        }
    }

    fn order_by(&self, o: &mut OrderBy) -> Result<()> {
        if o.interpolate.is_some() {
            return Err(near("INTERPOLATE"));
        }
        match &mut o.kind {
            OrderByKind::All(_) => Err(near("ALL")),
            OrderByKind::Expressions(es) => {
                for e in es {
                    self.ordered(e)?;
                }
                Ok(())
            }
        }
    }

    fn ordered(&self, o: &mut OrderByExpr) -> Result<()> {
        if o.with_fill.is_some() {
            return Err(near("WITH"));
        }
        self.expr(&mut o.expr)
    }

    fn window(&self, w: &mut WindowSpec) -> Result<()> {
        for e in &mut w.partition_by {
            self.expr(e)?;
        }
        for o in &mut w.order_by {
            self.ordered(o)?;
        }
        if let Some(f) = &mut w.window_frame {
            for b in std::iter::once(&mut f.start_bound).chain(f.end_bound.as_mut()) {
                if let WindowFrameBound::Preceding(Some(e)) | WindowFrameBound::Following(Some(e)) = b
                {
                    self.expr(e)?;
                }
            }
        }
        Ok(())
    }

    fn arg(&self, a: &mut FunctionArg) -> Result<()> {
        match a {
            FunctionArg::Unnamed(FunctionArgExpr::Expr(e))
            | FunctionArg::Named {
                arg: FunctionArgExpr::Expr(e),
                ..
            }
            | FunctionArg::ExprNamed {
                arg: FunctionArgExpr::Expr(e),
                ..
            } => self.expr(e),
            _ => Ok(()),
        }
    }

    /// The queries an expression holds, each read as a query is.
    fn expr(&self, e: &mut Expr) -> Result<()> {
        match e {
            Expr::Subquery(q) => self.query(q),
            Expr::Exists { subquery, .. } => self.query(subquery),
            Expr::InSubquery { expr, subquery, .. } => {
                self.expr(expr)?;
                self.query(subquery)
            }
            Expr::Function(f) => {
                if crate::normalize::spelled(f) {
                    normalize_written(f).map_err(|e| self.normalize_stop(f).map_or(e, near))?;
                }
                if let Some(word) = self.form_clause(f) {
                    return Err(near(word));
                }
                // WITHIN GROUP's ORDER BY and an aggregate's own share one place in PostgreSQL's
                // grammar, which refuses the two together, and DISTINCT beside WITHIN GROUP.
                if let (FunctionArguments::List(l), false) = (&f.args, f.within_group.is_empty()) {
                    if l.clauses
                        .iter()
                        .any(|c| matches!(c, FunctionArgumentClause::OrderBy(_)))
                    {
                        return Err(Error::new(
                            "cannot use multiple ORDER BY clauses with WITHIN GROUP",
                        ));
                    }
                    if l.duplicate_treatment == Some(sqlparser::ast::DuplicateTreatment::Distinct) {
                        return Err(Error::new("cannot use DISTINCT with WITHIN GROUP"));
                    }
                }
                match &mut f.args {
                    FunctionArguments::Subquery(q) => self.query(q)?,
                    FunctionArguments::List(l) => {
                        for a in &mut l.args {
                            self.arg(a)?;
                        }
                        for c in &mut l.clauses {
                            match c {
                                FunctionArgumentClause::OrderBy(os) => {
                                    for o in os {
                                        self.ordered(o)?;
                                    }
                                }
                                FunctionArgumentClause::Limit(x) => self.expr(x)?,
                                _ => {}
                            }
                        }
                    }
                    FunctionArguments::None => {}
                }
                for o in &mut f.within_group {
                    self.ordered(o)?;
                }
                if let Some(x) = &mut f.filter {
                    self.expr(x)?;
                }
                if let Some(WindowType::WindowSpec(w)) = &mut f.over {
                    self.window(w)?;
                }
                Ok(())
            }
            Expr::BinaryOp { left, right, .. }
            | Expr::IsDistinctFrom(left, right)
            | Expr::IsNotDistinctFrom(left, right)
            | Expr::AnyOp { left, right, .. }
            | Expr::AllOp { left, right, .. } => {
                self.expr(left)?;
                self.expr(right)
            }
            Expr::Like { expr, pattern, .. }
            | Expr::ILike { expr, pattern, .. }
            | Expr::SimilarTo { expr, pattern, .. } => {
                self.expr(expr)?;
                self.expr(pattern)
            }
            Expr::Cast {
                expr, data_type, ..
            } => {
                typmod(data_type)?;
                self.expr(expr)
            }
            Expr::TypedString(t) => typmod(&t.data_type),
            Expr::UnaryOp { expr, .. }
            | Expr::Nested(expr)
            | Expr::Collate { expr, .. }
            | Expr::IsNull(expr)
            | Expr::IsNotNull(expr)
            | Expr::IsTrue(expr)
            | Expr::IsNotTrue(expr)
            | Expr::IsFalse(expr)
            | Expr::IsNotFalse(expr)
            | Expr::IsUnknown(expr)
            | Expr::IsNotUnknown(expr)
            | Expr::IsNormalized { expr, .. }
            | Expr::Extract { expr, .. }
            | Expr::Ceil { expr, .. }
            | Expr::Floor { expr, .. } => self.expr(expr),
            Expr::AtTimeZone {
                timestamp,
                time_zone,
            } => {
                self.expr(timestamp)?;
                self.expr(time_zone)
            }
            Expr::Between {
                expr, low, high, ..
            } => {
                // Its first bound is an expression PostgreSQL's grammar takes no COLLATE in, but
                // within parentheses.
                if collated_bare(super::question::between_low(low).0) {
                    return Err(near("COLLATE"));
                }
                self.expr(expr)?;
                self.expr(low)?;
                self.expr(high)
            }
            Expr::InList { expr, list, .. } => {
                self.expr(expr)?;
                list.iter_mut().try_for_each(|x| self.expr(x))
            }
            Expr::Case {
                operand,
                conditions,
                else_result,
                ..
            } => {
                if let Some(o) = operand {
                    self.expr(o)?;
                }
                for c in conditions {
                    self.expr(&mut c.condition)?;
                    self.expr(&mut c.result)?;
                }
                match else_result {
                    Some(x) => self.expr(x),
                    None => Ok(()),
                }
            }
            Expr::Tuple(xs) => xs.iter_mut().try_for_each(|x| self.expr(x)),
            Expr::Array(a) => a.elem.iter_mut().try_for_each(|x| self.expr(x)),
            Expr::Position { expr, r#in } => {
                self.expr(expr)?;
                self.expr(r#in)
            }
            Expr::Substring {
                expr,
                substring_from,
                substring_for,
                ..
            } => {
                self.expr(expr)?;
                for x in [substring_from, substring_for].into_iter().flatten() {
                    self.expr(x)?;
                }
                Ok(())
            }
            Expr::Trim {
                expr, trim_what, ..
            } => {
                self.expr(expr)?;
                match trim_what {
                    Some(x) => self.expr(x),
                    None => Ok(()),
                }
            }
            Expr::Overlay {
                expr,
                overlay_what,
                overlay_from,
                overlay_for,
            } => {
                self.expr(expr)?;
                self.expr(overlay_what)?;
                self.expr(overlay_from)?;
                match overlay_for {
                    Some(x) => self.expr(x),
                    None => Ok(()),
                }
            }
            Expr::CompoundFieldAccess { root, .. } => self.expr(root),
            // `()` is a set GROUPING SETS lists, no element of a ROLLUP's or a CUBE's.
            Expr::Cube(sets) | Expr::Rollup(sets) if sets.iter().any(Vec::is_empty) => {
                Err(near(")"))
            }
            Expr::GroupingSets(sets) | Expr::Cube(sets) | Expr::Rollup(sets) => sets
                .iter_mut()
                .flatten()
                .try_for_each(|x| self.expr(x)),
            _ => Ok(()),
        }
    }
}

/// A type a cast or a literal names, its modifier refused as PostgreSQL's grammar and its type's
/// modifier input refuse it: after a keyword that takes none, on a type that takes none, or out of
/// its bounds.
fn typmod(dt: &DataType) -> Result<()> {
    let not_allowed = |n: &str| Error::new(format!("type modifier is not allowed for type \"{n}\""));
    match dt {
        DataType::Int(Some(_))
        | DataType::Integer(Some(_))
        | DataType::SmallInt(Some(_))
        | DataType::BigInt(Some(_)) => Err(near("(")),
        DataType::Int2(Some(_)) => Err(not_allowed("int2")),
        DataType::Int4(Some(_)) => Err(not_allowed("int4")),
        DataType::Int8(Some(_)) => Err(not_allowed("int8")),
        DataType::Array(ArrayElemTypeDef::SquareBracket(inner, _) | ArrayElemTypeDef::AngleBracket(inner)) => {
            typmod(inner)
        }
        DataType::Custom(name, args) if !args.is_empty() => {
            let n = crate::catalog::object_name(name).to_lowercase();
            let n = n.strip_prefix("pg_catalog.").unwrap_or(&n);
            let takes = [
                "numeric", "varchar", "bpchar", "bit", "varbit", "time", "timetz", "timestamp",
                "timestamptz", "interval",
            ];
            // The name with no modifier, as sqlparser reads a type of that name.
            let bare = sqlparser::parser::Parser::new(&sqlparser::dialect::PostgreSqlDialect {})
                .try_with_sql(n)
                .and_then(|mut p| p.parse_data_type())
                .unwrap_or_else(|_| DataType::Custom(name.clone(), Vec::new()));
            match crate::catalog::held_type(&bare) {
                Ok(_) if !takes.contains(&n) => Err(not_allowed(n)),
                _ => Ok(()),
            }
        }
        _ => match crate::catalog::held_type(dt) {
            Err(e)
                if ["length for type", "NUMERIC precision", "NUMERIC scale", "precision for type"]
                    .iter()
                    .any(|w| e.to_string().starts_with(w)) =>
            {
                Err(e)
            }
            _ => Ok(()),
        },
    }
}

/// A statement's SELECT … INTO, which makes a table PostgreSQL's way: one the snail cannot hold.
fn made_into(into: &sqlparser::ast::SelectInto) -> Error {
    let made = match (into.temporary, into.unlogged) {
        (true, _) => "a temporary table, whose life is a session's, which no statement of the snail has",
        (_, true) => "an unlogged table, where every commit of the snail is durable",
        _ => "a table with no key, where a table the snail holds lies in the order its key gives",
    };
    Error::new(format!(
        "SELECT … INTO is not read: it makes {made}; declare the table with its primary key, then \
         INSERT INTO it … SELECT"
    ))
}

/// A FROM item's alias, where it takes one.
fn alias_of(t: &mut TableFactor) -> Option<&mut Option<TableAlias>> {
    match t {
        TableFactor::Table { alias, .. }
        | TableFactor::Derived { alias, .. }
        | TableFactor::Function { alias, .. }
        | TableFactor::UNNEST { alias, .. }
        | TableFactor::NestedJoin { alias, .. } => Some(alias),
        _ => None,
    }
}

/// Where an expression a label follows ends: a name's last part, or nothing known.
fn expr_end(e: &Expr) -> Location {
    let ident_end = |i: &Ident| i.span.end;
    match e {
        Expr::Identifier(i) => ident_end(i),
        Expr::CompoundIdentifier(is) => is.last().map(ident_end).unwrap_or(Location { line: 0, column: 0 }),
        _ => Location { line: 0, column: 0 },
    }
}
