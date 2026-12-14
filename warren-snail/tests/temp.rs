//! A session's TEMP objects as PostgreSQL's: `pg_temp`'s snail, a file of the session's own made by
//! its first CREATE TEMP, searched first for a relation, written and rolled back with the session's
//! transaction, each table's ON COMMIT done as it commits, and let go by DISCARD.
#![cfg(feature = "standalone")]

mod weather;

use warren_snail::read::Snail;
use weather::*;

const DDL: &str = "CREATE TABLE a (id integer PRIMARY KEY, g integer, name text);
CREATE TABLE b (id integer PRIMARY KEY, a_id integer REFERENCES a, w text);";

/// A snail of `a` and `b` holding 18.6's rows, opened to write.
fn session(name: &str) -> Snail {
    let path = written_apart(name, &[DDL]).remove(0);
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO a VALUES (1, 10, 'x'), (2, 20, 'y'), (3, 30, 'z')").unwrap();
    w.execute("INSERT INTO b VALUES (1, 1, 'p'), (2, 2, 'q')").unwrap();
    w
}

/// The rows a statement answers, each value as PostgreSQL's output function writes it, NULL empty,
/// `|` between them.
fn printed(w: &mut impl Session, st: &str) -> Vec<String> {
    let d = w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    let b = d.answer.expect("an answer");
    w.text_of(&b)
        .unwrap()
        .into_iter()
        .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
        .collect()
}

/// A statement refused: its SQLSTATE and its words.
fn refused(w: &mut impl Session, st: &str) -> (Option<String>, String) {
    let e = w.execute(st).expect_err(st);
    (e.sqlstate().map(str::to_string), e.to_string())
}

fn ran(w: &mut impl Session, st: &str) -> warren_snail::read::Done {
    w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"))
}

#[test]
fn a_temp_table_is_found_first_along_the_path_and_read_beside_the_snails_own() {
    let mut w = session("temp-found");
    ran(&mut w, "CREATE TEMP TABLE q (id int PRIMARY KEY, x text)");
    ran(&mut w, "INSERT INTO q VALUES (1, 'one'), (2, 'two')");
    assert_eq!(printed(&mut w, "SELECT * FROM q ORDER BY id"), ["1|one", "2|two"]);
    assert_eq!(printed(&mut w, "SELECT * FROM pg_temp.q ORDER BY id"), ["1|one", "2|two"]);
    assert_eq!(
        printed(&mut w, "SELECT q.id, a.name FROM q JOIN a ON a.id = q.id ORDER BY 1"),
        ["1|x", "2|y"]
    );
    // A TEMP table of a name the snail holds hides it until it is dropped.
    ran(&mut w, "CREATE TEMP TABLE a (id int, t text)");
    ran(&mut w, "INSERT INTO a VALUES (9, 'temp a')");
    assert_eq!(printed(&mut w, "SELECT * FROM a"), ["9|temp a"]);
    assert_eq!(printed(&mut w, "SELECT * FROM public.a ORDER BY id"), ["1|10|x", "2|20|y", "3|30|z"]);
    ran(&mut w, "DROP TABLE a");
    assert_eq!(printed(&mut w, "SELECT count(*) FROM a"), ["3"]);
    for (st, code, words) in [
        ("CREATE TEMP TABLE q (id int)", "42P07", "relation \"q\" already exists"),
        (
            "CREATE TEMP TABLE public.r (id int)",
            "42P16",
            "cannot create temporary relation in non-temporary schema",
        ),
        (
            "CREATE TABLE z (id int) ON COMMIT DELETE ROWS",
            "42P16",
            "ON COMMIT can only be used on temporary tables",
        ),
    ] {
        assert_eq!(refused(&mut w, st), (Some(code.into()), words.into()), "{st}");
    }
    ran(&mut w, "CREATE TABLE pg_temp.r (id int)");
    ran(&mut w, "INSERT INTO r VALUES (5)");
    assert_eq!(printed(&mut w, "SELECT * FROM pg_temp.r"), ["5"]);
    let d = ran(&mut w, "CREATE GLOBAL TEMP TABLE g1 (id int)");
    assert_eq!(d.notices, ["WARNING:  GLOBAL is deprecated in temporary table creation"]);
    ran(&mut w, "CREATE LOCAL TEMP TABLE l1 (id int)");
    assert_eq!(printed(&mut w, "SELECT count(*) FROM g1, l1"), ["0"]);
    // The snail's own file holds none of them.
    assert_eq!(w.catalog.tables.len(), 2);
}

#[test]
fn temp_writes_are_the_sessions_transactions_and_on_commit_acts_as_it_commits() {
    let mut w = session("temp-commit");
    ran(&mut w, "BEGIN");
    ran(&mut w, "CREATE TEMP TABLE r1 (id int)");
    ran(&mut w, "INSERT INTO r1 VALUES (1)");
    ran(&mut w, "ROLLBACK");
    assert_eq!(
        refused(&mut w, "SELECT count(*) FROM r1"),
        (Some("42P01".into()), "relation \"r1\" does not exist".into())
    );
    ran(&mut w, "CREATE TEMP TABLE r2 (id int)");
    ran(&mut w, "BEGIN");
    ran(&mut w, "INSERT INTO r2 VALUES (1)");
    ran(&mut w, "SAVEPOINT s1");
    ran(&mut w, "INSERT INTO r2 VALUES (2)");
    ran(&mut w, "DROP TABLE r2");
    ran(&mut w, "ROLLBACK TO s1");
    assert_eq!(printed(&mut w, "SELECT * FROM r2"), ["1"]);
    ran(&mut w, "COMMIT");
    assert_eq!(printed(&mut w, "SELECT * FROM r2"), ["1"]);
    // ON COMMIT DELETE ROWS empties the table as each transaction that wrote it commits.
    ran(&mut w, "CREATE TEMP TABLE dr (id int) ON COMMIT DELETE ROWS");
    ran(&mut w, "INSERT INTO dr VALUES (1)");
    assert_eq!(printed(&mut w, "SELECT count(*) FROM dr"), ["0"]);
    ran(&mut w, "BEGIN");
    ran(&mut w, "INSERT INTO dr VALUES (1), (2)");
    assert_eq!(printed(&mut w, "SELECT count(*) FROM dr"), ["2"]);
    ran(&mut w, "COMMIT");
    assert_eq!(printed(&mut w, "SELECT count(*) FROM dr"), ["0"]);
    assert_eq!(printed(&mut w, "INSERT INTO dr VALUES (5) RETURNING id"), ["5"]);
    assert_eq!(printed(&mut w, "SELECT count(*) FROM dr"), ["0"]);
    // ON COMMIT DROP drops it as its transaction commits, or at once outside one.
    ran(&mut w, "BEGIN");
    ran(&mut w, "CREATE TEMP TABLE dd (id int) ON COMMIT DROP");
    ran(&mut w, "INSERT INTO dd VALUES (1)");
    assert_eq!(printed(&mut w, "SELECT * FROM dd"), ["1"]);
    ran(&mut w, "COMMIT");
    assert_eq!(
        refused(&mut w, "SELECT * FROM dd"),
        (Some("42P01".into()), "relation \"dd\" does not exist".into())
    );
    ran(&mut w, "CREATE TEMP TABLE dd2 (id int) ON COMMIT DROP");
    assert_eq!(
        refused(&mut w, "SELECT * FROM dd2"),
        (Some("42P01".into()), "relation \"dd2\" does not exist".into())
    );
    ran(&mut w, "CREATE TEMPORARY TABLE dd3 (id int PRIMARY KEY) ON COMMIT DROP");
    assert_eq!(refused(&mut w, "SELECT * FROM dd3").0.as_deref(), Some("42P01"));
    ran(&mut w, "CREATE TEMP TABLE pr (id int) ON COMMIT PRESERVE ROWS");
    ran(&mut w, "INSERT INTO pr VALUES (1)");
    assert_eq!(printed(&mut w, "SELECT * FROM pr"), ["1"]);
    // A transaction writing the snail and its TEMP snail commits both, or neither.
    ran(&mut w, "BEGIN");
    ran(&mut w, "INSERT INTO pr VALUES (2)");
    ran(&mut w, "UPDATE a SET g = 11 WHERE id = 1");
    ran(&mut w, "COMMIT");
    assert_eq!(printed(&mut w, "SELECT count(*), max(g) FROM pr, a"), ["6|30"]);
    ran(&mut w, "BEGIN");
    ran(&mut w, "INSERT INTO pr VALUES (3)");
    ran(&mut w, "UPDATE a SET g = 12 WHERE id = 1");
    ran(&mut w, "ROLLBACK");
    assert_eq!(printed(&mut w, "SELECT count(*), sum(g) FROM pr, a WHERE a.id = 1"), ["2|22"]);
    // A transaction READ ONLY writes a TEMP table's rows, and declares and empties none.
    ran(&mut w, "BEGIN READ ONLY");
    ran(&mut w, "INSERT INTO pr VALUES (9)");
    ran(&mut w, "UPDATE pr SET id = 10 WHERE id = 9");
    assert_eq!(printed(&mut w, "SELECT max(id) FROM pr"), ["10"]);
    assert_eq!(
        refused(&mut w, "CREATE TEMP TABLE ro (id int)"),
        (
            Some("25006".into()),
            "cannot execute CREATE TABLE in a read-only transaction".into()
        )
    );
    ran(&mut w, "ROLLBACK");
    ran(&mut w, "BEGIN READ ONLY");
    assert_eq!(
        refused(&mut w, "TRUNCATE pr"),
        (
            Some("25006".into()),
            "cannot execute TRUNCATE TABLE in a read-only transaction".into()
        )
    );
    ran(&mut w, "ROLLBACK");
    assert_eq!(printed(&mut w, "SELECT count(*) FROM pr"), ["2"]);
}

#[test]
fn a_temp_tables_pages_are_a_kind_of_their_own_in_the_round() {
    let mut w = session("temp-pages");
    ran(&mut w, "CREATE TEMP TABLE q (id int PRIMARY KEY, x text)");
    ran(&mut w, "INSERT INTO q VALUES (1, 'one'), (2, 'two')");
    // A question of the TEMP table alone reads none of the file's pages but its root's, which
    // the round's moment reads.
    let (_, r) = w.ask("SELECT x FROM q WHERE id = 2", None).unwrap();
    assert_eq!((r.column_pages_read, r.directory_pages), (0, 0));
    assert!(r.local_pages_read + r.local_pages_held > 0, "{r:?}");
    // Beside the file's table, each reads its own.
    let (_, r) = w.ask("SELECT q.x, a.name FROM q JOIN a USING (id) ORDER BY 1", None).unwrap();
    assert!(r.column_pages_read + r.column_pages_held > 0, "{r:?}");
    assert!(r.local_pages_read + r.local_pages_held > 0, "{r:?}");
    // A write of the TEMP table writes none of the file's pages.
    let d = ran(&mut w, "INSERT INTO q VALUES (3, 'three')");
    assert_eq!(d.pages_written, 0);
    assert!(d.local_pages_written > 0);
}

#[test]
fn a_question_makes_a_temp_table_and_discard_lets_every_temp_object_go() {
    let mut w = session("temp-made");
    let d = ran(&mut w, "SELECT id, g INTO TEMP st FROM a WHERE id < 3");
    assert_eq!((d.statement, d.rows), ("SELECT", 2));
    assert_eq!(printed(&mut w, "SELECT * FROM st ORDER BY id"), ["1|10", "2|20"]);
    assert_eq!(ran(&mut w, "SELECT id INTO TEMPORARY TABLE st2 FROM a").rows, 3);
    assert_eq!(ran(&mut w, "SELECT id INTO LOCAL TEMP st3 FROM a").rows, 3);
    let d = ran(&mut w, "CREATE TEMP TABLE ct AS SELECT id, name FROM a WHERE id > 1");
    assert_eq!((d.statement, d.rows), ("SELECT", 2));
    assert_eq!(printed(&mut w, "SELECT * FROM ct ORDER BY id"), ["2|y", "3|z"]);
    ran(&mut w, "CREATE TEMP TABLE ct2 (x, y) AS SELECT id, name FROM a WITH NO DATA");
    assert_eq!(printed(&mut w, "SELECT count(*) FROM ct2"), ["0"]);
    ran(&mut w, "CREATE TEMP TABLE ct3 ON COMMIT DELETE ROWS AS SELECT id FROM a");
    assert_eq!(printed(&mut w, "SELECT count(*) FROM ct3"), ["0"]);
    ran(&mut w, "BEGIN");
    ran(&mut w, "CREATE TEMP TABLE ct4 ON COMMIT DROP AS SELECT id FROM a");
    assert_eq!(printed(&mut w, "SELECT count(*) FROM ct4"), ["3"]);
    ran(&mut w, "COMMIT");
    assert_eq!(refused(&mut w, "SELECT count(*) FROM ct4").0.as_deref(), Some("42P01"));
    let d = ran(&mut w, "CREATE TEMP TABLE IF NOT EXISTS ct AS SELECT 1");
    assert_eq!(d.notices, ["NOTICE:  relation \"ct\" already exists, skipping"]);
    // A TEMP table's rows written into the snail's own table, and the reverse.
    ran(&mut w, "INSERT INTO st SELECT id + 10, g FROM a WHERE id = 3");
    assert_eq!(printed(&mut w, "SELECT * FROM st ORDER BY id"), ["1|10", "2|20", "13|30"]);
    ran(&mut w, "INSERT INTO a SELECT id, g, 'from st' FROM st WHERE id = 13");
    assert_eq!(printed(&mut w, "SELECT name FROM a WHERE id = 13"), ["from st"]);
    // DISCARD TEMP in a transaction rolled back keeps them; outside one it drops them all.
    ran(&mut w, "BEGIN");
    assert_eq!(ran(&mut w, "DISCARD TEMP").statement, "DISCARD TEMP");
    assert_eq!(refused(&mut w, "SELECT * FROM st").0.as_deref(), Some("42P01"));
    ran(&mut w, "ROLLBACK");
    assert_eq!(printed(&mut w, "SELECT count(*) FROM st"), ["3"]);
    ran(&mut w, "BEGIN");
    assert_eq!(
        refused(&mut w, "DISCARD ALL"),
        (
            Some("25001".into()),
            "DISCARD ALL cannot run inside a transaction block".into()
        )
    );
    ran(&mut w, "ROLLBACK");
    ran(&mut w, "DISCARD TEMP");
    assert_eq!(refused(&mut w, "SELECT * FROM st").0.as_deref(), Some("42P01"));
    ran(&mut w, "CREATE TEMP TABLE again (id int)");
    ran(&mut w, "SET TimeZone = 'UTC'");
    assert_eq!(ran(&mut w, "DISCARD ALL").statement, "DISCARD ALL");
    assert_eq!(refused(&mut w, "SELECT * FROM again").0.as_deref(), Some("42P01"));
    assert_eq!(ran(&mut w, "DISCARD PLANS").statement, "DISCARD PLANS");
    assert_eq!(ran(&mut w, "DISCARD SEQUENCES").statement, "DISCARD SEQUENCES");
}

#[test]
fn temp_views_sequences_and_indexes_are_made_and_what_crosses_to_the_file_is_refused() {
    let mut w = session("temp-objects");
    ran(&mut w, "CREATE TEMP TABLE q (id int PRIMARY KEY, x text)");
    ran(&mut w, "CREATE INDEX q_x ON q (x)");
    ran(&mut w, "INSERT INTO q VALUES (1, 'one'), (2, 'two')");
    assert_eq!(printed(&mut w, "SELECT id FROM q WHERE x = 'two'"), ["2"]);
    ran(&mut w, "CREATE TEMP SEQUENCE ts");
    assert_eq!(printed(&mut w, "SELECT nextval('ts'), nextval('ts')"), ["1|2"]);
    ran(&mut w, "CREATE TEMP TABLE se (id serial PRIMARY KEY, v text)");
    assert_eq!(printed(&mut w, "INSERT INTO se (v) VALUES ('a'), ('b') RETURNING id"), ["1", "2"]);
    ran(&mut w, "CREATE TEMP VIEW tv AS SELECT id FROM a");
    assert_eq!(printed(&mut w, "SELECT * FROM tv ORDER BY id"), ["1", "2", "3"]);
    // A view of a TEMP table is made TEMP, and says so; in the file's schema it is refused.
    let d = ran(&mut w, "CREATE VIEW pv AS SELECT id, x FROM q");
    assert_eq!(d.notices, ["NOTICE:  view \"pv\" will be a temporary view"]);
    assert_eq!(printed(&mut w, "SELECT x FROM pv ORDER BY id"), ["one", "two"]);
    let d = ran(&mut w, "CREATE OR REPLACE VIEW pv3 AS SELECT a.id FROM a JOIN q USING (id)");
    assert_eq!(d.notices, ["NOTICE:  view \"pv3\" will be a temporary view"]);
    assert_eq!(printed(&mut w, "SELECT * FROM pv3 ORDER BY id"), ["1", "2"]);
    for (st, code, words) in [
        (
            "CREATE VIEW public.pv2 AS SELECT id, x FROM q",
            "42P16",
            "cannot create temporary relation in non-temporary schema",
        ),
        (
            "CREATE TABLE pfk (id int PRIMARY KEY, q_id int REFERENCES q)",
            "42P16",
            "constraints on permanent tables may reference only permanent tables",
        ),
        (
            "CREATE TEMP TABLE tfk (id int PRIMARY KEY, a_id int REFERENCES a)",
            "42P16",
            "constraints on temporary tables may reference only temporary tables",
        ),
    ] {
        assert_eq!(refused(&mut w, st), (Some(code.into()), words.into()), "{st}");
    }
    ran(&mut w, "CREATE TEMP TABLE tfk2 (id int PRIMARY KEY, q_id int REFERENCES q)");
    ran(&mut w, "INSERT INTO tfk2 VALUES (1, 1)");
    assert_eq!(refused(&mut w, "INSERT INTO tfk2 VALUES (2, 9)").0.as_deref(), Some("23503"));
    // What the file would keep naming a TEMP object is refused by name.
    for st in [
        "CREATE TABLE pdef (id int, n bigint DEFAULT nextval('ts'))",
        "CREATE FUNCTION pcount() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT count(*) FROM q; END",
    ] {
        let (_, e) = refused(&mut w, st);
        assert!(e.contains("a TEMP object of the session's"), "{st}: {e}");
    }
    // A function in pg_temp is called by that name alone.
    ran(&mut w, "CREATE FUNCTION pg_temp.tf(i int) RETURNS int LANGUAGE sql IMMUTABLE RETURN i + 100");
    let (code, e) = refused(&mut w, "SELECT tf(1)");
    assert_eq!(code.as_deref(), Some("42883"));
    assert!(e.starts_with("function tf(integer) does not exist\n"), "{e}");
    assert_eq!(printed(&mut w, "SELECT pg_temp.tf(1)"), ["101"]);
}

#[test]
fn a_temp_table_is_made_like_a_table_of_the_snail_and_none_of_the_snail_like_a_temp_one() {
    // Each answered or refused as PostgreSQL 18.6 did on 28818 (2026-12-04), R263: a TEMP table
    // LIKE a table of the snail copies it as 18.6 copies it, INCLUDING ALL its keys and indexes; a
    // table of the snail LIKE a TEMP one is refused by name, where 18.6 makes it.
    let ddl = format!("{DDL}\nCREATE UNIQUE INDEX a_ln ON a (lower(name));");
    let path = written_apart("temp-like", &[ddl.as_str()]).remove(0);
    let mut w = Snail::open_writing(&path).unwrap();
    ran(&mut w, "CREATE TEMP TABLE t2 (LIKE a)");
    ran(&mut w, "INSERT INTO t2 VALUES (1, 2, 'x'), (2, NULL, NULL)");
    assert_eq!(printed(&mut w, "SELECT * FROM t2 ORDER BY id"), ["1|2|x", "2||"]);
    assert_eq!(
        printed(
            &mut w,
            "SELECT attname, format_type(atttypid, atttypmod), attnotnull FROM pg_attribute \
             WHERE attrelid = 't2'::regclass AND attnum > 0 ORDER BY attnum"
        ),
        ["id|integer|t", "g|integer|f", "name|text|f"]
    );
    let (code, words) = refused(&mut w, "INSERT INTO t2 VALUES (NULL, 1, 'y')");
    assert_eq!(code.as_deref(), Some("23502"), "{words}");
    assert!(words.starts_with(
        "null value in column \"id\" of relation \"t2\" violates not-null constraint"
    ), "{words}");
    ran(&mut w, "INSERT INTO t2 VALUES (1, 3, 'z')");
    assert_eq!(printed(&mut w, "SELECT count(*) FROM t2"), ["3"]);
    ran(&mut w, "CREATE TEMP TABLE t3 (LIKE a INCLUDING ALL)");
    ran(&mut w, "INSERT INTO t3 VALUES (1, 2, 'x')");
    for (st, constraint) in [
        ("INSERT INTO t3 VALUES (1, 3, 'y')", "t3_pkey"),
        ("INSERT INTO t3 VALUES (2, 3, 'X')", "t3_lower_idx"),
    ] {
        let (code, words) = refused(&mut w, st);
        assert_eq!(code.as_deref(), Some("23505"), "{st}: {words}");
        assert!(words.starts_with(&format!(
            "duplicate key value violates unique constraint \"{constraint}\""
        )), "{st}: {words}");
    }
    assert_eq!(printed(&mut w, "SELECT count(*) FROM t3"), ["1"]);
    assert_eq!(
        refused(&mut w, "CREATE TEMP TABLE t4 (w int, LIKE b)"),
        (Some("42701".into()), "column \"w\" specified more than once".into())
    );
    ran(&mut w, "CREATE TEMP TABLE t6 (LIKE b EXCLUDING ALL, z text DEFAULT 'q')");
    ran(&mut w, "INSERT INTO t6 (id) VALUES (7)");
    assert_eq!(printed(&mut w, "SELECT * FROM t6"), ["7|||q"]);
    ran(&mut w, "CREATE TEMP TABLE tt (a int NOT NULL, b text)");
    let (_, words) = refused(&mut w, "CREATE TABLE q (LIKE tt)");
    assert!(words.contains("it names tt, a TEMP object of the session's"), "{words}");
    ran(&mut w, "CREATE TEMP TABLE t5 (LIKE tt)");
    ran(&mut w, "INSERT INTO t5 VALUES (1, 'a')");
    assert_eq!(printed(&mut w, "SELECT * FROM t5"), ["1|a"]);
}

/// A materialized view over a TEMP table or a TEMP view is refused as 18.6 refuses it (0A000,
/// `analyze.c:3206`), nothing made; over the file's tables it is made.
#[test]
fn a_materialized_view_over_a_temp_relation_is_refused_as_postgresql_refuses_it() {
    let mut w = session("temp-matview");
    ran(&mut w, "CREATE TEMP TABLE x (id int PRIMARY KEY)");
    ran(&mut w, "CREATE TEMP VIEW vx AS SELECT id FROM x");
    for st in [
        "CREATE MATERIALIZED VIEW mvx AS SELECT id FROM x",
        "CREATE MATERIALIZED VIEW mvv AS SELECT id FROM vx",
    ] {
        assert_eq!(
            refused(&mut w, st),
            (
                Some("0A000".into()),
                "materialized views must not use temporary tables or views".into()
            ),
            "{st}"
        );
    }
    ran(&mut w, "CREATE MATERIALIZED VIEW mva AS SELECT id FROM a");
    assert_eq!(printed(&mut w, "SELECT id FROM mva ORDER BY id"), ["1", "2", "3"]);
    assert_eq!(
        printed(&mut w, "SELECT count(*) FROM pg_class WHERE relname IN ('mvx', 'mvv')"),
        ["0"]
    );
}

#[test]
fn the_catalog_shows_the_sessions_temp_schema_and_its_objects_as_postgresql_does() {
    let mut w = session("temp-catalog");
    assert_eq!(
        printed(&mut w, "SELECT pg_my_temp_schema(), pg_is_other_temp_schema(pg_my_temp_schema()), current_schemas(true)"),
        ["0|f|{pg_catalog,public}"]
    );
    ran(&mut w, "CREATE TEMP TABLE k (id int PRIMARY KEY, v text)");
    assert_eq!(
        printed(&mut w, "SELECT pg_my_temp_schema()::regnamespace::text ~ '^pg_temp_[0-9]+$', pg_is_other_temp_schema(pg_my_temp_schema()), current_schemas(true)::text ~ '^\\{pg_temp_[0-9]+,pg_catalog,public\\}$', current_schemas(false), current_schema()"),
        ["t|f|t|{public}|public"]
    );
    assert_eq!(
        printed(&mut w, "SELECT relname, relpersistence, relkind FROM pg_class WHERE relnamespace = pg_my_temp_schema() ORDER BY relname"),
        ["k|t|r", "k_pkey|t|i"]
    );
    assert_eq!(
        printed(&mut w, "SELECT nspname = pg_my_temp_schema()::regnamespace::text FROM pg_namespace WHERE oid = pg_my_temp_schema()"),
        ["t"]
    );
    assert_eq!(
        printed(&mut w, "SELECT table_name, table_type FROM information_schema.tables WHERE table_name IN ('a', 'k') ORDER BY 1"),
        ["a|BASE TABLE", "k|LOCAL TEMPORARY"]
    );
    // A TEMP object's OID lies above the file's, from the top of the space down.
    assert_eq!(
        printed(&mut w, "SELECT 'k'::regclass::oid > 'a'::regclass::oid, 'k'::regclass::oid::bigint > 4294000000, 'k'::regclass::text, 'pg_temp.k'::regclass::text"),
        ["t|t|k|k"]
    );
    ran(&mut w, "SET search_path = pg_temp, public");
    ran(&mut w, "CREATE TABLE made1 (id int)");
    assert_eq!(
        printed(&mut w, "SELECT relpersistence FROM pg_class WHERE relname = 'made1'"),
        ["t"]
    );
    assert_eq!(
        printed(&mut w, "SELECT current_schema() ~ '^pg_temp_', current_schemas(true)::text ~ '^\\{pg_catalog,pg_temp_[0-9]+,public\\}$'"),
        ["t|t"]
    );
}

#[test]
fn a_snail_opened_to_read_makes_temp_tables_and_never_writes_its_file() {
    let path = written_apart("temp-read", &[DDL]).remove(0);
    {
        let mut w = Snail::open_writing(&path).unwrap();
        w.execute("INSERT INTO a VALUES (1, 10, 'x'), (2, 20, 'y'), (3, 30, 'z')").unwrap();
    }
    let before = std::fs::read(&path).unwrap();
    let mut r = Snail::open(&path).unwrap();
    ran(&mut r, "CREATE TEMP TABLE q (id int, n text)");
    ran(&mut r, "INSERT INTO q SELECT id, name FROM a WHERE id > 1");
    ran(&mut r, "UPDATE q SET n = upper(n)");
    let (b, _) = r.ask("SELECT q.n, a.g FROM q JOIN a USING (id) ORDER BY 1", None).unwrap();
    assert_eq!(bag(&b), [[Some("Y".to_string()), Some("20".to_string())], [Some("Z".to_string()), Some("30".to_string())]]);
    let (_, e) = refused(&mut r, "INSERT INTO a VALUES (4, 40, 'w')");
    assert!(e.contains("opened to read"), "{e}");
    drop(r);
    assert!(std::fs::read(&path).unwrap() == before, "the snail's own file was written");
}

#[test]
fn snails_opened_together_make_one_temp_snail_beside_them() {
    let mut w = writing_together(
        "temp-together",
        &[DDL, "CREATE SCHEMA s; CREATE TABLE s.z (id integer PRIMARY KEY, a_id integer)"],
    );
    ran(&mut w, "INSERT INTO a VALUES (1, 10, 'x'), (2, 20, 'y')");
    ran(&mut w, "INSERT INTO s.z VALUES (7, 1), (8, 2)");
    ran(&mut w, "CREATE TEMP TABLE q AS SELECT z.id, a.name FROM s.z JOIN a ON a.id = z.a_id");
    assert_eq!(printed(&mut w, "SELECT * FROM q ORDER BY id"), ["7|x", "8|y"]);
    ran(&mut w, "BEGIN");
    ran(&mut w, "DELETE FROM q WHERE id = 7");
    ran(&mut w, "INSERT INTO s.z VALUES (9, 2)");
    ran(&mut w, "COMMIT");
    assert_eq!(printed(&mut w, "SELECT count(*) FROM q, s.z"), ["3"]);
    assert_eq!(
        printed(&mut w, "SELECT count(*) FROM pg_class WHERE relnamespace = pg_my_temp_schema()"),
        ["1"]
    );
}

#[test]
fn a_temp_index_s_definition_names_the_session_s_temp_schema_as_pg_temp() {
    let mut w = session("temp-indexdef");
    ran(&mut w, "CREATE TEMP TABLE x9 (id int PRIMARY KEY, a text)");
    ran(&mut w, "CREATE INDEX x9_a ON x9 (a)");
    assert_eq!(
        printed(&mut w, "SELECT indexdef FROM pg_indexes WHERE tablename = 'x9' ORDER BY indexname"),
        [
            "CREATE INDEX x9_a ON pg_temp.x9 USING btree (a)",
            "CREATE UNIQUE INDEX x9_pkey ON pg_temp.x9 USING btree (id)"
        ]
    );
    assert_eq!(
        printed(&mut w, "SELECT pg_get_indexdef('x9_a'::regclass)"),
        ["CREATE INDEX x9_a ON pg_temp.x9 USING btree (a)"]
    );
    assert_eq!(
        printed(&mut w, "SELECT pg_get_indexdef('x9_a'::regclass, 0, true)"),
        ["CREATE INDEX x9_a ON x9 USING btree (a)"]
    );
}

// A function's body names `a` bare: called in a FROM, it reads the relation the call's search path
// finds, another snail's or the session's TEMP table, as 18.6 reads it at each call (2026-12-14,
// `tmp/p35l/t451.sql`, answers `t451.pg`, `public` there `p`).
#[test]
fn a_call_in_from_reads_the_relation_its_path_finds_in_another_snail_or_temp() {
    let mut w = writing_together(
        "temp-from-call",
        &[DDL, "CREATE SCHEMA s; CREATE TABLE s.a (id integer PRIMARY KEY, g integer)"],
    );
    ran(&mut w, "INSERT INTO a VALUES (1, 10, 'x'), (2, 20, 'y'), (3, 30, 'z')");
    ran(&mut w, "INSERT INTO s.a VALUES (1, 40), (2, 50)");
    for st in [
        "CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT g FROM a ORDER BY id'",
        "CREATE FUNCTION fs() RETURNS SETOF int LANGUAGE sql AS 'SELECT g FROM a ORDER BY id'",
        "CREATE FUNCTION fst() RETURNS SETOF int LANGUAGE sql STABLE AS 'SELECT g FROM a ORDER BY id'",
    ] {
        ran(&mut w, st);
    }
    assert_eq!(printed(&mut w, "SELECT * FROM fs()"), ["10", "20", "30"]);
    ran(&mut w, "SET search_path = s, public");
    assert_eq!(printed(&mut w, "SELECT f()"), ["40"]);
    for st in ["SELECT * FROM fs()", "SELECT * FROM fst()", "SELECT x FROM fst() x"] {
        assert_eq!(printed(&mut w, st), ["40", "50"], "{st}");
    }
    assert_eq!(printed(&mut w, "SELECT * FROM public.fs() WHERE fs > 40"), ["50"]);
    ran(&mut w, "SET search_path = public");
    assert_eq!(printed(&mut w, "SELECT * FROM fst()"), ["10", "20", "30"]);
    ran(&mut w, "CREATE TEMP TABLE a (id int, g numeric)");
    ran(&mut w, "INSERT INTO a VALUES (1, 5.7), (2, 6.2)");
    assert_eq!(printed(&mut w, "SELECT f()"), ["6"]);
    for st in ["SELECT * FROM fs()", "SELECT * FROM fst()", "SELECT x FROM fst() x"] {
        assert_eq!(printed(&mut w, st), ["6", "6"], "{st}");
    }
    ran(&mut w, "DROP TABLE a");
    assert_eq!(printed(&mut w, "SELECT * FROM fst()"), ["10", "20", "30"]);
}

// A checked body over `a` bare, the call's path finding another snail's or the session's TEMP `a`
// of a text column: refused as 18.6's planner refuses it as it inlines the call, a body in a select
// list as it reads it again, one in a FROM held to what it returns (2026-12-14,
// `tmp/p35l/t450.sql`, answers `t450.pg`, `public` there `p`).
#[test]
fn a_checked_body_is_read_again_where_its_path_finds_another_snail_s_or_a_temp_relation() {
    let mut w = writing_together(
        "temp-body-again",
        &[DDL, "CREATE SCHEMA s; CREATE TABLE s.a (id integer PRIMARY KEY, g text)"],
    );
    ran(&mut w, "INSERT INTO a VALUES (1, 10, 'x'), (2, 20, 'y'), (3, 30, 'z')");
    ran(&mut w, "INSERT INTO s.a VALUES (1, '5')");
    ran(&mut w, "CREATE FUNCTION h() RETURNS int LANGUAGE sql AS 'SELECT g + 1 FROM a ORDER BY id'");
    ran(
        &mut w,
        "CREATE FUNCTION fst() RETURNS SETOF int LANGUAGE sql STABLE AS 'SELECT g FROM a ORDER BY id'",
    );
    assert_eq!(printed(&mut w, "SELECT h()"), ["11"]);
    assert_eq!(printed(&mut w, "SELECT * FROM fst()"), ["10", "20", "30"]);
    let operator = "operator does not exist: text + integer\nLINE 1: SELECT g + 1 FROM a ORDER BY id\n\
                    \x20                ^\nHINT:  No operator matches the given name and argument \
                    types. You might need to add explicit type casts.\nQUERY:  SELECT g + 1 FROM a \
                    ORDER BY id\nCONTEXT:  SQL function \"h\" during inlining";
    let returned = "return type mismatch in function declared to return integer\nDETAIL:  Actual \
                    return type is text.\nCONTEXT:  SQL function \"fst\" during inlining";
    let both = |w: &mut warren_snail::read::Snails| {
        assert_eq!(refused(w, "SELECT h()"), (Some("42883".into()), operator.into()));
        assert_eq!(refused(w, "SELECT * FROM fst()"), (Some("42P13".into()), returned.into()));
    };
    ran(&mut w, "SET search_path = s, public");
    both(&mut w);
    ran(&mut w, "SET search_path = public");
    ran(&mut w, "CREATE TEMP TABLE a (id int, g text)");
    ran(&mut w, "INSERT INTO a VALUES (1, '7')");
    both(&mut w);
    ran(&mut w, "DROP TABLE a");
    assert_eq!(printed(&mut w, "SELECT h()"), ["11"]);
}
