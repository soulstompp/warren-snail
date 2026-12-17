//! The functions of text search in a pipeline: those of tsvector and tsquery, and those reading
//! the configuration a call names, each answer PostgreSQL 19's.
#![cfg(feature = "standalone")]

mod weather;

use arrow::array::{Array, AsArray};
use warren_snail::catalog::Catalog;
use warren_snail::read::Snail;
use warren_snail::write::Rows;
use weather::{ints64, tmp, write};

/// A snail of one table, `s.t`, made empty from its DDL, then the statements run on it.
fn snail_of(name: &str, ddl: &str, statements: &[&str]) -> Snail {
    let path = tmp(&format!("textsearch-{name}.snail"));
    let catalog = Catalog::parse(ddl).unwrap();
    let empty = Rows {
        columns: catalog.tables[0]
            .columns
            .iter()
            .map(|c| warren_snail::values::Values::new(c.ty))
            .collect(),
    };
    write(&path, &catalog, &[("s.t".into(), empty)]).unwrap();
    let mut snail = Snail::open_writing(&path).unwrap();
    for s in statements {
        snail.execute(s).unwrap();
    }
    snail
}

/// The answer to a select list over no table row, a value of text a column.
fn ask(snail: &mut Snail, select: &str) -> warren_snail::Result<Vec<Option<String>>> {
    let q = format!("WITH t AS (SELECT id FROM s.t WHERE id = 1) SELECT {select} FROM t");
    let (b, _) = snail.ask(&q, None)?;
    Ok((0..b.num_columns())
        .map(|c| {
            let a = b.column(c).as_string::<i32>();
            (!a.is_null(0)).then(|| a.value(0).to_string())
        })
        .collect())
}

fn one_row(name: &str) -> Snail {
    snail_of(
        name,
        "CREATE SCHEMA s; CREATE TABLE s.t (id integer PRIMARY KEY, x integer, k text);",
        &["INSERT INTO s.t VALUES (1, 1, 'a'), (2, NULL, 'b'), (3, 3, 'a')"],
    )
}

fn some(xs: &[&str]) -> Vec<Option<String>> {
    xs.iter()
        .map(|s| (!s.is_empty()).then(|| s.to_string()))
        .collect()
}

#[test]
fn a_text_is_searched_under_the_configuration_its_call_names() {
    let mut s = one_row("configured");
    assert_eq!(
        ask(
            &mut s,
            "to_tsvector('english', 'The Fat Rats')::text, \
             plainto_tsquery('english', 'fat rats')::text, \
             ts_rank('a:1 b:2'::tsvector, 'a'::tsquery)::text, \
             setweight('a:1 b:2'::tsvector, 'A')::text, length('a b c'::tsvector)::text"
        )
        .unwrap(),
        some(&[
            "'fat':2 'rat':3",
            "'fat' & 'rat'",
            "0.06079271",
            "'a':1A 'b':2A",
            "3"
        ])
    );
    // A call naming no configuration reads the file's, here the default.
    assert_eq!(
        ask(
            &mut s,
            "to_tsvector('fat cats')::text, get_current_ts_config()::text"
        )
        .unwrap(),
        some(&["'cats':2 'fat':1", "simple"])
    );
}

#[test]
fn the_sets_of_text_search_make_a_row_an_item() {
    let mut s = one_row("sets");
    for (set, want) in [
        ("unnest('a:1A b'::tsvector)", vec!["(a,{1},{A})", "(b,,)"]),
        (
            "ts_parse('default', 'foo 42')",
            vec!["(1,foo)", "(12,\" \")", "(22,42)"],
        ),
    ] {
        let (b, _) = s
            .ask(
                &format!(
                    "WITH t AS (SELECT id FROM s.t WHERE id = 1) SELECT ({set})::text AS x FROM t"
                ),
                None,
            )
            .unwrap();
        let a = b.column(0).as_string::<i32>();
        assert_eq!(
            (0..a.len()).map(|r| a.value(r)).collect::<Vec<_>>(),
            want,
            "{set}"
        );
    }
}

#[test]
fn a_tsvector_compared_with_a_literal_of_quoted_lexemes_answers_alike_in_a_pipeline() {
    // PostgreSQL 18.6's answers, the same on the question path and in a pipeline.
    let mut s = snail_of(
        "quoted",
        "CREATE SCHEMA s; CREATE TABLE s.t (id integer PRIMARY KEY, v tsvector, k text);",
        &[
            "INSERT INTO s.t (id, v, k) VALUES (1, 'a:1,3 b:2', 'it''s'), (2, NULL, 'it''''s'), \
             (3, '', 'x'), (4, 'a', 'x'), (5, 'a:1', 'x'), (6, 'b', 'x'), (7, 'ab', 'x'), \
             (8, 'a:1,2', 'x'), (9, 'a:2', 'x'), (10, 'a b', 'x'), (11, 'a:1A', 'x'), \
             (12, 'b a a:3 a:1 b:2,2', 'x'), (13, 'a:1 a:1A', 'x'), (14, 'a:20000', 'x'), \
             (15, 'ab b B é', 'x'), (16, '''it''''s'' \"x y\"', 'x')",
        ],
    );
    let lit = r#"'''"x'' ''it''''s'' ''y"'''"#;
    let below: &[i64] = &[3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 14];
    let above: &[i64] = &[1, 12, 15];
    let with = |more: &[i64], of: &[i64]| {
        let mut v = [more, of].concat();
        v.sort();
        v
    };
    let ids = |s: &mut Snail, q: &str| -> Vec<i64> {
        let (b, _) = s.ask(q, None).unwrap();
        ints64(b.column(0).as_ref()).into_iter().flatten().collect()
    };
    for (op, flipped, want) in [
        ("=", "=", vec![16]),
        ("<>", "<>", with(below, above)),
        ("<", ">", below.to_vec()),
        ("<=", ">=", with(below, &[16])),
        (">", "<", above.to_vec()),
        (">=", "<=", with(above, &[16])),
    ] {
        for cond in [format!("v {op} {lit}"), format!("{lit} {flipped} v")] {
            for q in [
                format!("SELECT id FROM s.t WHERE {cond} ORDER BY id"),
                format!(
                    "WITH t AS (SELECT id, v FROM s.t) SELECT id FROM t WHERE ({cond}) ORDER BY id"
                ),
            ] {
                assert_eq!(ids(&mut s, &q), want, "{q}");
            }
        }
    }
    // A text compared alike in a pipeline, two quotes in a row inside its literal.
    let rest: Vec<i64> = (3..=16).collect();
    for (cond, want) in [
        ("k = 'it''''s'", vec![2]),
        ("k > 'it''''s'", with(&[1], &rest)),
        ("'it''''s' >= k", vec![2]),
    ] {
        let q =
            format!("WITH t AS (SELECT id, k FROM s.t) SELECT id FROM t WHERE {cond} ORDER BY id");
        assert_eq!(ids(&mut s, &q), want, "{q}");
    }
}
