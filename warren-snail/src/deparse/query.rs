//! A query read as PostgreSQL's parser reads it (analyze.c, parse_clause.c, parse_target.c,
//! parse_relation.c, parse_agg.c, parse_cte.c): its range table, join tree, target list and
//! clauses, each name resolved where the parser resolves it, so that the query printed is the one
//! PostgreSQL prints from the tree it stored.

use super::analyze::{Analyzer, BoolOp, Context, Form, Node};
use super::cat::{self, Cat};
use crate::oids::{full, Object};
use crate::{Error, Result};
use sqlparser::ast as A;
use std::cell::RefCell;

fn not_read(what: &impl std::fmt::Display) -> Error {
    Error::new(format!("{what} is not printed as PostgreSQL prints it"))
}

/// A name the user wrote for a relation, and for its columns.
#[derive(Clone, Debug)]
pub(crate) struct Alias {
    pub name: String,
    pub cols: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum JoinKind {
    Inner,
    Left,
    Right,
    Full,
}

/// What a range table entry reads.
#[derive(Clone, Debug)]
pub(crate) enum RteKind {
    /// A table or view: its own name, its schema's OID and its columns' names; whether it was
    /// named with ONLY.
    Relation {
        name: String,
        namespace: u32,
        columns: Vec<String>,
        only: bool,
    },
    Subquery(Box<Query>),
    /// A join: each output column's expression, the left and right inputs' columns each output
    /// column comes from (from 1), and how many lead the output merged by USING.
    Join {
        vars: Vec<Node>,
        left: Vec<i16>,
        right: Vec<i16>,
        merged: usize,
    },
    Values { rows: Vec<Vec<Node>> },
    Cte { name: String },
    /// A function in FROM, or ROWS FROM's several, whether WITH ORDINALITY follows them, and
    /// whether it is LATERAL: its calls read a column of the items before it.
    Function {
        functions: Vec<RangeFunc>,
        ordinality: bool,
        lateral: bool,
    },
}

/// One function of a FROM item: its call, and the column definition list written for it, each
/// column's name, type, typmod and the collation its COLLATE names (0 where none).
#[derive(Clone, Debug)]
pub(crate) struct RangeFunc {
    pub call: Node,
    pub coldefs: Option<Vec<(String, u32, i32, u32)>>,
}

/// A range table entry: what it reads, the alias written for it, and the name and columns the
/// parser gave it (its eref).
#[derive(Clone, Debug)]
pub(crate) struct Rte {
    pub kind: RteKind,
    pub alias: Option<Alias>,
    pub ename: String,
    pub ecols: Vec<String>,
    pub in_from: bool,
    /// Whether it is a subquery written LATERAL, reading the items before it.
    pub lateral: bool,
}

/// An item of a FROM list or a join's side.
#[derive(Clone, Debug)]
pub(crate) enum Jt {
    Ref(usize),
    Join(Box<Join>),
}

#[derive(Clone, Debug)]
pub(crate) struct Join {
    pub kind: JoinKind,
    pub left: Jt,
    pub right: Jt,
    pub using: Vec<String>,
    /// A USING's alias.
    pub using_alias: Option<String>,
    pub quals: Option<Node>,
    pub alias: Option<Alias>,
    pub rtindex: usize,
}

/// A target list entry: its expression, its name, and whether it is projected.
#[derive(Clone, Debug)]
pub(crate) struct Target {
    pub expr: Node,
    pub name: Option<String>,
    pub junk: bool,
}

/// A sort or grouping item: the target's expression, its place in the target list (from 1), and
/// its order: descending where its operator is a `>`, and that operator's name where it is not the
/// type's own `<` or `>`.
#[derive(Clone, Debug)]
pub(crate) struct Sort {
    pub expr: Node,
    pub resno: usize,
    pub desc: bool,
    pub nulls_first: bool,
    pub using: Option<&'static str>,
}

/// An ORDER BY item's direction, as addTargetToSortList reads it: descending, and the operator
/// USING names where it is not the type's own `<` or `>`.
fn direction(item: &A::OrderByExpr) -> Result<(bool, Option<&'static str>)> {
    Ok(match &item.options.sort {
        None | Some(A::OrderBySort::Asc) => (false, None),
        Some(A::OrderBySort::Desc) => (true, None),
        Some(A::OrderBySort::Using(name)) => match name.0.last().and_then(|p| p.as_ident()).map(|i| i.value.as_str()) {
            Some("<") => (false, None),
            Some(">") => (true, None),
            Some("~<~") => (false, Some("~<~")),
            Some("~>~") => (true, Some("~>~")),
            _ => return Err(not_read(item)),
        },
    })
}

#[derive(Clone, Debug)]
pub(crate) enum Bound {
    UnboundedPreceding,
    UnboundedFollowing,
    CurrentRow,
    Preceding(Node),
    Following(Node),
}

#[derive(Clone, Debug)]
pub(crate) struct Frame {
    pub units: &'static str,
    pub start: Bound,
    pub end: Option<Bound>,
}

/// A window clause: its name where the WINDOW clause gave one, the window it names and copies,
/// its partition and order (the order copied from that window or not), its frame where one was
/// written.
#[derive(Clone, Debug)]
pub(crate) struct Window {
    pub name: Option<String>,
    pub refname: Option<String>,
    pub partition: Vec<Sort>,
    pub order: Vec<Sort>,
    pub copied_order: bool,
    pub frame: Option<Frame>,
}

/// A grouping set as transformGroupClause keeps it: unexpanded, each expression by its place in the
/// target list (from 1).
#[derive(Clone, Debug)]
pub(crate) enum GroupingSet {
    Empty,
    Simple(Vec<usize>),
    Rollup(Vec<GroupingSet>),
    Cube(Vec<GroupingSet>),
    Sets(Vec<GroupingSet>),
}

#[derive(Clone, Debug)]
pub(crate) enum SetOp {
    Leaf(usize),
    /// `enclosed` where the operation was written in parentheses of its own.
    Op {
        op: &'static str,
        all: bool,
        left: Box<SetOp>,
        right: Box<SetOp>,
        enclosed: bool,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct Cte {
    pub name: String,
    pub cols: Vec<String>,
    pub materialized: Option<bool>,
    pub query: Box<Query>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubKind {
    Exists,
    Any,
    All,
    Expr,
    Array,
    /// A row compared with a subquery's one row: its test's left side the row of the pairs' left
    /// sides, its operator and right type the first pair's.
    RowCompare,
}

/// A query as the parser leaves it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Query {
    pub ctes: Vec<Cte>,
    pub recursive: bool,
    pub rtable: Vec<Rte>,
    pub from: Vec<Jt>,
    pub quals: Option<Node>,
    pub targets: Vec<Target>,
    pub distinct: bool,
    /// DISTINCT ON's keys, in the order its clause keeps them: those ORDER BY begins with first.
    pub distinct_on: Vec<Sort>,
    /// Each grouping expression once.
    pub group: Vec<Sort>,
    /// The grouping sets as written, where GROUP BY holds any.
    pub grouping_sets: Vec<GroupingSet>,
    pub having: Option<Node>,
    pub windows: Vec<Window>,
    pub sort: Vec<Sort>,
    pub offset: Option<Node>,
    pub limit: Option<Node>,
    pub with_ties: bool,
    pub setop: Option<SetOp>,
    /// A write's values, each coerced to the column it is written to, and its ON CONFLICT's
    /// expressions; its RETURNING list is its targets.
    pub assigned: Vec<Node>,
    /// Whether it is a SQL function's RETURN, which prints as RETURN where a question prints SELECT.
    pub is_return: bool,
    /// A write's own parts, as its Query keeps them for ruleutils to print; none for a question.
    pub write: Option<Write>,
}

/// What a write keeps beside its range table, its WHERE and its RETURNING (`targets`): the entry
/// it writes, and each column it writes by its number with the value written to it, a VALUES
/// list's rows of several, or the SELECT an INSERT reads.
#[derive(Clone, Debug, Default)]
pub(crate) struct Write {
    /// `i`, `u` or `d`.
    pub command: char,
    /// The range table entry written, from 1.
    pub result: usize,
    /// Each column written, by its number, in the order written.
    pub columns: Vec<i16>,
    /// The value each column takes, beside it: none for DEFAULT. A SELECT's or a VALUES list's of
    /// several rows are their columns'.
    pub values: Vec<Option<Node>>,
    /// The rows of a VALUES list of several, each value beside its column, none for DEFAULT.
    pub rows: Vec<Vec<Option<Node>>>,
    /// The range table entry of the SELECT an INSERT reads, from 1.
    pub select: Option<usize>,
    /// Whether an INSERT holds ON CONFLICT.
    pub conflict: bool,
}

impl Query {
    /// The projected entries.
    pub(crate) fn output(&self) -> impl Iterator<Item = &Target> {
        self.targets.iter().filter(|t| !t.junk)
    }

    /// Each projected entry's name, type and typmod.
    pub(crate) fn columns(&self) -> Vec<(String, u32, i32)> {
        self.output()
            .map(|t| {
                (
                    t.name.clone().unwrap_or_else(|| "?column?".into()),
                    t.expr.ty(),
                    t.expr.typmod(),
                )
            })
            .collect()
    }
}

/// A column a namespace item exposes: the Var a reference to it makes.
#[derive(Clone, Debug)]
pub(crate) struct NsCol {
    pub rel: u32,
    pub attno: i16,
    pub ty: u32,
    pub typmod: i32,
    pub syn: (u32, i16),
}

/// A namespace item: a relation a name or a column reference may reach.
#[derive(Clone, Debug)]
pub(crate) struct Ns {
    pub refname: String,
    pub schema: Option<String>,
    pub rel_visible: bool,
    pub cols_visible: bool,
    pub names: Vec<String>,
    pub cols: Vec<NsCol>,
}

impl Ns {
    fn var(&self, i: usize, up: u32) -> Node {
        let k = &self.cols[i];
        Node::Var {
            attno: k.attno,
            ty: k.ty,
            typmod: k.typmod,
            rel: k.rel,
            up,
            syn: k.syn,
        }
    }

    fn column(&self, c: &str, up: u32) -> Option<Node> {
        let i = self.names.iter().position(|x| x == c)?;
        Some(self.var(i, up))
    }
}

/// A WITH query a FROM item may name, and its columns.
#[derive(Clone, Debug)]
pub(crate) struct CteDef {
    pub name: String,
    pub cols: Vec<String>,
    pub types: Vec<(u32, i32)>,
}

/// A window definition as written: its name, where the WINDOW clause gave one, and its text, which
/// two OVER clauses that share are one window.
#[derive(Clone, Debug)]
struct WinDef {
    name: Option<String>,
    spec: A::WindowSpec,
    key: String,
}

/// One query level's parse state.
pub(crate) struct Scope<'p> {
    pub parent: Option<&'p Scope<'p>>,
    pub rtable: RefCell<Vec<Rte>>,
    pub names: RefCell<Vec<Ns>>,
    pub ctes: RefCell<Vec<CteDef>>,
    windows: RefCell<Vec<WinDef>>,
    /// The FROM items read so far, which a function in FROM reads as LATERAL does.
    lateral: RefCell<Vec<Ns>>,
}

impl<'p> Scope<'p> {
    fn new(parent: Option<&'p Scope<'p>>) -> Scope<'p> {
        Scope {
            parent,
            rtable: RefCell::new(Vec::new()),
            names: RefCell::new(Vec::new()),
            ctes: RefCell::new(Vec::new()),
            windows: RefCell::new(Vec::new()),
            lateral: RefCell::new(Vec::new()),
        }
    }

    /// colNameToVar and the qualified forms: the column a reference names, at the nearest level
    /// that has it.
    pub(crate) fn column(&self, names: &[String]) -> Option<Node> {
        let mut s = Some(self);
        let mut up = 0;
        while let Some(sc) = s {
            if let Some(n) = sc.column_here(names, up) {
                return Some(n);
            }
            s = sc.parent;
            up += 1;
        }
        None
    }

    fn column_here(&self, names: &[String], up: u32) -> Option<Node> {
        let ns = self.names.borrow();
        match names {
            [c] => ns.iter().filter(|n| n.cols_visible).find_map(|n| n.column(c, up)),
            [t, c] => ns
                .iter()
                .filter(|n| n.rel_visible && n.refname == *t)
                .find_map(|n| n.column(c, up)),
            [s, t, c] => ns
                .iter()
                .filter(|n| n.rel_visible && n.refname == *t && n.schema.as_deref() == Some(s.as_str()))
                .find_map(|n| n.column(c, up)),
            _ => None,
        }
    }

    /// The whole row of the relation a name alone goes by, where no column in reach bears it, at
    /// the nearest level that has it, as transformColumnRef reads it: a Var of no column, typed
    /// by the relation's row type.
    pub(crate) fn whole_row(&self, name: &str, cat: &Cat) -> Option<Node> {
        let mut s = Some(self);
        let mut up = 0;
        while let Some(sc) = s {
            let ns = sc.names.borrow();
            if let Some(rel) = ns
                .iter()
                .filter(|n| n.rel_visible && n.refname == name)
                .find_map(|n| n.cols.first().map(|c| c.rel))
            {
                let rtable = sc.rtable.borrow();
                let RteKind::Relation { name, namespace, .. } = &rtable.get(rel as usize - 1)?.kind else {
                    return None;
                };
                let ty = cat.row_type(super::depend::relation_oid(cat, name, *namespace))?;
                return Some(Node::Var { attno: 0, ty, typmod: -1, rel, up, syn: (rel, 0) });
            }
            s = sc.parent;
            up += 1;
        }
        None
    }

    /// A WITH query by name, at the nearest level that has it.
    fn cte(&self, name: &str) -> Option<CteDef> {
        let mut s = Some(self);
        while let Some(sc) = s {
            if let Some(c) = sc.ctes.borrow().iter().find(|c| c.name == name) {
                return Some(c.clone());
            }
            s = sc.parent;
        }
        None
    }

    fn add(&self, rte: Rte) -> usize {
        let mut r = self.rtable.borrow_mut();
        r.push(rte);
        r.len()
    }

    /// The window an OVER clause names or writes: an equal one already met is the same window.
    pub(crate) fn window(&self, over: &A::WindowType) -> Result<usize> {
        let mut w = self.windows.borrow_mut();
        match over {
            A::WindowType::NamedWindow(n) => {
                let name = super::analyze::folded(n);
                w.iter()
                    .position(|d| d.name.as_deref() == Some(name.as_str()))
                    .ok_or_else(|| Error::new(format!("window \"{name}\" does not exist")))
            }
            A::WindowType::WindowSpec(spec) => {
                let key = spec.to_string();
                if let Some(i) = w.iter().position(|d| d.name.is_none() && d.key == key) {
                    return Ok(i);
                }
                w.push(WinDef {
                    name: None,
                    spec: spec.clone(),
                    key,
                });
                Ok(w.len() - 1)
            }
        }
    }
}

/// strip_implicit_coercions.
pub(crate) fn strip_implicit(n: &Node) -> &Node {
    match n {
        Node::Func {
            form: Form::Implicit,
            args,
            ..
        } => strip_implicit(&args[0]),
        Node::Relabel {
            form: Form::Implicit,
            arg,
            ..
        }
        | Node::Io {
            form: Form::Implicit,
            arg,
            ..
        }
        | Node::ArrayCoerce {
            form: Form::Implicit,
            arg,
            ..
        }
        | Node::Domain {
            form: Form::Implicit,
            arg,
            ..
        } => strip_implicit(arg),
        n => n,
    }
}

/// equal() over two expressions: a column's syntactic referent is no part of it.
pub(crate) fn same(a: &Node, b: &Node) -> bool {
    fn plain(n: &Node) -> String {
        let text = format!("{n:?}");
        // The syntactic referent prints as `syn: (r, a)`; equal() ignores it.
        let mut out = String::with_capacity(text.len());
        let mut rest = text.as_str();
        while let Some(i) = rest.find("syn: (") {
            out.push_str(&rest[..i]);
            let after = &rest[i..];
            let end = after.find(')').map_or(after.len(), |e| e + 1);
            rest = &after[end..];
        }
        out.push_str(rest);
        out
    }
    plain(a) == plain(b)
}

/// FigureColname: the name a target list entry is given, and how strongly.
pub(crate) fn figure(cat: &Cat, e: &A::Expr, node: Option<&Node>) -> (String, u8) {
    use A::Expr as E;
    let none = ("?column?".to_string(), 0);
    match e {
        E::Nested(x) => figure(cat, x, node),
        E::Identifier(i) => (super::analyze::folded(i), 2),
        E::CompoundIdentifier(parts) => parts
            .last()
            .map_or(none, |i| (super::analyze::folded(i), 2)),
        E::CompoundFieldAccess { root, access_chain } => {
            let last = access_chain.iter().rev().find_map(|a| match a {
                A::AccessExpr::Dot(E::Identifier(i)) => Some(super::analyze::folded(i)),
                _ => None,
            });
            match last {
                Some(n) => (n, 2),
                None => figure(cat, root, None),
            }
        }
        E::Function(f) => {
            let name = f
                .name
                .0
                .last()
                .and_then(|p| p.as_ident())
                .map(super::analyze::folded)
                .unwrap_or_default();
            (name, 2)
        }
        E::Cast { expr, data_type, .. } => {
            let (n, s) = figure(cat, expr, None);
            if s > 1 {
                return (n, s);
            }
            match type_word(cat, data_type) {
                Some(t) => (t, 1),
                None => (n, s),
            }
        }
        E::TypedString(t) => type_word(cat, &t.data_type).map_or(none, |w| (w, 1)),
        E::Interval(_) => ("interval".into(), 1),
        E::Case { else_result, .. } => {
            let (n, s) = else_result
                .as_deref()
                .map_or(("?column?".to_string(), 0), |x| figure(cat, x, None));
            if s <= 1 {
                ("case".into(), 1)
            } else {
                (n, s)
            }
        }
        E::Array(_) => ("array".into(), 2),
        E::Tuple(_) => ("row".into(), 2),
        E::Exists { negated: false, .. } => ("exists".into(), 2),
        E::Subquery(q) => {
            let mut name = None;
            if let Some(n) = node {
                n.walk(&mut |x| {
                    if name.is_none() {
                        if let Node::SubLink { query, .. } = x {
                            name = query.output().next().and_then(|t| t.name.clone());
                        }
                    }
                });
            }
            // Not yet analyzed: its first column's name, as its words give it.
            name.or_else(|| first_figured(cat, q)).map_or(none, |n| (n, 2))
        }
        E::Extract { .. } => ("extract".into(), 2),
        E::Substring { .. } => ("substring".into(), 2),
        E::Position { .. } => ("position".into(), 2),
        E::Overlay { .. } => ("overlay".into(), 2),
        E::AtTimeZone { .. } => ("timezone".into(), 2),
        E::Ceil { .. } => ("ceil".into(), 2),
        E::Floor { .. } => ("floor".into(), 2),
        E::Trim { trim_where, .. } => {
            use A::TrimWhereField as W;
            let n = match trim_where {
                None | Some(W::Both) => "btrim",
                Some(W::Leading) => "ltrim",
                Some(W::Trailing) => "rtrim",
            };
            (n.into(), 2)
        }
        E::Collate { expr, .. } => figure(cat, expr, node),
        _ => none,
    }
}

/// The name a question's first column takes, as its words give it: its alias, or the name its
/// expression figures; a set operation's its first arm's, a VALUES list's `column1`. None where a
/// star stands first.
fn first_figured(cat: &Cat, q: &A::Query) -> Option<String> {
    fn of(cat: &Cat, body: &A::SetExpr) -> Option<String> {
        match body {
            A::SetExpr::Select(s) => match s.projection.first()? {
                A::SelectItem::ExprWithAlias { alias, .. } => Some(super::analyze::folded(alias)),
                A::SelectItem::UnnamedExpr(e) => Some(figure(cat, e, None).0),
                _ => None,
            },
            A::SetExpr::SetOperation { left, .. } => of(cat, left),
            A::SetExpr::Values(_) => Some("column1".into()),
            A::SetExpr::Query(q) => of(cat, &q.body),
            _ => None,
        }
    }
    of(cat, &q.body)
}

/// The last name of a type as the grammar names it: its pg_type name, an array's its element's.
fn type_word(cat: &Cat, dt: &A::DataType) -> Option<String> {
    let text = dt.to_string();
    let oid = crate::regs::reg_parse(crate::regs::RegKind::Type, &text, cat.release).ok()?;
    let t = cat.ty(oid)?;
    let t = if t.typtype != 'd' && cat.element(oid) != 0 {
        cat.ty(t.elem)?
    } else {
        t
    };
    Some(t.name.clone())
}

/// Whether pg_catalog holds a relation of that name, which a name alone finds before public's.
fn catalog_relation(cat: &Cat, name: &str) -> bool {
    crate::pgcatalog::built_in("pg_class", cat.release).iter().any(|r| {
        r.get("relname").cloned().flatten().as_deref() == Some(name)
            && r.get("relnamespace").cloned().flatten().as_deref() == Some("11")
    })
}

/// A schema's OID by its name.
pub(crate) fn namespace_oid(cat: &Cat, schema: &str) -> u32 {
    match schema {
        "public" => cat.catalog.oids.public().unwrap_or(0),
        "pg_catalog" => 11,
        "information_schema" => crate::regs::reg_parse(crate::regs::RegKind::Namespace, schema, cat.release)
            .unwrap_or(0),
        s => cat
            .catalog
            .oids
            .of(&Object::Namespace(s.to_string()))
            .unwrap_or(0),
    }
}

/// A relation's columns: each name, type and typmod.
pub(crate) type Columns = Vec<(String, u32, i32)>;

/// Where a relation named after ONLY in a view's question is marked while it is analyzed: the line
/// its name's span begins on.
const ONLY_LINE: u64 = u64::MAX;

/// A file's view analyzed, and its columns as the view names them.
pub(crate) fn view_query(cat: &Cat, v: &crate::catalog::View) -> Result<(Query, Columns)> {
    let (text, only) = crate::ddl::only_read(&v.query);
    let bound = crate::grammar::bound(&text);
    let parsed = crate::read::image::parse_sql(bound.as_deref().unwrap_or(&text))?;
    let [A::Statement::Query(q)] = parsed.as_slice() else {
        return Err(Error::new(format!("the view {} is no question", v.name)));
    };
    let mut q = crate::grammar::query(q);
    let mut at = 0;
    let _ = A::visit_relations_mut(&mut q, |name| {
        if let (true, Some(A::ObjectNamePart::Identifier(i))) = (only.contains(&at), name.0.first_mut()) {
            i.span.start.line = ONLY_LINE;
        }
        at += 1;
        std::ops::ControlFlow::<()>::Continue(())
    });
    let query = analyze(cat, &q, None, true)?;
    let mut cols = query.columns();
    for (c, n) in cols.iter_mut().zip(&v.columns) {
        c.0 = n.clone();
    }
    Ok((query, cols))
}

/// A relation's columns by its name: a file's table or view.
fn relation(cat: &Cat, key: &str) -> Result<Option<Columns>> {
    if let Some(t) = cat.catalog.tables.iter().find(|t| full(&t.name) == key) {
        let cols = super::columns_of(cat, t)
            .into_iter()
            .map(|c| (c.name, c.ty, c.typmod))
            .collect();
        return Ok(Some(cols));
    }
    if let Some(v) = cat.catalog.views.iter().find(|v| full(&v.name) == key) {
        let (_, cols) = view_query(cat, v)?;
        return Ok(Some(cols));
    }
    Ok(None)
}

/// A query analyzed at a level below `parent`, its unknown-typed outputs read as text where
/// `resolve` says so (every query but a set operation's leaves).
pub(crate) fn analyze(cat: &Cat, q: &A::Query, parent: Option<&Scope>, resolve: bool) -> Result<Query> {
    let scope = Scope::new(parent);
    Builder { cat, scope: &scope }.query(q, resolve, None)
}

mod writes;

/// A statement analyzed as PostgreSQL's parse analysis reads it: a question as `analyze` reads
/// one, an INSERT, UPDATE or DELETE as transformInsertStmt, transformUpdateStmt and
/// transformDeleteStmt read them, its RETURNING list its targets.
pub(crate) fn statement(cat: &Cat, st: &A::Statement) -> Result<Query> {
    let scope = Scope::new(None);
    let b = Builder { cat, scope: &scope };
    match st {
        A::Statement::Query(q) => b.query(q, true, None),
        A::Statement::Insert(_) | A::Statement::Update(_) | A::Statement::Delete(_) => b.write(st),
        other => Err(not_read(other)),
    }
}


/// Statements read a level below a question, as transformRuleStmt reads a rule's actions under
/// its `old` and `new`: the question's level, and each statement's query.
pub(crate) fn under_level(cat: &Cat, level: &A::Query, statements: &[A::Statement]) -> Result<(Query, Vec<Query>)> {
    let scope = Scope::new(None);
    let top = Builder { cat, scope: &scope }.query(level, false, None)?;
    let mut out = Vec::new();
    for st in statements {
        let inner = Scope::new(Some(&scope));
        let b = Builder { cat, scope: &inner };
        out.push(match st {
            A::Statement::Query(q) => b.query(q, true, None)?,
            A::Statement::Insert(_) | A::Statement::Update(_) | A::Statement::Delete(_) => b.write(st)?,
            other => return Err(not_read(other)),
        });
    }
    Ok((top, out))
}

/// A recursive WITH query being read: the level it is defined at, its name and its column names.
struct Recursing<'r, 'p> {
    at: &'r Scope<'p>,
    name: String,
    cols: Vec<String>,
}

struct Builder<'b, 'c, 'a> {
    cat: &'c Cat<'a>,
    scope: &'b Scope<'b>,
}

impl<'b> Builder<'b, '_, '_> {
    fn analyzer(&self) -> Analyzer<'b, '_> {
        Analyzer {
            cat: self.cat,
            columns: Vec::new(),
            value: None,
            scope: Some(self.scope),
        }
    }

    fn query(&self, q: &A::Query, resolve: bool, rec: Option<&Recursing>) -> Result<Query> {
        if q.fetch.is_some() && q.limit_clause.is_some() {
            return Err(not_read(q));
        }
        if !q.locks.is_empty()
            || q.for_clause.is_some()
            || q.settings.is_some()
            || q.format_clause.is_some()
            || !q.pipe_operators.is_empty()
        {
            return Err(not_read(q));
        }
        // A question in parentheses takes the clauses written after it.
        if let A::SetExpr::Query(inner) = q.body.as_ref() {
            let outer_bare = q.with.is_none() && q.order_by.is_none() && q.limit_clause.is_none() && q.fetch.is_none();
            if outer_bare {
                return self.query(inner, resolve, rec);
            }
            let inner_bare = inner.with.is_none()
                && inner.order_by.is_none()
                && inner.limit_clause.is_none()
                && inner.fetch.is_none();
            if inner_bare {
                let mut merged = q.clone();
                merged.body = inner.body.clone();
                return self.query(&merged, resolve, rec);
            }
            return Err(not_read(q));
        }
        let (ctes, recursive) = match &q.with {
            Some(w) => (self.with(w)?, w.recursive),
            None => (Vec::new(), false),
        };
        let mut query = match q.body.as_ref() {
            A::SetExpr::Select(s) => self.select(s, q, resolve)?,
            A::SetExpr::SetOperation { .. } => self.setops(q, rec)?,
            A::SetExpr::Values(v) => {
                if q.order_by.is_some() || q.limit_clause.is_some() || q.fetch.is_some() {
                    return Err(not_read(q));
                }
                self.values(v)?
            }
            A::SetExpr::Insert(s) | A::SetExpr::Update(s) | A::SetExpr::Delete(s)
                if q.order_by.is_none() && q.limit_clause.is_none() && q.fetch.is_none() =>
            {
                self.write(s)?
            }
            other => return Err(not_read(other)),
        };
        query.ctes = ctes;
        query.recursive = recursive;
        Ok(query)
    }

    /// transformWithClause: each WITH query read, those before it visible to it (and itself,
    /// where it is RECURSIVE).
    fn with(&self, w: &A::With) -> Result<Vec<Cte>> {
        let mut out = Vec::new();
        for c in &w.cte_tables {
            if c.from.is_some() {
                return Err(not_read(&c.alias));
            }
            let name = super::analyze::folded(&c.alias.name);
            let cols: Vec<String> = c.alias.columns.iter().map(|x| super::analyze::folded(&x.name)).collect();
            let rec = Recursing {
                at: self.scope,
                name: name.clone(),
                cols: cols.clone(),
            };
            let sub = Scope::new(Some(self.scope));
            let b = Builder {
                cat: self.cat,
                scope: &sub,
            };
            let query = b.query(&c.query, true, w.recursive.then_some(&rec))?;
            let def = cte_def(&name, &cols, &query);
            {
                let mut ctes = self.scope.ctes.borrow_mut();
                ctes.retain(|d| d.name != name);
                ctes.push(def);
            }
            out.push(Cte {
                name,
                cols,
                materialized: c.materialized.as_ref().map(|m| matches!(m, A::CteAsMaterialized::Materialized)),
                query: Box::new(query),
            });
        }
        Ok(out)
    }

    fn select(&self, s: &A::Select, q: &A::Query, resolve: bool) -> Result<Query> {
        if s.top.is_some()
            || s.into.is_some()
            || !s.lateral_views.is_empty()
            || s.prewhere.is_some()
            || !s.connect_by.is_empty()
            || !s.cluster_by.is_empty()
            || !s.distribute_by.is_empty()
            || !s.sort_by.is_empty()
            || s.qualify.is_some()
            || s.value_table_mode.is_some()
            || s.exclude.is_some()
            || s.select_modifiers.is_some()
            || !s.optimizer_hints.is_empty()
        {
            return Err(not_read(s));
        }
        for w in &s.named_window {
            let A::NamedWindowExpr::WindowSpec(spec) = &w.1 else {
                return Err(not_read(&w.0));
            };
            let spec = spec.clone();
            self.scope.windows.borrow_mut().push(WinDef {
                name: Some(super::analyze::folded(&w.0)),
                key: spec.to_string(),
                spec,
            });
        }
        // FROM: each item's namespace in place once every item is read.
        let mut from = Vec::new();
        let mut names = Vec::new();
        self.scope.lateral.borrow_mut().clear();
        for twj in &s.from {
            let (jt, _, ns) = self.table_with_joins(twj)?;
            from.push(jt);
            self.scope.lateral.borrow_mut().extend(ns.iter().cloned());
            names.extend(ns);
        }
        *self.scope.names.borrow_mut() = names;
        let a = self.analyzer();
        let mut targets = self.targets(&s.projection)?;
        let quals = s.selection.as_ref().map(|w| a.boolean(a.expr(w)?)).transpose()?;
        let having = s.having.as_ref().map(|h| a.boolean(a.expr(h)?)).transpose()?;
        let mut sort = Vec::new();
        if let Some(o) = &q.order_by {
            let A::OrderByKind::Expressions(items) = &o.kind else {
                return Err(not_read(o));
            };
            for item in items {
                let at = self.find_target(&item.expr, &mut targets, false, false)?;
                sort.push(self.sort(&mut targets, at, item)?);
            }
        }
        let (group, grouping_sets) = match &s.group_by {
            A::GroupByExpr::Expressions(exprs, modifiers) if modifiers.is_empty() => {
                self.group_clause(exprs, &mut targets)?
            }
            other => return Err(not_read(other)),
        };
        let (distinct, distinct_on) = match &s.distinct {
            None | Some(A::Distinct::All) => (false, Vec::new()),
            Some(A::Distinct::Distinct) => {
                for t in targets.iter_mut().filter(|t| !t.junk) {
                    self.as_text(t)?;
                }
                (true, Vec::new())
            }
            Some(A::Distinct::On(keys)) => (true, self.distinct_on(keys, &mut targets, &sort)?),
        };
        let (offset, limit, with_ties) = self.limits(q)?;
        let windows = self.windows(&mut targets)?;
        // resolveTargetListUnknowns, once the rest is read: each output still unknown is text.
        if resolve {
            for t in targets.iter_mut() {
                self.as_text(t)?;
            }
        }
        Ok(Query {
            rtable: self.scope.rtable.borrow().clone(),
            from,
            quals,
            targets,
            distinct,
            distinct_on,
            group,
            grouping_sets,
            having,
            windows,
            sort,
            offset,
            limit,
            with_ties,
            ..Query::default()
        })
    }

    /// A target whose type is still unknown read as text, as addTargetToSortList and
    /// addTargetToGroupList read one, and resolveTargetListUnknowns.
    fn as_text(&self, t: &mut Target) -> Result<()> {
        if t.expr.ty() == cat::UNKNOWN {
            let n = std::mem::replace(&mut t.expr, Node::List(Vec::new()));
            t.expr = self.analyzer().coerce(n, cat::UNKNOWN, cat::TEXT, -1, Context::Implicit, Form::Implicit)?;
        }
        Ok(())
    }

    /// transformGroupClause: each grouping expression once, by its target (one added unprojected
    /// where none is equal); and where GROUP BY writes a ROLLUP, a CUBE, GROUPING SETS or `()`, its
    /// sets as written, a row in parentheses one set of its members, `()` beside others dropped, an
    /// expression written twice at the top or in one row kept once there.
    fn group_clause(&self, exprs: &[A::Expr], targets: &mut Vec<Target>) -> Result<(Vec<Sort>, Vec<GroupingSet>)> {
        let sets_written = exprs.iter().any(|e| match e {
            A::Expr::Rollup(_) | A::Expr::Cube(_) | A::Expr::GroupingSets(_) => true,
            A::Expr::Tuple(items) => items.is_empty(),
            _ => false,
        });
        let mut items = Vec::new();
        for e in exprs {
            row_members(e, &mut items);
        }
        let mut flat = Vec::new();
        let mut sets = Vec::new();
        let mut seen = Vec::new();
        for e in items {
            match e {
                A::Expr::Rollup(m) => sets.push(GroupingSet::Rollup(self.set_members(m, false, targets, &mut flat)?)),
                A::Expr::Cube(m) => sets.push(GroupingSet::Cube(self.set_members(m, false, targets, &mut flat)?)),
                A::Expr::GroupingSets(m) => sets.push(GroupingSet::Sets(self.set_members(m, true, targets, &mut flat)?)),
                e => {
                    let at = self.group_item(e, targets, &mut flat)?;
                    if !seen.contains(&at) {
                        seen.push(at);
                        if sets_written {
                            sets.push(GroupingSet::Simple(vec![at]));
                        }
                    }
                }
            }
        }
        if sets_written && sets.is_empty() {
            sets.push(GroupingSet::Empty);
        }
        Ok((flat, sets))
    }

    /// transformGroupingSet: the members of a ROLLUP, a CUBE or GROUPING SETS, each a set of its
    /// own; `()` only among GROUPING SETS'.
    fn set_members(
        &self,
        members: &[Vec<A::Expr>],
        sets: bool,
        targets: &mut Vec<Target>,
        flat: &mut Vec<Sort>,
    ) -> Result<Vec<GroupingSet>> {
        let mut out = Vec::new();
        for member in members {
            if member.is_empty() {
                if !sets {
                    return Err(not_read(&"() inside ROLLUP or CUBE"));
                }
                out.push(GroupingSet::Empty);
                continue;
            }
            let mut exprs = Vec::new();
            for e in member {
                row_members(e, &mut exprs);
            }
            let mut places = Vec::new();
            for e in exprs {
                let at = self.group_item(e, targets, flat)?;
                if !places.contains(&at) {
                    places.push(at);
                }
            }
            out.push(GroupingSet::Simple(places));
        }
        Ok(out)
    }

    /// transformGroupClauseExpr: a grouping expression's place in the target list (from 1), the
    /// expression kept once among the grouping expressions.
    fn group_item(&self, e: &A::Expr, targets: &mut Vec<Target>, flat: &mut Vec<Sort>) -> Result<usize> {
        let at = self.find_target(e, targets, true, false)?;
        self.as_text(&mut targets[at])?;
        if !flat.iter().any(|g| g.resno == at + 1) {
            flat.push(Sort {
                expr: targets[at].expr.clone(),
                resno: at + 1,
                desc: false,
                nulls_first: false,
                using: None,
            });
        }
        Ok(at + 1)
    }

    /// transformDistinctOnClause: each key's target (one added unprojected where none is equal),
    /// kept in ORDER BY's order and sort where ORDER BY begins with it, then the rest as written;
    /// refused where a key would follow an ORDER BY item that is none of them.
    fn distinct_on(&self, keys: &[A::Expr], targets: &mut Vec<Target>, sort: &[Sort]) -> Result<Vec<Sort>> {
        let mut places = Vec::new();
        for k in keys {
            places.push(self.find_target(k, targets, false, false)? + 1);
        }
        let unmatched = || Error::new("SELECT DISTINCT ON expressions must match initial ORDER BY expressions");
        let mut out: Vec<Sort> = Vec::new();
        let mut skipped = false;
        for s in sort {
            if !places.contains(&s.resno) {
                skipped = true;
            } else if skipped {
                return Err(unmatched());
            } else {
                out.push(s.clone());
            }
        }
        for &resno in &places {
            if out.iter().any(|s| s.resno == resno) {
                continue;
            }
            if skipped {
                return Err(unmatched());
            }
            self.as_text(&mut targets[resno - 1])?;
            out.push(Sort {
                expr: targets[resno - 1].expr.clone(),
                resno,
                desc: false,
                nulls_first: false,
                using: None,
            });
        }
        Ok(out)
    }

    fn sort(&self, targets: &mut [Target], at: usize, item: &A::OrderByExpr) -> Result<Sort> {
        if item.with_fill.is_some() {
            return Err(not_read(item));
        }
        self.as_text(&mut targets[at])?;
        // Its ordering found as the item is read, before the next item is (addTargetToSortList).
        let ty = self.cat.base(targets[at].expr.ty());
        if super::defs::default_btree_opclass(self.cat, ty) == 0 {
            return Err(Error::new(format!(
                "could not identify an ordering operator for type {}\nHINT:  Use an explicit \
                 ordering operator or modify the query.",
                self.cat.ty(ty).map_or("?", |t| t.name.as_str())
            )));
        }
        let (desc, using) = direction(item)?;
        Ok(Sort {
            expr: targets[at].expr.clone(),
            resno: at + 1,
            desc,
            nulls_first: item.options.nulls_first.unwrap_or(desc),
            using,
        })
    }

    /// findTargetlistEntrySQL92 and SQL99: the target an ORDER BY or GROUP BY item names, one
    /// added unprojected where none is equal.
    fn find_target(&self, e: &A::Expr, targets: &mut Vec<Target>, group_by: bool, sql99: bool) -> Result<usize> {
        if !sql99 {
            if let A::Expr::Identifier(i) = e {
                let name = super::analyze::folded(i);
                let from_column = group_by && self.scope.column_here(std::slice::from_ref(&name), 0).is_some();
                if !from_column {
                    if let Some(at) = targets
                        .iter()
                        .position(|t| !t.junk && t.name.as_deref() == Some(name.as_str()))
                    {
                        return Ok(at);
                    }
                }
            }
            if let A::Expr::Value(v) = e {
                if let sqlparser::ast::Value::Number(n, _) = &v.value {
                    let pos: usize = n
                        .parse()
                        .map_err(|_| Error::new(format!("non-integer constant in ORDER BY: {n}")))?;
                    let at = targets
                        .iter()
                        .enumerate()
                        .filter(|(_, t)| !t.junk)
                        .nth(pos.wrapping_sub(1))
                        .map(|(i, _)| i)
                        .ok_or_else(|| Error::new(format!("position {pos} is not in select list")))?;
                    return Ok(at);
                }
            }
        }
        let n = self.analyzer().expr(e)?;
        if let Some(at) = targets.iter().position(|t| same(strip_implicit(&t.expr), &n)) {
            return Ok(at);
        }
        targets.push(Target {
            expr: n,
            name: None,
            junk: true,
        });
        Ok(targets.len() - 1)
    }

    /// transformLimitClause: each bound coerced to bigint, as coerce_to_specific_type refuses a
    /// type of no path.
    fn limits(&self, q: &A::Query) -> Result<(Option<Node>, Option<Node>, bool)> {
        let a = self.analyzer();
        let bigint_of = |e: &A::Expr, what: &str| -> Result<Node> {
            let n = a.expr(e)?;
            let from = n.ty();
            if !a.can_coerce_all(&[from], &[cat::INT8], Context::Assignment) {
                return Err(Error::new(format!(
                    "argument of {what} must be type bigint, not type {}",
                    a.type_name(from)
                )));
            }
            a.coerce_to_target(n, cat::INT8, -1, Context::Assignment, Form::Implicit)
        };
        let bigint = |e: &A::Expr| bigint_of(e, "LIMIT");
        let (mut offset, mut limit, mut ties) = (None, None, false);
        match &q.limit_clause {
            None => {}
            Some(A::LimitClause::LimitOffset {
                limit: l,
                offset: o,
                limit_by,
            }) if limit_by.is_empty() => {
                limit = l.as_ref().map(&bigint).transpose()?;
                offset = o
                    .as_ref()
                    .map(|o| bigint_of(&o.value, "OFFSET"))
                    .transpose()?;
            }
            Some(other) => return Err(not_read(other)),
        }
        if let Some(f) = &q.fetch {
            if f.percent {
                return Err(not_read(f));
            }
            let one = A::Expr::Value(sqlparser::ast::Value::Number("1".into(), false).into());
            limit = Some(bigint(f.quantity.as_ref().unwrap_or(&one))?);
            ties = f.with_ties;
        }
        Ok((offset, limit, ties))
    }

    /// transformWindowDefinitions: each window met, its partition and order read as expressions; one
    /// naming a window met before it takes that one's partition, and its order where it writes none.
    fn windows(&self, targets: &mut Vec<Target>) -> Result<Vec<Window>> {
        let defs = self.scope.windows.borrow().clone();
        let mut out: Vec<Window> = Vec::new();
        for d in defs {
            let refname = d.spec.window_name.as_ref().map(super::analyze::folded);
            let referred = match &refname {
                Some(r) => Some(
                    out.iter()
                        .find(|w| w.name.as_deref() == Some(r.as_str()))
                        .cloned()
                        .ok_or_else(|| Error::new(format!("window \"{r}\" does not exist")))?,
                ),
                None => None,
            };
            let mut partition = Vec::new();
            for e in &d.spec.partition_by {
                let at = self.find_target(e, targets, false, true)?;
                self.as_text(&mut targets[at])?;
                partition.push(Sort {
                    expr: targets[at].expr.clone(),
                    resno: at + 1,
                    desc: false,
                    nulls_first: false,
                    using: None,
                });
            }
            let mut order = Vec::new();
            for item in &d.spec.order_by {
                let at = self.find_target(&item.expr, targets, false, true)?;
                order.push(self.sort(targets, at, item)?);
            }
            let mut copied_order = false;
            if let (Some(r), Some(w)) = (&refname, &referred) {
                if !partition.is_empty() {
                    return Err(Error::new(format!(
                        "cannot override PARTITION BY clause of window \"{r}\""
                    )));
                }
                partition = w.partition.clone();
                if !order.is_empty() && !w.order.is_empty() {
                    return Err(Error::new(format!(
                        "cannot override ORDER BY clause of window \"{r}\""
                    )));
                }
                if order.is_empty() {
                    order = w.order.clone();
                    copied_order = true;
                }
                if w.frame.is_some() {
                    return Err(Error::new(format!(
                        "cannot copy window \"{r}\" because it has a frame clause{}",
                        match d.name {
                            Some(_) => "",
                            None => "\nHINT:  Omit the parentheses in this OVER clause.",
                        }
                    )));
                }
            }
            let frame = d.spec.window_frame.as_ref().map(|f| self.frame(f, &order)).transpose()?;
            out.push(Window {
                name: d.name.clone(),
                refname,
                partition,
                order,
                copied_order,
                frame,
            });
        }
        Ok(out)
    }

    /// transformFrameOffset: a ROWS or GROUPS offset a bigint; a RANGE offset the type of the
    /// in_range function its window's one sort key and it choose.
    fn frame(&self, f: &A::WindowFrame, order: &[Sort]) -> Result<Frame> {
        let units = match f.units {
            A::WindowFrameUnits::Rows => "ROWS",
            A::WindowFrameUnits::Range => "RANGE",
            A::WindowFrameUnits::Groups => "GROUPS",
        };
        let a = self.analyzer();
        let bound = |b: &A::WindowFrameBound| -> Result<Bound> {
            let offset = |e: &A::Expr| -> Result<Node> {
                let n = a.expr(e)?;
                if units != "RANGE" {
                    if !a.can_coerce_all(&[n.ty()], &[cat::INT8], Context::Assignment) {
                        return Err(Error::new(format!(
                            "argument of {units} must be type bigint, not type {}",
                            a.type_name(n.ty())
                        )));
                    }
                    return a.coerce_to_target(n, cat::INT8, -1, Context::Assignment, Form::Implicit);
                }
                let [key] = order else {
                    return Err(Error::new(
                        "RANGE with offset PRECEDING/FOLLOWING mode requires exactly one ORDER BY column",
                    ));
                };
                let given = n.ty();
                let family = match key.using {
                    Some(_) => None,
                    None => super::defs::default_btree_family(self.cat, key.expr.ty()),
                };
                let column = family.map_or(key.expr.ty(), |(_, t)| t);
                let rights = family.map_or_else(Vec::new, |(f, t)| super::defs::in_range_types(self.cat, f, t));
                if rights.is_empty() {
                    return Err(Error::new(format!(
                        "RANGE with offset PRECEDING/FOLLOWING is not supported for column type {}",
                        a.type_name(column)
                    )));
                }
                let preferred = if given == cat::UNKNOWN { column } else { given };
                let (mut chosen, mut matched) = (None, 0);
                for r in rights {
                    if !a.can_coerce_all(&[given], &[r], Context::Implicit) {
                        continue;
                    }
                    matched += 1;
                    if chosen != Some(preferred) {
                        chosen = Some(r);
                    }
                }
                let Some(to) = chosen else {
                    return Err(Error::new(format!(
                        "RANGE with offset PRECEDING/FOLLOWING is not supported for column type {} and \
                         offset type {}\nHINT:  Cast the offset value to an appropriate type.",
                        a.type_name(column),
                        a.type_name(given)
                    )));
                };
                if matched != 1 && to != preferred {
                    return Err(Error::new(format!(
                        "RANGE with offset PRECEDING/FOLLOWING has multiple interpretations for column \
                         type {} and offset type {}\nHINT:  Cast the offset value to the exact intended \
                         type.",
                        a.type_name(column),
                        a.type_name(given)
                    )));
                }
                a.coerce_to_target(n, to, -1, Context::Assignment, Form::Implicit)
            };
            Ok(match b {
                A::WindowFrameBound::CurrentRow => Bound::CurrentRow,
                A::WindowFrameBound::Preceding(None) => Bound::UnboundedPreceding,
                A::WindowFrameBound::Following(None) => Bound::UnboundedFollowing,
                A::WindowFrameBound::Preceding(Some(e)) => Bound::Preceding(offset(e)?),
                A::WindowFrameBound::Following(Some(e)) => Bound::Following(offset(e)?),
            })
        };
        Ok(Frame {
            units,
            start: bound(&f.start_bound)?,
            end: f.end_bound.as_ref().map(bound).transpose()?,
        })
    }

    /// transformTargetList: each item, a star expanded into the columns it reaches.
    fn targets(&self, items: &[A::SelectItem]) -> Result<Vec<Target>> {
        let a = self.analyzer();
        let mut out = Vec::new();
        for item in items {
            match item {
                A::SelectItem::UnnamedExpr(e) => {
                    let n = a.expr(e)?;
                    let (name, _) = figure(self.cat, e, Some(&n));
                    out.push(Target {
                        expr: n,
                        name: Some(name),
                        junk: false,
                    });
                }
                A::SelectItem::ExprWithAlias { expr, alias } => {
                    let n = a.expr(expr)?;
                    out.push(Target {
                        expr: n,
                        name: Some(super::analyze::folded(alias)),
                        junk: false,
                    });
                }
                A::SelectItem::Wildcard(opts) => {
                    plain_star(opts)?;
                    for ns in self.scope.names.borrow().iter().filter(|n| n.cols_visible) {
                        expand(ns, &mut out);
                    }
                }
                A::SelectItem::QualifiedWildcard(A::SelectItemQualifiedWildcardKind::ObjectName(o), opts) => {
                    plain_star(opts)?;
                    let parts: Vec<String> = o.0.iter().filter_map(|p| p.as_ident().map(super::analyze::folded)).collect();
                    let names = self.scope.names.borrow();
                    let ns = match parts.as_slice() {
                        [t] => names.iter().find(|n| n.rel_visible && n.refname == *t),
                        [s, t] => names
                            .iter()
                            .find(|n| n.rel_visible && n.refname == *t && n.schema.as_deref() == Some(s.as_str())),
                        _ => None,
                    }
                    .ok_or_else(|| Error::new(format!("missing FROM-clause entry for table \"{o}\"")))?;
                    expand(ns, &mut out);
                }
                other => return Err(not_read(other)),
            }
        }
        Ok(out)
    }

    fn table_with_joins(&self, twj: &A::TableWithJoins) -> Result<(Jt, Ns, Vec<Ns>)> {
        let (mut jt, mut top, mut ns) = self.range_item(&twj.relation)?;
        for j in &twj.joins {
            if j.global {
                return Err(not_read(&j.relation));
            }
            // The right side's functions read the left's items.
            let seen = self.scope.lateral.borrow().len();
            self.scope.lateral.borrow_mut().extend(ns.iter().cloned());
            let right = self.range_item(&j.relation);
            self.scope.lateral.borrow_mut().truncate(seen);
            let (rjt, rtop, rns) = right?;
            (jt, top, ns) = self.join(jt, top, ns, rjt, rtop, rns, &j.join_operator)?;
        }
        Ok((jt, top, ns))
    }

    /// transformFromClauseItem.
    fn range_item(&self, t: &A::TableFactor) -> Result<(Jt, Ns, Vec<Ns>)> {
        match t {
            A::TableFactor::Table {
                name,
                alias,
                args: None,
                with_hints,
                version: None,
                with_ordinality: false,
                partitions,
                json_path: None,
                sample: None,
                index_hints,
            } if with_hints.is_empty() && partitions.is_empty() && index_hints.is_empty() => {
                let alias = alias.as_ref().map(table_alias).transpose()?;
                self.relation_item(name, alias, true)
            }
            A::TableFactor::Table {
                name,
                alias,
                args: Some(args),
                with_hints,
                version: None,
                with_ordinality,
                partitions,
                json_path: None,
                sample: None,
                index_hints,
            } if args.settings.is_none()
                && with_hints.is_empty()
                && partitions.is_empty()
                && index_hints.is_empty() =>
            {
                self.function_item(name, &args.args, alias.as_ref(), *with_ordinality)
            }
            A::TableFactor::Derived {
                lateral,
                subquery,
                alias,
                sample: None,
            } => {
                let alias = alias.as_ref().map(table_alias).transpose()?;
                // A LATERAL one reads the items before it, as a function in FROM does.
                let sub = match lateral {
                    false => analyze(self.cat, subquery, Some(self.scope), true)?,
                    true => {
                        let before = self.scope.lateral.borrow().clone();
                        let before = std::mem::replace(&mut *self.scope.names.borrow_mut(), before);
                        let sub = analyze(self.cat, subquery, Some(self.scope), true);
                        *self.scope.names.borrow_mut() = before;
                        sub?
                    }
                };
                let cols = sub.columns();
                let names = renamed(cols.iter().map(|c| c.0.clone()).collect(), alias.as_ref());
                let ename = alias.as_ref().map_or_else(|| "unnamed_subquery".to_string(), |a| a.name.clone());
                let rtindex = self.scope.add(Rte {
                    kind: RteKind::Subquery(Box::new(sub)),
                    alias: alias.clone(),
                    ename: ename.clone(),
                    ecols: names.clone(),
                    in_from: true,
                    lateral: *lateral,
                });
                let ns = Ns {
                    refname: ename,
                    schema: None,
                    rel_visible: alias.is_some(),
                    cols_visible: true,
                    names,
                    cols: plain_cols(rtindex, &cols),
                };
                Ok((Jt::Ref(rtindex), ns.clone(), vec![ns]))
            }
            A::TableFactor::NestedJoin {
                table_with_joins,
                alias,
            } => {
                let (jt, top, ns) = self.table_with_joins(table_with_joins)?;
                let Some(alias) = alias else {
                    return Ok((jt, top, ns));
                };
                let Jt::Join(mut j) = jt else {
                    return Err(not_read(t));
                };
                let alias = table_alias(alias)?;
                let names = renamed(top.names.clone(), Some(&alias));
                {
                    let mut rt = self.scope.rtable.borrow_mut();
                    let rte = &mut rt[j.rtindex - 1];
                    rte.alias = Some(alias.clone());
                    rte.ename = alias.name.clone();
                    rte.ecols = names.clone();
                }
                let cols = top
                    .cols
                    .iter()
                    .enumerate()
                    .map(|(k, c)| NsCol {
                        syn: (j.rtindex as u32, k as i16 + 1),
                        ..c.clone()
                    })
                    .collect();
                j.alias = Some(alias.clone());
                let ns = Ns {
                    refname: alias.name,
                    schema: None,
                    rel_visible: true,
                    cols_visible: true,
                    names,
                    cols,
                };
                Ok((Jt::Join(j), ns.clone(), vec![ns]))
            }
            other => Err(not_read(other)),
        }
    }

    /// transformRangeFunction and addRangeTableEntryForFunction: a function in FROM, or ROWS FROM's
    /// several as `spelled` writes them, each with the column definition list written for it, a
    /// list beside the item its lone function's; an unnest of several arrays inside ROWS FROM an
    /// unnest of each. Each function's columns: its list's, or one of its type, named by the alias
    /// where it is the item's only function, else by the function; then the ordinality.
    fn function_item(
        &self,
        name: &A::ObjectName,
        args: &[A::FunctionArg],
        alias: Option<&A::TableAlias>,
        ordinality: bool,
    ) -> Result<(Jt, Ns, Vec<Ns>)> {
        use crate::read::spelled::{column_marks, ROWS_FROM, ROWS_MARK};
        let call_of = |name: &A::ObjectName, args: Vec<A::FunctionArg>| {
            A::Expr::Function(A::Function {
                name: name.clone(),
                uses_odbc_syntax: false,
                parameters: A::FunctionArguments::None,
                args: A::FunctionArguments::List(A::FunctionArgumentList {
                    duplicate_treatment: None,
                    args,
                    clauses: Vec::new(),
                }),
                filter: None,
                null_treatment: None,
                over: None,
                within_group: Vec::new(),
            })
        };
        // Each call, and the list written for it: each column by its name and its type.
        type Listed = Option<Vec<(String, A::DataType)>>;
        let mut calls: Vec<(A::Expr, Listed)> = Vec::new();
        if crate::catalog::object_name(name) == ROWS_FROM {
            for a in args {
                match a {
                    A::FunctionArg::Unnamed(A::FunctionArgExpr::Expr(e @ A::Expr::Function(_))) => {
                        calls.push((e.clone(), None))
                    }
                    A::FunctionArg::ExprNamed {
                        name: A::Expr::Identifier(n),
                        arg: A::FunctionArgExpr::Expr(A::Expr::Cast { data_type, .. }),
                        ..
                    }
                    | A::FunctionArg::Named {
                        name: n,
                        arg: A::FunctionArgExpr::Expr(A::Expr::Cast { data_type, .. }),
                        ..
                    } => {
                        let last = calls.last_mut().ok_or_else(|| not_read(a))?;
                        let column = (super::analyze::folded(n), data_type.clone());
                        last.1.get_or_insert_with(Vec::new).push(column);
                    }
                    other => return Err(not_read(other)),
                }
            }
            let mut each = Vec::with_capacity(calls.len());
            for (call, listed) in calls {
                let arrays = match (&call, &listed) {
                    (A::Expr::Function(f), None)
                        if f.name.0.len() == 1 && crate::catalog::object_name(&f.name) == "unnest" =>
                    {
                        match &f.args {
                            A::FunctionArguments::List(l) if l.args.len() > 1 => Some(l.args.clone()),
                            _ => None,
                        }
                    }
                    _ => None,
                };
                match arrays {
                    Some(arrays) => {
                        let unnest = A::ObjectName::from(vec![
                            A::Ident::new("pg_catalog"),
                            A::Ident::new("unnest"),
                        ]);
                        each.extend(arrays.into_iter().map(|a| (call_of(&unnest, vec![a]), None)));
                    }
                    None => each.push((call, listed)),
                }
            }
            calls = each;
        } else {
            calls.push((call_of(name, args.to_vec()), None));
        }
        // A list beside the item, its alias's typed columns, its lone function's; an alias that
        // names nothing stands where none is written.
        let mut written = alias.cloned();
        if let Some(a) = written.as_mut() {
            if a.columns.iter().any(|c| c.data_type.is_some()) {
                let listed = std::mem::take(&mut a.columns)
                    .into_iter()
                    .map(|c| {
                        let name = super::analyze::folded(&c.name);
                        c.data_type.map(|t| (name, t)).ok_or_else(|| not_read(a))
                    })
                    .collect::<Result<Vec<_>>>()?;
                match calls.as_mut_slice() {
                    [(_, l @ None)] => *l = Some(listed),
                    _ => return Err(not_read(a)),
                }
            }
        }
        let written = written.filter(|a| a.name.value != ROWS_MARK.to_string());
        let alias = written.as_ref().map(table_alias).transpose()?;
        let a = self.analyzer();
        // Each call reads the items before it, as LATERAL does.
        let before = self.scope.lateral.borrow().clone();
        let before = std::mem::replace(&mut *self.scope.names.borrow_mut(), before);
        let nodes = calls.iter().map(|(c, _)| a.expr(c)).collect::<Result<Vec<Node>>>();
        *self.scope.names.borrow_mut() = before;
        let lone = calls.len() == 1;
        let mut functions = Vec::with_capacity(calls.len());
        let mut cols: Vec<(String, u32, i32)> = Vec::new();
        let mut first = None;
        for ((call, listed), node) in calls.into_iter().zip(nodes?) {
            let named = match &call {
                A::Expr::Function(f) => f
                    .name
                    .0
                    .last()
                    .and_then(|p| p.as_ident())
                    .map(super::analyze::folded)
                    .unwrap_or_default(),
                _ => String::new(),
            };
            first.get_or_insert_with(|| named.clone());
            let coldefs = match listed {
                Some(listed) => {
                    let mut defs = Vec::with_capacity(listed.len());
                    for (written, dt) in listed {
                        let (name, setof, collation) = column_marks(&written);
                        if setof {
                            return Err(not_read(&written));
                        }
                        let (ty, typmod) = a.data_type(&dt)?;
                        let coll = match collation {
                            Some(c) => {
                                let quoted: Vec<String> = c
                                    .split('.')
                                    .map(|p| format!("\"{}\"", p.replace('"', "\"\"")))
                                    .collect();
                                crate::regs::reg_parse(
                                    crate::regs::RegKind::Collation,
                                    &quoted.join("."),
                                    self.cat.release,
                                )?
                            }
                            None => 0,
                        };
                        defs.push((name.to_string(), ty, typmod, coll));
                    }
                    Some(defs)
                }
                None => None,
            };
            match &coldefs {
                Some(defs) => cols.extend(defs.iter().map(|(n, t, m, _)| (n.clone(), *t, *m))),
                // A record's columns of its OUT parameters or its type are not read here.
                None if node.ty() == cat::RECORD || self.cat.complex(node.ty()) => {
                    return Err(not_read(&call))
                }
                None => {
                    let column = match (&alias, lone) {
                        (Some(al), true) => al.name.clone(),
                        _ => named,
                    };
                    cols.push((column, node.ty(), node.typmod()));
                }
            }
            functions.push(RangeFunc {
                call: node,
                coldefs,
            });
        }
        if ordinality {
            cols.push(("ordinality".into(), cat::INT8, -1));
        }
        let names = renamed(cols.iter().map(|c| c.0.clone()).collect(), alias.as_ref());
        let ename = alias
            .as_ref()
            .map_or_else(|| first.unwrap_or_default(), |a| a.name.clone());
        let mut lateral = false;
        for f in &functions {
            f.call.walk(&mut |n| lateral |= matches!(n, Node::Var { up: 0, .. }));
        }
        let rtindex = self.scope.add(Rte {
            kind: RteKind::Function {
                functions,
                ordinality,
                lateral,
            },
            alias,
            ename: ename.clone(),
            ecols: names.clone(),
            in_from: true,
            lateral: false,
        });
        let ns = Ns {
            refname: ename,
            schema: None,
            rel_visible: true,
            cols_visible: true,
            names,
            cols: plain_cols(rtindex, &cols),
        };
        Ok((Jt::Ref(rtindex), ns.clone(), vec![ns]))
    }

    /// A relation a FROM item names, a WITH query's where `ctes` lets one be: its range table
    /// entry, and its namespace item.
    fn relation_item(&self, name: &A::ObjectName, alias: Option<Alias>, ctes: bool) -> Result<(Jt, Ns, Vec<Ns>)> {
        let parts: Vec<String> = name.0.iter().filter_map(|p| p.as_ident().map(super::analyze::folded)).collect();
        if let [n] = parts.as_slice() {
            if let Some(def) = self.scope.cte(n).filter(|_| ctes) {
                return Ok(self.cte_item(def, alias));
            }
        }
        let (schema, rel) = match parts.as_slice() {
            // A name no schema qualifies is the file's relation the search path finds.
            [n] => match self.cat.catalog.relation_key(n).map(|k| full(&k)) {
                Some(key) => match key.split_once('.') {
                    Some((s, r)) => (s.to_string(), r.to_string()),
                    None => ("public".to_string(), key),
                },
                None => ("public".to_string(), n.clone()),
            },
            [s, n] => (s.clone(), n.clone()),
            _ => return Err(not_read(name)),
        };
        if schema == "public" && parts.len() == 1 && catalog_relation(self.cat, &rel) {
            return Err(not_read(name));
        }
        let key = format!("{schema}.{rel}");
        let cols = relation(self.cat, &key)?
            .ok_or_else(|| Error::new(format!("relation \"{name}\" does not exist")))?;
        let names = renamed(cols.iter().map(|c| c.0.clone()).collect(), alias.as_ref());
        let ename = alias.as_ref().map_or_else(|| rel.clone(), |a| a.name.clone());
        let rtindex = self.scope.add(Rte {
            kind: RteKind::Relation {
                name: rel,
                namespace: namespace_oid(self.cat, &schema),
                columns: cols.iter().map(|c| c.0.clone()).collect(),
                only: matches!(name.0.first(), Some(A::ObjectNamePart::Identifier(i)) if i.span.start.line == ONLY_LINE),
            },
            alias: alias.clone(),
            ename: ename.clone(),
            ecols: names.clone(),
            in_from: true,
            lateral: false,
        });
        let ns = Ns {
            refname: ename,
            schema: alias.is_none().then_some(schema),
            rel_visible: true,
            cols_visible: true,
            names,
            cols: plain_cols(rtindex, &cols),
        };
        Ok((Jt::Ref(rtindex), ns.clone(), vec![ns]))
    }

    fn cte_item(&self, def: CteDef, alias: Option<Alias>) -> (Jt, Ns, Vec<Ns>) {
        let names = renamed(def.cols.clone(), alias.as_ref());
        let ename = alias.as_ref().map_or_else(|| def.name.clone(), |a| a.name.clone());
        let rtindex = self.scope.add(Rte {
            kind: RteKind::Cte { name: def.name.clone() },
            alias,
            ename: ename.clone(),
            ecols: names.clone(),
            in_from: true,
            lateral: false,
        });
        let cols: Vec<(String, u32, i32)> = def
            .cols
            .iter()
            .zip(&def.types)
            .map(|(n, (t, m))| (n.clone(), *t, *m))
            .collect();
        let ns = Ns {
            refname: ename,
            schema: None,
            rel_visible: true,
            cols_visible: true,
            names,
            cols: plain_cols(rtindex, &cols),
        };
        (Jt::Ref(rtindex), ns.clone(), vec![ns])
    }

    /// A join of two FROM items, its columns those merged by USING first, then the left's, then
    /// the right's (transformFromClauseItem's JoinExpr).
    #[allow(clippy::too_many_arguments)]
    fn join(&self, l: Jt, lt: Ns, lns: Vec<Ns>, r: Jt, rt: Ns, rns: Vec<Ns>, op: &A::JoinOperator) -> Result<(Jt, Ns, Vec<Ns>)> {
        use A::JoinOperator as O;
        let (kind, c) = match op {
            O::Join(c) | O::Inner(c) => (JoinKind::Inner, c),
            O::Left(c) | O::LeftOuter(c) => (JoinKind::Left, c),
            O::Right(c) | O::RightOuter(c) => (JoinKind::Right, c),
            O::FullOuter(c) => (JoinKind::Full, c),
            O::CrossJoin(c) => (JoinKind::Inner, c),
            _ => return Err(Error::new("a join of that kind is not printed as PostgreSQL prints it")),
        };
        let (using, using_alias): (Vec<String>, Option<String>) = match c {
            A::JoinConstraint::Using(cols) => crate::read::spelled::using_list(cols),
            A::JoinConstraint::Natural => (lt.names.iter().filter(|n| rt.names.contains(n)).cloned().collect(), None),
            _ => (Vec::new(), None),
        };
        let a = self.analyzer();
        let rtindex = self.scope.rtable.borrow().len() + 1;
        let (mut names, mut cols, mut vars, mut lcols, mut rcols) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let (mut lused, mut rused) = (Vec::new(), Vec::new());
        for (k, u) in using.iter().enumerate() {
            let li = lt
                .names
                .iter()
                .position(|n| n == u)
                .ok_or_else(|| Error::new(format!("column \"{u}\" specified in USING clause does not exist in left table")))?;
            let ri = rt
                .names
                .iter()
                .position(|n| n == u)
                .ok_or_else(|| Error::new(format!("column \"{u}\" specified in USING clause does not exist in right table")))?;
            lused.push(li);
            rused.push(ri);
            let (lv, rv) = (lt.var(li, 0), rt.var(ri, 0));
            let (res, which) = merged(&a, kind, lv, rv)?;
            let col = match which {
                Side::Left => lt.cols[li].clone(),
                Side::Right => rt.cols[ri].clone(),
                Side::Neither => NsCol {
                    rel: rtindex as u32,
                    attno: k as i16 + 1,
                    ty: res.ty(),
                    typmod: res.typmod(),
                    syn: (rtindex as u32, k as i16 + 1),
                },
            };
            names.push(u.clone());
            cols.push(col);
            vars.push(res);
            lcols.push(li as i16 + 1);
            rcols.push(ri as i16 + 1);
        }
        for (i, n) in lt.names.iter().enumerate() {
            if !lused.contains(&i) {
                names.push(n.clone());
                cols.push(lt.cols[i].clone());
                vars.push(lt.var(i, 0));
                lcols.push(i as i16 + 1);
            }
        }
        for (i, n) in rt.names.iter().enumerate() {
            if !rused.contains(&i) {
                names.push(n.clone());
                cols.push(rt.cols[i].clone());
                vars.push(rt.var(i, 0));
                rcols.push(i as i16 + 1);
            }
        }
        // The ON condition sees the two sides alone, and the levels above.
        let mut both: Vec<Ns> = lns.clone();
        both.extend(rns.iter().cloned());
        let quals = match c {
            A::JoinConstraint::On(e) => {
                let before = std::mem::replace(&mut *self.scope.names.borrow_mut(), both.clone());
                let q = a.expr(e).and_then(|n| a.boolean(n));
                *self.scope.names.borrow_mut() = before;
                Some(q?)
            }
            _ => None,
        };
        let added = self.scope.add(Rte {
            kind: RteKind::Join {
                vars,
                left: lcols,
                right: rcols,
                merged: using.len(),
            },
            alias: None,
            ename: "unnamed_join".into(),
            ecols: names.clone(),
            in_from: true,
            lateral: false,
        });
        debug_assert_eq!(added, rtindex);
        let top = Ns {
            refname: "unnamed_join".into(),
            schema: None,
            rel_visible: false,
            cols_visible: true,
            names,
            cols,
        };
        let mut ns: Vec<Ns> = both
            .into_iter()
            .map(|mut n| {
                n.cols_visible = false;
                n
            })
            .collect();
        // A USING's alias names a relation of the merged columns alone (transformFromClauseItem's
        // jnsitem).
        if let Some(alias) = &using_alias {
            ns.push(Ns {
                refname: alias.clone(),
                schema: None,
                rel_visible: true,
                cols_visible: false,
                names: top.names[..using.len()].to_vec(),
                cols: top.cols[..using.len()].to_vec(),
            });
        }
        ns.push(top.clone());
        let j = Join {
            kind,
            left: l,
            right: r,
            using,
            using_alias,
            quals,
            alias: None,
            rtindex,
        };
        Ok((Jt::Join(Box::new(j)), top, ns))
    }

    /// transformSetOperationStmt: each leaf a subquery of the range table, each column's type the
    /// common type of its leaves', the output named as the leftmost leaf names it.
    fn setops(&self, q: &A::Query, rec: Option<&Recursing>) -> Result<Query> {
        let (tree, cols) = self.setop_tree(&q.body, rec, true)?;
        let leftmost = {
            let rt = self.scope.rtable.borrow();
            match &rt[0].kind {
                RteKind::Subquery(s) => s.output().map(|t| t.name.clone()).collect::<Vec<_>>(),
                _ => Vec::new(),
            }
        };
        let mut targets: Vec<Target> = cols
            .iter()
            .enumerate()
            .map(|(i, (ty, typmod))| Target {
                expr: Node::Var {
                    attno: i as i16 + 1,
                    ty: *ty,
                    typmod: *typmod,
                    rel: 1,
                    up: 0,
                    syn: (1, i as i16 + 1),
                },
                name: leftmost.get(i).cloned().flatten(),
                junk: false,
            })
            .collect();
        let mut sort = Vec::new();
        if let Some(o) = &q.order_by {
            let A::OrderByKind::Expressions(items) = &o.kind else {
                return Err(not_read(o));
            };
            for item in items {
                let at = match &item.expr {
                    A::Expr::Value(v) => match &v.value {
                        sqlparser::ast::Value::Number(n, _) => n.parse::<usize>().ok().and_then(|p| p.checked_sub(1)),
                        _ => None,
                    },
                    A::Expr::Identifier(i) => {
                        let n = super::analyze::folded(i);
                        targets.iter().position(|t| t.name.as_deref() == Some(n.as_str()))
                    }
                    _ => None,
                }
                .filter(|&p| p < targets.len())
                .ok_or_else(|| not_read(&item.expr))?;
                sort.push(self.sort(&mut targets, at, item)?);
            }
        }
        let (offset, limit, with_ties) = self.limits(q)?;
        Ok(Query {
            rtable: self.scope.rtable.borrow().clone(),
            targets,
            sort,
            offset,
            limit,
            with_ties,
            setop: Some(tree),
            ..Query::default()
        })
    }

    fn setop_tree(&self, e: &A::SetExpr, rec: Option<&Recursing>, top: bool) -> Result<(SetOp, Vec<(u32, i32)>)> {
        match e {
            A::SetExpr::SetOperation {
                left,
                op,
                set_quantifier,
                right,
            } => {
                let op = match op {
                    A::SetOperator::Union => "UNION",
                    A::SetOperator::Intersect => "INTERSECT",
                    A::SetOperator::Except => "EXCEPT",
                    A::SetOperator::Minus => return Err(not_read(e)),
                };
                let all = match set_quantifier {
                    A::SetQuantifier::All => true,
                    A::SetQuantifier::Distinct | A::SetQuantifier::None => false,
                    _ => return Err(not_read(e)),
                };
                if op == "UNION" && all && !(top && rec.is_some()) {
                    return self.union_all_run(e);
                }
                let (l, lcols) = self.setop_tree(left, None, false)?;
                if let (true, Some(r)) = (top, rec) {
                    // The non-recursive term's columns let the recursive one name the query.
                    let names: Vec<String> = if r.cols.is_empty() {
                        self.leaf_names(&l)
                    } else {
                        r.cols.clone()
                    };
                    // analyzeCTETargetList: an unknown column of a recursive query is text.
                    let types = lcols
                        .iter()
                        .map(|&(t, m)| match t {
                            cat::UNKNOWN => (cat::TEXT, -1),
                            _ => (t, m),
                        })
                        .collect();
                    let mut ctes = r.at.ctes.borrow_mut();
                    ctes.retain(|d| d.name != r.name);
                    ctes.push(CteDef {
                        name: r.name.clone(),
                        cols: names,
                        types,
                    });
                }
                let (rr, rcols) = self.setop_tree(right, None, false)?;
                if lcols.len() != rcols.len() {
                    return Err(Error::new(format!("each {op} query must have the same number of columns")));
                }
                let a = self.analyzer();
                let mut cols = Vec::new();
                for i in 0..lcols.len() {
                    let ty = a.common_type_of(&[lcols[i].0, rcols[i].0])?;
                    let typmod = if lcols[i].0 == rcols[i].0 && lcols[i].1 == rcols[i].1 {
                        lcols[i].1
                    } else {
                        -1
                    };
                    for side in [&l, &rr] {
                        self.coerce_unknown_leaf(side, i, ty)?;
                    }
                    cols.push((ty, typmod));
                }
                Ok((
                    SetOp::Op {
                        op,
                        all,
                        left: Box::new(l),
                        right: Box::new(rr),
                        enclosed: false,
                    },
                    cols,
                ))
            }
            // A set operation in parentheses with no clauses of its own is part of the tree.
            A::SetExpr::Query(q)
                if q.with.is_none()
                    && q.order_by.is_none()
                    && q.limit_clause.is_none()
                    && q.fetch.is_none()
                    && matches!(q.body.as_ref(), A::SetExpr::SetOperation { .. } | A::SetExpr::Query(_)) =>
            {
                let (mut tree, cols) = self.setop_tree(&q.body, rec, top)?;
                if let SetOp::Op { enclosed, .. } = &mut tree {
                    *enclosed = true;
                }
                Ok((tree, cols))
            }
            A::SetExpr::Select(_) | A::SetExpr::Values(_) | A::SetExpr::Query(_) => {
                let leaf = match e {
                    A::SetExpr::Query(q) => (**q).clone(),
                    other => A::Query {
                        with: None,
                        body: Box::new(other.clone()),
                        order_by: None,
                        limit_clause: None,
                        fetch: None,
                        locks: Vec::new(),
                        for_clause: None,
                        settings: None,
                        format_clause: None,
                        pipe_operators: Vec::new(),
                    },
                };
                let sub = analyze(self.cat, &leaf, Some(self.scope), false)?;
                let cols: Vec<(u32, i32)> = sub.columns().into_iter().map(|c| (c.1, c.2)).collect();
                let names: Vec<String> = sub.columns().into_iter().map(|c| c.0).collect();
                let n = self.scope.rtable.borrow().len() + 1;
                let rtindex = self.scope.add(Rte {
                    kind: RteKind::Subquery(Box::new(sub)),
                    alias: None,
                    ename: format!("*SELECT* {n}"),
                    ecols: names,
                    in_from: false,
                    lateral: false,
                });
                Ok((SetOp::Leaf(rtindex), cols))
            }
            other => Err(not_read(other)),
        }
    }

    /// A run of UNION ALL, however it is held, its arms typed one at a time in the order written, as
    /// transformSetOperationTree types the left-deep tree of the chain; one in parentheses of its own
    /// is one arm. The tree is held as the parse holds the run (`pairs_to_last`).
    fn union_all_run(&self, e: &A::SetExpr) -> Result<(SetOp, Vec<(u32, i32)>)> {
        let mut arms = Vec::new();
        let mut next = vec![e];
        while let Some(x) = next.pop() {
            match x {
                A::SetExpr::SetOperation {
                    left,
                    op: A::SetOperator::Union,
                    set_quantifier: A::SetQuantifier::All,
                    right,
                } => {
                    next.push(right);
                    next.push(left);
                }
                other => arms.push(other),
            }
        }
        let a = self.analyzer();
        let mut held: Vec<SetOp> = Vec::with_capacity(arms.len());
        let mut cols: Vec<(u32, i32)> = Vec::new();
        for arm in arms {
            let (s, c) = self.setop_tree(arm, None, false)?;
            if held.is_empty() {
                held.push(s);
                cols = c;
                continue;
            }
            if cols.len() != c.len() {
                return Err(Error::new("each UNION query must have the same number of columns"));
            }
            for i in 0..cols.len() {
                let ty = a.common_type_of(&[cols[i].0, c[i].0])?;
                let typmod = if cols[i].0 == c[i].0 && cols[i].1 == c[i].1 {
                    cols[i].1
                } else {
                    -1
                };
                if let [first] = held.as_slice() {
                    self.coerce_unknown_leaf(first, i, ty)?;
                }
                self.coerce_unknown_leaf(&s, i, ty)?;
                cols[i] = (ty, typmod);
            }
            held.push(s);
        }
        let tree = crate::read::image::pairs_to_last(held, |l, r| SetOp::Op {
            op: "UNION",
            all: true,
            left: Box::new(l),
            right: Box::new(r),
            enclosed: false,
        });
        Ok((tree, cols))
    }

    fn leaf_names(&self, t: &SetOp) -> Vec<String> {
        match t {
            SetOp::Leaf(i) => self.scope.rtable.borrow()[*i - 1].ecols.clone(),
            SetOp::Op { left, .. } => self.leaf_names(left),
        }
    }

    /// An unknown-typed constant a leaf outputs takes the column's type.
    fn coerce_unknown_leaf(&self, side: &SetOp, i: usize, ty: u32) -> Result<()> {
        let SetOp::Leaf(at) = side else {
            return Ok(());
        };
        let mut rt = self.scope.rtable.borrow_mut();
        let RteKind::Subquery(sub) = &mut rt[*at - 1].kind else {
            return Ok(());
        };
        let Some(t) = sub.targets.iter_mut().filter(|t| !t.junk).nth(i) else {
            return Ok(());
        };
        if t.expr.ty() == cat::UNKNOWN && matches!(t.expr, Node::Const { .. } | Node::Param { .. }) {
            let a = self.analyzer();
            let n = std::mem::replace(&mut t.expr, Node::List(Vec::new()));
            t.expr = a.to_common(n, ty)?;
        }
        Ok(())
    }

    /// transformValuesClause: a VALUES list read as a query over one VALUES relation.
    fn values(&self, v: &A::Values) -> Result<Query> {
        let a = self.analyzer();
        let mut rows: Vec<Vec<Node>> = Vec::new();
        for r in &v.rows {
            rows.push(r.content.iter().map(|x| a.expr(x)).collect::<Result<Vec<_>>>()?);
        }
        let width = rows.first().map_or(0, Vec::len);
        if rows.iter().any(|r| r.len() != width) {
            return Err(Error::new("VALUES lists must all be the same length"));
        }
        let mut types = Vec::new();
        for i in 0..width {
            let col: Vec<Node> = rows.iter().map(|r| r[i].clone()).collect();
            let ty = a.common_type(&col)?;
            for r in rows.iter_mut() {
                let n = std::mem::replace(&mut r[i], Node::List(Vec::new()));
                r[i] = a.to_common(n, ty)?;
            }
            let typmod = {
                let m = rows[0][i].typmod();
                if rows.iter().all(|r| r[i].ty() == ty && r[i].typmod() == m) {
                    m
                } else {
                    -1
                }
            };
            types.push((ty, typmod));
        }
        let names: Vec<String> = (1..=width).map(|i| format!("column{i}")).collect();
        let rtindex = self.scope.add(Rte {
            kind: RteKind::Values { rows },
            alias: None,
            ename: "*VALUES*".into(),
            ecols: names.clone(),
            in_from: true,
            lateral: false,
        });
        let targets = types
            .iter()
            .enumerate()
            .map(|(i, (ty, typmod))| Target {
                expr: Node::Var {
                    attno: i as i16 + 1,
                    ty: *ty,
                    typmod: *typmod,
                    rel: rtindex as u32,
                    up: 0,
                    syn: (rtindex as u32, i as i16 + 1),
                },
                name: Some(names[i].clone()),
                junk: false,
            })
            .collect();
        Ok(Query {
            rtable: self.scope.rtable.borrow().clone(),
            from: vec![Jt::Ref(rtindex)],
            targets,
            ..Query::default()
        })
    }
}

/// What a GROUP BY item stands for, as flatten_grouping_sets reads it: a row written in
/// parentheses its members, each a grouping expression of its own; anything else itself.
fn row_members<'e>(e: &'e A::Expr, out: &mut Vec<&'e A::Expr>) {
    match e {
        A::Expr::Tuple(items) => items.iter().for_each(|x| row_members(x, out)),
        A::Expr::Nested(inner) if matches!(inner.as_ref(), A::Expr::Tuple(_)) => row_members(inner, out),
        _ => out.push(e),
    }
}

fn cte_def(name: &str, cols: &[String], q: &Query) -> CteDef {
    let out = q.columns();
    let names = out
        .iter()
        .enumerate()
        .map(|(i, c)| cols.get(i).cloned().unwrap_or_else(|| c.0.clone()))
        .collect();
    CteDef {
        name: name.to_string(),
        cols: names,
        types: out.iter().map(|c| (c.1, c.2)).collect(),
    }
}

fn plain_star(o: &A::WildcardAdditionalOptions) -> Result<()> {
    if o.opt_ilike.is_some()
        || o.opt_exclude.is_some()
        || o.opt_except.is_some()
        || o.opt_replace.is_some()
        || o.opt_rename.is_some()
        || o.opt_alias.is_some()
    {
        return Err(Error::new("a star with options is not printed as PostgreSQL prints it"));
    }
    Ok(())
}

/// A namespace item's columns as a star expands them.
fn expand(ns: &Ns, out: &mut Vec<Target>) {
    for (i, n) in ns.names.iter().enumerate() {
        out.push(Target {
            expr: ns.var(i, 0),
            name: Some(n.clone()),
            junk: false,
        });
    }
}

fn plain_cols(rtindex: usize, cols: &[(String, u32, i32)]) -> Vec<NsCol> {
    cols.iter()
        .enumerate()
        .map(|(i, c)| NsCol {
            rel: rtindex as u32,
            attno: i as i16 + 1,
            ty: c.1,
            typmod: c.2,
            syn: (rtindex as u32, i as i16 + 1),
        })
        .collect()
}

/// A relation's column names with an alias's names in place of the first.
fn renamed(mut names: Vec<String>, alias: Option<&Alias>) -> Vec<String> {
    if let Some(a) = alias {
        for (n, c) in names.iter_mut().zip(&a.cols) {
            *n = c.clone();
        }
    }
    names
}

fn table_alias(a: &A::TableAlias) -> Result<Alias> {
    if a.at.is_some() || a.columns.iter().any(|c| c.data_type.is_some()) {
        return Err(not_read(a));
    }
    Ok(Alias {
        name: super::analyze::folded(&a.name),
        cols: a.columns.iter().map(|c| super::analyze::folded(&c.name)).collect(),
    })
}

enum Side {
    Left,
    Right,
    Neither,
}

/// buildMergedJoinVar: a column merged by USING, coerced to the two sides' common type.
fn merged(a: &Analyzer, kind: JoinKind, l: Node, r: Node) -> Result<(Node, Side)> {
    let ty = a.common_type_of(&[l.ty(), r.ty()])?;
    let typmod = if l.typmod() == r.typmod() { l.typmod() } else { -1 };
    let side = |n: Node| -> Result<(Node, bool)> {
        if n.ty() != ty {
            let from = n.ty();
            Ok((a.coerce(n, from, ty, typmod, Context::Implicit, Form::Implicit)?, false))
        } else if n.typmod() != typmod {
            Ok((
                Node::Relabel {
                    arg: Box::new(n),
                    ty,
                    typmod,
                    form: Form::Implicit,
                },
                false,
            ))
        } else {
            Ok((n, true))
        }
    };
    let (ln, lplain) = side(l)?;
    let (rn, rplain) = side(r)?;
    Ok(match kind {
        JoinKind::Inner => {
            if lplain {
                (ln, Side::Left)
            } else if rplain {
                (rn, Side::Right)
            } else {
                (ln, Side::Neither)
            }
        }
        JoinKind::Left => (ln, if lplain { Side::Left } else { Side::Neither }),
        JoinKind::Right => (rn, if rplain { Side::Right } else { Side::Neither }),
        JoinKind::Full => (
            Node::Coalesce {
                args: vec![ln, rn],
                ty,
            },
            Side::Neither,
        ),
    })
}

impl Analyzer<'_, '_> {
    /// A function called inside a query: an aggregate or a window function as the parser makes
    /// one; None where the call is no such thing, for the plain reading.
    pub(crate) fn query_function(&self, f: &A::Function, e: &A::Expr) -> Result<Option<Node>> {
        let Some(scope) = self.scope else {
            return Ok(None);
        };
        let parts: Vec<String> = f.name.0.iter().filter_map(|p| p.as_ident().map(super::analyze::folded)).collect();
        let (schema, name) = match parts.as_slice() {
            [n] => (None, n.clone()),
            [s, n] => (Some(s.clone()), n.clone()),
            _ => return Ok(None),
        };
        // GROUPING is the grammar's, not a function's: its arguments as written, an integer.
        let bare = f.name.0.iter().all(|p| p.as_ident().is_some_and(|i| i.quote_style.is_none()));
        if schema.is_none() && name == "grouping" && bare {
            let A::FunctionArguments::List(l) = &f.args else {
                return Err(not_read(e));
            };
            if l.duplicate_treatment.is_some()
                || !l.clauses.is_empty()
                || f.filter.is_some()
                || f.over.is_some()
                || !f.within_group.is_empty()
                || f.null_treatment.is_some()
            {
                return Err(not_read(e));
            }
            let mut args = Vec::new();
            for arg in &l.args {
                let A::FunctionArg::Unnamed(A::FunctionArgExpr::Expr(x)) = arg else {
                    return Err(not_read(e));
                };
                args.push(self.expr(x)?);
            }
            return Ok(Some(Node::Grouping { args }));
        }
        if let A::FunctionArguments::Subquery(q) = &f.args {
            if schema.is_none() && name == "array" {
                let sub = analyze(self.cat, q, Some(scope), true)?;
                let first = sub.output().next().map_or(cat::TEXT, |t| t.expr.ty());
                return Ok(Some(Node::SubLink {
                    kind: SubKind::Array,
                    test: None,
                    query: Box::new(sub),
                    ty: self.cat.array_of(first),
                    typmod: -1,
                }));
            }
            return Err(not_read(e));
        }
        let A::FunctionArguments::List(l) = &f.args else {
            return Ok(None);
        };
        if schema.is_none()
            && matches!(
                name.as_str(),
                "coalesce"
                    | "greatest"
                    | "least"
                    | "nullif"
                    | "current_time"
                    | "current_timestamp"
                    | "localtime"
                    | "localtimestamp"
                    | "row"
            )
            || crate::normalize::spelled(f)
        {
            return Ok(None);
        }
        // A call giving an argument by name is a function's, read as one.
        if l
            .args
            .iter()
            .any(|a| matches!(a, A::FunctionArg::ExprNamed { .. } | A::FunctionArg::Named { .. }))
        {
            return Ok(None);
        }
        let mut star = false;
        let mut exprs = Vec::new();
        for arg in &l.args {
            match arg {
                A::FunctionArg::Unnamed(A::FunctionArgExpr::Expr(x)) => exprs.push(x),
                A::FunctionArg::Unnamed(A::FunctionArgExpr::Wildcard) if l.args.len() == 1 => star = true,
                _ => return Err(not_read(e)),
            }
        }
        let distinct = match l.duplicate_treatment {
            None | Some(A::DuplicateTreatment::All) => false,
            Some(A::DuplicateTreatment::Distinct) => true,
        };
        let mut order: &[A::OrderByExpr] = &[];
        for c in &l.clauses {
            match c {
                A::FunctionArgumentClause::OrderBy(o) => order = o,
                _ => return Err(not_read(e)),
            }
        }
        if !f.within_group.is_empty() || f.null_treatment.is_some() || !matches!(f.parameters, A::FunctionArguments::None) {
            return Err(not_read(e));
        }
        let featured = star || distinct || !order.is_empty() || f.filter.is_some() || f.over.is_some();
        let nodes = exprs.iter().map(|x| self.expr(x)).collect::<Result<Vec<_>>>()?;
        let schema = schema
            .map(|s| crate::regs::reg_parse(crate::regs::RegKind::Namespace, &s, self.cat.release))
            .transpose()?;
        let n = self.func_call_as(&name, schema, nodes, crate::read::image::marked_variadic(f))?;
        super::analyze::kept_call(f, &n);
        let Node::Func {
            oid,
            args,
            ty,
            form: Form::Call,
            variadic,
        } = n
        else {
            if featured {
                return Err(not_read(e));
            }
            return Ok(Some(n));
        };
        let kind = self.cat.proc(oid).map_or('f', |p| p.kind);
        if kind != 'a' && kind != 'w' {
            if featured {
                return Err(Error::new(format!(
                    "OVER, FILTER, DISTINCT or ORDER BY specified, but {name} is not an aggregate function"
                )));
            }
            return Ok(Some(Node::Func {
                oid,
                args,
                ty,
                form: Form::Call,
                variadic,
            }));
        }
        let filter = f
            .filter
            .as_ref()
            .map(|x| self.expr(x).and_then(|n| self.boolean(n)))
            .transpose()?
            .map(Box::new);
        if let Some(over) = &f.over {
            if distinct || !order.is_empty() {
                return Err(Error::new("DISTINCT or ORDER BY is not implemented for window functions"));
            }
            let win = scope.window(over)?;
            return Ok(Some(Node::Window {
                oid,
                args,
                star,
                filter,
                win,
                ty,
            }));
        }
        if kind == 'w' {
            return Err(Error::new(format!("window function {name} requires an OVER clause")));
        }
        let mut sorts = Vec::new();
        for item in order {
            let x = self.expr(&item.expr)?;
            let x = args.iter().find(|a| same(strip_implicit(a), &x)).cloned().unwrap_or(x);
            let (desc, using) = direction(item)?;
            sorts.push(Sort {
                expr: x,
                resno: 0,
                desc,
                nulls_first: item.options.nulls_first.unwrap_or(desc),
                using,
            });
        }
        Ok(Some(Node::Agg {
            oid,
            args,
            order: sorts,
            distinct,
            star,
            filter,
            variadic,
            ty,
        }))
    }

    /// transformSubLink: a subquery as an expression.
    pub(crate) fn sublink(&self, e: &A::Expr) -> Result<Node> {
        let Some(scope) = self.scope else {
            return Err(Error::new("cannot use subquery here"));
        };
        let sub = |q: &A::Query| analyze(self.cat, q, Some(scope), true);
        let first = |q: &Query| q.output().next().map_or((cat::TEXT, -1), |t| (t.expr.ty(), t.expr.typmod()));
        let compared = |left: &A::Expr, op: &str, q: &A::Query, kind: SubKind| -> Result<Node> {
            let l = self.expr(left)?;
            let query = sub(q)?;
            let (ty, typmod) = first(&query);
            let test = self.op(op, None, Some(l), Node::CaseTest { ty, typmod })?;
            let Node::Op { oid, mut args, .. } = test else {
                return Err(not_read(e));
            };
            let right = args.pop().map_or(ty, |a| a.ty());
            let left = args.pop().ok_or_else(|| not_read(e))?;
            Ok(Node::SubLink {
                kind,
                test: Some((Box::new(left), oid, right)),
                query: Box::new(query),
                ty: cat::BOOL,
                typmod: -1,
            })
        };
        let not = |n: Node| Node::Bool {
            op: BoolOp::Not,
            args: vec![n],
        };
        Ok(match e {
            A::Expr::Subquery(q) => {
                let query = sub(q)?;
                if query.output().count() != 1 {
                    return Err(Error::coded("42601", "subquery must return only one column"));
                }
                let (ty, typmod) = first(&query);
                Node::SubLink {
                    kind: SubKind::Expr,
                    test: None,
                    query: Box::new(query),
                    ty,
                    typmod,
                }
            }
            A::Expr::Exists { subquery, negated } => {
                let n = Node::SubLink {
                    kind: SubKind::Exists,
                    test: None,
                    query: Box::new(sub(subquery)?),
                    ty: cat::BOOL,
                    typmod: -1,
                };
                if *negated {
                    not(n)
                } else {
                    n
                }
            }
            A::Expr::InSubquery {
                expr,
                subquery,
                negated,
            } => {
                let n = compared(expr, "=", subquery, SubKind::Any)?;
                if *negated {
                    not(n)
                } else {
                    n
                }
            }
            A::Expr::AnyOp {
                left,
                compare_op,
                right,
                ..
            }
            | A::Expr::AllOp {
                left,
                compare_op,
                right,
            } => {
                let A::Expr::Subquery(q) = right.as_ref() else {
                    return Err(not_read(e));
                };
                let name = super::analyze::binary_name(compare_op).ok_or_else(|| not_read(e))?;
                let kind = if matches!(e, A::Expr::AnyOp { .. }) { SubKind::Any } else { SubKind::All };
                compared(left, &name, q, kind)?
            }
            // A row compared with a subquery: each pair by its operator, the subquery of as many
            // columns as the row has fields.
            A::Expr::BinaryOp { left, op, right } => {
                let A::Expr::Subquery(q) = right.as_ref() else {
                    return Err(not_read(e));
                };
                let name = super::analyze::binary_name(op).ok_or_else(|| not_read(e))?;
                let Node::Row { args: fields, .. } = self.expr(left)? else {
                    return Err(not_read(e));
                };
                let query = sub(q)?;
                let outputs: Vec<(u32, i32)> = query.output().map(|t| (t.expr.ty(), t.expr.typmod())).collect();
                if fields.len() < outputs.len() {
                    return Err(Error::new("subquery has too many columns"));
                }
                if fields.len() > outputs.len() {
                    return Err(Error::new("subquery has too few columns"));
                }
                let (mut lefts, mut first) = (Vec::with_capacity(fields.len()), None);
                for (l, (ty, typmod)) in fields.into_iter().zip(outputs) {
                    let Node::Op { oid, mut args, ty: yields, .. } =
                        self.op(&name, None, Some(l), Node::CaseTest { ty, typmod })?
                    else {
                        return Err(not_read(e));
                    };
                    if yields != cat::BOOL {
                        return Err(Error::new(format!(
                            "row comparison operator must yield type boolean, not type {}",
                            self.type_name(yields)
                        )));
                    }
                    let right = args.pop().map_or(ty, |a| a.ty());
                    lefts.push(args.pop().ok_or_else(|| not_read(e))?);
                    first.get_or_insert((oid, right));
                }
                let (oid, right) = first.ok_or_else(|| not_read(e))?;
                Node::SubLink {
                    kind: SubKind::RowCompare,
                    test: Some((Box::new(Node::Row { args: lefts, ty: cat::RECORD, explicit: false }), oid, right)),
                    query: Box::new(query),
                    ty: cat::BOOL,
                    typmod: -1,
                }
            }
            other => return Err(not_read(other)),
        })
    }
}
