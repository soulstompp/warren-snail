//! The functions: the list of every function PostgreSQL defines from 14 to 19, each a type's or the
//! server's own; the numbers' functions in a pipeline, each in the form PostgreSQL resolves, an
//! integer's answer held to its type's range; what the pipeline refuses before any row is read; and
//! a question the question path does not read, handed to the pipeline.

mod weather;

#[cfg(feature = "standalone")]
use arrow::array::{Array, AsArray, RecordBatch};
#[cfg(feature = "standalone")]
use warren_snail::catalog::Catalog;
use warren_snail::functions::{all, server_family, Class};
#[cfg(feature = "standalone")]
use warren_snail::read::Snail;
#[cfg(feature = "standalone")]
use warren_snail::write::Rows;
#[cfg(feature = "standalone")]
use weather::{tmp, write};

#[cfg(feature = "standalone")]
/// A snail of one table, `s.t`, made empty from its DDL, then the statements run on it.
fn snail_of(name: &str, ddl: &str, statements: &[&str]) -> Snail {
    let path = tmp(&format!("{name}.snail"));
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

#[cfg(feature = "standalone")]
const DDL: &str = "CREATE SCHEMA s; CREATE TABLE s.t (id integer NOT NULL, a integer, b smallint, c bigint, \
                   d double precision, n numeric, ok boolean, PRIMARY KEY (id));";

#[cfg(feature = "standalone")]
fn numbers(name: &str) -> Snail {
    snail_of(
        name,
        DDL,
        &[
            "INSERT INTO s.t VALUES (1, 2147483647, 32767, 9223372036854775807, 2.5, 2.5, true), \
           (2, -2147483648, -32768, -9223372036854775807, -2, 2, false), \
           (3, NULL, NULL, NULL, NULL, NULL, NULL)",
        ],
    )
}

#[cfg(feature = "standalone")]
/// An answer's column of text.
fn texts(b: &RecordBatch, c: usize) -> Vec<Option<String>> {
    let a = b.column(c).as_string::<i32>();
    (0..a.len())
        .map(|r| (!a.is_null(r)).then(|| a.value(r).to_string()))
        .collect()
}

#[cfg(feature = "standalone")]
/// The text of one expression over the table's first row, through a step.
fn one(snail: &mut Snail, expr: &str) -> warren_snail::Result<Option<String>> {
    let q = format!(
        "WITH t AS (SELECT id, a, b, c, d, n, ok FROM s.t WHERE id = 1) SELECT ({expr})::text AS x FROM t"
    );
    let (b, _) = snail.ask(&q, None)?;
    Ok(texts(&b, 0).remove(0))
}

#[cfg(feature = "standalone")]
fn refused(snail: &mut Snail, expr: &str) -> String {
    match one(snail, expr) {
        Ok(v) => panic!("{expr} gave {v:?}, where PostgreSQL refuses it"),
        Err(e) => e.to_string(),
    }
}

/// PostgreSQL's words for a call no form of a function takes, with their HINT.
#[cfg(feature = "standalone")]
fn no_function(call: &str) -> String {
    format!(
        "function {call} does not exist\nHINT:  No function matches the given name and argument \
         types. You might need to add explicit type casts."
    )
}

#[test]
fn the_list_names_each_release_s_functions_by_its_census_count() {
    // The census's count of every function SQL calls on 14 to 19 (FINDINGS-28.md).
    for (release, count) in [
        (14, 2685),
        (15, 2720),
        (16, 2753),
        (17, 2777),
        (18, 2845),
        (19, 2888),
    ] {
        assert_eq!(
            all().iter().filter(|f| f.in_release(release)).count(),
            count,
            "the functions of {release}"
        );
    }
    let mut seen = std::collections::HashSet::new();
    for f in all() {
        assert!(seen.insert(f.signature), "{} is listed twice", f.signature);
        if f.held() {
            assert_eq!(f.class, Class::Type, "{} is the server's own", f.signature);
        }
    }
    assert!(all().iter().any(|f| f.held()));
    assert_eq!(server_family("pg_backend_pid", 19), Some("sessions"));
    assert_eq!(
        server_family("pg_relation_size", 19),
        Some("statistics and sizes")
    );
    // age(xid) is the server's own, age of a timestamp a type's: the name is not refused whole.
    assert_eq!(server_family("age", 19), None);
    assert_eq!(server_family("sqrt", 19), None);
}

#[test]
#[cfg(feature = "standalone")]
fn a_function_of_the_server_s_own_is_refused_by_name_as_its_class() {
    let mut snail = numbers("server-own");
    for (call, class) in [
        ("pg_backend_pid()", "sessions"),
        ("version()", "the server itself"),
        ("pg_relation_size(1259)", "statistics and sizes"),
        ("pg_try_advisory_lock(1)", "locks"),
    ] {
        let e = refused(&mut snail, call);
        assert!(
            e.contains("is the server's own") && e.contains(class),
            "{call}: {e}"
        );
    }
}

#[test]
#[cfg(feature = "standalone")]
fn the_pipeline_s_integers_are_held_to_their_type_s_range() {
    let mut snail = numbers("int-range");
    assert_eq!(refused(&mut snail, "a + 1"), "integer out of range");
    assert_eq!(
        refused(&mut snail, "b + 1::smallint"),
        "smallint out of range"
    );
    assert_eq!(
        refused(&mut snail, "-2147483648 - 1"),
        "integer out of range"
    );
    assert_eq!(
        refused(&mut snail, "abs(-2147483648)"),
        "integer out of range"
    );
    assert_eq!(refused(&mut snail, "c + 1"), "bigint out of range");
    // An integer beside a bigint, or a smallint beside an integer, is the wider.
    assert_eq!(
        one(&mut snail, "a + 1::bigint").unwrap().as_deref(),
        Some("2147483648")
    );
    assert_eq!(one(&mut snail, "b + 1").unwrap().as_deref(), Some("32768"));
    assert_eq!(
        one(&mut snail, "a * 2::bigint").unwrap().as_deref(),
        Some("4294967294")
    );
    // A step's column keeps its type into the next step.
    let (r, _) = snail
        .ask(
            "WITH t AS (SELECT id, a FROM s.t), u AS (SELECT id, a + 0 AS z FROM t) \
             SELECT id, z + 1 AS x FROM u WHERE id = 2",
            None,
        )
        .unwrap();
    assert_eq!(r.num_rows(), 1);
    let e = snail
        .ask(
            "WITH t AS (SELECT id, a FROM s.t), u AS (SELECT id, a + 0 AS z FROM t) \
             SELECT id, z + 1 AS x FROM u WHERE id = 1",
            None,
        )
        .unwrap_err();
    assert_eq!(e.to_string(), "integer out of range");
}

#[test]
#[cfg(feature = "standalone")]
fn the_numbers_functions_take_the_form_postgresql_resolves() {
    let mut snail = numbers("forms");
    for (expr, want) in [
        // An integer to a function of double precision and of numeric goes to double precision.
        ("round(5)", "5"),
        ("sqrt(2)", "1.4142135623730951"),
        ("sqrt(2.0)", "1.414213562373095"),
        ("sqrt('2')", "1.4142135623730951"),
        ("round(2.5)", "3"),
        ("round(2.5::float8)", "2"),
        ("round(d)", "2"),
        ("round(n)", "3"),
        ("round(n, 3)", "2.500"),
        ("div(7, 2)", "3"),
        ("mod(-7, 3)", "-1"),
        ("power(2, 0.5)", "1.4142135623730950"),
        ("power(2.0, 3)", "8.0000000000000000"),
        ("to_hex(-1)", "ffffffff"),
        ("to_hex(-1::bigint)", "ffffffffffffffff"),
        ("gcd(a, 0)", "2147483647"),
        ("sind(30)", "0.5"),
        ("cbrt(d)", "1.3572088082974532"),
        ("factorial(20)", "2432902008176640000"),
        ("width_bucket(d, 0, 10, 4)", "2"),
        ("a IN (1, 2147483647)", "true"),
    ] {
        assert_eq!(
            one(&mut snail, expr).unwrap().as_deref(),
            Some(want),
            "{expr}"
        );
    }
    assert_eq!(one(&mut snail, "sqrt(NULL)").unwrap(), None);
    assert_eq!(one(&mut snail, "a NOT IN (1, NULL)").unwrap(), None);
    assert_eq!(
        refused(&mut snail, "gcd(1::int2, 1::int2)"),
        weather::hinted("function gcd(smallint, smallint) is not unique")
    );
    assert_eq!(
        refused(&mut snail, "round(d, 1)"),
        no_function("round(double precision, integer)")
    );
    assert_eq!(
        refused(&mut snail, "sqrt(-d)"),
        "cannot take square root of a negative number"
    );
    assert_eq!(
        refused(&mut snail, "ln(0)"),
        "cannot take logarithm of zero"
    );
    // Each in 18.6's words and with its SQLSTATE, a row's value or a constant alike.
    for (expr, code, words) in [
        ("ln(0)", "2201E", "cannot take logarithm of zero"),
        ("ln(-1)", "2201E", "cannot take logarithm of a negative number"),
        ("ln(0::numeric)", "2201E", "cannot take logarithm of zero"),
        ("ln(-1::numeric)", "2201E", "cannot take logarithm of a negative number"),
        ("log(0)", "2201E", "cannot take logarithm of zero"),
        ("log(10, 0)", "2201E", "cannot take logarithm of zero"),
        ("log(-2::float8)", "2201E", "cannot take logarithm of a negative number"),
        ("log10(0)", "2201E", "cannot take logarithm of zero"),
        ("ln(d - 2.5)", "2201E", "cannot take logarithm of zero"),
        ("ln(n - 2.5)", "2201E", "cannot take logarithm of zero"),
        ("sqrt(-d)", "2201F", "cannot take square root of a negative number"),
        ("power(0, -1)", "2201F", "zero raised to a negative power is undefined"),
        ("power(0::numeric, -1)", "2201F", "zero raised to a negative power is undefined"),
    ] {
        let e = one(&mut snail, expr).unwrap_err();
        assert_eq!((e.sqlstate(), e.to_string().as_str()), (Some(code), words), "{expr}");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn an_aggregate_with_no_form_for_its_type_is_refused_over_no_rows_too() {
    let mut snail = numbers("no-rows");
    for (agg, want) in [
        ("pg_backend_pid()", "pg_backend_pid is the server's own (sessions): a snail answers only what its file holds".to_string()),
        ("sum(ok)", no_function("sum(boolean)")),
        ("min(ok)", no_function("min(boolean)")),
        ("avg(ok)", no_function("avg(boolean)")),
        ("bool_and(a)", no_function("bool_and(integer)")),
    ] {
        let e = snail
            .ask(
                &format!(
                    "WITH t AS (SELECT id, a, ok FROM s.t) SELECT {agg} AS x FROM t WHERE id < 0"
                ),
                None,
            )
            .unwrap_err();
        assert_eq!(e.to_string(), want);
    }
}

#[test]
#[cfg(feature = "standalone")]
fn a_question_the_question_path_does_not_read_is_handed_to_the_pipeline() {
    let mut snail = numbers("handed");
    let (b, _) = snail
        .ask(
            "SELECT id, sqrt(abs(d))::text AS x FROM s.t WHERE id < 3 ORDER BY id",
            None,
        )
        .unwrap();
    assert_eq!(
        texts(&b, 1),
        [
            Some("1.5811388300841898".to_string()),
            Some("1.4142135623730951".to_string())
        ]
    );
    // What the question path reads stays on it.
    let (c, round) = snail.ask("SELECT count(*) FROM s.t", None).unwrap();
    assert_eq!(c.num_rows(), 1);
    assert!(!round.order.is_empty());
}

#[cfg(feature = "standalone")]
const TIMES: &str = "CREATE SCHEMA s; CREATE TABLE s.t (id integer NOT NULL, d date, tm time, ts timestamp, \
                     tstz timestamptz, iv interval, PRIMARY KEY (id));";

#[cfg(feature = "standalone")]
/// The text of one expression over the times' first row, through a step.
fn at(snail: &mut Snail, expr: &str) -> warren_snail::Result<Option<String>> {
    let q = format!(
        "WITH w AS (SELECT id, d, tm, ts, tstz, iv FROM s.t WHERE id = 1) SELECT ({expr})::text AS x FROM w"
    );
    let (b, _) = snail.ask(&q, None)?;
    Ok(texts(&b, 0).remove(0))
}

#[test]
#[cfg(feature = "standalone")]
fn the_functions_of_time_answer_as_postgresql_s_under_utc() {
    let mut snail = snail_of(
        "times",
        TIMES,
        &[
            "INSERT INTO s.t VALUES (1, '2024-02-29', '12:34:56.5', '2024-02-29 12:34:56.789012', \
           '2021-01-03 18:45:00+00', '1 year 2 mons 40 days 25:00:01.5'), \
           (2, 'infinity', NULL, '-infinity', 'infinity', 'infinity')",
        ],
    );
    for (expr, want) in [
        ("extract(year FROM d)", "2024"),
        ("extract(epoch FROM ts)", "1709210096.789012"),
        ("extract(second FROM tm)", "56.500000"),
        ("extract(isoyear FROM tstz)", "2020"),
        ("extract(week FROM tstz)", "53"),
        ("date_part('day', iv)", "40"),
        ("date_part('quarter', d)", "1"),
        ("date_part('dow', tstz)", "0"),
        ("date_trunc('month', ts)", "2024-02-01 00:00:00"),
        ("date_trunc('week', tstz)", "2020-12-28 00:00:00+00"),
        ("date_trunc('hour', iv)", "1 year 2 mons 40 days 25:00:00"),
        ("date_trunc('day', d)", "2024-02-29 00:00:00+00"),
        ("age(ts, tstz)", "3 years 1 mon 25 days 17:49:56.789012"),
        ("make_date(2024, 2, 29)", "2024-02-29"),
        ("make_interval(days => 3, secs => 1.5)", "3 days 00:00:01.5"),
        (
            "make_timestamptz(2024, 1, 1, 0, 0, 0, '+05:30')",
            "2023-12-31 18:30:00+00",
        ),
        (
            "date_bin('15 minutes', ts, '2001-01-01')",
            "2024-02-29 12:30:00",
        ),
        ("justify_days(iv)", "1 year 3 mons 10 days 25:00:01.5"),
        ("to_timestamp(1.5)", "1970-01-01 00:00:01.5+00"),
        ("\"timestamp\"(d, tm)", "2024-02-29 12:34:56.5"),
        ("(ts, iv) OVERLAPS (tstz, tstz)", "false"),
        ("(ts, iv) OVERLAPS (ts, ts)", "true"),
        ("isfinite(d)", "true"),
        ("age(ts) = age(date_trunc('day', now()), ts)", "true"),
    ] {
        assert_eq!(
            at(&mut snail, expr).unwrap().as_deref(),
            Some(want),
            "{expr}"
        );
    }
    // The statement reads one clock: now() is the same in every row and every step.
    let (b, _) = snail
        .ask(
            "WITH w AS (SELECT id, now() AS a FROM s.t) \
             SELECT (a = now() AND a = current_timestamp AND now() <= clock_timestamp())::text AS x FROM w",
            None,
        )
        .unwrap();
    assert_eq!(texts(&b, 0), [Some("true".into()), Some("true".into())]);
    assert_eq!(
        at(&mut snail, "date_trunc('day', '2020-01-01 10:00')")
            .unwrap_err()
            .to_string(),
        weather::hinted("function date_trunc(unknown, unknown) is not unique")
    );
    // An untyped NULL beside ends of two types leaves PostgreSQL more than one form.
    assert_eq!(
        at(&mut snail, "(d, ts) OVERLAPS (ts, NULL)")
            .unwrap_err()
            .to_string(),
        weather::hinted(
            "function pg_catalog.overlaps(date, timestamp without time zone, timestamp without \
             time zone, unknown) is not unique"
        )
    );
    let e = at(&mut snail, "age('5'::xid)").unwrap_err().to_string();
    assert!(e.contains("is the server's own (sessions)"), "{e}");
    let e = at(&mut snail, "date_part('bogus', ts)")
        .unwrap_err()
        .to_string();
    assert_eq!(
        e,
        "unit \"bogus\" not recognized for type timestamp without time zone"
    );
}

#[test]
#[cfg(feature = "standalone")]
fn the_least_bigint_is_one_constant_with_its_minus() {
    // PostgreSQL's grammar folds the minus into the number, so the least bigint is read whole; a
    // cast binds first, and -9223372036854775808::bigint is out of range.
    let mut snail = snail_of(
        "least-bigint",
        DDL,
        &["INSERT INTO s.t (id, c) VALUES (1, -9223372036854775808), (2, 0)"],
    );
    let (b, _) = snail
        .ask("SELECT id FROM s.t WHERE c = -9223372036854775808", None)
        .unwrap();
    assert_eq!(b.num_rows(), 1);
    assert_eq!(
        one(&mut snail, "c").unwrap().as_deref(),
        Some("-9223372036854775808")
    );
    assert_eq!(
        one(&mut snail, "-9223372036854775808").unwrap().as_deref(),
        Some("-9223372036854775808")
    );
    assert_eq!(
        refused(&mut snail, "-9223372036854775808::bigint"),
        "bigint out of range"
    );
}

#[cfg(feature = "standalone")]
const FOLDS: &str =
    "CREATE SCHEMA s; CREATE TABLE s.t (id integer NOT NULL, g integer, a integer, d double precision, \
                     n numeric, b boolean, PRIMARY KEY (id));";

#[cfg(feature = "standalone")]
fn folds(name: &str) -> Snail {
    snail_of(
        name,
        FOLDS,
        &[
            "INSERT INTO s.t VALUES (1, 1, 5, 1.5, 1.25, true), (2, 1, NULL, NULL, NULL, NULL), \
           (3, 2, -3, 2.5, 3.5, false), (4, 2, 7, -1, 0.5, true), (5, 1, 2, 4, 2, true), \
           (6, 2, 2, 0.25, 7, true)",
        ],
    )
}

/// Each row of a question through a step, every value as its text.
#[cfg(feature = "standalone")]
fn rows_of(snail: &mut Snail, select: &str) -> Vec<Vec<Option<String>>> {
    let q = format!("WITH w AS (SELECT id, g, a, d, n, b FROM s.t) {select}");
    let (b, _) = snail.ask(&q, None).unwrap();
    let columns: Vec<Vec<Option<String>>> = (0..b.num_columns())
        .map(|c| {
            let a = arrow::compute::cast(b.column(c), &arrow::datatypes::DataType::Utf8).unwrap();
            let a = a.as_string::<i32>();
            (0..a.len())
                .map(|r| (!a.is_null(r)).then(|| a.value(r).to_string()))
                .collect()
        })
        .collect();
    (0..b.num_rows())
        .map(|r| columns.iter().map(|c| c[r].clone()).collect())
        .collect()
}

#[test]
#[cfg(feature = "standalone")]
fn the_aggregates_past_those_the_types_carry_fold_as_postgresql_s() {
    let mut snail = folds("further");
    // PostgreSQL 19's answers over the same rows.
    for (agg, want) in [
        ("var_samp(a)", "14.3000000000000000"),
        ("stddev_pop(n)", "2.3000000000000000"),
        ("var_pop(d)", "3.0100000000000002"),
        ("corr(d, a)", "-0.5913344961224513"),
        ("regr_slope(d, a)", "-0.30332167832167833"),
        ("bit_or(a)", "-1"),
        ("bit_xor(a)", "-1"),
        ("count(DISTINCT a)", "4"),
        ("sum(DISTINCT a)", "11"),
        ("count(*) FILTER (WHERE b)", "4"),
        ("mode() WITHIN GROUP (ORDER BY a)", "2"),
        ("percentile_cont(0.5) WITHIN GROUP (ORDER BY d)", "1.5"),
        (
            "percentile_cont(0.3) WITHIN GROUP (ORDER BY d)",
            "0.49999999999999994",
        ),
        ("percentile_disc(0.5) WITHIN GROUP (ORDER BY n)", "2"),
        ("rank(2) WITHIN GROUP (ORDER BY a)", "2"),
        (
            "cume_dist(2) WITHIN GROUP (ORDER BY a)",
            "0.5714285714285714",
        ),
        ("any_value(a)", "5"),
        ("every(b)", "false"),
    ] {
        let got = rows_of(&mut snail, &format!("SELECT ({agg})::text AS x FROM w"));
        assert_eq!(got, [[Some(want.to_string())]], "{agg}");
    }
    let e = snail
        .ask(
            "WITH w AS (SELECT id, b FROM s.t) SELECT var_pop(b) AS x FROM w WHERE id < 0",
            None,
        )
        .unwrap_err();
    assert_eq!(e.to_string(), no_function("var_pop(boolean)"));
    // Over no rows a hypothetical row ranks first.
    assert_eq!(
        rows_of(
            &mut snail,
            "SELECT (rank(3) WITHIN GROUP (ORDER BY a))::text AS x FROM w WHERE id < 0"
        ),
        [[Some("1".to_string())]]
    );
    // SELECT DISTINCT in a step, and handed to the pipeline from a question.
    assert_eq!(
        rows_of(&mut snail, "SELECT DISTINCT g FROM w ORDER BY g"),
        [[Some("1".to_string())], [Some("2".to_string())]]
    );
    let (b, _) = snail
        .ask("SELECT DISTINCT g::text AS g FROM s.t ORDER BY g", None)
        .unwrap();
    assert_eq!(b.num_rows(), 2);
}

#[test]
#[cfg(feature = "standalone")]
fn the_windows_read_their_partitions_whole_or_along_the_order() {
    let mut snail = folds("windows");
    let got = rows_of(
        &mut snail,
        "SELECT id, (ntile(2) OVER (ORDER BY id))::text AS a, (lag(a, 2, 0) OVER (ORDER BY id))::text AS b, \
         (lead(a) OVER (PARTITION BY g ORDER BY id))::text AS c, \
         (cume_dist() OVER (PARTITION BY g ORDER BY id))::text AS d, (sum(a) OVER (PARTITION BY g))::text AS e, \
         (last_value(a) OVER (ORDER BY id ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING))::text AS f, \
         (avg(d) OVER (ORDER BY id))::text AS h, (nth_value(a, 3) OVER (ORDER BY id))::text AS i FROM w ORDER BY id",
    );
    let want: Vec<Vec<Option<String>>> = [
        "1|1|0||0.3333333333333333|7|2|1.5|",
        "2|1|0|2|0.6666666666666666|7|2|1.5|",
        "3|1|5|7|0.3333333333333333|6|2|2|-3",
        "4|2||2|0.6666666666666666|6|2|1|-3",
        "5|2|-3||1|7|2|1.75|-3",
        "6|2|7||1|6|2|1.45|-3",
    ]
    .iter()
    .map(|l| {
        l.split('|')
            .map(|v| (!v.is_empty()).then(|| v.to_string()))
            .collect()
    })
    .collect();
    let got: Vec<Vec<Option<String>>> = got
        .into_iter()
        .map(|mut r| {
            r[0] = r[0].take().or(Some(String::new()));
            r
        })
        .collect();
    assert_eq!(got.len(), want.len());
    for (g, w) in got.iter().zip(&want) {
        assert_eq!(g[1..], w[1..], "row {:?}", w[0]);
    }
    // A float's running sum, folded as the rows come.
    assert_eq!(
        rows_of(
            &mut snail,
            "SELECT id, (sum(d) OVER (ORDER BY id))::text AS x FROM w ORDER BY id"
        )
        .into_iter()
        .map(|r| r[1].clone().unwrap())
        .collect::<Vec<_>>(),
        ["1.5", "1.5", "4", "3", "7", "7.25"]
    );
    let e = snail
        .ask(
            "WITH w AS (SELECT id, a FROM s.t) SELECT ntile(0) OVER (ORDER BY id) AS x FROM w",
            None,
        )
        .unwrap_err();
    assert_eq!(e.to_string(), "argument of ntile must be greater than zero");
}

#[test]
#[cfg(feature = "standalone")]
fn the_functions_of_strings_answer_as_postgresql_s() {
    let mut snail = numbers("strings");
    // PostgreSQL 19's answers.
    for (expr, want) in [
        (
            "format('%2$s %1$s|%-4s|%*s|%L|%I', 'a', 'b', 3, 'x', 'it''s', 'Foo')",
            "b a|b   |  x|'it''s'|\"Foo\"",
        ),
        ("quote_ident('user')", "\"user\""),
        ("quote_ident('abs')", "abs"),
        ("quote_literal(E'a\\\\b')", "E'a\\\\b'"),
        ("lpad('hi', 6, 'xy')", "xyxyhi"),
        ("rpad('hi', 1)", "h"),
        ("split_part('a,b,c', ',', -2)", "b"),
        ("translate('abcdef', 'abc', 'xy')", "xydef"),
        ("initcap('hello wORLD-foo 1st')", "Hello World-Foo 1st"),
        ("overlay('Txxxxas' placing 'hom' from 2 for 4)", "Thomas"),
        ("substring('Thomas' from 2 for 3)", "hom"),
        ("position('om' in 'Thomas')", "3"),
        ("trim(both 'x' from 'xxabcxx')", "abc"),
        ("unistr('\\0041\\+01F600')", "A😀"),
        ("md5('abc')", "900150983cd24fb0d6963f7d28e17f72"),
        (
            "encode(sha256('abc'::bytea), 'base64')",
            "ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=",
        ),
        ("crc32c('abc'::bytea)", "910901175"),
        ("concat('a', NULL, 1, true)", "a1t"),
        ("concat_ws('-', 'a', NULL, 'b')", "a-b"),
        ("chr(128512)", "😀"),
        ("left('abcde', -2)", "abc"),
        ("reverse('é漢字')", "字漢é"),
    ] {
        assert_eq!(
            one(&mut snail, expr).unwrap().as_deref(),
            Some(want),
            "{expr}"
        );
    }
    assert_eq!(
        refused(&mut snail, "format('%z', 1)"),
        "unrecognized format() type specifier \"z\""
    );
    assert_eq!(
        refused(&mut snail, "split_part('a', ',', 0)"),
        "field position must not be zero"
    );
    let mut folded = folds("string-agg");
    assert_eq!(
        rows_of(
            &mut folded,
            "SELECT string_agg(a::text, ',' ORDER BY a DESC) AS x FROM w"
        ),
        [[Some("7,5,2,2,-3".to_string())]]
    );
}

#[test]
#[cfg(feature = "standalone")]
fn the_formatting_functions_write_and_read_as_postgresql_s() {
    let mut snail = numbers("formatting");
    for (expr, want) in [
        ("to_char(1234.5, 'FM9,999.00')", "1,234.50"),
        (
            "to_char('2024-02-29 13:05:09'::timestamp, 'Dy DD Mon YYYY HH12:MI:SS PM')",
            "Thu 29 Feb 2024 01:05:09 PM",
        ),
        ("to_char(interval '25 hours 3 minutes', 'HH24:MI')", "25:03"),
        ("to_number('1,234.5-', '9G999D9S')", "-1234.5"),
        ("to_date('29 02 2024', 'DD MM YYYY')", "2024-02-29"),
        (
            "to_timestamp('2024-02-29 13:05', 'YYYY-MM-DD HH24:MI')",
            "2024-02-29 13:05:00+00",
        ),
        ("to_char(42, 'FM999th')", "42nd"),
    ] {
        assert_eq!(
            one(&mut snail, expr).unwrap().as_deref(),
            Some(want),
            "{expr}"
        );
    }
}

#[cfg(feature = "standalone")]
/// The texts initcap and casefold are asked of under each collation.
const CASED: [&str; 7] = [
    "hello wORLD-foo 1st",
    "ǆemal ǅ ǲ straße ΣΑΣ ὈΔΥΣΣΕΎΣ",
    "ijssel İstanbul ıi",
    "ŉ ǰ ﬀ ﬃx",
    "٣abc ३x 2nd",
    "o'neil x.y_z",
    "ΌΣΟΣ σ",
];

#[cfg(feature = "standalone")]
/// initcap and casefold of each of `CASED` under each collation named, against PostgreSQL 19's.
fn cased_under(name: &str, want: &[(&str, &str, [&str; 7])]) {
    let values: Vec<String> = CASED
        .iter()
        .enumerate()
        .map(|(i, v)| format!("({}, '{}')", i + 1, v.replace('\'', "''")))
        .collect();
    let insert = format!("INSERT INTO s.t VALUES {}", values.join(", "));
    let mut snail = snail_of(
        name,
        "CREATE SCHEMA s; CREATE TABLE s.t (id integer NOT NULL, v text, PRIMARY KEY (id));",
        &[&insert],
    );
    for (collation, f, rows) in want {
        let q = format!(
            "WITH t AS (SELECT id, v FROM s.t) SELECT id, {f}(v COLLATE \"{collation}\") AS x FROM t \
             ORDER BY id"
        );
        let (b, _) = snail.ask(&q, None).unwrap();
        let got = texts(&b, 1);
        let want: Vec<Option<String>> = rows.iter().map(|r| Some(r.to_string())).collect();
        assert_eq!(got, want, "{f} under {collation}");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn initcap_and_casefold_map_case_under_each_collation_s_own_rules() {
    // PostgreSQL 19's answers.
    cased_under(
        "cased",
        &[
            (
                "C",
                "initcap",
                [
                    "Hello World-Foo 1st",
                    "ǆEmal ǅ ǲ StraßE ΣΑΣ ὈΔΥΣΣΕΎΣ",
                    "Ijssel İStanbul ıI",
                    "ŉ ǰ ﬀ ﬃX",
                    "٣Abc ३X 2nd",
                    "O'Neil X.Y_Z",
                    "ΌΣΟΣ σ",
                ],
            ),
            (
                "C",
                "casefold",
                [
                    "hello world-foo 1st",
                    "ǆemal ǅ ǲ straße ΣΑΣ ὈΔΥΣΣΕΎΣ",
                    "ijssel İstanbul ıi",
                    "ŉ ǰ ﬀ ﬃx",
                    "٣abc ३x 2nd",
                    "o'neil x.y_z",
                    "ΌΣΟΣ σ",
                ],
            ),
            (
                "ucs_basic",
                "initcap",
                [
                    "Hello World-Foo 1st",
                    "ǆEmal ǅ ǲ StraßE ΣΑΣ ὈΔΥΣΣΕΎΣ",
                    "Ijssel İStanbul ıI",
                    "ŉ ǰ ﬀ ﬃX",
                    "٣Abc ३X 2nd",
                    "O'Neil X.Y_Z",
                    "ΌΣΟΣ σ",
                ],
            ),
            (
                "ucs_basic",
                "casefold",
                [
                    "hello world-foo 1st",
                    "ǆemal ǅ ǲ straße ΣΑΣ ὈΔΥΣΣΕΎΣ",
                    "ijssel İstanbul ıi",
                    "ŉ ǰ ﬀ ﬃx",
                    "٣abc ३x 2nd",
                    "o'neil x.y_z",
                    "ΌΣΟΣ σ",
                ],
            ),
            (
                "pg_c_utf8",
                "initcap",
                [
                    "Hello World-Foo 1st",
                    "Ǆemal Ǆ Ǳ Straße Σασ Ὀδυσσεύσ",
                    "Ijssel İstanbul Ii",
                    "ŉ ǰ ﬀ ﬃx",
                    "٣Abc ३X 2nd",
                    "O'Neil X.Y_Z",
                    "Όσοσ Σ",
                ],
            ),
            (
                "pg_c_utf8",
                "casefold",
                [
                    "hello world-foo 1st",
                    "ǆemal ǆ ǳ straße σασ ὀδυσσεύσ",
                    "ijssel İstanbul ıi",
                    "ŉ ǰ ﬀ ﬃx",
                    "٣abc ३x 2nd",
                    "o'neil x.y_z",
                    "όσοσ σ",
                ],
            ),
            (
                "pg_unicode_fast",
                "initcap",
                [
                    "Hello World-Foo 1st",
                    "ǅemal ǅ ǲ Straße Σας Ὀδυσσεύς",
                    "Ijssel İstanbul Ii",
                    "ʼN J̌ Ff Ffix",
                    "٣abc ३x 2nd",
                    "O'Neil X.Y_Z",
                    "Όσος Σ",
                ],
            ),
            (
                "pg_unicode_fast",
                "casefold",
                [
                    "hello world-foo 1st",
                    "ǆemal ǆ ǳ strasse σασ ὀδυσσεύσ",
                    "ijssel i̇stanbul ıi",
                    "ʼn ǰ ff ffix",
                    "٣abc ३x 2nd",
                    "o'neil x.y_z",
                    "όσοσ σ",
                ],
            ),
            (
                "C.utf8",
                "initcap",
                [
                    "Hello World-Foo 1st",
                    "Ǆemal Ǆ Ǳ Straße Σασ Ὀδυσσεύσ",
                    "Ijssel İstanbul Ii",
                    "ŉ ǰ ﬀ ﬃx",
                    "٣abc ३x 2nd",
                    "O'Neil X.Y_Z",
                    "Όσοσ Σ",
                ],
            ),
        ],
    );
}

#[cfg(feature = "standalone")]
/// Texts with combining marks out of order, in order and blocked, Hangul jamo and syllables,
/// compatibility forms, singletons, exclusions and the quick check's MAYBE: each in NFC, NFD, NFKC
/// and NFKD, and whether it is in each, PostgreSQL 18.6's answers.
const NORMALIZED: [(&str, [&str; 4], [bool; 4]); 33] = [
    ("a\u{301}", ["\u{e1}", "a\u{301}", "\u{e1}", "a\u{301}"], [false, true, false, true]),
    ("\u{e1}", ["\u{e1}", "a\u{301}", "\u{e1}", "a\u{301}"], [true, false, true, false]),
    ("\u{212b}", ["\u{c5}", "A\u{30a}", "\u{c5}", "A\u{30a}"], [false, false, false, false]),
    ("\u{1e9b}\u{323}", ["\u{1e9b}\u{323}", "\u{17f}\u{323}\u{307}", "\u{1e69}", "s\u{323}\u{307}"], [true, false, false, false]),
    ("\u{fb01}", ["\u{fb01}", "\u{fb01}", "fi", "fi"], [true, true, false, false]),
    ("\u{d55c}", ["\u{d55c}", "\u{1112}\u{1161}\u{11ab}", "\u{d55c}", "\u{1112}\u{1161}\u{11ab}"], [true, false, true, false]),
    ("\u{1112}\u{1161}\u{11ab}", ["\u{d55c}", "\u{1112}\u{1161}\u{11ab}", "\u{d55c}", "\u{1112}\u{1161}\u{11ab}"], [false, true, false, true]),
    ("\u{1112}\u{1161}", ["\u{d558}", "\u{1112}\u{1161}", "\u{d558}", "\u{1112}\u{1161}"], [false, true, false, true]),
    ("\u{ac00}\u{11a7}", ["\u{ac00}\u{11a7}", "\u{1100}\u{1161}\u{11a7}", "\u{ac00}\u{11a7}", "\u{1100}\u{1161}\u{11a7}"], [true, false, true, false]),
    ("\u{ac00}\u{11a8}", ["\u{ac01}", "\u{1100}\u{1161}\u{11a8}", "\u{ac01}", "\u{1100}\u{1161}\u{11a8}"], [false, false, false, false]),
    ("a\u{302}\u{323}", ["\u{1ead}", "a\u{323}\u{302}", "\u{1ead}", "a\u{323}\u{302}"], [false, false, false, false]),
    ("\u{1e0b}\u{323}", ["\u{1e0d}\u{307}", "d\u{323}\u{307}", "\u{1e0d}\u{307}", "d\u{323}\u{307}"], [false, false, false, false]),
    ("q\u{307}\u{323}", ["q\u{323}\u{307}", "q\u{323}\u{307}", "q\u{323}\u{307}", "q\u{323}\u{307}"], [false, false, false, false]),
    ("\u{2126}", ["\u{3a9}", "\u{3a9}", "\u{3a9}", "\u{3a9}"], [false, false, false, false]),
    ("\u{344}", ["\u{308}\u{301}", "\u{308}\u{301}", "\u{308}\u{301}", "\u{308}\u{301}"], [false, false, false, false]),
    ("\u{958}", ["\u{915}\u{93c}", "\u{915}\u{93c}", "\u{915}\u{93c}", "\u{915}\u{93c}"], [false, false, false, false]),
    ("\u{2460}", ["\u{2460}", "\u{2460}", "1", "1"], [true, true, false, false]),
    ("\u{3300}", ["\u{3300}", "\u{3300}", "\u{30a2}\u{30d1}\u{30fc}\u{30c8}", "\u{30a2}\u{30cf}\u{309a}\u{30fc}\u{30c8}"], [true, true, false, false]),
    (
        "\u{fdfa}",
        [
            "\u{fdfa}",
            "\u{fdfa}",
            "\u{635}\u{644}\u{649} \u{627}\u{644}\u{644}\u{647} \u{639}\u{644}\u{64a}\u{647} \u{648}\u{633}\u{644}\u{645}",
            "\u{635}\u{644}\u{649} \u{627}\u{644}\u{644}\u{647} \u{639}\u{644}\u{64a}\u{647} \u{648}\u{633}\u{644}\u{645}",
        ],
        [true, true, false, false],
    ),
    ("e\u{301}\u{301}", ["\u{e9}\u{301}", "e\u{301}\u{301}", "\u{e9}\u{301}", "e\u{301}\u{301}"], [false, true, false, true]),
    ("\u{1100}\u{1161}\u{11a8}x", ["\u{ac01}x", "\u{1100}\u{1161}\u{11a8}x", "\u{ac01}x", "\u{1100}\u{1161}\u{11a8}x"], [false, true, false, true]),
    ("", ["", "", "", ""], [true, true, true, true]),
    ("abc", ["abc", "abc", "abc", "abc"], [true, true, true, true]),
    ("\u{1f600}", ["\u{1f600}", "\u{1f600}", "\u{1f600}", "\u{1f600}"], [true, true, true, true]),
    ("\u{f73}", ["\u{f71}\u{f72}", "\u{f71}\u{f72}", "\u{f71}\u{f72}", "\u{f71}\u{f72}"], [false, false, false, false]),
    ("\u{2000}", ["\u{2002}", "\u{2002}", " ", " "], [false, false, false, false]),
    ("x\u{301}", ["x\u{301}", "x\u{301}", "x\u{301}", "x\u{301}"], [true, true, true, true]),
    ("\u{1161}", ["\u{1161}", "\u{1161}", "\u{1161}", "\u{1161}"], [true, true, true, true]),
    ("\u{301}a", ["\u{301}a", "\u{301}a", "\u{301}a", "\u{301}a"], [true, true, true, true]),
    ("\u{c5}\u{301}\u{327}", ["\u{1fa}\u{327}", "A\u{327}\u{30a}\u{301}", "\u{1fa}\u{327}", "A\u{327}\u{30a}\u{301}"], [false, false, false, false]),
    ("a\u{315}\u{316}", ["a\u{316}\u{315}", "a\u{316}\u{315}", "a\u{316}\u{315}", "a\u{316}\u{315}"], [false, false, false, false]),
    ("a\u{316}\u{315}", ["a\u{316}\u{315}", "a\u{316}\u{315}", "a\u{316}\u{315}", "a\u{316}\u{315}"], [true, true, true, true]),
    ("a\u{305}\u{301}", ["a\u{305}\u{301}", "a\u{305}\u{301}", "a\u{305}\u{301}", "a\u{305}\u{301}"], [true, true, true, true]),
];

#[test]
#[cfg(feature = "standalone")]
fn normalize_and_is_normalized_answer_in_every_form_as_18_6_s_tables_give_it() {
    let mut snail = numbers("normalized");
    let truth = |b: bool| Some(if b { "true" } else { "false" });
    for (text, normal, is) in NORMALIZED {
        let text = format!("'{text}'");
        for (k, form) in ["NFC", "NFD", "NFKC", "NFKD"].into_iter().enumerate() {
            for call in [
                format!("normalize({text}, {form})"),
                format!("pg_catalog.normalize({text}, '{form}')"),
            ] {
                assert_eq!(
                    one(&mut snail, &call).unwrap().as_deref(),
                    Some(normal[k]),
                    "{call}"
                );
            }
            for call in [
                format!("{text} IS {form} NORMALIZED"),
                format!("is_normalized({text}, '{}')", form.to_lowercase()),
            ] {
                assert_eq!(
                    one(&mut snail, &call).unwrap().as_deref(),
                    truth(is[k]),
                    "{call}"
                );
            }
            let not = format!("{text} IS NOT {form} NORMALIZED");
            assert_eq!(
                one(&mut snail, &not).unwrap().as_deref(),
                truth(!is[k]),
                "{not}"
            );
        }
        // NFC where no form is named.
        assert_eq!(
            one(&mut snail, &format!("normalize({text})"))
                .unwrap()
                .as_deref(),
            Some(normal[0])
        );
        assert_eq!(
            one(&mut snail, &format!("{text} IS NORMALIZED"))
                .unwrap()
                .as_deref(),
            truth(is[0])
        );
        assert_eq!(
            one(&mut snail, &format!("is_normalized({text})"))
                .unwrap()
                .as_deref(),
            truth(is[0])
        );
    }
    // A string's cast to text, a bpchar's blanks trimmed; a NULL NULL.
    for (expr, want) in [
        ("normalize('a\u{301} '::char(3)) || '|'", Some("\u{e1}|")),
        ("'a\u{301}'::varchar(5) IS NFD NORMALIZED", Some("true")),
        ("'a'::\"char\" IS NORMALIZED", Some("true")),
        ("'ab'::name IS NFKC NORMALIZED", Some("true")),
        ("normalize(NULL, NFD)", None),
        ("NULL::text IS NOT NORMALIZED", None),
        ("pg_catalog.normalize('a', NULL)", None),
    ] {
        assert_eq!(one(&mut snail, expr).unwrap().as_deref(), want, "{expr}");
    }
    // NORMALIZE(…) names pg_catalog's, its form a keyword; IS NORMALIZED alike.
    for (expr, said) in [
        (
            "pg_catalog.normalize('a', 'xyz')",
            "invalid normalization form: xyz".to_string(),
        ),
        (
            "pg_catalog.is_normalized('a', '')",
            "invalid normalization form: ".to_string(),
        ),
        ("normalize(1)", no_function("pg_catalog.normalize(integer)")),
        (
            "normalize(1::bigint, NFKD)",
            no_function("pg_catalog.normalize(bigint, unknown)"),
        ),
        ("is_normalized(1)", no_function("is_normalized(integer)")),
        (
            "1 IS NFD NORMALIZED",
            no_function("pg_catalog.is_normalized(integer, unknown)"),
        ),
        (
            "ARRAY['a'] IS NORMALIZED",
            no_function("pg_catalog.is_normalized(text[])"),
        ),
        (
            "normalize('a', 'NFC')",
            "syntax error at or near \"'NFC'\"".to_string(),
        ),
        (
            "normalize('a', x)",
            "syntax error at or near \"x\"".to_string(),
        ),
        (
            "normalize('a', \"NFC\")",
            "syntax error at or near \"\"NFC\"\"".to_string(),
        ),
        (
            "normalize('a', NFC, 1)",
            "syntax error at or near \",\"".to_string(),
        ),
        (
            "normalize('a', NFC + 1)",
            "syntax error at or near \"+\"".to_string(),
        ),
        ("normalize()", "syntax error at or near \")\"".to_string()),
        (
            "normalize(DISTINCT 'a')",
            "syntax error at or near \"DISTINCT\"".to_string(),
        ),
    ] {
        assert_eq!(refused(&mut snail, expr), said, "{expr}");
    }
    assert_eq!(
        snail
            .ask("SELECT normalize('a', NFC) OVER ()", None)
            .unwrap_err()
            .to_string(),
        "syntax error at or near \"OVER\""
    );
    // Named as 18.6 names them: the function's name, and a NOT's none.
    let (b, _) = snail
        .ask(
            "SELECT normalize('a', NFC), 'x' IS NORMALIZED, 'x' IS NOT NFD NORMALIZED, \
             is_normalized('x'), pg_catalog.normalize('a', 'nfkd')",
            None,
        )
        .unwrap();
    let names: Vec<&str> = b
        .schema_ref()
        .fields()
        .iter()
        .map(|f| f.name().as_str())
        .collect();
    assert_eq!(
        names,
        [
            "normalize",
            "is_normalized",
            "?column?",
            "is_normalized",
            "normalize"
        ]
    );
    // A CHECK, a DEFAULT and a generated column read them as a question does.
    let mut snail = snail_of(
        "normalized-check",
        "CREATE SCHEMA s; CREATE TABLE s.t (id integer PRIMARY KEY, t text CHECK (t IS NFC NORMALIZED), \
         u text DEFAULT normalize('\u{fb01}', NFKC), w boolean GENERATED ALWAYS AS (t IS NOT NFD NORMALIZED) STORED);",
        &["INSERT INTO s.t (id, t) VALUES (1, '\u{e1}')"],
    );
    assert_eq!(
        snail.execute("INSERT INTO s.t (id, t) VALUES (2, 'a\u{301}')").unwrap_err().to_string(),
        "new row for relation \"t\" violates check constraint \"t_t_check\"\nDETAIL:  Failing row contains (2, a\u{301}, fi, f)."
    );
    let (b, _) = snail
        .ask("SELECT id, t, u, w::text FROM s.t", None)
        .unwrap();
    assert_eq!(
        (texts(&b, 1), texts(&b, 2), texts(&b, 3)),
        (
            vec![Some("\u{e1}".to_string())],
            vec![Some("fi".to_string())],
            vec![Some("true".to_string())]
        )
    );
}

#[test]
#[cfg(feature = "standalone")]
fn a_normalize_call_s_syntax_error_names_the_token_where_postgresql_s_grammar_stops() {
    let mut snail = numbers("normalize-stops");
    // 18.6's words: the token as the statement writes it, where its grammar stops reading
    // `NORMALIZE ( a_expr [, form] )`.
    for (call, near) in [
        ("normalize('a', null)", "null"),
        ("normalize('a', nfc and true)", "and"),
        ("normalize('a', array[1])", "array"),
        ("normalize('a', interval '1 day')", "interval"),
        ("normalize('a', case when true then 1 end)", "case"),
        ("normalize('a') over ()", "over"),
        ("normalize('a', NFC) filter (where true)", "filter"),
        ("normalize('a', nfc) within group (order by 1)", "within"),
        ("normalize(distinct 'a')", "distinct"),
        ("normalize(all 'a')", "all"),
        // O45: a query in no parentheses, at its first word.
        ("normalize(select 1)", "select"),
        ("normalize(SELECT 1)", "SELECT"),
        ("normalize(with x as (select 1) select 1)", "with"),
        ("normalize('a' order by 1)", "order"),
        ("normalize('a', nfc order by 1)", "order"),
        ("normalize(a => 'x')", "=>"),
        ("normalize(a := 'x')", ":="),
        ("normalize('a', E'NFC')", "E'NFC'"),
        ("normalize('a',   'NFC' )", "'NFC'"),
        ("normalize('a', \"NFC\")", "\"NFC\""),
        ("normalize('a', NFC, 1)", ","),
        ("normalize('a', nfc::text)", "::"),
        ("normalize('a', -1)", "-"),
        ("normalize('a', not x)", "not"),
        ("normalize('a', $$NFC$$)", "$$NFC$$"),
        ("normalize()", ")"),
        ("normalize('a', nfc) ignore nulls", "nulls"),
        ("normalize('a', nfd /* c */ , 1)", ","),
        ("normalize('a', 'NFC' || 'x')", "'NFC'"),
    ] {
        assert_eq!(
            snail.ask(&format!("SELECT {call}"), None).unwrap_err().to_string(),
            format!("syntax error at or near \"{near}\""),
            "{call}"
        );
    }
    // Read whole: the form's keyword in any case, after a comment, and a call beside it stopping.
    let (b, _) = snail.ask("SELECT normalize('a', nFc), NORMALIZE('a', Nfkd) IS NFKD normalized", None).unwrap();
    assert_eq!(b.num_rows(), 1);
    assert_eq!(
        snail
            .ask("SELECT normalize('a',\n   /* c */ nfd   ) , normalize('b', x)", None)
            .unwrap_err()
            .to_string(),
        "syntax error at or near \"x\""
    );
}

#[test]
#[cfg(all(feature = "standalone", feature = "collations"))]
fn initcap_and_casefold_map_case_under_each_library_collation() {
    // PostgreSQL 19's answers.
    cased_under(
        "cased-library",
        &[
            (
                "C.utf8",
                "casefold",
                [
                    "hello world-foo 1st",
                    "ǆemal ǆ ǳ straße σασ ὀδυσσεύσ",
                    "ijssel istanbul ıi",
                    "ŉ ǰ ﬀ ﬃx",
                    "٣abc ३x 2nd",
                    "o'neil x.y_z",
                    "όσοσ σ",
                ],
            ),
            (
                "en-x-icu",
                "initcap",
                [
                    "Hello World-Foo 1st",
                    "ǅemal ǅ ǲ Straße Σας Ὀδυσσεύς",
                    "Ijssel İstanbul Ii",
                    "ʼN J̌ Ff Ffix",
                    "٣abc ३x 2nd",
                    "O'neil X.y_z",
                    "Όσος Σ",
                ],
            ),
            (
                "en-x-icu",
                "casefold",
                [
                    "hello world-foo 1st",
                    "ǆemal ǆ ǳ strasse σασ ὀδυσσεύσ",
                    "ijssel i̇stanbul ıi",
                    "ʼn ǰ ff ffix",
                    "٣abc ३x 2nd",
                    "o'neil x.y_z",
                    "όσοσ σ",
                ],
            ),
            (
                "nl-x-icu",
                "initcap",
                [
                    "Hello World-Foo 1st",
                    "ǅemal ǅ ǲ Straße Σας Ὀδυσσεύς",
                    "IJssel İstanbul Ii",
                    "ʼN J̌ Ff Ffix",
                    "٣abc ३x 2nd",
                    "O'neil X.y_z",
                    "Όσος Σ",
                ],
            ),
            (
                "nl-x-icu",
                "casefold",
                [
                    "hello world-foo 1st",
                    "ǆemal ǆ ǳ strasse σασ ὀδυσσεύσ",
                    "ijssel i̇stanbul ıi",
                    "ʼn ǰ ff ffix",
                    "٣abc ३x 2nd",
                    "o'neil x.y_z",
                    "όσοσ σ",
                ],
            ),
            (
                "tr-x-icu",
                "initcap",
                [
                    "Hello World-Foo 1st",
                    "ǅemal ǅ ǲ Straße Σας Ὀδυσσεύς",
                    "İjssel İstanbul Ii",
                    "ʼN J̌ Ff Ffix",
                    "٣abc ३x 2nd",
                    "O'neil X.y_z",
                    "Όσος Σ",
                ],
            ),
            (
                "tr-x-icu",
                "casefold",
                [
                    "hello world-foo 1st",
                    "ǆemal ǆ ǳ strasse σασ ὀδυσσεύσ",
                    "ijssel istanbul ıi",
                    "ʼn ǰ ff ffix",
                    "٣abc ३x 2nd",
                    "o'neil x.y_z",
                    "όσοσ σ",
                ],
            ),
            (
                "en_US.utf8",
                "initcap",
                [
                    "Hello World-Foo 1st",
                    "Ǆemal Ǆ Ǳ Straße Σασ Ὀδυσσεύσ",
                    "Ijssel İstanbul Ii",
                    "ŉ ǰ ﬀ ﬃx",
                    "٣abc ३x 2nd",
                    "O'Neil X.Y_Z",
                    "Όσοσ Σ",
                ],
            ),
            (
                "en_US.utf8",
                "casefold",
                [
                    "hello world-foo 1st",
                    "ǆemal ǆ ǳ straße σασ ὀδυσσεύσ",
                    "ijssel istanbul ıi",
                    "ŉ ǰ ﬀ ﬃx",
                    "٣abc ३x 2nd",
                    "o'neil x.y_z",
                    "όσοσ σ",
                ],
            ),
        ],
    );
}

#[test]
#[cfg(all(feature = "standalone", feature = "collations"))]
fn a_substring_search_under_a_nondeterministic_collation_is_refused() {
    let mut snail = snail_of(
        "nondeterministic",
        "CREATE SCHEMA s; CREATE COLLATION s.ci (provider = icu, locale = 'und-u-ks-level2', \
         deterministic = false); \
         CREATE TABLE s.t (id integer NOT NULL, v text COLLATE s.ci, PRIMARY KEY (id));",
        &["INSERT INTO s.t VALUES (1, 'xABC')"],
    );
    let ask = |snail: &mut Snail, e: &str| {
        let q = format!("WITH t AS (SELECT id, v FROM s.t) SELECT ({e})::text AS x FROM t");
        snail.ask(&q, None).map(|(b, _)| texts(&b, 0).remove(0))
    };
    // PostgreSQL 19's own refusal.
    assert_eq!(
        ask(&mut snail, "starts_with(v, 'x')")
            .unwrap_err()
            .to_string(),
        "nondeterministic collations are not supported for substring searches"
    );
    for (e, name) in [
        ("strpos(v, 'b')", "strpos"),
        ("position('b' IN v)", "position"),
        ("replace(v, 'b', 'X')", "replace"),
        ("split_part(v, 'b', 2)", "split_part"),
    ] {
        assert_eq!(
            ask(&mut snail, e).unwrap_err().to_string(),
            format!("{name} under a nondeterministic collation is not read yet"),
            "{e}"
        );
    }
    // Under a deterministic collation the search reads, the one either argument names: PostgreSQL
    // 19's answers.
    for e in [
        "strpos(v COLLATE \"C\", 'B')",
        "strpos(v, 'B' COLLATE \"C\")",
        "position(('B' COLLATE \"C\") IN v)",
        "position('B' IN (v COLLATE \"C\"))",
    ] {
        assert_eq!(ask(&mut snail, e).unwrap().as_deref(), Some("3"), "{e}");
    }
}

#[test]
#[cfg(all(feature = "standalone", feature = "collations"))]
fn the_aggregates_and_windows_compare_strings_under_their_collation() {
    let mut snail = snail_of(
        "collated-folds",
        "CREATE SCHEMA s; CREATE COLLATION s.ci (provider = icu, locale = 'und-u-ks-level2', \
         deterministic = false); \
         CREATE TABLE s.t (id integer NOT NULL, v text COLLATE s.ci, w text COLLATE \"en-x-icu\", \
         PRIMARY KEY (id));",
        &[
            "INSERT INTO s.t VALUES (1, 'a', 'b'), (2, 'A', 'B'), (3, 'b', 'a'), (4, 'B', 'A'), \
           (5, 'ab', '_c'), (6, 'AB', 'C'), (7, 'c', 'c')",
        ],
    );
    let mut rows = |select: &str| -> Vec<Vec<Option<String>>> {
        let q = format!("WITH t AS (SELECT id, v, w FROM s.t) {select}");
        let (b, _) = snail.ask(&q, None).unwrap();
        (0..b.num_rows())
            .map(|r| {
                (0..b.num_columns())
                    .map(|c| {
                        let a =
                            arrow::compute::cast(b.column(c), &arrow::datatypes::DataType::Utf8)
                                .unwrap();
                        let a = a.as_string::<i32>();
                        (!a.is_null(r)).then(|| a.value(r).to_string())
                    })
                    .collect()
            })
            .collect()
    };
    let s = |x: &str| Some(x.to_string());
    // PostgreSQL 19's answers.
    assert_eq!(
        rows(
            "SELECT count(DISTINCT v)::text AS a, count(DISTINCT w)::text AS b, \
             string_agg(w, ',' ORDER BY w) AS c, string_agg(v, ',' ORDER BY v DESC, id) AS d, \
             percentile_disc(0.5) WITHIN GROUP (ORDER BY w) AS e, \
             string_agg(DISTINCT w, ',') AS f FROM t"
        ),
        [[
            s("4"),
            s("7"),
            s("_c,a,A,b,B,c,C"),
            s("c,b,B,ab,AB,a,A"),
            s("b"),
            s("_c,a,A,b,B,c,C")
        ]]
    );
    let counts: Vec<Option<String>> =
        rows("SELECT id, (count(*) OVER (PARTITION BY v))::text AS c FROM t ORDER BY id")
            .into_iter()
            .map(|r| r[1].clone())
            .collect();
    assert_eq!(counts, ["2", "2", "2", "2", "2", "2", "1"].map(s));
    // A partition read whole, and one read along the order a row at a time.
    for f in ["rank()", "row_number()"] {
        let ranks: Vec<Option<String>> = rows(&format!(
            "SELECT id, ({f} OVER (PARTITION BY v ORDER BY id))::text AS c FROM t ORDER BY id"
        ))
        .into_iter()
        .map(|r| r[1].clone())
        .collect();
        assert_eq!(ranks, ["1", "2", "1", "2", "1", "2", "1"].map(s), "{f}");
    }
}

#[test]
#[cfg(feature = "standalone")]
fn an_integer_cast_is_held_to_its_type_s_range() {
    let mut snail = numbers("cast-range");
    // PostgreSQL 19's answers.
    for (expr, refusal) in [
        ("134217726::smallint", "smallint out of range"),
        ("a::smallint", "smallint out of range"),
        ("c::integer", "integer out of range"),
        ("99999.5::int2", "smallint out of range"),
        (
            "'99999'::int2",
            "value \"99999\" is out of range for type smallint",
        ),
        (
            "((('{\"a\":99999}')::jsonb)->'a')::int2",
            "smallint out of range",
        ),
    ] {
        assert_eq!(refused(&mut snail, expr), refusal, "{expr}");
    }
    assert_eq!(
        one(&mut snail, "32767::int2").unwrap().as_deref(),
        Some("32767")
    );
}

#[test]
#[cfg(feature = "standalone")]
fn a_type_s_keyword_unquoted_names_no_function() {
    let mut snail = numbers("type-keyword");
    let e = refused(&mut snail, "timestamp('2024-01-01'::date, '00:00'::time)");
    assert!(e.contains("syntax error"), "{e}");
    assert_eq!(
        one(
            &mut snail,
            "\"timestamp\"('2024-01-01'::date, '00:00'::time)"
        )
        .unwrap()
        .as_deref(),
        Some("2024-01-01 00:00:00")
    );
}

#[test]
#[cfg(feature = "standalone")]
fn a_plain_function_s_aggregate_clauses_and_a_value_function_s_parentheses_are_refused_as_18_6_s() {
    // As 18.6 answered (2026-12-14, `tmp/wrong39f/t442.probe`).
    let mut snail = numbers("plain-clauses");
    let no = |call: &str| no_function(call);
    let near = |w: &str| format!("syntax error at or near \"{w}\"");
    let plain = |clause: &str, name: &str| format!("{clause} specified, but {name} is not an aggregate function");
    for (sql, code, words) in [
        ("SELECT concat('a' ORDER BY 1)", "42809", plain("ORDER BY", "concat")),
        ("SELECT pg_catalog.concat(VARIADIC ARRAY['a', 'b'] ORDER BY 1)", "42809", plain("ORDER BY", "pg_catalog.concat")),
        ("SELECT upper(DISTINCT 'a' ORDER BY 1) FILTER (WHERE true) OVER ()", "42809", plain("DISTINCT", "upper")),
        ("SELECT upper('a' ORDER BY 1) FILTER (WHERE true)", "42809", plain("ORDER BY", "upper")),
        ("SELECT now() FILTER (WHERE true)", "42809", plain("FILTER", "now")),
        ("SELECT concat('a') WITHIN GROUP (ORDER BY 1)", "42809", plain("WITHIN GROUP", "concat")),
        ("SELECT upper('a') WITHIN GROUP (ORDER BY 1)", "42883", no("upper(unknown, integer)")),
        (
            "SELECT pg_catalog.upper('a') OVER ()",
            "42809",
            "OVER specified, but pg_catalog.upper is not a window function nor an aggregate function".into(),
        ),
        ("SELECT now(*)", "42809", "now(*) specified, but now is not an aggregate function".into()),
        ("SELECT concat(*)", "42883", no("concat()")),
        ("SELECT int4(1 ORDER BY 1)", "42809", plain("ORDER BY", "int4")),
        ("SELECT generate_series(1, 2 ORDER BY 1)", "42809", plain("ORDER BY", "generate_series")),
        ("SELECT upper(1 ORDER BY 1)", "42883", no("upper(integer)")),
        ("SELECT id FROM s.t WHERE length(a::text ORDER BY 1) > 0", "42809", plain("ORDER BY", "length")),
        ("SELECT sum(length(a::text ORDER BY a)) FROM s.t", "42809", plain("ORDER BY", "length")),
        (
            "SELECT lag(a ORDER BY a) OVER () FROM s.t",
            "0A000",
            "aggregate ORDER BY is not implemented for window functions".into(),
        ),
        ("SELECT lag(DISTINCT a) OVER () FROM s.t", "0A000", "DISTINCT is not implemented for window functions".into()),
        ("SELECT coalesce(DISTINCT 1)", "42601", near("DISTINCT")),
        ("SELECT greatest(1, 2 order by 1)", "42601", near("order")),
        ("SELECT coalesce(1) OVER ()", "42601", near("OVER")),
        ("SELECT nullif(1, 2) FILTER (WHERE true)", "42601", near("FILTER")),
        ("SELECT least(1) WITHIN GROUP (ORDER BY 1)", "42601", near("WITHIN")),
        ("SELECT coalesce(*)", "42601", near("*")),
        ("SELECT current_date()", "42601", near("(")),
        ("SELECT * FROM current_date()", "42601", near("(")),
        ("SELECT current_timestamp()", "42601", near(")")),
        ("SELECT localtime(-1)", "42601", near("-")),
        ("SELECT current_time(1.5)", "42601", near("1.5")),
        ("SELECT localtimestamp(a) FROM s.t", "42601", near("a")),
        ("SELECT current_user()", "42601", near("(")),
        ("SELECT system_user()", "42601", near("(")),
        ("SELECT 1 WHERE current_date () IS NOT NULL", "42601", near("(")),
        ("SELECT pg_catalog.current_date()", "42883", no("pg_catalog.current_date()")),
    ] {
        let e = snail.ask(sql, None).map(|_| ()).unwrap_err();
        assert_eq!((e.sqlstate(), e.to_string()), (Some(code), words), "{sql}");
    }
    for (sql, want) in [
        ("SELECT string_agg(a::text, ',' ORDER BY a DESC) FROM s.t", "2147483647,-2147483648"),
        ("SELECT (count(ALL a) OVER ())::text FROM s.t ORDER BY id LIMIT 1", "2"),
        ("SELECT upper(ALL 'a')", "A"),
        (
            "SELECT (current_timestamp(0) = date_trunc('second', current_timestamp(0)))::text \
             || pg_typeof(localtime(3))::text",
            "truetime without time zone",
        ),
        ("SELECT pg_typeof(c)::text FROM current_time(1) c", "time with time zone"),
    ] {
        let (b, _) = snail.ask(sql, None).unwrap_or_else(|e| panic!("{sql}: {e}"));
        assert_eq!(texts(&b, 0), [Some(want.to_string())], "{sql}");
    }
}

#[cfg(feature = "standalone")]
#[test]
fn trim_substring_position_and_overlay_make_a_whole_row_and_collation_for_and_system_user_are_read() {
    // As 18.6 answered (2026-12-14, `tmp/wrong39f/t648.probe`).
    let mut snail = numbers("forms");
    let rows = |snail: &mut Snail, sql: &str| -> Vec<Option<String>> {
        let (b, _) = snail.ask(sql, None).unwrap_or_else(|e| panic!("{sql}: {e}"));
        texts(&b, 0)
    };
    for (sql, want) in [
        ("SELECT q::text FROM (SELECT trim(' a ')) q", &[Some("(a)")][..]),
        ("SELECT q::text FROM (SELECT substring('abc' FROM 2)) q", &[Some("(bc)")]),
        ("SELECT q::text FROM (SELECT position('b' IN 'abc')) q", &[Some("(2)")]),
        ("SELECT q::text FROM (SELECT overlay('abc' PLACING 'x' FROM 2)) q", &[Some("(axc)")]),
        ("SELECT q::text FROM (SELECT trim(' a '), 1 AS k) q", &[Some("(a,1)")]),
        (
            "SELECT row_to_json(q)::text FROM (SELECT trim(' a '), substring('abc' FROM 2)) q",
            &[Some("{\"btrim\":\"a\",\"substring\":\"bc\"}")],
        ),
        ("SELECT q.btrim FROM (SELECT trim(' a ')) q", &[Some("a")]),
        ("SELECT q::text FROM (SELECT trim(LEADING FROM ' a ')) q", &[Some("(\"a \")")]),
        (
            "SELECT to_jsonb(q)::text FROM (SELECT trim(TRAILING 'x' FROM 'axx'), position('a' IN 'ba')) q",
            &[Some("{\"rtrim\": \"a\", \"position\": 2}")],
        ),
        (
            "SELECT q::text FROM (SELECT substring(a::text FROM 2) FROM s.t ORDER BY id) q",
            &[Some("(147483647)"), Some("(2147483648)"), Some("()")],
        ),
        ("SELECT (q IS NULL)::text FROM (SELECT substring(a::text FROM 15) FROM s.t WHERE id = 1) q", &[Some("false")]),
        ("WITH c AS (SELECT trim(' z ')) SELECT c::text FROM c", &[Some("(z)")]),
        ("SELECT pg_typeof(q)::text FROM (SELECT trim(' a ')) q", &[Some("record")]),
        ("SELECT q::text FROM (SELECT substring('\\x0102'::bytea FROM 2)) q", &[Some("(\"\\\\x02\")")]),
        ("SELECT pg_typeof(substring('\\x0102'::bytea FROM 2))::text", &[Some("bytea")]),
        ("SELECT pg_typeof(trim(' a '))::text || pg_typeof(position('b' IN 'abc'))::text", &[Some("textinteger")]),
        ("SELECT collation for ('a')", &[None]),
        ("SELECT collation for (NULL)", &[None]),
        ("SELECT collation for ('a'::name)", &[Some("\"C\"")]),
        ("SELECT * FROM collation for ('a')", &[None]),
        ("SELECT q.pg_collation_for FROM (SELECT collation for ('a')) q", &[None]),
        ("SELECT pg_typeof(collation for ('a'))::text", &[Some("text")]),
        ("SELECT collation for (ARRAY['a'])", &[Some("\"default\"")]),
        ("SELECT collation for ((SELECT a::text FROM s.t WHERE id = 1))", &[Some("\"default\"")]),
        ("SELECT x::text FROM collation for ('b') x", &[None]),
        ("SELECT system_user", &[None]),
        ("SELECT * FROM system_user", &[None]),
        ("SELECT (system_user IS NULL)::text", &[Some("true")]),
        ("SELECT pg_typeof(system_user)::text", &[Some("text")]),
        ("SELECT q.system_user FROM (SELECT system_user) q", &[None]),
        ("SELECT system_user FROM s.t WHERE id = 1", &[None]),
        ("SELECT pg_catalog.system_user()", &[None]),
    ] {
        let want: Vec<Option<String>> = want.iter().map(|w| w.map(String::from)).collect();
        assert_eq!(rows(&mut snail, sql), want, "{sql}");
    }
    let near = |w: &str| format!("syntax error at or near \"{w}\"");
    for (sql, code, words) in [
        (
            "SELECT collation for ('a' COLLATE \"POSIX\") || collation for ('a' COLLATE \"ucs_basic\")",
            "42P21",
            "collation mismatch between explicit collations \"POSIX\" and \"ucs_basic\"".to_string(),
        ),
        ("SELECT collation for (1)", "42804", "collations are not supported by type integer".into()),
        ("SELECT collation for (a) FROM s.t", "42804", "collations are not supported by type integer".into()),
        ("SELECT collation for ('a', 'b')", "42601", near(",")),
        ("SELECT collation for 'a'", "42601", near("'a'")),
    ] {
        let e = snail.ask(sql, None).map(|_| ()).unwrap_err();
        assert_eq!((e.sqlstate(), e.to_string()), (Some(code), words), "{sql}");
    }
}

#[cfg(feature = "standalone")]
#[test]
fn a_default_calls_concat_and_concat_ws() {
    // As 18.6 answered (2026-12-14, `tmp/wrong39f/t648.probe`, `t646.probe`).
    let mut snail = numbers("concat-defaults");
    for sql in [
        "CREATE TABLE s.d1 (k integer PRIMARY KEY, a text DEFAULT concat('a', 'b'))",
        "INSERT INTO s.d1 (k) VALUES (1)",
        "ALTER TABLE s.d1 ADD COLUMN z text DEFAULT concat_ws('+', 1, 2)",
        "INSERT INTO s.d1 (k) VALUES (2)",
        "CREATE TABLE s.d3 (k integer PRIMARY KEY, b text DEFAULT concat(1, NULL, 2.5), c text DEFAULT concat_ws(',', 'p', 'q'))",
        "INSERT INTO s.d3 (k) VALUES (1)",
        "CREATE TABLE s.d6 (k integer PRIMARY KEY, a text DEFAULT concat(VARIADIC ARRAY['v', 'w']))",
        "INSERT INTO s.d6 (k) VALUES (1)",
    ] {
        snail.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    for (sql, want) in [
        ("SELECT a || z FROM s.d1 ORDER BY k", &["ab1+2", "ab1+2"][..]),
        ("SELECT b || '/' || c FROM s.d3", &["12.5/p,q"]),
        (
            "SELECT column_default FROM information_schema.columns WHERE table_name = 'd1' AND column_name = 'a'",
            &["concat('a', 'b')"],
        ),
        ("SELECT a FROM s.d6", &["vw"]),
    ] {
        let (b, _) = snail.ask(sql, None).unwrap_or_else(|e| panic!("{sql}: {e}"));
        let want: Vec<Option<String>> = want.iter().map(|w| Some(w.to_string())).collect();
        assert_eq!(texts(&b, 0), want, "{sql}");
    }
}
