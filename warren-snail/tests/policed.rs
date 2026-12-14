//! A table's row-level security policies acting as 18.6 acts them for the table's owner, which a
//! snail session is: under ENABLE and FORCE ROW LEVEL SECURITY, PUBLIC's policies, USING over the
//! rows read, WITH CHECK over the rows written, permissive and restrictive joined, and
//! `row_security = off` refused where a policy would act. Every expected row and refusal was given
//! by 18.6 after the same statements, asked as the tables' owner, not a superuser.
#![cfg(feature = "standalone")]

mod weather;

use warren_snail::catalog::Catalog;
use warren_snail::read::Snail;
use weather::tmp;

const DDL: &str = "CREATE SCHEMA s; \
     CREATE TABLE s.t (id int PRIMARY KEY, a text, b text, v tsvector, n numeric); \
     CREATE TABLE s.u (id int PRIMARY KEY, c regconfig, body text, v tsvector); \
     CREATE TABLE s.k (id int PRIMARY KEY, a text, v tsvector NOT NULL); \
     CREATE TABLE s.p (id int PRIMARY KEY); \
     CREATE TABLE s.f (id int PRIMARY KEY, pid int REFERENCES s.p (id) ON DELETE CASCADE \
       ON UPDATE CASCADE, x int);";

const ROWS: &[&str] = &[
    "SET search_path = s, public",
    "INSERT INTO s.t VALUES (1, 'a cat', 'the dogs', NULL, 1.0), (2, 'b', NULL, NULL, 2)",
    "INSERT INTO s.u VALUES (1, 'english', 'Running fast', NULL)",
    "INSERT INTO s.p VALUES (1), (2)",
    "INSERT INTO s.f VALUES (1, 1, 0), (2, 2, 0)",
];

/// A session on a snail of release 18 written from the DDL, holding the rows.
fn session(name: &str) -> Snail {
    let path = tmp(&format!("policed-{name}.snail"));
    let catalog = Catalog::parse(DDL).unwrap_or_else(|e| panic!("{e}"));
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for r in ROWS {
        w.execute(r).unwrap_or_else(|e| panic!("{r}: {e}"));
    }
    w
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

/// A statement's answer: none for one that answers no rows.
fn rows(w: &mut Snail, sql: &str) -> Vec<String> {
    let done = w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    done.answer.map(|b| joined(&*w, &b)).unwrap_or_default()
}

/// A statement's refusal: its SQLSTATE and its words.
fn refused(w: &mut Snail, sql: &str) -> (Option<&'static str>, String) {
    let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
    (e.sqlstate(), e.to_string())
}

fn said(code: &'static str, words: &str) -> (Option<&'static str>, String) {
    (Some(code), words.to_string())
}

#[test]
fn a_tables_policies_keep_the_rows_it_reads_as_18_6_keeps_them_for_its_owner() {
    let mut w = session("read");
    rows(&mut w, "ALTER TABLE t ENABLE ROW LEVEL SECURITY");
    rows(&mut w, "CREATE POLICY p1 ON t USING (id = 1)");
    assert_eq!(rows(&mut w, "SELECT id FROM t ORDER BY id"), ["1", "2"]);
    rows(&mut w, "ALTER TABLE t FORCE ROW LEVEL SECURITY");
    assert_eq!(rows(&mut w, "SELECT id FROM t ORDER BY id"), ["1"]);
    assert_eq!(rows(&mut w, "SELECT count(*) FROM t x JOIN t y ON true"), ["1"]);
    assert_eq!(rows(&mut w, "SELECT (SELECT count(*) FROM t)"), ["1"]);
    rows(&mut w, "CREATE POLICY p2 ON t USING (id = 2)");
    assert_eq!(rows(&mut w, "SELECT id FROM t ORDER BY id"), ["1", "2"]);
    rows(&mut w, "CREATE POLICY r1 ON t AS RESTRICTIVE USING (a <> 'b')");
    assert_eq!(rows(&mut w, "SELECT id FROM t ORDER BY id"), ["1"]);
    rows(&mut w, "DROP POLICY p1 ON t");
    rows(&mut w, "DROP POLICY p2 ON t");
    assert!(rows(&mut w, "SELECT id FROM t ORDER BY id").is_empty());
    rows(&mut w, "SET row_security = off");
    assert_eq!(
        refused(&mut w, "SELECT id FROM t ORDER BY id"),
        said("42501", "query would be affected by row-level security policy for table \"t\"")
    );
    assert_eq!(rows(&mut w, "SELECT id FROM p ORDER BY id"), ["1", "2"]);
    rows(&mut w, "SET row_security = on");
    // A policy reading another table; a view; a key's check reads past the policies.
    rows(&mut w, "DROP POLICY r1 ON t");
    rows(&mut w, "ALTER TABLE t DISABLE ROW LEVEL SECURITY");
    rows(&mut w, "ALTER TABLE p ENABLE ROW LEVEL SECURITY");
    rows(&mut w, "ALTER TABLE p FORCE ROW LEVEL SECURITY");
    rows(&mut w, "CREATE POLICY pp ON p USING (id IN (SELECT id FROM s.t WHERE a = 'b'))");
    assert_eq!(rows(&mut w, "SELECT id FROM p"), ["2"]);
    rows(&mut w, "CREATE VIEW pv AS SELECT id FROM p");
    assert_eq!(rows(&mut w, "SELECT id FROM pv"), ["2"]);
    rows(&mut w, "INSERT INTO f VALUES (3, 1, 0)");
    assert_eq!(w.execute("DELETE FROM p WHERE id = 1").unwrap().rows, 0);
    rows(&mut w, "ALTER TABLE t ENABLE ROW LEVEL SECURITY");
    rows(&mut w, "ALTER TABLE t FORCE ROW LEVEL SECURITY");
    rows(&mut w, "CREATE POLICY rec ON t USING (id IN (SELECT id FROM s.t))");
    assert_eq!(
        refused(&mut w, "SELECT id FROM t"),
        said("42P17", "infinite recursion detected in policy for relation \"t\"")
    );
}

#[test]
fn a_tables_policies_hold_its_writes_as_18_6_holds_them_for_its_owner() {
    let mut w = session("write");
    rows(&mut w, "ALTER TABLE t ENABLE ROW LEVEL SECURITY");
    rows(&mut w, "ALTER TABLE t FORCE ROW LEVEL SECURITY");
    // No policy: no row, and no row written.
    assert!(rows(&mut w, "SELECT id FROM t").is_empty());
    let violates = said("42501", "new row violates row-level security policy for table \"t\"");
    assert_eq!(refused(&mut w, "INSERT INTO t (id) VALUES (3)"), violates);
    assert_eq!(w.execute("UPDATE t SET a = 'z'").unwrap().rows, 0);
    assert_eq!(w.execute("DELETE FROM t").unwrap().rows, 0);
    rows(&mut w, "CREATE POLICY ps ON t FOR SELECT USING (true)");
    rows(&mut w, "CREATE POLICY pi ON t FOR INSERT WITH CHECK (id < 10)");
    rows(&mut w, "CREATE POLICY pu ON t FOR UPDATE USING (id = 1) WITH CHECK (a <> 'bad')");
    rows(&mut w, "CREATE POLICY pd ON t FOR DELETE USING (id = 2)");
    rows(&mut w, "INSERT INTO t (id, a) VALUES (5, 'five')");
    assert_eq!(refused(&mut w, "INSERT INTO t (id, a) VALUES (50, 'fifty')"), violates);
    assert_eq!(w.execute("UPDATE t SET a = 'u'").unwrap().rows, 1);
    assert_eq!(refused(&mut w, "UPDATE t SET a = 'bad' WHERE id = 1"), violates);
    assert_eq!(w.execute("UPDATE t SET a = 'u2' WHERE id = 2").unwrap().rows, 0);
    assert_eq!(w.execute("DELETE FROM t").unwrap().rows, 1);
    assert_eq!(rows(&mut w, "SELECT id, a FROM t ORDER BY id"), ["1|u", "5|five"]);
    assert_eq!(rows(&mut w, "INSERT INTO t (id, a) VALUES (6, 'six') RETURNING id"), ["6"]);
    // A SELECT policy narrows an UPDATE or a DELETE that reads the table's columns.
    for p in ["ps", "pi", "pu", "pd"] {
        rows(&mut w, &format!("DROP POLICY {p} ON t"));
    }
    rows(&mut w, "ALTER TABLE t NO FORCE ROW LEVEL SECURITY");
    rows(&mut w, "DELETE FROM t WHERE id > 2");
    rows(&mut w, "INSERT INTO t (id, a) VALUES (2, 'b')");
    rows(&mut w, "ALTER TABLE t FORCE ROW LEVEL SECURITY");
    rows(&mut w, "CREATE POLICY pa ON t USING (id <= 2)");
    assert_eq!(refused(&mut w, "INSERT INTO t (id, a) VALUES (3, 'x')"), violates);
    rows(&mut w, "CREATE POLICY ps ON t AS RESTRICTIVE FOR SELECT USING (id = 1)");
    assert_eq!(w.execute("UPDATE t SET a = 'w'").unwrap().rows, 2);
    assert_eq!(w.execute("UPDATE t SET a = 'w' WHERE id > 0").unwrap().rows, 1);
    assert_eq!(rows(&mut w, "UPDATE t SET a = 'w' RETURNING id"), ["1"]);
    assert_eq!(w.execute("DELETE FROM t WHERE a IS NOT NULL").unwrap().rows, 1);
    assert!(rows(&mut w, "SELECT id, a FROM t ORDER BY id").is_empty());
    rows(&mut w, "SET row_security = off");
    assert_eq!(
        refused(&mut w, "UPDATE t SET a = 'z'"),
        said("42501", "query would be affected by row-level security policy for table \"t\"")
    );
}

#[test]
fn a_tables_system_columns_are_read_through_its_policies_as_18_6_reads_them() {
    let mut w = session("systems");
    for s in [
        "ALTER TABLE t ENABLE ROW LEVEL SECURITY",
        "ALTER TABLE t FORCE ROW LEVEL SECURITY",
        "CREATE POLICY ps ON t FOR SELECT USING (id = 1)",
    ] {
        rows(&mut w, s);
    }
    for (q, want) in [
        ("SELECT tableoid::regclass, id FROM t", ["t|1"]),
        ("SELECT x.tableoid::regclass, x.ctid IS NOT NULL FROM t x", ["t|t"]),
        ("SELECT count(*) FROM t a JOIN t b ON a.ctid = b.ctid", ["1"]),
        ("SELECT * FROM t", ["1|a cat|the dogs||1.0"]),
    ] {
        assert_eq!(rows(&mut w, q), want, "{q}");
    }
}

#[test]
fn a_check_reading_another_relation_holds_each_row_written_as_18_6_holds_it() {
    let mut w = session("checks-asked");
    for s in [
        "ALTER TABLE t ENABLE ROW LEVEL SECURITY",
        "ALTER TABLE t FORCE ROW LEVEL SECURITY",
        "CREATE POLICY pr ON t USING (true)",
        "CREATE POLICY pw ON t AS RESTRICTIVE FOR INSERT WITH CHECK (EXISTS (SELECT 1 FROM s.p WHERE p.id = t.id))",
    ] {
        rows(&mut w, s);
    }
    let pw = said("42501", "new row violates row-level security policy \"pw\" for table \"t\"");
    assert_eq!(refused(&mut w, "INSERT INTO t (id, a) VALUES (3, 'q')"), pw);
    rows(&mut w, "INSERT INTO p VALUES (5)");
    assert_eq!(refused(&mut w, "INSERT INTO t (id, a) VALUES (5, 'q'), (6, 'r')"), pw);
    rows(&mut w, "INSERT INTO t (id, a) VALUES (5, 'q')");
    assert_eq!(rows(&mut w, "SELECT id FROM t ORDER BY id"), ["1", "2", "5"]);
    rows(
        &mut w,
        "CREATE POLICY pu ON t AS RESTRICTIVE FOR UPDATE USING (true) WITH CHECK \
         ((SELECT count(*) FROM s.t t2) < 10 AND a <> 'bad')",
    );
    assert_eq!(
        refused(&mut w, "UPDATE t SET a = 'bad' WHERE id = 1"),
        said("42501", "new row violates row-level security policy \"pu\" for table \"t\"")
    );
    assert_eq!(rows(&mut w, "UPDATE t SET a = 'ok' WHERE id = 1 RETURNING a"), ["ok"]);
}

#[test]
fn a_sql_functions_body_reads_its_tables_through_their_policies_as_18_6_reads_them() {
    let mut w = session("bodies");
    for s in [
        "ALTER TABLE t ENABLE ROW LEVEL SECURITY",
        "ALTER TABLE t FORCE ROW LEVEL SECURITY",
        "CREATE POLICY ps ON t FOR SELECT USING (id = 1)",
        "CREATE POLICY pi ON t FOR INSERT WITH CHECK (id < 10)",
        "CREATE POLICY pu ON t FOR UPDATE USING (id = 1)",
        "CREATE FUNCTION cnt() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM t'",
        "CREATE FUNCTION ids() RETURNS SETOF int LANGUAGE sql AS 'SELECT id FROM t ORDER BY id'",
        "CREATE FUNCTION cnt2() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT count(*) FROM t; END",
        "CREATE FUNCTION ins(i int) RETURNS int LANGUAGE sql AS 'INSERT INTO t (id, a) VALUES (i, ''f'') RETURNING id'",
    ] {
        rows(&mut w, s);
    }
    assert_eq!(rows(&mut w, "SELECT cnt(), cnt2()"), ["1|1"]);
    assert_eq!(rows(&mut w, "SELECT * FROM ids()"), ["1"]);
    // A body that writes is not inlined: refused as its statement runs (18.6, `tmp/p35j/i3.sql`).
    let policy = said(
        "42501",
        "new row violates row-level security policy for table \"t\"\nCONTEXT:  SQL function \"ins\" statement 1",
    );
    assert_eq!(refused(&mut w, "SELECT ins(11)"), policy);
    assert_eq!(refused(&mut w, "SELECT ins(3)"), policy);
    rows(&mut w, "SET row_security = off");
    assert_eq!(
        refused(&mut w, "SELECT cnt()"),
        said("42501", "query would be affected by row-level security policy for table \"t\"\nCONTEXT:  SQL function \"cnt\" statement 1")
    );
}

#[test]
fn a_check_reading_its_own_table_sees_none_of_the_rows_its_write_makes_as_18_6_sees_none() {
    // Each row's VOLATILE call sees the rows written before it; each row's check, never.
    let fresh = |name: &str, policy: &str| {
        let mut w = session(name);
        for s in [
            "ALTER TABLE t ENABLE ROW LEVEL SECURITY",
            "ALTER TABLE t FORCE ROW LEVEL SECURITY",
            "CREATE POLICY pr ON t USING (id > 0)",
            policy,
            "CREATE FUNCTION nt() RETURNS bigint LANGUAGE sql VOLATILE AS 'SELECT count(*) FROM s.t'",
            "CREATE FUNCTION nx() RETURNS bigint LANGUAGE sql VOLATILE AS \
             'SELECT count(*) FROM s.t WHERE a = ''x'''",
        ] {
            rows(&mut w, s);
        }
        w
    };
    let mut w = fresh(
        "own-insert",
        "CREATE POLICY pw ON t AS RESTRICTIVE FOR INSERT WITH CHECK \
         (NOT EXISTS (SELECT 1 FROM s.t t2 WHERE t2.a = t.a))",
    );
    rows(&mut w, "INSERT INTO t (id, a, b) VALUES (3, 'x', nt()::text), (4, 'x', nt()::text)");
    assert_eq!(
        rows(&mut w, "SELECT id, a, b FROM t ORDER BY id"),
        ["1|a cat|the dogs", "2|b|", "3|x|2", "4|x|3"]
    );
    let mut w = fresh(
        "own-select",
        "CREATE POLICY pw ON t AS RESTRICTIVE FOR INSERT WITH CHECK ((SELECT count(*) FROM s.t t2) < 3)",
    );
    rows(&mut w, "INSERT INTO t (id, a) SELECT g, nt()::text FROM generate_series(3, 4) g");
    assert_eq!(rows(&mut w, "SELECT id, a FROM t ORDER BY id"), ["1|a cat", "2|b", "3|2", "4|3"]);
    let mut w = fresh(
        "own-update",
        "CREATE POLICY pu ON t AS RESTRICTIVE FOR UPDATE USING (id > 0) WITH CHECK \
         ((SELECT count(*) FROM s.t t2 WHERE t2.a = 'x') = 0)",
    );
    rows(&mut w, "UPDATE t SET a = 'x', b = nx()::text");
    assert_eq!(rows(&mut w, "SELECT id, a, b FROM t ORDER BY id"), ["1|x|0", "2|x|1"]);
    let mut w = session("own-view");
    for s in [
        "CREATE FUNCTION nt() RETURNS bigint LANGUAGE sql VOLATILE AS 'SELECT count(*) FROM s.t'",
        "CREATE VIEW v AS SELECT id, a, b FROM t WHERE (SELECT count(*) FROM t t2) < 3 WITH CHECK OPTION",
        "INSERT INTO v (id, a, b) VALUES (3, 'q', nt()::text), (4, 'r', nt()::text)",
    ] {
        rows(&mut w, s);
    }
    assert_eq!(
        rows(&mut w, "SELECT id, a, b FROM t ORDER BY id"),
        ["1|a cat|the dogs", "2|b|", "3|q|2", "4|r|3"]
    );
}

#[test]
fn on_conflict_holds_each_row_to_its_policies_as_18_6_holds_it() {
    let fresh = |name: &str, policies: &[&str]| {
        let mut w = session(name);
        rows(&mut w, "ALTER TABLE t ENABLE ROW LEVEL SECURITY");
        rows(&mut w, "ALTER TABLE t FORCE ROW LEVEL SECURITY");
        for p in policies {
            rows(&mut w, p);
        }
        w
    };
    let policy = said("42501", "new row violates row-level security policy for table \"t\"");
    // The row DO UPDATE meets held to UPDATE's USING, the row it sets to its WITH CHECK, a row
    // inserted to INSERT's; an arbiter or a RETURNING holds each to SELECT's.
    let mut w = fresh(
        "conflict",
        &[
            "CREATE POLICY ps ON t FOR SELECT USING (true)",
            "CREATE POLICY pi ON t FOR INSERT WITH CHECK (id < 10)",
            "CREATE POLICY pu ON t FOR UPDATE USING (id = 1) WITH CHECK (a <> 'bad')",
        ],
    );
    rows(&mut w, "INSERT INTO t (id, a) VALUES (1, 'dup') ON CONFLICT (id) DO UPDATE SET a = 'c'");
    assert_eq!(rows(&mut w, "SELECT id, a FROM t ORDER BY id"), ["1|c", "2|b"]);
    assert_eq!(
        refused(&mut w, "INSERT INTO t (id, a) VALUES (2, 'dup') ON CONFLICT (id) DO UPDATE SET a = 'c'"),
        said("42501", "new row violates row-level security policy (USING expression) for table \"t\"")
    );
    for sql in [
        "INSERT INTO t (id, a) VALUES (1, 'dup') ON CONFLICT (id) DO UPDATE SET a = 'bad'",
        "INSERT INTO t (id, a) VALUES (11, 'dup') ON CONFLICT (id) DO UPDATE SET a = 'c'",
    ] {
        assert_eq!(refused(&mut w, sql), policy, "{sql}");
    }
    assert_eq!(
        rows(
            &mut w,
            "INSERT INTO t (id, a) VALUES (5, 'new') ON CONFLICT (id) DO UPDATE SET a = 'c' RETURNING id, a"
        ),
        ["5|new"]
    );
    rows(&mut w, "INSERT INTO t (id, a) VALUES (2, 'dup') ON CONFLICT (id) DO NOTHING");
    rows(&mut w, "INSERT INTO t (id, a) VALUES (1, 'x') ON CONFLICT (id) DO UPDATE SET a = 'd' WHERE t.a = 'zz'");
    assert_eq!(rows(&mut w, "SELECT id, a FROM t ORDER BY id"), ["1|c", "2|b", "5|new"]);
    let mut w = fresh(
        "conflict-select",
        &[
            "CREATE POLICY ps ON t FOR SELECT USING (id < 3)",
            "CREATE POLICY pi ON t FOR INSERT WITH CHECK (id < 10)",
            "CREATE POLICY pu ON t FOR UPDATE USING (id > 0)",
        ],
    );
    for sql in [
        "INSERT INTO t (id, a) VALUES (5, 'n') ON CONFLICT (id) DO NOTHING",
        "INSERT INTO t (id, a) VALUES (7, 'n') ON CONFLICT (id) DO UPDATE SET a = 'c'",
        "INSERT INTO t (id, a) VALUES (2, 'n') ON CONFLICT (id) DO UPDATE SET id = 8",
    ] {
        assert_eq!(refused(&mut w, sql), policy, "{sql}");
    }
    rows(&mut w, "INSERT INTO t (id, a) VALUES (6, 'n') ON CONFLICT DO NOTHING");
    rows(&mut w, "INSERT INTO t (id, a) VALUES (1, 'n') ON CONFLICT (id) DO UPDATE SET a = 'c'");
    assert_eq!(rows(&mut w, "SELECT id, a FROM t ORDER BY id"), ["1|c", "2|b"]);
    // A restrictive policy failing is named.
    let mut w = fresh(
        "conflict-restrictive",
        &[
            "CREATE POLICY pa ON t USING (id > 0)",
            "CREATE POLICY rr ON t AS RESTRICTIVE FOR UPDATE USING (id = 1) WITH CHECK (a <> 'bad')",
        ],
    );
    assert_eq!(
        refused(&mut w, "INSERT INTO t (id, a) VALUES (2, 'n') ON CONFLICT (id) DO UPDATE SET a = 'c'"),
        said("42501", "new row violates row-level security policy \"rr\" (USING expression) for table \"t\"")
    );
    assert_eq!(
        refused(&mut w, "INSERT INTO t (id, a) VALUES (1, 'n') ON CONFLICT (id) DO UPDATE SET a = 'bad'"),
        said("42501", "new row violates row-level security policy \"rr\" for table \"t\"")
    );
    rows(&mut w, "INSERT INTO t (id, a) VALUES (2, 'n') ON CONFLICT (id) DO UPDATE SET a = 'c' WHERE t.a = 'zz'");
    assert_eq!(
        rows(
            &mut w,
            "INSERT INTO t (id, a) VALUES (1, 'n'), (3, 'm') ON CONFLICT (id) DO UPDATE SET a = excluded.a \
             RETURNING id, a"
        ),
        ["1|n", "3|m"]
    );
    assert_eq!(rows(&mut w, "SELECT id, a FROM t ORDER BY id"), ["1|n", "2|b", "3|m"]);
}

#[test]
fn a_policys_relations_are_bound_along_the_search_path_as_it_is_made() {
    let mut w = session("bound");
    for s in [
        "ALTER TABLE p ENABLE ROW LEVEL SECURITY",
        "ALTER TABLE p FORCE ROW LEVEL SECURITY",
        "CREATE POLICY pp ON p USING (id IN (SELECT id FROM t WHERE a = 'b'))",
    ] {
        rows(&mut w, s);
    }
    assert_eq!(rows(&mut w, "SELECT id FROM p ORDER BY 1"), ["2"]);
    assert_eq!(
        rows(&mut w, "SELECT qual FROM pg_policies WHERE policyname = 'pp'"),
        ["(id IN ( SELECT t.id\n   FROM t\n  WHERE (t.a = 'b'::text)))"]
    );
    assert_eq!(
        refused(&mut w, "CREATE POLICY pq ON p USING (id IN (SELECT id FROM nosuch))"),
        said("42P01", "relation \"nosuch\" does not exist")
    );
    rows(&mut w, "CREATE POLICY pw ON p FOR INSERT WITH CHECK (id IN (SELECT id FROM f))");
    assert_eq!(
        refused(&mut w, "INSERT INTO p VALUES (3)"),
        said("42501", "new row violates row-level security policy for table \"p\"")
    );
    rows(&mut w, "ALTER POLICY pp ON p USING (id IN (SELECT pid FROM f WHERE x = 0))");
    rows(&mut w, "SET search_path = public");
    assert_eq!(rows(&mut w, "SELECT id FROM s.p ORDER BY 1"), ["1", "2"]);
    assert_eq!(
        rows(&mut w, "SELECT qual FROM pg_policies WHERE policyname = 'pp'"),
        ["(id IN ( SELECT f.pid\n   FROM s.f\n  WHERE (f.x = 0)))"]
    );
}

#[test]
fn merge_holds_each_row_to_its_policies_as_18_6_holds_it() {
    let fresh = |name: &str, policies: &[&str]| {
        let mut w = session(name);
        rows(&mut w, "ALTER TABLE t ENABLE ROW LEVEL SECURITY");
        rows(&mut w, "ALTER TABLE t FORCE ROW LEVEL SECURITY");
        for p in policies {
            rows(&mut w, p);
        }
        w
    };
    let met = said("42501", "target row violates row-level security policy (USING expression) for table \"t\"");
    let policy = said("42501", "new row violates row-level security policy for table \"t\"");
    // The row an UPDATE or a DELETE meets held to its command's USING, refused where it fails;
    // the row an UPDATE sets to its WITH CHECK and SELECT's USING; a row inserted to INSERT's,
    // and to SELECT's where the MERGE returns rows. A row SELECT's USING hides is not matched.
    let mut w = fresh(
        "merge",
        &[
            "CREATE POLICY ps ON t FOR SELECT USING (id < 3)",
            "CREATE POLICY pi ON t FOR INSERT WITH CHECK (id < 10)",
            "CREATE POLICY pu ON t FOR UPDATE USING (id = 1) WITH CHECK (a <> 'bad')",
            "CREATE POLICY pd ON t FOR DELETE USING (id = 2)",
        ],
    );
    let on = "MERGE INTO t USING (VALUES";
    rows(&mut w, &format!("{on} (1, 'm')) v(id, a) ON t.id = v.id WHEN MATCHED THEN UPDATE SET a = v.a"));
    assert_eq!(rows(&mut w, "SELECT id, a FROM t ORDER BY id"), ["1|m", "2|b"]);
    for (sql, refusal) in [
        ("(2, 'm')) v(id, a) ON t.id = v.id WHEN MATCHED THEN UPDATE SET a = v.a", &met),
        ("(1, 'bad')) v(id, a) ON t.id = v.id WHEN MATCHED THEN UPDATE SET a = v.a", &policy),
        ("(1, 'm')) v(id, a) ON t.id = v.id WHEN MATCHED THEN DELETE", &met),
        ("(7, 'n'), (12, 'o')) v(id, a) ON t.id = v.id WHEN NOT MATCHED THEN INSERT VALUES (v.id, v.a)", &policy),
        (
            "(5, 'n')) v(id, a) ON t.id = v.id WHEN MATCHED THEN UPDATE SET a = 'z' \
             WHEN NOT MATCHED THEN INSERT VALUES (v.id, v.a) RETURNING merge_action(), t.id",
            &policy,
        ),
    ] {
        assert_eq!(refused(&mut w, &format!("{on} {sql}")), *refusal, "{sql}");
    }
    let merged = |w: &mut Snail, sql: &str| w.execute(&format!("{on} {sql}")).unwrap().rows;
    assert_eq!(merged(&mut w, "(2, 'm')) v(id, a) ON t.id = v.id WHEN MATCHED THEN DELETE"), 1);
    assert_eq!(
        merged(&mut w, "(7, 'n')) v(id, a) ON t.id = v.id WHEN NOT MATCHED THEN INSERT VALUES (v.id, v.a)"),
        1
    );
    assert_eq!(rows(&mut w, "SELECT id, a FROM t ORDER BY id"), ["1|m"]);
    // A restrictive policy refused by its name, after the WHEN that takes the row; under NOT
    // MATCHED BY SOURCE alike.
    let mut w = fresh(
        "merge-restrictive",
        &[
            "CREATE POLICY ps ON t FOR SELECT USING (true)",
            "CREATE POLICY pu ON t FOR UPDATE USING (true)",
            "CREATE POLICY ru ON t AS RESTRICTIVE FOR UPDATE USING (a <> 'b')",
            "CREATE POLICY pd ON t FOR DELETE USING (true)",
        ],
    );
    let named = said(
        "42501",
        "target row violates row-level security policy \"ru\" (USING expression) for table \"t\"",
    );
    for sql in [
        "(2, 'm')) v(id, a) ON t.id = v.id WHEN MATCHED THEN UPDATE SET a = v.a",
        "(1, 'm')) v(id, a) ON t.id = v.id WHEN NOT MATCHED BY SOURCE THEN UPDATE SET a = 'q'",
    ] {
        assert_eq!(refused(&mut w, &format!("{on} {sql}")), named, "{sql}");
    }
    assert_eq!(
        merged(
            &mut w,
            "(2, 'm')) v(id, a) ON t.id = v.id WHEN MATCHED AND t.a = 'b' THEN DO NOTHING \
             WHEN MATCHED THEN UPDATE SET a = v.a"
        ),
        0
    );
    assert_eq!(
        rows(
            &mut w,
            &format!(
                "{on} (2, 'm')) v(id, a) ON t.id = v.id WHEN NOT MATCHED BY SOURCE THEN DELETE \
                 RETURNING merge_action(), t.id"
            )
        ),
        ["DELETE|1"]
    );
    assert_eq!(rows(&mut w, "SELECT id, a FROM t ORDER BY id"), ["2|b"]);
    // Under row_security off, refused as every statement its policies would act on.
    rows(&mut w, "SET row_security = off");
    assert_eq!(
        refused(&mut w, &format!("{on} (1, 'n')) v(id, a) ON t.id = v.id WHEN MATCHED THEN UPDATE SET a = 'z'")),
        said("42501", "query would be affected by row-level security policy for table \"t\"")
    );
}



#[test]
fn a_refusal_shows_no_row_of_a_table_whose_policies_act_as_18_6_shows_none() {
    let mut w = session("hidden");
    for s in [
        "ALTER TABLE t ENABLE ROW LEVEL SECURITY",
        "ALTER TABLE t FORCE ROW LEVEL SECURITY",
        "CREATE POLICY pa ON t USING (true)",
        "ALTER TABLE t ADD CONSTRAINT tn CHECK (n < 100)",
        "ALTER TABLE t ALTER COLUMN a SET NOT NULL",
    ] {
        rows(&mut w, s);
    }
    let unique = said("23505", "duplicate key value violates unique constraint \"t_pkey\"");
    assert_eq!(refused(&mut w, "INSERT INTO t (id, a) VALUES (2, 'x')"), unique);
    assert_eq!(
        refused(&mut w, "INSERT INTO t (id, a, n) VALUES (3, 'x', 500)"),
        said("23514", "new row for relation \"t\" violates check constraint \"tn\"")
    );
    assert_eq!(
        refused(&mut w, "INSERT INTO t (id) VALUES (4)"),
        said("23502", "null value in column \"a\" of relation \"t\" violates not-null constraint")
    );
    assert_eq!(refused(&mut w, "UPDATE t SET id = 1 WHERE id = 2"), unique);
    assert_eq!(refused(&mut w, "INSERT INTO t (id, a) VALUES (2, 'x') ON CONFLICT (id) DO UPDATE SET id = 1"), unique);
    // A row its policies hide from a MERGE meets the key it holds.
    let mut w = session("hidden-merge");
    for s in [
        "ALTER TABLE t ENABLE ROW LEVEL SECURITY",
        "ALTER TABLE t FORCE ROW LEVEL SECURITY",
        "CREATE POLICY ps ON t FOR SELECT USING (id <> 2)",
        "CREATE POLICY pi ON t FOR INSERT WITH CHECK (true)",
    ] {
        rows(&mut w, s);
    }
    assert_eq!(
        refused(&mut w, "MERGE INTO t USING (VALUES (2, 'n')) v(id, a) ON t.id = v.id WHEN NOT MATCHED THEN INSERT VALUES (v.id, v.a)"),
        unique
    );
    let mut w = session("hidden-keys");
    for s in [
        "ALTER TABLE f ENABLE ROW LEVEL SECURITY",
        "ALTER TABLE f FORCE ROW LEVEL SECURITY",
        "CREATE POLICY pa ON f USING (true)",
    ] {
        rows(&mut w, s);
    }
    assert_eq!(
        refused(&mut w, "INSERT INTO f VALUES (3, 9, 0)"),
        said("23503", "insert or update on table \"f\" violates foreign key constraint \"f_pid_fkey\"\nDETAIL:  Key is not present in table \"p\".")
    );
    let mut w = session("hidden-parent");
    for s in [
        "ALTER TABLE p ENABLE ROW LEVEL SECURITY",
        "ALTER TABLE p FORCE ROW LEVEL SECURITY",
        "CREATE POLICY pa ON p USING (true)",
        "ALTER TABLE f DROP CONSTRAINT f_pid_fkey",
        "ALTER TABLE f ADD CONSTRAINT fk FOREIGN KEY (pid) REFERENCES p (id)",
    ] {
        rows(&mut w, s);
    }
    assert_eq!(
        refused(&mut w, "INSERT INTO f VALUES (3, 9, 0)"),
        said("23503", "insert or update on table \"f\" violates foreign key constraint \"fk\"\nDETAIL:  Key (pid)=(9) is not present in table \"p\".")
    );
    assert_eq!(
        refused(&mut w, "DELETE FROM p WHERE id = 1"),
        said("23503", "update or delete on table \"p\" violates foreign key constraint \"fk\" on table \"f\"\nDETAIL:  Key is still referenced from table \"f\".")
    );
    let mut w = session("hidden-restrict");
    for s in [
        "ALTER TABLE p ENABLE ROW LEVEL SECURITY",
        "ALTER TABLE p FORCE ROW LEVEL SECURITY",
        "CREATE POLICY pa ON p USING (true)",
        "ALTER TABLE f DROP CONSTRAINT f_pid_fkey",
        "ALTER TABLE f ADD CONSTRAINT fk FOREIGN KEY (pid) REFERENCES p (id) ON DELETE RESTRICT",
    ] {
        rows(&mut w, s);
    }
    assert_eq!(
        refused(&mut w, "DELETE FROM p WHERE id = 1"),
        said("23001", "update or delete on table \"p\" violates RESTRICT setting of foreign key constraint \"fk\" on table \"f\"\nDETAIL:  Key is referenced from table \"f\".")
    );
    let mut w = session("hidden-view");
    for s in [
        "ALTER TABLE t ENABLE ROW LEVEL SECURITY",
        "ALTER TABLE t FORCE ROW LEVEL SECURITY",
        "CREATE POLICY pa ON t USING (true)",
        "CREATE VIEW vt AS SELECT * FROM t WHERE id < 10 WITH CHECK OPTION",
    ] {
        rows(&mut w, s);
    }
    assert_eq!(
        refused(&mut w, "INSERT INTO vt (id, a) VALUES (20, 'x')"),
        said("44000", "new row violates check option for view \"vt\"")
    );
    // ENABLE alone: the owner sees every DETAIL.
    rows(&mut w, "ALTER TABLE t NO FORCE ROW LEVEL SECURITY");
    assert_eq!(
        refused(&mut w, "INSERT INTO t (id, a) VALUES (2, 'x')"),
        said("23505", "duplicate key value violates unique constraint \"t_pkey\"\nDETAIL:  Key (id)=(2) already exists.")
    );
}

#[test]
fn an_index_made_over_rows_its_policies_hide_names_no_key_as_18_6_names_none() {
    let mut w = session("hidden-index");
    for s in [
        "ALTER TABLE t ENABLE ROW LEVEL SECURITY",
        "ALTER TABLE t FORCE ROW LEVEL SECURITY",
        "CREATE POLICY ps ON t FOR SELECT USING (id <> 2)",
        "CREATE POLICY pi ON t FOR INSERT WITH CHECK (true)",
        "INSERT INTO t (id, a) VALUES (3, 'b')",
    ] {
        rows(&mut w, s);
    }
    for (sql, name) in [
        ("CREATE UNIQUE INDEX tu ON t (a)", "tu"),
        ("ALTER TABLE t ADD CONSTRAINT tk UNIQUE (a)", "tk"),
        ("CREATE UNIQUE INDEX tv ON t (lower(a))", "tv"),
    ] {
        assert_eq!(
            refused(&mut w, sql),
            said("23505", &format!("could not create unique index \"{name}\"\nDETAIL:  Duplicate keys exist.")),
            "{sql}"
        );
    }
    assert_eq!(
        refused(&mut w, "ALTER TABLE t ADD CONSTRAINT tx EXCLUDE (a WITH =)"),
        said("23P01", "could not create exclusion constraint \"tx\"\nDETAIL:  Key conflicts exist.")
    );
    // ENABLE alone: the owner's rows shown.
    let mut w = session("shown-index");
    for s in [
        "ALTER TABLE t ENABLE ROW LEVEL SECURITY",
        "CREATE POLICY ps ON t FOR SELECT USING (id <> 2)",
        "INSERT INTO t (id, a) VALUES (3, 'b')",
    ] {
        rows(&mut w, s);
    }
    assert_eq!(
        refused(&mut w, "CREATE UNIQUE INDEX tu ON t (a)"),
        said("23505", "could not create unique index \"tu\"\nDETAIL:  Key (a)=(b) is duplicated.")
    );
    assert_eq!(
        refused(&mut w, "ALTER TABLE t ADD CONSTRAINT tx EXCLUDE (a WITH =)"),
        said("23P01", "could not create exclusion constraint \"tx\"\nDETAIL:  Key (a)=(b) conflicts with key (a)=(b).")
    );
}
