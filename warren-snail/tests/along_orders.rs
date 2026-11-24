//! Two tables met along the orders both arrive in. Where a join's equalities lead an order of each
//! table, and the side C1 would hold whole passes the round's room, each table is read block by
//! block along its order and the two are met as their keys come: the answer C1 gives in a room that
//! holds it, each table read once, nothing written. Runs of one key cross blocks' ends, rows written
//! after a block's sorted ones are put in their place, and a kept row whose key holds a NULL meets
//! none. A snail writes on its own only with `standalone`, as `tests/ddl.rs`.
#![cfg(feature = "standalone")]

mod weather;

use std::path::{Path, PathBuf};
use warren_snail::catalog::Catalog;
use warren_snail::read::{Round, Snail};
use warren_snail::room::Sizes;
use weather::{tmp, write};

const DDL: &str = "CREATE SCHEMA s;
     CREATE TABLE s.a (id bigint NOT NULL, k integer, name text NOT NULL, PRIMARY KEY (id));
     CREATE INDEX a_k ON s.a (k, id) INCLUDE (name);
     CREATE TABLE s.b (k bigint NOT NULL, n integer NOT NULL, v text NOT NULL, PRIMARY KEY (k, n));
     CREATE TABLE s.c (w text NOT NULL, x integer NOT NULL, PRIMARY KEY (w, x));
     CREATE TABLE s.d (w text NOT NULL, y integer NOT NULL, PRIMARY KEY (w, y));
     CREATE TABLE s.e (k integer NOT NULL, id integer NOT NULL, PRIMARY KEY (k, id));
     CREATE TABLE s.f (k bigint NOT NULL, z text NOT NULL, PRIMARY KEY (k));";

/// Rows of `a`: ten ids a key, every 97th key NULL; of `b`: three to six rows a key, every key
/// past 40 and every seventh missing; of `c` and `d`: words, some only in one of them; of `e`: three
/// keys of 3,000 rows each, more than a block holds, and of `f` one row for each but one of them.
const A: i64 = 5_000;

/// The snail, written, then rows inserted into blocks that hold rows already.
fn snail(name: &str) -> PathBuf {
    let path = tmp(&format!("along-{name}.snail"));
    write(&path, &Catalog::parse(DDL).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    let run = |w: &mut Snail, sql: String| {
        w.execute(&sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    };
    run(
        &mut w,
        format!(
            "INSERT INTO s.a SELECT i, CASE WHEN i % 97 = 0 THEN NULL ELSE (i * 7) % 500 END, \
             'a' || i FROM generate_series(0, {}) i",
            A - 1
        ),
    );
    run(
        &mut w,
        "INSERT INTO s.b SELECT k, n, 'b' || k || '.' || n FROM generate_series(0, 520) k, \
         generate_series(0, 5) n WHERE k % 7 <> 0 AND n <= 2 + k % 4"
            .into(),
    );
    run(
        &mut w,
        "INSERT INTO s.c SELECT 'w' || (i % 300), i FROM generate_series(0, 2999) i".into(),
    );
    run(
        &mut w,
        "INSERT INTO s.d SELECT 'w' || (i % 400), i FROM generate_series(0, 1599) i \
         WHERE i % 400 > 50"
            .into(),
    );
    run(
        &mut w,
        "INSERT INTO s.e SELECT i % 3, i FROM generate_series(0, 8999) i".into(),
    );
    run(
        &mut w,
        "INSERT INTO s.f VALUES (0, 'zero'), (2, 'two'), (3, 'three')".into(),
    );
    drop(w);
    // Written again past the first cut: each lands after its block's sorted rows.
    let mut w = Snail::open_writing(&path).unwrap();
    run(
        &mut w,
        format!(
            "INSERT INTO s.a SELECT i, (i * 13) % 500, 'late' || i FROM generate_series({A}, {}) i",
            A + 299
        ),
    );
    run(
        &mut w,
        "INSERT INTO s.b SELECT k, 9, 'late' || k FROM generate_series(1, 520, 3) k".into(),
    );
    run(
        &mut w,
        "INSERT INTO s.c SELECT 'w' || (100 + i % 37), 5000 + i FROM generate_series(0, 99) i"
            .into(),
    );
    run(
        &mut w,
        "INSERT INTO s.e SELECT i % 3, 20000 + i FROM generate_series(0, 299) i".into(),
    );
    path
}

/// A question's rows, each its values as text, sorted; and its round, in a room of `room` bytes or
/// the default room.
fn asked(path: &Path, q: &str, room: Option<u64>) -> (Vec<String>, Round) {
    let mut snail = Snail::open(path).unwrap();
    if let Some(r) = room {
        snail.size_rounds(Sizes::of(r));
    }
    let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
    let mut rows: Vec<String> = snail
        .text_of(&b)
        .unwrap()
        .into_iter()
        .map(|r| {
            r.into_iter()
                .map(|v| v.unwrap_or_else(|| "NULL".into()))
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect();
    rows.sort();
    (rows, round)
}

/// Met along the orders in a room too small for C1: the answer of the default room, each table
/// read once along `order`, its pages as predicted, and nothing written but what a grouping
/// above the join writes past the room.
fn met(path: &Path, q: &str, order: &str) -> Vec<String> {
    met_grouped(path, q, order, false)
}

fn met_grouped(path: &Path, q: &str, order: &str, grouped: bool) -> Vec<String> {
    let (want, _) = asked(path, q, None);
    let (got, round) = asked(path, q, Some(16 << 10));
    assert_eq!(got, want, "{q}");
    assert_eq!(round.order, order, "{q}: {round:?}");
    if !grouped {
        assert_eq!(round.spill_pages_written, 0, "{q}: {round:?}");
    }
    assert_eq!(
        round.column_pages_read + round.column_pages_held + round.column_pages_unread,
        round.column_pages_predicted,
        "{q}: {round:?}"
    );
    got
}

#[test]
fn an_inner_join_s_keys_leading_both_orders_meet_along_them() {
    let path = snail("inner");
    let q = "SELECT a.id, a.name, b.n, b.v FROM s.a a JOIN s.b b ON b.k = a.k";
    let rows = met(&path, q, "a_k+b_pkey");
    assert!(rows.len() > A as usize, "{}", rows.len());
    // A row of each side's tail meets the other's.
    assert!(
        rows.iter().any(|r| r.contains("|9|late")),
        "a late row of b met"
    );
    assert!(
        rows.iter().any(|r| r.contains("|late5")),
        "a late row of a met"
    );
    // Written from the other table: the same pairs.
    let flipped = "SELECT a.id, a.name, b.n, b.v FROM s.b b JOIN s.a a ON a.k = b.k";
    assert_eq!(met(&path, flipped, "b_pkey+a_k"), rows);
}

#[test]
fn a_left_join_keeps_its_rows_that_meet_none_and_those_whose_key_is_null() {
    let path = snail("left");
    let q = "SELECT a.id, b.n FROM s.a a LEFT JOIN s.b b ON b.k = a.k";
    let rows = met(&path, q, "a_k+b_pkey");
    // Every key of a that b lacks, and every NULL key, comes back once with b NULL.
    let alone: Vec<&String> = rows.iter().filter(|r| r.ends_with("|NULL")).collect();
    assert!(alone.iter().any(|r| *r == "0|NULL"), "id 0's key is NULL");
    assert!(alone.iter().any(|r| *r == "97|NULL"), "id 97's key is NULL");
    assert!(alone.len() > 100, "{}", alone.len());
    // A RIGHT JOIN is the same join, the kept table written on the right.
    let right = "SELECT a.id, b.n FROM s.b b RIGHT JOIN s.a a ON b.k = a.k";
    assert_eq!(met(&path, right, "a_k+b_pkey"), rows);
}

#[test]
fn an_on_s_other_conditions_and_where_s_on_the_side_left_null_are_read_on_each_pair() {
    let path = snail("tests");
    // A comparison beside the keys: a kept row whose pairs all fail it stands alone.
    met(
        &path,
        "SELECT a.id, b.n FROM s.a a LEFT JOIN s.b b ON b.k = a.k AND b.n <> a.id",
        "a_k+b_pkey",
    );
    met(
        &path,
        "SELECT a.id, b.n FROM s.a a JOIN s.b b ON b.k = a.k AND b.n < a.k",
        "a_k+b_pkey",
    );
    // WHERE on the table a LEFT JOIN may leave NULL keeps the rows that met none.
    let rows = met(
        &path,
        "SELECT a.id FROM s.a a LEFT JOIN s.b b ON b.k = a.k WHERE b.v IS NULL",
        "a_k+b_pkey",
    );
    assert!(rows.contains(&"0".to_string()));
}

#[test]
fn text_keys_meet_along_their_orders_as_their_bytes_order_them() {
    let path = snail("text");
    let q = "SELECT c.w, c.x, d.y FROM s.c c JOIN s.d d USING (w)";
    let rows = met(&path, q, "c_pkey+d_pkey");
    assert!(
        rows.iter().any(|r| r
            .split('|')
            .nth(1)
            .is_some_and(|x| x.parse::<i64>().unwrap_or(0) >= 5000)),
        "a late row of c met"
    );
    met_grouped(
        &path,
        "SELECT w, count(*) FROM s.c c LEFT JOIN s.d d USING (w) GROUP BY w",
        "c_pkey+d_pkey",
        true,
    );
}

#[test]
fn a_fold_over_two_tables_met_along_their_orders_takes_each_run_of_one_key_whole() {
    let path = snail("folds");
    // Ten rows of `a` a key, three to seven of `b`'s.
    for q in [
        // Nothing read beyond the key: two runs are one row, their counts multiplied.
        "SELECT count(*) FROM s.a a JOIN s.b b ON b.k = a.k",
        // The first's columns read: each of its rows the second's count times; the second's,
        // each of its rows the first's count times.
        "SELECT count(*), sum(a.id), max(a.name) FROM s.a a JOIN s.b b ON b.k = a.k",
        "SELECT count(*), sum(b.n), min(b.v) FROM s.a a JOIN s.b b ON b.k = a.k",
        // Both read, or a pair tested: pair by pair.
        "SELECT sum(a.id), sum(b.n) FROM s.a a JOIN s.b b ON b.k = a.k",
        "SELECT count(*), sum(b.n) FROM s.a a JOIN s.b b ON b.k = a.k AND b.n < a.k",
        // A LEFT JOIN's runs that meet none, and its rows whose key is NULL.
        "SELECT count(*), sum(b.n), min(b.v) FROM s.a a LEFT JOIN s.b b ON b.k = a.k",
        "SELECT count(*), sum(a.id) FROM s.a a LEFT JOIN s.b b ON b.k = a.k",
    ] {
        met(&path, q, "a_k+b_pkey");
    }
    // The count as the pipeline makes it, a row a pair.
    let q = "SELECT count(*) FROM s.a a JOIN s.b b ON b.k = a.k";
    let pairs = "SELECT count(*) FROM (SELECT a.id FROM s.a a JOIN s.b b ON b.k = a.k) t";
    assert_eq!(
        met(&path, q, "a_k+b_pkey"),
        asked(&path, pairs, Some(16 << 10)).0
    );
    // Runs of 3,100 rows crossing blocks' ends, grouped by the second's column and the key.
    assert_eq!(
        met(
            &path,
            "SELECT f.z, count(*), sum(f.k) FROM s.e e JOIN s.f f ON f.k = e.k GROUP BY f.z",
            "e_pkey+f_pkey",
        ),
        ["two|3100|6200", "zero|3100|0"]
    );
    met(
        &path,
        "SELECT e.k, count(*), sum(e.id) FROM s.e e JOIN s.f f ON f.k = e.k GROUP BY e.k",
        "e_pkey+f_pkey",
    );
    // A USING the question path reads as its ON: the same count, met along both orders.
    let using = "SELECT count(*) FROM s.c c JOIN s.d d USING (w)";
    let on = "SELECT count(*) FROM s.c c JOIN s.d d ON c.w = d.w";
    assert_eq!(
        met(&path, using, "c_pkey+d_pkey"),
        met(&path, on, "c_pkey+d_pkey")
    );
}

#[test]
fn a_run_of_one_key_crossing_blocks_ends_meets_whole() {
    let path = snail("cross");
    // The run of each key of `e` crosses its blocks' ends, on the first side and on the second.
    let q = "SELECT e.id, f.z FROM s.e e JOIN s.f f ON f.k = e.k";
    let rows = met(&path, q, "e_pkey+f_pkey");
    assert_eq!(rows.len(), 2 * 3_100);
    let flipped = "SELECT e.id, f.z FROM s.f f JOIN s.e e ON e.k = f.k";
    assert_eq!(met(&path, flipped, "f_pkey+e_pkey"), rows);
    let left = met(
        &path,
        "SELECT e.id, f.z FROM s.e e LEFT JOIN s.f f ON f.k = e.k",
        "e_pkey+f_pkey",
    );
    assert_eq!(left.len(), 3 * 3_100);
    assert_eq!(left.iter().filter(|r| r.ends_with("|NULL")).count(), 3_100);
}
