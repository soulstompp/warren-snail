//! CREATE AGGREGATE and DROP AGGREGATE, read as 18.6's DefineAggregate and AggregateCreate read
//! them: an ordinary aggregate over functions the snail calls, its transition, final and combine
//! functions, kept as pg_proc and pg_aggregate hold it.

use super::*;
use crate::catalog::{Aggregate, AggregateFunction};

/// A CREATE AGGREGATE as written.
#[derive(Clone, Debug)]
pub(crate) struct AggregateRead {
    name: String,
    or_replace: bool,
    /// Its arguments' types in the new form, none for `*`; none at all in the old form, where
    /// BASETYPE names them.
    args: Option<Vec<DataType>>,
    /// Each attribute of its definition: its name, and its value's tokens where it has one.
    attributes: Vec<(String, Option<Vec<Token>>)>,
}

/// CREATE [OR REPLACE] AGGREGATE name ( [argument [, …]] | * ) ( attribute [= value] [, …] ), or
/// the old form, CREATE AGGREGATE name ( attribute [= value] [, …] ).
pub(super) fn create_aggregate(c: &mut Cursor, or_replace: bool) -> Result<Form> {
    let name = c.name()?;
    let first = c.group()?;
    let (args, definition) = match c.peek() == Some(&Token::LParen) {
        true => (Some(first), c.group()?),
        false => (None, first),
    };
    if let Some(t) = c.peek() {
        return Err(Error::coded("42601", format!("syntax error at or near \"{t}\"")));
    }
    let args = match args {
        None => None,
        Some(a) if matches!(a.as_slice(), [Token::Mul]) => Some(Vec::new()),
        Some(a) => {
            let ordered = a.iter().enumerate().any(|(i, t)| {
                Cursor::word_is(Some(t), "ORDER") && Cursor::word_is(a.get(i + 1), "BY")
            });
            if ordered {
                return Err(Error::new(format!(
                    "CREATE AGGREGATE {name}: an ordered-set aggregate (ORDER BY among its \
                     arguments) is not read yet"
                )));
            }
            Some(super::function_arguments(&a)?.0)
        }
    };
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
    Ok(Form::CreateAggregate(AggregateRead {
        name,
        or_replace,
        args,
        attributes,
    }))
}

/// A syntax error at the token the cursor stands on.
fn syntax_at(c: &Cursor) -> Error {
    match c.peek() {
        Some(t) => Error::coded("42601", format!("syntax error at or near \"{t}\"")),
        None => Error::coded("42601", "syntax error at end of input"),
    }
}

/// DROP AGGREGATE [IF EXISTS] name ( argument [, …] | * ) [, …] [CASCADE | RESTRICT]: each named
/// with its arguments, as 18.6's grammar takes it.
pub(super) fn drop_aggregates(c: &mut Cursor) -> Result<Form> {
    let if_exists = c.kws(&["IF", "EXISTS"]);
    let (items, cascade) = dropped_list(c)?;
    let mut names = Vec::new();
    for item in items {
        let mut f = Cursor { t: item, i: 0 };
        let name = f.name()?;
        if f.peek() != Some(&Token::LParen) {
            return Err(syntax_at(&f));
        }
        let inner = f.group()?;
        let args = match inner.as_slice() {
            [Token::Mul] => Vec::new(),
            _ => super::function_arguments(&inner)?.0,
        };
        if f.peek().is_some() {
            return Err(syntax_at(&f));
        }
        names.push(FunctionNamed {
            name,
            args: Some(args),
            every: None,
        });
    }
    Ok(Form::DropFunctions {
        what: "AGGREGATE",
        names,
        if_exists,
        cascade,
    })
}

/// A function 18.6's lookup_agg_function finds, with what its pg_proc row says of it.
pub(super) struct Found {
    pub(super) function: AggregateFunction,
    pub(super) returns: ColumnType,
    strict: bool,
}

impl Draft {
    /// CREATE AGGREGATE, taken or refused as 18.6's DefineAggregate and AggregateCreate take it, in
    /// their order.
    pub(super) fn aggregate_made(&mut self, a: AggregateRead) -> Result<Vec<String>> {
        let mut notices = Vec::new();
        let (mut transfn, mut finalfn, mut combinefn) = (None, None, None);
        let (mut stype, mut basetype, mut initcond, mut parallel) = (None, None, None, None);
        let mut sspace = 0;
        let mut modify = 'r';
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
        let type_of = |key: &str, v: &Option<Vec<Token>>| -> Result<DataType> {
            Cursor::data_type_item(&value(key, v)?)
        };
        for (key, v) in &a.attributes {
            match key.as_str() {
                "sfunc" | "sfunc1" => transfn = Some(words(key, v)?),
                "finalfunc" => finalfn = Some(words(key, v)?),
                "combinefunc" => combinefn = Some(words(key, v)?),
                "stype" | "stype1" => stype = Some(type_of(key, v)?),
                "basetype" => basetype = Some(type_of(key, v)?),
                "initcond" | "initcond1" => {
                    let tokens = value(key, v)?;
                    initcond = Some(match tokens.as_slice() {
                        [Token::SingleQuotedString(s)] => s.clone(),
                        _ => text(&tokens),
                    });
                }
                "parallel" => parallel = Some(words(key, v)?.to_lowercase()),
                "sspace" => {
                    let mut c = Cursor { t: value(key, v)?, i: 0 };
                    sspace = c.integer()?;
                }
                "finalfunc_modify" => {
                    modify = match words(key, v)?.to_lowercase().as_str() {
                        "read_only" => 'r',
                        "shareable" => 's',
                        "read_write" => 'w',
                        _ => {
                            return Err(Error::coded(
                                "22023",
                                "parameter \"finalfunc_modify\" must be READ_ONLY, SHAREABLE, or \
                                 READ_WRITE",
                            ))
                        }
                    }
                }
                "hypothetical" => {
                    return Err(Error::coded(
                        "42P13",
                        "only ordered-set aggregates can be hypothetical",
                    ))
                }
                "serialfunc" | "deserialfunc" | "msfunc" | "minvfunc" | "mfinalfunc"
                | "finalfunc_extra" | "mfinalfunc_extra" | "mfinalfunc_modify" | "sortop"
                | "mstype" | "msspace" | "minitcond" => {
                    return Err(Error::new(format!(
                        "CREATE AGGREGATE {}: {} is not read yet",
                        a.name,
                        key.to_uppercase()
                    )))
                }
                _ => notices.push(format!(
                    "WARNING:  aggregate attribute \"{key}\" not recognized"
                )),
            }
        }
        let Some(stype) = stype else {
            return Err(Error::coded("42P13", "aggregate stype must be specified"));
        };
        let Some(transfn) = transfn else {
            return Err(Error::coded("42P13", "aggregate sfunc must be specified"));
        };
        let what = format!("CREATE AGGREGATE {}", a.name);
        let held = |s: &Self, dt: &DataType| match s.held(dt, &what)? {
            (t, None) => Ok(t),
            (_, Some(d)) => Err(Error::new(format!(
                "{what}: an argument or state of the domain {d} is not read"
            ))),
        };
        let args: Vec<ColumnType> = match (&a.args, &basetype) {
            (Some(_), Some(_)) => {
                return Err(Error::coded(
                    "42P13",
                    "basetype is redundant with aggregate input type specification",
                ))
            }
            (Some(args), None) => args.iter().map(|t| held(self, t)).collect::<Result<_>>()?,
            (None, None) => {
                return Err(Error::coded("42P13", "aggregate input type must be specified"))
            }
            (None, Some(DataType::Custom(n, _))) if n.to_string().eq_ignore_ascii_case("any") => {
                Vec::new()
            }
            (None, Some(t)) => vec![held(self, t)?],
        };
        if args.len() > 100 {
            return Err(Error::coded(
                "54023",
                "aggregates cannot have more than 100 arguments",
            ));
        }
        let stype = held(self, &stype)?;
        if let Some(i) = &initcond {
            crate::read::own::input_checked(i, stype, self.release)?;
        }
        let proparallel = match parallel.as_deref() {
            None | Some("unsafe") => 'u',
            Some("safe") => 's',
            Some("restricted") => 'r',
            Some(_) => {
                return Err(Error::coded(
                    "42601",
                    "parameter \"parallel\" must be SAFE, RESTRICTED, or UNSAFE",
                ))
            }
        };
        // Its transition function, over the state and its arguments, returns the state.
        let mut given = vec![stype];
        given.extend(args.iter().copied());
        let step = self.aggregate_function(&format!("aggregate {}", a.name), &transfn, &given)?;
        if step.returns != stype {
            return Err(Error::coded(
                "42804",
                format!(
                    "return type of transition function {transfn} is not {}",
                    crate::regs::type_shown(stype)
                ),
            ));
        }
        if step.strict && initcond.is_none() && args.first().is_none_or(|t| !same_bits(*t, stype)) {
            return Err(Error::coded(
                "42P13",
                "must not omit initial value when transition function is strict and transition \
                 type is not compatible with input type",
            ));
        }
        let last = match &finalfn {
            Some(n) => Some(self.aggregate_function(&format!("aggregate {}", a.name), n, &[stype])?),
            None => None,
        };
        let returns = last.as_ref().map_or(stype, |f| f.returns);
        let combine = match &combinefn {
            Some(n) => {
                let f = self.aggregate_function(&format!("aggregate {}", a.name), n, &[stype, stype])?;
                if f.returns != stype {
                    return Err(Error::coded(
                        "42804",
                        format!(
                            "return type of combine function {n} is not {}",
                            crate::regs::type_shown(stype)
                        ),
                    ));
                }
                Some(f.function)
            }
            None => None,
        };
        let aggregate = Aggregate {
            transfn: step.function,
            finalfn: last.map(|f| f.function),
            combinefn: combine,
            stype,
            initcond,
            sspace: sspace as i32,
            modify,
        };
        let f = Function {
            name: a.name.clone(),
            args: args.clone(),
            arg_names: vec![None; args.len()],
            arg_domains: vec![None; args.len()],
            outputs: Vec::new(),
            output_domains: Vec::new(),
            modes: vec!['i'; args.len()],
            retset: false,
            defaults: Vec::new(),
            body: Expr::Value(sqlparser::ast::Value::Null.into()),
            form: BodyForm::Quoted,
            statement: String::new(),
            before: Vec::new(),
            returns,
            returns_domain: None,
            volatility: 'i',
            strict: false,
            parallel: proparallel,
            kind: 'a',
            cost: 1.0,
            rows: 0.0,
            definer: false,
            leakproof: false,
            config: Vec::new(),
            support: 0,
            source: "aggregate_dummy".into(),
            elsewhere: None,
            unchecked: false,
            unread: None,
            aggregate: Some(Box::new(aggregate)),
        };
        let at = self.replaced_function(&f, a.or_replace)?;
        if let Some(i) = at {
            self.functions.remove(i);
        }
        self.function_made(at, f);
        Ok(notices)
    }

    /// The function an aggregate names, found as 18.6's lookup_agg_function finds it: a normal
    /// function of the name taking exactly the types given, pg_catalog's first for a name with no
    /// schema, then the file's along the search path. One of another snail's is refused by name.
    pub(super) fn aggregate_function(&self, owner: &str, written: &str, types: &[ColumnType]) -> Result<Found> {
        use crate::oids::full;
        let shown: Vec<String> = types.iter().map(|t| crate::regs::type_shown(*t)).collect();
        let missing = || {
            Error::coded(
                "42883",
                format!("function {written}({}) does not exist", shown.join(", ")),
            )
        };
        let (schema, own) = match written.rsplit_once('.') {
            Some((s, o)) => (Some(s), o),
            None => (None, written),
        };
        if let Some(s) = schema.filter(|s| *s != "pg_catalog") {
            if is_beside(s) || self.own.as_deref().is_some_and(|o| o != s) {
                return Err(Error::new(format!(
                    "{owner} is refused: its function {written} lies in the snail of schema \"{s}\", \
                     and a snail's {} calls its own functions",
                    owner.split(' ').next().unwrap_or_default()
                )));
            }
        }
        let joined = types.iter().map(|t| t.pg_name()).collect::<Vec<_>>().join(",");
        if schema.is_none_or(|s| s == "pg_catalog") {
            let oid = crate::regs::reg_parse(
                crate::regs::RegKind::Procedure,
                &format!("pg_catalog.{own}({joined})"),
                self.release,
            );
            if let Ok(oid) = oid {
                return self.built_in_found(oid, own, types).ok_or_else(missing);
            }
            if schema.is_some() {
                return Err(missing());
            }
        }
        let keys: Vec<String> = match schema {
            Some(s) => vec![full(&crate::path::key(s, own))],
            None => crate::path::searched_for_calls(|_| true)
                .iter()
                .filter(|s| *s != "pg_catalog")
                .map(|s| full(&crate::path::key(s, own)))
                .collect(),
        };
        for key in keys {
            if let Some(g) = self
                .functions
                .iter()
                .find(|g| {
                    full(&g.name) == key
                        && g.args == types
                        && g.kind == 'f'
                        && g.arg_domains.iter().all(Option::is_none)
                })
            {
                if g.retset {
                    return Err(Error::coded(
                        "42804",
                        format!("function {written}({}) returns a set", shown.join(", ")),
                    ));
                }
                return Ok(Found {
                    function: (key, types.to_vec()),
                    returns: g.returns,
                    strict: g.strict,
                });
            }
        }
        Err(missing())
    }

    /// The file's function of a name whose parameters are of the types `named` names, domains among
    /// them, by its schema or along the search path; none where it holds none, or one returning a
    /// set.
    pub(super) fn domain_function(&self, written: &str, types: &[ColumnType], named: &[String]) -> Option<Found> {
        use crate::oids::full;
        let keys: Vec<String> = match written.rsplit_once('.') {
            Some((s, o)) => vec![full(&crate::path::key(s, o))],
            None => crate::path::searched_for_calls(|_| true)
                .iter()
                .filter(|s| *s != "pg_catalog")
                .map(|s| full(&crate::path::key(s, written)))
                .collect(),
        };
        keys.into_iter().find_map(|key| {
            let g = self.functions.iter().find(|g| {
                full(&g.name) == key
                    && g.kind == 'f'
                    && g.arg_types_named().iter().map(|a| full(a)).eq(named.iter().cloned())
            })?;
            (!g.retset).then(|| Found {
                function: (key, types.to_vec()),
                returns: g.returns,
                strict: g.strict,
            })
        })
    }

    /// A function of pg_catalog's by its OID, as its pg_proc row says it; none where it is no
    /// normal function, returns a set or returns a type the snail does not hold.
    fn built_in_found(&self, oid: u32, own: &str, types: &[ColumnType]) -> Option<Found> {
        let rows = crate::pgcatalog::built_in("pg_proc", self.release);
        let r = rows
            .iter()
            .find(|r| r.get("oid").cloned().flatten() == Some(oid.to_string()))?;
        let field = |k: &str| r.get(k).cloned().flatten().unwrap_or_default();
        if field("prokind") != "f" || field("proretset") == "t" {
            return None;
        }
        let returned: u32 = field("prorettype").parse().ok()?;
        let name = crate::regs::reg_text(crate::regs::RegKind::Type, returned, self.release);
        let dt = Cursor::data_type_item(&crate::read::image::read_plain(&name).ok()?)
            .ok()?;
        Some(Found {
            function: (format!("pg_catalog.{own}"), types.to_vec()),
            returns: self.held(&dt, own).ok()?.0,
            strict: field("proisstrict") == "t",
        })
    }
}

/// Whether a value of one type is the bits of the other, as IsBinaryCoercible takes the first
/// input as the state.
fn same_bits(from: ColumnType, to: ColumnType) -> bool {
    from == to || matches!((from, to), (ColumnType::Text(_), ColumnType::Text(None)))
}
