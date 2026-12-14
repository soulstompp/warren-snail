//! A call of a built-in function in named or mixed notation, as PostgreSQL's parser reads it: its
//! arguments by place first, then each by its parameter's name, put at that parameter's place, and
//! the parameters it leaves out taking their DEFAULTs (`defaults.txt`, each release's
//! `pg_get_expr(proargdefaults, 0)` by the function's OID). The forms are the release's carried
//! pg_proc's, their parameters named by proargnames, the IN ones by proargmodes.

use crate::{Error, Result};
use sqlparser::ast::{Expr, Function, FunctionArg, FunctionArgExpr, FunctionArguments};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// A form of a function whose parameters have names: each IN parameter's name, and the DEFAULTs
/// of its last ones.
#[derive(Clone)]
struct Form {
    names: Vec<String>,
    defaults: Vec<&'static Expr>,
}

/// Each function's DEFAULTs, by its OID.
fn defaults() -> &'static HashMap<u32, Vec<Expr>> {
    static ALL: OnceLock<HashMap<u32, Vec<Expr>>> = OnceLock::new();
    ALL.get_or_init(|| {
        include_str!("../defaults.txt")
            .lines()
            .filter_map(|l| {
                let (oid, list) = l.split_once('\t')?;
                let sql = format!("SELECT {list}");
                let parsed = sqlparser::parser::Parser::parse_sql(
                    &sqlparser::dialect::PostgreSqlDialect {},
                    &sql,
                )
                .ok()?;
                let sqlparser::ast::Statement::Query(q) = parsed.into_iter().next()? else {
                    return None;
                };
                let sqlparser::ast::SetExpr::Select(s) = *q.body else {
                    return None;
                };
                let exprs = s
                    .projection
                    .into_iter()
                    .filter_map(|i| match i {
                        sqlparser::ast::SelectItem::UnnamedExpr(e) => Some(e),
                        _ => None,
                    })
                    .collect();
                Some((oid.parse().ok()?, exprs))
            })
            .collect()
    })
}

/// A text array's elements, as pg_proc's carried rows write them.
fn elements(text: &str) -> Vec<String> {
    let inner = text.trim_start_matches('{').trim_end_matches('}');
    match inner.is_empty() {
        true => Vec::new(),
        false => inner.split(',').map(|e| e.trim_matches('"').to_string()).collect(),
    }
}

/// The forms of a function of that name the release defines whose parameters have names.
fn forms(name: &str, release: u8) -> Vec<Form> {
    static ALL: OnceLock<Mutex<HashMap<u8, std::sync::Arc<HashMap<String, Vec<Form>>>>>> =
        OnceLock::new();
    let all = ALL.get_or_init(Default::default);
    let by_name = {
        let mut all = all.lock().unwrap_or_else(|e| e.into_inner());
        all.entry(release)
            .or_insert_with(|| {
                let field = |r: &HashMap<&'static str, Option<String>>, c: &str| {
                    r.get(c).cloned().flatten().unwrap_or_default()
                };
                let mut out: HashMap<String, Vec<Form>> = HashMap::new();
                for r in crate::pgcatalog::built_in("pg_proc", release) {
                    let names = elements(&field(&r, "proargnames"));
                    if names.is_empty() {
                        continue;
                    }
                    let modes = elements(&field(&r, "proargmodes"));
                    let names: Vec<String> = match modes.is_empty() {
                        true => names,
                        false => names
                            .into_iter()
                            .zip(&modes)
                            .filter(|(_, m)| matches!(m.as_str(), "i" | "b" | "v"))
                            .map(|(n, _)| n)
                            .collect(),
                    };
                    let given: usize = field(&r, "pronargdefaults").parse().unwrap_or(0);
                    let oid: u32 = field(&r, "oid").parse().unwrap_or(0);
                    let defaults = match given {
                        0 => Vec::new(),
                        _ => match defaults().get(&oid) {
                            Some(d) if d.len() == given => d.iter().collect(),
                            _ => continue,
                        },
                    };
                    out.entry(field(&r, "proname"))
                        .or_default()
                        .push(Form { names, defaults });
                }
                std::sync::Arc::new(out)
            })
            .clone()
    };
    by_name.get(name).cloned().unwrap_or_default()
}

/// Whether a call names any of its arguments.
pub(super) fn is_named(f: &Function) -> bool {
    matches!(&f.args, FunctionArguments::List(l) if l.args.iter().any(|a| !matches!(a, FunctionArg::Unnamed(_))))
}

/// A call's arguments as written: each with the name it gives it, where it gives one.
fn written(f: &Function) -> Option<Vec<(Option<String>, &Expr)>> {
    let FunctionArguments::List(l) = &f.args else {
        return None;
    };
    l.args
        .iter()
        .map(|a| match a {
            FunctionArg::Unnamed(FunctionArgExpr::Expr(x)) => Some((None, x)),
            FunctionArg::Named {
                name,
                arg: FunctionArgExpr::Expr(x),
                ..
            }
            | FunctionArg::ExprNamed {
                name: Expr::Identifier(name),
                arg: FunctionArgExpr::Expr(x),
                ..
            } => Some((Some(crate::catalog::ident(name)), x)),
            _ => None,
        })
        .collect()
}

/// A call in named or mixed notation of a built-in function, its arguments in their parameters'
/// places, those it leaves out their DEFAULTs: none where no form of the release's takes it (the
/// caller refuses it as PostgreSQL does, `no_form`), or where it names none of its arguments.
pub(super) fn positional(f: &Function, release: u8) -> Result<Option<Vec<&Expr>>> {
    if !is_named(f) {
        return Ok(None);
    }
    let Some(given) = written(f) else {
        return Err(Error::new(format!("{f}: its arguments are not read")));
    };
    let name = super::pipeline::function_name(f);
    // An argument by place after one by name is a syntax error in PostgreSQL's grammar.
    if given
        .iter()
        .skip_while(|(n, _)| n.is_none())
        .any(|(n, _)| n.is_none())
    {
        return Err(Error::new(
            "positional argument cannot follow named argument",
        ));
    }
    let mut seen = std::collections::HashSet::new();
    for (n, _) in &given {
        if let Some(n) = n {
            if !seen.insert(n.clone()) {
                return Err(Error::new(format!(
                    "argument name \"{n}\" used more than once"
                )));
            }
        }
    }
    for form in forms(&name, release) {
        let n = form.names.len();
        if given.len() > n {
            continue;
        }
        let mut placed: Vec<Option<&Expr>> = vec![None; n];
        let mut fits = true;
        for (i, (named, x)) in given.iter().enumerate() {
            let at = match named {
                None => Some(i),
                Some(p) => form.names.iter().position(|m| m == p),
            };
            match at {
                Some(at) if placed[at].is_none() => placed[at] = Some(*x),
                _ => {
                    fits = false;
                    break;
                }
            }
        }
        // Each parameter left out takes its DEFAULT, the last ones' alone holding one.
        let first_default = n - form.defaults.len();
        let filled: Option<Vec<&Expr>> = placed
            .into_iter()
            .enumerate()
            .map(|(i, x)| x.or_else(|| (i >= first_default).then(|| form.defaults[i - first_default])))
            .collect();
        if let (true, Some(args)) = (fits, filled) {
            return Ok(Some(args));
        }
    }
    Ok(None)
}

/// PostgreSQL's refusal of a call in named notation no form takes: each argument by its type, a
/// named one after its name.
pub(super) fn no_form(f: &Function, types: &[Option<crate::catalog::ColumnType>]) -> Error {
    let names: Vec<Option<String>> = written(f)
        .map(|w| w.into_iter().map(|(n, _)| n).collect())
        .unwrap_or_default();
    let listed: Vec<String> = types
        .iter()
        .zip(names.iter().chain(std::iter::repeat(&None)))
        .map(|(t, n)| {
            let t = super::typed::arg_name(*t);
            match n {
                Some(n) => format!("{n} => {t}"),
                None => t,
            }
        })
        .collect();
    Error::new(format!(
        "function {}({}) does not exist{}",
        crate::catalog::object_name(&f.name),
        listed.join(", "),
        super::typed::NO_FUNCTION
    ))
}

/// Each argument of a call as written, in its order.
pub(super) fn written_args(f: &Function) -> Vec<&Expr> {
    written(f)
        .map(|w| w.into_iter().map(|(_, x)| x).collect())
        .unwrap_or_default()
}

/// The columns a call in FROM of a built-in function gives, as 18.6's parse analysis names them:
/// each OUT parameter's name where it has several; one column of its one OUT parameter's name, or
/// of none (named by the alias or the function) where it returns one value. None where it returns
/// a record of no OUT parameters or a composite, whose columns its call or its type gives.
type Columns = Option<Vec<Option<String>>>;

/// A form of a built-in function as a call of it in FROM reads it: its IN parameters' types, its
/// columns, and whether it returns a polymorphic type, whose columns its arguments decide.
struct FromForm {
    args: Vec<u32>,
    columns: Columns,
    polymorphic: bool,
}

/// A type as a polymorphic parameter reads it: its name, typtype, typcategory and element.
type Kind = (String, char, char, u32);

/// The polymorphic types a parameter or a result may be of.
const POLYMORPHIC: &[&str] = &[
    "anyelement",
    "anyarray",
    "anynonarray",
    "anyenum",
    "anyrange",
    "anymultirange",
    "anycompatible",
    "anycompatiblearray",
    "anycompatiblenonarray",
    "anycompatiblerange",
    "anycompatiblemultirange",
];

/// anyarray's OID: an argument known to be an array of a type not known.
pub(super) const ANYARRAY: u32 = 2277;

/// The forms and the types `from_forms` holds.
type Held = std::sync::Arc<(HashMap<String, Vec<FromForm>>, HashMap<u32, Kind>)>;

/// Each built-in function's forms by its name, and each built-in type by its OID, of a release.
fn from_forms(release: u8) -> Held {
    static ALL: OnceLock<Mutex<HashMap<u8, Held>>> = OnceLock::new();
    let all = ALL.get_or_init(Default::default);
    let mut all = all.lock().unwrap_or_else(|e| e.into_inner());
    all.entry(release)
        .or_insert_with(|| {
            let field = |r: &HashMap<&'static str, Option<String>>, c: &str| {
                r.get(c).cloned().flatten().unwrap_or_default()
            };
            let number = |s: String| s.parse::<u32>().unwrap_or(0);
            let letter = |s: String| s.chars().next().unwrap_or(' ');
            let kinds: HashMap<u32, Kind> = crate::pgcatalog::built_in("pg_type", release)
                .iter()
                .map(|r| {
                    let kind = (
                        field(r, "typname"),
                        letter(field(r, "typtype")),
                        letter(field(r, "typcategory")),
                        number(field(r, "typelem")),
                    );
                    (number(field(r, "oid")), kind)
                })
                .collect();
            let mut forms: HashMap<String, Vec<FromForm>> = HashMap::new();
            for r in crate::pgcatalog::built_in("pg_proc", release) {
                if field(&r, "prokind") != "f" {
                    continue;
                }
                let names = elements(&field(&r, "proargnames"));
                let modes = elements(&field(&r, "proargmodes"));
                let outs: Vec<Option<String>> = modes
                    .iter()
                    .enumerate()
                    .filter(|(_, m)| matches!(m.as_str(), "o" | "b" | "t"))
                    .map(|(i, _)| names.get(i).filter(|n| !n.is_empty()).cloned())
                    .collect();
                let returns = kinds.get(&number(field(&r, "prorettype")));
                let columns = match outs.len() {
                    0 if returns.is_some_and(|k| matches!(k.1, 'c' | 'p')) => None,
                    0 => Some(vec![None]),
                    1 => Some(outs),
                    _ if outs.iter().all(Option::is_some) => Some(outs),
                    _ => None,
                };
                let form = FromForm {
                    args: field(&r, "proargtypes")
                        .split_whitespace()
                        .map(|a| a.parse().unwrap_or(0))
                        .collect(),
                    columns,
                    polymorphic: modes.is_empty()
                        && returns.is_some_and(|k| POLYMORPHIC.contains(&k.0.as_str())),
                };
                forms.entry(field(&r, "proname")).or_default().push(form);
            }
            std::sync::Arc::new((forms, kinds))
        })
        .clone()
}

/// The columns a call in FROM of a built-in function gives (`Columns`), where every form of that
/// name gives the same.
pub(super) fn from_columns(name: &str, release: u8) -> Option<Vec<Option<String>>> {
    let held = from_forms(release);
    let forms = held.0.get(name)?;
    let first = &forms.first()?.columns;
    forms.iter().all(|f| f.columns == *first).then(|| first.clone()).flatten()
}

/// Whether the release defines a function of that name, and the columns a call in FROM of any of
/// its forms may give (`Columns`), each once: none where a form's its call or its arguments decide.
pub(super) fn from_columns_any(name: &str, release: u8) -> Option<Option<Vec<Option<String>>>> {
    let held = from_forms(release);
    let forms = held.0.get(name)?;
    let mut out: Vec<Option<String>> = Vec::new();
    for f in forms {
        let Some(columns) = f.columns.as_ref().filter(|_| !f.polymorphic) else {
            return Some(None);
        };
        for c in columns {
            if !out.contains(c) {
                out.push(c.clone());
            }
        }
    }
    Some(Some(out))
}

/// The columns a call in FROM gives (`Columns`), of the forms of its name the types of its
/// arguments choose: a form's parameter of a known argument's type, of a polymorphic type taking
/// it, or of its category; an argument of no known type taken by any. A polymorphic result over
/// arguments all known, none a composite nor an array of one, is one column.
pub(super) fn from_columns_for(
    name: &str,
    release: u8,
    args: &[Option<u32>],
) -> Option<Vec<Option<String>>> {
    let held = from_forms(release);
    let (forms, kinds) = (&held.0, &held.1);
    let composite = |t: u32| {
        let kind = |t: u32| kinds.get(&t).map(|k| k.1);
        kind(t) == Some('c') || kinds.get(&t).is_some_and(|k| k.3 != 0 && kind(k.3) == Some('c'))
    };
    let takes = |declared: u32, given: u32| {
        if declared == given {
            return true;
        }
        let (Some((name, _, category, _)), Some((_, kind, given_category, _))) =
            (kinds.get(&declared), kinds.get(&given))
        else {
            return false;
        };
        let array = *given_category == 'A' || given == ANYARRAY;
        match name.as_str() {
            "any" | "anyelement" | "anycompatible" => true,
            "anyarray" | "anycompatiblearray" => array,
            "anynonarray" | "anycompatiblenonarray" => !array,
            "anyrange" | "anycompatiblerange" => *kind == 'r',
            "anymultirange" | "anycompatiblemultirange" => *kind == 'm',
            "anyenum" => *kind == 'e',
            _ => category == given_category || *category == 'A' && given == ANYARRAY,
        }
    };
    let mut chosen = forms.get(name)?.iter().filter(|f| {
        f.args.len() == args.len()
            && f.args.iter().zip(args).all(|(&d, g)| g.is_none_or(|g| takes(d, g)))
    });
    let columns = |f: &FromForm| match f.polymorphic {
        true if args.iter().all(|a| a.is_some_and(|a| !composite(a))) => Some(vec![None]),
        _ => f.columns.clone(),
    };
    let first = columns(chosen.next()?);
    chosen.all(|f| columns(f) == first).then_some(first).flatten()
}
