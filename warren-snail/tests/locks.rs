//! The writes A8 reads, and the locks on rows: an UPDATE setting columns to expressions of the
//! row's old values, an INSERT from a question over a join, a question among a writer's statements
//! reading the transaction's own rows, the locking clauses taken as PostgreSQL's READ COMMITTED
//! takes them between two sessions, and REPEATABLE READ holding the transaction's first snapshot.
#![cfg(feature = "standalone")]

mod weather;

use arrow::array::{Array, RecordBatch};
use std::sync::mpsc;
use std::time::Duration;
use warren_snail::catalog::Catalog;
use warren_snail::read::{Done, Snail};
use weather::{tmp, write};

const DDL: &str = "CREATE SCHEMA a; 
CREATE TABLE a.inv (id integer NOT NULL, qty integer, price numeric(10,2), note text,
    total numeric(12,2) GENERATED ALWAYS AS (qty * price) STORED, PRIMARY KEY (id));
CREATE TABLE a.t (id integer NOT NULL, g integer, name text, PRIMARY KEY (id));
CREATE TABLE a.u (id integer NOT NULL, t_id integer, w integer, PRIMARY KEY (id));
CREATE TABLE a.dst (id integer NOT NULL, w integer, s text, PRIMARY KEY (id));
CREATE TABLE a.q (id integer NOT NULL, done boolean NOT NULL, PRIMARY KEY (id));
";

const ROWS: [&str; 5] = [
    "INSERT INTO a.inv (id, qty, price, note) VALUES (1, 10, 2.50, 'a'), (2, 20, 3.75, 'b'), (3, 30, 1.00, 'c')",
    "INSERT INTO a.t (id, g, name) VALUES (1, 1, 'one'), (2, 2, 'two'), (3, 5, 'three')",
    "INSERT INTO a.u (id, t_id, w) VALUES (10, 1, 100), (11, 1, 110), (12, 2, 120), (13, 3, 130)",
    "INSERT INTO a.q (id, done) VALUES (1, false), (2, false), (3, false), (4, false)",
    "INSERT INTO a.dst (id, w, s) VALUES (1, 1, 'x')",
];

fn made(name: &str) -> std::path::PathBuf {
    let path = tmp(&format!("locks-{name}.snail"));
    write(&path, &Catalog::parse(DDL).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for st in ROWS {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    path
}

fn run(w: &mut Snail, sql: &str) -> Done {
    w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

fn refused(w: &mut Snail, sql: &str) -> String {
    w.execute(sql)
        .err()
        .unwrap_or_else(|| panic!("{sql} was taken"))
        .to_string()
}

/// An answer's rows, each cell as arrow writes it, NULL as `NULL`, in its order.
fn shown(b: &RecordBatch) -> Vec<String> {
    (0..b.num_rows())
        .map(|r| {
            b.columns()
                .iter()
                .map(|a| match a.is_null(r) {
                    true => "NULL".to_string(),
                    false => arrow::util::display::array_value_to_string(a, r).unwrap(),
                })
                .collect::<Vec<_>>()
                .join(",")
        })
        .collect()
}

fn rows(s: &mut Snail, sql: &str) -> Vec<String> {
    shown(&s.ask(sql, None).unwrap_or_else(|e| panic!("{sql}: {e}")).0)
}

/// A writer's statements run on a thread of its own, their results sent back as they end.
fn later(path: &std::path::Path, statements: Vec<String>) -> mpsc::Receiver<Result<Done, String>> {
    let (tx, rx) = mpsc::channel();
    let p = path.to_path_buf();
    std::thread::spawn(move || {
        let mut w = Snail::open_writing(&p).unwrap();
        for st in &statements {
            if tx.send(w.execute(st).map_err(|e| e.to_string())).is_err() {
                return;
            }
        }
        // Held open until the test lets it go, so that its locks stand until then.
        let _ = tx.send(Err("held".into()));
        std::thread::sleep(Duration::from_millis(50));
    });
    rx
}

/// As `later`, the writer holding no page between rounds, so that a page read again is read from the
/// file again.
fn later_unheld(path: &std::path::Path, statements: Vec<String>) -> mpsc::Receiver<Result<Done, String>> {
    let (tx, rx) = mpsc::channel();
    let p = path.to_path_buf();
    std::thread::spawn(move || {
        let mut w = Snail::open_writing_holding(&p, 0).unwrap();
        for st in &statements {
            if tx.send(w.execute(st).map_err(|e| e.to_string())).is_err() {
                return;
            }
        }
        let _ = tx.send(Err("held".into()));
        std::thread::sleep(Duration::from_millis(50));
    });
    rx
}

fn waits(rx: &mpsc::Receiver<Result<Done, String>>) -> bool {
    std::thread::sleep(Duration::from_millis(300));
    rx.try_recv().is_err()
}

/// A statement's end, waited for ten seconds; in a debug build five minutes, since there a write
/// calling a function's body on each of 20,000 rows runs about twelve times slower than in a release
/// build, near a minute on an idle machine.
fn next(rx: &mpsc::Receiver<Result<Done, String>>) -> Result<Done, String> {
    let wait = if cfg!(debug_assertions) { 300 } else { 10 };
    rx.recv_timeout(Duration::from_secs(wait))
        .expect("a statement ended")
}

#[test]
fn an_update_sets_each_column_to_an_expression_of_the_row_s_old_values() {
    let path = made("set");
    let mut w = Snail::open_writing(&path).unwrap();
    // Every expression reads the row as it was: the note reads qty before it is set.
    let d = w
        .execute_with(
            "UPDATE a.inv SET qty = qty - $1, price = price * 2, note = note || '-' || qty WHERE id = $2",
            &["3", "1"],
        )
        .unwrap();
    assert_eq!(d.rows, 1);
    // Two columns given each other's values; a DEFAULT beside an expression.
    run(
        &mut w,
        "UPDATE a.inv SET qty = id, id = qty + 100, note = DEFAULT WHERE id = 2",
    );
    run(
        &mut w,
        "UPDATE a.inv SET price = price + 0.005 WHERE id = 3",
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT i.id, i.qty, i.price, i.note, i.total FROM a.inv i ORDER BY i.id"
        ),
        [
            "1,7,{value: 5.00, nan: false},a-10,{value: 35.00, nan: false}",
            "3,30,{value: 1.01, nan: false},c,{value: 30.30, nan: false}",
            "120,2,{value: 3.75, nan: false},NULL,{value: 7.50, nan: false}",
        ]
    );
    // Refused as PostgreSQL refuses them: a type no assignment casts, before any row is read; a
    // value out of the column's range; a column set twice; a generated column.
    for (sql, why) in [
        (
            "UPDATE a.inv SET qty = note WHERE id = 1",
            "column \"qty\" is of type integer but expression is of type text",
        ),
        (
            "UPDATE a.inv SET qty = note WHERE id = 99",
            "column \"qty\" is of type integer but expression is of type text",
        ),
        (
            "UPDATE a.inv SET qty = qty * 1000000000 WHERE id = 1",
            "integer out of range",
        ),
        (
            "UPDATE a.inv SET qty = 1, qty = qty WHERE id = 1",
            "multiple assignments to same column \"qty\"",
        ),
        (
            "UPDATE a.inv SET total = qty WHERE id = 1",
            "column \"total\" can only be updated to DEFAULT",
        ),
    ] {
        let e = refused(&mut w, sql);
        assert!(e.contains(why), "{sql}: {e}");
    }
    assert_eq!(
        rows(&mut w, "SELECT i.qty FROM a.inv i WHERE i.id = 1"),
        ["7"]
    );
}

#[test]
fn an_insert_takes_expressions_over_a_join_and_its_parameters() {
    let path = made("insert");
    let mut w = Snail::open_writing(&path).unwrap();
    let d = w
        .execute_with(
            "INSERT INTO a.dst (id, w, s) SELECT u.id + 100, u.w * $1, t.name || '-' || u.w \
             FROM a.t t JOIN a.u u ON u.t_id = t.id WHERE t.g < $2",
            &["2", "3"],
        )
        .unwrap();
    assert_eq!(d.rows, 3);
    assert_eq!(
        rows(&mut w, "SELECT d.id, d.w, d.s FROM a.dst d ORDER BY d.id"),
        [
            "1,1,x",
            "110,200,one-100",
            "111,220,one-110",
            "112,240,two-120"
        ]
    );
    let e = refused(
        &mut w,
        "INSERT INTO a.dst (id, w) SELECT u.id, t.name FROM a.t t JOIN a.u u ON u.t_id = t.id",
    );
    assert!(
        e.contains("column \"w\" is of type integer but expression is of type text"),
        "{e}"
    );
    let e = w
        .execute_with("INSERT INTO a.dst (id) VALUES ($2)", &["5"])
        .unwrap_err();
    assert_eq!(e.to_string(), "there is no parameter $2");
}

#[test]
fn a_question_among_a_writer_s_statements_reads_the_transaction_s_own_rows() {
    let path = made("question");
    let mut w = Snail::open_writing(&path).unwrap();
    let mut other = Snail::open_writing(&path).unwrap();
    run(&mut w, "BEGIN");
    run(
        &mut w,
        "INSERT INTO a.t (id, g, name) VALUES (4, 4, 'four')",
    );
    let d = run(
        &mut w,
        "SELECT t.id, t.name FROM a.t t WHERE t.g >= 4 ORDER BY t.id",
    );
    assert_eq!((d.statement, d.rows), ("SELECT", 2));
    assert_eq!(shown(d.answer.as_ref().unwrap()), ["3,three", "4,four"]);
    let d = other
        .execute("SELECT t.id FROM a.t t WHERE t.g >= 4")
        .unwrap();
    assert_eq!(d.rows, 1, "another writer reads what is committed");
    let d = w
        .execute_with("SELECT t.name FROM a.t t WHERE t.id = $1", &["4"])
        .unwrap();
    assert_eq!(shown(d.answer.as_ref().unwrap()), ["four"]);
    // A question that fails fails the transaction, as PostgreSQL's does.
    assert!(w.execute("SELECT t.nothing FROM a.t t").is_err());
    assert!(refused(&mut w, "SELECT t.id FROM a.t t").contains("current transaction is aborted"));
    run(&mut w, "ROLLBACK");
    assert_eq!(run(&mut w, "SELECT t.id FROM a.t t").rows, 3);
}

#[test]
fn a_row_locked_for_update_holds_a_writer_of_it_to_the_transaction_s_end_and_no_other() {
    let path = made("for-update");
    let mut a = Snail::open_writing(&path).unwrap();
    run(&mut a, "BEGIN");
    let d = run(
        &mut a,
        "SELECT i.id, i.qty FROM a.inv i WHERE i.id = 1 FOR UPDATE",
    );
    assert_eq!(shown(d.answer.as_ref().unwrap()), ["1,10"]);
    // A writer of the row waits; a writer of another row of the same block does not.
    let of_it = later(
        &path,
        vec!["UPDATE a.inv SET qty = qty + 1 WHERE id = 1".into()],
    );
    let beside = later(
        &path,
        vec!["UPDATE a.inv SET qty = qty + 1 WHERE id = 2".into()],
    );
    assert_eq!(next(&beside).unwrap().rows, 1);
    assert!(waits(&of_it), "a writer of the locked row did not wait");
    run(&mut a, "UPDATE a.inv SET qty = qty * 2 WHERE id = 1");
    run(&mut a, "COMMIT");
    // It waited, then read the row in its newest version.
    assert_eq!(next(&of_it).unwrap().rows, 1);
    let mut r = Snail::open(&path).unwrap();
    assert_eq!(
        rows(&mut r, "SELECT i.id, i.qty FROM a.inv i ORDER BY i.id"),
        ["1,21", "2,21", "3,30"]
    );
    // A statement alone locks its rows and lets them go as it ends.
    run(&mut a, "SELECT i.id FROM a.inv i WHERE i.id = 3 FOR UPDATE");
    let mut b = Snail::open_writing(&path).unwrap();
    assert_eq!(
        run(
            &mut b,
            "SELECT i.id FROM a.inv i WHERE i.id = 3 FOR UPDATE NOWAIT"
        )
        .rows,
        1
    );
}

#[test]
fn a_commit_that_changed_no_row_a_question_locked_leaves_its_answer_as_found() {
    let path = made("as-found");
    let mut b = Snail::open_writing(&path).unwrap();
    run(&mut b, "BEGIN");
    run(&mut b, "SELECT u.id FROM a.u u WHERE u.id = 10 FOR SHARE");
    run(&mut b, "UPDATE a.t SET name = 'uno' WHERE id = 1");
    run(&mut b, "UPDATE a.u SET w = 999 WHERE id = 13");
    let a = later(
        &path,
        vec!["SELECT u.id, u.w, t.name FROM a.u u JOIN a.t t ON t.id = u.t_id WHERE u.t_id = 1 \
              ORDER BY u.id FOR UPDATE OF u"
            .into()],
    );
    assert!(waits(&a), "a locker of a row held for share did not wait");
    run(&mut b, "COMMIT");
    // The commit changed no row it locked: its answer is the one its root gave, the joined row's
    // name as it found it, as 18.6 answers.
    let d = next(&a).unwrap();
    assert_eq!(shown(d.answer.as_ref().unwrap()), ["10,100,one", "11,110,one"]);
}

#[test]
fn nowait_fails_in_postgresql_s_words_and_skip_locked_skips_only_the_rows_held() {
    let path = made("nowait");
    let mut a = Snail::open_writing(&path).unwrap();
    let mut b = Snail::open_writing(&path).unwrap();
    // A queue taken from by two workers: each takes the first row no other holds.
    let take =
        "SELECT q.id FROM a.q q WHERE q.done = false ORDER BY q.id LIMIT 1 FOR UPDATE SKIP LOCKED";
    run(&mut a, "BEGIN");
    assert_eq!(shown(run(&mut a, take).answer.as_ref().unwrap()), ["1"]);
    run(&mut a, "UPDATE a.q SET done = true WHERE id = 1");
    run(&mut b, "BEGIN");
    assert_eq!(shown(run(&mut b, take).answer.as_ref().unwrap()), ["2"]);
    let e = refused(
        &mut b,
        "SELECT q.id FROM a.q q WHERE q.id = 1 FOR UPDATE NOWAIT",
    );
    assert_eq!(e, "could not obtain lock on row in relation \"q\"");
    assert!(refused(&mut b, "SELECT q.id FROM a.q q").contains("current transaction is aborted"));
    run(&mut b, "ROLLBACK");
    // Skipped rows count toward no LIMIT; rows past it are not locked.
    let d = run(
        &mut b,
        "SELECT q.id FROM a.q q ORDER BY q.id LIMIT 2 FOR UPDATE SKIP LOCKED",
    );
    assert_eq!(shown(d.answer.as_ref().unwrap()), ["2", "3"]);
    run(&mut a, "COMMIT");
    let mut r = Snail::open(&path).unwrap();
    assert_eq!(
        rows(&mut r, "SELECT q.id FROM a.q q WHERE q.done = true"),
        ["1"]
    );
}

#[test]
fn each_strength_meets_another_as_postgresql_s_row_locks_meet() {
    let path = made("strengths");
    let mut a = Snail::open_writing(&path).unwrap();
    let mut b = Snail::open_writing(&path).unwrap();
    let held = |w: &mut Snail, s: &str| -> bool {
        w.execute(&format!("SELECT t.id FROM a.t t WHERE t.id = 1 {s} NOWAIT"))
            .is_err()
    };
    // PostgreSQL's table of conflicting row-level locks.
    let strengths = [
        "FOR KEY SHARE",
        "FOR SHARE",
        "FOR NO KEY UPDATE",
        "FOR UPDATE",
    ];
    let conflicts = [
        [false, false, false, true],
        [false, false, true, true],
        [false, true, true, true],
        [true, true, true, true],
    ];
    for (i, first) in strengths.iter().enumerate() {
        for (j, second) in strengths.iter().enumerate() {
            run(&mut a, "BEGIN");
            run(
                &mut a,
                &format!("SELECT t.id FROM a.t t WHERE t.id = 1 {first}"),
            );
            assert_eq!(
                held(&mut b, second),
                conflicts[i][j],
                "{first} then {second}"
            );
            run(&mut a, "COMMIT");
        }
    }
    // A writer takes NO KEY UPDATE where it leaves the key alone, UPDATE where it changes it or
    // deletes the row.
    run(&mut a, "BEGIN");
    run(&mut a, "UPDATE a.t SET name = 'uno' WHERE id = 1");
    assert!(!held(&mut b, "FOR KEY SHARE"));
    assert!(held(&mut b, "FOR SHARE"));
    run(&mut a, "ROLLBACK");
    run(&mut a, "BEGIN");
    run(&mut a, "UPDATE a.t SET id = 9 WHERE id = 1");
    assert!(held(&mut b, "FOR KEY SHARE"));
    run(&mut a, "ROLLBACK");
    // A writer leaving the key alone does not wait for a KEY SHARE.
    run(&mut a, "BEGIN");
    run(
        &mut a,
        "SELECT t.id FROM a.t t WHERE t.id = 1 FOR KEY SHARE",
    );
    let w = later(
        &path,
        vec!["UPDATE a.t SET name = 'uno' WHERE id = 1".into()],
    );
    assert_eq!(next(&w).unwrap().rows, 1);
    let w = later(&path, vec!["DELETE FROM a.t WHERE id = 1".into()]);
    assert!(waits(&w), "a delete did not wait for a KEY SHARE");
    run(&mut a, "COMMIT");
    assert_eq!(next(&w).unwrap().rows, 1);
}

#[test]
fn writers_waiting_in_a_ring_of_row_locks_fail_one_with_a_deadlock() {
    let path = made("ring");
    let mut a = Snail::open_writing(&path).unwrap();
    run(&mut a, "BEGIN");
    run(&mut a, "SELECT t.id FROM a.t t WHERE t.id = 1 FOR UPDATE");
    let (tx, rx) = mpsc::channel();
    let p = path.clone();
    let (go, wait) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        let mut b = Snail::open_writing(&p).unwrap();
        b.execute("BEGIN").unwrap();
        b.execute("SELECT t.id FROM a.t t WHERE t.id = 2 FOR SHARE")
            .unwrap();
        tx.send(Ok(Done::default())).unwrap();
        tx.send(
            b.execute("SELECT t.id FROM a.t t WHERE t.id = 1 FOR SHARE")
                .map_err(|e| e.to_string()),
        )
        .unwrap();
        let _ = wait.recv_timeout(Duration::from_secs(10));
    });
    next(&rx).unwrap();
    assert!(waits(&rx), "the second did not wait");
    let e = refused(&mut a, "UPDATE a.t SET name = 'x' WHERE id = 2");
    assert!(e.starts_with("deadlock detected"), "{e}");
    run(&mut a, "ROLLBACK");
    assert_eq!(next(&rx).unwrap().rows, 1);
    go.send(()).unwrap();
}

#[test]
fn a_locking_clause_postgresql_refuses_is_refused_in_its_words() {
    let path = made("refused");
    let mut w = Snail::open_writing(&path).unwrap();
    for (sql, why) in [
        (
            "SELECT DISTINCT t.g FROM a.t t FOR UPDATE",
            "FOR UPDATE is not allowed with DISTINCT clause",
        ),
        (
            "SELECT t.g FROM a.t t GROUP BY t.g FOR SHARE",
            "FOR SHARE is not allowed with GROUP BY clause",
        ),
        (
            "SELECT count(*) FROM a.t t FOR KEY SHARE",
            "FOR KEY SHARE is not allowed with aggregate functions",
        ),
        (
            "SELECT t.id FROM a.t t LEFT JOIN a.u u ON u.t_id = t.id FOR NO KEY UPDATE",
            "FOR NO KEY UPDATE cannot be applied to the nullable side of an outer join",
        ),
        (
            "SELECT t.id FROM a.t t FOR UPDATE OF x",
            "relation \"x\" in FOR UPDATE clause not found in FROM clause",
        ),
        (
            "SELECT t.id FROM a.t t FOR UPDATE OF a.t",
            "FOR UPDATE must specify unqualified relation names",
        ),
    ] {
        let e = refused(&mut w, sql);
        assert_eq!(e, why, "{sql}");
    }
    // OF names the relations locked: the outer join's nullable side left unlocked.
    assert_eq!(
        run(&mut w, "SELECT t.id, u.w FROM a.t t LEFT JOIN a.u u ON u.t_id = t.id ORDER BY t.id, u.w FOR UPDATE OF t").rows,
        4
    );
    let mut r = Snail::open(&path).unwrap();
    let e = r
        .ask("SELECT t.id FROM a.t t FOR SHARE", None)
        .unwrap_err()
        .to_string();
    assert!(e.contains("open it to write"), "{e}");
}

/// A `*` beside a locking clause returns every column of its relations, as without one: the key
/// locked rows are read by is read past them.
#[test]
fn a_star_beside_a_locking_clause_returns_every_column() {
    let path = made("star");
    let mut w = Snail::open_writing(&path).unwrap();
    let answered = |w: &mut Snail, sql: &str| shown(run(w, sql).answer.as_ref().unwrap());
    for (sql, rows) in [
        ("SELECT * FROM a.t WHERE id = 2 FOR UPDATE", &["2,2,two"][..]),
        (
            "SELECT * FROM a.t t ORDER BY id FOR SHARE",
            &["1,1,one", "2,2,two", "3,5,three"][..],
        ),
        (
            "SELECT t.*, u.w FROM a.t t JOIN a.u u ON u.t_id = t.id WHERE t.id = 1 ORDER BY u.w \
             FOR UPDATE OF t",
            &["1,1,one,100", "1,1,one,110"][..],
        ),
        (
            "SELECT *, t.g * 2 AS d FROM a.t t WHERE t.id = 3 FOR NO KEY UPDATE",
            &["3,5,three,10"][..],
        ),
        (
            "SELECT * FROM a.inv WHERE id = 2 FOR KEY SHARE",
            &["2,20,3.75,b,75.00"][..],
        ),
        (
            "SELECT * FROM a.t ORDER BY id LIMIT 1 OFFSET 1 FOR UPDATE",
            &["2,2,two"][..],
        ),
    ] {
        assert_eq!(answered(&mut w, sql), rows, "{sql}");
    }
    run(&mut w, "BEGIN");
    run(
        &mut w,
        "DECLARE c CURSOR FOR SELECT * FROM a.t WHERE id < 3 ORDER BY id FOR UPDATE",
    );
    assert_eq!(answered(&mut w, "FETCH 2 FROM c"), ["1,1,one", "2,2,two"]);
    run(&mut w, "COMMIT");
    run(&mut w, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(
        answered(&mut w, "SELECT * FROM a.t WHERE id = 1 FOR UPDATE"),
        ["1,1,one"]
    );
    run(&mut w, "COMMIT");
}

#[test]
fn repeatable_read_reads_the_first_statement_s_snapshot_and_refuses_a_row_changed_since() {
    let path = made("repeatable");
    let mut a = Snail::open_writing(&path).unwrap();
    let mut b = Snail::open_writing(&path).unwrap();
    let count = "SELECT count(*) FROM a.t t";
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    // The snapshot is the first statement's, not the BEGIN's.
    run(
        &mut b,
        "INSERT INTO a.t (id, g, name) VALUES (4, 4, 'four')",
    );
    assert_eq!(rows(&mut a, count), ["4"]);
    run(
        &mut b,
        "INSERT INTO a.t (id, g, name) VALUES (5, 5, 'five')",
    );
    run(&mut b, "UPDATE a.t SET name = 'TWO' WHERE id = 2");
    assert_eq!(rows(&mut a, count), ["4"]);
    assert_eq!(
        rows(&mut a, "SELECT t.name FROM a.t t WHERE t.id = 2"),
        ["two"]
    );
    // A row locked that no other changed is locked, read in the snapshot.
    let d = run(
        &mut a,
        "SELECT t.id, t.name FROM a.t t WHERE t.id = 1 FOR UPDATE",
    );
    assert_eq!(shown(d.answer.as_ref().unwrap()), ["1,one"]);
    // A row another changed since is refused, and the transaction with it.
    let e = refused(&mut a, "UPDATE a.t SET g = 20 WHERE id = 2");
    assert_eq!(e, "could not serialize access due to concurrent update");
    assert!(refused(&mut a, count).contains("current transaction is aborted"));
    run(&mut a, "ROLLBACK");
    assert_eq!(rows(&mut a, count), ["5"]);
    // A transaction's own writes are read in its snapshot; another's after it are not.
    run(&mut a, "START TRANSACTION ISOLATION LEVEL REPEATABLE READ");
    run(&mut a, "UPDATE a.t SET g = 10 WHERE id = 1");
    let w = later(
        &path,
        vec!["INSERT INTO a.u (id, t_id, w) VALUES (14, 1, 140)".into()],
    );
    assert_eq!(next(&w).unwrap().rows, 1);
    assert_eq!(rows(&mut a, "SELECT t.g FROM a.t t WHERE t.id = 1"), ["10"]);
    assert_eq!(rows(&mut a, "SELECT count(*) FROM a.u u"), ["4"]);
    run(&mut a, "COMMIT");
    assert_eq!(rows(&mut a, "SELECT count(*) FROM a.u u"), ["5"]);
    // A row locked that another changed since is refused; so is a delete of a row another deleted.
    run(&mut a, "BEGIN");
    run(&mut a, "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(rows(&mut a, count), ["5"]);
    run(&mut b, "UPDATE a.t SET g = 3 WHERE id = 3");
    let e = refused(&mut a, "SELECT t.id FROM a.t t WHERE t.id = 3 FOR SHARE");
    assert_eq!(e, "could not serialize access due to concurrent update");
    run(&mut a, "ROLLBACK");
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(rows(&mut a, count), ["5"]);
    run(&mut b, "DELETE FROM a.t WHERE id = 5");
    let e = refused(&mut a, "DELETE FROM a.t WHERE id = 5");
    assert_eq!(e, "could not serialize access due to concurrent delete");
    run(&mut a, "ROLLBACK");
    // The session's level: each transaction after reads its first snapshot.
    run(
        &mut a,
        "SET SESSION CHARACTERISTICS AS TRANSACTION ISOLATION LEVEL REPEATABLE READ",
    );
    run(&mut a, "BEGIN");
    assert_eq!(rows(&mut a, count), ["4"]);
    run(&mut b, "INSERT INTO a.t (id, g, name) VALUES (6, 6, 'six')");
    assert_eq!(rows(&mut a, count), ["4"]);
    run(&mut a, "COMMIT");
    assert_eq!(rows(&mut a, count), ["5"]);
}

// PostgreSQL 18.6 (28818, 2026-11-20): a TRUNCATE waiting for a writer's INSERT empties the table
// once that writer commits, the row it inserted among them, into a table that held a row and into
// one that held none.
#[test]
fn truncate_after_a_wait_takes_every_row_the_newest_root_holds() {
    let path = made("truncate-wait");
    let mut w = Snail::open_writing(&path).unwrap();
    run(&mut w, "CREATE TABLE a.e (id integer NOT NULL, PRIMARY KEY (id))");
    for (insert, table) in [
        ("INSERT INTO a.dst (id, w, s) VALUES (2, 2, 'y')", "a.dst"),
        ("INSERT INTO a.e VALUES (1)", "a.e"),
    ] {
        run(&mut w, "BEGIN");
        run(&mut w, insert);
        let rx = later(&path, vec![format!("TRUNCATE {table}")]);
        assert!(waits(&rx), "{table}");
        run(&mut w, "COMMIT");
        assert_eq!(next(&rx).map(|d| d.statement), Ok("TRUNCATE TABLE"), "{table}");
        assert_eq!(rows(&mut w, &format!("SELECT count(*) FROM {table}")), ["0"], "{table}");
    }
}

#[test]
fn repeatable_read_waits_for_a_writer_of_its_row_and_is_refused_once_that_writer_commits() {
    let path = made("repeatable-waits");
    let mut b = Snail::open_writing(&path).unwrap();
    run(&mut b, "BEGIN");
    run(&mut b, "UPDATE a.t SET name = 'one' WHERE id = 3");
    let (tx, rx) = mpsc::channel();
    let p = path.clone();
    std::thread::spawn(move || {
        let mut a = Snail::open_writing(&p).unwrap();
        a.execute("BEGIN ISOLATION LEVEL REPEATABLE READ").unwrap();
        a.execute("SELECT count(*) FROM a.t t WHERE t.id = 3")
            .unwrap();
        tx.send(Ok(Done::default())).unwrap();
        let _ = tx.send(
            a.execute("UPDATE a.t SET name = 'two' WHERE id = 3")
                .map_err(|e| e.to_string()),
        );
    });
    next(&rx).unwrap();
    assert!(waits(&rx), "the update did not wait");
    run(&mut b, "COMMIT");
    assert_eq!(
        next(&rx).unwrap_err(),
        "could not serialize access due to concurrent update"
    );
}

#[test]
fn a_block_s_lock_is_its_table_s_wherever_each_writer_s_catalog_lays_it() {
    let path = made("block-key");
    let mut a = Snail::open_writing(&path).unwrap();
    let mut c = Snail::open_writing(&path).unwrap();
    // Another's DROP of a table laid before moves a table a transaction holds a block of: a writer
    // of that block, reading the catalog as committed, waits for it, as 18.6's waits for its row,
    // and both go on.
    run(&mut a, "BEGIN");
    run(&mut a, "UPDATE a.t SET g = g + 1 WHERE id = 1");
    run(&mut c, "DROP TABLE a.inv");
    let rx = later(&path, vec!["UPDATE a.t SET g = g + 10 WHERE id = 1".into()]);
    assert!(waits(&rx), "a writer of a block another holds");
    assert_eq!(run(&mut a, "UPDATE a.t SET g = g + 100 WHERE id = 2").rows, 1);
    run(&mut a, "COMMIT");
    assert_eq!(next(&rx).map(|d| d.rows), Ok(1));
    assert_eq!(
        rows(&mut a, "SELECT t.id, t.g FROM a.t t ORDER BY t.id"),
        ["1,12", "2,102", "3,5"]
    );
    // A row's lock likewise: a question locking a row another holds waits for it.
    run(&mut a, "BEGIN");
    assert_eq!(rows(&mut a, "SELECT q.id FROM a.q q WHERE q.id = 2 FOR UPDATE"), ["2"]);
    run(&mut c, "DROP TABLE a.u");
    let rx = later(&path, vec!["SELECT q.id FROM a.q q WHERE q.id = 2 FOR UPDATE".into()]);
    assert!(waits(&rx), "a lock of a row another holds");
    run(&mut a, "COMMIT");
    assert_eq!(next(&rx).map(|d| d.rows), Ok(1));
    // Two transactions each writing a table it made, laid at one place in each one's catalog:
    // neither waits for the other.
    run(&mut a, "BEGIN");
    run(&mut a, "CREATE TABLE a.m1 (id integer NOT NULL, PRIMARY KEY (id))");
    run(&mut a, "INSERT INTO a.m1 VALUES (1)");
    let theirs = [
        "BEGIN",
        "CREATE TABLE a.m2 (id integer NOT NULL, PRIMARY KEY (id))",
        "INSERT INTO a.m2 VALUES (2)",
        "COMMIT",
    ];
    let rx = later(&path, theirs.iter().map(|s| s.to_string()).collect());
    for st in theirs {
        assert!(next(&rx).is_ok(), "{st}");
    }
    run(&mut a, "COMMIT");
    assert_eq!(
        rows(&mut a, "SELECT (SELECT count(*) FROM a.m1) || ',' || (SELECT count(*) FROM a.m2)"),
        ["1,1"]
    );
}

/// A host that waits as it is told: each slot list it is asked to wait for kept, the first two waits
/// let go so that the lock is asked for again, any later one ended by the host's word.
struct Waiting {
    asked: std::sync::Arc<std::sync::Mutex<Vec<Vec<u64>>>>,
}

impl warren_snail::carry::Host for Waiting {
    fn carry(&mut self, _: &warren_snail::carry::Commit) -> warren_snail::Result<()> {
        Ok(())
    }

    fn wait_for(
        &self,
        slots: &[u64],
        _since: std::time::Instant,
    ) -> Option<warren_snail::Result<()>> {
        let mut asked = self.asked.lock().unwrap();
        asked.push(slots.to_vec());
        Some(match asked.len() {
            1 | 2 => Ok(()),
            _ => Err(warren_snail::Error::new("the host ends the wait")),
        })
    }
}

/// A writer carried by a host waits for a row another writer holds the host's way: the host told
/// the slot of the writer holding it, the row asked for again after each wait, the statement failing
/// by the host's word; once the holder ends, a transaction that locked and wrote nothing writing no
/// root, the row taken at once, the host not asked.
#[test]
fn a_hosts_writer_waits_for_a_held_row_the_hosts_way() {
    let path = made("host_wait");
    let generation = Snail::open(&path).unwrap().generation();
    let mut holder = Snail::open_writing(&path).unwrap();
    run(&mut holder, "BEGIN");
    run(&mut holder, "SELECT id FROM a.t WHERE id = 1 FOR UPDATE");
    let slot = holder.writer_slot().unwrap();
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut w = Snail::open_writing(&path).unwrap();
    w.carried_by(Box::new(Waiting {
        asked: asked.clone(),
    }))
    .unwrap();
    assert_ne!(w.writer_slot(), Some(slot));
    run(&mut w, "BEGIN");
    assert_eq!(
        refused(&mut w, "SELECT id FROM a.t WHERE id = 1 FOR SHARE"),
        "the host ends the wait"
    );
    assert_eq!(*asked.lock().unwrap(), vec![vec![slot]; 3]);
    run(&mut w, "ROLLBACK");
    run(&mut holder, "COMMIT");
    assert_eq!(Snail::open(&path).unwrap().generation(), generation);
    run(&mut w, "BEGIN");
    run(&mut w, "SELECT id FROM a.t WHERE id = 1 FOR SHARE");
    run(&mut w, "ROLLBACK");
    assert_eq!(asked.lock().unwrap().len(), 3);
}

#[test]
fn a_write_meeting_a_commit_reads_its_changed_rows_newest_and_a_relation_it_only_reads_as_found() {
    // 18.6's answers (`ledgers/costs.md`, Y8 item 2): the row the other writer changed is read in
    // its newest version, its conditions checked there; a joined relation the write does not
    // change is read as the statement found it.
    let path = made("write-meets");
    let mut b = Snail::open_writing(&path).unwrap();
    run(&mut b, "BEGIN");
    run(&mut b, "UPDATE a.u SET w = 1000 WHERE id = 10");
    run(&mut b, "UPDATE a.t SET name = 'eins' WHERE id = 1");
    let a = later(
        &path,
        vec!["UPDATE a.u u SET w = u.w + t.g FROM a.t t WHERE t.id = u.t_id AND u.t_id = 1 \
              RETURNING u.id, u.w, t.name"
            .into()],
    );
    assert!(waits(&a), "a writer of a row another holds did not wait");
    run(&mut b, "COMMIT");
    let d = next(&a).unwrap();
    eprintln!(
        "the write meeting a commit: {} pages read, {} written",
        d.pages_read, d.pages_written
    );
    assert_eq!(shown(d.answer.as_ref().unwrap()), ["10,1001,one", "11,111,one"]);
    drop(a);
    assert_eq!(
        rows(&mut b, "SELECT id, t_id, w FROM a.u ORDER BY id"),
        ["10,1,1001", "11,1,111", "12,2,120", "13,3,130"]
    );
    // A row moved out of the conditions is left; a row moved into them since is not the write's.
    run(&mut b, "BEGIN");
    run(&mut b, "UPDATE a.u SET t_id = 2 WHERE id = 11");
    run(&mut b, "UPDATE a.u SET w = 1 WHERE id = 10");
    let a = later(
        &path,
        vec!["DELETE FROM a.u WHERE t_id = 1 AND w > 1000 RETURNING id, t_id, w".into()],
    );
    assert!(waits(&a), "a deleter of a row another holds did not wait");
    run(&mut b, "COMMIT");
    let d = next(&a).unwrap();
    assert_eq!(d.rows, 0);
    drop(a);
    assert_eq!(
        rows(&mut b, "SELECT id, t_id, w FROM a.u ORDER BY id"),
        ["10,1,1", "11,2,111", "12,2,120", "13,3,130"]
    );
}

#[test]
fn a_write_meeting_a_commit_reads_again_only_the_rows_of_the_blocks_that_commit_wrote() {
    // 18.6's answer (`ledgers/costs.md`, Y9 item 2): the row moved out of the conditions is left,
    // the row changed within them written on its newest version, every other row as found.
    let path = made("read-once");
    let mut b = Snail::open_writing(&path).unwrap();
    run(&mut b, "CREATE TABLE a.big (id integer NOT NULL, w integer, PRIMARY KEY (id))");
    run(&mut b, "INSERT INTO a.big SELECT g, 1 FROM generate_series(1, 20000) g");
    // The same write from a fresh opener, meeting no commit, for its pages: on a twin of the
    // table, so that both read a table written alike.
    run(&mut b, "CREATE TABLE a.twin (id integer NOT NULL, w integer, PRIMARY KEY (id))");
    run(&mut b, "INSERT INTO a.twin SELECT g, 1 FROM generate_series(1, 20000) g");
    let a = later(&path, vec!["UPDATE a.twin SET w = w + 1 WHERE w >= 1".into()]);
    let alone = next(&a).unwrap();
    drop(a);
    run(&mut b, "BEGIN");
    run(&mut b, "UPDATE a.big SET w = 100 WHERE id = 20000");
    run(&mut b, "UPDATE a.big SET w = 0 WHERE id = 19999");
    let a = later(&path, vec!["UPDATE a.big SET w = w + 1 WHERE w >= 1".into()]);
    assert!(waits(&a), "a writer of a block another holds did not wait");
    run(&mut b, "COMMIT");
    let d = next(&a).unwrap();
    eprintln!(
        "the write alone: {} pages read, {} written; meeting a commit: {} read, {} written",
        alone.pages_read, alone.pages_written, d.pages_read, d.pages_written
    );
    assert_eq!(d.rows, 19999);
    // Past the pages alone: the newest root at its lock and again for its round, its order's top,
    // and the block the commit wrote, its map and its two columns (`ledgers/costs.md`, Y10 item 1).
    assert!(
        d.pages_read <= alone.pages_read + 6,
        "{} pages read meeting a commit, {} alone",
        d.pages_read,
        alone.pages_read
    );
    drop(a);
    assert_eq!(
        rows(&mut b, "SELECT count(*), sum(w), min(w), max(w) FROM a.big"),
        ["20000,40097,0,101"]
    );
}

#[test]
fn a_locked_row_changed_since_is_read_newest_and_a_relation_not_locked_as_found() {
    // 18.6's answer (`ledgers/costs.md`, Y8 item 3): the locked row in its newest version, the
    // joined row the question does not lock as the statement found it.
    let path = made("locked-newest");
    let mut b = Snail::open_writing(&path).unwrap();
    run(&mut b, "BEGIN");
    run(&mut b, "UPDATE a.u SET w = 1000 WHERE id = 10");
    run(&mut b, "UPDATE a.t SET name = 'eins' WHERE id = 1");
    let a = later(
        &path,
        vec!["SELECT u.id, u.w, t.name FROM a.u u JOIN a.t t ON t.id = u.t_id WHERE u.t_id = 1 \
              ORDER BY u.id FOR UPDATE OF u"
            .into()],
    );
    assert!(waits(&a), "a locker of a row another holds did not wait");
    run(&mut b, "COMMIT");
    let d = next(&a).unwrap();
    assert_eq!(shown(d.answer.as_ref().unwrap()), ["10,1000,one", "11,110,one"]);
}

#[test]
fn a_locked_row_changed_since_is_read_again_by_its_key_in_its_place() {
    // 18.6's answers (`ledgers/costs.md`, Y21 item 1, `tmp/y21/ask1.sh`; W319): each row a commit
    // changed read in its newest version in the place the question first gave it, its conditions
    // checked there, joined to the rows of a relation it does not lock as first read; a row the
    // commit moved out of the conditions left, and the next row taken under a LIMIT.
    let met = |name: &str, other: &[&str], question: &str| -> Done {
        let path = made(name);
        let mut b = Snail::open_writing(&path).unwrap();
        run(&mut b, "CREATE TABLE a.big (id integer NOT NULL, w integer, PRIMARY KEY (id))");
        run(&mut b, "INSERT INTO a.big SELECT g, 1 FROM generate_series(1, 20000) g");
        let a = later(&path, vec![question.into()]);
        let alone = next(&a).unwrap();
        drop(a);
        run(&mut b, "BEGIN");
        for st in other {
            run(&mut b, st);
        }
        let a = later(&path, vec![question.into()]);
        assert!(waits(&a), "a locker of a row another holds did not wait");
        run(&mut b, "COMMIT");
        let d = next(&a).unwrap();
        eprintln!(
            "{name}: alone {} pages read; meeting a commit {} read",
            alone.pages_read, d.pages_read
        );
        d
    };
    let d = met(
        "again-order",
        &["UPDATE a.u SET w = 1000 WHERE id = 10"],
        "SELECT u.id, u.w FROM a.u u ORDER BY u.w FOR UPDATE",
    );
    assert_eq!(shown(d.answer.as_ref().unwrap()), ["10,1000", "11,110", "12,120", "13,130"]);
    let d = met(
        "again-limit",
        &["UPDATE a.u SET w = 1 WHERE id = 10"],
        "SELECT u.id, u.w FROM a.u u WHERE u.w >= 100 ORDER BY u.id LIMIT 2 FOR UPDATE",
    );
    assert_eq!(shown(d.answer.as_ref().unwrap()), ["11,110", "12,120"]);
    let d = met(
        "again-joined",
        &["UPDATE a.u SET t_id = 2 WHERE id = 10"],
        "SELECT u.id, u.t_id, t.name FROM a.u u JOIN a.t t ON t.id = u.t_id ORDER BY u.id FOR UPDATE OF u",
    );
    assert_eq!(shown(d.answer.as_ref().unwrap()), ["11,1,one", "12,2,two", "13,3,three"]);
    let d = met(
        "again-both",
        &["UPDATE a.t SET name = 'eins' WHERE id = 1"],
        "SELECT u.id, u.w, t.name FROM a.u u JOIN a.t t ON t.id = u.t_id WHERE u.t_id = 1 ORDER BY u.id FOR UPDATE",
    );
    assert_eq!(shown(d.answer.as_ref().unwrap()), ["10,100,eins", "11,110,eins"]);
    let d = met(
        "again-deleted",
        &["DELETE FROM a.u WHERE id = 11"],
        "SELECT u.id, u.w FROM a.u u ORDER BY u.id FOR SHARE",
    );
    assert_eq!(shown(d.answer.as_ref().unwrap()), ["10,100", "12,120", "13,130"]);
    let d = met(
        "again-big",
        &["UPDATE a.big SET w = 5 WHERE id = 20000"],
        "SELECT id, w FROM a.big WHERE w >= 1 ORDER BY id DESC LIMIT 3 FOR UPDATE",
    );
    assert_eq!(shown(d.answer.as_ref().unwrap()), ["20000,5", "19999,1", "19998,1"]);
}

#[test]
fn an_update_locks_its_rows_once_in_the_strength_postgresql_decides() {
    let path = made("strength-once");
    let mut a = Snail::open_writing(&path).unwrap();
    for st in [
        "CREATE TABLE a.p (id integer PRIMARY KEY, w integer)",
        "INSERT INTO a.p VALUES (1, 1), (2, 2)",
        "CREATE TABLE a.k (id integer PRIMARY KEY, w integer)",
        "INSERT INTO a.k VALUES (1, 1), (2, 2)",
        "CREATE TRIGGER k_b BEFORE UPDATE ON a.k FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()",
        "CREATE TABLE a.d (id integer PRIMARY KEY, w integer)",
        "INSERT INTO a.d VALUES (1, 1), (2, 2)",
        "CREATE TRIGGER d_b BEFORE UPDATE ON a.d FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()",
        "ALTER TABLE a.d DISABLE TRIGGER d_b",
        "CREATE TABLE a.o (id integer PRIMARY KEY, w integer, v integer)",
        "INSERT INTO a.o VALUES (1, 1, 1), (2, 2, 2)",
        "CREATE TRIGGER o_b BEFORE UPDATE OF v ON a.o FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()",
        "CREATE TABLE a.r (id integer PRIMARY KEY, x integer, y text)",
        "INSERT INTO a.r VALUES (1, 1, 'x'), (2, 2, 'y')",
        "CREATE UNIQUE INDEX r_x ON a.r (x) WHERE x > 0",
        "CREATE UNIQUE INDEX r_xy ON a.r (x, lower(y))",
        "CREATE TABLE a.s (id integer PRIMARY KEY, x integer, g integer GENERATED ALWAYS AS (x * 2) STORED UNIQUE)",
        "INSERT INTO a.s (id, x) VALUES (1, 1), (2, 2)",
        "CREATE TABLE a.v (id integer PRIMARY KEY, x integer, g integer GENERATED ALWAYS AS (x * 2) STORED UNIQUE)",
        "INSERT INTO a.v (id, x) VALUES (1, 1), (2, 2)",
        "CREATE TRIGGER v_b BEFORE UPDATE ON a.v FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()",
    ] {
        run(&mut a, st);
    }
    let mut b = Snail::open_writing(&path).unwrap();
    // Each write held open beside a KEY SHARE of row 1: whether the KEY SHARE is refused, as 18.6
    // answered each (ledgers/costs.md, Y11 item 1).
    let cases = [
        ("p", "UPDATE a.p SET id = id WHERE id = 1", false),
        ("p", "UPDATE a.p SET id = id, w = 5 WHERE id = 1", false),
        ("p", "UPDATE a.p SET id = 10 WHERE id = 1", true),
        ("p", "UPDATE a.p SET id = CASE WHEN id = 2 THEN 20 ELSE id END WHERE id <= 2", false),
        ("k", "UPDATE a.k SET id = id, w = 5 WHERE id = 1", true),
        ("k", "UPDATE a.k SET w = 5 WHERE id = 1", false),
        ("d", "UPDATE a.d SET id = id WHERE id = 1", true),
        ("o", "UPDATE a.o SET id = id WHERE id = 1", true),
        ("r", "UPDATE a.r SET x = 7 WHERE id = 1", false),
        ("r", "UPDATE a.r SET y = 'z' WHERE id = 1", false),
        ("s", "UPDATE a.s SET x = 5 WHERE id = 1", true),
        ("v", "UPDATE a.v SET x = x WHERE id = 1", true),
        ("p", "INSERT INTO a.p VALUES (1, 9) ON CONFLICT (id) DO UPDATE SET id = excluded.id", true),
        ("p", "INSERT INTO a.p VALUES (1, 9) ON CONFLICT (id) DO UPDATE SET w = excluded.w", false),
        ("p", "INSERT INTO a.p VALUES (1, 9) ON CONFLICT (id) DO UPDATE SET id = 1 WHERE false", true),
    ];
    let mut parted = Vec::new();
    for (t, write, refused) in cases {
        run(&mut a, "BEGIN");
        run(&mut a, write);
        let shared = b.execute(&format!(
            "SELECT x.id FROM a.{t} x WHERE x.id = 1 FOR KEY SHARE NOWAIT"
        ));
        match shared {
            Err(e) if refused => assert_eq!(
                e.to_string(),
                format!("could not obtain lock on row in relation \"{t}\"")
            ),
            Ok(_) if !refused => {}
            other => parted.push(format!("{write}: {:?}", other.map(|d| d.rows).map_err(|e| e.to_string()))),
        }
        run(&mut a, "ROLLBACK");
    }
    assert!(parted.is_empty(), "{parted:#?}");
    // A KEY SHARE holder writing the row's other column while an UPDATE setting its key waits for
    // it: 18.6 lets the holder write and commit, then the waiter changes the key.
    run(&mut b, "BEGIN");
    run(&mut b, "SELECT x.id FROM a.p x WHERE x.id = 1 FOR KEY SHARE");
    let w = later(&path, vec!["UPDATE a.p SET id = 10 WHERE id = 1".into()]);
    assert!(waits(&w), "an UPDATE of a key did not wait for a KEY SHARE");
    run(&mut b, "UPDATE a.p SET w = 5 WHERE id = 1");
    run(&mut b, "COMMIT");
    assert_eq!(next(&w).unwrap().rows, 1);
    drop(w);
    assert_eq!(rows(&mut b, "SELECT id, w FROM a.p ORDER BY id"), ["2,2", "10,5"]);
}

#[test]
fn a_join_s_write_meeting_a_commit_reads_its_changed_rows_newest_and_its_joined_row_as_found() {
    // 18.6's answer (`ledgers/costs.md`, Y11 item 2): the rows the commit changed read newest, the
    // joined row as the statement found it, every other row as found.
    let path = made("join-once");
    let mut b = Snail::open_writing(&path).unwrap();
    for st in [
        "CREATE TABLE a.big (id integer NOT NULL, w integer, PRIMARY KEY (id))",
        "INSERT INTO a.big SELECT g, 1 FROM generate_series(1, 20000) g",
        "CREATE TABLE a.twin (id integer NOT NULL, w integer, PRIMARY KEY (id))",
        "INSERT INTO a.twin SELECT g, 1 FROM generate_series(1, 20000) g",
        "CREATE TABLE a.kk (id integer NOT NULL, k integer, PRIMARY KEY (id))",
        "INSERT INTO a.kk VALUES (1, 1)",
    ] {
        run(&mut b, st);
    }
    let a = later_unheld(
        &path,
        vec!["UPDATE a.twin x SET w = x.w + kk.k FROM a.kk kk WHERE kk.id = 1 AND x.w >= 1".into()],
    );
    let alone = next(&a).unwrap();
    drop(a);
    run(&mut b, "BEGIN");
    run(&mut b, "UPDATE a.big SET w = 100 WHERE id = 20000");
    run(&mut b, "UPDATE a.big SET w = 0 WHERE id = 19999");
    run(&mut b, "UPDATE a.kk SET k = 5 WHERE id = 1");
    let a = later_unheld(
        &path,
        vec!["UPDATE a.big x SET w = x.w + kk.k FROM a.kk kk WHERE kk.id = 1 AND x.w >= 1 \
              RETURNING kk.k"
            .into()],
    );
    assert!(waits(&a), "a writer of a block another holds did not wait");
    let met = std::time::Instant::now();
    run(&mut b, "COMMIT");
    let d = next(&a).unwrap();
    eprintln!(
        "the join's write alone: {} pages read, {} written; meeting a commit: {} read, {} written, \
         {:?} from the commit",
        alone.pages_read,
        alone.pages_written,
        d.pages_read,
        d.pages_written,
        met.elapsed()
    );
    // Past the pages alone, neither holding a page: the newest root, the question kept to the keys
    // of the block the commit wrote, its directories and the joined table read again (22, read
    // once); run again, the statement's every page is read again (107).
    assert!(
        d.pages_read <= alone.pages_read + 24,
        "{} pages read meeting a commit, {} alone",
        d.pages_read,
        alone.pages_read
    );
    assert_eq!(d.rows, 19999);
    let ks = d.answer.as_ref().map(shown).unwrap_or_default();
    assert!(ks.len() == 19999 && ks.iter().all(|k| k == "1"), "{:?}", &ks[..ks.len().min(3)]);
    drop(a);
    assert_eq!(
        rows(&mut b, "SELECT count(*), sum(w), min(w), max(w) FROM a.big"),
        ["20000,40097,0,101"]
    );
}

#[test]
fn a_join_s_write_meeting_a_commit_that_cut_a_block_changes_each_row_it_found_once() {
    // 18.6's answer (`ledgers/costs.md`, Y12 item 1): every row found changed once on its newest
    // version, the rows inserted meanwhile left, the row moved out of the conditions left.
    let path = made("join-cut");
    let mut b = Snail::open_writing(&path).unwrap();
    for st in [
        "CREATE TABLE a.big (id integer NOT NULL, w integer, PRIMARY KEY (id))",
        "INSERT INTO a.big SELECT 2 * g, 1 FROM generate_series(1, 20000) g",
        "CREATE TABLE a.kk (id integer NOT NULL, k integer, PRIMARY KEY (id))",
        "INSERT INTO a.kk VALUES (1, 1)",
    ] {
        run(&mut b, st);
    }
    let blocks = |s: &Snail| {
        s.blocks()
            .unwrap()
            .iter()
            .filter(|r| r.order == "big_pkey" && r.column == "id")
            .count()
    };
    let before = blocks(&b);
    run(&mut b, "BEGIN");
    run(&mut b, "INSERT INTO a.big SELECT 2 * g - 1, 1 FROM generate_series(1, 1500) g");
    run(&mut b, "UPDATE a.big SET w = 0 WHERE id = 40000");
    let a = later_unheld(
        &path,
        vec!["UPDATE a.big x SET w = x.w + kk.k FROM a.kk kk WHERE kk.id = 1 AND x.w >= 1".into()],
    );
    assert!(waits(&a), "a writer of a block another holds did not wait");
    run(&mut b, "COMMIT");
    assert!(blocks(&b) > before, "the inserts cut no block: {} blocks", blocks(&b));
    assert_eq!(next(&a).unwrap().rows, 19999);
    drop(a);
    assert_eq!(
        rows(&mut b, "SELECT w, id % 2, count(*) FROM a.big GROUP BY 1, 2 ORDER BY 1, 2"),
        ["0,0,1", "1,1,1500", "2,0,19999"]
    );
}

#[test]
fn a_writer_s_first_write_reads_the_catalog_as_committed_when_it_begins() {
    // 18.6's answer (`ledgers/costs.md`, Y12 item 3): a session connected before another's
    // CREATE TABLE commits finds the table at its first statement after it.
    let path = made("first-catalog");
    let mut a = Snail::open_writing(&path).unwrap();
    let mut b = Snail::open_writing(&path).unwrap();
    run(&mut b, "CREATE TABLE a.p (id integer PRIMARY KEY)");
    run(&mut b, "INSERT INTO a.p VALUES (1)");
    assert_eq!(run(&mut a, "INSERT INTO a.p VALUES (2)").rows, 1);
    assert_eq!(rows(&mut b, "SELECT id FROM a.p ORDER BY id"), ["1", "2"]);
}

#[test]
fn a_question_s_first_round_reads_what_was_committed_when_it_begins() {
    // 18.6's answer (`ledgers/costs.md`, Y12 item 3, R579): a session connected before another's
    // CREATE TABLE and INSERT commit answers its first question after them on them.
    let path = made("first-question");
    let mut a = Snail::open_writing(&path).unwrap();
    let mut i = Snail::open_writing(&path).unwrap();
    let mut r = Snail::open(&path).unwrap();
    let mut b = Snail::open_writing(&path).unwrap();
    // A write alone too: its INSERT … SELECT reads the rows committed since the open, where no
    // commit moved the catalog.
    run(&mut b, "INSERT INTO a.q VALUES (5, true)");
    let d = run(&mut i, "INSERT INTO a.dst (id, w, s) SELECT id + 100, 0, 'w' FROM a.q");
    assert_eq!(d.rows, 5);
    run(&mut b, "CREATE TABLE a.w (id integer PRIMARY KEY)");
    run(&mut b, "INSERT INTO a.w VALUES (1)");
    assert_eq!(rows(&mut a, "SELECT x.id FROM a.w x WHERE x.id = 1 FOR KEY SHARE NOWAIT"), ["1"]);
    assert_eq!(rows(&mut r, "SELECT count(*) FROM a.w"), ["1"]);
    // A first round on an opener whose root no commit moved reads the root again, its 2 pages.
    let mut c = Snail::open(&path).unwrap();
    let (_, first) = c.ask("SELECT count(*) FROM a.w", None).unwrap();
    let (_, again) = c.ask("SELECT count(*) FROM a.w", None).unwrap();
    assert_eq!((first.pages_at_start, again.pages_at_start), (2, 2));
}

/// A write meeting a commit, from a writer holding no page, beside the same write alone on a twin:
/// the setup's statements, then `twin`'s write alone, then the other writer's statements left
/// uncommitted while `write` waits, the commit, and what `write` did.
fn met_unheld(name: &str, setup: &[&str], twin: &str, other: &[&str], write: &str) -> (Done, Done, Snail) {
    let path = made(name);
    let mut b = Snail::open_writing(&path).unwrap();
    for st in setup {
        run(&mut b, st);
    }
    let a = later_unheld(&path, vec![twin.into()]);
    let alone = next(&a).unwrap();
    drop(a);
    run(&mut b, "BEGIN");
    for st in other {
        run(&mut b, st);
    }
    let a = later_unheld(&path, vec![write.into()]);
    assert!(waits(&a), "a writer of a block another holds did not wait");
    run(&mut b, "COMMIT");
    let d = next(&a).unwrap();
    drop(a);
    eprintln!(
        "{name}: alone {} pages read, {} written; meeting a commit {} read, {} written",
        alone.pages_read, alone.pages_written, d.pages_read, d.pages_written
    );
    (alone, d, b)
}

#[test]
fn a_write_through_a_view_meeting_a_commit_reads_again_only_the_rows_the_commit_wrote() {
    // 18.6's answer (`ledgers/costs.md`, Y13 item 1): the row moved out of the view's condition
    // left, the row changed within it written on its newest version, every other row as found.
    let (alone, d, mut b) = met_unheld(
        "view-once",
        &[
            "CREATE TABLE a.big (id integer NOT NULL, w integer, PRIMARY KEY (id))",
            "INSERT INTO a.big SELECT g, 1 FROM generate_series(1, 20000) g",
            "CREATE VIEW a.vb AS SELECT id, w FROM a.big WHERE w >= 0 WITH CHECK OPTION",
            "CREATE TABLE a.twin (id integer NOT NULL, w integer, PRIMARY KEY (id))",
            "INSERT INTO a.twin SELECT g, 1 FROM generate_series(1, 20000) g",
            "CREATE VIEW a.vt AS SELECT id, w FROM a.twin WHERE w >= 0 WITH CHECK OPTION",
        ],
        "UPDATE a.vt SET w = w + 1 WHERE w >= 1",
        &["UPDATE a.big SET w = 100 WHERE id = 20000", "UPDATE a.big SET w = -5 WHERE id = 19999"],
        "UPDATE a.vb SET w = w + 1 WHERE w >= 1",
    );
    assert_eq!(d.rows, 19999);
    assert!(
        d.pages_read <= alone.pages_read + 24,
        "{} pages read meeting a commit, {} alone",
        d.pages_read,
        alone.pages_read
    );
    assert_eq!(
        rows(&mut b, "SELECT count(*), sum(w), min(w), max(w) FROM a.big"),
        ["20000,40092,-5,101"]
    );
}

#[test]
fn a_partitioned_table_s_write_meeting_a_commit_reads_again_only_the_rows_the_commit_wrote() {
    // 18.6's answer (`ledgers/costs.md`, Y13 item 1): in each partition the rows the commit changed
    // read on their newest versions, every other row as found; a row the commit inserted is not the
    // statement's, though it lies in a partition the statement reads after the wait.
    let (alone, d, mut b) = met_unheld(
        "partitioned-once",
        &[
            "CREATE TABLE a.pt (id integer NOT NULL, w integer, PRIMARY KEY (id)) PARTITION BY RANGE (id)",
            "CREATE TABLE a.pt1 PARTITION OF a.pt FOR VALUES FROM (1) TO (10001)",
            "CREATE TABLE a.pt2 PARTITION OF a.pt FOR VALUES FROM (10001) TO (30001)",
            "INSERT INTO a.pt SELECT g, 1 FROM generate_series(1, 20000) g",
            "CREATE TABLE a.tw (id integer NOT NULL, w integer, PRIMARY KEY (id)) PARTITION BY RANGE (id)",
            "CREATE TABLE a.tw1 PARTITION OF a.tw FOR VALUES FROM (1) TO (10001)",
            "CREATE TABLE a.tw2 PARTITION OF a.tw FOR VALUES FROM (10001) TO (30001)",
            "INSERT INTO a.tw SELECT g, 1 FROM generate_series(1, 20000) g",
        ],
        "UPDATE a.tw SET w = w + 1 WHERE w >= 1",
        &[
            "UPDATE a.pt SET w = 100 WHERE id = 20000",
            "UPDATE a.pt SET w = 0 WHERE id = 19999",
            "UPDATE a.pt SET w = 50 WHERE id = 5",
            "INSERT INTO a.pt VALUES (25000, 1)",
        ],
        "UPDATE a.pt SET w = w + 1 WHERE w >= 1",
    );
    assert_eq!(d.rows, 19999);
    // Each partition the commit wrote reads again what one table does.
    assert!(
        d.pages_read <= alone.pages_read + 2 * 24,
        "{} pages read meeting a commit, {} alone",
        d.pages_read,
        alone.pages_read
    );
    assert_eq!(
        rows(&mut b, "SELECT count(*), sum(w), min(w), max(w) FROM a.pt"),
        ["20001,40147,0,101"]
    );
}

#[test]
fn a_partitioned_table_s_write_meeting_a_commit_that_moved_its_row_is_refused_and_writes_nothing() {
    // 18.6's answer (`ledgers/costs.md`, Y15 item 2): the row the commit took to another partition
    // is refused as 18.6 refuses to lock it, SQLSTATE 40001, and nothing of the statement is written.
    let path = made("partitioned-moved");
    let mut b = Snail::open_writing(&path).unwrap();
    for st in [
        "CREATE TABLE a.pt (id integer NOT NULL, w integer, PRIMARY KEY (id)) PARTITION BY RANGE (id)",
        "CREATE TABLE a.pt1 PARTITION OF a.pt FOR VALUES FROM (1) TO (10001)",
        "CREATE TABLE a.pt2 PARTITION OF a.pt FOR VALUES FROM (10001) TO (30001)",
        "INSERT INTO a.pt SELECT g, 1 FROM generate_series(1, 20000) g",
    ] {
        run(&mut b, st);
    }
    run(&mut b, "BEGIN");
    run(&mut b, "UPDATE a.pt SET id = 25000 WHERE id = 5");
    let a = later_unheld(&path, vec!["UPDATE a.pt SET w = w + 1 WHERE w >= 1".into()]);
    assert!(waits(&a), "a writer of a block another holds did not wait");
    run(&mut b, "COMMIT");
    let refused = next(&a).unwrap_err();
    drop(a);
    assert_eq!(
        refused,
        "tuple to be locked was already moved to another partition due to concurrent update"
    );
    assert_eq!(
        rows(&mut b, "SELECT count(*), sum(w), min(w), max(w) FROM a.pt"),
        ["20000,20000,1,1"]
    );
    assert_eq!(rows(&mut b, "SELECT id, w FROM a.pt2 WHERE id = 25000"), ["25000,1"]);
}

#[test]
fn a_write_calling_a_stable_reading_function_meeting_a_commit_reads_again_only_the_rows_the_commit_wrote() {
    // 18.6's answer (`ledgers/costs.md`, Y15 item 2): the row read again on its newest version, and
    // the call's body reading the statement's snapshot for it too (k = 1, not the commit's 5).
    let (alone, d, mut b) = met_unheld(
        "stable-once",
        &[
            "CREATE TABLE a.big (id integer NOT NULL, w integer, PRIMARY KEY (id))",
            "INSERT INTO a.big SELECT g, 1 FROM generate_series(1, 20000) g",
            "CREATE TABLE a.twin (id integer NOT NULL, w integer, PRIMARY KEY (id))",
            "INSERT INTO a.twin SELECT g, 1 FROM generate_series(1, 20000) g",
            "CREATE TABLE a.kk (id integer NOT NULL, k integer, PRIMARY KEY (id))",
            "INSERT INTO a.kk VALUES (1, 1)",
            "CREATE FUNCTION a.lim() RETURNS integer LANGUAGE sql STABLE AS 'SELECT min(k) FROM a.kk'",
        ],
        "UPDATE a.twin SET w = w + a.lim() WHERE w >= a.lim()",
        &[
            "UPDATE a.big SET w = 100 WHERE id = 20000",
            "UPDATE a.big SET w = 0 WHERE id = 19999",
            "UPDATE a.kk SET k = 5",
        ],
        "UPDATE a.big SET w = w + a.lim() WHERE w >= a.lim()",
    );
    assert_eq!(d.rows, 19999);
    assert!(
        d.pages_read <= alone.pages_read + 24,
        "{} pages read meeting a commit, {} alone",
        d.pages_read,
        alone.pages_read
    );
    assert_eq!(
        rows(&mut b, "SELECT count(*), sum(w), min(w), max(w) FROM a.big"),
        ["20000,40097,0,101"]
    );
}

#[test]
fn a_write_calling_a_volatile_reading_function_meeting_a_commit_reads_the_commit_only_for_the_rows_read_again() {
    // 18.6's answer (`ledgers/costs.md`, Y13 item 1, Y19 item 1): the rows written before the wait
    // call the body on what was committed then (k = 1), the row read again after it on the
    // commit's (k = 5); the row moved out of the conditions left.
    let (alone, d, mut b) = met_unheld(
        "volatile-once",
        &[
            "CREATE TABLE a.big (id integer NOT NULL, w integer, PRIMARY KEY (id))",
            "INSERT INTO a.big SELECT g, 1 FROM generate_series(1, 20000) g",
            "CREATE TABLE a.twin (id integer NOT NULL, w integer, PRIMARY KEY (id))",
            "INSERT INTO a.twin SELECT g, 1 FROM generate_series(1, 20000) g",
            "CREATE TABLE a.kk (id integer NOT NULL, k integer, PRIMARY KEY (id))",
            "INSERT INTO a.kk VALUES (1, 1)",
            "CREATE FUNCTION a.vlim() RETURNS integer LANGUAGE sql VOLATILE AS 'SELECT min(k) FROM a.kk'",
        ],
        "UPDATE a.twin SET w = w + a.vlim() WHERE w >= 1",
        &[
            "UPDATE a.big SET w = 100 WHERE id = 20000",
            "UPDATE a.big SET w = 0 WHERE id = 19999",
            "UPDATE a.kk SET k = 5",
        ],
        "UPDATE a.big SET w = w + a.vlim() WHERE w >= 1",
    );
    assert_eq!(d.rows, 19999);
    assert!(
        d.pages_read <= alone.pages_read + 24,
        "{} pages read meeting a commit, {} alone",
        d.pages_read,
        alone.pages_read
    );
    assert_eq!(
        rows(&mut b, "SELECT w, count(*) FROM a.big GROUP BY 1 ORDER BY 1"),
        ["0,1", "2,19998", "105,1"]
    );
}

#[test]
fn a_write_drawing_from_a_sequence_meeting_a_commit_draws_again_only_for_the_rows_read_again() {
    // 18.6's answer (`ledgers/costs.md`, Y13 item 1, Y19 item 2): every row first found draws, the
    // row moved out of the conditions too, and the row read again draws once more: `last_value`
    // 20001, rows 19998, 19999 and 20000 at 19998, 0 and 20001.
    let (alone, d, mut b) = met_unheld(
        "draw-once",
        &[
            "CREATE TABLE a.big (id integer NOT NULL, w integer, PRIMARY KEY (id))",
            "INSERT INTO a.big SELECT g, 1 FROM generate_series(1, 20000) g",
            "CREATE TABLE a.twin (id integer NOT NULL, w integer, PRIMARY KEY (id))",
            "INSERT INTO a.twin SELECT g, 1 FROM generate_series(1, 20000) g",
            "CREATE SEQUENCE a.sq",
            "CREATE SEQUENCE a.sq2",
        ],
        "UPDATE a.twin SET w = nextval('a.sq2') WHERE w >= 1",
        &["UPDATE a.big SET w = 100 WHERE id = 20000", "UPDATE a.big SET w = 0 WHERE id = 19999"],
        "UPDATE a.big SET w = nextval('a.sq') WHERE w >= 1",
    );
    assert_eq!(d.rows, 19999);
    assert!(
        d.pages_read <= alone.pages_read + 24,
        "{} pages read meeting a commit, {} alone",
        d.pages_read,
        alone.pages_read
    );
    assert_eq!(
        rows(&mut b, "SELECT count(*), sum(w), min(w), max(w) FROM a.big"),
        ["20000,199990002,0,20001"]
    );
    assert_eq!(rows(&mut b, "SELECT last_value FROM a.sq"), ["20001"]);
    assert_eq!(
        rows(&mut b, "SELECT id, w FROM a.big WHERE id >= 19998 ORDER BY id"),
        ["19998,19998", "19999,0", "20000,20001"]
    );
}

#[test]
fn a_write_met_by_a_commit_in_its_middle_reads_the_commit_for_the_row_read_again_and_draws_in_place() {
    // 18.6's answers (`ledgers/costs.md`, Y19 follow-up, `tmp/y19/ask1.out`): the draw of the row
    // read again falls in its place, the rows after it drawing on (row 10000 at 10001, 10001 at
    // 10002, `last_value` 20001). The VOLATILE call: 18.6 gives the commit's k = 5 to every row
    // after the wait in its heap's order (10001 to 20000 at 6); the snail, holding no heap order,
    // to the row the commit changed alone (a reading for Kenny).
    let (_, d, mut b) = met_unheld(
        "middle-once",
        &[
            "CREATE TABLE a.big (id integer NOT NULL, w integer, PRIMARY KEY (id))",
            "INSERT INTO a.big SELECT g, 1 FROM generate_series(1, 20000) g",
            "CREATE TABLE a.twin (id integer NOT NULL, w integer, PRIMARY KEY (id))",
            "INSERT INTO a.twin SELECT g, 1 FROM generate_series(1, 20000) g",
            "CREATE SEQUENCE a.sq",
            "CREATE SEQUENCE a.sq2",
        ],
        "UPDATE a.twin SET w = nextval('a.sq2') WHERE w >= 1",
        &["UPDATE a.big SET w = 100 WHERE id = 10000"],
        "UPDATE a.big SET w = nextval('a.sq') WHERE w >= 1",
    );
    assert_eq!(d.rows, 20000);
    assert_eq!(
        rows(&mut b, "SELECT count(*), sum(w), min(w), max(w) FROM a.big"),
        ["20000,200020001,1,20001"]
    );
    assert_eq!(rows(&mut b, "SELECT last_value FROM a.sq"), ["20001"]);
    assert_eq!(
        rows(&mut b, "SELECT id, w FROM a.big WHERE id BETWEEN 9999 AND 10001 OR id = 20000 ORDER BY id"),
        ["9999,9999", "10000,10001", "10001,10002", "20000,20001"]
    );
    let (_, _, mut b) = met_unheld(
        "middle-volatile",
        &[
            "CREATE TABLE a.big (id integer NOT NULL, w integer, PRIMARY KEY (id))",
            "INSERT INTO a.big SELECT g, 1 FROM generate_series(1, 20000) g",
            "CREATE TABLE a.twin (id integer NOT NULL, w integer, PRIMARY KEY (id))",
            "INSERT INTO a.twin SELECT g, 1 FROM generate_series(1, 20000) g",
            "CREATE TABLE a.kk (id integer NOT NULL, k integer, PRIMARY KEY (id))",
            "INSERT INTO a.kk VALUES (1, 1)",
            "CREATE FUNCTION a.vlim() RETURNS integer LANGUAGE sql VOLATILE AS 'SELECT min(k) FROM a.kk'",
        ],
        "UPDATE a.twin SET w = w + a.vlim() WHERE w >= 1",
        &["UPDATE a.big SET w = 100 WHERE id = 10000", "UPDATE a.kk SET k = 5"],
        "UPDATE a.big SET w = w + a.vlim() WHERE w >= 1",
    );
    assert_eq!(
        rows(&mut b, "SELECT w, count(*), min(id), max(id) FROM a.big GROUP BY 1 ORDER BY 1"),
        ["2,19999,1,20000", "105,1,10000,10000"]
    );
}

#[test]
fn a_volatile_call_reading_the_table_written_met_by_a_commit_reads_the_commit_only_for_the_row_read_again() {
    // 18.6's answers (`ledgers/costs.md`, Y19 follow-up, `tmp/y19/ask1.out`): each call counts the
    // rows at 2 or more as its statement sees them, the statement's own writes before it among
    // them: alone every row 0; met by a commit setting 20000 to 100, the rows before the wait 0,
    // the row read again 1.
    let (alone, _, mut b) = met_unheld(
        "volatile-own",
        &[
            "CREATE TABLE a.big (id integer NOT NULL, w integer, PRIMARY KEY (id))",
            "INSERT INTO a.big SELECT g, 1 FROM generate_series(1, 20000) g",
            "CREATE TABLE a.twin (id integer NOT NULL, w integer, PRIMARY KEY (id))",
            "INSERT INTO a.twin SELECT g, 1 FROM generate_series(1, 20000) g",
            "CREATE FUNCTION a.vtwo() RETURNS bigint LANGUAGE sql VOLATILE AS 'SELECT count(*) FROM a.big WHERE w >= 2'",
            "CREATE FUNCTION a.wtwo() RETURNS bigint LANGUAGE sql VOLATILE AS 'SELECT count(*) FROM a.twin WHERE w >= 2'",
        ],
        "UPDATE a.twin SET w = a.wtwo() WHERE id >= 19990",
        &["UPDATE a.big SET w = 100 WHERE id = 20000"],
        "UPDATE a.big SET w = a.vtwo() WHERE id >= 19990",
    );
    assert_eq!(alone.rows, 11);
    assert_eq!(
        rows(&mut b, "SELECT id, w FROM a.twin WHERE id >= 19998 ORDER BY id"),
        ["19998,0", "19999,0", "20000,0"]
    );
    assert_eq!(
        rows(&mut b, "SELECT id, w FROM a.big WHERE id >= 19988 ORDER BY id"),
        [
            "19988,1", "19989,1", "19990,0", "19991,0", "19992,0", "19993,0", "19994,0", "19995,0",
            "19996,0", "19997,0", "19998,0", "19999,0", "20000,1"
        ]
    );
}

#[test]
fn a_locking_read_under_a_limit_sorts_a_run_at_a_time_unbounded_along_the_order() {
    // 18.6's answers (`ledgers/costs.md`, Y33 item 3, W445): under its LockRows the Incremental Sort
    // takes no bound, so it reads 32 rows and on to where `a` changes, `a` = 26 its last; a row it
    // never reaches divides by zero unread, one it reaches refuses.
    let path = made("unbounded");
    let mut w = Snail::open_writing(&path).unwrap();
    run(&mut w, "CREATE TABLE a.k (a integer, b integer, v integer, PRIMARY KEY (a, b))");
    run(&mut w, "INSERT INTO a.k SELECT g / 10, g % 10, g FROM generate_series(1, 300) g");
    let q = |v: i32, order: &str, tail: &str| {
        format!("SELECT k.a, k.v FROM a.k k WHERE 1 / (k.v - {v}) < 1 ORDER BY {order} LIMIT 3{tail}")
    };
    for tail in [
        " FOR UPDATE",
        " FOR SHARE",
        " FOR NO KEY UPDATE",
        " FOR KEY SHARE",
        " FOR UPDATE SKIP LOCKED",
        " FOR UPDATE NOWAIT",
    ] {
        assert_eq!(rows(&mut w, &q(11, "1 DESC, 2", tail)), ["30,300", "29,290", "29,291"], "{tail}");
    }
    assert_eq!(rows(&mut w, &q(21, "1 DESC, 2", " FOR UPDATE")), ["30,300", "29,290", "29,291"]);
    assert_eq!(refused(&mut w, &q(281, "1 DESC, 2", " FOR UPDATE")), "division by zero");
    assert_eq!(rows(&mut w, &q(281, "1 DESC, 2", "")), ["30,300", "29,290", "29,291"]);
    assert_eq!(rows(&mut w, &q(290, "1, 2 DESC", " FOR UPDATE")), ["0,9", "0,8", "0,7"]);
    assert_eq!(rows(&mut w, &q(11, "1 DESC, 2 DESC", " FOR UPDATE")), ["30,300", "29,299", "29,298"]);
    assert_eq!(
        rows(&mut w, "SELECT k.a, k.v FROM a.k k WHERE 1 / (k.v - 11) < 1 ORDER BY 1 DESC, 2 LIMIT 3 OFFSET 2 FOR UPDATE"),
        ["29,291", "29,292", "29,293"]
    );
    assert_eq!(
        rows(&mut w, "SELECT k.a, k.b FROM a.k k WHERE 1 / (k.v - 11) < 1 ORDER BY 1 DESC, 2 LIMIT 3 FOR UPDATE"),
        ["30,0", "29,0", "29,1"]
    );
}

#[test]
fn a_limit_ordered_by_an_items_place_alone_reads_the_order_no_further_than_its_rows() {
    // 18.6's answers (`ledgers/costs.md`, Y34, W459): its Index Scan Backward under its
    // Limit reads three rows, ties in the order's own direction; a row past them divides by zero
    // unread, with FOR UPDATE or without.
    let path = made("place_alone");
    let mut w = Snail::open_writing(&path).unwrap();
    run(&mut w, "CREATE TABLE a.k (a integer, b integer, v integer, PRIMARY KEY (a, b))");
    run(&mut w, "INSERT INTO a.k SELECT g / 10, g % 10, g FROM generate_series(1, 300) g");
    run(&mut w, "CREATE TABLE a.n (id integer PRIMARY KEY)");
    run(&mut w, "INSERT INTO a.n SELECT g FROM generate_series(1, 3000) g");
    for tail in ["", " FOR UPDATE"] {
        let k = |items: &str, v: i32, order: &str, rest: &str| {
            format!("SELECT {items} FROM a.k k WHERE 1 / (k.v - {v}) < 1 ORDER BY {order} LIMIT {rest}{tail}")
        };
        assert_eq!(rows(&mut w, &k("k.a, k.v", 11, "1 DESC", "3")), ["30,300", "29,299", "29,298"], "{tail}");
        assert_eq!(
            rows(&mut w, &k("k.a, k.b, k.v", 11, "1 DESC", "3")),
            ["30,0,300", "29,9,299", "29,8,298"],
            "{tail}"
        );
        assert_eq!(rows(&mut w, &k("k.a AS x, k.v", 11, "x DESC", "3")), ["30,300", "29,299", "29,298"], "{tail}");
        assert_eq!(rows(&mut w, &k("k.a, k.v", 11, "1 DESC", "3 OFFSET 2")), ["29,298", "29,297", "29,296"], "{tail}");
        let n = |v: i32, order: &str| {
            format!("SELECT n.id FROM a.n n WHERE 1 / (n.id - {v}) < 1 ORDER BY {order} LIMIT 3{tail}")
        };
        assert_eq!(rows(&mut w, &n(11, "1 DESC")), ["3000", "2999", "2998"], "{tail}");
    }
    assert_eq!(
        rows(&mut w, "SELECT k.a, k.v FROM a.k k WHERE 1 / (k.v - 11) < 1 ORDER BY 1 DESC LIMIT 15")[11..],
        ["28,289", "28,288", "28,287", "28,286"]
    );
    assert_eq!(
        refused(&mut w, "SELECT k.a, k.v FROM a.k k WHERE 1 / (k.v - 11) < 1 ORDER BY 1 DESC NULLS LAST LIMIT 3"),
        "division by zero"
    );
    assert_eq!(
        rows(&mut w, "SELECT k.v AS a, k.a FROM a.k k WHERE 1 / (k.v - 11) < 1 ORDER BY k.a DESC LIMIT 3"),
        ["300,30", "299,29", "298,29"]
    );
    assert_eq!(
        refused(&mut w, "SELECT k.v AS a, k.b FROM a.k k WHERE 1 / (k.v - 11) < 1 ORDER BY a DESC LIMIT 3"),
        "division by zero"
    );
}

#[test]
fn a_limit_ordered_by_an_items_place_alone_ascending_reads_the_order_no_further_than_its_rows() {
    // 18.6's answers (`ledgers/costs.md`, Y35, W462): its Index Scan under its Limit reads three
    // rows, ties in the order's own direction; a row past them divides by zero unread, with FOR
    // UPDATE or without.
    let path = made("place_alone_up");
    let mut w = Snail::open_writing(&path).unwrap();
    run(&mut w, "CREATE TABLE a.k (a integer, b integer, v integer, PRIMARY KEY (a, b))");
    run(&mut w, "INSERT INTO a.k SELECT g / 10, g % 10, g FROM generate_series(1, 300) g");
    run(&mut w, "CREATE TABLE a.n (id integer PRIMARY KEY)");
    run(&mut w, "INSERT INTO a.n SELECT g FROM generate_series(1, 3000) g");
    for tail in ["", " FOR UPDATE"] {
        let k = |items: &str, order: &str, rest: &str| {
            format!("SELECT {items} FROM a.k k WHERE 1 / (k.v - 290) < 1 ORDER BY {order} LIMIT {rest}{tail}")
        };
        assert_eq!(rows(&mut w, &k("k.a, k.v", "1", "3")), ["0,1", "0,2", "0,3"], "{tail}");
        assert_eq!(rows(&mut w, &k("k.a, k.b, k.v", "1", "3")), ["0,1,1", "0,2,2", "0,3,3"], "{tail}");
        assert_eq!(rows(&mut w, &k("k.a AS x, k.v", "x", "3")), ["0,1", "0,2", "0,3"], "{tail}");
        assert_eq!(rows(&mut w, &k("k.a, k.v", "1", "3 OFFSET 2")), ["0,3", "0,4", "0,5"], "{tail}");
        assert_eq!(rows(&mut w, &k("k.v AS a, k.a", "k.a", "3")), ["1,0", "2,0", "3,0"], "{tail}");
        let n = |order: &str, rest: &str| {
            format!("SELECT n.id AS y FROM a.n n WHERE 1 / (n.id - 2990) < 1 ORDER BY {order} LIMIT {rest}{tail}")
        };
        assert_eq!(rows(&mut w, &n("1", "3")), ["1", "2", "3"], "{tail}");
        assert_eq!(rows(&mut w, &n("y", "3 OFFSET 1")), ["2", "3", "4"], "{tail}");
    }
    assert_eq!(
        rows(&mut w, "SELECT k.a, k.v FROM a.k k WHERE 1 / (k.v - 290) < 1 ORDER BY 1 LIMIT 15")[8..],
        ["0,9", "1,10", "1,11", "1,12", "1,13", "1,14", "1,15"]
    );
    assert_eq!(
        refused(&mut w, "SELECT k.a, k.v FROM a.k k WHERE 1 / (k.v - 290) < 1 ORDER BY 1 NULLS FIRST LIMIT 3"),
        "division by zero"
    );
    assert_eq!(
        refused(&mut w, "SELECT k.v AS a, k.b FROM a.k k WHERE 1 / (k.v - 290) < 1 ORDER BY a LIMIT 3"),
        "division by zero"
    );
}
