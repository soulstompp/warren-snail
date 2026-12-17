//! The record image: `*=` and `*<>` over whole records, each field compared by its own bytes where
//! `=` compares its class, as a plain question, a WHERE and a WITH step; two row constructors
//! compared a pair at a time; what PostgreSQL refuses, in its words; `*<`, `*<=`, `*>`, `*>=` and
//! `record_image_ops` ordering each field by its image, a field whose image is PostgreSQL's layout of
//! its type refused by name. Each expected answer is PostgreSQL's, read on 18.6 and 19 RC1
//! (`ledgers/ddlfix.md`, `p33/r2.sql`, `p33/r3.sql`).

mod weather;

use arrow::array::{Array, RecordBatch};
use warren_snail::catalog::Catalog;
use warren_snail::read::Snail;
use weather::{tmp, write};

fn made(name: &str, ddl: &str) -> std::path::PathBuf {
    let path = tmp(&format!("image-{name}.snail"));
    write(&path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
    path
}

fn empty(name: &str) -> Snail {
    Snail::open(&made(name, "CREATE SCHEMA s; CREATE TABLE s.e (id integer PRIMARY KEY);")).unwrap()
}

/// An answer's rows, each cell as arrow writes it, NULL as "NULL".
fn rows(s: &mut Snail, sql: &str) -> Vec<Vec<String>> {
    let (b, _): (RecordBatch, _) = s.ask(sql, None).unwrap_or_else(|e| panic!("{sql}: {e}"));
    (0..b.num_rows())
        .map(|r| {
            b.columns()
                .iter()
                .map(|a| match a.is_null(r) {
                    true => "NULL".to_string(),
                    false => arrow::util::display::array_value_to_string(a, r).unwrap(),
                })
                .collect()
        })
        .collect()
}

fn refused(s: &mut Snail, sql: &str) -> String {
    match s.ask(sql, None) {
        Ok(_) => panic!("{sql} was taken"),
        Err(e) => e.to_string(),
    }
}

/// `*=`, `*<>` and `=` over the records of a row constructor of each value, in a step.
fn asked(s: &mut Snail, a: &str, b: &str) -> [String; 3] {
    let sql = format!(
        "SELECT x *= y AS i, x *<> y AS n, x = y AS e FROM (SELECT ROW({a}) AS x, ROW({b}) AS y) q"
    );
    let r = rows(s, &sql);
    [r[0][0].clone(), r[0][1].clone(), r[0][2].clone()]
}

#[test]
fn equal_values_whose_bytes_differ_are_parted_and_only_those() {
    let mut s = empty("parted");
    for (a, b) in [
        ("1.0", "1.00"),
        ("'0'::numeric", "'0.0'::numeric"),
        ("'-0'::float8", "'0'::float8"),
        ("'NaN'::float8", "-('NaN'::float8)"),
        ("'NaN'::float8", "'Infinity'::float8 - 'Infinity'::float8"),
        ("'-0'::float4", "'0'::float4"),
        ("'NaN'::float4", "-('NaN'::float4)"),
        ("'a'::bpchar", "'a '::bpchar"),
        ("'1 day'::interval", "'24 hours'::interval"),
        ("'1 mon'::interval", "'30 days'::interval"),
        ("'{\"a\":1.0}'::jsonb", "'{\"a\":1}'::jsonb"),
        ("'[1.0, 2]'::jsonb", "'[1.00, 2]'::jsonb"),
        ("ARRAY[1.0]", "ARRAY[1.00]"),
        ("'{-0}'::float8[]", "'{0}'::float8[]"),
        ("numrange(1.0, 2)", "numrange(1.00, 2)"),
        ("'{[1.0,2)}'::nummultirange", "'{[1.00,2)}'::nummultirange"),
    ] {
        assert_eq!(asked(&mut s, a, b), ["false", "true", "true"], "{a}, {b}");
    }
    // Of one type by unlike modifiers.
    let image = |s: &mut Snail, a: &str, b: &str| {
        let sql = format!("SELECT x *= y AS i FROM (SELECT ROW({a}) AS x, ROW({b}) AS y) q");
        rows(s, &sql)[0][0].clone()
    };
    assert_eq!(image(&mut s, "'a'::char(3)", "'a'::char(5)"), "false");
    assert_eq!(image(&mut s, "1.50::numeric(5,2)", "1.5::numeric(5,1)"), "false");
    assert_eq!(image(&mut s, "1.50::numeric(5,2)", "15.0::numeric(5,1)"), "false");
    assert_eq!(image(&mut s, "1.50::numeric(5,2)", "1.50::numeric(6,2)"), "true");
    assert_eq!(image(&mut s, "B'1010'::bit(4)", "B'10100'::bit(5)"), "false");
}

#[test]
fn a_value_is_its_own_image_however_it_was_spelled() {
    let mut s = empty("spelled");
    for (a, b) in [
        ("'a'::char(3)", "'a  '::char(3)"),
        ("'1e2'::jsonb", "'100'::jsonb"),
        ("'{\"a\":1,\"b\":2}'::jsonb", "'{\"b\":2,\"a\":1}'::jsonb"),
        ("'[1,3)'::int4range", "'[1,2]'::int4range"),
        ("'2020-01-01 00:00+00'::timestamptz", "'2020-01-01 01:00+01'::timestamptz"),
        ("'10.0.0.0/8'::cidr", "'10/8'::cidr"),
        ("'a:1 b:2'::tsvector", "to_tsvector('simple', 'a b')"),
    ] {
        assert_eq!(asked(&mut s, a, b), ["true", "false", "true"], "{a}, {b}");
    }
    // A type with no equality has an image all the same, and `=` is refused.
    for (a, b, same) in [
        ("'$.a'::jsonpath", "'$.\"a\"'::jsonpath", "true"),
        ("'{\"a\":1}'::json", "'{\"a\":1}'::json", "true"),
        ("'{\"a\":1}'::json", "'{\"a\": 1}'::json", "false"),
        ("'(1,2)'::point", "'(1.0,2.0)'::point", "true"),
        ("'(0,0)'::point", "'(0,-0)'::point", "false"),
        ("'((0,0),(1,1))'::path", "'[(0,0),(1,1)]'::path", "false"),
        ("'((0,0),(1,1))'::box", "'((1,1),(0,0))'::box", "true"),
    ] {
        let sql = format!("SELECT x *= y AS i FROM (SELECT ROW({a}) AS x, ROW({b}) AS y) q");
        assert_eq!(rows(&mut s, &sql), [[same]], "{a}, {b}");
    }
}

#[test]
fn values_both_their_bytes_and_their_class_part_are_parted() {
    let mut s = empty("unequal");
    for (a, b) in [
        ("'a'::text", "'b'::text"),
        ("'12:00+01'::timetz", "'11:00+00'::timetz"),
        ("'b & a'::tsquery", "'a & b'::tsquery"),
        ("'{1,2}'::int[]", "'[0:1]={1,2}'::int[]"),
        ("'{1,2}'::int[]", "'{{1,2}}'::int[]"),
        ("'[1,2)'::int4range", "'[1,2]'::int4range"),
        ("'(1,2)'::numrange", "'[1,2]'::numrange"),
        ("'{1,NULL}'::int[]", "'{1,2}'::int[]"),
        ("'{}'::int[]", "'{NULL}'::int[]"),
        ("'empty'::int4range", "'[1,2)'::int4range"),
    ] {
        let [i, n, _] = asked(&mut s, a, b);
        assert_eq!([i, n], ["false", "true"], "{a}, {b}");
    }
}

#[test]
fn a_record_inside_a_record_carries_its_row_type() {
    let mut s = empty("nested");
    let image = |s: &mut Snail, a: &str, b: &str| {
        let sql = format!("SELECT x *= y AS i FROM (SELECT {a} AS x, {b} AS y) q");
        rows(s, &sql)[0][0].clone()
    };
    assert_eq!(image(&mut s, "ROW(ROW(1))", "ROW(ROW(1))"), "true");
    assert_eq!(image(&mut s, "ROW(ROW(1.0))", "ROW(ROW(1.00))"), "false");
    assert_eq!(image(&mut s, "ROW(ROW(1))", "ROW(ROW(1, 2))"), "false");
    // At the top, the same values of one type by unlike modifiers are the same record; inside, two
    // row types.
    assert_eq!(image(&mut s, "ROW('a'::varchar(3))", "ROW('a'::varchar(5))"), "true");
    assert_eq!(
        image(&mut s, "ROW(ROW('a'::varchar(3)))", "ROW(ROW('a'::varchar(5)))"),
        "false"
    );
    assert_eq!(image(&mut s, "ROW()", "ROW()"), "true");
}

#[test]
fn two_nulls_are_one_image_and_a_null_record_is_null() {
    let mut s = empty("nulls");
    let image = |s: &mut Snail, a: &str, b: &str| {
        let sql = format!("SELECT x *= y AS i, x *<> y AS n FROM (SELECT {a} AS x, {b} AS y) q");
        rows(s, &sql)[0].clone()
    };
    assert_eq!(image(&mut s, "ROW(NULL)", "ROW(NULL)"), ["true", "false"]);
    assert_eq!(image(&mut s, "ROW(NULL)", "ROW('x')"), ["false", "true"]);
    assert_eq!(image(&mut s, "ROW(NULL, 1)", "ROW(NULL, 1)"), ["true", "false"]);
    assert_eq!(image(&mut s, "ROW('x', 1)", "ROW(NULL, 1)"), ["false", "true"]);
    assert_eq!(rows(&mut s, "SELECT NULL *= NULL AS x"), [["NULL"]]);
    assert_eq!(rows(&mut s, "SELECT ROW(1) *= NULL AS x"), [["NULL"]]);
    assert_eq!(rows(&mut s, "SELECT NULL *<> ROW(1) AS x"), [["NULL"]]);
}

#[test]
fn two_row_constructors_are_compared_a_pair_at_a_time() {
    let mut s = empty("pairs");
    assert_eq!(
        refused(&mut s, "SELECT ROW(1.0) *= ROW(1.00) AS x"),
        weather::hinted("operator does not exist: numeric *= numeric")
    );
    assert_eq!(
        refused(&mut s, "SELECT ROW(1.0) *<> ROW(1.00) AS x"),
        weather::hinted("operator does not exist: numeric *<> numeric")
    );
    assert_eq!(
        refused(&mut s, "SELECT ROW(1, 2) *= ROW(1) AS x"),
        "unequal number of entries in row expressions"
    );
    assert_eq!(
        refused(&mut s, "SELECT ROW() *= ROW() AS x"),
        "cannot compare rows of zero length"
    );
    for (sql, want) in [
        ("SELECT ROW(ROW(1.0)) *= ROW(ROW(1.00)) AS x", "false"),
        ("SELECT ROW(ROW(1.0), ROW(2)) *= ROW(ROW(1.00), ROW(2)) AS x", "false"),
        ("SELECT ROW(ROW(1.0), ROW(2)) *<> ROW(ROW(1.00), ROW(2)) AS x", "true"),
        ("SELECT ROW(ROW(1), ROW(2)) *= ROW(ROW(1), ROW(2)) AS x", "true"),
        ("SELECT ROW(ROW(1), ROW(2)) *<> ROW(ROW(1), ROW(2)) AS x", "false"),
        // Their pairs joined by AND and OR, a NULL among them.
        ("SELECT ROW(ROW(1), NULL) *= ROW(ROW(1), ROW(2)) AS x", "NULL"),
        ("SELECT ROW(ROW(1), NULL) *<> ROW(ROW(1), ROW(2)) AS x", "NULL"),
        ("SELECT ROW(ROW(2), NULL) *= ROW(ROW(1), ROW(2)) AS x", "false"),
        ("SELECT ROW(ROW(2), NULL) *<> ROW(ROW(1), ROW(2)) AS x", "true"),
    ] {
        assert_eq!(rows(&mut s, sql), [[want]], "{sql}");
    }
    // A pair that answers stops the walk before a later pair's refusal.
    assert_eq!(
        rows(
            &mut s,
            "SELECT ROW(ROW(2), ROW(1)) *= ROW(ROW(1), ROW(1::bigint)) AS x"
        ),
        [["false"]]
    );
    assert_eq!(
        refused(
            &mut s,
            "SELECT ROW(ROW(1), ROW(1)) *= ROW(ROW(1), ROW(1::bigint)) AS x"
        ),
        "cannot compare dissimilar column types integer and bigint at record column 1"
    );
}

#[test]
fn what_postgresql_refuses_is_refused_in_its_words() {
    let mut s = empty("words");
    for (sql, why) in [
        ("SELECT 1 *= 1 AS x", "operator does not exist: integer *= integer"),
        ("SELECT 2*=3 AS x", "operator does not exist: integer *= integer"),
        ("SELECT 1 *= NULL AS x", "operator does not exist: integer *= unknown"),
        ("SELECT NULL *= 1 AS x", "operator does not exist: unknown *= integer"),
        ("SELECT 1 *= 'a' AS x", "operator does not exist: integer *= unknown"),
        ("SELECT ROW(1) *= 1 AS x", "operator does not exist: record *= integer"),
        ("SELECT 1 *<> ROW(1) AS x", "operator does not exist: integer *<> record"),
        ("SELECT 'a'::text *= 'a'::text AS x", "operator does not exist: text *= text"),
        ("SELECT ARRAY[1] *= ARRAY[1] AS x", "operator does not exist: integer[] *= integer[]"),
        ("SELECT 'a' *= 'a' AS x", "input of anonymous composite types is not implemented"),
        ("SELECT ROW(1) *= '(1)' AS x", "input of anonymous composite types is not implemented"),
        ("SELECT '(1)' *= ROW(1) AS x", "input of anonymous composite types is not implemented"),
    ] {
        assert_eq!(refused(&mut s, sql), weather::hinted(why), "{sql}");
    }
    let two = |a: &str, b: &str| format!("SELECT x *= y AS i FROM (SELECT {a} AS x, {b} AS y) q");
    for (a, b, why) in [
        ("ROW(1)", "ROW(1::bigint)", "cannot compare dissimilar column types integer and bigint at record column 1"),
        ("ROW('a'::varchar(3))", "ROW('a'::text)", "cannot compare dissimilar column types character varying and text at record column 1"),
        ("ROW(B'101'::bit(3))", "ROW(B'101'::bit varying)", "cannot compare dissimilar column types bit and bit varying at record column 1"),
        ("ROW('x')", "ROW(1)", "cannot compare dissimilar column types unknown and integer at record column 1"),
        ("ROW(NULL)", "ROW(1)", "cannot compare dissimilar column types unknown and integer at record column 1"),
        ("ROW(1, 1)", "ROW(1, 1::bigint)", "cannot compare dissimilar column types integer and bigint at record column 2"),
        ("ROW(1)", "ROW(1, 2)", "cannot compare record types with different numbers of columns"),
        ("ROW(1, 2)", "ROW(1)", "cannot compare record types with different numbers of columns"),
    ] {
        assert_eq!(refused(&mut s, &two(a, b)), why, "{a}, {b}");
    }
    // A pair that differs ahead of them answers.
    assert_eq!(rows(&mut s, &two("ROW(1, 1)", "ROW(2)")), [["false"]]);
    assert_eq!(rows(&mut s, &two("ROW(2, 1)", "ROW(1, 1::bigint)")), [["false"]]);
}

#[test]
fn the_operator_is_one_word_as_postgresql_s_lexer_reads_it() {
    let mut s = empty("lexed");
    let on = "(SELECT ROW(1.0) AS a, ROW(1.00) AS b) q";
    assert_eq!(rows(&mut s, &format!("SELECT a*=b AS x FROM {on}")), [["false"]]);
    assert_eq!(rows(&mut s, &format!("SELECT a*<>b AS x FROM {on}")), [["true"]]);
    // Apart, or with a comment between them, it is `*` and a comparison.
    for form in ["a * = b", "a * <> b", "a */**/= b"] {
        let e = refused(&mut s, &format!("SELECT {form} AS x FROM {on}"));
        assert!(e.contains("sql parser error"), "{form}: {e}");
    }
    // Run on into more of an operator's characters, it is another operator, which no type has; and
    // before one operand, a prefix operator no type has (as 18.6 answered each, 2026-12-07).
    for (form, why) in [
        ("a *!= b", "operator does not exist: record *!= record"),
        ("a *== b", "operator does not exist: record *== record"),
        ("*= 1", "operator does not exist: *= integer"),
        ("*<> a", "operator does not exist: *<> record"),
    ] {
        let e = refused(&mut s, &format!("SELECT {form} AS x FROM {on}"));
        assert_eq!(e, weather::hinted(why), "{form}");
    }
    // It binds as any other operator, ahead of a comparison.
    assert_eq!(
        rows(&mut s, &format!("SELECT true = a *= a AS x FROM {on}")),
        [["true"]]
    );
    assert_eq!(
        rows(&mut s, &format!("SELECT a *= a = true AS x FROM {on}")),
        [["true"]]
    );
}

#[test]
fn every_run_of_operator_characters_is_read_as_postgresql_s_lexer_reads_it() {
    let mut s = empty("runs");
    // A trailing `+` or `-` is let go where the run holds none of `~!@#%^&|`?` (as 18.6 answered
    // each, 2026-12-07).
    for (sql, want) in [
        ("SELECT 2>=-3 AS x", "true"),
        ("SELECT 2<>-3 AS x", "true"),
        ("SELECT 2 <<- 3 AS x", "1073741824"),
        ("SELECT 2 >>+ 3 AS x", "0"),
        ("SELECT 2*-3 AS x", "-6"),
        ("SELECT 2 /+ 3 AS x", "0"),
        ("SELECT '{\"a\":1}'::jsonb->>-1 AS x", "NULL"),
        ("SELECT int4range(1,3) -|-int4range(3,5) AS x", "true"),
        ("SELECT 2 +/**/3 AS x", "5"),
    ] {
        assert_eq!(rows(&mut s, sql), [[want]], "{sql}");
    }
    // Where it holds one, the run is one operator, which no type has here.
    for (sql, why) in [
        ("SELECT 2 *~ 3 AS x", "operator does not exist: integer *~ integer"),
        ("SELECT 2 ^- 3 AS x", "operator does not exist: integer ^- integer"),
        ("SELECT ARRAY[1,2]@>-1 AS x", "operator does not exist: integer[] @>- integer"),
        ("SELECT 'a'||-1 AS x", "operator does not exist: unknown ||- integer"),
        // `@-` is one operator before any character, infix and prefix.
        ("SELECT 1 @- 2 AS x", "operator does not exist: integer @- integer"),
        ("SELECT 1 @-2 AS x", "operator does not exist: integer @- integer"),
        ("SELECT @-5 AS x", "operator does not exist: @- integer"),
        ("SELECT 2 + @-5 AS x", "operator does not exist: @- integer"),
        ("SELECT 2 +@-5 AS x", "operator does not exist: integer +@- integer"),
        ("SELECT -@-5 AS x", "operator does not exist: -@- integer"),
        // An operator only other types hold, on numbers; a bit string written as one.
        ("SELECT 2 ?- 3 AS x", "operator does not exist: integer ?- integer"),
        ("SELECT 2 <-> 3 AS x", "operator does not exist: integer <-> integer"),
        ("SELECT 2.5 <-> 3 AS x", "operator does not exist: numeric <-> integer"),
        ("SELECT 2 <=> 3 AS x", "operator does not exist: integer <=> integer"),
        ("SELECT 2 >>= 3 AS x", "operator does not exist: integer >>= integer"),
        ("SELECT B'101' #~ B'1' AS x", "operator does not exist: bit #~ bit"),
    ] {
        assert_eq!(refused(&mut s, sql), weather::hinted(why), "{sql}");
    }
    // `@-@` stays the length of a segment, and `<->` the distance of two points (a float8, as
    // arrow writes it).
    for (sql, want) in [
        ("SELECT @-@ lseg '[(0,0),(3,4)]' AS x", "5.0"),
        ("SELECT point '(1,1)' <-> point '(1,3)' AS x", "2.0"),
    ] {
        assert_eq!(rows(&mut s, sql), [[want]], "{sql}");
    }
}

#[test]
fn the_order_of_the_image_is_refused_by_name() {
    // A record holding a numeric: 18.6 orders it by the numeric's in-memory layout.
    let mut s = empty("order");
    for op in ["*<", "*<=", "*>", "*>="] {
        for sql in [
            format!("SELECT x {op} y AS z FROM (SELECT ROW(1.0) AS x, ROW(1.0) AS y) q"),
            format!("SELECT 1 AS z FROM (SELECT ROW(1.0) AS x, ROW(2.0) AS y) q WHERE x {op} y"),
            format!("WITH q AS (SELECT ROW(1.0) AS x, ROW(1.0) AS y) SELECT x {op} y AS z FROM q"),
        ] {
            assert_eq!(
                refused(&mut s, &sql),
                format!(
                    "the operator {op} is not read over a record holding a field of type numeric: \
                     it orders the field by PostgreSQL's in-memory layout of the type, which the \
                     snail does not keep"
                ),
                "{sql}"
            );
        }
    }
    let e = Catalog::parse(
        "CREATE SCHEMA s; CREATE TYPE s.c AS (n numeric);\nCREATE TABLE s.t (id integer PRIMARY KEY, a s.c);\n\
         CREATE INDEX i ON s.t (a record_image_ops);",
    )
    .err()
    .unwrap()
    .to_string();
    assert!(e.contains("record_image_ops is not read"), "{e}");
    assert!(e.contains("in-memory layout"), "{e}");
}

#[test]
fn before_any_some_and_all_over_an_array_it_is_asked_of_each_element() {
    let mut s = empty("quantified");
    let on = "(SELECT ROW(1.0) AS a, ROW(1.00) AS b) q";
    for (form, want) in [
        ("a *= ANY(ARRAY[b])", "false"),
        ("a *= ANY(ARRAY[b, a])", "true"),
        ("a *= SOME(ARRAY[a])", "true"),
        ("a *= ALL(ARRAY[b, a])", "false"),
        ("a *= ALL(ARRAY[a, a])", "true"),
        ("a *<> ANY(ARRAY[a, b])", "true"),
        ("a *<> ANY(ARRAY[a])", "false"),
        ("a *<> ALL(ARRAY[b])", "true"),
        ("a *<> ALL(ARRAY[a, b])", "false"),
        ("a *= ANY(ARRAY[b, NULL])", "NULL"),
        ("a *= ANY(ARRAY[a, NULL])", "true"),
        ("a *= ALL(ARRAY[a, NULL])", "NULL"),
        ("a *= ALL(ARRAY[b, NULL])", "false"),
        ("a *= ANY(NULL)", "NULL"),
        ("NULL *= ANY(ARRAY[a])", "NULL"),
        ("a *= ANY('{}')", "false"),
        ("a *= ALL('{}')", "true"),
    ] {
        assert_eq!(rows(&mut s, &format!("SELECT {form} AS x FROM {on}")), [[want]], "{form}");
    }
    for (sql, why) in [
        ("SELECT 1 *= ANY(ARRAY[1]) AS x", "operator does not exist: integer *= integer"),
        ("SELECT ROW(1) *= ANY(ARRAY[1]) AS x", "operator does not exist: record *= integer"),
        ("SELECT ROW(1) *= ANY(ROW(1)) AS x", "op ANY/ALL (array) requires array on right side"),
        ("SELECT ROW(1) *= ALL(1) AS x", "op ANY/ALL (array) requires array on right side"),
    ] {
        assert_eq!(refused(&mut s, sql), weather::hinted(why), "{sql}");
    }
    // 18.6 (`p33/r5.sql`): each element ordered by its image.
    assert_eq!(
        rows(
            &mut s,
            "SELECT ROW(1) *< ANY(ARRAY[ROW(1)]) AS x, ROW(1) *<= ANY(ARRAY[ROW(1)]) AS y, \
             ROW(1) *< ALL(ARRAY[ROW(2), ROW(-1)]) AS z"
        ),
        [["false", "true", "true"]]
    );
    assert!(refused(&mut s, "SELECT ROW(1) *= ANY(SELECT ROW(1)) AS x").contains("found: *="));
}

#[test]
fn a_row_constructor_compares_pair_by_pair_and_records_by_bytes_stay_unread() {
    let mut s = empty("otherwise");
    // By `=` and `<>`, in a list of rows, and by order, their pairs' comparisons, BETWEEN its two,
    // as 18.6 answers them.
    for (sql, want) in [
        ("SELECT ROW(1, NULL) = ROW(1, NULL) AS x", "NULL"),
        ("SELECT (1, 2) <> (1, 3) AS x", "true"),
        ("SELECT (1, 2) IN ((1, 2)) AS x", "true"),
        ("SELECT ROW(1) < ROW(2) AS x", "true"),
        ("SELECT ROW(1, NULL) < ROW(2, 1) AS x", "true"),
        ("SELECT ROW(1, NULL) < ROW(1, 1) AS x", "NULL"),
        ("SELECT ROW(1) BETWEEN ROW(0) AND ROW(2) AS x", "true"),
        ("SELECT ROW(3) BETWEEN SYMMETRIC ROW(4) AND ROW(2) AS x", "true"),
    ] {
        assert_eq!(rows(&mut s, sql), [[want]], "{sql}");
    }
    // Two records ordered by their fields' images (18.6: true).
    let sql = "SELECT x *< y AS z FROM (SELECT ROW(1) AS x, ROW(2) AS y) q";
    assert_eq!(rows(&mut s, sql), [["true"]], "{sql}");
    assert_eq!(rows(&mut s, "SELECT ROW(1, 2.50)::text AS x"), [["(1,2.50)"]]);
    assert_eq!(rows(&mut s, "SELECT (ROW(1, 2)).f2 AS x"), [["2"]]);
    assert_eq!(rows(&mut s, "SELECT (1, 'a')::text AS x"), [["(1,a)"]]);
}

#[test]
fn a_string_holding_the_operator_asks_nothing_of_it() {
    let catalog = Catalog::parse("CREATE SCHEMA s; CREATE TABLE s.t (id bigint PRIMARY KEY, n text);").unwrap();
    let path = tmp("image-string.snail");
    let n = 8192i64;
    write(
        &path,
        &catalog,
        &[(
            "s.t".into(),
            warren_snail::write::Rows {
                columns: vec![
                    warren_snail::values::Values::Int((0..n).map(Some).collect()),
                    warren_snail::values::Values::Text((0..n).map(|_| Some("a*=b".into())).collect()),
                ],
            },
        )],
    )
    .unwrap();
    let mut s = Snail::open(&path).unwrap();
    let pages = |s: &mut Snail, sql: &str| {
        let (b, round) = s.ask(sql, None).unwrap_or_else(|e| panic!("{sql}: {e}"));
        assert_eq!(b.num_rows(), 1, "{sql}");
        round.column_pages_predicted
    };
    let along = pages(&mut s, "SELECT id FROM s.t WHERE id = 7 AND n = 'a*=b'");
    let whole = pages(
        &mut s,
        "WITH q AS MATERIALIZED (SELECT id, n FROM s.t) SELECT id FROM q WHERE id = 7 AND n = 'a*=b'",
    );
    assert!(along < whole, "{along} pages against {whole}");
}

#[cfg(feature = "standalone")]
mod written {
    use super::*;

    const DDL: &str = "CREATE SCHEMA s; CREATE TYPE s.c AS (n numeric);\n\
        CREATE TYPE s.g AS (f double precision, r real, i interval, h char(3), j jsonb);\n\
        CREATE TABLE s.t (id integer PRIMARY KEY, a s.c, b s.c, g s.g, h s.g);";

    fn snail(name: &str) -> Snail {
        let mut w = Snail::open_writing(&made(name, DDL)).unwrap();
        w.execute(
            "INSERT INTO s.t VALUES \
             (1, ROW(1.0)::s.c, ROW(1.00)::s.c, \
              ROW('-0'::float8, '-0'::float4, '1 day', 'a', '{\"a\":1.0}')::s.g, \
              ROW('0'::float8, '0'::float4, '24 hours', 'a  ', '{\"a\":1}')::s.g), \
             (2, ROW(1.0)::s.c, ROW(1.0)::s.c, \
              ROW('1'::float8, '1'::float4, '1 day', 'a', '1')::s.g, \
              ROW('1'::float8, '1'::float4, '1 day', 'a', '1')::s.g), \
             (3, NULL, ROW(1.0)::s.c, NULL, NULL), \
             (4, ROW(NULL)::s.c, ROW(NULL)::s.c, NULL, NULL)",
        )
        .unwrap();
        w
    }

    #[test]
    fn two_columns_of_one_composite_as_a_plain_question_a_where_and_a_step() {
        let mut s = snail("places");
        let all = [
            ["1", "false", "true"],
            ["2", "true", "false"],
            ["3", "NULL", "NULL"],
            ["4", "true", "false"],
        ];
        assert_eq!(
            rows(&mut s, "SELECT id, a *= b AS i, a *<> b AS n FROM s.t ORDER BY id"),
            all
        );
        assert_eq!(
            rows(
                &mut s,
                "WITH q AS (SELECT id, a, b FROM s.t) SELECT id, a *= b AS i, a *<> b AS n FROM q ORDER BY id"
            ),
            all
        );
        assert_eq!(
            rows(&mut s, "SELECT id FROM s.t WHERE a *= b ORDER BY id"),
            [["2"], ["4"]]
        );
        assert_eq!(rows(&mut s, "SELECT id FROM s.t WHERE a *<> b ORDER BY id"), [["1"]]);
        assert_eq!(
            rows(&mut s, "SELECT id FROM s.t WHERE NOT a *= b AND id < 3 ORDER BY id"),
            [["1"]]
        );
        assert_eq!(
            rows(
                &mut s,
                "WITH q AS (SELECT id FROM s.t WHERE a *<> b) SELECT id FROM q ORDER BY id"
            ),
            [["1"]]
        );
        assert_eq!(
            rows(&mut s, "WITH q AS (SELECT id, a, b FROM s.t WHERE id = 1) SELECT id, a = b AS e FROM q"),
            [["1", "true"]]
        );
        // The fields' own bytes, back from the file.
        assert_eq!(
            rows(&mut s, "WITH q AS (SELECT g, h FROM s.t WHERE id = 1) SELECT g *= h AS i, g = h AS e FROM q"),
            [["false", "true"]]
        );
        assert_eq!(
            rows(&mut s, "WITH q AS (SELECT g, h FROM s.t WHERE id = 2) SELECT g *= h AS i, g = h AS e FROM q"),
            [["true", "true"]]
        );
        // Beside a row constructor, the fields' types must agree.
        assert_eq!(
            rows(&mut s, "SELECT a *= ROW(1.0) AS i, ROW(1.0) *= b AS j FROM s.t WHERE id = 1"),
            [["true", "false"]]
        );
        assert_eq!(
            refused(&mut s, "SELECT a *= ROW(1) AS i FROM s.t WHERE id = 1"),
            "cannot compare dissimilar column types numeric and integer at record column 1"
        );
        // A row constructor standing alone, in a question of one table.
        assert_eq!(
            rows(&mut s, "SELECT (a, b)::text AS x FROM s.t WHERE id = 1"),
            [["(\"(1.0)\",\"(1.00)\")"]]
        );
        // Over two tables' columns.
        assert_eq!(
            rows(
                &mut s,
                "SELECT x.id, y.id AS o FROM s.t x JOIN s.t y ON x.a *<> y.b ORDER BY 1, 2"
            ),
            [
                ["1", "1"],
                ["1", "4"],
                ["2", "1"],
                ["2", "4"],
                ["4", "1"],
                ["4", "2"],
                ["4", "3"]
            ]
        );
    }

    #[test]
    fn a_literal_or_a_scalar_beside_a_column_is_refused_before_any_row() {
        let mut s = Snail::open(&made("before", DDL)).unwrap();
        assert_eq!(
            refused(&mut s, "SELECT id *= id AS x FROM s.t"),
            weather::hinted("operator does not exist: integer *= integer")
        );
        assert_eq!(
            refused(&mut s, "SELECT id FROM s.t WHERE id *= 1"),
            weather::hinted("operator does not exist: integer *= integer")
        );
        assert_eq!(
            refused(&mut s, "SELECT a *= 1 AS x FROM s.t"),
            weather::hinted("operator does not exist: s.c *= integer")
        );
        assert_eq!(
            refused(&mut s, "SELECT a *= '(1)' AS x FROM s.t"),
            "input of anonymous composite types is not implemented"
        );
        assert_eq!(
            refused(&mut s, "WITH q AS (SELECT id FROM s.t) SELECT id *= id AS x FROM q"),
            weather::hinted("operator does not exist: integer *= integer")
        );
    }

    #[test]
    fn the_writes_find_their_rows_by_the_image() {
        let mut w = snail("writes");
        w.execute("DELETE FROM s.t WHERE a *<> b").unwrap();
        assert_eq!(rows(&mut w, "SELECT id FROM s.t ORDER BY id"), [["2"], ["3"], ["4"]]);
        w.execute("UPDATE s.t SET id = 20 WHERE a *= b AND id = 2").unwrap();
        assert_eq!(rows(&mut w, "SELECT id FROM s.t ORDER BY id"), [["3"], ["4"], ["20"]]);
        let e = w.execute("DELETE FROM s.t WHERE a *< b").err().unwrap().to_string();
        assert!(e.contains("the operator *< is not read"), "{e}");
    }

    #[test]
    fn an_update_to_an_equal_value_of_other_bytes_writes_those_bytes() {
        let mut w = snail("equal");
        w.execute("UPDATE s.t SET a = b WHERE id = 1").unwrap();
        assert_eq!(
            rows(
                &mut w,
                "WITH q AS (SELECT id, a, b FROM s.t) SELECT a::text AS x, a *= b AS i FROM q WHERE id = 1"
            ),
            [["(1.00)", "true"]]
        );
        w.execute("UPDATE s.t SET g = h WHERE id = 1").unwrap();
        assert_eq!(
            rows(&mut w, "SELECT g *= h AS i FROM s.t WHERE id = 1"),
            [["true"]]
        );
    }

    #[test]
    fn two_snails_read_the_operator_across() {
        let (a, b) = (
            made("across-a", "CREATE SCHEMA s; CREATE TYPE s.c AS (n numeric);\nCREATE TABLE s.a (id integer PRIMARY KEY, v s.c);"),
            made("across-b", "CREATE SCHEMA r; CREATE TYPE r.c AS (n numeric);\nCREATE TABLE r.b (id integer PRIMARY KEY, v r.c);"),
        );
        Snail::open_writing(&a)
            .unwrap()
            .execute("INSERT INTO s.a VALUES (1, ROW(1.0)::s.c), (2, ROW(2.0)::s.c)")
            .unwrap();
        Snail::open_writing(&b)
            .unwrap()
            .execute("INSERT INTO r.b VALUES (1, ROW(1.00)::r.c), (2, ROW(2.0)::r.c)")
            .unwrap();
        let mut s = warren_snail::read::Snails::open(&[a.as_path(), b.as_path()]).unwrap();
        let (r, _) = s
            .ask("SELECT x.id FROM s.a x JOIN r.b y ON x.id = y.id WHERE x.v *= y.v")
            .unwrap();
        assert_eq!(r.num_rows(), 1);
        let (r, _) = s.ask("SELECT x.id FROM s.a x WHERE x.v *<> ROW(1.0)").unwrap();
        assert_eq!(r.num_rows(), 1);
        let (r, _) = s
            .ask("WITH q AS (SELECT id, v FROM r.b) SELECT id FROM q WHERE v *= ROW(2.0)")
            .unwrap();
        assert_eq!(r.num_rows(), 1);
    }

    #[test]
    fn a_check_and_a_view_read_the_operator() {
        let ddl = "CREATE SCHEMA s; CREATE TYPE s.c AS (n numeric);\n\
            CREATE TABLE s.t (id integer PRIMARY KEY, a s.c, b s.c, CONSTRAINT alike CHECK (a *= b));\n\
            CREATE VIEW s.v AS SELECT id, a *= b AS i FROM s.t;";
        let mut w = Snail::open_writing(&made("check", ddl)).unwrap();
        w.execute("INSERT INTO s.t VALUES (1, ROW(1.0)::s.c, ROW(1.0)::s.c)").unwrap();
        let e = w
            .execute("INSERT INTO s.t VALUES (2, ROW(1.0)::s.c, ROW(1.00)::s.c)")
            .err()
            .unwrap()
            .to_string();
        assert!(e.contains("violates check constraint \"alike\""), "{e}");
        assert_eq!(rows(&mut w, "SELECT id, i FROM s.v"), [["1", "true"]]);
    }
}

#[cfg(all(feature = "standalone", feature = "collations"))]
#[test]
fn text_under_a_collation_is_its_bytes() {
    let ddl = "CREATE SCHEMA s; CREATE COLLATION s.ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);\n\
        CREATE TYPE s.c AS (v text COLLATE s.ci);\n\
        CREATE TABLE s.t (id integer PRIMARY KEY, a s.c, b s.c);";
    let mut w = Snail::open_writing(&made("collated", ddl)).unwrap();
    w.execute("INSERT INTO s.t VALUES (1, ROW('a')::s.c, ROW('A')::s.c), (2, ROW('a')::s.c, ROW('a')::s.c)")
        .unwrap();
    assert_eq!(
        rows(&mut w, "SELECT id, a *= b AS i FROM s.t ORDER BY id"),
        [["1", "false"], ["2", "true"]]
    );
}

#[test]
fn records_are_ordered_by_each_field_s_image_as_18_6_orders_them() {
    let mut s = empty("ordered");
    // Each list in 18.6's order under `ORDER BY v USING *<` (`p33/r2.sql`, `r10.sql`).
    let lists: [(&str, &[&str]); 34] = [
        ("int2", &["0", "5", "-300", "-1"]),
        ("int4", &["0", "5", "256", "-300", "-1"]),
        ("int8", &["5", "4294967296", "-300", "-1"]),
        ("bool", &["false", "true"]),
        ("float4", &["0", "1", "2.5", "'NaN'", "-1", "'-Infinity'"]),
        ("float8", &["0", "1", "2.5", "'NaN'", "-1", "'-Infinity'"]),
        ("date", &["'2000-01-01'", "'2024-05-01'", "'infinity'", "'1999-12-31'"]),
        ("timestamp", &["'2000-01-01'", "'2024-05-01'", "'1999-12-31 23:00'"]),
        (
            "uuid",
            &[
                "'00000000-0000-0000-0000-0000000000ff'",
                "'01000000-0000-0000-0000-000000000000'",
                "'ff000000-0000-0000-0000-000000000000'",
            ],
        ),
        (
            "interval",
            &["'1 mon'", "'1 day'", "'256 microseconds'", "'-1 hour'", "'1 hour'", "'1 microsecond'"],
        ),
        ("name", &["'B'", "'ab'", "'abc'", "'b'", "'é'"]),
        ("macaddr", &["'00:00:2b:01:02:04'", "'08:00:2b:01:02:03'"]),
        ("text", &["''", "'B'", "'ab'", "'abc'", "'b'", "'é'"]),
        ("varchar", &["'ab'", "'abc'", "'b'"]),
        ("bytea", &["'\\x'", "'\\x01'", "'\\x01ff'", "'\\x80'"]),
        ("char(3)", &["'a'", "'a b'", "'ab'", "'abc'"]),
        ("time", &["'09:00'", "'10:00'"]),
        ("money", &["5", "-1"]),
        ("int4", &["1", "NULL"]),
        ("oid", &["5", "4000000000"]),
        ("\"char\"", &["''", "'a'", "'z'", "'\\177'", "'\\200'", "'\\351'"]),
        ("regclass", &["'pg_type'", "'pg_proc'", "'pg_class'"]),
        ("xid", &["'5'", "'256'", "'4000000000'"]),
        ("cid", &["'5'", "'4000000000'"]),
        ("xid8", &["'5'", "'9223372036854775808'", "'18446744073709551615'"]),
        ("pg_lsn", &["'0/5'", "'80000000/0'", "'FFFFFFFF/0'"]),
        ("tid", &["'(0,1)'", "'(0,300)'", "'(256,1)'", "'(1,2)'", "'(65536,0)'"]),
        ("point", &["'(0,0)'", "'(-0,0)'", "'(0.5,0)'", "'(1,2)'", "'(1,1)'", "'(-1,0)'"]),
        ("box", &["'(2,1),(0,0)'", "'(1,1),(0,0)'", "'(1,1),(-1,0)'"]),
        ("lseg", &["'[(0,0),(1,1)]'", "'[(1,1),(0,0)]'"]),
        ("line", &["'{1,0,3}'", "'{1,2,3}'", "'{-1,2,3}'"]),
        ("circle", &["'<(0,1),2>'", "'<(1,1),2>'", "'<(1,1),0.5>'"]),
        ("aclitem", &["'=r'", "'=r*'", "'=w'"]),
        (
            "timetz",
            &[
                "'00:00:00.000256+00'",
                "'10:00+00'",
                "'10:00-02'",
                "'10:00+02'",
                "'09:00+00'",
                "'00:00:00.000001+00'",
            ],
        ),
    ];
    for (ty, list) in lists {
        for (i, a) in list.iter().enumerate() {
            for b in &list[i + 1..] {
                let sql = format!(
                    "SELECT x *< y AS l, x *<= y AS le, x *> y AS g, x *>= y AS ge, y *< x AS r \
                     FROM (SELECT ROW(CAST({a} AS {ty})) AS x, ROW(CAST({b} AS {ty})) AS y) q"
                );
                assert_eq!(rows(&mut s, &sql), [["true", "true", "false", "false", "false"]], "{sql}");
            }
        }
    }
    // 18.6 (`p33/r12.sql`): `*<=`, `*>`, `*>=` over equal records, a NULL field past a value, a
    // NULL record NULL.
    assert_eq!(
        rows(
            &mut s,
            "SELECT x *<= y AS a, x *> y AS b, x *>= y AS c, z *> x AS d, n *> x AS e, r *< x AS f \
             FROM (SELECT ROW(1) AS x, ROW(1) AS y, ROW(2) AS z, ROW(NULL::int) AS n, \
             NULL::record AS r) q"
        ),
        [["true", "false", "true", "true", "true", "NULL"]]
    );
    // A field's type twice in one record, its first difference deciding; the second never asked.
    assert_eq!(
        rows(
            &mut s,
            "SELECT a *< b AS a, c *< d AS b, e *< d AS c, f *< g AS d FROM (SELECT \
             ROW(-1, 'a'::text) AS a, ROW(5, 'a'::text) AS b, ROW(1, 'ab'::text) AS c, \
             ROW(1, 'abc'::text) AS d, ROW(1, 'b'::text) AS e, ROW(1, NULL::text) AS f, \
             ROW(1, 'a'::text) AS g) q"
        ),
        [["false", "true", "false", "false"]]
    );
    assert_eq!(
        refused(&mut s, "SELECT x *< y AS x FROM (SELECT ROW(1) AS x, ROW(1::int8) AS y) q"),
        "cannot compare dissimilar column types integer and bigint at record column 1"
    );
    // Two row constructors compared a pair at a time, as 18.6 compares them.
    assert!(refused(&mut s, "SELECT ROW(1) *< ROW(1::int8) AS x").starts_with("operator does not exist: integer *< bigint"));
    // A field ordered by PostgreSQL's layout of its type, refused by name.
    // 18.6 answers each (`p33/r9.sql`).
    for (ty, v) in [
        ("numeric", "1.0"),
        ("int[]", "'{1}'"),
        ("jsonb", "'1'"),
        ("int4range", "'[1,2)'"),
        ("path", "'[(1,1),(0,0)]'"),
        ("polygon", "'((1,1),(0,0),(1,0))'"),
        ("tsvector", "'a'"),
        ("bit", "'1'"),
        ("cidr", "'1.2.3.0/24'"),
        ("inet", "'1.2.3.4'"),
    ] {
        let sql = format!(
            "SELECT x *< y AS z FROM (SELECT ROW(CAST({v} AS {ty})) AS x, ROW(CAST({v} AS {ty})) AS y) q"
        );
        let e = refused(&mut s, &sql);
        assert!(e.contains("is not read over a record holding a field of type"), "{sql}: {e}");
        assert!(e.contains("in-memory layout"), "{sql}: {e}");
    }
}

#[test]
fn record_image_ops_keys_a_partition_and_an_index_as_18_6_keys_them() {
    let ddl = "CREATE SCHEMA s;\n\
         CREATE TABLE s.x (a int, b text) PARTITION BY RANGE ((x) record_image_ops);\n\
         CREATE TABLE s.x1 PARTITION OF s.x FOR VALUES FROM ('(0,a)') TO ('(5,a)');\n\
         CREATE TABLE s.x2 PARTITION OF s.x FOR VALUES FROM ('(5,a)') TO (MAXVALUE);\n\
         CREATE TABLE s.l (a int, b text) PARTITION BY LIST ((l) record_image_ops);\n\
         CREATE TABLE s.u (a int, b text);\n\
         CREATE INDEX u1 ON s.u ((u) record_image_ops);\n\
         CREATE UNIQUE INDEX u2 ON s.u ((u) record_image_ops);";
    // 18.6 (`p33/r7.sql`): each table's rows checked against its bound as ATTACH checks them, -1
    // past 5 in its image, so within FROM ('(5,a)') TO (MAXVALUE).
    #[cfg(feature = "standalone")]
    {
        let attached = "CREATE SCHEMA s;\n\
             CREATE TABLE s.x (a int, b text) PARTITION BY RANGE ((x) record_image_ops);\n\
             CREATE TABLE s.x1 (a int, b text);\n\
             CREATE TABLE s.x2 (a int, b text);\n\
             CREATE TABLE s.x3 (a int, b text);";
        let path = tmp("image-keyed.snail");
        let catalog = Catalog::parse(attached).unwrap_or_else(|e| panic!("{e}"));
        warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
        let mut w = Snail::open_writing(&path).unwrap();
        for sql in [
            "INSERT INTO s.x1 VALUES (0,'a'),(1,'a'),(4,'zz')",
            "ALTER TABLE s.x ATTACH PARTITION s.x1 FOR VALUES FROM ('(0,a)') TO ('(5,a)')",
            "INSERT INTO s.x2 VALUES (-1,'a'),(5,'a'),(-7,'a')",
            "ALTER TABLE s.x ATTACH PARTITION s.x2 FOR VALUES FROM ('(5,a)') TO (MAXVALUE)",
            "INSERT INTO s.x3 VALUES (-1,'a')",
        ] {
            w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        let e = w
            .execute("ALTER TABLE s.x ATTACH PARTITION s.x3 FOR VALUES FROM ('(-1000,a)') TO ('(-900,a)')")
            .err()
            .unwrap()
            .to_string();
        assert!(e.starts_with("partition \"x3\" would overlap partition \"x2\""), "{e}");
        w.execute("ALTER TABLE s.x DETACH PARTITION s.x2").unwrap();
        let e = w
            .execute("ALTER TABLE s.x ATTACH PARTITION s.x3 FOR VALUES FROM ('(5,a)') TO ('(6,a)')")
            .err()
            .unwrap()
            .to_string();
        assert_eq!(e, "partition constraint of relation \"x3\" is violated by some row");
    }
    let path = tmp("image-indexed.snail");
    let catalog = Catalog::parse(ddl).unwrap_or_else(|e| panic!("{e}"));
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    let mut s = Snail::open(&path).unwrap();
    assert_eq!(
        rows(
            &mut s,
            "SELECT pg_get_partkeydef('s.x'::regclass), pg_get_indexdef('s.u1'::regclass), \
             pg_get_indexdef('s.u2'::regclass)"
        ),
        [[
            "RANGE ((x.*) record_image_ops)",
            "CREATE INDEX u1 ON s.u USING btree ((u.*) record_image_ops)",
            "CREATE UNIQUE INDEX u2 ON s.u USING btree ((u.*) record_image_ops)",
        ]]
    );
    #[cfg(feature = "standalone")]
    {
        drop(s);
        let mut s = Snail::open_writing(&path).unwrap();
        s.execute("INSERT INTO s.u VALUES (1,'a')").unwrap();
        let e = s.execute("INSERT INTO s.u VALUES (1,'a')").err().unwrap().to_string();
        assert!(e.starts_with("duplicate key value violates unique constraint \"u2\""), "{e}");
    }
    let refusals = [
        (
            "CREATE TABLE s.x3 PARTITION OF s.x FOR VALUES FROM ('(1,a)') TO ('(2,a)');",
            "partition \"x3\" would overlap partition \"x1\"",
        ),
        (
            "CREATE TABLE s.x4 PARTITION OF s.x FOR VALUES FROM ('(-1,a)') TO ('(-2,a)');",
            "empty range bound specified for partition \"x4\"",
        ),
        (
            "CREATE TABLE s.h (a int, b text) PARTITION BY HASH ((h) record_image_ops);",
            "operator class \"record_image_ops\" does not exist for access method \"hash\"",
        ),
        (
            "CREATE TABLE s.k (a int, b text) PARTITION BY RANGE (a record_image_ops);",
            "operator class \"record_image_ops\" does not accept data type integer",
        ),
        (
            "CREATE TABLE s.y (a numeric, b text) PARTITION BY RANGE ((y) record_image_ops);",
            "in-memory layout",
        ),
        ("CREATE TABLE s.n (a numeric, b text);\nCREATE INDEX n1 ON s.n ((n) record_image_ops);", "in-memory layout"),
    ];
    for (more, words) in refusals {
        let e = Catalog::parse(&format!("{ddl}\n{more}")).err().unwrap_or_else(|| panic!("{more} was taken")).to_string();
        assert!(e.contains(words), "{more}: {e}");
    }
}

#[test]
fn an_enum_s_field_is_ordered_by_its_label_s_oid_as_18_6_orders_it() {
    // 18.6 (`p33/r10.sql`): 'c' added before 'b' sorts first and is imaged after 'a', its OID the
    // later; in a DDL handed to `write` and in a session alike.
    let both = [
        "CREATE SCHEMA s; CREATE TYPE s.e AS ENUM ('b', 'a');\n\
         ALTER TYPE s.e ADD VALUE 'c' BEFORE 'b';\nALTER TYPE s.e ADD VALUE 'd';",
        "CREATE SCHEMA s; CREATE TYPE s.e AS ENUM ('b', 'a');",
    ];
    for (k, ddl) in both.iter().enumerate() {
        // The session's ALTER TYPEs write.
        if k == 1 && cfg!(not(feature = "standalone")) {
            continue;
        }
        let path = tmp(&format!("image-enum-{k}.snail"));
        write(&path, &Catalog::parse(ddl).unwrap(), &[]).unwrap();
        let mut s = match k {
            0 => Snail::open(&path).unwrap(),
            _ => Snail::open_writing(&path).unwrap(),
        };
        if k == 1 {
            s.execute("ALTER TYPE s.e ADD VALUE 'c' BEFORE 'b'").unwrap();
            s.execute("ALTER TYPE s.e ADD VALUE 'd'").unwrap();
        }
        let list = ["b", "a", "c", "d"];
        for (i, a) in list.iter().enumerate() {
            for b in &list[i + 1..] {
                let sql = format!(
                    "SELECT x *< y AS l, x *>= y AS ge, y *< x AS r \
                     FROM (SELECT ROW(CAST('{a}' AS s.e)) AS x, ROW(CAST('{b}' AS s.e)) AS y) q"
                );
                assert_eq!(rows(&mut s, &sql), [["true", "false", "false"]], "{k}: {sql}");
            }
        }
        assert_eq!(
            rows(&mut s, "SELECT string_agg(enumlabel, ' ' ORDER BY oid) AS x FROM pg_enum"),
            [["b a c d"]],
            "{k}"
        );
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_unique_key_under_record_image_ops_parts_values_whose_images_part_as_18_6_does() {
    let ddl = "CREATE SCHEMA s; \
               CREATE TABLE s.r (id int, a real, b double precision, c interval); \
               CREATE TYPE s.t3 AS (a real, b double precision, c interval); \
               CREATE TABLE s.g (id int, p point); \
               CREATE TYPE s.tg AS (p point);";
    let path = tmp("image-unique.snail");
    let catalog = Catalog::parse(ddl).unwrap_or_else(|e| panic!("{e}"));
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    let mut s = Snail::open_writing(&path).unwrap();
    let refusal = |s: &mut Snail, sql: &str| s.execute(sql).err().unwrap_or_else(|| panic!("{sql}")).to_string();
    s.execute("CREATE UNIQUE INDEX rj ON s.r ((ROW(a, b, c)::s.t3) record_image_ops)").unwrap();
    s.execute(
        "INSERT INTO s.r VALUES (1, 0.0, 0.0, '1 day'), (2, '-0.0', 0.0, '1 day'), \
         (3, 0.0, '-0.0', '1 day'), (4, 0.0, 0.0, '24 hours')",
    )
    .unwrap();
    assert_eq!(
        refusal(&mut s, "INSERT INTO s.r VALUES (5, 'NaN', 'NaN', '1 day'), (6, 'NaN', 'NaN', '1 day')"),
        "duplicate key value violates unique constraint \"rj\"\nDETAIL:  Key ((ROW(a, b, c)::s.t3))=((NaN,NaN,\"1 day\")) already exists."
    );
    s.execute("INSERT INTO s.r VALUES (7, 'NaN', '-NaN'::float8, '1 day')").unwrap();
    assert_eq!(
        refusal(&mut s, "INSERT INTO s.r VALUES (8, 0.0, 0.0, '1 day')"),
        "duplicate key value violates unique constraint \"rj\"\nDETAIL:  Key ((ROW(a, b, c)::s.t3))=((0,0,\"1 day\")) already exists."
    );
    for sql in [
        "INSERT INTO s.r VALUES (9, 0.0, 0.0, '24 hours') ON CONFLICT DO NOTHING",
        "INSERT INTO s.r VALUES (9, 0.0, 0.0, '1 day 00:00:00') ON CONFLICT DO NOTHING",
    ] {
        assert_eq!(s.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).rows, 0, "{sql}");
    }
    assert_eq!(
        s.execute("INSERT INTO s.r VALUES (10, 0.0, 0.0, '1 mon') ON CONFLICT DO NOTHING").unwrap().rows,
        1
    );
    assert_eq!(
        refusal(&mut s, "INSERT INTO s.r VALUES (11, '-0.0', 0.0, '1 day')"),
        "duplicate key value violates unique constraint \"rj\"\nDETAIL:  Key ((ROW(a, b, c)::s.t3))=((-0,0,\"1 day\")) already exists."
    );
    assert_eq!(
        refusal(&mut s, "UPDATE s.r SET c = '24 hours' WHERE id = 1"),
        "duplicate key value violates unique constraint \"rj\"\nDETAIL:  Key ((ROW(a, b, c)::s.t3))=((0,0,24:00:00)) already exists."
    );
    assert_eq!(
        rows(&mut s, "SELECT string_agg(id::text, ',' ORDER BY id) FROM s.r"),
        [["1,2,3,4,7,10"]]
    );
    s.execute("DROP INDEX s.rj").unwrap();
    s.execute("INSERT INTO s.r VALUES (12, '-0.0', 0.0, '1 day')").unwrap();
    assert_eq!(
        refusal(&mut s, "CREATE UNIQUE INDEX rk ON s.r ((ROW(a, b, c)::s.t3) record_image_ops)"),
        "could not create unique index \"rk\"\nDETAIL:  Key ((ROW(a, b, c)::s.t3))=((-0,0,\"1 day\")) is duplicated."
    );
}

#[test]
#[cfg(feature = "standalone")]
fn a_unique_key_under_record_image_ops_over_a_geometric_or_an_aclitem_field_parts_by_images_as_18_6_does() {
    let ddl = "CREATE SCHEMA s; \
               CREATE TABLE s.g (id int, p point, b box); \
               CREATE TYPE s.tg AS (p point, b box); \
               CREATE TABLE s.k (id int, a aclitem); \
               CREATE TYPE s.tk AS (a aclitem); \
               CREATE TABLE s.g2 (id int, p point); \
               CREATE TYPE s.tg2 AS (p point);";
    let path = tmp("image-unique-geometric.snail");
    let catalog = Catalog::parse(ddl).unwrap_or_else(|e| panic!("{e}"));
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    let mut s = Snail::open_writing(&path).unwrap();
    let refusal = |s: &mut Snail, sql: &str| s.execute(sql).err().unwrap_or_else(|| panic!("{sql}")).to_string();
    s.execute("CREATE UNIQUE INDEX gk ON s.g ((ROW(p, b)::s.tg) record_image_ops)").unwrap();
    s.execute(
        "INSERT INTO s.g VALUES (1, '(0,0)', '(1,1),(0,0)'), (2, '(-0,0)', '(1,1),(0,0)'), \
         (3, '(0,0)', '(1,1),(-0,0)')",
    )
    .unwrap();
    let gk = "duplicate key value violates unique constraint \"gk\"\nDETAIL:  Key ((ROW(p, b)::s.tg))=";
    for (sql, key) in [
        ("INSERT INTO s.g VALUES (4, '(0,0)', '(1,1),(0,0)')", r#"(("(0,0)","(1,1),(0,0)"))"#),
        (
            "INSERT INTO s.g VALUES (5, '(NaN,1)', '(1,1),(0,0)'), (6, '(NaN,1)', '(1,1),(0,0)')",
            r#"(("(NaN,1)","(1,1),(0,0)"))"#,
        ),
        (
            "INSERT INTO s.g VALUES (7, '(1,2)', '(1,1),(0,0)'), (8, '(1.0,2.0)', '(0,0),(1,1)')",
            r#"(("(1,2)","(1,1),(0,0)"))"#,
        ),
    ] {
        assert_eq!(refusal(&mut s, sql), format!("{gk}{key} already exists."), "{sql}");
    }
    let sql = "INSERT INTO s.g VALUES (9, '(0,0)', '(1,1),(0,0)') ON CONFLICT DO NOTHING";
    assert_eq!(s.execute(sql).unwrap().rows, 0, "{sql}");
    let sql = "INSERT INTO s.g VALUES (9, '(5,5)', '(1,1),(0,0)') ON CONFLICT DO NOTHING";
    assert_eq!(s.execute(sql).unwrap().rows, 1, "{sql}");
    // ON CONFLICT naming the expression index waits on R321.
    assert_eq!(
        refusal(&mut s, "UPDATE s.g SET p = '(0,0)' WHERE id = 2"),
        format!(r#"{gk}(("(0,0)","(1,1),(0,0)")) already exists."#)
    );
    assert_eq!(
        rows(&mut s, "SELECT string_agg(id || ' ' || p || ' ' || b, ', ' ORDER BY id) FROM s.g"),
        [["1 (0,0) (1,1),(0,0), 2 (-0,0) (1,1),(0,0), 3 (0,0) (1,1),(-0,0), 9 (5,5) (1,1),(0,0)"]]
    );
    s.execute("CREATE UNIQUE INDEX gk2 ON s.g ((ROW(p, b)::s.tg) record_image_ops) WHERE id > 1000")
        .unwrap();
    s.execute("CREATE UNIQUE INDEX kk ON s.k ((ROW(a)::s.tk) record_image_ops)").unwrap();
    // pg_monitor's and pg_signal_backend's OIDs; 18.6 prints their names (W171).
    s.execute(
        "INSERT INTO s.k VALUES (1, makeaclitem(3373, 4200, 'SELECT', false)), \
         (2, makeaclitem(0, 4200, 'SELECT', false)), (3, makeaclitem(3373, 4200, 'UPDATE', false))",
    )
    .unwrap();
    assert!(
        refusal(&mut s, "INSERT INTO s.k VALUES (4, makeaclitem(3373, 4200, 'SELECT', false))")
            .starts_with("duplicate key value violates unique constraint \"kk\"\nDETAIL:  Key ((ROW(a)::s.tk))=")
    );
    let sql = "INSERT INTO s.k VALUES (5, makeaclitem(3373, 4200, 'SELECT', false)) ON CONFLICT DO NOTHING";
    assert_eq!(s.execute(sql).unwrap().rows, 0, "{sql}");
    assert_eq!(rows(&mut s, "SELECT string_agg(id::text, ',' ORDER BY id) FROM s.k"), [["1,2,3"]]);
    s.execute("INSERT INTO s.g2 VALUES (1, '(1,1)'), (2, '(1,1)')").unwrap();
    assert_eq!(
        refusal(&mut s, "CREATE UNIQUE INDEX g2k ON s.g2 ((ROW(p)::s.tg2) record_image_ops)"),
        "could not create unique index \"g2k\"\nDETAIL:  Key ((ROW(p)::s.tg2))=((\"(1,1)\")) is duplicated."
    );
}

#[test]
fn an_empty_array_cast_to_records_holds_none() {
    // 18.6's answers on 28818 (2026-12-16), W500.
    let mut s = empty("empty-records");
    assert_eq!(
        rows(
            &mut s,
            "SELECT ROW(1) *= ANY(ARRAY[]::record[]) AS a, ROW(1) = ANY(ARRAY[]::record[]) AS b, \
             ROW(1) *<> ALL(ARRAY[]::record[]) AS c, ROW(1) <> ALL(ARRAY[]::record[]) AS d, \
             ROW(1) *< ANY(ARRAY[]::record[]) AS e"
        ),
        [["false", "false", "true", "true", "false"]]
    );
    assert_eq!(
        rows(&mut s, "SELECT cardinality(ARRAY[]::record[]) AS n, (ARRAY[]::record[]) IS NULL AS z"),
        [["0", "false"]]
    );
}

#[test]
fn a_record_beside_a_value_of_another_type_is_refused_before_any_row() {
    // 18.6's answers on 28818 (2026-12-16), W502: refused whether the array holds elements or none,
    // and where no row is read.
    let mut s = empty("record-beside");
    for (sql, why) in [
        ("SELECT ROW(1) = ANY(ARRAY[]::int[]) AS x", "record = integer"),
        ("SELECT ROW(1) = ANY(ARRAY[1]) AS x", "record = integer"),
        ("SELECT ROW(1) <> ANY(ARRAY[1]) AS x", "record <> integer"),
        ("SELECT ROW(1) <> ALL(ARRAY[]::int[]) AS x", "record <> integer"),
        ("SELECT ROW(1) < ANY(ARRAY[1]) AS x", "record < integer"),
        ("SELECT ROW(1) < ALL(ARRAY[]::int[]) AS x", "record < integer"),
        ("SELECT ROW(1) = ALL(ARRAY[]::int[]) AS x", "record = integer"),
        ("SELECT ROW(1) <= ANY(ARRAY[]::int[]) AS x", "record <= integer"),
        ("SELECT ROW(1) >= ALL(ARRAY[1, 2]) AS x", "record >= integer"),
        ("SELECT ROW(1) *= ANY(ARRAY[]::int[]) AS x", "record *= integer"),
        ("SELECT ROW(1) *= ANY(ARRAY[1]) AS x", "record *= integer"),
        ("SELECT ROW(1) *<> ALL(ARRAY[1]) AS x", "record *<> integer"),
        ("SELECT ROW(1) *<= ALL(ARRAY[]::int[]) AS x", "record *<= integer"),
        ("SELECT ROW(1) = ANY(ARRAY[]::text[]) AS x", "record = text"),
        ("SELECT ROW(1) = ANY(ARRAY[NULL]) AS x", "record = text"),
        ("SELECT ROW(1) = ANY('{}'::int[]) AS x", "record = integer"),
        ("SELECT ROW(1) = ANY(NULL::int[]) AS x", "record = integer"),
        ("SELECT ROW(1) = ANY(ARRAY[NULL::int]) AS x", "record = integer"),
        ("SELECT ROW(1) = ANY(ARRAY[ARRAY[1]]) AS x", "record = integer"),
        ("SELECT ROW(1) = ANY(ARRAY[1.5]) AS x", "record = numeric"),
        ("SELECT ROW(1) = ANY(ARRAY[now()]) AS x", "record = timestamp with time zone"),
        ("SELECT ROW(1) = ANY(ARRAY['{\"a\":1}'::jsonb]) AS x", "record = jsonb"),
        ("SELECT ROW(1, 2) = ANY(ARRAY[1]) AS x", "record = integer"),
        ("SELECT (1, 2) = ANY(ARRAY[]::int[]) AS x", "record = integer"),
        ("SELECT 1 = ANY(ARRAY[ROW(1)]) AS x", "integer = record"),
        ("SELECT 1 <> ANY(ARRAY[ROW(1)]) AS x", "integer <> record"),
        ("SELECT 1::bigint <> ALL(ARRAY[ROW(1)]) AS x", "bigint <> record"),
        ("SELECT ROW(1) = 1 AS x", "record = integer"),
        ("SELECT ROW(1) <> 1 AS x", "record <> integer"),
        ("SELECT ROW(1) < 1 AS x", "record < integer"),
        ("SELECT ROW(1) > 1, ROW(1) >= 1 AS x", "record > integer"),
        ("SELECT ROW(1) = 1::bigint AS x", "record = bigint"),
        ("SELECT ROW(1) = NULL::int AS x", "record = integer"),
        ("SELECT ROW(1) = ARRAY[1] AS x", "record = integer[]"),
        ("SELECT ROW(1) = ARRAY[ROW(1)] AS x", "record = record[]"),
        ("SELECT 1 = ROW(1) AS x", "integer = record"),
        ("SELECT 'a'::text = ROW(1) AS x", "text = record"),
        ("SELECT ROW(1) IS DISTINCT FROM 1 AS x", "record = integer"),
        ("SELECT ROW(1) IS NOT DISTINCT FROM 1 AS x", "record = integer"),
        ("SELECT ROW(1) IN (1) AS x", "record = integer"),
        ("SELECT ROW(1) IN (1, 2) AS x", "record = integer"),
        ("SELECT ROW(1) NOT IN (1) AS x", "record <> integer"),
        ("SELECT ROW(1) IN (ROW(1), 1) AS x", "record = integer"),
        ("SELECT ROW(1) NOT IN (ROW(1), 1) AS x", "record <> integer"),
        ("SELECT ROW(1) IN (NULL::int) AS x", "record = integer"),
        ("SELECT ROW(1, 2) IN (1, 2) AS x", "record = integer"),
        ("SELECT 1 IN (ROW(1)) AS x", "integer = record"),
        ("SELECT 1 NOT IN (ROW(1)) AS x", "integer <> record"),
        ("SELECT e = ANY(ARRAY[]::int[]) AS x FROM s.e e", "s.e = integer"),
        ("SELECT e <> 1 AS x FROM s.e e", "s.e <> integer"),
        ("SELECT e IN (1) AS x FROM s.e", "s.e = integer"),
        ("SELECT id FROM s.e WHERE ROW(id) = ANY(ARRAY[]::int[])", "record = integer"),
        ("SELECT id FROM s.e WHERE ROW(id) > ALL(ARRAY[]::bigint[])", "record > bigint"),
        ("SELECT ROW(1) = ANY(ARRAY[]::int[]) AS x FROM s.e WHERE false", "record = integer"),
        ("SELECT ROW(1) IS DISTINCT FROM 1::bigint AS x FROM s.e", "record = bigint"),
        ("SELECT 1 = ANY(ARRAY[]::record[]) AS x", "integer = record"),
    ] {
        let why = weather::hinted(&format!("operator does not exist: {why}"));
        assert_eq!(refused(&mut s, sql), why, "{sql}");
    }
    // What 18.6 answers stays answered: a record beside records, an untyped NULL, a row beside a
    // subquery's row, and a scalar alias of a function.
    for (sql, answer) in [
        ("SELECT ROW(1) = ANY(ARRAY[]::record[]) AS x", "false"),
        ("SELECT ROW(1) *= ANY(ARRAY[]::record[]) AS x", "false"),
        ("SELECT ROW(1) < ANY(ARRAY[]::record[]) AS x", "false"),
        ("SELECT ROW(1) = ANY(ARRAY[ROW(1)]) AS x", "true"),
        ("SELECT ROW(1) *= ANY(ARRAY[ROW(1)]) AS x", "true"),
        ("SELECT ROW(1) = NULL AS x", "NULL"),
        ("SELECT ROW(1) = ANY(NULL) AS x", "NULL"),
        ("SELECT ROW(1) IN (NULL) AS x", "NULL"),
        ("SELECT ROW(1) = (SELECT 1) AS x", "true"),
        ("SELECT u = 1 AS x FROM unnest(ARRAY[1]) u", "true"),
    ] {
        assert_eq!(rows(&mut s, sql), [[answer]], "{sql}");
    }
    assert_eq!(
        rows(&mut s, "SELECT g = 1 AS x FROM generate_series(1, 3) g"),
        [["true"], ["false"], ["false"]]
    );
    // Refused before the record is read, as 18.6 reads the literal.
    assert_eq!(
        refused(&mut s, "SELECT ROW(1) = '(1)' AS x"),
        "input of anonymous composite types is not implemented"
    );
}

#[test]
fn a_cast_to_records_takes_an_array_of_records_and_an_input_of_no_record() {
    // 18.6's answers on 28818 (2026-12-17), W505: an array of records cast to record[] is itself; an
    // array's input of no record takes no elements or NULLs alone.
    let mut s = empty("records-cast");
    assert_eq!(
        rows(
            &mut s,
            "SELECT ROW(1) = ANY('{}') AS a, ROW(1) = ALL('{}') AS b, ROW(1) <> ANY('{}') AS c, \
             ROW(1) = ANY('{NULL}') AS d, ROW(1) = ANY(ARRAY[ROW(1)]::record[]) AS e, \
             ROW(2) = ANY(ARRAY[ROW(1), ROW(2)]::record[]) AS f, ROW(1) = ANY(NULL::record[]) AS g"
        ),
        [["false", "true", "false", "NULL", "true", "true", "NULL"]]
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT (ARRAY[ROW(1)]::record[])::text AS a, \
             (ARRAY[ROW(1), ROW(2)]::record[])::text AS b, \
             ((ARRAY[ROW(1, 'x')]::record[])[1])::text AS c, ('{}'::record[])::text AS d, \
             ('{NULL}'::record[])::text AS e, cardinality('{}'::record[]) AS f, \
             ('{}'::record[]) IS NULL AS g, (CAST(ARRAY[ROW(1)] AS record[]))::text AS h, \
             (ARRAY[ARRAY[ROW(1)]]::record[])::text AS i"
        ),
        [["{(1)}", "{(1),(2)}", "(1,x)", "{}", "{NULL}", "0", "false", "{(1)}", "{{(1)}}"]]
    );
    for (sql, why) in [
        ("SELECT '{(1)}'::record[] AS x", "input of anonymous composite types is not implemented"),
        ("SELECT ROW(1) = ANY('{(1)}') AS x", "input of anonymous composite types is not implemented"),
        ("SELECT '{1}'::int[]::record[] AS x", "cannot cast type integer[] to record[]"),
        ("SELECT 1::record[] AS x", "cannot cast type integer to record[]"),
    ] {
        let e = refused(&mut s, sql);
        assert!(e.contains(why), "{sql}: {e}");
    }
}

const SHAPES_DDL: &str = "CREATE SCHEMA s; CREATE TYPE s.c AS (a integer, b text);\n\
    CREATE TABLE s.t (id integer PRIMARY KEY, n integer, w text, c s.c);";

#[test]
fn an_array_of_records_of_several_shapes_holds_each_as_18_6_does() {
    // 18.6's answers on 28818 (2026-12-17), W506: an ARRAY's row constructors that differ are each
    // `record`, the array `record[]`, each element its own record.
    let mut s = Snail::open(&made("shapes", SHAPES_DDL)).unwrap();
    assert_eq!(
        rows(
            &mut s,
            "SELECT ARRAY[ROW(1), ROW(2,'a')]::text AS a, ARRAY[ROW(1), ROW('a')]::text AS b, \
             ARRAY[ROW(1,2), ROW('a', true)]::text AS c, ARRAY[ROW(1), NULL, ROW(2,'a')]::text AS d, \
             ARRAY[NULL, ROW(1), ROW(2,'a')]::text AS e, \
             ARRAY[ROW(NULL), ROW(1,NULL), ROW()]::text AS f, ARRAY[ROW(), ROW(1)]::text AS g, \
             ARRAY[(1, 'a'), (2, 'b', 'c')]::text AS h, \
             ARRAY[ROW(1), ROW(2.5), ROW('2020-01-01'::date), ROW(true), ROW(1.5::float8), \
             ROW('a b'::text), ROW(NULL::int), ROW('{1,2}'::int[])]::text AS i"
        ),
        [[
            "{(1),\"(2,a)\"}",
            "{(1),(a)}",
            "{\"(1,2)\",\"(a,t)\"}",
            "{(1),NULL,\"(2,a)\"}",
            "{NULL,(1),\"(2,a)\"}",
            "{(),\"(1,)\",()}",
            "{(),(1)}",
            "{\"(1,a)\",\"(2,b,c)\"}",
            "{(1),(2.5),(2020-01-01),(t),(1.5),\"(\\\"a b\\\")\",(),\"(\\\"{1,2}\\\")\"}",
        ]]
    );
    // Nested: arrays of them, records and arrays inside them.
    assert_eq!(
        rows(
            &mut s,
            "SELECT ARRAY[ARRAY[ROW(1)], ARRAY[ROW(2,'a')]]::text AS a, \
             ARRAY[ARRAY[ROW(1), ROW(2,'a')], ARRAY[ROW(3,4,5), ROW(6)]]::text AS b, \
             ARRAY[ROW(ROW(1)), ROW(ROW(1,2), 3)]::text AS c, \
             ARRAY[ROW(ARRAY[1]), ROW(ARRAY['a','b'], 'c')]::text AS d, \
             ARRAY[ROW(1, ROW(2, 'x')), ROW('y')]::text AS e, \
             array_ndims(ARRAY[ARRAY[ROW(1)], ARRAY[ROW(2,'a')]]) AS f, \
             array_dims(ARRAY[ARRAY[ROW(1)], ARRAY[ROW(2,'a')]]) AS g, \
             (ARRAY[ARRAY[ROW(1)], ARRAY[ROW(2,'a')]])[2][1]::text AS h"
        ),
        [[
            "{{(1)},{\"(2,a)\"}}",
            "{{(1),\"(2,a)\"},{\"(3,4,5)\",(6)}}",
            "{\"(\\\"(1)\\\")\",\"(\\\"(1,2)\\\",3)\"}",
            "{\"({1})\",\"(\\\"{a,b}\\\",c)\"}",
            "{\"(1,\\\"(2,x)\\\")\",(y)}",
            "2",
            "[1:2][1:1]",
            "(2,a)",
        ]]
    );
    // Its elements, its functions and its text.
    assert_eq!(
        rows(
            &mut s,
            "SELECT (ARRAY[ROW(1), ROW(2,'a')])[2]::text AS a, \
             (ARRAY[ROW(1), ROW(2,'a')])[3] IS NULL AS b, (ARRAY[ROW(1), ROW(2,'a')])[1:2]::text AS c, \
             cardinality(ARRAY[ROW(1), ROW(2,'a')]) AS d, array_length(ARRAY[ROW(1), ROW(2,'a')], 1) AS e, \
             array_dims(ARRAY[ROW(1), ROW(2,'a')]) AS f, pg_typeof(ARRAY[ROW(1), ROW(2,'a')])::text AS g, \
             pg_typeof((ARRAY[ROW(1), ROW(2,'a')])[1])::text AS h, \
             array_to_string(ARRAY[ROW(1), ROW(2,'a')], ';') AS i, \
             (ARRAY[ROW(1), ROW(2,'a')]::text[])::text AS j, ARRAY[ROW(1), ROW(2,'a')] IS NULL AS k, \
             (ARRAY[ROW(NULL), ROW(2,'a')])[1] IS NULL AS l, \
             (ARRAY[ROW(1,NULL), ROW(2,'a')])[1] IS NOT NULL AS m"
        ),
        [[
            "(2,a)",
            "true",
            "{(1),\"(2,a)\"}",
            "2",
            "2",
            "[1:2]",
            "record[]",
            "record",
            "(1);(2,a)",
            "{(1),\"(2,a)\"}",
            "false",
            "true",
            "false",
        ]]
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT to_jsonb(ARRAY[ROW(1), ROW(2,'a'::text)])::text AS a, \
             array_to_json(ARRAY[ROW(1), ROW(2,'a'::text)])::text AS b, \
             row_to_json((ARRAY[ROW(1), ROW(2,'a'::text)])[2])::text AS c, \
             to_json(ARRAY[ROW(1), ROW(2,'a'::text), NULL])::text AS d"
        ),
        [[
            "[{\"f1\": 1}, {\"f1\": 2, \"f2\": \"a\"}]",
            "[{\"f1\":1},{\"f1\":2,\"f2\":\"a\"}]",
            "{\"f1\":2,\"f2\":\"a\"}",
            "[{\"f1\":1},{\"f1\":2,\"f2\":\"a\"},null]",
        ]]
    );
    // Compared element by element, each pair as two records.
    assert_eq!(
        rows(
            &mut s,
            "SELECT ARRAY[ROW(1), ROW(2,'a'::text)] = ARRAY[ROW(1), ROW(2,'a'::text)] AS a, \
             ARRAY[ROW(1), ROW(2,'a'::text)] = ARRAY[ROW(1), ROW(2,'b'::text)] AS b, \
             ARRAY[ROW(1), ROW(2,'a'::text)] < ARRAY[ROW(1), ROW(2,'b'::text)] AS c, \
             ARRAY[ROW(1), ROW(2,'a'::text)] = ARRAY[ROW(1), ROW(3)] AS d, \
             ARRAY[ROW(1), ROW(2,'a'::text)] < ARRAY[ROW(1), ROW(3)] AS e, \
             ARRAY[ROW(1), ROW(2,'a'::text)] = ARRAY[ROW(1,'q'::text)] AS f, \
             ROW(1) = ANY(ARRAY[ROW(1), ROW(2,'a'::text)]) AS g, \
             ROW(3) = ANY(ARRAY[ROW(1), ROW(2,'a'::text)]) AS h, \
             ROW(2,'a'::text) = ANY(ARRAY[ROW(1), ROW(2,'a'::text)]) AS i"
        ),
        [["true", "false", "true", "false", "true", "false", "true", "false", "true"]]
    );
    // Sorted, grouped and made distinct as records, in a step.
    assert_eq!(
        rows(
            &mut s,
            "SELECT u::text AS t FROM (SELECT unnest(ARRAY[ROW(2), ROW(1,'a'::text), \
             ROW(3,'b'::text)]) AS u) q ORDER BY u"
        ),
        [["(1,a)"], ["(2)"], ["(3,b)"]]
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT a::text AS t FROM (SELECT ARRAY[ROW(id), ROW(id, w)] AS a FROM (VALUES (1, 'x'), \
             (2, 'y,z'), (3, NULL)) v(id, w)) q ORDER BY a DESC"
        ),
        [["{(3),\"(3,)\"}"], ["{(2),\"(2,\\\"y,z\\\")\"}"], ["{(1),\"(1,x)\"}"]]
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT count(*) AS n FROM (VALUES (1), (2), (3)) v(id) \
             GROUP BY ARRAY[ROW(id % 2), ROW(1, 'a'::text)] ORDER BY 1"
        ),
        [["1"], ["2"]]
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT a::text AS t FROM (SELECT DISTINCT ARRAY[ROW(id % 2), ROW(1, 'a'::text)] AS a \
             FROM (VALUES (1), (2), (3)) v(id)) q ORDER BY a"
        ),
        [["{(0),\"(1,a)\"}"], ["{(1),\"(1,a)\"}"]]
    );
    for (sql, why) in [
        (
            "SELECT ARRAY[ROW(1), ROW(2,'a'::text)] = ARRAY[ROW(1), ROW(2)] AS x",
            "cannot compare record types with different numbers of columns",
        ),
        (
            "SELECT ARRAY[ROW(1), ROW(2,'a'::text)] = ARRAY[ROW(1), ROW('x'::text)] AS x",
            "cannot compare dissimilar column types integer and text at record column 1",
        ),
        (
            "SELECT ROW(2) = ANY(ARRAY[ROW(1), ROW(2,'a'::text)]) AS x",
            "cannot compare record types with different numbers of columns",
        ),
        ("SELECT ARRAY[ROW(1,'x')::s.c, ROW(2)] AS x", "ARRAY types s.c and record cannot be matched"),
        ("SELECT ARRAY[ROW(2,'y'), ROW(1,'x')::s.c] AS x", "ARRAY types record and s.c cannot be matched"),
        (
            "SELECT ((ARRAY[ROW(1), ROW(2,'a')])[2]).f2 AS x",
            "could not identify column \"f2\" in record data type",
        ),
        (
            "SELECT ((ARRAY[ROW(1), ROW(2,'a')])[2]).s2 AS x",
            "could not identify column \"s2\" in record data type",
        ),
        (
            "SELECT ARRAY[ARRAY[ROW(1)], ARRAY[ROW(2,'a'), ROW(3)]] AS x",
            "multidimensional arrays must have array expressions with matching dimensions",
        ),
    ] {
        let e = refused(&mut s, sql);
        assert!(e.contains(why), "{sql}: {e}");
    }
}

#[test]
fn a_record_no_type_names_or_a_literal_s_field_is_refused_where_18_6_refuses_it() {
    // 18.6's answers on 28818 (2026-12-17), W509: unnest in FROM of an array of row constructors'
    // records returns `record` itself, so it takes a column definition list.
    let mut s = Snail::open(&made("unregistered", SHAPES_DDL)).unwrap();
    let listed = "a column definition list is required for functions returning \"record\"";
    for sql in [
        "SELECT * FROM unnest(ARRAY[ROW(1), ROW(2)]) AS a",
        "SELECT * FROM unnest(ARRAY[ROW(1), ROW(2,'a')]) AS a",
        "SELECT count(*) AS n FROM unnest(ARRAY[ROW(1), ROW(2)])",
        "SELECT * FROM unnest(ARRAY[ROW(1), ROW(2)]) WITH ORDINALITY AS a",
        "SELECT * FROM unnest(ARRAY[ROW(1)], ARRAY[2]) AS a",
        "SELECT * FROM unnest(ARRAY[2], ARRAY[ROW(1)]) AS a",
        "SELECT * FROM ROWS FROM (unnest(ARRAY[ROW(1)])) AS a",
        "SELECT * FROM unnest(ARRAY[ARRAY[ROW(1)]]) AS a",
        "SELECT * FROM unnest(ARRAY(SELECT ROW(id) FROM (VALUES (1), (2)) v(id))) AS a",
        "SELECT 1 AS a WHERE EXISTS (SELECT * FROM unnest(ARRAY[ROW(1)]))",
        "WITH w AS (SELECT * FROM unnest(ARRAY[ROW(1)])) SELECT 1 AS a",
    ] {
        let e = refused(&mut s, sql);
        assert!(e.contains(listed), "{sql}: {e}");
    }
    assert_eq!(
        rows(
            &mut s,
            "SELECT * FROM unnest(ARRAY[ROW(1,'p')::s.c, ROW(2,'q')::s.c]) AS u"
        ),
        [["1", "p"], ["2", "q"]]
    );
    assert_eq!(
        rows(&mut s, "SELECT unnest(ARRAY[ROW(1), ROW(2)])::text AS a"),
        [["(1)"], ["(2)"]]
    );
    // W513: `.*` of an array's record element, by its subscripts or by unnest, is of a record no
    // type names; a named composite's element expands.
    for sql in [
        "SELECT ((ARRAY[ROW(1), ROW(2)])[2]).*",
        "SELECT ((ARRAY[ROW(1,'a')])[1]).*",
        "SELECT ((ARRAY[ROW(1), ROW(2,'a')])[2]).*",
        "SELECT ((ARRAY[[ROW(1)]])[1][1]).*",
        "SELECT (unnest(ARRAY[ROW(1), ROW(2)])).*",
        "SELECT * FROM (SELECT ((ARRAY[ROW(1,2)])[1]).*) q",
        "SELECT ((ARRAY[ROW(id)])[1]).* FROM (VALUES (1)) v(id) WHERE false",
    ] {
        let e = refused(&mut s, sql);
        assert!(e.contains("record type has not been registered"), "{sql}: {e}");
    }
    assert_eq!(
        rows(&mut s, "SELECT ((ARRAY[ROW(1,'p')::s.c])[1]).*, (ROW(1,2)).*"),
        [["1", "p", "1", "2"]]
    );
    // W511: a row constructor's literal field (`unknown`) is compared by no function, refused only
    // where two values compared alike up to it meet there, as record_eq and record_cmp reach it.
    assert_eq!(
        rows(
            &mut s,
            "SELECT ARRAY[ROW(1,'a')] = ARRAY[ROW(2,'a')] AS a, \
             ARRAY[ROW(1,'a')] < ARRAY[ROW(2,'b')] AS b, \
             ARRAY[ROW(1,'a')] = ARRAY[ROW(1,'a'), ROW(2,'a')] AS c, \
             ARRAY[NULL, ROW(1,'a')] = ARRAY[ROW(1,'a'), NULL] AS d, \
             ARRAY[ROW(2), ROW(1,'a')] = ARRAY[ROW(3), ROW(1,'a')] AS e, \
             ROW(3,'a') = ANY(ARRAY[ROW(1,'b'), ROW(2,'a')]) AS f, \
             ARRAY[ROW(1,'a')] IS DISTINCT FROM ARRAY[ROW(2,'a')] AS g, \
             ARRAY[ROW(1,'a')] @> ARRAY[ROW(2,'a')] AS h, \
             array_position(ARRAY[ROW(1,'a'), ROW(2,'b')], ROW(3,'b')) AS i, \
             ROW(1,'a') = ROW(1,'a') AS j, ROW(1,'a') < ROW(1,'b') AS k, \
             ROW(1,'a') IN (ROW(1,'a'), ROW(2,'b')) AS l, \
             ARRAY[ROW(1,'a')]::text AS m"
        ),
        [["false", "true", "false", "false", "false", "false", "true", "false", "NULL", "true",
          "true", "true", "{\"(1,a)\"}"]]
    );
    let v = "(VALUES (1), (2), (3)) v(id)";
    assert_eq!(
        rows(&mut s, &format!("SELECT count(*) AS n FROM {v} GROUP BY ARRAY[ROW(id, 'a')] ORDER BY 1")),
        [["1"], ["1"], ["1"]]
    );
    assert_eq!(
        rows(
            &mut s,
            &format!("SELECT count(*) AS n FROM {v} GROUP BY ARRAY[ROW(id, 'a'), ROW(1, 'b')] ORDER BY 1")
        ),
        [["1"], ["1"], ["1"]]
    );
    assert_eq!(
        rows(
            &mut s,
            &format!(
                "SELECT count(DISTINCT ARRAY[ROW(id, 'a')]) AS a, min(ARRAY[ROW(id, 'a')])::text AS b \
                 FROM {v}"
            )
        ),
        [["3", "{\"(1,a)\"}"]]
    );
    assert_eq!(
        rows(
            &mut s,
            &format!("SELECT a::text AS a FROM (SELECT ARRAY[ROW(id, 'a')] AS a FROM {v} \
                      UNION SELECT ARRAY[ROW(9, 'a')]) q ORDER BY 1")
        ),
        [["{\"(1,a)\"}"], ["{\"(2,a)\"}"], ["{\"(3,a)\"}"], ["{\"(9,a)\"}"]]
    );
    let equality = "could not identify an equality operator for type unknown";
    let comparison = "could not identify a comparison function for type unknown";
    for (sql, why) in [
        ("SELECT ROW(2,'a') = ANY(ARRAY[ROW(1,'b'), ROW(2,'a')]) AS x", equality),
        ("SELECT ARRAY[ROW(1,'a')] = ARRAY[ROW(1,'a')] AS x", equality),
        ("SELECT ARRAY[ROW(1,'a')] <> ARRAY[ROW(1,'a')] AS x", equality),
        ("SELECT ARRAY[ROW(1,NULL)] = ARRAY[ROW(1,NULL)] AS x", equality),
        ("SELECT ARRAY[ROW('a')] = ARRAY[ROW('a')] AS x", equality),
        ("SELECT ARRAY[ROW(1,'a'), ROW(2)] = ARRAY[ROW(1,'b'), ROW(2)] AS x", equality),
        ("SELECT ARRAY[ROW(ROW(1,'a'))] = ARRAY[ROW(ROW(1,'a'))] AS x", equality),
        ("SELECT ARRAY[ROW(ARRAY[ROW(1,'a')])] = ARRAY[ROW(ARRAY[ROW(1,'a')])] AS x", equality),
        ("SELECT ARRAY[ROW(1,'a')] IS NOT DISTINCT FROM ARRAY[ROW(1,'a')] AS x", equality),
        ("SELECT ARRAY[ROW(1,'a')] IN (ARRAY[ROW(1,'a')]) AS x", equality),
        ("SELECT ARRAY[ROW(1,'a')] @> ARRAY[ROW(1,'a')] AS x", equality),
        ("SELECT ARRAY[ROW(1,'a')] && ARRAY[ROW(1,'a')] AS x", equality),
        ("SELECT array_position(ARRAY[ROW(1,'a'), ROW(2,'b')], ROW(2,'b')) AS x", equality),
        ("SELECT array_remove(ARRAY[ROW(1,'a'), ROW(2,'b')], ROW(2,'b')) AS x", equality),
        ("SELECT x = x AS y FROM (SELECT ROW(1,'a') AS x) q", equality),
        ("SELECT ARRAY[ROW(1,'a')] < ARRAY[ROW(1,'b')] AS x", comparison),
        ("SELECT ARRAY[ROW(1,'a')] >= ARRAY[ROW(1,'a')] AS x", comparison),
        ("SELECT ARRAY[ROW(1,NULL)] < ARRAY[ROW(1,NULL)] AS x", comparison),
        ("SELECT ARRAY[ROW(1,'a')] < ARRAY[ROW(1,'a'), ROW(2,'a')] AS x", comparison),
        ("SELECT ARRAY[ROW(1), ROW(2,'a')] < ARRAY[ROW(1), ROW(2,'a')] AS x", comparison),
        (
            "SELECT count(*) AS n FROM (VALUES (1), (2), (3)) v(id) GROUP BY ARRAY[ROW(id % 2, 'a')]",
            comparison,
        ),
        (
            "SELECT count(*) AS n FROM (VALUES (1), (2), (3)) v(id) \
             GROUP BY ARRAY[ROW(1, 'b'), ROW(id, 'a')]",
            comparison,
        ),
        (
            "SELECT count(*) AS n FROM (VALUES (1), (2), (3)) v(id) GROUP BY ARRAY[ROW(id % 2, NULL)]",
            comparison,
        ),
        ("SELECT DISTINCT ARRAY[ROW(id % 2, 'a')] AS a FROM (VALUES (1), (2), (3)) v(id)", comparison),
        ("SELECT ARRAY[ROW(id % 2, 'a')] AS a FROM (VALUES (1), (2), (3)) v(id) ORDER BY 1", comparison),
        (
            "SELECT count(DISTINCT ARRAY[ROW(id % 2, 'a')]) AS n FROM (VALUES (1), (2), (3)) v(id)",
            comparison,
        ),
        (
            "SELECT array_agg(DISTINCT ARRAY[ROW(id % 2, 'a')]) AS n FROM (VALUES (1), (2), (3)) v(id)",
            comparison,
        ),
        ("SELECT max(ARRAY[ROW(id % 2, 'a')]) AS a FROM (VALUES (1), (2), (3)) v(id)", comparison),
        (
            "SELECT ARRAY[ROW(id % 2, 'a')] AS a FROM (VALUES (1), (2), (3)) v(id) \
             UNION SELECT ARRAY[ROW(1, 'a')]",
            comparison,
        ),
        (
            "SELECT ARRAY[ROW(id % 2, 'a')] AS a FROM (VALUES (1), (2), (3)) v(id) \
             INTERSECT SELECT ARRAY[ROW(1, 'a')]",
            comparison,
        ),
        (
            "SELECT ARRAY[ROW(id % 2, 'a')] AS a FROM (VALUES (1), (2), (3)) v(id) \
             EXCEPT SELECT ARRAY[ROW(1, 'a')]",
            comparison,
        ),
    ] {
        let e = refused(&mut s, sql);
        assert!(e.contains(why), "{sql}: {e}");
    }
}

#[test]
fn a_field_of_a_record_no_type_names_is_refused_where_18_6_refuses_it() {
    // 18.6's answers on 28818 (2026-12-17), W514: `.f` of an array's record element, by its
    // subscripts or by unnest, as W513's `.*`; W515: `.f` and `.*` of a record COALESCE, NULLIF,
    // GREATEST, LEAST or CASE gives, or of a record's record field.
    let mut s = Snail::open(&made("nameless", SHAPES_DDL)).unwrap();
    for (sql, f) in [
        ("SELECT ((ARRAY[ROW(1), ROW(2)])[2]).f1 AS a", "f1"),
        ("SELECT ((ARRAY[ROW(1,2)])[1]).f2 AS a", "f2"),
        ("SELECT (unnest(ARRAY[ROW(1)])).f1 AS a", "f1"),
        ("SELECT ((ARRAY[ROW(1), ROW(2,'a')])[2]).f1 AS a", "f1"),
        ("SELECT ((ARRAY[[ROW(1)]])[1][1]).f1 AS a", "f1"),
        ("SELECT 1 AS a WHERE ((ARRAY[ROW(1)])[1]).f1 = 1", "f1"),
        ("SELECT ((ARRAY[ROW(id)])[1]).f1 AS a FROM (VALUES (1)) v(id) WHERE false", "f1"),
        ("SELECT (COALESCE(ROW(1,2), ROW(3,4))).f1 AS a", "f1"),
        ("SELECT (CASE WHEN true THEN ROW(1,2) END).f2 AS a", "f2"),
        ("SELECT (NULLIF(ROW(1,2), ROW(3,4))).f1 AS a", "f1"),
        ("SELECT (GREATEST(ROW(1,2), ROW(3,4))).f1 AS a", "f1"),
        ("SELECT ((ROW(ROW(1,2))).f1).f2 AS a", "f2"),
        ("SELECT (ROW(ROW(1,2))).f1.f2 AS a", "f2"),
        ("SELECT ((x.r).f1).f2 AS a FROM (SELECT ROW(ROW(1,2)) AS r) x", "f2"),
        ("SELECT ((r).f1).f2 AS a FROM (SELECT ROW(ROW(1,2)) AS r) x", "f2"),
        ("SELECT (((x).r).f1).f2 AS a FROM (SELECT ROW(ROW(1,2)) AS r) x", "f2"),
    ] {
        let e = refused(&mut s, sql);
        let why = format!("could not identify column \"{f}\" in record data type");
        assert!(e.contains(&why), "{sql}: {e}");
    }
    for sql in [
        "SELECT (COALESCE(ROW(1,2), ROW(3,4))).*",
        "SELECT (CASE WHEN true THEN ROW(1,2) END).*",
        "SELECT (LEAST(ROW(1,2), ROW(3,4))).*",
        "SELECT ((ROW(ROW(1,2))).f1).*",
        "SELECT ((x.r).f1).* FROM (SELECT ROW(ROW(1,2)) AS r) x",
        "SELECT ((r).f1).* FROM (SELECT ROW(ROW(1,2)) AS r) x",
        "SELECT * FROM (SELECT (COALESCE(ROW(1,2), ROW(3,4))).*) q",
        "SELECT (x.r).* FROM (SELECT CASE WHEN true THEN ROW(1,2) END AS r) x",
    ] {
        let e = refused(&mut s, sql);
        assert!(e.contains("record type has not been registered"), "{sql}: {e}");
    }
    // A step's column of such a record, read by its field: refused (18.6's words are the ones above).
    refused(&mut s, "SELECT (x.r).f1 AS a FROM (SELECT COALESCE(ROW(1,2), ROW(3,4)) AS r) x");
    refused(&mut s, "SELECT (x.r).f1 AS a FROM (SELECT (ARRAY[ROW(1,2)])[1] AS r) x");
    assert_eq!(
        rows(
            &mut s,
            "SELECT (ROW(1,2)).f2 AS a, ((ARRAY[ROW(1,'p')::s.c])[1]).b AS b, (x.r).f2 AS c, \
             ((x).r).f1 AS d, (r).f1 AS e, ((ROW(ROW(1,2)::s.c)).f1).a AS f \
             FROM (SELECT ROW(1,2) AS r) x"
        ),
        [["2", "p", "2", "1", "1", "1"]]
    );
    assert_eq!(
        rows(&mut s, "SELECT ((x).r).* FROM (SELECT ROW(1,2) AS r) x"),
        [["1", "2"]]
    );
    assert_eq!(
        rows(&mut s, "SELECT row_to_json(COALESCE(ROW(1,2), ROW(3,4)))::text AS a"),
        [["{\"f1\":1,\"f2\":2}"]]
    );
}

#[cfg(feature = "standalone")]
#[test]
fn a_field_of_a_record_no_type_names_is_refused_over_a_table_s_rows_as_18_6_refuses_it() {
    // 18.6's answers on 28818 (2026-12-17), W514 and W515 over a table's rows: a named composite's
    // field is read wherever it stands.
    let mut w = Snail::open_writing(&made("nameless-rows", SHAPES_DDL)).unwrap();
    w.execute(
        "INSERT INTO s.t VALUES (1, 10, 'x', ROW(1,'p')), (2, NULL, 'y,z', NULL), \
         (3, 30, NULL, ROW(NULL,NULL))",
    )
    .unwrap();
    let mut ask = |sql: &str| -> Result<Vec<Vec<String>>, String> {
        let (b, _): (RecordBatch, _) = w.ask(sql, None).map_err(|e| e.to_string())?;
        Ok((0..b.num_rows())
            .map(|r| {
                b.columns()
                    .iter()
                    .map(|a| match a.is_null(r) {
                        true => "NULL".to_string(),
                        false => arrow::util::display::array_value_to_string(a, r).unwrap(),
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>())
    };
    for sql in [
        "SELECT (COALESCE(c, ROW(1,'q')::s.c)).b AS a FROM s.t ORDER BY 1",
        "SELECT ((ROW(c)).f1).b AS a FROM s.t ORDER BY 1",
        "SELECT (unnest(ARRAY[c])).b AS a FROM s.t ORDER BY 1",
        "SELECT ((t).c).b AS a FROM s.t ORDER BY 1",
    ] {
        let want = match sql.starts_with("SELECT (COALESCE") {
            true => vec![["p"], ["q"], ["NULL"]],
            false => vec![["p"], ["NULL"], ["NULL"]],
        };
        assert_eq!(ask(sql).unwrap(), want, "{sql}");
    }
    assert_eq!(
        ask("SELECT (CASE WHEN id = 1 THEN c END).* FROM s.t ORDER BY 1").unwrap(),
        [["1", "p"], ["NULL", "NULL"], ["NULL", "NULL"]]
    );
    for (sql, why) in [
        (
            "SELECT (CASE WHEN id > 1 THEN ROW(id, w) ELSE ROW(0, 'z') END).* FROM s.t",
            "record type has not been registered",
        ),
        (
            "SELECT (CASE id WHEN 1 THEN ROW(id) END).f1 AS a FROM s.t",
            "could not identify column \"f1\" in record data type",
        ),
        (
            "SELECT ((ARRAY[ROW(t.id)])[1]).f1 AS a FROM s.t",
            "could not identify column \"f1\" in record data type",
        ),
        (
            "SELECT ((array_agg(ROW(id)))[1]).f1 AS a FROM s.t",
            "could not identify column \"f1\" in record data type",
        ),
    ] {
        let e = ask(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert!(e.contains(why), "{sql}: {e}");
    }
}

#[cfg(feature = "standalone")]
#[test]
fn a_record_no_type_names_or_a_literal_s_field_is_refused_over_a_table_s_rows_as_18_6_refuses_it() {
    // 18.6's answers on 28818 (2026-12-17), W509, W511, W513 over a table's rows: a literal's field
    // is refused only where two rows' values compared alike up to it meet there.
    let mut w = Snail::open_writing(&made("unregistered-rows", SHAPES_DDL)).unwrap();
    w.execute(
        "INSERT INTO s.t VALUES (1, 10, 'x', ROW(1,'p')), (2, NULL, 'y,z', NULL), \
         (3, 30, NULL, ROW(NULL,NULL))",
    )
    .unwrap();
    let mut ask = |sql: &str| -> Result<Vec<Vec<String>>, String> {
        let (b, _): (RecordBatch, _) = w.ask(sql, None).map_err(|e| e.to_string())?;
        Ok((0..b.num_rows())
            .map(|r| {
                b.columns()
                    .iter()
                    .map(|a| match a.is_null(r) {
                        true => "NULL".to_string(),
                        false => arrow::util::display::array_value_to_string(a, r).unwrap(),
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>())
    };
    assert_eq!(
        ask("SELECT ((ARRAY[c])[1]).* FROM s.t ORDER BY 1").unwrap(),
        [["1", "p"], ["NULL", "NULL"], ["NULL", "NULL"]]
    );
    assert_eq!(
        ask("SELECT count(*) AS n FROM s.t GROUP BY ARRAY[ROW(id, 'a')] ORDER BY 1").unwrap(),
        [["1"], ["1"], ["1"]]
    );
    assert_eq!(
        ask("SELECT ARRAY[ROW(id, 'a')] = ARRAY[ROW(2, 'a')] AS x FROM s.t WHERE id <> 2 ORDER BY id")
            .unwrap(),
        [["false"], ["false"]]
    );
    for (sql, why) in [
        (
            "SELECT u.* FROM s.t, LATERAL unnest(ARRAY[ROW(t.id, t.w)]) AS u",
            "a column definition list is required for functions returning \"record\"",
        ),
        (
            "SELECT ((ARRAY[ROW(id, w)])[1]).* FROM s.t",
            "record type has not been registered",
        ),
        (
            "SELECT count(*) AS n FROM s.t GROUP BY ARRAY[ROW(id % 2, 'a')]",
            "could not identify a comparison function for type unknown",
        ),
        (
            "SELECT ARRAY[ROW(id, 'a')] = ARRAY[ROW(2, 'a')] AS x FROM s.t",
            "could not identify an equality operator for type unknown",
        ),
    ] {
        let e = ask(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert!(e.contains(why), "{sql}: {e}");
    }
}

#[cfg(feature = "standalone")]
#[test]
fn an_array_of_records_of_several_shapes_is_read_over_a_table_s_rows_as_18_6_reads_it() {
    // 18.6's answers on 28818 (2026-12-17), W506: the ARRAY made of each row, in a round, in a
    // WITH, sorted, compared and taken apart.
    let mut w = Snail::open_writing(&made("shapes-rows", SHAPES_DDL)).unwrap();
    w.execute(
        "INSERT INTO s.t VALUES (1, 10, 'x', ROW(1,'p')), (2, NULL, 'y,z', NULL), \
         (3, 30, NULL, ROW(NULL,NULL))",
    )
    .unwrap();
    let mut ask = |sql: &str| {
        let (b, _): (RecordBatch, _) = w.ask(sql, None).unwrap_or_else(|e| panic!("{sql}: {e}"));
        (0..b.num_rows())
            .map(|r| {
                b.columns()
                    .iter()
                    .map(|a| match a.is_null(r) {
                        true => "NULL".to_string(),
                        false => arrow::util::display::array_value_to_string(a, r).unwrap(),
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ask("SELECT ARRAY[ROW(id), ROW(id, w), ROW(n, w, c)]::text AS a FROM s.t ORDER BY id"),
        [
            ["{(1),\"(1,x)\",\"(10,x,\\\"(1,p)\\\")\"}"],
            ["{(2),\"(2,\\\"y,z\\\")\",\"(,\\\"y,z\\\",)\"}"],
            ["{(3),\"(3,)\",\"(30,,\\\"(,)\\\")\"}"],
        ]
    );
    assert_eq!(
        ask(
            "WITH q AS (SELECT id, ARRAY[ROW(id), ROW(n, w)] AS a FROM s.t) \
             SELECT id, a::text AS a, (a)[2]::text AS b FROM q ORDER BY id"
        ),
        [
            ["1", "{(1),\"(10,x)\"}", "(10,x)"],
            ["2", "{(2),\"(,\\\"y,z\\\")\"}", "(,\"y,z\")"],
            ["3", "{(3),\"(30,)\"}", "(30,)"],
        ]
    );
    assert_eq!(
        ask("SELECT a::text AS t FROM (SELECT ARRAY[ROW(id), ROW(id, w)] AS a FROM s.t) q ORDER BY a DESC"),
        [["{(3),\"(3,)\"}"], ["{(2),\"(2,\\\"y,z\\\")\"}"], ["{(1),\"(1,x)\"}"]]
    );
    assert_eq!(
        ask(
            "SELECT id, ARRAY[ROW(id), ROW(id, w)] = ARRAY[ROW(2), ROW(2, 'y,z'::text)] AS e, \
             ARRAY[ROW(id), ROW(id, w)] < ARRAY[ROW(2), ROW(2, 'y,z'::text)] AS l FROM s.t ORDER BY id"
        ),
        [["1", "false", "true"], ["2", "true", "false"], ["3", "false", "false"]]
    );
    assert_eq!(
        ask(
            "SELECT id, u::text AS t FROM (SELECT id, unnest(ARRAY[ROW(id), ROW(n, w)]) AS u \
             FROM s.t) q ORDER BY id, u"
        ),
        [
            ["1", "(1)"],
            ["1", "(10,x)"],
            ["2", "(2)"],
            ["2", "(,\"y,z\")"],
            ["3", "(3)"],
            ["3", "(30,)"],
        ]
    );
    let e = w.ask("SELECT ARRAY[c, ROW(2,'y')] AS x FROM s.t", None).err().unwrap().to_string();
    assert!(e.contains("ARRAY types s.c and record cannot be matched"), "{e}");
}
