//! A statement's or a transaction's staged pages: held in memory while they fit the room, past it
//! written to fresh pages of the snail's own file before the commit, named only when its root is.
#![cfg(feature = "standalone")]

mod weather;

use warren_snail::read::Snail;
use warren_snail::room::{Sizes, ROUND_BYTES};
use weather::*;

const ROWS: i64 = 20_000;
const SMALL_ROOM: u64 = 64 << 10;

fn rows(from: i64, to: i64) -> String {
    format!(
        "INSERT INTO weather.stations (network_id, station_no, name) \
         SELECT 9400, g, 'Faro ' || g FROM generate_series({from}, {to}) g"
    )
}

fn stations(s: &mut Snail) -> i64 {
    one(&s.ask("SELECT count(*) FROM weather.stations s WHERE s.network_id = 9400", None).unwrap().0)
}

/// One statement inserting every row, or a transaction of twenty statements: the most bytes of
/// staged pages held in memory, the most the last round held, and the pages its commit wrote.
fn measured(name: &str, room: u64, transaction: bool) -> (u64, u64, u64) {
    let path = snail(name, &sample(200));
    let mut w = Snail::open_writing(&path).unwrap();
    w.size_rounds(Sizes::of(room));
    let written = if transaction {
        w.execute("BEGIN").unwrap();
        let (mut most, mut written) = (0, 0);
        for k in 0..20 {
            written += w.execute(&rows(k * 1_000 + 1, (k + 1) * 1_000)).unwrap().pages_written;
            most = most.max(w.held_most().1);
        }
        written += w.execute("COMMIT").unwrap().pages_written;
        let (staged, _) = w.held_most();
        assert_eq!(stations(&mut w), ROWS);
        return (staged, most, written);
    } else {
        w.execute(&rows(1, ROWS)).unwrap().pages_written
    };
    let (staged, held) = w.held_most();
    assert_eq!(stations(&mut w), ROWS);
    (staged, held, written)
}

#[test]
fn staged_pages_past_the_room_go_to_the_file_and_memory_holds_only_the_room() {
    let mut seen = Vec::new();
    for (room, label) in [(ROUND_BYTES, "default"), (SMALL_ROOM, "64k"), (4 * SMALL_ROOM, "256k"), (16 * SMALL_ROOM, "1m")] {
        for transaction in [false, true] {
            let name = format!("staged-{label}-{}", if transaction { "tx" } else { "one" });
            let (staged, held, written) = measured(&name, room, transaction);
            eprintln!(
                "room {label} {}: staged most {staged} bytes, room most {held}, pages written {written}",
                if transaction { "transaction" } else { "statement" }
            );
            seen.push((staged, written));
            if room == SMALL_ROOM {
                assert!(staged <= room, "{name}: {staged} bytes staged in memory");
                assert!(held <= room + 16 * 4096, "{name}: {held} bytes held");
            }
        }
    }
    // Within the room every page is held; past it each lies where it is written, the clock sweep
    // choosing which goes among a block's column pages and the page maps naming only pages in the
    // file, which the commit names where they lie; the pages its commit writes anew held. A
    // transaction drops the pages its later statements replace as each ends, those still in memory
    // never written; past the room many went to the file before they were replaced
    // (`ledgers/costs.md`, Y3, Y6, Y7, Y8). A block written whole packs its map with the commit's
    // others (Y22 item 2): 346, 349, 345, 753, 340, 400, 337 and 337 before. In files of 64 pages a
    // commit of pages held in memory writes more: 322, 324, 321 and 319.
    let (a, b, c, d) = if span() >= 128 { (315, 318, 315, 318) } else { (322, 324, 321, 319) };
    assert_eq!(
        seen,
        [
            (1_409_024, a),
            (1_519_616, b),
            (65_536, 344),
            (65_536, 753),
            (262_144, 335),
            (262_144, 397),
            (1_048_576, c),
            (1_048_576, d)
        ]
    );
}

fn count(s: &mut Snail) -> i64 {
    stations(s)
}

#[test]
fn a_savepoint_and_a_rollback_free_the_pages_staged_in_the_file() {
    for room in [ROUND_BYTES, SMALL_ROOM] {
        rolled_back(room);
    }
}

fn rolled_back(room: u64) {
    let path = snail(&format!("staged-savepoint-{room}"), &sample(200));
    let mut w = Snail::open_writing(&path).unwrap();
    w.size_rounds(Sizes::of(room));
    w.execute("BEGIN").unwrap();
    w.execute(&rows(1, 5_000)).unwrap();
    w.execute("SAVEPOINT a").unwrap();
    w.execute(&rows(5_001, 10_000)).unwrap();
    assert_eq!(count(&mut w), 10_000);
    w.execute("ROLLBACK TO a").unwrap();
    assert_eq!(count(&mut w), 5_000);
    w.execute(&rows(10_001, 12_000)).unwrap();
    assert_eq!(count(&mut w), 7_000);
    w.execute("COMMIT").unwrap();
    assert_eq!(count(&mut w), 7_000);
    let whole = Snail::open(&path).unwrap().census().map_err(|e| format!("room {room}: {e}")).unwrap();
    // A transaction rolled back lets go of the pages it took, and the next commit takes them.
    w.execute("BEGIN").unwrap();
    w.execute(&rows(20_001, 30_000)).unwrap();
    w.execute("ROLLBACK").unwrap();
    w.execute(&rows(30_001, 30_010)).unwrap();
    assert_eq!(count(&mut w), 7_010);
    let after = Snail::open(&path).unwrap().census().unwrap();
    assert!(
        after.named + after.free + after.waiting <= whole.named + whole.free + whole.waiting + 64,
        "{whole:?} {after:?}"
    );
}

#[test]
fn pages_another_writer_took_are_passed_over_and_freed_once_it_is_gone() {
    let path = snail("staged-lent", &sample(200));
    let mut a = Snail::open_writing(&path).unwrap();
    a.size_rounds(Sizes::of(SMALL_ROOM));
    a.execute("BEGIN").unwrap();
    a.execute(&rows(1, 10_000)).unwrap();
    // Another writer commits past the pages the first took, and the first reads its own rows.
    let mut b = Snail::open_writing(&path).unwrap();
    b.execute(READING_1)
        .unwrap();
    assert_eq!(count(&mut a), 10_000);
    let lent = Snail::open(&path).unwrap().census().unwrap();
    // The first stops between its pages and its root, and is gone: the next commit counts the
    // pages it took, which no root names, free.
    a.stop_at(Some(warren_snail::file::Stop::BeforeRoot));
    assert!(a.execute("COMMIT").is_err());
    drop(a);
    b.execute(READING_2)
        .unwrap();
    let freed = Snail::open(&path).unwrap().census().unwrap();
    assert_eq!(count(&mut b), 0);
    assert!(freed.free >= lent.free + 64, "{lent:?} {freed:?}");
}

const READING_1: &str = "INSERT INTO weather.readings (reading_id, network_id, station_no, feed, observed_at) \
                         VALUES (900001, 9401, 1, 'f', '2020-01-01 00:00:00+00')";
const READING_2: &str = "INSERT INTO weather.readings (reading_id, network_id, station_no, feed, observed_at) \
                         VALUES (900002, 9401, 2, 'f', '2020-01-02 00:00:00+00')";

#[test]
fn a_file_no_path_names_takes_its_staged_pages_past_the_room_through_its_descriptor() {
    // A file removed as it is open, as a session's TEMP file is; in one file, and past one, its
    // further files named from its own path.
    for span in [span(), 64] {
        let path = snail_spanned(&format!("staged-unnamed-{span}"), &sample(200), span);
        let mut w = Snail::open_writing(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        w.size_rounds(Sizes::of(SMALL_ROOM));
        w.execute("BEGIN").unwrap();
        for k in 0..4 {
            w.execute(&rows(k * 2_500 + 1, (k + 1) * 2_500)).unwrap();
        }
        w.execute("COMMIT").unwrap();
        let (staged, _) = w.held_most();
        assert!(staged <= SMALL_ROOM, "{staged} bytes staged in memory");
        assert_eq!(count(&mut w), 10_000);
        if span == 64 {
            assert!(files_of(&path).len() > 1);
        }
    }
}

#[test]
fn a_staged_page_read_back_from_the_file_is_counted_as_read_from_the_file() {
    let q = "SELECT sum(s.station_no) FROM weather.stations s WHERE s.network_id = 9400";
    let mut read = Vec::new();
    for room in [ROUND_BYTES, SMALL_ROOM] {
        let path = snail(&format!("staged-read-back-{room}"), &sample(200));
        let mut w = Snail::open_writing(&path).unwrap();
        w.size_rounds(Sizes::of(room));
        w.execute("BEGIN").unwrap();
        w.execute(&rows(1, 10_000)).unwrap();
        let d = w.execute(q).unwrap();
        assert_eq!(one(d.answer.as_ref().unwrap()), 50_005_000);
        read.push(d.pages_read);
        w.execute("COMMIT").unwrap();
    }
    eprintln!("staged read back: pages read {read:?} (128 MiB, 64 KiB)");
    // Held in memory its own pages are found held; past the room they lie in the file.
    assert!(read[1] > read[0], "{read:?}");
}

// A serializable transaction declaring and writing past the room keeps memory to the room: its
// snapshot, taken under its file's turn, comes before any page it stages (O243).
#[test]
fn a_serializable_snapshot_past_the_room_stages_under_its_turn_within_the_room() {
    let path = snail("staged-serializable", &sample(200));
    let mut w = Snail::open_writing(&path).unwrap();
    w.size_rounds(Sizes::of(SMALL_ROOM));
    w.execute(&rows(1, 10_000)).unwrap();
    w.execute("BEGIN ISOLATION LEVEL SERIALIZABLE").unwrap();
    w.execute("CREATE INDEX stations_name ON weather.stations (name)").unwrap();
    assert_eq!(count(&mut w), 10_000);
    w.execute(&rows(10_001, 11_000)).unwrap();
    w.execute("COMMIT").unwrap();
    let (staged, _) = w.held_most();
    assert!(staged <= SMALL_ROOM, "{staged} bytes staged in memory");
    assert_eq!(count(&mut w), 11_000);
    Snail::open(&path).unwrap().census().unwrap();
}

// A round of a transaction reading its own staged blocks where past the room they lie in the file
// reads, read by read, the pages it predicted, those still in memory held (R559's round).
#[test]
fn a_round_reading_its_own_staged_blocks_from_the_file_reads_each_read_as_predicted() {
    let q = "SELECT sum(s.station_no) FROM weather.stations s WHERE s.network_id = 9400";
    let mut seen = Vec::new();
    for room in [ROUND_BYTES, SMALL_ROOM] {
        let path = snail(&format!("staged-round-{room}"), &sample(200));
        let mut w = Snail::open_writing(&path).unwrap();
        w.size_rounds(Sizes::of(room));
        w.execute("BEGIN").unwrap();
        w.execute(&rows(1, 10_000)).unwrap();
        let (b, round) = w.ask(q, None).unwrap();
        assert_eq!(one(&b), 50_005_000);
        // A round of one read is its own read.
        let reads = match round.reads.is_empty() {
            true => vec![round.clone()],
            false => round.reads.clone(),
        };
        let (mut predicted, mut held, mut read) = (0, 0, 0);
        for (i, r) in reads.iter().enumerate() {
            assert_eq!(r.directory_pages, r.directory_pages_predicted, "room {room}: read {i}: {r:?}");
            assert_eq!(
                r.column_pages_read,
                r.column_pages_predicted - r.column_pages_held,
                "room {room}: read {i}: {r:?}"
            );
            predicted += r.column_pages_predicted;
            held += r.column_pages_held;
            read += r.column_pages_read;
        }
        assert_eq!(
            (round.column_pages_predicted, round.column_pages_held, round.column_pages_read),
            (predicted, held, read),
            "room {room}"
        );
        seen.push((predicted, held, read));
        w.execute("COMMIT").unwrap();
    }
    eprintln!("a round of its own staged blocks: (predicted, held, read) {seen:?} (128 MiB, 64 KiB)");
    // Held in memory every page is found held; past the room some are read from the file.
    assert_eq!(seen[0].2, 0, "{seen:?}");
    assert!(seen[1].2 > 0, "{seen:?}");
}

// A statement that rewrites its table's orders row by row, an UPDATE whose value calls a body reading
// a relation, drops each page it staged and replaced itself as the newer copy replaces it: past the
// room no such page goes to the file (`ledgers/costs.md`, Y10 item 2, R560).
#[test]
fn a_statement_drops_the_pages_it_staged_and_replaced_itself_at_once() {
    let mut seen = Vec::new();
    for room in [ROUND_BYTES, SMALL_ROOM] {
        let path = snail(&format!("staged-replaced-{room}"), &sample(200));
        let mut w = Snail::open_writing(&path).unwrap();
        w.size_rounds(Sizes::of(room));
        w.execute(&rows(1, 2_000)).unwrap();
        w.execute(
            "CREATE FUNCTION weather.top_no() RETURNS integer LANGUAGE sql \
             AS 'SELECT max(s.station_no) FROM weather.stations s'",
        )
        .unwrap();
        let d = w
            .execute(
                "UPDATE weather.stations s SET name = s.name || weather.top_no() \
                 WHERE s.network_id = 9400 AND s.station_no <= 300",
            )
            .unwrap();
        assert_eq!(d.rows, 300);
        // 18.6's: each of the 300 names ends in 2000.
        let q = "SELECT count(*) FROM weather.stations s \
                 WHERE s.network_id = 9400 AND s.name = 'Faro ' || s.station_no || '2000'";
        assert_eq!(one(&w.ask(q, None).unwrap().0), 300);
        let (staged, _) = w.held_most();
        seen.push((staged, d.pages_written));
        assert_eq!(count(&mut w), 2_000);
        Snail::open(&path).unwrap().census().unwrap();
    }
    eprintln!("a statement rewriting its orders row by row: (staged most, pages written) {seen:?} (128 MiB, 64 KiB)");
    // Dropped at the statement's end instead, 128 MiB held 14,848,000 bytes and 64 KiB wrote 3,620
    // pages; past the room those the clock sweep sent before their replacement stay written.
    // Each page map keeps the turn its dead rows died at (`ledgers/costs.md`, Y13 item 3): 4 pages
    // more past the room than the 835 written before. Its rows are held a chunk at a time and put
    // together, the call reading no column they change (`ledgers/costs.md`, Y22 item 1): put one at
    // a time past the room, 839. Its maps written whole at the commit packed (Y22 item 2): 21 and
    // 39 before.
    assert_eq!(seen, [(122_880, 19), (65_536, 36)]);
}

#[test]
fn a_row_whose_call_reads_a_column_the_rows_held_before_it_changed_reads_them_written() {
    for room in [ROUND_BYTES, SMALL_ROOM] {
        let path = snail(&format!("staged-seen-{room}"), &sample(200));
        let mut w = Snail::open_writing(&path).unwrap();
        w.size_rounds(Sizes::of(room));
        w.execute(&rows(1, 2_000)).unwrap();
        w.execute(
            "CREATE FUNCTION weather.first_names() RETURNS bigint LANGUAGE sql \
             AS 'SELECT sum(length(s.name)) FROM weather.stations s \
                 WHERE s.network_id = 9400 AND s.station_no <= 5'",
        )
        .unwrap();
        let d = w
            .execute(
                "UPDATE weather.stations s SET name = s.name || weather.first_names() \
                 WHERE s.network_id = 9400 AND s.station_no <= 5",
            )
            .unwrap();
        assert_eq!(d.rows, 5);
        let q = "SELECT string_agg(s.name, ',' ORDER BY s.station_no) FROM weather.stations s \
                 WHERE s.network_id = 9400 AND s.station_no <= 6";
        let (b, _) = w.ask(q, None).unwrap();
        // 18.6's: each row's call reads the names the rows before it were set to.
        assert_eq!(
            texts(b.column(0).as_ref()),
            [Some("Faro 130,Faro 232,Faro 334,Faro 436,Faro 538,Faro 6".to_string())],
            "{room}"
        );
        assert_eq!(count(&mut w), 2_000);
        Snail::open(&path).unwrap().census().unwrap();
    }
}

/// A snail of 2,000 stations, `weather.kept` holding every third `no` from 1, and the functions
/// the row-by-row writes below call: `top_no()` and `left_n()` reading the stations, `is_kept(n)`
/// reading `kept` alone.
fn called(name: &str, room: u64) -> (std::path::PathBuf, Snail) {
    let path = snail(name, &sample(200));
    let mut w = Snail::open_writing(&path).unwrap();
    w.size_rounds(Sizes::of(room));
    w.execute(&rows(1, 2_000)).unwrap();
    for s in [
        "CREATE TABLE weather.kept (no integer PRIMARY KEY)",
        "INSERT INTO weather.kept SELECT g FROM generate_series(1, 2000, 3) g",
        "CREATE FUNCTION weather.top_no() RETURNS integer LANGUAGE sql \
         AS 'SELECT max(s.station_no) FROM weather.stations s'",
        "CREATE FUNCTION weather.left_n() RETURNS bigint LANGUAGE sql \
         AS 'SELECT count(1) FROM weather.stations s WHERE s.network_id = 9400'",
        "CREATE FUNCTION weather.is_kept(n integer) RETURNS boolean LANGUAGE sql \
         AS 'SELECT EXISTS (SELECT 1 FROM weather.kept k WHERE k.no = n)'",
    ] {
        w.execute(s).unwrap();
    }
    (path, w)
}

/// A VALUES list of 300 stations from 2001, each named by `call` of its own number less 2000.
fn values_calling(call: &str) -> String {
    let rows: Vec<String> = (1..=300)
        .map(|i| format!("(9400, {}, '{call} ' || weather.{call}({i}))", 2000 + i))
        .collect();
    format!("INSERT INTO weather.stations VALUES {}", rows.join(", "))
}

// A DELETE whose WHERE calls a VOLATILE body reading another table, and a VALUES list whose rows
// do, hold their rows a chunk at a time and put them together: no row's call reads the table.
#[test]
fn a_delete_and_a_values_list_whose_calls_read_another_table_write_their_rows_together() {
    let mut seen = Vec::new();
    for room in [ROUND_BYTES, SMALL_ROOM] {
        let (path, mut w) = called(&format!("staged-other-{room}"), room);
        let d = w
            .execute(
                "DELETE FROM weather.stations s WHERE s.network_id = 9400 \
                 AND NOT weather.is_kept(s.station_no)",
            )
            .unwrap();
        let (_, d_room) = w.held_most();
        // 18.6's: 1,333 deleted, 667 left.
        assert_eq!(d.rows, 1_333);
        assert_eq!(count(&mut w), 667);
        let v = w.execute(&values_calling("is_kept")).unwrap();
        let (_, v_room) = w.held_most();
        assert_eq!(v.rows, 300);
        // 18.6's: of the 300, the 100 whose number less 2000 is kept are named 'is_kept true'.
        let q = "SELECT count(*) FROM weather.stations s WHERE s.network_id = 9400 \
                 AND s.name = 'is_kept true' AND (s.station_no - 2000) % 3 = 1";
        assert_eq!(one(&w.ask(q, None).unwrap().0), 100);
        assert_eq!(count(&mut w), 967);
        seen.push((d.pages_written, d_room, v.pages_written, v_room));
        Snail::open(&path).unwrap().census().unwrap();
    }
    eprintln!("a DELETE, then a VALUES list, calling a body reading another table: (pages written, the room's most) each {seen:?} (128 MiB, 64 KiB)");
    // Row by row, the DELETE wrote 8 pages at both rooms and the VALUES list 21 and 806: its rows
    // are now held a chunk at a time and put together (`ledgers/costs.md`, Y23 item 1).
    assert_eq!(seen, [(8, 36_864, 21, 147_456), (8, 36_864, 37, 65_536)]);
}

// A DELETE whose WHERE calls a VOLATILE body reading the table, and a VALUES list whose rows do:
// each row's call reads the rows the rows before it deleted or inserted.
#[test]
fn a_delete_and_a_values_list_whose_calls_read_the_table_read_the_rows_written_before_each() {
    let mut seen = Vec::new();
    for room in [ROUND_BYTES, SMALL_ROOM] {
        let (path, mut w) = called(&format!("staged-own-{room}"), room);
        let d = w
            .execute(
                "DELETE FROM weather.stations s WHERE s.network_id = 9400 \
                 AND s.station_no <= 300 AND weather.left_n() > 1900",
            )
            .unwrap();
        let (_, d_room) = w.held_most();
        // 18.6's: 100 deleted, the stations from 101 left.
        assert_eq!(d.rows, 100);
        let q = "SELECT min(s.station_no) FROM weather.stations s WHERE s.network_id = 9400";
        assert_eq!(one(&w.ask(q, None).unwrap().0), 101);
        let rows: Vec<String> = (1..=300)
            .map(|i| format!("(9400, {}, 'n ' || weather.top_no())", 2000 + i))
            .collect();
        let v = w
            .execute(&format!("INSERT INTO weather.stations VALUES {}", rows.join(", ")))
            .unwrap();
        let (_, v_room) = w.held_most();
        assert_eq!(v.rows, 300);
        // 18.6's: each row named by the greatest number before it.
        let q = "SELECT count(*) FROM weather.stations s WHERE s.network_id = 9400 \
                 AND s.station_no > 2000 AND s.name = 'n ' || (s.station_no - 1)";
        assert_eq!(one(&w.ask(q, None).unwrap().0), 300);
        seen.push((d.pages_written, d_room, v.pages_written, v_room));
        Snail::open(&path).unwrap().census().unwrap();
    }
    eprintln!("a DELETE, then a VALUES list, calling a body reading the table: (pages written, the room's most) each {seen:?} (128 MiB, 64 KiB)");
    // Each row put before the next, its call reading the table (`ledgers/costs.md`, Y23 item 1).
    assert_eq!(seen, [(5, 24_576, 33, 571_571), (5, 24_576, 191, 567_475)]);
}

/// An INSERT … SELECT of 300 stations from 2001, each named by `call`: of its own number less 2000
/// where `own`, else of nothing.
fn selected_calling(call: &str, own: bool) -> String {
    let arg = if own { "g" } else { "" };
    format!(
        "INSERT INTO weather.stations SELECT 9400, 2000 + g, '{call} ' || weather.{call}({arg}) \
         FROM (SELECT g::integer AS g FROM generate_series(1, 300) g) g"
    )
}

// An INSERT … SELECT whose select list calls a VOLATILE body reading another table holds its rows a
// chunk at a time and puts them together; one whose body reads the table puts each row before the
// next, each call reading the rows inserted before it.
#[test]
fn an_insert_select_whose_calls_read_another_table_writes_its_rows_together() {
    let mut seen = Vec::new();
    for room in [ROUND_BYTES, SMALL_ROOM] {
        let (path, mut w) = called(&format!("staged-selected-{room}"), room);
        let other = w.execute(&selected_calling("is_kept", true)).unwrap();
        let (_, other_room) = w.held_most();
        assert_eq!(other.rows, 300);
        // 18.6's: of the 300, the 100 whose number less 2000 is kept are named 'is_kept true'.
        let q = "SELECT count(*) FROM weather.stations s WHERE s.network_id = 9400 \
                 AND s.name = 'is_kept true' AND (s.station_no - 2000) % 3 = 1";
        assert_eq!(one(&w.ask(q, None).unwrap().0), 100);
        assert_eq!(count(&mut w), 2_300);
        w.execute("DELETE FROM weather.stations s WHERE s.network_id = 9400 AND s.station_no > 2000")
            .unwrap();
        let own = w.execute(&selected_calling("top_no", false)).unwrap();
        let (_, own_room) = w.held_most();
        assert_eq!(own.rows, 300);
        // 18.6's: each row named by the greatest number before it.
        let q = "SELECT count(*) FROM weather.stations s WHERE s.network_id = 9400 \
                 AND s.station_no > 2000 AND s.name = 'top_no ' || (s.station_no - 1)";
        assert_eq!(one(&w.ask(q, None).unwrap().0), 300);
        seen.push((other.pages_written, other_room, own.pages_written, own_room));
        Snail::open(&path).unwrap().census().unwrap();
    }
    eprintln!("an INSERT … SELECT calling a body reading another table, then the table: (pages written, the room's most) each {seen:?} (128 MiB, 64 KiB)");
    // Row by row, the first wrote 15 pages and 228 past the room: its rows are now held a chunk at
    // a time and put together (`ledgers/costs.md`, Y24 item 1). The second puts each row first.
    assert_eq!(seen, [(15, 111_544, 13, 593_171), (19, 62_392, 42, 589_075)]);
}

// An UPDATE whose WHERE calls a VOLATILE body reading another table holds its rows a chunk at a
// time and puts them together; one whose WHERE reads a column the held rows changed puts them
// first, each call reading the names set before it.
#[test]
fn an_update_whose_where_calls_read_another_table_writes_its_rows_together() {
    let mut seen = Vec::new();
    for room in [ROUND_BYTES, SMALL_ROOM] {
        let (path, mut w) = called(&format!("staged-where-{room}"), room);
        w.execute(
            "CREATE FUNCTION weather.first_names() RETURNS bigint LANGUAGE sql \
             AS 'SELECT sum(length(s.name)) FROM weather.stations s \
                 WHERE s.network_id = 9400 AND s.station_no <= 5'",
        )
        .unwrap();
        let u = w
            .execute(
                "UPDATE weather.stations s SET name = s.name || 'y' WHERE s.network_id = 9400 \
                 AND s.station_no <= 5 AND weather.first_names() < 32",
            )
            .unwrap();
        // 18.6's: each row's call reads the names the rows before it were set to.
        assert_eq!(u.rows, 2);
        let q = "SELECT string_agg(s.name, ',' ORDER BY s.station_no) FROM weather.stations s \
                 WHERE s.network_id = 9400 AND s.station_no <= 5";
        let (b, _) = w.ask(q, None).unwrap();
        assert_eq!(
            texts(b.column(0).as_ref()),
            [Some("Faro 1y,Faro 2y,Faro 3,Faro 4,Faro 5".to_string())],
            "{room}"
        );
        let d = w
            .execute(
                "UPDATE weather.stations s SET name = s.name || 'x' WHERE s.network_id = 9400 \
                 AND weather.is_kept(s.station_no)",
            )
            .unwrap();
        let (_, d_room) = w.held_most();
        // 18.6's: the 667 kept stations set, none other.
        assert_eq!(d.rows, 667);
        let q = "SELECT count(*) FROM weather.stations s WHERE s.network_id = 9400 \
                 AND s.name LIKE '%x' AND s.station_no % 3 = 1";
        assert_eq!(one(&w.ask(q, None).unwrap().0), 667);
        seen.push((d.pages_written, d_room));
        Snail::open(&path).unwrap().census().unwrap();
    }
    eprintln!("an UPDATE whose WHERE calls a body reading another table: (pages written, the room's most) each {seen:?} (128 MiB, 64 KiB)");
    // Row by row, it wrote 32 pages and 3,931 past the room: its rows are now held a chunk at a time
    // and put together (`ledgers/costs.md`, Y24 item 2).
    assert_eq!(seen, [(32, 306_433), (88, 65_963)]);
}

/// Statements putting several rows whose keys a row the table holds or a row before them holds, each
/// with the row 18.6 names (`ledgers/costs.md`, Y25 item 1): the first refused in the order the
/// statement makes its rows, on the index made first.
const SHARED_KEYS: [(&str, &str); 23] = [
    ("INSERT INTO weather.stations SELECT 9400, v, 'k' FROM unnest(ARRAY[2005, 2006, 1999, 1500, 2007]) v", "stations_pkey\"\nDETAIL:  Key (network_id, station_no)=(9400, 1999)"),
    ("INSERT INTO weather.stations SELECT 9400, v, 'k' FROM unnest(ARRAY[2005, 2009, 2007, 2009, 2005]) v", "stations_pkey\"\nDETAIL:  Key (network_id, station_no)=(9400, 2009)"),
    ("INSERT INTO weather.stations SELECT 9400, v, 'k' FROM unnest(ARRAY[2003, 2004, 2003, 10]) v", "stations_pkey\"\nDETAIL:  Key (network_id, station_no)=(9400, 2003)"),
    ("INSERT INTO weather.stations SELECT 9400, v, 'k' FROM unnest(ARRAY[2010, 1990, 2010]) v", "stations_pkey\"\nDETAIL:  Key (network_id, station_no)=(9400, 1990)"),
    ("INSERT INTO weather.stations VALUES (9400, 2005, 'a'), (9400, 2006, 'b'), (9400, 1999, 'c'), (9400, 1500, 'd'), (9400, 2007, 'e')", "stations_pkey\"\nDETAIL:  Key (network_id, station_no)=(9400, 1999)"),
    ("INSERT INTO weather.stations VALUES (9400, 2005, 'a'), (9400, 2009, 'b'), (9400, 2007, 'c'), (9400, 2009, 'd'), (9400, 2005, 'e')", "stations_pkey\"\nDETAIL:  Key (network_id, station_no)=(9400, 2009)"),
    ("INSERT INTO weather.stations VALUES (9400, 2002, 'a' || weather.is_kept(1)), (9400, 2003, 'b' || weather.is_kept(1)), (9400, 2002, 'c' || weather.is_kept(1)), (9400, 2001, 'd' || weather.is_kept(1)), (9400, 2001, 'e' || weather.is_kept(1))", "stations_pkey\"\nDETAIL:  Key (network_id, station_no)=(9400, 2002)"),
    ("INSERT INTO weather.stations VALUES (9400, 2008, 'a' || weather.is_kept(1)), (9400, 2003, 'b' || weather.is_kept(1)), (9400, 2004, 'c' || weather.is_kept(1)), (9400, 1777, 'd' || weather.is_kept(1)), (9400, 2003, 'e' || weather.is_kept(1))", "stations_pkey\"\nDETAIL:  Key (network_id, station_no)=(9400, 1777)"),
    ("INSERT INTO weather.stations SELECT 9400, CASE g WHEN 250 THEN 3010 WHEN 280 THEN 1500 ELSE 3000 + g END, 'k ' || weather.is_kept(g) FROM generate_series(1, 300) g", "stations_pkey\"\nDETAIL:  Key (network_id, station_no)=(9400, 3010)"),
    ("INSERT INTO weather.stations SELECT 9400, CASE g WHEN 250 THEN 3010 WHEN 280 THEN 1500 ELSE 3000 + g END, 'k' FROM generate_series(1, 300) g", "stations_pkey\"\nDETAIL:  Key (network_id, station_no)=(9400, 3010)"),
    ("INSERT INTO weather.stations SELECT 9400, v, 'n ' || weather.top_no() FROM unnest(ARRAY[2005, 2009, 2007, 2009, 1500]) v", "stations_pkey\"\nDETAIL:  Key (network_id, station_no)=(9400, 2009)"),
    ("INSERT INTO weather.stations VALUES (9400, 2005, 'a'), (9400, 2006, 'b'), (9400, 1999, 'c'), (9400, 1500, 'd') RETURNING station_no", "stations_pkey\"\nDETAIL:  Key (network_id, station_no)=(9400, 1999)"),
    ("INSERT INTO weather.pair VALUES (201, 250), (202, 260), (203, 50), (204, 250), (205, 10) ON CONFLICT (a) DO NOTHING", "pair_b_key\"\nDETAIL:  Key (b)=(50)"),
    ("INSERT INTO weather.pair VALUES (201, 250), (202, 260), (203, 270), (204, 260), (205, 10) ON CONFLICT (a) DO NOTHING", "pair_b_key\"\nDETAIL:  Key (b)=(260)"),
    ("INSERT INTO weather.pair VALUES (201, 250), (202, 260), (203, 50), (205, 10) ON CONFLICT (a) DO UPDATE SET c = 'u'", "pair_b_key\"\nDETAIL:  Key (b)=(50)"),
    ("INSERT INTO weather.pair VALUES (201, 250), (202, 260), (203, 50), (5, 270)", "pair_b_key\"\nDETAIL:  Key (b)=(50)"),
    ("INSERT INTO weather.pair VALUES (201, 250), (202, 260), (50, 280), (205, 5)", "pair_pkey\"\nDETAIL:  Key (a)=(50)"),
    ("INSERT INTO weather.pair VALUES (201, 250), (7, 9)", "pair_pkey\"\nDETAIL:  Key (a)=(7)"),
    ("INSERT INTO weather.pair VALUES (201, 250), (201, 9)", "pair_pkey\"\nDETAIL:  Key (a)=(201)"),
    ("INSERT INTO weather.stations SELECT 9400, s.station_no + CASE s.station_no WHEN 3 THEN 0 ELSE 2000 END, 'm' FROM weather.stations s WHERE s.network_id = 9400 AND s.station_no <= 5", "stations_pkey\"\nDETAIL:  Key (network_id, station_no)=(9400, 3)"),
    ("INSERT INTO weather.pair VALUES (300, 300), (301, 301), (300, 302), (7, 303) ON CONFLICT (b) DO NOTHING", "pair_pkey\"\nDETAIL:  Key (a)=(300)"),
    ("INSERT INTO weather.clu VALUES (201, 250), (7, 9)", "clu_pkey\"\nDETAIL:  Key (a)=(7)"),
    ("INSERT INTO weather.clu VALUES (201, 250), (50, 260), (202, 5)", "clu_pkey\"\nDETAIL:  Key (a)=(50)"),
];

// A statement putting several rows that meets a key a unique index holds names the row 18.6 names,
// alone, in a READ COMMITTED transaction and in a REPEATABLE READ one, its rows held within the room
// and past it.
#[test]
fn a_statement_putting_several_rows_names_the_first_its_keys_refuse_as_18_6_names_it() {
    let mut named = Vec::new();
    let mut cost = Vec::new();
    for room in [ROUND_BYTES, SMALL_ROOM] {
        for begin in ["", "BEGIN", "BEGIN ISOLATION LEVEL REPEATABLE READ"] {
            let (_, mut w) = called(&format!("staged-shared-{room}-{}", begin.len()), room);
            for s in [
                "CREATE TABLE weather.pair (a integer PRIMARY KEY, b integer NOT NULL UNIQUE, c text)",
                "INSERT INTO weather.pair SELECT g, g, 'p' FROM generate_series(1, 100) g",
                "CREATE TABLE weather.clu (a integer PRIMARY KEY, b integer NOT NULL, c text)",
                "CREATE UNIQUE INDEX clu_b ON weather.clu (b)",
                "ALTER TABLE weather.clu CLUSTER ON clu_b",
                "INSERT INTO weather.clu SELECT g, g, 'p' FROM generate_series(1, 100) g",
            ] {
                w.execute(s).unwrap();
            }
            for (i, (sql, key)) in SHARED_KEYS.iter().enumerate() {
                if !begin.is_empty() {
                    w.execute(begin).unwrap();
                }
                let (read, written) = (w.pages_read() + w.pages_held(), w.pages_written());
                let e = w.execute(sql).err().map(|e| e.to_string()).unwrap_or_default();
                if room == SMALL_ROOM && begin.is_empty() && i < 10 {
                    let (_, held) = w.held_most();
                    let read = w.pages_read() + w.pages_held() - read;
                    cost.push((i + 1, read, w.pages_written() - written, held));
                }
                if !begin.is_empty() {
                    w.execute("ROLLBACK").unwrap();
                }
                let words = format!("duplicate key value violates unique constraint \"{key} already exists.");
                named.push((room, begin, i + 1, e == words, e));
            }
        }
    }
    eprintln!("each case past the room: (case, pages touched, pages written, the room's most) {cost:?}");
    let wrong: Vec<_> = named.iter().filter(|n| !n.3).collect();
    assert!(wrong.is_empty(), "{} of {}: {wrong:?}", wrong.len(), named.len());
}
