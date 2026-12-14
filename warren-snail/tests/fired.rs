//! A table's triggers fired as 18.6's trigger manager fires them, over the three built-in
//! functions the snail runs: BEFORE and AFTER, a row's and the statement's, WHEN and UPDATE OF,
//! in the order of their names, as the session's replication role enables them, constraint
//! triggers deferred to the commit or to SET CONSTRAINTS, TRUNCATE's, ON CONFLICT's and a foreign
//! key's actions'. Every expected row and refusal was given by 18.6 after the same statements.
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
    let path = tmp(&format!("fired-{name}.snail"));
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
fn a_before_row_trigger_suppresses_an_update_and_makes_a_tsvector_as_18_6_does() {
    let mut w = session("before");
    rows(&mut w, "CREATE TRIGGER z BEFORE UPDATE ON t FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()");
    assert!(rows(&mut w, "UPDATE t SET a = a RETURNING id").is_empty());
    assert_eq!(rows(&mut w, "UPDATE t SET a = 'x' WHERE id = 1 RETURNING id, a"), ["1|x"]);
    assert_eq!(rows(&mut w, "UPDATE t SET n = 1.00 WHERE id = 1 RETURNING id, n"), ["1|1.00"]);
    assert!(rows(&mut w, "UPDATE t SET n = 2 WHERE id = 2 RETURNING id, n").is_empty());
    assert_eq!(rows(&mut w, "WITH w AS (UPDATE t SET b = b RETURNING 1) SELECT count(*) FROM w"), ["0"]);
    assert_eq!(rows(&mut w, "SELECT id, a, n FROM t ORDER BY id"), ["1|x|1.00", "2|b|2"]);
    rows(&mut w, "DROP TRIGGER z ON t");
    rows(&mut w, "CREATE TRIGGER tv BEFORE INSERT OR UPDATE ON t FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger(v, 'pg_catalog.english', a, b)");
    assert_eq!(
        rows(&mut w, "INSERT INTO t VALUES (3, 'Running quickly', 'the cats', NULL, 3) RETURNING v"),
        ["'cat':4 'quick':2 'run':1"]
    );
    assert_eq!(rows(&mut w, "UPDATE t SET a = 'jumping' WHERE id = 1 RETURNING v"), ["'dog':3 'jump':1"]);
    assert_eq!(rows(&mut w, "UPDATE t SET n = 5 WHERE id = 2 RETURNING v"), [""]);
    assert_eq!(rows(&mut w, "UPDATE t SET v = 'x' WHERE id = 2 RETURNING v"), ["'x'"]);
    assert_eq!(rows(&mut w, "UPDATE t SET b = NULL, a = NULL WHERE id = 3 RETURNING v::text = ''"), ["t"]);
    rows(&mut w, "CREATE TRIGGER tc BEFORE INSERT OR UPDATE ON u FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger_column(v, c, body)");
    assert_eq!(
        rows(&mut w, "INSERT INTO u VALUES (2, 'simple', 'Running fast', NULL) RETURNING v"),
        ["'fast':2 'running':1"]
    );
    assert_eq!(rows(&mut w, "UPDATE u SET body = body WHERE id = 1 RETURNING v"), ["'fast':2 'run':1"]);
    assert_eq!(
        refused(&mut w, "INSERT INTO u VALUES (3, NULL, 'x', NULL)"),
        said("22004", "configuration column \"c\" must not be null")
    );
    // A NOT NULL is checked on the row the trigger hands on.
    rows(&mut w, "CREATE TRIGGER kv BEFORE INSERT ON k FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger(v, 'pg_catalog.simple', a)");
    assert_eq!(rows(&mut w, "INSERT INTO k VALUES (1, 'Hello there', NULL) RETURNING v"), ["'hello':1 'there':2"]);
    // WHEN, UPDATE OF and the order of names.
    rows(&mut w, "DROP TRIGGER tv ON t");
    rows(&mut w, "CREATE TRIGGER o BEFORE UPDATE OF b ON t FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger(v, 'pg_catalog.simple', a, b)");
    assert_eq!(rows(&mut w, "UPDATE t SET a = 'zz' WHERE id = 1 RETURNING v"), ["'dog':3 'jump':1"]);
    assert_eq!(rows(&mut w, "UPDATE t SET b = 'yy' WHERE id = 1 RETURNING v"), ["'yy':2 'zz':1"]);
    rows(&mut w, "DROP TRIGGER o ON t");
    rows(&mut w, "CREATE TRIGGER bw BEFORE INSERT ON t FOR EACH ROW WHEN (new.id > 5) EXECUTE FUNCTION tsvector_update_trigger(v, 'pg_catalog.simple', a)");
    assert_eq!(
        rows(&mut w, "INSERT INTO t VALUES (4, 'four', NULL, NULL, 0), (6, 'six', NULL, NULL, 0) RETURNING id, v"),
        ["4|", "6|'six':1"]
    );
    rows(&mut w, "DELETE FROM t WHERE id > 2");
    rows(&mut w, "UPDATE t SET v = NULL");
    rows(&mut w, "CREATE TRIGGER a_sup BEFORE UPDATE ON t FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()");
    rows(&mut w, "CREATE TRIGGER b_tsv BEFORE UPDATE ON t FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger(v, 'pg_catalog.simple', a)");
    assert!(rows(&mut w, "UPDATE t SET a = a RETURNING id, v").is_empty());
    rows(&mut w, "ALTER TRIGGER a_sup ON t RENAME TO c_sup");
    let mut met = rows(&mut w, "UPDATE t SET a = a RETURNING id, v");
    met.sort();
    assert_eq!(met, ["1|'zz':1", "2|'b':1"]);
    assert!(rows(&mut w, "UPDATE t SET a = a RETURNING id, v").is_empty());
}

#[test]
fn a_trigger_fired_at_a_time_its_function_refuses_is_refused_in_its_words() {
    let mut w = session("refused");
    let cases: &[(&str, &str, (&str, &str))] = &[
        ("BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()",
         "INSERT INTO t VALUES (4, 'x', 'y', NULL, 0)",
         ("39P01", "suppress_redundant_updates_trigger: must be called on update")),
        ("AFTER UPDATE ON t FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()",
         "UPDATE t SET a = 'q' WHERE id = 1",
         ("39P01", "suppress_redundant_updates_trigger: must be called before update")),
        ("BEFORE UPDATE ON t FOR EACH STATEMENT EXECUTE FUNCTION suppress_redundant_updates_trigger()",
         "UPDATE t SET a = 'q' WHERE id = 99",
         ("39P01", "suppress_redundant_updates_trigger: must be called for each row")),
        ("AFTER INSERT ON t FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger(v, 'pg_catalog.english', a)",
         "INSERT INTO t VALUES (4, 'x', 'y', NULL, 0)",
         ("XX000", "tsvector_update_trigger: must be fired BEFORE event")),
        ("BEFORE DELETE ON t FOR EACH STATEMENT EXECUTE FUNCTION tsvector_update_trigger(v, 'pg_catalog.english', a)",
         "DELETE FROM t WHERE id = 99",
         ("XX000", "tsvector_update_trigger: must be fired for row")),
        ("BEFORE DELETE ON t FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger(v, 'pg_catalog.english', a)",
         "DELETE FROM t WHERE id = 2",
         ("XX000", "tsvector_update_trigger: must be fired for INSERT or UPDATE")),
        ("AFTER UPDATE ON t REFERENCING NEW TABLE AS nn FOR EACH STATEMENT EXECUTE FUNCTION suppress_redundant_updates_trigger()",
         "UPDATE t SET a = 'q' WHERE id = 99",
         ("39P01", "suppress_redundant_updates_trigger: must be called before update")),
        ("BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger(v, 'english', a)",
         "INSERT INTO t VALUES (4, 'x', 'y', NULL, 0)",
         ("22023", "text search configuration name \"english\" must be schema-qualified")),
        ("BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger(nope, 'pg_catalog.english', a)",
         "INSERT INTO t VALUES (4, 'x', 'y', NULL, 0)",
         ("42703", "tsvector column \"nope\" does not exist")),
        ("BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger(a, 'pg_catalog.english', a)",
         "INSERT INTO t VALUES (4, 'x', 'y', NULL, 0)",
         ("42804", "column \"a\" is not of tsvector type")),
        ("BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger(v, 'pg_catalog.english', n)",
         "INSERT INTO t VALUES (4, 'x', 'y', NULL, 0)",
         ("42804", "column \"n\" is not of a character type")),
        ("BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger(v, 'pg_catalog.english')",
         "INSERT INTO t VALUES (4, 'x', 'y', NULL, 0)",
         ("XX000", "tsvector_update_trigger: arguments must be tsvector_field, ts_config, text_field1, ...)")),
        ("BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger(v, 'pg_catalog.english', zz)",
         "INSERT INTO t VALUES (4, 'x', 'y', NULL, 0)",
         ("42703", "column \"zz\" does not exist")),
        ("BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger(v, 'pg_catalog.nope', a)",
         "INSERT INTO t VALUES (4, 'x', 'y', NULL, 0)",
         ("42704", "text search configuration \"pg_catalog.nope\" does not exist")),
        ("BEFORE INSERT ON u FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger_column(v, body, body)",
         "INSERT INTO u VALUES (4, 'simple', 'x', NULL)",
         ("42804", "column \"body\" is not of regconfig type")),
        ("BEFORE INSERT ON u FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger_column(v, cc, body)",
         "INSERT INTO u VALUES (4, 'simple', 'x', NULL)",
         ("42703", "configuration column \"cc\" does not exist")),
        ("BEFORE TRUNCATE ON f FOR EACH STATEMENT EXECUTE FUNCTION suppress_redundant_updates_trigger()",
         "TRUNCATE f",
         ("39P01", "suppress_redundant_updates_trigger: must be called on update")),
        ("AFTER DELETE ON f FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()",
         "DELETE FROM p WHERE id = 1",
         ("39P01", "suppress_redundant_updates_trigger: must be called on update")),
        ("AFTER DELETE ON f FOR EACH STATEMENT EXECUTE FUNCTION suppress_redundant_updates_trigger()",
         "DELETE FROM p WHERE id = 1",
         ("39P01", "suppress_redundant_updates_trigger: must be called on update")),
        ("BEFORE UPDATE ON f FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger(v, 'pg_catalog.simple', a)",
         "UPDATE p SET id = 3 WHERE id = 2",
         ("42703", "tsvector column \"v\" does not exist")),
    ];
    for (i, (made, written, (code, words))) in cases.iter().enumerate() {
        let on = made.split(" ON ").nth(1).and_then(|s| s.split(' ').next()).expect("its table");
        rows(&mut w, &format!("CREATE TRIGGER g{i} {made}"));
        assert_eq!(refused(&mut w, written), said(code, words), "{made}");
        rows(&mut w, &format!("DROP TRIGGER g{i} ON {on}"));
    }
    // Fired on no row, a row trigger refuses nothing; WHEN false neither.
    rows(&mut w, "CREATE TRIGGER e2 AFTER UPDATE ON t FOR EACH ROW WHEN (old.a IS DISTINCT FROM new.a) EXECUTE FUNCTION suppress_redundant_updates_trigger()");
    assert!(rows(&mut w, "UPDATE t SET a = 'q' WHERE id = 99").is_empty());
    assert_eq!(rows(&mut w, "UPDATE t SET n = 9 WHERE id = 1 RETURNING id"), ["1"]);
    rows(&mut w, "DROP TRIGGER e2 ON t");
    rows(&mut w, "CREATE TRIGGER sw BEFORE INSERT ON t FOR EACH STATEMENT WHEN (false) EXECUTE FUNCTION suppress_redundant_updates_trigger()");
    assert_eq!(rows(&mut w, "INSERT INTO t VALUES (16, 'x', NULL, NULL, 0) RETURNING id"), ["16"]);
    // TRUNCATE fires no row's trigger.
    rows(&mut w, "CREATE TRIGGER fd BEFORE DELETE ON f FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()");
    rows(&mut w, "TRUNCATE f");
    assert_eq!(rows(&mut w, "SELECT count(*) FROM f"), ["0"]);
    // ON CONFLICT fires the INSERT's and, where it updates, the UPDATE's.
    rows(&mut w, "CREATE TRIGGER tv BEFORE INSERT OR UPDATE ON t FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger(v, 'pg_catalog.simple', a)");
    assert_eq!(
        rows(&mut w, "INSERT INTO t VALUES (1, 'new words', 'x', NULL, 0) ON CONFLICT (id) DO UPDATE SET a = excluded.a RETURNING id, a, v"),
        ["1|new words|'new':1 'words':2"]
    );
    rows(&mut w, "CREATE TRIGGER z BEFORE UPDATE ON t FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()");
    assert_eq!(rows(&mut w, "INSERT INTO t VALUES (2, 'b', 'x', NULL, 0) ON CONFLICT (id) DO UPDATE SET a = t.a RETURNING id"), ["2"]);
    rows(&mut w, "CREATE TRIGGER us BEFORE UPDATE ON t FOR EACH STATEMENT EXECUTE FUNCTION suppress_redundant_updates_trigger()");
    assert_eq!(rows(&mut w, "INSERT INTO t VALUES (3, 'b', 'x', NULL, 0) ON CONFLICT (id) DO NOTHING RETURNING id"), ["3"]);
    assert_eq!(
        refused(&mut w, "INSERT INTO t VALUES (3, 'b', 'x', NULL, 0) ON CONFLICT (id) DO UPDATE SET a = 'c' RETURNING id"),
        said("39P01", "suppress_redundant_updates_trigger: must be called for each row")
    );
}

#[test]
fn a_trigger_acts_as_the_replication_role_and_a_constraint_trigger_as_its_deferral_fire_it() {
    let mut w = session("roles");
    let on_update = said("39P01", "suppress_redundant_updates_trigger: must be called on update");
    rows(&mut w, "CREATE TRIGGER r1 BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()");
    rows(&mut w, "SET session_replication_role = replica");
    assert_eq!(rows(&mut w, "INSERT INTO t VALUES (5, 'x', NULL, NULL, 0) RETURNING id"), ["5"]);
    rows(&mut w, "ALTER TABLE t ENABLE REPLICA TRIGGER r1");
    assert_eq!(refused(&mut w, "INSERT INTO t VALUES (6, 'x', NULL, NULL, 0) RETURNING id"), on_update);
    rows(&mut w, "RESET session_replication_role");
    assert_eq!(rows(&mut w, "INSERT INTO t VALUES (7, 'x', NULL, NULL, 0) RETURNING id"), ["7"]);
    rows(&mut w, "ALTER TABLE t ENABLE ALWAYS TRIGGER r1");
    assert_eq!(refused(&mut w, "INSERT INTO t VALUES (8, 'x', NULL, NULL, 0) RETURNING id"), on_update);
    rows(&mut w, "ALTER TABLE t DISABLE TRIGGER r1");
    assert_eq!(rows(&mut w, "INSERT INTO t VALUES (9, 'x', NULL, NULL, 0) RETURNING id"), ["9"]);
    assert_eq!(rows(&mut w, "SELECT count(*) FROM t"), ["5"]);
    rows(&mut w, "DELETE FROM t WHERE id > 2");
    rows(&mut w, "CREATE CONSTRAINT TRIGGER c AFTER INSERT ON t DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()");
    rows(&mut w, "BEGIN");
    assert_eq!(rows(&mut w, "INSERT INTO t VALUES (9, 'x', NULL, NULL, 0) RETURNING id"), ["9"]);
    assert_eq!(rows(&mut w, "SELECT count(*) FROM t"), ["3"]);
    assert_eq!(refused(&mut w, "COMMIT"), on_update);
    rows(&mut w, "BEGIN");
    rows(&mut w, "INSERT INTO t VALUES (10, 'x', NULL, NULL, 0)");
    assert_eq!(refused(&mut w, "SET CONSTRAINTS c IMMEDIATE"), on_update);
    rows(&mut w, "ROLLBACK");
    rows(&mut w, "BEGIN");
    rows(&mut w, "INSERT INTO t VALUES (11, 'x', NULL, NULL, 0)");
    rows(&mut w, "ROLLBACK");
    rows(&mut w, "BEGIN");
    rows(&mut w, "SET CONSTRAINTS ALL IMMEDIATE");
    assert_eq!(refused(&mut w, "INSERT INTO t VALUES (12, 'x', NULL, NULL, 0)"), on_update);
    rows(&mut w, "ROLLBACK");
    rows(&mut w, "BEGIN");
    rows(&mut w, "INSERT INTO t VALUES (13, 'x', NULL, NULL, 0)");
    rows(&mut w, "SAVEPOINT s1");
    rows(&mut w, "INSERT INTO t VALUES (14, 'x', NULL, NULL, 0)");
    rows(&mut w, "ROLLBACK TO s1");
    rows(&mut w, "DELETE FROM t WHERE id = 13");
    assert_eq!(refused(&mut w, "COMMIT"), on_update);
    assert_eq!(refused(&mut w, "INSERT INTO t VALUES (15, 'x', NULL, NULL, 0)"), on_update);
    assert_eq!(rows(&mut w, "SELECT count(*) FROM t"), ["2"]);
    rows(&mut w, "CREATE CONSTRAINT TRIGGER d AFTER UPDATE ON t NOT DEFERRABLE FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger(v, 'pg_catalog.simple', a)");
    rows(&mut w, "BEGIN");
    assert_eq!(
        refused(&mut w, "UPDATE t SET a = 'r' WHERE id = 2"),
        said("XX000", "tsvector_update_trigger: must be fired BEFORE event")
    );
    rows(&mut w, "ROLLBACK");
}

#[test]
fn a_views_instead_of_trigger_takes_its_write_as_18_6_hands_it_each_row() {
    let mut w = session("instead");
    rows(&mut w, "CREATE VIEW tv AS SELECT id, a FROM t");
    rows(&mut w, "CREATE TRIGGER vi INSTEAD OF UPDATE ON tv FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()");
    assert_eq!(w.execute("UPDATE tv SET a = 'x' WHERE id = 99").unwrap().rows, 0);
    assert!(rows(&mut w, "UPDATE tv SET a = 'x' WHERE id = 99 RETURNING id, a").is_empty());
    assert_eq!(
        refused(&mut w, "UPDATE tv SET a = 'x' WHERE id = 1"),
        said("39P01", "suppress_redundant_updates_trigger: must be called before update")
    );
    assert_eq!(refused(&mut w, "UPDATE tv SET a = (1/(id-1))::text WHERE id = 1").0, Some("22012"));
    assert_eq!(rows(&mut w, "SELECT id, a FROM t ORDER BY id"), ["1|a cat", "2|b"]);
    // A DELETE no INSTEAD OF trigger takes goes through to the table.
    assert_eq!(w.execute("DELETE FROM tv WHERE id = 2").unwrap().rows, 1);
    rows(&mut w, "INSERT INTO t VALUES (2, 'b', NULL, NULL, 2)");
    rows(&mut w, "CREATE TRIGGER vt INSTEAD OF INSERT OR DELETE ON tv FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger(v, 'pg_catalog.simple', a)");
    assert_eq!(
        refused(&mut w, "INSERT INTO tv (a) VALUES ('e')"),
        said("XX000", "tsvector_update_trigger: must be fired BEFORE event")
    );
    assert_eq!(w.execute("INSERT INTO tv SELECT 6, 'z' WHERE 1 = 0").unwrap().rows, 0);
    assert_eq!(refused(&mut w, "INSERT INTO tv VALUES ('x', 'e')").0, Some("22P02"));
    assert_eq!(
        refused(&mut w, "INSERT INTO tv VALUES (1, 'e', 3)"),
        said("42601", "INSERT has more expressions than target columns")
    );
    assert_eq!(
        refused(&mut w, "INSERT INTO tv (id, a) VALUES (1)"),
        said("42601", "INSERT has more target columns than expressions")
    );
    // The view's statement triggers fire where its INSTEAD OF trigger takes the write.
    rows(&mut w, "CREATE TRIGGER vz AFTER DELETE ON tv FOR EACH STATEMENT EXECUTE FUNCTION suppress_redundant_updates_trigger()");
    assert_eq!(
        refused(&mut w, "DELETE FROM tv WHERE id = 9"),
        said("39P01", "suppress_redundant_updates_trigger: must be called on update")
    );
    rows(&mut w, "CREATE TRIGGER vw AFTER INSERT ON tv FOR EACH STATEMENT WHEN (1 = 0) EXECUTE FUNCTION suppress_redundant_updates_trigger()");
    assert_eq!(w.execute("INSERT INTO tv SELECT 6, 'z' WHERE 1 = 0").unwrap().rows, 0);
    // Under the replica role no trigger acts, and each row counts as done, nothing written.
    rows(&mut w, "DROP TRIGGER vz ON tv");
    rows(&mut w, "SET session_replication_role = replica");
    assert_eq!(rows(&mut w, "UPDATE tv SET a = 'y' WHERE id = 1 RETURNING a, id + 1"), ["y|2"]);
    assert_eq!(w.execute("UPDATE tv SET a = 'y'").unwrap().rows, 2);
    assert_eq!(rows(&mut w, "INSERT INTO tv AS w VALUES (8, 'e'), (9, 'f') RETURNING w.id"), ["8", "9"]);
    assert_eq!(rows(&mut w, "DELETE FROM tv x WHERE x.id = 2 RETURNING x.a"), ["b"]);
    assert_eq!(rows(&mut w, "SELECT id, a FROM t ORDER BY id"), ["1|a cat", "2|b"]);
    assert_eq!(refused(&mut w, "UPDATE tv SET a = (1/(id-1))::text WHERE id = 1").0, Some("22012"));
    rows(&mut w, "SET session_replication_role = origin");
    // A view no write goes through is written through its trigger.
    rows(&mut w, "CREATE VIEW tg AS SELECT a, count(*) AS n FROM t GROUP BY a");
    rows(&mut w, "CREATE TRIGGER gi INSTEAD OF DELETE ON tg FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()");
    assert_eq!(w.execute("DELETE FROM tg WHERE n > 5").unwrap().rows, 0);
    assert_eq!(
        refused(&mut w, "DELETE FROM tg"),
        said("39P01", "suppress_redundant_updates_trigger: must be called on update")
    );
    // A conditional INSTEAD rule beside the trigger: the rows it does not take go to the trigger.
    rows(&mut w, "CREATE TABLE s.log (id int, what text)");
    rows(&mut w, "CREATE RULE r AS ON UPDATE TO s.tv WHERE old.id = 1 DO INSTEAD INSERT INTO s.log VALUES (old.id, new.a)");
    assert_eq!(w.execute("UPDATE tv SET a = 'x' WHERE id = 1").unwrap().rows, 0);
    assert_eq!(rows(&mut w, "SELECT * FROM log"), ["1|x"]);
    assert_eq!(
        refused(&mut w, "UPDATE tv SET a = 'x' WHERE id = 2"),
        said("39P01", "suppress_redundant_updates_trigger: must be called before update")
    );
}

#[test]
fn an_after_row_triggers_refusal_and_a_foreign_keys_are_raised_in_18_6s_queue_order() {
    let mut w = session("queued");
    let on_update = said("39P01", "suppress_redundant_updates_trigger: must be called on update");
    let key = |t: &str, v: &str| {
        said(
            "23503",
            &format!(
                "insert or update on table \"{t}\" violates foreign key constraint \"{t}_pid_fkey\"\nDETAIL:  \
                 Key (pid)=({v}) is not present in table \"p\"."
            ),
        )
    };
    // A key's refusal names the first row queued that fails it.
    assert_eq!(refused(&mut w, "INSERT INTO f VALUES (3, 9, 0), (4, 8, 0)"), key("f", "9"));
    assert_eq!(refused(&mut w, "INSERT INTO f VALUES (3, 8, 0), (4, 9, 0)"), key("f", "8"));
    assert_eq!(refused(&mut w, "UPDATE f SET pid = 10 - id"), key("f", "9"));
    // A row's AFTER events fire by trigger name, its key's check among them; the earliest row's
    // first refusal is the statement's.
    rows(&mut w, "CREATE TRIGGER \"Aa\" AFTER INSERT ON f FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()");
    assert_eq!(refused(&mut w, "INSERT INTO f VALUES (3, 9, 0)"), on_update);
    assert_eq!(refused(&mut w, "INSERT INTO f VALUES (3, 1, 0), (4, 9, 0)"), on_update);
    assert_eq!(refused(&mut w, "INSERT INTO f VALUES (4, 9, 0), (3, 1, 0)"), on_update);
    rows(&mut w, "DROP TRIGGER \"Aa\" ON f");
    rows(&mut w, "CREATE TRIGGER zz AFTER INSERT ON f FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()");
    assert_eq!(refused(&mut w, "INSERT INTO f VALUES (3, 9, 0)"), key("f", "9"));
    assert_eq!(refused(&mut w, "INSERT INTO f VALUES (3, 1, 0), (4, 9, 0)"), on_update);
    assert_eq!(refused(&mut w, "INSERT INTO f VALUES (4, 9, 0), (3, 1, 0)"), key("f", "9"));
    rows(&mut w, "CREATE TRIGGER zw AFTER INSERT ON f FOR EACH ROW WHEN (new.id = 4) EXECUTE FUNCTION suppress_redundant_updates_trigger()");
    rows(&mut w, "DROP TRIGGER zz ON f");
    assert_eq!(refused(&mut w, "INSERT INTO f VALUES (3, 9, 0), (4, 1, 0)"), key("f", "9"));
    assert_eq!(refused(&mut w, "INSERT INTO f VALUES (4, 1, 0), (3, 9, 0)"), on_update);
    rows(&mut w, "DROP TRIGGER zw ON f");
    // Deferred, a constraint trigger's events and a key's fire at the commit, or at SET
    // CONSTRAINTS, in the order the statements queued them.
    rows(&mut w, "CREATE TABLE g (id int PRIMARY KEY, pid int REFERENCES p (id) DEFERRABLE INITIALLY DEFERRED)");
    rows(&mut w, "CREATE CONSTRAINT TRIGGER zz AFTER INSERT ON g DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()");
    let deferred = |w: &mut Snail, inserts: &[&str], last: &str| {
        rows(w, "BEGIN");
        for i in inserts {
            rows(w, i);
        }
        let r = refused(w, last);
        if last != "COMMIT" {
            rows(w, "ROLLBACK");
        }
        r
    };
    let (a, b) = ("INSERT INTO g VALUES (3, 9)", "INSERT INTO g VALUES (4, 1)");
    assert_eq!(deferred(&mut w, &[a, b], "COMMIT"), key("g", "9"));
    assert_eq!(deferred(&mut w, &[b, a], "COMMIT"), on_update);
    assert_eq!(deferred(&mut w, &["INSERT INTO g VALUES (4, 1), (3, 9)"], "COMMIT"), on_update);
    assert_eq!(deferred(&mut w, &["INSERT INTO g VALUES (3, 9), (4, 1)"], "COMMIT"), key("g", "9"));
    assert_eq!(deferred(&mut w, &[a, b], "SET CONSTRAINTS ALL IMMEDIATE"), key("g", "9"));
    assert_eq!(deferred(&mut w, &[b, a], "SET CONSTRAINTS ALL IMMEDIATE"), on_update);
    assert_eq!(deferred(&mut w, &[b, a], "SET CONSTRAINTS zz IMMEDIATE"), on_update);
    assert_eq!(deferred(&mut w, &[a, b], "SET CONSTRAINTS g_pid_fkey IMMEDIATE"), key("g", "9"));
    assert_eq!(
        deferred(&mut w, &["INSERT INTO g VALUES (3, 1)", "DELETE FROM p WHERE id = 1", "INSERT INTO g VALUES (4, 2)"], "COMMIT"),
        key("g", "1")
    );
    rows(&mut w, "DROP TRIGGER zz ON g");
    rows(&mut w, "CREATE CONSTRAINT TRIGGER \"Aa\" AFTER INSERT ON g DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()");
    assert_eq!(deferred(&mut w, &[a], "COMMIT"), on_update);
}

#[test]
fn a_write_on_a_view_over_a_view_holding_an_instead_of_trigger_is_handed_to_it_as_18_6_hands_it() {
    let mut w = session("instead-under");
    rows(&mut w, "CREATE VIEW tv AS SELECT id, a FROM t");
    rows(&mut w, "CREATE TRIGGER vi INSTEAD OF INSERT OR UPDATE OR DELETE ON tv FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()");
    rows(&mut w, "CREATE VIEW tvv AS SELECT id, a FROM tv");
    let on_update = said("39P01", "suppress_redundant_updates_trigger: must be called on update");
    assert_eq!(refused(&mut w, "INSERT INTO tvv VALUES (1, 'y')"), on_update);
    assert_eq!(w.execute("UPDATE tvv SET a = 'x' WHERE id = 9").unwrap().rows, 0);
    assert_eq!(
        refused(&mut w, "UPDATE tvv SET a = 'x' WHERE id = 1"),
        said("39P01", "suppress_redundant_updates_trigger: must be called before update")
    );
    assert_eq!(w.execute("DELETE FROM tvv WHERE id = 9").unwrap().rows, 0);
    assert_eq!(refused(&mut w, "DELETE FROM tvv WHERE id = 1"), on_update);
    // Renamed and narrowed columns, the view's WHERE kept.
    rows(&mut w, "DROP VIEW tvv");
    rows(&mut w, "CREATE VIEW tvv AS SELECT a AS aa, id AS k FROM tv WHERE id > 1");
    assert_eq!(w.execute("UPDATE tvv SET aa = 'q' WHERE k = 1").unwrap().rows, 0);
    assert_eq!(
        refused(&mut w, "UPDATE tvv SET aa = 'q' RETURNING k, aa"),
        said("39P01", "suppress_redundant_updates_trigger: must be called before update")
    );
    assert_eq!(rows(&mut w, "SELECT id, a FROM t ORDER BY id"), ["1|a cat", "2|b"]);
}
