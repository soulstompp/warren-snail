//! A CREATE TABLE naming PARTITION OF, INHERITS or PARTITION BY, read as 18.6 reads it: written
//! as the plain CREATE TABLE of the columns and constraints it takes from its parents and those it
//! writes, then placed in its hierarchy once made; and ALTER TABLE's ATTACH and DETACH PARTITION,
//! INHERIT and NO INHERIT.

use super::*;
use crate::hierarchy::{Bound, Datum, Inherit, Local, PartitionKey, Partitioned, Strategy};
use crate::read::calls::quote_ident as q;

/// What a CREATE TABLE writes of a hierarchy, kept while the plain table is made.
#[derive(Default)]
pub(super) struct Placed {
    /// The partitioned table it is a partition of, by its key, and its bound's words.
    of: Option<(String, Vec<Token>)>,
    /// The tables INHERITS names, by their keys, in the order written.
    inherits: Vec<String>,
    /// PARTITION BY's strategy as written, and its keys' words.
    by: Option<(String, Vec<Vec<Token>>)>,
    /// The columns and constraints it writes of its own, by name.
    local: Local,
    /// The statements that make the partitioned table's keys and indexes on the partition.
    after: Vec<String>,
}

impl Placed {
    /// Whether it makes a partitioned table.
    pub(super) fn partitioned(&self) -> bool {
        self.by.is_some()
    }
}

/// A column a table takes from its parents, as written in its plain CREATE TABLE.
struct Taken {
    name: String,
    /// Its type, where a parent gives it.
    ty: Option<ColumnType>,
    /// Its name, type and collation, as written.
    typed: String,
    /// The name of the NOT NULL it takes.
    not_null: Option<String>,
    default: Option<String>,
    generated: Option<String>,
    /// What its own statement writes of it.
    own: Option<String>,
}

/// The refusal of a hierarchy reaching into another snail.
fn elsewhere_refused(what: &str, written: &str, schema: &str) -> Error {
    Error::new(format!(
        "{what} is refused: {written} lies in the snail of schema \"{schema}\", and a hierarchy \
         lies whole in one snail"
    ))
}

/// Tokens as they read again as themselves, a space between each.
fn words_of(tokens: &[Token]) -> String {
    tokens.iter().map(token_written).collect::<Vec<_>>().join(" ")
}

/// Tokens of SQL text, as `Cursor::new` reads them.
fn tokens_of(sql: &str) -> Result<Vec<Token>> {
    let t = crate::read::image::read_plain(sql)?;
    Ok(Cursor::new(&t).t)
}

/// A table's row type: its own columns, each as a field, as a statement reading the table's whole
/// row types it.
pub(super) fn row_type(t: &super::Declared) -> ColumnType {
    let fields = t
        .own_columns()
        .iter()
        .map(|c| crate::composed::Field {
            domain: c.domain.clone(),
            ..crate::composed::Field::new(&c.name, c.ty)
        })
        .collect();
    crate::composed::type_of(crate::composed::Composed::Record { name: t.name.clone(), fields })
}

/// A syntax error at the token the cursor stands on.
fn syntax_at(c: &Cursor) -> Error {
    match c.peek() {
        Some(t) => Error::coded("42601", format!("syntax error at or near \"{t}\"")),
        None => Error::coded("42601", "syntax error at end of input"),
    }
}

impl Draft {
    /// The key of a parent a hierarchy names: refused where it lies in another snail, or where no
    /// table of that name stands.
    fn parent_key(&self, written: &str, what: &str) -> Result<String> {
        let key = self.relation_key(written);
        if self.table(&key).is_some() {
            return Ok(key);
        }
        if let Some((schema, _)) = written.rsplit_once('.') {
            if is_beside(schema) || self.own.as_deref().is_some_and(|o| o != schema) {
                return Err(elsewhere_refused(what, written, schema));
            }
        }
        Err(Error::coded("42P01", format!("relation \"{written}\" does not exist")))
    }

    /// A CREATE TABLE naming PARTITION OF, INHERITS or PARTITION BY, written as the plain CREATE
    /// TABLE it makes, with what it writes of its hierarchy; none for any other statement.
    pub(super) fn placed(&self, tokens: &[Token]) -> Result<Option<(Vec<Token>, Placed, Vec<String>)>> {
        let mut c = Cursor::new(tokens);
        if !c.kws(&["CREATE", "TABLE"]) {
            return Ok(None);
        }
        c.kws(&["IF", "NOT", "EXISTS"]);
        let name = c.name()?;
        let head = c.t[..c.i].to_vec();
        let what = format!("CREATE TABLE {name}");
        let mut placed = Placed::default();
        let elements;
        if c.kws(&["PARTITION", "OF"]) {
            let written_parent = c.name()?;
            let parent = self.parent_key(&written_parent, &what)?;
            if self.hierarchy.partitioned(&parent).is_none() {
                return Err(Error::coded(
                    "42P17",
                    format!("\"{}\" is not partitioned", bare(&parent)),
                ));
            }
            elements = match c.peek() == Some(&Token::LParen) {
                true => c.items()?,
                false => Vec::new(),
            };
            let start = c.i;
            if !c.kw("DEFAULT") {
                if !c.kws(&["FOR", "VALUES"]) {
                    return Err(syntax_at(&c));
                }
                if c.kw("IN") || c.kw("WITH") {
                    c.group()?;
                } else if c.kw("FROM") {
                    c.group()?;
                    c.expect("TO")?;
                    c.group()?;
                } else {
                    return Err(syntax_at(&c));
                }
            }
            placed.of = Some((parent, c.t[start..c.i].to_vec()));
        } else if c.peek() == Some(&Token::LParen) {
            elements = c.items()?;
            if c.kw("INHERITS") {
                let open = c.i;
                for item in c.items()? {
                    let mut p = Cursor { t: item, i: 0 };
                    let written_parent = p.name()?;
                    if !p.done() {
                        let rest = Cursor { t: c.t[open..].to_vec(), i: 0 };
                        return Err(syntax_at(&rest));
                    }
                    let parent = self.parent_key(&written_parent, &what)?;
                    if placed.inherits.contains(&parent) {
                        return Err(Error::coded(
                            "42P07",
                            format!("relation \"{}\" would be inherited from more than once", bare(&parent)),
                        ));
                    }
                    if self.hierarchy.partitioned(&parent).is_some() {
                        return Err(Error::coded(
                            "42809",
                            format!("cannot inherit from partitioned table \"{}\"", bare(&parent)),
                        ));
                    }
                    if self.hierarchy.bound(&parent).is_some() {
                        return Err(Error::coded(
                            "42809",
                            format!("cannot inherit from partition \"{}\"", bare(&parent)),
                        ));
                    }
                    placed.inherits.push(parent);
                }
            }
        } else {
            return Ok(None);
        }
        if c.kws(&["PARTITION", "BY"]) {
            let strategy = c.ident()?;
            let keys = c.items()?;
            placed.by = Some((strategy, keys));
        }
        if placed.of.is_none() && placed.inherits.is_empty() && placed.by.is_none() {
            return Ok(None);
        }
        if placed.by.is_some() && !placed.inherits.is_empty() {
            return Err(Error::coded(
                "42P17",
                "cannot create partitioned table as inheritance child",
            ));
        }
        let rest = c.t[c.i..].to_vec();
        let (body, notices) = self.placed_body(&name, &elements, &mut placed)?;
        let mut out = head;
        out.push(Token::LParen);
        for (n, element) in body.iter().enumerate() {
            if n > 0 {
                out.push(Token::Comma);
            }
            out.extend(tokens_of(element)?);
        }
        out.push(Token::RParen);
        out.extend(rest);
        Ok(Some((out, placed, notices)))
    }

    /// The columns and constraints a table under its parents writes in its plain CREATE TABLE:
    /// each parent's columns in turn, merged by name, then its own; each parent's CHECKs but those
    /// NO INHERIT, then its own; for a partition, the partitioned table's keys and indexes made on
    /// it once it is made.
    fn placed_body(
        &self,
        name: &str,
        elements: &[Vec<Token>],
        placed: &mut Placed,
    ) -> Result<(Vec<String>, Vec<String>)> {
        let mut notices = Vec::new();
        let parents: Vec<String> = match &placed.of {
            Some((p, _)) => vec![p.clone()],
            None => placed.inherits.clone(),
        };
        let partition = placed.of.is_some();
        let mut taken: Vec<Taken> = Vec::new();
        let mut checks: Vec<(String, String, String)> = Vec::new();
        for p in &parents {
            let t = self.table(p).expect("a parent found");
            for (i, col) in t.columns.iter().enumerate().filter(|(_, c)| !c.is_keyed()) {
                let mut typed = format!("{} {}", q(&col.name), written_type(col));
                if let Some(k) = &col.collation {
                    let k = match k.split_once('.') {
                        Some((s, o)) => format!("{}.{}", q(s), q(o)),
                        None => q(k),
                    };
                    typed.push_str(&format!(" COLLATE {k}"));
                }
                let not_null = col.not_null.then(|| t.not_null_name(i));
                let default = col.default.as_ref().map(|e| e.to_string());
                let generated = col.generated.as_ref().map(|g| {
                    format!(
                        "GENERATED ALWAYS AS ({}) {}",
                        g.expr,
                        if g.stored { "STORED" } else { "VIRTUAL" }
                    )
                });
                match taken.iter_mut().find(|x| x.name == col.name) {
                    Some(x) => {
                        notices.push(format!(
                            "merging multiple inherited definitions of column \"{}\"",
                            col.name
                        ));
                        if x.ty != Some(col.ty) {
                            return Err(Error::coded(
                                "42804",
                                format!(
                                    "inherited column \"{}\" has a type conflict\nDETAIL:  {} versus {}",
                                    col.name,
                                    x.ty.map(|t| t.pg_name()).unwrap_or_default(),
                                    col.ty.pg_name()
                                ),
                            ));
                        }
                        x.not_null = x.not_null.take().or(not_null);
                        x.default = x.default.take().or(default);
                    }
                    None => taken.push(Taken {
                        name: col.name.clone(),
                        ty: Some(col.ty),
                        typed,
                        not_null,
                        default,
                        generated,
                        own: None,
                    }),
                }
            }
            for k in &t.checks {
                if self.hierarchy.no_inherits(&t.name, &k.name) {
                    continue;
                }
                let unenforced = if k.enforced { "" } else { " NOT ENFORCED" };
                if !checks.iter().any(|(n, _, _)| *n == k.name) {
                    checks.push((
                        k.name.clone(),
                        format!("CONSTRAINT {} CHECK ({}){unenforced}", q(&k.name), crate::read::image::written(&k.expr)),
                        k.expr.to_string(),
                    ));
                }
            }
        }
        let mut own_columns: Vec<String> = Vec::new();
        let mut constraints: Vec<String> = Vec::new();
        for element in elements {
            let mut e = Cursor { t: element.clone(), i: 0 };
            let constraint = ["CONSTRAINT", "PRIMARY", "UNIQUE", "CHECK", "FOREIGN", "EXCLUDE", "LIKE"]
                .iter()
                .any(|k| e.is(k));
            if constraint {
                let mut k = Cursor { t: element.clone(), i: 0 };
                let named = match k.kw("CONSTRAINT") {
                    true => Some(k.ident()?),
                    false => None,
                };
                let text = words_of(element);
                // A CHECK of a parent's name is merged with it.
                if let Some(n) = &named {
                    if let Some(at) = checks.iter().position(|(c, _, _)| c == n) {
                        let own = Cursor { t: element.clone(), i: k.i + 1 }.group().ok();
                        let same = own.map(|g| expression(&g).map(|e| e.to_string()));
                        if same.and_then(|s| s.ok()).as_deref() != Some(checks[at].2.as_str()) {
                            return Err(Error::coded(
                                "42710",
                                format!(
                                    "constraint \"{n}\" for relation \"{}\" already exists",
                                    bare(name)
                                ),
                            ));
                        }
                        notices.push(format!("merging constraint \"{n}\" with inherited definition"));
                        if !partition {
                            placed.local.constraints.push(n.clone());
                        }
                        continue;
                    }
                }
                constraints.push(text);
                continue;
            }
            let column = e.ident()?;
            if own_columns.contains(&column) {
                return Err(Error::coded(
                    "42701",
                    format!("column \"{column}\" specified more than once"),
                ));
            }
            own_columns.push(column.clone());
            let newcol = own_columns.len();
            if partition {
                // A partition's columns are all its partitioned table's; it writes only options.
                e.kws(&["WITH", "OPTIONS"]);
                let Some(x) = taken.iter_mut().find(|x| x.name == column) else {
                    return Err(Error::coded("42703", format!("column \"{column}\" does not exist")));
                };
                x.own = Some(words_of(&e.t[e.i..]));
                continue;
            }
            placed.local.columns.push(column.clone());
            let Some(at) = taken.iter().position(|x| x.name == column) else {
                taken.push(Taken {
                    name: column.clone(),
                    ty: None,
                    typed: words_of(element),
                    not_null: None,
                    default: None,
                    generated: None,
                    own: None,
                });
                continue;
            };
            notices.push(match at + 1 == newcol {
                true => format!("merging column \"{column}\" with inherited definition"),
                false => format!(
                    "moving and merging column \"{column}\" with inherited definition\nDETAIL:  \
                     User-specified column moved to the position of the inherited column."
                ),
            });
            let dt = e.data_type()?;
            let (ty, _) = self.held(&dt, &format!("{name}.{column}"))?;
            if Some(ty) != taken[at].ty {
                let theirs = taken[at].ty.map(|t| t.pg_name()).unwrap_or_default();
                return Err(Error::coded(
                    "42804",
                    format!(
                        "column \"{column}\" has a type conflict\nDETAIL:  {theirs} versus {}",
                        ty.pg_name()
                    ),
                ));
            }
            taken[at].own = Some(words_of(&e.t[e.i..]));
        }

        let mut body: Vec<String> = Vec::new();
        for x in &taken {
            let own = x.own.as_deref().unwrap_or("");
            let upper = own.to_ascii_uppercase();
            let mut d = x.typed.clone();
            let own_not_null = upper.split_whitespace().collect::<Vec<_>>().windows(2).any(|w| w == ["NOT", "NULL"]);
            if let (Some(n), false) = (&x.not_null, own_not_null) {
                d.push_str(&format!(" CONSTRAINT {} NOT NULL", q(n)));
            }
            let own_default = upper.split_whitespace().any(|w| w == "DEFAULT");
            match (&x.default, &x.generated, own_default) {
                (Some(e), None, false) => d.push_str(&format!(" DEFAULT {e}")),
                (_, Some(g), _) => d.push_str(&format!(" {g}")),
                _ => {}
            }
            if !own.is_empty() {
                d.push(' ');
                d.push_str(own);
            }
            body.push(d);
        }
        body.extend(checks.into_iter().map(|(_, c, _)| c));
        body.extend(constraints);
        // A partition takes its partitioned table's keys and indexes, made on it once it is.
        if let Some((parent, _)) = &placed.of {
            let t = self.table(parent).expect("a parent found");
            let new = match name.split_once('.') {
                Some((s, o)) => format!("{}.{}", q(s), q(o)),
                None => q(name),
            };
            for k in t.keys() {
                placed.after.push(self.key_written(t, k, &new));
            }
        }
        Ok((body, notices))
    }

    /// The table `key` just made placed in its hierarchy: its partition key read where it is
    /// partitioned, its bound where it is a partition, its parents where it inherits; then a
    /// partition's keys and indexes made on it.
    pub(super) fn place(&mut self, key: &str, placed: Placed) -> Result<Vec<String>> {
        let mut notices = Vec::new();
        let partitioned = match &placed.by {
            Some((strategy, keys)) => Some(self.partition_key(key, strategy, keys)?),
            None => None,
        };
        let bound = match &placed.of {
            Some((parent, words)) => Some(self.bound_read(key, parent, words)?),
            None => None,
        };
        let parents: Vec<String> = match &placed.of {
            Some((p, _)) => vec![p.clone()],
            None => placed.inherits.clone(),
        };
        // Its own constraints: those it writes, but for what it takes from its parents unmerged.
        let mut local = Local {
            table: key.to_string(),
            ..placed.local
        };
        let not_nulls = |d: &Declared| -> Vec<String> {
            d.columns
                .iter()
                .enumerate()
                .filter(|(_, c)| c.not_null && !c.is_keyed())
                .map(|(i, _)| d.not_null_name(i))
                .collect()
        };
        let mut inherited: Vec<String> = Vec::new();
        for p in parents.iter().filter_map(|p| self.table(p)) {
            inherited.extend(
                p.checks
                    .iter()
                    .filter(|k| !self.hierarchy.no_inherits(&p.name, &k.name))
                    .map(|k| k.name.clone()),
            );
            inherited.extend(not_nulls(p));
        }
        if let Some(t) = self.table(key) {
            let own = t
                .checks
                .iter()
                .map(|k| k.name.clone())
                .chain(not_nulls(t))
                .chain(t.primary.iter().chain(t.uniques.iter()).map(|k| k.name.clone()));
            for n in own {
                if !inherited.contains(&n) && !local.constraints.contains(&n) {
                    local.constraints.push(n);
                }
            }
        }
        // A partition's keys and indexes, made before it stands under its partitioned table.
        for statement in placed.after {
            let tokens = statements(&statement)?.into_iter().next().unwrap_or_default();
            notices.extend(self.apply(&tokens)?);
        }
        self.hierarchy.partitioned.extend(partitioned);
        for (n, parent) in parents.iter().enumerate() {
            self.hierarchy.inherits.push(Inherit {
                child: key.to_string(),
                parent: parent.clone(),
                seqno: n as i32 + 1,
                bound: bound.clone(),
            });
        }
        if !parents.is_empty() {
            self.hierarchy.local.push(local);
        }
        // A partition takes each of its partitioned table's indexes under its own.
        if let (Some(parent), Some(_)) = (parents.first(), bound.as_ref()) {
            for i in self.plain_indexes(parent) {
                notices.extend(self.index_linked(parent, &i, key)?);
            }
            self.triggers_cloned(parent, key, true)?;
            self.handed_on_placing(parent, key, false)?;
        }
        Ok(notices)
    }

    /// A partition's foreign keys and identity columns, its partitioned table's given to it once
    /// it stands under it; where `adopt`, an ATTACH's, its own equal foreign key taken as one.
    fn handed_on_placing(&mut self, parent: &str, child: &str, adopt: bool) -> Result<()> {
        let t = self.table(parent).expect("the partitioned table");
        let referencing: Vec<String> = t.foreign_keys.iter().map(|f| f.name.clone()).collect();
        let identities: Vec<String> = t.columns.iter().filter(|c| c.identity.is_some()).map(|c| c.name.clone()).collect();
        for f in referencing {
            self.foreign_key_handed(parent, &f, child, adopt)?;
        }
        for c in identities {
            self.identity_handed(parent, &c);
        }
        Ok(())
    }

    /// A partitioned table's key, read as 18.6's ComputePartitionAttrs reads it: each key a column
    /// of the table, or an expression of its columns, typed, with the operator class its strategy
    /// takes; refused in 18.6's words.
    fn partition_key(
        &self,
        key: &str,
        strategy: &str,
        items: &[Vec<Token>],
    ) -> Result<Partitioned> {
        let strategy = match strategy {
            "range" => Strategy::Range,
            "list" => Strategy::List,
            "hash" => Strategy::Hash,
            other => {
                return Err(Error::coded(
                    "22023",
                    format!("unrecognized partitioning strategy \"{other}\""),
                ))
            }
        };
        if strategy == Strategy::List && items.len() > 1 {
            return Err(Error::coded(
                "42P17",
                "cannot use \"list\" partition strategy with more than one column",
            ));
        }
        let t = self.table(key).expect("the table made");
        // The table's row type named by an expression reading its whole row before the statement
        // ends and gives its objects their OIDs: given them here for the reading alone.
        let mut oids = self.oids.clone();
        oids.give(&self.objects());
        let catalog = Catalog {
            release: self.release,
            oids: std::sync::Arc::new(oids),
            ..self.so_far()
        };
        let _named = crate::oids::named(catalog.oids.clone());
        // Its row type held, for a cast to it to be read by its name.
        let _ = row_type(t);
        let table = catalog.table(key).expect("the table made");
        let mut keys = Vec::new();
        // The table's own name, where no column bears it, names its whole row.
        let own = bare(key).to_string();
        let the_row = |w: &Token| match w {
            Token::Word(_) => {
                let n = Cursor { t: vec![w.clone()], i: 0 }.ident().unwrap_or_default();
                n == own && !t.own_columns().iter().any(|c| c.name == n)
            }
            _ => false,
        };
        for item in items {
            let mut c = Cursor { t: item.clone(), i: 0 };
            let (column, expr, whole) = match (c.peek(), c.peek_at(1)) {
                (Some(Token::LParen), _) => {
                    let inner = c.group()?;
                    let mut x = Cursor { t: inner.clone(), i: 0 };
                    let first = x.item();
                    if !x.done() || x.t.len() > first.len() {
                        let at = Cursor { t: inner[first.len()..].to_vec(), i: 0 };
                        return Err(syntax_at(&at));
                    }
                    // A column written in parentheses is the column itself; the whole row, by
                    // the table's name alone or with its star, a key of the row type; a field of
                    // the whole row its column.
                    match inner.as_slice() {
                        [w @ Token::Word(_)] | [w @ Token::Word(_), Token::Period, Token::Mul]
                            if the_row(w) =>
                        {
                            (None, None, true)
                        }
                        [Token::Word(_)] => (Some(Cursor { t: inner, i: 0 }.ident()?), None, false),
                        [Token::LParen, w @ Token::Word(_), Token::RParen, Token::Period, f @ Token::Word(_)]
                            if the_row(w) =>
                        {
                            (Some(Cursor { t: vec![f.clone()], i: 0 }.ident()?), None, false)
                        }
                        _ => (None, Some(expression(&inner)?), false),
                    }
                }
                (Some(Token::Word(_)), Some(Token::LParen)) => {
                    let start = c.i;
                    c.i += 1;
                    c.group()?;
                    (None, Some(expression(&c.t[start..c.i])?), false)
                }
                _ => (Some(c.ident()?), None, false),
            };
            let collation = match c.kw("COLLATE") {
                true => Some(self.collation_key(&c.name()?)),
                false => None,
            };
            let opclass = match c.done() {
                true => None,
                false => Some(c.name()?),
            };
            if !c.done() {
                return Err(syntax_at(&c));
            }
            let mut inner: Option<Expr> = None;
            let (ty, own_collation, column) = match (&column, &expr) {
                _ if whole => {
                    if let Some(g) = t.own_columns().iter().find(|c| c.generated.is_some()) {
                        return Err(Error::coded(
                            "42P17",
                            format!(
                                "cannot use generated column in partition key\nDETAIL:  Column \
                                 \"{}\" is a generated column.",
                                g.name
                            ),
                        ));
                    }
                    let ty = row_type(t);
                    if collation.is_some() {
                        return Err(Error::coded(
                            "42804",
                            format!("collations are not supported by type {}", ty.pg_name()),
                        ));
                    }
                    (ty, None, None)
                }
                (Some(n), _) => {
                    if crate::oids::SYSTEM_COLUMNS.contains(&n.as_str()) {
                        return Err(Error::coded(
                            "42P17",
                            format!("cannot use system column \"{n}\" in partition key"),
                        ));
                    }
                    let Some(col) = t.columns.iter().find(|x| x.name == *n && !x.is_keyed()) else {
                        return Err(Error::coded(
                            "42703",
                            format!("column \"{n}\" named in partition key does not exist"),
                        ));
                    };
                    if col.generated.is_some() {
                        return Err(Error::coded(
                            "42P17",
                            format!(
                                "cannot use generated column in partition key\nDETAIL:  Column \
                                 \"{n}\" is a generated column."
                            ),
                        ));
                    }
                    (col.ty, col.collation.clone(), Some(n.clone()))
                }
                (None, Some(e)) => {
                    let row = match e {
                        Expr::Tuple(_) => true,
                        Expr::Function(f) => object_name(&f.name).eq_ignore_ascii_case("row"),
                        _ => false,
                    };
                    if row {
                        return Err(Error::coded(
                            "42P16",
                            format!("partition key column {} has pseudo-type record", keys.len() + 1),
                        ));
                    }
                    let read = references(e);
                    if read.iter().any(|r| crate::oids::SYSTEM_COLUMNS.contains(&r.as_str())) {
                        return Err(Error::coded(
                            "42P17",
                            "partition key expressions cannot contain system column references",
                        ));
                    }
                    // A name qualified by any relation but the table's own is one no FROM holds.
                    let mut elsewhere = None;
                    let _ = sqlparser::ast::visit_expressions(e, |x| {
                        if let Expr::CompoundIdentifier(p) = x {
                            let first = ident(&p[0]);
                            if p.len() > 1 && first != bare(key) && elsewhere.is_none() {
                                elsewhere = Some(first);
                            }
                        }
                        std::ops::ControlFlow::<()>::Continue(())
                    });
                    if let Some(s) = elsewhere {
                        return Err(Error::coded("42P01", format!("missing FROM-clause entry for table \"{s}\"")));
                    }
                    let whole = |r: &String| {
                        r == bare(key) && !t.columns.iter().any(|c| c.name == *r)
                    };
                    // The whole row inside the expression read as its columns, cast to the row
                    // type, as a key of the whole row is; the key printed as written.
                    let mut computed = e.clone();
                    if read.iter().any(whole) {
                        super::whole_row_made_of(&mut computed, key, t.own_columns(), &self.whole_row_made(t)?);
                        inner = Some(computed.clone());
                    }
                    if let Some(g) = read.iter().find_map(|r| {
                        t.columns.iter().find(|c| c.name == *r && c.generated.is_some())
                    }) {
                        return Err(Error::coded(
                            "42P17",
                            format!(
                                "cannot use generated column in partition key\nDETAIL:  Column \
                                 \"{}\" is a generated column.",
                                g.name
                            ),
                        ));
                    }
                    let words = ("partition key expression", "partition key expressions");
                    let made = crate::read::partial::keyed_as(&catalog, &table.name, &computed, "", words)
                        .map_err(|e| match e.sqlstate() {
                            Some("42P22") => Error::coded(
                                "42P22",
                                "could not determine which collation to use for partition \
                                 expression\nHINT:  Use the COLLATE clause to set the collation \
                                 explicitly.",
                            ),
                            _ => e,
                        })?;
                    if read.is_empty() {
                        return Err(Error::coded(
                            "42P17",
                            "cannot use constant expression as partition key",
                        ));
                    }
                    (made.ty, made.collation, None)
                }
                _ => unreachable!("a key is a column or an expression"),
            };
            let opclass = self.partition_opclass(strategy, ty, opclass.as_deref())?;
            let mut pinned = expr.clone();
            if let Some(e) = &mut pinned {
                self.pin_over(e, &Over::columns(&t.columns));
            }
            if let Some(e) = &mut inner {
                self.pin_over(e, &Over::columns(&t.columns));
            }
            let collated = collation.clone().or(own_collation).or_else(|| {
                collatable(ty).then(|| "default".to_string())
            });
            keys.push(PartitionKey {
                column,
                expr: pinned.map(|e| e.to_string()),
                inner: inner.map(|e| e.to_string()),
                whole,
                ty,
                opclass,
                collation,
                collated,
            });
        }
        if self.hierarchy.no_inherit.iter().any(|(t, _)| t == key) {
            return Err(Error::coded(
                "42P16",
                format!("cannot add NO INHERIT constraint to partitioned table \"{}\"", bare(key)),
            ));
        }
        // A unique key holds every column the partition key names, and none is an expression.
        for k in t.primary.iter().chain(t.uniques.iter()) {
            let what = match k.constraint.as_ref().is_some_and(|c| c.primary) {
                true => "PRIMARY KEY",
                false => "UNIQUE",
            };
            if keys.iter().any(|p| p.expressed()) {
                return Err(Error::coded(
                    "0A000",
                    format!(
                        "unsupported {what} constraint with partition key definition\nDETAIL:  \
                         {what} constraints cannot be used when partition keys include expressions."
                    ),
                ));
            }
            for p in &keys {
                let n = p.column.as_deref().unwrap_or_default();
                if !k.keys.iter().any(|c| c == n) {
                    return Err(Error::coded(
                        "0A000",
                        format!(
                            "unique constraint on partitioned table must include all partitioning \
                             columns\nDETAIL:  {what} constraint on table \"{}\" lacks column \
                             \"{n}\" which is part of the partition key.",
                            bare(key)
                        ),
                    ));
                }
            }
        }
        Ok(Partitioned {
            table: key.to_string(),
            strategy,
            keys,
        })
    }

    /// The operator class a partition key of type `ty` takes under its strategy, the one named or
    /// its type's default, refused in 18.6's words.
    fn partition_opclass(&self, strategy: Strategy, ty: ColumnType, named: Option<&str>) -> Result<String> {
        if named == Some("record_image_ops") && strategy != Strategy::Hash {
            crate::read::image::image_keyed(ty)?;
            return Ok("record_image_ops".to_string());
        }
        if strategy == Strategy::Hash {
            return crate::methods::opclass(Method::Hash, ty, named, self.release).map_err(|e| {
                let w = e.to_string();
                let w = w.lines().next().unwrap_or_default().to_string();
                match w.contains("no default operator class") {
                    true => Error::coded(
                        "42704",
                        format!(
                            "{w}\nHINT:  You must specify a hash operator class or define a \
                             default hash operator class for the data type."
                        ),
                    ),
                    false if w.contains("does not accept") => Error::coded("42804", w),
                    false => Error::coded("42704", w),
                }
            });
        }
        if !ty.ordered() {
            return Err(Error::coded(
                "42704",
                format!(
                    "data type {} has no default operator class for access method \"btree\"\n\
                     HINT:  You must specify a btree operator class or define a default btree \
                     operator class for the data type.",
                    crate::methods::bare_name(ty)
                ),
            ));
        }
        let default = ty.default_opclass();
        match named {
            None => Ok(default.to_string()),
            Some(n) if n == default => Ok(n.to_string()),
            Some(n @ ("text_pattern_ops" | "varchar_pattern_ops" | "bpchar_pattern_ops"))
                if matches!(ty, ColumnType::Text(_) | ColumnType::Bpchar(_)) =>
            {
                Ok(n.to_string())
            }
            Some(n) if crate::deparse::defs::opclass_oid(self.release, n, crate::deparse::defs::method_oid(Method::Btree)) != 0 => {
                Err(Error::coded(
                    "42804",
                    format!(
                        "operator class \"{n}\" does not accept data type {}",
                        crate::methods::bare_name(ty)
                    ),
                ))
            }
            Some(n) => Err(Error::coded(
                "42704",
                format!("operator class \"{n}\" does not exist for access method \"btree\""),
            )),
        }
    }

    /// A partition's bound, read against its partitioned table's key and checked against its
    /// other partitions' bounds, as 18.6's transformPartitionBound and check_new_partition_bound
    /// read them.
    fn bound_read(&self, key: &str, parent: &str, words: &[Token]) -> Result<Bound> {
        let p = self.hierarchy.partitioned(parent).expect("a partitioned parent").clone();
        let own = bare(key);
        let mut c = Cursor { t: words.to_vec(), i: 0 };
        let invalid = |s: Strategy| {
            Error::coded(
                "42P16",
                format!("invalid bound specification for a {} partition", s.word().to_lowercase()),
            )
        };
        let bound = if c.kw("DEFAULT") {
            if p.strategy == Strategy::Hash {
                return Err(Error::coded(
                    "42P16",
                    "a hash-partitioned table may not have a default partition",
                ));
            }
            if let Some(d) = self.hierarchy.default_of(parent) {
                return Err(Error::coded(
                    "42P17",
                    format!(
                        "partition \"{own}\" conflicts with existing default partition \"{}\"",
                        bare(d)
                    ),
                ));
            }
            return Ok(Bound::Default);
        } else {
            c.kws(&["FOR", "VALUES"]);
            if c.kw("IN") {
                if p.strategy != Strategy::List {
                    return Err(invalid(p.strategy));
                }
                let mut values = Vec::new();
                let inner = c.group()?;
                if inner.is_empty() {
                    return Err(Error::coded("42601", "syntax error at or near \")\""));
                }
                let mut list = Cursor { t: inner, i: 0 };
                while !list.done() {
                    let item = list.item();
                    values.push(self.bound_value(&item, &p.keys[0])?);
                }
                Bound::List(values)
            } else if c.kw("FROM") {
                if p.strategy != Strategy::Range {
                    return Err(invalid(p.strategy));
                }
                let from = self.range_values(&c.group()?, &p, "FROM")?;
                c.expect("TO")?;
                let to = self.range_values(&c.group()?, &p, "TO")?;
                if range_cmp(self, &p, &from, &to)? != std::cmp::Ordering::Less {
                    return Err(Error::coded(
                        "42P17",
                        format!(
                            "empty range bound specified for partition \"{own}\"\nDETAIL:  \
                             Specified lower bound {} is greater than or equal to upper bound {}.",
                            self.datums_shown(&p, &from),
                            self.datums_shown(&p, &to)
                        ),
                    ));
                }
                Bound::Range { from, to }
            } else {
                c.expect("WITH")?;
                if p.strategy != Strategy::Hash {
                    return Err(invalid(p.strategy));
                }
                let mut l = Cursor { t: c.group()?, i: 0 };
                let (mut modulus, mut remainder) = (None, None);
                while !l.done() {
                    let item = l.item();
                    let mut x = Cursor { t: item, i: 0 };
                    let word = x.ident()?;
                    if x.peek() == Some(&Token::Minus) {
                        return Err(syntax_at(&x));
                    }
                    let n = x.integer()? as i32;
                    match word.as_str() {
                        "modulus" if modulus.is_none() => modulus = Some(n),
                        "remainder" if remainder.is_none() => remainder = Some(n),
                        "modulus" | "remainder" => {
                            return Err(Error::coded(
                                "42601",
                                format!("{word} for hash partition specified more than once"),
                            ))
                        }
                        _ => {
                            return Err(Error::coded(
                                "42601",
                                format!("unrecognized hash partition bound specification \"{word}\""),
                            ))
                        }
                    }
                }
                let modulus = modulus.ok_or_else(|| {
                    Error::coded("42601", "modulus for hash partition must be specified")
                })?;
                let remainder = remainder.ok_or_else(|| {
                    Error::coded("42601", "remainder for hash partition must be specified")
                })?;
                if modulus <= 0 {
                    return Err(Error::coded(
                        "42P16",
                        "modulus for hash partition must be an integer value greater than zero",
                    ));
                }
                if remainder >= modulus {
                    return Err(Error::coded(
                        "42P16",
                        "remainder for hash partition must be less than modulus",
                    ));
                }
                Bound::Hash { modulus, remainder }
            }
        };
        self.no_overlap(own, parent, &p, &bound)?;
        Ok(bound)
    }

    /// One value of a list partition's bound, read as 18.6's transformPartitionBoundValue reads
    /// it: no column, aggregate, subquery or set-returning call, coerced to the key's type as an
    /// assignment is; none for NULL.
    fn bound_value(&self, item: &[Token], key: &PartitionKey) -> Result<Option<String>> {
        let marked = expression(item)?;
        // A literal a fold marks is read as the literal it stands for, and the value it gives kept
        // as the fold keeps a literal read on the zone or the clock.
        let e = crate::deparse::analyze::unmarked_expr(&marked).unwrap_or_else(|| marked.clone());
        if matches!(&e, Expr::Value(v) if matches!(v.value, sqlparser::ast::Value::Null)) {
            return Ok(None);
        }
        let mut why = None;
        let _ = sqlparser::ast::visit_expressions(&e, |x| {
            let found = match x {
                Expr::Identifier(_) | Expr::CompoundIdentifier(_) => {
                    Some(("0A000", "cannot use column reference in partition bound expression".to_string()))
                }
                Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } => {
                    Some(("0A000", "cannot use subquery in partition bound".to_string()))
                }
                Expr::Function(g) => {
                    let n = crate::catalog::object_name(&g.name);
                    if crate::read::pipeline::is_aggregate(&n) {
                        Some(("42803", "aggregate functions are not allowed in partition bound".to_string()))
                    } else if crate::read::pipeline::is_set_returning(&n) {
                        Some(("0A000", "set-returning functions are not allowed in partition bound".to_string()))
                    } else {
                        None
                    }
                }
                _ => None,
            };
            match found {
                Some(w) => {
                    why = Some(w);
                    std::ops::ControlFlow::Break(())
                }
                None => std::ops::ControlFlow::Continue(()),
            }
        });
        // A column's name inside a call's arguments is a column reference too, read after the
        // call's own refusal as 18.6 reads it outermost first.
        if let Some((code, w)) = why {
            return Err(Error::coded(code, w));
        }
        let types = crate::read::pipeline::typed_on(&e, &[], self.release)?;
        let given = types.get(&(&e as *const Expr)).copied();
        let unknown = matches!(&e, Expr::Value(v) if matches!(v.value, sqlparser::ast::Value::SingleQuotedString(_)));
        // A row read for a key of the whole row is cast to the row type field by field.
        let row = key.whole && matches!(given, Some(ColumnType::Composed(_)));
        if let (Some(t), false, false) = (given, unknown, row) {
            if t != key.ty && !crate::catalog::assignable(t, key.ty) {
                let column = key.column.clone().unwrap_or_else(|| "expression".to_string());
                return Err(Error::coded(
                    "42804",
                    format!(
                        "specified value cannot be cast to type {} for column \"{column}\"",
                        crate::methods::bare_name(key.ty)
                    ),
                ));
            }
        }
        let v = self.evaluated(&format!("CAST(({e}) AS {})", key.ty.pg_name()))?;
        if let (Expr::Value(x), Some(value)) = (&marked, &v) {
            if let sqlparser::ast::Value::SingleQuotedString(s) = &x.value {
                let ty = crate::pgcatalog::type_oid_of(&self.so_far(), key.ty, None);
                crate::deparse::analyze::mark_typed(s, ty, value);
            }
        }
        Ok(v)
    }

    /// The values of a range partition's FROM or TO, MINVALUE and MAXVALUE among them.
    fn range_values(&self, inner: &[Token], p: &Partitioned, side: &str) -> Result<Vec<Datum>> {
        let mut l = Cursor { t: inner.to_vec(), i: 0 };
        let mut items = Vec::new();
        while !l.done() {
            items.push(l.item());
        }
        if items.len() != p.keys.len() {
            return Err(Error::coded(
                "42P16",
                format!("{side} must specify exactly one value per partitioning column"),
            ));
        }
        let mut out = Vec::new();
        for (item, key) in items.iter().zip(&p.keys) {
            let one = (item.len() == 1).then(|| &item[0]);
            let d = match one {
                Some(t) if Cursor::word_is(Some(t), "MINVALUE") => Datum::MinValue,
                Some(t) if Cursor::word_is(Some(t), "MAXVALUE") => Datum::MaxValue,
                _ => match self.bound_value(item, key)? {
                    Some(v) => Datum::Value(v),
                    None => {
                        return Err(Error::coded("42P17", "cannot specify NULL in range bound"))
                    }
                },
            };
            out.push(d);
        }
        // Past an unbounded value every value is unbounded the same way.
        for w in out.windows(2) {
            match (&w[0], &w[1]) {
                (Datum::MinValue, d) if *d != Datum::MinValue => {
                    return Err(Error::coded(
                        "42804",
                        "every bound following MINVALUE must also be MINVALUE",
                    ))
                }
                (Datum::MaxValue, d) if *d != Datum::MaxValue => {
                    return Err(Error::coded(
                        "42804",
                        "every bound following MAXVALUE must also be MAXVALUE",
                    ))
                }
                _ => {}
            }
        }
        Ok(out)
    }

    /// An expression with no column, evaluated: its text, none for NULL.
    fn evaluated(&self, sql: &str) -> Result<Option<String>> {
        self.evaluated_expr(&crate::deparse::parse_expr(sql)?)
    }

    /// An expression with no column, already read, evaluated as `evaluated` evaluates one.
    fn evaluated_expr(&self, e: &Expr) -> Result<Option<String>> {
        // A table's row type, a key of the whole row's, read as a statement reads it.
        let _rows = crate::read::handed::rows_of(&self.so_far());
        let casings = crate::read::pipeline::Casings::of_file(
            crate::monetary::Monetary::C,
            crate::tsearch::TextSearch::Simple,
        );
        let v = crate::read::pipeline::eval_on(e, &[], &[], self.release, &casings)?;
        Ok(v.text())
    }

    /// A comparison's answer; under record_image_ops its operator the image's (`*<`, `*=`), by which
    /// a record is ordered by its fields' images.
    fn compared(&self, sql: &str, image: bool) -> Result<Option<String>> {
        if !image {
            return self.evaluated(sql);
        }
        let mut e = crate::deparse::parse_expr(sql)?;
        if let Expr::BinaryOp { op, .. } = &mut e {
            let name = match op {
                sqlparser::ast::BinaryOperator::Lt => "*<",
                _ => "*=",
            };
            *op = sqlparser::ast::BinaryOperator::Custom(name.to_string());
        }
        self.evaluated_expr(&e)
    }

    /// Two values of a key compared by its type and collation.
    pub(super) fn key_cmp(&self, key: &PartitionKey, a: &str, b: &str) -> Result<std::cmp::Ordering> {
        let collate = match &key.collation {
            Some(k) => format!(" COLLATE {}", crate::path::spelled(k)),
            None => String::new(),
        };
        let lit = |s: &str| format!("CAST('{}' AS {}){collate}", s.replace('\'', "''"), key.ty.pg_name());
        let image = key.opclass == "record_image_ops";
        let less = self.compared(&format!("{} < {}", lit(a), lit(b)), image)?;
        if less.as_deref() == Some("t") || less.as_deref() == Some("true") {
            return Ok(std::cmp::Ordering::Less);
        }
        let equal = self.compared(&format!("{} = {}", lit(a), lit(b)), image)?;
        Ok(match equal.as_deref() {
            Some("t") | Some("true") => std::cmp::Ordering::Equal,
            _ => std::cmp::Ordering::Greater,
        })
    }

    /// A range bound's values as 18.6 writes them in a refusal: `(1, 'a')`.
    fn datums_shown(&self, p: &Partitioned, d: &[Datum]) -> String {
        crate::deparse::range_bound(&self.so_far(), p, d)
    }

    /// Refused where a new partition's bound would take rows another partition's takes, as 18.6's
    /// check_new_partition_bound finds them, the partition it names among them.
    fn no_overlap(&self, own: &str, parent: &str, p: &Partitioned, bound: &Bound) -> Result<()> {
        let overlap = |other: &str| {
            Error::coded(
                "42P17",
                format!("partition \"{own}\" would overlap partition \"{}\"", bare(other)),
            )
        };
        let siblings: Vec<&Inherit> = self.hierarchy.children(parent).collect();
        match bound {
            Bound::Default => Ok(()),
            Bound::List(values) => {
                for v in values {
                    for s in &siblings {
                        let Some(Bound::List(theirs)) = &s.bound else { continue };
                        for t in theirs {
                            let same = match (v, t) {
                                (None, None) => true,
                                (Some(a), Some(b)) => {
                                    self.key_cmp(&p.keys[0], a, b)? == std::cmp::Ordering::Equal
                                }
                                _ => false,
                            };
                            if same {
                                return Err(overlap(&s.child));
                            }
                        }
                    }
                }
                Ok(())
            }
            Bound::Range { from, to } => {
                let mut first: Option<(&Vec<Datum>, &str)> = None;
                for s in &siblings {
                    let Some(Bound::Range { from: f, to: t }) = &s.bound else { continue };
                    let meets = range_cmp(self, p, from, t)? == std::cmp::Ordering::Less
                        && range_cmp(self, p, f, to)? == std::cmp::Ordering::Less;
                    if !meets {
                        continue;
                    }
                    let earlier = match first {
                        None => true,
                        Some((g, _)) => range_cmp(self, p, f, g)? == std::cmp::Ordering::Less,
                    };
                    if earlier {
                        first = Some((f, &s.child));
                    }
                }
                match first {
                    Some((_, child)) => Err(overlap(child)),
                    None => Ok(()),
                }
            }
            Bound::Hash { modulus, remainder } => {
                let mut bounds: Vec<(i32, i32, &str)> = siblings
                    .iter()
                    .filter_map(|s| match &s.bound {
                        Some(Bound::Hash { modulus, remainder }) => {
                            Some((*modulus, *remainder, s.child.as_str()))
                        }
                        _ => None,
                    })
                    .collect();
                if bounds.is_empty() {
                    return Ok(());
                }
                bounds.sort();
                let factor = |detail: String| {
                    Error::coded(
                        "42P17",
                        format!(
                            "every hash partition modulus must be a factor of the next larger \
                             modulus\nDETAIL:  {detail}"
                        ),
                    )
                };
                let at = bounds.iter().rposition(|b| (b.0, b.1) <= (*modulus, *remainder));
                match at {
                    None => {
                        let (next, _, name) = bounds[0];
                        if next % modulus != 0 {
                            return Err(factor(format!(
                                "The new modulus {modulus} is not a factor of {next}, the modulus \
                                 of existing partition \"{}\".",
                                bare(name)
                            )));
                        }
                    }
                    Some(at) => {
                        let (prev, _, name) = bounds[at];
                        if modulus % prev != 0 {
                            return Err(factor(format!(
                                "The new modulus {modulus} is not divisible by {prev}, the modulus \
                                 of existing partition \"{}\".",
                                bare(name)
                            )));
                        }
                        if let Some(&(next, _, name)) = bounds.get(at + 1) {
                            if next % modulus != 0 {
                                return Err(factor(format!(
                                    "The new modulus {modulus} is not a factor of {next}, the \
                                     modulus of existing partition \"{}\".",
                                    bare(name)
                                )));
                            }
                        }
                    }
                }
                let greatest = bounds.iter().map(|b| b.0).max().unwrap_or(*modulus);
                let mut slot = remainder % greatest.max(1);
                while slot < greatest {
                    if let Some(b) = bounds.iter().find(|b| slot % b.0 == b.1) {
                        return Err(overlap(b.2));
                    }
                    slot += modulus;
                }
                Ok(())
            }
        }
    }

    /// ALTER TABLE's ATTACH PARTITION, DETACH PARTITION, INHERIT and NO INHERIT, read as 18.6 reads
    /// them; none for any other ALTER TABLE.
    pub(super) fn hierarchy_altered(&mut self, tokens: &[Token]) -> Result<Option<Vec<String>>> {
        let mut c = Cursor::new(tokens);
        if !c.kws(&["ALTER", "TABLE"]) {
            return Ok(None);
        }
        c.kws(&["IF", "EXISTS"]);
        let only = c.kw("ONLY");
        let _ = only;
        let written_name = c.name()?;
        c.token(Token::Mul);
        let what = format!("ALTER TABLE {written_name}");
        if c.kws(&["ATTACH", "PARTITION"]) {
            let parent = self.parent_key(&written_name, &what)?;
            let written_child = c.name()?;
            let child = self.parent_key(&written_child, &what)?;
            let start = c.i;
            let bound = c.t[start..].to_vec();
            return self.attached(&parent, &child, &bound).map(Some);
        }
        if c.kws(&["DETACH", "PARTITION"]) {
            let parent = self.parent_key(&written_name, &what)?;
            let written_child = c.name()?;
            // CONCURRENTLY detaches in one step, as a writer holds the file and each reader its
            // generation; FINALIZE finds no detach pending.
            let concurrently = c.kw("CONCURRENTLY");
            let finalize = !concurrently && c.kw("FINALIZE");
            if !c.done() {
                return Err(syntax_at(&c));
            }
            if self.hierarchy.partitioned(&parent).is_none() {
                return Err(Error::coded(
                    "42809",
                    format!(
                        "ALTER action DETACH PARTITION{} cannot be performed on relation \"{}\"\n\
                         DETAIL:  This operation is not supported for tables.",
                        if finalize { " ... FINALIZE" } else { "" },
                        bare(&parent)
                    ),
                ));
            }
            let child = self.parent_key(&written_child, &what)?;
            let defaulted = self
                .hierarchy
                .children(&parent)
                .any(|i| matches!(i.bound, Some(crate::hierarchy::Bound::Default)));
            if concurrently && defaulted {
                return Err(Error::coded(
                    "55000",
                    "cannot detach partitions concurrently when a default partition exists",
                ));
            }
            let at = self
                .hierarchy
                .inherits
                .iter()
                .position(|i| i.child == child && i.parent == parent && i.bound.is_some());
            let Some(at) = at else {
                return Err(Error::coded(
                    "42P01",
                    format!(
                        "relation \"{}\" is not a partition of relation \"{}\"",
                        bare(&child),
                        bare(&parent)
                    ),
                ));
            };
            if finalize {
                return Err(Error::coded(
                    "55000",
                    format!(
                        "cannot complete detaching partition \"{}\"\nDETAIL:  There's no pending \
                         concurrent detach.",
                        bare(&child)
                    ),
                ));
            }
            self.clones_dropped(&parent, &child);
            // A foreign key it took as its partitioned table's is its own again; one made from
            // that one's stays inherited.
            if let Some(t) = self.table_mut(&child) {
                for f in &mut t.foreign_keys {
                    f.cloned |= f.from.is_some() && !f.taken;
                    f.from = None;
                    f.taken = false;
                }
            }
            self.hierarchy.inherits.remove(at);
            self.hierarchy.local.retain(|l| l.table != child);
            self.hierarchy.indexes.retain(|i| !(i.table == child && i.parent_table == parent));
            return Ok(Some(Vec::new()));
        }
        let no = c.kws(&["NO", "INHERIT"]);
        if no || c.kw("INHERIT") {
            let child = self.parent_key(&written_name, &what)?;
            let written_parent = c.name()?;
            if !c.done() {
                return Err(syntax_at(&c));
            }
            let parent = self.parent_key(&written_parent, &what)?;
            return match no {
                true => self.disinherited(&child, &parent).map(Some),
                false => self.inherited(&child, &parent).map(Some),
            };
        }
        // Any other change to a table of a hierarchy reaches the tables under it, or is bounded by
        // those above it; a new name or owner alone is its own.
        let key = self.relation_key(&written_name);
        let own = c.kws(&["RENAME", "TO"]) || c.kws(&["OWNER", "TO"]);
        if !own && self.hierarchy.holds(&key) {
            let mut actions = Vec::new();
            while !c.done() {
                actions.push(c.item());
            }
            let mut notices = Vec::new();
            for a in actions {
                notices.extend(self.altered_through(&key, &written_name, only, a)?);
            }
            self.whole_keys_followed()?;
            return Ok(Some(notices));
        }
        Ok(None)
    }

    /// Each partition key of a table's whole row made of the row type its table has now, and each
    /// bound of its partitions read again as 18.6 reads its stored row: a column added a NULL
    /// field, a dropped one's field taken out, a renamed one's kept in its place.
    fn whole_keys_followed(&mut self) -> Result<()> {
        let mut moved = Vec::new();
        for (at, p) in self.hierarchy.partitioned.iter().enumerate() {
            for (n, k) in p.keys.iter().enumerate().filter(|(_, k)| k.whole) {
                let Some(t) = self.table(&p.table) else { continue };
                let now = row_type(t);
                if now != k.ty {
                    moved.push((at, n, k.clone(), now));
                }
            }
        }
        for (at, n, was, now) in moved {
            let mut now_key = was.clone();
            now_key.ty = now;
            let (before, after) = (was.fields(), now_key.fields());
            let carried = |v: &str| -> Result<String> {
                let crate::composed::Item::Record(items) = crate::composed::text_in(was.ty, v)? else {
                    return Ok(v.to_string());
                };
                let fields: Vec<crate::composed::Item> = match before.len() == after.len() {
                    true => items,
                    false => after
                        .iter()
                        .map(|f| {
                            before
                                .iter()
                                .position(|b| b.name == f.name)
                                .map_or(crate::composed::Item::Null, |i| items[i].clone())
                        })
                        .collect(),
                };
                Ok(crate::composed::text_out(now, &crate::composed::Item::Record(fields)))
            };
            let parent = self.hierarchy.partitioned[at].table.clone();
            let mut bounds = Vec::new();
            for i in self.hierarchy.children(&parent) {
                let b = match &i.bound {
                    Some(Bound::List(values)) => Bound::List(
                        values
                            .iter()
                            .map(|v| v.as_deref().map(carried).transpose())
                            .collect::<Result<_>>()?,
                    ),
                    Some(Bound::Range { from, to }) => {
                        let side = |d: &[Datum]| -> Result<Vec<Datum>> {
                            d.iter()
                                .enumerate()
                                .map(|(m, x)| match x {
                                    Datum::Value(v) if m == n => carried(v).map(Datum::Value),
                                    x => Ok(x.clone()),
                                })
                                .collect()
                        };
                        Bound::Range { from: side(from)?, to: side(to)? }
                    }
                    _ => continue,
                };
                bounds.push((i.child.clone(), b));
            }
            for (child, b) in bounds {
                for i in self.hierarchy.inherits.iter_mut().filter(|i| i.child == child && i.parent == parent) {
                    i.bound = Some(b.clone());
                }
            }
            self.hierarchy.partitioned[at].keys[n] = now_key;
        }
        // An expression reading the whole row, made again of the columns its table has now.
        for at in 0..self.hierarchy.partitioned.len() {
            let p = &self.hierarchy.partitioned[at];
            let Some(t) = self.table(&p.table) else { continue };
            let mut made = Vec::new();
            for (n, k) in p.keys.iter().enumerate() {
                let (Some(e), Some(_)) = (&k.expr, &k.inner) else { continue };
                let mut e = crate::deparse::parse_expr(e)?;
                super::whole_row_made_of(&mut e, &p.table, t.own_columns(), &self.whole_row_made(t)?);
                self.pin_over(&mut e, &Over::columns(&t.columns));
                made.push((n, e.to_string()));
            }
            for (n, e) in made {
                self.hierarchy.partitioned[at].keys[n].inner = Some(e);
            }
        }
        Ok(())
    }

    /// One action of an ALTER TABLE on a table of a hierarchy, as 18.6's ATPrepCmd recurses it:
    /// done on the table, then, but under ONLY, on the tables under it, each inherited column and
    /// constraint refused where only its parent may change it, in 18.6's words. An action 18.6
    /// does on the named table alone is done on it alone.
    fn altered_through(&mut self, key: &str, written: &str, only: bool, action: Vec<Token>) -> Result<Vec<String>> {
        let rest = words_of(&action);
        let not_held = || {
            Error::new(format!(
                "ALTER TABLE {written} {rest} is refused: {written} stands in a hierarchy of \
                 tables, and this change to a table of a hierarchy is not held yet"
            ))
        };
        let partitioned = self.hierarchy.partitioned(key).is_some();
        let partition = self.hierarchy.bound(key).is_some();
        let heads = self.hierarchy.heads(key);
        let relation = bare(key).to_string();
        let mut a = Cursor { t: action.clone(), i: 0 };
        let constraint_word =
            |a: &Cursor| ["CONSTRAINT", "CHECK", "FOREIGN", "PRIMARY", "UNIQUE", "EXCLUDE"].iter().any(|k| a.is(k));
        // A constraint validated or altered on each table under it holding it, as 18.6's ATExecCmd
        // recurses.
        let constrained = a.is("VALIDATE") || (a.is("ALTER") && a.peek_at(1).is_some_and(|t| Cursor::word_is(Some(t), "CONSTRAINT")));
        if constrained {
            let name = Cursor { t: a.t[a.i + 2..].to_vec(), i: 0 }.ident()?;
            if a.is("ALTER") && only && partitioned {
                return Err(Error::coded(
                    "42P16",
                    "constraint must be altered in child tables too\nHINT:  Do not specify the ONLY keyword.",
                ));
            }
            // A partition's foreign key made from its partitioned table's, by that table and that
            // key's name, is altered there alone.
            let handed = |d: &Draft, t: &str, n: &str| -> Option<(String, String)> {
                let parent = d.hierarchy.bound(t)?.0.to_string();
                let f = d.table(t)?.foreign_keys.iter().find(|f| f.name == n)?;
                Some((parent, f.from.clone()?))
            };
            if a.is("ALTER") && self.table(key).is_some_and(|t| t.foreign_keys.iter().any(|f| f.name == name)) {
                if let Some(mut root) = handed(self, key, &name) {
                    while let Some(p) = handed(self, &root.0, &root.1) {
                        root = p;
                    }
                    return Err(Error::coded(
                        "55000",
                        format!(
                            "cannot alter constraint \"{name}\" on relation \"{relation}\"\nDETAIL:  \
                             Constraint \"{name}\" is derived from constraint \"{}\" of relation \
                             \"{}\".\nHINT:  You may alter the constraint it derives from instead.",
                            root.1,
                            bare(&root.0)
                        ),
                    ));
                }
            }
            let mut notices = self.altered_alone(key, &rest)?;
            // Each table under it by the name its own stands under: a foreign key a partition took
            // as its partitioned table's keeps its own.
            let mut named: Vec<(String, String)> = vec![(key.to_string(), name.clone())];
            for t in self.under(key) {
                let Some(x) = self.table(&t) else { continue };
                if x.checks.iter().any(|k| k.name == name) {
                    notices.extend(self.altered_alone(&t, &rest)?);
                    continue;
                }
                let above = self.hierarchy.bound(&t).and_then(|(p, _)| named.iter().find(|(n, _)| n == p));
                let Some(own) = above.and_then(|(_, n)| x.foreign_keys.iter().find(|f| f.stands_for(n))) else {
                    continue;
                };
                let own = own.name.clone();
                let mut action = action.clone();
                if own != name {
                    if let (Some(at), Some(word)) = (action.get_mut(a.i + 2), tokens_of(&q(&own))?.into_iter().next()) {
                        *at = word;
                    }
                }
                named.push((t.clone(), own));
                notices.extend(self.altered_alone(&t, &words_of(&action))?);
            }
            return Ok(notices);
        }
        if a.kw("ADD") {
            if a.kw("COLUMN") || !constraint_word(&a) {
                let if_not_exists = a.kws(&["IF", "NOT", "EXISTS"]);
                let def = a.t[a.i..].to_vec();
                let column = Cursor { t: def.clone(), i: 0 }.ident()?;
                if partition {
                    return Err(Error::coded("42809", "cannot add column to a partition"));
                }
                if only && heads {
                    return Err(Error::coded("42P16", "column must be added to child tables too"));
                }
                let keyed = ["PRIMARY", "UNIQUE", "REFERENCES", "CHECK", "GENERATED", "IDENTITY"];
                let serial = ["serial", "serial2", "serial4", "serial8", "smallserial", "bigserial"];
                let held = self.table(key).is_some_and(|t| t.columns.iter().any(|c| c.name == column));
                if def.iter().any(|t| keyed.iter().any(|k| Cursor::word_is(Some(t), k)))
                    || def.get(1).is_some_and(|t| serial.iter().any(|s| Cursor::word_is(Some(t), s)))
                {
                    let before = self.constraints_named(key);
                    let mut notices = self.altered_alone(key, &rest)?;
                    if !(if_not_exists && held) {
                        let handed = self.column_handed(key, &column);
                        notices.extend(self.column_added(key, &column, &handed)?);
                        self.identity_handed(key, &column);
                        notices.extend(self.constraints_handed(key, &before)?);
                    }
                    return Ok(notices);
                }
                let mut notices = self.altered_alone(key, &rest)?;
                if !(if_not_exists && held) {
                    notices.extend(self.column_added(key, &column, &words_of(&def))?);
                }
                return Ok(notices);
            }
            let named = match a.kw("CONSTRAINT") {
                true => Some(a.ident()?),
                false => None,
            };
            if a.kws(&["NOT", "NULL"]) {
                let column = a.ident()?;
                let no_inherit = a.kws(&["NO", "INHERIT"]);
                if no_inherit && partitioned {
                    return Err(Error::coded(
                        "0A000",
                        "not-null constraints on partitioned tables cannot be NO INHERIT",
                    ));
                }
                if only && heads && !no_inherit {
                    return Err(Error::coded("42P16", "constraint must be added to child tables too"));
                }
                let mut notices = self.altered_alone(key, &rest)?;
                if no_inherit {
                    return Ok(notices);
                }
                let name = self.not_null_of(key, &column);
                for t in self.under(key) {
                    let held = self.table(&t).and_then(|x| x.columns.iter().find(|c| c.name == column)).is_some_and(|c| c.not_null);
                    if !held {
                        notices.extend(self.altered_alone(&t, &format!("ALTER COLUMN {} SET NOT NULL", q(&column)))?);
                        let x = self.table_mut(&t).expect("a table under it");
                        x.not_null_names.retain(|(c, _)| *c != column);
                        x.not_null_names.push((column.clone(), name.clone()));
                    }
                }
                return Ok(notices);
            }
            if !a.is("CHECK") {
                if partitioned && only && heads && a.is("FOREIGN") {
                    let at = a.t.iter().position(|t| Cursor::word_is(Some(t), "REFERENCES"));
                    let referenced = at
                        .and_then(|i| Cursor { t: a.t[i + 1..].to_vec(), i: 0 }.name().ok())
                        .unwrap_or_default();
                    return Err(Error::coded(
                        "42809",
                        format!(
                            "cannot use ONLY for foreign key on partitioned table \"{relation}\" \
                             referencing relation \"{}\"",
                            bare(&referenced)
                        ),
                    ));
                }
                let before = self.constraints_named(key);
                let mut notices = self.altered_alone(key, &rest)?;
                if partitioned && !only {
                    notices.extend(self.constraints_handed(key, &before)?);
                }
                if partition {
                    for n in self.constraints_named(key).into_iter().filter(|n| !before.contains(n)) {
                        self.made_own(key, None, Some(&n));
                    }
                }
                return Ok(notices);
            }
            let no_inherit = a.t.windows(2).any(|w| {
                Cursor::word_is(Some(&w[0]), "NO") && Cursor::word_is(Some(&w[1]), "INHERIT")
            });
            if no_inherit && partitioned {
                return Err(Error::coded(
                    "42P16",
                    format!("cannot add NO INHERIT constraint to partitioned table \"{relation}\""),
                ));
            }
            if only && heads && !no_inherit {
                return Err(Error::coded("42P16", "constraint must be added to child tables too"));
            }
            let before: Vec<String> = self.table(key).map(|t| t.checks.iter().map(|k| k.name.clone()).collect()).unwrap_or_default();
            let mut notices = self.altered_alone(key, &rest)?;
            let made = self
                .table(key)
                .and_then(|t| t.checks.iter().find(|k| !before.contains(&k.name)))
                .map(|k| k.name.clone())
                .or(named);
            if let (Some(name), false) = (made, no_inherit) {
                for child in self.children_of(key) {
                    notices.extend(self.check_added(&child, &name)?);
                }
            }
            return Ok(notices);
        }
        if a.kw("DROP") {
            if a.kw("CONSTRAINT") {
                a.kws(&["IF", "EXISTS"]);
                let name = a.ident()?;
                let check = self.table(key).is_some_and(|t| t.checks.iter().any(|k| k.name == name));
                if !check {
                    // A foreign key standing for its partitioned table's, by its link.
                    let linked = self
                        .table(key)
                        .is_some_and(|t| t.foreign_keys.iter().any(|f| f.name == name && f.from.is_some()));
                    let inherited_key = partition
                        && ((self.table(key).is_some_and(|t| t.keys().any(|k| k.name == name))
                            && !self.hierarchy.local(key).is_some_and(|l| l.constraints.contains(&name)))
                            || linked);
                    if inherited_key {
                        return Err(Error::coded(
                            "42P16",
                            format!("cannot drop inherited constraint \"{name}\" of relation \"{relation}\""),
                        ));
                    }
                    let not_null = self.table(key).and_then(|t| {
                        (0..t.columns.len()).find(|&c| t.columns[c].not_null && t.not_null_name(c) == name).map(|c| t.columns[c].name.clone())
                    });
                    if let Some(column) = not_null {
                        let said = format!("ALTER COLUMN {} DROP NOT NULL", q(&column));
                        return self.altered_through(key, written, only, tokens_of(&said)?);
                    }
                    let handed = self.constraint_clones(key, &name);
                    let mut notices = self.altered_alone(key, &rest)?;
                    for (t, n) in handed {
                        notices.extend(self.altered_alone(&t, &format!("DROP CONSTRAINT {}", q(&n)))?);
                    }
                    return Ok(notices);
                }
                if self.check_parents(key, &name) > 0 {
                    return Err(Error::coded(
                        "42P16",
                        format!("cannot drop inherited constraint \"{name}\" of relation \"{relation}\""),
                    ));
                }
                let mut notices = self.altered_alone(key, &rest)?;
                notices.extend(self.check_dropped_under(key, &name, only)?);
                return Ok(notices);
            }
            a.kw("COLUMN");
            a.kws(&["IF", "EXISTS"]);
            let column = a.ident()?;
            if self.partition_keyed(key, &column) {
                return Err(Error::coded(
                    "42P16",
                    format!(
                        "cannot drop column \"{column}\" because it is part of the partition key of \
                         relation \"{relation}\""
                    ),
                ));
            }
            if self.column_parents(key, &column) > 0 {
                return Err(Error::coded("42P16", format!("cannot drop inherited column \"{column}\"")));
            }
            if only && partitioned && heads {
                return Err(Error::coded(
                    "42P16",
                    "cannot drop column from only the partitioned table when partitions exist\nHINT:  \
                     Do not specify the ONLY keyword.",
                ));
            }
            let mut notices = self.altered_alone(key, &rest)?;
            notices.extend(self.column_dropped_under(key, &column, only, &words_of(&a.t[a.i..]))?);
            return Ok(notices);
        }
        if a.kw("ALTER") {
            a.kw("COLUMN");
            let column = a.ident()?;
            let what = a.t[a.i..].to_vec();
            let mut w = Cursor { t: what.clone(), i: 0 };
            let tail = words_of(&what);
            let under = |d: &Draft| if only { Vec::new() } else { d.under(key) };
            if w.is("TYPE") || w.kws(&["SET", "DATA", "TYPE"]) {
                let whole = std::iter::once(key.to_string())
                    .chain(self.under(key))
                    .find(|t| {
                        self.hierarchy.partitioned(t).is_some_and(|p| p.keys.iter().any(|k| k.whole))
                            && self.hierarchy.children(t).any(|i| {
                                matches!(i.bound, Some(Bound::List(_) | Bound::Range { .. }))
                            })
                    });
                if let Some(t) = whole {
                    return Err(Error::new(format!(
                        "ALTER TABLE {written} {rest} is refused: the partition key of {} reads its \
                         whole row, and its partitions' bounds hold rows of the column's type before \
                         the change",
                        bare(&t)
                    )));
                }
                if self.partition_keyed(key, &column) {
                    return Err(Error::coded(
                        "42P16",
                        format!(
                            "cannot alter column \"{column}\" because it is part of the partition key \
                             of relation \"{relation}\""
                        ),
                    ));
                }
                if self.column_parents(key, &column) > 0 {
                    return Err(Error::coded("42P16", format!("cannot alter inherited column \"{column}\"")));
                }
                if only && heads {
                    return Err(Error::coded(
                        "42P16",
                        format!("type of inherited column \"{column}\" must be changed in child tables too"),
                    ));
                }
                let mut notices = self.altered_alone(key, &rest)?;
                for t in under(self) {
                    notices.extend(self.altered_alone(&t, &format!("ALTER COLUMN {} {tail}", q(&column)))?);
                    notices.extend(self.checks_merged(&t, &column));
                }
                return Ok(notices);
            }
            if w.kws(&["SET", "NOT", "NULL"]) {
                if only && partitioned && heads {
                    return Err(Error::coded(
                        "42P16",
                        "constraint must be added to child tables too\nHINT:  Do not specify the ONLY \
                         keyword.",
                    ));
                }
                let mut notices = self.altered_alone(key, &rest)?;
                self.name_not_nulls();
                let name = self.not_null_of(key, &column);
                for t in under(self) {
                    let held = self.table(&t).and_then(|x| x.columns.iter().find(|c| c.name == column)).is_some_and(|c| c.not_null);
                    if !held {
                        notices.extend(self.altered_alone(&t, &format!("ALTER COLUMN {} SET NOT NULL", q(&column)))?);
                        let x = self.table_mut(&t).expect("a table under it");
                        x.not_null_names.retain(|(c, _)| *c != column);
                        x.not_null_names.push((column.clone(), name.clone()));
                    }
                }
                return Ok(notices);
            }
            if w.kws(&["DROP", "NOT", "NULL"]) {
                let name = self.not_null_of(key, &column);
                if self.not_null_parents(key, &column) > 0 {
                    return Err(Error::coded(
                        "42P16",
                        match partition {
                            true => format!("column \"{column}\" is marked NOT NULL in parent table"),
                            false => format!("cannot drop inherited constraint \"{name}\" of relation \"{relation}\""),
                        },
                    ));
                }
                let mut notices = self.altered_alone(key, &rest)?;
                for t in under(self) {
                    let own = self.hierarchy.local(&t).is_some_and(|l| l.constraints.contains(&self.not_null_of(&t, &column)));
                    let held = self.table(&t).and_then(|x| x.columns.iter().find(|c| c.name == column)).is_some_and(|c| c.not_null);
                    if held && !own && self.not_null_parents(&t, &column) == 0 {
                        notices.extend(self.altered_alone(&t, &format!("ALTER COLUMN {} DROP NOT NULL", q(&column)))?);
                    }
                }
                return Ok(notices);
            }
            let x = Cursor { t: what.clone(), i: 0 };
            let sequence = ["AS", "INCREMENT", "START", "MINVALUE", "MAXVALUE", "NO", "CACHE", "CYCLE"];
            let added = x.is("ADD");
            let dropped = x.is("DROP") && x.peek_at(1).is_some_and(|t| Cursor::word_is(Some(t), "IDENTITY"));
            let identity = added
                || dropped
                || x.is("RESTART")
                || (x.is("SET")
                    && x.peek_at(1).is_some_and(|t| {
                        Cursor::word_is(Some(t), "GENERATED") || sequence.iter().any(|s| Cursor::word_is(Some(t), s))
                    }));
            if identity {
                if partition {
                    return Err(Error::coded(
                        "42P16",
                        match (added, dropped) {
                            (true, _) => "cannot add identity to a column of a partition",
                            (_, true) => "cannot drop identity from a column of a partition",
                            _ => "cannot change identity column of a partition",
                        },
                    ));
                }
                if only && partitioned && (heads || !added) {
                    return Err(Error::coded(
                        "42P16",
                        format!(
                            "{}\nHINT:  Do not specify the ONLY keyword.",
                            match (added, dropped) {
                                (true, _) => "cannot add identity to a column of only the partitioned table",
                                (_, true) => "cannot drop identity from a column of only the partitioned table",
                                _ => "cannot change identity column of only the partitioned table",
                            }
                        ),
                    ));
                }
                let held = self
                    .table(key)
                    .and_then(|t| t.columns.iter().find(|c| c.name == column))
                    .and_then(|c| c.identity.clone());
                let notices = self.altered_alone(key, &rest)?;
                self.identity_handed(key, &column);
                if let (true, Some(i)) = (dropped, held) {
                    self.identity_let_go(&i.sequence);
                }
                return Ok(notices);
            }
            let expression = x.is("SET") && x.peek_at(1).is_some_and(|t| Cursor::word_is(Some(t), "EXPRESSION"));
            let unexpressed = x.is("DROP") && x.peek_at(1).is_some_and(|t| Cursor::word_is(Some(t), "EXPRESSION"));
            if unexpressed && self.column_parents(key, &column) > 0 {
                return Err(Error::coded("42P16", "cannot drop generation expression from inherited column"));
            }
            if unexpressed && only && heads {
                return Err(Error::coded(
                    "0A000",
                    "ALTER TABLE / DROP EXPRESSION must be applied to child tables too",
                ));
            }
            let options = (x.is("SET") || x.is("RESET")) && x.peek_at(1) == Some(&Token::LParen);
            if options {
                return self.altered_alone(key, &rest);
            }
            let recursed = ["DEFAULT", "STATISTICS", "STORAGE", "COMPRESSION"];
            let plain = expression
                || unexpressed
                || ((w.kw("SET") || w.kw("DROP")) && recursed.iter().any(|k| w.is(k)));
            if !plain {
                return Err(not_held());
            }
            let mut notices = self.altered_alone(key, &rest)?;
            for t in under(self) {
                notices.extend(self.altered_alone(&t, &format!("ALTER COLUMN {} {tail}", q(&column)))?);
            }
            return Ok(notices);
        }
        if a.is("RENAME") {
            a.kw("RENAME");
            let constraint = a.kw("CONSTRAINT");
            if !constraint {
                a.kw("COLUMN");
            }
            let from = a.ident()?;
            if !a.kw("TO") {
                return Err(a.wanted("TO"));
            }
            let to = a.ident()?;
            let thing = if constraint { "constraint" } else { "column" };
            let inherited = match constraint {
                true => self.check_parents(key, &from),
                false => self.column_parents(key, &from),
            };
            if inherited > 0 {
                return Err(Error::coded("42P16", format!("cannot rename inherited {thing} \"{from}\"")));
            }
            let reaches = match constraint {
                true => self.children_of(key).iter().any(|c| self.check_parents(c, &from) > 0),
                false => heads,
            };
            if only && reaches {
                return Err(Error::coded(
                    "42P16",
                    format!("inherited {thing} \"{from}\" must be renamed in child tables too"),
                ));
            }
            let said = format!("RENAME {} {} TO {}", thing.to_uppercase(), q(&from), q(&to));
            let mut notices = self.altered_alone(key, &said)?;
            let reached: Vec<String> = std::iter::once(key.to_string()).chain(self.under(key)).collect();
            if !constraint {
                self.expressions_renamed(&reached, &from, &to)?;
            }
            for t in self.under(key) {
                let holds = match constraint {
                    true => self.table(&t).is_some_and(|x| x.checks.iter().any(|k| k.name == from)),
                    false => self.table(&t).is_some_and(|x| x.columns.iter().any(|c| c.name == from)),
                };
                if holds {
                    notices.extend(self.altered_alone(&t, &said)?);
                }
            }
            self.renamed_in_hierarchy(&from, &to, constraint);
            return Ok(notices);
        }
        if partitioned {
            if a.is("SET") && a.peek_at(1) == Some(&Token::LParen) {
                return Err(Error::coded(
                    "42809",
                    "cannot specify storage parameters for a partitioned table\nHINT:  Specify \
                     storage parameters for its leaf partitions instead.",
                ));
            }
            if a.is("CLUSTER") {
                return Err(Error::coded("0A000", "cannot mark index clustered in partitioned table"));
            }
            if a.kws(&["SET", "LOGGED"]) || a.kws(&["SET", "UNLOGGED"]) {
                return Err(Error::coded(
                    "42809",
                    format!(
                        "ALTER action {} cannot be performed on relation \"{relation}\"\nDETAIL:  This \
                         operation is not supported for partitioned tables.",
                        rest.to_uppercase()
                    ),
                ));
            }
            if a.kws(&["SET", "WITHOUT", "CLUSTER"]) {
                return Err(Error::coded("0A000", "cannot mark index clustered in partitioned table"));
            }
            // A trigger enabled or disabled on each partition's clone of it, as 18.6's
            // EnableDisableTrigger recurses.
            if let Some(at) = a.t.iter().position(|t| Cursor::word_is(Some(t), "TRIGGER")) {
                if a.is("ENABLE") || a.is("DISABLE") {
                    let verb = words_of(&a.t[..at]);
                    let which = Cursor { t: a.t[at + 1..].to_vec(), i: 0 }.ident()?;
                    let named: Vec<String> = match which.to_uppercase().as_str() {
                        "ALL" | "USER" => self
                            .triggers
                            .iter()
                            .filter(|t| t.table == key)
                            .map(|t| t.name.clone())
                            .collect(),
                        _ => vec![which.clone()],
                    };
                    let mut notices = self.altered_alone(key, &rest)?;
                    if only {
                        return Ok(notices);
                    }
                    notices.extend(self.clones_enabled(key, &verb, &named)?);
                    return Ok(notices);
                }
            }
            return self.altered_alone(key, &rest);
        }
        self.altered_alone(key, &rest)
    }

    /// An ALTER TABLE action done on the table `key` alone, as written.
    fn altered_alone(&mut self, key: &str, action: &str) -> Result<Vec<String>> {
        let name = match key.split_once('.') {
            Some((s, o)) => format!("{}.{}", q(s), q(o)),
            None => q(key),
        };
        let statement = format!("ALTER TABLE ONLY {name} {action}");
        let tokens = statements(&statement)?.into_iter().next().unwrap_or_default();
        self.reached.push(key.to_string());
        self.alter_table(&tokens, &name)
    }

    /// The partitions right under `key`, in the order they were placed.
    fn partitions_of(&self, key: &str) -> Vec<String> {
        self.hierarchy.children(key).filter(|i| i.bound.is_some()).map(|i| i.child.clone()).collect()
    }

    /// The names of a table's CHECKs, keys, EXCLUDEs and foreign keys.
    fn constraints_named(&self, key: &str) -> Vec<String> {
        let Some(t) = self.table(key) else {
            return Vec::new();
        };
        t.checks
            .iter()
            .map(|k| k.name.clone())
            .chain(t.keys().filter(|k| k.constraint.is_some() || k.exclusion.is_some()).map(|k| k.name.clone()))
            .chain(t.foreign_keys.iter().map(|f| f.name.clone()))
            .collect()
    }

    /// The definition each table under `key` takes of the column just added to it, as 18.6's
    /// ATExecAddColumn hands it on: its type and collation, its generation expression or DEFAULT,
    /// NOT NULL.
    fn column_handed(&self, key: &str, column: &str) -> String {
        let c = self
            .table(key)
            .and_then(|t| t.columns.iter().find(|c| c.name == column))
            .expect("the column added");
        let mut def = format!("{} {}", q(&c.name), written_type(c));
        if let Some(k) = &c.collation {
            match k.split_once('.') {
                Some((s, o)) => def.push_str(&format!(" COLLATE {}.{}", q(s), q(o))),
                None => def.push_str(&format!(" COLLATE {}", q(k))),
            }
        }
        match (&c.generated, &c.default) {
            (Some(g), _) => def.push_str(&format!(
                " GENERATED ALWAYS AS ({}) {}",
                g.expr,
                if g.stored { "STORED" } else { "VIRTUAL" }
            )),
            (None, Some(d)) => def.push_str(&format!(" DEFAULT {d}")),
            (None, None) => {}
        }
        if c.not_null {
            def.push_str(" NOT NULL");
        }
        def
    }

    /// A partitioned table's identity column given to every partition under it, the one sequence
    /// theirs too, or taken from them with its own, as 18.6 keeps a partition's identity its
    /// partitioned table's.
    fn identity_handed(&mut self, key: &str, column: &str) {
        if self.hierarchy.partitioned(key).is_none() {
            return;
        }
        let identity = self
            .table(key)
            .and_then(|t| t.columns.iter().find(|c| c.name == column))
            .and_then(|c| c.identity.clone());
        for t in self.under(key) {
            if let Some(c) = self.table_mut(&t).and_then(|x| x.columns.iter_mut().find(|c| c.name == column)) {
                c.identity = identity.clone();
            }
            self.reached.push(t);
        }
    }

    /// The constraints a statement just made on the table `key` given to the tables under it, as
    /// 18.6's ATExecAddConstraint recurses: each CHECK to every table under it; on a partitioned
    /// table each key and EXCLUDE made on each partition, its name chosen for the partition, and
    /// each foreign key on each partition under its own name.
    fn constraints_handed(&mut self, key: &str, before: &[String]) -> Result<Vec<String>> {
        let mut notices = Vec::new();
        let t = self.table(key).expect("the table").clone();
        for k in t.checks.iter().filter(|k| !before.contains(&k.name)) {
            if self.hierarchy.no_inherits(key, &k.name) {
                continue;
            }
            for child in self.children_of(key) {
                notices.extend(self.check_added(&child, &k.name)?);
            }
        }
        let Some(p) = self.hierarchy.partitioned(key).cloned() else {
            return Ok(notices);
        };
        let keys: Vec<Keyed> = t
            .keys()
            .filter(|k| (k.constraint.is_some() || k.exclusion.is_some()) && !before.contains(&k.name))
            .cloned()
            .collect();
        for k in keys.iter().filter(|k| k.unique) {
            self.unique_through(&p, k, &t)?;
        }
        let referencing: Vec<String> = t
            .foreign_keys
            .iter()
            .filter(|f| !before.contains(&f.name))
            .map(|f| f.name.clone())
            .collect();
        for child in self.partitions_of(key) {
            for k in &keys {
                notices.extend(self.key_handed(key, &k.name, &child)?);
            }
            for f in &referencing {
                self.foreign_key_handed(key, f, &child, true)?;
            }
        }
        Ok(notices)
    }

    /// The key or EXCLUDE `name` of the partitioned table `table` made on its partition `child`,
    /// unless the partition holds one of its definition, then on each partition under that one.
    fn key_handed(&mut self, table: &str, name: &str, child: &str) -> Result<Vec<String>> {
        let t = self.table(table).expect("the partitioned table").clone();
        let k = t.keys().find(|k| k.name == name).expect("the key").clone();
        let c = self.table(child).expect("the partition");
        let written = self.key_written(&t, &k, "\u{1}");
        let own = |n: &str| self.hierarchy.local(child).is_some_and(|l| l.constraints.iter().any(|x| x == n));
        // A partition's own key of the definition stands under the parent's, its own no longer.
        let standing = c.keys().find(|x| own(&x.name) && self.key_written(c, x, "\u{1}") == written).map(|x| x.name.clone());
        let before: Vec<String> = c.keys().map(|x| x.name.clone()).collect();
        if let Some(n) = standing {
            if let Some(l) = self.hierarchy.local.iter_mut().find(|l| l.table == child) {
                l.constraints.retain(|x| *x != n);
            }
            return Ok(Vec::new());
        }
        let new = match child.split_once('.') {
            Some((s, o)) => format!("{}.{}", q(s), q(o)),
            None => q(child),
        };
        let statement = self.key_written(&t, &k, &new);
        let action = statement.strip_prefix(&format!("ALTER TABLE {new} ")).unwrap_or(&statement).to_string();
        let mut notices = self.altered_alone(child, &action)?;
        let c = self.table(child).expect("the partition").clone();
        let Some(made) = c.keys().find(|x| !before.contains(&x.name)).cloned() else {
            return Ok(notices);
        };
        if let Some(p) = self.hierarchy.partitioned(child).cloned() {
            if made.unique {
                self.unique_through(&p, &made, &c)?;
            }
            for g in self.partitions_of(child) {
                notices.extend(self.key_handed(child, &made.name, &g)?);
            }
        }
        Ok(notices)
    }

    /// The foreign key `name` of the partitioned table `table` given to its partition `child`, its
    /// columns the partition's of their names, under its own name, or where the partition holds a
    /// constraint of that name under one chosen as 18.6's addFkConstraint chooses it (the name and
    /// `_1`, `_2`, … free in the schema); then to each partition under that one; nothing where the
    /// partition holds one standing for it. Where `adopt`, an ATTACH's or an ADD's, the partition's
    /// own foreign key equal to it, the first by name, is taken as it instead, under its own name,
    /// as 18.6's tryAttachPartitionForeignKey takes it; one equal but for NOT ENFORCED refused in
    /// 18.6's words.
    fn foreign_key_handed(&mut self, table: &str, name: &str, child: &str, adopt: bool) -> Result<()> {
        use crate::catalog::Action;
        let t = self.table(table).expect("the partitioned table");
        let f = t.foreign_keys.iter().find(|f| f.name == name).expect("the foreign key");
        let c = self.table(child).expect("the partition");
        if c.foreign_keys.iter().any(|g| g.stands_for(name)) {
            return Ok(());
        }
        let at = |i: usize| {
            c.columns
                .iter()
                .position(|x| x.name == t.columns[i].name)
                .expect("a partition holds its partitioned table's columns")
        };
        let moved = |a: &Action| match a {
            Action::SetNull(v) => Action::SetNull(v.iter().map(|&i| at(i)).collect()),
            Action::SetDefault(v) => Action::SetDefault(v.iter().map(|&i| at(i)).collect()),
            other => other.clone(),
        };
        let mut g = f.clone();
        g.columns = f.columns.iter().map(|&i| at(i)).collect();
        g.on_delete = moved(&f.on_delete);
        g.on_update = moved(&f.on_update);
        g.from = Some(name.to_string());
        g.taken = false;
        let mut adopted = None;
        if adopt {
            // Its own, standing for none of the table's.
            let mut own: Vec<&crate::catalog::ForeignKey> =
                c.foreign_keys.iter().filter(|x| x.from.is_none()).collect();
            own.sort_by(|x, y| x.name.cmp(&y.name));
            let kind = std::mem::discriminant::<Action>;
            for x in own {
                if x.parent != g.parent || x.columns != g.columns || x.parent_columns != g.parent_columns {
                    continue;
                }
                if x.enforced != g.enforced {
                    return Err(Error::coded(
                        "42P17",
                        format!(
                            "constraint \"{name}\" enforceability conflicts with constraint \"{}\" on \
                             relation \"{}\"",
                            x.name,
                            bare(child)
                        ),
                    ));
                }
                let equal = x.deferrable == g.deferrable
                    && x.deferred == g.deferred
                    && kind(&x.on_update) == kind(&g.on_update)
                    && kind(&x.on_delete) == kind(&g.on_delete)
                    && x.full == g.full
                    && x.period == g.period;
                if equal {
                    adopted = Some(x.name.clone());
                    break;
                }
            }
        }
        if let Some(own) = adopted {
            let p = self.table_mut(child).expect("the partition");
            let x = p.foreign_keys.iter_mut().find(|x| x.name == own).expect("its own");
            x.from = Some(name.to_string());
            x.taken = true;
            // A valid key's rows were all checked: its own is checked now where it was not.
            x.valid |= g.valid;
            self.reached.push(child.to_string());
            return Ok(());
        }
        let schema = schema_of(child).to_string();
        if self.constraint_named(child, name) {
            g.name = choose(name, None, "", &|n| self.constraint(&schema, n));
        }
        let made = g.name.clone();
        self.push_check_name(qualified(&schema, &made));
        self.table_mut(child).expect("the partition").foreign_keys.push(g);
        self.reached.push(child.to_string());
        for p in self.partitions_of(child) {
            self.foreign_key_handed(child, &made, &p, adopt)?;
        }
        Ok(())
    }

    /// Each partition's key, EXCLUDE or foreign key made from the partitioned table `key`'s
    /// constraint `name`, at any depth, by the partition and its name: what a DROP CONSTRAINT of
    /// it takes with it.
    fn constraint_clones(&self, key: &str, name: &str) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let Some(t) = self.table(key) else {
            return out;
        };
        let written = t
            .keys()
            .find(|k| k.name == name && (k.constraint.is_some() || k.exclusion.is_some()))
            .map(|k| self.key_written(t, k, "\u{1}"));
        let referencing = t.foreign_keys.iter().any(|f| f.name == name);
        for child in self.partitions_of(key) {
            let Some(c) = self.table(&child) else { continue };
            let own = |n: &str| self.hierarchy.local(&child).is_some_and(|l| l.constraints.iter().any(|x| x == n));
            let found = match &written {
                Some(w) => c
                    .keys()
                    .filter(|j| j.constraint.is_some() || j.exclusion.is_some())
                    .find(|j| !own(&j.name) && self.key_written(c, j, "\u{1}") == *w)
                    .map(|j| j.name.clone()),
                None if referencing && !own(name) => {
                    c.foreign_keys.iter().find(|g| g.stands_for(name)).map(|g| g.name.clone())
                }
                None => None,
            };
            if let Some(n) = found {
                out.extend(self.constraint_clones(&child, &n));
                out.push((child.clone(), n));
            }
        }
        out
    }

    /// The column `from` renamed `to` in each partition key expression of the tables named, as
    /// 18.6 keeps an expression by its columns' numbers.
    fn expressions_renamed(&mut self, tables: &[String], from: &str, to: &str) -> Result<()> {
        let renamed = |sql: &str| -> Result<String> {
            let t = tokens_of(sql)?;
            let new = tokens_of(&q(to))?.into_iter().next().expect("a name");
            let out: Vec<Token> = t
                .iter()
                .enumerate()
                .map(|(i, w)| {
                    let named = Cursor::word_is(Some(w), from)
                        && t.get(i + 1) != Some(&Token::LParen)
                        && (i == 0 || t[i - 1] != Token::Period);
                    if named { new.clone() } else { w.clone() }
                })
                .collect();
            Ok(words_of(&out))
        };
        for p in self.hierarchy.partitioned.iter_mut().filter(|p| tables.contains(&p.table)) {
            for k in &mut p.keys {
                if let Some(e) = k.expr.as_mut() {
                    *e = renamed(e)?;
                }
                if let Some(e) = k.inner.as_mut() {
                    *e = renamed(e)?;
                }
            }
        }
        Ok(())
    }

    /// Each partition's clone of the triggers `named` of the partitioned table `key` enabled or
    /// disabled as the statement says, at any depth, as 18.6's EnableDisableTrigger recurses.
    fn clones_enabled(&mut self, key: &str, verb: &str, named: &[String]) -> Result<Vec<String>> {
        let mut notices = Vec::new();
        for child in self.partitions_of(key) {
            let clones: Vec<String> = self
                .triggers
                .iter()
                .filter(|t| t.table == child && t.parent.as_deref() == Some(key) && named.contains(&t.name))
                .map(|t| t.name.clone())
                .collect();
            for n in &clones {
                notices.extend(self.altered_alone(&child, &format!("{verb} TRIGGER {}", q(n)))?);
            }
            notices.extend(self.clones_enabled(&child, verb, &clones)?);
        }
        Ok(notices)
    }

    /// The tables right under `key`, in the order they were placed.
    fn children_of(&self, key: &str) -> Vec<String> {
        self.hierarchy.children(key).map(|i| i.child.clone()).collect()
    }

    /// Every table under `key`, at any depth, each once, nearest first.
    fn under(&self, key: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut at = 0;
        let mut next = self.children_of(key);
        while at < next.len() {
            let t = next[at].clone();
            at += 1;
            if !out.contains(&t) {
                next.extend(self.children_of(&t));
                out.push(t);
            }
        }
        out
    }

    /// How many of a table's parents hold a column of the name.
    fn column_parents(&self, key: &str, column: &str) -> usize {
        self.hierarchy
            .parents(key)
            .filter(|i| self.table(&i.parent).is_some_and(|t| t.columns.iter().any(|c| c.name == column && !c.is_keyed())))
            .count()
    }

    /// How many of a table's parents hold a CHECK of the name they hand down.
    fn check_parents(&self, key: &str, name: &str) -> usize {
        self.hierarchy
            .parents(key)
            .filter(|i| {
                self.table(&i.parent).is_some_and(|t| t.checks.iter().any(|k| k.name == name))
                    && !self.hierarchy.no_inherits(&i.parent, name)
            })
            .count()
    }

    /// How many of a table's parents hold the column NOT NULL.
    fn not_null_parents(&self, key: &str, column: &str) -> usize {
        self.hierarchy
            .parents(key)
            .filter(|i| self.table(&i.parent).is_some_and(|t| t.columns.iter().any(|c| c.name == column && c.not_null)))
            .count()
    }

    /// The name of a column's NOT NULL constraint.
    fn not_null_of(&self, key: &str, column: &str) -> String {
        let t = self.table(key).expect("the table");
        match t.columns.iter().position(|c| c.name == column) {
            Some(at) => t.not_null_name(at),
            None => format!("{}_{column}_not_null", bare(key)),
        }
    }

    /// Whether a column is a partition key of the table, or read by one of its expressions.
    fn partition_keyed(&self, key: &str, column: &str) -> bool {
        self.hierarchy.partitioned(key).is_some_and(|p| {
            p.keys.iter().any(|k| {
                k.column.as_deref() == Some(column)
                    || k.expr.as_deref().is_some_and(|e| {
                        tokens_of(e).is_ok_and(|t| t.iter().any(|w| Cursor::word_is(Some(w), column)))
                    })
            })
        })
    }

    /// A column or a CHECK renamed where the hierarchy keeps it by name: a partition key's column,
    /// what each table under a parent declared of its own, the CHECKs made NO INHERIT.
    fn renamed_in_hierarchy(&mut self, from: &str, to: &str, constraint: bool) {
        let h = &mut self.hierarchy;
        let swap = |n: &mut String| {
            if n == from {
                *n = to.to_string();
            }
        };
        for l in &mut h.local {
            match constraint {
                true => l.constraints.iter_mut().for_each(swap),
                false => l.columns.iter_mut().for_each(swap),
            }
        }
        match constraint {
            true => h.no_inherit.iter_mut().for_each(|(_, k)| swap(k)),
            false => {
                for p in &mut h.partitioned {
                    for k in &mut p.keys {
                        if let Some(c) = k.column.as_mut() {
                            swap(c);
                        }
                    }
                }
            }
        }
    }

    /// A column added to the table `key` given to each table right under it: merged where the
    /// table holds one of the name and its type, refused where of another type, else added as the
    /// parent's and handed on, as 18.6's ATExecAddColumn recurses.
    fn column_added(&mut self, key: &str, column: &str, def: &str) -> Result<Vec<String>> {
        let ty = self.table(key).and_then(|t| t.columns.iter().find(|c| c.name == column)).map(|c| c.ty);
        let not_null = self.table(key).and_then(|t| t.columns.iter().find(|c| c.name == column)).is_some_and(|c| c.not_null);
        self.name_not_nulls();
        let name = self.not_null_of(key, column);
        let mut notices = Vec::new();
        for child in self.children_of(key) {
            let held = self.table(&child).and_then(|t| t.columns.iter().find(|c| c.name == column && !c.is_keyed())).map(|c| c.ty);
            match held {
                Some(t) if Some(t) != ty => {
                    return Err(Error::coded(
                        "42804",
                        format!("child table \"{}\" has different type for column \"{column}\"", bare(&child)),
                    ))
                }
                Some(_) => notices.push(format!(
                    "merging definition of column \"{column}\" for child \"{}\"",
                    bare(&child)
                )),
                None => {
                    notices.extend(self.altered_alone(&child, &format!("ADD COLUMN {def}"))?);
                    if not_null {
                        let x = self.table_mut(&child).expect("a table under it");
                        x.not_null_names.retain(|(c, _)| c != column);
                        x.not_null_names.push((column.to_string(), name.clone()));
                    }
                    notices.extend(self.column_added(&child, column, def)?);
                }
            }
        }
        Ok(notices)
    }

    /// A column dropped from the table `key`, then from each table right under it that neither
    /// declared it nor takes it from another parent, as 18.6's ATExecDropColumn recurses; under
    /// ONLY, each such column made the table's own.
    fn column_dropped_under(&mut self, key: &str, column: &str, only: bool, tail: &str) -> Result<Vec<String>> {
        let mut notices = Vec::new();
        for child in self.children_of(key) {
            if !self.table(&child).is_some_and(|t| t.columns.iter().any(|c| c.name == column)) {
                continue;
            }
            let own = self.hierarchy.local(&child).is_some_and(|l| l.columns.iter().any(|c| c == column));
            if only {
                self.made_own(&child, Some(column), None);
            } else if !own && self.column_parents(&child, column) == 0 {
                notices.extend(self.altered_alone(&child, &format!("DROP COLUMN {} {tail}", q(column)))?);
                notices.extend(self.column_dropped_under(&child, column, false, tail)?);
            }
        }
        Ok(notices)
    }

    /// A CHECK added to the table `key` given to `child`: merged where it holds one of the name
    /// and expression, refused where of another, else added and handed on, as 18.6's
    /// AddRelationNewConstraints recurses.
    fn check_added(&mut self, child: &str, name: &str) -> Result<Vec<String>> {
        let mut notices = Vec::new();
        if let Some(k) = self.table(child).and_then(|t| t.checks.iter().find(|k| k.name == name)) {
            let mine = k.expr.to_string();
            let parent = self
                .hierarchy
                .parents(child)
                .find_map(|i| self.table(&i.parent).and_then(|t| t.checks.iter().find(|k| k.name == name)))
                .map(|k| k.expr.to_string());
            if parent.as_deref() != Some(mine.as_str()) {
                return Err(Error::coded(
                    "42710",
                    format!("constraint \"{name}\" for relation \"{}\" already exists", bare(child)),
                ));
            }
            notices.push(format!("merging constraint \"{name}\" with inherited definition"));
            return Ok(notices);
        }
        // The parent's CHECK itself, as it was read where it was added.
        let given = self
            .hierarchy
            .parents(child)
            .find_map(|i| self.table(&i.parent).and_then(|t| t.checks.iter().find(|k| k.name == name)))
            .cloned()
            .expect("the CHECK handed on");
        self.push_check_name(qualified(schema_of(child), name));
        self.table_mut(child).expect("a table under it").checks.push(given);
        self.reached.push(child.to_string());
        for c in self.children_of(child) {
            notices.extend(self.check_added(&c, name)?);
        }
        Ok(notices)
    }

    /// A CHECK dropped from the table `key`, then from each table right under it that neither
    /// declared it nor takes it from another parent; under ONLY, each such CHECK made the table's
    /// own.
    fn check_dropped_under(&mut self, key: &str, name: &str, only: bool) -> Result<Vec<String>> {
        let mut notices = Vec::new();
        for child in self.children_of(key) {
            if !self.table(&child).is_some_and(|t| t.checks.iter().any(|k| k.name == name)) {
                continue;
            }
            let own = self.hierarchy.local(&child).is_some_and(|l| l.constraints.iter().any(|c| c == name));
            if only {
                self.made_own(&child, None, Some(name));
            } else if !own && self.check_parents(&child, name) == 0 {
                notices.extend(self.altered_alone(&child, &format!("DROP CONSTRAINT {}", q(name)))?);
                notices.extend(self.check_dropped_under(&child, name, false)?);
            }
        }
        Ok(notices)
    }

    /// The notices 18.6 says where a column's type changed under a table whose CHECK of a
    /// parent's name, made its own too, reads it: each made again and merged.
    fn checks_merged(&self, key: &str, column: &str) -> Vec<String> {
        let Some(t) = self.table(key) else {
            return Vec::new();
        };
        t.checks
            .iter()
            .filter(|k| self.check_parents(key, &k.name) > 0)
            .filter(|k| self.hierarchy.local(key).is_some_and(|l| l.constraints.contains(&k.name)))
            .filter(|k| references(&k.expr).iter().any(|r| r == column))
            .map(|k| format!("merging constraint \"{}\" with inherited definition", k.name))
            .collect()
    }

    /// A column or a constraint of a table under a parent made its own.
    fn made_own(&mut self, table: &str, column: Option<&str>, constraint: Option<&str>) {
        if !self.hierarchy.local.iter().any(|l| l.table == table) {
            self.hierarchy.local.push(Local { table: table.to_string(), columns: Vec::new(), constraints: Vec::new() });
        }
        let l = self.hierarchy.local.iter_mut().find(|l| l.table == table).expect("its own");
        if let Some(c) = column.filter(|c| !l.columns.iter().any(|x| x == c)) {
            l.columns.push(c.to_string());
        }
        if let Some(k) = constraint.filter(|k| !l.constraints.iter().any(|x| x == k)) {
            l.constraints.push(k.to_string());
        }
    }

    /// The tables a DROP TABLE of `tables` takes with it, and its notices: a partitioned table's
    /// partitions, at any depth; a parent's children under CASCADE, each named, and refused without
    /// it, every child named, as 18.6's dependencies refuse it.
    pub(super) fn under_dropped(&self, tables: &[String], cascade: bool) -> Result<(Vec<String>, Vec<String>)> {
        let mut out: Vec<String> = Vec::new();
        let mut children: Vec<(String, String)> = Vec::new();
        let mut walked: Vec<String> = tables.to_vec();
        let mut at = 0;
        while at < walked.len() {
            let t = walked[at].clone();
            at += 1;
            for i in self.hierarchy.children(&t) {
                if walked.contains(&i.child) {
                    continue;
                }
                if i.bound.is_none() {
                    children.push((i.child.clone(), t.clone()));
                }
                walked.push(i.child.clone());
                out.push(i.child.clone());
            }
        }
        let catalog = self.so_far();
        let word = |t: &str| {
            let oid = self.oids.of(&crate::oids::Object::Class(crate::oids::full(t))).unwrap_or(0);
            crate::cascade::described(&catalog, crate::deparse::depend::Addr::of(crate::deparse::depend::CLASS, oid))
        };
        let lines: Vec<String> =
            children.iter().map(|(c, p)| format!("{} depends on {}", word(c), word(p))).collect();
        if !children.is_empty() && !cascade {
            return Err(Error::coded(
                "2BP01",
                format!(
                    "cannot drop {} because other objects depend on it\nDETAIL:  {}\nHINT:  \
                     Use DROP ... CASCADE to drop the dependent objects too.",
                    word(&children[0].1),
                    lines.join("\n")
                ),
            ));
        }
        let cascaded: Vec<String> =
            children.iter().map(|(c, _)| format!("drop cascades to {}", word(c))).collect();
        let notices = match cascaded.len() {
            0 => Vec::new(),
            1 => cascaded,
            n => vec![format!(
                "drop cascades to {n} other objects\nDETAIL:  {}",
                cascaded.join("\n")
            )],
        };
        Ok((out, notices))
    }

    /// CREATE INDEX on a partitioned table, as 18.6's DefineIndex makes it: the partitioned table's
    /// own index, then under ONLY nothing more, else on each partition an index of its own not yet
    /// attached of the same definition attached under it, or one made as the partition's own
    /// CREATE INDEX makes it, its name chosen for the partition; none for any other table.
    pub(super) fn index_through(&mut self, tokens: &[Token]) -> Result<Option<Vec<String>>> {
        let c = Cursor::new(tokens);
        let Some(on) = c.t.iter().position(|t| Cursor::word_is(Some(t), "ON")) else {
            return Ok(None);
        };
        let mut n = Cursor { t: c.t[on + 1..].to_vec(), i: 0 };
        let only = n.kw("ONLY");
        let Ok(written_name) = n.name() else {
            return Ok(None);
        };
        let key = self.relation_key(&written_name);
        let Some(p) = self.hierarchy.partitioned(&key).cloned() else {
            return Ok(None);
        };
        if c.t[..on].iter().any(|t| Cursor::word_is(Some(t), "CONCURRENTLY")) {
            return Err(Error::coded(
                "0A000",
                format!("cannot create index on partitioned table \"{}\" concurrently", bare(&key)),
            ));
        }
        let before = self.table(&key).expect("the partitioned table").indexes.len();
        let mut notices = self.create_index(tokens)?;
        let t = self.table(&key).expect("the partitioned table");
        let Some(k) = t.indexes.get(before).cloned() else {
            return Ok(Some(notices));
        };
        if k.unique {
            self.unique_through(&p, &k, t)?;
        }
        if !only {
            let partitions: Vec<String> = self
                .hierarchy
                .children(&key)
                .filter(|i| i.bound.is_some())
                .map(|i| i.child.clone())
                .collect();
            for child in partitions {
                notices.extend(self.index_linked(&key, &k.name, &child)?);
            }
        }
        Ok(Some(notices))
    }

    /// Refused where a unique index of a partitioned table lacks a column its partition key names,
    /// or the key names an expression, in 18.6's words.
    fn unique_through(&self, p: &Partitioned, k: &Keyed, t: &Declared) -> Result<()> {
        if p.keys.iter().any(|x| x.expressed()) {
            return Err(Error::coded(
                "0A000",
                "unsupported UNIQUE constraint with partition key definition\nDETAIL:  UNIQUE \
                 constraints cannot be used when partition keys include expressions.",
            ));
        }
        for x in &p.keys {
            let n = x.column.as_deref().unwrap_or_default();
            let held = k.levels.iter().zip(&k.keys).any(|(l, written)| {
                matches!(l, Level::Column(c) if t.columns[*c].name == n && *written == n)
            });
            if !held {
                return Err(Error::coded(
                    "0A000",
                    format!(
                        "unique constraint on partitioned table must include all partitioning \
                         columns\nDETAIL:  UNIQUE constraint on table \"{}\" lacks column \"{n}\" \
                         which is part of the partition key.",
                        bare(&p.table)
                    ),
                ));
            }
        }
        Ok(())
    }

    /// The index `index` of the partitioned table `table` given to its partition `child`: an index
    /// of the partition's of the same definition that no index stands over yet attached under it,
    /// else one made on the partition as its own CREATE INDEX makes it, a partition partitioned in
    /// turn taking it on each of its own.
    pub(super) fn index_linked(&mut self, table: &str, index: &str, child: &str) -> Result<Vec<String>> {
        let t = self.table(table).expect("the partitioned table");
        let k = t.indexes.iter().find(|k| k.name == index).expect("the index");
        let written = self.key_written(t, k, "\u{1}");
        let c = self.table(child).expect("the partition");
        let found = c
            .indexes
            .iter()
            .filter(|j| j.constraint.is_none() && j.exclusion.is_none())
            .filter(|j| self.hierarchy.index_parent(child, &j.name).is_none())
            .find(|j| self.key_written(c, j, "\u{1}") == written)
            .map(|j| j.name.clone());
        let mut notices = Vec::new();
        let name = match found {
            Some(n) => n,
            None => {
                let new = match child.split_once('.') {
                    Some((s, o)) => format!("{}.{}", q(s), q(o)),
                    None => q(child),
                };
                let statement = self.key_written(t, k, &new);
                let before = c.indexes.len();
                let tokens = statements(&statement)?.into_iter().next().unwrap_or_default();
                notices.extend(self.apply(&tokens)?);
                self.reached.push(child.to_string());
                self.table(child).expect("the partition").indexes[before].name.clone()
            }
        };
        self.hierarchy.indexes.push(crate::hierarchy::IndexUnder {
            table: child.to_string(),
            index: name,
            parent_table: table.to_string(),
            parent: index.to_string(),
        });
        Ok(notices)
    }

    /// ALTER INDEX … ATTACH PARTITION: the index of a partition attached under the index of its
    /// partitioned table, as 18.6's ATExecAttachPartitionIdx checks it; nothing done where it
    /// stands there already.
    pub(super) fn index_attached(&mut self, schema: &str, parent: &str, written_child: &str) -> Result<()> {
        let holding = |d: &Draft, s: &str, n: &str| {
            d.tables
                .iter()
                .find(|t| crate::path::parts(&t.name).0 == s && t.keys().any(|k| k.name == n))
                .map(|t| t.name.clone())
        };
        let table = holding(self, schema, parent).expect("the index's table");
        if self.hierarchy.partitioned(&table).is_none() {
            return Err(Error::coded(
                "42809",
                format!(
                    "ALTER action ATTACH PARTITION cannot be performed on relation \"{parent}\"\n\
                     DETAIL:  This operation is not supported for indexes."
                ),
            ));
        }
        let (cs, child) = match written_child.rsplit_once('.') {
            Some((s, n)) => (s.to_string(), n.to_string()),
            None => (self.relation_schema(written_child), written_child.to_string()),
        };
        let Some(on) = holding(self, &cs, &child) else {
            return Err(Error::coded(
                "42P01",
                format!("relation \"{written_child}\" does not exist"),
            ));
        };
        let refused = |code: &'static str, detail: String| {
            Error::coded(
                code,
                format!(
                    "cannot attach index \"{child}\" as a partition of index \"{parent}\"\n\
                     DETAIL:  {detail}"
                ),
            )
        };
        let current = self.hierarchy.index_parent(&on, &child);
        if current.is_some_and(|u| u.parent_table == table && u.parent == parent) {
            return Ok(());
        }
        // A constraint's index: the partition's of its definition made from it, unless its own.
        let t = self.table(&table).expect("the partitioned table");
        let k = t.keys().find(|k| k.name == parent).expect("the index").clone();
        let c = self.table(&on).expect("the partition");
        let j = c.keys().find(|k| k.name == child).expect("the index").clone();
        let constraint = |k: &Keyed| k.constraint.is_some() || k.exclusion.is_some();
        let own = |d: &Draft, n: &str| d.hierarchy.local(&on).is_some_and(|l| l.constraints.iter().any(|x| x == n));
        let written = self.key_written(t, &k, "\u{1}");
        let made = c
            .keys()
            .find(|x| constraint(x) && !own(self, &x.name) && self.key_written(c, x, "\u{1}") == written)
            .map(|x| x.name.clone());
        let bound_here = self.hierarchy.bound(&on).map(|b| b.0) == Some(table.as_str());
        if constraint(&k) && bound_here && made.as_deref() == Some(child.as_str()) {
            return Ok(());
        }
        if self.hierarchy.index_children(&table, parent).any(|u| u.table == on)
            || (constraint(&k) && bound_here && made.is_some())
        {
            return Err(refused(
                "55000",
                format!("Another index is already attached for partition \"{}\".", bare(&on)),
            ));
        }
        if current.is_some() {
            return Err(refused(
                "55000",
                format!("Index \"{child}\" is already attached to another index."),
            ));
        }
        if self.hierarchy.bound(&on).map(|b| b.0) != Some(table.as_str()) {
            return Err(refused(
                "55000",
                format!(
                    "Index \"{child}\" is not an index on any partition of table \"{}\".",
                    bare(&table)
                ),
            ));
        }
        let t = self.table(&table).expect("the partitioned table");
        let c = self.table(&on).expect("the partition");
        // A constraint's index and a plain one match where they key the same columns alike.
        let same = match constraint(&k) == constraint(&j) {
            true => self.key_written(t, &k, "\u{1}") == self.key_written(c, &j, "\u{1}"),
            false => {
                let named = |d: &Declared, k: &Keyed| -> Vec<String> {
                    k.levels.iter().map(|l| d.columns[l.column()].name.clone()).collect()
                };
                k.exclusion.is_none()
                    && j.exclusion.is_none()
                    && k.unique == j.unique
                    && k.method == j.method
                    && k.predicate == j.predicate
                    && k.include == j.include
                    && k.keys == j.keys
                    && named(t, &k) == named(c, &j)
            }
        };
        if !same {
            return Err(refused("42P17", "The index definitions do not match.".into()));
        }
        if constraint(&k) {
            if !constraint(&j) {
                return Err(refused(
                    "42P17",
                    format!(
                        "The index \"{parent}\" belongs to a constraint in table \"{}\" but no \
                         constraint exists for index \"{child}\".",
                        bare(&table)
                    ),
                ));
            }
            // Its constraint the partitioned table's from now on, as ConstraintSetParentConstraint.
            if let Some(l) = self.hierarchy.local.iter_mut().find(|l| l.table == on) {
                l.constraints.retain(|x| *x != child);
            }
            return Ok(());
        }
        self.hierarchy.indexes.push(crate::hierarchy::IndexUnder {
            table: on,
            index: child,
            parent_table: table,
            parent: parent.to_string(),
        });
        Ok(())
    }

    /// ALTER TABLE … ATTACH PARTITION, read in 18.6's order: the partitioned table partitioned, the
    /// table no partition or child already, none of its columns past the partitioned table's; its
    /// bound read as a new partition's; then each of the partitioned table's columns of its type and
    /// NOT NULL where that one is, and each of its CHECKs, as MergeAttributesIntoExisting and
    /// MergeConstraintsIntoExisting ask. Its keys made from the partitioned table's.
    fn attached(&mut self, parent: &str, child: &str, bound: &[Token]) -> Result<Vec<String>> {
        self.reached.push(child.to_string());
        if self.hierarchy.partitioned(parent).is_none() {
            return Err(Error::coded(
                "42809",
                format!(
                    "ALTER action ATTACH PARTITION cannot be performed on relation \"{}\"\nDETAIL:  \
                     This operation is not supported for tables.",
                    bare(parent)
                ),
            ));
        }
        if self.hierarchy.bound(child).is_some() {
            return Err(Error::coded("42809", format!("\"{}\" is already a partition", bare(child))));
        }
        if self.hierarchy.parents(child).next().is_some() {
            return Err(Error::coded("42809", "cannot attach inheritance child as partition"));
        }
        if self.hierarchy.children(child).next().is_some() && self.hierarchy.partitioned(child).is_none() {
            return Err(Error::coded("42809", "cannot attach inheritance parent as partition"));
        }
        if child == parent || self.inherits_from(parent, child) {
            return Err(Error::coded(
                "42P07",
                format!(
                    "circular inheritance not allowed\nDETAIL:  \"{}\" is already a child of \"{}\".",
                    bare(parent),
                    bare(child)
                ),
            ));
        }
        let (p, t) = (self.table(parent).unwrap().clone(), self.table(child).unwrap().clone());
        let own = |d: &Declared| -> Vec<Column> {
            d.columns.iter().filter(|c| !c.is_keyed()).cloned().collect()
        };
        let (pc, tc) = (own(&p), own(&t));
        if let Some(c) = tc.iter().find(|c| !pc.iter().any(|x| x.name == c.name)) {
            return Err(Error::coded(
                "42804",
                format!(
                    "table \"{}\" contains column \"{}\" not found in parent \"{}\"\nDETAIL:  The \
                     new partition may contain only the columns present in parent.",
                    bare(child),
                    c.name,
                    bare(parent)
                ),
            ));
        }
        self.transition_refused(child, true)?;
        let b = self.bound_read(child, parent, bound)?;
        self.columns_held(&p, &t)?;
        // Its keys: each of the partitioned table's it lacks, made on it.
        let new = match child.split_once('.') {
            Some((s, o)) => format!("{}.{}", q(s), q(o)),
            None => q(child),
        };
        let mut notices = Vec::new();
        for k in p.keys().filter(|k| k.constraint.is_some() || k.exclusion.is_some()) {
            let held = t.keys().any(|x| x.keys == k.keys && x.unique == k.unique);
            if !held {
                let statement = self.key_written(&p, k, &new);
                let tokens = statements(&statement)?.into_iter().next().unwrap_or_default();
                notices.extend(self.apply(&tokens)?);
            }
        }
        self.hierarchy.inherits.push(Inherit {
            child: child.to_string(),
            parent: parent.to_string(),
            seqno: 1,
            bound: Some(b),
        });
        // A partition's columns are never its own; its constraints but for those it takes are.
        let inherited: Vec<String> = p
            .checks
            .iter()
            .map(|k| k.name.clone())
            .collect();
        let constraints = t
            .checks
            .iter()
            .map(|k| k.name.clone())
            .filter(|n| !inherited.contains(n))
            .collect();
        self.hierarchy.local.retain(|l| l.table != child);
        self.hierarchy.local.push(Local {
            table: child.to_string(),
            columns: Vec::new(),
            constraints,
        });
        for i in self.plain_indexes(parent) {
            notices.extend(self.index_linked(parent, &i, child)?);
        }
        self.triggers_cloned(parent, child, false)?;
        self.handed_on_placing(parent, child, true)?;
        Ok(notices)
    }

    /// What a DROP INDEX of `indexes` (each by its schema and name) takes with it: every index
    /// attached under one, at any depth; refused where one is attached under an index the
    /// statement does not drop, as 18.6's dependencies refuse it.
    pub(super) fn indexes_under_dropped(
        &self,
        indexes: &[(String, String)],
    ) -> Result<Vec<crate::deparse::depend::Addr>> {
        use crate::deparse::depend::{Addr, CLASS};
        let on = |s: &str, n: &str| {
            self.tables
                .iter()
                .find(|t| crate::path::parts(&t.name).0 == s && t.indexes.iter().any(|k| k.name == n))
                .map(|t| t.name.clone())
        };
        let class = |t: &str, n: &str| {
            let s = crate::path::parts(&crate::oids::full(t)).0.to_string();
            self.oids.of(&crate::oids::Object::Class(format!("{s}.{n}"))).unwrap_or(0)
        };
        let mut walked: Vec<(String, String)> = Vec::new();
        for (s, n) in indexes {
            let Some(t) = on(s, n) else { continue };
            if let Some(u) = self.hierarchy.index_parent(&t, n) {
                let ps = crate::path::parts(&crate::oids::full(&u.parent_table)).0.to_string();
                if !indexes.iter().any(|(x, y)| *x == ps && *y == u.parent) {
                    let catalog = self.so_far();
                    let word = |t: &str, n: &str| {
                        crate::cascade::described(&catalog, Addr::of(CLASS, class(t, n)))
                    };
                    return Err(Error::coded(
                        "2BP01",
                        format!(
                            "cannot drop {} because {} requires it\nHINT:  You can drop {} instead.",
                            word(&t, n),
                            word(&u.parent_table, &u.parent),
                            word(&u.parent_table, &u.parent)
                        ),
                    ));
                }
            }
            walked.push((t, n.clone()));
        }
        let mut out = Vec::new();
        let mut at = 0;
        while at < walked.len() {
            let (t, n) = walked[at].clone();
            at += 1;
            for u in self.hierarchy.index_children(&t, &n) {
                out.push(Addr::of(CLASS, class(&u.table, &u.index)));
                walked.push((u.table.clone(), u.index.clone()));
            }
        }
        Ok(out)
    }

    /// The indexes under partitioned tables' indexes kept only where both still stand.
    pub(super) fn indexes_standing(&mut self) {
        let stands = |d: &Draft, t: &str, n: &str| {
            d.table(t).is_some_and(|x| x.indexes.iter().any(|k| k.name == n))
        };
        let kept: Vec<crate::hierarchy::IndexUnder> = self
            .hierarchy
            .indexes
            .iter()
            .filter(|u| stands(self, &u.table, &u.index) && stands(self, &u.parent_table, &u.parent))
            .cloned()
            .collect();
        self.hierarchy.indexes = kept;
    }

    /// The indexes of a table that are neither a key nor an EXCLUDE, by name.
    fn plain_indexes(&self, table: &str) -> Vec<String> {
        self.table(table)
            .map(|t| {
                t.indexes
                    .iter()
                    .filter(|k| k.constraint.is_none() && k.exclusion.is_none())
                    .map(|k| k.name.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The table `t` holds each column of `p` of its type, NOT NULL where that one is, and each of
    /// its CHECKs but those NO INHERIT, of the same expression; refused in 18.6's words.
    fn columns_held(&self, p: &Declared, t: &Declared) -> Result<()> {
        let child = bare(&t.name);
        for col in p.columns.iter().filter(|c| !c.is_keyed()) {
            let Some(mine) = t.columns.iter().find(|c| c.name == col.name && !c.is_keyed()) else {
                return Err(Error::coded(
                    "42804",
                    format!("child table is missing column \"{}\"", col.name),
                ));
            };
            if mine.ty != col.ty {
                return Err(Error::coded(
                    "42804",
                    format!(
                        "child table \"{child}\" has different type for column \"{}\"",
                        col.name
                    ),
                ));
            }
            if col.not_null && !mine.not_null {
                return Err(Error::coded(
                    "42804",
                    format!(
                        "column \"{}\" in child table \"{child}\" must be marked NOT NULL",
                        col.name
                    ),
                ));
            }
        }
        for k in &p.checks {
            if self.hierarchy.no_inherits(&p.name, &k.name) {
                continue;
            }
            match t.checks.iter().find(|x| x.name == k.name) {
                None => {
                    return Err(Error::coded(
                        "42804",
                        format!("child table is missing constraint \"{}\"", k.name),
                    ))
                }
                Some(x) if x.expr.to_string() != k.expr.to_string() => {
                    return Err(Error::coded(
                        "42804",
                        format!(
                            "child table \"{child}\" has different definition for check \
                             constraint \"{}\"",
                            k.name
                        ),
                    ))
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// ALTER TABLE … INHERIT: the table's columns hold each of the parent's, of its type, and its
    /// CHECKs each of the parent's, as 18.6's MergeAttributesIntoExisting asks.
    fn inherited(&mut self, child: &str, parent: &str) -> Result<Vec<String>> {
        if self.hierarchy.partitioned(parent).is_some() {
            return Err(Error::coded(
                "42809",
                format!("cannot inherit from partitioned table \"{}\"", bare(parent)),
            ));
        }
        if self.hierarchy.bound(parent).is_some() {
            return Err(Error::coded(
                "42809",
                format!("cannot inherit from a partition"),
            ));
        }
        if self.hierarchy.partitioned(child).is_some() || self.hierarchy.bound(child).is_some() {
            let what = match self.hierarchy.partitioned(child) {
                Some(_) => "cannot change inheritance of partitioned table",
                None => "cannot change inheritance of a partition",
            };
            return Err(Error::coded("42809", what));
        }
        if child == parent || self.inherits_from(parent, child) {
            return Err(Error::coded(
                "42P07",
                format!(
                    "circular inheritance not allowed\nDETAIL:  \"{}\" is already a child of \"{}\".",
                    bare(parent),
                    bare(child)
                ),
            ));
        }
        if self.hierarchy.parents(child).any(|i| i.parent == parent) {
            return Err(Error::coded(
                "42P07",
                format!("relation \"{}\" would be inherited from more than once", bare(parent)),
            ));
        }
        self.transition_refused(child, false)?;
        let (p, t) = (self.table(parent).unwrap().clone(), self.table(child).unwrap().clone());
        self.columns_held(&p, &t)?;
        let seqno = self.hierarchy.parents(child).count() as i32 + 1;
        self.hierarchy.inherits.push(Inherit {
            child: child.to_string(),
            parent: parent.to_string(),
            seqno,
            bound: None,
        });
        if self.hierarchy.local(child).is_none() {
            self.hierarchy.local.push(Local {
                table: child.to_string(),
                columns: t.columns.iter().filter(|c| !c.is_keyed()).map(|c| c.name.clone()).collect(),
                constraints: t
                    .checks
                    .iter()
                    .map(|k| k.name.clone())
                    .chain(
                        t.columns
                            .iter()
                            .enumerate()
                            .filter(|(_, c)| c.not_null && !c.is_keyed())
                            .map(|(i, _)| t.not_null_name(i)),
                    )
                    .collect(),
            });
        }
        Ok(Vec::new())
    }

    /// ALTER TABLE … NO INHERIT: the table no longer under the parent, every column and CHECK it
    /// took from it its own, as 18.6's RemoveInheritance leaves them.
    fn disinherited(&mut self, child: &str, parent: &str) -> Result<Vec<String>> {
        if self.hierarchy.bound(child).is_some() || self.hierarchy.partitioned(parent).is_some() {
            return Err(Error::coded(
                "42809",
                "cannot change inheritance of a partition",
            ));
        }
        let Some(at) = self
            .hierarchy
            .inherits
            .iter()
            .position(|i| i.child == child && i.parent == parent)
        else {
            return Err(Error::coded(
                "42P01",
                format!(
                    "relation \"{}\" is not a parent of relation \"{}\"",
                    bare(parent),
                    bare(child)
                ),
            ));
        };
        self.hierarchy.inherits.remove(at);
        let mut n = 0;
        for i in self.hierarchy.inherits.iter_mut().filter(|i| i.child == child) {
            n += 1;
            i.seqno = n;
        }
        // What it took from the parent is its own from now on.
        let t = self.table(child).unwrap().clone();
        let p = self.table(parent).unwrap().clone();
        if let Some(l) = self.hierarchy.local.iter_mut().find(|l| l.table == child) {
            for c in p.columns.iter().filter(|c| t.columns.iter().any(|x| x.name == c.name)) {
                if !l.columns.contains(&c.name) {
                    l.columns.push(c.name.clone());
                }
            }
            for k in &p.checks {
                if !l.constraints.contains(&k.name) && t.checks.iter().any(|x| x.name == k.name) {
                    l.constraints.push(k.name.clone());
                }
            }
        }
        if self.hierarchy.parents(child).next().is_none() {
            self.hierarchy.local.retain(|l| l.table != child);
        }
        Ok(Vec::new())
    }

    /// Whether `table` lies under `ancestor`, at any depth.
    fn inherits_from(&self, table: &str, ancestor: &str) -> bool {
        let mut seen = vec![table.to_string()];
        let mut at = 0;
        while at < seen.len() {
            let parents: Vec<String> = self.hierarchy.parents(&seen[at]).map(|i| i.parent.clone()).collect();
            for p in parents {
                if p == ancestor {
                    return true;
                }
                if !seen.contains(&p) {
                    seen.push(p);
                }
            }
            at += 1;
        }
        false
    }
}

/// Two range bounds compared as 18.6's partition_rbound_cmp compares them: datum by datum, an
/// unbounded value past every value of its side.
fn range_cmp(d: &Draft, p: &Partitioned, a: &[Datum], b: &[Datum]) -> Result<std::cmp::Ordering> {
    use std::cmp::Ordering::*;
    for ((x, y), k) in a.iter().zip(b).zip(&p.keys) {
        let o = match (x, y) {
            (Datum::MinValue, Datum::MinValue) | (Datum::MaxValue, Datum::MaxValue) => return Ok(Equal),
            (Datum::MinValue, _) | (_, Datum::MaxValue) => return Ok(Less),
            (Datum::MaxValue, _) | (_, Datum::MinValue) => return Ok(Greater),
            (Datum::Value(x), Datum::Value(y)) => d.key_cmp(k, x, y)?,
        };
        if o != Equal {
            return Ok(o);
        }
    }
    Ok(Equal)
}
