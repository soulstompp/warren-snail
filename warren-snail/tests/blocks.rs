//! How a table's order is cut into blocks and read, on small tables made for each case.

mod weather;

use warren_snail::catalog::Catalog;
use warren_snail::read::Snail;
use warren_snail::values::Values;
use warren_snail::write::Rows;
use weather::{fresh, ints64, tmp, write};

#[test]
fn text_narrower_than_the_key_decides_the_cut_on_write() {
    // 4,096 rows of an 8-byte key, 512 to a page, beside one byte of text a row, 5 written plain.
    let path = tmp("narrow.snail");
    let catalog =
        Catalog::parse("CREATE SCHEMA s; CREATE TABLE s.t (a bigint NOT NULL, b text NOT NULL, PRIMARY KEY (a));")
            .unwrap();
    let rows = Rows {
        columns: vec![
            Values::Int((0..4096).map(Some).collect()),
            Values::Text((0..4096).map(|_| Some("x".into())).collect()),
        ],
    };
    write(&path, &catalog, &[("s.t".into(), rows)]).unwrap();
    let blocks = Snail::open(&path).unwrap().blocks().unwrap();
    let rows: Vec<u64> = blocks
        .iter()
        .filter(|b| b.column == "b")
        .map(|b| b.rows)
        .collect();
    assert_eq!(rows, [1024, 1024, 1024, 1024]);
}

#[test]
fn an_order_is_out_once_the_directory_pages_it_reads_next_pass_another_order_s_every_page() {
    // `k` holds 50 values of 601 bytes that differ only in their last, 1,200 rows each, so the index
    // on it is 50 blocks, each entry keeping a separator of all 601: 32 bytes, 605 of the separator,
    // 72 of three summaries, 4 of k's bytes and 114 of k's least and greatest, which keep 64 bytes each
    // where they never part, 827 in all, four to a page; the first entry keeps its key cut to 64 bytes,
    // 298 bytes, and its page holds five. So 13 leaf pages, 3 above them and a top: 17 pages, three
    // levels. A point read on the primary key may find its row in any of the index's blocks.
    let path = tmp("deep.snail");
    let catalog = Catalog::parse(
        "CREATE SCHEMA s; CREATE TABLE s.t (a integer NOT NULL, b integer NOT NULL, k text NOT NULL, PRIMARY KEY (a));
         CREATE INDEX s_k ON s.t (k, a) INCLUDE (b);",
    )
    .unwrap();
    let n = 60_000i64;
    let rows = Rows {
        columns: vec![
            Values::Int((0..n).map(Some).collect()),
            Values::Int((0..n).map(|i| Some(i * 3)).collect()),
            Values::Text(
                (0..n)
                    .map(|i| {
                        let letter = (b'A' + (i * 7919 % 50) as u8) as char;
                        Some(format!("{}{letter}", "x".repeat(600)))
                    })
                    .collect(),
            ),
        ],
    };
    let written = write(&path, &catalog, &[("s.t".into(), rows)]).unwrap();
    let pages = written
        .iter()
        .find(|w| w.order == "s_k")
        .unwrap()
        .index_pages;
    assert_eq!(pages, 17, "{written:?}");
    let mut snail = fresh(&path);
    let q = "SELECT t.b FROM s.t t WHERE t.a = 5";
    let (b, round) = snail.ask(q, None).unwrap();
    assert_eq!(round.order, "t_pkey", "{round:?}");
    assert_eq!(ints64(b.column(0).as_ref()), [Some(15)]);
    assert_eq!(
        round.column_pages_read,
        round.column_pages_predicted - round.column_pages_held,
        "{round:?}"
    );
    // The index is out above its blocks, having read less than half its directory: the directory
    // pages under it are more than every page along the key.
    let index = round.consulted.iter().find(|c| c.order == "s_k").unwrap();
    assert_eq!(index.exact, None, "{round:?}");
    assert!(index.directory_pages * 2 < pages, "{round:?}");
}

/// A table of 3,000 rows on (a, b), a always 1 and b counting from 0.
#[cfg(feature = "standalone")]
fn counted(name: &str) -> std::path::PathBuf {
    let path = tmp(name);
    let catalog = Catalog::parse(
        "CREATE SCHEMA s; CREATE TABLE s.t (a integer NOT NULL, b bigint NOT NULL);
         CREATE INDEX o ON s.t (a, b);
         ALTER TABLE s.t CLUSTER ON o;",
    )
    .unwrap();
    let rows = Rows {
        columns: vec![
            Values::Int((0..3000).map(|_| Some(1)).collect()),
            Values::Int((0..3000).map(Some).collect()),
        ],
    };
    write(&path, &catalog, &[("s.t".into(), rows)]).unwrap();
    path
}

#[test]
#[cfg(feature = "standalone")]
fn a_row_written_into_a_last_page_is_read_wherever_its_key_lies() {
    // The cut keeps b's 0 to 1,023 as one block and 1,024 to 2,999 as another, a in one page of
    // codes and b in five. A row keyed (1, 1100) lies in the second block's first pages and is
    // written after its last rows, into pages of their own that every read of the block reads.
    let path = counted("last-page.snail");
    let blocks = Snail::open(&path).unwrap().blocks().unwrap();
    let pages = |column: &str| -> Vec<u64> {
        blocks
            .iter()
            .filter(|b| b.column == column)
            .map(|b| b.data_pages)
            .collect()
    };
    assert_eq!((pages("a"), pages("b")), (vec![2, 1], vec![3, 5]));

    let mut w = Snail::open_writing(&path).unwrap();
    let d = w
        .execute("INSERT INTO s.t (a, b) VALUES (1, 1100)")
        .unwrap();
    assert_eq!(d.rewritten, 0, "{d:?}");
    w.execute("DELETE FROM s.t WHERE a = 1 AND b = 1101")
        .unwrap();
    // The read narrowed to (1, 1100) reads the last pages only for the row written there: a page
    // of waste. A read alone commits nothing; the writer's next commit, of a row of the first block,
    // prunes the second, and the read after reads it in order.
    let asked = |w: &mut Snail, q: &str, want: Vec<i64>| {
        let (b, round) = w.ask(q, None).unwrap();
        let mut got: Vec<i64> = ints64(b.column(0).as_ref()).into_iter().flatten().collect();
        got.sort();
        assert_eq!((got, round.blocks_pruned), (want, 0), "{q}: {round:?}");
        assert_eq!(
            round.column_pages_read,
            round.column_pages_predicted - round.column_pages_held,
            "{q}: {round:?}"
        );
    };
    asked(
        &mut w,
        "SELECT t.b FROM s.t t WHERE t.a = 1 AND t.b = 1100",
        vec![1100, 1100],
    );
    let d = w.execute("DELETE FROM s.t WHERE a = 1 AND b = 0").unwrap();
    assert_eq!(d.blocks_pruned, 1, "{d:?}");
    asked(
        &mut w,
        "SELECT t.b FROM s.t t WHERE t.a = 1 AND t.b >= 1100 AND t.b <= 1102",
        vec![1100, 1100, 1102],
    );
}

#[test]
#[cfg(feature = "standalone")]
fn a_read_prunes_a_block_on_the_first_page_its_dead_rows_waste_and_never_before() {
    let path = counted("prune.snail");
    // The second block's `b`: its rows and disk pages, and the dead rows at which a read of the
    // whole block first reads a page more than its live rows fill.
    let blocks = Snail::open(&path).unwrap().blocks().unwrap();
    let b = blocks.iter().filter(|x| x.column == "b").nth(1).unwrap();
    let (n, p) = (b.rows, b.disk_pages);
    let threshold = (0..n)
        .find(|&d| p - (p * (n - d)).div_ceil(n) >= 1)
        .unwrap();
    assert_eq!((n, p, threshold), (1976, 5, 396));

    let mut w = Snail::open_writing(&path).unwrap();
    let q = "SELECT t.b FROM s.t t WHERE t.a = 1 AND t.b >= 1024";
    // A read alone commits nothing: the writer's next commit, here of a row of the first block,
    // prunes what it found.
    w.execute(&format!(
        "DELETE FROM s.t WHERE a = 1 AND b >= 1024 AND b < {}",
        1024 + threshold - 1
    ))
    .unwrap();
    let (got, round) = w.ask(q, None).unwrap();
    assert_eq!(got.num_rows() as u64, n - (threshold - 1));
    assert_eq!(round.blocks_pruned, 0, "{round:?}");
    let d = w.execute("DELETE FROM s.t WHERE a = 1 AND b = 0").unwrap();
    assert_eq!(d.blocks_pruned, 0, "a row short of a page: {d:?}");
    w.execute(&format!(
        "DELETE FROM s.t WHERE a = 1 AND b = {}",
        1024 + threshold - 1
    ))
    .unwrap();
    let (got, round) = w.ask(q, None).unwrap();
    assert_eq!(got.num_rows() as u64, n - threshold);
    assert_eq!(round.blocks_pruned, 0, "{round:?}");
    let d = w.execute("DELETE FROM s.t WHERE a = 1 AND b = 1").unwrap();
    assert_eq!(d.blocks_pruned, 1, "{d:?}");
    let (again, _) = w.ask(q, None).unwrap();
    let d = w.execute("DELETE FROM s.t WHERE a = 1 AND b = 2").unwrap();
    assert_eq!((again.num_rows(), d.blocks_pruned), (got.num_rows(), 0));
    // A block nobody reads keeps its dead rows.
    w.execute("DELETE FROM s.t WHERE a = 1 AND b < 600")
        .unwrap();
    w.ask(q, None).unwrap();
    let d = w
        .execute("DELETE FROM s.t WHERE a = 1 AND b = 2999")
        .unwrap();
    assert_eq!(d.blocks_pruned, 0, "{d:?}");
}

/// The INSERT of `n` records of 80 bytes into a data set, from place `from`.
#[cfg(feature = "standalone")]
fn records(data_set: &str, from: i64, n: i64) -> String {
    let bytes = "ab".repeat(80);
    let rows: Vec<String> = (from..from + n)
        .map(|seq| format!("('{data_set}', {seq}, '\\x{bytes}')"))
        .collect();
    format!("INSERT INTO s.data_record VALUES {}", rows.join(", "))
}

#[test]
#[cfg(feature = "standalone")]
fn a_block_split_after_its_neighbour_keeps_the_bound_its_neighbour_ends_below() {
    // WARREN.BIG's 5,000 records lie in blocks of 512 (the first of 1,023), the last holding its
    // tail and WARREN.ONE's one. WARREN.VARB's 2,000 split that last block; its new lower bound is
    // also the upper bound of the block before it, which holds WARREN.BIG's 3,584 to 4,095, so a
    // read of WARREN.BIG by its name must still reach that block.
    let path = tmp("split-neighbour.snail");
    let catalog = Catalog::parse(
        "CREATE SCHEMA s; CREATE TABLE s.data_record (data_set text NOT NULL, seq bigint NOT NULL, \
         bytes bytea NOT NULL, PRIMARY KEY (data_set, seq));",
    )
    .unwrap();
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute(&format!("{}, ('WARREN.ONE', 1, '\\xab')", records("WARREN.BIG", 1, 5000)))
        .unwrap();
    let big = "SELECT count(*) FROM s.data_record r WHERE r.data_set = 'WARREN.BIG'";
    let count = |w: &mut Snail| -> Vec<Option<i64>> {
        let (b, _) = w.ask(big, None).unwrap();
        ints64(b.column(0).as_ref())
    };
    assert_eq!(count(&mut w), vec![Some(5000)]);
    let before = w.blocks().unwrap().iter().filter(|b| b.column == "data_set").count();
    let d = w.execute(&records("WARREN.VARB", 1, 2000)).unwrap();
    let after = w.blocks().unwrap().iter().filter(|b| b.column == "data_set").count();
    assert!(after > before, "the last block is split: {before} blocks, then {after}: {d:?}");
    assert_eq!(count(&mut w), vec![Some(5000)]);
    drop(w);
    assert_eq!(count(&mut Snail::open(&path).unwrap()), vec![Some(5000)]);
}

// An index on an expression keeps its column along the blocks the table's own columns cut: a
// 4-byte expression beside an 8-byte key never decides the cut, and creating or dropping the index
// writes that column and the strand alone, every block where it was.
#[test]
#[cfg(feature = "standalone")]
fn an_index_on_an_expression_keeps_its_column_along_the_table_s_blocks() {
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t (id bigint NOT NULL, a bigint, b text, PRIMARY KEY (id));";
    let rows = || Rows {
        columns: vec![
            Values::Int((1..=20000).map(Some).collect()),
            Values::Int((1..=20000).map(|g| Some(g % 1000)).collect()),
            Values::Text((1..=20000).map(|g| Some(format!("xxxxxxxxxxxxxxxxxxxx{g}"))).collect()),
        ],
    };
    let cut = |s: &Snail| -> Vec<(String, u64)> {
        s.blocks()
            .unwrap()
            .iter()
            .filter(|b| b.order == "t_pkey" && b.column == "id")
            .map(|b| (b.first.clone(), b.rows))
            .collect()
    };
    let pages = |s: &Snail, order: &str, column: Option<&str>| -> u64 {
        s.blocks()
            .unwrap()
            .iter()
            .filter(|b| b.order == order && column.is_none_or(|c| b.column.contains(c)))
            .map(|b| b.disk_pages)
            .sum()
    };
    let path = tmp("keyed-along.snail");
    write(&path, &Catalog::parse(ddl).unwrap(), &[("s.t".into(), rows())]).unwrap();
    let plain = cut(&Snail::open(&path).unwrap());
    assert!(plain.iter().all(|(_, n)| *n < 1024), "an 8-byte key, 512 rows a page: {plain:?}");
    // Written with the index declared, the table is cut as without it.
    let declared = format!("{ddl} CREATE INDEX t_e ON s.t (((a * 2 + 1)::integer));");
    let with = tmp("keyed-along-declared.snail");
    write(&with, &Catalog::parse(&declared).unwrap(), &[("s.t".into(), rows())]).unwrap();
    assert_eq!(cut(&Snail::open(&with).unwrap()), plain);
    let mut w = Snail::open_writing(&path).unwrap();
    let own = pages(&w, "t_pkey", None);
    let made = w.execute("CREATE INDEX t_e ON s.t (((a * 2 + 1)::integer))").unwrap();
    assert_eq!(cut(&w), plain);
    let (keyed, strand) = (pages(&w, "t_pkey", Some("keyed")), pages(&w, "t_e", None));
    let blocks = plain.len() as u64;
    // Its column, the strand, a page map a block, and the directory and root above them.
    assert!(
        made.pages_written <= keyed + strand + 2 * blocks + 16,
        "{} pages written, {keyed} of its column, {strand} of the strand, {own} of the table's own",
        made.pages_written
    );
    let count = |w: &mut Snail| -> Vec<Option<i64>> {
        let (b, _) = w.ask("SELECT count(*) FROM s.t WHERE (a * 2 + 1)::integer = 7", None).unwrap();
        ints64(b.column(0).as_ref())
    };
    assert_eq!(count(&mut w), vec![Some(20)]);
    // A second such index; dropping the first moves its column among the table's, and the strand
    // holding it stands as it lay.
    w.execute("CREATE INDEX t_n ON s.t ((-a))").unwrap();
    for index in ["s.t_e", "s.t_n"] {
        let dropped = w.execute(&format!("DROP INDEX {index}")).unwrap();
        assert_eq!(cut(&w), plain);
        assert!(dropped.pages_written <= blocks + 16, "{index}: {} pages written", dropped.pages_written);
        let (b, _) = w.ask("SELECT count(*) FROM s.t WHERE -a = -7", None).unwrap();
        assert_eq!(ints64(b.column(0).as_ref()), vec![Some(20)]);
    }
    assert_eq!(pages(&w, "t_pkey", None), own);
    assert_eq!(count(&mut w), vec![Some(20)]);
    drop(w);
    Snail::open(&path).unwrap().census().unwrap();
}

// A plain index made on a table holding rows writes its strand alone, the table's blocks as they
// lie, and a write after it in its transaction meets it; a dead row's place in an expression's new
// column holds its expression only where a round may still read the row, as 18.6 computes it.
#[test]
#[cfg(feature = "standalone")]
fn an_index_is_laid_along_the_table_s_blocks_plain_and_over_dead_rows() {
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t (id bigint NOT NULL, a bigint, b text, PRIMARY KEY (id));";
    let rows = Rows {
        columns: vec![
            Values::Int((1..=20000).map(Some).collect()),
            Values::Int((1..=20000).map(|g| Some(g % 1000)).collect()),
            Values::Text((1..=20000).map(|g| Some(format!("xxxxxxxxxxxxxxxxxxxx{g}"))).collect()),
        ],
    };
    let pages = |s: &Snail, order: &str, column: Option<&str>| -> u64 {
        s.blocks()
            .unwrap()
            .iter()
            .filter(|b| b.order == order && column.is_none_or(|c| b.column.contains(c)))
            .map(|b| b.disk_pages)
            .sum()
    };
    let blocks = |s: &Snail| -> u64 {
        s.blocks().unwrap().iter().filter(|b| b.order == "t_pkey" && b.column == "id").count() as u64
    };
    let count = |w: &mut Snail, sql: &str| -> Vec<Option<i64>> {
        let (b, _) = w.ask(sql, None).unwrap_or_else(|e| panic!("{sql}: {e}"));
        ints64(b.column(0).as_ref())
    };
    let run = |w: &mut Snail, sql: &str| w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let path = tmp("laid-along.snail");
    write(&path, &Catalog::parse(ddl).unwrap(), &[("s.t".into(), rows)]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    let own = pages(&w, "t_pkey", None);
    // A plain index: its strand, and the directory and root above it.
    let made = run(&mut w, "CREATE INDEX t_a ON s.t (a)");
    let strand = pages(&w, "t_a", None);
    assert_eq!(pages(&w, "t_pkey", None), own);
    let n = blocks(&w);
    assert!(
        made.pages_written <= strand + 2 * n + 16,
        "{} pages written, {strand} of the strand, {n} blocks",
        made.pages_written
    );
    assert_eq!(count(&mut w, "SELECT count(*) FROM s.t WHERE a = 7"), vec![Some(20)]);
    run(&mut w, "BEGIN");
    run(&mut w, "CREATE INDEX t_b ON s.t (b)");
    run(&mut w, "INSERT INTO s.t VALUES (20001, 7, 'n')");
    run(&mut w, "COMMIT");
    assert_eq!(count(&mut w, "SELECT count(*) FROM s.t WHERE a = 7"), vec![Some(21)]);
    assert_eq!(count(&mut w, "SELECT count(*) FROM s.t WHERE b = 'n'"), vec![Some(1)]);
    // A quarter of the rows changed, their old versions dead in their blocks.
    run(&mut w, "UPDATE s.t SET b = b || 'z' WHERE id % 4 = 0");
    let n = blocks(&w);
    let made = run(&mut w, "CREATE INDEX t_w ON s.t ((b || repeat('y', 300)))");
    let (keyed, strand) = (pages(&w, "t_pkey", Some("keyed")), pages(&w, "t_w", None));
    let written = made.pages_written;
    assert!(
        written <= keyed + strand + 2 * n + 16,
        "{written} pages written, {keyed} of its column, {strand} of the strand, {n} blocks"
    );
    // 20,001 live rows, each value 325 bytes or more; the 5,000 dead no round can read are NULL.
    assert!(keyed * 4096 >= 20000 * 320, "{keyed} pages of the column");
    assert!(keyed * 4096 < 25000 * 320, "{keyed} pages of the column");
    for (sql, want) in [
        ("SELECT count(*) FROM s.t WHERE b || repeat('y', 300) = 'xxxxxxxxxxxxxxxxxxxx4z' || repeat('y', 300)", 1),
        ("SELECT count(*) FROM s.t WHERE b || repeat('y', 300) = 'xxxxxxxxxxxxxxxxxxxx4' || repeat('y', 300)", 0),
        ("SELECT count(*) FROM s.t WHERE a = 7", 21),
    ] {
        assert_eq!(count(&mut w, sql), vec![Some(want)], "{sql}");
    }
    // A dead row's expression is computed only where a round may still read the row: the
    // transaction's own, or one another round's older generation holds.
    run(&mut w, "DELETE FROM s.t WHERE a = 5");
    run(&mut w, "CREATE INDEX t_5 ON s.t ((1 / (a - 5)))");
    run(&mut w, "BEGIN");
    run(&mut w, "DELETE FROM s.t WHERE a = 6");
    let e = w.execute("CREATE INDEX t_6 ON s.t ((1 / (a - 6)))").unwrap_err().to_string();
    assert!(e.contains("division by zero"), "{e}");
    run(&mut w, "ROLLBACK");
    let mut r = Snail::open_writing(&path).unwrap();
    r.execute("BEGIN ISOLATION LEVEL REPEATABLE READ").unwrap();
    assert_eq!(count(&mut r, "SELECT count(*) FROM s.t WHERE a = 9"), vec![Some(20)]);
    run(&mut w, "DELETE FROM s.t WHERE a = 9");
    let e = w.execute("CREATE INDEX t_9 ON s.t ((1 / (a - 9)))").unwrap_err().to_string();
    assert!(e.contains("division by zero"), "{e}");
    r.execute("COMMIT").unwrap();
    drop(r);
    run(&mut w, "CREATE INDEX t_9 ON s.t ((1 / (a - 9)))");
    // A committed dead row is computed only where a round holds a generation older than its death,
    // as 18.6 computes a RECENTLY_DEAD row and skips a DEAD one (`ledgers/costs.md`, Y13 item 3).
    run(&mut w, "DELETE FROM s.t WHERE a = 12");
    let mut r = Snail::open_writing(&path).unwrap();
    r.execute("BEGIN ISOLATION LEVEL REPEATABLE READ").unwrap();
    assert_eq!(count(&mut r, "SELECT count(*) FROM s.t WHERE a = 13"), vec![Some(20)]);
    run(&mut w, "DELETE FROM s.t WHERE a = 13");
    run(&mut w, "CREATE INDEX t_12 ON s.t ((1 / (a - 12)))");
    let e = w.execute("CREATE INDEX t_13 ON s.t ((1 / (a - 13)))").unwrap_err().to_string();
    assert!(e.contains("division by zero"), "{e}");
    // Committed, it holds no generation, open as it stays (C293).
    r.execute("COMMIT").unwrap();
    run(&mut w, "CREATE INDEX t_13 ON s.t ((1 / (a - 13)))");
    assert_eq!(count(&mut w, "SELECT count(*) FROM s.t WHERE a = 6"), vec![Some(20)]);
    // Decided by row: in a block the transaction wrote, a row dead before it began is skipped,
    // and a row it inserted and deleted itself is computed.
    run(&mut w, "BEGIN");
    run(&mut w, "DELETE FROM s.t WHERE a = 11");
    run(&mut w, "CREATE INDEX t_5b ON s.t ((1 / (a - 5)))");
    run(&mut w, "INSERT INTO s.t VALUES (30001, 2000, 'n')");
    run(&mut w, "DELETE FROM s.t WHERE id = 30001");
    let e = w.execute("CREATE INDEX t_k ON s.t ((1 / (a - 2000)))").unwrap_err().to_string();
    assert!(e.contains("division by zero"), "{e}");
    run(&mut w, "ROLLBACK");
    // The wide expression over blocks the transaction wrote holds their live rows and its own dead.
    run(&mut w, "BEGIN");
    run(&mut w, "DELETE FROM s.t WHERE id % 1000 = 2");
    let held = pages(&w, "t_pkey", Some("keyed"));
    run(&mut w, "CREATE INDEX t_v ON s.t ((b || repeat('v', 300)))");
    let wide = pages(&w, "t_pkey", Some("keyed")) - held;
    assert!(wide * 4096 < 21000 * 330, "{wide} pages of the column");
    run(&mut w, "ROLLBACK");
    drop(w);
    Snail::open(&path).unwrap().census().unwrap();
}

// A row a transaction deletes dies at its commit's turn, though another's commit lands between its
// DELETE and its commit: a round begun between them reads it live, so a new index computes it while
// that round is held, as 18.6 computes a RECENTLY_DEAD row (`ledgers/costs.md`, Y14 item 2).
#[test]
#[cfg(feature = "standalone")]
fn a_row_a_transaction_deletes_dies_at_its_commit_s_turn() {
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t (id bigint NOT NULL, a bigint, b text, PRIMARY KEY (id)); \
               CREATE TABLE s.o (id bigint NOT NULL, PRIMARY KEY (id));";
    let rows = Rows {
        columns: vec![
            Values::Int((1..=20000).map(Some).collect()),
            Values::Int((1..=20000).map(|g| Some(g % 1000)).collect()),
            Values::Text((1..=20000).map(|g| Some(format!("xxxxxxxxxxxxxxxxxxxx{g}"))).collect()),
        ],
    };
    let count = |w: &mut Snail, sql: &str| -> Vec<Option<i64>> {
        let (b, _) = w.ask(sql, None).unwrap_or_else(|e| panic!("{sql}: {e}"));
        ints64(b.column(0).as_ref())
    };
    let run = |w: &mut Snail, sql: &str| w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let path = tmp("death-turn.snail");
    write(&path, &Catalog::parse(ddl).unwrap(), &[("s.t".into(), rows)]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    let mut a = Snail::open_writing(&path).unwrap();
    run(&mut a, "BEGIN");
    run(&mut a, "DELETE FROM s.t WHERE a = 13");
    run(&mut w, "INSERT INTO s.o VALUES (1)");
    let mut r = Snail::open_writing(&path).unwrap();
    r.execute("BEGIN ISOLATION LEVEL REPEATABLE READ").unwrap();
    assert_eq!(count(&mut r, "SELECT count(*) FROM s.t WHERE a = 13"), vec![Some(20)]);
    run(&mut a, "COMMIT");
    let e = w.execute("CREATE INDEX t_13 ON s.t ((1 / (a - 13)))").unwrap_err().to_string();
    assert!(e.contains("division by zero"), "{e}");
    r.execute("COMMIT").unwrap();
    drop(r);
    run(&mut w, "CREATE INDEX t_13 ON s.t ((1 / (a - 13)))");
    assert_eq!(count(&mut w, "SELECT count(*) FROM s.t WHERE a = 13"), vec![Some(0)]);
}

// A declaration lays a table along its blocks where the transaction wrote rows of it at READ
// COMMITTED, and under REPEATABLE READ and SERIALIZABLE where it wrote none; the writes after it
// in the transaction meet what it laid, as 18.6 answers them.
#[test]
#[cfg(feature = "standalone")]
fn an_index_is_laid_along_over_the_transaction_s_own_rows_and_one_snapshot() {
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t (id bigint NOT NULL, a bigint, b text, PRIMARY KEY (id));";
    let rows = Rows {
        columns: vec![
            Values::Int((1..=20000).map(Some).collect()),
            Values::Int((1..=20000).map(|g| Some(g % 1000)).collect()),
            Values::Text((1..=20000).map(|g| Some(format!("xxxxxxxxxxxxxxxxxxxx{g}"))).collect()),
        ],
    };
    let pages = |s: &Snail, order: &str| -> u64 {
        s.blocks().unwrap().iter().filter(|b| b.order == order).map(|b| b.disk_pages).sum()
    };
    let blocks = |s: &Snail| -> u64 {
        s.blocks().unwrap().iter().filter(|b| b.order == "t_pkey" && b.column == "id").count() as u64
    };
    let count = |w: &mut Snail, sql: &str| -> Vec<Option<i64>> {
        let (b, _) = w.ask(sql, None).unwrap_or_else(|e| panic!("{sql}: {e}"));
        ints64(b.column(0).as_ref())
    };
    let run = |w: &mut Snail, sql: &str| w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let path = tmp("laid-along-held.snail");
    write(&path, &Catalog::parse(ddl).unwrap(), &[("s.t".into(), rows)]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    let own = pages(&w, "t_pkey");
    let n = blocks(&w);
    // Each: how the transaction begins, what it does before the index, the index, what after.
    let cases: [(&str, &[&str], &str, &[&str]); 5] = [
        ("BEGIN", &["UPDATE s.t SET a = 7 WHERE id = 8"], "CREATE INDEX t_a ON s.t (a)", &[]),
        ("BEGIN", &["INSERT INTO s.t VALUES (20001, 7, 'n')"], "CREATE INDEX t_b ON s.t (b)", &[]),
        (
            "BEGIN ISOLATION LEVEL SERIALIZABLE",
            &[],
            "CREATE INDEX t_e ON s.t (((a * 2 + 1)::integer))",
            &["INSERT INTO s.t VALUES (20002, 7, 'n')"],
        ),
        (
            "BEGIN ISOLATION LEVEL REPEATABLE READ",
            &["SELECT count(*) FROM s.t"],
            "CREATE INDEX t_w ON s.t ((b || 'y'))",
            &["DELETE FROM s.t WHERE id = 12", "INSERT INTO s.t VALUES (20003, 7, 'n')"],
        ),
        (
            "BEGIN ISOLATION LEVEL REPEATABLE READ",
            &["UPDATE s.t SET a = 7 WHERE id = 10"],
            "CREATE INDEX t_c ON s.t ((a + 1))",
            &["UPDATE s.t SET a = 7 WHERE id = 11"],
        ),
    ];
    for (begin, before, index, after) in cases {
        run(&mut w, begin);
        for sql in before {
            run(&mut w, sql);
        }
        let made = run(&mut w, index);
        for sql in after {
            run(&mut w, sql);
        }
        let done = run(&mut w, "COMMIT");
        // Laid along, the table's own pages are never written again; a transaction of one
        // snapshot that wrote rows of the table before lays it out whole.
        if !index.contains("t_c") {
            let written = made.pages_written + done.pages_written;
            let strand = pages(&w, &index[13..16]);
            assert!(
                written < own + strand,
                "{index}: {written} pages written, {own} of the table's own, {strand} of the strand, {n} blocks"
            );
        }
    }
    for (sql, want) in [
        ("SELECT count(*) FROM s.t WHERE a = 7", 26),
        ("SELECT count(*) FROM s.t WHERE (a * 2 + 1)::integer = 15", 26),
        ("SELECT count(*) FROM s.t WHERE b = 'n'", 3),
        ("SELECT count(*) FROM s.t WHERE b || 'y' = 'ny'", 3),
        ("SELECT count(*) FROM s.t WHERE a + 1 = 8", 26),
        ("SELECT count(*) FROM s.t", 20002),
    ] {
        assert_eq!(count(&mut w, sql), vec![Some(want)], "{sql}");
    }
    drop(w);
    Snail::open(&path).unwrap().census().unwrap();
}

// A writer of a table a transaction's CREATE INDEX laid along waits on the index's lock until that
// transaction ends, at every level, and both commit; a CREATE INDEX waits on a writer holding the
// table, then lays it along with that writer's rows, at every level.
#[test]
#[cfg(feature = "standalone")]
fn a_writer_of_a_table_an_index_is_laid_along_waits_for_the_index_s_transaction() {
    use std::sync::mpsc;
    use std::time::Duration;
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t (id bigint NOT NULL, a bigint, b text, PRIMARY KEY (id));";
    let rows = || Rows {
        columns: vec![
            Values::Int((1..=2000).map(Some).collect()),
            Values::Int((1..=2000).map(|g| Some(g % 100)).collect()),
            Values::Text((1..=2000).map(|g| Some(format!("x{g}"))).collect()),
        ],
    };
    let count = |w: &mut Snail, sql: &str| -> Vec<Option<i64>> {
        let (b, _) = w.ask(sql, None).unwrap_or_else(|e| panic!("{sql}: {e}"));
        ints64(b.column(0).as_ref())
    };
    let run = |w: &mut Snail, sql: &str| w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    // The statements on a thread of their own, each result sent back as it ends.
    let later = |path: &std::path::Path, statements: Vec<String>| {
        let (tx, rx) = mpsc::channel::<Result<u64, String>>();
        let p = path.to_path_buf();
        std::thread::spawn(move || {
            let mut w = Snail::open_writing(&p).unwrap();
            for st in &statements {
                if tx.send(w.execute(st).map(|d| d.rows).map_err(|e| e.to_string())).is_err() {
                    return;
                }
            }
        });
        rx
    };
    let waits = |rx: &mpsc::Receiver<Result<u64, String>>| {
        std::thread::sleep(Duration::from_millis(300));
        rx.try_recv().is_err()
    };
    let next = |rx: &mpsc::Receiver<Result<u64, String>>| {
        rx.recv_timeout(Duration::from_secs(20)).expect("a statement ended")
    };
    let levels = [
        "BEGIN",
        "BEGIN ISOLATION LEVEL REPEATABLE READ",
        "BEGIN ISOLATION LEVEL SERIALIZABLE",
    ];
    for (i, begin) in levels.into_iter().enumerate() {
        // The index's transaction first: the writer waits for its end.
        for (j, other) in [
            "INSERT INTO s.t VALUES (3002, 1, 'n')",
            "UPDATE s.t SET b = 'n' WHERE id = 5",
        ]
        .into_iter()
        .enumerate()
        {
            let path = tmp(&format!("laid-along-waits-{i}-{j}.snail"));
            write(&path, &Catalog::parse(ddl).unwrap(), &[("s.t".into(), rows())]).unwrap();
            let mut a = Snail::open_writing(&path).unwrap();
            run(&mut a, begin);
            assert_eq!(count(&mut a, "SELECT count(*) FROM s.t"), vec![Some(2000)]);
            run(&mut a, "CREATE INDEX t_b ON s.t (b)");
            let b = later(&path, vec![other.into()]);
            assert!(waits(&b), "{begin}: {other} did not wait");
            if j == 0 {
                run(&mut a, "INSERT INTO s.t VALUES (3001, 1, 'n')");
            }
            run(&mut a, "COMMIT");
            assert_eq!(next(&b), Ok(1), "{begin}: {other}");
            let (all, n) = if j == 0 { (2002, 2) } else { (2000, 1) };
            assert_eq!(count(&mut a, "SELECT count(*) FROM s.t"), vec![Some(all)], "{begin}");
            assert_eq!(count(&mut a, "SELECT count(*) FROM s.t WHERE b = 'n'"), vec![Some(n)], "{begin}");
            drop(a);
            Snail::open(&path).unwrap().census().unwrap();
        }
        // The writer first: the index waits for its end.
        let path = tmp(&format!("laid-along-waits-{i}-w.snail"));
        write(&path, &Catalog::parse(ddl).unwrap(), &[("s.t".into(), rows())]).unwrap();
        let mut b = Snail::open_writing(&path).unwrap();
        run(&mut b, "BEGIN");
        run(&mut b, "INSERT INTO s.t VALUES (3002, 1, 'n')");
        let a = later(
            &path,
            vec![
                begin.into(),
                "SELECT count(*) FROM s.t".into(),
                "CREATE INDEX t_b ON s.t (b)".into(),
                "INSERT INTO s.t VALUES (3001, 1, 'n')".into(),
                "COMMIT".into(),
            ],
        );
        assert_eq!(next(&a), Ok(0), "{begin}");
        assert!(next(&a).is_ok(), "{begin}");
        assert!(waits(&a), "{begin}: the index did not wait");
        run(&mut b, "COMMIT");
        for _ in 0..3 {
            let r = next(&a);
            assert!(r.is_ok(), "{begin}: {r:?}");
        }
        assert_eq!(count(&mut b, "SELECT count(*) FROM s.t WHERE b = 'n'"), vec![Some(2)], "{begin}");
        drop(b);
        Snail::open(&path).unwrap().census().unwrap();
    }
}

// A transaction of one snapshot makes an index on a table another writer committed rows of since
// its snapshot: the index is taken, the transaction reading through it as its snapshot does, and
// at its commit the index holds the other writer's rows; a unique index those rows break is
// refused.
#[test]
#[cfg(feature = "standalone")]
fn an_index_made_after_another_writer_s_commit_since_the_snapshot_holds_that_writer_s_rows() {
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t (id bigint NOT NULL, a bigint, b text, PRIMARY KEY (id));";
    let rows = || Rows {
        columns: vec![
            Values::Int((1..=2000).map(Some).collect()),
            Values::Int((1..=2000).map(|g| Some(g % 100)).collect()),
            Values::Text((1..=2000).map(|g| Some(format!("x{g}"))).collect()),
        ],
    };
    let count = |w: &mut Snail, sql: &str, order: Option<&str>| -> Vec<Option<i64>> {
        let (b, _) = w.ask(sql, order).unwrap_or_else(|e| panic!("{sql}: {e}"));
        ints64(b.column(0).as_ref())
    };
    let run = |w: &mut Snail, sql: &str| w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    // Each: the other writer's statement, the index, its question, what the transaction sees
    // through it and of the table, then what the table holds after and the question's count.
    let cases: [(&str, &str, &str, i64, i64, i64, i64); 5] = [
        ("INSERT INTO s.t VALUES (3002, 1, 'n')", "CREATE INDEX t_b ON s.t (b)", "b = 'n'", 1, 2001, 2002, 2),
        ("UPDATE s.t SET b = 'n' WHERE id = 5", "CREATE INDEX t_b ON s.t (b)", "b = 'n'", 1, 2001, 2001, 2),
        ("INSERT INTO s.t VALUES (3002, 1, 'n')", "CREATE INDEX t_e ON s.t ((b || 'y'))", "b || 'y' = 'ny'", 1, 2001, 2002, 2),
        ("DELETE FROM s.t WHERE id = 7", "CREATE UNIQUE INDEX t_u ON s.t (b)", "b = 'x7'", 1, 2001, 2000, 0),
        ("INSERT INTO s.t VALUES (3002, 1, 'x5')", "CREATE UNIQUE INDEX t_u ON s.t (b)", "", 0, 0, 2001, 0),
    ];
    for (i, begin) in ["BEGIN ISOLATION LEVEL REPEATABLE READ", "BEGIN ISOLATION LEVEL SERIALIZABLE"]
        .into_iter()
        .enumerate()
    {
        for (j, (other, index, q, sees, holds, after, through)) in cases.into_iter().enumerate() {
            let path = tmp(&format!("laid-since-{i}-{j}.snail"));
            write(&path, &Catalog::parse(ddl).unwrap(), &[("s.t".into(), rows())]).unwrap();
            let mut a = Snail::open_writing(&path).unwrap();
            run(&mut a, begin);
            assert_eq!(count(&mut a, "SELECT count(*) FROM s.t", None), vec![Some(2000)]);
            let mut b = Snail::open_writing(&path).unwrap();
            run(&mut b, other);
            drop(b);
            let name = &index[index.find("t_").unwrap()..][..3];
            if q.is_empty() {
                let e = a.execute(index).map(|_| ()).unwrap_err().to_string();
                assert!(
                    e.contains("could not create unique index \"t_u\"")
                        && e.contains("Key (b)=(x5) is duplicated."),
                    "{begin}: {index}: {e}"
                );
                run(&mut a, "ROLLBACK");
            } else {
                run(&mut a, index);
                run(&mut a, "INSERT INTO s.t VALUES (3001, 1, 'n')");
                let sql = format!("SELECT count(*) FROM s.t WHERE {q}");
                assert_eq!(count(&mut a, &sql, Some(name)), vec![Some(sees)], "{begin}: {index}");
                assert_eq!(count(&mut a, "SELECT count(*) FROM s.t", None), vec![Some(holds)], "{begin}");
                run(&mut a, "COMMIT");
                assert_eq!(count(&mut a, &sql, Some(name)), vec![Some(through)], "{begin}: {index}");
            }
            assert_eq!(count(&mut a, "SELECT count(*) FROM s.t", None), vec![Some(after)], "{begin}: {index}");
            drop(a);
            Snail::open(&path).unwrap().census().unwrap();
        }
    }
}

// A transaction of one snapshot declares on a table another writer committed rows of since its
// snapshot, after writing rows of the table itself, or laying the table out again whole: as 18.6,
// its reads hold its snapshot's rows and its own, and at its commit the table holds the other
// writer's rows too; where the declaration writes every row again, its reads hold the other
// writer's rows at once.
#[test]
#[cfg(feature = "standalone")]
fn a_declaration_after_another_writer_s_commit_since_the_snapshot_holds_that_writer_s_rows() {
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t (id bigint NOT NULL, a bigint, b text, g int[], PRIMARY KEY (id));";
    let fill = "INSERT INTO s.t SELECT g, g % 100, 'x' || g, ARRAY[g % 10] FROM generate_series(1, 2000) g";
    let count = |w: &mut Snail, sql: &str, order: Option<&str>| -> String {
        match w.ask(sql, order) {
            Ok((b, _)) => format!("{:?}", ints64(b.column(0).as_ref())),
            Err(e) => format!("{sql}: {e}"),
        }
    };
    let ins = "INSERT INTO s.t VALUES (3001, 1, 'n', '{7}')";
    let other = "INSERT INTO s.t VALUES (3002, 1, 'n', '{7}')";
    let n = "SELECT count(*) FROM s.t WHERE b = 'n'";
    let all = "SELECT count(*) FROM s.t";
    // Each: the transaction's own write first, the other writer's, the declaration, the order its
    // question reads along, the question; what the transaction's question and count give, then the
    // table's after its commit (`r1.pg`, an identity added `r1b.pg`).
    let cases: [(&str, &str, &str, Option<&str>, &str, i64, i64, i64, i64); 15] = [
        (ins, other, "CREATE INDEX t_b ON s.t (b)", Some("t_b"), n, 1, 2001, 2, 2002),
        ("UPDATE s.t SET b = 'n' WHERE id = 9", other, "CREATE INDEX t_b ON s.t (b)", Some("t_b"), n, 1, 2000, 2, 2001),
        (ins, "UPDATE s.t SET b = 'n' WHERE id = 5", "CREATE INDEX t_b ON s.t (b)", Some("t_b"), n, 1, 2001, 2, 2001),
        ("", other, "ALTER TABLE s.t ADD COLUMN c int DEFAULT 5", None, "SELECT count(*) FROM s.t WHERE c = 5", 2000, 2000, 2001, 2001),
        ("", other, "ALTER TABLE s.t ADD COLUMN c int DEFAULT 5", None, n, 0, 2000, 1, 2001),
        ("", other, "ALTER TABLE s.t ADD COLUMN c int", None, "SELECT count(*) FROM s.t WHERE c IS NULL", 2000, 2000, 2001, 2001),
        ("", other, "ALTER TABLE s.t DROP COLUMN a", None, n, 0, 2000, 1, 2001),
        ("", other, "ALTER TABLE s.t ALTER COLUMN a TYPE int", None, n, 1, 2001, 1, 2001),
        ("", other, "ALTER TABLE s.t ALTER COLUMN a TYPE int", None, "SELECT sum(a)::bigint FROM s.t", 99001, 2001, 99001, 2001),
        ("", "DELETE FROM s.t WHERE id = 7", "ALTER TABLE s.t ALTER COLUMN a TYPE int", None, "SELECT count(*) FROM s.t WHERE id = 7", 0, 1999, 0, 1999),
        ("", "UPDATE s.t SET b = 'n' WHERE id = 5", "ALTER TABLE s.t ALTER COLUMN a TYPE int", None, "SELECT count(*) FROM s.t WHERE b = 'x5'", 0, 2000, 0, 2000),
        ("", other, "ALTER TABLE s.t ALTER COLUMN b TYPE varchar", None, n, 0, 2000, 1, 2001),
        ("", other, "ALTER TABLE s.t ADD COLUMN c bigint GENERATED ALWAYS AS IDENTITY", None, "SELECT count(*) FROM s.t WHERE c IS NOT NULL", 2001, 2001, 2001, 2001),
        (ins, other, "ALTER TABLE s.t ALTER COLUMN a TYPE int", None, n, 2, 2002, 2, 2002),
        (ins, other, "ALTER TABLE s.t ADD COLUMN c int DEFAULT 5", None, n, 1, 2001, 2, 2002),
    ];
    let gin = "SELECT count(*) FROM s.t WHERE g @> '{7}'";
    let gins: [(&str, &str, &str, Option<&str>, &str, i64, i64, i64, i64); 2] = [
        ("", other, "CREATE INDEX t_g ON s.t USING gin (g)", None, gin, 200, 2000, 201, 2001),
        (ins, other, "CREATE INDEX t_g ON s.t USING gin (g)", None, gin, 201, 2001, 202, 2002),
    ];
    let mut wrong = Vec::new();
    for (i, begin) in ["BEGIN ISOLATION LEVEL REPEATABLE READ", "BEGIN ISOLATION LEVEL SERIALIZABLE"]
        .into_iter()
        .enumerate()
    {
        for (j, (own, other, declared, order, q, sees, holds, through, after)) in
            cases.into_iter().chain(gins).enumerate()
        {
            let path = tmp(&format!("declared-since-{i}-{j}.snail"));
            write(&path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
            let mut a = Snail::open_writing(&path).unwrap();
            a.execute(fill).unwrap();
            a.execute(begin).unwrap();
            let mut got = vec![count(&mut a, all, None)];
            if !own.is_empty() {
                a.execute(own).unwrap();
            }
            let mut b = Snail::open_writing(&path).unwrap();
            b.execute(other).unwrap();
            drop(b);
            match a.execute(declared) {
                Ok(_) => {
                    got.push(count(&mut a, q, order));
                    got.push(count(&mut a, all, None));
                    a.execute("COMMIT").unwrap();
                }
                Err(e) => {
                    got.push(format!("{declared}: {e}"));
                    got.push(String::new());
                    a.execute("ROLLBACK").unwrap();
                }
            }
            got.push(count(&mut a, q, order));
            got.push(count(&mut a, all, None));
            let want: Vec<String> = [2000, sees, holds, through, after]
                .iter()
                .map(|v| format!("{:?}", vec![Some(*v)]))
                .collect();
            if got != want {
                wrong.push(format!("{begin}: {own}; {other}; {declared}; {q}: {got:?}, 18.6 {want:?}"));
            }
            drop(a);
            if let Err(e) = Snail::open(&path).unwrap().census() {
                wrong.push(format!("{begin}: {declared}: census: {e}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
#[cfg(feature = "standalone")]
fn a_table_one_update_rewrote_keeps_its_page_maps_near_the_pages_its_insert_took() {
    // 20,000 rows over 18 blocks, every row updated once in place on the order: each block's map
    // names every row dead, and the key of the row that replaced it, the dead row's own.
    let path = tmp("rewrote-maps.snail");
    let catalog = Catalog::parse(
        "CREATE SCHEMA a; CREATE TABLE a.dst (id integer NOT NULL, w integer, PRIMARY KEY (id));",
    )
    .unwrap();
    write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO a.dst SELECT g, 1 FROM generate_series(1, 20000) g")
        .unwrap();
    // The page-map pages of the order's blocks, and the directory pages a read of every row reads.
    let pages = |path: &std::path::Path| {
        let mut maps: Vec<(u64, u64)> = Snail::open(path)
            .unwrap()
            .blocks()
            .unwrap()
            .into_iter()
            .filter(|b| b.column == "id")
            .map(|b| (b.block, b.map_pages))
            .collect();
        maps.dedup();
        let (got, round) = fresh(path).ask("SELECT sum(t.w) FROM a.dst t", None).unwrap();
        (maps.len(), maps.iter().map(|m| m.1).sum::<u64>(), round.directory_pages, ints64(got.column(0).as_ref())[0])
    };
    let inserted = pages(&path);
    w.execute("UPDATE a.dst SET w = w + 1 WHERE w >= 1").unwrap();
    let updated = pages(&path);
    eprintln!("blocks, map pages, directory pages read, sum: inserted {inserted:?}, updated {updated:?}");
    // Each block's map packed with its neighbours' at the commit: 18 maps in 2 directory pages read
    // with the top, then 3, where the maps lying alone took 19 and 116 (`ledgers/costs.md`, Y22 item
    // 2); the map pages are each block's map run, a shared page counted once for each map in it. In
    // files of 64 pages the inserted maps lie in a second page, 3 read.
    let inserted_directory = if weather::span() >= 128 { 2 } else { 3 };
    assert_eq!(inserted, (18, 18, inserted_directory, Some(20_000)));
    assert_eq!(updated, (18, 18, 3, Some(40_000)));
}
