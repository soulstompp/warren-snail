//! The index methods other than the B-tree: each read from its DDL as PostgreSQL 19 reads it, refused
//! in its words where PostgreSQL refuses it, and held as a strand of its own kind. A hash strand is a
//! strand on its key's B-tree order, `=` one place of it; aclitem, cid and xid, which have a hash and
//! no B-tree, on their bytes. A partial strand holds the rows its predicate admits, routed there at the
//! write, and serves a question whose conditions imply the predicate. A B-tree's or hash's key on an
//! expression, or an expression a predicate compares, is kept in a column of its own past the table's,
//! computed at each write, and a question naming the expression reads that column.

mod weather;

use arrow::array::{Array, Int32Array};
use warren_snail::catalog::Catalog;
use warren_snail::read::{BlockRow, Snail};
use warren_snail::scalars::unsigned_key;
use warren_snail::values::Values;
use warren_snail::write::Rows;
use weather::{exact, fresh, tmp, write};

/// Each statement's refusal, or None where it is taken; the schema's CREATE SCHEMA left out, which
/// no test here is about.
fn outcomes(ddl: &str) -> Vec<Option<String>> {
    Catalog::read(ddl)
        .unwrap()
        .statements
        .into_iter()
        .filter(|s| s.kind != "CREATE SCHEMA")
        .map(|s| s.refused)
        .collect()
}

#[test]
fn an_index_of_each_method_is_refused_as_postgresql_19_refuses_it() {
    let table = "CREATE SCHEMA s; CREATE TABLE s.t (id int PRIMARY KEY, r int4range, a int[], v tsvector, x xid, \
                 m money, b bit(3), c cid, g aclitem, p point, tx text, j jsonb, n inet);";
    // Each refusal as PostgreSQL 19 RC1 gave it (28819, 2026-10-31).
    let refused = [
        (
            "CREATE UNIQUE INDEX e ON s.t USING hash (x)",
            "access method \"hash\" does not support unique indexes",
        ),
        (
            "CREATE INDEX e ON s.t USING hash (x) INCLUDE (id)",
            "access method \"hash\" does not support included columns",
        ),
        (
            "CREATE INDEX e ON s.t USING hash (x, id)",
            "access method \"hash\" does not support multicolumn indexes",
        ),
        (
            "CREATE INDEX e ON s.t USING hash (m)",
            "data type money has no default operator class for access method \"hash\"",
        ),
        (
            "CREATE INDEX e ON s.t USING hash (b)",
            "data type bit has no default operator class for access method \"hash\"",
        ),
        (
            "CREATE INDEX e ON s.t USING hash (x DESC)",
            "access method \"hash\" does not support ASC/DESC options",
        ),
        (
            "CREATE INDEX e ON s.t USING hash (x ASC)",
            "access method \"hash\" does not support ASC/DESC options",
        ),
        (
            "CREATE INDEX e ON s.t USING hash (x NULLS FIRST)",
            "access method \"hash\" does not support NULLS FIRST/LAST options",
        ),
        (
            "CREATE INDEX e ON s.t USING hash (x int4_ops)",
            "operator class \"int4_ops\" does not accept data type xid",
        ),
        (
            "CREATE INDEX e ON s.t USING hash (x foo_ops)",
            "operator class \"foo_ops\" does not exist for access method \"hash\"",
        ),
        (
            "CREATE INDEX e ON s.t USING hash (x) WITH (fillfactor = 9)",
            "value 9 out of bounds for option \"fillfactor\"",
        ),
        (
            "CREATE INDEX e ON s.t USING hash (x) WITH (fillfactor = 'x')",
            "invalid value for integer option \"fillfactor\": x",
        ),
        (
            "CREATE INDEX e ON s.t USING hash (x) WITH (deduplicate_items = on)",
            "unrecognized parameter \"deduplicate_items\"",
        ),
        (
            "CREATE INDEX e ON s.t USING hash (x) WITH (fillfactor = 50, fillfactor = 60)",
            "parameter \"fillfactor\" specified more than once",
        ),
        (
            "CREATE INDEX e ON s.t USING hash (x xid_ops (siglen = 3))",
            "operator class xid_ops has no options",
        ),
        (
            "CREATE INDEX e ON s.t USING foo (x)",
            "access method \"foo\" does not exist",
        ),
        (
            "CREATE INDEX e ON s.t USING gin (v) WITH (fastupdate = maybe)",
            "invalid value for boolean option \"fastupdate\": maybe",
        ),
        (
            "CREATE INDEX e ON s.t USING gist (v tsvector_ops (siglen = 0))",
            "value 0 out of bounds for option \"siglen\"",
        ),
        (
            "CREATE INDEX e ON s.t USING brin (tx text_bloom_ops (false_positive_rate = 0.5))",
            "value 0.5 out of bounds for option \"false_positive_rate\"",
        ),
        (
            "CREATE INDEX e ON s.t USING gist (p) WITH (buffering = maybe)",
            "invalid value for enum option \"buffering\": maybe",
        ),
        (
            "CREATE INDEX e ON s.t USING spgist (tx, id)",
            "access method \"spgist\" does not support multicolumn indexes",
        ),
        (
            "CREATE INDEX e ON s.t USING gin (v) INCLUDE (id)",
            "access method \"gin\" does not support included columns",
        ),
        (
            "CREATE INDEX e ON s.t USING brin (j)",
            "data type jsonb has no default operator class for access method \"brin\"",
        ),
        (
            "CREATE INDEX e ON s.t USING brin (tx text_minmax_ops (values_per_range = 8))",
            "operator class text_minmax_ops has no options",
        ),
        (
            "CREATE INDEX e ON s.t USING gin (v tsvector_ops (siglen = 8))",
            "operator class tsvector_ops has no options",
        ),
    ];
    for (statement, why) in refused {
        let got = outcomes(&format!("{table}\n{statement};"));
        let e = got[1]
            .as_deref()
            .unwrap_or_else(|| panic!("{statement} was taken"));
        assert!(e.contains(why), "{statement}: {e}");
    }
    let got = outcomes(&format!(
        "{table}\nCREATE INDEX ok1 ON s.t USING hash (c);\nCREATE INDEX ok2 ON s.t USING hash (g);\n\
         CREATE INDEX ok3 ON s.t USING hash (tx text_pattern_ops) WITH (fillfactor = '50');\n\
         ALTER TABLE s.t CLUSTER ON ok1;"
    ));
    assert_eq!(got[1..4], [None, None, None], "{got:?}");
    assert!(
        got[4].as_deref().is_some_and(|e| e.contains(
            "cannot cluster on index \"ok1\" because access method does not support clustering"
        )),
        "{got:?}"
    );
}

#[test]
fn a_hash_index_is_read_with_its_operator_class_and_storage_as_postgresql_holds_them() {
    let reading = Catalog::read(
        "CREATE SCHEMA s; CREATE TABLE s.t (id int PRIMARY KEY, tx text, x xid, g aclitem, n cidr);\n\
         CREATE INDEX t_tx ON s.t USING hash (tx text_pattern_ops) WITH (fillfactor = '50');\n\
         CREATE INDEX t_x ON s.t USING hash (x);\n\
         CREATE INDEX t_g ON s.t USING hash (g);\n\
         CREATE INDEX t_n ON s.t USING hash (n cidr_ops);",
    )
    .unwrap();
    let t = &reading.catalog.tables[0];
    let o = |n: &str| t.order(n).unwrap();
    assert_eq!(o("t_tx").method.name(), "hash");
    assert_eq!(o("t_tx").opclasses, ["text_pattern_ops"]);
    assert_eq!(
        o("t_tx").options,
        [("fillfactor".to_string(), "50".to_string())]
    );
    assert_eq!(o("t_x").opclasses, ["xid_ops"]);
    assert_eq!(o("t_g").opclasses, ["aclitem_ops"]);
    assert_eq!(o("t_n").opclasses, ["cidr_ops"]);
    assert_eq!(o("t_pkey").method.name(), "btree");
}

fn blocks_of(rows: &[BlockRow], order: &str, column: &str) -> Vec<u64> {
    rows.iter()
        .filter(|r| r.order == order && r.column == column)
        .map(|r| r.rows)
        .collect()
}

fn ids(s: &mut Snail, sql: &str, order: &str) -> Vec<i32> {
    let (b, round) = s.ask(sql, Some(order)).unwrap();
    exact(sql, &round);
    let a = b.column(0).as_any().downcast_ref::<Int32Array>().unwrap();
    let mut v: Vec<i32> = (0..a.len()).map(|i| a.value(i)).collect();
    v.sort_unstable();
    v
}

#[test]
fn a_hash_strand_is_the_b_tree_strand_on_its_key() {
    // 4,096 rows, k and x spread over their 32 bits: the hash strand on k is cut as the B-tree
    // strand on k, and `=` along either reads the one block holding the value.
    let catalog = Catalog::parse(
        "CREATE SCHEMA s; CREATE TABLE s.t (id int NOT NULL, k int NOT NULL, x xid NOT NULL, PRIMARY KEY (id)); \
         CREATE INDEX t_hk ON s.t USING hash (k); \
         CREATE INDEX t_bk ON s.t (k); \
         CREATE INDEX t_hx ON s.t USING hash (x);",
    )
    .unwrap();
    let n = 4096i64;
    let spread = |i: i64| (i * 7919) % n;
    let id = Values::Int((0..n).map(Some).collect());
    let k = Values::Int(
        (0..n)
            .map(|i| Some((spread(i) << 20) - (1i64 << 31)))
            .collect(),
    );
    let x = Values::Int(
        (0..n)
            .map(|i| Some(unsigned_key((spread(i) as u64) << 20, 32)))
            .collect(),
    );
    let path = tmp("hash-strand.snail");
    write(
        &path,
        &catalog,
        &[(
            "s.t".into(),
            Rows {
                columns: vec![id, k, x],
            },
        )],
    )
    .unwrap();
    let mut s = fresh(&path);
    let blocks = s.blocks().unwrap();
    assert_eq!(
        blocks_of(&blocks, "t_hk", "k"),
        blocks_of(&blocks, "t_bk", "k")
    );
    assert!(blocks_of(&blocks, "t_hx", "x").len() > 1);
    let want = (0..n).find(|&i| spread(i) == 2001).unwrap() as i32;
    let k5 = (2001i64 << 20) - (1i64 << 31);
    let q = format!("SELECT id FROM s.t WHERE k = {k5}");
    for order in ["t_hk", "t_bk", "t_pkey"] {
        assert_eq!(ids(&mut s, &q, order), [want], "{order}");
    }
    let (_, along_hash) = s.ask(&q, Some("t_hk")).unwrap();
    let (_, along_key) = s.ask(&q, Some("t_pkey")).unwrap();
    assert_eq!(along_hash.blocks_read, 1);
    assert!(along_key.blocks_read > 1, "{along_key:?}");
    let q = format!("SELECT id FROM s.t WHERE x = '{}'::xid", 2001u64 << 20);
    assert_eq!(ids(&mut s, &q, "t_hx"), [want]);
    assert_eq!(ids(&mut s, &q, "t_pkey"), [want]);
    let (_, along_hash) = s.ask(&q, Some("t_hx")).unwrap();
    assert_eq!(along_hash.blocks_read, 1);
}

#[cfg(feature = "standalone")]
#[test]
fn aclitem_cid_and_xid_are_keyed_on_their_bytes_in_a_hash_strand() {
    let catalog = Catalog::parse(
        "CREATE SCHEMA s; CREATE TABLE s.t (id int PRIMARY KEY, c cid, g aclitem, x xid); \
         CREATE INDEX t_c ON s.t USING hash (c); \
         CREATE INDEX t_g ON s.t USING hash (g); \
         CREATE INDEX t_x ON s.t USING hash (x);",
    )
    .unwrap();
    let path = tmp("hash-bytes.snail");
    write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute(
        "INSERT INTO s.t (id, c, g, x) VALUES (1, '5', '10=r/10', '4294967295'), \
         (2, '7', '=arw/10', '1'), (3, NULL, NULL, NULL), (4, '5', '10=r/10', '2147483648'), \
         (5, '4294967295', '10=r*/10', '0')",
    )
    .unwrap();
    drop(w);
    let mut s = fresh(&path);
    for (q, order, want) in [
        ("SELECT id FROM s.t WHERE c = '5'", "t_c", vec![1, 4]),
        ("SELECT id FROM s.t WHERE c = '4294967295'", "t_c", vec![5]),
        ("SELECT id FROM s.t WHERE g = '10=r/10'", "t_g", vec![1, 4]),
        ("SELECT id FROM s.t WHERE g = '10=r*/10'", "t_g", vec![5]),
        ("SELECT id FROM s.t WHERE x = '4294967295'", "t_x", vec![1]),
        ("SELECT id FROM s.t WHERE x <> '1'", "t_x", vec![1, 4, 5]),
        ("SELECT id FROM s.t WHERE x IS NULL", "t_x", vec![3]),
    ] {
        assert_eq!(ids(&mut s, q, order), want, "{q} along {order}");
        assert_eq!(ids(&mut s, q, "t_pkey"), want, "{q} along t_pkey");
    }
}

#[test]
fn a_partial_index_s_predicate_is_read_as_a_question_s_where_or_refused_by_name() {
    let table = "CREATE SCHEMA s; CREATE TABLE s.t (id int PRIMARY KEY, a int, tags int[], gone timestamptz);";
    let got = outcomes(&format!(
        "{table}\nCREATE INDEX t_live ON s.t (a) WHERE gone IS NULL;\n\
         CREATE INDEX t_big ON s.t USING hash (a) WHERE a > 100 AND a <= 200;\n\
         CREATE INDEX t_tagged ON s.t (a) WHERE cardinality(tags) > 0;\n\
         ALTER TABLE s.t CLUSTER ON t_live;"
    ));
    // A predicate comparing an expression of a column, as 18.6 takes it (2026-11-25).
    assert_eq!(got[1..4], [None, None, None], "{got:?}");
    assert!(
        got[4]
            .as_deref()
            .is_some_and(|e| e.contains("cannot cluster on partial index \"t_live\"")),
        "{got:?}"
    );
}

/// A table of 4,096 rows, `a` its id's remainder by 512, `b` NULL on every fourth row, and a partial
/// strand on `a` holding the rows whose `b` is not NULL and whose `a` is under 256.
fn partial_snail(name: &str) -> std::path::PathBuf {
    let catalog = Catalog::parse(
        "CREATE SCHEMA s; CREATE TABLE s.t (id int NOT NULL, a int NOT NULL, b int, PRIMARY KEY (id)); \
         CREATE INDEX t_part ON s.t (a) WHERE b IS NOT NULL AND a < 256;",
    )
    .unwrap();
    let n = 4096i64;
    let id = Values::Int((0..n).map(Some).collect());
    let a = Values::Int((0..n).map(|i| Some(i % 512)).collect());
    let b = Values::Int((0..n).map(|i| (i % 4 != 0).then_some(i)).collect());
    let path = tmp(&format!("{name}.snail"));
    write(
        &path,
        &catalog,
        &[(
            "s.t".into(),
            Rows {
                columns: vec![id, a, b],
            },
        )],
    )
    .unwrap();
    path
}

/// The rows an order holds, by the directory.
fn rows_of_order(s: &Snail, order: &str) -> u64 {
    s.blocks()
        .unwrap()
        .iter()
        .filter(|r| r.order == order && r.column == "a")
        .map(|r| r.rows)
        .sum()
}

#[test]
fn a_partial_strand_holds_the_rows_its_predicate_admits_and_serves_what_implies_it() {
    let mut s = fresh(&partial_snail("partial"));
    // The rows whose b is not NULL and whose a is under 256: three of every four of half of them.
    assert_eq!(rows_of_order(&s, "t_part"), 1536);
    let implied = "SELECT id FROM s.t WHERE a = 7 AND b IS NOT NULL";
    let mut want = ids(&mut s, implied, "t_pkey");
    want.sort_unstable();
    assert_eq!(want.len(), 8);
    assert_eq!(ids(&mut s, implied, "t_part"), want);
    let (_, round) = s.ask(implied, None).unwrap();
    assert!(round.served.contains(&"t_part".to_string()), "{round:?}");
    // A comparison of b keeps no NULL, so it implies b IS NOT NULL.
    let implied = "SELECT id FROM s.t WHERE a >= 10 AND a < 12 AND b > 0";
    assert_eq!(
        ids(&mut s, implied, "t_part"),
        ids(&mut s, implied, "t_pkey")
    );
    for not_implied in [
        "SELECT id FROM s.t WHERE a = 7",
        "SELECT id FROM s.t WHERE a = 300 AND b IS NOT NULL",
        "SELECT id FROM s.t WHERE a < 300 AND b IS NOT NULL",
    ] {
        let (_, round) = s.ask(not_implied, None).unwrap();
        assert!(
            !round.served.contains(&"t_part".to_string()),
            "{not_implied}: {round:?}"
        );
        let e = s
            .ask(not_implied, Some("t_part"))
            .err()
            .unwrap()
            .to_string();
        assert!(
            e.contains("which the question does not imply"),
            "{not_implied}: {e}"
        );
    }
}

#[cfg(feature = "standalone")]
#[test]
fn a_statement_routes_a_row_into_a_partial_strand_and_out_as_its_predicate_says() {
    let path = partial_snail("partial-writes");
    let mut w = Snail::open_writing(&path).unwrap();
    // In: a new row admitted, and a row whose b was NULL given one; out: a row whose b is set NULL,
    // one whose a moves past 255, one deleted; and a row left out moved within what it leaves out.
    for sql in [
        "INSERT INTO s.t (id, a, b) VALUES (5000, 7, 1), (5001, 7, NULL)",
        "UPDATE s.t SET b = 1 WHERE id = 4",
        "UPDATE s.t SET b = NULL WHERE id = 1",
        "UPDATE s.t SET a = 300 WHERE id = 2",
        "DELETE FROM s.t WHERE id = 3",
        "UPDATE s.t SET a = 301 WHERE id = 256",
        "UPDATE s.t SET b = 2 WHERE id = 5",
    ] {
        w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    drop(w);
    let mut s = fresh(&path);
    // 1,536 rows, one in and one more given b, three out.
    assert_eq!(rows_of_order(&s, "t_part"), 1535);
    for q in [
        "SELECT id FROM s.t WHERE a = 7 AND b IS NOT NULL",
        "SELECT id FROM s.t WHERE a < 8 AND b IS NOT NULL",
        "SELECT id FROM s.t WHERE a = 0 AND b IS NOT NULL",
        "SELECT id FROM s.t WHERE a = 4 AND b IS NOT NULL",
    ] {
        assert_eq!(ids(&mut s, q, "t_part"), ids(&mut s, q, "t_pkey"), "{q}");
    }
    let (b, _) = s
        .ask(
            "SELECT count(*) FROM s.t WHERE a < 256 AND b IS NOT NULL",
            Some("t_part"),
        )
        .unwrap();
    let n = b
        .column(0)
        .as_any()
        .downcast_ref::<arrow::array::Int64Array>()
        .unwrap()
        .value(0);
    assert_eq!(n, 1535);
}

// 18.6 on 28818 (2026-11-18): a predicate's part over no column (a call of an immutable function, or
// of a stable one its body makes a constant, an operator over values) read as the value it gives,
// as its planner folds it; a volatile one refused in its words.
#[cfg(feature = "standalone")]
#[test]
fn a_partial_index_s_predicate_over_a_call_is_read_as_the_value_the_call_gives() {
    let path = tmp("partial-call.snail");
    let catalog = Catalog::parse(
        "CREATE FUNCTION f() RETURNS integer LANGUAGE sql IMMUTABLE RETURN 5; \
         CREATE FUNCTION f2(i integer) RETURNS integer LANGUAGE sql IMMUTABLE RETURN i * 2; \
         CREATE FUNCTION fs() RETURNS integer LANGUAGE sql STABLE RETURN 5; \
         CREATE TABLE t (id integer PRIMARY KEY, x integer);",
    )
    .unwrap();
    write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for st in [
        "CREATE INDEX t_x ON t (x) WHERE x > f()",
        "CREATE INDEX t_x2 ON t (id) WHERE x < f2(10) + 1",
        "CREATE INDEX t_s ON t (x) WHERE x > fs()",
        "CREATE INDEX t_n ON t (x) WHERE x > 2 + 3",
        "INSERT INTO t SELECT i, i FROM generate_series(1, 30) i",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    assert_eq!(
        w.execute("CREATE INDEX t_v ON t (x) WHERE x > random()").unwrap_err().to_string(),
        "functions in index predicate must be marked IMMUTABLE"
    );
    let answered = |w: &mut Snail, q: &str| {
        let b = w.execute(q).unwrap_or_else(|e| panic!("{q}: {e}")).answer.unwrap();
        w.text_of(&b).unwrap().into_iter().flatten().flatten().collect::<Vec<_>>()
    };
    for (q, want) in [
        ("SELECT count(*) FROM t WHERE x > 6", "24"),
        ("SELECT count(*) FROM t WHERE x >= 6", "25"),
        ("SELECT count(*) FROM t WHERE x > 4", "26"),
        (
            "SELECT pg_get_indexdef('t_x'::regclass)",
            "CREATE INDEX t_x ON public.t USING btree (x) WHERE (x > f())",
        ),
        (
            "SELECT pg_get_indexdef('t_x2'::regclass)",
            "CREATE INDEX t_x2 ON public.t USING btree (id) WHERE (x < (f2(10) + 1))",
        ),
    ] {
        assert_eq!(answered(&mut w, q), [want], "{q}");
    }
    w.execute("UPDATE t SET x = 1 WHERE id = 30").unwrap();
    w.execute("DELETE FROM t WHERE id = 29").unwrap();
    assert_eq!(answered(&mut w, "SELECT count(*) FROM t WHERE x > 6"), ["22"]);
    drop(w);
    // The rows each partial strand holds: x over 5, 6 to 28; x under 21, 1 to 20 and 30.
    let s = fresh(&path);
    let held = |order: &str, column: &str| -> u64 {
        s.blocks()
            .unwrap()
            .iter()
            .filter(|r| r.order == order && r.column == column)
            .map(|r| r.rows)
            .sum()
    };
    assert_eq!(held("t_x", "x"), 23);
    assert_eq!(held("t_s", "x"), 23);
    assert_eq!(held("t_x2", "id"), 21);
}

#[test]
fn a_gist_or_sp_gist_index_is_held_on_a_range_a_multirange_an_inet_text_and_the_plane() {
    let table = "CREATE SCHEMA s; CREATE TABLE s.t (id int PRIMARY KEY, r int4range, m int4multirange, n inet, \
                 tx text, p point, v tsvector);";
    let got = outcomes(&format!(
        "{table}\nCREATE INDEX t_r ON s.t USING gist (r) INCLUDE (tx);\n\
         CREATE INDEX t_rm ON s.t USING gist (r, m);\n\
         CREATE INDEX t_n ON s.t USING gist (n inet_ops);\n\
         CREATE INDEX t_sr ON s.t USING spgist (r);\n\
         CREATE INDEX t_sn ON s.t USING spgist (n);\n\
         CREATE INDEX t_st ON s.t USING spgist (tx);\n\
         CREATE INDEX t_p ON s.t USING gist (p);\n\
         CREATE INDEX t_v ON s.t USING gist (v);\n\
         CREATE INDEX t_q ON s.t USING spgist (p kd_point_ops);"
    ));
    assert_eq!(
        got[1..10],
        [None, None, None, None, None, None, None, None, None],
        "{got:?}"
    );
}

/// A table of `n` rows, row i's range [10j, 10j + 5) for j = 7919i mod n, so that neighbours on the
/// table's key lie far apart on the range's order; with a GiST index on the range.
fn ranges(name: &str, n: i64) -> std::path::PathBuf {
    spans_of(name, n, "int4range")
}

/// As `ranges`, of type `ty`: a multirange holds its range and one past it.
fn spans_of(name: &str, n: i64, ty: &str) -> std::path::PathBuf {
    let catalog = Catalog::parse(&format!(
        "CREATE SCHEMA s; CREATE TABLE s.t (id int NOT NULL, r {ty}, PRIMARY KEY (id)); \
         CREATE INDEX t_r ON s.t USING gist (r);"
    ))
    .unwrap();
    let multi = ty.contains("multi");
    let ty = warren_snail::composed::built_in(ty).unwrap();
    let id = Values::Int((0..n).map(Some).collect());
    let r = Values::Composed(
        (0..n)
            .map(|i| {
                let j = (i * 7919) % n;
                // Every hundredth row empty, and every hundred-and-first NULL.
                let text = match (i % 100 == 0, multi) {
                    (true, false) => "empty".to_string(),
                    (true, true) => "{}".to_string(),
                    (false, false) => format!("[{},{})", j * 10, j * 10 + 5),
                    (false, true) => format!(
                        "{{[{},{}),[{},{})}}",
                        j * 10,
                        j * 10 + 2,
                        j * 10 + 4,
                        j * 10 + 5
                    ),
                };
                (i % 101 != 0).then(|| {
                    std::sync::Arc::new(warren_snail::composed::Compound::new(
                        ty,
                        warren_snail::composed::text_in(ty, &text).unwrap(),
                    ))
                })
            })
            .collect(),
    );
    let path = tmp(&format!("{name}.snail"));
    write(
        &path,
        &catalog,
        &[(
            "s.t".into(),
            Rows {
                columns: vec![id, r],
            },
        )],
    )
    .unwrap();
    path
}

#[test]
fn a_gist_strand_on_a_range_rules_out_a_block_whose_span_its_value_misses() {
    let mut s = fresh(&ranges("gist-range", 20480));
    let blocks = blocks_of(&s.blocks().unwrap(), "t_r", "r.lower").len();
    assert!(blocks > 2, "{blocks}");
    for q in [
        "SELECT id FROM s.t WHERE r && '[100000,100100)'",
        "SELECT id FROM s.t WHERE '[100000,100100)' && r",
        "SELECT id FROM s.t WHERE r @> '[100001,100003)'",
        "SELECT id FROM s.t WHERE r @> 100002",
        "SELECT id FROM s.t WHERE r @> 'empty'",
        "SELECT id FROM s.t WHERE r <@ '[100000,100100)'",
        "SELECT id FROM s.t WHERE '[100000,100100)' @> r",
        "SELECT id FROM s.t WHERE r <@ 'empty'",
        "SELECT id FROM s.t WHERE r << '[1000,1010)'",
        "SELECT id FROM s.t WHERE r >> '[204000,204010)'",
        "SELECT id FROM s.t WHERE r &< '[0,1000)'",
        "SELECT id FROM s.t WHERE r &> '[204000,204010)'",
        "SELECT id FROM s.t WHERE r -|- '[100005,100010)'",
        "SELECT id FROM s.t WHERE r && 'empty'",
        "SELECT id FROM s.t WHERE r && '(,)' AND id < 50",
    ] {
        let along_key = ids(&mut s, q, "t_pkey");
        assert_eq!(ids(&mut s, q, "t_r"), along_key, "{q}");
    }
    // A narrow value lies in the span of one block or two: the rest are never read.
    let q = "SELECT id FROM s.t WHERE r && '[100000,100100)'";
    let (_, along) = s.ask(q, Some("t_r")).unwrap();
    assert!(
        along.blocks_read <= 2 && along.entries_none as usize >= blocks - 2,
        "{along:?}"
    );
    let (_, whole) = s.ask(q, Some("t_pkey")).unwrap();
    assert!(whole.blocks_read > along.blocks_read, "{whole:?}");
    // An empty range lies in no span; only the blocks holding one are read for <@ 'empty'.
    let (_, empty) = s
        .ask("SELECT id FROM s.t WHERE r <@ 'empty'", Some("t_r"))
        .unwrap();
    assert!(empty.blocks_read < blocks as u64, "{empty:?}");
}

#[test]
fn a_gist_strand_s_condition_it_cannot_hold_is_refused_never_taken_as_false() {
    let mut s = fresh(&ranges("gist-refused", 4096));
    // Each refusal as PostgreSQL 19 RC1 gave it (28819, 2026-10-31) and 18.6 (28818, 2026-11-11),
    // along either order and before any row: no form of the operator takes a value of that type
    // beside an int4range.
    for (q, refused) in [
        (
            "SELECT id FROM s.t WHERE r -|- '[20005,20010)'::int8range",
            "int4range -|- int8range",
        ),
        (
            "SELECT id FROM s.t WHERE r && '[20000,20100)'::int8range",
            "int4range && int8range",
        ),
        (
            "SELECT id FROM s.t WHERE r @> 20002::bigint",
            "int4range @> bigint",
        ),
        (
            "SELECT id FROM s.t WHERE r @> 20002.5",
            "int4range @> numeric",
        ),
        (
            "SELECT id FROM s.t WHERE 20002::int2 <@ r",
            "smallint <@ int4range",
        ),
        (
            "SELECT id FROM s.t WHERE r @> 99999999::bigint",
            "int4range @> bigint",
        ),
    ] {
        for order in ["t_pkey", "t_r"] {
            let got = s.ask(q, Some(order)).unwrap_err().to_string();
            assert_eq!(
                got,
                format!(
                    "operator does not exist: {refused}\nHINT:  No operator matches the given name \
                     and argument types. You might need to add explicit type casts."
                ),
                "{q}"
            );
        }
    }
    // A value that fails as a row is held to it fails the question, as PostgreSQL's does.
    for order in ["t_pkey", "t_r"] {
        let got = s
            .ask(
                "SELECT id FROM s.t WHERE r && int4range(20010, 20005)",
                Some(order),
            )
            .unwrap_err();
        assert_eq!(
            got.to_string(),
            "range lower bound must be less than or equal to range upper bound"
        );
    }
    // A NULL fails every operator a strand answers, along the key where its rows are walked too.
    let q = "SELECT id FROM s.t WHERE r -|- '[20005,20010)'";
    let along_key = ids(&mut s, q, "t_pkey");
    assert_eq!(along_key.len(), 2, "{along_key:?}");
    assert_eq!(ids(&mut s, q, "t_r"), along_key);
}

#[test]
fn an_sp_gist_strand_on_an_inet_rules_out_a_block_whose_addresses_its_network_misses() {
    let catalog = Catalog::parse(
        "CREATE SCHEMA s; CREATE TABLE s.t (id int NOT NULL, n inet, PRIMARY KEY (id)); \
         CREATE INDEX t_n ON s.t USING spgist (n);",
    )
    .unwrap();
    let path = tmp("spgist-inet.snail");
    write(&path, &catalog, &[]).unwrap();
    #[cfg(feature = "standalone")]
    {
        let mut w = Snail::open_writing(&path).unwrap();
        let rows: Vec<String> = (0..4096)
            .map(|i| {
                let j = (i * 7919) % 4096;
                format!("({i}, '10.{}.{}.0/24')", j / 256, j % 256)
            })
            .collect();
        w.execute(&format!(
            "INSERT INTO s.t (id, n) VALUES {}",
            rows.join(", ")
        ))
        .unwrap();
        drop(w);
        let mut s = fresh(&path);
        for q in [
            "SELECT id FROM s.t WHERE n << '10.7.0.0/16'",
            "SELECT id FROM s.t WHERE n <<= '10.7.3.0/24'",
            "SELECT id FROM s.t WHERE n >> '10.7.3.4'",
            "SELECT id FROM s.t WHERE n >>= '10.7.3.0/24'",
            "SELECT id FROM s.t WHERE n && '10.15.0.0/16'",
            "SELECT id FROM s.t WHERE '10.7.0.0/16' >> n",
            "SELECT id FROM s.t WHERE n && '192.168.0.0/16'",
            // Inside the last network of all, past its first address.
            "SELECT id FROM s.t WHERE n >> '10.15.255.9'",
        ] {
            let along_key = ids(&mut s, q, "t_pkey");
            assert_eq!(ids(&mut s, q, "t_n"), along_key, "{q}");
        }
        let (_, along) = s
            .ask("SELECT id FROM s.t WHERE n << '10.7.0.0/16'", Some("t_n"))
            .unwrap();
        assert_eq!(along.blocks_read, 1, "{along:?}");
        let last = "SELECT id FROM s.t WHERE n >> '10.15.255.9'";
        assert_eq!(ids(&mut s, last, "t_n").len(), 1);
        let (_, none) = s
            .ask(
                "SELECT id FROM s.t WHERE n && '192.168.0.0/16'",
                Some("t_n"),
            )
            .unwrap();
        assert_eq!(none.blocks_read, 0, "{none:?}");
    }
}

#[cfg(feature = "standalone")]
#[test]
fn a_range_written_into_a_gist_strand_widens_its_block_s_span() {
    let path = ranges("gist-writes", 20480);
    let mut w = Snail::open_writing(&path).unwrap();
    // A range past every span, into the strand's last block; one moved past it; one deleted.
    for sql in [
        "INSERT INTO s.t (id, r) VALUES (30000, '[900000,900010)')",
        "UPDATE s.t SET r = '[950000,950001)' WHERE id = 1",
        "DELETE FROM s.t WHERE id = 2",
    ] {
        w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    drop(w);
    let mut s = fresh(&path);
    for q in [
        "SELECT id FROM s.t WHERE r && '[900005,900006)'",
        "SELECT id FROM s.t WHERE r @> 950000",
        "SELECT id FROM s.t WHERE r >> '[800000,800001)'",
        "SELECT id FROM s.t WHERE r && '[79190,79195)'",
    ] {
        let along_key = ids(&mut s, q, "t_pkey");
        assert_eq!(ids(&mut s, q, "t_r"), along_key, "{q}");
    }
    assert_eq!(
        ids(
            &mut s,
            "SELECT id FROM s.t WHERE r >> '[800000,800001)'",
            "t_r"
        ),
        [1, 30000]
    );
}

#[test]
fn a_gist_strand_on_a_multirange_keeps_the_span_of_its_ranges() {
    let mut s = fresh(&spans_of("gist-multirange", 20480, "int4multirange"));
    let blocks = blocks_of(&s.blocks().unwrap(), "t_r", "r.list.element.lower").len();
    for q in [
        "SELECT id FROM s.t WHERE r && '{[100004,100005)}'",
        "SELECT id FROM s.t WHERE r && '[100003,100004)'::int4range",
        "SELECT id FROM s.t WHERE r @> 100004",
        "SELECT id FROM s.t WHERE r <@ '{[100000,100010)}'",
        "SELECT id FROM s.t WHERE r <@ '{}'",
        "SELECT id FROM s.t WHERE r >> '{[204000,204010)}'",
        "SELECT id FROM s.t WHERE r -|- '{[100005,100010)}'",
        // The last range of the last row of all.
        "SELECT id FROM s.t WHERE r && '{[204794,204795)}'",
    ] {
        let along_key = ids(&mut s, q, "t_pkey");
        assert_eq!(ids(&mut s, q, "t_r"), along_key, "{q}");
    }
    let (_, along) = s
        .ask(
            "SELECT id FROM s.t WHERE r && '{[100004,100005)}'",
            Some("t_r"),
        )
        .unwrap();
    assert!(blocks > 2, "{blocks}");
    assert!(along.blocks_read < blocks as u64, "{along:?}");
    assert_eq!(
        ids(
            &mut s,
            "SELECT id FROM s.t WHERE r && '{[100004,100005)}'",
            "t_r"
        )
        .len(),
        1
    );
    let last = "SELECT id FROM s.t WHERE r && '{[204794,204795)}'";
    assert_eq!(ids(&mut s, last, "t_r").len(), 1);
}

#[test]
fn a_condition_by_a_gist_operator_is_refused_in_a_partial_index_s_predicate() {
    let got = outcomes(
        "CREATE SCHEMA s; CREATE TABLE s.t (id int PRIMARY KEY, r int4range);\n\
         CREATE INDEX t_r ON s.t (id) WHERE r && '[1,2)';",
    );
    assert!(
        got[1]
            .as_deref()
            .is_some_and(|e| e.contains("is not read in a predicate")),
        "{got:?}"
    );
}

#[test]
fn an_exclude_constraint_is_read_as_postgresql_19_reads_it() {
    let table = "CREATE SCHEMA s; CREATE TABLE s.b (id int PRIMARY KEY, room int, during int4range, \
                 EXCLUDE USING gist (during WITH &&), \
                 CONSTRAINT b_code EXCLUDE USING btree (room WITH =) WHERE (id > 100));";
    let reading = Catalog::read(table).unwrap();
    assert_eq!(
        reading.statements[0].refused, None,
        "{:?}",
        reading.statements
    );
    let t = &reading.catalog.tables[0];
    let during = t.order("b_during_excl").unwrap();
    assert_eq!(during.method.name(), "gist");
    assert_eq!(during.exclusion.as_ref().unwrap().operators, ["&&"]);
    let code = t.order("b_code").unwrap();
    assert_eq!(code.predicate.as_deref(), Some("(id > 100)"));
    // Each refusal as PostgreSQL 19 RC1 gave it (28819, 2026-10-31).
    for (constraint, why) in [
        (
            "EXCLUDE USING gist (r WITH <<)",
            "operator <<(anyrange,anyrange) is not commutative",
        ),
        (
            "EXCLUDE USING gist (r WITH @>)",
            "operator @>(anyrange,anyrange) is not commutative",
        ),
        (
            "EXCLUDE (a WITH <>)",
            "operator <>(integer,integer) is not a member of operator family \"integer_ops\"",
        ),
        (
            "EXCLUDE USING gin (a WITH =)",
            "access method \"gin\" does not support exclusion constraints",
        ),
        (
            "EXCLUDE USING gist (a WITH =)",
            "data type integer has no default operator class for access method \"gist\"",
        ),
    ] {
        let got = outcomes(&format!(
            "CREATE SCHEMA s; CREATE TABLE s.c (id int PRIMARY KEY, a int, r int4range, {constraint});"
        ));
        let e = got[0]
            .as_deref()
            .unwrap_or_else(|| panic!("{constraint} was taken"));
        assert!(e.contains(why), "{constraint}: {e}");
    }
}

#[cfg(feature = "standalone")]
fn refused(w: &mut Snail, sql: &str, why: &str) {
    let e = w
        .execute(sql)
        .err()
        .unwrap_or_else(|| panic!("{sql} was taken"))
        .to_string();
    assert!(e.contains(why), "{sql}: {e}");
}

#[cfg(feature = "standalone")]
fn bookings(name: &str) -> std::path::PathBuf {
    let catalog = Catalog::parse(
        "CREATE SCHEMA s; CREATE TABLE s.b (id int PRIMARY KEY, room int, during int4range, \
         EXCLUDE USING gist (during WITH &&), \
         CONSTRAINT b_code EXCLUDE USING btree (room WITH =) WHERE (id > 100));",
    )
    .unwrap();
    let path = tmp(&format!("{name}.snail"));
    write(&path, &catalog, &[]).unwrap();
    path
}

#[cfg(feature = "standalone")]
#[test]
fn an_exclude_refuses_a_row_whose_values_conflict_with_another_s() {
    let mut w = Snail::open_writing(&bookings("exclude")).unwrap();
    // Each statement taken or refused as PostgreSQL 19 RC1 took or refused it (28819, 2026-10-31).
    let conflict = "conflicting key value violates exclusion constraint";
    for sql in [
        "INSERT INTO s.b (id, room, during) VALUES (1, 1, '[1,5)')",
        "INSERT INTO s.b (id, room, during) VALUES (2, 1, '[5,9)')",
        "INSERT INTO s.b (id, room, during) VALUES (4, 2, 'empty'), (5, 2, NULL)",
        "UPDATE s.b SET during = '[10,20)' WHERE id = 1",
        "INSERT INTO s.b (id, room, during) VALUES (6, 3, '[1,5)')",
        "INSERT INTO s.b (id, room, during) VALUES (101, 7, NULL), (2101, 8, NULL)",
        "DELETE FROM s.b WHERE id = 2",
        "INSERT INTO s.b (id, room, during) VALUES (7, 3, '[6,9)')",
    ] {
        w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    for (sql, name) in [
        (
            "INSERT INTO s.b (id, room, during) VALUES (3, 2, '[4,6)')",
            "b_during_excl",
        ),
        (
            "UPDATE s.b SET during = '[3,4)' WHERE id = 7",
            "b_during_excl",
        ),
        (
            "INSERT INTO s.b (id, room, during) VALUES (102, 7, NULL)",
            "b_code",
        ),
        (
            "INSERT INTO s.b (id, room, during) VALUES (103, 9, NULL), (104, 9, NULL)",
            "b_code",
        ),
        (
            "INSERT INTO s.b (id, room, during) VALUES (8, 4, '[15,16)')",
            "b_during_excl",
        ),
    ] {
        refused(&mut w, sql, &format!("{conflict} \"{name}\""));
    }
    // A room repeated outside the predicate conflicts with nothing.
    w.execute("INSERT INTO s.b (id, room, during) VALUES (9, 7, NULL)")
        .unwrap();
    drop(w);
    let mut s = fresh(&bookings_path("exclude"));
    assert_eq!(
        ids(&mut s, "SELECT id FROM s.b WHERE id > 0", "b_pkey"),
        [1, 4, 5, 6, 7, 9, 101, 2101]
    );
}

#[cfg(feature = "standalone")]
fn bookings_path(name: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.snail"))
}

#[cfg(feature = "standalone")]
#[test]
fn a_writer_whose_value_conflicts_with_another_s_uncommitted_waits_and_is_refused_as_postgresql_refuses_it(
) {
    use std::time::Duration;
    let path = bookings("exclude-two");
    let mut one = Snail::open_writing(&path).unwrap();
    one.execute("INSERT INTO s.b (id, room, during) VALUES (1, 1, '[1,5)')")
        .unwrap();
    for (end, taken) in [("ROLLBACK", true), ("COMMIT", false)] {
        // The first writer holds a range in a transaction; a second writer's range overlapping it
        // waits for it, then is refused where it committed and taken where it rolled back.
        one.execute("BEGIN").unwrap();
        one.execute("INSERT INTO s.b (id, room, during) VALUES (10, 1, '[100,200)')")
            .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let p = path.clone();
        std::thread::spawn(move || {
            let mut two = Snail::open_writing(&p).unwrap();
            let r = two
                .execute("INSERT INTO s.b (id, room, during) VALUES (20, 2, '[150,160)')")
                .map_err(|e| e.to_string());
            if r.is_ok() {
                two.execute("DELETE FROM s.b WHERE id = 20").unwrap();
            }
            tx.send(r).unwrap();
        });
        std::thread::sleep(Duration::from_millis(400));
        assert!(rx.try_recv().is_err(), "the second writer did not wait");
        one.execute(end).unwrap();
        let r = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(r.is_ok(), taken, "{end}: {r:?}");
        if !taken {
            assert!(r
                .unwrap_err()
                .contains("conflicting key value violates exclusion constraint \"b_during_excl\""),);
        }
    }
}

#[test]
fn write_refuses_an_exclude_by_name() {
    let catalog = Catalog::parse(
        "CREATE SCHEMA s; CREATE TABLE s.t (a integer NOT NULL, b integer, PRIMARY KEY (a), \
         CONSTRAINT t_b EXCLUDE (b WITH =));",
    )
    .unwrap();
    let rows = Rows {
        columns: vec![Values::Int(vec![Some(1)]), Values::Int(vec![Some(2)])],
    };
    let e = write(
        &tmp("exclude-write.snail"),
        &catalog,
        &[("s.t".into(), rows)],
    )
    .err()
    .unwrap()
    .to_string();
    assert!(
        e.contains("write does not hold its rows to the EXCLUDE t_b: give them by INSERT"),
        "{e}"
    );
}

#[cfg(feature = "standalone")]
#[test]
fn writers_of_one_exclude_s_strand_take_turns_whatever_blocks_they_write() {
    use std::time::Duration;
    let catalog =
        Catalog::parse("CREATE SCHEMA s; CREATE TABLE s.w (id int PRIMARY KEY, room int, EXCLUDE (room WITH =));")
            .unwrap();
    let path = tmp("exclude-turns.snail");
    write(&path, &catalog, &[]).unwrap();
    let mut one = Snail::open_writing(&path).unwrap();
    let rows: Vec<String> = (0..2048).map(|i| format!("({i}, {})", i * 2)).collect();
    one.execute(&format!(
        "INSERT INTO s.w (id, room) VALUES {}",
        rows.join(", ")
    ))
    .unwrap();
    let blocks = blocks_of(&fresh(&path).blocks().unwrap(), "w_room_excl", "room");
    assert!(blocks.len() >= 2, "{blocks:?}");
    // The first writer holds a room in the strand's first block and a key in the table's last; the
    // second writes a room in the strand's last block and a key in the table's first, blocks the
    // first holds none of, and waits for the first all the same.
    one.execute("BEGIN").unwrap();
    one.execute("INSERT INTO s.w (id, room) VALUES (5001, 1)")
        .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let p = path.clone();
    std::thread::spawn(move || {
        let mut two = Snail::open_writing(&p).unwrap();
        tx.send(
            two.execute("INSERT INTO s.w (id, room) VALUES (-1, 4095)")
                .map_err(|e| e.to_string()),
        )
        .unwrap();
    });
    std::thread::sleep(Duration::from_millis(400));
    assert!(rx.try_recv().is_err(), "the second writer did not wait");
    one.execute("COMMIT").unwrap();
    rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
}

/// An answer's rows, each value as PostgreSQL's output function writes it, `|` between them, a NULL
/// empty.
#[cfg(feature = "standalone")]
fn lines(w: &mut Snail, sql: &str) -> Vec<String> {
    let done = w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let b = done.answer.expect("an answer");
    w.text_of(&b)
        .unwrap()
        .into_iter()
        .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
        .collect()
}

/// A statement's refusal: its SQLSTATE and its words.
#[cfg(feature = "standalone")]
fn refusal(w: &mut Snail, sql: &str) -> (Option<&'static str>, String) {
    let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
    (e.sqlstate(), e.to_string())
}

/// A table of five rows and the indexes on expressions of its columns 18.6 made over them, and the
/// snail's path.
#[cfg(feature = "standalone")]
fn expressed(name: &str) -> (std::path::PathBuf, Snail) {
    let path = tmp(&format!("{name}.snail"));
    let catalog = Catalog::parse(
        "CREATE TABLE t (id int PRIMARY KEY, e text, n int, j jsonb, v varchar(20), ts timestamp);",
    )
    .unwrap();
    write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for st in [
        "INSERT INTO t VALUES (1, 'Ab', 1, '{\"a\":\"x\"}', 'Q', '2026-01-01 10:00'), \
         (2, 'ab', 2, '{\"a\":\"y\"}', 'q', '2026-01-02'), (3, 'cD', 3, '{\"b\":1}', 'R', NULL), \
         (4, NULL, NULL, NULL, NULL, NULL), (5, 'b', 5, '{\"a\":\"x\"}', 's', '2026-01-03')",
        "CREATE INDEX t_le ON t USING btree (lower(e))",
        "CREATE INDEX t_lh ON t USING hash (lower(e))",
        "CREATE INDEX t_n1 ON t USING btree ((n + 1))",
        "CREATE INDEX t_n1h ON t USING hash ((n + 1))",
        "CREATE INDEX t_ja ON t USING btree ((j->>'a'))",
        "CREATE INDEX t_jah ON t USING hash ((j->>'a'))",
        "CREATE INDEX t_tv ON t USING btree (to_tsvector('simple', e))",
        "CREATE INDEX t_dt ON t (date_trunc('day', '2026-01-01'::timestamp))",
        "CREATE INDEX t_lv ON t (lower(v))",
        "CREATE INDEX t_two ON t (lower(e) DESC NULLS LAST, id)",
        "CREATE INDEX ON t (lower(e))",
        "CREATE INDEX ON t ((n + 1))",
        "CREATE INDEX ON t ((n * 2), (n + 3))",
        "CREATE INDEX ON t (upper(e), lower(e))",
        "CREATE INDEX ON t ((j->>'a'))",
        "CREATE INDEX r16 ON t ((1))",
        "CREATE INDEX r17 ON t ((e))",
        "CREATE INDEX t_cat ON t ((e || 'x'))",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    (path, w)
}

// 18.6 on 28818 (2026-11-25, `p27/a1.sql`, `a4.sql`): B-tree and hash indexes on expressions made
// over a table's rows, as its catalog holds them, and each refused in its words.
#[cfg(feature = "standalone")]
#[test]
fn an_index_on_an_expression_is_made_and_refused_as_postgresql_makes_it() {
    let (_, mut w) = expressed("expressed-made");
    let made = "FROM pg_index x JOIN pg_class c ON c.oid = x.indexrelid WHERE x.indrelid = 't'::regclass \
                ORDER BY c.relname";
    assert_eq!(
        lines(&mut w, &format!("SELECT c.relname, pg_get_indexdef(c.oid) {made}")),
        [
            "r16|CREATE INDEX r16 ON public.t USING btree ((1))",
            "r17|CREATE INDEX r17 ON public.t USING btree (e)",
            "t_cat|CREATE INDEX t_cat ON public.t USING btree (((e || 'x'::text)))",
            "t_dt|CREATE INDEX t_dt ON public.t USING btree (date_trunc('day'::text, '2026-01-01 00:00:00'::timestamp without time zone))",
            "t_expr_expr1_idx|CREATE INDEX t_expr_expr1_idx ON public.t USING btree (((n * 2)), ((n + 3)))",
            "t_expr_idx|CREATE INDEX t_expr_idx ON public.t USING btree (((n + 1)))",
            "t_expr_idx1|CREATE INDEX t_expr_idx1 ON public.t USING btree (((j ->> 'a'::text)))",
            "t_ja|CREATE INDEX t_ja ON public.t USING btree (((j ->> 'a'::text)))",
            "t_jah|CREATE INDEX t_jah ON public.t USING hash (((j ->> 'a'::text)))",
            "t_le|CREATE INDEX t_le ON public.t USING btree (lower(e))",
            "t_lh|CREATE INDEX t_lh ON public.t USING hash (lower(e))",
            "t_lower_idx|CREATE INDEX t_lower_idx ON public.t USING btree (lower(e))",
            "t_lv|CREATE INDEX t_lv ON public.t USING btree (lower((v)::text))",
            "t_n1|CREATE INDEX t_n1 ON public.t USING btree (((n + 1)))",
            "t_n1h|CREATE INDEX t_n1h ON public.t USING hash (((n + 1)))",
            "t_pkey|CREATE UNIQUE INDEX t_pkey ON public.t USING btree (id)",
            "t_tv|CREATE INDEX t_tv ON public.t USING btree (to_tsvector('simple'::regconfig, e))",
            "t_two|CREATE INDEX t_two ON public.t USING btree (lower(e) DESC NULLS LAST, id)",
            "t_upper_lower_idx|CREATE INDEX t_upper_lower_idx ON public.t USING btree (upper(e), lower(e))",
        ]
    );
    // Each operator class by the OID the file's release, 19, gives it: B-tree's tsvector_ops 10073,
    // where 18.6's is 10071, two classes more coming before it in 19's `pg_opclass.dat`.
    assert_eq!(
        lines(
            &mut w,
            &format!(
                "SELECT c.relname, x.indkey::text, x.indcollation::text, x.indclass::text, \
                 x.indoption::text, x.indnatts {made}"
            )
        ),
        [
            "r16|0|0|1978|0|1",
            "r17|2|100|3126|0|1",
            "t_cat|0|100|3126|0|1",
            "t_dt|0|0|3128|0|1",
            "t_expr_expr1_idx|0 0|0 0|1978 1978|0 0|2",
            "t_expr_idx|0|0|1978|0|1",
            "t_expr_idx1|0|100|3126|0|1",
            "t_ja|0|100|3126|0|1",
            "t_jah|0|100|10037|0|1",
            "t_le|0|100|3126|0|1",
            "t_lh|0|100|10037|0|1",
            "t_lower_idx|0|100|3126|0|1",
            "t_lv|0|100|3126|0|1",
            "t_n1|0|0|1978|0|1",
            "t_n1h|0|0|10020|0|1",
            "t_pkey|1|0|1978|0|1",
            "t_tv|0|0|10073|0|1",
            "t_two|0 1|100 0|3126 1978|1 0|2",
            "t_upper_lower_idx|0 0|100 100|3126 3126|0 0|2",
        ]
    );
    assert_eq!(
        lines(
            &mut w,
            "SELECT c.relname, a.attnum, a.attname, format_type(a.atttypid, a.atttypmod), a.attcollation \
             FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid JOIN pg_index x ON x.indexrelid = c.oid \
             WHERE x.indrelid = 't'::regclass ORDER BY 1, 2"
        ),
        [
            "r16|1|expr|integer|0",
            "r17|1|e|text|100",
            "t_cat|1|expr|text|100",
            "t_dt|1|date_trunc|timestamp without time zone|0",
            "t_expr_expr1_idx|1|expr|integer|0",
            "t_expr_expr1_idx|2|expr1|integer|0",
            "t_expr_idx|1|expr|integer|0",
            "t_expr_idx1|1|expr|text|100",
            "t_ja|1|expr|text|100",
            "t_jah|1|expr|integer|100",
            "t_le|1|lower|text|100",
            "t_lh|1|lower|integer|100",
            "t_lower_idx|1|lower|text|100",
            "t_lv|1|lower|text|100",
            "t_n1|1|expr|integer|0",
            "t_n1h|1|expr|integer|0",
            "t_pkey|1|id|integer|0",
            "t_tv|1|to_tsvector|tsvector|0",
            "t_two|1|lower|text|100",
            "t_two|2|id|integer|0",
            "t_upper_lower_idx|1|upper|text|100",
            "t_upper_lower_idx|2|lower|text|100",
        ]
    );
    // Each index on the table where no key is a column of it, and on each column its keys read.
    assert_eq!(
        lines(
            &mut w,
            "SELECT objid::regclass::text, refobjsubid, deptype FROM pg_depend WHERE classid = \
             'pg_class'::regclass AND refobjid = 't'::regclass AND objid <> 't'::regclass AND objid::regclass::text \
             IN ('r16', 'r17', 't_dt', 't_expr_expr1_idx', 't_ja', 't_lv', 't_two') ORDER BY 1, 2"
        ),
        [
            "r16|0|a",
            "r17|2|a",
            "t_dt|0|a",
            "t_expr_expr1_idx|0|a",
            "t_expr_expr1_idx|3|a",
            "t_ja|0|a",
            "t_ja|4|a",
            "t_lv|0|a",
            "t_lv|5|a",
            "t_two|1|a",
            "t_two|2|a",
        ]
    );
    // The table's own columns, its star and its row are as its DDL declares them.
    assert_eq!(
        lines(&mut w, "SELECT attnum, attname FROM pg_attribute WHERE attrelid = 't'::regclass AND attnum > 0 ORDER BY 1"),
        ["1|id", "2|e", "3|n", "4|j", "5|v", "6|ts"]
    );
    assert_eq!(
        lines(&mut w, "SELECT * FROM t WHERE lower(e) = 'b'"),
        ["5|b|5|{\"a\": \"x\"}|s|2026-01-03 00:00:00"]
    );
    for (st, code, words) in [
        ("CREATE INDEX r1 ON t ((now()))", "42P17", "functions in index expression must be marked IMMUTABLE"),
        ("CREATE INDEX r2 ON t ((random()))", "42P17", "functions in index expression must be marked IMMUTABLE"),
        ("CREATE INDEX r3 ON t ((e || now()::text))", "42P17", "functions in index expression must be marked IMMUTABLE"),
        ("CREATE INDEX r20 ON t ((ts::timestamptz))", "42P17", "functions in index expression must be marked IMMUTABLE"),
        ("CREATE INDEX r5 ON t ((count(*)))", "42803", "aggregate functions are not allowed in index expressions"),
        (
            "CREATE INDEX r6 ON t ((generate_series(1, n)))",
            "0A000",
            "set-returning functions are not allowed in index expressions",
        ),
        (
            "CREATE INDEX r7 ON t (lower(n))",
            "42883",
            "function lower(integer) does not exist\nHINT:  No function matches the given name and argument types. You \
             might need to add explicit type casts.",
        ),
        ("CREATE INDEX r8 ON t ((nope + 1))", "42703", "column \"nope\" does not exist"),
        ("CREATE INDEX r9 ON t ((n::xid))", "42846", "cannot cast type integer to xid"),
        (
            "CREATE INDEX r11 ON t (((n + 1)) text_pattern_ops)",
            "42804",
            "operator class \"text_pattern_ops\" does not accept data type integer",
        ),
        ("CREATE UNIQUE INDEX r12 ON t USING hash (lower(e))", "0A000", "access method \"hash\" does not support unique indexes"),
        ("CREATE INDEX r13 ON t USING hash (lower(e), n)", "0A000", "access method \"hash\" does not support multicolumn indexes"),
        ("CREATE INDEX r14 ON t ((n + 'x'))", "22P02", "invalid input syntax for type integer: \"x\""),
        (
            "CREATE INDEX r15 ON t ((row_number() OVER ()))",
            "42P20",
            "window functions are not allowed in index expressions",
        ),
        (
            "CREATE INDEX r18 ON t ((id + 1)) INCLUDE (lower(e))",
            "0A000",
            "expressions are not supported in included columns",
        ),
        ("CREATE INDEX r21 ON t ((e::int))", "22P02", "invalid input syntax for type integer: \"Ab\""),
    ] {
        assert_eq!(refusal(&mut w, st), (Some(code), words.to_string()), "{st}");
    }
}

// 18.6 (`p27/a1.sql`): a question naming an index's expression, its column written alone, by its
// table, by an alias, the call in capitals or by pg_catalog, read along each strand that keys it,
// every round its predicted pages.
#[cfg(feature = "standalone")]
#[test]
fn a_question_naming_an_index_s_expression_is_read_along_its_strand() {
    let (path, mut w) = expressed("expressed-read");
    for (q, want) in [
        ("SELECT lower(e), count(*) FROM t GROUP BY lower(e) ORDER BY 1", vec!["ab|2", "b|1", "cd|1", "|1"]),
        ("SELECT id, lower(e) FROM t WHERE lower(e) > 'ab' ORDER BY lower(e), id", vec!["5|b", "3|cd"]),
        ("SELECT lower(e), n + 1, j->>'a' FROM t ORDER BY id", vec!["ab|2|x", "ab|3|y", "cd|4|", "||", "b|6|x"]),
        ("SELECT id FROM t WHERE j ->> 'a' IS NULL ORDER BY id", vec!["3", "4"]),
    ] {
        assert_eq!(lines(&mut w, q), want, "{q}");
    }
    let named = w.execute("SELECT lower(e) FROM t WHERE lower(e) = 'b'").unwrap().answer.unwrap();
    assert_eq!(named.schema().field(0).name(), "lower");
    drop(w);
    let mut s = fresh(&path);
    for (q, orders, want) in [
        ("SELECT id FROM t WHERE lower(e) = 'ab'", &["t_le", "t_lh", "t_lower_idx", "t_two"][..], &[1, 2][..]),
        ("SELECT id FROM t WHERE lower(t.e) = 'ab'", &["t_le"], &[1, 2]),
        ("SELECT id FROM t x WHERE lower(x.e) = 'ab'", &["t_le"], &[1, 2]),
        ("SELECT id FROM t WHERE LOWER(e) = 'ab'", &["t_le"], &[1, 2]),
        ("SELECT id FROM t WHERE pg_catalog.lower(e) = 'ab'", &["t_lh"], &[1, 2]),
        ("SELECT id FROM t WHERE lower(e) > 'ab'", &["t_le"], &[3, 5]),
        ("SELECT id FROM t WHERE n + 1 = 3", &["t_n1", "t_n1h", "t_expr_idx"], &[2]),
        ("SELECT id FROM t WHERE n + 1 BETWEEN 2 AND 4", &["t_n1"], &[1, 2, 3]),
        ("SELECT id FROM t WHERE (j->>'a') = 'x'", &["t_ja", "t_jah"], &[1, 5]),
        ("SELECT id FROM t WHERE e || 'x' = 'abx'", &["t_cat"], &[2]),
        ("SELECT id FROM t WHERE upper(e) = 'AB' AND lower(e) = 'ab'", &["t_upper_lower_idx"], &[1, 2]),
    ] {
        for o in orders {
            assert_eq!(ids(&mut s, q, o), want, "{q} along {o}");
        }
        assert_eq!(ids(&mut s, q, "t_pkey"), want, "{q} along t_pkey");
    }
}

// 18.6 on 28818 (2026-12-04, `costs/tmp/k4/c51.probe`): IS NULL and IS NOT NULL of an index's
// expression are its index's conditions, an Index Scan along it.
#[cfg(feature = "standalone")]
#[test]
fn an_index_s_expression_tested_for_null_is_read_along_its_strand() {
    let (path, w) = expressed("expressed-null");
    drop(w);
    let mut s = fresh(&path);
    for (q, orders, want) in [
        ("SELECT id FROM t WHERE lower(e) IS NULL", &["t_le", "t_lower_idx"][..], &[4][..]),
        ("SELECT id FROM t WHERE lower(e) IS NOT NULL", &["t_le"], &[1, 2, 3, 5]),
        ("SELECT id FROM t WHERE j ->> 'a' IS NULL", &["t_ja"], &[3, 4]),
        ("SELECT id FROM t WHERE (n + 1) IS NULL", &["t_n1"], &[4]),
        ("SELECT id FROM t WHERE lower(e) IS NULL AND id > 2", &["t_le"], &[4]),
    ] {
        for o in orders {
            assert_eq!(ids(&mut s, q, o), want, "{q} along {o}");
            let (_, r) = s.ask(q, Some(o)).unwrap();
            assert_eq!(r.order, *o, "{q}: {r:?}");
        }
        assert_eq!(ids(&mut s, q, "t_pkey"), want, "{q} along t_pkey");
    }
}

// 18.6 (`p27/a2.sql`): a unique index on an expression refuses a second row of its key, as written
// or as changed, each in its words; NULLs are each their own; made over rows that share a key it
// is refused; of two, the one made first refuses first. Shimmy's ask 5: `rtrim(c)`.
#[cfg(feature = "standalone")]
#[test]
fn a_unique_index_on_an_expression_refuses_a_second_row_of_its_key() {
    let path = tmp("expressed-unique.snail");
    let catalog = Catalog::parse(
        "CREATE TABLE a (id int PRIMARY KEY, g int, name text); CREATE TABLE s (id int PRIMARY KEY, c text);",
    )
    .unwrap();
    write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    let shared = |index: &str, key: &str| {
        Some((
            Some("23505"),
            format!("duplicate key value violates unique constraint \"{index}\"\nDETAIL:  Key {key} already exists."),
        ))
    };
    // Each statement in 18.6's order, and its refusal where it gave one.
    for (st, refused) in [
        ("INSERT INTO a VALUES (1, 10, 'Ann'), (2, 20, 'bob'), (3, 30, 'x'), (4, 40, 'X '), (5, 50, NULL)", None),
        ("CREATE UNIQUE INDEX a_ln ON a (lower(name))", None),
        ("INSERT INTO a VALUES (6, 60, 'ANN')", shared("a_ln", "(lower(name))=(ann)")),
        ("INSERT INTO a VALUES (6, 60, NULL), (7, 70, NULL)", None),
        ("UPDATE a SET name = 'Bob' WHERE id = 1", shared("a_ln", "(lower(name))=(bob)")),
        ("UPDATE a SET name = 'BOB2' WHERE id = 1", None),
        ("CREATE UNIQUE INDEX a_two ON a (g, lower(name))", None),
        ("INSERT INTO a VALUES (10, 30, 'X')", shared("a_ln", "(lower(name))=(x)")),
        ("CREATE UNIQUE INDEX s_c ON s (rtrim(c))", None),
        ("INSERT INTO s VALUES (1, 'ab'), (2, 'cd  ')", None),
        ("INSERT INTO s VALUES (3, 'ab  ')", shared("s_c", "(rtrim(c))=(ab)")),
        ("INSERT INTO s VALUES (3, 'cd')", shared("s_c", "(rtrim(c))=(cd)")),
    ] {
        match refused {
            None => {
                w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
            }
            Some(why) => assert_eq!(refusal(&mut w, st), why, "{st}"),
        }
    }
    assert_eq!(
        refusal(&mut w, "CREATE UNIQUE INDEX a_dup ON a ((g / 100))"),
        (
            Some("23505"),
            "could not create unique index \"a_dup\"\nDETAIL:  Key ((g / 100))=(0) is duplicated.".to_string()
        )
    );
    for (q, want) in [
        ("SELECT id, name FROM a ORDER BY id", vec!["1|BOB2", "2|bob", "3|x", "4|X ", "5|", "6|", "7|"]),
        ("SELECT id FROM a WHERE lower(name) = 'ann'", vec![]),
        ("SELECT id FROM s WHERE rtrim(c) = 'cd'", vec!["2"]),
        ("SELECT id FROM s WHERE rtrim(c) = rtrim('ab   ')", vec!["1"]),
    ] {
        assert_eq!(lines(&mut w, q), want, "{q}");
    }
}

// 18.6 (`p27/a2.sql`): an expression under `text_pattern_ops`, read by a pattern's fixed prefix
// and `~>=~`; an expression compared in a partial index's predicate, and one keyed under a
// predicate, each read along its strand where a question implies the predicate.
#[cfg(feature = "standalone")]
#[test]
fn an_expression_under_a_pattern_class_or_in_a_predicate_is_read_as_postgresql_reads_it() {
    let path = tmp("expressed-partial.snail");
    let catalog = Catalog::parse("CREATE TABLE a (id int PRIMARY KEY, g int, name text);").unwrap();
    write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for st in [
        "INSERT INTO a VALUES (1, 10, 'BOB2'), (2, 20, 'bob'), (3, 30, 'x'), (4, 40, 'X '), (5, 50, NULL), \
         (6, 60, NULL), (7, 70, NULL), (8, 90, 'ann')",
        "CREATE INDEX a_lp ON a (lower(name) text_pattern_ops)",
        "CREATE INDEX a_pg ON a (g) WHERE lower(name) = 'x'",
        "CREATE INDEX a_pe ON a (lower(name)) WHERE g > 15",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    for (q, want) in [
        (
            "SELECT pg_get_indexdef('a_lp'::regclass)",
            "CREATE INDEX a_lp ON public.a USING btree (lower(name) text_pattern_ops)",
        ),
        (
            "SELECT pg_get_indexdef('a_pg'::regclass)",
            "CREATE INDEX a_pg ON public.a USING btree (g) WHERE (lower(name) = 'x'::text)",
        ),
        (
            "SELECT pg_get_indexdef('a_pe'::regclass)",
            "CREATE INDEX a_pe ON public.a USING btree (lower(name)) WHERE (g > 15)",
        ),
    ] {
        assert_eq!(lines(&mut w, q), [want], "{q}");
    }
    drop(w);
    let mut s = fresh(&path);
    for (q, order, want) in [
        ("SELECT id FROM a WHERE lower(name) LIKE 'b%'", "a_lp", &[1, 2][..]),
        ("SELECT id FROM a WHERE lower(name) ~>=~ 'b'", "a_lp", &[1, 2, 3, 4]),
        ("SELECT id FROM a WHERE lower(name) = 'x' AND g > 0", "a_pg", &[3]),
        ("SELECT id FROM a WHERE lower(name) = 'x' AND g > 15", "a_pe", &[3]),
    ] {
        assert_eq!(ids(&mut s, q, order), want, "{q} along {order}");
        assert_eq!(ids(&mut s, q, "a_pkey"), want, "{q} along a_pkey");
    }
    drop(s);
    // A row written routed into and out of the partial strand by its expression (`p27/a6.sql`).
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO a VALUES (9, 95, 'X')").unwrap();
    w.execute("UPDATE a SET name = 'y' WHERE id = 3").unwrap();
    drop(w);
    let mut s = fresh(&path);
    let q = "SELECT id FROM a WHERE lower(name) = 'x' AND g > 0";
    assert_eq!(ids(&mut s, q, "a_pg"), [9]);
    assert_eq!(ids(&mut s, q, "a_pkey"), [9]);
}

// 18.6 (`p27/a2.sql`, `a3.sql`): RENAME COLUMN, ALTER COLUMN TYPE and DROP COLUMN followed into
// each index on an expression of the column; and the table's own columns, its star, its row, its
// RETURNING and an INSERT's places, those its DDL declares, through ADD COLUMN and DROP INDEX.
#[cfg(feature = "standalone")]
#[test]
fn the_ddl_around_an_index_on_an_expression_follows_it_as_postgresql_does() {
    let path = tmp("expressed-ddl.snail");
    let catalog = Catalog::parse(
        "CREATE TABLE a (id int PRIMARY KEY, g int, name text); CREATE TABLE h (id int PRIMARY KEY, e text);",
    )
    .unwrap();
    write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for st in [
        "INSERT INTO a VALUES (1, 10, 'BOB2'), (2, 20, 'bob'), (3, 30, 'x')",
        "CREATE UNIQUE INDEX a_ln ON a (lower(name))",
        "CREATE INDEX a_lp ON a (lower(name) text_pattern_ops)",
        "CREATE INDEX a_pg ON a (g) WHERE lower(name) = 'x'",
        "CREATE INDEX a_pe ON a (lower(name)) WHERE g > 15",
        "CREATE UNIQUE INDEX a_two ON a (g, lower(name))",
        "ALTER TABLE a RENAME COLUMN name TO nm",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    let defs = "SELECT c.relname, pg_get_indexdef(c.oid) FROM pg_index x JOIN pg_class c ON c.oid = \
                x.indexrelid WHERE x.indrelid = 'a'::regclass ORDER BY 1";
    assert_eq!(
        lines(&mut w, defs),
        [
            "a_ln|CREATE UNIQUE INDEX a_ln ON public.a USING btree (lower(nm))",
            "a_lp|CREATE INDEX a_lp ON public.a USING btree (lower(nm) text_pattern_ops)",
            "a_pe|CREATE INDEX a_pe ON public.a USING btree (lower(nm)) WHERE (g > 15)",
            "a_pg|CREATE INDEX a_pg ON public.a USING btree (g) WHERE (lower(nm) = 'x'::text)",
            "a_pkey|CREATE UNIQUE INDEX a_pkey ON public.a USING btree (id)",
            "a_two|CREATE UNIQUE INDEX a_two ON public.a USING btree (g, lower(nm))",
        ]
    );
    w.execute("ALTER TABLE a ALTER COLUMN nm TYPE varchar(30)").unwrap();
    assert_eq!(
        lines(&mut w, defs),
        [
            "a_ln|CREATE UNIQUE INDEX a_ln ON public.a USING btree (lower((nm)::text))",
            "a_lp|CREATE INDEX a_lp ON public.a USING btree (lower((nm)::text) text_pattern_ops)",
            "a_pe|CREATE INDEX a_pe ON public.a USING btree (lower((nm)::text)) WHERE (g > 15)",
            "a_pg|CREATE INDEX a_pg ON public.a USING btree (g) WHERE (lower((nm)::text) = 'x'::text)",
            "a_pkey|CREATE UNIQUE INDEX a_pkey ON public.a USING btree (id)",
            "a_two|CREATE UNIQUE INDEX a_two ON public.a USING btree (g, lower((nm)::text))",
        ]
    );
    assert_eq!(lines(&mut w, "SELECT id FROM a WHERE lower(nm) = 'bob'"), ["2"]);
    w.execute("ALTER TABLE a DROP COLUMN nm").unwrap();
    assert_eq!(
        lines(&mut w, defs),
        ["a_pkey|CREATE UNIQUE INDEX a_pkey ON public.a USING btree (id)"]
    );
    w.execute("INSERT INTO a VALUES (4, 40)").unwrap();
    assert_eq!(lines(&mut w, "SELECT * FROM a ORDER BY id"), ["1|10", "2|20", "3|30", "4|40"]);
    for (st, want) in [
        ("CREATE INDEX h_le ON h (lower(e))", vec![]),
        ("INSERT INTO h VALUES (1, 'Ab')", vec![]),
        ("INSERT INTO h VALUES (2, 'Cd') RETURNING *", vec!["2|Cd"]),
        ("SELECT * FROM h ORDER BY id", vec!["1|Ab", "2|Cd"]),
        ("SELECT h FROM h ORDER BY id", vec!["(1,Ab)", "(2,Cd)"]),
        ("SELECT h.* FROM h ORDER BY id", vec!["1|Ab", "2|Cd"]),
        (
            "SELECT attnum, attname FROM pg_attribute WHERE attrelid = 'h'::regclass AND attnum > 0 ORDER BY 1",
            vec!["1|id", "2|e"],
        ),
        (
            "SELECT column_name FROM information_schema.columns WHERE table_name = 'h' ORDER BY ordinal_position",
            vec!["id", "e"],
        ),
        ("UPDATE h SET e = 'EF' WHERE id = 2 RETURNING *", vec!["2|EF"]),
        ("SELECT id, lower(e) FROM h ORDER BY lower(e)", vec!["1|ab", "2|ef"]),
        ("ALTER TABLE h ADD COLUMN z int", vec![]),
        ("INSERT INTO h VALUES (4, 'Gh', 9)", vec![]),
        ("SELECT * FROM h ORDER BY id", vec!["1|Ab|", "2|EF|", "4|Gh|9"]),
        ("SELECT id FROM h WHERE lower(e) = 'gh'", vec!["4"]),
        ("DROP INDEX h_le", vec![]),
        ("SELECT * FROM h ORDER BY id", vec!["1|Ab|", "2|EF|", "4|Gh|9"]),
        ("SELECT id FROM h WHERE lower(e) = 'gh'", vec!["4"]),
    ] {
        let done = w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
        let got: Vec<String> = match done.answer {
            None => Vec::new(),
            Some(b) => w
                .text_of(&b)
                .unwrap()
                .into_iter()
                .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
                .collect(),
        };
        assert_eq!(got, want, "{st}");
    }
    assert_eq!(
        refusal(&mut w, "INSERT INTO h VALUES (3, 'x', 'y', 'z')"),
        (Some("42601"), "INSERT has more expressions than target columns".to_string())
    );
}

// A DDL given whole to `write` with an index on an expression of its rows' columns: each row's key
// computed from the row as it lands, read along the strand; two rows of one key refused in 18.6's
// words for a unique key (`p27/a2.sql`, shimmy's ask 5).
#[test]
fn write_keys_an_index_on_an_expression_from_the_rows_it_is_given() {
    let catalog = Catalog::parse(
        "CREATE TABLE s (id int PRIMARY KEY, c text); CREATE UNIQUE INDEX s_c ON s (rtrim(c));",
    )
    .unwrap();
    let n = 2048i64;
    let rows = |c: Vec<Option<String>>| Rows {
        columns: vec![Values::Int((0..c.len() as i64).map(Some).collect()), Values::Text(c)],
    };
    let path = tmp("expressed-write.snail");
    let padded: Vec<Option<String>> = (0..n).map(|i| Some(format!("k{i}{}", " ".repeat((i % 3) as usize)))).collect();
    write(&path, &catalog, &[("s".into(), rows(padded))]).unwrap();
    let mut s = fresh(&path);
    for (q, want) in [
        ("SELECT id FROM s WHERE rtrim(c) = 'k7'", &[7][..]),
        ("SELECT id FROM s WHERE rtrim(c) = 'k1001'", &[1001]),
        ("SELECT id FROM s WHERE rtrim(c) BETWEEN 'k2000' AND 'k2003'", &[2000, 2001, 2002, 2003]),
    ] {
        assert_eq!(ids(&mut s, q, "s_c"), want, "{q} along s_c");
        assert_eq!(ids(&mut s, q, "s_pkey"), want, "{q} along s_pkey");
    }
    let shared = vec![Some("ab".to_string()), Some("ab  ".to_string())];
    let e = write(&tmp("expressed-write-shared.snail"), &catalog, &[("s".into(), rows(shared))]).unwrap_err();
    assert_eq!(
        e.to_string(),
        "duplicate key value violates unique constraint \"s_c\"\nDETAIL:  Key (rtrim(c))=(ab) already exists."
    );
}

// An EXCLUDE's refusal carries 18.6's DETAIL: the row's key, an expression's level as written, and
// the key of the row it conflicts with (`p31/x1.out`).
#[cfg(feature = "standalone")]
#[test]
fn an_exclude_s_refusal_names_both_keys_as_postgresql_does() {
    let path = tmp("exclude-detail.snail");
    let catalog = Catalog::parse(
        "CREATE SCHEMA s; \
         CREATE TABLE s.y (room text, lo int, hi int, EXCLUDE USING gist (int4range(lo, hi) WITH &&)); \
         CREATE TABLE s.w (c circle, EXCLUDE USING gist (c WITH &&)); \
         CREATE TABLE s.x (id integer, ex int4range);",
    )
    .unwrap();
    write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for st in [
        "INSERT INTO s.y VALUES ('a', 1, 5), ('b', 6, 7)",
        "INSERT INTO s.w VALUES ('<(0,0),2>')",
        "INSERT INTO s.x VALUES (1, '[1,3)'), (2, '[2,9)')",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    let conflict = "conflicting key value violates exclusion constraint";
    assert_eq!(
        refusal(&mut w, "ALTER TABLE s.x ADD CONSTRAINT tx EXCLUDE USING gist (ex WITH &&)"),
        (
            Some("23P01"),
            "could not create exclusion constraint \"tx\"\nDETAIL:  Key (ex)=([1,3)) conflicts with key \
             (ex)=([2,9))."
                .to_string()
        )
    );
    w.execute("DELETE FROM s.x WHERE id = 2").unwrap();
    w.execute("ALTER TABLE s.x ADD CONSTRAINT tx EXCLUDE USING gist (ex WITH &&)").unwrap();
    w.execute("UPDATE s.x SET ex = '[0,10)' WHERE id = 1").unwrap();
    for (sql, detail) in [
        (
            "INSERT INTO s.x VALUES (4, '[5,7)'), (5, '[6,8)')",
            "\"tx\"\nDETAIL:  Key (ex)=([5,7)) conflicts with existing key (ex)=([0,10)).",
        ),
        (
            "INSERT INTO s.y VALUES ('a', 4, 9)",
            "\"y_int4range_excl\"\nDETAIL:  Key (int4range(lo, hi))=([4,9)) conflicts with existing key \
             (int4range(lo, hi))=([1,5)).",
        ),
        (
            "INSERT INTO s.w VALUES ('<(1,1),1>')",
            "\"w_c_excl\"\nDETAIL:  Key (c)=(<(1,1),1>) conflicts with existing key (c)=(<(0,0),2>).",
        ),
    ] {
        assert_eq!(refusal(&mut w, sql), (Some("23P01"), format!("{conflict} {detail}")), "{sql}");
    }
}

/// A table and the GIN, GiST, SP-GiST and BRIN indexes on expressions 18.6 made over its 200 rows
/// (`p31/b1.sql`), made over them in a session, a snail of release 18.
#[cfg(feature = "standalone")]
const EXPRESSED: [&str; 18] = [
    "CREATE INDEX g_ts ON g USING gin (to_tsvector('simple', e))",
    "CREATE INDEX g_arr ON g USING gin (string_to_array(e, ' '))",
    "CREATE INDEX g_jt ON g USING gin ((j -> 'tags'))",
    "CREATE INDEX g_jp ON g USING gin ((j -> 'tags') jsonb_path_ops)",
    "CREATE INDEX g_rg ON g USING gist (int4range(lo, hi))",
    "CREATE INDEX g_pt ON g USING gist (point(x, y))",
    "CREATE INDEX g_bx ON g USING gist (box(point(x, y), point(x + 1, y + 1)))",
    "CREATE INDEX g_sp ON g USING spgist (point(x, y))",
    "CREATE INDEX g_spt ON g USING spgist (lower(e))",
    "CREATE INDEX g_spr ON g USING spgist (int4range(lo, hi))",
    "CREATE INDEX g_br ON g USING brin ((n + 1))",
    "CREATE INDEX g_brd ON g USING brin (date_trunc('day', ts)) WITH (pages_per_range = 2)",
    "CREATE INDEX g_brt ON g USING brin (lower(e) text_minmax_ops)",
    "CREATE INDEX g_brp ON g USING brin ((n * 2) int4_minmax_multi_ops)",
    "CREATE INDEX g_brb ON g USING brin ((n % 13) int4_bloom_ops)",
    "CREATE INDEX g_gp ON g USING gist (point(x, y)) WHERE n > 10",
    "CREATE INDEX ON g USING brin ((n - 1), (n + 2))",
    "CREATE INDEX r6 ON g USING gist (int4range(lo, hi)) INCLUDE (n)",
];

/// The table of `EXPRESSED`, its rows inserted, then its indexes made over them: written with them
/// in its DDL where `declared`, else made in the session after the rows.
#[cfg(feature = "standalone")]
fn expressed_by_method(name: &str, declared: bool) -> Snail {
    let path = tmp(&format!("{name}.snail"));
    let table = "CREATE TABLE g (id int PRIMARY KEY, e text, n int, lo int, hi int, x float8, \
                 y float8, j jsonb, ts timestamp);";
    let ddl = match declared {
        true => format!("{table} {};", EXPRESSED.join("; ")),
        false => table.to_string(),
    };
    let catalog = Catalog::parse(&ddl).unwrap_or_else(|e| panic!("{e}"));
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute(
        "INSERT INTO g SELECT i, 'w' || (i % 7) || ' z' || (i % 3), i, i, i + (i % 5), i % 10, \
         i / 10, jsonb_build_object('a', i % 4, 'tags', jsonb_build_array('t' || (i % 3))), \
         timestamp '2026-01-01' + i * interval '7 hours' FROM generate_series(1, 200) i",
    )
    .unwrap();
    if !declared {
        for st in EXPRESSED {
            w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
        }
    }
    w
}

// Each index printed and catalogued as 18.6 (`p31/b1.out`): every key 0 in indkey, its operator
// class, an expression's key named and typed as 18.6 names it and as its class stores it; each
// question over the expressions answered alike, whether the rows came before the index or after.
#[cfg(feature = "standalone")]
#[test]
fn gin_gist_sp_gist_and_brin_on_an_expression_are_made_printed_and_read_as_postgresql_s() {
    let defs = [
        "g_arr|CREATE INDEX g_arr ON public.g USING gin (string_to_array(e, ' '::text))|0|10064|100",
        "g_br|CREATE INDEX g_br ON public.g USING brin (((n + 1)))|0|10104|0",
        "g_brb|CREATE INDEX g_brb ON public.g USING brin (((n % 13)) int4_bloom_ops)|0|10106|0",
        "g_brd|CREATE INDEX g_brd ON public.g USING brin (date_trunc('day'::text, ts)) WITH (pages_per_range='2')|0|10139|0",
        "g_brp|CREATE INDEX g_brp ON public.g USING brin (((n * 2)) int4_minmax_multi_ops)|0|10105|0",
        "g_brt|CREATE INDEX g_brt ON public.g USING brin (lower(e))|0|10107|100",
        "g_bx|CREATE INDEX g_bx ON public.g USING gist (box(point(x, y), point((x + (1)::double precision), (y + (1)::double precision))))|0|10060|0",
        "g_expr_expr1_idx|CREATE INDEX g_expr_expr1_idx ON public.g USING brin (((n - 1)), ((n + 2)))|0 0|10104 10104|0 0",
        "g_gp|CREATE INDEX g_gp ON public.g USING gist (point(x, y)) WHERE (n > 10)|0|10061|0",
        "g_jp|CREATE INDEX g_jp ON public.g USING gin (((j -> 'tags'::text)) jsonb_path_ops)|0|10091|0",
        "g_jt|CREATE INDEX g_jt ON public.g USING gin (((j -> 'tags'::text)))|0|10090|0",
        "g_pkey|CREATE UNIQUE INDEX g_pkey ON public.g USING btree (id)|1|1978|0",
        "g_pt|CREATE INDEX g_pt ON public.g USING gist (point(x, y))|0|10061|0",
        "g_rg|CREATE INDEX g_rg ON public.g USING gist (int4range(lo, hi))|0|10078|0",
        "g_sp|CREATE INDEX g_sp ON public.g USING spgist (point(x, y))|0|10084|0",
        "g_spr|CREATE INDEX g_spr ON public.g USING spgist (int4range(lo, hi))|0|10079|0",
        "g_spt|CREATE INDEX g_spt ON public.g USING spgist (lower(e))|0|10086|100",
        "g_ts|CREATE INDEX g_ts ON public.g USING gin (to_tsvector('simple'::regconfig, e))|0|10073|0",
        "r6|CREATE INDEX r6 ON public.g USING gist (int4range(lo, hi)) INCLUDE (n)|0 3|10078|0",
    ];
    let attributes = [
        "g_arr|1|string_to_array|text|100",
        "g_br|1|expr|integer|0",
        "g_brb|1|expr|integer|0",
        "g_brd|1|date_trunc|timestamp without time zone|0",
        "g_brp|1|expr|integer|0",
        "g_brt|1|lower|text|100",
        "g_bx|1|box|box|0",
        "g_expr_expr1_idx|1|expr|integer|0",
        "g_expr_expr1_idx|2|expr1|integer|0",
        "g_gp|1|point|box|0",
        "g_jp|1|expr|integer|0",
        "g_jt|1|expr|text|0",
        "g_pkey|1|id|integer|0",
        "g_pt|1|point|box|0",
        "g_rg|1|int4range|int4range|0",
        "g_sp|1|point|point|0",
        "g_spr|1|int4range|int4range|0",
        "g_spt|1|lower|text|100",
        "g_ts|1|to_tsvector|text|0",
        "r6|1|int4range|int4range|0",
        "r6|2|n|integer|0",
    ];
    let reads = [
        ("SELECT count(*) FROM g WHERE to_tsvector('simple', e) @@ to_tsquery('simple', 'w3 & z1')", "10"),
        ("SELECT count(*) FROM g WHERE string_to_array(e, ' ') @> ARRAY['w2']", "29"),
        ("SELECT count(*) FROM g WHERE j -> 'tags' @> '[\"t1\"]'", "67"),
        ("SELECT count(*) FROM g WHERE j -> 'tags' ? 't2'", "67"),
        ("SELECT count(*) FROM g WHERE int4range(lo, hi) && int4range(50, 52)", "3"),
        ("SELECT count(*) FROM g WHERE int4range(lo, hi) @> 77", "2"),
        ("SELECT count(*) FROM g WHERE point(x, y) <@ box '((2,2),(4,4))'", "9"),
        ("SELECT string_agg(id::text, ',') FROM (SELECT id FROM g ORDER BY point(x, y) <-> point '(3.2, 7.9)', id LIMIT 3) s", "83,84,73"),
        ("SELECT count(*) FROM g WHERE box(point(x, y), point(x + 1, y + 1)) && box '((0,0),(1,1))'", "3"),
        ("SELECT count(*) FROM g WHERE lower(e) ^@ 'w3'", "29"),
        ("SELECT count(*) FROM g WHERE lower(e) = 'w3 z0'", "10"),
        ("SELECT count(*) FROM g WHERE n + 1 BETWEEN 20 AND 30", "11"),
        ("SELECT count(*) FROM g WHERE date_trunc('day', ts) = '2026-01-10'", "4"),
        ("SELECT count(*) FROM g WHERE n % 13 = 4", "16"),
    ];
    for declared in [false, true] {
        let mut w = expressed_by_method(&format!("expressed-methods-{declared}"), declared);
        assert_eq!(
            lines(
                &mut w,
                "SELECT indexrelid::regclass::text, pg_get_indexdef(indexrelid), indkey::text, \
                 indclass::text, indcollation::text FROM pg_index WHERE indrelid = 'g'::regclass \
                 ORDER BY 1"
            ),
            defs,
            "declared {declared}"
        );
        assert_eq!(
            lines(
                &mut w,
                "SELECT c.relname::text, a.attnum, a.attname::text, a.atttypid::regtype::text, \
                 a.attcollation FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid JOIN \
                 pg_index i ON i.indexrelid = c.oid WHERE i.indrelid = 'g'::regclass AND a.attnum > 0 \
                 ORDER BY 1, 2"
            ),
            attributes,
            "declared {declared}"
        );
        for (sql, want) in reads {
            assert_eq!(lines(&mut w, sql), [want], "{sql}, declared {declared}");
        }
    }
    let mut w = expressed_by_method("expressed-methods-ddl", false);
    for (sql, code, words) in [
        ("CREATE INDEX r1 ON g USING gin (lower(e))", "42704", "data type text has no default operator class for access method \"gin\"\nHINT:  You must specify an operator class for the index or define a default operator class for the data type."),
        ("CREATE INDEX r2 ON g USING gist (lower(e))", "42704", "data type text has no default operator class for access method \"gist\"\nHINT:  You must specify an operator class for the index or define a default operator class for the data type."),
        ("CREATE INDEX r3 ON g USING brin (point(x, y))", "42704", "data type point has no default operator class for access method \"brin\"\nHINT:  You must specify an operator class for the index or define a default operator class for the data type."),
        ("CREATE INDEX r4 ON g USING spgist ((n + 1))", "42704", "data type integer has no default operator class for access method \"spgist\"\nHINT:  You must specify an operator class for the index or define a default operator class for the data type."),
        ("CREATE INDEX r5 ON g USING gin (to_tsvector(e))", "42P17", "functions in index expression must be marked IMMUTABLE"),
        ("CREATE INDEX r7 ON g USING gin ((now()::text))", "42P17", "functions in index expression must be marked IMMUTABLE"),
        ("CREATE INDEX r8 ON g USING gist ((random()::int4 + n))", "42P17", "functions in index expression must be marked IMMUTABLE"),
        ("CREATE INDEX r9 ON g USING brin ((n + 1) DESC)", "0A000", "access method \"brin\" does not support ASC/DESC options"),
        ("CREATE UNIQUE INDEX r10 ON g USING gist (int4range(lo, hi))", "0A000", "access method \"gist\" does not support unique indexes"),
    ] {
        assert_eq!(refusal(&mut w, sql), (Some(code), words.to_string()), "{sql}");
    }
    // A column renamed is renamed in each expression; one dropped drops the indexes over it.
    w.execute("ALTER TABLE g RENAME COLUMN e TO f").unwrap();
    assert_eq!(
        lines(
            &mut w,
            "SELECT indexrelid::regclass::text, pg_get_indexdef(indexrelid) FROM pg_index WHERE \
             indrelid = 'g'::regclass AND indexrelid::regclass::text IN ('g_ts', 'g_spt', 'g_brt', \
             'g_arr') ORDER BY 1"
        ),
        [
            "g_arr|CREATE INDEX g_arr ON public.g USING gin (string_to_array(f, ' '::text))",
            "g_brt|CREATE INDEX g_brt ON public.g USING brin (lower(f))",
            "g_spt|CREATE INDEX g_spt ON public.g USING spgist (lower(f))",
            "g_ts|CREATE INDEX g_ts ON public.g USING gin (to_tsvector('simple'::regconfig, f))",
        ]
    );
    w.execute("ALTER TABLE g DROP COLUMN lo").unwrap();
    assert_eq!(
        lines(
            &mut w,
            "SELECT string_agg(indexrelid::regclass::text, ',' ORDER BY indexrelid::regclass::text) \
             FROM pg_index WHERE indrelid = 'g'::regclass"
        ),
        ["g_arr,g_br,g_brb,g_brd,g_brp,g_brt,g_bx,g_expr_expr1_idx,g_gp,g_jp,g_jt,g_pkey,g_pt,g_sp,g_spt,g_ts"]
    );
    w.execute(
        "INSERT INTO g VALUES (500, 'w3 z1', 500, 3, 3, 3, '{\"tags\": [\"t9\"]}', '2026-01-10 03:00')",
    )
    .unwrap();
    for (sql, want) in [
        ("SELECT count(*) FROM g WHERE to_tsvector('simple', f) @@ to_tsquery('simple', 'w3 & z1')", "11"),
        ("SELECT count(*) FROM g WHERE j -> 'tags' @> '[\"t9\"]'", "1"),
    ] {
        assert_eq!(lines(&mut w, sql), [want], "{sql}");
    }
}

// An index's key calling a function of another snail is refused by name, whatever its method.
#[cfg(feature = "standalone")]
#[test]
fn an_index_calling_another_snail_s_function_is_refused_by_name() {
    let paths = weather::released_apart(
        "methods-apart",
        &[
            "CREATE SCHEMA x; CREATE FUNCTION x.f(integer) RETURNS integer LANGUAGE sql IMMUTABLE \
             RETURN $1 + 1; CREATE TABLE x.r (id int);",
            "CREATE SCHEMA s; CREATE TABLE s.a (id int, e text);",
        ],
        18,
    );
    let mut w =
        warren_snail::read::Snails::open_writing(&[paths[0].as_path(), paths[1].as_path()]).unwrap();
    for (sql, shown) in [
        ("CREATE INDEX a_f ON s.a ((x.f(id)))", "a_f"),
        ("CREATE INDEX a_g ON s.a USING brin ((x.f(id) + 1))", "a_g"),
        ("CREATE INDEX ON s.a USING gist (int4range(id, x.f(id)))", "an index on s.a"),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!(
            e.to_string(),
            format!(
                "CREATE INDEX {shown} is refused: it calls x.f, a function of the snail of schema \
                 \"x\", and a snail's DDL reads its own tables"
            ),
            "{sql}"
        );
    }
}

// An EXCLUDE added to a table of the public schema, its name written bare or qualified, as 18.6
// adds it (`p31b/x1.sql`).
#[cfg(feature = "standalone")]
#[test]
fn an_exclude_added_to_a_table_of_the_public_schema_is_made_as_postgresql_makes_it() {
    let path = tmp("exclude-public.snail");
    let catalog = Catalog::parse("CREATE TABLE x (id integer, ex int4range);").unwrap();
    write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("ALTER TABLE x ADD CONSTRAINT tx EXCLUDE USING gist (ex WITH &&)").unwrap();
    w.execute("ALTER TABLE public.x ADD CONSTRAINT tx2 EXCLUDE USING gist (ex WITH &&)").unwrap();
    assert_eq!(
        lines(
            &mut w,
            "SELECT conname, pg_get_constraintdef(oid) FROM pg_constraint \
             WHERE conrelid = 'x'::regclass ORDER BY 1"
        ),
        ["tx|EXCLUDE USING gist (ex WITH &&)", "tx2|EXCLUDE USING gist (ex WITH &&)"]
    );
}

// A partial index over IS JSON, and a GIN index over the configuration `english`, made, printed
// and read as 18.6 makes, prints and reads them; a key of a type with no default operator class
// refused with 18.6's HINT (`p31b/m1.sql`).
#[cfg(feature = "standalone")]
#[test]
fn a_partial_index_over_is_json_and_an_index_over_english_are_made_as_postgresql_makes_them() {
    let path = tmp("json-english.snail");
    let catalog = Catalog::parse("CREATE SCHEMA s; CREATE TABLE s.d (id int, t text);").unwrap();
    write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for st in [
        "INSERT INTO s.d VALUES (1, '{\"a\": 1}'), (2, 'cats running'), (3, NULL), (4, '[1, 2]')",
        "CREATE INDEX d_j ON s.d (id) WHERE t IS JSON",
        "CREATE INDEX d_k ON s.d (id) WHERE t IS NOT JSON OBJECT",
        "CREATE INDEX d_e ON s.d USING gin (to_tsvector('english', t))",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    assert_eq!(
        lines(
            &mut w,
            "SELECT pg_get_indexdef(c.oid) FROM pg_class c \
             WHERE relname IN ('d_j', 'd_k', 'd_e') ORDER BY relname"
        ),
        [
            "CREATE INDEX d_e ON s.d USING gin (to_tsvector('english'::regconfig, t))",
            "CREATE INDEX d_j ON s.d USING btree (id) WHERE (t IS JSON)",
            "CREATE INDEX d_k ON s.d USING btree (id) WHERE (NOT (t IS JSON OBJECT))",
        ]
    );
    assert_eq!(lines(&mut w, "SELECT id FROM s.d WHERE t IS JSON ORDER BY 1"), ["1", "4"]);
    assert_eq!(lines(&mut w, "SELECT id FROM s.d WHERE t IS NOT JSON OBJECT ORDER BY 1"), ["2", "4"]);
    assert_eq!(
        lines(&mut w, "SELECT id FROM s.d WHERE to_tsvector('english', t) @@ 'cat'::tsquery ORDER BY 1"),
        ["2"]
    );
    let hint = "\nHINT:  You must specify an operator class for the index or define a default operator \
         class for the data type.";
    for (sql, method) in [
        ("CREATE INDEX r10 ON s.d ((point(id, id)))", "btree"),
        ("CREATE INDEX r11 ON s.d USING hash ((point(id, id)))", "hash"),
    ] {
        assert_eq!(
            refusal(&mut w, sql),
            (
                Some("42704"),
                format!("data type point has no default operator class for access method \"{method}\"{hint}")
            ),
            "{sql}"
        );
    }
}

#[cfg(feature = "standalone")]
#[test]
fn an_index_on_the_table_s_whole_row_keeps_it_as_postgresql_s_does() {
    use weather::Session;
    let path = tmp("whole-row.snail");
    write(&path, &Catalog::parse("CREATE SCHEMA s; CREATE TABLE s.t (a int, b text);").unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    let rows = |w: &mut Snail, sql: &str| -> Vec<String> {
        let done = w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        let b = done.answer.map(|b| w.text_of(&b).unwrap()).unwrap_or_default();
        b.into_iter()
            .map(|r| r.into_iter().map(|v| v.unwrap_or_default()).collect::<Vec<_>>().join("|"))
            .collect()
    };
    let refused = |w: &mut Snail, sql: &str| -> String {
        w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken")).to_string()
    };
    rows(&mut w, "INSERT INTO s.t VALUES (1, 'a'), (2, NULL), (NULL, NULL), (3, 'c')");
    for sql in [
        "CREATE INDEX r19 ON s.t ((t))",
        "CREATE INDEX r20 ON s.t ((t), a)",
        "CREATE UNIQUE INDEX r21 ON s.t ((t))",
        "CREATE INDEX r22 ON s.t USING hash ((t))",
        "CREATE INDEX r23 ON s.t ((t.*))",
        "CREATE INDEX r24 ON s.t (((t).a))",
        "CREATE INDEX r25 ON s.t ((t)) WHERE a > 1",
        "CREATE INDEX r26 ON s.t ((t) DESC NULLS FIRST)",
    ] {
        rows(&mut w, sql);
    }
    let defs = "SELECT pg_get_indexdef(c.oid) FROM pg_class c WHERE c.relname ~ '^r2[0-6]$|^r19$' ORDER BY c.relname";
    assert_eq!(
        rows(&mut w, defs),
        [
            "CREATE INDEX r19 ON s.t USING btree ((t.*))",
            "CREATE INDEX r20 ON s.t USING btree ((t.*), a)",
            "CREATE UNIQUE INDEX r21 ON s.t USING btree ((t.*))",
            "CREATE INDEX r22 ON s.t USING hash ((t.*))",
            "CREATE INDEX r23 ON s.t USING btree ((t.*))",
            "CREATE INDEX r24 ON s.t USING btree (a)",
            "CREATE INDEX r25 ON s.t USING btree ((t.*)) WHERE (a > 1)",
            "CREATE INDEX r26 ON s.t USING btree ((t.*) DESC)",
        ]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT c.relname, a.attnum, a.attname, format_type(a.atttypid, a.atttypmod), a.attlen \
             FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid \
             WHERE c.relname IN ('r19', 'r20', 'r22') ORDER BY 1, a.attnum"
        ),
        ["r19|1|t|s.t|-1", "r20|1|t|s.t|-1", "r20|2|a|integer|4", "r22|1|t|integer|4"]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT c.relname, indkey, pg_get_expr(indexprs, indrelid), indclass::text \
             FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid \
             WHERE c.relname IN ('r19', 'r20', 'r22') ORDER BY 1"
        ),
        ["r19|0|t.*|10034", "r20|0 1|t.*|10034 1978", "r22|0|t.*|10035"]
    );
    assert_eq!(rows(&mut w, "SELECT a, b FROM s.t WHERE t = ROW(1, 'a')::s.t"), ["1|a"]);
    for (sql, key) in [
        ("INSERT INTO s.t VALUES (1, 'a')", "(1,a)"),
        ("INSERT INTO s.t VALUES (2, NULL)", "(2,)"),
        ("INSERT INTO s.t VALUES (NULL, NULL)", "(,)"),
    ] {
        assert_eq!(
            refused(&mut w, sql),
            format!("duplicate key value violates unique constraint \"r21\"\nDETAIL:  Key ((t.*))=({key}) already exists."),
            "{sql}"
        );
    }
    // The kept row follows the table's columns through each change, and its name.
    rows(&mut w, "ALTER TABLE s.t ADD COLUMN c int");
    assert_eq!(rows(&mut w, "SELECT a FROM s.t WHERE t = ROW(1, 'a', NULL)::s.t"), ["1"]);
    rows(&mut w, "INSERT INTO s.t VALUES (1, 'a', 5)");
    rows(&mut w, "ALTER TABLE s.t DROP COLUMN b");
    assert_eq!(
        refused(&mut w, "INSERT INTO s.t VALUES (3, NULL)"),
        "duplicate key value violates unique constraint \"r21\"\nDETAIL:  Key ((t.*))=((3,)) already exists."
    );
    rows(&mut w, "ALTER TABLE s.t ALTER COLUMN a TYPE bigint");
    assert_eq!(rows(&mut w, "SELECT t FROM s.t ORDER BY t"), ["(1,5)", "(1,)", "(2,)", "(3,)", "(,)"]);
    rows(&mut w, "ALTER TABLE s.t RENAME COLUMN a TO aa");
    rows(&mut w, "ALTER TABLE s.t RENAME TO tt");
    assert_eq!(rows(&mut w, "SELECT pg_get_indexdef('s.r19'::regclass)"), ["CREATE INDEX r19 ON s.tt USING btree ((tt.*))"]);
    assert_eq!(
        refused(&mut w, "INSERT INTO s.tt VALUES (3, NULL)"),
        "duplicate key value violates unique constraint \"r21\"\nDETAIL:  Key ((tt.*))=((3,)) already exists."
    );
    drop(w);
    let mut w = Snail::open_writing(&path).unwrap();
    assert_eq!(rows(&mut w, "SELECT aa FROM s.tt WHERE tt = ROW(3, NULL)::s.tt"), ["3"]);
    rows(&mut w, "CREATE TABLE s.u (a int, b text)");
    for (sql, words) in [
        ("CREATE INDEX u4 ON s.u ((row(a, b)))", "column \"row\" has pseudo-type record"),
        (
            "CREATE INDEX u5 ON s.u USING gin ((u))",
            "data type s.u has no default operator class for access method \"gin\"\nHINT:  You must \
             specify an operator class for the index or define a default operator class for the data type.",
        ),
    ] {
        assert_eq!(refused(&mut w, sql), words, "{sql}");
    }
}

#[cfg(feature = "standalone")]
#[test]
fn an_index_reading_the_whole_row_inside_an_expression_is_made_as_18_6_makes_it() {
    let path = tmp("whole-row-inside.snail");
    write(&path, &Catalog::parse("CREATE SCHEMA s; CREATE TABLE s.ru (a int, b text);").unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    let rows = |w: &mut Snail, sql: &str| -> Vec<String> {
        let done = w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        let b = done.answer.map(|b| weather::Session::text_of(w, &b).unwrap()).unwrap_or_default();
        b.into_iter()
            .map(|r| r.into_iter().map(|v| v.unwrap_or_default()).collect::<Vec<_>>().join("|"))
            .collect()
    };
    let refused = |w: &mut Snail, sql: &str| -> (Option<&'static str>, String) {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        (e.sqlstate(), e.to_string())
    };
    rows(&mut w, "INSERT INTO s.ru VALUES (1, 'a'), (2, 'b')");
    // A body reads a row's field by `$1.a`, `($1).a` or the parameter's name; an index takes a
    // STABLE or VOLATILE function whose body, inlined, calls nothing mutable, as 18.6 does.
    for sql in [
        "CREATE FUNCTION s.f(s.ru) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT $1.a * 10'",
        "CREATE FUNCTION s.g(s.ru) RETURNS int STABLE LANGUAGE sql AS 'SELECT ($1).a * 10'",
        "CREATE FUNCTION s.h(r s.ru) RETURNS int VOLATILE LANGUAGE sql AS 'SELECT r.a * 10'",
        "CREATE FUNCTION s.k(s.ru) RETURNS text STABLE LANGUAGE sql AS 'SELECT $1::text'",
        "CREATE FUNCTION s.e(s.ru) RETURNS boolean IMMUTABLE LANGUAGE sql AS 'SELECT $1 = ROW(1, ''a'')::s.ru'",
    ] {
        rows(&mut w, sql);
    }
    assert_eq!(
        rows(&mut w, "SELECT s.f(ru), s.g(ru), s.h(ru), s.k(ru), s.e(ru) FROM s.ru ORDER BY a"),
        ["10|10|10|(1,a)|t", "20|20|20|(2,b)|f"]
    );
    for sql in [
        "CREATE INDEX u1 ON s.ru ((s.f(ru)))",
        "CREATE INDEX u2 ON s.ru ((s.g(ru)))",
        "CREATE INDEX u2h ON s.ru ((s.h(ru)))",
        "CREATE INDEX u4 ON s.ru ((s.f(ru.*)))",
        "CREATE INDEX u5 ON s.ru ((s.f(ru) + a))",
        "CREATE INDEX u7 ON s.ru ((ru IS NULL))",
        "CREATE INDEX u8 ON s.ru ((ru = ROW(1,'a')::s.ru))",
        "CREATE INDEX u10 ON s.ru ((s.e(ru) OR a > 1))",
        "CREATE UNIQUE INDEX u9 ON s.ru ((s.f(ru)))",
    ] {
        rows(&mut w, sql);
    }
    for sql in ["CREATE INDEX u2k ON s.ru ((s.k(ru)))", "CREATE INDEX u3 ON s.ru ((ru::text))"] {
        assert_eq!(
            refused(&mut w, sql),
            (Some("42P17"), "functions in index expression must be marked IMMUTABLE".to_string()),
            "{sql}"
        );
    }
    assert_eq!(
        refused(&mut w, "INSERT INTO s.ru VALUES (1, 'c')"),
        (Some("23505"), "duplicate key value violates unique constraint \"u9\"\nDETAIL:  Key (s.f(ru.*))=(10) already exists.".to_string())
    );
    let defs = "SELECT relname, pg_get_indexdef(oid) FROM pg_class WHERE relname ~ '^u[0-9]' ORDER BY relname";
    let want = |t: &str| {
        [
            format!("u1|CREATE INDEX u1 ON s.{t} USING btree (s.f({t}.*))"),
            format!("u10|CREATE INDEX u10 ON s.{t} USING btree (((s.e({t}.*) OR (a > 1))))"),
            format!("u2|CREATE INDEX u2 ON s.{t} USING btree (s.g({t}.*))"),
            format!("u2h|CREATE INDEX u2h ON s.{t} USING btree (s.h({t}.*))"),
            format!("u4|CREATE INDEX u4 ON s.{t} USING btree (s.f({t}.*))"),
            format!("u5|CREATE INDEX u5 ON s.{t} USING btree (((s.f({t}.*) + a)))"),
            format!("u7|CREATE INDEX u7 ON s.{t} USING btree ((({t}.* IS NULL)))"),
            format!("u8|CREATE INDEX u8 ON s.{t} USING btree ((({t}.* = ROW(1, 'a'::text)::s.ru)))"),
            format!("u9|CREATE UNIQUE INDEX u9 ON s.{t} USING btree (s.f({t}.*))"),
        ]
    };
    assert_eq!(rows(&mut w, defs), want("ru"));
    assert_eq!(
        rows(&mut w, "SELECT attnum, attname, atttypid::regtype FROM pg_attribute WHERE attrelid = 's.u1'::regclass"),
        ["1|f|integer"]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT refobjid::regclass, refobjsubid, deptype FROM pg_depend \
             WHERE objid = 's.u1'::regclass AND refclassid = 'pg_class'::regclass"
        ),
        ["s.ru|0|a"]
    );
    assert_eq!(
        rows(&mut w, "SELECT count(*) FROM pg_depend WHERE objid = 's.u1'::regclass AND refclassid = 'pg_proc'::regclass"),
        ["1"]
    );
    assert_eq!(rows(&mut w, "SELECT a FROM s.ru WHERE s.f(ru) = 20"), ["2"]);
    assert_eq!(rows(&mut w, "SELECT a FROM s.ru WHERE s.g(ru) = 10"), ["1"]);
    // The kept keys follow the table's columns through a column added and dropped, and its name.
    // A new file whose keys give no function the whole row (a function's parameter of the row type
    // does not follow the table's columns yet).
    drop(w);
    let path = tmp("whole-row-inside-changed.snail");
    write(&path, &Catalog::parse("CREATE SCHEMA s; CREATE TABLE s.ru (a int, b text);").unwrap(), &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "INSERT INTO s.ru VALUES (1, 'a'), (2, 'b')");
    rows(&mut w, "CREATE INDEX u7 ON s.ru ((ru IS NULL))");
    rows(&mut w, "CREATE UNIQUE INDEX u6 ON s.ru ((ru IS NULL), a)");
    rows(&mut w, "ALTER TABLE s.ru ADD COLUMN d int");
    assert_eq!(
        refused(&mut w, "INSERT INTO s.ru VALUES (1, 'z', NULL)"),
        (Some("23505"), "duplicate key value violates unique constraint \"u6\"\nDETAIL:  Key ((ru.* IS NULL), a)=(f, 1) already exists.".to_string())
    );
    rows(&mut w, "ALTER TABLE s.ru DROP COLUMN d");
    rows(&mut w, "INSERT INTO s.ru VALUES (NULL, NULL)");
    rows(&mut w, "ALTER TABLE s.ru RENAME TO ruu");
    assert_eq!(
        rows(&mut w, "SELECT relname, pg_get_indexdef(oid) FROM pg_class WHERE relname IN ('u6', 'u7') ORDER BY 1"),
        [
            "u6|CREATE UNIQUE INDEX u6 ON s.ruu USING btree (((ruu.* IS NULL)), a)",
            "u7|CREATE INDEX u7 ON s.ruu USING btree (((ruu.* IS NULL)))",
        ]
    );
    drop(w);
    let mut w = Snail::open_writing(&path).unwrap();
    assert_eq!(
        refused(&mut w, "INSERT INTO s.ruu VALUES (2, 'z')"),
        (Some("23505"), "duplicate key value violates unique constraint \"u6\"\nDETAIL:  Key ((ruu.* IS NULL), a)=(f, 2) already exists.".to_string())
    );
    // A NULL among the key is no duplicate.
    rows(&mut w, "INSERT INTO s.ruu VALUES (NULL, NULL)");
}
