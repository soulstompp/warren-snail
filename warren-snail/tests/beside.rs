//! A transaction of one snapshot on two versions of each block it writes: the one its snapshot reads
//! with its own rows, and the newest, which its commit writes with those same rows. Two transactions
//! writing different rows of one block both commit, and only the same row changed since the snapshot
//! is refused, by the table's key; a block cut or let go since the snapshot among them.
#![cfg(feature = "standalone")]

mod weather;

use std::path::{Path, PathBuf};
use warren_snail::catalog::Catalog;
use warren_snail::read::{Done, Snail};
use warren_snail::values::{push_datum, Values};
use warren_snail::write::Rows;
use weather::{cell, one, tmp, write};

const DDL: &str = "CREATE SCHEMA s; CREATE TABLE s.t (id integer NOT NULL, v integer NOT NULL, PRIMARY KEY (id));";
const ROWS: i32 = 2048;
/// Two rows of the second block, which holds every sixteenth id from 16,384.
const C: i32 = 17600;
const D: i32 = 17616;
const LEVELS: [&str; 2] = ["REPEATABLE READ", "SERIALIZABLE"];

fn made(name: &str) -> PathBuf {
    made_of(name, ROWS)
}

/// A snail of `rows` rows, every sixteenth id from 0, 1,024 a block.
fn made_of(name: &str, rows: i32) -> PathBuf {
    let path = tmp(&format!("beside-{name}.snail"));
    let catalog = Catalog::parse(DDL).unwrap();
    let table = catalog.table("s.t").unwrap();
    let columns = table
        .columns
        .iter()
        .map(|c| {
            let mut v = Values::new(c.ty);
            for i in 0..rows {
                push_datum(
                    &mut v,
                    &warren_snail::composed::scalar_in(c.ty, &(i * 16).to_string()).unwrap(),
                );
            }
            v
        })
        .collect();
    write(&path, &catalog, &[("s.t".into(), Rows { columns })]).unwrap();
    path
}

fn open(path: &Path) -> Snail {
    Snail::open_writing(path).unwrap()
}

fn run(w: &mut Snail, sql: &str) -> Done {
    w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

fn refused(w: &mut Snail, sql: &str) -> String {
    match w.execute(sql) {
        Ok(d) => panic!("{sql}: {d:?}"),
        Err(e) => e.to_string(),
    }
}

fn value(w: &mut Snail, id: i32) -> i64 {
    let sql = format!("SELECT sum(t.v) FROM s.t t WHERE t.id = {id}");
    one(&w.ask(&sql, None).unwrap_or_else(|e| panic!("{sql}: {e}")).0)
}

fn count(w: &mut Snail, sql: &str) -> i64 {
    one(&w.ask(sql, None).unwrap_or_else(|e| panic!("{sql}: {e}")).0)
}

/// Every row of a block read by the table's order: the second block's whole rows.
const SECOND_BLOCK: &str = "SELECT count(*) FROM s.t t WHERE t.id >= 16384";

/// The rows of a snail in a new reader, by a count of them and a sum of their values.
fn after(path: &Path) -> (i64, i64) {
    let mut c = Snail::open(path).unwrap();
    (
        count(&mut c, "SELECT count(*) FROM s.t t"),
        count(&mut c, "SELECT sum(t.v) FROM s.t t"),
    )
}

fn blocks_of(path: &Path, order: &str) -> Vec<u64> {
    Snail::open(path)
        .unwrap()
        .blocks()
        .unwrap()
        .iter()
        .filter(|r| r.column == "id" && r.order == order)
        .map(|r| r.rows)
        .collect()
}

#[test]
fn the_rows_written_lie_in_one_block() {
    let path = made("one-block");
    assert_eq!(blocks_of(&path, "t_pkey"), [1024, 1024]);
    let mut w = open(&path);
    run(&mut w, &format!("UPDATE s.t SET v = 1 WHERE id = {C}"));
    run(&mut w, &format!("UPDATE s.t SET v = 2 WHERE id = {D}"));
    assert_eq!(blocks_of(&path, "t_pkey"), [1024, 1024]);
}

/// A table whose rows lie in one block on its order and in two on a strand, so that each transaction
/// reads its own rows along the strand without looking at the other's.
const STRANDED: &str =
    "CREATE SCHEMA s; CREATE TABLE s.i (id integer NOT NULL, g integer NOT NULL, v integer NOT NULL, \
                        PRIMARY KEY (id)); CREATE INDEX i_g ON s.i (g);";

fn stranded(name: &str) -> PathBuf {
    let path = tmp(&format!("beside-{name}.snail"));
    let catalog = Catalog::parse(STRANDED).unwrap();
    let table = catalog.table("s.i").unwrap();
    let columns = table
        .columns
        .iter()
        .map(|c| {
            let mut v = Values::new(c.ty);
            for i in 0..ROWS {
                // Every second row's g far above the others'.
                let value = match c.name.as_str() {
                    "g" if i % 2 == 0 => i * 16,
                    "g" => i * 16 + 1_048_576,
                    _ => i * 16,
                };
                push_datum(
                    &mut v,
                    &warren_snail::composed::scalar_in(c.ty, &value.to_string()).unwrap(),
                );
            }
            v
        })
        .collect();
    write(&path, &catalog, &[("s.i".into(), Rows { columns })]).unwrap();
    path
}

#[test]
fn two_inserts_into_one_block_both_commit_each_read_seeing_its_own_snapshot_and_rows() {
    for level in LEVELS {
        let path = stranded(&format!("inserts-{}", level.replace(' ', "-")));
        let (mut a, mut b, mut c) = (open(&path), open(&path), open(&path));
        assert_eq!(blocks_of(&path, "i_pkey").len(), 2);
        assert_eq!(blocks_of(&path, "i_g").len(), 2);
        run(&mut a, &format!("BEGIN ISOLATION LEVEL {level}"));
        run(&mut b, &format!("BEGIN ISOLATION LEVEL {level}"));
        // Each takes its snapshot; a third's commit lands after it, in the block both write.
        let (low, high) = (
            "SELECT count(*) FROM s.i t WHERE t.g >= 0 AND t.g < 30000",
            "SELECT count(*) FROM s.i t WHERE t.g >= 1048592",
        );
        let by = Some("i_g");
        let lows = one(&a.ask(low, by).unwrap().0);
        let highs = one(&b.ask(high, by).unwrap().0);
        assert!(lows > 0 && highs > 0);
        run(&mut c, "INSERT INTO s.i (id, g, v) VALUES (17, 29999, 1)");
        run(&mut c, "INSERT INTO s.i (id, g, v) VALUES (33, 1099999, 1)");
        // Both rows lie in the first block of the table's order, each in its own of the strand's.
        run(&mut a, "INSERT INTO s.i (id, g, v) VALUES (1, 1, 1)");
        run(&mut b, "INSERT INTO s.i (id, g, v) VALUES (2, 1048600, 1)");
        // Each reads its snapshot and its own row, neither the third's nor the other's.
        assert_eq!(one(&a.ask(low, by).unwrap().0), lows + 1);
        assert_eq!(one(&b.ask(high, by).unwrap().0), highs + 1);
        let own = |w: &mut Snail, g: i32| {
            let sql = format!("SELECT count(*) FROM s.i t WHERE t.g = {g}");
            one(&w.ask(&sql, by).unwrap().0)
        };
        assert_eq!(own(&mut a, 1), 1, "{level}: its own row");
        assert_eq!(own(&mut b, 1_048_600), 1, "{level}: its own row");
        run(&mut a, "COMMIT");
        // The other's commit is not its to see.
        assert_eq!(one(&b.ask(high, by).unwrap().0), highs + 1);
        assert_eq!(own(&mut b, 1_048_601), 0, "{level}: a row none wrote");
        run(&mut b, "COMMIT");
        let mut r = Snail::open(&path).unwrap();
        assert_eq!(
            one(&r.ask("SELECT count(*) FROM s.i t", None).unwrap().0),
            i64::from(ROWS) + 4,
            "{level}"
        );
        for id in [1, 2, 17, 33] {
            let on_id = format!("SELECT count(*) FROM s.i t WHERE t.id = {id}");
            assert_eq!(one(&r.ask(&on_id, None).unwrap().0), 1, "{level}: {id}");
        }
    }
}

#[test]
fn at_repeatable_read_two_writers_of_different_rows_of_one_block_both_commit() {
    let path = made("different");
    let (mut a, mut b) = (open(&path), open(&path));
    let before = after(&path).1;
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    run(&mut b, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(value(&mut a, C), i64::from(C));
    assert_eq!(value(&mut b, D), i64::from(D));
    run(&mut a, &format!("UPDATE s.t SET v = 1 WHERE id = {C}"));
    // No wait for the first's end, as PostgreSQL has none: the second's row is its own.
    run(&mut b, &format!("UPDATE s.t SET v = 2 WHERE id = {D}"));
    assert_eq!((value(&mut a, C), value(&mut a, D)), (1, i64::from(D)));
    assert_eq!((value(&mut b, C), value(&mut b, D)), (i64::from(C), 2));
    // The later commit first.
    run(&mut b, "COMMIT");
    assert_eq!((value(&mut a, C), value(&mut a, D)), (1, i64::from(D)));
    run(&mut a, "COMMIT");
    assert_eq!(
        after(&path),
        (
            i64::from(ROWS),
            before - i64::from(C) - i64::from(D) + 1 + 2
        )
    );
    let mut r = Snail::open(&path).unwrap();
    assert_eq!((value(&mut r, C), value(&mut r, D)), (1, 2));
}

#[test]
fn an_update_a_delete_and_an_insert_each_of_its_own_row_of_one_block_all_commit() {
    for level in LEVELS {
        let path = made(&format!("kinds-{}", level.replace(' ', "-")));
        let (mut a, mut b, mut c) = (open(&path), open(&path), open(&path));
        run(&mut a, &format!("BEGIN ISOLATION LEVEL {level}"));
        run(&mut b, &format!("BEGIN ISOLATION LEVEL {level}"));
        run(&mut c, &format!("BEGIN ISOLATION LEVEL {level}"));
        run(
            &mut a,
            &format!("INSERT INTO s.t (id, v) VALUES ({}, 1)", C + 1),
        );
        run(
            &mut b,
            &format!("INSERT INTO s.t (id, v) VALUES ({}, 2)", C + 2),
        );
        run(
            &mut c,
            &format!("INSERT INTO s.t (id, v) VALUES ({}, 3)", C + 3),
        );
        for w in [&mut a, &mut b, &mut c] {
            run(w, "COMMIT");
        }
        assert_eq!(after(&path).0, i64::from(ROWS) + 3, "{level}");
        // By key, at REPEATABLE READ; SERIALIZABLE's reads mark the block they look in.
        if level == "REPEATABLE READ" {
            let (mut a, mut b, mut c) = (open(&path), open(&path), open(&path));
            run(&mut a, &format!("BEGIN ISOLATION LEVEL {level}"));
            run(&mut b, &format!("BEGIN ISOLATION LEVEL {level}"));
            run(&mut c, &format!("BEGIN ISOLATION LEVEL {level}"));
            run(&mut a, &format!("UPDATE s.t SET v = -1 WHERE id = {C}"));
            run(&mut b, &format!("DELETE FROM s.t WHERE id = {D}"));
            run(
                &mut c,
                &format!("INSERT INTO s.t (id, v) VALUES ({}, 4)", D + 1),
            );
            for w in [&mut b, &mut c, &mut a] {
                run(w, "COMMIT");
            }
            let mut r = Snail::open(&path).unwrap();
            assert_eq!(value(&mut r, C), -1);
            assert_eq!(
                count(
                    &mut r,
                    &format!("SELECT count(*) FROM s.t t WHERE t.id = {D}")
                ),
                0
            );
            assert_eq!(value(&mut r, D + 1), 4);
            assert_eq!(after(&path).0, i64::from(ROWS) + 3);
        }
    }
}

#[test]
fn at_serializable_two_updates_of_one_block_by_key_both_commit_and_by_ranges_meet() {
    // By key each marks its row and the block's gaps, and writes its row in place.
    let path = made("marked");
    let (mut a, mut b) = (open(&path), open(&path));
    run(&mut a, "BEGIN ISOLATION LEVEL SERIALIZABLE");
    run(&mut b, "BEGIN ISOLATION LEVEL SERIALIZABLE");
    run(&mut a, &format!("UPDATE s.t SET v = 1 WHERE id = {C}"));
    run(&mut b, &format!("UPDATE s.t SET v = 2 WHERE id = {D}"));
    run(&mut a, "COMMIT");
    run(&mut b, "COMMIT");
    let mut r = Snail::open(&path).unwrap();
    assert_eq!((value(&mut r, C), value(&mut r, D)), (1, 2));
    // By a range each scan marks the block whole, so each write meets the other's scan.
    let path = made("ranged");
    let (mut a, mut b) = (open(&path), open(&path));
    run(&mut a, "BEGIN ISOLATION LEVEL SERIALIZABLE");
    run(&mut b, "BEGIN ISOLATION LEVEL SERIALIZABLE");
    run(
        &mut a,
        &format!("UPDATE s.t SET v = 1 WHERE id BETWEEN {C} AND {}", C + 8),
    );
    run(
        &mut b,
        &format!("UPDATE s.t SET v = 2 WHERE id BETWEEN {D} AND {}", D + 8),
    );
    run(&mut a, "COMMIT");
    let e = refused(&mut b, "COMMIT");
    assert!(
        e.starts_with("could not serialize access due to read/write dependencies"),
        "{e}"
    );
    let mut r = Snail::open(&path).unwrap();
    assert_eq!((value(&mut r, C), value(&mut r, D)), (1, i64::from(D)));
}

#[test]
fn the_same_row_changed_since_is_refused_by_the_table_s_key_in_postgresql_s_words() {
    for level in LEVELS {
        let path = made(&format!("same-{}", level.replace(' ', "-")));
        let (mut a, mut b) = (open(&path), open(&path));
        let start = |a: &mut Snail| {
            run(a, &format!("BEGIN ISOLATION LEVEL {level}"));
            assert_eq!(count(a, "SELECT count(*) FROM s.t t WHERE t.id = 0"), 1);
        };
        // An update of a row updated since.
        start(&mut a);
        run(&mut b, &format!("UPDATE s.t SET v = 5 WHERE id = {C}"));
        assert_eq!(
            refused(&mut a, &format!("UPDATE s.t SET v = 6 WHERE id = {C}")),
            "could not serialize access due to concurrent update",
            "{level}"
        );
        run(&mut a, "ROLLBACK");
        // A delete of a row updated since.
        start(&mut a);
        run(&mut b, &format!("UPDATE s.t SET v = 7 WHERE id = {C}"));
        assert_eq!(
            refused(&mut a, &format!("DELETE FROM s.t WHERE id = {C}")),
            "could not serialize access due to concurrent update",
            "{level}"
        );
        run(&mut a, "ROLLBACK");
        // An update of a row deleted since.
        start(&mut a);
        run(&mut b, &format!("DELETE FROM s.t WHERE id = {D}"));
        assert_eq!(
            refused(&mut a, &format!("UPDATE s.t SET v = 6 WHERE id = {D}")),
            "could not serialize access due to concurrent delete",
            "{level}"
        );
        run(&mut a, "ROLLBACK");
        // A delete of a row deleted since.
        run(&mut b, &format!("INSERT INTO s.t (id, v) VALUES ({D}, 1)"));
        start(&mut a);
        run(&mut b, &format!("DELETE FROM s.t WHERE id = {D}"));
        assert_eq!(
            refused(&mut a, &format!("DELETE FROM s.t WHERE id = {D}")),
            "could not serialize access due to concurrent delete",
            "{level}"
        );
        run(&mut a, "ROLLBACK");
        // A row whose key another changed since moved: an update.
        run(&mut b, &format!("INSERT INTO s.t (id, v) VALUES ({D}, 1)"));
        start(&mut a);
        run(
            &mut b,
            &format!("UPDATE s.t SET id = {} WHERE id = {D}", D + 1),
        );
        assert_eq!(
            refused(&mut a, &format!("UPDATE s.t SET v = 6 WHERE id = {D}")),
            "could not serialize access due to concurrent update",
            "{level}"
        );
        run(&mut a, "ROLLBACK");
        // A row the statement leaves as it was, another having changed it since, is refused all the same.
        start(&mut a);
        run(&mut b, &format!("UPDATE s.t SET v = 8 WHERE id = {C}"));
        assert_eq!(
            refused(&mut a, &format!("UPDATE s.t SET v = 7 WHERE id = {C}")),
            "could not serialize access due to concurrent update",
            "{level}"
        );
        run(&mut a, "ROLLBACK");
        // Its own row is its own: a row it changed, changed again.
        start(&mut a);
        run(
            &mut b,
            &format!("UPDATE s.t SET v = 9 WHERE id = {}", C + 32),
        );
        run(&mut a, &format!("UPDATE s.t SET v = 10 WHERE id = {C}"));
        run(&mut a, &format!("UPDATE s.t SET v = 11 WHERE id = {C}"));
        assert_eq!(value(&mut a, C), 11);
        run(&mut a, &format!("DELETE FROM s.t WHERE id = {C}"));
        assert_eq!(
            count(
                &mut a,
                &format!("SELECT count(*) FROM s.t t WHERE t.id = {C}")
            ),
            0
        );
        run(&mut a, &format!("INSERT INTO s.t (id, v) VALUES ({C}, 12)"));
        assert_eq!(value(&mut a, C), 12);
        run(&mut a, "COMMIT");
        let mut r = Snail::open(&path).unwrap();
        assert_eq!(value(&mut r, C), 12, "{level}");
        assert_eq!(value(&mut r, C + 32), 9, "{level}");
    }
}

#[test]
fn a_key_another_committed_since_is_refused_and_one_it_deleted_since_is_free() {
    let path = made("keys");
    let (mut a, mut b) = (open(&path), open(&path));
    let key = C + 1;
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, SECOND_BLOCK), 1024);
    run(
        &mut b,
        &format!("INSERT INTO s.t (id, v) VALUES ({key}, 1)"),
    );
    let e = refused(
        &mut a,
        &format!("INSERT INTO s.t (id, v) VALUES ({key}, 2)"),
    );
    assert!(
        e.contains("duplicate key value violates unique constraint")
            && e.ends_with(&format!("\nDETAIL:  Key (id)=({key}) already exists.")),
        "{e}"
    );
    run(&mut a, "ROLLBACK");
    // Deleted since: its key is free, the row it reads standing beside the row it wrote.
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, SECOND_BLOCK), 1025);
    run(&mut b, &format!("DELETE FROM s.t WHERE id = {key}"));
    run(
        &mut a,
        &format!("INSERT INTO s.t (id, v) VALUES ({key}, 3)"),
    );
    assert_eq!(
        count(
            &mut a,
            &format!("SELECT count(*) FROM s.t t WHERE t.id = {key}")
        ),
        2
    );
    run(&mut a, "COMMIT");
    let mut r = Snail::open(&path).unwrap();
    assert_eq!(value(&mut r, key), 3);
    // Its own key twice is refused, the statement's end seeing both.
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    run(
        &mut a,
        &format!("INSERT INTO s.t (id, v) VALUES ({}, 3)", key + 1),
    );
    let e = refused(
        &mut a,
        &format!("INSERT INTO s.t (id, v) VALUES ({}, 4)", key + 1),
    );
    assert!(e.contains("duplicate key value violates unique constraint"), "{e}");
    run(&mut a, "ROLLBACK");
    // A row of its snapshot it took, its key written again.
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    run(&mut a, &format!("DELETE FROM s.t WHERE id = {C}"));
    run(&mut a, &format!("INSERT INTO s.t (id, v) VALUES ({C}, 5)"));
    run(&mut a, "COMMIT");
    assert_eq!(value(&mut r, C), 5);
}

#[test]
fn a_writer_of_a_key_waits_for_another_that_holds_it() {
    let path = made("key-waits");
    let key = C + 1;
    for (end, ok) in [("COMMIT", false), ("ROLLBACK", true)] {
        let key = if ok { key + 1 } else { key };
        let mut a = open(&path);
        run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
        run(
            &mut a,
            &format!("INSERT INTO s.t (id, v) VALUES ({key}, 1)"),
        );
        let q = path.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let t = std::thread::spawn(move || {
            let mut b = open(&q);
            b.execute("BEGIN ISOLATION LEVEL REPEATABLE READ").unwrap();
            let r = b
                .execute(&format!("INSERT INTO s.t (id, v) VALUES ({key}, 2)"))
                .map(|_| ())
                .map_err(|e| e.to_string());
            tx.send(r).unwrap();
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(300))
                .is_err(),
            "it does not wait"
        );
        run(&mut a, end);
        let came = rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        assert_eq!(came.is_ok(), ok, "{came:?}");
        t.join().unwrap();
    }
}

#[test]
fn later_reads_never_mix_generations() {
    for level in LEVELS {
        let path = made(&format!("mixed-{}", level.replace(' ', "-")));
        let (mut a, mut b) = (open(&path), open(&path));
        run(&mut a, &format!("BEGIN ISOLATION LEVEL {level}"));
        assert_eq!(
            count(&mut a, "SELECT count(*) FROM s.t t WHERE t.id < 16384"),
            1024
        );
        // Another's rows land in the block a writes, and its row changes.
        run(&mut b, "INSERT INTO s.t (id, v) VALUES (17, 1)");
        run(&mut b, "UPDATE s.t SET v = -5 WHERE id = 32");
        run(&mut a, "INSERT INTO s.t (id, v) VALUES (33, 1)");
        // Its rows are its snapshot's and its own, whatever the newest holds.
        assert_eq!(
            count(&mut a, "SELECT count(*) FROM s.t t WHERE t.id < 16384"),
            1025
        );
        assert_eq!(
            count(&mut a, "SELECT count(*) FROM s.t t WHERE t.id = 17"),
            0
        );
        assert_eq!(value(&mut a, 32), 32);
        assert_eq!(value(&mut a, 33), 1);
        run(&mut a, "ROLLBACK");
        assert_eq!(
            count(&mut a, "SELECT count(*) FROM s.t t WHERE t.id < 16384"),
            1025
        );
        assert_eq!(
            count(&mut a, "SELECT count(*) FROM s.t t WHERE t.id = 33"),
            0
        );
    }
}

#[test]
fn a_block_cut_since_the_snapshot_takes_the_row_in_the_part_that_holds_it() {
    let path = made("cut");
    assert_eq!(blocks_of(&path, "t_pkey"), [1024, 1024]);
    let (mut a, mut x) = (open(&path), open(&path));
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, SECOND_BLOCK), 1024);
    // Another's rows cut the first block in two.
    let values: Vec<String> = (0..1024).map(|i| format!("({}, 0)", 1 + i * 16)).collect();
    run(
        &mut x,
        &format!("INSERT INTO s.t (id, v) VALUES {}", values.join(", ")),
    );
    assert_eq!(blocks_of(&path, "t_pkey"), [1024, 1024, 1024]);
    // Rows of each part, as its snapshot reads them and as the newest holds them.
    let (low, high) = (1600, 16_000);
    run(&mut a, &format!("UPDATE s.t SET v = -1 WHERE id = {low}"));
    run(&mut a, &format!("UPDATE s.t SET v = -2 WHERE id = {high}"));
    run(&mut a, "INSERT INTO s.t (id, v) VALUES (15999, 3)");
    assert_eq!(
        count(&mut a, "SELECT count(*) FROM s.t t WHERE t.id < 16384"),
        1025,
        "its snapshot's block and its own row"
    );
    assert_eq!((value(&mut a, low), value(&mut a, high)), (-1, -2));
    run(&mut a, "COMMIT");
    let mut r = Snail::open(&path).unwrap();
    assert_eq!((value(&mut r, low), value(&mut r, high)), (-1, -2));
    assert_eq!(value(&mut r, 15999), 3);
    assert_eq!(
        count(&mut r, "SELECT count(*) FROM s.t t WHERE t.id < 16384"),
        2049
    );
    // A row that changed in a part is refused all the same.
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, SECOND_BLOCK), 1024);
    run(&mut x, "UPDATE s.t SET v = -9 WHERE id = 1601");
    assert_eq!(
        refused(&mut a, "UPDATE s.t SET v = 0 WHERE id = 1601"),
        "could not serialize access due to concurrent update"
    );
    run(&mut a, "ROLLBACK");
}

#[test]
fn a_block_pruned_or_let_go_since_the_snapshot_is_met_too() {
    let path = made("pruned");
    let (mut a, mut x) = (open(&path), open(&path));
    // Pruned: another's deletes are read away, its rows at new places.
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, SECOND_BLOCK), 1024);
    run(&mut x, "DELETE FROM s.t WHERE id < 8000 AND id > 0");
    x.ask("SELECT sum(t.v) FROM s.t t", None).unwrap();
    run(&mut a, "UPDATE s.t SET v = -3 WHERE id = 8000");
    assert_eq!(value(&mut a, 16), 16, "the snapshot's row, deleted since");
    assert_eq!(
        refused(&mut a, "UPDATE s.t SET v = 0 WHERE id = 16"),
        "could not serialize access due to concurrent delete"
    );
    run(&mut a, "ROLLBACK");
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, SECOND_BLOCK), 1024);
    run(&mut a, "UPDATE s.t SET v = -3 WHERE id = 8000");
    run(&mut a, "COMMIT");
    let mut r = Snail::open(&path).unwrap();
    assert_eq!(value(&mut r, 8000), -3);
    // Let go: every row of the first block goes, and a row written where they lay lies in what remains.
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, SECOND_BLOCK), 1024);
    run(&mut x, "DELETE FROM s.t WHERE id < 16384");
    x.ask("SELECT sum(t.v) FROM s.t t", None).unwrap();
    let neutral = format!("UPDATE s.t SET v = v WHERE id = {D}");
    assert_eq!(run(&mut x, &neutral).blocks_pruned, 1);
    assert_eq!(
        blocks_of(&path, "t_pkey").len(),
        1,
        "the commit after the read pruned it away"
    );
    run(&mut a, "INSERT INTO s.t (id, v) VALUES (5, 5)");
    assert_eq!(value(&mut a, 5), 5);
    assert_eq!(value(&mut a, 8000), -3, "its snapshot's row");
    run(&mut a, "COMMIT");
    let mut r = Snail::open(&path).unwrap();
    assert_eq!(value(&mut r, 5), 5);
    assert_eq!(
        count(&mut r, "SELECT count(*) FROM s.t t WHERE t.id < 16384"),
        1
    );
}

#[test]
fn an_order_empty_on_one_version_and_not_on_the_other_takes_the_rows() {
    let path = tmp("beside-empty.snail");
    write(&path, &Catalog::parse(DDL).unwrap(), &[]).unwrap();
    let (mut a, mut b) = (open(&path), open(&path));
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, "SELECT count(*) FROM s.t t"), 0);
    run(&mut b, "INSERT INTO s.t (id, v) VALUES (1, 1)");
    run(&mut a, "INSERT INTO s.t (id, v) VALUES (2, 2)");
    assert_eq!(count(&mut a, "SELECT count(*) FROM s.t t"), 1);
    run(&mut a, "COMMIT");
    assert_eq!(after(&path), (2, 3));
    // Rows on the snapshot, none on the newest.
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, "SELECT count(*) FROM s.t t"), 2);
    run(&mut b, "DELETE FROM s.t");
    b.ask("SELECT sum(t.v) FROM s.t t", None).unwrap();
    run(&mut a, "INSERT INTO s.t (id, v) VALUES (3, 3)");
    assert_eq!(count(&mut a, "SELECT count(*) FROM s.t t"), 3);
    run(&mut a, "COMMIT");
    assert_eq!(after(&path), (1, 3));
}

#[test]
fn a_strand_is_written_on_each_version_and_its_commit_is_whole() {
    let path = stranded("strand");
    let (mut a, mut b) = (open(&path), open(&path));
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, "SELECT count(*) FROM s.i t"), i64::from(ROWS));
    run(&mut b, "UPDATE s.i SET g = 5 WHERE id = 16");
    run(&mut b, "INSERT INTO s.i (id, g, v) VALUES (17, 6, 1)");
    // Its row on the strand as its snapshot holds it, then as it wrote it.
    run(&mut a, "UPDATE s.i SET g = 7 WHERE id = 32");
    let by = Some("i_g");
    let at = |w: &mut Snail, g: i32| {
        let sql = format!("SELECT count(*) FROM s.i t WHERE t.g = {g}");
        one(&w.ask(&sql, by).unwrap().0)
    };
    assert_eq!((at(&mut a, 7), at(&mut a, 5), at(&mut a, 6)), (1, 0, 0));
    run(&mut a, "COMMIT");
    let mut r = Snail::open(&path).unwrap();
    assert_eq!((at(&mut r, 7), at(&mut r, 5), at(&mut r, 6)), (1, 1, 1));
    assert_eq!(
        r.blocks()
            .unwrap()
            .iter()
            .filter(|x| x.order == "i_g" && x.column == "id")
            .map(|x| x.rows)
            .sum::<u64>(),
        r.blocks()
            .unwrap()
            .iter()
            .filter(|x| x.order == "i_pkey" && x.column == "id")
            .map(|x| x.rows)
            .sum::<u64>(),
    );
}

#[test]
fn a_commit_that_cuts_the_newest_block_cuts_it_and_the_version_it_read_stays_uncut() {
    let path = made("commit-cut");
    let mut a = open(&path);
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    let values: Vec<String> = (0..1024).map(|i| format!("({}, 0)", 1 + i * 16)).collect();
    run(
        &mut a,
        &format!("INSERT INTO s.t (id, v) VALUES {}", values.join(", ")),
    );
    assert_eq!(
        count(&mut a, "SELECT count(*) FROM s.t t WHERE t.id < 16384"),
        2048
    );
    assert_eq!(
        blocks_of(&path, "t_pkey"),
        [1024, 1024],
        "nothing written yet"
    );
    run(&mut a, "COMMIT");
    assert_eq!(blocks_of(&path, "t_pkey"), [1024, 1024, 1024]);
    assert_eq!(after(&path).0, 3072);
}

/// A transaction of one snapshot that wrote a row in each of sixteen blocks, with no other writer
/// meanwhile or against another's row in the fourth: what its commit reads, writes and holds.
fn sixteen_blocks(level: &str, met: bool) -> (Done, (u64, u64)) {
    let path = made_of(&format!("sixteen-{}-{met}", level.len()), 16 * 1024);
    assert_eq!(blocks_of(&path, "t_pkey").len(), 16);
    let (mut a, mut b) = (open(&path), open(&path));
    run(&mut a, &format!("BEGIN ISOLATION LEVEL {level}"));
    run(&mut a, "UPDATE s.t SET v = v + 1 WHERE id % 16384 = 16");
    if met {
        run(&mut b, "UPDATE s.t SET v = 7 WHERE id = 49184");
    }
    let done = run(&mut a, "COMMIT");
    let held = a.held_most();
    let mut r = Snail::open(&path).unwrap();
    assert_eq!(
        count(&mut r, "SELECT sum(t.v) FROM s.t t WHERE t.id % 16384 = 16"),
        16 * 17 + 16384 * 120,
        "{level} {met}"
    );
    assert_eq!(
        count(&mut r, "SELECT sum(t.v) FROM s.t t WHERE t.id = 49184"),
        if met { 7 } else { 49184 },
    );
    assert_eq!(after(&path).0, 16 * 1024);
    (done, held)
}

#[test]
fn a_one_snapshot_commit_writes_again_only_the_blocks_another_wrote_meanwhile() {
    for level in LEVELS {
        let mut written = Vec::new();
        for met in [false, true] {
            let (done, (staged, _)) = sixteen_blocks(level, met);
            // The blocks it staged are the commit's own, held once: no second copy of them is
            // made at the commit.
            assert!(staged < 256 * 1024, "{level} met {met}: {staged} staged");
            assert_eq!(done.rewritten, 0, "{level} met {met}");
            written.push(done.pages_written);
        }
        // Another's block met costs no page more to write.
        assert_eq!(written[0], written[1], "{level}");
    }
}

#[test]
fn a_transaction_s_rows_count_in_the_round_s_room() {
    let path = made("room");
    let mut a = open(&path);
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    let read = "SELECT count(*) FROM s.t t WHERE t.id = 0";
    let empty = a.ask(read, None).unwrap().1.bytes_held;
    let values: Vec<String> = (0..256).map(|i| format!("({}, 0)", 1 + i * 16)).collect();
    run(
        &mut a,
        &format!("INSERT INTO s.t (id, v) VALUES {}", values.join(", ")),
    );
    let held = a.ask(read, None).unwrap().1.bytes_held;
    assert!(
        held >= empty
            + 256 * 2 * std::mem::size_of::<warren_snail::read::statement::Datum>() as u64,
        "{empty} {held}"
    );
    run(&mut a, "COMMIT");
    assert_eq!(a.ask(read, None).unwrap().1.bytes_held, empty);
}

#[test]
fn a_foreign_key_at_one_snapshot_meets_rows_by_their_keys() {
    let path = tmp("beside-foreign.snail");
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.p (id integer NOT NULL, v integer NOT NULL, PRIMARY KEY (id)); \
               CREATE TABLE s.c (id integer NOT NULL, r integer REFERENCES s.p (id), PRIMARY KEY (id));";
    write(&path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let (mut a, mut b) = (open(&path), open(&path));
    run(
        &mut b,
        "INSERT INTO s.p (id, v) VALUES (1, 1), (2, 2), (3, 3), (4, 4)",
    );
    // Another row of the parent's block changed since: the key stands.
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, "SELECT count(*) FROM s.p p"), 4);
    run(&mut b, "UPDATE s.p SET v = 9 WHERE id = 2");
    run(&mut a, "INSERT INTO s.c (id, r) VALUES (1, 1)");
    run(&mut a, "COMMIT");
    // The key taken since: refused as PostgreSQL's FOR KEY SHARE on its snapshot's row is.
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, "SELECT count(*) FROM s.p p"), 4);
    run(&mut b, "DELETE FROM s.p WHERE id = 3");
    assert_eq!(
        refused(&mut a, "INSERT INTO s.c (id, r) VALUES (2, 3)"),
        "could not serialize access due to concurrent update"
    );
    run(&mut a, "ROLLBACK");
    // A key its snapshot does not hold, written since: no key.
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, "SELECT count(*) FROM s.p p"), 3);
    run(&mut b, "INSERT INTO s.p (id, v) VALUES (5, 5)");
    let e = refused(&mut a, "INSERT INTO s.c (id, r) VALUES (3, 5)");
    assert!(e.contains("violates foreign key constraint"), "{e}");
    run(&mut a, "ROLLBACK");
    // A child written since of a key it takes: refused, a row its snapshot does not see.
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, "SELECT count(*) FROM s.p p"), 4);
    run(&mut b, "INSERT INTO s.c (id, r) VALUES (4, 4)");
    assert_eq!(
        refused(&mut a, "DELETE FROM s.p WHERE id = 4"),
        "could not serialize access due to concurrent update"
    );
    run(&mut a, "ROLLBACK");
    // Held: a writer of the key waits for the transaction that read it.
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    run(&mut a, "INSERT INTO s.c (id, r) VALUES (5, 5)");
    let q = path.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let t = std::thread::spawn(move || {
        let mut b = open(&q);
        let r = b
            .execute("DELETE FROM s.p WHERE id = 5")
            .map(|_| ())
            .map_err(|e| e.to_string());
        tx.send(r).unwrap();
    });
    assert!(rx
        .recv_timeout(std::time::Duration::from_millis(300))
        .is_err());
    run(&mut a, "COMMIT");
    let came = rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
    assert!(came
        .unwrap_err()
        .contains("violates foreign key constraint"));
    t.join().unwrap();
}

#[test]
fn an_exclude_at_one_snapshot_meets_what_is_committed_and_its_own_rows() {
    let path = tmp("beside-exclude.snail");
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.x (id integer NOT NULL, during int4range, PRIMARY KEY (id), \
               EXCLUDE USING gist (during WITH &&));";
    write(&path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let (mut a, mut b) = (open(&path), open(&path));
    run(&mut b, "INSERT INTO s.x (id, during) VALUES (1, '[1,5)')");
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, "SELECT count(*) FROM s.x x"), 1);
    run(&mut b, "INSERT INTO s.x (id, during) VALUES (2, '[10,15)')");
    run(&mut b, "DELETE FROM s.x WHERE id = 1");
    // Committed since: met; deleted since: free; its own: met.
    let e = refused(&mut a, "INSERT INTO s.x (id, during) VALUES (3, '[12,13)')");
    assert!(e.starts_with("conflicting key value"), "{e}");
    run(&mut a, "ROLLBACK");
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    run(&mut a, "INSERT INTO s.x (id, during) VALUES (4, '[2,3)')");
    let e = refused(&mut a, "INSERT INTO s.x (id, during) VALUES (5, '[2,4)')");
    assert!(e.starts_with("conflicting key value"), "{e}");
    run(&mut a, "ROLLBACK");
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, "SELECT count(*) FROM s.x x"), 1);
    run(&mut b, "INSERT INTO s.x (id, during) VALUES (6, '[20,25)')");
    run(&mut a, "INSERT INTO s.x (id, during) VALUES (7, '[2,3)')");
    run(&mut a, "COMMIT");
    let mut r = Snail::open(&path).unwrap();
    assert_eq!(count(&mut r, "SELECT count(*) FROM s.x x"), 3);
}

#[test]
fn a_locked_row_is_held_to_the_newest_root_by_the_row_and_its_own_is_its_own() {
    let path = made("locked");
    let (mut a, mut b) = (open(&path), open(&path));
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, SECOND_BLOCK), 1024);
    run(&mut b, &format!("UPDATE s.t SET v = 1 WHERE id = {D}"));
    // Another row of the block changed since, its own row in it.
    run(
        &mut a,
        &format!("INSERT INTO s.t (id, v) VALUES ({}, 3)", C + 1),
    );
    run(
        &mut a,
        &format!("SELECT t.id FROM s.t t WHERE t.id = {C} FOR UPDATE"),
    );
    run(
        &mut a,
        &format!("SELECT t.id FROM s.t t WHERE t.id = {} FOR UPDATE", C + 1),
    );
    assert_eq!(
        refused(
            &mut a,
            &format!("SELECT t.id FROM s.t t WHERE t.id = {D} FOR UPDATE")
        ),
        "could not serialize access due to concurrent update"
    );
    run(&mut a, "ROLLBACK");
}

#[test]
fn a_child_written_beside_a_key_taken_is_refused_at_the_commit() {
    let path = tmp("beside-keys-commit.snail");
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.p (id integer NOT NULL, v integer NOT NULL, PRIMARY KEY (id)); \
               CREATE TABLE s.c (id integer NOT NULL, r integer REFERENCES s.p (id), PRIMARY KEY (id));";
    write(&path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let (mut a, mut b) = (open(&path), open(&path));
    run(&mut b, "INSERT INTO s.p (id, v) VALUES (1, 1), (2, 2)");
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    run(&mut a, "DELETE FROM s.p WHERE id = 1");
    // A writer at READ COMMITTED reads the key as the newest root holds it.
    run(&mut b, "INSERT INTO s.c (id, r) VALUES (1, 1)");
    assert_eq!(
        refused(&mut a, "COMMIT"),
        "could not serialize access due to concurrent update"
    );
    let mut r = Snail::open(&path).unwrap();
    assert_eq!(count(&mut r, "SELECT count(*) FROM s.p p"), 2);
}

#[test]
fn a_row_past_the_bytes_a_transaction_names_is_met_at_its_commit() {
    let path = made("past-named");
    let (mut a, mut b) = (open(&path), open(&path));
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    run(&mut a, "UPDATE s.t SET v = -1 WHERE id >= 16384");
    // Its rows are not named: another's commit of one of them does not wait.
    run(&mut b, &format!("UPDATE s.t SET v = -2 WHERE id = {C}"));
    assert_eq!(
        refused(&mut a, "COMMIT"),
        "could not serialize access due to concurrent update"
    );
    let mut r = Snail::open(&path).unwrap();
    assert_eq!((value(&mut r, C), value(&mut r, D)), (-2, i64::from(D)));
}

#[test]
fn a_table_another_declared_an_order_of_since_takes_its_rows_as_committed() {
    let path = tmp("beside-declared.snail");
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t (id integer NOT NULL, v integer NOT NULL, PRIMARY KEY (id)); \
               CREATE TABLE s.e (id integer NOT NULL, v integer NOT NULL, PRIMARY KEY (id));";
    write(&path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let (mut a, mut b) = (open(&path), open(&path));
    // Its write names the table as committed, the other's order among it, as 18.6's does.
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, "SELECT count(*) FROM s.t t"), 0);
    run(&mut b, "CREATE INDEX e_v ON s.e (v)");
    run(&mut a, "INSERT INTO s.e (id, v) VALUES (1, 1)");
    run(&mut a, "COMMIT");
    assert_eq!(count(&mut a, "SELECT count(*) FROM s.e e WHERE v = 1"), 1);
    // On a table it left as it was, another's DDL does not stand in the way.
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, "SELECT count(*) FROM s.t t"), 0);
    run(&mut b, "CREATE TABLE s.f (id integer NOT NULL, PRIMARY KEY (id))");
    run(&mut a, "INSERT INTO s.t (id, v) VALUES (1, 1)");
    run(&mut a, "COMMIT");
    assert_eq!(count(&mut a, "SELECT count(*) FROM s.t t"), 1);
}

#[test]
fn at_read_committed_a_write_names_its_tables_as_committed_when_its_round_renews() {
    let path = tmp("beside-renewed.snail");
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t (id integer NOT NULL, v integer NOT NULL, PRIMARY KEY (id)); \
               CREATE TABLE s.d (id integer NOT NULL, PRIMARY KEY (id)); \
               CREATE TABLE s.d2 (id integer NOT NULL, PRIMARY KEY (id)); \
               CREATE TABLE s.e (id integer NOT NULL, v integer NOT NULL, PRIMARY KEY (id));";
    write(&path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let (mut a, mut b) = (open(&path), open(&path));
    // Alone, a write takes a table another made since, as 18.6's does, and a table laid after one
    // another dropped since.
    run(&mut a, "INSERT INTO s.t (id, v) VALUES (1, 1)");
    run(&mut b, "CREATE TABLE s.n (id integer NOT NULL, v integer NOT NULL, PRIMARY KEY (id))");
    run(&mut b, "INSERT INTO s.n (id, v) VALUES (1, 1)");
    assert_eq!(run(&mut a, "INSERT INTO s.n (id, v) VALUES (2, 2)").rows, 1);
    assert_eq!(run(&mut a, "UPDATE s.n SET v = v + 10").rows, 2);
    assert_eq!(run(&mut a, "DELETE FROM s.n WHERE id = 1").rows, 1);
    assert_eq!(count(&mut a, "SELECT sum(n.v) FROM s.n n"), 12);
    run(&mut b, "DROP TABLE s.d");
    assert_eq!(run(&mut a, "INSERT INTO s.e (id, v) VALUES (1, 1)").rows, 1);
    assert_eq!(run(&mut a, "UPDATE s.e SET v = v + 10 WHERE id = 1").rows, 1);
    // In a transaction too: a table another made since, and its own rows of a table that another's
    // DROP of one laid before it moved, kept with that table to its commit.
    run(&mut b, "CREATE TABLE s.m (id integer NOT NULL, v integer NOT NULL, PRIMARY KEY (id))");
    run(&mut b, "INSERT INTO s.m (id, v) VALUES (1, 1), (2, 2)");
    run(&mut a, "BEGIN");
    run(&mut a, "INSERT INTO s.e (id, v) VALUES (2, 2)");
    run(&mut a, "UPDATE s.e SET v = v + 100 WHERE id = 1");
    run(&mut b, "DROP TABLE s.d2");
    assert_eq!(run(&mut a, "INSERT INTO s.e (id, v) VALUES (3, 3)").rows, 1);
    assert_eq!(run(&mut a, "DELETE FROM s.e WHERE id = 2").rows, 1);
    assert_eq!(run(&mut a, "INSERT INTO s.m (id, v) VALUES (3, 3)").rows, 1);
    assert_eq!(run(&mut a, "UPDATE s.m SET v = v + 10 WHERE id = 1").rows, 1);
    assert_eq!(run(&mut a, "DELETE FROM s.m WHERE id = 2").rows, 1);
    assert_eq!(count(&mut a, "SELECT sum(e.v) FROM s.e e"), 114);
    assert_eq!(count(&mut a, "SELECT sum(m.v) FROM s.m m"), 14);
    run(&mut a, "COMMIT");
    let mut r = Snail::open(&path).unwrap();
    assert_eq!(count(&mut r, "SELECT sum(e.id * 1000 + e.v) FROM s.e e"), 1111 + 3003);
    assert_eq!(count(&mut r, "SELECT sum(m.id * 1000 + m.v) FROM s.m m"), 1011 + 3003);
}

#[test]
fn at_read_committed_a_transaction_after_its_own_ddl_reads_each_statement_on_the_newest_commit() {
    let path = tmp("beside-declared-renewed.snail");
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t (id integer NOT NULL, v integer NOT NULL, PRIMARY KEY (id)); \
               CREATE TABLE s.d (id integer NOT NULL, PRIMARY KEY (id)); \
               CREATE TABLE s.u (id integer NOT NULL, PRIMARY KEY (id)); \
               CREATE TABLE s.u2 (id integer NOT NULL, PRIMARY KEY (id));";
    write(&path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let (mut a, mut b) = (open(&path), open(&path));
    run(&mut a, "BEGIN");
    run(&mut a, "CREATE TABLE s.own (id integer NOT NULL, v integer NOT NULL, PRIMARY KEY (id))");
    run(&mut a, "INSERT INTO s.own (id, v) VALUES (1, 1)");
    // Rows another committed since are read, as 18.6 reads them.
    run(&mut b, "INSERT INTO s.t (id, v) VALUES (1, 1), (2, 2)");
    assert_eq!(count(&mut a, "SELECT sum(t.v) FROM s.t t"), 3);
    // A table another made since: read, and written.
    run(&mut b, "CREATE TABLE s.n (id integer NOT NULL, v integer NOT NULL, PRIMARY KEY (id))");
    run(&mut b, "INSERT INTO s.n (id, v) VALUES (1, 1), (2, 2)");
    assert_eq!(count(&mut a, "SELECT sum(n.v) FROM s.n n"), 3);
    assert_eq!(run(&mut a, "INSERT INTO s.n (id, v) VALUES (3, 3)").rows, 1);
    assert_eq!(run(&mut a, "UPDATE s.n SET v = v + 10 WHERE id = 1").rows, 1);
    assert_eq!(run(&mut a, "DELETE FROM s.n WHERE id = 2").rows, 1);
    assert_eq!(count(&mut a, "SELECT sum(n.v) FROM s.n n"), 14);
    // Its own DDL again, on the catalog another's moved.
    run(&mut a, "CREATE TABLE s.own2 (id integer NOT NULL, PRIMARY KEY (id))");
    run(&mut a, "INSERT INTO s.own2 (id) VALUES (7)");
    // Another's DROP of a table laid before its own: its rows stay with their tables.
    run(&mut b, "DROP TABLE s.d");
    assert_eq!(run(&mut a, "INSERT INTO s.own (id, v) VALUES (2, 2)").rows, 1);
    assert_eq!(run(&mut a, "UPDATE s.t SET v = v + 100").rows, 2);
    assert_eq!(count(&mut a, "SELECT sum(o.v) FROM s.own o"), 3);
    assert_eq!(count(&mut a, "SELECT sum(t.v) FROM s.t t"), 203);
    // A write names a table another made since as its round renews, read or not before.
    run(&mut b, "CREATE TABLE s.n2 (id integer NOT NULL, PRIMARY KEY (id))");
    assert_eq!(run(&mut a, "INSERT INTO s.n2 (id) VALUES (1)").rows, 1);
    // A table it never touched, altered by another, then dropped by another.
    run(&mut b, "ALTER TABLE s.u2 ADD CONSTRAINT u2_c CHECK (id > 0)");
    run(&mut a, "SAVEPOINT q");
    let checked = a.execute("INSERT INTO s.u2 (id) VALUES (0)").unwrap_err();
    assert_eq!(
        (checked.sqlstate(), checked.to_string().as_str()),
        (
            Some("23514"),
            "new row for relation \"u2\" violates check constraint \"u2_c\"\nDETAIL:  Failing row contains (0)."
        )
    );
    run(&mut a, "ROLLBACK TO q");
    assert_eq!(run(&mut a, "INSERT INTO s.u2 (id) VALUES (5)").rows, 1);
    assert_eq!(count(&mut a, "SELECT sum(u.id) FROM s.u2 u"), 5);
    run(&mut b, "DROP TABLE s.u");
    run(&mut a, "SAVEPOINT p");
    let gone = a.ask("SELECT count(*) FROM s.u u", None).unwrap_err();
    assert_eq!(
        (gone.sqlstate(), gone.to_string().as_str()),
        (Some("42P01"), "relation \"s.u\" does not exist")
    );
    run(&mut a, "ROLLBACK TO p");
    assert_eq!(count(&mut a, "SELECT sum(n.v) FROM s.n n"), 14);
    run(&mut a, "COMMIT");
    let mut r = Snail::open(&path).unwrap();
    assert_eq!(count(&mut r, "SELECT sum(o.id * 1000 + o.v) FROM s.own o"), 3003);
    assert_eq!(count(&mut r, "SELECT sum(t.id * 1000 + t.v) FROM s.t t"), 3203);
    assert_eq!(count(&mut r, "SELECT sum(n.id * 1000 + n.v) FROM s.n n"), 4014);
    assert_eq!(count(&mut r, "SELECT sum(u.id) FROM s.u2 u"), 5);
    assert_eq!(count(&mut r, "SELECT sum(o.id) FROM s.own2 o"), 7);
    assert_eq!(count(&mut r, "SELECT count(*) FROM s.n2 n"), 1);
}

/// A file whose table keeps a regclass, for the OIDs two writers' objects take.
fn keeping(name: &str) -> PathBuf {
    let path = tmp(&format!("beside-{name}.snail"));
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.keep (k integer NOT NULL, r regclass, PRIMARY KEY (k));";
    write(&path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
    path
}

/// The first column of an answer, each cell as text.
fn texts_of(w: &mut Snail, sql: &str) -> Vec<String> {
    let (b, _) = w.ask(sql, None).unwrap_or_else(|e| panic!("{sql}: {e}"));
    (0..b.num_rows())
        .map(|r| cell(b.column(0).as_ref(), r).unwrap_or_default())
        .collect()
}

/// The OID of one of the file's relations.
fn oid_of(w: &mut Snail, name: &str) -> u32 {
    texts_of(w, &format!("SELECT '{name}'::regclass::oid::text"))[0]
        .parse()
        .unwrap()
}

const MADE: &str = "(id integer NOT NULL, PRIMARY KEY (id))";

#[test]
fn a_transaction_s_own_objects_keep_the_oids_they_were_given() {
    // As 18.6 answers (ledgers/w10-plan.md, A and B): its own table before one another made since
    // by OID, and the regclass it stored naming its own, before its COMMIT, after it and in the
    // file opened again.
    for (level, a, b) in [("READ COMMITTED", "o1", "o2"), ("REPEATABLE READ", "p1", "p2")] {
        let path = keeping(&format!("own-oids-{a}"));
        let (mut w0, mut w1) = (open(&path), open(&path));
        run(&mut w0, &format!("BEGIN ISOLATION LEVEL {level}"));
        run(&mut w0, &format!("CREATE TABLE s.{a} {MADE}"));
        run(&mut w0, &format!("INSERT INTO s.keep (k, r) VALUES (1, 's.{a}')"));
        run(&mut w1, &format!("CREATE TABLE s.{b} {MADE}"));
        let before = format!("SELECT ('s.{a}'::regclass::oid < 's.{b}'::regclass::oid)::text");
        let kept = "SELECT r::text FROM s.keep";
        let listed = format!(
            "SELECT relname::text FROM pg_class WHERE relname IN ('{a}', '{b}') ORDER BY oid"
        );
        assert_eq!(texts_of(&mut w0, &before), ["true"], "{level}");
        assert_eq!(texts_of(&mut w0, kept), [format!("s.{a}")], "{level}");
        // At REPEATABLE READ its snapshot's rows hold its own alone, as 18.6's.
        let seen: Vec<&str> = match level {
            "READ COMMITTED" => vec![a, b],
            _ => vec![a],
        };
        assert_eq!(texts_of(&mut w0, &listed), seen, "{level}");
        run(&mut w0, "COMMIT");
        for w in [&mut w1, &mut w0] {
            assert_eq!(texts_of(w, &before), ["true"], "{level}");
            assert_eq!(texts_of(w, kept), [format!("s.{a}")], "{level}");
            assert_eq!(texts_of(w, &listed), [a, b], "{level}");
        }
        drop((w0, w1));
        let mut r = Snail::open(&path).unwrap();
        assert_eq!(texts_of(&mut r, &before), ["true"], "{level}");
        assert_eq!(texts_of(&mut r, kept), [format!("s.{a}")], "{level}");
    }
}

#[test]
fn a_rolled_back_transaction_s_oids_are_not_given_again() {
    // As 18.6 answers (ledgers/w10-plan.md, C): another's object and its own made after a ROLLBACK,
    // and after a ROLLBACK TO, each past the OIDs the one rolled back took; and so the next writer
    // to open once every writer closed.
    let path = keeping("rolled-back-oids");
    let (mut w0, mut w1) = (open(&path), open(&path));
    run(&mut w0, "BEGIN");
    run(&mut w0, &format!("CREATE TABLE s.r1 {MADE}"));
    let r1 = oid_of(&mut w0, "s.r1");
    run(&mut w0, "ROLLBACK");
    run(&mut w1, &format!("CREATE TABLE s.r2 {MADE}"));
    run(&mut w0, &format!("CREATE TABLE s.r3 {MADE}"));
    assert!(oid_of(&mut w0, "s.r2") > r1 && oid_of(&mut w1, "s.r3") > r1);
    run(&mut w0, "BEGIN");
    run(&mut w0, "SAVEPOINT a");
    run(&mut w0, &format!("CREATE TABLE s.q1 {MADE}"));
    let q1 = oid_of(&mut w0, "s.q1");
    run(&mut w0, "ROLLBACK TO a");
    run(&mut w0, &format!("CREATE TABLE s.q2 {MADE}"));
    assert!(oid_of(&mut w0, "s.q2") > q1);
    run(&mut w0, "COMMIT");
    assert!(oid_of(&mut w1, "s.q2") > q1);
    run(&mut w0, "BEGIN");
    run(&mut w0, &format!("CREATE TABLE s.x1 {MADE}"));
    let x1 = oid_of(&mut w0, "s.x1");
    run(&mut w0, "ROLLBACK");
    drop((w0, w1));
    let mut w2 = open(&path);
    run(&mut w2, &format!("CREATE TABLE s.x2 {MADE}"));
    assert!(oid_of(&mut w2, "s.x2") > x1);
}

#[test]
fn transactions_taking_turns_keep_their_oids() {
    // As 18.6 answers (ledgers/w10-plan.md, D): two transaction blocks, the second committing
    // first, their tables by OID as each was made; the root records the two whose OIDs depart from
    // the text's order, and the third goes on from it.
    let path = keeping("turns-oids");
    let (mut w0, mut w1) = (open(&path), open(&path));
    run(&mut w0, "BEGIN");
    run(&mut w0, &format!("CREATE TABLE s.u1 {MADE}"));
    run(&mut w1, "BEGIN");
    run(&mut w1, &format!("CREATE TABLE s.u2 {MADE}"));
    run(&mut w1, "COMMIT");
    run(&mut w0, &format!("CREATE TABLE s.u3 {MADE}"));
    run(&mut w0, "COMMIT");
    let listed = "SELECT relname::text FROM pg_class WHERE relname IN ('u1', 'u2', 'u3') ORDER BY oid";
    assert_eq!(texts_of(&mut w1, listed), ["u1", "u2", "u3"]);
    drop((w0, w1));
    let mut r = Snail::open(&path).unwrap();
    assert_eq!(texts_of(&mut r, listed), ["u1", "u2", "u3"]);
    // The text: the schema, s.keep, then u2, u1 and u3 as they committed.
    let places: Vec<u32> = r.catalog.oids.departures().iter().map(|d| d.0).collect();
    assert_eq!(places, [2, 3]);
    let root = warren_snail::file::Reader::open(&path).unwrap().root().unwrap();
    assert_eq!((root.next_oid, root.oids.bytes), (0, 4 + 2 * 8));
    r.census().unwrap();
}

#[test]
fn two_writers_taking_oids_at_once_give_none_twice_and_each_text_is_one_generation() {
    // Two writers on threads of one process, each a block of two tables filled, six times: the
    // takes give no OID twice, every block is one generation, and each reads what the other
    // committed.
    let path = keeping("at-once-oids");
    let g = Snail::open(&path).unwrap().generation();
    let both = std::sync::Arc::new(std::sync::Barrier::new(2));
    let writers: Vec<_> = (0..2)
        .map(|k| {
            let (path, both) = (path.clone(), both.clone());
            std::thread::spawn(move || {
                let mut w = open(&path);
                for i in 0..6 {
                    run(&mut w, "BEGIN");
                    run(&mut w, &format!("CREATE TABLE s.a{k}_{i} {MADE}"));
                    run(&mut w, &format!("INSERT INTO s.a{k}_{i} VALUES ({i})"));
                    run(&mut w, &format!("CREATE TABLE s.b{k}_{i} {MADE}"));
                    run(&mut w, &format!("INSERT INTO s.b{k}_{i} VALUES ({i})"));
                    run(&mut w, "COMMIT");
                }
                both.wait();
                let other = 1 - k;
                (
                    count(&mut w, &format!("SELECT count(*) FROM s.b{other}_5")),
                    count(
                        &mut w,
                        "SELECT count(*) FROM pg_tables WHERE schemaname = 's'",
                    ),
                )
            })
        })
        .collect();
    let seen: Vec<(i64, i64)> = writers.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(seen, [(1, 25), (1, 25)]);
    let mut r = Snail::open(&path).unwrap();
    assert_eq!(r.generation(), g + 12);
    let oids = "SELECT count(DISTINCT c.oid) - count(*) FROM pg_class c \
                JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 's'";
    assert_eq!(count(&mut r, oids), 0);
    let named = "SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = 's'";
    assert_eq!(count(&mut r, named), 50);
    r.census().unwrap();
}

#[test]
fn a_reader_opened_while_a_take_s_root_is_the_newest_reads_the_newest_commit() {
    let path = keeping("take-newest");
    let mut w = open(&path);
    run(&mut w, &format!("CREATE TABLE s.done {MADE}"));
    run(&mut w, "INSERT INTO s.done VALUES (1)");
    let g = w.generation();
    // A block's table takes its OIDs at the root's turn, a root newer than the last commit's.
    run(&mut w, "BEGIN");
    run(&mut w, &format!("CREATE TABLE s.open {MADE}"));
    let taken = warren_snail::file::Reader::open(&path).unwrap().root().unwrap();
    assert_eq!((taken.generation, taken.takes), (g, 1));
    let mut r = Snail::open(&path).unwrap();
    assert_eq!(r.generation(), g);
    assert_eq!(count(&mut r, "SELECT count(*) FROM s.done"), 1);
    assert_eq!(
        count(&mut r, "SELECT count(*) FROM pg_class WHERE relname = 'open'"),
        0
    );
    r.census().unwrap();
    run(&mut w, "INSERT INTO s.open VALUES (1)");
    run(&mut w, "COMMIT");
    let mut r = Snail::open(&path).unwrap();
    assert_eq!(
        (r.generation(), count(&mut r, "SELECT count(*) FROM s.open")),
        (g + 1, 1)
    );
    r.census().unwrap();
}

#[test]
fn a_table_declared_in_the_transaction_takes_its_rows_at_its_commit() {
    let path = made("declared-here");
    let (mut a, mut b) = (open(&path), open(&path));
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, SECOND_BLOCK), 1024);
    run(
        &mut a,
        &format!("INSERT INTO s.t (id, v) VALUES ({}, 1)", C + 1),
    );
    run(
        &mut a,
        "CREATE TABLE s.n (id integer NOT NULL, v integer NOT NULL, PRIMARY KEY (id))",
    );
    run(&mut a, "INSERT INTO s.n (id, v) VALUES (1, 1), (2, 2)");
    run(&mut b, &format!("UPDATE s.t SET v = 5 WHERE id = {D}"));
    assert_eq!(count(&mut a, "SELECT count(*) FROM s.n n"), 2);
    run(&mut a, "COMMIT");
    let mut r = Snail::open(&path).unwrap();
    assert_eq!(count(&mut r, "SELECT count(*) FROM s.n n"), 2);
    assert_eq!((value(&mut r, C + 1), value(&mut r, D)), (1, 5));
}

#[test]
fn rows_of_every_kind_of_value_are_found_on_the_newest_version_by_their_values() {
    let path = tmp("beside-kinds.snail");
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.k (id integer NOT NULL, t text, n numeric(30, 2), u uuid, a integer[], \
               i interval, f double precision, d timestamptz, r int4range, j jsonb, PRIMARY KEY (id));";
    write(&path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let (mut a, mut b) = (open(&path), open(&path));
    let row = |id: i32| {
        format!(
            "({id}, 'x{id}', {id}.25, '00000000-0000-0000-0000-00000000000{}', '{{1,{id}}}', \
             '{id} days', {id}.5, '2026-01-0{} 00:00:00+00', '[1,{}]', '{{\"a\": {id}}}')",
            id % 10,
            1 + id % 9,
            id + 1
        )
    };
    let values: Vec<String> = (1..=8).map(row).collect();
    run(
        &mut b,
        &format!(
            "INSERT INTO s.k (id, t, n, u, a, i, f, d, r, j) VALUES {}",
            values.join(", ")
        ),
    );
    run(&mut b, "INSERT INTO s.k (id) VALUES (9)");
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, "SELECT count(*) FROM s.k k"), 9);
    // Another's row of the block changed since; rows of every kind of value, and one all NULLs.
    run(&mut b, "UPDATE s.k SET t = 'changed' WHERE id = 2");
    run(&mut a, "UPDATE s.k SET t = 'mine' WHERE id = 3");
    run(&mut a, "DELETE FROM s.k WHERE id = 4");
    run(&mut a, "UPDATE s.k SET t = 'mine' WHERE id = 9");
    assert_eq!(
        refused(&mut a, "UPDATE s.k SET t = 'mine' WHERE id = 2"),
        "could not serialize access due to concurrent update"
    );
    run(&mut a, "ROLLBACK");
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, "SELECT count(*) FROM s.k k"), 9);
    run(&mut b, "UPDATE s.k SET t = 'changed' WHERE id = 1");
    run(&mut a, "UPDATE s.k SET t = 'mine' WHERE id = 3");
    run(&mut a, "DELETE FROM s.k WHERE id = 4");
    run(&mut a, "UPDATE s.k SET t = 'mine' WHERE id = 9");
    run(&mut a, "COMMIT");
    let mut r = Snail::open(&path).unwrap();
    assert_eq!(count(&mut r, "SELECT count(*) FROM s.k k"), 8);
    assert_eq!(
        count(&mut r, "SELECT count(*) FROM s.k k WHERE k.t = 'mine'"),
        2
    );
    assert_eq!(
        count(&mut r, "SELECT count(*) FROM s.k k WHERE k.t = 'changed'"),
        2
    );
}

#[test]
fn a_period_key_on_a_block_written_since_is_refused_by_the_block() {
    let path = tmp("beside-period.snail");
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.tp (id int4range, valid int4range, PRIMARY KEY (id, valid WITHOUT OVERLAPS)); \
               CREATE TABLE s.tc (id integer NOT NULL, pid int4range, valid int4range, PRIMARY KEY (id), \
               FOREIGN KEY (pid, PERIOD valid) REFERENCES s.tp);";
    write(&path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let (mut a, mut b) = (open(&path), open(&path));
    run(
        &mut b,
        "INSERT INTO s.tp (id, valid) VALUES ('[1,2)', '[1,10)'), ('[5,6)', '[1,10)')",
    );
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, "SELECT count(*) FROM s.tp p"), 2);
    run(
        &mut b,
        "UPDATE s.tp SET valid = '[1,20)' WHERE id = '[5,6)'",
    );
    assert_eq!(
        refused(
            &mut a,
            "INSERT INTO s.tc (id, pid, valid) VALUES (1, '[1,2)', '[2,4)')"
        ),
        "could not serialize access due to concurrent update"
    );
    run(&mut a, "ROLLBACK");
    // Beside a block no commit wrote, it is taken.
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    run(
        &mut a,
        "INSERT INTO s.tc (id, pid, valid) VALUES (1, '[1,2)', '[2,4)')",
    );
    run(&mut a, "COMMIT");
    let mut r = Snail::open(&path).unwrap();
    assert_eq!(count(&mut r, "SELECT count(*) FROM s.tc c"), 1);
}

#[test]
fn a_cascade_at_one_snapshot_takes_the_children_it_reads_and_its_commit_meets_another_s() {
    let path = tmp("beside-cascade.snail");
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.p (id integer NOT NULL, PRIMARY KEY (id)); \
               CREATE TABLE s.c (id integer NOT NULL, r integer REFERENCES s.p (id) ON DELETE CASCADE, \
               PRIMARY KEY (id));";
    write(&path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let (mut a, mut b) = (open(&path), open(&path));
    run(&mut b, "INSERT INTO s.p (id) VALUES (1), (2), (3)");
    run(
        &mut b,
        "INSERT INTO s.c (id, r) VALUES (1, 1), (2, 1), (3, 2)",
    );
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, "SELECT count(*) FROM s.c c"), 3);
    // Another's child of another key, in the block of the children it takes.
    run(&mut b, "INSERT INTO s.c (id, r) VALUES (4, 2)");
    run(&mut a, "DELETE FROM s.p WHERE id = 1");
    assert_eq!(count(&mut a, "SELECT count(*) FROM s.c c"), 1);
    run(&mut a, "COMMIT");
    let mut r = Snail::open(&path).unwrap();
    assert_eq!(count(&mut r, "SELECT count(*) FROM s.c c"), 2);
    // Another's child of the key it takes, written since: met by its commit.
    run(&mut a, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(count(&mut a, "SELECT count(*) FROM s.c c"), 2);
    run(&mut a, "DELETE FROM s.p WHERE id = 3");
    run(&mut b, "INSERT INTO s.c (id, r) VALUES (5, 3)");
    assert_eq!(
        refused(&mut a, "COMMIT"),
        "could not serialize access due to concurrent update"
    );
    assert_eq!(count(&mut r, "SELECT count(*) FROM s.c c"), 3);
}
