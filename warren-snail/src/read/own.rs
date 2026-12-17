//! The functions a snail's own DDL declares, called wherever a statement calls them, as PostgreSQL
//! 18.6 calls a function written in SQL. Its planner inlines one where it can, and then the body
//! reads each argument where it reaches it, a CASE's branch not taken reading none. Otherwise it
//! calls it: each argument computed once, left to right, and a STRICT function answering NULL for a
//! NULL argument without its body. Which of the two, it decides from the body and the arguments, by
//! the strictness, volatility and cost its catalog gives each function, operator and cast they
//! hold; those are read here from the catalog the snail carries for the file's release. A body
//! that reads relations is never inlined: its statement is run through the snail the caller reads,
//! each argument a constant in it, and its first row is the call's value.

use super::pipeline::{Casings, Computed, Frame, Value};
use crate::catalog::{ColumnType, Function};
use crate::{Error, Result};
use sqlparser::ast::{BinaryOperator, Expr, UnaryOperator};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::ControlFlow;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};

pub(super) mod call;
pub(crate) mod folding;
pub(in crate::read) mod planned;
pub(super) mod selected;
pub(in crate::read) mod writing;

pub(crate) use super::registered::noted_expr;

/// A function of the file's, made ready to be called.
pub(crate) struct Own {
    /// Its name as the catalog holds it: `s.plus`, or `plus` for one of public.
    name: String,
    args: Vec<ColumnType>,
    /// Each parameter's name; none where it has none.
    names: Vec<Option<String>>,
    /// Whether its last parameter is VARIADIC.
    variadic: bool,
    /// The DEFAULTs of its last parameters, each typed on its own.
    defaults: Vec<Defaulted>,
    returns: ColumnType,
    /// The domain each parameter, each OUT parameter and its result are declared of, where one is.
    domains: Vec<Option<String>>,
    output_domains: Vec<Option<String>>,
    returns_domain: Option<String>,
    /// Its OUT parameters, each its name and type: where there are several, `returns` is the record
    /// they make, which its question's first row fills.
    outputs: Vec<(Option<String>, ColumnType)>,
    /// The fields its question's columns fill: its OUT parameters where it has several, or a
    /// composite result's; none for any other result.
    fields: Vec<(Option<String>, ColumnType)>,
    /// Whether it returns a set, `returns` the type of each row.
    retset: bool,
    strict: bool,
    volatility: char,
    /// Its body, each parameter named as the column `"$1"`, `"$2"` and on.
    body: Box<Expr>,
    /// Its body's expressions' types, its parameters of the types it declares.
    types: super::typed::Types,
    /// How often its body names each parameter.
    uses: Vec<usize>,
    /// What its body holds, by the catalog's word on each function, operator and cast in it.
    held: Props,
    /// The statements before its body's last, as written, each run in turn before it.
    before: Vec<String>,
    /// Where its body reads relations (a subquery, or a statement more than one expression), the
    /// statement a call asks the snail, as written.
    question: Option<String>,
    /// Why it is not called, where its body is not read.
    refused: Option<String>,
    /// What it is, as pg_proc's prokind says it: f, p for a procedure, which only CALL calls, or w
    /// for a window function.
    kind: char,
    /// The settings its SET clauses hold through each call.
    config: Vec<(String, String)>,
    /// Whether it is SECURITY DEFINER, which 18.6 never inlines.
    definer: bool,
    /// Whether it was made under check_function_bodies off.
    unchecked: bool,
    /// The string after AS, as pg_proc's prosrc holds it; empty for a body in SQL's own words.
    source: String,
    /// An aggregate's functions made ready to fold; none for any other.
    folding: Option<Rc<folding::Folding>>,
}

/// A parameter's DEFAULT: its expression and the types its parts read, read over no row.
struct Defaulted {
    expr: Box<Expr>,
    types: super::typed::Types,
}

/// Where a parameter's value comes from in one call: the call's argument at its place, the
/// parameter's DEFAULT at its place among them, or a VARIADIC parameter's arguments from a place on.
#[derive(Clone, Copy, Debug)]
enum Given {
    Arg(usize),
    Default(usize),
    Variadic(usize),
}

/// What an expression holds, as 18.6's planner reads it before it inlines a function.
#[derive(Clone, Copy, Debug, Default)]
struct Props {
    /// The most volatile function in it: 0 immutable, 1 stable, 2 volatile.
    volatility: u8,
    /// Whether anything in it may answer other than NULL for a NULL input.
    nonstrict: bool,
    /// Its functions' costs, as pg_proc's procost counts them.
    cost: f64,
    /// Whether it holds a subquery.
    sublink: bool,
    /// Whether it holds an aggregate, a window function or a set-returning function.
    folds: bool,
}

impl Props {
    fn with(&mut self, p: Props) {
        self.volatility = self.volatility.max(p.volatility);
        self.nonstrict |= p.nonstrict;
        self.cost += p.cost;
        self.sublink |= p.sublink;
        self.folds |= p.folds;
    }
}

/// The functions held, in the DDL's order.
type Held = Rc<Vec<Rc<Own>>>;

thread_local! {
    /// The functions of the snail whose statement is under way on this thread.
    static OWN: RefCell<Held> = RefCell::new(Rc::new(Vec::new()));
    /// The functions last made, by what made them.
    static MADE: RefCell<Option<(String, Held)>> = const { RefCell::new(None) };
    /// What a call of a name the held functions share is chosen against, where they share one.
    static CHOOSING: RefCell<Option<Rc<Choosing>>> = const { RefCell::new(None) };
    /// What a relation a new function's body names finds, held while CREATE FUNCTION reads it.
    static FINDING: RefCell<Option<Finder>> = const { RefCell::new(None) };
}

/// What a relation a body names finds, its parts folded: its kind as pg_class's relkind gives it,
/// `?` where it lies where the reading does not see; none where nothing of that name stands.
pub(crate) type Finder = Rc<dyn Fn(&[String]) -> Option<char>>;

/// A finder held while a new function's body is read; the one before comes back where it is
/// dropped.
struct Finding(Option<Finder>);

impl Drop for Finding {
    fn drop(&mut self) {
        let before = self.0.take();
        FINDING.with(|f| *f.borrow_mut() = before);
    }
}

fn finding(finder: Option<Finder>) -> Finding {
    Finding(FINDING.with(|f| f.replace(finder)))
}

/// The first relation a query's FROM names (each arm's, of a set operation) that a held finder
/// finds nothing of, refused as PostgreSQL's parserOpenTable refuses it, in the order the FROM
/// names them; an index or a composite type refused by its kind. None where no finder is held.
fn unopened(q: &sqlparser::ast::Query, with: &[Vec<String>]) -> Option<String> {
    use sqlparser::ast::{ObjectName, SetExpr, TableFactor};
    let finder = FINDING.with(|f| f.borrow().clone())?;
    fn factor<'q>(f: &'q TableFactor, out: &mut Vec<&'q ObjectName>) {
        match f {
            TableFactor::Table { name, args: None, .. } => out.push(name),
            TableFactor::NestedJoin { table_with_joins: t, .. } => {
                factor(&t.relation, out);
                t.joins.iter().for_each(|j| factor(&j.relation, out));
            }
            _ => {}
        }
    }
    fn named<'q>(body: &'q SetExpr, out: &mut Vec<&'q ObjectName>) {
        match body {
            SetExpr::Select(s) => {
                for t in &s.from {
                    factor(&t.relation, out);
                    t.joins.iter().for_each(|j| factor(&j.relation, out));
                }
            }
            SetExpr::SetOperation { left, right, .. } => {
                named(left, out);
                named(right, out);
            }
            _ => {}
        }
    }
    let mut names = Vec::new();
    named(&q.body, &mut names);
    for name in names {
        let parts: Vec<String> =
            name.0.iter().filter_map(|p| p.as_ident().map(crate::catalog::ident)).collect();
        if let [n] = parts.as_slice() {
            if with.iter().flatten().any(|w| w == n) {
                continue;
            }
        }
        if let Some(why) = unopened_name(&finder, &parts) {
            return Some(why);
        }
    }
    None
}

/// A relation's name a finder finds nothing of, or an index or a composite type, refused in
/// PostgreSQL's words; none for any other relation.
fn unopened_name(finder: &Finder, parts: &[String]) -> Option<String> {
    let last = parts.last().cloned().unwrap_or_default();
    let not = |what: &str| {
        format!("cannot open relation \"{last}\"\nDETAIL:  This operation is not supported for {what}.")
    };
    match finder(parts) {
        None => Some(format!("relation \"{}\" does not exist", parts.join("."))),
        Some('i') => Some(not("indexes")),
        Some('c') => Some(not("composite types")),
        Some(_) => None,
    }
}

/// A write a body's statement makes, its names read as PostgreSQL's parse analysis reads them when
/// CREATE FUNCTION reads the body: the table it writes first; then an INSERT's columns, its
/// question and its RETURNING; an UPDATE's FROM, WHERE, RETURNING and values, then the columns it
/// sets; a DELETE's USING, WHERE and RETURNING. The first that nothing stands of, in PostgreSQL's
/// words; none for any other statement, or where no finder is held.
fn write_refused(
    st: &sqlparser::ast::Statement,
    f: &Function,
    release: u8,
    relations: &Relations,
) -> Option<String> {
    use sqlparser::ast::{AssignmentTarget, FromTable, Statement, TableFactor, TableObject};
    let finder = FINDING.with(|x| x.borrow().clone())?;
    let folded = |n: &sqlparser::ast::ObjectName| -> Vec<String> {
        n.0.iter().filter_map(|p| p.as_ident().map(crate::catalog::ident)).collect()
    };
    // The columns of the table a write names, where the body reads it.
    let columns = |parts: &[String]| {
        let key = crate::path::full_found(&parts.join("."), |k| relations.contains_key(k))?;
        relations.get(&key).filter(|r| r.table).map(|r| r.columns.clone())
    };
    let no_column = |c: &str, table: &[String]| {
        let bare = table.last().cloned().unwrap_or_default();
        format!("column \"{c}\" of relation \"{bare}\" does not exist")
    };
    // A question of what a clause reads beside the table: its names over the relations and the
    // parameters.
    let asked = |items: Vec<String>, from: String| {
        let items = if items.is_empty() { "1".to_string() } else { items.join(", ") };
        let q = match super::image::parse_sql(&format!("SELECT {items} FROM {from}")).ok()?.pop() {
            Some(Statement::Query(q)) => q,
            _ => return None,
        };
        names_refused(q, f, release, relations)
    };
    let shown = |items: &[sqlparser::ast::SelectItem]| items.iter().map(super::image::written).collect::<Vec<_>>();
    match st {
        Statement::Insert(i) => {
            let TableObject::TableName(name) = &i.table else {
                return None;
            };
            let parts = folded(name);
            if let Some(why) = unopened_name(&finder, &parts) {
                return Some(why);
            }
            if let Some(held) = columns(&parts) {
                for c in &i.columns {
                    let c = folded(c).join(".");
                    if !held.contains(&c) {
                        return Some(no_column(&c, &parts));
                    }
                }
            }
            if let Some(mut q) = i.source.clone() {
                let _ = sqlparser::ast::VisitMut::visit(&mut *q, &mut Defaults);
                if let Some(why) = names_refused(q, f, release, relations) {
                    return Some(why);
                }
            }
            let alias = i.table_alias.as_ref().map(|a| format!(" AS {}", a.alias)).unwrap_or_default();
            i.returning.as_ref().and_then(|r| asked(shown(r), format!("{name}{alias}")))
        }
        Statement::Update(u) => {
            let mut from = vec![super::image::written(&u.table)];
            if let Some(sqlparser::ast::UpdateTableFromKind::AfterSet(t)) = &u.from {
                from.extend(t.iter().map(super::image::written));
            }
            let mut items: Vec<String> = u.selection.iter().map(super::image::written).collect();
            items.extend(u.returning.as_deref().map(shown).unwrap_or_default());
            items.extend(
                (u.assignments.iter())
                    .filter(|a| matches!(a.target, AssignmentTarget::ColumnName(_)))
                    .filter(|a| !is_default(&a.value))
                    .map(|a| super::image::written(&a.value)),
            );
            if let Some(why) = asked(items, from.join(", ")) {
                return Some(why);
            }
            let TableFactor::Table { name, .. } = &u.table.relation else {
                return None;
            };
            let parts = folded(name);
            let held = columns(&parts)?;
            u.assignments.iter().find_map(|a| match &a.target {
                AssignmentTarget::ColumnName(c) => {
                    let c = folded(c);
                    (c.len() == 1 && !held.contains(&c[0])).then(|| no_column(&c[0], &parts))
                }
                AssignmentTarget::Tuple(_) => None,
            })
        }
        Statement::Delete(d) => {
            let (FromTable::WithFromKeyword(t) | FromTable::WithoutKeyword(t)) = &d.from;
            let mut from: Vec<String> = t.iter().map(super::image::written).collect();
            from.extend(d.using.iter().flatten().map(super::image::written));
            let mut items: Vec<String> = d.selection.iter().map(super::image::written).collect();
            items.extend(d.returning.as_deref().map(shown).unwrap_or_default());
            asked(items, from.join(", "))
        }
        _ => None,
    }
}

/// Whether an expression is the keyword DEFAULT, where a write's value may be.
fn is_default(e: &Expr) -> bool {
    matches!(e, Expr::Identifier(i) if i.quote_style.is_none() && i.value.eq_ignore_ascii_case("default"))
}

/// A write's question with each DEFAULT written as NULL, so that its names alone are read.
struct Defaults;

impl sqlparser::ast::VisitorMut for Defaults {
    type Break = ();

    fn pre_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
        if is_default(e) {
            *e = Expr::Value(sqlparser::ast::Value::Null.with_empty_span());
        }
        ControlFlow::Continue(())
    }
}

/// A question's names a body reads, over the relations and the parameters, refused in
/// PostgreSQL's words as `Unknowns` finds them; its types read where they are known.
fn names_refused(
    q: Box<sqlparser::ast::Query>,
    f: &Function,
    release: u8,
    relations: &Relations,
) -> Option<String> {
    let mut body = Expr::Subquery(q);
    let (_, beyond) = parameters_named(&mut body, &f.name, &f.arg_names, &f.args, Some(relations), &|n| {
        Expr::Identifier(sqlparser::ast::Ident::with_quote('"', format!("${n}")))
    });
    if beyond.is_some() {
        return beyond;
    }
    let columns: Vec<(Option<String>, String, Option<ColumnType>)> = (f.args.iter().enumerate())
        .map(|(i, t)| (None, format!("${}", i + 1), Some(*t)))
        .collect();
    let types = super::pipeline::typed_on(&body, &columns, release).unwrap_or_default();
    unknown_name(&body, &types, release, Some(relations))
}

/// What a call's function is chosen against where the file holds a function of a name another
/// function shares, of another schema of the file's or of pg_catalog: the catalog, the names so
/// shared, and each choice made, by the search path, the call's name and its arguments.
struct Choosing {
    catalog: crate::catalog::Catalog,
    shared: std::collections::HashSet<String>,
    made: RefCell<Vec<(Rc<str>, String, Written, bool, Choice)>>,
}

/// A call's arguments as their types read them: each its name where it is given by one, and its
/// type, none for a literal of no type yet.
type Written = Vec<(Option<String>, Option<ColumnType>, Option<String>)>;

/// The function a call of a shared name finds: the file's by its key, pg_catalog's, or none read,
/// where the call is one the choice does not read.
#[derive(Clone)]
enum Choice {
    Own(String, Vec<ColumnType>, Vec<Option<String>>),
    Release,
    Unread,
}

/// A snail's functions held while a statement runs; those before come back where it is dropped.
pub(crate) struct Holding(Rc<Vec<Rc<Own>>>, Option<Rc<Choosing>>, Option<selected::Selecting>);

impl Drop for Holding {
    fn drop(&mut self) {
        let before = std::mem::take(&mut self.0);
        OWN.with(|o| *o.borrow_mut() = before);
        let chosen = self.1.take();
        CHOOSING.with(|c| *c.borrow_mut() = chosen);
    }
}

/// Holds a catalog's functions for the statement under way, each body typed once, a call found by
/// its name along the search path; where it holds a function of a name another shares, a call of
/// that name, its bodies' among them, is chosen by its arguments' types against the catalog.
pub(crate) fn holding(catalog: &crate::catalog::Catalog) -> Holding {
    let mut held = holding_with(
        &catalog.functions,
        catalog.release,
        choosing(&catalog.functions, || catalog.clone()),
    );
    held.2 = Some(selected::selecting(catalog, &OWN.with(|o| o.borrow().clone())));
    held
}

/// What a call of a name `functions` share is chosen against, the catalog `catalog` makes; none
/// where they share none.
fn choosing(
    functions: &[Function],
    catalog: impl FnOnce() -> crate::catalog::Catalog,
) -> Option<Rc<Choosing>> {
    let shared = shared_names(functions);
    (!shared.is_empty()).then(|| {
        Rc::new(Choosing {
            catalog: catalog(),
            shared,
            made: RefCell::new(Vec::new()),
        })
    })
}

/// The names of functions a call by its name alone may find more than one of: those of the
/// file's held in more than one schema, and those pg_catalog holds a function of too.
fn shared_names(functions: &[Function]) -> std::collections::HashSet<String> {
    let last = |f: &Function| crate::path::parts(&f.name).1.to_string();
    functions
        .iter()
        .map(last)
        .filter(|n| built_in_name(n) || functions.iter().filter(|g| last(g) == *n).count() > 1)
        .collect()
}

/// Holds `functions` for the statement under way, each body typed once, a call found by its name
/// along the search path, of a shared name chosen against `choosing` where it is given.
fn holding_with(functions: &[Function], release: u8, choosing: Option<Rc<Choosing>>) -> Holding {
    let before = OWN.with(|o| o.replace(Rc::new(Vec::new())));
    let path = choosing.as_ref().and_then(|_| crate::path::value());
    let chosen = CHOOSING.with(|c| c.replace(choosing));
    let held = Holding(before, chosen, None);
    if functions.is_empty() {
        return held;
    }
    // A composed type by its definition, which its name alone does not tell: a table's row type
    // before and after a column is added.
    let defined = |t: &ColumnType| match t {
        ColumnType::Composed(r) => format!("{t:?}#{}", r.place()),
        _ => format!("{t:?}"),
    };
    let key = functions
        .iter()
        .map(|f| {
            format!(
                "{}\u{1}{:?}\u{1}{}\u{1}{}{}\u{1}{}\u{1}{:?}\u{1}{}\u{1}{:?}\u{1}{:?}\u{1}{:?}\u{1}{:?}",
                f.name,
                f.args.iter().chain(f.outputs.iter().map(|o| &o.1)).map(defined).collect::<Vec<_>>(),
                defined(&f.returns),
                f.strict,
                f.volatility,
                f.statement,
                f.arg_names,
                f.defaults.iter().map(|d| d.to_string()).collect::<Vec<_>>().join("\u{3}"),
                f.form,
                f.elsewhere,
                f.before,
                (f.kind, f.definer, &f.config, &f.aggregate, &f.arg_domains, &f.returns_domain, f.unchecked)
            )
        })
        .collect::<Vec<_>>()
        .join("\u{2}")
        + &format!("\u{2}{release}\u{2}{path:?}");
    if let Some(all) = MADE.with(|m| {
        m.borrow()
            .as_ref()
            .filter(|(k, _)| *k == key)
            .map(|(_, all)| all.clone())
    }) {
        OWN.with(|o| *o.borrow_mut() = all);
        return held;
    }
    let all = made_all(functions, release, None);
    OWN.with(|o| *o.borrow_mut() = all.clone());
    MADE.with(|m| *m.borrow_mut() = Some((key, all)));
    held
}

/// Every function made ready, in the DDL's order. Each is held by its signature first, so a body
/// may call any of them, itself among them; each body is then typed with those before it made.
fn made_all(functions: &[Function], release: u8, relations: Option<&Relations>) -> Rc<Vec<Rc<Own>>> {
    let stubs: Vec<Rc<Own>> = functions.iter().map(|f| Rc::new(stub(f))).collect();
    OWN.with(|o| *o.borrow_mut() = Rc::new(stubs));
    for (i, f) in functions.iter().enumerate() {
        let mut own = made(f, release, relations);
        // An aggregate's calls typed with the functions held.
        match folding::Folding::made(f, functions, release) {
            Ok(x) => own.folding = x.map(Rc::new),
            Err(e) => own.refused = Some(e.to_string()),
        }
        let own = Rc::new(own);
        OWN.with(|o| {
            let mut all = (**o.borrow()).clone();
            all[i] = own;
            *o.borrow_mut() = Rc::new(all);
        });
    }
    OWN.with(|o| o.borrow().clone())
}

/// A function held by its signature alone, before its body is typed.
fn stub(f: &Function) -> Own {
    Own {
        name: f.name.clone(),
        args: f.args.clone(),
        names: f.arg_names.clone(),
        variadic: f.modes.contains(&'v'),
        defaults: f
            .defaults
            .iter()
            .map(|e| Defaulted {
                expr: Box::new(e.clone()),
                types: Default::default(),
            })
            .collect(),
        returns: f.returns,
        domains: f.arg_domains.clone(),
        output_domains: f.output_domains.clone(),
        returns_domain: f.returns_domain.clone(),
        outputs: f.outputs.clone(),
        fields: result_fields(&f.outputs, f.returns),
        retset: f.retset,
        strict: f.strict,
        volatility: f.volatility,
        body: Box::new(f.body.clone()),
        types: Default::default(),
        before: f.before.clone(),
        uses: vec![1; f.args.len()],
        held: Props::default(),
        question: None,
        refused: Some("its body is not made yet".into()),
        kind: f.kind,
        config: f.config.clone(),
        definer: f.definer,
        unchecked: f.unchecked,
        source: f.source.clone(),
        folding: None,
    }
}

/// A relation a body's subquery may read: its columns' names and types, a view's none, and whether
/// it is a table, whose system columns it reads too.
pub(crate) struct Readable {
    pub columns: Vec<String>,
    pub types: Vec<Option<ColumnType>>,
    pub table: bool,
}

/// The relations a body's subqueries may read, each by its full name, as the catalog the function
/// is made over holds them.
pub(crate) type Relations = HashMap<String, Readable>;

/// A catalog's relations as a body's subqueries read them: each table and each view.
pub(crate) fn relations_of(catalog: &crate::catalog::Catalog) -> Relations {
    let tables = catalog.tables.iter().map(|t| {
        let columns = t.columns.iter().map(|c| c.name.clone()).collect();
        let types = t.columns.iter().map(|c| Some(c.ty)).collect();
        (crate::oids::full(&t.name), Readable { columns, types, table: true })
    });
    let views = catalog.views.iter().map(|v| {
        let columns = v.columns.clone();
        let types = vec![None; v.columns.len()];
        (crate::oids::full(&v.name), Readable { columns, types, table: false })
    });
    tables.chain(views).collect()
}

/// How many columns a question returns, as its words and `relations` tell: a SELECT's items, a
/// star's the relations it names; a set operation's first arm's; a VALUES list's first row's. None
/// where a star names what is not known here.
pub(crate) fn columns_written(q: &sqlparser::ast::Query, relations: &Relations) -> Option<usize> {
    use sqlparser::ast::{SelectItem, SelectItemQualifiedWildcardKind, SetExpr};
    fn of(body: &SetExpr, with: &[String], relations: &Relations) -> Option<usize> {
        match body {
            SetExpr::Select(s) => {
                let scopes = Scopes {
                    with: vec![with.to_vec()],
                    ..Scopes::default()
                };
                let items = || match scopes.items(s, relations) {
                    Level::Items(i) => Some(i),
                    Level::Nothing => Some(Vec::new()),
                    Level::Unknown(_) => None,
                };
                let mut n: usize = 0;
                for item in &s.projection {
                    n += match item {
                        SelectItem::Wildcard(_) => starred(s, items()?).len(),
                        SelectItem::QualifiedWildcard(
                            SelectItemQualifiedWildcardKind::ObjectName(name),
                            _,
                        ) => {
                            let last = name.0.last()?.as_ident().map(crate::catalog::ident)?;
                            let aliases = super::spelled::using_aliases(&s.from);
                            if let Some((_, merged)) = aliases.iter().find(|(a, _)| *a == last) {
                                n += merged.len();
                                continue;
                            }
                            let found = items()?.into_iter().find(|(n, _, _)| *n == last)?;
                            found.1.len()
                        }
                        SelectItem::QualifiedWildcard(..) => return None,
                        _ => 1,
                    };
                }
                Some(n)
            }
            SetExpr::SetOperation { left, .. } => of(left, with, relations),
            SetExpr::Values(v) => v.rows.first().map(|r| r.content.len()),
            SetExpr::Query(q) => columns_written(q, relations),
            _ => None,
        }
    }
    let with: Vec<String> = q
        .with
        .iter()
        .flat_map(|w| &w.cte_tables)
        .map(|c| crate::catalog::ident(&c.alias.name))
        .collect();
    of(&q.body, &with, relations)
}

/// The columns a SELECT's star gives over its FROM items, as PostgreSQL expands it: each item's in
/// turn, the columns a USING or NATURAL join merges once, first, in its join's place.
fn starred(s: &sqlparser::ast::Select, items: Vec<(String, Vec<String>, bool)>) -> Vec<String> {
    use sqlparser::ast::JoinConstraint;
    let mut items = items.into_iter().map(|(_, c, _)| c);
    let mut out = Vec::new();
    for t in &s.from {
        let mut acc = items.next().unwrap_or_default();
        for j in &t.joins {
            let right = items.next().unwrap_or_default();
            let merged: Vec<String> = match super::unprinted::constraint_of(&j.join_operator) {
                Some(JoinConstraint::Using(names)) => super::spelled::using_list(names).0,
                Some(JoinConstraint::Natural) => {
                    acc.iter().filter(|c| right.contains(c)).cloned().collect()
                }
                _ => Vec::new(),
            };
            let less = |mut side: Vec<String>| {
                for m in &merged {
                    if let Some(i) = side.iter().position(|c| c == m) {
                        side.remove(i);
                    }
                }
                side
            };
            acc = merged.iter().cloned().chain(less(acc)).chain(less(right)).collect();
        }
        out.extend(acc);
    }
    out
}

/// What a query's FROM gives the names inside it.
enum Level {
    /// It reads no relation.
    Nothing,
    /// Each FROM item's name, its columns' names, and whether it is a table.
    Items(Vec<(String, Vec<String>, bool)>),
    /// A FROM item whose columns are not known here: a subquery, a function, a WITH query, or a
    /// relation the catalog given holds none of, or no catalog given; the items before it.
    Unknown(Vec<(String, Vec<String>, bool)>),
}

/// A level as a name inside it sees it.
enum Seen<'a> {
    Nothing,
    Items(&'a [(String, Vec<String>, bool)]),
    Unknown,
}

/// The query levels a walk of a body is inside, and the WITH queries each names.
#[derive(Default)]
struct Scopes {
    levels: Vec<Level>,
    with: Vec<Vec<String>>,
    /// Each query's own SELECT, where its body is one.
    bodies: Vec<Option<*const sqlparser::ast::Select>>,
    /// What each query's ORDER BY names, where it is a set operation's: its columns.
    orders: Vec<Option<Level>>,
    /// The arms of each query's set operation read so far, as 18.6 names them (`*SELECT* 1` on),
    /// with their columns: entries no name reaches.
    arms: Vec<Vec<(String, Vec<String>)>>,
    /// Each level's FROM items met so far, and inside a function in its FROM, the items before it.
    met: Vec<(usize, Option<usize>)>,
    /// The function's parameters, each by its name where it has one, and its type.
    params: Vec<(Option<String>, ColumnType)>,
    /// Each level's FROM items' columns with their types, where the walk knows them.
    typed: Vec<Vec<Vec<super::typed::TypedColumn>>>,
}

impl Scopes {
    fn enter(&mut self, q: &sqlparser::ast::Query, relations: Option<&Relations>) {
        use crate::catalog::ident;
        use sqlparser::ast::SetExpr;
        let named = q.with.iter().flat_map(|w| &w.cte_tables);
        self.with.push(named.map(|c| ident(&c.alias.name)).collect());
        let typed = match q.body.as_ref() {
            SetExpr::Select(s) => self.typed_by(s, relations),
            _ => Vec::new(),
        };
        let (level, body, order) = match q.body.as_ref() {
            SetExpr::Select(s) => (self.read_by(s, relations), Some(s.as_ref() as *const _), None),
            // A write's names are its relation's, read where the write is.
            SetExpr::Insert(_) | SetExpr::Update(_) | SetExpr::Delete(_) => {
                (Level::Unknown(Vec::new()), None, None)
            }
            // Each arm reads its own FROM, entered as `arm` meets it.
            SetExpr::SetOperation { .. } => {
                let columns = relations.and_then(|r| self.named_by(q, r));
                let order = match columns {
                    Some(c) => Level::Items(vec![(String::new(), c, false)]),
                    None => Level::Unknown(Vec::new()),
                };
                (Level::Nothing, None, Some(order))
            }
            _ => (Level::Nothing, None, None),
        };
        self.levels.push(level);
        self.typed.push(typed);
        self.bodies.push(body);
        self.orders.push(order);
        self.arms.push(Vec::new());
        self.met.push((0, None));
    }

    fn leave(&mut self) {
        self.levels.pop();
        self.typed.pop();
        self.with.pop();
        self.bodies.pop();
        self.orders.pop();
        self.arms.pop();
        self.met.pop();
    }

    /// What a SELECT's FROM gives the names inside it.
    fn read_by(&self, s: &sqlparser::ast::Select, relations: Option<&Relations>) -> Level {
        match relations {
            _ if s.from.is_empty() => Level::Nothing,
            Some(r) => self.items(s, r),
            None => Level::Unknown(Vec::new()),
        }
    }

    /// Whether a SELECT is a set operation's arm rather than its query's own body.
    fn is_arm(&self, s: &sqlparser::ast::Select) -> bool {
        self.bodies.last().is_some_and(|b| *b != Some(s as *const _))
    }

    /// A set operation's arm met, reading its own FROM.
    fn arm(&mut self, s: &sqlparser::ast::Select, relations: Option<&Relations>) {
        if self.is_arm(s) {
            let level = self.read_by(s, relations);
            self.levels.push(level);
            let typed = self.typed_by(s, relations);
            self.typed.push(typed);
            self.met.push((0, None));
        }
    }

    /// A set operation's arm read: its columns an entry the arms after it cannot reach.
    fn arm_left(&mut self, s: &sqlparser::ast::Select, relations: Option<&Relations>) {
        if self.is_arm(s) {
            self.levels.pop();
            self.typed.pop();
            self.met.pop();
            let columns = relations.and_then(|r| self.select_named(s, r)).unwrap_or_default();
            if let Some(arms) = self.arms.last_mut() {
                arms.push((format!("*SELECT* {}", arms.len() + 1), columns));
            }
        }
    }

    /// The arm of a set operation in reach holding a column of that name, which no name reaches.
    fn unreached(&self, column: &str) -> Option<&str> {
        let mut arms = self.arms.iter().rev().flatten();
        arms.find(|(_, c)| c.iter().any(|c| c == column)).map(|(n, _)| n.as_str())
    }

    /// A query's ORDER BY met: a set operation's names its columns.
    fn ordering(&mut self) {
        if let Some(order) = self.orders.last_mut().and_then(Option::take) {
            if let Some(l) = self.levels.last_mut() {
                *l = order;
            }
        }
    }

    /// A FROM item met: a function's arguments see only the items before it, as PostgreSQL reads
    /// a function in FROM laterally.
    fn factor(&mut self, t: &sqlparser::ast::TableFactor) {
        use sqlparser::ast::TableFactor;
        let Some((n, before)) = self.met.last_mut() else {
            return;
        };
        if matches!(t, TableFactor::Table { args: Some(_), .. } | TableFactor::Function { .. }) {
            *before = Some(*n);
        }
        *n += 1;
    }

    fn factor_left(&mut self, t: &sqlparser::ast::TableFactor) {
        use sqlparser::ast::TableFactor;
        if matches!(t, TableFactor::Table { args: Some(_), .. } | TableFactor::Function { .. }) {
            if let Some((_, before)) = self.met.last_mut() {
                *before = None;
            }
        }
    }

    /// Each level as a name at the walk's place sees it, the outermost first.
    fn seen(&self) -> impl DoubleEndedIterator<Item = Seen<'_>> {
        let met = self.met.iter().map(|m| m.1);
        self.levels.iter().zip(met).map(|(l, before)| match (l, before) {
            (Level::Nothing, _) => Seen::Nothing,
            (Level::Items(i), None) => Seen::Items(i),
            (Level::Items(i), Some(k)) => Seen::Items(&i[..k.min(i.len())]),
            (Level::Unknown(i), Some(k)) if k <= i.len() => Seen::Items(&i[..k]),
            (Level::Unknown(_), _) => Seen::Unknown,
        })
    }

    /// The FROM items of a SELECT, each named as its alias or its relation's name names it.
    fn items(&self, s: &sqlparser::ast::Select, relations: &Relations) -> Level {
        use crate::catalog::ident;
        use sqlparser::ast::{FunctionArg, FunctionArgExpr, TableFactor};
        let unnest = sqlparser::ast::ObjectName(vec![sqlparser::ast::ObjectNamePart::Identifier(
            sqlparser::ast::Ident::new("unnest"),
        )]);
        // An argument given by its place, whose words may say its type.
        let given = |a: &FunctionArg| match a {
            FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) => Some(e.clone()),
            _ => None,
        };
        let mut out = Vec::new();
        for t in &s.from {
            for f in std::iter::once(&t.relation).chain(t.joins.iter().map(|j| &j.relation)) {
                // A derived table's columns as its question names them, its alias's list first.
                if let TableFactor::Derived {
                    subquery, alias, ..
                } = f
                {
                    let Some(mut columns) = self.named_by(subquery, relations) else {
                        return Level::Unknown(out);
                    };
                    let given = alias.as_ref().map_or(&[][..], |a| &a.columns[..]);
                    if given.len() > columns.len() {
                        return Level::Unknown(out);
                    }
                    for (c, g) in columns.iter_mut().zip(given) {
                        *c = ident(&g.name);
                    }
                    let refname = alias.as_ref().map(|a| ident(&a.name)).unwrap_or_default();
                    out.push((refname, columns, false));
                    continue;
                }
                // A function in FROM: its columns as 18.6 names them, its OUT parameters' where
                // it has several, else one named by its one OUT parameter, its alias, or its own
                // name.
                let call = match f {
                    TableFactor::Table {
                        name,
                        alias,
                        args: Some(a),
                        with_ordinality,
                        ..
                    } => Some((name, alias, *with_ordinality, a.args.iter().map(given).collect())),
                    TableFactor::Function {
                        name,
                        alias,
                        with_ordinality,
                        args,
                        ..
                    } => Some((name, alias, *with_ordinality, args.iter().map(given).collect())),
                    // An unnest of one array, as a call of it.
                    TableFactor::UNNEST {
                        alias,
                        array_exprs,
                        with_offset: false,
                        with_offset_alias: None,
                        with_ordinality,
                    } if array_exprs.len() == 1 => {
                        Some((&unnest, alias, *with_ordinality, vec![array_exprs.first().cloned()]))
                    }
                    _ => None,
                };
                if let Some((name, alias, with_ordinality, called_with)) = call {
                    let called = crate::catalog::object_name(name);
                    let bare = called.strip_prefix("pg_catalog.").unwrap_or(&called);
                    let release = super::handed::release_held();
                    let given_columns = match found(&called) {
                        Some(g) if !g.fields.is_empty() => {
                            Some(g.fields.iter().map(|(n, _)| n.clone()).collect())
                        }
                        Some(g) => Some(match g.outputs.as_slice() {
                            [(Some(o), _)] => vec![Some(o.clone())],
                            _ => vec![None],
                        }),
                        None if bare.contains('.') => None,
                        // Where its forms differ, the one its arguments' types choose.
                        None => super::named::from_columns(bare, release).or_else(|| {
                            let mut here = self.typed_by(s, Some(relations));
                            here.truncate(out.len());
                            let types: Vec<Option<u32>> = called_with
                                .iter()
                                .map(|e| {
                                    let e = e.as_ref()?;
                                    self.argument_type(e, &here, &out, release)
                                        .or_else(|| self.expr_type(e, &out, release))
                                })
                                .collect();
                            super::named::from_columns_for(bare, release, &types)
                        }),
                    };
                    let Some(given_columns) = given_columns else {
                        return Level::Unknown(out);
                    };
                    let own_name = bare.rsplit('.').next().unwrap_or(bare);
                    let refname = alias.as_ref().map_or(own_name.to_string(), |a| ident(&a.name));
                    let named: Option<Vec<String>> = match given_columns.as_slice() {
                        [None] => Some(vec![refname.clone()]),
                        c => c.iter().cloned().collect(),
                    };
                    let Some(mut columns) = named else {
                        return Level::Unknown(out);
                    };
                    if with_ordinality {
                        columns.push("ordinality".to_string());
                    }
                    let given = alias.as_ref().map_or(&[][..], |a| &a.columns[..]);
                    if given.len() > columns.len() {
                        return Level::Unknown(out);
                    }
                    for (c, g) in columns.iter_mut().zip(given) {
                        *c = ident(&g.name);
                    }
                    out.push((refname, columns, false));
                    continue;
                }
                let TableFactor::Table {
                    name,
                    alias,
                    args: None,
                    ..
                } = f
                else {
                    return Level::Unknown(out);
                };
                if alias.as_ref().is_some_and(|a| !a.columns.is_empty()) {
                    return Level::Unknown(out);
                }
                let parts: Vec<String> =
                    name.0.iter().filter_map(|p| p.as_ident().map(ident)).collect();
                let key = match parts.as_slice() {
                    [n] if self.with.iter().flatten().any(|w| w == n) => return Level::Unknown(out),
                    [n] => match crate::path::full_found(n, |f| relations.contains_key(f)) {
                        Some(f) => f,
                        None => return Level::Unknown(out),
                    },
                    [s, n] => format!("{s}.{n}"),
                    _ => return Level::Unknown(out),
                };
                let Some(r) = relations.get(&key) else {
                    return Level::Unknown(out);
                };
                let refname = match alias {
                    Some(a) => ident(&a.name),
                    None => parts.last().cloned().unwrap_or_default(),
                };
                out.push((refname, r.columns.clone(), r.table));
            }
        }
        // Each USING's alias, a relation of its merged columns, after the FROM's own.
        out.extend(super::spelled::using_aliases(&s.from).into_iter().map(|(a, c)| (a, c, false)));
        Level::Items(out)
    }

    /// The names of a question's columns, as PostgreSQL names a derived table's: each item's
    /// alias or the name its expression gives, a star's the columns of the items it names, a set
    /// operation's its first arm's, a VALUES list's `column1` on; none where a star names an item
    /// not known here.
    fn named_by(&self, q: &sqlparser::ast::Query, relations: &Relations) -> Option<Vec<String>> {
        use sqlparser::ast::SetExpr;
        let mut with = self.with.clone();
        with.push(
            q.with
                .iter()
                .flat_map(|w| &w.cte_tables)
                .map(|c| crate::catalog::ident(&c.alias.name))
                .collect(),
        );
        let inner = Scopes {
            with,
            ..Scopes::default()
        };
        fn of(body: &SetExpr, scopes: &Scopes, relations: &Relations) -> Option<Vec<String>> {
            match body {
                SetExpr::Select(s) => scopes.select_named(s, relations),
                SetExpr::SetOperation { left, .. } => of(left, scopes, relations),
                SetExpr::Values(v) => {
                    let n = v.rows.first()?.content.len();
                    Some((1..=n).map(|i| format!("column{i}")).collect())
                }
                SetExpr::Query(q) => scopes.named_by(q, relations),
                _ => None,
            }
        }
        of(&q.body, &inner, relations)
    }

    /// The names of a SELECT's columns, as `named_by` names a question's.
    fn select_named(
        &self,
        s: &sqlparser::ast::Select,
        relations: &Relations,
    ) -> Option<Vec<String>> {
        use sqlparser::ast::{SelectItem, SelectItemQualifiedWildcardKind};
        let items = || match self.items(s, relations) {
            Level::Items(i) => Some(i),
            Level::Nothing => Some(Vec::new()),
            Level::Unknown(_) => None,
        };
        let mut out = Vec::new();
        for item in &s.projection {
            match item {
                SelectItem::UnnamedExpr(e) => out.push(super::pipeline::default_name(e)),
                SelectItem::ExprWithAlias { alias, .. } => out.push(crate::catalog::ident(alias)),
                SelectItem::Wildcard(_) => out.extend(starred(s, items()?)),
                SelectItem::QualifiedWildcard(
                    SelectItemQualifiedWildcardKind::ObjectName(name),
                    _,
                ) => {
                    let last = name.0.last()?.as_ident().map(crate::catalog::ident)?;
                    let found = items()?.into_iter().find(|(n, _, _)| *n == last)?;
                    out.extend(found.1);
                }
                _ => return None,
            }
        }
        Some(out)
    }

    /// The columns of each FROM item of a SELECT with their types, as `items` names them: a table's
    /// from the catalog, a derived table's where its question is typed here, a function's none.
    fn typed_by(
        &self,
        s: &sqlparser::ast::Select,
        relations: Option<&Relations>,
    ) -> Vec<Vec<super::typed::TypedColumn>> {
        use crate::catalog::ident;
        use sqlparser::ast::TableFactor;
        let Some(relations) = relations else {
            return Vec::new();
        };
        let args: Vec<ColumnType> = self.params.iter().map(|(_, t)| *t).collect();
        let release = super::handed::release_held();
        let mut out = Vec::new();
        for t in &s.from {
            for f in std::iter::once(&t.relation).chain(t.joins.iter().map(|j| &j.relation)) {
                let columns = match f {
                    TableFactor::Derived {
                        subquery, alias, ..
                    } => {
                        let names = self.named_by(subquery, relations).unwrap_or_default();
                        let types = subquery_types(subquery, relations, &args, release).unwrap_or_default();
                        let given = alias.as_ref().map_or(&[][..], |a| &a.columns[..]);
                        let by = alias.as_ref().map(|a| ident(&a.name)).unwrap_or_default();
                        names
                            .into_iter()
                            .enumerate()
                            .zip(types)
                            .map(|((i, n), t)| (Some(by.clone()), given.get(i).map_or(n, |g| ident(&g.name)), t))
                            .collect()
                    }
                    TableFactor::Table {
                        name,
                        alias,
                        args: None,
                        ..
                    } if alias.as_ref().is_none_or(|a| a.columns.is_empty()) => {
                        let parts: Vec<String> =
                            name.0.iter().filter_map(|p| p.as_ident().map(ident)).collect();
                        let key = match parts.as_slice() {
                            [n] if self.with.iter().flatten().any(|w| w == n) => None,
                            [n] => crate::path::full_found(n, |f| relations.contains_key(f)),
                            [s, n] => Some(format!("{s}.{n}")),
                            _ => None,
                        };
                        let by = alias.as_ref().map(|a| ident(&a.name)).or_else(|| parts.last().cloned());
                        match key.as_ref().and_then(|k| relations.get(k)) {
                            Some(r) => {
                                r.columns.iter().zip(&r.types).map(|(c, t)| (by.clone(), c.clone(), *t)).collect()
                            }
                            None => Vec::new(),
                        }
                    }
                    _ => Vec::new(),
                };
                out.push(columns);
            }
        }
        out
    }

    /// The type an argument of a function in FROM is of, as the statement's analysis types it over
    /// the items before the function, the queries around it and the parameters, a column before a
    /// parameter of its name.
    fn argument_type(
        &self,
        e: &Expr,
        here: &[Vec<super::typed::TypedColumn>],
        before: &[(String, Vec<String>, bool)],
        release: u8,
    ) -> Option<u32> {
        use super::pipeline::OUTER;
        if !self.known() {
            return None;
        }
        let mut columns: Vec<super::typed::TypedColumn> = here.iter().flatten().cloned().collect();
        let met = self.met.iter().map(|m| m.1);
        for (d, (level, before)) in self.typed.iter().zip(met).rev().enumerate() {
            let mark = OUTER.to_string().repeat(d + 1);
            let k = before.unwrap_or(level.len()).min(level.len());
            for (q, n, t) in level[..k].iter().flatten() {
                columns.push((Some(format!("{mark}{}", q.as_deref().unwrap_or_default())), n.clone(), *t));
            }
        }
        let mark = OUTER.to_string().repeat(self.typed.len() + 1);
        for (i, (name, t)) in self.params.iter().enumerate() {
            columns.push((Some(mark.clone()), format!("${}", i + 1), Some(*t)));
            let named = |n: &String| before.iter().any(|(_, c, _)| c.contains(n)) || self.holds(n);
            if let Some(n) = name.as_ref().filter(|n| !named(n)) {
                columns.push((Some(mark.clone()), n.clone(), Some(*t)));
            }
        }
        let types = super::pipeline::typed_on(e, &columns, release).ok()?;
        oid_of(types.get(&(e as *const Expr)).copied(), release)
    }

    /// The type an argument of a function in FROM is of, where its words say: a parameter, by its
    /// name where no column in reach bears it or by `$n`; a cast; an array's constructor, an array
    /// of a type not known (`named::ANYARRAY`).
    fn expr_type(
        &self,
        e: &Expr,
        before: &[(String, Vec<String>, bool)],
        release: u8,
    ) -> Option<u32> {
        let param = |t: ColumnType| oid_of(Some(t), release);
        match e {
            Expr::Nested(x) => self.expr_type(x, before, release),
            Expr::Identifier(i) => {
                let n = crate::catalog::ident(i);
                let column = before.iter().any(|(r, c, _)| *r == n || c.contains(&n));
                if column || self.holds(&n) || self.item(&n).is_some() || !self.known() {
                    return None;
                }
                // A parameter a walk before this one wrote as `"$n"`.
                if let Some(k) = n.strip_prefix('$').and_then(|k| k.parse::<usize>().ok()) {
                    return param(self.params.get(k.checked_sub(1)?)?.1);
                }
                let (_, t) = self.params.iter().find(|(p, _)| p.as_deref() == Some(&n))?;
                param(*t)
            }
            Expr::Value(v) => match &v.value {
                sqlparser::ast::Value::Placeholder(p) => {
                    let n: usize = p.strip_prefix('$')?.parse().ok()?;
                    param(self.params.get(n.checked_sub(1)?)?.1)
                }
                _ => None,
            },
            Expr::Cast { data_type, .. }
            | Expr::TypedString(sqlparser::ast::TypedString { data_type, .. }) => {
                crate::regs::type_oid(&data_type.to_string(), release).ok()
            }
            Expr::Array(_) => Some(super::named::ANYARRAY),
            _ => None,
        }
    }

    /// Whether the walk is inside a query that reads a relation.
    fn reading(&self) -> bool {
        self.seen().any(|l| !matches!(l, Seen::Nothing))
    }

    /// Whether every FROM item in reach is known.
    fn known(&self) -> bool {
        !self.seen().any(|l| matches!(l, Seen::Unknown))
    }

    /// The FROM items in reach, the innermost query's first.
    fn in_reach(&self) -> impl Iterator<Item = &(String, Vec<String>, bool)> {
        self.seen().rev().flat_map(|l| match l {
            Seen::Items(i) => i,
            _ => &[],
        })
    }

    /// Whether a FROM item in reach holds a column of that name.
    fn holds(&self, column: &str) -> bool {
        self.in_reach().any(|(_, columns, table)| {
            columns.iter().any(|c| c == column)
                || *table && crate::oids::SYSTEM_COLUMNS.contains(&column)
        })
    }

    /// The FROM item in reach of that name, the innermost first.
    fn item(&self, name: &str) -> Option<&(String, Vec<String>, bool)> {
        self.in_reach().find(|(n, _, _)| n == name)
    }
}

/// The names a body's walk refuses, in PostgreSQL's words: a name no parameter has, or no column of
/// a relation its subqueries read, a relation the body holds none of, a function neither the DDL nor
/// pg_catalog holds.
struct Unknowns<'a> {
    types: &'a super::typed::Types,
    relations: Option<&'a Relations>,
    carried: &'a Carried,
    scopes: Scopes,
    names_of_calls: std::collections::HashSet<*const Expr>,
    why: Option<String>,
}

impl Unknowns<'_> {
    /// A column a subquery names that no relation in reach holds, as PostgreSQL's
    /// `errorMissingColumn` refuses it; none where it is held, or where a relation in reach is not
    /// known here.
    fn missing(&self, e: &Expr) -> Option<String> {
        use crate::catalog::ident;
        if !self.scopes.known() {
            return None;
        }
        let reach: Vec<(String, Vec<String>)> = self
            .scopes
            .in_reach()
            .filter(|(n, _, _)| !n.is_empty())
            .map(|(n, c, _)| (n.clone(), c.clone()))
            .collect();
        match e {
            Expr::Identifier(i) => {
                let n = ident(i);
                // An item's name alone is its whole row.
                (!self.scopes.holds(&n) && self.scopes.item(&n).is_none()).then(|| match self.scopes.unreached(&n) {
                    Some(arm) => format!(
                        "column \"{n}\" does not exist\nDETAIL:  There is a column named \"{n}\" \
                         in table \"{arm}\", but it cannot be referenced from this part of the \
                         query."
                    ),
                    None => {
                        let hint = super::hint::column_hint(&reach, None, &n).unwrap_or_default();
                        format!("column \"{n}\" does not exist{hint}")
                    }
                })
            }
            Expr::CompoundIdentifier(parts) if parts.len() == 2 => {
                let (q, n) = (ident(&parts[0]), ident(&parts[1]));
                match self.scopes.item(&q) {
                    None => Some(format!("missing FROM-clause entry for table \"{q}\"")),
                    Some((_, columns, table)) => {
                        let held = columns.iter().any(|c| *c == n)
                            || *table && crate::oids::SYSTEM_COLUMNS.contains(&n.as_str());
                        (!held).then(|| {
                            let hint =
                                super::hint::column_hint(&reach, Some(&q), &n).unwrap_or_default();
                            format!("column {q}.{n} does not exist{hint}")
                        })
                    }
                }
            }
            _ => None,
        }
    }
}

impl sqlparser::ast::Visitor for Unknowns<'_> {
    type Break = ();

    fn pre_visit_query(&mut self, q: &sqlparser::ast::Query) -> ControlFlow<()> {
        self.scopes.enter(q, self.relations);
        // Its FROM's relations found before any name inside it, as PostgreSQL's parser opens them.
        if let Some(why) = unopened(q, &self.scopes.with) {
            self.why = Some(why);
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, _: &sqlparser::ast::Query) -> ControlFlow<()> {
        self.scopes.leave();
        ControlFlow::Continue(())
    }

    fn pre_visit_select(&mut self, s: &sqlparser::ast::Select) -> ControlFlow<()> {
        self.scopes.arm(s, self.relations);
        ControlFlow::Continue(())
    }

    fn post_visit_select(&mut self, s: &sqlparser::ast::Select) -> ControlFlow<()> {
        self.scopes.arm_left(s, self.relations);
        ControlFlow::Continue(())
    }

    fn pre_visit_order_by(&mut self, _: &sqlparser::ast::OrderBy) -> ControlFlow<()> {
        self.scopes.ordering();
        ControlFlow::Continue(())
    }

    fn pre_visit_table_factor(&mut self, t: &sqlparser::ast::TableFactor) -> ControlFlow<()> {
        self.scopes.factor(t);
        ControlFlow::Continue(())
    }

    fn post_visit_table_factor(&mut self, t: &sqlparser::ast::TableFactor) -> ControlFlow<()> {
        self.scopes.factor_left(t);
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, e: &Expr) -> ControlFlow<()> {
        if self.names_of_calls.contains(&(e as *const Expr)) {
            return ControlFlow::Continue(());
        }
        self.names_of_calls.extend(argument_names(e));
        // A field's name after a value is the field, never a column.
        if let Expr::CompoundFieldAccess { access_chain, .. } = e {
            for a in access_chain {
                if let sqlparser::ast::AccessExpr::Dot(x) = a {
                    self.names_of_calls.insert(x as *const Expr);
                }
            }
        }
        let parameter = |i: &sqlparser::ast::Ident| i.quote_style == Some('"') && i.value.starts_with('$');
        let found = match e {
            Expr::Identifier(i) if parameter(i) => None,
            Expr::CompoundIdentifier(p) if parameter(&p[0]) => None,
            Expr::Identifier(_) | Expr::CompoundIdentifier(_) if self.scopes.reading() => {
                self.missing(e)
            }
            Expr::Identifier(i) => {
                Some(format!("column \"{}\" does not exist", crate::catalog::ident(i)))
            }
            Expr::CompoundIdentifier(parts) if parts.len() >= 2 => Some(format!(
                "missing FROM-clause entry for table \"{}\"",
                crate::catalog::ident(&parts[parts.len() - 2])
            )),
            Expr::Function(f) => unknown_function(f, self.types, self.carried),
            _ => None,
        };
        match found {
            Some(w) => {
                self.why = Some(w);
                ControlFlow::Break(())
            }
            None => ControlFlow::Continue(()),
        }
    }
}

/// Whether a body names a column or a function the function cannot read, refused in PostgreSQL's
/// words, as `Unknowns` finds them; the names of its subqueries checked against `relations` where
/// given, as the function is made, and left to the call where not.
fn unknown_name(
    body: &Expr,
    types: &super::typed::Types,
    release: u8,
    relations: Option<&Relations>,
) -> Option<String> {
    let c = carried(release);
    let mut walk = Unknowns {
        types,
        relations,
        carried: &c,
        scopes: Scopes::default(),
        names_of_calls: Default::default(),
        why: None,
    };
    let _ = sqlparser::ast::Visit::visit(body, &mut walk);
    walk.why
}

/// A call of a function neither the DDL nor pg_catalog holds, refused as PostgreSQL refuses it.
fn unknown_function(
    f: &sqlparser::ast::Function,
    types: &super::typed::Types,
    c: &Carried,
) -> Option<String> {
    let called = crate::catalog::object_name(&f.name);
    let bare = called.strip_prefix("pg_catalog.").unwrap_or(&called);
    // The marks the reading before the parser writes are known.
    let known = super::pipeline::function_name(f).starts_with('\u{3}')
        || found(&called).is_some()
        || !bare.contains('.') && (c.by_name.contains_key(bare) || SYNTAX.contains(&bare));
    (!known).then(|| {
        let args: Vec<Option<ColumnType>> = match &f.args {
            sqlparser::ast::FunctionArguments::List(l) => l
                .args
                .iter()
                .map(|a| match a {
                    sqlparser::ast::FunctionArg::Unnamed(sqlparser::ast::FunctionArgExpr::Expr(
                        x,
                    )) => types.get(&(x as *const Expr)).copied(),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        super::typed::no_form(&called, &args).to_string()
    })
}

/// The calls PostgreSQL's grammar reads as syntax of its own, which pg_proc holds under no name.
const SYNTAX: &[&str] = &[
    "coalesce",
    "nullif",
    "greatest",
    "least",
    "current_date",
    "current_time",
    "current_timestamp",
    "localtime",
    "localtimestamp",
    "current_user",
    "current_role",
    "session_user",
    "user",
    "current_catalog",
    "current_schema",
    "row",
];

/// The parameters a body names, as PostgreSQL's parser finds them in a SQL function's body.
struct Naming<'a> {
    function: &'a str,
    names: &'a [Option<String>],
    to: &'a dyn Fn(usize) -> Expr,
    uses: Vec<usize>,
    beyond: Option<String>,
    /// The relations the body's subqueries may read, where the catalog is given.
    relations: Option<&'a Relations>,
    /// The queries the walk is inside, and what each one's FROM gives.
    scopes: Scopes,
    /// The names of named arguments met so far, which name a call's parameter, never a value.
    names_of_calls: std::collections::HashSet<*const Expr>,
}

/// The names a call gives its named arguments, which an expression's walk meets as expressions.
fn argument_names(e: &Expr) -> Vec<*const Expr> {
    match e {
        Expr::Function(f) => match &f.args {
            sqlparser::ast::FunctionArguments::List(l) => l
                .args
                .iter()
                .filter_map(|a| match a {
                    sqlparser::ast::FunctionArg::ExprNamed { name, .. } => Some(name as *const Expr),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

impl sqlparser::ast::VisitorMut for Naming<'_> {
    type Break = ();

    fn pre_visit_query(&mut self, q: &mut sqlparser::ast::Query) -> ControlFlow<()> {
        self.scopes.enter(q, self.relations);
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, _: &mut sqlparser::ast::Query) -> ControlFlow<()> {
        self.scopes.leave();
        ControlFlow::Continue(())
    }

    fn pre_visit_select(&mut self, s: &mut sqlparser::ast::Select) -> ControlFlow<()> {
        self.scopes.arm(s, self.relations);
        ControlFlow::Continue(())
    }

    fn post_visit_select(&mut self, s: &mut sqlparser::ast::Select) -> ControlFlow<()> {
        self.scopes.arm_left(s, self.relations);
        ControlFlow::Continue(())
    }

    fn pre_visit_order_by(&mut self, _: &mut sqlparser::ast::OrderBy) -> ControlFlow<()> {
        self.scopes.ordering();
        ControlFlow::Continue(())
    }

    fn pre_visit_table_factor(&mut self, t: &mut sqlparser::ast::TableFactor) -> ControlFlow<()> {
        self.scopes.factor(t);
        ControlFlow::Continue(())
    }

    fn post_visit_table_factor(&mut self, t: &mut sqlparser::ast::TableFactor) -> ControlFlow<()> {
        self.scopes.factor_left(t);
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
        if self.names_of_calls.contains(&(e as *const Expr)) {
            return ControlFlow::Continue(());
        }
        self.names_of_calls.extend(argument_names(e));
        // A field's name after a value is the field, never a parameter.
        if let Expr::CompoundFieldAccess { access_chain, .. } = e {
            for a in access_chain.iter() {
                if let sqlparser::ast::AccessExpr::Dot(x) = a {
                    self.names_of_calls.insert(x as *const Expr);
                }
            }
        }
        let named = |n: &str| self.names.iter().position(|x| x.as_deref() == Some(n));
        // A parameter's name and a field's, where no relation in reach bears the first: the
        // parameter's field.
        if let Expr::CompoundIdentifier(parts) = e {
            let first = crate::catalog::ident(&parts[0]);
            let reach = !self.scopes.reading() || self.scopes.known();
            if let (2, Some(i), true, None) =
                (parts.len(), named(&first), reach, self.scopes.item(&first))
            {
                self.uses[i] += 1;
                let field = Expr::Identifier(parts[1].clone());
                *e = Expr::CompoundFieldAccess {
                    root: Box::new(Expr::Nested(Box::new((self.to)(i + 1)))),
                    access_chain: vec![sqlparser::ast::AccessExpr::Dot(field)],
                };
                if let Expr::CompoundFieldAccess { access_chain, .. } = e {
                    if let Some(sqlparser::ast::AccessExpr::Dot(x)) = access_chain.first() {
                        self.names_of_calls.insert(x as *const Expr);
                    }
                }
                return ControlFlow::Continue(());
            }
        }
        let at = match e {
            Expr::Value(v) => match &v.value {
                sqlparser::ast::Value::Placeholder(p) => {
                    match p.strip_prefix('$').and_then(|n| n.parse::<usize>().ok()) {
                        Some(n) if n >= 1 && n <= self.uses.len() => Some(n - 1),
                        _ => {
                            self.beyond.get_or_insert(format!("there is no parameter {p}"));
                            None
                        }
                    }
                }
                _ => None,
            },
            // Inside a subquery reading a relation, a column of a relation in reach comes before
            // a parameter of its name; where one in reach is not known here, the name is left.
            _ if self.scopes.reading() && !self.scopes.known() => None,
            Expr::Identifier(i) if self.scopes.holds(&crate::catalog::ident(i)) => None,
            Expr::Identifier(i) => named(&crate::catalog::ident(i)),
            Expr::CompoundIdentifier(parts)
                if parts.len() == 2
                    && crate::catalog::ident(&parts[0]) == self.function
                    && self.scopes.item(self.function).is_none() =>
            {
                named(&crate::catalog::ident(&parts[1]))
            }
            _ => None,
        };
        if let Some(i) = at {
            self.uses[i] += 1;
            *e = (self.to)(i + 1);
        }
        ControlFlow::Continue(())
    }
}

/// Each parameter a function's body names, by `$n`, by its name, or by the function's name and its
/// name, written as `to` writes the n-th; a name inside a subquery that reads a relation left to
/// the column of that name of a relation in reach, `relations` saying which hold it, and left
/// whole where no catalog is given; a function in its FROM whose forms differ known by the one
/// `types`, the parameters' types, choose. How often each is named, and the first `$n` past the
/// last parameter.
pub(crate) fn parameters_named<V: sqlparser::ast::VisitMut>(
    body: &mut V,
    function: &str,
    names: &[Option<String>],
    types: &[ColumnType],
    relations: Option<&Relations>,
    to: &dyn Fn(usize) -> Expr,
) -> (Vec<usize>, Option<String>) {
    let mut n = Naming {
        function: function.rsplit('.').next().unwrap_or(function),
        names,
        to,
        uses: vec![0; names.len()],
        beyond: None,
        relations,
        scopes: Scopes {
            params: names.iter().cloned().zip(types.iter().copied()).collect(),
            ..Scopes::default()
        },
        names_of_calls: Default::default(),
    };
    let _ = body.visit(&mut n);
    (n.uses, n.beyond)
}

/// The domain each of a function's parameters is of, one for each.
fn parameter_domains(n: usize, domains: &[Option<String>]) -> Vec<Option<String>> {
    (0..n).map(|i| domains.get(i).cloned().flatten()).collect()
}

/// A function made ready: its parameters named as columns, its body typed with them, the names of
/// its subqueries read over `relations` where given.
fn made(f: &Function, release: u8, relations: Option<&Relations>) -> Own {
    let mut body = Box::new(f.body.clone());
    let (uses, beyond) =
        parameters_named(body.as_mut(), &f.name, &f.arg_names, &f.args, relations, &|n| {
            Expr::Identifier(sqlparser::ast::Ident::with_quote('"', format!("${n}")))
        });
    let columns: Vec<(Option<String>, String, Option<ColumnType>)> = f
        .args
        .iter()
        .enumerate()
        .map(|(i, t)| (None, format!("${}", i + 1), Some(*t)))
        .collect();
    // A parameter of a domain is a value of its domain.
    let _domains = super::typed::domains_held(parameter_domains(f.args.len(), &f.arg_domains));
    super::registered::noted_expr(body.as_mut(), &columns, release);
    let (types, refused) = match beyond {
        Some(why) => (Default::default(), Some(why)),
        None => match super::pipeline::typed_on(&body, &columns, release) {
            Ok(t) => {
                let why = unknown_name(&body, &t, release, relations);
                (t, why)
            }
            Err(e) => (Default::default(), Some(e.to_string())),
        },
    };
    let held = props(&body, &|x| types.get(&(x as *const Expr)).copied(), release);
    // A body that reads relations, or of several statements, is called as its statements, which the
    // snail asking it reads over its own relations.
    let question = (held.sublink
        || f.retset
        || !f.before.is_empty()
        || (f.form != crate::catalog::BodyForm::Return
            && writing::kind_of(&f.statement).is_some()))
    .then(|| question_text(f));
    // Each DEFAULT typed over no row, as a call reads it in its argument's place.
    let mut refused = refused;
    let defaults = f
        .defaults
        .iter()
        .map(|e| {
            let expr = Box::new(e.clone());
            let types = match super::pipeline::typed_on(&expr, &[], release) {
                Ok(t) => t,
                Err(err) => {
                    refused.get_or_insert(err.to_string());
                    Default::default()
                }
            };
            Defaulted { expr, types }
        })
        .collect();
    // A body made unread refused as 18.6 refuses it where it is called; one naming what another snail
    // holds, where its snail is read alone, by name.
    let unread = f.unread.as_ref().map(|why| crate::ddl::unread_refused(f, why));
    let refused = unread.or(f.elsewhere.clone()).or(refused);
    Own {
        name: f.name.clone(),
        args: f.args.clone(),
        names: f.arg_names.clone(),
        variadic: f.modes.contains(&'v'),
        defaults,
        returns: f.returns,
        domains: f.arg_domains.clone(),
        output_domains: f.output_domains.clone(),
        returns_domain: f.returns_domain.clone(),
        outputs: f.outputs.clone(),
        fields: result_fields(&f.outputs, f.returns),
        retset: f.retset,
        strict: f.strict,
        volatility: f.volatility,
        body,
        types,
        uses,
        held,
        before: f.before.clone(),
        question,
        refused,
        kind: f.kind,
        config: f.config.clone(),
        definer: f.definer,
        unchecked: f.unchecked,
        source: f.source.clone(),
        folding: None,
    }
}

/// The record a function's OUT parameters make: a field for each, named by it, an unnamed one by
/// its place among them (`column2`), as PostgreSQL's build_function_result_tupdesc names it.
pub(crate) fn outputs_record(outputs: &[(Option<String>, ColumnType)]) -> ColumnType {
    use crate::composed::{Composed, Field};
    let fields = outputs
        .iter()
        .enumerate()
        .map(|(i, (n, t))| {
            Field::new(&n.clone().unwrap_or_else(|| format!("column{}", i + 1)), *t)
        })
        .collect();
    crate::composed::type_of(Composed::Record {
        name: "record".into(),
        fields,
    })
}

/// The fields a function's question's columns fill, each its name and type: its OUT parameters
/// where it has several, else those of the composite RETURNS names; none for any other result.
pub(crate) fn result_fields(
    outputs: &[(Option<String>, ColumnType)],
    returns: ColumnType,
) -> Vec<(Option<String>, ColumnType)> {
    use crate::composed::Composed;
    match (outputs.len(), returns) {
        (2.., _) => outputs.to_vec(),
        (0, ColumnType::Composed(r)) => match r.def() {
            Composed::Record { name, fields } if name != "record" => {
                fields.iter().map(|f| (Some(f.name.clone()), f.ty)).collect()
            }
            _ => Vec::new(),
        },
        // A procedure's one INOUT or OUT parameter makes a record of it.
        (1, ColumnType::Composed(r)) => match r.def() {
            Composed::Record { name, .. } if name == "record" => outputs.to_vec(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// A row of a function's question as its result: the record its fields make, or where its one
/// column is the whole row, that column.
fn row_value(g: &Own, row: Vec<Value>) -> Result<Value> {
    let row = match row.len() == g.output_domains.len() && g.output_domains.len() > 1 {
        true => row
            .into_iter()
            .zip(&g.output_domains)
            .map(|(v, d)| of_domain(v, d.as_deref()))
            .collect::<Result<Vec<_>>>()?,
        false => row,
    };
    match row.len() == 1 && g.fields.len() > 1 {
        true => super::handed::fitted(row.into_iter().next().unwrap_or(Value::Null), g.returns, false),
        false => outputs_value(g.returns, row),
    }
}

/// A value given to, or made by, a function as its domain takes it: its NOT NULL and CHECKs met;
/// as it is where no domain is declared.
fn of_domain(v: Value, domain: Option<&str>) -> Result<Value> {
    let Some(d) = domain else {
        return Ok(v);
    };
    let cast = super::image::parse_expr(&format!("CAST(value AS {d})"))?;
    let release = crate::read::handed::release_held();
    super::pipeline::eval_on(&cast, &["value".to_string()], &[v], release, &Casings::default())
}

/// Why a body of type `t` does not return what its function returns, as CREATE FUNCTION refuses
/// it; none where it does, or returns void or records of no OUT parameters.
fn returns_unmatched(returns: ColumnType, t: ColumnType) -> Option<String> {
    let free = returns == super::prng::VOID || record_of_none(returns);
    (!free && t != returns && !crate::catalog::assignable(t, returns)).then(|| {
        format!(
            "return type mismatch in function declared to return {}\nDETAIL:  Actual return type is {}.",
            crate::regs::type_shown(returns),
            crate::regs::type_shown(t)
        )
    })
}

/// A body made under check_function_bodies off refused where its last statement `text`, read as `q`,
/// does not return what its function returns, as 18.6 checks it where it is called: one column of
/// a type assignable to it, or a column assignable to each field. None where it does, where its
/// columns are not known here, or where the body was checked as it was made.
fn question_refused(
    g: &Own,
    text: &str,
    q: &sqlparser::ast::Query,
    relations: &Relations,
    release: u8,
) -> Option<Error> {
    let last = g.question.as_deref().is_some_and(|t| std::ptr::eq(t, text));
    if !(g.unchecked && last) {
        return None;
    }
    let why = question_unmatched(g, q, relations, release)?;
    let name = g.name.rsplit('.').next().unwrap_or(&g.name);
    let at = g.before.len() + 1;
    Some(Error::new(format!("{why}\nCONTEXT:  SQL function \"{name}\" statement {at}")))
}

/// Why a question `q` does not return what `g` returns; none where it does, or where its columns
/// are not known here.
fn question_unmatched(
    g: &Own,
    q: &sqlparser::ast::Query,
    relations: &Relations,
    release: u8,
) -> Option<String> {
    use sqlparser::ast::{SelectItem, SetExpr};
    if g.returns == super::prng::VOID || record_of_none(g.returns) {
        return None;
    }
    let n = columns_written(q, relations)?;
    let types = subquery_types(q, relations, &g.args, release).unwrap_or_default();
    if g.fields.is_empty() {
        return match n {
            1 => returns_unmatched(g.returns, types.first().copied().flatten()?),
            _ => Some(crate::ddl::one_column(g.returns).0),
        };
    }
    let mismatch = |why: String| {
        let shown = crate::regs::type_shown(g.returns);
        Some(format!("return type mismatch in function declared to return {shown}\nDETAIL:  {why}"))
    };
    // A composite's one column of its own type is the whole row.
    let whole = |t: &Option<ColumnType>| t.is_none_or(|t| t == g.returns);
    match types.as_slice() {
        [t] if n == 1 && g.outputs.is_empty() && g.fields.len() > 1 && whole(t) => return None,
        _ if n < g.fields.len() => return mismatch("Final statement returns too few columns.".into()),
        _ if n > g.fields.len() => return mismatch("Final statement returns too many columns.".into()),
        _ => {}
    }
    let quoted = |i: usize| match q.body.as_ref() {
        SetExpr::Select(s) => match s.projection.get(i) {
            Some(SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. }) => {
                super::pipeline::quoted(e)
            }
            _ => false,
        },
        _ => false,
    };
    types.iter().zip(&g.fields).enumerate().find_map(|(i, (t, (_, want)))| {
        let t = t.or_else(|| quoted(i).then_some(ColumnType::Text(None)))?;
        let (shown, wanted) = (crate::regs::type_shown(t), crate::regs::type_shown(*want));
        let at = i + 1;
        let why = format!("Final statement returns {shown} instead of {wanted} at column {at}.");
        (t != *want && !crate::catalog::assignable(t, *want)).then(|| mismatch(why)).flatten()
    })
}

/// The result of a call, fitted to what it returns and to the domain it is declared of.
fn returned(g: &Own, v: Value) -> Result<Value> {
    of_domain(super::handed::fitted(v, g.returns, false)?, g.returns_domain.as_deref())
}

/// The name a call's one column takes in FROM where its function is the file's of one named OUT
/// parameter, as PostgreSQL's chooseScalarFunctionAlias takes it before the call's alias.
pub(super) fn result_name(f: &sqlparser::ast::Function) -> Option<String> {
    let called = crate::catalog::object_name(&f.name);
    let g = found(&called)?;
    match g.outputs.as_slice() {
        [(Some(n), _)] => Some(n.clone()),
        _ => None,
    }
}

/// A function's body as the statement a call runs: RETURN's expression, or a RETURN inside BEGIN
/// ATOMIC, selected; any other statement as written.
fn question_text(f: &Function) -> String {
    match f.form {
        crate::catalog::BodyForm::Return => format!("SELECT {}", f.statement),
        _ => match crate::ddl::returned(&f.statement) {
            Some(e) => format!("SELECT {e}"),
            None => f.statement.clone(),
        },
    }
}

/// The type a function's body gives, typed as 18.6 types it when the function is made: a quoted
/// body after `before` and itself, its pg_proc row standing by then; a body in SQL's own words
/// after `before` alone, read before the row is made. Its subqueries' names read over
/// `relations`: refused where its parser refuses the body. A quoted literal alone is text; a
/// statement, or a subquery alone, its one column's type. A call of a name they share is chosen
/// against the catalog `catalog` makes. Where `finder` is given, each relation a statement names
/// is found by it first, as the statement reads it.
pub(crate) fn body_type(
    before: &[Function],
    f: &Function,
    release: u8,
    relations: &Relations,
    finder: Option<Finder>,
    catalog: impl FnOnce() -> crate::catalog::Catalog,
) -> Result<Option<ColumnType>> {
    let quoted = f.form == crate::catalog::BodyForm::Quoted;
    let all: Vec<Function> = before
        .iter()
        .cloned()
        .chain(quoted.then(|| f.clone()))
        .collect();
    let _held = holding_with(&[], release, choosing(&all, catalog));
    let held = made_all(&all, release, Some(relations));
    // Each statement read in turn as CREATE FUNCTION reads it, those before the last first: a
    // question's names over the relations and the parameters, a write's in its clauses' order; a
    // statement of another kind as written.
    let finds = finder.is_some();
    let _finding = finding(finder);
    for text in &f.before {
        let scanned = crate::read::scanned_unseeded(text, crate::regs::LATEST)?;
        let bound = crate::grammar::bound(&scanned);
        let parsed = super::image::parse_sql(bound.as_deref().unwrap_or(&scanned))?;
        match parsed.as_slice() {
            [sqlparser::ast::Statement::Query(q)] => {
                let mut g = f.clone();
                g.body = Expr::Subquery(q.clone());
                (g.outputs, g.before, g.retset) = (Vec::new(), Vec::new(), false);
                if let Some(why) = made(&g, release, Some(relations)).refused {
                    return Err(Error::new(why));
                }
            }
            [st] if finds => {
                if let Some(why) = write_refused(st, f, release, relations) {
                    return Err(Error::new(why));
                }
            }
            _ => {}
        }
    }
    let own = match quoted {
        true => held.last().expect("the function made").clone(),
        false => Rc::new(made(f, release, Some(relations))),
    };
    // A quoted body was made before its relations were found: its names are read again with them;
    // where it was not typed, only a relation's or a column's refusal comes before the typing's.
    let named = |why: &String| ["relation ", "cannot open relation", "column "].iter().any(|w| why.starts_with(w));
    let unfound = match (quoted && finds).then(|| unknown_name(&own.body, &own.types, release, Some(relations))) {
        Some(Some(why)) if !own.types.is_empty() || named(&why) => Some(why),
        _ => None,
    };
    if let Some(why) = unfound.or_else(|| own.refused.clone()) {
        // A call of no function, named by its arguments' types over the tables the question reads.
        if let (true, Expr::Subquery(q)) = (why.starts_with("function "), own.body.as_ref()) {
            body_typed(q, relations, &f.args, release)?;
        }
        return Err(Error::new(why));
    }
    // A set operation's arms, as its parse analysis meets them; a question's types over its tables.
    if let Expr::Subquery(q) = own.body.as_ref() {
        if matches!(q.body.as_ref(), sqlparser::ast::SetExpr::SetOperation { .. }) {
            arms_refused(q, relations, &f.args, release)?;
        }
        body_typed(q, relations, &f.args, release)?;
    }
    // A last statement that writes, of a routine returning void.
    if finds && f.form != crate::catalog::BodyForm::Return {
        let parsed = crate::read::scanned_unseeded(&f.statement, crate::regs::LATEST)
            .ok()
            .and_then(|s| super::image::parse_sql(&s).ok());
        if let Some([st]) = parsed.as_deref() {
            if let Some(why) = write_refused(st, f, release, relations) {
                return Err(Error::new(why));
            }
        }
    }
    // A record of OUT parameters, or a composite result, takes each of its question's columns by
    // assignment; a composite's one column of its own type is the whole row.
    if !own.fields.is_empty() {
        if let Expr::Subquery(q) = own.body.as_ref() {
            let quoted: Vec<bool> = match q.body.as_ref() {
                sqlparser::ast::SetExpr::Select(s) => s
                    .projection
                    .iter()
                    .map(|i| match i {
                        sqlparser::ast::SelectItem::UnnamedExpr(e)
                        | sqlparser::ast::SelectItem::ExprWithAlias { expr: e, .. } => {
                            super::pipeline::quoted(e)
                        }
                        _ => false,
                    })
                    .collect(),
                _ => Vec::new(),
            };
            let types = subquery_types(q, relations, &f.args, release).unwrap_or_default();
            if let ([t], 2..) = (types.as_slice(), own.fields.len()) {
                if t.is_some_and(|t| t != f.returns) {
                    return Err(Error::new(format!(
                        "return type mismatch in function declared to return {}\nDETAIL:  Final \
                         statement returns too few columns.",
                        crate::regs::type_shown(f.returns)
                    )));
                }
                return Ok(Some(f.returns));
            }
            for (i, (t, (_, want))) in types.iter().zip(&own.fields).enumerate() {
                let t = t.or_else(|| quoted.get(i).copied()?.then_some(ColumnType::Text(None)));
                match t {
                    Some(t) if t != *want && !crate::catalog::assignable(t, *want) => {
                        return Err(Error::new(format!(
                            "return type mismatch in function declared to return {}\n\
                             DETAIL:  Final statement returns {} instead of {} at column {}.",
                            crate::regs::type_shown(f.returns),
                            crate::regs::type_shown(t),
                            crate::regs::type_shown(*want),
                            i + 1
                        )))
                    }
                    _ => {}
                }
            }
        }
        return Ok(Some(f.returns));
    }
    let mut body = own.body.as_ref();
    while let Expr::Nested(x) = body {
        body = x;
    }
    if !matches!(body, Expr::Subquery(_)) {
        if let Some(t) = around_subqueries(body, relations, &f.args, release)? {
            return Ok(Some(t));
        }
    }
    Ok(own
        .types
        .get(&(own.body.as_ref() as *const Expr))
        .copied()
        .or_else(|| match body {
            Expr::Subquery(q) => subquery_type(q, relations, &f.args, release),
            _ => None,
        })
        .or_else(|| super::pipeline::quoted(body).then_some(ColumnType::Text(None))))
}

/// The type of a body that holds subqueries beside what it computes, typed with each subquery a
/// value of its column's type: PostgreSQL's refusal where an operator or a function takes no such
/// value, or two such values meet in no type; none where a subquery's type is not known here.
fn around_subqueries(
    body: &Expr,
    relations: &Relations,
    args: &[ColumnType],
    release: u8,
) -> Result<Option<ColumnType>> {
    use std::ops::ControlFlow;
    let mut held = false;
    let _ = sqlparser::ast::visit_expressions(body, |x| {
        held |= matches!(x, Expr::Subquery(_));
        ControlFlow::<()>::Continue(())
    });
    if !held {
        return Ok(None);
    }
    let mut e = body.clone();
    let mut known = true;
    let _ = sqlparser::ast::visit_expressions_mut(&mut e, |x| {
        if let Expr::Subquery(q) = x {
            let cast = subquery_type(q, relations, args, release).and_then(|t| {
                super::image::parse_expr(&format!("CAST(NULL AS {})", super::typed::type_name(t)))
                    .ok()
            });
            match cast {
                Some(c) => *x = Expr::Nested(Box::new(c)),
                None => known = false,
            }
        }
        ControlFlow::<()>::Continue(())
    });
    if !known {
        return Ok(None);
    }
    let columns: Vec<(Option<String>, String, Option<ColumnType>)> = args
        .iter()
        .enumerate()
        .map(|(i, &t)| (None, format!("${}", i + 1), Some(t)))
        .collect();
    let types = match super::pipeline::typed_on(&e, &columns, release) {
        Ok(types) => types,
        Err(err) if matches!(err.sqlstate(), Some("42883" | "42804")) => return Err(err),
        Err(_) => return Ok(None),
    };
    // A string beside a number, by an operator of arithmetic or comparison: no form takes them; a
    // CASE's results, its ELSE's first, of no common type.
    let mut refused = None;
    let _ = sqlparser::ast::visit_expressions(&e, |x| {
        use sqlparser::ast::BinaryOperator as B;
        if let Expr::Case {
            conditions,
            else_result,
            ..
        } = x
        {
            let results: Vec<Option<ColumnType>> = else_result
                .iter()
                .map(|r| r.as_ref())
                .chain(conditions.iter().map(|c| &c.result))
                .map(|r| types.get(&(r as *const Expr)).copied())
                .collect();
            if let Err(why) = super::typed::common_type(&results, "CASE") {
                refused = Some(why);
                return ControlFlow::Break(());
            }
        }
        if let Expr::BinaryOp { left, op, right } = x {
            let (a, b) = (
                types.get(&(left.as_ref() as *const Expr)).copied(),
                types.get(&(right.as_ref() as *const Expr)).copied(),
            );
            let string = |t: Option<ColumnType>| {
                matches!(t, Some(ColumnType::Text(_) | ColumnType::Bpchar(_) | ColumnType::Name))
            };
            let number = |t: Option<ColumnType>| {
                t.is_some_and(|t| t.is_integer() || t.is_float() || t.is_numeric())
            };
            let compares = matches!(
                op,
                B::Plus | B::Minus | B::Multiply | B::Divide | B::Modulo | B::Eq | B::NotEq
                    | B::Lt | B::LtEq | B::Gt | B::GtEq
            );
            if compares && (string(a) && number(b) || number(a) && string(b)) {
                refused = Some(super::typed::no_operator(
                    &super::typed::arg_name(a),
                    &op.to_string(),
                    &super::typed::arg_name(b),
                ));
                return ControlFlow::Break(());
            }
        }
        ControlFlow::Continue(())
    });
    match refused {
        Some(e) => Err(e),
        None => Ok(types.get(&(&e as *const Expr)).copied()),
    }
}

/// The type of a subquery's one column, typed over the tables its FROM names and the parameters,
/// each named `"$1"` on: none where it reads what is not known here, or its column is not typed.
fn subquery_type(
    q: &sqlparser::ast::Query,
    relations: &Relations,
    args: &[ColumnType],
    release: u8,
) -> Option<ColumnType> {
    match subquery_types(q, relations, args, release)?.as_slice() {
        [one] => *one,
        _ => None,
    }
}

/// The types of a question's columns, where each is an expression over the parameters and the
/// columns of the tables it reads; none where any item is otherwise, and none for a column its
/// typing does not tell.
fn subquery_types(
    q: &sqlparser::ast::Query,
    relations: &Relations,
    args: &[ColumnType],
    release: u8,
) -> Option<Vec<Option<ColumnType>>> {
    use sqlparser::ast::{SelectItem, SetExpr};
    let SetExpr::Select(s) = q.body.as_ref() else {
        return None;
    };
    let mut items = Vec::with_capacity(s.projection.len());
    for item in &s.projection {
        match item {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => items.push(e),
            _ => return None,
        }
    }
    if q.with.is_some() {
        return None;
    }
    let columns = select_columns(s, relations, args)?;
    items
        .into_iter()
        .map(|e| {
            let types = super::pipeline::typed_on(e, &columns, release).ok()?;
            Some(types.get(&(e as *const Expr)).copied())
        })
        .collect()
}

/// A body's question typed over the columns of the tables it reads, as CREATE FUNCTION's parse
/// analysis types it: its joins' ONs, items, WHERE, HAVING and ORDER BY in turn, each refused
/// where 18.6 finds no operator or function for its types or they do not match. Nothing where it
/// reads what is not known here.
fn body_typed(q: &sqlparser::ast::Query, relations: &Relations, args: &[ColumnType], release: u8) -> Result<()> {
    use sqlparser::ast::{SelectItem, SetExpr};
    let SetExpr::Select(s) = q.body.as_ref() else {
        return Ok(());
    };
    let Some(columns) = select_columns(s, relations, args).filter(|_| q.with.is_none()) else {
        return Ok(());
    };
    let items = s.projection.iter().filter_map(|i| match i {
        SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => Some(e),
        _ => None,
    });
    let ordered = q.order_by.iter().flat_map(|o| match &o.kind {
        sqlparser::ast::OrderByKind::Expressions(es) => es.iter().map(|e| &e.expr).collect::<Vec<_>>(),
        _ => Vec::new(),
    });
    let ons = s.from.iter().flat_map(|t| &t.joins).filter_map(|j| super::relations::join_on(&j.join_operator));
    // A join's ON, the WHERE and HAVING each stand where a truth stands.
    let truths = ons
        .map(|e| (e, Some("JOIN/ON")))
        .chain(items.map(|e| (e, None)))
        .chain(s.selection.iter().map(|e| (e, Some("WHERE"))))
        .chain(s.having.iter().map(|e| (e, Some("HAVING"))))
        .chain(ordered.map(|e| (e, None)));
    for (e, clause) in truths {
        let mut typing = super::typed::Typing {
            columns: &columns,
            release,
            types: Default::default(),
        };
        let typed = match clause {
            Some(c) => typing.condition(e, c),
            None => typing.type_of(e).map(|_| ()),
        };
        match typed {
            Err(e) if matches!(e.sqlstate(), Some("42883" | "42804")) => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

/// The columns a SELECT's FROM reads, each table's by its name or alias, then the parameters by
/// place; none where it reads anything but tables of `relations`.
fn select_columns(
    s: &sqlparser::ast::Select,
    relations: &Relations,
    args: &[ColumnType],
) -> Option<Vec<super::typed::TypedColumn>> {
    use crate::catalog::ident;
    use sqlparser::ast::TableFactor;
    let mut columns: Vec<super::typed::TypedColumn> = Vec::new();
    for t in &s.from {
        for f in std::iter::once(&t.relation).chain(t.joins.iter().map(|j| &j.relation)) {
            let TableFactor::Table {
                name,
                alias,
                args: None,
                ..
            } = f
            else {
                return None;
            };
            if alias.as_ref().is_some_and(|a| !a.columns.is_empty()) {
                return None;
            }
            let parts: Vec<String> = name.0.iter().filter_map(|p| p.as_ident().map(ident)).collect();
            let key = match parts.as_slice() {
                [n] => crate::path::full_found(n, |f| relations.contains_key(f))?,
                [s, n] => format!("{s}.{n}"),
                _ => return None,
            };
            let r = relations.get(&key)?;
            let by = match alias {
                Some(a) => ident(&a.name),
                None => parts.last().cloned().unwrap_or_default(),
            };
            for (c, t) in r.columns.iter().zip(&r.types) {
                columns.push((Some(by.clone()), c.clone(), *t));
            }
        }
    }
    columns.extend(
        args.iter()
            .enumerate()
            .map(|(i, &t)| (None, format!("${}", i + 1), Some(t))),
    );
    Some(columns)
}

/// A set operation's arms read as CREATE FUNCTION's parse analysis reads them, each pair as its
/// operator meets them: of other widths, of a column whose types meet in no type, or with an
/// untyped literal its column's type does not read, refused in 18.6's words. Nothing where an arm
/// is not typed here.
fn arms_refused(
    q: &sqlparser::ast::Query,
    relations: &Relations,
    args: &[ColumnType],
    release: u8,
) -> Result<()> {
    use sqlparser::ast::{SelectItem, SetExpr};
    /// A column of the arms read so far: its type, and the untyped literals still waiting for one.
    struct Arm {
        ty: Option<ColumnType>,
        literals: Vec<Expr>,
        known: bool,
    }
    fn of(
        body: &SetExpr,
        q: &sqlparser::ast::Query,
        relations: &Relations,
        args: &[ColumnType],
        release: u8,
    ) -> Result<Option<Vec<Arm>>> {
        match body {
            SetExpr::Select(s) => {
                let one = sqlparser::ast::Query {
                    body: Box::new(SetExpr::Select(s.clone())),
                    with: None,
                    ..q.clone()
                };
                let Some(types) = subquery_types(&one, relations, args, release) else {
                    return Ok(None);
                };
                let arm = s.projection.iter().zip(types).map(|(item, ty)| {
                    let e = match item {
                        SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => e,
                        _ => unreachable!("an arm subquery_types typed"),
                    };
                    let literal = ty.is_none()
                        && matches!(e, Expr::Value(v)
                            if matches!(v.value, sqlparser::ast::Value::SingleQuotedString(_)));
                    Arm {
                        ty,
                        literals: literal.then(|| e.clone()).into_iter().collect(),
                        known: ty.is_some() || literal,
                    }
                });
                Ok(Some(arm.collect()))
            }
            SetExpr::Query(inner) => of(&inner.body, inner, relations, args, release),
            SetExpr::SetOperation {
                left, op, right, ..
            } => {
                let (Some(l), Some(r)) = (
                    of(left, q, relations, args, release)?,
                    of(right, q, relations, args, release)?,
                ) else {
                    return Ok(None);
                };
                if l.len() != r.len() {
                    return Err(Error::coded(
                        "42601",
                        format!("each {op} query must have the same number of columns"),
                    ));
                }
                let mut out = Vec::with_capacity(l.len());
                for (a, b) in l.into_iter().zip(r) {
                    if !a.known || !b.known {
                        out.push(Arm { ty: None, literals: Vec::new(), known: false });
                        continue;
                    }
                    let ty = match (a.ty, b.ty) {
                        (None, None) => ColumnType::Text(None),
                        (x, y) => super::typed::common_type(&[x, y], &op.to_string())?,
                    };
                    for lit in a.literals.iter().chain(&b.literals) {
                        let cast = format!("CAST({lit} AS {})", ty.pg_name());
                        let cast = super::image::parse_expr(&cast)?;
                        super::pipeline::eval_on(&cast, &[], &[], release, &Default::default())?;
                    }
                    out.push(Arm { ty: Some(ty), literals: Vec::new(), known: true });
                }
                Ok(Some(out))
            }
            _ => Ok(None),
        }
    }
    of(&q.body, q, relations, args, release).map(|_| ())
}

/// The text a function's body and DEFAULTs are written in.
pub(crate) fn written_text(f: &Function) -> String {
    let defaults: Vec<String> = f.defaults.iter().map(|d| d.to_string()).collect();
    format!("{} {}", f.statement, defaults.join(" "))
}

/// Whether a statement's text names a function of the file whose body or DEFAULTs name text the
/// test `names` finds, itself or through another function of the file it names.
pub(crate) fn names_through(catalog: &crate::catalog::Catalog, sql: &str, names: fn(&str) -> bool) -> bool {
    let bare = |f: &Function| f.name.rsplit('.').next().unwrap_or(&f.name).to_ascii_lowercase();
    let texts: Vec<(String, String)> = catalog
        .functions
        .iter()
        .map(|f| (bare(f), written_text(f).to_ascii_lowercase()))
        .collect();
    let mut found: Vec<bool> = texts.iter().map(|(_, t)| names(t)).collect();
    loop {
        let more: Vec<usize> = (0..texts.len())
            .filter(|&i| !found[i])
            .filter(|&i| (0..texts.len()).any(|j| found[j] && texts[i].1.contains(&texts[j].0)))
            .collect();
        if more.is_empty() {
            break;
        }
        for i in more {
            found[i] = true;
        }
    }
    let lower = sql.to_ascii_lowercase();
    texts.iter().zip(&found).any(|((n, _), f)| *f && lower.contains(n.as_str()))
}

/// A parameter's type as PostgreSQL holds it: without its modifier.
pub(crate) fn parameter_type(t: ColumnType) -> ColumnType {
    super::typed::unmodified(t)
}

/// Whether the statement under way holds any function of the file's.
fn holds_any() -> bool {
    OWN.with(|o| !o.borrow().is_empty())
}

/// The function a call names, by PostgreSQL's search path: a name in a schema names that schema's;
/// a bare name the first schema's the path searches that holds one of the name, none where that is
/// pg_catalog.
fn found(called: &str) -> Option<Rc<Own>> {
    OWN.with(|o| {
        let o = o.borrow();
        if o.is_empty() {
            return None;
        }
        let of = |key: &str| o.iter().find(|g| g.name == key).cloned();
        match called.rsplit_once('.') {
            Some((s, l)) => of(&crate::path::key(s, l)),
            None => crate::path::searched_for_calls(|_| true).iter().find_map(|s| match s.as_str() {
                "pg_catalog" => built_in_name(called).then_some(None),
                _ => of(&crate::path::key(s, called)).map(Some),
            })?,
        }
    })
}

/// The function of the file's a call finds by its key, whatever the search path: of the arguments'
/// types `args` where several share the key.
fn by_key(key: &str, args: Option<&[ColumnType]>) -> Option<Rc<Own>> {
    OWN.with(|o| {
        o.borrow()
            .iter()
            .find(|g| g.name == key && args.is_none_or(|a| g.args == a))
            .cloned()
    })
}

/// The domain a call of the file's function returns: the one its name finds, or where several
/// share the name, the domain every one of them returns.
pub(super) fn result_domain(f: &sqlparser::ast::Function) -> Option<String> {
    if !holds_any() {
        return None;
    }
    let called = crate::catalog::object_name(&f.name);
    if !shared(&called) {
        return found(&called)?.returns_domain.clone();
    }
    let key = called.rsplit_once('.').map(|(s, l)| crate::path::key(s, l));
    let bare = called.rsplit('.').next().unwrap_or(&called);
    OWN.with(|o| {
        let o = o.borrow();
        let mut of = o.iter().filter(|g| match &key {
            Some(k) => g.name == *k,
            None => g.name.rsplit('.').next() == Some(bare),
        });
        let first = of.next()?.returns_domain.clone()?;
        of.all(|g| g.returns_domain.as_deref() == Some(first.as_str())).then_some(first)
    })
}

/// Whether a call names a function by a name the held functions share with another: by its name
/// alone, or by its schema where that schema holds several of the name.
fn shared(called: &str) -> bool {
    match called.rsplit_once('.') {
        None => {
            CHOOSING.with(|c| c.borrow().as_ref().is_some_and(|c| c.shared.contains(called)))
        }
        Some((s, l)) => {
            let key = crate::path::key(s, l);
            OWN.with(|o| o.borrow().iter().filter(|g| g.name == key).count() > 1)
        }
    }
}

/// The function of the file's a call finds, its arguments of the types `written` gives: where its
/// name is a shared one, the one PostgreSQL's func_get_detail chooses among every function of the
/// name in the schemas the search path searches, an earlier schema's hiding a later one's of the
/// same parameters; none where that is pg_catalog's. By `found` otherwise.
fn found_for(called: &str, written: &Written, marked: bool) -> Result<Option<Rc<Own>>> {
    let Some(choosing) = CHOOSING.with(|c| c.borrow().clone()).filter(|_| shared(called)) else {
        return Ok(found(called));
    };
    let path = crate::path::value().unwrap_or_else(|| Rc::from(""));
    let made = choosing
        .made
        .borrow()
        .iter()
        .find(|(p, n, w, m, _)| *p == path && n == called && w == written && *m == marked)
        .map(|m| m.4.clone());
    let choice = match made {
        Some(c) => c,
        None => {
            let c = choose(&choosing.catalog, called, written, marked)?;
            choosing
                .made
                .borrow_mut()
                .push((path, called.to_string(), written.clone(), marked, c.clone()));
            c
        }
    };
    Ok(match choice {
        Choice::Own(key, args, domains) => OWN.with(|o| {
            o.borrow()
                .iter()
                .find(|g| g.name == key && g.args == args && g.domains == domains)
                .cloned()
        }),
        Choice::Release => None,
        Choice::Unread => found(called),
    })
}

/// The function a call of a name chooses, as the catalog's analysis resolves it from its
/// arguments' types; refused where 18.6 finds the call not unique.
fn choose(catalog: &crate::catalog::Catalog, called: &str, written: &Written, marked: bool) -> Result<Choice> {
    use crate::deparse::analyze::{Analyzer, Node};
    let cat = crate::deparse::cat::Cat::of(catalog);
    let a = Analyzer {
        cat: &cat,
        columns: Vec::new(),
        value: None,
        scope: None,
    };
    let args: Vec<Node> = written
        .iter()
        .map(|(_, t, d)| Node::Const {
            ty: t.map_or(crate::deparse::cat::UNKNOWN, |t| {
                crate::pgcatalog::type_oid_of(catalog, t, d.as_deref())
            }),
            typmod: -1,
            text: None,
        })
        .collect();
    let names: Vec<Option<String>> = written.iter().map(|(n, _, _)| n.clone()).collect();
    // A name by its schema is looked for in that schema alone.
    let (schema, bare) = match called.rsplit_once('.') {
        Some((s, l)) => match cat.namespace_named(s) {
            Some(oid) => (Some(oid), l),
            None => return Ok(Choice::Unread),
        },
        None => (None, called),
    };
    let node = match names.iter().any(Option::is_some) {
        true => a.func_call_named(bare, schema, args, names, marked),
        false => a.func_call_as(bare, schema, args, marked),
    };
    match node {
        Ok(Node::Func { oid, .. }) => Ok(match cat.proc(oid) {
            Some(p) if cat.namespace(p.namespace) != "pg_catalog" => {
                let f = crate::deparse::function_of(catalog, oid);
                Choice::Own(
                    crate::path::key(&cat.namespace(p.namespace), &p.name),
                    f.map(|f| f.args.clone()).unwrap_or_default(),
                    f.map(|f| f.arg_domains.clone()).unwrap_or_default(),
                )
            }
            _ => Choice::Release,
        }),
        Ok(_) => Ok(Choice::Release),
        // Named in its schema, the call is named so in the refusal.
        Err(mut e) if e.0.contains(") is not unique") => {
            e.0 = e.0.replacen(&format!("function {bare}("), &format!("function {called}("), 1);
            Err(e)
        }
        Err(_) => Ok(Choice::Unread),
    }
}

/// The function of the file's a call finds, each argument typed by `type_of`, of the domain
/// `domain_of` gives.
fn found_typed(
    f: &sqlparser::ast::Function,
    called: &str,
    type_of: &dyn Fn(&Expr) -> Option<ColumnType>,
    domain_of: &dyn Fn(&Expr) -> Option<String>,
) -> Result<Option<Rc<Own>>> {
    if !shared(called) {
        return Ok(found(called));
    }
    let Some(args) = written(f)? else {
        return Ok(found(called));
    };
    let typed: Written =
        args.iter().map(|(n, x)| (n.clone(), type_of(x), domain_of(x))).collect();
    found_for(called, &typed, super::image::marked_variadic(f))
}

/// Whether a name is that of an aggregate of the file's held.
pub(super) fn is_aggregate(name: &str) -> bool {
    OWN.with(|o| {
        o.borrow()
            .iter()
            .any(|g| g.kind == 'a' && g.name.rsplit('.').next() == Some(name))
    })
}

/// The aggregate of the file's a call names, its arguments of the types given, made ready to fold;
/// none where the call names no aggregate of the file's.
pub(super) fn aggregate_of(
    f: &sqlparser::ast::Function,
    args: &[Option<ColumnType>],
) -> Result<Option<Rc<folding::Folding>>> {
    if !holds_any() {
        return Ok(None);
    }
    let called = crate::catalog::object_name(&f.name);
    let typed: Written = args.iter().map(|t| (None, *t, None)).collect();
    let Some(g) = found_for(&called, &typed, false)?.filter(|g| g.kind == 'a') else {
        return Ok(None);
    };
    if let Some(why) = &g.refused {
        return Err(Error::new(format!("{called}: {why}")));
    }
    Ok(g.folding.clone())
}

pub(crate) use folding::input_checked;

/// Whether pg_catalog holds a function of the name.
pub(crate) fn built_in_name(name: &str) -> bool {
    static NAMES: OnceLock<std::collections::HashSet<&'static str>> = OnceLock::new();
    NAMES
        .get_or_init(|| crate::functions::all().iter().map(|f| f.name).collect())
        .contains(name)
}

/// A call's arguments as written: each its name where it is given by one, and its expression.
type Arguments<'a> = Vec<(Option<String>, &'a Expr)>;

/// A call's arguments as written, each with its name where it is given by name; refused as
/// PostgreSQL's parser refuses a name given twice or a place given after a name. None where an
/// argument is written in a form a call of the file's does not read.
fn written(f: &sqlparser::ast::Function) -> Result<Option<Arguments<'_>>> {
    use sqlparser::ast::{FunctionArg, FunctionArgExpr, FunctionArguments};
    let list = match &f.args {
        FunctionArguments::None => return Ok(Some(Vec::new())),
        // `*`, which names no argument of an aggregate.
        FunctionArguments::List(l)
            if matches!(l.args.as_slice(), [FunctionArg::Unnamed(FunctionArgExpr::Wildcard)]) =>
        {
            return Ok(Some(Vec::new()))
        }
        FunctionArguments::List(l) => &l.args,
        FunctionArguments::Subquery(_) => return Ok(None),
    };
    let mut out: Vec<(Option<String>, &Expr)> = Vec::with_capacity(list.len());
    for a in list {
        let (name, x) = match a {
            FunctionArg::Unnamed(FunctionArgExpr::Expr(x)) => (None, x),
            FunctionArg::ExprNamed {
                name: Expr::Identifier(i),
                arg: FunctionArgExpr::Expr(x),
                operator: sqlparser::ast::FunctionArgOperator::RightArrow,
            }
            | FunctionArg::Named {
                name: i,
                arg: FunctionArgExpr::Expr(x),
                operator: sqlparser::ast::FunctionArgOperator::RightArrow,
            } => (Some(crate::catalog::ident(i)), x),
            _ => return Ok(None),
        };
        // The argument written VARIADIC, its value.
        let x = super::image::variadic_of(x).unwrap_or(x);
        match &name {
            Some(n) if out.iter().any(|(m, _)| m.as_deref() == Some(n)) => {
                return Err(Error::new(format!("argument name \"{n}\" used more than once")))
            }
            None if out.iter().any(|(m, _)| m.is_some()) => {
                return Err(Error::new("positional argument cannot follow named argument"))
            }
            _ => {}
        }
        out.push((name, x));
    }
    Ok(Some(out))
}

/// Where each of a function's parameters takes its value in a call, as PostgreSQL matches a call
/// to a function: the arguments by place, then each by its name at a place none took, every
/// parameter left a DEFAULT, each argument's type one its parameter takes implicitly. None where
/// the call does not match. A call whose last argument is written VARIADIC (`marked`) gives a VARIADIC
/// parameter its array as any other, that argument, where names are given, at its own place.
fn matched(g: &Own, written: &[(Option<String>, Option<ColumnType>)], marked: bool) -> Option<Vec<Given>> {
    // A VARIADIC last parameter takes the arguments from its place on, by place; a variadic function
    // is called by names only with its last argument written VARIADIC.
    let last = g.args.len().saturating_sub(1);
    let spread = g.variadic && !marked && written.len() >= g.args.len();
    if g.variadic && !marked && written.iter().any(|(n, _)| n.is_some()) {
        return None;
    }
    let given = match spread {
        true => &written[..last],
        false => written,
    };
    if given.len() > g.args.len() {
        return None;
    }
    let mut slots: Vec<Option<Given>> = vec![None; g.args.len()];
    if spread {
        if written[last..].iter().any(|(n, _)| n.is_some()) {
            return None;
        }
        slots[last] = Some(Given::Variadic(last));
    }
    for (i, (name, _)) in given.iter().enumerate() {
        let at = match name {
            None => i,
            Some(n) => g.names.iter().position(|x| x.as_deref() == Some(n.as_str()))?,
        };
        if slots[at].is_some() {
            return None;
        }
        slots[at] = Some(Given::Arg(i));
    }
    if marked && written.iter().any(|(n, _)| n.is_some()) {
        let end = written.len() - 1;
        if !matches!(slots.get(end), Some(Some(Given::Arg(i))) if *i == end) {
            return None;
        }
    }
    let required = g.args.len() - g.defaults.len();
    let slots = slots
        .into_iter()
        .enumerate()
        .map(|(at, s)| s.or_else(|| (at >= required).then(|| Given::Default(at - required))))
        .collect::<Option<Vec<Given>>>()?;
    let fits = slots.iter().zip(&g.args).all(|(s, to)| match s {
        Given::Arg(i) => {
            super::handed::implicit(written[*i].1, *to).is_some()
                || row_fields(*to).is_some() && written[*i].1.is_some_and(super::pipeline::anonymous_record)
        }
        Given::Default(_) => true,
        Given::Variadic(i) => super::typed::element_of(*to).is_some_and(|e| {
            written[*i..].iter().all(|(_, t)| super::handed::implicit(*t, e).is_some())
        }),
    });
    fits.then_some(slots)
}

/// A VARIADIC parameter's value: an array of its arguments, each taken to its element type.
fn gathered(
    to: ColumnType,
    args: &[(Option<String>, &Expr)],
    ev: impl Fn(&Expr) -> Result<Value>,
) -> Result<Value> {
    let element = super::typed::element_of(to).unwrap_or(to);
    let values = args
        .iter()
        .map(|(_, x)| super::handed::fitted(ev(x)?, element, super::pipeline::quoted(x)))
        .collect::<Result<Vec<_>>>()?;
    super::pipeline::array_of_rows(Some(element), values)
}

/// A VARIADIC parameter's value written out: an array of its arguments, each cast to its element
/// type.
fn gathered_text(to: ColumnType, args: &[&Expr]) -> String {
    let element = super::typed::element_of(to).unwrap_or(to).pg_name();
    let each: Vec<String> = args.iter().map(|x| format!("CAST(({}) AS {element})", super::image::written(*x))).collect();
    format!("CAST((ARRAY[{}]) AS {})", each.join(", "), to.pg_name())
}

/// The fields of a declared composite: none for any other type, a row constructor's record among
/// them.
fn row_fields(t: ColumnType) -> Option<Vec<crate::composed::Field>> {
    let ColumnType::Composed(r) = t else {
        return None;
    };
    match r.def() {
        crate::composed::Composed::Record { name, fields } if name != "record" => Some(fields.clone()),
        _ => None,
    }
}

/// Each record of no declared type a parameter of a composite takes, held to it as 18.6's
/// coerce_record_to_complex holds it before any row: a row constructor's values, or a record's
/// fields, one a field in turn, each taken implicitly, a literal of no type yet as any; refused in
/// its words where one is not, where they run out or are left over, or where no fields are known.
fn rows_held(
    g: &Own,
    slots: &[Given],
    args: &[(Option<String>, &Expr)],
    type_of: &mut dyn FnMut(&Expr) -> Result<Option<ColumnType>>,
) -> Result<()> {
    for (at, s) in slots.iter().enumerate() {
        let Given::Arg(i) = s else { continue };
        let (x, to) = (args[*i].1, g.args[at]);
        let Some(from) = type_of(x)?.filter(|t| super::pipeline::anonymous_record(*t)) else {
            continue;
        };
        let Some(fields) = row_fields(to) else { continue };
        let refused = |detail: &str| {
            let detail = match detail {
                "" => String::new(),
                d => format!("\nDETAIL:  {d}"),
            };
            let shown = crate::regs::type_shown(to);
            Error::coded("42846", format!("cannot cast type record to {shown}{detail}"))
        };
        let given: Vec<Option<ColumnType>> = match super::pipeline::cast_row_parts(x) {
            Some(parts) => {
                let mut out = Vec::new();
                for p in parts? {
                    let untyped = super::pipeline::quoted(p)
                        || matches!(p, Expr::Value(v) if v.value == sqlparser::ast::Value::Null);
                    out.push(if untyped { None } else { type_of(p)? });
                }
                out
            }
            None => match row_fields_any(from) {
                Some(f) if !f.is_empty() => f.iter().map(|f| Some(f.ty)).collect(),
                _ => return Err(refused("")),
            },
        };
        for (k, f) in fields.iter().enumerate() {
            let Some(t) = given.get(k) else {
                return Err(refused("Input has too few columns."));
            };
            if super::handed::implicit(*t, f.ty).is_none() {
                return Err(refused(&format!(
                    "Cannot cast type {} to {} in column {}.",
                    super::typed::arg_name(*t),
                    super::typed::arg_name(Some(f.ty)),
                    k + 1
                )));
            }
        }
        if given.len() > fields.len() {
            return Err(refused("Input has too many columns."));
        }
    }
    Ok(())
}

/// The fields of any record, a row constructor's among them.
fn row_fields_any(t: ColumnType) -> Option<Vec<crate::composed::Field>> {
    let ColumnType::Composed(r) = t else {
        return None;
    };
    match r.def() {
        crate::composed::Composed::Record { fields, .. } => Some(fields.clone()),
        _ => None,
    }
}

/// A record of no declared type taken by a parameter of the composite `to`: its values one a field
/// in turn, each assigned to its field, one a row constructor `x` writes as a quoted literal read
/// by the field's input. Any other value as it is.
fn row_taken(v: Value, to: ColumnType, x: &Expr) -> Result<Value> {
    let Value::Composed(from, c) = &v else {
        return Ok(v);
    };
    let (Some(fields), Some(own), crate::composed::Item::Record(items)) =
        (row_fields(to), row_fields_any(*from), &c.item)
    else {
        return Ok(v);
    };
    if !super::pipeline::anonymous_record(*from) {
        return Ok(v);
    }
    let quoted: Vec<bool> = match super::pipeline::cast_row_parts(x) {
        Some(Ok(parts)) => parts.into_iter().map(super::pipeline::quoted).collect(),
        _ => Vec::new(),
    };
    let items = fields
        .iter()
        .zip(own.iter().zip(items))
        .enumerate()
        .map(|(k, (f, (o, item)))| {
            let given = super::pipeline::part_value(o.ty, item);
            super::pipeline::part_of(f.ty, given, quoted.get(k).copied().unwrap_or(false))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(super::pipeline::composed(to, crate::composed::Item::Record(items)))
}

/// `function f(a, b => c) does not exist`, each argument by its type, a named one after its name
/// as written.
fn no_form(called: &str, written: &[(Option<String>, Option<ColumnType>)]) -> Error {
    Error::new(format!(
        "function {} does not exist{}",
        signature(called, written),
        super::typed::NO_FUNCTION
    ))
}

/// A call as PostgreSQL's func_signature_string writes it: `f(integer, b => text)`.
pub(super) fn signature(called: &str, written: &[(Option<String>, Option<ColumnType>)]) -> String {
    let shown: Vec<String> = written
        .iter()
        .map(|(n, t)| match n {
            Some(n) => format!("{n} => {}", super::typed::arg_name(*t)),
            None => super::typed::arg_name(*t),
        })
        .collect();
    format!("{called}({})", shown.join(", "))
}

/// The type a call of a function of the file's returns, read before any row; none where the call
/// names none.
pub(super) fn typed(
    f: &sqlparser::ast::Function,
    type_of: &mut dyn FnMut(&Expr) -> Result<Option<ColumnType>>,
    domain_of: &dyn Fn(&Expr) -> Option<String>,
) -> Result<Option<ColumnType>> {
    if !holds_any() {
        return Ok(None);
    }
    let called = crate::catalog::object_name(&f.name);
    // A shared name's function chosen by its arguments' types, read first.
    let mut first: Option<Written> = None;
    let g = match shared(&called) {
        true => match written(f)? {
            Some(args) => {
                let mut typed = Vec::with_capacity(args.len());
                for (name, x) in &args {
                    typed.push((name.clone(), type_of(x)?, domain_of(x)));
                }
                let g = found_for(&called, &typed, super::image::marked_variadic(f))?;
                first = Some(typed);
                g
            }
            None => found(&called),
        },
        false => found(&called),
    };
    // A bare name only a function of the file's outside public has: off the search path.
    let elsewhere = g.is_none()
        && !called.contains('.')
        && !built_in_name(&called)
        && OWN.with(|o| {
            o.borrow()
                .iter()
                .any(|g| g.name.rsplit('.').next() == Some(called.as_str()))
        });
    if g.is_none() && !elsewhere {
        return Ok(None);
    }
    let typed = match first {
        Some(typed) => typed,
        None => {
            let Some(args) = written(f)? else {
                return Err(Error::new(format!("{f}: its arguments are not read")));
            };
            let mut typed = Vec::with_capacity(args.len());
            for (name, x) in &args {
                typed.push((name.clone(), type_of(x)?, None));
            }
            typed
        }
    };
    let typed: Vec<(Option<String>, Option<ColumnType>)> =
        typed.into_iter().map(|(n, t, _)| (n, t)).collect();
    let Some(g) = g.filter(|g| matched(g, &typed, super::image::marked_variadic(f)).is_some()) else {
        return Err(no_form(&called, &typed));
    };
    if let (Some(slots), Some(args)) = (matched(&g, &typed, super::image::marked_variadic(f)), written(f)?) {
        rows_held(&g, &slots, &args, type_of)?;
    }
    if g.kind == 'p' {
        return Err(Error::coded(
            "42809",
            format!(
                "{} is a procedure\nHINT:  To call a procedure, use CALL.",
                signature(&called, &typed)
            ),
        ));
    }
    match (g.kind, f.over.is_some()) {
        ('w', false) => {
            return Err(Error::coded(
                "42809",
                format!("window function {called} requires an OVER clause"),
            ))
        }
        ('w', true) => {
            return Err(Error::new(format!(
                "{called}: a window function written in SQL is not called over a window"
            )))
        }
        _ => {}
    }
    // An aggregate of the file's takes OVER, FILTER, DISTINCT and ORDER BY as any aggregate does.
    if g.kind == 'a' {
        if !f.within_group.is_empty() {
            return Err(Error::coded(
                "42809",
                format!("WITHIN GROUP is specified, but {called} is not an ordered-set aggregate"),
            ));
        }
        return Ok(Some(g.returns));
    }
    use sqlparser::ast::{DuplicateTreatment, FunctionArguments};
    let listed = matches!(&f.args, FunctionArguments::List(l)
        if l.duplicate_treatment == Some(DuplicateTreatment::Distinct) || !l.clauses.is_empty());
    if f.over.is_some() || f.filter.is_some() || !f.within_group.is_empty() || listed {
        return Err(plain_refused(f, &called));
    }
    Ok(Some(g.returns))
}

/// Whether a statement calls a function of the file's.
pub(crate) fn calls(catalog: &crate::catalog::Catalog, q: &sqlparser::ast::Query) -> bool {
    calls_in(catalog, q)
}

/// Whether anything a statement holds calls a function of the file's.
pub(crate) fn calls_in<V: sqlparser::ast::Visit>(catalog: &crate::catalog::Catalog, q: &V) -> bool {
    if catalog.functions.is_empty() {
        return false;
    }
    let named = |called: &str| {
        let (schema, last) = match called.rsplit_once('.') {
            Some((s, l)) => (Some(s), l),
            None => (None, called),
        };
        catalog.functions.iter().any(|g| {
            let (gs, gl) = match g.name.rsplit_once('.') {
                Some((s, l)) => (s, l),
                None => ("public", g.name.as_str()),
            };
            gl == last && schema.is_none_or(|s| s == gs)
        })
    };
    sqlparser::ast::visit_expressions(q, |e| match e {
        Expr::Function(f) if named(&crate::catalog::object_name(&f.name)) => ControlFlow::Break(()),
        _ => ControlFlow::Continue(()),
    })
    .is_break()
}

/// Whether anything a statement holds calls a function of the file's whose body reads relations,
/// itself or through a function of the file its body or its DEFAULTs call: such a call asks the
/// snail its body's statement.
pub(crate) fn reads_relations<V: sqlparser::ast::Visit>(
    catalog: &crate::catalog::Catalog,
    q: &V,
) -> bool {
    !catalog.functions.is_empty() && calls_reading(catalog, q, &mut Vec::new())
}

/// Whether anything a statement holds calls a VOLATILE function of the file's.
pub(crate) fn calls_volatile<V: sqlparser::ast::Visit>(
    catalog: &crate::catalog::Catalog,
    q: &V,
) -> bool {
    !catalog.functions.is_empty()
        && sqlparser::ast::visit_expressions(q, |e| match e {
            Expr::Function(f) => match named_in(catalog, &crate::catalog::object_name(&f.name)) {
                Some(g) if g.volatility == 'v' => ControlFlow::Break(()),
                _ => ControlFlow::Continue(()),
            },
            _ => ControlFlow::Continue(()),
        })
        .is_break()
}

/// Whether what a write computes reads relations only through calls of the file's VOLATILE
/// functions, and through one at least: no subquery, and no other function of the file whose body
/// reads relations. Each such call's statement sees the rows the write changed before it.
pub(crate) fn sees_its_write<V: sqlparser::ast::Visit>(
    catalog: &crate::catalog::Catalog,
    q: &V,
) -> bool {
    if catalog.functions.is_empty() {
        return false;
    }
    let mut volatile = false;
    let other = sqlparser::ast::visit_expressions(q, |e| match e {
        Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } => ControlFlow::Break(()),
        Expr::Function(f) => match named_in(catalog, &crate::catalog::object_name(&f.name)) {
            Some(g) if reading(catalog, g, &mut Vec::new()) => match g.volatility {
                'v' => {
                    volatile = true;
                    ControlFlow::Continue(())
                }
                _ => ControlFlow::Break(()),
            },
            _ => ControlFlow::Continue(()),
        },
        _ => ControlFlow::Continue(()),
    })
    .is_break();
    volatile && !other
}

/// Where what a write computes calls the file's VOLATILE functions that read relations beside a
/// subquery, or beside a call of another function of the file whose body reads relations: each
/// of those taken out, in turn, for the name `name` gives it, the expression left reading those
/// names; none where it calls no such VOLATILE function outside them.
pub(crate) fn snapshot_parts(
    catalog: &crate::catalog::Catalog,
    e: &mut Expr,
    name: &dyn Fn(usize) -> String,
) -> Vec<Expr> {
    use sqlparser::ast::VisitMut;
    struct Parts<'a> {
        catalog: &'a crate::catalog::Catalog,
        name: &'a dyn Fn(usize) -> String,
        parts: Vec<Expr>,
    }
    impl sqlparser::ast::VisitorMut for Parts<'_> {
        type Break = ();
        fn pre_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
            let part = match &*e {
                Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } => true,
                Expr::Function(f) => {
                    named_in(self.catalog, &crate::catalog::object_name(&f.name)).is_some_and(|g| {
                        g.volatility != 'v' && reading(self.catalog, g, &mut Vec::new())
                    })
                }
                _ => false,
            };
            if part {
                let named = Expr::Identifier(sqlparser::ast::Ident::with_quote(
                    '"',
                    (self.name)(self.parts.len()),
                ));
                self.parts.push(std::mem::replace(e, named));
            }
            ControlFlow::Continue(())
        }
    }
    if catalog.functions.is_empty() || !reads_relations(catalog, &*e) || sees_its_write(catalog, &*e)
    {
        return Vec::new();
    }
    let mut left = e.clone();
    let mut parts = Parts {
        catalog,
        name,
        parts: Vec::new(),
    };
    let _ = left.visit(&mut parts);
    if !sees_its_write(catalog, &left) {
        return Vec::new();
    }
    *e = left;
    parts.parts
}

fn calls_reading<V: sqlparser::ast::Visit>(
    catalog: &crate::catalog::Catalog,
    q: &V,
    seen: &mut Vec<String>,
) -> bool {
    sqlparser::ast::visit_expressions(q, |e| match e {
        Expr::Function(f) => match named_in(catalog, &crate::catalog::object_name(&f.name)) {
            Some(g) if reading(catalog, g, seen) => ControlFlow::Break(()),
            _ => ControlFlow::Continue(()),
        },
        _ => ControlFlow::Continue(()),
    })
    .is_break()
}

fn reading(catalog: &crate::catalog::Catalog, g: &Function, seen: &mut Vec<String>) -> bool {
    if seen.contains(&g.name) {
        return false;
    }
    seen.push(g.name.clone());
    // An aggregate's, where its transition or final function of the file's reads.
    if let Some(a) = &g.aggregate {
        return std::iter::once(&a.transfn).chain(&a.finalfn).any(|(name, args)| {
            (catalog.functions.iter())
                .find(|f| crate::oids::full(&f.name) == crate::oids::full(name) && f.args == *args)
                .is_some_and(|f| reading(catalog, f, seen))
        });
    }
    if !g.before.is_empty()
        || g.form != crate::catalog::BodyForm::Return && writing::kind_of(&g.statement).is_some()
    {
        return true;
    }
    let sublink = sqlparser::ast::visit_expressions(&g.body, |e| match e {
        Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } => ControlFlow::Break(()),
        _ => ControlFlow::Continue(()),
    });
    sublink.is_break()
        || calls_reading(catalog, &g.body, seen)
        || g.defaults.iter().any(|d| calls_reading(catalog, d, seen))
}

/// The function of a catalog's a call names, as `found` finds one of those held: by its schema
/// where the call names one, else along the search path, a built-in function's name finding the
/// built-in one.
fn named_in<'c>(
    catalog: &'c crate::catalog::Catalog,
    called: &str,
) -> Option<&'c Function> {
    let Some((schema, last)) = called.rsplit_once('.') else {
        return match built_in_name(called) {
            true => None,
            false => crate::catalog::function_found(&catalog.functions, called),
        };
    };
    catalog.functions.iter().find(|g| {
        let (gs, gl) = match g.name.rsplit_once('.') {
            Some((s, l)) => (s, l),
            None => ("public", g.name.as_str()),
        };
        gl == last && schema == gs
    })
}

/// The function of the file's an expression calls whose statement reads `table` from a VOLATILE
/// function: one VOLATILE itself, or called by one, whose body names the table. Such a statement,
/// in a CHECK or a DEFAULT, reads the rows its write made before the row it is called for.
pub(crate) fn reads_written(
    catalog: &crate::catalog::Catalog,
    e: &Expr,
    table: &str,
) -> Option<String> {
    if catalog.functions.is_empty() {
        return None;
    }
    let mut found = None;
    let _ = sqlparser::ast::visit_expressions(e, |x| {
        let Expr::Function(f) = x else {
            return ControlFlow::Continue(());
        };
        match named_in(catalog, &crate::catalog::object_name(&f.name)) {
            Some(g) if reads_table(catalog, g, table, false, &mut Vec::new()) => {
                found = Some(g.name.clone());
                ControlFlow::Break(())
            }
            _ => ControlFlow::Continue(()),
        }
    });
    found
}

/// Whether a call of the file's functions `e` makes may read any of `columns` of `table`: a body
/// it reaches, or a body that one calls, that names a relation other than the file's tables, or
/// names `table` and one of `columns`, a name no column of `table` has, or a `*`.
pub(crate) fn may_read_columns(
    catalog: &crate::catalog::Catalog,
    e: &Expr,
    table: &str,
    columns: &[String],
) -> bool {
    let mut seen = Vec::new();
    sqlparser::ast::visit_expressions(e, |x| match x {
        Expr::Function(f) => match named_in(catalog, &crate::catalog::object_name(&f.name)) {
            Some(g) if body_may_read(catalog, g, table, columns, &mut seen) => ControlFlow::Break(()),
            _ => ControlFlow::Continue(()),
        },
        _ => ControlFlow::Continue(()),
    })
    .is_break()
}

fn body_may_read(
    catalog: &crate::catalog::Catalog,
    g: &Function,
    table: &str,
    columns: &[String],
    seen: &mut Vec<String>,
) -> bool {
    if seen.contains(&g.name) {
        return false;
    }
    seen.push(g.name.clone());
    if !g.before.is_empty() {
        return true;
    }
    let full = crate::oids::full(table);
    let held =|n: &str| catalog.tables.iter().find(|t| crate::oids::full(&t.name) == n);
    let Some(t) = held(&full) else {
        return true;
    };
    let mut names = false;
    let other = sqlparser::ast::visit_relations(&g.body, |n| {
        let n = crate::oids::full(&crate::catalog::object_name(n));
        names |= n == full;
        match held(&n) {
            Some(_) => ControlFlow::Continue(()),
            None => ControlFlow::Break(()),
        }
    })
    .is_break();
    if other || (names && g.body.to_string().contains('*')) {
        return true;
    }
    let read = names
        && sqlparser::ast::visit_expressions(&g.body, |x| {
            let last = match x {
                Expr::Identifier(i) => Some(i),
                Expr::CompoundIdentifier(parts) => parts.last(),
                _ => None,
            };
            match last.map(crate::catalog::ident) {
                Some(n) if columns.contains(&n) || !t.columns.iter().any(|c| c.name == n) => {
                    ControlFlow::Break(())
                }
                _ => ControlFlow::Continue(()),
            }
        })
        .is_break();
    read || std::iter::once(&g.body).chain(&g.defaults).any(|x| {
        sqlparser::ast::visit_expressions(x, |e| match e {
            Expr::Function(f) => match named_in(catalog, &crate::catalog::object_name(&f.name)) {
                Some(h) if body_may_read(catalog, h, table, columns, seen) => ControlFlow::Break(()),
                _ => ControlFlow::Continue(()),
            },
            _ => ControlFlow::Continue(()),
        })
        .is_break()
    })
}

/// Whether a function's body, or a body of the file's functions it calls, names `table` under a
/// VOLATILE function: `volatile` where a call around it is one.
fn reads_table(
    catalog: &crate::catalog::Catalog,
    g: &Function,
    table: &str,
    volatile: bool,
    seen: &mut Vec<(String, bool)>,
) -> bool {
    let volatile = volatile || g.volatility == 'v';
    if seen.contains(&(g.name.clone(), volatile)) {
        return false;
    }
    seen.push((g.name.clone(), volatile));
    let full = crate::oids::full(table);
    let names = volatile
        && sqlparser::ast::visit_relations(&g.body, |n| {
            match crate::oids::full(&crate::catalog::object_name(n)) == full {
                true => ControlFlow::Break(()),
                false => ControlFlow::Continue(()),
            }
        })
        .is_break();
    names
        || std::iter::once(&g.body).chain(&g.defaults).any(|x| {
            sqlparser::ast::visit_expressions(x, |e| match e {
                Expr::Function(f) => match named_in(catalog, &crate::catalog::object_name(&f.name)) {
                    Some(h) if reads_table(catalog, h, table, volatile, seen) => ControlFlow::Break(()),
                    _ => ControlFlow::Continue(()),
                },
                _ => ControlFlow::Continue(()),
            })
            .is_break()
        })
}

/// A function's body refused at its call: in 18.6's words and code where it has them, with the
/// CONTEXT 18.6 gives a SQL function's body: read while inlining it where 18.6 inlines it (one
/// statement returning one value of a type of its own, neither SECURITY DEFINER nor holding a SET),
/// otherwise by the statement it stands at; refused under the function's name where 18.6 has no
/// words for it.
fn call_refused(g: &Own, called: &str, why: &str) -> Error {
    if why.contains("\nCONTEXT:  ") {
        return Error::new(why.to_string());
    }
    if Error::new(why.to_string()).sqlstate().is_none() {
        return Error::new(format!("{called}: {why}"));
    }
    let inlined = !g.definer && !g.retset && g.config.is_empty() && g.before.is_empty() && g.outputs.len() < 2;
    let stage = match inlined {
        true => "during inlining".to_string(),
        false => format!("statement {}", g.before.len() + 1),
    };
    let name = g.name.rsplit('.').next().unwrap_or(&g.name);
    Error::new(crate::ddl::placed(&format!("{why}\nCONTEXT:  SQL function \"{name}\" {stage}"), &g.source))
}

/// A call's value on a row; none where the call names no function of the file's.
pub(super) fn call(
    f: &sqlparser::ast::Function,
    row: &[Value],
    frame: &Frame,
    computed: &Computed,
) -> Result<Option<Value>> {
    if !holds_any() {
        return Ok(None);
    }
    let called = crate::catalog::object_name(&f.name);
    let Some(g) = found_typed(f, &called, &|x| frame.type_of(x), &|x| frame.domain_of(x))? else {
        return Ok(None);
    };
    // A body read alone held to the type it returns, as 18.6's inlining holds one made unread; a
    // STRICT one refused only once its arguments are known not NULL.
    let typed = g.types.get(&(&*g.body as *const Expr)).copied().filter(|_| g.question.is_none());
    let refused = g.refused.clone().or_else(|| typed.and_then(|t| returns_unmatched(g.returns, t)));
    if let Some(why) = refused.as_ref().filter(|_| !g.strict) {
        return Err(call_refused(&g, &called, why));
    }
    let _deeper = deeper()?;
    let Some(args) = written(f)? else {
        return Err(Error::new(format!("{f}: its arguments are not read")));
    };
    let typed: Vec<(Option<String>, Option<ColumnType>)> =
        args.iter().map(|(n, x)| (n.clone(), frame.type_of(x))).collect();
    let Some(slots) = matched(&g, &typed, super::image::marked_variadic(f)) else {
        return Err(no_form(&called, &typed));
    };
    // Each parameter's expression, read on the call's row where the call gives it, or its DEFAULT
    // read over no row.
    let casings = Casings::default();
    let frames: Vec<Frame> = g
        .defaults
        .iter()
        .map(|d| Frame {
            found: Default::default(),
            columns: Vec::new(),
            params: &[],
            release: frame.release,
            casings: &casings,
            types: &d.types,
            now: frame.now,
            subqueries: None,
            reads: frame.reads,
            below: None,
        })
        .collect();
    let expr_at = |at: usize| -> &Expr {
        match slots[at] {
            Given::Arg(i) | Given::Variadic(i) => args[i].1,
            Given::Default(k) => &g.defaults[k].expr,
        }
    };
    // An argument computed where the body reaches it reads the call's own columns' domains.
    let outer = super::typed::domains_now();
    let ev = |at: usize| {
        let _domains = super::typed::domains_held(outer.clone());
        match slots[at] {
            Given::Arg(i) => super::pipeline::eval(args[i].1, row, frame, computed),
            Given::Default(k) => super::pipeline::eval(&g.defaults[k].expr, &[], &frames[k], computed),
            Given::Variadic(i) => gathered(g.args[at], &args[i..], |x| {
                super::pipeline::eval(x, row, frame, computed)
            }),
        }
    };
    let fit = |at: usize, v: Value| {
        if let Given::Variadic(_) = slots[at] {
            return Ok(v);
        }
        let v = row_taken(v, g.args[at], expr_at(at))?;
        let v = super::handed::fitted(v, g.args[at], super::pipeline::quoted(expr_at(at)))?;
        of_domain(v, g.domains.get(at).and_then(|d| d.as_deref()))
    };
    if let Some(why) = &refused {
        let given = (0..slots.len()).map(|at| ev(at).and_then(|v| fit(at, v))).collect::<Result<Vec<_>>>()?;
        if given.iter().any(|v| matches!(v, Value::Null)) {
            return Ok(Some(Value::Null));
        }
        return Err(call_refused(&g, &called, why));
    }
    let props_at = |at: usize| match slots[at] {
        Given::Arg(i) => props(args[i].1, &|x| frame.type_of(x), frame.release),
        Given::Variadic(i) => args[i..]
            .iter()
            .map(|(_, x)| props(x, &|x| frame.type_of(x), frame.release))
            .fold(Props::default(), |a, b| Props {
                volatility: a.volatility.max(b.volatility),
                nonstrict: a.nonstrict || b.nonstrict,
                cost: a.cost + b.cost,
                sublink: a.sublink || b.sublink,
                folds: a.folds || b.folds,
            }),
        Given::Default(k) => {
            let d = &g.defaults[k];
            props(&d.expr, &|x| d.types.get(&(x as *const Expr)).copied(), frame.release)
        }
    };
    // A body that writes runs its statements, every argument computed first.
    let inlined = inlined(&g)
        && !writing::writes(&g)
        && (0..slots.len()).all(|at| {
            g.uses[at] <= 1 || {
                let p = props_at(at);
                !p.sublink && p.volatility < 2 && p.cost <= 10.0
            }
        });
    let given: RefCell<Vec<Option<Value>>> = RefCell::new(vec![None; slots.len()]);
    if !inlined {
        for at in 0..slots.len() {
            let v = fit(at, ev(at)?)?;
            given.borrow_mut()[at] = Some(v);
        }
        if g.strict && given.borrow().iter().any(|v| matches!(v, Some(Value::Null))) {
            return Ok(Some(Value::Null));
        }
    }
    super::settings::held_locally(&g.config)?;
    let _set = settings_held(&g, frame.release);
    if let Some(text) = &g.question {
        let values: Vec<Value> =
            given.into_inner().into_iter().map(|v| v.unwrap_or(Value::Null)).collect();
        let v = match writing::ran(&g, &values, true, frame)? {
            Some(rows) => match rows.into_iter().next() {
                None => Value::Null,
                Some(row) if !g.fields.is_empty() => row_value(&g, row)?,
                Some(row) => row.into_iter().next().unwrap_or(Value::Null),
            },
            None => {
                ran_before(&g, &values, frame)?;
                asked(&g, text, &values, frame)?
            }
        };
        // A body returning void answers NULL, as 18.6's SQL functions do.
        if g.returns == super::prng::VOID {
            return Ok(Some(Value::Null));
        }
        return returned(&g, v).map(Some);
    }
    let bound = |e: &Expr| -> Option<Result<Value>> {
        let Expr::Identifier(i) = e else {
            return None;
        };
        if i.quote_style != Some('"') {
            return None;
        }
        let at = i.value.strip_prefix('$')?.parse::<usize>().ok()?.checked_sub(1)?;
        if at >= slots.len() {
            return None;
        }
        if let Some(v) = given.borrow()[at].clone() {
            return Some(Ok(v));
        }
        let v = ev(at).and_then(|v| fit(at, v));
        if let Ok(v) = &v {
            given.borrow_mut()[at] = Some(v.clone());
        }
        Some(v)
    };
    let casings = Casings::default();
    let body_frame = Frame {
        found: Default::default(),
        columns: (1..=g.args.len()).map(|n| (None, format!("${n}"))).collect(),
        params: &[],
        release: frame.release,
        casings: &casings,
        types: &g.types,
        now: frame.now,
        subqueries: None,
        reads: frame.reads,
        below: None,
    };
    let none = vec![Value::Null; g.args.len()];
    let _domains = super::typed::domains_held(parameter_domains(g.args.len(), &g.domains));
    let v = super::pipeline::eval(&g.body, &none, &body_frame, &Computed::bound_by(&bound));
    let v = if inlined { v? } else { planned::in_statement(v, &g.name, &g.source, g.before.len() + 1)? };
    returned(&g, v).map(Some)
}

/// The settings a function's SET clauses hold through its call, put back as it ends: its TimeZone
/// and search path held as a statement's own are, and each as current_setting reads it.
type SetHeld = (Option<crate::zones::InZone>, Option<crate::path::Held>, super::settings::Lent);

fn settings_held(g: &Own, release: u8) -> Option<SetHeld> {
    if g.config.is_empty() {
        return None;
    }
    let of = |n: &str| {
        g.config.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.as_str())
    };
    Some((
        of("TimeZone").map(|z| crate::zones::in_zone(Some(z)).of_release(release)),
        of("search_path").map(|p| crate::path::held(Some(p))),
        super::settings::lent(&g.config),
    ))
}

/// A body that reads relations, called as 18.6 calls a SQL function it does not inline: its
/// statement planned with each argument's value as a constant, as a custom plan takes it, its
/// constants folded; then run through the snail the caller reads, which answers with its first row,
/// NULL where it makes none.
fn asked(g: &Own, text: &str, values: &[Value], frame: &Frame) -> Result<Value> {
    let Some(row) = asked_rows(g, text, values, frame, true)?.into_iter().next() else {
        return Ok(Value::Null);
    };
    if !g.fields.is_empty() {
        return row_value(g, row);
    }
    Ok(row.into_iter().next().unwrap_or(Value::Null))
}

/// The statements before a body's last, each asked in turn as `asked` asks it, as 18.6 runs a SQL
/// function's statements before its last; their rows let go.
fn ran_before(g: &Own, values: &[Value], frame: &Frame) -> Result<()> {
    for text in &g.before {
        asked_rows(g, text, values, frame, false)?;
    }
    Ok(())
}

/// `statement_rows`, refused with the CONTEXT of the statement of its body it was refused in.
fn asked_rows(g: &Own, text: &str, values: &[Value], frame: &Frame, one: bool) -> Result<Vec<Vec<Value>>> {
    let at = g.before.iter().position(|b| std::ptr::eq(b.as_str(), text)).unwrap_or(g.before.len());
    planned::in_statement(statement_rows(g, text, values, frame, one), &g.name, &g.source, at + 1)
}

/// A body's question asked as `asked` asks it, its rows: its first alone where `one`, as a scalar
/// call fetches it, else every row, as a set-returning call reads them.
fn statement_rows(
    g: &Own,
    text: &str,
    values: &[Value],
    frame: &Frame,
    one: bool,
) -> Result<Vec<Vec<Value>>> {
    use sqlparser::ast::Statement;
    let Some(reads) = frame.reads else {
        return Err(Error::new(format!(
            "{}: a body that reads relations is not called here",
            g.name
        )));
    };
    let reads = reads.bodies().unwrap_or(reads);
    // Where a question's shape is found over tables holding no rows, nothing is asked of them.
    if !reads.holds_rows() {
        return Ok(Vec::new());
    }
    let catalog = reads.catalog();
    let parsed = body_read(catalog, text)?;
    let [Statement::Query(q)] = parsed.as_slice() else {
        return Err(Error::new(format!(
            "{}: a body that writes is not called: the statement calling it reads one generation",
            g.name
        )));
    };
    let mut q = (**q).clone();
    let given = values
        .iter()
        .zip(&g.args)
        .map(|(v, &t)| constant(v, t))
        .collect::<Result<Vec<Expr>>>()?;
    let relations = relations_of(catalog);
    parameters_named(&mut q, &g.name, &g.names, &g.args, Some(&relations), &|n| given[n - 1].clone());
    if let Some(e) = question_refused(g, text, &q, &relations, catalog.release) {
        return Err(e);
    }
    // One row is fetched of it: where it says no more, it is told so.
    if one && q.limit_clause.is_none() && q.fetch.is_none() {
        q.limit_clause = Some(sqlparser::ast::LimitClause::LimitOffset {
            limit: Some(super::image::parse_expr("1")?),
            offset: None,
            limit_by: Vec::new(),
        });
    }
    let text = super::image::written(&q);
    let shut = super::folded::folded(catalog, &text, Some(reads))?
        && !crate::pgcatalog::names_catalog(&text);
    let q = super::pipeline::windows::written(&super::spelled::between_written(&q))?;
    let q = super::computed(catalog, &q)?.unwrap_or(q);
    // Where its one-time conditions shut out every row, it is read over tables holding none.
    let empty = super::relations::Empty(catalog);
    let reads: &dyn super::relations::Reads = match shut {
        true => &empty,
        false => reads,
    };
    match one {
        true => Ok(super::relations::first_row(reads, &q)?.into_iter().collect()),
        false => super::relations::every_row(reads, &q),
    }
}

/// A body's question as its statement is read: the tables it reads read through their row-level
/// security policies, as its caller's are, and each read without ONLY with every table under it.
fn body_read(
    catalog: &crate::catalog::Catalog,
    text: &str,
) -> Result<Vec<sqlparser::ast::Statement>> {
    let policed = super::policed::question(catalog, text)?;
    let text = policed.as_deref().unwrap_or(text);
    let through = crate::hierarchy::through(catalog, text)?;
    let text = through.as_deref().unwrap_or(text);
    let scanned = super::spelled::scanned(text, catalog.release)?;
    let spelled = super::spelled::spelled(&scanned)?;
    Ok(super::image::parse_sql(&spelled)?)
}

/// The rows a call of the file's set-returning function gives, each a value of its row type, as
/// 18.6 calls one it does not inline: each argument computed once, a STRICT one giving none for a
/// NULL argument, then every row of its question; none where the call names no such function.
pub(super) fn rows(
    f: &sqlparser::ast::Function,
    row: &[Value],
    frame: &Frame,
    computed: &Computed,
) -> Result<Option<Vec<Value>>> {
    rows_listed(f, row, frame, computed, None)
}

/// Whether `t` is a record of no columns of its own, as a function returning a set of records of
/// no OUT parameters returns.
pub(crate) fn record_of_none(t: ColumnType) -> bool {
    matches!(t, ColumnType::Composed(r) if matches!(r.def(),
        crate::composed::Composed::Record { name, fields } if name == "record" && fields.is_empty()))
}

/// `rows`, each row the record of the type `listed` where a call's column definition list makes
/// one: a function returning a set of records of no OUT parameters.
pub(super) fn rows_listed(
    f: &sqlparser::ast::Function,
    row: &[Value],
    frame: &Frame,
    computed: &Computed,
    listed: Option<ColumnType>,
) -> Result<Option<Vec<Value>>> {
    if !holds_any() {
        return Ok(None);
    }
    let called = crate::catalog::object_name(&f.name);
    let Some(g) = found_typed(f, &called, &|x| frame.type_of(x), &|x| frame.domain_of(x))? else {
        return Ok(None);
    };
    if !g.retset {
        return Ok(None);
    }
    if let Some(why) = &g.refused {
        return Err(call_refused(&g, &called, why));
    }
    let _deeper = deeper()?;
    let Some(args) = written(f)? else {
        return Err(Error::new(format!("{f}: its arguments are not read")));
    };
    let typed: Vec<(Option<String>, Option<ColumnType>)> =
        args.iter().map(|(n, x)| (n.clone(), frame.type_of(x))).collect();
    let Some(slots) = matched(&g, &typed, super::image::marked_variadic(f)) else {
        return Err(no_form(&called, &typed));
    };
    let casings = Casings::default();
    let mut values = Vec::with_capacity(slots.len());
    for (at, slot) in slots.iter().enumerate() {
        let (v, quoted) = match *slot {
            Given::Arg(i) => (
                super::pipeline::eval(args[i].1, row, frame, computed)?,
                super::pipeline::quoted(args[i].1),
            ),
            Given::Variadic(i) => (
                gathered(g.args[at], &args[i..], |x| {
                    super::pipeline::eval(x, row, frame, computed)
                })?,
                false,
            ),
            Given::Default(k) => {
                let d = &g.defaults[k];
                let over = Frame {
                    found: Default::default(),
                    columns: Vec::new(),
                    params: &[],
                    release: frame.release,
                    casings: &casings,
                    types: &d.types,
                    now: frame.now,
                    subqueries: None,
                    reads: frame.reads,
                    below: None,
                };
                (
                    super::pipeline::eval(&d.expr, &[], &over, computed)?,
                    super::pipeline::quoted(&d.expr),
                )
            }
        };
        let v = super::handed::fitted(v, g.args[at], quoted)?;
        values.push(of_domain(v, g.domains.get(at).and_then(|d| d.as_deref()))?);
    }
    if g.strict && values.iter().any(|v| matches!(v, Value::Null)) {
        return Ok(Some(Vec::new()));
    }
    let Some(text) = &g.question else {
        return Err(Error::new(format!("{called}: its body is not read as a set")));
    };
    let listed = listed.filter(|_| record_of_none(g.returns));
    // Outside a FROM, its body's record.
    let selected = listed.is_none().then(|| selected::selected(&g)).flatten();
    if listed.is_none() && selected.is_none() && record_of_none(g.returns) {
        return Err(Error::new(format!(
            "{called}: a set of records of no OUT parameters is read only in FROM, by a column \
             definition list"
        )));
    }
    if let Some(record) = listed {
        listed_checked(&g, text, record, &values, frame)?;
    }
    super::settings::held_locally(&g.config)?;
    let _set = settings_held(&g, frame.release);
    let rows = match writing::ran(&g, &values, false, frame)? {
        Some(rows) => rows,
        None => {
            ran_before(&g, &values, frame)?;
            asked_rows(&g, text, &values, frame, false)?
        }
    };
    // A set of void holds no row, whatever its body's last statement gives.
    if g.returns == super::prng::VOID {
        return Ok(Some(vec![]));
    }
    if let Some(record) = listed.or(selected) {
        return rows.into_iter().map(|r| Value::row(record, r)).collect::<Result<Vec<_>>>().map(Some);
    }
    rows.into_iter()
        .map(|r| match !g.fields.is_empty() {
            true => row_value(&g, r),
            false => returned(&g, r.into_iter().next().unwrap_or(Value::Null)),
        })
        .collect::<Result<Vec<_>>>()
        .map(Some)
}

/// A call's column definition list held to the columns its function's question gives, before the
/// question runs, as 18.6 holds it: their number, and each column's type assignable to the list's.
fn listed_checked(g: &Own, text: &str, record: ColumnType, values: &[Value], frame: &Frame) -> Result<()> {
    use std::cmp::Ordering;
    let ColumnType::Composed(r) = record else {
        return Ok(());
    };
    let crate::composed::Composed::Record { fields, .. } = r.def() else {
        return Ok(());
    };
    let Some(reads) = frame.reads else {
        return Ok(());
    };
    let catalog = reads.catalog();
    let parsed = body_read(catalog, text)?;
    let [sqlparser::ast::Statement::Query(q)] = parsed.as_slice() else {
        return Ok(());
    };
    let relations = relations_of(catalog);
    let types = match subquery_types(q, &relations, &g.args, frame.release) {
        Some(types) => types,
        // Of a question of `*`, its columns as it reads them over tables holding no rows.
        None => {
            let mut q = (**q).clone();
            let given = values
                .iter()
                .zip(&g.args)
                .map(|(v, &t)| constant(v, t))
                .collect::<Result<Vec<Expr>>>()?;
            parameters_named(&mut q, &g.name, &g.names, &g.args, Some(&relations), &|n| given[n - 1].clone());
            let empty = super::relations::Empty(catalog);
            match super::relations::every_row_typed(&empty, &q) {
                Ok((types, _)) => types,
                Err(_) => return Ok(()),
            }
        }
    };
    let why = match types.len().cmp(&fields.len()) {
        Ordering::Greater => Some("Final statement returns too many columns.".to_string()),
        Ordering::Less => Some("Final statement returns too few columns.".to_string()),
        Ordering::Equal => types.iter().zip(fields.iter()).enumerate().find_map(|(i, (t, f))| match t {
            Some(t) if *t != f.ty && !crate::catalog::assignable(*t, f.ty) => Some(format!(
                "Final statement returns {} instead of {} at column {}.",
                crate::regs::type_shown(*t),
                crate::regs::type_shown(f.ty),
                i + 1
            )),
            _ => None,
        }),
    };
    let Some(why) = why else {
        return Ok(());
    };
    let inlined = !g.strict && g.volatility != 'v' && !g.definer && g.config.is_empty() && g.before.is_empty();
    let stage = match inlined {
        true => "during inlining".to_string(),
        false => format!("statement {}", g.before.len() + 1),
    };
    let name = g.name.rsplit('.').next().unwrap_or(&g.name);
    Err(Error::new(format!(
        "return type mismatch in function declared to return record\nDETAIL:  {why}\nCONTEXT:  SQL \
         function \"{name}\" {stage}"
    )))
}

/// A relation laid before a call in a FROM, as the call's arguments read it: the name it goes by
/// there, the table it reads, if one, and the names its alias gives the table's columns.
pub(super) struct Before<'a> {
    pub(super) name: &'a str,
    pub(super) table: Option<&'a str>,
    pub(super) renames: &'a [String],
}

/// The question a call in a FROM of the file's set-returning function is read as where 18.6's
/// planner inlines it (`inline_set_returning_function`), and the names its columns go by: a
/// function of a single query, neither STRICT, VOLATILE, SECURITY DEFINER nor holding settings,
/// called with arguments of no volatile function and no subquery, the query giving its row's
/// columns, each set to its declared type, and each parameter taking its argument's expression.
/// None where the call stays a call: there, or where the call's arguments read what is not known
/// here, a column by no relation's name or by one its body names too.
pub(super) fn inlined_rows(
    catalog: &crate::catalog::Catalog,
    f: &sqlparser::ast::Function,
    alias: Option<&sqlparser::ast::TableAlias>,
    before: &[Before],
) -> Result<Option<(sqlparser::ast::Query, Vec<String>)>> {
    use sqlparser::ast::{Ident, SelectItem, SetExpr, Statement, TableFactor, VisitMut, VisitorMut};
    if !holds_any() {
        return Ok(None);
    }
    let Ok(Some(list)) = written(f) else {
        return Ok(None);
    };
    if alias.is_some_and(|a| a.columns.iter().any(|c| c.data_type.is_some())) {
        return Ok(None);
    }
    let release = catalog.release;
    let relations = relations_of(catalog);
    // The columns of the relations before it, each by the name its relation goes by.
    let mut columns: Vec<super::typed::TypedColumn> = Vec::new();
    let mut unknown = false;
    for b in before {
        let r = b.table.and_then(|n| {
            let key = match n.split_once('.') {
                Some(_) => n.to_string(),
                None => crate::path::full_found(n, |f| relations.contains_key(f))?,
            };
            relations.get(&key)
        });
        let Some(r) = r else {
            unknown = true;
            continue;
        };
        for (i, (c, t)) in r.columns.iter().zip(&r.types).enumerate() {
            let c = b.renames.get(i).unwrap_or(c);
            columns.push((Some(b.name.to_string()), c.clone(), *t));
        }
    }
    // Each argument's columns by the relations before it, a bare name by the one holding it.
    struct Qualified<'a> {
        columns: &'a [super::typed::TypedColumn],
        unknown: bool,
        missed: bool,
    }
    impl VisitorMut for Qualified<'_> {
        type Break = ();
        fn pre_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
            match e {
                Expr::Identifier(i) => {
                    let n = crate::catalog::ident(i);
                    let mut holders = self.columns.iter().filter(|c| c.1 == n);
                    match (holders.next(), holders.next()) {
                        (Some((Some(by), ..)), None) if !self.unknown => {
                            let by = Ident::with_quote('"', by);
                            *e = Expr::CompoundIdentifier(vec![by, i.clone()]);
                        }
                        _ => self.missed = true,
                    }
                }
                Expr::CompoundIdentifier(parts) => {
                    let by = parts.first().map(crate::catalog::ident);
                    if parts.len() != 2 || !self.columns.iter().any(|c| c.0 == by) {
                        self.missed = true;
                    }
                }
                _ => {}
            }
            ControlFlow::Continue(())
        }
    }
    let mut args: Vec<(Option<String>, Expr)> = Vec::with_capacity(list.len());
    let mut typed: Written = Vec::with_capacity(list.len());
    for (n, x) in &list {
        let mut x = (*x).clone();
        let mut q = Qualified {
            columns: &columns,
            unknown,
            missed: false,
        };
        let _ = x.visit(&mut q);
        if q.missed {
            return Ok(None);
        }
        let Ok(types) = super::pipeline::typed_on(&x, &columns, release) else {
            return Ok(None);
        };
        let type_of = |e: &Expr| types.get(&(e as *const Expr)).copied();
        let held = props(&x, &type_of, release);
        // A literal untyped, as a quoted one is; nothing else of no type known here.
        let literal = matches!(&x, Expr::Value(v)
            if !matches!(v.value, sqlparser::ast::Value::Placeholder(_)));
        if held.volatility == 2 || held.sublink || (type_of(&x).is_none() && !literal) {
            return Ok(None);
        }
        typed.push((n.clone(), type_of(&x), super::typed::domain_in(&x, &columns)));
        args.push((n.clone(), x));
    }
    let called = crate::catalog::object_name(&f.name);
    let g = match shared(&called) {
        false => found(&called),
        true => match found_for(&called, &typed, super::image::marked_variadic(f)) {
            Ok(g) => g,
            Err(_) => return Ok(None),
        },
    };
    let Some(g) = g else {
        return Ok(None);
    };
    let Some(text) = g.question.as_deref() else {
        return Ok(None);
    };
    if !g.retset
        || g.refused.is_some()
        || g.kind != 'f'
        || g.strict
        || g.volatility == 'v'
        || g.definer
        || !g.config.is_empty()
        || !g.before.is_empty()
        || g.returns == super::prng::VOID
        || g.returns_domain.is_some()
        || record_of_none(g.returns)
        || g.domains.iter().chain(&g.output_domains).any(Option::is_some)
    {
        return Ok(None);
    }
    let pairs: Vec<(Option<String>, Option<ColumnType>)> =
        typed.iter().map(|(n, t, _)| (n.clone(), *t)).collect();
    let Some(slots) = matched(&g, &pairs, super::image::marked_variadic(f)) else {
        return Ok(None);
    };
    // Its body read as a call reads it.
    let parsed = body_read(catalog, text)?;
    let [Statement::Query(q)] = parsed.as_slice() else {
        return Ok(None);
    };
    let mut q = (**q).clone();
    // An argument's relation that its body names too stays a call, as the body's would take it.
    let mut inside = std::collections::HashSet::new();
    struct Names<'a>(&'a mut std::collections::HashSet<String>);
    impl sqlparser::ast::Visitor for Names<'_> {
        type Break = ();
        fn pre_visit_table_factor(&mut self, t: &TableFactor) -> ControlFlow<()> {
            let (name, alias) = match t {
                TableFactor::Table { name, alias, .. }
                | TableFactor::Function { name, alias, .. } => (Some(name), alias),
                TableFactor::Derived { alias, .. }
                | TableFactor::NestedJoin { alias, .. }
                | TableFactor::UNNEST { alias, .. } => (None, alias),
                _ => (None, &None),
            };
            if let Some(n) = name.and_then(|n| n.0.last()).and_then(|p| p.as_ident()) {
                self.0.insert(crate::catalog::ident(n));
            }
            if let Some(a) = alias {
                self.0.insert(crate::catalog::ident(&a.name));
            }
            ControlFlow::Continue(())
        }
        fn pre_visit_query(&mut self, q: &sqlparser::ast::Query) -> ControlFlow<()> {
            for c in q.with.iter().flat_map(|w| &w.cte_tables) {
                self.0.insert(crate::catalog::ident(&c.alias.name));
            }
            ControlFlow::Continue(())
        }
    }
    let _ = sqlparser::ast::Visit::visit(&q, &mut Names(&mut inside));
    let by = |e: &Expr| match e {
        Expr::CompoundIdentifier(p) => p.first().map(crate::catalog::ident),
        _ => None,
    };
    let mut met = false;
    for (_, x) in &args {
        let _ = sqlparser::ast::visit_expressions(x, |e| {
            met |= by(e).is_some_and(|n| inside.contains(&n));
            ControlFlow::<()>::Continue(())
        });
    }
    if met {
        return Ok(None);
    }
    // A star over its one table, its columns by name.
    if let SetExpr::Select(s) = q.body.as_mut() {
        let lone = matches!(s.projection.as_slice(), [SelectItem::Wildcard(_)]);
        if let ([t], true) = (s.from.as_slice(), lone) {
            let one = t.joins.is_empty();
            if let (TableFactor::Table { name, alias, args: None, .. }, true) = (&t.relation, one) {
                let parts: Vec<String> =
                    name.0.iter().filter_map(|p| p.as_ident().map(crate::catalog::ident)).collect();
                let key = match parts.as_slice() {
                    [n] => crate::path::full_found(n, |f| relations.contains_key(f)),
                    [s, n] => Some(format!("{s}.{n}")),
                    _ => None,
                };
                let by = alias
                    .as_ref()
                    .filter(|a| a.columns.is_empty())
                    .map(|a| crate::catalog::ident(&a.name))
                    .or_else(|| alias.is_none().then(|| parts.last().cloned()).flatten());
                if let (Some(r), Some(by)) = (key.and_then(|k| relations.get(&k)), by) {
                    s.projection = r
                        .columns
                        .iter()
                        .map(|c| {
                            SelectItem::UnnamedExpr(Expr::CompoundIdentifier(vec![
                                Ident::with_quote('"', &by),
                                Ident::with_quote('"', c),
                            ]))
                        })
                        .collect();
                }
            }
        }
    }
    // Its columns' types, and the types it declares its row's columns of.
    let mut named = q.clone();
    parameters_named(&mut named, &g.name, &g.names, &g.args, Some(&relations), &|n| {
        Expr::Identifier(Ident::with_quote('"', format!("${n}")))
    });
    // Held to what it returns over the relations the call's path finds now, refused where they
    // give it a column not assignable to it, as 18.6's inlining holds it.
    if let Some(why) = question_unmatched(&g, &named, &relations, release) {
        return planned::in_inlining(Err(Error::coded("42P13", why)), &g.name, &g.source);
    }
    let declared: Vec<(Option<String>, ColumnType)> = match g.fields.is_empty() {
        true => vec![(None, g.returns)],
        false => g.fields.clone(),
    };
    // A body whose columns its typing tells is cast column by column; any other is read inside the
    // casts to the declared types, as 18.6's check_sql_fn_retval puts a projection over it.
    let types = subquery_types(&named, &relations, &g.args, release)
        .filter(|t| t.len() == declared.len() && t.iter().all(Option::is_some));
    let wrapped = match (q.body.as_mut(), types) {
        (SetExpr::Select(s), Some(types)) => {
            for (item, (t, (_, to))) in s.projection.iter_mut().zip(types.iter().zip(&declared)) {
                let (SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. }) = item
                else {
                    return Ok(None);
                };
                if t.map(super::typed::unmodified) != Some(super::typed::unmodified(*to)) {
                    *e = super::image::parse_expr(&format!("CAST(({}) AS {})", super::image::written(&*e), to.pg_name()))?;
                }
            }
            false
        }
        _ => true,
    };
    // Each parameter its argument's expression, set to the parameter's type, or its DEFAULT.
    let taken = slots
        .iter()
        .enumerate()
        .map(|(at, slot)| {
            let to = g.args[at];
            let (x, ty) = match *slot {
                Given::Arg(i) => (&args[i].1, typed[i].1),
                Given::Default(k) => (&*g.defaults[k].expr, None),
                Given::Variadic(i) => {
                    let each: Vec<&Expr> = args[i..].iter().map(|(_, x)| x).collect();
                    return super::image::parse_expr(&gathered_text(to, &each));
                }
            };
            match (ty.map(super::typed::unmodified) == Some(super::typed::unmodified(to)), x) {
                (true, Expr::Identifier(_) | Expr::CompoundIdentifier(_) | Expr::Value(_)) => {
                    Ok(x.clone())
                }
                (true, _) => Ok(Expr::Nested(Box::new(x.clone()))),
                (false, _) => {
                    super::image::parse_expr(&format!("CAST(({}) AS {})", super::image::written(x), to.pg_name()))
                }
            }
        })
        .collect::<std::result::Result<Vec<Expr>, _>>()?;
    parameters_named(&mut q, &g.name, &g.names, &g.args, Some(&relations), &|n| taken[n - 1].clone());
    let q = super::pipeline::windows::written(&super::spelled::between_written(&q))?;
    let q = super::computed(catalog, &q)?.unwrap_or(q);
    let q = match wrapped {
        false => q,
        true => {
            let cast: Vec<String> = declared
                .iter()
                .enumerate()
                .map(|(i, (_, t))| format!("CAST(\"*inlined*\".\"c{}\" AS {})", i + 1, t.pg_name()))
                .collect();
            let columns: Vec<String> = (1..=declared.len()).map(|i| format!("\"c{i}\"")).collect();
            let text = format!(
                "SELECT {} FROM ({q}) AS \"*inlined*\" ({})",
                cast.join(", "),
                columns.join(", ")
            );
            let parsed = super::image::parse_sql(&text)?;
            let [Statement::Query(w)] = parsed.as_slice() else {
                return Ok(None);
            };
            (**w).clone()
        }
    };
    // Its columns by the alias's names, then the function's: its own name, or the alias's, for one
    // column of no field.
    let bare = called.rsplit('.').next().unwrap_or(&called).to_string();
    let listed: Vec<String> = alias
        .map(|a| a.columns.iter().map(|c| crate::catalog::ident(&c.name)).collect())
        .unwrap_or_default();
    if listed.len() > declared.len() {
        return Ok(None);
    }
    let mut names = Vec::with_capacity(declared.len());
    for (i, (n, _)) in declared.iter().enumerate() {
        let n = match (listed.get(i), n, g.outputs.as_slice()) {
            (Some(l), ..) => l.clone(),
            (None, Some(n), _) if !g.fields.is_empty() => n.clone(),
            (None, _, [(Some(out), _)]) if g.fields.is_empty() => out.clone(),
            (None, ..) if g.fields.is_empty() => {
                alias.map_or(bare.clone(), |a| crate::catalog::ident(&a.name))
            }
            _ => return Ok(None),
        };
        names.push(n);
    }
    // One column of no field is the call's whole row: its item marked so.
    let mut q = q;
    if g.fields.is_empty() {
        let SetExpr::Select(s) = q.body.as_mut() else {
            return Ok(None);
        };
        let [item] = s.projection.as_mut_slice() else {
            return Ok(None);
        };
        let expr = match std::mem::replace(item, SelectItem::Wildcard(Default::default())) {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => e,
            _ => return Ok(None),
        };
        *item = SelectItem::ExprWithAlias {
            expr,
            alias: Ident::with_quote('"', super::pipeline::SCALAR.to_string()),
        };
    }
    Ok(Some((q, names)))
}

/// Whether a name is that of a set-returning function of the file's, under any schema.
pub(super) fn is_set_returning(name: &str) -> bool {
    OWN.with(|o| {
        o.borrow()
            .iter()
            .any(|g| g.retset && g.name.rsplit('.').next() == Some(name))
    })
}

/// The record a function's OUT parameters make, of type `ty`, from its question's first row: each
/// column assigned to its parameter's type.
fn outputs_value(ty: ColumnType, row: Vec<Value>) -> Result<Value> {
    let ColumnType::Composed(r) = ty else {
        return Err(Error::new(format!("{} is no record", ty.pg_name())));
    };
    let crate::composed::Composed::Record { fields, .. } = r.def() else {
        return Err(Error::new(format!("{} is no record", ty.pg_name())));
    };
    let items = row
        .into_iter()
        .zip(fields.iter())
        .map(|(v, f)| super::pipeline::part_of(f.ty, v, false))
        .collect::<Result<Vec<_>>>()?;
    Ok(super::pipeline::composed(ty, crate::composed::Item::Record(items)))
}

/// An argument's value written as a constant of its parameter's type.
pub(super) fn constant(v: &Value, t: ColumnType) -> Result<Expr> {
    let written = match v.text() {
        Some(s) => format!("'{}'", s.replace('\'', "''")),
        None => "NULL".into(),
    };
    Ok(super::image::parse_expr(&format!(
        "CAST({written} AS {})",
        t.pg_name()
    ))?)
}

/// The calls of the file's functions inside one another taken before the next is refused, as 18.6
/// takes `c4.down(8422)` and refuses `c4.down(8423)` under its default `max_stack_depth` (2048kB).
const CALLS: usize = 8423;

/// The stack the calls may take from the outermost, on a thread whose host gave none. A build with
/// debug assertions takes several times a release build's frames a call, so it is given that
/// build's, as a statement's levels are (`image`).
const STACK: usize = if cfg!(debug_assertions) { 10 << 20 } else { 1 << 20 };

/// What a thread whose host gave none keeps below the deepest call, whatever its size.
const KEPT: usize = 512 << 10;

/// What a thread's stack keeps past the calls' own: the deepest call's reading, and what its host
/// stands on below the stack it gave.
const MARGIN: usize = 1 << 20;

/// PostgreSQL's refusal of a call past its stack.
const TOO_DEEP: &str = "stack depth limit exceeded\nHINT:  Increase the configuration parameter \
     \"max_stack_depth\" (currently 2048kB), after ensuring the platform's stack depth limit is \
     adequate.";

thread_local! {
    /// Where the outermost call under way on this thread stands on the stack, and how many calls
    /// are under way.
    static BASE: std::cell::Cell<Option<(usize, usize)>> = const { std::cell::Cell::new(None) };
    /// Where this thread's stack begins and how large its host gave it, where it said.
    static GIVEN: std::cell::Cell<Option<(usize, usize)>> = const { std::cell::Cell::new(None) };
}

/// Says that the thread this is called on was given a stack of `bytes`, from about where it is
/// called: calls of a snail's functions inside one another then take up to it, less a mebibyte,
/// before the next is refused. A thread told nothing gives them a mebibyte from the outermost, ten
/// in a build with debug assertions, and keeps half a mebibyte below the deepest. Either way they
/// are refused past PostgreSQL's own count, as it refuses them under its default `max_stack_depth`.
pub fn stack_given(bytes: usize) {
    let here = 0u8;
    let at = std::ptr::addr_of!(here) as usize;
    GIVEN.with(|g| g.set(Some((at, bytes))));
}

/// A call under way: the outermost lets its place on the stack go where it is dropped.
struct Deeper;

impl Drop for Deeper {
    fn drop(&mut self) {
        BASE.with(|b| {
            b.set(match b.get() {
                Some((base, n)) if n > 1 => Some((base, n - 1)),
                _ => None,
            })
        });
    }
}

fn deeper() -> Result<Deeper> {
    let here = 0u8;
    let at = std::ptr::addr_of!(here) as usize;
    let (base, n) = BASE
        .with(|b| b.get())
        .map_or((at, 1), |(base, n)| (base, n + 1));
    let within = match GIVEN.with(|g| g.get()) {
        Some((top, bytes)) => top.abs_diff(at) <= bytes.saturating_sub(MARGIN),
        None => {
            base.abs_diff(at) <= STACK && crate::sys::stack::left().is_none_or(|l| l > KEPT)
        }
    };
    if n > CALLS || !within {
        return Err(Error::new(TOO_DEEP));
    }
    BASE.with(|b| b.set(Some((base, n))));
    Ok(Deeper)
}

/// Whether 18.6 inlines a call of the file's function the catalog keys by `key` and `args` before
/// its arguments are looked at, and how often its body names each parameter; none where the file
/// holds no such function or its body is not read.
pub(crate) fn inlining(key: &str, args: &[ColumnType]) -> Option<(bool, Vec<usize>)> {
    let g = by_key(key, Some(args))?;
    if g.refused.is_some() {
        return None;
    }
    Some((inlined(&g), g.uses.clone()))
}

/// Whether 18.6 inlines a function, before its arguments are looked at: a body of one expression
/// holding no subquery and nothing that folds rows, no more volatile than the function says, and
/// for a STRICT one strict throughout and naming every parameter.
fn inlined(g: &Own) -> bool {
    let p = g.held;
    g.before.is_empty()
        && g.config.is_empty()
        && !g.definer
        && !p.sublink
        && !p.folds
        && match g.volatility {
            'i' => p.volatility == 0,
            's' => p.volatility <= 1,
            _ => true,
        }
        && (!g.strict || (!p.nonstrict && g.uses.iter().all(|&u| u > 0)))
}

/// A row of the carried pg_proc: what the planner reads of a function.
#[derive(Clone, Debug)]
struct Proc {
    args: Vec<u32>,
    strict: bool,
    volatility: u8,
    cost: f64,
    kind: char,
    retset: bool,
    /// How many of its arguments have DEFAULTs, and whether its last is VARIADIC.
    defaults: usize,
    variadic: bool,
}

/// The carried pg_proc, pg_operator, pg_cast and pg_type of a release, as the walk reads them.
struct Carried {
    by_name: HashMap<String, Vec<Proc>>,
    by_oid: HashMap<u32, Proc>,
    /// Each operator by its name: its left and right types' OIDs and its function's.
    operators: HashMap<String, Vec<(u32, u32, u32)>>,
    /// The operators a hash table can answer, by their names and their left and right types.
    hashable: std::collections::HashSet<(String, u32, u32)>,
    /// Each cast by its source and target: its function and method.
    casts: HashMap<(u32, u32), (u32, char)>,
    /// Each type's input and output functions.
    io: HashMap<u32, (u32, u32)>,
}

fn carried(release: u8) -> Arc<Carried> {
    static ALL: OnceLock<Mutex<HashMap<u8, Arc<Carried>>>> = OnceLock::new();
    let all = ALL.get_or_init(|| Mutex::new(HashMap::new()));
    let mut all = all.lock().unwrap_or_else(|e| e.into_inner());
    all.entry(release)
        .or_insert_with(|| {
            let field = |r: &HashMap<&'static str, Option<String>>, c: &str| r.get(c).cloned().flatten().unwrap_or_default();
            let number = |s: String| s.parse::<u32>().unwrap_or(0);
            let mut by_name: HashMap<String, Vec<Proc>> = HashMap::new();
            let mut by_oid = HashMap::new();
            for r in crate::pgcatalog::built_in("pg_proc", release) {
                let p = Proc {
                    args: field(&r, "proargtypes")
                        .split_whitespace()
                        .map(|a| a.parse().unwrap_or(0))
                        .collect(),
                    strict: field(&r, "proisstrict") == "t",
                    volatility: match field(&r, "provolatile").as_str() {
                        "i" => 0,
                        "s" => 1,
                        _ => 2,
                    },
                    cost: field(&r, "procost").parse().unwrap_or(1.0),
                    kind: field(&r, "prokind").chars().next().unwrap_or('f'),
                    retset: field(&r, "proretset") == "t",
                    defaults: number(field(&r, "pronargdefaults")) as usize,
                    variadic: !matches!(field(&r, "provariadic").as_str(), "" | "0" | "-"),
                };
                by_oid.insert(number(field(&r, "oid")), p.clone());
                by_name.entry(field(&r, "proname")).or_default().push(p);
            }
            let mut operators: HashMap<String, Vec<(u32, u32, u32)>> = HashMap::new();
            let mut hashable = std::collections::HashSet::new();
            for r in crate::pgcatalog::built_in("pg_operator", release) {
                if field(&r, "oprcanhash") == "t" {
                    hashable.insert((field(&r, "oprname"), number(field(&r, "oprleft")), number(field(&r, "oprright"))));
                }
                operators.entry(field(&r, "oprname")).or_default().push((
                    number(field(&r, "oprleft")),
                    number(field(&r, "oprright")),
                    number(field(&r, "oprcode")),
                ));
            }
            let mut casts = HashMap::new();
            for r in crate::pgcatalog::built_in("pg_cast", release) {
                casts.insert(
                    (number(field(&r, "castsource")), number(field(&r, "casttarget"))),
                    (
                        number(field(&r, "castfunc")),
                        field(&r, "castmethod").chars().next().unwrap_or('f'),
                    ),
                );
            }
            let mut io = HashMap::new();
            for r in crate::pgcatalog::built_in("pg_type", release) {
                io.insert(
                    number(field(&r, "oid")),
                    (number(field(&r, "typinput")), number(field(&r, "typoutput"))),
                );
            }
            Arc::new(Carried {
                by_name,
                by_oid,
                operators,
                hashable,
                casts,
                io,
            })
        })
        .clone()
}

/// The catalog the statement under way chooses a shared name's function against, read by `f`;
/// none where it holds no shared name.
pub(crate) fn chosen_against<T>(f: impl FnOnce(&crate::catalog::Catalog) -> T) -> Option<T> {
    let choosing = CHOOSING.with(|c| c.borrow().clone())?;
    Some(f(&choosing.catalog))
}

/// Whether a call may be volatile: of a name the held functions share, the function its
/// arguments' types choose, each typed over `columns`, as `may_be_volatile` where they are not
/// typed so; of any other name, as `may_be_volatile`.
pub(crate) fn call_may_be_volatile(
    f: &sqlparser::ast::Function,
    release: u8,
    columns: &[(Option<String>, String, Option<ColumnType>)],
) -> bool {
    let name = crate::catalog::object_name(&f.name);
    let chosen = || -> Option<bool> {
        let mut typed: Written = Vec::new();
        for (n, x) in written(f).ok()?? {
            let t = match super::pipeline::quoted(x) {
                true => None,
                false => {
                    let types = super::pipeline::typed_on(x, columns, release).ok()?;
                    Some(*types.get(&(x as *const Expr))?)
                }
            };
            typed.push((n, t, super::typed::domain_in(x, columns)));
        }
        match found_for(&name, &typed, super::image::marked_variadic(f)).ok()? {
            Some(g) => Some(g.volatility == 'v'),
            None => Some(released_volatile(&name, release)),
        }
    };
    match shared(&name) {
        true => chosen().unwrap_or_else(|| may_be_volatile(&name, release)),
        false => may_be_volatile(&name, release),
    }
}

/// Whether one of the release's catalog's functions of a name is volatile.
fn released_volatile(name: &str, release: u8) -> bool {
    let last = name.rsplit('.').next().unwrap_or(name);
    carried(release)
        .by_name
        .get(last)
        .is_some_and(|all| all.iter().any(|p| p.volatility == 2))
}

/// Whether a call of a name may be volatile: the file's function it finds is, or, where it finds
/// none, one of the release's catalog of the name is; for a name the held functions share, any
/// function of the name, the file's or the release's.
pub(crate) fn may_be_volatile(name: &str, release: u8) -> bool {
    let last = name.rsplit('.').next().unwrap_or(name);
    let released = || {
        carried(release)
            .by_name
            .get(last)
            .is_some_and(|all| all.iter().any(|p| p.volatility == 2))
    };
    if shared(name) {
        let of_name = |g: &Rc<Own>| crate::path::parts(&g.name).1 == last;
        return OWN.with(|o| o.borrow().iter().any(|g| of_name(g) && g.volatility == 'v')) || released();
    }
    match found(name) {
        Some(g) => g.volatility == 'v',
        None => released(),
    }
}

/// Whether every function of a name the release's catalog holds returns a set.
pub(crate) fn returns_set(name: &str, release: u8) -> bool {
    carried(release)
        .by_name
        .get(name)
        .is_some_and(|all| !all.is_empty() && all.iter().all(|p| p.retset))
}

/// A type's OID under a release, where it is a built-in one.
fn oid_of(t: Option<ColumnType>, release: u8) -> Option<u32> {
    crate::regs::type_oid(&t?.pg_name(), release).ok()
}

/// What a function holds: of the one whose arguments' types are the call's, where the types are
/// known and one is; otherwise of every one of the name and the number of arguments, taken at
/// their worst.
fn of_procs(c: &Carried, name: &str, args: &[Option<u32>]) -> Option<Props> {
    let all: Vec<&Proc> = c
        .by_name
        .get(name)?
        .iter()
        .filter(|p| p.args.len() == args.len())
        .collect();
    let exact: Vec<&Proc> = all
        .iter()
        .copied()
        .filter(|p| p.args.iter().zip(args).all(|(a, b)| b.is_none_or(|b| b == *a)))
        .collect();
    let chosen = if exact.is_empty() { all } else { exact };
    if chosen.is_empty() {
        return None;
    }
    let mut out = Props::default();
    for p in chosen {
        out.volatility = out.volatility.max(p.volatility);
        out.nonstrict |= !p.strict;
        out.cost = out.cost.max(p.cost);
        out.folds |= p.kind == 'a' || p.kind == 'w' || p.retset;
    }
    Some(out)
}

fn of_proc(p: &Proc) -> Props {
    Props {
        volatility: p.volatility,
        nonstrict: !p.strict,
        cost: p.cost,
        sublink: false,
        folds: p.kind == 'a' || p.kind == 'w' || p.retset,
    }
}

/// An operator's function, by its name and its operands' types.
fn of_operator(c: &Carried, name: &str, left: Option<u32>, right: Option<u32>, prefix: bool) -> Props {
    let Some(all) = c.operators.get(name) else {
        return Props {
            cost: 1.0,
            ..Props::default()
        };
    };
    let fits = |(l, r, _): &&(u32, u32, u32)| {
        (if prefix { *l == 0 } else { left.is_none_or(|x| x == *l) }) && right.is_none_or(|x| x == *r)
    };
    let exact: Vec<&(u32, u32, u32)> = all.iter().filter(fits).collect();
    let shaped: Vec<&(u32, u32, u32)> = all.iter().filter(|(l, _, _)| (*l == 0) == prefix).collect();
    // Where no operator takes both sides as they are, its volatility is that of those taking one of
    // them, as 18.6 casts the other side to it (`float8 + 1`).
    let one_side: Vec<u32> = shaped
        .iter()
        .filter(|(l, r, _)| left.is_some_and(|x| x == *l) || right.is_some_and(|x| x == *r))
        .map(|(_, _, code)| *code)
        .collect();
    let narrowed = exact.is_empty() && !one_side.is_empty();
    let chosen = if exact.is_empty() { shaped } else { exact };
    let mut out = Props {
        cost: 1.0,
        ..Props::default()
    };
    for (_, _, code) in chosen {
        if let Some(p) = c.by_oid.get(code) {
            if !narrowed || one_side.contains(code) {
                out.volatility = out.volatility.max(p.volatility);
            }
            out.nonstrict |= !p.strict;
            out.cost = out.cost.max(p.cost);
        }
    }
    out
}

/// A cast's function: its own, or the types' output and input where it goes through text.
fn of_cast(c: &Carried, from: Option<u32>, to: Option<u32>) -> Props {
    let (Some(from), Some(to)) = (from, to) else {
        return Props::default();
    };
    if from == to {
        return Props::default();
    }
    let io = |c: &Carried| {
        let mut out = Props::default();
        for f in [c.io.get(&from).map(|x| x.1), c.io.get(&to).map(|x| x.0)].into_iter().flatten() {
            if let Some(p) = c.by_oid.get(&f) {
                out.volatility = out.volatility.max(p.volatility);
                out.cost += p.cost;
            }
        }
        out
    };
    match c.casts.get(&(from, to)) {
        Some((func, 'f')) => c.by_oid.get(func).map(of_proc).unwrap_or_default(),
        Some((_, 'i')) => io(c),
        Some(_) => Props::default(),
        None => io(c),
    }
}

/// What an expression holds, as 18.6's planner reads it: its walkers of what is mutable, what is
/// not strict and what an argument costs.
fn props(e: &Expr, type_of: &dyn Fn(&Expr) -> Option<ColumnType>, release: u8) -> Props {
    let c = carried(release);
    let mut out = Props::default();
    walk(e, type_of, release, &c, &mut out);
    out
}

/// What a condition costs a row, as 18.6's planner prices a scan's conditions to read the cheaper
/// first: each function's and operator's cost, an inlined function's body as it is inlined, an
/// aggregate at nothing; a scalar subquery or an EXISTS read once (`once`) as a value read, at
/// nothing, and an IN or an `= ANY` read once whose `=` a hash answers and whose rows fit the hash
/// memory (`fits`) at that `=`; one holding any other subquery past every other. One that reads no
/// column, folds no rows and calls nothing volatile outside the subqueries read once is read before
/// every other, as 18.6 reads it once before any row.
/// A subquery its own conditions shut (`shut`) is read at nothing, as 18.6 prices its Result.
pub(super) fn cost(
    e: &Expr,
    type_of: &dyn Fn(&Expr) -> Option<ColumnType>,
    release: u8,
    once: &dyn Fn(&Expr) -> bool,
    fits: &dyn Fn(&Expr) -> bool,
    shut: &dyn Fn(&Expr) -> bool,
) -> f64 {
    let p = props(e, type_of, release);
    let mut read = Vec::new();
    super::pipeline::columns_read(e, &mut read);
    let mut found = Vec::new();
    super::pipeline::subqueries_in(e, &mut found);
    let valued = |s: &Expr| match s {
        _ if shut(s) => true,
        Expr::Subquery(_) | Expr::Exists { .. } | Expr::Function(_) => once(s),
        Expr::InSubquery { .. } | Expr::AnyOp { .. } => {
            once(s) && hashed(s, type_of, release) && fits(s)
        }
        _ => false,
    };
    let rowless = read.is_empty() && p.volatility < 2 && !super::pipeline::folds_or_makes_sets(e);
    match (found.iter().all(|s| valued(s)), rowless) {
        (true, true) => f64::NEG_INFINITY,
        (true, false) => p.cost,
        (false, _) => f64::INFINITY,
    }
}

/// Whether an expression's functions and operators cost more than ten operators a row, which 18.6's
/// planner sends past a sort beside a volatile item or under a LIMIT (`make_sort_input_target`).
pub(super) fn expensive(
    e: &Expr,
    type_of: &dyn Fn(&Expr) -> Option<ColumnType>,
    release: u8,
) -> bool {
    props(e, type_of, release).cost > 10.0
}

/// Whether an expression calls what is volatile once the file's functions are inlined as 18.6's
/// planner inlines them: such an item that is no sort key is made past the sort, every expensive
/// item beside it (`make_sort_input_target`).
pub(super) fn volatile(
    e: &Expr,
    type_of: &dyn Fn(&Expr) -> Option<ColumnType>,
    release: u8,
) -> bool {
    props(e, type_of, release).volatility == 2
}

/// Whether the release defines a function of that name, and every one of that name is a plain one
/// returning one value: none an aggregate, a window function or one returning a set.
pub(super) fn plain_by_name(name: &str, release: u8) -> bool {
    carried(release)
        .by_name
        .get(name)
        .is_some_and(|forms| forms.iter().all(|p| p.kind == 'f' && !p.retset))
}

/// Whether a call is written with an aggregate's or a window's clauses (a star, DISTINCT, WITHIN
/// GROUP, ORDER BY, FILTER, OVER) and names no function but plain ones or procedures of the
/// release, or a type: no aggregate, no window function, none handed in.
pub(super) fn plain_called(f: &sqlparser::ast::Function, name: &str, release: u8) -> bool {
    use sqlparser::ast::{DuplicateTreatment, FunctionArguments};
    let listed = matches!(&f.args, FunctionArguments::List(l)
        if l.duplicate_treatment == Some(DuplicateTreatment::Distinct) || !l.clauses.is_empty());
    let clauses = star_called(f)
        || listed
        || !f.within_group.is_empty()
        || f.filter.is_some()
        || f.over.is_some();
    if !clauses || super::handed::is_handed(f) {
        return false;
    }
    match carried(release).by_name.get(name) {
        Some(forms) => forms.iter().all(|p| p.kind == 'f' || p.kind == 'p'),
        None => super::pipeline::cast_named(f).is_some(),
    }
}

/// Whether a call is `f(*)`.
fn star_called(f: &sqlparser::ast::Function) -> bool {
    use sqlparser::ast::{FunctionArg, FunctionArgExpr, FunctionArguments};
    matches!(&f.args, FunctionArguments::List(l)
        if matches!(l.args.as_slice(), [FunctionArg::Unnamed(FunctionArgExpr::Wildcard)]))
}

/// A plain function's call written with an aggregate's or a window's clauses, refused as 18.6's
/// parser refuses it once it has found the function: the first clause in its order.
pub(super) fn plain_refused(f: &sqlparser::ast::Function, called: &str) -> Error {
    use sqlparser::ast::{DuplicateTreatment, FunctionArguments};
    let list = match &f.args {
        FunctionArguments::List(l) => Some(l),
        _ => None,
    };
    let words = if star_called(f) {
        format!("{called}(*) specified, but {called} is not an aggregate function")
    } else if list.is_some_and(|l| l.duplicate_treatment == Some(DuplicateTreatment::Distinct)) {
        format!("DISTINCT specified, but {called} is not an aggregate function")
    } else if !f.within_group.is_empty() {
        format!("WITHIN GROUP specified, but {called} is not an aggregate function")
    } else if list.is_some_and(|l| !l.clauses.is_empty()) {
        format!("ORDER BY specified, but {called} is not an aggregate function")
    } else if f.filter.is_some() {
        format!("FILTER specified, but {called} is not an aggregate function")
    } else {
        format!("OVER specified, but {called} is not a window function nor an aggregate function")
    };
    Error::coded("42809", words)
}

/// Whether the release defines a function of that name, and every one of that name is a window
/// function.
pub(super) fn window_only(name: &str, release: u8) -> bool {
    carried(release)
        .by_name
        .get(name)
        .is_some_and(|forms| forms.iter().all(|p| p.kind == 'w'))
}

/// Whether some form of the release's function of that name takes `n` arguments by place, its
/// DEFAULTs and a VARIADIC last among them; none where the release defines none of the name.
pub(super) fn takes_arguments(name: &str, n: usize, release: u8) -> Option<bool> {
    let c = carried(release);
    let forms = c.by_name.get(name)?;
    Some(forms.iter().any(|p| {
        let least = p.args.len().saturating_sub(p.defaults);
        n >= least && (p.variadic || n <= p.args.len())
    }))
}

/// What a target list's item costs a row once its constant parts are folded, as 18.6's planner
/// prices it (cost_qual_eval): each call left, from the outermost, its pg_proc cost times
/// cpu_operator_cost; none where it holds a subquery, an aggregate, a window function or one
/// returning a set, or a part not read here.
pub(super) fn left_cost(
    e: &Expr,
    type_of: &dyn Fn(&Expr) -> Option<ColumnType>,
    release: u8,
) -> Option<f64> {
    use sqlparser::ast::{FunctionArg, FunctionArgExpr, FunctionArguments};
    const CPU_OPERATOR_COST: f64 = 0.0025;
    let whole = props(e, type_of, release);
    if whole.sublink || whole.folds {
        return None;
    }
    fn walk_left(
        e: &Expr,
        type_of: &dyn Fn(&Expr) -> Option<ColumnType>,
        release: u8,
        total: &mut f64,
    ) -> Option<()> {
        let own = props(e, type_of, release);
        let placeholder = matches!(e, Expr::Value(v)
            if matches!(v.value, sqlparser::ast::Value::Placeholder(_)));
        if own.volatility == 0 && !placeholder {
            return Some(());
        }
        fn args(f: &sqlparser::ast::Function) -> Option<Vec<&Expr>> {
            match &f.args {
                FunctionArguments::None => Some(Vec::new()),
                FunctionArguments::List(l) if l.clauses.is_empty() => l
                    .args
                    .iter()
                    .map(|a| match a {
                        FunctionArg::Unnamed(FunctionArgExpr::Expr(x)) => Some(x),
                        _ => None,
                    })
                    .collect(),
                _ => None,
            }
        }
        let parts: Vec<&Expr> = match e {
            Expr::Nested(x) => return walk_left(x, type_of, release, total),
            Expr::Function(f) => args(f)?,
            Expr::BinaryOp { left, right, .. } => vec![left, right],
            Expr::UnaryOp { expr, .. } | Expr::Cast { expr, .. } => vec![expr],
            Expr::Case {
                operand,
                conditions,
                else_result,
                ..
            } => operand
                .iter()
                .map(|x| x.as_ref())
                .chain(conditions.iter().flat_map(|w| [&w.condition, &w.result]))
                .chain(else_result.iter().map(|x| x.as_ref()))
                .collect(),
            _ => return None,
        };
        let below: f64 = parts.iter().map(|x| props(x, type_of, release).cost).sum();
        *total += (own.cost - below) * CPU_OPERATOR_COST;
        parts
            .into_iter()
            .try_for_each(|x| walk_left(x, type_of, release, total))
    }
    let mut total = 0.0;
    walk_left(e, type_of, release, &mut total)?;
    Some(total)
}

/// Whether an expression calls nothing but what is immutable once the file's functions are inlined
/// as 18.6's planner inlines them.
pub(super) fn immutable(
    e: &Expr,
    type_of: &dyn Fn(&Expr) -> Option<ColumnType>,
    release: u8,
) -> bool {
    props(e, type_of, release).volatility == 0
}

/// Whether an IN or an `= ANY` over a subquery is answered by a hash, as 18.6 answers one its
/// operators can hash: every column it compares by an `=` the release's catalog marks hashable.
fn hashed(e: &Expr, type_of: &dyn Fn(&Expr) -> Option<ColumnType>, release: u8) -> bool {
    let left = match e {
        Expr::InSubquery { expr, .. } => expr,
        Expr::AnyOp {
            left,
            compare_op: BinaryOperator::Eq,
            ..
        } => left,
        _ => return false,
    };
    let c = carried(release);
    let sides: Vec<&Expr> = match left.as_ref() {
        Expr::Tuple(xs) => xs.iter().collect(),
        x => vec![x],
    };
    sides.iter().all(|x| {
        oid_of(type_of(x), release).is_some_and(|t| c.hashable.contains(&("=".to_string(), t, t)))
    })
}

/// An operand's type, a row type's read as `record`, as 18.6 finds the record's operators and
/// output for it.
fn record_or(x: &Expr, type_of: &dyn Fn(&Expr) -> Option<ColumnType>, release: u8) -> Option<u32> {
    match type_of(x) {
        Some(ColumnType::Composed(t)) if matches!(t.def(), crate::composed::Composed::Record { .. }) => {
            Some(2249)
        }
        t => oid_of(t, release),
    }
}

fn walk(e: &Expr, type_of: &dyn Fn(&Expr) -> Option<ColumnType>, release: u8, c: &Carried, out: &mut Props) {
    let oid = |x: &Expr| oid_of(type_of(x), release);
    let nonstrict = Props {
        nonstrict: true,
        ..Props::default()
    };
    let go = |x: &Expr, out: &mut Props| walk(x, type_of, release, c, out);
    match e {
        Expr::Identifier(_)
        | Expr::CompoundIdentifier(_)
        | Expr::Value(_)
        | Expr::TypedString { .. }
        | Expr::Interval(_) => {}
        Expr::Nested(x) | Expr::Collate { expr: x, .. } => go(x, out),
        Expr::Cast { expr, data_type, .. } => {
            // A literal cast is a constant, made as the statement is read.
            // A ROW cast to a row type is made as that type's row, through no function.
            let row = matches!(expr.as_ref(), Expr::Tuple(_))
                || matches!(expr.as_ref(), Expr::Function(f)
                    if crate::catalog::object_name(&f.name).eq_ignore_ascii_case("row"));
            if row {
                go(expr, out);
            } else if !matches!(expr.as_ref(), Expr::Value(_)) {
                let to = crate::regs::type_oid(&data_type.to_string(), release).ok();
                out.with(of_cast(c, record_or(expr, type_of, release), to));
                go(expr, out);
            }
        }
        Expr::BinaryOp { left, op, right } => {
            match op {
                BinaryOperator::And | BinaryOperator::Or => out.with(nonstrict),
                _ => {
                    let name = match op {
                        BinaryOperator::PGCustomBinaryOperator(parts) => {
                            parts.last().cloned().unwrap_or_default()
                        }
                        other => other.to_string(),
                    };
                    // A quoted literal beside a typed side is read as that side's type where an
                    // operator takes two of it, as 18.6's binary_oper_exact reads it.
                    let quoted = |x: &Expr| {
                        matches!(x, Expr::Value(v) if matches!(v.value, sqlparser::ast::Value::SingleQuotedString(_)))
                    };
                    let paired = |t: u32| {
                        c.operators
                            .get(name.as_str())
                            .is_some_and(|all| all.iter().any(|(l, r, _)| *l == t && *r == t))
                    };
                    let record = |x: &Expr| record_or(x, type_of, release);
                    let (mut l, mut r) = (record(left), record(right));
                    if r.is_none() && quoted(right) {
                        r = l.filter(|&t| paired(t));
                    }
                    if l.is_none() && quoted(left) {
                        l = r.filter(|&t| paired(t));
                    }
                    out.with(of_operator(c, &name, l, r, false));
                }
            }
            go(left, out);
            go(right, out);
        }
        Expr::UnaryOp { op, expr } => {
            if !matches!(op, UnaryOperator::Not) {
                out.with(of_operator(c, &op.to_string(), None, oid(expr), true));
            }
            go(expr, out);
        }
        Expr::IsNull(x)
        | Expr::IsNotNull(x)
        | Expr::IsTrue(x)
        | Expr::IsNotTrue(x)
        | Expr::IsFalse(x)
        | Expr::IsNotFalse(x)
        | Expr::IsUnknown(x)
        | Expr::IsNotUnknown(x) => {
            out.with(nonstrict);
            go(x, out);
        }
        Expr::IsNormalized { expr: x, .. } => {
            out.with(of_procs(c, "is_normalized", &[None, None]).unwrap_or_default());
            go(x, out);
        }
        Expr::IsDistinctFrom(a, b) | Expr::IsNotDistinctFrom(a, b) => {
            out.with(nonstrict);
            out.with(of_operator(c, "=", oid(a), oid(b), false));
            go(a, out);
            go(b, out);
        }
        Expr::Between { expr, low, high, .. } => {
            out.with(nonstrict);
            for x in [expr, low, high] {
                out.with(of_operator(c, "<=", oid(expr), oid(x), false));
                go(x, out);
            }
        }
        Expr::InList { expr, list, .. } => {
            let op = of_operator(c, "=", oid(expr), list.first().and_then(&oid), false);
            out.with(Props {
                cost: op.cost * (list.len() as f64 * 0.5).max(1.0),
                nonstrict: op.nonstrict || list.is_empty(),
                ..op
            });
            go(expr, out);
            for x in list {
                go(x, out);
            }
        }
        Expr::AnyOp { left, right, .. } | Expr::AllOp { left, right, .. } => {
            // Strict only over an array written out with elements, provably not empty.
            let written = matches!(right.as_ref(), Expr::Array(a) if !a.elem.is_empty());
            out.with(Props {
                nonstrict: !written,
                cost: 1.0,
                ..Props::default()
            });
            go(left, out);
            go(right, out);
        }
        Expr::Case {
            operand,
            conditions,
            else_result,
            ..
        } => {
            out.with(nonstrict);
            if let Some(x) = operand {
                go(x, out);
            }
            for w in conditions {
                go(&w.condition, out);
                go(&w.result, out);
            }
            if let Some(x) = else_result {
                go(x, out);
            }
        }
        Expr::Array(a) => {
            out.with(nonstrict);
            for x in &a.elem {
                go(x, out);
            }
        }
        Expr::Tuple(xs) => {
            out.with(nonstrict);
            for x in xs {
                go(x, out);
            }
        }
        Expr::Subquery(_) | Expr::Exists { .. } => {
            out.with(Props {
                nonstrict: true,
                sublink: true,
                ..Props::default()
            });
        }
        Expr::Function(f) if super::pipeline::is_array_of(f) => {
            out.with(Props {
                nonstrict: true,
                sublink: true,
                ..Props::default()
            });
        }
        // Its left side, and an `=` for each column it compares.
        Expr::InSubquery { expr, .. } => {
            out.with(Props {
                nonstrict: true,
                sublink: true,
                ..Props::default()
            });
            let sides: Vec<&Expr> = match expr.as_ref() {
                Expr::Tuple(xs) => xs.iter().collect(),
                x => vec![x],
            };
            for x in sides {
                out.with(of_operator(c, "=", oid(x), oid(x), false));
                go(x, out);
            }
        }
        Expr::AtTimeZone {
            timestamp,
            time_zone,
        } => {
            let zone = oid(time_zone).or_else(|| oid_of(Some(ColumnType::Text(None)), release));
            if let Some(p) = of_procs(c, "timezone", &[zone, oid(timestamp)]) {
                out.with(p);
            }
            go(timestamp, out);
            go(time_zone, out);
        }
        Expr::Extract { expr, .. } => {
            let text = oid_of(Some(ColumnType::Text(None)), release);
            if let Some(p) = of_procs(c, "extract", &[text, oid(expr)]) {
                out.with(p);
            }
            go(expr, out);
        }
        Expr::Function(f) => {
            let before = out.cost;
            let called = crate::catalog::object_name(&f.name);
            let name = called.rsplit('.').next().unwrap_or(&called).to_string();
            let args: Vec<&Expr> = match &f.args {
                sqlparser::ast::FunctionArguments::List(l) => l
                    .args
                    .iter()
                    .filter_map(|a| match a {
                        sqlparser::ast::FunctionArg::Unnamed(sqlparser::ast::FunctionArgExpr::Expr(x))
                        | sqlparser::ast::FunctionArg::Named {
                            arg: sqlparser::ast::FunctionArgExpr::Expr(x),
                            ..
                        }
                        | sqlparser::ast::FunctionArg::ExprNamed {
                            arg: sqlparser::ast::FunctionArgExpr::Expr(x),
                            ..
                        } => Some(x),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            };
            if f.over.is_some() {
                out.with(Props {
                    folds: true,
                    nonstrict: true,
                    ..Props::default()
                });
            } else if let Some(g) = found_typed(f, &called, type_of, &|x| super::typed::domain_among(x, std::iter::empty(), 0)).ok().flatten() {
                // The DEFAULTs a call leaves to the function are its arguments too.
                for d in g.defaults.iter().skip(args.len().saturating_sub(g.args.len() - g.defaults.len())) {
                    out.with(props(&d.expr, &|x| d.types.get(&(x as *const Expr)).copied(), release));
                }
                // Another of the file's: as its planner reads it once it is inlined, or its call.
                if inlined(&g) {
                    out.with(g.held);
                } else {
                    out.with(Props {
                        volatility: match g.volatility {
                            'i' => 0,
                            's' => 1,
                            _ => 2,
                        },
                        nonstrict: !g.strict,
                        cost: 100.0,
                        ..Props::default()
                    });
                }
            } else {
                match name.as_str() {
                    "coalesce" | "nullif" | "greatest" | "least" | "row" => out.with(Props {
                        nonstrict: true,
                        cost: if name == "nullif" { 1.0 } else { 0.0 },
                        ..Props::default()
                    }),
                    "current_date" | "current_time" | "current_timestamp" | "localtime"
                    | "localtimestamp" | "current_user" | "current_role" | "session_user"
                    | "user" | "current_catalog" | "current_schema"
                        if matches!(f.args, sqlparser::ast::FunctionArguments::None) =>
                    {
                        out.with(Props {
                            volatility: 1,
                            ..Props::default()
                        })
                    }
                    _ => {
                        let types: Vec<Option<u32>> = args.iter().map(|x| oid(x)).collect();
                        match of_procs(c, &name, &types) {
                            Some(p) => out.with(p),
                            // Neither the snail's nor the release's: read at its worst.
                            None => out.with(Props {
                                nonstrict: true,
                                volatility: 2,
                                cost: 1.0,
                                ..Props::default()
                            }),
                        }
                    }
                }
            }
            for x in args {
                go(x, out);
            }
            // An aggregate is read as a column is, at nothing, its arguments with it.
            if f.over.is_none() && super::pipeline::is_aggregate(&name) {
                out.cost = before;
            }
        }
        Expr::Like { expr, pattern, .. }
        | Expr::ILike { expr, pattern, .. }
        | Expr::SimilarTo { expr, pattern, .. } => {
            out.with(Props {
                cost: 1.0,
                ..Props::default()
            });
            go(expr, out);
            go(pattern, out);
        }
        Expr::Ceil { expr, .. } | Expr::Floor { expr, .. } => {
            out.with(Props {
                cost: 1.0,
                ..Props::default()
            });
            go(expr, out);
        }
        Expr::Substring {
            expr,
            substring_from,
            substring_for,
            ..
        } => {
            out.with(Props {
                cost: 1.0,
                ..Props::default()
            });
            go(expr, out);
            for x in [substring_from, substring_for].into_iter().flatten() {
                go(x, out);
            }
        }
        Expr::Trim { expr, trim_what, .. } => {
            out.with(Props {
                cost: 1.0,
                ..Props::default()
            });
            go(expr, out);
            if let Some(x) = trim_what {
                go(x, out);
            }
        }
        Expr::Position { expr, r#in } => {
            out.with(Props {
                cost: 1.0,
                ..Props::default()
            });
            go(expr, out);
            go(r#in, out);
        }
        Expr::CompoundFieldAccess { root, .. } => go(root, out),
        // Anything else read at its worst for strictness: the call, not the inlining.
        _ => out.with(Props {
            nonstrict: true,
            cost: 1.0,
            ..Props::default()
        }),
    }
}
