//! A column's cast in a WHERE, read as a condition on each row: a json's text in an UPDATE's and a
//! DELETE's WHERE, a regclass's text in a question's, by its name or its table's alias, under each
//! comparison, LIKE, IN, a test for NULL and an OR. And a literal cast to a type of its column's
//! own kind, read as the value the cast gives, in a question's WHERE and a write's, as warren-sling
//! deletes a set's rows by key; a literal cast to a time type with a precision, or to another type
//! 18.6 compares across, and IS [NOT] DISTINCT FROM, in a WHERE, an ON and a write's. Every answer
//! is 18.6's over the same statements. A snail writes on its own only with `standalone`, as
//! `tests/ddl.rs`.
#![cfg(feature = "standalone")]

mod weather;

use std::path::PathBuf;
use warren_snail::catalog::Catalog;
use warren_snail::read::Snail;
use weather::{tmp, write};

/// A snail of `ddl`, its rows inserted, at a path of the test's name.
fn declared(name: &str, ddl: &str, inserts: &[&str]) -> PathBuf {
    let path = tmp(&format!("casts-{name}.snail"));
    write(&path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for i in inserts {
        w.execute(i).unwrap_or_else(|e| panic!("{i}: {e}"));
    }
    path
}

/// The rows a write changed.
fn changed(w: &mut Snail, sql: &str) -> u64 {
    w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).rows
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

/// A statement's answer held to the rows 18.6 gave.
fn asked(w: &mut Snail, sql: &str, want: &[&str]) {
    let done = w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let b = done.answer.expect("an answer");
    assert_eq!(joined(w, &b), want, "{sql}");
}

#[test]
fn a_jsons_cast_in_a_writes_where_finds_its_rows() {
    let path = declared(
        "json",
        "CREATE SCHEMA n8; CREATE TABLE n8.kj (id integer PRIMARY KEY, j json);",
        &["INSERT INTO n8.kj VALUES (1, '[1]'), (2, '[2]'), (3, NULL)"],
    );
    let mut w = Snail::open_writing(&path).unwrap();
    assert_eq!(changed(&mut w, "UPDATE n8.kj SET j = '[4]' WHERE j::text = '[1]'"), 1);
    asked(&mut w, "SELECT id, j FROM n8.kj ORDER BY id", &["1|[4]", "2|[2]", "3|NULL"]);
    asked(&mut w, "SELECT id FROM n8.kj WHERE j::text = '[2]'", &["2"]);
    asked(&mut w, "SELECT id FROM n8.kj WHERE j::text <> '[2]' ORDER BY id", &["1"]);
    asked(
        &mut w,
        "SELECT id FROM n8.kj WHERE CAST(j AS text) LIKE '[%' ORDER BY id",
        &["1", "2"],
    );
    assert_eq!(changed(&mut w, "DELETE FROM n8.kj WHERE j::text = '[2]'"), 1);
    asked(&mut w, "SELECT id, j FROM n8.kj ORDER BY id", &["1|[4]", "3|NULL"]);
}

#[test]
fn a_regclass_cast_to_text_in_a_where_reads_each_rows_name() {
    let path = declared(
        "regclass",
        "CREATE SCHEMA ac; CREATE TABLE ac.o30 (a integer PRIMARY KEY); \
         CREATE TABLE ac.keepo30 (id integer PRIMARY KEY, r regclass);",
        &["INSERT INTO ac.keepo30 VALUES (1, 'ac.o30'), (2, 'ac.keepo30')"],
    );
    let mut w = Snail::open_writing(&path).unwrap();
    for (sql, want) in [
        ("SELECT count(*) FROM ac.keepo30 WHERE r::text = 'ac.o30'", &["1"][..]),
        ("SELECT count(*) FROM ac.keepo30 k WHERE k.r::text = 'ac.o30'", &["1"]),
        ("SELECT id FROM ac.keepo30 WHERE r::text LIKE 'ac.%' ORDER BY id", &["1", "2"]),
        ("SELECT id FROM ac.keepo30 WHERE r::text > 'ac.o' ORDER BY id", &["1"]),
        ("SELECT id FROM ac.keepo30 WHERE r::text IN ('ac.keepo30', 'x') ORDER BY id", &["2"]),
        ("SELECT id FROM ac.keepo30 WHERE r::text IS NOT NULL ORDER BY id", &["1", "2"]),
        (
            "SELECT id FROM ac.keepo30 WHERE r::text = 'ac.o30' OR id = 2 ORDER BY id",
            &["1", "2"],
        ),
        ("SELECT id FROM ac.keepo30 WHERE r::oid > 0 ORDER BY id", &["1", "2"]),
    ] {
        asked(&mut w, sql, want);
    }
    drop(w);
    // Asked of a snail opened to read, as a question.
    let mut s = Snail::open(&path).unwrap();
    let (b, _) = s
        .ask("SELECT count(*) FROM ac.keepo30 WHERE r::text = 'ac.o30'", None)
        .unwrap();
    assert_eq!(joined(&s, &b), ["1"]);
}

#[test]
fn a_literal_cast_to_its_columns_own_kind_is_read_as_the_value_the_cast_gives() {
    let path = declared(
        "own",
        "CREATE SCHEMA k4; \
         CREATE TABLE k4.t (id integer PRIMARY KEY, a smallint, b integer, c bigint, \
         ts timestamp with time zone, u uuid, r real, d double precision, f boolean); \
         CREATE TABLE k4.places (session bigint NOT NULL, start integer NOT NULL, v text, \
         PRIMARY KEY (session, start));",
        &[
            "INSERT INTO k4.t VALUES \
             (1, 1, 1, 1, '2026-11-18 10:00:00+00', '00000000-0000-0000-0000-000000000001', \
              0.5, 0.5, true), \
             (2, 2, 2, 5000000000, '2026-11-18 11:00:00.123456+00', \
              '00000000-0000-0000-0000-000000000002', 0.1, 0.1, false), \
             (3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL), \
             (4, -3, 2, 2, '2026-11-18 11:00:00.12+00', '00000000-0000-0000-0000-000000000004', \
              'NaN', 'Infinity', true)",
            "INSERT INTO k4.places VALUES (1, 1, 'a'), (1, 2, 'b'), (2, 1, 'c')",
        ],
    );
    let mut w = Snail::open_writing(&path).unwrap();
    for (when, want) in [
        ("a = CAST(1 AS SMALLINT)", &["1"][..]),
        ("a = 1::smallint", &["1"]),
        ("b = CAST(1 AS INTEGER)", &["1"]),
        ("c = CAST(1 AS BIGINT)", &["1"]),
        ("c = 5000000000::bigint", &["2"]),
        ("c = CAST('5000000000' AS bigint)", &["2"]),
        ("b = CAST(1 AS BIGINT)", &["1"]),
        ("c = CAST(1 AS INTEGER)", &["1"]),
        ("a = CAST(1 AS BIGINT)", &["1"]),
        ("c > CAST(1 AS BIGINT)", &["2", "4"]),
        ("c = CAST(1.5 AS BIGINT)", &["4"]),
        ("a = CAST(-3 AS SMALLINT)", &["4"]),
        ("a = -CAST(3 AS SMALLINT)", &["4"]),
        ("CAST(2 AS BIGINT) = c", &["4"]),
        ("CAST(1 AS BIGINT) < c", &["2", "4"]),
        ("c BETWEEN CAST(1 AS BIGINT) AND CAST(2 AS BIGINT)", &["1", "4"]),
        ("c IN (CAST(1 AS BIGINT), CAST(2 AS BIGINT))", &["1", "4"]),
        ("c = CAST(NULL AS BIGINT)", &[]),
        ("c <> CAST(1 AS BIGINT)", &["2", "4"]),
        ("ts = CAST('2026-11-18 10:00:00+00' AS timestamp with time zone)", &["1"]),
        ("ts = '2026-11-18 11:00:00.123456+00'::timestamptz", &["2"]),
        ("ts = '2026-11-18 11:00:00.123456+00'::timestamptz(2)", &["4"]),
        ("ts > CAST('2026-11-18 10:30:00+00' AS timestamptz)", &["2", "4"]),
        ("ts = CAST('2026-11-18 05:00:00-05' AS timestamptz)", &["1"]),
        ("u = CAST('00000000-0000-0000-0000-000000000001' AS uuid)", &["1"]),
        ("u > '00000000-0000-0000-0000-000000000001'::uuid", &["2", "4"]),
        ("r = CAST(0.5 AS real)", &["1"]),
        ("r = CAST('0.1' AS real)", &["2"]),
        ("r = 0.1::real", &["2"]),
        ("d = CAST(0.1 AS double precision)", &["2"]),
        ("r = CAST(0.1 AS double precision)", &[]),
        ("r > CAST(0.1 AS double precision)", &["1", "2", "4"]),
        ("r = CAST(0.5 AS double precision)", &["1"]),
        ("d = CAST(0.1 AS real)", &[]),
        ("d = CAST(0.5 AS real)", &["1"]),
        ("r = CAST('NaN' AS real)", &["4"]),
        ("r = CAST('NaN' AS double precision)", &["4"]),
        ("d = CAST('Infinity' AS double precision)", &["4"]),
        ("d > CAST(1e300 AS double precision)", &["4"]),
        ("f = CAST('t' AS boolean)", &["1", "4"]),
        ("f = true::boolean", &["1", "4"]),
        ("f = CAST(0 AS boolean)", &["2"]),
        ("f <> CAST('yes' AS boolean)", &["2"]),
    ] {
        asked(&mut w, &format!("SELECT id FROM k4.t WHERE {when} ORDER BY id"), want);
    }
    for (when, code, words) in [
        ("a = CAST(99999 AS SMALLINT)", "22003", "smallint out of range"),
        ("c = CAST('x' AS BIGINT)", "22P02", "invalid input syntax for type bigint: \"x\""),
    ] {
        let refused = w
            .execute(&format!("SELECT id FROM k4.t WHERE {when}"))
            .unwrap_err();
        assert_eq!((refused.sqlstate(), refused.to_string().as_str()), (Some(code), words));
    }
    for (when, want) in [
        ("(session = CAST(1 AS BIGINT))", &["1|1", "1|2"][..]),
        ("session = CAST(1 AS BIGINT) AND start = CAST(2 AS INTEGER)", &["1|2"]),
        ("session = CAST(2 AS BIGINT) OR start = CAST(2 AS INTEGER)", &["1|2", "2|1"]),
    ] {
        let sql = format!("SELECT session, start FROM k4.places WHERE {when} ORDER BY 1, 2");
        asked(&mut w, &sql, want);
    }
    // warren-sling's delete of a set's rows by key, and writes by the other types' casts.
    assert_eq!(changed(&mut w, "DELETE FROM k4.places WHERE (session = CAST(1 AS BIGINT))"), 2);
    asked(&mut w, "SELECT session, start FROM k4.places ORDER BY 1, 2", &["2|1"]);
    let at = "DELETE FROM k4.t WHERE ts = CAST('2026-11-18 10:00:00+00' AS timestamptz)";
    assert_eq!(changed(&mut w, at), 1);
    let by = "UPDATE k4.t SET b = 9 WHERE u = CAST('00000000-0000-0000-0000-000000000002' AS uuid)";
    assert_eq!(changed(&mut w, by), 1);
    asked(&mut w, "SELECT id, b FROM k4.t ORDER BY id", &["2|9", "3|NULL", "4|2"]);
    drop(w);
    // Asked of a snail opened to read, as a question.
    let mut s = Snail::open(&path).unwrap();
    let (b, _) = s
        .ask("SELECT session FROM k4.places WHERE session = CAST(2 AS BIGINT)", None)
        .unwrap();
    assert_eq!(joined(&s, &b), ["2"]);
}

#[test]
fn a_literal_cast_across_types_and_is_distinct_from_are_read_as_18_6_reads_them() {
    let path = declared(
        "across",
        "CREATE SCHEMA k5; \
         CREATE TABLE k5.z (id integer PRIMARY KEY, dt date, ts timestamp, \
         tz timestamp with time zone, n numeric, m numeric(5,1), k bigint, tm time, \
         tt time with time zone);",
        &["INSERT INTO k5.z VALUES \
           (1, '2026-11-18', '2026-11-18 10:00:00', '2026-11-18 10:00:00+00', 1.5, 1.5, 1, \
            '10:00:00', '10:00:00+02'), \
           (2, '2026-11-19', '2026-11-18 00:00:00', '2026-11-18 00:00:00+00', 2, 2.0, 2, \
            '10:00:00.4', '08:00:00+00'), \
           (3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL), \
           (4, '2026-11-18', '2026-11-18 10:00:00.6', '2026-11-18 10:00:01+00', 1, 1.0, 4, \
            '10:00:00.6', '10:00:00.6+02')"],
    );
    let mut w = Snail::open_writing(&path).unwrap();
    for (when, want) in [
        // A time type cast with a precision, rounded by the cast, then compared.
        ("ts = CAST('2026-11-18 10:00:00' AS timestamp(0))", &["1"][..]),
        ("ts = CAST('2026-11-18 10:00:00.6' AS timestamp(0))", &[]),
        ("ts < CAST('2026-11-18 10:00:00.6' AS timestamp(0))", &["1", "2", "4"]),
        ("ts = '2026-11-18 10:00:00.6'::timestamp(1)", &["4"]),
        (
            "ts IN (CAST('2026-11-18 10:00:00.4' AS timestamp(0)), CAST('2026-11-18' AS timestamp(0)))",
            &["1", "2"],
        ),
        ("tm = CAST('10:00:00.4' AS time(0))", &["1"]),
        ("tm > CAST('10:00:00.4' AS time(0))", &["2", "4"]),
        ("tt = CAST('10:00:00+02' AS time with time zone)", &["1"]),
        ("tt = CAST('10:00:00.6+02' AS timetz(0))", &[]),
        ("dt = CAST('2026-11-18' AS date)", &["1", "4"]),
        // A cast to another type, compared by 18.6's operator across the two.
        ("dt = CAST('2026-11-18' AS timestamp)", &["1", "4"]),
        ("dt = CAST('2026-11-18 12:00' AS timestamp)", &[]),
        ("dt < CAST('2026-11-18 12:00' AS timestamp)", &["1", "4"]),
        ("dt > CAST('2026-11-18 12:00' AS timestamp)", &["2"]),
        ("dt <> CAST('2026-11-18' AS timestamp)", &["2"]),
        ("dt IN (CAST('2026-11-18' AS timestamp), CAST('2026-11-20' AS timestamp))", &["1", "4"]),
        (
            "dt BETWEEN CAST('2026-11-18 01:00' AS timestamp) AND CAST('2026-11-19' AS timestamp)",
            &["2"],
        ),
        ("CAST('2026-11-19' AS timestamp) = dt", &["2"]),
        ("dt = CAST('2026-11-18 00:00:00+00' AS timestamptz)", &["1", "4"]),
        ("ts = CAST('2026-11-18 10:00:00' AS timestamptz)", &["1"]),
        ("ts >= CAST('2026-11-18 10:00:00+00' AS timestamptz)", &["1", "4"]),
        ("tz = CAST('2026-11-18 10:00:00' AS timestamp)", &["1"]),
        ("tz < CAST('2026-11-18 10:00:00' AS timestamp)", &["2"]),
        ("tz = CAST('2026-11-18' AS date)", &["2"]),
        ("n = CAST(1.5 AS integer)", &["2"]),
        ("n = CAST(1 AS integer)", &["4"]),
        ("m = CAST(2 AS bigint)", &["2"]),
        ("n < CAST(2 AS smallint)", &["1", "4"]),
        ("n IN (CAST(1 AS integer), CAST(2 AS integer))", &["2", "4"]),
        ("n BETWEEN CAST(1 AS integer) AND CAST(1.6 AS integer)", &["1", "2", "4"]),
        ("k = CAST(1.5 AS numeric)", &[]),
        ("k = CAST(1 AS numeric)", &["1"]),
        // IS [NOT] DISTINCT FROM.
        ("k IS DISTINCT FROM 1", &["2", "3", "4"]),
        ("k IS NOT DISTINCT FROM 1", &["1"]),
        ("k IS NOT DISTINCT FROM NULL", &["3"]),
        ("k IS DISTINCT FROM NULL", &["1", "2", "4"]),
        ("k IS NOT DISTINCT FROM CAST(NULL AS bigint)", &["3"]),
        ("k IS DISTINCT FROM CAST(NULL AS bigint)", &["1", "2", "4"]),
        ("n IS DISTINCT FROM m", &[]),
        ("n IS NOT DISTINCT FROM m", &["1", "2", "3", "4"]),
        ("k IS DISTINCT FROM CAST(2 AS integer)", &["1", "3", "4"]),
        ("NOT (k IS DISTINCT FROM 1)", &["1"]),
        ("k IS DISTINCT FROM 1 AND id > 1", &["2", "3", "4"]),
        ("CAST(1 AS bigint) IS NOT DISTINCT FROM k", &["1"]),
        ("k + 0 IS NOT DISTINCT FROM 1", &["1"]),
        ("dt IS NOT DISTINCT FROM CAST('2026-11-18' AS timestamp)", &["1", "4"]),
    ] {
        asked(&mut w, &format!("SELECT id FROM k5.z WHERE {when} ORDER BY id"), want);
    }
    for (when, code, words) in [
        ("k = CAST('1' AS text)", "42883", "operator does not exist: bigint = text"),
        ("k IS NOT DISTINCT FROM 'x'", "22P02", "invalid input syntax for type bigint: \"x\""),
    ] {
        let refused = w
            .execute(&format!("SELECT id FROM k5.z WHERE {when}"))
            .unwrap_err();
        assert_eq!(refused.sqlstate(), Some(code), "{when}: {refused}");
        assert!(refused.to_string().starts_with(words), "{when}: {refused}");
    }
    for (sql, want) in [
        (
            "SELECT a.id, b.id FROM k5.z a JOIN k5.z b ON a.k IS NOT DISTINCT FROM b.k \
             WHERE b.id = 3 ORDER BY 1",
            &["3|3"][..],
        ),
        (
            "SELECT a.id, b.id FROM k5.z a JOIN k5.z b ON a.n IS NOT DISTINCT FROM b.m ORDER BY 1, 2",
            &["1|1", "2|2", "3|3", "4|4"],
        ),
        (
            "SELECT a.id, b.id FROM k5.z a JOIN k5.z b ON a.id = b.id \
             WHERE a.dt = CAST('2026-11-18' AS timestamp) ORDER BY 1, 2",
            &["1|1", "4|4"],
        ),
        ("SELECT count(*) FROM k5.z WHERE k IS DISTINCT FROM 2", &["3"]),
    ] {
        asked(&mut w, sql, want);
    }
    // A write's WHERE alike: each UPDATE's rows 18.6's count of the same WHERE.
    for (when, rows) in [
        ("ts = CAST('2026-11-18 10:00:00' AS timestamp(0))", 1),
        ("dt = CAST('2026-11-18' AS timestamp)", 2),
        ("ts = CAST('2026-11-18 10:00:00' AS timestamptz)", 1),
        ("tz < CAST('2026-11-18 10:00:00' AS timestamp)", 1),
        ("n = CAST(1.5 AS integer)", 1),
        ("k IS DISTINCT FROM 1", 3),
        ("k IS NOT DISTINCT FROM NULL", 1),
        ("n IS DISTINCT FROM m", 0),
        ("k IS NOT DISTINCT FROM 2", 1),
    ] {
        assert_eq!(changed(&mut w, &format!("UPDATE k5.z SET tm = tm WHERE {when}")), rows, "{when}");
    }
    // Across types under the session's zone.
    if cfg!(feature = "zones") {
        w.execute("SET TimeZone = 'America/New_York'").unwrap();
        for (when, want) in [
            ("ts = CAST('2026-11-18 15:00:00+00' AS timestamptz)", &["1"][..]),
            ("tz = CAST('2026-11-18 05:00:00' AS timestamp)", &["1"]),
            ("dt = CAST('2026-11-18 05:00:00+00' AS timestamptz)", &["1", "4"]),
            ("ts < CAST('2026-11-18 10:00:00+00' AS timestamptz)", &["2"]),
        ] {
            asked(&mut w, &format!("SELECT id FROM k5.z WHERE {when} ORDER BY id"), want);
        }
        w.execute("RESET TimeZone").unwrap();
    }
    assert_eq!(changed(&mut w, "DELETE FROM k5.z WHERE dt = CAST('2026-11-18' AS timestamp)"), 2);
    assert_eq!(changed(&mut w, "DELETE FROM k5.z WHERE k IS NOT DISTINCT FROM NULL"), 1);
    asked(&mut w, "SELECT id FROM k5.z ORDER BY id", &["2"]);
}

#[test]
fn a_typed_literal_of_any_types_name_takes_an_alias_as_18_6_reads_it() {
    // Each answered or refused as PostgreSQL 18.6 did on 28818 (2026-12-04), R259: a type's name
    // and a string after it where an expression begins are a literal of that type, whatever name
    // the type has, an alias after it as after any literal.
    let path = declared(
        "typed",
        "CREATE SCHEMA k6; CREATE TYPE k6.mood AS ENUM ('ok', 'no'); \
         CREATE TABLE k6.b (id integer PRIMARY KEY);",
        &["INSERT INTO k6.b VALUES (1), (2)"],
    );
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("SET search_path = k6, public").unwrap();
    for (q, want) in [
        ("SELECT int4range '[1,2)' AS x", "[1,2)"),
        ("SELECT pg_catalog.int4range '[1,2)' AS x", "[1,2)"),
        ("SELECT k6.mood 'ok' AS x", "ok"),
        ("SELECT mood 'ok' AS x", "ok"),
        ("SELECT date '2020-01-01' AS d", "2020-01-01"),
        ("SELECT int4range '[1,2)' x", "[1,2)"),
        ("SELECT k6.mood 'ok' x, int4range '[3,4)' AS \"Y\"", "ok|[3,4)"),
        ("SELECT int4range '[1,2)' AS x, pg_typeof(int4range '[1,2)')", "[1,2)|int4range"),
        ("SELECT x FROM (SELECT int4range '[1,5)' AS x) q", "[1,5)"),
        ("SELECT 1 FROM k6.b WHERE int4range '[1,2)' @> 1 AND id = 1", "1"),
        ("SELECT int8range '[1,2)' AS r, numrange '[1,2)' AS n", "[1,2)|[1,2)"),
        ("SELECT mood 'ok'", "ok"),
        ("SELECT varchar(3) 'abcd' AS v, numeric(5,1) '1.25' AS n", "abc|1.3"),
        ("SELECT k6.mood 'ok' AS x ORDER BY x", "ok"),
    ] {
        asked(&mut w, q, &[want]);
    }
}

#[test]
fn an_integers_text_is_read_as_18_6_s_input_wherever_text_becomes_an_integer() {
    // Each answered or refused as PostgreSQL 18.6 did on 28818 (2026-12-16), W491: text becomes an
    // integer by the type's input, underscores between digits and the 0x, 0o and 0b prefixes among
    // it, in a cast, a typed literal and an assignment.
    let path = declared(
        "integers",
        "CREATE SCHEMA k7; CREATE TABLE k7.t (k integer PRIMARY KEY, v smallint);",
        &[],
    );
    let mut w = Snail::open_writing(&path).unwrap();
    for (q, want) in [
        ("SELECT '1_000'::int4, '1_000_000'::int8, '0x1F'::int4", "1000|1000000|31"),
        ("SELECT int2 '1_000'", "1000"),
        ("SELECT CAST('1_000' AS integer)", "1000"),
        ("SELECT ('1_000'::text)::int2", "1000"),
        ("SELECT ' 12 '::int4, ' -0b101 '::int8, '0o17'::int2", "12|-5|15"),
        ("SELECT '0x7FFFFFFF'::int4, '-0x80000000'::int4", "2147483647|-2147483648"),
    ] {
        asked(&mut w, q, &[want]);
    }
    for (q, words) in [
        ("SELECT '1__0'::int4", "invalid input syntax for type integer: \"1__0\""),
        ("SELECT '0x'::int4", "invalid input syntax for type integer: \"0x\""),
        ("SELECT '_1'::int4", "invalid input syntax for type integer: \"_1\""),
        ("SELECT '1_'::int4", "invalid input syntax for type integer: \"1_\""),
        ("SELECT '40_000'::int2", "value \"40_000\" is out of range for type smallint"),
        ("SELECT '0x80000000'::int4", "value \"0x80000000\" is out of range for type integer"),
        ("SELECT 'abc'::int8", "invalid input syntax for type bigint: \"abc\""),
        ("INSERT INTO k7.t VALUES (9, '1__0')", "invalid input syntax for type smallint: \"1__0\""),
    ] {
        let e = w.execute(q).expect_err(q).to_string();
        assert_eq!(e, words, "{q}");
    }
    assert_eq!(changed(&mut w, "INSERT INTO k7.t VALUES (1, '1_000')"), 1);
    assert_eq!(changed(&mut w, "INSERT INTO k7.t VALUES ('0x2', '0b11')"), 1);
    asked(&mut w, "SELECT k, v FROM k7.t ORDER BY k", &["1|1000", "2|3"]);
}
