//! The functions of json and jsonb in a pipeline: the builders over each kind of value, the
//! functions of documents and of paths, their sets and aggregates, each answer PostgreSQL 19's.
#![cfg(feature = "standalone")]

mod weather;

use arrow::array::{Array, AsArray};
use warren_snail::catalog::Catalog;
use warren_snail::read::Snail;
use warren_snail::write::Rows;
use weather::{tmp, write};

/// A snail of one table, `s.t`, made empty from its DDL, then the statements run on it.
fn snail_of(name: &str, ddl: &str, statements: &[&str]) -> Snail {
    let path = tmp(&format!("json-{name}.snail"));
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
fn the_builders_write_each_kind_of_value_as_postgresql_does() {
    let mut s = one_row("builders");
    assert_eq!(
        ask(
            &mut s,
            "to_json('2024-02-29 12:34:56.789'::timestamp)::text, \
             to_jsonb('2024-02-29 12:34:56+00'::timestamptz)::text, \
             json_build_object('a', 1.50, 'b', 'x', 'c', NULL, 'd', true, 'e', '{1,NULL}'::int[])::text"
        )
        .unwrap(),
        some(&[
            "\"2024-02-29T12:34:56.789\"",
            "\"2024-02-29T12:34:56+00:00\"",
            "{\"a\" : 1.50, \"b\" : \"x\", \"c\" : null, \"d\" : true, \"e\" : [1,null]}",
        ])
    );
}

#[test]
fn the_functions_of_documents_take_their_defaults_and_their_nulls() {
    let mut s = one_row("documents");
    assert_eq!(
        ask(
            &mut s,
            "jsonb_set('{\"a\":1}', '{b}', '2')::text, jsonb_set('{\"a\":1}', '{b}', '2', false)::text, \
             jsonb_set_lax('{\"a\":1}', '{a}', NULL)::text, jsonb_set(NULL, '{b}', '2')::text"
        )
        .unwrap(),
        some(&["{\"a\": 1, \"b\": 2}", "{\"a\": 1}", "{\"a\": null}", ""])
    );
}

#[test]
fn a_path_is_run_with_its_variables_and_its_operators() {
    let mut s = one_row("paths");
    assert_eq!(
        ask(
            &mut s,
            "jsonb_path_query_array('{\"a\":[1,2,3]}', '$.a[*] ? (@ > $v)', '{\"v\":1}')::text, \
             jsonb_path_exists('[1]', 'strict $.a', '{}', true)::text, \
             ('{\"a\":1}'::jsonb @? '$.a ? (@ > 0)')::text, ('[1]'::jsonb @@ '$[0] == 1')::text"
        )
        .unwrap(),
        some(&["[2, 3]", "", "true", "true"])
    );
}

#[test]
fn the_aggregates_and_sets_of_json() {
    let mut s = one_row("aggregates");
    let (b, _) = s
        .ask(
            "WITH t AS (SELECT id, x, k FROM s.t) SELECT json_agg(x ORDER BY id)::text AS a, \
             jsonb_object_agg(k, x ORDER BY id)::text AS b FROM t",
            None,
        )
        .unwrap();
    let col = |c: usize| b.column(c).as_string::<i32>().value(0).to_string();
    assert_eq!(
        (col(0), col(1)),
        ("[1, null, 3]".into(), "{\"a\": 3, \"b\": null}".into())
    );
    let (b, _) = s
        .ask(
            "WITH t AS (SELECT id FROM s.t) SELECT id, (jsonb_each(CASE WHEN id = 1 THEN \
             '{\"a\": 1, \"b\": [2]}'::jsonb ELSE '{}'::jsonb END))::text AS e FROM t ORDER BY id",
            None,
        )
        .unwrap();
    // An empty object makes no row.
    let e = b.column(1).as_string::<i32>();
    assert_eq!(
        (0..e.len()).map(|r| e.value(r)).collect::<Vec<_>>(),
        ["(a,1)", "(b,[2])"]
    );
}

#[test]
fn like_regex_runs_on_postgresql_s_engine_under_its_flags() {
    let mut s = one_row("like-regex");
    assert_eq!(
        ask(
            &mut s,
            "jsonb_path_exists('\"a\\nb\"', '$ ? (@ like_regex \"a.b\")')::text, \
             jsonb_path_exists('\"a\\nb\"', '$ ? (@ like_regex \"a.b\" flag \"s\")')::text, \
             jsonb_path_query_array('[\"abc\", \"Abd\", 1, \"x\"]', \
             '$[*] ? (@ like_regex \"^a\" flag \"i\")')::text"
        )
        .unwrap(),
        some(&["false", "true", "[\"abc\", \"Abd\"]"])
    );
}

#[test]
fn is_json_tests_each_kind_of_value_and_a_check_over_it_holds_at_the_write() {
    let mut s = snail_of(
        "is-json",
        "CREATE SCHEMA s; CREATE TABLE s.t (id integer PRIMARY KEY, t text CHECK (t IS JSON), \
         u text CHECK (u IS NOT JSON ARRAY WITH UNIQUE KEYS));",
        &["INSERT INTO s.t VALUES (1, '{}', NULL)"],
    );
    // 18.6's answers: a string's text read whole, a json by its root and its keys, a jsonb by its
    // root, a bytea's bytes as UTF-8; NULL a NULL.
    assert_eq!(
        ask(
            &mut s,
            "('{}' IS JSON)::text, ('{}' IS NOT JSON)::text, ('a'::name IS JSON)::text, \
             ('a'::varchar IS JSON)::text, ('1'::char(3) IS JSON)::text, ('{}'::bytea IS JSON)::text, \
             ('\\x7b7d'::bytea IS JSON OBJECT)::text, ('1 '::char(3) IS JSON SCALAR)::text, \
             ('{}'::json IS JSON OBJECT)::text, ('[]'::jsonb IS JSON ARRAY)::text, \
             ('1'::jsonb IS JSON SCALAR)::text, ('1'::jsonb IS JSON ARRAY)::text, \
             ('[1]'::jsonb IS JSON SCALAR)::text, ('{\"a\":1}'::jsonb IS JSON WITH UNIQUE KEYS)::text"
        )
        .unwrap(),
        some(&[
            "true", "false", "false", "false", "true", "true", "true", "true", "true", "true",
            "true", "false", "false", "true"
        ])
    );
    assert_eq!(
        ask(
            &mut s,
            "('{\"a\":1,\"a\":2}'::json IS JSON WITH UNIQUE KEYS)::text, \
             ('{\"a\":1,\"a\":2}'::json IS JSON)::text, \
             ('{\"a\":1,\"\\u0061\":2}' IS JSON WITH UNIQUE KEYS)::text, \
             ('{\"a\":\"\\u0000\"}' IS JSON)::text, ('{\"a\":\"\\u0000\"}' IS JSON WITH UNIQUE KEYS)::text, \
             ('[{\"a\":1},{\"a\":2}]' IS JSON WITH UNIQUE KEYS)::text, \
             ('{\"a\":{\"b\":1},\"b\":{\"b\":2}}' IS JSON WITH UNIQUE KEYS)::text, \
             ('{\"a\":{\"b\":1,\"b\":2}}' IS JSON OBJECT WITH UNIQUE KEYS)::text, \
             (NULL IS JSON)::text, (NULL::text IS NOT JSON)::text, ('' IS JSON)::text, \
             ('  [1] ' IS JSON ARRAY)::text, ('true' IS JSON SCALAR)::text, ('nul' IS JSON)::text, \
             ('1x' IS JSON SCALAR)::text, ('\"x\"' IS JSON VALUE)::text, \
             ('{}'::text IS JSON WITHOUT UNIQUE KEYS)::text, ('{}' IS JSON WITH UNIQUE)::text, \
             ('[1,2' IS JSON ARRAY)::text, ('{\"a\" 1}' IS JSON OBJECT)::text, ('[1] x' IS JSON ARRAY)::text"
        )
        .unwrap(),
        some(&[
            "false", "true", "false", "true", "false", "true", "true", "false", "", "", "false",
            "true", "true", "false", "false", "true", "true", "true", "false", "false", "false"
        ])
    );
    for (e, why) in [
        ("1 IS JSON", "cannot use type integer in IS JSON predicate"),
        ("'a'::\"char\" IS JSON", "cannot use type \"char\" in IS JSON predicate"),
        ("ARRAY['a'] IS JSON", "cannot use type text[] in IS JSON predicate"),
        ("'\\xff'::bytea IS JSON", "invalid byte sequence for encoding \"UTF8\": 0xff"),
    ] {
        assert_eq!(ask(&mut s, e).unwrap_err().0, why, "{e}");
    }
    // Each CHECK named by its column; a row its test keeps out refused, a NULL taken.
    for (w, why) in [
        ("INSERT INTO s.t VALUES (2, 'x', NULL)", Some("new row for relation \"t\" violates check constraint \"t_t_check\"\nDETAIL:  Failing row contains (2, x, null).")),
        ("INSERT INTO s.t VALUES (3, NULL, '[1]')", Some("new row for relation \"t\" violates check constraint \"t_u_check\"\nDETAIL:  Failing row contains (3, null, [1]).")),
        ("INSERT INTO s.t VALUES (4, '[1,2]', '{\"a\":1,\"a\":2}')", None),
        ("INSERT INTO s.t VALUES (5, NULL, '[{\"a\":1,\"a\":2}]')", None),
        ("UPDATE s.t SET t = 'y' WHERE id = 1", Some("new row for relation \"t\" violates check constraint \"t_t_check\"\nDETAIL:  Failing row contains (1, y, null).")),
        ("UPDATE s.t SET t = '\"s\"' WHERE id = 1", None),
    ] {
        match (s.execute(w), why) {
            (Ok(_), None) => {}
            (Err(e), Some(why)) => assert_eq!(e.0, why, "{w}"),
            (r, _) => panic!("{w}: {:?}", r.map(|_| ())),
        }
    }
    let (b, _) = s.ask("SELECT id::text, t, u FROM s.t ORDER BY id", None).unwrap();
    let col = |c: usize| {
        let a = b.column(c).as_string::<i32>();
        (0..a.len()).map(|r| (!a.is_null(r)).then(|| a.value(r).to_string())).collect::<Vec<_>>()
    };
    assert_eq!(col(0), some(&["1", "4", "5"]));
    assert_eq!(col(1), some(&["\"s\"", "[1,2]", ""]));
    assert_eq!(col(2), some(&["", "{\"a\":1,\"a\":2}", "[{\"a\":1,\"a\":2}]"]));
}

#[test]
fn the_path_functions_answer_as_their_operators_written_variadic_or_by_name() {
    // As 18.6 answered (2026-12-14, `tmp/wrong39f/r643.probe`, `r643b.probe`).
    let mut s = one_row("path-functions");
    for (e, want) in [
        ("jsonb_extract_path('{\"a\":{\"b\":2}}', 'a', 'b')", "2"),
        ("jsonb_extract_path('{\"a\":{\"b\":2}}', 'a')", "{\"b\": 2}"),
        ("jsonb_extract_path('{\"a\":{\"b\":2}}', VARIADIC ARRAY['a'])", "{\"b\": 2}"),
        ("jsonb_extract_path('{\"a\":{\"b\":2}}', VARIADIC '{}')", "{\"a\": {\"b\": 2}}"),
        ("jsonb_extract_path('{\"a\":{\"b\":2}}', VARIADIC NULL::text[])", ""),
        (
            "jsonb_extract_path(from_json => '{\"a\":{\"b\":2}}', VARIADIC path_elems => ARRAY['a', 'b'])",
            "2",
        ),
        ("jsonb_extract_path('{\"a\":[1,2]}', 'a', '1')", "2"),
        ("jsonb_extract_path('{\"a\":[1,2]}', 'a', 'x')", ""),
        ("jsonb_extract_path('{\"a\":1}', 'a', NULL)", ""),
        ("jsonb_extract_path(NULL, 'a')", ""),
        ("pg_typeof(jsonb_extract_path('{\"a\":1}', 'a'))", "jsonb"),
        ("jsonb_extract_path_text('{\"a\":{\"b\":\"x\"}}', 'a', 'b')", "x"),
        ("jsonb_extract_path_text('{\"a\":{\"b\":2}}', VARIADIC ARRAY['a', 'b'])", "2"),
        ("pg_typeof(jsonb_extract_path_text('{\"a\":1}', 'a'))", "text"),
        ("json_extract_path('{\"a\":{\"b\": 2}}', 'a', 'b')", "2"),
        ("json_extract_path('{\"a\":{\"b\": 2}}', VARIADIC '{}')", "{\"a\":{\"b\": 2}}"),
        ("pg_typeof(json_extract_path('{\"a\":1}', 'a'))", "json"),
        ("json_extract_path_text('{\"a\":[1, \"q\"]}', 'a', '1')", "q"),
        ("jsonb_extract_path('[1,{\"a\":2}]', '-1', 'a')", "2"),
        ("jsonb_extract_path('{\"a\":1}', VARIADIC ARRAY['a', NULL])", ""),
        ("jsonb_extract_path('{\"a\":{\"b\":1}}', VARIADIC ARRAY[['a'], ['b']])", "1"),
        ("jsonb_extract_path('{\"a\":1}', 'a'::varchar)", "1"),
        ("jsonb_extract_path('{\"a\":1}', VARIADIC '{a}')", "1"),
        ("jsonb_extract_path('{\"a\":1}', '{a}')", ""),
        ("jsonb_extract_path_text('\"x\"', VARIADIC '{}')", "x"),
        ("jsonb_delete('{\"a\":1,\"b\":2,\"c\":3}', 'a', 'b')", "{\"c\": 3}"),
        ("jsonb_delete('{\"a\":1,\"b\":2}', 'a')", "{\"b\": 2}"),
        ("jsonb_delete('{\"a\":1,\"b\":2}', VARIADIC ARRAY['a'])", "{\"b\": 2}"),
        ("jsonb_delete('{\"a\":1,\"b\":2}', VARIADIC '{}')", "{\"a\": 1, \"b\": 2}"),
        ("jsonb_delete('{\"a\":1,\"b\":2}', VARIADIC NULL::text[])", ""),
        ("jsonb_delete('[1,2,3]', 1)", "[1, 3]"),
        ("jsonb_delete('[1,2,3]', -1)", "[1, 2]"),
        ("jsonb_delete('[1,2,3]', 'a')", "[1, 2, 3]"),
        ("jsonb_delete('[1,2]', 0::smallint)", "[2]"),
        (
            "jsonb_delete(from_json => '{\"a\":1,\"b\":2}', VARIADIC path_elems => ARRAY['b'])",
            "{\"a\": 1}",
        ),
        ("jsonb_delete('{\"a\":1,\"b\":2}'::jsonb, 'a', NULL)", "{\"b\": 2}"),
        ("jsonb_delete('{\"a\":1,\"b\":2}', NULL)", ""),
        ("jsonb_delete('{\"a\":1,\"b\":2}', NULL, NULL)", "{\"a\": 1, \"b\": 2}"),
        ("jsonb_delete('{\"a\":1,\"b\":2}', VARIADIC ARRAY['a', NULL])", "{\"b\": 2}"),
        ("jsonb_delete('{\"a\":1}', VARIADIC 'a')", "{}"),
    ] {
        assert_eq!(ask(&mut s, &format!("({e})::text")).unwrap(), some(&[want]), "{e}");
    }
    let hint = "\nHINT:  No function matches the given name and argument types. You might need to \
                add explicit type casts.";
    for (e, code, why) in [
        ("jsonb_extract_path('{\"a\":{\"b\":2}}')", "42883", "function jsonb_extract_path(unknown) does not exist"),
        (
            "jsonb_extract_path('{\"a\":1}'::json, 'a')",
            "42883",
            "function jsonb_extract_path(json, unknown) does not exist",
        ),
        ("jsonb_extract_path('{\"a\":1}', 1)", "42883", "function jsonb_extract_path(unknown, integer) does not exist"),
        (
            "jsonb_extract_path('{\"a\":1}', VARIADIC ARRAY[1])",
            "42883",
            "function jsonb_extract_path(unknown, integer[]) does not exist",
        ),
        ("jsonb_extract_path('{\"a\":1}', ARRAY['a'])", "42883", "function jsonb_extract_path(unknown, text[]) does not exist"),
        ("jsonb_delete('{\"a\":1}', 1::bigint)", "42883", "function jsonb_delete(unknown, bigint) does not exist"),
        ("jsonb_delete('{\"a\":1}', 'a', 1)", "42883", "function jsonb_delete(unknown, unknown, integer) does not exist"),
        ("json_extract_path('{\"a\":1}'::jsonb, 'a')", "42883", "function json_extract_path(jsonb, unknown) does not exist"),
        ("jsonb_delete('\"x\"', 'a')", "22023", "cannot delete from scalar"),
        ("jsonb_delete('{\"a\":1}', 1)", "22023", "cannot delete from object using integer index"),
        ("jsonb_delete('{\"a\":1}', VARIADIC ARRAY[['a'], ['b']])", "2202E", "wrong number of array subscripts"),
    ] {
        let err = ask(&mut s, &format!("({e})::text")).unwrap_err();
        let words = if code == "42883" { format!("{why}{hint}") } else { why.to_string() };
        assert_eq!((err.sqlstate(), err.to_string()), (Some(code), words), "{e}");
    }
    assert_eq!(
        ask(&mut s, "(SELECT q::text FROM jsonb_extract_path('{\"a\":3}', 'a') q)").unwrap(),
        some(&["3"])
    );
}
