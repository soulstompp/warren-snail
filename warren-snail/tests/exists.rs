//! An EXISTS or NOT EXISTS tied to the query around it by =s, read as the join it is: its
//! subquery's rows read once a round, each row asking met with those of its keys, a NULL key on
//! either side meeting none, a conjunct naming both sides met on each pair. Where the keys pass the
//! room, both sides are cut on their keys' hash, each part's rows written once and read back once,
//! and every row asking comes out in the order it came. Where the subqueries' keys take fewer bytes
//! held than the rows asking, they are read and held first and the rows asking pass as they come.
//! Every answer is PostgreSQL 18.6's over the same rows; a subquery not so tied is answered as
//! before.

mod weather;

use arrow::array::{Array, RecordBatch};
use arrow::util::display::array_value_to_string;
use std::path::{Path, PathBuf};
use warren_snail::catalog::Catalog;
use warren_snail::read::Round;
use warren_snail::room::Sizes;
use warren_snail::values::Values;
use warren_snail::write::Rows;
use weather::{fresh, tmp, write};

const DDL: &str = "CREATE SCHEMA j;
CREATE TABLE j.f (id integer PRIMARY KEY, k integer, s text, n integer);
CREATE TABLE j.e (id integer PRIMARY KEY, k integer, s text, m integer);";

/// The rows asking, 4,000: `k` NULL on every 97th, `s` on every 89th. The rows asked, 6,000: `k`
/// NULL on every 101st and each other key twice, those of the keys a multiple of 13 moved out of
/// reach; `m` NULL on every 71st. As PostgreSQL's tables were made:
///
/// ```sql
/// INSERT INTO j.f SELECT i, CASE WHEN i % 97 = 0 THEN NULL ELSE i % 1500 END,
///     CASE WHEN i % 89 = 0 THEN NULL ELSE 'a' || (i % 7) END, i % 11
///     FROM generate_series(1, 4000) i;
/// INSERT INTO j.e SELECT i, CASE WHEN i % 101 = 0 THEN NULL
///     WHEN (i * 7) % 3000 % 13 = 0 THEN (i * 7) % 3000 + 5000 ELSE (i * 7) % 3000 END,
///     'a' || (i % 5), CASE WHEN i % 71 = 0 THEN NULL ELSE i % 13 END
///     FROM generate_series(1, 6000) i;
/// ```
fn snail(name: &str) -> PathBuf {
    let path = tmp(&format!("exists-{name}.snail"));
    let catalog = Catalog::parse(DDL).unwrap();
    let ints = |v: Vec<Option<i64>>| Values::Int(v);
    let texts = |v: Vec<Option<String>>| Values::Text(v);
    let f = Rows {
        columns: vec![
            ints((1..=4000).map(Some).collect()),
            ints((1..=4000).map(|i| (i % 97 != 0).then_some(i % 1500)).collect()),
            texts(
                (1..=4000)
                    .map(|i| (i % 89 != 0).then(|| format!("a{}", i % 7)))
                    .collect(),
            ),
            ints((1..=4000).map(|i| Some(i % 11)).collect()),
        ],
    };
    let key = |i: i64| {
        let k = (i * 7) % 3000;
        match (i % 101, k % 13) {
            (0, _) => None,
            (_, 0) => Some(k + 5000),
            _ => Some(k),
        }
    };
    let e = Rows {
        columns: vec![
            ints((1..=6000).map(Some).collect()),
            ints((1..=6000).map(key).collect()),
            texts((1..=6000).map(|i| Some(format!("a{}", i % 5))).collect()),
            ints((1..=6000).map(|i| (i % 71 != 0).then_some(i % 13)).collect()),
        ],
    };
    write(&path, &catalog, &[("j.f".into(), f), ("j.e".into(), e)]).unwrap();
    path
}

type Row = Vec<Option<String>>;

fn rows(b: &RecordBatch) -> Vec<Row> {
    (0..b.num_rows())
        .map(|r| {
            b.columns()
                .iter()
                .map(|c| (!c.is_null(r)).then(|| array_value_to_string(c, r).unwrap()))
                .collect()
        })
        .collect()
}

/// Rows written as text, fields apart by `|`, an empty field NULL.
fn want(rows: &[&str]) -> Vec<Row> {
    rows.iter()
        .map(|r| {
            r.split('|')
                .map(|v| (!v.is_empty()).then(|| v.to_string()))
                .collect()
        })
        .collect()
}

/// A question's answer, in a room of `room` bytes where one is given, its rows those written, each
/// table read its predicted pages.
fn same(path: &Path, room: Option<u64>, q: &str, expected: &[&str]) -> Round {
    let mut snail = fresh(path);
    if let Some(room) = room {
        snail.size_rounds(Sizes::of(room).in_dir(spill_dir(path)));
    }
    let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
    assert_eq!(rows(&b), want(expected), "{q}");
    assert_eq!(
        round.column_pages_read,
        round.column_pages_predicted - round.column_pages_held,
        "{q}: {round:?}"
    );
    round
}

/// Where a round on a snail writes past its room.
fn spill_dir(path: &Path) -> PathBuf {
    let dir = path.with_extension("spill");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// The questions read as joins, each with PostgreSQL 18.6's answer over the same rows.
const JOINED: [(&str, &[&str]); 13] = [
    (
        "SELECT count(*) FROM j.f f WHERE EXISTS (SELECT 1 FROM j.e e WHERE e.k = f.k)",
        &["3655"],
    ),
    (
        "SELECT count(*) FROM j.f f WHERE NOT EXISTS (SELECT 1 FROM j.e e WHERE e.k = f.k)",
        &["345"],
    ),
    // A conjunct naming both sides, met on each pair; `m` NULL meets none.
    (
        "SELECT count(*) FROM j.f f \
         WHERE EXISTS (SELECT 1 FROM j.e e WHERE e.k = f.k AND e.m < f.n)",
        &["2032"],
    ),
    (
        "SELECT count(*) FROM j.f f \
         WHERE NOT EXISTS (SELECT 1 FROM j.e e WHERE e.k = f.k AND e.m < f.n)",
        &["1968"],
    ),
    // A conjunct of its own columns alone, on its side.
    (
        "SELECT count(*) FROM j.f f \
         WHERE EXISTS (SELECT 1 FROM j.e e WHERE e.k = f.k AND e.s = 'a3')",
        &["732"],
    ),
    // Its side empty.
    (
        "SELECT count(*) FROM j.f f \
         WHERE EXISTS (SELECT 1 FROM j.e e WHERE e.k = f.k AND e.m > 100)",
        &["0"],
    ),
    (
        "SELECT count(*) FROM j.f f \
         WHERE NOT EXISTS (SELECT 1 FROM j.e e WHERE e.k = f.k AND e.m > 100)",
        &["4000"],
    ),
    // Under OR, two ties, `s` NULL on either side meeting none.
    (
        "SELECT count(*) FROM j.f f \
         WHERE f.n > 5 OR NOT EXISTS (SELECT 1 FROM j.e e WHERE e.k = f.k AND e.s = f.s)",
        &["3714"],
    ),
    // In a select list, its tie an expression of the query around it.
    (
        "SELECT count(*) FILTER (WHERE x), count(*) FILTER (WHERE NOT x), \
         count(*) FILTER (WHERE x IS NULL) FROM \
         (SELECT f.id, EXISTS (SELECT 1 FROM j.e e WHERE e.k = f.k + 1) AS x FROM j.f f) q",
        &["3656|344|0"],
    ),
    // Under CASE, in an aggregate's argument.
    (
        "SELECT sum(CASE WHEN NOT EXISTS (SELECT 1 FROM j.e e WHERE e.k = f.k AND e.s = f.s) \
         THEN f.id ELSE 0 END) FROM j.f f",
        &["6970950"],
    ),
    // Its FROM a step of its own.
    (
        "SELECT count(*) FROM j.f f WHERE NOT EXISTS \
         (SELECT 1 FROM (SELECT DISTINCT e.k, e.s FROM j.e e) d WHERE d.k = f.k AND d.s = f.s)",
        &["3483"],
    ),
    // Two in one WHERE, the second's conjunct naming both sides by <>.
    (
        "SELECT count(*), sum(f.id) FROM j.f f WHERE EXISTS (SELECT 1 FROM j.e e WHERE e.k = f.k) \
         AND NOT EXISTS (SELECT 1 FROM j.e e WHERE e.k = f.k AND e.s = f.s AND e.m <> f.n)",
        &["3141|6288124"],
    ),
    // A conjunct naming the query around it alone, met on each pair.
    (
        "SELECT count(*) FROM j.f f \
         WHERE NOT EXISTS (SELECT 1 FROM j.e e WHERE e.k = f.k AND f.n > 5)",
        &["2342"],
    ),
];

/// A subquery not read as a join, its step made once a round: a scalar subquery, with PostgreSQL
/// 18.6's answer.
const SCALAR: (&str, &[&str]) = (
    "SELECT sum((SELECT max(e.m) FROM j.e e WHERE e.k = f.k)) FROM j.f f",
    &["29883"],
);

/// EXISTS not read as joins, each with PostgreSQL 18.6's answer: one over an aggregate, and one
/// read on each group.
const NOT_JOINED: [(&str, &[&str]); 2] = [
    (
        "SELECT count(*) FROM j.f f \
         WHERE EXISTS (SELECT count(*) FROM j.e e WHERE e.k = f.k AND e.m > 100)",
        &["4000"],
    ),
    (
        "SELECT f.k, EXISTS (SELECT 1 FROM j.e e WHERE e.k = f.k) FROM j.f f \
         WHERE f.k < 27 OR f.k IS NULL GROUP BY f.k HAVING f.k IS NULL OR f.k % 13 < 2 \
         ORDER BY f.k NULLS FIRST",
        &["|false", "0|false", "1|true", "13|false", "14|true", "26|false"],
    ),
];

/// The rows asking that no row meets, 345: those of the keys a multiple of 13 and those whose key
/// is NULL, in the order they came, as PostgreSQL 18.6's `string_agg(f.id::text, ',' ORDER BY
/// f.id)` gives them.
const UNMET: &str = "13,26,39,52,65,78,91,97,104,117,130,143,156,169,182,194,195,208,221,234,\
    247,260,273,286,291,299,312,325,338,351,364,377,388,390,403,416,429,442,455,468,481,485,494,\
    507,520,533,546,559,572,582,585,598,611,624,637,650,663,676,679,689,702,715,728,741,754,767,\
    776,780,793,806,819,832,845,858,871,873,884,897,910,923,936,949,962,970,975,988,1001,1014,\
    1027,1040,1053,1066,1067,1079,1092,1105,1118,1131,1144,1157,1164,1170,1183,1196,1209,1222,\
    1235,1248,1261,1274,1287,1300,1313,1326,1339,1352,1358,1365,1378,1391,1404,1417,1430,1443,\
    1455,1456,1469,1482,1495,1500,1513,1526,1539,1552,1565,1578,1591,1604,1617,1630,1643,1649,\
    1656,1669,1682,1695,1708,1721,1734,1746,1747,1760,1773,1786,1799,1812,1825,1838,1843,1851,\
    1864,1877,1890,1903,1916,1929,1940,1942,1955,1968,1981,1994,2007,2020,2033,2037,2046,2059,\
    2072,2085,2098,2111,2124,2134,2137,2150,2163,2176,2189,2202,2215,2228,2231,2241,2254,2267,\
    2280,2293,2306,2319,2328,2332,2345,2358,2371,2384,2397,2410,2423,2425,2436,2449,2462,2475,\
    2488,2501,2514,2522,2527,2540,2553,2566,2579,2592,2605,2618,2619,2631,2644,2657,2670,2683,\
    2696,2709,2716,2722,2735,2748,2761,2774,2787,2800,2813,2826,2839,2852,2865,2878,2891,2904,\
    2910,2917,2930,2943,2956,2969,2982,2995,3000,3007,3013,3026,3039,3052,3065,3078,3091,3104,\
    3117,3130,3143,3156,3169,3182,3195,3201,3208,3221,3234,3247,3260,3273,3286,3298,3299,3312,\
    3325,3338,3351,3364,3377,3390,3395,3403,3416,3429,3442,3455,3468,3481,3492,3494,3507,3520,\
    3533,3546,3559,3572,3585,3589,3598,3611,3624,3637,3650,3663,3676,3686,3689,3702,3715,3728,\
    3741,3754,3767,3780,3783,3793,3806,3819,3832,3845,3858,3871,3880,3884,3897,3910,3923,3936,\
    3949,3962,3975,3977,3988";

#[test]
fn an_exists_tied_by_equalities_answers_as_postgresql_does() {
    let path = snail("answers");
    for (q, expected) in JOINED.iter().chain(&NOT_JOINED).chain([&SCALAR]) {
        let round = same(&path, None, q, expected);
        assert_eq!(round.spill_pages_written, 0, "{q}");
    }
}

#[test]
fn past_the_room_an_exists_s_keys_are_cut_on_their_hash_and_each_read_back_once() {
    let path = snail("past");
    // The rows asked give about 2,800 keys, 9 bytes each, past a room of 8 KiB.
    let room = 8 << 10;
    for (q, expected) in &JOINED {
        let round = same(&path, Some(room), q, expected);
        // The rows asking are written once and read back three times: to foresee their keys, to
        // meet the parts, and as the step reads them; each part's rows once.
        assert!(round.spill_pages_written > 0, "{q}: {round:?}");
        assert!(
            round.spill_pages_read <= 3 * round.spill_pages_written,
            "{q}: {round:?}"
        );
        assert_eq!(std::fs::read_dir(spill_dir(&path)).unwrap().count(), 0);
    }
    for (q, expected) in &NOT_JOINED {
        same(&path, Some(room), q, expected);
    }
}

#[test]
fn rows_an_exists_keeps_come_in_the_order_they_came() {
    let path = snail("order");
    // Every row asking, several chunks of them, read past the room of 4 KiB too.
    let q = "SELECT f.id FROM j.f f WHERE NOT EXISTS (SELECT 1 FROM j.e e WHERE e.k = f.k)";
    let expected: Vec<&str> = UNMET.split(',').collect();
    for room in [None, Some(4 << 10)] {
        same(&path, room, q, &expected);
    }
    let q = "SELECT string_agg(f.id::text, ',' ORDER BY f.id) FROM j.f f \
             WHERE NOT EXISTS (SELECT 1 FROM j.e e WHERE e.k = f.k)";
    same(&path, Some(4 << 10), q, &[UNMET]);
}

/// Rows asking wider than the keys they ask, 6,000, each with a pad of 62 to 65 bytes, `k` NULL on
/// every 97th; beside them `j.e` as `snail` makes it. As PostgreSQL's table was made:
///
/// ```sql
/// INSERT INTO j.w SELECT i, CASE WHEN i % 97 = 0 THEN NULL ELSE i % 1500 END,
///     'p' || repeat('x', 60) || i FROM generate_series(1, 6000) i;
/// ```
fn wide(name: &str) -> PathBuf {
    wide_written(
        name,
        "CREATE SCHEMA j;
         CREATE TABLE j.e (id integer PRIMARY KEY, k integer, s text, m integer);
         CREATE TABLE j.w (id integer PRIMARY KEY, k integer, pad text);",
        false,
    )
}

/// `wide`'s rows, `j.e` keyed on `k` and on a code of it, `c`, as `j.w` is coded:
///
/// ```sql
/// ALTER TABLE j.e ADD c text; ALTER TABLE j.w ADD c text;
/// UPDATE j.e SET c = 'c' || lpad(k::text, 5, '0'); UPDATE j.w SET c = 'c' || lpad(k::text, 5, '0');
/// CREATE INDEX e_k ON j.e (k); CREATE INDEX e_c ON j.e (c);
/// ```
fn wide_keyed(name: &str) -> PathBuf {
    wide_written(
        name,
        "CREATE SCHEMA j;
         CREATE TABLE j.e (id integer PRIMARY KEY, k integer, s text, m integer, c text);
         CREATE INDEX e_k ON j.e (k);
         CREATE INDEX e_c ON j.e (c);
         CREATE TABLE j.w (id integer PRIMARY KEY, k integer, pad text, c text);",
        true,
    )
}

fn wide_written(name: &str, ddl: &str, coded: bool) -> PathBuf {
    let path = tmp(&format!("exists-{name}.snail"));
    let catalog = Catalog::parse(ddl).unwrap();
    let ints = |v: Vec<Option<i64>>| Values::Int(v);
    let texts = |v: Vec<Option<String>>| Values::Text(v);
    let code = |k: Option<i64>| k.map(|k| format!("c{k:05}"));
    let key = |i: i64| {
        let k = (i * 7) % 3000;
        match (i % 101, k % 13) {
            (0, _) => None,
            (_, 0) => Some(k + 5000),
            _ => Some(k),
        }
    };
    let mut e = Rows {
        columns: vec![
            ints((1..=6000).map(Some).collect()),
            ints((1..=6000).map(key).collect()),
            texts((1..=6000).map(|i| Some(format!("a{}", i % 5))).collect()),
            ints((1..=6000).map(|i| (i % 71 != 0).then_some(i % 13)).collect()),
        ],
    };
    let asked = |i: i64| (i % 97 != 0).then_some(i % 1500);
    let mut w = Rows {
        columns: vec![
            ints((1..=6000).map(Some).collect()),
            ints((1..=6000).map(asked).collect()),
            texts((1..=6000).map(|i| Some(format!("p{}{i}", "x".repeat(60)))).collect()),
        ],
    };
    if coded {
        e.columns.push(texts((1..=6000).map(|i| code(key(i))).collect()));
        w.columns.push(texts((1..=6000).map(|i| code(asked(i))).collect()));
    }
    write(&path, &catalog, &[("j.e".into(), e), ("j.w".into(), w)]).unwrap();
    path
}

/// Questions whose rows asking take more held than their subqueries' keys, each with PostgreSQL
/// 18.6's answer over the same rows.
const WIDE: [(&str, &[&str]); 6] = [
    (
        "SELECT count(*), sum(w.id), sum(length(w.pad)) FROM j.w w \
         WHERE EXISTS (SELECT 1 FROM j.e e WHERE e.k = w.k)",
        &["5482|16446401|355317"],
    ),
    (
        "SELECT count(*), sum(w.id), sum(length(w.pad)) FROM j.w w \
         WHERE NOT EXISTS (SELECT 1 FROM j.e e WHERE e.k = w.k)",
        &["518|1556599|33576"],
    ),
    // Two, their keys held together.
    (
        "SELECT count(*), sum(w.id), sum(length(w.pad)) FROM j.w w \
         WHERE EXISTS (SELECT 1 FROM j.e e WHERE e.k = w.k) \
         AND NOT EXISTS (SELECT 1 FROM j.e e WHERE e.k = w.k AND e.s = 'a1')",
        &["4385|13156187|284215"],
    ),
    // Under CASE, in an aggregate's argument, its tie an expression of the query around it.
    (
        "SELECT sum(CASE WHEN EXISTS (SELECT 1 FROM j.e e WHERE e.k = w.k + 1) THEN 1 ELSE 0 END), \
         max(w.pad) FROM j.w w",
        &["5484|pxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx999"],
    ),
    (
        "SELECT string_agg(w.id::text, ',' ORDER BY w.id) FROM j.w w \
         WHERE NOT EXISTS (SELECT 1 FROM j.e e WHERE e.k = w.k) AND w.pad LIKE '%7'",
        &["97,117,247,377,507,637,767,897,1027,1067,1157,1287,1417,1617,1747,1877,2007,2037,\
           2137,2267,2397,2527,2657,2787,2917,3007,3117,3247,3377,3507,3637,3767,3897,3977,4027,\
           4157,4287,4417,4617,4747,4877,4947,5007,5137,5267,5397,5527,5657,5787,5917"],
    ),
    // Under OR.
    (
        "SELECT count(*), sum(w.id), sum(length(w.pad)) FROM j.w w \
         WHERE w.id < 100 OR NOT EXISTS (SELECT 1 FROM j.e e WHERE e.k = w.k AND e.s = 'a2')",
        &["4922|14709793|318987"],
    ),
];

#[test]
fn an_exists_holds_the_fewer_bytes_first_its_subquery_s_keys_or_the_rows_asking() {
    let path = wide("first");
    // Within the room, and in one of 384 KiB the rows asking pass and the keys do not: the keys
    // read and held before any row, every row asking handed on as it comes, nothing written.
    for room in [None, Some(384 << 10)] {
        for (q, expected) in &WIDE {
            let round = same(&path, room, q, expected);
            assert!(round.order.starts_with("e_pkey+"), "{q}: {round:?}");
            assert_eq!(round.spill_pages_written, 0, "{q}: {round:?}");
        }
        // The rows asking come in the order they came.
        let q = "SELECT w.id, length(w.pad) FROM j.w w \
                 WHERE NOT EXISTS (SELECT 1 FROM j.e e WHERE e.k = w.k) AND w.id < 400";
        let expected: Vec<String> = [
            13, 26, 39, 52, 65, 78, 91, 97, 104, 117, 130, 143, 156, 169, 182, 194, 195, 208, 221,
            234, 247, 260, 273, 286, 291, 299, 312, 325, 338, 351, 364, 377, 388, 390,
        ]
        .iter()
        .map(|i| format!("{i}|{}", if *i < 100 { 63 } else { 64 }))
        .collect();
        let expected: Vec<&str> = expected.iter().map(String::as_str).collect();
        same(&path, room, q, &expected);
        // Its rows asking read for two narrow columns take less held than the keys: they are held,
        // and the subquery kept to their keys.
        let q = "SELECT count(*), sum(w.id) FROM j.w w \
                 WHERE NOT EXISTS (SELECT 1 FROM j.e e WHERE e.k = w.k)";
        let round = same(&path, room, q, &["518|1556599"]);
        assert!(round.order.starts_with("w_pkey+"), "{q}: {round:?}");
        // So too beside a table its join meets by its primary key once for each of their rows.
        let q = "SELECT count(*), sum(w.id) FROM j.w w JOIN j.e x ON x.id = w.id \
                 WHERE NOT EXISTS (SELECT 1 FROM j.e e WHERE e.k = w.k)";
        let round = same(&path, room, q, &["518|1556599"]);
        assert!(round.order.starts_with("w_pkey+"), "{q}: {round:?}");
    }
    // Past a room of 16 KiB a subquery's keys pass it too: each row the keys held do not answer
    // written once beside its key's part, and read back once with it, each part's keys held in
    // turn. Two subqueries' keys past it keep the rows asking held, as the narrow rows of `j.f`
    // keep them in `past_the_room_an_exists_s_keys_are_cut_on_their_hash_and_each_read_back_once`.
    for (i, (q, expected)) in WIDE.iter().enumerate() {
        let round = same(&path, Some(16 << 10), q, expected);
        assert!(round.spill_pages_written > 0, "{q}: {round:?}");
        if i != 2 {
            assert!(round.order.starts_with("e_pkey+"), "{q}: {round:?}");
            assert!(
                round.spill_pages_read <= round.spill_pages_written,
                "{q}: {round:?}"
            );
        }
        assert_eq!(std::fs::read_dir(spill_dir(&path)).unwrap().count(), 0);
    }
}

/// Questions whose rows asking take more held than their subquery's keys, the subquery's table
/// keyed on its tie, each with PostgreSQL 18.6's answer over the same rows (`wide_keyed`).
const KEYED: [(&str, &[&str]); 9] = [
    (
        "SELECT count(*), sum(w.id), sum(length(w.pad)) FROM j.w w \
         WHERE EXISTS (SELECT 1 FROM j.e e WHERE e.k = w.k)",
        &["5482|16446401|355317"],
    ),
    (
        "SELECT count(*), sum(w.id), sum(length(w.pad)) FROM j.w w \
         WHERE NOT EXISTS (SELECT 1 FROM j.e e WHERE e.k = w.k)",
        &["518|1556599|33576"],
    ),
    (
        "SELECT count(*), sum(w.id), sum(length(w.pad)) FROM j.w w \
         WHERE EXISTS (SELECT 1 FROM j.e e WHERE e.k = w.k AND e.s = 'a3')",
        &["1098|3293443|71167"],
    ),
    (
        "SELECT count(*), sum(w.id) FROM j.w w \
         WHERE EXISTS (SELECT 1 FROM j.e e WHERE e.k = w.k AND e.k < 700)",
        &["2558|6651161"],
    ),
    (
        "SELECT string_agg(w.id::text, ',' ORDER BY w.id) FROM j.w w \
         WHERE NOT EXISTS (SELECT 1 FROM j.e e WHERE e.k = w.k) AND w.pad LIKE '%7'",
        &["97,117,247,377,507,637,767,897,1027,1067,1157,1287,1417,1617,1747,1877,2007,2037,\
           2137,2267,2397,2527,2657,2787,2917,3007,3117,3247,3377,3507,3637,3767,3897,3977,4027,\
           4157,4287,4417,4617,4747,4877,4947,5007,5137,5267,5397,5527,5657,5787,5917"],
    ),
    // Tied by text.
    (
        "SELECT count(*), sum(w.id), sum(length(w.pad)) FROM j.w w \
         WHERE EXISTS (SELECT 1 FROM j.e e WHERE e.c = w.c)",
        &["5482|16446401|355317"],
    ),
    (
        "SELECT count(*), sum(w.id), sum(length(w.pad)) FROM j.w w \
         WHERE NOT EXISTS (SELECT 1 FROM j.e e WHERE e.c = w.c)",
        &["518|1556599|33576"],
    ),
    (
        "SELECT count(*), sum(w.id), sum(length(w.pad)) FROM j.w w \
         WHERE NOT EXISTS (SELECT 1 FROM j.e e WHERE e.c = w.c AND e.s = 'a2')",
        &["4903|14708802|317792"],
    ),
    (
        "SELECT count(*), sum(w.id) FROM j.w w \
         WHERE EXISTS (SELECT 1 FROM j.e e WHERE e.c = w.c AND e.c < 'c00700')",
        &["2558|6651161"],
    ),
];

#[test]
fn past_the_room_an_exists_s_keys_are_cut_along_the_order_its_tie_leads() {
    let keyed = wide_keyed("along");
    let plain = wide("along-plain");
    // Within the room, nothing written.
    for (q, expected) in &KEYED {
        let round = same(&keyed, None, q, expected);
        assert_eq!(round.spill_pages_written, 0, "{q}: {round:?}");
    }
    // The pages of each strand read whole.
    let whole = |column: &str, order: &str| {
        let q = format!("SELECT e.{column} FROM j.e e");
        let (_, round) = fresh(&keyed).ask(&q, Some(order)).unwrap();
        round.column_pages_read
    };
    let (k_pages, c_pages) = (whole("k", "e_k"), whole("c", "e_c"));
    // Past a room of 64 KiB, which holds a run's keys and not every key, the keys of each EXISTS
    // read first cut along `e_k` or `e_c`: each row asking the first run's keys do not answer
    // written once beside its key's run and read back once, each run's blocks read from the file
    // and its keys held in turn, nothing of the subquery's side written.
    let mut along = 0;
    for (i, (q, expected)) in KEYED.iter().enumerate() {
        let round = same(&keyed, Some(64 << 10), q, expected);
        assert_eq!(std::fs::read_dir(spill_dir(&keyed)).unwrap().count(), 0);
        let (strand, pages) = match q.contains("e.c = w.c") {
            true => ("e_c", c_pages),
            false => ("e_k", k_pages),
        };
        let runs: Vec<u64> = round
            .reads
            .iter()
            .filter(|r| r.order == strand)
            .map(|r| r.column_pages_read)
            .collect();
        if runs.len() < 2 {
            continue;
        }
        along += 1;
        assert!(round.spill_pages_written > 0, "{q}: {round:?}");
        assert_eq!(round.spill_pages_read, round.spill_pages_written, "{q}: {round:?}");
        assert!(
            runs.iter().sum::<u64>() < pages + runs.len() as u64,
            "{q}: {runs:?} against {pages} whole"
        );
        // The hash cut writes the keys beside the rows asking.
        if i < 5 && !q.contains("e.s") {
            let hashed = same(&plain, Some(64 << 10), q, expected);
            assert!(
                round.spill_pages_written < hashed.spill_pages_written,
                "{q}: {round:?} against {hashed:?}"
            );
        }
    }
    assert!(along >= 5, "{along} cut along their strands");
    // Past a room of 16 KiB, where a run's keys pass the room alone, each such run cut again on
    // its keys' hash.
    for (q, expected) in &KEYED {
        same(&keyed, Some(16 << 10), q, expected);
        assert_eq!(std::fs::read_dir(spill_dir(&keyed)).unwrap().count(), 0);
    }
}

/// An EXISTS no row may ask, under OR, under CASE or in the select list, whose keys take fewer bytes
/// held than the rows asking: never read where no row asks it, and read at the first row that does,
/// as PostgreSQL 18.6's hashed subplan.
#[test]
fn an_exists_whose_keys_are_held_first_is_read_only_once_a_row_asks_it() {
    let path = wide("asked");
    const FAILS: &str = "EXISTS (SELECT 1 FROM j.e e WHERE e.k = w.k AND 1 / e.m > 0)";
    let widest = format!("6000|p{}999", "x".repeat(60));
    for (q, expected) in [
        (
            format!(
                "SELECT count(*), sum(w.id), sum(length(w.pad)) FROM j.w w WHERE w.id > 0 OR {FAILS}"
            ),
            "6000|18003000|388893",
        ),
        (
            format!(
                "SELECT sum(CASE WHEN w.id > 0 THEN 1 WHEN {FAILS} THEN 2 ELSE 0 END), max(w.pad) \
                 FROM j.w w"
            ),
            widest.as_str(),
        ),
        (
            format!(
                "SELECT count(*) FILTER (WHERE x), max(w.pad) \
                 FROM (SELECT w.pad, w.id > 0 OR {FAILS} AS x FROM j.w w) w"
            ),
            widest.as_str(),
        ),
    ] {
        same(&path, None, &q, &[expected]);
    }
    // Its first row asks it.
    let q = format!(
        "SELECT count(*), sum(w.id), sum(length(w.pad)) FROM j.w w WHERE w.id > 1 OR {FAILS}"
    );
    let e = fresh(&path).ask(&q, None).unwrap_err();
    assert_eq!(e.sqlstate(), Some("22012"), "{q}: {e}");
}

/// The rows asking, 3,000, each key on three rows in a row, `n` written `1.0`, `1.00` and `1.000`
/// in turn and `x` `-0` on every odd row; the rows asked, 3,000, each key three times, labelled
/// `1.0`, `1.000` and `-0`. As PostgreSQL's tables were made:
///
/// ```sql
/// INSERT INTO j.g SELECT i, (i - 1) / 3, (ARRAY['1.0', '1.00', '1.000'])[i % 3 + 1]::numeric,
///     CASE WHEN i % 2 = 0 THEN 0::float8 ELSE '-0'::float8 END FROM generate_series(1, 3000) i;
/// INSERT INTO j.h SELECT i, i % 1000,
///     CASE WHEN i <= 1000 THEN '1.0' WHEN i <= 2000 THEN '1.000' ELSE '-0' END
///     FROM generate_series(1, 3000) i;
/// ```
fn written_otherwise(name: &str) -> PathBuf {
    let path = tmp(&format!("exists-{name}.snail"));
    let catalog = Catalog::parse(
        "CREATE SCHEMA j;
         CREATE TABLE j.g (id integer PRIMARY KEY, k integer, n numeric, x float8);
         CREATE TABLE j.h (id integer PRIMARY KEY, k integer, label text);",
    )
    .unwrap();
    let ints = |v: Vec<Option<i64>>| Values::Int(v);
    let texts = |v: Vec<Option<String>>| Values::Text(v);
    let g = Rows {
        columns: vec![
            ints((1..=3000).map(Some).collect()),
            ints((1..=3000).map(|i| Some((i - 1) / 3)).collect()),
            texts(
                (1..=3000)
                    .map(|i| Some(["1.0", "1.00", "1.000"][(i % 3) as usize].to_string()))
                    .collect(),
            ),
            Values::Float8(
                (1..=3000)
                    .map(|i| Some(if i % 2 == 0 { 0.0f64 } else { -0.0 }.to_bits()))
                    .collect(),
            ),
        ],
    };
    let label = |i: i64| match i {
        ..=1000 => "1.0",
        ..=2000 => "1.000",
        _ => "-0",
    };
    let h = Rows {
        columns: vec![
            ints((1..=3000).map(Some).collect()),
            ints((1..=3000).map(|i| Some(i % 1000)).collect()),
            texts((1..=3000).map(|i| Some(label(i).to_string())).collect()),
        ],
    };
    write(&path, &catalog, &[("j.g".into(), g), ("j.h".into(), h)]).unwrap();
    path
}

#[test]
fn values_equal_but_written_otherwise_are_each_asked_as_they_are_held() {
    let path = written_otherwise("held");
    // PostgreSQL 18.6's answers over the same rows: a numeric's scale and a float's sign at zero
    // tell rows apart that = calls equal.
    let asked: [(&str, &[&str]); 8] = [
        (
            "SELECT count(*), sum(g.id) FROM j.g g \
             WHERE EXISTS (SELECT 1 FROM j.h h WHERE h.k = g.k AND h.label = g.n::text)",
            &["2000|3002000"],
        ),
        (
            "SELECT count(*), sum(g.id) FROM j.g g \
             WHERE NOT EXISTS (SELECT 1 FROM j.h h WHERE h.k = g.k AND h.label = g.n::text)",
            &["1000|1499500"],
        ),
        (
            "SELECT count(*), sum(g.id) FROM j.g g \
             WHERE EXISTS (SELECT 1 FROM j.h h WHERE h.k = g.k AND h.label = g.x::text)",
            &["1500|2250000"],
        ),
        // A pair met by more than the keys of its tie.
        (
            "SELECT count(*), sum(g.id) FROM j.g g WHERE EXISTS (SELECT 1 FROM j.h h \
             WHERE h.k = g.k AND h.label >= g.n::text AND h.label <= g.n::text)",
            &["2000|3002000"],
        ),
        (
            "SELECT count(*), sum(g.id) FROM j.g g WHERE NOT EXISTS (SELECT 1 FROM j.h h \
             WHERE h.k = g.k AND h.label >= g.x::text AND h.label <= g.x::text)",
            &["1500|2251500"],
        ),
        (
            "SELECT sum((SELECT count(*) FROM j.h h WHERE h.k = g.k AND h.label = g.n::text)) \
             FROM j.g g",
            &["2000"],
        ),
        (
            "SELECT count(*) FROM j.g g \
             WHERE EXISTS (SELECT 1 FROM j.h h WHERE h.label = g.n::text AND h.id < 1500)",
            &["2000"],
        ),
        (
            "SELECT count(*), sum(g.id) FROM j.g g WHERE g.n::text IN (SELECT label FROM j.h)",
            &["2000|3002000"],
        ),
    ];
    // Within the room, and past one of 8 KiB, where the EXISTS's truths are found ahead.
    for room in [None, Some(8 << 10)] {
        for (i, (q, expected)) in asked.iter().enumerate() {
            let round = same(&path, room, q, expected);
            if room.is_some() && i < 5 {
                assert!(round.spill_pages_written > 0, "{q}: {round:?}");
            }
        }
    }
}

#[test]
fn an_exists_over_a_distinct_of_one_table_reads_the_table_itself() {
    let path = snail("distinct");
    let asked = |q: &str| {
        let mut snail = fresh(&path);
        let (b, round) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
        (rows(&b), round)
    };
    // Each the same answer as the table's own, read as it is, in a room of 8 KiB writing no more
    // past it than the table's own: 18.6's 3483 and 3655.
    for (distinct, plain, answer) in [
        (
            "SELECT count(*) FROM j.f f WHERE NOT EXISTS \
             (SELECT 1 FROM (SELECT DISTINCT e.k, e.s FROM j.e e) d WHERE d.k = f.k AND d.s = f.s)",
            "SELECT count(*) FROM j.f f WHERE NOT EXISTS \
             (SELECT 1 FROM j.e d WHERE d.k = f.k AND d.s = f.s)",
            "3483",
        ),
        (
            "SELECT count(*) FROM j.f f WHERE EXISTS \
             (SELECT 1 FROM (SELECT DISTINCT k FROM j.e) d WHERE d.k = f.k)",
            "SELECT count(*) FROM j.f f WHERE EXISTS (SELECT 1 FROM j.e d WHERE d.k = f.k)",
            "3655",
        ),
    ] {
        let room = Some(8 << 10);
        let (ra, rb) = (same(&path, room, distinct, &[answer]), same(&path, room, plain, &[answer]));
        assert_eq!(
            (ra.column_pages_read, ra.rows_walked, ra.spill_pages_written, ra.spill_pages_read),
            (rb.column_pages_read, rb.rows_walked, rb.spill_pages_written, rb.spill_pages_read),
            "{distinct}: {ra:?}\n{rb:?}"
        );
    }
    // A bare name the derived table does not give is the query around it's: read as written.
    let q = "SELECT count(*) FROM j.f f WHERE EXISTS \
             (SELECT 1 FROM (SELECT DISTINCT e.k FROM j.e e) d WHERE d.k = f.k AND id > 2000)";
    let plain = "SELECT count(*) FROM j.f f \
                 WHERE f.id > 2000 AND EXISTS (SELECT 1 FROM j.e e WHERE e.k = f.k)";
    assert_eq!(asked(q).0, asked(plain).0, "{q}");
}
