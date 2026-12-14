//! The functions a snail's own DDL declares, called wherever a statement calls them, as PostgreSQL
//! 18.6 calls a function written in SQL: inlined where its planner inlines it, each argument then
//! computed only where the body reaches it; otherwise called, each argument computed once and a
//! STRICT function answering NULL for a NULL argument without its body. A call in a select list,
//! WHERE, ORDER BY, GROUP BY, an aggregate, an UPDATE's SET, a DELETE's WHERE, an INSERT … SELECT, a
//! CHECK, a DEFAULT, a generated column, a view and a domain; what RETURNS takes; what CREATE
//! FUNCTION refuses when the function is made; a recursion past the stack. Every expected row and
//! refusal was given by 18.6 after the same DDL and statements.

mod weather;

use warren_snail::catalog::Catalog;
use warren_snail::read::Snail;
use weather::tmp;

/// A snail of release 18 written from a DDL, holding no rows.
fn written(name: &str, ddl: &str) -> std::path::PathBuf {
    let path = tmp(&format!("own-{name}.snail"));
    let catalog = Catalog::parse(ddl).unwrap();
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    path
}

/// A batch's rows, each value as PostgreSQL's output function writes it, `|` between them.
fn joined(s: &Snail, b: &arrow::record_batch::RecordBatch) -> Vec<String> {
    s.text_of(b)
        .unwrap()
        .into_iter()
        .map(|r| {
            r.into_iter()
                .map(|v| v.unwrap_or_else(|| "NULL".into()))
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect()
}

/// A statement's answer, run in the session: none for one that answers no rows.
#[cfg(feature = "standalone")]
fn rows(w: &mut Snail, sql: &str) -> Vec<String> {
    let done = w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    done.answer.map(|b| joined(w, &b)).unwrap_or_default()
}

/// A statement's answer held to the rows 18.6 gave.
#[cfg(feature = "standalone")]
fn asked(w: &mut Snail, sql: &str, want: &[&str]) {
    assert_eq!(rows(w, sql), want, "{sql}");
}

/// A statement's refusal, its words.
#[cfg(feature = "standalone")]
fn refused(w: &mut Snail, sql: &str) -> String {
    w.execute(sql)
        .err()
        .unwrap_or_else(|| panic!("{sql} was taken"))
        .to_string()
}

/// A refusal's words without the LINE, its caret and the QUERY 18.6's client shows where it names
/// a place in a body, for the tests that hold its words and CONTEXT alone.
fn unplaced(e: &str) -> String {
    let mut out = Vec::new();
    let mut lines = e.lines();
    while let Some(l) = lines.next() {
        if l.starts_with("LINE ") {
            lines.next();
        } else if l.starts_with("QUERY:  ") {
            for l in lines.by_ref() {
                if l.starts_with("CONTEXT:  ") {
                    out.push(l);
                    break;
                }
            }
        } else {
            out.push(l);
        }
    }
    out.join("\n")
}

/// A question asked of a snail opened to read.
fn question(s: &mut Snail, sql: &str) -> Result<Vec<String>, String> {
    let (b, _) = s.ask(sql, None).map_err(|e| e.0)?;
    Ok(joined(s, &b))
}

/// PostgreSQL's words for a call no form of a function takes, with their HINT.
fn no_function(call: &str) -> String {
    format!(
        "function {call} does not exist\nHINT:  No function matches the given name and argument \
         types. You might need to add explicit type casts."
    )
}

const PLUS: &str = "CREATE SCHEMA c1; \
     CREATE TABLE c1.t (id integer PRIMARY KEY, v integer, w integer); \
     CREATE FUNCTION c1.plus(integer, integer) RETURNS integer LANGUAGE sql IMMUTABLE AS 'SELECT $1 + $2';";

#[test]
fn a_call_reads_its_arguments_types_as_postgresql_s_implicit_casts_take_them() {
    let mut s = Snail::open(&written("plus-read", PLUS)).unwrap();
    assert_eq!(
        question(&mut s, "SELECT c1.plus(1, 2), pg_typeof(c1.plus(1, 2))").unwrap(),
        ["3|integer"]
    );
    assert_eq!(question(&mut s, "SELECT c1.plus('1', '2')").unwrap(), ["3"]);
    assert_eq!(
        question(&mut s, "SELECT c1.plus(1::smallint, 2::smallint)").unwrap(),
        ["3"]
    );
    assert_eq!(question(&mut s, "SELECT c1.plus(NULL, 1)").unwrap(), ["NULL"]);
    for (sql, why) in [
        ("SELECT c1.plus(1.5, 2)", no_function("c1.plus(numeric, integer)")),
        ("SELECT c1.plus(1)", no_function("c1.plus(integer)")),
        ("SELECT c1.plus(1, 2, 3)", no_function("c1.plus(integer, integer, integer)")),
        ("SELECT plus(1, 2)", no_function("plus(integer, integer)")),
        ("SELECT c1.plus(2147483647, 1)", "integer out of range\nCONTEXT:  SQL function \"plus\" statement 1".to_string()),
    ] {
        assert_eq!(question(&mut s, sql).unwrap_err(), why, "{sql}");
    }
}

#[cfg(feature = "standalone")]
#[test]
fn a_call_is_read_wherever_a_statement_takes_an_expression() {
    let mut w = Snail::open_writing(&written("plus", PLUS)).unwrap();
    rows(&mut w, "INSERT INTO c1.t VALUES (1, 10, 1), (2, 20, 2), (3, NULL, 3), (4, 0, 0)");
    asked(&mut w, "SELECT id, c1.plus(v, w) FROM c1.t ORDER BY id", &["1|11", "2|22", "3|NULL", "4|0"]);
    asked(&mut w, "SELECT id FROM c1.t WHERE c1.plus(v, w) = 11", &["1"]);
    asked(
        &mut w,
        "SELECT id FROM c1.t ORDER BY c1.plus(v, w) DESC NULLS LAST, id",
        &["2", "1", "4", "3"],
    );
    asked(
        &mut w,
        "SELECT c1.plus(v, w) AS p, count(*) FROM c1.t GROUP BY c1.plus(v, w) ORDER BY 1",
        &["0|1", "11|1", "22|1", "NULL|1"],
    );
    asked(&mut w, "SELECT sum(c1.plus(v, w)), max(c1.plus(w, w)) FROM c1.t", &["33|6"]);
    asked(
        &mut w,
        "SELECT id FROM c1.t GROUP BY id HAVING c1.plus(id, 1) > 3 ORDER BY id",
        &["3", "4"],
    );
    asked(
        &mut w,
        "SELECT id, c1.plus(c1.plus(v, w), id) FROM c1.t ORDER BY id",
        &["1|12", "2|24", "3|NULL", "4|4"],
    );
    rows(&mut w, "UPDATE c1.t SET w = c1.plus(w, 100) WHERE id = 2");
    rows(&mut w, "INSERT INTO c1.t SELECT c1.plus(id, 10), v, w FROM c1.t WHERE id < 3");
    rows(&mut w, "DELETE FROM c1.t WHERE c1.plus(v, w) IS NULL");
    asked(
        &mut w,
        "SELECT * FROM c1.t ORDER BY id",
        &["1|10|1", "2|20|102", "4|0|0", "11|10|1", "12|20|102"],
    );
}

const STRICT: &str = "CREATE SCHEMA c2; \
     CREATE TABLE c2.t (id integer PRIMARY KEY, v integer, w integer); \
     CREATE FUNCTION c2.coal(integer) RETURNS integer LANGUAGE sql STRICT AS 'SELECT coalesce($1, -1)'; \
     CREATE FUNCTION c2.coaln(integer) RETURNS integer LANGUAGE sql AS 'SELECT coalesce($1, -1)'; \
     CREATE FUNCTION c2.first(integer, integer) RETURNS integer LANGUAGE sql AS 'SELECT $1'; \
     CREATE FUNCTION c2.firsts(integer, integer) RETURNS integer LANGUAGE sql STRICT AS 'SELECT $1'; \
     CREATE FUNCTION c2.pick(boolean, integer, integer) RETURNS integer LANGUAGE sql AS 'SELECT CASE WHEN $1 THEN $2 ELSE $3 END'; \
     CREATE FUNCTION c2.picks(boolean, integer, integer) RETURNS integer LANGUAGE sql STRICT AS 'SELECT CASE WHEN $1 THEN $2 ELSE $3 END'; \
     CREATE FUNCTION c2.sum2(integer, integer) RETURNS integer LANGUAGE sql STRICT AS 'SELECT $1 + 100 / $2';";

#[cfg(feature = "standalone")]
#[test]
fn a_strict_function_called_answers_null_and_one_inlined_reads_only_what_its_body_reaches() {
    let mut w = Snail::open_writing(&written("strict", STRICT)).unwrap();
    rows(&mut w, "INSERT INTO c2.t VALUES (1, 10, 1), (2, 20, 2), (3, NULL, 3), (4, 0, 0), (5, NULL, 0)");
    // Called: a STRICT body that is not strict answers NULL for a NULL argument.
    asked(
        &mut w,
        "SELECT id, c2.coal(v), c2.coaln(v) FROM c2.t WHERE id < 5 ORDER BY id",
        &["1|10|10", "2|20|20", "3|NULL|-1", "4|0|0"],
    );
    // Inlined, a parameter the body never names is never computed; called, it is.
    asked(
        &mut w,
        "SELECT id, c2.first(v, 100 / w) FROM c2.t WHERE id < 5 ORDER BY id",
        &["1|10", "2|20", "3|NULL", "4|0"],
    );
    assert_eq!(
        refused(&mut w, "SELECT id, c2.firsts(v, 100 / w) FROM c2.t ORDER BY id"),
        "division by zero"
    );
    // Inlined, a CASE's branch not taken computes nothing; called STRICT, every argument is.
    asked(
        &mut w,
        "SELECT id, c2.pick(w = 0, 0, 100 / w) FROM c2.t WHERE id < 5 ORDER BY id",
        &["1|100", "2|50", "3|33", "4|0"],
    );
    assert_eq!(
        refused(&mut w, "SELECT id, c2.picks(w = 0, 0, 100 / w) FROM c2.t ORDER BY id"),
        "division by zero"
    );
    // A STRICT body strict throughout is inlined: a NULL argument does not keep its body from
    // dividing by zero.
    asked(
        &mut w,
        "SELECT id, c2.sum2(v, w) FROM c2.t WHERE id < 4 ORDER BY id",
        &["1|110", "2|70", "3|NULL"],
    );
    assert_eq!(
        refused(&mut w, "SELECT id, c2.sum2(v, w) FROM c2.t WHERE id = 5"),
        "division by zero"
    );
}

#[cfg(feature = "standalone")]
#[test]
fn an_argument_named_twice_is_drawn_once_and_then_every_argument_is_computed() {
    let ddl = "CREATE SCHEMA c3; CREATE SEQUENCE c3.q; \
         CREATE TABLE c3.t (id integer PRIMARY KEY, w integer); \
         CREATE FUNCTION c3.twice(integer) RETURNS integer LANGUAGE sql AS 'SELECT $1 + $1'; \
         CREATE FUNCTION c3.dbl(integer, integer) RETURNS integer LANGUAGE sql AS 'SELECT $1 + $1';";
    let mut w = Snail::open_writing(&written("twice", ddl)).unwrap();
    asked(&mut w, "SELECT c3.twice(nextval('c3.q')::integer)", &["2"]);
    asked(&mut w, "SELECT c3.twice(nextval('c3.q')::integer)", &["4"]);
    rows(&mut w, "INSERT INTO c3.t VALUES (1, 0)");
    // A cheap argument named twice leaves the function inlined, the unused one never computed;
    // a drawn one has it called, every argument computed.
    asked(&mut w, "SELECT c3.dbl(id, 100 / w) FROM c3.t", &["2"]);
    assert_eq!(
        refused(&mut w, "SELECT c3.dbl(nextval('c3.q')::integer, 100 / w) FROM c3.t"),
        "division by zero"
    );
    asked(&mut w, "SELECT c3.dbl(nextval('c3.q')::integer, w) FROM c3.t", &["8"]);
}

#[test]
fn returns_takes_the_body_s_value_as_postgresql_assigns_it() {
    let ddl = "CREATE SCHEMA c4; \
         CREATE FUNCTION c4.big(integer) RETURNS bigint LANGUAGE sql AS 'SELECT $1'; \
         CREATE FUNCTION c4.num(integer) RETURNS numeric LANGUAGE sql AS 'SELECT $1 / 2'; \
         CREATE FUNCTION c4.small(integer) RETURNS integer LANGUAGE sql AS 'SELECT $1::bigint'; \
         CREATE FUNCTION c4.txt(text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT upper($1) || ''!'''; \
         CREATE FUNCTION c4.unkt(integer) RETURNS text LANGUAGE sql AS 'SELECT ''5'''; \
         CREATE FUNCTION c4.narrow(bigint) RETURNS integer LANGUAGE sql AS 'SELECT $1 * 3'; \
         CREATE FUNCTION c4.round2(numeric) RETURNS integer LANGUAGE sql AS 'SELECT $1 * 2';";
    let mut s = Snail::open(&written("returns", ddl)).unwrap();
    for (sql, want) in [
        ("SELECT c4.big(1), pg_typeof(c4.big(1))", "1|bigint"),
        ("SELECT c4.big(2147483647) + 1", "2147483648"),
        ("SELECT c4.num(3), pg_typeof(c4.num(3))", "1|numeric"),
        ("SELECT c4.small(5), pg_typeof(c4.small(5))", "5|integer"),
        ("SELECT c4.txt('ab'), c4.txt(NULL), pg_typeof(c4.txt('ab'))", "AB!|NULL|text"),
        ("SELECT c4.unkt(1), pg_typeof(c4.unkt(1))", "5|text"),
        ("SELECT c4.narrow(5), pg_typeof(c4.narrow(5))", "15|integer"),
        ("SELECT c4.round2(1.25), c4.round2(1.3)", "3|3"),
    ] {
        assert_eq!(question(&mut s, sql).unwrap(), [want], "{sql}");
    }
    assert_eq!(
        question(&mut s, "SELECT c4.narrow(1000000000)").unwrap_err(),
        "integer out of range"
    );
}

#[test]
fn create_function_refuses_a_body_as_postgresql_refuses_it_when_it_is_made() {
    for (body, returns, why) in [
        ("SELECT ''a''::text", "integer", "return type mismatch in function declared to return integer\nDETAIL:  Actual return type is text."),
        ("SELECT ''5''", "integer", "return type mismatch in function declared to return integer\nDETAIL:  Actual return type is text."),
        ("SELECT x", "integer", "column \"x\" does not exist"),
        ("SELECT t.x", "integer", "missing FROM-clause entry for table \"t\""),
        ("SELECT c4.nope($1)", "integer", "function c4.nope(integer) does not exist"),
        ("SELECT $2", "integer", "there is no parameter $2"),
    ] {
        let ddl = format!(
            "CREATE SCHEMA c4; CREATE FUNCTION c4.f(integer) RETURNS {returns} LANGUAGE sql AS '{body}';"
        );
        let e = Catalog::parse(&ddl).err().unwrap_or_else(|| panic!("{body} was taken"));
        assert!(e.to_string().contains(why), "{body}: {e}");
    }
    let twice = "CREATE SCHEMA c4; \
         CREATE FUNCTION c4.f(integer) RETURNS integer LANGUAGE sql AS 'SELECT 1'; \
         CREATE FUNCTION c4.f(integer) RETURNS integer LANGUAGE sql AS 'SELECT 2';";
    let e = Catalog::parse(twice).expect_err("the second taken");
    assert!(
        e.to_string().contains("function \"f\" already exists with same argument types"),
        "{e}"
    );
}

const TYPED: &str = "CREATE SCHEMA fo; \
     CREATE TABLE fo.src (k integer PRIMARY KEY, v integer, t text, b bigint);";

// A statement's column, or a subquery's alone, is typed as the function is made, and refused where
// RETURNS takes no value of its type, as 18.6 refuses it; a subquery of more than one column where
// a value stands is refused as its parser refuses one. As 18.6 answered each (2026-11-13).
#[test]
fn create_function_types_a_statement_s_column_and_a_subquery_s_as_it_is_made() {
    let mismatch = |r: &str, t: &str| {
        format!("return type mismatch in function declared to return {r}\nDETAIL:  Actual return type is {t}.")
    };
    for (head, body, why) in [
        ("fo.bad1() RETURNS integer", "AS 'SELECT k::text FROM fo.src'", mismatch("integer", "text")),
        ("fo.bad2() RETURNS integer", "RETURN (SELECT k::text FROM fo.src LIMIT 1)", mismatch("integer", "text")),
        ("fo.bad4() RETURNS integer", "AS 'SELECT t FROM fo.src'", mismatch("integer", "text")),
        ("fo.bad5() RETURNS integer", "BEGIN ATOMIC SELECT t FROM fo.src; END", mismatch("integer", "text")),
        ("fo.bad6(integer) RETURNS integer", "AS 'SELECT t FROM fo.src WHERE k = $1'", mismatch("integer", "text")),
        ("fo.bad9() RETURNS boolean", "AS 'SELECT s.k FROM fo.src s'", mismatch("boolean", "integer")),
        (
            "fo.bad3() RETURNS integer",
            "AS 'SELECT (SELECT k, v FROM fo.src LIMIT 1)'",
            "subquery must return only one column".to_string(),
        ),
        (
            "fo.bad7() RETURNS integer",
            "RETURN (SELECT k, v FROM fo.src LIMIT 1)",
            "subquery must return only one column".to_string(),
        ),
    ] {
        let ddl = format!("{TYPED} CREATE FUNCTION {head} LANGUAGE sql {body};");
        let e = Catalog::parse(&ddl).err().unwrap_or_else(|| panic!("{body} was taken"));
        // A body of another type names its function in its CONTEXT.
        let f = head.split_once('(').unwrap().0.trim_start_matches("fo.");
        let (code, why) = match why.starts_with("subquery") {
            true => ("42601", why),
            false => ("42P13", format!("{why}\nCONTEXT:  SQL function \"{f}\"")),
        };
        assert_eq!((e.sqlstate(), unplaced(&e.to_string())), (Some(code), why), "{body}");
    }
    // A subquery beside what the body computes is typed as its column's type there.
    let operator = |sides: &str| {
        format!(
            "operator does not exist: {sides}\nHINT:  No operator matches the given name and \
             argument types. You might need to add explicit type casts."
        )
    };
    for (head, body, code, why) in [
        ("fo.w1() RETURNS integer", "RETURN 1 + (SELECT t FROM fo.src LIMIT 1)", "42883", operator("integer + text")),
        (
            "fo.w2() RETURNS integer",
            "BEGIN ATOMIC SELECT 1 + (SELECT t FROM fo.src LIMIT 1); END",
            "42883",
            operator("integer + text"),
        ),
        ("fo.w3() RETURNS integer", "AS 'SELECT 1 + (SELECT t FROM fo.src LIMIT 1)'", "42883", operator("integer + text")),
        (
            "fo.w6() RETURNS integer",
            "RETURN abs((SELECT t FROM fo.src LIMIT 1))",
            "42883",
            "function abs(text) does not exist\nHINT:  No function matches the given name and argument \
             types. You might need to add explicit type casts."
                .to_string(),
        ),
        ("fo.w7() RETURNS boolean", "RETURN (SELECT t FROM fo.src LIMIT 1) > 1", "42883", operator("text > integer")),
        (
            "fo.w8(x integer) RETURNS integer",
            "RETURN x + (SELECT t FROM fo.src WHERE k = x)",
            "42883",
            operator("integer + text"),
        ),
        (
            "fo.w10() RETURNS integer",
            "RETURN coalesce((SELECT t FROM fo.src LIMIT 1), 1)",
            "42804",
            "COALESCE types text and integer cannot be matched".to_string(),
        ),
        ("fo.w11() RETURNS integer", "RETURN 1 + (SELECT max(t) FROM fo.src)", "42883", operator("integer + text")),
        (
            "fo.w12() RETURNS integer",
            "RETURN CASE WHEN true THEN (SELECT t FROM fo.src LIMIT 1) ELSE 1 END",
            "42804",
            "CASE types integer and text cannot be matched".to_string(),
        ),
        (
            "fo.w13() RETURNS integer",
            "RETURN 1 + (SELECT (SELECT t FROM fo.src LIMIT 1))",
            "42883",
            operator("integer + text"),
        ),
    ] {
        let ddl = format!("{TYPED} CREATE FUNCTION {head} LANGUAGE sql {body};");
        let e = Catalog::parse(&ddl).err().unwrap_or_else(|| panic!("{body} was taken"));
        assert_eq!((e.sqlstate(), unplaced(&e.to_string())), (Some(code), why), "{body}");
    }
    Catalog::parse(&format!(
        "{TYPED} \
         CREATE FUNCTION fo.w4() RETURNS integer LANGUAGE sql RETURN 1 + (SELECT k FROM fo.src LIMIT 1); \
         CREATE FUNCTION fo.w5() RETURNS text LANGUAGE sql RETURN 'a' || (SELECT k FROM fo.src LIMIT 1); \
         CREATE FUNCTION fo.w9() RETURNS integer LANGUAGE sql RETURN 1 + (SELECT t::integer FROM fo.src LIMIT 1);"
    ))
    .unwrap();
    let made = format!(
        "{TYPED} \
         CREATE FUNCTION fo.ok1() RETURNS integer LANGUAGE sql AS 'SELECT b FROM fo.src WHERE k = 1'; \
         CREATE FUNCTION fo.ok2() RETURNS bigint LANGUAGE sql AS 'SELECT v FROM fo.src WHERE k = 1'; \
         CREATE FUNCTION fo.ok3() RETURNS text LANGUAGE sql AS 'SELECT v FROM fo.src WHERE k = 1'; \
         CREATE FUNCTION fo.ok4() RETURNS numeric LANGUAGE sql RETURN (SELECT v FROM fo.src LIMIT 1); \
         CREATE FUNCTION fo.ok5() RETURNS integer LANGUAGE sql AS 'SELECT count(*) FROM fo.src'; \
         CREATE FUNCTION fo.ok6() RETURNS integer LANGUAGE sql AS 'SELECT max(v) FROM fo.src'; \
         CREATE FUNCTION fo.ok7() RETURNS text LANGUAGE sql AS 'SELECT ''x'' FROM fo.src LIMIT 1'; \
         CREATE FUNCTION fo.ok8(integer) RETURNS integer LANGUAGE sql AS 'SELECT $1 FROM fo.src LIMIT 1'; \
         CREATE FUNCTION fo.ok9() RETURNS varchar LANGUAGE sql AS 'SELECT t FROM fo.src LIMIT 1';"
    );
    Catalog::parse(&made).unwrap();
    #[cfg(feature = "standalone")]
    {
        let mut w = Snail::open_writing(&written("typed", &made)).unwrap();
        rows(&mut w, "INSERT INTO fo.src VALUES (1, 10, 'a', 100), (2, 20, 'b', 200)");
        asked(
            &mut w,
            "SELECT fo.ok1(), fo.ok2(), fo.ok3(), fo.ok4(), fo.ok5(), fo.ok6(), fo.ok7(), fo.ok8(5), fo.ok9()",
            &["100|10|10|10|2|20|x|5|a"],
        );
        asked(&mut w, "SELECT pg_typeof(fo.ok3()), pg_typeof(fo.ok1())", &["text|integer"]);
    }
}

// A body whose subquery reads a relation is made as 18.6 makes it: a name is the column of a
// relation in reach before it is a parameter, a parameter the subquery's relations do not hold is
// read as one, and a column no relation in reach holds is refused in 18.6's words. Each printed as
// 18.6 prints it.
#[test]
fn a_body_s_subquery_reads_its_relations_columns_before_the_parameters() {
    let tables = "CREATE SCHEMA dn; CREATE TABLE dn.a (id integer PRIMARY KEY, g integer, k integer); \
         CREATE TABLE dn.b (id integer PRIMARY KEY, v integer);";
    let made = [
        "dn.f1() RETURNS integer LANGUAGE sql RETURN (SELECT max(g) FROM dn.a)",
        "dn.f2(x integer) RETURNS integer LANGUAGE sql RETURN (SELECT max(g) FROM dn.a WHERE id = x)",
        "dn.f3() RETURNS integer LANGUAGE sql AS 'SELECT (SELECT max(g) FROM dn.a)'",
        "dn.f4() RETURNS bigint LANGUAGE sql RETURN (SELECT sum(k) OVER (ORDER BY id ROWS BETWEEN \
         1 PRECEDING AND CURRENT ROW) FROM dn.a LIMIT 1)",
        "dn.f5(g integer) RETURNS integer LANGUAGE sql RETURN (SELECT max(g) FROM dn.a)",
        "dn.f6(x integer) RETURNS integer LANGUAGE sql RETURN (SELECT max(a.g) FROM dn.a a WHERE \
         a.id = x)",
        "dn.f7(x integer) RETURNS bigint LANGUAGE sql RETURN (SELECT count(*) FROM dn.a WHERE g = x \
         AND EXISTS (SELECT 1 FROM dn.b WHERE b.v = a.g))",
        "dn.f8(x integer) RETURNS integer LANGUAGE sql RETURN x + (SELECT max(v) FROM dn.b WHERE \
         b.id = x)",
        "dn.f9(x integer) RETURNS integer LANGUAGE sql RETURN (SELECT max(g) FROM dn.a WHERE id = \
         f9.x)",
        "dn.f10(x integer) RETURNS integer LANGUAGE sql AS 'SELECT (SELECT max(g) FROM dn.a WHERE \
         id = $1)'",
        "dn.f11(k integer) RETURNS integer LANGUAGE sql RETURN (SELECT max(v) FROM dn.b WHERE v > k)",
    ];
    let ddl = format!(
        "{tables} {}",
        made.iter().map(|f| format!("CREATE FUNCTION {f};")).collect::<String>()
    );
    let path = written("subquery-bodies", &ddl);
    let mut s = Snail::open(&path).unwrap();
    for (f, body) in [
        ("f2", "RETURN (SELECT max(a.g) AS max FROM dn.a WHERE (a.id = f2.x))"),
        ("f5", "RETURN (SELECT max(a.g) AS max FROM dn.a)"),
        (
            "f7",
            "RETURN (SELECT count(*) AS count FROM dn.a WHERE ((a.g = f7.x) AND (EXISTS (SELECT 1 \
             FROM dn.b WHERE (b.v = a.g)))))",
        ),
        ("f8", "RETURN (x + (SELECT max(b.v) AS max FROM dn.b WHERE (b.id = f8.x)))"),
        ("f11", "RETURN (SELECT max(b.v) AS max FROM dn.b WHERE (b.v > f11.k))"),
    ] {
        let q = format!("SELECT pg_get_functiondef('dn.{f}'::regproc)");
        let got = question(&mut s, &q).unwrap_or_else(|e| panic!("{q}: {e}"));
        let last = got[0].lines().last().unwrap_or_default().to_string();
        assert_eq!(last, body, "{f}");
    }
    for (body, why) in [
        ("RETURN (SELECT max(zz) FROM dn.a)", "column \"zz\" does not exist"),
        ("RETURN (SELECT max(q.g) FROM dn.a)", "missing FROM-clause entry for table \"q\""),
        ("RETURN (SELECT max(a.zz) FROM dn.a a)", "column a.zz does not exist"),
        (
            "RETURN (SELECT max(gg) FROM dn.a)",
            "column \"gg\" does not exist\nHINT:  Perhaps you meant to reference the column \"a.g\".",
        ),
    ] {
        let ddl = format!("{tables} CREATE FUNCTION dn.e() RETURNS integer LANGUAGE sql {body};");
        let e = Catalog::parse(&ddl).err().unwrap_or_else(|| panic!("{body} was taken"));
        assert_eq!(unplaced(&e.to_string()), why, "{body}");
    }
    let ddl = format!(
        "{tables} CREATE FUNCTION dn.e(x integer) RETURNS integer LANGUAGE sql \
         RETURN (SELECT max(g) FROM dn.a WHERE id = y);"
    );
    assert_eq!(unplaced(&Catalog::parse(&ddl).unwrap_err().to_string()), "column \"y\" does not exist");
}

const DERIVED: &str = "CREATE TABLE ta (id integer, n integer); \
     CREATE TABLE tb (id integer, t text); \
     CREATE FUNCTION f9(m integer) RETURNS integer LANGUAGE sql \
     RETURN (SELECT d.n + m FROM (SELECT n FROM ta) d LIMIT 1); \
     CREATE FUNCTION f10(n integer) RETURNS integer LANGUAGE sql \
     RETURN (SELECT d.n + 1 FROM (SELECT n FROM ta ORDER BY n DESC) d LIMIT 1); \
     CREATE FUNCTION f11(n integer) RETURNS integer LANGUAGE sql \
     RETURN (SELECT n FROM (SELECT id AS k FROM ta) d WHERE k = 2); \
     CREATE FUNCTION f12(m integer) RETURNS integer LANGUAGE sql \
     RETURN (SELECT x + m FROM (SELECT n * 2 AS x FROM ta) d (x) LIMIT 1); \
     CREATE FUNCTION f13(m integer) RETURNS integer LANGUAGE sql \
     RETURN (SELECT y + m FROM (SELECT n FROM ta) d (y) ORDER BY y DESC LIMIT 1); \
     CREATE FUNCTION f14(m integer) RETURNS integer LANGUAGE sql \
     BEGIN ATOMIC SELECT m + count(*)::integer FROM (SELECT * FROM ta) d; END; \
     CREATE FUNCTION f15(m integer) RETURNS bigint LANGUAGE sql \
     RETURN (SELECT count + m FROM (SELECT count(*) FROM ta) d); \
     CREATE FUNCTION f16(count integer) RETURNS bigint LANGUAGE sql \
     RETURN (SELECT count FROM (SELECT count(*) FROM ta) d); \
     CREATE FUNCTION f17(m integer) RETURNS integer LANGUAGE sql \
     RETURN (SELECT d.n + m FROM (SELECT n FROM ta UNION ALL SELECT 5) d ORDER BY 1 LIMIT 1); \
     CREATE FUNCTION f18(m integer) RETURNS integer LANGUAGE sql \
     RETURN (SELECT column1 + m FROM (VALUES (3)) v); \
     CREATE FUNCTION f19(m integer) RETURNS integer LANGUAGE sql \
     RETURN (SELECT n + m FROM ta, LATERAL (SELECT ta.n * 3 AS z) l WHERE z = 30); \
     CREATE FUNCTION f20(z integer) RETURNS integer LANGUAGE sql \
     RETURN (SELECT n + z FROM ta, LATERAL (SELECT ta.n * 3 AS z) l WHERE id = 1); \
     CREATE FUNCTION f21(m text) RETURNS text LANGUAGE sql \
     RETURN (SELECT q.t || m FROM (SELECT tb.t FROM tb JOIN ta USING (id)) q);";

// A name a derived table's columns hold is the column, any other the parameter, as 18.6 reads and
// prints each.
#[cfg(feature = "standalone")]
#[test]
fn a_body_s_subquery_reads_a_derived_table_s_columns_before_the_parameters() {
    let mut w = Snail::open_writing(&written("derived-bodies", DERIVED)).unwrap();
    asked(&mut w, "INSERT INTO ta VALUES (1, 10), (2, 20)", &[]);
    asked(&mut w, "INSERT INTO tb VALUES (1, 'x')", &[]);
    for (call, want) in [
        ("f9(1)", "11"),
        ("f10(100)", "21"),
        ("f11(7)", "7"),
        ("f12(1)", "21"),
        ("f13(1)", "21"),
        ("f14(1)", "3"),
        ("f15(1)", "3"),
        ("f16(100)", "2"),
        ("f17(1)", "6"),
        ("f18(1)", "4"),
        ("f19(1)", "11"),
        ("f20(1000)", "40"),
        ("f21('!')", "x!"),
    ] {
        asked(&mut w, &format!("SELECT {call}"), &[want]);
    }
    for (f, body) in [
        ("f9", "RETURN (SELECT (d.n + f9.m) FROM (SELECT ta.n FROM ta) d LIMIT 1)"),
        (
            "f10",
            "RETURN (SELECT (d.n + 1) FROM (SELECT ta.n FROM ta ORDER BY ta.n DESC) d LIMIT 1)",
        ),
        (
            "f11",
            "RETURN (SELECT f11.n AS n FROM (SELECT ta.id AS k FROM ta) d WHERE (d.k = 2))",
        ),
        (
            "f13",
            "RETURN (SELECT (d.y + f13.m) FROM (SELECT ta.n FROM ta) d(y) ORDER BY d.y DESC \
             LIMIT 1)",
        ),
    ] {
        let printed = rows(&mut w, &format!("SELECT pg_get_functiondef('{f}'::regproc)"));
        let last = printed[0].lines().last().unwrap_or_default().to_string();
        assert_eq!(last, body, "{f}");
    }
}

const READING: &str = "CREATE SCHEMA fo; \
     CREATE TABLE fo.src (k integer NOT NULL, v integer, PRIMARY KEY (k)); \
     CREATE TABLE fo.none (k integer NOT NULL, v integer, PRIMARY KEY (k)); \
     CREATE TABLE fo.one (x integer PRIMARY KEY); \
     CREATE FUNCTION fo.fsi(integer) RETURNS integer LANGUAGE sql IMMUTABLE AS 'SELECT (SELECT 1/$1 FROM fo.src LIMIT 1)'; \
     CREATE FUNCTION fo.fsv(integer) RETURNS integer LANGUAGE sql VOLATILE AS 'SELECT (SELECT 1/$1 FROM fo.src LIMIT 1)'; \
     CREATE FUNCTION fo.fsn(integer) RETURNS integer LANGUAGE sql VOLATILE AS 'SELECT (SELECT 1/$1 FROM fo.none LIMIT 1)'; \
     CREATE FUNCTION fo.ff(integer) RETURNS integer LANGUAGE sql AS 'SELECT 1/$1 FROM fo.src LIMIT 1'; \
     CREATE FUNCTION fo.fv(x integer) RETURNS integer LANGUAGE sql RETURN (SELECT v FROM fo.src WHERE k = x); \
     CREATE FUNCTION fo.fmany() RETURNS integer LANGUAGE sql AS 'SELECT v FROM fo.src ORDER BY k DESC'; \
     CREATE FUNCTION fo.fnone() RETURNS integer LANGUAGE sql AS 'SELECT v FROM fo.none'; \
     CREATE FUNCTION fo.fsum(x integer) RETURNS bigint LANGUAGE sql STABLE RETURN (SELECT sum(v) FROM fo.src WHERE k <= x); \
     CREATE FUNCTION fo.fex(x integer) RETURNS boolean LANGUAGE sql RETURN EXISTS (SELECT 1 FROM fo.src WHERE k = x); \
     CREATE FUNCTION fo.fin(x integer) RETURNS boolean LANGUAGE sql RETURN x IN (SELECT k FROM fo.src); \
     CREATE FUNCTION fo.fstrict(x integer) RETURNS integer LANGUAGE sql STRICT AS 'SELECT v FROM fo.src WHERE k = $1'; \
     CREATE FUNCTION fo.fnamed(x integer, y integer DEFAULT 10) RETURNS bigint LANGUAGE sql RETURN (SELECT count(*) FROM fo.src WHERE v > y) + x; \
     CREATE FUNCTION fo.fbig() RETURNS bigint LANGUAGE sql AS 'SELECT v FROM fo.src'; \
     CREATE FUNCTION fo.fwhere(integer) RETURNS integer LANGUAGE sql AS 'SELECT 1 WHERE $1 > 0'; \
     CREATE FUNCTION fo.fcall(integer) RETURNS integer LANGUAGE sql AS 'SELECT fo.fv($1) + k FROM fo.src WHERE k = $1'; \
     CREATE FUNCTION fo.frec(integer) RETURNS integer LANGUAGE sql AS 'SELECT coalesce((SELECT 1 + fo.frec($1 - 1) WHERE $1 > 0), 0)'; \
     CREATE FUNCTION fo.fgrp() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM fo.src GROUP BY v > 15 ORDER BY 1 DESC'; \
     CREATE FUNCTION fo.fonestar() RETURNS integer LANGUAGE sql AS 'SELECT * FROM fo.one'; \
     CREATE FUNCTION fo.fthree() RETURNS integer LANGUAGE sql AS 'SELECT v FROM fo.src ORDER BY k DESC LIMIT 3'; \
     CREATE FUNCTION fo.fquote(t text) RETURNS bigint LANGUAGE sql RETURN (SELECT count(*) FROM fo.src WHERE t = 'it''s'); \
     CREATE FUNCTION fo.fwrap(x integer) RETURNS integer LANGUAGE sql RETURN fo.fv(x) + 1; \
     CREATE FUNCTION fo.fempty() RETURNS integer LANGUAGE sql AS 'SELECT 1 / count(*)::integer FROM fo.src';";

#[test]
#[cfg(feature = "standalone")]
fn a_body_reading_relations_is_called_as_its_statement_through_the_caller_s_snail() {
    // As 18.6 answered and refused each, in this order, over the same DDL and rows (2026-11-12).
    let path = written("reading-bodies", READING);
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO fo.src VALUES (1, 10), (2, 20), (3, 30), (4, 40)")
        .unwrap();
    // Refused in the function's first statement, which its CONTEXT names.
    let zero = |w: &mut Snail, sql: &str| {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        let f = sql.split_once("fo.").and_then(|(_, r)| r.split_once('(')).unwrap().0;
        let want = format!("division by zero\nCONTEXT:  SQL function \"{f}\" statement 1");
        assert_eq!((e.sqlstate(), e.to_string()), (Some("22012"), want), "{sql}");
    };
    asked(&mut w, "SELECT fo.fsi(1)", &["1"]);
    // An immutable call of constants is called as the statement is planned, over no row too.
    zero(&mut w, "SELECT fo.fsi(0)");
    zero(&mut w, "SELECT fo.fsi(0) FROM fo.none");
    asked(&mut w, "SELECT fo.fsi(k) FROM fo.src ORDER BY k", &["1", "0", "0", "0"]);
    asked(&mut w, "SELECT fo.fsv(0) FROM fo.none", &[]);
    zero(&mut w, "SELECT fo.fsv(0)");
    // Its statement is planned with the argument as a constant: folded over a table of no rows.
    zero(&mut w, "SELECT fo.fsn(0)");
    // A statement with a FROM gives its first row.
    asked(&mut w, "SELECT fo.ff(1), fo.ff(2)", &["1|0"]);
    asked(&mut w, "SELECT fo.ff(0) FROM fo.none", &[]);
    zero(&mut w, "SELECT fo.ff(k - 1) FROM fo.src ORDER BY k");
    asked(
        &mut w,
        "SELECT k, fo.fv(k) FROM fo.src ORDER BY k",
        &["1|10", "2|20", "3|30", "4|40"],
    );
    asked(&mut w, "SELECT fo.fv(9)", &["NULL"]);
    asked(&mut w, "SELECT fo.fmany(), fo.fnone()", &["40|NULL"]);
    asked(&mut w, "SELECT k FROM fo.src WHERE fo.fsum(k) > 30 ORDER BY k", &["3", "4"]);
    asked(
        &mut w,
        "SELECT fo.fex(2), fo.fex(9), fo.fin(3), fo.fin(NULL)",
        &["t|f|t|NULL"],
    );
    asked(&mut w, "SELECT fo.fstrict(NULL), fo.fstrict(2)", &["NULL|20"]);
    asked(&mut w, "SELECT fo.fnamed(1), fo.fnamed(y => 25, x => 0)", &["4|2"]);
    asked(
        &mut w,
        "SELECT fo.fbig(), fo.fwhere(1), fo.fwhere(0), fo.fonestar()",
        &["10|1|NULL|NULL"],
    );
    asked(&mut w, "SELECT fo.fcall(2), fo.fgrp()", &["22|3"]);
    // Its first row; a constant of a quoted argument.
    asked(
        &mut w,
        "SELECT fo.fthree(), fo.fquote('it''s'), fo.fquote('its')",
        &["40|4|0"],
    );
    // Through a function of the file whose body is inlined.
    asked(
        &mut w,
        "SELECT k, fo.fwrap(k) FROM fo.src ORDER BY k",
        &["1|11", "2|21", "3|31", "4|41"],
    );
    // A subquery's shape found over tables holding no rows calls no body; the statement on a thread
    // its host gave a stack of its own and said so, as warren-sling and the wrapper give theirs.
    let at = path.clone();
    std::thread::Builder::new()
        .stack_size(32 << 20)
        .spawn(move || {
            warren_snail::read::stack_given(32 << 20);
            let mut s = Snail::open(&at).unwrap();
            assert_eq!(
                question(&mut s, "SELECT (SELECT fo.fempty()), (SELECT fo.frec(8))").unwrap(),
                ["0|8"]
            );
        })
        .unwrap()
        .join()
        .unwrap();
    asked(
        &mut w,
        "SELECT k, fo.fsum(k) FROM fo.src ORDER BY fo.fsum(k) DESC",
        &["4|100", "3|60", "2|30", "1|10"],
    );
    asked(&mut w, "SELECT sum(fo.fv(k)) FROM fo.src", &["100"]);
    asked(
        &mut w,
        "SELECT k FROM fo.src GROUP BY k HAVING fo.fex(k + 1) ORDER BY k",
        &["1", "2", "3"],
    );
    asked(
        &mut w,
        "SELECT (SELECT fo.fv(2)), EXISTS (SELECT 1 FROM fo.src WHERE v = fo.fv(k))",
        &["20|t"],
    );
    asked(
        &mut w,
        "SELECT a.k FROM fo.src a JOIN fo.src b ON b.k = a.k + 1 AND fo.fex(b.k) ORDER BY 1",
        &["1", "2", "3"],
    );
    asked(&mut w, "VALUES (fo.fv(1)), (fo.fv(3))", &["10", "30"]);
    asked(
        &mut w,
        "UPDATE fo.src SET v = fo.fsum(1) + v WHERE k = 4 RETURNING v",
        &["50"],
    );
    asked(&mut w, "SELECT fo.fsum(4)", &["110"]);
    w.execute("INSERT INTO fo.none SELECT k, fo.fv(k) FROM fo.src WHERE k < 3")
        .unwrap();
    asked(&mut w, "SELECT * FROM fo.none ORDER BY k", &["1|10", "2|20"]);
    w.execute("DELETE FROM fo.none WHERE fo.fex(k + 1)").unwrap();
    asked(&mut w, "SELECT count(*) FROM fo.none", &["0"]);
    asked(
        &mut w,
        "UPDATE fo.src SET v = fo.fsum(1) WHERE k = 3 RETURNING v",
        &["10"],
    );
    w.execute("INSERT INTO fo.none VALUES (7, fo.fv(3))").unwrap();
    asked(&mut w, "SELECT * FROM fo.none", &["7|10"]);
    // A body calling itself through a subquery, each level a statement of its own: deep on a thread
    // its host gave a stack of its own and said so, shallow on one whose host said nothing; past
    // PostgreSQL's depth refused alike.
    std::thread::Builder::new()
        .stack_size(1 << 30)
        .spawn(move || {
            warren_snail::read::stack_given(1 << 30);
            let mut s = Snail::open(&path).unwrap();
            assert_eq!(question(&mut s, "SELECT fo.frec(1000)").unwrap(), ["1000"]);
        })
        .unwrap()
        .join()
        .unwrap();
    asked(&mut w, "SELECT fo.frec(3)", &["3"]);
    let e = w.execute("SELECT fo.frec(10000)").unwrap_err();
    assert_eq!(e.sqlstate(), Some("54001"), "{e}");
    // A body of other than one column is refused as the function is made, a star by the columns
    // of the relations it names.
    for body in ["SELECT k, v FROM fo.src", "SELECT * FROM fo.src", "SELECT s.* FROM fo.src s"] {
        let ddl = format!(
            "CREATE SCHEMA fo; CREATE TABLE fo.src (k integer NOT NULL, v integer, PRIMARY KEY (k)); \
             CREATE FUNCTION fo.e() RETURNS integer LANGUAGE sql AS '{body}';"
        );
        let e = Catalog::parse(&ddl).err().unwrap_or_else(|| panic!("{body} was taken"));
        assert_eq!(
            (e.sqlstate(), e.to_string().as_str()),
            (
                Some("42P13"),
                "return type mismatch in function declared to return integer\nDETAIL:  Final \
                 statement must return exactly one column.\nCONTEXT:  SQL function \"e\""
            ),
            "{body}"
        );
    }
}

#[test]
fn create_function_s_and_a_named_call_s_refusals_carry_postgresql_s_codes() {
    // As 18.6 refused each on 28818 (2026-11-12), its VERBOSITY verbose.
    for (ddl, code) in [
        ("c4.bad(integer) RETURNS integer LANGUAGE sql AS 'SELECT ''a''::text'", "42P13"),
        ("c4.unk(integer) RETURNS integer LANGUAGE sql AS 'SELECT ''5'''", "42P13"),
        ("c10.e1(a integer DEFAULT 1, b integer) RETURNS integer RETURN a", "42P13"),
        ("c10.e2(a integer, a integer) RETURNS integer RETURN a", "42P13"),
        ("c10.e4(a integer DEFAULT true) RETURNS integer RETURN a", "42804"),
        ("c10.e6(a integer DEFAULT (SELECT 1)) RETURNS integer RETURN a", "0A000"),
        ("c10.e8(a integer) RETURNS integer LANGUAGE plpgsql RETURN a", "42P13"),
        ("c10.e9(a integer) RETURNS integer LANGUAGE sql AS 'SELECT 1' RETURN a", "42P13"),
        ("c10.e10(a integer) RETURNS integer RETURN 'x'::text", "42P13"),
        ("c10.e12(a integer) RETURNS integer BEGIN ATOMIC END", "42P13"),
        ("c10.e14(a integer) RETURNS integer RETURN 'x'", "42P13"),
        ("c10.e23(a integer) RETURNS integer AS 'SELECT a + 1'", "42P13"),
    ] {
        let schema = ddl.split('.').next().unwrap();
        let ddl = format!("CREATE SCHEMA {schema}; CREATE FUNCTION {ddl};");
        let e = Catalog::parse(&ddl).err().unwrap_or_else(|| panic!("{ddl} was taken"));
        assert_eq!(e.sqlstate(), Some(code), "{ddl}: {e}");
    }
    let path = written(
        "named-codes",
        "CREATE SCHEMA c9; \
         CREATE FUNCTION c9.named(a integer, b integer DEFAULT 2) RETURNS integer RETURN a + b;",
    );
    let mut s = Snail::open(&path).unwrap();
    for sql in [
        "SELECT c9.named(a => 1, a => 2)",
        "SELECT c9.named(a => 1, 2)",
    ] {
        let e = s.ask(sql, None).unwrap_err();
        assert_eq!(e.sqlstate(), Some("42601"), "{sql}: {e}");
    }
}

#[test]
fn a_recursion_past_the_stack_is_refused_as_postgresql_refuses_it() {
    let ddl = "CREATE SCHEMA c4; \
         CREATE FUNCTION c4.self(integer) RETURNS integer LANGUAGE sql AS 'SELECT c4.self($1 + 1)'; \
         CREATE FUNCTION c4.down(integer) RETURNS integer LANGUAGE sql AS 'SELECT CASE WHEN $1 <= 0 THEN 0 ELSE 1 + c4.down($1 - 1) END';";
    let path = written("recursion", ddl);
    let too_deep = "stack depth limit exceeded\nHINT:  Increase the configuration parameter \
         \"max_stack_depth\" (currently 2048kB), after ensuring the platform's stack depth limit is \
         adequate.";
    // On a thread its host gave a stack of its own and said so, as PostgreSQL 18.6 answered and
    // refused each on 28818 (2026-11-12): 8422 levels answered, 8423 refused.
    let given = path.clone();
    std::thread::Builder::new()
        .stack_size(1 << 30)
        .spawn(move || {
            warren_snail::read::stack_given(1 << 30);
            let mut s = Snail::open(&given).unwrap();
            assert_eq!(
                question(&mut s, "SELECT c4.down(0), c4.down(1), c4.down(3)").unwrap(),
                ["0|1|3"]
            );
            assert_eq!(question(&mut s, "SELECT c4.down(8422)").unwrap(), ["8422"]);
            for sql in [
                "SELECT c4.down(8423)",
                "SELECT c4.down(10000)",
                "SELECT c4.self(1)",
            ] {
                let e = s.ask(sql, None).unwrap_err();
                assert_eq!(
                    (e.sqlstate(), e.to_string().as_str()),
                    (Some("54001"), too_deep),
                    "{sql}"
                );
            }
        })
        .unwrap()
        .join()
        .unwrap();
    // On a thread whose host said nothing, a mebibyte from the outermost call: refused sooner, in
    // the same words, never past the thread's stack; a release build answers 300 levels on it.
    let mut s = Snail::open(&path).unwrap();
    let held = if cfg!(debug_assertions) { 3 } else { 300 };
    let asked = format!("SELECT c4.down({held})");
    assert_eq!(question(&mut s, &asked).unwrap(), [held.to_string()]);
    let past = question(&mut s, "SELECT c4.down(8422)").unwrap_err();
    assert_eq!(past, too_deep);
}

#[test]
fn write_checks_its_rows_against_a_check_that_calls_the_file_s_function() {
    use warren_snail::values::Values;
    use warren_snail::write::Rows;
    let ddl = "CREATE SCHEMA c6; \
         CREATE FUNCTION c6.pos(integer) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT $1 > 0'; \
         CREATE TABLE c6.c (id integer PRIMARY KEY, v integer CHECK (c6.pos(v)));";
    let catalog = Catalog::parse(ddl).unwrap();
    let rows = |v: Option<i64>| Rows {
        columns: vec![Values::Int(vec![Some(1), Some(2)]), Values::Int(vec![Some(5), v])],
    };
    let taken = tmp("own-write-taken.snail");
    warren_snail::write::write(&taken, &catalog, &[("c6.c".into(), rows(None))]).unwrap();
    let mut s = Snail::open(&taken).unwrap();
    assert_eq!(question(&mut s, "SELECT * FROM c6.c ORDER BY id").unwrap(), ["1|5", "2|NULL"]);
    let refused = tmp("own-write-refused.snail");
    let e = warren_snail::write::write(&refused, &catalog, &[("c6.c".into(), rows(Some(-5)))])
        .expect_err("a row its CHECK refuses taken");
    assert!(
        e.to_string()
            .starts_with("new row for relation \"c\" violates check constraint \"c_v_check\""),
        "{e}"
    );
}

const PLACES: &str = "CREATE SCHEMA c6; \
     CREATE FUNCTION c6.plus(integer, integer) RETURNS integer LANGUAGE sql IMMUTABLE AS 'SELECT $1 + $2'; \
     CREATE FUNCTION c6.pos(integer) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT $1 > 0'; \
     CREATE TABLE c6.c (id integer PRIMARY KEY, v integer CHECK (c6.pos(v))); \
     CREATE TABLE c6.d (id integer PRIMARY KEY, v integer DEFAULT c6.plus(1, 2)); \
     CREATE TABLE c6.g (id integer PRIMARY KEY, v integer, x integer GENERATED ALWAYS AS (c6.plus(v, 1)) STORED); \
     CREATE VIEW c6.vw AS SELECT id, c6.plus(v, x) AS p FROM c6.g; \
     CREATE DOMAIN c6.posint AS integer CHECK (c6.pos(VALUE));";

#[cfg(feature = "standalone")]
#[test]
fn a_call_in_a_check_a_default_a_generated_column_a_view_and_a_domain() {
    let mut w = Snail::open_writing(&written("places", PLACES)).unwrap();
    rows(&mut w, "INSERT INTO c6.c VALUES (1, 5)");
    assert!(refused(&mut w, "INSERT INTO c6.c VALUES (2, -5)")
        .starts_with("new row for relation \"c\" violates check constraint \"c_v_check\""));
    rows(&mut w, "INSERT INTO c6.c VALUES (3, NULL)");
    asked(&mut w, "SELECT * FROM c6.c ORDER BY id", &["1|5", "3|NULL"]);
    rows(&mut w, "INSERT INTO c6.d (id) VALUES (1)");
    asked(&mut w, "SELECT * FROM c6.d", &["1|3"]);
    rows(&mut w, "INSERT INTO c6.g (id, v) VALUES (1, 5), (2, NULL)");
    rows(&mut w, "UPDATE c6.g SET v = 10 WHERE id = 1");
    asked(&mut w, "SELECT * FROM c6.g ORDER BY id", &["1|10|11", "2|NULL|NULL"]);
    asked(&mut w, "SELECT * FROM c6.vw ORDER BY id", &["1|21", "2|NULL"]);
    asked(
        &mut w,
        "SELECT pg_get_viewdef('c6.vw'::regclass)",
        &[" SELECT id,\n    c6.plus(v, x) AS p\n   FROM c6.g;"],
    );
    asked(
        &mut w,
        "SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid = 'c6.c'::regclass AND contype = 'c'",
        &["CHECK (c6.pos(v))"],
    );
    asked(
        &mut w,
        "SELECT pg_get_expr(adbin, adrelid) FROM pg_attrdef WHERE adrelid = 'c6.d'::regclass",
        &["c6.plus(1, 2)"],
    );
    asked(&mut w, "SELECT 5::c6.posint", &["5"]);
    assert!(refused(&mut w, "SELECT (-5)::c6.posint")
        .starts_with("value for domain c6.posint violates check constraint \"posint_check\""));
}

const READ_IN_PLACES: &str = "CREATE SCHEMA fo; \
     CREATE TABLE fo.src (k integer PRIMARY KEY, v integer); \
     CREATE FUNCTION fo.fex(integer) RETURNS boolean LANGUAGE sql AS 'SELECT EXISTS (SELECT 1 FROM fo.src WHERE k = $1)'; \
     CREATE FUNCTION fo.fv(integer) RETURNS integer LANGUAGE sql AS 'SELECT v FROM fo.src WHERE k = $1'; \
     CREATE TABLE fo.c (id integer PRIMARY KEY, r integer CHECK (fo.fex(r))); \
     CREATE TABLE fo.d (id integer PRIMARY KEY, w integer DEFAULT fo.fv(3)); \
     CREATE DOMAIN fo.known AS integer CHECK (fo.fex(VALUE)); \
     CREATE TABLE fo.h (id integer PRIMARY KEY, r fo.known);";

#[cfg(feature = "standalone")]
#[test]
fn a_body_reading_relations_is_called_in_a_check_a_default_and_a_domain() {
    // As 18.6 answered and refused each, in this order, over the same DDL (2026-11-13).
    let mut w = Snail::open_writing(&written("read-in-places", READ_IN_PLACES)).unwrap();
    rows(&mut w, "INSERT INTO fo.src VALUES (1, 10), (2, 20), (3, 30), (4, 40)");
    let check = |w: &mut Snail, sql: &str, failing: &str| {
        assert_eq!(
            refused(w, sql),
            format!(
                "new row for relation \"c\" violates check constraint \"c_r_check\"\nDETAIL:  Failing row \
                 contains {failing}."
            ),
            "{sql}"
        );
    };
    rows(&mut w, "INSERT INTO fo.c VALUES (1, 2)");
    check(&mut w, "INSERT INTO fo.c VALUES (2, 9)", "(2, 9)");
    check(&mut w, "INSERT INTO fo.c VALUES (3, NULL)", "(3, null)");
    rows(&mut w, "UPDATE fo.c SET r = 4 WHERE id = 1");
    check(&mut w, "UPDATE fo.c SET r = 5 WHERE id = 1", "(1, 5)");
    rows(&mut w, "INSERT INTO fo.c SELECT k + 10, k FROM fo.src WHERE k > 2");
    asked(&mut w, "SELECT * FROM fo.c ORDER BY id", &["1|4", "13|3", "14|4"]);
    // In a transaction, the rows it wrote before.
    rows(&mut w, "BEGIN");
    rows(&mut w, "INSERT INTO fo.src VALUES (9, 90)");
    rows(&mut w, "INSERT INTO fo.c VALUES (5, 9)");
    rows(&mut w, "INSERT INTO fo.d (id) VALUES (5)");
    rows(&mut w, "UPDATE fo.src SET v = 33 WHERE k = 3");
    rows(&mut w, "INSERT INTO fo.d (id) VALUES (6)");
    rows(&mut w, "COMMIT");
    asked(&mut w, "SELECT * FROM fo.c ORDER BY id", &["1|4", "5|9", "13|3", "14|4"]);
    rows(&mut w, "INSERT INTO fo.d (id) VALUES (1)");
    rows(&mut w, "INSERT INTO fo.d VALUES (2, DEFAULT)");
    rows(&mut w, "INSERT INTO fo.d (id) SELECT k + 10 FROM fo.src WHERE k < 3");
    rows(&mut w, "UPDATE fo.src SET v = 31 WHERE k = 3");
    rows(&mut w, "UPDATE fo.d SET w = DEFAULT WHERE id = 2");
    asked(
        &mut w,
        "SELECT * FROM fo.d ORDER BY id",
        &["1|33", "2|31", "5|30", "6|33", "11|33", "12|33"],
    );
    rows(&mut w, "INSERT INTO fo.h VALUES (1, 3)");
    assert_eq!(
        refused(&mut w, "INSERT INTO fo.h VALUES (2, 7)"),
        "value for domain fo.known violates check constraint \"known_check\""
    );
    asked(&mut w, "SELECT * FROM fo.h ORDER BY id", &["1|3"]);
}

const READ_WRITTEN: &str = "CREATE SCHEMA fs; \
     CREATE TABLE fs.e (id integer PRIMARY KEY, n bigint DEFAULT 0); \
     CREATE TABLE fs.s (id integer PRIMARY KEY, n bigint DEFAULT 0); \
     CREATE TABLE fs.w (id integer PRIMARY KEY, n bigint DEFAULT 0); \
     CREATE TABLE fs.g (id integer PRIMARY KEY, x integer); \
     CREATE FUNCTION fs.fcount() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM fs.e'; \
     CREATE FUNCTION fs.scount() RETURNS bigint LANGUAGE sql STABLE AS 'SELECT count(*) FROM fs.s'; \
     CREATE FUNCTION fs.wcount() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM fs.w'; \
     CREATE FUNCTION fs.wwrap() RETURNS bigint LANGUAGE sql STABLE AS 'SELECT fs.wcount()'; \
     CREATE FUNCTION fs.gmax() RETURNS integer LANGUAGE sql AS 'SELECT coalesce(max(id), 0) FROM fs.g'; \
     ALTER TABLE fs.e ALTER COLUMN n SET DEFAULT fs.fcount(); \
     ALTER TABLE fs.s ALTER COLUMN n SET DEFAULT fs.scount(); \
     ALTER TABLE fs.w ALTER COLUMN n SET DEFAULT fs.wwrap(); \
     ALTER TABLE fs.g ADD CONSTRAINT g_x CHECK (x > fs.gmax() - 100);";

#[cfg(feature = "standalone")]
#[test]
fn a_volatile_body_reading_the_table_its_write_writes_is_called_for_one_row() {
    // As 18.6 answered each statement the snail takes, over the same DDL (2026-11-13). A STABLE
    // body reads the statement's snapshot, and is called for any number of rows.
    let mut w = Snail::open_writing(&written("read-written", READ_WRITTEN)).unwrap();
    rows(&mut w, "INSERT INTO fs.e (id) VALUES (1)");
    rows(&mut w, "INSERT INTO fs.e (id) VALUES (2)");
    asked(&mut w, "SELECT * FROM fs.e ORDER BY id", &["1|0", "2|1"]);
    rows(&mut w, "INSERT INTO fs.s (id) VALUES (1)");
    rows(&mut w, "INSERT INTO fs.s (id) VALUES (2), (3)");
    rows(&mut w, "INSERT INTO fs.s (id) SELECT g FROM generate_series(4, 5) g");
    asked(&mut w, "SELECT * FROM fs.s ORDER BY id", &["1|0", "2|1", "3|1", "4|3", "5|3"]);
    rows(&mut w, "INSERT INTO fs.g VALUES (1, 0)");
    rows(&mut w, "INSERT INTO fs.g VALUES (200, 0)");
    rows(&mut w, "UPDATE fs.g SET x = 150 WHERE id = 1");
    asked(&mut w, "SELECT * FROM fs.g ORDER BY id", &["1|150", "200|0"]);
    // 18.6 gives each row the rows the statement wrote before it: fs.e's (3, 2), (4, 3), fs.w's
    // (1, 0), (2, 1), (3, 2), through a STABLE body calling a VOLATILE one.
    let why = |g: &str, t: &str| {
        format!(
            "{g} reads {t}, which the statement writes: a VOLATILE function's statement in a \
             CHECK, a domain or a DEFAULT sees the rows written before its own, and is called only \
             where the statement writes one row"
        )
    };
    assert_eq!(refused(&mut w, "INSERT INTO fs.e (id) VALUES (3), (4)"), why("fs.fcount", "fs.e"));
    assert_eq!(
        refused(&mut w, "INSERT INTO fs.w (id) VALUES (1), (2), (3)"),
        why("fs.wwrap", "fs.w")
    );
    assert_eq!(
        refused(&mut w, "INSERT INTO fs.g VALUES (2, 0), (3, 0)"),
        why("fs.gmax", "fs.g")
    );
    assert_eq!(refused(&mut w, "UPDATE fs.g SET x = 1"), why("fs.gmax", "fs.g"));
}

#[cfg(feature = "standalone")]
#[test]
fn a_function_a_session_creates_is_called_in_the_next_statement() {
    let mut w = Snail::open_writing(&written("session", "CREATE SCHEMA c9;")).unwrap();
    rows(
        &mut w,
        "CREATE FUNCTION c9.twice(integer) RETURNS integer LANGUAGE sql IMMUTABLE AS 'SELECT $1 * 2'",
    );
    asked(&mut w, "SELECT c9.twice(21)", &["42"]);
    assert_eq!(
        unplaced(&refused(&mut w, "CREATE FUNCTION c9.bad(integer) RETURNS integer LANGUAGE sql AS 'SELECT y'")),
        "column \"y\" does not exist"
    );
}

const REPLACED: &str = "CREATE SCHEMA rp; \
     CREATE TABLE rp.t (id integer PRIMARY KEY, v integer); \
     CREATE FUNCTION rp.r(a integer) RETURNS integer LANGUAGE sql RETURN a + 1; \
     CREATE FUNCTION rp.f(a integer) RETURNS integer LANGUAGE sql AS 'SELECT a + 1'; \
     CREATE FUNCTION rp.d(a integer, b integer DEFAULT 1) RETURNS integer LANGUAGE sql RETURN a + b; \
     CREATE FUNCTION rp.u(integer) RETURNS integer LANGUAGE sql RETURN $1; \
     CREATE VIEW rp.vf AS SELECT rp.r(id) AS x FROM rp.t; \
     CREATE TABLE rp.td (k integer DEFAULT rp.r(100), CHECK (rp.r(k) > 0)); \
     CREATE FUNCTION rp.body2(a integer) RETURNS integer LANGUAGE sql BEGIN ATOMIC SELECT rp.r(a) * 10; END; \
     CREATE FUNCTION rp.body3(a integer) RETURNS integer LANGUAGE sql AS 'SELECT rp.r(a) * 100';";

#[cfg(feature = "standalone")]
#[test]
fn create_or_replace_function_gives_every_caller_the_new_body() {
    // As 18.6 answered each in turn on 28818 (2026-11-22, `tmp/plpgsql26/p4.sql`).
    let path = written("replaced", REPLACED);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "INSERT INTO rp.t VALUES (1, 10), (2, 20)");
    rows(&mut w, "SET search_path = rp");
    let oid = rows(&mut w, "SELECT 'r(integer)'::regprocedure::oid");
    asked(&mut w, "SELECT x FROM vf ORDER BY x", &["2", "3"]);
    rows(&mut w, "INSERT INTO td DEFAULT VALUES");
    asked(&mut w, "SELECT body2(1), body3(1)", &["20|200"]);
    rows(&mut w, "CREATE OR REPLACE FUNCTION r(a integer) RETURNS integer LANGUAGE sql RETURN a - 1000");
    asked(&mut w, "SELECT x FROM vf ORDER BY x", &["-999", "-998"]);
    let e = refused(&mut w, "INSERT INTO td DEFAULT VALUES");
    assert!(
        e.starts_with("new row for relation \"td\" violates check constraint \"td_k_check\"")
            && e.contains("Failing row contains (-900)."),
        "{e}"
    );
    asked(&mut w, "SELECT k FROM td", &["101"]);
    let e = refused(&mut w, "INSERT INTO td VALUES (5)");
    assert!(e.contains("Failing row contains (5)."), "{e}");
    asked(&mut w, "SELECT body2(1), body3(1)", &["-9990|-99900"]);
    rows(
        &mut w,
        "CREATE OR REPLACE FUNCTION r(a integer) RETURNS integer LANGUAGE sql IMMUTABLE STRICT AS 'SELECT a - 1000'",
    );
    asked(
        &mut w,
        "SELECT provolatile, proisstrict, prosrc FROM pg_proc WHERE proname = 'r'",
        &["i|t|SELECT a - 1000"],
    );
    asked(&mut w, "SELECT r(NULL) IS NULL, r(1)", &["t|-999"]);
    rows(&mut w, "BEGIN");
    rows(&mut w, "CREATE OR REPLACE FUNCTION r(a integer) RETURNS integer LANGUAGE sql RETURN 7");
    asked(&mut w, "SELECT r(1)", &["7"]);
    rows(&mut w, "ROLLBACK");
    asked(&mut w, "SELECT r(1)", &["-999"]);
    rows(
        &mut w,
        "CREATE OR REPLACE FUNCTION d(a integer DEFAULT 5, b integer DEFAULT 3) RETURNS integer LANGUAGE sql RETURN a + b",
    );
    asked(&mut w, "SELECT d(), d(1), d(1, 1)", &["8|4|2"]);
    rows(&mut w, "CREATE OR REPLACE FUNCTION u(z integer) RETURNS integer LANGUAGE sql RETURN z * 2");
    asked(&mut w, "SELECT u(4), u(z => 5)", &["8|10"]);
    // The function replaced keeps its OID.
    assert_eq!(rows(&mut w, "SELECT 'r(integer)'::regprocedure::oid"), oid);
    drop(w);
    let mut s = Snail::open(&path).unwrap();
    assert_eq!(
        question(&mut s, "SELECT rp.r(1), rp.f(1), rp.d(), rp.u(4)").unwrap(),
        ["-999|2|8|8"]
    );
}

#[cfg(feature = "standalone")]
#[test]
fn create_or_replace_function_refuses_what_a_caller_reads_in_postgresql_s_words() {
    // As 18.6 refused each, in turn, after the statements before them (2026-11-22,
    // `tmp/plpgsql26/p4.sql`, VERBOSITY verbose): its DEFAULTs read first, then a body in SQL's own
    // words, then the function it replaces, then a quoted body, then the body's type.
    let mut w = Snail::open_writing(&written("replace-refused", REPLACED)).unwrap();
    rows(&mut w, "SET search_path = rp");
    let hint = |f: &str| format!("\nHINT:  Use DROP FUNCTION {f} first.");
    for (sql, code, words) in [
        ("CREATE OR REPLACE FUNCTION r(a integer) RETURNS bigint LANGUAGE sql RETURN a + 2", "42P13", format!("cannot change return type of existing function{}", hint("r(integer)"))),
        ("CREATE OR REPLACE FUNCTION r(b integer) RETURNS integer LANGUAGE sql RETURN b + 2", "42P13", format!("cannot change name of input parameter \"a\"{}", hint("r(integer)"))),
        ("CREATE OR REPLACE FUNCTION r(integer) RETURNS integer LANGUAGE sql RETURN $1 + 3", "42P13", format!("cannot change name of input parameter \"a\"{}", hint("r(integer)"))),
        ("CREATE OR REPLACE FUNCTION d(a integer, b integer) RETURNS integer LANGUAGE sql RETURN a + b", "42P13", format!("cannot remove parameter defaults from existing function{}", hint("d(integer,integer)"))),
        ("CREATE FUNCTION r(a integer) RETURNS integer LANGUAGE sql RETURN a", "42723", "function \"r\" already exists with same argument types".into()),
        ("CREATE OR REPLACE FUNCTION f(a integer) RETURNS bigint LANGUAGE sql AS 'SELECT nosuch'", "42P13", format!("cannot change return type of existing function{}", hint("f(integer)"))),
        ("CREATE OR REPLACE FUNCTION f(b integer) RETURNS integer LANGUAGE sql AS 'SELECT nosuch'", "42P13", format!("cannot change name of input parameter \"a\"{}", hint("f(integer)"))),
        ("CREATE OR REPLACE FUNCTION f(a integer) RETURNS integer LANGUAGE sql AS 'SELECT ''x''::text'", "42P13", "return type mismatch in function declared to return integer\nDETAIL:  Actual return type is text.\nCONTEXT:  SQL function \"f\"".into()),
        ("CREATE OR REPLACE FUNCTION r(a integer) RETURNS bigint LANGUAGE sql RETURN nosuch", "42703", "column \"nosuch\" does not exist".into()),
        ("CREATE OR REPLACE FUNCTION r(b integer) RETURNS integer LANGUAGE sql RETURN 'x'::text", "42P13", format!("cannot change name of input parameter \"a\"{}", hint("r(integer)"))),
        ("CREATE OR REPLACE FUNCTION r(b integer DEFAULT 'x') RETURNS integer LANGUAGE sql RETURN 1", "22P02", "invalid input syntax for type integer: \"x\"".into()),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), unplaced(&e.to_string())), (Some(code), words), "{sql}");
    }
    rows(&mut w, "RESET search_path");
    assert_eq!(
        refused(&mut w, "CREATE OR REPLACE FUNCTION rp.r(a integer) RETURNS text LANGUAGE sql RETURN a::text"),
        format!("cannot change return type of existing function{}", hint("rp.r(integer)"))
    );
    asked(&mut w, "SELECT rp.r(1), rp.f(1), rp.d(1), rp.u(4)", &["2|2|2|4"]);
    // A file's own DDL refused alike, and one replacing taken.
    let ddl = format!(
        "{REPLACED} CREATE OR REPLACE FUNCTION rp.r(a integer) RETURNS bigint LANGUAGE sql RETURN a;"
    );
    let e = Catalog::parse(&ddl).unwrap_err().to_string();
    let words = format!("cannot change return type of existing function{}", hint("rp.r(integer)"));
    assert!(e.contains(&words), "{e}");
    let ddl = format!(
        "{REPLACED} CREATE OR REPLACE FUNCTION rp.r(a integer) RETURNS integer LANGUAGE sql RETURN a - 1000;"
    );
    let path = tmp("own-replaced-written.snail");
    let catalog = Catalog::parse(&ddl).unwrap();
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    let mut s = Snail::open(&path).unwrap();
    assert_eq!(question(&mut s, "SELECT rp.r(1), rp.body2(1), rp.body3(1)").unwrap(), ["-999|-9990|-99900"]);
}

#[cfg(feature = "standalone")]
#[test]
fn a_function_of_the_file_s_in_from_is_a_relation_of_one_row() {
    // As 18.6 answered each on 28818 (2026-11-22, `tmp/plpgsql26/p6.sql`).
    let path = written(
        "in-from",
        "CREATE SCHEMA fr; \
         CREATE TABLE fr.t (id integer PRIMARY KEY, v integer); \
         CREATE FUNCTION fr.r(a integer) RETURNS integer LANGUAGE sql RETURN a + 1; \
         CREATE FUNCTION fr.s(a integer) RETURNS integer LANGUAGE sql STRICT AS 'SELECT a * 2'; \
         CREATE FUNCTION fr.cnt() RETURNS bigint LANGUAGE sql STABLE AS 'SELECT count(*) FROM fr.t'; \
         CREATE FUNCTION fr.tx(a integer) RETURNS text LANGUAGE sql RETURN 'n' || a;",
    );
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "INSERT INTO fr.t VALUES (1, 10), (2, 20), (3, 30)");
    let cases: &[(&str, &[&str])] = &[
        ("SELECT * FROM fr.r(1)", &["2"]),
        ("SELECT x FROM fr.r(1) AS x", &["2"]),
        ("SELECT * FROM fr.r(1) AS x", &["2"]),
        ("SELECT c FROM fr.r(1) AS x(c)", &["2"]),
        ("SELECT x.* FROM fr.r(1) x", &["2"]),
        ("SELECT * FROM fr.r(1) WITH ORDINALITY", &["2|1"]),
        ("SELECT * FROM fr.r(1) WITH ORDINALITY AS o(a, n)", &["2|1"]),
        ("SELECT * FROM fr.s(NULL)", &["NULL"]),
        ("SELECT count(*) FROM fr.s(NULL)", &["1"]),
        ("SELECT * FROM fr.cnt()", &["3"]),
        ("SELECT t.id, z FROM fr.t, fr.r(t.id) AS z ORDER BY t.id", &["1|2", "2|3", "3|4"]),
        ("SELECT t.id, z.* FROM fr.t CROSS JOIN LATERAL fr.tx(t.v) AS z ORDER BY t.id", &["1|n10", "2|n20", "3|n30"]),
        ("SELECT * FROM fr.t JOIN fr.r(1) AS k ON k = t.id", &["2|20|2"]),
        ("SELECT * FROM ROWS FROM (fr.r(1), fr.tx(5))", &["2|n5"]),
        ("SELECT r FROM fr.r(1)", &["2"]),
        ("SELECT pg_typeof(r) FROM fr.r(1)", &["integer"]),
    ];
    for (sql, want) in cases {
        asked(&mut w, sql, want);
    }
    for (sql, code, words) in [
        ("SELECT * FROM fr.r(1), fr.r(2)", "42712", "table name \"r\" specified more than once"),
        ("SELECT * FROM fr.r('x')", "22P02", "invalid input syntax for type integer: \"x\""),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), e.to_string().as_str()), (Some(code), words), "{sql}");
    }
}

const OUTS: &str = "CREATE SCHEMA ou; \
     CREATE TABLE ou.t (id integer PRIMARY KEY, v integer); \
     CREATE FUNCTION ou.o(a integer, OUT b integer, OUT c text) LANGUAGE sql AS 'SELECT a + 1, ''c'' || a'; \
     CREATE FUNCTION ou.o1(a integer, OUT b integer) LANGUAGE sql AS 'SELECT a + 1'; \
     CREATE FUNCTION ou.o2(INOUT a integer, OUT c text) LANGUAGE sql AS 'SELECT a * 3, ''z'''; \
     CREATE FUNCTION ou.o3(a integer, OUT a integer) LANGUAGE sql AS 'SELECT a * 5'; \
     CREATE FUNCTION ou.ot(k integer, OUT id integer, OUT v integer) LANGUAGE sql STABLE AS 'SELECT id, v FROM ou.t WHERE id = k'; \
     CREATE FUNCTION ou.e7(a integer, OUT b integer, OUT c text) LANGUAGE sql AS 'SELECT 1, 2'; \
     CREATE FUNCTION ou.e11(a integer, OUT b integer, OUT c text) LANGUAGE sql BEGIN ATOMIC SELECT a, 'x'; END;";

#[cfg(feature = "standalone")]
#[test]
fn out_parameters_make_a_function_s_result_a_record_of_them() {
    // As 18.6 answered each on 28818 (2026-11-22, `tmp/plpgsql26/p8.sql`).
    let mut w = Snail::open_writing(&written("outs", OUTS)).unwrap();
    rows(&mut w, "INSERT INTO ou.t VALUES (1, 10), (2, 20)");
    let cases: &[(&str, &[&str])] = &[
        ("SELECT ou.o(1)", &["(2,c1)"]),
        ("SELECT * FROM ou.o(1)", &["2|c1"]),
        ("SELECT (ou.o(1)).c", &["c1"]),
        ("SELECT (ou.o(1)).*", &["2|c1"]),
        ("SELECT ou.o1(1), pg_typeof(ou.o1(1))", &["2|integer"]),
        ("SELECT b FROM ou.o1(1)", &["2"]),
        ("SELECT b FROM ou.o1(1) AS x", &["2"]),
        ("SELECT * FROM ou.o2(2)", &["6|z"]),
        ("SELECT ou.o2(2)", &["(6,z)"]),
        ("SELECT ou.o3(2)", &["10"]),
        ("SELECT ou.ot(2), ou.ot(9)", &["(2,20)|NULL"]),
        ("SELECT * FROM ou.ot(2)", &["2|20"]),
        ("SELECT * FROM ou.ot(9)", &["NULL|NULL"]),
        ("SELECT t.id, x.* FROM ou.t, ou.o(t.id) AS x ORDER BY t.id", &["1|2|c1", "2|3|c2"]),
        ("SELECT x FROM ou.o(1) AS x", &["(2,c1)"]),
        ("SELECT x.b FROM ou.o(1) AS x", &["2"]),
        ("SELECT p, q FROM ou.o(1) AS x(p, q)", &["2|c1"]),
        ("SELECT ou.o(NULL)", &["(,)"]),
        ("SELECT (ou.o(1)).b + 1", &["3"]),
        ("SELECT ou.o(a => 4)", &["(5,c4)"]),
        ("SELECT pg_typeof(ou.o(1))", &["record"]),
        ("SELECT ou.e7(1), ou.e11(3), (ou.e11(3)).c", &["(1,2)|(3,x)|x"]),
        (
            "SELECT proname, proargtypes, proallargtypes, proargmodes, proargnames, prorettype::regtype, pronargs \
             FROM pg_proc WHERE proname IN ('o', 'o1', 'o2', 'o3') ORDER BY proname",
            &[
                "o|23|{23,23,25}|{i,o,o}|{a,b,c}|record|1",
                "o1|23|{23,23}|{i,o}|{a,b}|integer|1",
                "o2|23|{23,25}|{b,o}|{a,c}|record|1",
                "o3|23|{23,23}|{i,o}|{a,a}|integer|1",
            ],
        ),
        (
            "SELECT pg_get_function_arguments('ou.o'::regproc), pg_get_function_result('ou.o'::regproc), \
             pg_get_function_arguments('ou.o2'::regproc), pg_get_function_result('ou.o1'::regproc)",
            &["a integer, OUT b integer, OUT c text|record|INOUT a integer, OUT c text|integer"],
        ),
        (
            "SELECT pg_get_functiondef('ou.o'::regproc)",
            &["CREATE OR REPLACE FUNCTION ou.o(a integer, OUT b integer, OUT c text)\n RETURNS record\n LANGUAGE sql\nAS $function$SELECT a + 1, 'c' || a$function$\n"],
        ),
        (
            "SELECT pg_get_functiondef('ou.e11'::regproc)",
            &["CREATE OR REPLACE FUNCTION ou.e11(a integer, OUT b integer, OUT c text)\n RETURNS record\n LANGUAGE sql\nBEGIN ATOMIC\n SELECT a AS a,\n     'x'::text;\nEND\n"],
        ),
    ];
    for (sql, want) in cases {
        asked(&mut w, sql, want);
    }
    assert_eq!(
        refused(&mut w, "CREATE OR REPLACE FUNCTION ou.o(a integer, OUT b integer, OUT d text) LANGUAGE sql AS 'SELECT a + 1, ''c'' || a'"),
        "cannot change return type of existing function\nDETAIL:  Row type defined by OUT parameters \
         is different.\nHINT:  Use DROP FUNCTION ou.o(integer) first."
    );
    rows(&mut w, "CREATE OR REPLACE FUNCTION ou.o(a integer, OUT b integer, OUT c text) LANGUAGE sql AS 'SELECT a + 2, ''d'' || a'");
    asked(&mut w, "SELECT ou.o(1)", &["(3,d1)"]);
}

#[test]
fn out_parameters_are_refused_where_postgresql_refuses_them_when_the_function_is_made() {
    // As 18.6 refused each on 28818 (2026-11-22, `tmp/plpgsql26/p7.sql`, VERBOSITY verbose).
    for (f, code, why) in [
        ("e1(a integer, OUT b integer, OUT c text) RETURNS integer LANGUAGE sql AS 'SELECT 1, ''x'''", "42P13", "function result type must be record because of OUT parameters"),
        ("e2(a integer, OUT b integer) RETURNS text LANGUAGE sql AS 'SELECT 1'", "42P13", "function result type must be integer because of OUT parameters"),
        ("e3(a integer, OUT b integer DEFAULT 1) LANGUAGE sql AS 'SELECT 1'", "42P13", "only input parameters can have default values"),
        ("e4(a integer, OUT b integer, OUT b text) LANGUAGE sql AS 'SELECT 1, ''x'''", "42P13", "parameter name \"b\" used more than once"),
        ("e5(a integer, OUT b integer, OUT c text) LANGUAGE sql AS 'SELECT 1'", "42P13", "return type mismatch in function declared to return record\nDETAIL:  Final statement returns too few columns."),
        ("e6(a integer, OUT b integer, OUT c text) LANGUAGE sql AS 'SELECT 1, 2, 3'", "42P13", "return type mismatch in function declared to return record\nDETAIL:  Final statement returns too many columns."),
        ("e8(a integer, OUT b integer, OUT c text) LANGUAGE sql AS 'SELECT ''x'', ''y'''", "42P13", "return type mismatch in function declared to return record\nDETAIL:  Final statement returns text instead of integer at column 1."),
        ("e9(a integer DEFAULT 1, OUT b integer, c integer) LANGUAGE sql AS 'SELECT 1'", "42P13", "input parameters after one with a default value must also have defaults"),
        ("e10(OUT b integer, OUT c text) RETURNS record LANGUAGE sql RETURN 1", "42P13", "return type mismatch in function declared to return record\nDETAIL:  Final statement returns too few columns."),
    ] {
        let ddl = format!("CREATE SCHEMA ou; CREATE FUNCTION ou.{f};");
        let e = Catalog::parse(&ddl).err().unwrap_or_else(|| panic!("{ddl} was taken"));
        assert!(e.to_string().contains(why), "{f}: {e}");
        assert_eq!(e.sqlstate(), Some(code), "{f}: {e}");
    }
}

const SETS: &str = "CREATE SCHEMA st; \
     CREATE TABLE st.t (id integer PRIMARY KEY, v integer); \
     CREATE FUNCTION st.tt(lo integer) RETURNS TABLE (id integer, v integer) LANGUAGE sql STABLE AS 'SELECT id, v FROM st.t WHERE id >= lo ORDER BY id'; \
     CREATE FUNCTION st.so(n integer) RETURNS SETOF integer LANGUAGE sql AS 'SELECT generate_series(1, n)'; \
     CREATE FUNCTION st.sr(OUT a integer, OUT b integer) RETURNS SETOF record LANGUAGE sql AS 'VALUES (1, 2), (3, 4)'; \
     CREATE FUNCTION st.t1(k integer) RETURNS TABLE (w integer) LANGUAGE sql AS 'SELECT v * k FROM st.t ORDER BY id'; \
     CREATE FUNCTION st.ss(n integer) RETURNS SETOF integer LANGUAGE sql STRICT AS 'SELECT generate_series(1, n)';";

#[cfg(feature = "standalone")]
#[test]
fn a_function_returning_setof_or_table_gives_its_question_s_every_row() {
    // As 18.6 answered each on 28818 (2026-11-22, `tmp/plpgsql26/p9.sql`).
    let mut w = Snail::open_writing(&written("sets", SETS)).unwrap();
    rows(&mut w, "INSERT INTO st.t VALUES (1, 10), (2, 20), (3, 30), (4, 40)");
    let cases: &[(&str, &[&str])] = &[
        ("SELECT * FROM st.tt(3)", &["3|30", "4|40"]),
        ("SELECT st.tt(3)", &["(3,30)", "(4,40)"]),
        ("SELECT (st.tt(3)).v", &["30", "40"]),
        ("SELECT count(*) FROM st.tt(1)", &["4"]),
        ("SELECT st.so(3)", &["1", "2", "3"]),
        ("SELECT * FROM st.so(3) AS s(x)", &["1", "2", "3"]),
        ("SELECT x FROM st.so(2) AS x", &["1", "2"]),
        ("SELECT st.so(2), st.so(3)", &["1|1", "2|2", "NULL|3"]),
        ("SELECT * FROM st.sr()", &["1|2", "3|4"]),
        ("SELECT * FROM st.t1(10)", &["100", "200", "300", "400"]),
        ("SELECT w FROM st.t1(10) AS z", &["100", "200", "300", "400"]),
        ("SELECT * FROM st.ss(NULL)", &[]),
        ("SELECT count(*) FROM st.ss(NULL)", &["0"]),
        ("SELECT t.id, s FROM st.t, st.so(t.id) AS s WHERE t.id < 3 ORDER BY t.id, s", &["1|1", "2|1", "2|2"]),
        ("SELECT * FROM st.so(3) WITH ORDINALITY", &["1|1", "2|2", "3|3"]),
        (
            "SELECT proname, proretset, prorows, proargmodes, proargnames FROM pg_proc \
             WHERE proname IN ('tt', 'so', 'sr', 't1') ORDER BY proname",
            &["so|t|1000|NULL|{n}", "sr|t|1000|{o,o}|{a,b}", "t1|t|1000|{i,t}|{k,w}", "tt|t|1000|{i,t,t}|{lo,id,v}"],
        ),
        (
            "SELECT pg_get_function_result('st.tt'::regproc), pg_get_function_result('st.so'::regproc), \
             pg_get_function_result('st.sr'::regproc), pg_get_function_arguments('st.tt'::regproc)",
            &["TABLE(id integer, v integer)|SETOF integer|SETOF record|lo integer"],
        ),
    ];
    for (sql, want) in cases {
        asked(&mut w, sql, want);
    }
    let e = w
        .execute("CREATE FUNCTION st.e(OUT a integer) RETURNS TABLE (b integer) LANGUAGE sql AS 'SELECT 1'")
        .unwrap_err();
    assert_eq!(
        (e.sqlstate(), e.to_string().as_str()),
        (Some("42601"), "OUT and INOUT arguments aren't allowed in TABLE functions")
    );
    assert_eq!(
        refused(&mut w, "CREATE OR REPLACE FUNCTION st.so(n integer) RETURNS integer LANGUAGE sql AS 'SELECT n'"),
        "cannot change return type of existing function\nHINT:  Use DROP FUNCTION st.so(integer) first."
    );
}

#[cfg(feature = "standalone")]
#[test]
fn a_function_whose_body_is_a_set_operation_is_made_and_called_as_18_6_makes_and_calls_it() {
    // As 18.6 answered each on 28818 (2026-12-08, `tmp/p33z/r545s.sql`, `r545x.sql`).
    let ddl = "CREATE SCHEMA sa; CREATE TABLE sa.ru (k integer, v integer); \
         CREATE TABLE sa.ro (id integer PRIMARY KEY, k integer); \
         CREATE FUNCTION sa.vu(integer) RETURNS SETOF integer LANGUAGE sql STABLE AS 'SELECT v FROM sa.ru WHERE k = $1 UNION ALL SELECT v FROM sa.ru WHERE k = $1 + 1'; \
         CREATE FUNCTION sa.fe(integer) RETURNS SETOF integer LANGUAGE sql STABLE AS 'SELECT v FROM sa.ru EXCEPT SELECT v FROM sa.ru WHERE k = $1'; \
         CREATE FUNCTION sa.fi(integer) RETURNS SETOF integer LANGUAGE sql STABLE AS 'SELECT v FROM sa.ru INTERSECT SELECT v FROM sa.ru WHERE k = $1 ORDER BY 1'; \
         CREATE FUNCTION sa.fo(integer) RETURNS integer LANGUAGE sql STABLE AS 'SELECT v FROM sa.ru WHERE k = $1 UNION ALL SELECT 0 ORDER BY 1 DESC LIMIT 1'; \
         CREATE FUNCTION sa.fb(a integer) RETURNS SETOF integer LANGUAGE sql STABLE BEGIN ATOMIC SELECT v FROM sa.ru WHERE k = a UNION ALL SELECT v FROM sa.ru WHERE k = a + 1; END; \
         CREATE FUNCTION sa.fv(integer) RETURNS SETOF integer LANGUAGE sql STABLE AS 'SELECT v FROM sa.ru WHERE k = $1 UNION ALL SELECT k FROM sa.ro ORDER BY v DESC'; \
         CREATE FUNCTION sa.fw(k integer) RETURNS SETOF integer LANGUAGE sql STABLE AS 'SELECT v FROM sa.ru WHERE ru.k = k UNION SELECT id FROM sa.ro WHERE id = fw.k ORDER BY 1';";
    let mut w = Snail::open_writing(&written("set-arms", ddl)).unwrap();
    rows(&mut w, "INSERT INTO sa.ru VALUES (1, 10), (2, 20), (2, 21), (3, 30)");
    rows(&mut w, "INSERT INTO sa.ro VALUES (1, 1), (2, 2), (3, 3)");
    let cases: &[(&str, &[&str])] = &[
        ("SELECT * FROM sa.vu(1)", &["10", "20", "21"]),
        ("SELECT sa.vu(1)", &["10", "20", "21"]),
        ("SELECT vu FROM sa.vu(1) ORDER BY 1", &["10", "20", "21"]),
        ("SELECT x.y FROM sa.vu(2) AS x(y) ORDER BY 1", &["20", "21", "30"]),
        ("SELECT vu.vu FROM sa.vu(2) ORDER BY 1", &["20", "21", "30"]),
        ("SELECT * FROM sa.fe(2) ORDER BY 1", &["10", "30"]),
        ("SELECT * FROM sa.fi(2)", &["20", "21"]),
        ("SELECT sa.fo(2), sa.fo(9)", &["21|0"]),
        ("SELECT * FROM sa.fb(1)", &["10", "20", "21"]),
        ("SELECT * FROM sa.fv(2)", &["21", "20", "3", "2", "1"]),
        ("SELECT * FROM sa.fw(2)", &["2", "10", "20", "21", "30"]),
        (
            "SELECT pg_get_functiondef('sa.fb'::regproc)",
            &["CREATE OR REPLACE FUNCTION sa.fb(a integer)\n RETURNS SETOF integer\n LANGUAGE sql\n STABLE\n\
               BEGIN ATOMIC\n SELECT ru.v\n    FROM sa.ru\n   WHERE (ru.k = fb.a)\n UNION ALL\n  SELECT ru.v\n    \
               FROM sa.ru\n   WHERE (ru.k = (fb.a + 1));\nEND\n"],
        ),
    ];
    for (sql, want) in cases {
        asked(&mut w, sql, want);
    }
    assert_eq!(
        refused(&mut w, "SELECT fu.vu FROM sa.vu(1) AS fu ORDER BY 1"),
        "column fu.vu does not exist\nHINT:  Perhaps you meant to reference the column \"fu.fu\"."
    );
    let made = |body: &str| format!("CREATE FUNCTION sa.e(integer) RETURNS SETOF integer LANGUAGE sql AS '{body}'");
    for (body, want) in [
        ("SELECT v FROM sa.ru UNION ALL SELECT ''x''", "invalid input syntax for type integer: \"x\""),
        ("SELECT v FROM sa.ru UNION ALL SELECT v, k FROM sa.ru", "each UNION query must have the same number of columns"),
        ("SELECT v FROM sa.ru UNION ALL SELECT true", "UNION types integer and boolean cannot be matched"),
        ("SELECT v FROM sa.ru EXCEPT SELECT ''x''::text", "EXCEPT types integer and text cannot be matched"),
        (
            "SELECT v FROM sa.ru UNION ALL SELECT v FROM sa.ro",
            "column \"v\" does not exist\nDETAIL:  There is a column named \"v\" in table \"*SELECT* 1\", but it \
             cannot be referenced from this part of the query.",
        ),
        (
            "SELECT v FROM sa.ru UNION ALL SELECT k FROM sa.ro ORDER BY k",
            "column \"k\" does not exist\nDETAIL:  There is a column named \"k\" in table \"*SELECT* 2\", but it \
             cannot be referenced from this part of the query.",
        ),
        ("SELECT v FROM sa.ru UNION ALL SELECT k FROM sa.ro ORDER BY nope", "column \"nope\" does not exist"),
    ] {
        assert_eq!(unplaced(&refused(&mut w, &made(body))), want, "{body}");
    }
    assert_eq!(
        refused(
            &mut w,
            "CREATE FUNCTION sa.e(integer) RETURNS SETOF integer LANGUAGE sql BEGIN ATOMIC \
             SELECT v FROM sa.ru UNION ALL SELECT v, k FROM sa.ru; END"
        ),
        "each UNION query must have the same number of columns"
    );
}

#[cfg(feature = "standalone")]
#[test]
fn a_function_returning_a_star_over_a_using_join_gives_its_merged_column_once_as_18_6_does() {
    // As 18.6 answered each on 28818 (2026-12-08, `tmp/p33z/r546.sql`).
    let ddl = "CREATE SCHEMA uj; CREATE TABLE uj.ru (k integer, v integer); \
         CREATE TABLE uj.ro (id integer PRIMARY KEY, k integer); \
         CREATE FUNCTION uj.vj(integer) RETURNS TABLE (k integer, id integer, v integer) LANGUAGE sql STABLE AS 'SELECT * FROM uj.ro JOIN uj.ru USING (k) WHERE ro.id = $1'; \
         CREATE FUNCTION uj.vn(integer) RETURNS TABLE (k integer, id integer, v integer) LANGUAGE sql STABLE AS 'SELECT * FROM uj.ro NATURAL JOIN uj.ru WHERE ro.id = $1'; \
         CREATE FUNCTION uj.vl(integer) RETURNS TABLE (k integer, id integer, v integer) LANGUAGE sql STABLE AS 'SELECT * FROM uj.ro LEFT JOIN uj.ru USING (k) WHERE ro.id = $1'; \
         CREATE FUNCTION uj.vf(integer) RETURNS TABLE (k integer, id integer, v integer) LANGUAGE sql STABLE AS 'SELECT * FROM uj.ro FULL JOIN uj.ru USING (k)'; \
         CREATE FUNCTION uj.vr(integer, OUT k integer, OUT id integer, OUT v integer) RETURNS SETOF record LANGUAGE sql STABLE AS 'SELECT ro.*, ru.v FROM uj.ro JOIN uj.ru USING (k) WHERE ro.id = $1'; \
         CREATE FUNCTION uj.vb(a integer) RETURNS TABLE (k integer, id integer, v integer) LANGUAGE sql STABLE BEGIN ATOMIC SELECT * FROM uj.ro JOIN uj.ru USING (k) WHERE ro.id = a; END;";
    let mut w = Snail::open_writing(&written("using-star", ddl)).unwrap();
    rows(&mut w, "INSERT INTO uj.ru VALUES (1, 10), (2, 20), (2, 21), (3, 30)");
    rows(&mut w, "INSERT INTO uj.ro VALUES (1, 1), (2, 2), (3, 3)");
    let cases: &[(&str, &[&str])] = &[
        ("SELECT * FROM uj.vj(2) ORDER BY v", &["2|2|20", "2|2|21"]),
        ("SELECT * FROM uj.vn(2) ORDER BY v", &["2|2|20", "2|2|21"]),
        ("SELECT * FROM uj.vl(3) ORDER BY v", &["3|3|30"]),
        ("SELECT * FROM uj.vf(0) ORDER BY k, v", &["1|1|10", "2|2|20", "2|2|21", "3|3|30"]),
        ("SELECT * FROM uj.vr(2) ORDER BY v", &["2|2|20", "2|2|21"]),
        ("SELECT * FROM uj.vb(2) ORDER BY v", &["2|2|20", "2|2|21"]),
        (
            "SELECT pg_get_functiondef('uj.vb'::regproc)",
            &["CREATE OR REPLACE FUNCTION uj.vb(a integer)\n RETURNS TABLE(k integer, id integer, v integer)\n \
               LANGUAGE sql\n STABLE\nBEGIN ATOMIC\n SELECT ro.k,\n     ro.id,\n     ru.v\n    FROM (uj.ro\n      \
               JOIN uj.ru USING (k))\n   WHERE (ro.id = vb.a);\nEND\n"],
        ),
    ];
    for (sql, want) in cases {
        asked(&mut w, sql, want);
    }
    let made = |result: &str| {
        format!(
            "CREATE FUNCTION uj.e(integer) RETURNS TABLE ({result}) LANGUAGE sql STABLE AS \
             'SELECT * FROM uj.ro JOIN uj.ru USING (k) WHERE ro.id = $1'"
        )
    };
    for (result, want) in [
        ("k integer, id integer, v integer, k2 integer", "too few"),
        ("k integer, id integer", "too many"),
    ] {
        assert_eq!(
            refused(&mut w, &made(result)),
            format!(
                "return type mismatch in function declared to return record\nDETAIL:  Final statement \
                 returns {want} columns.\nCONTEXT:  SQL function \"e\""
            ),
            "{result}"
        );
    }
}

#[cfg(feature = "standalone")]
#[test]
fn a_function_returning_a_table_s_row_type_gives_its_rows_of_that_type() {
    // As 18.6 answered each on 28818 (2026-11-23, `tmp/sqlfn26/q1.sql`).
    let ddl = "CREATE SCHEMA rt; CREATE TABLE rt.t (id integer PRIMARY KEY, v integer); \
         CREATE FUNCTION rt.st() RETURNS SETOF rt.t LANGUAGE sql AS 'SELECT * FROM rt.t WHERE id < 3 ORDER BY id'; \
         CREATE FUNCTION rt.sk(k integer) RETURNS SETOF rt.t LANGUAGE sql STABLE AS 'SELECT id, v * k FROM rt.t WHERE id > k ORDER BY id'; \
         CREATE FUNCTION rt.one(k integer) RETURNS rt.t LANGUAGE sql AS 'SELECT * FROM rt.t WHERE id = k';";
    let mut w = Snail::open_writing(&written("rowtype", ddl)).unwrap();
    rows(&mut w, "INSERT INTO rt.t VALUES (1, 10), (2, 20), (3, 30), (4, 40)");
    let cases: &[(&str, &[&str])] = &[
        ("SELECT * FROM rt.st()", &["1|10", "2|20"]),
        ("SELECT rt.st()", &["(1,10)", "(2,20)"]),
        ("SELECT (rt.st()).v", &["10", "20"]),
        ("SELECT (rt.st()).*", &["1|10", "2|20"]),
        ("SELECT count(*) FROM rt.st()", &["2"]),
        ("SELECT id FROM rt.st() WHERE v > 10", &["2"]),
        ("SELECT s FROM rt.st() s", &["(1,10)", "(2,20)"]),
        ("SELECT * FROM rt.st() WITH ORDINALITY", &["1|10|1", "2|20|2"]),
        ("SELECT * FROM rt.st() AS z(a, b)", &["1|10", "2|20"]),
        ("SELECT * FROM rt.sk(2)", &["3|60", "4|80"]),
        ("SELECT t.id, s.v FROM rt.t, rt.sk(t.id) s WHERE t.id < 3 ORDER BY 1, 2", &["1|20", "1|30", "1|40", "2|60", "2|80"]),
        ("SELECT rt.one(2)", &["(2,20)"]),
        ("SELECT * FROM rt.one(2)", &["2|20"]),
        ("SELECT (rt.one(2)).v", &["20"]),
        ("SELECT * FROM rt.one(9)", &["NULL|NULL"]),
        ("SELECT rt.one(9) IS NULL", &["t"]),
        (
            "SELECT pg_get_function_result('rt.st'::regproc), pg_get_function_result('rt.one'::regproc)",
            &["SETOF rt.t|rt.t"],
        ),
        (
            "SELECT proname, proretset, prorettype::regtype FROM pg_proc WHERE proname IN ('st', 'sk', 'one') ORDER BY 1",
            &["one|f|rt.t", "sk|t|rt.t", "st|t|rt.t"],
        ),
    ];
    for (sql, want) in cases {
        asked(&mut w, sql, want);
    }
    for (sql, detail) in [
        ("CREATE FUNCTION rt.bad1() RETURNS SETOF rt.t LANGUAGE sql AS 'SELECT id FROM rt.t'", "Final statement returns too few columns."),
        ("CREATE FUNCTION rt.bad2() RETURNS SETOF rt.t LANGUAGE sql AS 'SELECT id, v, v FROM rt.t'", "Final statement returns too many columns."),
        (
            "CREATE FUNCTION rt.bad3() RETURNS SETOF rt.t LANGUAGE sql AS 'SELECT id, ''x''::text FROM rt.t'",
            "Final statement returns text instead of integer at column 2.",
        ),
    ] {
        let f = &sql["CREATE FUNCTION rt.".len()..][..4];
        assert_eq!(
            refused(&mut w, sql),
            format!(
                "return type mismatch in function declared to return rt.t\nDETAIL:  {detail}\nCONTEXT:  SQL \
                 function \"{f}\""
            ),
            "{sql}"
        );
    }
    rows(&mut w, "CREATE FUNCTION rt.ok4() RETURNS SETOF rt.t LANGUAGE sql AS 'SELECT id, 7::smallint FROM rt.t ORDER BY id LIMIT 1'");
    asked(&mut w, "SELECT * FROM rt.ok4()", &["1|7"]);
}

#[cfg(feature = "standalone")]
#[test]
fn a_body_of_several_statements_runs_each_in_turn_and_answers_with_the_last() {
    // As 18.6 answered each on 28818 (2026-11-23, `tmp/sqlfn26/q2.sql`, `tmp/plpgsql26/p10.sql`).
    let ddl = "CREATE SCHEMA ms; CREATE TABLE ms.t (id integer PRIMARY KEY, v integer); CREATE SEQUENCE ms.sq; \
         CREATE FUNCTION ms.sev(a integer) RETURNS integer LANGUAGE sql AS 'SELECT 1; SELECT a * 10'; \
         CREATE FUNCTION ms.sev2(a integer) RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM ms.t; SELECT sum(v) + a FROM ms.t'; \
         CREATE FUNCTION ms.sev3(a integer) RETURNS integer LANGUAGE sql BEGIN ATOMIC SELECT 1; SELECT a + 1; END; \
         CREATE FUNCTION ms.z(a integer) RETURNS integer LANGUAGE sql AS 'SELECT 1 / a; SELECT a + 1'; \
         CREATE FUNCTION ms.dr() RETURNS bigint LANGUAGE sql AS 'SELECT nextval(''ms.sq''); SELECT currval(''ms.sq'') * 10'; \
         CREATE FUNCTION ms.oo(a integer, OUT b integer, OUT c text) LANGUAGE sql AS 'SELECT 0, ''no''; SELECT a + 1, ''c'' || a'; \
         CREATE FUNCTION ms.se(a integer) RETURNS SETOF integer LANGUAGE sql STABLE AS 'SELECT 0; SELECT id + a FROM ms.t ORDER BY id'; \
         CREATE FUNCTION ms.at2(a integer) RETURNS integer LANGUAGE sql BEGIN ATOMIC SELECT a; SELECT a * 2; END;";
    let mut w = Snail::open_writing(&written("several", ddl)).unwrap();
    rows(&mut w, "INSERT INTO ms.t VALUES (1, 10), (2, 20)");
    let cases: &[(&str, &[&str])] = &[
        ("SELECT ms.sev(4), ms.sev2(1), ms.sev3(5)", &["40|31|6"]),
        ("SELECT ms.z(1)", &["2"]),
        ("SELECT id, ms.z(id) FROM ms.t ORDER BY id", &["1|2", "2|3"]),
        ("SELECT ms.dr(), ms.dr()", &["10|20"]),
        ("SELECT * FROM ms.oo(4)", &["5|c4"]),
        ("SELECT ms.se(10)", &["11", "12"]),
        ("SELECT prosrc FROM pg_proc WHERE proname = 'z'", &["SELECT 1 / a; SELECT a + 1"]),
        (
            "SELECT pg_get_functiondef('ms.at2'::regproc)",
            &["CREATE OR REPLACE FUNCTION ms.at2(a integer)\n RETURNS integer\n LANGUAGE sql\nBEGIN ATOMIC\n SELECT a AS a;\n SELECT (a * 2);\nEND\n"],
        ),
    ];
    for (sql, want) in cases {
        asked(&mut w, sql, want);
    }
    assert_eq!(refused(&mut w, "SELECT ms.z(0)"), "division by zero\nCONTEXT:  SQL function \"z\" statement 1");
    let mismatch = "return type mismatch in function declared to return integer\nDETAIL:  ";
    for (sql, want) in [
        ("CREATE FUNCTION ms.bad1(a integer) RETURNS integer LANGUAGE sql AS 'SELECT nosuch; SELECT 1'", "column \"nosuch\" does not exist".to_string()),
        ("CREATE FUNCTION ms.bad2(a integer) RETURNS integer LANGUAGE sql AS 'SELECT 1; SELECT ''x''::text'", format!("{mismatch}Actual return type is text.\nCONTEXT:  SQL function \"bad2\"")),
        (
            "CREATE FUNCTION ms.bad5() RETURNS integer LANGUAGE sql AS 'SELECT 1; COMMIT'",
            format!("{mismatch}Function's final statement must be SELECT or INSERT/UPDATE/DELETE/MERGE RETURNING.\nCONTEXT:  SQL function \"bad5\""),
        ),
        ("CREATE FUNCTION ms.bad6() RETURNS integer LANGUAGE sql BEGIN ATOMIC SELECT 1; SELECT nosuch; END", "column \"nosuch\" does not exist".to_string()),
    ] {
        assert_eq!(unplaced(&refused(&mut w, sql)), want, "{sql}");
    }
    // A body that writes is made as 18.6 makes it, and called as 18.6 calls it.
    rows(&mut w, "CREATE FUNCTION ms.wr(a integer) RETURNS integer LANGUAGE sql AS 'INSERT INTO ms.t VALUES (a, a); SELECT a'");
    asked(&mut w, "SELECT ms.wr(3)", &["3"]);
    asked(&mut w, "SELECT count(*) FROM ms.t", &["3"]);
}

#[cfg(feature = "standalone")]
#[test]
fn a_statement_calling_a_body_that_writes_runs_each_call_as_its_transaction_s_own() {
    // As 18.6 answered each on 28818 (2026-12-03, `tmp/wrong30b/bw.probe`): the statement reads
    // the generation it began on; each call's statements, run where the call is reached, see what
    // the calls before them wrote.
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.t (id integer PRIMARY KEY, v integer); \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql AS 'INSERT INTO sq.t VALUES (a, a); SELECT count(*) FROM sq.t'; \
         CREATE FUNCTION sq.sevr(a integer) RETURNS integer LANGUAGE sql AS 'INSERT INTO sq.t VALUES (a, a) RETURNING v * 2'; \
         CREATE FUNCTION sq.atom(a integer) RETURNS bigint LANGUAGE sql BEGIN ATOMIC INSERT INTO sq.t VALUES (a, a); SELECT count(*) FROM sq.t; END; \
         CREATE FUNCTION sq.cnt() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM sq.t'; \
         CREATE FUNCTION sq.scnt() RETURNS bigint LANGUAGE sql STABLE AS 'SELECT count(*) FROM sq.t'; \
         CREATE FUNCTION sq.sw(a integer) RETURNS integer LANGUAGE sql STABLE AS 'INSERT INTO sq.t VALUES (a, a) RETURNING a'; \
         CREATE FUNCTION sq.ss(a integer) RETURNS SETOF integer LANGUAGE sql AS 'INSERT INTO sq.t VALUES (a, a), (a + 1, a) RETURNING id';";
    let path = written("writes", ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "INSERT INTO sq.t VALUES (1, 10), (2, 20), (3, 30)");
    let count = "SELECT count(*) FROM sq.t";
    for (sql, want) in [
        ("SELECT sq.sevw(50)", &["4"][..]),
        ("SELECT sq.sevw(51) FROM sq.t WHERE id = 1", &["5"]),
        ("SELECT id, sq.sevw(id + 1000) FROM sq.t WHERE id < 3 ORDER BY id", &["1|6", "2|7"]),
        ("SELECT count(*), max(sq.sevw(id + 2000)) FROM sq.t", &["7|14"]),
        (count, &["14"]),
        ("SELECT id FROM sq.t WHERE id < 3 AND sq.sevw(id + 4000) > 0 ORDER BY id", &["1", "2"]),
        (count, &["16"]),
        ("SELECT sq.sevr(60)", &["120"]),
        ("SELECT sq.atom(70)", &["18"]),
        ("SELECT sq.atom(71), sq.cnt(), (SELECT count(*) FROM sq.t)", &["19|19|18"]),
        ("SELECT sq.atom(72), sq.scnt()", &["20|19"]),
        ("SELECT * FROM sq.ss(80) ORDER BY 1", &["80", "81"]),
        (count, &["22"]),
    ] {
        asked(&mut w, sql, want);
    }
    // A call that fails takes back the statement's transaction, the calls before it among it.
    let e = w.execute("SELECT sq.sevw(id) FROM sq.t").unwrap_err();
    assert_eq!(e.sqlstate(), Some("23505"), "{e}");
    asked(&mut w, count, &["22"]);
    let e = w.execute("SELECT sq.sw(73)").unwrap_err();
    assert_eq!(
        (e.sqlstate(), e.to_string().as_str()),
        (Some("0A000"), "INSERT is not allowed in a non-volatile function")
    );
    // In a block, the calls are the block's; READ ONLY refuses them; a call that fails fails it.
    for st in ["BEGIN", "SELECT sq.sevw(100)", "SELECT sq.sevw(101)", "ROLLBACK"] {
        rows(&mut w, st);
    }
    asked(&mut w, count, &["22"]);
    rows(&mut w, "BEGIN READ ONLY");
    let e = w.execute("SELECT sq.sevw(102)").unwrap_err();
    assert_eq!(
        (e.sqlstate(), e.to_string().as_str()),
        (
            Some("25006"),
            "cannot execute INSERT in a read-only transaction\nCONTEXT:  SQL function \"sevw\" statement 1"
        )
    );
    rows(&mut w, "ROLLBACK");
    rows(&mut w, "BEGIN");
    asked(&mut w, "SELECT sq.sevw(103)", &["23"]);
    assert_eq!(w.execute("SELECT sq.sevw(103)").unwrap_err().sqlstate(), Some("23505"));
    assert_eq!(w.execute("SELECT 1").unwrap_err().sqlstate(), Some("25P02"));
    rows(&mut w, "ROLLBACK");
    asked(&mut w, count, &["22"]);
    // A body returning void answers NULL, of type void.
    rows(&mut w, "CREATE FUNCTION sq.vd() RETURNS void LANGUAGE sql AS 'DELETE FROM sq.t WHERE id BETWEEN 80 AND 81'");
    rows(&mut w, "CREATE FUNCTION sq.vs() RETURNS void LANGUAGE sql AS 'SELECT 1'");
    asked(&mut w, "SELECT sq.vd() IS NULL, pg_typeof(sq.vd())", &["t|void"]);
    asked(&mut w, count, &["20"]);
    asked(&mut w, "SELECT sq.vs() IS NULL", &["t"]);
    rows(&mut w, "CREATE FUNCTION sq.vi(a integer) RETURNS void LANGUAGE sql BEGIN ATOMIC INSERT INTO sq.t VALUES (a, a); END");
    asked(&mut w, "SELECT sq.vi(90) IS NULL", &["t"]);
    asked(&mut w, "SELECT count(*) FROM sq.t WHERE id = 90", &["1"]);
    // A statement drawing on a sequence beside a call makes the call once (where the draw stands: W155).
    rows(&mut w, "CREATE SEQUENCE sq.dq");
    rows(&mut w, "SELECT nextval('sq.dq'), sq.sevw(200)");
    asked(&mut w, "SELECT count(*) FROM sq.t WHERE id = 200", &["1"]);
    drop(w);
    // A snail opened to read refuses the call as a read-only transaction does.
    let mut r = Snail::open(&path).unwrap();
    let e = r.ask("SELECT sq.sevw(104)", None).unwrap_err();
    assert_eq!(
        (e.sqlstate(), e.to_string().as_str()),
        (Some("25006"), "cannot execute INSERT in a read-only transaction")
    );
}

// A statement calling a body that writes is read once, each call run where its reading reaches it,
// the calls before it seen: the pages its reading of the table touches beside the same calls over a
// series of no table stay as they are at four times the rows (C70).
#[cfg(feature = "standalone")]
#[test]
fn a_statement_calling_a_body_that_writes_is_read_once_each_call_run_where_it_is_reached() {
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.t (id integer PRIMARY KEY, v integer); \
         CREATE TABLE sq.w (id integer PRIMARY KEY, v integer); \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w';";
    let touched = |name: &str, n: u64, sql: &str| -> u64 {
        let path = written(&format!("read-once-{name}-{n}"), ddl);
        let mut w = Snail::open_writing(&path).unwrap();
        rows(&mut w, &format!("INSERT INTO sq.t SELECT g, g FROM generate_series(1, {n}) g"));
        let held = w.pages_held();
        let done = w.execute(sql).unwrap();
        assert_eq!(joined(&w, done.answer.as_ref().unwrap()), [format!("{n}|{}", n * (n + 1) / 2)]);
        let touched = done.pages_read + w.pages_held() - held;
        asked(&mut w, "SELECT count(*) FROM sq.w", &[&n.to_string()]);
        touched
    };
    let mut table = Vec::new();
    for n in [100u64, 400] {
        let read = touched("t", n, "SELECT count(*), sum(sq.sevw(id + 100000)) FROM sq.t");
        let series = touched(
            "g",
            n,
            &format!("SELECT count(*), sum(sq.sevw(g + 100000)) FROM generate_series(1, {n}) g"),
        );
        table.push(read - series);
    }
    eprintln!("the table's reading: {table:?} pages (100 rows, 400)");
    assert!(table[1] <= 2 * table[0], "{table:?}");
}

// A statement that draws on a sequence beside the calls it reaches is read once too, each draw and
// each setval made where it is reached, as 18.6 makes them (asked 2026-12-06 in
// `warren_snail_probe_costs`, `tmp/y5/r563.out`), R563. A subquery reading the sequence beside
// a call: `a_subquery_made_once_beside_drawing_items_is_made_at_its_first_use` (W315).
#[cfg(feature = "standalone")]
#[test]
fn a_statement_drawing_on_a_sequence_beside_its_calls_is_read_once() {
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.t (id integer PRIMARY KEY, v integer); \
         CREATE TABLE sq.w (id integer PRIMARY KEY, v integer); CREATE SEQUENCE sq.dq; \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w'; \
         CREATE FUNCTION sq.sdq(a integer) RETURNS bigint LANGUAGE sql AS 'INSERT INTO sq.w VALUES (a, nextval(''sq.dq'')); SELECT currval(''sq.dq'')';";
    let mut w = Snail::open_writing(&written("drawn-once", ddl)).unwrap();
    rows(&mut w, "INSERT INTO sq.t VALUES (1, 10), (2, 20), (3, 30)");
    for (sql, want) in [
        (
            "SELECT id, nextval('sq.dq') AS a, sq.sdq(id + 300) AS b, pg_sequence_last_value('sq.dq') AS plv FROM sq.t WHERE id < 3 ORDER BY id",
            &["1|1|2|2", "2|3|4|4"][..],
        ),
        ("SELECT setval('sq.dq', 100), sq.sdq(400), currval('sq.dq'), lastval()", &["100|101|101|101"]),
        ("SELECT sq.sdq(500), setval('sq.dq', 50, false), nextval('sq.dq'), pg_sequence_last_value('sq.dq')", &["102|50|50|50"]),
        ("SELECT last_value, is_called FROM sq.dq", &["50|t"]),
    ] {
        asked(&mut w, sql, want);
    }
    let touched = |name: &str, n: u64, sql: &str| -> u64 {
        let path = written(&format!("drawn-once-{name}-{n}"), ddl);
        let mut w = Snail::open_writing(&path).unwrap();
        rows(&mut w, &format!("INSERT INTO sq.t SELECT g, g FROM generate_series(1, {n}) g"));
        let held = w.pages_held();
        let done = w.execute(sql).unwrap();
        assert_eq!(joined(&w, done.answer.as_ref().unwrap()), [format!("{n}|{}", n * (n + 1))]);
        done.pages_read + w.pages_held() - held
    };
    let mut table = Vec::new();
    for n in [100u64, 400] {
        let read = touched("t", n, "SELECT count(*), sum(sq.sevw(id + 100000) + nextval('sq.dq')) FROM sq.t");
        let series = touched(
            "g",
            n,
            &format!("SELECT count(*), sum(sq.sevw(g + 100000) + nextval('sq.dq')) FROM generate_series(1, {n}) g"),
        );
        table.push(read - series);
    }
    eprintln!("the table's reading, drawing: {table:?} pages (100 rows, 400)");
    assert!(table[1] <= 2 * table[0], "{table:?}");
}

// A function RETURNS SETOF void made, and a call of it holding no row wherever it is read, its body
// run (asked 2026-12-04 in `warren_snail_probe_line6`, phase 38's `r350.probe`), R350.
// A call whose body's last question is a count alone reads it as the count alone is read, from the
// table's counts: the pages a call touches grow no further at eight times the table's rows (C285).
#[cfg(feature = "standalone")]
#[test]
fn a_call_s_count_alone_is_read_from_the_counts_whatever_the_rows_it_counts() {
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.w (id integer PRIMARY KEY, v integer); \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w';";
    let mut touched = Vec::new();
    for n in [2_000u64, 16_000] {
        let path = written(&format!("call-count-{n}"), ddl);
        let mut w = Snail::open_writing(&path).unwrap();
        rows(&mut w, &format!("INSERT INTO sq.w SELECT g, g FROM generate_series(1, {n}) g"));
        w.execute("BEGIN").unwrap();
        let held = w.pages_held();
        let done = w.execute(&format!("SELECT sq.sevw({})", n + 1)).unwrap();
        assert_eq!(joined(&w, done.answer.as_ref().unwrap()), [(n + 1).to_string()]);
        touched.push(done.pages_read + w.pages_held() - held);
        w.execute("COMMIT").unwrap();
    }
    eprintln!("a call's pages: {touched:?} (2,000 rows, 16,000)");
    assert!(touched[1] <= touched[0], "{touched:?}");
}

// A statement read beside the calls it reaches shares the session's one set of settings with them,
// as 18.6's backend does: what a call sets is seen by the rest of the reading, what the reading set
// before it by the call (asked 2026-12-06 in `warren_snail_probe_costs`, `tmp/y4/r566.out`), R566.
#[cfg(feature = "standalone")]
#[test]
fn a_call_and_the_statement_reading_beside_it_share_the_session_s_settings() {
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.w (id integer PRIMARY KEY, v integer); \
         CREATE FUNCTION sq.setx(a integer) RETURNS integer LANGUAGE sql AS $$INSERT INTO sq.w VALUES (a, a); SELECT set_config('my.x', a::text, false)::integer$$; \
         CREATE FUNCTION sq.gety(a integer) RETURNS text LANGUAGE sql AS $$INSERT INTO sq.w VALUES (a, a); SELECT current_setting('my.y', true)$$;";
    let path = written("call-settings", ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    asked(
        &mut w,
        "SELECT current_setting('my.x', true) AS before, sq.setx(7) AS called, current_setting('my.x', true) AS after",
        &["NULL|7|7"],
    );
    asked(&mut w, "SHOW my.x", &["7"]);
    asked(&mut w, "SELECT set_config('my.y', '3', false) AS set, sq.gety(8) AS seen", &["3|3"]);
    asked(&mut w, "SHOW my.y", &["3"]);
    asked(
        &mut w,
        "SELECT g, sq.setx(g + 10), current_setting('my.x') FROM generate_series(1, 3) g",
        &["1|11|11", "2|12|12", "3|13|13"],
    );
    asked(&mut w, "SHOW my.x", &["13"]);
}

// What a call sets is seen at once by the reading's own steps, a TimeZone by a later cast, and a
// setting the reading puts back after a call to its value at the statement's start stands as set
// (asked 2026-12-06 in `warren_snail_probe_costs`, `tmp/y5/r568.out`), R568.
#[cfg(feature = "standalone")]
#[test]
fn a_setting_a_call_makes_is_read_by_the_rest_of_the_statement_and_one_put_back_stands() {
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.w (id integer PRIMARY KEY, v integer); \
         CREATE TABLE sq.z (id integer PRIMARY KEY, ts timestamptz); \
         CREATE FUNCTION sq.tz(a integer, z text) RETURNS text LANGUAGE sql AS $$INSERT INTO sq.w VALUES (a, a); SELECT set_config('TimeZone', z, false)$$; \
         CREATE FUNCTION sq.setx(a integer) RETURNS integer LANGUAGE sql AS $$INSERT INTO sq.w VALUES (a, a); SELECT set_config('my.x', a::text, false)::integer$$;";
    let mut w = Snail::open_writing(&written("call-zone", ddl)).unwrap();
    rows(&mut w, "INSERT INTO sq.z VALUES (1, '2020-01-01 00:00:00+00')");
    for (sql, want) in [
        (
            "SELECT ts::text AS before, sq.tz(1, '-03'), ts::text AS after FROM sq.z",
            "2020-01-01 00:00:00+00|<-03>+03|2019-12-31 21:00:00-03",
        ),
        ("SHOW TimeZone", "<-03>+03"),
        (
            "SELECT ts::text AS before, sq.tz(2, 'UTC'), ts::text AS after, extract(hour FROM ts) AS h FROM sq.z",
            "2019-12-31 21:00:00-03|UTC|2020-01-01 00:00:00+00|0",
        ),
        ("SELECT set_config('my.x', '1', false)", "1"),
        ("SELECT sq.setx(5) AS called, set_config('my.x', '1', false) AS back, current_setting('my.x') AS seen", "5|1|1"),
        ("SHOW my.x", "1"),
    ] {
        asked(&mut w, sql, &[want]);
    }
}

// A statement's own set_config of TimeZone is read at once by its later steps, row by row; a
// function's SET clause puts back only the settings it names, and one of them set inside other
// than LOCAL stands (asked 2026-12-06 in `warren_snail_probe_costs`, `tmp/y6/r575.out`,
// `r575c.out`, `r575d.out`, `r575e.out`), R575.
#[cfg(feature = "standalone")]
#[test]
fn a_statement_s_own_set_config_is_read_at_once_by_its_later_steps() {
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.z (id integer PRIMARY KEY, ts timestamptz); \
         CREATE FUNCTION sq.tzs(z text) RETURNS text LANGUAGE sql SET search_path = sq AS $$SELECT set_config('TimeZone', z, false)$$; \
         CREATE FUNCTION sq.tzn(z text) RETURNS text LANGUAGE sql AS $$SELECT set_config('TimeZone', z, false)$$; \
         CREATE FUNCTION sq.tzc(z text, l boolean) RETURNS text LANGUAGE sql SET TimeZone = '+01' AS $$SELECT set_config('TimeZone', z, l)$$; \
         CREATE FUNCTION sq.tzl(z text) RETURNS text LANGUAGE sql SET search_path = sq AS $$SELECT set_config('TimeZone', z, true)$$;";
    let mut w = Snail::open_writing(&written("own-set-config", ddl)).unwrap();
    rows(&mut w, "INSERT INTO sq.z VALUES (1, '2020-01-01 00:00:00+00'), (2, '2020-01-01 00:00:00+00')");
    asked(
        &mut w,
        "SELECT id, ts::text AS before, set_config('TimeZone', '-03', false), ts::text AS after FROM sq.z",
        &[
            "1|2020-01-01 00:00:00+00|<-03>+03|2019-12-31 21:00:00-03",
            "2|2019-12-31 21:00:00-03|<-03>+03|2019-12-31 21:00:00-03",
        ],
    );
    // Its own order gives its ORDER BY: each item made as its row comes, as 18.6 makes its index
    // scan's target list, no sort between.
    asked(&mut w, "SELECT set_config('TimeZone', 'UTC', false)", &["UTC"]);
    asked(
        &mut w,
        "SELECT id, ts::text AS before, set_config('TimeZone', '-03', false), ts::text AS after FROM sq.z ORDER BY id",
        &[
            "1|2020-01-01 00:00:00+00|<-03>+03|2019-12-31 21:00:00-03",
            "2|2019-12-31 21:00:00-03|<-03>+03|2019-12-31 21:00:00-03",
        ],
    );
    for (sql, want) in [
        ("SHOW TimeZone", "<-03>+03"),
        (
            "SELECT set_config('TimeZone', 'UTC', false), extract(hour FROM ts) AS h, ts::text FROM sq.z WHERE id = 1",
            "UTC|0|2020-01-01 00:00:00+00",
        ),
        (
            "SELECT ts::text, set_config('TimeZone', '+05', false), ts::text FROM sq.z WHERE id = 1",
            "2020-01-01 00:00:00+00|<+05>-05|2020-01-01 05:00:00+05",
        ),
        ("SELECT set_config('TimeZone', 'UTC', false)", "UTC"),
        (
            "SELECT count(*) FROM sq.z WHERE set_config('TimeZone', '-03', false) IS NOT NULL AND extract(hour FROM ts) = 21",
            "2",
        ),
        ("SELECT set_config('TimeZone', 'UTC', false)", "UTC"),
        (
            "SELECT set_config('TimeZone', '-03', false) AS z, to_char(ts, 'HH24') AS h, date_trunc('day', ts)::text AS d FROM sq.z WHERE id = 1",
            "<-03>+03|21|2019-12-31 00:00:00-03",
        ),
        ("SELECT set_config('TimeZone', 'UTC', false)", "UTC"),
        ("SELECT sq.tzs('+05'), ts::text FROM sq.z WHERE id = 1", "<+05>-05|2020-01-01 05:00:00+05"),
        ("SHOW TimeZone", "<+05>-05"),
        ("SELECT set_config('TimeZone', 'UTC', false)", "UTC"),
        ("SELECT sq.tzn('+05'), ts::text FROM sq.z WHERE id = 1", "<+05>-05|2020-01-01 05:00:00+05"),
        ("SHOW TimeZone", "<+05>-05"),
        ("SELECT set_config('TimeZone', 'UTC', false)", "UTC"),
        ("SELECT sq.tzc('+05', false), ts::text FROM sq.z WHERE id = 1", "<+05>-05|2020-01-01 05:00:00+05"),
        ("SHOW TimeZone", "<+05>-05"),
        ("SELECT set_config('TimeZone', 'UTC', false)", "UTC"),
        ("SELECT sq.tzc('+05', true), ts::text FROM sq.z WHERE id = 1", "<+05>-05|2020-01-01 00:00:00+00"),
        ("SHOW TimeZone", "UTC"),
        ("BEGIN", ""),
        ("SELECT sq.tzl('+05'), ts::text FROM sq.z WHERE id = 1", "<+05>-05|2020-01-01 05:00:00+05"),
        ("SHOW TimeZone", "<+05>-05"),
        ("COMMIT", ""),
        ("SHOW TimeZone", "UTC"),
    ] {
        match want {
            "" => {
                rows(&mut w, sql);
            }
            _ => asked(&mut w, sql, &[want]),
        }
    }
}

#[cfg(feature = "standalone")]
#[test]
fn a_set_of_void_is_made_and_holds_no_row_its_body_run() {
    let ddl = "CREATE SCHEMA sv; CREATE TABLE sv.b (id integer PRIMARY KEY, w integer);";
    let path = written("setof-void", ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    for sql in [
        "INSERT INTO sv.b VALUES (1, 30), (2, 10), (3, 20)",
        "CREATE FUNCTION sv.v8() RETURNS SETOF void LANGUAGE sql AS $$SELECT 1 UNION ALL SELECT 2$$",
        "CREATE FUNCTION sv.v9() RETURNS SETOF void LANGUAGE sql BEGIN ATOMIC SELECT 1; END",
        "CREATE FUNCTION sv.va(i integer) RETURNS SETOF void LANGUAGE sql AS $$UPDATE sv.b SET w = w + i$$",
        "CREATE FUNCTION sv.vd() RETURNS SETOF void LANGUAGE sql AS $$SELECT 1, 2$$",
    ] {
        rows(&mut w, sql);
    }
    let none: &[&str] = &[];
    for (sql, want) in [
        ("SELECT count(*) FROM sv.v8()", &["0"][..]),
        ("SELECT * FROM sv.v8()", none),
        ("SELECT sv.v8()", none),
        ("SELECT count(*) FROM (SELECT sv.v8()) x", &["0"]),
        ("SELECT 1 FROM sv.b, sv.v8()", none),
        ("SELECT count(*) FROM sv.v9()", &["0"]),
        ("SELECT count(*) FROM sv.va(1)", &["0"]),
        ("SELECT * FROM sv.b ORDER BY id", &["1|31", "2|11", "3|21"]),
        ("SELECT count(*) FROM sv.vd()", &["0"]),
        ("SELECT pg_get_function_result('sv.v8'::regproc)", &["SETOF void"]),
    ] {
        asked(&mut w, sql, want);
    }
}

// A question calling a body that writes, read where rows an earlier write left dead lie: every
// call's write kept, as 18.6 keeps them (28818, 2026-12-04, phase 36's `w163t.probe`), W163.
#[cfg(feature = "standalone")]
#[test]
fn a_question_calling_a_body_that_writes_keeps_its_calls_writes_beside_dead_rows() {
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.vb (id integer PRIMARY KEY, w integer); \
         CREATE FUNCTION sq.v6(i integer) RETURNS void LANGUAGE sql AS 'UPDATE sq.vb SET w = w + i';";
    let path = written("dead-beside", ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "INSERT INTO sq.vb VALUES (1, 30), (2, 10), (3, 20)");
    rows(&mut w, "SELECT sq.v6(1)");
    let all = "SELECT id, w FROM sq.vb ORDER BY id";
    rows(&mut w, "SELECT sq.v6(id) FROM sq.vb WHERE id = 2");
    asked(&mut w, all, &["1|33", "2|13", "3|23"]);
    rows(&mut w, "UPDATE sq.vb SET w = w + 1");
    rows(&mut w, "SELECT sq.v6(id) FROM sq.vb");
    asked(&mut w, all, &["1|40", "2|20", "3|30"]);
    rows(&mut w, "SELECT sq.v6(id) FROM sq.vb");
    asked(&mut w, all, &["1|46", "2|26", "3|36"]);
    asked(&mut w, "SELECT count(*) FROM sq.vb WHERE sq.v6(id) IS NULL", &["3"]);
    asked(&mut w, all, &["1|52", "2|32", "3|42"]);
}

#[cfg(feature = "standalone")]
#[test]
fn a_statement_calling_a_body_that_writes_draws_each_value_once() {
    // As 18.6 answered each on 28818 (2026-12-03, `tmp/wrong30c/w155.probe`): the statement's own
    // draws on a sequence and its random numbers are made once each, in order, beside the calls'.
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.t (id integer PRIMARY KEY, v integer); \
         CREATE SEQUENCE sq.dq; CREATE SEQUENCE sq.dc CACHE 5; \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql AS 'INSERT INTO sq.t VALUES (a, a); SELECT count(*) FROM sq.t'; \
         CREATE FUNCTION sq.sdq(a integer) RETURNS bigint LANGUAGE sql AS 'INSERT INTO sq.t VALUES (a, nextval(''sq.dq'')); SELECT currval(''sq.dq'')'; \
         CREATE FUNCTION sq.rnd(a integer) RETURNS double precision LANGUAGE sql AS 'INSERT INTO sq.t VALUES (a, a); SELECT random()';";
    let mut w = Snail::open_writing(&written("drawn", ddl)).unwrap();
    rows(&mut w, "INSERT INTO sq.t VALUES (1, 10), (2, 20), (3, 30)");
    for (sql, want) in [
        ("SELECT nextval('sq.dq'), sq.sevw(90)", &["1|4"][..]),
        ("SELECT id, nextval('sq.dq'), sq.sevw(id + 100) FROM sq.t WHERE id < 3 ORDER BY id", &["1|2|5", "2|3|6"]),
        ("SELECT last_value FROM sq.dq", &["3"]),
        ("SELECT currval('sq.dq'), lastval()", &["3|3"]),
        ("SELECT nextval('sq.dq'), sq.sdq(200), nextval('sq.dq'), currval('sq.dq')", &["4|5|6|6"]),
        ("SELECT id, nextval('sq.dq'), sq.sdq(id + 300), currval('sq.dq') FROM sq.t WHERE id < 3 ORDER BY id", &["1|7|8|8", "2|9|10|10"]),
        ("SELECT currval('sq.dq'), lastval()", &["10|10"]),
        ("SELECT last_value FROM sq.dq", &["10"]),
        ("SELECT nextval('sq.dc'), sq.sevw(400), nextval('sq.dc')", &["1|10|2"]),
        ("SELECT nextval('sq.dc'), lastval()", &["3|3"]),
        ("SELECT last_value, is_called FROM sq.dc", &["5|t"]),
        ("SELECT sq.sevw(500), nextval('sq.dq'), (SELECT last_value FROM sq.dq), pg_sequence_last_value('sq.dq')", &["11|11|11|11"]),
        ("SELECT currval('sq.dc'), lastval()", &["3|11"]),
    ] {
        asked(&mut w, sql, want);
    }
    for (sql, want) in [
        ("SELECT random(), sq.sevw(600), random()", "0.9851677175347999|12|0.825301858027981"),
        ("SELECT random(), random(), random(), random()", "0.9851677175347999|0.825301858027981|0.12974610012450416|0.16356291958601088"),
        ("SELECT random(), sq.rnd(601), random()", "0.9851677175347999|0.825301858027981|0.12974610012450416"),
    ] {
        rows(&mut w, "SELECT setseed(0.5)");
        asked(&mut w, sql, &[want]);
    }
}

#[cfg(feature = "standalone")]
#[test]
fn a_write_calling_a_body_that_writes_runs_each_call_as_its_row_reaches_it() {
    // As 18.6 answered each on 28818 (2026-12-03, `tmp/wrong30c/rest.probe`): each call run as the
    // transaction's own as its row reaches it, seeing the rows the write made before it; a
    // DELETE's RETURNING held as a set, its order 18.6's heap's.
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.t (id integer PRIMARY KEY, v integer); \
         CREATE TABLE sq.u (id integer, n bigint); CREATE TABLE sq.w (id integer PRIMARY KEY, v integer); \
         CREATE SEQUENCE sq.dq; \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w'; \
         CREATE FUNCTION sq.cu(a integer) RETURNS bigint LANGUAGE sql AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.u'; \
         CREATE FUNCTION sq.ct(a integer) RETURNS bigint LANGUAGE sql AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.t'; \
         CREATE FUNCTION sq.wt(a integer) RETURNS bigint LANGUAGE sql AS 'INSERT INTO sq.t VALUES (a, a); SELECT count(*) FROM sq.t';";
    let mut w = Snail::open_writing(&written("write-calling", ddl)).unwrap();
    rows(&mut w, "INSERT INTO sq.t VALUES (1, 10), (2, 20), (3, 30)");
    for (sql, want) in [
        ("INSERT INTO sq.u SELECT id, sq.sevw(id) FROM sq.t ORDER BY id", &[][..]),
        ("SELECT * FROM sq.u ORDER BY id", &["1|1", "2|2", "3|3"]),
        ("SELECT count(*) FROM sq.w", &["3"]),
        ("INSERT INTO sq.u SELECT id + 10, sq.cu(id + 10) FROM sq.t ORDER BY id", &[]),
        ("SELECT * FROM sq.u ORDER BY id", &["1|1", "2|2", "3|3", "11|3", "12|4", "13|5"]),
        ("INSERT INTO sq.u VALUES (20, sq.sevw(20)), (21, sq.sevw(21)) RETURNING *", &["20|7", "21|8"]),
        ("UPDATE sq.t SET v = sq.ct(id + 30) RETURNING *", &["1|3", "2|3", "3|3"]),
        ("UPDATE sq.t SET v = sq.wt(id + 40) RETURNING *", &["1|4", "2|5", "3|6"]),
        ("SELECT * FROM sq.t ORDER BY id", &["1|4", "2|5", "3|6", "41|41", "42|42", "43|43"]),
    ] {
        asked(&mut w, sql, want);
    }
    let mut deleted = rows(&mut w, "DELETE FROM sq.t WHERE sq.wt(id + 50) > 0 RETURNING id");
    deleted.sort_by_key(|r| r.parse::<i32>().unwrap());
    assert_eq!(deleted, ["1", "2", "3", "41", "42", "43"]);
    asked(&mut w, "SELECT id FROM sq.t ORDER BY id", &["51", "52", "53", "91", "92", "93"]);
    let e = w.execute("INSERT INTO sq.u SELECT 30, sq.sevw(1)").unwrap_err();
    assert_eq!(e.sqlstate(), Some("23505"), "{e}");
    assert!(e.to_string().starts_with("duplicate key value violates unique constraint \"w_pkey\""), "{e}");
    for (sql, want) in [
        ("SELECT count(*) FROM sq.u", &["8"][..]),
        (
            "INSERT INTO sq.u SELECT id, nextval('sq.dq') + sq.sevw(id + 60) FROM sq.t ORDER BY id RETURNING *",
            &["51|13", "52|15", "53|17", "91|19", "92|21", "93|23"],
        ),
        ("WITH a AS (INSERT INTO sq.u VALUES (70, sq.sevw(70)) RETURNING n) SELECT * FROM a", &["18"]),
        ("UPDATE sq.u SET n = sq.sevw(id + 80) WHERE id < 3 RETURNING *", &["1|19", "2|20"]),
        ("SELECT count(*) FROM sq.w", &["20"]),
    ] {
        asked(&mut w, sql, want);
    }
}

#[cfg(feature = "standalone")]
#[test]
fn every_relation_a_body_names_is_found_when_its_function_is_made() {
    // As 18.6 answered each on 28818 (2026-11-25, `tmp/wrong28/w150.sql`, `w150b.sql`, `w150c.sql`).
    let ddl = "CREATE SCHEMA qb; CREATE TABLE qb.t (id integer PRIMARY KEY, v integer); \
         CREATE TABLE qb.t2 (x integer); CREATE SEQUENCE qb.sq; CREATE TYPE qb.ct AS (a integer); \
         CREATE VIEW qb.vw AS SELECT id FROM qb.t;";
    let mut w = Snail::open_writing(&written("found", ddl)).unwrap();
    rows(&mut w, "SET search_path = qb");
    rows(&mut w, "INSERT INTO t VALUES (1, 10), (2, 20)");
    let relation = |n: &str| ("42P01", format!("relation \"{n}\" does not exist"));
    let column = |n: &str| ("42703", format!("column \"{n}\" does not exist"));
    let of_t = |n: &str| ("42703", format!("column \"{n}\" of relation \"t\" does not exist"));
    let cannot = |n: &str, what: &str| {
        ("42809", format!("cannot open relation \"{n}\"\nDETAIL:  This operation is not supported for {what}."))
    };
    for (sql, (code, words)) in [
        ("CREATE FUNCTION x1() RETURNS integer LANGUAGE sql AS 'SELECT x FROM nosuch'", relation("nosuch")),
        ("CREATE FUNCTION x2() RETURNS integer LANGUAGE sql AS 'SELECT nosuch FROM t'", column("nosuch")),
        ("CREATE FUNCTION ddl1() RETURNS integer LANGUAGE sql AS 'CREATE TABLE nt (x integer); SELECT x FROM nt'", relation("nt")),
        ("CREATE FUNCTION s2() RETURNS integer LANGUAGE sql AS 'SELECT x FROM nosuch; SELECT 1'", relation("nosuch")),
        ("CREATE FUNCTION s3() RETURNS integer LANGUAGE sql AS 'SELECT 1; SELECT x FROM nosuch'", relation("nosuch")),
        ("CREATE FUNCTION w1(a integer) RETURNS integer LANGUAGE sql AS 'INSERT INTO nosuch VALUES (a); SELECT a'", relation("nosuch")),
        ("CREATE FUNCTION y1(a integer) RETURNS integer LANGUAGE sql AS 'SELECT a FROM nosuch.t'", relation("nosuch.t")),
        ("CREATE FUNCTION y2() RETURNS integer LANGUAGE sql AS 'SELECT count(*)::integer FROM t JOIN nosuch n ON n.id = t.id'", relation("nosuch")),
        ("CREATE FUNCTION y3() RETURNS integer LANGUAGE sql AS 'SELECT (SELECT max(x) FROM nosuch)'", relation("nosuch")),
        ("CREATE FUNCTION y4() RETURNS integer LANGUAGE sql AS 'WITH w AS (SELECT x FROM nosuch) SELECT 1'", relation("nosuch")),
        ("CREATE FUNCTION y5() RETURNS SETOF integer LANGUAGE sql AS 'SELECT x FROM nosuch'", relation("nosuch")),
        ("CREATE FUNCTION y6(OUT a integer, OUT b integer) LANGUAGE sql AS 'SELECT x, x FROM nosuch'", relation("nosuch")),
        ("CREATE FUNCTION y8() RETURNS integer LANGUAGE sql IMMUTABLE AS 'SELECT x FROM nosuch'", relation("nosuch")),
        ("CREATE FUNCTION i1() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM t_pkey'", cannot("t_pkey", "indexes")),
        ("CREATE FUNCTION i2() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM ct'", cannot("ct", "composite types")),
        ("CREATE FUNCTION i8() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM public.t'", relation("public.t")),
        ("CREATE FUNCTION o1() RETURNS integer LANGUAGE sql AS 'SELECT nosuch; SELECT x FROM nosuch2'", column("nosuch")),
        ("CREATE FUNCTION o2() RETURNS integer LANGUAGE sql AS 'SELECT x FROM nosuch2; SELECT nosuch'", relation("nosuch2")),
        ("CREATE FUNCTION o3() RETURNS integer LANGUAGE sql AS 'SELECT x FROM nosuch; SELECT ''a''::text'", relation("nosuch")),
        ("CREATE FUNCTION o4() RETURNS integer LANGUAGE sql AS 'SELECT nosuch FROM nosuch2'", relation("nosuch2")),
        ("CREATE FUNCTION o5() RETURNS integer LANGUAGE sql AS 'SELECT 1 FROM t, nosuch'", relation("nosuch")),
        ("CREATE FUNCTION o6() RETURNS integer LANGUAGE sql AS 'SELECT 1 FROM t WHERE nosuch = 1 AND EXISTS (SELECT 1 FROM nosuch2)'", column("nosuch")),
        ("CREATE PROCEDURE p1() LANGUAGE sql AS $$ INSERT INTO nosuch VALUES (1) $$", relation("nosuch")),
        ("CREATE PROCEDURE p2() LANGUAGE sql AS $$ INSERT INTO t VALUES (3, 30); UPDATE nosuch SET a = 1 $$", relation("nosuch")),
        ("CREATE PROCEDURE p3() LANGUAGE sql AS $$ DELETE FROM nosuch $$", relation("nosuch")),
        ("CREATE PROCEDURE p4() LANGUAGE sql AS $$ INSERT INTO t (id, nosuch) VALUES (3, 30) $$", of_t("nosuch")),
        ("CREATE PROCEDURE p5() LANGUAGE sql AS $$ UPDATE t SET v = 1 WHERE nosuch = 2 $$", column("nosuch")),
        ("CREATE PROCEDURE u1() LANGUAGE sql AS 'UPDATE t SET nosuch = 1'", of_t("nosuch")),
        ("CREATE PROCEDURE u2() LANGUAGE sql AS 'DELETE FROM t WHERE nosuch = 1'", column("nosuch")),
        ("CREATE PROCEDURE u3() LANGUAGE sql AS 'DELETE FROM t USING nosuch WHERE true'", relation("nosuch")),
        ("CREATE PROCEDURE u4() LANGUAGE sql AS 'UPDATE t SET v = n.x FROM nosuch n'", relation("nosuch")),
        ("CREATE PROCEDURE u5() LANGUAGE sql AS 'INSERT INTO t SELECT x, x FROM nosuch'", relation("nosuch")),
        ("CREATE PROCEDURE u6() LANGUAGE sql AS 'INSERT INTO t VALUES (nosuch, 1)'", column("nosuch")),
        ("CREATE PROCEDURE u7() LANGUAGE sql AS 'UPDATE t SET v = 1 RETURNING nosuch'", column("nosuch")),
        ("CREATE PROCEDURE u9() LANGUAGE sql AS 'UPDATE t SET nosuch = nosuch2'", column("nosuch2")),
        ("CREATE PROCEDURE u10() LANGUAGE sql AS 'INSERT INTO t (id, v) VALUES (DEFAULT, 1) RETURNING nosuch'", column("nosuch")),
        ("CREATE PROCEDURE u11() LANGUAGE sql AS 'DELETE FROM t WHERE id = 1 RETURNING nosuch'", column("nosuch")),
        ("CREATE PROCEDURE u12() LANGUAGE sql AS 'INSERT INTO nosuch (a) SELECT b FROM nosuch2'", relation("nosuch")),
        ("CREATE PROCEDURE a3() LANGUAGE sql BEGIN ATOMIC INSERT INTO nosuch VALUES (1); END", relation("nosuch")),
        ("CREATE PROCEDURE a4() LANGUAGE sql BEGIN ATOMIC UPDATE t SET nosuch = 1; END", of_t("nosuch")),
        ("CREATE FUNCTION a5() RETURNS integer LANGUAGE sql BEGIN ATOMIC SELECT x FROM nosuch; END", relation("nosuch")),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), unplaced(&e.to_string())), (Some(code), words), "{sql}");
    }
    for sql in [
        "CREATE FUNCTION x3() RETURNS integer LANGUAGE sql AS 'SELECT v FROM t WHERE id = 1'",
        "CREATE FUNCTION ddl2() RETURNS integer LANGUAGE sql AS 'CREATE TABLE nt (x integer); SELECT 1'",
        "CREATE FUNCTION w2(a integer) RETURNS integer LANGUAGE sql AS 'INSERT INTO t VALUES (a, a); SELECT a'",
        "CREATE FUNCTION i3() RETURNS bigint LANGUAGE sql AS 'SELECT last_value FROM sq'",
        "CREATE FUNCTION i4() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM vw'",
        "CREATE FUNCTION i5() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM pg_class'",
        "CREATE FUNCTION i6() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM information_schema.tables'",
        "CREATE FUNCTION i7() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM qb.t'",
        "CREATE FUNCTION i9() RETURNS bigint LANGUAGE sql AS 'WITH w AS (SELECT 1) SELECT count(*) FROM w'",
        "CREATE FUNCTION i10() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM generate_series(1, 3)'",
        "CREATE PROCEDURE u8(a integer) LANGUAGE sql AS 'UPDATE t SET v = a WHERE id = a'",
        "CREATE PROCEDURE u13() LANGUAGE sql AS 'UPDATE t x SET v = 1 WHERE x.id = 1'",
        "CREATE PROCEDURE u14() LANGUAGE sql AS 'INSERT INTO t AS x VALUES (5, 5) RETURNING x.id'",
        "CREATE PROCEDURE u15(a integer) LANGUAGE sql AS 'INSERT INTO t VALUES (a, DEFAULT); DELETE FROM t WHERE id = a'",
        "CREATE FUNCTION g1() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM t2'",
    ] {
        rows(&mut w, sql);
    }
    asked(&mut w, "SELECT x3(), g1()", &["10|0"]);
    // OR REPLACE finds them too, and leaves the function as it was.
    assert_eq!(
        unplaced(&refused(&mut w, "CREATE OR REPLACE FUNCTION x3() RETURNS integer LANGUAGE sql AS 'SELECT x FROM nosuch'")),
        "relation \"nosuch\" does not exist"
    );
    asked(&mut w, "SELECT x3()", &["10"]);
    // A body made over a table since dropped stands, and its call does not find it.
    rows(&mut w, "DROP TABLE t2");
    rows(&mut w, "CREATE FUNCTION g2() RETURNS integer LANGUAGE sql AS 'SELECT 2'");
    let e = unplaced(&refused(&mut w, "SELECT g1()"));
    assert!(e.starts_with("relation \"t2\" does not exist\nCONTEXT:  SQL function \"g1\" "), "{e}");
    // A DDL handed to `write` is read so too.
    let e = Catalog::parse("CREATE SCHEMA qc; CREATE FUNCTION qc.x1() RETURNS integer LANGUAGE sql AS 'SELECT x FROM qc.nosuch';")
        .err()
        .expect("the DDL was taken");
    assert_eq!((e.sqlstate(), unplaced(&e.to_string())), (Some("42P01"), "relation \"qc.nosuch\" does not exist".to_string()));
}

/// The procedures `tmp/sqlfn26/q2.sql` and `q4.sql` asked 18.6 of, in one snail of schema ms.
#[cfg(feature = "standalone")]
const PROCEDURES: &str = "CREATE SCHEMA ms; CREATE TABLE ms.t (id integer PRIMARY KEY, v integer); \
     CREATE PROCEDURE ms.ins(a integer, b integer DEFAULT 0) LANGUAGE sql AS $$ INSERT INTO ms.t VALUES (a, b); INSERT INTO ms.t VALUES (a + 100, b) $$; \
     CREATE PROCEDURE ms.io(INOUT x integer, OUT y text) LANGUAGE sql AS $$ SELECT x * 2, 'y' || x $$; \
     CREATE PROCEDURE ms.io2(INOUT x integer) LANGUAGE sql BEGIN ATOMIC SELECT x + 1; END; \
     CREATE PROCEDURE ms.upd(d integer) LANGUAGE sql AS $$ UPDATE ms.t SET v = v + d WHERE id < 3; DELETE FROM ms.t WHERE id > 100 $$; \
     CREATE PROCEDURE ms.seen() LANGUAGE sql AS $$ INSERT INTO ms.t VALUES (50, 0); UPDATE ms.t SET v = (SELECT count(*) FROM ms.t) WHERE id = 50 $$; \
     CREATE PROCEDURE ms.nothing() LANGUAGE sql AS $$ $$; \
     CREATE PROCEDURE ms.sel() LANGUAGE sql AS $$ SELECT 1 $$; \
     CREATE PROCEDURE ms.none_(INOUT x integer) LANGUAGE sql AS $$ SELECT x FROM ms.t WHERE false $$; \
     CREATE PROCEDURE ms.cm() LANGUAGE sql AS $$ INSERT INTO ms.t VALUES (300, 0); COMMIT $$; \
     CREATE PROCEDURE ms.sp() LANGUAGE sql AS $$ SAVEPOINT a $$; \
     CREATE PROCEDURE ms.nest() LANGUAGE sql AS $$ CALL ms.ins(500, 5) $$; \
     CREATE FUNCTION ms.f(a integer) RETURNS integer LANGUAGE sql RETURN a;";

/// PostgreSQL's words for a CALL no procedure takes, with their HINT.
#[cfg(feature = "standalone")]
fn no_procedure(call: &str) -> String {
    format!(
        "procedure {call} does not exist\nHINT:  No procedure matches the given name and argument \
         types. You might need to add explicit type casts."
    )
}

#[cfg(feature = "standalone")]
#[test]
fn a_procedure_runs_its_statements_in_turn_as_the_call_s_work_in_its_transaction() {
    // As 18.6 answered each on 28818 (2026-11-23 and 2026-11-24, `tmp/sqlfn26/q2.sql`, `q4.sql`).
    let mut w = Snail::open_writing(&written("procedures", PROCEDURES)).unwrap();
    rows(&mut w, "INSERT INTO ms.t VALUES (1, 10), (2, 20)");
    for call in ["CALL ms.ins(4, 40)", "CALL ms.ins(5)", "CALL ms.ins(b => 1, a => 6)"] {
        let done = w.execute(call).unwrap_or_else(|e| panic!("{call}: {e}"));
        assert_eq!((done.statement, done.answer.is_none()), ("CALL", true), "{call}");
    }
    let eight = ["1|10", "2|20", "4|40", "5|0", "6|1", "104|40", "105|0", "106|1"];
    asked(&mut w, "SELECT * FROM ms.t ORDER BY id", &eight);
    // Outside a block a failure takes the CALL back whole, its first statement's row among it.
    let duplicate = |k: i32, at: u8| {
        format!(
            "duplicate key value violates unique constraint \"t_pkey\"\nDETAIL:  Key (id)=({k}) already \
             exists.\nCONTEXT:  SQL function \"ins\" statement {at}"
        )
    };
    assert_eq!(refused(&mut w, "CALL ms.ins(1, 1)"), duplicate(1, 1));
    assert_eq!(refused(&mut w, "CALL ms.ins(-99)"), duplicate(1, 2));
    asked(&mut w, "SELECT * FROM ms.t ORDER BY id", &eight);
    // Inside one it fails the block.
    rows(&mut w, "BEGIN");
    rows(&mut w, "CALL ms.ins(7, 7)");
    asked(&mut w, "SELECT count(*) FROM ms.t", &["10"]);
    assert_eq!(refused(&mut w, "CALL ms.ins(-99)"), duplicate(1, 2));
    assert_eq!(
        refused(&mut w, "SELECT 1"),
        "current transaction is aborted, commands ignored until end of transaction block"
    );
    rows(&mut w, "ROLLBACK");
    asked(&mut w, "SELECT count(*) FROM ms.t", &["8"]);
    // Its INOUT and OUT parameters its answer, an OUT one given any value of its type.
    for (call, want) in [
        ("CALL ms.io(3, NULL)", "6|y3"),
        ("CALL ms.io(3, 'q')", "6|y3"),
        ("CALL ms.io(x => 4, y => NULL)", "8|y4"),
        ("CALL ms.io(y => NULL, x => 5)", "10|y5"),
        ("CALL ms.io2(5)", "6"),
    ] {
        asked(&mut w, call, &[want]);
    }
    let done = w.execute("CALL ms.io(3, NULL)").unwrap();
    let names: Vec<String> = done.answer.unwrap().schema().fields().iter().map(|f| f.name().clone()).collect();
    assert_eq!(names, ["x", "y"]);
    for call in ["CALL ms.nothing()", "CALL ms.sel()", "CALL ms.upd(5)", "CALL ms.seen()", "CALL ms.nest()"] {
        assert_eq!(rows(&mut w, call), Vec::<String>::new(), "{call}");
    }
    asked(
        &mut w,
        "SELECT * FROM ms.t ORDER BY id",
        &["1|15", "2|25", "4|40", "5|0", "6|1", "50|6", "500|5", "600|5"],
    );
    for (call, want) in [
        ("CALL ms.io(3)", no_procedure("ms.io(integer)")),
        ("CALL ms.io(3, 1 / 0)", no_procedure("ms.io(integer, integer)")),
        ("CALL ms.nope(1)", no_procedure("ms.nope(integer)")),
        ("CALL ms.f(1)", "ms.f(integer) is not a procedure\nHINT:  To call a function, use SELECT.".into()),
        ("SELECT ms.io2(5)", "ms.io2(integer) is a procedure\nHINT:  To call a procedure, use CALL.".into()),
        ("SELECT * FROM ms.io2(5)", "ms.io2(integer) is a procedure\nHINT:  To call a procedure, use CALL.".into()),
        ("CALL ms.none_(1)", "procedure returned null record".into()),
        ("CALL ms.cm()", "COMMIT is not allowed in an SQL function".into()),
        ("CALL ms.sp()", "SAVEPOINT is not allowed in an SQL function".into()),
    ] {
        assert_eq!(refused(&mut w, call), want, "{call}");
    }
    let codes: Vec<Option<&str>> = ["CALL ms.io(3)", "CALL ms.f(1)", "SELECT ms.io2(5)", "CALL ms.cm()"]
        .into_iter()
        .map(|call| w.execute(call).unwrap_err().sqlstate())
        .collect();
    assert_eq!(codes, [Some("42883"), Some("42809"), Some("42809"), Some("0A000")]);
    // The COMMIT's CALL took back the row its first statement wrote.
    asked(&mut w, "SELECT count(*) FROM ms.t WHERE id = 300", &["0"]);
}

#[cfg(feature = "standalone")]
#[test]
fn a_procedure_is_made_printed_and_dropped_as_postgresql_makes_prints_and_drops_it() {
    // As 18.6 answered each on 28818 (2026-11-23 and 2026-11-24, `tmp/sqlfn26/q2.sql`, `q4.sql`).
    let mut w = Snail::open_writing(&written("procedures-made", PROCEDURES)).unwrap();
    let mismatch = "return type mismatch in function declared to return record\nDETAIL:  ";
    for (sql, want) in [
        ("CREATE PROCEDURE ms.p1() LANGUAGE sql STABLE AS $$ SELECT 1 $$", "invalid attribute in procedure definition".to_string()),
        ("CREATE PROCEDURE ms.p2() LANGUAGE sql STRICT AS $$ SELECT 1 $$", "invalid attribute in procedure definition".into()),
        (
            "CREATE PROCEDURE ms.p3() LANGUAGE sql RETURNS NULL ON NULL INPUT AS $$ SELECT 1 $$",
            "invalid attribute in procedure definition".into(),
        ),
        ("CREATE PROCEDURE ms.p5() RETURNS void LANGUAGE sql AS $$ SELECT 1 $$", "syntax error at or near \"void\"".into()),
        (
            "CREATE PROCEDURE ms.r1() RETURNS integer LANGUAGE sql AS $$ SELECT 1 $$",
            "syntax error at or near \"integer\"".into(),
        ),
        (
            "CREATE PROCEDURE ms.p7(INOUT a integer) LANGUAGE sql AS $$ SELECT 'x' $$",
            format!("{mismatch}Final statement returns text instead of integer at column 1.\nCONTEXT:  SQL function \"p7\""),
        ),
        (
            "CREATE PROCEDURE ms.p8(INOUT a integer, OUT b integer) LANGUAGE sql AS $$ SELECT 1 $$",
            format!("{mismatch}Final statement returns too few columns.\nCONTEXT:  SQL function \"p8\""),
        ),
        (
            "CREATE OR REPLACE FUNCTION ms.ins(a integer, b integer) RETURNS integer LANGUAGE sql RETURN 1",
            "cannot change routine kind\nDETAIL:  \"ins\" is a procedure.".into(),
        ),
        (
            "CREATE OR REPLACE PROCEDURE ms.f(a integer) LANGUAGE sql AS 'SELECT 1'",
            "cannot change routine kind\nDETAIL:  \"f\" is a function.".into(),
        ),
        (
            "CREATE PROCEDURE ms.ins(a integer, b integer) LANGUAGE sql AS $$ SELECT 1 $$",
            "function \"ins\" already exists with same argument types".into(),
        ),
    ] {
        assert_eq!(refused(&mut w, sql), want, "{sql}");
    }
    let codes: Vec<Option<&str>> = [
        "CREATE PROCEDURE ms.p1() LANGUAGE sql STABLE AS $$ SELECT 1 $$",
        "CREATE PROCEDURE ms.p5() RETURNS void LANGUAGE sql AS $$ SELECT 1 $$",
        "CREATE OR REPLACE PROCEDURE ms.f(a integer) LANGUAGE sql AS 'SELECT 1'",
    ]
    .into_iter()
    .map(|sql| w.execute(sql).unwrap_err().sqlstate())
    .collect();
    assert_eq!(codes, [Some("42P13"), Some("42601"), Some("42809")]);
    rows(&mut w, "CREATE PROCEDURE ms.p4() LANGUAGE sql SECURITY DEFINER AS $$ SELECT 1 $$");
    rows(&mut w, "CREATE PROCEDURE ms.p6(a integer) LANGUAGE sql AS $$ SELECT a, a $$");
    rows(&mut w, "CALL ms.p6(1)");
    rows(&mut w, "CREATE OR REPLACE PROCEDURE ms.sel() LANGUAGE sql AS $$ SELECT 2 $$");
    asked(
        &mut w,
        "SELECT proname, prokind, prorettype::regtype, proargtypes::regtype[], proallargtypes::regtype[], proargmodes \
         FROM pg_proc WHERE pronamespace = 'ms'::regnamespace AND proname IN ('ins', 'io', 'io2', 'nothing', 'f') ORDER BY 1",
        &[
            "f|f|integer|[0:0]={integer}|NULL|NULL",
            "ins|p|void|[0:1]={integer,integer}|NULL|NULL",
            "io|p|record|[0:0]={integer}|{integer,text}|{b,o}",
            "io2|p|record|[0:0]={integer}|{integer}|{b}",
            "nothing|p|void|{}|NULL|NULL",
        ],
    );
    asked(
        &mut w,
        "SELECT pg_get_functiondef('ms.ins'::regproc)",
        &["CREATE OR REPLACE PROCEDURE ms.ins(IN a integer, IN b integer DEFAULT 0)\n LANGUAGE sql\nAS $procedure$ INSERT INTO ms.t VALUES (a, b); INSERT INTO ms.t VALUES (a + 100, b) $procedure$\n"],
    );
    asked(
        &mut w,
        "SELECT pg_get_functiondef('ms.io'::regproc)",
        &["CREATE OR REPLACE PROCEDURE ms.io(INOUT x integer, OUT y text)\n LANGUAGE sql\nAS $procedure$ SELECT x * 2, 'y' || x $procedure$\n"],
    );
    asked(
        &mut w,
        "SELECT pg_get_function_arguments('ms.io'::regproc), pg_get_function_result('ms.io'::regproc), \
         pg_get_function_identity_arguments('ms.io'::regproc)",
        &["INOUT x integer, OUT y text|NULL|INOUT x integer, OUT y text"],
    );
    for (sql, want) in [
        ("DROP FUNCTION ms.ins(integer, integer)", "ms.ins(integer, integer) is not a function"),
        ("DROP PROCEDURE ms.f(integer)", "ms.f(integer) is not a procedure"),
        ("DROP FUNCTION ms.io", "could not find a function named \"ms.io\""),
        ("DROP PROCEDURE ms.nosuch", "could not find a procedure named \"ms.nosuch\""),
        ("DROP PROCEDURE ms.io(integer, integer)", "procedure ms.io(integer, integer) does not exist"),
    ] {
        assert_eq!(refused(&mut w, sql), want, "{sql}");
    }
    // A list written with no mode names a procedure's every parameter too.
    rows(&mut w, "DROP PROCEDURE ms.io(integer, text)");
    for (sql, want) in [
        ("DROP PROCEDURE IF EXISTS ms.io(integer, text)", "NOTICE:  procedure ms.io(pg_catalog.int4,text) does not exist, skipping"),
        ("DROP ROUTINE IF EXISTS ms.io(integer, text)", "NOTICE:  routine ms.io(pg_catalog.int4,text) does not exist, skipping"),
        ("DROP FUNCTION IF EXISTS ms.io(integer, text)", "NOTICE:  function ms.io(pg_catalog.int4,text) does not exist, skipping"),
        ("DROP PROCEDURE IF EXISTS ms.nosuch", "NOTICE:  procedure ms.nosuch() does not exist, skipping"),
    ] {
        assert_eq!(w.execute(sql).unwrap().notices, [want], "{sql}");
    }
    for sql in ["DROP PROCEDURE ms.io2(integer)", "DROP PROCEDURE ms.nothing", "DROP ROUTINE ms.sel()", "DROP ROUTINE ms.f(integer)"] {
        rows(&mut w, sql);
    }
    asked(
        &mut w,
        "SELECT proname FROM pg_proc WHERE pronamespace = 'ms'::regnamespace AND proname IN ('io', 'io2', 'nothing', 'sel', 'f')",
        &[],
    );
}

#[cfg(feature = "standalone")]
#[test]
fn a_begin_atomic_body_that_writes_is_printed_depended_on_and_called_as_postgresql_keeps_it() {
    // As 18.6 answered each on 28818 (2026-11-25, `tmp/wrong28/w151t.sql`).
    let ddl = "CREATE SCHEMA ms; CREATE TABLE ms.t (id integer PRIMARY KEY, v integer DEFAULT 7, w text); \
         CREATE TABLE ms.u (k integer, n integer);";
    let mut w = Snail::open_writing(&written("atomic-writes", ddl)).unwrap();
    rows(&mut w, "INSERT INTO ms.t VALUES (1, 10, 'a'), (2, 20, 'b')");
    rows(&mut w, "INSERT INTO ms.u VALUES (1, 100), (2, 200)");
    let made: &[(&str, &str)] = &[
        (
            "CREATE PROCEDURE ms.p9() LANGUAGE sql BEGIN ATOMIC INSERT INTO ms.t VALUES (400, 4); END",
            "CREATE OR REPLACE PROCEDURE ms.p9()\n LANGUAGE sql\nBEGIN ATOMIC\n INSERT INTO ms.t (id, v)\n   VALUES (400, 4);\nEND\n",
        ),
        (
            "CREATE PROCEDURE ms.p10(a integer) LANGUAGE sql BEGIN ATOMIC INSERT INTO ms.t (id) VALUES (a); UPDATE ms.t SET v = v + a, w = 'z' WHERE id = a; DELETE FROM ms.t WHERE id > 1000; END",
            "CREATE OR REPLACE PROCEDURE ms.p10(IN a integer)\n LANGUAGE sql\nBEGIN ATOMIC\n INSERT INTO ms.t (id)\n   VALUES (p10.a);\n UPDATE ms.t SET v = (t.v + p10.a), w = 'z'::text\n   WHERE (t.id = p10.a);\n DELETE FROM ms.t\n   WHERE (t.id > 1000);\nEND\n",
        ),
        (
            "CREATE PROCEDURE ms.p11() LANGUAGE sql BEGIN ATOMIC INSERT INTO ms.t SELECT k + 10, n FROM ms.u WHERE k < 3; END",
            "CREATE OR REPLACE PROCEDURE ms.p11()\n LANGUAGE sql\nBEGIN ATOMIC\n INSERT INTO ms.t (id, v)  SELECT (u.k + 10),\n             u.n\n            FROM ms.u\n           WHERE (u.k < 3);\nEND\n",
        ),
        (
            "CREATE PROCEDURE ms.p12() LANGUAGE sql BEGIN ATOMIC UPDATE ms.t SET v = u.n FROM ms.u WHERE u.k = t.id; DELETE FROM ms.t USING ms.u WHERE u.k = t.id AND u.n > 1000; END",
            "CREATE OR REPLACE PROCEDURE ms.p12()\n LANGUAGE sql\nBEGIN ATOMIC\n UPDATE ms.t SET v = u.n\n    FROM ms.u\n   WHERE (u.k = t.id);\n DELETE FROM ms.t\n    USING ms.u\n   WHERE ((u.k = t.id) AND (u.n > 1000));\nEND\n",
        ),
        (
            "CREATE PROCEDURE ms.p13() LANGUAGE sql BEGIN ATOMIC INSERT INTO ms.t VALUES (500, DEFAULT, 'q'), (501, 5, NULL); END",
            "CREATE OR REPLACE PROCEDURE ms.p13()\n LANGUAGE sql\nBEGIN ATOMIC\n INSERT INTO ms.t (id, v, w) VALUES (500,DEFAULT,'q'::text), (501,5,NULL::text);\nEND\n",
        ),
        (
            "CREATE FUNCTION ms.f14(a integer) RETURNS integer LANGUAGE sql BEGIN ATOMIC INSERT INTO ms.u VALUES (a, a); SELECT a * 2; END",
            "CREATE OR REPLACE FUNCTION ms.f14(a integer)\n RETURNS integer\n LANGUAGE sql\nBEGIN ATOMIC\n INSERT INTO ms.u (k, n)\n   VALUES (f14.a, f14.a);\n SELECT (a * 2);\nEND\n",
        ),
        (
            "CREATE PROCEDURE ms.p16(a integer) LANGUAGE sql BEGIN ATOMIC UPDATE ms.t x SET v = a WHERE x.id = 1 RETURNING x.id, v; END",
            "CREATE OR REPLACE PROCEDURE ms.p16(IN a integer)\n LANGUAGE sql\nBEGIN ATOMIC\n UPDATE ms.t x SET v = p16.a\n   WHERE (x.id = 1)\n   RETURNING x.id,\n     x.v;\nEND\n",
        ),
        (
            "CREATE PROCEDURE ms.p17() LANGUAGE sql BEGIN ATOMIC INSERT INTO ms.u (n, k) VALUES (1, 2); END",
            "CREATE OR REPLACE PROCEDURE ms.p17()\n LANGUAGE sql\nBEGIN ATOMIC\n INSERT INTO ms.u (n, k)\n   VALUES (1, 2);\nEND\n",
        ),
        (
            "CREATE PROCEDURE ms.p19() LANGUAGE sql BEGIN ATOMIC INSERT INTO ms.t VALUES (700, DEFAULT); UPDATE ms.t SET w = DEFAULT, v = 3 WHERE id = 700; INSERT INTO ms.t DEFAULT VALUES; END",
            "CREATE OR REPLACE PROCEDURE ms.p19()\n LANGUAGE sql\nBEGIN ATOMIC\n INSERT INTO ms.t (id, v)\n   VALUES (700, DEFAULT);\n UPDATE ms.t SET w = DEFAULT, v = 3\n   WHERE (t.id = 700);\n INSERT INTO ms.t DEFAULT VALUES;\nEND\n",
        ),
    ];
    for (create, _) in made {
        rows(&mut w, create);
    }
    for (create, printed) in made {
        let name = create.split_whitespace().nth(2).unwrap().split('(').next().unwrap();
        asked(&mut w, &format!("SELECT pg_get_functiondef('{name}'::regproc)"), &[printed]);
    }
    asked(
        &mut w,
        "SELECT p.proname || '|' || d.refobjid::regclass || '|' || d.refobjsubid FROM pg_depend d JOIN pg_proc p \
         ON d.classid = 'pg_proc'::regclass AND d.objid = p.oid WHERE p.pronamespace = 'ms'::regnamespace \
         AND d.refclassid = 'pg_class'::regclass ORDER BY 1",
        &[
            "f14|ms.u|1", "f14|ms.u|2", "p10|ms.t|1", "p10|ms.t|2", "p10|ms.t|3", "p11|ms.t|1", "p11|ms.t|2",
            "p11|ms.u|1", "p11|ms.u|2", "p12|ms.t|1", "p12|ms.t|2", "p12|ms.u|1", "p12|ms.u|2", "p13|ms.t|1",
            "p13|ms.t|2", "p13|ms.t|3", "p16|ms.t|1", "p16|ms.t|2", "p17|ms.u|1", "p17|ms.u|2", "p19|ms.t|1",
            "p19|ms.t|2", "p19|ms.t|3", "p9|ms.t|1", "p9|ms.t|2",
        ],
    );
    for call in ["CALL ms.p9()", "CALL ms.p10(3)", "CALL ms.p13()", "CALL ms.p17()"] {
        rows(&mut w, call);
    }
    asked(&mut w, "SELECT * FROM ms.t ORDER BY id", &["1|10|a", "2|20|b", "3|10|z", "400|4|NULL", "500|7|q", "501|5|NULL"]);
    asked(&mut w, "SELECT * FROM ms.u ORDER BY k, n", &["1|100", "2|1", "2|200"]);
    assert_eq!(
        refused(&mut w, "DROP TABLE ms.u"),
        "cannot drop table ms.u because other objects depend on it\nDETAIL:  function ms.p11() depends on \
         table ms.u\nfunction ms.p12() depends on table ms.u\nfunction ms.f14(integer) depends on table ms.u\n\
         function ms.p17() depends on table ms.u\nHINT:  Use DROP ... CASCADE to drop the dependent objects too."
    );
}

#[cfg(feature = "standalone")]
#[test]
fn functions_of_one_name_in_a_schema_are_chosen_by_their_arguments_types() {
    // As 18.6 answered each on 28818 (2026-11-23 and 2026-11-24, `tmp/sqlfn26/q3.sql`, `q5.sql`).
    let ddl = "CREATE SCHEMA ov; \
         CREATE FUNCTION ov.f(a integer) RETURNS integer LANGUAGE sql RETURN a + 1; \
         CREATE FUNCTION ov.f(a text) RETURNS text LANGUAGE sql RETURN a || '!'; \
         CREATE FUNCTION ov.f(a integer, b integer) RETURNS integer LANGUAGE sql RETURN a * b; \
         CREATE FUNCTION ov.g(a bigint) RETURNS text LANGUAGE sql RETURN 'big'; \
         CREATE FUNCTION ov.g(a numeric) RETURNS text LANGUAGE sql RETURN 'num'; \
         CREATE FUNCTION ov.h(a integer, b integer DEFAULT 0) RETURNS integer LANGUAGE sql RETURN a + b; \
         CREATE FUNCTION ov.h(a integer) RETURNS integer LANGUAGE sql RETURN a; \
         CREATE PROCEDURE ov.pp(a integer) LANGUAGE sql AS $$ SELECT 1 $$; \
         CREATE PROCEDURE ov.pp(a text) LANGUAGE sql AS $$ SELECT 2 $$; \
         CREATE PROCEDURE ov.pq(a bigint) LANGUAGE sql AS $$ SELECT 1 $$; \
         CREATE PROCEDURE ov.pq(a numeric) LANGUAGE sql AS $$ SELECT 2 $$;";
    let mut w = Snail::open_writing(&written("overloads", ddl)).unwrap();
    rows(&mut w, "SET search_path = ov");
    rows(&mut w, "CREATE VIEW vf AS SELECT f(1) AS a, f('z') AS b");
    let cases: &[(&str, &[&str])] = &[
        ("SELECT f(1), f('x'), f(2, 3), f(1::smallint), f('7'::text)", &["2|x!|6|2|7!"]),
        ("SELECT f(a => 4), f(a => 'y')", &["5|y!"]),
        ("SELECT g(1::bigint), g(1.5), g(10000000000)", &["big|num|big"]),
        ("SELECT h(1, 2)", &["3"]),
        (
            "SELECT proname, proargtypes::regtype[] FROM pg_proc WHERE pronamespace = 'ov'::regnamespace \
             AND prokind = 'f' ORDER BY proname, oid",
            &[
                "f|[0:0]={integer}",
                "f|[0:0]={text}",
                "f|[0:1]={integer,integer}",
                "g|[0:0]={bigint}",
                "g|[0:0]={numeric}",
                "h|[0:1]={integer,integer}",
                "h|[0:0]={integer}",
            ],
        ),
        (
            "SELECT 'f(integer)'::regprocedure, 'f(text)'::regprocedure, 'f(integer,integer)'::regprocedure::oid > 0",
            &["f(integer)|f(text)|t"],
        ),
        ("SELECT * FROM vf", &["2|z!"]),
        ("SELECT pg_get_viewdef('vf'::regclass)", &[" SELECT f(1) AS a,\n    f('z'::text) AS b;"]),
        // A view named by text, found along the search path.
        ("SELECT pg_get_viewdef('vf')", &[" SELECT f(1) AS a,\n    f('z'::text) AS b;"]),
        ("SELECT pg_get_viewdef('ov.vf') = pg_get_viewdef('\"vf\"'), pg_get_viewdef('VF') = pg_get_viewdef('vf')", &["t|t"]),
    ];
    for (sql, want) in cases {
        asked(&mut w, sql, want);
    }
    let unchosen = |call: &str| {
        format!(
            "function {call} is not unique\nHINT:  Could not choose a best candidate function. You \
             might need to add explicit type casts."
        )
    };
    for (sql, want) in [
        ("SELECT f(1.5)", no_function("f(numeric)")),
        ("SELECT pg_get_viewdef('nosuch')", "relation \"nosuch\" does not exist".into()),
        ("SELECT pg_get_viewdef('public.vf')", "relation \"public.vf\" does not exist".into()),
        ("SELECT g(1)", unchosen("g(integer)")),
        ("SELECT h(1)", unchosen("h(integer)")),
        ("SELECT 'f'::regproc", "more than one function named \"f\"".into()),
        (
            "DROP FUNCTION f",
            "function name \"f\" is not unique\nHINT:  Specify the argument list to select the \
             function unambiguously."
                .into(),
        ),
        (
            "DROP FUNCTION f(text)",
            "cannot drop function f(text) because other objects depend on it\nDETAIL:  view vf depends on \
             function f(text)\nHINT:  Use DROP ... CASCADE to drop the dependent objects too."
                .into(),
        ),
        ("DROP FUNCTION f(integer, integer), f(bigint)", "function f(bigint) does not exist".into()),
        (
            "CALL pq(1)",
            "procedure pq(integer) is not unique\nHINT:  Could not choose a best candidate procedure. \
             You might need to add explicit type casts."
                .into(),
        ),
        (
            "DROP PROCEDURE pp",
            "procedure name \"pp\" is not unique\nHINT:  Specify the argument list to select the \
             procedure unambiguously."
                .into(),
        ),
    ] {
        assert_eq!(refused(&mut w, sql), want, "{sql}");
    }
    let codes: Vec<Option<&str>> = ["SELECT g(1)", "SELECT 'f'::regproc", "DROP FUNCTION f", "CALL pq(1)"]
        .into_iter()
        .map(|sql| w.execute(sql).unwrap_err().sqlstate())
        .collect();
    assert_eq!(codes, [Some("42725"); 4]);
    assert_eq!(
        w.execute("DROP FUNCTION IF EXISTS f(bigint)").unwrap().notices,
        ["NOTICE:  function f(pg_catalog.int8) does not exist, skipping"]
    );
    for call in ["CALL pp(1)", "CALL pp('x')"] {
        rows(&mut w, call);
    }
    // OR REPLACE replaces the one of its arguments' types alone.
    rows(&mut w, "CREATE OR REPLACE FUNCTION f(a text) RETURNS text LANGUAGE sql RETURN a || '?'");
    asked(&mut w, "SELECT f('x'), f(1), f(2, 3)", &["x?|2|6"]);
    assert_eq!(
        refused(&mut w, "CREATE FUNCTION f(a text) RETURNS text LANGUAGE sql RETURN a"),
        "function \"f\" already exists with same argument types"
    );
}

#[cfg(feature = "standalone")]
#[test]
fn a_function_s_other_clauses_are_read_held_and_printed_as_postgresql_reads_holds_and_prints_them() {
    // As 18.6 answered each on 28818 (2026-11-23, `tmp/sqlfn26/q3.sql`), its session under
    // Europe/Lisbon.
    let ddl = "CREATE SCHEMA ov; \
         CREATE FUNCTION ov.c1(a integer) RETURNS integer LANGUAGE sql COST 5 RETURN a; \
         CREATE FUNCTION ov.c2(a integer) RETURNS integer LANGUAGE sql SECURITY DEFINER RETURN a + 1; \
         CREATE FUNCTION ov.c3(a integer) RETURNS text LANGUAGE sql SET search_path = pg_catalog AS 'SELECT current_setting(''search_path'')'; \
         CREATE FUNCTION ov.c4(a integer) RETURNS integer LANGUAGE sql LEAKPROOF IMMUTABLE RETURN a; \
         CREATE FUNCTION ov.c5(a integer) RETURNS SETOF integer LANGUAGE sql ROWS 5 AS 'SELECT a'; \
         CREATE FUNCTION ov.c7(a integer) RETURNS integer LANGUAGE sql PARALLEL SAFE STRICT STABLE RETURN a; \
         CREATE FUNCTION ov.c8(a integer) RETURNS integer LANGUAGE sql WINDOW AS 'SELECT a'; \
         CREATE FUNCTION ov.c10(a integer) RETURNS integer LANGUAGE sql EXTERNAL SECURITY INVOKER CALLED ON NULL INPUT NOT LEAKPROOF VOLATILE COST 1 RETURN a; \
         CREATE FUNCTION ov.c16(a integer) RETURNS text LANGUAGE sql SET TimeZone = 'Asia/Tokyo' AS 'SELECT current_setting(''TimeZone'')';";
    let mut w = Snail::open_writing(&written("clauses", ddl)).unwrap();
    rows(&mut w, "SET search_path = ov");
    rows(&mut w, "SET TimeZone = 'Europe/Lisbon'");
    // The setting is held through the call and put back after it.
    asked(
        &mut w,
        "SELECT c1(1), c2(1), c3(1), c4(1), c7(1), c16(1), current_setting('TimeZone') AS tz",
        &["1|2|pg_catalog|1|1|Asia/Tokyo|Europe/Lisbon"],
    );
    asked(&mut w, "SELECT * FROM c5(3)", &["3"]);
    asked(
        &mut w,
        "SELECT proname, procost, prorows, prosecdef, proleakproof, proconfig, proparallel, provolatile, proisstrict \
         FROM pg_proc WHERE pronamespace = 'ov'::regnamespace AND proname ~ '^c' ORDER BY proname",
        &[
            "c1|5|0|f|f|NULL|u|v|f",
            "c10|1|0|f|f|NULL|u|v|f",
            "c16|100|0|f|f|{TimeZone=Asia/Tokyo}|u|v|f",
            "c2|100|0|t|f|NULL|u|v|f",
            "c3|100|0|f|f|{search_path=pg_catalog}|u|v|f",
            "c4|100|0|f|t|NULL|u|i|f",
            "c5|100|5|f|f|NULL|u|v|f",
            "c7|100|0|f|f|NULL|s|s|t",
            "c8|100|0|f|f|NULL|u|v|f",
        ],
    );
    let def = |name: &str, between: &str, body: &str| {
        format!("CREATE OR REPLACE FUNCTION ov.{name}(a integer)\n RETURNS {between}\n{body}\n")
    };
    for (f, want) in [
        ("c2", def("c2", "integer\n LANGUAGE sql\n SECURITY DEFINER", "RETURN (a + 1)")),
        (
            "c3",
            def(
                "c3",
                "text\n LANGUAGE sql\n SET search_path TO 'pg_catalog'",
                "AS $function$SELECT current_setting('search_path')$function$",
            ),
        ),
        ("c5", def("c5", "SETOF integer\n LANGUAGE sql\n ROWS 5", "AS $function$SELECT a$function$")),
        ("c1", def("c1", "integer\n LANGUAGE sql\n COST 5", "RETURN a")),
        ("c4", def("c4", "integer\n LANGUAGE sql\n IMMUTABLE LEAKPROOF", "RETURN a")),
        ("c7", def("c7", "integer\n LANGUAGE sql\n STABLE PARALLEL SAFE STRICT", "RETURN a")),
    ] {
        asked(&mut w, &format!("SELECT pg_get_functiondef('{f}'::regproc)"), &[want.as_str()]);
    }
    for (sql, want) in [
        (
            "CREATE FUNCTION c6(a integer) RETURNS integer LANGUAGE sql ROWS 5 AS 'SELECT a'",
            "ROWS is not applicable when function does not return a set",
        ),
        (
            "CREATE FUNCTION c9(a integer) RETURNS integer LANGUAGE sql SUPPORT nosuch AS 'SELECT a'",
            "function nosuch(internal) does not exist",
        ),
        ("CREATE FUNCTION c11(a integer) RETURNS integer LANGUAGE sql COST 0 RETURN a", "COST must be positive"),
        (
            "CREATE FUNCTION c12(a integer) RETURNS SETOF integer LANGUAGE sql ROWS 0 AS 'SELECT a'",
            "ROWS must be positive",
        ),
        (
            "CREATE FUNCTION c14(a integer) RETURNS integer LANGUAGE sql STABLE IMMUTABLE AS 'SELECT a'",
            "conflicting or redundant options",
        ),
        (
            "CREATE FUNCTION c15(a integer) RETURNS integer LANGUAGE sql TRANSFORM FOR TYPE integer AS 'SELECT a'",
            "transform for type integer language \"sql\" does not exist",
        ),
        ("SELECT c8(1)", "window function c8 requires an OVER clause"),
    ] {
        assert_eq!(refused(&mut w, sql), want, "{sql}");
    }
}

#[cfg(feature = "standalone")]
#[test]
fn a_function_s_set_of_a_setting_of_its_own_names_it_across_its_periods_as_18_6_reads_it() {
    // As 18.6 answered each on 28818 (2026-12-07, `tmp/p33t/w317t.sql`; 2026-12-08, `tmp/p33z/w317h.sql`,
    // one session).
    let ddl = "CREATE SCHEMA os; \
         CREATE FUNCTION os.d1() RETURNS text LANGUAGE sql SET my.y = '1' AS 'SELECT current_setting(''my.y'')'; \
         CREATE FUNCTION os.d2() RETURNS text LANGUAGE sql SET a.b.c TO 4 AS 'SELECT current_setting(''a.b.c'')'; \
         CREATE FUNCTION os.d3() RETURNS integer LANGUAGE sql SET \"Mu\".\"Y\" = 3 AS 'SELECT 1'; \
         CREATE FUNCTION os.d4() RETURNS integer LANGUAGE sql SET a.b.c = DEFAULT SET my.z = 'q' AS 'SELECT 1'; \
         CREATE FUNCTION os.d5() RETURNS integer LANGUAGE sql SET \"a.b\" = 'q' AS 'SELECT 1'; \
         CREATE FUNCTION os.d6() RETURNS integer LANGUAGE sql SET \"Mv\".Z = a SET mv.z = b AS 'SELECT 1';";
    let mut w = Snail::open_writing(&written("dotted", ddl)).unwrap();
    asked(
        &mut w,
        "SELECT os.d1(), os.d2(), current_setting('my.y', true) IS NULL OR current_setting('my.y', true) = ''",
        &["1|4|t"],
    );
    asked(
        &mut w,
        "SELECT proname, proconfig FROM pg_proc WHERE pronamespace = 'os'::regnamespace ORDER BY proname",
        &["d1|{my.y=1}", "d2|{a.b.c=4}", "d3|{Mu.Y=3}", "d4|{my.z=q}", "d5|{a.b=q}", "d6|{Mv.z=b}"],
    );
    asked(
        &mut w,
        "SELECT pg_get_functiondef('os.d1'::regproc)",
        &["CREATE OR REPLACE FUNCTION os.d1()\n RETURNS text\n LANGUAGE sql\n SET \"my.y\" TO '1'\n\
           AS $function$SELECT current_setting('my.y')$function$\n"],
    );
    for (sql, want) in [
        (
            "CREATE FUNCTION os.e1() RETURNS integer LANGUAGE sql SET My.Y TO 1, 2 AS 'SELECT 1'",
            "SET my.y takes only one argument",
        ),
        (
            "CREATE FUNCTION os.e2() RETURNS integer LANGUAGE sql SET \"My\".\"Y\" TO 'a', 'b' AS 'SELECT 1'",
            "SET My.Y takes only one argument",
        ),
        (
            "CREATE FUNCTION os.e3() RETURNS integer LANGUAGE sql SET my.y TO 'two', a.b.c = DEFAULT AS 'SELECT 1'",
            "syntax error at or near \".\"",
        ),
        (
            "CREATE FUNCTION os.e4() RETURNS integer LANGUAGE sql SET \"my\".\"Y y\" = 'q' AS 'SELECT 1'",
            "invalid configuration parameter name \"my.Y y\"\nDETAIL:  Custom parameter names must be \
             two or more simple identifiers separated by dots.",
        ),
        (
            "SET my.\"1a\" = 'q'",
            "invalid configuration parameter name \"my.1a\"\nDETAIL:  Custom parameter names must be \
             two or more simple identifiers separated by dots.",
        ),
        (
            "SELECT set_config('my..b', 'q', false)",
            "invalid configuration parameter name \"my..b\"\nDETAIL:  Custom parameter names must be \
             two or more simple identifiers separated by dots.",
        ),
    ] {
        assert_eq!(refused(&mut w, sql), want, "{sql}");
    }
    asked(&mut w, "SELECT set_config('my.a$', 'q', false)", &["q"]);
}

#[cfg(feature = "standalone")]
#[test]
fn a_routine_s_settings_are_altered_by_set_and_reset_as_18_6_alters_them() {
    // As 18.6 answered each on 28818 (2026-12-08, `tmp/p35a/r592.sql`, one session).
    let ddl = "CREATE SCHEMA oa; \
         CREATE FUNCTION oa.f1() RETURNS integer LANGUAGE sql SET my.y = '1' AS 'SELECT 1'; \
         CREATE FUNCTION oa.f2(integer) RETURNS text LANGUAGE sql SET my.y TO 2 SET \"My\".Z = abc AS $$SELECT current_setting('my.y')$$; \
         CREATE FUNCTION oa.f3(a integer, b text DEFAULT 'x') RETURNS integer LANGUAGE sql AS 'SELECT 3'; \
         CREATE PROCEDURE oa.p1() LANGUAGE sql AS 'SELECT 1';";
    let path = written("routine-set", ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    let config = "SELECT proname, proconfig FROM pg_proc WHERE pronamespace = 'oa'::regnamespace AND prokind <> 'a' ORDER BY proname";
    for (sql, want) in [
        ("ALTER FUNCTION oa.f1() SET my.w = 'q'", ["f1|{my.y=1,my.w=q}"]),
        ("ALTER FUNCTION oa.f1() RESET my.y", ["f1|{my.w=q}"]),
        ("ALTER FUNCTION oa.f1 SET my.w TO 'r' SET work_mem = '8MB'", ["f1|{my.w=r,work_mem=8MB}"]),
        ("ALTER FUNCTION oa.f1() SET \"My\".W = 'cap'", ["f1|{my.w=cap,work_mem=8MB}"]),
        ("ALTER FUNCTION oa.f1() SET my.w = DEFAULT", ["f1|{work_mem=8MB}"]),
        ("ALTER FUNCTION oa.f1() RESET ALL", ["f1|NULL"]),
        ("ALTER FUNCTION oa.f1() RESET nothing.here", ["f1|NULL"]),
        ("ALTER FUNCTION oa.f1() SET my.y = 1 RESTRICT", ["f1|{my.y=1}"]),
    ] {
        rows(&mut w, sql);
        asked(&mut w, &format!("{config} LIMIT 1"), &want);
    }
    for sql in [
        "ALTER FUNCTION oa.f2(integer) SET search_path = oa, public",
        "ALTER FUNCTION oa.f2 SET timezone = 'UTC'",
        "ALTER FUNCTION oa.f2(int) RESET \"My\".Z",
        "ALTER FUNCTION oa.f3(int, text) SET my.a = 1",
        "ALTER FUNCTION oa.f3(a int, b text) SET my.b = 2",
        "ALTER FUNCTION oa.f3 SET my.c = 3",
        "ALTER PROCEDURE oa.p1() SET my.p = 1",
        "ALTER ROUTINE oa.p1() SET my.q = 2",
    ] {
        rows(&mut w, sql);
    }
    let altered = [
        "f1|{my.y=1}",
        "f2|{my.y=2,\"search_path=oa, public\",TimeZone=UTC}",
        "f3|{my.a=1,my.b=2,my.c=3}",
        "p1|{my.p=1,my.q=2}",
    ];
    asked(&mut w, config, &altered);
    asked(&mut w, "SELECT oa.f1(), oa.f2(1)", &["1|2"]);
    rows(&mut w, "CREATE AGGREGATE oa.mysum(integer) (SFUNC = int4pl, STYPE = integer)");
    for (sql, want) in [
        ("ALTER FUNCTION oa.nope() SET my.a = 1", "function oa.nope() does not exist"),
        ("ALTER FUNCTION oa.f3(int) SET my.a = 1", "function oa.f3(integer) does not exist"),
        ("ALTER FUNCTION IF EXISTS oa.nope() SET my.a = 1", "syntax error at or near \"EXISTS\""),
        (
            "ALTER FUNCTION oa.f1() SET my.\"A b\" = 1",
            "invalid configuration parameter name \"my.A b\"\nDETAIL:  Custom parameter names must be \
             two or more simple identifiers separated by dots.",
        ),
        ("ALTER FUNCTION oa.f1() SET my.y = 1, 2", "SET my.y takes only one argument"),
        ("ALTER FUNCTION oa.f1() SET nosuch = 1", "unrecognized configuration parameter \"nosuch\""),
        ("ALTER FUNCTION oa.f1() SET work_mem = 'x'", "invalid value for parameter \"work_mem\": \"x\""),
        ("ALTER PROCEDURE oa.f1() SET my.p = 1", "oa.f1() is not a procedure"),
        ("ALTER FUNCTION oa.p1() SET my.p = 1", "oa.p1() is not a function"),
        ("ALTER FUNCTION oa.mysum(int) SET my.y = 1", "\"oa.mysum\" is an aggregate function"),
        ("ALTER ROUTINE oa.mysum(int) RESET ALL", "\"oa.mysum\" is an aggregate function"),
    ] {
        assert_eq!(refused(&mut w, sql), want, "{sql}");
    }
    // The snail's own refusal: an action of ALTER FUNCTION other than SET and RESET.
    let e = refused(&mut w, "ALTER FUNCTION oa.f1() SET my.v = 7 STABLE");
    assert!(e.ends_with("only SET and RESET are read"), "{e}");
    asked(&mut w, config, &altered);
    drop(w);
    // The file's DDL read again keeps every ALTER as the session made it.
    let mut s = Snail::open(&path).unwrap();
    assert_eq!(question(&mut s, config).unwrap(), altered);
}

#[cfg(feature = "standalone")]
#[test]
fn a_custom_setting_once_met_stands_empty_for_the_session_as_18_6_keeps_its_placeholder() {
    // As 18.6 answered each on 28818 (2026-12-08, `tmp/p35a/w347.sql`, one session).
    let ddl = "CREATE SCHEMA op; \
         CREATE FUNCTION op.f1() RETURNS integer LANGUAGE sql SET my.y = '1' AS 'SELECT 1';";
    let mut w = Snail::open_writing(&written("placeholders", ddl)).unwrap();
    let stands = |n: &str| {
        format!("SELECT current_setting('{n}', true) IS NULL, current_setting('{n}', true) = ''")
    };
    let column = |w: &mut Snail, sql: &str| {
        let done = w.execute(sql).unwrap();
        done.answer.unwrap().schema().field(0).name().clone()
    };
    asked(&mut w, &stands("my.y"), &["t|NULL"]);
    asked(&mut w, "SELECT op.f1()", &["1"]);
    asked(&mut w, &stands("my.y"), &["f|t"]);
    asked(&mut w, "SHOW My.Y", &[""]);
    for (made, name) in [
        ("BEGIN; SET LOCAL my.q = 'x'; COMMIT", "my.q"),
        ("BEGIN; SELECT set_config('my.r', 'v', true); COMMIT", "my.r"),
        ("BEGIN; SET my.s = 'w'; ROLLBACK", "my.s"),
        ("SET my.t = 'z'; RESET my.t", "my.t"),
        ("SET my.u = 'z'; SET my.u TO DEFAULT", "my.u"),
        ("RESET my.never", "my.never"),
        ("BEGIN; SAVEPOINT a; SET LOCAL my.w = 'in'; ROLLBACK TO a; COMMIT", "my.w"),
    ] {
        for sql in made.split("; ") {
            rows(&mut w, sql);
        }
        asked(&mut w, &stands(name), &["f|t"]);
    }
    rows(&mut w, "SET \"My\".Cap = 'c'");
    assert_eq!(column(&mut w, "SHOW my.cap"), "My.cap");
    asked(&mut w, "SHOW my.cap", &["c"]);
    asked(&mut w, "SELECT current_setting('MY.CAP')", &["c"]);
    rows(&mut w, "RESET ALL");
    asked(&mut w, "SHOW my.cap", &[""]);
    asked(&mut w, &stands("my.cap"), &["f|t"]);
    asked(&mut w, "SELECT count(*) FROM pg_settings WHERE name ILIKE 'my.%'", &["0"]);
    for sql in ["SELECT current_setting('my.nothere')", "SHOW my.nothere"] {
        assert_eq!(refused(&mut w, sql), "unrecognized configuration parameter \"my.nothere\"", "{sql}");
    }
}

#[cfg(feature = "standalone")]
#[test]
fn a_custom_setting_a_routine_names_is_spelled_as_the_session_first_met_it() {
    // As 18.6 answered each on 28818 (2026-12-08, `tmp/p35a/sp1.sql` then `sp2.sql`, two sessions).
    let ddl = "CREATE SCHEMA sp; \
         CREATE FUNCTION sp.h1() RETURNS integer LANGUAGE sql SET \"My\".Z = 'a' AS 'SELECT 1'; \
         CREATE FUNCTION sp.h2() RETURNS integer LANGUAGE sql SET my.z = 'b' SET \"MY\".z = 'c' AS 'SELECT 1';";
    let path = written("spelled", ddl);
    let config = |names: &str| {
        format!("SELECT proname, proconfig FROM pg_proc WHERE proname IN ({names}) ORDER BY proname")
    };
    let mut w = Snail::open_writing(&path).unwrap();
    asked(&mut w, &config("'h1', 'h2'"), &["h1|{My.z=a}", "h2|{My.z=c}"]);
    // Another session, which meets the name first as my.z, keeps its own spelling: ALTER's SET adds
    // it beside the file's, and a RESET of the other spelling takes out none.
    assert_eq!(refused(&mut w, "SHOW my.z"), "unrecognized configuration parameter \"my.z\"");
    for (sql, want) in [
        ("ALTER FUNCTION sp.h1() SET my.z = 'd'", "h1|{My.z=a,my.z=d}"),
        ("ALTER FUNCTION sp.h1() RESET my.z", "h1|{My.z=a}"),
        ("ALTER FUNCTION sp.h1() RESET \"My\".z", "h1|{My.z=a}"),
    ] {
        rows(&mut w, sql);
        asked(&mut w, &config("'h1'"), &[want]);
    }
    // A name the session met by SET spells what it then makes and alters.
    rows(&mut w, "SET my.k = 1");
    rows(&mut w, "CREATE FUNCTION sp.h3() RETURNS integer LANGUAGE sql SET \"My\".K = 'e' AS 'SELECT 1'");
    rows(&mut w, "CREATE FUNCTION sp.h4() RETURNS integer LANGUAGE sql BEGIN ATOMIC SELECT 1; END");
    rows(&mut w, "ALTER FUNCTION sp.h4() SET \"MY\".\"K\" = 'f'");
    let made = ["h3|{my.k=e}", "h4|{my.k=f}"];
    asked(&mut w, &config("'h3', 'h4'"), &made);
    asked(&mut w, "SELECT sp.h1()", &["1"]);
    let shown = w.execute("SHOW my.z").unwrap().answer.unwrap();
    assert_eq!(shown.schema().field(0).name(), "my.z");
    // Making a function meets its names, as 18.6's placeholder for them.
    rows(&mut w, "CREATE FUNCTION sp.h5() RETURNS integer LANGUAGE sql SET \"Mine\".Q = 'g' AS 'SELECT 1'");
    let shown = w.execute("SHOW mine.q").unwrap().answer.unwrap();
    assert_eq!(shown.schema().field(0).name(), "Mine.q");
    asked(&mut w, "SHOW mine.q", &[""]);
    drop(w);
    // The file read again keeps each as its session wrote it.
    let mut s = Snail::open(&path).unwrap();
    let all = config("'h1', 'h2', 'h3', 'h4'");
    assert_eq!(question(&mut s, &all).unwrap(), ["h1|{My.z=a}", "h2|{My.z=c}", "h3|{my.k=e}", "h4|{my.k=f}"]);
}

#[cfg(feature = "standalone")]
#[test]
fn a_kept_create_spelling_a_custom_name_two_ways_keeps_one_entry_of_it() {
    // A file's DDL kept without its spellings made one, as one written before they were: its SET
    // of a name in another case stands in the earlier's place, as 18.6 writes it in one session.
    let ddl = "CREATE SCHEMA sk; \
         CREATE FUNCTION sk.h2() RETURNS integer LANGUAGE sql SET my.z = 'b' SET \"MY\".z = 'c' AS 'SELECT 1';";
    let path = tmp("own-kept-spellings.snail");
    let catalog = Catalog::parse_kept(ddl, 0).unwrap();
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    let mut s = Snail::open(&path).unwrap();
    let sql = "SELECT proconfig FROM pg_proc WHERE proname = 'h2'";
    assert_eq!(question(&mut s, sql).unwrap(), ["{my.z=c}"]);
}

#[cfg(feature = "standalone")]
#[test]
fn a_using_join_s_alias_names_its_merged_columns_alone_as_18_6_reads_it() {
    // As 18.6 answered each on 28818 (2026-12-08, `tmp/p35a/r593.sql`).
    let ddl = "CREATE SCHEMA uj; \
         CREATE TABLE uj.ro (id integer PRIMARY KEY, k integer); \
         CREATE TABLE uj.ru (k integer, v integer);";
    let mut w = Snail::open_writing(&written("using-alias", ddl)).unwrap();
    rows(&mut w, "INSERT INTO uj.ro VALUES (1, 1), (2, 2), (3, 9)");
    rows(&mut w, "INSERT INTO uj.ru VALUES (1, 10), (2, 20), (2, 21), (4, 40)");
    for (sql, want) in [
        ("SELECT x.* FROM uj.ro JOIN uj.ru USING (k) AS x WHERE ro.id = 2", &["2", "2"][..]),
        ("SELECT x.*, ru.v FROM uj.ro JOIN uj.ru USING (k) AS x ORDER BY 2", &["1|10", "2|20", "2|21"]),
        ("SELECT x.k FROM uj.ro LEFT JOIN uj.ru USING (k) AS x ORDER BY 1", &["1", "2", "2", "9"]),
        ("SELECT x.k FROM uj.ro FULL JOIN uj.ru USING (k) AS x ORDER BY 1", &["1", "2", "2", "4", "9"]),
        ("SELECT x.k, count(*) FROM uj.ro JOIN uj.ru USING (k) AS x GROUP BY x.k ORDER BY 1", &["1|1", "2|2"]),
    ] {
        asked(&mut w, sql, want);
    }
    // A function's body reads it so: its star one column, too few for three.
    rows(
        &mut w,
        "CREATE FUNCTION uj.vb(integer) RETURNS SETOF integer LANGUAGE sql STABLE AS \
         'SELECT x.* FROM uj.ro JOIN uj.ru USING (k) AS x WHERE ro.id = $1'",
    );
    asked(&mut w, "SELECT * FROM uj.vb(2)", &["2", "2"]);
    assert_eq!(
        refused(
            &mut w,
            "CREATE FUNCTION uj.va(integer) RETURNS TABLE (k integer, id integer, v integer) \
             LANGUAGE sql STABLE AS 'SELECT x.* FROM uj.ro JOIN uj.ru USING (k) AS x WHERE ro.id = $1'"
        ),
        "return type mismatch in function declared to return record\nDETAIL:  Final statement \
         returns too few columns.\nCONTEXT:  SQL function \"va\""
    );
}

#[cfg(feature = "standalone")]
#[test]
fn a_custom_setting_a_refused_statement_met_stands_for_the_session_as_18_6_keeps_its_placeholder() {
    // As 18.6 answered each on 28818 (2026-12-08, `tmp/p35b/i3c.sql`, `i3d.sql`, one session).
    let ddl = "CREATE SCHEMA rp; \
         CREATE TABLE rp.ro (id integer, k integer); \
         CREATE TABLE rp.t (k integer PRIMARY KEY, v integer); \
         CREATE FUNCTION rp.f2(integer) RETURNS text LANGUAGE sql SET my.y TO 2 SET \"My\".Z = abc \
         AS $$SELECT current_setting('my.y')$$; \
         CREATE FUNCTION rp.f1() RETURNS integer LANGUAGE sql AS 'SELECT 1';";
    let mut w = Snail::open_writing(&written("refused-placeholders", ddl)).unwrap();
    rows(&mut w, "INSERT INTO rp.ro VALUES (1, 1), (2, 2), (3, 9)");
    let column = |w: &mut Snail, sql: &str| {
        let done = w.execute(sql).unwrap();
        done.answer.unwrap().schema().field(0).name().clone()
    };
    for (failing, names) in [
        ("SELECT set_config('my.a', '1', false), 1/(k-1) FROM rp.ro WHERE id = 1", &["my.a"][..]),
        ("SELECT set_config('my.h', '8', true), 1/(k-1) FROM rp.ro WHERE id = 1", &["my.h"]),
        ("SELECT rp.f2(1), 1/(k-1) FROM rp.ro WHERE id = 1", &["my.y", "my.z"]),
        ("INSERT INTO rp.t SELECT 5, length(set_config('my.w', '1', false)) / (k-1) FROM rp.ro WHERE id = 1", &["my.w"]),
        ("CREATE FUNCTION rp.e3() RETURNS integer LANGUAGE sql SET my.cc = '3' AS 'SELECT nope'", &["my.cc"]),
        ("ALTER FUNCTION rp.f1() SET my.f = '5' SET nosuch = 'x'", &["my.f"]),
    ] {
        w.execute(failing).err().unwrap_or_else(|| panic!("{failing} was taken"));
        for n in names {
            asked(&mut w, &format!("SHOW {n}"), &[""]);
        }
    }
    rows(&mut w, "BEGIN");
    w.execute("SELECT set_config('my.l', '1', false), 1/(k-1) FROM rp.ro WHERE id = 1").unwrap_err();
    rows(&mut w, "ROLLBACK");
    asked(&mut w, "SHOW my.l", &[""]);
    w.execute("SELECT set_config('My.I', '9', false), 1/(k-1) FROM rp.ro WHERE id = 1").unwrap_err();
    assert_eq!(column(&mut w, "SHOW my.i"), "My.I");
    asked(&mut w, "SHOW my.i", &[""]);
    // A name only read is never met.
    w.execute("SELECT current_setting('my.k'), 1/(k-1) FROM rp.ro WHERE id = 1").unwrap_err();
    assert_eq!(refused(&mut w, "SHOW my.k"), "unrecognized configuration parameter \"my.k\"");
}

#[cfg(feature = "standalone")]
#[test]
fn a_routine_s_set_from_current_keeps_the_session_s_value_at_that_moment_as_18_6_keeps_it() {
    // As 18.6 answered each on 28818 (2026-12-08, `tmp/p35b/i2.sql`, `i2b.sql`, one session).
    let ddl = "CREATE SCHEMA fc; \
         CREATE FUNCTION fc.f1() RETURNS integer LANGUAGE sql SET my.y = '1' AS 'SELECT 1';";
    let path = written("from-current", ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    let made = |name: &str, set: &str| {
        format!(
            "CREATE FUNCTION fc.{name}() RETURNS text LANGUAGE sql SET {set} AS $$SELECT current_setting('my.cur', true)$$"
        )
    };
    rows(&mut w, &made("c1", "extra_float_digits FROM CURRENT"));
    rows(&mut w, "SET my.cur = 'abc'");
    rows(&mut w, &made("c2", "my.cur FROM CURRENT"));
    rows(&mut w, "SET my.cur = 'def'");
    asked(&mut w, "SELECT fc.c2(), current_setting('my.cur')", &["abc|def"]);
    rows(&mut w, "SET search_path = fc, \"My Schema\", public");
    rows(&mut w, &made("c7", "search_path FROM CURRENT"));
    rows(&mut w, "RESET search_path");
    rows(&mut w, &made("c10", "DateStyle FROM CURRENT"));
    for sql in ["BEGIN", "SET LOCAL my.cur = 'local'", &made("c11", "my.cur FROM CURRENT"), "COMMIT"] {
        rows(&mut w, sql);
    }
    rows(&mut w, "ALTER FUNCTION fc.f1() SET my.cur FROM CURRENT");
    rows(&mut w, "SET my.zz = 'v'");
    rows(&mut w, &made("d1", "my.zz FROM CURRENT SET my.zz FROM CURRENT"));
    rows(&mut w, &made("d2", "my.zz FROM CURRENT"));
    rows(&mut w, "SET my.zz = 'w'");
    rows(&mut w, &made("d2", "my.zz FROM CURRENT").replace("CREATE", "CREATE OR REPLACE"));
    rows(&mut w, &made("d3", "MY.ZZ FROM CURRENT"));
    rows(&mut w, "SET my.q = 'it''s'");
    rows(&mut w, "CREATE PROCEDURE fc.p2() LANGUAGE sql SET my.q FROM CURRENT AS 'SELECT 1'");
    rows(&mut w, "CREATE FUNCTION fc.c13() RETURNS integer LANGUAGE sql SET my.cur FROM CURRENT BEGIN ATOMIC SELECT 1; END");
    let config = "SELECT proname, proconfig FROM pg_proc WHERE pronamespace = 'fc'::regnamespace ORDER BY proname";
    let kept = [
        "c1|{extra_float_digits=1}",
        "c10|{\"DateStyle=ISO, MDY\"}",
        "c11|{my.cur=local}",
        "c13|{my.cur=def}",
        "c2|{my.cur=abc}",
        "c7|{\"search_path=fc, \\\"My Schema\\\", public\"}",
        "d1|{my.zz=v}",
        "d2|{my.zz=w}",
        "d3|{my.zz=w}",
        "f1|{my.y=1,my.cur=def}",
        "p2|{my.q=it's}",
    ];
    asked(&mut w, config, &kept);
    asked(
        &mut w,
        "SELECT pg_get_functiondef('fc.p2'::regproc)",
        &["CREATE OR REPLACE PROCEDURE fc.p2()\n LANGUAGE sql\n SET \"my.q\" TO 'it''s'\nAS $procedure$SELECT 1$procedure$\n"],
    );
    for (set, want) in [
        ("\"My\".Never FROM CURRENT", "unrecognized configuration parameter \"My.never\""),
        ("nosuch FROM CURRENT", "unrecognized configuration parameter \"nosuch\""),
    ] {
        assert_eq!(refused(&mut w, &made("e", set)), want, "{set}");
    }
    assert_eq!(
        refused(&mut w, "ALTER FUNCTION fc.c1 SET extra_float_digits FROM CURRENT SET my.never FROM CURRENT"),
        "unrecognized configuration parameter \"my.never\""
    );
    asked(&mut w, config, &kept);
    drop(w);
    // The file's DDL read again keeps each value as the session had it.
    let mut s = Snail::open(&path).unwrap();
    assert_eq!(question(&mut s, config).unwrap(), kept);
    assert_eq!(question(&mut s, "SELECT fc.c2()").unwrap(), ["abc"]);
}

#[cfg(feature = "standalone")]
#[test]
fn a_using_join_s_alias_is_a_relation_of_its_merged_columns_as_18_6_reads_it() {
    // As 18.6 answered each on 28818 (2026-12-08, `tmp/p35b/i1.sql`, `i1b.sql`, `r593.sql`).
    let ddl = "CREATE SCHEMA ua; \
         CREATE TABLE ua.t (k integer PRIMARY KEY, v integer); \
         CREATE TABLE ua.ro (id integer, k integer); \
         CREATE TABLE ua.ru (k integer, v integer);";
    let mut w = Snail::open_writing(&written("using-relation", ddl)).unwrap();
    rows(&mut w, "INSERT INTO ua.ro VALUES (1, 1), (2, 2), (3, 9)");
    rows(&mut w, "INSERT INTO ua.ru VALUES (1, 10), (2, 20), (2, 21), (4, 40)");
    rows(&mut w, "INSERT INTO ua.t VALUES (1, 100)");
    for (sql, want) in [
        // Its whole row, a record of the merged columns.
        ("SELECT x FROM ua.ro JOIN ua.ru USING (k) AS x ORDER BY 1", &["(1)", "(2)", "(2)"][..]),
        ("SELECT x FROM ua.ro LEFT JOIN ua.ru USING (k) AS x ORDER BY 1", &["(1)", "(2)", "(2)", "(9)"]),
        ("SELECT x FROM ua.ro FULL JOIN ua.ru USING (k) AS x ORDER BY 1", &["(1)", "(2)", "(2)", "(4)", "(9)"]),
        ("SELECT row_to_json(x)::text FROM ua.ro JOIN ua.ru USING (k) AS x ORDER BY 1", &["{\"k\":1}", "{\"k\":2}", "{\"k\":2}"]),
        ("SELECT (x).k FROM ua.ro JOIN ua.ru USING (k) AS x WHERE x IS NOT NULL ORDER BY 1", &["1", "2", "2"]),
        ("SELECT count(*) FROM ua.ro JOIN ua.ru USING (k) AS x GROUP BY x ORDER BY 1", &["1", "2"]),
        // Its columns beside a later join's of the same name, and from a subquery.
        ("SELECT x.k, t.v FROM ua.ro JOIN ua.ru USING (k) AS x JOIN ua.t ON t.k = x.k", &["1|100"]),
        ("SELECT x.k, t.k FROM ua.ro JOIN ua.ru USING (k) AS x LEFT JOIN ua.t ON t.k = x.k ORDER BY 1, 2", &["1|1", "2|NULL", "2|NULL"]),
        ("SELECT x.k, z.k FROM ua.ro JOIN ua.ru USING (k) AS x JOIN ua.t USING (k) AS z", &["1|1"]),
        ("SELECT x.k, (SELECT x.k + 1) FROM ua.ro JOIN ua.ru USING (k) AS x ORDER BY 1", &["1|2", "2|3", "2|3"]),
        ("SELECT x.k FROM ua.ro JOIN ua.ru USING (k) AS x WHERE EXISTS (SELECT 1 FROM ua.t WHERE t.k = x.k)", &["1"]),
    ] {
        asked(&mut w, sql, want);
    }
    for (sql, want) in [
        (
            "SELECT x.id FROM ua.ro JOIN ua.ru USING (k) AS x",
            "column x.id does not exist\nHINT:  Perhaps you meant to reference the column \"ro.id\".",
        ),
        (
            "SELECT x.v FROM ua.ro JOIN ua.ru USING (k) AS x",
            "column x.v does not exist\nHINT:  Perhaps you meant to reference the column \"ru.v\".",
        ),
        ("SELECT x.nope FROM ua.ro JOIN ua.ru USING (k) AS x", "column x.nope does not exist"),
        // A parenthesized join's own alias hides it.
        ("SELECT x.k FROM (ua.ro JOIN ua.ru USING (k) AS x) AS y", "missing FROM-clause entry for table \"x\""),
        ("SELECT x.* FROM (ua.ro JOIN ua.ru USING (k) AS x) AS y", "missing FROM-clause entry for table \"x\""),
        // A name another relation of the FROM goes by.
        ("SELECT ro.k FROM ua.ro JOIN ua.ru USING (k) AS ro", "table name \"ro\" specified more than once"),
        ("SELECT 1 FROM ua.ro AS x JOIN ua.ru USING (k) AS x", "table name \"x\" specified more than once"),
        ("SELECT 1 FROM ua.t AS x, ua.ro JOIN ua.ru USING (k) AS x", "table name \"x\" specified more than once"),
        ("SELECT 1 FROM ua.ro JOIN ua.ru USING (k) AS x JOIN ua.t AS x ON true", "table name \"x\" specified more than once"),
        ("SELECT 1 FROM ua.ro JOIN ua.ru USING (k) AS x JOIN ua.t USING (k) AS x", "table name \"x\" specified more than once"),
    ] {
        assert_eq!(refused(&mut w, sql), want, "{sql}");
    }
    asked(&mut w, "SELECT y.k FROM (ua.ro JOIN ua.ru USING (k) AS x) AS y ORDER BY 1", &["1", "2", "2"]);
    // Printed with its alias, each column named through it printed as its side.
    for (made, name, want) in [
        (
            "CREATE VIEW ua.v3 AS SELECT x.k FROM ua.ro JOIN ua.ru USING (k) AS x JOIN ua.t ON t.k = x.k",
            "ua.v3",
            " SELECT ro.k\n   FROM ((ua.ro\n     JOIN ua.ru USING (k) AS x)\n     JOIN ua.t ON ((t.k = ro.k)));",
        ),
        (
            "CREATE VIEW ua.v5 AS SELECT x.k FROM ua.ro RIGHT JOIN ua.ru USING (k) AS x",
            "ua.v5",
            " SELECT ru.k\n   FROM (ua.ro\n     RIGHT JOIN ua.ru USING (k) AS x);",
        ),
        (
            "CREATE VIEW ua.v2 AS SELECT x.* FROM ua.ro FULL JOIN ua.ru USING (k) AS x",
            "ua.v2",
            " SELECT k\n   FROM (ua.ro\n     FULL JOIN ua.ru USING (k) AS x);",
        ),
        (
            "CREATE VIEW ua.v4 AS SELECT \"Q r\".k FROM ua.ro AS \"X\" JOIN ua.ru USING (k) AS \"Q r\"",
            "ua.v4",
            " SELECT \"X\".k\n   FROM (ua.ro \"X\"\n     JOIN ua.ru USING (k) AS \"Q r\");",
        ),
    ] {
        rows(&mut w, made);
        asked(&mut w, &format!("SELECT pg_get_viewdef('{name}')"), &[want]);
    }
    asked(&mut w, "SELECT * FROM ua.v2 ORDER BY 1", &["1", "2", "2", "4", "9"]);
    rows(
        &mut w,
        "CREATE FUNCTION ua.vc(integer) RETURNS SETOF integer LANGUAGE sql STABLE BEGIN ATOMIC \
         SELECT x.k FROM ua.ro JOIN ua.ru USING (k) AS x WHERE ro.id = $1; END",
    );
    asked(&mut w, "SELECT * FROM ua.vc(2)", &["2", "2"]);
    asked(
        &mut w,
        "SELECT pg_get_functiondef('ua.vc'::regproc)",
        &["CREATE OR REPLACE FUNCTION ua.vc(integer)\n RETURNS SETOF integer\n LANGUAGE sql\n STABLE\n\
           BEGIN ATOMIC\n SELECT ro.k\n    FROM (ua.ro\n      JOIN ua.ru USING (k) AS x)\n   WHERE (ro.id = $1);\nEND\n"],
    );
}

#[cfg(feature = "standalone")]
#[test]
fn a_function_s_set_given_a_list_is_refused_unless_18_6_takes_a_list_for_the_setting() {
    // As 18.6 answered each on 28818 (2026-12-07, `tmp/p33u/w341b.sql`).
    let ddl = "CREATE SCHEMA ol; \
         CREATE FUNCTION ol.f6() RETURNS integer LANGUAGE sql SET search_path TO ol, public AS 'SELECT 1'; \
         CREATE FUNCTION ol.f8() RETURNS integer LANGUAGE sql SET DateStyle TO 'ISO', 'MDY' AS 'SELECT 1';";
    let mut w = Snail::open_writing(&written("listed", ddl)).unwrap();
    asked(
        &mut w,
        "SELECT proname, proconfig FROM pg_proc WHERE pronamespace = 'ol'::regnamespace ORDER BY proname",
        &["f6|{\"search_path=ol, public\"}", "f8|{\"DateStyle=ISO, MDY\"}"],
    );
    let made = |set: &str| format!("CREATE FUNCTION ol.e() RETURNS integer LANGUAGE sql SET {set} AS 'SELECT 1'");
    for (set, want) in [
        ("work_mem TO '1MB', '2MB'", "SET work_mem takes only one argument"),
        ("Work_Mem TO '1MB', '2MB'", "SET work_mem takes only one argument"),
        ("\"Work_Mem\" TO '1MB', '2MB'", "SET Work_Mem takes only one argument"),
        ("no_such TO 1, 2", "SET no_such takes only one argument"),
        ("no_such TO 1", "unrecognized configuration parameter \"no_such\""),
        ("timezone TO 'UTC', 'UTC'", "SET timezone takes only one argument"),
    ] {
        assert_eq!(refused(&mut w, &made(set)), want, "{set}");
    }
}

#[cfg(feature = "standalone")]
#[test]
fn a_function_s_set_keeps_each_value_as_18_6_keeps_it_and_default_alone() {
    // As 18.6 answered each on 28818 (2026-12-07, `tmp/p33v/w342pg.sql`, `w342b.sql`).
    let ddl = "CREATE SCHEMA oq; \
         CREATE FUNCTION oq.f() RETURNS integer LANGUAGE sql SET search_path TO 'My S', public AS 'SELECT 1'; \
         CREATE FUNCTION oq.g() RETURNS integer LANGUAGE sql SET search_path TO \"My S\", oq AS 'SELECT 1'; \
         CREATE FUNCTION oq.h() RETURNS integer LANGUAGE sql SET search_path = 'a,b' AS 'SELECT 1'; \
         CREATE FUNCTION oq.i() RETURNS integer LANGUAGE sql SET search_path TO 'Ab', 'c d', \"E\" AS 'SELECT 1'; \
         CREATE FUNCTION oq.m() RETURNS integer LANGUAGE sql SET datestyle TO ISO, MDY AS 'SELECT 1'; \
         CREATE FUNCTION oq.n() RETURNS integer LANGUAGE sql SET search_path TO Pub AS 'SELECT 1'; \
         CREATE FUNCTION oq.p() RETURNS integer LANGUAGE sql SET search_path TO '$user', public AS 'SELECT 1';";
    let mut w = Snail::open_writing(&written("quoted-oq", ddl)).unwrap();
    asked(
        &mut w,
        "SELECT proname, proconfig FROM pg_proc WHERE pronamespace = 'oq'::regnamespace ORDER BY proname",
        &[
            "f|{\"search_path=\\\"My S\\\", public\"}",
            "g|{\"search_path=\\\"My S\\\", oq\"}",
            "h|{\"search_path=\\\"a,b\\\"\"}",
            "i|{\"search_path=\\\"Ab\\\", \\\"c d\\\", \\\"E\\\"\"}",
            "m|{\"DateStyle=iso, mdy\"}",
            "n|{search_path=pub}",
            "p|{\"search_path=\\\"$user\\\", public\"}",
        ],
    );
    asked(&mut w, "SELECT oq.f() + oq.i() AS x", &["2"]);
    let made = |set: &str| format!("CREATE FUNCTION oq.e() RETURNS integer LANGUAGE sql SET {set} AS 'SELECT 1'");
    for (set, want) in [
        ("work_mem TO 1, DEFAULT", "syntax error at or near \"DEFAULT\""),
        ("search_path TO oq, DEFAULT", "syntax error at or near \"DEFAULT\""),
        ("search_path TO DEFAULT, oq", "syntax error at or near \",\""),
    ] {
        assert_eq!(refused(&mut w, &made(set)), want, "{set}");
    }
}

#[cfg(feature = "standalone")]
#[test]
fn a_function_s_clauses_are_refused_where_postgresql_refuses_them_and_printed_each_on_its_line() {
    // As 18.6 answered each on 28818 (2026-11-24, `tmp/sqlfn26/q5.sql`).
    let ddl = "CREATE SCHEMA oh; \
         CREATE FUNCTION oh.c6(a integer) RETURNS integer LANGUAGE sql WINDOW RETURN a; \
         CREATE FUNCTION oh.c7(a integer) RETURNS integer LANGUAGE sql WINDOW AS 'SELECT a'; \
         CREATE FUNCTION oh.c8(a integer) RETURNS integer LANGUAGE sql SUPPORT textlike_support AS 'SELECT a'; \
         CREATE FUNCTION oh.c10(a integer) RETURNS SETOF integer LANGUAGE sql ROWS 2.5 AS 'SELECT a'; \
         CREATE FUNCTION oh.c11(a integer) RETURNS integer LANGUAGE sql COST 0.5 RETURN a; \
         CREATE FUNCTION oh.c12(a integer) RETURNS integer LANGUAGE sql SET search_path = pg_catalog, oh SET search_path TO DEFAULT AS 'SELECT a'; \
         CREATE FUNCTION oh.c13(a integer) RETURNS text LANGUAGE sql SET TimeZone = 'UTC' SET search_path = oh AS 'SELECT current_setting(''TimeZone'') || current_setting(''search_path'')'; \
         CREATE PROCEDURE oh.cp() LANGUAGE sql SET TimeZone = 'Asia/Tokyo' SECURITY DEFINER AS $$ SELECT 1 $$;";
    let mut w = Snail::open_writing(&written("clauses-oh", ddl)).unwrap();
    rows(&mut w, "SET search_path = oh");
    for sql in [
        "CREATE FUNCTION c1(a integer) RETURNS integer LANGUAGE sql COST 5 COST 6 RETURN a",
        "CREATE FUNCTION c2(a integer) RETURNS integer LANGUAGE sql SECURITY DEFINER SECURITY INVOKER RETURN a",
        "CREATE FUNCTION c3(a integer) RETURNS integer LANGUAGE sql LEAKPROOF NOT LEAKPROOF RETURN a",
        "CREATE FUNCTION c4(a integer) RETURNS integer LANGUAGE sql STRICT CALLED ON NULL INPUT RETURN a",
        "CREATE FUNCTION c5(a integer) RETURNS integer LANGUAGE sql LANGUAGE sql RETURN a",
    ] {
        assert_eq!(refused(&mut w, sql), "conflicting or redundant options", "{sql}");
    }
    for (sql, want) in [
        ("CREATE FUNCTION c9(a integer) RETURNS integer LANGUAGE sql COST -1 RETURN a", "COST must be positive"),
        ("CREATE PROCEDURE cq() LANGUAGE sql COST 5 AS $$ SELECT 1 $$", "invalid attribute in procedure definition"),
        ("CREATE PROCEDURE cr() LANGUAGE sql LEAKPROOF AS $$ SELECT 1 $$", "invalid attribute in procedure definition"),
        ("CREATE PROCEDURE cs() LANGUAGE sql WINDOW AS $$ SELECT 1 $$", "invalid attribute in procedure definition"),
        ("SELECT c7(1)", "window function c7 requires an OVER clause"),
    ] {
        assert_eq!(refused(&mut w, sql), want, "{sql}");
    }
    let codes: Vec<Option<&str>> = [
        "CREATE FUNCTION c1(a integer) RETURNS integer LANGUAGE sql COST 5 COST 6 RETURN a",
        "CREATE FUNCTION c9(a integer) RETURNS integer LANGUAGE sql COST -1 RETURN a",
        "CREATE PROCEDURE cq() LANGUAGE sql COST 5 AS $$ SELECT 1 $$",
        "SELECT c7(1)",
    ]
    .into_iter()
    .map(|sql| w.execute(sql).unwrap_err().sqlstate())
    .collect();
    assert_eq!(codes, [Some("42601"), Some("22023"), Some("42P13"), Some("42809")]);
    asked(&mut w, "SELECT c13(1)", &["UTCoh"]);
    asked(
        &mut w,
        "SELECT proname, procost, prorows, prosecdef, proleakproof, proconfig, prokind, prosupport FROM pg_proc \
         WHERE pronamespace = 'oh'::regnamespace ORDER BY proname",
        &[
            "c10|100|2.5|f|f|NULL|f|-",
            "c11|0.5|0|f|f|NULL|f|-",
            "c12|100|0|f|f|NULL|f|-",
            "c13|100|0|f|f|{TimeZone=UTC,search_path=oh}|f|-",
            "c6|100|0|f|f|NULL|w|-",
            "c7|100|0|f|f|NULL|w|-",
            "c8|100|0|f|f|NULL|f|textlike_support",
            "cp|100|0|t|f|{TimeZone=Asia/Tokyo}|p|-",
        ],
    );
    let def = |name: &str, between: &str, body: &str| {
        format!("CREATE OR REPLACE FUNCTION oh.{name}(a integer)\n RETURNS {between}\n{body}\n")
    };
    for (f, want) in [
        ("c7", def("c7", "integer\n LANGUAGE sql\n WINDOW", "AS $function$SELECT a$function$")),
        ("c10", def("c10", "SETOF integer\n LANGUAGE sql\n ROWS 2.5", "AS $function$SELECT a$function$")),
        ("c11", def("c11", "integer\n LANGUAGE sql\n COST 0.5", "RETURN a")),
        ("c12", def("c12", "integer\n LANGUAGE sql", "AS $function$SELECT a$function$")),
        (
            "c13",
            def(
                "c13",
                "text\n LANGUAGE sql\n SET \"TimeZone\" TO 'UTC'\n SET search_path TO 'oh'",
                "AS $function$SELECT current_setting('TimeZone') || current_setting('search_path')$function$",
            ),
        ),
        (
            "cp",
            "CREATE OR REPLACE PROCEDURE oh.cp()\n LANGUAGE sql\n SECURITY DEFINER\n SET \"TimeZone\" TO 'Asia/Tokyo'\nAS $procedure$ SELECT 1 $procedure$\n".into(),
        ),
        ("c8", def("c8", "integer\n LANGUAGE sql\n SUPPORT textlike_support", "AS $function$SELECT a$function$")),
    ] {
        asked(&mut w, &format!("SELECT pg_get_functiondef('{f}'::regproc)"), &[want.as_str()]);
    }
}

#[cfg(feature = "standalone")]
#[test]
fn do_another_language_and_a_trigger_s_function_are_refused_in_a_session_and_at_write() {
    // A snail's functions and procedures are written in SQL alone: what 18.6 takes in another
    // language is refused by name, and what it refuses itself in its words (`tmp/sqlfn26/q6.sql`,
    // 2026-11-24).
    let mut w = Snail::open_writing(&written("not-ported", "CREATE SCHEMA np; CREATE TABLE np.t (id integer);")).unwrap();
    let alone = "a snail's functions and procedures are written in SQL alone";
    let block = format!("DO is not read: it runs a block of LANGUAGE plpgsql, and {alone}");
    let cases = [
        ("DO $$ BEGIN INSERT INTO np.t VALUES (1); END $$", block.clone()),
        ("DO LANGUAGE plpgsql $$ BEGIN NULL; END $$", block.clone()),
        ("DO LANGUAGE sql $$ SELECT 1 $$", "language \"sql\" does not support inline code execution".into()),
        ("DO LANGUAGE nosuch $$ x $$", "language \"nosuch\" does not exist".into()),
        (
            "CREATE FUNCTION np.f() RETURNS integer LANGUAGE plpgsql AS $$ BEGIN RETURN 1; END $$",
            format!("np.f: LANGUAGE plpgsql is not read: {alone}"),
        ),
        ("CREATE FUNCTION np.f2() RETURNS integer LANGUAGE nosuch AS $$x$$", "language \"nosuch\" does not exist".into()),
        (
            "CREATE FUNCTION np.f4() RETURNS integer LANGUAGE internal AS $$int4inc$$",
            format!("np.f4: LANGUAGE internal is not read: {alone}"),
        ),
        (
            "CREATE PROCEDURE np.pr() LANGUAGE plpgsql AS $$ BEGIN NULL; END $$",
            format!("np.pr: LANGUAGE plpgsql is not read: {alone}"),
        ),
        (
            "CREATE FUNCTION np.tr3() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$",
            format!("np.tr3: LANGUAGE plpgsql is not read: {alone}"),
        ),
        ("CREATE FUNCTION np.tr() RETURNS trigger LANGUAGE sql AS $$SELECT NULL$$", "SQL functions cannot return type trigger".into()),
        (
            "CREATE FUNCTION np.tr2() RETURNS event_trigger LANGUAGE sql AS $$SELECT NULL$$",
            "SQL functions cannot return type event_trigger".into(),
        ),
        (
            "CREATE FUNCTION np.f5(a trigger) RETURNS integer LANGUAGE sql AS $$SELECT 1$$",
            "SQL functions cannot have arguments of type trigger".into(),
        ),
    ];
    for (sql, want) in &cases {
        assert_eq!(&refused(&mut w, sql), want, "{sql}");
    }
    let codes: Vec<Option<&str>> = [
        "DO LANGUAGE sql $$ SELECT 1 $$",
        "DO LANGUAGE nosuch $$ x $$",
        "CREATE FUNCTION np.f2() RETURNS integer LANGUAGE nosuch AS $$x$$",
        "CREATE FUNCTION np.tr() RETURNS trigger LANGUAGE sql AS $$SELECT NULL$$",
    ]
    .into_iter()
    .map(|sql| w.execute(sql).unwrap_err().sqlstate())
    .collect();
    assert_eq!(codes, [Some("0A000"), Some("42704"), Some("42704"), Some("42P13")]);
    asked(&mut w, "SELECT count(*) FROM np.t", &["0"]);
    // In a DDL handed to `write`, each the same.
    for (sql, want) in &cases {
        let ddl = format!("CREATE SCHEMA np; CREATE TABLE np.t (id integer); {sql};");
        let e = Catalog::parse(&ddl).unwrap_err().to_string();
        assert!(e.contains(want.as_str()), "{sql}: {e}");
    }
}

#[cfg(feature = "standalone")]
#[test]
fn a_function_an_index_keys_on_stays_a_level() {
    let ddl = "CREATE SCHEMA c7; \
         CREATE FUNCTION c7.clock(timestamptz) RETURNS timestamp LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$ SELECT $1 AT TIME ZONE 'UTC' $$; \
         CREATE TABLE c7.p (id integer PRIMARY KEY, at timestamptz NOT NULL); \
         CREATE INDEX p_clock ON c7.p (c7.clock(at));";
    let mut w = Snail::open_writing(&written("level", ddl)).unwrap();
    rows(&mut w, "INSERT INTO c7.p VALUES (1, '2024-03-05 13:04:00+00'), (2, '2024-12-31 23:30:00+00')");
    asked(
        &mut w,
        "SELECT id, c7.clock(at) FROM c7.p ORDER BY id",
        &["1|2024-03-05 13:04:00", "2|2024-12-31 23:30:00"],
    );
    asked(&mut w, "SELECT id FROM c7.p WHERE c7.clock(at) >= '2024-06-01' ORDER BY id", &["2"]);
    asked(
        &mut w,
        "SELECT id, c7.clock(at) + interval '1 hour' FROM c7.p ORDER BY id",
        &["1|2024-03-05 14:04:00", "2|2025-01-01 00:30:00"],
    );
}

#[cfg(feature = "standalone")]
#[test]
fn a_body_more_volatile_than_its_function_says_is_called_every_argument_computed() {
    let ddl = "CREATE SCHEMA c8; \
         CREATE TABLE c8.t (id integer PRIMARY KEY, at timestamptz, w integer); \
         CREATE FUNCTION c8.same(timestamptz, integer) RETURNS timestamptz LANGUAGE sql IMMUTABLE AS 'SELECT $1'; \
         CREATE FUNCTION c8.later(timestamptz, integer) RETURNS timestamptz LANGUAGE sql IMMUTABLE AS 'SELECT $1 + interval ''1 day'''; \
         CREATE FUNCTION c8.laterv(timestamptz, integer) RETURNS timestamptz LANGUAGE sql STABLE AS 'SELECT $1 + interval ''1 day''';";
    let mut w = Snail::open_writing(&written("volatile", ddl)).unwrap();
    rows(&mut w, "INSERT INTO c8.t VALUES (1, '2024-01-01 00:00+00', 1), (2, '2024-01-02 00:00+00', 0)");
    asked(
        &mut w,
        "SELECT id, c8.same(at, 100 / w) FROM c8.t ORDER BY id",
        &["1|2024-01-01 00:00:00+00", "2|2024-01-02 00:00:00+00"],
    );
    assert_eq!(
        refused(&mut w, "SELECT id, c8.later(at, 100 / w) FROM c8.t ORDER BY id"),
        "division by zero"
    );
    asked(
        &mut w,
        "SELECT id, c8.laterv(at, 100 / w) FROM c8.t ORDER BY id",
        &["1|2024-01-02 00:00:00+00", "2|2024-01-03 00:00:00+00"],
    );
}

/// The four forms of a function's DDL (ledgers/pgcatalog.md, *Part 7*): a body after RETURN and in
/// BEGIN ATOMIC, a parameter's DEFAULT, named parameters, arrays.
const FORMS: &str = "CREATE SCHEMA n; \
     CREATE FUNCTION n.ret(a integer) RETURNS integer LANGUAGE sql RETURN a + 1; \
     CREATE FUNCTION n.atom(a integer, b integer) RETURNS integer LANGUAGE sql BEGIN ATOMIC SELECT a * b; END; \
     CREATE FUNCTION n.atom3(a integer) RETURNS integer BEGIN ATOMIC RETURN a + 1; END; \
     CREATE FUNCTION n.alone(a integer) RETURNS integer STRICT BEGIN ATOMIC SELECT a; END; \
     CREATE FUNCTION n.cased(a integer) RETURNS text BEGIN ATOMIC SELECT CASE WHEN a > 0 THEN 'up' ELSE 'down' END; END; \
     CREATE FUNCTION n.dflt(integer, integer DEFAULT 10) RETURNS integer LANGUAGE sql AS 'SELECT $1 + $2'; \
     CREATE FUNCTION n.named(a integer, b text DEFAULT 'x') RETURNS text LANGUAGE sql AS 'SELECT b || a::text'; \
     CREATE FUNCTION n.mix(a integer, integer) RETURNS integer RETURN a + $2; \
     CREATE FUNCTION n.eq(a integer = 5, b integer = 6) RETURNS integer RETURN a * 10 + b; \
     CREATE FUNCTION n.sd(a integer, b integer DEFAULT NULL) RETURNS integer LANGUAGE sql STRICT AS 'SELECT $1 + coalesce($2, 0)'; \
     CREATE FUNCTION n.calls(a integer) RETURNS text RETURN n.named(b => 'k', a => a); \
     CREATE FUNCTION n.arr(integer[]) RETURNS integer LANGUAGE sql AS 'SELECT $1[1]'; \
     CREATE FUNCTION n.arrn(xs text[], i integer) RETURNS text LANGUAGE sql RETURN xs[i]; \
     CREATE FUNCTION n.d2a(a int[] DEFAULT '{1,2}', b numeric(5,2) DEFAULT 1.5) RETURNS text RETURN a::text || b::text;";

#[test]
fn a_body_after_return_or_in_begin_atomic_is_called_and_its_file_opens_again() {
    let mut s = Snail::open(&written("forms-bodies", FORMS)).unwrap();
    assert_eq!(
        question(&mut s, "SELECT n.ret(1), n.atom(2, 3), n.atom3(2), n.alone(NULL), n.cased(1), n.cased(-1)").unwrap(),
        ["2|6|3|NULL|up|down"]
    );
    assert_eq!(
        question(&mut s, "SELECT n.arr(ARRAY[7, 8]), n.arr('{9,10}'), n.arrn(ARRAY['p', 'q'], 2), n.d2a()").unwrap(),
        ["7|9|q|{1,2}1.5"]
    );
}

#[test]
fn a_call_gives_its_arguments_by_place_then_by_name_and_the_defaults_fill_the_rest() {
    let mut s = Snail::open(&written("forms-calls", FORMS)).unwrap();
    assert_eq!(
        question(
            &mut s,
            "SELECT n.dflt(1), n.dflt(1, 2), n.named(5), n.named(b => 'z', a => 1), n.named(a => 2), \
             n.named(3, b => 'w'), n.named(a := 4), n.named(A => 1), n.eq(), n.eq(b => 1), n.eq(7), \
             n.sd(1), n.calls(9), n.mix(1, 2)"
        )
        .unwrap(),
        ["11|3|x5|z1|x2|w3|x4|x1|56|51|76|NULL|k9|3"]
    );
    for (sql, why) in [
        ("SELECT n.named(c => 1)", no_function("n.named(c => integer)")),
        ("SELECT n.dflt()", no_function("n.dflt()")),
        ("SELECT n.named(b => 'q')", no_function("n.named(b => unknown)")),
        ("SELECT n.named(1, a => 2)", no_function("n.named(integer, a => integer)")),
        ("SELECT n.dflt(a => 1)", no_function("n.dflt(a => integer)")),
        (
            "SELECT n.named(a => 1, a => 2)",
            "argument name \"a\" used more than once".to_string(),
        ),
        (
            "SELECT n.named(a => 1, 2)",
            "positional argument cannot follow named argument".to_string(),
        ),
    ] {
        assert_eq!(question(&mut s, sql).unwrap_err(), why, "{sql}");
    }
}

#[cfg(feature = "standalone")]
#[test]
fn a_default_is_drawn_as_an_argument_and_named_arguments_in_their_parameters_order() {
    let ddl = "CREATE SCHEMA d; CREATE SEQUENCE d.q; \
         CREATE FUNCTION d.vd(a integer DEFAULT nextval('d.q')::integer) RETURNS integer RETURN a + a; \
         CREATE FUNCTION d.twos(a integer, b integer) RETURNS integer LANGUAGE sql STRICT AS 'SELECT coalesce($1, 0) * 10 + coalesce($2, 0)';";
    let mut w = Snail::open_writing(&written("forms-drawn", ddl)).unwrap();
    asked(&mut w, "SELECT d.vd()", &["2"]);
    asked(&mut w, "SELECT d.vd()", &["4"]);
    asked(
        &mut w,
        "SELECT d.twos(b => nextval('d.q')::integer, a => nextval('d.q')::integer)",
        &["34"],
    );
}

#[test]
fn the_four_forms_stand_in_pg_proc_and_print_as_postgresql_prints_them() {
    let mut s = Snail::open(&written("forms-catalog", FORMS)).unwrap();
    let of = |s: &mut Snail, what: &str, name: &str| {
        question(s, &format!("SELECT {what} FROM pg_proc p WHERE p.proname = '{name}'"))
            .unwrap()
            .join(";")
    };
    assert_eq!(of(&mut s, "p.proargnames, p.pronargdefaults, p.prosrc", "named"), "{a,b}|1|SELECT b || a::text");
    assert_eq!(of(&mut s, "p.proargnames, p.pronargdefaults, p.prosrc", "mix"), "{a,\"\"}|0|");
    assert_eq!(of(&mut s, "p.proargnames, pg_get_expr(p.proargdefaults, 0)", "dflt"), "NULL|10");
    assert_eq!(of(&mut s, "pg_get_expr(p.proargdefaults, 0)", "eq"), "5, 6");
    assert_eq!(of(&mut s, "pg_get_expr(p.proargdefaults, 0)", "sd"), "NULL::integer");
    assert_eq!(of(&mut s, "pg_get_expr(p.proargdefaults, 0)", "d2a"), "'{1,2}'::integer[], 1.5");
    assert_eq!(
        of(&mut s, "pg_get_function_arguments(p.oid), pg_get_function_identity_arguments(p.oid), pg_get_function_arg_default(p.oid, 2)", "named"),
        "a integer, b text DEFAULT 'x'::text|a integer, b text|'x'::text"
    );
    assert_eq!(of(&mut s, "pg_get_function_arguments(p.oid)", "d2a"), "a integer[] DEFAULT '{1,2}'::integer[], b numeric DEFAULT 1.5");
    for (name, body) in [
        ("ret", "RETURN (a + 1)"),
        ("atom", "BEGIN ATOMIC\n SELECT (a * b);\nEND"),
        ("atom3", "BEGIN ATOMIC\n RETURN (a + 1);\nEND"),
        ("alone", "BEGIN ATOMIC\n SELECT a AS a;\nEND"),
        ("mix", "RETURN (a + \"\")"),
        ("calls", "RETURN n.named(b => 'k'::text, a => a)"),
        ("arrn", "RETURN (xs)[i]"),
        ("named", "NULL"),
    ] {
        assert_eq!(of(&mut s, "pg_get_function_sqlbody(p.oid)", name), body, "{name}");
    }
    assert_eq!(
        of(&mut s, "pg_get_functiondef(p.oid)", "ret"),
        "CREATE OR REPLACE FUNCTION n.ret(a integer)\n RETURNS integer\n LANGUAGE sql\nRETURN (a + 1)\n"
    );
    assert_eq!(
        question(&mut s, "SELECT count(*) FROM pg_depend d JOIN pg_proc p ON p.oid = d.objid WHERE p.proname = 'calls' AND d.refobjid = 'n.named'::regproc").unwrap(),
        ["1"]
    );
}

#[test]
fn a_view_calling_by_name_keeps_its_columns_in_the_catalog_s_facts() {
    let ddl = format!("{FORMS} CREATE VIEW n.v AS SELECT n.named(b => 'z', a => 1) AS x, n.dflt(1) AS y;");
    let facts = Catalog::parse(&ddl).unwrap().facts();
    let columns = facts
        .iter()
        .find(|f| f.kind == "view" && f.object == "n.v" && f.fact == "columns")
        .map(|f| f.value.clone());
    assert_eq!(columns.as_deref(), Some("x,y"));
}

#[test]
fn create_function_refuses_the_four_forms_in_postgresql_s_words() {
    for (f, why) in [
        ("e1(a integer DEFAULT 1, b integer) RETURNS integer RETURN a", "input parameters after one with a default value must also have defaults"),
        ("e2(a integer, a integer) RETURNS integer RETURN a", "parameter name \"a\" used more than once"),
        ("e3(a integer DEFAULT 'x') RETURNS integer RETURN a", "invalid input syntax for type integer: \"x\""),
        ("e4(a integer DEFAULT true) RETURNS integer RETURN a", "argument of DEFAULT must be type integer, not type boolean"),
        ("e5(a integer, b integer DEFAULT a) RETURNS integer RETURN a", "column \"a\" does not exist"),
        ("e6(a integer DEFAULT (SELECT 1)) RETURNS integer RETURN a", "cannot use subquery in DEFAULT expression"),
        ("e7(a integer DEFAULT count(*)) RETURNS integer RETURN a", "aggregate functions are not allowed in DEFAULT expressions"),
        ("e8(a integer) RETURNS integer LANGUAGE plpgsql RETURN a", "inline SQL function body only valid for language SQL"),
        ("e9(a integer) RETURNS integer LANGUAGE sql AS 'SELECT 1' RETURN a", "duplicate function body specified"),
        ("e10(a integer) RETURNS integer RETURN 'x'::text", "Actual return type is text."),
        ("e37(a integer DEFAULT generate_series(1, 2)) RETURNS integer RETURN a", "set-returning functions are not allowed in DEFAULT expressions"),
        ("e11(a integer) RETURNS integer RETURN c", "column \"c\" does not exist"),
        ("e12(a integer) RETURNS integer BEGIN ATOMIC END", "Function's final statement must be SELECT or INSERT/UPDATE/DELETE/MERGE RETURNING."),
        ("e14(a integer) RETURNS integer RETURN 'x'", "Actual return type is text."),
        ("e20(a integer) RETURNS integer RETURN a IMMUTABLE", "syntax error at or near \"IMMUTABLE\""),
        ("e23(a integer) RETURNS integer AS 'SELECT a + 1'", "no language specified"),
    ] {
        let ddl = format!("CREATE SCHEMA r; CREATE FUNCTION r.{f};");
        let e = Catalog::parse(&ddl).unwrap_err().to_string();
        assert!(e.contains(why), "{f}: {e}");
    }
}

const SEES: &str = "CREATE SCHEMA fo; \
     CREATE TABLE fo.u (k integer PRIMARY KEY, v integer); \
     CREATE FUNCTION fo.usumv() RETURNS bigint LANGUAGE sql VOLATILE AS 'SELECT sum(v) FROM fo.u'; \
     CREATE FUNCTION fo.ssumv() RETURNS bigint LANGUAGE sql STABLE AS 'SELECT sum(v) FROM fo.u'; \
     CREATE FUNCTION fo.ucount() RETURNS bigint LANGUAGE sql VOLATILE AS 'SELECT count(*) FROM fo.u'; \
     CREATE FUNCTION fo.uget(integer) RETURNS integer LANGUAGE sql VOLATILE AS 'SELECT v FROM fo.u WHERE k = $1';";

#[test]
#[cfg(feature = "standalone")]
fn a_volatile_function_s_statement_sees_the_rows_its_write_changed_before_it() {
    // As 18.6 answered each over the same DDL and rows, each statement rolled back (2026-11-12).
    let path = written("sees-its-write", SEES);
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO fo.u VALUES (1, 10), (2, 20), (3, 30)")
        .unwrap();
    for (sql, want) in [
        // Each row's call sees the rows the UPDATE set before it, in its own order.
        (
            "UPDATE fo.u SET v = fo.usumv() RETURNING k, v",
            &["1|60", "2|110", "3|200"][..],
        ),
        (
            "UPDATE fo.u SET v = v + fo.usumv() WHERE k >= 2 RETURNING k, v",
            &["2|80", "3|150"],
        ),
        (
            "UPDATE fo.u SET k = k + 10, v = fo.usumv() RETURNING k, v",
            &["11|60", "12|110", "13|200"],
        ),
        (
            "UPDATE fo.u SET v = coalesce(fo.uget(k - 1), 0) + 1 RETURNING k, v",
            &["1|1", "2|2", "3|3"],
        ),
        // A stable function's statement reads the statement's snapshot.
        (
            "UPDATE fo.u SET v = fo.ssumv() RETURNING k, v",
            &["1|60", "2|60", "3|60"],
        ),
        // Each VALUES row's call sees the rows inserted before it.
        (
            "INSERT INTO fo.u VALUES (4, fo.ucount()::integer), (5, fo.ucount()::integer), \
             (6, fo.usumv()::integer) RETURNING k, v",
            &["4|3", "5|4", "6|67"],
        ),
    ] {
        w.execute("BEGIN").unwrap();
        asked(&mut w, sql, want);
        w.execute("ROLLBACK").unwrap();
    }
    // A statement of its own, outside a transaction.
    asked(
        &mut w,
        "UPDATE fo.u SET v = fo.usumv() RETURNING k, v",
        &["1|60", "2|110", "3|200"],
    );
    asked(
        &mut w,
        "SELECT k, v FROM fo.u ORDER BY k",
        &["1|60", "2|110", "3|200"],
    );
}

#[test]
#[cfg(feature = "standalone")]
fn a_volatile_function_s_statement_sees_the_rows_written_before_it_wherever_the_write_calls_it() {
    // As 18.6 answered each over the same DDL and rows, each statement rolled back (2026-11-15).
    let path = written("sees-its-write-anywhere", SEES);
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO fo.u VALUES (1, 10), (2, 20), (3, 30)")
        .unwrap();
    for (sql, want) in [
        // In a WHERE: each row's call sees the rows deleted or set before it.
        ("DELETE FROM fo.u WHERE fo.ucount() > 1 RETURNING k", &["1", "2"][..]),
        ("DELETE FROM fo.u WHERE k > 0 AND fo.ucount() > 1 RETURNING k", &["1", "2"]),
        ("UPDATE fo.u SET v = 0 WHERE fo.usumv() > 30 RETURNING k, v", &["1|0", "2|0"]),
        (
            "UPDATE fo.u SET v = v * 2 WHERE fo.uget(k - 1) IS DISTINCT FROM 20 RETURNING k, v",
            &["1|20"],
        ),
        // In RETURNING: read on each row as it is written.
        (
            "UPDATE fo.u SET v = v + 1 RETURNING k, v, fo.usumv()",
            &["1|11|61", "2|21|62", "3|31|63"],
        ),
        ("DELETE FROM fo.u RETURNING k, fo.ucount()", &["1|2", "2|1", "3|0"]),
        ("INSERT INTO fo.u VALUES (4, 40), (5, 50) RETURNING k, fo.ucount()", &["4|4", "5|5"]),
        ("INSERT INTO fo.u VALUES (4, 40), (5, 50) RETURNING k, fo.usumv()", &["4|100", "5|150"]),
        // In an INSERT's question: its FROM on the statement's snapshot, the call on each row.
        (
            "INSERT INTO fo.u SELECT 10 + g, fo.ucount() FROM generate_series(1, 3) g RETURNING k, v",
            &["11|3", "12|4", "13|5"],
        ),
        (
            "INSERT INTO fo.u SELECT 10 + k, fo.usumv() FROM fo.u RETURNING k, v",
            &["11|60", "12|120", "13|240"],
        ),
        // Beside a subquery or a stable call, which read the statement's snapshot.
        (
            "UPDATE fo.u SET v = (SELECT sum(v) FROM fo.u) + fo.usumv() RETURNING k, v",
            &["1|120", "2|230", "3|440"],
        ),
        (
            "UPDATE fo.u SET v = fo.ssumv() + fo.usumv() RETURNING k, v",
            &["1|120", "2|230", "3|440"],
        ),
        (
            "UPDATE fo.u SET v = fo.ucount() + (SELECT count(*) FROM fo.u WHERE v > 15) \
             RETURNING k, v",
            &["1|5", "2|5", "3|5"],
        ),
    ] {
        w.execute("BEGIN").unwrap();
        asked(&mut w, sql, want);
        w.execute("ROLLBACK").unwrap();
    }
    asked(
        &mut w,
        "SELECT k, v FROM fo.u ORDER BY k",
        &["1|10", "2|20", "3|30"],
    );
}

#[test]
#[cfg(feature = "standalone")]
fn a_volatile_function_s_statement_sees_the_rows_written_before_it_beside_a_join_and_past_groups() {
    // As 18.6 answered each over the same DDL and rows, each statement rolled back (2026-11-16).
    let path = written("sees-its-write-joined", SEES);
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO fo.u VALUES (1, 10), (2, 20), (3, 30)")
        .unwrap();
    w.execute("CREATE TABLE fo.src (k integer PRIMARY KEY, v integer)")
        .unwrap();
    w.execute("INSERT INTO fo.src VALUES (1, 10), (2, 20), (3, 30), (4, 40)")
        .unwrap();
    // A WHERE beside a join: each pair's call sees the rows deleted or set before it.
    for (sql, want) in [
        (
            "UPDATE fo.u AS t SET v = 0 FROM fo.src s WHERE s.k = t.k AND fo.ucount() > 0 \
             AND fo.usumv() > 30 RETURNING t.k, t.v",
            &["1|0", "2|0"][..],
        ),
        (
            "DELETE FROM fo.u AS t USING fo.src s WHERE s.k = t.k AND fo.ucount() > 1 RETURNING t.k",
            &["1", "2"],
        ),
        (
            "UPDATE fo.u AS t SET v = t.v * 2 FROM fo.src s WHERE s.k = t.k \
             AND fo.uget(t.k - 1) IS DISTINCT FROM 20 RETURNING t.k, t.v",
            &["1|20"],
        ),
        (
            "DELETE FROM fo.u AS t USING (VALUES (1), (2), (3)) s(k) WHERE s.k = t.k \
             AND fo.usumv() > 30 RETURNING t.k",
            &["1", "2"],
        ),
    ] {
        w.execute("BEGIN").unwrap();
        asked(&mut w, sql, want);
        w.execute("ROLLBACK").unwrap();
    }
    // An INSERT's question that groups: each group's call read as its row is written; one that is
    // DISTINCT makes every row on the snapshot before it writes one.
    for (sql, want) in [
        ("INSERT INTO fo.u SELECT 10 + k, fo.ucount() FROM fo.src GROUP BY k", "3,4,5,6"),
        ("INSERT INTO fo.u SELECT 10 + max(k), fo.ucount() FROM fo.src GROUP BY v % 2", "3"),
        (
            "INSERT INTO fo.u SELECT 10 + k, fo.usumv() FROM fo.src GROUP BY k HAVING k < 4",
            "60,120,240",
        ),
        ("INSERT INTO fo.u SELECT 10 + count(*), fo.ucount() FROM fo.src", "3"),
        ("INSERT INTO fo.u SELECT DISTINCT 10 + k, fo.ucount() FROM fo.src", "3,3,3,3"),
    ] {
        w.execute("BEGIN").unwrap();
        w.execute(sql).unwrap();
        asked(
            &mut w,
            "SELECT string_agg(v::text, ',' ORDER BY v) FROM fo.u WHERE k > 10",
            &[want],
        );
        w.execute("ROLLBACK").unwrap();
    }
    asked(
        &mut w,
        "SELECT k, v FROM fo.u ORDER BY k",
        &["1|10", "2|20", "3|30"],
    );
}

#[test]
#[cfg(feature = "standalone")]
fn a_volatile_function_s_statement_sees_the_rows_written_before_it_beside_the_statement_s_draws() {
    // As 18.6 answered each over the same DDL and rows, each statement rolled back, the sequence
    // set back before it (2026-11-21): each row's items read, the row written, then its RETURNING
    // drawn, before the next row.
    let path = written("sees-its-write-drawn", SEES);
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO fo.u VALUES (1, 10), (2, 20), (3, 30)")
        .unwrap();
    w.execute("CREATE TABLE fo.src (k integer PRIMARY KEY, v integer)")
        .unwrap();
    w.execute("INSERT INTO fo.src VALUES (1, 10), (2, 20), (3, 30), (4, 40)")
        .unwrap();
    w.execute("CREATE SEQUENCE fo.q").unwrap();
    for (sql, want, next) in [
        (
            "INSERT INTO fo.u SELECT 10 + k, fo.ucount() FROM fo.src WHERE k < 4 \
             RETURNING k, v, nextval('fo.q')",
            &["11|3|1", "12|4|2", "13|5|3"][..],
            "4",
        ),
        (
            "INSERT INTO fo.u SELECT 10 + k, fo.ucount() FROM fo.src WHERE k < 4 \
             RETURNING k, v, nextval('fo.q'), fo.ucount()",
            &["11|3|1|4", "12|4|2|5", "13|5|3|6"],
            "4",
        ),
        (
            "INSERT INTO fo.u SELECT 10 + k, fo.ucount() + nextval('fo.q') FROM fo.src WHERE k < 4 \
             RETURNING k, v, nextval('fo.q')",
            &["11|4|2", "12|7|4", "13|10|6"],
            "7",
        ),
        (
            "INSERT INTO fo.u SELECT 10 + k, nextval('fo.q') FROM fo.src WHERE k < 4 \
             RETURNING k, v, nextval('fo.q')",
            &["11|1|2", "12|3|4", "13|5|6"],
            "7",
        ),
        (
            "INSERT INTO fo.u SELECT nextval('fo.q') + 10, fo.ucount() FROM fo.src WHERE k < 4 \
             RETURNING k, v, nextval('fo.q')",
            &["11|3|2", "13|4|4", "15|5|6"],
            "7",
        ),
        (
            "INSERT INTO fo.u SELECT 10 + k, fo.ucount() FROM fo.src WHERE k < 4 ORDER BY k \
             RETURNING k, v, nextval('fo.q')",
            &["11|3|1", "12|4|2", "13|5|3"],
            "4",
        ),
        (
            "UPDATE fo.u SET v = fo.ucount() + nextval('fo.q') RETURNING k, v, nextval('fo.q')",
            &["1|4|2", "2|6|4", "3|8|6"],
            "7",
        ),
        (
            "DELETE FROM fo.u WHERE k < 3 RETURNING k, fo.ucount(), nextval('fo.q')",
            &["1|2|1", "2|1|2"],
            "3",
        ),
    ] {
        w.execute("SELECT setval('fo.q', 1, false)").unwrap();
        w.execute("BEGIN").unwrap();
        asked(&mut w, sql, want);
        w.execute("ROLLBACK").unwrap();
        asked(&mut w, "SELECT nextval('fo.q')", &[next]);
    }
    asked(
        &mut w,
        "SELECT k, v FROM fo.u ORDER BY k",
        &["1|10", "2|20", "3|30"],
    );
}

#[test]
#[cfg(feature = "standalone")]
fn a_written_table_s_column_is_named_by_its_schema_where_it_has_no_alias() {
    // As 18.6 answered each over the same DDL and rows, each statement rolled back (2026-11-16).
    let path = written("by-schema", SEES);
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO fo.u VALUES (1, 10), (2, 20), (3, 30)")
        .unwrap();
    w.execute("CREATE TABLE fo.src (k integer PRIMARY KEY, v integer)")
        .unwrap();
    w.execute("INSERT INTO fo.src VALUES (1, 10), (2, 20), (3, 30), (4, 40)")
        .unwrap();
    for (sql, want) in [
        (
            "UPDATE fo.u SET v = 0 FROM fo.src s WHERE s.k = fo.u.k AND fo.ucount() > 0 \
             AND fo.usumv() > 30 RETURNING fo.u.k, fo.u.v",
            &["1|0", "2|0"][..],
        ),
        (
            "UPDATE fo.u SET v = fo.u.v + s.v FROM fo.src s WHERE s.k = fo.u.k RETURNING fo.u.*",
            &["1|20", "2|40", "3|60"],
        ),
        (
            "DELETE FROM fo.u USING fo.src s WHERE s.k = fo.u.k AND s.v > 15 RETURNING fo.u.k",
            &["2", "3"],
        ),
        ("UPDATE fo.u SET v = 0 WHERE fo.u.k = 1 RETURNING fo.u.v", &["0"]),
        (
            "UPDATE fo.u SET v = fo.u.v + 1 WHERE fo.u.k < 3 RETURNING fo.u.k, fo.u.v * 2",
            &["1|22", "2|42"],
        ),
        ("DELETE FROM fo.u WHERE fo.u.k = 2 RETURNING fo.u.v, u.k", &["20|2"]),
        ("INSERT INTO fo.u VALUES (5, 50) RETURNING fo.u.k, fo.u.v", &["5|50"]),
    ] {
        w.execute("BEGIN").unwrap();
        asked(&mut w, sql, want);
        w.execute("ROLLBACK").unwrap();
    }
    // Under an alias, the name by its schema finds the table its alias hides.
    w.execute("BEGIN").unwrap();
    assert_eq!(
        refused(&mut w, "UPDATE fo.u AS x SET v = 0 WHERE x.k = 1 RETURNING fo.u.k"),
        "invalid reference to FROM-clause entry for table \"u\"\nHINT:  Perhaps you meant to reference \
         the table alias \"x\"."
    );
    w.execute("ROLLBACK").unwrap();
    // A table of `public` named by its schema, as the search path keys it (2026-11-17), in the
    // snail of `public`.
    drop(w);
    let mut w = Snail::open_writing(&weather::public_snail("own-by-schema")).unwrap();
    w.execute("CREATE TABLE pu (k integer PRIMARY KEY, v integer)").unwrap();
    w.execute("INSERT INTO pu VALUES (1, 10), (2, 20), (3, 30)").unwrap();
    for (sql, want) in [
        (
            "UPDATE pu SET v = public.pu.v + 1 WHERE public.pu.k < 3 RETURNING public.pu.k, public.pu.v",
            &["1|11", "2|21"][..],
        ),
        ("DELETE FROM pu WHERE public.pu.k = 2 RETURNING public.pu.v, pu.k", &["20|2"]),
    ] {
        w.execute("BEGIN").unwrap();
        asked(&mut w, sql, want);
        w.execute("ROLLBACK").unwrap();
    }
    w.execute("BEGIN").unwrap();
    assert_eq!(
        refused(&mut w, "UPDATE pu AS x SET v = 0 WHERE x.k = 1 RETURNING public.pu.k"),
        "invalid reference to FROM-clause entry for table \"pu\"\nHINT:  Perhaps you meant to reference \
         the table alias \"x\"."
    );
    w.execute("ROLLBACK").unwrap();
}

#[test]
#[cfg(feature = "standalone")]
fn a_grouped_question_s_item_reads_each_group_s_aggregates_and_columns_as_its_row_is_written() {
    // As 18.6 answered each over the same DDL and rows, each statement rolled back (2026-11-16).
    let path = written("sees-its-write-grouped", SEES);
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO fo.u VALUES (1, 10), (2, 20), (3, 30)")
        .unwrap();
    w.execute("CREATE TABLE fo.src (k integer PRIMARY KEY, v integer)")
        .unwrap();
    w.execute("INSERT INTO fo.src VALUES (1, 10), (2, 20), (3, 30), (4, 40)")
        .unwrap();
    // An item naming a column no key is, or an aggregate, read past the groups with each group's
    // values of them.
    for (sql, want) in [
        ("INSERT INTO fo.u SELECT 10 + k, fo.ucount() + v - v FROM fo.src GROUP BY k", "3,4,5,6"),
        ("INSERT INTO fo.u SELECT 10 + k, fo.ucount() + count(*) FROM fo.src GROUP BY k", "4,5,6,7"),
        (
            "INSERT INTO fo.u SELECT 10 + max(k), fo.ucount() + count(*) FROM fo.src GROUP BY v % 20",
            "5,6",
        ),
        (
            "INSERT INTO fo.u SELECT 10 + k, fo.usumv() - sum(v) + sum(v) - fo.usumv() + fo.ucount() \
             FROM fo.src GROUP BY k",
            "3,4,5,6",
        ),
        ("INSERT INTO fo.u SELECT 10 + k, fo.ucount() * 0 + max(v) FROM fo.src GROUP BY k", "10,20,30,40"),
    ] {
        w.execute("BEGIN").unwrap();
        w.execute(sql).unwrap();
        asked(
            &mut w,
            "SELECT string_agg(v::text, ',' ORDER BY v) FROM fo.u WHERE k > 10",
            &[want],
        );
        w.execute("ROLLBACK").unwrap();
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_return_type_mismatch_names_the_type_as_the_search_path_finds_it() {
    let mut w = Snail::open_writing(&written("o120", "CREATE SCHEMA s; CREATE TABLE s.k (id int);")).unwrap();
    rows(&mut w, "SET search_path = s, pg_catalog, public");
    rows(&mut w, "CREATE TYPE s.int4range AS ENUM ('a', 'b')");
    let mismatch = |r: &str, why: &str| format!("return type mismatch in function declared to return {r}\nDETAIL:  {why}");
    // Each names its function in its CONTEXT.
    let named = |sql: &str, want: String| format!("{want}\nCONTEXT:  SQL function \"{}\"", &sql["CREATE FUNCTION s.".len()..][..2]);
    for (sql, want) in [
        ("CREATE FUNCTION s.fd() RETURNS int4range LANGUAGE sql RETURN 'b'", mismatch("int4range", "Actual return type is text.")),
        ("CREATE FUNCTION s.fe() RETURNS int4range LANGUAGE sql AS 'SELECT 1'", mismatch("int4range", "Actual return type is integer.")),
        (
            "CREATE FUNCTION s.ff() RETURNS pg_catalog.int4range LANGUAGE sql AS 'SELECT 1'",
            mismatch("pg_catalog.int4range", "Actual return type is integer."),
        ),
        (
            "CREATE FUNCTION s.fg() RETURNS s.int4range LANGUAGE sql AS 'SELECT 1, 2'",
            mismatch("int4range", "Final statement must return exactly one column."),
        ),
    ] {
        assert_eq!(refused(&mut w, sql), named(sql, want), "{sql}");
    }
    rows(&mut w, "SET search_path = public");
    for (sql, want) in [
        ("CREATE FUNCTION s.fh() RETURNS s.int4range LANGUAGE sql AS 'SELECT 1'", mismatch("s.int4range", "Actual return type is integer.")),
        ("CREATE FUNCTION s.fi() RETURNS int4range LANGUAGE sql AS 'SELECT 1'", mismatch("int4range", "Actual return type is integer.")),
        ("CREATE FUNCTION s.fj() RETURNS SETOF s.int4range LANGUAGE sql AS 'SELECT 1'", mismatch("s.int4range", "Actual return type is integer.")),
    ] {
        assert_eq!(refused(&mut w, sql), named(sql, want), "{sql}");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_with_s_write_whose_returning_its_question_never_reads_is_made_as_18_6_makes_it() {
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.q (id int, a text);";
    let mut w = Snail::open_writing(&written("with-write", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.q VALUES (1, 'x')");
    for sql in [
        "CREATE FUNCTION s.fw() RETURNS int LANGUAGE sql AS 'WITH w AS (UPDATE s.q SET a = ''w'' RETURNING q.id) SELECT 1'",
        "CREATE FUNCTION s.fv() RETURNS int LANGUAGE sql AS 'WITH w AS (UPDATE s.q SET a = ''w'' RETURNING id) SELECT 1'",
        "CREATE FUNCTION s.fu() RETURNS int LANGUAGE sql AS 'WITH w AS (INSERT INTO s.q VALUES (3, ''w'') RETURNING id) SELECT 1'",
        "CREATE FUNCTION s.fy() RETURNS int LANGUAGE sql AS 'SELECT 2; WITH w AS (UPDATE s.q SET a = ''w'' RETURNING id) SELECT 1'",
        "CREATE FUNCTION s.fx() RETURNS int LANGUAGE sql BEGIN ATOMIC WITH w AS (UPDATE s.q SET a = 'w' RETURNING id) SELECT 1; SELECT 2; END",
    ] {
        rows(&mut w, sql);
    }
    asked(&mut w, "SELECT s.fw(), s.fy(), s.fx()", &["1|1|2"]);
    asked(&mut w, "SELECT id, a FROM s.q ORDER BY id", &["1|w"]);
}

// A call in FROM of a set-returning function 18.6's planner inlines is read as part of the
// statement, as the LATERAL subquery its body makes, its tables read once and not once a call; a
// STRICT one, one called WITH ORDINALITY and one whose argument names a relation its body names too
// stay calls. Every answer as 18.6 gave it (asked 2026-12-06 in `warren_snail_probe_line6`,
// `tmp/wrong34n/r4t.probe`), R4 of the cycle.
#[cfg(feature = "standalone")]
#[test]
fn a_call_in_from_18_6_inlines_is_read_as_part_of_the_statement_its_tables_read_once() {
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.fo (id int PRIMARY KEY, k int); \
         CREATE TABLE s.fu (k int PRIMARY KEY, v int); \
         CREATE FUNCTION s.vs(int) RETURNS SETOF int LANGUAGE sql STABLE AS 'SELECT v FROM s.fu WHERE k = $1'; \
         CREATE FUNCTION s.vt(a int) RETURNS TABLE (v int, w bigint) LANGUAGE sql STABLE AS 'SELECT v, v * 2 FROM s.fu WHERE k = a'; \
         CREATE FUNCTION s.vstrict(int) RETURNS SETOF int LANGUAGE sql STABLE STRICT AS 'SELECT v FROM s.fu WHERE k = $1'; \
         CREATE FUNCTION s.vd(a int, b int DEFAULT 0) RETURNS SETOF int LANGUAGE sql STABLE AS 'SELECT v + b FROM s.fu WHERE k = a'; \
         CREATE FUNCTION s.vr(int) RETURNS SETOF s.fu LANGUAGE sql STABLE AS 'SELECT * FROM s.fu WHERE k >= $1 ORDER BY k LIMIT 2'; \
         CREATE FUNCTION s.vn(numeric) RETURNS SETOF int LANGUAGE sql STABLE AS 'SELECT v FROM s.fu WHERE k = $1';";
    let path = written("inlined-from", ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "SET search_path = s, public");
    rows(&mut w, "INSERT INTO fo SELECT g, g FROM generate_series(1, 40) g");
    rows(&mut w, "INSERT INTO fu SELECT g, g * 10 FROM generate_series(1, 40) g");
    for (sql, want) in [
        ("SELECT count(*), sum(v) FROM fo, vs(fo.k) v", &["40|8200"][..]),
        ("SELECT count(*), sum(v) FROM fo, vstrict(fo.k) v", &["40|8200"]),
        ("SELECT fo.id, v.* FROM fo, vt(fo.k) v WHERE fo.id <= 3 ORDER BY 1", &["1|10|20", "2|20|40", "3|30|60"]),
        ("SELECT fo.id, x FROM fo, vs(fo.k) AS x WHERE fo.id <= 2 ORDER BY 1", &["1|10", "2|20"]),
        ("SELECT * FROM vs(3)", &["30"]),
        ("SELECT vs FROM vs(3)", &["30"]),
        ("SELECT v FROM vs(3) AS v", &["30"]),
        ("SELECT y, x.y FROM vs(3) AS x(y)", &["30|30"]),
        ("SELECT vs.vs + 1 FROM vs(4)", &["41"]),
        ("SELECT fo.id, d FROM fo, vd(fo.k) d WHERE id <= 2 ORDER BY 1", &["1|10", "2|20"]),
        ("SELECT fo.id, d FROM fo, vd(b => 1, a => fo.k) d WHERE id <= 2 ORDER BY 1", &["1|11", "2|21"]),
        ("SELECT * FROM vr(2)", &["2|20", "3|30"]),
        ("SELECT fo.id, r.v FROM fo, vr(fo.k) r WHERE fo.id <= 2 ORDER BY 1, 2", &["1|10", "1|20", "2|20", "2|30"]),
        ("SELECT count(*), sum(v) FROM fo, vs(k) v", &["40|8200"]),
        ("SELECT count(*), sum(v) FROM fo AS u, vs(u.k) v", &["40|8200"]),
        ("SELECT count(*), sum(x) FROM fo AS fu, vs(fu.k) x", &["40|8200"]),
        ("SELECT * FROM vs('3')", &["30"]),
        ("SELECT * FROM vs(3) WITH ORDINALITY", &["30|1"]),
        ("SELECT count(*), sum(v) FROM fo, vn(fo.k) v", &["40|8200"]),
        ("SELECT count(*) FROM fo, vs(fo.k + 1) v", &["39"]),
        ("SELECT count(*), sum(v) FROM fo LEFT JOIN vs(fo.k * 2) v ON true", &["40|4200"]),
        ("SELECT count(*) FROM fo, vs(NULL) v", &["0"]),
    ] {
        asked(&mut w, sql, want);
    }
    assert_eq!(refused(&mut w, "SELECT * FROM vs(1.5)"), no_function("vs(numeric)"));
    // Inlined, it is read as the LATERAL subquery written out is: one round along both tables' keys,
    // the column pages it predicts the same.
    let plan = |w: &mut Snail, sql: &str| -> (String, String) {
        let lines = rows(w, &format!("EXPLAIN (ANALYZE, BUFFERS) {sql}"));
        let predicted = lines
            .iter()
            .find_map(|l| l.split_once(" of columns predicted"))
            .and_then(|(before, _)| before.rsplit(' ').next())
            .unwrap_or_default()
            .to_string();
        (lines[0].clone(), predicted)
    };
    let written_out = plan(&mut w, "SELECT count(*), sum(v) FROM fo, LATERAL (SELECT v FROM s.fu WHERE k = fo.k) v");
    assert_eq!(plan(&mut w, "SELECT count(*), sum(v) FROM fo, vs(fo.k) v"), written_out);
    assert_eq!(plan(&mut w, "SELECT count(*), sum(v) FROM fo, vs(k) v"), written_out);
    assert_ne!(plan(&mut w, "SELECT count(*), sum(v) FROM fo, vstrict(fo.k) v"), written_out);
}

// A FROM's call that stays a call, STRICT here, reads a column given it by name, its arguments
// named out of their order, in a subquery too, and gives NULL's call no row. Every answer as 18.6
// gave it (asked 2026-12-07 in `warren_snail_probe_line6`, `tmp/wrong34o/r544.probe`), R544.
#[cfg(feature = "standalone")]
#[test]
fn a_call_reads_a_column_given_it_by_name_its_arguments_named_out_of_their_order() {
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.fo (id int PRIMARY KEY, k int); \
         CREATE TABLE s.fu (k int PRIMARY KEY, v int); \
         CREATE FUNCTION s.vds(a int, b int DEFAULT 0) RETURNS SETOF int LANGUAGE sql STABLE STRICT AS 'SELECT v + b FROM s.fu WHERE k = a'; \
         CREATE FUNCTION s.vdn(a int, b int DEFAULT 0) RETURNS SETOF int LANGUAGE sql STABLE AS 'SELECT v + b FROM s.fu WHERE k = a';";
    let path = written("named-out-of-order", ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "SET search_path = s, public");
    rows(&mut w, "INSERT INTO fo SELECT g, g FROM generate_series(1, 40) g");
    rows(&mut w, "INSERT INTO fu SELECT g, g * 10 FROM generate_series(1, 40) g");
    for (sql, want) in [
        ("SELECT fo.id, d FROM fo, vds(b => 1, a => fo.k) d WHERE id <= 2 ORDER BY 1", &["1|11", "2|21"][..]),
        ("SELECT fo.id, d FROM fo, vds(a => fo.k) d WHERE id <= 2 ORDER BY 1", &["1|10", "2|20"]),
        ("SELECT fo.id, d FROM fo, vds(b => fo.id, a => fo.k + 1) d WHERE id <= 2 ORDER BY 1", &["1|21", "2|32"]),
        ("SELECT fo.id, d FROM fo, vds(b => k, a => id) d WHERE id <= 2 ORDER BY 1", &["1|11", "2|22"]),
        ("SELECT fo.id, d FROM fo, vds(fo.k, b => 2) d WHERE id <= 2 ORDER BY 1", &["1|12", "2|22"]),
        ("SELECT fo.id, d FROM fo, vdn(b => 1, a => fo.k) d WHERE id <= 2 ORDER BY 1", &["1|11", "2|21"]),
        ("SELECT fo.id, d FROM fo LEFT JOIN LATERAL vds(b => 1, a => fo.k + 39) d ON true WHERE id <= 2 ORDER BY 1", &["1|401", "2|NULL"]),
        ("SELECT fo.id, (SELECT count(*) FROM vds(b => 1, a => fo.k)) FROM fo WHERE id <= 2 ORDER BY 1", &["1|1", "2|1"]),
        ("SELECT fo.id, vds(b => 1, a => fo.k) FROM fo WHERE id <= 2 ORDER BY 1", &["1|11", "2|21"]),
        ("SELECT fo.id, d FROM fo, vds(b => NULL, a => fo.k) d WHERE id <= 2 ORDER BY 1", &[] as &[&str]),
        ("SELECT * FROM vds(b => 1, a => 3)", &["31"]),
    ] {
        asked(&mut w, sql, want);
    }
}

// A call 18.6 inlines whose body is not one SELECT over plain tables, a subquery in its FROM, a
// star over a join, is inlined too, read inside the casts to its declared types (a VALUES list
// stays a call); and a LATERAL subquery whose FROM is one plain derived table is read as that
// SELECT, as 18.6 pulls it up, its round the unwrapped form's. Every answer as 18.6 gave it (asked
// 2026-12-07 in `warren_snail_probe_line6`, `tmp/wrong34o/r4t.probe`), R4 of the cycle.
#[cfg(feature = "standalone")]
#[test]
fn a_call_18_6_inlines_whose_body_is_no_plain_select_is_read_as_its_lateral_pulled_up() {
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.fo (id int PRIMARY KEY, k int); \
         CREATE TABLE s.fu (k int PRIMARY KEY, v int); \
         CREATE FUNCTION s.vs(int) RETURNS SETOF int LANGUAGE sql STABLE AS 'SELECT v FROM s.fu WHERE k = $1'; \
         CREATE FUNCTION s.vq(int) RETURNS SETOF int LANGUAGE sql STABLE AS 'SELECT x FROM (SELECT v AS x FROM s.fu WHERE k = $1) q'; \
         CREATE FUNCTION s.vv(int) RETURNS SETOF int LANGUAGE sql STABLE AS 'VALUES ($1), ($1 + 1)'; \
         CREATE FUNCTION s.vj(int) RETURNS TABLE (id int, k int, k2 int, v int) LANGUAGE sql STABLE AS 'SELECT * FROM s.fo JOIN s.fu ON fu.k = fo.k WHERE fo.id = $1';";
    let path = written("inlined-wrapped", ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "SET search_path = s, public");
    rows(&mut w, "INSERT INTO fo SELECT g, g FROM generate_series(1, 40) g");
    rows(&mut w, "INSERT INTO fu SELECT g, g * 10 FROM generate_series(1, 40) g");
    for (sql, want) in [
        ("SELECT count(*), sum(v) FROM fo, vq(fo.k) v", &["40|8200"][..]),
        ("SELECT fo.id, x FROM fo, vq(fo.k) x WHERE fo.id <= 2 ORDER BY 1", &["1|10", "2|20"]),
        ("SELECT count(*), sum(v) FROM fo, vv(fo.k) v", &["80|1680"]),
        ("SELECT * FROM vv(3)", &["3", "4"]),
        ("SELECT j.* FROM fo, vj(fo.id) j WHERE fo.id <= 2 ORDER BY 1", &["1|1|1|10", "2|2|2|20"]),
        ("SELECT count(*), sum(v) FROM fo, LATERAL (SELECT q.c1::int FROM (SELECT v FROM s.fu WHERE k = fo.k) AS q(c1)) AS v(v)", &["40|8200"]),
        ("SELECT count(*), sum(c1) FROM fo, LATERAL (SELECT q.* FROM (SELECT v FROM s.fu WHERE k = fo.k) AS q(c1)) AS v", &["40|8200"]),
        ("SELECT fo.id, v.* FROM fo, LATERAL (SELECT c1 + 1 AS a, q.c1 FROM (SELECT v, k FROM s.fu WHERE k = fo.k) AS q(c1) WHERE q.k < 3) AS v ORDER BY 1", &["1|11|10", "2|21|20"]),
        ("SELECT count(*), sum(c1) FROM fo, LATERAL (SELECT q.c1 FROM (SELECT v FROM s.fu WHERE k = fo.k) AS q(c1)) AS v", &["40|8200"]),
        ("SELECT count(*), sum(x) FROM fo AS fu, LATERAL (SELECT q.c1 + fu.id AS x FROM (SELECT v FROM s.fu WHERE k = fu.k) AS q(c1)) AS l", &["1600|360800"]),
    ] {
        asked(&mut w, sql, want);
    }
    // Pulled up, the wrapped form and the inlined body with a subquery in its FROM are read as the
    // LATERAL subquery written out is: one round along both tables' keys, its column pages the same.
    let plan = |w: &mut Snail, sql: &str| -> (String, String) {
        let lines = rows(w, &format!("EXPLAIN (ANALYZE, BUFFERS) {sql}"));
        let predicted = lines
            .iter()
            .find_map(|l| l.split_once(" of columns predicted"))
            .and_then(|(before, _)| before.rsplit(' ').next())
            .unwrap_or_default()
            .to_string();
        (lines[0].clone(), predicted)
    };
    let written_out = plan(&mut w, "SELECT count(*), sum(v) FROM fo, LATERAL (SELECT v FROM s.fu WHERE k = fo.k) v");
    for sql in [
        "SELECT count(*), sum(v) FROM fo, LATERAL (SELECT q.c1::int FROM (SELECT v FROM s.fu WHERE k = fo.k) AS q(c1)) AS v(v)",
        "SELECT count(*), sum(v) FROM fo, vq(fo.k) v",
        "SELECT count(*), sum(v) FROM fo, vs(fo.k) v",
    ] {
        assert_eq!(plan(&mut w, sql), written_out, "{sql}");
    }
}

// A call of an SQL function whose body is a VALUES list, inlined as 18.6 inlines it (asked of 18.6
// 2026-12-07 in `warren_snail_probe_line6`, `tmp/wrong34p/vb.probe`), after R547.
#[cfg(feature = "standalone")]
#[test]
fn a_call_whose_body_is_a_values_list_is_read_as_its_lateral_values_list() {
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.fo (id int PRIMARY KEY, k int); \
         CREATE FUNCTION s.vv(int) RETURNS SETOF int LANGUAGE sql STABLE AS 'VALUES ($1), ($1 + 1)'; \
         CREATE FUNCTION s.vv2(int) RETURNS TABLE (a int, b text) LANGUAGE sql STABLE AS 'VALUES ($1, ''x''), ($1 + 1, NULL)'; \
         CREATE FUNCTION s.vvn(int) RETURNS SETOF numeric LANGUAGE sql STABLE AS 'VALUES ($1), (1.5)'; \
         CREATE FUNCTION s.vd(int, int) RETURNS SETOF int LANGUAGE sql STABLE AS 'VALUES ($1), ($1 + 1)';";
    let path = written("inlined-values", ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "SET search_path = s, public");
    rows(&mut w, "INSERT INTO fo SELECT g, g FROM generate_series(1, 40) g");
    for (sql, want) in [
        ("SELECT count(*), sum(v) FROM fo, vv(fo.k) AS v", &["80|1680"][..]),
        ("SELECT * FROM fo, vv2(fo.k) WHERE fo.id < 3 ORDER BY 1, 3", &["1|1|1|x", "1|1|2|NULL", "2|2|2|x", "2|2|3|NULL"]),
        ("SELECT fo.id, v FROM fo, vvn(fo.k) AS v WHERE fo.id < 3 ORDER BY 1, 2", &["1|1", "1|1.5", "2|1.5", "2|2"]),
        ("SELECT * FROM vv(3)", &["3", "4"]),
    ] {
        asked(&mut w, sql, want);
    }
    // Inlined, an argument the body does not read is never computed, as 18.6 never computes it.
    asked(&mut w, "SELECT * FROM fo, vd(fo.k, fo.k / 0) AS v WHERE fo.id = 1 ORDER BY 3", &["1|1|1", "1|1|2"]);
}

const OVER_DOMAIN: &str = "CREATE SCHEMA rd; \
     CREATE TABLE rd.p (id integer PRIMARY KEY); \
     CREATE DOMAIN rd.d AS integer CHECK (VALUE > 0); \
     CREATE FUNCTION rd.dn(a rd.d, b rd.d) RETURNS boolean LANGUAGE sql AS 'SELECT a = b'; \
     CREATE FUNCTION rd.dr(integer) RETURNS rd.d LANGUAGE sql AS 'SELECT $1'; \
     CREATE FUNCTION rd.ds(n integer) RETURNS SETOF rd.d LANGUAGE sql AS 'SELECT g FROM generate_series(1, $1) g'; \
     CREATE FUNCTION rd.dz(n integer) RETURNS SETOF rd.d LANGUAGE sql AS 'SELECT g FROM generate_series(0, $1) g'; \
     CREATE FUNCTION rd.dd(a rd.d DEFAULT 0) RETURNS integer LANGUAGE sql AS 'SELECT 7'; \
     CREATE FUNCTION rd.du(a rd.d) RETURNS integer LANGUAGE sql STRICT AS 'SELECT 7'; \
     CREATE FUNCTION rd.near(a rd.d, b rd.d) RETURNS boolean LANGUAGE sql AS 'SELECT abs(a - b) < 2'; \
     CREATE FUNCTION rd.near(a integer, b integer) RETURNS boolean LANGUAGE sql AS 'SELECT false';";

#[test]
fn a_function_over_a_domain_takes_and_gives_the_domain_s_values() {
    // Each argument and the result taken as the domain its parameter or RETURNS declares: its CHECK
    // met where a body inlined reaches the argument (a DEFAULT the body never reads is never met),
    // a STRICT one answering NULL first, a set's every row; the call chosen by the domains its
    // parameters are declared of; the catalog naming the domain. As 18.6 answered (2026-12-08).
    let mut s = Snail::open(&written("over-domain", OVER_DOMAIN)).unwrap();
    let mut ask = |q: &str| question(&mut s, q);
    let check = "value for domain rd.d violates check constraint \"d_check\"";
    assert_eq!(ask("SELECT rd.dn(1, 1), rd.dn(1, 2), rd.dn(NULL, 1)").unwrap(), ["t|f|NULL"]);
    assert_eq!(ask("SELECT x, rd.dn(x, 1) FROM generate_series(1, 2) x").unwrap(), ["1|t", "2|f"]);
    assert!(ask("SELECT rd.dn(0, 1)").unwrap_err().starts_with(check));
    assert_eq!(ask("SELECT rd.dr(1)").unwrap(), ["1"]);
    assert!(ask("SELECT rd.dr(0)").unwrap_err().starts_with(check));
    assert_eq!(ask("SELECT * FROM rd.ds(2)").unwrap(), ["1", "2"]);
    assert!(ask("SELECT * FROM rd.dz(2)").unwrap_err().starts_with(check));
    assert_eq!(ask("SELECT rd.dd(2), rd.dd()").unwrap(), ["7|7"]);
    assert_eq!(ask("SELECT rd.du(NULL), rd.du(1)").unwrap(), ["NULL|7"]);
    assert_eq!(ask("SELECT rd.near(1, 2)").unwrap(), ["f"]);
    assert_eq!(
        ask("SELECT pg_get_function_arguments('rd.dn'::regproc), pg_get_function_result('rd.dr'::regproc)")
            .unwrap(),
        ["a rd.d, b rd.d|rd.d"]
    );
    assert_eq!(ask("SELECT 'rd.dn'::regproc::regprocedure").unwrap(), ["rd.dn(rd.d,rd.d)"]);
    assert_eq!(
        ask("SELECT count(*) FROM pg_depend WHERE refobjid = 'rd.d'::regtype AND classid = 'pg_proc'::regclass")
            .unwrap(),
        ["8"]
    );
    assert_eq!(ask("SELECT rd.dn(1.5, 1)").unwrap_err(), no_function("rd.dn(numeric, integer)"));
}

const FROM_CALL: &str = "CREATE SCHEMA rf; \
     CREATE TABLE rf.p (id integer PRIMARY KEY); \
     CREATE DOMAIN rf.d AS integer CHECK (VALUE > 0); \
     CREATE FUNCTION rf.dv(n integer) RETURNS SETOF integer LANGUAGE sql VOLATILE AS 'SELECT g FROM generate_series(1, n) g'; \
     CREATE FUNCTION rf.dw(n rf.d) RETURNS SETOF integer LANGUAGE sql AS 'SELECT g FROM generate_series(1, n) g'; \
     CREATE FUNCTION rf.ds(n integer) RETURNS SETOF rf.d LANGUAGE sql AS 'SELECT g FROM generate_series(1, n) g'; \
     CREATE FUNCTION rf.dx(n integer) RETURNS SETOF integer LANGUAGE sql STRICT AS 'SELECT g + n FROM generate_series(1, n) g'; \
     CREATE FUNCTION rf.dy(n integer) RETURNS SETOF integer LANGUAGE sql VOLATILE AS 'SELECT generate_series FROM generate_series(n, n + 1)'; \
     CREATE FUNCTION rf.dz(n integer) RETURNS SETOF integer LANGUAGE sql VOLATILE AS 'SELECT x FROM generate_series(1, n) g(x)'; \
     CREATE FUNCTION rf.da(n integer) RETURNS SETOF bigint LANGUAGE sql VOLATILE AS 'SELECT p.id + g FROM rf.p, generate_series(p.id, n) g'; \
     CREATE FUNCTION rf.db(n integer) RETURNS SETOF integer LANGUAGE sql VOLATILE AS 'SELECT n FROM generate_series(1, 2) n'; \
     CREATE FUNCTION rf.dc(id integer) RETURNS SETOF integer LANGUAGE sql VOLATILE AS 'SELECT id FROM rf.p, generate_series(1, id) g'; \
     CREATE FUNCTION rf.dg(n integer) RETURNS SETOF integer LANGUAGE sql VOLATILE AS 'SELECT g FROM generate_series(1, n) g, generate_series(1, g) h';";

#[test]
#[cfg(feature = "standalone")]
fn a_parameter_named_in_the_arguments_of_a_function_in_its_body_s_from_is_the_parameter() {
    // A function in FROM reads its arguments laterally: the parameter, or a column of an item
    // before it, never its own columns; its one column named by its alias or itself, a column of
    // that name coming before a parameter. Called (VOLATILE, STRICT, over a domain) and inlined
    // alike. As 18.6 answered (2026-12-08).
    let mut w = Snail::open_writing(&written("from-call", FROM_CALL)).unwrap();
    rows(&mut w, "INSERT INTO rf.p VALUES (1), (2)");
    for (sql, want) in [
        ("SELECT * FROM rf.dv(2)", &["1", "2"][..]),
        ("SELECT rf.dv(2)", &["1", "2"]),
        ("SELECT * FROM rf.dw(2)", &["1", "2"]),
        ("SELECT * FROM rf.ds(2)", &["1", "2"]),
        ("SELECT * FROM rf.dx(2)", &["3", "4"]),
        ("SELECT * FROM rf.dy(2)", &["2", "3"]),
        ("SELECT * FROM rf.dz(2)", &["1", "2"]),
        ("SELECT * FROM rf.da(2)", &["2", "3", "4"]),
        ("SELECT * FROM rf.db(5)", &["1", "2"]),
        ("SELECT * FROM rf.dc(1)", &["1", "2", "2"]),
        ("SELECT * FROM rf.dg(2)", &["1", "2", "2"]),
    ] {
        asked(&mut w, sql, want);
    }
    assert!(refused(
        &mut w,
        "CREATE FUNCTION rf.de(n integer) RETURNS SETOF integer LANGUAGE sql VOLATILE AS 'SELECT g FROM generate_series(1, m) g'"
    )
    .starts_with("column \"m\" does not exist"));
    assert!(refused(
        &mut w,
        "CREATE FUNCTION rf.df(n integer) RETURNS SETOF integer LANGUAGE sql VOLATILE AS 'SELECT g FROM generate_series(1, g) g'"
    )
    .starts_with("column \"g\" does not exist"));
}

const DOMAIN_VALUE: &str = "CREATE SCHEMA rv; \
     CREATE DOMAIN rv.d AS integer CHECK (VALUE > 0); \
     CREATE DOMAIN rv.e AS integer; \
     CREATE TABLE rv.t (k integer PRIMARY KEY, v rv.d, w rv.e); \
     CREATE FUNCTION rv.near(a integer, b integer) RETURNS boolean LANGUAGE sql AS 'SELECT false'; \
     CREATE FUNCTION rv.near(a rv.d, b rv.d) RETURNS boolean LANGUAGE sql AS 'SELECT true'; \
     CREATE FUNCTION rv.over(a rv.d) RETURNS text LANGUAGE sql AS 'SELECT ''d'''; \
     CREATE FUNCTION rv.over(a rv.e) RETURNS text LANGUAGE sql AS 'SELECT ''e'''; \
     CREATE FUNCTION rv.dr(a integer) RETURNS rv.d LANGUAGE sql AS 'SELECT a'; \
     CREATE FUNCTION rv.dp(a rv.d) RETURNS text LANGUAGE sql AS 'SELECT pg_typeof(a)::text'; \
     CREATE FUNCTION rv.dq(a rv.d) RETURNS text LANGUAGE sql AS 'SELECT rv.over(a)';";

#[test]
#[cfg(feature = "standalone")]
fn a_domain_s_value_chooses_the_call_over_its_domain_and_is_typed_as_its_domain() {
    // A column of a domain, a cast to one, a call returning one and a parameter of one inside a
    // body each give a value of the domain: a call over it takes the form over the domain before
    // the base type's, and pg_typeof names the domain. As 18.6 answered (2026-12-08).
    let mut w = Snail::open_writing(&written("domain-value", DOMAIN_VALUE)).unwrap();
    rows(&mut w, "INSERT INTO rv.t VALUES (1, 1, 1), (2, 2, 2)");
    for (sql, want) in [
        ("SELECT rv.near(1::rv.d, 2::rv.d), rv.near(1, 2), rv.near(1::rv.d, 2)", &["t|f|f"][..]),
        ("SELECT rv.over(1::rv.d), rv.over(1::rv.e), rv.over(rv.dr(1))", &["d|e|d"]),
        (
            "SELECT rv.over(v), rv.over(w), rv.near(v, v), rv.near(v, w), rv.near(k, k) FROM rv.t ORDER BY k",
            &["d|e|t|f|f", "d|e|t|f|f"],
        ),
        (
            "SELECT pg_typeof(1::rv.d), pg_typeof(v), pg_typeof(w), pg_typeof(rv.dr(1)), pg_typeof(v + 1), \
             pg_typeof((v)), pg_typeof(v::integer) FROM rv.t WHERE k = 1",
            &["rv.d|rv.d|rv.e|rv.d|integer|rv.d|integer"],
        ),
        ("SELECT rv.dp(1), rv.dq(1)", &["rv.d|d"]),
        ("SELECT pg_typeof(x) FROM (SELECT v AS x FROM rv.t) q LIMIT 1", &["rv.d"]),
        ("WITH w AS (SELECT v FROM rv.t) SELECT pg_typeof(v), rv.over(v) FROM w LIMIT 1", &["rv.d|d"]),
    ] {
        asked(&mut w, sql, want);
    }
    assert!(refused(&mut w, "SELECT rv.over(1)").starts_with("function rv.over(integer) is not unique"));
    rows(&mut w, "SET search_path = rv, public");
    asked(&mut w, "SELECT pg_typeof(v), pg_typeof(1::d) FROM rv.t LIMIT 1", &["d|d"]);
}

#[cfg(feature = "standalone")]
#[test]
fn a_ddl_given_whole_reads_set_from_current_as_a_new_session_holds_it_as_18_6_does() {
    // As 18.6 answered the same file run in a new session on 28818 (2026-12-08,
    // `tmp/p35c/w2.sql`): a snail's session begins at UTC, under its file's text search
    // configuration.
    let ddl = "CREATE SCHEMA wc; \
         CREATE FUNCTION wc.f1() RETURNS integer LANGUAGE sql SET my.y = '1' AS 'SELECT 1'; \
         CREATE FUNCTION wc.w1() RETURNS integer LANGUAGE sql SET search_path FROM CURRENT AS 'SELECT 1'; \
         CREATE FUNCTION wc.w2() RETURNS integer LANGUAGE sql SET work_mem FROM CURRENT SET extra_float_digits FROM CURRENT AS 'SELECT 1'; \
         CREATE FUNCTION wc.w3() RETURNS integer LANGUAGE sql SET DateStyle FROM CURRENT SET default_text_search_config FROM CURRENT SET TimeZone FROM CURRENT AS 'SELECT 1'; \
         CREATE FUNCTION wc.w4() RETURNS text LANGUAGE sql SET my.y FROM CURRENT AS $$SELECT current_setting('my.y')$$; \
         CREATE PROCEDURE wc.w6() LANGUAGE sql SET statement_timeout FROM CURRENT AS 'SELECT 1'; \
         CREATE FUNCTION wc.f3(a integer) RETURNS integer LANGUAGE sql AS 'SELECT 3'; \
         ALTER FUNCTION wc.f3 SET lock_timeout FROM CURRENT; \
         SET search_path = wc, public; \
         CREATE FUNCTION wc.w7() RETURNS integer LANGUAGE sql SET search_path FROM CURRENT AS 'SELECT 1';";
    let path = written("from-current-whole", ddl);
    let mut s = Snail::open(&path).unwrap();
    let config = "SELECT proname, proconfig FROM pg_proc WHERE pronamespace = 'wc'::regnamespace ORDER BY proname";
    let kept = [
        "f1|{my.y=1}",
        "f3|{lock_timeout=0}",
        "w1|{\"search_path=\\\"$user\\\", public\"}",
        "w2|{work_mem=4MB,extra_float_digits=1}",
        "w3|{\"DateStyle=ISO, MDY\",default_text_search_config=pg_catalog.simple,TimeZone=UTC}",
        "w4|{my.y=}",
        "w6|{statement_timeout=0}",
        "w7|{\"search_path=wc, public\"}",
    ];
    assert_eq!(question(&mut s, config).unwrap(), kept);
    assert_eq!(question(&mut s, "SELECT wc.w4()").unwrap(), [""]);
    // A custom name no statement before it met, as a new session has not met it.
    let never = "CREATE SCHEMA wn; \
         CREATE FUNCTION wn.f() RETURNS integer LANGUAGE sql SET my.never FROM CURRENT AS 'SELECT 1';";
    assert_eq!(
        Catalog::parse(never).unwrap_err().to_string(),
        "unrecognized configuration parameter \"my.never\""
    );
}

#[test]
fn a_ddl_given_whole_reads_from_current_under_write_s_lc_monetary_and_text_search_config() {
    // As 18.6 answered the file run in a session begun with them (2026-12-12, `tmp/p35e/i3.sql`,
    // `i3.pg`, `i3c.pg`).
    let ddl = "CREATE SCHEMA wm; \
         CREATE FUNCTION wm.m() RETURNS integer LANGUAGE sql SET lc_monetary FROM CURRENT \
         SET default_text_search_config FROM CURRENT AS 'SELECT 1';";
    let config = "SELECT proconfig FROM pg_proc WHERE pronamespace = 'wm'::regnamespace";
    #[cfg(feature = "collations")]
    {
        let begun = "{lc_monetary=en_GB.utf8,default_text_search_config=pg_catalog.english}";
        let catalog = Catalog::parse_begun(ddl, Some("en_GB.utf8"), Some("pg_catalog.english")).unwrap();
        let path = tmp("own-from-current-begun-gb.snail");
        warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
        assert_eq!(question(&mut Snail::open(&path).unwrap(), config).unwrap(), [begun]);
        // As 18.6 took them under C (2026-12-13, `tmp/y32/r636.sql`, `r636.pg.out`): a locale the
        // library opens, kept; a call of it refused where 18.6 answers £1.50 under it, the snail
        // answering under C; a locale none opens, refused in 18.6's words.
        let path = written(
            "set-lc-monetary-taken",
            "CREATE SCHEMA wm; CREATE FUNCTION wm.g() RETURNS text LANGUAGE sql \
             SET lc_monetary = 'en_GB.utf8' AS 'SELECT 1.5::money::text';",
        );
        let mut s = Snail::open(&path).unwrap();
        assert_eq!(question(&mut s, config).unwrap(), ["{lc_monetary=en_GB.utf8}"]);
        let e = question(&mut s, "SELECT wm.g()").unwrap_err().to_string();
        assert!(e.contains("SET lc_monetary to en_GB.utf8 is refused"), "{e}");
        let e = Catalog::parse(
            "CREATE SCHEMA wm; CREATE FUNCTION wm.x() RETURNS integer LANGUAGE sql \
             SET lc_monetary = 'nosuch' AS 'SELECT 1';",
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("invalid value for parameter \"lc_monetary\": \"nosuch\""), "{e}");
    }
    let begun = "{lc_monetary=C,default_text_search_config=pg_catalog.english}";
    let catalog = Catalog::parse_begun(ddl, Some("C"), Some("pg_catalog.english")).unwrap();
    let path = tmp("own-from-current-begun.snail");
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    assert_eq!(question(&mut Snail::open(&path).unwrap(), config).unwrap(), [begun]);
    // The command's write reads its DDL under its flags.
    let sql = tmp("own-from-current-begun.sql");
    std::fs::write(&sql, ddl).unwrap();
    let path = tmp("own-from-current-written.snail");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_warren-snail"))
        .arg("write")
        .arg(&path)
        .arg("--ddl")
        .arg(&sql)
        .args(["--text-search-config", "pg_catalog.english"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(question(&mut Snail::open(&path).unwrap(), config).unwrap(), [begun]);
    // Given none, a session begins under C and the file's default configuration.
    let path = written("from-current-unbegun", ddl);
    assert_eq!(
        question(&mut Snail::open(&path).unwrap(), config).unwrap(),
        ["{lc_monetary=C,default_text_search_config=pg_catalog.simple}"]
    );
}


#[cfg(feature = "standalone")]
#[test]
fn a_list_setting_s_elements_are_printed_as_literals_as_18_6_cuts_them() {
    // As 18.6 answered each on 28818 (2026-12-08, `tmp/p35c/i3.sql`, `i3b.sql`, `i3d.sql`).
    let long = "L".repeat(70);
    let made = |f: &str, set: &str| {
        format!("CREATE FUNCTION gl.{f}() RETURNS integer LANGUAGE sql SET {set} AS 'SELECT 1';")
    };
    let ddl = [
        "CREATE SCHEMA gl;".to_string(),
        made("g1", "search_path TO \"My S\", s"),
        made("g2", "search_path TO '$user', public"),
        made("g3", "search_path TO \"a\"\"b\", \" x \", \"A,B\", Up"),
        made("g4", "search_path TO 'it''s', \"My S\""),
        made("g7", "search_path TO 'My S'"),
        made("g9", "search_path TO 'a, b'"),
        made("g10", "my.l TO '\"x\", y'"),
        made("g11", &format!("search_path TO '{long}', b")),
    ]
    .join(" ");
    let path = written("list-settings", &ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "SET search_path = gl, \"My Schema\", public");
    rows(&mut w, &made("c1", "search_path FROM CURRENT").replace(';', ""));
    rows(&mut w, "RESET search_path");
    let def = |f: &str, set: &str| {
        format!(
            "CREATE OR REPLACE FUNCTION gl.{f}()\n RETURNS integer\n LANGUAGE sql\n SET {set}\nAS $function$SELECT 1$function$\n"
        )
    };
    for (f, set) in [
        ("g1", "search_path TO 'My S', 's'"),
        ("g2", "search_path TO '$user', 'public'"),
        ("g3", "search_path TO 'a\"b', ' x ', 'A,B', 'up'"),
        ("g4", "search_path TO 'it''s', 'My S'"),
        ("g7", "search_path TO 'My S'"),
        ("g9", "search_path TO 'a, b'"),
        ("g10", "\"my.l\" TO '\"x\", y'"),
        ("c1", "search_path TO 'gl', 'My Schema', 'public'"),
    ] {
        asked(&mut w, &format!("SELECT pg_get_functiondef('gl.{f}'::regproc)"), &[&def(f, set)]);
    }
    let set = format!("search_path TO '{long}', 'b'");
    asked(&mut w, "SELECT pg_get_functiondef('gl.g11'::regproc)", &[&def("g11", &set)]);
}

#[cfg(feature = "standalone")]
#[test]
fn a_routine_s_set_of_seed_is_read_as_set_reads_it_and_refused_where_the_routine_runs_as_18_6_does() {
    // As 18.6 answered each on 28818 (2026-12-08, `tmp/p35c/i4.sql`, `i4b.sql`).
    let ddl = "CREATE SCHEMA sd; \
         CREATE FUNCTION sd.f1() RETURNS integer LANGUAGE sql SET my.y = '1' AS 'SELECT 1';";
    let path = written("seed-set", ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    let invalid = "invalid value for parameter \"seed\": \"unavailable\"";
    let reset = "parameter \"seed\" cannot be reset";
    let locally = "parameter \"seed\" cannot be set locally in functions";
    let made = |set: &str| {
        format!("CREATE FUNCTION sd.d() RETURNS integer LANGUAGE sql SET {set} AS 'SELECT 1'")
    };
    for (set, want) in [
        ("seed TO 'unavailable'", invalid),
        ("seed FROM CURRENT", invalid),
        ("seed TO 2", "2 is outside the valid range for parameter \"seed\" (-1 .. 1)"),
        ("seed TO DEFAULT", reset),
        ("seed TO 0.5", locally),
    ] {
        assert_eq!(refused(&mut w, &made(set)), want, "{set}");
    }
    for (alter, want) in [("SET seed TO 'unavailable'", invalid), ("SET seed FROM CURRENT", invalid), ("RESET seed", reset)] {
        assert_eq!(refused(&mut w, &format!("ALTER FUNCTION sd.f1() {alter}")), want, "{alter}");
    }
    let config = "SELECT proconfig FROM pg_proc WHERE proname = 'f1'";
    asked(&mut w, config, &["{my.y=1}"]);
    rows(&mut w, "ALTER FUNCTION sd.f1() SET seed TO 0.5");
    asked(&mut w, config, &["{my.y=1,seed=0.5}"]);
    assert_eq!(refused(&mut w, "SELECT sd.f1()"), locally);
}

#[cfg(feature = "standalone")]
#[test]
fn a_quoted_name_of_no_bytes_is_refused_wherever_it_stands_as_18_6_s_scanner_refuses_it() {
    // As 18.6 answered each on 28818 (2026-12-13, `tmp/p35g/i2.sql`).
    let ddl = "CREATE SCHEMA zl; \
         CREATE TABLE zl.t (a integer); \
         CREATE FUNCTION zl.f() RETURNS integer LANGUAGE sql AS 'SELECT 1';";
    let path = written("zero-length", ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    let near = "zero-length delimited identifier at or near \"\"\"\"";
    let near_u = "zero-length delimited identifier at or near \"U&\"\"\"";
    for (sql, want) in [
        (
            "CREATE FUNCTION zl.g3() RETURNS int LANGUAGE sql SET search_path TO \"a\"\"b\", \"\", \" x \" AS 'SELECT 1'",
            near,
        ),
        ("CREATE FUNCTION zl.g4() RETURNS int LANGUAGE sql SET search_path TO \"\" AS 'SELECT 1'", near),
        ("CREATE FUNCTION zl.g5() RETURNS int LANGUAGE sql SET my.l TO \"\" AS 'SELECT 1'", near),
        ("ALTER FUNCTION zl.f() SET search_path TO a, \"\"", near),
        ("CREATE PROCEDURE zl.p1() LANGUAGE sql SET search_path TO \"\" AS 'SELECT 1'", near),
        ("SET search_path TO \"\"", near),
        ("SELECT \"\" FROM zl.t", near),
        ("SELECT 1 AS \"\"", near),
        ("CREATE TABLE zl.\"\" (a int)", near),
        ("SELECT U&\"\" FROM zl.t", near_u),
        ("CREATE FUNCTION zl.g7() RETURNS int LANGUAGE sql SET search_path TO U&\"\" AS 'SELECT 1'", near_u),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), e.to_string().as_str()), (Some("42601"), want), "{sql}");
    }
    asked(&mut w, "SELECT ''", &[""]);
    asked(&mut w, "SELECT count(*) FROM pg_proc WHERE proname ~ '^(g[0-9]|p1)$'", &["0"]);
    asked(&mut w, "SELECT proconfig FROM pg_proc WHERE proname = 'f'", &["NULL"]);
}

#[cfg(feature = "standalone")]
#[test]
fn a_routine_made_under_check_function_bodies_off_is_read_where_it_is_called_as_18_6_reads_it() {
    // As 18.6 answered each on 28818 (2026-12-13, `tmp/p35g/s3.sql`, `i3.sql`, `i3b.sql`, `i3d.sql`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t (id integer PRIMARY KEY, g integer, v integer, w text);";
    let path = written("unchecked", ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    let mismatch = |f: &str| {
        format!(
            "return type mismatch in function declared to return integer\nDETAIL:  Actual return type \
             is text.\nCONTEXT:  SQL function \"{f}\" during inlining"
        )
    };
    let dtsc = "invalid value for parameter \"default_text_search_config\": \"nosuch\"";
    let locally = "parameter \"seed\" cannot be set locally in functions";
    rows(&mut w, "SET check_function_bodies = off");
    for st in [
        "CREATE FUNCTION s.z1() RETURNS int LANGUAGE sql AS 'SELECT nope'",
        "CREATE FUNCTION s.z3() RETURNS int LANGUAGE sql AS 'SELECT ''a''::text'",
        "CREATE FUNCTION s.z4() RETURNS int LANGUAGE sql SET seed TO 0.5 AS 'SELECT 1'",
        "CREATE FUNCTION s.z5(w int) RETURNS bigint LANGUAGE sql AS $$SELECT sum(id * w) FROM s.t WHERE t.w = 'a'$$",
        "CREATE FUNCTION s.z7() RETURNS int LANGUAGE sql RETURN 'a'::text",
        "CREATE FUNCTION s.z8() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT 'a'::text; END",
        "CREATE FUNCTION s.z9() RETURNS int LANGUAGE sql AS 'SELECT count(*)::int FROM s.nosuch'",
        "CREATE FUNCTION s.z11() RETURNS int LANGUAGE sql SET search_path TO nosuch AS 'SELECT 1'",
        "CREATE FUNCTION s.z14() RETURNS int LANGUAGE sql AS 'SELECT 1; SELECT nope'",
        "CREATE PROCEDURE s.q1() LANGUAGE sql AS 'SELECT nope'",
        "CREATE FUNCTION s.z16() RETURNS void LANGUAGE sql AS 'INSERT INTO s.nosuch VALUES (1)'",
        "CREATE FUNCTION s.z17() RETURNS int LANGUAGE sql RETURN 7::bigint",
        "CREATE FUNCTION s.z18() RETURNS int LANGUAGE sql AS 'SELECT 7::bigint'",
    ] {
        rows(&mut w, st);
    }
    let noticed = w
        .execute("CREATE FUNCTION s.z13() RETURNS int LANGUAGE sql SET default_text_search_config TO 'nosuch' AS 'SELECT 1'")
        .unwrap()
        .notices;
    assert_eq!(noticed, ["NOTICE:  text search configuration \"nosuch\" does not exist"]);
    // Still read as they are made: a body in SQL's own words, a DEFAULT, a SET as SET reads it.
    for (st, want) in [
        ("CREATE FUNCTION s.z6() RETURNS int LANGUAGE sql RETURN nope", "column \"nope\" does not exist"),
        (
            "CREATE FUNCTION s.z10() RETURNS int LANGUAGE sql SET seed TO 2 AS 'SELECT 1'",
            "2 is outside the valid range for parameter \"seed\" (-1 .. 1)",
        ),
        (
            "CREATE FUNCTION s.z12() RETURNS int LANGUAGE sql SET work_mem TO '1kB' AS 'SELECT 1'",
            "1 kB is outside the valid range for parameter \"work_mem\" (64 kB .. 2147483647 kB)",
        ),
    ] {
        assert_eq!(unplaced(&refused(&mut w, st)), want, "{st}");
    }
    let configs = "SELECT proname, proconfig FROM pg_proc WHERE proconfig IS NOT NULL ORDER BY 1";
    let kept = ["z11|{search_path=nosuch}", "z13|{default_text_search_config=nosuch}", "z4|{seed=0.5}"];
    asked(&mut w, configs, &kept);
    let called = |w: &mut Snail| {
        for (sql, want) in [
            ("SELECT s.z3()", mismatch("z3")),
            ("SELECT s.z7()", mismatch("z7")),
            ("SELECT s.z8()", mismatch("z8")),
            ("SELECT s.z4()", locally.to_string()),
            (
                "SELECT s.z9()",
                concat!(
                    "relation \"s.nosuch\" does not exist\n",
                    "LINE 1: SELECT count(*)::int FROM s.nosuch\n",
                    "                                  ^\n",
                    "QUERY:  SELECT count(*)::int FROM s.nosuch\n",
                    "CONTEXT:  SQL function \"z9\" during inlining",
                )
                .to_string(),
            ),
            ("SELECT s.z13()", dtsc.to_string()),
            (
                // As 18.6 placed it (`tmp/p35i/i8.sql`).
                "SELECT s.z5(1)",
                concat!(
                    "operator does not exist: integer * text\n",
                    "LINE 1: SELECT sum(id * w) FROM s.t WHERE t.w = 'a'\n",
                    "                      ^\n",
                    "HINT:  No operator matches the given name and argument types. You might need to add \
                     explicit type casts.\n",
                    "QUERY:  SELECT sum(id * w) FROM s.t WHERE t.w = 'a'\n",
                    "CONTEXT:  SQL function \"z5\" during inlining",
                )
                .to_string(),
            ),
        ] {
            assert_eq!(refused(w, sql), want, "{sql}");
        }
        for sql in ["SELECT s.z1()", "SELECT s.z14()", "CALL s.q1()"] {
            let e = refused(w, sql);
            assert!(e.starts_with("column \"nope\" does not exist"), "{sql}: {e}");
        }
        asked(w, "SELECT s.z17(), s.z18()", &["7|7"]);
    };
    called(&mut w);
    // On again: a body read as it is made, an ALTER's text search configuration kept and refused
    // where the routine runs.
    rows(&mut w, "SET check_function_bodies = on");
    let e = refused(&mut w, "CREATE OR REPLACE FUNCTION s.z1() RETURNS int LANGUAGE sql AS 'SELECT nope2'");
    assert_eq!(unplaced(&e), "column \"nope2\" does not exist");
    let c13 = "CREATE FUNCTION s.c13() RETURNS int LANGUAGE sql SET default_text_search_config TO 'nosuch' AS 'SELECT 1'";
    assert_eq!(refused(&mut w, c13), dtsc);
    rows(&mut w, "CREATE FUNCTION s.c1() RETURNS int LANGUAGE sql AS 'SELECT 1'");
    let noticed = w.execute("ALTER FUNCTION s.c1() SET default_text_search_config TO 'nosuch'").unwrap().notices;
    assert_eq!(noticed, ["NOTICE:  text search configuration \"nosuch\" does not exist"]);
    assert_eq!(refused(&mut w, "SELECT s.c1()"), dtsc);
    // Off as SET reads a boolean; on again at RESET; SET LOCAL for its transaction alone.
    for (n, set, made) in [
        (1, "SET check_function_bodies = 0", true),
        (2, "SET check_function_bodies = 'no'", true),
        (3, "SET check_function_bodies = of", true),
        (4, "RESET check_function_bodies", false),
    ] {
        rows(&mut w, set);
        let st = format!("CREATE FUNCTION s.y{n}() RETURNS int LANGUAGE sql AS 'SELECT nope'");
        assert_eq!(w.execute(&st).is_ok(), made, "{set}");
    }
    rows(&mut w, "BEGIN");
    rows(&mut w, "SET LOCAL check_function_bodies = off");
    rows(&mut w, "CREATE FUNCTION s.y5() RETURNS int LANGUAGE sql AS 'SELECT nope'");
    rows(&mut w, "COMMIT");
    assert_eq!(unplaced(&refused(&mut w, "CREATE FUNCTION s.y6() RETURNS int LANGUAGE sql AS 'SELECT nope'")), "column \"nope\" does not exist");
    // The file's own statements read as they were made, opened again.
    drop(w);
    let mut w = Snail::open_writing(&path).unwrap();
    asked(&mut w, configs, &["c1|{default_text_search_config=nosuch}", kept[0], kept[1], kept[2]]);
    called(&mut w);
    asked(&mut w, "SELECT count(*) FROM pg_proc WHERE proname ~ '^y'", &["4"]);
    // A DDL given whole reads its lines' check_function_bodies, as a dump writes it.
    let ddl = "CREATE SCHEMA uc; SET check_function_bodies = false; \
         CREATE FUNCTION uc.f() RETURNS int LANGUAGE sql AS 'SELECT nope'; \
         CREATE FUNCTION uc.g() RETURNS int LANGUAGE sql SET seed TO 0.5 AS 'SELECT 1'; \
         RESET check_function_bodies;";
    let mut w = Snail::open_writing(&written("unchecked-ddl", ddl)).unwrap();
    assert!(refused(&mut w, "SELECT uc.f()").starts_with("column \"nope\" does not exist"));
    assert_eq!(refused(&mut w, "SELECT uc.g()"), locally);
    let e = Catalog::parse("CREATE SCHEMA uc; CREATE FUNCTION uc.f() RETURNS int LANGUAGE sql AS 'SELECT nope';");
    assert_eq!(unplaced(&e.unwrap_err().to_string()), "column \"nope\" does not exist");
}

#[cfg(feature = "standalone")]
#[test]
fn a_question_made_under_check_function_bodies_off_is_held_to_what_it_returns_where_it_is_called_as_18_6_holds_it() {
    // As 18.6 answered each on 28818 (2026-12-13, `tmp/p35h/i1.sql`, `i1b.sql`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t (id integer PRIMARY KEY, g integer, v integer, w text);";
    let path = written("unchecked-question", ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "SET check_function_bodies = off");
    for st in [
        "CREATE FUNCTION s.z19() RETURNS int LANGUAGE sql AS 'SELECT w FROM s.t ORDER BY id LIMIT 1'",
        "CREATE FUNCTION s.z20() RETURNS int LANGUAGE sql AS 'SELECT count(*) FROM s.t'",
        "CREATE FUNCTION s.z21() RETURNS int LANGUAGE sql AS 'SELECT id, w FROM s.t'",
        "CREATE FUNCTION s.z22() RETURNS SETOF int LANGUAGE sql AS 'SELECT w FROM s.t'",
        "CREATE FUNCTION s.z23() RETURNS text LANGUAGE sql AS 'SELECT id FROM s.t'",
        "CREATE FUNCTION s.z24() RETURNS bigint LANGUAGE sql AS 'SELECT id FROM s.t'",
        "CREATE FUNCTION s.z25() RETURNS int LANGUAGE sql AS 'SELECT 1; SELECT w FROM s.t'",
        "CREATE FUNCTION s.z27(a int) RETURNS int LANGUAGE sql AS 'SELECT w FROM s.t WHERE id = a'",
        "CREATE FUNCTION s.z28() RETURNS TABLE (a int, b int) LANGUAGE sql AS 'SELECT id, w FROM s.t'",
        "CREATE PROCEDURE s.p1() LANGUAGE sql AS 'SELECT w FROM s.t'",
        "CREATE FUNCTION s.a1() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT 1, 2; END",
        "CREATE FUNCTION s.a3(OUT a int, OUT b int) LANGUAGE sql BEGIN ATOMIC SELECT 1; END",
        "CREATE FUNCTION s.a4(OUT a int, OUT b int) LANGUAGE sql AS 'SELECT 1'",
        "CREATE FUNCTION s.a5(OUT a int, OUT b int) LANGUAGE sql AS 'SELECT 1, 2, 3'",
        "CREATE FUNCTION s.a6(OUT a int, OUT b int) LANGUAGE sql AS 'SELECT 1, ''x''::text'",
    ] {
        rows(&mut w, st);
    }
    let mismatch = |returns: &str, detail: &str, f: &str, at: usize| {
        format!(
            "return type mismatch in function declared to return {returns}\nDETAIL:  {detail}\n\
             CONTEXT:  SQL function \"{f}\" statement {at}"
        )
    };
    let text = "Actual return type is text.";
    let few = "Final statement returns too few columns.";
    let column2 = "Final statement returns text instead of integer at column 2.";
    let called = |w: &mut Snail| {
        for (sql, want) in [
            ("SELECT s.z19()", mismatch("integer", text, "z19", 1)),
            ("SELECT s.z21()", mismatch("integer", "Final statement must return exactly one column.", "z21", 1)),
            ("SELECT * FROM s.z22()", mismatch("integer", text, "z22", 1)),
            ("SELECT s.z22()", mismatch("integer", text, "z22", 1)),
            ("SELECT s.z25()", mismatch("integer", text, "z25", 2)),
            ("SELECT s.z27(1)", mismatch("integer", text, "z27", 1)),
            ("SELECT * FROM s.z28()", mismatch("record", column2, "z28", 1)),
            ("SELECT s.a1()", mismatch("integer", "Final statement must return exactly one column.", "a1", 1)),
            ("SELECT s.a3()", mismatch("record", few, "a3", 1)),
            ("SELECT s.a4()", mismatch("record", few, "a4", 1)),
            ("SELECT s.a5()", mismatch("record", "Final statement returns too many columns.", "a5", 1)),
            ("SELECT s.a6()", mismatch("record", column2, "a6", 1)),
            ("SELECT * FROM s.a6()", mismatch("record", column2, "a6", 1)),
        ] {
            assert_eq!(refused(w, sql), want, "{sql}");
        }
        // What an assignment takes is taken; a call never made refuses nothing.
        asked(w, "SELECT s.z19() FROM s.t WHERE false", &[]);
        rows(w, "CALL s.p1()");
    };
    called(&mut w);
    asked(&mut w, "SELECT s.z20(), s.z23(), s.z24()", &["0|NULL|NULL"]);
    rows(&mut w, "INSERT INTO s.t VALUES (1, 1, 1, 'a')");
    called(&mut w);
    asked(&mut w, "SELECT s.z20(), s.z23(), s.z24()", &["1|1|1"]);
    // The file's own routines read as they were made, opened again.
    drop(w);
    let mut w = Snail::open_writing(&path).unwrap();
    called(&mut w);
}

#[cfg(feature = "standalone")]
#[test]
fn a_quoted_body_that_does_not_parse_made_under_check_function_bodies_off_is_refused_where_it_is_called_as_18_6_refuses_it() {
    // As 18.6 answered each on 28818 (2026-12-13, `tmp/p35h/i2.sql`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t (id integer PRIMARY KEY, g integer, v integer, w text);";
    let path = written("unread", ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "SET check_function_bodies = off");
    for st in [
        "CREATE FUNCTION s.z2() RETURNS int LANGUAGE sql AS 'SELEC 1'",
        "CREATE FUNCTION s.z3() RETURNS SETOF int LANGUAGE sql AS 'SELEC 1'",
        "CREATE FUNCTION s.z4() RETURNS int LANGUAGE sql SET work_mem TO '1MB' AS 'SELEC 1'",
        "CREATE FUNCTION s.z5() RETURNS int LANGUAGE sql AS 'SELECT 1; SELEC 2'",
        "CREATE FUNCTION s.z6() RETURNS int LANGUAGE sql AS 'SELECT 1 +'",
        "CREATE FUNCTION s.z7() RETURNS int LANGUAGE sql AS 'SELECT 1 FROM'",
        "CREATE FUNCTION s.z10(a int) RETURNS int LANGUAGE sql STRICT AS 'SELEC 1'",
        "CREATE PROCEDURE s.p2() LANGUAGE sql AS 'SELEC 1'",
        "CREATE FUNCTION s.z11() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'SELEC 1'",
        "CREATE FUNCTION s.z12() RETURNS void LANGUAGE sql AS 'SELEC 1'",
        "CREATE FUNCTION s.z8() RETURNS int LANGUAGE sql AS ''",
        "CREATE FUNCTION s.z9() RETURNS int LANGUAGE sql AS 'SELECT ''a'",
    ] {
        rows(&mut w, st);
    }
    let selec = |f: &str, stage: &str| {
        format!("syntax error at or near \"SELEC\"\nCONTEXT:  SQL function \"{f}\" {stage}")
    };
    let end = |f: &str| format!("syntax error at end of input\nCONTEXT:  SQL function \"{f}\" during inlining");
    let called = |w: &mut Snail| {
        for (sql, want) in [
            ("SELECT s.z2()", selec("z2", "during inlining")),
            ("SELECT * FROM s.z3()", selec("z3", "during startup")),
            ("SELECT s.z3()", selec("z3", "during startup")),
            ("SELECT s.z4()", selec("z4", "during startup")),
            ("SELECT s.z5()", selec("z5", "during inlining")),
            ("SELECT s.z6()", end("z6")),
            ("SELECT s.z7()", end("z7")),
            ("SELECT s.z10(1)", selec("z10", "during inlining")),
            ("CALL s.p2()", selec("p2", "during startup")),
            ("SELECT s.z11()", selec("z11", "during startup")),
            ("SELECT s.z12()", selec("z12", "during inlining")),
            (
                "SELECT s.z8()",
                "return type mismatch in function declared to return integer\nDETAIL:  Function's final \
                 statement must be SELECT or INSERT/UPDATE/DELETE/MERGE RETURNING.\nCONTEXT:  SQL function \
                 \"z8\" during startup"
                    .to_string(),
            ),
            (
                "SELECT s.z9()",
                "unterminated quoted string at or near \"'a\"\nCONTEXT:  SQL function \"z9\" during inlining".to_string(),
            ),
        ] {
            assert_eq!(unplaced(&refused(w, sql)), want, "{sql}");
        }
        let sources = "SELECT proname, prosrc FROM pg_proc WHERE proname IN ('z2', 'z5') ORDER BY 1";
        asked(w, sources, &["z2|SELEC 1", "z5|SELECT 1; SELEC 2"]);
    };
    called(&mut w);
    // Made again with the check on, it is refused as it is made.
    rows(&mut w, "SET check_function_bodies = on");
    let e = refused(&mut w, "CREATE OR REPLACE FUNCTION s.z2() RETURNS int LANGUAGE sql AS 'SELEC 1'");
    assert!(e.contains("SELEC"), "{e}");
    // The file's own routines read as they were made, opened again.
    drop(w);
    let mut w = Snail::open_writing(&path).unwrap();
    called(&mut w);
}

#[cfg(feature = "standalone")]
#[test]
fn a_routine_made_under_check_function_bodies_off_is_kept_between_lines_setting_it_as_a_dump_keeps_it() {
    // As 18.6 loaded the kept text on 28818 (2026-12-13, `tmp/p35h/i3a.sql`, `k3.ddl`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t (id integer PRIMARY KEY, g integer, v integer, w text);";
    let path = written("unchecked-kept", ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "SET check_function_bodies = off");
    let z2 = "CREATE FUNCTION s.z2() RETURNS int LANGUAGE sql AS 'SELEC 1'";
    let z19 = "CREATE FUNCTION s.z19() RETURNS int LANGUAGE sql AS 'SELECT w FROM s.t ORDER BY id LIMIT 1'";
    rows(&mut w, z2);
    rows(&mut w, z19);
    rows(&mut w, "SET check_function_bodies = on");
    let c1 = "CREATE FUNCTION s.c1() RETURNS int LANGUAGE sql AS 'SELECT 1'";
    rows(&mut w, c1);
    let off = |st: &str| format!("SET check_function_bodies = off;\n{st};\nRESET check_function_bodies;\n");
    let kept = format!("{}{}{c1};\n", off(z2), off(z19));
    assert!(w.catalog.ddl.ends_with(&kept), "{}", w.catalog.ddl);
    // A table's DDL keeps the lines around the routines it holds.
    assert!(w.catalog.ddl_of("s.t").unwrap().contains(&off(z2)));
    let called = |w: &mut Snail| {
        let e = unplaced(&refused(w, "SELECT s.z2()"));
        assert_eq!(e, "syntax error at or near \"SELEC\"\nCONTEXT:  SQL function \"z2\" during inlining");
        let e = refused(w, "SELECT s.z19()");
        assert!(e.starts_with("return type mismatch in function declared to return integer"), "{e}");
        asked(w, "SELECT s.c1()", &["1"]);
    };
    called(&mut w);
    drop(w);
    let mut w = Snail::open_writing(&path).unwrap();
    called(&mut w);
    // A session's check_function_bodies, not the kept text's last line, reads its own routines.
    let e = refused(&mut w, "CREATE FUNCTION s.c2() RETURNS int LANGUAGE sql AS 'SELECT nope'");
    assert_eq!(unplaced(&e), "column \"nope\" does not exist");
    let ddl = "CREATE SCHEMA uc; SET check_function_bodies = false; \
         CREATE FUNCTION uc.f() RETURNS int LANGUAGE sql AS 'SELECT nope';";
    let mut w = Snail::open_writing(&written("unchecked-kept-ddl", ddl)).unwrap();
    let e = refused(&mut w, "CREATE FUNCTION uc.g() RETURNS int LANGUAGE sql AS 'SELECT nope'");
    assert_eq!(unplaced(&e), "column \"nope\" does not exist");
    assert!(refused(&mut w, "SELECT uc.f()").starts_with("column \"nope\" does not exist"));
}

#[cfg(feature = "standalone")]
#[test]
fn an_alter_of_a_routine_meets_the_names_it_sets_once_it_finds_the_routine_as_18_6_does() {
    // As 18.6 answered each on 28818 (2026-12-08, `tmp/p35c/i5.sql`, `i5b.sql`).
    let ddl = "CREATE SCHEMA am; \
         CREATE FUNCTION am.f1() RETURNS integer LANGUAGE sql AS 'SELECT 1'; \
         CREATE PROCEDURE am.p1() LANGUAGE sql AS 'SELECT 1';";
    let path = written("alter-meets", ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    for (sql, want) in [
        ("ALTER FUNCTION am.nope() SET my.d = '4'", "function am.nope() does not exist"),
        ("ALTER PROCEDURE am.nope() SET my.e = '4'", "procedure am.nope() does not exist"),
        ("ALTER ROUTINE am.nope() SET my.g = '4'", "function am.nope() does not exist"),
        ("ALTER FUNCTION am.f1(integer) SET my.h = '4'", "function am.f1(integer) does not exist"),
        ("ALTER FUNCTION am.nope() RESET my.i", "function am.nope() does not exist"),
        ("ALTER FUNCTION nosch.nope() SET my.j = '4'", "schema \"nosch\" does not exist"),
        ("ALTER FUNCTION am.p1() SET my.k = '4'", "am.p1() is not a function"),
        ("ALTER PROCEDURE am.f1() SET my.m = '4'", "am.f1() is not a procedure"),
        ("ALTER FUNCTION am.f1() SET seed TO 'x' SET my.q = '1'", "invalid value for parameter \"seed\": \"x\""),
        ("ALTER FUNCTION am.f1() SET my.o = '4' SET nosuch = 'x'", "unrecognized configuration parameter \"nosuch\""),
    ] {
        assert_eq!(refused(&mut w, sql), want, "{sql}");
    }
    for n in ["d", "e", "g", "h", "i", "j", "k", "m", "q"] {
        let want = format!("unrecognized configuration parameter \"my.{n}\"");
        assert_eq!(refused(&mut w, &format!("SHOW my.{n}")), want);
    }
    asked(&mut w, "SHOW my.o", &[""]);
    rows(&mut w, "ALTER FUNCTION am.f1() RESET \"My\".Rr");
    rows(&mut w, "ALTER FUNCTION am.f1() SET my.t = '1' RESET ALL");
    asked(&mut w, "SELECT current_setting('my.rr'), current_setting('my.t')", &["|"]);
}

const OUT_NAMED: &str = "CREATE SCHEMA rn; \
     CREATE TABLE rn.ru (k integer PRIMARY KEY, v integer); \
     CREATE FUNCTION rn.ga(integer) RETURNS TABLE (v integer) LANGUAGE sql STABLE AS 'SELECT v FROM rn.ru WHERE k = $1'; \
     CREATE FUNCTION rn.gb(integer) RETURNS SETOF integer LANGUAGE sql STABLE AS 'SELECT v FROM rn.ru WHERE k = $1'; \
     CREATE FUNCTION rn.gc(integer, OUT w integer) RETURNS SETOF integer LANGUAGE sql STABLE AS 'SELECT v FROM rn.ru WHERE k = $1';";

#[test]
#[cfg(feature = "standalone")]
fn a_call_in_from_names_its_one_column_by_its_out_parameter() {
    // A one-column function called in FROM names its column by its one named OUT parameter, before
    // the alias and the function's name, as 18.6's chooseScalarFunctionAlias names it, and the
    // call's name reads that column; one of no OUT parameter by the alias or itself; an alias's
    // column list before either. As 18.6 answered (2026-12-08).
    let mut w = Snail::open_writing(&written("out-named", OUT_NAMED)).unwrap();
    rows(&mut w, "INSERT INTO rn.ru VALUES (1, 10), (2, 20)");
    for (sql, want) in [
        ("SELECT ga.v FROM rn.ga(1)", &["10"][..]),
        ("SELECT f.v FROM rn.ga(1) AS f", &["10"]),
        ("SELECT v FROM rn.ga(1) AS f", &["10"]),
        ("SELECT f FROM rn.ga(1) AS f", &["10"]),
        ("SELECT ga FROM rn.ga(1)", &["10"]),
        ("SELECT f FROM rn.gc(2) AS f", &["20"]),
        ("SELECT z FROM rn.ga(2) AS f(z)", &["20"]),
        ("SELECT f.f FROM rn.gb(1) AS f", &["10"]),
        ("SELECT f.w FROM rn.gc(2) AS f", &["20"]),
        ("SELECT * FROM rn.ga(1) AS f, rn.ru WHERE ru.k = f.v / 10", &["10|1|10"]),
    ] {
        asked(&mut w, sql, want);
    }
    for (sql, name) in [
        ("SELECT * FROM rn.ga(1)", "v"),
        ("SELECT * FROM rn.ga(1) AS f", "v"),
        ("SELECT * FROM rn.gb(1) AS f", "f"),
        ("SELECT * FROM rn.gb(1)", "gb"),
        ("SELECT * FROM rn.gc(2)", "w"),
        ("SELECT * FROM rn.gc(2) AS f", "w"),
    ] {
        let b = w.execute(sql).unwrap().answer.unwrap();
        assert_eq!(b.schema().field(0).name(), name, "{sql}");
    }
}

const FROM_KNOWN: &str = "CREATE SCHEMA fk; \
     CREATE FUNCTION fk.ku(k text) RETURNS text LANGUAGE sql AS $$SELECT value FROM jsonb_each_text('{\"a\":\"1\",\"b\":\"2\"}') WHERE key = k$$; \
     CREATE FUNCTION fk.pair(n integer, OUT a integer, OUT b integer) RETURNS SETOF record LANGUAGE sql AS $$SELECT g, g * 10 FROM generate_series(1, n) g$$; \
     CREATE FUNCTION fk.sb(n integer, m integer) RETURNS bigint LANGUAGE sql AS $$SELECT sum(b) FROM fk.pair(n) WHERE a < m$$; \
     CREATE FUNCTION fk.one(n integer) RETURNS SETOF integer LANGUAGE sql AS $$SELECT generate_series(1, n)$$; \
     CREATE FUNCTION fk.so(n integer, one integer) RETURNS bigint LANGUAGE sql AS $$SELECT sum(one) FROM fk.one(n)$$; \
     CREATE FUNCTION fk.wo(n integer, ordinality integer) RETURNS bigint LANGUAGE sql AS $$SELECT sum(ordinality) FROM generate_series(1, n) WITH ORDINALITY$$; \
     CREATE FUNCTION fk.ue(a integer[], m integer) RETURNS bigint LANGUAGE sql AS $$SELECT sum(u * m) FROM unnest(a) u$$;";

#[test]
#[cfg(feature = "standalone")]
fn a_body_knows_the_columns_of_any_function_in_its_from() {
    // A name in a body's question is a column where a function in its FROM gives one of that name,
    // as 18.6 names them: a built-in's OUT parameters, the file's own function's, a function's own
    // name for one column, ordinality; else the parameter. As 18.6 answered (2026-12-08).
    let mut w = Snail::open_writing(&written("from-known", FROM_KNOWN)).unwrap();
    for (sql, want) in [
        ("SELECT fk.ku('b'), fk.ku('z') IS NULL", &["2|t"][..]),
        ("SELECT fk.sb(5, 3)", &["30"]),
        ("SELECT fk.so(4, 100)", &["10"]),
        ("SELECT fk.wo(4, 100)", &["10"]),
        // unnest's forms give different columns: the one its argument's type chooses.
        ("SELECT fk.ue(ARRAY[1, 2, 3], 10)", &["60"]),
    ] {
        asked(&mut w, sql, want);
    }
}

const FROM_TYPED: &str = "CREATE SCHEMA s; \
     CREATE TABLE s.tv (id integer PRIMARY KEY, v tsvector, arr integer[], r int4multirange, w text, ta text[]); \
     CREATE FUNCTION s.c1(m integer) RETURNS text LANGUAGE sql AS $$SELECT string_agg(lexeme || m, ',' ORDER BY lexeme) FROM s.tv, unnest(tv.v) WHERE tv.id = 1$$; \
     CREATE FUNCTION s.c2(m integer) RETURNS text LANGUAGE sql AS $$SELECT string_agg(lexeme || m, ',' ORDER BY lexeme) FROM s.tv t, unnest(v) WHERE t.id = 1$$; \
     CREATE FUNCTION s.c3(m integer) RETURNS bigint LANGUAGE sql AS $$SELECT sum(x * m) FROM s.tv, unnest(arr) x$$; \
     CREATE FUNCTION s.c4(m integer) RETURNS text LANGUAGE sql AS $$SELECT string_agg(x::text || m, ',' ORDER BY x) FROM s.tv, unnest(r) x$$; \
     CREATE FUNCTION s.c5(m integer) RETURNS text LANGUAGE sql AS $$SELECT string_agg(x || m, ',' ORDER BY x) FROM s.tv, unnest(ta) x$$; \
     CREATE FUNCTION s.d1(m text) RETURNS text LANGUAGE sql AS $$SELECT string_agg(x || '!', ',' ORDER BY x) FROM unnest(string_to_array(m, ',')) x$$; \
     CREATE FUNCTION s.d2(m text) RETURNS text LANGUAGE sql AS $$SELECT string_agg(lexeme || '!', ',' ORDER BY lexeme) FROM unnest(to_tsvector('simple', m))$$; \
     CREATE FUNCTION s.d3(a integer[], m integer) RETURNS bigint LANGUAGE sql AS $$SELECT sum(x * m) FROM unnest(a || 4) x$$; \
     CREATE FUNCTION s.d4(v tsvector) RETURNS text LANGUAGE sql AS $$SELECT string_agg(lexeme || positions::text, ',' ORDER BY lexeme) FROM unnest(coalesce(v, ''::tsvector))$$; \
     CREATE FUNCTION s.d5(m integer) RETURNS text LANGUAGE sql AS $$SELECT string_agg(lexeme || m, ',' ORDER BY lexeme) FROM s.tv, unnest(v || 'z'::tsvector) WHERE tv.id = 2$$; \
     CREATE FUNCTION s.d6(m integer) RETURNS bigint LANGUAGE sql AS $$SELECT sum(x * m) FROM s.tv, unnest(arr[1:2]) x$$; \
     CREATE FUNCTION s.d7(m integer) RETURNS text LANGUAGE sql AS $$SELECT string_agg(lexeme || m, ',' ORDER BY lexeme) FROM (SELECT v FROM s.tv) d, unnest(d.v)$$; \
     CREATE FUNCTION s.d8(m integer) RETURNS text LANGUAGE sql AS $$SELECT string_agg(lexeme || m, ',' ORDER BY lexeme) FROM s.tv, unnest(CASE WHEN id = 1 THEN v END)$$; \
     CREATE FUNCTION s.d9(m integer) RETURNS text LANGUAGE sql AS $$SELECT string_agg(x || m, ',' ORDER BY x) FROM s.tv, unnest(string_to_array(w, ',')) x$$;";

#[test]
#[cfg(feature = "standalone")]
fn a_body_s_function_in_from_takes_the_form_its_arguments_types_choose_as_the_statement_types_them() {
    // unnest's forms give different columns: an argument typed as the statement's analysis types
    // it, a column before the call or around its query, or a deeper expression, chooses the form.
    // As 18.6 answered (2026-12-13, `tmp/wrong34v/r587.probe`).
    let mut w = Snail::open_writing(&written("from-typed", FROM_TYPED)).unwrap();
    rows(
        &mut w,
        "INSERT INTO s.tv VALUES (1, 'b a', '{1,2,3}', '{[1,3),[5,7)}', 'p,q', '{x,y}'), (2, 'c', '{4}', '{[2,4)}', 'r', '{z}')",
    );
    for (sql, want) in [
        ("SELECT s.c1(7)", &["a7,b7"][..]),
        ("SELECT s.c2(7)", &["a7,b7"]),
        ("SELECT s.c3(10)", &["100"]),
        ("SELECT s.c4(9)", &["[1,3)9,[2,4)9,[5,7)9"]),
        ("SELECT s.c5(9)", &["x9,y9,z9"]),
        ("SELECT s.d1('p,q')", &["p!,q!"]),
        ("SELECT s.d2('p q')", &["p!,q!"]),
        ("SELECT s.d3(ARRAY[1, 2], 10)", &["70"]),
        ("SELECT s.d4('b:2 a:1'::tsvector)", &["a{1},b{2}"]),
        ("SELECT s.d5(5)", &["c5,z5"]),
        ("SELECT s.d6(10)", &["70"]),
        ("SELECT s.d7(1)", &["a1,b1,c1"]),
        ("SELECT s.d8(2)", &["a2,b2"]),
        ("SELECT s.d9(0)", &["p0,q0,r0"]),
    ] {
        asked(&mut w, sql, want);
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_function_in_a_correlated_subquery_s_from_takes_the_form_its_outer_column_s_type_chooses() {
    // unnest of a query's tsvector column inside a subquery of it, or a LATERAL one, gives the
    // tsvector's three columns, at the top level and in a body. As 18.6 answered (2026-12-13,
    // `tmp/wrong34w/w378.probe`).
    let ddl = format!(
        "{FROM_TYPED} \
         CREATE FUNCTION s.k1(m int) RETURNS text LANGUAGE sql AS $$SELECT (SELECT string_agg(lexeme, ',' ORDER BY lexeme) FROM unnest(tv.v)) FROM s.tv WHERE id = 1$$; \
         CREATE FUNCTION s.k4(m int) RETURNS bigint LANGUAGE sql AS $$SELECT count(*) FROM s.tv WHERE EXISTS (SELECT 1 FROM unnest(tv.v) WHERE lexeme = 'a')$$;"
    );
    let mut w = Snail::open_writing(&written("from-outer-typed", &ddl)).unwrap();
    rows(
        &mut w,
        "INSERT INTO s.tv VALUES (1, 'b a', '{1,2,3}', '{[1,3),[5,7)}', 'p,q', '{x,y}'), (2, 'c', '{4}', '{[2,4)}', 'r', '{z}')",
    );
    for (sql, want) in [
        ("SELECT (SELECT string_agg(lexeme, ',' ORDER BY lexeme) FROM unnest(tv.v)) FROM s.tv WHERE id = 1", &["a,b"][..]),
        ("SELECT (SELECT string_agg(lexeme, ',' ORDER BY lexeme) FROM unnest(v)) FROM s.tv WHERE id = 1", &["a,b"]),
        ("SELECT (SELECT max(x)::text FROM unnest(tv.v) x) FROM s.tv WHERE id = 1", &["(b,,)"]),
        ("SELECT (SELECT sum(x) FROM unnest(arr) x) FROM s.tv ORDER BY id", &["6", "4"]),
        ("SELECT (SELECT string_agg(positions::text, ';') FROM unnest(tv.v)) FROM s.tv WHERE id = 1", &["NULL"]),
        ("SELECT count(*) FROM s.tv WHERE EXISTS (SELECT 1 FROM unnest(tv.v) u WHERE u.lexeme = 'c')", &["1"]),
        ("SELECT id FROM s.tv WHERE 'b' IN (SELECT lexeme FROM unnest(v)) ORDER BY id", &["1"]),
        ("SELECT id, (SELECT count(*) FROM unnest(v) WHERE weights IS NOT NULL) FROM s.tv ORDER BY id", &["1|0", "2|0"]),
        ("SELECT (SELECT (SELECT string_agg(lexeme, ',' ORDER BY lexeme) FROM unnest(tv.v))) FROM s.tv WHERE id = 1", &["a,b"]),
        ("SELECT ARRAY(SELECT lexeme FROM unnest(tv.v) ORDER BY 1)::text FROM s.tv WHERE id = 1", &["{a,b}"]),
        ("SELECT o.id, l.n FROM s.tv o, LATERAL (SELECT count(*) AS n FROM unnest(o.v) WHERE lexeme > 'a') l ORDER BY 1", &["1|1", "2|1"]),
        ("SELECT s.k1(3)", &["a,b"]),
        ("SELECT s.k4(3)", &["1"]),
    ] {
        asked(&mut w, sql, want);
    }
    let e = w
        .execute("SELECT (SELECT string_agg(lexeme, ',') FROM unnest(arr)) FROM s.tv WHERE id = 1")
        .err()
        .expect("refused");
    assert_eq!(
        (e.sqlstate(), e.to_string()),
        (Some("42703"), "column \"lexeme\" does not exist".to_string())
    );
}

#[test]
#[cfg(feature = "standalone")]
fn a_domain_is_kept_through_a_common_type_every_input_shares() {
    // COALESCE, GREATEST, LEAST and a CASE with its ELSE over values all of one domain are of that
    // domain, and a call over them takes the form over the domain; one input of another type, a
    // CASE of no ELSE, NULLIF and arithmetic give the base type. As 18.6 answered (2026-12-08).
    let mut w = Snail::open_writing(&written("domain-common", DOMAIN_VALUE)).unwrap();
    rows(&mut w, "INSERT INTO rv.t VALUES (1, 1, 1), (2, 2, 2)");
    for (sql, want) in [
        (
            "SELECT pg_typeof(coalesce(v, v)), pg_typeof(coalesce(v)), pg_typeof(greatest(v, v)), \
             pg_typeof(least(v, v)), pg_typeof(CASE WHEN k = 1 THEN v ELSE v END), \
             pg_typeof(CASE k WHEN 1 THEN v ELSE v END) FROM rv.t WHERE k = 1",
            &["rv.d|rv.d|rv.d|rv.d|rv.d|rv.d"][..],
        ),
        (
            "SELECT pg_typeof(coalesce(v, w)), pg_typeof(coalesce(v, 1)), pg_typeof(coalesce(v, NULL)), \
             pg_typeof(CASE WHEN k = 1 THEN v END), pg_typeof(CASE WHEN k = 1 THEN v ELSE NULL END), \
             pg_typeof(nullif(v, v)), pg_typeof(coalesce(v, v) + 1) FROM rv.t WHERE k = 1",
            &["integer|integer|integer|integer|integer|integer|integer"],
        ),
        ("SELECT rv.over(coalesce(v, v)), rv.over(greatest(w, w)) FROM rv.t WHERE k = 2", &["d|e"]),
    ] {
        asked(&mut w, sql, want);
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_domain_is_kept_through_a_set_operation_or_values_every_arm_shares() {
    // A set operation's column, or a VALUES list's, whose arms or rows are all of one domain is of
    // that domain, and a call over it takes the form over the domain; one arm or row of another
    // type, a bare literal or NULL gives the base type. As 18.6 answered (2026-12-12,
    // `tmp/wrong34u/w331.probe`).
    let mut w = Snail::open_writing(&written("domain-set", DOMAIN_VALUE)).unwrap();
    rows(&mut w, "INSERT INTO rv.t VALUES (1, 1, 1), (2, 2, 2)");
    let arms = |a: &str, b: &str| format!("(SELECT v AS x FROM rv.t {a} SELECT {b} FROM rv.t) q");
    for (sql, want) in [
        (format!("SELECT pg_typeof(x), rv.near(x, x) FROM {} LIMIT 1", arms("UNION ALL", "v")), &["rv.d|t"][..]),
        (format!("SELECT rv.near(x, x) FROM {} LIMIT 1", arms("UNION", "v")), &["t"]),
        (format!("SELECT rv.near(x, x) FROM {} LIMIT 1", arms("INTERSECT", "v")), &["t"]),
        (format!("SELECT pg_typeof(x), rv.near(x, x) FROM {} LIMIT 1", arms("UNION ALL", "w")), &["integer|f"]),
        (format!("SELECT rv.near(x, x) FROM {} LIMIT 1", arms("UNION ALL", "k")), &["f"]),
        ("SELECT rv.near(x, x) FROM (SELECT v AS x FROM rv.t UNION ALL SELECT 1) q LIMIT 1".into(), &["f"]),
        ("SELECT rv.near(x, x) FROM (SELECT v AS x FROM rv.t UNION ALL SELECT NULL) q LIMIT 1".into(), &["f"]),
        (
            "SELECT pg_typeof(x) FROM (SELECT v AS x FROM rv.t UNION ALL SELECT v FROM rv.t UNION ALL SELECT 1) q \
             LIMIT 1"
                .into(),
            &["integer"],
        ),
        (
            "SELECT rv.near(x, x) FROM (SELECT v AS x FROM rv.t UNION ALL SELECT v FROM rv.t UNION ALL SELECT v \
             FROM rv.t) q LIMIT 1"
                .into(),
            &["t"],
        ),
        (
            "SELECT pg_typeof(x), pg_typeof(y) FROM (SELECT v AS x, k AS y FROM rv.t UNION SELECT v, w FROM rv.t) q \
             LIMIT 1"
                .into(),
            &["rv.d|integer"],
        ),
        ("SELECT pg_typeof(x), rv.near(x, x) FROM (VALUES (1::rv.d), (2::rv.d)) t(x) LIMIT 1".into(), &["rv.d|t"]),
        ("SELECT pg_typeof(x) FROM (VALUES (1::rv.d), (2)) t(x) LIMIT 1".into(), &["integer"]),
        ("SELECT rv.near(x, x), rv.near(y, y) FROM (VALUES (1::rv.d, 2), (2::rv.d, 3)) t(x, y) LIMIT 1".into(), &["t|f"]),
        (
            "WITH q AS (SELECT v AS x FROM rv.t INTERSECT SELECT v FROM rv.t) SELECT pg_typeof(x) FROM q LIMIT 1".into(),
            &["rv.d"],
        ),
        ("WITH q AS (VALUES (1::rv.d), (2::rv.d)) SELECT rv.near(column1, column1) FROM q LIMIT 1".into(), &["t"]),
        (format!("SELECT rv.near(x, x) FROM (SELECT x FROM {}) r LIMIT 1", arms("UNION ALL", "v")), &["t"]),
        (format!("SELECT count(*) FROM {} WHERE rv.near(x, x)", arms("UNION ALL", "v")), &["4"]),
    ] {
        asked(&mut w, &sql, want);
    }
}

#[test]
#[cfg(feature = "standalone")]
fn an_array_of_a_domain_s_values_is_an_array_of_the_domain_compared_as_18_6_compares_it() {
    // An ARRAY of values all of one domain is an array of the domain, which an operator over any
    // array meets only beside an array of that domain or a literal; another value among them gives
    // the base type's array. As 18.6 answered (2026-12-12, `tmp/wrong34u/w332rv.sql`).
    let mut w = Snail::open_writing(&written("domain-array", DOMAIN_VALUE)).unwrap();
    rows(&mut w, "INSERT INTO rv.t VALUES (1, 1, 1), (2, 2, 2)");
    for (sql, want) in [
        (
            "SELECT pg_typeof(ARRAY[v, v]), pg_typeof(ARRAY[v, w]), pg_typeof(ARRAY[v, 1]), \
             pg_typeof(ARRAY[ARRAY[v], ARRAY[v]]), pg_typeof(ARRAY[1::rv.d]) FROM rv.t WHERE k = 1",
            &["rv.d[]|integer[]|integer[]|rv.d[]|rv.d[]"][..],
        ),
        ("SELECT pg_typeof(x) FROM (SELECT ARRAY[v, v] AS x FROM rv.t) q LIMIT 1", &["rv.d[]"]),
        ("SELECT ARRAY[v, v], cardinality(ARRAY[v, v]) FROM rv.t ORDER BY k", &["{1,1}|2", "{2,2}|2"]),
        (
            "SELECT ARRAY[v, v] = ARRAY[v, v], ARRAY[v, v] = ARRAY[1, 1]::rv.d[], ARRAY[v, v] = '{1,1}' \
             FROM rv.t ORDER BY k",
            &["t|t|t", "t|f|f"],
        ),
        ("SELECT ARRAY[v, v] || 3, 1 = ANY(ARRAY[v, v]) FROM rv.t ORDER BY k", &["{1,1,3}|t", "{2,2,3}|f"]),
        ("SELECT max(ARRAY[v, v]) FROM rv.t", &["{2,2}"]),
        // Beside an array of its base type, the first read stands: a CASE's ELSE first.
        (
            "SELECT pg_typeof(coalesce(ARRAY[v, v], ARRAY[1, 1])), pg_typeof(coalesce(ARRAY[1, 1], ARRAY[v, v])), \
             pg_typeof(CASE WHEN k = 1 THEN ARRAY[v] ELSE ARRAY[1] END), \
             pg_typeof(CASE WHEN k = 1 THEN ARRAY[1] ELSE ARRAY[v] END) FROM rv.t WHERE k = 1",
            &["rv.d[]|integer[]|integer[]|rv.d[]"],
        ),
        ("SELECT pg_typeof(x) FROM (SELECT ARRAY[v, v] AS x FROM rv.t UNION ALL SELECT ARRAY[1, 1]) q LIMIT 1", &["rv.d[]"]),
        ("SELECT x FROM (SELECT ARRAY[v, v] AS x FROM rv.t UNION ALL SELECT ARRAY[1, 1]) q ORDER BY 1", &["{1,1}", "{1,1}", "{2,2}"]),
    ] {
        asked(&mut w, sql, want);
    }
    for (sql, why) in [
        ("SELECT ARRAY[v, v] = ARRAY[1, 1] FROM rv.t", "rv.d[] = integer[]"),
        ("SELECT ARRAY[v, v] < ARRAY[2, 2] FROM rv.t", "rv.d[] < integer[]"),
        ("SELECT ARRAY[v, v] @> ARRAY[1] FROM rv.t", "rv.d[] @> integer[]"),
        ("SELECT ARRAY[v, v] = ARRAY[w, w] FROM rv.t", "rv.d[] = rv.e[]"),
        ("SELECT ARRAY[v, v] IS DISTINCT FROM ARRAY[1, 1] FROM rv.t", "rv.d[] = integer[]"),
        ("SELECT ARRAY[v, v] IN (ARRAY[1, 1]) FROM rv.t", "rv.d[] = integer[]"),
        ("SELECT x FROM (SELECT ARRAY[v, v] AS x FROM rv.t) q WHERE x = ARRAY[1, 1]", "rv.d[] = integer[]"),
        ("SELECT ARRAY[v, v] = ANY(ARRAY[ARRAY[k]]) FROM rv.t", "rv.d[] = integer"),
    ] {
        let e = refused(&mut w, sql);
        assert!(e.starts_with(&format!("operator does not exist: {why}\nHINT:  No operator matches")), "{sql}: {e}");
    }
    // Named as the search path finds its domain.
    rows(&mut w, "SET search_path = rv, public");
    let e = refused(&mut w, "SELECT ARRAY[v, v] = ARRAY[1, 1] FROM t");
    assert!(e.starts_with("operator does not exist: d[] = integer[]\nHINT:  No operator matches"), "{e}");
}

#[test]
#[cfg(feature = "standalone")]
fn an_array_of_a_domain_made_otherwise_and_its_element_are_of_the_domain_as_18_6_types_them() {
    // array_agg, ARRAY(SELECT …), a slice, ||, array_append, array_cat and array_fill of a domain's
    // values or arrays make an array of the domain; one argument of the base type gives the base
    // type's; an element read out of an array of a domain, by a subscript or unnest, is of the
    // domain, and a call over it takes the form over the domain. As 18.6 answered (2026-12-13,
    // `tmp/wrong34v/w376.probe`).
    let mut w = Snail::open_writing(&written("domain-array-made", DOMAIN_VALUE)).unwrap();
    rows(&mut w, "INSERT INTO rv.t VALUES (1, 1, 1), (2, 2, 2)");
    rows(&mut w, "CREATE TABLE rv.da (k integer PRIMARY KEY, a rv.d[], b integer[])");
    rows(&mut w, "INSERT INTO rv.da VALUES (1, '{1,1}', '{1,1}'), (2, '{2,2}', '{2,2}')");
    for (sql, want) in [
        (
            "SELECT pg_typeof(array_agg(v)), pg_typeof(array_agg(w)), pg_typeof(array_agg(v ORDER BY k DESC)), \
             pg_typeof(array_agg(k)), pg_typeof((array_agg(v))[1]) FROM rv.t",
            &["rv.d[]|rv.e[]|rv.d[]|integer[]|rv.d"][..],
        ),
        ("SELECT pg_typeof(ARRAY(SELECT v FROM rv.t)), pg_typeof(ARRAY(SELECT w FROM rv.t))", &["rv.d[]|rv.e[]"]),
        (
            "SELECT pg_typeof((ARRAY[v, v])[1:1]), pg_typeof(ARRAY[v] || ARRAY[v]), pg_typeof(ARRAY[v] || v), \
             pg_typeof(v || ARRAY[v]), pg_typeof(ARRAY[v] || ARRAY[1]), pg_typeof(array_append(ARRAY[v], v)), \
             pg_typeof(array_fill(v, ARRAY[2])), pg_typeof((ARRAY[v, v])[1]) \
             FROM rv.t WHERE k = 1",
            &["rv.d[]|rv.d[]|rv.d[]|rv.d[]|integer[]|rv.d[]|rv.d[]|rv.d"],
        ),
        (
            "SELECT pg_typeof(unnest(ARRAY[v, v])) FROM rv.t WHERE k = 1 LIMIT 1",
            &["rv.d"],
        ),
        (
            "SELECT pg_typeof(a[1:1]), pg_typeof(a[1:]), pg_typeof(a || a), pg_typeof(a || 3), pg_typeof(a || b), \
             pg_typeof(b || a), pg_typeof(array_cat(a, a)), pg_typeof(array_append(a, 3)), \
             pg_typeof(array_prepend(3, a)), pg_typeof(array_remove(a, 1)), pg_typeof(array_replace(a, 1, 2)), \
             pg_typeof(trim_array(a, 1)) FROM rv.da WHERE k = 1",
            &["rv.d[]|rv.d[]|rv.d[]|integer[]|integer[]|integer[]|rv.d[]|integer[]|integer[]|integer[]|integer[]|rv.d[]"],
        ),
        (
            "SELECT pg_typeof(a[1]), pg_typeof(a[1][1]), pg_typeof(a[k]) FROM rv.da WHERE k = 1",
            &["rv.d|rv.d|rv.d"],
        ),
        ("SELECT pg_typeof(unnest(a)) FROM rv.da WHERE k = 1 LIMIT 1", &["rv.d"]),
        ("SELECT rv.near(a[1], a[2]), rv.near(b[1], b[2]) FROM rv.da ORDER BY k", &["t|f", "t|f"]),
        ("SELECT rv.near((ARRAY[v, v])[1], v) FROM rv.t ORDER BY k", &["t", "t"]),
    ] {
        asked(&mut w, sql, want);
    }
    let e = refused(&mut w, "SELECT array_agg(v ORDER BY k) = ARRAY[1, 2] FROM rv.t");
    assert!(e.starts_with("operator does not exist: rv.d[] = integer[]\nHINT:  No operator matches"), "{e}");
}

#[test]
#[cfg(feature = "standalone")]
fn a_lateral_subquery_and_a_subquery_read_the_query_around_s_columns_of_their_domains() {
    // A column of a domain of the query around keeps its domain inside a LATERAL subquery or a
    // subquery of it, which calls the form over the domain, and a LATERAL subquery's column
    // returning it is of the domain for the query reading it, through a set operation, VALUES, a
    // derived table, a FROM of its own and another LATERAL's column; another type in an arm gives the
    // base type. As 18.6 answered (2026-12-13, `tmp/wrong34w/w377.probe`, `w377b.probe`, `w377c.probe`).
    let mut w = Snail::open_writing(&written("domain-around", DOMAIN_VALUE)).unwrap();
    rows(&mut w, "INSERT INTO rv.t VALUES (1, 1, 1), (2, 2, 2)");
    for (sql, want) in [
        ("SELECT pg_typeof(x) FROM rv.t o, LATERAL (SELECT o.v AS x) q LIMIT 1", &["rv.d"][..]),
        ("SELECT rv.near(x, x) FROM rv.t o, LATERAL (SELECT o.v AS x UNION ALL SELECT o.v) q ORDER BY o.k", &["t", "t", "t", "t"]),
        ("SELECT pg_typeof(x) FROM rv.t o, LATERAL (SELECT o.v AS x INTERSECT SELECT o.v) q LIMIT 1", &["rv.d"]),
        ("SELECT pg_typeof(x) FROM rv.t o, LATERAL (SELECT o.v AS x UNION ALL SELECT o.w) q LIMIT 1", &["integer"]),
        ("SELECT pg_typeof(x) FROM rv.t o, LATERAL (SELECT o.v AS x UNION ALL SELECT 1) q LIMIT 1", &["integer"]),
        ("SELECT rv.near(x, x) FROM rv.t o, LATERAL (VALUES (o.v), (o.v)) q(x) ORDER BY o.k", &["t", "t", "t", "t"]),
        ("SELECT pg_typeof(x) FROM rv.t o LEFT JOIN LATERAL (SELECT o.v AS x UNION ALL SELECT o.v) q ON true LIMIT 1", &["rv.d"]),
        ("SELECT pg_typeof(x) FROM rv.t o, LATERAL (SELECT y AS x FROM (SELECT o.v AS y) i) q LIMIT 1", &["rv.d"]),
        ("SELECT pg_typeof(x) FROM rv.t o, LATERAL (SELECT o.v AS x UNION ALL SELECT v FROM rv.t i WHERE i.k = o.k) q LIMIT 1", &["rv.d"]),
        ("SELECT pg_typeof(z) FROM rv.t o, LATERAL (SELECT o.v AS x) q, LATERAL (SELECT q.x AS z) r LIMIT 1", &["rv.d"]),
        ("SELECT b FROM rv.t o, LATERAL (SELECT rv.near(o.v, o.v) AS b) q ORDER BY o.k", &["t", "t"]),
        ("SELECT t FROM rv.t o, LATERAL (SELECT pg_typeof(o.v)::text AS t FROM rv.t LIMIT 1) q LIMIT 1", &["rv.d"]),
        ("SELECT (SELECT rv.near(o.v, o.v)), (SELECT pg_typeof(o.v)::text) FROM rv.t o ORDER BY o.k", &["t|rv.d", "t|rv.d"]),
        ("SELECT count(*) FROM rv.t o WHERE EXISTS (SELECT 1 FROM rv.t WHERE rv.near(o.v, o.v))", &["2"]),
        ("SELECT o.k FROM rv.t o WHERE (SELECT rv.near(o.v, o.v)) ORDER BY 1", &["1", "2"]),
    ] {
        asked(&mut w, sql, want);
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_lateral_set_operation_s_column_is_of_its_own_arms_domain_whatever_set_operation_stands_inside_an_arm() {
    // A set operation in a subquery inside an arm, a derived table, a WITH or an arm of its own
    // leaves the LATERAL's column of the domain its own arms agree on. As 18.6 answered
    // (2026-12-13, `tmp/wrong34x/w391.probe`).
    let mut w = Snail::open_writing(&written("domain-arms", DOMAIN_VALUE)).unwrap();
    rows(&mut w, "INSERT INTO rv.t VALUES (1, 1, 1), (2, 2, 2)");
    let one = "FROM rv.t o, LATERAL";
    for (sql, want) in [
        (format!("SELECT pg_typeof(x) {one} (SELECT o.v AS x WHERE (SELECT 1 UNION SELECT 2 ORDER BY 1 LIMIT 1) = 1 UNION ALL SELECT o.v) q LIMIT 1"), &["rv.d"][..]),
        (format!("SELECT pg_typeof(x) {one} (SELECT 1 AS x WHERE (SELECT o.v UNION SELECT o.v) = 1 UNION ALL SELECT 2) q LIMIT 1"), &["integer"]),
        (format!("SELECT pg_typeof(x) {one} (SELECT o.k AS x WHERE EXISTS (SELECT o.v UNION ALL SELECT o.v) UNION ALL SELECT 2) q LIMIT 1"), &["integer"]),
        (format!("SELECT pg_typeof(x) {one} (SELECT o.v AS x WHERE EXISTS (SELECT 1 UNION ALL SELECT 2) UNION ALL SELECT o.v) q LIMIT 1"), &["rv.d"]),
        (format!("SELECT pg_typeof(x) {one} (SELECT (SELECT o.k UNION SELECT o.k) AS x UNION ALL SELECT o.k) q LIMIT 1"), &["integer"]),
        (format!("SELECT pg_typeof(x) {one} (SELECT o.k AS x FROM (SELECT o.v AS y UNION ALL SELECT o.v) i UNION ALL SELECT o.k) q LIMIT 1"), &["integer"]),
        (format!("SELECT pg_typeof(x) {one} (SELECT o.v AS x FROM (SELECT 1 AS y UNION ALL SELECT 2) i UNION ALL SELECT o.v) q LIMIT 1"), &["rv.d"]),
        (format!("SELECT pg_typeof(x) {one} (SELECT o.v AS x UNION ALL SELECT o.v WHERE 1 IN (SELECT 1 UNION SELECT 2)) q LIMIT 1"), &["rv.d"]),
        (format!("SELECT pg_typeof(x) {one} (SELECT o.k AS x UNION ALL SELECT o.k WHERE o.v IN (SELECT o.v UNION SELECT o.v)) q LIMIT 1"), &["integer"]),
        (format!("SELECT pg_typeof(x) {one} (SELECT o.v AS x UNION ALL (SELECT o.v UNION SELECT o.v)) q LIMIT 1"), &["rv.d"]),
        (format!("SELECT pg_typeof(x) {one} (SELECT o.v AS x UNION ALL (SELECT 1 UNION SELECT 1)) q LIMIT 1"), &["integer"]),
        (format!("SELECT pg_typeof(x) {one} (WITH w AS (SELECT o.v AS y UNION SELECT o.v) SELECT o.k AS x FROM w UNION ALL SELECT o.k) q LIMIT 1"), &["integer"]),
        (format!("SELECT rv.near(x, x) {one} (SELECT o.v AS x WHERE (SELECT 1 UNION SELECT 2 ORDER BY 1 LIMIT 1) = 1 UNION ALL SELECT o.v) q ORDER BY o.k"), &["t", "t", "t", "t"]),
        (format!("SELECT rv.near(x, x) {one} (SELECT 1 AS x WHERE (SELECT o.v UNION SELECT o.v) = 1 UNION ALL SELECT 2) q ORDER BY o.k"), &["f", "f", "f"]),
        (format!("SELECT pg_typeof(z) {one} (SELECT 1 AS x UNION ALL SELECT 2) q, LATERAL (SELECT o.v AS z UNION SELECT o.v) r LIMIT 1"), &["rv.d"]),
    ] {
        asked(&mut w, &sql, want);
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_scalar_subquery_s_value_is_of_the_domain_of_the_column_it_returns() {
    // A scalar subquery is of its one column's domain, correlated or not, through a set operation
    // whose arms agree, a derived table, a nested subquery, a call or a cast; carried by COALESCE and
    // CASE of such, into a derived table's, a WITH query's, a LATERAL subquery's, a VALUES list's
    // and a set operation arm's column, and an overload resolves on it. As 18.6 answered
    // (2026-12-13, `tmp/wrong34y/w395.probe`).
    let mut w = Snail::open_writing(&written("domain-scalar", DOMAIN_VALUE)).unwrap();
    rows(&mut w, "INSERT INTO rv.t VALUES (1, 1, 1), (2, 2, 2)");
    let one = "(SELECT v FROM rv.t LIMIT 1)";
    for (sql, want) in [
        (format!("SELECT pg_typeof({one})"), &["rv.d"][..]),
        ("SELECT pg_typeof((SELECT v FROM rv.t UNION SELECT v FROM rv.t LIMIT 1))".to_string(), &["rv.d"]),
        ("SELECT pg_typeof((SELECT v FROM rv.t UNION SELECT k FROM rv.t LIMIT 1))".to_string(), &["integer"]),
        ("SELECT pg_typeof((SELECT k FROM rv.t LIMIT 1))".to_string(), &["integer"]),
        ("SELECT pg_typeof((SELECT w FROM rv.t LIMIT 1))".to_string(), &["rv.e"]),
        ("SELECT pg_typeof((SELECT v::integer FROM rv.t LIMIT 1))".to_string(), &["integer"]),
        ("SELECT pg_typeof((SELECT 3::rv.d))".to_string(), &["rv.d"]),
        ("SELECT pg_typeof((SELECT rv.dr(2)))".to_string(), &["rv.d"]),
        ("SELECT pg_typeof((SELECT x FROM (SELECT v AS x FROM rv.t) q LIMIT 1))".to_string(), &["rv.d"]),
        (format!("SELECT pg_typeof((SELECT {one}))"), &["rv.d"]),
        (format!("SELECT pg_typeof(coalesce({one}, {one}))"), &["rv.d"]),
        (format!("SELECT pg_typeof(coalesce({one}, 3))"), &["integer"]),
        (format!("SELECT pg_typeof(CASE WHEN true THEN {one} ELSE {one} END)"), &["rv.d"]),
        (format!("SELECT pg_typeof({one} + 1)"), &["integer"]),
        ("SELECT pg_typeof((SELECT v FROM rv.t WHERE k = o.k)) FROM rv.t o LIMIT 1".to_string(), &["rv.d"]),
        ("SELECT pg_typeof((SELECT o.v)) FROM rv.t o LIMIT 1".to_string(), &["rv.d"]),
        ("SELECT pg_typeof(x) FROM rv.t o, LATERAL (SELECT (SELECT o.v) AS x) q LIMIT 1".to_string(), &["rv.d"]),
        (
            "SELECT pg_typeof(x) FROM rv.t o, LATERAL (SELECT (SELECT o.v) AS x UNION ALL SELECT o.v) q LIMIT 1".to_string(),
            &["rv.d"],
        ),
        (format!("SELECT pg_typeof(x) FROM (SELECT {one} AS x) q"), &["rv.d"]),
        (format!("SELECT pg_typeof(x) FROM (SELECT {one} AS x UNION ALL SELECT v FROM rv.t) q LIMIT 1"), &["rv.d"]),
        (format!("SELECT pg_typeof(x) FROM (SELECT {one} AS x UNION ALL SELECT k FROM rv.t) q LIMIT 1"), &["integer"]),
        (format!("WITH c AS (SELECT {one} AS x) SELECT pg_typeof(x) FROM c"), &["rv.d"]),
        (format!("SELECT pg_typeof(x) FROM (VALUES ({one})) t(x)"), &["rv.d"]),
        (format!("SELECT pg_typeof(x) FROM rv.t, LATERAL (SELECT {one} AS x) q LIMIT 1"), &["rv.d"]),
        (format!("SELECT rv.near({one}, {one})"), &["t"]),
        ("SELECT rv.near((SELECT k FROM rv.t LIMIT 1), (SELECT k FROM rv.t LIMIT 1))".to_string(), &["f"]),
        ("SELECT pg_typeof((SELECT max(v) FROM rv.t))".to_string(), &["integer"]),
        (format!("SELECT pg_typeof(max({one}))"), &["integer"]),
        ("SELECT pg_typeof(ARRAY(SELECT v FROM rv.t))".to_string(), &["rv.d[]"]),
    ] {
        asked(&mut w, &sql, want);
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_function_s_column_in_from_is_of_the_domain_its_call_gives() {
    // unnest of an array of a domain, by any spelling of the FROM, and the file's function returning
    // a domain or a set of one, give a column of the domain, which a call over it takes the form
    // over; generate_series over a domain's values gives the base type. As 18.6 answered
    // (2026-12-13, `tmp/wrong34w/w379.probe`).
    let mut w = Snail::open_writing(&written("domain-called", DOMAIN_VALUE)).unwrap();
    rows(&mut w, "INSERT INTO rv.t VALUES (1, 1, 1), (2, 2, 2)");
    rows(&mut w, "CREATE TABLE rv.da (k integer PRIMARY KEY, a rv.d[], b integer[])");
    rows(&mut w, "INSERT INTO rv.da VALUES (1, '{1,1}', '{1,1}'), (2, '{2,2}', '{2,2}')");
    rows(&mut w, "CREATE FUNCTION rv.ds(n integer) RETURNS SETOF rv.d LANGUAGE sql AS 'SELECT g FROM generate_series(1, n) g'");
    for (sql, want) in [
        ("SELECT pg_typeof(x), rv.near(x, x) FROM rv.da, unnest(a) x ORDER BY k LIMIT 1", &["rv.d|t"][..]),
        ("SELECT pg_typeof(unnest), rv.near(unnest, unnest) FROM rv.da, unnest(a) ORDER BY k LIMIT 1", &["rv.d|t"]),
        ("SELECT pg_typeof(x) FROM rv.da, unnest(b) x LIMIT 1", &["integer"]),
        ("SELECT pg_typeof(x), rv.near(x, x) FROM rv.da d, LATERAL unnest(d.a) x LIMIT 1", &["rv.d|t"]),
        ("SELECT pg_typeof(x) FROM rv.t, unnest(ARRAY[v, v]) x LIMIT 1", &["rv.d"]),
        ("SELECT pg_typeof(x), pg_typeof(y) FROM rv.da, unnest(a, b) AS u(x, y) LIMIT 1", &["rv.d|integer"]),
        ("SELECT pg_typeof(x), pg_typeof(y) FROM rv.da, ROWS FROM (unnest(a), unnest(b)) AS u(x, y) LIMIT 1", &["rv.d|integer"]),
        ("SELECT pg_typeof(x), pg_typeof(n) FROM rv.da, unnest(a) WITH ORDINALITY AS u(x, n) LIMIT 1", &["rv.d|bigint"]),
        ("SELECT pg_typeof(dr), rv.near(dr, dr) FROM rv.dr(3)", &["rv.d|t"]),
        ("SELECT pg_typeof(x), rv.near(x, x) FROM rv.ds(2) x LIMIT 1", &["rv.d|t"]),
        ("SELECT pg_typeof(x) FROM unnest('{1,2}'::rv.d[]) x LIMIT 1", &["rv.d"]),
        ("SELECT pg_typeof(x) FROM generate_series(1::rv.d, 3::rv.d) x LIMIT 1", &["integer"]),
        ("SELECT pg_typeof(q.x) FROM (SELECT x FROM rv.da, unnest(a) x) q LIMIT 1", &["rv.d"]),
        ("SELECT pg_typeof(x) FROM rv.da LEFT JOIN LATERAL unnest(a) x ON true LIMIT 1", &["rv.d"]),
        ("SELECT pg_typeof(array_agg(x)) FROM rv.da, unnest(a) x", &["rv.d[]"]),
        ("SELECT pg_typeof(x) FROM rv.t o, LATERAL rv.dr(o.v) x LIMIT 1", &["rv.d"]),
    ] {
        asked(&mut w, sql, want);
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_body_s_type_error_over_a_relation_it_reads_is_refused_at_create_function() {
    // An operator or a function a body's question meets with no form for its types, over the
    // columns of a table it reads, refused by CREATE FUNCTION in 18.6's words, wherever it stands
    // and in each body's form; a body over them that types is made and answers. As 18.6 answered
    // (2026-12-12, `tmp/wrong34u/r606.probe`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.u (id integer PRIMARY KEY, w text);";
    let mut w = Snail::open_writing(&written("body-typed", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.u VALUES (1, 'q'), (2, 'r'), (3, 's')");
    for (body, why) in [
        ("AS $$SELECT sum(id * w) FROM s.u WHERE u.id = 1$$", "operator does not exist: integer * text"),
        ("AS $$SELECT sum(id * x) FROM s.u WHERE u.w = 1$$", "operator does not exist: text = integer"),
        ("AS $$SELECT id FROM s.u WHERE w + x > 0$$", "operator does not exist: text + integer"),
        ("AS $$SELECT u.id FROM s.u JOIN s.u v ON v.id = u.w$$", "operator does not exist: integer = text"),
        ("AS $$SELECT count(*)::int FROM s.u GROUP BY w HAVING w > 1$$", "operator does not exist: text > integer"),
        ("AS $$SELECT id FROM s.u ORDER BY w * 2$$", "operator does not exist: text * integer"),
        ("RETURN (SELECT sum(id * w) FROM s.u)", "operator does not exist: integer * text"),
        ("BEGIN ATOMIC SELECT sum(id * w) FROM s.u; END", "operator does not exist: integer * text"),
    ] {
        let sql = format!("CREATE FUNCTION s.f(x int) RETURNS bigint LANGUAGE sql {body}");
        let e = refused(&mut w, &sql);
        assert!(e.starts_with(why), "{sql}: {e}");
    }
    rows(&mut w, "CREATE FUNCTION s.g(x int) RETURNS bigint LANGUAGE sql AS $$SELECT sum(id * x) FROM s.u$$");
    rows(&mut w, "CREATE FUNCTION s.h(x int) RETURNS text LANGUAGE sql AS $$SELECT w || x FROM s.u WHERE id = 1$$");
    asked(&mut w, "SELECT s.g(2), s.h(2)", &["12|q2"]);
}

#[test]
#[cfg(feature = "standalone")]
fn a_body_s_truths_and_missing_calls_over_a_relation_are_refused_at_create_function_in_18_6_s_words() {
    // A join's ON, a WHERE or a HAVING of another type than boolean, and a call of no function
    // named by its arguments' types over the table's columns and the parameters, refused by CREATE
    // FUNCTION; an unknown literal, NULL and a cast to boolean taken. As 18.6 answered (2026-12-13,
    // `tmp/wrong34v/r608.probe`, `o260.probe`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer);";
    let mut w = Snail::open_writing(&written("body-truths", ddl)).unwrap();
    for (body, why) in [
        ("SELECT id FROM s.u WHERE w", "argument of WHERE must be type boolean, not type text"),
        ("SELECT id FROM s.u WHERE n", "argument of WHERE must be type boolean, not type integer"),
        ("SELECT id FROM s.u WHERE x", "argument of WHERE must be type boolean, not type integer"),
        ("SELECT id FROM s.u WHERE id + 1", "argument of WHERE must be type boolean, not type integer"),
        ("SELECT id FROM s.u WHERE CASE WHEN id = 1 THEN w END", "argument of WHERE must be type boolean, not type text"),
        ("SELECT n FROM s.u GROUP BY n HAVING n", "argument of HAVING must be type boolean, not type integer"),
        ("SELECT u.id FROM s.u JOIN s.u v ON u.w", "argument of JOIN/ON must be type boolean, not type text"),
        ("SELECT nofn(w) FROM s.u", "function nofn(text) does not exist"),
        ("SELECT nofn(w, n, id) FROM s.u", "function nofn(text, integer, integer) does not exist"),
        ("SELECT nofn(w, x) FROM s.u", "function nofn(text, integer) does not exist"),
        ("SELECT nofn(w || 'a') FROM s.u", "function nofn(text) does not exist"),
        ("SELECT id FROM s.u WHERE nofn(n)", "function nofn(integer) does not exist"),
        ("SELECT nofn(u.w) FROM s.u", "function nofn(text) does not exist"),
        ("SELECT nofn('a') FROM s.u", "function nofn(unknown) does not exist"),
    ] {
        let sql = format!("CREATE FUNCTION s.f(x int) RETURNS int LANGUAGE sql AS $${body}$$");
        let e = refused(&mut w, &sql);
        assert!(e.starts_with(why), "{sql}: {e}");
    }
    for body in ["SELECT id FROM s.u WHERE 'yes'", "SELECT id FROM s.u WHERE NULL", "SELECT id FROM s.u WHERE w::boolean"] {
        rows(&mut w, &format!("CREATE OR REPLACE FUNCTION s.f(x int) RETURNS int LANGUAGE sql AS $${body}$$"));
    }
}

#[cfg(feature = "standalone")]
#[test]
fn a_set_of_records_of_no_out_parameters_is_called_with_a_column_definition_list_as_18_6_calls_it() {
    // As 18.6 answered each on 28818 (2026-12-12, `tmp/p35e/i4.sql`, `i4.pg`).
    let ddl = "CREATE SCHEMA s4; \
         CREATE TABLE s4.ro (id integer, k integer); \
         CREATE TABLE s4.ru (k integer, v integer); \
         CREATE FUNCTION s4.vs(integer) RETURNS SETOF record LANGUAGE sql STABLE \
         AS 'SELECT * FROM s4.ro JOIN s4.ru USING (k) WHERE ro.id = $1'; \
         CREATE FUNCTION s4.vv(integer) RETURNS SETOF record LANGUAGE sql VOLATILE \
         AS 'SELECT * FROM s4.ro JOIN s4.ru USING (k) WHERE ro.id = $1';";
    let mut w = Snail::open_writing(&written("setof-record", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s4.ro VALUES (1, 1), (2, 2), (3, 9)");
    rows(&mut w, "INSERT INTO s4.ru VALUES (1, 10), (2, 20), (2, 21), (4, 40)");
    for f in ["vs", "vv"] {
        let sql = format!("SELECT * FROM s4.{f}(2) AS t(a int, b int, c int) ORDER BY c");
        asked(&mut w, &sql, &["2|2|20", "2|2|21"]);
    }
    asked(&mut w, "SELECT * FROM s4.vs(2) AS (a int, b int, c int) ORDER BY c", &["2|2|20", "2|2|21"]);
    asked(&mut w, "SELECT t.a, t.c FROM s4.vs(1) AS t(a int, b int, c int)", &["1|10"]);
    asked(&mut w, "SELECT * FROM s4.vs(2) AS t(a text, b int, c int) ORDER BY c", &["2|2|20", "2|2|21"]);
    asked(
        &mut w,
        "SELECT r.id, t.c FROM s4.ro r, s4.vs(r.id) AS t(a int, b int, c int) ORDER BY 1, 2",
        &["1|10", "2|20", "2|21"],
    );
    // In a select list, its records.
    asked(&mut w, "SELECT s4.vs(2)", &["(2,2,20)", "(2,2,21)"]);
    let mismatch = |detail: &str, f: &str, stage: &str| {
        format!(
            "return type mismatch in function declared to return record\nDETAIL:  {detail}\n\
             CONTEXT:  SQL function \"{f}\" {stage}"
        )
    };
    let many = "Final statement returns too many columns.";
    let date = "Final statement returns integer instead of date at column 3.";
    for (sql, want) in [
        ("SELECT * FROM s4.vs(2) AS t(a int, b int)", mismatch(many, "vs", "during inlining")),
        ("SELECT * FROM s4.vv(2) AS t(a int, b int)", mismatch(many, "vv", "statement 1")),
        // No row given, the list is held to the question all the same.
        ("SELECT * FROM s4.vs(7) AS t(a int, b int)", mismatch(many, "vs", "during inlining")),
        (
            "SELECT * FROM s4.vv(2) AS t(a int, b int, c int, d int)",
            mismatch("Final statement returns too few columns.", "vv", "statement 1"),
        ),
        ("SELECT * FROM s4.vs(2) AS t(a int, b int, c date)", mismatch(date, "vs", "during inlining")),
        ("SELECT * FROM s4.vv(2) AS t(a int, b int, c date)", mismatch(date, "vv", "statement 1")),
        (
            "SELECT * FROM s4.vs(2)",
            "a column definition list is required for functions returning \"record\"".into(),
        ),
    ] {
        assert_eq!(refused(&mut w, sql), want, "{sql}");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_one_column_call_18_6_inlines_reads_its_name_as_its_value() {
    // A function of one column of no field, inlined, is read as part of the statement and its
    // name, or its alias's, reads its one column, as 18.6 reads a function's whole row of a
    // scalar: with an alias's column list, in a LATERAL beside a table, under pg_typeof. As 18.6
    // answered (2026-12-08).
    let mut w = Snail::open_writing(&written("inlined-whole-row", OUT_NAMED)).unwrap();
    rows(&mut w, "INSERT INTO rn.ru SELECT g, g * 10 FROM generate_series(1, 40) g");
    for (sql, want) in [
        ("SELECT f FROM rn.ga(1) AS f", &["10"][..]),
        ("SELECT f.v, v, f FROM rn.ga(2) AS f", &["20|20|20"]),
        ("SELECT f FROM rn.ga(2) AS f(z)", &["20"]),
        ("SELECT f, z FROM rn.ga(2) AS f(z)", &["20|20"]),
        ("SELECT f.* FROM rn.ga(3) AS f", &["30"]),
        ("SELECT pg_typeof(f) FROM rn.ga(3) AS f", &["integer"]),
        ("SELECT f IS NULL FROM rn.ga(3) AS f", &["f"]),
        ("SELECT ru.k, f FROM rn.ru, rn.ga(ru.k) AS f WHERE ru.k < 4 ORDER BY 1", &["1|10", "2|20", "3|30"]),
        ("SELECT ru.k, f FROM rn.ru LEFT JOIN rn.ga(ru.k + 300) AS f ON true WHERE ru.k < 3 ORDER BY 1", &["1|NULL", "2|NULL"]),
        ("SELECT count(*), sum(f) FROM rn.ru, rn.ga(ru.k) AS f", &["40|8200"]),
        ("SELECT x.f FROM rn.ga(1) AS f, LATERAL (SELECT f) x", &["10"]),
    ] {
        asked(&mut w, sql, want);
    }
    assert!(refused(&mut w, "SELECT (f).v FROM rn.ga(3) AS f")
        .starts_with("column notation .v applied to type integer, which is not a composite type"));
    // row_to_json of what is no row, refused in 18.6's words (2026-12-12).
    asked(&mut w, "SELECT row_to_json(ROW(1, 2))", &["{\"f1\":1,\"f2\":2}"]);
    for (sql, of) in [
        ("SELECT row_to_json(f) FROM rn.ga(3) AS f", "integer"),
        ("SELECT row_to_json(1)", "integer"),
        ("SELECT row_to_json(NULL::int)", "integer"),
        ("SELECT row_to_json(ARRAY[1])", "integer[]"),
        ("SELECT row_to_json(ROW(1), 2)", "record, integer"),
    ] {
        let e = refused(&mut w, sql);
        assert!(e.starts_with(&format!("function row_to_json({of}) does not exist\nHINT:  No function")), "{sql}: {e}");
    }
    // Inlined, it is read as the LATERAL subquery written out is.
    let plan = |w: &mut Snail, sql: &str| -> String {
        rows(w, &format!("EXPLAIN (ANALYZE, BUFFERS) {sql}")).swap_remove(0)
    };
    let written_out = plan(&mut w, "SELECT count(*), sum(f.v) FROM rn.ru AS o, LATERAL (SELECT v FROM rn.ru WHERE k = o.k) AS f(v)");
    assert_eq!(plan(&mut w, "SELECT count(*), sum(f) FROM rn.ru AS o, rn.ga(o.k) AS f"), written_out);
}

#[cfg(feature = "standalone")]
#[test]
fn a_set_of_records_of_no_out_parameters_called_outside_a_from_gives_its_body_s_records_as_18_6_does() {
    // As 18.6 answered each on 28818 (2026-12-12, `tmp/p35f/i2.sql`, `i2.pg`, `i2b.pg`).
    let ddl = "CREATE SCHEMA s; \
         CREATE TABLE s.ro (id integer, k integer); \
         CREATE TABLE s.ru (k integer, v integer, n text); \
         CREATE FUNCTION s.vs(integer) RETURNS SETOF record LANGUAGE sql STABLE \
         AS 'SELECT ro.id, ru.k, ru.v FROM s.ro JOIN s.ru USING (k) WHERE ro.id = $1'; \
         CREATE FUNCTION s.vv(integer) RETURNS SETOF record LANGUAGE sql VOLATILE \
         AS 'SELECT ro.id, ru.n, ru.v FROM s.ro JOIN s.ru USING (k) WHERE ro.id = $1'; \
         CREATE FUNCTION s.vstar(integer) RETURNS SETOF record LANGUAGE sql STABLE \
         AS 'SELECT * FROM s.ru WHERE k = $1'; \
         CREATE FUNCTION s.vone(integer) RETURNS SETOF record LANGUAGE sql STABLE \
         AS 'SELECT v FROM s.ru WHERE k = $1'; \
         CREATE FUNCTION s.vnull(integer) RETURNS SETOF record LANGUAGE sql STRICT STABLE \
         AS 'SELECT k, NULL::text FROM s.ru WHERE k = $1'; \
         CREATE FUNCTION s.vk(integer) RETURNS SETOF record LANGUAGE sql IMMUTABLE \
         AS 'SELECT $1 AS a, $1 + 1 AS b'; \
         CREATE FUNCTION s.vg(integer) RETURNS SETOF record LANGUAGE sql IMMUTABLE \
         AS 'SELECT g, g * 10 FROM generate_series(1, $1) g';";
    let mut w = Snail::open_writing(&written("setof-record-selected", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.ro VALUES (1, 1), (2, 2), (3, 9)");
    rows(&mut w, "INSERT INTO s.ru VALUES (1, 10, 'a'), (2, 20, 'b c'), (2, 21, NULL), (4, 40, 'd')");
    for (sql, want) in [
        ("SELECT s.vs(2)", &["(2,2,20)", "(2,2,21)"][..]),
        ("SELECT s.vv(2)", &["(2,\"b c\",20)", "(2,,21)"]),
        ("SELECT s.vs(7)", &[]),
        ("SELECT s.vstar(2)", &["(2,20,\"b c\")", "(2,21,)"]),
        ("SELECT s.vone(2)", &["(20)", "(21)"]),
        ("SELECT s.vnull(2)", &["(2,)", "(2,)"]),
        ("SELECT s.vnull(NULL)", &[]),
        ("SELECT id, s.vs(id) FROM s.ro ORDER BY id", &["1|(1,1,10)", "2|(2,2,20)", "2|(2,2,21)"]),
        ("SELECT s.vs(2) AS r, 5 AS f", &["(2,2,20)|5", "(2,2,21)|5"]),
        ("SELECT s.vs(2)::text", &["(2,2,20)", "(2,2,21)"]),
        ("SELECT s.vs(1) = ROW(1, 1, 10)", &["t"]),
        ("SELECT count(*) FROM (SELECT s.vs(2)) q", &["2"]),
        ("SELECT s.vs(2), generate_series(1, 3)", &["(2,2,20)|1", "(2,2,21)|2", "NULL|3"]),
        ("SELECT pg_typeof(s.vs(2))", &["record", "record"]),
        (
            "SELECT row_to_json(r) FROM (SELECT s.vs(2) AS r) q",
            &["{\"id\":2,\"k\":2,\"v\":20}", "{\"id\":2,\"k\":2,\"v\":21}"],
        ),
        ("SELECT s.vs(2) ORDER BY 1", &["(2,2,20)", "(2,2,21)"]),
        ("SELECT DISTINCT s.vs(2)", &["(2,2,20)", "(2,2,21)"]),
        ("SELECT s.vs(2) IS NULL, s.vnull(2) IS NULL", &["f|f", "f|f"]),
        ("SELECT s.vs(2) AS r ORDER BY r DESC", &["(2,2,21)", "(2,2,20)"]),
        ("SELECT x FROM (SELECT s.vs(2) AS x) q WHERE x IS NOT NULL", &["(2,2,20)", "(2,2,21)"]),
        ("SELECT s.vs(2), s.vone(2)", &["(2,2,20)|(20)", "(2,2,21)|(21)"]),
        ("SELECT s.vs(id) FROM s.ro WHERE id > 5", &[]),
        // A body reading no relation (`tmp/p35f/i2c.pg`).
        ("SELECT s.vk(4)", &["(4,5)"]),
        ("SELECT s.vg(2)", &["(1,10)", "(2,20)"]),
        ("SELECT s.vg(0)", &[]),
        ("SELECT id, s.vk(id) FROM s.ro ORDER BY id", &["1|(1,2)", "2|(2,3)", "3|(3,4)"]),
        ("SELECT row_to_json(r) FROM (SELECT s.vk(4) AS r) q", &["{\"a\":4,\"b\":5}"]),
        (
            "SELECT row_to_json(r) FROM (SELECT s.vg(2) AS r) q",
            &["{\"g\":1,\"?column?\":10}", "{\"g\":2,\"?column?\":20}"],
        ),
    ] {
        asked(&mut w, sql, want);
    }
    // Its FROM call still takes its rows only by a column definition list.
    assert_eq!(
        refused(&mut w, "SELECT * FROM s.vs(2)"),
        "a column definition list is required for functions returning \"record\""
    );
}

#[test]
#[cfg(feature = "standalone")]
fn a_field_of_a_record_no_type_names_is_read_or_refused_as_18_6_reads_it() {
    // ROW(…)'s fields are f1 on, a derived table's ROW the same; a call of a set of records of no
    // OUT parameters and a subquery give a record whose fields 18.6's parser does not know. As 18.6
    // answered (2026-12-13, `tmp/wrong34v/w363.probe`).
    let ddl = "CREATE SCHEMA s; \
         CREATE TABLE s.u (id integer, w text); \
         CREATE FUNCTION s.vs(n integer) RETURNS SETOF record LANGUAGE sql AS 'SELECT id, w FROM s.u WHERE id <= n';";
    let mut w = Snail::open_writing(&written("record-fields", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.u VALUES (1, 'q'), (2, 'r'), (3, 's')");
    for (sql, want) in [
        ("SELECT (ROW(1, 2)).f1, (ROW(1, 2)).f2, ((1, 2)).f1", &["1|2|1"][..]),
        ("SELECT (ROW(1, 2)).*", &["1|2"]),
        ("SELECT (r).f1, (q.r).f2 FROM (SELECT ROW(1, 2) AS r) q", &["1|2"]),
        ("SELECT (ROW(id, w)).f1 FROM s.u ORDER BY 1", &["1", "2", "3"]),
    ] {
        asked(&mut w, sql, want);
    }
    for (sql, field) in [
        ("SELECT (ROW(1, 2)).x", "x"),
        ("SELECT (ROW(id, w)).id FROM s.u", "id"),
        ("SELECT (s.vs(2)).id", "id"),
        ("SELECT (s.vs(2)).f1", "f1"),
        ("SELECT ((SELECT ROW(1, 2))).f1", "f1"),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!(
            (e.sqlstate(), e.to_string()),
            (Some("42703"), format!("could not identify column \"{field}\" in record data type")),
            "{sql}"
        );
    }
    let e = w.execute("SELECT (s.vs(2)).*").err().expect("refused");
    assert_eq!((e.sqlstate(), e.to_string()), (Some("42809"), "record type has not been registered".to_string()));
}

#[test]
#[cfg(feature = "standalone")]
fn a_field_of_a_values_list_s_record_is_refused_where_18_6_refuses_it() {
    // A VALUES list's record column is of no registered type wherever a query reads it through
    // derived tables, a WITH or a set operation's leftmost arm; its whole row is read. As 18.6
    // answered (2026-12-13, `tmp/wrong34w/w380.probe`).
    let ddl = "CREATE SCHEMA s; \
         CREATE TABLE s.u (id integer, w text); \
         CREATE TYPE s.pr AS (f1 integer, f2 integer);";
    let mut w = Snail::open_writing(&written("values-records", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.u VALUES (1, 'q'), (2, 'r')");
    for (sql, want) in [
        ("SELECT x::text, pg_typeof(x)::text, row_to_json(x)::text FROM (VALUES (ROW(1, 2))) v(x)", &["(1,2)|record|{\"f1\":1,\"f2\":2}"][..]),
        ("SELECT (x).f1 FROM (VALUES (ROW(1, 2)::s.pr)) v(x)", &["1"]),
        ("SELECT (x).f1 FROM (SELECT ROW(1, 2) AS x UNION ALL VALUES (ROW(3, 4))) v ORDER BY 1", &["1", "3"]),
        ("SELECT (x).f1 FROM (SELECT ROW(1, 2) AS x) v", &["1"]),
    ] {
        asked(&mut w, sql, want);
    }
    for sql in [
        "SELECT (x).f1 FROM (VALUES (ROW(1, 2))) v(x)",
        "SELECT (x).nope FROM (VALUES (ROW(1, 2)), (ROW(3, 4))) v(x)",
        "SELECT (x).* FROM (VALUES ((1, 2))) v(x)",
        "SELECT (v.x).f1 FROM (VALUES (ROW(1, 2))) v(x)",
        "SELECT count(*) FROM (VALUES (ROW(1, 2))) v(x) WHERE (x).f1 = 1",
        "SELECT (x).f1 FROM (VALUES (NULL::record)) v(x)",
        "WITH v(x) AS (VALUES (ROW(1, 2))) SELECT (x).f1 FROM v",
        "SELECT (y).f1 FROM (SELECT x AS y FROM (VALUES (ROW(1, 2))) v(x)) w",
        "SELECT (x).f1 FROM (SELECT * FROM (VALUES (ROW(1, 2))) w(x)) v",
        "SELECT (x).f1 FROM (VALUES (ROW(1, 2)) UNION ALL VALUES (ROW(3, 4))) v(x)",
        "SELECT (x).f1 FROM s.u, LATERAL (VALUES (ROW(id, w))) v(x)",
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!(
            (e.sqlstate(), e.to_string()),
            (Some("42809"), "record type has not been registered".to_string()),
            "{sql}"
        );
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_field_of_a_values_list_s_record_is_refused_through_a_query_over_a_table_or_a_call() {
    // A table's, a view's and a call's columns read from the catalog: a VALUES list's record
    // column named inside a query over one that holds no column of its name is the record's, in a
    // SELECT, an UPDATE's or a DELETE's expressions and their subqueries. As 18.6 answered
    // (2026-12-13, `tmp/wrong34x/w390.probe`, `w390u.probe`).
    let ddl = "CREATE SCHEMA s; \
         CREATE TYPE s.pr AS (f1 integer, f2 integer); \
         CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer); \
         CREATE TABLE s.dv (k integer PRIMARY KEY, v integer); \
         CREATE TABLE s.hx (k integer PRIMARY KEY, x s.pr); \
         CREATE TABLE s.ix (k integer PRIMARY KEY, x integer); \
         CREATE VIEW s.vu AS SELECT id, w FROM s.u; \
         CREATE VIEW s.vx AS SELECT k, x FROM s.hx; \
         CREATE FUNCTION s.vo(n integer, OUT id integer, OUT w text) RETURNS SETOF record LANGUAGE sql AS 'SELECT id, w FROM s.u WHERE id <= n';";
    let mut w = Snail::open_writing(&written("values-records-beside", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.u VALUES (1, 'q', 1), (2, 'r', 2), (3, 's', 3)");
    rows(&mut w, "INSERT INTO s.dv VALUES (1, 1), (2, 2)");
    rows(&mut w, "INSERT INTO s.hx VALUES (1, ROW(7, 8))");
    rows(&mut w, "INSERT INTO s.ix VALUES (1, 9)");
    let v = "FROM (VALUES (ROW(1, 2))) v(x)";
    for (sql, want) in [
        (format!("SELECT (SELECT (x).f1 FROM s.hx LIMIT 1) {v}"), &["7"][..]),
        (format!("SELECT (SELECT (x).f1 FROM s.vx LIMIT 1) {v}"), &["7"]),
        (format!("SELECT (SELECT (x).f1 FROM s.u, s.hx LIMIT 1) {v}"), &["7"]),
        (format!("SELECT (SELECT (x).f1 FROM (SELECT * FROM s.hx) q LIMIT 1) {v}"), &["7"]),
        (format!("SELECT (SELECT x::text FROM s.u LIMIT 1) {v}"), &["(1,2)"]),
        ("SELECT (SELECT (x).f1 FROM s.u LIMIT 1) FROM (VALUES (ROW(1, 2)::s.pr)) v(x)".to_string(), &["1"]),
        ("SELECT (SELECT (x).f1 FROM s.u LIMIT 1) FROM s.hx, LATERAL (VALUES (ROW(1, 2))) v(y)".to_string(), &["7"]),
        ("UPDATE s.hx SET k = 2 FROM (VALUES (ROW(1, 2))) v(y) WHERE (x).f1 = 7 RETURNING k".to_string(), &["2"]),
    ] {
        asked(&mut w, &sql, want);
    }
    for sql in [
        format!("SELECT (SELECT (x).f1 FROM s.u LIMIT 1) {v}"),
        format!("SELECT (SELECT (x).* FROM s.u LIMIT 1) {v}"),
        format!("SELECT (SELECT (x).f1 FROM s.u AS u(a, b, c) LIMIT 1) {v}"),
        format!("SELECT (SELECT (x).f1 FROM s.vu LIMIT 1) {v}"),
        format!("SELECT (SELECT (x).f1 FROM s.u JOIN s.dv ON dv.k = u.id LIMIT 1) {v}"),
        format!("SELECT (SELECT (SELECT (x).f1 FROM s.u LIMIT 1) FROM s.dv LIMIT 1) {v}"),
        format!("SELECT (SELECT (x).f1 FROM (SELECT * FROM s.u) q LIMIT 1) {v}"),
        format!("SELECT (x).f1 {v}, s.u"),
        format!("SELECT count(*) {v} WHERE EXISTS (SELECT 1 FROM s.u WHERE (x).f1 = id)"),
        format!("SELECT count(*) {v} WHERE 1 IN (SELECT (x).f1 FROM s.u)"),
        format!("SELECT (SELECT (x).f1 FROM generate_series(1, 2) g LIMIT 1) {v}"),
        format!("SELECT (SELECT (x).f1 FROM generate_series(1, 2) LIMIT 1) {v}"),
        format!("SELECT (SELECT (x).f1 FROM s.vo(2) LIMIT 1) {v}"),
        format!("SELECT (SELECT (x).f1 FROM s.u WHERE false) {v}"),
        "WITH w AS (SELECT * FROM (VALUES (ROW(1, 2))) v(x)) SELECT (SELECT (x).f1 FROM s.u LIMIT 1) FROM w".to_string(),
        format!("UPDATE s.u SET n = (SELECT (x).f1 FROM s.dv LIMIT 1) {v} WHERE id = 1"),
        format!("UPDATE s.u SET n = 5 {v} WHERE id = 1 RETURNING (x).f1"),
        "UPDATE s.u SET n = (x).f1 FROM s.dv, (VALUES (ROW(1, 2))) v(x) WHERE id = 1 AND dv.k = 1".to_string(),
        "DELETE FROM s.u USING (VALUES (ROW(1, 2))) v(x) WHERE EXISTS (SELECT 1 FROM s.dv WHERE (x).f1 = dv.k) AND id = 1".to_string(),
        "DELETE FROM s.u USING (VALUES (ROW(1, 2))) v(x) WHERE id = 1 RETURNING (x).f2".to_string(),
        format!("INSERT INTO s.u (id) SELECT (SELECT (x).f1 FROM s.dv LIMIT 1) + 10 {v}"),
        "WITH v(x) AS (VALUES (ROW(1, 2))) DELETE FROM s.u USING v WHERE (x).f1 = id".to_string(),
    ] {
        let e = w.execute(&sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!(
            (e.sqlstate(), e.to_string()),
            (Some("42809"), "record type has not been registered".to_string()),
            "{sql}"
        );
    }
    // A question asked, as a statement run.
    let e = w.ask(&format!("SELECT (SELECT (x).f1 FROM s.u LIMIT 1) {v}"), None).err().expect("refused");
    assert_eq!(e.sqlstate(), Some("42809"));
    let integer = "column notation .f1 applied to type integer, which is not a composite type";
    for (sql, words, code) in [
        (format!("SELECT (SELECT (x).f1 FROM s.ix LIMIT 1) {v}"), integer, "42809"),
        (format!("SELECT (SELECT (x).f1 FROM s.u AS u(x) LIMIT 1) {v}"), integer, "42809"),
        (format!("SELECT (x).f1 {v}, s.hx"), "column reference \"x\" is ambiguous", "42702"),
    ] {
        let e = w.execute(&sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), e.to_string()), (Some(code), words.to_string()), "{sql}");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_field_of_a_value_of_no_composite_type_is_refused_before_any_row() {
    // Refused by the column's type as the question is read, whatever row reaches the field, the
    // type named as format_type_be names it along the search path. As 18.6 answered (2026-12-13,
    // `tmp/wrong34z/w400b.probe`).
    let ddl = "CREATE SCHEMA s; \
         CREATE DOMAIN s.d AS integer CHECK (VALUE > 0); \
         CREATE TYPE s.pr AS (f1 integer, f2 integer); \
         CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer); \
         CREATE TABLE s.dv (k integer PRIMARY KEY, v s.d); \
         CREATE TABLE s.da (k integer PRIMARY KEY, a s.d[], b integer[]); \
         CREATE TABLE s.hx (k integer PRIMARY KEY, x s.pr); \
         CREATE TABLE s.ix (k integer PRIMARY KEY, x integer);";
    let mut w = Snail::open_writing(&written("field-of-no-composite", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.hx VALUES (1, ROW(7, 8))");
    rows(&mut w, "INSERT INTO s.ix VALUES (1, 9)");
    let not = |field: &str, ty: &str| {
        format!("column notation .{field} applied to type {ty}, which is not a composite type")
    };
    let refusals = |w: &mut Snail, asked: &[(&str, String)]| {
        for (sql, words) in asked {
            let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
            assert_eq!((e.sqlstate(), e.to_string()), (Some("42809"), words.clone()), "{sql}");
        }
    };
    refusals(&mut w, &[
        ("SELECT (v).f1 FROM s.dv WHERE false", not("f1", "s.d")),
        ("SELECT (a).f1 FROM s.da WHERE false", not("f1", "s.d[]")),
    ]);
    rows(&mut w, "SET search_path = s, public");
    refusals(&mut w, &[
        ("SELECT (x).f1 FROM s.ix WHERE false", not("f1", "integer")),
        ("SELECT (x).f1 FROM s.ix LIMIT 0", not("f1", "integer")),
        ("SELECT (x).f1 FROM (SELECT NULL::integer AS x) q", not("f1", "integer")),
        ("SELECT (x).f1 FROM jsonb_to_record('{\"a\":1}') AS r(x integer)", not("f1", "integer")),
        ("SELECT (w).f1 FROM s.u WHERE false", not("f1", "text")),
        ("SELECT (v).f1 FROM s.dv WHERE false", not("f1", "d")),
        ("SELECT (u.v).f1 FROM s.dv u WHERE false", not("f1", "d")),
        ("SELECT (a).f1 FROM s.da WHERE false", not("f1", "d[]")),
        ("SELECT (b).f1 FROM s.da WHERE false", not("f1", "integer[]")),
        ("SELECT count(*) FROM s.ix WHERE false AND (x).f1 IS NULL", not("f1", "integer")),
        ("SELECT ('a'::varchar(3)).f1", not("f1", "character varying")),
        ("SELECT (now()).f1", not("f1", "timestamp with time zone")),
        ("SELECT ((x).f1).f2 FROM s.hx WHERE false", not("f2", "integer")),
        ("UPDATE s.ix SET x = 1 WHERE false AND (x).f1 = 1", not("f1", "integer")),
        ("DELETE FROM s.ix WHERE false AND (x).f1 = 1", not("f1", "integer")),
        ("SELECT CASE WHEN false THEN (x).f1 END FROM s.ix", not("f1", "integer")),
        ("SELECT (SELECT (x).f1 FROM s.ix WHERE false)", not("f1", "integer")),
        ("SELECT (x).f1 FROM s.ix GROUP BY x HAVING false", not("f1", "integer")),
        ("SELECT (x).f1 FROM (VALUES (1)) v(x) WHERE false", not("f1", "integer")),
        ("SELECT (x).\"F1\" FROM s.ix WHERE false", not("F1", "integer")),
        ("WITH w AS (SELECT x FROM s.ix) SELECT (x).f1 FROM w WHERE false", not("f1", "integer")),
        ("INSERT INTO s.ix SELECT 5, (x).f1 FROM s.ix WHERE false", not("f1", "integer")),
    ]);
    asked(&mut w, "SELECT (x).f1 FROM s.hx WHERE false", &[]);
    let e = w.execute("SELECT (x).f3 FROM s.hx WHERE false").err().expect("refused");
    assert_eq!(
        (e.sqlstate(), e.to_string()),
        (Some("42703"), "column \"f3\" not found in data type pr".to_string())
    );
}

#[test]
#[cfg(feature = "standalone")]
fn a_field_of_a_values_list_s_record_is_refused_through_a_built_in_call_a_catalog_relation_or_a_view() {
    // A built-in call's columns by the form its arguments' types choose, ROWS FROM's and an unnest
    // of several arrays' each in turn, pg_catalog's tables and views as the file's release defines
    // them, and a view's item of no alias by the name 18.6 gives it: none is a column `x`, so the
    // VALUES list's record is named, and its field refused; where the call's column is `x`, the
    // field is the integer's. As 18.6 answered (2026-12-13, `tmp/wrong34y/w396.probe`).
    let ddl = "CREATE SCHEMA s; \
         CREATE TYPE s.pr AS (f1 integer, f2 integer); \
         CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer); \
         CREATE TABLE s.hx (k integer PRIMARY KEY, x s.pr); \
         CREATE VIEW s.vc AS SELECT count(*) FROM s.u; \
         CREATE VIEW s.ve AS SELECT id + 1, w::text FROM s.u; \
         CREATE FUNCTION s.vo(n integer, OUT id integer, OUT w text) RETURNS SETOF record LANGUAGE sql AS 'SELECT id, w FROM s.u WHERE id <= n';";
    let mut w = Snail::open_writing(&written("values-records-called", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.u VALUES (1, 'q', 1), (2, 'r', 2), (3, 's', 3)");
    rows(&mut w, "INSERT INTO s.hx VALUES (1, ROW(7, 8))");
    let v = "FROM (VALUES (ROW(1, 2))) v(x)";
    let record = "record type has not been registered";
    let integer = "column notation .f1 applied to type integer, which is not a composite type";
    for (from, words, code) in [
        ("unnest(ARRAY[1])", record, "42809"),
        ("unnest(ARRAY[1]) u", record, "42809"),
        ("unnest('{1}'::integer[])", record, "42809"),
        ("unnest(ARRAY[ROW(5, 6)::s.pr])", record, "42809"),
        ("unnest(ARRAY[1], ARRAY['a'])", record, "42809"),
        ("generate_series(1, 2) WITH ORDINALITY", record, "42809"),
        ("generate_series(1.5, 2)", record, "42809"),
        ("generate_subscripts(ARRAY[1, 2], 1)", record, "42809"),
        ("jsonb_each('{\"a\":1}')", record, "42809"),
        ("ROWS FROM (generate_series(1, 2), generate_series(1, 3))", record, "42809"),
        ("ROWS FROM (s.vo(2), generate_series(1, 2))", record, "42809"),
        ("pg_class", record, "42809"),
        ("pg_catalog.pg_type", record, "42809"),
        ("pg_tables", record, "42809"),
        ("s.vc", record, "42809"),
        ("s.ve", record, "42809"),
        ("generate_series(1, 2) a, unnest(ARRAY[a])", record, "42809"),
        ("unnest(ARRAY[1]) x", integer, "42809"),
        ("unnest(ARRAY[1], ARRAY['a']) AS u(x, y)", integer, "42809"),
        ("ROWS FROM (generate_series(1, 2)) AS r(x)", integer, "42809"),
    ] {
        let sql = format!("SELECT (SELECT (x).f1 FROM {from} LIMIT 1) {v}");
        let e = w.execute(&sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), e.to_string()), (Some(code), words.to_string()), "{sql}");
    }
    let sql = format!("SELECT (SELECT (x).f1 FROM unnest(ARRAY[1]) LIMIT 1) {v}, s.hx");
    let e = w.execute(&sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
    assert_eq!(e.sqlstate(), Some("42702"), "{sql}");
}

#[test]
#[cfg(feature = "standalone")]
fn a_call_s_argument_reading_a_column_before_it_chooses_the_call_s_columns() {
    // A FROM call's argument typed over the relations before it: an unnest of a composite's array
    // gives its fields, of a tsvector its lexeme, positions and weights, of a domain's array the
    // call's name; jsonb_populate_record of a composite its fields. A VALUES list's record column
    // of one of those names is then ambiguous, not refused as no registered type. As 18.6
    // answered (2026-12-13, `tmp/wrong34z/w410.probe`, `w410d.probe`).
    let ddl = "CREATE SCHEMA s; \
         CREATE DOMAIN s.d AS integer CHECK (VALUE > 0); \
         CREATE TYPE s.pr AS (f1 integer, f2 integer); \
         CREATE TABLE s.da (k integer PRIMARY KEY, a s.d[], b integer[]); \
         CREATE TABLE s.hx (k integer PRIMARY KEY, x s.pr); \
         CREATE TABLE s.ix (k integer PRIMARY KEY, x integer); \
         CREATE TABLE s.tv (k integer PRIMARY KEY, t tsvector);";
    let mut w = Snail::open_writing(&written("call-typed-over-before", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.da VALUES (1, '{1,1}', '{1,1}')");
    rows(&mut w, "INSERT INTO s.hx VALUES (1, ROW(7, 8))");
    rows(&mut w, "INSERT INTO s.ix VALUES (1, 9)");
    rows(&mut w, "INSERT INTO s.tv VALUES (1, 'a:1 b:2')");
    asked(&mut w, "SELECT f1, f2 FROM s.hx h, unnest(ARRAY[h.x]) u", &["7|8"]);
    asked(&mut w, "SELECT u.f1, u.f2 FROM s.hx h, LATERAL unnest(ARRAY[h.x]) u", &["7|8"]);
    asked(&mut w, "SELECT f1, f2 FROM s.hx h, jsonb_populate_record(h.x, '{}') j", &["7|8"]);
    asked(&mut w, "SELECT lexeme FROM s.tv, unnest(t) u ORDER BY 1", &["a", "b"]);
    let ambiguous = |n: &str| (Some("42702"), format!("column reference \"{n}\" is ambiguous"));
    let record = (Some("42809"), "record type has not been registered".to_string());
    let not_composite = (
        Some("42809"),
        "column notation .a applied to type integer, which is not a composite type".to_string(),
    );
    for (sql, want) in [
        ("SELECT (f1).a FROM (VALUES (ROW(1,2))) v(f1), s.hx h, unnest(ARRAY[h.x]) u", ambiguous("f1")),
        ("SELECT (f1).a FROM (VALUES (ROW(1,2))) v(f1), s.hx h, LATERAL unnest(ARRAY[h.x]) u", ambiguous("f1")),
        ("SELECT (f1).a FROM (VALUES (ROW(1,2))) v(f1), s.hx h, ROWS FROM (unnest(ARRAY[h.x])) u", ambiguous("f1")),
        ("SELECT (f1).a FROM (VALUES (ROW(1,2))) v(f1), s.hx h, unnest(ARRAY[h.x], ARRAY[1]) u", ambiguous("f1")),
        ("SELECT (f1).a FROM (VALUES (ROW(1,2))) v(f1), s.hx h, unnest(ARRAY[h.x, h.x]) u", ambiguous("f1")),
        ("SELECT (f1).a FROM (VALUES (ROW(1,2))) v(f1), s.hx h, jsonb_populate_record(h.x, '{}') j", ambiguous("f1")),
        ("SELECT (q.f1).a FROM (SELECT * FROM (VALUES (ROW(1,2))) v(f1), s.hx h, unnest(ARRAY[h.x]) u) q", ambiguous("f1")),
        ("SELECT (lexeme).a FROM (VALUES (ROW(1,2))) v(lexeme), s.tv, unnest(t) u", ambiguous("lexeme")),
        ("SELECT (weights).a FROM (VALUES (ROW(1,2))) v(weights), s.tv, unnest(tv.t)", ambiguous("weights")),
        ("SELECT (q).a FROM (VALUES (ROW(1,2))) v(q), s.da d, unnest(d.a) q", ambiguous("q")),
        ("SELECT (q).a FROM (VALUES (ROW(1,2))) v(q), s.da d, unnest(d.b) q", ambiguous("q")),
        ("SELECT (unnest).a FROM (VALUES (ROW(1,2))) v(unnest), s.ix, unnest(ARRAY[x])", ambiguous("unnest")),
        ("SELECT (unnest).a FROM (VALUES (ROW(1,2))) v(unnest), s.hx, unnest(ARRAY[x])", record.clone()),
        ("SELECT (u).a FROM (VALUES (ROW(1,2))) v(u), s.ix, unnest(ARRAY[x]) w", record.clone()),
        ("SELECT (u).a FROM (VALUES (ROW(1,2))) v(u), s.tv, unnest(tv.t) u", record.clone()),
        ("SELECT (v.f1).a FROM (VALUES (ROW(1,2))) v(f1), s.hx h, unnest(ARRAY[h.x]) u", record.clone()),
        ("SELECT (w).a FROM (VALUES (ROW(1,2))) v(r), s.ix, unnest(ARRAY[x]) w", not_composite.clone()),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), e.to_string()), want, "{sql}");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn explain_and_a_function_s_body_refuse_in_18_6_s_words() {
    // EXPLAIN without ANALYZE refuses a question PostgreSQL refuses as the question is refused; a
    // body CREATE FUNCTION refuses as it is read is refused in 18.6's words and code, with its
    // CONTEXT where 18.6's error names no place in the body. As 18.6 answered (2026-12-13,
    // `tmp/wrong34z/o277.probe`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer);";
    let mut w = Snail::open_writing(&written("explain-body-words", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.u VALUES (1, 'q', 1)");
    let record = "SELECT (SELECT (x).f1 FROM s.u LIMIT 1) FROM (VALUES (ROW(1, 2))) v(x)";
    for (sql, code, words) in [
        (format!("EXPLAIN {record}"), "42809", "record type has not been registered".to_string()),
        ("EXPLAIN SELECT nosuch FROM s.u".to_string(), "42703", "column \"nosuch\" does not exist".to_string()),
        ("EXPLAIN SELECT * FROM s.nosuch".to_string(), "42P01", "relation \"s.nosuch\" does not exist".to_string()),
        (
            format!("CREATE FUNCTION s.ff() RETURNS integer LANGUAGE sql AS $$ {record} $$"),
            "42809",
            "record type has not been registered\nCONTEXT:  SQL function \"ff\"".to_string(),
        ),
        (
            "CREATE FUNCTION s.fi() RETURNS integer LANGUAGE sql AS $$ SELECT 'a' + $$".to_string(),
            "42601",
            "syntax error at end of input".to_string(),
        ),
        (
            "CREATE FUNCTION s.fg() RETURNS integer LANGUAGE sql AS $$ SELECT nosuch FROM s.u $$".to_string(),
            "42703",
            "column \"nosuch\" does not exist".to_string(),
        ),
    ] {
        let e = w.execute(&sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), unplaced(&e.to_string())), (Some(code), words), "{sql}");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_field_of_a_values_list_s_record_is_refused_where_a_cursor_or_a_prepared_statement_is_declared() {
    // A cursor's and a prepared statement's query is read when it is declared, so the VALUES list's
    // record named through a table that holds no `x` is refused there, a parameter's or an UPDATE's
    // too; through one that does, FETCH and EXECUTE answer it. As 18.6 answered (2026-12-13,
    // `tmp/wrong34y/w399.probe`).
    let ddl = "CREATE SCHEMA s; \
         CREATE TYPE s.pr AS (f1 integer, f2 integer); \
         CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer); \
         CREATE TABLE s.dv (k integer PRIMARY KEY, v integer); \
         CREATE TABLE s.hx (k integer PRIMARY KEY, x s.pr);";
    let mut w = Snail::open_writing(&written("values-records-kept", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.u VALUES (1, 'q', 1)");
    rows(&mut w, "INSERT INTO s.dv VALUES (1, 1)");
    rows(&mut w, "INSERT INTO s.hx VALUES (1, ROW(7, 8))");
    let v = "FROM (VALUES (ROW(1, 2))) v(x)";
    rows(&mut w, "BEGIN");
    for sql in [
        format!("DECLARE c CURSOR FOR SELECT (SELECT (x).f1 FROM s.u LIMIT 1) {v}"),
        format!("PREPARE p AS SELECT (SELECT (x).f1 FROM s.u LIMIT 1) {v}"),
        format!("PREPARE p(integer) AS SELECT (SELECT (x).f1 FROM s.u WHERE id = $1) {v}"),
        format!("PREPARE p AS UPDATE s.u SET n = (SELECT (x).f1 FROM s.dv LIMIT 1) {v} WHERE id = 1"),
    ] {
        let e = w.execute(&sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!(
            (e.sqlstate(), e.to_string()),
            (Some("42809"), "record type has not been registered".to_string()),
            "{sql}"
        );
        rows(&mut w, "ROLLBACK");
        rows(&mut w, "BEGIN");
    }
    rows(&mut w, &format!("DECLARE c CURSOR FOR SELECT (SELECT (x).f1 FROM s.hx LIMIT 1) {v}"));
    asked(&mut w, "FETCH c", &["7"]);
    rows(&mut w, "ROLLBACK");
    rows(&mut w, &format!("PREPARE p AS SELECT (SELECT (x).f1 FROM s.hx LIMIT 1) {v}"));
    asked(&mut w, "EXECUTE p", &["7"]);
}

// A subquery made once, beside items drawing on a sequence that are made past the sort, is made at
// its first use, after the draws of the row before it, as 18.6 reads an InitPlan (asked 2026-12-12
// in `warren_snail_probe_line7`, `tmp/p35f/i3.pg`), W315.
#[cfg(feature = "standalone")]
#[test]
fn a_subquery_made_once_beside_drawing_items_is_made_at_its_first_use() {
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.t (id integer PRIMARY KEY, v integer); \
         CREATE TABLE sq.w (id integer PRIMARY KEY, v integer); CREATE SEQUENCE sq.dq; \
         CREATE FUNCTION sq.sdq(a integer) RETURNS bigint LANGUAGE sql AS 'INSERT INTO sq.w VALUES (a, nextval(''sq.dq'')); SELECT currval(''sq.dq'')';";
    for (i, (sql, want)) in [
        (
            "SELECT id, nextval('sq.dq') AS a, sq.sdq(id + 300) AS b, (SELECT last_value FROM sq.dq) AS lv \
             FROM sq.t WHERE id < 3 ORDER BY id",
            &["1|1|2|2", "2|3|4|2"][..],
        ),
        (
            "SELECT id, nextval('sq.dq') AS a, (SELECT last_value FROM sq.dq) AS lv FROM sq.t WHERE id < 3 ORDER BY id",
            &["1|1|1", "2|2|1"],
        ),
        (
            "SELECT id, sq.sdq(id + 300) AS b, (SELECT last_value FROM sq.dq) AS lv FROM sq.t ORDER BY id DESC",
            &["3|1|1", "2|2|1", "1|3|1"],
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut w = Snail::open_writing(&written(&format!("initplan-{i}"), ddl)).unwrap();
        rows(&mut w, "INSERT INTO sq.t VALUES (1, 1), (2, 2), (3, 3)");
        asked(&mut w, sql, want);
    }
}

// A column of a function in an INSERT's FROM, read by a call read on each row, takes the type the
// function's call is: generate_series of integers gives integers (`ledgers/costs.md`, Y24, W385).
#[test]
#[cfg(feature = "standalone")]
fn a_function_s_column_read_by_a_call_on_each_row_is_of_its_call_s_type() {
    // As 18.6 answered each over the same DDL and rows, each statement rolled back (2026-12-13).
    let path = written("function-column-typed", SEES);
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO fo.u VALUES (1, 10), (2, 20), (3, 30)")
        .unwrap();
    for sql in [
        "INSERT INTO fo.u SELECT 10 + g, fo.uget(g) FROM generate_series(1, 3) g RETURNING k, v",
        "INSERT INTO fo.u SELECT 10 + x, fo.uget(x) FROM generate_series(1, 3) AS s(x) \
         RETURNING k, v",
    ] {
        w.execute("BEGIN").unwrap();
        asked(&mut w, sql, &["11|10", "12|20", "13|30"]);
        w.execute("ROLLBACK").unwrap();
    }
    w.execute("BEGIN").unwrap();
    w.execute("INSERT INTO fo.u SELECT 10 + s.x, fo.uget(s.x) FROM generate_series(1, 3) AS s(x)")
        .unwrap();
    asked(&mut w, "SELECT k, v FROM fo.u WHERE k > 10 ORDER BY k", &["11|10", "12|20", "13|30"]);
    w.execute("ROLLBACK").unwrap();
    let e = refused(
        &mut w,
        "INSERT INTO fo.u SELECT 10 + g, fo.uget(g) FROM generate_series(1::bigint, 3) g",
    );
    assert!(e.contains("function fo.uget(bigint) does not exist"), "{e}");
}

#[test]
#[cfg(feature = "standalone")]
fn a_derived_table_s_volatile_call_named_by_its_schema_is_made_once_a_row() {
    // A call of the file's VOLATILE function named by a schema the search path does not search, an
    // item of a derived table, is made once for each of its rows whatever reads it above: none of
    // the query around reading it, one aggregate or several, the same column twice, a LIMIT, a
    // GROUP BY, a WITH query, a UNION ALL. As 18.6 answered (2026-12-13,
    // `tmp/wrong34w/w386.probe`, `w386b.probe`).
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.t (id integer PRIMARY KEY, v integer); \
         CREATE TABLE sq.w (id integer, v integer); \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql \
         AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w';";
    let from = |cut: &str| format!("(SELECT t.id, sq.sevw(t.id) AS n FROM sq.t t WHERE t.id <= {cut}) x");
    for (i, (sql, want, calls)) in [
        (format!("SELECT count(*) FROM {}", from("10")), "10", "10"),
        (format!("SELECT sum(n), max(n) FROM {}", from("10")), "55|10", "10"),
        (format!("SELECT count(*), sum(n), min(n), max(n) FROM {}", from("10")), "10|55|1|10", "10"),
        (format!("SELECT sum(n + 1) FROM {}", from("10")), "65", "10"),
        (format!("SELECT max(n), max(n) + 0, sum(n) FROM {}", from("10")), "10|10|55", "10"),
        (format!("SELECT count(*) FROM {}", from("10 OFFSET 0")), "10", "10"),
        (format!("SELECT count(*) FROM {}", from("10 LIMIT 4")), "4", "4"),
        (format!("SELECT count(*) FROM {}", from("10 GROUP BY t.id")), "10", "10"),
        (format!("SELECT string_agg(n || ':' || n, ',' ORDER BY id) FROM {}", from("3")), "1:1,2:2,3:3", "3"),
        (
            "WITH x AS (SELECT t.id, sq.sevw(t.id) AS n FROM sq.t t WHERE t.id <= 10) SELECT count(*) FROM x"
                .to_string(),
            "10",
            "10",
        ),
        (
            "SELECT count(*) FROM (SELECT sq.sevw(id) AS n FROM sq.t WHERE id <= 10 \
             UNION ALL SELECT sq.sevw(id) FROM sq.t WHERE id <= 2) x"
                .to_string(),
            "12",
            "12",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut w = Snail::open_writing(&written(&format!("volatile-derived-{i}"), ddl)).unwrap();
        rows(&mut w, "INSERT INTO sq.t SELECT g, g FROM generate_series(1, 30) g");
        asked(&mut w, &sql, &[want]);
        asked(&mut w, "SELECT count(*) FROM sq.w", &[calls]);
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_condition_on_a_derived_table_s_column_goes_down_beside_its_volatile_call() {
    // A condition above a derived table of one table that reads only columns it gives unchanged is
    // read inside it, so its VOLATILE item is made only for the rows the condition keeps: the call
    // named or not, the columns renamed, cast, read as `x.id`, beside a condition reading the call,
    // beside an item left unmade, inside a scalar subquery, an ORDER BY inside. A condition reading
    // the call stays above; so does one over a LIMIT, a window ordered alone, a WITH query. As 18.6
    // answered (2026-12-13, `tmp/y26/w389.probe`, `w389b.probe`).
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.t (id integer PRIMARY KEY, v integer); \
         CREATE TABLE sq.w (id integer, v integer); \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql \
         AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w';";
    let x = "(SELECT t.id, sq.sevw(t.id) AS n FROM sq.t t WHERE t.id <= 10) x";
    for (i, (sql, want, calls)) in [
        (format!("SELECT count(*) FROM {x} WHERE id > 5"), "5", "5"),
        (format!("SELECT id FROM {x} WHERE x.id > 7 ORDER BY id"), "8;9;10", "3"),
        (format!("SELECT count(*) FROM {x} WHERE id > 5 AND n > 0"), "5", "5"),
        (
            "SELECT count(*) FROM (SELECT t.id, sq.sevw(t.id) FROM sq.t t WHERE t.id <= 10) x WHERE id > 5".to_string(),
            "5",
            "5",
        ),
        (
            "SELECT count(*) FROM (SELECT t.id, sq.sevw(t.id) AS n FROM sq.t t WHERE t.id <= 10) x(a, b) WHERE a > 5"
                .to_string(),
            "5",
            "5",
        ),
        (
            "SELECT count(*) FROM (SELECT t.id::bigint AS id, sq.sevw(t.id) AS n FROM sq.t t WHERE t.id <= 10) x \
             WHERE id > 5"
                .to_string(),
            "5",
            "5",
        ),
        (
            "SELECT count(*) FROM (SELECT t.id, sq.sevw(t.id) AS n, 1 / (t.id - 7) AS e FROM sq.t t \
             WHERE t.id <= 10) x WHERE id > 5"
                .to_string(),
            "5",
            "5",
        ),
        (format!("SELECT (SELECT count(*) FROM {x} WHERE id > 5)"), "5", "5"),
        (
            "SELECT count(*) FROM (SELECT t.id, sq.sevw(t.id) AS n FROM sq.t t WHERE t.id <= 10 ORDER BY t.id) x \
             WHERE id > 5"
                .to_string(),
            "5",
            "5",
        ),
        (
            "SELECT string_agg(n::text, ',' ORDER BY id) FROM (SELECT t.id, sq.sevw(t.id) AS n FROM sq.t t \
             WHERE t.id <= 10 ORDER BY t.id) x WHERE id > 7"
                .to_string(),
            "1,2,3",
            "3",
        ),
        (format!("SELECT count(*) FROM {x} WHERE n > 5"), "5", "10"),
        (format!("SELECT count(*) FROM {x} WHERE id + n > 5"), "8", "10"),
        (format!("SELECT count(*) FROM {x} WHERE id > 5 OR n > 100"), "5", "10"),
        (
            "SELECT count(*) FROM (SELECT t.id, sq.sevw(t.id) AS n FROM sq.t t WHERE t.id <= 10 LIMIT 8) x WHERE id > 5"
                .to_string(),
            "3",
            "8",
        ),
        (
            "SELECT count(*) FROM (SELECT t.id, sq.sevw(t.id) AS n, row_number() OVER (ORDER BY t.id) AS r \
             FROM sq.t t WHERE t.id <= 10) x WHERE id > 5"
                .to_string(),
            "5",
            "10",
        ),
        (
            "WITH x AS (SELECT t.id, sq.sevw(t.id) AS n FROM sq.t t WHERE t.id <= 10) SELECT count(*) FROM x WHERE id > 5"
                .to_string(),
            "5",
            "10",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut w = Snail::open_writing(&written(&format!("volatile-pushed-{i}"), ddl)).unwrap();
        rows(&mut w, "INSERT INTO sq.t SELECT g, g FROM generate_series(1, 30) g");
        asked(&mut w, &sql, &want.split(';').collect::<Vec<_>>());
        asked(&mut w, "SELECT count(*) FROM sq.w", &[calls]);
    }
}

#[cfg(feature = "standalone")]
#[test]
fn a_parameter_default_naming_no_column_is_refused_in_18_6_s_words() {
    // As 18.6 refused them on 28818 (2026-12-13, `tmp/p35h/i4.sql`, `i4b.sql`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t (id integer PRIMARY KEY, g integer, v integer, w text);";
    let mut w = Snail::open_writing(&written("default-no-column", ddl)).unwrap();
    for (made, said) in [
        ("FUNCTION s.z15(x int DEFAULT nope) RETURNS int", "column \"nope\" does not exist"),
        ("FUNCTION s.z17(x int DEFAULT nope + 1) RETURNS int", "column \"nope\" does not exist"),
        ("FUNCTION s.z18(x text DEFAULT upper(nope)) RETURNS int", "column \"nope\" does not exist"),
        ("FUNCTION s.z19(x int, y int DEFAULT x) RETURNS int", "column \"x\" does not exist"),
        ("PROCEDURE s.p15(x int DEFAULT nope)", "column \"nope\" does not exist"),
        ("FUNCTION s.z16(x int DEFAULT s.t.id) RETURNS int", "missing FROM-clause entry for table \"t\""),
        ("FUNCTION s.z21(x int DEFAULT a.b) RETURNS int", "missing FROM-clause entry for table \"a\""),
        ("FUNCTION s.z22(x int DEFAULT z22.x) RETURNS int", "missing FROM-clause entry for table \"z22\""),
    ] {
        let e = refused(&mut w, &format!("CREATE {made} LANGUAGE sql AS 'SELECT 1'"));
        assert_eq!(e, said, "{made}");
    }
    rows(&mut w, "SET check_function_bodies = off");
    let e = refused(&mut w, "CREATE FUNCTION s.z20(x int DEFAULT nope) RETURNS int LANGUAGE sql AS 'SELECT 1'");
    assert_eq!(e, "column \"nope\" does not exist");
}

#[cfg(feature = "standalone")]
#[test]
fn a_routine_s_notice_is_given_before_its_refusal_as_18_6_gives_it() {
    // As 18.6 said them on 28818 (2026-12-13, `tmp/p35h/i5.sql`).
    let ddl = "CREATE SCHEMA s;";
    let mut w = Snail::open_writing(&written("notice-before-refusal", ddl)).unwrap();
    let notice = "NOTICE:  text search configuration \"nosuch\" does not exist";
    let set = "SET default_text_search_config TO 'nosuch'";
    for made in [
        format!("FUNCTION s.c13() RETURNS int LANGUAGE sql {set} AS 'SELECT 1'"),
        format!("PROCEDURE s.c15() LANGUAGE sql {set} AS 'SELECT 1'"),
        format!("FUNCTION s.c16() RETURNS int LANGUAGE sql {set} AS 'SELECT nope'"),
    ] {
        let e = w.execute(&format!("CREATE {made}")).unwrap_err();
        assert_eq!(e.to_string(), "invalid value for parameter \"default_text_search_config\": \"nosuch\"");
        assert_eq!(e.notices(), [notice], "{made}");
    }
    // Made under check_function_bodies off, it is taken with its NOTICE.
    rows(&mut w, "SET check_function_bodies = off");
    let e = w.execute(&format!("CREATE FUNCTION s.c14() RETURNS int LANGUAGE sql {set} AS 'SELECT 1'"));
    assert_eq!(e.unwrap().notices, [notice]);
}

#[test]
#[cfg(feature = "standalone")]
fn a_condition_goes_into_a_grouped_distinct_windowed_or_joined_derived_table_beside_its_volatile_call() {
    // A condition on a derived table's column goes into it where it groups on the column, is
    // DISTINCT or DISTINCT ON it, partitions every window by it, joins tables, or makes a set beside
    // it, and from a WHERE or an ON around it where it is no outer join's nullable side: its VOLATILE
    // item is made only for the rows the condition keeps. It stays above under grouping sets, on a
    // column outside the DISTINCT ON or a window's PARTITION BY, and on a column of another relation.
    // As 18.6 answered (2026-12-13, `tmp/y27/w387.probe`, `w387b.probe`).
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.t (id integer PRIMARY KEY, v integer); \
         CREATE TABLE sq.w (id integer, v integer); \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql \
         AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w';";
    let x = "(SELECT t.id, sq.sevw(t.id) AS n FROM sq.t t WHERE t.id <= 10) x";
    let inside = |items: &str, rest: &str| {
        format!("(SELECT t.id, {items}sq.sevw(t.id) AS n FROM sq.t t WHERE t.id <= 10{rest}) x")
    };
    for (i, (sql, want, calls)) in [
        (format!("SELECT count(*) FROM {} WHERE id > 5", inside("", " GROUP BY t.id")), "5", "5"),
        (format!("SELECT count(*) FROM {} WHERE v > 5", inside("t.v, ", " GROUP BY t.id")), "5", "5"),
        (
            "SELECT count(*) FROM (SELECT t.v, sq.sevw(t.v) AS n FROM sq.t t WHERE t.id <= 10 GROUP BY t.v \
             HAVING count(*) > 0) x WHERE v > 5"
                .to_string(),
            "5",
            "5",
        ),
        (
            "SELECT count(*) FROM (SELECT t.v, sq.sevw(t.v) AS n FROM sq.t t WHERE t.id <= 10 GROUP BY ROLLUP (t.v)) x \
             WHERE v > 5"
                .to_string(),
            "5",
            "11",
        ),
        (
            format!("SELECT id, n FROM {} WHERE id > 5 ORDER BY id", inside("", " GROUP BY t.id")),
            "6|1;7|2;8|3;9|4;10|5",
            "5",
        ),
        (
            "SELECT count(*) FROM (SELECT DISTINCT t.id, sq.sevw(t.id) AS n FROM sq.t t WHERE t.id <= 10) x WHERE id > 5"
                .to_string(),
            "5",
            "5",
        ),
        (
            "SELECT count(*) FROM (SELECT DISTINCT ON (t.v) t.id, t.v, sq.sevw(t.id) AS n FROM sq.t t WHERE t.id <= 10 \
             ORDER BY t.v, t.id) x WHERE v > 5"
                .to_string(),
            "5",
            "5",
        ),
        (
            "SELECT count(*) FROM (SELECT DISTINCT ON (t.v) t.id, t.v, sq.sevw(t.id) AS n FROM sq.t t WHERE t.id <= 10 \
             ORDER BY t.v, t.id) x WHERE id > 5"
                .to_string(),
            "5",
            "10",
        ),
        (
            format!("SELECT count(*) FROM {} WHERE id > 5", inside("row_number() OVER (PARTITION BY t.id) AS r, ", "")),
            "5",
            "5",
        ),
        (
            format!(
                "SELECT count(*) FROM {} WHERE id > 5",
                inside("t.v, row_number() OVER (PARTITION BY t.id) AS r, count(*) OVER (PARTITION BY t.v) AS k, ", "")
            ),
            "5",
            "10",
        ),
        (
            format!(
                "SELECT count(*) FROM {} WHERE id > 5",
                inside(
                    "t.v, row_number() OVER (PARTITION BY t.id, t.v) AS r, \
                     count(*) OVER (PARTITION BY t.v, t.id ORDER BY t.id) AS k, ",
                    ""
                )
            ),
            "5",
            "5",
        ),
        (
            format!(
                "SELECT count(*) FROM {} WHERE id > 5",
                inside("row_number() OVER w AS r, ", " WINDOW w AS (PARTITION BY t.id)")
            ),
            "5",
            "5",
        ),
        (
            format!("SELECT count(*) FROM {} WHERE r > 5", inside("sum(t.v) OVER (PARTITION BY t.id) AS r, ", "")),
            "5",
            "10",
        ),
        (format!("SELECT count(*) FROM {} WHERE id > 5", inside("generate_series(1, 2) AS g, ", "")), "10", "15"),
        (format!("SELECT count(*) FROM {} WHERE g > 1", inside("generate_series(1, 2) AS g, ", "")), "10", "30"),
        (
            format!("SELECT id, g, n FROM {} WHERE id > 8 ORDER BY id, g", inside("generate_series(1, 2) AS g, ", "")),
            "9|1|1;9|2|2;10|1|4;10|2|5",
            "6",
        ),
        (
            "SELECT count(*) FROM (SELECT t.id, sq.sevw(t.id) AS n FROM sq.t t JOIN sq.t u ON u.id = t.id \
             WHERE t.id <= 10) x WHERE id > 5"
                .to_string(),
            "5",
            "5",
        ),
        (
            "SELECT count(*) FROM (SELECT t.id, u.v, sq.sevw(t.id) AS n FROM sq.t t JOIN sq.t u ON u.id = t.id + 1 \
             WHERE t.id <= 10) x WHERE v > 5"
                .to_string(),
            "6",
            "6",
        ),
        (
            "SELECT count(*) FROM (SELECT t.id, u.v AS uv, sq.sevw(t.id) AS n FROM sq.t t LEFT JOIN sq.t u \
             ON u.id = t.id + 5 AND u.id <= 10 WHERE t.id <= 10) x WHERE uv IS NULL"
                .to_string(),
            "5",
            "5",
        ),
        (
            "SELECT count(*) FROM (SELECT id, sq.sevw(id) AS n FROM sq.t t JOIN sq.t u USING (id) WHERE id <= 10) x \
             WHERE id > 5"
                .to_string(),
            "5",
            "5",
        ),
        (format!("SELECT count(*) FROM {x} JOIN sq.t u ON u.id = x.id WHERE x.id > 5"), "5", "5"),
        (format!("SELECT count(*) FROM {x} LEFT JOIN sq.t u ON u.id = x.id WHERE x.id > 5"), "5", "5"),
        (format!("SELECT count(*) FROM sq.t u RIGHT JOIN {x} ON u.id = x.id WHERE x.id > 5"), "5", "5"),
        (format!("SELECT count(*) FROM {x} JOIN sq.t u ON u.id = x.id AND x.id > 5"), "5", "5"),
        (format!("SELECT count(*) FROM {x}, sq.t u WHERE u.id = x.id AND x.id > 5"), "5", "5"),
        (
            format!("SELECT count(*) FROM sq.t u LEFT JOIN {x} ON u.id = x.id AND x.id > 5 WHERE u.id <= 20"),
            "20",
            "5",
        ),
        (format!("SELECT count(*) FROM {x} LEFT JOIN sq.t u ON u.id = x.id AND x.id > 5"), "10", "10"),
        (format!("SELECT count(*) FROM {x} JOIN sq.t u ON u.id = x.id WHERE u.id > 5"), "5", "10"),
        (format!("SELECT count(*) FROM {x} JOIN sq.t u ON u.id = x.id WHERE x.id > 5 OR u.v > 100"), "5", "10"),
        (
            format!(
                "SELECT count(*) FROM {x} JOIN (SELECT t.id, sq.sevw(t.id + 100) AS n FROM sq.t t WHERE t.id <= 10) y \
                 ON y.id = x.id WHERE x.id > 5 AND y.id > 7"
            ),
            "3",
            "8",
        ),
        (
            format!("SELECT x.id, x.n, u.v FROM {x} JOIN sq.t u ON u.id = x.id WHERE x.id > 7 ORDER BY x.id"),
            "8|1|8;9|2|9;10|3|10",
            "3",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut w = Snail::open_writing(&written(&format!("volatile-pushed-shapes-{i}"), ddl)).unwrap();
        rows(&mut w, "INSERT INTO sq.t SELECT g, g FROM generate_series(1, 30) g");
        asked(&mut w, &sql, &want.split(';').collect::<Vec<_>>());
        asked(&mut w, "SELECT count(*) FROM sq.w", &[calls]);
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_condition_on_a_derived_table_s_computed_item_goes_down_as_its_expression() {
    // A condition reading a derived table's item computed from its columns is read inside it as
    // the item's expression, after the SELECT's own conditions and priced with them, so its
    // VOLATILE item is made only for the rows the condition keeps, and an error the answer never
    // reaches is never raised: text, a CASE, a call, a literal (text where it has no type of its
    // own), a scalar subquery; an aggregate into the HAVING; a grouped, DISTINCT or partitioned
    // item. As 18.6 answered (2026-12-13, `tmp/y27/w388.probe`).
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.t (id integer PRIMARY KEY, v integer); \
         CREATE TABLE sq.w (id integer, v integer); \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql \
         AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w';";
    let x = |items: &str, rest: &str| {
        format!("(SELECT t.id, {items}, sq.sevw(t.id) AS n FROM sq.t t WHERE t.id <= 10{rest}) x")
    };
    let g = |items: &str, rest: &str| {
        format!(
            "(SELECT t.v % 3 AS m, {items}, sq.sevw(min(t.id)) AS n FROM sq.t t WHERE t.id <= 10 \
             GROUP BY t.v % 3{rest}) x"
        )
    };
    for (i, (sql, want, calls)) in [
        (format!("SELECT count(*) FROM {} WHERE u > 6", x("t.v + 1 AS u", "")), "5", "5"),
        (format!("SELECT u, n FROM {} WHERE u > 8 ORDER BY u", x("t.v + 1 AS u", "")), "9|1;10|2;11|3", "3"),
        (format!("SELECT count(*) FROM {} WHERE s = '7a'", x("t.v::text || 'a' AS s", "")), "1", "1"),
        (
            format!("SELECT count(*) FROM {} WHERE k = 'big'", x("CASE WHEN t.v > 5 THEN 'big' ELSE 'small' END AS k", "")),
            "5",
            "5",
        ),
        (format!("SELECT count(*) FROM {} WHERE d < 2", x("abs(t.v - 8) AS d", "")), "3", "3"),
        (format!("SELECT count(*) FROM {} WHERE two = 3", x("2 AS two", "")), "0", "0"),
        (format!("SELECT count(*) FROM {} WHERE k = 'abd'", x("'abc' AS k", "")), "0", "0"),
        (format!("SELECT count(*) FROM {} WHERE z IS NOT NULL", x("NULL AS z", "")), "0", "0"),
        (
            format!("SELECT count(*) FROM {} WHERE s > 5", x("(SELECT u.v FROM sq.t u WHERE u.id = t.id) AS s", "")),
            "5",
            "5",
        ),
        (
            format!("SELECT count(*) FROM {} WHERE b > 6", x("t.v + 1 AS u", "").replace(") x", ") x(a, b, c)")),
            "5",
            "5",
        ),
        (
            format!("SELECT count(*) FROM {} JOIN sq.t w ON w.id = x.id WHERE x.u > 6", x("t.v + 1 AS u", "")),
            "5",
            "5",
        ),
        (format!("SELECT count(*) FROM {} WHERE c > 3", g("count(*) AS c", "")), "1", "1"),
        (format!("SELECT count(*) FROM {} WHERE m = 1", g("count(*) AS c", "")), "1", "1"),
        (format!("SELECT count(*) FROM {} WHERE c > 2", g("count(*) AS c", " HAVING min(t.id) > 1")), "2", "2"),
        (
            "SELECT count(*) FROM (SELECT DISTINCT t.v % 4 AS m, sq.sevw(t.id) AS n FROM sq.t t WHERE t.id <= 10) x \
             WHERE m = 1"
                .to_string(),
            "3",
            "3",
        ),
        (
            format!("SELECT count(*) FROM {} WHERE m = 1", x("t.v % 2 AS m, count(*) OVER (PARTITION BY t.v % 2) AS k", "")),
            "5",
            "5",
        ),
        (
            format!("SELECT count(*) FROM {} WHERE e > 0", x("1 / (t.v - 7) AS e", "").replace("WHERE", "WHERE t.v <> 7 AND")),
            "1",
            "1",
        ),
        (
            format!(
                "SELECT count(*) FROM {} WHERE u > 9",
                x("t.v + 1 AS u", "").replace("WHERE", "WHERE 1 / (t.v - 7) >= 0 AND")
            ),
            "2",
            "2",
        ),
        (
            format!(
                "SELECT count(*) FROM {} WHERE e > 0",
                x("1 / (t.v - 7) AS e", "").replace("WHERE", "WHERE t.v + t.v + 0 > 14 AND")
            ),
            "1",
            "1",
        ),
        (
            format!(
                "SELECT count(*) FROM {} WHERE e > 0",
                x("1 / (t.v - 7) AS e", "").replace("WHERE", "WHERE t.v + t.v + 0 + 0 > 14 AND")
            ),
            "22012",
            "0",
        ),
        (
            format!(
                "SELECT count(*) FROM {} WHERE e + 0 > 0",
                x("1 / (t.v - 7) AS e", "").replace("WHERE", "WHERE t.v + t.v > 14 AND")
            ),
            "1",
            "1",
        ),
        (format!("SELECT count(*) FROM {} WHERE e > 0", x("1 / (t.v - 7) AS e", "")), "22012", "0"),
        (
            format!("SELECT count(*) FROM {} WHERE 1 / c < 0", g("count(*) - 4 AS c", " HAVING count(*) <> 4")),
            "2",
            "2",
        ),
        (
            format!("SELECT count(*) FROM {} WHERE 1 / c < 0", g("count(*) - 4 AS c", " HAVING count(*) + 0 + 0 <> 4")),
            "2",
            "2",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut w = Snail::open_writing(&written(&format!("volatile-computed-{i}"), ddl)).unwrap();
        rows(&mut w, "INSERT INTO sq.t SELECT g, g FROM generate_series(1, 30) g");
        match want {
            "22012" => assert!(refused(&mut w, &sql).contains("division by zero"), "{sql}"),
            want => asked(&mut w, &sql, &want.split(';').collect::<Vec<_>>()),
        }
        asked(&mut w, "SELECT count(*) FROM sq.w", &[calls]);
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_having_s_conditions_are_read_by_their_cost_those_without_an_aggregate_in_the_where() {
    // A HAVING's conditions are read the cheaper first, an aggregate costing nothing, those alike in
    // their written order, as the WHERE's; under grouping sets as written. One that folds nothing
    // and calls nothing volatile is read in the WHERE, after its own. So an error the
    // answer never reaches is never raised, and a VOLATILE call is made only where it is reached. As
    // 18.6 answered (2026-12-13, `tmp/y28/w397.probe`, `w397b.probe`).
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.t (id integer PRIMARY KEY, v integer); \
         CREATE TABLE sq.w (id integer, v integer); \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql \
         AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w';";
    let g = |by: &str, having: &str| {
        format!(
            "SELECT count(*) FROM (SELECT t.v % 3 AS m FROM sq.t t WHERE t.id <= 10 GROUP BY {by} \
             HAVING {having}) x"
        )
    };
    let m = |where_: &str, having: &str| {
        format!("SELECT t.v % 3 AS m FROM sq.t t WHERE {where_} GROUP BY t.v % 3 HAVING {having} ORDER BY 1")
    };
    let c = |items: &str, having: &str, outer: &str| {
        format!(
            "SELECT count(*) FROM (SELECT t.v % 3 AS m, {items} AS c FROM sq.t t WHERE t.id <= 10 \
             GROUP BY t.v % 3 HAVING {having}) x WHERE {outer}"
        )
    };
    let div = "1 / (count(*) - 4) < 0";
    for (i, (sql, want, calls)) in [
        (g("t.v % 3", &format!("{div} AND count(*) <> 4")), "2", "0"),
        (g("t.v % 3", &format!("count(*) + 0 + 0 + 0 <> 4 AND {div}")), "22012", "0"),
        (g("t.v % 3", &format!("count(*) + 0 + 0 <> 4 AND {div}")), "2", "0"),
        (g("t.v % 3", &format!("{div} AND count(*) + 0 + 0 <> 4")), "22012", "0"),
        (m("t.id <= 10", &format!("({div} OR false) AND count(*) <> 4")), "0;2", "0"),
        (g("t.v % 3", "1 / (sum(t.v) - 22) < 0 AND sum(t.v) <> 22"), "0", "0"),
        (
            g("t.v", "1 / (sum(t.v) + sum(t.v) - 8) < 0 AND count(*) + 0 <> 1").replace("t.v % 3 AS m", "t.v AS m"),
            "0",
            "0",
        ),
        (m("t.id <= 10", &format!("{div} AND sq.sevw(count(*)::int) > 0")), "22012", "0"),
        (m("t.id <= 10", "sq.sevw(count(*)::int) > 0 AND count(*) <> 4"), "0;2", "2"),
        (m("t.id <= 10 AND sq.sevw(t.id) > 0", "t.v % 3 <> 1"), "0;2", "6"),
        (m("t.id <= 10", "1 / (t.v % 3 - 1) > 0 AND t.v % 3 <> 1"), "2", "0"),
        (m("t.id <= 10", "t.v % 3 + 0 + 0 + 0 <> 1 AND 1 / (t.v % 3 - 1) > 0"), "22012", "0"),
        (c("count(*) - 4", "count(*) <> 4", "1 / c < 0"), "2", "0"),
        (c("count(*) - 4", "count(*) + 0 + 0 + 0 <> 4", "1 / c < 0"), "22012", "0"),
        (c("count(*)", div, "c > 9"), "0", "0"),
        (c("count(*)", div, "c + 0 + 0 > 9"), "22012", "0"),
        (
            format!("SELECT count(*) FROM (SELECT count(*) AS c FROM sq.t t WHERE t.id <= 4 HAVING {div} AND count(*) <> 4) x"),
            "0",
            "0",
        ),
        (g("GROUPING SETS ((t.v % 3))", &format!("{div} AND count(*) <> 4")), "2", "0"),
        (g("ROLLUP (t.v % 3)", &format!("{div} AND count(*) <> 4")), "22012", "0"),
        (g("ROLLUP (t.v % 3)", &format!("count(*) <> 4 AND {div}")), "2", "0"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut w = Snail::open_writing(&written(&format!("having-cost-{i}"), ddl)).unwrap();
        rows(&mut w, "INSERT INTO sq.t SELECT g, g FROM generate_series(1, 30) g");
        match want {
            "22012" => assert!(refused(&mut w, &sql).contains("division by zero"), "{sql}"),
            want => asked(&mut w, &sql, &want.split(';').collect::<Vec<_>>()),
        }
        asked(&mut w, "SELECT count(*) FROM sq.w", &[calls]);
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_condition_on_a_derived_table_an_outer_join_makes_nullable_goes_down_once_the_join_is_reduced() {
    // A WHERE condition that rejects the NULLs an outer join gives a derived table's side makes the
    // join inner on that side, as 18.6 reduces it, and then goes into the derived table, so its
    // VOLATILE item is made only for the rows the condition keeps; one that does not reject them
    // leaves the join and the derived table as they are. As 18.6 answered (2026-12-13,
    // `tmp/y28/w398.probe`).
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.t (id integer PRIMARY KEY, v integer); \
         CREATE TABLE sq.w (id integer, v integer); \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql \
         AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w';";
    let x = "(SELECT t.id, sq.sevw(t.id) AS n FROM sq.t t WHERE t.id <= 10) x";
    let l = |rest: &str| format!("SELECT count(*) FROM sq.t u LEFT JOIN {x} ON u.id = x.id {rest}");
    for (i, (sql, want, calls)) in [
        (l("WHERE x.id > 5"), "5", "5"),
        (
            format!("SELECT u.id, x.id, x.n FROM sq.t u LEFT JOIN {x} ON u.id = x.id WHERE x.id > 7 ORDER BY u.id"),
            "8|8|1;9|9|2;10|10|3",
            "3",
        ),
        (format!("SELECT count(*) FROM {x} FULL JOIN sq.t u ON u.id = x.id WHERE x.id > 5"), "5", "5"),
        (format!("SELECT count(*) FROM sq.t u FULL JOIN {x} ON u.id = x.id WHERE x.id > 5"), "5", "5"),
        (format!("SELECT count(*) FROM {x} RIGHT JOIN sq.t u ON u.id = x.id WHERE x.id > 5"), "5", "5"),
        (l("WHERE x.id IS NOT NULL AND x.id > 5"), "5", "5"),
        (l("WHERE x.id + u.v > 12"), "4", "10"),
        (l("WHERE x.id > 5 OR u.v > 100"), "205", "10"),
        (l("WHERE coalesce(x.id, 0) < 5"), "294", "10"),
        (l("WHERE x.id IS NULL"), "290", "10"),
        (l("WHERE x.id IN (6, 7, 8)"), "3", "3"),
        (l("WHERE x.id BETWEEN 6 AND 8"), "3", "3"),
        (l("WHERE NOT (x.id <= 5)"), "5", "5"),
        (l("LEFT JOIN sq.t w ON w.id = u.id WHERE x.id > 5"), "5", "5"),
        (l("JOIN sq.t w ON w.id = x.id WHERE x.id > 5"), "5", "5"),
        (
            format!("SELECT count(*) FROM sq.t u, sq.t v LEFT JOIN {x} ON v.id = x.id WHERE x.id > 5 AND u.id = v.id"),
            "5",
            "5",
        ),
        (l("WHERE x.n > 5"), "5", "10"),
        (l("WHERE x.id > 5 AND u.v < 8"), "2", "5"),
        (l("WHERE (x.id > 5) IS TRUE"), "5", "5"),
        (l("WHERE x.id IS DISTINCT FROM 3"), "299", "10"),
        (
            format!(
                "SELECT x.id, u.id FROM {x} FULL JOIN (SELECT * FROM sq.t WHERE id BETWEEN 9 AND 12) u \
                 ON u.id = x.id WHERE x.id > 7 ORDER BY 1, 2"
            ),
            "8|NULL;9|9;10|10",
            "3",
        ),
        (format!("SELECT count(*) FROM {x} FULL JOIN sq.t u ON u.id = x.id WHERE x.id > 5 AND u.id > 6"), "4", "5"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut w = Snail::open_writing(&written(&format!("nullable-side-{i}"), ddl)).unwrap();
        rows(&mut w, "INSERT INTO sq.t SELECT g, g FROM generate_series(1, 300) g");
        asked(&mut w, &sql, &want.split(';').collect::<Vec<_>>());
        asked(&mut w, "SELECT count(*) FROM sq.w", &[calls]);
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_condition_on_a_window_item_ends_its_run_as_18_6_s_run_condition() {
    // A condition above a derived table comparing a constant with a window item that only rises or
    // only falls along its window ends the window's run, as 18.6's WindowAgg ends it: with no
    // PARTITION BY at the first row it fails on, with one at that row of each partition and the
    // rows the window had read ahead by then. The VOLATILE item beside it is made only for those
    // rows. As 18.6 answered (2026-12-13, `tmp/y28/c316.probe`, `c316b.probe`).
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.t (id integer PRIMARY KEY, v integer); \
         CREATE TABLE sq.w (id integer, v integer); \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql \
         AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w';";
    let x = |window: &str, cond: &str| {
        format!(
            "SELECT count(*) FROM (SELECT t.id, sq.sevw(t.id) AS n, {window} AS r FROM sq.t t \
             WHERE t.id <= 10) x WHERE {cond}"
        )
    };
    let rn = "row_number() OVER (PARTITION BY t.v % 2 ORDER BY t.id)";
    for (i, (sql, want, calls)) in [
        (x(rn, "r <= 2"), "4", "6"),
        (x(rn, "r < 3"), "4", "6"),
        (x(rn, "2 >= r"), "4", "6"),
        (x(rn, "r = 2"), "2", "6"),
        (x(rn, "r > 2"), "6", "10"),
        (x(rn, "r <> 2"), "8", "10"),
        (x("row_number() OVER (ORDER BY t.id)", "r <= 2"), "2", "3"),
        (x("row_number() OVER (ORDER BY t.id DESC)", "r <= 3"), "3", "4"),
        (x("row_number() OVER ()", "r <= 2"), "2", "3"),
        (x("rank() OVER (ORDER BY t.v / 3)", "r <= 2"), "2", "3"),
        (x("dense_rank() OVER (ORDER BY t.v / 3)", "r <= 2"), "5", "6"),
        (x("count(*) OVER (ORDER BY t.id)", "r <= 4"), "4", "5"),
        (x("count(t.v) OVER (ORDER BY t.id)", "r <= 3"), "3", "4"),
        (x("percent_rank() OVER (ORDER BY t.id)", "r <= 0.25"), "3", "4"),
        (x("cume_dist() OVER (ORDER BY t.id)", "r <= 0.3"), "3", "4"),
        (x("ntile(5) OVER (ORDER BY t.id)", "r <= 2"), "4", "5"),
        (x("sum(t.v) OVER (ORDER BY t.id)", "r <= 6"), "3", "10"),
        (x("row_number() OVER (ORDER BY t.id)", "r <= 2 AND id > 0"), "2", "3"),
        (x("row_number() OVER (ORDER BY t.id)", "r <= 2 OR id = 9"), "3", "10"),
        (x("row_number() OVER (ORDER BY t.id)", "r + 0 <= 2"), "2", "10"),
        (x("row_number() OVER (ORDER BY t.id)", "r <= 2::bigint"), "2", "3"),
        (x("row_number() OVER (ORDER BY t.id)", "r IS NOT NULL AND r <= 2"), "2", "3"),
        (x("count(*) OVER (ORDER BY t.v / 4)", "r <= 3"), "3", "4"),
        (x("rank() OVER (PARTITION BY t.v % 2 ORDER BY t.v / 4)", "r < 2"), "3", "5"),
        (x("dense_rank() OVER (PARTITION BY t.v % 2 ORDER BY t.v / 4)", "r <= 1"), "3", "5"),
        (x("count(*) OVER (PARTITION BY t.v % 2 ORDER BY t.id)", "r <= 2"), "4", "8"),
        (x("count(*) OVER (PARTITION BY t.v % 2 ORDER BY t.id ROWS UNBOUNDED PRECEDING)", "r <= 2"), "4", "8"),
        (x("count(*) OVER (PARTITION BY t.v % 2 ORDER BY t.v / 4)", "r <= 2"), "3", "9"),
        (x("percent_rank() OVER (PARTITION BY t.v % 2 ORDER BY t.id)", "r <= 0.25"), "4", "10"),
        (x("ntile(5) OVER (PARTITION BY t.v % 2 ORDER BY t.id)", "r <= 2"), "4", "10"),
        (x("count(*) OVER (PARTITION BY t.v % 2)", "r = 5"), "10", "10"),
        (x("count(*) OVER (PARTITION BY t.v % 2)", "r = 4"), "0", "10"),
        (
            x("count(*) OVER (PARTITION BY t.v % 2 ORDER BY t.id ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING)", "r >= 4"),
            "4",
            "10",
        ),
        (
            x("row_number() OVER (PARTITION BY t.v % 2 ORDER BY t.id RANGE BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING)", "r <= 2"),
            "4",
            "6",
        ),
        (
            "SELECT count(*) FROM (SELECT t.id, sq.sevw(t.id) AS n, row_number() OVER w AS r FROM sq.t t \
             WHERE t.id <= 10 WINDOW w AS (ORDER BY t.id)) x WHERE r <= 2"
                .to_string(),
            "2",
            "3",
        ),
        (
            format!(
                "SELECT id, r FROM (SELECT t.id, sq.sevw(t.id) AS n, {rn} AS r FROM sq.t t WHERE t.id <= 10) x \
                 WHERE r <= 2 ORDER BY id"
            ),
            "1|1;2|1;3|2;4|2",
            "6",
        ),
        (
            format!(
                "SELECT count(*) FROM (SELECT t.id, sq.sevw(t.id) AS n, {rn} AS r FROM sq.t t WHERE t.id <= 10) x \
                 JOIN sq.t u ON u.id = x.id WHERE x.r <= 2"
            ),
            "4",
            "6",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut w = Snail::open_writing(&written(&format!("run-condition-{i}"), ddl)).unwrap();
        rows(&mut w, "INSERT INTO sq.t SELECT g, g FROM generate_series(1, 30) g");
        asked(&mut w, &sql, &want.split(';').collect::<Vec<_>>());
        asked(&mut w, "SELECT count(*) FROM sq.w", &[calls]);
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_count_in_range_ends_its_run_at_its_peers_across_the_rows_read_a_chunk_at_a_time() {
    // A count in RANGE whose ORDER BY has peers by the hundred, over 3,000 rows read a chunk at a
    // time: along the table's order where it is the key, and on another column or along an order
    // CLUSTER ON gives that is not unique, each run ended where 18.6 ends it, the peers counted
    // whole, the VOLATILE item beside it made as often. As 18.6 answered (2026-12-13,
    // `tmp/y29/w417.probe`).
    let ddl = "CREATE SCHEMA sq; \
         CREATE TABLE sq.u (id integer PRIMARY KEY, g integer NOT NULL, p integer NOT NULL); \
         CREATE TABLE sq.n (g integer NOT NULL, id integer NOT NULL); \
         CREATE INDEX n_g ON sq.n (g); ALTER TABLE sq.n CLUSTER ON n_g; \
         CREATE TABLE sq.w (id integer, v integer); \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql \
         AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w';";
    let x = |t: &str, window: &str, cond: &str| {
        format!(
            "SELECT count(*), max(r) FROM (SELECT {t}.id, sq.sevw({t}.id) AS k, {window} AS r \
             FROM sq.{t} {t}) x WHERE {cond}"
        )
    };
    let filled = |name: &str| {
        let mut w = Snail::open_writing(&written(name, ddl)).unwrap();
        rows(&mut w, "INSERT INTO sq.u SELECT g, g / 500, g % 2 FROM generate_series(1, 3000) g");
        rows(&mut w, "INSERT INTO sq.n SELECT g / 500, g FROM generate_series(1, 3000) g");
        w
    };
    for (i, (sql, want, calls)) in [
        (x("u", "count(*) OVER (ORDER BY u.g)", "r <= 600"), "499|499", "500"),
        (x("u", "count(*) OVER (ORDER BY u.g)", "r <= 1500"), "1499|1499", "1500"),
        (x("u", "count(*) OVER (PARTITION BY u.p ORDER BY u.g)", "r <= 300"), "499|250", "1001"),
        (x("u", "count(*) OVER (PARTITION BY u.p ORDER BY u.g)", "r < 700"), "999|500", "1501"),
        (x("u", "count(*) OVER (ORDER BY u.id)", "r <= 1700"), "1700|1700", "1701"),
        (x("u", "count(*) OVER (PARTITION BY u.p ORDER BY u.id)", "r <= 900"), "1800|900", "1804"),
        (
            x(
                "u",
                "count(*) OVER (PARTITION BY u.p ORDER BY u.id RANGE BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW)",
                "r <= 900",
            ),
            "1800|900",
            "1804",
        ),
        (x("n", "count(*) OVER (ORDER BY n.g)", "r <= 600"), "499|499", "500"),
        (x("n", "count(*) OVER (PARTITION BY n.id % 2 ORDER BY n.g)", "r <= 300"), "499|250", "1001"),
        (x("n", "rank() OVER (ORDER BY n.g)", "r <= 600"), "999|500", "1000"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut w = filled(&format!("range-peers-{i}"));
        asked(&mut w, &sql, &[want]);
        asked(&mut w, "SELECT count(*) FROM sq.w", &[calls]);
    }
    let mut w = filled("range-peers-sums");
    for (sql, want) in [
        ("SELECT count(*), sum(r) FROM (SELECT count(*) OVER (ORDER BY n.g) AS r FROM sq.n n) x", "3000|5249501"),
        ("SELECT count(*), sum(r) FROM (SELECT count(*) OVER (ORDER BY u.g) AS r FROM sq.u u) x", "3000|5249501"),
        (
            "SELECT count(*), sum(r) FROM (SELECT count(*) OVER (PARTITION BY u.p ORDER BY u.g) AS r FROM sq.u u) x",
            "3000|2624751",
        ),
    ] {
        asked(&mut w, sql, &[want]);
    }
}

#[test]
#[cfg(feature = "standalone")]
fn groups_along_the_order_under_a_limit_are_read_no_further_than_it_reaches() {
    // Groups made along the order the GROUP BY leads with, its ORDER BY that order or none, are
    // taken only as far as the LIMIT reaches: the WHERE read on each row as it comes, none past
    // the row that ends the last group kept, as 18.6's Limit stops its Group over the key's index.
    // As 18.6 answered (2026-12-13, `tmp/y29/w408.probe`).
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.t (id integer PRIMARY KEY, v integer); \
         CREATE TABLE sq.w (id integer, v integer); \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql \
         AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w';";
    let mut w = Snail::open_writing(&written("groups-limit", ddl)).unwrap();
    rows(&mut w, "INSERT INTO sq.t SELECT g, g FROM generate_series(1, 300) g");
    let f = "FROM sq.t t WHERE 1 / (t.id - 11) < 1";
    for (sql, want) in [
        (format!("SELECT t.id {f} GROUP BY t.id HAVING t.id + 0 + 0 + 0 + 0 <= 10 ORDER BY 1 LIMIT 2"), "1;2"),
        (format!("SELECT t.id {f} GROUP BY t.id ORDER BY 1 LIMIT 2"), "1;2"),
        (format!("SELECT t.id {f} GROUP BY t.id LIMIT 2"), "1;2"),
        (format!("SELECT t.id, count(*) {f} GROUP BY t.id ORDER BY 1 LIMIT 2"), "1|1;2|1"),
        (format!("SELECT t.id {f} GROUP BY t.id ORDER BY 1 LIMIT 2 OFFSET 3"), "4;5"),
        (format!("SELECT t.id, sum(t.v) {f} GROUP BY t.id HAVING sum(t.v) > 3 ORDER BY 1 LIMIT 2"), "4|4;5|5"),
        (format!("SELECT count(*) FROM (SELECT t.id {f} GROUP BY t.id ORDER BY 1 LIMIT 2) x"), "2"),
    ] {
        asked(&mut w, &sql, &want.split(';').collect::<Vec<_>>());
    }
    for sql in [
        format!("SELECT t.id {f} GROUP BY t.id ORDER BY 1 LIMIT 12"),
        format!("SELECT t.v {f} GROUP BY t.v ORDER BY 1 LIMIT 2"),
    ] {
        assert!(refused(&mut w, &sql).contains("division by zero"), "{sql}");
    }
    asked(&mut w, "SELECT t.id, sq.sevw(t.id) FROM sq.t t GROUP BY t.id ORDER BY 1 LIMIT 3", &["1|1", "2|2", "3|3"]);
    asked(&mut w, "SELECT count(*) FROM sq.w", &["3"]);
}

#[test]
#[cfg(feature = "standalone")]
fn groups_along_an_order_read_backward_or_by_a_key_deciding_the_rest_stop_at_the_limit() {
    // Groups whose ORDER BY is the order's levels each the other way are made along the order
    // read backward, and a GROUP BY's columns a unique key among them decides are left out of what
    // the order leads with: either way no row past the last group the LIMIT keeps is read, as
    // 18.6's Group over an index read backward, or over the key's index, stops beneath its Limit.
    // As 18.6 answered (2026-12-13, `tmp/y30/w418.probe`, `w419.probe`).
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.t (id integer PRIMARY KEY, v integer); \
         CREATE TABLE sq.k (a integer, b integer, v integer, PRIMARY KEY (a, b)); \
         CREATE TABLE sq.m (g integer, id integer); CREATE INDEX m_g ON sq.m (g); \
         ALTER TABLE sq.m CLUSTER ON m_g;";
    let mut w = Snail::open_writing(&written("groups-backward", ddl)).unwrap();
    rows(&mut w, "INSERT INTO sq.t SELECT g, g FROM generate_series(1, 300) g");
    rows(&mut w, "INSERT INTO sq.k SELECT g / 10, g % 10, g FROM generate_series(1, 300) g");
    rows(
        &mut w,
        "INSERT INTO sq.m SELECT CASE WHEN g % 50 = 0 THEN NULL ELSE g / 10 END, g \
         FROM generate_series(1, 300) g",
    );
    let f = "FROM sq.t t WHERE 1 / (t.id - 11) < 1";
    let k = "FROM sq.k k WHERE 1 / (k.v - 11) < 1";
    for (sql, want) in [
        (format!("SELECT t.id {f} GROUP BY t.id ORDER BY 1 DESC LIMIT 2"), "300;299"),
        (format!("SELECT t.id {f} GROUP BY t.id ORDER BY t.id DESC LIMIT 2"), "300;299"),
        (format!("SELECT t.id, count(*) {f} GROUP BY t.id ORDER BY 1 DESC LIMIT 2"), "300|1;299|1"),
        (format!("SELECT t.id {f} GROUP BY t.id HAVING t.id % 2 = 0 ORDER BY 1 DESC LIMIT 2"), "300;298"),
        (format!("SELECT t.id {f} GROUP BY t.id ORDER BY 1 DESC LIMIT 2 OFFSET 3"), "297;296"),
        (format!("SELECT t.id {f} GROUP BY t.id ORDER BY 1 DESC FETCH FIRST 2 ROWS ONLY"), "300;299"),
        (format!("SELECT t.id AS i {f} GROUP BY t.id ORDER BY i DESC LIMIT 2"), "300;299"),
        (format!("SELECT k.a, k.b {k} GROUP BY k.a, k.b ORDER BY 1 DESC, 2 DESC LIMIT 3"), "30|0;29|9;29|8"),
        (format!("SELECT k.a, count(*) {k} GROUP BY k.a ORDER BY 1 DESC LIMIT 2"), "30|1;29|10"),
        (format!("SELECT k.a, k.b {k} GROUP BY k.b, k.a ORDER BY 1 DESC, 2 DESC LIMIT 3"), "30|0;29|9;29|8"),
        (
            "SELECT m.g, count(*) FROM sq.m m WHERE 1 / (m.id - 11) < 1 GROUP BY m.g ORDER BY 1 DESC LIMIT 3"
                .to_string(),
            "NULL|6;29|10;28|10",
        ),
        (format!("SELECT t.id, t.v {f} GROUP BY t.id, t.v ORDER BY 1 LIMIT 2"), "1|1;2|2"),
        (format!("SELECT t.id, t.v {f} GROUP BY t.v, t.id ORDER BY t.id LIMIT 2"), "1|1;2|2"),
        (format!("SELECT t.id, t.v, count(*) {f} GROUP BY t.id, t.v ORDER BY 1 LIMIT 2"), "1|1|1;2|2|1"),
        (format!("SELECT t.id, t.v {f} GROUP BY t.id, t.v ORDER BY 1 DESC LIMIT 2"), "300|300;299|299"),
        (format!("SELECT t.id, t.v {f} GROUP BY t.id, t.v LIMIT 2"), "1|1;2|2"),
        (format!("SELECT t.id, t.v {f} GROUP BY t.id, t.v ORDER BY 1, 2 LIMIT 2"), "1|1;2|2"),
        (format!("SELECT k.a, k.b, k.v {k} GROUP BY k.a, k.b, k.v ORDER BY 1, 2 LIMIT 2"), "0|1|1;0|2|2"),
    ] {
        asked(&mut w, &sql, &want.split(';').collect::<Vec<_>>());
    }
    for sql in [
        format!("SELECT t.id {f} GROUP BY t.id ORDER BY 1 DESC LIMIT 289"),
        format!("SELECT t.id {f} GROUP BY t.id ORDER BY 1 DESC NULLS LAST LIMIT 2"),
        format!("SELECT t.id, t.v + 1 {f} GROUP BY t.id, t.v + 1 ORDER BY 1 LIMIT 2"),
        format!("SELECT t.id, t.v {f} GROUP BY t.id, t.v ORDER BY 2 LIMIT 2"),
        format!("SELECT k.a, k.v {k} GROUP BY k.a, k.v ORDER BY 1 LIMIT 2"),
        "SELECT m.g FROM sq.m m WHERE 1 / (m.id - 11) < 1 GROUP BY m.g ORDER BY 1 DESC NULLS LAST LIMIT 3"
            .to_string(),
    ] {
        assert!(refused(&mut w, &sql).contains("division by zero"), "{sql}");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn groups_read_backward_in_a_step_over_relations_or_sorted_a_run_of_the_order_s_first_level_at_a_time() {
    // Groups read along an order backward stop at the LIMIT in a derived table, a WITH query, a
    // join's first table and a statement holding a call that writes, as 18.6's Group over an index
    // read backward stops beneath its Limit; groups whose ORDER BY leads with the order's first level
    // are sorted a run of its values at a time, none read past the run the LIMIT ends in, as 18.6's
    // Incremental Sort. As 18.6 answered (2026-12-13, `tmp/y31/w428.probe`, `w429.probe`).
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.t (id integer PRIMARY KEY, v integer); \
         CREATE TABLE sq.u (id integer PRIMARY KEY, g integer NOT NULL, p integer NOT NULL); \
         CREATE TABLE sq.k (a integer, b integer, v integer, PRIMARY KEY (a, b)); \
         CREATE TABLE sq.m (g integer, id integer); CREATE INDEX m_g ON sq.m (g); \
         ALTER TABLE sq.m CLUSTER ON m_g; CREATE TABLE sq.w (id integer, v integer); \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql \
         AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w';";
    let mut w = Snail::open_writing(&written("groups-relations", ddl)).unwrap();
    rows(&mut w, "INSERT INTO sq.t SELECT g, g FROM generate_series(1, 300) g");
    rows(&mut w, "INSERT INTO sq.u SELECT g, g / 500, g % 2 FROM generate_series(1, 3000) g");
    rows(&mut w, "INSERT INTO sq.k SELECT g / 10, g % 10, g FROM generate_series(1, 300) g");
    rows(
        &mut w,
        "INSERT INTO sq.m SELECT CASE WHEN g % 50 = 0 THEN NULL ELSE g / 10 END, g \
         FROM generate_series(1, 300) g",
    );
    let t = "SELECT t.id FROM sq.t t WHERE 1 / (t.id - 11) < 1 GROUP BY t.id ORDER BY 1 DESC";
    let k = "FROM sq.k k WHERE 1 / (k.v - 11) < 1 GROUP BY k.a, k.b";
    for (sql, want) in [
        (format!("SELECT count(*) FROM ({t} LIMIT 2) x"), "2"),
        (format!("SELECT * FROM ({t} LIMIT 2) x"), "300;299"),
        (
            "SELECT x.id FROM (SELECT t.id, count(*) AS n FROM sq.t t WHERE 1 / (t.id - 11) < 1 \
             GROUP BY t.id ORDER BY 1 DESC LIMIT 3 OFFSET 1) x"
                .to_string(),
            "299;298;297",
        ),
        (format!("WITH x AS ({t} LIMIT 2) SELECT * FROM x"), "300;299"),
        (format!("SELECT count(*) FROM (SELECT k.a, k.b {k} ORDER BY 1 DESC, 2 DESC LIMIT 3) x"), "3"),
        (
            "SELECT * FROM (SELECT m.g FROM sq.m m WHERE 1 / (m.id - 11) < 1 GROUP BY m.g \
             ORDER BY 1 DESC LIMIT 3) x"
                .to_string(),
            "NULL;29;28",
        ),
        (
            "SELECT count(*) FROM (SELECT t.id FROM sq.t t JOIN sq.k k ON k.v = t.id \
             WHERE 1 / (t.id - 11) < 1 GROUP BY t.id ORDER BY 1 DESC LIMIT 2) x"
                .to_string(),
            "2",
        ),
        (
            "SELECT u.id, count(*) FROM sq.u u WHERE sq.sevw(u.id) > 0 GROUP BY u.id \
             ORDER BY 1 DESC LIMIT 2"
                .to_string(),
            "3000|1;2999|1",
        ),
        ("SELECT count(*) FROM sq.w".to_string(), "3"),
        (
            "SELECT * FROM (SELECT u.id FROM sq.u u WHERE sq.sevw(u.id) > 0 GROUP BY u.id \
             ORDER BY 1 DESC LIMIT 2) x"
                .to_string(),
            "3000;2999",
        ),
        (format!("SELECT k.a, k.b {k} ORDER BY 1 DESC, 2 LIMIT 3"), "30|0;29|0;29|1"),
        (format!("SELECT k.a, k.b, count(*) {k} ORDER BY 1 DESC, 2 LIMIT 3"), "30|0|1;29|0|1;29|1|1"),
        (format!("SELECT k.a, k.b {k} ORDER BY 1 DESC, 2 LIMIT 3 OFFSET 10"), "29|9;28|0;28|1"),
        (format!("SELECT k.a, k.b {k} ORDER BY 1 DESC, 2 FETCH FIRST 3 ROWS ONLY"), "30|0;29|0;29|1"),
        (format!("SELECT k.a, sum(k.v) {k} ORDER BY 1 DESC, 2 LIMIT 3"), "30|300;29|290;29|291"),
        (format!("SELECT k.a, k.b {k} ORDER BY 1 DESC, 2 DESC NULLS LAST LIMIT 3"), "30|0;29|9;29|8"),
        (format!("SELECT k.a, k.b {k} ORDER BY 1 DESC, k.b + 0 LIMIT 3"), "30|0;29|0;29|1"),
        (format!("SELECT k.a, k.b {k} HAVING k.b < 5 ORDER BY 1 DESC, 2 LIMIT 3"), "30|0;29|0;29|1"),
        (format!("SELECT count(*) FROM (SELECT k.a, k.b {k} ORDER BY 1 DESC, 2 LIMIT 3) x"), "3"),
        (
            "SELECT k.a, k.b FROM sq.k k WHERE 1 / (k.v - 290) < 1 GROUP BY k.a, k.b \
             ORDER BY 1, 2 DESC LIMIT 3"
                .to_string(),
            "0|9;0|8;0|7",
        ),
    ] {
        asked(&mut w, &sql, &want.split(';').collect::<Vec<_>>());
    }
    assert!(rows(&mut w, &format!("SELECT k.a, k.b {k} ORDER BY 1 DESC, 2 LIMIT 0")).is_empty());
    for sql in [
        format!("SELECT k.a, k.b {k} ORDER BY 1, 2 DESC LIMIT 3"),
        format!("SELECT k.a, k.b {k} ORDER BY 1 DESC NULLS LAST, 2 LIMIT 3"),
    ] {
        assert!(refused(&mut w, &sql).contains("division by zero"), "{sql}");
    }
}

#[test]
#[cfg(all(feature = "standalone", feature = "collations"))]
fn a_direct_comparison_under_a_nondeterministic_collation_goes_into_a_grouped_distinct_or_windowed_derived_table() {
    // A condition comparing a column under its own nondeterministic collation directly with
    // constants goes into a derived table that groups, is DISTINCT or partitions on it, its VOLATILE
    // item made only for the rows kept; any other reading of the column stays above it, or, where
    // it groups alone, goes into its HAVING. As 18.6 answered (2026-12-13, `tmp/y28/w407.probe`).
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.w (id integer, v integer); \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql \
         AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w'; \
         CREATE COLLATION sq.ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false); \
         CREATE TABLE sq.c (id integer PRIMARY KEY, s text COLLATE sq.ci);";
    let g = "(SELECT c.s, sq.sevw(min(c.id)) AS n FROM sq.c c GROUP BY c.s) x";
    let d = "(SELECT DISTINCT c.s, sq.sevw(c.id) AS n FROM sq.c c) x";
    let p = "(SELECT c.s, sq.sevw(c.id) AS n, count(*) OVER (PARTITION BY c.s) AS k FROM sq.c c) x";
    let conds = [
        "s = 'a'",
        "s > 'b'",
        "s IN ('a', 'd')",
        "s BETWEEN 'a' AND 'b'",
        "s NOT BETWEEN 'b' AND 'c'",
        "s <> 'a'",
        "s NOT IN ('a')",
        "s IS NULL",
        "'a' = s",
        "s = 'a' OR s = 'c'",
        "s || '' = 'a'",
        "s LIKE 'a'",
        "s >= 'b' AND s < 'd'",
    ];
    // Each condition's answer and calls over the grouped, the DISTINCT and the windowed table.
    let want: [[(&str, &str); 13]; 3] = [
        [
            ("1", "1"), ("2", "2"), ("2", "2"), ("2", "2"), ("2", "2"), ("3", "3"), ("3", "3"),
            ("1", "1"), ("1", "1"), ("2", "2"), ("1", "1"), ("1", "1"), ("2", "2"),
        ],
        [
            ("2", "2"), ("3", "3"), ("4", "4"), ("4", "4"), ("4", "4"), ("5", "8"), ("5", "8"),
            ("1", "8"), ("2", "2"), ("3", "3"), ("2", "8"), ("2", "8"), ("3", "3"),
        ],
        [
            ("2", "2"), ("3", "3"), ("4", "4"), ("4", "4"), ("4", "4"), ("5", "8"), ("5", "8"),
            ("1", "8"), ("2", "2"), ("3", "3"), ("2", "8"), ("2", "8"), ("3", "3"),
        ],
    ];
    for (t, (from, wants)) in [g, d, p].into_iter().zip(want).enumerate() {
        for (i, (cond, (answer, calls))) in conds.iter().zip(wants).enumerate() {
            let mut w = Snail::open_writing(&written(&format!("nondeterministic-{t}-{i}"), ddl)).unwrap();
            rows(
                &mut w,
                "INSERT INTO sq.c VALUES (1, 'a'), (2, 'A'), (3, 'b'), (4, 'B'), (5, 'c'), (6, 'd'), \
                 (7, 'D'), (8, NULL)",
            );
            asked(&mut w, &format!("SELECT count(*) FROM {from} WHERE {cond}"), &[answer]);
            asked(&mut w, "SELECT count(*) FROM sq.w", &[calls]);
        }
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_volatile_item_beside_windows_is_made_in_the_order_the_last_window_sorts_its_rows() {
    // Beside windows nothing sorts after, an item calling a volatile function is made on the rows
    // in the order the last window's sort gives them, as 18.6's last WindowAgg makes its select
    // list; past an ORDER BY of the step's own, in that order; a window nothing around reads is
    // made by nothing. As 18.6 answered (2026-12-13, `tmp/y29/c317.probe`, `c317b.probe`).
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.t (id integer PRIMARY KEY, v integer); \
         CREATE TABLE sq.w (id integer, v integer); \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql \
         AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w';";
    let n = "sq.sevw(t.id) AS n";
    let f = "FROM sq.t t WHERE t.id <= 6";
    for (i, (sql, want, calls)) in [
        (
            format!("SELECT id, n, r FROM (SELECT t.id, {n}, row_number() OVER (PARTITION BY t.v % 2 ORDER BY t.id) AS r FROM sq.t t WHERE t.id <= 10) x WHERE r <= 2 ORDER BY id"),
            "1|4|1;2|1|1;3|5|2;4|2|2",
            "6",
        ),
        (format!("SELECT t.id, {n}, row_number() OVER (ORDER BY t.id DESC) {f}"), "6|1|1;5|2|2;4|3|3;3|4|4;2|5|5;1|6|6", "6"),
        (format!("SELECT t.id, {n}, rank() OVER (ORDER BY t.v % 3, t.id) {f}"), "3|1|1;6|2|2;1|3|3;4|4|4;2|5|5;5|6|6", "6"),
        (
            format!("SELECT id, n, r FROM (SELECT t.id, {n}, rank() OVER (ORDER BY t.v % 3, t.id) AS r {f}) x ORDER BY id"),
            "1|3|3;2|5|5;3|1|1;4|4|4;5|6|6;6|2|2",
            "6",
        ),
        (
            format!("SELECT id, n, r FROM (SELECT t.id, {n}, row_number() OVER (PARTITION BY t.v % 2 ORDER BY t.id DESC) AS r {f}) x ORDER BY id"),
            "1|6|3;2|3|3;3|5|2;4|2|2;5|4|1;6|1|1",
            "6",
        ),
        (
            format!("SELECT id, n, r FROM (SELECT t.id, {n}, sum(t.v) OVER (PARTITION BY t.v % 3) AS r {f}) x ORDER BY id"),
            "1|3|5;2|5|7;3|1|9;4|4|5;5|6|7;6|2|9",
            "6",
        ),
        (
            format!("SELECT id, n, a, b FROM (SELECT t.id, {n}, row_number() OVER (ORDER BY t.id DESC) AS a, row_number() OVER (PARTITION BY t.v % 2 ORDER BY t.id) AS b {f}) x ORDER BY id"),
            "1|6|6|1;2|5|5|1;3|4|4|2;4|3|3|2;5|2|2|3;6|1|1|3",
            "6",
        ),
        (format!("SELECT t.id, {n}, rank() OVER (ORDER BY t.v % 3, t.id) {f} ORDER BY 1"), "1|1|3;2|2|5;3|3|1;4|4|4;5|5|6;6|6|2", "6"),
        (
            format!("SELECT id, n FROM (SELECT t.id, {n}, row_number() OVER (ORDER BY t.id DESC) AS r {f}) x ORDER BY id"),
            "1|1;2|2;3|3;4|4;5|5;6|6",
            "6",
        ),
        (
            format!("SELECT id, n FROM (SELECT t.id, {n}, row_number() OVER (PARTITION BY t.v % 2 ORDER BY t.id) AS r FROM sq.t t WHERE t.id <= 10) x ORDER BY id"),
            "1|1;2|2;3|3;4|4;5|5;6|6;7|7;8|8;9|9;10|10",
            "10",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut w = Snail::open_writing(&written(&format!("beside-windows-{i}"), ddl)).unwrap();
        rows(&mut w, "INSERT INTO sq.t SELECT g, g FROM generate_series(1, 20) g");
        asked(&mut w, &sql, &want.split(';').collect::<Vec<_>>());
        asked(&mut w, "SELECT count(*) FROM sq.w", &[calls]);
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_run_condition_against_a_subquery_reading_nothing_around_it_ends_the_window_s_run() {
    // A scalar subquery that reads nothing around it is a run condition's constant, as 18.6's
    // InitPlan is. As 18.6 answered (2026-12-13, `tmp/y29/c318.probe`).
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.t (id integer PRIMARY KEY, v integer); \
         CREATE TABLE sq.w (id integer, v integer); \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql \
         AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w';";
    let x = "(SELECT t.id, sq.sevw(t.id) AS n, row_number() OVER (ORDER BY t.id) AS r FROM sq.t t WHERE t.id <= 10) x";
    let px = "(SELECT t.id, sq.sevw(t.id) AS n, row_number() OVER (PARTITION BY t.v % 2 ORDER BY t.id) AS r \
              FROM sq.t t WHERE t.id <= 10) x";
    for (i, (from, cond, answer, calls)) in [
        (x, "r <= (SELECT 2)", "2", "3"),
        (x, "r < (SELECT 3)", "2", "3"),
        (x, "(SELECT 2) >= r", "2", "3"),
        (x, "r = (SELECT 2)", "1", "3"),
        (x, "r <= (SELECT count(*) FROM sq.t WHERE id < 3)", "2", "3"),
        (x, "r <= (SELECT x2.id FROM sq.t x2 WHERE x2.id = 2)", "2", "3"),
        (x, "r <= (SELECT 2 WHERE false)", "0", "1"),
        (x, "r <= (SELECT 2) AND id > 0", "2", "3"),
        (px, "r <= (SELECT 2)", "4", "6"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut w = Snail::open_writing(&written(&format!("run-subquery-{i}"), ddl)).unwrap();
        rows(&mut w, "INSERT INTO sq.t SELECT g, g FROM generate_series(1, 20) g");
        asked(&mut w, &format!("SELECT count(*) FROM {from} WHERE {cond}"), &[answer]);
        asked(&mut w, "SELECT count(*) FROM sq.w", &[calls]);
    }
}

#[test]
#[cfg(feature = "standalone")]
fn an_in_list_s_members_are_compared_as_equals_is_before_any_row() {
    // An IN list of no common type is read as each member compared with `=`, `<>` under NOT IN,
    // refused before any row as 18.6 refuses it. As 18.6 answered (2026-12-13, `tmp/y29/o267.probe`).
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.t (id integer PRIMARY KEY, v integer);";
    let mut w = Snail::open_writing(&written("in-list-typed", ddl)).unwrap();
    rows(&mut w, "INSERT INTO sq.t SELECT g, g FROM generate_series(1, 300) g");
    for (sql, want) in [
        ("SELECT count(*) FROM sq.t WHERE 'abc'::text IN (1, 2)", "operator does not exist: text = integer"),
        ("SELECT count(*) FROM sq.t WHERE 'abc'::text NOT IN (1, 2)", "operator does not exist: text <> integer"),
        ("SELECT count(*) FROM sq.t t WHERE t.id::text IN (1, 2)", "operator does not exist: text = integer"),
        ("SELECT count(*) FROM sq.t t WHERE t.id IN (1, 'x'::text)", "operator does not exist: integer = text"),
        ("SELECT count(*) FROM sq.t t WHERE t.id IN (1, true)", "operator does not exist: integer = boolean"),
        ("SELECT count(*) FROM sq.t WHERE false AND 'abc'::text IN (1, 2)", "operator does not exist: text = integer"),
        ("SELECT 'abc'::text IN (1, 2) FROM sq.t WHERE false", "operator does not exist: text = integer"),
        ("SELECT count(*) FROM sq.t WHERE 'abc' IN (1, 2)", "invalid input syntax for type integer"),
    ] {
        assert!(refused(&mut w, sql).contains(want), "{sql}");
    }
    asked(&mut w, "SELECT count(*) FROM sq.t t WHERE t.id IN ('1', 2)", &["2"]);
    asked(&mut w, "SELECT count(*) FROM sq.t t WHERE t.id::text IN ('1', '2')", &["2"]);
}

#[test]
#[cfg(all(feature = "standalone", feature = "collations"))]
fn a_condition_holding_a_collate_goes_into_a_derived_table_as_the_expression_it_collates() {
    // A COLLATE is read as the expression it collates: a condition holding one goes into a derived
    // table as any other, but where it compares a column under a nondeterministic collation under
    // another collation, which goes into the HAVING of a SELECT that groups alone and stays above
    // a DISTINCT or windowed one. As 18.6 answered (2026-12-13, `tmp/y29/w409.probe`).
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.w (id integer, v integer); \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql \
         AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w'; \
         CREATE COLLATION sq.ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false); \
         CREATE TABLE sq.c (id integer PRIMARY KEY, s text COLLATE sq.ci); \
         CREATE TABLE sq.d (id integer PRIMARY KEY, s text);";
    let froms = [
        "(SELECT c.s, sq.sevw(min(c.id)) AS n FROM sq.c c GROUP BY c.s) x",
        "(SELECT DISTINCT c.s, sq.sevw(c.id) AS n FROM sq.c c) x",
        "(SELECT c.s, sq.sevw(c.id) AS n, count(*) OVER (PARTITION BY c.s) AS k FROM sq.c c) x",
        "(SELECT d.s, sq.sevw(min(d.id)) AS n FROM sq.d d GROUP BY d.s) x",
        "(SELECT DISTINCT d.s, sq.sevw(d.id) AS n FROM sq.d d) x",
    ];
    let conds = [
        "s = 'a' COLLATE \"C\"",
        "s COLLATE \"C\" = 'a'",
        "s = 'a' COLLATE sq.ci",
        "s COLLATE sq.ci = 'a'",
        "s > 'b' COLLATE \"C\"",
        "s IN ('a' COLLATE \"C\", 'd')",
        "s IN ('a' COLLATE sq.ci, 'd')",
        "(s COLLATE \"C\") < 'b'",
        "s = 'a' COLLATE \"default\"",
    ];
    // Each condition's answer and calls over each derived table.
    let want: [[(&str, &str); 9]; 5] = [
        [("1", "1"), ("1", "1"), ("1", "1"), ("1", "1"), ("2", "2"), ("2", "2"), ("2", "2"), ("1", "1"), ("1", "1")],
        [("1", "8"), ("1", "8"), ("2", "2"), ("2", "2"), ("2", "8"), ("2", "8"), ("4", "4"), ("4", "8"), ("1", "8")],
        [("1", "8"), ("1", "8"), ("2", "2"), ("2", "2"), ("2", "8"), ("2", "8"), ("4", "4"), ("4", "8"), ("1", "8")],
        [("1", "1"), ("1", "1"), ("2", "2"), ("2", "2"), ("2", "2"), ("2", "2"), ("4", "4"), ("4", "4"), ("1", "1")],
        [("1", "1"), ("1", "1"), ("2", "2"), ("2", "2"), ("2", "2"), ("2", "2"), ("4", "4"), ("4", "4"), ("1", "1")],
    ];
    for (t, (from, wants)) in froms.into_iter().zip(want).enumerate() {
        for (i, (cond, (answer, calls))) in conds.iter().zip(wants).enumerate() {
            let mut w = Snail::open_writing(&written(&format!("collate-pushed-{t}-{i}"), ddl)).unwrap();
            for table in ["c", "d"] {
                rows(
                    &mut w,
                    &format!(
                        "INSERT INTO sq.{table} VALUES (1, 'a'), (2, 'A'), (3, 'b'), (4, 'B'), (5, 'c'), \
                         (6, 'd'), (7, 'D'), (8, NULL)"
                    ),
                );
            }
            asked(&mut w, &format!("SELECT count(*) FROM {from} WHERE {cond}"), &[answer]);
            asked(&mut w, "SELECT count(*) FROM sq.w", &[calls]);
        }
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_derived_table_s_literal_item_is_text_to_the_query_around_it() {
    // A quoted literal or a NULL a derived table or a WITH query returns is text above it, compared
    // with another type refused in 18.6's words, pushed in or not. As 18.6 answered (2026-12-13,
    // `tmp/y28/o266.probe`).
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.t (id integer PRIMARY KEY, v integer); \
         CREATE TABLE sq.w (id integer, v integer); \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql \
         AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w';";
    let mut w = Snail::open_writing(&written("literal-text", ddl)).unwrap();
    rows(&mut w, "INSERT INTO sq.t SELECT g, g FROM generate_series(1, 30) g");
    for (sql, words) in [
        ("SELECT count(*) FROM (SELECT 'abc' AS k FROM sq.t LIMIT 1) x WHERE k = 1", "text = integer"),
        ("SELECT count(*) FROM (SELECT 'abc' AS k FROM sq.t) x WHERE k = 1", "text = integer"),
        ("SELECT k = 1 FROM (SELECT 'abc' AS k FROM sq.t LIMIT 1) x", "text = integer"),
        ("SELECT count(*) FROM (SELECT '7' AS k FROM sq.t LIMIT 1) x WHERE k = 7", "text = integer"),
        ("SELECT count(*) FROM (SELECT NULL AS k FROM sq.t LIMIT 1) x WHERE k = 1", "text = integer"),
        ("SELECT count(*) FROM (SELECT 'abc' AS k FROM sq.t OFFSET 0) x WHERE k = 1", "text = integer"),
        (
            "SELECT count(*) FROM (SELECT 'abc' AS k, sq.sevw(1) AS n FROM sq.t) x WHERE k = 1",
            "text = integer",
        ),
        ("SELECT count(*) FROM (SELECT 'abc' AS k FROM sq.t LIMIT 1) x WHERE k > 1", "text > integer"),
        ("SELECT count(*) FROM (SELECT 'abc' AS k FROM sq.t LIMIT 1) x WHERE k = 1.5", "text = numeric"),
        ("WITH c AS (SELECT 'abc' AS k) SELECT count(*) FROM c WHERE k = 1", "text = integer"),
    ] {
        let e = refused(&mut w, sql);
        assert!(e.starts_with(&format!("operator does not exist: {words}")), "{sql}: {e}");
    }
    asked(&mut w, "SELECT count(*) FROM (SELECT 'abc' AS k FROM sq.t LIMIT 1) x WHERE k = 'abc'", &["1"]);
    asked(&mut w, "SELECT count(*) FROM (SELECT 'abc' AS k FROM sq.t LIMIT 1) x WHERE k || 1 = 'abc1'", &["1"]);
}

#[test]
#[cfg(feature = "standalone")]
fn a_field_s_notation_naming_no_field_is_a_call_of_the_function_of_its_name() {
    // A field's notation on a value naming no field of its type is read as a call of the function
    // of that name on the value where a routine of one argument takes it: a built-in, a type's
    // coercion, an aggregate, a set-returning one, the file's own, a window function refused for
    // its OVER, a procedure; else refused as no field. As 18.6 answered (2026-12-13,
    // `tmp/wrong39/w411.probe`).
    let ddl = "CREATE SCHEMA s; \
         CREATE TYPE s.pr AS (f1 integer, f2 integer); \
         CREATE DOMAIN s.d AS integer CHECK (VALUE > 0); \
         CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer); \
         CREATE TABLE s.hx (k integer PRIMARY KEY, x s.pr); \
         CREATE TABLE s.ix (k integer PRIMARY KEY, x integer); \
         CREATE TABLE s.da (k integer PRIMARY KEY, b integer[]); \
         CREATE TABLE s.dv (k integer PRIMARY KEY, v s.d); \
         CREATE FUNCTION s.dbl(a integer) RETURNS integer LANGUAGE sql AS 'SELECT a * 2'; \
         CREATE FUNCTION s.dd(a integer, b integer DEFAULT 1) RETURNS integer LANGUAGE sql AS 'SELECT a + b'; \
         CREATE FUNCTION s.fs(a integer) RETURNS SETOF integer LANGUAGE sql AS 'SELECT a UNION ALL SELECT a + 1'; \
         CREATE FUNCTION s.fx(p s.pr) RETURNS integer LANGUAGE sql AS 'SELECT (p).f1 + (p).f2'; \
         CREATE FUNCTION s.ov(a integer) RETURNS integer LANGUAGE sql AS 'SELECT 1'; \
         CREATE FUNCTION s.ov(a bigint) RETURNS integer LANGUAGE sql AS 'SELECT 2'; \
         CREATE FUNCTION s.ov2(a bigint) RETURNS integer LANGUAGE sql AS 'SELECT 2'; \
         CREATE FUNCTION s.ov2(a numeric) RETURNS integer LANGUAGE sql AS 'SELECT 3'; \
         CREATE PROCEDURE s.pp(a integer) LANGUAGE sql AS 'SELECT 1';";
    let mut w = Snail::open_writing(&written("field-notation-call", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.u VALUES (1, 'q', 1), (2, 'r', 2), (3, 's', 3)");
    rows(&mut w, "INSERT INTO s.hx VALUES (1, ROW(7, 8))");
    rows(&mut w, "INSERT INTO s.ix VALUES (1, 9)");
    rows(&mut w, "INSERT INTO s.da VALUES (1, '{1,1}'), (2, '{2,2}')");
    rows(&mut w, "INSERT INTO s.dv VALUES (1, 1), (2, 2)");
    rows(&mut w, "SET search_path = s, public");
    for (sql, want) in [
        ("SELECT (x).abs FROM s.ix", "9"),
        ("SELECT (x).abs + 1 FROM s.ix", "10"),
        ("SELECT k FROM s.ix WHERE (x).abs = 9", "1"),
        ("SELECT (x).abs FROM s.ix WHERE false", ""),
        ("SELECT (-3).abs", "3"),
        ("SELECT (w).upper FROM s.u ORDER BY id", "Q;R;S"),
        ("SELECT ('a'::varchar(3)).upper", "A"),
        ("SELECT (x).float8, (x).text, (x).numeric, (x).int8 FROM s.ix", "9|9|9|9"),
        ("SELECT (x).sum, (x).count FROM s.ix", "9|1"),
        ("SELECT (id).max, (w).min FROM s.u", "3|q"),
        ("SELECT (x).sum FROM s.ix GROUP BY k", "9"),
        ("SELECT (x).abs FROM s.ix GROUP BY (x).abs", "9"),
        ("SELECT (b).unnest FROM s.da ORDER BY 1", "1;1;2;2"),
        ("SELECT (b).cardinality FROM s.da ORDER BY k", "2;2"),
        ("SELECT (v).abs FROM s.dv ORDER BY k", "1;2"),
        ("SELECT ((x).f1).abs FROM s.hx", "7"),
        ("SELECT (x).abs.abs FROM s.ix", "9"),
        ("SELECT (x).pg_typeof FROM s.ix", "integer"),
        ("SELECT (x).dbl FROM s.ix", "18"),
        ("SELECT (u).dbl FROM (SELECT id AS u FROM s.u) q ORDER BY 1", "2;4;6"),
        ("SELECT (x).dd FROM s.ix", "10"),
        ("SELECT (x).fs FROM s.ix ORDER BY 1", "9;10"),
        ("SELECT (x).ov FROM s.ix", "1"),
        ("SELECT (1.5).ov2", "3"),
        ("SELECT (x).fx FROM s.hx", "15"),
    ] {
        let want: Vec<&str> = match want {
            "" => Vec::new(),
            w => w.split(';').collect(),
        };
        asked(&mut w, sql, &want);
    }
    let not_composite = |n: &str, t: &str| {
        (
            Some("42809"),
            format!("column notation .{n} applied to type {t}, which is not a composite type"),
        )
    };
    for (sql, want) in [
        ("SELECT (x).nosuch FROM s.ix", not_composite("nosuch", "integer")),
        ("SELECT (x).random FROM s.ix", not_composite("random", "integer")),
        ("SELECT (x).to_char FROM s.ix", not_composite("to_char", "integer")),
        ("SELECT (b).array_length FROM s.da", not_composite("array_length", "integer[]")),
        ("SELECT (x).ov2 FROM s.ix", not_composite("ov2", "integer")),
        ("SELECT (x).s FROM s.ix", not_composite("s", "integer")),
        ("SELECT ('a'::varchar(3)).f1", not_composite("f1", "character varying")),
        (
            "SELECT (x).ntile FROM s.ix",
            (Some("42809"), "window function ntile requires an OVER clause".to_string()),
        ),
        (
            "SELECT (x).pp FROM s.ix",
            (
                Some("42809"),
                "pp(integer) is a procedure\nHINT:  To call a procedure, use CALL.".to_string(),
            ),
        ),
        (
            "SELECT (x).abs FROM s.hx",
            (Some("42703"), "column \"abs\" not found in data type pr".to_string()),
        ),
        (
            "SELECT ntile(x) FROM s.ix",
            (Some("42809"), "window function ntile requires an OVER clause".to_string()),
        ),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), e.to_string()), want, "{sql}");
    }
    // With the file's schema off the path, its functions are not found.
    rows(&mut w, "SET search_path = public");
    let e = w.execute("SELECT (x).dbl FROM s.ix").err().expect("refused");
    assert_eq!((e.sqlstate(), e.to_string()), not_composite("dbl", "integer"));
}

#[test]
#[cfg(feature = "standalone")]
fn a_whole_row_s_notation_naming_no_column_is_a_call_on_the_row() {
    // A relation's name before a name no column of it bears, `A.B` relation first, `(A).B` where
    // no column in reach bears A, is a call of the function of that name on a table's whole row,
    // in a statement and in a view's question alike; refused as no column of the relation where no
    // routine takes it. As 18.6 answered (2026-12-13, `tmp/wrong39b/w414.probe`, `w415.probe`).
    let ddl = "CREATE SCHEMA s; \
         CREATE TYPE s.pr AS (f1 integer, f2 integer); \
         CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer); \
         CREATE TABLE s.hx (k integer PRIMARY KEY, x s.pr); \
         CREATE TABLE s.ix (k integer PRIMARY KEY, x integer); \
         CREATE FUNCTION s.fu(r s.u) RETURNS text LANGUAGE sql AS 'SELECT r.w || r.id';";
    let mut w = Snail::open_writing(&written("whole-row-notation", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.u VALUES (1, 'q', 1), (2, 'r', 2), (3, 's', 3)");
    rows(&mut w, "INSERT INTO s.hx VALUES (1, ROW(7, 8))");
    rows(&mut w, "INSERT INTO s.ix VALUES (1, 9)");
    rows(&mut w, "SET search_path = s, public");
    let each = "q1;r2;s3";
    for (sql, want) in [
        ("SELECT u.fu FROM s.u ORDER BY id", each),
        ("SELECT (u).fu FROM s.u ORDER BY id", each),
        ("SELECT (u.*).fu FROM s.u ORDER BY id", each),
        ("SELECT t.fu FROM s.u t ORDER BY id", each),
        ("SELECT (t).fu FROM s.u AS t ORDER BY id", each),
        ("SELECT s.u.fu FROM s.u ORDER BY id", each),
        ("SELECT id FROM s.u WHERE u.fu = 'r2'", "2"),
        ("SELECT id FROM s.u ORDER BY u.fu DESC", "3;2;1"),
        ("SELECT u.fu, count(*) FROM s.u GROUP BY u.fu ORDER BY 1", "q1|1;r2|1;s3|1"),
        ("SELECT (u).fu || 'z' FROM s.u ORDER BY id", "q1z;r2z;s3z"),
        ("SELECT upper(u.fu) FROM s.u ORDER BY id", "Q1;R2;S3"),
        ("SELECT u.fu FROM s.u JOIN s.ix ON true ORDER BY id", each),
        ("SELECT u.count FROM s.u", "3"),
        ("SELECT (u).count FROM s.u", "3"),
        ("SELECT u.id, u.fu FROM s.u ORDER BY 1", "1|q1;2|r2;3|s3"),
        ("SELECT (SELECT v.fu FROM s.u v WHERE v.id = ix.k) FROM s.ix", "q1"),
        ("SELECT ix.k FROM s.ix WHERE EXISTS (SELECT 1 FROM s.u WHERE u.fu = 'q1')", "1"),
        ("SELECT x.fu FROM s.u x ORDER BY id", each),
        ("SELECT (x).fu FROM s.u x ORDER BY id", each),
        ("SELECT k.fu FROM s.u k ORDER BY id", each),
        ("SELECT hx.x FROM s.hx", "(7,8)"),
    ] {
        asked(&mut w, sql, &want.split(';').collect::<Vec<_>>());
    }
    let none = |a: &str, b: &str| (Some("42703"), format!("column {a}.{b} does not exist"));
    for (sql, want) in [
        ("SELECT u.nosuch FROM s.u", none("u", "nosuch")),
        ("SELECT (u).nosuch FROM s.u", none("u", "nosuch")),
        ("SELECT (u.*).nosuch FROM s.u", none("u", "nosuch")),
        ("SELECT u.abs FROM s.u", none("u", "abs")),
        ("SELECT u.text FROM s.u", none("u", "text")),
        ("SELECT ix.fu FROM s.ix", none("ix", "fu")),
        ("SELECT (h).fx FROM s.hx AS h(k, x)", none("h", "fx")),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), e.to_string()), want, "{sql}");
    }
    // In a view's question, read as the view is made and as it is asked.
    rows(&mut w, "CREATE VIEW s.wa AS SELECT k, (x).abs AS a FROM s.ix");
    rows(&mut w, "CREATE VIEW s.wb AS SELECT u.fu AS f FROM s.u");
    rows(&mut w, "CREATE VIEW s.wc AS SELECT (u).fu AS f, (x).f1 FROM s.u, s.hx");
    asked(&mut w, "SELECT * FROM s.wa", &["1|9"]);
    asked(&mut w, "SELECT * FROM s.wb ORDER BY f", &["q1", "r2", "s3"]);
    asked(&mut w, "SELECT * FROM s.wc ORDER BY f", &["q1|7", "r2|7", "s3|7"]);
    // In a function's body, read as it is made.
    rows(
        &mut w,
        "CREATE FUNCTION s.gc(n integer) RETURNS SETOF text LANGUAGE sql AS \
         'SELECT u.fu FROM s.u WHERE id <= n ORDER BY id'",
    );
    rows(
        &mut w,
        "CREATE FUNCTION s.gd(n integer) RETURNS bigint LANGUAGE sql AS \
         'SELECT (x).sum FROM s.ix WHERE k <= n'",
    );
    asked(&mut w, "SELECT * FROM gc(2)", &["q1", "r2", "s3"]);
    asked(&mut w, "SELECT gd(5)", &["9"]);
}

#[test]
#[cfg(feature = "standalone")]
fn a_field_s_notation_takes_a_routine_whose_other_arguments_have_defaults() {
    // A field's notation names a routine where some form of it takes the value alone, its other
    // arguments defaulted or VARIADIC; chosen among forms by the ordinary rules, two alike refused
    // as no field. As 18.6 answered (2026-12-13, `tmp/wrong39b/w416.probe`).
    let ddl = "CREATE SCHEMA s; \
         CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer); \
         CREATE TABLE s.ix (k integer PRIMARY KEY, x integer); \
         CREATE FUNCTION s.dd(a integer, b integer DEFAULT 1) RETURNS integer LANGUAGE sql AS 'SELECT a + b'; \
         CREATE FUNCTION s.d3(a integer, b integer DEFAULT 1, c text DEFAULT 'z') RETURNS text LANGUAGE sql AS 'SELECT (a + b)::text || c'; \
         CREATE FUNCTION s.dz(a integer DEFAULT 5, b integer DEFAULT 1) RETURNS integer LANGUAGE sql AS 'SELECT a * 10 + b'; \
         CREATE FUNCTION s.tw(a integer) RETURNS text LANGUAGE sql AS 'SELECT ''int'''; \
         CREATE FUNCTION s.tw(a text) RETURNS text LANGUAGE sql AS 'SELECT ''text'''; \
         CREATE FUNCTION s.tx(a integer, b integer DEFAULT 0) RETURNS text LANGUAGE sql AS 'SELECT ''two'''; \
         CREATE FUNCTION s.tx(a integer) RETURNS text LANGUAGE sql AS 'SELECT ''one'''; \
         CREATE FUNCTION s.ty(a bigint) RETURNS text LANGUAGE sql AS 'SELECT ''big'''; \
         CREATE FUNCTION s.ty(a numeric) RETURNS text LANGUAGE sql AS 'SELECT ''num'''; \
         CREATE FUNCTION s.tz(a bigint, b integer DEFAULT 0) RETURNS text LANGUAGE sql AS 'SELECT ''bd'''; \
         CREATE FUNCTION s.tz(a numeric) RETURNS text LANGUAGE sql AS 'SELECT ''num'''; \
         CREATE FUNCTION s.p2(a integer, b integer) RETURNS integer LANGUAGE sql AS 'SELECT 2';";
    let mut w = Snail::open_writing(&written("field-notation-defaults", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.u VALUES (1, 'q', 1), (2, 'r', 2), (3, 's', 3)");
    rows(&mut w, "INSERT INTO s.ix VALUES (1, 9)");
    rows(&mut w, "SET search_path = s, public");
    for (sql, want) in [
        ("SELECT (x).dd FROM s.ix", "10"),
        ("SELECT (x).d3 FROM s.ix", "10z"),
        ("SELECT (x).dz FROM s.ix", "91"),
        ("SELECT (x).tw FROM s.ix", "int"),
        ("SELECT (w).tw FROM s.u ORDER BY id", "text;text;text"),
        ("SELECT ('a'::varchar).tw", "text"),
        ("SELECT (x).concat FROM s.ix", "9"),
        ("SELECT (x).num_nulls FROM s.ix", "0"),
        ("SELECT (x).json_build_array FROM s.ix", "[9]"),
        ("SELECT (w).format FROM s.u ORDER BY id", "q;r;s"),
    ] {
        asked(&mut w, sql, &want.split(';').collect::<Vec<_>>());
    }
    let not_composite = |n: &str, t: &str| {
        (
            Some("42809"),
            format!("column notation .{n} applied to type {t}, which is not a composite type"),
        )
    };
    for (sql, want) in [
        ("SELECT (1.5).tw", not_composite("tw", "numeric")),
        ("SELECT (x).tx FROM s.ix", not_composite("tx", "integer")),
        ("SELECT (x).ty FROM s.ix", not_composite("ty", "integer")),
        ("SELECT (x::smallint).ty FROM s.ix", not_composite("ty", "smallint")),
        ("SELECT (x).tz FROM s.ix", not_composite("tz", "integer")),
        ("SELECT (x).p2 FROM s.ix", not_composite("p2", "integer")),
        ("SELECT (w).concat_ws FROM s.u", not_composite("concat_ws", "text")),
        ("SELECT (x).generate_series FROM s.ix", not_composite("generate_series", "integer")),
        (
            "SELECT ('{1,2}'::int[]).array_to_string",
            not_composite("array_to_string", "integer[]"),
        ),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), e.to_string()), want, "{sql}");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_from_call_s_subquery_argument_is_typed_by_its_one_column() {
    // A FROM call's scalar subquery argument typed by its one column, so the call's columns are
    // known: a VALUES list's record column of one of those names is ambiguous, not refused as no
    // registered type. As 18.6 answered (2026-12-13, `tmp/wrong39/w413.probe`).
    let ddl = "CREATE SCHEMA s; \
         CREATE TYPE s.pr AS (f1 integer, f2 integer); \
         CREATE TABLE s.hx (k integer PRIMARY KEY, x s.pr); \
         CREATE TABLE s.tv (k integer PRIMARY KEY, t tsvector);";
    let mut w = Snail::open_writing(&written("call-subquery-typed", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.hx VALUES (1, ROW(7, 8))");
    rows(&mut w, "INSERT INTO s.tv VALUES (1, 'a:1 b:2')");
    let ambiguous = |n: &str| (Some("42702"), format!("column reference \"{n}\" is ambiguous"));
    for (sql, want) in [
        (
            "SELECT (f1).a FROM (VALUES (ROW(1,2))) v(f1), s.hx h, unnest((SELECT array_agg(x) FROM s.hx)) u",
            ambiguous("f1"),
        ),
        (
            "SELECT (f1).a FROM (VALUES (ROW(1,2))) v(f1), ROWS FROM (unnest((SELECT array_agg(x) FROM s.hx))) u",
            ambiguous("f1"),
        ),
        (
            "SELECT (f2).a FROM (VALUES (ROW(1,2))) v(f2), jsonb_populate_record((SELECT x FROM s.hx), '{}') j",
            ambiguous("f2"),
        ),
        (
            "SELECT (lexeme).a FROM (VALUES (ROW(1,2))) v(lexeme), unnest((SELECT t FROM s.tv)) u",
            ambiguous("lexeme"),
        ),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), e.to_string()), want, "{sql}");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_from_call_s_scalar_subquery_argument_is_read_once() {
    // A FROM call's scalar subquery argument read as a scalar subquery is: once, NULL where it
    // gives no row, refused where it gives two, over the row before the call where it reads one.
    // As 18.6 answered (2026-12-13, `tmp/wrong39b/r630.probe`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.ix (k integer PRIMARY KEY, x integer);";
    let mut w = Snail::open_writing(&written("call-subquery-read", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.ix VALUES (1, 9)");
    for (sql, want) in [
        ("SELECT * FROM unnest((SELECT ARRAY[1,2])) u", "1;2"),
        ("SELECT * FROM unnest((SELECT array_agg(x) FROM s.ix)) u", "9"),
        ("SELECT * FROM generate_series(1, (SELECT max(x) FROM s.ix) - 7) g", "1;2"),
        ("SELECT * FROM generate_series((SELECT 1), 3) g", "1;2;3"),
        ("SELECT u.* FROM s.ix i, unnest((SELECT ARRAY[i.x, 2])) u", "9;2"),
        (
            "SELECT * FROM unnest((SELECT ARRAY[1,2]), (SELECT ARRAY['a','b','c'])) u(a, b)",
            "1|a;2|b;NULL|c",
        ),
        (
            "SELECT * FROM ROWS FROM (unnest((SELECT ARRAY[1,2])), generate_series(1, (SELECT 3))) r",
            "1|1;2|2;NULL|3",
        ),
        ("SELECT count(*) FROM generate_series(1, (SELECT 4)) WITH ORDINALITY g", "4"),
    ] {
        asked(&mut w, sql, &want.split(';').collect::<Vec<_>>());
    }
    asked(&mut w, "SELECT * FROM unnest((SELECT ARRAY[1,2] WHERE false)) u", &[]);
    let e = w
        .execute("SELECT * FROM unnest((SELECT ARRAY[1,2] UNION ALL SELECT ARRAY[3])) u")
        .err()
        .expect("refused");
    assert_eq!(
        (e.sqlstate(), e.to_string().as_str()),
        (Some("21000"), "more than one row returned by a subquery used as an expression")
    );
}

#[test]
#[cfg(feature = "standalone")]
fn a_values_list_names_its_types_and_reads_no_relation_beside_it() {
    // VALUES types that cannot be matched name a composite of the file as the search path finds it;
    // a VALUES list not LATERAL reads no relation beside it in its FROM, a name only one of them
    // bears refused as no column, before any record it makes. As 18.6 answered (2026-12-13,
    // `tmp/wrong39/o263.probe`).
    let ddl = "CREATE SCHEMA s; \
         CREATE TYPE s.pr AS (f1 integer, f2 integer); \
         CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer);";
    let mut w = Snail::open_writing(&written("values-beside", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.u VALUES (1, 'q', 1), (2, 'r', 2), (3, 's', 3)");
    rows(&mut w, "SET search_path = s, public");
    let lateral = "\nDETAIL:  There is a column named \"id\" in table \"u\", but it cannot be \
                   referenced from this part of the query.\nHINT:  To reference that column, you \
                   must mark this subquery with LATERAL.";
    for (sql, code, words) in [
        (
            "SELECT (x).f1 FROM (VALUES (ROW(1, 2)::s.pr), (ROW(3, 4))) v(x)",
            "42804",
            "VALUES types pr and record cannot be matched".to_string(),
        ),
        (
            "SELECT * FROM (VALUES (ROW(1, 2)::s.pr), (1)) v(x)",
            "42804",
            "VALUES types pr and integer cannot be matched".to_string(),
        ),
        (
            "SELECT (x).f1 FROM (VALUES (ROW(id, w))) v(x), s.u",
            "42703",
            "column \"id\" does not exist".to_string(),
        ),
        (
            "SELECT (x).f1 FROM s.u, (VALUES (ROW(id, w))) v(x)",
            "42703",
            format!("column \"id\" does not exist{lateral}"),
        ),
        ("SELECT x FROM s.u, (VALUES (id)) v(x)", "42703", format!("column \"id\" does not exist{lateral}")),
        (
            "SELECT (x).f1 FROM (VALUES (ROW(u.id, w))) v(x), s.u",
            "42P01",
            "missing FROM-clause entry for table \"u\"".to_string(),
        ),
        (
            "SELECT (x).f1 FROM (VALUES (ROW(nosuch, 1))) v(x)",
            "42703",
            "column \"nosuch\" does not exist".to_string(),
        ),
        (
            "SELECT (x).f1 FROM s.u, LATERAL (VALUES (ROW(id, w))) v(x)",
            "42809",
            "record type has not been registered".to_string(),
        ),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), e.to_string()), (Some(code), words), "{sql}");
    }
    asked(&mut w, "SELECT x FROM s.u, LATERAL (VALUES (id)) v(x) ORDER BY 1", &["1", "2", "3"]);
    rows(&mut w, "SET search_path = public");
    let e = w
        .execute("SELECT (x).f1 FROM (VALUES (ROW(1, 2)::s.pr), (ROW(3, 4))) v(x)")
        .err()
        .expect("refused");
    assert_eq!(e.to_string(), "VALUES types s.pr and record cannot be matched");
}

#[test]
#[cfg(feature = "standalone")]
fn explain_refuses_what_18_6_s_planner_folds() {
    // EXPLAIN without ANALYZE refuses a constant part of the question 18.6's planner folds and
    // fails on, wherever it stands, before the snail's own refusal; a part reading a column, a
    // volatile call or a CASE's arm is not folded. As 18.6 answered (2026-12-13,
    // `tmp/wrong39/o279.probe`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer);";
    let mut w = Snail::open_writing(&written("explain-folds", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.u VALUES (1, 'q', 1)");
    let zero = (Some("22012"), "division by zero".to_string());
    for (sql, want) in [
        ("EXPLAIN SELECT 1/0", zero.clone()),
        ("EXPLAIN SELECT 1/0 FROM s.u", zero.clone()),
        ("EXPLAIN SELECT * FROM s.u WHERE id = 1/0", zero.clone()),
        ("EXPLAIN SELECT 1/0 WHERE false", zero.clone()),
        ("EXPLAIN VALUES (1/0)", zero.clone()),
        ("EXPLAIN SELECT * FROM generate_series(1, 1/0)", zero.clone()),
        ("EXPLAIN WITH w AS (SELECT 1/0 AS x) SELECT * FROM w", zero.clone()),
        ("EXPLAIN SELECT (SELECT 1/0)", zero.clone()),
        ("EXPLAIN UPDATE s.u SET n = 1/0", zero.clone()),
        ("EXPLAIN SELECT 2147483647 + 1", (Some("22003"), "integer out of range".to_string())),
        (
            "EXPLAIN SELECT sqrt(-1)",
            (Some("2201F"), "cannot take square root of a negative number".to_string()),
        ),
        (
            "EXPLAIN SELECT lower(1/0)",
            (
                Some("42883"),
                "function lower(integer) does not exist\nHINT:  No function matches the given \
                 name and argument types. You might need to add explicit type casts."
                    .to_string(),
            ),
        ),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), e.to_string()), want, "{sql}");
    }
    // Not folded: a volatile call's, and a CASE's arm a constant test does not take, priced.
    for sql in [
        "EXPLAIN SELECT random()/0",
        "EXPLAIN SELECT CASE WHEN false THEN 1/0 END",
    ] {
        assert!(w.execute(sql).is_ok(), "{sql}");
    }
    assert!(w.execute("EXPLAIN SELECT count(*) FROM s.u").is_ok());
}

#[cfg(feature = "standalone")]
#[test]
fn a_call_18_6_inlines_of_a_body_made_unread_is_refused_before_any_row_and_a_strict_call_of_null_answers_null_as_18_6() {
    // As 18.6 answered each on 28818 (2026-12-13, `tmp/p35i/i1.sql`, `i1b.sql`, `i1c.sql`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t (id integer PRIMARY KEY, g integer, v integer, w text);";
    let path = written("inlined-unread", ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "SET check_function_bodies = off");
    for st in [
        "CREATE FUNCTION s.z1() RETURNS int LANGUAGE sql AS 'SELECT nope'",
        "CREATE FUNCTION s.z2() RETURNS int LANGUAGE sql AS 'SELEC 1'",
        "CREATE FUNCTION s.z3() RETURNS SETOF int LANGUAGE sql AS 'SELEC 1'",
        "CREATE FUNCTION s.z9() RETURNS int LANGUAGE sql AS 'SELECT count(*)::int FROM s.nosuch'",
        "CREATE FUNCTION s.a7() RETURNS int LANGUAGE sql AS 'SELECT (SELECT id, w FROM s.t)'",
        "CREATE FUNCTION s.z10(a int) RETURNS int LANGUAGE sql STRICT AS 'SELEC 1'",
        "CREATE FUNCTION s.z11() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'SELEC 1'",
        "CREATE FUNCTION s.z13() RETURNS int LANGUAGE sql AS 'SELECT ''a''::text'",
        "CREATE FUNCTION s.z14() RETURNS int LANGUAGE sql AS 'SELECT nope; SELECT 1'",
        "CREATE FUNCTION s.z16() RETURNS int LANGUAGE sql IMMUTABLE AS 'SELEC 1'",
        "CREATE FUNCTION s.z20(a int) RETURNS int LANGUAGE sql STRICT IMMUTABLE AS 'SELEC 1'",
        "CREATE FUNCTION s.z21() RETURNS int LANGUAGE sql AS 'SELECT nope FROM s.t'",
        "CREATE FUNCTION s.z24(a int, b int) RETURNS int LANGUAGE sql STRICT AS 'SELEC 1'",
        "CREATE FUNCTION s.m1() RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT nope'",
        "CREATE FUNCTION s.q1() RETURNS int LANGUAGE sql AS 'SELECT t.nope FROM s.t'",
        "CREATE FUNCTION s.q2() RETURNS int LANGUAGE sql AS 'SELECT x.nope FROM s.t'",
        "CREATE FUNCTION s.n1(a int DEFAULT 1) RETURNS int LANGUAGE sql AS 'SELEC 1'",
    ] {
        rows(&mut w, st);
    }
    let ctx = |why: &str, f: &str, stage: &str| format!("{why}\nCONTEXT:  SQL function \"{f}\" {stage}");
    let selec = "syntax error at or near \"SELEC\"";
    let nope = "column \"nope\" does not exist";
    // Over no rows, and again over two.
    for filled in [false, true] {
        for (sql, want) in [
            ("SELECT s.z1() FROM s.t", ctx(nope, "z1", "during inlining")),
            ("SELECT s.z2() FROM s.t WHERE false", ctx(selec, "z2", "during inlining")),
            ("SELECT s.z9() FROM s.t", ctx("relation \"s.nosuch\" does not exist", "z9", "during inlining")),
            ("SELECT s.a7() FROM s.t", ctx("subquery must return only one column", "a7", "during inlining")),
            (
                "SELECT s.z13() FROM s.t",
                ctx(
                    "return type mismatch in function declared to return integer\nDETAIL:  Actual return type is text.",
                    "z13",
                    "during inlining",
                ),
            ),
            ("SELECT s.z16() FROM s.t", ctx(selec, "z16", "during startup")),
            ("SELECT s.m1() FROM s.t WHERE false", ctx(nope, "m1", "statement 1")),
            ("SELECT s.z20(1)", ctx(selec, "z20", "during startup")),
            ("SELECT s.z21() FROM s.t", ctx(nope, "z21", "during inlining")),
            ("SELECT s.q1() FROM s.t", ctx("column t.nope does not exist", "q1", "during inlining")),
            ("SELECT s.q2() FROM s.t", ctx("missing FROM-clause entry for table \"x\"", "q2", "during inlining")),
            ("SELECT s.n1(a => 2) FROM s.t WHERE false", ctx(selec, "n1", "during inlining")),
            ("SELECT s.z10(v) FROM s.t", ctx(selec, "z10", "during inlining")),
            ("SELECT s.z10((SELECT NULL::int))", ctx(selec, "z10", "during inlining")),
            ("SELECT 1 WHERE s.z2() = 1 AND false", ctx(selec, "z2", "during inlining")),
            ("SELECT id FROM s.t ORDER BY s.z2()", ctx(selec, "z2", "during inlining")),
            ("SELECT count(s.z2()) FROM s.t", ctx(selec, "z2", "during inlining")),
            ("UPDATE s.t SET g = s.z2()", ctx(selec, "z2", "during inlining")),
            ("DELETE FROM s.t WHERE g = s.z2()", ctx(selec, "z2", "during inlining")),
        ] {
            assert_eq!(unplaced(&refused(&mut w, sql)), want, "{sql}");
        }
        // Folded away first, or never inlined: nothing refused.
        for (sql, want) in [
            ("SELECT 1 WHERE false AND s.z2() = 1", &[][..]),
            ("SELECT CASE WHEN false THEN s.z2() END", &["NULL"][..]),
            ("SELECT coalesce(1, s.z2())", &["1"][..]),
            ("WITH c AS (SELECT s.z2()) SELECT 1", &["1"][..]),
            ("SELECT s.z10(NULL)", &["NULL"][..]),
            ("SELECT s.z10(NULL + 1)", &["NULL"][..]),
            ("SELECT s.z10(NULLIF(1, 1))", &["NULL"][..]),
            ("SELECT s.z10(a := NULL)", &["NULL"][..]),
            ("SELECT s.z20(NULL)", &["NULL"][..]),
        ] {
            asked(&mut w, sql, want);
        }
        let none_or_two = |v: &'static str| if filled { vec![v; 2] } else { Vec::new() };
        asked(&mut w, "SELECT s.z24(NULL, v) FROM s.t", &none_or_two("NULL"));
        asked(&mut w, "SELECT 1 FROM s.t WHERE EXISTS (SELECT s.z2())", &none_or_two("1"));
        if !filled {
            for sql in ["SELECT s.z3() FROM s.t", "SELECT s.z11() FROM s.t", "SELECT s.z14() FROM s.t"] {
                asked(&mut w, sql, &[]);
            }
            rows(&mut w, "INSERT INTO s.t VALUES (1, 1, NULL, 'a'), (2, 2, 2, 'b')");
        }
    }
}

#[cfg(feature = "standalone")]
#[test]
fn a_body_refused_as_it_runs_or_as_it_is_made_gives_18_6_s_context() {
    // As 18.6 answered each on 28818 (2026-12-13, `tmp/p35i/i2.sql`, `i2c.sql`, `i3.sql`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t (id integer PRIMARY KEY, g integer, v integer, w text);";
    let path = written("statement-context", ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "INSERT INTO s.t VALUES (1, 1, NULL, 'a'), (2, 2, 2, 'b')");
    rows(&mut w, "SET check_function_bodies = off");
    for st in [
        "CREATE FUNCTION s.d9() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'SELECT count(*)::int FROM s.nosuch'",
        "CREATE FUNCTION s.d7() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'SELECT (SELECT id, w FROM s.t)'",
        "CREATE FUNCTION s.d0() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'SELECT 1/0'",
        "CREATE FUNCTION s.q0() RETURNS int LANGUAGE sql AS 'SELECT count(*)::int / 0 FROM s.t'",
        "CREATE FUNCTION s.st9() RETURNS SETOF int LANGUAGE sql AS 'SELECT count(*)::int FROM s.nosuch'",
        "CREATE FUNCTION s.w9() RETURNS int LANGUAGE sql SET work_mem = '4MB' AS 'SELECT count(*)::int FROM s.nosuch'",
        "CREATE FUNCTION s.two() RETURNS int LANGUAGE sql AS 'SELECT 1; SELECT count(*)::int FROM s.nosuch'",
        "CREATE FUNCTION s.outer9() RETURNS int LANGUAGE sql AS 'SELECT s.d9() FROM s.t LIMIT 1'",
        "CREATE FUNCTION s.im0() RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT 1/0'",
        "CREATE PROCEDURE s.p9() LANGUAGE sql AS 'SELECT count(*)::int FROM s.nosuch'",
        "CREATE PROCEDURE s.p2() LANGUAGE sql AS 'SELECT 1; SELECT count(*) FROM s.nosuch'",
        "CREATE PROCEDURE s.p3() LANGUAGE sql AS 'SELECT 1/0'",
        "CREATE FUNCTION s.st0() RETURNS SETOF int LANGUAGE sql AS 'SELECT 1/0'",
        "CREATE FUNCTION s.vo0() RETURNS int LANGUAGE sql AS 'SELECT 1/0'",
        "CREATE FUNCTION s.wr1() RETURNS int LANGUAGE sql AS 'INSERT INTO s.nosuch VALUES (1) RETURNING 1'",
    ] {
        rows(&mut w, st);
    }
    let at = |why: &str, f: &str, n: usize| format!("{why}\nCONTEXT:  SQL function \"{f}\" statement {n}");
    let nosuch = "relation \"s.nosuch\" does not exist";
    let zero = "division by zero";
    for (sql, want) in [
        ("SELECT s.d9() FROM s.t", at(nosuch, "d9", 1)),
        ("SELECT s.d7() FROM s.t", at("subquery must return only one column", "d7", 1)),
        ("SELECT s.d0() FROM s.t", at(zero, "d0", 1)),
        ("SELECT s.q0()", at(zero, "q0", 1)),
        ("SELECT s.st9()", at(nosuch, "st9", 1)),
        ("SELECT * FROM s.st9()", at(nosuch, "st9", 1)),
        ("SELECT s.w9()", at(nosuch, "w9", 1)),
        ("SELECT s.two()", at(nosuch, "two", 2)),
        ("SELECT s.outer9()", format!("{}\nSQL function \"outer9\" statement 1", at(nosuch, "d9", 1))),
        ("SELECT s.im0()", at(zero, "im0", 1)),
        ("CALL s.p9()", at(nosuch, "p9", 1)),
        ("CALL s.p2()", at(nosuch, "p2", 2)),
        ("CALL s.p3()", at(zero, "p3", 1)),
        ("SELECT * FROM s.st0()", at(zero, "st0", 1)),
        ("SELECT s.vo0() FROM s.t", format!("{zero}\nCONTEXT:  SQL function \"vo0\" during inlining")),
        ("SELECT s.wr1()", format!("{nosuch}\nCONTEXT:  SQL function \"wr1\" during inlining")),
    ] {
        assert_eq!(unplaced(&refused(&mut w, sql)), want, "{sql}");
    }
    // Made with the check on: a body refused for what it returns names its routine; one that does
    // not parse refused in 18.6's words, held here without the LINE it places.
    rows(&mut w, "SET check_function_bodies = on");
    let made = |why: &str, f: &str| format!("return type mismatch in function declared to return {why}\nCONTEXT:  SQL function \"{f}\"");
    let last = "integer\nDETAIL:  Function's final statement must be SELECT or INSERT/UPDATE/DELETE/MERGE RETURNING.";
    for (sql, want) in [
        ("CREATE FUNCTION s.c3() RETURNS int LANGUAGE sql AS 'SELECT ''a''::text'", made("integer\nDETAIL:  Actual return type is text.", "c3")),
        ("CREATE FUNCTION s.c6() RETURNS int LANGUAGE sql AS 'SELECT id, w FROM s.t'", made("integer\nDETAIL:  Final statement must return exactly one column.", "c6")),
        ("CREATE FUNCTION s.c7() RETURNS int LANGUAGE sql AS 'DELETE FROM s.t'", made(last, "c7")),
        ("CREATE FUNCTION s.c8() RETURNS int LANGUAGE sql BEGIN ATOMIC END", made(last, "c8")),
        ("CREATE FUNCTION s.e1() RETURNS int LANGUAGE sql AS ''", made(last, "e1")),
        ("CREATE FUNCTION s.e2() RETURNS int LANGUAGE sql AS ' '", made(last, "e2")),
        ("CREATE FUNCTION s.e5() RETURNS int LANGUAGE sql AS '-- nothing'", made(last, "e5")),
        ("CREATE FUNCTION s.fd() RETURNS int4range LANGUAGE sql RETURN 'b'", made("int4range\nDETAIL:  Actual return type is text.", "fd")),
        ("CREATE FUNCTION s.e10(OUT b integer, OUT c text) RETURNS record LANGUAGE sql RETURN 1", made("record\nDETAIL:  Final statement returns too few columns.", "e10")),
        ("CREATE PROCEDURE s.pr(OUT a int) LANGUAGE sql AS 'SELECT ''x''::text'", made("record\nDETAIL:  Final statement returns text instead of integer at column 1.", "pr")),
        ("CREATE FUNCTION s.b11() RETURNS integer LANGUAGE sql AS 'SELEC 1'", "syntax error at or near \"SELEC\"".to_string()),
        ("CREATE FUNCTION s.b12() RETURNS integer LANGUAGE sql AS 'SELECT ''abc'", "unterminated quoted string at or near \"'abc\"".to_string()),
    ] {
        assert_eq!(unplaced(&refused(&mut w, sql)), want, "{sql}");
    }
    rows(&mut w, "CREATE FUNCTION s.e3() RETURNS void LANGUAGE sql AS ''");
    rows(&mut w, "CREATE PROCEDURE s.e4() LANGUAGE sql AS ''");
}

#[cfg(feature = "standalone")]
#[test]
fn a_body_refused_where_it_names_a_place_gives_18_6_s_line_and_query() {
    // As 18.6 refused each on 28818 (2026-12-13, `tmp/p35i/i6.sql`, answers `i6.pg`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t (id integer PRIMARY KEY, g integer, v integer, w text);";
    let mut w = Snail::open_writing(&written("placed", ddl)).unwrap();
    rows(&mut w, "SET check_function_bodies = off");
    for made in [
        "CREATE FUNCTION s.d1() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'SELECT nope'",
        "CREATE FUNCTION s.d2() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'SELEC 1'",
        "CREATE FUNCTION s.s1() RETURNS SETOF int LANGUAGE sql AS 'SELECT nope'",
        "CREATE FUNCTION s.t1() RETURNS int LANGUAGE sql AS 'SELECT 1; SELECT nope'",
        "CREATE PROCEDURE s.p1() LANGUAGE sql AS 'SELEC 1'",
        "CREATE FUNCTION s.i1() RETURNS int LANGUAGE sql AS 'SELECT nope'",
        "CREATE FUNCTION s.i2() RETURNS int LANGUAGE sql AS 'SELECT count(*)::int FROM s.nosuch'",
        "CREATE FUNCTION s.i3() RETURNS int LANGUAGE sql AS 'SELECT s.nofn(1)'",
        "CREATE FUNCTION s.i4() RETURNS int LANGUAGE sql AS 'SELECT x.a'",
        "CREATE FUNCTION s.i5() RETURNS int LANGUAGE sql AS 'SELECT (SELECT id, w FROM s.t)'",
        "CREATE FUNCTION s.i6() RETURNS int LANGUAGE sql AS 'SELECT 1 +'",
        "CREATE FUNCTION s.i7() RETURNS text LANGUAGE sql AS 'SELECT ''abc'",
        "CREATE FUNCTION s.i9() RETURNS int LANGUAGE sql AS 'SELECT 1111111111 + 2222222222 + 3333333333 + 4444444444 + 5555555555 + nope + 66666666666 + 7777777777 + 88888888888'",
        "CREATE FUNCTION s.o1() RETURNS int LANGUAGE sql AS 'SELECT s.i1() + nope2'",
        "CREATE FUNCTION s.o2() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'SELECT s.d1()'",
        "CREATE FUNCTION s.i10() RETURNS int LANGUAGE sql AS 'SELECT 1/0'",
        "CREATE FUNCTION s.i11() RETURNS int LANGUAGE sql AS 'SELECT ''a'' + 1'",
        "CREATE FUNCTION s.k1(a int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT a + nope'",
        "CREATE FUNCTION s.i8() RETURNS int LANGUAGE sql AS 'SELECT 1\n  + nope'",
    ] {
        rows(&mut w, made);
    }
    rows(&mut w, "SET check_function_bodies = on");
    for (asked, want) in [
        (
            "SELECT s.d1()",
            "column \"nope\" does not exist\nLINE 1: SELECT nope\n               ^\nQUERY:  SELECT nope\nCONTEXT:  SQL function \"d1\" statement 1",
        ),
        (
            "SELECT s.d2()",
            "syntax error at or near \"SELEC\"\nLINE 1: SELEC 1\n        ^\nQUERY:  SELEC 1\nCONTEXT:  SQL function \"d2\" during startup",
        ),
        (
            "SELECT s.s1()",
            "column \"nope\" does not exist\nLINE 1: SELECT nope\n               ^\nQUERY:  SELECT nope\nCONTEXT:  SQL function \"s1\" statement 1",
        ),
        (
            "SELECT s.t1()",
            "column \"nope\" does not exist\nLINE 1: SELECT 1; SELECT nope\n                         ^\nQUERY:  SELECT 1; SELECT nope\nCONTEXT:  SQL function \"t1\" statement 2",
        ),
        (
            "CALL s.p1()",
            "syntax error at or near \"SELEC\"\nLINE 1: SELEC 1\n        ^\nQUERY:  SELEC 1\nCONTEXT:  SQL function \"p1\" during startup",
        ),
        (
            "SELECT s.i1()",
            "column \"nope\" does not exist\nLINE 1: SELECT nope\n               ^\nQUERY:  SELECT nope\nCONTEXT:  SQL function \"i1\" during inlining",
        ),
        (
            "SELECT s.i2()",
            "relation \"s.nosuch\" does not exist\nLINE 1: SELECT count(*)::int FROM s.nosuch\n                                  ^\nQUERY:  SELECT count(*)::int FROM s.nosuch\nCONTEXT:  SQL function \"i2\" during inlining",
        ),
        (
            "SELECT s.i4()",
            "missing FROM-clause entry for table \"x\"\nLINE 1: SELECT x.a\n               ^\nQUERY:  SELECT x.a\nCONTEXT:  SQL function \"i4\" during inlining",
        ),
        (
            "SELECT s.i5()",
            "subquery must return only one column\nLINE 1: SELECT (SELECT id, w FROM s.t)\n               ^\nQUERY:  SELECT (SELECT id, w FROM s.t)\nCONTEXT:  SQL function \"i5\" during inlining",
        ),
        (
            "SELECT s.i6()",
            "syntax error at end of input\nLINE 1: SELECT 1 +\n                  ^\nQUERY:  SELECT 1 +\nCONTEXT:  SQL function \"i6\" during inlining",
        ),
        (
            "SELECT s.i7()",
            "unterminated quoted string at or near \"'abc\"\nLINE 1: SELECT 'abc\n               ^\nQUERY:  SELECT 'abc\nCONTEXT:  SQL function \"i7\" during inlining",
        ),
        (
            "SELECT s.i8()",
            "column \"nope\" does not exist\nLINE 2:   + nope\n            ^\nQUERY:  SELECT 1\n  + nope\nCONTEXT:  SQL function \"i8\" during inlining",
        ),
        (
            "SELECT s.i9()",
            "column \"nope\" does not exist\nLINE 1: ...22222222 + 3333333333 + 4444444444 + 5555555555 + nope + 666...\n                                                             ^\nQUERY:  SELECT 1111111111 + 2222222222 + 3333333333 + 4444444444 + 5555555555 + nope + 66666666666 + 7777777777 + 88888888888\nCONTEXT:  SQL function \"i9\" during inlining",
        ),
        (
            "SELECT s.o1()",
            "column \"nope2\" does not exist\nLINE 1: SELECT s.i1() + nope2\n                        ^\nQUERY:  SELECT s.i1() + nope2\nCONTEXT:  SQL function \"o1\" during inlining",
        ),
        (
            "SELECT s.o2()",
            "column \"nope\" does not exist\nLINE 1: SELECT nope\n               ^\nQUERY:  SELECT nope\nCONTEXT:  SQL function \"d1\" statement 1\nSQL function \"o2\" statement 1",
        ),
        (
            "SELECT s.i10()",
            "division by zero\nCONTEXT:  SQL function \"i10\" during inlining",
        ),
        (
            "SELECT s.i11()",
            "invalid input syntax for type integer: \"a\"\nLINE 1: SELECT 'a' + 1\n               ^\nQUERY:  SELECT 'a' + 1\nCONTEXT:  SQL function \"i11\" during inlining",
        ),
        (
            "SELECT s.k1(1)",
            "column \"nope\" does not exist\nLINE 1: SELECT a + nope\n                   ^\nQUERY:  SELECT a + nope\nCONTEXT:  SQL function \"k1\" statement 1",
        ),
        (
            "SELECT s.i1() FROM s.t",
            "column \"nope\" does not exist\nLINE 1: SELECT nope\n               ^\nQUERY:  SELECT nope\nCONTEXT:  SQL function \"i1\" during inlining",
        ),
    ] {
        assert_eq!(refused(&mut w, asked), want, "{asked}");
    }
}

#[cfg(feature = "standalone")]
#[test]
fn a_table_s_ddl_holds_its_procedures_as_it_holds_its_functions() {
    // As 18.6 loaded `out`'s DDL on 28818 (2026-12-13, `tmp/p35i/k4.ddl`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t (id integer PRIMARY KEY, g integer, v integer, w text);";
    let path = written("procedure-kept", ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    let q2 = "CREATE PROCEDURE s.q2(a int) LANGUAGE sql AS 'INSERT INTO s.t VALUES (a, a)'";
    rows(&mut w, q2);
    rows(&mut w, "SET check_function_bodies = off");
    let q1 = "CREATE PROCEDURE s.q1() LANGUAGE sql AS 'SELECT nope'";
    rows(&mut w, q1);
    rows(&mut w, "SET check_function_bodies = on");
    let kept = w.catalog.ddl_of("s.t").unwrap();
    assert!(kept.contains(&format!("{q2};\n")), "{kept}");
    let off = format!("SET check_function_bodies = off;\n{q1};\nRESET check_function_bodies;");
    assert!(kept.contains(&off), "{kept}");
    // Read back, each called as before.
    let again = written("procedure-kept-again", &kept);
    let mut w = Snail::open_writing(&again).unwrap();
    rows(&mut w, "CALL s.q2(4)");
    asked(&mut w, "SELECT id, g FROM s.t", &["4|4"]);
    let e = refused(&mut w, "CALL s.q1()");
    assert!(e.starts_with("column \"nope\" does not exist"), "{e}");
}

#[test]
#[cfg(feature = "standalone")]
fn explain_folds_a_case_s_arms_as_18_6_s_planner_does() {
    // A CASE's tests folded in turn: a constant false or NULL test leaves its arm unread, a true
    // one reads its arm and none after, any other reads its arm and goes on, then the ELSE. As
    // 18.6 answered (2026-12-13, `tmp/wrong39b/o281.probe`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.ix (k integer PRIMARY KEY, x integer);";
    let mut w = Snail::open_writing(&written("explain-case-folds", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.ix VALUES (1, 9)");
    for sql in [
        "EXPLAIN SELECT CASE WHEN false THEN 1 ELSE 1/0 END",
        "EXPLAIN SELECT CASE WHEN random() > 2 THEN 1 ELSE 1/0 END",
        "EXPLAIN SELECT CASE WHEN 1/0 = 1 THEN 1 END",
        "EXPLAIN SELECT CASE WHEN random() > 2 THEN 1/0 END",
        "EXPLAIN SELECT x FROM s.ix WHERE x = CASE WHEN false THEN 1 ELSE 1/0 END",
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        let zero = (Some("22012"), "division by zero");
        assert_eq!((e.sqlstate(), e.to_string().as_str()), zero, "{sql}");
    }
    for sql in [
        "EXPLAIN SELECT CASE WHEN true THEN 1 ELSE 1/0 END",
        "EXPLAIN SELECT CASE 1 WHEN 2 THEN 1/0 ELSE 3 END",
        "EXPLAIN SELECT CASE 1 WHEN 1 THEN 3 ELSE 1/0 END",
        "EXPLAIN SELECT CASE WHEN NULL THEN 1/0 ELSE 2 END",
    ] {
        asked(&mut w, sql, &["Result  (cost=0.00..0.01 rows=1 width=4)"]);
    }
}

#[test]
#[cfg(feature = "standalone")]
fn explain_plans_a_question_on_no_table_as_18_6_s_one_result() {
    // A question reading no table planned as 18.6 plans it: one Result, priced by the calls left
    // once folded, its width its items' types'. As 18.6 answered (2026-12-13,
    // `tmp/wrong39b/o281.probe`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.ix (k integer PRIMARY KEY, x integer);";
    let mut w = Snail::open_writing(&written("explain-no-table", ddl)).unwrap();
    for (sql, cost, width) in [
        ("EXPLAIN SELECT 1", "0.01", 4),
        ("EXPLAIN SELECT 1 AS a", "0.01", 4),
        ("EXPLAIN SELECT random()/0", "0.01", 8),
        ("EXPLAIN SELECT now()", "0.01", 8),
        ("EXPLAIN SELECT CASE WHEN random() > 0.5 THEN 1 ELSE 2 END", "0.01", 4),
        ("EXPLAIN SELECT 1, 'a', 2.5, true", "0.01", 69),
        (
            "EXPLAIN SELECT 'a'::varchar(10), 'b'::char(5), 1.5::numeric(10,2), 'x'::name",
            "0.01",
            142,
        ),
        ("EXPLAIN SELECT random() + 1", "0.01", 8),
        ("EXPLAIN SELECT random(), random()", "0.01", 16),
        ("EXPLAIN SELECT abs(-1) + 1", "0.01", 4),
        ("EXPLAIN SELECT length(md5(random()::text))", "0.02", 4),
        ("EXPLAIN SELECT ARRAY[1, 2]", "0.01", 32),
        ("EXPLAIN SELECT now()::date", "0.01", 4),
        ("EXPLAIN SELECT 1::int8, 1.5::float8, gen_random_uuid()", "0.01", 32),
        ("EXPLAIN VALUES (1, 'a')", "0.01", 36),
        ("EXPLAIN SELECT 'x'::text || random()::text", "0.02", 32),
        ("EXPLAIN SELECT 'a'::varchar(500)", "0.01", 516),
        ("EXPLAIN SELECT 'a'::varchar(2000)", "0.01", 516),
        ("EXPLAIN SELECT 1.5::numeric(40,2)", "0.01", 30),
        ("EXPLAIN SELECT B'101'::bit(20)", "0.01", 11),
        (
            "EXPLAIN SELECT interval '1 day', time '10:00', timetz '10:00+01', point(1,2)",
            "0.01",
            52,
        ),
        ("EXPLAIN SELECT NULL", "0.01", 32),
        ("EXPLAIN SELECT 1::smallint, 'x'::\"char\"", "0.01", 3),
        ("EXPLAIN SELECT random() > 0.5 AND random() < 0.2", "0.02", 1),
        ("EXPLAIN SELECT -random()", "0.01", 8),
        ("EXPLAIN SELECT random()::int", "0.01", 4),
        ("EXPLAIN SELECT upper(random()::text)", "0.02", 32),
    ] {
        let line = format!("Result  (cost=0.00..{cost} rows=1 width={width})");
        asked(&mut w, sql, &[line.as_str()]);
    }
    asked(&mut w, "EXPLAIN (COSTS OFF) SELECT random()", &["Result"]);
}

#[test]
#[cfg(feature = "standalone")]
fn a_built_in_no_form_of_which_takes_its_arguments_is_refused_as_none() {
    // A call of a built-in by place no form of which takes as many arguments, its DEFAULTs and a
    // VARIADIC last counted, refused as no function of those types; a type's name of one argument
    // its cast, and named arguments read as before. As 18.6 answered (2026-12-13,
    // `tmp/wrong39b/o280.probe`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.ix (k integer PRIMARY KEY, x integer);";
    let mut w = Snail::open_writing(&written("built-in-arity", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.ix VALUES (1, 9)");
    let none = |call: &str| {
        (
            Some("42883"),
            format!(
                "function {call} does not exist\nHINT:  No function matches the given name and \
                 argument types. You might need to add explicit type casts."
            ),
        )
    };
    for (sql, want) in [
        ("SELECT to_char(x) FROM s.ix", none("to_char(integer)")),
        ("SELECT left('abc') FROM s.ix", none("left(unknown)")),
        ("SELECT substr('abc', 1, 2, 3)", none("substr(unknown, integer, integer, integer)")),
        ("SELECT concat()", none("concat()")),
        ("SELECT abs(1, 2)", none("abs(integer, integer)")),
        ("SELECT now(1)", none("now(integer)")),
        ("SELECT pi(2)", none("pi(integer)")),
        ("SELECT round(1.55, 1, 2)", none("round(numeric, integer, integer)")),
        ("SELECT generate_series(1)", none("generate_series(integer)")),
        ("SELECT int4(x, 1) FROM s.ix", none("int4(integer, integer)")),
        ("SELECT format()", none("format()")),
        ("SELECT count(1, 2)", none("count(integer, integer)")),
        ("SELECT array_to_string(ARRAY[1,2])", none("array_to_string(integer[])")),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), e.to_string()), want, "{sql}");
    }
    for (sql, want) in [
        ("SELECT to_char(x, '999') FROM s.ix", "   9"),
        ("SELECT concat(1, 2, 3)", "123"),
        ("SELECT round(1.5)", "2"),
        ("SELECT round(1.55, 1)", "1.6"),
        ("SELECT text(1)", "1"),
        ("SELECT make_interval(days => 2)", "2 days"),
        ("SELECT make_interval(1, 2)", "1 year 2 mons"),
        ("SELECT json_build_object()", "{}"),
        ("SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY x) FROM s.ix", "9"),
    ] {
        asked(&mut w, sql, &[want]);
    }
}

#[test]
#[cfg(all(feature = "standalone", feature = "collations"))]
fn a_collate_name_with_no_schema_is_found_along_the_search_path_pg_catalog_first() {
    // A COLLATE naming no schema finds the collation along the search path, pg_catalog's first
    // unless the path places it, and is refused in 18.6's words where the path finds none. As 18.6
    // answered (2026-12-13, `tmp/y30/w427.probe`).
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.w (id integer, v integer); \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql \
         AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w'; \
         CREATE COLLATION sq.ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false); \
         CREATE TABLE sq.c (id integer PRIMARY KEY, s text COLLATE sq.ci); \
         CREATE COLLATION sq.unicode (provider = icu, locale = 'und-u-ks-level2', deterministic = false); \
         CREATE TABLE sq.e (id integer PRIMARY KEY, s text COLLATE sq.unicode);";
    let c = "(SELECT DISTINCT c.s, sq.sevw(c.id) AS n FROM sq.c c) x";
    let e = "(SELECT DISTINCT e.s, sq.sevw(e.id) AS n FROM sq.e e) x";
    for (i, (path, from, cond, want, calls)) in [
        ("sq, public", c, "s = 'a' COLLATE ci", "2", "2"),
        ("sq, public", c, "s > 'b' COLLATE ci", "3", "3"),
        ("public, sq", c, "s = 'a' COLLATE \"ci\"", "2", "2"),
        ("sq", c, "s = 'a' COLLATE ci", "2", "2"),
        ("sq, public", e, "s = 'a' COLLATE unicode", "1", "8"),
        ("sq, public", e, "s = 'a' COLLATE sq.unicode", "2", "2"),
        ("sq, public", e, "s = 'a' COLLATE pg_catalog.unicode", "1", "8"),
        ("sq, pg_catalog", e, "s = 'a' COLLATE unicode", "2", "2"),
        ("pg_catalog, sq", e, "s = 'a' COLLATE unicode", "1", "8"),
        ("pg_catalog, sq", e, "s = 'a' COLLATE sq.unicode", "2", "2"),
        ("sq", e, "s = 'a' COLLATE unicode", "1", "8"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut w = Snail::open_writing(&written(&format!("collate-path-{i}"), ddl)).unwrap();
        for t in ["sq.c", "sq.e"] {
            rows(
                &mut w,
                &format!(
                    "INSERT INTO {t} VALUES (1, 'a'), (2, 'A'), (3, 'b'), (4, 'B'), (5, 'c'), (6, 'd'), \
                     (7, 'D'), (8, NULL)"
                ),
            );
        }
        rows(&mut w, &format!("SET search_path = {path}"));
        let sql = format!("SELECT count(*) FROM {from} WHERE {cond}");
        asked(&mut w, &sql, &[want]);
        asked(&mut w, "SELECT count(*) FROM sq.w", &[calls]);
    }
    let mut w = Snail::open_writing(&written("collate-path-none", ddl)).unwrap();
    rows(&mut w, "INSERT INTO sq.c VALUES (1, 'a'), (2, 'A')");
    rows(&mut w, "SET search_path = public");
    let e = refused(&mut w, &format!("SELECT count(*) FROM {c} WHERE s = 'a' COLLATE ci"));
    assert!(e.starts_with("collation \"ci\" for encoding \"UTF8\" does not exist"), "{e}");
}

#[test]
#[cfg(feature = "standalone")]
fn a_set_operation_s_literal_column_is_text_and_a_between_s_first_bound_takes_no_collate() {
    // A column every arm of a set operation makes of a literal of no type is text to the WHERE above
    // it, compared with another type refused in 18.6's words, pushed into the arms or not; a
    // BETWEEN's first bound holding a COLLATE outside parentheses is 18.6's syntax error, its second
    // bound's read. As 18.6 answered (2026-12-13, `tmp/y30/o268.probe`, `o282.probe`).
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.t (id integer PRIMARY KEY, v integer); \
         CREATE TABLE sq.d (id integer PRIMARY KEY, s text);";
    let mut w = Snail::open_writing(&written("set-literal-text", ddl)).unwrap();
    rows(&mut w, "INSERT INTO sq.t SELECT g, g FROM generate_series(1, 30) g");
    rows(
        &mut w,
        "INSERT INTO sq.d VALUES (1, 'a'), (2, 'A'), (3, 'b'), (4, 'B'), (5, 'c'), (6, 'd'), (7, 'D'), \
         (8, NULL)",
    );
    for (sql, words) in [
        ("SELECT count(*) FROM (SELECT 'a' AS k UNION ALL SELECT 'b') x WHERE k = 1", "text = integer"),
        ("SELECT count(*) FROM (SELECT 'a' AS k UNION SELECT 'b') x WHERE k = 1", "text = integer"),
        ("SELECT count(*) FROM (SELECT '1' AS k UNION ALL SELECT '2') x WHERE k = 1", "text = integer"),
        ("SELECT count(*) FROM (SELECT NULL AS k UNION ALL SELECT NULL) x WHERE k = 1", "text = integer"),
        (
            "SELECT count(*) FROM (SELECT 'a' AS k FROM sq.t UNION ALL SELECT 'b' FROM sq.t) x WHERE k = 1",
            "text = integer",
        ),
        ("SELECT count(*) FROM (SELECT 'a' AS k INTERSECT SELECT 'a') x WHERE k = 1", "text = integer"),
        (
            "SELECT count(*) FROM (SELECT '1' AS k UNION ALL SELECT '2' UNION ALL SELECT '3') x WHERE k > 1",
            "text > integer",
        ),
        ("SELECT count(*) FROM (SELECT 'a' AS k UNION ALL SELECT 'b') x WHERE k = 1.5", "text = numeric"),
        ("SELECT count(*) FROM (SELECT $$a$$ AS k UNION ALL SELECT $$b$$) x WHERE k = 1", "text = integer"),
    ] {
        let e = refused(&mut w, sql);
        assert!(e.starts_with(&format!("operator does not exist: {words}")), "{sql}: {e}");
    }
    asked(&mut w, "SELECT count(*) FROM (SELECT '1' AS k UNION ALL SELECT 2) x WHERE k = 1", &["1"]);
    asked(&mut w, "SELECT k FROM (SELECT 'a' AS k UNION ALL SELECT 'b') x WHERE k = 'b'", &["b"]);
    asked(
        &mut w,
        "SELECT count(*) FROM (SELECT 'a' AS k, 1 AS j UNION ALL SELECT 'b', 2) x WHERE j = 1",
        &["1"],
    );
    for sql in [
        "SELECT count(*) FROM sq.d WHERE s BETWEEN 'a' COLLATE \"C\" AND 'b'",
        "SELECT count(*) FROM sq.d WHERE s NOT BETWEEN 'a' COLLATE \"C\" AND 'b'",
        "SELECT count(*) FROM sq.d WHERE s BETWEEN SYMMETRIC 'b' COLLATE \"C\" AND 'a'",
        "SELECT count(*) FROM sq.d WHERE s BETWEEN 'a' || '' COLLATE \"C\" AND 'b'",
        "SELECT count(*) FROM sq.d WHERE s BETWEEN 'a'::text COLLATE \"C\" AND 'b'",
        "SELECT s BETWEEN 'a' COLLATE \"C\" AND 'b' FROM sq.d WHERE false",
    ] {
        assert_eq!(refused(&mut w, sql), "syntax error at or near \"COLLATE\"", "{sql}");
    }
    for sql in [
        "SELECT count(*) FROM sq.d WHERE s BETWEEN 'a' AND 'b' COLLATE \"C\"",
        "SELECT count(*) FROM sq.d WHERE s BETWEEN ('a' COLLATE \"C\") AND 'b'",
        "SELECT count(*) FROM sq.d WHERE s BETWEEN lower('A' COLLATE \"C\") AND 'b'",
        "SELECT count(*) FROM sq.d WHERE s COLLATE \"C\" BETWEEN 'a' AND 'b'",
    ] {
        asked(&mut w, sql, &["2"]);
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_having_s_condition_on_text_or_under_no_where_is_read_in_the_where_and_pushed_down() {
    // A HAVING's condition that folds nothing, calls nothing volatile and reads no column whose
    // collation calls two values equal that differ is read in the WHERE, a WHERE made for it where
    // the statement has none, and goes into a derived table as the WHERE's do: so a VOLATILE call
    // is made only for the rows it keeps, and an error the answer never reaches is never raised. As
    // 18.6 answered (2026-12-13, `tmp/y30/c319.probe`, `c319b.probe`, `c320.probe`).
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.t (id integer PRIMARY KEY, v integer); \
         CREATE TABLE sq.d (id integer PRIMARY KEY, s text); \
         CREATE TABLE sq.w (id integer, v integer); \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql \
         AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w';";
    let d = "FROM sq.d d WHERE d.id > 0 GROUP BY d.s";
    let x = "FROM (SELECT t.v % 3 AS g, sq.sevw(t.id) AS n FROM sq.t t) x";
    for (i, (sql, want, calls)) in [
        (format!("SELECT d.s, sum(sq.sevw(d.id)) > 0 {d} HAVING d.s <> 'a' ORDER BY 1"), "A|t;B|t;D|t;b|t;c|t;d|t", "6"),
        (format!("SELECT d.s, sum(sq.sevw(d.id)) > 0 {d} HAVING d.s COLLATE \"C\" <> 'a' ORDER BY 1"), "A|t;B|t;D|t;b|t;c|t;d|t", "6"),
        (format!("SELECT d.s, sum(sq.sevw(d.id)) > 0 {d} HAVING d.s > 'B' ORDER BY 1"), "D|t;a|t;b|t;c|t;d|t", "5"),
        (format!("SELECT d.s, sum(sq.sevw(d.id)) > 0 {d} HAVING upper(d.s) <> 'A' ORDER BY 1"), "B|t;D|t;b|t;c|t;d|t", "5"),
        (
            "SELECT d.s, sum(sq.sevw(d.id)) > 0 FROM sq.d d GROUP BY d.s HAVING d.s <> 'a' ORDER BY 1".to_string(),
            "A|t;B|t;D|t;b|t;c|t;d|t",
            "6",
        ),
        (
            "SELECT t.v % 3, sum(sq.sevw(t.id)) > 0 FROM sq.t t GROUP BY t.v % 3 HAVING t.v % 3 <> 1 ORDER BY 1"
                .to_string(),
            "0|t;2|t",
            "200",
        ),
        (format!("SELECT x.g, count(*) {x} GROUP BY x.g HAVING x.g <> 1 ORDER BY 1"), "0|100;2|100", "200"),
        (format!("SELECT x.g, count(*) {x} WHERE x.g >= 0 GROUP BY x.g HAVING x.g <> 1 ORDER BY 1"), "0|100;2|100", "200"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut w = Snail::open_writing(&written(&format!("having-where-{i}"), ddl)).unwrap();
        rows(&mut w, "INSERT INTO sq.t SELECT g, g FROM generate_series(1, 300) g");
        rows(
            &mut w,
            "INSERT INTO sq.d VALUES (1, 'a'), (2, 'A'), (3, 'b'), (4, 'B'), (5, 'c'), (6, 'd'), \
             (7, 'D'), (8, NULL)",
        );
        let answer = rows(&mut w, &sql).join(";").replace("true", "t");
        assert_eq!(answer, want, "{sql}");
        asked(&mut w, "SELECT count(*) FROM sq.w", &[calls]);
    }
    let mut w = Snail::open_writing(&written("having-where-refused", ddl)).unwrap();
    rows(&mut w, "INSERT INTO sq.t SELECT g, g FROM generate_series(1, 300) g");
    rows(
        &mut w,
        "INSERT INTO sq.d VALUES (1, 'a'), (2, 'A'), (3, 'b'), (4, 'B'), (5, 'c'), (6, 'd'), \
         (7, 'D'), (8, NULL)",
    );
    for sql in [
        "SELECT d.s FROM sq.d d WHERE d.id > 0 GROUP BY d.s HAVING count(*) > 100 AND 1 / (length(d.s) - 1) > 0",
        "SELECT t.v % 3 FROM sq.t t GROUP BY t.v % 3 HAVING count(*) > 1000 AND 1 / (t.v % 3 - 1) > 0",
    ] {
        assert!(refused(&mut w, sql).contains("division by zero"), "{sql}");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_derived_table_s_star_and_record_reach_a_call_as_its_whole_row() {
    // A derived table's, a WITH's or a VALUES list's star as a call's argument is its whole row; its
    // record, or a row constructor's, is cast to the row type a function of the file's takes, each
    // column taken implicitly, refused in 18.6's words otherwise. As 18.6 answered (2026-12-13,
    // `tmp/wrong39c/r632.probe`, `r631.probe`).
    let ddl = "CREATE SCHEMA s; \
         CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer); \
         CREATE TABLE s.ix (k integer PRIMARY KEY, x integer); \
         CREATE FUNCTION s.fu(r s.u) RETURNS text LANGUAGE sql AS 'SELECT r.w || r.id';";
    let mut w = Snail::open_writing(&written("derived-whole-row", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.u VALUES (1, 'q', 1), (2, 'r', 2), (3, 's', 3)");
    rows(&mut w, "INSERT INTO s.ix VALUES (1, 9)");
    rows(&mut w, "SET search_path = s, public");
    for (sql, want) in [
        ("SELECT row_to_json(q.*) FROM (SELECT 1 AS a) q", "{\"a\":1}"),
        ("WITH c AS (SELECT 1 AS a) SELECT to_jsonb(c.*) FROM c", "{\"a\": 1}"),
        ("SELECT to_jsonb(x.*) FROM (VALUES (1, 'a')) x", "{\"column1\": 1, \"column2\": \"a\"}"),
        ("SELECT count(q.*) FROM (SELECT id FROM s.u) q", "3"),
        ("SELECT q.* IS NULL FROM (SELECT id FROM s.u) q ORDER BY 1", "f;f;f"),
        ("SELECT row_to_json(q.*) FROM (SELECT 1 AS a, 2 AS b) q, s.ix", "{\"a\":1,\"b\":2}"),
        ("SELECT fu(q.*) FROM (SELECT * FROM s.u) q ORDER BY 1", "q1;r2;s3"),
        ("SELECT fu(q) FROM (SELECT id, w, n FROM s.u) q ORDER BY 1", "q1;r2;s3"),
        ("SELECT fu(q) FROM (SELECT 1, 'a', 2) q", "a1"),
        ("SELECT fu(x) FROM (VALUES (1, 'a', 2)) x", "a1"),
        ("WITH c AS (SELECT * FROM s.u) SELECT fu(c) FROM c ORDER BY 1", "q1;r2;s3"),
        ("SELECT fu(ROW(1, 'a', 2))", "a1"),
        ("SELECT fu((1, 'a', 2))", "a1"),
        ("SELECT q.fu FROM (SELECT * FROM s.u) q ORDER BY 1", "q1;r2;s3"),
        ("SELECT (q).fu FROM (SELECT * FROM s.u) q ORDER BY 1", "q1;r2;s3"),
        ("SELECT x.fu FROM (VALUES (1, 'a', 2)) x(id, w, n)", "a1"),
        ("WITH c AS (SELECT * FROM s.u) SELECT c.fu FROM c ORDER BY 1", "q1;r2;s3"),
    ] {
        asked(&mut w, sql, &want.split(';').collect::<Vec<_>>());
    }
    let cast = |d: &str| (Some("42846"), format!("cannot cast type record to u\nDETAIL:  {d}"));
    for (sql, want) in [
        ("SELECT fu(q) FROM (SELECT id, w FROM s.u) q", cast("Input has too few columns.")),
        ("SELECT fu(q) FROM (SELECT id, w, n, n FROM s.u) q", cast("Input has too many columns.")),
        (
            "SELECT fu(q) FROM (SELECT w, id, n FROM s.u) q",
            cast("Cannot cast type text to integer in column 1."),
        ),
        (
            "SELECT fu(q) FROM (SELECT id::bigint, w, n FROM s.u) q",
            cast("Cannot cast type bigint to integer in column 1."),
        ),
        (
            "SELECT fu(x) FROM (VALUES (1.5, 'a', 2)) x",
            cast("Cannot cast type numeric to integer in column 1."),
        ),
        (
            "SELECT fu(x) FROM (VALUES (NULL, 'a', 2)) x",
            cast("Cannot cast type text to integer in column 1."),
        ),
        ("SELECT fu(ROW(1, 'a'))", cast("Input has too few columns.")),
        ("SELECT x.fu FROM (SELECT 1 AS id, 'a' AS w) x", cast("Input has too few columns.")),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), e.to_string()), want, "{sql}");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_field_s_notation_naming_no_field_is_a_call_in_a_function_and_a_table() {
    // `(a).abs` on a function's parameter, in a CHECK, a DEFAULT and a generated column, read as
    // `abs(a)`, as the statement reads it. As 18.6 answered (2026-12-13, `tmp/wrong39b/w415.probe`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.ix (k integer PRIMARY KEY, x integer);";
    let mut w = Snail::open_writing(&written("notation-made", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.ix VALUES (1, -9)");
    rows(&mut w, "SET search_path = s, public");
    for sql in [
        "CREATE FUNCTION s.ga(a integer) RETURNS integer LANGUAGE sql AS 'SELECT (a).abs'",
        "CREATE FUNCTION s.gb(a integer) RETURNS integer LANGUAGE sql BEGIN ATOMIC SELECT (a).abs; END",
        "CREATE FUNCTION s.ge(n integer) RETURNS integer LANGUAGE sql STABLE AS 'SELECT (n).abs + 1'",
        "CREATE TABLE s.ck (k integer PRIMARY KEY, v integer CHECK ((v).abs < 10))",
        "CREATE TABLE s.df (k integer PRIMARY KEY, v integer DEFAULT (-4).abs)",
        "CREATE TABLE s.gn (k integer PRIMARY KEY, v integer, a integer GENERATED ALWAYS AS ((v).abs) STORED)",
        "INSERT INTO s.ck VALUES (1, -3)",
        "INSERT INTO s.df (k) VALUES (1)",
        "INSERT INTO s.gn (k, v) VALUES (1, -6)",
    ] {
        rows(&mut w, sql);
    }
    asked(&mut w, "SELECT s.ga(-4), gb(-5)", &["4|5"]);
    asked(&mut w, "SELECT ga(x), ge(-7), ge(x) FROM s.ix", &["9|8|10"]);
    asked(&mut w, "SELECT * FROM s.df", &["1|4"]);
    asked(&mut w, "SELECT * FROM s.gn", &["1|-6|6"]);
    let e = w.execute("INSERT INTO s.ck VALUES (2, -30)").err().expect("refused");
    assert_eq!(e.sqlstate(), Some("23514"));
    assert!(e.to_string().starts_with(
        "new row for relation \"ck\" violates check constraint \"ck_v_check\"\nDETAIL:  Failing \
         row contains (2, -30)."
    ), "{e}");
}

#[test]
#[cfg(feature = "standalone")]
fn a_from_call_s_scalar_subquery_is_typed_by_its_column() {
    // A polymorphic call in FROM whose argument is a scalar subquery takes the subquery's column's
    // type, a row type's populate among them. As 18.6 answered (2026-12-13,
    // `tmp/wrong39c/r630b.probe`, `r630c.probe`, `r630d.probe`).
    let ddl = "CREATE SCHEMA s; \
         CREATE TYPE s.pr AS (f1 integer, f2 integer); \
         CREATE TABLE s.hx (k integer PRIMARY KEY, x s.pr); \
         CREATE TABLE s.ix (k integer PRIMARY KEY, x integer);";
    let mut w = Snail::open_writing(&written("from-call-subquery", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.hx VALUES (1, ROW(7, 8))");
    rows(&mut w, "INSERT INTO s.ix VALUES (1, 9)");
    for (sql, want) in [
        ("SELECT * FROM jsonb_populate_record((SELECT x FROM s.hx), '{}')", "7|8"),
        ("SELECT * FROM jsonb_populate_record((SELECT x FROM s.hx), '{\"f1\": 3}')", "3|8"),
        ("SELECT * FROM json_populate_record((SELECT x FROM s.hx), '{\"f2\": 5}')", "7|5"),
        (
            "SELECT * FROM jsonb_populate_recordset((SELECT x FROM s.hx), '[{\"f1\": 1}, {\"f2\": 2}]')",
            "1|8;7|2",
        ),
        ("SELECT j.f1 FROM jsonb_populate_record((SELECT x FROM s.hx), '{}') j", "7"),
        ("SELECT * FROM s.ix, jsonb_populate_record((SELECT x FROM s.hx), '{}') j", "1|9|7|8"),
        (
            "SELECT * FROM s.ix, jsonb_populate_record((SELECT x FROM s.hx WHERE k = ix.k), '{}') j",
            "1|9|7|8",
        ),
        ("SELECT * FROM jsonb_populate_record((SELECT NULL::s.pr), '{\"f1\": 4}') j", "4|NULL"),
        ("SELECT * FROM generate_series((SELECT 1::bigint), (SELECT 3)) g", "1;2;3"),
    ] {
        asked(&mut w, sql, &want.split(';').collect::<Vec<_>>());
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_row_type_is_named_as_the_search_path_finds_it_and_count_wants_its_star() {
    // A table's or a view's whole row named by its row type, a view's its own; count() refused
    // with 42809. As 18.6 answered (2026-12-13, `tmp/wrong39c/o285.probe`, `o286.probe`).
    let ddl = "CREATE SCHEMA s; \
         CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer); \
         CREATE TABLE s.hx (k integer PRIMARY KEY, x integer); \
         CREATE VIEW s.vu AS SELECT id, w FROM s.u; \
         CREATE VIEW s.vall AS SELECT * FROM s.u; \
         CREATE FUNCTION s.fu(r s.u) RETURNS text LANGUAGE sql AS 'SELECT r.w || r.id';";
    let mut w = Snail::open_writing(&written("row-type-named", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.u VALUES (1, 'q', 1)");
    rows(&mut w, "SET search_path = s, public");
    let none = |a: &str| {
        (
            Some("42883"),
            format!(
                "function fu({a}) does not exist\nHINT:  No function matches the given name and \
                 argument types. You might need to add explicit type casts."
            ),
        )
    };
    for (sql, want) in [
        ("SELECT fu(h) FROM s.hx AS h(k, x)", none("hx")),
        ("SELECT fu(v) FROM s.vu v", none("vu")),
        ("SELECT fu(v.*) FROM s.vu v", none("vu")),
        ("SELECT fu(a) FROM s.vall a", none("vall")),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), e.to_string()), want, "{sql}");
    }
    asked(&mut w, "SELECT fu(ROW(a.*)) FROM s.vall a", &["q1"]);
    let star = |n: &str| {
        (Some("42809"), format!("{n}(*) must be used to call a parameterless aggregate function"))
    };
    for (sql, want) in [
        ("SELECT count() FROM s.u", star("count")),
        ("SELECT pg_catalog.count() FROM s.u", star("pg_catalog.count")),
        ("SELECT count() OVER () FROM s.u", star("count")),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), e.to_string()), want, "{sql}");
    }
    // The clock's arithmetic typed, each item its width.
    for (sql, line) in [
        ("EXPLAIN SELECT now() + interval '1 day'", "Result  (cost=0.00..0.01 rows=1 width=8)"),
        (
            "EXPLAIN SELECT now() - interval '1 hour', current_date + 1",
            "Result  (cost=0.00..0.02 rows=1 width=12)",
        ),
        ("EXPLAIN SELECT date '2020-01-01' + interval '1 day'", "Result  (cost=0.00..0.01 rows=1 width=8)"),
        ("EXPLAIN SELECT now() + '1 day'", "Result  (cost=0.00..0.01 rows=1 width=8)"),
        ("EXPLAIN (COSTS OFF) SELECT now() + interval '1 day'", "Result"),
    ] {
        asked(&mut w, sql, &[line]);
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_row_constructor_cast_to_a_row_type_of_another_width_is_refused_in_18_6_s_words() {
    // As 18.6 answered (2026-12-13, `tmp/wrong39c/o294.probe`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer);";
    let mut w = Snail::open_writing(&written("row-cast-width", ddl)).unwrap();
    rows(&mut w, "SET search_path = s, public");
    let cast = |d: &str| (Some("42846"), format!("cannot cast type record to u\nDETAIL:  Input has too {d} columns."));
    for (sql, want) in [
        ("SELECT ROW(1, 'a')::s.u", cast("few")),
        ("SELECT ROW(1, 'a', 2, 3)::s.u", cast("many")),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), e.to_string()), want, "{sql}");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_scalar_function_s_whole_row_in_from_is_its_value() {
    // A lone function in FROM of one scalar column, no ORDINALITY: its whole row, `g.*` or `g`, is
    // that value. As 18.6 answered (2026-12-13, `tmp/wrong39d/w431.probe`, `w431b.probe`).
    let ddl = "CREATE SCHEMA s; \
         CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer); \
         CREATE TABLE s.ix (k integer PRIMARY KEY, x integer); \
         CREATE FUNCTION s.near(a integer, b integer) RETURNS boolean LANGUAGE sql AS 'SELECT false';";
    let mut w = Snail::open_writing(&written("scalar-whole-row", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.u VALUES (1, 'q', 1), (2, 'r', 2), (3, 's', 3)");
    rows(&mut w, "INSERT INTO s.ix VALUES (1, 9)");
    for (sql, want) in [
        ("SELECT to_jsonb(g.*) FROM generate_series(1, 2) g", "1;2"),
        ("SELECT to_jsonb(g) FROM generate_series(1, 2) g(n)", "1;2"),
        ("SELECT to_jsonb(g.*) FROM generate_series(1, 2) g, s.ix", "1;2"),
        ("SELECT ROW(g.*) FROM generate_series(1, 2) g", "(1);(2)"),
        ("SELECT (SELECT to_jsonb(g.*)) FROM generate_series(1, 2) g", "1;2"),
        ("SELECT g.* IS NULL FROM generate_series(1, 2) g", "f;f"),
        ("SELECT g.* = 1 FROM generate_series(1, 2) g", "t;f"),
        ("SELECT count(g.*) FROM generate_series(1, 2) g", "2"),
        ("SELECT to_jsonb(n.*) FROM s.near(1, 2) n", "false"),
        ("SELECT to_jsonb(g.*) FROM unnest(ARRAY['a', 'b']) g", "\"a\";\"b\""),
        (
            "SELECT to_jsonb(g.*) FROM s.u LEFT JOIN generate_series(1, 2) g ON g = u.id ORDER BY u.id",
            "1;2;NULL",
        ),
        (
            "SELECT to_jsonb(g.*) FROM generate_series(1, 2) WITH ORDINALITY g",
            "{\"g\": 1, \"ordinality\": 1};{\"g\": 2, \"ordinality\": 2}",
        ),
    ] {
        asked(&mut w, sql, &want.split(';').collect::<Vec<_>>());
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_whole_row_read_inside_a_subquery_keeps_its_column_names() {
    // As 18.6 answered (2026-12-13, `tmp/wrong39d/w432.probe`).
    let ddl = "CREATE SCHEMA s; \
         CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer); \
         CREATE TABLE s.ix (k integer PRIMARY KEY, x integer);";
    let mut w = Snail::open_writing(&written("subquery-whole-row", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.u VALUES (1, 'q', 1), (2, 'r', 2), (3, 's', 3)");
    rows(&mut w, "INSERT INTO s.ix VALUES (1, 9)");
    for (sql, want) in [
        ("SELECT (SELECT row_to_json(q.*)) FROM (SELECT 1 AS a) q", "{\"a\":1}"),
        ("SELECT (SELECT row_to_json(q)) FROM (SELECT 1 AS a, 'x' AS b) q", "{\"a\":1,\"b\":\"x\"}"),
        ("SELECT (SELECT to_jsonb(q)) FROM (SELECT id, w FROM s.u WHERE id = 1) q", "{\"w\": \"q\", \"id\": 1}"),
        ("SELECT (SELECT to_jsonb(q) FROM s.ix) FROM (SELECT 1 AS a) q", "{\"a\": 1}"),
        (
            "SELECT EXISTS (SELECT 1 WHERE row_to_json(q)::text = '{\"a\":1}') FROM (SELECT 1 AS a) q",
            "t",
        ),
        ("SELECT (SELECT row_to_json(c)) FROM (VALUES (1, 2)) c(x, y)", "{\"x\":1,\"y\":2}"),
        ("WITH w AS (SELECT 1 AS a) SELECT (SELECT row_to_json(w)) FROM w", "{\"a\":1}"),
        ("SELECT (SELECT (SELECT row_to_json(q))) FROM (SELECT 1 AS a) q", "{\"a\":1}"),
        ("SELECT (SELECT q::text) FROM (SELECT 1 AS a) q", "(1)"),
        (
            "SELECT k, (SELECT to_jsonb(q) FROM s.u WHERE id = q.k) FROM (SELECT k FROM s.ix) q",
            "1|{\"k\": 1}",
        ),
    ] {
        asked(&mut w, sql, &want.split(';').collect::<Vec<_>>());
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_function_in_from_returning_no_set_is_one_row_of_its_value() {
    // As 18.6 answered (2026-12-13, `tmp/wrong39d/r638.probe`, `r638b.probe`).
    let ddl = "CREATE SCHEMA s; \
         CREATE TYPE s.pr AS (f1 integer, f2 integer); \
         CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer); \
         CREATE TABLE s.ix (k integer PRIMARY KEY, x integer);";
    let mut w = Snail::open_writing(&written("from-no-set", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.u VALUES (1, 'q', 1), (2, 'r', 2), (3, 's', 3)");
    rows(&mut w, "INSERT INTO s.ix VALUES (1, 9)");
    for (sql, want) in [
        ("SELECT * FROM coalesce((SELECT 1), 2) c", "1"),
        ("SELECT * FROM greatest((SELECT 1), 2) c", "2"),
        ("SELECT * FROM array_to_string((SELECT ARRAY[1,2]), ',') s", "1,2"),
        ("SELECT c FROM coalesce(NULL::int, 2) c", "2"),
        ("SELECT * FROM coalesce(NULL::int, 2) AS c(n)", "2"),
        ("SELECT coalesce FROM coalesce(1, 2)", "1"),
        ("SELECT * FROM least(3, 1, 2)", "1"),
        ("SELECT * FROM abs(-3) a, s.ix", "3|1|9"),
        ("SELECT * FROM s.ix, LATERAL coalesce(ix.x, 0) c", "1|9|9"),
        ("SELECT * FROM s.u, LATERAL upper(u.w) z ORDER BY id", "1|q|1|Q;2|r|2|R;3|s|3|S"),
        ("SELECT * FROM s.u u JOIN abs(u.n - 2) c ON true ORDER BY id", "1|q|1|1;2|r|2|0;3|s|3|1"),
        ("SELECT * FROM length('abc') WITH ORDINALITY", "3|1"),
        ("SELECT pg_typeof(c) FROM coalesce(1, 2.5) c", "numeric"),
        ("SELECT * FROM nullif(1, 1) n", "NULL"),
        ("SELECT * FROM ROWS FROM (coalesce(1, 2), generate_series(1, 2)) r", "1|1;NULL|2"),
        ("SELECT * FROM ROWS FROM (upper('a'), coalesce(1, 2)) r(a, b)", "A|1"),
        ("SELECT * FROM coalesce(NULL::s.pr, ROW(1, 2)::s.pr) c", "1|2"),
        ("SELECT count(*) FROM upper('x') z", "1"),
        ("SELECT * FROM random() r WHERE r < 0", ""),
    ] {
        let want: Vec<&str> = match want {
            "" => Vec::new(),
            w => w.split(';').collect(),
        };
        asked(&mut w, sql, &want);
    }
    for (sql, code, said) in [
        ("SELECT * FROM count(1) c", "42803", "aggregate functions are not allowed in functions in FROM"),
        ("SELECT * FROM row_number() c", "42809", "window function row_number requires an OVER clause"),
        ("SELECT * FROM coalesce(1, 2) c(a, b)", "42P10", "table \"c\" has 1 columns available but 2 columns specified"),
        (
            "SELECT * FROM coalesce(1, 2) AS c(a int)",
            "42601",
            "a column definition list is only allowed for functions returning \"record\"",
        ),
        ("SELECT * FROM ROW(1, 2) r", "42601", "syntax error at or near \"(\""),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), e.to_string()), (Some(code), said.to_string()), "{sql}");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_variadic_parameter_gathers_the_trailing_arguments() {
    // As 18.6 answered (2026-12-13, `tmp/wrong39d/r635.probe`, `r635d.probe`).
    let ddl = "CREATE SCHEMA s; \
         CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer); \
         CREATE FUNCTION s.vf(VARIADIC a integer[]) RETURNS integer LANGUAGE sql AS 'SELECT a[1]'; \
         CREATE FUNCTION s.vn(VARIADIC a integer[]) RETURNS integer LANGUAGE sql \
           AS 'SELECT array_length(a, 1)'; \
         CREATE FUNCTION s.vt(p text, VARIADIC a text[]) RETURNS text LANGUAGE sql \
           AS 'SELECT p || array_to_string(a, '','')'; \
         CREATE FUNCTION s.vb(VARIADIC a bigint[]) RETURNS text LANGUAGE sql \
           AS 'SELECT pg_typeof(a)::text || '':'' || a::text'; \
         CREATE FUNCTION s.vs(VARIADIC a integer[]) RETURNS SETOF integer LANGUAGE sql \
           AS 'SELECT unnest(a)'; \
         CREATE FUNCTION s.vd(p integer DEFAULT 5, VARIADIC a integer[] DEFAULT ARRAY[7]) \
           RETURNS text LANGUAGE sql AS 'SELECT p || '':'' || a::text'; \
         CREATE FUNCTION s.vq(VARIADIC a integer[]) RETURNS integer LANGUAGE sql \
           AS 'SELECT sum(x)::int FROM unnest(a) x'; \
         CREATE FUNCTION s.vo(VARIADIC a integer[], OUT x integer, OUT y integer) LANGUAGE sql \
           AS 'SELECT a[1], a[2]'; \
         CREATE FUNCTION s.vstrict(VARIADIC a integer[]) RETURNS integer LANGUAGE sql STRICT \
           AS 'SELECT coalesce(a[1], -1)'; \
         CREATE PROCEDURE s.vp(VARIADIC a integer[]) LANGUAGE sql \
           AS 'INSERT INTO s.u SELECT x, ''p'', x FROM unnest(a) x'; \
         CREATE PROCEDURE s.vpo(INOUT r integer, VARIADIC a integer[]) LANGUAGE sql \
           AS 'SELECT r + array_length(a, 1)';";
    let mut w = Snail::open_writing(&written("variadic", ddl)).unwrap();
    rows(&mut w, "SET search_path = s, public");
    rows(&mut w, "INSERT INTO s.u VALUES (1, 'q', 1), (2, 'r', 2)");
    for (sql, want) in [
        ("SELECT s.vf(1, 2)", "1"),
        ("SELECT s.vf(3)", "3"),
        ("SELECT vf(4, 5, 6)", "4"),
        ("SELECT s.vn(1, 2, 3)", "3"),
        ("SELECT s.vf(NULL)", "NULL"),
        ("SELECT s.vf(1, NULL)", "1"),
        ("SELECT s.vt('x', 'a', 'b')", "xa,b"),
        ("SELECT s.vt('x', 'a')", "xa"),
        ("SELECT s.vb(1, 2)", "bigint[]:{1,2}"),
        ("SELECT s.vf(1, '2')", "1"),
        ("SELECT s.vf('1', '2')", "1"),
        ("SELECT * FROM s.vs(3, 1, 2) x", "3;1;2"),
        ("SELECT s.vs(3, 1)", "3;1"),
        ("SELECT s.vd()", "5:{7}"),
        ("SELECT s.vd(1)", "1:{7}"),
        ("SELECT s.vd(1, 2, 3)", "1:{2,3}"),
        ("SELECT s.vq(1, 2, 3)", "6"),
        ("SELECT * FROM s.vo(1, 2)", "1|2"),
        ("SELECT (s.vo(1, 2)).y", "2"),
        ("SELECT s.vstrict(NULL, 1)", "-1"),
        ("SELECT s.vf(id, n) FROM s.u ORDER BY id", "1;2"),
        ("SELECT pg_get_function_arguments('s.vt'::regproc)", "p text, VARIADIC a text[]"),
        ("SELECT pg_get_function_identity_arguments('s.vd'::regproc)", "p integer, VARIADIC a integer[]"),
        (
            "SELECT proname, provariadic::regtype, proargmodes, pronargs FROM pg_proc \
             WHERE proname IN ('vf', 'vt', 'vo', 'vpo') ORDER BY proname",
            "vf|integer|{v}|1;vo|integer|{v,o,o}|1;vpo|integer|{b,v}|2;vt|text|{i,v}|2",
        ),
        ("CALL s.vpo(1, 2, 3)", "3"),
    ] {
        asked(&mut w, sql, &want.split(';').collect::<Vec<_>>());
    }
    rows(&mut w, "CALL s.vp(10, 11)");
    asked(&mut w, "SELECT count(*) FROM s.u", &["4"]);
    for (sql, code, said) in [
        ("SELECT s.vn()", "42883", "function s.vn() does not exist"),
        ("SELECT s.vt('x')", "42883", "function s.vt(unknown) does not exist"),
        ("SELECT s.vf(ARRAY[1, 2])", "42883", "function s.vf(integer[]) does not exist"),
        ("SELECT s.vf(1, 2.5)", "42883", "function s.vf(integer, numeric) does not exist"),
        ("SELECT s.vf(a => 1)", "42883", "function s.vf(a => integer) does not exist"),
        ("SELECT s.vf(1, 'a')", "22P02", "invalid input syntax for type integer: \"a\""),
        ("CALL s.vpo(1)", "42883", "procedure s.vpo(integer) does not exist"),
        (
            "CREATE FUNCTION s.x1(VARIADIC a integer) RETURNS integer LANGUAGE sql AS 'SELECT 1'",
            "42P13",
            "VARIADIC parameter must be an array",
        ),
        (
            "CREATE FUNCTION s.x2(VARIADIC a integer[], b integer) RETURNS integer LANGUAGE sql \
             AS 'SELECT 1'",
            "42P13",
            "VARIADIC parameter must be the last input parameter",
        ),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        let first = e.to_string().lines().next().unwrap_or_default().to_string();
        assert_eq!((e.sqlstate(), first), (Some(code), said.to_string()), "{sql}");
    }
    // A call's VARIADIC argument, the array whole.
    asked(&mut w, "SELECT s.vn(VARIADIC ARRAY[1, 2])", &["2"]);
    // A plain form beside VARIADIC ones of the same arguments is chosen; two VARIADIC ones are not
    // told apart.
    for ddl in [
        "CREATE FUNCTION s.vf(VARIADIC a bigint[]) RETURNS integer LANGUAGE sql AS 'SELECT 2'",
        "CREATE FUNCTION s.vf(a integer, b integer) RETURNS integer LANGUAGE sql AS 'SELECT 4'",
        "CREATE FUNCTION s.vf(a integer, VARIADIC b integer[]) RETURNS integer LANGUAGE sql \
         AS 'SELECT 5'",
    ] {
        rows(&mut w, ddl);
    }
    asked(&mut w, "SELECT s.vf(1, 2)", &["4"]);
    let e = w.execute("SELECT s.vf(1, 2, 3)").err().expect("taken");
    let first = e.to_string().lines().next().unwrap_or_default().to_string();
    assert_eq!(
        (e.sqlstate(), first.as_str()),
        (Some("42725"), "function s.vf(integer, integer, integer) is not unique")
    );
}

#[test]
#[cfg(all(feature = "standalone", feature = "collations"))]
fn a_collate_name_is_looked_up_as_the_statement_is_read_pg_catalog_s_in_pg_catalog_alone() {
    // A COLLATE naming pg_catalog reads pg_catalog's collation whatever the search path places
    // before it; a libc locale's name is pg_catalog's, found before a declared one of that name; a
    // name found nowhere is refused as the statement is read, over a table holding no row too. As
    // 18.6 answered (2026-12-13, `tmp/y31/w430.probe`, `o292.probe`, `w434.probe`).
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.w (id integer, v integer); \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql \
         AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w'; \
         CREATE COLLATION sq.ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false); \
         CREATE TABLE sq.c (id integer PRIMARY KEY, s text COLLATE sq.ci); \
         CREATE TABLE sq.d (id integer PRIMARY KEY, s text); \
         CREATE COLLATION sq.unicode (provider = icu, locale = 'und-u-ks-level2', deterministic = false); \
         CREATE TABLE sq.e (id integer PRIMARY KEY, s text COLLATE sq.unicode); \
         CREATE COLLATION sq.\"en_US\" (provider = icu, locale = 'und-u-ks-level2', deterministic = false);";
    let mut w = Snail::open_writing(&written("collate-qualified", ddl)).unwrap();
    for t in ["sq.d", "sq.e"] {
        rows(
            &mut w,
            &format!(
                "INSERT INTO {t} VALUES (1, 'a'), (2, 'A'), (3, 'b'), (4, 'B'), (5, 'c'), (6, 'd'), \
                 (7, 'D'), (8, NULL)"
            ),
        );
    }
    for (path, sql, want) in [
        (
            "sq, pg_catalog",
            "SELECT count(*) FROM (SELECT DISTINCT e.s, sq.sevw(e.id) AS n FROM sq.e e) x \
             WHERE s = 'a' COLLATE pg_catalog.unicode",
            "1",
        ),
        ("sq, pg_catalog", "SELECT count(*) FROM sq.w", "8"),
        ("sq, pg_catalog", "SELECT count(*) FROM sq.e e WHERE e.s = 'a' COLLATE pg_catalog.unicode", "1"),
        ("sq, pg_catalog", "SELECT count(*) FROM sq.e e WHERE e.s = 'a' COLLATE unicode", "2"),
        ("sq, pg_catalog", "SELECT count(DISTINCT e.s COLLATE pg_catalog.unicode) FROM sq.e e", "7"),
        ("sq, pg_catalog", "SELECT count(DISTINCT e.s COLLATE unicode) FROM sq.e e", "4"),
        ("sq", "SELECT count(*) FROM sq.e e WHERE e.s = 'a' COLLATE unicode", "1"),
        ("sq", "SELECT count(*) FROM sq.d d WHERE d.s = 'a' COLLATE \"en_US\"", "1"),
        ("sq", "SELECT count(*) FROM sq.d d WHERE d.s = 'a' COLLATE sq.\"en_US\"", "2"),
        ("sq, pg_catalog", "SELECT count(*) FROM sq.d d WHERE d.s = 'a' COLLATE \"en_US\"", "2"),
        ("sq, pg_catalog", "SELECT count(*) FROM sq.d d WHERE d.s = 'a' COLLATE pg_catalog.\"en_US\"", "1"),
    ] {
        rows(&mut w, &format!("SET search_path = {path}"));
        asked(&mut w, sql, &[want]);
    }
    rows(&mut w, "SET search_path = public");
    for (sql, words) in [
        (
            "SELECT count(*) FROM (SELECT DISTINCT c.s, sq.sevw(c.id) AS n FROM sq.c c) x \
             WHERE s = 'a' COLLATE ci",
            "collation \"ci\" for encoding \"UTF8\" does not exist",
        ),
        ("SELECT count(*) FROM sq.c c WHERE c.s = 'a' COLLATE ci", "collation \"ci\""),
        ("SELECT 1 FROM sq.c c WHERE false AND c.s = 'a' COLLATE ci", "collation \"ci\""),
        ("SELECT c.s COLLATE ci FROM sq.c c", "collation \"ci\""),
        ("SELECT count(*) FROM sq.c c WHERE c.s = 'a' COLLATE sq.nope", "collation \"sq.nope\""),
        ("SELECT count(*) FROM sq.c c WHERE c.s = 'a' COLLATE pg_catalog.ci", "collation \"pg_catalog.ci\""),
        ("SELECT count(*) FROM sq.c c WHERE c.s = 'a' COLLATE public.ci", "collation \"public.ci\""),
        ("SELECT count(*) FROM sq.c c WHERE c.s = 'a' COLLATE \"en_US.UTF-8\"", "collation \"en_US.UTF-8\""),
        ("SELECT count(*) FROM sq.c c WHERE c.s = 'a' COLLATE nope.ci", "schema \"nope\" does not exist"),
        ("SELECT 1 COLLATE nope", "collations are not supported by type integer"),
    ] {
        let e = refused(&mut w, sql);
        assert!(e.starts_with(words), "{sql}: {e}");
    }
    asked(&mut w, "SELECT count(*) FROM sq.c c WHERE c.s = 'a' COLLATE sq.ci", &["0"]);
    asked(&mut w, "SELECT count(*) FROM sq.w", &["8"]);
}

#[test]
#[cfg(all(feature = "standalone", feature = "collations"))]
fn a_having_s_condition_comparing_a_nondeterministic_grouping_column_directly_is_read_in_the_where() {
    // A HAVING's condition reading a GROUP BY's column of a nondeterministic collation only as a
    // direct operand of `=`, `<`, `<=`, `>`, `>=`, IN or BETWEEN under the column's own collation is
    // read in the WHERE, and goes into a derived table, as 18.6 moves it; any other reading of such
    // a column, or a `NOT` over `=`, keeps it in the HAVING, and a column of no such collation never
    // does, whatever collations the file makes. As 18.6 answered (2026-12-13, `tmp/y31/c333.probe`,
    // `c334.probe`).
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.w (id integer, v integer); \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql \
         AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w'; \
         CREATE COLLATION sq.ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false); \
         CREATE TABLE sq.c (id integer PRIMARY KEY, s text COLLATE sq.ci); \
         CREATE TABLE sq.d (id integer PRIMARY KEY, s text); \
         CREATE COLLATION sq.unicode (provider = icu, locale = 'und-u-ks-level2', deterministic = false); \
         CREATE TABLE sq.e (id integer PRIMARY KEY, s text COLLATE sq.unicode);";
    let c = |h: &str| format!("SELECT c.s, sum(sq.sevw(c.id)) > 0 FROM sq.c c GROUP BY c.s HAVING {h} ORDER BY 1");
    let x = |t: &str, h: &str| {
        format!("SELECT x.s, count(*) FROM (SELECT {t}.s, sq.sevw({t}.id) AS n FROM sq.{t} {t}) x GROUP BY x.s HAVING {h} ORDER BY 1")
    };
    for (i, (sql, want, calls)) in [
        (c("c.s = 'a'"), "a|t", "2"),
        (c("c.s IN ('a', 'b')"), "a|t;b|t", "4"),
        (c("c.s <> 'a'"), "b|t;c|t;d|t", "8"),
        (format!("SELECT count(*) FROM ({}) x", c("upper(c.s) = 'A'")), "1", "8"),
        (format!("SELECT count(*) FROM ({}) x", c("c.s = 'a' COLLATE \"C\"")), "1", "8"),
        (c("c.s = 'a' COLLATE sq.ci"), "a|t", "2"),
        (c("c.s BETWEEN 'a' AND 'b'"), "a|t;b|t", "4"),
        (c("c.s IS NULL"), "NULL|t", "8"),
        (c("NOT (c.s = 'a')"), "b|t;c|t;d|t", "8"),
        (c("c.s = 'a' OR c.s = 'b'"), "a|t;b|t", "4"),
        (c("c.s > 'b'"), "c|t;d|t", "3"),
        (c("c.s LIKE 'a%'"), "a|t", "8"),
        (c("'a' = c.s AND count(*) > 0"), "a|t", "2"),
        (c("c.s = 'a' COLLATE \"unicode\""), "a|t", "8"),
        (c("c.s = 'a' || ''"), "a|t", "2"),
        (
            "SELECT e.s, sum(sq.sevw(e.id)) > 0 FROM sq.e e GROUP BY e.s HAVING e.s = 'a' ORDER BY 1".to_string(),
            "a|t",
            "2",
        ),
        (
            "SELECT c.s, c.id, sq.sevw(c.id) > 0 FROM sq.c c GROUP BY c.s, c.id HAVING c.id > 6 ORDER BY 2".to_string(),
            "D|7|t;NULL|8|t",
            "2",
        ),
        (
            "SELECT c.id, c.s, sum(sq.sevw(c.id)) > 0 FROM sq.c c GROUP BY c.id HAVING c.s = 'a' ORDER BY 1".to_string(),
            "1|a|t;2|A|t",
            "2",
        ),
        (
            "SELECT c.id, c.s, sum(sq.sevw(c.id)) > 0 FROM sq.c c GROUP BY c.id HAVING c.s <> 'a' ORDER BY 1".to_string(),
            "3|b|t;4|B|t;5|c|t;6|d|t;7|D|t",
            "5",
        ),
        (x("d", "x.s <> 'a'"), "A|1;B|1;D|1;b|1;c|1;d|1", "6"),
        (x("d", "x.s = 'a'"), "a|1", "1"),
        (x("c", "x.s <> 'a'"), "b|2;c|1;d|2", "8"),
        (x("c", "x.s = 'a'"), "a|2", "2"),
        (x("c", "x.s IN ('a', 'c')"), "a|2;c|1", "3"),
        (format!("SELECT count(*) FROM ({}) y", x("c", "upper(x.s) = 'A'")), "1", "8"),
        (x("c", "x.s = 'a' COLLATE \"C\""), "a|2", "8"),
        (x("e", "x.s = 'a'"), "a|2", "2"),
        (
            "SELECT x.i, count(*) FROM (SELECT c.id AS i, c.s, sq.sevw(c.id) AS n FROM sq.c c) x \
             GROUP BY x.i HAVING x.i < 3 ORDER BY 1"
                .to_string(),
            "1|1;2|1",
            "2",
        ),
        (
            "SELECT x.s, x.i, count(*) FROM (SELECT c.id AS i, c.s, sq.sevw(c.id) AS n FROM sq.c c) x \
             GROUP BY x.s, x.i HAVING x.i < 3 ORDER BY 2"
                .to_string(),
            "a|1|1;A|2|1",
            "2",
        ),
        (
            "SELECT x.s, count(*) FROM (SELECT c.s COLLATE \"C\" AS s, sq.sevw(c.id) AS n FROM sq.c c) x \
             GROUP BY x.s HAVING x.s <> 'a' ORDER BY 1"
                .to_string(),
            "A|1;B|1;D|1;b|1;c|1;d|1",
            "6",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut w = Snail::open_writing(&written(&format!("having-apart-{i}"), ddl)).unwrap();
        for t in ["c", "d", "e"] {
            rows(
                &mut w,
                &format!(
                    "INSERT INTO sq.{t} VALUES (1, 'a'), (2, 'A'), (3, 'b'), (4, 'B'), (5, 'c'), \
                     (6, 'd'), (7, 'D'), (8, NULL)"
                ),
            );
        }
        let answer = rows(&mut w, &sql).join(";").replace("true", "t");
        assert_eq!(answer, want, "{sql}");
        asked(&mut w, "SELECT count(*) FROM sq.w", &[calls]);
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_call_s_variadic_argument_takes_the_array_whole() {
    // As 18.6 answered (2026-12-13, `tmp/wrong39e/r641.probe`, `r641b.probe`, `r642.probe`,
    // `r642d.probe`).
    let ddl = "CREATE SCHEMA s; \
         CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer); \
         CREATE FUNCTION s.vf(VARIADIC a integer[]) RETURNS integer LANGUAGE sql AS 'SELECT a[1]'; \
         CREATE FUNCTION s.vn(VARIADIC a integer[]) RETURNS integer LANGUAGE sql \
           AS 'SELECT array_length(a, 1)'; \
         CREATE FUNCTION s.vt(p text, VARIADIC a text[]) RETURNS text LANGUAGE sql \
           AS 'SELECT p || array_to_string(a, '','')'; \
         CREATE FUNCTION s.vb(VARIADIC a bigint[]) RETURNS text LANGUAGE sql \
           AS 'SELECT pg_typeof(a)::text || '':'' || a::text'; \
         CREATE FUNCTION s.vs(VARIADIC a integer[]) RETURNS SETOF integer LANGUAGE sql \
           AS 'SELECT unnest(a)'; \
         CREATE FUNCTION s.vd(p integer DEFAULT 5, VARIADIC a integer[] DEFAULT ARRAY[7]) \
           RETURNS text LANGUAGE sql AS 'SELECT p || '':'' || a::text'; \
         CREATE FUNCTION s.vq(VARIADIC a integer[]) RETURNS integer LANGUAGE sql \
           AS 'SELECT sum(x)::int FROM unnest(a) x'; \
         CREATE FUNCTION s.vo(VARIADIC a integer[], OUT x integer, OUT y integer) LANGUAGE sql \
           AS 'SELECT a[1], a[2]'; \
         CREATE FUNCTION s.vstrict(VARIADIC a integer[]) RETURNS integer LANGUAGE sql STRICT \
           AS 'SELECT coalesce(a[1], -1)'; \
         CREATE PROCEDURE s.vp(VARIADIC a integer[]) LANGUAGE sql \
           AS 'INSERT INTO s.u SELECT x, ''p'', x FROM unnest(a) x'; \
         CREATE PROCEDURE s.vpo(INOUT r integer, VARIADIC a integer[]) LANGUAGE sql \
           AS 'SELECT r + array_length(a, 1)'; \
         CREATE FUNCTION s.wb() RETURNS integer LANGUAGE sql \
           AS 'SELECT s.vn(VARIADIC ARRAY[1, 2, 3])'; \
         CREATE FUNCTION s.wa() RETURNS integer LANGUAGE sql \
           BEGIN ATOMIC SELECT s.vn(VARIADIC ARRAY[4, 5]); END; \
         CREATE FUNCTION s.wc() RETURNS text LANGUAGE sql \
           BEGIN ATOMIC SELECT concat(VARIADIC ARRAY['x', 'y']); END; \
         CREATE VIEW s.vv AS SELECT concat(VARIADIC ARRAY['a', 'b']) AS c, \
           s.vn(VARIADIC ARRAY[1]) AS n, s.vn(1, 2) AS m, count(VARIADIC ARRAY[1]) AS k;";
    let mut w = Snail::open_writing(&written("variadic-call", ddl)).unwrap();
    rows(&mut w, "SET search_path = s, public");
    rows(&mut w, "INSERT INTO s.u VALUES (1, 'q', 1), (2, 'r', 2)");
    for (sql, want) in [
        ("SELECT s.vn(VARIADIC ARRAY[1, 2])", "2"),
        ("SELECT s.vf(VARIADIC a => ARRAY[5, 6])", "5"),
        ("SELECT s.vt('x', VARIADIC ARRAY['a', 'b'])", "xa,b"),
        ("SELECT s.vt(p => 'x', VARIADIC a => ARRAY['a', 'b'])", "xa,b"),
        ("SELECT s.vt('x', VARIADIC a => ARRAY['c'])", "xc"),
        ("SELECT s.vb(VARIADIC ARRAY[1, 2]::bigint[])", "bigint[]:{1,2}"),
        ("SELECT s.vn(VARIADIC '{1,2,3}')", "3"),
        ("SELECT s.vn(VARIADIC '{}'::integer[])", "NULL"),
        ("SELECT s.vf(VARIADIC NULL)", "NULL"),
        ("SELECT s.vstrict(VARIADIC NULL::integer[])", "NULL"),
        ("SELECT s.vstrict(VARIADIC ARRAY[NULL::integer])", "-1"),
        ("SELECT s.vd(1, VARIADIC ARRAY[2, 3])", "1:{2,3}"),
        ("SELECT s.vd(p => 3, VARIADIC a => ARRAY[2])", "3:{2}"),
        ("SELECT * FROM s.vs(VARIADIC ARRAY[3, 1, 2])", "3;1;2"),
        ("SELECT * FROM s.vo(VARIADIC ARRAY[8, 9])", "8|9"),
        ("SELECT s.vq(VARIADIC ARRAY[id, n]) FROM s.u ORDER BY id", "2;4"),
        ("SELECT s.vf(VARIADIC ARRAY[ARRAY[1, 2]])", "NULL"),
        ("SELECT s.vf(variadic ARRAY[9]) + s.vf(7, 8)", "16"),
        ("SELECT s.vf(VARIADIC (SELECT ARRAY[4]))", "4"),
        ("CALL s.vpo(1, VARIADIC ARRAY[4, 5])", "3"),
        ("SELECT s.wb(), s.wa(), s.wc()", "3|2|xy"),
        ("SELECT * FROM s.vv", "ab|1|2|1"),
        ("SELECT concat(VARIADIC ARRAY['a', 'b'])", "ab"),
        ("SELECT concat(VARIADIC ARRAY[1, 2])", "12"),
        ("SELECT concat(VARIADIC NULL::text[])", "NULL"),
        ("SELECT concat(VARIADIC '{}'::text[])", ""),
        ("SELECT concat(VARIADIC ARRAY[ARRAY['a', 'b'], ARRAY['c', 'd']])", "abcd"),
        ("SELECT concat(VARIADIC '[0:1]={x,y}'::text[])", "xy"),
        ("SELECT concat(VARIADIC ARRAY[1.5, 2]), concat(VARIADIC ARRAY[true])", "1.52|t"),
        ("SELECT concat(VARIADIC (SELECT array_agg(w ORDER BY id) FROM s.u))", "qr"),
        ("SELECT concat_ws('-', VARIADIC ARRAY['a', 'b'])", "a-b"),
        ("SELECT concat_ws(NULL, VARIADIC ARRAY['a'])", "NULL"),
        ("SELECT format('%s-%s', VARIADIC ARRAY['a', 'b'])", "a-b"),
        ("SELECT format('%2$s %1$s', VARIADIC ARRAY['a', 'b'])", "b a"),
        ("SELECT format('x', VARIADIC NULL::text[])", "x"),
        ("SELECT num_nonnulls(VARIADIC ARRAY[1, NULL, 3]), num_nulls(VARIADIC ARRAY[1, NULL, 3])", "2|1"),
        ("SELECT num_nulls(VARIADIC NULL::integer[])", "NULL"),
        ("SELECT json_build_array(VARIADIC ARRAY[1, 2])", "[1, 2]"),
        ("SELECT jsonb_build_array(VARIADIC '{}'::integer[])", "[]"),
        ("SELECT jsonb_build_object(VARIADIC ARRAY['a', '1'])", "{\"a\": \"1\"}"),
        ("SELECT json_build_object(VARIADIC NULL::text[])", "NULL"),
        ("SELECT int4multirange(VARIADIC ARRAY[int4range(1, 3), int4range(5, 7)])", "{[1,3),[5,7)}"),
        ("SELECT pg_typeof(concat(VARIADIC ARRAY['a']))", "text"),
        ("SELECT count(VARIADIC ARRAY[1]), max(VARIADIC ARRAY[1])", "1|{1}"),
        ("SELECT 'VARIADIC ARRAY[1]', \"variadic\" FROM (SELECT 1 AS \"variadic\") q", "VARIADIC ARRAY[1]|1"),
    ] {
        asked(&mut w, sql, &want.split(';').collect::<Vec<_>>());
    }
    assert_eq!(
        rows(&mut w, "SELECT pg_get_viewdef('s.vv'::regclass)"),
        [" SELECT concat(VARIADIC ARRAY['a'::text, 'b'::text]) AS c,\n    vn(VARIADIC ARRAY[1]) AS n,\n    \
          vn(VARIADIC ARRAY[1, 2]) AS m,\n    count(ARRAY[1]) AS k;"]
    );
    rows(&mut w, "CALL s.vp(VARIADIC ARRAY[20, 21])");
    asked(&mut w, "SELECT count(*) FROM s.u", &["4"]);
    for (sql, code, said) in [
        ("SELECT s.vd(VARIADIC ARRAY[2])", "42883", "function s.vd(integer[]) does not exist"),
        ("SELECT s.vd(VARIADIC a => ARRAY[2])", "42883", "function s.vd(a => integer[]) does not exist"),
        ("SELECT s.vd(p => 1)", "42883", "function s.vd(p => integer) does not exist"),
        ("SELECT s.vf(a => ARRAY[1])", "42883", "function s.vf(a => integer[]) does not exist"),
        ("SELECT s.vf(VARIADIC 1)", "42883", "function s.vf(integer) does not exist"),
        ("SELECT s.vf(VARIADIC ARRAY[1.5])", "42883", "function s.vf(numeric[]) does not exist"),
        ("SELECT s.vf(1, VARIADIC ARRAY[2])", "42883", "function s.vf(integer, integer[]) does not exist"),
        ("SELECT s.vf(VARIADIC b => ARRAY[1])", "42883", "function s.vf(b => integer[]) does not exist"),
        ("SELECT s.vt(VARIADIC ARRAY['a'], 'x')", "42601", "syntax error at or near \",\""),
        ("SELECT upper(VARIADIC ARRAY['a'])", "42883", "function upper(text[]) does not exist"),
        ("SELECT concat(VARIADIC 'a')", "42804", "VARIADIC argument must be an array"),
        ("SELECT num_nulls(VARIADIC 1)", "42804", "VARIADIC argument must be an array"),
        ("SELECT concat('x', VARIADIC ARRAY['a'])", "42883", "function concat(unknown, text[]) does not exist"),
        ("SELECT format('%s|%s', VARIADIC NULL::text[])", "22023", "too few arguments for format()"),
        ("SELECT format('%s')", "22023", "too few arguments for format()"),
        ("SELECT format('%')", "22023", "unterminated format() type specifier"),
        ("SELECT format('%z', 1)", "22023", "unrecognized format() type specifier \"z\""),
        (
            "SELECT jsonb_build_object(VARIADIC ARRAY['a', 'b', 'c'])",
            "22023",
            "argument list must have even number of elements",
        ),
        (
            "CREATE PROCEDURE s.x1(VARIADIC a integer[], OUT r integer) LANGUAGE sql \
             AS 'SELECT 1'",
            "42P13",
            "VARIADIC parameter must be the last parameter",
        ),
        (
            "CREATE PROCEDURE s.x2(p integer, VARIADIC a integer[], INOUT r integer) LANGUAGE sql \
             AS 'SELECT 1'",
            "42P13",
            "VARIADIC parameter must be the last input parameter",
        ),
        (
            "CREATE FUNCTION s.x3() RETURNS integer LANGUAGE sql AS 'SELECT s.vn(VARIADIC 1)'",
            "42883",
            "function s.vn(integer) does not exist",
        ),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        let first = e.to_string().lines().next().unwrap_or_default().to_string();
        assert_eq!((e.sqlstate(), first), (Some(code), said.to_string()), "{sql}");
    }
    // A function's OUT after its VARIADIC is taken, as 18.6 takes it.
    rows(
        &mut w,
        "CREATE FUNCTION s.vfoo(VARIADIC a integer[], OUT r integer) LANGUAGE sql \
         AS 'SELECT array_length(a, 1)'",
    );
    asked(&mut w, "SELECT s.vfoo(1, 2, 3), s.vfoo(VARIADIC ARRAY[1, 2])", &["3|2"]);
}

#[test]
#[cfg(feature = "standalone")]
fn an_sql_value_function_or_a_special_form_in_from_is_one_row_of_its_value() {
    // As 18.6 answered (2026-12-13, `tmp/wrong39e/r640.probe`, `names.probe`).
    let ddl = "CREATE SCHEMA s; \
         CREATE DOMAIN s.d AS integer CHECK (VALUE > 0); \
         CREATE TYPE s.pr AS (f1 integer, f2 integer); \
         CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer);";
    let mut w = Snail::open_writing(&written("valued-from", ddl)).unwrap();
    rows(&mut w, "SET search_path = s, public");
    rows(&mut w, "INSERT INTO s.u VALUES (1, 'q', 1), (2, 'r', 2), (3, 's', 3)");
    for (sql, want) in [
        ("SELECT d = current_date FROM current_date d", "t"),
        ("SELECT current_date = current_date FROM current_date", "t"),
        ("SELECT count(*) FROM current_date", "1"),
        ("SELECT n, d = current_date FROM current_date WITH ORDINALITY o(d, n)", "1|t"),
        ("SELECT x = current_date FROM current_date AS d(x)", "t"),
        (
            "SELECT pg_typeof(a), pg_typeof(b), pg_typeof(c), pg_typeof(d), pg_typeof(e) \
             FROM current_timestamp a, localtime b, localtimestamp c, current_time d, localtime(0) e",
            "timestamp with time zone|time without time zone|timestamp without time zone|\
             time with time zone|time without time zone",
        ),
        ("SELECT * FROM current_schema", "s"),
        ("SELECT * FROM CAST('1' AS int) c", "1"),
        ("SELECT * FROM CAST(NULL AS text) c", "NULL"),
        ("SELECT * FROM CAST(ROW(1, 2) AS s.pr) c", "1|2"),
        ("SELECT * FROM CAST('5' AS s.d) c", "5"),
        ("SELECT u.id, c FROM s.u, LATERAL CAST(u.id AS text) c ORDER BY 1", "1|1;2|2;3|3"),
        ("SELECT u.id, c FROM s.u, CAST(u.id AS text) c ORDER BY 1", "1|1;2|2;3|3"),
        ("SELECT b FROM ROWS FROM (current_date, CAST(1 AS text)) r(a, b)", "1"),
        ("SELECT id FROM s.u JOIN current_date d ON d = current_date ORDER BY id", "1;2;3"),
        ("SELECT * FROM s.u, CAST(2 AS int) c WHERE id = c", "2|r|2|2"),
        ("SELECT * FROM extract(year FROM date '2020-01-02') e", "2020"),
        ("SELECT * FROM trim('  a ') t", "a"),
        ("SELECT * FROM substring('abc' FROM 2) t", "bc"),
        ("SELECT * FROM position('b' IN 'abc') t", "2"),
        ("SELECT * FROM overlay('abc' PLACING 'x' FROM 2) t", "axc"),
        ("SELECT row_to_json(q)::text FROM (SELECT * FROM CAST('1' AS int)) q", "{\"int4\":1}"),
        ("SELECT row_to_json(q)::text FROM (SELECT * FROM CAST('1' AS int) WITH ORDINALITY) q", "{\"int4\":1,\"ordinality\":1}"),
        ("SELECT row_to_json(q)::text FROM (SELECT * FROM CAST('1' AS varchar(3))) q", "{\"varchar\":\"1\"}"),
        ("SELECT row_to_json(q)::text FROM (SELECT * FROM CAST('1' AS s.d)) q", "{\"d\":1}"),
        ("SELECT row_to_json(q)::text FROM (SELECT * FROM extract(year FROM date '2020-01-02')) q", "{\"extract\":2020}"),
        ("SELECT q.btrim FROM (SELECT * FROM trim('  a ')) q", "a"),
        ("SELECT q.substring FROM (SELECT * FROM substring('abc' FROM 2)) q", "bc"),
        ("SELECT q.position FROM (SELECT * FROM position('b' IN 'abc')) q", "2"),
        ("SELECT q.overlay FROM (SELECT * FROM overlay('abc' PLACING 'x' FROM 2)) q", "axc"),
        // The same forms in a select list take the same names.
        ("SELECT q.extract, q.btrim, q.ltrim, q.rtrim FROM (SELECT extract(day FROM date '2020-01-02'), \
          trim(' a '), trim(LEADING FROM ' b'), trim(TRAILING 'x' FROM 'cx')) q", "2|a|b|c"),
        ("SELECT q.substring, q.position, q.overlay FROM (SELECT substring('abc', 2), \
          position('b' IN 'abc'), overlay('abc' PLACING 'x' FROM 2)) q", "bc|2|axc"),
        ("SELECT extract(year FROM current_date) > 2000 FROM s.u WHERE id = 1", "t"),
        ("SELECT 1 FROM s.u WHERE id IS DISTINCT FROM 2 AND trim(BOTH FROM ' x') = 'x' ORDER BY id", "1;1"),
    ] {
        asked(&mut w, sql, &want.split(';').collect::<Vec<_>>());
    }
    for (sql, code, said) in [
        ("SELECT * FROM current_date AS d(x, y)", "42P10", "table \"d\" has 1 columns available but 2 columns specified"),
        ("SELECT * FROM CAST('a' AS int) c", "22P02", "invalid input syntax for type integer: \"a\""),
        ("SELECT * FROM CAST('0' AS s.d) c", "23514", "value for domain d violates check constraint \"d_check\""),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        let first = e.to_string().lines().next().unwrap_or_default().to_string();
        assert_eq!((e.sqlstate(), first), (Some(code), said.to_string()), "{sql}");
    }
    // A role's value refused by name in FROM as in a select list.
    let e = refused(&mut w, "SELECT * FROM session_user");
    assert_eq!(e, refused(&mut w, "SELECT session_user"));
}

#[test]
#[cfg(feature = "standalone")]
fn a_hypothetical_set_name_without_over_is_refused_as_postgresql_s_parser_refuses_it() {
    // As 18.6 answered (2026-12-13, `tmp/wrong39e/o297.probe`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer);";
    let mut w = Snail::open_writing(&written("hypothetical", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.u VALUES (1, 'q', 1), (2, 'r', 2)");
    for (sql, said) in [
        ("SELECT rank()", "window function rank requires an OVER clause"),
        ("SELECT dense_rank()", "window function dense_rank requires an OVER clause"),
        ("SELECT percent_rank()", "window function percent_rank requires an OVER clause"),
        ("SELECT cume_dist()", "window function cume_dist requires an OVER clause"),
        ("SELECT RANK() FROM s.u", "window function rank requires an OVER clause"),
        ("SELECT id, rank() FROM s.u GROUP BY id", "window function rank requires an OVER clause"),
        ("SELECT * FROM rank() c", "window function rank requires an OVER clause"),
        ("SELECT 1 FROM s.u WHERE rank() > 0", "window function rank requires an OVER clause"),
        ("SELECT 1 FROM s.u ORDER BY rank()", "window function rank requires an OVER clause"),
        ("SELECT pg_catalog.rank()", "window function pg_catalog.rank requires an OVER clause"),
        ("SELECT rank(1)", "WITHIN GROUP is required for ordered-set aggregate rank"),
        ("SELECT rank(1) FROM s.u", "WITHIN GROUP is required for ordered-set aggregate rank"),
        ("SELECT rank(DISTINCT 1)", "WITHIN GROUP is required for ordered-set aggregate rank"),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        let first = e.to_string().lines().next().unwrap_or_default().to_string();
        assert_eq!((e.sqlstate(), first), (Some("42809"), said.to_string()), "{sql}");
    }
    asked(&mut w, "SELECT rank(1) WITHIN GROUP (ORDER BY id) FROM s.u", &["1"]);
    asked(&mut w, "SELECT rank() OVER () FROM s.u ORDER BY 1 LIMIT 1", &["1"]);
}

#[cfg(feature = "standalone")]
#[test]
fn a_lateral_subquery_s_calls_are_inlined_before_any_row_and_its_view_prints_lateral_as_18_6() {
    // As 18.6 answered each on 28818 (2026-12-13, `tmp/p35j/l1.sql`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t (id integer PRIMARY KEY, g integer, v integer, w text);";
    let path = written("lateral-inlined", ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    for st in [
        "INSERT INTO s.t VALUES (1, 1, 2, 'a'), (2, 3, 4, 'b')",
        "CREATE VIEW s.vl AS SELECT t.id, x.y FROM s.t, LATERAL (SELECT t.v + 1 AS y) x",
        "CREATE VIEW s.vj AS SELECT t.id, x.y FROM s.t LEFT JOIN LATERAL \
         (SELECT t.v + 1 AS y WHERE t.id > 1) x ON true",
        "SET check_function_bodies = off",
        "CREATE FUNCTION s.z2() RETURNS int LANGUAGE sql AS 'SELEC 1'",
        "CREATE FUNCTION s.z3() RETURNS int LANGUAGE sql AS 'SELECT 1/0'",
        "CREATE FUNCTION s.z4(int) RETURNS int LANGUAGE sql AS 'SELECT nope'",
        "RESET check_function_bodies",
    ] {
        rows(&mut w, st);
    }
    asked(&mut w, "SELECT * FROM s.vl ORDER BY 1", &["1|3", "2|5"]);
    asked(&mut w, "SELECT * FROM s.vj ORDER BY 1", &["1|NULL", "2|5"]);
    asked(
        &mut w,
        "SELECT pg_get_viewdef('s.vl')",
        &[" SELECT t.id,\n    x.y\n   FROM s.t,\n    LATERAL ( SELECT (t.v + 1) AS y) x;"],
    );
    asked(
        &mut w,
        "SELECT pg_get_viewdef('s.vj')",
        &[" SELECT t.id,\n    x.y\n   FROM (s.t\n     LEFT JOIN LATERAL ( SELECT (t.v + 1) AS y\n          \
           WHERE (t.id > 1)) x ON (true));"],
    );
    let ctx = |why: &str, f: &str| format!("{why}\nCONTEXT:  SQL function \"{f}\" during inlining");
    let selec = "syntax error at or near \"SELEC\"";
    let nope = "column \"nope\" does not exist";
    // Over two rows, and again over none.
    for emptied in [false, true] {
        if emptied {
            rows(&mut w, "DELETE FROM s.t");
        }
        for (sql, want) in [
            ("SELECT 1 FROM s.t, LATERAL (SELECT s.z2() AS y) x WHERE false", ctx(selec, "z2")),
            ("SELECT * FROM s.t, LATERAL (SELECT s.z2()) x", ctx(selec, "z2")),
            ("SELECT x.* FROM s.t, LATERAL (SELECT s.z2() AS y) x", ctx(selec, "z2")),
            ("SELECT 1 FROM s.t, LATERAL (SELECT s.z3() AS y) x", ctx("division by zero", "z3")),
            ("SELECT 1 FROM s.t, LATERAL (SELECT s.z4(t.id) AS y) x", ctx(nope, "z4")),
            ("SELECT 1 FROM s.t JOIN LATERAL (SELECT s.z2() AS y) x ON true", ctx(selec, "z2")),
            ("SELECT 1 FROM s.t LEFT JOIN LATERAL (SELECT s.z4(t.v) AS y) x ON true", ctx(nope, "z4")),
            ("SELECT 1 FROM s.t, LATERAL (SELECT y FROM (SELECT s.z2() AS y) q) x", ctx(selec, "z2")),
            ("SELECT 1 FROM s.t, LATERAL (SELECT 1 AS y WHERE s.z2() = 1) x", ctx(selec, "z2")),
        ] {
            assert_eq!(unplaced(&refused(&mut w, sql)), want, "{sql}");
        }
    }
    // Folded away first, as 18.6 folds them.
    asked(&mut w, "SELECT 1 FROM s.t, LATERAL (SELECT t.id AS y) x WHERE false AND s.z2() = 1", &[]);
    asked(&mut w, "SELECT 1 FROM s.t, LATERAL (SELECT 1 AS y WHERE false AND s.z2() = 1) x", &[]);
    assert_eq!(refused(&mut w, "SELECT 1 FROM s.t, LATERAL (SELECT t.nope AS y) x"), "column t.nope does not exist");
}

#[cfg(feature = "standalone")]
#[test]
fn a_body_that_writes_not_inlined_is_refused_as_it_runs_with_18_6_s_context_line_and_query() {
    // As 18.6 refused each on 28818 (2026-12-13, `tmp/p35j/i3.sql`, answers `i3.pg`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t (id integer PRIMARY KEY, g integer, v integer, w text);";
    let path = written("writing-context", ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "SET check_function_bodies = off");
    for st in [
        "CREATE FUNCTION s.wr2() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'INSERT INTO s.nosuch VALUES (1) RETURNING 1'",
        "CREATE FUNCTION s.wr3() RETURNS int LANGUAGE sql AS 'INSERT INTO s.t VALUES (1, 1, 1, ''a''); INSERT INTO s.nosuch VALUES (1) RETURNING 1'",
        "CREATE FUNCTION s.wr4() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'INSERT INTO s.t (id, nope) VALUES (1, 1) RETURNING 1'",
        "CREATE FUNCTION s.wr5() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'INSERT INTO s.t VALUES (1/0, 1, 1, ''a'') RETURNING 1'",
        "CREATE FUNCTION s.wr6() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'UPDATE s.t SET v = 1 WHERE nope = 1 RETURNING 1'",
        "CREATE FUNCTION s.wr7() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'DELETE FROM s.t WHERE id = 1; SELECT 1/0'",
        "CREATE FUNCTION s.wr8() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'INSERT INTO s.t VALUES (2, 1, 1, ''a''); INSERT INTO s.t VALUES (2, 1, 1, ''a'') RETURNING 1'",
        "CREATE FUNCTION s.wr9() RETURNS int LANGUAGE sql AS 'INSERT INTO s.t VALUES (3, 1, 1, ''a''); INSERT INTO s.t VALUES (3, 1, 1, ''a'') RETURNING 1'",
    ] {
        rows(&mut w, st);
    }
    let at = |why: &str, f: &str, n: usize| format!("{why}\nCONTEXT:  SQL function \"{f}\" statement {n}");
    let nosuch = "relation \"s.nosuch\" does not exist";
    let one = "INSERT INTO s.nosuch VALUES (1) RETURNING 1";
    let key = |k: i32| format!("duplicate key value violates unique constraint \"t_pkey\"\nDETAIL:  Key (id)=({k}) already exists.");
    for (sql, want) in [
        ("SELECT s.wr2()", at(&format!("{nosuch}\nLINE 1: {one}\n                    ^\nQUERY:  {one}"), "wr2", 1)),
        (
            "SELECT s.wr3()",
            at(
                &format!(
                    "{nosuch}\nLINE 1: ...NSERT INTO s.t VALUES (1, 1, 1, 'a'); INSERT INTO s.nosuch V...\n{}^\n\
                     QUERY:  INSERT INTO s.t VALUES (1, 1, 1, 'a'); {one}",
                    " ".repeat(61)
                ),
                "wr3",
                2,
            ),
        ),
        (
            "SELECT s.wr4()",
            at(
                "column \"nope\" of relation \"t\" does not exist\nLINE 1: INSERT INTO s.t (id, nope) VALUES (1, 1) RETURNING 1\n                             ^\n\
                 QUERY:  INSERT INTO s.t (id, nope) VALUES (1, 1) RETURNING 1",
                "wr4",
                1,
            ),
        ),
        ("SELECT s.wr5()", at("division by zero", "wr5", 1)),
        (
            "SELECT s.wr6()",
            at(
                "column \"nope\" does not exist\nLINE 1: UPDATE s.t SET v = 1 WHERE nope = 1 RETURNING 1\n                                   ^\n\
                 QUERY:  UPDATE s.t SET v = 1 WHERE nope = 1 RETURNING 1",
                "wr6",
                1,
            ),
        ),
        ("SELECT s.wr7()", at("division by zero", "wr7", 2)),
        ("SELECT s.wr8()", at(&key(2), "wr8", 2)),
        ("SELECT s.wr9()", at(&key(3), "wr9", 2)),
    ] {
        assert_eq!(refused(&mut w, sql), want, "{sql}");
    }
    asked(&mut w, "SELECT count(*) FROM s.t", &["0"]);
}

#[cfg(feature = "standalone")]
#[test]
fn a_quoted_body_is_read_again_at_each_call_under_the_caller_s_path_and_a_missing_function_named_as_18_6() {
    // As 18.6 answered each on 28818 (2026-12-13, `tmp/p35j/i4.sql`, answers `i4.pg`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t (id integer PRIMARY KEY, g integer, v integer, w text);";
    let path = written("read-again", ddl);
    let mut w = Snail::open_writing(&path).unwrap();
    for st in [
        "CREATE TABLE s.t2 (a int)",
        "CREATE FUNCTION s.g1() RETURNS int LANGUAGE sql AS 'SELECT a FROM s.t2'",
        "CREATE FUNCTION s.g3() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'SELECT a FROM s.t2'",
        "CREATE FUNCTION s.g4() RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT 1 FROM s.t2'",
        "CREATE FUNCTION s.g5() RETURNS SETOF int LANGUAGE sql AS 'SELECT a FROM s.t2'",
        "SET search_path = s, public",
        "CREATE FUNCTION s.g6() RETURNS int LANGUAGE sql AS 'SELECT a FROM t2'",
        "RESET search_path",
    ] {
        rows(&mut w, st);
    }
    let placed = |why: &str, body: &str, at: usize, f: &str, stage: &str| {
        format!("{why}\nLINE 1: {body}\n{}^\nQUERY:  {body}\nCONTEXT:  SQL function \"{f}\" {stage}", " ".repeat(8 + at))
    };
    asked(&mut w, "SELECT s.g1()", &["NULL"]);
    let bare = placed("relation \"t2\" does not exist", "SELECT a FROM t2", 14, "g6", "during inlining");
    // The body made under `s` is read under the path of the call.
    assert_eq!(refused(&mut w, "SELECT s.g6()"), bare);
    rows(&mut w, "SET search_path = s, public");
    asked(&mut w, "SELECT s.g6()", &["NULL"]);
    rows(&mut w, "RESET search_path");
    // Its table dropped since, each call refused as 18.6 reads it again, before any row.
    rows(&mut w, "DROP TABLE s.t2");
    let gone = |f: &str, stage: &str| placed("relation \"s.t2\" does not exist", "SELECT a FROM s.t2", 14, f, stage);
    for (sql, want) in [
        ("SELECT s.g1()", gone("g1", "during inlining")),
        ("SELECT s.g1() FROM s.t", gone("g1", "during inlining")),
        ("SELECT 1 FROM s.t WHERE s.g1() = 1", gone("g1", "during inlining")),
        ("SELECT s.g3()", gone("g3", "statement 1")),
        (
            "SELECT s.g4()",
            placed("relation \"s.t2\" does not exist", "SELECT 1 FROM s.t2", 14, "g4", "statement 1"),
        ),
        ("SELECT s.g5()", gone("g5", "statement 1")),
        ("SELECT s.g6()", bare.clone()),
    ] {
        assert_eq!(refused(&mut w, sql), want, "{sql}");
    }
    rows(&mut w, "SET search_path = s, public");
    assert_eq!(refused(&mut w, "SELECT s.g6()"), bare);
    rows(&mut w, "RESET search_path");
    // A call of no function: its name as written, the HINT on its own line.
    let hint = "HINT:  No function matches the given name and argument types. You might need to add explicit type casts.";
    let none = |sig: &str, body: &str, at: usize, f: &str, stage: &str| {
        format!(
            "function {sig} does not exist\nLINE 1: {body}\n{}^\n{hint}\nQUERY:  {body}\nCONTEXT:  SQL function \"{f}\" {stage}",
            " ".repeat(8 + at)
        )
    };
    rows(&mut w, "SET check_function_bodies = off");
    for st in [
        "CREATE FUNCTION s.h2() RETURNS int LANGUAGE sql AS 'SELECT nofn(1)'",
        "CREATE FUNCTION s.h3() RETURNS int LANGUAGE sql AS 'SELECT s.nofn(1)'",
        "CREATE FUNCTION s.h4() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'SELECT nofn(1)'",
        "CREATE FUNCTION s.h5() RETURNS int LANGUAGE sql AS 'SELECT nofn(1, ''a'')'",
        "CREATE FUNCTION s.h6() RETURNS int LANGUAGE sql AS 'SELECT 1 FROM s.t WHERE nofn(id) = 1'",
    ] {
        rows(&mut w, st);
    }
    rows(&mut w, "RESET check_function_bodies");
    for (sql, want) in [
        ("SELECT s.h2()", none("nofn(integer)", "SELECT nofn(1)", 7, "h2", "during inlining")),
        ("SELECT s.h3()", none("s.nofn(integer)", "SELECT s.nofn(1)", 7, "h3", "during inlining")),
        ("SELECT s.h4()", none("nofn(integer)", "SELECT nofn(1)", 7, "h4", "statement 1")),
        ("SELECT s.h5()", none("nofn(integer, unknown)", "SELECT nofn(1, 'a')", 7, "h5", "during inlining")),
        (
            "SELECT s.h6()",
            none("nofn(integer)", "SELECT 1 FROM s.t WHERE nofn(id) = 1", 24, "h6", "during inlining"),
        ),
        ("SELECT s.nofn(1)", format!("function s.nofn(integer) does not exist\n{hint}")),
    ] {
        assert_eq!(refused(&mut w, sql), want, "{sql}");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn rows_or_groups_along_an_order_s_first_levels_are_sorted_a_run_at_a_time_under_a_limit() {
    // Rows grouping none whose ORDER BY leads with an order's first levels, and groups whose ORDER
    // BY's first items lead an order where none leads with all of the GROUP BY, are read along it
    // and sorted a run of those levels' values at a time, none read past where 18.6's Incremental
    // Sort stops. As 18.6 answered (2026-12-13, `tmp/y32/w436.probe`, `w437.probe`).
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.k (a integer, b integer, v integer, PRIMARY KEY (a, b)); \
         CREATE TABLE sq.m (g integer, id integer); CREATE INDEX m_g ON sq.m (g); \
         ALTER TABLE sq.m CLUSTER ON m_g;";
    let mut w = Snail::open_writing(&written("runs-sorted", ddl)).unwrap();
    rows(&mut w, "INSERT INTO sq.k SELECT g / 10, g % 10, g FROM generate_series(1, 300) g");
    rows(
        &mut w,
        "INSERT INTO sq.m SELECT CASE WHEN g % 50 = 0 THEN NULL ELSE g / 10 END, g \
         FROM generate_series(1, 300) g",
    );
    let k = "FROM sq.k k WHERE 1 / (k.v - 11) < 1";
    let m = "FROM sq.m m WHERE 1 / (m.id - 11) < 1";
    for (sql, want) in [
        (format!("SELECT k.a, k.v {k} ORDER BY 1 DESC, 2 LIMIT 3"), "30|300;29|290;29|291"),
        (format!("SELECT k.a, k.b {k} ORDER BY 1 DESC, 2 LIMIT 3"), "30|0;29|0;29|1"),
        (
            "SELECT k.a, k.v FROM sq.k k WHERE 1 / (k.v - 290) < 1 ORDER BY 1, 2 DESC LIMIT 3".to_string(),
            "0|9;0|8;0|7",
        ),
        (format!("SELECT k.a, k.v {k} ORDER BY 1 DESC, 2 DESC LIMIT 3"), "30|300;29|299;29|298"),
        (format!("SELECT k.a, k.v {k} ORDER BY 1 DESC, 2 LIMIT 3 OFFSET 10"), "29|299;28|280;28|281"),
        (format!("SELECT k.a, k.v {k} ORDER BY 1 DESC, 2 FETCH FIRST 3 ROWS ONLY"), "30|300;29|290;29|291"),
        (format!("SELECT k.a, k.v {k} ORDER BY 1 DESC, k.v + 0 LIMIT 3"), "30|300;29|290;29|291"),
        (format!("SELECT k.a, k.b, k.v {k} ORDER BY 1 DESC, 3 LIMIT 3"), "30|0|300;29|0|290;29|1|291"),
        (format!("SELECT k.a + 0, k.v {k} ORDER BY k.a DESC, 2 LIMIT 3"), "30|300;29|290;29|291"),
        (format!("SELECT count(*) FROM (SELECT k.a, k.v {k} ORDER BY 1 DESC, 2 LIMIT 3) x"), "3"),
        (format!("SELECT m.g, m.id {m} ORDER BY 1 DESC, 2 LIMIT 3"), "NULL|50;NULL|100;NULL|150"),
        (format!("SELECT m.g, m.id {m} GROUP BY m.g, m.id ORDER BY 1 DESC, 2 LIMIT 3"), "NULL|50;NULL|100;NULL|150"),
        (
            "SELECT m.g, m.id FROM sq.m m WHERE 1 / (m.id - 290) < 1 GROUP BY m.g, m.id \
             ORDER BY 1, 2 DESC LIMIT 3"
                .to_string(),
            "0|9;0|8;0|7",
        ),
        (
            format!("SELECT m.g, m.id, count(*) {m} GROUP BY m.g, m.id ORDER BY 1 DESC, 2 LIMIT 3"),
            "NULL|50|1;NULL|100|1;NULL|150|1",
        ),
        (
            format!("SELECT m.g, m.id {m} GROUP BY m.g, m.id ORDER BY 1 DESC, 2 LIMIT 3 OFFSET 12"),
            "29|296;29|297;29|298",
        ),
        (format!("SELECT m.g, m.id {m} GROUP BY m.g, m.id ORDER BY 1 DESC LIMIT 3"), "NULL|50;NULL|100;NULL|150"),
        (format!("SELECT m.g, m.id {m} GROUP BY m.id, m.g ORDER BY 1 DESC LIMIT 3"), "NULL|50;NULL|100;NULL|150"),
        (
            format!("SELECT m.g, m.id {m} GROUP BY m.g, m.id HAVING m.id > 5 ORDER BY 1 DESC, 2 LIMIT 3"),
            "NULL|50;NULL|100;NULL|150",
        ),
        (
            format!("SELECT count(*) FROM (SELECT m.g, m.id {m} GROUP BY m.g, m.id ORDER BY 1 DESC, 2 LIMIT 3) x"),
            "3",
        ),
    ] {
        asked(&mut w, &sql, &want.split(';').collect::<Vec<_>>());
    }
    let many = rows(&mut w, &format!("SELECT m.g, m.id {m} GROUP BY m.g, m.id ORDER BY 1 DESC, 2 LIMIT 25"));
    assert_eq!(many[5..8], ["NULL|300", "29|290", "29|291"]);
    assert_eq!(many[24], "28|288");
    assert!(rows(&mut w, &format!("SELECT k.a, k.v {k} ORDER BY 1 DESC, 2 LIMIT 0")).is_empty());
    let sql = format!("SELECT k.a, k.v {k} ORDER BY 1 DESC NULLS LAST, 2 LIMIT 3");
    assert!(refused(&mut w, &sql).contains("division by zero"), "{sql}");
}

#[test]
#[cfg(feature = "standalone")]
fn a_group_folding_nothing_is_handed_on_at_its_first_row_and_a_call_goes_into_a_derived_table() {
    // Groups along an order folding no aggregate are handed on at their first row, as 18.6's Group
    // hands one on, so a LIMIT reads no row of the group after its last; a condition holding calls
    // goes into a derived table as 18.6 pushes it, a volatile one too where the derived table is
    // neither DISTINCT nor windowed. As 18.6 answered (2026-12-13, `tmp/y32/c329.probe`,
    // `c330.probe`), with the calls it made.
    let ddl = "CREATE SCHEMA sq; \
         CREATE TABLE sq.u (id integer PRIMARY KEY, g integer NOT NULL, p integer NOT NULL); \
         CREATE TABLE sq.k (a integer, b integer, v integer, PRIMARY KEY (a, b)); \
         CREATE TABLE sq.d (id integer PRIMARY KEY, s text); CREATE TABLE sq.w (id integer, v integer); \
         CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql \
         AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w';";
    let mut w = Snail::open_writing(&written("first-handed", ddl)).unwrap();
    rows(&mut w, "INSERT INTO sq.u SELECT g, g / 500, g % 2 FROM generate_series(1, 3000) g");
    rows(&mut w, "INSERT INTO sq.k SELECT g / 10, g % 10, g FROM generate_series(1, 300) g");
    rows(
        &mut w,
        "INSERT INTO sq.d VALUES (1, 'a'), (2, 'A'), (3, 'b'), (4, 'B'), (5, 'c'), (6, 'd'), \
         (7, 'D'), (8, NULL)",
    );
    let u = "FROM sq.u u WHERE sq.sevw(u.id) > 0 GROUP BY u.id";
    let k = "FROM sq.k k WHERE sq.sevw(k.v) > 0 GROUP BY k.a";
    let x = "FROM (SELECT d.s, sq.sevw(d.id) AS n FROM sq.d d) x";
    for (sql, want, calls) in [
        (format!("SELECT u.id {u} ORDER BY 1 DESC LIMIT 2"), "3000;2999", "2"),
        (format!("SELECT * FROM (SELECT u.id {u} ORDER BY 1 DESC LIMIT 2) x"), "3000;2999", "2"),
        (format!("SELECT u.id {u} ORDER BY 1 LIMIT 2"), "1;2", "2"),
        (format!("SELECT u.id, count(*) {u} ORDER BY 1 LIMIT 2"), "1|1;2|1", "3"),
        (format!("SELECT k.a {k} ORDER BY 1 LIMIT 2"), "0;1", "10"),
        (format!("SELECT k.a {k} ORDER BY 1 DESC LIMIT 2"), "30;29", "2"),
        (format!("SELECT k.a, k.b {k}, k.b ORDER BY 1 LIMIT 2"), "0|1;0|2", "2"),
        (format!("SELECT u.id {u} HAVING u.id > 1 ORDER BY 1 LIMIT 2"), "2;3", "2"),
        (format!("SELECT u.id {u} HAVING u.id % 2 = 0 ORDER BY 1 LIMIT 2"), "2;4", "2"),
        (format!("SELECT k.a {k} HAVING k.a > 0 ORDER BY 1 LIMIT 2"), "1;2", "11"),
        (format!("SELECT u.id {u} ORDER BY 1 LIMIT 2 OFFSET 1"), "2;3", "3"),
        (format!("SELECT u.id, u.id + 1 {u} ORDER BY 1 LIMIT 2"), "1|2;2|3", "2"),
        (format!("SELECT x.s, count(*) {x} GROUP BY x.s HAVING upper(x.s) = 'A' ORDER BY 1"), "A|1;a|1", "2"),
        (format!("SELECT x.s, count(*) {x} WHERE length(x.s) > 1 GROUP BY x.s ORDER BY 1"), "", "0"),
        (
            format!("SELECT x.s, count(*) {x} WHERE lower(upper(x.s)) = 'a' AND x.s <> 'b' GROUP BY x.s ORDER BY 1"),
            "A|1;a|1",
            "2",
        ),
        (format!("SELECT x.s, count(*) {x} WHERE coalesce(x.s, 'z') = 'a' GROUP BY x.s ORDER BY 1"), "a|1", "1"),
        (format!("SELECT x.s, count(*) {x} WHERE x.s = to_char(now(), '\"a\"') GROUP BY x.s ORDER BY 1"), "a|1", "1"),
        (
            format!("SELECT x.s, count(*) {x} WHERE abs(x.n) > 0 AND upper(x.s) = 'A' GROUP BY x.s ORDER BY 1"),
            "A|1;a|1",
            "2",
        ),
        (
            "SELECT x.s, count(*) FROM (SELECT d.s, sq.sevw(d.id) AS n FROM sq.d d UNION ALL \
             SELECT d.s, sq.sevw(d.id) FROM sq.d d) x WHERE upper(x.s) = 'A' GROUP BY x.s ORDER BY 1"
                .to_string(),
            "A|2;a|2",
            "4",
        ),
        (format!("SELECT x.s {x} WHERE upper(x.s) = 'A' ORDER BY 1"), "A;a", "2"),
        (format!("SELECT x.s, count(*) {x} WHERE upper(x.s COLLATE \"C\") = 'A' GROUP BY x.s ORDER BY 1"), "A|1;a|1", "2"),
        (format!("SELECT x.s, count(*) {x} WHERE x.s = ANY (ARRAY['a']) GROUP BY x.s ORDER BY 1"), "a|1", "1"),
        (
            format!("SELECT x.s, count(*) {x} WHERE upper(x.s) || random()::text <> 'A' GROUP BY x.s ORDER BY 1"),
            "A|1;B|1;D|1;a|1;b|1;c|1;d|1",
            "7",
        ),
    ] {
        rows(&mut w, "DELETE FROM sq.w");
        let want: Vec<&str> = want.split(';').filter(|r| !r.is_empty()).collect();
        asked(&mut w, &sql, &want);
        asked(&mut w, "SELECT count(*) FROM sq.w", &[calls]);
    }
    asked(
        &mut w,
        "SELECT x.s, x.m FROM (SELECT d.s, max(d.id) AS m FROM sq.d d GROUP BY d.s) x \
         WHERE upper(x.s) = 'A' AND abs(x.m) > 0 ORDER BY 1",
        &["A|2", "a|1"],
    );
}

#[test]
#[cfg(all(feature = "standalone", feature = "collations"))]
fn a_missing_relation_is_refused_before_a_missing_collation_where_18_6_reads_it_first() {
    // 18.6 reads a statement's WITH, then each FROM item in turn, then the rest: a relation its FROM
    // names that is not found is refused before a COLLATE after it names a collation none holds.
    // Without the feature `collations` any name a library might hold is taken.
    // As 18.6 answered (2026-12-13, `tmp/y32/o301.probe`).
    let ddl = "CREATE SCHEMA sq; CREATE TABLE sq.c (id integer PRIMARY KEY, s text);";
    let mut w = Snail::open_writing(&written("missing-first", ddl)).unwrap();
    let no_relation = |n: &str| format!("relation \"{n}\" does not exist");
    let no_collation = "collation \"nosuch\" for encoding \"UTF8\" does not exist".to_string();
    for (sql, want) in [
        ("SELECT * FROM sq.nosuch WHERE s = 'a' COLLATE \"nosuch\"", no_relation("sq.nosuch")),
        ("SELECT * FROM sq.c WHERE s = 'a' COLLATE \"nosuch\"", no_collation.clone()),
        ("SELECT * FROM nosuch WHERE s = 'a' COLLATE \"nosuch\"", no_relation("nosuch")),
        ("SELECT 'a' COLLATE \"nosuch\" FROM sq.nosuch", no_relation("sq.nosuch")),
        (
            "SELECT * FROM sq.c c JOIN sq.nosuch n ON n.id = c.id WHERE c.s = 'a' COLLATE \"nosuch\"",
            no_relation("sq.nosuch"),
        ),
        (
            "SELECT * FROM sq.c c WHERE c.s = 'a' COLLATE \"nosuch\" AND c.id IN (SELECT id FROM sq.nosuch)",
            no_collation.clone(),
        ),
        ("WITH w AS (SELECT 1 AS id) SELECT * FROM w WHERE 'a' = 'a' COLLATE \"nosuch\"", no_collation.clone()),
        ("SELECT * FROM sq.c WHERE s = 'a' COLLATE nope.ci", "schema \"nope\" does not exist".to_string()),
        ("SELECT * FROM sq.nosuch WHERE s = 'a' COLLATE nope.ci", no_relation("sq.nosuch")),
        ("SELECT * FROM (SELECT 'a' COLLATE \"nosuch\" AS s) x, sq.nosuch", no_collation.clone()),
        ("UPDATE sq.nosuch SET s = 'a' COLLATE \"nosuch\"", no_relation("sq.nosuch")),
        ("SELECT * FROM pg_class WHERE relname = 'a' COLLATE \"nosuch\"", no_collation.clone()),
        ("SELECT * FROM information_schema.tables WHERE table_name = 'a' COLLATE \"nosuch\"", no_collation),
    ] {
        let e = refused(&mut w, sql);
        assert!(e.starts_with(&want), "{sql}: {e}");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn an_array_argument_takes_an_array_parameter_whose_element_its_element_casts_to_implicitly() {
    // As 18.6 answered (2026-12-14, `tmp/wrong39f/r644.probe`, `r644b.probe`).
    let ddl = "CREATE SCHEMA s; \
         CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer); \
         CREATE FUNCTION s.xb(a bigint[]) RETURNS text LANGUAGE sql \
           AS 'SELECT pg_typeof(a)::text || '':'' || a::text'; \
         CREATE FUNCTION s.vb(VARIADIC a bigint[]) RETURNS text LANGUAGE sql \
           AS 'SELECT pg_typeof(a)::text || '':'' || a::text'; \
         CREATE FUNCTION s.xn(a numeric[]) RETURNS text LANGUAGE sql AS 'SELECT a::text'; \
         CREATE FUNCTION s.xt(a text[]) RETURNS text LANGUAGE sql \
           AS 'SELECT pg_typeof(a)::text || '':'' || a::text'; \
         CREATE FUNCTION s.xd(a double precision[]) RETURNS text LANGUAGE sql AS 'SELECT a::text'; \
         CREATE FUNCTION s.xs(a smallint[]) RETURNS text LANGUAGE sql AS 'SELECT a::text'; \
         CREATE FUNCTION s.xz(a timestamptz[]) RETURNS text LANGUAGE sql AS 'SELECT a::text'; \
         CREATE FUNCTION s.xo(a bigint[]) RETURNS text LANGUAGE sql AS 'SELECT ''big'''; \
         CREATE FUNCTION s.xo(a numeric[]) RETURNS text LANGUAGE sql AS 'SELECT ''num'''; \
         CREATE FUNCTION s.xq(a bigint[]) RETURNS SETOF bigint LANGUAGE sql AS 'SELECT unnest(a)'; \
         CREATE PROCEDURE s.pb(a bigint[]) LANGUAGE sql \
           AS 'INSERT INTO s.u SELECT x, ''b'', x FROM unnest(a) x';";
    let mut w = Snail::open_writing(&written("array-implicit", ddl)).unwrap();
    rows(&mut w, "SET search_path = s, public");
    rows(&mut w, "INSERT INTO s.u VALUES (1, 'q', 1), (2, 'r', 2)");
    for (sql, want) in [
        ("SELECT s.xb(ARRAY[1, 2])", "bigint[]:{1,2}"),
        ("SELECT s.xb(ARRAY[1, 2]::bigint[])", "bigint[]:{1,2}"),
        ("SELECT s.xb(ARRAY[1::smallint])", "bigint[]:{1}"),
        ("SELECT s.xb('{3,4}')", "bigint[]:{3,4}"),
        ("SELECT s.xb(ARRAY[[1, 2], [3, 4]])", "bigint[]:{{1,2},{3,4}}"),
        ("SELECT s.xb(NULL::integer[])", "NULL"),
        ("SELECT s.xb(ARRAY[NULL::integer])", "bigint[]:{NULL}"),
        ("SELECT s.xb(a => ARRAY[5])", "bigint[]:{5}"),
        ("SELECT s.vb(VARIADIC ARRAY[1, 2])", "bigint[]:{1,2}"),
        ("SELECT s.vb(1, 2)", "bigint[]:{1,2}"),
        ("SELECT s.vb(VARIADIC a => ARRAY[7])", "bigint[]:{7}"),
        ("SELECT s.vb(VARIADIC '{8}')", "bigint[]:{8}"),
        ("SELECT s.vb(VARIADIC ARRAY[]::integer[])", "bigint[]:{}"),
        ("SELECT s.xn(ARRAY[1, 2])", "{1,2}"),
        ("SELECT s.xn(ARRAY[1::bigint])", "{1}"),
        ("SELECT s.xt(ARRAY['a'::varchar])", "text[]:{a}"),
        ("SELECT s.xt(ARRAY['a'::char(2)])", "text[]:{a}"),
        ("SELECT s.xd(ARRAY[1, 2])", "{1,2}"),
        ("SELECT s.xd(ARRAY[1.25])", "{1.25}"),
        ("SELECT s.xz(ARRAY[date '2020-01-02'])", "{\"2020-01-02 00:00:00+00\"}"),
        ("SELECT * FROM s.xq(ARRAY[1, 2])", "1;2"),
        ("SELECT x, pg_typeof(x) FROM s.xq(ARRAY[3]) x", "3|bigint"),
        ("SELECT s.xb(ARRAY(SELECT id FROM s.u WHERE id < 3 ORDER BY id))", "bigint[]:{1,2}"),
        ("SELECT s.xb(array_agg(id ORDER BY id)) FROM s.u WHERE id < 3", "bigint[]:{1,2}"),
    ] {
        assert_eq!(rows(&mut w, sql).join(";"), want, "{sql}");
    }
    rows(&mut w, "CALL s.pb(ARRAY[10, 11])");
    asked(&mut w, "SELECT id FROM s.u WHERE id >= 10 ORDER BY id", &["10", "11"]);
    for (sql, call) in [
        ("SELECT s.xb(ARRAY[1.5])", "s.xb(numeric[])"),
        ("SELECT s.vb(VARIADIC ARRAY[1.5])", "s.vb(numeric[])"),
        ("SELECT s.vb(VARIADIC ARRAY['1'])", "s.vb(text[])"),
        ("SELECT s.xn(ARRAY[1.5::float8])", "s.xn(double precision[])"),
        ("SELECT s.xt(ARRAY[1])", "s.xt(integer[])"),
        ("SELECT s.xs(ARRAY[1, 2])", "s.xs(integer[])"),
    ] {
        assert_eq!(refused(&mut w, sql), no_function(call), "{sql}");
    }
    assert_eq!(
        refused(&mut w, "SELECT s.xo(ARRAY[1])"),
        "function s.xo(integer[]) is not unique\nHINT:  Could not choose a best candidate function. You might \
         need to add explicit type casts."
    );
}

#[cfg(feature = "standalone")]
#[test]
fn a_body_refused_as_it_is_made_is_placed_in_the_create_statement() {
    // As 18.6 refused each on 28818 (2026-12-14, `tmp/p35k/o289.sql`, `o289b.sql`, answers `*.pg`).
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t2 (a integer);";
    let mut w = Snail::open_writing(&written("placed-made", ddl)).unwrap();
    let hint = "\nHINT:  No function matches the given name and argument types. You might need to add explicit type casts.";
    // The words, the LINE, a caret under its column `at` (from 1), and what follows.
    let placed = |why: &str, line: &str, at: usize, rest: &str| format!("{why}\n{line}\n{}^{rest}", " ".repeat(at - 1));
    for (sql, want) in [
        (
            "CREATE FUNCTION s.h1() RETURNS int LANGUAGE sql AS 'SELECT nofn(1)';",
            placed("function nofn(integer) does not exist", "LINE 1: ...UNCTION s.h1() RETURNS int LANGUAGE sql AS 'SELECT nofn(1)';", 63, hint),
        ),
        (
            "CREATE FUNCTION s.g2() RETURNS int LANGUAGE sql AS 'SELECT a FROM t2';",
            placed("relation \"t2\" does not exist", "LINE 1: ...CTION s.g2() RETURNS int LANGUAGE sql AS 'SELECT a FROM t2';", 68, ""),
        ),
        (
            "CREATE FUNCTION s.g3() RETURNS int LANGUAGE sql AS $$SELECT b FROM s.t2$$;",
            placed("column \"b\" does not exist", "LINE 1: ...CTION s.g3() RETURNS int LANGUAGE sql AS $$SELECT b FROM s.t...", 62, ""),
        ),
        (
            "CREATE FUNCTION s.gq() RETURNS text LANGUAGE sql AS 'SELECT ''a'' || x';",
            placed("column \"x\" does not exist", "LINE 1: ...ION s.gq() RETURNS text LANGUAGE sql AS 'SELECT ''a'' || x';", 69, ""),
        ),
        (
            "CREATE FUNCTION s.g6() RETURNS int\n  LANGUAGE sql\n  AS 'SELECT 1;\nSELECT a FROM nosuch';",
            placed("relation \"nosuch\" does not exist", "LINE 4: SELECT a FROM nosuch';", 23, ""),
        ),
        (
            "CREATE FUNCTION s.g8() RETURNS int LANGUAGE sql AS 'SELECT 1 FROM';",
            placed("syntax error at end of input", "LINE 1: ...FUNCTION s.g8() RETURNS int LANGUAGE sql AS 'SELECT 1 FROM';", 70, ""),
        ),
        (
            "CREATE FUNCTION s.b11() RETURNS integer LANGUAGE sql AS 'SELEC 1';",
            placed("syntax error at or near \"SELEC\"", "LINE 1: ... FUNCTION s.b11() RETURNS integer LANGUAGE sql AS 'SELEC 1';", 63, ""),
        ),
        (
            "CREATE FUNCTION s.b12() RETURNS integer LANGUAGE sql AS 'SELECT ''abc';",
            placed("unterminated quoted string at or near \"'abc\"", "LINE 1: ...TION s.b12() RETURNS integer LANGUAGE sql AS 'SELECT ''abc';", 65, ""),
        ),
        (
            "CREATE FUNCTION s.r1() RETURNS int LANGUAGE sql RETURN nofn(1);",
            placed("function nofn(integer) does not exist", "LINE 1: ...ATE FUNCTION s.r1() RETURNS int LANGUAGE sql RETURN nofn(1);", 64, hint),
        ),
        (
            "CREATE FUNCTION s.r2() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT a FROM nosuch; END;",
            placed("relation \"nosuch\" does not exist", "LINE 1: ...TURNS int LANGUAGE sql BEGIN ATOMIC SELECT a FROM nosuch; EN...", 62, ""),
        ),
        (
            "CREATE PROCEDURE s.p1() LANGUAGE sql AS 'INSERT INTO s.nosuch VALUES (1)';",
            placed("relation \"s.nosuch\" does not exist", "LINE 1: ...ATE PROCEDURE s.p1() LANGUAGE sql AS 'INSERT INTO s.nosuch V...", 62, ""),
        ),
        // The body written twice in the statement: placed in the body, with it as the QUERY.
        (
            "CREATE FUNCTION s.gw() RETURNS int LANGUAGE sql SET application_name = 'SELECT x' AS 'SELECT x';",
            placed("column \"x\" does not exist", "LINE 1: SELECT x", 16, "\nQUERY:  SELECT x"),
        ),
    ] {
        assert_eq!(refused(&mut w, sql), want, "{sql}");
    }
}
