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
        ("SELECT c1.plus(2147483647, 1)", "integer out of range".to_string()),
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
        let code = if why.starts_with("subquery") { "42601" } else { "42P13" };
        assert_eq!((e.sqlstate(), e.to_string()), (Some(code), why), "{body}");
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
        assert_eq!((e.sqlstate(), e.to_string()), (Some(code), why), "{body}");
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
        assert_eq!(e.to_string(), why, "{body}");
    }
    let ddl = format!(
        "{tables} CREATE FUNCTION dn.e(x integer) RETURNS integer LANGUAGE sql \
         RETURN (SELECT max(g) FROM dn.a WHERE id = y);"
    );
    assert_eq!(Catalog::parse(&ddl).unwrap_err().to_string(), "column \"y\" does not exist");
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
    let zero = |w: &mut Snail, sql: &str| {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), e.to_string().as_str()), (Some("22012"), "division by zero"), "{sql}");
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
                 statement must return exactly one column."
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
                "new row for relation \"c\" violates check constraint \"c_r_check\": Failing row \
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
        refused(&mut w, "CREATE FUNCTION c9.bad(integer) RETURNS integer LANGUAGE sql AS 'SELECT y'"),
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
        ("CREATE OR REPLACE FUNCTION f(a integer) RETURNS integer LANGUAGE sql AS 'SELECT ''x''::text'", "42P13", "return type mismatch in function declared to return integer\nDETAIL:  Actual return type is text.".into()),
        ("CREATE OR REPLACE FUNCTION r(a integer) RETURNS bigint LANGUAGE sql RETURN nosuch", "42703", "column \"nosuch\" does not exist".into()),
        ("CREATE OR REPLACE FUNCTION r(b integer) RETURNS integer LANGUAGE sql RETURN 'x'::text", "42P13", format!("cannot change name of input parameter \"a\"{}", hint("r(integer)"))),
        ("CREATE OR REPLACE FUNCTION r(b integer DEFAULT 'x') RETURNS integer LANGUAGE sql RETURN 1", "22P02", "invalid input syntax for type integer: \"x\"".into()),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), e.to_string()), (Some(code), words), "{sql}");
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
        assert_eq!(
            refused(&mut w, sql),
            format!("return type mismatch in function declared to return rt.t\nDETAIL:  {detail}"),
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
    assert_eq!(refused(&mut w, "SELECT ms.z(0)"), "division by zero");
    let mismatch = "return type mismatch in function declared to return integer\nDETAIL:  ";
    for (sql, want) in [
        ("CREATE FUNCTION ms.bad1(a integer) RETURNS integer LANGUAGE sql AS 'SELECT nosuch; SELECT 1'", "column \"nosuch\" does not exist".to_string()),
        ("CREATE FUNCTION ms.bad2(a integer) RETURNS integer LANGUAGE sql AS 'SELECT 1; SELECT ''x''::text'", format!("{mismatch}Actual return type is text.")),
        (
            "CREATE FUNCTION ms.bad5() RETURNS integer LANGUAGE sql AS 'SELECT 1; COMMIT'",
            format!("{mismatch}Function's final statement must be SELECT or INSERT/UPDATE/DELETE/MERGE RETURNING."),
        ),
        ("CREATE FUNCTION ms.bad6() RETURNS integer LANGUAGE sql BEGIN ATOMIC SELECT 1; SELECT nosuch; END", "column \"nosuch\" does not exist".to_string()),
    ] {
        assert_eq!(refused(&mut w, sql), want, "{sql}");
    }
    // A body that writes is made as 18.6 makes it, and its call refused by name.
    rows(&mut w, "CREATE FUNCTION ms.wr(a integer) RETURNS integer LANGUAGE sql AS 'INSERT INTO ms.t VALUES (a, a); SELECT a'");
    assert_eq!(
        refused(&mut w, "SELECT ms.wr(3)"),
        "ms.wr: a body that writes is not called: the statement calling it reads one generation"
    );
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
    let duplicate = |k: i32| {
        format!("duplicate key value violates unique constraint \"t_pkey\": Key (id)=({k}) already exists.")
    };
    assert_eq!(refused(&mut w, "CALL ms.ins(1, 1)"), duplicate(1));
    assert_eq!(refused(&mut w, "CALL ms.ins(-99)"), duplicate(1));
    asked(&mut w, "SELECT * FROM ms.t ORDER BY id", &eight);
    // Inside one it fails the block.
    rows(&mut w, "BEGIN");
    rows(&mut w, "CALL ms.ins(7, 7)");
    asked(&mut w, "SELECT count(*) FROM ms.t", &["10"]);
    assert_eq!(refused(&mut w, "CALL ms.ins(-99)"), duplicate(1));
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
            format!("{mismatch}Final statement returns text instead of integer at column 1."),
        ),
        (
            "CREATE PROCEDURE ms.p8(INOUT a integer, OUT b integer) LANGUAGE sql AS $$ SELECT 1 $$",
            format!("{mismatch}Final statement returns too few columns."),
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
            "cannot drop function f(text) because other objects depend on it: view vf depends on \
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
