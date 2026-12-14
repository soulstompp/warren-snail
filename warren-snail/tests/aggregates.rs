//! CREATE AGGREGATE as the file's own: an ordinary aggregate over its SQL functions and
//! PostgreSQL's, its pg_proc and pg_aggregate rows, its state folded through a group's rows, its
//! final function over the state, COMMENT and DROP, and refused where 18.6 refuses it.
//! Every expected row, notice and code was given by 18.6 after the same statements.
#![cfg(feature = "standalone")]

mod weather;

use warren_snail::catalog::Catalog;
use warren_snail::read::Snail;
use weather::tmp;

/// A snail of release 18 written from a DDL, holding no rows.
fn written(name: &str, ddl: &str) -> std::path::PathBuf {
    let path = tmp(&format!("aggregates-{name}.snail"));
    let catalog = Catalog::parse(ddl).unwrap_or_else(|e| panic!("{e}"));
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    path
}

/// A batch's rows, each value as PostgreSQL's output function writes it, `|` between them.
fn joined(s: &impl weather::Session, b: &arrow::record_batch::RecordBatch) -> Vec<String> {
    s.text_of(b)
        .unwrap()
        .into_iter()
        .map(|r| {
            r.into_iter()
                .map(|v| v.unwrap_or_default())
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect()
}

/// A statement's answer, run in the session: none for one that answers no rows.
fn rows(w: &mut Snail, sql: &str) -> Vec<String> {
    let done = w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    done.answer.map(|b| joined(&*w, &b)).unwrap_or_default()
}

/// A statement's notices, run in the session.
fn noticed(w: &mut Snail, sql: &str) -> Vec<String> {
    w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).notices
}

/// A statement's refusal: its SQLSTATE and its words.
fn refused(w: &mut Snail, sql: &str) -> (Option<&'static str>, String) {
    let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
    (e.sqlstate(), e.to_string())
}

const DDL: &str = "CREATE SCHEMA s; \
     CREATE TABLE s.t (g int, x int, y text); \
     CREATE FUNCTION s.plus(a int, b int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT a + b'; \
     CREATE FUNCTION s.cat(a text, b text) RETURNS text LANGUAGE sql STRICT AS 'SELECT a || b'; \
     CREATE FUNCTION s.half(a int) RETURNS numeric LANGUAGE sql AS 'SELECT a / 2.0';";

/// The rows every test folds.
const ROWS: &str =
    "INSERT INTO s.t VALUES (1, 1, 'a'), (1, 2, NULL), (1, NULL, 'c'), (2, 5, 'd'), (3, NULL, NULL)";

/// The aggregates every test makes.
const MADE: [&str; 4] = [
    "CREATE AGGREGATE s.mysum(int) (SFUNC = s.plus, STYPE = int, INITCOND = '0')",
    "CREATE AGGREGATE s.mycat(text) (SFUNC = s.cat, STYPE = text)",
    "CREATE AGGREGATE s.halfsum(int) (SFUNC = int4pl, STYPE = int, FINALFUNC = s.half, INITCOND = '0')",
    "CREATE AGGREGATE s.bsum(int) (SFUNC = int4pl, STYPE = int)",
];

fn made(name: &str) -> Snail {
    let path = written(name, DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, ROWS);
    for sql in MADE {
        rows(&mut w, sql);
    }
    w
}

#[test]
fn an_aggregate_folds_its_state_through_each_group_as_18_6_folds_it() {
    let mut w = made("folds");
    assert_eq!(
        rows(
            &mut w,
            "SELECT g, s.mysum(x), s.mycat(y), s.halfsum(x), s.bsum(x) FROM s.t GROUP BY g ORDER BY g"
        ),
        [
            "1||ac|1.5000000000000000|3",
            "2|5|d|2.5000000000000000|5",
            "3|||0.00000000000000000000|",
        ]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT s.mysum(x), s.mycat(y ORDER BY y DESC), s.bsum(DISTINCT x) FILTER (WHERE g < 3) \
             FROM s.t"
        ),
        ["|dca|8"]
    );
    assert_eq!(rows(&mut w, "SELECT s.mysum(x) FROM s.t WHERE false"), ["0"]);
}

#[test]
fn an_aggregates_catalog_rows_are_18_6s() {
    let mut w = made("catalog");
    rows(
        &mut w,
        "CREATE AGGREGATE s.c1(bigint) (SFUNC = int8pl, STYPE = bigint, COMBINEFUNC = int8pl, \
         PARALLEL = SAFE)",
    );
    rows(&mut w, "CREATE AGGREGATE s.c4 (BASETYPE = int, SFUNC = int4pl, STYPE = int)");
    rows(
        &mut w,
        "CREATE AGGREGATE s.c9(int) (SFUNC = int4pl, STYPE = int, FINALFUNC_MODIFY = READ_WRITE, \
         SSPACE = 8)",
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT aggfnoid, aggkind, aggnumdirectargs, aggtransfn, aggfinalfn, aggcombinefn, \
             aggfinalmodify, aggsortop, aggtranstype, aggtransspace, agginitval FROM pg_aggregate \
             WHERE aggfnoid::text LIKE 's.%' ORDER BY 1"
        ),
        [
            "s.mysum|n|0|s.plus|-|-|r|0|23|0|0",
            "s.mycat|n|0|s.cat|-|-|r|0|25|0|",
            "s.halfsum|n|0|int4pl|s.half|-|r|0|23|0|0",
            "s.bsum|n|0|int4pl|-|-|r|0|23|0|",
            "s.c1|n|0|int8pl|-|int8pl|r|0|20|0|",
            "s.c4|n|0|int4pl|-|-|r|0|23|0|",
            "s.c9|n|0|int4pl|-|-|w|0|23|8|",
        ]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT proname, prokind, prolang, prorettype::regtype, proisstrict, provolatile, \
             proparallel, prosrc, procost, pronargs FROM pg_proc \
             WHERE pronamespace = 's'::regnamespace AND prokind = 'a' ORDER BY 1"
        ),
        [
            "bsum|a|12|integer|f|i|u|aggregate_dummy|1|1",
            "c1|a|12|bigint|f|i|s|aggregate_dummy|1|1",
            "c4|a|12|integer|f|i|u|aggregate_dummy|1|1",
            "c9|a|12|integer|f|i|u|aggregate_dummy|1|1",
            "halfsum|a|12|numeric|f|i|u|aggregate_dummy|1|1",
            "mycat|a|12|text|f|i|u|aggregate_dummy|1|1",
            "mysum|a|12|integer|f|i|u|aggregate_dummy|1|1",
        ]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT pg_get_function_arguments('s.mysum'::regproc), \
             pg_get_function_result('s.halfsum'::regproc)"
        ),
        ["integer|numeric"]
    );
    assert_eq!(
        refused(&mut w, "SELECT pg_get_functiondef('s.mysum'::regproc)").1,
        "\"mysum\" is an aggregate function"
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT objid::regprocedure, refobjid::regprocedure, deptype FROM pg_depend \
             WHERE objid = 's.halfsum'::regproc AND refclassid = 'pg_proc'::regclass"
        ),
        ["s.halfsum(integer)|s.half(integer)|n"]
    );
}

#[test]
fn an_aggregate_over_no_arguments_or_several_folds_as_18_6_folds_it() {
    let mut w = made("star");
    for sql in [
        "CREATE FUNCTION s.plus3(a int, b int, c int) RETURNS int LANGUAGE sql AS 'SELECT a + b + c'",
        "CREATE AGGREGATE s.c3(int, int) (SFUNC = s.plus3, STYPE = int, INITCOND = '0')",
        "CREATE FUNCTION s.inc(a int) RETURNS int LANGUAGE sql STRICT AS 'SELECT a + 1'",
        "CREATE AGGREGATE s.c5(*) (SFUNC = s.inc, STYPE = int, INITCOND = '0')",
    ] {
        rows(&mut w, sql);
    }
    assert_eq!(rows(&mut w, "SELECT s.c3(x, g), s.c5(*) FROM s.t"), ["|5"]);
    assert_eq!(
        rows(
            &mut w,
            "SELECT pg_get_function_arguments('s.c5'::regproc), \
             pg_get_function_identity_arguments('s.c3'::regproc), 's.c5'::regproc::regprocedure"
        ),
        ["|integer, integer|s.c5()"]
    );
    rows(&mut w, "DROP AGGREGATE s.c5(*)");
    assert_eq!(
        refused(&mut w, "DROP AGGREGATE s.c5(*)"),
        (Some("42883"), "aggregate s.c5(*) does not exist".into())
    );
}

/// A built-in transition function no operator calls (int4inc, int8inc) folds as 18.6 runs it, its
/// overflow refused in 18.6's words (`line7/tmp/p33q/a1.pg`).
#[test]
fn a_built_in_transition_function_no_operator_calls_folds_as_18_6_runs_it() {
    let mut w = made("inc");
    for sql in [
        "CREATE AGGREGATE s.cnt(*) (SFUNC = int4inc, STYPE = int4, INITCOND = '0')",
        "CREATE AGGREGATE s.cnt8(*) (SFUNC = int8inc, STYPE = int8, INITCOND = '0')",
        "CREATE AGGREGATE s.big(*) (SFUNC = int4inc, STYPE = int4, INITCOND = '2147483646')",
    ] {
        rows(&mut w, sql);
    }
    assert_eq!(
        rows(&mut w, "SELECT g, s.cnt(*), s.cnt8(*) FROM s.t GROUP BY g ORDER BY g"),
        ["1|3|3", "2|1|1", "3|1|1"]
    );
    assert_eq!(rows(&mut w, "SELECT s.cnt(*) FROM s.t WHERE false"), ["0"]);
    assert_eq!(rows(&mut w, "SELECT s.big(*) FROM s.t WHERE g = 2"), ["2147483647"]);
    assert_eq!(refused(&mut w, "SELECT s.big(*) FROM s.t").1, "integer out of range");
}

#[test]
fn float8_accum_folds_and_its_final_functions_answer_as_18_6_runs_them() {
    let mut w = made("float8-accum");
    rows(&mut w, "CREATE TABLE s.f (g int, x float8)");
    rows(
        &mut w,
        "INSERT INTO s.f VALUES (1, 1), (1, 2), (1, 4), (2, 5), (3, 'Infinity'), (3, 1), (4, 'NaN'), \
         (5, NULL), (6, 1e308), (6, 1e308), (7, 0.1), (7, 0.2), (7, 0.7)",
    );
    for (name, last) in [
        ("vs", ", FINALFUNC = float8_var_samp"),
        ("vp", ", FINALFUNC = float8_var_pop"),
        ("ss", ", FINALFUNC = float8_stddev_samp"),
        ("sp", ", FINALFUNC = float8_stddev_pop"),
        ("av", ", FINALFUNC = float8_avg"),
        ("st", ""),
    ] {
        rows(
            &mut w,
            &format!(
                "CREATE AGGREGATE s.{name}(float8) (SFUNC = float8_accum, STYPE = float8[]{last}, \
                 INITCOND = '{{0,0,0}}')"
            ),
        );
    }
    assert_eq!(
        rows(
            &mut w,
            "SELECT g, s.vs(x), s.vp(x), s.ss(x), s.sp(x), s.av(x), s.st(x) FROM s.f WHERE g <> 6 \
             GROUP BY g ORDER BY g"
        ),
        [
            "1|2.3333333333333335|1.5555555555555556|1.5275252316519468|1.247219128924647|2.3333333333333335|{3,7,4.666666666666667}",
            "2||0||0|5|{1,5,0}",
            "3|NaN|NaN|NaN|NaN|Infinity|{2,Infinity,NaN}",
            "4||NaN||NaN|NaN|{1,NaN,NaN}",
            "5||||||{0,0,0}",
            "7|0.10333333333333328|0.06888888888888885|0.3214550253664317|0.26246692913372693|0.3333333333333333|{3,1,0.20666666666666655}",
        ]
    );
    assert_eq!(rows(&mut w, "SELECT s.vs(x), s.st(x) FROM s.f WHERE false"), ["|{0,0,0}"]);
    assert_eq!(
        refused(&mut w, "SELECT s.vs(x) FROM s.f WHERE g = 6"),
        (Some("22003"), "value out of range: overflow".into())
    );
}

#[test]
fn an_aggregate_is_commented_replaced_and_dropped_as_18_6_takes_it() {
    let mut w = made("dropped");
    rows(&mut w, "COMMENT ON AGGREGATE s.mysum(int) IS 'my sum'");
    assert_eq!(rows(&mut w, "SELECT obj_description('s.mysum'::regproc, 'pg_proc')"), ["my sum"]);
    assert_eq!(
        refused(&mut w, "COMMENT ON AGGREGATE s.plus(int, int) IS 'x'"),
        (Some("42809"), "function s.plus(integer, integer) is not an aggregate".into())
    );
    assert_eq!(
        refused(&mut w, "DROP FUNCTION s.plus(int, int)").1,
        "cannot drop function s.plus(integer,integer) because other objects depend on it\nDETAIL:  \
         function s.mysum(integer) depends on function s.plus(integer,integer)\n\
         HINT:  Use DROP ... CASCADE to drop the dependent objects too."
    );
    rows(&mut w, "DROP AGGREGATE s.mysum(int)");
    assert_eq!(
        refused(&mut w, "DROP AGGREGATE s.mysum(int)"),
        (Some("42883"), "aggregate s.mysum(integer) does not exist".into())
    );
    assert_eq!(
        noticed(&mut w, "DROP AGGREGATE IF EXISTS s.mysum(int)"),
        ["NOTICE:  aggregate s.mysum(pg_catalog.int4) does not exist, skipping"]
    );
    assert_eq!(
        refused(&mut w, "DROP FUNCTION s.bsum(int)"),
        (
            Some("42809"),
            "\"s.bsum\" is an aggregate function\nHINT:  Use DROP AGGREGATE to drop aggregate \
             functions."
                .into()
        )
    );
    assert_eq!(
        refused(&mut w, "DROP AGGREGATE s.plus(int, int)"),
        (Some("42809"), "function s.plus(integer, integer) is not an aggregate".into())
    );
    assert_eq!(
        refused(&mut w, "CREATE AGGREGATE s.bsum(int) (SFUNC = int4pl, STYPE = int)").1,
        "function \"bsum\" already exists with same argument types"
    );
    rows(
        &mut w,
        "CREATE OR REPLACE AGGREGATE s.bsum(int) (SFUNC = int4pl, STYPE = int, INITCOND = '100')",
    );
    assert_eq!(rows(&mut w, "SELECT s.bsum(x) FROM s.t"), ["108"]);
    assert_eq!(
        noticed(&mut w, "DROP FUNCTION s.half(int) CASCADE"),
        ["NOTICE:  drop cascades to function s.halfsum(integer)"]
    );
    assert_eq!(
        refused(&mut w, "SELECT s.halfsum(x) FROM s.t").1,
        "function s.halfsum(integer) does not exist\nHINT:  No function matches the given name \
         and argument types. You might need to add explicit type casts."
    );
}

#[test]
fn an_aggregate_is_refused_where_18_6_refuses_it() {
    let mut w = made("refused");
    for (sql, code, words) in [
        (
            "CREATE AGGREGATE s.e1(int) (SFUNC = s.nosuch, STYPE = int)",
            "42883",
            "function s.nosuch(integer, integer) does not exist",
        ),
        (
            "CREATE AGGREGATE s.e2(int) (SFUNC = s.cat, STYPE = int)",
            "42883",
            "function s.cat(integer, integer) does not exist",
        ),
        (
            "CREATE AGGREGATE s.e4(int) (SFUNC = int4pl, STYPE = bigint)",
            "42883",
            "function int4pl(bigint, integer) does not exist",
        ),
        ("CREATE AGGREGATE s.e5(int) (STYPE = int)", "42P13", "aggregate sfunc must be specified"),
        ("CREATE AGGREGATE s.e6(int) (SFUNC = int4pl)", "42P13", "aggregate stype must be specified"),
        (
            "CREATE AGGREGATE s.e8(int) (SFUNC = int4pl, STYPE = int, FINALFUNC = s.nosuch)",
            "42883",
            "function s.nosuch(integer) does not exist",
        ),
        (
            "CREATE AGGREGATE s.e9(int) (SFUNC = int4pl, STYPE = int, INITCOND = 'x')",
            "22P02",
            "invalid input syntax for type integer: \"x\"",
        ),
    ] {
        assert_eq!(refused(&mut w, sql), (Some(code), words.to_string()), "{sql}");
    }
    assert_eq!(
        noticed(&mut w, "CREATE AGGREGATE s.e7(int) (SFUNC = int4pl, STYPE = int, BOGUS = 1)"),
        ["WARNING:  aggregate attribute \"bogus\" not recognized"]
    );
}

#[test]
fn the_file_keeps_its_aggregates_as_made() {
    let path = written("kept", DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, ROWS);
    for sql in MADE {
        rows(&mut w, sql);
    }
    rows(&mut w, "COMMENT ON AGGREGATE s.halfsum(int) IS 'half'");
    drop(w);
    let mut w = Snail::open_writing(&path).unwrap();
    assert_eq!(
        rows(
            &mut w,
            "SELECT s.halfsum(x), s.mycat(y), obj_description('s.halfsum'::regproc, 'pg_proc') FROM s.t"
        ),
        ["4.0000000000000000|acd|half"]
    );
}

#[test]
fn float8_accum_refuses_a_state_of_another_shape_and_overflows_as_18_6_runs_it() {
    let mut w = made("float8-shape");
    rows(&mut w, "CREATE TABLE s.f (g int, o int, x float8)");
    rows(
        &mut w,
        "INSERT INTO s.f VALUES (1, 1, 'Infinity'), (1, 2, 1e308), (1, 3, 1e308), (2, 1, 'NaN'), \
         (2, 2, 1e308), (2, 3, 1e308), (3, 1, 1e308), (3, 2, 'Infinity'), (4, 1, 1e308), (4, 2, 1e308), \
         (5, 1, '-Infinity'), (5, 2, -1e308), (5, 3, 1e308), (6, 1, 'Infinity'), (6, 2, '-Infinity'), \
         (6, 3, 1e308), (7, 1, 1e200), (7, 2, -1e200), (8, 1, 1), (8, 2, 2)",
    );
    for (name, last, init) in [
        ("st", "", "{0,0,0}"),
        ("vs", ", FINALFUNC = float8_var_samp", "{0,0,0}"),
        ("b2", "", "{0,0}"),
        ("b4", "", "{0,0,0,0}"),
        ("bd", "", "{{0,0,0}}"),
        ("bn", "", "{0,NULL,0}"),
        ("bl", "", "[2:4]={0,0,0}"),
        ("ba", ", FINALFUNC = float8_avg", "{0,0}"),
        ("bi", "", "{1,0,Infinity}"),
        ("bx", "", "{0,1e308,0}"),
    ] {
        rows(
            &mut w,
            &format!(
                "CREATE AGGREGATE s.{name}(float8) (SFUNC = float8_accum, STYPE = float8[]{last}, \
                 INITCOND = '{init}')"
            ),
        );
    }
    // Once an input was infinite, the step's own overflow answers NaN; from finite inputs it is
    // refused.
    for (g, answer) in [
        (1, "{3,Infinity,NaN}|NaN"),
        (2, "{3,NaN,NaN}|NaN"),
        (3, "{2,Infinity,NaN}|NaN"),
        (5, "{3,-Infinity,NaN}|NaN"),
        (6, "{3,NaN,NaN}|NaN"),
        (8, "{2,3,0.5}|0.5"),
    ] {
        let sql = format!("SELECT s.st(x ORDER BY o), s.vs(x ORDER BY o) FROM s.f WHERE g = {g}");
        assert_eq!(rows(&mut w, &sql), [answer], "{sql}");
    }
    let overflow = (Some("22003"), "value out of range: overflow".to_string());
    for sql in [
        "SELECT s.st(x ORDER BY o) FROM s.f WHERE g = 4",
        "SELECT s.st(x ORDER BY o) FROM s.f WHERE g = 7",
        "SELECT s.bi(x) FROM s.f WHERE g = 8",
    ] {
        assert_eq!(refused(&mut w, sql), overflow, "{sql}");
    }
    // A state not of three elements is refused at the call, a state with no rows let be.
    for (sql, words) in [
        ("SELECT s.b2(x) FROM s.f", "float8_accum: expected 3-element float8 array"),
        ("SELECT s.b4(x) FROM s.f", "float8_accum: expected 3-element float8 array"),
        ("SELECT s.bd(x) FROM s.f", "float8_accum: expected 3-element float8 array"),
        ("SELECT s.bn(x) FROM s.f", "float8_accum: expected 3-element float8 array"),
        ("SELECT s.ba(x) FROM s.f", "float8_accum: expected 3-element float8 array"),
        ("SELECT s.ba(x) FROM s.f WHERE false", "float8_avg: expected 3-element float8 array"),
    ] {
        assert_eq!(refused(&mut w, sql), (Some("XX000"), words.to_string()), "{sql}");
    }
    assert_eq!(rows(&mut w, "SELECT s.b2(x) FROM s.f WHERE false"), ["{0,0}"]);
    assert_eq!(rows(&mut w, "SELECT s.bl(x) FROM s.f WHERE g = 8"), ["[2:4]={2,3,0.5}"]);
    assert_eq!(rows(&mut w, "SELECT s.bx(x) FROM s.f WHERE g = 4 AND o = 1"), ["{1,Infinity,0}"]);
    assert_eq!(rows(&mut w, "SELECT s.bx(x ORDER BY o) FROM s.f WHERE g = 4"), ["{2,Infinity,NaN}"]);
}

#[test]
fn float8_accum_and_its_final_functions_called_alone_answer_as_18_6_runs_them() {
    let mut w = made("float8-alone");
    assert_eq!(
        rows(&mut w, "SELECT float8_accum('{0,0,0}', 3), float8_var_samp('{2,3,0.5}')"),
        ["{1,3,0}|0.5"]
    );
    assert_eq!(
        rows(&mut w, "SELECT float8_accum('[2:4]={0,0,0}', 1), float8_accum(NULL, 1), float8_accum('{0,0,0}', NULL)"),
        ["{1,1,0}||"]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT float8_avg('{0,0,0}'), float8_var_pop('{4,8,8}'), float8_stddev_pop('{4,8,8}'), \
             float8_stddev_samp('{4,8,8}'), float8_var_samp('{1,1,0}'), float8_avg('{2,5,0}')"
        ),
        ["|2|1.4142135623730951|1.632993161855452||2.5"]
    );
    assert_eq!(
        rows(&mut w, "SELECT pg_typeof(float8_accum('{0,0,0}', 1)), pg_typeof(float8_avg('{1,1,1}'))"),
        ["double precision[]|double precision"]
    );
    assert_eq!(rows(&mut w, "SELECT float8_accum('{1,Infinity,NaN}', 1e308)"), ["{2,Infinity,NaN}"]);
    assert_eq!(
        rows(
            &mut w,
            "SELECT float8_accum(ARRAY[1,2,3], 1), float8_accum(ARRAY[1,2,3]::float8[], 1::smallint), \
             float8_accum(ARRAY[0,0,0]::float8[], 2.5::numeric), float8_accum('{0,0,0}', 2.5::real), \
             float8_accum('{0,0,0}', '7')"
        ),
        ["{2,3,3.5}|{2,3,3.5}|{1,2.5,0}|{1,2.5,0}|{1,7,0}"]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT float8_accum(s, x) FROM (VALUES ('{0,0,0}'::float8[], 1::float8), ('{1,1,0}', 3)) v(s, x)"
        ),
        ["{1,1,0}", "{2,4,2}"]
    );
    assert_eq!(rows(&mut w, "SELECT float8_var_samp(float8_accum(float8_accum('{0,0,0}', 1), 2))"), ["0.5"]);
    for (sql, code, words) in [
        ("SELECT float8_accum('{0,0}', 1)", Some("XX000"), "float8_accum: expected 3-element float8 array"),
        ("SELECT float8_avg('{1,2}')", Some("XX000"), "float8_avg: expected 3-element float8 array"),
        ("SELECT float8_accum('{1,1e308,0}', 1e308)", Some("22003"), "value out of range: overflow"),
        (
            "SELECT float8_accum('{0,0,0}', 'x')",
            Some("22P02"),
            "invalid input syntax for type double precision: \"x\"",
        ),
        (
            "SELECT float8_accum('{0,0,0}')",
            Some("42883"),
            "function float8_accum(unknown) does not exist\nHINT:  No function matches the given name and \
             argument types. You might need to add explicit type casts.",
        ),
        (
            "SELECT float8_avg('{0,0,0}', 1)",
            Some("42883"),
            "function float8_avg(unknown, integer) does not exist\nHINT:  No function matches the given \
             name and argument types. You might need to add explicit type casts.",
        ),
    ] {
        assert_eq!(refused(&mut w, sql), (code, words.to_string()), "{sql}");
    }
}

/// The functions an aggregate of the file's calls, their bodies reading relations, and the rows
/// they read.
const READING: &str = "CREATE SCHEMA s; \
     CREATE TABLE s.t (id integer PRIMARY KEY, g integer, v integer, w text); \
     CREATE TABLE s.k (id integer PRIMARY KEY, m integer); \
     CREATE FUNCTION s.step(st integer, x integer) RETURNS integer LANGUAGE sql STABLE \
         AS 'SELECT st + x * (SELECT m FROM s.k WHERE id = 1)'; \
     CREATE FUNCTION s.fin(st integer) RETURNS integer LANGUAGE sql STABLE \
         AS 'SELECT st + (SELECT count(*)::integer FROM s.k)'; \
     CREATE FUNCTION s.cat(st text, x text) RETURNS text LANGUAGE sql STABLE \
         AS 'SELECT st || x || (SELECT m FROM s.k WHERE id = 2)::text'; \
     CREATE FUNCTION s.sstep(st integer, x integer) RETURNS integer LANGUAGE sql STRICT STABLE \
         AS 'SELECT st * 2 + x + (SELECT m FROM s.k WHERE id = 1)'; \
     CREATE FUNCTION s.vstep(st integer, x integer) RETURNS integer LANGUAGE sql VOLATILE \
         AS 'SELECT st + x * (SELECT count(*)::integer FROM s.t WHERE v IS NOT NULL)'; \
     CREATE AGGREGATE s.wsum(integer) (SFUNC = s.step, STYPE = integer, INITCOND = '0'); \
     CREATE AGGREGATE s.wfin(integer) (SFUNC = s.step, STYPE = integer, INITCOND = '0', FINALFUNC = s.fin); \
     CREATE AGGREGATE s.wcat(text) (SFUNC = s.cat, STYPE = text, INITCOND = ''); \
     CREATE AGGREGATE s.wstrict(integer) (SFUNC = s.sstep, STYPE = integer); \
     CREATE AGGREGATE s.wvol(integer) (SFUNC = s.vstep, STYPE = integer, INITCOND = '0');";

#[test]
fn an_aggregate_whose_functions_read_relations_folds_in_its_round_as_18_6_folds_it() {
    let path = written("reading", READING);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(
        &mut w,
        "INSERT INTO s.t VALUES (1, 1, 1, 'a'), (2, 2, 2, 'b'), (3, 1, 3, 'c'), (4, 2, NULL, 'd'), \
         (5, 1, 3, 'e'), (6, 2, 2, 'b')",
    );
    rows(&mut w, "INSERT INTO s.k VALUES (1, 10), (2, 20)");
    for (sql, expected) in [
        ("SELECT s.wsum(v) FROM s.t", vec![""]),
        ("SELECT g, s.wsum(v), s.wfin(v) FROM s.t GROUP BY g ORDER BY g", vec!["1|70|72", "2||"]),
        ("SELECT id, s.wsum(v) OVER (ORDER BY id) FROM s.t ORDER BY id", vec!["1|10", "2|30", "3|60", "4|", "5|", "6|"]),
        ("SELECT s.wfin(v) FROM s.t WHERE false", vec!["2"]),
        ("SELECT s.wstrict(v) FROM s.t", vec!["202"]),
        ("SELECT g, s.wstrict(v) FROM s.t GROUP BY g ORDER BY g", vec!["1|43", "2|16"]),
        ("SELECT s.wvol(v) FROM s.t", vec![""]),
        ("SELECT g FROM s.t GROUP BY g HAVING s.wsum(v) > 40 ORDER BY g", vec!["1"]),
        ("SELECT s.wcat(w ORDER BY id DESC) FROM s.t", vec!["b20e20d20c20b20a20"]),
        ("SELECT s.wcat(w ORDER BY w, id) FROM s.t", vec!["a20b20b20c20d20e20"]),
        ("SELECT g, s.wcat(w ORDER BY id) FROM s.t GROUP BY g ORDER BY g", vec!["1|a20c20e20", "2|b20d20b20"]),
        ("SELECT s.wsum(v) FILTER (WHERE id > 2) FROM s.t", vec![""]),
        ("SELECT g, s.wfin(v) FILTER (WHERE w <> 'b') FROM s.t GROUP BY g ORDER BY g", vec!["1|72", "2|"]),
        ("SELECT s.wsum(DISTINCT v) FROM s.t", vec![""]),
        ("SELECT s.wcat(DISTINCT w ORDER BY w) FROM s.t", vec!["a20b20c20d20e20"]),
        ("SELECT g, s.wsum(DISTINCT v) FROM s.t GROUP BY g ORDER BY g", vec!["1|40", "2|"]),
        (
            "SELECT id, s.wsum(v) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM s.t ORDER BY id",
            vec!["1|10", "2|30", "3|50", "4|", "5|", "6|50"],
        ),
        (
            "SELECT id, s.wsum(v) OVER (PARTITION BY g ORDER BY id) FROM s.t ORDER BY id",
            vec!["1|10", "2|20", "3|40", "4|", "5|70", "6|"],
        ),
        (
            "SELECT id, s.wfin(v) OVER (PARTITION BY g) FROM s.t ORDER BY id",
            vec!["1|72", "2|", "3|72", "4|", "5|72", "6|"],
        ),
        (
            "SELECT id, s.wcat(w) OVER (ORDER BY id ROWS BETWEEN CURRENT ROW AND 1 FOLLOWING) FROM s.t ORDER BY id",
            vec!["1|a20b20", "2|b20c20", "3|c20d20", "4|d20e20", "5|e20b20", "6|b20"],
        ),
        (
            "SELECT id, s.wsum(v) FILTER (WHERE id <> 3) OVER (ORDER BY id) FROM s.t ORDER BY id",
            vec!["1|10", "2|30", "3|30", "4|", "5|", "6|"],
        ),
        (
            "SELECT id, s.wstrict(v) OVER (ORDER BY id RANGE BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) \
             FROM s.t ORDER BY id",
            vec!["1|202", "2|202", "3|202", "4|202", "5|202", "6|202"],
        ),
        ("SELECT (SELECT s.wsum(v) FROM s.t u WHERE u.g = o.id) FROM s.k o ORDER BY o.id", vec!["70", ""]),
        ("SELECT s.wsum(x) FROM (VALUES (1), (2)) AS q(x)", vec!["30"]),
        ("SELECT s.wsum(a.v) FROM s.t a JOIN s.k b ON a.g = b.id", vec![""]),
    ] {
        assert_eq!(rows(&mut w, sql), expected, "{sql}");
    }
}

#[test]
fn a_statement_its_where_shuts_reads_none_of_its_tables_while_its_bodies_read_theirs_as_18_6() {
    let path = written("shut", READING);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(
        &mut w,
        "INSERT INTO s.t VALUES (1, 1, 1, 'a'), (2, 2, 2, 'b'), (3, 1, 3, 'c'), (4, 2, NULL, 'd'), \
         (5, 1, 3, 'e'), (6, 2, 2, 'b')",
    );
    rows(&mut w, "INSERT INTO s.k VALUES (1, 10), (2, 20)");
    let none: Vec<&str> = Vec::new();
    for (sql, expected) in [
        ("SELECT s.wfin(v) FROM s.t WHERE false", vec!["2"]),
        ("SELECT s.wfin(v) FROM s.t WHERE id > 100", vec!["2"]),
        ("SELECT s.wfin(v), count(*) FROM s.t WHERE false", vec!["2|0"]),
        ("SELECT s.fin(1) FROM s.t WHERE false", none.clone()),
        ("SELECT s.fin(1) WHERE false", none.clone()),
        ("SELECT s.wfin(1) WHERE false", vec!["2"]),
        ("SELECT s.fin(count(*)::int) FROM s.t WHERE false", vec!["2"]),
        ("SELECT s.wfin(v) FROM s.t WHERE 1 = 2 GROUP BY g", none.clone()),
        ("SELECT s.wfin(v) FROM s.t WHERE false HAVING s.fin(0) = 2", vec!["2"]),
        ("SELECT s.wvol(v) FROM s.t WHERE false", vec!["0"]),
        ("SELECT count(*), (SELECT count(*) FROM s.k) FROM s.t WHERE false", vec!["0|2"]),
        ("SELECT s.wfin(v) OVER () FROM s.t WHERE false", none.clone()),
        ("SELECT s.wcat(w) FROM s.t WHERE false", vec![""]),
        ("SELECT s.fin(s.wsum(v)) FROM s.t WHERE false", vec!["2"]),
        ("SELECT count(*), s.fin(0) FROM s.t WHERE false", vec!["0|2"]),
        ("SELECT s.wfin(v) FROM s.t a, s.k b WHERE false", vec!["2"]),
        ("SELECT s.wfin(v) FROM s.t WHERE false AND s.fin(0) = 2", vec!["2"]),
        ("SELECT s.wstrict(v), s.wsum(v) FROM s.t WHERE false", vec!["|0"]),
        ("SELECT count(*), (SELECT 5) FROM s.t WHERE false", vec!["0|5"]),
    ] {
        assert_eq!(rows(&mut w, sql), expected, "{sql}");
    }
    // None of its own tables' pages read, of the directory or the columns.
    for sql in [
        "SELECT s.wfin(v) FROM s.t WHERE false",
        "SELECT s.wfin(v) FROM s.t WHERE 1 = 2 GROUP BY g",
        "SELECT s.wfin(v) FROM s.t a, s.k b WHERE false",
    ] {
        let (_, round) = w.ask(sql, None).unwrap();
        assert_eq!((round.directory_pages, round.column_pages_read), (0, 0), "{sql}: {round:?}");
    }
}
