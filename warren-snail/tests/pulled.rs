//! A step's rows are handed to the step that reads them as they are made, as PostgreSQL 18.6's
//! nodes pull their rows one at a time: a derived table's draws take turns with the query's around
//! it, and a UNION ALL's arms past the cut its reader makes are never read; a WHERE's conjuncts are
//! read the cheaper first, a DISTINCT subquery that draws is made whole before its reader reads it,
//! a grouped step's HAVING is read a group at a time to its cut, and a subquery reading its row
//! that draws is made for each row as its place reads it. Every answer and refusal was given by
//! 18.6 over the same statements, in the same order.
#![cfg(feature = "standalone")]

mod weather;

use warren_snail::catalog::{Catalog, ColumnType};
use warren_snail::read::Snail;
use warren_snail::room::Sizes;
use warren_snail::values::{push_datum, Values};
use warren_snail::write::Rows;
use weather::{fresh, tmp, write};

const DDL: &str = "CREATE SCHEMA fo;
     CREATE TABLE fo.src (k integer NOT NULL, v integer, PRIMARY KEY (k));
     CREATE SEQUENCE fo.q;
     CREATE FUNCTION fo.fu(integer, integer) RETURNS integer LANGUAGE sql VOLATILE AS 'SELECT $1';";

/// A snail holding four rows in `fo.src`, at a path of the test's name.
fn snail(name: &str) -> Snail {
    let path = tmp(&format!("pulled-{name}.snail"));
    write(&path, &Catalog::parse(DDL).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO fo.src VALUES (1, 10), (2, 20), (3, 30), (4, 40)")
        .unwrap();
    w
}

type Outcome = Result<Vec<String>, (Option<&'static str>, String)>;

/// A statement's answer, each row's values as PostgreSQL's output function writes them, `|`
/// between them, a NULL as nothing; or its refusal, its SQLSTATE and its words.
fn outcome(w: &mut Snail, sql: &str) -> Outcome {
    let done = w.execute(sql).map_err(|e| (e.sqlstate(), e.to_string()))?;
    Ok(done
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
                .collect()
        })
        .unwrap_or_default())
}

fn zero() -> Outcome {
    Err((Some("22012"), "division by zero".into()))
}

/// The same refusal from inside `fo.inv`, which 18.6 runs as its own statement.
fn in_inv() -> Outcome {
    Err((Some("22012"), "division by zero\nCONTEXT:  SQL function \"inv\" statement 1".into()))
}

fn rows(r: &[&str]) -> Outcome {
    Ok(r.iter().map(|s| s.to_string()).collect())
}

const RESTART: &str = "SELECT setval('fo.q', 1, false)";
const DRAWN: &str = "SELECT currval('fo.q')";

/// Each statement answered or refused as 18.6 answers or refuses it, in its order, the sequence
/// set back to its start before each that asks it to be; every one that is not, named.
fn each(w: &mut Snail, asked: &[(&str, Outcome)]) {
    let wrong: Vec<String> = asked
        .iter()
        .filter_map(|(sql, want)| {
            let got = outcome(w, sql);
            (&got != want).then(|| format!("{sql}\n  got {got:?}\n  want {want:?}"))
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "{} of {}:\n{}",
        wrong.len(),
        asked.len(),
        wrong.join("\n")
    );
}

/// The statements, each after the sequence is set back, with 18.6's answer and, where given, the
/// sequence's value after it.
fn drawn(w: &mut Snail, asked: &[(&str, Outcome, Option<&str>)]) {
    let mut all = Vec::new();
    for (sql, want, after) in asked {
        all.push((RESTART, rows(&["1"])));
        all.push((*sql, want.clone()));
        if let Some(n) = after {
            all.push((DRAWN, rows(&[n])));
        }
    }
    each(w, &all);
}

#[test]
fn a_derived_table_s_rows_take_turns_with_the_query_around_it() {
    let mut w = snail("derived");
    drawn(
        &mut w,
        &[
            (
                "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a FROM generate_series(1, 2)) x",
                rows(&["1|2", "3|4"]),
                None,
            ),
            (
                "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a FROM fo.src) x",
                rows(&["1|2", "3|4", "5|6", "7|8"]),
                None,
            ),
            (
                "SELECT x.k, x.a, nextval('fo.q') FROM (SELECT k, nextval('fo.q') AS a FROM fo.src) x WHERE x.k > 2",
                rows(&["3|1|2", "4|3|4"]),
                None,
            ),
            (
                "WITH x AS (SELECT nextval('fo.q') AS a FROM generate_series(1, 2)) SELECT x.a, nextval('fo.q') FROM x",
                rows(&["1|2", "3|4"]),
                None,
            ),
            (
                "WITH x AS MATERIALIZED (SELECT nextval('fo.q') AS a FROM generate_series(1, 2)) SELECT x.a, nextval('fo.q') FROM x",
                rows(&["1|2", "3|4"]),
                None,
            ),
            (
                "SELECT y.a, y.b, nextval('fo.q') FROM (SELECT x.a, nextval('fo.q') AS b FROM (SELECT nextval('fo.q') AS a FROM generate_series(1, 2)) x) y",
                rows(&["1|2|3", "4|5|6"]),
                None,
            ),
            (
                "SELECT string_agg(x.a || ':' || nextval('fo.q'), ',') FROM (SELECT nextval('fo.q') AS a FROM generate_series(1, 2)) x",
                rows(&["1:2,3:4"]),
                None,
            ),
            (
                "SELECT x.a, nextval('fo.q') FROM (SELECT fo.fu(nextval('fo.q')::integer, 0) AS a FROM generate_series(1, 2)) x",
                rows(&["1|2", "3|4"]),
                None,
            ),
            (
                "SELECT x.a, nextval('fo.q') FROM (VALUES (nextval('fo.q')), (nextval('fo.q'))) x(a)",
                rows(&["1|2", "3|4"]),
                None,
            ),
            (
                "SELECT x.a, nextval('fo.q') FROM (SELECT a FROM (SELECT nextval('fo.q') AS a FROM generate_series(1, 2)) z) x",
                rows(&["1|2", "3|4"]),
                None,
            ),
            (
                "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a FROM generate_series(1, 2)) x WHERE x.a > 0",
                rows(&["1|2", "3|4"]),
                None,
            ),
            (
                "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a FROM fo.src) x WHERE x.a % 2 = 1",
                rows(&["1|2", "3|4", "5|6", "7|8"]),
                None,
            ),
            (
                "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a FROM fo.src WHERE k < 3) x",
                rows(&["1|2", "3|4"]),
                None,
            ),
            // The subquery's own cut, its window and its sort on what draws nothing read as they
            // come; its sort on what draws, its DISTINCT and its grouping make it whole first.
            (
                "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a FROM generate_series(1, 3) LIMIT 2) x",
                rows(&["1|2", "3|4"]),
                None,
            ),
            (
                "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a, row_number() OVER () FROM generate_series(1, 2)) x",
                rows(&["1|2", "3|4"]),
                None,
            ),
            (
                "SELECT x.k, x.a, nextval('fo.q') FROM (SELECT k, nextval('fo.q') AS a FROM fo.src ORDER BY k) x",
                rows(&["1|1|2", "2|3|4", "3|5|6", "4|7|8"]),
                None,
            ),
            (
                "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a FROM generate_series(1, 2) ORDER BY 1 DESC) x",
                rows(&["2|3", "1|4"]),
                None,
            ),
            (
                "SELECT x.a, nextval('fo.q') FROM (SELECT DISTINCT nextval('fo.q') AS a FROM generate_series(1, 2)) x ORDER BY 1",
                rows(&["1|3", "2|4"]),
                None,
            ),
            // Sorted around it, the query's draws come after the sort.
            (
                "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a FROM generate_series(1, 2)) x ORDER BY x.a DESC",
                rows(&["2|3", "1|4"]),
                None,
            ),
            (
                "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a, k FROM fo.src) x ORDER BY x.k",
                rows(&["1|5", "2|6", "3|7", "4|8"]),
                None,
            ),
            (
                "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a FROM generate_series(1, 2)) x GROUP BY x.a ORDER BY 1",
                rows(&["1|3", "2|4"]),
                None,
            ),
            // A cut around it reads none of its rows past the last it keeps; its OFFSET's rows are
            // made, the query's draws with them.
            (
                "SELECT x.a FROM (SELECT nextval('fo.q') AS a FROM fo.src) x LIMIT 2",
                rows(&["1", "2"]),
                Some("2"),
            ),
            (
                "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a FROM generate_series(1, 2)) x LIMIT 1",
                rows(&["1|2"]),
                Some("2"),
            ),
            (
                "SELECT x.a FROM (SELECT nextval('fo.q') AS a FROM fo.src) x WHERE x.a > 2 LIMIT 1",
                rows(&["3"]),
                Some("3"),
            ),
            (
                "SELECT y.a FROM (SELECT x.a FROM (SELECT nextval('fo.q') AS a FROM fo.src) x LIMIT 3) y LIMIT 1",
                rows(&["1"]),
                Some("1"),
            ),
            (
                "SELECT count(*) FROM (SELECT nextval('fo.q') AS a FROM fo.src LIMIT 2) x",
                rows(&["2"]),
                Some("2"),
            ),
            (
                "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a FROM fo.src) x LIMIT 3 OFFSET 1",
                rows(&["3|4", "5|6", "7|8"]),
                Some("8"),
            ),
        ],
    );
    each(
        &mut w,
        &[
            ("SELECT setseed(0.5)", rows(&[""])),
            (
                "SELECT round(x.r::numeric, 6), round(random()::numeric, 6) FROM (SELECT random() AS r FROM generate_series(1, 2)) x",
                rows(&["0.985168|0.825302", "0.129746|0.163563"]),
            ),
            // A row past the cut is never made.
            ("SELECT x.a FROM (SELECT 1/(k - 2) AS a FROM fo.src) x WHERE random() >= 0 LIMIT 1", rows(&["-1"])),
            ("SELECT x.a, x.k FROM (SELECT k, 1/(k - 2) AS a FROM fo.src) x WHERE random() >= 0 LIMIT 1", rows(&["-1|1"])),
            ("SELECT x FROM (SELECT k, 1/(k - 2) AS x, random() AS r FROM fo.src) q LIMIT 1", rows(&["-1"])),
            ("SELECT x FROM (SELECT k, 1/(k - 2) AS x FROM fo.src LIMIT 3) q LIMIT 1", rows(&["-1"])),
            ("SELECT x FROM (SELECT DISTINCT k, 1/(k - 2) AS x FROM fo.src) q LIMIT 1", zero()),
        ],
    );
}

#[test]
fn an_insert_s_derived_table_takes_turns_with_the_defaults_it_draws() {
    let mut w = snail("inserted");
    w.execute("CREATE TABLE fo.t (id bigint DEFAULT nextval('fo.q') PRIMARY KEY, b bigint, k integer)")
        .unwrap();
    let mut asked = Vec::new();
    for (sql, want) in [
        (
            "INSERT INTO fo.t (b, k) SELECT q.n, q.k FROM (SELECT nextval('fo.q') AS n, k FROM fo.src ORDER BY k) q",
            &["2|1|1", "4|3|2", "6|5|3", "8|7|4"][..],
        ),
        (
            "INSERT INTO fo.t (b, k) SELECT q.n, q.k FROM (SELECT nextval('fo.q') AS n, k FROM fo.src) q WHERE q.k > 2",
            &["2|1|3", "4|3|4"],
        ),
        (
            "INSERT INTO fo.t (b, k) SELECT q.n, nextval('fo.q') FROM (SELECT nextval('fo.q') AS n FROM generate_series(1, 2)) q",
            &["3|1|2", "6|4|5"],
        ),
    ] {
        asked.push((RESTART, rows(&["1"])));
        asked.push((sql, rows(&[])));
        asked.push(("SELECT * FROM fo.t ORDER BY id", rows(want)));
        asked.push(("DELETE FROM fo.t", rows(&[])));
    }
    each(&mut w, &asked);
}

#[test]
fn a_union_all_s_arms_past_its_reader_s_cut_are_never_read() {
    let mut w = snail("union");
    drawn(
        &mut w,
        &[
            ("SELECT nextval('fo.q') UNION ALL SELECT nextval('fo.q') LIMIT 1", rows(&["1"]), Some("1")),
            (
                "SELECT nextval('fo.q') FROM generate_series(1, 3) UNION ALL SELECT nextval('fo.q') FROM generate_series(1, 3) LIMIT 2",
                rows(&["1", "2"]),
                Some("2"),
            ),
            ("SELECT * FROM (SELECT nextval('fo.q') UNION ALL SELECT nextval('fo.q')) x LIMIT 1", rows(&["1"]), Some("1")),
            (
                "SELECT nextval('fo.q') UNION ALL SELECT nextval('fo.q') UNION ALL SELECT nextval('fo.q') LIMIT 2",
                rows(&["1", "2"]),
                Some("2"),
            ),
            (
                "(SELECT nextval('fo.q') UNION ALL SELECT nextval('fo.q')) UNION ALL SELECT nextval('fo.q') LIMIT 1",
                rows(&["1"]),
                Some("1"),
            ),
            ("SELECT nextval('fo.q') UNION ALL VALUES (nextval('fo.q')) LIMIT 1", rows(&["1"]), Some("1")),
            (
                "SELECT x FROM (SELECT nextval('fo.q') AS x UNION ALL SELECT nextval('fo.q')) s WHERE x > 0 LIMIT 1",
                rows(&["1"]),
                Some("1"),
            ),
            ("SELECT nextval('fo.q') UNION ALL SELECT nextval('fo.q') FETCH FIRST 1 ROW ONLY", rows(&["1"]), Some("1")),
            ("SELECT (SELECT nextval('fo.q') UNION ALL SELECT nextval('fo.q') LIMIT 1)", rows(&["1"]), Some("1")),
            // A cut of none draws none: the session's last draw stands.
            ("SELECT nextval('fo.q') UNION ALL SELECT nextval('fo.q') LIMIT 0", rows(&[]), Some("1")),
            ("SELECT nextval('fo.q') UNION ALL SELECT nextval('fo.q') OFFSET 1 LIMIT 1", rows(&["2"]), Some("2")),
            // The arms beside a draw around them take turns with it.
            (
                "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a FROM generate_series(1, 2) UNION ALL SELECT nextval('fo.q') FROM generate_series(1, 2)) x",
                rows(&["1|2", "3|4", "5|6", "7|8"]),
                None,
            ),
            (
                "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a FROM generate_series(1, 2) UNION ALL SELECT 9) x",
                rows(&["1|2", "3|4", "9|5"]),
                None,
            ),
            // UNION, INTERSECT and a sort read every arm.
            ("SELECT 1 FROM (SELECT nextval('fo.q') UNION SELECT nextval('fo.q') LIMIT 1) x", rows(&["1"]), Some("2")),
            ("SELECT nextval('fo.q') UNION ALL SELECT nextval('fo.q') ORDER BY 1 LIMIT 1", rows(&["1"]), Some("2")),
            ("SELECT nextval('fo.q') INTERSECT ALL SELECT nextval('fo.q') LIMIT 1", rows(&[]), Some("2")),
        ],
    );
    each(
        &mut w,
        &[
            ("SELECT 1/(k - 2) FROM fo.src WHERE k = 1 UNION ALL SELECT 1/(k - 2) FROM fo.src LIMIT 1", rows(&["-1"])),
            ("SELECT k FROM fo.src UNION ALL SELECT 1/(k - 2) FROM fo.src LIMIT 4", rows(&["1", "2", "3", "4"])),
            ("SELECT k FROM fo.src UNION ALL SELECT 1/(k - 2) FROM fo.src LIMIT 5", rows(&["1", "2", "3", "4", "-1"])),
            ("SELECT k FROM fo.src WHERE k < 3 UNION ALL SELECT k FROM fo.src WHERE 1/(k - 2) > 0 LIMIT 2", rows(&["1", "2"])),
            (
                "SELECT x.a FROM (SELECT 1/(k - 2) AS a FROM fo.src WHERE k = 1 UNION ALL SELECT 1/(k - 2) FROM fo.src) x LIMIT 1",
                rows(&["-1"]),
            ),
            // Each arm's rows read in the operation's types as they come.
            (
                "SELECT x / 2 FROM (SELECT 3 AS x UNION ALL SELECT 2.5) s LIMIT 2",
                rows(&["1.5000000000000000", "1.25000000000000000000"]),
            ),
        ],
    );
}

// A GROUP BY expression that draws is drawn once a row, below the fold: the select list's item it
// names, or that writes it alike, reads its value, as do HAVING and ORDER BY, and two items it names
// apart are each drawn.
#[test]
fn a_grouped_draw_is_made_once_a_row_and_read_where_it_is_written_alike() {
    let mut w = snail("grouped");
    let each_once = || rows(&["1|1", "2|1", "3|1", "4|1"]);
    drawn(
        &mut w,
        &[
            (
                "SELECT nextval('fo.q') AS a, count(*) FROM generate_series(1, 2) GROUP BY 1 ORDER BY 1",
                rows(&["1|1", "2|1"]),
                Some("2"),
            ),
            ("SELECT nextval('fo.q') AS a, count(*) FROM fo.src GROUP BY 1 ORDER BY 1", each_once(), Some("4")),
            ("SELECT nextval('fo.q') AS a, count(*) FROM fo.src GROUP BY a ORDER BY 1", each_once(), Some("4")),
            (
                "SELECT nextval('fo.q') AS a, count(*) FROM fo.src GROUP BY nextval('fo.q') ORDER BY 1",
                each_once(),
                Some("4"),
            ),
            (
                "SELECT nextval('fo.q') + 0 AS a, count(*) FROM fo.src GROUP BY nextval('fo.q') ORDER BY 1",
                each_once(),
                Some("4"),
            ),
            (
                "SELECT fo.fu(nextval('fo.q')::integer, 0) AS a, count(*) FROM fo.src GROUP BY 1 ORDER BY 1",
                each_once(),
                Some("4"),
            ),
            (
                "SELECT nextval('fo.q') AS a, sum(v) FROM fo.src GROUP BY a ORDER BY 1",
                rows(&["1|10", "2|20", "3|30", "4|40"]),
                Some("4"),
            ),
            (
                "SELECT nextval('fo.q') % 2 AS a, count(*) FROM fo.src GROUP BY 1 ORDER BY 1",
                rows(&["0|2", "1|2"]),
                Some("4"),
            ),
            (
                "SELECT nextval('fo.q') AS a, sum(k) FROM fo.src GROUP BY 1, k % 2 ORDER BY 1",
                rows(&["1|1", "2|2", "3|3", "4|4"]),
                Some("4"),
            ),
            (
                "SELECT nextval('fo.q') AS a, k, count(*) FROM fo.src GROUP BY 1, 2 ORDER BY 2",
                rows(&["1|1|1", "2|2|1", "3|3|1", "4|4|1"]),
                Some("4"),
            ),
            // HAVING and ORDER BY read the key they write alike.
            (
                "SELECT nextval('fo.q') AS a, count(*) FROM fo.src GROUP BY 1 HAVING nextval('fo.q') % 2 = 0 ORDER BY 1",
                rows(&["2|1", "4|1"]),
                Some("4"),
            ),
            (
                "SELECT count(*) FROM fo.src GROUP BY nextval('fo.q') ORDER BY nextval('fo.q') DESC",
                rows(&["1", "1", "1", "1"]),
                Some("4"),
            ),
            (
                "SELECT nextval('fo.q') AS a, count(*) FROM fo.src GROUP BY 1 ORDER BY 1 DESC LIMIT 2",
                rows(&["4|1", "3|1"]),
                Some("4"),
            ),
            // Two items written alike: each its own key where GROUP BY names both, one read by the
            // other where it names one or writes them.
            (
                "SELECT nextval('fo.q') AS a, nextval('fo.q') AS b, count(*) FROM fo.src GROUP BY 1, 2 ORDER BY 1",
                rows(&["1|2|1", "3|4|1", "5|6|1", "7|8|1"]),
                Some("8"),
            ),
            (
                "SELECT nextval('fo.q') AS a, nextval('fo.q') + 0 AS b, count(*) FROM fo.src GROUP BY 1, 2 ORDER BY 1",
                rows(&["1|2|1", "3|4|1", "5|6|1", "7|8|1"]),
                Some("8"),
            ),
            (
                "SELECT nextval('fo.q') AS a, nextval('fo.q') AS b, count(*) FROM fo.src GROUP BY 2 ORDER BY 1",
                rows(&["1|1|1", "2|2|1", "3|3|1", "4|4|1"]),
                Some("4"),
            ),
            (
                "SELECT nextval('fo.q') AS a, nextval('fo.q') AS b, count(*) FROM fo.src \
                 GROUP BY nextval('fo.q'), nextval('fo.q') ORDER BY 1",
                rows(&["1|1|1", "2|2|1", "3|3|1", "4|4|1"]),
                Some("4"),
            ),
            (
                "SELECT count(*) FROM fo.src GROUP BY nextval('fo.q'), nextval('fo.q')",
                rows(&["1", "1", "1", "1"]),
                Some("4"),
            ),
            (
                "SELECT nextval('fo.q') AS a, count(*) FROM fo.src GROUP BY nextval('fo.q'), 1 ORDER BY 1",
                each_once(),
                Some("4"),
            ),
            (
                "SELECT nextval('fo.q') AS a, count(*) FROM fo.src GROUP BY 1, nextval('fo.q') ORDER BY 1",
                each_once(),
                Some("4"),
            ),
            (
                "SELECT nextval('fo.q') AS a, count(*), nextval('fo.q') AS b FROM fo.src GROUP BY 1 ORDER BY 1",
                rows(&["1|1|1", "2|1|2", "3|1|3", "4|1|4"]),
                Some("4"),
            ),
            (
                "SELECT nextval('fo.q') AS a, count(*) FROM fo.src GROUP BY GROUPING SETS ((1), ()) ORDER BY 1",
                rows(&["1|1", "2|1", "3|1", "4|1", "|4"]),
                Some("4"),
            ),
            (
                "SELECT nextval('fo.q') AS a, count(*) FROM fo.src GROUP BY ROLLUP (1) ORDER BY 1",
                rows(&["1|1", "2|1", "3|1", "4|1", "|4"]),
                Some("4"),
            ),
            (
                "SELECT x.a, x.n FROM (SELECT nextval('fo.q') AS a, count(*) AS n FROM fo.src GROUP BY 1) x ORDER BY 1",
                each_once(),
                Some("4"),
            ),
        ],
    );
}

// A derived table that draws, beside other relations, drives them as it comes: theirs read first,
// each of its rows met with them and the query's select list made before its next.
#[test]
fn a_derived_table_beside_other_relations_drives_them_as_it_comes() {
    let mut w = snail("beside");
    let two = || rows(&["1|2", "3|4"]);
    let keyed = || rows(&["1|1|2", "3|2|4", "5|3|6", "7|4|8"]);
    const X: &str = "(SELECT nextval('fo.q') AS a FROM generate_series(1, 2)) x";
    const G: &str = "(SELECT nextval('fo.q') AS a, g FROM generate_series(1, 4) g) x";
    let asked: Vec<(String, Outcome, Option<&str>)> = vec![
        (format!("SELECT x.a, nextval('fo.q') FROM {X}, fo.src s WHERE s.k = 1"), two(), Some("4")),
        (format!("SELECT x.a, nextval('fo.q') FROM fo.src s, {X} WHERE s.k = 1"), two(), Some("4")),
        (format!("SELECT x.a, nextval('fo.q') FROM {X} JOIN fo.src s ON s.k = 1"), two(), Some("4")),
        (format!("SELECT x.a, nextval('fo.q') FROM {X} CROSS JOIN fo.src s WHERE s.k = 1"), two(), Some("4")),
        (format!("SELECT x.a, nextval('fo.q') FROM {X}, generate_series(1, 1) g"), two(), Some("4")),
        (format!("SELECT x.a, nextval('fo.q') FROM {X}, (VALUES (1)) v(z)"), two(), Some("4")),
        (format!("SELECT x.a, s.k, nextval('fo.q') FROM {G} JOIN fo.src s ON s.k = x.g"), keyed(), Some("8")),
        (format!("SELECT x.a, s.k, nextval('fo.q') FROM fo.src s JOIN {G} ON s.k = x.g"), keyed(), Some("8")),
        (format!("SELECT x.a, s.k, nextval('fo.q') FROM {G}, fo.src s WHERE s.k = x.g"), keyed(), Some("8")),
        (format!("SELECT x.a, s.k, nextval('fo.q') FROM fo.src s, {G} WHERE s.k = x.g"), keyed(), Some("8")),
        (
            "SELECT x.a, s.k, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a, g FROM generate_series(1, 5) g) x \
             LEFT JOIN fo.src s ON s.k = x.g"
                .into(),
            rows(&["1|1|2", "3|2|4", "5|3|6", "7|4|8", "9||10"]),
            Some("10"),
        ),
        (
            format!("SELECT x.a, s.k, t.v, nextval('fo.q') FROM {G} JOIN fo.src s ON s.k = x.g JOIN fo.src t ON t.k = s.k"),
            rows(&["1|1|10|2", "3|2|20|4", "5|3|30|6", "7|4|40|8"]),
            Some("8"),
        ),
        (
            "SELECT x.a, s.k, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a, k FROM fo.src) x JOIN fo.src s ON s.k = x.k"
                .into(),
            keyed(),
            Some("8"),
        ),
        (
            "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a FROM fo.src) x CROSS JOIN fo.src s WHERE s.k = 2"
                .into(),
            rows(&["1|2", "3|4", "5|6", "7|8"]),
            Some("8"),
        ),
        // A cut stops it at the row it cuts.
        (format!("SELECT x.a, s.k FROM {X}, fo.src s WHERE s.k = 1 LIMIT 1"), rows(&["1|1"]), Some("1")),
        (format!("SELECT x.a, s.k FROM {G} JOIN fo.src s ON s.k = x.g LIMIT 2"), rows(&["1|1", "2|2"]), Some("2")),
        (
            "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a FROM fo.src) x, fo.src s WHERE s.k = 2 LIMIT 2"
                .into(),
            two(),
            Some("4"),
        ),
    ];
    let asked: Vec<(&str, Outcome, Option<&str>)> =
        asked.iter().map(|(q, o, n)| (q.as_str(), o.clone(), *n)).collect();
    drawn(&mut w, &asked);
}

// A condition of the query around a subquery it reads alone that may draw and names no column is
// the subquery's, read before what it makes of each row, where it returns each row of its FROM once,
// unfolded and uncut; around one that cuts, windows or folds, the query's own.
#[test]
fn a_drawing_condition_naming_no_column_is_read_by_the_subquery() {
    let mut w = snail("pushed");
    let pushed = || rows(&["2|3", "5|6"]);
    let kept = || rows(&["1|3", "4|6"]);
    const X: &str = "(SELECT nextval('fo.q') AS a FROM generate_series(1, 2)";
    let asked: Vec<(String, Outcome, Option<&str>)> = vec![
        (format!("SELECT x.a, nextval('fo.q') FROM {X}) x WHERE nextval('fo.q') > 0"), pushed(), Some("6")),
        (
            "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a FROM fo.src) x WHERE nextval('fo.q') > 0"
                .into(),
            rows(&["2|3", "5|6", "8|9", "11|12"]),
            Some("12"),
        ),
        (
            "SELECT x.a FROM (SELECT nextval('fo.q') AS a FROM fo.src) x WHERE nextval('fo.q') % 3 <> 0".into(),
            rows(&["2", "5"]),
            Some("6"),
        ),
        (
            "SELECT x.k, x.a FROM (SELECT k, nextval('fo.q') AS a FROM fo.src) x WHERE nextval('fo.q') % 2 = 0"
                .into(),
            rows(&["2|3", "3|5", "4|7"]),
            Some("7"),
        ),
        (
            "SELECT x.k FROM (SELECT k FROM fo.src) x WHERE nextval('fo.q') % 2 = 0".into(),
            rows(&["2", "4"]),
            Some("4"),
        ),
        (
            "SELECT x.k, x.a FROM (SELECT k, nextval('fo.q') AS a FROM fo.src WHERE k > 1) x WHERE nextval('fo.q') > 0"
                .into(),
            rows(&["2|2", "3|4", "4|6"]),
            Some("6"),
        ),
        (
            "SELECT x.k, x.a FROM (SELECT k, nextval('fo.q') AS a FROM fo.src) x WHERE x.k > 1 AND nextval('fo.q') > 0"
                .into(),
            rows(&["2|2", "3|4", "4|6"]),
            Some("6"),
        ),
        // The rest of the condition read first.
        (
            "SELECT x.g, x.a FROM (SELECT g, nextval('fo.q') AS a FROM generate_series(1, 4) g) x \
             WHERE x.g > 1 AND nextval('fo.q') > 0"
                .into(),
            rows(&["2|2", "3|4", "4|6"]),
            Some("6"),
        ),
        (
            "SELECT x.g, x.a FROM (SELECT g, nextval('fo.q') AS a FROM generate_series(1, 4) g) x \
             WHERE nextval('fo.q') > 0 AND x.g > 1"
                .into(),
            rows(&["2|2", "3|4", "4|6"]),
            Some("6"),
        ),
        (
            "SELECT x.k, x.a FROM (SELECT k, v, nextval('fo.q') AS a FROM fo.src) x WHERE x.v > 10 AND nextval('fo.q') > 0"
                .into(),
            rows(&["2|2", "3|4", "4|6"]),
            Some("6"),
        ),
        (
            format!("SELECT x.a, nextval('fo.q') FROM {X} ORDER BY 1 DESC) x WHERE nextval('fo.q') > 0"),
            rows(&["4|5", "2|6"]),
            Some("6"),
        ),
        (
            format!("SELECT x.a, nextval('fo.q') FROM (SELECT x.a FROM {X}) x) x WHERE nextval('fo.q') > 0"),
            pushed(),
            Some("6"),
        ),
        (format!("SELECT x.a, nextval('fo.q') FROM {X}) x WHERE random() >= 0"), rows(&["1|2", "3|4"]), Some("4")),
        (format!("SELECT x.a, nextval('fo.q') FROM {X}) x WHERE nextval('fo.q') > 0 LIMIT 1"), rows(&["2|3"]), Some("3")),
        // Kept around a subquery that cuts or windows, a WITH query, and where it names a column.
        (format!("SELECT x.a, nextval('fo.q') FROM {X} LIMIT 5) x WHERE nextval('fo.q') > 0"), kept(), Some("6")),
        (format!("SELECT x.a, nextval('fo.q') FROM {X} OFFSET 0) x WHERE nextval('fo.q') > 0"), kept(), Some("6")),
        (
            "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a, row_number() OVER () FROM generate_series(1, 2)) x \
             WHERE nextval('fo.q') > 0"
                .into(),
            kept(),
            Some("6"),
        ),
        (
            "WITH x AS (SELECT nextval('fo.q') AS a FROM generate_series(1, 2)) SELECT x.a, nextval('fo.q') FROM x \
             WHERE nextval('fo.q') > 0"
                .into(),
            kept(),
            Some("6"),
        ),
        (format!("SELECT x.a, nextval('fo.q') FROM {X}) x WHERE nextval('fo.q') > 0 OR x.a > 0"), kept(), Some("6")),
    ];
    let asked: Vec<(&str, Outcome, Option<&str>)> =
        asked.iter().map(|(q, o, n)| (q.as_str(), o.clone(), *n)).collect();
    drawn(&mut w, &asked);
}

#[test]
fn a_drawing_condition_moves_into_a_set_operation_s_arms_and_a_grouped_subquery_s_having() {
    let mut w = snail("arms");
    const GS: &str = "SELECT nextval('fo.q') AS a FROM generate_series(1, 2)";
    let asked: Vec<(String, Outcome, Option<&str>)> = vec![
        // Into each arm of a set operation with no EXCEPT among them, an arm that groups taking it
        // as HAVING.
        (
            format!("SELECT x.a, nextval('fo.q') FROM ({GS} UNION ALL SELECT 9) x WHERE nextval('fo.q') > 0"),
            rows(&["2|3", "5|6", "9|8"]),
            Some("8"),
        ),
        (
            format!(
                "SELECT x.a, nextval('fo.q') FROM ({GS} UNION ALL SELECT 9 UNION ALL SELECT k FROM fo.src \
                 WHERE k = 4) x WHERE nextval('fo.q') > 0"
            ),
            rows(&["2|3", "5|6", "9|8", "4|10"]),
            Some("10"),
        ),
        (
            "SELECT x.a, nextval('fo.q') FROM (SELECT k AS a FROM fo.src WHERE k < 3 UNION ALL SELECT 9) x \
             WHERE nextval('fo.q') > 0"
                .into(),
            rows(&["1|2", "2|4", "9|6"]),
            Some("6"),
        ),
        (
            "SELECT x.a, nextval('fo.q') FROM (SELECT k AS a FROM fo.src UNION ALL SELECT 9) x \
             WHERE x.a > 2 AND nextval('fo.q') > 0"
                .into(),
            rows(&["3|2", "4|4", "9|6"]),
            Some("6"),
        ),
        (
            format!("SELECT x.a, nextval('fo.q') FROM ({GS} UNION ALL SELECT 9) x WHERE x.a > 2 AND nextval('fo.q') > 0"),
            rows(&["4|5", "9|7"]),
            Some("7"),
        ),
        (
            format!("SELECT x.a FROM ({GS} UNION ALL SELECT 9) x WHERE nextval('fo.q') > 0 LIMIT 1"),
            rows(&["2"]),
            Some("2"),
        ),
        (
            format!("SELECT x.a, nextval('fo.q') FROM ({GS} UNION SELECT 9) x WHERE nextval('fo.q') > 0"),
            rows(&["2|6", "4|7", "9|8"]),
            Some("8"),
        ),
        (
            format!(
                "SELECT x.a, nextval('fo.q') FROM ({GS} UNION ALL SELECT max(k) FROM fo.src) x \
                 WHERE nextval('fo.q') > 0"
            ),
            rows(&["2|3", "5|6", "4|8"]),
            Some("8"),
        ),
        (
            format!(
                "SELECT x.a, nextval('fo.q') FROM ({GS} UNION ALL SELECT max(k) FROM fo.src \
                 GROUP BY v % 2) x WHERE nextval('fo.q') > 0"
            ),
            rows(&["2|3", "5|6", "4|8"]),
            Some("8"),
        ),
        // Kept around an EXCEPT, an arm with a cut of its own, or one returning each row once.
        (
            format!("SELECT x.a, nextval('fo.q') FROM ({GS} EXCEPT SELECT 9) x WHERE nextval('fo.q') > 0"),
            rows(&["1|4", "2|6"]),
            Some("6"),
        ),
        (
            format!("SELECT x.a, nextval('fo.q') FROM ({GS} UNION ALL (SELECT 9 LIMIT 1)) x WHERE nextval('fo.q') > 0"),
            rows(&["1|3", "4|6", "9|8"]),
            Some("8"),
        ),
        (
            "SELECT x.a, nextval('fo.q') FROM (SELECT DISTINCT nextval('fo.q') AS a FROM generate_series(1, 2) \
             UNION ALL SELECT 9) x WHERE nextval('fo.q') > 0"
                .into(),
            rows(&["1|4", "2|6", "9|8"]),
            Some("8"),
        ),
        // Into a grouped subquery's HAVING where each draw is a key written alike, read as the key.
        (
            "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a, count(*) FROM \
             generate_series(1, 2) GROUP BY 1) x WHERE nextval('fo.q') > 0"
                .into(),
            rows(&["1|3", "2|4"]),
            Some("4"),
        ),
        (
            "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a, count(*) FROM \
             generate_series(1, 2) GROUP BY 1) x WHERE nextval('fo.q') > 0 AND x.a > 0"
                .into(),
            rows(&["1|3", "2|4"]),
            Some("4"),
        ),
        (
            "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a, count(*) FROM \
             generate_series(1, 2) GROUP BY 1) x WHERE nextval('fo.q') > 0 AND nextval('fo.q') > 0"
                .into(),
            rows(&["1|3", "2|4"]),
            Some("4"),
        ),
        (
            "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') % 2 AS a, count(*) FROM fo.src \
             GROUP BY 1) x WHERE nextval('fo.q') % 2 > 0"
                .into(),
            rows(&["1|5"]),
            Some("5"),
        ),
        (
            "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a, count(*) FROM \
             generate_series(1, 2) GROUP BY 1) x WHERE nextval('fo.q') + 0 > 0"
                .into(),
            rows(&["1|3", "2|4"]),
            Some("4"),
        ),
    ];
    let asked: Vec<(&str, Outcome, Option<&str>)> =
        asked.iter().map(|(q, o, n)| (q.as_str(), o.clone(), *n)).collect();
    drawn(&mut w, &asked);
}

#[test]
fn a_derived_table_past_the_room_drives_the_side_read_back_for_each_of_its_rows() {
    let path = tmp("pulled-past-room.snail");
    let ddl = "CREATE SCHEMA fo; CREATE TABLE fo.big (k integer NOT NULL, v integer, PRIMARY KEY (k)); \
               CREATE SEQUENCE fo.q;";
    write(&path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO fo.big SELECT g, g * 10 FROM generate_series(1, 20000) g")
        .unwrap();
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("pulled-past-room");
    let _ = std::fs::create_dir_all(&dir);
    w.size_rounds(Sizes::of(65_536).in_dir(&dir));
    const X: &str = "(SELECT g, nextval('fo.q') AS a FROM generate_series(1, 4) g) x";
    let asked: Vec<(String, Outcome, Option<&str>)> = vec![
        (
            format!("SELECT x.g, x.a, nextval('fo.q') FROM {X} JOIN fo.big s ON s.k = x.g"),
            rows(&["1|1|2", "2|3|4", "3|5|6", "4|7|8"]),
            Some("8"),
        ),
        (
            format!("SELECT x.g, x.a, nextval('fo.q') FROM {X} LEFT JOIN fo.big s ON s.k = x.g * 10000"),
            rows(&["1|1|2", "2|3|4", "3|5|6", "4|7|8"]),
            Some("8"),
        ),
        (
            "SELECT x.g, x.a, s.v, nextval('fo.q') FROM (SELECT g, nextval('fo.q') AS a FROM \
             generate_series(1, 3) g) x, fo.big s WHERE s.k = x.g + 100"
                .into(),
            rows(&["1|1|1010|2", "2|3|1020|4", "3|5|1030|6"]),
            Some("6"),
        ),
        (
            format!("SELECT x.g, x.a, nextval('fo.q') FROM {X} JOIN fo.big s ON s.k = x.g LIMIT 2"),
            rows(&["1|1|2", "2|3|4"]),
            Some("4"),
        ),
    ];
    let asked: Vec<(&str, Outcome, Option<&str>)> =
        asked.iter().map(|(q, o, n)| (q.as_str(), o.clone(), *n)).collect();
    drawn(&mut w, &asked);
    // The held side was past the room: written, and read back for each row of the step.
    let (_, round) = w
        .ask(&format!("SELECT x.g, s.v FROM {X} JOIN fo.big s ON s.k = x.g"), None)
        .unwrap();
    assert!(round.spill_pages_written > 0, "{round:?}");
    assert!(round.spill_pages_read >= 4 * round.spill_pages_written, "{round:?}");
}

// An EXISTS no row asking it reads into reads its query's rows only until the first: a UNION ALL's
// arms past it never run, and a WHERE that draws is read no further.
#[test]
fn an_exists_read_once_reads_its_rows_only_until_the_first() {
    let mut w = snail("exists");
    const ARMS: &str = "SELECT nextval('fo.q') UNION ALL SELECT nextval('fo.q')";
    let asked: Vec<(String, Outcome, Option<&str>)> = vec![
        (format!("SELECT EXISTS ({ARMS})"), rows(&["t"]), Some("1")),
        (format!("SELECT NOT EXISTS ({ARMS})"), rows(&["f"]), Some("1")),
        (format!("SELECT EXISTS ({ARMS} LIMIT 5)"), rows(&["t"]), Some("1")),
        (format!("SELECT 1 WHERE EXISTS ({ARMS})"), rows(&["1"]), Some("1")),
        (format!("SELECT k FROM fo.src WHERE EXISTS ({ARMS})"), rows(&["1", "2", "3", "4"]), Some("1")),
        (format!("SELECT k FROM fo.src WHERE k < 3 AND EXISTS ({ARMS})"), rows(&["1", "2"]), Some("1")),
        (
            "SELECT EXISTS (SELECT nextval('fo.q') FROM generate_series(1, 3) UNION ALL SELECT nextval('fo.q'))".into(),
            rows(&["t"]),
            Some("1"),
        ),
        (
            "SELECT EXISTS (SELECT 1 WHERE false UNION ALL SELECT nextval('fo.q') UNION ALL SELECT nextval('fo.q'))"
                .into(),
            rows(&["t"]),
            Some("1"),
        ),
        (
            "SELECT EXISTS (SELECT x.a FROM (SELECT nextval('fo.q') AS a FROM fo.src) x)".into(),
            rows(&["t"]),
            Some("1"),
        ),
        ("SELECT EXISTS (SELECT 1 FROM fo.src WHERE nextval('fo.q') > 2)".into(), rows(&["t"]), Some("3")),
        ("SELECT NOT EXISTS (SELECT 1 FROM fo.src WHERE nextval('fo.q') > 2)".into(), rows(&["f"]), Some("3")),
        ("SELECT EXISTS (SELECT 1 FROM fo.src WHERE nextval('fo.q') > 9)".into(), rows(&["f"]), Some("4")),
        ("SELECT EXISTS (SELECT nextval('fo.q') FROM fo.src OFFSET 2)".into(), rows(&["t"]), Some("3")),
        ("SELECT EXISTS (SELECT nextval('fo.q') OFFSET 1)".into(), rows(&["f"]), Some("1")),
        // UNION reads every arm; a cut of none, and a select list EXISTS never makes, draw none.
        (
            "SELECT EXISTS (SELECT nextval('fo.q') UNION SELECT nextval('fo.q'))".into(),
            rows(&["t"]),
            Some("2"),
        ),
        ("SELECT EXISTS (SELECT nextval('fo.q') LIMIT 0)".into(), rows(&["f"]), None),
        ("SELECT EXISTS (SELECT nextval('fo.q') FROM fo.src)".into(), rows(&["t"]), None),
    ];
    let asked: Vec<(&str, Outcome, Option<&str>)> =
        asked.iter().map(|(q, o, n)| (q.as_str(), o.clone(), *n)).collect();
    drawn(&mut w, &asked);
}

#[test]
fn a_subquery_reading_its_row_that_draws_is_made_for_each_row_as_its_place_reads_it() {
    let mut w = snail("each-row");
    w.execute("CREATE TABLE fo.t (a integer NOT NULL, b integer NOT NULL, PRIMARY KEY (a, b))")
        .unwrap();
    w.execute("INSERT INTO fo.t VALUES (1, 1), (1, 2), (2, 1), (3, 3), (5, 1)")
        .unwrap();
    const ARMS: &str = "SELECT nextval('fo.q') + s.k UNION ALL SELECT nextval('fo.q')";
    const ALL: [&str; 4] = ["1", "2", "3", "4"];
    let asked: Vec<(String, Outcome, Option<&str>)> = vec![
        // An EXISTS to its first row, for each row.
        (format!("SELECT k FROM fo.src s WHERE EXISTS ({ARMS})"), rows(&ALL), Some("4")),
        (
            format!("SELECT k, EXISTS ({ARMS}) FROM fo.src s"),
            rows(&["1|t", "2|t", "3|t", "4|t"]),
            Some("4"),
        ),
        (format!("SELECT k FROM fo.src s WHERE NOT EXISTS ({ARMS})"), rows(&[]), Some("4")),
        (format!("SELECT k FROM fo.src s WHERE EXISTS ({ARMS} LIMIT 5)"), rows(&ALL), Some("4")),
        (format!("SELECT k FROM fo.src s WHERE EXISTS ({ARMS} OFFSET 1)"), rows(&ALL), Some("8")),
        (format!("SELECT k FROM fo.src s WHERE k < 3 AND EXISTS ({ARMS})"), rows(&["1", "2"]), Some("2")),
        (
            format!("SELECT k, nextval('fo.q') FROM fo.src s WHERE EXISTS ({ARMS})"),
            rows(&["1|2", "2|4", "3|6", "4|8"]),
            Some("8"),
        ),
        (
            format!("SELECT k FROM fo.src s WHERE EXISTS ({ARMS}) ORDER BY k DESC"),
            rows(&["4", "3", "2", "1"]),
            Some("4"),
        ),
        (format!("SELECT k FROM fo.src s WHERE EXISTS ({ARMS}) LIMIT 2"), rows(&["1", "2"]), Some("2")),
        // Its rows asking taken as they come, a derived table's draws taking turns with its own.
        (
            "SELECT x.a FROM (SELECT nextval('fo.q') AS a FROM generate_series(1, 2)) x WHERE EXISTS (SELECT nextval('fo.q') + x.a UNION ALL SELECT nextval('fo.q'))".into(),
            rows(&["1", "3"]),
            Some("4"),
        ),
        (
            "SELECT x.a, EXISTS (SELECT nextval('fo.q') + x.a UNION ALL SELECT nextval('fo.q')) FROM (SELECT nextval('fo.q') AS a FROM generate_series(1, 2)) x".into(),
            rows(&["1|t", "3|t"]),
            Some("4"),
        ),
        (format!("SELECT count(*) FROM fo.src s WHERE EXISTS ({ARMS})"), rows(&["4"]), Some("4")),
        (
            "SELECT k FROM fo.src s WHERE EXISTS (SELECT 1 FROM (SELECT nextval('fo.q') + s.k AS x UNION ALL SELECT nextval('fo.q')) u)".into(),
            rows(&ALL),
            Some("4"),
        ),
        (
            "SELECT k FROM fo.src s WHERE EXISTS (SELECT 1 FROM fo.src t WHERE t.k >= s.k AND nextval('fo.q') > 0)".into(),
            rows(&ALL),
            Some("4"),
        ),
        (
            "SELECT k FROM fo.src s WHERE EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND nextval('fo.q') > 0)".into(),
            rows(&["1", "2", "3"]),
            Some("3"),
        ),
        (
            "SELECT k FROM fo.src s WHERE NOT EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND nextval('fo.q') > 0)".into(),
            rows(&["4"]),
            Some("3"),
        ),
        (
            "SELECT k, EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND nextval('fo.q') > 0 ORDER BY t.b DESC) FROM fo.src s".into(),
            rows(&["1|t", "2|t", "3|t", "4|f"]),
            Some("3"),
        ),
        (
            format!("SELECT k FROM fo.src s WHERE EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k) AND EXISTS ({ARMS}) ORDER BY k"),
            rows(&["1", "2", "3"]),
            Some("3"),
        ),
        // Each row asks again, though the values it gives were asked before.
        (
            "SELECT t.a, t.b, EXISTS (SELECT nextval('fo.q') + t.a UNION ALL SELECT 1) FROM fo.t t".into(),
            rows(&["1|1|t", "1|2|t", "2|1|t", "3|3|t", "5|1|t"]),
            Some("5"),
        ),
        (
            "SELECT t.a, t.b, (SELECT nextval('fo.q') + t.a) FROM fo.t t".into(),
            rows(&["1|1|2", "1|2|3", "2|1|5", "3|3|7", "5|1|10"]),
            Some("5"),
        ),
        (
            "SELECT a, count(*) FROM fo.t t GROUP BY a HAVING EXISTS (SELECT nextval('fo.q') + t.a UNION ALL SELECT nextval('fo.q')) ORDER BY a".into(),
            rows(&["1|2", "2|1", "3|1", "5|1"]),
            Some("4"),
        ),
        // A scalar subquery to its cut, or its second row.
        (
            format!("SELECT k, ({ARMS} LIMIT 1) FROM fo.src s"),
            rows(&["1|2", "2|4", "3|6", "4|8"]),
            Some("4"),
        ),
        (
            "SELECT k, (SELECT x FROM (SELECT nextval('fo.q') + s.k AS x UNION ALL SELECT nextval('fo.q')) u LIMIT 1) FROM fo.src s".into(),
            rows(&["1|2", "2|4", "3|6", "4|8"]),
            Some("4"),
        ),
        (format!("SELECT k, ({ARMS} LIMIT 1) FROM fo.src s LIMIT 2"), rows(&["1|2", "2|4"]), Some("2")),
        (
            "SELECT t.a, t.b, (SELECT nextval('fo.q') + t.a UNION ALL SELECT 0 LIMIT 1) FROM fo.t t".into(),
            rows(&["1|1|2", "1|2|3", "2|1|5", "3|3|7", "5|1|10"]),
            Some("5"),
        ),
        (
            "SELECT k, (SELECT t.b FROM fo.t t WHERE t.a = s.k AND nextval('fo.q') > 0 LIMIT 1) FROM fo.src s".into(),
            rows(&["1|1", "2|1", "3|3", "4|"]),
            Some("3"),
        ),
        (
            "SELECT k, (SELECT (SELECT nextval('fo.q') + s.k + t.a UNION ALL SELECT 0 LIMIT 1) FROM fo.t t WHERE t.a = s.k LIMIT 1) FROM fo.src s".into(),
            rows(&["1|3", "2|6", "3|9", "4|"]),
            Some("3"),
        ),
        (
            "SELECT k, (SELECT sum(t.b) + nextval('fo.q') FROM fo.t t WHERE t.a = s.k) FROM fo.src s".into(),
            rows(&["1|4", "2|3", "3|6", "4|"]),
            Some("4"),
        ),
        (
            format!("SELECT k, ({ARMS} UNION ALL SELECT nextval('fo.q')) FROM fo.src s"),
            Err((Some("21000"), "more than one row returned by a subquery used as an expression".into())),
            Some("2"),
        ),
        (
            "SELECT k, (SELECT t.b + nextval('fo.q') FROM fo.t t WHERE t.a = s.k) FROM fo.src s".into(),
            Err((Some("21000"), "more than one row returned by a subquery used as an expression".into())),
            Some("2"),
        ),
        // A comparison until a row decides it.
        (
            "SELECT k FROM fo.src s WHERE s.k = ANY (SELECT nextval('fo.q') + s.k - 1 UNION ALL SELECT nextval('fo.q'))".into(),
            rows(&["1"]),
            Some("7"),
        ),
        (
            "SELECT k, s.k = ANY (SELECT nextval('fo.q') + s.k - 1 UNION ALL SELECT nextval('fo.q')) FROM fo.src s".into(),
            rows(&["1|t", "2|f", "3|f", "4|f"]),
            Some("7"),
        ),
        (
            "SELECT k FROM fo.src s WHERE s.k IN (SELECT nextval('fo.q') + s.k - 1 UNION ALL SELECT nextval('fo.q'))".into(),
            rows(&["1"]),
            Some("7"),
        ),
        (
            "SELECT k FROM fo.src s WHERE (s.k, s.v) IN (SELECT nextval('fo.q') + s.k - 1, s.v UNION ALL SELECT nextval('fo.q'), 0)".into(),
            rows(&["1"]),
            Some("7"),
        ),
        (
            "SELECT k FROM fo.src s WHERE s.k > ALL (SELECT nextval('fo.q') - 1 + s.k - s.k UNION ALL SELECT nextval('fo.q'))".into(),
            rows(&[]),
            Some("5"),
        ),
    ];
    let asked: Vec<(&str, Outcome, Option<&str>)> =
        asked.iter().map(|(q, o, n)| (q.as_str(), o.clone(), *n)).collect();
    drawn(&mut w, &asked);
    // A select list an EXISTS never makes draws nothing, nor does a volatile call that draws none.
    each(
        &mut w,
        &[
            (RESTART, rows(&["1"])),
            (
                "SELECT k, EXISTS (SELECT nextval('fo.q') + s.k FROM fo.t t WHERE t.a >= s.k) FROM fo.src s",
                rows(&["1|t", "2|t", "3|t", "4|t"]),
            ),
            (
                "SELECT k FROM fo.src s WHERE EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND fo.fu(t.b, 0) > 0)",
                rows(&["1", "2", "3"]),
            ),
            ("SELECT nextval('fo.q')", rows(&["1"])),
        ],
    );
}

#[test]
fn a_where_s_conjuncts_are_read_the_cheaper_first() {
    let mut w = snail("cheaper");
    let all = || rows(&["2", "3", "4"]);
    drawn(
        &mut w,
        &[
            ("SELECT k FROM fo.src WHERE nextval('fo.q') > 0 AND k > 1", all(), Some("3")),
            ("SELECT k FROM fo.src WHERE k > 1 AND nextval('fo.q') > 0", all(), Some("3")),
            // Alike in cost, in their written order.
            (
                "SELECT k FROM fo.src WHERE nextval('fo.q') > 2 AND nextval('fo.q') > 0",
                rows(&["3", "4"]),
                Some("6"),
            ),
            (
                "SELECT k FROM fo.src WHERE (k::text || 'x') > '2' AND nextval('fo.q') > 0",
                all(),
                Some("4"),
            ),
            (
                "SELECT k FROM fo.src WHERE nextval('fo.q') > 0 AND (k::text || 'x') > '2'",
                all(),
                Some("4"),
            ),
            (
                "SELECT k FROM fo.src WHERE nextval('fo.q') > 0 AND k > 1 AND v > 15",
                all(),
                Some("3"),
            ),
            ("SELECT k FROM fo.src WHERE nextval('fo.q') > 0 AND v > 25", rows(&["3", "4"]), Some("2")),
            ("SELECT k FROM fo.src WHERE 10 / (k - 1) > 0 AND k > 1", all(), None),
            ("SELECT k FROM fo.src WHERE 10 / (4 - k) > 0 AND v < 35", rows(&["1", "2", "3"]), None),
            (
                "SELECT k FROM fo.src WHERE nextval('fo.q') % 2 = 0 AND (v = 10 OR v = 30)",
                rows(&["3"]),
                Some("2"),
            ),
            (
                "SELECT k FROM fo.src WHERE (nextval('fo.q') > 0 AND v > 15) AND k < 4",
                rows(&["2", "3"]),
                Some("2"),
            ),
            (
                "SELECT k FROM fo.src WHERE nextval('fo.q') > 0 AND k IN (2, 3)",
                rows(&["2", "3"]),
                Some("2"),
            ),
            // A function inlined costs what its body does.
            ("SELECT k FROM fo.src WHERE fo.fu(k, 0) > 1 AND nextval('fo.q') > 0", all(), Some("3")),
            ("SELECT k FROM fo.src WHERE nextval('fo.q') > 0 AND fo.fu(k, 0) > 1", all(), Some("3")),
            (
                "SELECT k FROM fo.src WHERE nextval('fo.q') > 0 AND k > 1 ORDER BY k LIMIT 1",
                rows(&["2"]),
                Some("1"),
            ),
            (
                "SELECT count(*) FROM fo.src WHERE nextval('fo.q') > 0 AND k > 2",
                rows(&["2"]),
                Some("2"),
            ),
        ],
    );
}

#[test]
fn a_distinct_subquery_that_draws_is_made_whole_before_its_reader_reads_it() {
    let mut w = snail("distinct-whole");
    const TWO: &str = "(SELECT DISTINCT nextval('fo.q') AS a FROM generate_series(1, 2)) x";
    let asked: Vec<(String, Outcome, Option<&str>)> = vec![
        (
            format!("SELECT x.a, nextval('fo.q') FROM {TWO} WHERE nextval('fo.q') > 0"),
            rows(&["1|4", "2|6"]),
            Some("6"),
        ),
        (format!("SELECT x.a, nextval('fo.q') FROM {TWO}"), rows(&["1|3", "2|4"]), Some("4")),
        (format!("SELECT x.a, nextval('fo.q') FROM {TWO} ORDER BY 1"), rows(&["1|3", "2|4"]), Some("4")),
        (format!("SELECT nextval('fo.q'), x.a FROM {TWO}"), rows(&["3|1", "4|2"]), Some("4")),
        (
            "WITH x AS (SELECT DISTINCT nextval('fo.q') AS a FROM generate_series(1, 2)) \
             SELECT x.a, nextval('fo.q') FROM x"
                .into(),
            rows(&["1|3", "2|4"]),
            Some("4"),
        ),
    ];
    let asked: Vec<(&str, Outcome, Option<&str>)> =
        asked.iter().map(|(q, o, n)| (q.as_str(), o.clone(), *n)).collect();
    drawn(&mut w, &asked);
}

#[test]
fn a_grouped_step_reads_its_having_a_group_at_a_time_to_its_cut() {
    let mut w = snail("having-cut");
    drawn(
        &mut w,
        &[
            (
                "SELECT EXISTS (SELECT k FROM fo.src GROUP BY k HAVING nextval('fo.q') > 2)",
                rows(&["t"]),
                Some("3"),
            ),
            (
                "SELECT k FROM fo.src GROUP BY k HAVING nextval('fo.q') > 2 LIMIT 1",
                rows(&["3"]),
                Some("3"),
            ),
            (
                "SELECT * FROM (SELECT k FROM fo.src GROUP BY k HAVING nextval('fo.q') > 2) x LIMIT 1",
                rows(&["3"]),
                Some("3"),
            ),
            (
                "SELECT k, nextval('fo.q') FROM fo.src GROUP BY k HAVING nextval('fo.q') > 2 LIMIT 1",
                rows(&["3|4"]),
                Some("4"),
            ),
            (
                "SELECT EXISTS (SELECT 1 FROM fo.src GROUP BY v % 2 HAVING nextval('fo.q') > 1)",
                rows(&["f"]),
                Some("1"),
            ),
            (
                "SELECT EXISTS (SELECT count(*) FROM fo.src HAVING nextval('fo.q') > 0)",
                rows(&["t"]),
                Some("1"),
            ),
        ],
    );
}

#[test]
fn a_set_s_rows_are_handed_on_as_they_are_made() {
    let mut w = snail("sets");
    drawn(
        &mut w,
        &[
            (
                "SELECT x.a, nextval('fo.q') FROM (SELECT nextval('fo.q') AS a, generate_series(1, 2) AS g) x",
                rows(&["1|2", "3|4"]),
                None,
            ),
            ("SELECT nextval('fo.q'), generate_series(1, 3) LIMIT 2", rows(&["1|1", "2|2"]), Some("2")),
            (
                "SELECT nextval('fo.q'), generate_series(1, 2) FROM fo.src LIMIT 3",
                rows(&["1|1", "2|2", "4|1"]),
                Some("4"),
            ),
            (
                "SELECT g FROM (SELECT generate_series(1, 100000000) AS g) x LIMIT 3",
                rows(&["1", "2", "3"]),
                None,
            ),
            // The set's third row would divide by zero: its reader's cut, met through the WHERE,
            // stops the set at its second, as 18.6's ProjectSet is asked for no row more.
            (
                "SELECT x.g FROM (SELECT 10/(3 - generate_series(1, 5)) AS g) x WHERE x.g > 0 LIMIT 2",
                rows(&["5", "10"]),
                None,
            ),
        ],
    );
}

// A scan stops once the cut its rows reach has them all: the blocks past it are never read, their
// pages predicted and left unread, the rest read as predicted.
#[test]
fn a_scan_stops_once_its_cut_has_its_rows() {
    let path = tmp("pulled-scan.snail");
    let ddl = "CREATE SCHEMA fo; CREATE TABLE fo.big (k integer NOT NULL, v integer, PRIMARY KEY (k));";
    write(&path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
    Snail::open_writing(&path)
        .unwrap()
        .execute("INSERT INTO fo.big SELECT g, g * 10 FROM generate_series(1, 20000) g")
        .unwrap();
    let asked = |q: &str| {
        let mut s = fresh(&path);
        let (b, round) = s.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
        weather::exact(q, &round);
        let rows: Vec<String> = s
            .text_of(&b)
            .unwrap()
            .into_iter()
            .map(|r| {
                r.into_iter()
                    .map(Option::unwrap_or_default)
                    .collect::<Vec<_>>()
                    .join("|")
            })
            .collect();
        (rows, round)
    };
    let (_, all) = asked("SELECT k, v FROM fo.big");
    assert!(all.blocks_read > 2, "{all:?}");
    for (q, want) in [
        ("SELECT k FROM fo.big LIMIT 3", vec!["1", "2", "3"]),
        ("SELECT k, v FROM fo.big WHERE v > 100 LIMIT 3", vec!["11|110", "12|120", "13|130"]),
        ("SELECT x.k FROM (SELECT k FROM fo.big) x LIMIT 3", vec!["1", "2", "3"]),
        ("SELECT k, generate_series(1, 3) FROM fo.big LIMIT 4", vec!["1|1", "1|2", "1|3", "2|1"]),
        ("SELECT k FROM fo.big UNION ALL SELECT k FROM fo.big LIMIT 3", vec!["1", "2", "3"]),
    ] {
        let (got, round) = asked(q);
        assert_eq!(got, want, "{q}");
        assert_eq!(round.blocks_read, 1, "{q}: {round:?}");
        assert!(round.column_pages_unread > 0, "{q}: {round:?}");
    }
    // A sort reads every row first.
    let (got, round) = asked("SELECT k FROM fo.big ORDER BY v DESC LIMIT 3");
    assert_eq!(got, ["20000", "19999", "19998"]);
    assert_eq!(round.blocks_read, all.blocks_read, "{round:?}");
    assert_eq!(round.column_pages_unread, 0, "{round:?}");
}

/// `fo.t` beside `fo.src`: `a` 1, 1, 2, 3, 5 under a primary key of (a, b).
fn with_t(name: &str) -> Snail {
    let mut w = snail(name);
    w.execute("CREATE TABLE fo.t (a integer NOT NULL, b integer NOT NULL, PRIMARY KEY (a, b))")
        .unwrap();
    w.execute("INSERT INTO fo.t VALUES (1, 1), (1, 2), (2, 1), (3, 3), (5, 1)")
        .unwrap();
    w
}

#[test]
fn a_subquery_read_once_costs_its_value_and_an_exists_read_as_a_join_comes_before_a_drawing_one() {
    let mut w = with_t("once-cost");
    const ARMS: &str = "SELECT nextval('fo.q') + s.k UNION ALL SELECT nextval('fo.q')";
    const JOINED: &str = "EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k)";
    let asked: Vec<(String, Outcome, Option<&str>)> = vec![
        // A scalar subquery or an EXISTS read once is a value read, its operators its cost.
        (
            "SELECT k FROM fo.src WHERE nextval('fo.q') > 0 AND v > (SELECT min(b) * 15 FROM fo.t)".into(),
            rows(&["2", "3", "4"]),
            Some("3"),
        ),
        (
            "SELECT k FROM fo.src WHERE v > (SELECT min(b) * 15 FROM fo.t) AND nextval('fo.q') > 0".into(),
            rows(&["2", "3", "4"]),
            Some("3"),
        ),
        (
            "SELECT k FROM fo.src WHERE nextval('fo.q') > 0 \
             AND NOT EXISTS (SELECT 1 FROM fo.t WHERE a > 100)"
                .into(),
            rows(&["1", "2", "3", "4"]),
            Some("4"),
        ),
        // Dearer than the draw.
        (
            "SELECT k FROM fo.src WHERE nextval('fo.q') > 0 AND v + (SELECT min(b) FROM fo.t) * 10 > 25".into(),
            rows(&["2", "3", "4"]),
            Some("4"),
        ),
        // One reading the query around it after every other.
        (
            "SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 \
             AND v > (SELECT min(b) * 15 FROM fo.t WHERE a > s.k - 5)"
                .into(),
            rows(&["2", "3", "4"]),
            Some("4"),
        ),
        // An EXISTS read as the join it is before an EXISTS made for each row, either way round.
        (
            format!("SELECT k FROM fo.src s WHERE EXISTS ({ARMS}) AND {JOINED} ORDER BY k"),
            rows(&["1", "2", "3"]),
            Some("3"),
        ),
        (
            format!("SELECT k FROM fo.src s WHERE {JOINED} AND EXISTS ({ARMS}) ORDER BY k"),
            rows(&["1", "2", "3"]),
            Some("3"),
        ),
        // Not before a scalar subquery, nor as NOT EXISTS, nor under OR.
        (
            format!("SELECT k FROM fo.src s WHERE (SELECT nextval('fo.q') + s.k) > 0 AND {JOINED} ORDER BY k"),
            rows(&["1", "2", "3"]),
            Some("4"),
        ),
        (
            format!("SELECT k FROM fo.src s WHERE EXISTS ({ARMS}) AND NOT {JOINED} ORDER BY k"),
            rows(&["4"]),
            Some("4"),
        ),
        (
            format!("SELECT k FROM fo.src s WHERE NOT EXISTS ({ARMS}) OR {JOINED} ORDER BY k"),
            rows(&["1", "2", "3"]),
            Some("4"),
        ),
    ];
    let asked: Vec<(&str, Outcome, Option<&str>)> =
        asked.iter().map(|(q, o, n)| (q.as_str(), o.clone(), *n)).collect();
    drawn(&mut w, &asked);
    // An EXISTS read once that holds no row shuts the WHERE before any draw.
    each(
        &mut w,
        &[
            (RESTART, rows(&["1"])),
            (
                "SELECT k FROM fo.src WHERE nextval('fo.q') > 0 AND EXISTS (SELECT 1 FROM fo.t WHERE a > 100)",
                rows(&[]),
            ),
            ("SELECT nextval('fo.q')", rows(&["1"])),
        ],
    );
}

#[test]
fn a_grouped_step_ordered_by_its_keys_along_the_primary_key_makes_its_groups_in_that_order() {
    let mut w = with_t("groups-ordered");
    drawn(
        &mut w,
        &[
            (
                "SELECT k FROM fo.src GROUP BY k HAVING nextval('fo.q') > 2 ORDER BY k LIMIT 1",
                rows(&["3"]),
                Some("3"),
            ),
            (
                "SELECT k FROM fo.src GROUP BY k HAVING nextval('fo.q') > 2 ORDER BY k DESC LIMIT 1",
                rows(&["2"]),
                Some("3"),
            ),
            (
                "SELECT k, count(*) FROM fo.src GROUP BY k HAVING nextval('fo.q') > 2 ORDER BY k LIMIT 1",
                rows(&["3|1"]),
                Some("3"),
            ),
            (
                "SELECT k, nextval('fo.q') FROM fo.src GROUP BY k HAVING nextval('fo.q') > 2 \
                 ORDER BY k LIMIT 1",
                rows(&["3|4"]),
                Some("4"),
            ),
            (
                "SELECT v, k FROM fo.src GROUP BY k, v HAVING nextval('fo.q') > 2 ORDER BY k LIMIT 1",
                rows(&["30|3"]),
                Some("3"),
            ),
            (
                "SELECT k FROM fo.src GROUP BY k HAVING nextval('fo.q') > 2 ORDER BY k OFFSET 1 LIMIT 1",
                rows(&["4"]),
                Some("4"),
            ),
            (
                "SELECT EXISTS (SELECT k FROM fo.src GROUP BY k HAVING nextval('fo.q') > 2 ORDER BY k)",
                rows(&["t"]),
                Some("3"),
            ),
            (
                "SELECT a FROM fo.t GROUP BY a HAVING nextval('fo.q') > 2 ORDER BY a LIMIT 1",
                rows(&["3"]),
                Some("3"),
            ),
            (
                "SELECT a FROM fo.t GROUP BY a HAVING nextval('fo.q') > 2 ORDER BY a DESC LIMIT 1",
                rows(&["2"]),
                Some("3"),
            ),
            // A key no primary key leads: every group first, then the sort.
            (
                "SELECT count(*) FROM (SELECT b FROM fo.t GROUP BY b HAVING nextval('fo.q') > 0 \
                 ORDER BY b LIMIT 1) x",
                rows(&["1"]),
                Some("3"),
            ),
        ],
    );
}

#[test]
fn a_condition_naming_a_column_an_arm_types_apart_stays_and_a_values_arm_takes_one_as_a_select() {
    let mut w = snail("arms-typed");
    const GS: &str = "SELECT nextval('fo.q') AS a FROM generate_series(1, 2)";
    const SRC: &str = "SELECT k AS a, nextval('fo.q') AS n FROM fo.src";
    let asked: Vec<(String, Outcome, Option<&str>)> = vec![
        // A column an arm types otherwise than the operation takes no condition naming it.
        (
            format!("SELECT x.a, x.n FROM ({SRC} UNION ALL SELECT 9::bigint, 0) x WHERE x.a > 2"),
            rows(&["3|3", "4|4", "9|0"]),
            Some("4"),
        ),
        (
            format!("SELECT x.a, x.n FROM (SELECT 9::bigint AS a, 0 AS n UNION ALL SELECT k, nextval('fo.q') \
                     FROM fo.src) x WHERE x.a > 2"),
            rows(&["9|0", "3|3", "4|4"]),
            Some("4"),
        ),
        (
            format!("SELECT x.a, x.n FROM ({SRC} UNION ALL SELECT 9::smallint, 0) x WHERE x.a > 2"),
            rows(&["3|3", "4|4", "9|0"]),
            Some("4"),
        ),
        (
            "SELECT x.a, x.n FROM (SELECT k::text AS a, nextval('fo.q') AS n FROM fo.src \
             UNION ALL SELECT 'z'::varchar, 0) x WHERE x.a > '2'"
                .into(),
            rows(&["3|3", "4|4", "z|0"]),
            Some("4"),
        ),
        // Alike, it moves.
        (
            format!("SELECT x.a, x.n FROM ({SRC} UNION ALL SELECT 9, 0) x WHERE x.a > 2"),
            rows(&["3|1", "4|2", "9|0"]),
            Some("2"),
        ),
        (
            "SELECT x.a, x.n FROM (SELECT k::numeric AS a, nextval('fo.q') AS n FROM fo.src \
             UNION ALL SELECT 9.5, 0) x WHERE x.a > 2"
                .into(),
            rows(&["3|1", "4|2", "9.5|0"]),
            Some("2"),
        ),
        // A condition naming no column moves all the same.
        (
            format!("SELECT x.a, x.n FROM ({SRC} UNION ALL SELECT 9::bigint, 0) x WHERE nextval('fo.q') > 0"),
            rows(&["1|2", "2|4", "3|6", "4|8", "9|0"]),
            Some("9"),
        ),
        // A VALUES arm takes it as a SELECT over it.
        (
            format!("SELECT x.a, nextval('fo.q') FROM ({GS} UNION ALL VALUES (9)) x WHERE nextval('fo.q') > 0"),
            rows(&["2|3", "5|6", "9|8"]),
            Some("8"),
        ),
        (
            format!("SELECT x.a, nextval('fo.q') FROM ({GS} UNION ALL VALUES (9), (10)) x \
                     WHERE nextval('fo.q') > 0"),
            rows(&["2|3", "5|6", "9|8", "10|10"]),
            Some("10"),
        ),
        (
            format!("SELECT x.a, nextval('fo.q') FROM ({GS} UNION ALL VALUES (nextval('fo.q'))) x \
                     WHERE nextval('fo.q') > 0"),
            rows(&["2|3", "5|6", "7|9"]),
            Some("9"),
        ),
        (
            format!("SELECT x.a, nextval('fo.q') FROM ({GS} UNION VALUES (9)) x WHERE nextval('fo.q') > 0"),
            rows(&["2|6", "4|7", "9|8"]),
            Some("8"),
        ),
        (
            format!("SELECT x.a, x.n FROM ({SRC} UNION ALL VALUES (9, 0), (1, 0)) x WHERE x.a > 2"),
            rows(&["3|1", "4|2", "9|0"]),
            Some("2"),
        ),
        (
            format!("SELECT x.a, x.n FROM ({SRC} UNION ALL VALUES (9::bigint, 0)) x WHERE x.a > 2"),
            rows(&["3|3", "4|4", "9|0"]),
            Some("4"),
        ),
    ];
    let asked: Vec<(&str, Outcome, Option<&str>)> =
        asked.iter().map(|(q, o, n)| (q.as_str(), o.clone(), *n)).collect();
    drawn(&mut w, &asked);
}

#[test]
fn a_distinct_on_subquery_along_its_key_hands_each_row_on_as_it_is_read() {
    let mut w = with_t("distinct-on");
    const ON_K: &str = "(SELECT DISTINCT ON (k) k, nextval('fo.q') AS a FROM fo.src";
    let asked: Vec<(String, Outcome, Option<&str>)> = vec![
        (format!("SELECT x.k, nextval('fo.q') FROM {ON_K}) x"), rows(&["1|2", "2|4", "3|6", "4|8"]), Some("8")),
        (
            format!("SELECT x.k, x.a, nextval('fo.q') FROM {ON_K}) x"),
            rows(&["1|1|2", "2|3|4", "3|5|6", "4|7|8"]),
            Some("8"),
        ),
        (format!("SELECT x.k, x.a, nextval('fo.q') FROM {ON_K}) x LIMIT 2"), rows(&["1|1|2", "2|3|4"]), Some("4")),
        // Each row read draws, the rows its keys tie in past the first among them.
        (
            "SELECT x.a, x.n, nextval('fo.q') FROM (SELECT DISTINCT ON (a) a, nextval('fo.q') AS n FROM fo.t) x"
                .into(),
            rows(&["1|1|2", "2|4|5", "3|6|7", "5|8|9"]),
            Some("9"),
        ),
        (
            "SELECT DISTINCT ON (a) a, nextval('fo.q') FROM fo.t".into(),
            rows(&["1|1", "2|3", "3|4", "5|5"]),
            Some("5"),
        ),
        // Under an ORDER BY, made past the sort for each row kept; on a key no primary key leads,
        // made before the sort.
        (
            "SELECT x.a, x.n, nextval('fo.q') FROM (SELECT DISTINCT ON (a) a, nextval('fo.q') AS n FROM fo.t \
             ORDER BY a) x"
                .into(),
            rows(&["1|1|2", "2|3|4", "3|5|6", "5|7|8"]),
            Some("8"),
        ),
        (
            format!("SELECT x.k, x.a, nextval('fo.q') FROM {ON_K} ORDER BY k DESC) x"),
            rows(&["4|1|2", "3|3|4", "2|5|6", "1|7|8"]),
            Some("8"),
        ),
        (
            "SELECT x.b, x.n, nextval('fo.q') FROM (SELECT DISTINCT ON (b) b, nextval('fo.q') AS n FROM fo.t) x"
                .into(),
            rows(&["1|1|6", "2|2|7", "3|4|8"]),
            Some("8"),
        ),
    ];
    let asked: Vec<(&str, Outcome, Option<&str>)> =
        asked.iter().map(|(q, o, n)| (q.as_str(), o.clone(), *n)).collect();
    drawn(&mut w, &asked);
}

#[test]
fn a_union_all_hands_on_its_arms_beside_another_set_operation_made_at_its_turn() {
    let mut w = snail("union-beside");
    const GS: &str = "SELECT nextval('fo.q') AS a FROM generate_series(1, 2)";
    let asked: Vec<(String, Outcome, Option<&str>)> = vec![
        (
            format!("SELECT x.a, nextval('fo.q') FROM ({GS} UNION ALL (SELECT 9 EXCEPT SELECT 8)) x \
                     WHERE nextval('fo.q') > 0"),
            rows(&["1|3", "4|6", "9|8"]),
            Some("8"),
        ),
        (
            format!("SELECT x.a, nextval('fo.q') FROM ({GS} UNION ALL (SELECT 9 EXCEPT SELECT 8)) x"),
            rows(&["1|2", "3|4", "9|5"]),
            Some("5"),
        ),
        (
            format!("SELECT x.a, nextval('fo.q') FROM ({GS} UNION ALL (SELECT 9 INTERSECT SELECT 9) \
                     UNION ALL SELECT nextval('fo.q')) x"),
            rows(&["1|2", "3|4", "9|5", "6|7"]),
            Some("7"),
        ),
        (
            format!("SELECT x.a, nextval('fo.q') FROM ({GS} UNION ALL (SELECT 9 UNION SELECT 9)) x"),
            rows(&["1|2", "3|4", "9|5"]),
            Some("5"),
        ),
        (
            format!("SELECT * FROM ({GS} UNION ALL (SELECT 9 EXCEPT SELECT 8)) x LIMIT 1"),
            rows(&["1"]),
            Some("1"),
        ),
    ];
    let asked: Vec<(&str, Outcome, Option<&str>)> =
        asked.iter().map(|(q, o, n)| (q.as_str(), o.clone(), *n)).collect();
    drawn(&mut w, &asked);
}

#[test]
fn an_intersect_s_drawing_arm_is_read_whole_and_a_drawing_condition_on_one_table_by_its_rows() {
    let mut w = with_t("arm-whole");
    const GS: &str = "SELECT nextval('fo.q') AS a FROM generate_series(1, 2)";
    const NINE: &str = "SELECT a FROM generate_series(1, 9) a";
    const ARMS: &str = "SELECT nextval('fo.q') + t.b UNION ALL SELECT 1";
    const PAIRS: [&str; 4] = ["1|1", "1|2", "2|1", "3|3"];
    let asked: Vec<(String, Outcome, Option<&str>)> = vec![
        // An arm that draws is read whole, never kept to the keys of the arm before it.
        (
            format!("SELECT count(*) FROM ({GS} INTERSECT {NINE}) x WHERE nextval('fo.q') > 0"),
            rows(&["2"]),
            Some("13"),
        ),
        (
            format!("SELECT count(x.a) FROM ({GS} INTERSECT {NINE}) x WHERE nextval('fo.q') > 0"),
            rows(&["2"]),
            Some("13"),
        ),
        (
            format!("SELECT count(*) FROM ({GS} INTERSECT {NINE} WHERE nextval('fo.q') > 0) x"),
            rows(&["2"]),
            Some("11"),
        ),
        (
            "SELECT count(*) FROM (SELECT k FROM fo.src INTERSECT ALL SELECT a FROM fo.t \
             WHERE nextval('fo.q') > 0) x"
                .into(),
            rows(&["3"]),
            Some("5"),
        ),
        (
            "SELECT count(*) FROM (SELECT k AS a FROM fo.src INTERSECT SELECT a FROM fo.t) x \
             WHERE nextval('fo.q') > 0"
                .into(),
            rows(&["3"]),
            Some("9"),
        ),
        (
            "SELECT count(*) FROM (SELECT k AS a FROM fo.src EXCEPT SELECT a FROM fo.t) x \
             WHERE nextval('fo.q') > 0"
                .into(),
            rows(&["1"]),
            Some("1"),
        ),
        // A drawing condition naming one table of a join alone read on each of its rows.
        (
            format!("SELECT s.k, t.b FROM fo.src s JOIN fo.t t ON t.a = s.k AND EXISTS ({ARMS}) ORDER BY 1, 2"),
            rows(&PAIRS),
            Some("5"),
        ),
        (
            "SELECT s.k, t.b FROM fo.src s JOIN fo.t t ON t.a = s.k AND nextval('fo.q') + t.b > 0 ORDER BY 1, 2"
                .into(),
            rows(&PAIRS),
            Some("5"),
        ),
        (
            format!("SELECT s.k, t.b FROM fo.src s JOIN fo.t t ON t.a = s.k WHERE EXISTS ({ARMS}) ORDER BY 1, 2"),
            rows(&PAIRS),
            Some("5"),
        ),
        (
            format!("SELECT s.k, t.b FROM fo.src s, fo.t t WHERE t.a = s.k AND EXISTS ({ARMS}) ORDER BY 1, 2"),
            rows(&PAIRS),
            Some("5"),
        ),
        (
            "SELECT s.k, t.b FROM fo.src s JOIN fo.t t ON t.a = s.k AND (SELECT nextval('fo.q') + t.b) > 0 \
             ORDER BY 1, 2"
                .into(),
            rows(&PAIRS),
            Some("5"),
        ),
        (
            format!("SELECT s.k, t.b FROM fo.src s LEFT JOIN fo.t t ON t.a = s.k AND EXISTS ({ARMS}) ORDER BY 1, 2"),
            rows(&["1|1", "1|2", "2|1", "3|3", "4|"]),
            Some("5"),
        ),
        (
            format!(
                "SELECT s.k, t.b FROM fo.src s JOIN fo.t t ON t.a = s.k AND EXISTS ({ARMS}) \
                 AND EXISTS (SELECT nextval('fo.q') + s.k UNION ALL SELECT 1) ORDER BY 1, 2"
            ),
            rows(&PAIRS),
            Some("9"),
        ),
        // Naming both, it is read on each pair met.
        (
            "SELECT s.k, t.b FROM fo.src s JOIN fo.t t ON t.a = s.k \
             AND EXISTS (SELECT nextval('fo.q') + t.b + s.k UNION ALL SELECT 1) ORDER BY 1, 2"
                .into(),
            rows(&PAIRS),
            Some("4"),
        ),
    ];
    let asked: Vec<(&str, Outcome, Option<&str>)> =
        asked.iter().map(|(q, o, n)| (q.as_str(), o.clone(), *n)).collect();
    drawn(&mut w, &asked);
}

#[test]
fn a_hashed_in_costs_its_operators_and_a_condition_reading_no_column_comes_first() {
    let mut w = with_t("hashed-in");
    const TWO: &str = "(SELECT a FROM fo.t WHERE a = 2)";
    let asked: Vec<(String, Outcome, Option<&str>)> = vec![
        // An IN, NOT IN or `= ANY` read once under OR or NOT costs its `=`s, read before a dearer
        // draw and in its written place beside one alike.
        (
            format!("SELECT k FROM fo.src WHERE nextval('fo.q') + 0 > 0 AND (k > 3 OR k IN {TWO})"),
            rows(&["2", "4"]),
            Some("2"),
        ),
        (
            format!("SELECT k FROM fo.src WHERE (k > 3 OR k IN {TWO}) AND nextval('fo.q') + 0 > 0"),
            rows(&["2", "4"]),
            Some("2"),
        ),
        (
            format!("SELECT k FROM fo.src WHERE nextval('fo.q') > 0 AND (k > 3 OR k IN {TWO})"),
            rows(&["2", "4"]),
            Some("4"),
        ),
        (
            format!("SELECT k FROM fo.src WHERE nextval('fo.q') + 0 > 0 AND (k > 3 OR k NOT IN {TWO})"),
            rows(&["1", "3", "4"]),
            Some("3"),
        ),
        (
            format!("SELECT k FROM fo.src WHERE nextval('fo.q') > 0 AND (k > 3 OR k NOT IN {TWO})"),
            rows(&["1", "3", "4"]),
            Some("4"),
        ),
        (
            format!("SELECT k FROM fo.src WHERE nextval('fo.q') + 0 > 0 AND (k > 3 OR k = ANY {TWO})"),
            rows(&["2", "4"]),
            Some("2"),
        ),
        (
            format!("SELECT k FROM fo.src WHERE nextval('fo.q') + 0 > 0 AND NOT (k IN {TWO})"),
            rows(&["1", "3", "4"]),
            Some("3"),
        ),
        // Two columns compared cost two `=`s; one reading the query around it is read last.
        (
            "SELECT k FROM fo.src WHERE nextval('fo.q') + 0 > 0 AND (k > 3 OR (k, v) IN (SELECT a, b * 20 FROM fo.t))"
                .into(),
            rows(&["2", "4"]),
            Some("4"),
        ),
        (
            "SELECT k FROM fo.src s WHERE nextval('fo.q') + 0 > 0 AND (k > 3 OR k IN (SELECT a FROM fo.t WHERE b = s.k))"
                .into(),
            rows(&["1", "3", "4"]),
            Some("4"),
        ),
        // Standing alone, an IN read once is a join, placed as one.
        (
            "SELECT k FROM fo.src WHERE nextval('fo.q') + 0 > 0 AND k IN (SELECT a FROM fo.t)".into(),
            rows(&["1", "2", "3"]),
            Some("4"),
        ),
        (
            "SELECT k FROM fo.src s WHERE (SELECT nextval('fo.q') + s.k) > 0 AND s.k IN (SELECT a FROM fo.t) ORDER BY k"
                .into(),
            rows(&["1", "2", "3"]),
            Some("4"),
        ),
    ];
    let asked: Vec<(&str, Outcome, Option<&str>)> =
        asked.iter().map(|(q, o, n)| (q.as_str(), o.clone(), *n)).collect();
    drawn(&mut w, &asked);
    // A condition reading no column and calling nothing volatile is read before any row, however
    // dear: none of these draws.
    for sql in [
        "SELECT k FROM fo.src WHERE nextval('fo.q') > 0 AND (SELECT false)",
        "SELECT k FROM fo.src WHERE nextval('fo.q') > 0 AND (SELECT count(*) FROM fo.t) + 1 + 1 + 1 > 100",
        "SELECT k FROM fo.src WHERE nextval('fo.q') > 0 AND current_setting('TimeZone') || '' || '' || '' = 'x'",
        "SELECT k FROM fo.src WHERE nextval('fo.q') > 0 AND 1 = (SELECT 2)",
    ] {
        each(
            &mut w,
            &[(RESTART, rows(&["1"])), (sql, rows(&[])), ("SELECT nextval('fo.q')", rows(&["1"]))],
        );
    }
}

#[test]
fn a_join_comes_before_every_condition_where_a_subquery_runs_for_each_row_past_a_result() {
    let mut w = with_t("joins-placed");
    const ARMS: &str = "EXISTS (SELECT nextval('fo.q') + s.k UNION ALL SELECT nextval('fo.q'))";
    const JOINED: &str = "EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k)";
    const KEYS: [&str; 3] = ["1", "2", "3"];
    let asked: Vec<(String, Outcome, Option<&str>)> = vec![
        // A subquery made for each row that is more than one SELECT of no relation: the join
        // first, before every other condition.
        (
            format!("SELECT k FROM fo.src s WHERE (SELECT nextval('fo.q') + s.k FROM fo.t t2 LIMIT 1) > 0 \
                     AND {JOINED} ORDER BY k"),
            rows(&KEYS),
            Some("3"),
        ),
        (
            format!("SELECT k FROM fo.src s WHERE (SELECT max(b) + nextval('fo.q') FROM fo.t t2 WHERE t2.b = s.k) > 0 \
                     AND {JOINED} ORDER BY k"),
            rows(&KEYS),
            Some("3"),
        ),
        (
            format!("SELECT k FROM fo.src s WHERE s.k IN (SELECT nextval('fo.q') + s.k - 1 UNION ALL SELECT 9) \
                     AND {JOINED} ORDER BY k"),
            rows(&["1"]),
            Some("3"),
        ),
        (
            format!("SELECT k FROM fo.src s WHERE s.k > ALL (SELECT nextval('fo.q') - 100 + s.k UNION ALL SELECT -9) \
                     AND {JOINED} ORDER BY k"),
            rows(&KEYS),
            Some("3"),
        ),
        (
            format!("SELECT k FROM fo.src s WHERE (SELECT nextval('fo.q') + s.k + count(*)) > 0 AND {JOINED} ORDER BY k"),
            rows(&KEYS),
            Some("3"),
        ),
        (
            format!("SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND {ARMS} AND {JOINED} ORDER BY k"),
            rows(&KEYS),
            Some("6"),
        ),
        (
            format!("SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND (SELECT max(b) FROM fo.t t2 WHERE t2.b = s.k) > 0 \
                     AND {JOINED} ORDER BY k"),
            rows(&KEYS),
            Some("3"),
        ),
        (
            format!("SELECT k FROM fo.src s WHERE {ARMS} AND EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b > 1) \
                     ORDER BY k"),
            rows(&["1", "3"]),
            Some("2"),
        ),
        // One SELECT of no relation, or none made for each row: the join after every other.
        (
            format!("SELECT k FROM fo.src s WHERE {JOINED} AND (SELECT nextval('fo.q') + s.k) > 0 ORDER BY k"),
            rows(&KEYS),
            Some("4"),
        ),
        (
            format!("SELECT k FROM fo.src s WHERE {JOINED} AND EXISTS (SELECT 1 WHERE nextval('fo.q') + s.k > 0) ORDER BY k"),
            rows(&KEYS),
            Some("4"),
        ),
        (
            format!("SELECT k FROM fo.src s WHERE (SELECT x FROM (SELECT nextval('fo.q') + s.k AS x) y) > 0 \
                     AND {JOINED} ORDER BY k"),
            rows(&KEYS),
            Some("4"),
        ),
        (
            format!("SELECT k FROM fo.src s WHERE s.k IN (SELECT nextval('fo.q') + s.k - 1) AND {JOINED} ORDER BY k"),
            rows(&["1"]),
            Some("4"),
        ),
        (
            format!("SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND (SELECT max(b) FROM fo.t t2) > 0 \
                     AND {JOINED} ORDER BY k"),
            rows(&KEYS),
            Some("4"),
        ),
        // A NOT EXISTS read as a join after every other, written first or not.
        (
            format!("SELECT k FROM fo.src s WHERE NOT {JOINED} AND {ARMS} ORDER BY k"),
            rows(&["4"]),
            Some("4"),
        ),
        (
            format!("SELECT k FROM fo.src s WHERE NOT {JOINED} AND nextval('fo.q') > 0 ORDER BY k"),
            rows(&["4"]),
            Some("4"),
        ),
    ];
    let asked: Vec<(&str, Outcome, Option<&str>)> =
        asked.iter().map(|(q, o, n)| (q.as_str(), o.clone(), *n)).collect();
    drawn(&mut w, &asked);
}

/// `fo.w` beside `fo.src`: `g` 3, 1, 2, 1, 3 under an index of its own, `v` under none.
fn with_w(name: &str) -> Snail {
    let mut w = snail(name);
    w.execute("CREATE TABLE fo.w (id integer PRIMARY KEY, g integer, v integer)")
        .unwrap();
    w.execute("CREATE INDEX w_g ON fo.w (g)").unwrap();
    w.execute("INSERT INTO fo.w VALUES (1, 3, 10), (2, 1, 20), (3, 2, 30), (4, 1, 40), (5, 3, 50)")
        .unwrap();
    w
}

#[test]
fn groups_and_distinct_on_along_any_b_tree_index_come_in_its_order() {
    let mut w = with_w("index-ordered");
    let asked: &[(&str, Outcome, Option<&str>)] = &[
        (
            "SELECT g FROM fo.w GROUP BY g HAVING nextval('fo.q') > 2 ORDER BY g LIMIT 1",
            rows(&["3"]),
            Some("3"),
        ),
        (
            "SELECT g FROM fo.w GROUP BY g HAVING nextval('fo.q') > 2 ORDER BY g DESC LIMIT 1",
            rows(&["1"]),
            Some("3"),
        ),
        (
            "SELECT g, count(*) FROM fo.w GROUP BY g HAVING nextval('fo.q') > 1 ORDER BY g LIMIT 1",
            rows(&["2|1"]),
            Some("2"),
        ),
        (
            "SELECT g, nextval('fo.q') FROM fo.w GROUP BY g HAVING nextval('fo.q') > 2 ORDER BY g LIMIT 1",
            rows(&["3|4"]),
            Some("4"),
        ),
        (
            "SELECT EXISTS (SELECT g FROM fo.w GROUP BY g HAVING nextval('fo.q') > 2 ORDER BY g)",
            rows(&["t"]),
            Some("3"),
        ),
        (
            "SELECT x.g, x.a, nextval('fo.q') FROM (SELECT DISTINCT ON (g) g, nextval('fo.q') AS a FROM fo.w) x",
            rows(&["1|1|2", "2|4|5", "3|6|7"]),
            Some("8"),
        ),
        (
            "SELECT x.g, x.a, nextval('fo.q') FROM (SELECT DISTINCT ON (g) g, nextval('fo.q') AS a FROM fo.w) x \
             LIMIT 2",
            rows(&["1|1|2", "2|4|5"]),
            Some("5"),
        ),
        // A column no index leads: every row first.
        (
            "SELECT x.v, x.a, nextval('fo.q') FROM (SELECT DISTINCT ON (v) v, nextval('fo.q') AS a FROM fo.w) x",
            rows(&["10|1|6", "20|2|7", "30|3|8", "40|4|9", "50|5|10"]),
            Some("10"),
        ),
    ];
    drawn(&mut w, asked);
}

#[test]
fn a_drawing_set_operation_in_a_union_all_is_made_as_the_union_all_comes_to_it() {
    let mut w = snail("union-drawing-arm");
    const GS: &str = "SELECT nextval('fo.q') AS a FROM generate_series(1, 2)";
    let asked: Vec<(String, Outcome, Option<&str>)> = vec![
        (
            format!("SELECT x.a, nextval('fo.q') FROM ({GS} UNION ALL (SELECT nextval('fo.q') EXCEPT SELECT 8)) x"),
            rows(&["1|2", "3|4", "5|6"]),
            Some("6"),
        ),
        (
            format!("SELECT x.a, nextval('fo.q') FROM ({GS} UNION ALL (SELECT nextval('fo.q') INTERSECT SELECT 3)) x"),
            rows(&["1|2", "3|4"]),
            Some("5"),
        ),
        (
            format!("SELECT x.a, nextval('fo.q') FROM ({GS} UNION ALL (SELECT nextval('fo.q') UNION SELECT 8)) x"),
            rows(&["1|2", "3|4", "5|6", "8|7"]),
            Some("7"),
        ),
        (
            format!("SELECT x.a, nextval('fo.q') FROM ({GS} UNION ALL (SELECT nextval('fo.q') EXCEPT SELECT 8)) x \
                     LIMIT 3"),
            rows(&["1|2", "3|4", "5|6"]),
            Some("6"),
        ),
    ];
    let asked: Vec<(&str, Outcome, Option<&str>)> =
        asked.iter().map(|(q, o, n)| (q.as_str(), o.clone(), *n)).collect();
    drawn(&mut w, &asked);
}

#[test]
fn every_arm_is_typed_over_what_its_from_reads() {
    let mut w = snail("arms-typed-wide");
    const MOVED: [&str; 3] = ["3|1", "4|2", "9|0"];
    const KEPT: [&str; 3] = ["3|3", "4|4", "9|0"];
    let asked: Vec<(String, Outcome, Option<&str>)> = vec![
        (
            "SELECT x.a, x.n FROM (SELECT g AS a, nextval('fo.q') AS n FROM generate_series(1, 4) g \
             UNION ALL SELECT 9::bigint, 0) x WHERE x.a > 2"
                .into(),
            rows(&KEPT),
            Some("4"),
        ),
        (
            "SELECT x.a, x.n FROM (SELECT g AS a, nextval('fo.q') AS n FROM generate_series(1, 4) g \
             UNION ALL SELECT 9, 0) x WHERE x.a > 2"
                .into(),
            rows(&MOVED),
            Some("2"),
        ),
        (
            "SELECT x.a, x.n FROM (SELECT y.k AS a, nextval('fo.q') AS n FROM (SELECT k FROM fo.src) y \
             UNION ALL SELECT 9::bigint, 0) x WHERE x.a > 2"
                .into(),
            rows(&KEPT),
            Some("4"),
        ),
        (
            "SELECT x.a, x.n FROM (SELECT y.k AS a, nextval('fo.q') AS n FROM (SELECT k FROM fo.src) y \
             UNION ALL SELECT 9, 0) x WHERE x.a > 2"
                .into(),
            rows(&MOVED),
            Some("2"),
        ),
        (
            "WITH c AS (SELECT k FROM fo.src) SELECT x.a, x.n FROM (SELECT c.k AS a, nextval('fo.q') AS n FROM c \
             UNION ALL SELECT 9::bigint, 0) x WHERE x.a > 2"
                .into(),
            rows(&KEPT),
            Some("4"),
        ),
        (
            "WITH c AS (SELECT k FROM fo.src) SELECT x.a, x.n FROM (SELECT c.k AS a, nextval('fo.q') AS n FROM c \
             UNION ALL SELECT 9, 0) x WHERE x.a > 2"
                .into(),
            rows(&MOVED),
            Some("2"),
        ),
        (
            "SELECT x.a, x.n FROM (SELECT y.k AS a, nextval('fo.q') AS n FROM (VALUES (1), (2), (3), (4)) y(k) \
             UNION ALL SELECT 9::bigint, 0) x WHERE x.a > 2"
                .into(),
            rows(&KEPT),
            Some("4"),
        ),
        (
            "SELECT x.a, x.n FROM (SELECT y.k AS a, nextval('fo.q') AS n FROM (VALUES (1::bigint), (2), (3), (4)) y(k) \
             UNION ALL SELECT 9::bigint, 0) x WHERE x.a > 2"
                .into(),
            rows(&MOVED),
            Some("2"),
        ),
    ];
    let asked: Vec<(&str, Outcome, Option<&str>)> =
        asked.iter().map(|(q, o, n)| (q.as_str(), o.clone(), *n)).collect();
    drawn(&mut w, &asked);
}

#[test]
fn a_drawing_condition_on_one_table_is_read_by_its_rows_under_its_own_name_and_beside_a_derived_table() {
    let mut w = with_t("drawn-wide");
    const PAIRS: [&str; 4] = ["1|1", "1|2", "2|1", "3|3"];
    let asked: Vec<(String, Outcome, Option<&str>)> = vec![
        (
            "SELECT src.k, t.b FROM fo.src JOIN fo.t t ON t.a = src.k WHERE nextval('fo.q') + src.v > 0 ORDER BY 1, 2"
                .into(),
            rows(&PAIRS),
            Some("4"),
        ),
        (
            "SELECT s.k, t.b FROM fo.src s JOIN fo.t ON t.a = s.k AND nextval('fo.q') + t.b > 0 ORDER BY 1, 2"
                .into(),
            rows(&PAIRS),
            Some("5"),
        ),
        (
            "SELECT src.k, t.b FROM fo.src, fo.t WHERE t.a = src.k AND nextval('fo.q') + t.b > 0 ORDER BY 1, 2"
                .into(),
            rows(&PAIRS),
            Some("5"),
        ),
        (
            "SELECT s.k, x.n FROM fo.src s, (SELECT 1 AS n UNION ALL SELECT 2) x WHERE nextval('fo.q') + s.v > 0 \
             ORDER BY 1, 2"
                .into(),
            rows(&["1|1", "1|2", "2|1", "2|2", "3|1", "3|2", "4|1", "4|2"]),
            Some("4"),
        ),
        (
            "SELECT s.k, g FROM fo.src s, generate_series(1, 2) g WHERE nextval('fo.q') + s.v > 0 ORDER BY 1, 2"
                .into(),
            rows(&["1|1", "1|2", "2|1", "2|2", "3|1", "3|2", "4|1", "4|2"]),
            Some("4"),
        ),
        (
            "SELECT s.k, t.b, g FROM fo.src s JOIN fo.t t ON t.a = s.k, generate_series(1, 2) g \
             WHERE nextval('fo.q') + t.b > 0 ORDER BY 1, 2, 3"
                .into(),
            rows(&["1|1|1", "1|1|2", "1|2|1", "1|2|2", "2|1|1", "2|1|2", "3|3|1", "3|3|2"]),
            Some("5"),
        ),
        // Met by an `=` with a derived table, it keeps its condition on the pairs.
        (
            "SELECT x.n, t.b FROM (SELECT 1 AS n UNION ALL SELECT 2) x JOIN fo.t t ON t.a = x.n \
             AND nextval('fo.q') + t.b > 0 ORDER BY 1, 2"
                .into(),
            rows(&["1|1", "1|2", "2|1"]),
            Some("3"),
        ),
        (
            "SELECT s.k, x.n FROM fo.src s JOIN (SELECT 1 AS n UNION ALL SELECT 2) x ON x.n = s.k \
             WHERE nextval('fo.q') + s.v > 0 ORDER BY 1, 2"
                .into(),
            rows(&["1|1", "2|2"]),
            Some("2"),
        ),
    ];
    let asked: Vec<(&str, Outcome, Option<&str>)> =
        asked.iter().map(|(q, o, n)| (q.as_str(), o.clone(), *n)).collect();
    drawn(&mut w, &asked);
}

#[test]
fn a_join_whose_subquery_restricts_its_table_met_on_a_unique_key_is_read_first() {
    let mut w = with_t("restricted");
    w.execute("CREATE TABLE fo.w (id integer PRIMARY KEY, g integer, v integer)")
        .unwrap();
    w.execute("CREATE INDEX w_g ON fo.w (g)").unwrap();
    w.execute("INSERT INTO fo.w VALUES (1, 3, 10), (2, 1, 20), (3, 2, 30), (4, 1, 40), (5, 3, 50)")
        .unwrap();
    const B1: &str = "EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b = 1)";
    let asked: Vec<(String, Outcome, Option<&str>)> = vec![
        // Its query restricts its table by an `=` with a value of no column, and the step's one
        // table meets it on a unique key: the join first, the draw only for the rows it keeps.
        (
            "SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b = 2)"
                .into(),
            rows(&["1"]),
            Some("1"),
        ),
        (
            "SELECT k FROM fo.src s WHERE EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b = 2) AND nextval('fo.q') > 0"
                .into(),
            rows(&["1"]),
            Some("1"),
        ),
        (
            "SELECT k FROM fo.src WHERE nextval('fo.q') > 0 AND k IN (SELECT a FROM fo.t WHERE a = 2)".into(),
            rows(&["2"]),
            Some("1"),
        ),
        (
            "SELECT k FROM fo.src WHERE nextval('fo.q') > 0 AND k = ANY (SELECT a FROM fo.t WHERE b = 2)".into(),
            rows(&["1"]),
            Some("1"),
        ),
        (format!("SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND {B1}"), rows(&["1", "2"]), Some("2")),
        (
            "SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b + 0 = 2)"
                .into(),
            rows(&["1"]),
            Some("1"),
        ),
        (
            "SELECT a, b FROM fo.t t WHERE nextval('fo.q') > 0 AND (a, b) IN (SELECT g, id FROM fo.w WHERE v = 20)"
                .into(),
            rows(&["1|2"]),
            Some("1"),
        ),
        (
            "SELECT id FROM fo.w w WHERE nextval('fo.q') > 0 AND w.id IN (SELECT a FROM fo.t WHERE b = 2)".into(),
            rows(&["1"]),
            Some("1"),
        ),
        // Beside a condition of the step's no index narrows it, the join still first.
        (format!("SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND v < 35 AND {B1}"), rows(&["1", "2"]), Some("2")),
        (format!("SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND k <> 3 AND {B1}"), rows(&["1", "2"]), Some("2")),
        // Unrestricted, restricted otherwise than by an `=`, or met on no unique key: after.
        (
            "SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k)".into(),
            rows(&["1", "2", "3"]),
            Some("4"),
        ),
        (
            "SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b < 2)"
                .into(),
            rows(&["1", "2"]),
            Some("4"),
        ),
        (
            "SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND (t.b = 2 OR t.b = 3))"
                .into(),
            rows(&["1", "3"]),
            Some("4"),
        ),
        (
            "SELECT id FROM fo.w w WHERE nextval('fo.q') > 0 AND EXISTS (SELECT 1 FROM fo.t t WHERE t.a = w.g AND t.b = 2)"
                .into(),
            rows(&["2", "4"]),
            Some("5"),
        ),
        (
            "SELECT a, b FROM fo.t t WHERE nextval('fo.q') > 0 AND EXISTS (SELECT 1 FROM fo.src s WHERE s.k = t.a AND s.v = 20)"
                .into(),
            rows(&["2|1"]),
            Some("5"),
        ),
        // The step's table narrowed by an index of its own: after.
        (format!("SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND k > 1 AND {B1}"), rows(&["2"]), Some("3")),
        (
            format!("SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND k BETWEEN 1 AND 3 AND {B1}"),
            rows(&["1", "2"]),
            Some("3"),
        ),
    ];
    let asked: Vec<(&str, Outcome, Option<&str>)> =
        asked.iter().map(|(q, o, n)| (q.as_str(), o.clone(), *n)).collect();
    drawn(&mut w, &asked);
    // Met by the step's whole key, its one row meeting none: no draw.
    each(
        &mut w,
        &[
            (RESTART, rows(&["1"])),
            (
                "SELECT a, b FROM fo.t t WHERE nextval('fo.q') > 0 AND EXISTS (SELECT 1 FROM fo.w w WHERE w.g = t.a AND w.v = t.b AND w.id = 2)",
                rows(&[]),
            ),
            ("SELECT nextval('fo.q')", rows(&["1"])),
        ],
    );
}

#[test]
fn a_semi_join_whose_subquery_its_own_conditions_shut_reads_no_row() {
    let mut w = with_t("semi-shut");
    for sql in [
        "CREATE TABLE fo.w (id integer PRIMARY KEY, g integer, v integer)",
        "INSERT INTO fo.w VALUES (1, 3, 10), (2, 1, 20), (3, 2, 30), (4, 1, 40), (5, 3, 50)",
    ] {
        w.execute(sql).unwrap();
    }
    // An EXISTS or an IN made a semi-join, its subquery's table shut by IS NULL on a NOT NULL
    // column, `=`s holding a column to two values or a FALSE: the join reads no row, and nothing
    // the level around it holds is made.
    let none = [
        "SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b IS NULL)",
        "SELECT k FROM fo.src s WHERE EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b IS NULL) AND nextval('fo.q') > 0",
        "SELECT k, nextval('fo.q') FROM fo.src s WHERE EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b IS NULL)",
        "SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.a IS NULL)",
        "SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b IS NULL LIMIT 1)",
        "SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND 1 = 2)",
        "SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b = 1 AND t.b = 2)",
        "SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND EXISTS (SELECT 1 FROM fo.t t, fo.w w WHERE t.a = s.k AND w.id = t.b AND w.id IS NULL)",
        "SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND k IN (SELECT a FROM fo.t WHERE b IS NULL)",
        "SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND k = ANY (SELECT a FROM fo.t WHERE b IS NULL)",
        "SELECT s.k FROM fo.src s JOIN fo.w w ON w.id = s.k AND EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b IS NULL) WHERE nextval('fo.q') > 0",
        "SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b IS NULL) ORDER BY k LIMIT 1",
        "SELECT x.k FROM (SELECT k, nextval('fo.q') AS n FROM fo.src) x WHERE EXISTS (SELECT 1 FROM fo.t t WHERE t.a = x.k AND t.b IS NULL)",
        "SELECT k, (SELECT count(*) FROM fo.t) FROM fo.src s WHERE nextval('fo.q') > 0 AND EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b IS NULL)",
    ];
    for sql in none {
        each(
            &mut w,
            &[(RESTART, rows(&["1"])), (sql, rows(&[])), ("SELECT nextval('fo.q')", rows(&["1"]))],
        );
    }
    // A level that folds makes its one row, its draw among it.
    each(
        &mut w,
        &[
            (RESTART, rows(&["1"])),
            (
                "SELECT count(*) FROM fo.src s WHERE nextval('fo.q') > 0 AND EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b IS NULL)",
                rows(&["0"]),
            ),
            ("SELECT nextval('fo.q')", rows(&["1"])),
            (RESTART, rows(&["1"])),
            (
                "SELECT count(*), nextval('fo.q') FROM fo.src s WHERE EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b IS NULL)",
                rows(&["0|1"]),
            ),
            ("SELECT nextval('fo.q')", rows(&["2"])),
        ],
    );
    // A NOT EXISTS of it keeps every row, and an EXISTS of an aggregate is true for each.
    drawn(
        &mut w,
        &[
            (
                "SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND NOT EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b IS NULL)",
                rows(&["1", "2", "3", "4"]),
                Some("4"),
            ),
            (
                "SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND EXISTS (SELECT count(*) FROM fo.t t WHERE t.a = s.k AND t.b IS NULL)",
                rows(&["1", "2", "3", "4"]),
                Some("4"),
            ),
        ],
    );
}

#[test]
fn a_subquery_its_own_conditions_shut_costs_nothing_wherever_it_stands() {
    let mut w = with_t("shut-anywhere");
    // Under an OR, a correlated IN, an EXISTS under a LIMIT of none, an arm of a UNION ALL: the
    // subquery its own conditions shut is priced at nothing and read before the draw beside it,
    // which no row then reaches; 18.6's answers and the value the sequence hands next.
    const S: &str = "SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND";
    let asked: [(&str, &[&str], &str); 9] = [
        (
            "(k > 10 OR EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b IS NULL))",
            &[],
            "1",
        ),
        ("k IN (SELECT a FROM fo.t t WHERE t.b IS NULL AND t.a = s.k)", &[], "1"),
        (
            "EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b IS NULL LIMIT 0)",
            &[],
            "1",
        ),
        (
            "EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b IS NULL) UNION ALL SELECT 9",
            &["9"],
            "1",
        ),
        (
            "EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b = 1 AND t.b = 2) \
             UNION ALL SELECT 9",
            &["9"],
            "1",
        ),
        (
            "(k > 2 OR EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b = 1 AND t.b = 2)) \
             ORDER BY k",
            &["3", "4"],
            "3",
        ),
        (
            "NOT EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND false) ORDER BY k",
            &["1", "2", "3", "4"],
            "5",
        ),
        // One its conditions do not shut, or a LIMIT of none alone, stays past the draw.
        (
            "(k > 2 OR EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b = 1)) ORDER BY k",
            &["1", "2", "3", "4"],
            "5",
        ),
        ("EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k LIMIT 0)", &[], "5"),
    ];
    for (cond, want, next) in asked {
        let sql = format!("{S} {cond}");
        each(
            &mut w,
            &[
                (RESTART, rows(&["1"])),
                (sql.as_str(), rows(want)),
                ("SELECT nextval('fo.q')", rows(&[next])),
            ],
        );
    }
}

#[test]
fn a_union_all_arm_a_shut_semi_join_rules_out_reads_no_row() {
    // As 18.6 plans the arm away (2026-12-03, `tmp/wrong30c/w74t.probe`): its answers and draws,
    // and the arm reading no page more than one whose WHERE is FALSE, where one a semi-join not
    // shut rules nothing out of reads its rows.
    let path = tmp("pulled-arm-away.snail");
    write(&path, &Catalog::parse(DDL).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for sql in [
        "CREATE TABLE fo.t (a integer NOT NULL, b integer NOT NULL, PRIMARY KEY (a, b))",
        "INSERT INTO fo.src SELECT g, g FROM generate_series(1, 4000) g",
        "INSERT INTO fo.t SELECT g, g FROM generate_series(1, 4000, 2) g",
    ] {
        w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    const SHUT: &str = "EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b IS NULL)";
    let first = format!("SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 AND {SHUT} UNION ALL SELECT 9");
    let second =
        format!("SELECT 9 UNION ALL SELECT k FROM fo.src s WHERE k > 1 AND nextval('fo.q') > 0 AND {SHUT}");
    let other = format!("SELECT k FROM fo.src s WHERE {SHUT} UNION ALL SELECT nextval('fo.q')");
    let counted =
        format!("SELECT count(*) FROM fo.src s WHERE nextval('fo.q') > 0 AND {SHUT} UNION ALL SELECT 9");
    each(
        &mut w,
        &[
            (first.as_str(), rows(&["9"])),
            (
                "SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 \
                 AND k IN (SELECT a FROM fo.t t WHERE t.b = 1 AND t.b = 2) UNION ALL SELECT 9",
                rows(&["9"]),
            ),
            (
                "SELECT k FROM fo.src s WHERE nextval('fo.q') > 0 \
                 AND k = ANY (SELECT a FROM fo.t t WHERE false) UNION ALL SELECT 9",
                rows(&["9"]),
            ),
            (second.as_str(), rows(&["9"])),
            (other.as_str(), rows(&["1"])),
            (counted.as_str(), rows(&["0", "9"])),
            ("SELECT nextval('fo.q')", rows(&["2"])),
        ],
    );
    drop(w);
    // Each in a session of its own, so that no page is found held.
    let pages = |sql: &str| {
        let mut w = Snail::open_writing(&path).unwrap();
        w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).pages_read
    };
    let none = pages("SELECT k FROM fo.src s WHERE false UNION ALL SELECT 9");
    for arm in [
        SHUT,
        "k IN (SELECT a FROM fo.t t WHERE t.b = 1 AND t.b = 2)",
        "k = ANY (SELECT a FROM fo.t t WHERE false)",
    ] {
        let sql = format!("SELECT k FROM fo.src s WHERE {arm} UNION ALL SELECT 9");
        assert_eq!(pages(&sql), none, "{sql}");
    }
    let read = pages("SELECT k FROM fo.src s WHERE EXISTS (SELECT 1 FROM fo.t t WHERE t.a = s.k AND t.b = 1) UNION ALL SELECT 9");
    assert!(read > none, "an arm not shut read {read} pages, one shut {none}");
}

/// `fo.src` beside `fo.g`, its 262,144 rows from 1,001 on, and `fo.h`, one row more: an integer's
/// rows of 32 bytes fit the hash memory, 8 MiB, to `fo.g`'s and pass it at `fo.h`'s.
fn with_hashed(name: &str) -> Snail {
    let path = tmp(&format!("pulled-{name}.snail"));
    let catalog = Catalog::parse(&format!(
        "{DDL} CREATE TABLE fo.g (a integer NOT NULL); CREATE TABLE fo.h (a integer NOT NULL);"
    ))
    .unwrap();
    let ints = |n: i64| {
        let mut v = Values::new(ColumnType::Int4);
        for i in 0..n {
            push_datum(
                &mut v,
                &warren_snail::composed::scalar_in(ColumnType::Int4, &(1001 + i).to_string()).unwrap(),
            );
        }
        Rows { columns: vec![v] }
    };
    write(&path, &catalog, &[("fo.g".into(), ints(262_144)), ("fo.h".into(), ints(262_145))]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO fo.src VALUES (1, 10), (2, 20), (3, 30), (4, 40)")
        .unwrap();
    w
}

#[test]
fn an_in_whose_rows_pass_the_hash_memory_costs_past_every_other() {
    let mut w = with_hashed("hash-memory");
    drawn(
        &mut w,
        &[
            // Its rows fit: hashed, its `=` the cost, read before the dearer draw.
            (
                "SELECT k FROM fo.src WHERE nextval('fo.q') + 0 > 0 AND (k > 3 OR k IN (SELECT a FROM fo.g)) ORDER BY k",
                rows(&["4"]),
                Some("1"),
            ),
            (
                "SELECT k FROM fo.src WHERE (k > 3 OR k IN (SELECT a FROM fo.g)) AND nextval('fo.q') + 0 > 0 ORDER BY k",
                rows(&["4"]),
                Some("1"),
            ),
            (
                "SELECT k FROM fo.src WHERE nextval('fo.q') + 0 > 0 AND (k > 3 OR k = ANY (SELECT a FROM fo.g)) ORDER BY k",
                rows(&["4"]),
                Some("1"),
            ),
            // One row more passes it: read again for each row, past every other.
            (
                "SELECT k FROM fo.src WHERE nextval('fo.q') + 0 > 0 AND (k > 3 OR k IN (SELECT a FROM fo.h)) ORDER BY k",
                rows(&["4"]),
                Some("4"),
            ),
            (
                "SELECT k FROM fo.src WHERE (k > 3 OR k IN (SELECT a FROM fo.h)) AND nextval('fo.q') + 0 > 0 ORDER BY k",
                rows(&["4"]),
                Some("4"),
            ),
            (
                "SELECT k FROM fo.src WHERE nextval('fo.q') + 0 > 0 AND (k > 3 OR k = ANY (SELECT a FROM fo.h)) ORDER BY k",
                rows(&["4"]),
                Some("4"),
            ),
        ],
    );
    // Its subquery's own conditions leave fewer rows along its table's order: they fit, hashed.
    let hashed = |cond: &str| {
        format!(
            "SELECT k FROM fo.src WHERE nextval('fo.q') + 0 > 0 AND (k > 3 OR k IN (SELECT a FROM fo.h WHERE {cond})) ORDER BY k"
        )
    };
    let asked: Vec<(String, Outcome, Option<&str>)> = vec![
        (hashed("a < 100"), rows(&["4"]), Some("1")),
        (hashed("a > 263000"), rows(&["4"]), Some("1")),
        (hashed("a BETWEEN 2000 AND 3000"), rows(&["4"]), Some("1")),
        (hashed("a = 5000"), rows(&["4"]), Some("1")),
        (
            "SELECT k FROM fo.src WHERE nextval('fo.q') + 0 > 0 AND (k > 3 OR k = ANY (SELECT a FROM fo.h WHERE a < 100)) ORDER BY k"
                .into(),
            rows(&["4"]),
            Some("1"),
        ),
        // They leave every row: past every other.
        (hashed("a IS NOT NULL"), rows(&["4"]), Some("4")),
    ];
    let asked: Vec<(&str, Outcome, Option<&str>)> =
        asked.iter().map(|(q, o, n)| (q.as_str(), o.clone(), *n)).collect();
    drawn(&mut w, &asked);
}

#[test]
fn every_item_costing_more_than_ten_operators_is_made_past_the_sort() {
    let mut w = with_t("expensive");
    for sql in [
        "CREATE FUNCTION fo.inv(integer) RETURNS integer LANGUAGE sql STABLE AS \
         'SELECT 10 / ($1 - 3) + count(*)::integer * 0 FROM fo.t'",
        "CREATE FUNCTION fo.lastq() RETURNS bigint LANGUAGE sql STABLE AS 'SELECT last_value FROM fo.q'",
    ] {
        w.execute(sql).unwrap();
    }
    // Under a LIMIT, made only for the rows it keeps.
    each(
        &mut w,
        &[
            ("SELECT k, fo.inv(k) FROM fo.src ORDER BY k LIMIT 2", rows(&["1|-5", "2|-10"])),
            ("SELECT k, fo.inv(k) FROM fo.src ORDER BY v LIMIT 1 OFFSET 1", rows(&["2|-10"])),
            (
                "SELECT k, (SELECT 10 / (s.k - 3) FROM fo.t LIMIT 1) FROM fo.src s ORDER BY k LIMIT 2",
                rows(&["1|-5", "2|-10"]),
            ),
            (
                "SELECT k, (SELECT count(*) FROM fo.t WHERE a = s.k) + 10 / (s.k - 3) FROM fo.src s ORDER BY k LIMIT 2",
                rows(&["1|-3", "2|-9"]),
            ),
            (
                "SELECT k, EXISTS (SELECT 1 FROM fo.t WHERE a = s.k AND 10 / (s.k - 3) > 0) FROM fo.src s ORDER BY k LIMIT 2",
                rows(&["1|f", "2|f"]),
            ),
            // Sorted by it, or with no LIMIT, made for every row.
            ("SELECT k, fo.inv(k) FROM fo.src ORDER BY k", in_inv()),
            ("SELECT k, fo.inv(k) FROM fo.src ORDER BY fo.inv(k) LIMIT 1", in_inv()),
        ],
    );
    // Beside a draw, made after it in each row's turn.
    drawn(
        &mut w,
        &[
            (
                "SELECT k, nextval('fo.q'), fo.lastq() FROM fo.src ORDER BY k DESC",
                rows(&["4|1|1", "3|2|2", "2|3|3", "1|4|4"]),
                Some("4"),
            ),
            (
                "SELECT k, fo.lastq(), nextval('fo.q') FROM fo.src ORDER BY k DESC",
                rows(&["4|1|1", "3|1|2", "2|2|3", "1|3|4"]),
                Some("4"),
            ),
            (
                "SELECT k, nextval('fo.q'), fo.lastq() + 0 FROM fo.src ORDER BY k",
                rows(&["1|1|1", "2|2|2", "3|3|3", "4|4|4"]),
                Some("4"),
            ),
        ],
    );
}

#[test]
fn a_volatile_item_is_made_past_the_sort_and_every_expensive_item_beside_it() {
    let mut w = with_t("volatile-past");
    for sql in [
        "CREATE TABLE fo.u (k integer PRIMARY KEY, v integer)",
        "INSERT INTO fo.u VALUES (1, 10), (2, 20), (3, 30)",
        "CREATE FUNCTION fo.ucount() RETURNS bigint LANGUAGE sql VOLATILE AS 'SELECT count(*) FROM fo.u'",
        "CREATE FUNCTION fo.ssumv() RETURNS bigint LANGUAGE sql STABLE AS 'SELECT sum(v) FROM fo.u'",
        "CREATE FUNCTION fo.lastq() RETURNS bigint LANGUAGE sql STABLE AS 'SELECT last_value FROM fo.q'",
    ] {
        w.execute(sql).unwrap();
    }
    drawn(
        &mut w,
        &[
            // The draw a sort key, made before the sort: an expensive item made beside it in each
            // row's turn, and past the sort where a volatile item that is no sort key stands.
            (
                "SELECT k, fo.lastq() FROM fo.src ORDER BY nextval('fo.q')",
                rows(&["1|1", "2|1", "3|2", "4|3"]),
                Some("4"),
            ),
            (
                "SELECT k, fo.lastq(), fo.ucount() FROM fo.src ORDER BY nextval('fo.q')",
                rows(&["1|4|3", "2|4|3", "3|4|3", "4|4|3"]),
                Some("4"),
            ),
            (
                "SELECT k, fo.ucount(), fo.lastq() FROM fo.src ORDER BY nextval('fo.q')",
                rows(&["1|3|4", "2|3|4", "3|3|4", "4|3|4"]),
                Some("4"),
            ),
            (
                "SELECT k, fo.lastq(), clock_timestamp() IS NOT NULL FROM fo.src ORDER BY nextval('fo.q')",
                rows(&["1|4|t", "2|4|t", "3|4|t", "4|4|t"]),
                Some("4"),
            ),
            (
                "SELECT k, fo.lastq(), timeofday() <> '' FROM fo.src ORDER BY k DESC, nextval('fo.q')",
                rows(&["4|4|t", "3|4|t", "2|4|t", "1|4|t"]),
                Some("4"),
            ),
            (
                "SELECT k, fo.lastq() + 0, fo.ssumv() FROM fo.src ORDER BY nextval('fo.q') DESC",
                rows(&["4|3|60", "3|2|60", "2|1|60", "1|1|60"]),
                Some("4"),
            ),
            (
                "SELECT fo.lastq(), fo.ucount() FROM fo.src GROUP BY k ORDER BY nextval('fo.q')",
                rows(&["4|3", "4|3", "4|3", "4|3"]),
                Some("4"),
            ),
            // A volatile function inlined to what is not volatile, or a volatile item that is a sort
            // key, sends nothing past the sort.
            (
                "SELECT k, fo.lastq(), fo.fu(k, 0) FROM fo.src ORDER BY nextval('fo.q')",
                rows(&["1|1|1", "2|1|2", "3|2|3", "4|3|4"]),
                Some("4"),
            ),
            (
                "SELECT k, fo.lastq(), fo.ucount() FROM fo.src ORDER BY 3, nextval('fo.q')",
                rows(&["1|1|3", "2|1|3", "3|2|3", "4|3|3"]),
                Some("4"),
            ),
            (
                "SELECT k, nextval('fo.q') AS n, fo.lastq() FROM fo.src ORDER BY n",
                rows(&["1|1|1", "2|2|2", "3|3|3", "4|4|4"]),
                Some("4"),
            ),
            (
                "SELECT k, nextval('fo.q') AS n, fo.lastq(), fo.ucount() FROM fo.src ORDER BY n",
                rows(&["1|1|4|3", "2|2|4|3", "3|3|4|3", "4|4|4|3"]),
                Some("4"),
            ),
        ],
    );
    // A volatile item is made in the rows' sorted order, so the row it fails on first is the
    // sort's first.
    const FAILS: &str =
        "CASE WHEN k = 1 THEN 1/(k - 1) = 0 WHEN k = 4 THEN (k::text || 'x')::int = 0 ELSE true END";
    let bad = || Err((Some("22P02"), "invalid input syntax for type integer: \"4x\"".to_string()));
    each(
        &mut w,
        &[
            (
                &format!("SELECT k, clock_timestamp() IS NOT NULL AND {FAILS} FROM fo.src ORDER BY v DESC"),
                bad(),
            ),
            (
                &format!("SELECT k, fo.ucount() > 0 AND {FAILS} FROM fo.src ORDER BY v DESC"),
                bad(),
            ),
            (
                &format!("SELECT k, fo.ssumv() > 0 AND {FAILS}, random() >= 0 FROM fo.src ORDER BY v DESC"),
                bad(),
            ),
            (&format!("SELECT k, now() IS NOT NULL AND {FAILS} FROM fo.src ORDER BY v DESC"), zero()),
            (&format!("SELECT k, fo.ssumv() > 0 AND {FAILS} FROM fo.src ORDER BY v DESC"), zero()),
        ],
    );
    // So too where it costs less than ten operators; one that is not volatile, made beside it, is
    // made before the sort.
    const CHEAP: &str = "2147483647 + (2 - k) + 1 / (k - 4) > 0";
    let range = || Err((Some("22003"), "integer out of range".to_string()));
    each(
        &mut w,
        &[
            (
                &format!("SELECT k, clock_timestamp() IS NOT NULL AND {CHEAP} FROM fo.src ORDER BY v DESC"),
                zero(),
            ),
            (&format!("SELECT k, fo.ucount() > 0 AND {CHEAP} FROM fo.src ORDER BY v DESC"), zero()),
            (&format!("SELECT k, now() IS NOT NULL AND {CHEAP} FROM fo.src ORDER BY v DESC"), range()),
            (&format!("SELECT k, {CHEAP}, fo.ucount() FROM fo.src ORDER BY v DESC"), range()),
        ],
    );
}

#[test]
fn an_array_of_a_subquery_that_draws_holds_each_draw_of_its_rows() {
    let mut w = with_t("array-drawn");
    drawn(
        &mut w,
        &[
            (
                "SELECT ARRAY(SELECT nextval('fo.q') UNION ALL SELECT nextval('fo.q'))",
                rows(&["{1,2}"]),
                Some("2"),
            ),
            (
                "SELECT k, ARRAY(SELECT nextval('fo.q') * 10 + s.k UNION ALL SELECT s.k) FROM fo.src s ORDER BY k",
                rows(&["1|{11,1}", "2|{22,2}", "3|{33,3}", "4|{44,4}"]),
                Some("4"),
            ),
            (
                "SELECT k FROM fo.src s WHERE cardinality(ARRAY(SELECT nextval('fo.q') FROM fo.t WHERE t.a = s.k)) > 1",
                rows(&["1"]),
                Some("4"),
            ),
        ],
    );
}

/// A snail of a schema of its own for the writes that draw: a key, a CHECK, a DEFAULT drawing
/// `fo.q`, rows in `fo.src` and `fo.u`.
fn writing(name: &str) -> Snail {
    let path = tmp(&format!("pulled-{name}.snail"));
    let ddl = "CREATE SCHEMA fo;
         CREATE SEQUENCE fo.q;
         CREATE TABLE fo.src (k integer NOT NULL, v integer, PRIMARY KEY (k));
         CREATE TABLE fo.c (id bigint DEFAULT nextval('fo.q') PRIMARY KEY, b bigint, k integer CHECK (k > 0));
         CREATE TABLE fo.u (k integer PRIMARY KEY, v integer);
         CREATE TABLE fo.dn (id integer PRIMARY KEY, m integer DEFAULT nextval('fo.q'));";
    write(&path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO fo.src VALUES (1, 10), (2, 20), (3, 30), (4, 40)")
        .unwrap();
    w.execute("INSERT INTO fo.u VALUES (1, 10), (2, 20), (3, 30)")
        .unwrap();
    w
}

/// Each statement in a transaction rolled back, the sequence set back before it, with 18.6's answer
/// and the sequence's value after it.
fn rolled_back(w: &mut Snail, asked: &[(&str, Outcome, &str)]) {
    let mut all = Vec::new();
    for (sql, want, after) in asked {
        all.push((RESTART, rows(&["1"])));
        all.push(("BEGIN", rows(&[])));
        all.push((*sql, want.clone()));
        all.push(("ROLLBACK", rows(&[])));
        all.push((DRAWN, rows(&[after])));
    }
    each(w, &all);
}

fn check_c(failing: &str) -> Outcome {
    Err((
        Some("23514"),
        format!(
            "new row for relation \"c\" violates check constraint \"c_k_check\"\nDETAIL:  Failing row \
             contains ({failing})."
        ),
    ))
}

// In a statement that draws, a write takes its rows from the top a row at a time, as 18.6's
// ModifyTable does: each row's question, its write, then its RETURNING, before the next row; a row
// refused stops it before its RETURNING draws.
#[test]
fn a_write_s_rows_take_turns_with_their_returning_where_the_statement_draws() {
    let mut w = writing("returning-turns");
    let asked: Vec<(&str, Outcome, &str)> = vec![
        (
            "INSERT INTO fo.c (k) SELECT k FROM fo.src RETURNING id, k, nextval('fo.q')",
            rows(&["1|1|2", "3|2|4", "5|3|6", "7|4|8"]),
            "8",
        ),
        (
            "INSERT INTO fo.c (b, k) SELECT nextval('fo.q'), k FROM fo.src RETURNING id, b, k, nextval('fo.q')",
            rows(&["2|1|1|3", "5|4|2|6", "8|7|3|9", "11|10|4|12"]),
            "12",
        ),
        (
            "INSERT INTO fo.c (b, k) SELECT nextval('fo.q'), k - 2 FROM fo.src ORDER BY k \
             RETURNING id, b, k, nextval('fo.q')",
            check_c("2, 1, -1"),
            "2",
        ),
        (
            "INSERT INTO fo.c (b, k) SELECT nextval('fo.q'), 3 - k FROM fo.src ORDER BY k \
             RETURNING id, b, k, nextval('fo.q')",
            check_c("8, 7, 0"),
            "8",
        ),
        (
            "INSERT INTO fo.c (k) VALUES (1), (2), (-1) RETURNING id, k, nextval('fo.q')",
            check_c("5, null, -1"),
            "5",
        ),
        (
            "UPDATE fo.u SET v = nextval('fo.q') RETURNING k, v, nextval('fo.q')",
            rows(&["1|1|2", "2|3|4", "3|5|6"]),
            "6",
        ),
        (
            "UPDATE fo.u SET v = nextval('fo.q') WHERE k < 3 RETURNING k, v, currval('fo.q')",
            rows(&["1|1|1", "2|2|2"]),
            "2",
        ),
        (
            "UPDATE fo.u SET v = -nextval('fo.q') WHERE k < 3 RETURNING k, v, nextval('fo.q')",
            rows(&["1|-1|2", "2|-3|4"]),
            "4",
        ),
        (
            "DELETE FROM fo.u WHERE nextval('fo.q') > 0 RETURNING k, nextval('fo.q')",
            rows(&["1|2", "2|4", "3|6"]),
            "6",
        ),
        (
            "DELETE FROM fo.u RETURNING k, nextval('fo.q')",
            rows(&["1|1", "2|2", "3|3"]),
            "3",
        ),
    ];
    rolled_back(&mut w, &asked);
}

// A write in a WITH is pulled a row at a time by its reader, as 18.6 pulls it: each row written and
// returned before the question reads the next, and what no reader finished written after the
// question. Each statement after the one before.
#[test]
fn a_with_s_write_is_pulled_a_row_at_a_time_by_the_question_that_reads_it() {
    let mut w = writing("with-write");
    each(
        &mut w,
        &[
            (
                "WITH x AS (INSERT INTO fo.dn (id) VALUES (1), (2) RETURNING id, m) \
                 SELECT id, m, currval('fo.q') FROM x",
                rows(&["1|1|1", "2|2|2"]),
            ),
            (
                "WITH x AS (INSERT INTO fo.dn (id) VALUES (3), (4) RETURNING id, m) \
                 SELECT id, m, nextval('fo.q') FROM x",
                rows(&["3|3|4", "4|5|6"]),
            ),
            (
                "INSERT INTO fo.dn (id) VALUES (11), (12) RETURNING id, m, currval('fo.q')",
                rows(&["11|7|7", "12|8|8"]),
            ),
            (
                "WITH x AS (INSERT INTO fo.dn (id) VALUES (21), (22) RETURNING m) \
                 SELECT nextval('fo.q')",
                rows(&["9"]),
            ),
            (
                "WITH x AS (INSERT INTO fo.dn (id) VALUES (31), (32) RETURNING id, m) \
                 SELECT id, m, currval('fo.q') FROM x LIMIT 1",
                rows(&["31|12|12"]),
            ),
            (
                "SELECT id, m FROM fo.dn ORDER BY id",
                rows(&[
                    "1|1", "2|2", "3|3", "4|5", "11|7", "12|8", "21|10", "22|11", "31|12", "32|13",
                ]),
            ),
            ("SELECT nextval('fo.q')", rows(&["14"])),
            // An UPDATE in a WITH pulled so, and a DELETE and an UPDATE no reader reads written after.
            (
                "WITH x AS (UPDATE fo.u SET v = nextval('fo.q') WHERE k < 3 RETURNING k, v) \
                 SELECT k, v, nextval('fo.q') FROM x",
                rows(&["1|15|16", "2|17|18"]),
            ),
            (
                "WITH x AS (DELETE FROM fo.u WHERE k = 3 RETURNING k), \
                 y AS (UPDATE fo.u SET v = 0 WHERE k = 1 RETURNING k) SELECT nextval('fo.q')",
                rows(&["19"]),
            ),
            ("SELECT k, v FROM fo.u ORDER BY k", rows(&["1|0", "2|17"])),
            ("SELECT nextval('fo.q')", rows(&["20"])),
            // What no reader finished, the WITH's last write first.
            (
                "WITH x AS (INSERT INTO fo.dn (id) VALUES (41) RETURNING m), \
                 y AS (INSERT INTO fo.dn (id) VALUES (42) RETURNING m) SELECT 1",
                rows(&["1"]),
            ),
            (
                "WITH x AS (INSERT INTO fo.dn (id) VALUES (51), (52) RETURNING m), \
                 y AS (INSERT INTO fo.dn (id) VALUES (53), (54) RETURNING m) SELECT m FROM x LIMIT 1",
                rows(&["23"]),
            ),
            (
                "WITH x AS (INSERT INTO fo.dn (id) VALUES (61) RETURNING m), \
                 y AS (INSERT INTO fo.dn (id) VALUES (62) RETURNING m) SELECT nextval('fo.q')",
                rows(&["27"]),
            ),
            (
                "SELECT id, m FROM fo.dn WHERE id > 40 ORDER BY id",
                rows(&["41|22", "42|21", "51|23", "52|26", "53|24", "54|25", "61|29", "62|28"]),
            ),
            (
                "WITH x AS (UPDATE fo.u SET v = nextval('fo.q') WHERE k = 1 RETURNING k), \
                 y AS (UPDATE fo.u SET v = nextval('fo.q') WHERE k = 2 RETURNING k) SELECT 1",
                rows(&["1"]),
            ),
            ("SELECT k, v FROM fo.u ORDER BY k", rows(&["1|31", "2|30"])),
        ],
    );
}

// A WITH's INSERT … SELECT the statement pulls makes each row as its reader reaches it, as 18.6's
// scan hands each row up through the projection that draws: the row's DEFAULT drawn, then its
// RETURNING, before the next row; MERGE's INSERT clause so too, its RETURNING reading the source.
#[test]
fn a_with_s_insert_from_a_question_draws_each_row_s_defaults_as_the_row_is_reached() {
    let mut w = writing("with-insert-select");
    let asked: Vec<(&str, Outcome, &str)> = vec![
        (
            "WITH x AS (INSERT INTO fo.dn (id) SELECT k FROM fo.src RETURNING id, m, nextval('fo.q')) \
             SELECT * FROM x",
            rows(&["1|1|2", "2|3|4", "3|5|6", "4|7|8"]),
            "8",
        ),
        (
            "WITH x AS (INSERT INTO fo.dn AS t (id) SELECT s.k FROM fo.src s \
             RETURNING t.id, t.m, nextval('fo.q')) SELECT * FROM x",
            rows(&["1|1|2", "2|3|4", "3|5|6", "4|7|8"]),
            "8",
        ),
        (
            "WITH x AS (INSERT INTO fo.dn (id) SELECT s.k FROM fo.src s WHERE NOT EXISTS \
             (SELECT 1 FROM fo.dn AS t WHERE t.id = s.k) RETURNING id, m, nextval('fo.q')) \
             SELECT * FROM x",
            rows(&["1|1|2", "2|3|4", "3|5|6", "4|7|8"]),
            "8",
        ),
        (
            "WITH x AS (INSERT INTO fo.dn (id) SELECT k FROM fo.src RETURNING id, m) \
             SELECT id, m, nextval('fo.q') FROM x",
            rows(&["1|1|2", "2|3|4", "3|5|6", "4|7|8"]),
            "8",
        ),
        (
            "WITH x AS (INSERT INTO fo.dn (id) SELECT k FROM fo.src WHERE k > 1 \
             RETURNING id, m, nextval('fo.q')) SELECT * FROM x",
            rows(&["2|1|2", "3|3|4", "4|5|6"]),
            "6",
        ),
        (
            "WITH x AS (INSERT INTO fo.dn (id) SELECT k FROM fo.src ORDER BY k DESC \
             RETURNING id, m, nextval('fo.q')) SELECT * FROM x",
            rows(&["4|1|2", "3|3|4", "2|5|6", "1|7|8"]),
            "8",
        ),
        (
            "WITH x AS (INSERT INTO fo.dn (id, m) SELECT k, nextval('fo.q') FROM fo.src \
             RETURNING id, m, nextval('fo.q')) SELECT * FROM x",
            rows(&["1|1|2", "2|3|4", "3|5|6", "4|7|8"]),
            "8",
        ),
        (
            "WITH x AS (INSERT INTO fo.dn (id) SELECT k FROM fo.src RETURNING id, m, nextval('fo.q')) \
             SELECT * FROM x LIMIT 2",
            rows(&["1|1|2", "2|3|4"]),
            "8",
        ),
        (
            "WITH x AS (INSERT INTO fo.dn (id) SELECT k FROM fo.src UNION ALL SELECT 9 \
             RETURNING id, m, nextval('fo.q')) SELECT * FROM x",
            rows(&["1|1|2", "2|3|4", "3|5|6", "4|7|8", "9|9|10"]),
            "10",
        ),
        (
            "WITH x AS (INSERT INTO fo.c (b) SELECT k FROM fo.src RETURNING id, b, nextval('fo.q')) \
             SELECT * FROM x",
            rows(&["1|1|2", "3|2|4", "5|3|6", "7|4|8"]),
            "8",
        ),
        (
            "WITH x AS (INSERT INTO fo.c (b, k) SELECT k, 2 - k FROM fo.src \
             RETURNING id, b, nextval('fo.q')) SELECT * FROM x",
            check_c("3, 2, 0"),
            "3",
        ),
        (
            "WITH x AS (INSERT INTO fo.dn (id) SELECT k FROM fo.src RETURNING id, m) \
             SELECT x.id, x.m, nextval('fo.q') FROM x JOIN fo.src s ON s.k = x.id ORDER BY x.id",
            rows(&["1|1|5", "2|2|6", "3|3|7", "4|4|8"]),
            "8",
        ),
        (
            "MERGE INTO fo.dn t USING fo.src s ON t.id = s.k WHEN NOT MATCHED THEN \
             INSERT (id) VALUES (s.k) RETURNING t.id, t.m, nextval('fo.q')",
            rows(&["1|1|2", "2|3|4", "3|5|6", "4|7|8"]),
            "8",
        ),
        (
            "MERGE INTO fo.dn t USING fo.src s ON t.id = s.k WHEN NOT MATCHED THEN \
             INSERT (id) VALUES (s.k) RETURNING t.id, t.m, nextval('fo.q'), s.v",
            rows(&["1|1|2|10", "2|3|4|20", "3|5|6|30", "4|7|8|40"]),
            "8",
        ),
        (
            "MERGE INTO fo.dn t USING fo.src s ON t.id = s.k WHEN NOT MATCHED THEN \
             INSERT (id) VALUES (s.k) RETURNING t.id, t.m, s.v",
            rows(&["1|1|10", "2|2|20", "3|3|30", "4|4|40"]),
            "4",
        ),
        (
            "MERGE INTO fo.u t USING fo.src s ON t.k = s.k WHEN MATCHED THEN UPDATE SET v = 0 \
             WHEN NOT MATCHED THEN INSERT VALUES (s.k, s.v) RETURNING merge_action(), t.k, \
             nextval('fo.q')",
            rows(&["UPDATE|1|1", "UPDATE|2|2", "UPDATE|3|3", "INSERT|4|4"]),
            "4",
        ),
        (
            "MERGE INTO fo.u t USING fo.src s ON t.k = s.k WHEN MATCHED THEN \
             UPDATE SET v = nextval('fo.q') WHEN NOT MATCHED THEN INSERT VALUES (s.k, nextval('fo.q')) \
             RETURNING merge_action(), t.k, t.v, s.v",
            rows(&["UPDATE|1|1|10", "UPDATE|2|2|20", "UPDATE|3|3|30", "INSERT|4|4|40"]),
            "4",
        ),
    ];
    rolled_back(&mut w, &asked);
}

#[test]
fn a_distinct_under_a_cut_makes_every_row_before_it_hands_one_on() {
    let mut w = snail("distinct-cut");
    w.execute(
        "INSERT INTO fo.src SELECT i, CASE WHEN i = 3000 THEN 2 ELSE 10 + i % 7 END \
         FROM generate_series(5, 4000) i",
    )
    .unwrap();
    each(
        &mut w,
        &[
            // The row that refuses lies blocks past the first row each keeps.
            ("SELECT DISTINCT v, 1/(v - 2) FROM fo.src LIMIT 1", zero()),
            ("SELECT x FROM (SELECT DISTINCT v, 1/(v - 2) AS x FROM fo.src) q LIMIT 1", zero()),
            ("WITH q AS (SELECT DISTINCT v, 1/(v - 2) AS x FROM fo.src) SELECT x FROM q LIMIT 1", zero()),
            ("SELECT DISTINCT v, 1/(v - 2) FROM fo.src OFFSET 3990", zero()),
            ("SELECT DISTINCT v, 1/(v - 2) FROM fo.src GROUP BY v LIMIT 1", zero()),
            ("SELECT DISTINCT v, 100/(count(*) - 1) FROM fo.src GROUP BY v LIMIT 1", zero()),
            ("SELECT DISTINCT v, v / 10 FROM fo.src WHERE k < 3000 ORDER BY v LIMIT 2", rows(&["10|1", "11|1"])),
            ("SELECT count(*) FROM (SELECT DISTINCT v, 1/(v - 2) FROM fo.src WHERE k <> 3000 LIMIT 1) q", rows(&["1"])),
            ("SELECT DISTINCT v / 100 FROM fo.src LIMIT 1", rows(&["0"])),
            // Along the key it leads with, each row its own run: the first kept, as 18.6 reads it.
            ("SELECT DISTINCT k, 1/(v - 2) FROM fo.src LIMIT 1", rows(&["1|0"])),
        ],
    );
}

// A DISTINCT along an order leading with one of its columns reads a run of that column at a time,
// each run sorted by its items before its rows are handed on, as 18.6's Incremental Sort hands a
// presorted group to its Unique: 18.6's rows, a row that refuses in a run its cut never reaches
// never made, an ORDER BY of the run's column sorting nothing, nothing written.
#[test]
fn a_distinct_along_its_leading_column_hands_each_run_on_sorted() {
    let path = tmp("pulled-distinct-runs.snail");
    let ddl = "CREATE SCHEMA fo; CREATE TABLE fo.p (id bigint NOT NULL, owner bigint NOT NULL, \
               at bigint NOT NULL, PRIMARY KEY (id)); CREATE INDEX p_owner ON fo.p (owner, at) INCLUDE (id);";
    write(&path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
    Snail::open_writing(&path)
        .unwrap()
        .execute("INSERT INTO fo.p SELECT i, (i * 7919) % 512, 16384 - i FROM generate_series(0, 16383) i")
        .unwrap();
    // At 64 KiB the strand wins and the runs come along it.
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("pulled-distinct-runs");
    let _ = std::fs::create_dir_all(&dir);
    let asked = |q: &str| {
        let mut s = fresh(&path);
        s.size_rounds(Sizes::of(65_536).in_dir(&dir));
        let (b, round) = s.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
        weather::exact(q, &round);
        let rows: Vec<String> = s
            .text_of(&b)
            .unwrap()
            .into_iter()
            .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
            .collect();
        (rows, round)
    };
    let (_, all) = asked("SELECT p.owner, p.id FROM fo.p p");
    for (q, want) in [
        ("SELECT DISTINCT p.owner, p.id % 3 FROM fo.p p LIMIT 4", vec!["0|0", "0|1", "0|2", "1|0"]),
        ("SELECT DISTINCT p.id % 3, p.owner FROM fo.p p LIMIT 4", vec!["0|0", "1|0", "2|0", "0|1"]),
        ("SELECT DISTINCT p.owner, p.id % 3 FROM fo.p p ORDER BY p.owner LIMIT 4", vec!["0|0", "0|1", "0|2", "1|0"]),
        ("SELECT DISTINCT p.owner, p.id % 3 FROM fo.p p WHERE p.owner > 500 LIMIT 5", vec!["501|0", "501|1", "501|2", "502|0", "502|1"]),
        // Owner 3's run would divide by zero.
        ("SELECT DISTINCT p.owner, 10/(p.owner - 3) FROM fo.p p LIMIT 1", vec!["0|-3"]),
        ("SELECT DISTINCT p.owner, 10/(p.owner - 3) FROM fo.p p ORDER BY p.owner LIMIT 1", vec!["0|-3"]),
    ] {
        let (got, round) = asked(q);
        assert_eq!(got, want, "{q}");
        assert_eq!(round.spill_pages_written, 0, "{q}: {round:?}");
        // Its WHERE narrows no read of the strand: its pages are C265's question.
        if !q.contains("WHERE") {
            assert!(round.column_pages_read < all.column_pages_read, "{q}: {round:?}");
        }
    }
}

// A run along the strand past the room is sorted as any sort is, its rows held in the room and
// those past it written to the round's file and read back once, as 18.6's Incremental Sort sorts a
// group past work_mem: 18.6's rows past the room and within it, nothing written within it.
#[test]
fn a_distinct_s_run_past_the_room_is_sorted_and_spilled_as_any_sort() {
    let path = tmp("pulled-distinct-run-past.snail");
    let ddl = "CREATE SCHEMA fo; CREATE TABLE fo.p (id bigint NOT NULL, owner bigint NOT NULL, \
               at bigint NOT NULL, PRIMARY KEY (id)); CREATE INDEX p_owner ON fo.p (owner, at) INCLUDE (id);";
    write(&path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
    Snail::open_writing(&path)
        .unwrap()
        .execute("INSERT INTO fo.p SELECT i, i % 4, 16384 - i FROM generate_series(0, 16383) i")
        .unwrap();
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("pulled-distinct-run-past");
    let _ = std::fs::create_dir_all(&dir);
    let asked = |q: &str, room: Option<u64>| {
        let mut s = fresh(&path);
        if let Some(b) = room {
            s.size_rounds(Sizes::of(b).in_dir(&dir));
        }
        let (b, round) = s.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
        weather::exact(q, &round);
        let rows: Vec<String> = s
            .text_of(&b)
            .unwrap()
            .into_iter()
            .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
            .collect();
        (rows, round, s.held_most().1)
    };
    let whole = "SELECT DISTINCT p.owner, p.id % 999 FROM fo.p p ORDER BY p.owner";
    for (q, want) in [
        ("SELECT DISTINCT p.owner, p.id % 999 FROM fo.p p ORDER BY p.owner LIMIT 3 OFFSET 1499", vec!["1|500", "1|501", "1|502"]),
        ("SELECT DISTINCT p.owner, p.id % 999 FROM fo.p p ORDER BY p.owner LIMIT 3 OFFSET 997", vec!["0|997", "0|998", "1|0"]),
        ("SELECT DISTINCT p.owner, p.id FROM fo.p p ORDER BY p.owner LIMIT 3 OFFSET 4095", vec!["0|16380", "1|1", "1|5"]),
        ("SELECT DISTINCT p.owner, p.id % 999 FROM fo.p p LIMIT 2 OFFSET 2000", vec!["2|2", "2|3"]),
    ] {
        let (past, round, most) = asked(q, Some(65_536));
        assert_eq!(past, want, "{q}");
        assert!(round.spill_pages_written > 0, "{q}: {round:?}");
        assert_eq!(round.spill_pages_read, round.spill_pages_written, "{q}: {round:?}");
        assert!(most < 3 * 65_536, "{q}: {most}");
        let (within, wround, _) = asked(q, None);
        assert_eq!(within, want, "{q}");
        assert_eq!(wround.spill_pages_written, 0, "{q}: {wround:?}");
        assert_eq!(wround.column_pages_read, round.column_pages_read, "{q}");
    }
    let (past, round, most) = asked(whole, Some(65_536));
    assert!(round.spill_pages_written > 0 && most < 3 * 65_536, "{round:?} {most}");
    let (within, wround, _) = asked(whole, None);
    assert_eq!(wround.spill_pages_written, 0, "{wround:?}");
    assert_eq!(past.len(), 3996);
    assert_eq!(past, within);
    let mut sorted = past.clone();
    sorted.sort_by_key(|r| {
        let (o, m) = r.split_once('|').unwrap();
        (o.parse::<i64>().unwrap(), m.parse::<i64>().unwrap())
    });
    assert_eq!(past, sorted);
}

// At the default room a DISTINCT under its cut is priced along the strand its runs come by, no
// further than its cut's rows, as 18.6 takes its Incremental Sort under a Limit: 18.6's rows, read
// along the strand in a few pages; an ORDER BY leading with the runs' column reads along the strand
// leading with it; with no cut the strand is priced whole and the table's own order read.
#[test]
fn a_distinct_under_its_cut_reads_along_its_runs_at_the_default_room() {
    let path = tmp("pulled-distinct-default-room.snail");
    let ddl = "CREATE SCHEMA fo; CREATE TABLE fo.p (id bigint NOT NULL, owner bigint NOT NULL, \
               at bigint NOT NULL, PRIMARY KEY (id)); CREATE INDEX p_owner ON fo.p (owner, at) INCLUDE (id);";
    write(&path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
    Snail::open_writing(&path)
        .unwrap()
        .execute("INSERT INTO fo.p SELECT i, (i * 7919) % 512, 16384 - i FROM generate_series(0, 16383) i")
        .unwrap();
    let asked = |q: &str| {
        let mut s = fresh(&path);
        let (b, round) = s.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
        weather::exact(q, &round);
        let rows: Vec<String> = s
            .text_of(&b)
            .unwrap()
            .into_iter()
            .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
            .collect();
        (rows, round)
    };
    let (_, all) = asked("SELECT p.owner, p.id FROM fo.p p");
    for (q, want) in [
        ("SELECT DISTINCT p.owner, p.id % 3 FROM fo.p p LIMIT 4", vec!["0|0", "0|1", "0|2", "1|0"]),
        ("SELECT DISTINCT p.owner FROM fo.p p LIMIT 4", vec!["0", "1", "2", "3"]),
        ("SELECT DISTINCT p.owner, p.id FROM fo.p p ORDER BY p.owner LIMIT 3", vec!["0|0", "0|512", "0|1024"]),
        // Owner 3's run would divide by zero.
        ("SELECT DISTINCT p.owner, 10/(p.owner - 3) FROM fo.p p LIMIT 1", vec!["0|-3"]),
    ] {
        let (got, round) = asked(q);
        assert_eq!(got, want, "{q}");
        assert!(round.column_pages_read * 8 < all.column_pages_read, "{q}: {round:?}");
    }
    let (got, round) = asked("SELECT DISTINCT p.owner, p.id % 3 FROM fo.p p");
    assert_eq!(got.len(), 1536);
    assert_eq!(round.column_pages_read, all.column_pages_read);
}
