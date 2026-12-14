//! The pg_get_function_* functions over a snail's catalog: a function's arguments, result and
//! definition as PostgreSQL 18's ruleutils.c prints them from its pg_proc row, the file's own or
//! a built-in's. A built-in's argument defaults and SQL body are parse trees the snail does not
//! carry; for the functions that have them, the text PostgreSQL printed is carried instead.

use super::cat::{self, Cat};
use super::print::{format_type_be, quote, Printer};
use crate::{Error, Result};
use std::collections::HashMap;

type Raw = HashMap<&'static str, Option<String>>;

/// A function's pg_proc row, what the printers read of it.
struct Proc {
    oid: u32,
    name: String,
    namespace: u32,
    lang: u32,
    kind: char,
    strict: bool,
    secdef: bool,
    leakproof: bool,
    retset: bool,
    volatile: char,
    parallel: char,
    cost: f64,
    rows: f64,
    support: u32,
    nargdefaults: usize,
    rettype: u32,
    argtypes: Vec<u32>,
    allargtypes: Option<Vec<u32>>,
    argmodes: Option<Vec<char>>,
    argnames: Option<Vec<String>>,
    src: String,
    bin: Option<String>,
    /// Each setting its SET clauses hold, as proconfig keeps it: `name=value`.
    config: Option<Vec<String>>,
    built_in: bool,
}

/// The elements of an array as COPY's text writes it, `{a,"b c"}`.
fn elements(s: &str) -> Vec<String> {
    cat::text_elements(s)
}

fn proc_of(cat: &Cat, oid: u32) -> Option<Proc> {
    let is = |r: &&Raw| r.get("oid").cloned().flatten().and_then(|s| s.parse::<u32>().ok()) == Some(oid);
    let own = match oid >= crate::oids::FIRST {
        true => crate::pgcatalog::file_rows(cat.catalog, "pg_proc").iter().find(is).cloned(),
        false => None,
    };
    let (r, built_in) = match own {
        Some(r) => (r, false),
        None => (crate::pgcatalog::built_in_by("pg_proc", "oid", oid, cat.release)?, true),
    };
    let f = |k: &str| r.get(k).cloned().flatten();
    let num = |k: &str| f(k).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    let truth = |k: &str| f(k).as_deref() == Some("t");
    let letter = |k: &str| f(k).and_then(|s| s.chars().next()).unwrap_or(' ');
    let oids = |s: String| -> Vec<u32> { s.split([' ', ',', '{', '}']).filter_map(|x| x.parse().ok()).collect() };
    Some(Proc {
        oid,
        name: f("proname").unwrap_or_default(),
        namespace: num("pronamespace"),
        lang: num("prolang"),
        kind: letter("prokind"),
        strict: truth("proisstrict"),
        secdef: truth("prosecdef"),
        leakproof: truth("proleakproof"),
        retset: truth("proretset"),
        volatile: letter("provolatile"),
        parallel: letter("proparallel"),
        cost: f("procost").and_then(|s| s.parse().ok()).unwrap_or(0.0),
        rows: f("prorows").and_then(|s| s.parse().ok()).unwrap_or(0.0),
        support: num("prosupport"),
        nargdefaults: num("pronargdefaults") as usize,
        rettype: num("prorettype"),
        argtypes: f("proargtypes").map(oids).unwrap_or_default(),
        allargtypes: f("proallargtypes").map(oids),
        argmodes: f("proargmodes").map(|s| elements(&s).iter().filter_map(|m| m.chars().next()).collect()),
        argnames: f("proargnames").map(|s| elements(&s)),
        src: f("prosrc").unwrap_or_default(),
        bin: f("probin"),
        config: f("proconfig").map(|s| elements(&s)),
        built_in,
    })
}

/// PostgreSQL's text carried for a built-in, under a key `pgcatalog.nu` drew it by.
fn carried(cat: &Cat, key: &str) -> Option<String> {
    crate::read::sysviews::carried_definition(key, cat.release)
}

/// An ordered-set aggregate's direct arguments, which print before `ORDER BY`.
fn direct_arguments(cat: &Cat, p: &Proc) -> Option<usize> {
    if p.kind != 'a' {
        return None;
    }
    let r = crate::pgcatalog::built_in_by("pg_aggregate", "aggfnoid", p.oid, cat.release)?;
    let kind = r.get("aggkind").cloned().flatten()?;
    if kind != "o" && kind != "h" {
        return None;
    }
    r.get("aggnumdirectargs").cloned().flatten()?.parse().ok()
}

/// print_function_arguments: the arguments, those of `TABLE` alone where `table`, each default
/// where `defaults`; and how many were printed.
fn arguments(cat: &Cat, p: &Proc, table: bool, defaults: bool) -> Result<(String, usize)> {
    if defaults && p.nargdefaults > 0 && !p.built_in {
        return own_arguments(cat, p);
    }
    if defaults && p.nargdefaults > 0 {
        let text = carried(cat, &format!("fnargs {}", p.oid)).ok_or_else(|| {
            Error::new(format!(
                "{}'s argument defaults are a parse tree the snail does not carry",
                p.name
            ))
        })?;
        let n = text.split(", ").filter(|a| !a.is_empty()).count();
        return Ok((text, n));
    }
    let types = p.allargtypes.clone().unwrap_or_else(|| p.argtypes.clone());
    let order_by_at = direct_arguments(cat, p);
    let mut out = String::new();
    let mut printed = 0;
    let mut i = 0;
    while i < types.len() {
        let mode = p.argmodes.as_ref().and_then(|m| m.get(i).copied()).unwrap_or('i');
        let word = match mode {
            'i' if p.kind == 'p' => "IN ",
            'i' | 't' => "",
            'b' => "INOUT ",
            'o' => "OUT ",
            'v' => "VARIADIC ",
            other => return Err(Error::new(format!("invalid parameter mode '{other}'"))),
        };
        if table != (mode == 't') {
            i += 1;
            continue;
        }
        if Some(printed) == order_by_at {
            if printed > 0 {
                out.push(' ');
            }
            out.push_str("ORDER BY ");
        } else if printed > 0 {
            out.push_str(", ");
        }
        out.push_str(word);
        if let Some(n) = p.argnames.as_ref().and_then(|n| n.get(i)).filter(|n| !n.is_empty()) {
            out.push_str(&format!("{} ", quote(n)));
        }
        out.push_str(&format_type_be(cat, types[i]));
        printed += 1;
        // A hypothetical-set aggregate's last argument prints again after ORDER BY.
        if Some(printed) == order_by_at && i == types.len() - 1 {
            continue;
        }
        i += 1;
    }
    Ok((out, printed))
}

/// print_function_arguments of a function of the file's: each parameter, its mode and its name
/// where it has them, and the DEFAULTs of the last inputs, printed from their trees.
fn own_arguments(cat: &Cat, p: &Proc) -> Result<(String, usize)> {
    let texts = own_defaults(cat, p)?;
    let lack = p.argtypes.len().saturating_sub(texts.len());
    let types = p.allargtypes.clone().unwrap_or_else(|| p.argtypes.clone());
    let mut out = Vec::with_capacity(types.len());
    let mut input = 0;
    for (i, &t) in types.iter().enumerate() {
        let mode = p.argmodes.as_ref().and_then(|m| m.get(i).copied()).unwrap_or('i');
        let mut s = match mode {
            't' => continue,
            'i' if p.kind == 'p' => "IN ",
            'b' => "INOUT ",
            'o' => "OUT ",
            'v' => "VARIADIC ",
            _ => "",
        }
        .to_string();
        if let Some(n) = p.argnames.as_ref().and_then(|n| n.get(i)).filter(|n| !n.is_empty()) {
            s.push_str(&format!("{} ", quote(n)));
        }
        s.push_str(&format_type_be(cat, t));
        if mode != 'o' {
            if input >= lack {
                s.push_str(&format!(" DEFAULT {}", texts[input - lack]));
            }
            input += 1;
        }
        out.push(s);
    }
    let n = out.len();
    Ok((out.join(", "), n))
}

/// A function of the file's DEFAULTs, each as deparse_expression prints it.
fn own_defaults(cat: &Cat, p: &Proc) -> Result<Vec<String>> {
    let Some(f) = super::function_of(cat.catalog, p.oid) else {
        return Ok(Vec::new());
    };
    super::defaults_of(cat, f)?
        .iter()
        .map(|n| super::plain_text(cat, n))
        .collect()
}

/// A body's parameters' types, one of a domain the domain's, so a call over it chooses as the call
/// does.
fn parameter_types(cat: &Cat, f: &crate::catalog::Function) -> Vec<u32> {
    let domain = |i: usize| {
        let d = f.arg_domains.get(i).cloned().flatten()?;
        cat.catalog.oids.of(&crate::oids::Object::Type(crate::oids::full(&d)))
    };
    f.args
        .iter()
        .enumerate()
        .map(|(i, &t)| domain(i).unwrap_or_else(|| crate::pgcatalog::type_oid_of(cat.catalog, t, None)))
        .collect()
}

/// A function of the file's body in SQL's own words read as its CREATE FUNCTION reads it: its one
/// statement over the parameters of the types it declares, a parameter named by its name read as
/// `$n`, and a select list's column keeping the name its words give it; a RETURN's one target
/// unnamed.
pub(crate) fn body_query(cat: &Cat, f: &crate::catalog::Function) -> Result<super::query::Query> {
    use sqlparser::ast as A;
    let (text, is_return) = match f.form {
        crate::catalog::BodyForm::Return => (format!("SELECT {}", f.statement), true),
        _ => match crate::ddl::returned(&f.statement) {
            Some(e) => (format!("SELECT {e}"), true),
            None => (f.statement.clone(), false),
        },
    };
    let spelled = crate::read::spelled::spelled(&text)?;
    let parsed = crate::read::image::parse_sql(&spelled)?;
    let q = match parsed.as_slice() {
        [A::Statement::Query(q)] => q,
        [st @ (A::Statement::Insert(_) | A::Statement::Update(_) | A::Statement::Delete(_))] => {
            return body_write(cat, f, st.clone());
        }
        _ => return Err(Error::new(format!("{}'s body is not one question", f.name))),
    };
    let mut q = (**q).clone();
    crate::pinned::placed(&mut q);
    if !is_return {
        if let A::SetExpr::Select(s) = q.body.as_mut() {
            for item in &mut s.projection {
                if let A::SelectItem::UnnamedExpr(e) = item {
                    let (name, _) = super::query::figure(cat, e, None);
                    if name != "?column?" {
                        *item = A::SelectItem::ExprWithAlias {
                            expr: e.clone(),
                            alias: A::Ident::with_quote('"', name),
                        };
                    }
                }
            }
        }
    }
    // A subquery's column keeps the name its words give it, a parameter's among them.
    let _ = A::VisitMut::visit(&mut q, &mut Figured { cat, depth: 0 });
    let relations = crate::read::own::relations_of(cat.catalog);
    crate::read::own::parameters_named(&mut q, &f.name, &f.arg_names, &f.args, Some(&relations), &|n| {
        A::Expr::Value(A::Value::Placeholder(format!("${n}")).with_empty_span())
    });
    let _declared = super::params::declared(parameter_types(cat, f));
    let mut query = super::query::analyze(cat, &q, None, true)?;
    if is_return {
        query.is_return = true;
        for t in &mut query.targets {
            t.name = None;
        }
    }
    Ok(query)
}

/// A body's statement that writes, read as its CREATE FUNCTION reads it: over the parameters of the
/// types it declares, a parameter named by its name read as `$n`, a subquery's column keeping the
/// name its words give it.
fn body_write(cat: &Cat, f: &crate::catalog::Function, mut st: sqlparser::ast::Statement) -> Result<super::query::Query> {
    use sqlparser::ast as A;
    let _ = A::VisitMut::visit(&mut st, &mut Figured { cat, depth: 0 });
    let relations = Some(&crate::read::own::relations_of(cat.catalog));
    crate::read::own::parameters_named(&mut st, &f.name, &f.arg_names, &f.args, relations, &|n| {
        A::Expr::Value(A::Value::Placeholder(format!("${n}")).with_empty_span())
    });
    let _declared = super::params::declared(parameter_types(cat, f));
    super::query::statement(cat, &st)
}

/// Each select list's column inside a body's statement named as FigureColname names it from the
/// words written, before a parameter's name in it is read as `$n`.
struct Figured<'a> {
    cat: &'a Cat<'a>,
    depth: usize,
}

impl sqlparser::ast::VisitorMut for Figured<'_> {
    type Break = ();

    fn pre_visit_query(&mut self, q: &mut sqlparser::ast::Query) -> std::ops::ControlFlow<()> {
        use sqlparser::ast as A;
        fn named(cat: &Cat, body: &mut A::SetExpr) {
            match body {
                A::SetExpr::Select(s) => {
                    for item in &mut s.projection {
                        if let A::SelectItem::UnnamedExpr(e) = item {
                            let (name, _) = super::query::figure(cat, e, None);
                            if name != "?column?" {
                                *item = A::SelectItem::ExprWithAlias {
                                    expr: e.clone(),
                                    alias: A::Ident::with_quote('"', name),
                                };
                            }
                        }
                    }
                }
                A::SetExpr::SetOperation { left, right, .. } => {
                    named(cat, left);
                    named(cat, right);
                }
                _ => {}
            }
        }
        self.depth += 1;
        if self.depth > 1 {
            named(self.cat, &mut q.body);
        }
        std::ops::ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, _: &mut sqlparser::ast::Query) -> std::ops::ControlFlow<()> {
        self.depth -= 1;
        std::ops::ControlFlow::Continue(())
    }
}

/// print_function_sqlbody of a function of the file's: RETURN and its expression, or BEGIN ATOMIC,
/// its statement and END; none for a body written as a string.
fn own_sqlbody(cat: &Cat, p: &Proc) -> Result<Option<String>> {
    let Some(f) = super::function_of(cat.catalog, p.oid) else {
        return Ok(None);
    };
    if f.form == crate::catalog::BodyForm::Quoted {
        return Ok(None);
    }
    let atomic = f.form == crate::catalog::BodyForm::Atomic;
    let q = std::rc::Rc::new(body_query(cat, f)?);
    let mut printer = Printer {
        cat,
        paren: false,
        indent: atomic,
        level: 0,
        buf: String::new(),
        relations: Vec::new(),
        q: super::viewdef::Ctx {
            function: Some(std::rc::Rc::new((p.name.clone(), p.argnames.clone()))),
            ..Default::default()
        },
    };
    if atomic {
        printer.buf.push_str("BEGIN ATOMIC\n");
        for statement in &f.before {
            let earlier = crate::catalog::Function {
                statement: statement.clone(),
                ..f.clone()
            };
            printer.query_def(std::rc::Rc::new(body_query(cat, &earlier)?), None, false, 1)?;
            printer.buf.push_str(";\n");
        }
    }
    printer.query_def(q, None, false, if atomic { 1 } else { 0 })?;
    if atomic {
        printer.buf.push_str(";\nEND");
    }
    Ok(Some(printer.buf))
}

/// A function of the file's body in SQL's own words printed plain as `own_sqlbody` prints it, with
/// no RETURN, or BEGIN ATOMIC and END, around it: what the function keeps once a column its body
/// reads is renamed.
pub(crate) fn body_text(cat: &Cat, f: &crate::catalog::Function) -> Result<String> {
    let names = f
        .arg_names
        .iter()
        .any(Option::is_some)
        .then(|| f.arg_names.iter().map(|n| n.clone().unwrap_or_default()).collect());
    let own = crate::oids::parts(&crate::oids::full(&f.name)).1.to_string();
    let q = std::rc::Rc::new(body_query(cat, f)?);
    let mut printer = Printer {
        cat,
        paren: false,
        indent: false,
        level: 0,
        buf: String::new(),
        relations: Vec::new(),
        q: super::viewdef::Ctx {
            function: Some(std::rc::Rc::new((own, names))),
            wrap: -1,
            ..Default::default()
        },
    };
    printer.query_def(q, None, false, 0)?;
    let text = printer.buf.trim();
    Ok(text.strip_prefix("RETURN ").unwrap_or(text).to_string())
}

/// The tree of a function of the file's body, read as `body_query` reads it: what pg_depend
/// records the function depends on. None for a routine returning void whose last statement is
/// not a question, which deparse does not read.
pub(crate) fn own_body(cat: &Cat, f: &crate::catalog::Function) -> Result<Option<super::query::Query>> {
    let writes = || {
        let parsed = crate::read::image::parse_sql(&f.statement).unwrap_or_default();
        use sqlparser::ast::Statement as S;
        matches!(parsed.as_slice(), [S::Insert(_) | S::Update(_) | S::Delete(_)])
    };
    match f.form {
        crate::catalog::BodyForm::Quoted => Ok(None),
        _ if matches!(f.body, sqlparser::ast::Expr::Value(_)) && f.kind == 'p' && !writes() => Ok(None),
        _ => body_query(cat, f).map(Some),
    }
}

/// The trees of every statement of a function of the file's body, read as `own_body` reads its
/// last: those before it first.
pub(crate) fn own_bodies(cat: &Cat, f: &crate::catalog::Function) -> Result<Vec<super::query::Query>> {
    let mut out = Vec::new();
    if f.form == crate::catalog::BodyForm::Atomic {
        for s in &f.before {
            let earlier = crate::catalog::Function {
                statement: s.clone(),
                ..f.clone()
            };
            out.push(body_query(cat, &earlier)?);
        }
    }
    out.extend(own_body(cat, f)?);
    Ok(out)
}

/// print_function_rettype.
fn result_type(cat: &Cat, p: &Proc) -> Result<String> {
    if p.retset {
        let (table, n) = arguments(cat, p, true, false)?;
        if n > 0 {
            return Ok(format!("TABLE({table})"));
        }
        return Ok(format!("SETOF {}", format_type_be(cat, p.rettype)));
    }
    Ok(format_type_be(cat, p.rettype))
}

/// A float4 as `%g` prints it.
fn g(x: f64) -> String {
    if x == x.trunc() && x.abs() < 1e6 {
        format!("{}", x as i64)
    } else {
        let s = format!("{x:e}");
        match s.split_once('e') {
            Some((m, e)) => {
                let e: i32 = e.parse().unwrap_or(0);
                if (-4..6).contains(&e) {
                    format!("{x}")
                } else {
                    format!("{m}e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs())
                }
            }
            None => s,
        }
    }
}

fn language(cat: &Cat, oid: u32) -> String {
    crate::pgcatalog::built_in("pg_language", cat.release)
        .iter()
        .find(|r| r.get("oid").cloned().flatten().and_then(|s| s.parse::<u32>().ok()) == Some(oid))
        .and_then(|r| r.get("lanname").cloned().flatten())
        .unwrap_or_else(|| oid.to_string())
}

/// pg_get_functiondef.
fn functiondef(cat: &Cat, p: &Proc) -> Result<String> {
    if p.kind == 'a' {
        return Err(Error::new(format!("\"{}\" is an aggregate function", p.name)));
    }
    if p.built_in {
        if let Some(t) = carried(cat, &format!("fndef {}", p.oid)) {
            return Ok(t);
        }
    }
    let function = p.kind != 'p';
    let mut buf = format!(
        "CREATE OR REPLACE {} {}.{}(",
        if function { "FUNCTION" } else { "PROCEDURE" },
        quote(&cat.namespace(p.namespace)),
        quote(&p.name)
    );
    buf.push_str(&arguments(cat, p, false, true)?.0);
    buf.push_str(")\n");
    if function {
        buf.push_str(&format!(" RETURNS {}\n", result_type(cat, p)?));
    }
    buf.push_str(&format!(" LANGUAGE {}\n", quote(&language(cat, p.lang))));
    let before = buf.len();
    if p.kind == 'w' {
        buf.push_str(" WINDOW");
    }
    match p.volatile {
        'i' => buf.push_str(" IMMUTABLE"),
        's' => buf.push_str(" STABLE"),
        _ => {}
    }
    match p.parallel {
        's' => buf.push_str(" PARALLEL SAFE"),
        'r' => buf.push_str(" PARALLEL RESTRICTED"),
        _ => {}
    }
    if p.strict {
        buf.push_str(" STRICT");
    }
    if p.secdef {
        buf.push_str(" SECURITY DEFINER");
    }
    if p.leakproof {
        buf.push_str(" LEAKPROOF");
    }
    let cost = if p.lang == 12 || p.lang == 13 { 1.0 } else { 100.0 };
    if p.cost != cost {
        buf.push_str(&format!(" COST {}", g(p.cost)));
    }
    if p.rows > 0.0 && p.rows != 1000.0 {
        buf.push_str(&format!(" ROWS {}", g(p.rows)));
    }
    if p.support != 0 {
        let printer = Printer {
            cat,
            paren: false,
            indent: false,
            level: 0,
            buf: String::new(),
            relations: Vec::new(),
            q: Default::default(),
        };
        buf.push_str(&format!(" SUPPORT {}", printer.function_name(p.support, &[cat::INTERNAL])));
    }
    if buf.len() != before {
        buf.push('\n');
    }
    // Each setting on its line, a list's elements each quoted.
    for item in p.config.iter().flatten() {
        let (name, value) = item.split_once('=').unwrap_or((item, ""));
        let quoted: Vec<String> = match crate::read::settings::quotes_a_list(name) {
            true => crate::path::values_listed(value)
                .ok_or_else(|| Error::new("invalid list syntax in proconfig item"))?
                .iter()
                .map(|v| super::print::literal(v))
                .collect(),
            false => vec![super::print::literal(value)],
        };
        buf.push_str(&format!(" SET {} TO {}\n", quote(name), quoted.join(", ")));
    }
    if !p.built_in && p.lang == 14 {
        if let Some(body) = own_sqlbody(cat, p)? {
            buf.push_str(&body);
            buf.push('\n');
            return Ok(buf);
        }
    }
    if p.lang == 14 && p.src.is_empty() {
        return Err(Error::new(format!("{}'s SQL body is a parse tree the snail does not carry", p.name)));
    }
    buf.push_str("AS ");
    if let Some(bin) = &p.bin {
        buf.push_str(&format!("{}, ", super::print::literal(bin)));
    }
    let mut quote = format!("${}", if function { "function" } else { "procedure" });
    while p.src.contains(&quote) {
        quote.push('x');
    }
    quote.push('$');
    buf.push_str(&format!("{quote}{}{quote}\n", p.src));
    Ok(buf)
}

/// The functions this module answers, by name.
pub(crate) fn is_function_printer(name: &str) -> bool {
    matches!(
        name,
        "pg_get_function_arguments"
            | "pg_get_function_identity_arguments"
            | "pg_get_function_result"
            | "pg_get_function_arg_default"
            | "pg_get_functiondef"
            | "pg_get_function_sqlbody"
    )
}

/// One of the pg_get_function_* functions of a function's OID: its text, None where PostgreSQL's
/// is NULL.
pub(crate) fn printed(cat: &Cat, name: &str, oid: u32, nth: Option<i64>) -> Result<Option<String>> {
    let Some(p) = proc_of(cat, oid) else {
        return Ok(None);
    };
    Ok(match name {
        "pg_get_function_arguments" => Some(arguments(cat, &p, false, true)?.0),
        "pg_get_function_identity_arguments" => Some(arguments(cat, &p, false, false)?.0),
        "pg_get_function_result" => (p.kind != 'p').then(|| result_type(cat, &p)).transpose()?,
        "pg_get_functiondef" => Some(functiondef(cat, &p)?),
        "pg_get_function_sqlbody" => {
            if p.built_in {
                carried(cat, &format!("fnbody {}", p.oid))
            } else {
                own_sqlbody(cat, &p)?
            }
        }
        "pg_get_function_arg_default" => {
            let n = nth.unwrap_or(0);
            let types = p.allargtypes.as_ref().unwrap_or(&p.argtypes);
            let input = |i: usize| matches!(p.argmodes.as_ref().and_then(|m| m.get(i)), None | Some('i' | 'b' | 'v'));
            if n < 1 || n as usize > types.len() || !input(n as usize - 1) || p.nargdefaults == 0 {
                None
            } else if p.built_in {
                carried(cat, &format!("fndefault {} {n}", p.oid))
            } else {
                let texts = own_defaults(cat, &p)?;
                let lack = types.len().saturating_sub(texts.len());
                (n as usize > lack).then(|| texts[n as usize - lack - 1].clone())
            }
        }
        _ => None,
    })
}
