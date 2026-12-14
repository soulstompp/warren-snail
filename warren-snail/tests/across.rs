//! Several snails opened together, the weather's stations in one and its readings in another: a
//! join across them answered as one snail holding both answers it, each snail read its predicted
//! pages; every root read twice, taken where none changed; a name two snails hold refused; a
//! transaction writing both, one root deciding, and a crash between the roots leaving each snail
//! whole and the round across them all or nothing; writers waiting in a ring across the files.

mod weather;

use std::path::{Path, PathBuf};
use warren_snail::catalog::Catalog;
use warren_snail::read::{Round, Snails};
use weather::*;

/// The stations alone, and the readings alone, each as the weather's DDL declares it: a snail is
/// one schema, so the stations lie in `sites`.
const STATIONS: &str = "CREATE SCHEMA sites; 
CREATE TABLE sites.stations (
    network_id integer NOT NULL,
    station_no integer NOT NULL,
    name character varying(80) NOT NULL,
    PRIMARY KEY (network_id, station_no)
);
CREATE INDEX s_name ON sites.stations (name, network_id, station_no);
";

const READINGS: &str = "CREATE SCHEMA weather; 
CREATE FUNCTION weather.clock(timestamptz) RETURNS timestamp
    LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$ SELECT $1 AT TIME ZONE 'UTC' $$;
CREATE TABLE weather.readings (
    reading_id bigint NOT NULL,
    network_id integer NOT NULL,
    station_no integer NOT NULL,
    feed character varying(32) NOT NULL,
    observed_at timestamptz NOT NULL,
    checked_at timestamptz,
    PRIMARY KEY (reading_id)
);
CREATE INDEX r_station ON weather.readings (network_id, station_no);
ALTER TABLE weather.readings CLUSTER ON r_station;
CREATE INDEX r_month ON weather.readings
    ((extract(month FROM weather.clock(observed_at))::smallint), observed_at) INCLUDE (checked_at);
";

/// The sample's stations in one snail and its readings in another, and both in a third.
struct Split {
    stations: PathBuf,
    readings: PathBuf,
    both: PathBuf,
}

fn split(name: &str, s: &Sample) -> Split {
    let one = |file: &str, ddl: &str, table: &str, rows: Rows| {
        let path = tmp(&format!("{name}-{file}.snail"));
        write(
            &path,
            &Catalog::parse(ddl).unwrap(),
            &[(table.into(), rows)],
        )
        .unwrap();
        path
    };
    Split {
        stations: one("stations", STATIONS, "sites.stations", stations(s)),
        readings: one("readings", READINGS, "weather.readings", readings(s)),
        both: snail(&format!("{name}-both"), s),
    }
}

use warren_snail::write::Rows;

fn paths(s: &Split) -> [&Path; 2] {
    [&s.stations, &s.readings]
}

/// The snails opened together, holding no page between rounds.
fn together(s: &Split) -> Snails {
    #[cfg(feature = "standalone")]
    return Snails::open_holding(&paths(s), 0).unwrap();
    #[cfg(not(feature = "standalone"))]
    Snails::open(&paths(s)).unwrap()
}

/// Every snail's part of a round across them read its predicted pages, less those held.
fn each_exact(q: &str, round: &Round) {
    assert_eq!(round.snails.len(), 2, "{q}: {round:?}");
    for part in &round.snails {
        assert_eq!(
            part.column_pages_read,
            part.column_pages_predicted - part.column_pages_held,
            "{q}: {round:?}"
        );
    }
    exact(q, round);
}

/// A question across the two as the snail holding both reads it: its stations in `weather`.
fn in_one(q: &str) -> String {
    q.replace("sites.stations", "weather.stations")
}

/// A station's readings, joined across the two.
fn joined(network: i64, station: i64) -> String {
    format!(
        "SELECT count(*) FROM sites.stations s JOIN weather.readings r \
         ON r.network_id = s.network_id AND r.station_no = s.station_no \
         WHERE s.network_id = {network} AND s.station_no = {station}"
    )
}

#[test]
fn a_join_across_two_snails_answers_as_one_snail_holding_both_and_each_reads_its_predicted_pages() {
    let s = sample(20_000);
    let split = split("across-joins", &s);
    let mut both = fresh(&split.both);
    let mut across = together(&split);
    let (network, station) = busiest(&s);
    let name = commonest_name(&s);
    let questions = [
        joined(network, station),
        format!(
            "SELECT s.name, count(*) FROM sites.stations s JOIN weather.readings r \
             ON r.network_id = s.network_id AND r.station_no = s.station_no \
             WHERE s.network_id = {network} GROUP BY s.name"
        ),
        "SELECT r.reading_id, s.name FROM weather.readings r JOIN sites.stations s \
         ON s.network_id = r.network_id AND s.station_no = r.station_no \
         WHERE r.observed_at >= '2022-03-01 00:00:00+00' AND r.observed_at < '2022-03-02 00:00:00+00'"
            .to_string(),
        format!(
            "SELECT r.feed, count(*) FROM sites.stations s JOIN weather.readings r \
             ON r.network_id = s.network_id AND r.station_no = s.station_no \
             WHERE s.name = '{name}' GROUP BY r.feed ORDER BY r.feed"
        ),
        "SELECT s.network_id, s.station_no, r.reading_id FROM sites.stations s \
         LEFT JOIN weather.readings r ON r.network_id = s.network_id AND r.station_no = s.station_no \
         AND r.feed = 'AWS Backup' WHERE s.network_id < 40"
            .to_string(),
    ];
    for q in &questions {
        let (want, alone) = both.ask(&in_one(q), None).unwrap_or_else(|e| panic!("{q}: {e}"));
        let (got, round) = across.ask(q).unwrap_or_else(|e| panic!("{q}: {e}"));
        assert_eq!(bag(&got), bag(&want), "{q}");
        assert!(want.num_rows() > 0, "{q}");
        // Each table read along the same order, its pages as one snail reads them.
        assert_eq!(round.order, alone.order, "{q}");
        assert_eq!(
            round.column_pages_predicted, alone.column_pages_predicted,
            "{q}"
        );
        each_exact(q, &round);
        assert!(
            round.snails.iter().all(|p| p.column_pages_predicted > 0),
            "{q}: {round:?}"
        );
        // Every root read twice: two pages a copy pair, two snails.
        assert_eq!(round.pages_at_start, 8, "{q}: {round:?}");
        assert!(round.snails.iter().all(|p| p.pages_at_start == 4));
    }
}

#[test]
fn a_question_on_one_snail_s_tables_is_read_as_that_snail_reads_it() {
    let s = sample(5_000);
    let split = split("across-one", &s);
    let mut alone = fresh(&split.readings);
    let mut across = together(&split);
    let q = format!("SELECT count(*), max(r.observed_at) FROM weather.readings r WHERE {SPAN}");
    let (want, r1) = alone.ask(&q, None).unwrap();
    let (got, r2) = across.ask(&q).unwrap();
    assert_eq!(bag(&got), bag(&want));
    assert_eq!(
        (r2.order.as_str(), r2.column_pages_predicted),
        (r1.order.as_str(), r1.column_pages_predicted)
    );
    // Its part is the readings' snail's; the stations' read only its root, twice.
    assert_eq!(
        r2.snails[1].column_pages_predicted,
        r1.column_pages_predicted
    );
    assert_eq!(
        (r2.snails[0].pages_at_start, r2.snails[0].column_pages_read),
        (4, 0)
    );
    // One snail opened alone reads its root once.
    #[cfg(feature = "standalone")]
    let mut one = Snails::open_holding(&[&split.readings], 0).unwrap();
    #[cfg(not(feature = "standalone"))]
    let mut one = Snails::open(&[&split.readings]).unwrap();
    let (_, r3) = one.ask(&q).unwrap();
    assert_eq!(r3.pages_at_start, 2);
    assert!(r3.snails.is_empty());
}

/// Snails opened apart and read together, on the roots they took at one moment, answer a join as
/// the snails opened together do, each table read along the same order in the same pages; and the
/// join priced from their directories alone reads no column page: the table read first exactly as
/// the round reads it, each table kept to its keys between the fewest pages and the most.
#[test]
fn snails_read_together_answer_as_snails_opened_together_and_their_join_is_priced_within_its_bounds(
) {
    use warren_snail::read::{answer_together, at_one_moment, price_together};
    let s = sample(20_000);
    let split = split("together-joins", &s);
    let (network, station) = busiest(&s);
    let name = commonest_name(&s);
    let questions = [
        joined(network, station),
        format!(
            "SELECT s.name, count(*) FROM sites.stations s JOIN weather.readings r \
             ON r.network_id = s.network_id AND r.station_no = s.station_no \
             WHERE s.network_id = {network} GROUP BY s.name"
        ),
        format!(
            "SELECT r.feed, count(*) FROM sites.stations s JOIN weather.readings r \
             ON r.network_id = s.network_id AND r.station_no = s.station_no \
             WHERE s.name = '{name}' GROUP BY r.feed"
        ),
        "SELECT s.name, r.reading_id FROM weather.readings r JOIN sites.stations s \
         ON s.network_id = r.network_id AND s.station_no = r.station_no \
         WHERE r.observed_at >= '2022-03-01 00:00:00+00' AND r.observed_at < '2022-03-02 00:00:00+00'"
            .to_string(),
        "SELECT s.network_id, s.station_no, r.reading_id FROM sites.stations s \
         LEFT JOIN weather.readings r ON r.network_id = s.network_id AND r.station_no = s.station_no \
         AND r.feed = 'AWS Backup' WHERE s.network_id < 40"
            .to_string(),
    ];
    for q in &questions {
        let mut across = together(&split);
        let (want, opened) = across.ask(q).unwrap_or_else(|e| panic!("{q}: {e}"));
        let mut apart = [fresh(&split.stations), fresh(&split.readings)];
        assert_eq!(at_one_moment(&mut apart).unwrap(), vec![2, 2], "{q}");
        let refs = [&apart[0], &apart[1]];
        let before: Vec<u64> = refs.iter().map(|s| s.pages_read()).collect();
        let priced = price_together(&refs, q).unwrap_or_else(|e| panic!("{q}: {e}"));
        let read: u64 = refs
            .iter()
            .zip(&before)
            .map(|(s, b)| s.pages_read() - b)
            .sum();
        assert_eq!(read, priced.directory_pages(), "{q}: {priced:?}");
        let (got, round) = answer_together(&refs, q).unwrap_or_else(|e| panic!("{q}: {e}"));
        assert_eq!(bag(&got), bag(&want), "{q}");
        assert_eq!(round.order, opened.order, "{q}");
        assert_eq!(
            round.column_pages_predicted, opened.column_pages_predicted,
            "{q}"
        );
        each_exact(q, &round);
        assert_eq!(priced.order(), round.order, "{q}: {priced:?}");
        for (k, t) in priced.tables.iter().enumerate() {
            let part = &round.snails[usize::from(t.table == "weather.readings")];
            let pages = part.column_pages_predicted;
            assert!(
                t.column_pages_low <= pages && pages <= t.column_pages_high,
                "{q}: {t:?} against {pages}"
            );
            assert!(
                t.column_pages_low <= t.column_pages_estimate
                    && t.column_pages_estimate <= t.column_pages_high,
                "{q}: {t:?}"
            );
            if k == 0 || !t.kept {
                assert_eq!(t.column_pages_low, pages, "{q}: {t:?}");
            }
        }
    }
    // The first question's readings are kept to one station's keys: priced from the round of one
    // key, far under their whole read.
    let mut apart = [fresh(&split.stations), fresh(&split.readings)];
    at_one_moment(&mut apart).unwrap();
    let priced = price_together(&[&apart[0], &apart[1]], &questions[0]).unwrap();
    let kept = &priced.tables[1];
    assert!(kept.kept, "{priced:?}");
    assert_eq!(
        kept.key_column_pages
            .map(|p| p * priced.tables[0].rows_estimate),
        Some(kept.column_pages_estimate)
    );
    assert!(
        kept.column_pages_estimate < kept.column_pages_high,
        "{priced:?}"
    );
}

#[test]
fn a_table_named_anywhere_in_a_question_is_read_from_the_snail_holding_it() {
    let int = |v: &[Option<i64>]| warren_snail::values::Values::Int(v.to_vec());
    let ints = |v: [i64; 5]| int(&v.map(Some));
    let (t_ddl, u_ddl) = (
        "CREATE SCHEMA a; CREATE TABLE a.t (id integer NOT NULL, g integer, v integer, PRIMARY KEY (id));",
        "CREATE SCHEMA b; CREATE TABLE b.u (id integer NOT NULL, t_id integer, w integer, PRIMARY KEY (id));",
    );
    let t = || Rows {
        columns: vec![
            ints([1, 2, 3, 4, 5]),
            ints([1, 1, 2, 2, 3]),
            int(&[Some(10), None, Some(30), Some(40), None]),
        ],
    };
    let u = || Rows {
        columns: vec![
            int(&[Some(1), Some(2), Some(3), Some(4), Some(5), Some(6)]),
            int(&[Some(1), Some(1), Some(2), Some(4), Some(9), None]),
            int(&[Some(5), Some(7), Some(9), None, Some(11), Some(2)]),
        ],
    };
    let first = tmp("across-named-t.snail");
    let second = tmp("across-named-u.snail");
    let both = tmp("across-named-both.snail");
    write(
        &first,
        &Catalog::parse(t_ddl).unwrap(),
        &[("a.t".into(), t())],
    )
    .unwrap();
    write(
        &second,
        &Catalog::parse(u_ddl).unwrap(),
        &[("b.u".into(), u())],
    )
    .unwrap();
    // A snail is one schema: the one holding both holds `u` in `a`.
    write(
        &both,
        &Catalog::parse(&format!("{t_ddl}\n{}", u_ddl.replace("CREATE SCHEMA b; ", "").replace("b.u", "a.u")))
            .unwrap(),
        &[("a.t".into(), t()), ("a.u".into(), u())],
    )
    .unwrap();
    let shown = |b: &arrow::array::RecordBatch| {
        use arrow::array::Array;
        (0..b.num_rows())
            .map(|r| {
                b.columns()
                    .iter()
                    .map(|c| match c.is_null(r) {
                        true => String::new(),
                        false => arrow::util::display::array_value_to_string(c, r).unwrap(),
                    })
                    .collect::<Vec<_>>()
                    .join("|")
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    // Each answer is PostgreSQL 18.6's over the same rows.
    for (q, want) in [
        // A derived table's, alone and beside the other snail's.
        ("SELECT d.c FROM (SELECT count(*) AS c FROM b.u) d", "6"),
        (
            "SELECT e.c FROM (SELECT d.c FROM (SELECT count(*) AS c FROM b.u) d) e",
            "6",
        ),
        (
            "SELECT t.id, d.w FROM a.t t JOIN (SELECT u.t_id, u.w FROM b.u u) d ON d.t_id = t.id \
             ORDER BY 1, 2",
            "1|5 1|7 2|9 4|",
        ),
        (
            "SELECT d.id FROM (SELECT t.id FROM a.t t WHERE t.id < 3 UNION ALL SELECT u.id FROM b.u u \
             WHERE u.id < 3) d ORDER BY 1",
            "1 1 2 2",
        ),
        (
            "WITH x AS (SELECT i.id FROM (SELECT u.id FROM b.u u) i) SELECT count(*) AS c FROM x",
            "6",
        ),
        (
            "SELECT t.id, l.w FROM a.t t, LATERAL (SELECT u.w FROM b.u u WHERE u.t_id = t.id) l \
             ORDER BY 1, 2",
            "1|5 1|7 2|9 4|",
        ),
        (
            "SELECT (SELECT i.c FROM (SELECT count(*) AS c FROM b.u u) i) AS n",
            "6",
        ),
        // A subquery's under ORDER BY and GROUP BY.
        (
            "SELECT t.id FROM a.t t ORDER BY (SELECT max(u.w) FROM b.u u), t.id",
            "1 2 3 4 5",
        ),
        (
            "SELECT t.id FROM a.t t ORDER BY EXISTS (SELECT 1 FROM b.u u WHERE u.t_id = t.id), t.id",
            "3 5 1 2 4",
        ),
        (
            "SELECT t.id FROM a.t t GROUP BY t.id, (SELECT max(u.w) FROM b.u u) ORDER BY 1",
            "1 2 3 4 5",
        ),
        (
            "SELECT e.id FROM (SELECT t.id FROM a.t t ORDER BY (SELECT max(u.w) FROM b.u u), t.id \
             LIMIT 2) e",
            "1 2",
        ),
        (
            "WITH c AS (SELECT t.id FROM a.t t ORDER BY (SELECT max(u.w) FROM b.u u), t.id LIMIT 2) \
             SELECT c.id FROM c",
            "1 2",
        ),
        (
            "SELECT t.id FROM a.t t WHERE t.id < 3 UNION ALL (SELECT t2.id FROM a.t t2 \
             ORDER BY (SELECT max(u.w) FROM b.u u), t2.id LIMIT 1) ORDER BY 1",
            "1 1 2",
        ),
    ] {
        #[cfg(feature = "standalone")]
        let mut across = Snails::open_holding(&[first.as_path(), second.as_path()], 0).unwrap();
        #[cfg(not(feature = "standalone"))]
        let mut across = Snails::open(&[first.as_path(), second.as_path()]).unwrap();
        let (b, round) = across.ask(q).unwrap_or_else(|e| panic!("{q}: {e}"));
        assert_eq!(shown(&b), want, "{q}");
        for part in &round.snails {
            assert_eq!(
                part.column_pages_read,
                part.column_pages_predicted - part.column_pages_held,
                "{q}: {round:?}"
            );
        }
        let (one, _) = fresh(&both).ask(&q.replace("b.u", "a.u"), None).unwrap();
        assert_eq!(shown(&one), want, "{q}: one snail holding both");
    }
}

#[test]
fn two_snails_of_one_schema_are_refused_when_opened_together() {
    // A snail is one schema, so two holding one name, a table's, an index's or a function's, are
    // two of one schema, refused by it.
    let s = sample(500);
    let split = split("across-names", &s);
    let refused = |paths: &[&Path], schema: &str| {
        let e = Snails::open(paths).err().expect("one schema twice").to_string();
        assert!(
            e.starts_with(&format!("schema \"{schema}\" is ")) && e.contains("a snail is one schema"),
            "{e}"
        );
    };
    refused(&[&split.both, &split.readings], "weather");
    let other = tmp("across-names-other.snail");
    let ddl = "CREATE SCHEMA sites; CREATE TABLE sites.other (a integer NOT NULL, PRIMARY KEY (a)); \
               CREATE INDEX s_name ON sites.other (a);";
    write(
        &other,
        &Catalog::parse(ddl).unwrap(),
        &[(
            "sites.other".into(),
            Rows {
                columns: vec![ints(&[1, 2])],
            },
        )],
    )
    .unwrap();
    refused(&[&split.stations, &other], "sites");
    let clock = tmp("across-names-clock.snail");
    let ddl = format!(
        "{} CREATE TABLE weather.more (a integer NOT NULL, PRIMARY KEY (a));",
        READINGS.split("CREATE TABLE").next().unwrap()
    );
    write(
        &clock,
        &Catalog::parse(&ddl).unwrap(),
        &[(
            "weather.more".into(),
            Rows {
                columns: vec![ints(&[1])],
            },
        )],
    )
    .unwrap();
    refused(&[&split.readings, &clock], "weather");
}

#[cfg(feature = "standalone")]
mod written {
    use super::*;
    use warren_snail::read::{Snail, StopAcross};

    fn count_of(s: &mut Snails, q: &str) -> i64 {
        one(&s.ask(q).unwrap_or_else(|e| panic!("{q}: {e}")).0)
    }

    fn station(network: i64, no: i64) -> String {
        format!(
            "INSERT INTO sites.stations (network_id, station_no, name) VALUES ({network}, {no}, 'Sagres {no}')"
        )
    }

    fn reading(id: i64, network: i64, no: i64) -> String {
        format!(
            "INSERT INTO weather.readings (reading_id, network_id, station_no, feed, observed_at, checked_at) \
             VALUES ({id}, {network}, {no}, 'AWS Main', '2022-06-15 10:00:00+00', NULL)"
        )
    }

    fn alone_count(path: &Path, q: &str) -> i64 {
        one(&Snail::open(path).unwrap().ask(q, None).unwrap().0)
    }

    const ALL_READINGS: &str = "SELECT count(*) FROM weather.readings r";
    const ALL_STATIONS: &str = "SELECT count(*) FROM sites.stations s";

    /// A call of a name two snails' functions share finds its function by its arguments' types
    /// among both, as one database holding both chooses: each answer PostgreSQL 18.6's over the
    /// same objects in one database (2026-11-19).
    #[test]
    fn a_call_across_snails_finds_its_function_by_its_arguments_types_among_every_snails() {
        let first = tmp("across-shared-a.snail");
        let second = tmp("across-shared-b.snail");
        write(
            &first,
            &Catalog::parse(
                "CREATE SCHEMA s; CREATE TABLE s.ta (id integer PRIMARY KEY, n integer);
                 CREATE FUNCTION s.g(t text) RETURNS text LANGUAGE sql IMMUTABLE RETURN 's:' || t;
                 CREATE FUNCTION s.k(t text) RETURNS text LANGUAGE sql IMMUTABLE RETURN 'sk:' || t;",
            )
            .unwrap(),
            &[],
        )
        .unwrap();
        write(
            &second,
            &Catalog::parse(
                "CREATE TABLE tb (id integer PRIMARY KEY, n integer);
                 CREATE FUNCTION g(i integer) RETURNS text LANGUAGE sql IMMUTABLE RETURN 'p:' || i;
                 CREATE FUNCTION k(i integer) RETURNS text LANGUAGE sql IMMUTABLE RETURN 'pk:' || i;",
            )
            .unwrap(),
            &[],
        )
        .unwrap();
        let mut w = Snails::open_writing(&[first.as_path(), second.as_path()]).unwrap();
        for st in [
            "INSERT INTO s.ta VALUES (1, 10)",
            "INSERT INTO tb VALUES (1, 20)",
            "SET search_path = s, public",
        ] {
            w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
        }
        let q = "SELECT g(1) || g('x') || g(a.n) || g(b.n::text) || k(2) || k('y') FROM s.ta a \
                 JOIN tb b ON b.id = a.id";
        let (b, _) = w.ask(q).unwrap_or_else(|e| panic!("{q}: {e}"));
        let shown = arrow::util::display::array_value_to_string(b.column(0), 0).unwrap();
        assert_eq!(shown, "p:1s:xp:10s:20pk:2sk:y", "{q}");
    }

    /// A TRUNCATE of tables two snails hold empties each, in one transaction across them, and
    /// restarts each one's identity: each answer PostgreSQL 18.6's over the same tables in one
    /// database (2026-11-20).
    #[test]
    fn a_truncate_across_snails_empties_each_snails_tables() {
        let first = tmp("across-truncate-a.snail");
        let second = tmp("across-truncate-b.snail");
        for (path, ddl) in [
            (&first, "CREATE TABLE ta (id integer GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, n integer)"),
            // A snail is one schema: `tb` lies in `b`.
            (&second, "CREATE SCHEMA b; CREATE TABLE b.tb (id integer PRIMARY KEY, n integer)"),
        ] {
            write(path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
        }
        let mut w = Snails::open_writing(&[first.as_path(), second.as_path()]).unwrap();
        for st in [
            "INSERT INTO ta (n) VALUES (10), (11)",
            "INSERT INTO b.tb VALUES (1, 20)",
            "TRUNCATE ta, b.tb RESTART IDENTITY",
            "INSERT INTO ta (n) VALUES (12)",
        ] {
            w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
        }
        let q = "SELECT (SELECT max(id) FROM ta)::text || '|' || (SELECT count(*) FROM b.tb)::text";
        let (b, _) = w.ask(q).unwrap_or_else(|e| panic!("{q}: {e}"));
        let shown = arrow::util::display::array_value_to_string(b.column(0), 0).unwrap();
        assert_eq!(shown, "1|0", "{q}");
    }

    /// A VALUES list's record named inside a query over a table of either snail is the record's,
    /// its field refused, as a question, a cursor and a prepared statement across them; a table of
    /// a column `x` beside it hides the record: each as PostgreSQL 18.6 answered over the same
    /// tables in one database (2026-12-13, `tmp/wrong34y/w399w.probe`).
    #[test]
    fn a_values_list_s_record_is_refused_through_a_query_over_either_snail_s_table() {
        let first = tmp("across-values-record-a.snail");
        let second = tmp("across-values-record-b.snail");
        for (path, ddl) in [
            (
                &first,
                "CREATE SCHEMA s; CREATE TYPE s.pr AS (f1 integer, f2 integer);
                 CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer);
                 CREATE TABLE s.hx (k integer PRIMARY KEY, x s.pr);",
            ),
            (&second, "CREATE SCHEMA t; CREATE TABLE t.z (k integer PRIMARY KEY, y integer)"),
        ] {
            write(path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
        }
        let mut w = Snails::open_writing(&[first.as_path(), second.as_path()]).unwrap();
        for st in [
            "INSERT INTO s.u VALUES (1, 'q', 1)",
            "INSERT INTO s.hx VALUES (1, ROW(7, 8))",
            "INSERT INTO t.z VALUES (1, 5)",
        ] {
            w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
        }
        let v = "FROM (VALUES (ROW(1, 2))) v(x)";
        let q = format!("SELECT (SELECT (x).f1 FROM s.hx, t.z LIMIT 1) {v}");
        let (b, _) = w.ask(&q).unwrap_or_else(|e| panic!("{q}: {e}"));
        let shown = arrow::util::display::array_value_to_string(b.column(0), 0).unwrap();
        assert_eq!(shown, "7", "{q}");
        for (sql, after) in [
            (format!("SELECT (SELECT (x).f1 FROM t.z LIMIT 1) {v}"), None),
            (format!("SELECT (SELECT (x).f1 FROM s.u LIMIT 1) {v}"), None),
            (format!("SELECT (SELECT (x).f1 FROM s.u, t.z LIMIT 1) {v}"), None),
            (format!("PREPARE p AS SELECT (SELECT (x).f1 FROM t.z LIMIT 1) {v}"), None),
            (format!("DECLARE c CURSOR FOR SELECT (SELECT (x).f1 FROM t.z LIMIT 1) {v}"), Some("ROLLBACK")),
        ] {
            if after.is_some() {
                w.execute("BEGIN").unwrap();
            }
            let e = w.execute(&sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
            assert_eq!(
                (e.sqlstate(), e.to_string()),
                (Some("42809"), "record type has not been registered".to_string()),
                "{sql}"
            );
            if let Some(a) = after {
                w.execute(a).unwrap();
            }
        }
    }
    /// An UPDATE or a DELETE reading another snail's table, by its FROM or USING, a subquery of its
    /// WHERE or its SET, a WITH or its RETURNING, refused by name as an INSERT … SELECT is: a
    /// statement across snails reads only the snail it writes, where 18.6, the tables in one
    /// database, takes each (2026-12-13, `tmp/wrong34z/o272.probe`). Nothing is written.
    #[test]
    fn an_update_or_a_delete_reading_another_snail_s_table_is_refused_by_name() {
        let first = tmp("across-write-reads-a.snail");
        let second = tmp("across-write-reads-b.snail");
        for (path, ddl) in [
            (&first, "CREATE SCHEMA s; CREATE TABLE s.u (id integer PRIMARY KEY, w text, n integer);"),
            (&second, "CREATE SCHEMA t; CREATE TABLE t.z (k integer PRIMARY KEY, y integer)"),
        ] {
            write(path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
        }
        let mut w = Snails::open_writing(&[first.as_path(), second.as_path()]).unwrap();
        for st in ["INSERT INTO s.u VALUES (1, 'q', 1), (2, 'r', 2), (3, 's', 3)", "INSERT INTO t.z VALUES (1, 4)"] {
            w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
        }
        let refused = |table: &str, path: &PathBuf, what: &str| {
            format!(
                "a statement across snails reads only the snail it writes: {table} lies in {}, and \
                 {what} reads another snail's table",
                path.display()
            )
        };
        for (sql, words) in [
            ("INSERT INTO t.z SELECT id + 5, 1 FROM s.u", refused("t.z", &second, "its SELECT")),
            ("UPDATE t.z SET y = 2 FROM s.u WHERE k = 1 AND id = 1", refused("t.z", &second, "it")),
            ("UPDATE t.z SET y = s.u.n FROM s.u WHERE s.u.id = t.z.k", refused("t.z", &second, "it")),
            ("UPDATE t.z SET y = (SELECT max(id) FROM s.u)", refused("t.z", &second, "it")),
            ("UPDATE t.z SET y = 2 WHERE EXISTS (SELECT 1 FROM s.u)", refused("t.z", &second, "it")),
            ("UPDATE t.z SET y = 3 FROM (SELECT id FROM s.u) q WHERE q.id = k", refused("t.z", &second, "it")),
            ("UPDATE t.z SET y = 2 WHERE k = 1 RETURNING (SELECT count(*) FROM s.u)", refused("t.z", &second, "it")),
            ("DELETE FROM t.z WHERE k IN (SELECT id FROM s.u)", refused("t.z", &second, "it")),
            ("DELETE FROM t.z USING s.u WHERE k = id", refused("t.z", &second, "it")),
            ("DELETE FROM t.z WHERE k = 1 RETURNING (SELECT max(id) FROM s.u)", refused("t.z", &second, "it")),
            ("WITH q AS (SELECT id FROM s.u) DELETE FROM t.z WHERE k IN (SELECT id FROM q)", refused("t.z", &second, "it")),
            ("UPDATE s.u SET n = 5 FROM t.z WHERE id = k", refused("s.u", &first, "it")),
            ("DELETE FROM s.u WHERE id IN (SELECT k FROM t.z)", refused("s.u", &first, "it")),
        ] {
            let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
            assert_eq!(e.to_string(), words, "{sql}");
        }
        let (b, _) = w.ask("SELECT k, y FROM t.z").unwrap();
        let shown = |c: usize| arrow::util::display::array_value_to_string(b.column(c), 0).unwrap();
        assert_eq!((b.num_rows(), shown(0), shown(1)), (1, "1".to_string(), "4".to_string()));
        let (b, _) = w.ask("SELECT sum(n) FROM s.u").unwrap();
        assert_eq!(arrow::util::display::array_value_to_string(b.column(0), 0).unwrap(), "6");
        w.execute("UPDATE t.z SET y = 2 WHERE k = 1").unwrap();
        w.execute("DELETE FROM s.u WHERE id = 3").unwrap();
    }
    /// The snails of schemas `x` and `s` of the tests of one snail's objects naming another's: `x.t`
    /// holding two rows, `x.dbl`, and `s.a` holding three; written at 18, opened together to write.
    fn schemas_x_and_s(name: &str) -> (Vec<PathBuf>, Snails) {
        let paths = weather::released_apart(
            name,
            &[
                "CREATE SCHEMA x; CREATE TABLE x.t (id int PRIMARY KEY, n int);
                 CREATE FUNCTION x.dbl(i int) RETURNS int LANGUAGE sql IMMUTABLE RETURN i * 2;",
                "CREATE SCHEMA s; CREATE TABLE s.a (id int PRIMARY KEY, t_id int);",
            ],
            18,
        );
        let mut w = Snails::open_writing(&[paths[0].as_path(), paths[1].as_path()]).unwrap();
        for st in [
            "INSERT INTO x.t VALUES (1, 10), (2, 20)",
            "INSERT INTO s.a VALUES (1, 1), (2, 2), (3, 2)",
        ] {
            w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
        }
        (paths, w)
    }

    /// An answer's rows, each value as PostgreSQL's output function writes it, NULL empty, `|`
    /// between them.
    fn asked_rows(w: &mut impl weather::Session, q: &str) -> Vec<String> {
        let (b, _) = w.asked(q).unwrap_or_else(|e| panic!("{q}: {e}"));
        w.text_of(&b)
            .unwrap()
            .into_iter()
            .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
            .collect()
    }

    /// A foreign key on another snail's table, made in a round holding both, is answered by the
    /// catalog across them as one database holding both schemas answers it: its row, its
    /// dependencies, its triggers and information_schema's views; its parent's TRUNCATE refused,
    /// or taking it with CASCADE; a DROP it depends on refused, and by name with CASCADE; on its
    /// own snail alone, its row refused by name. Each answer PostgreSQL 18.6's over the same
    /// schemas (2026-11-21).
    #[test]
    fn a_foreign_key_across_snails_is_answered_by_the_catalog_across_them() {
        let (paths, mut w) = schemas_x_and_s("across-crossing-key");
        for st in [
            "CREATE TABLE s.c (id int PRIMARY KEY, p int REFERENCES x.t (id))",
            "INSERT INTO s.c VALUES (1, 1)",
        ] {
            w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
        }
        let key = "(SELECT oid FROM pg_constraint WHERE conname = 'c_p_fkey')";
        for (q, want) in [
            (
                "SELECT conname::text, contype::text, conrelid::regclass::text, \
                 confrelid::regclass::text, conkey::text, confkey::text, conindid::regclass::text, \
                 confupdtype::text, confdeltype::text, confmatchtype::text, condeferrable::text, \
                 convalidated::text, connamespace::regnamespace::text FROM pg_constraint \
                 WHERE contype = 'f' AND conrelid = 's.c'::regclass"
                    .to_string(),
                vec!["c_p_fkey|f|s.c|x.t|{2}|{1}|x.t_pkey|a|a|s|false|true|s"],
            ),
            (
                format!("SELECT pg_get_constraintdef({key}), pg_get_constraintdef({key}, true)"),
                vec!["FOREIGN KEY (p) REFERENCES x.t(id)|FOREIGN KEY (p) REFERENCES x.t(id)"],
            ),
            (
                format!(
                    "SELECT classid::regclass::text, refclassid::regclass::text, \
                     refobjid::regclass::text, refobjsubid::text, deptype::text FROM pg_depend \
                     WHERE objid = {key} ORDER BY 1, 2, 3, 4"
                ),
                vec![
                    "pg_constraint|pg_class|s.c|2|a",
                    "pg_constraint|pg_class|x.t|1|n",
                    "pg_constraint|pg_class|x.t_pkey|0|n",
                ],
            ),
            (
                format!(
                    "SELECT tgrelid::regclass::text, tgconstrrelid::regclass::text, \
                     tgfoid::regproc::text, tgtype::text FROM pg_trigger WHERE tgconstraint = {key} \
                     ORDER BY oid"
                ),
                vec![
                    "x.t|s.c|\"RI_FKey_noaction_del\"|9",
                    "x.t|s.c|\"RI_FKey_noaction_upd\"|17",
                    "s.c|x.t|\"RI_FKey_check_ins\"|5",
                    "s.c|x.t|\"RI_FKey_check_upd\"|17",
                ],
            ),
            (
                "SELECT relname::text, relhastriggers::text FROM pg_class \
                 WHERE oid IN ('x.t'::regclass, 's.c'::regclass) ORDER BY 1"
                    .to_string(),
                vec!["c|true", "t|true"],
            ),
            (
                "SELECT constraint_schema::text, constraint_name::text, \
                 unique_constraint_schema::text, unique_constraint_name::text, match_option::text, \
                 update_rule::text, delete_rule::text FROM information_schema.referential_constraints"
                    .to_string(),
                vec!["s|c_p_fkey|x|t_pkey|NONE|NO ACTION|NO ACTION"],
            ),
            (
                "SELECT constraint_name::text, table_name::text, column_name::text, \
                 position_in_unique_constraint::text FROM information_schema.key_column_usage \
                 WHERE table_schema IN ('s', 'x') ORDER BY 1"
                    .to_string(),
                vec!["a_pkey|a|id|", "c_p_fkey|c|p|1", "c_pkey|c|id|", "t_pkey|t|id|"],
            ),
            (
                "SELECT table_schema::text, table_name::text, constraint_name::text \
                 FROM information_schema.constraint_table_usage \
                 WHERE constraint_schema IN ('s', 'x') ORDER BY 3"
                    .to_string(),
                vec!["s|a|a_pkey", "x|t|c_p_fkey", "s|c|c_pkey", "x|t|t_pkey"],
            ),
        ] {
            assert_eq!(asked_rows(&mut w, &q), want, "{q}");
        }
        w.execute("SET search_path = s, x").unwrap();
        assert_eq!(
            asked_rows(&mut w, &format!("SELECT pg_get_constraintdef({key})")),
            ["FOREIGN KEY (p) REFERENCES t(id)"]
        );
        w.execute("RESET search_path").unwrap();
        // Checked across them, in 18.6's words.
        let refused = |w: &mut Snails, st: &str| w.execute(st).err().unwrap_or_else(|| panic!("{st}")).to_string();
        assert_eq!(
            refused(&mut w, "INSERT INTO s.c VALUES (2, 9)"),
            "insert or update on table \"c\" violates foreign key constraint \"c_p_fkey\"\nDETAIL:  Key \
             (p)=(9) is not present in table \"t\"."
        );
        // TRUNCATE of the parent alone refused; with CASCADE, or beside its child, both emptied.
        assert_eq!(
            refused(&mut w, "TRUNCATE x.t"),
            "cannot truncate a table referenced in a foreign key constraint\nDETAIL:  Table \"c\" \
             references \"t\".\nHINT:  Truncate table \"c\" at the same time, or use TRUNCATE ... \
             CASCADE."
        );
        assert_eq!(
            w.execute("TRUNCATE x.t CASCADE").unwrap().notices,
            ["NOTICE:  truncate cascades to table \"c\""]
        );
        assert_eq!(
            asked_rows(&mut w, "SELECT (SELECT count(*) FROM x.t) AS t, (SELECT count(*) FROM s.c) AS c"),
            ["0|0"]
        );
        for st in [
            "INSERT INTO x.t VALUES (1, 10), (2, 20)",
            "INSERT INTO s.c VALUES (1, 1)",
            "TRUNCATE s.c, x.t",
            "INSERT INTO x.t VALUES (1, 10), (2, 20)",
            "INSERT INTO s.c VALUES (1, 1)",
            "TRUNCATE s.c",
            "INSERT INTO s.c VALUES (1, 1)",
        ] {
            w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
        }
        // A DROP the key depends on refused as 18.6 refuses it; with CASCADE, by name.
        let hint = "\nHINT:  Use DROP ... CASCADE to drop the dependent objects too.";
        assert_eq!(
            refused(&mut w, "DROP TABLE x.t"),
            format!(
                "cannot drop table x.t because other objects depend on it\nDETAIL:  constraint c_p_fkey on \
                 table s.c depends on table x.t{hint}"
            )
        );
        assert_eq!(
            refused(&mut w, "ALTER TABLE x.t DROP COLUMN id"),
            format!(
                "cannot drop column id of table x.t because other objects depend on it\nDETAIL:  constraint \
                 c_p_fkey on table s.c depends on column id of table x.t{hint}"
            )
        );
        assert!(refused(&mut w, "DROP TABLE x.t CASCADE")
            .starts_with("DROP … CASCADE is refused: it would drop constraint c_p_fkey on table s.c"));
        assert_eq!(asked_rows(&mut w, "SELECT count(*) FROM x.t"), ["2"]);
        // A DROP on the snail of the later range takes what it names, by its file's OIDs.
        w.execute("CREATE TABLE x.spare (id int PRIMARY KEY)").unwrap();
        w.execute("DROP TABLE x.spare").unwrap();
        assert_eq!(
            asked_rows(&mut w, "SELECT count(*) FROM pg_class WHERE relname LIKE 'spare%'"),
            ["0"]
        );
        drop(w);
        // The key's snail alone: its row refused by name, a write to its table refused by name.
        let mut alone = Snail::open_writing(&paths[1]).unwrap();
        let e = alone
            .ask("SELECT conname FROM pg_constraint WHERE conrelid = 's.c'::regclass", None)
            .unwrap_err()
            .to_string();
        assert!(
            e.starts_with("the foreign key c_p_fkey on table s.c is not read: it references x.t"),
            "{e}"
        );
        assert_eq!(asked_rows(&mut alone, "SELECT id, p FROM s.c"), ["1|1"]);
        let e = alone.execute("INSERT INTO s.c VALUES (3, 2)").unwrap_err().to_string();
        assert!(e.starts_with("a write to s.c is refused: its foreign key c_p_fkey"), "{e}");
    }

    /// A search path set in a session across snails holds on every snail: a question one snail
    /// reads, a write and a CREATE find each name along it, as kept and put back as PostgreSQL's.
    /// Each answer PostgreSQL 18.6's over the same schemas (2026-11-21).
    #[test]
    fn a_search_path_set_holds_on_every_snail_of_the_session() {
        let (_, mut w) = schemas_x_and_s("across-path");
        for (st, want) in [
            ("SET search_path = x, s", vec![]),
            ("SHOW search_path", vec!["x, s"]),
            ("SELECT count(*) FROM t", vec!["2"]),
            ("SELECT count(*) FROM a", vec!["3"]),
            ("SELECT a.id, t.n FROM a JOIN t ON t.id = a.t_id ORDER BY a.id", vec!["1|10", "2|20", "3|20"]),
            ("CREATE TABLE made (id int)", vec![]),
            ("SELECT relnamespace::regnamespace::text FROM pg_class WHERE relname = 'made'", vec!["x"]),
            ("INSERT INTO t VALUES (3, 30)", vec![]),
            ("UPDATE a SET t_id = 3 WHERE id = 3", vec![]),
            ("SELECT a.id, t.n FROM a JOIN t ON t.id = a.t_id ORDER BY a.id", vec!["1|10", "2|20", "3|30"]),
            ("SET search_path = nosuch, s, x", vec![]),
            ("SELECT count(*) FROM t", vec!["3"]),
            ("CREATE TABLE made2 (id int)", vec![]),
            ("SELECT relnamespace::regnamespace::text FROM pg_class WHERE relname = 'made2'", vec!["s"]),
            ("SELECT current_schemas(false)::text", vec!["{s,x}"]),
            ("RESET search_path", vec![]),
            ("BEGIN", vec![]),
            ("SET LOCAL search_path = x", vec![]),
            ("SELECT count(*) FROM t", vec!["3"]),
            ("ROLLBACK", vec![]),
            ("SHOW search_path", vec!["\"$user\", public"]),
            ("SELECT set_config('search_path', 's', false)", vec!["s"]),
            ("SELECT count(*) FROM a", vec!["3"]),
            ("SHOW search_path", vec!["s"]),
        ] {
            let done = w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
            let got: Vec<String> = match done.answer {
                Some(b) => w
                    .text_of(&b)
                    .unwrap()
                    .into_iter()
                    .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
                    .collect(),
                None => Vec::new(),
            };
            assert_eq!(got, want, "{st}");
        }
        w.execute("SET search_path = nosuch").unwrap();
        for (st, words) in [
            ("CREATE TABLE made3 (id int)", "no schema has been selected to create in"),
            ("SELECT count(*) FROM t", "relation \"t\" does not exist"),
        ] {
            assert_eq!(w.execute(st).unwrap_err().to_string(), words, "{st}");
        }
    }

    /// A view and a function's body reading another snail's relations or calling its function,
    /// made in a round holding both, are answered across them; a body reading them refused by name
    /// where its snail is read alone; a DROP of what they depend on refused as 18.6 refuses it,
    /// and by name with CASCADE. Each answer PostgreSQL 18.6's over the same schemas (2026-11-21).
    #[test]
    fn a_view_or_a_body_naming_another_snails_objects_is_answered_across_and_holds_off_its_drop() {
        let (paths, mut w) = schemas_x_and_s("across-bodies");
        for st in [
            "CREATE VIEW s.v AS SELECT a.id, t.n, x.dbl(t.n) AS d FROM s.a a JOIN x.t t ON t.id = a.t_id",
            "CREATE FUNCTION s.cq() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM x.t'",
            "CREATE FUNCTION s.cr() RETURNS bigint LANGUAGE sql RETURN (SELECT count(*) FROM x.t)",
            "CREATE FUNCTION s.cb() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT sum(n) FROM x.t; END",
            "CREATE FUNCTION s.cd(i int) RETURNS int LANGUAGE sql RETURN x.dbl(i) + 1",
            "CREATE TABLE s.c (id int PRIMARY KEY, p int REFERENCES x.t (id))",
        ] {
            w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
        }
        for (q, want) in [
            ("SELECT s.cq(), s.cr(), s.cb(), s.cd(5)", vec!["2|2|30|11"]),
            ("SELECT a.id, s.cr() FROM s.a a ORDER BY a.id", vec!["1|2", "2|2", "3|2"]),
            ("SELECT * FROM s.v ORDER BY id", vec!["1|10|20", "2|20|40", "3|20|40"]),
        ] {
            assert_eq!(asked_rows(&mut w, q), want, "{q}");
        }
        let hint = "\nHINT:  Use DROP ... CASCADE to drop the dependent objects too.";
        for (st, why) in [
            (
                "DROP TABLE x.t",
                format!(
                    "cannot drop table x.t because other objects depend on it\nDETAIL:  view s.v depends on \
                     table x.t\nfunction s.cr() depends on table x.t\nfunction s.cb() depends on \
                     table x.t\nconstraint c_p_fkey on table s.c depends on table x.t{hint}"
                ),
            ),
            (
                "DROP FUNCTION x.dbl(int)",
                format!(
                    "cannot drop function x.dbl(integer) because other objects depend on it\nDETAIL:  view \
                     s.v depends on function x.dbl(integer)\nfunction s.cd(integer) depends on \
                     function x.dbl(integer){hint}"
                ),
            ),
        ] {
            assert_eq!(w.execute(st).unwrap_err().to_string(), why, "{st}");
        }
        let e = w.execute("DROP FUNCTION x.dbl(int) CASCADE").unwrap_err().to_string();
        assert!(e.starts_with("DROP … CASCADE is refused: it would drop"), "{e}");
        assert_eq!(asked_rows(&mut w, "SELECT s.cd(1)"), ["3"]);
        drop(w);
        // The snail of `s` alone: the view, and the bodies reading `x`'s, refused by name.
        let mut alone = Snail::open(&paths[1]).unwrap();
        for (q, object) in [
            ("SELECT * FROM s.v", "s.v"),
            ("SELECT s.cr()", "s.cr"),
            ("SELECT s.cb()", "s.cb"),
            ("SELECT s.cd(1)", "s.cd"),
        ] {
            let e = alone.ask(q, None).unwrap_err().to_string();
            assert!(
                e.starts_with(&format!("{object}: it names what another snail holds")),
                "{q}: {e}"
            );
        }
        // A quoted body is read under its caller's path where it is called, as 18.6 reads it.
        let e = alone.ask("SELECT s.cq()", None).unwrap_err().to_string();
        assert_eq!(
            e,
            "relation \"x.t\" does not exist\nLINE 1: SELECT count(*) FROM x.t\n                             ^\nQUERY:  SELECT count(*) FROM x.t\n\
             CONTEXT:  SQL function \"cq\" during inlining"
        );
    }

    /// A body writing another snail's relation, called in a round holding both, runs its
    /// statements across them, each snail it writes taking its own writer; where its snail is
    /// read alone, a body in SQL's own words is refused by name (one whose statement before the
    /// last writes the other's), and a quoted one is read under the caller's path, as 18.6 reads
    /// it. Each answer PostgreSQL 18.6's over the same schemas (2026-12-03, `tmp/wrong30b/xw.probe`).
    #[test]
    fn a_body_writing_another_snails_relation_is_called_only_across_them() {
        let (paths, mut w) = schemas_x_and_s("across-writing");
        for st in [
            "CREATE FUNCTION s.xw(i int) RETURNS bigint LANGUAGE sql AS 'INSERT INTO x.t VALUES (i, i); SELECT count(*) FROM x.t'",
            "CREATE FUNCTION s.xa(i int) RETURNS bigint LANGUAGE sql BEGIN ATOMIC INSERT INTO x.t VALUES (i, i); SELECT count(*) FROM s.a; END",
        ] {
            w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
        }
        let answered = |w: &mut Snails, q: &str| -> Vec<String> {
            let done = w.execute(q).unwrap_or_else(|e| panic!("{q}: {e}"));
            w.text_of(&done.answer.expect("an answer"))
                .unwrap()
                .into_iter()
                .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
                .collect()
        };
        assert_eq!(answered(&mut w, "SELECT s.xw(5)"), ["3"]);
        assert_eq!(
            answered(&mut w, "SELECT a.id, s.xw(a.id + 10) FROM s.a a ORDER BY a.id"),
            ["1|4", "2|5", "3|6"]
        );
        assert_eq!(asked_rows(&mut w, "SELECT count(*) FROM x.t"), ["6"]);
        w.execute("BEGIN").unwrap();
        assert_eq!(answered(&mut w, "SELECT s.xw(30)"), ["7"]);
        w.execute("ROLLBACK").unwrap();
        assert_eq!(asked_rows(&mut w, "SELECT count(*) FROM x.t"), ["6"]);
        assert_eq!(w.execute("SELECT s.xw(1)").unwrap_err().sqlstate(), Some("23505"));
        assert_eq!(asked_rows(&mut w, "SELECT count(*) FROM x.t"), ["6"]);
        assert_eq!(answered(&mut w, "SELECT s.xa(40)"), ["3"]);
        assert_eq!(asked_rows(&mut w, "SELECT count(*) FROM x.t"), ["7"]);
        drop(w);
        let mut alone = Snail::open_writing(&paths[1]).unwrap();
        let e = alone.execute("SELECT s.xa(41)").unwrap_err().to_string();
        assert!(e.starts_with("s.xa: it names what another snail holds"), "{e}");
        // As 18.6 refused it (2026-12-13, `line7/tmp/p35j/xw.sql`).
        assert_eq!(
            alone.execute("SELECT s.xw(41)").unwrap_err().to_string(),
            "relation \"x.t\" does not exist\nLINE 1: INSERT INTO x.t VALUES (i, i); SELECT count(*) FROM x.t\n\
             \x20                   ^\nQUERY:  INSERT INTO x.t VALUES (i, i); SELECT count(*) FROM x.t\n\
             CONTEXT:  SQL function \"xw\" statement 1"
        );
    }

    /// A transaction across the snails reads one clock, its start: a literal's `now` written into
    /// the second snail is now() as a round across them reads it, and each statement's own clock
    /// is past it.
    #[test]
    fn a_transaction_across_snails_reads_one_clock() {
        let s = sample(2_000);
        let split = split("together-clock", &s);
        let (network, station) = busiest(&s);
        let mut w = Snails::open_writing(&paths(&split)).unwrap();
        w.execute("BEGIN").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        w.execute(&format!(
            "INSERT INTO weather.readings (reading_id, network_id, station_no, feed, observed_at, checked_at) \
             VALUES (9000001, {network}, {station}, 'AWS Main', 'now', NULL)"
        ))
        .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert_eq!(
            count_of(
                &mut w,
                "SELECT count(*) FROM weather.readings r WHERE r.observed_at = now()"
            ),
            1
        );
        assert_eq!(
            count_of(
                &mut w,
                "SELECT count(*) FROM sites.stations s WHERE now() < statement_timestamp()"
            ),
            count_of(&mut w, ALL_STATIONS)
        );
        w.execute("ROLLBACK").unwrap();
    }

    /// Snails opened apart, a commit on each landing between their opens: the moment reads every
    /// root again, finds the first changed, and takes both afresh, so the pair read is one a moment
    /// held.
    #[test]
    fn snails_opened_apart_take_their_roots_at_one_moment() {
        use warren_snail::read::{answer_together, at_one_moment};
        let s = sample(5_000);
        let split = split("together-moment", &s);
        let (network, station) = busiest(&s);
        let q = joined(network, station);
        let stations = fresh(&split.stations);
        let first = stations.generation();
        Snail::open_writing(&split.stations)
            .unwrap()
            .execute(&format!(
                "DELETE FROM sites.stations WHERE network_id = {network} AND station_no = {station}"
            ))
            .unwrap();
        Snail::open_writing(&split.readings)
            .unwrap()
            .execute(&reading(9_000_001, network, station))
            .unwrap();
        let mut apart = [stations, fresh(&split.readings)];
        let pages = at_one_moment(&mut apart).unwrap();
        assert_eq!(apart[0].generation(), first + 1);
        // Each root read again, then afresh and again; the stations' catalog once more.
        assert!(pages[0] > 6 && pages[1] == 6, "{pages:?}");
        let (batch, _) = answer_together(&[&apart[0], &apart[1]], &q).unwrap();
        assert_eq!(one(&batch), 0, "a pair of roots no moment held");
    }

    /// A crash after the deciding root of a transaction across the two: snails opened apart and
    /// taken at one moment read the root it carries for the readings, as a round across them does.
    #[test]
    fn snails_opened_apart_read_the_root_a_decision_among_them_carries() {
        use warren_snail::read::{answer_together, at_one_moment};
        let s = sample(5_000);
        let split = split("together-decided", &s);
        let r0 = alone_count(&split.readings, ALL_READINGS);
        {
            let mut w = Snails::open_writing(&paths(&split)).unwrap();
            w.execute("BEGIN").unwrap();
            w.execute(&station(9600, 1)).unwrap();
            w.execute(&reading(9_000_011, 9600, 1)).unwrap();
            w.stop_at(Some(StopAcross::AfterDecision));
            assert!(w.execute("COMMIT").is_err());
        }
        assert_eq!(alone_count(&split.readings, ALL_READINGS), r0);
        let mut apart = [fresh(&split.stations), fresh(&split.readings)];
        at_one_moment(&mut apart).unwrap();
        let refs = [&apart[0], &apart[1]];
        assert_eq!(one(&answer_together(&refs, &joined(9600, 1)).unwrap().0), 1);
        assert_eq!(
            one(&answer_together(&refs, ALL_READINGS).unwrap().0),
            r0 + 1
        );
    }

    #[test]
    fn a_round_takes_the_roots_where_none_changed_between_its_two_readings() {
        let s = sample(5_000);
        let split = split("across-moment", &s);
        let (network, station) = busiest(&s);
        let q = joined(network, station);
        let mut across = together(&split);
        let before = count_of(&mut across, &q);
        assert!(before > 0);
        // Between the first pass's two roots, the station is deleted, then a reading of it is
        // written: two commits in turn, each a transaction of its own. No moment holds the station
        // beside the new reading.
        let (a, b) = (split.stations.clone(), split.readings.clone());
        across.between_roots(Some(Box::new(move || {
            Snail::open_writing(&a)
                .unwrap()
                .execute(&format!(
                    "DELETE FROM sites.stations WHERE network_id = {network} AND station_no = {station}"
                ))
                .unwrap();
            Snail::open_writing(&b)
                .unwrap()
                .execute(&reading(9_000_001, network, station))
                .unwrap();
        })));
        let (batch, round) = across.ask(&q).unwrap();
        assert_eq!(one(&batch), 0, "a pair of roots no moment held: {round:?}");
        // The first pass found a root changed, so the round read both again: four pages a snail
        // twice, and each catalog once on its new generation.
        assert_eq!(round.pages_at_start, 18, "{round:?}");
        let (_, round) = across.ask(&q).unwrap();
        assert_eq!(round.pages_at_start, 8);
    }

    #[test]
    fn a_transaction_across_two_snails_commits_both_one_root_deciding() {
        let s = sample(5_000);
        let split = split("across-commit", &s);
        let mut w = Snails::open_writing(&paths(&split)).unwrap();
        let (n0, r0) = (
            alone_count(&split.stations, ALL_STATIONS),
            alone_count(&split.readings, ALL_READINGS),
        );
        let g0 = w.generations();
        w.execute("BEGIN").unwrap();
        w.execute(&station(9500, 1)).unwrap();
        w.execute(&reading(9_000_001, 9500, 1)).unwrap();
        w.execute(&reading(9_000_002, 9500, 1)).unwrap();
        // The transaction reads its own rows across both; nothing is committed meanwhile.
        assert_eq!(count_of(&mut w, &joined(9500, 1)), 2);
        assert_eq!(alone_count(&split.readings, ALL_READINGS), r0);
        let d = w.execute("COMMIT").unwrap();
        assert_eq!(d.statement, "COMMIT");
        assert_eq!(w.generations(), [g0[0] + 1, g0[1] + 1]);
        // The stations' root, first written, decided it, naming the readings' new root.
        let decided = Snail::open(&split.stations).unwrap().decided().to_vec();
        assert_eq!(decided.len(), 1);
        assert_eq!(decided[0].at, g0[0] + 1);
        assert_eq!(
            decided[0]
                .roots
                .iter()
                .map(|r| (r.holds.as_str(), r.turn))
                .collect::<Vec<_>>(),
            [("weather.readings", g0[1] + 1)]
        );
        assert!(Snail::open(&split.readings).unwrap().decided().is_empty());
        assert_eq!(
            (
                alone_count(&split.stations, ALL_STATIONS),
                alone_count(&split.readings, ALL_READINGS)
            ),
            (n0 + 1, r0 + 2)
        );
        assert_eq!(count_of(&mut together(&split), &joined(9500, 1)), 2);
        for p in paths(&split) {
            Snail::open(p).unwrap().census().unwrap();
        }
        // Rolled back, neither changes; a statement that fails fails the transaction on both.
        w.execute("BEGIN").unwrap();
        w.execute(&station(9500, 2)).unwrap();
        w.execute(&reading(9_000_003, 9500, 2)).unwrap();
        w.execute("ROLLBACK").unwrap();
        w.execute("BEGIN").unwrap();
        w.execute(&station(9500, 3)).unwrap();
        let e = w
            .execute(&reading(9_000_001, 9500, 3))
            .unwrap_err()
            .to_string();
        assert!(e.contains("unique"), "{e}");
        let e = w.execute(&station(9500, 4)).unwrap_err().to_string();
        assert!(e.contains("current transaction is aborted"), "{e}");
        assert_eq!(w.execute("COMMIT").unwrap().statement, "ROLLBACK");
        assert_eq!(
            (
                alone_count(&split.stations, ALL_STATIONS),
                alone_count(&split.readings, ALL_READINGS)
            ),
            (n0 + 1, r0 + 2)
        );
        // A transaction that writes one snail commits there alone.
        w.execute("BEGIN").unwrap();
        w.execute(&reading(9_000_004, 9500, 1)).unwrap();
        w.execute("COMMIT").unwrap();
        assert_eq!(w.generations(), [g0[0] + 1, g0[1] + 2]);
        // The next transaction across them that the stations decide drops the decision before it,
        // every root of which is written.
        w.execute("BEGIN").unwrap();
        w.execute(&station(9500, 5)).unwrap();
        w.execute(&reading(9_000_005, 9500, 5)).unwrap();
        w.execute("COMMIT").unwrap();
        let decided = Snail::open(&split.stations).unwrap().decided().to_vec();
        assert_eq!(
            decided.iter().map(|d| d.at).collect::<Vec<_>>(),
            [g0[0] + 2]
        );
        assert_eq!(count_of(&mut together(&split), &joined(9500, 5)), 1);
        // Decided by the readings, first written, the stations' own decision, its roots written,
        // is dropped by the root the transaction writes there.
        w.execute("BEGIN").unwrap();
        w.execute(&reading(9_000_006, 9500, 6)).unwrap();
        w.execute(&station(9500, 6)).unwrap();
        w.execute("COMMIT").unwrap();
        assert!(Snail::open(&split.stations).unwrap().decided().is_empty());
        assert_eq!(Snail::open(&split.readings).unwrap().decided().len(), 1);
        // A statement reads only the snail it writes.
        let e = w
            .execute(
                "INSERT INTO weather.readings (reading_id, network_id, station_no, feed, observed_at, checked_at) \
                 SELECT 9000007, s.network_id, s.station_no, 'AWS Main', '2022-06-15 10:00:00+00', NULL \
                 FROM sites.stations s WHERE s.network_id = 9500 AND s.station_no = 6",
            )
            .unwrap_err()
            .to_string();
        assert!(e.contains("reads only the snail it writes"), "{e}");
        // The pages that carried the decisions dropped are freed: every page is named once, or free.
        for p in paths(&split) {
            Snail::open(p).unwrap().census().unwrap();
        }
    }

    #[test]
    fn a_crash_after_the_deciding_root_leaves_each_snail_whole_and_the_round_across_them_all() {
        let s = sample(5_000);
        let split = split("across-crash-after", &s);
        let (n0, r0) = (
            alone_count(&split.stations, ALL_STATIONS),
            alone_count(&split.readings, ALL_READINGS),
        );
        {
            let mut w = Snails::open_writing(&paths(&split)).unwrap();
            w.execute("BEGIN").unwrap();
            w.execute(&station(9600, 1)).unwrap();
            w.execute(&reading(9_000_011, 9600, 1)).unwrap();
            w.stop_at(Some(StopAcross::AfterDecision));
            let e = w.execute("COMMIT").unwrap_err().to_string();
            assert!(e.contains("stopped after the deciding root"), "{e}");
        }
        // Each snail read alone is a whole generation: the stations' holds the transaction's
        // station, its reading on the null side of the join; the readings' does not hold it yet.
        assert_eq!(alone_count(&split.stations, ALL_STATIONS), n0 + 1);
        assert_eq!(alone_count(&split.readings, ALL_READINGS), r0);
        for p in paths(&split) {
            Snail::open(p).unwrap().census().unwrap();
        }
        // Read alone, the stations' root marks its newest rows as a transaction's whose root in the
        // readings is not yet taken there, which tells its station from one no reading names.
        let readings_at = Snail::open(&split.readings).unwrap().generation();
        let decided = Snail::open(&split.stations).unwrap().decided().to_vec();
        assert_eq!(
            decided
                .iter()
                .flat_map(|d| d.roots.iter().map(|r| r.turn))
                .collect::<Vec<_>>(),
            [readings_at + 1]
        );
        // The round across them reads the readings' new root, which the deciding root names.
        let mut across = together(&split);
        assert_eq!(count_of(&mut across, &joined(9600, 1)), 1);
        assert_eq!(count_of(&mut across, ALL_READINGS), r0 + 1);
        // A writer of the readings alone takes no commit; one of the stations alone does, and
        // carries the decision.
        let e = Snail::open_writing(&split.readings)
            .unwrap()
            .execute(&reading(9_000_012, 9600, 1))
            .unwrap_err()
            .to_string();
        assert!(e.contains("open the two together"), "{e}");
        Snail::open_writing(&split.stations)
            .unwrap()
            .execute(&station(9600, 2))
            .unwrap();
        assert_eq!(count_of(&mut together(&split), &joined(9600, 1)), 1);
        // Opened together to write, the readings' root is written.
        drop(Snails::open_writing(&paths(&split)).unwrap());
        assert_eq!(alone_count(&split.readings, ALL_READINGS), r0 + 1);
        Snail::open_writing(&split.readings)
            .unwrap()
            .execute(&reading(9_000_012, 9600, 1))
            .unwrap();
        assert_eq!(count_of(&mut together(&split), &joined(9600, 1)), 2);
        for p in paths(&split) {
            Snail::open(p).unwrap().census().unwrap();
        }
    }

    #[test]
    fn a_root_torn_after_the_deciding_root_leaves_its_pending_copy_and_a_writer_alone_all() {
        let s = sample(5_000);
        let split = split("across-torn", &s);
        let (n0, r0) = (
            alone_count(&split.stations, ALL_STATIONS),
            alone_count(&split.readings, ALL_READINGS),
        );
        {
            let mut w = Snails::open_writing(&paths(&split)).unwrap();
            // A first transaction lands whole: the readings' root lies over its parent.
            w.execute("BEGIN").unwrap();
            w.execute(&station(9650, 1)).unwrap();
            w.execute(&reading(9_000_030, 9650, 1)).unwrap();
            w.execute("COMMIT").unwrap();
            // The second is decided, and the readings' root torn as it is written over its parent.
            w.execute("BEGIN").unwrap();
            w.execute(&station(9650, 2)).unwrap();
            w.execute(&reading(9_000_031, 9650, 2)).unwrap();
            w.stop_at(Some(StopAcross::HalfFinal));
            let e = w.execute("COMMIT").unwrap_err().to_string();
            assert!(e.contains("stopped halfway through a root"), "{e}");
        }
        // Its pending copy, whole beside the torn one, is its root, so read alone the readings hold
        // the transaction's reading.
        assert_eq!(alone_count(&split.readings, ALL_READINGS), r0 + 2);
        // A writer of it alone writes on from that root, its root into the torn copy, never over
        // the pending copy it begins from: torn again, the root stands.
        let mut alone = Snail::open_writing(&split.readings).unwrap();
        alone.stop_at(Some(warren_snail::file::Stop::HalfRoot));
        alone.execute(&reading(9_000_032, 9650, 2)).unwrap_err();
        drop(alone);
        assert_eq!(alone_count(&split.readings, ALL_READINGS), r0 + 2);
        Snail::open_writing(&split.readings)
            .unwrap()
            .execute(&reading(9_000_032, 9650, 2))
            .unwrap();
        // The round across both: all of each transaction, as PostgreSQL commits them.
        let mut across = together(&split);
        assert_eq!(count_of(&mut across, &joined(9650, 1)), 1);
        assert_eq!(count_of(&mut across, &joined(9650, 2)), 2);
        assert_eq!(count_of(&mut across, ALL_STATIONS), n0 + 2);
        assert_eq!(count_of(&mut across, ALL_READINGS), r0 + 3);
        drop(Snails::open_writing(&paths(&split)).unwrap());
        assert_eq!(count_of(&mut together(&split), &joined(9650, 2)), 2);
        for p in paths(&split) {
            Snail::open(p).unwrap().census().unwrap();
        }
    }

    #[test]
    fn a_crash_before_the_deciding_root_leaves_each_snail_whole_and_the_round_across_them_none() {
        let s = sample(5_000);
        let split = split("across-crash-before", &s);
        let (n0, r0) = (
            alone_count(&split.stations, ALL_STATIONS),
            alone_count(&split.readings, ALL_READINGS),
        );
        {
            let mut w = Snails::open_writing(&paths(&split)).unwrap();
            w.execute("BEGIN").unwrap();
            w.execute(&station(9700, 1)).unwrap();
            w.execute(&reading(9_000_021, 9700, 1)).unwrap();
            w.stop_at(Some(StopAcross::BeforeDecision));
            let e = w.execute("COMMIT").unwrap_err().to_string();
            assert!(e.contains("stopped before the deciding root"), "{e}");
        }
        assert_eq!(alone_count(&split.stations, ALL_STATIONS), n0);
        assert_eq!(alone_count(&split.readings, ALL_READINGS), r0);
        let mut across = together(&split);
        assert_eq!(count_of(&mut across, &joined(9700, 1)), 0);
        assert_eq!(count_of(&mut across, ALL_READINGS), r0);
        let e = Snail::open_writing(&split.readings)
            .unwrap()
            .execute(&reading(9_000_022, 9700, 1))
            .unwrap_err()
            .to_string();
        assert!(e.contains("open the two together"), "{e}");
        // Opened together to write, the pending root no deciding root named is let go.
        drop(Snails::open_writing(&paths(&split)).unwrap());
        Snail::open_writing(&split.readings)
            .unwrap()
            .execute(&reading(9_000_022, 9700, 1))
            .unwrap();
        assert_eq!(alone_count(&split.readings, ALL_READINGS), r0 + 1);
        assert_eq!(count_of(&mut together(&split), &joined(9700, 1)), 0);
        for p in paths(&split) {
            Snail::open(p).unwrap().census().unwrap();
        }
    }

    #[test]
    fn writers_waiting_in_a_ring_across_two_snails_fail_one_with_a_deadlock() {
        use std::sync::mpsc;
        use std::time::Duration;
        let s = sample(5_000);
        let split = split("across-ring", &s);
        let (network, station) = stations_of(&s)[0];
        let b = in_order(&s)[4_000].2;
        let set_station = |name: &str| {
            format!(
                "UPDATE sites.stations SET name = '{name}' WHERE network_id = {network} AND station_no = {station}"
            )
        };
        let set_reading = |feed: &str| {
            format!("UPDATE weather.readings SET feed = '{feed}' WHERE reading_id = {b}")
        };
        // The second writer holds the reading's block.
        let (held_tx, held_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let (out_tx, out_rx) = mpsc::channel();
        let p = paths(&split).map(Path::to_path_buf);
        let (sta, rea) = (set_station("two"), set_reading("two"));
        std::thread::spawn(move || {
            let mut two = Snails::open_writing(&[&p[0], &p[1]]).unwrap();
            two.execute("BEGIN").unwrap();
            two.execute(&rea).unwrap();
            held_tx.send(()).unwrap();
            go_rx.recv().unwrap();
            // It now waits for the station's block, which the first writer holds while it waits
            // for the reading's: the ring closes across the two files.
            let ring = two.execute(&sta).map_err(|e| e.to_string());
            let end = two
                .execute("COMMIT")
                .map(|d| d.statement)
                .map_err(|e| e.to_string());
            out_tx.send((ring, end)).unwrap();
        });
        held_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let (one_tx, one_rx) = mpsc::channel();
        let p = paths(&split).map(Path::to_path_buf);
        let (sta, rea) = (set_station("one"), set_reading("one"));
        std::thread::spawn(move || {
            let mut one_ = Snails::open_writing(&[&p[0], &p[1]]).unwrap();
            let done: Vec<Result<&'static str, String>> =
                ["BEGIN".to_string(), sta, rea, "COMMIT".into()]
                    .iter()
                    .map(|st| {
                        one_.execute(st)
                            .map(|d| d.statement)
                            .map_err(|e| e.to_string())
                    })
                    .collect();
            one_tx.send(done).unwrap();
        });
        std::thread::sleep(Duration::from_millis(400));
        go_tx.send(()).unwrap();
        let (ring, end) = out_rx.recv_timeout(Duration::from_secs(20)).unwrap();
        let e = ring.unwrap_err();
        assert!(e.starts_with("deadlock detected"), "{e}");
        assert_eq!(end, Ok("ROLLBACK"));
        let done = one_rx.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(done.iter().all(Result::is_ok), "{done:?}");
        let mut r = Snail::open(&split.readings).unwrap();
        assert_eq!(feed_of(&mut r, b), "one");
        let (batch, _) = Snail::open(&split.stations)
            .unwrap()
            .ask(
                &format!(
                    "SELECT s.name FROM sites.stations s WHERE s.network_id = {network} AND s.station_no = {station}"
                ),
                None,
            )
            .unwrap();
        assert_eq!(texts(batch.column(0).as_ref())[0].as_deref(), Some("one"));
    }

    /// SET CONSTRAINTS across two snails: each name reaches the snail holding it, found as that
    /// snail's own SET CONSTRAINTS finds it, and one neither holds is refused in PostgreSQL's words.
    #[test]
    fn set_constraints_across_snails_reaches_the_snail_holding_each_name() {
        let one = tmp("constraints-across-one.snail");
        let two = tmp("constraints-across-two.snail");
        let made = |path: &Path, ddl: &str| {
            write(path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
        };
        made(
            &one,
            "CREATE TABLE parent (id integer PRIMARY KEY);
             CREATE TABLE child (id integer PRIMARY KEY, p integer,
                 CONSTRAINT k_fk FOREIGN KEY (p) REFERENCES parent (id) DEFERRABLE);",
        );
        made(
            &two,
            "CREATE SCHEMA s; CREATE TABLE s.parent (id integer PRIMARY KEY);
             CREATE TABLE s.child (id integer PRIMARY KEY, q integer, CONSTRAINT k_check CHECK (id > 0),
                 CONSTRAINT s_fk FOREIGN KEY (q) REFERENCES s.parent (id) DEFERRABLE);",
        );
        let mut w = Snails::open_writing(&[&one, &two]).unwrap();
        for (sql, why) in [
            (
                "SET CONSTRAINTS s_fk IMMEDIATE",
                "constraint \"s_fk\" does not exist",
            ),
            (
                "SET CONSTRAINTS s.nope IMMEDIATE",
                "constraint \"nope\" does not exist",
            ),
            (
                "SET CONSTRAINTS t.k_fk IMMEDIATE",
                "schema \"t\" does not exist",
            ),
            (
                "SET CONSTRAINTS s.k_check DEFERRED",
                "constraint \"k_check\" is not deferrable",
            ),
        ] {
            w.execute("BEGIN").unwrap();
            let e = w
                .execute(sql)
                .err()
                .unwrap_or_else(|| panic!("{sql} was taken"));
            assert_eq!(e.to_string(), why, "{sql}");
            w.execute("ROLLBACK").unwrap();
        }
        w.execute("BEGIN").unwrap();
        w.execute("SET CONSTRAINTS k_fk, s.s_fk DEFERRED").unwrap();
        w.execute("INSERT INTO child (id, p) VALUES (1, 9)")
            .unwrap();
        w.execute("INSERT INTO s.child (id, q) VALUES (1, 8)")
            .unwrap();
        let e = w.execute("SET CONSTRAINTS s.s_fk IMMEDIATE").unwrap_err();
        assert!(e.to_string().contains("Key (q)=(8) is not present"), "{e}");
        w.execute("ROLLBACK").unwrap();
    }

    /// A snail holding `ring<i>.t<i>`, a snail being one schema, keys enough for its order to be cut
    /// into several blocks; and the first key of its first block and of its last.
    fn ring_table(name: &str, i: usize) -> (PathBuf, i64, i64) {
        let path = tmp(&format!("{name}-{i}.snail"));
        let ddl = format!(
            "CREATE SCHEMA ring{i}; CREATE TABLE ring{i}.t{i} (k integer NOT NULL, v integer NOT NULL, PRIMARY KEY (k));"
        );
        let keys: Vec<i64> = (0..4096).collect();
        write(
            &path,
            &Catalog::parse(&ddl).unwrap(),
            &[(
                format!("ring{i}.t{i}"),
                Rows {
                    columns: vec![ints(&keys), ints(&[0; 4096])],
                },
            )],
        )
        .unwrap();
        let blocks = Snail::open(&path).unwrap().blocks().unwrap();
        let last = blocks.iter().map(|b| b.block).max().unwrap();
        assert!(last > 0, "{name}: one block");
        let first = |n: u64| numbers(&blocks.iter().find(|b| b.block == n).unwrap().first)[0];
        (path, first(0), first(last))
    }

    /// The value of a ring table's row.
    fn ring_value(path: &Path, i: usize, k: i64) -> i64 {
        let q = format!("SELECT r.v FROM ring{i}.t{i} r WHERE r.k = {k}");
        one(&Snail::open(path).unwrap().ask(&q, None).unwrap().0)
    }

    /// What a writer's second write and its end came to.
    type Ended = (Result<u64, String>, Result<&'static str, String>);

    /// Writers in a ring, each in a thread of its own: writer i opens the snails `files` names (one
    /// alone, or several together), begins, and writes `holds`. Once every one holds, each but the
    /// last writes `awaits` in turn, the next told to only once the writers waiting in the file
    /// `waits_in` names have grown by it; then the last. What each one's second write and end came
    /// to. A writer that never comes back fails the test.
    fn in_a_ring(writers: Vec<(Vec<PathBuf>, String, String, PathBuf)>) -> Vec<Ended> {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};
        let mut held = Vec::new();
        let mut go = Vec::new();
        let mut ended = Vec::new();
        for (files, holds, awaits, _) in writers.clone() {
            let (held_tx, held_rx) = mpsc::channel();
            let (go_tx, go_rx) = mpsc::channel::<()>();
            let (end_tx, end_rx) = mpsc::channel();
            std::thread::spawn(move || {
                let mut execute: Box<
                    dyn FnMut(&str) -> warren_snail::Result<warren_snail::read::Done>,
                > = if files.len() == 1 {
                    let mut s = Snail::open_writing(&files[0]).unwrap();
                    Box::new(move |q| s.execute(q))
                } else {
                    let refs: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
                    let mut s = Snails::open_writing(&refs).unwrap();
                    Box::new(move |q| s.execute(q))
                };
                execute("BEGIN").unwrap();
                execute(&holds).unwrap();
                held_tx.send(()).unwrap();
                go_rx.recv().unwrap();
                let second = execute(&awaits).map(|d| d.rows).map_err(|e| e.to_string());
                let end = execute("COMMIT")
                    .map(|d| d.statement)
                    .map_err(|e| e.to_string());
                end_tx.send((second, end)).unwrap();
            });
            held.push(held_rx);
            go.push(go_tx);
            ended.push(end_rx);
        }
        for h in &held {
            h.recv_timeout(Duration::from_secs(20)).unwrap();
        }
        let mut waiting: std::collections::BTreeMap<PathBuf, u64> = Default::default();
        let last = writers.len() - 1;
        for (i, (_, _, _, waits_in)) in writers.iter().enumerate().take(last) {
            go[i].send(()).unwrap();
            let want = *waiting
                .entry(waits_in.clone())
                .and_modify(|n| *n += 1)
                .or_insert(1);
            let seen = std::fs::File::open(waits_in).unwrap();
            let since = Instant::now();
            while warren_snail::lock::waiting(&seen).unwrap() < want {
                assert!(
                    since.elapsed() < Duration::from_secs(20),
                    "writer {i} never waited"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        // The walks of those waiting ended before the ring was closed.
        std::thread::sleep(Duration::from_millis(100));
        go[last].send(()).unwrap();
        ended
            .iter()
            .enumerate()
            .map(|(i, e)| {
                e.recv_timeout(Duration::from_secs(20))
                    .unwrap_or_else(|_| panic!("writer {i} still waits"))
            })
            .collect()
    }

    /// The last writer was refused as a deadlock and rolled back; every other wrote a row and
    /// committed.
    fn the_last_refused(ended: &[Ended]) {
        let (last, rest) = ended.split_last().unwrap();
        let e = last.0.as_ref().unwrap_err();
        assert!(e.starts_with("deadlock detected"), "{e}");
        assert_eq!(last.1, Ok("ROLLBACK"));
        for (i, (second, end)) in rest.iter().enumerate() {
            assert_eq!((second, end), (&Ok(1), &Ok("COMMIT")), "writer {i}");
        }
    }

    /// `n` writers each of two of `n` snails, writer i holding a row of table i and waiting for the
    /// same row of table i + 1, which the next holds, the last for table 1's: the last closes the
    /// ring through snails it never opened, and is refused as a deadlock. The others commit in turn
    /// back round the ring, table 1 left as the first wrote it and each other as the writer before
    /// its own.
    fn ring_of_writers_of_two(name: &str, n: usize) {
        let tables: Vec<(PathBuf, i64, i64)> = (1..=n).map(|i| ring_table(name, i)).collect();
        let k = tables[0].1;
        let writers = (1..=n)
            .map(|i| {
                let j = i % n + 1;
                let set = |t: usize| format!("UPDATE ring{t}.t{t} SET v = {i} WHERE k = {k}");
                (
                    vec![tables[i - 1].0.clone(), tables[j - 1].0.clone()],
                    set(i),
                    set(j),
                    tables[j - 1].0.clone(),
                )
            })
            .collect();
        the_last_refused(&in_a_ring(writers));
        for (i, (path, _, _)) in tables.iter().enumerate() {
            let t = i + 1;
            assert_eq!(
                ring_value(path, t, k),
                if t == 1 { 1 } else { t as i64 - 1 },
                "t{t}"
            );
        }
    }

    #[test]
    fn writers_waiting_in_a_ring_through_three_snails_fail_the_one_closing_it_where_it_never_opened_one(
    ) {
        ring_of_writers_of_two("ring-three", 3);
    }

    #[test]
    fn writers_waiting_in_a_ring_through_four_snails_fail_the_one_closing_it_where_it_never_opened_two(
    ) {
        ring_of_writers_of_two("ring-four", 4);
    }

    /// Four writers in a ring through two snails: the first writes only the first and closes the
    /// ring, a writer of the two holding the block of the first it waits for, a writer of the second
    /// alone holding the one that writer waits for there, and a writer of both, waiting for the
    /// first's block, holding the one the second-alone waits for. The first never opened the second
    /// snail, and is refused as a deadlock.
    #[test]
    fn a_writer_of_one_snail_closing_a_ring_through_a_snail_it_never_opened_fails_with_a_deadlock()
    {
        let (a, a0, a1) = ring_table("ring-alone", 1);
        let (b, b0, b1) = ring_table("ring-alone", 2);
        let set = |t: usize, k: i64, v: i64| format!("UPDATE ring{t}.t{t} SET v = {v} WHERE k = {k}");
        let ended = in_a_ring(vec![
            (
                vec![a.clone(), b.clone()],
                set(1, a1, 2),
                set(2, b0, 2),
                b.clone(),
            ),
            (vec![b.clone()], set(2, b0, 3), set(2, b1, 3), b.clone()),
            (
                vec![b.clone(), a.clone()],
                set(2, b1, 4),
                set(1, a0, 4),
                a.clone(),
            ),
            (vec![a.clone()], set(1, a0, 1), set(1, a1, 1), a.clone()),
        ]);
        the_last_refused(&ended);
        assert_eq!(
            [
                ring_value(&a, 1, a0),
                ring_value(&a, 1, a1),
                ring_value(&b, 2, b0),
                ring_value(&b, 2, b1)
            ],
            [4, 2, 2, 3]
        );
    }

    /// A question across two snails calling a body that writes, a call on each of its 100 rows: read
    /// once, each call run on the writers lent to the reading as it reaches it, as one snail runs it.
    /// Each answer PostgreSQL 18.6's over the same schemas (2026-12-13).
    #[test]
    fn a_question_across_snails_calling_a_body_that_writes_is_read_once() {
        let paths = weather::released_apart(
            "across-calling-writes",
            &[
                "CREATE SCHEMA sq; CREATE TABLE sq.t (id int PRIMARY KEY, v int);
                 CREATE TABLE sq.w (id int PRIMARY KEY, v int);",
                "CREATE SCHEMA notes; CREATE TABLE notes.k (id int PRIMARY KEY, note text);",
            ],
            18,
        );
        let mut w = Snails::open_writing(&[paths[0].as_path(), paths[1].as_path()]).unwrap();
        for st in [
            "CREATE FUNCTION sq.sevw(a integer) RETURNS bigint LANGUAGE sql \
             AS 'INSERT INTO sq.w VALUES (a, a); SELECT count(*) FROM sq.w'",
            "INSERT INTO sq.t SELECT g, g FROM generate_series(1, 300) g",
            "INSERT INTO notes.k SELECT g, 'k ' || g FROM generate_series(1, 300, 3) g",
        ] {
            w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
        }
        let q = "SELECT t.id, sq.sevw(t.id + 100000) AS n FROM sq.t t \
                 JOIN notes.k k ON k.id = t.id ORDER BY t.id";
        let d = w.execute(q).unwrap_or_else(|e| panic!("{q}: {e}"));
        let rows: Vec<String> = w
            .text_of(d.answer.as_ref().unwrap())
            .unwrap()
            .into_iter()
            .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
            .collect();
        // 18.6's: each row's call counts the rows the calls before it wrote.
        let want: Vec<String> = (0..100).map(|i| format!("{}|{}", 3 * i + 1, i + 1)).collect();
        assert_eq!(rows, want);
        assert_eq!(asked_rows(&mut w, "SELECT count(*), sum(v) FROM sq.w"), ["100|10014950"]);
        eprintln!("a question across two snails calling a body that writes: {} pages read", d.pages_read);
        // Read again at each call, 2,648; once, the question's 18 and its 200 statements' 1,418
        // (`ledgers/costs.md`, Y24, R564).
        assert_eq!(d.pages_read, 1_436);
    }

    /// What set_config sets in a question across two snails, and what a call it reaches sets, handed
    /// between the reading and its calls as one snail's round hands them, and standing for the
    /// session once answered. Each answer PostgreSQL 18.6's over the same schemas (2026-12-13).
    #[test]
    fn set_config_across_snails_is_handed_between_the_reading_and_its_calls() {
        let paths = weather::released_apart(
            "across-set-config",
            &[
                "CREATE SCHEMA sq; CREATE TABLE sq.t (id int PRIMARY KEY, v int);
                 CREATE TABLE sq.w (id int PRIMARY KEY, v int);",
                "CREATE SCHEMA notes; CREATE TABLE notes.k (id int PRIMARY KEY, note text);",
            ],
            18,
        );
        let mut w = Snails::open_writing(&[paths[0].as_path(), paths[1].as_path()]).unwrap();
        for st in [
            "CREATE FUNCTION sq.readw(a integer) RETURNS text LANGUAGE sql AS \
             'INSERT INTO sq.w VALUES (a, a); SELECT coalesce(current_setting(''my.x'', true), ''-'')'",
            "CREATE FUNCTION sq.setw(a integer) RETURNS text LANGUAGE sql AS \
             'INSERT INTO sq.w VALUES (a, a); SELECT set_config(''my.y'', ''c'' || a, false)'",
            "CREATE FUNCTION sq.setlw(a integer) RETURNS text LANGUAGE sql AS \
             'INSERT INTO sq.w VALUES (a, a); SELECT set_config(''my.z'', ''l'' || a, true)'",
            "INSERT INTO sq.t SELECT g, g FROM generate_series(1, 300) g",
            "INSERT INTO notes.k SELECT g, 'k ' || g FROM generate_series(1, 300, 3) g",
        ] {
            w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
        }
        let joined = |cols: &str, more: &str| {
            format!("SELECT t.id, {cols} FROM sq.t t JOIN notes.k k ON k.id = t.id WHERE {more}")
        };
        let tens = |f: &dyn Fn(usize) -> String| (0..10).map(|i| f(3 * i + 1)).collect::<Vec<_>>();
        let cases: Vec<(String, Vec<String>)> = vec![
            (
                joined("set_config('my.x', 'r' || t.id, false), sq.readw(t.id + 1000)", "t.id = 4"),
                vec!["4|r4|r4".into()],
            ),
            ("SELECT current_setting('my.x')".into(), vec!["r4".into()]),
            (
                joined("sq.setw(t.id + 2000), current_setting('my.y')", "t.id = 7"),
                vec!["7|c2007|c2007".into()],
            ),
            ("SELECT current_setting('my.y')".into(), vec!["c2007".into()]),
            (
                joined(
                    "set_config('my.x', 'q' || t.id, false), sq.readw(t.id + 3000)",
                    "t.id <= 30 ORDER BY t.id",
                ),
                tens(&|i| format!("{i}|q{i}|q{i}")),
            ),
            (
                joined("sq.setw(t.id + 4000), current_setting('my.y')", "t.id <= 30 ORDER BY t.id"),
                tens(&|i| format!("{i}|c{}|c2007", 4000 + i)),
            ),
            ("BEGIN".into(), vec![]),
            (
                joined("set_config('my.x', 'b' || t.id, true), sq.readw(t.id + 5000)", "t.id = 10"),
                vec!["10|b10|b10".into()],
            ),
            ("SELECT current_setting('my.x')".into(), vec!["b10".into()]),
            (
                joined("sq.setlw(t.id + 6000), current_setting('my.z')", "t.id = 13"),
                vec!["13|l6013|l6013".into()],
            ),
            ("SELECT current_setting('my.z')".into(), vec!["l6013".into()]),
            ("COMMIT".into(), vec![]),
            (
                "SELECT current_setting('my.x'), current_setting('my.z', true)".into(),
                vec!["q28|".into()],
            ),
            ("SELECT count(*), sum(v) FROM sq.w".into(), vec!["24|84324".into()]),
        ];
        for (q, want) in cases {
            let d = w.execute(&q).unwrap_or_else(|e| panic!("{q}: {e}"));
            let rows: Vec<String> = match d.answer.as_ref() {
                Some(a) => w
                    .text_of(a)
                    .unwrap()
                    .into_iter()
                    .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
                    .collect(),
                None => Vec::new(),
            };
            assert_eq!(rows, want, "{q}");
        }
    }
}
