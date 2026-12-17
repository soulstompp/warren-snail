//! A stored expression's names fixed as it is made: each function, type, collation, relation and
//! sequence it names written by the schema the search path then finds it in, so that whatever path
//! later reads it finds the same object, as PostgreSQL's parse tree holds each by its OID. A call
//! of a name several functions share is written by the schema of the one its arguments' types
//! choose, where they are read. A name found in pg_catalog is written so too, since a later path
//! could find an object of the file's of that name first.

use crate::path::Found;
use sqlparser::ast::{
    ArrayElemTypeDef, DataType, Expr, FunctionArg, FunctionArgExpr, FunctionArguments, Ident,
    ObjectName, ObjectNamePart, Query, Statement, Value, VisitMut, VisitorMut,
};
use sqlparser::tokenizer::{Location, Span};
use std::ops::ControlFlow;

/// What a name of one kind may find: the file's objects by the keys the catalog holds them by, and
/// whether pg_catalog holds one of a name.
pub(crate) struct Kind<'a> {
    pub own: &'a dyn Fn(&str) -> bool,
    pub release: &'a dyn Fn(&str) -> bool,
}

/// The objects a stored expression's names may find, as the file holds them where it is made.
pub(crate) struct Names<'a> {
    pub stands: &'a dyn Fn(&str) -> bool,
    pub functions: Kind<'a>,
    pub types: Kind<'a>,
    /// Relations: tables, views, sequences and indexes, as regclass reads a name.
    pub relations: Kind<'a>,
    pub collations: Kind<'a>,
    /// The schema and name of the function a call finds by its arguments' types, where its name is
    /// one several functions share and its arguments are read; none otherwise, the call then found
    /// by its name alone.
    pub call: &'a dyn Fn(&sqlparser::ast::Function) -> Option<(String, String)>,
    /// Whether a name pg_catalog finds is written by its schema; where not, it is left as written,
    /// for the snail making the object to write as it finds it.
    pub release_written: bool,
}

impl Names<'_> {
    /// The schema and name a name of one part finds, where it is to be written by them; none where
    /// it is written by its schema already, or finds nothing.
    fn fixed(&self, kind: &Kind, written: &str) -> Option<(String, String)> {
        if written.contains('.') {
            return None;
        }
        match crate::path::found(written, self.stands, kind.own, kind.release)? {
            Found::Own(key) => {
                let (schema, name) = crate::path::parts(&key);
                Some((schema.to_string(), name.to_string()))
            }
            Found::Release(name) => self
                .release_written
                .then(|| ("pg_catalog".to_string(), name)),
        }
    }

    /// An object name of one part written by the schema it finds; none where it stays.
    fn name(&self, kind: &Kind, name: &ObjectName) -> Option<ObjectName> {
        let [ObjectNamePart::Identifier(i)] = name.0.as_slice() else {
            return None;
        };
        let (schema, own) = self.fixed(kind, &crate::catalog::ident(i))?;
        Some(ObjectName(vec![
            ObjectNamePart::Identifier(Ident::with_quote('"', schema)),
            ObjectNamePart::Identifier(Ident::with_quote('"', own)),
        ]))
    }

    /// A relation's name as text, as regclass reads it, written by the schema it finds.
    fn relation_text(&self, text: &str) -> Option<String> {
        let parts = crate::regs::split_name(text)?;
        let [one] = parts.as_slice() else {
            return None;
        };
        let (schema, own) = self.fixed(&self.relations, one)?;
        let q = crate::read::calls::quote_ident;
        Some(format!("{}.{}", q(&schema), q(&own)))
    }

    /// A data type with the types it names written by their schemas.
    fn data_type(&self, dt: &mut DataType) -> bool {
        match dt {
            DataType::Custom(name, _) => match self.name(&self.types, name) {
                Some(n) => {
                    *name = n;
                    true
                }
                None => false,
            },
            DataType::Array(
                ArrayElemTypeDef::SquareBracket(inner, _)
                | ArrayElemTypeDef::AngleBracket(inner)
                | ArrayElemTypeDef::Parenthesis(inner)
                | ArrayElemTypeDef::Qualified(inner, _),
            ) => self.data_type(inner),
            _ => false,
        }
    }

    /// A string literal read as a relation's name, written by the schema it finds.
    fn relation_literal(&self, e: &mut Expr) -> bool {
        let mut e = e;
        while let Expr::Nested(x) | Expr::Cast { expr: x, .. } = e {
            e = x;
        }
        let Expr::Value(v) = e else {
            return false;
        };
        let Value::SingleQuotedString(text) = &mut v.value else {
            return false;
        };
        match self.relation_text(text) {
            Some(t) => {
                *text = t;
                true
            }
            None => false,
        }
    }
}

/// The names a statement's WITH queries take, which a relation's name may find first.
fn with_names(q: &Query) -> Vec<String> {
    struct Withs(Vec<String>);
    impl sqlparser::ast::Visitor for Withs {
        type Break = ();
        fn pre_visit_query(&mut self, q: &Query) -> ControlFlow<()> {
            for c in q.with.iter().flat_map(|w| &w.cte_tables) {
                self.0.push(crate::catalog::ident(&c.alias.name));
            }
            ControlFlow::Continue(())
        }
    }
    let mut w = Withs(Vec::new());
    let _ = sqlparser::ast::Visit::visit(q, &mut w);
    w.0
}

struct Pinning<'a, 'b> {
    names: &'a Names<'b>,
    with: Vec<String>,
    changed: bool,
}

impl VisitorMut for Pinning<'_, '_> {
    type Break = ();

    fn pre_visit_query(&mut self, q: &mut Query) -> ControlFlow<()> {
        self.with.extend(with_names(q));
        ControlFlow::Continue(())
    }

    fn pre_visit_relation(&mut self, name: &mut ObjectName) -> ControlFlow<()> {
        let n = crate::catalog::object_name(name);
        if self.with.contains(&n) {
            return ControlFlow::Continue(());
        }
        if let Some(fixed) = self.names.name(&self.names.relations, name) {
            *name = fixed;
            self.changed = true;
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
        let names = self.names;
        let changed = match e {
            Expr::Function(f) => {
                let called = crate::catalog::object_name(&f.name);
                let sequence = matches!(
                    called.trim_start_matches("pg_catalog."),
                    "nextval" | "currval" | "setval"
                );
                let first = match &mut f.args {
                    FunctionArguments::List(l) if sequence => match l.args.first_mut() {
                        Some(FunctionArg::Unnamed(FunctionArgExpr::Expr(a))) => {
                            names.relation_literal(a)
                        }
                        _ => false,
                    },
                    _ => false,
                };
                let fixed = match (names.call)(f) {
                    _ if grammars(f) => None,
                    Some((schema, own)) => Some(ObjectName(vec![
                        ObjectNamePart::Identifier(Ident::with_quote('"', schema)),
                        ObjectNamePart::Identifier(Ident::with_quote('"', own)),
                    ])),
                    None => names.name(&names.functions, &f.name),
                };
                match fixed {
                    Some(n) => {
                        f.name = n;
                        true
                    }
                    None => first,
                }
            }
            Expr::Cast {
                expr, data_type, ..
            } => {
                let regclass = matches!(data_type, DataType::Regclass)
                    || matches!(data_type, DataType::Custom(n, _) if crate::catalog::object_name(n) == "regclass");
                let literal = regclass && names.relation_literal(expr);
                names.data_type(data_type) || literal
            }
            Expr::TypedString(t) => names.data_type(&mut t.data_type),
            Expr::Collate { collation, .. } => match names.name(&names.collations, collation) {
                Some(n) => {
                    *collation = n;
                    true
                }
                None => false,
            },
            _ => false,
        };
        self.changed |= changed;
        ControlFlow::Continue(())
    }
}

/// Whether a call is spelled in SQL's own grammar, which names pg_catalog's function whatever the
/// path: NORMALIZE(…), or an argument or clause in words of its own (`'a' VALUE 1`, `ABSENT ON
/// NULL`).
fn grammars(f: &sqlparser::ast::Function) -> bool {
    use sqlparser::ast::{FunctionArgOperator, FunctionArgumentClause};
    let worded = |o: &FunctionArgOperator| {
        !matches!(o, FunctionArgOperator::RightArrow | FunctionArgOperator::Assignment)
    };
    crate::normalize::spelled(f)
        || matches!(&f.args, FunctionArguments::List(l) if l.args.iter().any(|a| matches!(a,
            FunctionArg::Named { operator, .. } | FunctionArg::ExprNamed { operator, .. }
                if worded(operator)))
            || l.clauses.iter().any(|c| !matches!(c, FunctionArgumentClause::OrderBy(_))))
}

/// A text holding a stored expression, each name `pin` wrote by pg_catalog's schema as it was
/// written, for a refusal to name it so.
pub(crate) fn as_written(text: &str) -> String {
    const PINNED: &str = "\"pg_catalog\".\"";
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(PINNED) {
        out.push_str(&rest[..at]);
        let after = &rest[at + PINNED.len()..];
        let mut name = String::new();
        let mut chars = after.char_indices().peekable();
        let mut end = after.len();
        while let Some((i, c)) = chars.next() {
            match c {
                '"' if chars.peek().is_some_and(|(_, n)| *n == '"') => {
                    name.push('"');
                    chars.next();
                }
                '"' => {
                    end = i + 1;
                    break;
                }
                c => name.push(c),
            }
        }
        out.push_str(&crate::read::calls::quote_ident(&name));
        rest = &after[end.min(after.len())..];
    }
    out.push_str(rest);
    out
}

/// Each call of a question or an expression marked with its place, the order a walk of its tree
/// meets the calls in, so that another reading of the same words finds each call again by it.
pub(crate) fn placed<V: VisitMut>(v: &mut V) {
    struct Placing(u64);
    impl VisitorMut for Placing {
        type Break = ();
        fn pre_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
            if let Expr::Function(f) = e {
                self.0 += 1;
                if let Some(ObjectNamePart::Identifier(i)) = f.name.0.last_mut() {
                    let at = Location::new(0, self.0);
                    i.span = Span::new(at, at);
                }
            }
            ControlFlow::Continue(())
        }
    }
    let _ = v.visit(&mut Placing(0));
}

/// The place `placed` marked a call with; none where it marked none.
pub(crate) fn place_of(f: &sqlparser::ast::Function) -> Option<u64> {
    match f.name.0.last()? {
        ObjectNamePart::Identifier(i) if i.span.start.line == 0 && i.span.start.column > 0 => {
            Some(i.span.start.column)
        }
        _ => None,
    }
}

/// An expression with its names written by the schemas they find; whether any was.
pub(crate) fn expr(names: &Names, e: &mut Expr) -> bool {
    placed(e);
    let mut p = Pinning {
        names,
        with: Vec::new(),
        changed: false,
    };
    let _ = e.visit(&mut p);
    p.changed
}

/// A question with its names written by the schemas they find, a WITH query's name left as
/// written; whether any was.
pub(crate) fn query(names: &Names, q: &mut Query) -> bool {
    placed(q);
    let mut p = Pinning {
        names,
        with: Vec::new(),
        changed: false,
    };
    let _ = q.visit(&mut p);
    p.changed
}

/// An expression kept as text with its names written by the schemas they find, as sqlparser
/// prints it; the text as written where none is, or it is not read.
pub(crate) fn expr_text(names: &Names, text: &str) -> String {
    let Ok(mut e) = crate::deparse::parse_expr(text) else {
        return text.to_string();
    };
    match expr(names, &mut e) {
        true => crate::read::image::written(&e),
        false => text.to_string(),
    }
}

/// A statement kept as text with its names written by the schemas they find, as sqlparser prints
/// it; the text as written where none is, or it is not read.
pub(crate) fn statement_text(names: &Names, text: &str) -> String {
    let Ok(mut parsed) = crate::read::image::parse_sql(text) else {
        return text.to_string();
    };
    let [one] = parsed.as_mut_slice() else {
        return text.to_string();
    };
    let changed = match &mut *one {
        Statement::Query(q) => query(names, q),
        other => {
            placed(other);
            let mut p = Pinning {
                names,
                with: Vec::new(),
                changed: false,
            };
            let _ = other.visit(&mut p);
            p.changed
        }
    };
    match changed {
        true => crate::read::image::written(&*one),
        false => text.to_string(),
    }
}

/// A relation of the file renamed, as the names stored beside it find it: its schema, and its name
/// before and after.
pub(crate) struct Renamed<'a> {
    pub schema: &'a str,
    pub from: &'a str,
    pub to: &'a str,
}

struct Renaming<'a> {
    renamed: &'a Renamed<'a>,
    /// For each query entered, whether a column qualified by the relation's old name is its.
    scopes: Vec<bool>,
    changed: bool,
}

impl Renaming<'_> {
    fn is_it(&self, name: &ObjectName) -> bool {
        match name.0.as_slice() {
            [ObjectNamePart::Identifier(s), ObjectNamePart::Identifier(n)] => {
                crate::catalog::ident(s) == self.renamed.schema
                    && crate::catalog::ident(n) == self.renamed.from
            }
            _ => false,
        }
    }

    fn new_name(&self) -> Ident {
        Ident::with_quote('"', self.renamed.to)
    }

    /// A relation's name as text, as a stored expression keeps it written by its schema, written
    /// by the new name where it names the relation.
    fn literal(&mut self, e: &mut Expr) {
        let mut e = e;
        while let Expr::Nested(x) | Expr::Cast { expr: x, .. } = e {
            e = x;
        }
        let Expr::Value(v) = e else {
            return;
        };
        let Value::SingleQuotedString(text) = &mut v.value else {
            return;
        };
        let Some(parts) = crate::regs::split_name(text) else {
            return;
        };
        if let [s, n] = parts.as_slice() {
            if s == self.renamed.schema && n == self.renamed.from {
                let q = crate::read::calls::quote_ident;
                *text = format!("{}.{}", q(s), q(self.renamed.to));
                self.changed = true;
            }
        }
    }

    /// Whether a query's FROM reads the relation by its own name, so that a column it qualifies by
    /// that name is the relation's (true), or names another so, which hides it (false); none where
    /// it names nothing so.
    fn reads(&self, q: &Query) -> Option<bool> {
        let sqlparser::ast::SetExpr::Select(s) = q.body.as_ref() else {
            return None;
        };
        let from = self.renamed.from;
        let mut found = None;
        let factors = s
            .from
            .iter()
            .flat_map(|t| std::iter::once(&t.relation).chain(t.joins.iter().map(|j| &j.relation)));
        for f in factors {
            use sqlparser::ast::TableFactor;
            let (alias, name) = match f {
                TableFactor::Table { name, alias, .. } => (alias.as_ref(), Some(name)),
                TableFactor::Derived { alias, .. } | TableFactor::Function { alias, .. } => {
                    (alias.as_ref(), None)
                }
                _ => continue,
            };
            match (alias, name) {
                (Some(a), _) if crate::catalog::ident(&a.name) == from => found = Some(false),
                (None, Some(n)) if self.is_it(n) => found = Some(true),
                (None, Some(n)) if n.0.last().and_then(|p| p.as_ident()).is_some_and(|i| {
                    crate::catalog::ident(i) == from
                }) =>
                {
                    found = Some(false)
                }
                _ => {}
            }
        }
        found
    }
}

impl VisitorMut for Renaming<'_> {
    type Break = ();

    fn pre_visit_query(&mut self, q: &mut Query) -> ControlFlow<()> {
        let outer = self.scopes.last().copied().unwrap_or(false);
        let here = self.reads(q).unwrap_or(outer);
        self.scopes.push(here);
        if here {
            if let sqlparser::ast::SetExpr::Select(s) = q.body.as_mut() {
                use sqlparser::ast::{SelectItem, SelectItemQualifiedWildcardKind as Kind};
                for item in &mut s.projection {
                    if let SelectItem::QualifiedWildcard(Kind::ObjectName(n), _) = item {
                        if let [ObjectNamePart::Identifier(i)] = n.0.as_mut_slice() {
                            if crate::catalog::ident(i) == self.renamed.from {
                                *i = Ident::with_quote('"', self.renamed.to);
                                self.changed = true;
                            }
                        }
                    }
                }
            }
        }
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, _: &mut Query) -> ControlFlow<()> {
        self.scopes.pop();
        ControlFlow::Continue(())
    }

    fn pre_visit_relation(&mut self, name: &mut ObjectName) -> ControlFlow<()> {
        if self.is_it(name) {
            if let Some(ObjectNamePart::Identifier(n)) = name.0.last_mut() {
                *n = self.new_name();
                self.changed = true;
            }
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
        // A name read as a regclass: a sequence call's first argument, or text cast to regclass.
        let regclass = |dt: &DataType| {
            matches!(dt, DataType::Regclass)
                || matches!(dt, DataType::Custom(n, _) if crate::catalog::object_name(n) == "regclass")
        };
        match e {
            Expr::Function(f) => {
                let called = crate::catalog::object_name(&f.name);
                let sequence = matches!(
                    called.trim_start_matches("pg_catalog."),
                    "nextval" | "currval" | "setval"
                );
                if let FunctionArguments::List(l) = &mut f.args {
                    if let Some(FunctionArg::Unnamed(FunctionArgExpr::Expr(a))) =
                        l.args.first_mut().filter(|_| sequence)
                    {
                        self.literal(a);
                    }
                }
            }
            Expr::Cast {
                expr, data_type, ..
            } if regclass(data_type) => self.literal(expr),
            _ => {}
        }
        if !self.scopes.last().copied().unwrap_or(false) {
            return ControlFlow::Continue(());
        }
        let Expr::CompoundIdentifier(parts) = e else {
            return ControlFlow::Continue(());
        };
        let from = self.renamed.from;
        let at = match parts.as_slice() {
            [q, _] if crate::catalog::ident(q) == from => Some(0),
            [s, q, _]
                if crate::catalog::ident(s) == self.renamed.schema
                    && crate::catalog::ident(q) == from =>
            {
                Some(1)
            }
            _ => None,
        };
        if let Some(at) = at {
            parts[at] = self.new_name();
            self.changed = true;
        }
        ControlFlow::Continue(())
    }
}

/// A stored expression with the relation renamed where its subqueries read it; whether they did.
pub(crate) fn expr_renamed(renamed: &Renamed, e: &mut Expr) -> bool {
    let mut r = Renaming {
        renamed,
        scopes: Vec::new(),
        changed: false,
    };
    let _ = e.visit(&mut r);
    r.changed
}

/// A stored statement or expression kept as text with the relation renamed, as sqlparser prints
/// it; the text as written where it does not read the relation, or is not read.
pub(crate) fn text_renamed(renamed: &Renamed, text: &str) -> String {
    if let Some(e) = crate::ddl::returned(text) {
        let r = text_renamed(renamed, e);
        return match r == e {
            true => text.to_string(),
            false => format!("RETURN {r}"),
        };
    }
    if let Ok(mut parsed) = crate::read::image::parse_sql(text) {
        if let [one] = parsed.as_mut_slice() {
            let mut r = Renaming {
                renamed,
                scopes: Vec::new(),
                changed: false,
            };
            let _ = one.visit(&mut r);
            return match r.changed {
                true => crate::read::image::written(&*one),
                false => text.to_string(),
            };
        }
    }
    let Ok(mut e) = crate::deparse::parse_expr(text) else {
        return text.to_string();
    };
    match expr_renamed(renamed, &mut e) {
        true => crate::read::image::written(&e),
        false => text.to_string(),
    }
}

/// A column of one table renamed in an expression over that table's columns alone: each name of it,
/// alone or after the table's name.
struct ColumnRenaming<'a> {
    table: &'a str,
    from: &'a str,
    to: &'a str,
    changed: bool,
}

impl VisitorMut for ColumnRenaming<'_> {
    type Break = ();

    fn pre_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
        let to = match crate::read::calls::quote_ident(self.to) == self.to {
            true => Ident::new(self.to),
            false => Ident::with_quote('"', self.to),
        };
        match e {
            Expr::Identifier(i) if crate::catalog::ident(i) == self.from => {
                *i = to;
                self.changed = true;
            }
            Expr::CompoundIdentifier(parts) => {
                if let [.., t, c] = parts.as_mut_slice() {
                    if crate::catalog::ident(t) == self.table && crate::catalog::ident(c) == self.from {
                        *c = to;
                        self.changed = true;
                    }
                }
            }
            _ => {}
        }
        ControlFlow::Continue(())
    }
}

/// An expression over the columns of the table `table` alone (a CHECK, a generation, an index's key
/// or predicate) with its column `from` named `to`; whether it named it.
pub(crate) fn column_renamed(e: &mut Expr, table: &str, from: &str, to: &str) -> bool {
    let mut r = ColumnRenaming {
        table,
        from,
        to,
        changed: false,
    };
    let _ = e.visit(&mut r);
    r.changed
}

/// `column_renamed` of an expression kept as text: a bare column's name, or the expression printed
/// again where it named the column; the text as written otherwise.
pub(crate) fn column_text_renamed(text: &str, table: &str, from: &str, to: &str) -> String {
    let Ok(mut e) = crate::deparse::parse_expr(text) else {
        return text.to_string();
    };
    if let Expr::Identifier(i) = &e {
        if crate::catalog::ident(i) == from {
            return to.to_string();
        }
    }
    match column_renamed(&mut e, table, from, to) {
        true => crate::read::image::written(&e),
        false => text.to_string(),
    }
}
