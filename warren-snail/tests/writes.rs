//! Rows written into a snail by SQL statements: each answer afterwards as a snail written afresh
//! from the same rows gives it, writers beside writers and readers, a commit that never
//! finished, and the pages of a statement refused under exec --go-on after its draws wrote.

mod weather;

#[cfg(feature = "standalone")]
use std::collections::BTreeMap;
#[cfg(feature = "standalone")]
use warren_snail::read::instant;
use warren_snail::read::Snail;
use weather::*;

#[test]
#[cfg(feature = "standalone")]
fn rows_written_into_a_snail_answer_as_a_snail_written_afresh_from_the_same_rows() {
    let s = sample(20_000);
    let path = snail("writes", &s);
    let mut m = Model::of(&s);
    let mut w = Snail::open_writing(&path).unwrap();
    drop(Snail::open_writing(&path).unwrap());
    let at = |t: &str| instant(t).unwrap();

    // A network's new stations, then a reading written through its station.
    let d = w
        .execute(
            "INSERT INTO weather.stations (network_id, station_no, name) \
             VALUES (9001, 1, 'Sagres 1'), (9001, 2, 'Lisboa Geofísico 9')",
        )
        .unwrap();
    assert_eq!((d.statement, d.rows, d.generation), ("INSERT", 2, 2));
    m.stations.push((9001, 1, "Sagres 1".into()));
    m.stations.push((9001, 2, "Lisboa Geofísico 9".into()));
    let d = w
        .execute(
            "INSERT INTO weather.readings (reading_id, network_id, station_no, feed, observed_at, checked_at) \
             SELECT 2000001, s.network_id, s.station_no, 'AWS Main', '2022-12-24 10:00:00+00', NULL \
             FROM weather.stations s WHERE s.network_id = 9001 AND s.station_no = 1",
        )
        .unwrap();
    assert_eq!(d.rows, 1);
    m.readings.push((
        2000001,
        9001,
        1,
        "AWS Main".into(),
        at("2022-12-24 10:00:00+00"),
        None,
    ));

    // A reading is checked; a station is renamed, moving its row on the name's index; a reading
    // moves to another station, moving it on the table's order; a reading is deleted.
    // An update writes only the orders that hold a column it changes: the check the table's order
    // and the month's index; the feed the table's order alone; the name both of the stations'.
    let waiting = m.readings.iter().position(|r| r.5.is_none()).unwrap();
    let id = m.readings[waiting].0;
    let d = w
        .execute(&format!(
            "UPDATE weather.readings SET checked_at = '2023-01-03 12:00:00+00' WHERE reading_id = {id}"
        ))
        .unwrap();
    assert_eq!(d.orders, 2, "{d:?}");
    m.readings[waiting].5 = Some(at("2023-01-03 12:00:00+00"));
    let d = w
        .execute(&format!(
            "UPDATE weather.readings SET feed = 'AWS Backup' WHERE reading_id = {id}"
        ))
        .unwrap();
    assert_eq!(d.orders, 1, "{d:?}");
    m.readings[waiting].3 = "AWS Backup".into();
    let (n, st, _) = m.stations[100].clone();
    let d = w
        .execute(&format!(
            "UPDATE weather.stations SET name = 'Porto Santo 99' WHERE network_id = {n} AND station_no = {st}"
        ))
        .unwrap();
    assert_eq!(d.orders, 2, "{d:?}");
    m.stations[100].2 = "Porto Santo 99".into();
    let moved = 5000;
    let id = m.readings[moved].0;
    let (n2, st2, _) = m.stations[m.stations.len() / 2].clone();
    let d = w
        .execute(&format!(
            "UPDATE weather.readings SET network_id = {n2}, station_no = {st2} WHERE reading_id = {id}"
        ))
        .unwrap();
    assert_eq!((d.rows, d.orders), (1, 3));
    m.readings[moved].1 = n2;
    m.readings[moved].2 = st2;
    // Each order that moved a row marked it dead and chained it to its replacement; every entry
    // counts the dead rows its page map marks.
    let blocks = w.blocks().unwrap();
    for order in ["r_station", "r_month", "readings_pkey", "s_name"] {
        assert!(
            blocks.iter().any(|x| x.order == order && x.chains > 0),
            "{order} chains nothing"
        );
    }
    assert!(blocks.iter().all(|x| x.dead == x.dead_marked));
    let id = m.readings[7000].0;
    let d = w
        .execute(&format!(
            "DELETE FROM weather.readings WHERE reading_id = {id}"
        ))
        .unwrap();
    assert_eq!(d.rows, 1);
    m.readings.remove(7000);

    // More rows than one last page has room for, all from one station: a part of the block now
    // fills a page, so the commit cuts the block as a block written afresh is cut, and a read
    // narrowed to them finds nothing the writer's next commit prunes.
    let observed = |i: i64| format!("2023-0{}-1{} 08:00:00+00", 1 + i % 9, i % 10);
    let values: Vec<String> = (0..1500)
        .map(|i| {
            format!(
                "({}, 9001, 1, 'observer', '{}', NULL)",
                3_000_000 + i,
                observed(i)
            )
        })
        .collect();
    let d = w
        .execute(&format!(
            "INSERT INTO weather.readings (reading_id, network_id, station_no, feed, observed_at, checked_at) VALUES {}",
            values.join(", ")
        ))
        .unwrap();
    assert!(d.rewritten > 0, "{d:?}");
    for i in 0..1500i64 {
        m.readings.push((
            3_000_000 + i,
            9001,
            1,
            "observer".into(),
            at(&observed(i)),
            None,
        ));
    }
    let q =
        "SELECT r.reading_id FROM weather.readings r WHERE r.network_id = 9001 AND r.station_no = 1";
    let (found, round) = w.ask(q, Some("r_station")).unwrap();
    assert_eq!(
        (found.num_rows(), round.blocks_pruned),
        (1501, 0),
        "{round:?}"
    );

    // A transaction rolled back changes nothing; one committed is one generation.
    let listed = |s: &Snail| -> Vec<(String, u64, u64, u64)> {
        s.blocks()
            .unwrap()
            .into_iter()
            .map(|x| (x.order, x.block, x.rows, x.dead))
            .collect()
    };
    let standing = listed(&w);
    let before = w.execute("BEGIN").unwrap().generation;
    w.execute("DELETE FROM weather.readings WHERE network_id = 9001")
        .unwrap();
    let (gone, _) = w
        .ask(
            "SELECT count(*) FROM weather.readings r WHERE r.network_id = 9001",
            None,
        )
        .unwrap();
    assert_eq!(one(&gone), 0);
    assert_eq!(w.execute("ROLLBACK").unwrap().generation, before);
    assert_eq!(listed(&w), standing);
    w.execute("BEGIN").unwrap();
    let id = m.readings[42].0;
    w.execute(&format!(
        "DELETE FROM weather.readings WHERE reading_id = {id}"
    ))
    .unwrap();
    m.readings.remove(42);
    w.execute(
        "UPDATE weather.stations SET name = 'Faro 0' WHERE network_id = 9001 AND station_no = 2",
    )
    .unwrap();
    m.stations
        .iter_mut()
        .filter(|x| (x.0, x.1) == (9001, 2))
        .for_each(|x| x.2 = "Faro 0".into());
    let d = w.execute("COMMIT").unwrap();
    assert_eq!((d.generation, d.blocks_pruned), (before + 1, 0), "{d:?}");

    // A unique key is kept unique, a block's first key among them: the key finds it in the block
    // it begins.
    let e = w
        .execute("INSERT INTO weather.stations (network_id, station_no, name) VALUES (9001, 1, 'Faro 1')")
        .unwrap_err()
        .to_string();
    assert!(e.contains("unique"), "{e}");
    let first = blocks_first(&w, "stations_pkey", 2);
    let e = w
        .execute(&format!(
            "INSERT INTO weather.stations (network_id, station_no, name) VALUES ({}, {}, 'Faro 1')",
            first.0, first.1
        ))
        .unwrap_err()
        .to_string();
    assert!(e.contains("unique"), "{e}");

    let join =
        "JOIN weather.stations s ON s.network_id = r.network_id AND s.station_no = r.station_no";
    let questions: Vec<String> = vec![
        "SELECT count(*) FROM weather.readings r".to_string(),
        "SELECT r.feed, count(*) FROM weather.readings r GROUP BY r.feed".into(),
        format!("SELECT {MONTH} AS m, count(*) FROM weather.readings r WHERE {SPAN} GROUP BY 1"),
        format!("SELECT count(*) FROM weather.readings r WHERE {MONTH} = 12 AND {SPAN}"),
        format!("SELECT r.checked_at FROM weather.readings r WHERE {MONTH} = 12 AND {SPAN}"),
        "SELECT r.reading_id, r.station_no, r.checked_at FROM weather.readings r WHERE r.network_id = 9001".into(),
        format!("SELECT r.reading_id, r.feed FROM weather.readings r WHERE r.network_id = {n} AND r.station_no = {st}"),
        format!("SELECT s.station_no, s.name FROM weather.stations s WHERE s.network_id = {n}"),
        format!("SELECT r.reading_id, r.feed FROM weather.readings r WHERE r.network_id = {n2} AND r.station_no = {st2}"),
        "SELECT s.network_id, s.station_no FROM weather.stations s WHERE s.name = 'Porto Santo 99'".into(),
        format!(
            "SELECT r.reading_id, r.checked_at FROM weather.readings r WHERE {MONTH} = 12 \
             AND r.observed_at >= '2022-12-24 00:00:00+00' AND r.observed_at < '2022-12-25 00:00:00+00'"
        ),
        "SELECT s.name, count(*) FROM weather.stations s GROUP BY s.name".into(),
        "SELECT count(*) FROM weather.stations s WHERE s.name >= 'Lisboa' AND s.name < 'Lisbon'".into(),
        "SELECT r.reading_id FROM weather.readings r WHERE r.reading_id >= 2000000".into(),
        format!("SELECT s.name, count(*) FROM weather.readings r {join} WHERE {SPAN} GROUP BY s.name"),
    ];

    let afresh = m.written("writes-afresh");
    // Every order holds the live rows' counts, NULLs and text bytes a snail written afresh holds.
    let totals = |s: &Snail| {
        let mut t: BTreeMap<(String, String), (u64, u64, u64)> = Default::default();
        for x in s.blocks().unwrap() {
            let e = t.entry((x.order.clone(), x.column.clone())).or_default();
            e.0 += x.rows;
            e.1 += x.nulls;
            e.2 += x.bytes.unwrap_or(0);
        }
        t
    };
    assert_eq!(totals(&w), totals(&Snail::open(&afresh).unwrap()));
    same_answers(&mut w, &mut Snail::open(&afresh).unwrap(), &questions);
    drop(w);
    Snail::open(&path).unwrap().census().unwrap();
    // The file as committed, read by a snail opened after.
    same_answers(
        &mut Snail::open(&path).unwrap(),
        &mut Snail::open(&afresh).unwrap(),
        &questions,
    );
}

#[test]
#[cfg(not(feature = "standalone"))]
fn a_snail_built_for_postgresql_refuses_every_write() {
    let s = sample(1_000);
    let path = snail("refused", &s);
    let e = Snail::open_writing(&path).err().unwrap().to_string();
    assert!(e.contains("writes nothing"), "{e}");
}

#[test]
#[cfg(feature = "standalone")]
fn a_table_given_no_rows_is_written_empty_and_takes_rows() {
    let s = sample(2_000);
    let path = tmp("no-readings.snail");
    let catalog = warren_snail::catalog::Catalog::parse(DDL).unwrap();
    let written = write(
        &path,
        &catalog,
        &[("weather.stations".into(), stations(&s))],
    )
    .unwrap();
    let empty: Vec<&str> = written
        .iter()
        .filter(|w| w.rows == 0)
        .map(|w| w.order.as_str())
        .collect();
    assert_eq!(empty, ["r_station", "readings_pkey", "r_month"]);
    let (n, st) = stations_of(&s)[0];
    let mut w = Snail::open_writing(&path).unwrap();
    // Each count asked along every order that holds its columns.
    let counts = [
        (
            format!("SELECT count(*) FROM weather.readings r WHERE {MONTH} = 12"),
            ["r_station", "r_month"],
        ),
        (
            "SELECT count(*) FROM weather.readings r WHERE r.reading_id >= 0".to_string(),
            ["r_station", "readings_pkey"],
        ),
    ];
    for (q, orders) in &counts {
        for order in orders {
            assert_eq!(one(&w.ask(q, Some(order)).unwrap().0), 0, "{q} on {order}");
        }
    }
    w.execute(&format!(
        "INSERT INTO weather.readings (reading_id, network_id, station_no, feed, observed_at, checked_at) \
         VALUES (1, {n}, {st}, 'AWS Main', '2022-12-24 06:00:00+00', NULL), \
         (2, {n}, {st}, 'observer', '2022-11-02 18:00:00+00', '2022-11-03 09:00:00+00')"
    ))
    .unwrap();
    for ((q, orders), want) in counts.iter().zip([1, 2]) {
        for order in orders {
            assert_eq!(
                one(&w.ask(q, Some(order)).unwrap().0),
                want,
                "{q} on {order}"
            );
        }
    }
    let (b, _) = w
        .ask(
            &format!(
                "SELECT r.reading_id, r.feed FROM weather.readings r \
                 WHERE r.network_id = {n} AND r.station_no = {st}"
            ),
            None,
        )
        .unwrap();
    assert_eq!(
        bag(&b),
        [
            vec![Some("1".into()), Some("AWS Main".into())],
            vec![Some("2".into()), Some("observer".into())]
        ]
    );
}

#[test]
fn a_write_refused_leaves_no_file_behind() {
    let mut s = sample(2_000);
    s.feed[1_500] = "x".repeat(33);
    let path = tmp("refused-write.snail");
    let catalog = warren_snail::catalog::Catalog::parse(DDL).unwrap();
    // In files of 8 pages, the stations written before the refusal pass into further files.
    let e = warren_snail::write::write_spanned(&path, &catalog, &tables(&s), &[], 8)
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("is varchar(32) and a row holds 33 characters"),
        "{e}"
    );
    let dir = path.parent().unwrap();
    let left: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|f| f.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|f| f.starts_with("refused-write.snail"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
#[cfg(feature = "standalone")]
fn a_commit_stopped_short_of_its_root_leaves_the_file_as_it_was() {
    use warren_snail::file::Stop;
    let s = sample(5_000);
    let count = |path: &std::path::Path| -> i64 {
        let (b, _) = Snail::open(path)
            .unwrap()
            .ask("SELECT count(*) FROM weather.readings r", None)
            .unwrap();
        one(&b)
    };
    let gone = s.network_id.iter().filter(|&&n| n < 500).count() as i64;
    for stop in [Stop::BeforeRoot, Stop::HalfRoot] {
        let path = snail(&format!("stopped-{stop:?}"), &s);
        let mut w = Snail::open_writing(&path).unwrap();
        w.stop_at(Some(stop));
        let e = w
            .execute("DELETE FROM weather.readings WHERE network_id < 500")
            .unwrap_err()
            .to_string();
        assert!(e.contains("stopped"), "{e}");
        drop(w);
        assert_eq!(count(&path), 5_000, "{stop:?}");
        let mut w = Snail::open_writing(&path).unwrap();
        let d = w
            .execute("DELETE FROM weather.readings WHERE network_id < 500")
            .unwrap();
        assert_eq!((d.rows as i64, d.generation), (gone, 2), "{stop:?}");
        drop(w);
        assert_eq!(count(&path), 5_000 - gone, "{stop:?}");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_round_reads_the_file_as_it_stood_when_the_round_began() {
    let s = sample(5_000);
    let path = snail("as-it-stood", &s);
    let q = "SELECT count(*) FROM weather.readings r";
    let mut before = Snail::open(&path).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    let d = w
        .execute("DELETE FROM weather.readings WHERE network_id < 500")
        .unwrap();
    // Opened before the write, its first round reads what was committed when the round began, as
    // 18.6 takes a statement's snapshot at its start; so does the next.
    assert_eq!(one(&before.ask(q, None).unwrap().0), 5_000 - d.rows as i64);
    assert_eq!(one(&before.ask(q, None).unwrap().0), 5_000 - d.rows as i64);
    assert_eq!(one(&w.ask(q, None).unwrap().0), 5_000 - d.rows as i64);
}

#[test]
#[cfg(feature = "standalone")]
fn writers_of_different_blocks_write_side_by_side_and_both_commits_hold() {
    let s = sample(20_000);
    let path = snail("side-by-side", &s);
    let order = in_order(&s);
    let (a, b) = (order[10].2, order[order.len() - 10].2);
    let mut one = Snail::open_writing(&path).unwrap();
    let mut two = Snail::open_writing(&path).unwrap();
    one.execute("BEGIN").unwrap();
    one.execute(&format!(
        "UPDATE weather.readings SET feed = 'uno' WHERE reading_id = {a}"
    ))
    .unwrap();
    // The transaction writes the block it staged again.
    one.execute(&format!(
        "UPDATE weather.readings SET feed = 'one' WHERE reading_id = {a}"
    ))
    .unwrap();
    // The second writer's block is not the first's: it commits while the first holds its own.
    let d = two
        .execute(&format!(
            "UPDATE weather.readings SET feed = 'two' WHERE reading_id = {b}"
        ))
        .unwrap();
    assert_eq!(d.generation, 2);
    let d = one.execute("COMMIT").unwrap();
    assert_eq!(d.generation, 3);
    let mut r = Snail::open(&path).unwrap();
    assert_eq!(
        (feed_of(&mut r, a), feed_of(&mut r, b)),
        ("one".into(), "two".into())
    );
    r.census().unwrap();
}

#[test]
#[cfg(feature = "standalone")]
fn a_writer_of_a_block_another_writer_holds_waits_its_turn_and_a_reader_never_waits() {
    let s = sample(20_000);
    let path = snail("turns", &s);
    let order = in_order(&s);
    let (a, a2) = (order[10].2, order[11].2);
    let before = feed_of(&mut Snail::open(&path).unwrap(), a2);
    let mut one = Snail::open_writing(&path).unwrap();
    one.execute("BEGIN").unwrap();
    one.execute(&format!(
        "UPDATE weather.readings SET feed = 'one' WHERE reading_id = {a}"
    ))
    .unwrap();
    let p = path.clone();
    let waiter = std::thread::spawn(move || {
        let mut two = Snail::open_writing(&p).unwrap();
        let t = std::time::Instant::now();
        two.execute(&format!(
            "UPDATE weather.readings SET feed = 'two' WHERE reading_id = {a2}"
        ))
        .unwrap();
        t.elapsed()
    });
    // A reader reads the block the first writer holds, at once, as it stood.
    let p = path.clone();
    let reader = std::thread::spawn(move || {
        let t = std::time::Instant::now();
        let got = feed_of(&mut Snail::open(&p).unwrap(), a2);
        (got, t.elapsed())
    });
    let (got, read_in) = reader.join().unwrap();
    assert_eq!(got, before);
    assert!(
        read_in < std::time::Duration::from_millis(250),
        "{read_in:?}"
    );
    std::thread::sleep(std::time::Duration::from_millis(400));
    one.execute("COMMIT").unwrap();
    let waited = waiter.join().unwrap();
    assert!(
        waited >= std::time::Duration::from_millis(300),
        "{waited:?}"
    );
    let mut r = Snail::open(&path).unwrap();
    assert_eq!(
        (feed_of(&mut r, a), feed_of(&mut r, a2)),
        ("one".into(), "two".into())
    );
}

#[test]
#[cfg(feature = "standalone")]
fn pages_a_running_round_names_are_never_freed_and_are_reused_once_it_ends() {
    let s = sample(20_000);
    let path = snail("freed", &s);
    let order = in_order(&s);
    let id = order[10].2;
    let q = format!(
        "SELECT r.reading_id, r.feed FROM weather.readings r WHERE r.network_id = {} AND r.station_no = {}",
        order[10].0, order[10].1
    );
    let set = |i: u32| format!("UPDATE weather.readings SET feed = 'f{i}' WHERE reading_id = {id}");
    let mut held = Snail::open(&path).unwrap();
    // The pages free when the snail was written: none in one file, the pages passed over at each
    // file's end in several.
    let free = held.census().unwrap().free;
    let mut w = Snail::open_writing(&path).unwrap();
    w.ask(&q, None).unwrap();
    let mut reused = 0;
    for i in 0..20 {
        reused += w.execute(&set(i)).unwrap().pages_reused;
    }
    assert!(
        reused <= free,
        "a round holds the first generation: {reused} pages reused, {free} free before it"
    );
    // Its first round reads what was committed when the round began, the newest generation.
    let (got, _) = held.ask(&q, None).unwrap();
    assert_eq!(bag(&got), vec![vec![Some(id.to_string()), Some("f19".to_string())]]);
    drop(held);
    let len = snail_bytes(&path);
    for i in 20..40 {
        reused += w.execute(&set(i)).unwrap().pages_reused;
    }
    assert!(reused > 0);
    assert!(
        snail_bytes(&path) < len + 20 * 8 * 4096,
        "the file grows less once freed pages are reused"
    );
    // A snail that holds the pages it read, and reads again after its pages were freed and reused,
    // drops the ones reused: it reads them as they are now.
    let mut reading = Snail::open(&path).unwrap();
    assert_eq!(feed_of(&mut reading, id), "f39");
    for i in 40..43 {
        w.execute(&set(i)).unwrap();
    }
    // Its round moves to the newest generation and holds that one alone, so the pages it no longer
    // reads are freed and reused.
    assert_eq!(feed_of(&mut reading, id), "f42");
    // Read after every commit, it drops exactly the pages each commit reused, as the root lists
    // them, and keeps the rest.
    let mut later = 0;
    for i in 43..63 {
        later += w.execute(&set(i)).unwrap().pages_reused;
        assert_eq!(feed_of(&mut reading, id), format!("f{i}"));
    }
    assert!(later > 0);
    let mut r = Snail::open(&path).unwrap();
    let c = r.census().unwrap();
    assert!(c.free + c.waiting > 0, "{c:?}");
    assert_eq!(feed_of(&mut r, id), "f62");
    let (all, _) = r
        .ask("SELECT count(*) FROM weather.readings r", None)
        .unwrap();
    assert_eq!(one(&all), 20_000);
}

// A session holds no generation once opened, nor once its transaction ends, as 18.6's session
// holds no snapshot then: another writer's commits free and reuse the pages its snapshot named
// (`ledgers/costs.md`, Y16 item 5).
#[test]
#[cfg(feature = "standalone")]
fn a_session_holds_no_generation_once_opened_or_once_its_transaction_ends() {
    let s = sample(20_000);
    let order = in_order(&s);
    let id = order[10].2;
    let set = |i: u32| format!("UPDATE weather.readings SET feed = 'f{i}' WHERE reading_id = {id}");
    let q = format!("SELECT r.feed FROM weather.readings r WHERE r.reading_id = {id}");
    for ended in [false, true] {
        let path = snail(&format!("let-go-{ended}"), &s);
        let mut w = Snail::open_writing(&path).unwrap();
        let free = w.census().unwrap().free;
        let mut other = Snail::open_writing(&path).unwrap();
        if ended {
            other.execute("BEGIN ISOLATION LEVEL REPEATABLE READ").unwrap();
            other.execute(&q).unwrap();
            other.execute("COMMIT").unwrap();
        }
        let mut reused = 0;
        for i in 0..20 {
            reused += w.execute(&set(i)).unwrap().pages_reused;
        }
        assert!(
            reused > free,
            "ended {ended}: {reused} pages reused, {free} free before, the session holding none"
        );
        assert_eq!(feed_of(&mut other, id), "f19");
    }
}

// A question asked alone, and a READ COMMITTED transaction between its statements, hold no
// generation, as 18.6 holds no snapshot then; one that wrote holds it, as 18.6's holds back the
// dead rows of those who commit after it, and a REPEATABLE READ transaction holds its own
// (`ledgers/costs.md`, Y17 item 2).
#[test]
#[cfg(feature = "standalone")]
fn a_question_alone_and_a_read_committed_transaction_between_statements_hold_no_generation() {
    let s = sample(20_000);
    let order = in_order(&s);
    let (id, far) = (order[10].2, order[19_000].2);
    let set = |i: u32| format!("UPDATE weather.readings SET feed = 'f{i}' WHERE reading_id = {id}");
    let q = format!("SELECT r.feed FROM weather.readings r WHERE r.reading_id = {id}");
    let far_set = format!("UPDATE weather.readings SET feed = 'x' WHERE reading_id = {far}");
    for case in ["asked", "read committed read", "read committed write", "repeatable read"] {
        let path = snail(&format!("let-go-{}", case.replace(' ', "-")), &s);
        let mut w = Snail::open_writing(&path).unwrap();
        let free = w.census().unwrap().free;
        let mut other = Snail::open_writing(&path).unwrap();
        let before = Snail::open(&path).map(|mut r| feed_of(&mut r, id)).unwrap();
        match case {
            "asked" => {
                other.ask(&q, None).unwrap();
            }
            "read committed read" => {
                other.execute("BEGIN").unwrap();
                other.execute(&q).unwrap();
            }
            "read committed write" => {
                other.execute("BEGIN").unwrap();
                other.execute(&far_set).unwrap();
            }
            _ => {
                other.execute("BEGIN ISOLATION LEVEL REPEATABLE READ").unwrap();
                other.execute(&q).unwrap();
            }
        }
        let mut reused = 0;
        for i in 0..20 {
            reused += w.execute(&set(i)).unwrap().pages_reused;
        }
        match case {
            "read committed write" | "repeatable read" => {
                assert!(reused <= free, "{case}: {reused} reused, {free} free")
            }
            _ => assert!(reused > free, "{case}: {reused} reused, {free} free, none held"),
        }
        let seen = match case {
            "repeatable read" => before.clone(),
            _ => "f19".to_string(),
        };
        assert_eq!(feed_of(&mut other, id), seen, "{case}");
        if case != "asked" {
            other.execute("COMMIT").unwrap();
        }
        assert_eq!(feed_of(&mut other, id), "f19");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_program_killed_while_it_holds_a_round_lets_its_pages_go() {
    use std::io::BufRead;
    let s = sample(5_000);
    let path = snail("killed", &s);
    let id = in_order(&s)[10].2;
    // The pages free when the snail was written: none in one file, the pages passed over at each
    // file's end in several.
    let free = Snail::open(&path).unwrap().census().unwrap().free;
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_warren-snail"))
        .args(["hold", path.to_str().unwrap(), "--seconds", "60"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    std::io::BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line.trim(), "holding generation 1");
    let mut w = Snail::open_writing(&path).unwrap();
    let mut write = |i: i64| {
        w.execute(&format!(
            "UPDATE weather.readings SET feed = 'k{i}' WHERE reading_id = {id}"
        ))
        .unwrap()
        .pages_reused
    };
    // While the program holds its round, no page a commit frees is reused.
    let held: u64 = (0..5).map(&mut write).sum();
    assert!(held <= free, "{held} pages reused, {free} free before");
    child.kill().unwrap();
    child.wait().unwrap();
    // Once it is killed, they are.
    let after: u64 = (5..10).map(&mut write).sum();
    assert!(
        held + after > free,
        "{held} and {after} reused, {free} free before"
    );
}

#[test]
#[cfg(feature = "standalone")]
fn a_row_written_after_a_blocks_last_lies_in_a_tail_of_one_disk_page_and_the_pages_before_stay() {
    let s = sample(20_000);
    let path = snail("tail", &s);
    // Each column of each block of the readings: its counting unit, its data pages and their disk
    // pages.
    let listed = |s: &Snail| -> BTreeMap<(String, u64, String), (u64, u64, u64)> {
        s.blocks()
            .unwrap()
            .into_iter()
            .filter(|b| b.table == "weather.readings")
            .map(|b| {
                (
                    (b.order, b.block, b.column),
                    (b.k, b.data_pages, b.disk_pages),
                )
            })
            .collect()
    };
    let before = listed(&Snail::open(&path).unwrap());
    let (network, station) = busiest(&s);
    let mut w = Snail::open_writing(&path).unwrap();
    let insert = |w: &mut Snail, id: i64| {
        w.execute(&format!(
            "INSERT INTO weather.readings (reading_id, network_id, station_no, feed, observed_at, checked_at) \
             VALUES ({id}, {network}, {station}, 'AWS Main', '2022-06-15 10:00:00+00', NULL)"
        ))
        .unwrap()
    };
    // One row: each column of the block it lands in, on every order, gains one data page of one disk
    // page, whatever its counting unit, and every page before it stays as it lay.
    let d = insert(&mut w, 3_000_001);
    assert_eq!((d.rows, d.rewritten), (1, 0), "{d:?}");
    let once = listed(&w);
    assert_eq!(once.len(), before.len());
    let grown: Vec<_> = once
        .iter()
        .filter(|(at, now)| before[*at] != **now)
        .collect();
    assert!(!grown.is_empty());
    for (at, now) in &grown {
        let was = before[*at];
        assert_eq!(
            (now.0, now.1, now.2),
            (was.0, was.1 + 1, was.2 + 1),
            "{at:?}"
        );
    }
    let orders: std::collections::BTreeSet<&String> = grown.iter().map(|(at, _)| &at.0).collect();
    assert_eq!(orders.len(), 3, "{grown:?}");
    assert!(grown.iter().any(|(_, now)| now.0 > 1), "{grown:?}");
    // A second row goes into the same tail page, written afresh: no page more.
    insert(&mut w, 3_000_002);
    assert_eq!(listed(&w), once);
    let q = format!(
        "SELECT r.reading_id FROM weather.readings r \
         WHERE r.network_id = {network} AND r.station_no = {station}"
    );
    let mut r = fresh(&path);
    let (b, round) = r.ask(&q, None).unwrap();
    exact(&q, &round);
    let ids = ints64(b.column(0).as_ref());
    assert!(ids.contains(&Some(3_000_001)) && ids.contains(&Some(3_000_002)));
}

#[test]
#[cfg(feature = "standalone")]
fn a_block_statements_change_may_lie_in_two_files_and_a_block_written_whole_lies_in_one() {
    let s = sample(5_000);
    let path = snail_spanned("files-writes", &s, 64);
    let order = in_order(&s);
    let mut w = Snail::open_writing(&path).unwrap();
    // Readings checked one by one across the stations: each commit writes its pages where a free run
    // or the last file has room, and frees the pages it replaced.
    for (i, (_, _, id)) in order.iter().step_by(125).enumerate() {
        w.execute(&format!(
            "UPDATE weather.readings SET feed = 'f{i}' WHERE reading_id = {id}"
        ))
        .unwrap();
    }
    let files = |s: &Snail| -> Vec<u64> { s.blocks().unwrap().iter().map(|b| b.files).collect() };
    assert!(files(&w).iter().any(|&f| f > 1), "{:?}", files(&w));
    let questions = [
        (
            "SELECT r.feed, count(*) FROM weather.readings r GROUP BY r.feed",
            "r_station",
        ),
        (
            "SELECT r.observed_at, r.checked_at FROM weather.readings r \
             WHERE r.observed_at >= '2000-01-01 00:00:00+00'",
            "r_month",
        ),
        (
            "SELECT r.reading_id FROM weather.readings r WHERE r.reading_id > 0",
            "readings_pkey",
        ),
    ];
    let mut r = fresh(&path);
    let asked: Vec<_> = questions
        .iter()
        .map(|(q, o)| {
            let (b, round) = r.ask(q, Some(o)).unwrap();
            exact(q, &round);
            bag(&b)
        })
        .collect();
    // Read whole along each order, the blocks the statements changed are pruned by the writer's next
    // commit that writes, here of a station: each written whole, in one run, in one file.
    for ((q, o), want) in questions.iter().zip(&asked) {
        let (b, _) = w.ask(q, Some(o)).unwrap();
        assert_eq!(&bag(&b), want, "{q}");
    }
    let d = w
        .execute(
            "INSERT INTO weather.stations (network_id, station_no, name) VALUES (9001, 7, 'added')",
        )
        .unwrap();
    assert!(d.blocks_pruned > 0, "{d:?}");
    let readings: Vec<u64> = w
        .blocks()
        .unwrap()
        .iter()
        .filter(|b| b.table == "weather.readings")
        .map(|b| b.files)
        .collect();
    assert!(readings.iter().all(|&f| f == 1), "{readings:?}");
    for ((q, o), want) in questions.iter().zip(&asked) {
        let (b, round) = fresh(&path).ask(q, Some(o)).unwrap();
        exact(q, &round);
        assert_eq!(&bag(&b), want, "{q}");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn exec_going_on_counts_the_pages_a_refused_statement_s_draws_wrote() {
    // A SELECT whose draws run past the sequence's end is refused after three, which stay drawn,
    // their pages written: its row counts them, so the system's bytes agree and exec goes on.
    let path = tmp("exec-go-on.snail");
    let ddl = "CREATE TABLE t (id integer PRIMARY KEY); CREATE SEQUENCE q MAXVALUE 3;";
    let catalog = warren_snail::catalog::Catalog::parse(ddl).unwrap();
    warren_snail::write::write_released(&path, &catalog, &[], &[], span(), 18).unwrap();
    Snail::open_writing(&path)
        .unwrap()
        .execute("INSERT INTO t VALUES (1), (2), (3), (4), (5)")
        .unwrap();
    let statements = tmp("exec-go-on.sql");
    std::fs::write(&statements, "SELECT nextval('q') FROM t;\nSELECT 1;\n").unwrap();
    let done = tmp("exec-go-on.parquet");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_warren-snail"))
        .args(["exec", path.to_str().unwrap(), statements.to_str().unwrap(), "--out"])
        .arg(&done)
        .arg("--go-on")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{said} {}", String::from_utf8_lossy(&out.stderr));
    assert!(said.contains("2 statements, 4 pages written"), "{said}");
}

#[test]
#[cfg(feature = "standalone")]
fn exec_reads_a_copy_from_stdin_s_rows_among_its_statements_as_psql_does() {
    // A COPY … FROM STDIN takes the lines after it up to `\.`, among statements before and after
    // it, those after it naming no STDIN.
    let path = tmp("exec-copy.snail");
    let ddl = "CREATE TABLE t (id integer PRIMARY KEY, v text);";
    let catalog = warren_snail::catalog::Catalog::parse(ddl).unwrap();
    warren_snail::write::write_released(&path, &catalog, &[], &[], span(), 18).unwrap();
    let statements = tmp("exec-copy.sql");
    let mut text = String::from("INSERT INTO t VALUES (1, 'a;');\nINSERT INTO t\n VALUES (2, 'b');\n");
    text.push_str("COPY t FROM STDIN;\n3\tc\n4\td;\n\\.\n");
    for k in 5..=40 {
        text.push_str(&format!("INSERT INTO t VALUES ({k}, 'e');\n"));
    }
    std::fs::write(&statements, text).unwrap();
    let done = tmp("exec-copy.parquet");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_warren-snail"))
        .args(["exec", path.to_str().unwrap(), statements.to_str().unwrap(), "--out"])
        .arg(&done)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{said} {}", String::from_utf8_lossy(&out.stderr));
    assert!(said.contains("39 statements"), "{said}");
    let mut r = Snail::open(&path).unwrap();
    let (b, _) = r
        .ask("SELECT count(*), sum(id), string_agg(v, '' ORDER BY id) FROM t", None)
        .unwrap();
    let want = format!("a;bcd;{}", "e".repeat(36));
    assert_eq!(
        bag(&b),
        [vec![Some("40".to_string()), Some("820".to_string()), Some(want)]]
    );
}

/// `exec` of `sql` on a new snail of `t` and its procedures: what it printed, and each
/// statement's pages written and whether the system's bytes agreed, from its Parquet.
#[cfg(feature = "standalone")]
fn exec_counted(name: &str, sql: &str) -> (String, Vec<u64>, Vec<bool>) {
    use arrow::array::{Array, BooleanArray, UInt64Array};
    let path = tmp(&format!("{name}.snail"));
    let ddl = "CREATE TABLE t (k integer PRIMARY KEY, v integer);
        CREATE PROCEDURE p() LANGUAGE sql AS $$ INSERT INTO t VALUES (1, 1) $$;
        CREATE PROCEDURE u() LANGUAGE sql AS $$ UPDATE t SET v = v + 1 WHERE k = 1 $$;";
    let catalog = warren_snail::catalog::Catalog::parse(ddl).unwrap();
    warren_snail::write::write_released(&path, &catalog, &[], &[], span(), 18).unwrap();
    let statements = tmp(&format!("{name}.sql"));
    std::fs::write(&statements, sql).unwrap();
    let done = tmp(&format!("{name}.parquet"));
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_warren-snail"))
        .args(["exec", path.to_str().unwrap(), statements.to_str().unwrap(), "--out"])
        .arg(&done)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(out.status.success(), "{said} {}", String::from_utf8_lossy(&out.stderr));
    let (batches, _) = parquet_of(&done);
    let (mut pages, mut agrees) = (Vec::new(), Vec::new());
    for b in &batches {
        let p = b.column_by_name("pages_written").unwrap();
        let p = p.as_any().downcast_ref::<UInt64Array>().unwrap();
        let a = b.column_by_name("system_agrees").unwrap();
        let a = a.as_any().downcast_ref::<BooleanArray>().unwrap();
        pages.extend((0..p.len()).map(|i| p.value(i)));
        agrees.extend((0..a.len()).map(|i| a.value(i)));
    }
    (said, pages, agrees)
}

#[test]
#[cfg(feature = "standalone")]
fn exec_counts_the_pages_a_call_s_statements_write() {
    // A CALL's pages are its statements' and its own transaction's commit, as a plain INSERT's
    // are its own: the procedure that inserts writes what the INSERT alone writes.
    let (_, plain, agrees) = exec_counted("exec-call-plain", "INSERT INTO t VALUES (1, 1);\n");
    assert_eq!(agrees, [true]);
    let (said, pages, agrees) = exec_counted("exec-call", "CALL p();\nCALL u();\n");
    assert_eq!(agrees, [true, true], "{said}");
    assert_eq!(pages[0], plain[0], "{said}");
    assert!(pages[1] > 0, "{said}");
    assert!(said.contains(&format!("{} pages written", pages[0] + pages[1])), "{said}");
    // In a block, each CALL's pages wait for the COMMIT, which writes them.
    let (said, pages, agrees) =
        exec_counted("exec-call-block", "BEGIN;\nCALL p();\nCALL u();\nCOMMIT;\n");
    assert_eq!(agrees, [true; 4], "{said}");
    assert!(pages[3] > 0, "{said}");
}

#[test]
#[cfg(feature = "standalone")]
fn exec_counts_the_pages_a_temp_table_s_writes_take() {
    // The session's TEMP file, made by its first CREATE TEMP, and each write of a TEMP table count
    // as the statement's own pages, beside a plain INSERT's.
    let (said, pages, agrees) = exec_counted(
        "exec-temp",
        "CREATE TEMPORARY TABLE tt (a integer);\nINSERT INTO tt VALUES (1);\n\
         INSERT INTO t VALUES (1, 1);\nUPDATE tt SET a = 2;\nSELECT a FROM tt;\n",
    );
    assert_eq!(agrees, [true; 5], "{said}");
    let (_, plain, _) = exec_counted("exec-temp-plain", "INSERT INTO t VALUES (1, 1);\n");
    assert_eq!(pages[2], plain[0], "{said}");
    // In a block, the TEMP file made inside it.
    let (said, _, agrees) = exec_counted(
        "exec-temp-block",
        "BEGIN;\nCREATE TEMPORARY TABLE tt (a integer);\nINSERT INTO tt VALUES (1);\n\
         INSERT INTO t VALUES (1, 1);\nCOMMIT;\nINSERT INTO tt VALUES (2);\n",
    );
    assert_eq!(agrees, [true; 6], "{said}");
}

/// Each statement in a transaction rolled back, then the questions after it inside the same
/// transaction: every answer, `;` between rows, or the refusal's SQLSTATE and words.
#[cfg(feature = "standalone")]
fn rolled(w: &mut Snail, sql: &str, after: &[&str]) -> Vec<String> {
    let text = |w: &mut Snail, sql: &str| -> String {
        match w.execute(sql) {
            Ok(done) => done
                .answer
                .map(|b| {
                    w.text_of(&b)
                        .unwrap()
                        .into_iter()
                        .map(|r| {
                            r.into_iter()
                                .map(|v| v.unwrap_or_default())
                                .collect::<Vec<_>>()
                                .join("|")
                        })
                        .collect::<Vec<_>>()
                        .join(";")
                })
                .unwrap_or_default(),
            Err(e) => format!("{}: {e}", e.sqlstate().unwrap_or("")),
        }
    };
    w.execute("BEGIN").unwrap();
    let mut out = vec![text(w, sql)];
    for a in after {
        out.push(text(w, a));
    }
    w.execute("ROLLBACK").unwrap();
    out
}

// A write in a WITH, or under one, as 18.6 reads it: an UPDATE, a DELETE and an INSERT under a
// WITH of questions, each part reading it where it stands; a WITH holding an UPDATE or a DELETE read
// by the question, by another WITH query, by the statement's own write, or by none, run to its end
// all the same; every write on the statement's one snapshot, a row one write changed left by the
// writes after it.
#[test]
#[cfg(feature = "standalone")]
fn a_write_in_a_with_or_under_one_is_read_as_postgresql_reads_it() {
    let path = tmp("writes-with.snail");
    let ddl = "CREATE SCHEMA fo;
         CREATE TABLE fo.a (id integer PRIMARY KEY, g integer NOT NULL, name text);
         CREATE TABLE fo.b (id integer PRIMARY KEY, a_id integer NOT NULL, v integer);
         CREATE INDEX b_a ON fo.b (a_id);
         CREATE TABLE fo.z (id integer PRIMARY KEY, g integer);
         CREATE SEQUENCE fo.q;";
    write(&path, &warren_snail::catalog::Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for sql in [
        "INSERT INTO fo.a VALUES (1, 10, 'one'), (2, 10, 'two'), (3, 20, 'three'), (4, 20, 'four'), \
         (5, 30, 'five'), (6, 30, 'six')",
        "INSERT INTO fo.b VALUES (1, 1, 100), (2, 1, 200), (3, 2, 300), (4, 3, 400), (5, 3, 500), \
         (6, 4, 600), (7, 5, 700), (8, 6, 800)",
        "INSERT INTO fo.z VALUES (1, 10), (2, 20)",
    ] {
        w.execute(sql).unwrap();
    }
    const A: &str = "SELECT id, g FROM fo.a ORDER BY id";
    const B: &str = "SELECT count(*) FROM fo.b";
    let asked: Vec<(&str, Vec<&str>, Vec<&str>)> = vec![
        // Under a WITH of questions.
        ("WITH y AS (SELECT 1 AS i) UPDATE fo.a SET g = 7 WHERE id = (SELECT i FROM y)", vec![A], vec!["", "1|7;2|10;3|20;4|20;5|30;6|30"]),
        ("WITH y AS (SELECT 1 AS i) DELETE FROM fo.b WHERE id = (SELECT i FROM y)", vec![B], vec!["", "7"]),
        (
            "WITH y AS (SELECT id, g * 2 AS g2 FROM fo.a WHERE g = 10) UPDATE fo.a SET g = y.g2 FROM y \
             WHERE fo.a.id = y.id RETURNING fo.a.id, fo.a.g",
            vec![A],
            vec!["1|20;2|20", "1|20;2|20;3|20;4|20;5|30;6|30"],
        ),
        (
            "WITH y AS (SELECT max(g) AS m FROM fo.a) UPDATE fo.a SET g = (SELECT m FROM y) WHERE id < 3 \
             RETURNING id, g, (SELECT m + 1 FROM y)",
            vec![],
            vec!["1|30|31;2|30|31"],
        ),
        (
            "WITH y AS (SELECT 30 AS g) UPDATE fo.a t SET name = 'g' || t.g FROM y WHERE t.g = y.g \
             RETURNING t.id, t.name",
            vec![],
            vec!["5|g30;6|g30"],
        ),
        (
            "WITH y AS (SELECT 1 AS i), w AS (SELECT i + 1 AS j FROM y) UPDATE fo.a SET g = 0 \
             WHERE id IN (SELECT i FROM y UNION SELECT j FROM w) RETURNING id, g",
            vec![],
            vec!["1|0;2|0"],
        ),
        (
            "WITH y AS (SELECT id FROM fo.a WHERE g = 20) DELETE FROM fo.b USING y WHERE fo.b.a_id = y.id \
             RETURNING fo.b.id",
            vec![B],
            vec!["4;5;6", "5"],
        ),
        (
            "DELETE FROM fo.b USING (SELECT id FROM (SELECT id FROM fo.a WHERE g = 20) w) AS y \
             WHERE fo.b.a_id = y.id RETURNING fo.b.id",
            vec![B],
            vec!["4;5;6", "5"],
        ),
        (
            "WITH y AS (SELECT id FROM fo.a WHERE g = 30) DELETE FROM fo.b WHERE a_id IN (SELECT id FROM y) \
             RETURNING id, (SELECT count(*) FROM y)",
            vec![],
            vec!["7|2;8|2"],
        ),
        (
            "WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r WHERE n < 3) \
             DELETE FROM fo.b WHERE id IN (SELECT n FROM r) RETURNING id",
            vec![],
            vec!["1;2;3"],
        ),
        (
            "WITH y AS (SELECT id + 10 AS id, g FROM fo.a WHERE g = 10) INSERT INTO fo.a (id, g, name) \
             SELECT id, g, 'n' FROM y RETURNING id, (SELECT count(*) FROM y)",
            vec![],
            vec!["11|2;12|2"],
        ),
        // A query of the WITH that draws, read by several parts, one step the statement holds.
        ("SELECT setval('fo.q', 1, false)", vec![], vec!["1"]),
        (
            "WITH y AS (SELECT nextval('fo.q') AS i) UPDATE fo.a SET g = (SELECT i FROM y) WHERE id = 1 \
             RETURNING id, g, (SELECT i FROM y)",
            vec!["SELECT nextval('fo.q')"],
            vec!["1|1|1", "2"],
        ),
        ("SELECT setval('fo.q', 1, false)", vec![], vec!["1"]),
        (
            "WITH y AS (SELECT nextval('fo.q') AS i FROM generate_series(1, 2)) DELETE FROM fo.b \
             WHERE id IN (SELECT i FROM y) RETURNING id, (SELECT max(i) FROM y)",
            vec!["SELECT nextval('fo.q')"],
            vec!["1|2;2|2", "3"],
        ),
        // A WITH holding an UPDATE or a DELETE.
        (
            "WITH x AS (UPDATE fo.a SET g = g + 1 WHERE g = 10 RETURNING id, g) SELECT a.id, a.g, x.g \
             FROM fo.a a JOIN x ON x.id = a.id ORDER BY a.id",
            vec![A],
            vec!["1|10|11;2|10|11", "1|11;2|11;3|20;4|20;5|30;6|30"],
        ),
        (
            "WITH x AS (DELETE FROM fo.b WHERE v > 600 RETURNING id), y AS (SELECT count(*) AS n FROM x) \
             SELECT n FROM y",
            vec![B],
            vec!["2", "6"],
        ),
        (
            "WITH x AS (DELETE FROM fo.b WHERE id = 1 RETURNING a_id) INSERT INTO fo.z (id, g) \
             SELECT a_id + 100, 1 FROM x",
            vec!["SELECT id, g FROM fo.z ORDER BY id", B],
            vec!["", "1|10;2|20;101|1", "7"],
        ),
        (
            "WITH x AS (UPDATE fo.a SET g = 0 WHERE id = 1 RETURNING id) UPDATE fo.b SET v = 0 \
             WHERE a_id IN (SELECT id FROM x) RETURNING id, v",
            vec!["SELECT g FROM fo.a WHERE id = 1"],
            vec!["1|0;2|0", "0"],
        ),
        (
            "WITH x AS (DELETE FROM fo.b WHERE a_id = 6 RETURNING a_id) DELETE FROM fo.a \
             WHERE id IN (SELECT a_id FROM x) RETURNING id",
            vec!["SELECT count(*) FROM fo.a", B],
            vec!["6", "5", "7"],
        ),
        (
            "WITH x AS (UPDATE fo.a SET g = 99 WHERE id = 2) SELECT id, g FROM fo.a WHERE id = 2",
            vec!["SELECT g FROM fo.a WHERE id = 2"],
            vec!["2|10", "99"],
        ),
        ("WITH x AS (DELETE FROM fo.b WHERE id = 1 RETURNING id) SELECT 1 FROM x LIMIT 0", vec![B], vec!["", "7"]),
        (
            "WITH x AS (UPDATE fo.a SET g = 1 WHERE id = 1 RETURNING id), \
             y AS (UPDATE fo.a SET g = 2 WHERE id = 1 RETURNING id) SELECT id FROM x UNION ALL SELECT id FROM y",
            vec!["SELECT g FROM fo.a WHERE id = 1"],
            vec!["1", "1"],
        ),
        (
            "WITH x AS (UPDATE fo.a SET g = 1 WHERE id = 1 RETURNING id), \
             y AS (UPDATE fo.a SET g = 2 WHERE id = 1 RETURNING id) SELECT 1",
            vec!["SELECT g FROM fo.a WHERE id = 1"],
            vec!["1", "2"],
        ),
        (
            "WITH x AS (DELETE FROM fo.b WHERE id = 1 RETURNING id) DELETE FROM fo.b WHERE id = 1 RETURNING id",
            vec![B],
            vec!["1", "7"],
        ),
        // RETURNING's subqueries read the statement's snapshot.
        ("UPDATE fo.a SET g = 0 WHERE id = 1 RETURNING id, (SELECT sum(g) FROM fo.a)", vec![], vec!["1|120"]),
        ("INSERT INTO fo.a (id, g) VALUES (9, 9) RETURNING id, (SELECT count(*) FROM fo.a)", vec![], vec!["9|6"]),
        ("DELETE FROM fo.a WHERE id = 1 RETURNING id, (SELECT count(*) FROM fo.a)", vec![], vec!["1|6"]),
        (
            "INSERT INTO fo.a (id, g) SELECT id + 10, g FROM fo.a WHERE g = 10 \
             RETURNING id, (SELECT count(*) FROM fo.a)",
            vec![],
            vec!["11|6;12|6"],
        ),
        (
            "WITH y AS (SELECT count(*) AS n FROM fo.a) UPDATE fo.a SET g = 1 WHERE id = 1 \
             RETURNING id, (SELECT n FROM y)",
            vec![],
            vec!["1|6"],
        ),
        (
            "WITH x AS (INSERT INTO fo.z VALUES (3, 30) RETURNING id), y AS (SELECT count(*) AS n FROM fo.z) \
             SELECT (SELECT n FROM y), (SELECT id FROM x)",
            vec!["SELECT count(*) FROM fo.z"],
            vec!["2|3", "3"],
        ),
        // Refused in 18.6's words.
        (
            "WITH x AS (UPDATE fo.a SET g = 1 WHERE id = 1 RETURNING nosuch) SELECT * FROM x",
            vec![],
            vec!["42703: column \"nosuch\" does not exist"],
        ),
        (
            "WITH y AS (SELECT 1 AS i) UPDATE fo.a SET g = 7 WHERE id = (SELECT i FROM y, y z)",
            vec![],
            vec!["42702: column reference \"i\" is ambiguous"],
        ),
        (
            "WITH y AS (SELECT 1 AS i) DELETE FROM fo.b USING y WHERE fo.b.id = y.nosuch",
            vec![],
            vec!["42703: column y.nosuch does not exist"],
        ),
        (
            "WITH y AS (SELECT 1 AS i, 2 AS i2) UPDATE fo.a SET g = (SELECT i FROM y) WHERE id = 1 \
             RETURNING (SELECT * FROM y)",
            vec![],
            vec!["42601: subquery must return only one column"],
        ),
        (
            "WITH x AS (DELETE FROM fo.b WHERE id = 1) SELECT * FROM x",
            vec![],
            vec!["0A000: WITH query \"x\" does not have a RETURNING clause"],
        ),
        // A write that returned no row: its RETURNING's star typed as its table's columns.
        (
            "WITH m AS (DELETE FROM fo.a AS t WHERE false RETURNING 'D'::text, t.*) SELECT * FROM m \
             UNION ALL SELECT 'x', 1, 2, 'n'",
            vec![],
            vec!["x|1|2|n"],
        ),
        (
            "SELECT * FROM (WITH x AS (DELETE FROM fo.b WHERE id = 1 RETURNING id) SELECT id FROM x) s",
            vec![],
            vec!["0A000: WITH clause containing a data-modifying statement must be at the top level"],
        ),
    ];
    for (sql, after, want) in asked {
        assert_eq!(rolled(&mut w, sql, &after), want, "{sql}");
    }
}

// A write's RETURNING reading the relations its FROM or USING joins it with, as 18.6 reads it: each
// row returned with the values of the row it was joined with, under a star after the table's own,
// with or without a WITH around the write.
#[test]
#[cfg(feature = "standalone")]
fn a_write_s_returning_reads_the_relations_its_from_or_using_joined_it_with() {
    let path = tmp("writes-returned-from.snail");
    let ddl = "CREATE SCHEMA fo;
         CREATE TABLE fo.a (id integer PRIMARY KEY, g integer NOT NULL, name text);
         CREATE TABLE fo.b (id integer PRIMARY KEY, a_id integer NOT NULL, v integer);
         CREATE INDEX b_a ON fo.b (a_id);
         CREATE TABLE fo.z (id integer PRIMARY KEY, g integer);
         CREATE SEQUENCE fo.q;";
    write(&path, &warren_snail::catalog::Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for sql in [
        "INSERT INTO fo.a VALUES (1, 10, 'one'), (2, 10, 'two'), (3, 20, 'three'), (4, 20, 'four'), \
         (5, 30, 'five'), (6, 30, 'six')",
        "INSERT INTO fo.b VALUES (1, 1, 100), (2, 1, 200), (3, 2, 300), (4, 3, 400), (5, 3, 500), \
         (6, 4, 600), (7, 5, 700), (8, 6, 800)",
        "INSERT INTO fo.z VALUES (1, 10), (2, 20)",
    ] {
        w.execute(sql).unwrap();
    }
    let asked: Vec<(&str, &str)> = vec![
        (
            "UPDATE fo.a t SET name = 'g' || t.g FROM fo.b y WHERE t.id = y.id RETURNING t.id, y.id",
            "1|1;2|2;3|3;4|4;5|5;6|6",
        ),
        (
            "UPDATE fo.a t SET name = 'g' || t.g FROM (SELECT 30 AS g) y WHERE t.g = y.g \
             RETURNING t.id, t.name, y.g",
            "5|g30|30;6|g30|30",
        ),
        (
            "DELETE FROM fo.b USING fo.a y WHERE fo.b.a_id = y.id AND y.g = 10 RETURNING fo.b.id, y.id",
            "1|1;2|1;3|2",
        ),
        (
            "UPDATE fo.a t SET g = t.g + 1 FROM fo.z y WHERE t.id = y.id RETURNING *",
            "1|11|one|1|10;2|11|two|2|20",
        ),
        (
            "UPDATE fo.a t SET g = t.g + y.g FROM fo.z y WHERE t.id = y.id \
             RETURNING y.*, t.g, t.name || ':' || y.g AS mixed",
            "1|10|20|one:10;2|20|30|two:20",
        ),
        (
            "UPDATE fo.a t SET g = 0 FROM fo.b y JOIN fo.z z ON z.id = y.a_id WHERE t.id = y.id \
             RETURNING t.id, y.v, z.g",
            "1|100|10;2|200|10;3|300|20",
        ),
        (
            "UPDATE fo.a t SET g = 0 FROM fo.b y WHERE t.id = y.a_id RETURNING t.id, y.a_id",
            "1|1;2|2;3|3;4|4;5|5;6|6",
        ),
        (
            "UPDATE fo.a t SET g = 5 FROM fo.z y WHERE t.id = y.id RETURNING old.g, new.g, y.g",
            "10|5|10;10|5|20",
        ),
        (
            "UPDATE fo.a t SET g = 5 FROM fo.z y WHERE t.id = y.id RETURNING y",
            "(1,10);(2,20)",
        ),
        (
            "DELETE FROM fo.b USING fo.z y WHERE fo.b.a_id = y.id RETURNING *",
            "1|1|100|1|10;2|1|200|1|10;3|2|300|2|20",
        ),
        (
            "DELETE FROM fo.b b USING (SELECT id FROM fo.a WHERE g = 20) AS y WHERE b.a_id = y.id \
             RETURNING b.id, y.id, y.*",
            "4|3|3;5|3|3;6|4|4",
        ),
        (
            "WITH w AS (SELECT id, g FROM fo.z) UPDATE fo.a t SET g = w.g * 10 FROM w \
             WHERE t.id = w.id RETURNING t.id, t.g, w.g",
            "1|100|10;2|200|20",
        ),
        (
            "WITH w AS (SELECT id FROM fo.z) DELETE FROM fo.b USING w WHERE fo.b.a_id = w.id \
             RETURNING fo.b.id, w.id",
            "1|1;2|1;3|2",
        ),
        (
            "WITH x AS (UPDATE fo.a t SET g = 7 FROM fo.z y WHERE t.id = y.id RETURNING t.id, y.g) \
             SELECT * FROM x ORDER BY id",
            "1|10;2|20",
        ),
        (
            "UPDATE fo.a t SET g = 9 FROM fo.z y WHERE t.id = y.id RETURNING t.id, nextval('fo.q'), y.g",
            "1|1|10;2|2|20",
        ),
        // Inside a WITH the statement pulls a row at a time.
        (
            "WITH x AS (UPDATE fo.a t SET g = 7 FROM fo.z y WHERE t.id = y.id RETURNING t.id, y.g) \
             SELECT id, g, nextval('fo.q') FROM x ORDER BY id",
            "1|10|3;2|20|4",
        ),
        (
            "WITH x AS (DELETE FROM fo.b USING fo.z y WHERE fo.b.a_id = y.id RETURNING fo.b.id, y.g) \
             SELECT id, g, nextval('fo.q') FROM x ORDER BY id",
            "1|10|5;2|10|6;3|20|7",
        ),
        (
            "UPDATE fo.a t SET g = 9 FROM fo.z y WHERE t.id = y.id RETURNING t.id, q.g",
            "42P01: missing FROM-clause entry for table \"q\"",
        ),
        // MERGE's RETURNING of its source: the row each clause met, none under NOT MATCHED BY
        // SOURCE; its star the source's columns, then the target's.
        (
            "MERGE INTO fo.a t USING fo.z s ON t.id = s.id WHEN MATCHED THEN UPDATE SET g = s.g + 1 \
             RETURNING merge_action(), t.id, t.g, s.g",
            "UPDATE|1|11|10;UPDATE|2|21|20",
        ),
        (
            "MERGE INTO fo.a t USING fo.z s ON t.id = s.id WHEN MATCHED THEN DELETE \
             RETURNING merge_action(), s.*",
            "DELETE|1|10;DELETE|2|20",
        ),
        (
            "MERGE INTO fo.a t USING fo.z s ON t.id = s.id WHEN MATCHED THEN DELETE RETURNING *",
            "1|10|1|10|one;2|20|2|10|two",
        ),
        (
            "MERGE INTO fo.a t USING fo.z s ON t.id = s.id WHEN NOT MATCHED BY SOURCE AND t.id > 4 \
             THEN UPDATE SET g = -1 RETURNING merge_action(), t.id, s.id, s.g",
            "UPDATE|6||;UPDATE|5||",
        ),
        // A WHEN NOT MATCHED … INSERT: each row it wrote with the source's row it was made from.
        (
            "MERGE INTO fo.z t USING fo.a s ON t.id = s.id WHEN MATCHED THEN UPDATE SET g = 0 \
             WHEN NOT MATCHED THEN INSERT VALUES (s.id, s.g) RETURNING merge_action(), t.id, s.g, s.name",
            "UPDATE|1|10|one;UPDATE|2|10|two;INSERT|6|30|six;INSERT|5|30|five;INSERT|4|20|four;\
             INSERT|3|20|three",
        ),
        (
            "MERGE INTO fo.z t USING fo.a s ON t.id = s.id WHEN NOT MATCHED THEN \
             INSERT VALUES (s.id, -s.g) RETURNING *",
            "6|30|six|6|-30;5|30|five|5|-30;4|20|four|4|-20;3|20|three|3|-20",
        ),
        (
            "MERGE INTO fo.z t USING fo.a s ON t.id = s.id WHEN NOT MATCHED AND s.g > 20 THEN \
             INSERT (id) VALUES (s.id + 10) RETURNING t.*, s.*",
            "16||6|30|six;15||5|30|five",
        ),
        (
            "MERGE INTO fo.z t USING (SELECT id, g * 2 AS w FROM fo.a) s ON t.id = s.id \
             WHEN NOT MATCHED THEN INSERT VALUES (s.id, s.w) RETURNING t.id, s.w, s",
            "6|60|(6,60);5|60|(5,60);4|40|(4,40);3|40|(3,40)",
        ),
        (
            "MERGE INTO fo.z t USING fo.a s ON t.id = s.id WHEN NOT MATCHED AND s.id = 6 THEN \
             INSERT VALUES (s.id, 1) WHEN NOT MATCHED THEN INSERT VALUES (s.id, 2) \
             RETURNING merge_action(), t.g, s.id",
            "INSERT|1|6;INSERT|2|5;INSERT|2|4;INSERT|2|3",
        ),
        (
            "MERGE INTO fo.z t USING fo.a AS \"S\" ON t.id = \"S\".id WHEN NOT MATCHED THEN \
             INSERT VALUES (\"S\".id, \"S\".g) RETURNING t.id, \"S\".name",
            "6|six;5|five;4|four;3|three",
        ),
        (
            "MERGE INTO fo.z t USING (SELECT * FROM fo.a WHERE id > 1) s ON t.id = s.id \
             WHEN NOT MATCHED BY SOURCE THEN DELETE WHEN NOT MATCHED THEN INSERT VALUES (s.id, s.g) \
             RETURNING merge_action(), t.id, s.id, s.name",
            "DELETE|1||;INSERT|5|5|five;INSERT|6|6|six;INSERT|4|4|four;INSERT|3|3|three",
        ),
        (
            "MERGE INTO fo.z t USING (SELECT * FROM fo.a WHERE id > 99) s ON t.id = s.id \
             WHEN NOT MATCHED THEN INSERT VALUES (s.id, s.g) RETURNING s.name",
            "",
        ),
        (
            "MERGE INTO fo.z t USING fo.a AS \"S\" ON t.id = \"S\".id WHEN NOT MATCHED BY SOURCE \
             THEN UPDATE SET g = -1 WHEN MATCHED THEN DELETE RETURNING merge_action(), t.id, \"S\".id",
            "DELETE|1|1;DELETE|2|2",
        ),
        (
            "MERGE INTO fo.z t USING fo.a s ON t.id = s.id WHEN NOT MATCHED THEN \
             INSERT VALUES (s.id, s.g) RETURNING t.id, s.g + t.g AS both, s.name || '!'",
            "6|60|six!;5|60|five!;4|40|four!;3|40|three!",
        ),
        (
            "MERGE INTO fo.a t USING fo.z s ON t.id = s.id WHEN NOT MATCHED BY SOURCE AND t.id = 6 \
             THEN DELETE WHEN MATCHED THEN UPDATE SET name = 'm' RETURNING merge_action(), s.*, t.name",
            "UPDATE|1|10|m;UPDATE|2|20|m;DELETE|||six",
        ),
        (
            "MERGE INTO fo.a t USING (SELECT id, g * 2 AS g2 FROM fo.z) s ON t.id = s.id \
             WHEN NOT MATCHED BY SOURCE AND t.id = 6 THEN DELETE WHEN MATCHED THEN UPDATE SET name = 'm' \
             RETURNING merge_action(), s.*, t.name",
            "UPDATE|1|20|m;UPDATE|2|40|m;DELETE|||six",
        ),
        (
            "MERGE INTO fo.a t USING (SELECT id, g * 2 AS g2 FROM fo.z) s ON t.id = s.id \
             WHEN MATCHED THEN UPDATE SET g = s.g2 RETURNING t.id, t.g, s.g2",
            "1|20|20;2|40|40",
        ),
        // Each joined value of the type 18.6's analysis gives its column (W104).
        (
            "UPDATE fo.a t SET g = 0 FROM (SELECT id, g * 2 AS g2 FROM fo.z) s WHERE t.id = s.id \
             RETURNING t.id, pg_typeof(s.g2)::text",
            "1|integer;2|integer",
        ),
        (
            "DELETE FROM fo.a t USING (SELECT id, g + 1 AS g1, g::smallint AS gs, g * 2.5 AS gn \
             FROM fo.z) s WHERE t.id = s.id RETURNING t.id, pg_typeof(s.g1)::text, \
             pg_typeof(s.gs)::text, pg_typeof(s.gn)::text",
            "1|integer|smallint|numeric;2|integer|smallint|numeric",
        ),
        (
            "UPDATE fo.a t SET g = 0 FROM (SELECT id, count(*) AS c, sum(g) AS sg FROM fo.z \
             GROUP BY id) s WHERE t.id = s.id RETURNING t.id, pg_typeof(s.c)::text, \
             pg_typeof(s.sg)::text",
            "1|bigint|bigint;2|bigint|bigint",
        ),
        (
            "MERGE INTO fo.a t USING (SELECT id, g * 2 AS g2 FROM fo.z) s ON t.id = s.id \
             WHEN MATCHED THEN UPDATE SET g = 0 RETURNING t.id, pg_typeof(s.g2)::text",
            "1|integer;2|integer",
        ),
        // Through a WITH around the write, each of its columns of that type too (W104's rest).
        (
            "WITH x AS (UPDATE fo.a t SET g = 0 FROM (SELECT id, g * 2 AS g2 FROM fo.z) s WHERE t.id = s.id \
             RETURNING t.id, s.g2) SELECT id, pg_typeof(g2)::text FROM x",
            "1|integer;2|integer",
        ),
        (
            "WITH x AS (UPDATE fo.a t SET g = 0 FROM (SELECT id, g * 2 AS g2 FROM fo.z) s WHERE t.id = s.id \
             RETURNING t.id, pg_typeof(s.g2)::text AS ty) SELECT * FROM x",
            "1|integer;2|integer",
        ),
        (
            "WITH x AS (DELETE FROM fo.a t USING (SELECT id, g + 1 AS g1, g::smallint AS gs FROM fo.z) s \
             WHERE t.id = s.id RETURNING t.id, s.g1, s.gs) SELECT id, pg_typeof(g1)::text, pg_typeof(gs)::text FROM x",
            "1|integer|smallint;2|integer|smallint",
        ),
        (
            "WITH x AS (UPDATE fo.a t SET g = 0 FROM (SELECT id, count(*) AS c, sum(g) AS sg FROM fo.z GROUP BY id) s \
             WHERE t.id = s.id RETURNING t.id, s.c, s.sg) SELECT id, pg_typeof(c)::text, pg_typeof(sg)::text FROM x",
            "1|bigint|bigint;2|bigint|bigint",
        ),
        (
            "WITH x AS (UPDATE fo.a t SET g = 0 FROM (SELECT id, g * 2 AS g2 FROM fo.z) s WHERE t.id = s.id \
             RETURNING t.id, s.g2) SELECT id, g2 + 2147483647 FROM x",
            "22003: integer out of range",
        ),
        (
            "WITH x AS (UPDATE fo.a t SET g = 0 FROM (SELECT id, g * 2 AS g2 FROM fo.z) s WHERE t.id = s.id \
             RETURNING t.id, s.g2) INSERT INTO fo.z SELECT id + 10, g2 FROM x RETURNING id, pg_typeof(g)::text",
            "11|integer;12|integer",
        ),
        (
            "WITH x AS (UPDATE fo.a t SET g = 0 FROM (SELECT id, g * 2 AS g2 FROM fo.z) s WHERE t.id = s.id \
             RETURNING t.id, s.g2, nextval('fo.q') > 0 AS n) SELECT id, pg_typeof(g2)::text, n FROM x",
            "1|integer|t;2|integer|t",
        ),
        (
            "WITH x AS (UPDATE fo.a t SET g = 0 FROM (SELECT id, g * 2 AS g2, nextval('fo.q') AS n FROM fo.z) s \
             WHERE t.id = s.id RETURNING t.id, s.g2) SELECT id, pg_typeof(g2)::text FROM x",
            "1|integer;2|integer",
        ),
        (
            "WITH x AS (DELETE FROM fo.a t USING (SELECT id, g::smallint AS gs FROM fo.z) s WHERE t.id = s.id \
             RETURNING t.id, s.gs, nextval('fo.q') > 0 AS n) SELECT id, pg_typeof(gs)::text, n FROM x",
            "1|smallint|t;2|smallint|t",
        ),
        (
            "WITH x AS (UPDATE fo.a t SET g = 0 FROM (SELECT id, g * 2 AS g2 FROM fo.z) s WHERE t.id = s.id \
             RETURNING t.id, s.g2) SELECT id, pg_typeof(g2)::text, nextval('fo.q') > 0 FROM x",
            "1|integer|t;2|integer|t",
        ),
    ];
    for (sql, want) in asked {
        let got = rolled(&mut w, sql, &[]);
        // Rows a set's order does not fix, as a set.
        let mut rows: Vec<&str> = got[0].split(';').collect();
        rows.sort();
        let mut wanted: Vec<&str> = want.split(';').collect();
        wanted.sort();
        assert_eq!(rows, wanted, "{sql}");
    }
}

// A name alone in a write's RETURNING read over every relation of its FROM or USING, as 18.6 reads a
// select list's (asked 2026-12-13 in `warren_snail_probe_line6`, `tmp/wrong34y/w392c.probe`,
// `sel.probe`), W392: a derived table's, a VALUES list's, a WITH query's, a table's and a call's
// column definition list's column, inside an expression and a subquery too; ambiguous where two
// relations bear it; a column of the name before a relation's whole row.
#[test]
#[cfg(feature = "standalone")]
fn a_name_alone_in_a_write_s_returning_reads_every_relation_of_its_from_or_using() {
    let path = tmp("writes-returned-alone.snail");
    let ddl = "CREATE SCHEMA s;
         CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer);
         CREATE TABLE s.dv (k integer PRIMARY KEY, v integer, w integer);
         CREATE FUNCTION s.vs(n integer) RETURNS SETOF record LANGUAGE sql AS 'SELECT id, w FROM s.u WHERE id <= n';";
    write(&path, &warren_snail::catalog::Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for sql in [
        "INSERT INTO s.u VALUES (1, 'q', 1), (2, 'r', 2), (3, 's', 3)",
        "INSERT INTO s.dv VALUES (1, 1, 1), (2, 2, 2)",
    ] {
        w.execute(sql).unwrap();
    }
    for (sql, want) in [
        ("UPDATE s.u SET n = 5 FROM (SELECT 7 AS z) q WHERE id = 1 RETURNING z", "7"),
        ("UPDATE s.u SET n = 5 FROM (VALUES (8)) v(z) WHERE id = 1 RETURNING z", "8"),
        ("DELETE FROM s.u USING (VALUES (8)) v(z) WHERE id = 1 RETURNING z, id", "8|1"),
        ("UPDATE s.u SET n = 5 FROM (SELECT 7 AS z) q WHERE id = 1 RETURNING z + 1, id", "8|1"),
        ("UPDATE s.u SET n = 5 FROM (VALUES (8, 9)) v(z, y) WHERE id = 1 RETURNING y, z", "9|8"),
        ("UPDATE s.u SET n = 5 FROM (VALUES (8)) AS v WHERE id = 1 RETURNING column1", "8"),
        ("UPDATE s.u SET n = 5 FROM (VALUES (8)) v(z) WHERE id = 1 RETURNING (SELECT z)", "8"),
        (
            "UPDATE s.u SET n = 5 FROM (SELECT 7 AS z) q WHERE id = 1 RETURNING (SELECT z FROM s.dv LIMIT 1)",
            "7",
        ),
        ("UPDATE s.u SET n = 5 FROM (VALUES (8)) v(z) WHERE id = 1 RETURNING old.n, new.n, z", "1|5|8"),
        (
            "WITH w AS (UPDATE s.u SET n = 5 FROM (VALUES (8)) v(z) WHERE id = 1 RETURNING z) SELECT * FROM w",
            "8",
        ),
        ("WITH c AS (SELECT 4 AS z) UPDATE s.u SET n = 5 FROM c WHERE id = 1 RETURNING z", "4"),
        ("UPDATE s.u SET n = 5 FROM s.dv WHERE id = 1 AND dv.k = 1 RETURNING k", "1"),
        (
            "UPDATE s.u SET n = 5 FROM s.vs(1) AS f(a integer, b text) WHERE id = 1 RETURNING a, b",
            "1|q",
        ),
        (
            "UPDATE s.u SET n = 5 FROM (VALUES (8)) v(z) JOIN s.dv ON dv.k = v.z - 7 WHERE id = 1 RETURNING z, v",
            "8|1",
        ),
        (
            "UPDATE s.u SET n = 5 FROM (VALUES (8)) v(n) WHERE id = 1 RETURNING n",
            "42702: column reference \"n\" is ambiguous",
        ),
        (
            "UPDATE s.u SET n = 5 FROM (SELECT 7 AS z) q, (SELECT 6 AS z) r WHERE id = 1 RETURNING z",
            "42702: column reference \"z\" is ambiguous",
        ),
        (
            "UPDATE s.u SET n = 5 FROM s.dv WHERE id = 1 AND dv.k = 1 RETURNING v, w",
            "42702: column reference \"w\" is ambiguous",
        ),
        (
            "UPDATE s.u SET n = 5 FROM (VALUES (8)) v(z) WHERE id = 1 RETURNING nosuch",
            "42703: column \"nosuch\" does not exist",
        ),
    ] {
        assert_eq!(rolled(&mut w, sql, &[]), vec![want.to_string()], "{sql}");
    }
}

// A table a question makes, CREATE TABLE … AS and SELECT … INTO, as 18.6 makes it: declared with
// the question's columns, each named and typed as 18.6's parse analysis gives it (a modifier
// among it, an unknown as text), the column list's names first; then filled with its rows, WITH NO
// DATA left empty; one statement, which a failure leaves as though it never ran.
#[test]
#[cfg(feature = "standalone")]
fn a_table_a_question_makes_is_declared_with_its_columns_and_filled_with_its_rows() {
    let path = tmp("writes-made.snail");
    let ddl = "CREATE SCHEMA fo;
         CREATE SEQUENCE fo.q;
         CREATE TABLE fo.src (k integer NOT NULL, v integer, PRIMARY KEY (k));
         CREATE TABLE fo.a (id integer PRIMARY KEY, g integer NOT NULL, name text);";
    write(&path, &warren_snail::catalog::Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for sql in [
        "INSERT INTO fo.src VALUES (1, 10), (2, 20), (3, 30), (4, 40)",
        "INSERT INTO fo.a VALUES (1, 10, 'one'), (2, 10, 'two'), (3, 20, 'three'), (4, 20, 'four'), \
         (5, 30, 'five'), (6, 30, 'six')",
    ] {
        w.execute(sql).unwrap();
    }
    let columns = |t: &str| {
        format!(
            "SELECT a.attname, format_type(a.atttypid, a.atttypmod), a.attnotnull FROM pg_attribute a \
             WHERE a.attrelid = 'fo.{t}'::regclass AND a.attnum > 0 ORDER BY a.attnum"
        )
    };
    let asked: Vec<(&str, Vec<String>, Vec<&str>)> = vec![
        (
            "CREATE TABLE fo.t6 AS SELECT nextval('fo.q') AS n, k FROM fo.src ORDER BY k",
            vec!["SELECT * FROM fo.t6 ORDER BY k".into()],
            vec!["", "1|1;2|2;3|3;4|4"],
        ),
        (
            "SELECT id, g INTO fo.t1 FROM fo.a WHERE g < 30 ORDER BY id",
            vec!["SELECT * FROM fo.t1 ORDER BY id".into(), columns("t1")],
            vec!["", "1|10;2|10;3|20;4|20", "id|integer|f;g|integer|f"],
        ),
        (
            "CREATE TABLE fo.t2 AS SELECT id, name, g * 2 AS g2 FROM fo.a WHERE id > 4",
            vec!["SELECT * FROM fo.t2 ORDER BY id".into(), columns("t2")],
            vec!["", "5|five|60;6|six|60", "id|integer|f;name|text|f;g2|integer|f"],
        ),
        (
            "CREATE TABLE fo.t3 (x, y) AS SELECT id, name FROM fo.a WHERE id = 1",
            vec!["SELECT * FROM fo.t3".into(), columns("t3")],
            vec!["", "1|one", "x|integer|f;y|text|f"],
        ),
        (
            "CREATE TABLE fo.t4 AS SELECT id FROM fo.a WITH NO DATA",
            vec!["SELECT count(*) FROM fo.t4".into()],
            vec!["", "0"],
        ),
        (
            "CREATE TABLE fo.t5 AS SELECT 1 AS one, 'x' AS t, 1.5 AS n, NULL AS z, now() IS NOT NULL AS b",
            vec![columns("t5")],
            vec!["", "one|integer|f;t|text|f;n|numeric|f;z|text|f;b|boolean|f"],
        ),
        (
            "CREATE TABLE fo.t7 AS VALUES (1, 'a'), (2, 'b')",
            vec!["SELECT * FROM fo.t7".into()],
            vec!["", "1|a;2|b"],
        ),
        (
            "CREATE TABLE fo.t9 AS WITH w AS (SELECT k FROM fo.src) SELECT k * 10 AS kk FROM w",
            vec!["SELECT * FROM fo.t9 ORDER BY kk".into()],
            vec!["", "10;20;30;40"],
        ),
        (
            "CREATE TABLE fo.t12 (a) AS SELECT k, v FROM fo.src",
            vec!["SELECT * FROM fo.t12 ORDER BY a".into(), columns("t12")],
            vec!["", "1|10;2|20;3|30;4|40", "a|integer|f;v|integer|f"],
        ),
        (
            "CREATE TABLE fo.tv AS SELECT name::varchar(3) AS n, g::numeric(5,2) AS m, id::bigint AS b \
             FROM fo.a WHERE id < 3",
            vec!["SELECT * FROM fo.tv ORDER BY b".into(), columns("tv")],
            vec![
                "",
                "one|10.00|1;two|10.00|2",
                "n|character varying(3)|f;m|numeric(5,2)|f;b|bigint|f",
            ],
        ),
        (
            "CREATE TABLE fo.t1 AS SELECT 1",
            vec![columns("t1")],
            vec!["", "?column?|integer|f"],
        ),
        (
            "SELECT * INTO fo.t2 FROM fo.a WHERE id = 2",
            vec!["SELECT * FROM fo.t2".into()],
            vec!["", "2|10|two"],
        ),
        (
            "SELECT id INTO TABLE fo.t3 FROM fo.a WHERE id > 5",
            vec!["SELECT * FROM fo.t3".into()],
            vec!["", "6"],
        ),
        (
            "CREATE TABLE fo.t4 AS SELECT k, sum(v) AS s, count(*) AS c, avg(v) AS a FROM fo.src \
             GROUP BY k ORDER BY k",
            vec![columns("t4"), "SELECT * FROM fo.t4 ORDER BY k".into()],
            vec![
                "",
                "k|integer|f;s|bigint|f;c|bigint|f;a|numeric|f",
                "1|10|1|10.0000000000000000;2|20|1|20.0000000000000000;3|30|1|30.0000000000000000;\
                 4|40|1|40.0000000000000000",
            ],
        ),
        (
            "SELECT 1 AS x INTO UNLOGGED fo.tu",
            vec!["SELECT relpersistence FROM pg_class WHERE oid = 'fo.tu'::regclass".into()],
            vec!["", "u"],
        ),
        (
            "CREATE TABLE fo.t13 AS SELECT * FROM fo.a WHERE false",
            vec!["SELECT count(*) FROM fo.t13".into()],
            vec!["", "0"],
        ),
        ("CREATE TABLE fo.a AS SELECT 1", vec![], vec!["42P07: relation \"a\" already exists"]),
        (
            "CREATE TABLE fo.t10 AS SELECT k, k FROM fo.src",
            vec![],
            vec!["42701: column \"k\" specified more than once"],
        ),
        (
            "CREATE TABLE fo.t11 (a, b, c) AS SELECT k, v FROM fo.src",
            vec![],
            vec!["42601: too many column names were specified"],
        ),
    ];
    for (sql, after, want) in asked {
        let after: Vec<&str> = after.iter().map(String::as_str).collect();
        assert_eq!(rolled(&mut w, sql, &after), want, "{sql}");
    }
    // One statement: its command tag SELECT and the rows written; outside a transaction its own,
    // which a failure leaves as though it never ran.
    let done = w.execute("SELECT id, g INTO fo.t1 FROM fo.a WHERE g < 30").unwrap();
    assert_eq!((done.statement, done.rows), ("SELECT", 4));
    assert_eq!(w.execute("SELECT count(*) FROM fo.t1").unwrap().answer.unwrap().num_rows(), 1);
    let e = w.execute("CREATE TABLE fo.te AS SELECT 1 / (g - 10) AS x FROM fo.a").unwrap_err();
    assert_eq!(e.sqlstate(), Some("22012"), "{e}");
    let named = "SELECT count(*) FROM pg_class WHERE relname IN ('te', 't1')";
    assert_eq!(rolled(&mut w, named, &[]), ["1"]);
    let done = w.execute("CREATE TABLE IF NOT EXISTS fo.a AS SELECT 1").unwrap();
    assert_eq!(
        (done.rows, done.notices),
        (0, vec!["NOTICE:  relation \"a\" already exists, skipping".to_string()])
    );
}

// A materialized view as 18.6 makes it: its question's rows made by a table of its columns at its
// CREATE and again at REFRESH, its question kept as a view's; written only by its own making; WITH
// NO DATA, or REFRESH … WITH NO DATA, its rows unmade and every read of them refused until a REFRESH;
// CONCURRENTLY only where it is populated and a unique index of plain columns keys it; dropped by
// DROP MATERIALIZED VIEW alone.
#[test]
#[cfg(feature = "standalone")]
fn a_materialized_view_holds_its_question_s_rows_as_made_at_its_create_and_at_each_refresh() {
    let path = tmp("writes-materialized.snail");
    let ddl = "CREATE SCHEMA fo;
         CREATE SEQUENCE fo.q;
         CREATE TABLE fo.src (k integer NOT NULL, v integer, PRIMARY KEY (k));
         CREATE TABLE fo.a (id integer PRIMARY KEY, g integer NOT NULL, name text);
         CREATE TABLE fo.z (id integer PRIMARY KEY, g integer);";
    write(&path, &warren_snail::catalog::Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for sql in [
        "INSERT INTO fo.src VALUES (1, 10), (2, 20), (3, 30), (4, 40)",
        "INSERT INTO fo.a VALUES (1, 10, 'one'), (2, 10, 'two'), (3, 20, 'three'), (4, 20, 'four'), \
         (5, 30, 'five'), (6, 30, 'six')",
        "INSERT INTO fo.z VALUES (1, 10), (2, 20)",
    ] {
        w.execute(sql).unwrap();
    }
    const NOT_POPULATED: &str = "55000: materialized view \"mv2\" has not been populated\nHINT:  Use \
                                 the REFRESH MATERIALIZED VIEW command.";
    const MV: &str = "SELECT * FROM fo.mv ORDER BY g";
    let asked: Vec<(&str, Vec<&str>, Vec<&str>)> = vec![
        (
            "CREATE MATERIALIZED VIEW fo.mv AS SELECT g, count(*) AS c FROM fo.a GROUP BY g",
            vec![
                MV,
                "INSERT INTO fo.a VALUES (7, 40, 'seven')",
                MV,
                "REFRESH MATERIALIZED VIEW fo.mv",
                MV,
                "SELECT relkind, relispopulated FROM pg_class WHERE oid = 'fo.mv'::regclass",
                "SELECT pg_get_viewdef('fo.mv'::regclass)",
                "SELECT matviewname, ispopulated FROM pg_matviews",
                "SELECT count(*) FROM information_schema.tables WHERE table_name = 'mv'",
                "SELECT a.attname, format_type(a.atttypid, a.atttypmod), a.attnotnull FROM \
                 pg_attribute a WHERE a.attrelid = 'fo.mv'::regclass AND a.attnum > 0 ORDER BY \
                 a.attnum",
            ],
            vec![
                "",
                "10|2;20|2;30|2",
                "",
                "10|2;20|2;30|2",
                "",
                "10|2;20|2;30|2;40|1",
                "m|t",
                " SELECT g,\n    count(*) AS c\n   FROM fo.a\n  GROUP BY g;",
                "mv|t",
                "0",
                "g|integer|f;c|bigint|f",
            ],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv AS SELECT id, g FROM fo.a",
            vec![
                "INSERT INTO fo.mv VALUES (1, 1)",
            ],
            vec!["", "42809: cannot change materialized view \"mv\""],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv AS SELECT id, g FROM fo.a",
            vec!["UPDATE fo.mv SET g = 0"],
            vec!["", "42809: cannot change materialized view \"mv\""],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv AS SELECT id, g FROM fo.a",
            vec!["DELETE FROM fo.mv"],
            vec!["", "42809: cannot change materialized view \"mv\""],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv AS SELECT id, g FROM fo.a",
            vec!["WITH x AS (DELETE FROM fo.mv RETURNING id) SELECT count(*) FROM x"],
            vec!["", "42809: cannot change materialized view \"mv\""],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv AS SELECT id, g FROM fo.a",
            vec!["MERGE INTO fo.mv t USING fo.src s ON t.id = s.k WHEN MATCHED THEN DELETE"],
            vec![
                "",
                "0A000: cannot execute MERGE on relation \"mv\"\nDETAIL:  This operation is not \
                 supported for materialized views.",
            ],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv AS SELECT id, g FROM fo.a",
            vec!["TRUNCATE fo.mv"],
            vec!["", "42809: \"mv\" is not a table"],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv AS SELECT id, g FROM fo.a",
            vec![
                "INSERT INTO fo.z SELECT id, g FROM fo.mv WHERE id > 4",
                "SELECT * FROM fo.z ORDER BY id",
            ],
            vec!["", "", "1|10;2|20;5|30;6|30"],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv2 AS SELECT id FROM fo.a WITH NO DATA",
            vec![
                "SELECT * FROM fo.mv2",
            ],
            vec!["", NOT_POPULATED],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv2 AS SELECT id FROM fo.a WITH NO DATA",
            vec![
                "SELECT count(*) FROM fo.mv2 WHERE false",
                "SELECT 1 WHERE false AND EXISTS (SELECT 1 FROM fo.mv2)",
                "SELECT relispopulated FROM pg_class WHERE oid = 'fo.mv2'::regclass",
                "REFRESH MATERIALIZED VIEW fo.mv2",
                "SELECT count(*) FROM fo.mv2",
                "REFRESH MATERIALIZED VIEW fo.mv2 WITH NO DATA",
                "SELECT relispopulated FROM pg_class WHERE oid = 'fo.mv2'::regclass",
                "REFRESH MATERIALIZED VIEW fo.mv2 WITH DATA",
                "SELECT count(*) FROM fo.mv2",
            ],
            vec!["", "0", "", "f", "", "6", "", "f", "", "6"],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv2 AS SELECT id FROM fo.a WITH NO DATA",
            vec!["SELECT 1 FROM fo.src WHERE EXISTS (SELECT 1 FROM fo.mv2)"],
            vec!["", NOT_POPULATED],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv2 AS SELECT id FROM fo.a WITH NO DATA",
            vec!["CREATE VIEW fo.v2 AS SELECT id FROM fo.mv2", "SELECT * FROM fo.v2"],
            vec!["", "", NOT_POPULATED],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv2 AS SELECT id FROM fo.a WITH NO DATA",
            vec!["INSERT INTO fo.z SELECT id, 1 FROM fo.mv2"],
            vec!["", NOT_POPULATED],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv2 AS SELECT id FROM fo.a WITH NO DATA",
            vec!["UPDATE fo.z SET g = 0 WHERE id IN (SELECT id FROM fo.mv2)"],
            vec!["", NOT_POPULATED],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv2 AS SELECT id FROM fo.a WITH NO DATA",
            vec!["CREATE MATERIALIZED VIEW fo.mv3 AS SELECT id FROM fo.mv2"],
            vec!["", NOT_POPULATED],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv2 AS SELECT id FROM fo.a WITH NO DATA",
            vec![
                "CREATE MATERIALIZED VIEW fo.mv3 AS SELECT id FROM fo.mv2 WITH NO DATA",
                "SELECT relispopulated FROM pg_class WHERE oid = 'fo.mv3'::regclass",
            ],
            vec!["", "", "f"],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv2 AS SELECT id FROM fo.a WITH NO DATA",
            vec!["REFRESH MATERIALIZED VIEW CONCURRENTLY fo.mv2"],
            vec![
                "",
                "0A000: CONCURRENTLY cannot be used when the materialized view is not populated",
            ],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv AS SELECT id, g FROM fo.a",
            vec!["REFRESH MATERIALIZED VIEW CONCURRENTLY fo.mv"],
            vec![
                "",
                "55000: cannot refresh materialized view \"fo.mv\" concurrently\nHINT:  Create a \
                 unique index with no WHERE clause on one or more columns of the materialized view.",
            ],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv3 AS SELECT id, g FROM fo.a WITH NO DATA",
            vec![
                "CREATE UNIQUE INDEX mv3_id ON fo.mv3 (id)",
                "REFRESH MATERIALIZED VIEW fo.mv3",
                "UPDATE fo.a SET g = 99 WHERE id = 1",
                "REFRESH MATERIALIZED VIEW CONCURRENTLY fo.mv3",
                "SELECT * FROM fo.mv3 ORDER BY id",
                "REFRESH MATERIALIZED VIEW CONCURRENTLY fo.mv3 WITH NO DATA",
            ],
            vec![
                "",
                "",
                "",
                "",
                "",
                "1|99;2|10;3|20;4|20;5|30;6|30",
                "42601: CONCURRENTLY and WITH NO DATA options cannot be used together",
            ],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mvp AS SELECT id, name FROM fo.a WITH NO DATA",
            vec![
                "CREATE UNIQUE INDEX mvp_p ON fo.mvp (id) WHERE id > 0",
                "REFRESH MATERIALIZED VIEW fo.mvp",
                "REFRESH MATERIALIZED VIEW CONCURRENTLY fo.mvp",
            ],
            vec![
                "",
                "",
                "",
                "55000: cannot refresh materialized view \"fo.mvp\" concurrently\nHINT:  Create a \
                 unique index with no WHERE clause on one or more columns of the materialized view.",
            ],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mvd AS SELECT g FROM fo.a WHERE id IN (1, 3, 5) WITH NO DATA",
            vec![
                "CREATE UNIQUE INDEX mvd_g ON fo.mvd (g)",
                "REFRESH MATERIALIZED VIEW fo.mvd",
                "UPDATE fo.a SET g = 10 WHERE id = 3",
                "REFRESH MATERIALIZED VIEW CONCURRENTLY fo.mvd",
            ],
            vec![
                "",
                "",
                "",
                "",
                "21000: new data for materialized view \"mvd\" contains duplicate rows without any \
                 null columns\nDETAIL:  Row: (10)",
            ],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mvd AS SELECT g FROM fo.a WHERE id IN (1, 3, 5) WITH NO DATA",
            vec![
                "CREATE UNIQUE INDEX mvd_g ON fo.mvd (g)",
                "REFRESH MATERIALIZED VIEW fo.mvd",
                "UPDATE fo.a SET g = 10 WHERE id = 3",
                "REFRESH MATERIALIZED VIEW fo.mvd",
            ],
            vec![
                "",
                "",
                "",
                "",
                "23505: could not create unique index \"mvd_g\"\nDETAIL:  Key (g)=(10) is duplicated.",
            ],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv4 (x, y) AS SELECT id, name FROM fo.a WHERE id < 3",
            vec!["SELECT * FROM fo.mv4 ORDER BY x"],
            vec!["", "1|one;2|two"],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv7 AS SELECT 1 AS one, 'x' AS t, 1.5 AS n, \
             name::varchar(3) AS v FROM fo.a WHERE id = 1",
            vec![
                "SELECT a.attname, format_type(a.atttypid, a.atttypmod) FROM pg_attribute a WHERE \
                 a.attrelid = 'fo.mv7'::regclass AND a.attnum > 0 ORDER BY a.attnum",
                "SELECT * FROM fo.mv7",
            ],
            vec!["", "one|integer;t|text;n|numeric;v|character varying(3)", "1|x|1.5|one"],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv8 AS SELECT nextval('fo.q') AS n, k FROM fo.src ORDER BY k",
            vec![
                "SELECT * FROM fo.mv8 ORDER BY k",
                "REFRESH MATERIALIZED VIEW fo.mv8",
                "SELECT * FROM fo.mv8 ORDER BY k",
                "CREATE VIEW fo.v8 AS SELECT n FROM fo.mv8",
                "DROP MATERIALIZED VIEW fo.mv8",
            ],
            vec![
                "",
                "1|1;2|2;3|3;4|4",
                "",
                "5|1;6|2;7|3;8|4",
                "",
                "2BP01: cannot drop materialized view fo.mv8 because other objects depend on it\nDETAIL:  view \
                 fo.v8 depends on materialized view fo.mv8\nHINT:  Use DROP ... CASCADE to drop the \
                 dependent objects too.",
            ],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv8 AS SELECT k FROM fo.src",
            vec![
                "CREATE VIEW fo.v8 AS SELECT k FROM fo.mv8",
                "DROP MATERIALIZED VIEW fo.mv8 CASCADE",
                "SELECT count(*) FROM pg_class WHERE relname IN ('mv8', 'v8')",
            ],
            vec!["", "", "", "0"],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv2 AS SELECT id FROM fo.a WITH NO DATA",
            vec!["DROP TABLE fo.a"],
            vec![
                "",
                "2BP01: cannot drop table fo.a because other objects depend on it\nDETAIL:  materialized view \
                 fo.mv2 depends on table fo.a\nHINT:  Use DROP ... CASCADE to drop the dependent \
                 objects too.",
            ],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv3 AS SELECT id FROM fo.a",
            vec!["DROP VIEW fo.mv3"],
            vec![
                "",
                "42809: \"mv3\" is not a view\nHINT:  Use DROP MATERIALIZED VIEW to remove a \
                 materialized view.",
            ],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv3 AS SELECT id FROM fo.a",
            vec!["DROP TABLE fo.mv3"],
            vec![
                "",
                "42809: \"mv3\" is not a table\nHINT:  Use DROP MATERIALIZED VIEW to remove a \
                 materialized view.",
            ],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv3 AS SELECT id FROM fo.a",
            vec![
                "DROP MATERIALIZED VIEW fo.mv3",
                "SELECT count(*) FROM pg_class WHERE relname = 'mv3'",
            ],
            vec!["", "", "0"],
        ),
        (
            "DROP MATERIALIZED VIEW fo.a",
            vec![],
            vec!["42809: \"a\" is not a materialized view\nHINT:  Use DROP TABLE to remove a table."],
        ),
        (
            "DROP MATERIALIZED VIEW fo.nope",
            vec![],
            vec!["42P01: materialized view \"nope\" does not exist"],
        ),
        ("REFRESH MATERIALIZED VIEW fo.a", vec![], vec!["0A000: \"a\" is not a materialized view"]),
        (
            "REFRESH MATERIALIZED VIEW fo.nope",
            vec![],
            vec!["42P01: relation \"fo.nope\" does not exist"],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv5 (x, y, z) AS SELECT id, name FROM fo.a",
            vec![],
            vec!["42601: too many column names were specified"],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.mv6 (k, k) AS SELECT id, name FROM fo.a",
            vec![],
            vec!["42701: column \"k\" specified more than once"],
        ),
        (
            "CREATE MATERIALIZED VIEW fo.a AS SELECT 1",
            vec![],
            vec!["42P07: relation \"a\" already exists"],
        ),
    ];
    for (sql, after, want) in asked {
        assert_eq!(rolled(&mut w, sql, &after), want, "{sql}");
    }
    // Its command tags; outside a transaction each statement its own, which a failure leaves as
    // though it never ran; a REFRESH rolled back leaves its view as it was.
    let tagged = |w: &mut Snail, sql: &str| {
        let done = w.execute(sql).unwrap();
        (done.statement, done.rows, done.notices)
    };
    let made = tagged(&mut w, "CREATE MATERIALIZED VIEW fo.mv AS SELECT g FROM fo.a");
    assert_eq!(made, ("SELECT", 6, vec![]));
    let unmade = tagged(&mut w, "CREATE MATERIALIZED VIEW fo.mv2 AS SELECT k FROM fo.src WITH NO DATA");
    assert_eq!(unmade, ("CREATE MATERIALIZED VIEW", 0, vec![]));
    let skipped = tagged(&mut w, "CREATE MATERIALIZED VIEW IF NOT EXISTS fo.mv AS SELECT 1");
    let notice = "NOTICE:  relation \"mv\" already exists, skipping".to_string();
    assert_eq!(skipped, ("CREATE MATERIALIZED VIEW", 0, vec![notice]));
    let refreshed = tagged(&mut w, "REFRESH MATERIALIZED VIEW fo.mv");
    assert_eq!(refreshed, ("REFRESH MATERIALIZED VIEW", 0, vec![]));
    let e = w.execute("CREATE MATERIALIZED VIEW fo.mve AS SELECT 1 / (g - 10) AS x FROM fo.a");
    assert_eq!(e.unwrap_err().sqlstate(), Some("22012"));
    let named = "SELECT count(*) FROM pg_class WHERE relname IN ('mv', 'mv2', 'mve')";
    assert_eq!(rolled(&mut w, named, &[]), ["2"]);
    let refresh = "REFRESH MATERIALIZED VIEW fo.mv2";
    assert_eq!(rolled(&mut w, refresh, &["SELECT count(*) FROM fo.mv2"]), ["", "4"]);
    assert_eq!(rolled(&mut w, "SELECT count(*) FROM fo.mv2", &[]), [NOT_POPULATED]);
    let dropped = tagged(&mut w, "DROP MATERIALIZED VIEW IF EXISTS fo.nope");
    let notice = "NOTICE:  materialized view \"nope\" does not exist, skipping".to_string();
    assert_eq!(dropped, ("DROP MATERIALIZED VIEW", 0, vec![notice]));
}

// MERGE as 18.6 runs it: each pair of its join, and each row of either side the join leaves alone
// where a clause names it, taking the first WHEN clause of its kind whose condition holds, every
// clause's rows found on the statement's one snapshot; a target row two source rows would change
// refused; RETURNING's rows each its clause's action.
#[test]
#[cfg(feature = "standalone")]
fn a_merge_takes_for_each_row_the_first_clause_of_its_kind_whose_condition_holds() {
    let path = tmp("writes-merge.snail");
    let ddl = "CREATE SCHEMA fo;
         CREATE SEQUENCE fo.q;
         CREATE TABLE fo.src (k integer NOT NULL, v integer, PRIMARY KEY (k));
         CREATE TABLE fo.u (k integer PRIMARY KEY, v integer);
         CREATE TABLE fo.dn (id integer PRIMARY KEY, m integer DEFAULT nextval('fo.q'));";
    write(&path, &warren_snail::catalog::Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for sql in [
        "INSERT INTO fo.src VALUES (1, 10), (2, 20), (3, 30), (4, 40)",
        "INSERT INTO fo.u VALUES (1, 10), (2, 20), (3, 30)",
    ] {
        w.execute(sql).unwrap();
    }
    const U: &str = "SELECT k, v FROM fo.u ORDER BY k";
    let asked: Vec<(&str, Vec<&str>, Vec<&str>)> = vec![
        (
            "MERGE INTO fo.u t USING fo.src s ON t.k = s.k WHEN MATCHED THEN UPDATE SET v = t.v + s.v \
             WHEN NOT MATCHED THEN INSERT VALUES (s.k, s.v)",
            vec![U],
            vec!["", "1|20;2|40;3|60;4|40"],
        ),
        (
            "MERGE INTO fo.u t USING fo.src s ON t.k = s.k WHEN MATCHED AND s.k = 2 THEN DELETE \
             WHEN MATCHED THEN UPDATE SET v = 0 WHEN NOT MATCHED AND s.k > 3 THEN INSERT (k, v) \
             VALUES (s.k, -1) RETURNING merge_action(), t.k, t.v",
            vec![U],
            vec!["DELETE|2|20;INSERT|4|-1;UPDATE|1|0;UPDATE|3|0", "1|0;3|0;4|-1"],
        ),
        (
            "MERGE INTO fo.u t USING fo.src s ON t.k = s.k WHEN NOT MATCHED BY SOURCE THEN DELETE \
             WHEN NOT MATCHED BY TARGET THEN INSERT VALUES (s.k, s.v * 100) \
             RETURNING merge_action(), t.*",
            vec![
                "INSERT INTO fo.u VALUES (9, 90)",
                "MERGE INTO fo.u t USING fo.src s ON t.k = s.k WHEN NOT MATCHED BY SOURCE AND t.v > 50 \
                 THEN UPDATE SET v = -t.v WHEN MATCHED THEN DO NOTHING RETURNING merge_action(), t.k, t.v",
                U,
            ],
            vec!["INSERT|4|4000", "", "UPDATE|9|-90", "1|10;2|20;3|30;4|4000;9|-90"],
        ),
        (
            "MERGE INTO fo.u t USING (VALUES (1, 5), (1, 6)) s(k, v) ON t.k = s.k \
             WHEN MATCHED THEN UPDATE SET v = s.v",
            vec![],
            vec!["21000: MERGE command cannot affect row a second time\nHINT:  Ensure that not more \
                  than one source row matches any one target row."],
        ),
        (
            "MERGE INTO fo.u t USING (VALUES (1, 5), (1, 6)) s(k, v) ON t.k = s.k \
             WHEN MATCHED THEN DELETE",
            vec![],
            vec!["21000: MERGE command cannot affect row a second time\nHINT:  Ensure that not more \
                  than one source row matches any one target row."],
        ),
        (
            "MERGE INTO fo.u t USING (VALUES (1, 5), (1, 6)) s(k, v) ON t.k = s.k \
             WHEN MATCHED AND s.v = 5 THEN DO NOTHING WHEN MATCHED THEN UPDATE SET v = s.v",
            vec![U],
            vec!["", "1|6;2|20;3|30"],
        ),
        (
            "MERGE INTO fo.u t USING fo.src s ON t.k = s.k WHEN MATCHED THEN UPDATE SET k = s.k + 10",
            vec![U],
            vec!["", "11|10;12|20;13|30"],
        ),
        (
            "MERGE INTO fo.u t USING fo.src s ON s.k = 1 WHEN MATCHED THEN UPDATE SET v = s.v",
            vec![U],
            vec!["", "1|10;2|10;3|10"],
        ),
        (
            "MERGE INTO fo.u USING (VALUES (1)) AS v(id) ON u.k = v.id WHEN MATCHED THEN DO NOTHING",
            vec![U],
            vec!["", "1|10;2|20;3|30"],
        ),
        (
            "MERGE INTO fo.u t USING fo.src s ON t.k = s.k WHEN MATCHED AND s.v > 15 \
             THEN UPDATE SET v = t.v * 2 WHEN MATCHED THEN DELETE WHEN NOT MATCHED THEN DO NOTHING",
            vec![U],
            vec!["", "2|40;3|60"],
        ),
    ];
    for (sql, after, want) in asked {
        let mut got = rolled(&mut w, sql, &after);
        // RETURNING's rows in no order 18.6 promises: each set in order.
        let mut rows: Vec<&str> = got[0].split(';').collect();
        rows.sort();
        got[0] = rows.join(";");
        assert_eq!(got, want, "{sql}");
    }
    let e = w
        .execute(
            "MERGE INTO fo.u t USING (VALUES (7, 5), (7, 6)) s(k, v) ON t.k = s.k \
             WHEN NOT MATCHED THEN INSERT VALUES (s.k, s.v)",
        )
        .unwrap_err();
    assert_eq!(e.sqlstate(), Some("23505"), "{e}");
    assert!(e.0.starts_with("duplicate key value violates unique constraint \"u_pkey\""), "{e}");
    w.execute("BEGIN").unwrap();
    let done = w
        .execute(
            "MERGE INTO fo.u t USING fo.src s ON t.k = s.k WHEN MATCHED THEN UPDATE SET v = 0 \
             WHEN NOT MATCHED THEN INSERT VALUES (s.k, s.v)",
        )
        .unwrap();
    assert_eq!((done.statement, done.rows, done.answer.is_none()), ("MERGE", 4, true));
    w.execute("ROLLBACK").unwrap();
}

#[test]
#[cfg(feature = "standalone")]
fn a_write_s_returning_reads_each_row_s_ctid_where_a_select_finds_the_row() {
    let path = tmp("writes-returned-ctid.snail");
    let ddl = "CREATE SCHEMA fo; CREATE TABLE fo.t (id integer PRIMARY KEY, a text, n numeric);";
    write(&path, &warren_snail::catalog::Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO fo.t VALUES (1, 'a', 1.0), (2, 'b', NULL), (3, 'c', 3)").unwrap();
    let rows = |w: &mut Snail, sql: &str| -> Vec<String> {
        let b = w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).answer.unwrap();
        let mut out: Vec<String> = w
            .text_of(&b)
            .unwrap()
            .into_iter()
            .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
            .collect();
        out.sort();
        out
    };
    // A DELETE's at the places a SELECT before it found them.
    let before = rows(&mut w, "SELECT t.ctid, id FROM fo.t t WHERE id >= 3");
    assert_eq!(rows(&mut w, "DELETE FROM fo.t t WHERE id >= 3 RETURNING t.ctid, id"), before);
    // An UPDATE's rows and an INSERT's at the places a SELECT after it finds them in its
    // transaction.
    w.execute("BEGIN").unwrap();
    let updated = rows(&mut w, "UPDATE fo.t SET a = 'z' RETURNING ctid, id");
    assert_eq!(updated, rows(&mut w, "SELECT ctid, id FROM fo.t"));
    let returned = rows(&mut w, "INSERT INTO fo.t VALUES (9, 'n', 2.50) RETURNING ctid, tableoid::regclass");
    assert_eq!(returned, rows(&mut w, "SELECT ctid, tableoid::regclass FROM fo.t WHERE id = 9"));
    w.execute("COMMIT").unwrap();
    for r in returned.iter().chain(&before).chain(&updated) {
        assert!(!r.starts_with('|'), "{r}: a row with no place");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_row_s_ctid_stands_in_a_transaction_until_a_write_moves_it() {
    let path = tmp("writes-ctid-stands.snail");
    let ddl = "CREATE SCHEMA fo; CREATE TABLE fo.t (id integer PRIMARY KEY, a text, n numeric);";
    write(&path, &warren_snail::catalog::Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO fo.t VALUES (1, 'a', 1.0), (2, 'b', NULL)").unwrap();
    let rows = |w: &mut Snail, sql: &str| -> Vec<String> {
        let b = w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).answer.unwrap();
        w.text_of(&b)
            .unwrap()
            .into_iter()
            .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
            .collect()
    };
    let offsets = |r: &[String]| -> Vec<String> {
        r.iter().map(|x| x.split_once(',').map_or(x.clone(), |(_, o)| o.to_string())).collect()
    };
    let q = "SELECT ctid, id FROM fo.t ORDER BY id";
    w.execute("BEGIN").unwrap();
    w.execute("INSERT INTO fo.t (id) VALUES (9)").unwrap();
    let first = rows(&mut w, q);
    assert_eq!(offsets(&first), ["1)|1", "2)|2", "3)|9"]);
    assert_eq!(rows(&mut w, q), first);
    rows(&mut w, "SELECT count(*) FROM fo.t");
    assert_eq!(rows(&mut w, q), first);
    w.execute("UPDATE fo.t SET a = 'q' WHERE id = 2").unwrap();
    let updated = rows(&mut w, q);
    assert_eq!(offsets(&updated), ["1)|1", "4)|2", "3)|9"]);
    assert_eq!(rows(&mut w, q), updated);
    w.execute("COMMIT").unwrap();
}

#[test]
#[cfg(feature = "standalone")]
fn a_write_alone_returns_each_row_s_ctid_where_the_next_select_finds_it() {
    // As 18.6 answered on 28818 (2026-12-05, `tmp/wrong34i/w296a.probe`): a write alone's
    // RETURNING reads each row's place as the SELECT after it finds the row, its other entries
    // read once.
    let path = tmp("writes-ctid-alone.snail");
    let ddl = "CREATE SCHEMA fo; CREATE TABLE fo.t (id integer PRIMARY KEY, a text, n numeric);";
    write(&path, &warren_snail::catalog::Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO fo.t VALUES (1, 'a', 1.0), (2, 'b', NULL)").unwrap();
    let rows = |w: &mut Snail, sql: &str| -> Vec<String> {
        let b = w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).answer.unwrap();
        let mut out: Vec<String> = w
            .text_of(&b)
            .unwrap()
            .into_iter()
            .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
            .collect();
        out.sort();
        out
    };
    for (write, after) in [
        ("INSERT INTO fo.t (id) VALUES (9) RETURNING ctid, id", "SELECT ctid, id FROM fo.t WHERE id = 9"),
        (
            "UPDATE fo.t SET a = 'q' WHERE id = 2 RETURNING ctid, id, ctid::text AS c",
            "SELECT ctid, id, ctid::text FROM fo.t WHERE id = 2",
        ),
        (
            "UPDATE fo.t SET a = 'r' FROM (VALUES (1, 'z')) v(id, x) WHERE t.id = v.id RETURNING t.ctid, v.x, t.*",
            "SELECT ctid, 'z', * FROM fo.t WHERE id = 1",
        ),
        (
            "INSERT INTO fo.t (id) VALUES (10), (11) RETURNING id, ctid",
            "SELECT id, ctid FROM fo.t WHERE id >= 10",
        ),
    ] {
        let returned = rows(&mut w, write);
        assert_eq!(returned, rows(&mut w, after), "{write}");
        assert!(returned.iter().all(|r| !r.starts_with('|')), "{write}: a row with no place");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_write_alone_s_returning_reading_ctid_fails_before_its_root_and_writes_nothing() {
    // As 18.6 answered on 28818 (2026-12-08, `tmp/y18/ask1.sh`): an error in an entry reading
    // `ctid` is the statement's, its rows written nowhere.
    let path = tmp("writes-ctid-before-root.snail");
    let ddl = "CREATE SCHEMA fo; CREATE TABLE fo.t (id integer PRIMARY KEY, a text);";
    write(&path, &warren_snail::catalog::Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO fo.t VALUES (1, 'a'), (2, 'b')").unwrap();
    let one = |w: &mut Snail, sql: &str| -> String {
        let b = w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).answer.unwrap();
        w.text_of(&b).unwrap().concat().into_iter().map(Option::unwrap_or_default).collect()
    };
    let generation = w.generation();
    for (write, after, was) in [
        (
            "INSERT INTO fo.t VALUES (20, 'e') RETURNING id, 1 / (CASE WHEN ctid IS NOT NULL THEN 0 ELSE 1 END)",
            "SELECT count(*) FROM fo.t WHERE id = 20",
            "0",
        ),
        (
            "UPDATE fo.t SET a = 'z' WHERE id = 1 RETURNING 1 / (CASE WHEN ctid IS NOT NULL THEN 0 ELSE 1 END)",
            "SELECT a FROM fo.t WHERE id = 1",
            "a",
        ),
    ] {
        let e = w.execute(write).expect_err(write).to_string();
        assert!(e.contains("division by zero"), "{write}: {e}");
        assert_eq!(one(&mut w, after), was, "{write}");
    }
    assert_eq!(w.generation(), generation, "a root written");
}

#[test]
#[cfg(feature = "standalone")]
fn a_write_alone_s_returning_reading_ctid_reads_its_table_s_places_once() {
    // Each entry read once, before the root: the places of the rows it changed found once, on the
    // root its commit lays out, where the next SELECT finds them.
    let path = tmp("writes-ctid-once.snail");
    let ddl = "CREATE SCHEMA fo; CREATE TABLE fo.t (id integer PRIMARY KEY, a text);";
    write(&path, &warren_snail::catalog::Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO fo.t SELECT g, 'r' || g FROM generate_series(1, 20000) g").unwrap();
    let touched = |w: &mut Snail, sql: &str| -> (u64, Vec<String>) {
        let (read, held) = (w.pages_read(), w.pages_held());
        let b = w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).answer.unwrap();
        let rows = w
            .text_of(&b)
            .unwrap()
            .into_iter()
            .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
            .collect();
        (w.pages_read() - read + w.pages_held() - held, rows)
    };
    let (whole, _) = touched(&mut w, "SELECT ctid, id, a FROM fo.t");
    for (plain, placed, after) in [
        (
            "INSERT INTO fo.t VALUES (20001, 'x') RETURNING id",
            "INSERT INTO fo.t VALUES (20002, 'x') RETURNING ctid, id",
            "SELECT ctid, id FROM fo.t WHERE id = 20002",
        ),
        (
            "UPDATE fo.t SET a = 'q' WHERE id = 5 RETURNING id",
            "UPDATE fo.t SET a = 'q' WHERE id = 6 RETURNING ctid, id",
            "SELECT ctid, id FROM fo.t WHERE id = 6",
        ),
    ] {
        let (alone, _) = touched(&mut w, plain);
        let (once, returned) = touched(&mut w, placed);
        assert_eq!(returned, touched(&mut w, after).1, "{placed}");
        // The table's places read once, the new root's directory beside them.
        assert!(
            once <= alone + whole + whole / 10,
            "{placed}: {once} pages, alone {alone}, the table {whole}"
        );
    }
    // A write that changed no row returns none.
    assert!(touched(&mut w, "UPDATE fo.t SET a = 'q' WHERE id = 0 RETURNING ctid, id").1.is_empty());
}

#[test]
#[cfg(feature = "standalone")]
fn a_write_s_returning_reads_old_ctid_and_new_ctid_as_18_6_reads_them() {
    // As 18.6 answered on 28818 (2026-12-06, `tmp/wrong34m/w305n.probe`): `old.ctid` the place a
    // row lay at as the write began, `new.ctid` the place it lies at as the write left it, NULL
    // where that side holds no row.
    let path = tmp("writes-old-new-ctid.snail");
    let ddl = "CREATE SCHEMA fo; CREATE TABLE fo.t (id integer PRIMARY KEY, a text); \
               CREATE TABLE fo.d (id integer, a text);";
    write(&path, &warren_snail::catalog::Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO fo.t VALUES (1, 'a'), (2, 'b'), (3, 'c')").unwrap();
    w.execute("INSERT INTO fo.d VALUES (1, 'a'), (1, 'a')").unwrap();
    let rows = |w: &mut Snail, sql: &str| -> Vec<String> {
        let b = w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).answer.unwrap();
        let mut out: Vec<String> = w
            .text_of(&b)
            .unwrap()
            .into_iter()
            .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
            .collect();
        out.sort();
        out
    };
    let place = |w: &mut Snail, id: i32| rows(w, &format!("SELECT ctid FROM fo.t WHERE id = {id}")).join(";");
    // An UPDATE's where a SELECT before it found the row and one after finds it, alone and in a
    // transaction.
    let before = place(&mut w, 1);
    let updated = rows(
        &mut w,
        "UPDATE fo.t SET id = 5 WHERE id = 1 RETURNING old.ctid, new.ctid, old.id, new.id, \
         old.ctid IS NOT NULL AND new.ctid IS NOT NULL",
    );
    assert_eq!(updated, [format!("{before}|{}|1|5|t", place(&mut w, 5))]);
    w.execute("BEGIN").unwrap();
    let before = place(&mut w, 5);
    let updated = rows(&mut w, "UPDATE fo.t SET id = 6 WHERE id = 5 RETURNING new.ctid = ctid, old.ctid");
    assert_eq!(updated, [format!("t|{before}")]);
    w.execute("COMMIT").unwrap();
    // Beside a subquery, its rows held unapplied as the list is read.
    let before = place(&mut w, 6);
    assert_eq!(
        rows(&mut w, "UPDATE fo.t SET id = 7 WHERE id = 6 RETURNING old.ctid = (SELECT ctid FROM fo.t WHERE id = 6), old.ctid"),
        [format!("t|{before}")]
    );
    // A DELETE's where it found the row, and none after.
    let before = place(&mut w, 2);
    assert_eq!(
        rows(&mut w, "DELETE FROM fo.t WHERE id = 2 RETURNING old.ctid, new.ctid, ctid = old.ctid"),
        [format!("{before}||t")]
    );
    // An INSERT's none before; ON CONFLICT DO UPDATE's where its conflict found a row.
    assert_eq!(rows(&mut w, "INSERT INTO fo.t VALUES (8, 'h') RETURNING old.ctid, new.ctid IS NOT NULL, new.ctid = ctid"), ["|t|t"]);
    let before = place(&mut w, 3);
    assert_eq!(
        rows(&mut w, "INSERT INTO fo.t VALUES (3, 'x') ON CONFLICT (id) DO UPDATE SET id = 4 RETURNING old.ctid, new.ctid IS NOT NULL, old.id, new.id"),
        [format!("{before}|t|3|4")]
    );
    assert_eq!(
        rows(&mut w, "INSERT INTO fo.t VALUES (20, 'x') ON CONFLICT (id) DO UPDATE SET id = 21 RETURNING old.ctid IS NULL, new.ctid IS NOT NULL, old.id, new.id"),
        ["t|t||20"]
    );
    // A conflicting row whose every column is NULL lies at its place all the same.
    w.execute("CREATE TABLE fo.n (a integer)").unwrap();
    w.execute("CREATE UNIQUE INDEX n_a ON fo.n ((coalesce(a, 0)))").unwrap();
    w.execute("INSERT INTO fo.n VALUES (NULL)").unwrap();
    assert_eq!(
        rows(&mut w, "INSERT INTO fo.n VALUES (NULL) ON CONFLICT ((coalesce(a, 0))) DO UPDATE SET a = excluded.a RETURNING a, old.ctid IS NOT NULL, old.a IS NULL"),
        ["|t|t"]
    );
    // A table read by the name `old` reads its own.
    assert_eq!(rows(&mut w, "UPDATE fo.t AS old SET id = 22 WHERE id = 20 RETURNING old.ctid IS NOT NULL, old.id"), ["t|22"]);
    // Rows alike, each at its own place: through a WITH, beside a subquery's own `ctid`, alone.
    let before = rows(&mut w, "SELECT ctid FROM fo.d");
    assert_eq!(rows(&mut w, "WITH w AS (UPDATE fo.d SET a = 'b' RETURNING old.ctid AS c) SELECT c FROM w"), before);
    assert_eq!(
        rows(&mut w, "WITH w AS (UPDATE fo.d SET a = 'c' RETURNING old.ctid AS c) SELECT count(DISTINCT c), count(*) FROM w"),
        ["2|2"]
    );
    assert_eq!(rows(&mut w, "UPDATE fo.d SET a = 'd' RETURNING old.ctid = ANY (SELECT ctid FROM fo.d), a"), ["t|d", "t|d"]);
    let before = rows(&mut w, "SELECT ctid FROM fo.d");
    assert_eq!(rows(&mut w, "DELETE FROM fo.d RETURNING old.ctid"), before);
}

#[test]
#[cfg(feature = "standalone")]
fn a_write_s_returning_reads_the_whole_old_and_new_rows_as_18_6_reads_them() {
    // As 18.6 answered on 28818 (2026-12-06, `tmp/wrong34m/w306m.probe`, `x5.probe`): `old` and
    // `new` bare are that side's whole row, of the table's row type, NULL where that side holds
    // none; a column of that name is the column.
    let path = tmp("writes-old-new-rows.snail");
    let ddl = "CREATE SCHEMA fo; CREATE TABLE fo.p (id integer PRIMARY KEY); \
               CREATE TABLE fo.f (id integer PRIMARY KEY, pid integer, x integer); \
               CREATE TABLE fo.l (id integer, what text); CREATE TABLE fo.o (id integer, old integer, new text);";
    write(&path, &warren_snail::catalog::Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("SET search_path = fo, public").unwrap();
    w.execute("INSERT INTO p VALUES (1), (2)").unwrap();
    w.execute("INSERT INTO f VALUES (1, 1, 0), (2, 2, 0)").unwrap();
    let rows = |w: &mut Snail, sql: &str| -> Vec<String> {
        let b = w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).answer.unwrap();
        let mut out: Vec<String> = w
            .text_of(&b)
            .unwrap()
            .into_iter()
            .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
            .collect();
        out.sort();
        out
    };
    for (sql, want) in [
        ("INSERT INTO p VALUES (1) ON CONFLICT (id) DO UPDATE SET id = excluded.id RETURNING old IS NULL, new IS NULL, id", "f|f|1"),
        ("INSERT INTO p VALUES (9) ON CONFLICT (id) DO UPDATE SET id = excluded.id RETURNING old IS NULL, old, new", "t||(9)"),
        ("DELETE FROM p WHERE id = 2 RETURNING old, new IS NULL, new", "(2)|t|"),
        (
            "UPDATE f SET x = 3 WHERE id = 1 RETURNING old, new, old IS NULL, new IS NULL, old::text, new::text",
            "(1,1,0)|(1,1,3)|f|f|(1,1,0)|(1,1,3)",
        ),
        ("UPDATE f SET x = 4 WHERE id = 1 RETURNING pg_typeof(old), pg_typeof(new), (old).x, (new).x", "f|f|3|4"),
        ("UPDATE f SET x = 5 WHERE id = 1 RETURNING (old).*, (new).*", "1|1|4|1|1|5"),
        ("UPDATE f SET x = 6 WHERE id = 2 RETURNING old = new, old < new", "f|t"),
        ("INSERT INTO l VALUES (NULL, NULL) RETURNING old IS NULL, new IS NULL, new, new IS NOT NULL", "t|t|(,)|f"),
        ("DELETE FROM l RETURNING old IS NULL, old, old IS NOT NULL", "t|(,)|f"),
        ("INSERT INTO o VALUES (1, 2, 'n') RETURNING old, new", "2|n"),
        ("UPDATE o SET id = 2 RETURNING old, new, old.old, new.new", "2|n|2|n"),
    ] {
        assert_eq!(rows(&mut w, sql), [want], "{sql}");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_write_s_returning_reads_its_relation_s_whole_row_as_18_6_reads_it() {
    // As 18.6 answered on 28818 (2026-12-06, `tmp/wrong34m/w307t.probe`, `w307m.probe`, `w307n.probe`): the name
    // the write reads its table by, bare, is the row the write left (found, for a DELETE), of the
    // table's row type; a subquery's own relation of that name is its own.
    let path = tmp("writes-whole-row.snail");
    let ddl = "CREATE SCHEMA fo; CREATE TABLE fo.p (id integer PRIMARY KEY); \
               CREATE TABLE fo.f (id integer PRIMARY KEY, pid integer, x integer); \
               CREATE TABLE fo.l (id integer, what text);";
    write(&path, &warren_snail::catalog::Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("SET search_path = fo, public").unwrap();
    w.execute("INSERT INTO p VALUES (1), (2), (7)").unwrap();
    w.execute("INSERT INTO f VALUES (1, 1, 0), (2, 2, 0)").unwrap();
    let rows = |w: &mut Snail, sql: &str| -> Vec<String> {
        let b = w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).answer.unwrap();
        let mut out: Vec<String> = w
            .text_of(&b)
            .unwrap()
            .into_iter()
            .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
            .collect();
        out.sort();
        out
    };
    for (sql, want) in [
        ("UPDATE p SET id = 6 WHERE id = 1 RETURNING p, pg_typeof(p), p::text, (p).id, p IS NULL", vec!["(6)|p|(6)|6|f"]),
        ("DELETE FROM f WHERE id = 2 RETURNING f, f::text", vec!["(2,2,0)|(2,2,0)"]),
        ("INSERT INTO f VALUES (5, 7, 1) RETURNING f, f.*, (f).pid", vec!["(5,7,1)|5|7|1|7"]),
        ("UPDATE f AS z SET x = 9 WHERE id = 5 RETURNING z, z IS NULL, pg_typeof(z)", vec!["(5,7,9)|f|f"]),
        ("INSERT INTO l VALUES (NULL, NULL) RETURNING l, l IS NULL", vec!["(,)|t"]),
        ("INSERT INTO p VALUES (40) ON CONFLICT (id) DO UPDATE SET id = 41 RETURNING p, old, new", vec!["(40)||(40)"]),
        ("INSERT INTO p VALUES (40) ON CONFLICT (id) DO UPDATE SET id = 41 RETURNING p, old, new", vec!["(41)|(40)|(41)"]),
        ("UPDATE p AS old SET id = 8 WHERE id = 6 RETURNING old, old.id, new", vec!["(8)|8|(8)"]),
        (
            "UPDATE p SET id = 9 WHERE id = 8 RETURNING p, (SELECT count(*) FROM p WHERE p IS NOT NULL), (SELECT max(p::text) FROM p)",
            vec!["(9)|4|(8)"],
        ),
    ] {
        assert_eq!(rows(&mut w, sql), want, "{sql}");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn an_on_conflict_meets_a_null_key_its_nulls_not_distinct_as_18_6_meets_it() {
    // As 18.6 answered on 28818 (2026-12-06, `tmp/wrong34n/w308.probe`, `w308b.probe`): under NULLS
    // NOT DISTINCT a proposed row's NULL meets a held row's NULL on its arbiter, in a key of one
    // column or several, on a partitioned table, under a unique index; NULLs kept distinct meet none.
    let path = tmp("writes-nulls-not-distinct.snail");
    let ddl = "CREATE SCHEMA fo; CREATE TABLE fo.pn (a integer UNIQUE NULLS NOT DISTINCT); \
               CREATE TABLE fo.pt (a text UNIQUE NULLS NOT DISTINCT, b integer); \
               CREATE TABLE fo.pm (a integer, b integer, c text, UNIQUE NULLS NOT DISTINCT (a, b)); \
               CREATE TABLE fo.pd (a integer UNIQUE, b integer); \
               CREATE TABLE fo.pp (a integer, b integer, c text, UNIQUE NULLS NOT DISTINCT (a, b)) PARTITION BY LIST (b); \
               CREATE TABLE fo.pp1 PARTITION OF fo.pp FOR VALUES IN (1); \
               CREATE TABLE fo.pp2 PARTITION OF fo.pp FOR VALUES IN (2); \
               CREATE TABLE fo.pi (a integer, c text); \
               CREATE UNIQUE INDEX pi_a ON fo.pi (a) NULLS NOT DISTINCT;";
    write(&path, &warren_snail::catalog::Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("SET search_path = fo, public").unwrap();
    for sql in [
        "INSERT INTO pn VALUES (NULL)",
        "INSERT INTO pt VALUES (NULL, 1)",
        "INSERT INTO pm VALUES (NULL, 1, 'x'), (NULL, NULL, 'y'), (1, NULL, 'z')",
        "INSERT INTO pd VALUES (NULL, 1)",
        "INSERT INTO pp VALUES (NULL, 1, 'x'), (NULL, 2, 'y')",
        "INSERT INTO pi VALUES (NULL, 'x')",
    ] {
        w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    let rows = |w: &mut Snail, sql: &str| -> Vec<String> {
        let b = w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).answer.unwrap();
        let mut out: Vec<String> = w
            .text_of(&b)
            .unwrap()
            .into_iter()
            .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
            .collect();
        out.sort();
        out
    };
    for (sql, want) in [
        ("INSERT INTO pn VALUES (NULL) ON CONFLICT (a) DO UPDATE SET a = excluded.a RETURNING a, old.a IS NULL", vec!["|t"]),
        ("INSERT INTO pn VALUES (NULL) ON CONFLICT (a) DO NOTHING RETURNING a", vec![]),
        ("SELECT count(*) FROM pn", vec!["1"]),
        ("INSERT INTO pt VALUES (NULL, 2) ON CONFLICT (a) DO UPDATE SET b = excluded.b RETURNING a, b", vec!["|2"]),
        ("SELECT a, b FROM pt", vec!["|2"]),
        (
            "INSERT INTO pm VALUES (NULL, 1, 'x2'), (NULL, NULL, 'y2'), (1, NULL, 'z2'), (2, NULL, 'w') \
             ON CONFLICT (a, b) DO UPDATE SET c = pm.c || excluded.c RETURNING a, b, c, old.c",
            vec!["1||zz2|z", "2||w|", "|1|xx2|x", "||yy2|y"],
        ),
        ("INSERT INTO pm VALUES (NULL, 1, 'q'), (NULL, 2, 'r') ON CONFLICT DO NOTHING RETURNING a, b, c", vec!["|2|r"]),
        ("INSERT INTO pm VALUES (NULL, NULL, 'v') ON CONFLICT (a, b) DO UPDATE SET c = 'u' WHERE pm.c = 'nope' RETURNING c", vec![]),
        ("SELECT a, b, c FROM pm", vec!["1||zz2", "2||w", "|1|xx2", "|2|r", "||yy2"]),
        ("INSERT INTO pd VALUES (NULL, 2) ON CONFLICT (a) DO UPDATE SET b = 9 RETURNING a, b", vec!["|2"]),
        ("SELECT a, b FROM pd", vec!["|1", "|2"]),
        ("INSERT INTO pp VALUES (NULL, 2, 'y2') ON CONFLICT (a, b) DO UPDATE SET c = excluded.c RETURNING a, b, c, old.c", vec!["|2|y2|y"]),
        ("SELECT a, b, c FROM pp", vec!["|1|x", "|2|y2"]),
        ("INSERT INTO pi SELECT NULL, 'y' ON CONFLICT (a) DO UPDATE SET c = excluded.c RETURNING c, old.c", vec!["y|x"]),
    ] {
        assert_eq!(rows(&mut w, sql), want, "{sql}");
    }
    for (sql, want) in [
        (
            "INSERT INTO pm VALUES (NULL, 3, 'a'), (NULL, 3, 'b') ON CONFLICT (a, b) DO UPDATE SET c = excluded.c RETURNING c",
            "ON CONFLICT DO UPDATE command cannot affect row a second time",
        ),
        ("INSERT INTO pn VALUES (NULL)", "duplicate key value violates unique constraint \"pn_a_key\""),
        ("INSERT INTO pi SELECT NULL::int, 'z' FROM generate_series(1, 1)", "duplicate key value violates unique constraint \"pi_a\""),
    ] {
        let e = w.execute(sql).map(|_| ()).unwrap_err().to_string();
        assert!(e.contains(want), "{sql}: {e}");
    }
}

// ON CONFLICT writes its proposed rows a chunk at a time within the room, each looked up among the
// rows written before it, as 18.6 writes each before it looks up the next: the table 18.6 leaves after
// DO UPDATE and DO NOTHING, past the room and within it; a row the statement wrote, or set by DO
// UPDATE to what it held, met again by DO UPDATE refused.
#[test]
#[cfg(feature = "standalone")]
fn on_conflict_writes_each_row_before_the_next_past_the_room_and_within_it() {
    use warren_snail::catalog::Catalog;
    use warren_snail::room::Sizes;
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.u (k bigint PRIMARY KEY, v bigint NOT NULL, w text);";
    for (name, room) in [("writes-on-conflict-64k.snail", Some(65_536)), ("writes-on-conflict.snail", None)] {
        let path = tmp(name);
        write(&path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
        let mut w = Snail::open_writing(&path).unwrap();
        if let Some(b) = room {
            w.size_rounds(Sizes::of(b));
        }
        w.execute("INSERT INTO s.u SELECT i * 2, i, 'w' || i FROM generate_series(0, 9999) i")
            .unwrap();
        let asked = |w: &mut Snail, q: &str| -> Vec<String> {
            let (b, _) = w.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
            w.text_of(&b)
                .unwrap()
                .into_iter()
                .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
                .collect()
        };
        let d = w
            .execute(
                "INSERT INTO s.u SELECT i, -i, 'n' || i FROM generate_series(0, 19999) i \
                 ON CONFLICT (k) DO UPDATE SET v = s.u.v + excluded.v, w = excluded.w \
                 WHERE s.u.k % 4 = 0",
            )
            .unwrap();
        assert_eq!(d.rows, 15_000, "{name}");
        let (staged, most) = w.held_most();
        eprintln!("{name}: pages written {}, staged most {staged}, room most {most}", d.pages_written);
        // Past the room its pages are sent to the file as D5 sends them, its rows held a chunk at a
        // time, at most a chunk past the room, so it writes near what it writes within the room.
        assert!(room.is_none_or(|b| staged <= b && most <= b + 16_384), "{name}: {staged} {most}");
        assert!(d.pages_written < 1_000, "{name}: {}", d.pages_written);
        assert_eq!(
            asked(&mut w, "SELECT count(*), sum(v), sum(length(w)), count(*) FILTER (WHERE w LIKE 'n%') FROM s.u"),
            vec!["20000|-99995000|106112|15000"],
            "{name}"
        );
        let d = w
            .execute("INSERT INTO s.u SELECT i, i, 'm' FROM generate_series(19990, 20009) i ON CONFLICT DO NOTHING")
            .unwrap();
        assert_eq!(d.rows, 10, "{name}");
        assert_eq!(asked(&mut w, "SELECT count(*), sum(v) FROM s.u"), vec!["20010|-99794955"], "{name}");
        let d = w
            .execute("INSERT INTO s.u SELECT i % 5 + 30000, i, 'd' FROM generate_series(0, 19) i ON CONFLICT DO NOTHING")
            .unwrap();
        assert_eq!(d.rows, 5, "{name}");
        assert_eq!(asked(&mut w, "SELECT count(*), sum(v) FROM s.u WHERE k >= 30000"), vec!["5|10"], "{name}");
        for q in [
            "INSERT INTO s.u SELECT i % 5 + 40000, i, 'd' FROM generate_series(0, 19) i ON CONFLICT (k) DO UPDATE SET v = excluded.v",
            "INSERT INTO s.u VALUES (50000, 1, 'a'), (50000, 1, 'a') ON CONFLICT (k) DO UPDATE SET v = s.u.v",
            "INSERT INTO s.u VALUES (2, 1, 'a'), (2, 1, 'a') ON CONFLICT (k) DO UPDATE SET v = s.u.v",
        ] {
            let e = w.execute(q).unwrap_err().to_string();
            assert!(e.contains("ON CONFLICT DO UPDATE command cannot affect row a second time"), "{q}: {e}");
        }
        assert_eq!(asked(&mut w, "SELECT count(*), sum(v) FROM s.u"), vec!["20015|-99794945"], "{name}");
        let d = w
            .execute(
                "INSERT INTO s.u SELECT i, 7, 'r' FROM generate_series(1, 5) i \
                 ON CONFLICT (k) DO UPDATE SET v = s.u.v + 1 RETURNING k, v, w",
            )
            .unwrap();
        let returned: Vec<String> = w
            .text_of(&d.answer.unwrap())
            .unwrap()
            .into_iter()
            .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
            .collect();
        assert_eq!(returned, vec!["1|0|n1", "2|2|w1", "3|-2|n3", "4|-1|n4", "5|-4|n5"], "{name}");
        // A key proposed again 19,999 rows after its first, chunks written between: held and set to
        // what it held, or new; then DO NOTHING passing over it.
        for q in [
            "INSERT INTO s.u SELECT CASE WHEN i IN (0, 19999) THEN 2 ELSE i + 100000 END, 1, 'a' \
             FROM generate_series(0, 19999) i ON CONFLICT (k) DO UPDATE SET v = s.u.v",
            "INSERT INTO s.u SELECT CASE WHEN i IN (0, 19999) THEN 60000 ELSE i + 100000 END, 1, 'a' \
             FROM generate_series(0, 19999) i ON CONFLICT (k) DO UPDATE SET v = s.u.v + 1",
        ] {
            let e = w.execute(q).unwrap_err().to_string();
            assert!(e.contains("ON CONFLICT DO UPDATE command cannot affect row a second time"), "{q}: {e}");
        }
        let d = w
            .execute(
                "INSERT INTO s.u SELECT CASE WHEN i IN (0, 19999) THEN 60000 ELSE i + 100000 END, 1, 'a' \
                 FROM generate_series(0, 19999) i ON CONFLICT DO NOTHING",
            )
            .unwrap();
        assert_eq!(d.rows, 19_999, "{name}");
        assert_eq!(asked(&mut w, "SELECT count(*), sum(v) FROM s.u WHERE k >= 60000"), vec!["19999|19999"], "{name}");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_write_alone_s_returning_reading_ctid_beside_a_draw_draws_once_a_row() {
    // As 18.6 answered on 28818 (2026-12-08, `tmp/y18/ask1.sh`; W354): each row's entry true, the
    // sequence drawn once a row, `last_value` 2 after the INSERT and 4 after the UPDATE.
    let path = tmp("writes-ctid-draw.snail");
    let ddl = "CREATE SCHEMA fo; CREATE TABLE fo.t (id integer PRIMARY KEY, a text); CREATE SEQUENCE fo.s;";
    write(&path, &warren_snail::catalog::Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO fo.t VALUES (1, 'a'), (2, 'b')").unwrap();
    let rows = |w: &mut Snail, sql: &str| -> Vec<String> {
        let b = w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).answer.unwrap();
        w.text_of(&b)
            .unwrap()
            .concat()
            .chunks(b.num_columns())
            .map(|r| r.iter().map(|v| v.clone().unwrap_or_default()).collect::<Vec<_>>().join("|"))
            .collect()
    };
    assert_eq!(
        rows(&mut w, "INSERT INTO fo.t VALUES (9, 'x'), (10, 'y') RETURNING ctid = ctid, nextval('fo.s') > 0, id"),
        ["t|t|9", "t|t|10"]
    );
    assert_eq!(rows(&mut w, "SELECT last_value FROM fo.s"), ["2"]);
    assert_eq!(
        rows(&mut w, "UPDATE fo.t SET a = 'q' WHERE id <= 2 RETURNING ctid::text <> '', nextval('fo.s') > 0, id"),
        ["t|t|1", "t|t|2"]
    );
    assert_eq!(rows(&mut w, "SELECT last_value FROM fo.s"), ["4"]);
    // Each ctid where the next SELECT finds its row.
    let returned = rows(&mut w, "UPDATE fo.t SET a = 'r' WHERE id = 9 RETURNING ctid, nextval('fo.s')");
    let found = rows(&mut w, "SELECT ctid FROM fo.t WHERE id = 9");
    assert_eq!(returned, [format!("{}|5", found[0])]);
    let returned = rows(&mut w, "INSERT INTO fo.t VALUES (11, 'z') RETURNING ctid, nextval('fo.s')");
    let found = rows(&mut w, "SELECT ctid FROM fo.t WHERE id = 11");
    assert_eq!(returned, [format!("{}|6", found[0])]);
    // A DELETE's, where it finds its rows (`tmp/y19/ask1.out`).
    assert_eq!(
        rows(&mut w, "DELETE FROM fo.t WHERE id = 9 RETURNING ctid IS NOT NULL, nextval('fo.s'), id"),
        ["t|7|9"]
    );
    assert_eq!(rows(&mut w, "SELECT last_value FROM fo.s"), ["7"]);
}

#[test]
#[cfg(feature = "standalone")]
fn a_write_alone_joined_to_a_from_returning_ctid_beside_a_draw_draws_once_a_row() {
    // As 18.6 answered on 28818 (2026-12-12, `tmp/y20/ask2.sh`; W364): each row's FROM value beside
    // it, the sequence drawn once a row, each ctid where the next SELECT finds its row.
    let path = tmp("writes-from-ctid-draw.snail");
    let ddl = "CREATE SCHEMA fo; CREATE TABLE fo.t (id integer PRIMARY KEY, x text); \
               CREATE TABLE fo.u (id integer PRIMARY KEY, y text); CREATE SEQUENCE fo.s;";
    write(&path, &warren_snail::catalog::Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    let rows = |w: &mut Snail, sql: &str| -> Vec<String> {
        let b = w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).answer.unwrap();
        w.text_of(&b)
            .unwrap()
            .concat()
            .chunks(b.num_columns())
            .map(|r| r.iter().map(|v| v.clone().unwrap_or_default()).collect::<Vec<_>>().join("|"))
            .collect()
    };
    let fresh = |w: &mut Snail| {
        w.execute("DELETE FROM fo.t").unwrap();
        w.execute("DELETE FROM fo.u").unwrap();
        w.execute("INSERT INTO fo.t VALUES (1, 'a'), (2, 'b'), (3, 'c')").unwrap();
        w.execute("INSERT INTO fo.u VALUES (1, 'p'), (2, 'q'), (5, 'r')").unwrap();
        w.execute("SELECT setval('fo.s', 1, false)").unwrap();
    };
    fresh(&mut w);
    let returned = rows(
        &mut w,
        "UPDATE fo.t SET x = x || u.y FROM fo.u WHERE u.id = t.id RETURNING t.ctid, nextval('fo.s'), t.id, t.x, u.y",
    );
    let found = rows(&mut w, "SELECT ctid FROM fo.t WHERE id <= 2 ORDER BY id");
    assert_eq!(
        returned,
        [format!("{}|1|1|ap|p", found[0]), format!("{}|2|2|bq|q", found[1])]
    );
    assert_eq!(rows(&mut w, "SELECT last_value FROM fo.s"), ["2"]);
    fresh(&mut w);
    let found = rows(&mut w, "SELECT ctid FROM fo.t WHERE id <= 2 ORDER BY id");
    assert_eq!(
        rows(&mut w, "DELETE FROM fo.t USING fo.u WHERE u.id = t.id RETURNING t.ctid, nextval('fo.s'), t.id, u.y"),
        [format!("{}|1|1|p", found[0]), format!("{}|2|2|q", found[1])]
    );
    assert_eq!(rows(&mut w, "SELECT last_value FROM fo.s"), ["2"]);
}

#[test]
#[cfg(feature = "standalone")]
fn a_returning_entry_whose_draw_turns_on_ctid_is_refused_by_name() {
    // W354 reading 2, refused by name (Kenny, 2026-12-12): 18.6 decides each such draw on the row's
    // place (`tmp/y20/ask2.sh`); refused, nothing written and nothing drawn.
    let path = tmp("writes-ctid-turns.snail");
    let ddl = "CREATE SCHEMA fo; CREATE TABLE fo.t (id integer PRIMARY KEY, x text); \
               CREATE TABLE fo.u (id integer PRIMARY KEY, y text); CREATE SEQUENCE fo.s;";
    write(&path, &warren_snail::catalog::Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO fo.t VALUES (1, 'a'), (2, 'b'), (3, 'c')").unwrap();
    w.execute("INSERT INTO fo.u VALUES (1, 'p'), (2, 'q'), (5, 'r')").unwrap();
    for sql in [
        "INSERT INTO fo.t VALUES (7, 'z') RETURNING ctid, CASE WHEN ctid IS NULL THEN nextval('fo.s') END",
        "INSERT INTO fo.t VALUES (7, 'z') RETURNING ctid, CASE WHEN ctid = '(0,4)' THEN nextval('fo.s') ELSE 0 END",
        "UPDATE fo.t SET x = 'n' WHERE id = 1 RETURNING ctid, CASE WHEN ctid IS NOT NULL THEN nextval('fo.s') END",
        "DELETE FROM fo.t WHERE id = 1 RETURNING ctid, COALESCE(ctid::text, nextval('fo.s')::text)",
        "UPDATE fo.t SET x = 'n' FROM fo.u WHERE u.id = t.id RETURNING t.ctid, CASE WHEN t.ctid IS NOT NULL THEN nextval('fo.s') END",
        "DELETE FROM fo.t USING fo.u WHERE u.id = t.id RETURNING t.ctid, t.ctid IS NULL OR nextval('fo.s') > 0",
        // Widened (Kenny, 2026-12-12): a draw beside any comparison reading ctid under an AND or
        // an OR (`tmp/y21/ask0.sh`).
        "INSERT INTO fo.t VALUES (7, 'z'), (8, 'w') RETURNING ctid, ctid = '(0,4)' AND nextval('fo.s') > 0",
        "INSERT INTO fo.t VALUES (7, 'z'), (8, 'w') RETURNING ctid, ctid = ctid AND nextval('fo.s') > 0",
        "UPDATE fo.t SET x = 'n' WHERE id <= 2 RETURNING ctid, (ctid::text <> '') AND nextval('fo.s') > 0",
        "UPDATE fo.t SET x = 'n' WHERE id <= 2 RETURNING ctid, ctid <> '(0,5)' OR nextval('fo.s') > 0",
        "DELETE FROM fo.t WHERE id <= 2 RETURNING ctid, nextval('fo.s') > 0 AND ctid = '(0,1)'",
        "UPDATE fo.t SET x = 'n' FROM fo.u WHERE u.id = t.id RETURNING t.ctid, t.ctid > '(0,4)' AND nextval('fo.s') > 0",
        "DELETE FROM fo.t USING fo.u WHERE u.id = t.id RETURNING t.ctid, t.ctid = '(0,2)' OR nextval('fo.s') > 0",
    ] {
        let e = w.execute(sql).map(|_| ()).unwrap_err().to_string();
        assert!(e.contains("whose draw turns on ctid"), "{sql}: {e}");
    }
    let b = w.execute("SELECT string_agg(id || x, ',' ORDER BY id) FROM fo.t").unwrap().answer.unwrap();
    assert_eq!(w.text_of(&b).unwrap().concat(), [Some("1a,2b,3c".to_string())]);
    let b = w.execute("SELECT is_called FROM fo.s").unwrap().answer.unwrap();
    assert_eq!(w.text_of(&b).unwrap().concat(), [Some("f".to_string())]);
}

/// A WITH's writes' changes, held unapplied until its question is answered, and their RETURNING's
/// rows, held until it reads them, counted in the round's room and written past it to the round's
/// own file, once, and read back once as they apply or are read: the answers 18.6's past a room of
/// 64 KiB and within 128 MiB.
#[test]
#[cfg(feature = "standalone")]
fn a_with_s_held_changes_are_counted_and_spilled_past_the_room() {
    use warren_snail::catalog::Catalog;
    use warren_snail::room::Sizes;
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.u (k bigint PRIMARY KEY, v bigint NOT NULL, w text);";
    for (name, room) in [("writes-with-held-64k.snail", Some(65_536)), ("writes-with-held.snail", None)] {
        let path = tmp(name);
        write(&path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
        let mut w = Snail::open_writing(&path).unwrap();
        if let Some(b) = room {
            w.size_rounds(Sizes::of(b));
        }
        w.execute("INSERT INTO s.u SELECT i, i, 'w' || i FROM generate_series(1, 20000) i")
            .unwrap();
        let text = |w: &Snail, b: &arrow::array::RecordBatch| -> Vec<String> {
            w.text_of(b)
                .unwrap()
                .into_iter()
                .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
                .collect()
        };
        let asked = |w: &mut Snail, q: &str| -> Vec<String> {
            let (b, _) = w.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
            text(w, &b)
        };
        let d = w
            .execute(
                "WITH d AS (UPDATE s.u SET v = v + 1, w = w || 'x' WHERE k % 2 = 0 RETURNING k, v, w), \
                 e AS (DELETE FROM s.u WHERE k % 3 = 0 RETURNING k, v) \
                 SELECT (SELECT count(*) FROM d), (SELECT sum(v) FROM d), (SELECT sum(length(w)) FROM d), \
                 (SELECT count(*) FROM e), (SELECT sum(v) FROM e)",
            )
            .unwrap();
        assert_eq!(text(&w, &d.answer.unwrap()), vec!["10000|100020000|64449|3333|33326667"], "{name}");
        let (written, read) = w.spilled();
        let (_, most) = w.held_most();
        eprintln!("{name}: spilled {written}/{read}, most {most}");
        match room {
            // Past the room its held changes and its writes' RETURNING rows go to the round's file
            // once and come back once, the room's most the room and a chunk past it.
            Some(b) => assert!(written >= 450 && read >= written && most < 2 * b, "{name}: {written} {read} {most}"),
            // Within it nothing is written, and the most counts the changes held.
            None => assert!((written, read) == (0, 0) && most > 4 << 20, "{name}: {written} {read} {most}"),
        }
        assert_eq!(asked(&mut w, "SELECT count(*), sum(v), sum(length(w)) FROM s.u"), vec!["16667|166693333|100749"], "{name}");
        let d = w
            .execute(
                "WITH i AS (INSERT INTO s.u SELECT i, -i, 'n' || i FROM generate_series(20001, 30000) i RETURNING k, v) \
                 UPDATE s.u SET v = s.u.v * 2 FROM (SELECT count(*) c, sum(v) s FROM i) x WHERE s.u.k = 1 \
                 RETURNING s.u.k, s.u.v, x.c, x.s",
            )
            .unwrap();
        assert_eq!(text(&w, &d.answer.unwrap()), vec!["1|2|10000|-250005000"], "{name}");
        let (written, read) = w.spilled();
        let (_, most) = w.held_most();
        eprintln!("{name}: spilled {written}/{read}, most {most}");
        assert_eq!(asked(&mut w, "SELECT count(*), sum(v), sum(length(w)) FROM s.u"), vec!["26667|-83311666|160749"], "{name}");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn an_update_joined_to_a_from_drawing_in_set_and_returning_draws_row_by_row() {
    // As 18.6 answered on 28818 (2026-12-12, `tmp/y21/ask2.sh`; W366): each row's SET draws, then
    // its RETURNING's, row by row.
    let path = tmp("writes-from-set-draw.snail");
    let ddl = "CREATE SCHEMA fo; CREATE TABLE fo.t (id integer PRIMARY KEY, x text); \
               CREATE TABLE fo.u (id integer PRIMARY KEY, y text); CREATE SEQUENCE fo.s;";
    write(&path, &warren_snail::catalog::Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    let rows = |w: &mut Snail, sql: &str| -> Vec<String> {
        let b = w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).answer.unwrap();
        w.text_of(&b)
            .unwrap()
            .concat()
            .chunks(b.num_columns())
            .map(|r| r.iter().map(|v| v.clone().unwrap_or_default()).collect::<Vec<_>>().join("|"))
            .collect()
    };
    let fresh = |w: &mut Snail| {
        w.execute("DELETE FROM fo.t").unwrap();
        w.execute("DELETE FROM fo.u").unwrap();
        w.execute("INSERT INTO fo.t VALUES (1, 'a'), (2, 'b'), (3, 'c')").unwrap();
        w.execute("INSERT INTO fo.u VALUES (1, 'p'), (2, 'q'), (5, 'r')").unwrap();
        w.execute("SELECT setval('fo.s', 1, false)").unwrap();
    };
    for (sql, answer, table) in [
        (
            "UPDATE fo.t SET x = x || nextval('fo.s') FROM fo.u WHERE u.id = t.id RETURNING t.x, u.y, nextval('fo.s')",
            ["a1|p|2", "b3|q|4"],
            ["1|a1", "2|b3", "3|c"],
        ),
        (
            "UPDATE fo.t SET x = y || nextval('fo.s') FROM fo.u WHERE u.id = t.id RETURNING t.x, nextval('fo.s')",
            ["p1|2", "q3|4"],
            ["1|p1", "2|q3", "3|c"],
        ),
        (
            "UPDATE fo.t SET x = u.y || nextval('fo.s'), id = t.id + 10 FROM fo.u WHERE u.id = t.id \
             RETURNING t.id, t.x, nextval('fo.s')",
            ["11|p1|2", "12|q3|4"],
            ["3|c", "11|p1", "12|q3"],
        ),
        (
            "WITH w AS (UPDATE fo.t SET x = x || nextval('fo.s') FROM fo.u WHERE u.id = t.id \
             RETURNING t.x, u.y, nextval('fo.s') AS n) SELECT * FROM w ORDER BY n",
            ["a1|p|2", "b3|q|4"],
            ["1|a1", "2|b3", "3|c"],
        ),
        // The statement drawing outside its WITH too (`tmp/y21/ask2b.sh`).
        (
            "WITH w AS (UPDATE fo.t SET x = x || nextval('fo.s') FROM fo.u WHERE u.id = t.id \
             RETURNING t.x, u.y) SELECT x, y, nextval('fo.s') FROM w",
            ["a1|p|2", "b3|q|4"],
            ["1|a1", "2|b3", "3|c"],
        ),
    ] {
        fresh(&mut w);
        assert_eq!(rows(&mut w, sql), answer, "{sql}");
        assert_eq!(rows(&mut w, "SELECT last_value FROM fo.s"), ["4"], "{sql}");
        assert_eq!(rows(&mut w, "SELECT id, x FROM fo.t ORDER BY id"), table, "{sql}");
    }
}
