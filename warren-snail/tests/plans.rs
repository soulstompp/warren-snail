//! What a read's plan holds counts in its round's room: a block read whole is priced from its entry
//! and its map read once, when the block comes; a block read in part keeps its map's pages while the
//! room lets it and reads them again when it is reached, the pages read again known before any column
//! page is read.

mod weather;

use warren_snail::catalog::Catalog;
use warren_snail::read::{Round, Snail};
use warren_snail::room::Sizes;
use warren_snail::values::{push_datum, Values};
use warren_snail::write::{Rows, Written};
use weather::{exact, fresh, tmp, write};

const DDL: &str = "CREATE SCHEMA s; CREATE TABLE s.a (id bigint NOT NULL, PRIMARY KEY (id));\n\
     CREATE TABLE s.b (id bigint NOT NULL, a_id bigint NOT NULL, v bigint NOT NULL, \
     PRIMARY KEY (id)); CREATE INDEX b_a ON s.b (a_id, id) INCLUDE (v);";

const N: i64 = 1 << 18;

fn int_rows(catalog: &Catalog, table: &str, row: impl Fn(i64, usize) -> i64, n: i64) -> Rows {
    let t = catalog.table(table).unwrap();
    Rows {
        columns: t
            .columns
            .iter()
            .enumerate()
            .map(|(c, col)| {
                let mut v = Values::new(col.ty);
                for i in 0..n {
                    push_datum(
                        &mut v,
                        &warren_snail::composed::scalar_in(col.ty, &row(i, c).to_string()).unwrap(),
                    );
                }
                v
            })
            .collect(),
    }
}

/// A snail of 2^18 rows on 64 keys; and what writing it wrote of each order.
fn shop(name: &str) -> (std::path::PathBuf, Vec<Written>) {
    let path = tmp(&format!("plans-{name}.snail"));
    let catalog = Catalog::parse(DDL).unwrap();
    let a = int_rows(&catalog, "s.a", |i, _| i, 64);
    let b = int_rows(
        &catalog,
        "s.b",
        |i, c| match c {
            0 => i,
            1 => i % 64,
            _ => N - i,
        },
        N,
    );
    let written = write(&path, &catalog, &[("s.a".into(), a), ("s.b".into(), b)]).unwrap();
    (path, written)
}

fn whole_pages_read(snail: &Snail, before: u64, r: &Round) {
    assert_eq!(
        snail.pages_read() - before,
        r.pages_at_start + r.directory_pages - r.directory_pages_held + r.column_pages_read,
        "{r:?}"
    );
}

#[test]
fn a_whole_read_is_priced_from_its_entries_and_reads_each_map_once_as_its_block_comes() {
    let (path, written) = shop("whole");
    let w = written.iter().find(|w| w.order == "b_pkey").unwrap();
    let q = "SELECT b.id, b.v FROM s.b b";
    let snail = fresh(&path);
    let before = snail.pages_read();
    let price = snail.price(q, Some("b_pkey")).unwrap();
    // Priced, it reads the directory above its maps and none of them, and knows the pages of each.
    assert_eq!(price.directory_pages, w.index_pages, "{price:?}");
    assert_eq!(price.map_pages, w.map_pages, "{price:?}");
    assert_eq!(snail.pages_read() - before, w.index_pages);
    let mut snail = fresh(&path);
    let before = snail.pages_read();
    let (b, r) = snail.ask(q, Some("b_pkey")).unwrap();
    exact(q, &r);
    assert_eq!(b.num_rows() as i64, N);
    assert_eq!(r.directory_pages, w.index_pages + w.map_pages, "{r:?}");
    whole_pages_read(&snail, before, &r);
    // At any room: a whole read holds no map to read it again.
    let mut snail = fresh(&path);
    snail.size_rounds(Sizes::of(4096));
    let (_, small) = snail.ask(q, Some("b_pkey")).unwrap();
    exact(q, &small);
    assert_eq!(small.directory_pages, r.directory_pages, "{small:?}");
}

#[test]
fn an_order_read_whole_that_loses_reads_no_map() {
    // Two orders hold what the question reads, each whole: the one left out reads none of its maps.
    let (path, written) = shop("loses");
    let index = |name: &str| written.iter().find(|w| w.order == name).unwrap();
    let q = "SELECT b.id, b.v, b.a_id FROM s.b b";
    let mut snail = fresh(&path);
    let (_, r) = snail.ask(q, None).unwrap();
    exact(q, &r);
    assert_eq!(r.served.len(), 2, "{r:?}");
    let read = index(&r.order);
    let other = r.consulted.iter().find(|c| c.order != r.order).unwrap();
    let other_written = index(&other.order);
    assert!(other.directory_pages <= other_written.index_pages, "{r:?}");
    assert_eq!(
        r.directory_pages,
        other.directory_pages + read.index_pages + read.map_pages,
        "{r:?}"
    );
}

const KEPT: &str = "SELECT a.id AS c1, b.id AS c2, b.v AS c3 FROM s.a a \
                    JOIN s.b b ON b.a_id = a.id WHERE a.id < 8";

#[test]
fn within_the_room_a_read_in_part_reads_its_maps_once() {
    let (path, _) = shop("within");
    let mut snail = fresh(&path);
    let before = snail.pages_read();
    let (b, r) = snail.ask(KEPT, None).unwrap();
    exact(KEPT, &r);
    assert_eq!(b.num_rows() as i64, N / 8);
    whole_pages_read(&snail, before, &r);
}

#[test]
fn past_the_room_a_read_in_part_lets_its_maps_go_and_reads_them_again_when_it_reaches_them() {
    let (path, _) = shop("past");
    let mut big = fresh(&path);
    let (answer, whole) = big.ask(KEPT, None).unwrap();
    exact(KEPT, &whole);
    // Room for two map pages in a plan: a quarter of 32 KiB.
    let mut snail = fresh(&path);
    snail.size_rounds(Sizes::of(32 << 10));
    let before = snail.pages_read();
    let (b, small) = snail.ask(KEPT, None).unwrap();
    exact(KEPT, &small);
    assert_eq!(b.num_rows(), answer.num_rows());
    assert_eq!(
        (
            small.order.as_str(),
            small.column_pages_predicted,
            small.blocks_read
        ),
        (
            whole.order.as_str(),
            whole.column_pages_predicted,
            whole.blocks_read
        ),
        "{small:?}"
    );
    // Each read again is known before it is read, counted among the directory pages, and read from
    // the file past what the round keeps.
    assert!(
        small.directory_pages > whole.directory_pages,
        "{small:?} {whole:?}"
    );
    assert_eq!(small.directory_pages, small.directory_pages_predicted);
    whole_pages_read(&snail, before, &small);
    // Given half that room, more of the maps a block read in part are read twice.
    let mut half = fresh(&path);
    half.size_rounds(Sizes::of(16 << 10));
    let (_, r) = half.ask(KEPT, None).unwrap();
    exact(KEPT, &r);
    assert_eq!(r.order, whole.order, "{r:?}");
    assert!(r.entries_may > 0, "{r:?}");
    assert!(r.directory_pages > small.directory_pages, "{r:?}");
    // Given a room of nothing, no table is kept to another's keys: the two are met along their
    // orders, a block of each held, the same answer, `b`'s blocks past `a`'s last key left unread.
    let mut none = fresh(&path);
    none.size_rounds(Sizes::of(0));
    let (b, r) = none.ask(KEPT, None).unwrap();
    assert_eq!(b.num_rows(), answer.num_rows());
    assert_eq!(r.order, whole.order, "{r:?}");
    assert!(r.column_pages_unread > 0, "{r:?}");
    assert_eq!(whole.column_pages_unread, 0, "{whole:?}");
}

#[test]
fn a_sample_reads_the_maps_of_the_blocks_its_rows_lie_in() {
    let (path, _) = shop("sample");
    let q = "SELECT b.id, b.v FROM s.b b";
    let snail = fresh(&path);
    let before = snail.pages_read();
    let (mut scan, live) = snail
        .sample(q, 30, &mut {
            let mut x = 0.25f64;
            move || {
                x = (x * 1.618_033_988_749).fract();
                x
            }
        })
        .unwrap();
    assert_eq!(live as i64, N);
    let mut rows = 0;
    while let Some(b) = snail.next_block(&mut scan).unwrap() {
        rows += b.num_rows();
    }
    let r = scan.round();
    assert_eq!(rows, 30);
    assert_eq!(r.directory_pages, r.directory_pages_predicted, "{r:?}");
    assert_eq!(r.column_pages_read, r.column_pages_predicted, "{r:?}");
    assert_eq!(
        snail.pages_read() - before,
        r.directory_pages + r.column_pages_read,
        "{r:?}"
    );
}

#[test]
fn a_plan_counts_in_the_most_a_round_holds() {
    let (path, _) = shop("counted");
    // A greatest value keeps one row of every block it reads whole, and holds its plan beside it.
    let q = "SELECT max(b.v) FROM s.b b";
    let mut snail = fresh(&path);
    let (b, r) = snail.ask(q, Some("b_pkey")).unwrap();
    exact(q, &r);
    assert_eq!(b.num_rows(), 1);
    assert!(r.blocks_read >= 256, "{r:?}");
    assert!(r.bytes_held >= r.blocks_read * 32, "{r:?}");
}

#[test]
fn a_scan_handed_out_a_block_at_a_time_keeps_its_plan_to_the_room_its_snail_gives() {
    let (path, written) = shop("scan");
    let w = written.iter().find(|w| w.order == "b_pkey").unwrap();
    let q = "SELECT b.id FROM s.b b";
    let mut snail = fresh(&path);
    snail.size_rounds(Sizes::of(4096));
    let before = snail.pages_read();
    let mut scan = snail.scan(q, Some("b_pkey")).unwrap();
    let mut rows = 0;
    while let Some(b) = snail.next_block(&mut scan).unwrap() {
        rows += b.num_rows() as i64;
    }
    let r = scan.round();
    assert_eq!(rows, N);
    assert_eq!(r.directory_pages, w.index_pages + w.map_pages, "{r:?}");
    assert_eq!(r.directory_pages, r.directory_pages_predicted, "{r:?}");
    assert_eq!(r.column_pages_read, r.column_pages_predicted, "{r:?}");
    assert_eq!(
        snail.pages_read() - before,
        r.directory_pages + r.column_pages_read
    );
}

#[test]
#[cfg(feature = "standalone")]
fn a_writer_s_whole_read_reads_each_map_for_what_its_dead_rows_waste() {
    let (path, _) = shop("pruned");
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("DELETE FROM s.b WHERE id < 2048").unwrap();
    drop(w);
    // Nothing held: the writer's first read, read whole, finds what the deletes wasted, and its next
    // commit prunes it.
    let mut w = Snail::open_writing(&path).unwrap();
    let q = "SELECT b.id FROM s.b b";
    let (b, r) = w.ask(q, Some("b_pkey")).unwrap();
    exact(q, &r);
    assert_eq!(b.num_rows() as i64, N - 2048);
    let d = w
        .execute(&format!("DELETE FROM s.b WHERE id = {}", N - 1))
        .unwrap();
    assert!(d.blocks_pruned >= 1, "{d:?}");
}

/// A first table whose round holds its alike rows as one, counted, is priced at the distinct values
/// of the columns it keeps, as its directory counts them, before it reads: `b`'s 4,096 rows are held
/// as their 64 `a_id`s, so from a room of 8 KiB the round reads `b` by its own conditions and keeps
/// `a` to its keys, never both along their orders.
#[test]
fn a_first_table_holding_alike_rows_as_one_is_priced_at_their_distinct_values() {
    let (path, _) = shop("alike");
    let q = "SELECT a.id, count(*) FROM s.b b JOIN s.a a ON a.id = b.a_id WHERE b.id < 4096 \
             GROUP BY a.id";
    let mut snail = fresh(&path);
    let (want, all) = snail.ask(q, None).unwrap();
    assert_eq!(want.num_rows(), 64);
    assert_eq!(all.order, "b_pkey+a_pkey", "{all:?}");
    assert_eq!(all.column_pages_predicted, 17, "{all:?}");
    for room in [8u64 << 10, 64 << 10, 192 << 10] {
        let mut snail = fresh(&path);
        snail.size_rounds(Sizes::of(room));
        let (b, r) = snail.ask(q, None).unwrap();
        assert_eq!(b, want, "in {room}");
        assert_eq!(r.order, all.order, "in {room}: {r:?}");
        assert_eq!(r.column_pages_predicted, 17, "in {room}: {r:?}");
    }
}

/// A round turned to the merge meets a first table it holds as alike rows counted as it holds them,
/// each row standing for its count: in 4 KiB the round reads `b`, holds its 4,096 rows as their 64
/// `a_id`s, passes the room and turns to the merge, which meets those 64 with `a` along `a_pkey`,
/// `b` read once, as in every room from 8 KiB, where it read `b` again along `b_a`.
#[test]
fn a_round_turned_to_the_merge_meets_a_first_table_held_as_alike_rows_as_it_holds_them() {
    let (path, _) = shop("alike-merged");
    let q = "SELECT a.id, count(*) FROM s.b b JOIN s.a a ON a.id = b.a_id WHERE b.id < 4096 \
             GROUP BY a.id ORDER BY a.id";
    let mut snail = fresh(&path);
    let (want, all) = snail.ask(q, None).unwrap();
    assert_eq!(want.num_rows(), 64);
    assert_eq!(all.column_pages_read, 17, "{all:?}");
    let mut snail = fresh(&path);
    snail.size_rounds(Sizes::of(4 << 10));
    let (b, r) = snail.ask(q, None).unwrap();
    assert_eq!(b, want);
    assert_eq!(r.order, "b_pkey+a_pkey", "{r:?}");
    assert_eq!((r.column_pages_predicted, r.column_pages_read), (17, 17), "{r:?}");
}
