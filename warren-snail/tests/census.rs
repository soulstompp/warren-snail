//! The read path's census classes the snail refused where PostgreSQL 18.6 answers
//! (`ledgers/census-audit.md`, *Asked again at line 5's `3b78706`*), each answered as 18.6 answers
//! it over the census's own tables: a comparison the question path does not read by its keys, read
//! a row at a time; an array's type from the other side, ALL, LIKE and ILIKE over an array, ANY of
//! a VALUES list; a join across types or on no key; a select item, and a column its group's
//! primary key decides; a cast to a bit string, a type's name called; a literal's spellings;
//! pg_catalog's own named by it; pg_size_pretty; the spellings sqlparser does not read, ONLY and a
//! star after a relation among them; a table's alias as its whole row under an aggregate, of its
//! row type and NULL where an outer join left it; a composite column's field set; and xmin refused
//! by name. Every expected answer is 18.6's, read on the same tables and rows (`ledgers/wrong.md`,
//! phases 14 and 16). A snail writes on its own only with
//! `standalone`, as `tests/casts.rs`.
#![cfg(feature = "standalone")]

mod weather;

use arrow::record_batch::RecordBatch;
use std::path::PathBuf;
use warren_snail::catalog::Catalog;
use warren_snail::read::{Snail, Snails};
use weather::{tmp, write};

/// The census's tables: `a` six rows, two to each `g`; `b` eight, `b_a` on its `a_id`; `m` three
/// keyed by a numeric; `t` five, a column of each kind, NULLs in its fourth; `s.z` two.
const DDL: &str = "CREATE TYPE pair AS (f integer, s text);\n\
    CREATE SEQUENCE sq;\n\
    CREATE TABLE a (id integer PRIMARY KEY, g integer NOT NULL, name text);\n\
    CREATE TABLE b (id integer PRIMARY KEY, a_id integer NOT NULL, v integer, w numeric(10,2));\n\
    CREATE INDEX b_a ON b (a_id);\n\
    CREATE TABLE m (k numeric(12,2) PRIMARY KEY, label character(5), dbl double precision);\n\
    CREATE TABLE t (id integer PRIMARY KEY, n integer, big bigint, num double precision, d numeric, \
        arr integer[], tags text[], e text, tm timestamp, dt date, f boolean, j jsonb, iv interval, \
        pr pair);";

/// The schema `s`, a snail of its own beside the census's, and its rows.
const S_DDL: &str = "CREATE SCHEMA s; CREATE TABLE s.z (id integer PRIMARY KEY, g integer);";
const S_ROWS: &str = "INSERT INTO s.z VALUES (1, 10), (2, 20)";

const ROWS: &[&str] = &[
    "INSERT INTO a VALUES (1, 10, 'one'), (2, 10, 'two'), (3, 20, 'three'), (4, 20, 'four'), \
     (5, 30, 'five'), (6, 30, 'six')",
    "INSERT INTO b VALUES (1, 1, 100, 1.50), (2, 1, 200, 2.00), (3, 2, 300, 10.00), \
     (4, 3, 400, 20.00), (5, 3, 500, 25.00), (6, 4, 600, NULL), (7, 5, 700, 3.25), (8, 6, 800, 4.00)",
    "INSERT INTO m VALUES (10.00, 'one', 1.5), (20.00, 'two', 2), (25.00, 'three', 25)",
    "INSERT INTO t VALUES \
     (1, 1, 1, 1.25, 0.5, '{1,2,3}', '{red,blue}', 'Apple pie', '2026-01-10 08:00:00', '2026-01-05', \
      true, '{\"a\": \"x\"}', '2 hours', ROW(1, 'one')), \
     (2, 2, 7, 2.5, 1.5, '{4,5}', '{green}', 'Banana bread', '2026-01-20 09:30:00', '2026-01-25', \
      false, '{\"a\": \"y\"}', '3 hours', ROW(2, 'two')), \
     (3, 3, 9, 3.75, 2.5, '{6}', '{blue}', 'cherry tart', '2026-02-10 10:00:00', '2026-02-15', \
      true, '{\"a\": \"z\", \"b\": 1}', '90 minutes', ROW(3, 'three')), \
     (4, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL), \
     (5, 5, 5, 5.0, 3.5, '{7,8}', '{red}', 'apple cake', '2026-03-01 12:00:00', '2026-03-05', \
      false, '{\"a\": \"x\"}', '30 minutes', ROW(5, 'five'))",
];

/// A snail of the census's tables and rows, at a path of the test's name; beside it, at the path
/// `beside` gives, the snail of `s`, holding `s.z`: a snail is one schema.
fn census(name: &str) -> PathBuf {
    let path = tmp(&format!("census-{name}.snail"));
    write(&path, &Catalog::parse(DDL).unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for i in ROWS {
        w.execute(i).unwrap_or_else(|e| panic!("{i}: {e}"));
    }
    let s = beside(&path);
    let _ = std::fs::remove_file(&s);
    write(&s, &Catalog::parse(S_DDL).unwrap(), &[]).unwrap();
    Snail::open_writing(&s)
        .unwrap()
        .execute(S_ROWS)
        .unwrap_or_else(|e| panic!("{S_ROWS}: {e}"));
    path
}

/// The snail of `s` beside a census snail.
fn beside(path: &std::path::Path) -> PathBuf {
    path.with_extension("s.snail")
}

/// The census snail and the snail of `s` beside it, opened together.
fn together(path: &std::path::Path) -> Snails {
    Snails::open(&[path, beside(path).as_path()]).unwrap()
}

/// What the tests ask of a snail, or of the snails opened together.
trait Asks {
    fn asked(&mut self, sql: &str) -> warren_snail::Result<(RecordBatch, warren_snail::read::Round)>;
    fn text(&self, b: &RecordBatch) -> warren_snail::Result<Vec<Vec<Option<String>>>>;
}

impl Asks for Snail {
    fn asked(&mut self, sql: &str) -> warren_snail::Result<(RecordBatch, warren_snail::read::Round)> {
        self.ask(sql, None)
    }
    fn text(&self, b: &RecordBatch) -> warren_snail::Result<Vec<Vec<Option<String>>>> {
        self.text_of(b)
    }
}

impl Asks for Snails {
    fn asked(&mut self, sql: &str) -> warren_snail::Result<(RecordBatch, warren_snail::read::Round)> {
        self.ask(sql)
    }
    fn text(&self, b: &RecordBatch) -> warren_snail::Result<Vec<Vec<Option<String>>>> {
        self.text_of(b)
    }
}

/// A batch's rows, each value as PostgreSQL's output function writes it, `|` between them and
/// `;` between rows, NULL written as nothing, as psql's unaligned output writes it.
fn written(s: &impl Asks, b: &RecordBatch) -> String {
    s.text(b)
        .unwrap()
        .into_iter()
        .map(|r| {
            r.into_iter()
                .map(Option::unwrap_or_default)
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// Each question's answer held to 18.6's.
fn answered(s: &mut impl Asks, asked: &[(&str, &str)]) {
    for (sql, pg) in asked {
        let (b, _) = s.asked(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        assert_eq!(written(s, &b), *pg, "{sql}");
    }
}

/// Each question's refusal held to 18.6's SQLSTATE and words.
fn refused(s: &mut impl Asks, asked: &[(&str, &str, &str)]) {
    for (sql, code, words) in asked {
        let e = s.asked(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), e.to_string().as_str()), (Some(*code), *words), "{sql}");
    }
}
#[test]
fn an_integer_beside_a_numeric_literal_and_any_and_not_are_read_a_row_at_a_time() {
    let mut s = Snail::open(&census("plain")).unwrap();
    answered(
        &mut s,
        &[
            // R103: an integer column beside a numeric literal, as 18.6 casts it to numeric.
            ("SELECT id FROM t WHERE n < 2.5 ORDER BY id", "1;2"),
            ("SELECT id FROM t WHERE n = 3.0", "3"),
            ("SELECT id FROM t WHERE big = 7.0", "2"),
            ("SELECT id FROM t WHERE n > 2.5 ORDER BY id", "3;5"),
            ("SELECT id FROM t WHERE n = 2.5", ""),
            ("SELECT id FROM t WHERE n <> 3.0 ORDER BY id", "1;2;5"),
            ("SELECT id FROM t WHERE big >= 5.0 ORDER BY id", "2;3;5"),
            ("SELECT id FROM t WHERE n BETWEEN 1.5 AND 3.5 ORDER BY id", "2;3"),
            ("SELECT count(*) FROM t WHERE n < 1e1", "4"),
            // R107: NOT, and ANY or ALL over an array column or a typed array.
            ("SELECT id FROM t WHERE 4 = ANY (arr)", "2"),
            ("SELECT id FROM t WHERE NOT (id = 1) ORDER BY id", "2;3;4;5"),
            ("SELECT id FROM t WHERE n = ANY (arr)", "1"),
            ("SELECT id FROM t WHERE 'red' = ANY (tags) ORDER BY id", "1;5"),
            ("SELECT id FROM a WHERE name = ANY ('{one,two}'::text[]) ORDER BY id", "1;2"),
            ("SELECT id FROM a WHERE id = ANY ('{1,2}'::bigint[]) ORDER BY id", "1;2"),
            ("SELECT id FROM a WHERE id = ANY ('{1,2}'::int[]) ORDER BY id", "1;2"),
            ("SELECT id FROM t WHERE NOT (n > 2) ORDER BY id", "1;2"),
            ("SELECT id FROM t WHERE 6 > ALL (arr) ORDER BY id", "1;2"),
            ("SELECT id FROM t WHERE NOT ('blue' = ANY (tags)) ORDER BY id", "2;5"),
        ],
    );
}

#[test]
fn an_array_s_type_from_the_other_side_all_like_any_and_any_of_values_are_read_as_18_6_reads_them() {
    let mut s = Snail::open(&census("arrays")).unwrap();
    answered(
        &mut s,
        &[
            ("SELECT id FROM t WHERE id = ANY ('{1,2}') ORDER BY id", "1;2"),
            ("SELECT id FROM t WHERE id = ANY (ARRAY[1, 2]) ORDER BY id", "1;2"),
            ("SELECT id FROM t WHERE id <> ALL (ARRAY[1, 2]) ORDER BY id", "3;4;5"),
            ("SELECT name FROM a WHERE name = ANY (ARRAY['one', 'two']) ORDER BY name", "one;two"),
            ("SELECT id FROM t WHERE n > ALL (ARRAY[1, 2]) ORDER BY id", "3;5"),
            ("SELECT e FROM t WHERE e LIKE ANY (ARRAY['A%', 'B%']) ORDER BY e", "Apple pie;Banana bread"),
            ("SELECT e FROM t WHERE e LIKE ALL (ARRAY['A%', '%e']) ORDER BY e", "Apple pie"),
            ("SELECT e FROM t WHERE e ILIKE ANY (ARRAY['a%']) ORDER BY e", "Apple pie;apple cake"),
            (
                "SELECT e FROM t WHERE e NOT LIKE ALL (ARRAY['A%']) ORDER BY e",
                "Banana bread;apple cake;cherry tart",
            ),
            ("SELECT id FROM a WHERE id = ANY (VALUES (1), (2)) ORDER BY id", "1;2"),
            ("SELECT 'x' = ANY ('{x,y}')", "t"),
            ("SELECT id FROM a WHERE name = ANY ('{one,two}') ORDER BY id", "1;2"),
            ("SELECT e FROM t WHERE e LIKE SOME ('{A%,c%}') ORDER BY e", "Apple pie;cherry tart"),
            (
                "SELECT e FROM t WHERE e NOT ILIKE ANY (ARRAY['a%', 'b%']) ORDER BY e",
                "Apple pie;Banana bread;apple cake;cherry tart",
            ),
            ("SELECT id, e LIKE ANY (ARRAY['A%', NULL]) FROM t ORDER BY id", "1|t;2|;3|;4|;5|"),
            ("SELECT id, e LIKE ALL ('{}') FROM t ORDER BY id", "1|t;2|t;3|t;4|t;5|t"),
            ("SELECT id FROM a WHERE id < ALL (VALUES (3), (4)) ORDER BY id", "1;2"),
        ],
    );
    refused(
        &mut s,
        &[
            (
                "SELECT id FROM t WHERE id = ANY ('{1,x}')",
                "22P02",
                "invalid input syntax for type integer: \"x\"",
            ),
            (
                "SELECT id FROM t WHERE e LIKE ANY (ARRAY[1, 2])",
                "42883",
                "operator does not exist: text ~~ integer\nHINT:  No operator matches the given \
                 name and argument types. You might need to add explicit type casts.",
            ),
        ],
    );
}

#[test]
fn a_join_across_types_or_on_no_key_is_joined_row_by_row() {
    let mut s = Snail::open(&census("joins")).unwrap();
    answered(
        &mut s,
        &[
            // R116.
            ("SELECT a.id, m.k FROM a JOIN m ON m.k = a.g ORDER BY a.id", "1|10.00;2|10.00;3|20.00;4|20.00"),
            ("SELECT a.id, m.k FROM a JOIN m ON a.g = m.k ORDER BY a.id", "1|10.00;2|10.00;3|20.00;4|20.00"),
            ("SELECT a.id, m.label FROM a JOIN m ON m.label = a.name ORDER BY a.id", "1|one  ;2|two  ;3|three"),
            ("SELECT a.id, t.d FROM a JOIN t ON t.d = a.id", ""),
            ("SELECT a.id, t.d FROM a JOIN t ON t.d = a.id - 0.5 ORDER BY a.id", "1|0.5;2|1.5;3|2.5;4|3.5"),
            ("SELECT b.w, m.dbl FROM b JOIN m ON b.w = m.dbl ORDER BY b.w", "1.50|1.5;2.00|2;25.00|25"),
            (
                "SELECT a.id, m.k FROM a LEFT JOIN m ON m.k = a.g ORDER BY a.id",
                "1|10.00;2|10.00;3|20.00;4|20.00;5|;6|",
            ),
            // R120.
            (
                "SELECT a.id, m.k FROM a RIGHT JOIN m ON m.k = 10 AND a.id = 1 ORDER BY m.k",
                "1|10.00;|20.00;|25.00",
            ),
            ("SELECT count(*) FROM a CROSS JOIN m", "18"),
            ("SELECT count(*) FROM a, m", "18"),
            ("SELECT a.id, m.k FROM a CROSS JOIN m WHERE a.id = 1 ORDER BY m.k", "1|10.00;1|20.00;1|25.00"),
            ("SELECT a.id FROM a LEFT JOIN b ON a.id > 100 ORDER BY a.id", "1;2;3;4;5;6"),
            ("SELECT a.id, b.id FROM a JOIN b ON true WHERE a.id = 1 AND b.id < 3 ORDER BY b.id", "1|1;1|2"),
            (
                "SELECT a.id, b.id FROM a JOIN b ON b.a_id = a.id + 1 ORDER BY a.id, b.id",
                "1|3;2|4;2|5;3|6;4|7;5|8",
            ),
        ],
    );
    // Two kinds no operator compares, refused in 18.6's words, the types as written.
    let none = "\nHINT:  No operator matches the given name and argument types. You might need to add \
                explicit type casts.";
    let text_tm = format!("operator does not exist: text = timestamp without time zone{none}");
    let tm_text = format!("operator does not exist: timestamp without time zone = text{none}");
    let int_text = format!("operator does not exist: integer = text{none}");
    refused(
        &mut s,
        &[
            ("SELECT count(*) FROM a JOIN t ON a.name = t.tm", "42883", text_tm.as_str()),
            ("SELECT count(*) FROM t JOIN a ON a.name = t.tm", "42883", text_tm.as_str()),
            ("SELECT count(*) FROM a JOIN t ON t.tm = a.name", "42883", tm_text.as_str()),
            ("SELECT count(*) FROM a, t WHERE a.name = t.tm", "42883", text_tm.as_str()),
            ("SELECT count(*) FROM a JOIN t ON a.id = t.e", "42883", int_text.as_str()),
        ],
    );
}

#[test]
fn a_join_on_no_key_reads_each_side_by_its_own_conjuncts_of_the_on_first() {
    let mut s = together(&census("ons"));
    answered(
        &mut s,
        &[
            (
                "SELECT a.id, b.id FROM a LEFT JOIN b ON b.id > 6 AND a.id = 1 ORDER BY a.id, b.id",
                "1|7;1|8;2|;3|;4|;5|;6|",
            ),
            (
                "SELECT a.id, b.id FROM a LEFT JOIN b ON a.id > 4 AND b.v > 650 ORDER BY 1, 2",
                "1|;2|;3|;4|;5|7;5|8;6|7;6|8",
            ),
            ("SELECT count(*) FROM a JOIN b ON a.g = 10 AND b.v >= 700", "4"),
            ("SELECT count(*) FROM a RIGHT JOIN b ON a.g = 30 AND b.id < 3", "10"),
            (
                "SELECT a.id, z.id FROM a LEFT JOIN s.z z ON z.g = 20 WHERE a.id < 3 ORDER BY 1, 2",
                "1|2;2|2",
            ),
            (
                "SELECT a.id, z.id FROM a JOIN s.z z ON z.g = 20 AND a.name LIKE 't%' ORDER BY 1, 2",
                "2|2;3|2",
            ),
            ("SELECT a.id, b.id FROM a LEFT JOIN b ON b.w IS NULL ORDER BY 1, 2", "1|6;2|6;3|6;4|6;5|6;6|6"),
            ("SELECT count(*) FROM a x JOIN a y ON x.g = 10 AND y.g = 30", "4"),
            ("SELECT count(*) FROM a x LEFT JOIN a y ON x.g = 10 AND y.g = 30", "8"),
        ],
    );
    // Each side's read gives only the rows its own conjuncts leave; an outer join's kept side all.
    for (q, want) in [
        ("SELECT count(*) FROM a x JOIN a y ON x.g = 10 AND y.g = 30", [2, 2]),
        ("SELECT count(*) FROM a x LEFT JOIN a y ON x.g = 10 AND y.g = 30", [6, 2]),
    ] {
        let (_, round) = s.asked(q).unwrap();
        let rows: Vec<u64> = round.reads.iter().map(|r| r.rows).collect();
        assert_eq!(rows, want, "{q}: {round:?}");
    }
}

#[test]
fn two_types_no_operator_compares_are_named_as_written_in_a_step_of_the_pipeline() {
    let mut s = Snail::open(&census("steps")).unwrap();
    let none = "\nHINT:  No operator matches the given name and argument types. You might need to add \
                explicit type casts.";
    let words = |types: &str| format!("operator does not exist: {types}{none}");
    let asked = [
        ("WITH w AS (SELECT count(*) FROM a JOIN t ON a.name = t.tm) SELECT * FROM w", "text = timestamp without time zone"),
        ("WITH w AS (SELECT count(*) FROM a JOIN t ON t.tm = a.name) SELECT * FROM w", "timestamp without time zone = text"),
        ("SELECT * FROM (SELECT count(*) FROM a JOIN t ON a.name = t.tm) x", "text = timestamp without time zone"),
        ("SELECT (SELECT count(*) FROM a JOIN t ON a.name = t.tm)", "text = timestamp without time zone"),
        ("WITH w AS (SELECT count(*) FROM a, t WHERE a.name = t.tm) SELECT * FROM w", "text = timestamp without time zone"),
        ("WITH w AS (SELECT count(*) FROM a, t WHERE a.name < t.tm) SELECT * FROM w", "text < timestamp without time zone"),
        ("WITH w AS (SELECT count(*) FROM a, t WHERE a.id = t.e) SELECT * FROM w", "integer = text"),
        ("WITH w AS (SELECT count(*) FROM a, t WHERE t.e = a.id) SELECT * FROM w", "text = integer"),
        ("WITH w AS (SELECT count(*) FROM a JOIN t ON a.id = t.j) SELECT * FROM w", "integer = jsonb"),
        ("WITH w AS (SELECT count(*) FROM a, t WHERE t.arr = a.id) SELECT * FROM w", "integer[] = integer"),
        ("WITH w AS (SELECT a.name = t.tm FROM a, t) SELECT * FROM w", "text = timestamp without time zone"),
        ("WITH w AS (SELECT count(*) FROM a JOIN t ON a.name <> t.dt) SELECT * FROM w", "text <> date"),
        ("WITH w AS (SELECT count(*) FROM a JOIN t ON a.g = t.f) SELECT * FROM w", "integer = boolean"),
    ];
    let asked: Vec<(&str, String)> = asked.iter().map(|(q, t)| (*q, words(t))).collect();
    let asked: Vec<(&str, &str, &str)> =
        asked.iter().map(|(q, w)| (*q, "42883", w.as_str())).collect();
    refused(&mut s, &asked);
}

#[test]
fn a_select_item_and_a_column_its_group_s_primary_key_decides_are_read() {
    let mut s = Snail::open(&census("items")).unwrap();
    answered(
        &mut s,
        &[
            ("SELECT ARRAY[n, 2] FROM t ORDER BY id", "{1,2};{2,2};{3,2};{NULL,2};{5,2}"),
            ("SELECT position('p' IN e) FROM t ORDER BY id", "2;0;0;;2"),
            (
                "SELECT overlay(e PLACING 'x' FROM 1 FOR 1) FROM t ORDER BY id",
                "xpple pie;xanana bread;xherry tart;;xpple cake",
            ),
            (
                "SELECT trim(BOTH 'A' FROM e) FROM t ORDER BY id",
                "pple pie;Banana bread;cherry tart;;apple cake",
            ),
            ("SELECT g, id FROM a GROUP BY id ORDER BY id", "10|1;10|2;20|3;20|4;30|5;30|6"),
            ("SELECT trim(e) FROM t ORDER BY id", "Apple pie;Banana bread;cherry tart;;apple cake"),
            (
                "SELECT trim(LEADING 'a' FROM e), trim(TRAILING 'e' FROM e) FROM t ORDER BY id",
                "Apple pie|Apple pi;Banana bread|Banana bread;cherry tart|cherry tart;|;pple cake|apple cak",
            ),
            (
                "SELECT a.name, count(b.id) FROM a JOIN b ON b.a_id = a.id GROUP BY a.id ORDER BY a.id",
                "one|2;two|1;three|2;four|1;five|1;six|1",
            ),
        ],
    );
}

#[test]
fn a_cast_to_a_bit_string_cuts_it_and_a_type_s_name_called_is_its_cast() {
    let mut s = Snail::open(&census("casts")).unwrap();
    answered(
        &mut s,
        &[
            // R111: an explicit cast reads the string at its own length, then cuts or pads it.
            ("SELECT '111'::bit(2)::text", "11"),
            ("SELECT (bit(2) '111')::text", "11"),
            ("SELECT '111'::varbit(2)::text", "11"),
            ("SELECT '1'::bit(3)::text", "100"),
            ("SELECT '111'::bit::text", "1"),
            ("SELECT (bit '111')::text", "111"),
            ("SELECT (varbit(2) '111')::text", "11"),
            ("SELECT 'x11'::bit(4)::text", "0001"),
            ("SELECT B'111'::bit(2)::text", "11"),
            // A call of one argument by a type's name.
            ("SELECT int4(n) FROM t ORDER BY id", "1;2;3;;5"),
            ("SELECT text(n) FROM t ORDER BY id", "1;2;3;;5"),
            ("SELECT float8(n) FROM t ORDER BY id", "1;2;3;;5"),
            ("SELECT date(tm) FROM t ORDER BY id", "2026-01-10;2026-01-20;2026-02-10;;2026-03-01"),
            ("SELECT pg_catalog.int4('7'), pg_catalog.text(id) FROM a WHERE id = 2", "7|2"),
            ("SELECT bool('t'), int2(3.6), money(12)", "t|4|$12.00"),
            ("SELECT inet('1.2.3.4')", "1.2.3.4"),
        ],
    );
    refused(
        &mut s,
        &[
            ("SELECT '1102'::bit(2)", "22P02", "\"2\" is not a valid binary digit"),
            ("SELECT int4('x')", "22P02", "invalid input syntax for type integer: \"x\""),
        ],
    );
    // An assignment does not cut, as 18.6's INSERT into a bit(2) refuses three bits.
    let path = census("casts-write");
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("CREATE TABLE bb (id integer PRIMARY KEY, x bit(2), y varbit(2))").unwrap();
    for (sql, code, words) in [
        (
            "INSERT INTO bb VALUES (1, '111', NULL)",
            "22026",
            "bit string length 3 does not match type bit(2)",
        ),
        (
            "INSERT INTO bb VALUES (1, NULL, '111')",
            "22001",
            "bit string too long for type bit varying(2)",
        ),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), e.to_string().as_str()), (Some(code), words), "{sql}");
    }
    w.execute("INSERT INTO bb VALUES (1, '111'::bit(2), '111'::varbit(2))").unwrap();
    let (b, _) = w.ask("SELECT x::text, y::text FROM bb", None).unwrap();
    assert_eq!(written(&w, &b), "11|11");
}

#[test]
fn a_quoted_array_cast_to_an_array_of_a_length_or_a_scale_gives_each_element_its_own() {
    let path = census("arrays-typmod");
    let mut s = Snail::open(&path).unwrap();
    answered(
        &mut s,
        &[
            ("SELECT '{abc,d}'::varchar(2)[]::text", "{ab,d}"),
            ("SELECT '{111,1}'::bit(2)[]::text", "{11,10}"),
            ("SELECT '{abc,d}'::char(2)[]::text", "{ab,\"d \"}"),
            ("SELECT '{1.256}'::numeric(4,2)[]::text", "{1.26}"),
            ("SELECT '{1.256,NULL,-3.333}'::numeric(4,2)[]::text", "{1.26,NULL,-3.33}"),
            ("SELECT '{{abc,de},{f,ghij}}'::varchar(2)[]::text", "{{ab,de},{f,gh}}"),
            ("SELECT '[0:1]={abc,d}'::varchar(2)[]::text", "[0:1]={ab,d}"),
            ("SELECT '{101,1}'::varbit(2)[]::text", "{10,1}"),
            ("SELECT CAST('{abc,d}' AS varchar(2)[])::text", "{ab,d}"),
            ("SELECT '{abc,d}'::character varying(2)[]::text", "{ab,d}"),
            ("SELECT '{abc,d}'::varchar(2)[3]::text", "{ab,d}"),
            ("SELECT '{2026-01-01 10:00:00.123456}'::timestamp(2)[]::text", "{\"2026-01-01 10:00:00.12\"}"),
            ("SELECT '{10:00:00.555}'::time(1)[]::text", "{10:00:00.6}"),
            ("SELECT '{1 day 10:00:00.555}'::interval(1)[]::text", "{\"1 day 10:00:00.6\"}"),
            ("SELECT pg_typeof('{abc,d}'::varchar(2)[])::text", "character varying[]"),
            ("SELECT array_length('{abc,d}'::char(2)[], 1)", "2"),
            ("SELECT ('{abc,d}'::varchar(2)[])[1]", "ab"),
            ("SELECT '{\"a b c\",d}'::char(2)[]::text", "{\"a \",\"d \"}"),
            ("SELECT ARRAY['abc', 'd']::varchar(2)[]::text", "{ab,d}"),
            ("SELECT '{abc,d}'::text[]::varchar(2)[]::text", "{ab,d}"),
        ],
    );
    refused(
        &mut s,
        &[(
            "SELECT '{12345.6}'::numeric(4,2)[]::text",
            "22003",
            "numeric field overflow: A field with precision 4, scale 2 must round to an absolute \
             value less than 10^2.",
        )],
    );
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO t (id, tags) VALUES (9, '{abcdef}'::varchar(3)[])").unwrap();
    let (b, _) = w.ask("SELECT tags::text FROM t WHERE id = 9", None).unwrap();
    assert_eq!(written(&w, &b), "{abc}");
}

#[test]
fn a_dollar_quoted_a_unicode_and_a_national_string_are_read_as_postgresql_s_scanner_reads_them() {
    let mut s = Snail::open(&census("literals")).unwrap();
    answered(
        &mut s,
        &[
            ("SELECT $$dollar$$", "dollar"),
            ("SELECT U&'\\0041'", "A"),
            ("SELECT N'x'", "x"),
            ("SELECT $tag$x$tag$", "x"),
            ("SELECT id FROM a WHERE name = $$one$$", "1"),
            ("SELECT U&'d!0061t' UESCAPE '!'", "dat"),
            ("SELECT $$it's$$, $a$$$a$", "it's|$"),
            ("SELECT U&'\\+01F600' = U&'\\D83D\\DE00'", "t"),
            ("SELECT U&'a!!b' UESCAPE '!'", "a!b"),
            ("SELECT N'ab ' || 'c', pg_typeof(N'x')", "abc|character"),
            ("SELECT length(N'ab  ')", "2"),
            ("SELECT id FROM a WHERE name = U&'\\006Fne'", "1"),
        ],
    );
    refused(
        &mut s,
        &[
            ("SELECT U&'\\D83D'", "42601", "invalid Unicode surrogate pair"),
            (
                "SELECT U&'x' UESCAPE '+'",
                "42601",
                "invalid Unicode escape character at or near \"'+'\"",
            ),
        ],
    );
}

#[test]
fn pg_catalog_before_a_function_a_type_and_an_operator_names_postgresql_s_own() {
    let mut s = Snail::open(&census("pgcatalog")).unwrap();
    answered(
        &mut s,
        &[
            ("SELECT pg_catalog.count(*) FROM a", "6"),
            ("SELECT id::pg_catalog.int4 FROM a ORDER BY id", "1;2;3;4;5;6"),
            ("SELECT pg_catalog.int4 '3'", "3"),
            ("SELECT id FROM a WHERE id OPERATOR(pg_catalog.=) 1", "1"),
            ("SELECT id OPERATOR(pg_catalog.+) 1 FROM a ORDER BY id", "2;3;4;5;6;7"),
            ("SELECT pg_catalog.sum(g), pg_catalog.max(name) FROM a", "120|two"),
            ("SELECT '5'::pg_catalog.numeric(4,1)::text, CAST('a' AS pg_catalog.text)", "5.0|a"),
            ("SELECT 2 OPERATOR(pg_catalog.*) 3 + 4", "14"),
            ("SELECT name OPERATOR(pg_catalog.||) 'x' FROM a WHERE id = 1", "onex"),
        ],
    );
}

#[test]
fn pg_size_pretty_writes_a_size_as_postgresql_writes_it() {
    let mut s = Snail::open(&census("sizes")).unwrap();
    answered(
        &mut s,
        &[
            ("SELECT pg_size_pretty(1024::bigint)", "1024 bytes"),
            (
                "SELECT pg_size_pretty(10239::bigint), pg_size_pretty(10240::bigint), \
                 pg_size_pretty(-10240::bigint), pg_size_pretty(20971519::bigint), \
                 pg_size_pretty(20971520::bigint)",
                "10239 bytes|10 kB|-10 kB|20 MB|20 MB",
            ),
            (
                "SELECT pg_size_pretty(9223372036854775807::bigint), \
                 pg_size_pretty((-9223372036854775807 - 1)::bigint)",
                "8192 PB|-8192 PB",
            ),
            (
                "SELECT pg_size_pretty(1.5), pg_size_pretty(10240.7::numeric), \
                 pg_size_pretty(-1.5::numeric), pg_size_pretty(1e30::numeric)",
                "1.5 bytes|10 kB|-1.5 bytes|888178419700125 PB",
            ),
            (
                "SELECT pg_size_pretty('NaN'::numeric), pg_size_pretty('Infinity'::numeric), \
                 pg_size_pretty('-Infinity'::numeric)",
                "NaN PB|Infinity PB|-Infinity PB",
            ),
            ("SELECT pg_size_pretty(big) FROM t ORDER BY id", "1 bytes;7 bytes;9 bytes;;5 bytes"),
            ("SELECT pg_size_pretty(d) FROM t ORDER BY id", "0.5 bytes;1.5 bytes;2.5 bytes;;3.5 bytes"),
            (
                "SELECT pg_size_pretty(10485759::bigint), pg_size_pretty(10485760::bigint), \
                 pg_size_pretty(1099511627775::bigint), pg_size_pretty(11258999068426240::bigint)",
                "10 MB|10 MB|1024 GB|10 PB",
            ),
        ],
    );
    refused(
        &mut s,
        &[(
            "SELECT pg_size_pretty(1024)",
            "42725",
            "function pg_size_pretty(integer) is not unique\nHINT:  Could not choose a best \
             candidate function. You might need to add explicit type casts.",
        )],
    );
}

#[test]
fn the_spellings_postgresql_s_grammar_reads_and_sqlparser_does_not_are_read() {
    let mut s = together(&census("spellings"));
    answered(
        &mut s,
        &[
            ("SELECT count(*) FROM (SELECT FROM a) x", "6"),
            ("SELECT count(*) FROM ONLY a", "6"),
            ("SELECT count(*) FROM a*", "6"),
            ("SELECT count(*) FROM ONLY (a)", "6"),
            ("SELECT count(*) FROM s.z*", "2"),
            (
                "SELECT a.id, b.id FROM ONLY a JOIN ONLY b ON b.a_id = a.id WHERE a.id = 1 ORDER BY b.id",
                "1|1;1|2",
            ),
            ("SELECT id FROM a ORDER BY id LIMIT (SELECT 2)", "1;2"),
            ("SELECT id FROM a ORDER BY id OFFSET (SELECT 4)", "5;6"),
            ("SELECT id FROM a ORDER BY id LIMIT (SELECT NULL::int)", "1;2;3;4;5;6"),
            ("SELECT id FROM a ORDER BY id LIMIT (SELECT max(g) / 10 FROM a)", "1;2;3"),
            ("SELECT id FROM a ORDER BY id LIMIT (SELECT 1.5::float8)", "1;2"),
            ("SELECT id FROM a ORDER BY id LIMIT (SELECT 2.5::float8)", "1;2"),
            ("SELECT id FROM a ORDER BY id FETCH FIRST (1 + 1) ROWS ONLY", "1;2"),
            ("SELECT id FROM a ORDER BY id OFFSET 1 ROWS FETCH NEXT (2) ROW ONLY", "2;3"),
            ("SELECT trim(LEADING FROM e) FROM t ORDER BY id", "Apple pie;Banana bread;cherry tart;;apple cake"),
            (
                "SELECT '[' || trim(FROM '  x  ') || ']', '[' || trim(TRAILING FROM '  x  ') || ']', \
                 '[' || trim(BOTH FROM '  x  ') || ']'",
                "[x]|[  x]|[x]",
            ),
            ("SELECT count(*) FROM a JOIN b USING (id) AS u", "6"),
            ("SELECT u.id FROM a JOIN b USING (id) AS u WHERE u.id = 1", "1"),
            (
                "SELECT u.id, a.name FROM a LEFT JOIN b USING (id) AS u ORDER BY u.id",
                "1|one;2|two;3|three;4|four;5|five;6|six",
            ),
            (
                "SELECT tm AT LOCAL FROM t ORDER BY id",
                "2026-01-10 08:00:00+00;2026-01-20 09:30:00+00;2026-02-10 10:00:00+00;;2026-03-01 12:00:00+00",
            ),
            ("SELECT id FROM a WHERE EXISTS (SELECT) ORDER BY id", "1;2;3;4;5;6"),
            ("SELECT id FROM a WHERE NOT EXISTS (SELECT) ORDER BY id", ""),
        ],
    );
    // A question of no columns keeps its rows.
    let (b, _) = s.asked("SELECT FROM a").unwrap();
    assert_eq!((b.num_columns(), b.num_rows()), (0, 6));
    refused(
        &mut s,
        &[(
            "SELECT id FROM a ORDER BY id LIMIT (SELECT 'x')",
            "42804",
            "argument of LIMIT must be type bigint, not type text",
        )],
    );
    // ONLY and a star after a relation in a write: the table itself.
    for (sql, then, pg) in [
        ("UPDATE ONLY a SET g = 7 WHERE id = 1", "SELECT id, g FROM a ORDER BY id", "1|7;2|10;3|20;4|20;5|30;6|30"),
        ("DELETE FROM ONLY b WHERE id = 1", "SELECT count(*) FROM b", "7"),
        ("UPDATE ONLY (a) SET g = 7 WHERE id = 1", "SELECT id, g FROM a ORDER BY id", "1|7;2|10;3|20;4|20;5|30;6|30"),
        ("UPDATE a* SET g = 8 WHERE id = 2", "SELECT id, g FROM a ORDER BY id", "1|10;2|8;3|20;4|20;5|30;6|30"),
        ("DELETE FROM b* WHERE id = 2", "SELECT count(*) FROM b", "7"),
    ] {
        let path = census("only");
        let mut w = Snail::open_writing(&path).unwrap();
        assert_eq!(w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).rows, 1, "{sql}");
        let (b, _) = w.ask(then, None).unwrap();
        assert_eq!(written(&w, &b), pg, "{sql}");
    }
}

#[test]
fn a_limit_s_or_an_offset_s_subquery_is_read_inside_the_one_plan() {
    let mut s = together(&census("counts"));
    answered(
        &mut s,
        &[
            ("SELECT id FROM a ORDER BY id LIMIT (SELECT count(*) FROM s.z)", "1;2"),
            ("SELECT id FROM a ORDER BY id OFFSET (SELECT count(*) FROM s.z)", "3;4;5;6"),
            (
                "SELECT id FROM a ORDER BY id LIMIT (SELECT min(g) FROM s.z) / 5 OFFSET (SELECT \
                 count(*) FROM s.z) - 1",
                "2;3",
            ),
            ("SELECT id FROM a ORDER BY id FETCH FIRST (SELECT 3) ROWS ONLY", "1;2;3"),
            ("SELECT id FROM a ORDER BY id LIMIT (SELECT 1.5)", "1;2"),
            ("SELECT id FROM a ORDER BY id LIMIT (SELECT 2.5)", "1;2;3"),
            ("SELECT id FROM a ORDER BY id LIMIT (SELECT g FROM s.z WHERE id = 9)", "1;2;3;4;5;6"),
            ("SELECT id FROM a ORDER BY id LIMIT (SELECT max(id) FROM a WHERE a.id < 3)", "1;2"),
            (
                "SELECT a.id, b.id FROM a JOIN b ON b.a_id = a.id ORDER BY b.id LIMIT (SELECT \
                 count(*) FROM s.z) + 1",
                "1|1;1|2;2|3",
            ),
            ("SELECT g, count(*) FROM a GROUP BY g ORDER BY g LIMIT (SELECT 1)", "10|2"),
            (
                "SELECT id FROM a WHERE id IN (SELECT a_id FROM b ORDER BY a_id LIMIT (SELECT 3)) \
                 ORDER BY id",
                "1;2",
            ),
            (
                "SELECT (SELECT string_agg(id::text, ',') FROM (SELECT id FROM a ORDER BY id LIMIT \
                 (SELECT count(*) FROM s.z)) x)",
                "1,2",
            ),
            ("SELECT id FROM a ORDER BY id LIMIT (SELECT x FROM (VALUES (2)) v(x))", "1;2"),
            ("SELECT id FROM a UNION ALL SELECT id FROM b ORDER BY 1 LIMIT (SELECT 3)", "1;1;2"),
            ("WITH w AS (SELECT id FROM a ORDER BY id LIMIT (SELECT 2)) SELECT * FROM w", "1;2"),
            ("SELECT id FROM a ORDER BY id LIMIT (SELECT 2 UNION ALL SELECT 2 LIMIT 1)", "1;2"),
            ("SELECT id FROM a ORDER BY id LIMIT (SELECT x FROM generate_series(2, 2) x)", "1;2"),
            ("SELECT id FROM a ORDER BY id LIMIT ALL OFFSET (SELECT 4)", "5;6"),
            ("SELECT id FROM a ORDER BY id LIMIT (SELECT 2) + (SELECT 1)", "1;2;3"),
            (
                "SELECT id FROM a ORDER BY id LIMIT coalesce((SELECT g FROM s.z WHERE id = 9), 1)",
                "1",
            ),
            ("SELECT id FROM a ORDER BY id LIMIT (SELECT max(g) FROM s.z) / 10", "1;2"),
        ],
    );
    let limit = |sub: &str, code, words| {
        (format!("SELECT id FROM a ORDER BY id LIMIT {sub}"), code, words)
    };
    let bigint = "argument of LIMIT must be type bigint, not type text";
    let refusals = [
        limit("(SELECT NULL)", "42804", bigint),
        limit("(SELECT '2')", "42804", bigint),
        limit("(SELECT 2::text)", "42804", bigint),
        limit("(SELECT true)", "42804", "argument of LIMIT must be type bigint, not type boolean"),
        (
            "SELECT id FROM a ORDER BY id OFFSET (SELECT 'x')".to_string(),
            "42804",
            "argument of OFFSET must be type bigint, not type text",
        ),
        limit("(SELECT g FROM s.z)", "21000", "more than one row returned by a subquery used as an expression"),
        limit("(SELECT 2 UNION SELECT 3)", "21000", "more than one row returned by a subquery used as an expression"),
        limit("(SELECT -1)", "2201W", "LIMIT must not be negative"),
        (
            "SELECT id FROM a ORDER BY id OFFSET (SELECT -1)".to_string(),
            "2201X",
            "OFFSET must not be negative",
        ),
        limit("(SELECT a.id)", "42P10", "argument of LIMIT must not contain variables"),
        limit(
            "(SELECT count(*) FROM b WHERE b.a_id = a.id)",
            "42P10",
            "argument of LIMIT must not contain variables",
        ),
        limit("(SELECT count(a.id))", "42803", "aggregate functions are not allowed in LIMIT"),
        (
            "SELECT id FROM a ORDER BY id OFFSET (SELECT count(a.id))".to_string(),
            "42803",
            "aggregate functions are not allowed in OFFSET",
        ),
        limit("(SELECT 1 / 0)", "22012", "division by zero"),
        (
            "SELECT id FROM a WHERE false ORDER BY id LIMIT (SELECT 1 / 0)".to_string(),
            "22012",
            "division by zero",
        ),
        (
            "SELECT id FROM a ORDER BY id LIMIT 0 OFFSET (SELECT 1 / 0)".to_string(),
            "22012",
            "division by zero",
        ),
        limit("(SELECT 9223372036854775808)", "22003", "bigint out of range"),
    ];
    let asked: Vec<(&str, &str, &str)> =
        refusals.iter().map(|(q, c, w)| (q.as_str(), *c, *w)).collect();
    refused(&mut s, &asked);
    // A subquery reading a column two queries out, where the step's own FROM bears a column of
    // its name: a variable of the query around, as 18.6 reads it; a bare name the step's own.
    let two_out = |counts: &str| {
        format!(
            "SELECT a.id, (SELECT max(id) FROM (SELECT id FROM b ORDER BY id {counts}) q) FROM a \
             ORDER BY a.id"
        )
    };
    let forms = [
        (two_out("LIMIT (SELECT a.id)"), "1|1;2|2;3|3;4|4;5|5;6|6"),
        (two_out("LIMIT (SELECT a.id - 1)"), "1|;2|1;3|2;4|3;5|4;6|5"),
        (
            two_out("LIMIT (SELECT max(z.id) FROM s.z z WHERE z.id <= a.id)"),
            "1|1;2|2;3|2;4|2;5|2;6|2",
        ),
        (two_out("LIMIT (SELECT max(id) FROM s.z WHERE g <= a.g)"), "1|1;2|1;3|2;4|2;5|2;6|2"),
        (two_out("LIMIT (SELECT g)"), "1|8;2|8;3|8;4|8;5|8;6|8"),
        (two_out("LIMIT (SELECT a.g / 10)"), "1|1;2|1;3|2;4|2;5|3;6|3"),
        (two_out("LIMIT (SELECT a.id) OFFSET (SELECT a.id / 2)"), "1|1;2|3;3|4;4|6;5|7;6|8"),
        (two_out("LIMIT (SELECT x.k FROM (SELECT a.id AS k) x)"), "1|1;2|2;3|3;4|4;5|5;6|6"),
        (two_out("LIMIT (SELECT id FROM s.z WHERE id = a.id)"), "1|1;2|2;3|8;4|8;5|8;6|8"),
        (
            "SELECT a.id, (SELECT count(*) FROM (SELECT id FROM b ORDER BY id OFFSET (SELECT a.id)) \
             q) FROM a ORDER BY a.id"
                .to_string(),
            "1|7;2|6;3|5;4|4;5|3;6|2",
        ),
        (
            "SELECT a.id, (SELECT max(v) FROM (SELECT v FROM b ORDER BY id LIMIT (SELECT a.id)) q) \
             FROM a ORDER BY a.id"
                .to_string(),
            "1|100;2|200;3|300;4|400;5|500;6|600",
        ),
        (
            "SELECT a.id, (SELECT max(id) FROM (SELECT id FROM b ORDER BY id LIMIT (SELECT a.id)) \
             q) FROM a WHERE a.id > 3 ORDER BY a.id"
                .to_string(),
            "4|4;5|5;6|6",
        ),
        (
            "SELECT a.id, l.m FROM a, LATERAL (SELECT max(id) AS m FROM (SELECT id FROM b ORDER BY \
             id LIMIT (SELECT a.id)) q) l ORDER BY a.id"
                .to_string(),
            "1|1;2|2;3|3;4|4;5|5;6|6",
        ),
    ];
    let asked: Vec<(&str, &str)> = forms.iter().map(|(q, a)| (q.as_str(), *a)).collect();
    answered(&mut s, &asked);
    let own = "argument of LIMIT must not contain variables";
    let refusals = [
        two_out("LIMIT (SELECT id)"),
        two_out("LIMIT (SELECT b.id)"),
        two_out("LIMIT (SELECT a.id + id)"),
        two_out("LIMIT (SELECT a_id)"),
    ];
    let asked: Vec<(&str, &str, &str)> =
        refusals.iter().map(|q| (q.as_str(), "42P10", own)).collect();
    refused(&mut s, &asked);
    // The subquery is one read of the question's round, counted once: the round's pages are its
    // two reads', the question's table's as a LIMIT of no table reads it and the subquery's as a
    // select list's subquery reads it.
    let pages = |s: &mut Snails, sql: &str| {
        let (_, r) = s.asked(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        (r.column_pages_predicted, r.directory_pages_predicted)
    };
    let alone = pages(&mut s, "SELECT id FROM a ORDER BY id LIMIT (SELECT 2)");
    let sub = pages(&mut s, "SELECT (SELECT max(v) FROM b)");
    let (b, round) =
        s.asked("SELECT id FROM a ORDER BY id LIMIT (SELECT max(v) FROM b) / 400").unwrap();
    assert_eq!(written(&s, &b), "1;2");
    assert_eq!(round.reads.len(), 2, "{round:?}");
    assert_eq!(
        (round.column_pages_predicted, round.directory_pages_predicted),
        (alone.0 + sub.0, alone.1 + sub.1),
        "{round:?}"
    );
    // A subquery drawing from a sequence draws once.
    let mut w = Snail::open_writing(&census("counts-drawn")).unwrap();
    let (b, _) = w.ask("SELECT id FROM a ORDER BY id LIMIT (SELECT nextval('sq'))", None).unwrap();
    assert_eq!(written(&w, &b), "1");
    let (b, _) = w.ask("SELECT currval('sq')", None).unwrap();
    assert_eq!(written(&w, &b), "1");
}

#[test]
fn a_table_s_alias_under_an_aggregate_is_its_whole_row() {
    let mut s = Snail::open(&census("rows")).unwrap();
    answered(
        &mut s,
        &[
            ("SELECT (SELECT count(a) FROM b b WHERE b.id < 2) FROM a a WHERE a.id < 2", "1"),
            ("SELECT (SELECT count(a.id) FROM b b WHERE b.id < 2) FROM a a WHERE a.id < 2", "1"),
            ("SELECT (SELECT count(a.*) FROM b b WHERE b.id < 2) FROM a a WHERE a.id < 2", "1"),
            ("SELECT count(a) FROM a", "6"),
            ("SELECT count(x) FROM a x WHERE x.id > 2", "4"),
            ("SELECT (SELECT count(a) FROM b b WHERE b.id < 2), count(*) FROM a a WHERE a.id < 4", "3|3"),
        ],
    );
    refused(
        &mut s,
        &[(
            "SELECT (SELECT count(a) FROM b WHERE b.id < 3) FROM a WHERE a.id < 4",
            "21000",
            "more than one row returned by a subquery used as an expression",
        )],
    );
}

#[test]
fn a_table_s_whole_row_is_of_its_row_type_and_null_where_an_outer_join_left_it() {
    let mut s = together(&census("whole"));
    let nulled = "FROM a LEFT JOIN b ON b.id = a.id + 5";
    let inside = |item: &str| {
        format!("SELECT a.id, (SELECT {item} FROM s.z z WHERE z.id = 1) {nulled} ORDER BY a.id")
    };
    let beside = |item: &str| format!("SELECT a.id, {item} {nulled} ORDER BY a.id");
    let null_side = "1|(6,4,600,);2|(7,5,700,3.25);3|(8,6,800,4.00);4|;5|;6|";
    let none = "1|(6,4,600,);2|(7,5,700,3.25);3|(8,6,800,4.00);4|none;5|none;6|none";
    answered(
        &mut s,
        &[
            ("SELECT (SELECT pg_typeof(a)::text FROM b WHERE b.id = 1) FROM a WHERE a.id = 1", "a"),
            (
                "SELECT (SELECT row_to_json(a)::text FROM b WHERE b.id = 1) FROM a WHERE a.id = 1",
                "{\"id\":1,\"g\":10,\"name\":\"one\"}",
            ),
            (
                "SELECT (SELECT to_jsonb(a)::text FROM b WHERE b.id = 1) FROM a WHERE a.id = 1",
                "{\"g\": 10, \"id\": 1, \"name\": \"one\"}",
            ),
            ("SELECT (SELECT (a).name FROM b WHERE b.id = 1) FROM a WHERE a.id = 2", "two"),
            ("SELECT (SELECT a FROM b WHERE b.id = 1) = a FROM a ORDER BY a.id", "t;t;t;t;t;t"),
            (
                "SELECT z.id, (SELECT z::text FROM a WHERE a.id = 1) FROM s.z z ORDER BY 1",
                "1|(1,10);2|(2,20)",
            ),
            (
                "SELECT (SELECT array_agg(a ORDER BY a.id)::text FROM s.z z WHERE z.id = 1) FROM a \
                 WHERE a.id < 3",
                "{\"(1,10,one)\",\"(2,10,two)\"}",
            ),
            (&inside("b::text"), null_side),
            (&inside("pg_typeof(b)::text"), "1|b;2|b;3|b;4|b;5|b;6|b"),
            (&inside("b IS NULL"), "1|f;2|f;3|f;4|t;5|t;6|t"),
            (&inside("b IS NOT NULL"), "1|f;2|t;3|t;4|f;5|f;6|f"),
            (&inside("b IS DISTINCT FROM NULL"), "1|t;2|t;3|t;4|f;5|f;6|f"),
            (&inside("coalesce(b::text, 'none')"), none),
            (
                &inside("row_to_json(b)::text"),
                "1|{\"id\":6,\"a_id\":4,\"v\":600,\"w\":null};2|{\"id\":7,\"a_id\":5,\"v\":700,\
                 \"w\":3.25};3|{\"id\":8,\"a_id\":6,\"v\":800,\"w\":4.00};4|;5|;6|",
            ),
            (
                &inside("jsonb_build_object('r', b)::text"),
                "1|{\"r\": {\"v\": 600, \"w\": null, \"id\": 6, \"a_id\": 4}};2|{\"r\": {\"v\": \
                 700, \"w\": 3.25, \"id\": 7, \"a_id\": 5}};3|{\"r\": {\"v\": 800, \"w\": 4.00, \
                 \"id\": 8, \"a_id\": 6}};4|{\"r\": null};5|{\"r\": null};6|{\"r\": null}",
            ),
            (&inside("(b).v"), "1|600;2|700;3|800;4|;5|;6|"),
            (&inside("b = b"), "1|t;2|t;3|t;4|;5|;6|"),
            (&format!("SELECT (SELECT count(b) FROM s.z z WHERE z.id = 1) {nulled}"), "3"),
            (&format!("SELECT (SELECT count(b.*) FROM s.z z WHERE z.id = 1) {nulled}"), "3"),
            ("SELECT (SELECT count(t) FROM s.z z WHERE z.id = 1) FROM t", "5"),
            (
                &format!(
                    "SELECT (SELECT string_agg(b::text, ';' ORDER BY b.id) FROM s.z z WHERE z.id = \
                     1) {nulled}"
                ),
                "(6,4,600,);(7,5,700,3.25);(8,6,800,4.00)",
            ),
            (&beside("b::text"), null_side),
            (&beside("coalesce(b::text, 'none')"), none),
            (&beside("b IS DISTINCT FROM NULL"), "1|t;2|t;3|t;4|f;5|f;6|f"),
            (
                &beside("to_jsonb(b)::text"),
                "1|{\"v\": 600, \"w\": null, \"id\": 6, \"a_id\": 4};2|{\"v\": 700, \"w\": 3.25, \
                 \"id\": 7, \"a_id\": 5};3|{\"v\": 800, \"w\": 4.00, \"id\": 8, \"a_id\": 6};4|;5|;6|",
            ),
            (&beside("b IS NULL, count(b) OVER ()"), "1|f|3;2|f|3;3|f|3;4|t|3;5|t|3;6|t|3"),
            (&format!("SELECT count(b), count(b.*) {nulled}"), "3|3"),
            ("SELECT count(a), count(b) FROM a FULL JOIN b ON b.id = a.id + 5", "6|8"),
            (
                "SELECT b.id, count(a) OVER () FROM a RIGHT JOIN b ON b.a_id = a.id + 5 ORDER BY b.id",
                "1|1;2|1;3|1;4|1;5|1;6|1;7|1;8|1",
            ),
            (
                "SELECT a.id, (SELECT a FROM s.z z WHERE z.id = 1)::text FROM a RIGHT JOIN b ON \
                 b.a_id = a.id + 5 ORDER BY b.id",
                "|;|;|;|;|;|;|;1|(1,10,one)",
            ),
        ],
    );
}

#[test]
fn a_derived_table_s_a_function_s_and_a_lateral_subquery_s_whole_row_is_null_where_an_outer_join_left_it(
) {
    let mut s = together(&census("untold"));
    let derived = "FROM a LEFT JOIN (SELECT id FROM b) x ON x.id = a.id + 5";
    let lateral = "FROM a LEFT JOIN LATERAL (SELECT b.id FROM b WHERE b.id = a.id + 5) x ON true";
    let nulled = "1|(6);2|(7);3|(8);4|;5|;6|";
    answered(
        &mut s,
        &[
            (&format!("SELECT count(x) {derived}"), "3"),
            (
                "SELECT a.id, x::text FROM a LEFT JOIN (SELECT id, v FROM b) x ON x.id = a.id + 5 \
                 ORDER BY a.id",
                "1|(6,600);2|(7,700);3|(8,800);4|;5|;6|",
            ),
            (
                "SELECT a.id, x IS NULL, x IS NOT NULL, x IS DISTINCT FROM NULL FROM a LEFT JOIN \
                 (SELECT id, NULL::int AS n FROM b) x ON x.id = a.id + 5 ORDER BY a.id",
                "1|f|f|t;2|f|f|t;3|f|f|t;4|t|f|f;5|t|f|f;6|t|f|f",
            ),
            (
                &format!("SELECT a.id, row_to_json(x)::text {derived} ORDER BY a.id"),
                "1|{\"id\":6};2|{\"id\":7};3|{\"id\":8};4|;5|;6|",
            ),
            (
                &format!("SELECT a.id, jsonb_build_object('r', x)::text {derived} ORDER BY a.id"),
                "1|{\"r\": {\"id\": 6}};2|{\"r\": {\"id\": 7}};3|{\"r\": {\"id\": 8}};4|{\"r\": \
                 null};5|{\"r\": null};6|{\"r\": null}",
            ),
            (
                "SELECT count(x), count(*) FROM a LEFT JOIN (SELECT NULL::int AS n, id FROM b) x ON \
                 x.id = a.id + 5",
                "3|6",
            ),
            ("SELECT count(x) FROM (SELECT id FROM b) x RIGHT JOIN a ON x.id = a.id + 5", "3"),
            (
                "SELECT count(x), count(y) FROM (SELECT id FROM a) x FULL JOIN (SELECT id FROM b) y \
                 ON x.id = y.id - 3",
                "6|8",
            ),
            (
                &format!(
                    "SELECT a.id, (SELECT x::text FROM s.z z WHERE z.id = 1) {derived} ORDER BY a.id"
                ),
                nulled,
            ),
            (
                &format!(
                    "SELECT a.id, (SELECT x IS NULL FROM s.z z WHERE z.id = 1) {derived} ORDER BY a.id"
                ),
                "1|f;2|f;3|f;4|t;5|t;6|t",
            ),
            (
                "WITH w AS (SELECT id FROM b) SELECT count(w) FROM a LEFT JOIN w ON w.id = a.id + 5",
                "3",
            ),
            (
                "WITH w AS (SELECT id FROM b) SELECT a.id, w::text FROM a LEFT JOIN w ON w.id = a.id \
                 + 5 ORDER BY a.id",
                nulled,
            ),
            (
                "SELECT count(f) FROM a LEFT JOIN generate_series(6, 8) WITH ORDINALITY f ON f.f = \
                 a.id + 5",
                "3",
            ),
            (
                "SELECT a.id, f::text FROM a LEFT JOIN unnest(ARRAY[6, 7], ARRAY['x', 'y']) f(n, s) \
                 ON f.n = a.id + 5 ORDER BY a.id",
                "1|(6,x);2|(7,y);3|;4|;5|;6|",
            ),
            (
                "SELECT a.id, f::text, f IS NULL FROM a LEFT JOIN jsonb_to_record('{\"n\": 6}') AS \
                 f(n int, m text) ON f.n = a.id + 5 ORDER BY a.id",
                "1|(6,)|f;2||t;3||t;4||t;5||t;6||t",
            ),
            (
                "SELECT a.id, f::text, f IS NULL FROM a LEFT JOIN ROWS FROM (generate_series(6, 7), \
                 generate_series(1, 1)) f(n, m) ON f.n = a.id + 5 ORDER BY a.id",
                "1|(6,1)|f;2|(7,)|f;3||t;4||t;5||t;6||t",
            ),
            (&format!("SELECT count(x) {lateral}"), "3"),
            (
                "SELECT a.id, x::text FROM a LEFT JOIN LATERAL (SELECT b.id, b.w FROM b WHERE b.id = \
                 a.id + 2) x ON true ORDER BY a.id",
                "1|(3,10.00);2|(4,20.00);3|(5,25.00);4|(6,);5|(7,3.25);6|(8,4.00)",
            ),
            (
                "SELECT a.id, x IS NULL, x::text FROM a LEFT JOIN LATERAL (SELECT NULL::int AS n FROM \
                 b WHERE b.id = a.id + 5) x ON true ORDER BY a.id",
                "1|t|();2|t|();3|t|();4|t|;5|t|;6|t|",
            ),
            (
                &format!(
                    "SELECT a.id, (SELECT x::text FROM s.z z WHERE z.id = 1) {lateral} ORDER BY a.id"
                ),
                nulled,
            ),
            (
                "SELECT a.id, x::text FROM a LEFT JOIN (b JOIN (SELECT id AS k FROM s.z) x ON x.k = \
                 b.id) ON b.id = a.id ORDER BY a.id",
                "1|(1);2|(2);3|;4|;5|;6|",
            ),
            (
                &format!("SELECT array_agg(x ORDER BY a.id)::text {derived}"),
                "{(6),(7),(8),NULL,NULL,NULL}",
            ),
            (&format!("SELECT a.id, x.*::text {derived} ORDER BY a.id"), nulled),
            (&format!("SELECT a.id, x = x {derived} ORDER BY a.id"), "1|t;2|t;3|t;4|;5|;6|"),
            (
                "SELECT a.id, coalesce(x::text, 'none') FROM a LEFT JOIN (VALUES (6), (7)) x(n) ON \
                 x.n = a.id + 5 ORDER BY a.id",
                "1|(6);2|(7);3|none;4|none;5|none;6|none",
            ),
        ],
    );
}

#[test]
fn a_row_cast_to_a_table_s_row_type_by_its_schema_or_in_parentheses_is_read() {
    let mut s = together(&census("rowcast"));
    answered(
        &mut s,
        &[
            ("SELECT ROW(1, 10, 'one')::public.a::text", "(1,10,one)"),
            ("SELECT pg_typeof(ROW(1, 10, 'one')::public.a)::text", "a"),
            ("SELECT CAST(ROW(1, 10, 'one') AS public.a)::text", "(1,10,one)"),
            ("SELECT (ROW(2, 20)::s.z).g", "20"),
            ("SELECT ((1, 10, 'x'))::a::text", "(1,10,x)"),
            ("SELECT CAST(((1, 10, 'x')) AS a)::text", "(1,10,x)"),
            ("SELECT (((1, 10, 'x')))::a::text", "(1,10,x)"),
            ("SELECT ((1, 10, 'x'))::public.a::text", "(1,10,x)"),
            ("SELECT (((1, 10, 'x'))::a).name", "x"),
            ("SELECT ((1, 'one'))::pair::text", "(1,one)"),
        ],
    );
    refused(&mut s, &[("SELECT ((1, 10))::a::text", "42846", "cannot cast type record to a\nDETAIL:  Input has too few columns.")]);
}

#[test]
fn a_step_s_whole_row_is_read_inside_a_query_whose_from_holds_a_derived_table() {
    let mut s = together(&census("inderived"));
    answered(
        &mut s,
        &[
            (
                "SELECT a.id, (SELECT x.b IS NULL FROM s.z z, LATERAL (SELECT b) x WHERE z.id = 1) \
                 FROM a LEFT JOIN b ON b.id = a.id + 5 ORDER BY a.id",
                "1|f;2|f;3|f;4|t;5|t;6|t",
            ),
            (
                "SELECT a.id, (SELECT pg_typeof(x)::text FROM s.z z, (SELECT a) x WHERE z.id = 1) \
                 FROM a WHERE a.id = 1",
                "1|record",
            ),
            (
                "SELECT a.id, (SELECT x.a::text FROM s.z z, (SELECT a) x WHERE z.id = 1) FROM a \
                 WHERE a.id < 3 ORDER BY a.id",
                "1|(1,10,one);2|(2,10,two)",
            ),
            (
                "SELECT a.id, (SELECT x.r::text FROM (SELECT b AS r) x) FROM a LEFT JOIN b ON b.id = \
                 a.id + 5 ORDER BY a.id",
                "1|(6,4,600,);2|(7,5,700,3.25);3|(8,6,800,4.00);4|;5|;6|",
            ),
            (
                "SELECT a.id, (SELECT count(*) FROM (SELECT a) x, s.z z) FROM a WHERE a.id = 1",
                "1|2",
            ),
        ],
    );
}

#[test]
fn a_limit_s_subquery_is_read_beside_with_ties_a_locking_clause_and_as_values() {
    let mut s = Snail::open(&census("limits")).unwrap();
    answered(
        &mut s,
        &[
            ("SELECT id FROM a ORDER BY id FETCH FIRST (SELECT 2) ROWS WITH TIES", "1;2"),
            ("SELECT g FROM a ORDER BY g FETCH FIRST (SELECT 3) ROWS WITH TIES", "10;10;20;20"),
            ("SELECT id FROM a ORDER BY id LIMIT (VALUES (2))", "1;2"),
            ("SELECT id FROM a ORDER BY id OFFSET (VALUES (4))", "5;6"),
            (
                "SELECT (SELECT string_agg(b.id::text, ',' ORDER BY b.id) FROM (SELECT b.id FROM b \
                 ORDER BY b.id LIMIT a.id) b) FROM a WHERE a.id < 3",
                "1;1,2",
            ),
            (
                "SELECT (SELECT string_agg(b.id::text, ',' ORDER BY b.id) FROM (SELECT b.id FROM b \
                 ORDER BY b.id OFFSET a.id) b) FROM a WHERE a.id > 5 ORDER BY a.id",
                "7,8",
            ),
            (
                "SELECT a.id, (SELECT count(*) FROM (SELECT b.id FROM b LIMIT a.g / 10) q) FROM a \
                 ORDER BY a.id",
                "1|1;2|1;3|2;4|2;5|3;6|3",
            ),
        ],
    );
    refused(
        &mut s,
        &[
            (
                "SELECT g FROM a ORDER BY g FETCH FIRST (SELECT 1) + 2 ROWS WITH TIES",
                "42601",
                "syntax error at or near \"+\"",
            ),
            (
                "SELECT id FROM a ORDER BY id LIMIT (VALUES (2), (3))",
                "21000",
                "more than one row returned by a subquery used as an expression",
            ),
        ],
    );
    // Beside a locking clause, its rows locked as many as its count, its count's call made once.
    let mut w = Snail::open_writing(&census("limitslocked")).unwrap();
    answered(
        &mut w,
        &[
            ("SELECT id FROM a ORDER BY id LIMIT (SELECT 2) FOR UPDATE", "1;2"),
            ("SELECT id FROM a ORDER BY id LIMIT (SELECT 2) OFFSET (SELECT 1) FOR SHARE", "2;3"),
            ("SELECT id FROM a ORDER BY id LIMIT (SELECT 2.5) FOR UPDATE", "1;2;3"),
            ("SELECT id FROM a ORDER BY id LIMIT (SELECT NULL::int) OFFSET 4 FOR UPDATE", "5;6"),
            ("SELECT id FROM a ORDER BY id LIMIT (SELECT nextval('sq')) FOR UPDATE", "1"),
            ("SELECT nextval('sq')", "2"),
        ],
    );
    refused(
        &mut w,
        &[
            ("SELECT id FROM a ORDER BY id LIMIT (SELECT 1/0) FOR UPDATE", "22012", "division by zero"),
            (
                "SELECT id FROM a ORDER BY id LIMIT (SELECT a.id) FOR UPDATE",
                "42P10",
                "argument of LIMIT must not contain variables",
            ),
            (
                "SELECT id FROM a ORDER BY id LIMIT (SELECT -1) FOR UPDATE",
                "2201W",
                "LIMIT must not be negative",
            ),
            (
                "SELECT id FROM a ORDER BY id LIMIT (SELECT '2') FOR UPDATE",
                "42804",
                "argument of LIMIT must be type bigint, not type text",
            ),
        ],
    );
}

// A VALUES list in parentheses where an expression stands, a subquery of the list, as 18.6 reads
// it (asked 2026-12-04 in `warren_snail_probe_line6`, phase 36's `r281t.probe`), R281.
#[test]
fn a_values_list_in_parentheses_is_a_subquery_where_an_expression_stands() {
    let mut s = Snail::open(&census("values-scalar")).unwrap();
    answered(
        &mut s,
        &[
            ("SELECT (VALUES (7))", "7"),
            ("SELECT x.column1 FROM (SELECT (VALUES (7))) x", "7"),
            ("SELECT ((VALUES (7))), (VALUES (7) ORDER BY 1)", "7|7"),
            (
                "SELECT (VALUES (7), (8) LIMIT 1), (VALUES (1) UNION ALL VALUES (2) ORDER BY 1 DESC \
                 LIMIT 1)",
                "7|2",
            ),
            ("SELECT (VALUES (7)) + 1, (VALUES ('a'::text)) || 'b'", "8|ab"),
            ("SELECT id, (VALUES (id * 2)) FROM a WHERE id < 4 ORDER BY id", "1|2;2|4;3|6"),
            ("SELECT id FROM a WHERE g = (VALUES (20)) ORDER BY id", "3;4"),
            ("SELECT g, count(*) FROM a GROUP BY g HAVING g > (VALUES (15)) ORDER BY g", "20|2;30|2"),
            (
                "SELECT coalesce(NULL, (VALUES (3))), CASE WHEN true THEN (VALUES (5)) END, \
                 (VALUES ((VALUES (4))))",
                "3|5|4",
            ),
            ("SELECT EXISTS (VALUES (1)), (VALUES (NULL::int)) IS NULL", "t|t"),
            ("SELECT v.x FROM a, (VALUES (1)) AS v(x) WHERE a.id = 1", "1"),
            ("(VALUES (1)) UNION (VALUES (2)) ORDER BY 1", "1;2"),
        ],
    );
    refused(
        &mut s,
        &[
            ("SELECT (VALUES (1), (2))", "21000", "more than one row returned by a subquery used as an expression"),
            ("SELECT (VALUES (7, 8))", "42601", "subquery must return only one column"),
        ],
    );
}

// An IN whose parentheses open on another: a subquery where they hold one question, a list whose
// first expression is a subquery where they hold more, as 18.6's grammar reads them (asked
// 2026-12-04 in `warren_snail_probe_line6`, phase 38's `r351t.probe`), R351.
#[test]
fn an_in_list_opening_on_a_subquery_in_parentheses_is_read_as_18_6_reads_it() {
    let mut s = Snail::open(&census("in-parenthesized")).unwrap();
    answered(
        &mut s,
        &[
            ("SELECT 1 IN ((SELECT 1)), 1 IN ((SELECT 1), 2), 3 IN ((SELECT 1), 2), 1 IN ((VALUES (1)))", "t|t|f|t"),
            (
                "SELECT 1 NOT IN ((SELECT 1)), 1 NOT IN ((SELECT 1), 2), 3 NOT IN ((SELECT 1), 2), 1 NOT IN \
                 ((VALUES (1)))",
                "f|f|t|f",
            ),
            (
                "SELECT 2 IN ((SELECT 1 UNION SELECT 2)), 2 IN ((SELECT 1), (SELECT 2)), 2 IN ((SELECT 1) \
                 UNION (SELECT 2))",
                "t|t|t",
            ),
            ("SELECT 2 IN (((SELECT 1)), 2), 2 IN (((SELECT 2))), 1 IN ((VALUES (1)), 2)", "t|t|t"),
            (
                "SELECT NULL::int IN ((SELECT 1), 2), 2 IN ((SELECT NULL::int), 2), 3 IN ((SELECT NULL::int), 2)",
                "|t|",
            ),
            ("SELECT 'a' IN ((SELECT 'a'), 'b'), 'b' IN ((SELECT 'a'::text), 'b')", "t|t"),
            ("SELECT id FROM a WHERE g IN ((SELECT max(g) FROM a), 10) ORDER BY id", "1;2;5;6"),
            ("SELECT id FROM a WHERE g NOT IN ((SELECT min(g) FROM a), 20) ORDER BY id", "5;6"),
            (
                "SELECT id FROM a WHERE id IN ((SELECT a_id FROM b WHERE b.v = 10 * a.g + 100), 6) ORDER BY id",
                "1;6",
            ),
            ("SELECT id FROM a WHERE id IN ((SELECT a_id FROM b WHERE v > 450)) ORDER BY id", "3;4;5;6"),
            ("SELECT id FROM a WHERE id IN ((SELECT a_id FROM b ORDER BY v DESC LIMIT 1)) ORDER BY id", "6"),
            ("SELECT id FROM a WHERE id IN ((SELECT a_id FROM b ORDER BY v DESC) LIMIT 1) ORDER BY id", "6"),
            ("SELECT id, g IN ((SELECT 10), (SELECT 30)) FROM a ORDER BY id", "1|t;2|t;3|f;4|f;5|t;6|t"),
        ],
    );
    refused(
        &mut s,
        &[
            (
                "SELECT 2 IN ((SELECT 1 UNION SELECT 2), 3)",
                "21000",
                "more than one row returned by a subquery used as an expression",
            ),
            ("SELECT 1 IN ((SELECT 1, 2), 3)", "42601", "subquery must return only one column"),
        ],
    );
}

#[test]
fn an_aggregate_of_the_query_around_refuses_its_ungrouped_columns_in_the_order_18_6_meets_them() {
    let mut s = Snail::open(&census("around")).unwrap();
    let around = "subquery uses ungrouped column \"a.id\" from outer query";
    let own = "column \"a.id\" must appear in the GROUP BY clause or be used in an aggregate function";
    refused(
        &mut s,
        &[
            ("SELECT (SELECT max(a) FROM b WHERE b.a_id = a.id)::text FROM a ORDER BY a.id", "42803", around),
            ("SELECT (SELECT max(a) FROM b WHERE b.a_id = a.id)::text FROM a", "42803", around),
            ("SELECT a.id, (SELECT max(a) FROM b WHERE b.a_id = a.id)::text FROM a", "42803", own),
            ("SELECT (SELECT max(a) FROM b WHERE b.a_id = a.id)::text, a.id FROM a", "42803", around),
            ("SELECT (SELECT count(a) FROM b WHERE b.a_id = a.id) FROM a ORDER BY a.g", "42803", around),
            ("SELECT (SELECT max(a) FROM b WHERE b.a_id = a.id)::text FROM a GROUP BY a.g", "42803", around),
        ],
    );
    answered(
        &mut s,
        &[
            (
                "SELECT (SELECT max(a) FROM b WHERE b.a_id = a.g)::text FROM a GROUP BY a.g ORDER BY a.g",
                ";;",
            ),
            ("SELECT count(*), (SELECT count(a) FROM b WHERE b.id = 1) FROM a", "6|6"),
        ],
    );
}

#[test]
fn set_of_a_composite_column_s_field_sets_that_field() {
    for (sql, rows, pg) in [
        ("UPDATE t SET pr.f = 9 WHERE id = 1", 1, "1|(9,one);2|(2,two);3|(3,three);4|;5|(5,five)"),
        ("UPDATE t SET pr.s = 'x', pr.f = 4 WHERE id < 3", 2, "1|(4,x);2|(4,x);3|(3,three);4|;5|(5,five)"),
        ("UPDATE t SET pr.f = 9 WHERE id = 4", 1, "1|(1,one);2|(2,two);3|(3,three);4|(9,);5|(5,five)"),
        ("UPDATE t SET pr.f = 1, pr.f = 2 WHERE id = 1", 1, "1|(2,one);2|(2,two);3|(3,three);4|;5|(5,five)"),
        ("UPDATE t SET pr.f = (pr).f + 10 WHERE id < 3", 2, "1|(11,one);2|(12,two);3|(3,three);4|;5|(5,five)"),
    ] {
        let path = census("fields");
        let mut w = Snail::open_writing(&path).unwrap();
        assert_eq!(w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).rows, rows, "{sql}");
        let (b, _) = w.ask("SELECT id, pr::text FROM t ORDER BY id", None).unwrap();
        assert_eq!(written(&w, &b), pg, "{sql}");
    }
    let path = census("fields-refused");
    let mut w = Snail::open_writing(&path).unwrap();
    for (sql, code, words) in [
        (
            "UPDATE t SET pr.zz = 9 WHERE id = 1",
            "42703",
            "cannot assign to field \"zz\" of column \"pr\" because there is no such column in data \
             type pair",
        ),
        (
            "UPDATE t SET f.x = 9 WHERE id = 1",
            "42804",
            "cannot assign to field \"x\" of column \"f\" because its type boolean is not a composite \
             type",
        ),
        ("UPDATE t SET t.f = true WHERE id = 1", "42703", "column \"t\" of relation \"t\" does not exist"),
        (
            "UPDATE t SET pr.f = 1, pr = ROW(2, 'b') WHERE id = 1",
            "42601",
            "multiple assignments to same column \"pr\"",
        ),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!((e.sqlstate(), e.to_string().as_str()), (Some(code), words), "{sql}");
    }
}

#[test]
fn xmin_is_refused_by_name_where_a_table_holds_it_on_a_server() {
    let mut s = Snail::open(&census("xmin")).unwrap();
    for (sql, named) in [
        ("SELECT xmin IS NOT NULL FROM a WHERE id = 1", "xmin"),
        ("SELECT a.xmin FROM a WHERE id = 1", "xmin"),
        ("SELECT xmax, cmin, cmax FROM a WHERE id = 1", "xmax"),
    ] {
        let e = s.ask(sql, None).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!(
            e.to_string(),
            format!("the system column {named} names a heap tuple's version, and a snail has no heap: it is not read"),
            "{sql}"
        );
    }
    answered(&mut s, &[("SELECT xmin FROM (SELECT 1 AS xmin) s", "1")]);
}

#[test]
fn sql_json_s_query_functions_answer_as_18_6_answers_them() {
    let mut s = Snail::open(&census("sqljson")).unwrap();
    answered(
        &mut s,
        &[
            ("SELECT JSON_VALUE(j, '$.a') FROM t ORDER BY id", "x;y;z;;x"),
            ("SELECT JSON_VALUE(j, '$.b' RETURNING int) FROM t ORDER BY id", ";;1;;"),
            ("SELECT JSON_VALUE(j, '$.a' RETURNING int) FROM t ORDER BY id", ";;;;"),
            ("SELECT JSON_VALUE(j, '$.a' RETURNING int DEFAULT -1 ON ERROR) FROM t WHERE id <> 4 ORDER BY id", "-1;-1;-1;-1"),
            ("SELECT JSON_VALUE(j, '$.zz' DEFAULT 'none' ON EMPTY) FROM t WHERE id <> 4 ORDER BY id", "none;none;none;none"),
            ("SELECT JSON_VALUE(j, '$.zz' NULL ON EMPTY ERROR ON ERROR) FROM t WHERE id = 1", ""),
            ("SELECT JSON_VALUE(j, 'strict $.zz') FROM t WHERE id = 1", ""),
            ("SELECT JSON_VALUE(jsonb '{\"a\": [1,2]}', '$.a')", ""),
            ("SELECT JSON_VALUE(jsonb '{\"a\": 1}', '$.a ? (@ > $x)' PASSING 0 AS x)", "1"),
            ("SELECT JSON_VALUE(jsonb '{\"a\": 1}', '$.a + $x' PASSING 10 AS x RETURNING numeric)", "11"),
            ("SELECT JSON_VALUE(jsonb '\"2026-01-05\"', '$' RETURNING date)", "2026-01-05"),
            ("SELECT JSON_VALUE(jsonb '\"abc\"', '$' RETURNING varchar(2))", ""),
            ("SELECT JSON_VALUE(jsonb 'true', '$' RETURNING boolean)", "t"),
            ("SELECT JSON_VALUE(jsonb 'null', '$')", ""),
            ("SELECT JSON_VALUE(jsonb '{\"a\":1}', '$' )", ""),
            ("SELECT JSON_VALUE('{\"a\": \"x\"}', '$.a')", "x"),
            ("SELECT JSON_VALUE('{\"a\": \"x\"}'::json, '$.a')", "x"),
            ("SELECT JSON_VALUE(NULL::jsonb, '$.a')", ""),
            ("SELECT JSON_VALUE(jsonb '1', 'lax $' RETURNING text)", "1"),
            ("SELECT pg_typeof(JSON_VALUE(jsonb '1', '$'))::text", "text"),
            ("SELECT JSON_QUERY(j, '$.a') FROM t ORDER BY id", "\"x\";\"y\";\"z\";;\"x\""),
            ("SELECT JSON_QUERY(j, '$') FROM t ORDER BY id", "{\"a\": \"x\"};{\"a\": \"y\"};{\"a\": \"z\", \"b\": 1};;{\"a\": \"x\"}"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": [1,2]}', '$.a[*]')", ""),
            ("SELECT JSON_QUERY(jsonb '{\"a\": [1,2]}', '$.a[*]' WITH WRAPPER)", "[1, 2]"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": [1,2]}', '$.a[*]' WITH CONDITIONAL WRAPPER)", "[1, 2]"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": [1,2]}', '$.a' WITH CONDITIONAL WRAPPER)", "[1, 2]"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": [1,2]}', '$.a' WITH UNCONDITIONAL ARRAY WRAPPER)", "[[1, 2]]"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": [1,2]}', '$.a' WITHOUT WRAPPER)", "[1, 2]"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": \"x\"}', '$.a' OMIT QUOTES)", ""),
            ("SELECT JSON_QUERY(jsonb '{\"a\": \"x\"}', '$.a' KEEP QUOTES)", "\"x\""),
            ("SELECT JSON_QUERY(jsonb '{\"a\": \"x\"}', '$.a' RETURNING text)", "\"x\""),
            ("SELECT JSON_QUERY(jsonb '{\"a\": \"x\"}', '$.a' RETURNING text OMIT QUOTES)", "x"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": \"x\"}', '$.a' RETURNING json)", "\"x\""),
            ("SELECT JSON_QUERY(jsonb '{\"a\": 1}', '$.zz' EMPTY ARRAY ON EMPTY)", "[]"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": 1}', '$.zz' EMPTY OBJECT ON EMPTY)", "{}"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": 1}', 'strict $.zz' EMPTY ON ERROR)", "[]"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": 1}', '$.zz' DEFAULT '\"d\"' ON EMPTY)", "\"d\""),
            ("SELECT JSON_QUERY(jsonb '{\"a\": [1,2]}', '$.a' RETURNING int[])", "{1,2}"),
            ("SELECT pg_typeof(JSON_QUERY(jsonb '1', '$'))::text", "jsonb"),
            ("SELECT JSON_EXISTS(j, '$.a') FROM t ORDER BY id", "t;t;t;;t"),
            ("SELECT JSON_EXISTS(j, '$.b') FROM t ORDER BY id", "f;f;t;;f"),
            ("SELECT JSON_EXISTS(jsonb '{\"a\": 1}', 'strict $.zz')", "f"),
            ("SELECT JSON_EXISTS(jsonb '{\"a\": 1}', 'strict $.zz' TRUE ON ERROR)", "t"),
            ("SELECT JSON_EXISTS(jsonb '{\"a\": 1}', 'strict $.zz' UNKNOWN ON ERROR)", ""),
            ("SELECT JSON_EXISTS(jsonb '{\"a\": 1}', '$.a ? (@ > $x)' PASSING 5 AS x)", "f"),
            ("SELECT JSON_EXISTS(jsonb '{\"a\": 1}', '$.a ? (@ == $x)' PASSING 1 AS x, 2 AS y)", "t"),
            ("SELECT id FROM t WHERE JSON_EXISTS(j, '$.b') ORDER BY id", "3"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": 1}', '$.zz' WITH WRAPPER)", ""),
            ("SELECT JSON_QUERY(jsonb '{\"a\": [1,2]}', '$.a[*]' WITH CONDITIONAL WRAPPER)", "[1, 2]"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": 1}', '$.a' WITH CONDITIONAL WRAPPER)", "1"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": {\"b\":1}}', '$.a' WITH CONDITIONAL WRAPPER)", "{\"b\": 1}"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": \"x\"}', '$.a' RETURNING jsonb OMIT QUOTES)", ""),
            ("SELECT JSON_QUERY(jsonb '{\"a\": \"1\"}', '$.a' RETURNING jsonb OMIT QUOTES)", "1"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": \"x\"}', '$.a' RETURNING json OMIT QUOTES)", ""),
            ("SELECT JSON_QUERY(jsonb '{\"a\": \"x\"}', '$.a' RETURNING varchar(1))", ""),
            ("SELECT JSON_QUERY(jsonb '{\"a\": \"x\"}', '$.a' RETURNING int)", ""),
            ("SELECT JSON_QUERY(jsonb '{\"a\": \"5\"}', '$.a' RETURNING int OMIT QUOTES)", "5"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": 5}', '$.a' RETURNING int)", "5"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": 1}', '$.zz' EMPTY ON EMPTY)", "[]"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": 1}', '$.zz' NULL ON EMPTY EMPTY OBJECT ON ERROR)", ""),
            ("SELECT JSON_QUERY(jsonb '{\"a\": [1,2]}', '$.a[*]' EMPTY OBJECT ON ERROR)", "{}"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": [1,2]}', '$.a[*]' DEFAULT '[9]' ON ERROR)", "[9]"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": 1}', '$.zz' RETURNING int DEFAULT 5 ON EMPTY)", "5"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": 1}', '$.zz' RETURNING text EMPTY ARRAY ON EMPTY)", "[]"),
            ("SELECT JSON_VALUE(jsonb '{\"a\": 1}', '$.zz' RETURNING int DEFAULT '7' ON EMPTY)", "7"),
            ("SELECT JSON_VALUE(jsonb '{\"a\": \"x\"}', '$.a' RETURNING int DEFAULT '7' ON ERROR)", "7"),
            ("SELECT JSON_VALUE(jsonb '{\"a\": 1.5}', '$.a' RETURNING int)", ""),
            ("SELECT JSON_VALUE(jsonb '{\"a\": 1.5}', '$.a' RETURNING numeric(3,0))", "2"),
            ("SELECT JSON_VALUE(jsonb '{\"a\": true}', '$.a' RETURNING int)", ""),
            ("SELECT JSON_VALUE(jsonb '{\"a\": \"2026-01-05 10:00\"}', '$.a' RETURNING timestamptz)", "2026-01-05 10:00:00+00"),
            ("SELECT JSON_VALUE(jsonb '{\"a\": \"2026-01-05\"}', '$.a.datetime()' RETURNING date)", "2026-01-05"),
            ("SELECT JSON_VALUE(jsonb '{\"a\": \"2026-01-05\"}', '$.a.datetime()')", "2026-01-05"),
            ("SELECT JSON_VALUE(jsonb '{\"a\": 1}', '$.a' RETURNING jsonb)", "1"),
            ("SELECT JSON_VALUE(jsonb '{\"a\": \"x\"}', '$.a' RETURNING json)", "\"x\""),
            ("SELECT JSON_VALUE(jsonb '{\"a\": 1}', '$.a' RETURNING int[])", ""),
            ("SELECT JSON_VALUE(jsonb '{\"a\": 1}', '$.a' PASSING 1 AS a, 2 AS a)", "1"),
            ("SELECT JSON_VALUE(jsonb '{\"a\": 1}', '$ ? (@.a == $v).a' PASSING 'x' AS v)", ""),
            ("SELECT JSON_VALUE(jsonb '[1,2]', '$[$i]' PASSING 1 AS i)", "2"),
            ("SELECT JSON_VALUE(jsonb '{\"a\": 1}', '$.a' PASSING jsonb '{\"q\":1}' AS v)", "1"),
            ("SELECT JSON_VALUE(jsonb '{\"a\": 1}', '$v.q' PASSING jsonb '{\"q\":7}' AS v)", "7"),
            ("SELECT JSON_VALUE(jsonb '{\"a\": 1}', '$.a ? (@ < $d)' PASSING date '2026-01-01' AS d)", ""),
            ("SELECT JSON_VALUE(jsonb '{\"a\": 1}', NULL)", ""),        ],
    );
    refused(
        &mut s,
        &[
            ("SELECT JSON_VALUE(j, '$.a' RETURNING int ERROR ON ERROR) FROM t WHERE id = 1", "22P02", "invalid input syntax for type integer: \"x\""),
            ("SELECT JSON_VALUE(j, '$.zz' ERROR ON EMPTY) FROM t WHERE id = 1", "22035", "no SQL/JSON item found for specified path"),
            ("SELECT JSON_VALUE(j, 'strict $.zz' ERROR ON ERROR) FROM t WHERE id = 1", "2203A", "JSON object does not contain key \"zz\""),
            ("SELECT JSON_VALUE(jsonb '{\"a\": [1,2]}', '$.a' ERROR ON ERROR)", "2203F", "JSON path expression in JSON_VALUE must return single scalar item"),
            ("SELECT JSON_VALUE(jsonb '{\"a\": [1,2]}', '$.a[*]' ERROR ON ERROR)", "22034", "JSON path expression in JSON_VALUE must return single scalar item"),
            ("SELECT JSON_VALUE(jsonb '{\"a\":1}', '$' ERROR ON ERROR)", "2203F", "JSON path expression in JSON_VALUE must return single scalar item"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": [1,2]}', '$.a[*]' ERROR ON ERROR)", "22034", "JSON path expression in JSON_QUERY must return single item when no wrapper is requested"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": \"x\"}', '$.a' WITH WRAPPER OMIT QUOTES)", "42601", "SQL/JSON QUOTES behavior must not be specified when WITH WRAPPER is used"),
            ("SELECT JSON_EXISTS(jsonb '{\"a\": 1}', 'strict $.zz' ERROR ON ERROR)", "2203A", "JSON object does not contain key \"zz\""),
            ("SELECT JSON_QUERY(jsonb '{\"a\": 1}', '$.zz' WITH WRAPPER ERROR ON EMPTY)", "22035", "no SQL/JSON item found for specified path"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": 1}', '$.zz' ERROR ON EMPTY)", "22035", "no SQL/JSON item found for specified path"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": 1}', '$.zz' DEFAULT 5 ON EMPTY)", "42846", "cannot cast behavior expression of type integer to jsonb"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": 1}', '$.zz' RETURNING int EMPTY ARRAY ON EMPTY)", "42804", "could not coerce ON EMPTY expression (EMPTY ARRAY) to the RETURNING type"),
            ("SELECT JSON_VALUE(jsonb '{\"a\": 1}', '$.zz' RETURNING int DEFAULT 'x' ON EMPTY)", "22P02", "invalid input syntax for type integer: \"x\""),
            ("SELECT JSON_VALUE(jsonb '{\"a\": \"x\"}', '$.a' RETURNING int DEFAULT 'y' ON ERROR)", "22P02", "invalid input syntax for type integer: \"y\""),
            ("SELECT JSON_VALUE(jsonb '{\"a\": 1}', '$.zz' DEFAULT 1 / 0 ON EMPTY)", "22012", "division by zero"),
            ("SELECT JSON_VALUE(jsonb '{\"a\": 1}', '$.zz' DEFAULT id ON EMPTY) FROM a WHERE id = 1", "42804", "can only specify a constant, non-aggregate function, or operator expression for DEFAULT"),
            ("SELECT JSON_VALUE(jsonb '{\"a\": 1}', '$.a' EMPTY ON ERROR)", "42601", "invalid ON ERROR behavior"),
            ("SELECT JSON_VALUE(jsonb '{\"a\": 1}', '$q')", "42704", "could not find jsonpath variable \"q\""),
            ("SELECT JSON_VALUE(jsonb '{\"a\": 1}', '$.a' RETURNING int FORMAT JSON)", "42601", "cannot specify FORMAT JSON in RETURNING clause of JSON_VALUE()"),
            ("SELECT JSON_VALUE(jsonb '{\"a\": 1}', 'bad path')", "42601", "syntax error at or near \" \" of jsonpath input"),
            ("SELECT JSON_VALUE('not json', '$')", "22P02", "invalid input syntax for type json"),
            ("SELECT JSON_VALUE('not json', '$' ERROR ON ERROR)", "22P02", "invalid input syntax for type json"),
            ("SELECT JSON_VALUE(1, '$')", "42846", "cannot cast type integer to jsonb"),
            ("SELECT JSON_EXISTS(jsonb '{\"a\": 1}', '$.a' RETURNING int)", "42601", "syntax error at or near \"RETURNING\""),
            ("SELECT JSON_EXISTS(jsonb '{\"a\": 1}', '$.a' NULL ON ERROR)", "42601", "invalid ON ERROR behavior"),
            ("SELECT JSON_QUERY(jsonb '{\"a\": 1}', '$.a' TRUE ON ERROR)", "42601", "invalid ON ERROR behavior"),
        ],

    );
}

#[test]
fn sql_json_s_constructors_answer_as_18_6_answers_them() {
    let mut s = Snail::open(&census("made")).unwrap();
    let pairs = "FROM (VALUES ('a', 1), ('b', NULL)) x(k, v)";
    answered(
        &mut s,
        &[
            ("SELECT JSON_OBJECT('a': 1)", "{\"a\" : 1}"),
            ("SELECT JSON_OBJECT('a' VALUE 1, 'b': NULL)", "{\"a\" : 1, \"b\" : null}"),
            ("SELECT JSON_OBJECT('a' VALUE 1, 'b': NULL ABSENT ON NULL)", "{\"a\" : 1}"),
            ("SELECT JSON_OBJECT('a': 1, 'a': 2 WITHOUT UNIQUE KEYS)", "{\"a\" : 1, \"a\" : 2}"),
            ("SELECT JSON_OBJECT('a': 1, 'b': 2 WITH UNIQUE)", "{\"a\" : 1, \"b\" : 2}"),
            ("SELECT JSON_OBJECT('a': 1 RETURNING jsonb)", "{\"a\": 1}"),
            ("SELECT JSON_OBJECT('a': 1 RETURNING text FORMAT JSON)", "{\"a\" : 1}"),
            ("SELECT JSON_OBJECT('a': 1 RETURNING bytea)", "\\x7b226122203a20317d"),
            ("SELECT JSON_OBJECT('a': '{\"x\":1}' FORMAT JSON)", "{\"a\" : {\"x\":1}}"),
            ("SELECT JSON_OBJECT('a': '{\"x\":1}')", "{\"a\" : \"{\\\"x\\\":1}\"}"),
            ("SELECT JSON_OBJECT('a': '{\"x\":1}'::jsonb)", "{\"a\": {\"x\": 1}}"),
            ("SELECT pg_typeof(JSON_OBJECT('a': '{\"x\":1}'::jsonb))::text", "jsonb"),
            ("SELECT JSON_OBJECT('a': 1, 'a': 2 RETURNING jsonb)", "{\"a\": 2}"),
            ("SELECT JSON_OBJECT('a': NULL, 'b': 1 ABSENT ON NULL WITH UNIQUE KEYS RETURNING jsonb)", "{\"b\": 1}"),
            ("SELECT JSON_OBJECT(), JSON_OBJECT(RETURNING jsonb)", "{}|{}"),
            ("SELECT JSON_OBJECT(name: id) FROM a WHERE id < 3 ORDER BY id", "{\"one\" : 1};{\"two\" : 2}"),
            ("SELECT JSON_OBJECT(1.5: true)", "{\"1.5\" : true}"),
            ("SELECT JSON_OBJECT('{a,1,b,2}')", "{\"a\" : \"1\", \"b\" : \"2\"}"),
            ("SELECT JSON_OBJECT('a' VALUE j) FROM t WHERE id = 1", "{\"a\": {\"a\": \"x\"}}"),
            ("SELECT pg_typeof(JSON_OBJECT('a': 1))::text", "json"),
            ("SELECT JSON_ARRAY(1, NULL, 'x')", "[1, \"x\"]"),
            ("SELECT JSON_ARRAY(1, NULL, 'x' NULL ON NULL)", "[1, null, \"x\"]"),
            ("SELECT JSON_ARRAY(), JSON_ARRAY(1 RETURNING jsonb)", "[]|[1]"),
            ("SELECT JSON_ARRAY('[1]' FORMAT JSON, true)", "[[1], true]"),
            ("SELECT JSON_ARRAY(1, '{\"x\":1}'::jsonb)", "[1, {\"x\": 1}]"),
            ("SELECT JSON_ARRAY(NULL, NULL NULL ON NULL RETURNING jsonb)", "[null, null]"),
            ("SELECT JSON_ARRAY(ARRAY[1,2], ROW(1, 'x'))", "[[1,2], {\"f1\":1,\"f2\":\"x\"}]"),
            ("SELECT JSON_ARRAY(1 RETURNING bytea)", "\\x5b315d"),
            ("SELECT JSON_ARRAY(SELECT id FROM a ORDER BY id)", "[1, 2, 3, 4, 5, 6]"),
            ("SELECT JSON_ARRAY(SELECT id FROM a WHERE id > 100)", ""),
            ("SELECT JSON_ARRAY(SELECT n FROM t ORDER BY id)", "[1, 2, 3, 5]"),
            (
                "SELECT JSON_ARRAY(SELECT name FROM a ORDER BY id RETURNING jsonb)",
                "[\"one\", \"two\", \"three\", \"four\", \"five\", \"six\"]",
            ),
            ("SELECT JSON_ARRAY(VALUES (1), (2))", "[1, 2]"),
            ("SELECT JSON_ARRAY(SELECT id FROM a ORDER BY id RETURNING text)", "[1, 2, 3, 4, 5, 6]"),
            (
                "SELECT a.g, JSON_ARRAY(SELECT b.id FROM b WHERE b.a_id = a.id ORDER BY b.id) FROM a \
                 ORDER BY a.id",
                "10|[1, 2];10|[3];20|[4, 5];20|[6];30|[7];30|[8]",
            ),
            ("SELECT JSON_ARRAYAGG(id ORDER BY id) FROM a", "[1, 2, 3, 4, 5, 6]"),
            ("SELECT JSON_ARRAYAGG(n) FROM t", "[1, 2, 3, 5]"),
            ("SELECT JSON_ARRAYAGG(n NULL ON NULL) FROM t", "[1, 2, 3, null, 5]"),
            ("SELECT JSON_ARRAYAGG(n ORDER BY id NULL ON NULL RETURNING jsonb) FROM t", "[1, 2, 3, null, 5]"),
            ("SELECT JSON_ARRAYAGG(id) FROM a WHERE false", ""),
            ("SELECT g, JSON_ARRAYAGG(id ORDER BY id) FROM a GROUP BY g ORDER BY g", "10|[1, 2];20|[3, 4];30|[5, 6]"),
            ("SELECT JSON_ARRAYAGG(id RETURNING text) FROM a", "[1, 2, 3, 4, 5, 6]"),
            ("SELECT JSON_ARRAYAGG(id RETURNING bytea) FROM a WHERE id < 3", "\\x5b312c20325d"),
            ("SELECT JSON_ARRAYAGG(id ORDER BY id DESC RETURNING jsonb) FILTER (WHERE id > 3) FROM a", "[6, 5, 4]"),
            ("SELECT pg_typeof(JSON_ARRAYAGG(j))::text FROM t", "jsonb"),
            (
                "SELECT JSON_ARRAYAGG(j) FROM t",
                "[{\"a\": \"x\"}, {\"a\": \"y\"}, {\"a\": \"z\", \"b\": 1}, {\"a\": \"x\"}]",
            ),
            (
                "SELECT JSON_ARRAYAGG(id) OVER (ORDER BY id) FROM a",
                "[1];[1, 2];[1, 2, 3];[1, 2, 3, 4];[1, 2, 3, 4, 5];[1, 2, 3, 4, 5, 6]",
            ),
            (
                "SELECT JSON_OBJECTAGG(name: id) FROM a",
                "{ \"one\" : 1, \"two\" : 2, \"three\" : 3, \"four\" : 4, \"five\" : 5, \"six\" : 6 }",
            ),
            ("SELECT JSON_OBJECTAGG(id: name) FROM a WHERE id < 3", "{ \"1\" : \"one\", \"2\" : \"two\" }"),
            (&format!("SELECT JSON_OBJECTAGG(k: v ABSENT ON NULL) {pairs}"), "{ \"a\" : 1 }"),
            (&format!("SELECT JSON_OBJECTAGG(k: v NULL ON NULL RETURNING jsonb) {pairs}"), "{\"a\": 1, \"b\": null}"),
            (&format!("SELECT JSON_OBJECTAGG(k VALUE v RETURNING text) FILTER (WHERE v > 0) {pairs}"), "{ \"a\" : 1 }"),
            ("SELECT JSON_OBJECTAGG(name: id RETURNING jsonb) FROM a WHERE id < 3", "{\"one\": 1, \"two\": 2}"),
            (
                "SELECT g, JSON_OBJECTAGG(name: id) OVER (PARTITION BY g) FROM a WHERE g < 30 ORDER BY id",
                "10|{ \"one\" : 1, \"two\" : 2 };10|{ \"one\" : 1, \"two\" : 2 };20|{ \"three\" : 3, \
                 \"four\" : 4 };20|{ \"three\" : 3, \"four\" : 4 }",
            ),
            ("SELECT JSON('{\"a\":1, \"a\":2}')", "{\"a\":1, \"a\":2}"),
            ("SELECT JSON('{\"a\":1}' WITHOUT UNIQUE KEYS), JSON('{\"a\":1}' FORMAT JSON)", "{\"a\":1}|{\"a\":1}"),
            ("SELECT JSON(NULL), JSON('1'::bytea), JSON('{\"a\":1}'::jsonb)", "|1|{\"a\": 1}"),
            ("SELECT JSON('{\"a\":[{\"b\":1},{\"b\":2}]}' WITH UNIQUE KEYS)", "{\"a\":[{\"b\":1},{\"b\":2}]}"),
            ("SELECT JSON('{\"a\":1}'::bytea WITH UNIQUE KEYS)", "{\"a\":1}"),
            ("SELECT JSON('  [1, 2]  '), pg_typeof(JSON('1'))::text", "  [1, 2]  |json"),
            ("SELECT JSON_SCALAR(1.5), JSON_SCALAR('x'), JSON_SCALAR(true), JSON_SCALAR(NULL)", "1.5|\"x\"|true|"),
            (
                "SELECT JSON_SCALAR(timestamp '2026-01-01 10:00:00'), JSON_SCALAR(timestamptz '2026-01-01 \
                 10:00:00+00')",
                "\"2026-01-01T10:00:00\"|\"2026-01-01T10:00:00+00:00\"",
            ),
            ("SELECT JSON_SCALAR(1e30::float8), JSON_SCALAR('NaN'::float8), JSON_SCALAR(interval '1 day')", "1e+30|\"NaN\"|\"1 day\""),
            ("SELECT JSON_SCALAR('{\"a\":1}'::jsonb), JSON_SCALAR(ARRAY[1,2]), JSON_SCALAR(ROW(1,2))", "{\"a\": 1}|[1,2]|{\"f1\":1,\"f2\":2}"),
            ("SELECT JSON_SCALAR(1.50::numeric), JSON_SCALAR('\\x01'::bytea)", "1.50|\"\\\\x01\""),
            ("SELECT JSON_SCALAR(e) FROM t ORDER BY id", "\"Apple pie\";\"Banana bread\";\"cherry tart\";;\"apple cake\""),
            ("SELECT JSON_SERIALIZE('{\"a\": 1}'), JSON_SERIALIZE('{\"a\": 1}'::json)", "{\"a\": 1}|{\"a\": 1}"),
            ("SELECT JSON_SERIALIZE('{\"a\": 1}' RETURNING bytea)", "\\x7b2261223a20317d"),
            ("SELECT JSON_SERIALIZE('{\"a\":1}'::bytea), JSON_SERIALIZE(NULL)", "{\"a\":1}|"),
            ("SELECT pg_typeof(JSON_SERIALIZE('1'))::text, pg_typeof(JSON_SERIALIZE('1' RETURNING varchar))::text", "text|character varying"),
            ("SELECT JSON_SERIALIZE(JSON_OBJECT('a': 1))", "{\"a\" : 1}"),
            ("SELECT JSON_SERIALIZE(j RETURNING bytea) FROM t ORDER BY id", "\\x01;\\x01;\\x02;;\\x01"),
            (
                "SELECT JSON_SERIALIZE((SELECT jsonb_agg(g) FROM generate_series(1, 300) g) RETURNING bytea)",
                "\\x2c01",
            ),
            (
                "SELECT octet_length(JSON_SERIALIZE(jsonb '{\"b\": 2, \"a\": 1}')), \
                 octet_length(JSON_SERIALIZE(jsonb '[]')), JSON_SERIALIZE(jsonb '[]') IS NULL",
                "1|0|f",
            ),
            // IS JSON, answered since line 6's phase 16.
            ("SELECT e IS JSON FROM t ORDER BY id", "f;f;f;;f"),
            (
                "SELECT '{\"a\":1}' IS JSON, '[1]' IS JSON ARRAY, '[1]' IS JSON OBJECT, '1' IS JSON \
                 SCALAR, '1' IS JSON VALUE",
                "t|t|f|t|t",
            ),
            (
                "SELECT '{\"a\":1, \"a\":2}' IS JSON WITH UNIQUE KEYS, '{\"a\":1, \"a\":2}' IS JSON \
                 WITHOUT UNIQUE KEYS, '{\"a\":1, \"a\":2}' IS JSON OBJECT WITH UNIQUE",
                "f|t|f",
            ),
            ("SELECT '[' IS NOT JSON, NULL IS JSON, j IS JSON OBJECT FROM t WHERE id = 1", "t||t"),
            ("SELECT '{\"a\":1}'::bytea IS JSON", "t"),
        ],
    );
    refused(
        &mut s,
        &[
            ("SELECT JSON_OBJECT('a': 1, 'a': 2 WITH UNIQUE KEYS)", "22030", "duplicate JSON object key value: \"a\""),
            ("SELECT JSON_OBJECT('a': 1, 'a': 2 WITH UNIQUE KEYS RETURNING jsonb)", "22030", "duplicate JSON object key value"),
            ("SELECT JSON_OBJECT('a': NULL, 'a': 1 ABSENT ON NULL WITH UNIQUE KEYS)", "22030", "duplicate JSON object key value: \"a\""),
            ("SELECT JSON_OBJECT(NULL: 1)", "22004", "null value not allowed for object key"),
            ("SELECT JSON_OBJECT(NULL: 1 RETURNING jsonb)", "22023", "argument 1: key must not be null"),
            ("SELECT JSON_OBJECT(ARRAY[1]: 1)", "22023", "key value must be scalar, not array, composite, or json"),
            ("SELECT JSON_OBJECT('a': 1 RETURNING int)", "42846", "cannot cast type json to integer"),
            ("SELECT JSON_OBJECT('a': 'x' RETURNING varchar(5))", "22001", "value too long for type character varying(5)"),
            ("SELECT JSON_OBJECT('a': '[1,' FORMAT JSON)", "22P02", "invalid input syntax for type json"),
            ("SELECT JSON_OBJECT('a': 1 FORMAT JSON)", "42804", "cannot use non-string types with explicit FORMAT JSON clause"),
            ("SELECT JSON_OBJECT('a': 1 WITH UNIQUE KEYS ABSENT ON NULL)", "42601", "syntax error at or near \"ABSENT\""),
            ("SELECT JSON_ARRAY(1 ABSENT ON NULL NULL ON NULL)", "42601", "syntax error at or near \"NULL\""),
            ("SELECT JSON_ARRAY(SELECT id, g FROM a)", "42601", "subquery must return only one column"),
            ("SELECT JSON_ARRAY(SELECT e FROM t ORDER BY id FORMAT JSON)", "22P02", "invalid input syntax for type json"),
            ("SELECT JSON_ARRAYAGG(DISTINCT g) FROM a", "42601", "syntax error at or near \"DISTINCT\""),
            ("SELECT JSON_ARRAYAGG(e FORMAT JSON) FROM t WHERE id = 1", "22P02", "invalid input syntax for type json"),
            ("SELECT JSON_OBJECTAGG(e: n) FROM t", "22004", "null value not allowed for object key"),
            (
                "SELECT JSON_OBJECTAGG(k: v WITH UNIQUE KEYS) FROM (VALUES ('a', 1), ('a', 2)) x(k, v)",
                "22030",
                "duplicate JSON object key value: \"a\"",
            ),
            (
                "SELECT JSON_OBJECTAGG(k: v WITH UNIQUE KEYS ABSENT ON NULL) FROM (VALUES ('a', 1)) x(k, v)",
                "42601",
                "syntax error at or near \"ABSENT\"",
            ),
            ("SELECT JSON('{\"a\":1, \"a\":2}' WITH UNIQUE KEYS)", "22030", "duplicate JSON object key value"),
            ("SELECT JSON('{\"a\":{\"b\":1,\"b\":2}}' WITH UNIQUE KEYS)", "22030", "duplicate JSON object key value"),
            ("SELECT JSON('{\"a\":1}'::json WITH UNIQUE KEYS)", "42804", "cannot use non-string types with WITH UNIQUE KEYS clause"),
            ("SELECT JSON('{\"a\":1}' RETURNING jsonb)", "42601", "syntax error at or near \"RETURNING\""),
            ("SELECT JSON(1)", "42846", "cannot cast type integer to json"),
            ("SELECT JSON('[1,')", "22P02", "invalid input syntax for type json"),
            ("SELECT JSON_SCALAR(1, 2)", "42601", "syntax error at or near \",\""),
            ("SELECT JSON_SERIALIZE('{\"a\": 1}' RETURNING varchar(3))", "22001", "value too long for type character varying(3)"),
            (
                "SELECT JSON_SERIALIZE('{\"a\": 1}' RETURNING int)",
                "42804",
                "cannot use type integer in RETURNING clause of JSON_SERIALIZE()\nHINT:  Try returning a \
                 string type or bytea.",
            ),
            ("SELECT JSON_SERIALIZE('[1,')", "22P02", "invalid input syntax for type json"),
            ("SELECT JSON_SERIALIZE(1)", "42804", "cannot use non-string types with implicit FORMAT JSON clause"),
            ("SELECT 1 IS JSON", "42804", "cannot use type integer in IS JSON predicate"),
        ],
    );
}

// R136: JSON_TABLE in FROM as 18.6 reads it: a regular column JSON_VALUE of its level's item, or
// JSON_QUERY where its type, FORMAT JSON, WRAPPER or QUOTES say; EXISTS JSON_EXISTS; FOR ORDINALITY
// the item's place; each NESTED path's rows joined to its parent's, one path after another, NULL
// where it has none; PASSING's variables in every path; the row pattern's error leaving no row
// unless ERROR ON ERROR.
#[test]
fn json_table_answers_as_18_6_answers_it() {
    let mut s = Snail::open(&census("jsontable")).unwrap();
    answered(
        &mut s,
        &[
            ("SELECT * FROM JSON_TABLE('[{\"a\":1}]'::jsonb, '$[*]' COLUMNS (a int PATH '$.a'))", "1"),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[{\"a\":1,\"b\":\"x\"},{\"a\":2}]', '$[*]' \
                 COLUMNS (n FOR ORDINALITY, a int PATH '$.a', b text PATH '$.b', c text))",
                "1|1|x|;2|2||",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[{\"a\":1,\"b\":\"x\"},{\"a\":2}]', '$[*]' \
                 COLUMNS (a int, b text DEFAULT 'none' ON EMPTY))",
                "1|x;2|none",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[{\"a\":1,\"b\":\"x\"},{\"a\":2}]', '$[*]' \
                 COLUMNS (has_b boolean EXISTS PATH '$.b', b2 int EXISTS PATH '$.b', \
                 b3 text EXISTS PATH '$.b'))",
                "t|1|true;f|0|false",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[{\"a\":{\"x\":1}},{\"a\":[1,2]}]', '$[*]' \
                 COLUMNS (a jsonb PATH '$.a', aj json FORMAT JSON PATH '$.a', \
                 at text FORMAT JSON PATH '$.a' WITH WRAPPER))",
                "{\"x\": 1}|{\"x\": 1}|[{\"x\": 1}];[1, 2]|[1, 2]|[[1, 2]]",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[{\"a\":1,\"k\":[10,20]},{\"a\":2,\"k\":[30]}]', \
                 '$[*]' COLUMNS (a int PATH '$.a', NESTED PATH '$.k[*]' COLUMNS (k int PATH '$')))",
                "1|10;1|20;2|30",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[{\"a\":1,\"k\":[10,20],\"m\":[\"x\"]},{\"a\":2}]', \
                 '$[*]' COLUMNS (a int PATH '$.a', NESTED PATH '$.k[*]' COLUMNS (k int PATH '$'), \
                 NESTED PATH '$.m[*]' COLUMNS (m text PATH '$')))",
                "1|10|;1|20|;1||x;2||",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[{\"a\":1,\"k\":[{\"z\":5}]}]', '$[*]' COLUMNS \
                 (a int PATH '$.a', NESTED PATH '$.k[*]' AS kk COLUMNS (z int PATH '$.z', \
                 NESTED PATH '$.q[*]' COLUMNS (q int PATH '$'))))",
                "1|5|",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[{\"a\":1,\"k\":[10,20]},{\"a\":2,\"k\":[30]}]', \
                 '$[*]' COLUMNS (n FOR ORDINALITY, a int PATH '$.a', NESTED PATH '$.k[*]' \
                 COLUMNS (kn FOR ORDINALITY, k int PATH '$')))",
                "1|1|1|10;1|1|2|20;2|2|1|30",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[{\"a\":1,\"k\":[3]}]', '$[*]' COLUMNS \
                 (NESTED PATH '$.k[*]' COLUMNS (k int PATH '$'), a int PATH '$.a'))",
                "1|3",
            ),
            (
                "SELECT count(*), count(k) FROM JSON_TABLE(jsonb '[1]', '$[*]' COLUMNS \
                 (a int PATH '$', NESTED '$.k[*]' COLUMNS (k int PATH '$')))",
                "1|0",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[1,2,3]', '$[*] ? (@ > $x)' PASSING 1 AS x \
                 COLUMNS (v int PATH '$'))",
                "2;3",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[1,2,3]', '$[*] ? (@ > $x)' PASSING 1 AS x, 'q' AS y \
                 COLUMNS (v int PATH '$', w text PATH '$y'))",
                "2|q;3|q",
            ),
            // The row pattern's error: no row, or ERROR ON ERROR's.
            (
                "SELECT count(*) FROM JSON_TABLE(jsonb '{\"a\":1}', 'strict $.b' COLUMNS (v int PATH '$'))",
                "0",
            ),
            (
                "SELECT count(*) FROM JSON_TABLE(jsonb '{\"a\":1}', 'strict $.b' \
                 COLUMNS (v int PATH '$') EMPTY ARRAY ON ERROR)",
                "0",
            ),
            // A column's error: NULL unless its own ON ERROR says, whatever the table's.
            (
                "SELECT count(*), count(v) FROM JSON_TABLE(jsonb '[{\"a\":\"x\"}]', '$[*]' \
                 COLUMNS (v int PATH '$.a') ERROR ON ERROR)",
                "1|0",
            ),
            (
                "SELECT count(*), count(v) FROM JSON_TABLE(jsonb '[{\"a\":\"x\"}]', '$[*]' \
                 COLUMNS (v int PATH 'strict $.b') ERROR ON ERROR)",
                "1|0",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[{\"a\":\"x\"}]', '$[*]' \
                 COLUMNS (v int PATH 'strict $.b' DEFAULT 7 ON ERROR))",
                "7",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[{\"a\":\"x\"}]', '$[*]' \
                 COLUMNS (v boolean EXISTS PATH 'strict $.b' TRUE ON ERROR))",
                "t",
            ),
            (
                "SELECT t.id, jt.* FROM t, JSON_TABLE(t.j, '$' COLUMNS (a text PATH '$.a', \
                 b int PATH '$.b')) jt ORDER BY t.id",
                "1|x|;2|y|;3|z|1;5|x|",
            ),
            (
                "SELECT t.id, jt.v FROM t LEFT JOIN JSON_TABLE(t.j, '$.b' COLUMNS (v int PATH '$')) jt \
                 ON true ORDER BY t.id",
                "1|;2|;3|1;4|;5|",
            ),
            (
                "SELECT count(*) FROM JSON_TABLE(jsonb '[1,2,3]', '$[*]' AS p COLUMNS (v int PATH '$'))",
                "3",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[{\"a\":[1,2]}]', '$[*]' COLUMNS (a int[] PATH '$.a'))",
                "{1,2}",
            ),
            (
                "SELECT a, b, c IS NULL FROM JSON_TABLE(jsonb '[{\"a\":\"x\"}]', '$[*]' COLUMNS \
                 (a text PATH '$.a' OMIT QUOTES, b text FORMAT JSON PATH '$.a' KEEP QUOTES, \
                 c jsonb PATH '$.a' OMIT QUOTES))",
                "x|\"x\"|t",
            ),
            ("SELECT * FROM JSON_TABLE('[{\"a\":1}]', '$[*]' COLUMNS (a int PATH '$.a'))", "1"),
            ("SELECT * FROM JSON_TABLE('[{\"a\":1}]'::json, '$[*]' COLUMNS (a int PATH '$.a'))", "1"),
            (
                "SELECT jt.* FROM JSON_TABLE(jsonb '[{\"a\":1,\"b\":2}]', '$[*]' \
                 COLUMNS (a int PATH '$.a', b int PATH '$.b')) AS jt(x)",
                "1|2",
            ),
            (
                "SELECT pg_typeof(a)::text, pg_typeof(n)::text, pg_typeof(e)::text FROM \
                 JSON_TABLE(jsonb '[{\"a\":1}]', '$[*]' COLUMNS (n FOR ORDINALITY, \
                 a numeric(5,1) PATH '$.a', e boolean EXISTS))",
                "numeric|integer|boolean",
            ),
            (
                "SELECT a FROM JSON_TABLE(jsonb '[{\"a\":1.26}]', '$[*]' COLUMNS (a numeric(5,1) PATH '$.a'))",
                "1.3",
            ),
            (
                "SELECT json_table.a FROM JSON_TABLE(jsonb '[{\"a\":1}]', '$[*]' COLUMNS (a int PATH '$.a'))",
                "1",
            ),
            (
                "SELECT d, v IS NULL FROM JSON_TABLE(jsonb '[{\"a\":\"2024-01-02\"}]', '$[*]' \
                 COLUMNS (d date PATH '$.a', v varchar(3) PATH '$.a'))",
                "2024-01-02|t",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[{\"a\":1}]', '$[*]' COLUMNS (\"A\" int PATH '$.a', \"b c\" text))",
                "1|",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '{\"a\":{\"b\":2}}', '$.a' COLUMNS (b int, x int PATH '$.b + 1'))",
                "2|3",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[{\"a\":1}]', '$[*]' COLUMNS (a int PATH '$.a')) WHERE a > 0",
                "1",
            ),
            (
                "SELECT jt.a, t.id FROM JSON_TABLE(jsonb '[{\"a\":1}]', '$[*]' COLUMNS (a int PATH '$.a')) jt \
                 JOIN t ON t.id = jt.a",
                "1|1",
            ),
            ("SELECT count(*) FROM JSON_TABLE(jsonb '[]', '$[*]' COLUMNS (a int PATH '$.a'))", "0"),
            ("SELECT count(*) FROM JSON_TABLE(NULL::jsonb, '$[*]' COLUMNS (a int PATH '$.a'))", "0"),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[{\"t\":\"2024-01-02 10:00:00+02\"}]', \
                 '$[*] ? (@.t.datetime() < \"2025-01-01\".datetime())' COLUMNS (t text PATH '$.t'))",
                "2024-01-02 10:00:00+02",
            ),
        ],
    );
    refused(
        &mut s,
        &[
            (
                "SELECT * FROM JSON_TABLE(jsonb '{\"a\":1}', 'strict $.b' COLUMNS (v int PATH '$') ERROR ON ERROR)",
                "2203A",
                "JSON object does not contain key \"b\"",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '{\"a\":1}', '$' COLUMNS (v int PATH '$') NULL ON ERROR)",
                "42601",
                "invalid ON ERROR behavior\nDETAIL:  Only EMPTY [ ARRAY ] or ERROR is allowed in the \
                 top-level ON ERROR clause.",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[{\"a\":\"x\"}]', '$[*]' COLUMNS (v int PATH '$.a' ERROR ON ERROR))",
                "22P02",
                "invalid input syntax for type integer: \"x\"",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[{\"a\":1}]', '$[*]' COLUMNS (a int PATH '$.a', a text PATH '$.a'))",
                "42712",
                "duplicate JSON_TABLE column or path name: a",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[{\"a\":1}]', '$[*]' AS a COLUMNS (a int PATH '$.a'))",
                "42712",
                "duplicate JSON_TABLE column or path name: a",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[{\"a\":1}]', '$[*]' COLUMNS (a int PATH '$.a', \
                 NESTED PATH '$.k' AS a COLUMNS (k int PATH '$')))",
                "42712",
                "duplicate JSON_TABLE column or path name: a",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[{\"a\":1}]', '$[*]' COLUMNS (n FOR ORDINALITY, m FOR ORDINALITY))",
                "42601",
                "only one FOR ORDINALITY column is allowed",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[1]', '$[*]' COLUMNS (a int PATH '$.a' DEFAULT 'x' ON EMPTY))",
                "22P02",
                "invalid input syntax for type integer: \"x\"",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[1]', '$x' COLUMNS (a int PATH '$'))",
                "42704",
                "could not find jsonpath variable \"x\"",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[{\"a\":\"x\"}]', '$[*]' COLUMNS (v int PATH '$.b' ERROR ON EMPTY))",
                "22035",
                "no SQL/JSON item found for specified path of column \"v\"",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[{\"a\":\"x\"}]', '$[*]' \
                 COLUMNS (v int EXISTS PATH 'strict $.b' ERROR ON ERROR))",
                "2203A",
                "JSON object does not contain key \"b\"",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[1]', '$[*]' COLUMNS (a int PATH '$' EMPTY ARRAY ON EMPTY))",
                "42601",
                "invalid ON EMPTY behavior for column \"a\"\nDETAIL:  Only ERROR, NULL, or DEFAULT \
                 expression is allowed in ON EMPTY for scalar columns.",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[1]', '$[*]' COLUMNS (a int PATH '$', b int PATH '$')) \
                 AS jt(x, y, z)",
                "42P10",
                "JSON_TABLE function has 2 columns available but 3 columns specified",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[[1,2]]', '$[*]' COLUMNS (a int PATH '$[*]' ERROR ON ERROR))",
                "22034",
                "JSON path expression for column \"a\" must return single scalar item",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[[1,2]]', '$[*]' COLUMNS (a jsonb PATH '$[*]' ERROR ON ERROR))",
                "22034",
                "JSON path expression for column \"a\" must return single item when no wrapper is \
                 requested\nHINT:  Use the WITH WRAPPER clause to wrap SQL/JSON items into an array.",
            ),
            (
                "SELECT * FROM JSON_TABLE(jsonb '[1]', '$[*]' COLUMNS (a int PATH 1))",
                "42601",
                "syntax error at or near \"1\"",
            ),
        ],
    );
}
