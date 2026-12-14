//! CREATE STATISTICS as a catalog object: made on a table's columns and expressions, printed,
//! renamed, given a target, commented, dropped with its table or a column it names, and refused
//! where 18.6 refuses it. What ANALYZE gathers for it is a running server's.
//! Every expected row, notice and code was given by 18.6 after the same statements.
#![cfg(feature = "standalone")]

mod weather;

use warren_snail::catalog::Catalog;
use warren_snail::read::Snail;
use weather::tmp;

/// A snail of release 18 written from a DDL, holding no rows.
fn written(name: &str, ddl: &str) -> std::path::PathBuf {
    let path = tmp(&format!("statistics-{name}.snail"));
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
     CREATE TABLE s.t (id int PRIMARY KEY, a text, n int, b int, p point); \
     CREATE TABLE s.u (x int, y int); \
     CREATE VIEW s.v AS SELECT id, a FROM s.t;";

const DEFS: &str = "SELECT stxname, stxkeys, stxkind, pg_get_statisticsobjdef(oid) \
     FROM pg_statistic_ext ORDER BY stxname";

#[test]
fn a_statistics_object_is_made_printed_renamed_and_dropped_as_18_6_makes_it() {
    let path = written("made", DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    for sql in [
        "CREATE STATISTICS s.st1 ON a, n FROM s.t",
        "CREATE STATISTICS s.st2 (ndistinct, dependencies) ON n, b FROM s.t",
        "CREATE STATISTICS s.st3 ON (n + b), a FROM s.t",
        "CREATE STATISTICS s.st4 ON (n * 2) FROM s.t",
        "CREATE STATISTICS s.e7 ON (a), (n) FROM s.t",
        "CREATE STATISTICS s.e8 ON lower(a), n FROM s.t",
        "CREATE STATISTICS ON (n * 2), (b + 1) FROM s.t",
        "CREATE STATISTICS ON y, x FROM s.u",
    ] {
        rows(&mut w, sql);
    }
    assert_eq!(
        noticed(&mut w, "CREATE STATISTICS IF NOT EXISTS s.st1 ON a, n FROM s.t"),
        ["NOTICE:  statistics object \"st1\" already exists, skipping"]
    );
    assert_eq!(
        rows(&mut w, DEFS),
        [
            "e7|2 3|{d,f,m}|CREATE STATISTICS s.e7 ON a, n FROM s.t",
            "e8|3|{d,f,m,e}|CREATE STATISTICS s.e8 ON n, lower(a) FROM s.t",
            "st1|2 3|{d,f,m}|CREATE STATISTICS s.st1 ON a, n FROM s.t",
            "st2|3 4|{d,f}|CREATE STATISTICS s.st2 (ndistinct, dependencies) ON n, b FROM s.t",
            "st3|2|{d,f,m,e}|CREATE STATISTICS s.st3 ON a, (n + b) FROM s.t",
            "st4||{e}|CREATE STATISTICS s.st4 ON (n * 2) FROM s.t",
            "t_expr_expr_stat||{d,f,m,e}|CREATE STATISTICS s.t_expr_expr_stat ON (n * 2), (b + 1) FROM s.t",
            "u_y_x_stat|1 2|{d,f,m}|CREATE STATISTICS s.u_y_x_stat ON x, y FROM s.u",
        ]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT stxname, pg_get_statisticsobjdef_columns(oid), \
             stxnamespace::regnamespace, stxrelid::regclass FROM pg_statistic_ext \
             WHERE stxname IN ('st2', 'st3') ORDER BY stxname"
        ),
        ["st2|n, b|s|s.t", "st3|a, (n + b)|s|s.t"]
    );
    rows(&mut w, "ALTER STATISTICS s.st1 RENAME TO st1b");
    rows(&mut w, "ALTER STATISTICS s.st1b SET STATISTICS 500");
    assert_eq!(
        noticed(&mut w, "ALTER STATISTICS s.st2 SET STATISTICS 20000"),
        ["WARNING:  lowering statistics target to 10000"]
    );
    rows(&mut w, "ALTER STATISTICS s.st1b SET STATISTICS DEFAULT");
    rows(&mut w, "COMMENT ON STATISTICS s.st2 IS 'two'");
    assert_eq!(
        rows(
            &mut w,
            "SELECT obj_description(oid, 'pg_statistic_ext') FROM pg_statistic_ext WHERE stxname = 'st2'"
        ),
        ["two"]
    );
    rows(&mut w, "ALTER TABLE s.t RENAME COLUMN n TO nn");
    rows(&mut w, "ALTER TABLE s.u RENAME TO w");
    assert_eq!(
        rows(
            &mut w,
            "SELECT stxname, coalesce(stxstattarget::text, 'NULL'), pg_get_statisticsobjdef(oid) \
             FROM pg_statistic_ext WHERE stxname IN ('st1b', 'st2', 'st3', 'st4', 'u_y_x_stat') \
             ORDER BY stxname"
        ),
        [
            "st1b|NULL|CREATE STATISTICS s.st1b ON a, nn FROM s.t",
            "st2|10000|CREATE STATISTICS s.st2 (ndistinct, dependencies) ON nn, b FROM s.t",
            "st3|NULL|CREATE STATISTICS s.st3 ON a, (nn + b) FROM s.t",
            "st4|NULL|CREATE STATISTICS s.st4 ON (nn * 2) FROM s.t",
            "u_y_x_stat|NULL|CREATE STATISTICS s.u_y_x_stat ON x, y FROM s.w",
        ]
    );
    // A column a statistics object names, dropped, takes it; and a table, dropped, its own.
    rows(&mut w, "ALTER TABLE s.t DROP COLUMN b");
    rows(&mut w, "DROP STATISTICS s.st1b");
    assert_eq!(
        noticed(&mut w, "DROP STATISTICS IF EXISTS s.e7, s.nope"),
        ["NOTICE:  statistics object \"s.nope\" does not exist, skipping"]
    );
    rows(&mut w, "DROP TABLE s.w");
    assert_eq!(
        rows(&mut w, "SELECT stxname FROM pg_statistic_ext ORDER BY stxname"),
        ["e8", "st4"]
    );
    drop(w);
    // Kept in the file, and read again as it was left.
    let mut w = Snail::open_writing(&path).unwrap();
    assert_eq!(
        rows(&mut w, "SELECT pg_get_statisticsobjdef(oid) FROM pg_statistic_ext ORDER BY stxname"),
        [
            "CREATE STATISTICS s.e8 ON nn, lower(a) FROM s.t",
            "CREATE STATISTICS s.st4 ON (nn * 2) FROM s.t",
        ]
    );
}

#[test]
fn a_statistics_object_is_refused_as_18_6_refuses_it() {
    let path = written("refused", DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "CREATE STATISTICS s.st1 ON a, n FROM s.t");
    for (sql, code, words) in [
        ("CREATE STATISTICS s.st1 ON a, n FROM s.t", "42710", "statistics object \"st1\" already exists"),
        ("CREATE STATISTICS s.bad ON a FROM s.t", "42P17", "extended statistics require at least 2 columns"),
        ("CREATE STATISTICS s.bad (foo) ON a, n FROM s.t", "42601", "unrecognized statistics kind \"foo\""),
        ("CREATE STATISTICS s.bad ON a, a FROM s.t", "42701", "duplicate column name in statistics definition"),
        ("CREATE STATISTICS s.bad ON a, zz FROM s.t", "42703", "column \"zz\" does not exist"),
        (
            "CREATE STATISTICS s.bad (mcv) ON (n * 2) FROM s.t",
            "0A000",
            "when building statistics on a single expression, statistics kinds may not be specified",
        ),
        ("CREATE STATISTICS s.bad ON (n + 1), (n + 1) FROM s.t", "42701", "duplicate expression in statistics definition"),
        (
            "CREATE STATISTICS s.bad ON a, n FROM s.v",
            "42809",
            "cannot define statistics for relation \"v\"\nDETAIL:  This operation is not supported for views.",
        ),
        (
            "CREATE STATISTICS s.bad ON a, p FROM s.t",
            "0A000",
            "column \"p\" cannot be used in statistics because its type point has no default btree operator class",
        ),
        ("CREATE STATISTICS s.bad ON a, ctid FROM s.t", "0A000", "statistics creation on system columns is not supported"),
        ("CREATE STATISTICS s.bad ON a, n FROM s.t, s.u", "0A000", "only a single relation is allowed in CREATE STATISTICS"),
        ("ALTER STATISTICS s.st1 RENAME TO st1", "42710", "statistics object \"st1\" already exists in schema \"s\""),
        ("ALTER STATISTICS s.nope RENAME TO z", "42704", "statistics object \"s.nope\" does not exist"),
        ("ALTER STATISTICS s.st1 SET STATISTICS -2", "22023", "statistics target -2 is too low"),
        ("COMMENT ON STATISTICS s.nope IS 'x'", "42704", "statistics object \"s.nope\" does not exist"),
        ("DROP STATISTICS s.st1, s.nope", "42704", "statistics object \"s.nope\" does not exist"),
    ] {
        assert_eq!(refused(&mut w, sql), (Some(code), words.to_string()), "{sql}");
    }
    assert_eq!(
        noticed(&mut w, "ALTER STATISTICS IF EXISTS s.nope SET STATISTICS 5"),
        ["NOTICE:  statistics object \"s.nope\" does not exist, skipping"]
    );
    // Another snail's table, or a statistics object in another snail's schema, refused by name.
    for sql in [
        "CREATE STATISTICS s.bad ON a, b FROM other.t",
        "CREATE STATISTICS other.bad ON a, n FROM s.t",
        "ALTER STATISTICS s.st1 SET SCHEMA other",
    ] {
        let (code, words) = refused(&mut w, sql);
        assert_eq!(code, None, "{sql}");
        assert!(words.contains("a snail"), "{sql}: {words}");
    }
    assert_eq!(rows(&mut w, "SELECT count(*) FROM pg_statistic_ext"), ["1"]);
}
