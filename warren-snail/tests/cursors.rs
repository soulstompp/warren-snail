//! WHERE CURRENT OF a cursor declared without FOR UPDATE or SHARE, taken only where the cursor's
//! rows come along one of its table's orders, forward or backward, as PostgreSQL 18.6's plan reads
//! them by a scan; where its ORDER BY is no order's, refused in 18.6's words, as its plan sorts.
//! A relation a cursor still reads refused the DDL 18.6 refuses on one an active query holds open.
//! Every answer and refusal is 18.6's over the same statements. A snail writes on its own only with
//! `standalone`, as `tests/ddl.rs`.
#![cfg(feature = "standalone")]

mod weather;

use std::path::PathBuf;
use warren_snail::catalog::Catalog;
use warren_snail::read::Snail;
use weather::{tmp, write};

const DDL: &str = "CREATE SCHEMA w;
     CREATE TABLE w.t (id integer PRIMARY KEY, b text, c integer);
     CREATE INDEX t_c ON w.t (c);
     CREATE INDEX t_cd ON w.t (c DESC, b);
     CREATE TABLE w.n (a integer NOT NULL, b text);";

fn declared(name: &str) -> PathBuf {
    let path = tmp(&format!("cursors-{name}.snail"));
    write(&path, &Catalog::parse(DDL).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for sql in [
        "INSERT INTO w.t VALUES (1, 'x', 10), (2, 'y', 20), (3, 'z', 30)",
        "INSERT INTO w.n VALUES (1, 'x'), (2, 'y')",
    ] {
        w.execute(sql).unwrap();
    }
    path
}

/// 18.6's refusal of WHERE CURRENT OF a cursor its plan sorts, on the table the write names.
fn refused(table: &str) -> Result<String, String> {
    Err(format!(
        "cursor \"k\" is not a simply updatable scan of table \"{table}\""
    ))
}

/// The rows a write through a cursor's question returns, FETCH 1 taken first where `fetched`, or
/// its refusal; the transaction rolled back.
fn current(w: &mut Snail, question: &str, fetched: bool, write: &str) -> Result<String, String> {
    w.execute("BEGIN").unwrap();
    w.execute(&format!("DECLARE k CURSOR FOR {question}"))
        .unwrap_or_else(|e| panic!("{question}: {e}"));
    if fetched {
        w.execute("FETCH 1 FROM k").unwrap();
    }
    let got = w.execute(write).map_err(|e| e.to_string()).map(|d| {
        let b = d.answer.expect("RETURNING's rows");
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
            .join(",")
    });
    w.execute("ROLLBACK").unwrap();
    got
}

const UPDATE: &str = "UPDATE w.t SET b = 'u' WHERE CURRENT OF k RETURNING *";

#[test]
fn a_cursor_without_for_update_is_current_only_along_an_order() {
    let path = declared("along");
    let mut w = Snail::open_writing(&path).unwrap();
    let taken = |row: &str| Ok(row.to_string());
    for (question, got) in [
        // Along the primary key, forward and backward, and by the select list's place.
        ("SELECT * FROM w.t ORDER BY id", taken("1|u|10")),
        ("SELECT * FROM w.t ORDER BY id DESC", taken("3|u|30")),
        ("SELECT * FROM w.t ORDER BY 1 DESC", taken("3|u|30")),
        ("SELECT * FROM w.t t ORDER BY t.id", taken("1|u|10")),
        ("SELECT * FROM w.t ORDER BY (id) DESC", taken("3|u|30")),
        // Along an index, forward and backward, and along one of two levels.
        ("SELECT * FROM w.t ORDER BY c", taken("1|u|10")),
        ("SELECT * FROM w.t ORDER BY c DESC", taken("3|u|30")),
        ("SELECT * FROM w.t ORDER BY c DESC, b", taken("3|u|30")),
        ("SELECT * FROM w.t ORDER BY c LIMIT 2", taken("1|u|10")),
        // A name the select list gives reads its item: `id` here is the table's b, and `b` its id.
        ("SELECT b AS id, id AS b FROM w.t ORDER BY b DESC", taken("3|u|30")),
        ("SELECT b AS id FROM w.t ORDER BY id DESC", refused("t")),
        // No order gives them: a column no index leads, a NULLs' place, a level past the key, an
        // expression.
        ("SELECT * FROM w.t ORDER BY b", refused("t")),
        ("SELECT * FROM w.t ORDER BY id NULLS FIRST", refused("t")),
        ("SELECT * FROM w.t ORDER BY id, b", refused("t")),
        ("SELECT * FROM w.t ORDER BY id + 0", refused("t")),
        // FOR UPDATE finds the row it locked, whatever the order.
        ("SELECT * FROM w.t ORDER BY b FOR UPDATE", taken("1|u|10")),
    ] {
        assert_eq!(current(&mut w, question, true, UPDATE), got, "{question}");
    }
    // The order is read before the cursor's place, as 18.6 reads its plan first.
    let sorted = "SELECT * FROM w.t ORDER BY b";
    assert_eq!(current(&mut w, sorted, false, UPDATE), refused("t"));
    let delete = "DELETE FROM w.t WHERE CURRENT OF k RETURNING *";
    assert_eq!(current(&mut w, sorted, true, delete), refused("t"));
    let swapped = "SELECT b AS id, id AS b FROM w.t ORDER BY b DESC";
    let set_c = "UPDATE w.t SET c = 99 WHERE CURRENT OF k RETURNING *";
    assert_eq!(current(&mut w, swapped, true, set_c), taken("3|z|99"));
    // A table with no key is laid out along every column it orders, an order no index of 18.6's is.
    let keyless = "UPDATE w.n SET b = 'u' WHERE CURRENT OF k RETURNING *";
    assert_eq!(
        current(&mut w, "SELECT * FROM w.n ORDER BY a", true, keyless),
        refused("n")
    );
    assert_eq!(
        current(&mut w, "SELECT * FROM w.n", true, keyless),
        taken("1|u")
    );
    // Refused as an invalid cursor state, 18.6's SQLSTATE.
    w.execute("BEGIN").unwrap();
    w.execute(&format!("DECLARE k CURSOR FOR {sorted}")).unwrap();
    w.execute("FETCH 1 FROM k").unwrap();
    let e = w.execute(UPDATE).unwrap_err();
    assert_eq!(e.sqlstate(), Some("24000"), "{e}");
    w.execute("ROLLBACK").unwrap();
}

const READ: &str = "CREATE SCHEMA w;
     CREATE TABLE w.p (id integer PRIMARY KEY, a integer);
     CREATE TABLE w.c (id integer PRIMARY KEY, pid integer,
         CONSTRAINT c_p FOREIGN KEY (pid) REFERENCES w.p);
     CREATE TABLE w.s (id integer PRIMARY KEY);
     CREATE SEQUENCE w.q;
     CREATE VIEW w.v AS SELECT * FROM w.p;
     CREATE VIEW w.vv AS SELECT * FROM w.v;";

fn read_by_cursors(name: &str) -> PathBuf {
    let path = tmp(&format!("cursors-{name}.snail"));
    write(&path, &Catalog::parse(READ).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for sql in ["INSERT INTO w.p VALUES (1, 1), (2, 2)", "INSERT INTO w.s VALUES (1)"] {
        w.execute(sql).unwrap();
    }
    path
}

/// 18.6's refusal of `what` on a relation a cursor of the session reads.
fn in_use(what: &str, relation: &str) -> Result<(), String> {
    Err(format!(
        "cannot {what} \"{relation}\" because it is being used by active queries in this session"
    ))
}

/// A declaration's outcome after `steps`, in a transaction rolled back after it.
fn beside(w: &mut Snail, steps: &[&str], ddl: &str) -> Result<(), String> {
    w.execute("BEGIN").unwrap();
    for s in steps {
        w.execute(s).unwrap_or_else(|e| panic!("{s}: {e}"));
    }
    let got = w.execute(ddl).map(|_| ()).map_err(|e| e.to_string());
    w.execute("ROLLBACK").unwrap();
    got
}

const DEFAULT: &str = "ALTER TABLE w.p ALTER COLUMN a SET DEFAULT 3";

#[test]
fn a_relation_a_cursor_reads_is_refused_its_ddl_as_postgresql_refuses_it() {
    let path = read_by_cursors("in-use");
    let mut w = Snail::open_writing(&path).unwrap();
    for (question, ddl, got) in [
        // Read by its FROM, through a view of a view, a subquery, an EXISTS or a WITH query read,
        // the table is refused ALTER TABLE before anything else of the statement is read.
        ("SELECT * FROM w.p", DEFAULT, in_use("ALTER TABLE", "p")),
        ("SELECT * FROM w.p", "ALTER TABLE w.p ADD COLUMN a integer", in_use("ALTER TABLE", "p")),
        (
            "SELECT * FROM w.p",
            "ALTER TABLE IF EXISTS w.p DROP COLUMN nosuch",
            in_use("ALTER TABLE", "p"),
        ),
        ("SELECT * FROM w.vv", DEFAULT, in_use("ALTER TABLE", "p")),
        ("SELECT (SELECT count(*) FROM w.p)", DEFAULT, in_use("ALTER TABLE", "p")),
        (
            "SELECT * FROM w.s WHERE EXISTS (SELECT 1 FROM w.p WHERE w.p.id = w.s.id)",
            DEFAULT,
            in_use("ALTER TABLE", "p"),
        ),
        (
            "WITH x AS MATERIALIZED (SELECT * FROM w.p) SELECT * FROM x",
            DEFAULT,
            in_use("ALTER TABLE", "p"),
        ),
        // A WITH query never read is never planned, nor another table opened.
        ("WITH x AS (SELECT * FROM w.p) SELECT * FROM w.s", DEFAULT, Ok(())),
        ("SELECT * FROM w.s", DEFAULT, Ok(())),
        // CREATE INDEX names the table; a DROP names each relation it takes out, once their
        // dependents are read.
        ("SELECT * FROM w.p", "CREATE INDEX ON w.p (a)", in_use("CREATE INDEX", "p")),
        ("SELECT * FROM w.p", "CREATE UNIQUE INDEX p_a ON w.p (a)", in_use("CREATE INDEX", "p")),
        ("SELECT * FROM w.p", "DROP TABLE w.p CASCADE", in_use("DROP TABLE", "p")),
        // A schema is a snail, removed by removing its file: DROP SCHEMA is refused by name.
        (
            "SELECT * FROM w.p",
            "DROP SCHEMA w CASCADE",
            Err("DROP SCHEMA is refused: a schema is a snail, removed by removing its file, never \
                 by a statement"
                .into()),
        ),
        // A foreign key added refuses its own table alone; one a cascade drops, neither table.
        (
            "SELECT * FROM w.c",
            "ALTER TABLE w.c ADD CONSTRAINT c_s FOREIGN KEY (pid) REFERENCES w.s",
            in_use("ALTER TABLE", "c"),
        ),
        (
            "SELECT * FROM w.p",
            "ALTER TABLE w.c ADD CONSTRAINT c_s FOREIGN KEY (pid) REFERENCES w.p",
            Ok(()),
        ),
        ("SELECT * FROM w.p", "ALTER TABLE w.c ADD COLUMN b integer", Ok(())),
        ("SELECT * FROM w.c", "DROP TABLE w.p CASCADE", Ok(())),
        ("SELECT * FROM w.p", "DROP TABLE w.c", Ok(())),
    ] {
        let declared = format!("DECLARE k CURSOR FOR {question}");
        assert_eq!(beside(&mut w, &[&declared], ddl), got, "{question}; {ddl}");
    }
    let declared = "DECLARE k CURSOR FOR SELECT * FROM w.p";
    w.execute("BEGIN").unwrap();
    w.execute(declared).unwrap();
    let e = w.execute(DEFAULT).unwrap_err();
    assert_eq!(e.sqlstate(), Some("55006"), "{e}");
    w.execute("ROLLBACK").unwrap();
}

#[test]
fn a_cursor_reads_its_tables_until_it_is_closed_or_held_past_its_commit() {
    let path = read_by_cursors("in-use-steps");
    let mut w = Snail::open_writing(&path).unwrap();
    let k = "DECLARE k CURSOR FOR SELECT * FROM w.p";
    for (steps, got) in [
        (vec![k, "FETCH ALL FROM k"], in_use("ALTER TABLE", "p")),
        (vec![k, "CLOSE k"], Ok(())),
        (vec!["SAVEPOINT s", k, "ROLLBACK TO s"], Ok(())),
        (vec!["SAVEPOINT s", k, "RELEASE s"], in_use("ALTER TABLE", "p")),
        (
            vec!["DECLARE k CURSOR WITH HOLD FOR SELECT * FROM w.p"],
            in_use("ALTER TABLE", "p"),
        ),
        (
            vec![k, "DECLARE l CURSOR FOR SELECT * FROM w.p", "CLOSE k"],
            in_use("ALTER TABLE", "p"),
        ),
    ] {
        assert_eq!(beside(&mut w, &steps, DEFAULT), got, "{steps:?}");
    }
    // Held past its commit, its rows are kept and it reads no table.
    w.execute("DECLARE h CURSOR WITH HOLD FOR SELECT * FROM w.p ORDER BY id")
        .unwrap();
    assert_eq!(beside(&mut w, &[], DEFAULT), Ok(()));
    let d = w.execute("FETCH ALL FROM h").unwrap();
    let rows = w.text_of(&d.answer.unwrap()).unwrap();
    assert_eq!(
        rows,
        [["1", "1"], ["2", "2"]].map(|r| r.map(|v| Some(v.to_string())).to_vec())
    );
    w.execute("CLOSE h").unwrap();
}

#[test]
fn a_relation_the_cursor_s_plan_reads_none_of_is_not_refused_its_ddl() {
    let path = read_by_cursors("planned-away");
    let mut w = Snail::open_writing(&path).unwrap();
    for (question, got) in [
        // A WHERE or an inner join's ON folding FALSE or NULL, at any level.
        ("SELECT * FROM w.p WHERE false", Ok(())),
        ("SELECT * FROM w.p WHERE 1 = 0", Ok(())),
        ("SELECT * FROM w.p WHERE NULL", Ok(())),
        ("SELECT * FROM w.p WHERE false AND a = 1", Ok(())),
        ("SELECT * FROM w.p, w.s WHERE false", Ok(())),
        ("SELECT * FROM w.p JOIN w.s ON false", Ok(())),
        ("SELECT * FROM w.s UNION ALL SELECT id FROM w.p WHERE false", Ok(())),
        ("SELECT * FROM (SELECT * FROM w.p WHERE false) x", Ok(())),
        ("SELECT * FROM w.s WHERE EXISTS (SELECT 1 FROM w.p WHERE false)", Ok(())),
        ("SELECT * FROM w.s WHERE w.s.id IN (SELECT id FROM w.p WHERE false)", Ok(())),
        ("SELECT (SELECT count(*) FROM w.p WHERE false)", Ok(())),
        ("SELECT * FROM w.vv WHERE false", Ok(())),
        // IS NULL on a NOT NULL column, `=`s holding a column to two values; the join of each.
        ("SELECT * FROM w.p WHERE id IS NULL", Ok(())),
        ("SELECT * FROM w.p, w.s WHERE w.p.id IS NULL", Ok(())),
        ("SELECT * FROM w.s LEFT JOIN w.p ON true WHERE w.s.id IS NULL", Ok(())),
        ("SELECT * FROM w.p WHERE id = 1 AND id = 2", Ok(())),
        ("SELECT * FROM w.p WHERE id = 1 AND id = 1 + 1", Ok(())),
        ("SELECT * FROM w.s, w.p WHERE w.p.id = 1 AND w.s.id = w.p.id AND w.s.id = 2", Ok(())),
        // A LEFT JOIN on its inner side's key, none of its columns read.
        ("SELECT w.s.id FROM w.s LEFT JOIN w.p ON w.p.id = w.s.id", Ok(())),
        // Each of these the plan reads.
        ("SELECT * FROM w.s LEFT JOIN w.p ON w.p.id = w.s.id", in_use("ALTER TABLE", "p")),
        ("SELECT w.s.id FROM w.s LEFT JOIN w.p ON w.p.a = w.s.id", in_use("ALTER TABLE", "p")),
        ("SELECT * FROM w.p LIMIT 0", in_use("ALTER TABLE", "p")),
        ("SELECT * FROM w.p WHERE a IS NULL", in_use("ALTER TABLE", "p")),
        ("SELECT * FROM w.p WHERE id = 1 AND id = 1", in_use("ALTER TABLE", "p")),
        ("SELECT * FROM w.p WHERE a = 1 OR false", in_use("ALTER TABLE", "p")),
        ("SELECT * FROM w.p WHERE 1 = 1", in_use("ALTER TABLE", "p")),
        ("SELECT * FROM w.p WHERE id IS NULL OR a = 1", in_use("ALTER TABLE", "p")),
        ("SELECT * FROM w.p WHERE (SELECT false)", in_use("ALTER TABLE", "p")),
    ] {
        let declared = format!("DECLARE k CURSOR FOR {question}");
        assert_eq!(beside(&mut w, &[&declared], DEFAULT), got, "{question}");
    }
}

#[test]
fn an_index_the_cursor_s_round_reads_along_is_refused_its_drop() {
    let path = tmp("cursors-index-read.snail");
    let ddl = format!("{READ}\n     CREATE INDEX p_a ON w.p (a);");
    write(&path, &Catalog::parse(&ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO w.p SELECT g, g FROM generate_series(1, 4000) g")
        .unwrap();
    let k = "DECLARE k CURSOR FOR SELECT id FROM w.p WHERE a = 1";
    let refused = Err(
        "cannot DROP INDEX \"p_a\" because it is being used by active queries in this session"
            .to_string(),
    );
    assert_eq!(beside(&mut w, &[k], "DROP INDEX w.p_a"), refused);
    assert_eq!(beside(&mut w, &[k], "DROP TABLE w.p CASCADE"), refused);
    // Read along the table's own order, the index is let go.
    let whole = "DECLARE k CURSOR FOR SELECT * FROM w.p";
    assert_eq!(beside(&mut w, &[whole], "DROP INDEX w.p_a"), Ok(()));
    assert_eq!(beside(&mut w, &[k, "CLOSE k"], "DROP INDEX w.p_a"), Ok(()));
}

const DEFERRED: &str = "CREATE SCHEMA w;
     CREATE TABLE w.t (id integer PRIMARY KEY);
     CREATE TABLE w.ch2 (id integer PRIMARY KEY,
         tid integer REFERENCES w.t DEFERRABLE INITIALLY DEFERRED);
     CREATE TABLE w.ch3 (id integer PRIMARY KEY,
         tid integer REFERENCES w.t DEFERRABLE INITIALLY IMMEDIATE);";

/// 18.6's refusal of `what` on a relation holding pending trigger events.
fn pending(what: &str, relation: &str) -> Result<(), String> {
    Err(format!(
        "cannot {what} \"{relation}\" because it has pending trigger events"
    ))
}

#[test]
fn a_table_holding_a_deferred_check_is_refused_its_ddl_as_postgresql_refuses_it() {
    let path = tmp("cursors-deferred.snail");
    write(&path, &Catalog::parse(DEFERRED).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for sql in ["INSERT INTO w.t VALUES (1), (2), (3)", "INSERT INTO w.ch2 VALUES (10, 1)"] {
        w.execute(sql).unwrap();
    }
    const SET: &str = "ALTER TABLE w.ch2 ALTER COLUMN tid SET DEFAULT 1";
    const SET_T: &str = "ALTER TABLE w.t ALTER COLUMN id SET DEFAULT 9";
    const INSERTED: &str = "INSERT INTO w.ch2 VALUES (1, 1)";
    for (steps, ddl, got) in [
        // A row written into the child queues its check there, its key NULL or not.
        (vec![INSERTED], SET, pending("ALTER TABLE", "ch2")),
        (vec![INSERTED], "CREATE INDEX ON w.ch2 (tid)", pending("CREATE INDEX", "ch2")),
        (vec![INSERTED], "DROP TABLE w.ch2", pending("DROP TABLE", "ch2")),
        (vec![INSERTED], "ALTER TABLE w.ch2 SET COLUMN IF NOT EXISTS id integer", pending("ALTER TABLE", "ch2")),
        (vec![INSERTED], SET_T, Ok(())),
        (vec!["INSERT INTO w.ch2 VALUES (1, NULL)"], SET, pending("ALTER TABLE", "ch2")),
        (vec!["UPDATE w.ch2 SET tid = 2"], SET, pending("ALTER TABLE", "ch2")),
        (vec!["UPDATE w.ch2 SET id = 11"], SET, Ok(())),
        (vec!["DELETE FROM w.ch2"], SET, Ok(())),
        // A key taken from the parent queues its check there, referenced or not.
        (vec!["DELETE FROM w.t WHERE id = 3"], SET_T, pending("ALTER TABLE", "t")),
        (vec!["DELETE FROM w.t WHERE id = 3"], SET, Ok(())),
        (vec!["UPDATE w.t SET id = 4 WHERE id = 3"], SET_T, pending("ALTER TABLE", "t")),
        (vec!["INSERT INTO w.t VALUES (5)"], SET_T, Ok(())),
        // Checked now, or never deferred, none is pending.
        (vec![INSERTED, "SET CONSTRAINTS ALL IMMEDIATE"], SET, Ok(())),
        (vec!["INSERT INTO w.ch3 VALUES (1, 1)"], "ALTER TABLE w.ch3 ALTER COLUMN tid SET DEFAULT 1", Ok(())),
        (
            vec!["SET CONSTRAINTS ALL DEFERRED", "INSERT INTO w.ch3 VALUES (1, 1)"],
            "ALTER TABLE w.ch3 ALTER COLUMN tid SET DEFAULT 1",
            pending("ALTER TABLE", "ch3"),
        ),
        // A savepoint keeps it; one rolled back to lets go of what came after it.
        (vec![INSERTED, "SAVEPOINT a"], SET, pending("ALTER TABLE", "ch2")),
        (vec!["SAVEPOINT a", INSERTED, "ROLLBACK TO a"], SET, Ok(())),
    ] {
        assert_eq!(beside(&mut w, &steps, ddl), got, "{steps:?}; {ddl}");
    }
}

#[test]
fn a_deferred_check_stays_queued_though_its_row_goes_until_the_commit_or_set_constraints_lets_it_go() {
    let path = tmp("cursors-queued.snail");
    write(&path, &Catalog::parse(DEFERRED).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for sql in ["INSERT INTO w.t VALUES (1), (2), (3)", "INSERT INTO w.ch2 VALUES (10, 1)"] {
        w.execute(sql).unwrap();
    }
    const SET: &str = "ALTER TABLE w.ch2 ALTER COLUMN tid SET DEFAULT 1";
    const SET_T: &str = "ALTER TABLE w.t ALTER COLUMN id SET DEFAULT 9";
    const INSERTED: &str = "INSERT INTO w.ch2 VALUES (1, 1)";
    const GONE: &str = "DELETE FROM w.ch2 WHERE id = 1";
    for (steps, ddl, got) in [
        // The row written and gone, its check stays queued on the child, and the child alone.
        (vec![INSERTED, GONE], SET, pending("ALTER TABLE", "ch2")),
        (vec![INSERTED, GONE], "CREATE INDEX ON w.ch2 (tid)", pending("CREATE INDEX", "ch2")),
        (vec![INSERTED, GONE], "DROP TABLE w.ch2", pending("DROP TABLE", "ch2")),
        (
            vec![INSERTED, "UPDATE w.ch2 SET tid = NULL WHERE id = 1", "DELETE FROM w.ch2"],
            SET,
            pending("ALTER TABLE", "ch2"),
        ),
        (vec![INSERTED, GONE], SET_T, Ok(())),
        // A key taken from the parent and given back stays queued there.
        (
            vec!["DELETE FROM w.t WHERE id = 3", "INSERT INTO w.t VALUES (3)"],
            SET_T,
            pending("ALTER TABLE", "t"),
        ),
        (
            vec!["UPDATE w.t SET id = 4 WHERE id = 3", "UPDATE w.t SET id = 3 WHERE id = 4"],
            SET_T,
            pending("ALTER TABLE", "t"),
        ),
        // SET CONSTRAINTS … IMMEDIATE lets go of its keys' checks alone.
        (vec![INSERTED, GONE, "SET CONSTRAINTS ALL IMMEDIATE"], SET, Ok(())),
        (vec![INSERTED, GONE, "SET CONSTRAINTS w.ch2_tid_fkey IMMEDIATE"], SET, Ok(())),
        (
            vec![INSERTED, GONE, "SET CONSTRAINTS w.ch3_tid_fkey IMMEDIATE"],
            SET,
            pending("ALTER TABLE", "ch2"),
        ),
        // A rollback to before the row lets it go; one to after it, or a release, does not.
        (vec!["SAVEPOINT a", INSERTED, GONE, "ROLLBACK TO a"], SET, Ok(())),
        (
            vec![INSERTED, "SAVEPOINT a", GONE, "ROLLBACK TO a", GONE],
            SET,
            pending("ALTER TABLE", "ch2"),
        ),
        (vec![INSERTED, "SAVEPOINT a", GONE, "RELEASE a"], SET, pending("ALTER TABLE", "ch2")),
        // Never deferred, nothing is queued; deferred by SET CONSTRAINTS, it is.
        (
            vec!["INSERT INTO w.ch3 VALUES (1, 1)", "DELETE FROM w.ch3 WHERE id = 1"],
            "ALTER TABLE w.ch3 ALTER COLUMN tid SET DEFAULT 1",
            Ok(()),
        ),
        (
            vec![
                "SET CONSTRAINTS ALL DEFERRED",
                "INSERT INTO w.ch3 VALUES (1, 1)",
                "DELETE FROM w.ch3 WHERE id = 1",
            ],
            "ALTER TABLE w.ch3 ALTER COLUMN tid SET DEFAULT 1",
            pending("ALTER TABLE", "ch3"),
        ),
    ] {
        assert_eq!(beside(&mut w, &steps, ddl), got, "{steps:?}; {ddl}");
    }
    // The commit lets every one go.
    for sql in ["BEGIN", INSERTED, GONE, "COMMIT", SET] {
        w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
}

// Each refusal of a cursor's carries 18.6's SQLSTATE beside its words (`p31/e1.sql`).
#[test]
fn a_cursor_s_refusals_carry_postgresql_s_sqlstates() {
    let path = declared("codes");
    let mut w = Snail::open_writing(&path).unwrap();
    let k = "DECLARE k CURSOR FOR SELECT * FROM w.t FOR UPDATE";
    for (steps, sql, code, words) in [
        (&[][..], "DECLARE k CURSOR FOR SELECT * FROM w.t", "25P01", "DECLARE CURSOR can only be used in transaction blocks"),
        (&["BEGIN", k][..], "UPDATE w.t SET c = 0 WHERE CURRENT OF k", "24000", "cursor \"k\" is not positioned on a row"),
        (&["BEGIN", k, "FETCH 1 FROM k"][..], "UPDATE w.n SET a = 0 WHERE CURRENT OF k", "24000", "cursor \"k\" does not have a FOR UPDATE/SHARE reference to table \"n\""),
        (&["BEGIN", k][..], k, "42P03", "cursor \"k\" already exists"),
        (&["BEGIN"][..], "FETCH NEXT FROM nope", "34000", "cursor \"nope\" does not exist"),
        (&["BEGIN"][..], "MOVE NEXT IN nope", "34000", "cursor \"nope\" does not exist"),
        (&["BEGIN"][..], "CLOSE nope", "34000", "cursor \"nope\" does not exist"),
        (&["BEGIN"][..], "UPDATE w.t SET c = 0 WHERE CURRENT OF nope", "34000", "cursor \"nope\" does not exist"),
        (&["BEGIN", "DECLARE k NO SCROLL CURSOR FOR SELECT * FROM w.t", "FETCH NEXT FROM k"][..], "FETCH PRIOR FROM k", "55000", "cursor can only scan forward\nHINT:  Declare it with SCROLL option to enable backward scan."),
        (&["BEGIN"][..], "DECLARE k CURSOR WITH HOLD FOR SELECT * FROM w.t FOR UPDATE", "0A000", "DECLARE CURSOR WITH HOLD ... FOR UPDATE is not supported"),
        (&["BEGIN"][..], "DECLARE k SCROLL CURSOR FOR SELECT * FROM w.t FOR UPDATE", "0A000", "DECLARE SCROLL CURSOR ... FOR UPDATE is not supported"),
    ] {
        for s in steps {
            w.execute(s).unwrap_or_else(|e| panic!("{s}: {e}"));
        }
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), e.to_string()), (Some(code), words.to_string()), "{sql}");
        if !steps.is_empty() {
            w.execute("ROLLBACK").unwrap();
        }
    }
}

// DROP CONSTRAINT of a foreign key refuses the table it references, CLUSTER the table it writes
// afresh, each once a cursor of the session reads it; a refusal after a CASCADE keeps what the
// CASCADE said before it (`p31/f2.sql`, 18.6).
#[test]
fn a_cursor_s_table_is_refused_a_dropped_key_a_cluster_and_a_cascade_after_its_notices() {
    let path = read_by_cursors("in-use-rest");
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("CREATE INDEX c_pid ON w.c (pid)").unwrap();
    w.execute("CREATE VIEW w.vc AS SELECT * FROM w.c").unwrap();
    let cascade_p = "NOTICE:  drop cascades to 3 other objects\nDETAIL:  drop cascades to \
                     constraint c_p on table w.c\ndrop cascades to view w.v\ndrop cascades to view \
                     w.vv";
    for (read, sql, got, said) in [
        ("w.p", "ALTER TABLE w.c DROP CONSTRAINT c_p", Some(("ALTER TABLE", "p")), &[][..]),
        ("w.s", "ALTER TABLE w.c DROP CONSTRAINT c_p", None, &[][..]),
        ("w.c", "CLUSTER w.c USING c_pid", Some(("CLUSTER", "c")), &[][..]),
        ("w.p", "CLUSTER w.c USING c_pid", None, &[][..]),
        ("w.p", "DROP TABLE w.p CASCADE", Some(("DROP TABLE", "p")), &[cascade_p][..]),
        ("w.c", "DROP TABLE w.c CASCADE", Some(("DROP TABLE", "c")), &["NOTICE:  drop cascades to view w.vc"][..]),
        ("w.c", "TRUNCATE w.p CASCADE", Some(("TRUNCATE", "c")), &["NOTICE:  truncate cascades to table \"c\""][..]),
        ("w.p", "TRUNCATE w.p CASCADE", Some(("TRUNCATE", "p")), &[][..]),
    ] {
        w.execute("BEGIN").unwrap();
        w.execute(&format!("DECLARE k CURSOR FOR SELECT * FROM {read}")).unwrap();
        match (w.execute(sql), got) {
            (Ok(_), None) => {}
            (Err(e), Some((what, relation))) => {
                assert_eq!(e.sqlstate(), Some("55006"), "{sql}");
                assert_eq!(Err(e.to_string()), in_use(what, relation), "{sql}");
                assert_eq!(e.notices(), said, "{sql}");
            }
            (Ok(_), Some(_)) => panic!("{sql} was taken beside a cursor on {read}"),
            (Err(e), None) => panic!("{sql} beside a cursor on {read}: {e}"),
        }
        w.execute("ROLLBACK").unwrap();
    }
    w.execute("BEGIN").unwrap();
    w.execute("DECLARE k CURSOR FOR SELECT * FROM w.c").unwrap();
    assert_eq!(
        w.execute("CLUSTER w.c USING nope").unwrap_err().to_string(),
        "index \"nope\" for table \"c\" does not exist"
    );
    w.execute("ROLLBACK").unwrap();
}
