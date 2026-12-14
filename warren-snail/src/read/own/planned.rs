//! A call of one of the file's functions as 18.6's planner meets it, before any row is read: a body
//! made under check_function_bodies off read where the planner reads it, and refused where that
//! reading refuses it. Inlining a call (inline_function) reads the body whole; then, where it is
//! one statement, analyzes it; then, where it is one plain expression, holds it to what the
//! function returns. Evaluating an immutable call of constants (evaluate_function) runs the body:
//! read whole as the call starts, each statement analyzed where it stands.

use super::{by_key, returns_unmatched};
use crate::catalog::Function;
use crate::deparse::cat::Cat;
use crate::deparse::query::Query;
use crate::{Error, Result};

/// Why 18.6 refuses a call of `f` as its planner inlines it: none where it does not try (a
/// procedure, a set, a record of OUT parameters, SECURITY DEFINER, a SET), or reads the body.
pub(crate) fn inlining_refused(cat: &Cat, f: &Function) -> Option<Error> {
    if f.kind != 'f' || f.definer || f.retset || !f.config.is_empty() || f.outputs.len() > 1 {
        return None;
    }
    refused(cat, f, "during inlining", "during inlining", true)
}

/// Why 18.6 refuses a call of `f` it evaluates once, immutable and given constants alone.
pub(crate) fn evaluated_refused(cat: &Cat, f: &Function) -> Option<Error> {
    let at = format!("statement {}", f.before.len() + 1);
    refused(cat, f, "during startup", &at, false)
}

/// The refusal of a body made unread or unchecked: at `parsing` where its words do not
/// read, else at `analyzing`; held to what it returns only where it is one plain expression, and
/// where `plain` asks it, only where the planner would inline it.
fn refused(cat: &Cat, f: &Function, parsing: &str, analyzing: &str, plain: bool) -> Option<Error> {
    if let Some(why) = &f.unread {
        let parse = why.starts_with("syntax error") || why.starts_with("unterminated");
        return parse.then(|| in_function(&Error::new(why.clone()), f, parsing));
    }
    // A quoted body checked as it was made is read again where a relation it names is no longer
    // found as the call's search path finds it, or is found by a bare name in another schema than
    // the function's own.
    if (!f.unchecked && !(f.form == crate::catalog::BodyForm::Quoted && names_one_gone(cat, f)))
        || !f.before.is_empty()
    {
        return None;
    }
    let q = match crate::deparse::funcs::body_query(cat, f) {
        Ok(q) => q,
        Err(e) if e.sqlstate().is_some() => return Some(in_function(&e, f, analyzing)),
        Err(_) => return None,
    };
    if plain && !one_expression(cat, &q) {
        return None;
    }
    let g = by_key(&f.name, Some(&f.args))?;
    let t = g.types.get(&(&*g.body as *const sqlparser::ast::Expr)).copied();
    let why = returns_unmatched(g.returns, t.filter(|_| g.question.is_none())?)?;
    Some(in_function(&Error::new(why), f, analyzing))
}

/// Whether `f`'s body names a relation, other than a WITH query of its own, that the search path does
/// not find now, or finds by a bare name in another schema than `f`'s: a TEMP relation, or one of
/// another snail's.
fn names_one_gone(cat: &Cat, f: &Function) -> bool {
    use sqlparser::ast::{Query as Q, Visit, Visitor};
    use std::ops::ControlFlow;
    struct Gone<'c> {
        cat: &'c Cat<'c>,
        ctes: Vec<String>,
        schema: &'c str,
    }
    impl Visitor for Gone<'_> {
        type Break = ();
        fn pre_visit_query(&mut self, q: &Q) -> ControlFlow<()> {
            for c in q.with.iter().flat_map(|w| &w.cte_tables) {
                self.ctes.push(crate::deparse::analyze::folded(&c.alias.name));
            }
            ControlFlow::Continue(())
        }
        fn pre_visit_relation(&mut self, name: &sqlparser::ast::ObjectName) -> ControlFlow<()> {
            let written = crate::catalog::object_name(name);
            if self.ctes.contains(&written) {
                return ControlFlow::Continue(());
            }
            let elsewhere = |key: &str| crate::path::parts(key).0 != self.schema;
            match self.cat.catalog.relation_found(&written).map(crate::path::Found::own) {
                None => ControlFlow::Break(()),
                Some(Some(key)) if !written.contains('.') && elsewhere(&key) => ControlFlow::Break(()),
                Some(_) => ControlFlow::Continue(()),
            }
        }
    }
    let Ok(spelled) = crate::read::spelled::spelled(&f.statement) else {
        return false;
    };
    let Ok(parsed) = crate::read::image::parse_sql(&spelled) else {
        return false;
    };
    let schema = crate::path::parts(&f.name).0;
    let mut gone = Gone { cat, ctes: Vec::new(), schema };
    parsed.visit(&mut gone).is_break()
}

/// Whether a body's question is the one expression 18.6 inlines: a SELECT of one column over no
/// relation, holding no subquery, nothing that folds rows and no clause past its select list.
fn one_expression(cat: &Cat, q: &Query) -> bool {
    use crate::deparse::analyze::Node;
    let folds = |n: &Node| {
        super::super::folded::any_node(n, &mut |x| match x {
            Node::Agg { .. } | Node::Window { .. } | Node::SubLink { .. } => true,
            Node::Func { oid, .. } => cat.proc(*oid).is_some_and(|p| p.retset),
            _ => false,
        })
    };
    q.rtable.is_empty()
        && q.from.is_empty()
        && q.quals.is_none()
        && q.ctes.is_empty()
        && q.setop.is_none()
        && q.write.is_none()
        && q.group.is_empty()
        && q.grouping_sets.is_empty()
        && q.having.is_none()
        && q.windows.is_empty()
        && q.sort.is_empty()
        && q.limit.is_none()
        && q.offset.is_none()
        && !q.distinct
        && q.distinct_on.is_empty()
        && q.targets.len() == 1
        && !q.targets.iter().any(|t| folds(&t.expr))
}

/// A refusal in a SQL function's body, with the CONTEXT 18.6 gives it at `stage`.
fn in_function(e: &Error, f: &Function, stage: &str) -> Error {
    let name = f.name.rsplit('.').next().unwrap_or(&f.name);
    let words = crate::ddl::placed(&format!("{e}\nCONTEXT:  SQL function \"{name}\" {stage}"), &f.source);
    match e.sqlstate() {
        Some(code) => Error::coded(code, words),
        None => Error::new(words),
    }
}

/// A refusal met running statement `at` of the body `source` of the function `name`, with the
/// CONTEXT 18.6 gives it.
pub(crate) fn in_statement<T>(r: Result<T>, name: &str, source: &str, at: usize) -> Result<T> {
    within(r, name, source, &format!("statement {at}"))
}

/// A refusal met folding the body `source` of the function `name` where it is inlined, with the
/// CONTEXT 18.6 gives it.
pub(crate) fn in_inlining<T>(r: Result<T>, name: &str, source: &str) -> Result<T> {
    within(r, name, source, "during inlining")
}

/// A refusal met in the body `source` of the function `name` at `stage`, with the CONTEXT 18.6 gives
/// it: a line of its own below the one a call inside it gave; one met in this body itself placed in
/// it.
fn within<T>(r: Result<T>, name: &str, source: &str, stage: &str) -> Result<T> {
    r.map_err(|mut e| {
        if e.sqlstate().is_none() {
            return e;
        }
        let name = name.rsplit('.').next().unwrap_or(name);
        let line = format!("SQL function \"{name}\" {stage}");
        if !e.0.ends_with(&line) {
            e.0 = match e.0.contains("\nCONTEXT:  ") {
                true => format!("{}\n{line}", e.0),
                false => crate::ddl::placed(&format!("{}\nCONTEXT:  {line}", e.0), source),
            };
        }
        e
    })
}
