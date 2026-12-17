//! A round's places on a table that cuts: a binary tree of 2^14 - 1 rows, a node's children 2c and
//! 2c + 1, ordered by its parent, so a node's children lie together and the root last. Each read of
//! a statement is priced from its directory once the rows before it are known, and reads exactly
//! its pages less those the round holds; the statement's pages are its reads'. A table met with rows
//! made before it is kept to their keys; no page is read twice in one round; and a round past its
//! room writes the rows past it once and reads them back once, to a file of its own.

mod weather;

use std::path::PathBuf;
use warren_snail::catalog::Catalog;
use warren_snail::read::{Round, Snail};
use warren_snail::room::Sizes;
use warren_snail::values::{push_datum, Values};
use warren_snail::write::Rows;
use weather::{tmp, write};

/// The tree's nodes: ids 1 to 2^14 - 1.
const N: i64 = (1 << 14) - 1;

/// The root's parent, past every id, so the root lies last.
const ROOT_PARENT: i64 = 1 << 14;

const DDL: &str =
    "CREATE SCHEMA s; CREATE TABLE s.t (parent bigint NOT NULL, id bigint NOT NULL, PRIMARY KEY (parent, id));";

/// The tree, as a snail of its own.
fn tree(name: &str) -> PathBuf {
    let path = tmp(&format!("rounds-{name}.snail"));
    let catalog = Catalog::parse(DDL).unwrap();
    let table = catalog.table("s.t").unwrap();
    let parent = |id: i64| if id == 1 { ROOT_PARENT } else { id / 2 };
    let columns = table
        .columns
        .iter()
        .enumerate()
        .map(|(c, col)| {
            let mut v = Values::new(col.ty);
            for id in 1..=N {
                let x = if c == 0 { parent(id) } else { id };
                push_datum(
                    &mut v,
                    &warren_snail::composed::scalar_in(col.ty, &x.to_string()).unwrap(),
                );
            }
            v
        })
        .collect();
    write(&path, &catalog, &[("s.t".into(), Rows { columns })]).unwrap();
    path
}

/// A question's one integer.
fn one(b: &arrow::array::RecordBatch) -> i64 {
    let rows = warren_snail::read::pipeline_rows(b).unwrap();
    match &rows[..] {
        [r] => match &r[..] {
            [warren_snail::read::Value::Int(v)] => *v,
            [warren_snail::read::Value::Num(v, 0)] => *v as i64,
            other => panic!("one integer: {other:?}"),
        },
        other => panic!("one row: {other:?}"),
    }
}

/// Every read of a round priced exactly before it was read, and the round's pages their sum.
fn each_read_exact(q: &str, round: &Round) {
    assert!(!round.reads.is_empty(), "{q}: no read");
    let (mut predicted, mut held, mut read) = (0, 0, 0);
    for (i, r) in round.reads.iter().enumerate() {
        assert_eq!(
            r.directory_pages, r.directory_pages_predicted,
            "{q}: read {i}: {r:?}"
        );
        assert_eq!(
            r.column_pages_read,
            r.column_pages_predicted - r.column_pages_held,
            "{q}: read {i}: {r:?}"
        );
        assert!(
            r.column_pages_low <= r.column_pages_predicted
                && r.column_pages_predicted <= r.column_pages_high,
            "{q}: read {i}: {r:?}"
        );
        predicted += r.column_pages_predicted;
        held += r.column_pages_held;
        read += r.column_pages_read;
    }
    assert_eq!(
        (
            round.column_pages_predicted,
            round.column_pages_held,
            round.column_pages_read
        ),
        (predicted, held, read),
        "{q}"
    );
}

/// The column pages of the whole table, as a read of every row reads them.
fn whole(path: &PathBuf) -> u64 {
    let mut snail = Snail::open(path).unwrap();
    let (_, r) = snail.ask("SELECT t.parent, t.id FROM s.t t", None).unwrap();
    r.column_pages_predicted
}

/// A walk of the tree from node `from`: its nodes counted.
fn walk(from: i64) -> String {
    format!(
        "WITH RECURSIVE w (id) AS (SELECT CAST({from} AS bigint) UNION ALL \
         SELECT t.id FROM s.t t JOIN w ON t.parent = w.id) SELECT count(*) FROM w"
    )
}

/// The nodes under `from`, itself among them, and the levels they lie on.
fn under(from: i64) -> (i64, usize) {
    let (mut nodes, mut levels, mut width) = (0, 0, 1);
    let mut first = from;
    while first <= N {
        nodes += width.min(N - first + 1);
        levels += 1;
        first *= 2;
        width *= 2;
    }
    (nodes, levels)
}

#[test]
fn a_recursion_reads_its_table_kept_to_each_run_s_keys_and_no_page_twice() {
    let path = tree("walk");
    let table = whole(&path);
    for from in [1, 128] {
        let q = walk(from);
        let mut snail = Snail::open(&path).unwrap();
        let (b, round) = snail.ask(&q, None).unwrap();
        let (nodes, levels) = under(from);
        assert_eq!(one(&b), nodes, "{q}");
        // One read a run, the last adding nothing.
        assert_eq!(round.reads.len(), levels, "{q}");
        each_read_exact(&q, &round);
        // Each run reads only the pages its keys lie on, so the runs together ask for less than the
        // table each time; and no page comes from the file twice.
        assert!(
            round.column_pages_predicted < levels as u64 * table,
            "{q}: {round:?}"
        );
        assert!(round.column_pages_read <= table, "{q}: {round:?}");
        if from == 1 {
            assert_eq!(round.column_pages_read, table, "{q}: every page once");
        }
        eprintln!(
            "{from}: runs {} asked {} read {} of {table}",
            round.reads.len(),
            round.column_pages_predicted,
            round.column_pages_read
        );
    }
}

/// A question asked of the tree on a snail opened afresh: its answer's one integer, and its round,
/// every read exact.
fn asked(path: &PathBuf, q: &str) -> (i64, Round) {
    let mut snail = Snail::open(path).unwrap();
    let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
    each_read_exact(q, &round);
    (one(&b), round)
}

#[test]
fn a_table_met_with_rows_made_before_it_is_kept_to_their_keys_in_each_place() {
    let path = tree("places");
    let table = whole(&path);
    // Node 3000's two children are 6000 and 6001; their four, 12000 to 12003, sum to 48,006.
    let step = "WITH k AS (SELECT t.id FROM s.t t WHERE t.parent = 3000) \
                SELECT sum(u.id) FROM k JOIN s.t u ON u.parent = k.id";
    // OFFSET 0 keeps the derived table one, as 18.6 keeps it, its rows found before what they meet.
    let comma = "SELECT sum(u.id) FROM (SELECT t.id FROM s.t t WHERE t.parent = 3000 OFFSET 0) k, s.t u \
                 WHERE u.parent = k.id";
    // The children of 4000 to 4003 are 8000 to 8007, each a parent: 8 of them.
    let subquery = "SELECT count(*) FROM s.t t WHERE t.parent BETWEEN 4000 AND 4003 \
                    AND EXISTS (SELECT 1 FROM s.t u WHERE u.parent = t.id)";
    // The children of 100 to 110, 200 to 221, are parents: an INTERSECT keeps the 22; an EXCEPT of
    // the children of 8000 to 8191, 16000 to 16383, keeps all 384, none of them a parent.
    let intersect =
        "SELECT count(*) FROM (SELECT t.id FROM s.t t WHERE t.parent BETWEEN 100 AND 110 \
                     INTERSECT SELECT u.parent FROM s.t u) x";
    let except =
        "SELECT count(*) FROM (SELECT t.id FROM s.t t WHERE t.parent BETWEEN 8000 AND 8191 \
                  EXCEPT SELECT u.parent FROM s.t u) x";
    for (q, want, reads) in [
        (step, 48_006, 2),
        (comma, 48_006, 2),
        (subquery, 8, 2),
        (intersect, 22, 2),
        (except, 384, 2),
    ] {
        let (got, round) = asked(&path, q);
        assert_eq!(got, want, "{q}");
        assert_eq!(round.reads.len(), reads, "{q}: {round:?}");
        // The table read second, kept to the first's keys, reads its blocks in part of the table.
        let kept = &round.reads[1];
        assert!(
            kept.blocks_read > 0 && kept.column_pages_predicted < table / 4,
            "{q}: {kept:?}"
        );
    }
    // A table a RIGHT JOIN keeps whole is never kept to the other side's keys: every node, four of
    // them met, read of the one column of its the question names.
    let right =
        "SELECT count(*), count(k.id) FROM (SELECT t.id FROM s.t t WHERE t.parent = 3000 OFFSET 0) k \
                 RIGHT JOIN s.t u ON u.parent = k.id";
    let mut snail = Snail::open(&path).unwrap();
    let (b, round) = snail.ask(right, None).unwrap();
    each_read_exact(right, &round);
    let rows = warren_snail::read::pipeline_rows(&b).unwrap();
    assert_eq!(
        format!("{rows:?}"),
        format!(
            "{:?}",
            [[
                warren_snail::read::Value::Int(N),
                warren_snail::read::Value::Int(4)
            ]]
        ),
        "{right}"
    );
    assert_eq!(
        round.reads[1].column_pages_predicted,
        table / 2,
        "{right}: {round:?}"
    );
}

#[test]
fn a_page_read_once_in_a_round_is_not_read_again() {
    let path = tree("once");
    let table = whole(&path);
    // Two arms on one table read it twice, the second from the pages the first kept: every one of
    // them held, none from the file.
    let q = "SELECT count(x.id) FROM (SELECT t.id FROM s.t t UNION ALL SELECT u.id FROM s.t u) x";
    let (got, round) = asked(&path, q);
    assert_eq!(got, 2 * N);
    assert_eq!(round.reads.len(), 2);
    assert_eq!(
        round.reads[0].column_pages_read,
        table / 2,
        "{q}: {round:?}"
    );
    assert_eq!(
        (
            round.reads[1].column_pages_held,
            round.reads[1].column_pages_read
        ),
        (table / 2, 0),
        "{q}: {round:?}"
    );
    // With nothing held between rounds, the round's room keeps them.
    #[cfg(feature = "standalone")]
    {
        let mut snail = Snail::open_holding(&path, 0).unwrap();
        let (_, round) = snail.ask(q, None).unwrap();
        each_read_exact(q, &round);
        assert_eq!(
            (round.reads[1].column_pages_held, round.column_pages_read),
            (table / 2, table / 2),
            "{q}: {round:?}"
        );
    }
    // With no room to keep them in, and none held between rounds, the second reads them again.
    #[cfg(feature = "standalone")]
    let mut snail = Snail::open_holding(&path, 0).unwrap();
    #[cfg(not(feature = "standalone"))]
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(0));
    let (_, round) = snail.ask(q, None).unwrap();
    each_read_exact(q, &round);
    assert_eq!(round.column_pages_read, table, "{q}: {round:?}");
}

/// What one chunk of rows of `row` bytes on the spill holds in hand, at most: a block's rows as the
/// table hands them on, or the rows that first pass four pages, handed back from the spill; a row of
/// integers, `row / 9` of them, in hand as `in_hand` holds it.
fn one_chunk(path: &PathBuf, row: u64) -> u64 {
    let block = Snail::open(path)
        .unwrap()
        .blocks()
        .unwrap()
        .iter()
        .map(|b| b.rows)
        .max()
        .unwrap();
    block.max((4 * 4096u64).div_ceil(row)) * in_hand(row / 9) + FOLD
}

/// The bytes a row of `values` values holds in hand, handed from place to place: its vector and its
/// values.
fn in_hand(values: u64) -> u64 {
    (std::mem::size_of::<Vec<warren_snail::read::Value>>()
        + values as usize * std::mem::size_of::<warren_snail::read::Value>()) as u64
}

/// The bytes the first `rows` rows of `values` integers take held column-wise: each integer 8 bytes,
/// and a word of NULL bits a column for every 64 rows begun.
fn held_ints(rows: u64, values: u64) -> u64 {
    values * (8 * rows + 8 * rows.div_ceil(64))
}

/// How many rows of `values` integers `bytes` hold column-wise.
fn rows_in(bytes: u64, values: u64) -> u64 {
    let mut rows = bytes / (9 * values);
    while held_ints(rows + 1, values) <= bytes {
        rows += 1;
    }
    while held_ints(rows, values) > bytes {
        rows -= 1;
    }
    rows
}

/// What a fold of no GROUP BY holds beside: its one group's first row and folds, at most.
const FOLD: u64 = 64;

/// A directory of the test's own, for a round's spill.
fn spill_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("rounds-spill-{name}"));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

#[test]
fn a_step_past_the_round_s_room_writes_the_rows_past_it_once_and_reads_them_back_once() {
    let path = tree("spill");
    let dir = spill_dir("step");
    // The step holds every node, two integers a row held column-wise, 8 bytes each and a word of
    // NULL bits a column every 64 rows: a room of 65,536 bytes holds 4,032 of them, 65,520 bytes; the
    // other 12,351, 18 bytes each on the spill, are 222,318 bytes, 55 pages. The read's plan takes
    // part of the room: while it takes under 2,656 bytes, 3,868 rows or more are held and no page
    // more is written.
    let room: u64 = 65_536;
    let row = 18;
    let held = rows_in(room, 2);
    let past = (N as u64 - held) * row;
    let pages = past.div_ceil(4096);
    assert_eq!((held, pages), (4_032, 55));
    let least_held = rows_in(room - 2_656, 2);
    assert_eq!(((N as u64 - least_held) * row).div_ceil(4096), pages);
    // Both its columns read around it, so it holds both, as 18.6 holds only what is read. Read
    // twice, it is made whole, written once, and read back once by each reader.
    let q = "WITH a AS (SELECT t.parent, t.id FROM s.t t) \
             SELECT x.s + y.s FROM (SELECT sum(a.id) AS s FROM a) x, (SELECT sum(a.parent) AS s FROM a) y";
    let parents: i64 = (2..=N).map(|id| id / 2).sum::<i64>() + ROOT_PARENT;
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(room).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap();
    each_read_exact(q, &round);
    assert_eq!(one(&b), N * (N + 1) / 2 + parents, "{q}");
    assert_eq!(
        (round.spill_pages_written, round.spill_pages_read),
        (pages, 2 * pages),
        "{q}: {round:?}"
    );
    // The step reading it is handed its FROM a chunk at a time: the most held is the room, and what
    // one chunk holds in hand, the rows of a block of the table or of four pages of the spill.
    assert!(
        round.bytes_held >= held_ints(least_held, 2) + 3 * 4096
            && round.bytes_held <= room + one_chunk(&path, row),
        "{q}: {round:?}"
    );
    eprintln!("room {room}: most held {}", round.bytes_held);
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        0,
        "the spill is removed as soon as it is opened"
    );
    // Given room for every row, it writes nothing.
    snail.size_rounds(Sizes::of(1 << 20).in_dir(&dir));
    let (_, round) = snail.ask(q, None).unwrap();
    assert_eq!((round.spill_pages_written, round.spill_pages_read), (0, 0));
    // Past the most its opener lets it write, it is refused by name.
    snail.size_rounds(Sizes::of(room).in_dir(&dir).at_most(10 * 4096));
    let refused = snail.ask(q, None).unwrap_err().to_string();
    assert!(refused.contains("lets it spill"), "{refused}");
}

#[test]
fn a_step_read_once_is_made_as_its_reader_reads_it_and_writes_nothing() {
    let path = tree("read-once");
    let dir = spill_dir("read-once");
    // A derived table, a WITH query and a set read once, each its reader's whole FROM: made as its
    // reader reads it, as 18.6's subquery scan pulls its rows, a chunk at a time, nothing written
    // and nothing held whole. Made whole past a room of 64 KiB, the tree's two columns wrote 55
    // pages, and the set's 200,000 integers 422 (2026-12-04).
    let room: u64 = 65_536;
    let parents: i64 = (2..=N).map(|id| id / 2).sum::<i64>() + ROOT_PARENT;
    let tree_sum = N * (N + 1) / 2 + parents;
    for (q, want) in [
        ("SELECT sum(a.id) + sum(a.parent) FROM (SELECT t.parent, t.id FROM s.t t) a", tree_sum),
        (
            "WITH a AS (SELECT t.parent, t.id FROM s.t t) SELECT sum(a.id) + sum(a.parent) FROM a",
            tree_sum,
        ),
        ("SELECT count(*) FROM (SELECT generate_series(1, 200000) AS g) x", 200_000),
    ] {
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(room).in_dir(&dir));
        let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
        assert_eq!(one(&b), want, "{q}");
        assert_eq!(
            (round.spill_pages_written, round.spill_pages_read),
            (0, 0),
            "{q}: {round:?}"
        );
        assert!(round.bytes_held <= room + one_chunk(&path, 18), "{q}: {round:?}");
    }
}

/// Each row's integers.
fn ints(b: &arrow::array::RecordBatch) -> Vec<Vec<i64>> {
    warren_snail::read::pipeline_rows(b)
        .unwrap()
        .into_iter()
        .map(|r| {
            r.into_iter()
                .map(|v| match v {
                    warren_snail::read::Value::Int(x) => x,
                    other => panic!("an integer: {other:?}"),
                })
                .collect()
        })
        .collect()
}

#[test]
fn a_window_past_the_round_s_room_holds_every_partition_whole_and_writes_the_rows_past_it_once() {
    let path = tree("window");
    let dir = spill_dir("window");
    // Every node, partitioned by its id modulo 64 and numbered by id: node i is the
    // ((i - i % 64) / 64)-th of its partition, one more where i % 64 is not 0.
    let q = "SELECT t.id, row_number() OVER (PARTITION BY t.id % 64 ORDER BY t.id) FROM s.t t";
    let rank = |i: i64| (i - i % 64) / 64 + i64::from(i % 64 != 0);
    // The step holds every row as the table's read gives it, keyed by its partition's hash: each row
    // one string of bytes as the spill writes it, the one column it names, `id`, 9 bytes, beside the
    // 32 bytes that find it (its hash, its place, the string's box): 41 bytes a row. The 16,383 rows
    // to come are 671,703 bytes, within two rooms of 512 KiB, so the rows past the room are written
    // as one part, once. The read's plan holds a block read's 40 bytes for each of the table's 31
    // blocks, 1,240: the room holds 12,757 rows, and the other 3,626 at 9 bytes are 32,634 bytes, 8
    // pages, 8 for any share of the plan's to 1,825 bytes. (Read with the table's other column, 18
    // bytes a row and 50 with what finds it, 27 pages, until K11.)
    let room: u64 = 512 << 10;
    let row = 9 + 32;
    assert!(N as u64 * row <= 2 * room);
    let rows_held = |plan: u64| (room - plan) / row;
    let pages = ((N as u64 - rows_held(31 * 40)) * 9).div_ceil(4096);
    assert_eq!((rows_held(31 * 40), pages), (12_757, 8));
    for plan in [0, 1_825] {
        assert_eq!(((N as u64 - rows_held(plan)) * 9).div_ceil(4096), pages);
    }
    for (sizes, written) in [
        (Sizes::of(room).in_dir(&dir), pages),
        (Sizes::default().in_dir(&dir), 0),
    ] {
        let size = sizes.bytes;
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(sizes);
        let (b, round) = snail.ask(q, None).unwrap();
        weather::exact(q, &round);
        let mut got = ints(&b);
        got.sort();
        assert_eq!(got.len() as i64, N);
        for (k, r) in got.iter().enumerate() {
            assert_eq!(r, &vec![k as i64 + 1, rank(k as i64 + 1)], "{q}");
        }
        assert_eq!(
            (round.spill_pages_written, round.spill_pages_read),
            (written, written),
            "{q}: {round:?}"
        );
        // Beside the room, one chunk in hand: the part written is read back a chunk at a time.
        assert!(
            round.bytes_held <= size + one_chunk(&path, 18),
            "{q}: {round:?}"
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    }
}

/// Purchases: 16,384, each of one of 512 owners spread over them, at its own moment.
const P_DDL: &str =
    "CREATE SCHEMA s; CREATE TABLE s.p (id bigint NOT NULL, owner bigint NOT NULL, at bigint NOT NULL, \
                     PRIMARY KEY (id)); CREATE INDEX p_owner ON s.p (owner, at) INCLUDE (id);";
const PURCHASES: i64 = 1 << 14;

fn owner(i: i64) -> i64 {
    i * 7919 % 512
}

fn purchases(name: &str) -> PathBuf {
    let path = tmp(&format!("rounds-{name}.snail"));
    let catalog = Catalog::parse(P_DDL).unwrap();
    let table = catalog.table("s.p").unwrap();
    let columns = table
        .columns
        .iter()
        .enumerate()
        .map(|(c, col)| {
            let mut v = Values::new(col.ty);
            for i in 0..PURCHASES {
                let x = match c {
                    0 => i,
                    1 => owner(i),
                    _ => PURCHASES - i,
                };
                push_datum(
                    &mut v,
                    &warren_snail::composed::scalar_in(col.ty, &x.to_string()).unwrap(),
                );
            }
            v
        })
        .collect();
    write(&path, &catalog, &[("s.p".into(), Rows { columns })]).unwrap();
    path
}

/// Each purchase's place among its owner's by moment, as (id, place), in id order.
fn places(rows: &[(i64, i64, i64)]) -> Vec<Vec<i64>> {
    let mut by: std::collections::BTreeMap<i64, Vec<(i64, i64)>> = Default::default();
    for &(id, o, at) in rows {
        by.entry(o).or_default().push((at, id));
    }
    let mut out = Vec::new();
    for (_, mut v) in by {
        v.sort();
        for (k, (_, id)) in v.into_iter().enumerate() {
            out.push(vec![id, k as i64 + 1]);
        }
    }
    out.sort();
    out
}

const BY_OWNER: &str =
    "SELECT p.id, row_number() OVER (PARTITION BY p.owner ORDER BY p.at) FROM s.p p";

#[test]
fn a_window_a_strand_gives_is_read_along_it_a_partition_at_a_time_where_its_price_is_fewest() {
    let path = purchases("strand");
    let dir = spill_dir("strand");
    let rows: Vec<(i64, i64, i64)> = (0..PURCHASES)
        .map(|i| (i, owner(i), PURCHASES - i))
        .collect();
    let want = places(&rows);
    // Each order's pages for every column, from its directory.
    let base = "SELECT p.id, p.owner, p.at FROM s.p p";
    let pages = |order: &str| {
        Snail::open(&path)
            .unwrap()
            .price(base, Some(order))
            .unwrap()
            .column_pages
    };
    let (own, strand) = (pages("p_pkey"), pages("p_owner"));
    // Held whole along the table's own order, every purchase is three integers, 27 bytes.
    let held = PURCHASES as u64 * 27;
    for room in [64 << 10, 128 << 20] {
        let sort = 2 * held.saturating_sub(room).div_ceil(4096);
        let wins = strand < own + sort;
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(room).in_dir(&dir));
        let (b, round) = snail.ask(BY_OWNER, None).unwrap();
        weather::exact(BY_OWNER, &round);
        let mut got = ints(&b);
        got.sort();
        assert_eq!(got, want, "{room}");
        assert_eq!(
            round.order,
            if wins { "p_owner" } else { "p_pkey" },
            "{room}: {own} against {strand} with {sort}"
        );
        if wins {
            // One owner's purchases held at a time, nothing written.
            assert_eq!((round.spill_pages_written, round.spill_pages_read), (0, 0));
            assert!(round.bytes_held <= room, "{round:?}");
        }
        eprintln!(
            "{room}: own {own}, strand {strand}, sort {sort}: read along {}, {} pages, held {}",
            round.order, round.column_pages_predicted, round.bytes_held
        );
    }
}

#[cfg(feature = "standalone")]
#[test]
fn a_strand_s_rows_written_after_its_blocks_were_cut_are_put_in_their_place_first() {
    let path = purchases("tails");
    let mut rows: Vec<(i64, i64, i64)> = (0..PURCHASES)
        .map(|i| (i, owner(i), PURCHASES - i))
        .collect();
    // Purchases made after the cut, each at a moment before every one its owner had: they go after
    // each block's sorted rows, and come first in their partitions.
    let mut w = Snail::open_writing(&path).unwrap();
    for k in 0..64 {
        let (id, o, at) = (PURCHASES + k, (k * 37) % 512, -k);
        w.execute(&format!("INSERT INTO s.p VALUES ({id}, {o}, {at})"))
            .unwrap();
        rows.push((id, o, at));
    }
    drop(w);
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(64 << 10));
    let (b, round) = snail.ask(BY_OWNER, None).unwrap();
    weather::exact(BY_OWNER, &round);
    assert_eq!(round.order, "p_owner");
    let mut got = ints(&b);
    got.sort();
    assert_eq!(got, places(&rows));
    // A scan along the strand, ordered as it leads, hands out each block's rows in order: block by
    // block, every row in its place.
    let q = "SELECT p.owner, p.at, p.id FROM s.p p ORDER BY p.owner, p.at";
    let mut scan = snail.scan(q, Some("p_owner")).unwrap();
    let mut blocks = 0;
    let mut all = Vec::new();
    while let Some(b) = snail.next_block(&mut scan).unwrap() {
        blocks += 1;
        all.extend(ints(&b));
    }
    let mut want: Vec<Vec<i64>> = rows.iter().map(|&(id, o, at)| vec![o, at, id]).collect();
    want.sort();
    assert!(blocks > 1, "{blocks}");
    assert_eq!(all, want);
}

#[test]
fn a_table_kept_to_a_few_keys_reads_their_block_in_part() {
    // Beside the tree, 16,384 rows keyed by a 4-byte integer, a page of it 1,024 rows, so a block is
    // 1,024 rows; its two 8-byte columns take 2 pages each in every block.
    let path = tmp("rounds-part.snail");
    let ddl = format!(
        "{DDL} CREATE TABLE s.w (k integer NOT NULL, v bigint NOT NULL, x bigint NOT NULL, \
         PRIMARY KEY (k));"
    );
    let catalog = Catalog::parse(&ddl).unwrap();
    let column =
        |table: &str, c: usize, f: &dyn Fn(i64) -> i64, n: std::ops::RangeInclusive<i64>| {
            let col = &catalog.table(table).unwrap().columns[c];
            let mut v = Values::new(col.ty);
            for i in n {
                push_datum(
                    &mut v,
                    &warren_snail::composed::scalar_in(col.ty, &f(i).to_string()).unwrap(),
                );
            }
            v
        };
    let parent = |id: i64| if id == 1 { ROOT_PARENT } else { id / 2 };
    let tree = Rows {
        columns: vec![
            column("s.t", 0, &parent, 1..=N),
            column("s.t", 1, &|i| i, 1..=N),
        ],
    };
    let wide = Rows {
        columns: vec![
            column("s.w", 0, &|i| i, 0..=(1 << 14) - 1),
            column("s.w", 1, &|i| 3 * i, 0..=(1 << 14) - 1),
            column("s.w", 2, &|i| -i, 0..=(1 << 14) - 1),
        ],
    };
    write(
        &path,
        &catalog,
        &[("s.t".into(), tree), ("s.w".into(), wide)],
    )
    .unwrap();
    // Node 3000's children, 6000 and 6001, lie in the block of 5,120 to 6,143, at its 880th and 881st
    // rows: the key's one page and the second of v's two.
    // OFFSET 0 keeps the derived table one, as 18.6 keeps it, its rows found before what they meet.
    let q = "SELECT sum(w.v) FROM (SELECT t.id FROM s.t t WHERE t.parent = 3000 OFFSET 0) k \
             JOIN s.w w ON w.k = k.id";
    let (got, round) = asked(&path, q);
    assert_eq!(got, 3 * (6000 + 6001));
    let kept = &round.reads[1];
    assert_eq!(
        (kept.blocks_read, kept.column_pages_predicted),
        (1, 2),
        "{q}: {kept:?}"
    );
    assert!(
        kept.column_pages_high > 2,
        "{q}: more than it reads: {kept:?}"
    );
}

#[test]
fn a_lateral_subquery_s_reads_are_the_round_s_and_kept_to_the_rows_before_it() {
    let path = tree("lateral");
    // Node 3000's two children, 6000 and 6001, each with two children of its own.
    let q = "SELECT sum(d.n) FROM (SELECT t.id FROM s.t t WHERE t.parent = 3000) k, \
             LATERAL (SELECT count(*) AS n FROM s.t u WHERE u.parent = k.id) d";
    let (got, round) = asked(&path, q);
    assert_eq!(got, 4, "{q}");
    // Its table is read once, in its reads, kept to the two keys: the one block they lie in, one page
    // of the one column of its its words name.
    assert_eq!(round.reads.len(), 2, "{q}: {round:?}");
    assert_eq!(round.reads[1].blocks_read, 1, "{q}: {round:?}");
    assert_eq!(round.reads[1].column_pages_predicted, 1, "{q}: {round:?}");
    // The same under a JOIN.
    let q = "SELECT sum(d.n) FROM (SELECT t.id FROM s.t t WHERE t.parent = 3000) k JOIN \
             LATERAL (SELECT count(*) AS n FROM s.t u WHERE u.parent = k.id) d ON true";
    let (got, round) = asked(&path, q);
    assert_eq!(got, 4, "{q}");
    assert_eq!(round.reads[1].column_pages_predicted, 1, "{q}: {round:?}");
}

/// Every node, twice over, each a step of its own, 18 bytes a row.
const BOTH: &str = "WITH a AS (SELECT t.parent, t.id FROM s.t t), \
                    b AS (SELECT u.parent, u.id FROM s.t u) ";

#[test]
fn a_join_of_two_sides_past_the_room_is_met_in_batches_each_row_read_back_once() {
    let path = tree("batches");
    let dir = spill_dir("batches");
    let room: u64 = 65_536;
    let row = 18;
    // Each node with a parent among the nodes meets it: every node but the root.
    let inner = format!("{BOTH}SELECT count(*), sum(b.id) FROM a JOIN b ON b.parent = a.id");
    let every = N * (N + 1) / 2;
    // A FULL JOIN adds the root, its parent none, and the 8,192 nodes that are no node's parent.
    let leaves = N - N / 2;
    let full = format!(
        "{BOTH}SELECT count(*), count(a.id), count(b.id) FROM a FULL JOIN b ON b.parent = a.id"
    );
    // A LEFT JOIN from the children: every child with its parent, the root with none.
    let left = format!("{BOTH}SELECT count(*), count(a.id) FROM b LEFT JOIN a ON b.parent = a.id");
    for (q, want) in [
        (inner, vec![N - 1, every - 1]),
        (full, vec![N + leaves, N - 1 + leaves, N]),
        (left, vec![N, N - 1]),
    ] {
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(room).in_dir(&dir));
        let (b, round) = snail.ask(&q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
        each_read_exact(&q, &round);
        assert_eq!(ints_or_nums(&b), want, "{q}");
        // The first step holds its rows column-wise in the room less the read's plan, a block read's
        // 40 bytes for each of the table's 31 blocks: 3,956, and writes the other 12,427, 55 pages.
        // The second, the room taken, writes all 16,383, 72 pages; the first's held rows are written
        // once the room is wanted, 18 more. Each side then goes into batches, a batch hashed counted
        // with its map, each row its 18 bytes and its key's 48: 1,081,278 bytes, 33 batches at least
        // in half the room, at most 41 in half of what the room leaves free, 54,000 bytes or more. So
        // its 72 pages' bytes, and more part pages than the 9 batches of its rows alone make, a part
        // page a batch at most. Every page is read back once.
        let held = rows_in(room - 31 * 40, 2);
        let first = ((N as u64 - held) * row).div_ceil(4096);
        let least = first + 72 + (held * row).div_ceil(4096) + 2 * 72;
        assert_eq!((held, first, least), (3_956, 55, 289));
        let hashed = N as u64 * (row + 48);
        assert_eq!((hashed, hashed / (room / 2) + 1, hashed / 27_000 + 1), (1_081_278, 33, 41));
        assert!(
            round.spill_pages_written > least + 2 * 9 && round.spill_pages_written <= least + 2 * 41,
            "{q}: {round:?}"
        );
        assert_eq!(
            round.spill_pages_read, round.spill_pages_written,
            "{q}: {round:?}"
        );
        // Each batch's rows within the room, 4,032 at most, and beside it the batch's map, counted
        // where it lives, 40 bytes a row at most. In hand, a chunk of the other side's batch, 911 rows
        // of two values, and of the rows met, 456 of four.
        let map = 40 * rows_in(room, 2);
        assert!(
            round.bytes_held <= room + map + 911 * in_hand(2) + 456 * in_hand(4),
            "{q}: {round:?}"
        );
        eprintln!(
            "{q}: {} pages written, most held {}",
            round.spill_pages_written, round.bytes_held
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        // With room for it all, nothing is written.
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::default().in_dir(&dir));
        let (b, round) = snail.ask(&q, None).unwrap();
        assert_eq!(ints_or_nums(&b), want, "{q}");
        assert_eq!(
            (round.spill_pages_written, round.spill_pages_read),
            (0, 0),
            "{q}"
        );
    }
}

#[test]
fn a_join_s_side_hashed_past_the_room_is_cut_by_its_rows_and_its_map() {
    // The owners' purchases, then each purchase's moment met with an id, the pipeline's hash join
    // past a room of 256 KiB: its side hashed, counted with its map in the decision to cut it, is
    // cut into batches each within the room, and the round holds within twice its room (1,167,811
    // bytes where the map was counted beside the room, 466,650 within it, 2026-12-03).
    let path = owned("keys-past");
    let dir = spill_dir("keys-past");
    let room: u64 = 256 << 10;
    let q = "SELECT count(*), sum(b.id) FROM s.o o JOIN s.p p ON p.owner = o.k JOIN s.p b ON b.id = p.at";
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(room).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
    assert_eq!(ints_or_nums(&b), vec![16_383, 16_383 * 16_384 / 2], "{q}");
    assert!(round.bytes_held <= 2 * room, "{q}: {round:?}");
    // Each row written read back once: none read again for the keys the next side is kept to.
    assert_eq!(round.spill_pages_read, round.spill_pages_written, "{q}: {round:?}");
}

#[test]
fn a_join_of_two_tables_past_the_room_writes_its_sides_in_batches() {
    // Each purchase's moment met with an id, both sides the purchases' 16,384 rows: the first side
    // is priced with the index its rows are found by, and a side's map stops where it passes what the
    // room leaves free; the sides are written and met in batches (1,330,027 and 1,616,259 bytes held
    // at 256 and 512 KiB, 44 pages and none written, 2026-12-03).
    let path = owned("two-past");
    let dir = spill_dir("two-past");
    let q = "SELECT count(*), sum(b.owner) FROM s.p a JOIN s.p b ON b.id = a.at";
    let sum: i64 = (1..PURCHASES).map(owner).sum();
    for room in [256u64 << 10, 512 << 10] {
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(room).in_dir(&dir));
        let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
        assert_eq!(ints_or_nums(&b), vec![PURCHASES - 1, sum], "{q}");
        assert!(round.spill_pages_written > 0, "{room}: {round:?}");
        assert!(round.bytes_held <= 2 * room + room / 4, "{room}: {round:?}");
    }
}

#[test]
fn a_left_join_s_first_side_is_priced_with_the_index_its_rows_are_found_by() {
    // Each purchase's moment met with an owner, every purchase kept, in 256 KiB: the first side is
    // read for its keys alone, so it is held with the index its rows are found by, its 16,384
    // moments (131,072 bytes) and their slots (262,144) past what the room leaves free, where the
    // 512 owners take 4,096; the round stops before it reads a page and the pipeline reads the
    // question, 278,560 bytes held. Priced without the index the sides fit, and the round holds them
    // as it meets them, 1,386,672 (2026-12-08). Moments 1 to 511 meet an owner.
    let path = owned("left-index");
    let dir = spill_dir("left-index");
    let room: u64 = 256 << 10;
    let q = "SELECT count(*), sum(o.k) FROM s.p a LEFT JOIN s.o o ON o.k = a.at";
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(room).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
    assert_eq!(ints_or_nums(&b), vec![PURCHASES, (1..512).sum()], "{q}");
    assert!(round.reads.len() > 1, "{q}: {round:?}");
    assert_eq!(round.spill_pages_read, round.spill_pages_written, "{q}: {round:?}");
    assert!(round.bytes_held < 2 * room, "{q}: {round:?}");
}

#[test]
fn a_left_join_s_key_set_and_met_rows_are_priced_with_its_sides() {
    // Each purchase's moment met with an owner, every purchase kept, in 512 KiB: the owners are
    // kept to a key set of the 16,384 moments and the rows met are held, priced with the sides, so
    // the round stops before it reads a page and the pipeline reads the question; priced with the
    // sides alone it held them as it met them, 1,386,672 bytes, past the room (2026-12-08).
    let path = owned("left-keys");
    let dir = spill_dir("left-keys");
    let room: u64 = 512 << 10;
    let q = "SELECT count(*), sum(o.k) FROM s.p a LEFT JOIN s.o o ON o.k = a.at";
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(room).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
    assert_eq!(ints_or_nums(&b), vec![PURCHASES, (1..512).sum()], "{q}");
    assert!(round.reads.len() > 1, "{q}: {round:?}");
    assert!(round.bytes_held < 2 * room, "{q}: {round:?}");
}

#[test]
fn a_run_s_rows_read_back_are_handed_on_a_chunk_held_at_a_time() {
    // The purchases met with themselves past a room of 512 KiB: the rows a run hands back are handed
    // on a chunk at a time, a chunk closed where its rows held reach four pages, so the round holds
    // its room and one chunk in hand (540,704 bytes, where a chunk closed only at four pages on the
    // spill flew at its rows held, 846,128, 2026-12-04).
    let path = owned("chunk-held");
    let dir = spill_dir("chunk-held");
    let room: u64 = 512 << 10;
    let q = "SELECT count(*), sum(b.owner) FROM s.p a JOIN s.p b ON b.id = a.at";
    let sum: i64 = (1..PURCHASES).map(owner).sum();
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(room).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
    assert_eq!(ints_or_nums(&b), vec![PURCHASES - 1, sum], "{q}");
    assert!(round.spill_pages_written > 0, "{round:?}");
    // Without `standalone` no pages are held between rounds: the round's room keeps them for its
    // later reads, counted in the most it holds, a read's own kept until it ends.
    #[cfg(feature = "standalone")]
    assert!(round.bytes_held <= room + 4 * 4096 + in_hand(3), "{q}: {round:?}");
    #[cfg(not(feature = "standalone"))]
    assert!(
        round.bytes_held <= room + 4096 * round.column_pages_held + one_chunk(&path, 27),
        "{q}: {round:?}"
    );
}

#[test]
fn a_side_read_as_it_is_met_whose_keys_pass_the_room_is_met_by_hash_in_batches() {
    // The purchases met with themselves past a room of 768 KiB: the second side, read as it is met,
    // is kept to a key set that passes the room, so the round stops and the pipeline meets the two
    // by hash, in batches within it, its room and one chunk in hand (802,848 bytes, where the key
    // set was held past it, 923,392, 2026-12-04).
    let path = owned("keys-past");
    let dir = spill_dir("keys-past");
    let room: u64 = 768 << 10;
    let q = "SELECT count(*), sum(b.owner) FROM s.p a JOIN s.p b ON b.id = a.at";
    let sum: i64 = (1..PURCHASES).map(owner).sum();
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(room).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
    assert_eq!(ints_or_nums(&b), vec![PURCHASES - 1, sum], "{q}");
    assert!(round.spill_pages_written > 0, "{round:?}");
    // Without `standalone` no pages are held between rounds: the round's room keeps them for its
    // later reads, counted in the most it holds, a read's own kept until it ends.
    #[cfg(feature = "standalone")]
    assert!(round.bytes_held <= room + 4 * 4096 + in_hand(3), "{q}: {round:?}");
    #[cfg(not(feature = "standalone"))]
    assert!(
        round.bytes_held <= room + 4096 * round.column_pages_held + one_chunk(&path, 27),
        "{q}: {round:?}"
    );
}

/// 8,000 rows keyed by 200 bytes of text each: the id in eight digits, then x.
fn long_keys(name: &str) -> PathBuf {
    let path = tmp(&format!("rounds-{name}.snail"));
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.k (id bigint NOT NULL, name text NOT NULL, \
               PRIMARY KEY (id));";
    let catalog = Catalog::parse(ddl).unwrap();
    let k = Rows {
        columns: vec![
            weather::ints(&(0..8_000).collect::<Vec<_>>()),
            Values::Text(
                (0..8_000)
                    .map(|i| Some(format!("{i:08}{}", "x".repeat(192))))
                    .collect(),
            ),
        ],
    };
    write(&path, &catalog, &[("s.k".into(), k)]).unwrap();
    path
}

#[test]
fn a_join_s_map_past_the_room_as_it_is_made_cuts_its_sides_into_batches() {
    // Sides met on keys of 200 bytes: the side hashed and its map at the estimate's 48 bytes a row
    // fit what the room leaves free; the map counted as it is made, 200 bytes and more a key, passes
    // it, and the sides go into batches. The 8,000 rows met with themselves in 2 MiB, one side
    // held whole (4,026,547 bytes held where the map grew past the room, 2026-12-03); and met
    // with the 3,000 below id 3,000 in 768 KiB, neither side held whole (1,395,923). Each row written
    // is read back once, and the round holds the room and a block's rows in hand, 292,784 bytes.
    let path = long_keys("long-keys");
    let dir = spill_dir("long-keys");
    let every = "WITH a AS (SELECT k.id, k.name FROM s.k k), b AS (SELECT u.id, u.name FROM s.k u) \
                 SELECT count(*), sum(b.id) FROM a JOIN b ON b.name = a.name";
    let below = "WITH a AS (SELECT k.id, k.name FROM s.k k), \
                 b AS (SELECT u.id, u.name FROM s.k u WHERE u.id < 3000) \
                 SELECT count(*), sum(b.id) FROM a JOIN b ON b.name = a.name";
    for (q, room, n) in [(every, 2u64 << 20, 8_000), (below, 768 << 10, 3_000)] {
        let want = vec![n, (n - 1) * n / 2];
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(room).in_dir(&dir));
        let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
        assert_eq!(ints_or_nums(&b), want, "{q}");
        assert!(round.spill_pages_written > 0, "{q}: {round:?}");
        assert_eq!(round.spill_pages_read, round.spill_pages_written, "{q}: {round:?}");
        assert!(round.bytes_held <= room + 300_000, "{q}: {round:?}");
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::default().in_dir(&dir));
        let (b, round) = snail.ask(q, None).unwrap();
        assert_eq!(ints_or_nums(&b), want, "{q}");
        assert_eq!(round.spill_pages_written, 0, "{q}: {round:?}");
    }
}

#[test]
fn a_join_of_a_side_the_room_holds_hashes_it_and_reads_the_other_a_chunk_at_a_time() {
    let path = tree("one-side");
    let dir = spill_dir("one-side");
    // A hundred nodes held column-wise, 816 bytes, against every node: the hundred's map priced
    // before it is made, 48 bytes a row, is 4,800 bytes, past the whole room, so both sides are cut
    // into batches, the fewest, two: each node 18 bytes on the spill, 36 pages a batch on these keys,
    // and the hundred a page in each, 74 pages, each written once and read back once. Nodes 5000 to
    // 5099 have 200 children.
    let q = "WITH k AS (SELECT t.id FROM s.t t WHERE t.id BETWEEN 5000 AND 5099), \
             b AS (SELECT u.parent, u.id FROM s.t u) \
             SELECT count(*) FROM k JOIN b ON b.parent = k.id";
    let room = 1024 + 2 * (N as u64) * 18 / (N as u64) * 100;
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(room).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap();
    each_read_exact(q, &round);
    assert_eq!(one(&b), 200);
    let side = held_ints(100, 1);
    assert_eq!(side, 816);
    assert!(100 * 48 > room);
    let batch = (N as u64 / 2 * 18).div_ceil(4096);
    let past = 2 * batch + 2;
    assert_eq!(past, 74);
    assert_eq!(
        (round.spill_pages_written, round.spill_pages_read),
        (past, past),
        "{q}: {round:?}"
    );
    assert!(
        round.bytes_held <= room + one_chunk(&path, 18),
        "{q}: {round:?}"
    );
}

/// The integers of an answer's one row.
fn ints_or_nums(b: &arrow::array::RecordBatch) -> Vec<i64> {
    let rows = warren_snail::read::pipeline_rows(b).unwrap();
    assert_eq!(rows.len(), 1);
    rows[0]
        .iter()
        .map(|v| match v {
            warren_snail::read::Value::Int(x) => *x,
            warren_snail::read::Value::Num(x, 0) => *x as i64,
            other => panic!("an integer: {other:?}"),
        })
        .collect()
}

#[test]
fn a_set_operation_s_image_past_the_room_is_met_in_passes_each_key_whole_in_one() {
    let path = tree("image");
    let dir = spill_dir("image");
    let room: u64 = 65_536;
    // An arm of one integer a row held column-wise, 8 bytes and a word of NULL bits every 64 rows:
    // the room holds 8,065 of its 16,383, the other 8,318 at 9 bytes are 19 pages, 19 still while
    // the read's plan takes under 2,680 bytes of the room.
    let first = (N as u64 - rows_in(room, 1)) * 9;
    assert_eq!((rows_in(room, 1), first.div_ceil(4096)), (8_065, 19));
    assert_eq!(((N as u64 - rows_in(room - 2_680, 1)) * 9).div_ceil(4096), 19);
    // The parents are 1 to 8,191 and the root's, 16,384; the nodes 1 to 16,383. Their union is 16,384
    // values, at 9 bytes each past the room; 8,191 lie in both, and 8,192 nodes are no parent.
    for (q, want) in [
        ("SELECT count(*) FROM (SELECT t.parent FROM s.t t UNION SELECT u.id FROM s.t u) x", 16_384),
        ("SELECT count(*) FROM (SELECT t.parent FROM s.t t INTERSECT SELECT u.id FROM s.t u) x", 8_191),
        ("SELECT count(*) FROM (SELECT t.id FROM s.t t EXCEPT SELECT u.parent FROM s.t u) x", 8_192),
        // Each node's id once, and a parent's twice over: as many as the less of each.
        ("SELECT count(*) FROM (SELECT t.parent FROM s.t t INTERSECT ALL SELECT u.id FROM s.t u) x", 8_191),
        // Every parent's second row is left, and the root's.
        ("SELECT count(*) FROM (SELECT t.parent FROM s.t t EXCEPT ALL SELECT u.id FROM s.t u) x", 8_192),
    ] {
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(room).in_dir(&dir));
        let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
        each_read_exact(q, &round);
        assert_eq!(one(&b), want, "{q}");
        assert!(round.spill_pages_written > 0, "{q}: {round:?}");
        // Each pass's pages are read back once; a second arm kept to the first's keys reads the
        // first's pages once more for them.
        assert!(
            round.spill_pages_read >= round.spill_pages_written
                && round.spill_pages_read <= round.spill_pages_written + 19,
            "{q}: {round:?}"
        );
        // The image's rows are one integer each: beside the room, one chunk of them in hand.
        assert!(round.bytes_held <= room + one_chunk(&path, 9), "{q}: {round:?}");
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::default().in_dir(&dir));
        let (b, round) = snail.ask(q, None).unwrap();
        assert_eq!(one(&b), want, "{q}");
        assert_eq!(round.spill_pages_written, 0, "{q}");
    }
    // A UNION ALL's arms lie one after the other. Read twice, its rows are written once and read
    // back once by each reader: the first arm's 8,065 held, the rest of its 16,383 and all the
    // second's at 9 bytes a row, 19 + 36. Read once, it is made as it is read and writes nothing.
    let q = "WITH x AS (SELECT t.id FROM s.t t UNION ALL SELECT u.id FROM s.t u) \
             SELECT a.c + b.c FROM (SELECT count(x.id) AS c FROM x) a, (SELECT count(x.id) AS c FROM x) b";
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(room).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap();
    each_read_exact(q, &round);
    assert_eq!(one(&b), 4 * N, "{q}");
    let pages = first.div_ceil(4096) + (N as u64 * 9).div_ceil(4096);
    assert_eq!(pages, 55);
    assert_eq!(
        (round.spill_pages_written, round.spill_pages_read),
        (pages, 2 * pages),
        "{q}: {round:?}"
    );
    assert!(
        round.bytes_held <= room + one_chunk(&path, 9),
        "{q}: {round:?}"
    );
    let q = "SELECT count(x.id) FROM (SELECT t.id FROM s.t t UNION ALL SELECT u.id FROM s.t u) x";
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(room).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap();
    each_read_exact(q, &round);
    assert_eq!(one(&b), 2 * N, "{q}");
    assert_eq!(
        (round.spill_pages_written, round.spill_pages_read),
        (0, 0),
        "{q}: {round:?}"
    );
    assert!(
        round.bytes_held <= room + one_chunk(&path, 9),
        "{q}: {round:?}"
    );
}

#[test]
fn a_sort_past_the_room_writes_the_rows_that_sort_last_and_hands_on_each_pass_in_order() {
    let path = tree("sort");
    let dir = spill_dir("sort");
    let room: u64 = 32 << 10;
    let ints_of = |q: &str| {
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(room).in_dir(&dir));
        let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
        weather::exact(q, &round);
        assert_eq!(
            round.spill_pages_read, round.spill_pages_written,
            "{q}: {round:?}"
        );
        // Beside the room, the greater of what comes in and what a merge hands on: a block's rows as
        // the read hands them on, the table's largest block of 1,022 rows of two values in hand (the
        // id and the value it is sorted by); or a page for each of the 8 runs a merge takes at most,
        // and the chunk it hands on, rows of one integer until their 9 bytes each pass four pages,
        // 1,821, each as the sort holds it, 32 bytes beside it, its key's 9 bytes and their length's
        // 1, and the row's 9.
        let merge = 8 * 4096 + 1_821 * (32 + 1 + 9 + 9);
        assert!(
            round.bytes_held <= room + one_chunk(&path, 18).max(merge),
            "{q}: {round:?}"
        );
        (ints(&b), round)
    };
    // Every node, last first: a row held to be sorted is 32 bytes beside it, its key's 9 bytes and
    // their length's 1, and the row's 9, so a run is 618 rows in the room less the read's plan, a
    // block read's 40 bytes for each of the table's 31 blocks.
    let (got, round) = ints_of("SELECT x.id FROM (SELECT t.id FROM s.t t ORDER BY t.id DESC) x");
    let want: Vec<Vec<i64>> = (1..=N).rev().map(|i| vec![i]).collect();
    assert_eq!(got, want);
    assert!(round.spill_pages_written > 0, "{round:?}");
    // Its OFFSET and LIMIT across the passes; and its ties: two rows a parent.
    let (got, _) = ints_of("SELECT t.id FROM s.t t ORDER BY t.id DESC OFFSET 8000 LIMIT 3");
    assert_eq!(got, [[N - 8000], [N - 8001], [N - 8002]]);
    let (got, _) =
        ints_of("SELECT t.parent FROM s.t t ORDER BY t.parent FETCH FIRST 3 ROWS WITH TIES");
    assert_eq!(got, [[1], [1], [2], [2]]);
    // Sorted in a step, read back in that order by the one after it: by columns no order leads with,
    // as the key read backward under the LIMIT is read along it, as 18.6 reads it.
    let q =
        "SELECT x.id FROM (SELECT t.parent, t.id FROM s.t t ORDER BY t.id DESC, t.parent DESC) x \
         LIMIT 2";
    let (got, round) = ints_of(q);
    // The greatest ids sort first.
    assert_eq!(got, [[16_383], [16_382]]);
    // A row held to be sorted by two values is 32 bytes beside it, its key's 18 bytes and their
    // length's 1, and the row's 18: 69 bytes, 456 rows a run in the room less the plan's 1,240 bytes
    // (456 for any plan from 1,236 bytes to 1,304), each run 8,208 bytes, 3 pages. 35 runs, the last
    // 423 rows held. A merge takes 8 runs at most in this room, the first only as many as leave
    // merges of 8 to bring them to 8: 7 runs, 3,192 rows of 18 bytes, 15 pages; then 3 of 8, 3,648
    // rows, 17 pages each: 35, 29, 22, 15, 8. The last merge's rows are handed to the step that reads
    // them as they come, none written in its place: 105 + 15 + 51.
    let per_run = |plan: u64| (room - plan) / 69;
    assert_eq!((per_run(1_236), per_run(1_240), per_run(1_304)), (456, 456, 456));
    let per_run = per_run(1_240);
    let (runs, left) = (N as u64 / per_run, N as u64 % per_run);
    let first = (runs - 2) % 7 + 2;
    assert_eq!((runs, left, first, (runs - first + 1 - 8) / 7), (35, 423, 7, 3));
    let pages = |rows: u64| (rows * 18).div_ceil(4096);
    assert_eq!(
        (pages(per_run), pages(first * per_run), pages(8 * per_run)),
        (3, 15, 17)
    );
    assert_eq!(
        round.spill_pages_written,
        runs * pages(per_run) + pages(first * per_run) + 3 * pages(8 * per_run),
        "{q}: {round:?}"
    );
    // Rows that tie across 9 runs, in the order they came: the root, then the children of nodes
    // 4,096 to 8,191, then the rest.
    let (got, _) =
        ints_of("SELECT x.id FROM (SELECT t.id FROM s.t t ORDER BY t.parent / 4096 DESC) x");
    let want: Vec<Vec<i64>> = std::iter::once(1)
        .chain(8_192..=N)
        .chain(2..8_192)
        .map(|i| vec![i])
        .collect();
    assert_eq!(got, want);
}

#[test]
fn a_grouping_and_a_distinct_past_the_room_write_the_rows_of_groups_none_has_come_for() {
    let path = tree("groups");
    let dir = spill_dir("groups");
    let room: u64 = 32 << 10;
    // Every node its own group; two rows a parent; the parents, 8,191 and the root's.
    for (q, want) in [
        (
            "SELECT count(*), sum(x.n) FROM (SELECT t.id, count(*) AS n FROM s.t t GROUP BY t.id) x",
            vec![N, N],
        ),
        (
            "SELECT count(*), sum(x.n) FROM (SELECT t.parent, count(*) AS n FROM s.t t GROUP BY t.parent) x",
            vec![8_192, N],
        ),
        (
            "SELECT count(*), sum(x.parent) FROM (SELECT DISTINCT t.parent FROM s.t t) x",
            vec![8_192, 8_191 * 8_192 / 2 + ROOT_PARENT],
        ),
    ] {
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(room).in_dir(&dir));
        let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
        each_read_exact(q, &round);
        assert_eq!(ints_or_nums(&b), want, "{q}");
        assert!(round.spill_pages_written > 0, "{q}: {round:?}");
        assert_eq!(round.spill_pages_read, round.spill_pages_written, "{q}: {round:?}");
        // Beside the room, a page for each part being filled, 8 at most, and one chunk of a part
        // read back in hand: rows of the table's two columns, the one the step groups by 9 bytes on
        // the spill and the other, unread, a NULL's 1, so 1,639 rows pass four pages, each in hand
        // its vector and two values.
        assert!(
            round.bytes_held <= room + 16_384u64.div_ceil(10) * in_hand(2) + 8 * 4096,
            "{q}: {round:?}"
        );
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::default().in_dir(&dir));
        let (b, round) = snail.ask(q, None).unwrap();
        assert_eq!(ints_or_nums(&b), want, "{q}");
        assert_eq!(round.spill_pages_written, 0, "{q}");
    }
}

#[test]
fn windows_over_groups_past_the_room_hold_the_groups_rows_as_a_window_over_rows_holds_its_rows() {
    let path = tree("windowed");
    let dir = spill_dir("windowed");
    // Every node its own group, partitioned by its id modulo 64: each group's window the count of
    // its partition, and its rank there from the greatest id.
    let groups = "SELECT count(*), sum(x.n) FROM (SELECT t.id, count(*) AS n FROM s.t t GROUP BY t.id) x";
    let windowed = "SELECT count(*), sum(x.w), max(x.r) FROM (SELECT t.id, \
                    sum(count(*)) OVER (PARTITION BY t.id % 64) AS w, \
                    rank() OVER (PARTITION BY t.id % 64 ORDER BY t.id DESC) AS r \
                    FROM s.t t GROUP BY t.id) x";
    let part = |k: i64| (1..=N).filter(|i| i % 64 == k).count() as i64;
    let want = vec![N, (0..64).map(|k| part(k) * part(k)).sum(), part(1)];
    let asked = |q: &str, sizes: Sizes| {
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(sizes);
        snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"))
    };
    // In a larger room the groups let their own rows go as the windows' are written: each partition
    // whole all the same.
    for room in [32u64 << 10, 128 << 10] {
        let (_, alone) = asked(groups, Sizes::of(room).in_dir(&dir));
        let (b, round) = asked(windowed, Sizes::of(room).in_dir(&dir));
        each_read_exact(windowed, &round);
        assert_eq!(ints_or_nums(&b), want, "{windowed} in {room}");
        // The groups' rows past the room are written for the windows, beside what the groups write.
        assert!(
            round.spill_pages_written > alone.spill_pages_written,
            "{windowed}: {round:?}, the groups alone {alone:?}"
        );
        assert_eq!(round.spill_pages_read, round.spill_pages_written, "{windowed}: {round:?}");
        // Beside what the groups alone hold, the room the windows' rows take, and one chunk in hand:
        // the part written read back a chunk at a time.
        assert!(
            round.bytes_held <= alone.bytes_held + room + one_chunk(&path, 18),
            "{windowed}: {round:?}, the groups alone {alone:?}"
        );
    }
    let (b, round) = asked(windowed, Sizes::default().in_dir(&dir));
    assert_eq!(ints_or_nums(&b), want, "{windowed}");
    assert_eq!(round.spill_pages_written, 0, "{windowed}");
}

#[test]
fn a_window_s_one_partition_past_the_room_is_read_from_a_tape_not_held_whole() {
    let path = tree("taped");
    let dir = spill_dir("taped");
    // Every node in one partition: ranked from the greatest id, the ids of the three before it to
    // the two after it summed, the id five before it, and numbered among the nodes of its id
    // modulo 3.
    let over = "SELECT count(*), sum(x.r), sum(x.s), sum(x.l), sum(x.m) FROM (SELECT t.id, \
                rank() OVER (ORDER BY t.id DESC) AS r, \
                row_number() OVER (PARTITION BY t.id % 3 ORDER BY t.id) AS m, \
                sum(t.id) OVER (ORDER BY t.id ROWS BETWEEN 3 PRECEDING AND 2 FOLLOWING) AS s, \
                lag(t.id, 5) OVER (ORDER BY t.id) AS l FROM s.t t) x";
    let framed: i64 = (1..=N)
        .map(|i| ((i - 3).max(1)..=(i + 2).min(N)).sum::<i64>())
        .sum();
    let third = N / 3;
    let over_want = vec![
        N,
        N * (N + 1) / 2,
        framed,
        (N - 5) * (N - 4) / 2,
        3 * third * (third + 1) / 2,
    ];
    // The same over the groups, one a node.
    let groups = "SELECT count(*), sum(x.r) FROM (SELECT t.id, \
                  rank() OVER (ORDER BY count(*), t.id) AS r FROM s.t t GROUP BY t.id) x";
    let groups_want = vec![N, N * (N + 1) / 2];
    let room: u64 = 64 << 10;
    for (q, want) in [(over, &over_want), (groups, &groups_want)] {
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(room).in_dir(&dir));
        let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
        assert_eq!(&ints_or_nums(&b), want, "{q}");
        assert!(round.spill_pages_written > 0, "{q}: {round:?}");
        // 2,688,860 bytes held whole at crate 81a9a65 (2026-12-03); 1,187,480 at crate 83d7b6e
        // (2026-12-04), each piece read back held as its rows, three at once as the next was read.
        // Held as the spill wrote them, two at most, a chunk's bytes and a page each: 249,128 over
        // the rows and 347,427 over the groups (the release CLI), what the step hands on a chunk at
        // a time beside them, as a sort of the same rows holds 217,904.
        assert!(round.bytes_held < 400_000, "{q}: {round:?}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::default().in_dir(&dir));
        let (b, round) = snail.ask(q, None).unwrap();
        assert_eq!(&ints_or_nums(&b), want, "{q}");
        assert_eq!(round.spill_pages_written, 0, "{q}");
    }
}

#[test]
fn a_window_s_partition_in_a_part_or_under_a_limit_past_the_room_is_read_from_a_tape() {
    let path = tree("taped-parts");
    let dir = spill_dir("taped-parts");
    // Two partitions, the ids to 100 and the rest: in a room of 1 MiB every row is held packed in
    // one pass, the rows in hand of the greater pass what the room leaves free. At crate 83d7b6e
    // (2026-12-04) handed whole: 2,939,884 bytes held, nothing written; on a tape, 767,302 and 617
    // pages written. The pass is handed as it holds its rows, column-wise, each row made as it is
    // read: 767,302, nothing written.
    let parts = "SELECT count(*), sum(x.r) FROM (SELECT t.id, \
                 rank() OVER (PARTITION BY t.id > 100 ORDER BY t.id DESC) AS r FROM s.t t) x";
    let big = N - 100;
    let parts_want = vec![N, 100 * 101 / 2 + big * (big + 1) / 2];
    // The same over the groups, each id a group: its partitions in parts and on a tape, 870 pages
    // written and 1,114,071 bytes held, the groups' own values beside the room (2026-12-04); handed
    // whole, past twice the room.
    let groups = "SELECT count(*), sum(x.r) FROM (SELECT t.id, rank() OVER (PARTITION BY t.id > 100 \
                  ORDER BY count(*), t.id DESC) AS r FROM s.t t GROUP BY t.id) x";
    // Under a LIMIT, along the windows' order, every row in one partition, in 64 KiB: at crate
    // 83d7b6e the tape's rows held whole, 2,764,880 bytes; sorted and made over tapes, 208,452, the
    // table's block read and the rows handed on a chunk at a time beside the tapes' pieces.
    let limit = "SELECT t.id, rank() OVER (ORDER BY t.id DESC) AS r FROM s.t t ORDER BY t.id DESC LIMIT 3";
    let limit_want = vec![N, 1, N - 1, 2, N - 2, 3];
    let kept = "SELECT t.id, rank() OVER (ORDER BY t.id DESC) AS r FROM s.t t WHERE t.parent > 2 \
                ORDER BY t.id DESC LIMIT 3";
    for (q, want, room, most) in [
        (parts, &parts_want, 1u64 << 20, 1u64 << 20),
        (groups, &parts_want, 1 << 20, (1 << 20) + (1 << 17)),
        (limit, &limit_want, 64 << 10, 400_000),
        (kept, &limit_want, 64 << 10, 400_000),
    ] {
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(room).in_dir(&dir));
        let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
        let got: Vec<i64> = match q == parts || q == groups {
            true => ints_or_nums(&b),
            false => ints(&b).concat(),
        };
        assert_eq!(&got, want, "{q}");
        assert_eq!(round.spill_pages_written > 0, q != parts, "{q}: {round:?}");
        assert!(round.bytes_held < most, "{q}: {round:?}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    }
}

#[test]
fn a_pass_s_window_values_are_made_a_row_at_a_time_those_held_counted_in_the_room() {
    let path = tree("made-values");
    let dir = spill_dir("made-values");
    // In 1 MiB the two partitions, the ids to 100 and the rest, are one pass held packed and handed
    // as it holds them (C141). One window: each row's value made as the row is handed on, none held
    // beside the rows, the most held the rows' alone, 767,302. Two windows: the first's values held
    // column-wise a partition at a time, 16,283 of the greater, counted in the room, the second's
    // made as the rows are handed on: 794,456 while the derived table above them was made whole, the
    // values in the room and pages kept for later reads let go for them (2026-12-04; 18.6's answers
    // `k7/w1.probe`); 767,302 once it is made as it is read (C12), as with one window. Four windows of
    // four orders, the three earlier windows' values held for the whole pass, counted: 991,531, where
    // uncounted the most held is the rows' alone, 767,302.
    let one = "SELECT count(*), sum(x.r) FROM (SELECT t.id, \
               rank() OVER (PARTITION BY t.id > 100 ORDER BY t.id DESC) AS r FROM s.t t) x";
    let two = "SELECT count(*), sum(x.r), sum(x.m), sum(x.r * x.m) FROM (SELECT t.id, \
               rank() OVER (PARTITION BY t.id > 100 ORDER BY t.id DESC) AS r, \
               row_number() OVER (PARTITION BY t.id > 100 ORDER BY t.id) AS m FROM s.t t) x";
    let big = N - 100;
    let ranks = 100 * 101 / 2 + big * (big + 1) / 2;
    // In a partition of k rows a row's rank from the greatest is k + 1 less its number.
    let products = 100 * 101 * 102 / 6 + big * (big + 1) * (big + 2) / 6;
    assert_eq!((ranks, products), (132_581_236, 719_667_901_370));
    let room: u64 = 1 << 20;
    let four = "SELECT count(*), sum(x.r), sum(x.s), sum(x.l), sum(x.m) FROM (SELECT t.id, \
                rank() OVER (ORDER BY t.id DESC) AS r, \
                row_number() OVER (PARTITION BY t.id % 3 ORDER BY t.id) AS m, \
                sum(t.id) OVER (ORDER BY t.id ROWS BETWEEN 3 PRECEDING AND 2 FOLLOWING) AS s, \
                lag(t.id, 5) OVER (ORDER BY t.id) AS l FROM s.t t) x";
    let framed: i64 = (1..=N)
        .map(|i| ((i - 3).max(1)..=(i + 2).min(N)).sum::<i64>())
        .sum();
    let third = N / 3;
    let four_want = vec![
        N,
        N * (N + 1) / 2,
        framed,
        (N - 5) * (N - 4) / 2,
        3 * third * (third + 1) / 2,
    ];
    let mut held = Vec::new();
    for (q, want) in [
        (one, vec![N, ranks]),
        (two, vec![N, ranks, ranks, products]),
        (four, four_want),
    ] {
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(room).in_dir(&dir));
        let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
        assert_eq!(ints_or_nums(&b), want, "{q}");
        assert_eq!(round.spill_pages_written, 0, "{q}: {round:?}");
        // Without `standalone` the room keeps the table's pages for later reads beside the rows.
        #[cfg(feature = "standalone")]
        assert!(round.bytes_held < room, "{q}: {round:?}");
        #[cfg(not(feature = "standalone"))]
        assert!(round.bytes_held <= room, "{q}: {round:?}");
        held.push(round.bytes_held);
    }
    #[cfg(feature = "standalone")]
    assert!(held[2] > held[0], "{held:?}");
}

#[test]
fn a_partition_a_strand_gives_past_the_room_is_read_from_a_tape_not_held_whole() {
    // The purchases of two owners, 8,192 each, read along `p_owner` a partition at a time past a
    // room of 64 KiB: an owner's purchases go to a tape as they come once they pass it, and the
    // windows are made over the tape, read along it as they came, not sorted again. Held whole, each
    // owner held 2,295,000 bytes (2026-12-04).
    let path = tmp("rounds-two-owners.snail");
    let dir = spill_dir("two-owners");
    let catalog = Catalog::parse(P_DDL).unwrap();
    let table = catalog.table("s.p").unwrap();
    let rows: Vec<(i64, i64, i64)> = (0..PURCHASES).map(|i| (i, i % 2, PURCHASES - i)).collect();
    let columns = table
        .columns
        .iter()
        .enumerate()
        .map(|(c, col)| {
            let mut v = Values::new(col.ty);
            for r in &rows {
                let x = [r.0, r.1, r.2][c];
                push_datum(&mut v, &warren_snail::composed::scalar_in(col.ty, &x.to_string()).unwrap());
            }
            v
        })
        .collect();
    write(&path, &catalog, &[("s.p".into(), Rows { columns })]).unwrap();
    let room: u64 = 64 << 10;
    let counted = "SELECT p.id, count(*) OVER (PARTITION BY p.owner) FROM s.p p";
    let placed = "SELECT p.id, row_number() OVER (PARTITION BY p.owner ORDER BY p.at) FROM s.p p";
    let half = PURCHASES / 2;
    let want_counted: Vec<Vec<i64>> = (0..PURCHASES).map(|i| vec![i, half]).collect();
    for (q, want, past, named) in [
        (counted, want_counted, 0, 2),
        // Each purchase a peer group of its own, where each begins found as the window reads along
        // the tape: none held beside (65,536 bytes while each was held, 8 bytes each).
        (placed, places(&rows), 0, 3),
    ] {
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(room).in_dir(&dir));
        let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
        assert_eq!(round.order, "p_owner", "{q}");
        let mut got = ints(&b);
        got.sort();
        assert_eq!(got, want, "{q}");
        // Each owner's purchases written once, the integers it names of 9 bytes each, then once
        // more with the window's value beside them: nothing sorted. Counted, `id` and `owner`, 180
        // pages (252 while it read `at` too, until K11); placed, the three, 252.
        let width = 9 * named;
        let written =
            2 * ((half as u64 * width).div_ceil(4096) + (half as u64 * (width + 9)).div_ceil(4096));
        let want_written = if named == 2 { 180 } else { 252 };
        assert_eq!(
            (written, round.spill_pages_written),
            (want_written, want_written),
            "{q}: {round:?}"
        );
        // Its room, a chunk in hand and what the windows hold beside the tape.
        assert!(round.bytes_held <= room + 4 * 4096 + in_hand(3) + past, "{q}: {round:?}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    }
}

#[test]
fn a_table_crossed_with_a_set_under_a_limit_reads_no_further_than_its_rows() {
    let path = purchases("crossed");
    let dir = spill_dir("crossed");
    // The table read first, a block at a time, each purchase met with the set: the first purchase
    // with the set's first five, and nothing read past them, as 18.6's Limit stops its nested loop
    // at its fifth pair (34.5 s, 759,735 pages written and every block read, 2026-12-03): the set
    // alone written past the room, once, and read back once (10,000 integers, 9 bytes each, at
    // most 22 pages), one block of the purchases read, its two column pages.
    let q = "SELECT p.id, s FROM s.p p, generate_series(1, 10000) s LIMIT 5";
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(64 << 10).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
    assert_eq!(ints(&b), (1..=5).map(|s| vec![0, s]).collect::<Vec<_>>(), "{q}");
    assert_eq!(round.spill_pages_read, round.spill_pages_written, "{q}: {round:?}");
    assert!(round.spill_pages_written <= (10_000u64 * 9).div_ceil(4096), "{q}: {round:?}");
    assert_eq!((round.blocks_read, round.column_pages_read), (1, 2), "{q}: {round:?}");
}

#[test]
fn a_join_of_tables_whose_counts_may_not_fit_the_room_is_met_as_rows_in_it() {
    let path = owned("c1");
    let dir = spill_dir("c1");
    // The first side read is held: all 16,384 purchases, at 9 bytes the id.
    let q = "SELECT sum(a.id) FROM s.p a JOIN s.p b ON b.id = a.id";
    let want = PURCHASES * (PURCHASES - 1) / 2;
    // With room for it, one round of the question path, no read of its own.
    let mut snail = Snail::open(&path).unwrap();
    let (b, round) = snail.ask(q, None).unwrap();
    assert_eq!(one(&b), want);
    assert!(round.reads.is_empty(), "{round:?}");
    assert_eq!(round.spill_pages_written, 0);
    // In 32 KiB the side C1 would hold whole does not fit: both sides are met along the order they
    // arrive in, a block of each held, in the question's own round, each read once, nothing written,
    // and never a side's 16,384 ids at 9 bytes held. The second side's pages are the first's, held.
    let room = 32 << 10;
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(room).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap();
    assert_eq!(one(&b), want);
    assert_eq!(round.order, "p_pkey+p_pkey", "{round:?}");
    assert!(round.reads.is_empty(), "{round:?}");
    assert_eq!(round.spill_pages_written, 0, "{round:?}");
    assert_eq!(
        round.column_pages_read + round.column_pages_held,
        round.column_pages_predicted,
        "{round:?}"
    );
    assert!(round.bytes_held <= room, "{round:?}");
    assert!(round.bytes_held < PURCHASES as u64 * 9, "{round:?}");
}

/// Purchases, beside a table of their 512 owners.
fn owned(name: &str) -> PathBuf {
    let path = tmp(&format!("rounds-{name}.snail"));
    let ddl = format!("{P_DDL} CREATE TABLE s.o (k bigint NOT NULL, PRIMARY KEY (k));");
    let catalog = Catalog::parse(&ddl).unwrap();
    let column = |table: &str, c: usize, values: &mut dyn Iterator<Item = i64>| {
        let col = &catalog.table(table).unwrap().columns[c];
        let mut v = Values::new(col.ty);
        for x in values {
            push_datum(
                &mut v,
                &warren_snail::composed::scalar_in(col.ty, &x.to_string()).unwrap(),
            );
        }
        v
    };
    let p = Rows {
        columns: vec![
            column("s.p", 0, &mut (0..PURCHASES)),
            column("s.p", 1, &mut (0..PURCHASES).map(owner)),
            column("s.p", 2, &mut (0..PURCHASES).map(|i| PURCHASES - i)),
        ],
    };
    let o = Rows {
        columns: vec![column("s.o", 0, &mut (0..512))],
    };
    write(&path, &catalog, &[("s.p".into(), p), ("s.o".into(), o)]).unwrap();
    path
}

const OWNERS: &str = "s.o o";

#[test]
fn a_subquery_s_kept_table_past_the_room_is_read_back_in_the_order_of_its_keys_hashes() {
    let path = owned("kept");
    let dir = spill_dir("kept");
    // Each owner's 32 purchases, kept to the 512 owners: all 16,384, each held by its key's hash as
    // the spill writes it, the column named 9 bytes and two unread NULLs 1 each, beside the 40 bytes
    // that find it: 835,584 bytes, past a room of 64 KiB.
    let room: u64 = 64 << 10;
    // A subquery is read while the chunk of rows that asks is handed on: the owners' 512, in hand one
    // value each.
    let asking = 512 * in_hand(1);
    // The kept table's rows read back a chunk at a time: the column named 9 bytes on the spill and
    // the two unread NULLs 1 each, 1,490 rows in four pages, in hand three values each. Its pass holds
    // a chunk at least, past the room where the room is full; and the page each of its parts is
    // filling, 8 at least.
    let most = room + 4 * 4096 + asking + 1_490 * in_hand(3) + 8 * 4096;
    for (q, want) in [
        (
            format!("SELECT sum((SELECT count(*) FROM s.p p WHERE p.owner = o.k)) FROM {OWNERS}"),
            PURCHASES,
        ),
        (
            format!(
                "SELECT count(*) FROM {OWNERS} WHERE EXISTS (SELECT 1 FROM s.p p WHERE p.owner = o.k + 256)"
            ),
            256,
        ),
        // Each owner's answer is its 32 rows: past the room they are written, and read back for the
        // row that asks.
        (
            format!(
                "SELECT count(*) FROM {OWNERS} WHERE o.k IN (SELECT p.owner FROM s.p p WHERE p.owner = o.k)"
            ),
            512,
        ),
    ] {
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(room).in_dir(&dir));
        let (b, round) = snail.ask(&q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
        each_read_exact(&q, &round);
        assert_eq!(one(&b), want, "{q}");
        assert!(round.spill_pages_written > 0, "{q}: {round:?}");
        assert!(round.bytes_held <= most, "{q}: {round:?}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        // With room for it all, nothing is written.
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::default().in_dir(&dir));
        let (b, round) = snail.ask(&q, None).unwrap();
        assert_eq!(one(&b), want, "{q}");
        assert_eq!(round.spill_pages_written, 0, "{q}");
    }
    // A LATERAL's table past the room is read a chunk at a time by each row before it.
    // The first 16 owners' 512 purchases, at 9 bytes the column named, past a room of 4 KiB.
    let q = "SELECT sum(d.n) FROM (SELECT o.k FROM s.o o WHERE o.k < 16) o, \
             LATERAL (SELECT count(*) AS n FROM s.p p WHERE p.owner = o.k) d";
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(4096).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap();
    each_read_exact(q, &round);
    assert_eq!(one(&b), 512, "{q}");
    assert!(
        round.spill_pages_read > round.spill_pages_written,
        "{q}: {round:?}"
    );
    // Beside the room, a chunk of the table in hand and the 16 owners asking, in hand one value each.
    assert!(
        round.bytes_held <= 4096 + one_chunk(&path, 27) + 16 * in_hand(1),
        "{q}: {round:?}"
    );
    // An uncorrelated IN's rows past the room, their keys fitting no room, are read by each row.
    let q = "SELECT count(*) FROM s.p p WHERE p.id < 4 AND p.id IN (SELECT q.owner FROM s.p q)";
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(4096).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap();
    each_read_exact(q, &round);
    // Ids 0 to 3 are each some purchase's owner: 7,919 is prime to 512.
    assert_eq!(one(&b), 4, "{q}");
    // Beside the room, a chunk of the IN's rows read back, its one column 9 bytes on the spill, 1,821
    // rows in four pages, in hand one value each; and the 4 rows asking, in hand three values each.
    assert!(
        round.bytes_held <= 4096 + 1_821 * in_hand(1) + 4 * in_hand(3),
        "{q}: {round:?}"
    );
}

/// Each purchase, as (id, owner, moment), by the owners and moments it reads in.
fn all_purchases() -> Vec<(i64, i64, i64)> {
    (0..PURCHASES)
        .map(|i| (i, owner(i), PURCHASES - i))
        .collect()
}

#[test]
fn an_order_by_a_strand_gives_is_read_along_it_where_its_price_is_fewest() {
    let path = purchases("order-by");
    let dir = spill_dir("order-by");
    // Sorted as the strand leads, its first four rows.
    let mut rows = all_purchases();
    rows.sort_by_key(|&(_, o, at)| (o, at));
    let want: Vec<Vec<i64>> = rows[..4].iter().map(|&(id, _, _)| vec![id]).collect();
    let q = "SELECT p.id FROM s.p p ORDER BY p.owner, p.at LIMIT 4";
    // Past a room of 64 KiB the sort would spill 184 pages: the strand's 192 against the table's
    // own 192 with them. Nothing is written; at 128 MB the table's own order is read and sorted.
    for (room, order) in [(64u64 << 10, "p_owner"), (128 << 20, "p_pkey")] {
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(room).in_dir(&dir));
        let (b, round) = snail.ask(q, None).unwrap();
        weather::exact(q, &round);
        assert_eq!(ints(&b), want, "{room}");
        assert_eq!(round.order, order, "{room}");
        assert_eq!(
            (round.spill_pages_written, round.spill_pages_read),
            (0, 0),
            "{round:?}"
        );
    }
    // A step's ORDER BY, read along the strand under its reader's cut: the cut is the step's, its
    // strand read only as far as the cut, and none written. Made whole, three integers a row held
    // column-wise, 8 bytes each and a word of NULL bits a column every 64 rows, the room would hold
    // 2,688 and write the other 13,696 at 27 bytes, 91 pages.
    let q =
        "SELECT y.id FROM (SELECT p.owner, p.at, p.id FROM s.p p ORDER BY p.owner, p.at) y LIMIT 4";
    let room: u64 = 64 << 10;
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(room).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap();
    weather::exact(q, &round);
    assert_eq!(ints(&b), want, "{q}");
    assert_eq!(round.reads[0].order, "p_owner", "{q}: {round:?}");
    let pages = ((PURCHASES as u64 - rows_in(room, 3)) * 27).div_ceil(4096);
    assert_eq!((rows_in(room, 3), pages), (2_688, 91));
    assert_eq!(
        (round.spill_pages_written, round.spill_pages_read),
        (0, 0),
        "{q}: {round:?}"
    );
    // A DESC under a LIMIT is the strand read backward, its last blocks first (C5's strand read
    // backward, as 18.6's Index Only Scan Backward using p_owner).
    let q = "SELECT p.id FROM s.p p ORDER BY p.owner DESC, p.at DESC LIMIT 2";
    let mut last = all_purchases();
    last.sort_by_key(|&(_, o, at)| std::cmp::Reverse((o, at)));
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(room).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap();
    assert_eq!(ints(&b), [[last[0].0], [last[1].0]], "{q}");
    assert_eq!(round.order, "p_owner", "{q}");
    // Nor a name an item takes as its alias, read as that item.
    let q = "SELECT p.id AS at, p.at AS id FROM s.p p ORDER BY id LIMIT 1";
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(room).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap();
    assert_eq!(ints(&b), [[PURCHASES - 1, 1]], "{q}");
    assert_eq!(round.order, "p_pkey", "{q}");
}

#[test]
fn a_step_ordered_under_its_reader_s_cut_reads_only_as_far_as_the_cut() {
    let path = purchases("step-cut");
    let dir = spill_dir("step-cut");
    // A step read once, a derived table or a WITH, ordering its rows under its reader's LIMIT 4,
    // reads as the step asked with that LIMIT: along the strand, its first pages; else its sort
    // keeping the first four.
    let along = "SELECT p.owner, p.at, p.id FROM s.p p ORDER BY p.owner, p.at";
    let sorted = "SELECT p.owner, p.at, p.id FROM s.p p ORDER BY p.at";
    for (step, room) in [
        (along, 64u64 << 10),
        (along, 128 << 20),
        (sorted, 64 << 10),
        (sorted, 128 << 20),
    ] {
        let alone = format!("{step} LIMIT 4");
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(room).in_dir(&dir));
        let (b, want) = snail.ask(&alone, None).unwrap();
        let ids: Vec<Vec<i64>> = ints(&b).into_iter().map(|r| vec![r[2]]).collect();
        for q in [
            format!("SELECT y.id FROM ({step}) y LIMIT 4"),
            format!("WITH y AS ({step}) SELECT y.id FROM y LIMIT 4"),
        ] {
            let mut snail = Snail::open(&path).unwrap();
            snail.size_rounds(Sizes::of(room).in_dir(&dir));
            let (b, round) = snail.ask(&q, None).unwrap();
            weather::exact(&q, &round);
            assert_eq!(ints(&b), ids, "{q}");
            assert_eq!(
                (
                    round.column_pages_read,
                    round.spill_pages_written,
                    round.spill_pages_read
                ),
                (
                    want.column_pages_read,
                    want.spill_pages_written,
                    want.spill_pages_read
                ),
                "{q}: {round:?}"
            );
            // Along the strand past the sort's room, its first six pages of the 192.
            if step == along && room == 64 << 10 {
                assert_eq!(round.column_pages_read, 6, "{q}");
            }
        }
    }
}

#[test]
fn a_step_s_own_cut_under_its_reader_s_cut_reads_only_as_far_as_the_rows_its_reader_keeps() {
    let path = purchases("cut-in-cut");
    let dir = spill_dir("cut-in-cut");
    let along = "SELECT p.owner, p.at, p.id FROM s.p p ORDER BY p.owner, p.at";
    // A step's own cut under its reader's, a derived table or a WITH, reads as the step asked with
    // the rows its reader keeps: past both OFFSETs, as many as the smaller LIMIT leaves. Along the
    // strand at 64 KiB, the plain question's six pages, where the step's own 3,000 rows read 36.
    for (own, reader, kept) in [
        ("LIMIT 3000", "LIMIT 4", "LIMIT 4"),
        ("LIMIT 3000 OFFSET 2", "LIMIT 4 OFFSET 3", "LIMIT 4 OFFSET 5"),
        ("LIMIT 5 OFFSET 2", "LIMIT 4 OFFSET 3", "LIMIT 2 OFFSET 5"),
    ] {
        let alone = format!("{along} {kept}");
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(64 << 10).in_dir(&dir));
        let (b, want) = snail.ask(&alone, None).unwrap();
        let ids: Vec<Vec<i64>> = ints(&b).into_iter().map(|r| vec![r[2]]).collect();
        assert_eq!(want.column_pages_read, 6, "{alone}");
        for q in [
            format!("SELECT y.id FROM ({along} {own}) y {reader}"),
            format!("WITH y AS ({along} {own}) SELECT y.id FROM y {reader}"),
        ] {
            let mut snail = Snail::open(&path).unwrap();
            snail.size_rounds(Sizes::of(64 << 10).in_dir(&dir));
            let (b, round) = snail.ask(&q, None).unwrap();
            weather::exact(&q, &round);
            assert_eq!(ints(&b), ids, "{q}");
            assert_eq!(
                (
                    round.column_pages_read,
                    round.spill_pages_written,
                    round.spill_pages_read
                ),
                (want.column_pages_read, 0, 0),
                "{q}: {round:?}"
            );
        }
    }
    // Under a WHERE its reader's cut stays its reader's, and stops the step a row at a time, as
    // 18.6's Subquery Scan pulls each row through its Filter from the Limit beneath: the rows it
    // hands lie in the strand's first block, its six pages, the plain question's, where the step
    // read as far as its own 3,000 rows, 36 (C230); under an OFFSET alone, the whole strand, 192.
    for (own, reader, ids) in [
        ("LIMIT 3000", "WHERE y.id % 2 = 0 LIMIT 4", [15872, 15360, 14848, 14336]),
        ("LIMIT 3000 OFFSET 5", "WHERE y.id % 2 = 0 LIMIT 4 OFFSET 1", [12800, 12288, 11776, 11264]),
        ("LIMIT 3000", "WHERE y.id % 3 = 0 LIMIT 4", [15360, 13824, 12288, 10752]),
        ("FETCH FIRST 3000 ROWS ONLY", "WHERE y.id % 2 = 0 LIMIT 4", [15872, 15360, 14848, 14336]),
        ("OFFSET 5", "WHERE y.id % 2 = 0 LIMIT 4", [13312, 12800, 12288, 11776]),
    ] {
        let q = format!("SELECT y.id FROM ({along} {own}) y {reader}");
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(64 << 10).in_dir(&dir));
        let (b, round) = snail.ask(&q, None).unwrap();
        weather::exact(&q, &round);
        let want: Vec<Vec<i64>> = ids.iter().map(|&i| vec![i]).collect();
        assert_eq!(ints(&b), want, "{q}");
        assert_eq!(
            (round.column_pages_read, round.spill_pages_written),
            (6, 0),
            "{q}: {round:?}"
        );
    }
}

#[test]
fn a_derived_table_under_its_reader_s_cut_holds_only_the_rows_it_hands_on() {
    let path = purchases("derived-cut");
    let dir = spill_dir("derived-cut");
    // A step reading one table's column, handed a block's 512 rows at a time, hands them on a piece
    // at a time, a row, two, four: its reader's LIMIT 4 stops it at the seventh, and the most it
    // holds is the most the table read whole holds, its directory's pages, where a block's rows
    // were 111,872 bytes, past a room of 64 KiB. Pulled up as 18.6 pulls it up, the step is the
    // question written out, which holds less (2,816 bytes against 4,352 at 64 KiB, 2026-12-07).
    for room in [64u64 << 10, 128 << 20] {
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(room).in_dir(&dir));
        let (_, whole) = snail.ask("SELECT p.id FROM s.p p", None).unwrap();
        for (q, want) in [
            ("SELECT y.id FROM (SELECT p.id FROM s.p p) y LIMIT 4", [0, 1, 2, 3]),
            (
                "SELECT y.owner FROM (SELECT p.owner FROM s.p p) y LIMIT 4",
                [0, 239, 478, 205],
            ),
        ] {
            let mut snail = Snail::open(&path).unwrap();
            snail.size_rounds(Sizes::of(room).in_dir(&dir));
            let (b, round) = snail.ask(q, None).unwrap();
            weather::exact(q, &round);
            let got: Vec<i64> = ints(&b).into_iter().map(|r| r[0]).collect();
            assert_eq!(got, want, "{q}");
            assert_eq!(round.column_pages_read, 2, "{q}: {round:?}");
            assert!(round.bytes_held <= whole.bytes_held, "{q}: {room}: {round:?}");
        }
    }
}

#[test]
fn a_question_under_a_cut_reads_only_the_columns_it_names() {
    let path = purchases("named-columns");
    let dir = spill_dir("named-columns");
    // A question of one table under a LIMIT reads the columns it names, each block's page of each,
    // as its derived form does, where it read the table's three: `id` alone, a page of the first
    // block's, 2 where 6; to the thousandth row, two blocks', 4 where 12; `owner` with the `at` its
    // WHERE reads, 4 where 6. Naming none, it reads one column whole, 64 where 192; a star, all.
    for (q, want, pages) in [
        ("SELECT p.id FROM s.p p LIMIT 4", vec![0, 1, 2, 3], 2),
        ("SELECT p.id FROM s.p p LIMIT 1000", (0..1000).collect(), 4),
        ("SELECT p.owner FROM s.p p WHERE p.at > 100 LIMIT 3", vec![0, 239, 478], 4),
        ("SELECT count(*) FROM s.p p LIMIT 1", vec![PURCHASES], 64),
        ("SELECT * FROM s.p p LIMIT 2", vec![0, 1], 6),
    ] {
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(64 << 10).in_dir(&dir));
        let (b, round) = snail.ask(q, None).unwrap();
        weather::exact(q, &round);
        let got: Vec<i64> = ints(&b).into_iter().map(|r| r[0]).collect();
        assert_eq!(got, want, "{q}");
        assert_eq!(
            (round.column_pages_read, round.spill_pages_written),
            (pages, 0),
            "{q}: {round:?}"
        );
    }
}

#[test]
fn a_with_query_read_once_is_read_as_its_derived_form() {
    let path = purchases("with-inlined");
    let dir = spill_dir("with-inlined");
    let id = "SELECT p.id FROM s.p p";
    let along = "SELECT p.owner, p.at, p.id FROM s.p p ORDER BY p.owner, p.at LIMIT 3000";
    // A WITH query read once, not MATERIALIZED and calling nothing volatile, is read in its place as
    // 18.6's planner reads it, its derived form's answer and pages, whether or not anything of its
    // reader's moves into it: `id` under a LIMIT 4 a page of the first block's, 2, where it read the
    // column whole, 64; along the strand under its own cut and its reader's WHERE, the six pages of
    // C230, where it was made whole, 192 read and 204 written.
    for (step, reader, pages) in [
        (id, "SELECT y.id FROM {y} LIMIT 4", 2),
        (id, "SELECT y.id FROM {y}", 64),
        (along, "SELECT y.id FROM {y} WHERE y.id % 2 = 0 LIMIT 4", 6),
    ] {
        let derived = reader.replace("{y}", &format!("({step}) y"));
        let with = format!("WITH y AS ({step}) {}", reader.replace("{y}", "y"));
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(64 << 10).in_dir(&dir));
        let (b, want) = snail.ask(&derived, None).unwrap();
        let ids = ints(&b);
        assert_eq!(want.column_pages_read, pages, "{derived}: {want:?}");
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(64 << 10).in_dir(&dir));
        let (b, round) = snail.ask(&with, None).unwrap();
        weather::exact(&with, &round);
        assert_eq!(ints(&b), ids, "{with}");
        assert_eq!(
            (round.column_pages_read, round.spill_pages_written),
            (pages, 0),
            "{with}: {round:?}"
        );
    }
}

/// The id of the last row a group gives it, in the order it gives them.
struct LastOf(i64);

impl warren_snail::read::handed::Fold for LastOf {
    fn add(&mut self, args: &[warren_snail::read::Value]) -> warren_snail::Result<()> {
        if let warren_snail::read::Value::Int(x) = args[0] {
            self.0 = x;
        }
        Ok(())
    }

    fn finish(&mut self) -> warren_snail::Result<warren_snail::read::Value> {
        Ok(warren_snail::read::Value::Int(self.0))
    }
}

#[test]
fn a_caller_s_ordered_aggregate_along_a_strand_lets_each_group_go_as_its_key_changes() {
    use warren_snail::read::handed::{self, Function};
    let path = purchases("groups-along");
    let dir = spill_dir("groups-along");
    let ty = handed::type_named("bigint").unwrap();
    let q = "SELECT p.owner, last_of(p.id ORDER BY p.at) FROM s.p p GROUP BY p.owner";
    // Each owner's id at its greatest moment.
    let mut best: std::collections::BTreeMap<i64, (i64, i64)> = Default::default();
    for (id, o, at) in all_purchases() {
        let e = best.entry(o).or_insert((at, id));
        if at > e.0 {
            *e = (at, id);
        }
    }
    let want: Vec<Vec<i64>> = best.iter().map(|(&o, &(_, id))| vec![o, id]).collect();
    for (room, order) in [(64u64 << 10, "p_owner"), (128 << 20, "p_pkey")] {
        let mut snail = Snail::open(&path).unwrap();
        snail
            .hand(Function::aggregate("last_of", &[ty], ty, || {
                Box::new(LastOf(0))
            }))
            .unwrap();
        snail.size_rounds(Sizes::of(room).in_dir(&dir));
        let (b, round) = snail.ask(q, None).unwrap();
        weather::exact(q, &round);
        let mut got = ints(&b);
        got.sort();
        assert_eq!(got, want, "{room}");
        assert_eq!(round.order, order, "{room}");
        assert_eq!(round.spill_pages_written, 0, "{room}: {round:?}");
        if order == "p_owner" {
            // A block's rows handed on, and one owner's 32 rows' 18 bytes kept at a time.
            assert!(round.bytes_held <= room, "{round:?}");
        }
    }
    // Over a join the same, its first table read along the strand.
    let q = "SELECT p.owner, last_of(p.id ORDER BY p.at) FROM s.p p JOIN s.o o ON o.k = p.owner \
             GROUP BY p.owner";
    let path = owned("groups-join");
    let room = 64u64 << 10;
    let mut snail = Snail::open(&path).unwrap();
    snail
        .hand(Function::aggregate("last_of", &[ty], ty, || {
            Box::new(LastOf(0))
        }))
        .unwrap();
    snail.size_rounds(Sizes::of(room).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap();
    each_read_exact(q, &round);
    let mut got = ints(&b);
    got.sort();
    assert_eq!(got, want, "{q}");
    assert!(
        round.reads.iter().any(|r| r.order == "p_owner"),
        "{round:?}"
    );
    assert_eq!(round.spill_pages_written, 0, "{round:?}");
}

#[test]
fn a_join_whose_right_side_is_held_whole_lets_its_left_side_flow_past_it() {
    let path = owned("flowing");
    let dir = spill_dir("flowing");
    let room: u64 = 64 << 10;
    // The purchases' 16,384 rows pass the room; the owners below 256 a derived table holds whole.
    let few = |o: i64| o < 256;
    let asked = |q: &str| {
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(room).in_dir(&dir));
        let (b, round) = snail.ask(q, None).unwrap();
        each_read_exact(q, &round);
        assert_eq!(round.spill_pages_written, 0, "{q}: {round:?}");
        ints(&b)
    };
    // OFFSET 0 keeps the derived table one, as 18.6 keeps it, its rows found before what they meet.
    let q = "SELECT p.id FROM s.p p JOIN (SELECT o.k FROM s.o o WHERE o.k < 256 OFFSET 0) d ON d.k = p.owner";
    let mut got = asked(q);
    got.sort();
    let want: Vec<Vec<i64>> = (0..PURCHASES)
        .filter(|&i| few(owner(i)))
        .map(|i| vec![i])
        .collect();
    assert_eq!(got, want, "{q}");
    // A LEFT JOIN keeps every purchase, those of the owners from 256 on beside NULLs.
    let q = "SELECT count(*), count(d.k), min(d.k), max(d.k) FROM s.p p \
             LEFT JOIN (SELECT o.k FROM s.o o WHERE o.k < 256 OFFSET 0) d ON d.k = p.owner";
    let met: Vec<i64> = (0..PURCHASES).map(owner).filter(|&o| few(o)).collect();
    let (least, most) = (*met.iter().min().unwrap(), *met.iter().max().unwrap());
    assert_eq!(
        asked(q),
        [vec![PURCHASES, met.len() as i64, least, most]],
        "{q}"
    );
}

#[test]
fn an_order_read_backward_under_a_limit_reads_its_last_blocks_first_and_stops() {
    let path = owned("backward");
    let ask = |q: &str| {
        let mut snail = Snail::open(&path).unwrap();
        let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
        weather::exact(q, &round);
        (ints(&b), round)
    };
    let (_, whole) = ask("SELECT p.id, p.owner FROM s.p p ORDER BY p.id");
    let last = |n: i64, keep: &dyn Fn(i64) -> bool| -> Vec<Vec<i64>> {
        (0..PURCHASES)
            .rev()
            .filter(|&i| keep(i))
            .take(n as usize)
            .map(|i| vec![i, owner(i)])
            .collect()
    };
    for (q, want) in [
        ("SELECT p.id, p.owner FROM s.p p ORDER BY p.id DESC LIMIT 3", last(3, &|_| true)),
        (
            "SELECT p.id, p.owner FROM s.p p WHERE p.owner > 100 ORDER BY p.id DESC LIMIT 3",
            last(3, &|i| owner(i) > 100),
        ),
        (
            "SELECT p.id, p.owner FROM s.p p ORDER BY p.id DESC LIMIT 2 OFFSET 600",
            last(602, &|_| true).split_off(600),
        ),
    ] {
        let (got, round) = ask(q);
        assert_eq!(got, want, "{q}");
        assert_eq!(round.order, "p_pkey", "{q}: {round:?}");
        assert!(
            round.column_pages_read * 8 < whole.column_pages_read,
            "{q}: {round:?} {whole:?}"
        );
    }
    // Rows that tie on the ORDER BY come as 18.6's backward read of the key gives them: its later
    // levels descending.
    let path = tmp("rounds-backward-ties.snail");
    let catalog = Catalog::parse(
        "CREATE SCHEMA s; CREATE TABLE s.t (a integer NOT NULL, b integer NOT NULL, \
         PRIMARY KEY (a, b));",
    )
    .unwrap();
    let ty = catalog.table("s.t").unwrap().columns[0].ty;
    let column = |f: &dyn Fn(i64) -> i64| {
        let mut v = Values::new(ty);
        for i in 0..20_000 {
            push_datum(
                &mut v,
                &warren_snail::composed::scalar_in(ty, &f(i).to_string()).unwrap(),
            );
        }
        v
    };
    let rows = Rows {
        columns: vec![column(&|i| i / 1000), column(&|i| i % 1000)],
    };
    write(&path, &catalog, &[("s.t".into(), rows)]).unwrap();
    let q = "SELECT t.a, t.b FROM s.t t ORDER BY t.a DESC LIMIT 3";
    let (b, round) = Snail::open(&path).unwrap().ask(q, None).unwrap();
    weather::exact(q, &round);
    assert_eq!(ints(&b), [[19, 999], [19, 998], [19, 997]], "{q}");
    assert!(round.blocks_read < 4, "{q}: {round:?}");
}

#[test]
fn another_order_read_backward_under_a_limit_reads_its_last_blocks_first_and_stops() {
    // The purchases by owner and moment, the greatest first: `p_owner` read backward, its last
    // blocks first and none past the third row, as 18.6's Index Only Scan Backward using p_owner
    // (192 column pages and every row sorted, 2026-12-03).
    let path = owned("backward-strand");
    let ask = |q: &str| {
        let mut snail = Snail::open(&path).unwrap();
        let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
        weather::exact(q, &round);
        (ints(&b), round)
    };
    let (_, whole) = ask("SELECT p.owner, p.at FROM s.p p ORDER BY p.owner, p.at");
    let mut by: Vec<(i64, i64)> = (0..PURCHASES).map(|i| (owner(i), PURCHASES - i)).collect();
    by.sort();
    let q = "SELECT p.owner, p.at FROM s.p p ORDER BY p.owner DESC, p.at DESC LIMIT 3";
    let want: Vec<Vec<i64>> = by.iter().rev().take(3).map(|&(o, a)| vec![o, a]).collect();
    let (got, round) = ask(q);
    assert_eq!(got, want, "{q}");
    assert_eq!(round.order, "p_owner", "{q}: {round:?}");
    assert!(round.column_pages_read * 8 < whole.column_pages_read, "{q}: {round:?} {whole:?}");
}

#[test]
fn a_join_on_an_expression_of_one_side_is_met_by_its_values_each_row_written_once() {
    let path = owned("made");
    let dir = spill_dir("made");
    // `at` is PURCHASES - id: purchase a meets the one purchase whose id is PURCHASES - 1 - a.
    let want = vec![vec![PURCHASES, PURCHASES - 1, PURCHASES - 1]];
    let met = "count(*), min(a.id + b.id), max(a.id + b.id) FROM s.p a JOIN s.p b ON";
    for q in [
        format!("SELECT {met} b.at = a.id + 1"),
        format!("SELECT {met} a.id + 1 = b.at"),
        format!("SELECT {met} b.at - 1 = a.id"),
    ] {
        for room in [64 << 10, 256 << 10] {
            let (got, round) = past_room(&path, &dir, room, &q);
            assert_eq!(got, want, "{q} at {room}");
            assert!(round.spill_pages_written > 0, "{q} at {room}: {round:?}");
        }
    }
}

/// A question's rows, each value an integer or NULL.
#[cfg(feature = "standalone")]
fn maybe_ints(b: &arrow::array::RecordBatch) -> Vec<Vec<Option<i64>>> {
    warren_snail::read::pipeline_rows(b)
        .unwrap()
        .into_iter()
        .map(|r| {
            r.into_iter()
                .map(|v| match v {
                    warren_snail::read::Value::Int(x) => Some(x),
                    warren_snail::read::Value::Null => None,
                    other => panic!("an integer or NULL: {other:?}"),
                })
                .collect()
        })
        .collect()
}

/// `s.f`'s rows: 64 values of `g`, 256 of `k` each, then `k` 1000 of every third `g`.
#[cfg(feature = "standalone")]
fn lined_f() -> Vec<(i64, i64, i64)> {
    (0..64)
        .flat_map(|g| (0..256).map(move |k| (g, k, (g * 7 + k) % 5)))
        .chain((0..64).step_by(3).map(|g| (g, 1000, 4)))
        .collect()
}

/// `s.r`'s rows: every other `k` of every `g`, `k` 300 of every sixth `g` (which `s.f` lacks), `k`
/// 1000 of every other.
#[cfg(feature = "standalone")]
fn lined_r() -> Vec<(i64, i64, i64)> {
    let mut r: Vec<(i64, i64, i64)> = (0..64)
        .flat_map(|g| {
            (0..256)
                .step_by(2)
                .map(move |k| (g, k, (g + k) % 7))
                .chain((g % 6 == 0).then_some((g, 300, 6)))
                .chain((g % 2 == 0).then_some((g, 1000, 6)))
        })
        .collect();
    r.sort();
    r
}

/// `s.f` cut along `(g, k)` and its late rows written after the cut into its blocks' tails; `s.r`
/// along `(g, k)` and `s.q` along `(k, g)`, both `lined_r`'s rows, each in one statement; `s.n`
/// along `(g, k)`, `g` NULL where `k` is a multiple of 9.
#[cfg(feature = "standalone")]
fn lined_snail(name: &str) -> PathBuf {
    let path = tmp(&format!("rounds-{name}.snail"));
    let catalog = Catalog::parse(
        "CREATE SCHEMA s; \
         CREATE TABLE s.f (g integer NOT NULL, k integer NOT NULL, v integer NOT NULL, PRIMARY KEY (g, k)); \
         CREATE TABLE s.r (g integer NOT NULL, k integer NOT NULL, w integer NOT NULL, PRIMARY KEY (g, k)); \
         CREATE TABLE s.q (g integer NOT NULL, k integer NOT NULL, w integer NOT NULL, PRIMARY KEY (k, g)); \
         CREATE TABLE s.n (g integer, k integer NOT NULL, v integer NOT NULL); \
         CREATE INDEX n_gk ON s.n (g, k); ALTER TABLE s.n CLUSTER ON n_gk;",
    )
    .unwrap();
    write(&path, &catalog, &[]).unwrap();
    let r = "SELECT g, k, (g + k) % 7 FROM generate_series(0, 63) g, generate_series(0, 254, 2) k \
             UNION ALL SELECT g, 300, 6 FROM generate_series(0, 63, 6) g \
             UNION ALL SELECT g, 1000, 6 FROM generate_series(0, 63, 2) g";
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute(
        "INSERT INTO s.f SELECT g, k, (g * 7 + k) % 5 FROM generate_series(0, 63) g, \
         generate_series(0, 255) k",
    )
    .unwrap();
    w.execute(&format!("INSERT INTO s.r {r}")).unwrap();
    w.execute(&format!("INSERT INTO s.q {r}")).unwrap();
    w.execute(
        "INSERT INTO s.n SELECT CASE WHEN k % 9 = 0 THEN NULL ELSE g END, k, (g + k) % 5 \
         FROM generate_series(0, 63) g, generate_series(0, 255) k",
    )
    .unwrap();
    drop(w);
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO s.f SELECT g, 1000, 4 FROM generate_series(0, 63, 3) g")
        .unwrap();
    drop(w);
    path
}

/// A question's rows, each value a text or NULL (`-`).
#[cfg(feature = "standalone")]
fn texts(b: &arrow::array::RecordBatch) -> Vec<Vec<String>> {
    warren_snail::read::pipeline_rows(b)
        .unwrap()
        .into_iter()
        .map(|r| {
            r.into_iter()
                .map(|v| match v {
                    warren_snail::read::Value::Text(t) => t.to_string(),
                    warren_snail::read::Value::Null => "-".to_string(),
                    other => panic!("a text or NULL: {other:?}"),
                })
                .collect()
        })
        .collect()
}

/// A table read flowing into a step and a join of two tables read as one round hand on their rows
/// as values made straight from their cells: a smallint, an integer and a bigint, NULLs, a text of
/// few values its pages hold by dictionary across several blocks and one of many values; every
/// value as the generated rows have it.
#[cfg(feature = "standalone")]
#[test]
fn rows_read_flowing_and_joined_are_the_values_their_cells_hold() {
    let path = tmp("rounds-plain.snail");
    let catalog = Catalog::parse(
        "CREATE SCHEMA s; \
         CREATE TABLE s.x (g smallint NOT NULL, k integer NOT NULL, b bigint, t text, u text, \
         PRIMARY KEY (g, k)); \
         CREATE TABLE s.y (g smallint NOT NULL, name text, PRIMARY KEY (g));",
    )
    .unwrap();
    write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute(
        "INSERT INTO s.x SELECT g, k, CASE WHEN k % 7 = 0 THEN NULL ELSE g * 1000000000000 + k END, \
         'tag' || (k % 5), CASE WHEN k % 11 = 0 THEN NULL ELSE 'u' || g || '-' || k END \
         FROM generate_series(0, 63) g, generate_series(0, 255) k",
    )
    .unwrap();
    w.execute(
        "INSERT INTO s.y SELECT g, CASE WHEN g % 9 = 0 THEN NULL ELSE 'g' || g END \
         FROM generate_series(0, 63) g",
    )
    .unwrap();
    drop(w);
    struct X {
        g: i64,
        k: i64,
        b: Option<i64>,
        t: String,
        u: Option<String>,
    }
    let xs: Vec<X> = (0..64)
        .flat_map(|g| {
            (0..256).map(move |k| X {
                g,
                k,
                b: (k % 7 != 0).then_some(g * 1_000_000_000_000 + k),
                t: format!("tag{}", k % 5),
                u: (k % 11 != 0).then(|| format!("u{g}-{k}")),
            })
        })
        .collect();
    let name = |g: i64| (g % 9 != 0).then(|| format!("g{g}"));
    let text = |v: Option<String>| v.unwrap_or_else(|| "-".to_string());
    let asked = |q: &str| {
        let mut snail = Snail::open(&path).unwrap();
        let (b, _) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
        texts(&b)
    };
    // Read flowing past a derived table held whole, into a grouped step.
    let q = "SELECT x.t, count(*)::text, count(x.b)::text, sum(x.b)::text, min(x.u), max(x.u), \
             sum(x.g)::text, (sum(x.k) FILTER (WHERE x.k % 2 = 0))::text, count(d.name)::text \
             FROM s.x x LEFT JOIN (SELECT y.g, y.name FROM s.y y) d ON d.g = x.g \
             GROUP BY x.t ORDER BY x.t";
    let want: Vec<Vec<String>> = (0..5)
        .map(|r| {
            let of: Vec<&X> = xs.iter().filter(|x| x.t == format!("tag{r}")).collect();
            let us = || of.iter().filter_map(|x| x.u.clone());
            vec![
                format!("tag{r}"),
                of.len().to_string(),
                of.iter().filter(|x| x.b.is_some()).count().to_string(),
                of.iter().filter_map(|x| x.b).sum::<i64>().to_string(),
                text(us().min()),
                text(us().max()),
                of.iter().map(|x| x.g).sum::<i64>().to_string(),
                of.iter().filter(|x| x.k % 2 == 0).map(|x| x.k).sum::<i64>().to_string(),
                of.iter().filter(|x| name(x.g).is_some()).count().to_string(),
            ]
        })
        .collect();
    assert_eq!(asked(q), want, "{q}");
    // Two tables joined, read as one round.
    let q = "SELECT y.name, count(*)::text, sum(x.b)::text, min(x.u) FILTER (WHERE x.k > 100) \
             FROM s.x x JOIN s.y y ON y.g = x.g GROUP BY y.name ORDER BY y.name";
    let mut names: Vec<Option<String>> = (0..64).map(name).collect();
    names.sort_by(|a, b| match (a, b) {
        (None, None) => std::cmp::Ordering::Equal,
        (None, _) => std::cmp::Ordering::Greater,
        (_, None) => std::cmp::Ordering::Less,
        (Some(a), Some(b)) => a.as_bytes().cmp(b.as_bytes()),
    });
    names.dedup();
    let want: Vec<Vec<String>> = names
        .iter()
        .map(|n| {
            let of: Vec<&X> = xs.iter().filter(|x| name(x.g) == *n).collect();
            vec![
                text(n.clone()),
                of.len().to_string(),
                of.iter().filter_map(|x| x.b).sum::<i64>().to_string(),
                text(of.iter().filter(|x| x.k > 100).filter_map(|x| x.u.clone()).min()),
            ]
        })
        .collect();
    assert_eq!(asked(q), want, "{q}");
}

/// A table past the room met with a derived table, past it too, by the leading levels of the
/// table's order: where the derived table's rows came in that order, the table flows along its
/// order past them a run at a time and only the derived table's rows are written; where they did
/// not, both are held and hashed, the same answer.
#[cfg(feature = "standalone")]
#[test]
fn a_table_flows_along_its_order_past_a_side_placed_in_that_order() {
    let path = lined_snail("lined");
    let dir = spill_dir("lined");
    let room: u64 = 64 << 10;
    let asked = |q: &str| {
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(room).in_dir(&dir));
        let (b, round) = snail.ask(q, None).unwrap();
        weather::exact(q, &round);
        let mut rows = maybe_ints(&b);
        rows.sort();
        (rows, round.spill_pages_written)
    };
    let (f, r) = (lined_f(), lined_r());
    let w_of: std::collections::HashMap<(i64, i64), i64> =
        r.iter().map(|&(g, k, w)| ((g, k), w)).collect();
    let sorted = |mut v: Vec<Vec<Option<i64>>>| {
        v.sort();
        v
    };
    // A LEFT JOIN by USING the table's whole key: every row of `s.f`, those `s.r` lacks beside NULL.
    let left: Vec<Vec<Option<i64>>> = sorted(
        f.iter()
            .map(|&(g, k, v)| vec![Some(g), Some(k), Some(v), w_of.get(&(g, k)).copied()])
            .collect(),
    );
    let q = "SELECT g, k, f.v, d.w FROM s.f f LEFT JOIN (SELECT g, k, w FROM s.r) d USING (g, k)";
    let (got, along) = asked(q);
    assert_eq!(got, left, "{q}");
    // Out of the table's order, the same rows are held and hashed with the table's.
    let q = "SELECT g, k, f.v, d.w FROM s.f f LEFT JOIN (SELECT g, k, w FROM s.q) d USING (g, k)";
    let (got, hashed) = asked(q);
    assert_eq!(got, left, "{q}");
    assert!(along > 0 && along * 2 < hashed, "{q}: {along} pages against {hashed}");
    // An inner join by ON, a condition more.
    let q = "SELECT f.g, f.k, f.v, d.w FROM s.f f \
             JOIN (SELECT g, k, w FROM s.r) d ON d.g = f.g AND d.k = f.k AND d.w > f.v";
    let want = sorted(
        f.iter()
            .filter_map(|&(g, k, v)| {
                let w = *w_of.get(&(g, k))?;
                (w > v).then(|| vec![Some(g), Some(k), Some(v), Some(w)])
            })
            .collect(),
    );
    let (got, pages) = asked(q);
    assert_eq!(got, want, "{q}");
    assert!(pages * 2 < hashed, "{q}: {pages} pages against {hashed}");
    // In the order of `g` alone: met run by run on `g`, each pair read by `k`.
    let q = "SELECT f.g, f.k, f.v, d.w FROM s.f f \
             JOIN (SELECT g, 255 - k AS k, w FROM s.r) d ON d.g = f.g AND d.k = f.k";
    let want = sorted(
        f.iter()
            .filter_map(|&(g, k, v)| {
                let w = *w_of.get(&(g, 255 - k))?;
                Some(vec![Some(g), Some(k), Some(v), Some(w)])
            })
            .collect(),
    );
    let (got, pages) = asked(q);
    assert_eq!(got, want, "{q}");
    assert!(pages * 2 < hashed, "{q}: {pages} pages against {hashed}");
    // A NULL in the table's key meets nothing: kept beside NULLs by a LEFT JOIN, left out by an
    // inner join.
    let n: Vec<(Option<i64>, i64, i64)> = (0..64)
        .flat_map(|g| (0..256).map(move |k| ((k % 9 != 0).then_some(g), k, (g + k) % 5)))
        .collect();
    let q = "SELECT n.g, n.k, n.v, d.w FROM s.n n LEFT JOIN (SELECT g, k, w FROM s.r) d USING (g, k)";
    let want = sorted(
        n.iter()
            .map(|&(g, k, v)| {
                let w = g.and_then(|g| w_of.get(&(g, k)).copied());
                vec![g, Some(k), Some(v), w]
            })
            .collect(),
    );
    let (got, pages) = asked(q);
    assert_eq!(got, want, "{q}");
    assert!(pages * 2 < hashed, "{q}: {pages} pages against {hashed}");
    let q = "SELECT n.g, n.k, d.w FROM s.n n JOIN (SELECT g, k, w FROM s.r) d ON d.g = n.g AND d.k = n.k";
    let want = sorted(
        n.iter()
            .filter_map(|&(g, k, _)| {
                let g = g?;
                let w = *w_of.get(&(g, k))?;
                Some(vec![Some(g), Some(k), Some(w)])
            })
            .collect(),
    );
    let (got, _) = asked(q);
    assert_eq!(got, want, "{q}");
}

#[test]
fn an_exists_s_sets_are_seen_as_the_rows_asking_are_placed_before_those_rows_take_the_room() {
    let path = owned("seen");
    let dir = spill_dir("seen");
    // The purchases' 16,384 rows pass a room of 32 KiB, written about 150 pages; the 512 owners
    // they ask by are seen before the rows take the room, and the subquery's 16,384 ids are read
    // kept to them, none cut into parts. Seen only after the rows took the room, the sets went past
    // it and the ids were held, cut and met in parts: 248 pages.
    let q = "SELECT count(*) FROM s.p p \
             WHERE EXISTS (SELECT 1 FROM s.p q WHERE q.id = p.owner + 16000)";
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(32 << 10).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap();
    weather::exact(q, &round);
    let met = (0..PURCHASES).filter(|&i| owner(i) + 16000 < PURCHASES).count();
    assert_eq!(one(&b), met as i64, "{q}");
    assert!(round.spill_pages_written < 200, "{q}: {round:?}");
}

/// A table cut along `(g, k)`, `v` beside: 64 values of `g`, 256 rows each, `v` five values; then
/// rows written after the cut into blocks' tails, of a sixth `v`. A DISTINCT whose columns the
/// order leads with in part holds one run of `g` at a time, the late rows put in their places.
#[cfg(feature = "standalone")]
#[test]
fn a_distinct_whose_columns_an_order_leads_with_holds_one_run_at_a_time() {
    let path = tmp("rounds-runs.snail");
    let catalog = Catalog::parse(
        "CREATE SCHEMA s; CREATE TABLE s.w (g integer NOT NULL, k integer NOT NULL, \
         v integer NOT NULL, PRIMARY KEY (g, k));",
    )
    .unwrap();
    write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute(
        "INSERT INTO s.w SELECT g, k, (g * 7 + k) % 5 FROM generate_series(0, 63) g, \
         generate_series(0, 255) k",
    )
    .unwrap();
    drop(w);
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO s.w SELECT g, 1000, 9 FROM generate_series(0, 63, 3) g")
        .unwrap();
    // A late row repeating a pair its run holds: out of its place, it would open the run again.
    w.execute("INSERT INTO s.w SELECT g, 1001, (g * 7) % 5 FROM generate_series(0, 63, 3) g")
        .unwrap();
    drop(w);
    let mut want: Vec<Vec<i64>> = (0..64)
        .flat_map(|g| (0..256).map(move |k| vec![g, (g * 7 + k) % 5]))
        .chain((0..64).step_by(3).map(|g| vec![g, 9]))
        .collect();
    want.sort();
    want.dedup();
    let dir = spill_dir("runs");
    // Held whole, the DISTINCT's keys pass it: 32 pages and more written.
    let room: u64 = 8 << 10;
    let asked = |q: &str| {
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(room).in_dir(&dir));
        let (b, round) = snail.ask(q, None).unwrap();
        weather::exact(q, &round);
        assert_eq!(round.spill_pages_written, 0, "{q}: {round:?}");
        b
    };
    // The run's column first among the items, or after another.
    for (q, flip) in [
        ("SELECT DISTINCT g, v FROM s.w", false),
        ("SELECT DISTINCT v, g FROM s.w", true),
    ] {
        let mut got: Vec<Vec<i64>> = ints(&asked(q))
            .into_iter()
            .map(|r| if flip { vec![r[1], r[0]] } else { r })
            .collect();
        got.sort();
        assert_eq!(got, want, "{q}");
    }
    let q = "SELECT count(*) FROM (SELECT DISTINCT g, v FROM s.w) x";
    assert_eq!(one(&asked(q)), want.len() as i64, "{q}");
}

#[test]
fn a_window_over_a_join_along_its_first_table_s_strand_holds_one_partition_at_a_time() {
    let path = owned("window-join");
    let dir = spill_dir("window-join");
    let want = places(&all_purchases());
    let q = "SELECT p.id, row_number() OVER (PARTITION BY p.owner ORDER BY p.at) \
             FROM s.p p JOIN s.o o ON o.k = p.owner";
    let room: u64 = 64 << 10;
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(room).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap();
    each_read_exact(q, &round);
    let mut got = ints(&b);
    got.sort();
    assert_eq!(got, want, "{q}");
    assert!(
        round.reads.iter().any(|r| r.order == "p_owner"),
        "{round:?}"
    );
    assert_eq!(
        (round.spill_pages_written, round.spill_pages_read),
        (0, 0),
        "{q}: {round:?}"
    );
    // Beside the room, a block of the table in hand and a chunk of the rows it makes.
    assert!(
        round.bytes_held <= room + 2 * one_chunk(&path, 27),
        "{q}: {round:?}"
    );
    // A condition of the ON beside its key read on each pair the key meets as the rows flow.
    let even: Vec<(i64, i64, i64)> = all_purchases()
        .into_iter()
        .filter(|r| r.2 % 2 == 0)
        .collect();
    let q = "SELECT p.id, row_number() OVER (PARTITION BY p.owner ORDER BY p.at) \
             FROM s.p p JOIN s.o o ON o.k = p.owner AND p.at % 2 = 0";
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(room).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap();
    each_read_exact(q, &round);
    let mut got = ints(&b);
    got.sort();
    assert_eq!(got, places(&even), "{q}");
    assert!(
        round.reads.iter().any(|r| r.order == "p_owner"),
        "{round:?}"
    );
    // A LEFT JOIN keeps each row of its first table, those that meet none among them: the owners
    // from 256 on meet none.
    let left = "SELECT p.id, row_number() OVER (PARTITION BY p.owner ORDER BY p.at) \
                FROM s.p p LEFT JOIN (SELECT o.k FROM s.o o WHERE o.k < 256) d ON d.k = p.owner";
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(room).in_dir(&dir));
    let (b, round) = snail.ask(left, None).unwrap();
    each_read_exact(left, &round);
    let mut got = ints(&b);
    got.sort();
    assert_eq!(got, want, "{left}");
    assert!(
        round.reads.iter().any(|r| r.order == "p_owner"),
        "{round:?}"
    );
    // With the other side past the room, 512 owners held column-wise at 4,160 bytes in 4 KiB, its
    // order is lost: the partitions held whole, and the answer the same over the first 32 owners'
    // purchases.
    let q = "SELECT p.id, row_number() OVER (PARTITION BY p.owner ORDER BY p.at) \
             FROM s.p p JOIN (SELECT o.k FROM s.o o ORDER BY o.k) d ON d.k = p.owner \
             WHERE p.owner < 32";
    let few: Vec<(i64, i64, i64)> = all_purchases().into_iter().filter(|r| r.1 < 32).collect();
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(4096).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap();
    each_read_exact(q, &round);
    let mut got = ints(&b);
    got.sort();
    assert_eq!(got, places(&few), "{q}");
    // At 128 MB the sort fits: read as the join's round reads it, nothing written.
    let q = "SELECT p.id, row_number() OVER (PARTITION BY p.owner ORDER BY p.at) \
             FROM s.p p JOIN s.o o ON o.k = p.owner";
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::default().in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap();
    let mut got = ints(&b);
    got.sort();
    assert_eq!(got, want, "{q}");
    assert_eq!(round.spill_pages_written, 0, "{q}");
}

/// A question asked past `room`, its rows' ids and their other integers in order.
fn past_room(path: &PathBuf, dir: &PathBuf, room: u64, q: &str) -> (Vec<Vec<i64>>, Round) {
    let mut snail = Snail::open(path).unwrap();
    snail.size_rounds(Sizes::of(room).in_dir(dir));
    let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
    weather::exact(q, &round);
    assert_eq!(
        round.spill_pages_read, round.spill_pages_written,
        "{q}: every page written is read back once: {round:?}"
    );
    (ints(&b), round)
}

#[test]
fn rows_past_several_rooms_are_written_once_and_read_back_once_at_each_place() {
    let path = owned("rooms");
    let dir = spill_dir("rooms");
    let n = PURCHASES as u64;
    // Pages of `rows` rows of `width` bytes each on the spill.
    let pages = |rows: u64, width: u64| (rows * width).div_ceil(4096);
    // Written once, each row past what the room holds at `held` bytes is written, and no row twice: a
    // part page more in each of `parts` parts at most.
    let once = |q: &str, round: &Round, room: u64, held: u64, width: u64, parts: u64| {
        let least = pages(n - room / held, width);
        let most = pages(n, width) + parts;
        assert!(
            round.spill_pages_written >= least && round.spill_pages_written <= most,
            "{q}: {least} to {most}: {round:?}"
        );
    };
    // A window over every purchase on an order no strand gives, in 128 KiB: each row held as the spill
    // writes it, the two integers it names 18 bytes, beside the 32 that find it, 50: 819,200 bytes,
    // 6.25 rooms, cut at once into parts of whole partitions, at most 7. The 2,621 rows the room
    // holds at most are never written; the other 13,763, 247,734 bytes, are 61 pages; every row
    // written once, 72, a part page more in each part. Its moments fall as its ids rise. (Read with
    // `owner` too, 27 bytes a row, 94 to 108 pages and 8 parts, until K11.)
    let room: u64 = 128 << 10;
    let q = "SELECT p.id, row_number() OVER (PARTITION BY p.id % 64 ORDER BY p.at) FROM s.p p";
    let rank = |i: i64| 256 - i / 64;
    let (mut got, round) = past_room(&path, &dir, room, q);
    got.sort();
    let want: Vec<Vec<i64>> = (0..PURCHASES).map(|i| vec![i, rank(i)]).collect();
    assert_eq!(got, want, "{q}");
    assert_eq!((pages(n - room / 50, 18), pages(n, 18)), (61, 72));
    once(q, &round, room, 50, 18, 7);
    assert!(
        round.bytes_held <= room + one_chunk(&path, 18) + 8 * 4096,
        "{q}: {round:?}"
    );
    // The same over a join in 64 KiB, how many rows come not known before the first write: each row
    // on the spill the two columns the window reads, 18 bytes, and the join's two it does not, NULL,
    // a byte each, 20 bytes. Each part past the room goes round once more, cut again into parts within
    // it: at least the 64 pages past the room, at most every row written twice, 160.
    let room: u64 = 64 << 10;
    let q = "SELECT p.id, row_number() OVER (PARTITION BY p.id % 64 ORDER BY p.at) \
             FROM s.o o JOIN s.p p ON p.owner = o.k";
    let (mut got, round) = past_room(&path, &dir, room, q);
    got.sort();
    assert_eq!(got, want, "{q}");
    let past = (n * 20 - room).div_ceil(4096);
    assert_eq!((past, 2 * pages(n, 20)), (64, 160));
    assert!(
        round.spill_pages_written >= past && round.spill_pages_written <= 2 * pages(n, 20),
        "{q}: {round:?}"
    );
    // A grouping, in 384 KiB: each group its first row, the one column it names, 9 bytes, its
    // count''s 8 bytes in the count''s column and its key with its rows, 42 bytes held: 688,128
    // bytes, 1.75 rooms, cut at once into 2 parts. The 9,362 groups the room holds at most write
    // nothing; the other rows, 9 bytes each, are 16 pages at least; every row written once, 36, a
    // part page more in each part. (Read with the table's three columns, 60 bytes a group, 3 parts
    // and 65 to 111 pages, until K11.)
    let room: u64 = 384 << 10;
    let q = "SELECT p.id + 0, count(*) FROM s.p p GROUP BY p.id + 0 LIMIT 100000";
    let (mut got, round) = past_room(&path, &dir, room, q);
    got.sort();
    let ones: Vec<Vec<i64>> = (0..PURCHASES).map(|i| vec![i, 1]).collect();
    assert_eq!(got, ones, "{q}");
    assert_eq!(((n * 42).div_ceil(room), pages(n - room / 42, 9)), (2, 16));
    once(q, &round, room, 42, 9, 2);
    // In 1 MiB the groups, 688,128 bytes, fit: nothing written.
    let (mut got, round) = past_room(&path, &dir, 1 << 20, q);
    got.sort();
    assert_eq!(got, ones, "{q}");
    assert_eq!(round.spill_pages_written, 0, "{q}: {round:?}");
    // A DISTINCT no order leads with, in 64 KiB: every purchase's moment at 9 bytes, held at 28 with
    // its key: 458,752 bytes, 7 rooms, cut at once into 7 parts. The 2,340 the room holds at most
    // write nothing; the other 14,044 are 31 pages at least; every moment written once, 36, a part
    // page more in each part.
    let room: u64 = 64 << 10;
    let q = "SELECT DISTINCT p.at FROM s.p p LIMIT 100000";
    let (mut got, round) = past_room(&path, &dir, room, q);
    got.sort();
    let ats: Vec<Vec<i64>> = (1..=PURCHASES).map(|a| vec![a]).collect();
    assert_eq!(got, ats, "{q}");
    assert_eq!((pages(n - room / 28, 9), pages(n, 9)), (31, 36));
    once(q, &round, room, 28, 9, 7);
    // The table's own order leads with its id: each run one row, nothing written.
    let q = "SELECT DISTINCT p.id FROM s.p p LIMIT 100000";
    let (mut got, round) = past_room(&path, &dir, room, q);
    got.sort();
    let ids: Vec<Vec<i64>> = (0..PURCHASES).map(|i| vec![i]).collect();
    assert_eq!(got, ids, "{q}");
    assert_eq!(round.spill_pages_written, 0, "{q}: {round:?}");
    // A sort on an order no key gives, in 128 KiB: the moments, last first. Every moment held at 51
    // bytes (32 beside it, its key's 9 and their length's 1, the row's 9), 835,584 bytes known past
    // two rooms, cut into runs of 2,544 rows in the room less the plan's 32 blocks of 40 bytes (any
    // plan to 11,681 bytes), 6 pages each: 6 of them, the last 1,120 rows held and merged with them,
    // as many runs as a merge takes in this room. Each page read back once.
    let room: u64 = 128 << 10;
    let per_run = |plan: u64| (room - plan) / 51;
    let runs = |plan: u64| (n / per_run(plan), pages(per_run(plan), 9));
    assert_eq!((per_run(32 * 40), runs(0), runs(32 * 40), runs(11_681)), (2_544, (6, 6), (6, 6), (6, 6)));
    let q = "SELECT p.at FROM s.p p ORDER BY p.at DESC LIMIT 100000";
    let (got, round) = past_room(&path, &dir, room, q);
    let last: Vec<Vec<i64>> = (1..=PURCHASES).rev().map(|a| vec![a]).collect();
    assert_eq!(got, last, "{q}");
    let down: Vec<Vec<i64>> = (0..PURCHASES).rev().map(|i| vec![i]).collect();
    assert_eq!(round.spill_pages_written, 6 * 6, "{q}: {round:?}");
    assert!(
        round.bytes_held <= room + one_chunk(&path, 9) + 6 * 4096,
        "{q}: {round:?}"
    );
    // The ids' own order read backward needs no sort: its key's blocks read last first, each block's
    // rows handed on last first, nothing written, and the pages read the ones the order read forward
    // reads, every block of the ids, the cut past every row.
    let q = "SELECT p.id FROM s.p p ORDER BY p.id DESC LIMIT 100000";
    let (got, round) = past_room(&path, &dir, room, q);
    assert_eq!(got, down, "{q}");
    let up = "SELECT p.id FROM s.p p ORDER BY p.id LIMIT 100000";
    let (_, forward) = past_room(&path, &dir, room, up);
    assert_eq!(
        (round.spill_pages_written, round.column_pages_read),
        (0, forward.column_pages_read),
        "{q}: {round:?}"
    );
    assert!(round.bytes_held <= one_chunk(&path, 9), "{q}: {round:?}");
    // Over a join, not known: once a room of them, as the room holds them at 51 bytes and not at the
    // 9 they are written in, is set aside, they are cut into runs, the rows set aside standing as one
    // part, held for the merge in place of the rows held then, which are written. So no row is set
    // aside again as the rows set aside come round: every row written once, 36 pages, and a room of
    // them more, a part page more in each run and in the part's two. In 96 KiB the 1,927 rows the
    // room holds at most, 5 pages, are written once more; the rest 32 pages at least; 9 runs.
    assert_eq!(((n * 51).div_ceil(96 << 10), pages(n - (96 << 10) / 51, 9)), (9, 32));
    let q = "SELECT p.id FROM s.o o JOIN s.p p ON p.owner = o.k ORDER BY p.id DESC LIMIT 100000";
    for room in [96u64 << 10, 128 << 10, 160 << 10, 192 << 10] {
        let (got, round) = past_room(&path, &dir, room, q);
        assert_eq!(got, down, "{q}");
        let parts = (n * 51).div_ceil(room) + 2;
        once(q, &round, room, 51, 9, pages(room / 51, 9) + parts);
    }
}

/// Rows of very different widths: 20 of 3,000 bytes of text, then 280 of one byte that sort before
/// them, then 200 of one byte that sort after them.
fn widths(name: &str) -> PathBuf {
    let path = tmp(&format!("rounds-{name}.snail"));
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.w (id bigint NOT NULL, k bigint NOT NULL, \
               pad text NOT NULL, PRIMARY KEY (id));";
    let catalog = Catalog::parse(ddl).unwrap();
    let k = |i: i64| match i {
        0..=19 => 100_000 + i,
        20..=299 => i,
        _ => 200_000 + i,
    };
    let pad = |i: i64| if i < 20 { "x".repeat(3000) } else { "x".into() };
    let w = Rows {
        columns: vec![
            weather::ints(&(0..=499).collect::<Vec<_>>()),
            weather::ints(&(0..=499).map(k).collect::<Vec<_>>()),
            Values::Text((0..=499).map(|i| Some(pad(i))).collect()),
        ],
    };
    write(&path, &catalog, &[("s.w".into(), w)]).unwrap();
    path
}

#[test]
fn a_row_past_the_room_that_sorts_after_one_written_is_never_handed_on_before_it() {
    let path = widths("widths");
    let dir = spill_dir("widths");
    // A row held to be sorted is 32 bytes beside it, its key's bytes and their length, and the row as
    // the spill writes it. The key: k a tag and 8 bytes, pad a tag, its length and its text. A wide row
    // 32 + 2 + 3,012 + 3,023 = 6,069 bytes; a narrow one 32 + 1 + 12 + 24 = 69. The 20 wide come
    // first, 121,380 bytes; the 280 narrow that sort before them 19,320 more: 140,700, and 134,631
    // less one wide. So in a room of 136 KiB, 139,264 bytes, less the read's plan (any plan below
    // 4,633 bytes), one narrow row lets the last wide one go, freeing room for the rest; the 200
    // narrow rows that sort after it, past the room and within two, are set aside with it, held in the
    // room it freed until one finds none, then written. 18.6's order: the narrow rows that sort first,
    // the wide, the narrow that sort last. The wide row let go, 3,023 bytes on the spill, is the one
    // page written; the narrow rows written, 24 bytes each, lie in the part page kept in memory.
    let (wide, narrow) = (32 + 2 + 3_012 + 3_023, 32 + 1 + 12 + 24);
    assert_eq!((20 * wide + 280 * narrow, 20 * wide + 280 * narrow - wide), (140_700, 134_631));
    let room: u64 = 136 << 10;
    assert!(room - 4_633 == 134_631 && room < 140_700);
    let q = "SELECT w.id FROM s.w w ORDER BY w.k, w.pad";
    let want: Vec<Vec<i64>> = (20..=299)
        .chain(0..=19)
        .chain(300..=499)
        .map(|i| vec![i])
        .collect();
    let (got, round) = past_room(&path, &dir, room, q);
    assert_eq!(got, want, "{q}");
    assert_eq!(round.spill_pages_written, 1, "{q}: {round:?}");
    // Given room for every row, the same rows in the same order, nothing written.
    let (got, round) = past_room(&path, &dir, 1 << 20, q);
    assert_eq!(got, want, "{q}");
    assert_eq!(round.spill_pages_written, 0, "{q}: {round:?}");
}

#[test]
fn a_step_read_after_a_fold_over_one_table_holds_its_rows_in_the_room() {
    let path = owned("after");
    let dir = spill_dir("after");
    // Each purchase its own group, its id and count 18 bytes as a step: 294,912 bytes past 32 KiB,
    // read by the step after it a chunk at a time.
    let room: u64 = 32 << 10;
    let q = "WITH g AS (SELECT p.id, count(*) AS n FROM s.p p GROUP BY p.id) \
             SELECT sum(g.n), max(g.id) FROM g";
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(room).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap();
    weather::exact(q, &round);
    assert_eq!(ints_or_nums(&b), [PURCHASES, PURCHASES - 1], "{q}");
    assert!(round.spill_pages_written > 0, "{q}: {round:?}");
    // Beside the room, one chunk in hand and a page for each part being filled, 8 at least.
    assert!(
        round.bytes_held <= room + one_chunk(&path, 27) + 8 * 4096,
        "{q}: {round:?}"
    );
    // With room for it, none written, the same answer.
    let mut snail = Snail::open(&path).unwrap();
    let (b, round) = snail.ask(q, None).unwrap();
    assert_eq!(ints_or_nums(&b), [PURCHASES, PURCHASES - 1], "{q}");
    assert_eq!(round.spill_pages_written, 0, "{q}");
    // A sort read by the step after it: a row held to be sorted is 72 bytes beside it, 64 its key's
    // value and the row's 9, so in 64 KiB less the read's plan, a block read's 40 bytes for each of
    // the table's 32 blocks, a run is 443 rows, one page: 36 runs and 436 rows held. A merge takes 8
    // runs at most, so 4 merges of 8 runs bring them to 8, 3,544 rows, 8 pages each: 68 pages. Its
    // rows as a step lie past the room as well: more than those 68 pages are written. MATERIALIZED
    // keeps it a step: read once, it is read in its place, along the table's key, nothing sorted.
    let room: u64 = 64 << 10;
    let per_run = (room - 32 * 40) / 145;
    assert_eq!((per_run, PURCHASES as u64 / per_run), (443, 36));
    let sorted = 36 + 4 * (8 * per_run * 9).div_ceil(4096);
    assert_eq!(sorted, 68);
    let q = "WITH g AS MATERIALIZED (SELECT p.id FROM s.p p ORDER BY p.id LIMIT 100000) \
             SELECT sum(g.id) FROM g";
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(room).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap();
    weather::exact(q, &round);
    assert_eq!(ints_or_nums(&b), [PURCHASES * (PURCHASES - 1) / 2], "{q}");
    assert!(round.spill_pages_written > sorted, "{q}: {round:?}");
    assert_eq!(
        round.spill_pages_read, round.spill_pages_written,
        "{q}: {round:?}"
    );
    // Beside the room, a page for each of the 8 runs a merge takes, and the chunk it hands on: rows
    // of one integer until their 9 bytes each pass four pages, 1,821, each in hand as the sort holds
    // it, 145 bytes.
    assert!(
        round.bytes_held <= room + 1_821 * 145 + 8 * 4096,
        "{q}: {round:?}"
    );
}

#[test]
fn a_join_s_rows_read_as_a_place_go_on_a_block_s_at_a_time() {
    let path = owned("c1-rows");
    let dir = spill_dir("c1-rows");
    // A join of tables the question path reads, kept as a step read twice: its 16,384 rows past the
    // room lie in the step's place, written, none held whole in between, and each reader reads them
    // back once; the side it holds fits.
    let room: u64 = 64 << 10;
    let q = "WITH x AS (SELECT p.id, o.k FROM s.o o JOIN s.p p ON p.owner = o.k) \
             SELECT a.s + b.s FROM (SELECT sum(x.id) AS s FROM x) a, (SELECT sum(x.id) AS s FROM x) b";
    let want = PURCHASES * (PURCHASES - 1);
    let mut snail = Snail::open(&path).unwrap();
    snail.size_rounds(Sizes::of(room).in_dir(&dir));
    let (b, round) = snail.ask(q, None).unwrap();
    each_read_exact(q, &round);
    assert_eq!(one(&b), want, "{q}");
    assert!(
        round.reads[0].order.contains('+'),
        "{q}: one round: {round:?}"
    );
    // Before the step's first row the room holds the owners' side: its 512 keys, 8 bytes each and a
    // word of NULL bits every 64, and a weight of 8 bytes a row, 8,256 bytes; the rows joined so far,
    // a row number of each table 4 bytes, 4,096; and each owner's key with its rows, to meet the
    // purchases as they come: the key 17 bytes (a kind byte and a number's 16), its end 8 and its share
    // of the slots 11, its first and last row 8 and its row's next 4, 48 bytes, 24,576. Beside them
    // the purchases' read's plan, as its walks count it, 17,664 bytes. The step's rows, two integers
    // held column-wise, fill the rest: 673 of them; the other 15,711, 18 bytes each on the spill, are
    // written once, 70 pages, 70 for any plan from 17,505 bytes to 21,184, and read back twice.
    let side = held_ints(512, 1) + 512 * 8 + 512 * 2 * 4 + 512 * 48;
    assert_eq!(side, 36_928);
    let pages = |plan: u64| {
        ((PURCHASES as u64 - rows_in(room - side - plan, 2)) * 18).div_ceil(4096)
    };
    assert_eq!((rows_in(room - side - 17_664, 2), pages(17_664)), (673, 70));
    for plan in [17_505, 21_184] {
        assert_eq!(pages(plan), 70);
    }
    let pages = pages(17_664);
    assert_eq!(
        (round.spill_pages_written, round.spill_pages_read),
        (pages, 2 * pages),
        "{q}: {round:?}"
    );
    assert!(
        round.bytes_held <= room + 2 * one_chunk(&path, 27),
        "{q}: {round:?}"
    );
}

#[test]
fn an_alias_hides_its_table_s_own_name() {
    let path = owned("alias");
    let want = PURCHASES * (PURCHASES - 1) / 2;
    // As PostgreSQL 18.6 reads them: `p` is the alias of the first, `q` hides the second's name, and
    // where the first takes none its own name names it.
    for q in [
        "SELECT sum(p.id) FROM s.p p JOIN s.p q ON q.id = p.id",
        "SELECT sum(q.id) FROM s.p p JOIN s.p q ON q.id = p.id",
        "SELECT sum(p.id) FROM s.p JOIN s.p q ON q.id = p.id",
        "SELECT sum(p.id) FROM s.p, s.p q WHERE q.id = p.id",
    ] {
        let (b, round) = Snail::open(&path).unwrap().ask(q, None).unwrap();
        weather::exact(q, &round);
        assert_eq!(one(&b), want, "{q}");
    }
    // A name an alias hides names nothing.
    let e = Snail::open(&path)
        .unwrap()
        .ask(
            "SELECT sum(p.id) FROM s.p a JOIN s.p b ON b.id = a.id",
            None,
        )
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("missing FROM-clause entry for table \"p\""),
        "{e}"
    );
}

/// A subquery's DISTINCT asked while its step's FROM holds the room: each pass over the parts it
/// wrote holds what they were cut to hold, so a larger room never writes more.
#[test]
fn a_distinct_s_passes_past_the_room_hold_the_parts_they_read_back() {
    let path = owned("passes");
    let dir = spill_dir("passes");
    let q = "SELECT count(*) FROM s.p p WHERE NOT EXISTS (SELECT 1 FROM (SELECT DISTINCT owner, at \
             FROM s.p) l WHERE l.owner = p.owner AND l.at = p.at)";
    let mut written = Vec::new();
    for room in [32u64 << 10, 64 << 10, 128 << 10] {
        let mut snail = Snail::open(&path).unwrap();
        snail.size_rounds(Sizes::of(room).in_dir(&dir));
        let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
        assert_eq!(one(&b), 0, "{q} in {room}");
        assert!(round.spill_pages_written > 0, "{q} in {room}: {round:?}");
        written.push(round.spill_pages_written);
    }
    assert!(written.windows(2).all(|w| w[1] <= w[0]), "{q}: {written:?}");
}

#[test]
fn a_join_past_the_room_is_bounded_from_its_directories_and_reads_no_page_twice() {
    // Owners, their purchases, and each purchase again by its id: the sides the join would hold
    // priced from their directories before a column page is read. Within the room one round; past
    // a room of 64 KiB the round stops before any column page and the pipeline reads the question
    // once: the same 194 column pages read and 64 held (the second purchases the first's), where the
    // round stopping after the owners read their 2 pages twice (2026-12-07).
    let path = owned("d3");
    let dir = spill_dir("d3");
    let q = "SELECT count(*), sum(b.at)::bigint FROM s.o o JOIN s.p a ON a.owner = o.k JOIN s.p b ON b.id = a.id";
    let at: i64 = (0..PURCHASES).map(|i| PURCHASES - i).sum();
    for room in [128u64 << 20, 64 << 10] {
        let (rows, round) = past_room(&path, &dir, room, q);
        assert_eq!(rows, vec![vec![PURCHASES, at]], "{q}");
        // Without `standalone` no page is held between rounds: past the room the pages it cannot
        // keep are read again.
        match cfg!(feature = "standalone") || room > 1 << 20 {
            true => assert_eq!(
                (round.column_pages_read, round.column_pages_held),
                (194, 64),
                "{room}: {round:?}"
            ),
            false => assert_eq!(
                round.column_pages_read + round.column_pages_held,
                258,
                "{room}: {round:?}"
            ),
        }
        assert_eq!(round.reads.len() > 1, room < 1 << 20, "{room}: {round:?}");
        // In files of 64 pages the directories lie in more pages, 20 read.
        if room > 1 << 20 {
            let directory = if weather::span() >= 128 { 17 } else { 20 };
            assert_eq!(round.directory_pages, directory, "{round:?}");
        }
    }
}

#[test]
fn a_join_whose_met_rows_pass_the_room_stops_before_it_reads_a_page() {
    // The same three tables in 768 KiB, which their sides fit and the rows they meet in do not: the
    // owners and their purchases priced at what they hold, their 16,384 rows met (each purchase meets
    // one owner, the owners' key unique) and the index the purchases by id are met through priced
    // with them, so the round stops before any column page and the pipeline reads the question once:
    // 194 column pages read and 64 held, as in a room that holds it all. Priced without the rows met,
    // the round stops past its first tables and holds all 194 (2026-12-08).
    let path = owned("d3-met");
    let dir = spill_dir("d3-met");
    let q = "SELECT count(*), sum(b.at)::bigint FROM s.o o JOIN s.p a ON a.owner = o.k JOIN s.p b ON b.id = a.id";
    let at: i64 = (0..PURCHASES).map(|i| PURCHASES - i).sum();
    let (rows, round) = past_room(&path, &dir, 768 << 10, q);
    assert_eq!(rows, vec![vec![PURCHASES, at]], "{q}");
    // Without `standalone` no page is held between rounds: the pages the room cannot keep beside
    // the rows met are read again.
    #[cfg(feature = "standalone")]
    assert_eq!((round.column_pages_read, round.column_pages_held), (194, 64), "{round:?}");
    #[cfg(not(feature = "standalone"))]
    assert_eq!(round.column_pages_read + round.column_pages_held, 258, "{round:?}");
    assert!(round.reads.len() > 1, "{round:?}");
}
