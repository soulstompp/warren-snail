//! A snail's inherited and partitioned tables: which table each one's parent is, how a partitioned
//! table's key routes its rows and where each partition lies among them, as 18.6's pg_inherits,
//! pg_partitioned_table and relpartbound keep them. A hierarchy lies whole in one snail.

use crate::catalog::{Catalog, ColumnType};
use crate::{Error, Result};

/// The partitioned and inherited tables of a file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Hierarchy {
    /// Each partitioned table, by its key, with its partition key.
    pub partitioned: Vec<Partitioned>,
    /// Each table's parents, in the order its statement names them: an inherited table's, or a
    /// partition's partitioned table with its bound.
    pub inherits: Vec<Inherit>,
    /// What each table under a parent declared of its own: the columns and constraints its own
    /// statement wrote, by name.
    pub local: Vec<Local>,
    /// The CHECKs made NO INHERIT, each by its table and its name: no table under it takes one.
    pub no_inherit: Vec<(String, String)>,
    /// Each partition's index attached under its partitioned table's index, as pg_inherits keeps
    /// an index's parent.
    pub indexes: Vec<IndexUnder>,
}

/// A partition's index under its partitioned table's: each by its table and its name.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct IndexUnder {
    pub table: String,
    pub index: String,
    pub parent_table: String,
    pub parent: String,
}

/// A partitioned table: its key's strategy and its keys, in the order written.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Partitioned {
    pub table: String,
    pub strategy: Strategy,
    pub keys: Vec<PartitionKey>,
}

/// How a partitioned table's key places its rows, as pg_partitioned_table's partstrat says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Strategy {
    Range,
    List,
    Hash,
}

impl Strategy {
    /// Its letter in partstrat.
    pub fn letter(self) -> char {
        match self {
            Strategy::Range => 'r',
            Strategy::List => 'l',
            Strategy::Hash => 'h',
        }
    }

    /// Its word, as pg_get_partkeydef writes it.
    pub fn word(self) -> &'static str {
        match self {
            Strategy::Range => "RANGE",
            Strategy::List => "LIST",
            Strategy::Hash => "HASH",
        }
    }
}

/// One key of a partitioned table: a column by its name, or an expression of its columns as
/// written once its names are fixed; its type, its operator class and its collation.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PartitionKey {
    pub column: Option<String>,
    pub expr: Option<String>,
    /// The expression read over a row of its table's columns, where it reads the table's whole row:
    /// the row made of the columns, cast to the row type.
    pub inner: Option<String>,
    /// The table's whole row, of its row type: neither a column nor an expression of its columns.
    pub whole: bool,
    pub ty: ColumnType,
    pub opclass: String,
    /// The collation it keys by, where it is not its type's or its column's.
    pub collation: Option<String>,
    /// The collation it keys by, as pg_partitioned_table's partcollation names it: none for a type
    /// that takes none.
    pub collated: Option<String>,
}

impl PartitionKey {
    /// A key of an expression: one written, or the whole row.
    pub fn expressed(&self) -> bool {
        self.expr.is_some() || self.whole
    }

    /// The fields of a key of the whole row, in its row type's order.
    pub fn fields(&self) -> &'static [crate::composed::Field] {
        match self.ty {
            ColumnType::Composed(r) if self.whole => match r.def() {
                crate::composed::Composed::Record { fields, .. } => fields.as_slice(),
                _ => &[],
            },
            _ => &[],
        }
    }

    /// The key read over a row of its table's columns, each by its name: the column, the
    /// expression, or the row of the columns its row type holds, of that type.
    pub fn read(&self) -> String {
        match (&self.column, &self.expr) {
            (Some(c), _) => crate::read::calls::quote_ident(c),
            (None, Some(e)) => format!("({})", self.inner.as_deref().unwrap_or(e)),
            _ => {
                let row: Vec<String> =
                    self.fields().iter().map(|f| crate::read::calls::quote_ident(&f.name)).collect();
                format!("CAST(ROW({}) AS {})", row.join(", "), self.ty.pg_name())
            }
        }
    }

    /// The test that a row's key is not NULL: a whole row never is, whatever its fields.
    fn not_null(&self, read: &str) -> String {
        match self.whole {
            true => "true".to_string(),
            false => format!("{read} IS NOT NULL"),
        }
    }
}

/// A table under a parent: the parent, the place among its parents, and the bound it lies within
/// where the parent is partitioned.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Inherit {
    pub child: String,
    pub parent: String,
    /// Its place among the table's parents, from 1.
    pub seqno: i32,
    pub bound: Option<Bound>,
}

/// What a table under a parent declared of its own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Local {
    pub table: String,
    pub columns: Vec<String>,
    pub constraints: Vec<String>,
}

/// Where a partition lies among its partitioned table's rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Bound {
    Default,
    /// Each value as its key's type writes it; none for NULL.
    List(Vec<Option<String>>),
    Range { from: Vec<Datum>, to: Vec<Datum> },
    Hash { modulus: i32, remainder: i32 },
}

/// One value of a range partition's bound.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Datum {
    MinValue,
    MaxValue,
    /// The value as its key's type writes it.
    Value(String),
}

impl Hierarchy {
    /// The partitioned table of a key, where it is one.
    pub fn partitioned(&self, table: &str) -> Option<&Partitioned> {
        self.partitioned.iter().find(|p| p.table == table)
    }

    /// The tables right under `parent`, in the order they were made.
    pub fn children<'a>(&'a self, parent: &'a str) -> impl Iterator<Item = &'a Inherit> + 'a {
        self.inherits.iter().filter(move |i| i.parent == parent)
    }

    /// The parents of `child`, in the order its statement names them.
    pub fn parents<'a>(&'a self, child: &'a str) -> impl Iterator<Item = &'a Inherit> + 'a {
        self.inherits.iter().filter(move |i| i.child == child)
    }

    /// The bound a partition lies within, and its partitioned table.
    pub fn bound(&self, child: &str) -> Option<(&str, &Bound)> {
        self.inherits
            .iter()
            .filter(|i| i.child == child)
            .find_map(|i| i.bound.as_ref().map(|b| (i.parent.as_str(), b)))
    }

    /// Whether a table heads others, or is partitioned: a question or a write naming it reaches
    /// them.
    pub fn heads(&self, table: &str) -> bool {
        self.partitioned(table).is_some() || self.children(table).next().is_some()
    }

    /// Whether a table stands in a hierarchy at all.
    pub fn holds(&self, table: &str) -> bool {
        self.heads(table) || self.parents(table).next().is_some()
    }

    /// What a table under a parent declared of its own.
    pub fn local(&self, table: &str) -> Option<&Local> {
        self.local.iter().find(|l| l.table == table)
    }

    /// Whether a table's CHECK of that name is NO INHERIT.
    pub fn no_inherits(&self, table: &str, check: &str) -> bool {
        self.no_inherit.iter().any(|(t, k)| t == table && k == check)
    }

    /// The default partition of a partitioned table.
    pub fn default_of(&self, parent: &str) -> Option<&str> {
        self.inherits
            .iter()
            .find(|i| i.parent == parent && i.bound == Some(Bound::Default))
            .map(|i| i.child.as_str())
    }

    /// Every table renamed from `from` to `to`.
    pub fn renamed(&mut self, from: &str, to: &str) {
        let to = to.to_string();
        for p in &mut self.partitioned {
            if p.table == from {
                p.table = to.clone();
                // A key of the whole row is of the table's row type, which takes its new name.
                for k in p.keys.iter_mut().filter(|k| k.whole) {
                    k.ty = crate::composed::type_of(crate::composed::Composed::Record {
                        name: to.clone(),
                        fields: k.fields().to_vec(),
                    });
                }
                // An expression reading the whole row reads it by the table's new name.
                for k in p.keys.iter_mut().filter(|k| k.inner.is_some()) {
                    k.expr = k.expr.as_deref().map(|e| row_renamed(e, from, &to));
                    k.inner = k.inner.as_deref().map(|e| row_renamed(e, from, &to));
                }
            }
        }
        for i in &mut self.inherits {
            if i.child == from {
                i.child = to.clone();
            }
            if i.parent == from {
                i.parent = to.clone();
            }
        }
        for l in &mut self.local {
            if l.table == from {
                l.table = to.clone();
            }
        }
        for (t, _) in &mut self.no_inherit {
            if t == from {
                *t = to.clone();
            }
        }
        for i in &mut self.indexes {
            if i.table == from {
                i.table = to.clone();
            }
            if i.parent_table == from {
                i.parent_table = to.clone();
            }
        }
    }

    /// The table `table` taken out: its key, its places under its parents and its own.
    pub fn dropped(&mut self, table: &str) {
        self.partitioned.retain(|p| p.table != table);
        self.inherits.retain(|i| i.child != table && i.parent != table);
        self.local.retain(|l| l.table != table);
        self.no_inherit.retain(|(t, _)| t != table);
        self.indexes.retain(|i| i.table != table && i.parent_table != table);
    }

    /// The index of a partitioned table an index of `table` is attached under.
    pub fn index_parent(&self, table: &str, index: &str) -> Option<&IndexUnder> {
        self.indexes.iter().find(|i| i.table == table && i.index == index)
    }

    /// The indexes attached under an index of a partitioned table.
    pub fn index_children<'a>(
        &'a self,
        table: &'a str,
        index: &'a str,
    ) -> impl Iterator<Item = &'a IndexUnder> + 'a {
        self.indexes.iter().filter(move |i| i.parent_table == table && i.parent == index)
    }

    /// An index of `table` renamed from `from` to `to`.
    pub fn index_renamed(&mut self, table: &str, from: &str, to: &str) {
        for i in &mut self.indexes {
            if i.table == table && i.index == from {
                i.index = to.to_string();
            }
            if i.parent_table == table && i.parent == from {
                i.parent = to.to_string();
            }
        }
    }

    /// Whether an index of a partitioned table is valid, as pg_index's indisvalid says: every
    /// partition holds an index attached under it, itself valid.
    pub fn index_valid(&self, table: &str, index: &str) -> bool {
        if self.partitioned(table).is_none() {
            return true;
        }
        self.children(table).filter(|i| i.bound.is_some()).all(|p| {
            self.index_children(table, index)
                .find(|i| i.table == p.child)
                .is_some_and(|i| self.index_valid(&i.table, &i.index))
        })
    }

    /// Whether a key, UNIQUE or EXCLUDE of a partitioned table is valid, as pg_index's indisvalid
    /// says: every partition holds one of its definition made from it, itself valid; any other
    /// index as `index_valid` says.
    pub fn key_valid(&self, catalog: &Catalog, table: &str, name: &str) -> bool {
        use crate::catalog::{Level, Order, Table};
        if self.partitioned(table).is_none() {
            return true;
        }
        let Some(t) = catalog.table(table) else {
            return true;
        };
        let Some(o) = t.orders.iter().find(|o| o.name == name && o.constraint.is_some()) else {
            return self.index_valid(table, name);
        };
        let named = |t: &Table, o: &Order| -> Vec<String> {
            o.levels
                .iter()
                .map(|l| match l {
                    Level::Column(c) => t.columns[t.keyed_as(*c).unwrap_or(*c)].name.clone(),
                    _ => String::new(),
                })
                .collect()
        };
        let primary = |o: &Order| o.constraint.as_ref().is_some_and(|k| k.primary);
        let keys = named(t, o);
        self.children(table).filter(|c| c.bound.is_some()).all(|p| {
            let own = |n: &str| self.local(&p.child).is_some_and(|l| l.constraints.iter().any(|c| c == n));
            catalog.table(&p.child).is_some_and(|c| {
                c.orders.iter().any(|x| {
                    x.constraint.is_some()
                        && !own(&x.name)
                        && primary(x) == primary(o)
                        && x.unique == o.unique
                        && x.exclusion.is_some() == o.exclusion.is_some()
                        && named(c, x) == keys
                        && self.key_valid(catalog, &p.child, &x.name)
                })
            })
        })
    }

    /// The number of `child`'s parents that hold a column of that name.
    pub fn column_parents(&self, catalog: &Catalog, child: &str, column: &str) -> i32 {
        self.parents(child)
            .filter(|i| {
                catalog
                    .table(&i.parent)
                    .is_some_and(|t| t.own_columns().iter().any(|c| c.name == column))
            })
            .count() as i32
    }

    /// The number of `child`'s parents that hold a CHECK of that name; for its NOT NULL, the parents
    /// whose column of that name is NOT NULL, whatever its constraint's name.
    pub fn constraint_parents(&self, catalog: &Catalog, child: &str, name: &str) -> i32 {
        let column = catalog.table(child).and_then(|t| {
            t.columns
                .iter()
                .enumerate()
                .find(|(i, c)| !c.is_keyed() && c.not_null && t.not_null_name(*i) == name)
                .map(|(_, c)| c.name.clone())
        });
        self.parents(child)
            .filter(|i| {
                catalog.table(&i.parent).is_some_and(|t| match &column {
                    Some(c) => t.own_columns().iter().enumerate().any(|(i, x)| {
                        x.name == *c && x.not_null && !self.no_inherits(&t.name, &t.not_null_name(i))
                    }),
                    None => t.checks.iter().any(|k| k.name == name && !self.no_inherits(&t.name, name)),
                })
            })
            .count() as i32
    }
}

/// The name a question reads a row's `tableoid` by inside the rows of a table's subtree, past its
/// own columns and in no star.
pub(crate) const TABLEOID: &str = "\u{5}tableoid";

/// The name a question reads a row's `ctid` by inside the rows of a table's subtree.
pub(crate) const CTID: &str = "\u{5}ctid";

/// The names a locking question reads the rows it locks by inside the rows of a table's subtree:
/// each arm's place, then each locked table's columns, in no star (`read::locking`).
pub(crate) const LOCKED: &str = "\u{5}lock";

/// A statement written so that each table it reads without ONLY reads its whole subtree, as 18.6
/// reads it: the table named that heads others read as the rows of every table under it, each
/// once, its own among them where it holds rows, each row's `tableoid` and `ctid` its own table's.
/// None where the statement reads no such table. Refused by name where a write reaches a hierarchy
/// past the table it names in a form not held. A function of the file the statement calls is
/// looked through as its body is.
pub(crate) fn through(catalog: &Catalog, sql: &str) -> Result<Option<String>> {
    through_as(catalog, sql, false)
}

/// The same of a statement whose own UPDATE or DELETE of a table heading others is run on each
/// table under it (`per_table`), that write left as it is named.
pub(crate) fn through_split(catalog: &Catalog, sql: &str) -> Result<Option<String>> {
    through_as(catalog, sql, true)
}

/// The statement with each operator of the file's it names called as its function first.
fn through_as(catalog: &Catalog, sql: &str, split: bool) -> Result<Option<String>> {
    let called = crate::ddl::operators::called(catalog, sql)?;
    let sql = called.as_deref().unwrap_or(sql);
    Ok(through_hierarchy(catalog, sql, split)?.or(called))
}

fn through_hierarchy(catalog: &Catalog, sql: &str, split: bool) -> Result<Option<String>> {
    if catalog.hierarchy.inherits.is_empty() && catalog.hierarchy.partitioned.is_empty() {
        return Ok(None);
    }
    let mut seen = Vec::new();
    through_in(catalog, sql, &mut seen, 0, split)
}

/// Where a TABLESAMPLE clause written from `at` ends: past its arguments, and REPEATABLE's.
fn sample_at(t: &[sqlparser::tokenizer::Token], at: usize) -> Option<usize> {
    use sqlparser::tokenizer::Token;
    let word = |i: usize| match t.get(i) {
        Some(Token::Word(w)) if w.quote_style.is_none() => Some(w.value.to_ascii_uppercase()),
        _ => None,
    };
    let closed = |open: usize| -> Option<usize> {
        let mut depth = 0;
        for (i, tok) in t.iter().enumerate().skip(open) {
            match tok {
                Token::LParen => depth += 1,
                Token::RParen if depth == 1 => return Some(i + 1),
                Token::RParen => depth -= 1,
                _ => {}
            }
        }
        None
    };
    if word(at).as_deref() != Some("TABLESAMPLE") || !matches!(t.get(at + 1), Some(Token::Word(_))) {
        return None;
    }
    let mut end = at + 2;
    while t.get(end) == Some(&Token::Period) && matches!(t.get(end + 1), Some(Token::Word(_))) {
        end += 2;
    }
    if t.get(end) != Some(&Token::LParen) {
        return None;
    }
    let end = closed(end)?;
    match word(end).as_deref() == Some("REPEATABLE") && t.get(end + 1) == Some(&Token::LParen) {
        true => closed(end + 1),
        false => Some(end),
    }
}

/// The rows of a table and of every table under it, each once, as a derived table's question:
/// each table holding rows read alone, a partitioned table's partitions in the order they were
/// placed and its default partition last, each column of the table named by its name, and the
/// row's `tableoid` and `ctid` past them where `systems` asks them; each table's rows drawn by the
/// TABLESAMPLE clause `sample` where one is written.
fn subtree(
    catalog: &Catalog,
    key: &str,
    systems: (bool, bool),
    open: Option<&[String]>,
    sample: Option<&str>,
) -> Option<String> {
    let table = catalog.table(key)?;
    let mut columns: Vec<String> = table
        .own_columns()
        .iter()
        .map(|c| crate::read::calls::quote_ident(&c.name))
        .collect();
    if systems.0 {
        columns.push(format!("tableoid AS \"{TABLEOID}\""));
    }
    if systems.1 {
        columns.push(format!("ctid AS \"{CTID}\""));
    }
    let columns = columns.join(", ");
    let held = match open {
        Some([]) => vec![key.to_string()],
        Some(open) => open.to_vec(),
        None => held_under(catalog, key),
    };
    // One table holding them, of the same columns in the same order: that table itself, which a
    // condition on it reads as it reads any table.
    if let ([one], None) = (held.as_slice(), sample) {
        let same = catalog.table(one).is_some_and(|t| {
            t.own_columns().iter().map(|c| &c.name).eq(table.own_columns().iter().map(|c| &c.name))
        });
        if same {
            return Some(format!("ONLY {}", crate::path::spelled(one)));
        }
    }
    let arms: Vec<String> = held
        .iter()
        .map(|t| match sample {
            Some(s) => format!("SELECT {columns} FROM ONLY {} {s}", crate::path::spelled(t)),
            None => format!("SELECT {columns} FROM ONLY {}", crate::path::spelled(t)),
        })
        .collect();
    Some(format!("({})", arms.join(" UNION ALL ")))
}

/// The tables holding the rows of a table's subtree, each once, breadth first: the table itself
/// unless it is partitioned, a partitioned table's partitions in the order they were placed and its
/// default partition last. A partitioned table with no partition holds its own none.
pub(crate) fn held_under(catalog: &Catalog, key: &str) -> Vec<String> {
    let h = &catalog.hierarchy;
    let mut held: Vec<String> = Vec::new();
    let mut queue = vec![key.to_string()];
    let mut seen = vec![key.to_string()];
    while !queue.is_empty() {
        let t = queue.remove(0);
        if h.partitioned(&t).is_none() {
            held.push(t.clone());
        }
        let mut under: Vec<&Inherit> = h.children(&t).collect();
        under.sort_by_key(|i| i.bound == Some(Bound::Default));
        for i in under {
            if !seen.contains(&i.child) {
                seen.push(i.child.clone());
                queue.push(i.child.clone());
            }
        }
    }
    if held.is_empty() {
        held.push(key.to_string());
    }
    held
}

fn through_in(
    catalog: &Catalog,
    sql: &str,
    seen: &mut Vec<String>,
    depth: usize,
    split: bool,
) -> Result<Option<String>> {
    use sqlparser::tokenizer::Token;
    if depth > 16 {
        return Ok(None);
    }
    let Ok(spans) = crate::read::statement::spans(sql) else {
        return Ok(None);
    };
    let solid: Vec<&(Token, usize, usize)> = spans
        .iter()
        .filter(|t| !matches!(t.0, Token::Whitespace(_) | Token::EOF))
        .collect();
    let t: Vec<Token> = solid.iter().map(|s| s.0.clone()).collect();
    let word = |i: usize| match t.get(i) {
        Some(Token::Word(w)) if w.quote_style.is_none() => Some(w.value.to_ascii_uppercase()),
        _ => None,
    };
    let first = word(0).unwrap_or_default();
    // A statement that declares reads no rows, but the question a CREATE … AS makes.
    let declares = matches!(
        first.as_str(),
        "CREATE" | "ALTER" | "DROP" | "COMMENT" | "GRANT" | "REVOKE" | "SET" | "RESET" | "SHOW"
            | "BEGIN" | "COMMIT" | "ROLLBACK" | "SAVEPOINT" | "RELEASE" | "PREPARE" | "DEALLOCATE"
            | "LOCK" | "VACUUM" | "ANALYZE" | "CLUSTER" | "REINDEX" | "DISCARD" | "LISTEN"
            | "NOTIFY" | "UNLISTEN" | "START" | "END" | "ABORT" | "CHECKPOINT"
    );
    let from = match declares {
        true if first == "CREATE" => {
            let ddl = (0..t.len()).any(|i| word(i).as_deref() == Some("AS"))
                && (0..t.len()).any(|i| matches!(word(i).as_deref(), Some("SELECT" | "TABLE" | "VALUES" | "WITH")))
                && !(0..4).any(|i| matches!(word(i).as_deref(), Some("VIEW" | "FUNCTION" | "PROCEDURE" | "RULE" | "TRIGGER" | "POLICY")))
                && !(0..t.len()).any(|i| word(i).as_deref() == Some("PARTITION"));
            match ddl {
                true => (0..t.len()).find(|&i| word(i).as_deref() == Some("AS")).unwrap_or(t.len()),
                false => return Ok(None),
            }
        }
        true => return Ok(None),
        false => 0,
    };
    // A name written from `i`: its parts joined, and where it ends.
    let name_at = |i: usize| -> Option<(String, usize)> {
        let part = |k: usize| match t.get(k) {
            Some(Token::Word(w)) => Some(crate::catalog::ident(&sqlparser::ast::Ident {
                value: w.value.clone(),
                quote_style: w.quote_style,
                span: sqlparser::tokenizer::Span::empty(),
            })),
            _ => None,
        };
        let mut parts = vec![part(i)?];
        let mut j = i + 1;
        while t.get(j) == Some(&Token::Period) {
            parts.push(part(j + 1)?);
            j += 2;
        }
        Some((parts.join("."), j))
    };
    // The names the statement's WITH queries give, which a FROM reads before any table's.
    let withs: Vec<String> = (1..t.len())
        .filter(|&i| {
            matches!(t[i - 1], Token::Comma) || matches!(word(i - 1).as_deref(), Some("WITH" | "RECURSIVE"))
        })
        .filter_map(|i| {
            let Some(Token::Word(w)) = t.get(i) else { return None };
            let mut j = i + 1;
            if t.get(j) == Some(&Token::LParen) {
                j = (j..t.len()).find(|&x| t[x] == Token::RParen)? + 1;
            }
            (word(j).as_deref() == Some("AS")).then(|| crate::catalog::ident(&sqlparser::ast::Ident {
                value: w.value.clone(),
                quote_style: w.quote_style,
                span: sqlparser::tokenizer::Span::empty(),
            }))
        })
        .collect();
    let lower = sql.to_ascii_lowercase();
    // A question locking its rows reads each row's table (`read::locking`).
    let locks = depth == 0 && crate::read::locking::clauses(sql).ok().flatten().is_some();
    let systems = (lower.contains("tableoid") || locks, lower.contains("ctid"));
    let mut swaps: Vec<(usize, usize, String)> = Vec::new();
    // At each depth of parentheses, whether a FROM list is being read there, and whether the
    // parenthesis is a call whose grammar writes FROM inside it.
    let mut listing: Vec<bool> = vec![false];
    let mut calls: Vec<bool> = vec![false];
    let mut i = from;
    while i < t.len() {
        let w = word(i);
        let before = if i > 0 { word(i - 1) } else { None };
        match &t[i] {
            Token::LParen => {
                calls.push(matches!(before.as_deref(), Some("SUBSTRING" | "EXTRACT" | "TRIM" | "OVERLAY")));
                listing.push(false);
            }
            Token::RParen if listing.len() > 1 => {
                calls.pop();
                listing.pop();
            }
            _ => {}
        }
        if matches!(
            w.as_deref(),
            Some(
                "WHERE" | "GROUP" | "HAVING" | "ORDER" | "LIMIT" | "OFFSET" | "WINDOW" | "UNION"
                    | "INTERSECT" | "EXCEPT" | "RETURNING" | "SET" | "FETCH" | "FOR" | "SELECT"
                    | "VALUES" | "WHEN"
            )
        ) {
            *listing.last_mut().expect("a depth") = false;
        }
        // Where a relation is named: after FROM, JOIN, UPDATE, INTO, USING, TABLE, a comma in a
        // FROM list, or COPY.
        let listed = t[i] == Token::Comma && *listing.last().expect("a depth");
        let relation = listed
            || match w.as_deref() {
                Some("FROM") => {
                    *calls.last().expect("a depth") == false && before.as_deref() != Some("DISTINCT")
                }
                Some("JOIN" | "UPDATE" | "INTO" | "USING" | "COPY") => true,
                Some("TABLE") => !matches!(before.as_deref(), Some("CREATE" | "ALTER" | "DROP" | "LOCK")),
                _ => false,
            };
        if matches!(w.as_deref(), Some("FROM" | "USING")) && relation {
            *listing.last_mut().expect("a depth") = true;
        }
        if !relation {
            // A call of one of the file's functions: its body looked through as written, each of
            // its statements a statement of its own, whose write is run as the statement's is.
            if let (Some(Token::Word(_)), Some(Token::LParen)) = (t.get(i), t.get(i + 1)) {
                if let Some((n, _)) = name_at(i) {
                    for f in catalog.functions.iter().filter(|f| crate::path::names_key(&n, &f.name)) {
                        if !seen.contains(&f.name) {
                            seen.push(f.name.clone());
                            for s in f.before.iter().chain(std::iter::once(&f.statement)) {
                                if with_per_table(catalog, s).is_none() {
                                    through_in(catalog, s, seen, depth + 1, true)?;
                                }
                            }
                        }
                    }
                }
            }
            i += 1;
            continue;
        }
        let writes = match w.as_deref() {
            Some("UPDATE") => true,
            Some("INTO") => matches!(before.as_deref(), Some("INSERT" | "MERGE")),
            Some("FROM") => before.as_deref() == Some("DELETE"),
            Some("COPY") => false,
            _ => false,
        };
        let mut k = i + 1;
        let only = word(k).as_deref() == Some("ONLY");
        if only {
            k += 1;
        }
        let parenthesised = t.get(k) == Some(&Token::LParen);
        if parenthesised && only {
            k += 1;
        }
        let Some((name, end)) = name_at(k) else {
            i += 1;
            continue;
        };
        let star = t.get(end) == Some(&Token::Mul);
        let copied_in = w.as_deref() == Some("COPY")
            && (end..t.len()).any(|j| word(j).as_deref() == Some("FROM"));
        let writes = writes || copied_in;
        let found = match name.contains('.') || !withs.contains(&name) {
            true => catalog.relation_found(&name),
            false => None,
        };
        if let Some(crate::path::Found::Own(key)) = found {
            let inserts = w.as_deref() == Some("INTO") && before.as_deref() == Some("INSERT");
            let merges = w.as_deref() == Some("INTO") && before.as_deref() == Some("MERGE");
            let copies = w.as_deref() == Some("COPY");
            if catalog.view_keyed(&key).is_some() {
                // A view's question is read through as it is lifted.
            } else if !writes && !only && !copies && catalog.hierarchy.heads(&key) {
                let after = end + usize::from(star);
                let aliased = match word(after).as_deref() {
                    Some("AS") => true,
                    Some("TABLESAMPLE") => false,
                    Some(
                        "WHERE" | "JOIN" | "LEFT" | "RIGHT" | "FULL" | "INNER" | "CROSS" | "NATURAL"
                        | "ON" | "USING" | "GROUP" | "ORDER" | "LIMIT" | "OFFSET" | "UNION"
                        | "INTERSECT" | "EXCEPT" | "WINDOW" | "HAVING" | "FETCH" | "FOR"
                        | "RETURNING" | "SET" | "WHEN" | "LATERAL",
                    ) => false,
                    _ => matches!(t.get(after), Some(Token::Word(_))),
                };
                // The tables its query's condition shuts left unread, as 18.6's pruning leaves them.
                let by = match (aliased, word(after).as_deref()) {
                    (true, Some("AS")) => after + 1,
                    (true, _) => after,
                    (false, _) => k,
                };
                let by = match t.get(by) {
                    Some(Token::Word(w)) if aliased => crate::catalog::ident(&sqlparser::ast::Ident {
                        value: w.value.clone(),
                        quote_style: w.quote_style,
                        span: sqlparser::tokenizer::Span::empty(),
                    }),
                    _ => crate::path::parts(&key).1.to_string(),
                };
                let at = match (aliased, word(after).as_deref()) {
                    (true, Some("AS")) => after + 2,
                    (true, _) => after + 1,
                    (false, _) => after,
                };
                // Its condition, which shuts the tables under it by their columns' names, but where its
                // alias names its columns anew.
                let condition = match aliased && t.get(at) == Some(&Token::LParen) {
                    true => None,
                    false => condition_after(&t, &solid, sql, after),
                };
                let outer = outer_joined(&t, k, after);
                let open = condition.as_deref().and_then(|c| opened(catalog, &key, &by, c, outer));
                // A TABLESAMPLE after it, or after its alias, drawn from each table under it.
                let sample = sample_at(&t, at);
                let sub = subtree(
                    catalog,
                    &key,
                    systems,
                    open.as_deref(),
                    sample.map(|e| &sql[solid[at].1..solid[e - 1].2]),
                )
                .expect("a table of the file");
                let named = match aliased {
                    true => sub,
                    false => format!(
                        "{sub} AS {}",
                        crate::read::calls::quote_ident(crate::path::parts(&key).1)
                    ),
                };
                swaps.push((solid[k].1, solid[after - 1].2, named));
                if let Some(e) = sample {
                    swaps.push((solid[at].1, solid[e - 1].2, String::new()));
                }
            } else {
                // INSERT and COPY write or read the table named alone, as ONLY does; the statement's
                // own UPDATE or DELETE is run on each table under it (`per_table`), as is a MERGE's
                // (`with_per_table`), and an INSERT into a partitioned table is routed.
                let top = split
                    && ((i == 0 && w.as_deref() == Some("UPDATE"))
                        || (i == 1 && w.as_deref() == Some("FROM") && before.as_deref() == Some("DELETE")));
                let alone = (only && !star) || inserts || copies || top || merges;
                refused_at(catalog, &key, writes && !inserts && !copies && !top && !merges, alone)?;
            }
        }
        i = match parenthesised && only && t.get(end) == Some(&Token::RParen) {
            true => end + 1,
            false => end,
        };
    }
    if swaps.is_empty() {
        return Ok(None);
    }
    let mut out = String::with_capacity(sql.len() * 2);
    let mut copied = 0;
    for (from, to, with) in swaps {
        out.push_str(&sql[copied..from]);
        out.push_str(&with);
        copied = to;
    }
    out.push_str(&sql[copied..]);
    Ok(Some(out))
}

/// The refusal of a statement naming `key`: where it writes, or reads its subtree.
fn refused_at(catalog: &Catalog, key: &str, writes: bool, only: bool) -> Result<()> {
    let h = &catalog.hierarchy;
    let shown = crate::path::parts(key).1;
    if writes && h.partitioned(key).is_some() {
        return Err(Error::new(format!(
            "a write to \"{shown}\" is refused: it is partitioned, and a write routing its rows \
             to its partitions is held only as an INSERT, a MERGE, or an UPDATE or DELETE of the \
             statement or of its WITH"
        )));
    }
    if writes && !only && h.children(key).next().is_some() {
        return Err(Error::new(format!(
            "a write to \"{shown}\" is refused: it reaches the tables under it, and a write \
             over a hierarchy is held only as a MERGE, or an UPDATE or DELETE of the statement or \
             of its WITH; ONLY names the table alone"
        )));
    }
    Ok(())
}

/// A partition's constraint as a condition on its rows, as 18.6's get_qual_from_partbound writes
/// it: a list's key among its values, a range's keys within its bounds, a default partition's
/// rows in no other partition's; none for a hash partition, whose rows need its hash.
pub(crate) fn partition_condition(catalog: &Catalog, child: &str) -> Option<String> {
    let h = &catalog.hierarchy;
    let (parent, bound) = h.bound(child)?;
    let p = h.partitioned(parent)?;
    match bound {
        Bound::Default => {
            let others: Option<Vec<String>> = h
                .children(parent)
                .filter(|i| i.child != child)
                .map(|i| bound_condition(p, i.bound.as_ref()?))
                .collect();
            let others = others?;
            Some(match others.is_empty() {
                true => "true".to_string(),
                false => format!("NOT ({})", others.join(" OR ")),
            })
        }
        b => bound_condition(p, b),
    }
}

/// A key's expression reading a table's whole row by its name, read by the table's new name: the
/// whole row's name and its row type's, the columns' names unchanged.
pub(crate) fn row_renamed(e: &str, from: &str, to: &str) -> String {
    let last = |n: &str| n.rsplit('.').next().unwrap_or(n).to_string();
    let (was, now) = (last(from), last(to));
    let Ok(mut x) = crate::deparse::parse_expr(e) else {
        return e.to_string();
    };
    let _ = sqlparser::ast::visit_expressions_mut(&mut x, |x| {
        match x {
            sqlparser::ast::Expr::Identifier(i) if i.value == was => i.value = now.clone(),
            sqlparser::ast::Expr::Function(f) => {
                use sqlparser::ast::{FunctionArg, FunctionArgExpr, FunctionArguments};
                if let FunctionArguments::List(l) = &mut f.args {
                    for a in &mut l.args {
                        if let FunctionArg::Unnamed(FunctionArgExpr::QualifiedWildcard(n)) = a {
                            for p in n.0.iter_mut() {
                                if let sqlparser::ast::ObjectNamePart::Identifier(i) = p {
                                    if i.value == was {
                                        i.value = now.clone();
                                    }
                                }
                            }
                        }
                    }
                }
            }
            sqlparser::ast::Expr::QualifiedWildcard(n, _) => {
                for p in n.0.iter_mut() {
                    if let sqlparser::ast::ObjectNamePart::Identifier(i) = p {
                        if i.value == was {
                            i.value = now.clone();
                        }
                    }
                }
            }
            sqlparser::ast::Expr::Cast { data_type: sqlparser::ast::DataType::Custom(n, _), .. } => {
                if let Some(sqlparser::ast::ObjectNamePart::Identifier(i)) = n.0.last_mut() {
                    if i.value == was {
                        i.value = now.clone();
                    }
                }
            }
            _ => {}
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
    x.to_string()
}

/// A bound's condition over its partitioned table's key; none for a hash or a default bound.
pub(crate) fn bound_condition(p: &Partitioned, bound: &Bound) -> Option<String> {
    let key = |k: &PartitionKey| {
        let mut s = k.read();
        if let Some(c) = &k.collation {
            s = format!("{s} COLLATE {}", crate::path::spelled(c));
        }
        s
    };
    let value = |k: &PartitionKey, v: &str| {
        format!("CAST('{}' AS {})", v.replace('\'', "''"), k.ty.pg_name())
    };
    match bound {
        Bound::Default | Bound::Hash { .. } => None,
        Bound::List(values) => {
            let k = p.keys.first()?;
            let given: Vec<String> =
                values.iter().flatten().map(|v| value(k, v)).collect();
            let null = values.iter().any(Option::is_none);
            let within = match k.opclass == "record_image_ops" {
                // Under record_image_ops a value is the list's where its image is one of theirs.
                true => {
                    let each: Vec<String> = given.iter().map(|v| format!("{} *= {v}", key(k))).collect();
                    format!("({})", each.join(" OR "))
                }
                false => format!("{} IN ({})", key(k), given.join(", ")),
            };
            let is_null = match k.whole {
                true => "false".to_string(),
                false => format!("{} IS NULL", key(k)),
            };
            Some(match (null, given.is_empty()) {
                (true, true) => format!("({is_null})"),
                (true, false) => format!("({is_null} OR {within})"),
                (false, _) => format!("({} AND {within})", k.not_null(&key(k))),
            })
        }
        Bound::Range { from, to } => {
            let not_null: Vec<String> = p.keys.iter().map(|k| k.not_null(&key(k))).collect();
            // From the first key on: past the lower bound and short of the upper one.
            fn side(
                keys: &[PartitionKey],
                datums: &[Datum],
                lower: bool,
                key: &dyn Fn(&PartitionKey) -> String,
                value: &dyn Fn(&PartitionKey, &str) -> String,
            ) -> String {
                let (Some(k), Some(d)) = (keys.first(), datums.first()) else {
                    return "true".to_string();
                };
                let v = match d {
                    Datum::MinValue => return if lower { "true" } else { "false" }.to_string(),
                    Datum::MaxValue => return if lower { "false" } else { "true" }.to_string(),
                    Datum::Value(v) => value(k, v),
                };
                // Under record_image_ops a record is ordered by its fields' images.
                let (strict, last, same) = match (lower, k.opclass == "record_image_ops") {
                    (true, false) => (">", ">=", "="),
                    (false, false) => ("<", "<", "="),
                    (true, true) => ("*>", "*>=", "*="),
                    (false, true) => ("*<", "*<", "*="),
                };
                match keys.len() {
                    1 => format!("{} {last} {v}", key(k)),
                    _ => format!(
                        "({} {strict} {v} OR ({} {same} {v} AND {}))",
                        key(k),
                        key(k),
                        side(&keys[1..], &datums[1..], lower, key, value)
                    ),
                }
            }
            let lower = side(&p.keys, from, true, &key, &value);
            let upper = side(&p.keys, to, false, &key, &value);
            Some(format!("({} AND {lower} AND {upper})", not_null.join(" AND ")))
        }
    }
}

/// The tables holding a table's rows: itself where it holds its own, else each partition under
/// it, at any depth.
pub(crate) fn leaves(catalog: &Catalog, table: &str) -> Vec<String> {
    let h = &catalog.hierarchy;
    match h.partitioned(table) {
        None => vec![table.to_string()],
        Some(_) => h
            .children(table)
            .flat_map(|i| leaves(catalog, &i.child))
            .collect(),
    }
}

/// A statement's own UPDATE or DELETE of a table that heads others, named without ONLY, as one
/// statement on each table holding its subtree's rows, its target that table alone under the
/// name the statement reads it by: the table's key, and the statements. None where the statement
/// is no such write.
pub(crate) fn per_table(catalog: &Catalog, sql: &str) -> Option<(String, Vec<String>)> {
    use sqlparser::tokenizer::Token;
    if catalog.hierarchy.inherits.is_empty() {
        return None;
    }
    let spans = crate::read::statement::spans(sql).ok()?;
    let solid: Vec<&(Token, usize, usize)> = spans
        .iter()
        .filter(|t| !matches!(t.0, Token::Whitespace(_) | Token::EOF))
        .collect();
    let word = |i: usize| match solid.get(i).map(|t| &t.0) {
        Some(Token::Word(w)) if w.quote_style.is_none() => Some(w.value.to_ascii_uppercase()),
        _ => None,
    };
    let k = match (word(0).as_deref(), word(1).as_deref()) {
        (Some("UPDATE"), _) => 1,
        (Some("DELETE"), Some("FROM")) => 2,
        _ => return None,
    };
    if word(k).as_deref() == Some("ONLY") {
        return None;
    }
    let part = |i: usize| match solid.get(i).map(|t| &t.0) {
        Some(Token::Word(w)) => Some(crate::catalog::ident(&sqlparser::ast::Ident {
            value: w.value.clone(),
            quote_style: w.quote_style,
            span: sqlparser::tokenizer::Span::empty(),
        })),
        _ => None,
    };
    let mut parts = vec![part(k)?];
    let mut end = k + 1;
    while solid.get(end).map(|t| &t.0) == Some(&Token::Period) {
        parts.push(part(end + 1)?);
        end += 2;
    }
    let star = solid.get(end).map(|t| &t.0) == Some(&Token::Mul);
    let after = end + usize::from(star);
    let Some(crate::path::Found::Own(key)) = catalog.relation_found(&parts.join(".")) else {
        return None;
    };
    if catalog.view_keyed(&key).is_some() || !catalog.hierarchy.heads(&key) {
        return None;
    }
    let aliased = match word(after).as_deref() {
        Some("AS") => true,
        Some("SET" | "WHERE" | "USING" | "RETURNING" | "FROM") => false,
        _ => matches!(solid.get(after).map(|t| &t.0), Some(Token::Word(_))),
    };
    let (from, to) = (solid[k].1, solid[after - 1].2);
    // The name the statement reads it by, and its RETURNING's star as the parent's columns, which a
    // table under it reads as its own.
    let by = match (aliased, word(after).as_deref()) {
        (true, Some("AS")) => part(after + 1)?,
        (true, _) => part(after)?,
        (false, _) => crate::path::parts(&key).1.to_string(),
    };
    let by = crate::read::calls::quote_ident(&by);
    let columns: Vec<String> = catalog
        .table(&key)?
        .own_columns()
        .iter()
        .map(|c| format!("{by}.{}", crate::read::calls::quote_ident(&c.name)))
        .collect();
    let mut tail = String::new();
    let mut copied = to;
    let mut depth = 0i32;
    let mut returning = false;
    for (j, s) in solid.iter().enumerate().skip(after) {
        match &s.0 {
            Token::LParen => depth += 1,
            Token::RParen => depth -= 1,
            _ => {}
        }
        if depth == 0 && word(j).as_deref() == Some("RETURNING") {
            returning = true;
            continue;
        }
        if !returning || depth != 0 {
            continue;
        }
        let item_start = matches!(solid.get(j - 1).map(|t| &t.0), Some(Token::Comma))
            || word(j - 1).as_deref() == Some("RETURNING");
        let item_end = |e: usize| {
            matches!(solid.get(e).map(|t| &t.0), None | Some(Token::Comma | Token::SemiColon))
        };
        let star = match &s.0 {
            Token::Mul if item_start && item_end(j + 1) => Some((s.1, s.2)),
            Token::Word(_)
                if item_start
                    && solid.get(j + 1).map(|t| &t.0) == Some(&Token::Period)
                    && solid.get(j + 2).map(|t| &t.0) == Some(&Token::Mul)
                    && item_end(j + 3)
                    && part(j).is_some_and(|n| crate::read::calls::quote_ident(&n) == by) =>
            {
                Some((s.1, solid[j + 2].2))
            }
            _ => None,
        };
        if let Some((a, b)) = star {
            tail.push_str(&sql[copied..a]);
            tail.push_str(&columns.join(", "));
            copied = b;
        }
    }
    tail.push_str(&sql[copied..]);
    let statements = held_under(catalog, &key)
        .iter()
        .map(|t| {
            let alias = match aliased {
                true => String::new(),
                false => format!(" AS {by}"),
            };
            format!("{}ONLY {}{alias}{tail}", &sql[..from], crate::path::spelled(t))
        })
        .collect();
    Some((key, statements))
}

/// A statement whose WITH holds an UPDATE or a DELETE of a table that heads others, named without
/// ONLY, as one statement: that query as one write on each table holding its subtree's rows
/// (`per_table`), each under a name no statement writes, and the query's own name the rows their
/// RETURNING gives together, in the tables' order. The tables each such write names, and the
/// statement; None where its WITH holds no such write.
pub(crate) fn with_per_table(catalog: &Catalog, sql: &str) -> Option<(Vec<String>, String)> {
    use sqlparser::tokenizer::Token;
    if catalog.hierarchy.inherits.is_empty() {
        return None;
    }
    let spans = crate::read::statement::spans(sql).ok()?;
    let solid: Vec<&(Token, usize, usize)> = spans
        .iter()
        .filter(|t| !matches!(t.0, Token::Whitespace(_) | Token::EOF))
        .collect();
    let word = |i: usize| match solid.get(i).map(|t| &t.0) {
        Some(Token::Word(w)) if w.quote_style.is_none() => Some(w.value.to_ascii_uppercase()),
        _ => None,
    };
    let token = |i: usize| solid.get(i).map(|t| &t.0);
    if word(0).as_deref() != Some("WITH") {
        return None;
    }
    // The place after the parenthesis that closes the one opened at `i`.
    let closed = |i: usize| -> Option<usize> {
        let mut depth = 0i32;
        for (j, t) in solid.iter().enumerate().skip(i) {
            match t.0 {
                Token::LParen => depth += 1,
                Token::RParen => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(j + 1);
                    }
                }
                _ => {}
            }
        }
        None
    };
    let mut i = 1 + usize::from(word(1).as_deref() == Some("RECURSIVE"));
    let mut roots = Vec::new();
    let mut swaps: Vec<(usize, usize, String)> = Vec::new();
    loop {
        // name [ ( columns ) ] AS [ [ NOT ] MATERIALIZED ] ( query )
        let Some(Token::Word(name)) = token(i) else { return None };
        let mut j = i + 1;
        let columns = match token(j) == Some(&Token::LParen) {
            true => {
                let end = closed(j)?;
                let c = &sql[solid[j].1..solid[end - 1].2];
                j = end;
                c
            }
            false => "",
        };
        if word(j).as_deref() != Some("AS") {
            return None;
        }
        j += 1;
        let marked = j;
        if word(j).as_deref() == Some("NOT") {
            j += 1;
        }
        if word(j).as_deref() == Some("MATERIALIZED") {
            j += 1;
        }
        if token(j) != Some(&Token::LParen) {
            return None;
        }
        let end = closed(j)?;
        let body = &sql[solid[j + 1].1..solid[end - 2].2];
        if matches!(word(j + 1).as_deref(), Some("UPDATE" | "DELETE")) {
            if let Some((key, writes)) = per_table(catalog, body) {
                let returns = {
                    let mut depth = 0i32;
                    (j + 1..end - 1).any(|k| {
                        match token(k) {
                            Some(Token::LParen) => depth += 1,
                            Some(Token::RParen) => depth -= 1,
                            _ => {}
                        }
                        depth == 0 && word(k).as_deref() == Some("RETURNING")
                    })
                };
                let named = crate::read::calls::quote_ident(&crate::catalog::ident(
                    &sqlparser::ast::Ident {
                        value: name.value.clone(),
                        quote_style: name.quote_style,
                        span: sqlparser::tokenizer::Span::empty(),
                    },
                ));
                let hidden = |k: usize| {
                    crate::read::calls::quote_ident(&format!("\u{5}{} {k}", name.value))
                };
                let arms: Vec<String> = writes
                    .iter()
                    .enumerate()
                    .map(|(k, w)| match (returns, k) {
                        (false, 0) => format!("{named} AS ({w})"),
                        _ => format!("{} AS ({w})", hidden(k)),
                    })
                    .collect();
                let mut with = arms.join(", ");
                if returns {
                    let read: Vec<String> =
                        (0..writes.len()).map(|k| format!("SELECT * FROM {}", hidden(k))).collect();
                    with.push_str(&format!(
                        ", {named}{columns} AS {}({})",
                        &sql[solid[marked].1..solid[j].1],
                        read.join(" UNION ALL ")
                    ));
                }
                swaps.push((solid[i].1, solid[end - 1].2, with));
                roots.push(key);
            }
        }
        if token(end) != Some(&Token::Comma) {
            break;
        }
        i = end + 1;
    }
    if swaps.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(sql.len() * 2);
    let mut copied = 0;
    for (from, to, with) in swaps {
        out.push_str(&sql[copied..from]);
        out.push_str(&with);
        copied = to;
    }
    out.push_str(&sql[copied..]);
    Some((roots, out))
}

/// What a question's condition says of one column: one of a list of values, NULL, or compared
/// with a value.
#[derive(Clone, Debug)]
enum Pin {
    In(Vec<String>),
    Null,
    Compared(&'static str, String),
}

/// A condition as alternatives, each the pins all of which hold; none where it says nothing that
/// shuts a table.
type Alternatives = Vec<Vec<(String, Pin)>>;

/// Whether a LEFT, RIGHT or FULL join stands in the FROM a table read at tokens `at` to `after`
/// lies in, at its own level.
fn outer_joined(t: &[sqlparser::tokenizer::Token], at: usize, after: usize) -> bool {
    use sqlparser::tokenizer::Token;
    let word = |i: usize| match t.get(i) {
        Some(Token::Word(w)) if w.quote_style.is_none() => Some(w.value.to_ascii_uppercase()),
        _ => None,
    };
    let outer = |i: usize| matches!(word(i).as_deref(), Some("LEFT" | "RIGHT" | "FULL"));
    let mut depth = 0i32;
    for i in (0..at).rev() {
        match &t[i] {
            Token::RParen => depth += 1,
            Token::LParen if depth == 0 => break,
            Token::LParen => depth -= 1,
            _ if depth == 0 && word(i).as_deref() == Some("FROM") => break,
            _ if depth == 0 && outer(i) => return true,
            _ => {}
        }
    }
    let mut depth = 0i32;
    for i in after..t.len() {
        match &t[i] {
            Token::LParen => depth += 1,
            Token::RParen if depth == 0 => break,
            Token::RParen => depth -= 1,
            Token::SemiColon if depth == 0 => break,
            _ if depth == 0 && matches!(word(i).as_deref(), Some("WHERE" | "GROUP" | "ORDER" | "LIMIT" | "UNION" | "INTERSECT" | "EXCEPT")) => break,
            _ if depth == 0 && outer(i) => return true,
            _ => {}
        }
    }
    false
}

/// The condition a table read at token `from` is read under, as written: the WHERE of the query
/// level its FROM lies in, where the table lies in that FROM's own list; none where it has none.
fn condition_after(
    t: &[sqlparser::tokenizer::Token],
    spans: &[&(sqlparser::tokenizer::Token, usize, usize)],
    sql: &str,
    from: usize,
) -> Option<String> {
    use sqlparser::tokenizer::Token;
    let word = |i: usize| match t.get(i) {
        Some(Token::Word(w)) if w.quote_style.is_none() => Some(w.value.to_ascii_uppercase()),
        _ => None,
    };
    let ends = |w: &str| {
        matches!(
            w,
            "GROUP" | "ORDER" | "LIMIT" | "OFFSET" | "FETCH" | "WINDOW" | "HAVING" | "UNION"
                | "INTERSECT" | "EXCEPT" | "RETURNING" | "FOR"
        )
    };
    let mut depth = 0i32;
    let mut i = from;
    let start = loop {
        match t.get(i)? {
            Token::LParen => depth += 1,
            Token::RParen if depth == 0 => return None,
            Token::RParen => depth -= 1,
            Token::SemiColon if depth == 0 => return None,
            _ if depth == 0 => match word(i).as_deref() {
                Some("WHERE") => break i + 1,
                Some(w) if ends(w) => return None,
                _ => {}
            },
            _ => {}
        }
        i += 1;
    };
    let mut end = start;
    let mut depth = 0i32;
    while let Some(tok) = t.get(end) {
        match tok {
            Token::LParen => depth += 1,
            Token::RParen if depth == 0 => break,
            Token::RParen => depth -= 1,
            Token::SemiColon if depth == 0 => break,
            _ if depth == 0 && word(end).as_deref().is_some_and(ends) => break,
            _ => {}
        }
        end += 1;
    }
    (end > start).then(|| sql[spans[start].1..spans[end - 1].2].to_string())
}

/// The tables of a table's subtree a question's condition leaves open, as 18.6's pruning leaves
/// them, and as its constraint exclusion leaves the tables of an inheritance tree; the table read
/// by the name `by`, `outer` where an outer join stands in its FROM; none where it shuts none.
fn opened(catalog: &Catalog, key: &str, by: &str, condition: &str, outer: bool) -> Option<Vec<String>> {
    let table = catalog.table(key)?;
    let e = parsed_condition(condition)?;
    let columns: Vec<&str> = table.own_columns().iter().map(|c| c.name.as_str()).collect();
    let mut alternatives = pins(&e, by, &columns, &keyed_exprs(catalog));
    // Beside an outer join, IS NULL may hold of a row the join makes where the table gives none.
    if outer {
        for a in &mut alternatives {
            a.retain(|(_, p)| !matches!(p, Pin::Null));
        }
    }
    if alternatives.iter().any(|a| a.is_empty()) {
        return None;
    }
    let mut open: Vec<String> = Vec::new();
    for pins in &alternatives {
        // NULL in a column that holds none: no row.
        if pins.iter().any(|(c, p)| {
            matches!(p, Pin::Null) && table.columns.iter().any(|x| x.name == *c && x.not_null)
        }) {
            continue;
        }
        open_under(catalog, key, pins, &mut open);
    }
    let held = held_under(catalog, key);
    let kept: Vec<String> = held.iter().filter(|t| open.contains(t)).cloned().collect();
    (kept.len() < held.len()).then_some(kept)
}

/// A condition as written, read as an expression.
fn parsed_condition(condition: &str) -> Option<sqlparser::ast::Expr> {
    sqlparser::parser::Parser::new(&sqlparser::dialect::PostgreSqlDialect {})
        .try_with_sql(condition)
        .ok()?
        .parse_expr()
        .ok()
}

/// Each partition key's expression as a condition writes it, and the name the pins give it.
fn keyed_exprs(catalog: &Catalog) -> Vec<(String, String)> {
    catalog
        .hierarchy
        .partitioned
        .iter()
        .flat_map(|p| p.keys.iter())
        .filter(|k| !k.whole)
        .filter_map(|k| {
            let e = parsed_condition(k.expr.as_deref()?)?;
            let text = expr_text(&e, "");
            Some((text.clone(), format!("\u{5}key {text}")))
        })
        .collect()
}

/// The name the pins give a partition key: its column's, or its expression's.
fn key_name(k: &PartitionKey) -> Option<String> {
    match (&k.column, &k.expr) {
        (Some(c), _) => Some(c.clone()),
        (None, Some(e)) if !k.whole => {
            Some(format!("\u{5}key {}", expr_text(&parsed_condition(e)?, "")))
        }
        _ => None,
    }
}

/// An expression's text as a key compares it: outer parentheses taken off, a column named alone,
/// its unquoted names in lower case, and a function of pg_catalog by its own name.
pub(crate) fn expr_text(e: &sqlparser::ast::Expr, by: &str) -> String {
    use sqlparser::ast::{Expr, Ident, ObjectNamePart};
    let mut e = e.clone();
    while let Expr::Nested(inner) = e {
        e = *inner;
    }
    let _ = sqlparser::ast::visit_expressions_mut(&mut e, |x| {
        let plain = |i: &Ident| match i.quote_style {
            None => Ident::new(i.value.to_lowercase()),
            Some(_) => i.clone(),
        };
        match x {
            Expr::Identifier(i) => *i = plain(i),
            Expr::CompoundIdentifier(p) if p.len() == 2 && crate::catalog::ident(&p[0]) == by => {
                *x = Expr::Identifier(plain(&p[1]));
            }
            Expr::Function(f) => {
                if let [ObjectNamePart::Identifier(s), ObjectNamePart::Identifier(n)] = f.name.0.as_slice() {
                    if s.value.eq_ignore_ascii_case("pg_catalog") {
                        f.name.0 = vec![ObjectNamePart::Identifier(plain(n))];
                    }
                }
                if let [ObjectNamePart::Identifier(n)] = f.name.0.as_mut_slice() {
                    *n = plain(n);
                }
            }
            _ => {}
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
    e.to_string()
}

/// A condition's alternatives over the columns of a table read by the name `by`, and over the
/// partition keys' expressions `exprs` names.
fn pins(e: &sqlparser::ast::Expr, by: &str, columns: &[&str], exprs: &[(String, String)]) -> Alternatives {
    use sqlparser::ast::{BinaryOperator as B, Expr};
    let column = |e: &Expr| -> Option<String> {
        let name = match e {
            Expr::Identifier(i) => crate::catalog::ident(i),
            Expr::CompoundIdentifier(p) if p.len() == 2 && crate::catalog::ident(&p[0]) == by => {
                crate::catalog::ident(&p[1])
            }
            e if !exprs.is_empty() => {
                let text = expr_text(e, by);
                return exprs.iter().find(|(x, _)| *x == text).map(|(_, n)| n.clone());
            }
            _ => return None,
        };
        columns.contains(&name.as_str()).then_some(name)
    };
    let literal = |e: &Expr| -> Option<String> {
        let plain = |e: &Expr| match e {
            Expr::Value(v) => !matches!(v.value, sqlparser::ast::Value::Placeholder(_) | sqlparser::ast::Value::Null),
            Expr::TypedString { .. } => true,
            Expr::UnaryOp { op: sqlparser::ast::UnaryOperator::Minus, expr } => {
                matches!(**expr, Expr::Value(_))
            }
            _ => false,
        };
        match e {
            Expr::Cast { expr, .. } if plain(expr) => Some(e.to_string()),
            e if plain(e) => Some(e.to_string()),
            _ => None,
        }
    };
    let nothing: Alternatives = vec![Vec::new()];
    match e {
        Expr::Nested(e) => pins(e, by, columns, exprs),
        Expr::BinaryOp { left, op: B::And, right } => {
            let (l, r) = (pins(left, by, columns, exprs), pins(right, by, columns, exprs));
            if l.len() * r.len() > 64 {
                return nothing;
            }
            l.iter()
                .flat_map(|a| r.iter().map(move |b| a.iter().chain(b).cloned().collect()))
                .collect()
        }
        Expr::BinaryOp { left, op: B::Or, right } => {
            let (l, r) = (pins(left, by, columns, exprs), pins(right, by, columns, exprs));
            match l.iter().chain(&r).any(|a| a.is_empty()) || l.len() + r.len() > 64 {
                true => nothing,
                false => l.into_iter().chain(r).collect(),
            }
        }
        Expr::BinaryOp { left, op, right } => {
            let flipped = |op: &B| match op {
                B::Lt => Some((">", "<")),
                B::LtEq => Some((">=", "<=")),
                B::Gt => Some(("<", ">")),
                B::GtEq => Some(("<=", ">=")),
                B::Eq => Some(("=", "=")),
                _ => None,
            };
            let Some((back, ahead)) = flipped(op) else {
                return nothing;
            };
            let (c, v, op) = match (column(left), literal(right), column(right), literal(left)) {
                (Some(c), Some(v), _, _) => (c, v, ahead),
                (_, _, Some(c), Some(v)) => (c, v, back),
                _ => return nothing,
            };
            vec![vec![(c, match op {
                "=" => Pin::In(vec![v]),
                op => Pin::Compared(op, v),
            })]]
        }
        Expr::InList { expr, list, negated: false } => {
            let values: Option<Vec<String>> = list.iter().map(literal).collect();
            match (column(expr), values) {
                (Some(c), Some(v)) if !v.is_empty() => vec![vec![(c, Pin::In(v))]],
                _ => nothing,
            }
        }
        Expr::IsNull(e) => match column(e) {
            Some(c) => vec![vec![(c, Pin::Null)]],
            None => nothing,
        },
        Expr::Between { expr, negated: false, low, high } => {
            match (column(expr), literal(low), literal(high)) {
                (Some(c), Some(l), Some(h)) => {
                    vec![vec![(c.clone(), Pin::Compared(">=", l)), (c, Pin::Compared("<=", h))]]
                }
                _ => nothing,
            }
        }
        _ => nothing,
    }
}

/// The tables holding rows under `table` that the pins leave open, at any depth.
fn open_under(catalog: &Catalog, table: &str, pins: &[(String, Pin)], open: &mut Vec<String>) {
    let h = &catalog.hierarchy;
    let Some(p) = h.partitioned(table) else {
        for t in held_under(catalog, table) {
            if !open.contains(&t) && !check_shut(catalog, &t, pins) {
                open.push(t);
            }
        }
        return;
    };
    let children: Vec<&Inherit> = h.children(table).collect();
    for i in &children {
        let shut = match &i.bound {
            Some(Bound::Default) => default_shut(catalog, p, &children, pins),
            Some(b) => bound_shut(catalog, p, b, pins),
            None => false,
        };
        if !shut {
            open_under(catalog, &i.child, pins, open);
        }
    }
}

/// Whether a table's own constraints refute every row the pins allow, as 18.6's constraint
/// exclusion refutes a member of an inheritance tree or a partition: a NOT NULL column pinned to
/// NULL, or a validated CHECK each of whose alternatives contradicts them.
fn check_shut(catalog: &Catalog, table: &str, pins: &[(String, Pin)]) -> bool {
    let Some(t) = catalog.table(table) else {
        return false;
    };
    let column = |c: &str| t.own_columns().iter().find(|x| x.name == c);
    if pins
        .iter()
        .any(|(c, p)| matches!(p, Pin::Null) && column(c).is_some_and(|x| x.not_null))
    {
        return true;
    }
    let columns: Vec<&str> = t.own_columns().iter().map(|c| c.name.as_str()).collect();
    let by = crate::path::parts(table).1;
    t.checks.iter().filter(|k| k.valid && k.enforced).any(|k| {
        let alternatives = self::pins(&k.expr, by, &columns, &[]);
        !alternatives.iter().any(|a| a.is_empty())
            && alternatives.iter().all(|a| {
                a.iter().any(|(c, held)| {
                    let Some(x) = column(c) else { return false };
                    let cmp = |l: &str, op: &str, r: &str| {
                        compared_as(catalog, x.ty, x.collation.as_deref(), l, op, r)
                    };
                    pins.iter().filter(|(q, _)| q == c).any(|(_, asked)| contradicts(&cmp, asked, held))
                })
            })
    })
}

/// Whether no value meets both what a condition asks of a column and what a CHECK holds of it,
/// a CHECK passing a NULL.
fn contradicts(cmp: &dyn Fn(&str, &str, &str) -> Option<bool>, asked: &Pin, held: &Pin) -> bool {
    let fails = |v: &str, p: &Pin| match p {
        Pin::In(ws) => ws.iter().all(|w| cmp(v, "=", w) == Some(false)),
        Pin::Compared(op, w) => cmp(v, op, w) == Some(false),
        Pin::Null => true,
    };
    let lower = |op: &str| matches!(op, ">" | ">=");
    match (asked, held) {
        (Pin::Null, _) => false,
        (Pin::In(vs), p) => vs.iter().all(|v| fails(v, p)),
        (p @ Pin::Compared(..), Pin::In(ws)) => ws.iter().all(|w| fails(w, p)),
        (Pin::Compared(..), Pin::Null) => true,
        (Pin::Compared(a_op, a), Pin::Compared(h_op, h)) => {
            let apart = |lo: &str, lo_op: &str, hi: &str, hi_op: &str| {
                cmp(lo, ">", hi) == Some(true)
                    || (cmp(lo, "=", hi) == Some(true) && (lo_op == ">" || hi_op == "<"))
            };
            match (lower(a_op), lower(h_op)) {
                (true, false) => apart(a, a_op, h, h_op),
                (false, true) => apart(h, h_op, a, a_op),
                _ => false,
            }
        }
    }
}

/// The one column a partitioned table is keyed by, where it is keyed by one column and a
/// collation that compares as its bytes do.
fn one_column(catalog: &Catalog, p: &Partitioned) -> Option<String> {
    let [k] = p.keys.as_slice() else {
        return None;
    };
    keyed_plainly(catalog, k).then(|| key_name(k)).flatten()
}

/// Whether a key is a column or an expression of its columns under a deterministic collation, or
/// one of a type that takes none.
fn keyed_plainly(catalog: &Catalog, k: &PartitionKey) -> bool {
    key_name(k).is_some()
        && k.collated.as_deref().is_none_or(|n| {
            !catalog
                .collations
                .iter()
                .any(|c| crate::oids::full(&c.name) == crate::oids::full(n) && !c.deterministic)
        })
}

/// Whether a comparison of two values of a key's type holds, read as a constant; none where it
/// cannot be read.
fn compared(catalog: &Catalog, k: &PartitionKey, left: &str, op: &str, right: &str) -> Option<bool> {
    compared_as(catalog, k.ty, k.collation.as_deref(), left, op, right)
}

/// Whether a comparison of two values of a type, under a collation where one is named, holds,
/// read as a constant; none where it cannot be read.
fn compared_as(
    catalog: &Catalog,
    ty: crate::catalog::ColumnType,
    collation: Option<&str>,
    left: &str,
    op: &str,
    right: &str,
) -> Option<bool> {
    let ty = ty.pg_name();
    let collate = collation
        .map(|c| format!(" COLLATE {}", crate::path::spelled(c)))
        .unwrap_or_default();
    let text = format!("CAST({left} AS {ty}){collate} {op} CAST({right} AS {ty}){collate}");
    let e = sqlparser::parser::Parser::new(&sqlparser::dialect::PostgreSqlDialect {})
        .try_with_sql(&text)
        .ok()?
        .parse_expr()
        .ok()?;
    match crate::read::pipeline::eval_on(&e, &[], &[], catalog.release, &Default::default()).ok()? {
        crate::read::pipeline::Value::Bool(b) => Some(b),
        _ => None,
    }
}

/// A bound's value as a literal of its key's type.
fn bound_literal(v: &str) -> String {
    format!("'{}'", v.replace('\'', "''"))
}

/// Whether the pins shut a partition of `p` under `bound`: no value they allow lies within it.
fn bound_shut(catalog: &Catalog, p: &Partitioned, bound: &Bound, pins: &[(String, Pin)]) -> bool {
    match bound {
        Bound::Hash { modulus, remainder } => hash_shut(catalog, p, *modulus, *remainder, pins),
        Bound::List(values) => {
            let Some(c) = one_column(catalog, p) else {
                return false;
            };
            let k = &p.keys[0];
            pins.iter().filter(|(x, _)| *x == c).any(|(_, pin)| match pin {
                Pin::Null => !values.iter().any(Option::is_none),
                Pin::In(vs) => vs.iter().all(|v| {
                    !values.iter().flatten().any(|b| {
                        compared(catalog, k, v, "=", &bound_literal(b)) != Some(false)
                    })
                }),
                Pin::Compared(op, v) => !values.iter().flatten().any(|b| {
                    compared(catalog, k, &bound_literal(b), op, v) != Some(false)
                }),
            })
        }
        Bound::Range { from, to } => {
            let Some(k) = p.keys.first().filter(|k| keyed_plainly(catalog, k)) else {
                return false;
            };
            let c = key_name(k).unwrap_or_default();
            let one = p.keys.len() == 1;
            let edge = |d: Option<&Datum>| match d {
                Some(Datum::Value(v)) => Some(bound_literal(v)),
                _ => None,
            };
            let (lo, hi) = (edge(from.first()), edge(to.first()));
            // A value below the lower bound, or past the upper one: the upper one taken where
            // the keys after the first may still lie short of it.
            let outside = |v: &str| {
                lo.as_ref().is_some_and(|lo| compared(catalog, k, v, "<", lo) == Some(true))
                    || hi.as_ref().is_some_and(|hi| {
                        compared(catalog, k, v, if one { ">=" } else { ">" }, hi) == Some(true)
                    })
            };
            pins.iter().filter(|(x, _)| *x == c).any(|(_, pin)| match pin {
                Pin::Null => true,
                Pin::In(vs) => vs.iter().all(|v| outside(v)),
                Pin::Compared(op, v) if one => match *op {
                    ">" | ">=" => hi.as_ref().is_some_and(|hi| compared(catalog, k, hi, "<=", v) == Some(true)),
                    "<" => lo.as_ref().is_some_and(|lo| compared(catalog, k, lo, ">=", v) == Some(true)),
                    "<=" => lo.as_ref().is_some_and(|lo| compared(catalog, k, lo, ">", v) == Some(true)),
                    _ => false,
                },
                Pin::Compared(..) => false,
            })
        }
        Bound::Default => false,
    }
}

/// Whether the pins shut a hash partition: each key held to values, none of whose rows' hash
/// lies in it.
fn hash_shut(catalog: &Catalog, p: &Partitioned, modulus: i32, remainder: i32, pins: &[(String, Pin)]) -> bool {
    let mut each: Vec<Vec<Option<String>>> = Vec::new();
    for k in &p.keys {
        if !keyed_plainly(catalog, k) {
            return false;
        }
        let c = key_name(k).unwrap_or_default();
        let c = c.as_str();
        let given = pins.iter().find_map(|(x, pin)| match pin {
            Pin::In(vs) if x == c => Some(vs.iter().map(|v| canonical(catalog, k, v)).collect::<Option<Vec<_>>>()),
            Pin::Null if x == c => Some(Some(vec![None])),
            _ => None,
        });
        match given.flatten() {
            Some(vs) => each.push(vs),
            None => return false,
        }
    }
    let mut rows: Vec<Vec<Option<String>>> = vec![Vec::new()];
    for vs in &each {
        rows = rows
            .iter()
            .flat_map(|r| vs.iter().map(move |v| r.iter().cloned().chain([v.clone()]).collect()))
            .collect();
        if rows.len() > 64 {
            return false;
        }
    }
    rows.iter().all(|r| {
        let keys: Vec<crate::hashed::Keyed> =
            p.keys.iter().zip(r).map(|(k, v)| (k.ty, v.as_deref(), None)).collect();
        matches!(crate::hashed::satisfies(&keys, modulus, remainder), Ok(false))
    })
}

/// A literal as its key's type writes it: its text after the cast, as a hash reads it.
fn canonical(catalog: &Catalog, k: &PartitionKey, v: &str) -> Option<Option<String>> {
    let text = format!("CAST({v} AS {})", k.ty.pg_name());
    let e = sqlparser::parser::Parser::new(&sqlparser::dialect::PostgreSqlDialect {})
        .try_with_sql(&text)
        .ok()?
        .parse_expr()
        .ok()?;
    let value = crate::read::pipeline::eval_on(&e, &[], &[], catalog.release, &Default::default()).ok()?;
    let d = crate::read::fill::assign_value(value, k.ty, "").ok()?;
    Some(match d {
        crate::read::statement::Datum::Null => None,
        d => Some(crate::composed::scalar_out(k.ty, &d)),
    })
}

/// Whether the pins shut a default partition: each value they allow lies in a sibling, or the
/// range they allow lies within the siblings' bounds end to end.
fn default_shut(catalog: &Catalog, p: &Partitioned, children: &[&Inherit], pins: &[(String, Pin)]) -> bool {
    let Some(c) = one_column(catalog, p) else {
        return false;
    };
    let k = &p.keys[0];
    let siblings: Vec<&Bound> = children
        .iter()
        .filter_map(|i| i.bound.as_ref())
        .filter(|b| **b != Bound::Default)
        .collect();
    let taken = |pin: Pin| {
        siblings
            .iter()
            .any(|b| !bound_shut(catalog, p, b, &[(c.clone(), pin.clone())]))
    };
    let mine: Vec<&Pin> = pins.iter().filter(|(x, _)| *x == c).map(|(_, p)| p).collect();
    if mine.iter().any(|pin| match pin {
        Pin::In(vs) => vs.iter().all(|v| taken(Pin::In(vec![v.clone()]))),
        Pin::Null => p.strategy == Strategy::List && taken(Pin::Null),
        Pin::Compared(..) => false,
    }) {
        return true;
    }
    // A range's: from the lowest value allowed on, each sibling taking up where one ends.
    if p.strategy != Strategy::Range {
        return false;
    }
    let lower = mine.iter().find_map(|pin| match pin {
        Pin::Compared(op @ (">" | ">="), v) => Some((*op, v.clone())),
        _ => None,
    });
    let upper = mine.iter().find_map(|pin| match pin {
        Pin::Compared(op @ ("<" | "<="), v) => Some((*op, v.clone())),
        _ => None,
    });
    if lower.is_none() && upper.is_none() {
        return false;
    }
    let ranges: Vec<(Option<String>, Option<String>)> = siblings
        .iter()
        .filter_map(|b| match b {
            Bound::Range { from, to } => Some((
                match from.first() {
                    Some(Datum::Value(v)) => Some(bound_literal(v)),
                    _ => None,
                },
                match to.first() {
                    Some(Datum::Value(v)) => Some(bound_literal(v)),
                    _ => None,
                },
            )),
            _ => None,
        })
        .collect();
    // Where the values allowed begin: a sibling must hold that value, or reach below it.
    let mut at = lower.map(|(_, v)| v);
    for _ in 0..=ranges.len() {
        let holds = ranges.iter().find(|(lo, hi)| {
            let from = match (lo, &at) {
                (None, _) => true,
                (Some(_), None) => false,
                (Some(lo), Some(a)) => compared(catalog, k, lo, "<=", a) == Some(true),
            };
            let past = match (hi, &at) {
                (None, _) => true,
                (Some(_), None) => false,
                (Some(hi), Some(a)) => compared(catalog, k, hi, ">", a) == Some(true),
            };
            from && past
        });
        let Some((_, hi)) = holds else {
            return false;
        };
        let Some(hi) = hi else {
            return true;
        };
        if let Some((op, u)) = &upper {
            let beyond = match *op {
                "<" => compared(catalog, k, hi, ">=", u),
                _ => compared(catalog, k, hi, ">", u),
            };
            if beyond == Some(true) {
                return true;
            }
        }
        at = Some(hi.clone());
    }
    false
}
