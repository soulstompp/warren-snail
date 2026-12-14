//! CREATE OPERATOR and DROP OPERATOR, read as 18.6's DefineOperator and OperatorCreate read them: an
//! operator over a function the snail calls, kept as pg_operator holds it.

use super::*;
use crate::catalog::{Linked, Operator};

/// A CREATE OPERATOR as written.
#[derive(Clone, Debug)]
pub(crate) struct OperatorRead {
    name: String,
    /// Each attribute of its definition: its name, and its value's tokens where it has one.
    attributes: Vec<(String, Option<Vec<Token>>)>,
}

/// An operator named with its arguments, as DROP OPERATOR and COMMENT ON OPERATOR name it: its
/// symbol, its left argument's type (none for NONE) and its right's.
pub(crate) type OperatorNamed = (String, Option<DataType>, DataType);

/// An operator's arguments' types, its left none for a prefix operator, and the domain each is
/// declared of, qualified.
type Operands = (Option<ColumnType>, ColumnType, [Option<String>; 2]);

/// The characters an operator's symbol is written in.
fn symbol_char(c: char) -> bool {
    "+-*/<>=~!@#%^&|`?".contains(c)
}

/// A name of an operator: its schema's parts, if any, then its symbol, the tokens up to the
/// parenthesis that follows; a syntax error at that parenthesis where the symbol is no operator's.
pub(super) fn operator_name(c: &mut Cursor) -> Result<String> {
    let mut parts = Vec::new();
    while let (Some(Token::Word(_)), Some(Token::Period)) = (c.peek(), c.t.get(c.i + 1)) {
        parts.push(c.ident()?);
        c.i += 1;
    }
    let mut symbol = String::new();
    while let Some(t) = c.peek() {
        if *t == Token::LParen {
            break;
        }
        symbol.push_str(&t.to_string());
        c.i += 1;
    }
    if symbol.is_empty() || !symbol.chars().all(symbol_char) {
        return Err(syntax_at(c));
    }
    // PostgreSQL's lexer reads `=>` as a token of its own, never an operator.
    if symbol == "=>" {
        return Err(Error::coded("42601", "syntax error at or near \"=>\""));
    }
    parts.push(symbol);
    Ok(parts.join("."))
}

/// A syntax error at the token the cursor stands on.
fn syntax_at(c: &Cursor) -> Error {
    match c.peek() {
        Some(t) => Error::coded("42601", format!("syntax error at or near \"{t}\"")),
        None => Error::coded("42601", "syntax error at end of input"),
    }
}

/// CREATE OPERATOR name ( attribute [= value] [, …] ).
pub(super) fn create_operator(c: &mut Cursor) -> Result<Form> {
    let name = operator_name(c)?;
    let definition = c.group()?;
    if let Some(t) = c.peek() {
        return Err(Error::coded("42601", format!("syntax error at or near \"{t}\"")));
    }
    let mut d = Cursor { t: definition, i: 0 };
    let mut attributes = Vec::new();
    while !d.done() {
        let item = d.item();
        let mut p = Cursor { t: item, i: 0 };
        let key = p.ident()?;
        let value = match p.token(Token::Eq) {
            true => Some(p.t[p.i..].to_vec()),
            false => None,
        };
        if value.is_none() && !p.done() {
            return Err(syntax_at(&p));
        }
        attributes.push((key, value));
    }
    Ok(Form::CreateOperator(OperatorRead { name, attributes }))
}

/// An operator's name with its arguments, `name ( {type | NONE} , type )`.
pub(super) fn operator_with_args(c: &mut Cursor) -> Result<OperatorNamed> {
    let name = operator_name(c)?;
    let inner = c.group()?;
    let mut a = Cursor { t: inner, i: 0 };
    let left = a.item();
    let right = a.item();
    if right.is_empty() {
        return Err(Error::coded("42601", "missing argument\nHINT:  Use NONE to denote the missing argument of a unary operator."));
    }
    if !a.done() {
        return Err(Error::coded("42601", "syntax error at or near \",\""));
    }
    let left = match left.as_slice() {
        [t] if Cursor::word_is(Some(t), "NONE") => None,
        _ => Some(Cursor::data_type_item(&left)?),
    };
    Ok((name, left, Cursor::data_type_item(&right)?))
}

/// DROP OPERATOR [IF EXISTS] name ( {type | NONE} , type ) [, …] [CASCADE | RESTRICT].
pub(super) fn drop_operators(c: &mut Cursor) -> Result<Form> {
    let if_exists = c.kws(&["IF", "EXISTS"]);
    let (items, cascade) = dropped_list(c)?;
    let mut names = Vec::new();
    for item in items {
        let mut f = Cursor { t: item, i: 0 };
        names.push(operator_with_args(&mut f)?);
        if f.peek().is_some() {
            return Err(syntax_at(&f));
        }
    }
    Ok(Form::DropOperators {
        names,
        if_exists,
        cascade,
    })
}

/// The symbol of an operator's name, without its schema.
fn symbol(name: &str) -> &str {
    crate::path::parts(name).1
}

impl Draft {
    /// An operator's arguments' types as DROP or COMMENT names them, held.
    fn operator_types(&self, (name, left, right): &OperatorNamed) -> Result<Operands> {
        let what = format!("OPERATOR {name}");
        let held = |dt: &DataType| self.held(dt, &what);
        let left = left.as_ref().map(held).transpose()?;
        let right = held(right)?;
        let domains = [left.as_ref().and_then(|l| l.1.as_deref().map(crate::oids::full)), right.1.as_deref().map(crate::oids::full)];
        Ok((left.map(|l| l.0), right.0, domains))
    }

    /// The place of the file's operator of that name and those types: its name as written, with
    /// no schema the first along the search path that holds one.
    fn operator_at(&self, name: &str, (left, right, domains): &Operands) -> Option<usize> {
        let at = |key: &str| {
            self.operators.iter().position(|o| {
                o.name == key && o.left == *left && o.right == *right && o.domains == *domains
            })
        };
        match name.contains('.') {
            true => at(&crate::oids::full(name)),
            false => crate::path::searched(|_| true)
                .iter()
                .filter(|s| *s != "pg_catalog")
                .find_map(|s| at(&format!("{s}.{name}"))),
        }
    }

    /// The words 18.6 refuses an operator in where none of the name and types is found.
    fn operator_missing(name: &str, left: Option<ColumnType>, right: ColumnType) -> Error {
        let shown = |t: ColumnType| crate::regs::type_shown(t);
        let words = match left {
            Some(l) => format!("{} {name} {}", shown(l), shown(right)),
            None => format!("{name} {}", shown(right)),
        };
        Error::coded("42883", format!("operator does not exist: {words}"))
    }

    /// The OID of the operator COMMENT ON OPERATOR names.
    pub(super) fn commented_operator(&self, named: &OperatorNamed) -> Result<u32> {
        let operands = self.operator_types(named)?;
        let at = self
            .operator_at(&named.0, &operands)
            .ok_or_else(|| Self::operator_missing(&named.0, operands.0, operands.1))?;
        let o = &self.operators[at];
        Ok(self.oids.of(&crate::oids::Object::Operator(o.name.clone(), o.args_key())).unwrap_or(0))
    }

    /// DROP OPERATOR: each operator named, through the dependencies as DROP takes them.
    pub(super) fn operators_dropped(
        &mut self,
        names: &[OperatorNamed],
        if_exists: bool,
        cascade: bool,
    ) -> Result<Vec<String>> {
        use crate::deparse::depend::{Addr, OPERATOR};
        let mut notices = Vec::new();
        let mut addrs = Vec::new();
        for named in names {
            let operands = self.operator_types(named)?;
            let (left, right) = (operands.0, operands.1);
            match self.operator_at(&named.0, &operands) {
                Some(at) => {
                    let o = &self.operators[at];
                    let oid = self.oids.of(&crate::oids::Object::Operator(o.name.clone(), o.args_key()));
                    addrs.push(Addr::of(OPERATOR, oid.unwrap_or(0)));
                }
                None if if_exists => notices.push(format!("operator {} does not exist, skipping", named.0)),
                None => return Err(Self::operator_missing(&named.0, left, right)),
            }
        }
        if addrs.is_empty() {
            return Ok(notices);
        }
        self.dropping(&addrs, cascade, notices)
    }

    /// The operator a COMMUTATOR or a NEGATOR names, of the types given, as 18.6's
    /// get_other_operator finds it: one that stands, found along the search path where the name
    /// has no schema, over the domains given as over the types; the operator being made itself; or
    /// else a shell to make, in the schema named or the one the search path makes objects in.
    /// Refused by name where the name finds one of pg_catalog's.
    fn other_operator(
        &self,
        made: &Operator,
        tokens: &[Token],
        left: Option<ColumnType>,
        right: ColumnType,
        domains: &[Option<String>; 2],
        link: &str,
    ) -> Result<Other> {
        let mut c = Cursor { t: tokens.to_vec(), i: 0 };
        let written = match c.kw("OPERATOR") {
            true => {
                let mut inner = Cursor { t: c.group()?, i: 0 };
                operator_name(&mut inner)?
            }
            false => {
                c.t.push(Token::LParen);
                operator_name(&mut c)?
            }
        };
        let (schema, symbol) = match written.rsplit_once('.') {
            Some((s, o)) => (Some(s.to_string()), o.to_string()),
            None => (None, written.clone()),
        };
        // pg_catalog's operator of the name and types, by its OID.
        let built_in = || {
            let shown = |t: Option<ColumnType>| t.map_or("NONE".to_string(), |t| t.pg_name());
            crate::regs::reg_parse(
                crate::regs::RegKind::Operator,
                &format!("pg_catalog.{symbol}({},{})", shown(left), shown(Some(right))),
                self.release,
            )
            .ok()
        };
        let found = |s: &str| {
            let key = format!("{s}.{symbol}");
            self.operators.iter().position(|o| {
                o.name == key && o.left == left && o.right == right && o.domains == *domains
            })
        };
        let schemas = match &schema {
            Some(s) => vec![s.clone()],
            None => crate::path::searched(|s| self.schema_stands(s)),
        };
        for s in &schemas {
            if s == "pg_catalog" {
                let Some(oid) = built_in().filter(|_| *domains == [None, None]) else {
                    continue;
                };
                // OperatorUpd refuses a link to one already linked to a third, as every one of
                // pg_catalog's that has the link is; one without it it would write into
                // pg_catalog, which a snail's file does not hold.
                let rows = crate::pgcatalog::built_in("pg_operator", self.release);
                let field = |oid: u32, k: &str| {
                    rows.iter()
                        .find(|r| r.get("oid").cloned().flatten().as_deref() == Some(&oid.to_string()[..]))
                        .and_then(|r| r.get(k).cloned().flatten())
                };
                let column = if link == "commutator" { "oprcom" } else { "oprnegate" };
                let third = field(oid, column)
                    .and_then(|t| t.parse::<u32>().ok())
                    .filter(|t| *t != 0)
                    .and_then(|t| field(t, "oprname"));
                return Err(match third {
                    Some(third) => Error::coded(
                        "42P13",
                        format!("{link} operator {symbol} is already the {link} of operator {third}"),
                    ),
                    None => Error::new(format!(
                        "CREATE OPERATOR {}: its {link} is pg_catalog's operator {symbol}, whose \
                         link would be written into pg_catalog",
                        made.name
                    )),
                });
            }
            if let Some(at) = found(s) {
                let o = &self.operators[at];
                return Ok(Other::Found((o.name.clone(), o.args_key())));
            }
        }
        let schema = match schema {
            Some(s) => s,
            None => crate::path::creation(&format!("OPERATOR {symbol}"), |s| self.schema_stands(s))
                .map_err(|_| {
                    Error::new(format!(
                        "CREATE OPERATOR {}: its {link} {symbol} names no operator that stands, \
                         and the search path names no schema of the file's to make its shell in",
                        made.name
                    ))
                })?,
        };
        let name = format!("{schema}.{symbol}");
        if name == made.name && left == made.left && right == made.right && *domains == made.domains {
            return Ok(Other::Itself);
        }
        Ok(Other::Shell(name))
    }

    /// CREATE OPERATOR, taken or refused as 18.6's DefineOperator and OperatorCreate take it, in
    /// their order.
    pub(super) fn operator_made(&mut self, r: OperatorRead) -> Result<Vec<String>> {
        let mut notices = Vec::new();
        let (mut left, mut right, mut function) = (None, None, None);
        let (mut commutator, mut negator, mut restrict, mut join) = (None, None, None, None);
        let (mut merges, mut hashes) = (false, false);
        let value = |key: &str, v: &Option<Vec<Token>>| -> Result<Vec<Token>> {
            v.clone().ok_or_else(|| Error::coded("42601", format!("{key} requires a parameter")))
        };
        let words = |key: &str, v: &Option<Vec<Token>>| -> Result<String> {
            let tokens = value(key, v)?;
            let mut c = Cursor { t: tokens, i: 0 };
            let s = match c.peek() {
                Some(Token::SingleQuotedString(_)) => c.string()?,
                _ => c.name()?,
            };
            match c.done() {
                true => Ok(s),
                false => Err(syntax_at(&c)),
            }
        };
        let truth = |key: &str, v: &Option<Vec<Token>>| -> Result<bool> {
            match v {
                None => Ok(true),
                Some(_) => match words(key, v)?.to_lowercase().as_str() {
                    "true" | "on" | "1" => Ok(true),
                    "false" | "off" | "0" => Ok(false),
                    _ => Err(Error::coded("42601", format!("{key} requires a Boolean value"))),
                },
            }
        };
        for (key, v) in &r.attributes {
            match key.as_str() {
                "leftarg" => left = Some(Cursor::data_type_item(&value(key, v)?)?),
                "rightarg" => right = Some(Cursor::data_type_item(&value(key, v)?)?),
                "function" | "procedure" => function = Some(words(key, v)?),
                "commutator" => commutator = Some(value(key, v)?),
                "negator" => negator = Some(value(key, v)?),
                "restrict" => restrict = Some(words(key, v)?),
                "join" => join = Some(words(key, v)?),
                "hashes" => hashes = truth(key, v)?,
                "merges" => merges = truth(key, v)?,
                "sort1" | "sort2" | "ltcmp" | "gtcmp" => merges = true,
                _ => notices.push(format!("WARNING:  operator attribute \"{key}\" not recognized")),
            }
        }
        let Some(function) = function else {
            return Err(Error::coded("42P13", "operator function must be specified"));
        };
        let what = format!("CREATE OPERATOR {}", r.name);
        // Each argument's type, and the domain it is where it is one.
        let held = |s: &Self, dt: &DataType| s.held(dt, &what);
        let left = left.as_ref().map(|t| held(self, t)).transpose()?;
        let right = right.as_ref().map(|t| held(self, t)).transpose()?;
        let (left, right) = match (left, right) {
            (None, None) => {
                return Err(Error::coded("42P13", "operator argument types must be specified"))
            }
            (_, None) => {
                return Err(Error::coded(
                    "42P13",
                    "operator right argument type must be specified\nDETAIL:  Postfix operators \
                     are not supported.",
                ))
            }
            (l, Some(r)) => (l, r),
        };
        // An operator over a domain calls the function that takes the domains; with none, refused
        // as 18.6 finds none.
        let domains = [
            left.as_ref().and_then(|(_, d)| d.as_deref().map(crate::oids::full)),
            right.1.as_deref().map(crate::oids::full),
        ];
        let named: Vec<String> = left
            .iter()
            .chain([&right])
            .map(|(t, d)| d.as_ref().map_or_else(|| t.pg_name().to_string(), |d| crate::oids::full(d)))
            .collect();
        let over_domains = domains.iter().any(Option::is_some);
        let shown: Vec<String> = left
            .iter()
            .chain([&right])
            .map(|(t, d)| match d {
                Some(d) => crate::oids::held_oid(&crate::oids::Object::Type(crate::oids::full(d)))
                    .ok()
                    .flatten()
                    .map_or(d.clone(), |o| {
                        crate::regs::reg_text(crate::regs::RegKind::Type, o, self.release)
                    }),
                None => crate::regs::type_shown(*t),
            })
            .collect();
        let (left, right) = (left.map(|(t, _)| t), right.0);
        let types: Vec<ColumnType> = left.into_iter().chain([right]).collect();
        let found = match over_domains {
            true => self.domain_function(&function, &types, &named).ok_or_else(|| {
                Error::coded(
                    "42883",
                    format!("function {function}({}) does not exist", shown.join(", ")),
                )
            })?,
            false => self.aggregate_function(&format!("operator {}", r.name), &function, &types)?,
        };
        let selectivity = |name: &Option<String>, args: &str| -> Result<u32> {
            let Some(n) = name else {
                return Ok(0);
            };
            let n = n.strip_prefix("pg_catalog.").unwrap_or(n);
            crate::regs::reg_parse(
                crate::regs::RegKind::Procedure,
                &format!("pg_catalog.{n}({args})"),
                self.release,
            )
            .map_err(|_| Error::coded("42883", format!("function {n}({args}) does not exist")))
        };
        let restrict_oid = selectivity(&restrict, "internal, oid, internal, integer")?;
        let join_oid = selectivity(&join, "internal, oid, internal, smallint, internal")?;
        // A name with no schema is made where the search path makes objects.
        let name = match r.name.contains('.') {
            true => r.name.clone(),
            false => format!(
                "{}.{}",
                crate::path::creation(&what, |s| self.schema_stands(s))?,
                r.name
            ),
        };
        if !symbol(&name).chars().all(symbol_char) {
            return Err(Error::coded(
                "42602",
                format!("\"{}\" is not a valid operator name", symbol(&name)),
            ));
        }
        {
            let (s, _) = crate::path::parts(&name);
            if is_beside(s) || self.own.as_deref().is_some_and(|o| o != s) {
                return Err(Error::new(format!(
                    "{what} is refused: schema \"{s}\" is another snail's, and a snail makes its \
                     operators in its own"
                )));
            }
        }
        if left.is_none() {
            let only = |w: &str| Error::coded("42P13", format!("only binary operators can {w}"));
            if commutator.is_some() {
                return Err(only("have commutators"));
            }
            if join.is_some() {
                return Err(only("have join selectivity"));
            }
            if merges {
                return Err(only("merge join"));
            }
            if hashes {
                return Err(only("hash"));
            }
        }
        if found.returns != ColumnType::Boolean {
            let only = |w: &str| Error::coded("42P13", format!("only boolean operators can {w}"));
            if negator.is_some() {
                return Err(only("have negators"));
            }
            if restrict.is_some() {
                return Err(only("have restriction selectivity"));
            }
            if join.is_some() {
                return Err(only("have join selectivity"));
            }
            if merges {
                return Err(only("merge join"));
            }
            if hashes {
                return Err(only("hash"));
            }
        }
        // A shell of the name and types is filled in, keeping its place and its OID.
        let shell = match self.operator_at(&name, &(left, right, domains.clone())) {
            Some(at) if self.operators[at].function.is_none() => Some(at),
            Some(_) => {
                return Err(Error::coded(
                    "42723",
                    format!("operator {} already exists", symbol(&name)),
                ))
            }
            None => None,
        };
        let mut made = Operator {
            name,
            left,
            right,
            result: Some(found.returns),
            function: Some(found.function),
            commutator: None,
            negator: None,
            restrict: restrict_oid,
            join: join_oid,
            merges,
            hashes,
            domains: domains.clone(),
        };
        let key = (made.name.clone(), made.args_key());
        // The shells a link makes, each made before the operator, as OperatorShellMake makes it.
        let mut shells: Vec<Operator> = Vec::new();
        let mut shell_of = |s: &Self, name: String, l: Option<ColumnType>, r: ColumnType, d: [Option<String>; 2]| {
            let (schema, _) = crate::path::parts(&name);
            if is_beside(schema) || s.own.as_deref().is_some_and(|o| o != schema) {
                return Err(Error::new(format!(
                    "{what} is refused: its link makes a shell in schema \"{schema}\", another \
                     snail's, and a snail makes its operators in its own"
                )));
            }
            let o = Operator {
                name,
                left: l,
                right: r,
                result: None,
                function: None,
                commutator: None,
                negator: None,
                restrict: 0,
                join: 0,
                merges: false,
                hashes: false,
                domains: d,
            };
            let k = (o.name.clone(), o.args_key());
            if !shells.iter().any(|x| (x.name.clone(), x.args_key()) == k) {
                shells.push(o);
            }
            Ok(k)
        };
        if let Some(t) = &commutator {
            let (l, r) = (Some(right), left.unwrap_or(right));
            let d = [made.domains[1].clone(), made.domains[0].clone()];
            made.commutator = Some(Linked::Operator(match self.other_operator(&made, t, l, r, &d, "commutator")? {
                Other::Found(k) => k,
                Other::Itself => key.clone(),
                Other::Shell(n) => shell_of(self, n, l, r, d)?,
            }));
        }
        if let Some(t) = &negator {
            let d = made.domains.clone();
            let n = match self.other_operator(&made, t, left, right, &d, "negator")? {
                Other::Found(k) if k != key => k,
                Other::Found(_) | Other::Itself => {
                    return Err(Error::coded("42P13", "operator cannot be its own negator"))
                }
                Other::Shell(n) => shell_of(self, n, left, right, d)?,
            };
            made.negator = Some(Linked::Operator(n));
        }
        // The other side of each link names this one back, as OperatorUpd writes it; refused where
        // it names a third already.
        let at = |o: &Operator| (o.name.clone(), o.args_key());
        for o in self.operators.iter().filter(|o| at(o) != key) {
            for (link, theirs, what) in [
                (&made.commutator, &o.commutator, "commutator"),
                (&made.negator, &o.negator, "negator"),
            ] {
                let linked = link.as_ref().and_then(Linked::key) == Some(&at(o));
                // A link left on a dropped operator names it by its OID.
                let third = match theirs {
                    Some(Linked::Operator(k)) if *k != key => symbol(&k.0).to_string(),
                    Some(Linked::Dropped(oid)) => oid.to_string(),
                    _ => continue,
                };
                if linked {
                    return Err(Error::coded(
                        "42P13",
                        format!(
                            "{what} operator {} is already the {what} of operator {third}",
                            symbol(&o.name)
                        ),
                    ));
                }
            }
        }
        for o in self.operators.iter_mut().chain(shells.iter_mut()) {
            if at(o) == key {
                continue;
            }
            if made.commutator.as_ref().and_then(Linked::key) == Some(&at(o)) {
                o.commutator = Some(Linked::Operator(key.clone()));
            }
            if made.negator.as_ref().and_then(Linked::key) == Some(&at(o)) {
                o.negator = Some(Linked::Operator(key.clone()));
            }
        }
        self.operators.extend(shells);
        match shell {
            Some(at) => self.operators[at] = made,
            None => self.operators.push(made),
        }
        Ok(notices)
    }
}

/// What a COMMUTATOR or a NEGATOR names, as `other_operator` finds it.
enum Other {
    /// An operator that stands, by its key.
    Found((String, String)),
    /// The operator being made.
    Itself,
    /// None yet: a shell of this name to make.
    Shell(String),
}

/// Whether a statement's words name an operator, not an operator class or family.
pub(super) fn plain(tokens: &[Token]) -> bool {
    let c = Cursor::new(tokens);
    !Cursor::word_is(c.t.get(2), "CLASS") && !Cursor::word_is(c.t.get(2), "FAMILY")
}

/// Whether pg_catalog holds an operator of a symbol and kind (`b` or `l`) under a release.
fn built_in_symbol(symbol: &str, kind: char, release: u8) -> bool {
    crate::pgcatalog::built_in("pg_operator", release).iter().any(|r| {
        r.get("oprname").cloned().flatten().as_deref() == Some(symbol)
            && r.get("oprkind").cloned().flatten().as_deref() == Some(&kind.to_string()[..])
    })
}

/// The function a question's operator calls, where the operator is the file's: the file's
/// operators of its symbol and kind in the schema it names, or in the first schema along the
/// search path that holds one; none where it names pg_catalog's, or where the file holds none of
/// it. Refused by name where pg_catalog holds one of the symbol too and the question names no
/// schema, or where those found call functions of different names.
fn operator_called(
    catalog: &crate::catalog::Catalog,
    schema: Option<&str>,
    symbol: &str,
    prefix: bool,
) -> Result<Option<String>> {
    let kind = if prefix { 'l' } else { 'b' };
    let of = |s: &str| -> Vec<&Operator> {
        catalog
            .operators
            .iter()
            .filter(|o| o.left.is_none() == prefix && o.name == format!("{s}.{symbol}"))
            .collect()
    };
    let found = match schema {
        Some("pg_catalog") => return Ok(None),
        Some(s) => of(s),
        None => {
            let path = crate::path::searched(|_| true);
            let Some(s) = path.iter().take_while(|s| *s != "pg_catalog").find(|s| !of(s).is_empty()).or_else(|| {
                path.iter().skip_while(|s| *s != "pg_catalog").find(|s| !of(s).is_empty())
            }) else {
                return Ok(None);
            };
            if built_in_symbol(symbol, kind, catalog.release) {
                return Err(Error::new(format!(
                    "operator {symbol} is pg_catalog's and the file's {}: a question naming it \
                     without its schema is not read yet; write OPERATOR({s}.{symbol})",
                    match prefix {
                        true => "prefix operator",
                        false => "operator",
                    }
                )));
            }
            of(s)
        }
    };
    let called: Vec<Option<&str>> = found
        .iter()
        .map(|o| o.function.as_ref().map(|f| f.0.as_str()))
        .collect();
    match called.first() {
        None => Ok(None),
        Some(Some(first)) if called.iter().all(|f| *f == Some(*first)) => Ok(Some(first.to_string())),
        Some(_) => Err(Error::new(format!(
            "operator {symbol} has forms of the file's calling functions of different names, or \
             a shell: a question whose operands' types are not read first is not read"
        ))),
    }
}

/// A call of a function by its qualified name, over the arguments given.
fn call_of(function: &str, args: Vec<sqlparser::ast::Expr>) -> sqlparser::ast::Expr {
    use sqlparser::ast::{
        Expr, Function, FunctionArg, FunctionArgExpr, FunctionArgumentList, FunctionArguments, Ident,
        ObjectName,
    };
    let (schema, own) = crate::path::parts(function);
    Expr::Function(Function {
        name: ObjectName::from(vec![Ident::with_quote('"', schema), Ident::with_quote('"', own)]),
        uses_odbc_syntax: false,
        parameters: FunctionArguments::None,
        args: FunctionArguments::List(FunctionArgumentList {
            duplicate_treatment: None,
            args: args
                .into_iter()
                .map(|a| FunctionArg::Unnamed(FunctionArgExpr::Expr(a)))
                .collect(),
            clauses: Vec::new(),
        }),
        filter: None,
        null_treatment: None,
        over: None,
        within_group: Vec::new(),
    })
}

/// The schema and symbol an expression's operator is written with, and whether it is a prefix
/// operator; none where it is no operator a file's could be.
fn written_operator(e: &sqlparser::ast::Expr) -> Option<(Option<String>, String, bool)> {
    use sqlparser::ast::{BinaryOperator, Expr};
    match e {
        Expr::BinaryOp { op, .. } => match op {
            BinaryOperator::Custom(s) => Some((None, s.clone(), false)),
            BinaryOperator::PGCustomBinaryOperator(p) => match p.as_slice() {
                [s] => Some((None, s.clone(), false)),
                [schema, s] => Some((Some(schema.clone()), s.clone(), false)),
                _ => None,
            },
            BinaryOperator::And | BinaryOperator::Or | BinaryOperator::Xor => None,
            other => Some((None, other.to_string(), false)),
        },
        Expr::UnaryOp { op, .. } => match op {
            sqlparser::ast::UnaryOperator::Not => None,
            other => Some((None, other.to_string(), true)),
        },
        Expr::Prefixed { prefix, .. } if prefix.value.chars().all(symbol_char) => {
            Some((None, prefix.value.clone(), true))
        }
        Expr::Prefixed { prefix, .. } => {
            let (schema, symbol) = qualified(&prefix.value)?;
            Some((Some(schema.to_string()), symbol.to_string(), true))
        }
        _ => None,
    }
}

/// What a statement's analysis read of its operators: each by the address of the expression it
/// stands in (`deparse::analyze::operators_kept`), and the function each of the file's operators
/// calls, by the operator's OID, with the domains its arguments are declared of.
#[derive(Default)]
struct Analysed {
    kept: std::collections::HashMap<usize, crate::deparse::analyze::OperatorRead>,
    functions: std::collections::HashMap<u32, Called>,
}

/// The function an operator calls, and the domain each of its arguments is declared of.
type Called = (String, [Option<String>; 2]);

impl Analysed {
    /// The operators each statement's analysis chose by its operands' types, as 18.6's parse
    /// analysis chooses them, over the file's operators and pg_catalog's.
    fn of(catalog: &crate::catalog::Catalog, statements: &[sqlparser::ast::Statement]) -> Analysed {
        let _named = crate::oids::named(catalog.oids.clone());
        let cat = crate::deparse::cat::Cat::of(catalog);
        let mut kept = std::collections::HashMap::new();
        for s in statements {
            let (_, read) = crate::deparse::analyze::operators_kept(|| {
                crate::deparse::query::statement(&cat, s)
            });
            kept.extend(read);
        }
        let functions = catalog
            .operators
            .iter()
            .filter_map(|o| {
                let f = o.function.as_ref()?;
                let oid = catalog
                    .oids
                    .of(&crate::oids::Object::Operator(o.name.clone(), o.args_key()))?;
                Some((oid, (f.0.clone(), o.domains.clone())))
            })
            .collect();
        Analysed { kept, functions }
    }
}

/// The function an expression's operator calls where it is the file's operator: the one its
/// operands' types chose where the analysis read it, or refused as it was refused there.
fn called_by(
    catalog: &crate::catalog::Catalog,
    analysed: &Analysed,
    e: &sqlparser::ast::Expr,
) -> Result<Option<Called>> {
    let Some((schema, symbol, prefix)) = written_operator(e) else {
        return Ok(None);
    };
    let held = catalog
        .operators
        .iter()
        .any(|o| o.left.is_none() == prefix && crate::path::parts(&o.name).1 == symbol);
    if !held {
        return Ok(None);
    }
    match analysed.kept.get(&(e as *const sqlparser::ast::Expr as usize)) {
        Some(Ok(oid)) => return Ok(analysed.functions.get(oid).cloned()),
        Some(Err(err)) => return Err(err.clone()),
        None => {}
    }
    let called = operator_called(catalog, schema.as_deref(), &symbol, prefix)?;
    let kind = if prefix { 'l' } else { 'b' };
    if called.is_some() || built_in_symbol(&symbol, kind, catalog.release) {
        return Ok(called.map(|f| (f, [None, None])));
    }
    let typed = |x: &sqlparser::ast::Expr| literal_type(x).map(str::to_string);
    let named = match schema {
        Some(s) => format!("{s}.{symbol}"),
        None => symbol.clone(),
    };
    let words = match e {
        sqlparser::ast::Expr::BinaryOp { left, right, .. } => typed(left)
            .zip(typed(right))
            .map(|(l, r)| format!("{l} {named} {r}{}", crate::error::NO_OPERATOR)),
        sqlparser::ast::Expr::Prefixed { value, .. } => {
            typed(value).map(|r| format!("{named} {r}{}", crate::error::NO_PREFIX_OPERATOR))
        }
        _ => None,
    };
    match words {
        Some(w) => Err(Error::coded("42883", format!("operator does not exist: {w}"))),
        None => Ok(None),
    }
}

/// The type 18.6 gives a literal operand, where it is one.
fn literal_type(e: &sqlparser::ast::Expr) -> Option<&'static str> {
    use sqlparser::ast::{Expr, Value};
    match e {
        Expr::Value(v) => match &v.value {
            Value::Number(n, _) if n.parse::<i32>().is_ok() => Some("integer"),
            Value::Number(n, _) if n.parse::<i64>().is_ok() => Some("bigint"),
            Value::Number(..) => Some("numeric"),
            Value::SingleQuotedString(_) | Value::Null => Some("unknown"),
            Value::Boolean(_) => Some("boolean"),
            _ => None,
        },
        _ => None,
    }
}

/// A statement written with each operator of the file's it names as a call of its function, as
/// 18.6 runs an operator; each item of a select list that is one keeping the name `?column?`. None
/// where it names none.
pub(crate) fn called(catalog: &crate::catalog::Catalog, sql: &str) -> Result<Option<String>> {
    use sqlparser::ast::{Expr, Ident, SelectItem, SetExpr, VisitMut, VisitorMut};
    use std::ops::ControlFlow;
    if catalog.operators.is_empty() {
        return Ok(None);
    }
    struct Calling<'a> {
        catalog: &'a crate::catalog::Catalog,
        analysed: Analysed,
        changed: bool,
        refused: Option<Error>,
        /// For each query being visited, the items of its select list that are an operator of the
        /// file's, named `?column?` once their expressions are visited.
        named: Vec<Vec<usize>>,
    }
    impl VisitorMut for Calling<'_> {
        type Break = ();
        fn pre_visit_query(&mut self, q: &mut sqlparser::ast::Query) -> ControlFlow<()> {
            let mut named = Vec::new();
            if let SetExpr::Select(s) = q.body.as_ref() {
                for (at, item) in s.projection.iter().enumerate() {
                    if let SelectItem::UnnamedExpr(e) = item {
                        match called_by(self.catalog, &self.analysed, e) {
                            Ok(Some(_)) => named.push(at),
                            Ok(None) => {}
                            Err(err) => {
                                self.refused = Some(err);
                                return ControlFlow::Break(());
                            }
                        }
                    }
                }
            }
            self.named.push(named);
            ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, q: &mut sqlparser::ast::Query) -> ControlFlow<()> {
            let named = self.named.pop().unwrap_or_default();
            if let SetExpr::Select(s) = q.body.as_mut() {
                for at in named {
                    let item = &mut s.projection[at];
                    let placeholder = SelectItem::Wildcard(Default::default());
                    if let SelectItem::UnnamedExpr(expr) = std::mem::replace(item, placeholder) {
                        *item = SelectItem::ExprWithAlias {
                            expr,
                            alias: Ident::with_quote('"', "?column?"),
                        };
                    }
                }
            }
            ControlFlow::Continue(())
        }
        fn post_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
            let (function, domains) = match called_by(self.catalog, &self.analysed, e) {
                Ok(Some(f)) => f,
                Ok(None) => return ControlFlow::Continue(()),
                Err(err) => {
                    self.refused = Some(err);
                    return ControlFlow::Break(());
                }
            };
            let args = match std::mem::replace(e, Expr::value(sqlparser::ast::Value::Null)) {
                Expr::BinaryOp { left, right, .. } => vec![*left, *right],
                Expr::UnaryOp { expr, .. } => vec![*expr],
                Expr::Prefixed { value, .. } => vec![*value],
                _ => unreachable!(),
            };
            // An argument declared of a domain is taken as the domain, as the operator's call
            // coerces it.
            let declared = &domains[2 - args.len()..];
            let args = args
                .into_iter()
                .zip(declared)
                .map(|(a, d)| match d {
                    Some(d) => Expr::Cast {
                        kind: sqlparser::ast::CastKind::DoubleColon,
                        expr: Box::new(Expr::Nested(Box::new(a))),
                        data_type: sqlparser::ast::DataType::Custom(
                            sqlparser::ast::ObjectName::from(
                                d.split('.').map(|p| Ident::with_quote('"', p)).collect::<Vec<_>>(),
                            ),
                            Vec::new(),
                        ),
                        format: None,
                    },
                    None => a,
                })
                .collect();
            *e = call_of(&function, args);
            self.changed = true;
            ControlFlow::Continue(())
        }
    }
    // A statement sqlparser does not read is the declarations', which call no operator.
    let Ok(mut statements) = crate::read::image::parse_sql(sql) else {
        return Ok(None);
    };
    let mut calling = Calling {
        catalog,
        analysed: Analysed::of(catalog, &statements),
        changed: false,
        refused: None,
        named: Vec::new(),
    };
    for s in &mut statements {
        // A view keeps its operators as written, pinned to their schemas as it is made, and is
        // read through here when a question reads it.
        if matches!(s, sqlparser::ast::Statement::CreateView(v) if !v.materialized) {
            continue;
        }
        let _ = s.visit(&mut calling);
    }
    if let Some(e) = calling.refused {
        return Err(e);
    }
    Ok(calling.changed.then(|| {
        statements.iter().map(|s| s.to_string()).collect::<Vec<_>>().join("; ")
    }))
}

/// A view's question with each operator of a symbol the file holds written by the schema of the
/// operator its operands' types choose now, `OPERATOR(s.###)`, as 18.6 fixes a view's operators as
/// it is made. One the analysis does not read is left as written.
pub(crate) fn pinned(catalog: &crate::catalog::Catalog, q: &mut sqlparser::ast::Query) {
    use sqlparser::ast::{BinaryOperator, Expr, Ident, Value, VisitMut, VisitorMut};
    use std::ops::ControlFlow;
    let _named = crate::oids::named(catalog.oids.clone());
    let cat = crate::deparse::cat::Cat::of(catalog);
    let (_, kept) = crate::deparse::analyze::operators_kept(|| {
        crate::deparse::query::analyze(&cat, q, None, true)
    });
    struct Pinning<'a> {
        catalog: &'a crate::catalog::Catalog,
        cat: &'a crate::deparse::cat::Cat<'a>,
        kept: std::collections::HashMap<usize, crate::deparse::analyze::OperatorRead>,
    }
    impl VisitorMut for Pinning<'_> {
        type Break = ();
        fn post_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<()> {
            let Some(Ok(oid)) = self.kept.get(&(e as *const Expr as usize)) else {
                return ControlFlow::Continue(());
            };
            let Some(o) = self.cat.oper(*oid) else {
                return ControlFlow::Continue(());
            };
            let prefix = o.kind == 'l';
            let held = self
                .catalog
                .operators
                .iter()
                .any(|x| x.left.is_none() == prefix && crate::path::parts(&x.name).1 == o.name);
            if !held {
                return ControlFlow::Continue(());
            }
            let schema = self.cat.namespace(o.namespace);
            match e {
                Expr::BinaryOp { op, .. } => {
                    *op = BinaryOperator::PGCustomBinaryOperator(vec![schema, o.name.clone()]);
                }
                Expr::Prefixed { prefix, .. } => {
                    *prefix = Ident::new(format!("OPERATOR({schema}.{})", o.name));
                }
                Expr::UnaryOp { .. } => {
                    let Expr::UnaryOp { expr, .. } = std::mem::replace(e, Expr::value(Value::Null)) else {
                        unreachable!()
                    };
                    *e = Expr::Prefixed {
                        prefix: Ident::new(format!("OPERATOR({schema}.{})", o.name)),
                        value: expr,
                    };
                }
                _ => {}
            }
            ControlFlow::Continue(())
        }
    }
    let _ = q.visit(&mut Pinning {
        catalog,
        cat: &cat,
        kept,
    });
}

/// The schema and symbol of a prefix operator the dialect read as `OPERATOR(s.%%)`.
pub(crate) fn qualified(prefix: &str) -> Option<(&str, &str)> {
    let inner = prefix.strip_prefix("OPERATOR(")?.strip_suffix(')')?;
    let (schema, symbol) = inner.rsplit_once('.')?;
    symbol.chars().all(symbol_char).then_some((schema, symbol))
}
