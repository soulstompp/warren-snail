//! An INSERT's VALUES taking any expression, and an INSERT … SELECT's draws, as PostgreSQL 18.6
//! makes them: each VALUES cell typed against its column and computed, a scalar subquery read at
//! the statement's snapshot, a literal its column does not read assigned as 18.6 assigns it, and
//! each nextval, currval and lastval in the place 18.6's row-by-row order gives it among the
//! DEFAULTs' draws: a VALUES list of several rows in its list's order, one row in the table's, an
//! INSERT … SELECT's row after its question's calls for that row, a DISTINCT question's after the
//! question whole. Every answer and refusal is 18.6's over the same statements (`session.nu --suite
//! inserts`). A snail writes on its own only with `standalone`, as `tests/ddl.rs`.
#![cfg(feature = "standalone")]

mod weather;

use warren_snail::catalog::Catalog;
use warren_snail::read::{Snail, Snails};
use weather::{public_snail, tmp, write, Session};

const DDL: &str = "CREATE SCHEMA s;
     CREATE TABLE s.base (id integer NOT NULL, PRIMARY KEY (id));";

/// The snails a test writes, at paths of its name, opened together to write: a snail of each
/// schema of `schemas` its statements make objects in, the one table's, and one of `public` for
/// those named alone.
fn snail(name: &str, schemas: &[&str]) -> Snails {
    let mut paths = Vec::new();
    for s in schemas {
        let path = tmp(&format!("inserts-{name}-{s}.snail"));
        write(&path, &Catalog::parse(&format!("CREATE SCHEMA {s};")).unwrap(), &[]).unwrap();
        paths.push(path);
    }
    let path = tmp(&format!("inserts-{name}.snail"));
    write(&path, &Catalog::parse(DDL).unwrap(), &[]).unwrap();
    paths.push(path);
    paths.push(public_snail(&format!("inserts-{name}")));
    let opened: Vec<&std::path::Path> = paths.iter().map(|p| p.as_path()).collect();
    Snails::open_writing(&opened).unwrap()
}

/// Each statement taken in turn.
fn run(w: &mut impl Session, statements: &[&str]) {
    for sql in statements {
        w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
}

/// A statement's refusal: its SQLSTATE and its words.
fn refused(w: &mut impl Session, sql: &str) -> (Option<&'static str>, String) {
    let e = w
        .execute(sql)
        .err()
        .unwrap_or_else(|| panic!("{sql} was taken"));
    (e.sqlstate(), e.to_string())
}

/// An answer's rows, each value as PostgreSQL's output function writes it, `|` between them, `;`
/// between rows.
fn rows(w: &mut impl Session, sql: &str) -> String {
    let done = w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let b = done.answer.expect("an answer");
    w.text_of(&b)
        .unwrap()
        .into_iter()
        .map(|r| {
            r.into_iter()
                .map(|v| v.unwrap_or_else(|| "NULL".into()))
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect::<Vec<_>>()
        .join(";")
}

#[test]
fn a_values_row_s_expressions_are_computed_and_assigned_as_postgresql_does() {
    let mut w = snail("computed", &["v1"]);
    run(
        &mut w,
        &[
            "CREATE TABLE v1.t (id integer PRIMARY KEY, n integer, s text, b boolean, \
             d numeric(9,1), vc varchar(3))",
            "INSERT INTO v1.t VALUES (1, 2 + 3, upper('a') || 'b', 1 < 2, 2.25 * 2, 'ab')",
            "INSERT INTO v1.t VALUES (2, abs(-4) * (1 + 1), lower('X'), NOT true, 1.0 / 3, \
             substr('abcdef', 2, 3)), (3, coalesce(NULL, 7), 'x' || 3, NULL IS NULL, \
             round(2.45, 1), repeat('z', 2))",
            "INSERT INTO v1.t VALUES (4, CASE WHEN 1 > 2 THEN 1 ELSE 2 END, concat('a', 1, NULL), \
             'yes'::boolean, '5'::numeric + 0.05, 'abc'::varchar(2))",
            "INSERT INTO v1.t VALUES (6, 1.5 + 1, NULL, NULL, -(2.35), NULL)",
            "INSERT INTO v1.t (id, n) VALUES (7, length('abcd')), (8, -length('ab'))",
        ],
    );
    assert_eq!(
        rows(&mut w, "SELECT * FROM v1.t ORDER BY id"),
        "1|5|Ab|t|4.5|ab;2|8|x|f|0.3|bcd;3|7|x3|t|2.5|zz;4|2|a1|t|5.1|ab;\
         6|3|NULL|NULL|-2.4|NULL;7|4|NULL|NULL|NULL|NULL;8|-2|NULL|NULL|NULL|NULL"
    );
    for (sql, code, words) in [
        (
            "INSERT INTO v1.t VALUES (10, 1 / 0, 'a', true, 1, 'a')",
            "22012",
            "division by zero",
        ),
        (
            "INSERT INTO v1.t VALUES (11, 'x' || 1, 'a', true, 1, 'a')",
            "42804",
            "column \"n\" is of type integer but expression is of type text",
        ),
        (
            "INSERT INTO v1.t VALUES (12, 2147483647 + 1, 'a', true, 1, 'a')",
            "22003",
            "integer out of range",
        ),
        (
            "INSERT INTO v1.t VALUES (13, 1, 'a', true, 1, repeat('a', 4))",
            "22001",
            "value too long for type character varying(3)",
        ),
        (
            "INSERT INTO v1.t VALUES (14, 1, 'a', 1 + 1, 1, 'a')",
            "42804",
            "column \"b\" is of type boolean but expression is of type integer",
        ),
        (
            "INSERT INTO v1.t VALUES (17, 1, 'a', true, 1, 'a'), (18, 1 / 0, 'a', true, 1, 'a')",
            "22012",
            "division by zero",
        ),
    ] {
        assert_eq!(refused(&mut w, sql), (Some(code), weather::hinted(words)), "{sql}");
    }
    assert_eq!(rows(&mut w, "SELECT count(*) FROM v1.t"), "7");
}

#[test]
fn a_literal_its_column_does_not_read_is_assigned_as_postgresql_assigns_it() {
    let mut w = snail("assigned", &["v1"]);
    run(
        &mut w,
        &[
            "CREATE TABLE v1.t (id integer PRIMARY KEY, n integer, s text, b boolean, \
             d numeric(9,1), vc varchar(3))",
            "INSERT INTO v1.t VALUES (5, 2.5, 7, 'true', 3, 12)",
            "CREATE TABLE v1.a (id integer PRIMARY KEY, a integer[])",
            "INSERT INTO v1.a VALUES (1, ARRAY[1, 1 + 1]), (2, ARRAY[3 - 2, 2])",
        ],
    );
    assert_eq!(rows(&mut w, "SELECT * FROM v1.t"), "5|3|7|t|3.0|12");
    assert_eq!(rows(&mut w, "SELECT * FROM v1.a ORDER BY id"), "1|{1,2};2|{1,2}");
}

#[test]
fn a_scalar_subquery_in_values_reads_the_statement_s_snapshot() {
    let mut w = snail("subquery", &["v2"]);
    run(
        &mut w,
        &[
            "CREATE TABLE v2.t (id integer PRIMARY KEY, n bigint)",
            "INSERT INTO v2.t VALUES (1, 10), (2, 20)",
            "INSERT INTO v2.t VALUES ((SELECT max(id) FROM v2.t) + 1, (SELECT count(*) FROM v2.t))",
            "INSERT INTO v2.t VALUES ((SELECT max(id) FROM v2.t) + 1, (SELECT sum(n) FROM v2.t)), \
             ((SELECT max(id) FROM v2.t) + 2, (SELECT count(*) FROM v2.t))",
            "INSERT INTO v2.t VALUES (10, (SELECT n FROM v2.t WHERE id = 99))",
        ],
    );
    assert_eq!(
        refused(&mut w, "INSERT INTO v2.t VALUES (11, (SELECT n FROM v2.t))"),
        (
            Some("21000"),
            "more than one row returned by a subquery used as an expression".to_string()
        )
    );
    assert_eq!(
        rows(&mut w, "SELECT * FROM v2.t ORDER BY id"),
        "1|10;2|20;3|2;4|32;5|3;10|NULL"
    );
}

#[test]
fn a_values_list_of_several_rows_draws_in_its_list_s_order_then_the_rest() {
    let mut w = snail("several", &["v3"]);
    run(
        &mut w,
        &[
            "CREATE TABLE v3.t (id serial PRIMARY KEY, b bigint, c bigint)",
            "INSERT INTO v3.t (b) VALUES (nextval('v3.t_id_seq')), (nextval('v3.t_id_seq'))",
            "INSERT INTO v3.t (b, id) VALUES (nextval('v3.t_id_seq'), DEFAULT), \
             (nextval('v3.t_id_seq'), DEFAULT)",
            "INSERT INTO v3.t (b, c) VALUES (currval('v3.t_id_seq'), nextval('v3.t_id_seq')), \
             (lastval(), currval('v3.t_id_seq'))",
            "INSERT INTO v3.t (b) VALUES (setval('v3.t_id_seq', 300)), (2)",
            "CREATE SEQUENCE v3.other",
            "CREATE TABLE v3.u (a bigint DEFAULT nextval('v3.other') PRIMARY KEY, b bigint, \
             c bigint DEFAULT nextval('v3.other'))",
            "INSERT INTO v3.u (b) VALUES (nextval('v3.other')), (nextval('v3.other'))",
            "INSERT INTO v3.u (c, b) VALUES (DEFAULT, nextval('v3.other')), \
             (DEFAULT, nextval('v3.other'))",
            "INSERT INTO v3.u VALUES (nextval('v3.other'), DEFAULT, nextval('v3.other') * 10), \
             (DEFAULT, nextval('v3.other'), DEFAULT)",
        ],
    );
    assert_eq!(
        rows(&mut w, "SELECT * FROM v3.t ORDER BY id"),
        "2|1|NULL;4|3|NULL;6|5|NULL;8|7|NULL;10|8|9;11|10|10;301|300|NULL;302|2|NULL"
    );
    assert_eq!(
        rows(&mut w, "SELECT * FROM v3.u ORDER BY a"),
        "2|1|3;5|4|6;9|8|7;12|11|10;13|NULL|140;15|16|17"
    );
}

#[test]
fn one_values_row_draws_in_the_table_s_column_order() {
    let mut w = snail("one", &["v3"]);
    run(
        &mut w,
        &[
            "CREATE TABLE v3.t (id serial PRIMARY KEY, b bigint, c bigint)",
            "INSERT INTO v3.t (b) VALUES (nextval('v3.t_id_seq'))",
            "INSERT INTO v3.t (b, id) VALUES (nextval('v3.t_id_seq'), DEFAULT)",
            "INSERT INTO v3.t (b, c) VALUES (currval('v3.t_id_seq'), nextval('v3.t_id_seq'))",
            "INSERT INTO v3.t (c, b) VALUES (nextval('v3.t_id_seq'), nextval('v3.t_id_seq') * 100)",
            "INSERT INTO v3.t (b) VALUES (setval('v3.t_id_seq', 200))",
        ],
    );
    assert_eq!(
        rows(&mut w, "SELECT * FROM v3.t ORDER BY id"),
        "1|2|NULL;3|4|NULL;5|5|6;7|800|9;10|200|NULL"
    );
    assert_eq!(rows(&mut w, "SELECT currval('v3.t_id_seq'), lastval()"), "200|200");
}

#[test]
fn a_values_row_refused_stops_before_the_next_row_draws() {
    let mut w = snail("stops", &["v5"]);
    run(
        &mut w,
        &[
            "CREATE TABLE v5.t (id serial PRIMARY KEY, n integer CHECK (n > 0), b bigint)",
        ],
    );
    assert_eq!(
        refused(
            &mut w,
            "INSERT INTO v5.t (n, b) VALUES (-1, nextval('v5.t_id_seq')), (1, nextval('v5.t_id_seq'))"
        ),
        (
            Some("23514"),
            "new row for relation \"t\" violates check constraint \"t_n_check\"\nDETAIL:  Failing row \
             contains (2, -1, 1)."
                .to_string()
        )
    );
    assert_eq!(rows(&mut w, "SELECT nextval('v5.t_id_seq')"), "3");
    assert_eq!(
        refused(
            &mut w,
            "INSERT INTO v5.t (n, b) VALUES (1, nextval('v5.t_id_seq')), (2, 1 / (SELECT 0)), \
             (3, nextval('v5.t_id_seq'))"
        ),
        (Some("22012"), "division by zero".to_string())
    );
    assert_eq!(rows(&mut w, "SELECT nextval('v5.t_id_seq')"), "6");
    // A cell its column refuses is refused before any row draws.
    assert_eq!(
        refused(
            &mut w,
            "INSERT INTO v5.t (n, b) VALUES (1, nextval('v5.t_id_seq')), (2, 'x' || 1)"
        ),
        (
            Some("42804"),
            weather::hinted("column \"b\" is of type bigint but expression is of type text")
        )
    );
    assert_eq!(rows(&mut w, "SELECT nextval('v5.t_id_seq')"), "7");
}

#[test]
fn a_row_that_draws_is_checked_as_it_is_made_so_a_refusal_stops_the_draws() {
    let mut w = snail("checked", &["w1"]);
    run(
        &mut w,
        &[
            "CREATE SEQUENCE w1.q",
            "CREATE TABLE w1.src (k integer PRIMARY KEY)",
            "INSERT INTO w1.src VALUES (1), (2), (3), (4)",
            "CREATE TABLE w1.c (id bigint DEFAULT nextval('w1.q') PRIMARY KEY, b bigint, \
             k integer CHECK (k > 0))",
            "CREATE TABLE w1.n (id bigint DEFAULT nextval('w1.q') PRIMARY KEY, b bigint, \
             k integer NOT NULL)",
            "CREATE DOMAIN w1.pos AS integer CHECK (VALUE > 0)",
            "CREATE TABLE w1.d (id bigint DEFAULT nextval('w1.q') PRIMARY KEY, b bigint, k w1.pos)",
            "CREATE TABLE w1.t (id bigint DEFAULT nextval('w1.q') PRIMARY KEY, b bigint, k integer)",
            "INSERT INTO w1.t VALUES (5, 0, 0)",
            "CREATE TABLE w1.g (n integer PRIMARY KEY CHECK (n < 2), m serial)",
        ],
    );
    let check = |row: &str| {
        (
            Some("23514"),
            format!(
                "new row for relation \"c\" violates check constraint \"c_k_check\"\nDETAIL:  Failing row \
                 contains {row}."
            ),
        )
    };
    let key = |k: &str| {
        (
            Some("23505"),
            format!("duplicate key value violates unique constraint \"t_pkey\"\nDETAIL:  Key (id)=({k}) already exists."),
        )
    };
    // Each refused at 18.6's row, the sequence's next value 18.6's after it (2026-11-15).
    for (sql, why, next) in [
        (
            "INSERT INTO w1.c (b, k) SELECT nextval('w1.q'), k - 2 FROM w1.src ORDER BY k",
            check("(2, 1, -1)"),
            "3",
        ),
        (
            "INSERT INTO w1.c (b, k) SELECT nextval('w1.q'), 3 - k FROM w1.src ORDER BY k",
            check("(6, 5, 0)"),
            "7",
        ),
        (
            "INSERT INTO w1.c (b, k) SELECT nextval('w1.q'), 3 - k FROM w1.src ORDER BY k \
             RETURNING id",
            check("(6, 5, 0)"),
            "7",
        ),
        (
            "INSERT INTO w1.c (b, k) SELECT nextval('w1.q'), x FROM (VALUES (1), (2), (-1), (3)) v(x)",
            check("(6, 5, -1)"),
            "7",
        ),
        (
            "INSERT INTO w1.c (b, k) SELECT nextval('w1.q'), 3 - k FROM w1.src \
             UNION ALL SELECT nextval('w1.q'), 9",
            check("(6, 5, 0)"),
            "7",
        ),
        // Its DEFAULTs alone drawing.
        (
            "INSERT INTO w1.c (k) SELECT 3 - k FROM w1.src ORDER BY k",
            check("(3, null, 0)"),
            "4",
        ),
        (
            "INSERT INTO w1.c (b, k) SELECT 1, 3 - k FROM w1.src ORDER BY k",
            check("(3, 1, 0)"),
            "4",
        ),
        (
            "INSERT INTO w1.n (b, k) SELECT nextval('w1.q'), NULLIF(k, 2) FROM w1.src ORDER BY k",
            (
                Some("23502"),
                "null value in column \"k\" of relation \"n\" violates not-null constraint\n\
                 DETAIL:  Failing row contains (4, 3, null)."
                    .to_string(),
            ),
            "5",
        ),
        (
            "INSERT INTO w1.d (b, k) SELECT nextval('w1.q'), 3 - k FROM w1.src ORDER BY k",
            (
                Some("23514"),
                "value for domain w1.pos violates check constraint \"pos_check\"".to_string(),
            ),
            "7",
        ),
        // Its keys, against the rows the table holds and the rows before it.
        (
            "INSERT INTO w1.t (id, b) SELECT k + 3, nextval('w1.q') FROM w1.src ORDER BY k",
            key("5"),
            "3",
        ),
        (
            "INSERT INTO w1.t (id, b) SELECT k / 2 + 100, nextval('w1.q') FROM w1.src ORDER BY k",
            key("101"),
            "4",
        ),
        (
            "INSERT INTO w1.t VALUES (5, nextval('w1.q'), 1), (DEFAULT, nextval('w1.q'), 2), \
             (DEFAULT, nextval('w1.q'), 3)",
            key("5"),
            "2",
        ),
        (
            "INSERT INTO w1.t (id, k) VALUES (DEFAULT, 1), (5, 2), (DEFAULT, 3)",
            key("5"),
            "2",
        ),
        (
            "INSERT INTO w1.c (b, k) VALUES (nextval('w1.q'), 1), (nextval('w1.q'), -1), \
             (nextval('w1.q'), 2)",
            check("(4, 3, -1)"),
            "5",
        ),
    ] {
        run(&mut w, &["SELECT setval('w1.q', 1, false)"]);
        assert_eq!(refused(&mut w, sql), why, "{sql}");
        assert_eq!(rows(&mut w, "SELECT nextval('w1.q')"), next, "{sql}");
    }
    assert_eq!(
        refused(&mut w, "INSERT INTO w1.g (n) VALUES (generate_series(1, 3))"),
        (
            Some("23514"),
            "new row for relation \"g\" violates check constraint \"g_n_check\"\nDETAIL:  Failing row \
             contains (2, 2)."
                .to_string()
        )
    );
    assert_eq!(rows(&mut w, "SELECT nextval('w1.g_m_seq')"), "3");
    // Rows that each pass are written, as before.
    run(
        &mut w,
        &[
            "SELECT setval('w1.q', 1, false)",
            "INSERT INTO w1.c (b, k) SELECT nextval('w1.q'), k FROM w1.src ORDER BY k",
            "INSERT INTO w1.t (b) SELECT k FROM w1.src ORDER BY k",
        ],
    );
    assert_eq!(rows(&mut w, "SELECT * FROM w1.c ORDER BY id"), "2|1|1;4|3|2;6|5|3;8|7|4");
    assert_eq!(rows(&mut w, "SELECT * FROM w1.t ORDER BY id"), "5|0|0;9|1|NULL;10|2|NULL;11|3|NULL;12|4|NULL");
}

#[test]
fn a_set_operation_s_rows_and_a_question_drawing_nothing_are_checked_as_they_are_made() {
    let mut w = snail("checked-each", &["w1"]);
    run(
        &mut w,
        &[
            "CREATE SEQUENCE w1.q",
            "CREATE TABLE w1.src (k integer PRIMARY KEY)",
            "INSERT INTO w1.src VALUES (1), (2), (3), (4)",
            "CREATE TABLE w1.c (id bigint DEFAULT nextval('w1.q') PRIMARY KEY, b bigint, \
             k integer CHECK (k > 0))",
            "CREATE TABLE w1.e (b bigint, k integer CHECK (k > 0))",
        ],
    );
    let check = |t: &str, row: &str| {
        (
            Some("23514"),
            format!(
                "new row for relation \"{t}\" violates check constraint \"{t}_k_check\"\nDETAIL:  Failing \
                 row contains {row}."
            ),
        )
    };
    let zero = || (Some("22012"), "division by zero".to_string());
    // Each refused at 18.6's row, the sequence's next value 18.6's after it (2026-11-16).
    for (sql, why, next) in [
        // A set operation standing as the question hands its rows on as they are made.
        (
            "INSERT INTO w1.e SELECT nextval('w1.q'), 3 - k FROM w1.src UNION ALL SELECT nextval('w1.q'), 9",
            check("e", "(3, 0)"),
            "4",
        ),
        (
            "INSERT INTO w1.e (SELECT nextval('w1.q'), 1 UNION ALL SELECT nextval('w1.q'), -1 \
             UNION ALL SELECT nextval('w1.q'), 3)",
            check("e", "(2, -1)"),
            "3",
        ),
        (
            "INSERT INTO w1.e VALUES (nextval('w1.q'), 1), (nextval('w1.q'), -1), (nextval('w1.q'), 3)",
            check("e", "(2, -1)"),
            "3",
        ),
        // A question that draws nothing: each row filled and checked before the next is made, so a
        // row refused comes before a later row's error; where 18.6 makes the question part of the
        // INSERT, the row erring takes the DEFAULTs of the columns before it first.
        (
            "INSERT INTO w1.c (k) SELECT 6 / (k - 3) FROM w1.src ORDER BY k",
            check("c", "(1, null, -3)"),
            "2",
        ),
        ("INSERT INTO w1.c (k) SELECT 6 / (3 - k) FROM w1.src ORDER BY k", zero(), "3"),
        ("INSERT INTO w1.c (k) SELECT 6 / (3 - k) FROM w1.src", zero(), "4"),
        ("INSERT INTO w1.c (b, k) SELECT 6 / (3 - k), 1 FROM w1.src", zero(), "4"),
        ("INSERT INTO w1.c (k) SELECT 6 / (3 - g) FROM generate_series(1, 4) g", zero(), "4"),
    ] {
        run(&mut w, &["SELECT setval('w1.q', 1, false)"]);
        assert_eq!(refused(&mut w, sql), why, "{sql}");
        assert_eq!(rows(&mut w, "SELECT nextval('w1.q')"), next, "{sql}");
    }
    // Rows that each pass are written, each DEFAULT drawn as its row is filled.
    run(
        &mut w,
        &[
            "SELECT setval('w1.q', 1, false)",
            "INSERT INTO w1.c (k) SELECT k FROM w1.src ORDER BY k",
            "INSERT INTO w1.e SELECT nextval('w1.q'), 1 UNION ALL SELECT nextval('w1.q'), 2",
        ],
    );
    assert_eq!(rows(&mut w, "SELECT * FROM w1.c ORDER BY id"), "1|NULL|1;2|NULL|2;3|NULL|3;4|NULL|4");
    assert_eq!(rows(&mut w, "SELECT * FROM w1.e ORDER BY b"), "5|1;6|2");
}

#[test]
fn the_row_a_question_errs_on_is_read_column_by_column_and_every_question_s_rows_checked_as_made() {
    let mut w = snail("column-by-column", &["w1"]);
    run(
        &mut w,
        &[
            "CREATE SEQUENCE w1.q",
            "CREATE TABLE w1.src (k integer PRIMARY KEY)",
            "INSERT INTO w1.src VALUES (1), (2), (3), (4)",
            "CREATE TABLE w1.f (x integer, id bigint DEFAULT nextval('w1.q'), y integer CHECK (y > 0))",
            "CREATE TABLE w1.e (b bigint, k integer CHECK (k > 0))",
            "CREATE TABLE w1.k (id integer PRIMARY KEY, k integer CHECK (k > 0))",
            "INSERT INTO w1.k VALUES (5, 5)",
        ],
    );
    let check = |t: &str, c: &str, row: &str| {
        (
            Some("23514"),
            format!(
                "new row for relation \"{t}\" violates check constraint \"{t}_{c}_check\"\nDETAIL:  Failing \
                 row contains {row}."
            ),
        )
    };
    let key = |k: &str| {
        (
            Some("23505"),
            format!("duplicate key value violates unique constraint \"k_pkey\"\nDETAIL:  Key (id)=({k}) already exists."),
        )
    };
    let zero = || (Some("22012"), "division by zero".to_string());
    // Each refused at 18.6's row, the sequence's next value 18.6's after it (2026-11-16).
    for (sql, why, next) in [
        // The row erring read column by column in the table's order: the DEFAULT between two
        // columns drawn where the second errs, not where the first does, nor where its WHERE errs.
        ("INSERT INTO w1.f (x, y) SELECT k, 6 / (3 - k) FROM w1.src", zero(), "4"),
        ("INSERT INTO w1.f (y, x) SELECT 6 / (3 - k), k FROM w1.src", zero(), "4"),
        ("INSERT INTO w1.f (x, y) SELECT 6 / (3 - k), k FROM w1.src", zero(), "3"),
        ("INSERT INTO w1.f (x, y) SELECT k, 6 / (3 - k) FROM generate_series(1, 4) k", zero(), "4"),
        ("INSERT INTO w1.f (x, y) SELECT k, 6 / (3 - k) FROM (SELECT k FROM w1.src) s", zero(), "4"),
        ("INSERT INTO w1.f (x, y) SELECT k, 6 / (3 - k) FROM w1.src WHERE k > 0", zero(), "4"),
        ("INSERT INTO w1.f (x, y) SELECT k, k FROM w1.src WHERE 6 / (3 - k) > 0", zero(), "3"),
        ("INSERT INTO w1.f (x, y) SELECT k, 6 / (3 - k) FROM w1.src ORDER BY k", zero(), "3"),
        // A table no DEFAULT draws for: each row checked as made, a refusal before a later error.
        ("INSERT INTO w1.e SELECT 1, 6 / (k - 3) FROM w1.src ORDER BY k", check("e", "k", "(1, -3)"), "1"),
        ("INSERT INTO w1.e SELECT 1, 6 / (k - 3) FROM w1.src", check("e", "k", "(1, -3)"), "1"),
        (
            "INSERT INTO w1.e SELECT 1, 6 / (k - 3) FROM (SELECT k FROM w1.src ORDER BY k) s",
            check("e", "k", "(1, -3)"),
            "1",
        ),
        ("INSERT INTO w1.e SELECT 1, 6 / (3 - k) FROM w1.src", zero(), "1"),
        ("INSERT INTO w1.k SELECT k + 3, 6 / (k - 3) FROM w1.src", check("k", "k", "(4, -3)"), "1"),
        ("INSERT INTO w1.k SELECT k / 2 + 10, 6 / (4 - k) FROM w1.src ORDER BY k", key("11"), "1"),
        ("INSERT INTO w1.k SELECT k + 3, 6 / (4 - k) FROM w1.src ORDER BY k", key("5"), "1"),
    ] {
        run(&mut w, &["SELECT setval('w1.q', 1, false)"]);
        assert_eq!(refused(&mut w, sql), why, "{sql}");
        assert_eq!(rows(&mut w, "SELECT nextval('w1.q')"), next, "{sql}");
    }
    assert_eq!(rows(&mut w, "SELECT count(*) FROM w1.f"), "0");
    assert_eq!(rows(&mut w, "SELECT count(*) FROM w1.e"), "0");
    assert_eq!(rows(&mut w, "SELECT * FROM w1.k"), "5|5");
}

#[test]
fn an_insert_select_draws_each_row_s_defaults_after_its_calls() {
    let mut w = snail("select", &["d1"]);
    run(
        &mut w,
        &[
            "CREATE TABLE d1.src (k integer PRIMARY KEY, x integer)",
            "INSERT INTO d1.src VALUES (3, 30), (1, 10), (2, 20)",
            "CREATE TABLE d1.t (id serial PRIMARY KEY, b bigint, k integer)",
            "INSERT INTO d1.t (b, k) SELECT nextval('d1.t_id_seq'), k FROM d1.src ORDER BY k",
            "INSERT INTO d1.t (k, b) SELECT k, nextval('d1.t_id_seq') * 10 + nextval('d1.t_id_seq') \
             FROM d1.src WHERE k > 1 ORDER BY k",
            "INSERT INTO d1.t (b, k) SELECT nextval('d1.t_id_seq'), count(*) FROM d1.src",
            "CREATE TABLE d1.g (id integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY, b bigint, \
             k integer)",
            "INSERT INTO d1.g (b, k) SELECT nextval(pg_get_serial_sequence('d1.g', 'id')), k \
             FROM d1.src ORDER BY k",
        ],
    );
    assert_eq!(
        rows(&mut w, "SELECT * FROM d1.t ORDER BY id"),
        "2|1|1;4|3|2;6|5|3;9|78|2;12|111|3;14|13|3"
    );
    assert_eq!(rows(&mut w, "SELECT * FROM d1.g ORDER BY id"), "2|1|1;4|3|2;6|5|3");
}

#[test]
fn an_insert_select_sorted_or_cut_draws_in_its_sorted_order() {
    let mut w = snail("sorted", &["d1"]);
    run(
        &mut w,
        &[
            "CREATE TABLE d1.src (k integer PRIMARY KEY, x integer)",
            "INSERT INTO d1.src VALUES (3, 30), (1, 10), (2, 20)",
            "CREATE TABLE d1.t (id serial PRIMARY KEY, b bigint, k integer)",
            "INSERT INTO d1.t (b, k) SELECT nextval('d1.t_id_seq'), k FROM d1.src ORDER BY k DESC",
            "INSERT INTO d1.t (b, k) SELECT currval('d1.t_id_seq'), k FROM d1.src ORDER BY k",
            "INSERT INTO d1.t (b, k) SELECT nextval('d1.t_id_seq'), k FROM d1.src ORDER BY k LIMIT 2",
        ],
    );
    assert_eq!(
        rows(&mut w, "SELECT * FROM d1.t ORDER BY id"),
        "2|1|3;4|3|2;6|5|1;7|6|1;8|7|2;9|8|3;11|10|1;13|12|2"
    );
}

#[test]
fn a_distinct_question_s_defaults_are_drawn_after_it() {
    let mut w = snail("distinct", &["d4"]);
    run(
        &mut w,
        &[
            "CREATE TABLE d4.src (k integer PRIMARY KEY, x integer)",
            "INSERT INTO d4.src VALUES (3, 30), (1, 10), (2, 20), (4, 10)",
            "CREATE TABLE d4.t (id serial PRIMARY KEY, b bigint, k integer)",
            "INSERT INTO d4.t (b, k) SELECT nextval('d4.t_id_seq'), 1 FROM d4.src",
            "INSERT INTO d4.t (k, b) SELECT DISTINCT x, currval('d4.t_id_seq') FROM d4.src ORDER BY x",
        ],
    );
    assert_eq!(
        rows(&mut w, "SELECT * FROM d4.t ORDER BY id"),
        "2|1|1;4|3|1;6|5|1;8|7|1;9|8|10;10|8|20;11|8|30"
    );
}

#[test]
fn a_value_given_a_generated_column_is_refused_in_postgresql_s_words() {
    let mut w = snail("generated", &["v4"]);
    run(
        &mut w,
        &[
            "CREATE TABLE v4.g (id integer PRIMARY KEY, n integer, \
             m integer GENERATED ALWAYS AS (n * 10) STORED)",
            "INSERT INTO v4.g (id, n) VALUES (1, 2 + 3)",
        ],
    );
    assert_eq!(
        refused(&mut w, "INSERT INTO v4.g VALUES (3, 1, 1 + 1)"),
        (
            Some("428C9"),
            "cannot insert a non-DEFAULT value into column \"m\"\nDETAIL:  Column \"m\" is a generated \
             column."
                .to_string()
        )
    );
    assert_eq!(rows(&mut w, "SELECT * FROM v4.g"), "1|5|50");
}

#[test]
fn a_set_in_a_one_row_values_inserts_a_row_for_each_value() {
    let mut w = snail("set", &["u1"]);
    run(
        &mut w,
        &["CREATE TABLE u1.v (n integer PRIMARY KEY)"],
    );
    let inserted = |w: &mut Snails, sql: &str| w.execute(sql).unwrap().rows;
    assert_eq!(inserted(&mut w, "INSERT INTO u1.v VALUES (generate_series(1, 3))"), 3);
    assert_eq!(
        inserted(&mut w, "INSERT INTO u1.v (n) VALUES (generate_series(1, 0))"),
        0
    );
    assert_eq!(
        rows(&mut w, "INSERT INTO u1.v VALUES (unnest(ARRAY[7, 8])) RETURNING n"),
        "7;8"
    );
    // Several rows take no set; one row's sets run beside each other, the shorter giving NULL.
    assert_eq!(
        refused(&mut w, "INSERT INTO u1.v VALUES (generate_series(1, 2)), (5)"),
        (
            Some("0A000"),
            "set-returning functions are not allowed in VALUES".to_string()
        )
    );
    assert_eq!(
        refused(
            &mut w,
            "INSERT INTO u1.v VALUES (generate_series(1, 2) + generate_series(10, 12)) RETURNING n"
        ),
        (
            Some("23502"),
            "null value in column \"n\" of relation \"v\" violates not-null constraint\nDETAIL:  Failing \
             row contains (null)."
                .to_string()
        )
    );
    assert_eq!(rows(&mut w, "SELECT n FROM u1.v ORDER BY n"), "1;2;3;7;8");
    // Each row's DEFAULTs, and the draw a bare set's last call makes past its rows.
    run(
        &mut w,
        &["CREATE TABLE u1.w (n integer PRIMARY KEY, m integer DEFAULT 0, s serial)"],
    );
    assert_eq!(
        rows(
            &mut w,
            "INSERT INTO u1.w VALUES (generate_series(1, 2), DEFAULT) RETURNING n, m, s"
        ),
        "1|0|1;2|0|2"
    );
    assert_eq!(rows(&mut w, "SELECT nextval('u1.w_s_seq')"), "4");
    run(&mut w, &["INSERT INTO u1.w (n) VALUES (generate_series(11, 10))"]);
    assert_eq!(rows(&mut w, "SELECT nextval('u1.w_s_seq')"), "6");
    assert_eq!(
        rows(
            &mut w,
            "INSERT INTO u1.w (s, n) VALUES (DEFAULT, generate_series(21, 22) + 0) RETURNING n, s"
        ),
        "21|7;22|8"
    );
    assert_eq!(rows(&mut w, "SELECT nextval('u1.w_s_seq')"), "9");
    assert_eq!(
        rows(&mut w, "SELECT * FROM u1.w ORDER BY n"),
        "1|0|1;2|0|2;21|0|7;22|0|8"
    );
}

#[test]
fn returning_s_sequence_calls_are_made_as_each_row_is_written() {
    let mut w = snail("returning-calls", &["w20"]);
    run(
        &mut w,
        &[
            "CREATE TABLE w20.q (n integer PRIMARY KEY, m serial)",
            "CREATE TABLE w20.src (k integer PRIMARY KEY)",
            "CREATE TABLE w20.r (k integer PRIMARY KEY, v integer)",
            "INSERT INTO w20.src VALUES (1), (2), (3), (4)",
        ],
    );
    for (sql, want) in [
        (
            "INSERT INTO w20.q (n) VALUES (71), (72) RETURNING n, m, currval('w20.q_m_seq')",
            "71|1|1;72|2|2",
        ),
        (
            "INSERT INTO w20.q (n) VALUES (generate_series(31, 32)) \
             RETURNING n, m, currval('w20.q_m_seq')",
            "31|3|3;32|4|4",
        ),
        ("SELECT nextval('w20.q_m_seq')", "6"),
        (
            "INSERT INTO w20.q (n) SELECT k + 80 FROM w20.src \
             RETURNING n, m, currval('w20.q_m_seq')",
            "81|7|7;82|8|8;83|9|9;84|10|10",
        ),
        (
            "INSERT INTO w20.q (n) VALUES (91), (92) RETURNING n, nextval('w20.q_m_seq')",
            "91|12;92|14",
        ),
        (
            "INSERT INTO w20.q (n) VALUES (generate_series(41, 42)) \
             RETURNING n, m, nextval('w20.q_m_seq')",
            "41|15|16;42|17|18",
        ),
        ("SELECT nextval('w20.q_m_seq')", "20"),
        (
            "INSERT INTO w20.q (n) VALUES (51), (52) \
             RETURNING n, m + currval('w20.q_m_seq'), lastval()",
            "51|42|21;52|44|22",
        ),
        (
            "INSERT INTO w20.r VALUES (nextval('w20.q_m_seq'), 1), (5, 2) \
             RETURNING k, currval('w20.q_m_seq')",
            "23|23;5|23",
        ),
        (
            "INSERT INTO w20.q (n) VALUES (101), (102) \
             RETURNING n, m, CASE WHEN n > 101 THEN currval('w20.q_m_seq') END",
            "101|24|NULL;102|25|25",
        ),
        ("SELECT nextval('w20.q_m_seq')", "26"),
    ] {
        assert_eq!(rows(&mut w, sql), want, "{sql}");
    }
}

#[test]
fn an_insert_s_rows_are_any_question_postgresql_takes() {
    let mut w = snail("any", &["a1"]);
    run(
        &mut w,
        &[
            "CREATE TABLE a1.t (id integer PRIMARY KEY, s text, v varchar(3), n numeric DEFAULT 7)",
            "CREATE TABLE a1.u (id integer PRIMARY KEY, s text)",
            "INSERT INTO a1.u VALUES (1, 'a'), (2, 'b'), (3, 'c')",
        ],
    );
    for (sql, want) in [
        (
            "INSERT INTO a1.t (id, s) SELECT id, s FROM a1.u UNION ALL SELECT 10, 'ten'",
            "1|a|NULL|7;2|b|NULL|7;3|c|NULL|7;10|ten|NULL|7",
        ),
        (
            "INSERT INTO a1.t (id, s) SELECT id, s FROM a1.u UNION SELECT 1, 'a' UNION SELECT 4, 'd'",
            "1|a|NULL|7;2|b|NULL|7;3|c|NULL|7;4|d|NULL|7",
        ),
        (
            "INSERT INTO a1.t (id, s) SELECT id, s FROM a1.u EXCEPT SELECT 2, 'b'",
            "1|a|NULL|7;3|c|NULL|7",
        ),
        (
            "INSERT INTO a1.t (id, s) SELECT id, s FROM a1.u INTERSECT SELECT 3, 'c'",
            "3|c|NULL|7",
        ),
        (
            "INSERT INTO a1.t (id) SELECT 1 UNION ALL SELECT '2'",
            "1|NULL|NULL|7;2|NULL|NULL|7",
        ),
        (
            "INSERT INTO a1.t (id, v) SELECT 1, 'abc  ' UNION ALL SELECT 2, 'x'",
            "1|NULL|abc|7;2|NULL|x|7",
        ),
        (
            "INSERT INTO a1.t (id, s) SELECT id, s FROM a1.u UNION ALL SELECT 10, 'ten' \
             ORDER BY 1 DESC LIMIT 2",
            "3|c|NULL|7;10|ten|NULL|7",
        ),
        (
            "INSERT INTO a1.t (id, s) WITH w AS (SELECT id + 20 AS id, s FROM a1.u) \
             SELECT id, s FROM w WHERE id > 21",
            "22|b|NULL|7;23|c|NULL|7",
        ),
        (
            "INSERT INTO a1.t (id, s) WITH w AS (SELECT 30 AS id) SELECT id, 'w' FROM w \
             UNION ALL SELECT 31, 'x'",
            "30|w|NULL|7;31|x|NULL|7",
        ),
        (
            "INSERT INTO a1.t (id) WITH w AS (SELECT 40 AS id) VALUES ((SELECT id FROM w))",
            "40|NULL|NULL|7",
        ),
        (
            "INSERT INTO a1.t (id, s) VALUES (1, 'a'), (2, 'b'), (3, 'c') ORDER BY 1 DESC LIMIT 2",
            "2|b|NULL|7;3|c|NULL|7",
        ),
        ("INSERT INTO a1.t (id, s) VALUES (9, 'z') OFFSET 0", "9|z|NULL|7"),
        ("INSERT INTO a1.t (id, s) (SELECT 1, 'p')", "1|p|NULL|7"),
        (
            "INSERT INTO a1.t (id, s) (SELECT 2, 'q') UNION ALL (VALUES (3, 'r'))",
            "2|q|NULL|7;3|r|NULL|7",
        ),
        (
            "INSERT INTO a1.t (id, s) VALUES (4, 's') UNION ALL VALUES (5, 't')",
            "4|s|NULL|7;5|t|NULL|7",
        ),
        (
            "INSERT INTO a1.t (id, s) SELECT 6, 'u' UNION ALL (SELECT 7, 'v' UNION ALL SELECT 8, 'w')",
            "6|u|NULL|7;7|v|NULL|7;8|w|NULL|7",
        ),
        (
            "INSERT INTO a1.t (id, s, n) SELECT 1, NULL, 1.5 UNION ALL SELECT 2, NULL, 2",
            "1|NULL|NULL|1.5;2|NULL|NULL|2",
        ),
    ] {
        run(&mut w, &["DELETE FROM a1.t", sql]);
        assert_eq!(rows(&mut w, "SELECT * FROM a1.t ORDER BY id"), want, "{sql}");
    }
    assert_eq!(
        rows(
            &mut w,
            "INSERT INTO a1.t (id, s) SELECT 60, 'x' UNION ALL SELECT 61, 'y' RETURNING id, n"
        ),
        "60|7;61|7"
    );
    for (sql, code, words) in [
        (
            "INSERT INTO a1.t (id) SELECT '1' UNION ALL SELECT '2'",
            "42804",
            "column \"id\" is of type integer but expression is of type text",
        ),
        (
            "INSERT INTO a1.t (id, n) SELECT 1, NULL UNION ALL SELECT 2, NULL",
            "42804",
            "column \"n\" is of type numeric but expression is of type text",
        ),
        (
            "INSERT INTO a1.t (id) VALUES ('7'), ('8') LIMIT 2",
            "42804",
            "column \"id\" is of type integer but expression is of type text",
        ),
        (
            "INSERT INTO a1.t (id, v) SELECT 1, 'abcd' UNION ALL SELECT 2, 'x'",
            "22001",
            "value too long for type character varying(3)",
        ),
        (
            "INSERT INTO a1.t (id) SELECT 1, 'x' UNION ALL SELECT 2, 'y'",
            "42601",
            "INSERT has more expressions than target columns",
        ),
        (
            "INSERT INTO a1.t (id, s) SELECT 1 UNION ALL SELECT 2",
            "42601",
            "INSERT has more target columns than expressions",
        ),
        (
            "INSERT INTO a1.t (id, s) SELECT 1 UNION ALL SELECT 2, 'y'",
            "42601",
            "each UNION query must have the same number of columns",
        ),
        (
            "INSERT INTO a1.t (id, s) SELECT 1, 'a' INTERSECT SELECT 2",
            "42601",
            "each INTERSECT query must have the same number of columns",
        ),
        (
            "INSERT INTO a1.t (id) WITH w AS (SELECT 41 AS id) VALUES (DEFAULT)",
            "42601",
            "DEFAULT is not allowed in this context",
        ),
        (
            "INSERT INTO a1.t (id, s) VALUES (5, 'a'), (6, DEFAULT) LIMIT 2",
            "42601",
            "DEFAULT is not allowed in this context",
        ),
        (
            "INSERT INTO a1.t (id, s) WITH w AS (DELETE FROM a1.u WHERE id = 3 RETURNING *) \
             SELECT id + 50, s FROM w",
            "0A000",
            "WITH clause containing a data-modifying statement must be at the top level",
        ),
    ] {
        assert_eq!(refused(&mut w, sql), (Some(code), weather::hinted(words)), "{sql}");
    }
    assert_eq!(rows(&mut w, "SELECT count(*) FROM a1.u"), "3");
}

#[test]
fn an_insert_of_a_set_operation_draws_in_18_6_s_order() {
    let mut w = snail("set-draws", &["a2"]);
    run(
        &mut w,
        &[
            "CREATE SEQUENCE a2.q",
            "CREATE TABLE a2.d (id bigint DEFAULT nextval('a2.q'), x bigint)",
        ],
    );
    for (from, sql, want) in [
        (
            "SELECT setval('a2.q', 1, false)",
            "INSERT INTO a2.d (x) SELECT nextval('a2.q') UNION ALL SELECT nextval('a2.q') \
             FROM generate_series(1, 2)",
            "2|1;4|3;6|5",
        ),
        (
            "SELECT setval('a2.q', 100)",
            "INSERT INTO a2.d (x) SELECT nextval('a2.q') UNION SELECT nextval('a2.q')",
            "103|101;104|102",
        ),
        (
            "SELECT setval('a2.q', 200)",
            "INSERT INTO a2.d (x) SELECT nextval('a2.q') UNION ALL SELECT nextval('a2.q') \
             ORDER BY 1 DESC",
            "204|201;203|202",
        ),
        (
            "SELECT setval('a2.q', 300)",
            "INSERT INTO a2.d (x) VALUES (nextval('a2.q')), (nextval('a2.q')) \
             UNION ALL SELECT nextval('a2.q')",
            "302|301;304|303;306|305",
        ),
        (
            "SELECT setval('a2.q', 500)",
            "INSERT INTO a2.d (x) (SELECT nextval('a2.q') FROM generate_series(1, 3) LIMIT 2) \
             UNION ALL SELECT nextval('a2.q')",
            "502|501;504|503;506|505",
        ),
    ] {
        run(&mut w, &["DELETE FROM a2.d", from, sql]);
        assert_eq!(rows(&mut w, "SELECT id, x FROM a2.d ORDER BY x"), want, "{sql}");
    }
    run(&mut w, &["DELETE FROM a2.d", "SELECT setval('a2.q', 400)"]);
    assert_eq!(
        rows(
            &mut w,
            "INSERT INTO a2.d (x) SELECT 1 UNION ALL SELECT 2 RETURNING id, x, nextval('a2.q')"
        ),
        "401|1|402;403|2|404"
    );
}

#[test]
fn a_with_of_questions_around_an_insert_is_read_as_postgresql_reads_it() {
    let mut w = snail("with-around", &["a2"]);
    run(
        &mut w,
        &[
            "CREATE TABLE a2.t (id integer PRIMARY KEY, s text, n numeric DEFAULT 7)",
            "CREATE TABLE a2.u (id integer PRIMARY KEY, s text)",
            "INSERT INTO a2.u VALUES (1, 'a'), (2, 'b'), (3, 'c')",
        ],
    );
    let table = "SELECT * FROM a2.t ORDER BY id";
    for (sql, want) in [
        (
            "WITH h AS (SELECT id + 20 AS id, s FROM a2.u) INSERT INTO a2.t (id, s) SELECT * FROM h",
            "21|a|7;22|b|7;23|c|7",
        ),
        (
            "WITH h AS (SELECT 40 AS id) INSERT INTO a2.t (id) VALUES ((SELECT id FROM h))",
            "40|NULL|7",
        ),
        (
            "WITH RECURSIVE r(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM r WHERE i < 3) \
             INSERT INTO a2.t (id) SELECT i + 60 FROM r",
            "61|NULL|7;62|NULL|7;63|NULL|7",
        ),
        // The question's own WITH reads the one around it.
        (
            "WITH h AS (SELECT 90 AS id) INSERT INTO a2.t (id) \
             WITH g AS (SELECT id + 1 AS id FROM h) SELECT id FROM g",
            "91|NULL|7",
        ),
    ] {
        run(&mut w, &["DELETE FROM a2.t", sql]);
        assert_eq!(rows(&mut w, table), want, "{sql}");
    }
    run(
        &mut w,
        &["WITH h AS (SELECT 91 AS id, 'z' AS s) INSERT INTO a2.t (id, s) SELECT id, s FROM h \
           ON CONFLICT (id) DO UPDATE SET s = excluded.s"],
    );
    assert_eq!(rows(&mut w, table), "91|z|7");
    assert_eq!(
        rows(
            &mut w,
            "WITH h AS (SELECT 50 AS id, 'x' AS s) INSERT INTO a2.t (id, s) SELECT id, s FROM h \
             RETURNING id, n"
        ),
        "50|7"
    );
}

#[test]
fn default_in_parentheses_on_conflict_and_under_a_with_takes_the_column_s_default() {
    let mut w = snail("defaults-placed", &["a4"]);
    run(
        &mut w,
        &[
            "CREATE TABLE a4.d (id integer PRIMARY KEY, m integer DEFAULT 7, n text DEFAULT 'x')",
        ],
    );
    let conflict = "INSERT INTO a4.d VALUES (1, 5, 'z') ON CONFLICT (id) DO UPDATE SET";
    let asked: Vec<(String, &str)> = vec![
        // DEFAULT in parentheses is DEFAULT.
        (
            "INSERT INTO a4.d VALUES (2, (DEFAULT), 'b'), (3, ((DEFAULT)), (DEFAULT)) RETURNING *".into(),
            "2|7|b;3|7|x",
        ),
        ("UPDATE a4.d SET m = (DEFAULT) RETURNING *".into(), "1|7|a"),
        // ON CONFLICT DO UPDATE's DEFAULT takes the column's.
        (format!("{conflict} m = DEFAULT RETURNING *"), "1|7|a"),
        (format!("{conflict} m = 3, n = DEFAULT RETURNING *"), "1|3|x"),
        (format!("{conflict} (m, n) = (DEFAULT, excluded.n) RETURNING *"), "1|7|z"),
        (format!("{conflict} m = (DEFAULT) WHERE a4.d.m = 3 RETURNING *"), ""),
        // A WITH around the INSERT read by its RETURNING, its ON CONFLICT and a VALUES holding
        // DEFAULT; a RECURSIVE WITH beside the question's own, and a name the two share.
        (
            "WITH h AS (SELECT 5 AS a) INSERT INTO a4.d (id) SELECT a FROM h \
             RETURNING id, (SELECT count(*) FROM h)"
                .into(),
            "5|1",
        ),
        (
            "WITH h AS (SELECT 13 AS a) INSERT INTO a4.d (id, n) SELECT a, 'r' FROM h \
             RETURNING id, m, (SELECT a + 1 FROM h)"
                .into(),
            "13|7|14",
        ),
        (
            "WITH h AS (SELECT 1 AS a, 42 AS b) INSERT INTO a4.d (id) VALUES (1) \
             ON CONFLICT (id) DO UPDATE SET m = (SELECT b FROM h) RETURNING *"
                .into(),
            "1|42|a",
        ),
        (
            "WITH h AS (SELECT 1 AS a) INSERT INTO a4.d VALUES (1, 2, 'z') ON CONFLICT (id) \
             DO UPDATE SET n = (SELECT a::text FROM h) WHERE a4.d.m < (SELECT a + 5 FROM h) RETURNING *"
                .into(),
            "1|1|1",
        ),
        ("WITH h AS (SELECT 1) INSERT INTO a4.d VALUES (9, DEFAULT, DEFAULT) RETURNING *".into(), "9|7|x"),
        (
            "WITH h AS (SELECT 1) INSERT INTO a4.d VALUES (10, DEFAULT, 'y'), (11, 3, DEFAULT) RETURNING *"
                .into(),
            "10|7|y;11|3|x",
        ),
        (
            "WITH h AS (SELECT 12 AS a) INSERT INTO a4.d VALUES ((SELECT a FROM h), DEFAULT, 'q') RETURNING *"
                .into(),
            "12|7|q",
        ),
        (
            "WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r WHERE n < 3) \
             INSERT INTO a4.d (id) WITH s AS (SELECT n + 20 AS n FROM r) SELECT n FROM s RETURNING id"
                .into(),
            "21;22;23",
        ),
        (
            "WITH h AS (SELECT 31 AS a) INSERT INTO a4.d (id) WITH h AS (SELECT 32 AS a) SELECT a FROM h \
             RETURNING id"
                .into(),
            "32",
        ),
        (
            "WITH RECURSIVE r(n) AS (SELECT 40 UNION ALL SELECT n + 1 FROM r WHERE n < 42) \
             INSERT INTO a4.d (id) WITH RECURSIVE s(n) AS (SELECT n FROM r UNION ALL \
             SELECT n + 10 FROM s WHERE n < 45) SELECT n FROM s RETURNING id"
                .into(),
            "40;41;42;50;51;52",
        ),
    ];
    for (sql, want) in &asked {
        run(&mut w, &["DELETE FROM a4.d", "INSERT INTO a4.d VALUES (1, 1, 'a')", "BEGIN"]);
        assert_eq!(rows(&mut w, sql), *want, "{sql}");
        run(&mut w, &["ROLLBACK"]);
    }
    // DEFAULT inside an expression is refused, as 18.6 refuses it.
    let e = w
        .execute("INSERT INTO a4.d VALUES (4, (DEFAULT) + 1, 'c')")
        .err()
        .expect("refused");
    assert_eq!(
        (e.sqlstate(), e.to_string()),
        (Some("42601"), "DEFAULT is not allowed in this context".to_string())
    );
}

#[test]
fn an_insert_s_question_reads_a_star_over_its_own_with_as_postgresql_reads_it() {
    let mut w = snail("star-over-with", &["a3"]);
    run(
        &mut w,
        &[
            "CREATE TABLE a3.t (id integer PRIMARY KEY, s text)",
            "CREATE TABLE a3.u (id integer PRIMARY KEY, s text)",
            "INSERT INTO a3.u VALUES (1, 'a'), (2, 'b')",
            "INSERT INTO a3.t (id, s) WITH h AS (SELECT id + 30, s FROM a3.u) SELECT * FROM h",
            "INSERT INTO a3.t WITH RECURSIVE r(i, s) AS (SELECT 1, 'x' UNION ALL \
             SELECT i + 1, 'y' FROM r WHERE i < 3) SELECT * FROM r",
            "INSERT INTO a3.t WITH h AS (SELECT 50) SELECT h.*, 'z' FROM h",
        ],
    );
    assert_eq!(
        rows(&mut w, "SELECT * FROM a3.t ORDER BY id"),
        "1|x;2|y;3|y;31|a;32|b;50|z"
    );
    let wide = "INSERT INTO a3.t (id) WITH h AS (SELECT 41 AS a, 'q' AS b) SELECT * FROM h";
    assert_eq!(
        refused(&mut w, wide),
        (
            Some("42601"),
            "INSERT has more expressions than target columns".to_string()
        )
    );
}

// Each answered as PostgreSQL 18.6 did on 28818 (2026-11-19), R144: OVERRIDING SYSTEM VALUE gives a
// GENERATED ALWAYS identity column its value and changes nothing else; OVERRIDING USER VALUE leaves
// every identity column's value given out, each taking its DEFAULT.
#[test]
fn overriding_system_value_and_user_value_are_read_as_postgresql_reads_them() {
    let mut w = snail("overriding", &[]);
    run(
        &mut w,
        &[
            "CREATE TABLE ov (id integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY, x integer)",
            "CREATE TABLE od (id integer GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, x integer)",
            "INSERT INTO s.base (id) OVERRIDING SYSTEM VALUE VALUES (7)",
            "INSERT INTO ov (id, x) OVERRIDING SYSTEM VALUE VALUES (5, 1)",
            "INSERT INTO ov (id, x) OVERRIDING USER VALUE VALUES (50, 2)",
            "INSERT INTO ov (x, id) OVERRIDING USER VALUE SELECT 3, 70",
            "INSERT INTO od (id, x) OVERRIDING USER VALUE VALUES (50, 2), (60, 3)",
            "INSERT INTO od OVERRIDING USER VALUE SELECT 70, 4",
            "INSERT INTO od (id, x) OVERRIDING SYSTEM VALUE VALUES (9, 5)",
        ],
    );
    assert_eq!(rows(&mut w, "SELECT id FROM s.base"), "7");
    assert_eq!(rows(&mut w, "SELECT id, x FROM ov ORDER BY x"), "5|1;1|2;2|3");
    assert_eq!(rows(&mut w, "SELECT id, x FROM od ORDER BY x"), "1|2;2|3;3|4;9|5");
    assert!(refused(&mut w, "INSERT INTO ov (id, x) VALUES (6, 6)")
        .1
        .starts_with("cannot insert a non-DEFAULT value into column \"id\""));
}

// Each answered as PostgreSQL 18.6 did on 28818 (2026-11-20): under OVERRIDING USER VALUE the
// question is read as written and each identity column given its DEFAULT at the fill, one row's
// value read for its type alone, each of several rows' computed in its place, a question's made
// only where it may draw; the DEFAULT drawn in the table's order for one row, after the list's for
// several, after the question's.
#[test]
fn overriding_user_value_gives_each_identity_column_its_default_at_the_fill() {
    let mut w = snail("overriding-fill", &[]);
    run(
        &mut w,
        &[
            "CREATE TABLE ov (id integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY, x integer)",
            "CREATE TABLE od (id integer GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, x integer)",
            "CREATE SEQUENCE q5",
        ],
    );
    let user = |rest: &str| format!("INSERT INTO {rest} RETURNING id, x");
    for (st, want) in [
        ("ov (id, x) OVERRIDING USER VALUE VALUES (1/0, 1)", "1|1"),
        ("ov (id, x) OVERRIDING USER VALUE VALUES (50, 2), (60, 3)", "2|2;3|3"),
        ("ov (id, x) OVERRIDING USER VALUE SELECT 1/0, 4", "4|4"),
        ("ov (id, x) OVERRIDING USER VALUE SELECT n/0, n FROM generate_series(5, 6) n", "5|5;6|6"),
        ("od (x, id) OVERRIDING USER VALUE VALUES (nextval('od_id_seq'), 70)", "1|2"),
        (
            "od (x, id) OVERRIDING USER VALUE VALUES (nextval('od_id_seq'), 70), \
             (nextval('od_id_seq'), 80)",
            "4|3;6|5",
        ),
        ("od (id, x) OVERRIDING USER VALUE VALUES (nextval('q5'), 1)", "7|1"),
    ] {
        assert_eq!(rows(&mut w, &user(st)), want, "{st}");
    }
    assert_eq!(rows(&mut w, "SELECT last_value FROM q5"), "1");
    let two = "od (id, x) OVERRIDING USER VALUE VALUES (nextval('q5'), 1), (nextval('q5'), 2)";
    assert_eq!(rows(&mut w, &user(two)), "8|1;9|2");
    assert_eq!(rows(&mut w, "SELECT last_value FROM q5"), "2");
    let asked = "od (id, x) OVERRIDING USER VALUE SELECT nextval('q5'), 3";
    assert_eq!(rows(&mut w, &user(asked)), "10|3");
    assert_eq!(rows(&mut w, "SELECT last_value FROM q5"), "3");
    for st in [
        "ov (id, x) OVERRIDING USER VALUE VALUES (1/0, 2), (3, 3)",
        "od (id, x) OVERRIDING USER VALUE VALUES ('a', 12)",
        "od (id, x) OVERRIDING USER VALUE SELECT 'a', 13",
    ] {
        let words = refused(&mut w, &user(st)).1;
        assert!(
            words.starts_with("division by zero")
                || words.starts_with("invalid input syntax for type integer: \"a\""),
            "{st}: {words}"
        );
    }
    // EXPLAIN reads the INSERT as it reads it without the clause.
    let explained = |w: &mut Snails, clause: &str| {
        rows(w, &format!("EXPLAIN (COSTS OFF) INSERT INTO od (id, x) {clause}VALUES (50, 2)"))
    };
    assert_eq!(explained(&mut w, "OVERRIDING USER VALUE "), explained(&mut w, ""));
}

/// A snail of a schema of its own for the WITH queries a drawing INSERT holds: `fo.d` holding one
/// row, `fo.e` and `fo.c` with their CHECKs, the sequence `fo.q`.
fn holding(name: &str) -> Snail {
    let path = tmp(&format!("inserts-{name}.snail"));
    let ddl = "CREATE SCHEMA fo;
         CREATE SEQUENCE fo.q;
         CREATE TABLE fo.d (id integer PRIMARY KEY, m integer DEFAULT 7, n text DEFAULT 'x');
         CREATE TABLE fo.e (b bigint, k integer CHECK (k > 0));
         CREATE TABLE fo.c (id bigint DEFAULT nextval('fo.q') PRIMARY KEY, b bigint, k integer CHECK (k > 0));";
    write(&path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    run(&mut w, &["INSERT INTO fo.d VALUES (1, 1, 'a')"]);
    w
}

/// A statement's answer in a transaction rolled back, the sequence set back before it, and the
/// sequence's next value after it; or its refusal, its SQLSTATE and its words.
fn drawn_back(w: &mut Snail, sql: &str) -> (Result<String, (Option<&'static str>, String)>, String) {
    run(w, &["SELECT setval('fo.q', 1, false)", "BEGIN"]);
    let got = match w.execute(sql) {
        Ok(done) => Ok(done
            .answer
            .map(|b| {
                w.text_of(&b)
                    .unwrap()
                    .into_iter()
                    .map(|r| {
                        r.into_iter()
                            .map(|v| v.unwrap_or_else(|| "NULL".into()))
                            .collect::<Vec<_>>()
                            .join("|")
                    })
                    .collect::<Vec<_>>()
                    .join(";")
            })
            .unwrap_or_default()),
        Err(e) => Err((e.sqlstate(), e.to_string())),
    };
    run(w, &["ROLLBACK"]);
    (got, rows(w, "SELECT nextval('fo.q')"))
}

/// A CHECK's refusal of `fo.e`'s row, in 18.6's words.
fn check_e(failing: &str) -> Result<String, (Option<&'static str>, String)> {
    Err((
        Some("23514"),
        format!(
            "new row for relation \"e\" violates check constraint \"e_k_check\"\nDETAIL:  Failing row \
             contains ({failing})."
        ),
    ))
}

// A WITH query that draws, read by several parts of an INSERT (its question, RETURNING, ON
// CONFLICT), is one step the statement holds: its rows made as the first reader reaches them, each
// reader its own place in them, as 18.6's CTE scans share one store. Past a room of 8 KiB its rows
// are written once and read back by each reader that reaches them.
#[test]
fn a_drawing_with_read_by_several_parts_of_an_insert_is_one_step_the_statement_holds() {
    let mut w = holding("held-with");
    const H1: &str = "WITH h AS (SELECT nextval('fo.q') AS a)";
    const H2: &str = "WITH h AS (SELECT nextval('fo.q') AS a FROM generate_series(1, 2))";
    const H3: &str = "WITH h AS (SELECT nextval('fo.q') AS a FROM generate_series(1, 3))";
    for (sql, want, next) in [
        (format!("{H1} INSERT INTO fo.d (id) SELECT a + 10 FROM h RETURNING id, (SELECT a FROM h)"), "11|1", "2"),
        (
            format!(
                "{H1} INSERT INTO fo.d (id, m) VALUES (20, DEFAULT) \
                 RETURNING id, (SELECT a FROM h), (SELECT a + 1 FROM h)"
            ),
            "20|1|2",
            "2",
        ),
        (
            format!("{H2} INSERT INTO fo.d (id) SELECT a + 10 FROM h RETURNING id, (SELECT max(a) FROM h)"),
            "11|2;12|2",
            "3",
        ),
        (
            format!(
                "{H2} INSERT INTO fo.d (id, m) SELECT a + 10, nextval('fo.q') FROM h \
                 RETURNING id, m, (SELECT max(a) FROM h)"
            ),
            "11|2|3;13|4|3",
            "5",
        ),
        (
            format!(
                "{H1} INSERT INTO fo.d (id) VALUES (1) ON CONFLICT (id) DO UPDATE SET m = (SELECT a FROM h) \
                 RETURNING id, m, (SELECT a FROM h)"
            ),
            "1|1|1",
            "2",
        ),
        (
            format!(
                "{H1} INSERT INTO fo.d (id) VALUES (1) ON CONFLICT (id) DO UPDATE SET m = (SELECT a + 100 FROM h) \
                 RETURNING id, m, n, (SELECT a FROM h)"
            ),
            "1|101|a|1",
            "2",
        ),
        (
            format!("{H1} INSERT INTO fo.d (id, m) SELECT 30, nextval('fo.q') RETURNING id, m, (SELECT a FROM h)"),
            "30|1|2",
            "3",
        ),
        (
            format!(
                "{H1} INSERT INTO fo.d (id, m) SELECT g, nextval('fo.q') FROM generate_series(31, 32) g \
                 RETURNING id, m, (SELECT a FROM h)"
            ),
            "31|1|2;32|3|2",
            "4",
        ),
        (format!("{H1} INSERT INTO fo.d (id) VALUES (40), (41) RETURNING id, (SELECT a FROM h)"), "40|1;41|1", "2"),
        (
            format!("{H3} INSERT INTO fo.d (id, m) SELECT a + 10, (SELECT min(a) FROM h) FROM h RETURNING id, m"),
            "11|1;12|1;13|1",
            "4",
        ),
        (
            format!("{H3} INSERT INTO fo.d (id) SELECT a + 10 FROM h WHERE a > 1 RETURNING id, (SELECT count(*) FROM h)"),
            "12|3;13|3",
            "4",
        ),
        (
            format!("{H3} INSERT INTO fo.d (id) SELECT a + 10 FROM h LIMIT 1 RETURNING id, (SELECT max(a) FROM h)"),
            "11|3",
            "4",
        ),
        (
            format!("{H2} INSERT INTO fo.d (id) SELECT a + 10 FROM h RETURNING id, (SELECT a FROM h LIMIT 1)"),
            "11|1;12|1",
            "3",
        ),
    ] {
        assert_eq!(drawn_back(&mut w, &sql), (Ok(want.to_string()), next.to_string()), "{sql}");
    }
    // Past a room of 8 KiB: the step's rows past it written once, read back by each reader.
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("inserts-held-with");
    let _ = std::fs::create_dir_all(&dir);
    w.size_rounds(warren_snail::room::Sizes::of(8_192).in_dir(&dir));
    const BIG: &str = "WITH h AS (SELECT nextval('fo.q') AS a, g FROM generate_series(1, 1000) g)";
    let sql = format!(
        "{BIG} INSERT INTO fo.d (id) VALUES (1000) RETURNING id, (SELECT count(*) FROM h), \
         (SELECT sum(a) FROM h)"
    );
    assert_eq!(drawn_back(&mut w, &sql), (Ok("1000|1000|500500".into()), "1001".into()), "{sql}");
    run(&mut w, &["SELECT setval('fo.q', 1, false)", "BEGIN"]);
    w.execute(&sql).unwrap();
    let (written, read) = w.spilled();
    run(&mut w, &["ROLLBACK"]);
    assert!(written > 0, "{written} {read}");
    assert!(read >= written && read <= 2 * written + 2, "{written} {read}");
    let sql = format!(
        "{BIG} INSERT INTO fo.d (id, m) SELECT g + 100, a FROM h WHERE g % 400 = 0 \
         RETURNING id, m, (SELECT max(a) FROM h)"
    );
    assert_eq!(
        drawn_back(&mut w, &sql),
        (Ok("500|400|1000;900|800|1000".into()), "1001".into()),
        "{sql}"
    );
}

// A recursion an INSERT that draws reads is pulled a row at a time, each run of its recursive term
// made in the INSERT's turn, so a row refused stops its draws where 18.6's recursive union, handing
// each row up as it is made, stops them.
#[test]
fn a_recursion_a_drawing_insert_reads_is_pulled_a_row_at_a_time() {
    let mut w = holding("recursion-pulled");
    const R1: &str = "WITH RECURSIVE r(b, k) AS (SELECT nextval('fo.q'), 1 UNION ALL \
                      SELECT nextval('fo.q'), k - 1 FROM r WHERE k > -3)";
    const R3: &str = "WITH RECURSIVE r(b, k) AS (SELECT nextval('fo.q'), 3 UNION ALL \
                      SELECT nextval('fo.q'), k - 1 FROM r WHERE k > 1)";
    for (sql, want, next) in [
        (format!("INSERT INTO fo.e {R1} SELECT * FROM r"), check_e("2, 0"), "3"),
        (format!("INSERT INTO fo.e {R1} SELECT * FROM r ORDER BY k"), check_e("5, -3"), "6"),
        (
            "INSERT INTO fo.e WITH RECURSIVE r(b, k) AS (VALUES (nextval('fo.q'), 2), (nextval('fo.q'), 3) \
             UNION ALL SELECT nextval('fo.q'), k - 1 FROM r WHERE k > -3) SELECT * FROM r"
                .to_string(),
            check_e("5, 0"),
            "6",
        ),
        (format!("INSERT INTO fo.e {R1} SELECT b, k FROM r WHERE k > -1"), check_e("2, 0"), "3"),
        (format!("{R1} INSERT INTO fo.e SELECT * FROM r"), check_e("2, 0"), "3"),
        (format!("{R1} INSERT INTO fo.e SELECT b, k FROM r RETURNING b, k, nextval('fo.q')"), check_e("3, 0"), "4"),
        (format!("{R3} INSERT INTO fo.e SELECT b, k FROM r RETURNING b, k, nextval('fo.q')"), Ok("1|3|2;3|2|4;5|1|6".into()), "7"),
        (format!("INSERT INTO fo.e {R3} SELECT * FROM r RETURNING b, k"), Ok("1|3;2|2;3|1".into()), "4"),
    ] {
        assert_eq!(drawn_back(&mut w, &sql), (want, next.to_string()), "{sql}");
    }
}
