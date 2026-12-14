//! A field of the record a VALUES list makes, refused as 18.6's parser refuses it: the column's
//! record is of no registered type, and no query reading it knows its fields (expandRecordVariable).
//! A derived table's or a WITH query's column that only names another is followed to it, a set
//! operation's by its leftmost arm; a VALUES list's column is where it stops. Read before anything
//! else of the statement, as its parse analysis reads it, a table's, a view's and a call's columns
//! as the file's catalog shows them where a round holds it.

use super::typed::TypedColumn;
use crate::catalog::{ident, Catalog, ColumnType};
use crate::{Error, Result};
use sqlparser::ast::{
    AccessExpr, CastKind, DataType, Expr, FromTable, FunctionArg, FunctionArgExpr, Query,
    SelectItem, SelectItemQualifiedWildcardKind, SetExpr, Statement, TableAlias, TableFactor,
    TableWithJoins, UpdateTableFromKind, Visit, Visitor,
};
use std::cell::RefCell;
use std::ops::ControlFlow;
use std::rc::Rc;

/// A relation's columns by name, each with whether it is a VALUES list's record, and its type where
/// a field's notation is read and the statement shows it.
type Columns = Vec<(String, bool, Option<ColumnType>)>;

/// A relation of a FROM: the name it goes by, and its columns where the statement shows them.
struct Relation {
    name: Option<String>,
    columns: Option<Columns>,
    /// Its columns' types in their order, where the catalog or a column definition list gives them.
    types: Vec<Option<ColumnType>>,
    /// The type of its whole row where it is known: a table's row type, or a record of a derived
    /// table's or a WITH query's columns, each typed.
    row: Option<ColumnType>,
    /// The table's catalog key, where it is a table named with no alias.
    table: Option<String>,
}

impl Relation {
    /// A relation whose whole row is not known.
    fn of(name: Option<String>, columns: Option<Columns>, types: Vec<Option<ColumnType>>) -> Self {
        Relation {
            name,
            columns,
            types,
            row: None,
            table: None,
        }
    }

    /// Its columns `c`, each typed where its relation's types are known.
    fn typed_columns(&self, c: &Columns) -> Columns {
        c.iter()
            .enumerate()
            .map(|(i, (n, made, t))| {
                (n.clone(), *made, self.types.get(i).copied().flatten().or(*t))
            })
            .collect()
    }
}

/// The columns a call in FROM of one of the file's functions gives.
#[derive(Clone)]
enum Called {
    /// Its columns, each by its name; one of none named by the call's alias or the function's name.
    Columns(Vec<Option<String>>),
    /// A record of no OUT parameters: the columns its alias defines.
    Defined,
    /// Columns no name gives.
    Unnamed,
}

/// A relation's columns as the catalog holds them: a table's or a sequence's, or a view's question
/// and the names its column list gives.
enum Held {
    Columns(Vec<String>, Vec<Option<ColumnType>>, Option<ColumnType>),
    View(String, Vec<String>),
}

/// What the file's catalog shows of the relations and functions a statement names.
pub(crate) struct Shown {
    /// Each table's, view's and sequence's columns, by its key.
    relations: Vec<(String, Held)>,
    /// Each of the file's functions by its key, the columns a call of it in FROM gives.
    functions: Vec<(String, Called)>,
    /// Each of the file's routines a call of one argument may take, by its key.
    one_argument: Vec<String>,
    /// The statement's text as it was asked, which a query read apart from it is not.
    asked: String,
    /// The schemas that stand, which the search path a statement reads under may name.
    stands: Vec<String>,
    release: u8,
}

thread_local! {
    /// What the catalog of the snail whose statement is read on this thread shows; none where no
    /// round holds one, every relation's columns then unshown.
    static SHOWN: RefCell<Option<Rc<Shown>>> = const { RefCell::new(None) };
}

/// What the catalog showed before a statement's, put back where it is dropped.
pub(crate) struct Showing(Option<Rc<Shown>>);

impl Drop for Showing {
    fn drop(&mut self) {
        SHOWN.with(|s| *s.borrow_mut() = self.0.take());
    }
}

/// Holds what `catalog` shows for the statement `sql` until the guard goes, where it holds a
/// VALUES list or a field's notation; under the search path held.
pub(crate) fn showing(catalog: &Catalog, sql: &str) -> Showing {
    // A name after a period a routine of one argument or a type may go by.
    let callable =
        |n: &str| {
            catalog.functions.iter().any(|f| {
                f.name.rsplit('.').next() == Some(n) && f.args.len() - f.defaults.len() <= 1
            }) || one_argument_built_in(n, catalog.release)
                || crate::regs::type_oid(n, catalog.release).is_ok()
        };
    let notes = |text: &str| noted_in(text) || dotted(text, callable);
    // A view's question or a body the statement may read, read with it.
    let kept = || {
        catalog.views.iter().any(|v| notes(&v.query))
            || catalog
                .functions
                .iter()
                .any(|f| notes(&f.statement) || f.before.iter().any(|b| notes(b)))
    };
    let shown = (sql
        .as_bytes()
        .windows(6)
        .any(|w| w.eq_ignore_ascii_case(b"values"))
        || notes(sql)
        || kept())
    .then(|| {
        let mut shown = Shown::of(catalog);
        shown.asked = sql.to_string();
        Rc::new(shown)
    });
    Showing(SHOWN.with(|s| s.replace(shown)))
}

impl super::Snail {
    /// `showing` of this snail's catalog, or of every snail's where others are lent beside it.
    pub(super) fn showing(&self, sql: &str) -> Showing {
        showing(
            self.lent.as_deref().map_or(&self.catalog, |l| &l.catalog),
            sql,
        )
    }
}

impl Shown {
    fn of(catalog: &Catalog) -> Shown {
        let names = |c: &[crate::catalog::Column]| c.iter().map(|c| c.name.clone()).collect();
        let relations = catalog
            .tables
            .iter()
            .filter(|t| t.declared())
            .map(|t| {
                let types = t.own_columns().iter().map(|c| Some(c.ty)).collect();
                // Its row type, as a statement's expressions read its whole row.
                let fields = t.own_columns().iter().map(|c| crate::composed::Field {
                    domain: c.domain.clone(),
                    ..crate::composed::Field::new(&c.name, c.ty)
                });
                let row = crate::composed::type_of(crate::composed::Composed::Record {
                    name: t.name.clone(),
                    fields: fields.collect(),
                });
                (
                    t.name.clone(),
                    Held::Columns(names(t.own_columns()), types, Some(row)),
                )
            })
            .chain(catalog.views.iter().map(|v| {
                (
                    v.name.clone(),
                    Held::View(v.query.clone(), v.columns.clone()),
                )
            }))
            .chain(catalog.sequences.iter().map(|s| {
                let columns = ["last_value", "log_cnt", "is_called"];
                (
                    s.name.clone(),
                    Held::Columns(columns.map(String::from).to_vec(), Vec::new(), None),
                )
            }))
            .collect();
        let functions = catalog
            .functions
            .iter()
            .filter(|f| f.kind == 'f')
            .map(|f| {
                let fields = super::own::result_fields(&f.outputs, f.returns);
                let record = matches!(f.returns, crate::catalog::ColumnType::Composed(r)
                    if matches!(r.def(), crate::composed::Composed::Record { name, .. } if name == "record"));
                let called = match (fields.as_slice(), f.outputs.as_slice()) {
                    ([], [(Some(o), _)]) => Called::Columns(vec![Some(o.clone())]),
                    ([], []) if record => Called::Defined,
                    ([], _) => Called::Columns(vec![None]),
                    (fields, _) if fields.iter().all(|(n, _)| n.is_some()) => {
                        Called::Columns(fields.iter().map(|(n, _)| n.clone()).collect())
                    }
                    _ => Called::Unnamed,
                };
                (f.name.clone(), called)
            })
            .collect();
        // Each schema an object of the file names, public and those beside it, that stands.
        let mut stands: Vec<String> = catalog
            .tables
            .iter()
            .map(|t| t.name.as_str())
            .chain(catalog.views.iter().map(|v| v.name.as_str()))
            .chain(catalog.functions.iter().map(|f| f.name.as_str()))
            .filter_map(|n| n.split_once('.').map(|(s, _)| s.to_string()))
            .chain(["public".to_string()])
            .chain(catalog.beside.iter().cloned())
            .filter(|s| catalog.schema_stands(s))
            .chain(["pg_catalog".to_string()])
            .collect();
        stands.sort();
        stands.dedup();
        let one_argument = catalog
            .functions
            .iter()
            .filter(|f| !f.args.is_empty() && f.args.len() - f.defaults.len() <= 1)
            .map(|f| f.name.clone())
            .collect();
        Shown {
            relations,
            functions,
            one_argument,
            asked: String::new(),
            stands,
            release: catalog.release,
        }
    }

    /// The columns of the table, view or sequence a name finds, or of pg_catalog's table or view
    /// as the file's release defines it; with a table's types, and its key and row type.
    #[allow(clippy::type_complexity)]
    fn relation(
        &self,
        written: &str,
    ) -> Option<(
        Vec<String>,
        Vec<Option<ColumnType>>,
        Option<(String, ColumnType)>,
    )> {
        let found = crate::path::found(
            written,
            |s| self.stands.iter().any(|x| x == s),
            |k| self.relations.iter().any(|(r, _)| r == k),
            |n| {
                crate::pgcatalog::table_named(n).is_some()
                    || super::sysviews::view_named(n).is_some()
            },
        )?;
        let key = match found {
            crate::path::Found::Own(k) => k,
            crate::path::Found::Release(n) => {
                if let Ok(fields) = crate::rowtypes::fields_at(&n, self.release) {
                    return Some((
                        fields.into_iter().map(|(c, _)| c).collect(),
                        Vec::new(),
                        None,
                    ));
                }
                let full = super::sysviews::view_named(&n)?;
                let text = super::sysviews::carried_viewdef(&full, self.release, false)?;
                return Some((view_columns(&text, &[])?, Vec::new(), None));
            }
        };
        match &self.relations.iter().find(|(r, _)| *r == key)?.1 {
            Held::Columns(c, types, row) => {
                Some((c.clone(), types.clone(), row.map(|r| (key.clone(), r))))
            }
            Held::View(q, given) => Some((view_columns(q, given)?, Vec::new(), None)),
        }
    }

    /// The columns a call in FROM gives, as 18.6 names them, its alias's list first: of ROWS FROM's
    /// functions or an unnest's arrays, each in turn, one of no name named by the function where it
    /// is not the only one; none where nothing names them. Its arguments are typed over `over`, the
    /// columns in reach of the relations before it.
    fn called(
        &self,
        name: &sqlparser::ast::ObjectName,
        args: &[FunctionArg],
        alias: Option<&TableAlias>,
        ordinality: bool,
        over: &Over,
    ) -> Option<Columns> {
        let written = crate::catalog::object_name(name);
        let own = written.rsplit('.').next().unwrap_or(&written).to_string();
        let refname = alias.map_or(own, |a| ident(&a.name));
        let given = alias.map_or(&[][..], |a| &a.columns[..]);
        let mut columns: Vec<String> = match rows_from(&written, args) {
            Some(calls) => {
                let calls = calls?;
                let alone = calls.len() == 1;
                let mut out = Vec::new();
                for (n, a) in &calls {
                    let Called::Columns(c) = self.call(n, a, over)? else {
                        return None;
                    };
                    let function = crate::catalog::object_name(n);
                    let function = function.rsplit('.').next().unwrap_or(&function).to_string();
                    let by = if alone { refname.clone() } else { function };
                    out.extend(c.into_iter().map(|c| c.unwrap_or_else(|| by.clone())));
                }
                out
            }
            // A column definition list names the call's columns, a built-in's as an own one's.
            None if !given.is_empty() && given.iter().all(|g| g.data_type.is_some()) => {
                given.iter().map(|g| ident(&g.name)).collect()
            }
            None => match self.call(name, args, over)? {
                Called::Columns(c) => c
                    .into_iter()
                    .map(|c| c.unwrap_or_else(|| refname.clone()))
                    .collect(),
                Called::Defined | Called::Unnamed => return None,
            },
        };
        if ordinality {
            columns.push("ordinality".to_string());
        }
        for (c, g) in columns.iter_mut().zip(given) {
            *c = ident(&g.name);
        }
        Some(columns.into_iter().map(|c| (c, false, None)).collect())
    }

    /// The columns a call of `name` in FROM gives, as the file's function or the release's built-in
    /// it finds gives them: a built-in's whose forms differ by the form its arguments' types choose.
    fn call(
        &self,
        name: &sqlparser::ast::ObjectName,
        args: &[FunctionArg],
        over: &Over,
    ) -> Option<Called> {
        let written = crate::catalog::object_name(name);
        let built_in = |n: &str| super::named::from_columns_any(n, self.release);
        let found = crate::path::found_call(
            &written,
            |s| self.stands.iter().any(|x| x == s),
            |k| self.functions.iter().any(|(f, _)| f == k),
            |n| built_in(n).is_some(),
        )?;
        let called = match &found {
            crate::path::Found::Own(k) => {
                let mut all = self
                    .functions
                    .iter()
                    .filter(|(f, _)| f == k)
                    .map(|(_, c)| c.clone());
                let first = all.next()?;
                match first {
                    Called::Columns(mut c) => {
                        for more in all {
                            let Called::Columns(more) = more else {
                                return None;
                            };
                            c.extend(
                                more.into_iter()
                                    .filter(|m| !c.contains(m))
                                    .collect::<Vec<_>>(),
                            );
                        }
                        Called::Columns(c)
                    }
                    other => other,
                }
            }
            crate::path::Found::Release(n) => Called::Columns(match built_in(n)? {
                Some(c) => c,
                None => match (n.as_str(), self.typed(args, over).as_slice()) {
                    // An unnest of an array of a composite: its fields.
                    ("unnest", [Some(t)]) if fields_of(*t).is_some() => fields_of(*t)?,
                    // A record populated as a composite: its fields.
                    (
                        "json_populate_record" | "jsonb_populate_record" | "json_populate_recordset"
                        | "jsonb_populate_recordset",
                        [Some(t), ..],
                    ) if record_fields(*t).is_some() => record_fields(*t)?,
                    // An array of no composite whose type the release does not hold, a domain's,
                    // taken as any array.
                    (_, typed) => {
                        let oids: Vec<Option<u32>> = typed
                            .iter()
                            .map(|t| {
                                let t = (*t)?;
                                let oid = crate::regs::type_oid(&t.pg_name(), self.release).ok();
                                match super::typed::element_of(t) {
                                    Some(e) if oid.is_none_or(|o| o >= crate::oids::FIRST)
                                        && record_fields(e).is_none() =>
                                    {
                                        Some(super::named::ANYARRAY)
                                    }
                                    _ => oid,
                                }
                            })
                            .collect();
                        super::named::from_columns_for(n, self.release, &oids)?
                    }
                },
            }),
        };
        Some(called)
    }

    /// The type of each argument of a call, over the columns `over` gives, a scalar subquery by
    /// its one column's; none where it is not known.
    fn typed(&self, args: &[FunctionArg], over: &Over) -> Vec<Option<ColumnType>> {
        args.iter()
            .map(|a| {
                let FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) = a else {
                    return None;
                };
                if let Expr::Subquery(q) = bare(e) {
                    let text = q.to_string();
                    return over.subqueries.iter().find(|(s, _)| *s == text)?.1;
                }
                let types = super::pipeline::typed_on(e, &over.columns, self.release).ok()?;
                types.get(&(e as *const Expr)).copied()
            })
            .collect()
    }

    /// Whether a call of one argument of the name a field's notation gives finds a routine along
    /// the search path, the file's or the release's, or a type the release names.
    fn callable(&self, name: &str) -> bool {
        !name.contains('.')
            && crate::path::found_call(
                name,
                |s| self.stands.iter().any(|x| x == s),
                |k| self.one_argument.iter().any(|f| f == k),
                |n| {
                    one_argument_built_in(n, self.release)
                        || crate::regs::type_oid(n, self.release).is_ok()
                },
            )
            .is_some()
    }
}

/// Whether the release defines a routine of that name a call of one argument may take.
fn one_argument_built_in(name: &str, release: u8) -> bool {
    type Names = std::collections::HashMap<u8, Rc<std::collections::HashSet<String>>>;
    thread_local! {
        static ALL: RefCell<Names> = RefCell::new(Names::new());
    }
    let names = ALL.with(|a| {
        a.borrow_mut()
            .entry(release)
            .or_insert_with(|| {
                let field = |r: &std::collections::HashMap<&str, Option<String>>, c: &str| {
                    r.get(c).cloned().flatten().unwrap_or_default()
                };
                let number = |s: String| s.parse::<usize>().unwrap_or(0);
                Rc::new(
                    crate::pgcatalog::built_in("pg_proc", release)
                        .into_iter()
                        .filter(|r| {
                            let args = number(field(r, "pronargs"));
                            field(r, "pronamespace") == "11"
                                && args >= 1
                                && args.saturating_sub(number(field(r, "pronargdefaults"))) <= 1
                        })
                        .map(|r| field(&r, "proname"))
                        .collect(),
                )
            })
            .clone()
    });
    names.contains(name)
}

/// The fields of the composite an array is of, each by its name.
fn fields_of(t: ColumnType) -> Option<Vec<Option<String>>> {
    record_fields(super::typed::element_of(t)?)
}

/// The fields of a composite, each by its name.
fn record_fields(t: ColumnType) -> Option<Vec<Option<String>>> {
    let ColumnType::Composed(r) = t else {
        return None;
    };
    match r.def() {
        crate::composed::Composed::Record { name, fields }
            if name != "record" && !fields.is_empty() =>
        {
            Some(fields.iter().map(|f| Some(f.name.clone())).collect())
        }
        _ => None,
    }
}

/// The functions of ROWS FROM or of an unnest of several arrays, each by its name and arguments,
/// an unnest of several arrays an unnest of each; none for any other call, and none within where a
/// function of ROWS FROM is written a column definition list.
#[allow(clippy::type_complexity)]
fn rows_from(
    written: &str,
    args: &[FunctionArg],
) -> Option<Option<Vec<(sqlparser::ast::ObjectName, Vec<FunctionArg>)>>> {
    let unnest = |n: &str| n == "unnest" || n == "pg_catalog.unnest";
    let each = |args: &[FunctionArg]| {
        let name = sqlparser::ast::ObjectName::from(vec![sqlparser::ast::Ident::new("unnest")]);
        args.iter()
            .map(|a| (name.clone(), vec![a.clone()]))
            .collect::<Vec<_>>()
    };
    if unnest(written) && args.len() > 1 {
        return Some(Some(each(args)));
    }
    if written != super::spelled::ROWS_FROM {
        return None;
    }
    let mut out = Vec::new();
    for a in args {
        let FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Function(f))) = a else {
            return Some(None);
        };
        let sqlparser::ast::FunctionArguments::List(l) = &f.args else {
            return Some(None);
        };
        match unnest(&crate::catalog::object_name(&f.name)) && l.args.len() > 1 {
            true => out.extend(each(&l.args)),
            false => out.push((f.name.clone(), l.args.clone())),
        }
    }
    Some(Some(out))
}

/// `checked` of a statement's text kept to be run later, a cursor's or PREPARE's, under what
/// `catalog` shows, as 18.6's parse analysis reads it then; one the parser does not take is left
/// to its own reading.
pub(super) fn checked_kept(catalog: &Catalog, sql: &str) -> Result<()> {
    let _shown = showing(catalog, sql);
    let Ok(statements) = sqlparser::parser::Parser::parse_sql(&crate::grammar::POSTGRES, sql)
    else {
        return Ok(());
    };
    statements.iter().try_for_each(|s| checked(sql, s))
}

/// Each query of `statement`, wherever it stands, `sql` its text.
pub(super) fn checked(sql: &str, statement: &Statement) -> Result<()> {
    let shown = SHOWN.with(|s| s.borrow().clone());
    let mut walk = Walk {
        withs: Vec::new(),
        asked: shown.as_ref().is_some_and(|s| s.asked == sql),
        shown,
        notes: None,
        unread: None,
    };
    walk.statement(statement, &mut Vec::new())
}

/// Whether a statement's text may hold a field's notation on a value: a name after `).`.
fn noted_in(sql: &str) -> bool {
    sql.as_bytes().windows(2).any(|w| w == b").")
}

/// Whether a statement's text may hold a relation's name a period before a name `callable` takes,
/// which may name a function of its whole row.
fn dotted(sql: &str, callable: impl Fn(&str) -> bool) -> bool {
    let b = sql.as_bytes();
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80;
    (1..b.len()).any(|i| {
        if b[i - 1] != b'.' || !(word(b[i]) && !b[i].is_ascii_digit() || b[i] == b'"') {
            return false;
        }
        let name = match b[i] {
            b'"' => sql[i + 1..].split('"').next().unwrap_or("").to_string(),
            _ => {
                let end = (i..b.len()).find(|&j| !word(b[j])).unwrap_or(b.len());
                sql[i..end].to_lowercase()
            }
        };
        callable(&name)
    })
}

/// Each field's notation of `statement` that names no field of its value's type read as a call of
/// the function of its name on the value, as 18.6's parse analysis reads it (ParseFuncOrColumn),
/// where what the catalog shows types the value; a notation on a call's value after the call is
/// written. A relation's name before one, its whole row, likewise; refused as 18.6 refuses it where
/// the name is no field and no routine takes it.
pub(super) fn noted(sql: &str, statement: &mut Statement) -> Result<()> {
    let Some(shown) = SHOWN.with(|s| s.borrow().clone()) else {
        return Ok(());
    };
    if !noted_in(sql) && !dotted(sql, |n| shown.callable(n)) {
        return Ok(());
    }
    // Each round writes the calls whose values the round before typed.
    for _ in 0..8 {
        let mut walk = Walk {
            withs: Vec::new(),
            shown: Some(shown.clone()),
            notes: Some(Vec::new()),
            asked: false,
            unread: None,
        };
        let _ = walk.statement(statement, &mut Vec::new());
        if let Some(e) = walk.unread {
            return Err(e);
        }
        let notes = walk.notes.unwrap_or_default();
        if notes.is_empty() {
            break;
        }
        let _ = sqlparser::ast::VisitMut::visit(statement, &mut Calling(notes));
    }
    Ok(())
}

/// A field's notation by its place in the statement, and what it is written as.
type Note = (*const Expr, Expr);

/// Writes each noted notation as its calls.
struct Calling(Vec<Note>);

impl sqlparser::ast::VisitorMut for Calling {
    type Break = ();

    fn post_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
        let at = e as *const Expr;
        if let Some(i) = self.0.iter().position(|(p, _)| *p == at) {
            *e = self.0.swap_remove(i).1;
        }
        ControlFlow::Continue(())
    }
}

/// A chain of accesses on `root`, the field's notations at `calls` written as calls of the
/// function of their name on what stands before them.
fn rebuilt(root: Expr, chain: Vec<AccessExpr>, calls: &[usize]) -> Expr {
    let accessed = |root: Expr, chain: Vec<AccessExpr>| match chain.is_empty() {
        true => root,
        false => Expr::CompoundFieldAccess {
            root: Box::new(root),
            access_chain: chain,
        },
    };
    let mut out = root;
    let mut kept = Vec::new();
    for (k, a) in chain.into_iter().enumerate() {
        match a {
            AccessExpr::Dot(Expr::Identifier(name)) if calls.contains(&k) => {
                let arg = accessed(out, std::mem::take(&mut kept));
                out = call_named(
                    &name,
                    vec![FunctionArg::Unnamed(FunctionArgExpr::Expr(arg))],
                );
            }
            a => kept.push(a),
        }
    }
    accessed(out, kept)
}

/// A call of the function a field's notation names, on `args`.
fn call_named(name: &sqlparser::ast::Ident, args: Vec<FunctionArg>) -> Expr {
    let out = super::relations::called_with(&vec![name.clone()].into(), args.clone());
    // A type's keyword names its function here, as a quoted name does.
    match matches!(&out, Expr::Function(f) if super::typed::type_keyword(f).is_some()) {
        true => {
            let quoted = sqlparser::ast::Ident::with_quote('"', ident(name));
            super::relations::called_with(&vec![quoted].into(), args)
        }
        false => out,
    }
}

/// Whether a call's refusal is 18.6's of a call no routine takes, where a field's notation is
/// refused as one.
fn refused_as_none(e: &Error) -> bool {
    let said = e.to_string();
    said.starts_with("function ")
        && (said.contains(" does not exist") || said.contains(" is not unique"))
}

/// Each field's notation in `e` on a value the columns `over` type, or on a literal, that names no
/// field of its value's type, read as a call of the function of its name on the value where one
/// takes it, as `noted` reads one on a relation's: where no relation is in reach, a parameter in a
/// function's body, a column in a CHECK or a generated column, a DEFAULT.
pub(crate) fn noted_expr(e: &mut Expr, over: &[TypedColumn], release: u8) {
    let _ = sqlparser::ast::visit_expressions_mut(e, |x| {
        let Expr::CompoundFieldAccess { root, access_chain } = x else {
            return ControlFlow::<()>::Continue(());
        };
        let typed = |e: &Expr| -> Result<Option<ColumnType>> {
            let types = super::pipeline::typed_on(e, over, release)?;
            Ok(types.get(&(e as *const Expr)).copied())
        };
        let mut t = typed(root).ok().flatten();
        let mut calls = Vec::new();
        for (k, a) in access_chain.iter().enumerate() {
            let (AccessExpr::Dot(Expr::Identifier(i)), Some(ty)) = (a, t) else {
                break;
            };
            let n = ident(i);
            if let ColumnType::Composed(r) = ty {
                if let crate::composed::Composed::Record { fields, .. } = r.def() {
                    if let Some(f) = fields.iter().find(|f| f.name == n) {
                        t = Some(f.ty);
                        continue;
                    }
                }
            }
            calls.push(k);
            match typed(&rebuilt(root.as_ref().clone(), access_chain[..=k].to_vec(), &calls)) {
                Ok(next) => t = next,
                Err(e) if refused_as_none(&e) => {
                    calls.pop();
                    break;
                }
                Err(_) => break,
            }
        }
        if !calls.is_empty() {
            *x = rebuilt(root.as_ref().clone(), std::mem::take(access_chain), &calls);
        }
        ControlFlow::Continue(())
    });
}

struct Walk {
    /// The WITH queries in reach, the innermost last.
    withs: Vec<(String, Option<Columns>)>,
    /// What the file's catalog shows, where a round holds it.
    shown: Option<Rc<Shown>>,
    /// While the walk reads fields' notations, those it finds read as calls; it refuses nothing.
    notes: Option<Vec<Note>>,
    /// Whether the statement read is the one asked, not a query read apart from the statement it
    /// stands in, whose names may be that statement's.
    asked: bool,
    /// While the walk reads fields' notations, the first on a relation's whole row naming no field
    /// and no routine taking it, refused as 18.6 refuses it.
    unread: Option<Error>,
}

impl Walk {
    /// An UPDATE's or a DELETE's expressions read over its table and its FROM or USING; any other
    /// statement's queries each in its turn.
    fn statement(&mut self, s: &Statement, scopes: &mut Vec<Vec<Relation>>) -> Result<()> {
        match s {
            Statement::Update(u) => {
                let from = match &u.from {
                    Some(UpdateTableFromKind::BeforeSet(f) | UpdateTableFromKind::AfterSet(f)) => {
                        &f[..]
                    }
                    None => &[],
                };
                let tables: Vec<_> = std::iter::once(&u.table).chain(from).collect();
                self.over(&tables, scopes, |w, scopes| {
                    w.within(&u.assignments, scopes)?;
                    w.within(&u.selection, scopes)?;
                    w.within(&u.returning, scopes)
                })
            }
            Statement::Delete(d) => {
                let (FromTable::WithFromKeyword(from) | FromTable::WithoutKeyword(from)) = &d.from;
                let tables: Vec<_> = from.iter().chain(d.using.iter().flatten()).collect();
                self.over(&tables, scopes, |w, scopes| {
                    w.within(&d.selection, scopes)?;
                    w.within(&d.returning, scopes)
                })
            }
            s => self.within(s, scopes),
        }
    }

    /// `read` over the relations of `tables`, laid as one FROM's.
    fn over(
        &mut self,
        tables: &[&TableWithJoins],
        scopes: &mut Vec<Vec<Relation>>,
        read: impl FnOnce(&mut Self, &mut Vec<Vec<Relation>>) -> Result<()>,
    ) -> Result<()> {
        let mut here = Vec::new();
        for t in tables {
            self.relation(&t.relation, scopes, &mut here)?;
            for j in &t.joins {
                self.relation(&j.relation, scopes, &mut here)?;
            }
        }
        scopes.push(here);
        let mut out = tables.iter().try_for_each(|t| {
            self.relation_read(&t.relation, scopes)?;
            t.joins.iter().try_for_each(|j| {
                self.relation_read(&j.relation, scopes)?;
                self.within(&j.join_operator, scopes)
            })
        });
        if out.is_ok() {
            out = read(self, scopes);
        }
        scopes.pop();
        out
    }

    fn query(&mut self, q: &Query, scopes: &mut Vec<Vec<Relation>>) -> Result<Option<Columns>> {
        let mark = self.withs.len();
        if let Some(w) = &q.with {
            for cte in &w.cte_tables {
                let name = ident(&cte.alias.name);
                if w.recursive {
                    self.withs.push((name.clone(), None));
                }
                let columns = renamed(self.query(&cte.query, scopes)?, Some(&cte.alias));
                if w.recursive {
                    self.withs.pop();
                }
                self.withs.push((name, columns));
            }
        }
        let out = match q.body.as_ref() {
            SetExpr::Select(_) => self.body(&q.body, scopes, Some(q)),
            body => {
                let out = self.body(body, scopes, None);
                if out.is_ok() {
                    self.within(&q.order_by, scopes)?;
                    self.within(&q.limit_clause, scopes)?;
                    self.within(&q.fetch, scopes)?;
                }
                out
            }
        };
        self.withs.truncate(mark);
        out
    }

    fn body(
        &mut self,
        body: &SetExpr,
        scopes: &mut Vec<Vec<Relation>>,
        q: Option<&Query>,
    ) -> Result<Option<Columns>> {
        match body {
            SetExpr::Select(s) => {
                let mut here = Vec::new();
                for t in &s.from {
                    self.relation(&t.relation, scopes, &mut here)?;
                    for j in &t.joins {
                        self.relation(&j.relation, scopes, &mut here)?;
                    }
                }
                scopes.push(here);
                let out = self.select(s, scopes, q);
                scopes.pop();
                out
            }
            SetExpr::Values(v) => {
                self.within(v, scopes)?;
                let n = v.rows.first().map_or(0, |r| r.content.len());
                Ok(Some(
                    (0..n)
                        .map(|i| {
                            let column: Vec<&Expr> =
                                v.rows.iter().filter_map(|r| r.content.get(i)).collect();
                            let made = column.iter().any(|e| self.made(e, scopes))
                                && !column
                                    .iter()
                                    .any(|e| cast_to_named(e) || unknown_name(e, scopes).is_some());
                            // Its type the one its rows are read in, where each row's is known.
                            let types: Vec<_> =
                                column.iter().map(|e| self.typed(e, scopes)).collect();
                            let known =
                                column.iter().zip(&types).all(|(e, t)| t.is_some() || untyped(e));
                            let ty = known
                                .then(|| super::typed::common_type(&types, "VALUES").ok())
                                .flatten();
                            (format!("column{}", i + 1), made, ty)
                        })
                        .collect(),
                ))
            }
            SetExpr::SetOperation { left, right, .. } => {
                let out = self.body(left, scopes, None)?;
                self.body(right, scopes, None)?;
                Ok(out)
            }
            SetExpr::Query(q) => self.query(q, scopes),
            SetExpr::Update(s) | SetExpr::Delete(s) => self.statement(s, scopes).map(|_| None),
            other => {
                self.within(other, scopes)?;
                Ok(None)
            }
        }
    }

    /// A SELECT's expressions, its FROM's own among them, then the columns it gives.
    fn select(
        &mut self,
        s: &sqlparser::ast::Select,
        scopes: &mut Vec<Vec<Relation>>,
        q: Option<&Query>,
    ) -> Result<Option<Columns>> {
        for t in &s.from {
            self.relation_read(&t.relation, scopes)?;
            for j in &t.joins {
                self.relation_read(&j.relation, scopes)?;
                self.within(&j.join_operator, scopes)?;
            }
        }
        self.within(&s.distinct, scopes)?;
        self.within(&s.projection, scopes)?;
        self.within(&s.selection, scopes)?;
        self.within(&s.group_by, scopes)?;
        self.within(&s.having, scopes)?;
        self.within(&s.named_window, scopes)?;
        self.within(&s.qualify, scopes)?;
        if let Some(q) = q {
            self.within(&q.order_by, scopes)?;
            self.within(&q.limit_clause, scopes)?;
            self.within(&q.fetch, scopes)?;
        }
        let here = scopes.last().expect("the SELECT's own");
        // An untyped literal is text in the columns a query gives.
        let typed = |e: &Expr| self.typed(e, scopes).or_else(|| untyped(e).then_some(ColumnType::Text(None)));
        let mut out = Vec::new();
        for item in &s.projection {
            match item {
                SelectItem::UnnamedExpr(e) => {
                    let name = super::pipeline::default_name(e);
                    out.push((name, unregistered(e, scopes), typed(e)));
                }
                SelectItem::ExprWithAlias { expr, alias } => {
                    out.push((ident(alias), unregistered(expr, scopes), typed(expr)))
                }
                SelectItem::Wildcard(_) => {
                    for r in here {
                        let Some(c) = &r.columns else {
                            return Ok(None);
                        };
                        out.extend(r.typed_columns(c));
                    }
                }
                SelectItem::QualifiedWildcard(
                    SelectItemQualifiedWildcardKind::ObjectName(n),
                    _,
                ) => {
                    let n = crate::catalog::object_name(n);
                    let Some((r, c)) = here
                        .iter()
                        .find(|r| r.name.as_deref() == Some(n.as_str()))
                        .and_then(|r| Some((r, r.columns.as_ref()?)))
                    else {
                        return Ok(None);
                    };
                    out.extend(r.typed_columns(c));
                }
                _ => return Ok(None),
            }
        }
        Ok(Some(out))
    }

    /// A FROM's relation, laid beside those before it, its columns where the statement shows them.
    fn relation(
        &mut self,
        f: &TableFactor,
        scopes: &mut Vec<Vec<Relation>>,
        here: &mut Vec<Relation>,
    ) -> Result<()> {
        match f {
            TableFactor::Table {
                name,
                alias,
                args: None,
                ..
            } => {
                let n = crate::catalog::object_name(name);
                let with = (name.0.len() == 1)
                    .then(|| self.withs.iter().rev().find(|(w, _)| *w == n))
                    .flatten();
                let (columns, types, row) = match with {
                    Some((_, c)) => (c.clone(), Vec::new(), None),
                    None => match self.shown.as_ref().and_then(|s| s.relation(&n)) {
                        Some((c, types, row)) => {
                            let c = Some(c.into_iter().map(|c| (c, false, None)).collect());
                            (c, types, row)
                        }
                        None => (None, Vec::new(), None),
                    },
                };
                let own = n.rsplit('.').next().unwrap_or(&n).to_string();
                let columns = renamed(columns, alias.as_ref());
                here.push(Relation {
                    row: match (&row, with) {
                        (Some((_, r)), _) => Some(*r),
                        (None, Some(_)) => record_of(columns.as_ref()),
                        (None, None) => None,
                    },
                    table: row.filter(|_| alias.is_none()).map(|(k, _)| k),
                    columns,
                    name: Some(alias.as_ref().map_or(own, |a| ident(&a.name))),
                    types,
                });
            }
            TableFactor::Table {
                name,
                alias,
                args: Some(args),
                with_ordinality,
                ..
            } => {
                let n = crate::catalog::object_name(name);
                let own = n.rsplit('.').next().unwrap_or(&n).to_string();
                let over = self.typed_over(&args.args, scopes, here);
                let shown = self.shown.as_ref();
                let called = |s: &Rc<Shown>| {
                    s.called(name, &args.args, alias.as_ref(), *with_ordinality, &over)
                };
                here.push(Relation::of(
                    Some(alias.as_ref().map_or(own, |a| ident(&a.name))),
                    shown.and_then(called),
                    defined(alias.as_ref()),
                ));
            }
            TableFactor::Derived {
                lateral,
                subquery,
                alias,
                ..
            } => {
                // One not LATERAL reads none of the relations beside it.
                let beside = std::mem::take(here);
                let (seen, kept) = match lateral {
                    true => (beside, Vec::new()),
                    false => (Vec::new(), beside),
                };
                scopes.push(seen);
                // A VALUES list's name no relation in reach bears refused before its rows are read.
                let refused = match (subquery.body.as_ref(), &self.notes, self.asked) {
                    (SetExpr::Values(v), None, true) => v
                        .rows
                        .iter()
                        .flat_map(|r| r.content.iter())
                        .find_map(|e| unknown_name(e, scopes))
                        .map(|n| unknown_refused(n, scopes, &kept)),
                    _ => None,
                };
                let columns = match refused {
                    Some(e) => Err(e),
                    None => self.query(subquery, scopes),
                };
                let seen = scopes.pop().expect("pushed");
                *here = if *lateral { seen } else { kept };
                let columns = renamed(columns?, alias.as_ref());
                here.push(Relation {
                    row: record_of(columns.as_ref()),
                    ..Relation::of(alias.as_ref().map(|a| ident(&a.name)), columns, Vec::new())
                });
            }
            // A call written LATERAL.
            TableFactor::Function {
                name, args, alias, ..
            } => {
                let n = crate::catalog::object_name(name);
                let own = n.rsplit('.').next().unwrap_or(&n).to_string();
                let over = self.typed_over(args, scopes, here);
                let called = |s: &Rc<Shown>| s.called(name, args, alias.as_ref(), false, &over);
                here.push(Relation::of(
                    Some(alias.as_ref().map_or(own, |a| ident(&a.name))),
                    self.shown.as_ref().and_then(called),
                    defined(alias.as_ref()),
                ));
            }
            TableFactor::NestedJoin {
                table_with_joins, ..
            } => {
                self.relation(&table_with_joins.relation, scopes, here)?;
                for j in &table_with_joins.joins {
                    self.relation(&j.relation, scopes, here)?;
                }
            }
            TableFactor::UNNEST {
                array_exprs,
                alias,
                with_ordinality,
                with_offset: false,
                with_offset_alias: None,
            } => {
                let args: Vec<FunctionArg> = array_exprs
                    .iter()
                    .map(|e| FunctionArg::Unnamed(FunctionArgExpr::Expr(e.clone())))
                    .collect();
                let unnest =
                    sqlparser::ast::ObjectName::from(vec![sqlparser::ast::Ident::new("unnest")]);
                let over = self.typed_over(&args, scopes, here);
                let called = |s: &Rc<Shown>| {
                    s.called(&unnest, &args, alias.as_ref(), *with_ordinality, &over)
                };
                here.push(Relation::of(
                    Some(
                        alias
                            .as_ref()
                            .map_or("unnest".to_string(), |a| ident(&a.name)),
                    ),
                    self.shown.as_ref().and_then(called),
                    Vec::new(),
                ));
            }
            other => here.push(Relation::of(
                alias_of(other).map(|a| ident(&a.name)),
                None,
                Vec::new(),
            )),
        }
        Ok(())
    }

    /// A FROM relation's own expressions: a call's arguments, a nested join's conditions.
    fn relation_read(&mut self, f: &TableFactor, scopes: &mut Vec<Vec<Relation>>) -> Result<()> {
        match f {
            TableFactor::Derived { .. } => Ok(()),
            TableFactor::NestedJoin {
                table_with_joins, ..
            } => {
                self.relation_read(&table_with_joins.relation, scopes)?;
                for j in &table_with_joins.joins {
                    self.relation_read(&j.relation, scopes)?;
                    self.within(&j.join_operator, scopes)?;
                }
                Ok(())
            }
            other => self.within(other, scopes),
        }
    }

    /// Each field read in `node`, and each query inside it read in its turn.
    fn within<V: Visit>(&mut self, node: &V, scopes: &mut Vec<Vec<Relation>>) -> Result<()> {
        let mut fields = Fields {
            walk: self,
            scopes,
            depth: 0,
            refused: None,
        };
        let _ = node.visit(&mut fields);
        fields.refused.map_or(Ok(()), Err)
    }

    /// Whether a VALUES list's item makes a record of no registered type.
    fn made(&self, e: &Expr, scopes: &[Vec<Relation>]) -> bool {
        let e = bare(e);
        super::pipeline::row_parts(e).is_some()
            || matches!(e, Expr::Cast { kind: CastKind::Cast | CastKind::DoubleColon, data_type, .. } if is_record(data_type))
            || unregistered(e, scopes)
    }

    /// What a call in FROM's arguments are typed over: the columns in reach of the relations before
    /// it and of the queries around it, and each scalar subquery among them, or among the arguments
    /// of the calls ROWS FROM holds, typed by its one column; no field's notation noted there.
    fn typed_over(
        &mut self,
        args: &[FunctionArg],
        scopes: &mut Vec<Vec<Relation>>,
        here: &mut Vec<Relation>,
    ) -> Over {
        let columns = reach(here, scopes);
        let subquery = |a: &FunctionArg| match a {
            FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) => match bare(e) {
                Expr::Subquery(q) => Some(q.as_ref().clone()),
                _ => None,
            },
            _ => None,
        };
        let mut found: Vec<Query> = Vec::new();
        for a in args {
            found.extend(subquery(a));
            if let FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Function(f))) = a {
                if let sqlparser::ast::FunctionArguments::List(l) = &f.args {
                    found.extend(l.args.iter().filter_map(subquery));
                }
            }
        }
        let mut subqueries = Vec::new();
        if !found.is_empty() && self.shown.is_some() {
            let notes = self.notes.take();
            scopes.push(std::mem::take(here));
            for q in &found {
                let t = match self.query(q, scopes) {
                    Ok(Some(c)) if c.len() == 1 => c[0].2,
                    _ => None,
                };
                subqueries.push((q.to_string(), t));
            }
            *here = scopes.pop().expect("pushed");
            self.notes = notes;
        }
        Over {
            columns,
            subqueries,
        }
    }

    /// An expression's type over the columns in reach, where the catalog is shown.
    fn typed(&self, e: &Expr, scopes: &[Vec<Relation>]) -> Option<ColumnType> {
        let shown = self.shown.as_ref()?;
        let types = super::pipeline::typed_on(e, &reach(&[], scopes), shown.release).ok()?;
        types.get(&(e as *const Expr)).copied()
    }

    /// The places in a chain of accesses on `root` of the fields' notations read as calls of the
    /// function of their name on what stands before them: each naming no field of its value's
    /// type, where a routine of its name takes one argument and a call of it on that value is not
    /// refused as one no routine takes. A record of no type named stops the reading, as does a
    /// value of a type not known. On a relation's whole row, `whole`, its type is the row's; and
    /// whether the first names no field and no routine takes it.
    fn called(
        &self,
        root: &Expr,
        chain: &[AccessExpr],
        scopes: &[Vec<Relation>],
        whole: Option<&Whole>,
    ) -> (Vec<usize>, bool) {
        let Some(shown) = self.shown.as_ref() else {
            return (Vec::new(), false);
        };
        let mut over = reach(&[], scopes);
        let marked = Expr::Identifier(sqlparser::ast::Ident::new(WHOLE));
        let root = match whole {
            Some(w) => {
                over.insert(0, (None, WHOLE.to_string(), Some(w.row)));
                &marked
            }
            None => root,
        };
        let typed = |e: &Expr| -> Result<Option<ColumnType>> {
            let types = super::pipeline::typed_on(e, &over, shown.release)?;
            Ok(types.get(&(e as *const Expr)).copied())
        };
        let mut t = typed(root).ok().flatten();
        let mut calls = Vec::new();
        for (k, a) in chain.iter().enumerate() {
            let (AccessExpr::Dot(Expr::Identifier(i)), Some(ty)) = (a, t) else {
                break;
            };
            let n = ident(i);
            // A whole row's own record has the fields its relation shows.
            let first = whole.is_some() && k == 0;
            if let ColumnType::Composed(r) = ty {
                if let crate::composed::Composed::Record { name, fields } = r.def() {
                    if name == "record" && !first {
                        break;
                    }
                    if let Some(f) = fields.iter().find(|f| f.name == n) {
                        t = Some(f.ty);
                        continue;
                    }
                }
            }
            if !shown.callable(&n) {
                return (calls, first);
            }
            calls.push(k);
            match typed(&rebuilt(root.clone(), chain[..=k].to_vec(), &calls)) {
                Ok(next) => t = next,
                Err(e) if refused_as_none(&e) => {
                    calls.pop();
                    return (calls, first);
                }
                Err(_) => break,
            }
        }
        (calls, false)
    }

    /// The relation whose whole row a name stands for, `named` by its name or its schema and name,
    /// as 18.6's parser finds it: in the innermost query that has a relation of the name; where a
    /// column comes first, only where no column in reach bears the name; where a `field` of it is
    /// named, only where it is no column of that relation. None where a relation in reach shows no
    /// columns.
    fn whole(
        &self,
        named: &[String],
        field: Option<&str>,
        column_first: bool,
        scopes: &[Vec<Relation>],
    ) -> Option<Whole> {
        let all = || scopes.iter().flatten();
        if all().any(|r| r.columns.is_none()) {
            return None;
        }
        let bears = |n: &str| {
            all()
                .flat_map(|r| r.columns.iter().flatten())
                .any(|(c, _, _)| c == n)
        };
        let (name, schema) = match named {
            [n] => (n, None),
            [s, n] => (n, Some(s)),
            _ => return None,
        };
        if column_first && bears(name) {
            return None;
        }
        let r = scopes.iter().rev().find_map(|scope| {
            scope.iter().find(|r| {
                r.name.as_deref() == Some(name.as_str())
                    && schema
                        .is_none_or(|s| r.table.as_deref() == Some(format!("{s}.{name}").as_str()))
            })
        })?;
        let row = r.row?;
        let star = matches!(row, ColumnType::Composed(c)
            if matches!(c.def(), crate::composed::Composed::Record { name, .. } if name != "record"));
        if let Some(c) = field {
            let system = ["ctid", "xmin", "xmax", "cmin", "cmax", "tableoid"];
            if r.columns.iter().flatten().any(|(n, _, _)| n == c) || star && system.contains(&c) {
                return None;
            }
        }
        Some(Whole {
            name: name.clone(),
            row,
        })
    }
}

/// A relation's whole row a field's notation stands on.
struct Whole {
    /// The name the relation goes by.
    name: String,
    row: ColumnType,
}

/// The name the whole row is typed by while its notation is read.
const WHOLE: &str = " whole row";

/// A chain of accesses on a relation's whole row written with its calls, the first on the row
/// itself.
fn whole_rebuilt(w: &Whole, chain: &[AccessExpr], calls: &[usize]) -> Option<Expr> {
    let (Some(AccessExpr::Dot(Expr::Identifier(f))), Some(0)) = (chain.first(), calls.first())
    else {
        return None;
    };
    let name = sqlparser::ast::Ident::new(&w.name);
    let arg = FunctionArgExpr::QualifiedWildcard(vec![name].into());
    let first = call_named(f, vec![FunctionArg::Unnamed(arg)]);
    let rest: Vec<usize> = calls[1..].iter().map(|k| k - 1).collect();
    Some(rebuilt(first, chain[1..].to_vec(), &rest))
}

struct Fields<'w, 's> {
    walk: &'w mut Walk,
    scopes: &'s mut Vec<Vec<Relation>>,
    depth: usize,
    refused: Option<Error>,
}

impl Visitor for Fields<'_, '_> {
    type Break = ();

    fn pre_visit_query(&mut self, q: &Query) -> ControlFlow<()> {
        if self.depth == 0 {
            if let Err(e) = self.walk.query(q, self.scopes) {
                self.refused = Some(e);
                return ControlFlow::Break(());
            }
        }
        self.depth += 1;
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
        self.depth -= 1;
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, e: &Expr) -> ControlFlow<()> {
        if self.depth > 0 {
            return ControlFlow::Continue(());
        }
        if self.walk.notes.is_some() {
            let written = match e {
                Expr::CompoundFieldAccess { root, access_chain } => {
                    // A name in parentheses no column in reach bears, or a relation's star, is the
                    // relation's whole row.
                    let whole = match bare(root) {
                        Expr::Identifier(i) => {
                            self.walk.whole(&[ident(i)], None, true, self.scopes)
                        }
                        Expr::QualifiedWildcard(n, _) if n.0.len() == 1 => {
                            let n = crate::catalog::object_name(n);
                            self.walk.whole(&[n], None, false, self.scopes)
                        }
                        _ => None,
                    };
                    let (calls, unread) =
                        self.walk
                            .called(root, access_chain, self.scopes, whole.as_ref());
                    match (&whole, access_chain.first()) {
                        (Some(w), Some(AccessExpr::Dot(Expr::Identifier(f)))) if unread => {
                            let said = format!("column {}.{} does not exist", w.name, ident(f));
                            self.walk.unread.get_or_insert(Error::coded("42703", said));
                            return ControlFlow::Break(());
                        }
                        (Some(w), _) if calls.first() == Some(&0) => {
                            whole_rebuilt(w, access_chain, &calls)
                        }
                        _ if calls.is_empty() => None,
                        _ => Some(rebuilt(root.as_ref().clone(), access_chain.clone(), &calls)),
                    }
                }
                // A relation's name, or its schema's and its, before a name no column of it bears.
                Expr::CompoundIdentifier(parts) if (2..=3).contains(&parts.len()) => {
                    let names: Vec<String> = parts.iter().map(ident).collect();
                    let (field, named) = names.split_last().expect("two parts or more");
                    let whole = self.walk.whole(named, Some(field), false, self.scopes);
                    let chain = vec![AccessExpr::Dot(Expr::Identifier(
                        parts[parts.len() - 1].clone(),
                    ))];
                    whole.and_then(|w| {
                        let (calls, _) = self.walk.called(e, &chain, self.scopes, Some(&w));
                        whole_rebuilt(&w, &chain, &calls)
                    })
                }
                _ => None,
            };
            if let (Some(x), Some(notes)) = (written, self.walk.notes.as_mut()) {
                notes.push((e as *const Expr, x));
            }
            return ControlFlow::Continue(());
        }
        let row = match e {
            Expr::CompoundFieldAccess { root, access_chain }
                if matches!(access_chain.first(), Some(AccessExpr::Dot(_))) =>
            {
                Some(root.as_ref())
            }
            e => match super::image::expanded(e) {
                Some(FunctionArgExpr::Expr(x)) => Some(x),
                _ => None,
            },
        };
        if let Some(n) = row.and_then(|x| ambiguous(x, self.scopes)) {
            self.refused = Some(Error::coded(
                "42702",
                format!("column reference \"{n}\" is ambiguous"),
            ));
            return ControlFlow::Break(());
        }
        if row.is_some_and(|x| unregistered(x, self.scopes)) {
            self.refused = Some(Error::coded("42809", "record type has not been registered"));
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    }
}

/// Whether `e` names a VALUES list's record column: by its relation where it names one, else in
/// the innermost query that has a column of its name, unless a relation whose columns the
/// statement does not show stands in a query inside that one.
fn unregistered(e: &Expr, scopes: &[Vec<Relation>]) -> bool {
    let Some((q, n)) = super::pipeline::column_of(bare(e)) else {
        return false;
    };
    // A relation two of whose columns bear the name names neither.
    let found = |r: &Relation| {
        let mut bearing = r.columns.iter().flatten().filter(|(c, _, _)| *c == n);
        let first = bearing.next()?;
        Some(first.1 && bearing.next().is_none())
    };
    let mut hidden = false;
    for scope in scopes.iter().rev() {
        if let Some(q) = &q {
            if let Some(r) = scope.iter().find(|r| r.name.as_deref() == Some(q.as_str())) {
                return found(r).unwrap_or(false);
            }
            continue;
        }
        match scope
            .iter()
            .filter_map(found)
            .collect::<Vec<_>>()
            .as_slice()
        {
            [] => hidden |= scope.iter().any(|r| r.columns.is_none()),
            [made] => return *made && !hidden,
            _ => return false,
        }
    }
    false
}

/// The first column a VALUES list's item names that no relation in reach bears, by its qualifier
/// and name, every relation's columns shown: one 18.6's parse analysis refuses before any record
/// the item makes is read. An item holding a subquery, a parameter, a word standing for a value or
/// a name of more than two parts is left to its own reading.
fn unknown_name(e: &Expr, scopes: &[Vec<Relation>]) -> Option<(Option<String>, String)> {
    const WORDS: &[&str] = &[
        "default",
        "user",
        "current_user",
        "session_user",
        "current_role",
        "system_user",
        "current_catalog",
        "current_schema",
        "current_date",
        "current_time",
        "current_timestamp",
        "localtime",
        "localtimestamp",
    ];
    if scopes.iter().flatten().any(|r| r.columns.is_none()) {
        return None;
    }
    let bears = |q: Option<&str>, n: &str| {
        scopes.iter().flatten().any(|r| {
            q.is_none_or(|q| r.name.as_deref() == Some(q))
                && r.columns.iter().flatten().any(|(c, _, _)| c == n)
        })
    };
    let mut unknown = None;
    let mut left = false;
    let _ = sqlparser::ast::visit_expressions(e, |x| {
        match x {
            Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } => left = true,
            Expr::CompoundIdentifier(p) if p.len() > 2 => left = true,
            Expr::Identifier(_) | Expr::CompoundIdentifier(_) => {
                if let Some((q, n)) = super::pipeline::column_of(x) {
                    if q.is_none() && (n.starts_with('$') || WORDS.contains(&n.as_str())) {
                        left = true;
                    } else if unknown.is_none() && !bears(q.as_deref(), &n) {
                        unknown = Some((q, n));
                    }
                }
            }
            _ => {}
        }
        ControlFlow::<()>::Continue(())
    });
    unknown.filter(|_| !left)
}

/// A VALUES list's name no relation in reach bears refused in 18.6's words: a qualifier no
/// relation goes by as a FROM-clause entry missing, else the column as one that does not exist,
/// with where it stands where a relation `beside` bears it, which LATERAL would reach.
fn unknown_refused(
    (q, n): (Option<String>, String),
    scopes: &[Vec<Relation>],
    beside: &[Relation],
) -> Error {
    match q {
        Some(q) if !scopes.iter().flatten().any(|r| r.name.as_deref() == Some(q.as_str())) => {
            Error::coded("42P01", format!("missing FROM-clause entry for table \"{q}\""))
        }
        Some(q) => Error::coded("42703", format!("column {q}.{n} does not exist")),
        None => {
            let mut said = format!("column \"{n}\" does not exist");
            let found = beside
                .iter()
                .find(|r| r.columns.iter().flatten().any(|(c, _, _)| *c == n));
            if let Some(name) = found.and_then(|r| r.name.as_deref()) {
                said.push_str(&format!(
                    "\nDETAIL:  There is a column named \"{n}\" in table \"{name}\", but it cannot \
                     be referenced from this part of the query.\nHINT:  To reference that column, \
                     you must mark this subquery with LATERAL."
                ));
            }
            Error::coded("42703", said)
        }
    }
}

/// The name of a VALUES list's record column `e` names where another relation of the query that
/// first bears the name bears it too, every relation of that query's columns shown: 18.6 refuses
/// such a reference as ambiguous.
fn ambiguous(e: &Expr, scopes: &[Vec<Relation>]) -> Option<String> {
    let (None, n) = super::pipeline::column_of(bare(e))? else {
        return None;
    };
    for scope in scopes.iter().rev() {
        if scope.iter().any(|r| r.columns.is_none()) {
            return None;
        }
        let bearing: Vec<&Columns> = scope
            .iter()
            .filter_map(|r| r.columns.as_ref())
            .filter(|c| c.iter().any(|(c, _, _)| *c == n))
            .collect();
        match bearing.len() {
            0 => continue,
            1 => return None,
            _ => {
                let made = bearing.iter().flat_map(|c| c.iter()).any(|(c, m, _)| *c == n && *m);
                return made.then_some(n);
            }
        }
    }
    None
}

/// A relation's columns under its alias's names, the first ones renamed.
fn renamed(columns: Option<Columns>, alias: Option<&TableAlias>) -> Option<Columns> {
    let mut columns = columns?;
    for (c, a) in columns
        .iter_mut()
        .zip(alias.map_or(&[][..], |a| &a.columns[..]))
    {
        c.0 = ident(&a.name);
    }
    Some(columns)
}

fn alias_of(f: &TableFactor) -> Option<&TableAlias> {
    match f {
        TableFactor::Table { alias, .. }
        | TableFactor::Function { alias, .. }
        | TableFactor::UNNEST { alias, .. }
        | TableFactor::TableFunction { alias, .. }
        | TableFactor::JsonTable { alias, .. }
        | TableFactor::NestedJoin { alias, .. }
        | TableFactor::Derived { alias, .. } => alias.as_ref(),
        _ => None,
    }
}

fn is_record(t: &DataType) -> bool {
    matches!(t, DataType::Custom(n, a) if a.is_empty() && crate::catalog::object_name(n) == "record")
}

/// Whether an item is cast to a type of its own name, which a record of none cannot meet.
fn cast_to_named(e: &Expr) -> bool {
    matches!(bare(e), Expr::Cast { data_type, .. } if !is_record(data_type))
}

/// Whether an item is a quoted literal or NULL, of no type until read.
fn untyped(e: &Expr) -> bool {
    matches!(bare(e), Expr::Value(v)
        if matches!(v.value, sqlparser::ast::Value::SingleQuotedString(_) | sqlparser::ast::Value::Null))
}

fn bare(e: &Expr) -> &Expr {
    match e {
        Expr::Nested(x) => bare(x),
        e => e,
    }
}

/// A view's columns as its question names each, as 18.6 names an item of no alias, its column
/// list's over the first.
fn view_columns(query: &str, given: &[String]) -> Option<Vec<String>> {
    let parsed = sqlparser::parser::Parser::parse_sql(&crate::grammar::POSTGRES, query).ok()?;
    let [Statement::Query(q)] = parsed.as_slice() else {
        return None;
    };
    let mut body = q.body.as_ref();
    while let SetExpr::SetOperation { left, .. } = body {
        body = left;
    }
    let SetExpr::Select(s) = body else {
        return None;
    };
    let mut out = s
        .projection
        .iter()
        .map(|i| match i {
            SelectItem::UnnamedExpr(e) => Some(super::pipeline::default_name(e)),
            SelectItem::ExprWithAlias { alias, .. } => Some(ident(alias)),
            _ => None,
        })
        .collect::<Option<Vec<String>>>()?;
    for (c, g) in out.iter_mut().zip(given) {
        *c = g.clone();
    }
    Some(out)
}

/// What a call in FROM's arguments are typed over: the columns in reach, and each scalar subquery
/// among them by its text, with its one column's type where it is known.
struct Over {
    columns: Vec<TypedColumn>,
    subqueries: Vec<(String, Option<ColumnType>)>,
}

/// The columns in reach of a call in FROM, typed where their relations' types are known: those of
/// the relations before it in its FROM, then of each query around it, a name a nearer one bears
/// left out.
fn reach(here: &[Relation], scopes: &[Vec<Relation>]) -> Vec<TypedColumn> {
    let mut out: Vec<TypedColumn> = Vec::new();
    for scope in std::iter::once(here).chain(scopes.iter().rev().map(Vec::as_slice)) {
        let mut found = Vec::new();
        for r in scope {
            for (i, (c, _, typed)) in r.columns.iter().flatten().enumerate() {
                if out.iter().all(|(_, n, _)| n != c) {
                    let t = r.types.get(i).copied().flatten().or(*typed);
                    found.push((r.name.clone(), c.clone(), t));
                }
            }
        }
        out.extend(found);
    }
    out
}

/// The types a column definition list gives a call's columns; none where it gives none.
fn defined(alias: Option<&TableAlias>) -> Vec<Option<ColumnType>> {
    let given = alias.map_or(&[][..], |a| &a.columns[..]);
    match given.iter().all(|g| g.data_type.is_some()) {
        true => given
            .iter()
            .map(|g| crate::catalog::held_type(g.data_type.as_ref()?).ok())
            .collect(),
        false => Vec::new(),
    }
}

/// A record of a relation's columns, where each is typed: the type of a derived table's or a WITH
/// query's whole row.
fn record_of(columns: Option<&Columns>) -> Option<ColumnType> {
    let fields = columns?
        .iter()
        .map(|(n, _, t)| Some(crate::composed::Field::new(n, (*t)?)))
        .collect::<Option<Vec<_>>>()?;
    Some(crate::composed::type_of(
        crate::composed::Composed::Record {
            name: "record".into(),
            fields,
        },
    ))
}

/// `noted` of a query read apart from any statement, a view's as it is made, under what `catalog`
/// shows.
pub(super) fn noted_query(catalog: &Catalog, q: &Query) -> Result<Query> {
    let text = q.to_string();
    let _shown = showing(catalog, &text);
    let mut s = Statement::Query(Box::new(q.clone()));
    noted(&text, &mut s)?;
    match s {
        Statement::Query(q) => Ok(*q),
        _ => unreachable!("a query stays one"),
    }
}
