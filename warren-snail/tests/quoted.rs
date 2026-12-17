//! A literal holding two quotes in a row, or a quote after a backslash, read alike wherever the
//! statement it stands in is written out and read again: a derived table taken up, a step, a
//! subquery, a write's rows found and its values set; each answer PostgreSQL 18.6's.
#![cfg(feature = "standalone")]

mod weather;

use arrow::array::{Array, RecordBatch};
use warren_snail::catalog::Catalog;
use warren_snail::read::Snail;
use warren_snail::write::Rows;
use weather::{texts_or_ints, tmp, write};

const ROWS: &str = "INSERT INTO s.t VALUES (1, 'it''s'), (2, 'it''''s'), (3, 'a\\'), \
                    (4, 'a\\''b'), (5, 'x'), (6, 'q''''z'), (7, 'r\\''z'), (8, 'q''z'), (9, 'r')";

/// A snail of one table, `s.t (id, k)`, holding `ROWS`.
fn snail_of(name: &str) -> Snail {
    let path = tmp(&format!("quoted-{name}.snail"));
    let catalog =
        Catalog::parse("CREATE SCHEMA s; CREATE TABLE s.t (id integer PRIMARY KEY, k text);").unwrap();
    let empty = Rows {
        columns: catalog.tables[0]
            .columns
            .iter()
            .map(|c| warren_snail::values::Values::new(c.ty))
            .collect(),
    };
    write(&path, &catalog, &[("s.t".into(), empty)]).unwrap();
    let mut snail = Snail::open_writing(&path).unwrap();
    snail.execute(ROWS).unwrap();
    snail
}

/// Each row of an answer, its values joined by `|`, a NULL empty, the rows by `;`.
fn rows(b: &RecordBatch) -> String {
    (0..b.num_rows())
        .map(|r| {
            (0..b.num_columns())
                .map(|c| match b.column(c).is_null(r) {
                    true => String::new(),
                    false => texts_or_ints(b.column(c).as_ref(), r).unwrap_or_default(),
                })
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect::<Vec<_>>()
        .join(";")
}

fn asked(s: &mut Snail, q: &str) -> String {
    match s.ask(q, None) {
        Ok((b, _)) => rows(&b),
        Err(e) => panic!("{q}: {e}"),
    }
}

#[test]
fn a_literal_of_quotes_in_a_row_or_after_a_backslash_is_read_alike_in_every_question() {
    let mut s = snail_of("questions");
    for (q, want) in [
        ("SELECT id FROM s.t WHERE k = 'q''''z'", "6"),
        ("SELECT 'r\\''z'", "r\\'z"),
        ("SELECT id FROM s.t WHERE k = 'r\\''z'", "7"),
        ("SELECT id FROM (SELECT id, k FROM s.t WHERE k = 'q''''z') q", "6"),
        ("SELECT id FROM (SELECT id, k FROM s.t WHERE k = 'r\\''z') q", "7"),
        ("SELECT id FROM (SELECT id, k FROM s.t) q WHERE k = 'q''''z'", "6"),
        ("SELECT id FROM (SELECT id, k FROM s.t) q WHERE k = 'r\\''z'", "7"),
        ("SELECT q.z FROM (SELECT 'q''''z' AS z) q", "q''z"),
        ("SELECT q.z FROM (SELECT 'r\\''z' AS z) q", "r\\'z"),
        ("WITH q AS (SELECT id, k FROM s.t) SELECT id FROM q WHERE k = 'q''''z'", "6"),
        ("WITH q AS (SELECT id, k FROM s.t) SELECT id FROM q WHERE k = 'r\\''z'", "7"),
        ("WITH q AS (SELECT id, k FROM s.t WHERE k = 'r\\''z') SELECT id FROM q", "7"),
        ("SELECT id FROM s.t WHERE k IN (SELECT 'r\\''z')", "7"),
        (
            "SELECT id FROM s.t a WHERE EXISTS (SELECT 1 FROM s.t b WHERE b.id = a.id AND b.k = 'r\\''z')",
            "7",
        ),
        ("SELECT a.id FROM s.t a JOIN s.t b ON a.id = b.id WHERE b.k = 'r\\''z'", "7"),
        ("SELECT a.id FROM s.t a JOIN (SELECT id FROM s.t WHERE k = 'q''''z') b ON a.id = b.id", "6"),
        ("SELECT k, count(*) FROM s.t GROUP BY k HAVING k = 'r\\''z'", "r\\'z|1"),
        (
            "SELECT id FROM s.t WHERE k = 'r\\''z' UNION ALL SELECT id FROM s.t WHERE k = 'q''''z' ORDER BY 1",
            "6;7",
        ),
        ("SELECT id FROM s.t WHERE k LIKE 'r\\\\''%' ORDER BY id", "7"),
        ("SELECT id FROM s.t WHERE k = ANY (ARRAY['q''''z', 'r\\''z']) ORDER BY id", "6;7"),
        ("SELECT id FROM (SELECT DISTINCT id, k FROM s.t) q WHERE k = 'r\\''z'", "7"),
        (
            "SELECT id FROM (SELECT id, k FROM s.t UNION ALL SELECT 0, 'q''''z') q WHERE k = 'q''''z' ORDER BY id",
            "0;6",
        ),
        (
            "WITH RECURSIVE r(n, s) AS (SELECT 1, 'q''''z' UNION ALL SELECT n + 1, s || 'r\\''z' FROM r \
             WHERE n < 2) SELECT n, s FROM r",
            "1|q''z;2|q''zr\\'z",
        ),
        // An escaped literal keeps its escapes as 18.6 reads them, wherever it is written out.
        ("SELECT id FROM s.t WHERE k = E'r\\\\\\'z'", "7"),
        ("SELECT id FROM (SELECT id, k FROM s.t WHERE k = E'q\\'\\'z') q", "6"),
        ("WITH q AS (SELECT id, k FROM s.t) SELECT id FROM q WHERE k = E'r\\\\\\'z'", "7"),
        ("SELECT E'\\'', E'\\\\', E'a\\\\\\\\b', E'\\'\\''", "'|\\|a\\\\b|''"),
        ("SELECT E'\\x41\\101\\u0041\\U00000041', E'a\\qb'", "AAAA|aqb"),
        ("WITH q AS (SELECT E'\\'\\\\' AS e) SELECT e FROM q", "'\\"),
        ("SELECT id FROM (SELECT id, k FROM s.t WHERE k = $$r\\'z$$) q", "7"),
    ] {
        assert_eq!(asked(&mut s, q), want, "{q}");
    }
}

#[test]
fn a_write_finds_and_sets_a_literal_of_quotes_in_a_row_or_after_a_backslash_as_written() {
    let every = "SELECT id, k FROM s.t ORDER BY id";
    for (i, (w, want)) in [
        (
            "UPDATE s.t SET id = id + 10 WHERE k = 'q''''z'",
            "1|it's;2|it''s;3|a\\;4|a\\'b;5|x;7|r\\'z;8|q'z;9|r;16|q''z",
        ),
        (
            "UPDATE s.t SET id = id + 10 WHERE k = 'r\\''z'",
            "1|it's;2|it''s;3|a\\;4|a\\'b;5|x;6|q''z;8|q'z;9|r;17|r\\'z",
        ),
        (
            "DELETE FROM s.t WHERE k = 'q''''z'",
            "1|it's;2|it''s;3|a\\;4|a\\'b;5|x;7|r\\'z;8|q'z;9|r",
        ),
        (
            "DELETE FROM s.t WHERE k = 'r\\''z'",
            "1|it's;2|it''s;3|a\\;4|a\\'b;5|x;6|q''z;8|q'z;9|r",
        ),
        (
            "UPDATE s.t SET k = CASE id WHEN 5 THEN 'q''''z' ELSE k END",
            "1|it's;2|it''s;3|a\\;4|a\\'b;5|q''z;6|q''z;7|r\\'z;8|q'z;9|r",
        ),
        (
            "UPDATE s.t SET k = CASE WHEN id = 5 THEN 'r\\''z' ELSE k END",
            "1|it's;2|it''s;3|a\\;4|a\\'b;5|r\\'z;6|q''z;7|r\\'z;8|q'z;9|r",
        ),
        (
            "UPDATE s.t SET k = k || 'q''''z' WHERE id = 5",
            "1|it's;2|it''s;3|a\\;4|a\\'b;5|xq''z;6|q''z;7|r\\'z;8|q'z;9|r",
        ),
        (
            "UPDATE s.t SET id = t.id + 10 FROM (SELECT 'q''''z' AS z) z WHERE k = z.z",
            "1|it's;2|it''s;3|a\\;4|a\\'b;5|x;7|r\\'z;8|q'z;9|r;16|q''z",
        ),
        (
            "UPDATE s.t a SET id = a.id + 10 FROM s.t b WHERE a.id = b.id AND b.k = 'r\\''z'",
            "1|it's;2|it''s;3|a\\;4|a\\'b;5|x;6|q''z;8|q'z;9|r;17|r\\'z",
        ),
        (
            "DELETE FROM s.t a USING s.t b WHERE a.id = b.id AND b.k = 'r\\''z'",
            "1|it's;2|it''s;3|a\\;4|a\\'b;5|x;6|q''z;8|q'z;9|r",
        ),
        (
            "DELETE FROM s.t WHERE id IN (SELECT id FROM s.t WHERE k = 'q''''z')",
            "1|it's;2|it''s;3|a\\;4|a\\'b;5|x;7|r\\'z;8|q'z;9|r",
        ),
        (
            "INSERT INTO s.t SELECT id + 20, k || 'q''''z' FROM s.t WHERE k = 'q''''z'",
            "1|it's;2|it''s;3|a\\;4|a\\'b;5|x;6|q''z;7|r\\'z;8|q'z;9|r;26|q''zq''z",
        ),
        (
            "INSERT INTO s.t VALUES (6, 'y') ON CONFLICT (id) DO UPDATE SET k = 'r\\''z' \
             WHERE s.t.k = 'q''''z'",
            "1|it's;2|it''s;3|a\\;4|a\\'b;5|x;6|r\\'z;7|r\\'z;8|q'z;9|r",
        ),
        (
            "WITH z AS (SELECT 'q''''z' AS z) UPDATE s.t SET id = id + 10 WHERE k = (SELECT z FROM z)",
            "1|it's;2|it''s;3|a\\;4|a\\'b;5|x;7|r\\'z;8|q'z;9|r;16|q''z",
        ),
        (
            "WITH d AS (DELETE FROM s.t WHERE k = 'q''''z' RETURNING id) SELECT id FROM d",
            "1|it's;2|it''s;3|a\\;4|a\\'b;5|x;7|r\\'z;8|q'z;9|r",
        ),
        (
            "UPDATE s.t SET k = E'r\\\\\\'z' WHERE k = E'r\\\\\\'z' OR id = 5",
            "1|it's;2|it''s;3|a\\;4|a\\'b;5|r\\'z;6|q''z;7|r\\'z;8|q'z;9|r",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut s = snail_of(&format!("write-{i}"));
        if let Err(e) = s.execute(w) {
            panic!("{w}: {e}");
        }
        assert_eq!(asked(&mut s, every), want, "{w}");
    }
}

#[test]
fn a_literal_of_quotes_in_a_row_or_after_a_backslash_is_kept_as_written_where_it_is_declared() {
    // Each block on a snail of its own: a statement's rows, "" for one that returns none, or the
    // SQLSTATE it is refused with.
    let blocks: &[&[(&str, &str)]] = &[
        &[
            ("CREATE VIEW s.v AS SELECT id, k FROM s.t WHERE k = 'q''''z' OR k = 'r\\''z'", ""),
            ("SELECT id FROM s.v ORDER BY id", "6;7"),
        ],
        &[
            (
                "CREATE TABLE s.c (id integer PRIMARY KEY, k text DEFAULT 'q''''z' \
                 CHECK (k <> 'r\\''z'), m text GENERATED ALWAYS AS (k || 'r\\''z') STORED)",
                "",
            ),
            ("INSERT INTO s.c (id) VALUES (1)", ""),
            ("INSERT INTO s.c (id, k) VALUES (2, 'r\\''z')", "23514"),
            ("INSERT INTO s.c (id, k) VALUES (3, 'q''z')", ""),
            ("SELECT id, k, m FROM s.c ORDER BY id", "1|q''z|q''zr\\'z;3|q'z|q'zr\\'z"),
        ],
        &[
            ("CREATE INDEX ON s.t (k) WHERE k <> 'q''''z'", ""),
            ("SELECT id FROM s.t WHERE k <> 'q''''z' AND k = 'r\\''z'", "7"),
            ("SELECT id FROM s.t WHERE k = 'q''''z'", "6"),
        ],
        &[
            ("ALTER TABLE s.t ADD CONSTRAINT nk CHECK (k <> 'q''''z' OR id = 6)", ""),
            ("INSERT INTO s.t VALUES (40, 'q''''z')", "23514"),
            ("INSERT INTO s.t VALUES (41, 'r\\''z')", ""),
            ("SELECT id FROM s.t WHERE id > 39 ORDER BY id", "41"),
        ],
        &[
            ("CREATE TABLE s.l (id integer PRIMARY KEY, k text)", ""),
            (
                "CREATE RULE rl AS ON INSERT TO s.l DO ALSO INSERT INTO s.t VALUES (NEW.id, NEW.k || 'r\\''z')",
                "",
            ),
            ("INSERT INTO s.l VALUES (50, 'q''''z')", ""),
            ("SELECT id, k FROM s.t WHERE id = 50", "50|q''zr\\'z"),
        ],
        &[
            (
                "CREATE FUNCTION s.f(x text) RETURNS boolean LANGUAGE sql RETURN x = 'q''''z' OR x = 'r\\''z'",
                "",
            ),
            ("SELECT id FROM s.t WHERE s.f(k) ORDER BY id", "6;7"),
        ],
        &[
            ("CREATE VIEW s.u AS SELECT id, k FROM s.t WHERE k <> 'r\\''z' WITH CHECK OPTION", ""),
            ("INSERT INTO s.u VALUES (30, 'q''''z')", ""),
            ("INSERT INTO s.u VALUES (31, 'r\\''z')", "44000"),
            ("SELECT id, k FROM s.t WHERE id > 29 ORDER BY id", "30|q''z"),
        ],
        &[
            ("CREATE DOMAIN s.d AS text CHECK (VALUE <> 'r\\''z')", ""),
            ("SELECT CAST('q''''z' AS s.d)", "q''z"),
            ("SELECT CAST('r\\''z' AS s.d)", "23514"),
        ],
    ];
    for (i, block) in blocks.iter().enumerate() {
        let mut s = snail_of(&format!("declared-{i}"));
        for (st, want) in block.iter() {
            let got = match st.starts_with("SELECT") {
                true => s.ask(st, None).map(|(b, _)| rows(&b)),
                false => s.execute(st).map(|_| String::new()),
            };
            let got = got.unwrap_or_else(|e| e.sqlstate().unwrap_or("none").to_string());
            assert_eq!(&got, want, "{st}");
        }
    }
}

#[test]
fn a_quote_after_a_backslash_is_read_as_18_6_reads_it_on_every_path() {
    // standard_conforming_strings on: a backslash in a plain literal is a character like any other.
    let mut s = snail_of("backslash");
    for (q, want) in [
        ("SELECT 'a\\''b'", "a\\'b"),
        ("SELECT id FROM s.t WHERE k = 'a\\''b'", "4"),
        ("SELECT id, k || 'a\\''b' FROM s.t WHERE id = 4", "4|a\\'ba\\'b"),
        ("SELECT length('a\\''b'), position('\\''' IN 'a\\''b')", "4|2"),
        ("SELECT id FROM (SELECT id, k FROM s.t WHERE k = 'a\\''b') q", "4"),
        ("SELECT id FROM (SELECT id, k FROM s.t) q WHERE k = 'a\\''b'", "4"),
        ("SELECT q.z FROM (SELECT 'a\\''b' AS z) q", "a\\'b"),
        ("SELECT id FROM s.t WHERE k = E'a\\\\\\'b'", "4"),
        ("SELECT E'a\\\\\\'b', E'a\\'\\'b'", "a\\'b|a''b"),
        ("SELECT id FROM (SELECT id, k FROM s.t) q WHERE k = E'a\\\\\\'b'", "4"),
    ] {
        assert_eq!(asked(&mut s, q), want, "{q}");
    }
}
