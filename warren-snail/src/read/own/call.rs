//! CALL: a procedure of the file's run as 18.6's ExecuteCallStmt runs one written in SQL. Its
//! arguments are given by place, then by name, an OUT parameter's among them and never computed,
//! the inputs it leaves their DEFAULTs; each input computed once, then each statement of its body
//! run in turn as a statement of the session, every input a constant in it, in the CALL's own
//! transaction: one of its own outside a block, which a failure takes back whole, and the block's
//! inside one, which a failure fails. Its answer is one row of its INOUT and OUT parameters, its
//! last statement's first row, or none where it has neither.

use crate::catalog::{ColumnType, Function};
use crate::read::{Done, Snail};
use crate::{Error, Result};
use sqlparser::ast::{Expr, Statement};

/// A CALL as written: the procedure's name, and each argument with its name where it is given by
/// one.
pub(in crate::read) struct Call {
    called: String,
    args: Vec<(Option<String>, Expr)>,
    /// Whether its last argument is written VARIADIC.
    marked: bool,
}

/// A statement that is a CALL, read; none for any other.
pub(in crate::read) fn read(sql: &str) -> Option<Result<Call>> {
    let first = sql.trim_start().split(|c: char| !c.is_ascii_alphabetic()).next()?;
    if !first.eq_ignore_ascii_case("call") {
        return None;
    }
    Some(read_call(sql))
}

fn read_call(sql: &str) -> Result<Call> {
    let parsed = super::super::image::parse_sql(sql)?;
    let [Statement::Call(f)] = parsed.as_slice() else {
        return Err(Error::new(format!("{}: a CALL is read alone", sql.trim())));
    };
    let called = crate::catalog::object_name(&f.name);
    let Some(written) = super::written(f)? else {
        return Err(Error::new(format!("{f}: its arguments are not read")));
    };
    let args = written.into_iter().map(|(n, x)| (n, x.clone())).collect();
    let marked = super::super::image::marked_variadic(f);
    Ok(Call { called, args, marked })
}

/// A parameter of a routine as a CALL gives it: its name, its type, and whether it is an input.
type Parameter = (Option<String>, ColumnType, bool);

/// Every parameter of a routine in the order written, a column of RETURNS TABLE none.
fn parameters(g: &Function) -> Vec<Parameter> {
    let (mut inputs, mut outputs) = (g.args.iter().zip(&g.arg_names), g.outputs.iter());
    let mut out = Vec::new();
    for &m in &g.modes {
        match m {
            'o' => out.extend(outputs.next().map(|(n, t)| (n.clone(), *t, false))),
            'b' => {
                outputs.next();
                out.extend(inputs.next().map(|(t, n)| (n.clone(), *t, true)));
            }
            't' => {}
            _ => out.extend(inputs.next().map(|(t, n)| (n.clone(), *t, true))),
        }
    }
    out
}

/// Where each parameter takes its value in a CALL, as 18.6 matches one with its OUT arguments: the
/// call's argument at its place, by place and then by name, or the DEFAULT of an input it leaves;
/// each argument's type one its parameter takes implicitly. None where the call does not match.
fn matched(g: &Function, written: &[(Option<String>, Option<ColumnType>)], marked: bool) -> Option<Vec<Slot>> {
    let params = parameters(g);
    // A VARIADIC last parameter takes the arguments from its place on, by place; a variadic routine
    // is called by names only with its last argument written VARIADIC, which takes the array.
    let variadic = g.modes.iter().rfind(|m| **m != 't') == Some(&'v');
    let last = params.len().saturating_sub(1);
    if variadic && !marked && written.iter().any(|(n, _)| n.is_some()) {
        return None;
    }
    let spread = variadic && !marked && written.len() >= params.len();
    let given = match spread {
        true => &written[..last],
        false => written,
    };
    if given.len() > params.len() {
        return None;
    }
    let mut slots: Vec<Option<Slot>> = vec![None; params.len()];
    if spread {
        if written[last..].iter().any(|(n, _)| n.is_some()) {
            return None;
        }
        slots[last] = Some(Slot::Variadic(last));
    }
    for (i, (name, _)) in given.iter().enumerate() {
        let at = match name {
            None => i,
            Some(n) => params.iter().position(|(x, _, _)| x.as_deref() == Some(n.as_str()))?,
        };
        if slots[at].is_some() {
            return None;
        }
        slots[at] = Some(Slot::Arg(i));
    }
    if marked && written.iter().any(|(n, _)| n.is_some()) {
        let end = written.len() - 1;
        if !matches!(slots.get(end), Some(Some(Slot::Arg(i))) if *i == end) {
            return None;
        }
    }
    let required = g.args.len() - g.defaults.len();
    let mut input = 0;
    let mut out = Vec::with_capacity(params.len());
    for (slot, (_, to, is_input)) in slots.into_iter().zip(&params) {
        let slot = match slot {
            Some(Slot::Arg(i)) => super::super::handed::implicit(written[i].1, *to).map(|_| Slot::Arg(i)),
            Some(Slot::Variadic(i)) => super::super::typed::element_of(*to)
                .filter(|e| written[i..].iter().all(|(_, t)| super::super::handed::implicit(*t, *e).is_some()))
                .map(|_| Slot::Variadic(i)),
            _ if *is_input && input >= required => Some(Slot::Default(input - required)),
            _ => None,
        }?;
        input += usize::from(*is_input);
        out.push(slot);
    }
    Some(out)
}

/// Where a parameter's value comes from in one CALL, a VARIADIC one's the arguments from a place on.
#[derive(Clone, Copy, Debug)]
enum Slot {
    Arg(usize),
    Default(usize),
    Variadic(usize),
}

/// A value as a constant of `t` in a statement: its text read by the type, or NULL of it.
fn constant(text: Option<&str>, t: ColumnType) -> String {
    match text {
        Some(s) => format!("CAST('{}' AS {})", s.replace('\'', "''"), t.pg_name()),
        None => format!("CAST(NULL AS {})", t.pg_name()),
    }
}

/// The command a statement of a transaction's is, as 18.6 names it refusing one in an SQL
/// function; none for any other statement.
pub(super) fn transaction_command(text: &str) -> Option<&'static str> {
    let mut words = text
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_uppercase);
    let first = words.next()?;
    let second = words.next().unwrap_or_default();
    Some(match (first.as_str(), second.as_str()) {
        ("COMMIT" | "ROLLBACK", "PREPARED") if first == "COMMIT" => "COMMIT PREPARED",
        ("ROLLBACK", "PREPARED") => "ROLLBACK PREPARED",
        ("PREPARE", "TRANSACTION") => "PREPARE TRANSACTION",
        ("BEGIN", _) => "BEGIN",
        ("START", _) => "START TRANSACTION",
        ("COMMIT" | "END", _) => "COMMIT",
        ("ROLLBACK" | "ABORT", _) => "ROLLBACK",
        ("SAVEPOINT", _) => "SAVEPOINT",
        ("RELEASE", _) => "RELEASE",
        _ => return None,
    })
}

impl Snail {
    /// Runs a CALL: the procedure its name and arguments find, refused in 18.6's words where none
    /// does or a function does; then its body's statements in turn, in a transaction of its own
    /// outside a block.
    pub(in crate::read) fn called(&mut self, call: Call, params: &[Option<String>]) -> Result<Done> {
        if !params.is_empty() {
            let text = format!(
                "CALL {}({})",
                call.called,
                call.args
                    .iter()
                    .map(|(n, x)| match n {
                        Some(n) => format!("{n} => {x}"),
                        None => x.to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            let given = super::super::statement::with_params(&text, params)?;
            return self.called(read_call(&given)?, &[]);
        }
        if self.aborted {
            return Err(Error::new(super::super::change::ABORTED));
        }
        let begun = self.begun.is_some();
        let (written0, reused0) = (self.written(), self.reused);
        let done = match self.procedure_of(&call) {
            Ok((g, slots)) => {
                if !begun {
                    self.execute("BEGIN")?;
                }
                self.run_procedure(&g, &call, &slots)
            }
            Err(e) => Err(e),
        };
        // Its pages are those its statements wrote, and its own transaction's commit.
        match done {
            Ok(done) if !begun => {
                let end = self.execute("COMMIT")?;
                Ok(Done {
                    generation: end.generation,
                    pages_written: self.written() - written0,
                    pages_reused: self.reused - reused0,
                    ..done
                })
            }
            Ok(done) => Ok(Done {
                pages_written: self.written() - written0,
                pages_reused: self.reused - reused0,
                ..done
            }),
            // A failure takes back the CALL's own transaction, or fails the block's.
            Err(e) => {
                if self.begun.is_some() && !begun {
                    self.execute("ROLLBACK")?;
                } else if begun && !self.aborted {
                    self.failed()?;
                }
                Err(e)
            }
        }
    }

    /// The procedure a CALL finds, and where each of its parameters takes its value.
    fn procedure_of(&self, call: &Call) -> Result<(Function, Vec<Slot>)> {
        let _zoned = self.in_zone();
        let _own = super::holding(&self.catalog);
        let release = self.catalog.release;
        let mut written = Vec::with_capacity(call.args.len());
        for (n, x) in &call.args {
            let types = super::super::pipeline::typed_on(x, &[], release)?;
            written.push((n.clone(), types.get(&(x as *const Expr)).copied()));
        }
        let of = |key: &str| -> Vec<&Function> {
            self.catalog.functions.iter().filter(|g| g.name == key).collect()
        };
        let named = match call.called.rsplit_once('.') {
            Some((s, l)) => of(&crate::path::key(s, l)),
            None => crate::path::searched_for_calls(|_| true)
                .iter()
                .map(|s| of(&crate::path::key(s, &call.called)))
                .find(|v| !v.is_empty())
                .unwrap_or_default(),
        };
        let shown = super::signature(&call.called, &written);
        // Of several that match, the one whose parameters take the most arguments as they are, an
        // untyped literal as text, as 18.6's func_select_candidate prefers; else none is chosen.
        let all: Vec<(&Function, Vec<Slot>)> =
            named.iter().filter_map(|g| matched(g, &written, call.marked).map(|s| (*g, s))).collect();
        let kept = |(g, slots): &(&Function, Vec<Slot>)| {
            let params = parameters(g);
            slots
                .iter()
                .zip(&params)
                .filter(|(s, (_, t, _))| match s {
                    Slot::Arg(i) => match written[*i].1 {
                        Some(w) => w == *t,
                        None => matches!(t, ColumnType::Text(_)),
                    },
                    Slot::Default(_) | Slot::Variadic(_) => false,
                })
                .count()
        };
        let most = all.iter().map(kept).max().unwrap_or(0);
        let chosen = match all.as_slice() {
            [one] => Some(one.clone()),
            [] => None,
            many => match many.iter().filter(|c| kept(c) == most).collect::<Vec<_>>().as_slice() {
                [one] => Some((*one).clone()),
                _ => {
                    return Err(Error::new(format!(
                        "procedure {shown} is not unique\nHINT:  Could not choose a best candidate \
                         procedure. You might need to add explicit type casts."
                    )))
                }
            },
        };
        match chosen {
            Some((g, slots)) if g.kind == 'p' => {
                if let Some(why) = &g.elsewhere {
                    return Err(Error::new(format!("{}: {why}", call.called)));
                }
                crate::read::settings::held_locally(&g.config)?;
                if !g.config.is_empty() {
                    return Err(Error::new(format!(
                        "{}: a procedure's SET clauses are not held through its CALL, whose \
                         statements run as the session's",
                        call.called
                    )));
                }
                Ok((g.clone(), slots))
            }
            Some(_) => Err(Error::coded(
                "42809",
                format!("{shown} is not a procedure\nHINT:  To call a function, use SELECT."),
            )),
            None => Err(Error::new(format!(
                "procedure {shown} does not exist\nHINT:  No procedure matches the given name and \
                 argument types. You might need to add explicit type casts."
            ))),
        }
    }

    /// A procedure's body run as the CALL's work: its inputs computed once, then each statement in
    /// turn, each input a constant in it; the answer its INOUT and OUT parameters' row.
    fn run_procedure(&mut self, g: &Function, call: &Call, slots: &[Slot]) -> Result<Done> {
        if let Some(why) = &g.unread {
            return Err(Error::new(crate::ddl::unread_refused(g, why)));
        }
        let params = parameters(g);
        // Each input's value, computed once in the order of the parameters.
        let mut computed = Vec::new();
        for (slot, (_, t, input)) in slots.iter().zip(&params) {
            if !*input {
                continue;
            }
            let x = match *slot {
                Slot::Arg(i) => call.args[i].1.to_string(),
                Slot::Default(k) => g.defaults[k].to_string(),
                Slot::Variadic(i) => {
                    let each: Vec<&Expr> = call.args[i..].iter().map(|(_, x)| x).collect();
                    super::gathered_text(*t, &each)
                }
            };
            computed.push(format!("CAST(({x}) AS {})", t.pg_name()));
        }
        let given: Vec<String> = match computed.is_empty() {
            true => Vec::new(),
            false => {
                let done = self.execute(&format!("SELECT {}", computed.join(", ")))?;
                let row = match &done.answer {
                    Some(b) => self.text_of(b)?.into_iter().next().unwrap_or_default(),
                    None => Vec::new(),
                };
                g.args
                    .iter()
                    .enumerate()
                    .map(|(i, &t)| constant(row.get(i).cloned().flatten().as_deref(), t))
                    .collect()
            }
        };
        let statements: Vec<&String> = g
            .before
            .iter()
            .chain(std::iter::once(&g.statement))
            .filter(|s| !s.trim().is_empty())
            .collect();
        let outputs = g.returns != super::super::prng::VOID;
        let mut answer = None;
        for (at, text) in statements.iter().enumerate() {
            if let Some(command) = transaction_command(text) {
                return Err(Error::coded(
                    "0A000",
                    format!("{command} is not allowed in an SQL function"),
                ));
            }
            let text = self.with_inputs(g, text, &given)?;
            let last = at + 1 == statements.len();
            let text = match outputs && last {
                true => self.outputs_question(g, &text),
                false => text,
            };
            let done = super::planned::in_statement(self.execute(&text), &g.name, &g.source, at + 1)?;
            if outputs && last {
                answer = done.answer;
            }
        }
        if outputs && answer.as_ref().is_none_or(|b| b.num_rows() == 0) {
            return Err(Error::new("procedure returned null record"));
        }
        Ok(Done {
            statement: "CALL",
            answer,
            ..Default::default()
        })
    }

    /// A body's statement with each input written as the constant of its value.
    fn with_inputs(&self, g: &Function, text: &str, given: &[String]) -> Result<String> {
        if given.is_empty() {
            return Ok(text.to_string());
        }
        let release = self.catalog.release;
        // Each table it reads without ONLY read with every table under it.
        let through = crate::hierarchy::through(&self.catalog, text)?;
        let text = through.as_deref().unwrap_or(text);
        let scanned = super::super::spelled::scanned(text, release)?;
        let spelled = super::super::spelled::spelled(&scanned)?;
        let mut parsed = super::super::image::parse_sql(&spelled)?;
        let given: Vec<Expr> = given
            .iter()
            .map(|c| super::super::image::parse_expr(c))
            .collect::<std::result::Result<_, _>>()?;
        let relations = super::relations_of(&self.catalog);
        let mut named = 0;
        for st in &mut parsed {
            let (uses, beyond) =
                super::parameters_named(st, &g.name, &g.arg_names, &g.args, Some(&relations), &|n| {
                    given[n - 1].clone()
                });
            if let Some(why) = beyond {
                return Err(Error::new(why));
            }
            named += uses.iter().sum::<usize>();
        }
        // A statement naming no input runs as written.
        if named == 0 {
            return Ok(text.to_string());
        }
        Ok(parsed
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; "))
    }

    /// The last statement of a procedure with INOUT or OUT parameters as the question of its row:
    /// its first row, each column assigned to its parameter's type and named by it.
    fn outputs_question(&self, g: &Function, text: &str) -> String {
        let items: Vec<String> = g
            .outputs
            .iter()
            .enumerate()
            .map(|(i, (n, t))| {
                let name = n.clone().unwrap_or_else(|| format!("column{}", i + 1));
                format!(
                    "CAST(o.c{i} AS {}) AS \"{}\"",
                    t.pg_name(),
                    name.replace('"', "\"\"")
                )
            })
            .collect();
        let columns: Vec<String> = (0..g.outputs.len()).map(|i| format!("c{i}")).collect();
        format!(
            "SELECT {} FROM ({}) AS o({}) LIMIT 1",
            items.join(", "),
            text.trim().trim_end_matches(';'),
            columns.join(", ")
        )
    }
}
