//! Partitioned and inherited tables, their catalog side: PARTITION BY over columns and
//! expressions, PARTITION OF with its bounds and DEFAULT, sub-partitions, ATTACH and DETACH
//! PARTITION, INHERITS, INHERIT and NO INHERIT, an index made on a partitioned table and each
//! partition, and an ALTER TABLE reaching the tables under the one it names, each made and refused
//! as PostgreSQL 18.6 makes and refuses it, and the rows of pg_class, pg_inherits,
//! pg_partitioned_table, pg_attribute and pg_constraint with the prints of pg_get_partkeydef and a
//! bound's pg_get_expr; and the rows a question, a write, a view or a sample reaches under the
//! table it names, each read and written as 18.6 reads and writes them. Every expected row, notice
//! and code was given by 18.6.

mod weather;

use warren_snail::catalog::Catalog;
use warren_snail::read::Snail;
use weather::tmp;

/// A snail of release 18 written from a DDL, holding no rows.
fn written(name: &str, ddl: &str) -> std::path::PathBuf {
    let path = tmp(&format!("hierarchy-{name}.snail"));
    let catalog = Catalog::parse(ddl).unwrap_or_else(|e| panic!("{e}"));
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    path
}

/// A batch's rows, each value as PostgreSQL's output function writes it, `|` between them.
fn joined(s: &impl weather::Session, b: &arrow::record_batch::RecordBatch) -> Vec<String> {
    s.text_of(b)
        .unwrap()
        .into_iter()
        .map(|r| {
            r.into_iter()
                .map(|v| v.unwrap_or_default())
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect()
}

/// A statement's answer, run in the session: none for one that answers no rows.
#[cfg(feature = "standalone")]
fn rows(w: &mut Snail, sql: &str) -> Vec<String> {
    let done = w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    done.answer.map(|b| joined(&*w, &b)).unwrap_or_default()
}

/// A statement's notices, run in the session.
#[cfg(feature = "standalone")]
fn noticed(w: &mut Snail, sql: &str) -> Vec<String> {
    w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).notices
}

/// A statement's refusal: its SQLSTATE and its words.
#[cfg(feature = "standalone")]
fn refused(w: &mut Snail, sql: &str) -> (Option<&'static str>, String) {
    let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
    (e.sqlstate(), e.to_string())
}

const DDL: &str = "CREATE SCHEMA s; \
     CREATE TABLE s.q (id int NOT NULL, d date NOT NULL, v text, CONSTRAINT q_v CHECK (v <> ''), \
       PRIMARY KEY (id, d)) PARTITION BY RANGE (d); \
     CREATE TABLE s.q1 PARTITION OF s.q FOR VALUES FROM ('2026-01-01') TO ('2026-02-01'); \
     CREATE TABLE s.q2 PARTITION OF s.q (v DEFAULT 'x') FOR VALUES FROM ('2026-02-01') TO (MAXVALUE); \
     CREATE TABLE s.qd PARTITION OF s.q DEFAULT; \
     CREATE TABLE s.l (a text, b int) PARTITION BY LIST (a); \
     CREATE TABLE s.l1 PARTITION OF s.l FOR VALUES IN ('a', 'b', NULL); \
     CREATE TABLE s.l2 PARTITION OF s.l FOR VALUES IN ('c') PARTITION BY RANGE (b); \
     CREATE TABLE s.l21 PARTITION OF s.l2 FOR VALUES FROM (MINVALUE) TO (10); \
     CREATE TABLE s.h (k int, t text) PARTITION BY HASH (k, t); \
     CREATE TABLE s.h0 PARTITION OF s.h FOR VALUES WITH (MODULUS 2, REMAINDER 0); \
     CREATE TABLE s.e (a int, b text) PARTITION BY RANGE ((a + 1), lower(b)); \
     CREATE TABLE s.e1 PARTITION OF s.e FOR VALUES FROM (0, 'a') TO (10, 'z'); \
     CREATE TABLE s.p (id int NOT NULL, n text DEFAULT 'p', CONSTRAINT p_n CHECK (n <> ''), \
       CONSTRAINT p_x CHECK (id > 0) NO INHERIT); \
     CREATE TABLE s.r (id int, z int); \
     CREATE TABLE s.c (z int, id int, CONSTRAINT p_n CHECK (n <> '')) INHERITS (s.p, s.r);";

/// The catalog's rows of each table of a hierarchy, as 18.6 holds them after the same DDL.
const ROWS: [(&str, &[&str]); 5] = [
    (
        "SELECT c.relname, c.relkind, c.relispartition, c.relhassubclass, \
         pg_get_expr(c.relpartbound, c.oid) AS bound, pg_get_partkeydef(c.oid) AS key \
         FROM pg_class c WHERE c.relnamespace = 's'::regnamespace ORDER BY 1",
        &[
            "c|r|f|f||",
            "e|p|f|t||RANGE (((a + 1)), lower(b))",
            "e1|r|t|f|FOR VALUES FROM (0, 'a') TO (10, 'z')|",
            "h|p|f|t||HASH (k, t)",
            "h0|r|t|f|FOR VALUES WITH (modulus 2, remainder 0)|",
            "l|p|f|t||LIST (a)",
            "l1|r|t|f|FOR VALUES IN ('a', 'b', NULL)|",
            "l2|p|t|t|FOR VALUES IN ('c')|RANGE (b)",
            "l21|r|t|f|FOR VALUES FROM (MINVALUE) TO (10)|",
            "p|r|f|t||",
            "q|p|f|t||RANGE (d)",
            "q1|r|t|f|FOR VALUES FROM ('2026-01-01') TO ('2026-02-01')|",
            "q1_pkey|i|t|f||",
            "q2|r|t|f|FOR VALUES FROM ('2026-02-01') TO (MAXVALUE)|",
            "q2_pkey|i|t|f||",
            "q_pkey|I|f|t||",
            "qd|r|t|f|DEFAULT|",
            "qd_pkey|i|t|f||",
            "r|r|f|t||",
        ],
    ),
    (
        "SELECT i.inhrelid::regclass::text AS child, i.inhparent::regclass::text AS parent, \
         i.inhseqno, i.inhdetachpending FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid \
         WHERE c.relnamespace = 's'::regnamespace ORDER BY 1, 3",
        &[
            "s.c|s.p|1|f",
            "s.c|s.r|2|f",
            "s.e1|s.e|1|f",
            "s.h0|s.h|1|f",
            "s.l1|s.l|1|f",
            "s.l2|s.l|1|f",
            "s.l21|s.l2|1|f",
            "s.q1|s.q|1|f",
            "s.q1_pkey|s.q_pkey|1|f",
            "s.q2|s.q|1|f",
            "s.q2_pkey|s.q_pkey|1|f",
            "s.qd|s.q|1|f",
            "s.qd_pkey|s.q_pkey|1|f",
        ],
    ),
    (
        "SELECT p.partrelid::regclass::text AS t, p.partstrat, p.partnatts, \
         p.partdefid::regclass::text AS d, p.partattrs::text, p.partclass::text, \
         p.partcollation::text, pg_get_expr(p.partexprs, p.partrelid) AS exprs FROM pg_partitioned_table p \
         JOIN pg_class c ON c.oid = p.partrelid WHERE c.relnamespace = 's'::regnamespace ORDER BY 1",
        &[
            "s.e|r|2|-|0 0|1978 3126|0 100|(a + 1), lower(b)",
            "s.h|h|2|-|1 2|10020 10037|0 100|",
            "s.l|l|1|-|1|3126|100|",
            "s.l2|r|1|-|2|1978|0|",
            "s.q|r|1|s.qd|2|3122|0|",
        ],
    ),
    (
        "SELECT a.attrelid::regclass::text AS t, a.attname, a.attislocal, a.attinhcount, \
         a.attnotnull FROM pg_attribute a WHERE a.attrelid IN ('s.c'::regclass, 's.q2'::regclass, \
         's.l21'::regclass) AND a.attnum > 0 ORDER BY 1, a.attnum",
        &[
            "s.c|id|t|2|t",
            "s.c|n|f|1|f",
            "s.c|z|t|1|f",
            "s.l21|a|f|1|f",
            "s.l21|b|f|1|f",
            "s.q2|id|f|1|t",
            "s.q2|d|f|1|t",
            "s.q2|v|f|1|f",
        ],
    ),
    (
        "SELECT k.conrelid::regclass::text AS t, k.conname, k.contype, k.conislocal, \
         k.coninhcount, k.connoinherit FROM pg_constraint k \
         WHERE k.connamespace = 's'::regnamespace ORDER BY 1, 2",
        &[
            "s.c|p_id_not_null|n|f|1|f",
            "s.c|p_n|c|t|1|f",
            "s.p|p_id_not_null|n|t|0|f",
            "s.p|p_n|c|t|0|f",
            "s.p|p_x|c|t|0|t",
            "s.q|q_d_not_null|n|t|0|f",
            "s.q|q_id_not_null|n|t|0|f",
            "s.q|q_pkey|p|t|0|t",
            "s.q|q_v|c|t|0|f",
            "s.q1|q1_pkey|p|f|1|f",
            "s.q1|q_d_not_null|n|f|1|f",
            "s.q1|q_id_not_null|n|f|1|f",
            "s.q1|q_v|c|f|1|f",
            "s.q2|q2_pkey|p|f|1|f",
            "s.q2|q_d_not_null|n|f|1|f",
            "s.q2|q_id_not_null|n|f|1|f",
            "s.q2|q_v|c|f|1|f",
            "s.qd|q_d_not_null|n|f|1|f",
            "s.qd|q_id_not_null|n|f|1|f",
            "s.qd|q_v|c|f|1|f",
            "s.qd|qd_pkey|p|f|1|f",
        ],
    ),
];

#[test]
fn a_hierarchy_s_catalog_rows_and_prints_are_postgresql_s() {
    let mut s = Snail::open(&written("rows", DDL)).unwrap();
    for (q, want) in ROWS {
        let (b, _) = s.ask(q, None).unwrap_or_else(|e| panic!("{q}: {e}"));
        assert_eq!(joined(&s, &b), want, "{q}");
    }
    // A partition's columns and constraints, as `\d` reads them: its DEFAULT its own, the rest its
    // parent's.
    let (b, _) = s
        .ask(
            "SELECT a.attname, pg_get_expr(d.adbin, d.adrelid) FROM pg_attribute a \
             LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
             WHERE a.attrelid = 's.q2'::regclass AND a.attnum > 0 ORDER BY a.attnum",
            None,
        )
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(joined(&s, &b), ["id|", "d|", "v|'x'::text"]);
}

/// Each CREATE TABLE of a hierarchy 18.6 refuses, in its words and code.
#[cfg(feature = "standalone")]
const REFUSED: [(&str, &str, &str); 43] = [
    ("CREATE TABLE s.x1 (a int, b text, c int GENERATED ALWAYS AS (a + 1) STORED) PARTITION BY RANGE (z)", "42703", "column \"z\" named in partition key does not exist"),
    ("CREATE TABLE s.x1 (a int, b text) PARTITION BY RANGE (xmin)", "42P17", "cannot use system column \"xmin\" in partition key"),
    ("CREATE TABLE s.x1 (a int, b text) PARTITION BY LIST (a, b)", "42P17", "cannot use \"list\" partition strategy with more than one column"),
    ("CREATE TABLE s.x1 (a int, b text) PARTITION BY MAGIC (a)", "22023", "unrecognized partitioning strategy \"magic\""),
    ("CREATE TABLE s.x1 (a int, b text) PARTITION BY RANGE ((42))", "42P17", "cannot use constant expression as partition key"),
    ("CREATE TABLE s.x1 (a int, b text) PARTITION BY RANGE ((a + random()::int))", "42P17", "functions in partition key expression must be marked IMMUTABLE"),
    ("CREATE TABLE s.x1 (a int, b text) PARTITION BY RANGE ((avg(a)))", "42803", "aggregate functions are not allowed in partition key expressions"),
    ("CREATE TABLE s.x1 (a int, b text) PARTITION BY RANGE (((SELECT 1)))", "0A000", "cannot use subquery in partition key expression"),
    ("CREATE TABLE s.x1 (a int, b int) PARTITION BY RANGE (((a, b)))", "42P16", "partition key column 1 has pseudo-type record"),
    ("CREATE TABLE s.x1 (a int, b point) PARTITION BY RANGE (b)", "42704", "data type point has no default operator class for access method \"btree\"\nHINT:  You must specify a btree operator class or define a default btree operator class for the data type."),
    ("CREATE TABLE s.x1 (a int, b point) PARTITION BY HASH (b)", "42704", "data type point has no default operator class for access method \"hash\"\nHINT:  You must specify a hash operator class or define a default hash operator class for the data type."),
    ("CREATE TABLE s.x1 (a int, b text) PARTITION BY RANGE (a text_ops)", "42804", "operator class \"text_ops\" does not accept data type integer"),
    ("CREATE TABLE s.x1 (a int, b text, PRIMARY KEY (a)) PARTITION BY RANGE ((a + 1))", "0A000", "unsupported PRIMARY KEY constraint with partition key definition\nDETAIL:  PRIMARY KEY constraints cannot be used when partition keys include expressions."),
    ("CREATE TABLE s.x1 (a int, b text, PRIMARY KEY (a)) PARTITION BY RANGE (b)", "0A000", "unique constraint on partitioned table must include all partitioning columns\nDETAIL:  PRIMARY KEY constraint on table \"x1\" lacks column \"b\" which is part of the partition key."),
    ("CREATE TABLE s.x1 (a int, CONSTRAINT k CHECK (a > 0) NO INHERIT) PARTITION BY RANGE (a)", "42P16", "cannot add NO INHERIT constraint to partitioned table \"x1\""),
    ("CREATE TABLE s.x1 (a int, c int GENERATED ALWAYS AS (a + 1) STORED) PARTITION BY RANGE (c)", "42P17", "cannot use generated column in partition key\nDETAIL:  Column \"c\" is a generated column."),
    ("CREATE UNLOGGED TABLE s.x1 (a int) PARTITION BY RANGE (a)", "0A000", "partitioned tables cannot be unlogged"),
    ("CREATE TABLE s.x1 PARTITION OF s.q FOR VALUES FROM ('2026-01-15') TO ('2026-03-01')", "42P17", "partition \"x1\" would overlap partition \"q1\""),
    ("CREATE TABLE s.x1 PARTITION OF s.q DEFAULT", "42P17", "partition \"x1\" conflicts with existing default partition \"qd\""),
    ("CREATE TABLE s.x1 PARTITION OF s.q FOR VALUES FROM ('2025-01-01', 1) TO ('2025-02-01')", "42P16", "FROM must specify exactly one value per partitioning column"),
    ("CREATE TABLE s.x1 PARTITION OF s.q FOR VALUES FROM (NULL) TO ('2025-02-01')", "42P17", "cannot specify NULL in range bound"),
    ("CREATE TABLE s.x1 PARTITION OF s.q FOR VALUES FROM ('x') TO ('2025-02-01')", "22007", "invalid input syntax for type date: \"x\""),
    ("CREATE TABLE s.x1 PARTITION OF s.q FOR VALUES FROM ('2025-02-01') TO ('2025-01-01')", "42P17", "empty range bound specified for partition \"x1\"\nDETAIL:  Specified lower bound ('2025-02-01') is greater than or equal to upper bound ('2025-01-01')."),
    ("CREATE TABLE s.x1 PARTITION OF s.q FOR VALUES IN ('2025-01-01')", "42P16", "invalid bound specification for a range partition"),
    ("CREATE TABLE s.x1 PARTITION OF s.q FOR VALUES FROM (d) TO ('2025-02-01')", "0A000", "cannot use column reference in partition bound expression"),
    ("CREATE TABLE s.x1 PARTITION OF s.q (z DEFAULT 1) FOR VALUES FROM ('2025-01-01') TO ('2025-02-01')", "42703", "column \"z\" does not exist"),
    ("CREATE TABLE s.x1 PARTITION OF s.q (v DEFAULT 'a', v NOT NULL) FOR VALUES FROM ('2025-01-01') TO ('2025-02-01')", "42701", "column \"v\" specified more than once"),
    ("CREATE TABLE s.x1 PARTITION OF s.l FOR VALUES IN ('b')", "42P17", "partition \"x1\" would overlap partition \"l1\""),
    ("CREATE TABLE s.x1 PARTITION OF s.l FOR VALUES IN (NULL)", "42P17", "partition \"x1\" would overlap partition \"l1\""),
    ("CREATE TABLE s.x1 PARTITION OF s.h FOR VALUES WITH (MODULUS 0, REMAINDER 0)", "42P16", "modulus for hash partition must be an integer value greater than zero"),
    ("CREATE TABLE s.x1 PARTITION OF s.h FOR VALUES WITH (MODULUS 3, REMAINDER 3)", "42P16", "remainder for hash partition must be less than modulus"),
    ("CREATE TABLE s.x1 PARTITION OF s.h FOR VALUES WITH (MODULUS 3)", "42601", "remainder for hash partition must be specified"),
    ("CREATE TABLE s.x1 PARTITION OF s.h DEFAULT", "42P16", "a hash-partitioned table may not have a default partition"),
    ("CREATE TABLE s.x1 PARTITION OF s.h FOR VALUES WITH (MODULUS 4, REMAINDER 2)", "42P17", "partition \"x1\" would overlap partition \"h0\""),
    ("CREATE TABLE s.x1 PARTITION OF s.h FOR VALUES WITH (MODULUS 3, REMAINDER 1)", "42P17", "every hash partition modulus must be a factor of the next larger modulus\nDETAIL:  The new modulus 3 is not divisible by 2, the modulus of existing partition \"h0\"."),
    ("CREATE TABLE s.x1 PARTITION OF s.nope FOR VALUES IN (1)", "42P01", "relation \"s.nope\" does not exist"),
    ("CREATE TABLE s.x1 PARTITION OF s.r FOR VALUES IN (1)", "42P17", "\"r\" is not partitioned"),
    ("CREATE TABLE s.x1 () INHERITS (s.q)", "42809", "cannot inherit from partitioned table \"q\""),
    ("CREATE TABLE s.x1 () INHERITS (s.q1)", "42809", "cannot inherit from partition \"q1\""),
    ("CREATE TABLE s.x1 () INHERITS (s.r, s.r)", "42P07", "relation \"r\" would be inherited from more than once"),
    ("CREATE TABLE s.x1 (b int) INHERITS (s.r) PARTITION BY RANGE (b)", "42P17", "cannot create partitioned table as inheritance child"),
    ("CREATE TABLE s.x1 (z text) INHERITS (s.r)", "42804", "column \"z\" has a type conflict\nDETAIL:  integer versus text"),
    ("CREATE TABLE s.x1 (CONSTRAINT p_n CHECK (n <> 'x')) INHERITS (s.p)", "42710", "constraint \"p_n\" for relation \"x1\" already exists"),
];

#[cfg(feature = "standalone")]
#[test]
fn partitions_and_children_are_made_and_refused_as_postgresql_makes_them() {
    let mut w = Snail::open_writing(&written("made", DDL)).unwrap();
    for (sql, code, words) in REFUSED {
        assert_eq!(refused(&mut w, sql), (Some(code), words.to_string()), "{sql}");
    }
    rows(&mut w, "CREATE TABLE s.h1 PARTITION OF s.h FOR VALUES WITH (MODULUS 4, REMAINDER 1)");
    rows(&mut w, "CREATE TABLE s.n () INHERITS (s.r)");
    assert_eq!(
        rows(
            &mut w,
            "SELECT relname, pg_get_expr(relpartbound, oid) FROM pg_class \
             WHERE relnamespace = 's'::regnamespace AND relname IN ('h1', 'n') ORDER BY 1"
        ),
        ["h1|FOR VALUES WITH (modulus 4, remainder 1)", "n|"]
    );
    // A child's columns merged with its parents', each notice as 18.6 gives it.
    assert_eq!(
        noticed(&mut w, "CREATE TABLE s.m (n text, id int, w int, CONSTRAINT p_n CHECK (n <> '')) INHERITS (s.p)"),
        [
            "NOTICE:  moving and merging column \"n\" with inherited definition\nDETAIL:  User-specified column moved to the position of the inherited column.",
            "NOTICE:  moving and merging column \"id\" with inherited definition\nDETAIL:  User-specified column moved to the position of the inherited column.",
            "NOTICE:  merging constraint \"p_n\" with inherited definition",
        ]
    );
}

#[cfg(feature = "standalone")]
#[test]
fn a_question_and_a_statement_s_own_write_reach_the_tables_under_the_one_they_name() {
    let mut w = Snail::open_writing(&written("reached", DDL)).unwrap();
    // A question and a statement's own write reach the tables under the one they name.
    assert_eq!(rows(&mut w, "SELECT * FROM s.q"), Vec::<String>::new());
    assert_eq!(rows(&mut w, "SELECT count(*) FROM s.c JOIN s.r ON true"), ["0"]);
    assert_eq!(rows(&mut w, "UPDATE s.r SET z = 3"), Vec::<String>::new());
    assert_eq!(rows(&mut w, "INSERT INTO s.q VALUES (1, '2026-01-02', 'a')"), Vec::<String>::new());
    assert_eq!(rows(&mut w, "INSERT INTO s.q1 VALUES (2, '2026-01-03', 'b')"), Vec::<String>::new());
    assert_eq!(rows(&mut w, "SELECT tableoid::regclass, id FROM s.q ORDER BY id"), ["s.q1|1", "s.q1|2"]);
    // A body's write over a parent writes each table under it, as 18.6 does (R285): none holds a
    // row, so its call returns none.
    rows(&mut w, "CREATE FUNCTION s.fv() RETURNS bigint LANGUAGE sql AS 'UPDATE s.r SET z = 5 RETURNING 1'");
    assert_eq!(rows(&mut w, "SELECT s.fv() IS NULL"), ["t"]);
    // ONLY names the table alone, as 18.6 reads it.
    assert_eq!(rows(&mut w, "SELECT * FROM ONLY s.q"), Vec::<String>::new());
    assert_eq!(rows(&mut w, "INSERT INTO s.r VALUES (1, 2)"), Vec::<String>::new());
    assert_eq!(rows(&mut w, "UPDATE ONLY s.r SET z = 3"), Vec::<String>::new());
    assert_eq!(rows(&mut w, "SELECT id, z FROM ONLY s.r"), ["1|3"]);
    assert_eq!(rows(&mut w, "DELETE FROM ONLY s.p"), Vec::<String>::new());
}

#[cfg(feature = "standalone")]
#[test]
fn attach_detach_inherit_and_no_inherit_hold_as_postgresql_holds_them() {
    let mut w = Snail::open_writing(&written("attach", DDL)).unwrap();
    rows(&mut w, "CREATE TABLE s.a (id int NOT NULL, d date NOT NULL, v text, CONSTRAINT q_v CHECK (v <> ''))");
    rows(&mut w, "INSERT INTO s.a VALUES (1, '2025-05-01', 'v')");
    for (sql, code, words) in [
        ("ALTER TABLE s.q ATTACH PARTITION s.a FOR VALUES FROM ('2025-06-01') TO ('2025-07-01')", "23514", "partition constraint of relation \"a\" is violated by some row"),
        ("ALTER TABLE s.q ATTACH PARTITION s.a FOR VALUES FROM ('2026-04-01') TO ('2026-04-30')", "42P17", "partition \"a\" would overlap partition \"q2\""),
        ("ALTER TABLE s.p ATTACH PARTITION s.a FOR VALUES IN (1)", "42809", "ALTER action ATTACH PARTITION cannot be performed on relation \"p\"\nDETAIL:  This operation is not supported for tables."),
        ("ALTER TABLE s.q ATTACH PARTITION s.q1 FOR VALUES FROM ('2027-01-01') TO ('2027-02-01')", "42809", "\"q1\" is already a partition"),
        ("ALTER TABLE s.q ATTACH PARTITION s.c FOR VALUES FROM ('2027-01-01') TO ('2027-02-01')", "42809", "cannot attach inheritance child as partition"),
        ("ALTER TABLE s.q DETACH PARTITION s.r", "42P01", "relation \"r\" is not a partition of relation \"q\""),
    ] {
        assert_eq!(refused(&mut w, sql), (Some(code), words.to_string()), "{sql}");
    }
    // A hash partition's rows held to its bound by 18.6's seeded hash of their keys.
    rows(&mut w, "CREATE TABLE s.hy (k int, t text)");
    rows(&mut w, "INSERT INTO s.hy VALUES (2, 'b')");
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.h ATTACH PARTITION s.hy FOR VALUES WITH (MODULUS 2, REMAINDER 1)"),
        (Some("23514"), "partition constraint of relation \"hy\" is violated by some row".to_string())
    );
    rows(&mut w, "CREATE TABLE s.hx (k int, t text)");
    rows(&mut w, "INSERT INTO s.hx VALUES (1, 'a'), (3, NULL)");
    rows(&mut w, "ALTER TABLE s.h ATTACH PARTITION s.hx FOR VALUES WITH (MODULUS 2, REMAINDER 1)");
    rows(&mut w, "CREATE TABLE s.b (id int NOT NULL, d date NOT NULL, v text, w int)");
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.q ATTACH PARTITION s.b FOR VALUES FROM ('2025-01-01') TO ('2025-02-01')"),
        (
            Some("42804"),
            "table \"b\" contains column \"w\" not found in parent \"q\"\nDETAIL:  The new partition \
             may contain only the columns present in parent."
                .to_string()
        )
    );
    rows(&mut w, "CREATE TABLE s.b2 (id int NOT NULL, d date NOT NULL, v text)");
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.q ATTACH PARTITION s.b2 FOR VALUES FROM ('2025-01-01') TO ('2025-02-01')"),
        (Some("42804"), "child table is missing constraint \"q_v\"".to_string())
    );
    // Taken where its rows lie within the bound; then a partition beside the default one that
    // would take the default's rows is refused.
    rows(&mut w, "ALTER TABLE s.q ATTACH PARTITION s.a FOR VALUES FROM ('2025-05-01') TO ('2025-06-01')");
    assert_eq!(
        rows(&mut w, "SELECT pg_get_expr(relpartbound, oid), relispartition FROM pg_class WHERE oid = 's.a'::regclass"),
        ["FOR VALUES FROM ('2025-05-01') TO ('2025-06-01')|t"]
    );
    rows(&mut w, "CREATE TABLE s.z (id int NOT NULL, d date NOT NULL, v text, CONSTRAINT q_v CHECK (v <> ''))");
    rows(&mut w, "INSERT INTO s.z VALUES (2, '2025-03-01', 'v')");
    rows(&mut w, "ALTER TABLE s.q DETACH PARTITION s.qd");
    rows(&mut w, "ALTER TABLE s.q ATTACH PARTITION s.z DEFAULT");
    assert_eq!(
        refused(&mut w, "CREATE TABLE s.q0 PARTITION OF s.q FOR VALUES FROM ('2025-01-01') TO ('2025-04-01')"),
        (
            Some("23514"),
            "updated partition constraint for default partition \"z\" would be violated by some row"
                .to_string()
        )
    );
    rows(&mut w, "ALTER TABLE s.q DETACH PARTITION s.a");
    assert_eq!(
        rows(&mut w, "SELECT count(*) FROM pg_inherits WHERE inhrelid = 's.a'::regclass"),
        ["0"]
    );
    // NO INHERIT leaves what the child took from that parent its own; INHERIT asks for each of the
    // parent's columns and CHECKs.
    rows(&mut w, "ALTER TABLE s.c NO INHERIT s.r");
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.c NO INHERIT s.r"),
        (Some("42P01"), "relation \"r\" is not a parent of relation \"c\"".to_string())
    );
    assert_eq!(
        rows(&mut w, "SELECT attname, attislocal, attinhcount FROM pg_attribute WHERE attrelid = 's.c'::regclass AND attnum > 0 ORDER BY attnum"),
        ["id|t|1", "n|f|1", "z|t|0"]
    );
    rows(&mut w, "ALTER TABLE s.c INHERIT s.r");
    rows(&mut w, "CREATE TABLE s.m (id int, n text)");
    rows(&mut w, "CREATE TABLE s.m3 (id bigint NOT NULL)");
    for (sql, code, words) in [
        ("ALTER TABLE s.m INHERIT s.p", "42804", "column \"id\" in child table \"m\" must be marked NOT NULL"),
        ("ALTER TABLE s.m3 INHERIT s.p", "42804", "child table \"m3\" has different type for column \"id\""),
        ("ALTER TABLE s.p INHERIT s.c", "42P07", "circular inheritance not allowed\nDETAIL:  \"c\" is already a child of \"p\"."),
        ("ALTER TABLE s.c INHERIT s.q", "42809", "cannot inherit from partitioned table \"q\""),
        ("ALTER TABLE s.q1 INHERIT s.p", "42809", "cannot change inheritance of a partition"),
    ] {
        assert_eq!(refused(&mut w, sql), (Some(code), words.to_string()), "{sql}");
    }
    rows(&mut w, "CREATE TABLE s.m2 (id int NOT NULL, n text, CONSTRAINT p_n CHECK (n <> ''))");
    rows(&mut w, "ALTER TABLE s.m2 INHERIT s.p");
    assert_eq!(
        rows(&mut w, "SELECT conname, conislocal, coninhcount FROM pg_constraint WHERE conrelid = 's.m2'::regclass ORDER BY 1"),
        ["m2_id_not_null|t|1", "p_n|t|1"]
    );
    assert_eq!(
        refused(&mut w, "DROP TABLE s.p"),
        (
            Some("2BP01"),
            "cannot drop table s.p because other objects depend on it\nDETAIL:  table s.c depends \
             on table s.p\ntable s.m2 depends on table s.p\nHINT:  Use DROP ... CASCADE to drop the \
             dependent objects too."
                .to_string()
        )
    );
    // A partitioned table dropped takes its partitions with it, the one detached left.
    rows(&mut w, "DROP TABLE s.q");
    assert_eq!(
        rows(&mut w, "SELECT relname FROM pg_class WHERE relnamespace = 's'::regnamespace AND relname LIKE 'q%' ORDER BY 1"),
        ["qd", "qd_pkey"]
    );
}

#[cfg(feature = "standalone")]
#[test]
fn an_index_on_a_partitioned_table_is_made_on_each_partition_as_postgresql_makes_it() {
    let mut w = Snail::open_writing(&written("indexed", DDL)).unwrap();
    rows(&mut w, "CREATE INDEX q_v_i ON s.q (v)");
    rows(&mut w, "CREATE INDEX ON s.l (b)");
    rows(&mut w, "CREATE INDEX q_o ON ONLY s.q (id)");
    assert_eq!(
        rows(
            &mut w,
            "SELECT c.relname, c.relkind, pg_get_indexdef(c.oid) FROM pg_class c \
             WHERE c.relnamespace = 's'::regnamespace AND c.relkind IN ('i','I') ORDER BY 1"
        ),
        [
            "l1_b_idx|i|CREATE INDEX l1_b_idx ON s.l1 USING btree (b)",
            "l21_b_idx|i|CREATE INDEX l21_b_idx ON s.l21 USING btree (b)",
            "l2_b_idx|I|CREATE INDEX l2_b_idx ON ONLY s.l2 USING btree (b)",
            "l_b_idx|I|CREATE INDEX l_b_idx ON ONLY s.l USING btree (b)",
            "q1_pkey|i|CREATE UNIQUE INDEX q1_pkey ON s.q1 USING btree (id, d)",
            "q1_v_idx|i|CREATE INDEX q1_v_idx ON s.q1 USING btree (v)",
            "q2_pkey|i|CREATE UNIQUE INDEX q2_pkey ON s.q2 USING btree (id, d)",
            "q2_v_idx|i|CREATE INDEX q2_v_idx ON s.q2 USING btree (v)",
            "q_o|I|CREATE INDEX q_o ON ONLY s.q USING btree (id)",
            "q_pkey|I|CREATE UNIQUE INDEX q_pkey ON ONLY s.q USING btree (id, d)",
            "q_v_i|I|CREATE INDEX q_v_i ON ONLY s.q USING btree (v)",
            "qd_pkey|i|CREATE UNIQUE INDEX qd_pkey ON s.qd USING btree (id, d)",
            "qd_v_idx|i|CREATE INDEX qd_v_idx ON s.qd USING btree (v)",
        ]
    );
    let parents = "SELECT ci.relname, cp.relname FROM pg_inherits i \
         JOIN pg_class ci ON ci.oid = i.inhrelid JOIN pg_class cp ON cp.oid = i.inhparent \
         WHERE ci.relkind IN ('i','I') ORDER BY 1";
    assert_eq!(
        rows(&mut w, parents),
        [
            "l1_b_idx|l_b_idx",
            "l21_b_idx|l2_b_idx",
            "l2_b_idx|l_b_idx",
            "q1_pkey|q_pkey",
            "q1_v_idx|q_v_i",
            "q2_pkey|q_pkey",
            "q2_v_idx|q_v_i",
            "qd_pkey|q_pkey",
            "qd_v_idx|q_v_i",
        ]
    );
    // An index made ON ONLY the parent is valid once each partition's is attached.
    let valid = "SELECT c.relname, x.indisvalid FROM pg_class c \
         JOIN pg_index x ON x.indexrelid = c.oid WHERE c.relkind = 'I' ORDER BY 1";
    assert_eq!(
        rows(&mut w, valid),
        ["l2_b_idx|t", "l_b_idx|t", "q_o|f", "q_pkey|t", "q_v_i|t"]
    );
    // A partition made after them gets each of them.
    rows(&mut w, "CREATE TABLE s.q3 PARTITION OF s.q FOR VALUES FROM ('2025-01-01') TO ('2025-06-01')");
    assert_eq!(
        rows(
            &mut w,
            "SELECT c.relname, pg_get_indexdef(c.oid) FROM pg_class c \
             JOIN pg_index x ON x.indexrelid = c.oid WHERE x.indrelid = 's.q3'::regclass ORDER BY 1"
        ),
        [
            "q3_id_idx|CREATE INDEX q3_id_idx ON s.q3 USING btree (id)",
            "q3_pkey|CREATE UNIQUE INDEX q3_pkey ON s.q3 USING btree (id, d)",
            "q3_v_idx|CREATE INDEX q3_v_idx ON s.q3 USING btree (v)",
        ]
    );
    for sql in [
        "CREATE INDEX q1_o ON s.q1 (id)",
        "CREATE INDEX q2_o ON s.q2 (v)",
        "ALTER INDEX s.q_o ATTACH PARTITION s.q1_o",
        "ALTER INDEX s.q_o ATTACH PARTITION s.q1_o",
        "CREATE INDEX q2_o2 ON s.q2 (id)",
        "ALTER INDEX s.q_o ATTACH PARTITION s.q2_o2",
        "CREATE INDEX qd_o ON s.qd (id)",
        "ALTER INDEX s.q_o ATTACH PARTITION s.qd_o",
    ] {
        rows(&mut w, sql);
    }
    assert_eq!(rows(&mut w, &valid.replace("c.relkind = 'I'", "c.relname = 'q_o'")), ["q_o|t"]);
    for (sql, code, words) in [
        ("CREATE UNIQUE INDEX ON s.q (v)", "0A000", "unique constraint on partitioned table must include all partitioning columns\nDETAIL:  UNIQUE constraint on table \"q\" lacks column \"d\" which is part of the partition key."),
        ("CREATE INDEX CONCURRENTLY q_c ON s.q (v)", "0A000", "cannot create index on partitioned table \"q\" concurrently"),
        ("CREATE UNIQUE INDEX ON s.e (a)", "0A000", "unsupported UNIQUE constraint with partition key definition\nDETAIL:  UNIQUE constraints cannot be used when partition keys include expressions."),
        ("CREATE INDEX q2_v ON s.q2 (v)", "", ""),
        ("CREATE INDEX q_v ON ONLY s.q (id, v)", "", ""),
        ("ALTER INDEX s.q_v ATTACH PARTITION s.q2_v", "42P17", "cannot attach index \"q2_v\" as a partition of index \"q_v\"\nDETAIL:  The index definitions do not match."),
        ("ALTER INDEX s.q_v ATTACH PARTITION s.l1_b_idx", "55000", "cannot attach index \"l1_b_idx\" as a partition of index \"q_v\"\nDETAIL:  Index \"l1_b_idx\" is already attached to another index."),
        ("ALTER INDEX s.q2_v ATTACH PARTITION s.l1_b_idx", "42809", "ALTER action ATTACH PARTITION cannot be performed on relation \"q2_v\"\nDETAIL:  This operation is not supported for indexes."),
        ("DROP INDEX s.q1_v_idx", "2BP01", "cannot drop index s.q1_v_idx because index s.q_v_i requires it\nHINT:  You can drop index s.q_v_i instead."),
    ] {
        if code.is_empty() {
            rows(&mut w, sql);
            continue;
        }
        assert_eq!(refused(&mut w, sql), (Some(code), words.to_string()), "{sql}");
    }
    // A table attached keeps an index matching the parent's, attached; DETACH lets each go.
    rows(&mut w, "CREATE TABLE s.q4 (id int NOT NULL, d date NOT NULL, v text, CONSTRAINT q_v CHECK (v <> ''))");
    rows(&mut w, "CREATE INDEX q4_mine ON s.q4 (v)");
    assert_eq!(
        refused(&mut w, "ALTER INDEX s.q_v ATTACH PARTITION s.q4_mine"),
        (
            Some("55000"),
            "cannot attach index \"q4_mine\" as a partition of index \"q_v\"\nDETAIL:  Index \"q4_mine\" \
             is not an index on any partition of table \"q\"."
                .to_string()
        )
    );
    rows(&mut w, "ALTER TABLE s.q ATTACH PARTITION s.q4 FOR VALUES FROM ('2024-01-01') TO ('2024-06-01')");
    let q4 = parents.replace("ci.relkind IN ('i','I')", "ci.relname LIKE 'q4%'");
    assert_eq!(
        rows(&mut w, &q4),
        ["q4|q", "q4_id_idx|q_o", "q4_id_v_idx|q_v", "q4_mine|q_v_i", "q4_pkey|q_pkey"]
    );
    rows(&mut w, "ALTER TABLE s.q DETACH PARTITION s.q4");
    assert_eq!(rows(&mut w, &q4), Vec::<String>::new());
    // An inheritance parent's index is its own; a partitioned one's dropped with its partitions'.
    rows(&mut w, "CREATE INDEX p_n_i ON s.p (n)");
    rows(&mut w, "DROP INDEX s.q_v_i");
    assert_eq!(
        rows(
            &mut w,
            "SELECT c.relname FROM pg_class c JOIN pg_index x ON x.indexrelid = c.oid \
             WHERE x.indrelid IN ('s.c'::regclass, 's.q1'::regclass, 's.q4'::regclass) ORDER BY 1"
        ),
        ["q1_o", "q1_pkey", "q4_id_idx", "q4_id_v_idx", "q4_mine", "q4_pkey"]
    );
}

#[cfg(feature = "standalone")]
#[test]
fn an_alter_table_reaches_the_tables_under_it_as_postgresql_s_does() {
    let mut w = Snail::open_writing(&written("altered", DDL)).unwrap();
    for (sql, code, words) in [
        ("ALTER TABLE s.q1 ADD COLUMN y int", "42809", "cannot add column to a partition"),
        ("ALTER TABLE ONLY s.q ADD COLUMN u int", "42P16", "column must be added to child tables too"),
        ("ALTER TABLE s.q1 DROP COLUMN v", "42P16", "cannot drop inherited column \"v\""),
        ("ALTER TABLE ONLY s.q DROP COLUMN v", "42P16", "cannot drop column from only the partitioned table when partitions exist\nHINT:  Do not specify the ONLY keyword."),
        ("ALTER TABLE s.q DROP COLUMN d", "42P16", "cannot drop column \"d\" because it is part of the partition key of relation \"q\""),
        ("ALTER TABLE s.q ALTER COLUMN d TYPE timestamp", "42P16", "cannot alter column \"d\" because it is part of the partition key of relation \"q\""),
        ("ALTER TABLE s.q1 ALTER COLUMN v TYPE varchar(9)", "42P16", "cannot alter inherited column \"v\""),
        ("ALTER TABLE ONLY s.q ALTER COLUMN v TYPE varchar(9)", "42P16", "type of inherited column \"v\" must be changed in child tables too"),
        ("ALTER TABLE s.q1 ALTER COLUMN id DROP NOT NULL", "42P16", "column \"id\" is marked NOT NULL in parent table"),
        ("ALTER TABLE s.q ADD CONSTRAINT q_nw CHECK (id > 0) NO INHERIT", "42P16", "cannot add NO INHERIT constraint to partitioned table \"q\""),
        ("ALTER TABLE ONLY s.q ADD CONSTRAINT q_o CHECK (id > 1)", "42P16", "constraint must be added to child tables too"),
        ("ALTER TABLE s.q1 DROP CONSTRAINT q_v", "42P16", "cannot drop inherited constraint \"q_v\" of relation \"q1\""),
        ("ALTER TABLE s.q1 DROP CONSTRAINT q1_pkey", "42P16", "cannot drop inherited constraint \"q1_pkey\" of relation \"q1\""),
        ("ALTER TABLE s.q1 RENAME COLUMN v TO vv", "42P16", "cannot rename inherited column \"v\""),
        ("ALTER TABLE ONLY s.q RENAME COLUMN v TO vv", "42P16", "inherited column \"v\" must be renamed in child tables too"),
        ("ALTER TABLE ONLY s.q RENAME CONSTRAINT q_v TO q_v2", "42P16", "inherited constraint \"q_v\" must be renamed in child tables too"),
        ("ALTER TABLE ONLY s.q ALTER COLUMN v SET NOT NULL", "42P16", "constraint must be added to child tables too\nHINT:  Do not specify the ONLY keyword."),
        ("ALTER TABLE s.q SET (fillfactor = 50)", "42809", "cannot specify storage parameters for a partitioned table\nHINT:  Specify storage parameters for its leaf partitions instead."),
        ("ALTER TABLE s.q CLUSTER ON q_pkey", "0A000", "cannot mark index clustered in partitioned table"),
        ("ALTER TABLE s.q SET UNLOGGED", "42809", "ALTER action SET UNLOGGED cannot be performed on relation \"q\"\nDETAIL:  This operation is not supported for partitioned tables."),
        ("ALTER TABLE s.c ADD COLUMN n int", "42701", "column \"n\" of relation \"c\" already exists"),
    ] {
        assert_eq!(refused(&mut w, sql), (Some(code), words.to_string()), "{sql}");
    }
    rows(&mut w, "ALTER TABLE s.q ADD COLUMN w int");
    rows(&mut w, "ALTER TABLE s.p ADD COLUMN w int");
    assert_eq!(
        noticed(&mut w, "ALTER TABLE s.r ADD COLUMN w int"),
        ["NOTICE:  merging definition of column \"w\" for child \"c\""]
    );
    let columns = "SELECT c.relname, a.attname, a.attislocal, a.attinhcount FROM pg_attribute a \
         JOIN pg_class c ON c.oid = a.attrelid WHERE c.relname IN ('q', 'q1', 'qd', 'c') \
         AND a.attnum > 0 AND NOT a.attisdropped ORDER BY 1, a.attnum";
    assert_eq!(
        rows(&mut w, columns),
        [
            "c|id|t|2", "c|n|f|1", "c|z|t|1", "c|w|f|2",
            "q|id|t|0", "q|d|t|0", "q|v|t|0", "q|w|t|0",
            "q1|id|f|1", "q1|d|f|1", "q1|v|f|1", "q1|w|f|1",
            "qd|id|f|1", "qd|d|f|1", "qd|v|f|1", "qd|w|f|1",
        ]
    );
    rows(&mut w, "ALTER TABLE s.q ALTER COLUMN v TYPE varchar(9)");
    rows(&mut w, "ALTER TABLE s.q ALTER COLUMN v SET DEFAULT 'k'");
    rows(&mut w, "ALTER TABLE ONLY s.p ALTER COLUMN n SET DEFAULT 'o'");
    assert_eq!(
        rows(
            &mut w,
            "SELECT c.relname, a.attname, format_type(a.atttypid, a.atttypmod), \
             pg_get_expr(d.adbin, d.adrelid) FROM pg_attribute a \
             JOIN pg_class c ON c.oid = a.attrelid LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid \
             AND d.adnum = a.attnum WHERE c.relname IN ('q', 'q1', 'q2', 'p', 'c') \
             AND a.attname IN ('v', 'n') ORDER BY 1"
        ),
        [
            "c|n|text|'p'::text",
            "p|n|text|'o'::text",
            "q|v|character varying(9)|'k'::character varying",
            "q1|v|character varying(9)|'k'::character varying",
            "q2|v|character varying(9)|'k'::character varying",
        ]
    );
    rows(&mut w, "ALTER TABLE s.q ALTER COLUMN v SET NOT NULL");
    rows(&mut w, "ALTER TABLE s.q ADD CONSTRAINT q_w CHECK (id > 0)");
    rows(&mut w, "ALTER TABLE s.p ADD CONSTRAINT p_w CHECK (id > 2)");
    assert_eq!(
        rows(
            &mut w,
            "SELECT c.relname, x.conname, x.contype, x.conislocal, x.coninhcount FROM pg_constraint x \
             JOIN pg_class c ON c.oid = x.conrelid WHERE c.relname IN ('q', 'q1', 'p', 'c') \
             AND x.contype IN ('c', 'n') ORDER BY 1, 2"
        ),
        [
            "c|p_id_not_null|n|f|1", "c|p_n|c|t|1", "c|p_w|c|f|1",
            "p|p_id_not_null|n|t|0", "p|p_n|c|t|0", "p|p_w|c|t|0", "p|p_x|c|t|0",
            "q|q_d_not_null|n|t|0", "q|q_id_not_null|n|t|0", "q|q_v|c|t|0",
            "q|q_v_not_null|n|t|0", "q|q_w|c|t|0",
            "q1|q_d_not_null|n|f|1", "q1|q_id_not_null|n|f|1", "q1|q_v|c|f|1",
            "q1|q_v_not_null|n|f|1", "q1|q_w|c|f|1",
        ]
    );
    rows(&mut w, "ALTER TABLE s.q RENAME COLUMN v TO vv");
    rows(&mut w, "ALTER TABLE s.q RENAME COLUMN d TO dd");
    rows(&mut w, "ALTER TABLE s.q RENAME CONSTRAINT q_v TO q_v2");
    assert_eq!(
        rows(
            &mut w,
            "SELECT pg_get_partkeydef('s.q'::regclass), pg_get_constraintdef(x.oid) \
             FROM pg_constraint x WHERE x.conrelid = 's.q1'::regclass AND x.conname = 'q_v2'"
        ),
        ["RANGE (dd)|CHECK (((vv)::text <> ''::text))"]
    );
    rows(&mut w, "ALTER TABLE s.q DROP CONSTRAINT q_w");
    rows(&mut w, "ALTER TABLE s.q DROP COLUMN w");
    rows(&mut w, "ALTER TABLE ONLY s.p DROP COLUMN n");
    assert_eq!(
        rows(&mut w, columns),
        [
            "c|id|t|2", "c|n|t|0", "c|z|t|1", "c|w|f|2",
            "q|id|t|0", "q|dd|t|0", "q|vv|t|0",
            "q1|id|f|1", "q1|dd|f|1", "q1|vv|f|1",
            "qd|id|f|1", "qd|dd|f|1", "qd|vv|f|1",
        ]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT c.relname, x.conname FROM pg_constraint x JOIN pg_class c ON c.oid = x.conrelid \
             WHERE c.relname IN ('q', 'q1', 'c') AND x.contype = 'c' ORDER BY 1, 2"
        ),
        ["c|p_n", "c|p_w", "q|q_v2", "q1|q_v2"]
    );
}

/// The constraints of a hierarchy's tables by name: each table's, its kind, whether its own, how
/// many parents hand it down.
const CONSTRAINTS: &str = "SELECT c.relname, x.conname, x.contype, x.conislocal, x.coninhcount \
     FROM pg_constraint x JOIN pg_class c ON c.oid = x.conrelid WHERE c.relname IN \
     ('q', 'q1', 'q2', 'qd', 'p', 'c', 'l', 'l1', 'l2', 'l21') AND x.contype IN ('p', 'u', 'x', 'f') \
     ORDER BY 1, 2";

/// An ADD COLUMN with a constraint, a generation or an identity, a key, an EXCLUDE or a foreign
/// key added to or dropped from a partitioned table, an identity added through one, a
/// column a partition key's expression reads renamed, and the other changes to a partitioned
/// table: each reaches the tables under it as 18.6's does (`line7/tmp/p33o/r1.sql` to `r6.sql`).
#[cfg(feature = "standalone")]
#[test]
fn an_alter_table_s_other_forms_reach_the_tables_under_it_as_18_6_s_do() {
    let ddl = format!("{DDL} CREATE TABLE s.k (id int PRIMARY KEY);");
    let mut w = Snail::open_writing(&written("forms", &ddl)).unwrap();
    rows(&mut w, "ALTER TABLE s.q ADD COLUMN y int CHECK (y > 0)");
    assert_eq!(
        rows(
            &mut w,
            "SELECT c.relname, x.conislocal, x.coninhcount, pg_get_constraintdef(x.oid) FROM \
             pg_constraint x JOIN pg_class c ON c.oid = x.conrelid WHERE x.conname = 'q_y_check' \
             ORDER BY 1"
        ),
        ["q|t|0|CHECK ((y > 0))", "q1|f|1|CHECK ((y > 0))", "q2|f|1|CHECK ((y > 0))", "qd|f|1|CHECK ((y > 0))"]
    );
    rows(&mut w, "ALTER TABLE s.p ADD COLUMN k int PRIMARY KEY");
    assert_eq!(
        rows(
            &mut w,
            "SELECT c.relname, x.conname, x.contype, x.conislocal, x.coninhcount FROM pg_constraint x \
             JOIN pg_class c ON c.oid = x.conrelid WHERE c.relname IN ('p', 'c') \
             AND x.contype IN ('p', 'n', 'u') ORDER BY 1, 2"
        ),
        [
            "c|p_id_not_null|n|f|1", "c|p_k_not_null|n|f|1",
            "p|p_id_not_null|n|t|0", "p|p_k_not_null|n|t|0", "p|p_pkey|p|t|0",
        ]
    );
    for (sql, code, words) in [
        (
            "ALTER TABLE s.q ADD COLUMN u int UNIQUE",
            "0A000",
            "unique constraint on partitioned table must include all partitioning columns\n\
             DETAIL:  UNIQUE constraint on table \"q\" lacks column \"d\" which is part of the \
             partition key.",
        ),
        (
            "ALTER TABLE s.e ADD CONSTRAINT e_u UNIQUE (a, b)",
            "0A000",
            "unsupported UNIQUE constraint with partition key definition\nDETAIL:  UNIQUE \
             constraints cannot be used when partition keys include expressions.",
        ),
        (
            "ALTER TABLE ONLY s.q ADD CONSTRAINT q_fk FOREIGN KEY (id) REFERENCES s.k",
            "42809",
            "cannot use ONLY for foreign key on partitioned table \"q\" referencing relation \"k\"",
        ),
    ] {
        assert_eq!(refused(&mut w, sql), (Some(code), words.to_string()), "{sql}");
    }
    rows(&mut w, "ALTER TABLE s.q ADD COLUMN g int GENERATED ALWAYS AS (id * 2) STORED");
    rows(&mut w, "ALTER TABLE s.q ADD COLUMN gv int GENERATED ALWAYS AS (id * 3)");
    rows(&mut w, "ALTER TABLE s.q ADD COLUMN i int GENERATED ALWAYS AS IDENTITY");
    rows(&mut w, "ALTER TABLE s.p ADD COLUMN sr serial");
    assert_eq!(
        rows(
            &mut w,
            "SELECT c.relname, a.attname, a.attgenerated, a.attidentity, a.attnotnull, \
             pg_get_expr(d.adbin, d.adrelid) FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid \
             LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
             WHERE c.relname IN ('q', 'q1', 'qd', 'p', 'c') AND a.attname IN ('g', 'gv', 'i', 'sr') \
             ORDER BY 1, 2"
        ),
        [
            "c|sr|||t|nextval('s.p_sr_seq'::regclass)",
            "p|sr|||t|nextval('s.p_sr_seq'::regclass)",
            "q|g|s||f|(id * 2)", "q|gv|v||f|(id * 3)", "q|i||a|t|",
            "q1|g|s||f|(id * 2)", "q1|gv|v||f|(id * 3)", "q1|i||a|t|",
            "qd|g|s||f|(id * 2)", "qd|gv|v||f|(id * 3)", "qd|i||a|t|",
        ]
    );
    rows(&mut w, "ALTER TABLE s.q ADD COLUMN f int REFERENCES s.k");
    rows(&mut w, "ALTER TABLE s.p ADD COLUMN f int REFERENCES s.k");
    assert_eq!(
        refused(&mut w, "INSERT INTO s.q (id, d, f) VALUES (1, '2026-01-05', 9)"),
        (
            Some("23503"),
            "insert or update on table \"q1\" violates foreign key constraint \"q_f_fkey\"\nDETAIL:  Key \
             (f)=(9) is not present in table \"k\"."
                .to_string()
        )
    );
    rows(&mut w, "ALTER TABLE s.q ADD CONSTRAINT q_u UNIQUE (id, d)");
    rows(&mut w, "ALTER TABLE s.l ADD CONSTRAINT l_u UNIQUE (a, b)");
    rows(&mut w, "ALTER TABLE s.q ADD CONSTRAINT q_x EXCLUDE (id WITH =, d WITH =)");
    assert_eq!(
        rows(&mut w, CONSTRAINTS),
        [
            "l|l_u|u|t|0", "l1|l1_a_b_key|u|f|1", "l2|l2_a_b_key|u|f|1", "l21|l21_a_b_key|u|f|1",
            "p|p_f_fkey|f|t|0", "p|p_pkey|p|t|0",
            "q|q_f_fkey|f|t|0", "q|q_pkey|p|t|0", "q|q_u|u|t|0", "q|q_x|x|t|0",
            "q1|q1_id_d_excl|x|f|1", "q1|q1_id_d_key|u|f|1", "q1|q1_pkey|p|f|1", "q1|q_f_fkey|f|f|1",
            "q2|q2_id_d_excl|x|f|1", "q2|q2_id_d_key|u|f|1", "q2|q2_pkey|p|f|1", "q2|q_f_fkey|f|f|1",
            "qd|q_f_fkey|f|f|1", "qd|qd_id_d_excl|x|f|1", "qd|qd_id_d_key|u|f|1", "qd|qd_pkey|p|f|1",
        ]
    );
    for name in ["q1_id_d_key", "q_f_fkey", "q1_id_d_excl"] {
        assert_eq!(
            refused(&mut w, &format!("ALTER TABLE s.q1 DROP CONSTRAINT {name}")),
            (Some("42P16"), format!("cannot drop inherited constraint \"{name}\" of relation \"q1\"")),
        );
    }
    rows(&mut w, "ALTER TABLE s.q1 ADD CONSTRAINT q1_v UNIQUE (v)");
    rows(&mut w, "ALTER TABLE s.q1 DROP CONSTRAINT q1_v");
    rows(&mut w, "ALTER TABLE s.q DROP CONSTRAINT q_u");
    rows(&mut w, "ALTER TABLE ONLY s.q DROP CONSTRAINT q_f_fkey");
    rows(&mut w, "ALTER TABLE s.q DROP CONSTRAINT q_x");
    rows(&mut w, "ALTER TABLE s.q DROP CONSTRAINT q_pkey");
    rows(&mut w, "ALTER TABLE s.l DROP CONSTRAINT l_u");
    assert_eq!(rows(&mut w, CONSTRAINTS), ["p|p_f_fkey|f|t|0", "p|p_pkey|p|t|0"]);
    rows(&mut w, "ALTER TABLE s.q ADD PRIMARY KEY (id, d)");
    // An identity added through a partitioned table; an identity's or a generation's change refused on a
    // partition or under ONLY.
    rows(&mut w, "ALTER TABLE s.q ADD COLUMN j int NOT NULL");
    for (sql, code, words) in [
        ("ALTER TABLE s.q1 ALTER COLUMN j ADD GENERATED ALWAYS AS IDENTITY", "42P16", "cannot add identity to a column of a partition"),
        ("ALTER TABLE ONLY s.q ALTER COLUMN j ADD GENERATED ALWAYS AS IDENTITY", "42P16", "cannot add identity to a column of only the partitioned table\nHINT:  Do not specify the ONLY keyword."),
        ("ALTER TABLE s.q1 ALTER COLUMN i SET GENERATED BY DEFAULT", "42P16", "cannot change identity column of a partition"),
        ("ALTER TABLE s.q1 ALTER COLUMN i DROP IDENTITY", "42P16", "cannot drop identity from a column of a partition"),
        ("ALTER TABLE s.q1 ALTER COLUMN g DROP EXPRESSION", "42P16", "cannot drop generation expression from inherited column"),
        ("ALTER TABLE ONLY s.q ALTER COLUMN g DROP EXPRESSION", "0A000", "ALTER TABLE / DROP EXPRESSION must be applied to child tables too"),
        ("ALTER TABLE ONLY s.q ADD CONSTRAINT q_nn NOT NULL v", "42P16", "constraint must be added to child tables too"),
        ("ALTER TABLE s.q SET WITHOUT CLUSTER", "0A000", "cannot mark index clustered in partitioned table"),
    ] {
        assert_eq!(refused(&mut w, sql), (Some(code), words.to_string()), "{sql}");
    }
    rows(&mut w, "ALTER TABLE s.q ALTER COLUMN j ADD GENERATED ALWAYS AS IDENTITY");
    rows(&mut w, "INSERT INTO s.q (id, d, v) VALUES (1, '2026-01-05', 'z')");
    assert_eq!(
        refused(&mut w, "INSERT INTO s.q (id, d, v) VALUES (1, '2026-01-05', 'z')"),
        (
            Some("23505"),
            "duplicate key value violates unique constraint \"q1_pkey\"\nDETAIL:  Key (id, d)=(1, \
             2026-01-05) already exists."
                .to_string()
        )
    );
    rows(&mut w, "ALTER TABLE s.p ALTER COLUMN id ADD GENERATED BY DEFAULT AS IDENTITY");
    assert_eq!(
        rows(
            &mut w,
            "SELECT c.relname, a.attname, a.attidentity, pg_get_expr(d.adbin, d.adrelid) FROM \
             pg_attribute a JOIN pg_class c ON c.oid = a.attrelid LEFT JOIN pg_attrdef d ON \
             d.adrelid = a.attrelid AND d.adnum = a.attnum WHERE c.relname IN ('q', 'q1', 'p', 'c') \
             AND a.attname IN ('i', 'j', 'g', 'gv', 'id') ORDER BY 1, 2"
        ),
        [
            "c|id||", "p|id|d|",
            "q|g||(id * 2)", "q|gv||(id * 3)", "q|i|a|", "q|id||", "q|j|a|",
            "q1|g||(id * 2)", "q1|gv||(id * 3)", "q1|i|a|", "q1|id||", "q1|j|a|",
        ]
    );
    assert_eq!(rows(&mut w, "INSERT INTO s.q (id, d, v) VALUES (2, '2026-01-06', 'a') RETURNING i, g, gv"), ["4|4|6"]);
    rows(&mut w, "ALTER TABLE s.q ADD CONSTRAINT q_fk2 FOREIGN KEY (id) REFERENCES s.k NOT VALID");
    rows(&mut w, "INSERT INTO s.k VALUES (1), (2)");
    rows(&mut w, "ALTER TABLE s.q VALIDATE CONSTRAINT q_fk2");
    rows(&mut w, "ALTER TABLE s.q ALTER CONSTRAINT q_fk2 DEFERRABLE INITIALLY DEFERRED");
    assert_eq!(
        rows(
            &mut w,
            "SELECT c.relname, x.conname, x.contype, x.convalidated, x.condeferrable, x.condeferred, \
             x.conislocal, x.coninhcount FROM pg_constraint x JOIN pg_class c ON c.oid = x.conrelid \
             WHERE x.conname = 'q_fk2' ORDER BY 1"
        ),
        [
            "q|q_fk2|f|t|t|t|t|0", "q1|q_fk2|f|t|t|t|f|1", "q2|q_fk2|f|t|t|t|f|1", "qd|q_fk2|f|t|t|t|f|1",
        ]
    );
    rows(&mut w, "CREATE TRIGGER t1 BEFORE INSERT ON s.q FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()");
    rows(&mut w, "CREATE TRIGGER t2 BEFORE UPDATE ON s.q1 FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()");
    let triggers = "SELECT c.relname, t.tgname, t.tgenabled FROM pg_trigger t JOIN pg_class c \
         ON c.oid = t.tgrelid WHERE c.relname LIKE 'q%' AND NOT t.tgisinternal ORDER BY 1, 2";
    rows(&mut w, "ALTER TABLE s.q DISABLE TRIGGER USER");
    assert_eq!(rows(&mut w, triggers), ["q|t1|D", "q1|t1|D", "q1|t2|O", "q2|t1|D", "qd|t1|D"]);
    rows(&mut w, "ALTER TABLE s.q ENABLE TRIGGER t1");
    rows(&mut w, "ALTER TABLE ONLY s.q ENABLE ALWAYS TRIGGER t1");
    assert_eq!(rows(&mut w, triggers), ["q|t1|A", "q1|t1|O", "q1|t2|O", "q2|t1|O", "qd|t1|O"]);
    // A column a partition key's expression reads, renamed.
    rows(&mut w, "ALTER TABLE s.e RENAME COLUMN a TO aa");
    assert_eq!(rows(&mut w, "SELECT pg_get_partkeydef('s.e'::regclass)"), ["RANGE (((aa + 1)), lower(b))"]);
    rows(&mut w, "INSERT INTO s.e VALUES (3, 'm')");
    assert_eq!(rows(&mut w, "SELECT tableoid::regclass, aa, b FROM s.e"), ["s.e1|3|m"]);
}

/// A key added to a partitioned table alone stands invalid, no arbiter, until each partition holds
/// one of its definition attached under it; a partition's own key of a new parent key's
/// definition is attached under it; each names its parent's constraint, as 18.6's do
/// (`line7/tmp/p33o/t2.sql`, `t2.pg`).
#[cfg(feature = "standalone")]
#[test]
fn a_key_on_a_partitioned_table_alone_stands_invalid_until_each_partition_holds_one_as_18_6_s_does() {
    let mut w = Snail::open_writing(&written("only-key", DDL)).unwrap();
    let valid = "SELECT c.relname, i.indisvalid FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace AND n.nspname = 's' WHERE c.relname LIKE '%v%' \
         ORDER BY 1";
    let parents = |kinds: &str, like: &str| {
        format!(
            "SELECT c.relname, x.conname, x.conislocal, x.coninhcount, coalesce(p.conname, '') \
             FROM pg_constraint x JOIN pg_class c ON c.oid = x.conrelid JOIN pg_namespace n ON \
             n.oid = c.relnamespace AND n.nspname = 's' LEFT JOIN pg_constraint p ON p.oid = \
             x.conparentid WHERE x.contype IN ({kinds}) AND c.relname LIKE '{like}' ORDER BY 1, 2"
        )
    };
    let attach = |child: &str, detail: &str| {
        format!("cannot attach index \"{child}\" as a partition of index \"q_v_u\"\nDETAIL:  {detail}")
    };
    let no_arbiter = (
        Some("42P10"),
        "there is no unique or exclusion constraint matching the ON CONFLICT specification".to_string(),
    );
    rows(&mut w, "ALTER TABLE ONLY s.q ADD CONSTRAINT q_v_u UNIQUE (v, d)");
    assert_eq!(rows(&mut w, valid), ["q_v_u|f"]);
    rows(&mut w, "INSERT INTO s.q VALUES (1, '2026-01-05', 'a'), (2, '2026-01-05', 'a')");
    for on in ["(v, d)", "ON CONSTRAINT q_v_u"] {
        let sql = format!("INSERT INTO s.q VALUES (3, '2026-01-06', 'b') ON CONFLICT {on} DO NOTHING");
        assert_eq!(refused(&mut w, &sql), no_arbiter, "{sql}");
    }
    rows(&mut w, "CREATE TABLE s.q3 PARTITION OF s.q FOR VALUES FROM ('2025-01-01') TO ('2026-01-01')");
    assert_eq!(rows(&mut w, valid), ["q3_v_d_key|t", "q_v_u|f"]);
    rows(&mut w, "DELETE FROM s.q WHERE id = 2");
    rows(&mut w, "CREATE UNIQUE INDEX q1_vu ON s.q1 (v, d)");
    assert_eq!(
        refused(&mut w, "ALTER INDEX s.q_v_u ATTACH PARTITION s.q1_vu"),
        (
            Some("42P17"),
            attach(
                "q1_vu",
                "The index \"q_v_u\" belongs to a constraint in table \"q\" but no constraint exists \
                 for index \"q1_vu\"."
            )
        )
    );
    rows(&mut w, "ALTER TABLE s.q1 ADD CONSTRAINT q1_vk UNIQUE (v, d)");
    rows(&mut w, "ALTER INDEX s.q_v_u ATTACH PARTITION s.q1_vk");
    rows(&mut w, "ALTER INDEX s.q_v_u ATTACH PARTITION s.q1_vk");
    assert_eq!(
        refused(&mut w, "ALTER INDEX s.q_v_u ATTACH PARTITION s.q1_vu"),
        (Some("55000"), attach("q1_vu", "Another index is already attached for partition \"q1\"."))
    );
    rows(&mut w, "ALTER TABLE s.q2 ADD CONSTRAINT q2_vu UNIQUE (v, d)");
    rows(&mut w, "ALTER INDEX s.q_v_u ATTACH PARTITION s.q2_vu");
    assert_eq!(rows(&mut w, valid), ["q1_vk|t", "q1_vu|t", "q2_vu|t", "q3_v_d_key|t", "q_v_u|f"]);
    rows(&mut w, "ALTER TABLE s.qd ADD CONSTRAINT qd_vu UNIQUE (v, d)");
    rows(&mut w, "ALTER INDEX s.q_v_u ATTACH PARTITION s.qd_vu");
    assert_eq!(
        rows(&mut w, valid),
        ["q1_vk|t", "q1_vu|t", "q2_vu|t", "q3_v_d_key|t", "q_v_u|t", "qd_vu|t"]
    );
    assert_eq!(
        rows(&mut w, &parents("'u', 'p'", "q%")),
        [
            "q|q_pkey|t|0|", "q|q_v_u|t|0|",
            "q1|q1_pkey|f|1|q_pkey", "q1|q1_vk|f|1|q_v_u",
            "q2|q2_pkey|f|1|q_pkey", "q2|q2_vu|f|1|q_v_u",
            "q3|q3_pkey|f|1|q_pkey", "q3|q3_v_d_key|f|1|q_v_u",
            "qd|qd_pkey|f|1|q_pkey", "qd|qd_vu|f|1|q_v_u",
        ]
    );
    rows(&mut w, "INSERT INTO s.q VALUES (3, '2026-01-05', 'a') ON CONFLICT (v, d) DO NOTHING");
    rows(&mut w, "INSERT INTO s.q VALUES (3, '2026-01-05', 'a') ON CONFLICT ON CONSTRAINT q_v_u DO NOTHING");
    assert_eq!(rows(&mut w, "SELECT count(*) FROM s.q"), ["1"]);
    assert_eq!(
        refused(&mut w, "INSERT INTO s.q VALUES (4, '2026-02-05', 'a'), (5, '2026-02-05', 'a')").0,
        Some("23505")
    );
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.q1 DROP CONSTRAINT q1_vk"),
        (Some("42P16"), "cannot drop inherited constraint \"q1_vk\" of relation \"q1\"".to_string())
    );
    rows(&mut w, "ALTER TABLE s.l1 ADD CONSTRAINT l1_ab UNIQUE (a, b)");
    rows(&mut w, "CREATE UNIQUE INDEX l21_plain ON s.l21 (a, b)");
    rows(&mut w, "ALTER TABLE s.l ADD UNIQUE (a, b)");
    assert_eq!(
        rows(&mut w, &parents("'u'", "l%")),
        [
            "l|l_a_b_key|t|0|",
            "l1|l1_ab|f|1|l_a_b_key",
            "l2|l2_a_b_key|f|1|l_a_b_key",
            "l21|l21_a_b_key|f|1|l2_a_b_key",
        ]
    );
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.l1 DROP CONSTRAINT l1_ab"),
        (Some("42P16"), "cannot drop inherited constraint \"l1_ab\" of relation \"l1\"".to_string())
    );
    rows(&mut w, "ALTER TABLE s.l DROP CONSTRAINT l_a_b_key");
    assert_eq!(
        rows(
            &mut w,
            "SELECT c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace AND \
             n.nspname = 's' WHERE c.relkind IN ('i', 'I') AND c.relname LIKE 'l%' ORDER BY 1"
        ),
        ["l21_plain"]
    );
}

/// ALTER CONSTRAINT changes a foreign key's deferrability, on a partitioned table on each
/// partition's made from it, refused on another kind of constraint, under ONLY or on a
/// partition's, as 18.6's ATExecAlterConstraint does (`line7/tmp/p33o/ac2.sql`).
#[cfg(feature = "standalone")]
#[test]
fn alter_constraint_changes_a_foreign_key_s_deferrability_as_18_6_s_does() {
    let ddl = format!("{DDL} CREATE TABLE s.k (id int PRIMARY KEY);");
    let mut w = Snail::open_writing(&written("alter-constraint", &ddl)).unwrap();
    rows(&mut w, "ALTER TABLE s.q ADD CONSTRAINT q_fk2 FOREIGN KEY (id) REFERENCES s.k");
    rows(&mut w, "CREATE TABLE s.z (id int CONSTRAINT z_c CHECK (id > 0) REFERENCES s.k, w int NOT NULL)");
    let deferral = "SELECT c.relname, x.conname, x.condeferrable, x.condeferred FROM pg_constraint x \
         JOIN pg_class c ON c.oid = x.conrelid WHERE x.conname IN ('z_id_fkey', 'q_fk2') ORDER BY 1";
    for (sql, z) in [
        ("ALTER TABLE s.z ALTER CONSTRAINT z_id_fkey INITIALLY DEFERRED", "z|z_id_fkey|t|t"),
        ("ALTER TABLE s.z ALTER CONSTRAINT z_id_fkey INITIALLY IMMEDIATE", "z|z_id_fkey|f|f"),
        ("ALTER TABLE s.z ALTER CONSTRAINT z_id_fkey DEFERRABLE", "z|z_id_fkey|t|f"),
        ("ALTER TABLE s.z ALTER CONSTRAINT z_id_fkey ENFORCED", "z|z_id_fkey|t|f"),
        ("ALTER TABLE s.z ALTER CONSTRAINT z_id_fkey", "z|z_id_fkey|t|f"),
    ] {
        rows(&mut w, sql);
        assert_eq!(rows(&mut w, deferral).last().map(String::as_str), Some(z), "{sql}");
    }
    for (sql, code, words) in [
        ("ALTER TABLE s.z ALTER CONSTRAINT z_id_fkey NOT VALID", "0A000", "constraints cannot be altered to be NOT VALID"),
        ("ALTER TABLE s.z ALTER CONSTRAINT z_c DEFERRABLE", "42809", "constraint \"z_c\" of relation \"z\" is not a foreign key constraint"),
        ("ALTER TABLE s.z ALTER CONSTRAINT z_c NOT ENFORCED", "42809", "cannot alter enforceability of constraint \"z_c\" of relation \"z\""),
        ("ALTER TABLE s.z ALTER CONSTRAINT z_w_not_null DEFERRABLE", "42809", "constraint \"z_w_not_null\" of relation \"z\" is not a foreign key constraint"),
        ("ALTER TABLE s.z ALTER CONSTRAINT nope DEFERRABLE", "42704", "constraint \"nope\" of relation \"z\" does not exist"),
        ("ALTER TABLE ONLY s.q ALTER CONSTRAINT q_fk2 DEFERRABLE", "42P16", "constraint must be altered in child tables too\nHINT:  Do not specify the ONLY keyword."),
        (
            "ALTER TABLE s.q1 ALTER CONSTRAINT q_fk2 DEFERRABLE",
            "55000",
            "cannot alter constraint \"q_fk2\" on relation \"q1\"\nDETAIL:  Constraint \"q_fk2\" is derived from \
             constraint \"q_fk2\" of relation \"q\".\nHINT:  You may alter the constraint it derives from instead.",
        ),
    ] {
        assert_eq!(refused(&mut w, sql), (Some(code), words.to_string()), "{sql}");
    }
    rows(&mut w, "ALTER TABLE s.q ALTER CONSTRAINT q_fk2 DEFERRABLE INITIALLY DEFERRED");
    assert_eq!(
        rows(&mut w, deferral),
        ["q|q_fk2|t|t", "q1|q_fk2|t|t", "q2|q_fk2|t|t", "qd|q_fk2|t|t", "z|z_id_fkey|t|f"]
    );
    rows(&mut w, "BEGIN");
    rows(&mut w, "INSERT INTO s.q VALUES (77, '2026-01-09', 'a')");
    rows(&mut w, "INSERT INTO s.k VALUES (77)");
    rows(&mut w, "COMMIT");
    assert_eq!(rows(&mut w, "SELECT id FROM s.q"), ["77"]);
}

/// ALTER CONSTRAINT sets a foreign key NOT ENFORCED and ENFORCED again, the rows checked as it is
/// enforced, and a not-null constraint NO INHERIT and INHERIT, its children's constraint left their
/// own, as 18.6's ATExecAlterConstraint does (`line7/tmp/p33q/c1.sql`).
#[cfg(feature = "standalone")]
#[test]
fn alter_constraint_changes_enforcement_and_a_not_null_s_inheritance_as_18_6_s_does() {
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.p (id int PRIMARY KEY); \
         CREATE TABLE s.z (id int, v int NOT NULL, CONSTRAINT z_id_fkey FOREIGN KEY (id) REFERENCES s.p);";
    let mut w = Snail::open_writing(&written("alter-enforced", ddl)).unwrap();
    rows(&mut w, "INSERT INTO s.p VALUES (1), (2)");
    rows(&mut w, "INSERT INTO s.z VALUES (1, 1), (2, 2)");
    let key = "SELECT conname, conenforced, convalidated, condeferrable FROM pg_constraint \
         WHERE conname = 'z_id_fkey'";
    let triggers = "SELECT count(*) FROM pg_trigger WHERE tgconstraint = \
         (SELECT oid FROM pg_constraint WHERE conname = 'z_id_fkey')";
    rows(&mut w, "ALTER TABLE s.z ALTER CONSTRAINT z_id_fkey NOT ENFORCED");
    assert_eq!(rows(&mut w, key), ["z_id_fkey|f|f|f"]);
    assert_eq!(rows(&mut w, triggers), ["0"]);
    rows(&mut w, "INSERT INTO s.z VALUES (9, 9)");
    rows(&mut w, "DELETE FROM s.p WHERE id = 2");
    rows(&mut w, "ALTER TABLE s.z ALTER CONSTRAINT z_id_fkey NOT ENFORCED");
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.z ALTER CONSTRAINT z_id_fkey ENFORCED"),
        (
            Some("23503"),
            "insert or update on table \"z\" violates foreign key constraint \"z_id_fkey\"\nDETAIL:  Key \
             (id)=(2) is not present in table \"p\"."
                .into()
        )
    );
    rows(&mut w, "DELETE FROM s.z WHERE id IN (2, 9)");
    rows(&mut w, "ALTER TABLE s.z ALTER CONSTRAINT z_id_fkey ENFORCED");
    assert_eq!(rows(&mut w, key), ["z_id_fkey|t|t|f"]);
    assert_eq!(rows(&mut w, triggers), ["4"]);
    assert_eq!(refused(&mut w, "INSERT INTO s.z VALUES (9, 9)").0, Some("23503"));
    rows(&mut w, "ALTER TABLE s.z ALTER CONSTRAINT z_id_fkey NOT ENFORCED DEFERRABLE");
    assert_eq!(rows(&mut w, key), ["z_id_fkey|f|f|t"]);
    let not_null = "SELECT conrelid::regclass, conname, connoinherit, conislocal, coninhcount \
         FROM pg_constraint WHERE contype = 'n' AND connamespace = 's'::regnamespace ORDER BY 1, 2";
    rows(&mut w, "ALTER TABLE s.z ALTER CONSTRAINT z_v_not_null NO INHERIT");
    assert_eq!(rows(&mut w, not_null), ["s.p|p_id_not_null|f|t|0", "s.z|z_v_not_null|t|t|0"]);
    rows(&mut w, "ALTER TABLE s.z ALTER CONSTRAINT z_v_not_null INHERIT");
    assert_eq!(rows(&mut w, not_null), ["s.p|p_id_not_null|f|t|0", "s.z|z_v_not_null|f|t|0"]);
    for (sql, code, words) in [
        (
            "ALTER TABLE s.z ALTER CONSTRAINT z_id_fkey NOT ENFORCED ENFORCED",
            "42601",
            "conflicting constraint properties",
        ),
        (
            "ALTER TABLE s.z ALTER CONSTRAINT z_id_fkey NO INHERIT",
            "42809",
            "constraint \"z_id_fkey\" of relation \"z\" is not a not-null constraint",
        ),
        (
            "ALTER TABLE s.z ALTER CONSTRAINT z_v_not_null NO INHERIT DEFERRABLE",
            "42809",
            "constraint \"z_v_not_null\" of relation \"z\" is not a foreign key constraint",
        ),
    ] {
        assert_eq!(refused(&mut w, sql), (Some(code), words.to_string()), "{sql}");
    }
    rows(&mut w, "CREATE TABLE s.c () INHERITS (s.z)");
    rows(&mut w, "ALTER TABLE s.z ALTER CONSTRAINT z_v_not_null NO INHERIT");
    assert_eq!(
        rows(&mut w, not_null),
        ["s.p|p_id_not_null|f|t|0", "s.z|z_v_not_null|t|t|0", "s.c|z_v_not_null|f|t|0"]
    );
    rows(&mut w, "ALTER TABLE s.z ALTER CONSTRAINT z_v_not_null INHERIT");
    assert_eq!(
        rows(&mut w, not_null),
        ["s.p|p_id_not_null|f|t|0", "s.z|z_v_not_null|f|t|0", "s.c|z_v_not_null|f|t|1"]
    );
}
/// A hierarchy lies whole in one snail: a partition or a child naming a table of another snail
/// opened beside it is refused by name.
#[cfg(feature = "standalone")]
#[test]
fn a_partition_or_a_child_of_another_snail_s_table_is_refused_by_name() {
    let paths = weather::released_apart(
        "hierarchy-apart",
        &[
            "CREATE SCHEMA x; CREATE TABLE x.p (id int, d date) PARTITION BY RANGE (d); \
             CREATE TABLE x.r (id int);",
            "CREATE SCHEMA s; CREATE TABLE s.a (id int, d date);",
        ],
        18,
    );
    let mut w =
        warren_snail::read::Snails::open_writing(&[paths[0].as_path(), paths[1].as_path()]).unwrap();
    for (sql, words) in [
        (
            "CREATE TABLE s.c PARTITION OF x.p FOR VALUES FROM ('2026-01-01') TO ('2026-02-01')",
            "CREATE TABLE s.c is refused: x.p lies in the snail of schema \"x\", and a hierarchy \
             lies whole in one snail",
        ),
        (
            "CREATE TABLE s.c () INHERITS (x.r)",
            "CREATE TABLE s.c is refused: x.r lies in the snail of schema \"x\", and a hierarchy \
             lies whole in one snail",
        ),
        (
            "ALTER TABLE x.p ATTACH PARTITION s.a FOR VALUES FROM ('2026-01-01') TO ('2026-02-01')",
            "ALTER TABLE x.p is refused: s.a lies in the snail of schema \"s\", and a hierarchy \
             lies whole in one snail",
        ),
    ] {
        let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!(e.to_string(), words, "{sql}");
    }
}

// A hash partition's rows held to its bound over every type with a hash operator class, each row's
// partition among three the one 18.6's satisfies_hash_partition gave (`p31/h5.out`, `h6.out`):
// attached at either other remainder it is refused, at its own taken.
#[test]
#[cfg(feature = "standalone")]
fn a_hash_partition_holds_its_rows_by_postgresql_s_hash_of_every_type() {
    let ddl = "CREATE SCHEMA s; \
         CREATE TABLE s.hn (n numeric, d date, a int[], j jsonb, r int4range, ts timestamptz, \
           i interval) PARTITION BY HASH (n, d, a, j, r, ts, i); \
         CREATE TABLE s.hx (t text[], m int4multirange, c char(3), u inet) \
           PARTITION BY HASH (t, m, c, u);";
    let mut w = Snail::open_writing(&written("hashed", ddl)).unwrap();
    let cases: [(&str, &str, i32); 9] = [
        ("hn", "(1.50, '2026-01-02', '{1,2}', '{\"a\": [1, true]}', '[1,4)', '2026-03-04 05:06:07+00', '1 day 2 hours')", 1),
        ("hn", "(0, NULL, '{}', 'null', 'empty', NULL, '-3 mons')", 2),
        ("hn", "(-12345.6789, '1999-12-31', '{NULL,3}', '[]', '(,5)', '1969-12-31 23:59:59.5+00', NULL)", 0),
        ("hn", "(NULL, 'infinity', NULL, '\"x\"', NULL, 'infinity', '0')", 2),
        ("hn", "(100000000, '2000-01-01', '{{1},{2}}', '{\"b\": {\"c\": 2.0}, \"aa\": false}', '[0,)', '2000-01-01 00:00+00', '30 days')", 1),
        ("hx", "('{a,b}', '{[1,3)}', 'ab', '10.1.2.3/8')", 1),
        ("hx", "(NULL, NULL, NULL, '::1')", 1),
        ("hx", "('{\"\"}', '{}', 'z', NULL)", 2),
        ("hx", "('{NULL,x}', '{(,0),[5,)}', '', '192.168.0.0/16')", 1),
    ];
    for (i, (parent, row, part)) in cases.iter().enumerate() {
        rows(&mut w, &format!("CREATE TABLE s.k{i} (LIKE s.{parent})"));
        rows(&mut w, &format!("INSERT INTO s.k{i} VALUES {row}"));
        let attach = |k: i32| {
            format!("ALTER TABLE s.{parent} ATTACH PARTITION s.k{i} FOR VALUES WITH (MODULUS 3, REMAINDER {k})")
        };
        for k in (0..3).filter(|k| k != part) {
            assert_eq!(
                refused(&mut w, &attach(k)),
                (
                    Some("23514"),
                    format!("partition constraint of relation \"k{i}\" is violated by some row")
                ),
                "{row} at {k}"
            );
        }
        rows(&mut w, &attach(*part));
        rows(&mut w, &format!("ALTER TABLE s.{parent} DETACH PARTITION s.k{i}"));
    }
}

// A hash key under a nondeterministic collation, hashed by its ICU sort key as 18.6 hashes it: each
// row held to the partition 18.6 routed it to (`p31b/ci.sql`).
#[test]
#[cfg(all(feature = "standalone", feature = "collations"))]
fn a_hash_partition_under_a_nondeterministic_collation_holds_its_rows_as_postgresql_routes_them() {
    let ddl = "CREATE SCHEMA s; \
         CREATE COLLATION s.ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false); \
         CREATE TABLE s.h (v text COLLATE s.ci) PARTITION BY HASH (v); \
         CREATE TABLE s.b (v char(4) COLLATE s.ci) PARTITION BY HASH (v);";
    let mut w = Snail::open_writing(&written("hashed-ci", ddl)).unwrap();
    let cases: [(&str, &str, i32, i32); 14] = [
        ("h", "B", 3, 0),
        ("h", "WARREN", 3, 0),
        ("h", "b", 3, 0),
        ("h", "warren", 3, 0),
        ("h", "", 3, 1),
        ("h", "Straße", 3, 1),
        ("h", "A", 3, 2),
        ("h", "a", 3, 2),
        ("h", "snail line seven", 3, 2),
        ("h", "é", 3, 2),
        ("b", "AB", 2, 0),
        ("b", "ab", 2, 0),
        ("b", "x", 2, 0),
        ("b", "Yz  ", 2, 1),
    ];
    for (i, (parent, v, modulus, part)) in cases.iter().enumerate() {
        rows(&mut w, &format!("CREATE TABLE s.k{i} (LIKE s.{parent})"));
        rows(&mut w, &format!("INSERT INTO s.k{i} VALUES ('{v}')"));
        let attach = |k: i32| {
            format!(
                "ALTER TABLE s.{parent} ATTACH PARTITION s.k{i} FOR VALUES WITH (MODULUS {modulus}, \
                 REMAINDER {k})"
            )
        };
        for k in (0..*modulus).filter(|k| k != part) {
            assert_eq!(
                refused(&mut w, &attach(k)),
                (
                    Some("23514"),
                    format!("partition constraint of relation \"k{i}\" is violated by some row")
                ),
                "{v} at {k}"
            );
        }
        rows(&mut w, &attach(*part));
        rows(&mut w, &format!("ALTER TABLE s.{parent} DETACH PARTITION s.k{i}"));
    }
}

// A bound's literal read on the zone is read under the zone of the session declaring it and kept
// as the instant it gave, whatever zone reads it later (`p31b/z2.sql`).
#[cfg(feature = "standalone")]
#[test]
fn a_bound_s_literal_on_the_zone_is_kept_as_the_declaring_session_read_it() {
    let path = written("zoned", "CREATE SCHEMA s;");
    let bounds = "SELECT relname, pg_get_expr(relpartbound, oid) FROM pg_class \
         WHERE relname IN ('z1', 'w1', 'u1') ORDER BY 1";
    let want = [
        "u1|FOR VALUES FROM ('2026-01-01 00:00:00') TO ('2026-02-01 00:00:00')",
        "w1|FOR VALUES IN ('10:00:00-05')",
        "z1|FOR VALUES FROM ('2026-01-01 05:00:00+00') TO ('2026-02-01 05:00:00+00')",
    ];
    {
        let mut w = Snail::open_writing(&path).unwrap();
        for sql in [
            "SET TimeZone = '+05:00'",
            "CREATE TABLE s.z (t timestamptz) PARTITION BY RANGE (t)",
            "CREATE TABLE s.z1 PARTITION OF s.z FOR VALUES FROM ('2026-01-01') TO ('2026-02-01')",
            "CREATE TABLE s.w (t timetz) PARTITION BY LIST (t)",
            "CREATE TABLE s.w1 PARTITION OF s.w FOR VALUES IN ('10:00')",
            "CREATE TABLE s.u (t timestamp) PARTITION BY RANGE (t)",
            "CREATE TABLE s.u1 PARTITION OF s.u FOR VALUES FROM ('2026-01-01 00:00:00+09') TO ('2026-02-01')",
            "SET TimeZone = 'UTC'",
        ] {
            rows(&mut w, sql);
        }
        assert_eq!(rows(&mut w, bounds), want);
        rows(&mut w, "CREATE TABLE s.z2 PARTITION OF s.z FOR VALUES FROM ('2026-02-01 05:00:00+00') TO ('2026-03-01')");
        rows(&mut w, "CREATE TABLE s.z0 PARTITION OF s.z FOR VALUES FROM ('2025-12-01') TO ('2026-01-01 05:00:00+00')");
    }
    let mut w = Snail::open_writing(&path).unwrap();
    assert_eq!(rows(&mut w, bounds), want);
}

// DETACH PARTITION … CONCURRENTLY taken in one step, refused where 18.6 refuses it; FINALIZE
// answered as 18.6 answers where no detach is pending (`p31b/dc.sql`, `dc2.sql`).
#[cfg(feature = "standalone")]
#[test]
fn a_detach_concurrently_is_taken_in_one_step_and_refused_as_postgresql_refuses_it() {
    let mut w = Snail::open_writing(&written("detached", DDL)).unwrap();
    rows(&mut w, "ALTER TABLE s.l DETACH PARTITION s.l1 CONCURRENTLY");
    rows(&mut w, "ALTER TABLE s.h DETACH PARTITION s.h0 CONCURRENTLY");
    assert_eq!(
        rows(
            &mut w,
            "SELECT relname, relispartition FROM pg_class WHERE relname IN ('l1', 'h0') ORDER BY 1"
        ),
        ["h0|f", "l1|f"]
    );
    rows(&mut w, "BEGIN");
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.e DETACH PARTITION s.e1 CONCURRENTLY"),
        (
            Some("25001"),
            "ALTER TABLE ... DETACH CONCURRENTLY cannot run inside a transaction block".to_string()
        )
    );
    rows(&mut w, "ROLLBACK");
    for (sql, code, words) in [
        ("ALTER TABLE s.q DETACH PARTITION s.q1 CONCURRENTLY", "55000", "cannot detach partitions concurrently when a default partition exists"),
        ("ALTER TABLE s.q DETACH PARTITION s.r CONCURRENTLY", "55000", "cannot detach partitions concurrently when a default partition exists"),
        ("ALTER TABLE s.l DETACH PARTITION s.l1 FINALIZE", "42P01", "relation \"l1\" is not a partition of relation \"l\""),
        ("ALTER TABLE s.q DETACH PARTITION s.q2 FINALIZE", "55000", "cannot complete detaching partition \"q2\"\nDETAIL:  There's no pending concurrent detach."),
        ("ALTER TABLE s.q DETACH PARTITION s.qd FINALIZE", "55000", "cannot complete detaching partition \"qd\"\nDETAIL:  There's no pending concurrent detach."),
        ("ALTER TABLE s.p DETACH PARTITION s.c CONCURRENTLY", "42809", "ALTER action DETACH PARTITION cannot be performed on relation \"p\"\nDETAIL:  This operation is not supported for tables."),
        ("ALTER TABLE s.p DETACH PARTITION s.c FINALIZE", "42809", "ALTER action DETACH PARTITION ... FINALIZE cannot be performed on relation \"p\"\nDETAIL:  This operation is not supported for tables."),
    ] {
        assert_eq!(refused(&mut w, sql), (Some(code), words.to_string()), "{sql}");
    }
}

#[cfg(feature = "standalone")]
#[test]
fn a_partition_key_on_the_table_s_whole_row_holds_its_bounds_and_rows_as_postgresql_s_does() {
    let path = written("whole", "CREATE SCHEMA s;");
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "CREATE TABLE s.x (a int, b text) PARTITION BY RANGE ((x))");
    assert_eq!(rows(&mut w, "SELECT pg_get_partkeydef('s.x'::regclass)"), ["RANGE ((x.*))"]);
    assert_eq!(
        rows(
            &mut w,
            "SELECT partattrs, pg_get_expr(partexprs, partrelid), partclass::text, partcollation::text \
             FROM pg_partitioned_table WHERE partrelid = 's.x'::regclass"
        ),
        ["0|x.*|10034|0"]
    );
    rows(&mut w, "CREATE TABLE s.x1 PARTITION OF s.x FOR VALUES FROM (ROW(1, 'a')) TO (ROW(5, 'a'))");
    rows(&mut w, "CREATE TABLE s.x2 PARTITION OF s.x FOR VALUES FROM ('(5,a)') TO ('(9,a)')");
    rows(&mut w, "CREATE TABLE s.x6 PARTITION OF s.x FOR VALUES FROM (MINVALUE) TO ('(1,a)')");
    for (sql, code, words) in [
        ("CREATE TABLE s.x5 PARTITION OF s.x FOR VALUES FROM ('(3,a)') TO ('(6,a)')", "42P17", "partition \"x5\" would overlap partition \"x1\""),
        ("CREATE TABLE s.x8 PARTITION OF s.x FOR VALUES FROM ('(x,a)') TO ('(9,a)')", "22P02", "invalid input syntax for type integer: \"x\""),
        ("CREATE TABLE s.x9 PARTITION OF s.x FOR VALUES FROM (1, 'a') TO (2, 'a')", "42P16", "FROM must specify exactly one value per partitioning column"),
        ("CREATE TABLE s.x11 PARTITION OF s.x FOR VALUES FROM ('(9,b)') TO ('(9,a)')", "42P17", "empty range bound specified for partition \"x11\"\nDETAIL:  Specified lower bound ('(9,b)') is greater than or equal to upper bound ('(9,a)')."),
        ("CREATE TABLE s.z (a int, PRIMARY KEY (a)) PARTITION BY RANGE ((z))", "0A000", "unsupported PRIMARY KEY constraint with partition key definition\nDETAIL:  PRIMARY KEY constraints cannot be used when partition keys include expressions."),
        ("CREATE TABLE s.p5 (a int, b text) PARTITION BY RANGE ((row(a, b)))", "42P16", "partition key column 1 has pseudo-type record"),
        ("CREATE TABLE s.p6 (a int, b text) PARTITION BY RANGE ((p6) COLLATE \"C\")", "42804", "collations are not supported by type s.p6"),
        ("CREATE TABLE s.p9 (a int, b text) PARTITION BY LIST ((p9) text_ops)", "42804", "operator class \"text_ops\" does not accept data type s.p9"),
        ("CREATE TABLE s.p10 (a int GENERATED ALWAYS AS (1) STORED, b text) PARTITION BY RANGE ((p10))", "42P17", "cannot use generated column in partition key\nDETAIL:  Column \"a\" is a generated column."),
        ("CREATE TABLE s.p4 (a int, b text) PARTITION BY RANGE ((s.p4))", "42P01", "missing FROM-clause entry for table \"s\""),
    ] {
        assert_eq!(refused(&mut w, sql), (Some(code), words.to_string()), "{sql}");
    }
    // ATTACH reads each row's datum, its fields' NULLs among it, against the bound.
    rows(&mut w, "CREATE TABLE s.w (a int, b text) PARTITION BY RANGE ((w))");
    rows(&mut w, "CREATE TABLE s.w1 PARTITION OF s.w FOR VALUES FROM (ROW(1, 'a')) TO (ROW(5, 'a'))");
    for (table, values, bound) in [
        ("w3", "(10, 'a'), (11, NULL)", "FROM ('(10,a)') TO ('(12,a)')"),
        ("w4", "(12, 'a')", "FROM ('(12,a)') TO ('(14,a)')"),
        ("w5", "(NULL, NULL), (NULL, 'z'), (1000, NULL)", "FROM ('(14,a)') TO (MAXVALUE)"),
        ("w6", "(0, 'z')", "FROM (MINVALUE) TO ('(1,a)')"),
    ] {
        rows(&mut w, &format!("CREATE TABLE s.{table} (a int, b text)"));
        rows(&mut w, &format!("INSERT INTO s.{table} VALUES {values}"));
        rows(&mut w, &format!("ALTER TABLE s.w ATTACH PARTITION s.{table} FOR VALUES {bound}"));
    }
    rows(&mut w, "CREATE TABLE s.wd (a int, b text)");
    rows(&mut w, "INSERT INTO s.wd VALUES (7, 'q')");
    rows(&mut w, "ALTER TABLE s.w ATTACH PARTITION s.wd DEFAULT");
    assert_eq!(
        refused(&mut w, "CREATE TABLE s.w7 PARTITION OF s.w FOR VALUES FROM ('(6,a)') TO ('(8,a)')"),
        (Some("23514"), "updated partition constraint for default partition \"wd\" would be violated by some row".to_string())
    );
    rows(&mut w, "CREATE TABLE s.w8 (b text, a int)");
    rows(&mut w, "ALTER TABLE s.w ATTACH PARTITION s.w8 FOR VALUES FROM ('(8,a)') TO ('(9,a)')");
    rows(&mut w, "CREATE TABLE s.xl (a int) PARTITION BY LIST ((xl))");
    rows(&mut w, "CREATE TABLE s.xl1 PARTITION OF s.xl FOR VALUES IN ('(1)', ROW(2), NULL)");
    rows(&mut w, "CREATE TABLE s.xl3 (a int)");
    rows(&mut w, "INSERT INTO s.xl3 VALUES (3), (NULL)");
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.xl ATTACH PARTITION s.xl3 FOR VALUES IN ('(3)')"),
        (Some("23514"), "partition constraint of relation \"xl3\" is violated by some row".to_string())
    );
    rows(&mut w, "ALTER TABLE s.xl ATTACH PARTITION s.xl3 FOR VALUES IN ('(3)', '()')");
    rows(&mut w, "CREATE TABLE s.xh (a int, b int) PARTITION BY HASH ((xh))");
    rows(&mut w, "CREATE TABLE s.xh0 PARTITION OF s.xh FOR VALUES WITH (MODULUS 2, REMAINDER 0)");
    rows(&mut w, "CREATE TABLE s.xh1 (a int, b int)");
    rows(&mut w, "INSERT INTO s.xh1 VALUES (1, 2), (3, 4), (5, 6), (7, 8), (NULL, 1)");
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.xh ATTACH PARTITION s.xh1 FOR VALUES WITH (MODULUS 2, REMAINDER 1)"),
        (Some("23514"), "partition constraint of relation \"xh1\" is violated by some row".to_string())
    );
    // The bounds follow the row type through a column added and one dropped.
    rows(&mut w, "ALTER TABLE s.x ADD COLUMN c int");
    rows(&mut w, "ALTER TABLE s.x DROP COLUMN b");
    rows(&mut w, "ALTER TABLE s.x RENAME TO xx");
    let bounds = "SELECT relname, pg_get_expr(relpartbound, oid) FROM pg_class \
                  WHERE relname IN ('x1', 'xl1') ORDER BY 1";
    let want = ["x1|FOR VALUES FROM ('(1,)') TO ('(5,)')", "xl1|FOR VALUES IN ('(1)', '(2)', NULL)"];
    assert_eq!(rows(&mut w, bounds), want);
    assert_eq!(rows(&mut w, "SELECT pg_get_partkeydef('s.xx'::regclass)"), ["RANGE ((xx.*))"]);
    drop(w);
    let mut w = Snail::open_writing(&path).unwrap();
    assert_eq!(rows(&mut w, bounds), want);
}

/// A range, a list with a sub-partitioned list, a hash and an inheritance hierarchy, each holding
/// rows written straight into the tables under it (`wrong32/ddl.sql`, `rows.sql`).
const WALKED: &str = "CREATE SCHEMA s; \
     CREATE TABLE s.q (id int NOT NULL, d date NOT NULL, v text, CONSTRAINT q_v CHECK (v <> ''), \
       PRIMARY KEY (id, d)) PARTITION BY RANGE (d); \
     CREATE TABLE s.q1 PARTITION OF s.q FOR VALUES FROM ('2026-01-01') TO ('2026-02-01'); \
     CREATE TABLE s.q2 PARTITION OF s.q (v DEFAULT 'x') FOR VALUES FROM ('2026-02-01') TO (MAXVALUE); \
     CREATE TABLE s.qd PARTITION OF s.q DEFAULT; \
     CREATE TABLE s.l (a text, b int) PARTITION BY LIST (a); \
     CREATE TABLE s.l1 PARTITION OF s.l FOR VALUES IN ('a', 'b', NULL); \
     CREATE TABLE s.l2 PARTITION OF s.l FOR VALUES IN ('c') PARTITION BY RANGE (b); \
     CREATE TABLE s.l21 PARTITION OF s.l2 FOR VALUES FROM (MINVALUE) TO (10); \
     CREATE TABLE s.l22 PARTITION OF s.l2 FOR VALUES FROM (10) TO (MAXVALUE); \
     CREATE TABLE s.h (k int, t text) PARTITION BY HASH (k); \
     CREATE TABLE s.h0 PARTITION OF s.h FOR VALUES WITH (MODULUS 3, REMAINDER 0); \
     CREATE TABLE s.h1 PARTITION OF s.h FOR VALUES WITH (MODULUS 3, REMAINDER 1); \
     CREATE TABLE s.h2 PARTITION OF s.h FOR VALUES WITH (MODULUS 3, REMAINDER 2); \
     CREATE TABLE s.p (id int NOT NULL, n text DEFAULT 'p'); \
     CREATE TABLE s.c (z int) INHERITS (s.p); \
     CREATE TABLE s.g (w int) INHERITS (s.c);";

/// `WALKED`'s rows, each written into the table that holds it.
const WALKED_ROWS: [&str; 10] = [
    "INSERT INTO s.q1 VALUES (1, '2026-01-05', 'a'), (2, '2026-01-20', 'b')",
    "INSERT INTO s.q2 VALUES (3, '2026-02-03', 'c'), (4, '2027-05-01', 'd')",
    "INSERT INTO s.qd VALUES (5, '2025-12-31', 'e')",
    "INSERT INTO s.l1 VALUES ('a', 1), ('b', 2), (NULL, 3)",
    "INSERT INTO s.l21 VALUES ('c', 4)",
    "INSERT INTO s.l22 VALUES ('c', 40)",
    "INSERT INTO s.h0 VALUES (2, 'x'), (4, 'w')",
    "INSERT INTO s.h1 VALUES (3, 'y')",
    "INSERT INTO s.h2 VALUES (1, 'z')",
    "INSERT INTO s.p VALUES (1, 'p1'); INSERT INTO s.c VALUES (2, 'c2', 20); \
     INSERT INTO s.g VALUES (3, 'g3', 30, 300)",
];

/// A session on `WALKED` holding its rows, its search path `s`.
#[cfg(feature = "standalone")]
fn walked(name: &str) -> Snail {
    let mut w = Snail::open_writing(&written(name, WALKED)).unwrap();
    for sql in WALKED_ROWS {
        for s in sql.split("; ") {
            rows(&mut w, s);
        }
    }
    rows(&mut w, "SET search_path = s, public");
    w
}

/// One answer as `ask.sh` prints it: its rows `;` apart.
#[cfg(feature = "standalone")]
fn answered(w: &mut Snail, sql: &str) -> String {
    rows(w, sql).join(";")
}

// A question over a parent read without ONLY reads every table under it, at any depth, `tableoid`
// naming the table each row lies in, as 18.6 answers (`wrong32/r1.probe`).
#[cfg(feature = "standalone")]
#[test]
fn a_question_over_a_parent_reads_every_table_under_it_as_postgresql_does() {
    let mut w = walked("subtree");
    for (sql, pg) in [
        ("SELECT tableoid::regclass, * FROM q ORDER BY id", "q1|1|2026-01-05|a;q1|2|2026-01-20|b;q2|3|2026-02-03|c;q2|4|2027-05-01|d;qd|5|2025-12-31|e"),
        ("SELECT * FROM q ORDER BY id", "1|2026-01-05|a;2|2026-01-20|b;3|2026-02-03|c;4|2027-05-01|d;5|2025-12-31|e"),
        ("SELECT * FROM ONLY q", ""),
        ("SELECT tableoid::regclass, a, b FROM l ORDER BY b", "l1|a|1;l1|b|2;l1||3;l21|c|4;l22|c|40"),
        ("SELECT tableoid::regclass, * FROM l2 ORDER BY b", "l21|c|4;l22|c|40"),
        ("SELECT tableoid::regclass, * FROM h ORDER BY k", "h2|1|z;h0|2|x;h1|3|y;h0|4|w"),
        ("SELECT tableoid::regclass, * FROM p ORDER BY id", "p|1|p1;c|2|c2;g|3|g3"),
        ("SELECT * FROM ONLY p", "1|p1"),
        ("SELECT tableoid::regclass, * FROM c ORDER BY id", "c|2|c2|20;g|3|g3|30"),
        ("SELECT tableoid::regclass, * FROM p* ORDER BY id", "p|1|p1;c|2|c2;g|3|g3"),
        ("SELECT x.id, x.tableoid::regclass FROM p AS x WHERE x.id > 1 ORDER BY 1", "2|c;3|g"),
        ("SELECT count(*), sum(id) FROM q", "5|15"),
        ("SELECT d, count(*) FROM q GROUP BY d ORDER BY d", "2025-12-31|1;2026-01-05|1;2026-01-20|1;2026-02-03|1;2027-05-01|1"),
        ("SELECT q.id, p.n FROM q JOIN p ON p.id = q.id ORDER BY 1", "1|p1;2|c2;3|g3"),
        ("SELECT id FROM q WHERE d >= '2026-02-01' ORDER BY id", "3;4"),
        ("SELECT a, b FROM l WHERE a IS NULL", "|3"),
        ("SELECT p FROM p ORDER BY id", "(1,p1);(2,c2);(3,g3)"),
        ("SELECT id FROM q UNION ALL SELECT id FROM p ORDER BY 1", "1;1;2;2;3;3;4;5"),
        ("SELECT (SELECT count(*) FROM q), (SELECT max(id) FROM p)", "5|3"),
        ("SELECT id FROM q WHERE id IN (SELECT id FROM p) ORDER BY 1", "1;2;3"),
        ("SELECT * FROM s.q WHERE id = 3", "3|2026-02-03|c"),
        ("SELECT q.* FROM q ORDER BY 1", "1|2026-01-05|a;2|2026-01-20|b;3|2026-02-03|c;4|2027-05-01|d;5|2025-12-31|e"),
        ("SELECT * FROM q AS t(a, b) ORDER BY a", "1|2026-01-05|a;2|2026-01-20|b;3|2026-02-03|c;4|2027-05-01|d;5|2025-12-31|e"),
        ("WITH w AS (SELECT * FROM q) SELECT count(*) FROM w", "5"),
    ] {
        assert_eq!(answered(&mut w, sql), pg, "{sql}");
    }
    // A view, a quoted function body and a BEGIN ATOMIC one read the same tables.
    rows(&mut w, "CREATE VIEW vq AS SELECT id, d FROM q");
    assert_eq!(
        answered(&mut w, "SELECT * FROM vq ORDER BY id"),
        "1|2026-01-05;2|2026-01-20;3|2026-02-03;4|2027-05-01;5|2025-12-31"
    );
    rows(&mut w, "CREATE FUNCTION fq() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM q'");
    assert_eq!(answered(&mut w, "SELECT fq()"), "5");
    rows(&mut w, "CREATE FUNCTION fp() RETURNS bigint BEGIN ATOMIC SELECT count(*) FROM p; END");
    assert_eq!(answered(&mut w, "SELECT fp()"), "3");
}

// A row written into a partitioned table goes to the partition its key lies in, at any depth, by
// range, list, hash and default; one no partition takes, or one written into a partition outside
// its bound, refused in 18.6's words and code (`wrong32/r2.probe`).
#[cfg(feature = "standalone")]
#[test]
fn a_row_written_into_a_partitioned_table_goes_where_postgresql_routes_it() {
    let mut w = walked("routed");
    rows(&mut w, "INSERT INTO q VALUES (6, '2026-01-09', 'f'), (7, '2026-03-01', 'g'), (8, '2020-01-01', 'h')");
    assert_eq!(
        answered(&mut w, "SELECT tableoid::regclass, * FROM q ORDER BY id"),
        "q1|1|2026-01-05|a;q1|2|2026-01-20|b;q2|3|2026-02-03|c;q2|4|2027-05-01|d;qd|5|2025-12-31|e;\
         q1|6|2026-01-09|f;q2|7|2026-03-01|g;qd|8|2020-01-01|h"
    );
    rows(&mut w, "INSERT INTO q (id, d) VALUES (9, '2026-02-09')");
    assert_eq!(answered(&mut w, "SELECT tableoid::regclass, * FROM q WHERE id = 9"), "q2|9|2026-02-09|");
    rows(&mut w, "INSERT INTO l VALUES ('c', 5), ('c', 50), (NULL, 6), ('a', 7)");
    assert_eq!(
        answered(&mut w, "SELECT tableoid::regclass, * FROM l ORDER BY b"),
        "l1|a|1;l1|b|2;l1||3;l21|c|4;l21|c|5;l1||6;l1|a|7;l22|c|40;l22|c|50"
    );
    rows(&mut w, "INSERT INTO h VALUES (5, 'five'), (6, 'six'), (7, 'seven'), (NULL, 'null')");
    assert_eq!(
        answered(&mut w, "SELECT tableoid::regclass, * FROM h ORDER BY k"),
        "h2|1|z;h0|2|x;h1|3|y;h0|4|w;h2|5|five;h0|6|six;h1|7|seven;h0||null"
    );
    rows(&mut w, "INSERT INTO q SELECT id + 100, d, v FROM q WHERE id < 3");
    assert_eq!(
        answered(&mut w, "SELECT tableoid::regclass, id FROM q WHERE id > 100 ORDER BY id"),
        "q1|101;q1|102"
    );
    rows(&mut w, "INSERT INTO p VALUES (10, 'p10')");
    assert_eq!(
        answered(&mut w, "SELECT tableoid::regclass, * FROM p ORDER BY id"),
        "p|1|p1;c|2|c2;g|3|g3;p|10|p10"
    );
    // COPY routes its rows as INSERT does.
    w.execute_copy("COPY q FROM STDIN", b"30\t2026-01-30\tz\n31\t2027-01-01\ty\n32\t2024-02-02\tx\n")
        .unwrap();
    assert_eq!(
        answered(&mut w, "SELECT tableoid::regclass, * FROM q WHERE id >= 30 AND id < 100 ORDER BY id"),
        "q1|30|2026-01-30|z;q2|31|2027-01-01|y;qd|32|2024-02-02|x"
    );
    w.execute_copy("COPY l FROM STDIN", b"c\t3\nc\t33\n").unwrap();
    assert_eq!(
        answered(&mut w, "SELECT tableoid::regclass, * FROM l WHERE b IN (3, 33) ORDER BY b, a"),
        "l21|c|3;l1||3;l22|c|33"
    );
    for (sql, code, words) in [
        ("INSERT INTO l VALUES ('z', 1)", "23514", "no partition of relation \"l\" found for row\nDETAIL:  Partition key of the failing row contains (a) = (z)."),
        ("INSERT INTO l VALUES ('c', NULL)", "23514", "no partition of relation \"l2\" found for row\nDETAIL:  Partition key of the failing row contains (b) = (null)."),
        ("INSERT INTO q VALUES (1, '2026-01-05', 'dup')", "23505", "duplicate key value violates unique constraint \"q1_pkey\"\nDETAIL:  Key (id, d)=(1, 2026-01-05) already exists."),
        ("INSERT INTO q VALUES (10, '2026-01-10', '')", "23514", "new row for relation \"q1\" violates check constraint \"q_v\"\nDETAIL:  Failing row contains (10, 2026-01-10, )."),
        ("INSERT INTO q VALUES (NULL, '2026-01-10', 'n')", "23502", "null value in column \"id\" of relation \"q1\" violates not-null constraint\nDETAIL:  Failing row contains (null, 2026-01-10, n)."),
        ("INSERT INTO q VALUES (11, NULL, 'n')", "23502", "null value in column \"d\" of relation \"qd\" violates not-null constraint\nDETAIL:  Failing row contains (11, null, n)."),
        ("INSERT INTO q VALUES (12, '2026-01-12', 'a'), (12, '2026-01-12', 'b')", "23505", "duplicate key value violates unique constraint \"q1_pkey\"\nDETAIL:  Key (id, d)=(12, 2026-01-12) already exists."),
        ("INSERT INTO q1 VALUES (13, '2026-03-01', 'x')", "23514", "new row for relation \"q1\" violates partition constraint\nDETAIL:  Failing row contains (13, 2026-03-01, x)."),
        ("INSERT INTO l21 VALUES ('a', 4)", "23514", "new row for relation \"l21\" violates partition constraint\nDETAIL:  Failing row contains (a, 4)."),
        ("INSERT INTO l21 VALUES ('c', 40)", "23514", "new row for relation \"l21\" violates partition constraint\nDETAIL:  Failing row contains (c, 40)."),
        ("INSERT INTO qd VALUES (14, '2026-01-14', 'x')", "23514", "new row for relation \"qd\" violates partition constraint\nDETAIL:  Failing row contains (14, 2026-01-14, x)."),
        ("INSERT INTO h0 VALUES (1, 'x')", "23514", "new row for relation \"h0\" violates partition constraint\nDETAIL:  Failing row contains (1, x)."),
    ] {
        assert_eq!(refused(&mut w, sql), (Some(code), words.to_string()), "{sql}");
    }
}

// An UPDATE or a DELETE through a parent writes every table under it; a row whose key leaves its
// partition is moved to the one it lies in, and refused where 18.6 refuses it; each block on the
// rows as `WALKED_ROWS` leaves them, as `ask.sh` asks it (`wrong32/r3.probe`).
#[cfg(feature = "standalone")]
#[test]
fn an_update_or_a_delete_through_a_parent_moves_its_rows_as_postgresql_does() {
    let mut w = walked("moved");
    let blocks: [&[(&str, &str)]; 13] = [
        &[
            ("UPDATE q SET v = v || '!' WHERE id <= 3", ""),
            ("SELECT tableoid::regclass, * FROM q ORDER BY id", "q1|1|2026-01-05|a!;q1|2|2026-01-20|b!;q2|3|2026-02-03|c!;q2|4|2027-05-01|d;qd|5|2025-12-31|e"),
        ],
        &[
            ("UPDATE q SET d = '2026-02-15' WHERE id = 1", ""),
            ("SELECT tableoid::regclass, * FROM q ORDER BY id", "q2|1|2026-02-15|a;q1|2|2026-01-20|b;q2|3|2026-02-03|c;q2|4|2027-05-01|d;qd|5|2025-12-31|e"),
        ],
        &[
            ("UPDATE q SET d = d + 400 RETURNING tableoid::regclass, id, d", "q2|1|2027-02-09;q2|2|2027-02-24;q2|3|2027-03-10;q2|4|2028-06-04;q2|5|2027-02-04"),
            ("SELECT tableoid::regclass, * FROM q ORDER BY id", "q2|1|2027-02-09|a;q2|2|2027-02-24|b;q2|3|2027-03-10|c;q2|4|2028-06-04|d;q2|5|2027-02-04|e"),
        ],
        &[("UPDATE ONLY q SET v = 'z'", "")],
        &[
            ("DELETE FROM q WHERE v IN ('b', 'd') RETURNING tableoid::regclass, id", "q1|2;q2|4"),
            ("SELECT tableoid::regclass, * FROM q ORDER BY id", "q1|1|2026-01-05|a;q2|3|2026-02-03|c;qd|5|2025-12-31|e"),
        ],
        &[("DELETE FROM ONLY q", "")],
        &[
            ("UPDATE l SET a = 'c' WHERE b = 1 RETURNING tableoid::regclass, *", "l21|c|1"),
            ("SELECT tableoid::regclass, * FROM l ORDER BY b", "l21|c|1;l1|b|2;l1||3;l21|c|4;l22|c|40"),
        ],
        &[("UPDATE l SET b = 20 WHERE b = 4 RETURNING tableoid::regclass, *", "l22|c|20")],
        &[
            ("UPDATE h SET k = k + 1 RETURNING tableoid::regclass, *", "h1|3|x;h2|5|w;h0|4|y;h0|2|z"),
            ("SELECT tableoid::regclass, * FROM h ORDER BY k", "h0|2|z;h1|3|x;h0|4|y;h2|5|w"),
        ],
        &[
            ("UPDATE p SET n = n || '?' RETURNING tableoid::regclass, *", "p|1|p1?;c|2|c2?;g|3|g3?"),
            ("SELECT tableoid::regclass, * FROM p ORDER BY id", "p|1|p1?;c|2|c2?;g|3|g3?"),
        ],
        &[
            ("DELETE FROM c WHERE id = 3 RETURNING tableoid::regclass, *", "g|3|g3|30"),
            ("SELECT tableoid::regclass, * FROM p ORDER BY id", "p|1|p1;c|2|c2"),
        ],
        &[
            ("UPDATE p * SET id = id * 10", ""),
            ("SELECT tableoid::regclass, * FROM p ORDER BY id", "p|10|p1;c|20|c2;g|30|g3"),
        ],
        &[
            ("UPDATE q AS x SET v = x.v || 'a' WHERE x.id = 2 RETURNING x.id, x.v", "2|ba"),
            ("UPDATE q SET d = '2026-01-02' WHERE id IN (3, 4) RETURNING tableoid::regclass, id, d", "q1|3|2026-01-02;q1|4|2026-01-02"),
        ],
    ];
    for block in blocks {
        rows(&mut w, "BEGIN");
        for (sql, pg) in block {
            assert_eq!(answered(&mut w, sql), *pg, "{sql}");
        }
        rows(&mut w, "ROLLBACK");
    }
    for (sql, code, words) in [
        ("UPDATE q SET d = NULL WHERE id = 1", "23502", "null value in column \"d\" of relation \"qd\" violates not-null constraint\nDETAIL:  Failing row contains (1, null, a)."),
        ("UPDATE q SET v = '' WHERE id = 5", "23514", "new row for relation \"qd\" violates check constraint \"q_v\"\nDETAIL:  Failing row contains (5, 2025-12-31, )."),
        ("UPDATE q SET id = 2, d = '2026-01-20' WHERE id = 1", "23505", "duplicate key value violates unique constraint \"q1_pkey\"\nDETAIL:  Key (id, d)=(2, 2026-01-20) already exists."),
        ("UPDATE q1 SET d = '2026-03-01' WHERE id = 1", "23514", "new row for relation \"q1\" violates partition constraint\nDETAIL:  Failing row contains (1, 2026-03-01, a)."),
        ("UPDATE l SET a = 'z' WHERE b = 1", "23514", "no partition of relation \"l\" found for row\nDETAIL:  Partition key of the failing row contains (a) = (z)."),
    ] {
        assert_eq!(refused(&mut w, sql), (Some(code), words.to_string()), "{sql}");
    }
    // Nothing a refusal began is left.
    assert_eq!(
        answered(&mut w, "SELECT tableoid::regclass, * FROM q ORDER BY id"),
        "q1|1|2026-01-05|a;q1|2|2026-01-20|b;q2|3|2026-02-03|c;q2|4|2027-05-01|d;qd|5|2025-12-31|e"
    );
}

// INSERT … ON CONFLICT into a partitioned table finds the row held in the partition the proposed one
// is routed to, its RETURNING naming that partition, and refuses a DO UPDATE that would move the row,
// as 18.6 does; each statement on `WALKED_ROWS`' rows (`wrong32/r4.probe`).
#[cfg(feature = "standalone")]
#[test]
fn an_insert_on_conflict_into_a_partitioned_table_is_taken_as_postgresql_takes_it() {
    let mut w = walked("upserted");
    for (sql, pg) in [
        ("INSERT INTO q VALUES (1, '2026-01-05', 'x') ON CONFLICT DO NOTHING RETURNING tableoid::regclass, *", ""),
        ("SELECT tableoid::regclass, * FROM q WHERE id = 1", "q1|1|2026-01-05|a"),
        ("INSERT INTO q VALUES (1, '2026-01-05', 'x') ON CONFLICT (id, d) DO UPDATE SET v = excluded.v || q.v RETURNING tableoid::regclass, *", "q1|1|2026-01-05|xa"),
        ("INSERT INTO q VALUES (1, '2026-01-05', 'x'), (20, '2026-02-20', 'y') ON CONFLICT ON CONSTRAINT q_pkey DO UPDATE SET v = 'w' RETURNING tableoid::regclass, *", "q1|1|2026-01-05|w;q2|20|2026-02-20|y"),
        ("INSERT INTO h VALUES (8, 'e') RETURNING tableoid::regclass, *", "h0|8|e"),
        ("INSERT INTO l VALUES ('c', 7) RETURNING tableoid::regclass, *, b * 2 AS twice", "l21|c|7|14"),
        ("INSERT INTO q AS t VALUES (2, '2026-01-20', 'n') ON CONFLICT (id, d) DO UPDATE SET v = t.v || excluded.v WHERE t.v = 'b' RETURNING t.id, t.v", "2|bn"),
        ("INSERT INTO q VALUES (2, '2026-01-20', 'n') ON CONFLICT (id, d) DO UPDATE SET v = 'z' WHERE q.v = 'zz' RETURNING *", ""),
        ("INSERT INTO p VALUES (2, 'x') ON CONFLICT DO NOTHING RETURNING tableoid::regclass, *", "p|2|x"),
    ] {
        rows(&mut w, "BEGIN");
        assert_eq!(answered(&mut w, sql), pg, "{sql}");
        rows(&mut w, "ROLLBACK");
    }
    for (sql, code, words) in [
        ("INSERT INTO q VALUES (1, '2026-01-05', 'x') ON CONFLICT (id, d) DO UPDATE SET d = '2026-02-20' RETURNING tableoid::regclass, *", "0A000", "invalid ON UPDATE specification\nDETAIL:  The result tuple would appear in a different partition than the original tuple."),
        ("INSERT INTO q VALUES (3, '2026-02-03', 'n'), (3, '2026-02-03', 'm') ON CONFLICT (id, d) DO UPDATE SET v = excluded.v", "21000", "ON CONFLICT DO UPDATE command cannot affect row a second time"),
        ("INSERT INTO q VALUES (21, '2026-01-21', 'k'), (5, '2025-12-31', 'k') RETURNING tableoid::regclass, id, v", "23505", "duplicate key value violates unique constraint \"qd_pkey\"\nDETAIL:  Key (id, d)=(5, 2025-12-31) already exists."),
    ] {
        let (code_got, words_got) = refused(&mut w, sql);
        assert_eq!((code_got, words_got.split("\nHINT").next().unwrap_or_default()), (Some(code), words), "{sql}");
    }
    assert_eq!(
        answered(&mut w, "SELECT tableoid::regclass, * FROM q ORDER BY id"),
        "q1|1|2026-01-05|a;q1|2|2026-01-20|b;q2|3|2026-02-03|c;q2|4|2027-05-01|d;qd|5|2025-12-31|e"
    );
}

// A view reading a sequence reads where it stands, by the view's name for it, renamed or not, and
// through a view over that view, as 18.6 does (W157, `wrong32/r6.probe`).
#[cfg(feature = "standalone")]
#[test]
fn a_view_reading_a_sequence_reads_where_it_stands() {
    let mut w = walked("sequence-view");
    for (sql, pg) in [
        ("CREATE SEQUENCE sk5 CACHE 10", ""),
        ("CREATE VIEW vk AS SELECT last_value, is_called FROM sk5", ""),
        ("SELECT * FROM vk", "1|f"),
        ("SELECT nextval('sk5')", "1"),
        ("SELECT * FROM vk", "10|t"),
        ("SELECT last_value + 1 AS n FROM vk", "11"),
        ("CREATE SEQUENCE sk6 START 7", ""),
        ("CREATE VIEW vk6 AS SELECT k.last_value, q.id FROM sk6 AS k JOIN q ON q.id = k.last_value - 4", ""),
        ("SELECT * FROM vk6", "7|3"),
        ("ALTER SEQUENCE sk6 RENAME TO sk7", ""),
        ("SELECT * FROM vk6", "7|3"),
        ("CREATE VIEW vv AS SELECT * FROM vk6", ""),
        ("SELECT * FROM vv", "7|3"),
    ] {
        assert_eq!(answered(&mut w, sql), pg, "{sql}");
    }
}

// A question's condition on a partitioned table's key leaves unread the partitions it shuts, as
// 18.6's pruning leaves them: each answer 18.6's, and its pages those of a question reading only
// the partitions 18.6's plan scans (`wrong32/r5.probe`, its EXPLAIN in the ledger).
#[cfg(feature = "standalone")]
#[test]
fn the_partitions_a_condition_shuts_are_left_unread_as_postgresql_leaves_them() {
    let path = written("pruned", WALKED);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "INSERT INTO s.q SELECT g, DATE '2025-01-01' + g % 900, 'v' || g FROM generate_series(1, 30000) g");
    rows(&mut w, "INSERT INTO s.h SELECT g, 't' || g FROM generate_series(1, 30000) g");
    rows(
        &mut w,
        "INSERT INTO s.l SELECT CASE g % 3 WHEN 0 THEN 'a' WHEN 1 THEN 'c' ELSE NULL END, g % 50 \
         FROM generate_series(1, 30000) g",
    );
    drop(w);
    // Each read by a snail opened afresh, so none finds pages another left read.
    let read = |sql: &str| {
        let mut w = Snail::open(&path).unwrap();
        let (b, round) = w.ask(sql, None).unwrap_or_else(|e| panic!("{sql}: {e}"));
        (joined(&w, &b).join(";"), round.column_pages_read)
    };
    for (sql, pg, scanned) in [
        ("SELECT count(*), sum(id) FROM s.q WHERE d = '2026-01-05'", "33|487377", &["q1"][..]),
        ("SELECT count(*), sum(id) FROM s.q WHERE d >= '2026-02-01'", "16632|250270020", &["q2"]),
        ("SELECT count(*), sum(id) FROM s.q WHERE d < '2026-01-01'", "12345|184625040", &["qd"]),
        ("SELECT count(*), sum(id) FROM s.q WHERE d BETWEEN '2026-01-02' AND '2026-01-30'", "957|14144460", &["q1"]),
        ("SELECT count(*), sum(id) FROM s.q WHERE d > '2026-01-10'", "17325|260516025", &["q1", "q2"]),
        ("SELECT count(*), sum(id) FROM s.q WHERE d IN ('2026-01-05', '2026-03-01')", "66|976569", &["q1", "q2"]),
        ("SELECT count(*), sum(id) FROM s.q WHERE d <= '2026-01-31'", "13368|199744980", &["q1", "qd"]),
        ("SELECT count(*), max(t) FROM s.h WHERE k = 3", "1|t3", &["h1"]),
        ("SELECT count(*), max(t) FROM s.h WHERE k IN (1, 3)", "2|t3", &["h1", "h2"]),
        ("SELECT count(*), sum(b) FROM s.l WHERE a = 'c' AND b < 10", "2000|9000", &["l21"]),
        ("SELECT count(*), sum(b) FROM s.l WHERE a IS NULL", "10000|245000", &["l1"]),
        ("SELECT count(*), sum(b) FROM s.l WHERE b = 40", "600|24000", &["l1", "l22"]),
    ] {
        let (answer, pages) = read(sql);
        assert_eq!(answer, pg, "{sql}");
        let (table, columns) = match sql.split("FROM s.").nth(1).and_then(|r| r.chars().next()) {
            Some('q') => ("q", "id, d, v"),
            Some('h') => ("h", "k, t"),
            _ => ("l", "a, b"),
        };
        let arms: Vec<String> =
            scanned.iter().map(|p| format!("SELECT {columns} FROM ONLY s.{p}")).collect();
        let from = match scanned {
            [one] => format!("ONLY s.{one}"),
            _ => format!("({})", arms.join(" UNION ALL ")),
        };
        let alone = sql.replace(&format!("FROM s.{table} "), &format!("FROM {from} AS {table} "));
        assert_eq!(read(&alone), (answer, pages), "{sql}");
    }
}

// A condition of the query around a derived table, a SELECT of one table or a UNION ALL of them,
// reaches each of its SELECTs as one of its own, and a column nothing around it reads is not read,
// as 18.6's plan scans each arm under the condition for the columns it outputs (C73,
// `k5/c73/probe.sql`, its EXPLAIN in `ledgers/costs.md`): each answer 18.6's, and its pages those of
// that plan written by hand.
#[cfg(feature = "standalone")]
#[test]
fn a_condition_over_a_derived_union_all_reaches_each_arm_as_its_own() {
    let path = written("pushed", WALKED);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "INSERT INTO s.q SELECT g, DATE '2025-01-01' + g % 900, 'v' || g FROM generate_series(1, 30000) g");
    rows(&mut w, "INSERT INTO s.h SELECT g, 't' || g FROM generate_series(1, 30000) g");
    drop(w);
    // Each read by a snail opened afresh, so none finds pages another left read.
    let read = |sql: &str| {
        let mut w = Snail::open(&path).unwrap();
        let (b, round) = w.ask(sql, None).unwrap_or_else(|e| panic!("{sql}: {e}"));
        (joined(&w, &b).join(";"), round.column_pages_read)
    };
    let both = "(SELECT id, d, v FROM ONLY s.q1 UNION ALL SELECT id, d, v FROM ONLY s.q2)";
    let arms = |c: &str| {
        format!("(SELECT id FROM ONLY s.q1 WHERE {c} UNION ALL SELECT id FROM ONLY s.q2 WHERE {c}) AS q")
    };
    let later = "d > '2026-01-10'";
    let days = "d IN ('2026-01-05', '2026-03-01')";
    for (sql, pg, hand) in [
        (
            format!("SELECT count(*), sum(id) FROM {both} AS q WHERE {later}"),
            "17325|260516025",
            format!("SELECT count(*), sum(id) FROM {}", arms(later)),
        ),
        (
            "SELECT count(*), sum(x.i) FROM (SELECT id AS a, d AS b FROM ONLY s.q1 UNION ALL \
             SELECT id, d FROM ONLY s.q2) AS x(i, e) WHERE e > '2026-01-10'"
                .to_string(),
            "17325|260516025",
            format!("SELECT count(*), sum(id) FROM {}", arms(later)),
        ),
        (
            format!("SELECT count(*), sum(id) FROM {both} AS q WHERE {days}"),
            "66|976569",
            format!("SELECT count(*), sum(id) FROM {}", arms(days)),
        ),
        (
            format!("SELECT count(*), sum(id) FROM (SELECT id, d, v FROM ONLY s.q2) AS q WHERE {later}"),
            "16632|250270020",
            format!("SELECT count(*), sum(id) FROM (SELECT id FROM ONLY s.q2 WHERE {later}) AS q"),
        ),
        (
            "SELECT count(*), max(t) FROM (SELECT k, t FROM ONLY s.h1) AS h WHERE k = 3".to_string(),
            "1|t3",
            "SELECT count(*), max(t) FROM (SELECT t FROM ONLY s.h1 WHERE k = 3) AS h".to_string(),
        ),
    ] {
        let (answer, pages) = read(&sql);
        assert_eq!(answer, pg, "{sql}");
        assert_eq!(read(&hand), (answer, pages), "{sql}");
    }
    // A column read around it, a whole row of it, a condition read with it, a star.
    for (sql, pg) in [
        (
            format!("SELECT count(*), max(q.v) FROM {both} AS q WHERE q.{later} AND q.id % 7 = 0"),
            "2475|v9898",
        ),
        (
            format!("SELECT count(*), sum(id) FROM {both} AS q WHERE {later} AND v LIKE 'v1%'"),
            "6300|87645600",
        ),
        (format!("SELECT count(q) FROM {both} AS q WHERE {later}"), "17325"),
        (
            format!("SELECT q.id, q.v FROM {both} AS q WHERE d = '2026-03-01' ORDER BY q.id LIMIT 2"),
            "424|v424;1324|v1324",
        ),
        (
            format!("SELECT * FROM {both} AS q WHERE d = '2026-03-01' ORDER BY id LIMIT 2"),
            "424|2026-03-01|v424;1324|2026-03-01|v1324",
        ),
    ] {
        assert_eq!(read(&sql).0, pg, "{sql}");
    }
}

// A condition over a derived UNION ALL whose arms cast a column to one type reaches each arm through
// its cast, and a column nothing around it reads is not read, as 18.6's plan filters each arm on
// `(t1.id)::bigint < 100` though the arms' tables type `a` otherwise (`k7/u/probe4.sql`); uncast, a
// column the arms' tables type otherwise is filtered above them, as 18.6 filters above its Append
// (`k7/u/probe.sql`). Each answer 18.6's (`probe3.sql`, `probe4.sql`), and where the condition
// reaches the arms its pages those of the arms written by hand.
#[cfg(feature = "standalone")]
#[test]
fn a_condition_over_a_derived_union_all_reaches_each_arm_through_its_cast() {
    let path = written(
        "cast",
        "CREATE SCHEMA s; CREATE TABLE s.t1 (id int PRIMARY KEY, a int, v text); \
         CREATE TABLE s.t2 (id int PRIMARY KEY, a bigint, v text);",
    );
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "INSERT INTO s.t1 SELECT g, g % 100, 'v' || g FROM generate_series(1, 30000) g");
    rows(&mut w, "INSERT INTO s.t2 SELECT g, g % 1000, 'w' || g FROM generate_series(1, 30000) g");
    drop(w);
    let read = |sql: &str| {
        let mut w = Snail::open(&path).unwrap();
        let (b, round) = w.ask(sql, None).unwrap_or_else(|e| panic!("{sql}: {e}"));
        (joined(&w, &b).join(";"), round.column_pages_read)
    };
    let both = "(SELECT id::bigint AS id, a, v FROM s.t1 UNION ALL SELECT id::bigint, a, v FROM s.t2)";
    let arms = |c: &str| {
        format!(
            "SELECT count(*), sum(id) FROM (SELECT id::bigint AS id FROM s.t1 WHERE {c} \
             UNION ALL SELECT id::bigint FROM s.t2 WHERE {c}) AS x"
        )
    };
    for (sql, pg, hand) in [
        (
            format!("SELECT count(*), sum(id) FROM {both} AS x WHERE x.id < 100"),
            "198|9900",
            arms("id::bigint < 100"),
        ),
        (
            format!(
                "SELECT count(*), sum(x.id) FROM (SELECT CAST(id AS bigint), a, v FROM s.t1 \
                 UNION ALL SELECT id::bigint, a, v FROM s.t2) AS x WHERE x.id < 100"
            ),
            "198|9900",
            arms("id::bigint < 100"),
        ),
    ] {
        let (answer, pages) = read(&sql);
        assert_eq!(answer, pg, "{sql}");
        assert_eq!(read(&hand), (answer, pages), "{sql}");
    }
    // A condition on the cast column beside one the arms' tables type otherwise, which stays above
    // them; and conditions on a column each arm casts.
    for (sql, pg) in [
        (format!("SELECT count(*), sum(id) FROM {both} AS x WHERE x.id BETWEEN 2000 AND 2099 AND x.a > 50"), "98|203350"),
        (
            "SELECT count(*), sum(id) FROM (SELECT id, a::bigint AS a, v FROM s.t1 UNION ALL \
             SELECT id, a, v FROM s.t2) AS x WHERE x.a > 950"
                .to_string(),
            "1470|22748250",
        ),
        (
            "SELECT count(*), sum(id) FROM (SELECT id, a, v FROM s.t1 UNION ALL \
             SELECT id, a::int, v FROM s.t2) AS x WHERE x.a > 95"
                .to_string(),
            "28320|426145200",
        ),
        (
            "SELECT count(*), sum(id) FROM (SELECT id, a::text AS a, v FROM s.t1 UNION ALL \
             SELECT id, a::text, v FROM s.t2) AS x WHERE x.a = '7'"
                .to_string(),
            "330|4922310",
        ),
        (
            "SELECT count(*), sum(id) FROM (SELECT id, a, v FROM s.t1 UNION ALL \
             SELECT id, a, v FROM s.t2) AS x WHERE x.a > 950"
                .to_string(),
            "1470|22748250",
        ),
    ] {
        assert_eq!(read(&sql).0, pg, "{sql}");
    }
}

// C170: an arm casting a column its table types otherwise, the column left unmade where nothing
// around reads it, read as the column it leaves unmade, so the columns nothing reads are emptied.
#[cfg(feature = "standalone")]
#[test]
fn an_arm_casting_a_column_its_table_types_otherwise_reads_only_what_is_read_around_it() {
    let path = written(
        "cast-read",
        "CREATE SCHEMA s; CREATE TABLE s.t1 (id int PRIMARY KEY, a int, v text); \
         CREATE TABLE s.t2 (id int PRIMARY KEY, a bigint, v text);",
    );
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "INSERT INTO s.t1 SELECT g, g % 100, 'v' || g FROM generate_series(1, 30000) g");
    rows(&mut w, "INSERT INTO s.t2 SELECT g, g % 1000, 'w' || g FROM generate_series(1, 30000) g");
    drop(w);
    let read = |sql: &str| {
        let mut w = Snail::open(&path).unwrap();
        let (b, round) = w.ask(sql, None).unwrap_or_else(|e| panic!("{sql}: {e}"));
        (joined(&w, &b).join(";"), round.column_pages_read)
    };
    let arms = |one: &str, two: &str| {
        format!(
            "SELECT count(*), sum(id) FROM (SELECT id FROM s.t1{one} \
             UNION ALL SELECT id FROM s.t2{two}) AS x"
        )
    };
    // Each answer 18.6's (`k8/c170.probe`); `v`, read by nothing around, read in neither arm, as the
    // arms written by hand read it.
    for (sql, pg, hand) in [
        (
            "SELECT count(*), sum(id) FROM (SELECT id, a::bigint AS a, v FROM s.t1 UNION ALL \
             SELECT id, a, v FROM s.t2) AS x",
            "60000|900030000",
            arms("", ""),
        ),
        (
            "SELECT count(*), sum(id) FROM (SELECT id, a::bigint AS a, v FROM s.t1 UNION ALL \
             SELECT id, a, v FROM s.t2) AS x WHERE x.a > 950",
            "1470|22748250",
            arms(" WHERE a::bigint > 950", " WHERE a > 950"),
        ),
        (
            "SELECT count(*), sum(id) FROM (SELECT id, a, v FROM s.t1 UNION ALL \
             SELECT id, a::int, v FROM s.t2) AS x WHERE x.a > 95",
            "28320|426145200",
            arms(" WHERE a > 95", " WHERE a::int > 95"),
        ),
        (
            "SELECT count(*), sum(id) FROM (SELECT id, CAST(a AS bigint), v FROM s.t1 UNION ALL \
             SELECT id, a, v FROM s.t2) AS x WHERE x.a BETWEEN 90 AND 99",
            "3300|49511850",
            arms(" WHERE a::bigint BETWEEN 90 AND 99", " WHERE a BETWEEN 90 AND 99"),
        ),
        (
            "SELECT count(*), sum(id) FROM (SELECT id, a::text AS a, v FROM s.t1 UNION ALL \
             SELECT id, a::text, v FROM s.t2) AS x WHERE x.a = '7'",
            "330|4922310",
            arms(" WHERE a::text = '7'", " WHERE a::text = '7'"),
        ),
    ] {
        let (answer, pages) = read(sql);
        assert_eq!(answer, pg, "{sql}");
        assert_eq!(read(&hand), (answer, pages), "{sql}");
    }
}

/// One answer as `ask.sh` prints it, or a refusal's words as `cmp.sh` reads 18.6's: its message,
/// then its detail.
#[cfg(feature = "standalone")]
fn said(w: &mut Snail, sql: &str) -> String {
    match w.execute(sql) {
        Ok(done) => done.answer.map(|b| joined(&*w, &b)).unwrap_or_default().join(";"),
        Err(e) => e.to_string().split("\nHINT").next().unwrap_or_default().to_string(),
    }
}

/// Each block's statements, said on `WALKED_ROWS`' rows afresh, as 18.6 answered them.
#[cfg(feature = "standalone")]
fn blocks_said(name: &str, blocks: &[&[(&str, &str)]]) {
    for (i, block) in blocks.iter().enumerate() {
        let mut w = walked(&format!("{name}{i}"));
        for (sql, pg) in *block {
            assert_eq!(said(&mut w, sql), *pg, "{sql}");
        }
    }
}

// A row an UPDATE through a partitioned table moves is written into its new partition as the scan
// reaches it, so it meets a row there that a later table's statement would move away, and is
// refused as 18.6 refuses it (W160, `wrong32b/i1.probe`).
#[cfg(feature = "standalone")]
#[test]
fn a_moved_row_meets_its_new_partition_s_rows_as_postgresql_s_scan_reaches_it() {
    blocks_said(
        "met",
        &[
            &[
                ("INSERT INTO q2 VALUES (1, '2026-02-05', 'z')", ""),
                ("UPDATE q SET d = d + 31 WHERE id = 1 RETURNING tableoid::regclass, *", "duplicate key value violates unique constraint \"q2_pkey\"\nDETAIL:  Key (id, d)=(1, 2026-02-05) already exists."),
                ("SELECT tableoid::regclass, * FROM q ORDER BY id, d", "q1|1|2026-01-05|a;q2|1|2026-02-05|z;q1|2|2026-01-20|b;q2|3|2026-02-03|c;q2|4|2027-05-01|d;qd|5|2025-12-31|e"),
            ],
            &[
                ("INSERT INTO q2 VALUES (1, '2026-02-05', 'z')", ""),
                ("UPDATE q SET d = d - 31 WHERE id = 1 RETURNING tableoid::regclass, *", "qd|1|2025-12-05|a;q1|1|2026-01-05|z"),
                ("SELECT tableoid::regclass, * FROM q ORDER BY id, d", "qd|1|2025-12-05|a;q1|1|2026-01-05|z;q1|2|2026-01-20|b;q2|3|2026-02-03|c;q2|4|2027-05-01|d;qd|5|2025-12-31|e"),
            ],
            &[
                ("INSERT INTO qd VALUES (2, '2025-12-20', 'y')", ""),
                ("UPDATE q SET d = d - 31 WHERE id = 2 RETURNING tableoid::regclass, *", "duplicate key value violates unique constraint \"qd_pkey\"\nDETAIL:  Key (id, d)=(2, 2025-12-20) already exists."),
                ("SELECT tableoid::regclass, * FROM q ORDER BY id, d", "q1|1|2026-01-05|a;qd|2|2025-12-20|y;q1|2|2026-01-20|b;q2|3|2026-02-03|c;q2|4|2027-05-01|d;qd|5|2025-12-31|e"),
            ],
            &[
                ("INSERT INTO q2 VALUES (2, '2026-02-20', 'y')", ""),
                ("UPDATE q SET d = d + 31, v = v || '+' WHERE id = 2 RETURNING tableoid::regclass, *", "duplicate key value violates unique constraint \"q2_pkey\"\nDETAIL:  Key (id, d)=(2, 2026-02-20) already exists."),
                ("SELECT tableoid::regclass, * FROM q ORDER BY id, d", "q1|1|2026-01-05|a;q1|2|2026-01-20|b;q2|2|2026-02-20|y;q2|3|2026-02-03|c;q2|4|2027-05-01|d;qd|5|2025-12-31|e"),
            ],
            &[
                ("INSERT INTO q2 VALUES (1, '2026-02-05', 'z')", ""),
                ("UPDATE q SET d = CASE WHEN d < '2026-02-01' THEN d + 31 ELSE d + 1 END WHERE id = 1 RETURNING tableoid::regclass, *", "duplicate key value violates unique constraint \"q2_pkey\"\nDETAIL:  Key (id, d)=(1, 2026-02-05) already exists."),
            ],
            &[
                ("INSERT INTO q2 VALUES (1, '2026-02-05', 'z')", ""),
                ("UPDATE q SET d = CASE WHEN d < '2026-02-01' THEN d + 31 ELSE d - 31 END WHERE id = 1 RETURNING tableoid::regclass, *", "duplicate key value violates unique constraint \"q2_pkey\"\nDETAIL:  Key (id, d)=(1, 2026-02-05) already exists."),
                ("SELECT tableoid::regclass, * FROM q ORDER BY id, d", "q1|1|2026-01-05|a;q2|1|2026-02-05|z;q1|2|2026-01-20|b;q2|3|2026-02-03|c;q2|4|2027-05-01|d;qd|5|2025-12-31|e"),
            ],
            &[
                ("BEGIN", ""),
                ("INSERT INTO q2 VALUES (1, '2026-02-05', 'z')", ""),
                ("SAVEPOINT a", ""),
                ("UPDATE q SET d = d + 31 WHERE id = 1", "duplicate key value violates unique constraint \"q2_pkey\"\nDETAIL:  Key (id, d)=(1, 2026-02-05) already exists."),
                ("ROLLBACK TO a", ""),
                ("SELECT tableoid::regclass, * FROM q ORDER BY id, d", "q1|1|2026-01-05|a;q2|1|2026-02-05|z;q1|2|2026-01-20|b;q2|3|2026-02-03|c;q2|4|2027-05-01|d;qd|5|2025-12-31|e"),
                ("COMMIT", ""),
            ],
            &[
                ("INSERT INTO l21 VALUES ('c', 5)", ""),
                ("UPDATE l SET a = 'c' WHERE b IN (1, 2) RETURNING tableoid::regclass, *", "l21|c|1;l21|c|2"),
                ("UPDATE l SET b = b + 3, a = 'c' WHERE b IN (2, 5) RETURNING tableoid::regclass, *", "l21|c|8;l21|c|5"),
                ("SELECT tableoid::regclass, * FROM l ORDER BY a, b", "l21|c|1;l21|c|4;l21|c|5;l21|c|8;l22|c|40;l1||3"),
            ],
        ],
    );
}

// A partition's own UPDATE holds a row to its bound before its NOT NULLs and CHECKs, and its own
// INSERT after them, row by row; ON CONFLICT DO UPDATE that would move the row is refused first;
// each as 18.6 does (O102, `wrong32b/i2.probe`, `i2b.probe`).
#[cfg(feature = "standalone")]
#[test]
fn a_partition_s_bound_is_checked_where_postgresql_checks_it() {
    blocks_said(
        "bounded",
        &[
            &[
                ("UPDATE q1 SET d = '2026-03-01', v = '' WHERE id = 1", "new row for relation \"q1\" violates partition constraint\nDETAIL:  Failing row contains (1, 2026-03-01, )."),
            ],
            &[
                ("UPDATE q1 SET d = '2026-03-01', id = NULL WHERE id = 1", "new row for relation \"q1\" violates partition constraint\nDETAIL:  Failing row contains (null, 2026-03-01, a)."),
            ],
            &[
                ("UPDATE q1 SET v = CASE id WHEN 1 THEN '' ELSE v END, d = CASE id WHEN 2 THEN DATE '2026-03-01' ELSE d END", "new row for relation \"q1\" violates check constraint \"q_v\"\nDETAIL:  Failing row contains (1, 2026-01-05, )."),
            ],
            &[
                ("UPDATE q1 SET v = CASE id WHEN 2 THEN '' ELSE v END, d = CASE id WHEN 1 THEN DATE '2026-03-01' ELSE d END", "new row for relation \"q1\" violates partition constraint\nDETAIL:  Failing row contains (1, 2026-03-01, a)."),
            ],
            &[
                ("INSERT INTO q1 VALUES (9, '2026-03-01', '')", "new row for relation \"q1\" violates check constraint \"q_v\"\nDETAIL:  Failing row contains (9, 2026-03-01, )."),
            ],
            &[
                ("INSERT INTO q1 VALUES (NULL, '2026-03-01', 'a')", "null value in column \"id\" of relation \"q1\" violates not-null constraint\nDETAIL:  Failing row contains (null, 2026-03-01, a)."),
            ],
            &[
                ("INSERT INTO q1 VALUES (9, '2026-03-01', 'a'), (10, '2026-01-03', '')", "new row for relation \"q1\" violates partition constraint\nDETAIL:  Failing row contains (9, 2026-03-01, a)."),
            ],
            &[
                ("INSERT INTO q1 VALUES (10, '2026-01-03', ''), (9, '2026-03-01', 'a')", "new row for relation \"q1\" violates check constraint \"q_v\"\nDETAIL:  Failing row contains (10, 2026-01-03, )."),
            ],
            &[
                ("UPDATE l21 SET a = 'b', b = 20", "new row for relation \"l21\" violates partition constraint\nDETAIL:  Failing row contains (b, 20)."),
            ],
            &[
                ("UPDATE l21 SET b = 20", "new row for relation \"l21\" violates partition constraint\nDETAIL:  Failing row contains (c, 20)."),
            ],
            &[
                ("UPDATE qd SET d = '2026-01-07', v = '' WHERE id = 5", "new row for relation \"qd\" violates partition constraint\nDETAIL:  Failing row contains (5, 2026-01-07, )."),
            ],
            &[
                ("UPDATE q SET d = '2026-03-01', v = '' WHERE id = 1", "new row for relation \"q2\" violates check constraint \"q_v\"\nDETAIL:  Failing row contains (1, 2026-03-01, )."),
            ],
            &[
                ("WITH x AS (UPDATE q1 SET d = '2026-03-01', v = '' WHERE id = 1 RETURNING *) SELECT * FROM x", "new row for relation \"q1\" violates partition constraint\nDETAIL:  Failing row contains (1, 2026-03-01, )."),
            ],
            &[
                ("INSERT INTO q1 VALUES (1, '2026-01-05', 'n') ON CONFLICT (id, d) DO UPDATE SET d = '2026-03-01', v = ''", "invalid ON UPDATE specification\nDETAIL:  The result tuple would appear in a different partition than the original tuple."),
            ],
            &[
                ("INSERT INTO q1 VALUES (1, '2026-01-05', 'n') ON CONFLICT (id, d) DO UPDATE SET v = ''", "new row for relation \"q1\" violates check constraint \"q_v\"\nDETAIL:  Failing row contains (1, 2026-01-05, )."),
            ],
            &[
                ("INSERT INTO q1 VALUES (1, '2026-01-05', 'n') ON CONFLICT (id, d) DO UPDATE SET d = '2026-03-01'", "invalid ON UPDATE specification\nDETAIL:  The result tuple would appear in a different partition than the original tuple."),
            ],
            &[
                ("INSERT INTO q VALUES (1, '2026-01-05', 'n') ON CONFLICT (id, d) DO UPDATE SET d = '2026-03-01', v = ''", "invalid ON UPDATE specification\nDETAIL:  The result tuple would appear in a different partition than the original tuple."),
            ],
            &[
                ("INSERT INTO q1 SELECT 9, DATE '2026-03-01', '' UNION ALL SELECT 10, DATE '2026-01-03', 'a'", "new row for relation \"q1\" violates check constraint \"q_v\"\nDETAIL:  Failing row contains (9, 2026-03-01, )."),
            ],
            &[
                ("INSERT INTO q1 SELECT 10, DATE '2026-01-03', 'a' UNION ALL SELECT 9, DATE '2026-03-01', ''", "new row for relation \"q1\" violates check constraint \"q_v\"\nDETAIL:  Failing row contains (9, 2026-03-01, )."),
            ],
        ],
    );
}

// A view keeps the ONLY its question names a table with: it reads that table alone, and prints it,
// in a session and after the snail is opened again, as 18.6 does (W159, W161, `wrong32b/i3.probe`).
#[cfg(feature = "standalone")]
#[test]
fn a_view_over_only_a_table_reads_and_prints_it_alone_as_postgresql_does() {
    let path = written("viewonly", WALKED);
    let mut w = Snail::open_writing(&path).unwrap();
    for sql in WALKED_ROWS {
        for s in sql.split("; ") {
            rows(&mut w, s);
        }
    }
    rows(&mut w, "SET search_path = s, public");
    for sql in [
        "CREATE VIEW vo AS SELECT * FROM ONLY p",
        "CREATE VIEW vq AS SELECT x.id, c.z FROM ONLY p x JOIN ONLY (c) ON c.id = x.id WHERE x.id IN (SELECT id FROM ONLY g)",
        "CREATE TABLE t (a int)",
        "CREATE VIEW vt AS SELECT a FROM ONLY t UNION ALL SELECT a FROM t",
        "CREATE VIEW vs AS SELECT * FROM p*",
        "CREATE VIEW vr AS SELECT count(*) FROM ONLY q",
    ] {
        rows(&mut w, sql);
    }
    let asked = [
        ("SELECT definition FROM pg_views WHERE viewname = 'vo'", " SELECT id,\n    n\n   FROM ONLY p;"),
        ("SELECT pg_get_viewdef('vo'::regclass)", " SELECT id,\n    n\n   FROM ONLY p;"),
        ("SELECT * FROM vo ORDER BY id", "1|p1"),
        (
            "SELECT definition FROM pg_views WHERE viewname = 'vq'",
            " SELECT x.id,\n    c.z\n   FROM (ONLY p x\n     JOIN ONLY c ON ((c.id = x.id)))\n  WHERE (x.id IN ( SELECT g.id\n           FROM ONLY g));",
        ),
        (
            "SELECT pg_get_viewdef('vq'::regclass, true)",
            " SELECT x.id,\n    c.z\n   FROM ONLY p x\n     JOIN ONLY c ON c.id = x.id\n  WHERE (x.id IN ( SELECT g.id\n           FROM ONLY g));",
        ),
        ("SELECT definition FROM pg_views WHERE viewname = 'vt'", " SELECT t.a\n   FROM ONLY t\nUNION ALL\n SELECT t.a\n   FROM t;"),
        ("SELECT definition FROM pg_views WHERE viewname = 'vs'", " SELECT id,\n    n\n   FROM p;"),
        ("SELECT definition FROM pg_views WHERE viewname = 'vr'", " SELECT count(*) AS count\n   FROM ONLY q;"),
        ("SELECT * FROM vr", "0"),
    ];
    for (sql, pg) in asked {
        assert_eq!(said(&mut w, sql), pg, "{sql}");
    }
    drop(w);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "SET search_path = s, public");
    for (sql, pg) in asked {
        assert_eq!(said(&mut w, sql), pg, "opened again: {sql}");
    }
}

// An UPDATE or a DELETE of a WITH, and a MERGE, over a parent write each table under it, moving a
// row its partition no longer takes, as 18.6 does (R283, `wrong32b/i4.probe`).
#[cfg(feature = "standalone")]
#[test]
fn a_write_of_a_with_or_a_merge_over_a_parent_writes_each_table_under_it_as_postgresql_does() {
    blocks_said(
        "withwrites",
        &[
            &[
                ("WITH m AS (UPDATE q SET v = 'w' WHERE id = 1 RETURNING tableoid::regclass, id) SELECT * FROM m", "q1|1"),
                ("SELECT tableoid::regclass, * FROM q ORDER BY id, d", "q1|1|2026-01-05|w;q1|2|2026-01-20|b;q2|3|2026-02-03|c;q2|4|2027-05-01|d;qd|5|2025-12-31|e"),
            ],
            &[
                ("WITH m AS (UPDATE q SET d = d + 31 WHERE id IN (1, 2) RETURNING tableoid::regclass, *) SELECT * FROM m ORDER BY id", "q2|1|2026-02-05|a;q2|2|2026-02-20|b"),
                ("SELECT tableoid::regclass, * FROM q ORDER BY id, d", "q2|1|2026-02-05|a;q2|2|2026-02-20|b;q2|3|2026-02-03|c;q2|4|2027-05-01|d;qd|5|2025-12-31|e"),
            ],
            &[
                ("WITH m AS (DELETE FROM q WHERE id < 3 OR id = 5 RETURNING tableoid::regclass, *) SELECT count(*), sum(id) FROM m", "3|8"),
                ("SELECT tableoid::regclass, * FROM q ORDER BY id, d", "q2|3|2026-02-03|c;q2|4|2027-05-01|d"),
            ],
            &[
                ("WITH m AS (UPDATE q SET v = 'w' WHERE id = 3) SELECT count(*) FROM q", "5"),
                ("SELECT tableoid::regclass, * FROM q ORDER BY id, d", "q1|1|2026-01-05|a;q1|2|2026-01-20|b;q2|3|2026-02-03|w;q2|4|2027-05-01|d;qd|5|2025-12-31|e"),
            ],
            &[
                ("WITH m(i, dd) AS (UPDATE q AS x SET v = x.v || '!' RETURNING x.id, x.d) SELECT i, dd FROM m ORDER BY i", "1|2026-01-05;2|2026-01-20;3|2026-02-03;4|2027-05-01;5|2025-12-31"),
            ],
            &[
                ("WITH a AS (UPDATE h SET t = t || '+' WHERE k < 3 RETURNING *), b AS (DELETE FROM p WHERE id = 2 RETURNING *) SELECT (SELECT count(*) FROM a), (SELECT count(*) FROM b)", "2|1"),
                ("SELECT tableoid::regclass, * FROM h ORDER BY k", "h2|1|z+;h0|2|x+;h1|3|y;h0|4|w"),
                ("SELECT tableoid::regclass, * FROM p ORDER BY id", "p|1|p1;g|3|g3"),
            ],
            &[
                ("WITH m AS (UPDATE h SET k = k + 1 RETURNING tableoid::regclass, *) SELECT * FROM m ORDER BY k", "h0|2|z;h1|3|x;h0|4|y;h2|5|w"),
                ("SELECT tableoid::regclass, * FROM h ORDER BY k", "h0|2|z;h1|3|x;h0|4|y;h2|5|w"),
            ],
            &[
                ("WITH m AS (UPDATE q SET v = '' WHERE id = 1 RETURNING *) SELECT * FROM m", "new row for relation \"q1\" violates check constraint \"q_v\"\nDETAIL:  Failing row contains (1, 2026-01-05, )."),
            ],
            &[
                ("WITH m AS (UPDATE l SET a = 'c' WHERE a = 'a' RETURNING tableoid::regclass, *) INSERT INTO l SELECT 'b', b FROM m RETURNING tableoid::regclass, *", "l1|b|1"),
                ("SELECT tableoid::regclass, * FROM l ORDER BY a, b", "l1|b|1;l1|b|2;l21|c|1;l21|c|4;l22|c|40;l1||3"),
            ],
            &[
                ("MERGE INTO q USING (VALUES (1, DATE '2026-01-05')) AS x(i, dd) ON q.id = x.i AND q.d = x.dd WHEN MATCHED THEN UPDATE SET v = 'm' RETURNING tableoid::regclass, q.*", "q1|1|2026-01-05|m"),
            ],
            &[
                ("MERGE INTO q USING (VALUES (1, DATE '2026-01-05'), (7, DATE '2026-02-07'), (8, DATE '2020-01-01')) AS x(i, dd) ON q.id = x.i AND q.d = x.dd WHEN MATCHED THEN UPDATE SET d = d + 40 WHEN NOT MATCHED THEN INSERT VALUES (x.i, x.dd, 'n') RETURNING merge_action(), tableoid::regclass, q.*", "UPDATE|q2|1|2026-02-14|a;INSERT|q2|7|2026-02-07|n;INSERT|qd|8|2020-01-01|n"),
                ("SELECT tableoid::regclass, * FROM q ORDER BY id, d", "q2|1|2026-02-14|a;q1|2|2026-01-20|b;q2|3|2026-02-03|c;q2|4|2027-05-01|d;qd|5|2025-12-31|e;q2|7|2026-02-07|n;qd|8|2020-01-01|n"),
            ],
            &[
                ("MERGE INTO q USING (SELECT id, d FROM q WHERE id > 3) AS x ON q.id = x.id AND q.d = x.d WHEN MATCHED THEN DELETE RETURNING tableoid::regclass, q.id", "q2|4;qd|5"),
                ("SELECT tableoid::regclass, * FROM q ORDER BY id, d", "q1|1|2026-01-05|a;q1|2|2026-01-20|b;q2|3|2026-02-03|c"),
            ],
            &[
                ("MERGE INTO q USING (VALUES (1), (1)) AS x(i) ON q.id = x.i WHEN MATCHED THEN UPDATE SET v = 'z'", "MERGE command cannot affect row a second time"),
            ],
            &[
                ("MERGE INTO p USING (VALUES (2, 'm2'), (9, 'm9')) AS x(i, nn) ON p.id = x.i WHEN MATCHED THEN UPDATE SET n = x.nn WHEN NOT MATCHED THEN INSERT VALUES (x.i, x.nn) RETURNING tableoid::regclass, p.*", "c|2|m2;p|9|m9"),
                ("SELECT tableoid::regclass, * FROM p ORDER BY id", "p|1|p1;c|2|m2;g|3|g3;p|9|m9"),
            ],
            &[
                ("MERGE INTO h USING (VALUES (1), (2), (3), (4)) AS x(i) ON h.k = x.i WHEN MATCHED AND h.k % 2 = 0 THEN DELETE WHEN MATCHED THEN UPDATE SET t = 'u' RETURNING merge_action(), tableoid::regclass, h.*", "DELETE|h0|2|x;DELETE|h0|4|w;UPDATE|h1|3|u;UPDATE|h2|1|u"),
            ],
        ],
    );
}

// TABLESAMPLE over a parent draws from each table under it, as 18.6 does (R284, `wrong32b/i5.probe`).
#[cfg(feature = "standalone")]
#[test]
fn a_sample_of_a_parent_draws_from_each_table_under_it_as_postgresql_does() {
    blocks_said(
        "sampled",
        &[
            &[
                ("SELECT count(*) FROM q TABLESAMPLE SYSTEM (100)", "5"),
                ("SELECT count(*) FROM q TABLESAMPLE BERNOULLI (0)", "0"),
                ("SELECT count(*) FROM q AS x TABLESAMPLE BERNOULLI (100) REPEATABLE (7)", "5"),
                ("SELECT tableoid::regclass, x.* FROM q x TABLESAMPLE SYSTEM (100) ORDER BY id, d", "q1|1|2026-01-05|a;q1|2|2026-01-20|b;q2|3|2026-02-03|c;q2|4|2027-05-01|d;qd|5|2025-12-31|e"),
                ("SELECT count(*) >= 0, count(*) <= 5 FROM q TABLESAMPLE BERNOULLI (50)", "t|t"),
                ("SELECT count(*) FROM ONLY q TABLESAMPLE SYSTEM (100)", "0"),
                ("SELECT tableoid::regclass, * FROM p TABLESAMPLE SYSTEM (100) ORDER BY id", "p|1|p1;c|2|c2;g|3|g3"),
                ("SELECT tableoid::regclass, id FROM c TABLESAMPLE BERNOULLI (100) WHERE id > 1 ORDER BY id", "c|2;g|3"),
                ("SELECT count(*) FROM l TABLESAMPLE SYSTEM (100) WHERE a = 'c'", "2"),
                ("SELECT count(*) FROM h TABLESAMPLE SYSTEM (0) REPEATABLE (1)", "0"),
                ("SELECT k, count(*) FROM h TABLESAMPLE BERNOULLI (100) GROUP BY k ORDER BY k", "1|1;2|1;3|1;4|1"),
                ("SELECT count(*) FROM q TABLESAMPLE SYSTEM (101)", "sample percentage must be between 0 and 100"),
                ("SELECT count(*) FROM q TABLESAMPLE BERNOULLI (-1)", "sample percentage must be between 0 and 100"),
                ("SELECT count(*) FROM q TABLESAMPLE SYSTEM (NULL)", "TABLESAMPLE parameter cannot be null"),
                ("SELECT count(*) FROM q TABLESAMPLE BERNOULLI (100) REPEATABLE (NULL)", "TABLESAMPLE REPEATABLE parameter cannot be null"),
                ("SELECT count(*) FROM q TABLESAMPLE SYSTEM (50, 1)", "tablesample method system requires 1 argument, not 2"),
                ("SELECT count(*) FROM q TABLESAMPLE nosuch (50)", "tablesample method nosuch does not exist"),
                ("SELECT count(*) FROM p x JOIN q TABLESAMPLE SYSTEM (100) ON x.id = q.id", "3"),
            ],
        ],
    );
}

/// `WALKED_ROWS`, as rows handed to `write` for each table that holds them.
const WALKED_GIVEN: [(&str, &str); 10] = [
    ("s.q1", "(1, DATE '2026-01-05', 'a'), (2, DATE '2026-01-20', 'b')"),
    ("s.q2", "(3, DATE '2026-02-03', 'c'), (4, DATE '2027-05-01', 'd')"),
    ("s.qd", "(5, DATE '2025-12-31', 'e')"),
    ("s.l1", "('a', 1), ('b', 2), (NULL, 3)"),
    ("s.l21", "('c', 4)"),
    ("s.l22", "('c', 40)"),
    ("s.h0", "(2, 'x'), (4, 'w')"),
    ("s.h1", "(3, 'y')"),
    ("s.h2", "(1, 'z')"),
    ("s.p", "(1, 'p1')"),
];

/// A snail written from `WALKED_GIVEN`'s rows and `more`, each table's rows as a VALUES list, the
/// rows of `more` handed first; or the write's refusal.
#[cfg(feature = "standalone")]
fn handed(name: &str, more: &[(&str, &str)]) -> Result<Snail, String> {
    let catalog = Catalog::parse(WALKED).unwrap();
    let asker = written(&format!("{name}-asker"), WALKED);
    let mut asker = Snail::open(&asker).unwrap();
    let tables: Vec<(String, warren_snail::write::Rows)> = more
        .iter()
        .chain(WALKED_GIVEN.iter())
        .map(|(table, values)| {
            let t = catalog.table(table).unwrap();
            let names: Vec<&str> = t.own_columns().iter().map(|c| c.name.as_str()).collect();
            let sql = format!("SELECT * FROM (VALUES {values}) AS x({})", names.join(", "));
            let (b, _) = asker.ask(&sql, None).unwrap_or_else(|e| panic!("{sql}: {e}"));
            // An answer's integers come as 64 bits; `WALKED`'s are 32.
            let columns: Vec<arrow::array::ArrayRef> = b
                .columns()
                .iter()
                .map(|c| match c.data_type() {
                    arrow::datatypes::DataType::Int64 => {
                        arrow::compute::cast(c, &arrow::datatypes::DataType::Int32).unwrap()
                    }
                    _ => c.clone(),
                })
                .collect();
            let fields: Vec<arrow::datatypes::Field> = b
                .schema()
                .fields()
                .iter()
                .zip(&columns)
                .map(|(f, c)| arrow::datatypes::Field::new(f.name(), c.data_type().clone(), true))
                .collect();
            let b = arrow::record_batch::RecordBatch::try_new(
                std::sync::Arc::new(arrow::datatypes::Schema::new(fields)),
                columns,
            )
            .unwrap();
            (table.to_string(), warren_snail::write::Rows::from_batches(t, &[b]).unwrap())
        })
        .collect();
    let path = tmp(&format!("hierarchy-{name}.snail"));
    warren_snail::write::write_released(&path, &catalog, &tables, &[], weather::span(), 18)
        .map_err(|e| e.to_string())?;
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "SET search_path = s, public");
    Ok(w)
}

// Rows handed to `write` for a partitioned table go to the partition INSERT routes each to, beside
// the rows handed for that partition; and are refused where INSERT refuses them, row by row, a
// partition's own rows held to its bound after their CHECKs, as 18.6 does (`wrong32b/i6.probe`).
#[cfg(feature = "standalone")]
#[test]
fn rows_handed_to_write_for_a_partitioned_table_go_where_insert_routes_them() {
    let mut w = handed(
        "handed",
        &[
            ("s.q", "(11, DATE '2026-01-07', 'a'), (13, DATE '2026-02-09', 'c'), (15, DATE '2025-11-30', 'e')"),
            ("s.l", "('a', 11), ('c', 14), ('c', 41), (NULL, 13)"),
            ("s.h", "(11, 'z'), (12, 'x'), (13, 'y')"),
        ],
    )
    .unwrap();
    for (sql, pg) in [
        ("SELECT tableoid::regclass, * FROM q WHERE id > 10 ORDER BY id", "q1|11|2026-01-07|a;q2|13|2026-02-09|c;qd|15|2025-11-30|e"),
        ("SELECT tableoid::regclass, * FROM l WHERE b > 10 ORDER BY b", "l1|a|11;l1||13;l22|c|14;l22|c|40;l22|c|41"),
        ("SELECT tableoid::regclass, * FROM h WHERE k > 10 ORDER BY k", "h2|11|z;h2|12|x;h1|13|y"),
    ] {
        assert_eq!(said(&mut w, sql), pg, "{sql}");
    }
    let mut w = handed("handed-l2", &[("s.l2", "('c', 5), ('c', 50)")]).unwrap();
    assert_eq!(
        said(&mut w, "SELECT tableoid::regclass, * FROM l2 WHERE b IN (5, 50) ORDER BY b"),
        "l21|c|5;l22|c|50"
    );
    for (i, (table, values, pg)) in [
        ("s.q1", "(19, DATE '2026-01-09', 'x'), (9, DATE '2026-03-01', 'x')", "new row for relation \"q1\" violates partition constraint\nDETAIL:  Failing row contains (9, 2026-03-01, x)."),
        ("s.q", "(19, DATE '2026-01-09', '')", "new row for relation \"q1\" violates check constraint \"q_v\"\nDETAIL:  Failing row contains (19, 2026-01-09, )."),
        ("s.l", "('d', 1)", "no partition of relation \"l\" found for row\nDETAIL:  Partition key of the failing row contains (a) = (d)."),
        ("s.l2", "('a', 1)", "new row for relation \"l2\" violates partition constraint\nDETAIL:  Failing row contains (a, 1)."),
        ("s.q", "(19, DATE '2026-01-09', ''), (20, DATE '2020-01-09', 'x')", "new row for relation \"q1\" violates check constraint \"q_v\"\nDETAIL:  Failing row contains (19, 2026-01-09, )."),
        ("s.l", "('c', 5), ('d', 1)", "no partition of relation \"l\" found for row\nDETAIL:  Partition key of the failing row contains (a) = (d)."),
        ("s.q2", "(21, DATE '2026-01-09', '')", "new row for relation \"q2\" violates check constraint \"q_v\"\nDETAIL:  Failing row contains (21, 2026-01-09, )."),
        ("s.q", "(21, DATE '2026-01-09', 'v'), (22, DATE '2026-01-09', NULL), (NULL, DATE '2026-01-09', 'w')", "null value in column \"id\" of relation \"q1\" violates not-null constraint\nDETAIL:  Failing row contains (null, 2026-01-09, w)."),
        ("s.l2", "('c', 5), ('a', 1)", "new row for relation \"l2\" violates partition constraint\nDETAIL:  Failing row contains (a, 1)."),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(handed(&format!("refused{i}"), &[(table, values)]).err().as_deref(), Some(pg), "{table} {values}");
    }
}


#[cfg(feature = "standalone")]
#[test]
fn a_partition_key_reading_the_whole_row_inside_an_expression_holds_its_rows_as_18_6_does() {
    let path = written("whole-inside", "CREATE SCHEMA s; CREATE TABLE s.u (a int, b text);");
    let mut w = Snail::open_writing(&path).unwrap();
    for sql in [
        "CREATE TABLE s.iq (a int, b text) PARTITION BY RANGE ((iq::text))",
        "CREATE TABLE s.iq9 (a int, b text) PARTITION BY RANGE ((iq9::text), a)",
    ] {
        assert_eq!(
            refused(&mut w, sql),
            (Some("42P17"), "functions in partition key expression must be marked IMMUTABLE".to_string()),
            "{sql}"
        );
    }
    rows(&mut w, "CREATE TABLE s.iq3 (a int, b text) PARTITION BY LIST ((iq3 IS NULL))");
    rows(&mut w, "CREATE TABLE s.iq3f PARTITION OF s.iq3 FOR VALUES IN (false)");
    assert_eq!(rows(&mut w, "SELECT pg_get_partkeydef('s.iq3'::regclass)"), ["LIST (((iq3.* IS NULL)))"]);
    // ATTACH reads each row's key over its whole row.
    for (table, values, bound) in [("x", "(2, 'x')", "IN (NULL)"), ("y", "(NULL, 'y'), (NULL, NULL)", "IN (true)")] {
        rows(&mut w, &format!("CREATE TABLE s.{table} (a int, b text)"));
        rows(&mut w, &format!("INSERT INTO s.{table} VALUES {values}"));
        assert_eq!(
            refused(&mut w, &format!("ALTER TABLE s.iq3 ATTACH PARTITION s.{table} FOR VALUES {bound}")),
            (Some("23514"), format!("partition constraint of relation \"{table}\" is violated by some row"))
        );
    }
    rows(&mut w, "DELETE FROM s.y WHERE b = 'y'");
    rows(&mut w, "ALTER TABLE s.iq3 ATTACH PARTITION s.y FOR VALUES IN (true)");
    rows(&mut w, "CREATE TABLE s.iq6 (a int, b text) PARTITION BY RANGE ((iq6 = ROW(1, 'a')::s.iq6), a)");
    assert_eq!(rows(&mut w, "SELECT pg_get_partkeydef('s.iq6'::regclass)"), ["RANGE (((iq6.* = ROW(1, 'a'::text)::s.iq6)), a)"]);
    assert_eq!(
        rows(&mut w, "SELECT partattrs, pg_get_expr(partexprs, partrelid) FROM pg_partitioned_table WHERE partrelid = 's.iq6'::regclass"),
        ["0 1|(iq6.* = ROW(1, 'a'::text)::s.iq6)"]
    );
    rows(&mut w, "CREATE TABLE s.z (a int, b text)");
    rows(&mut w, "INSERT INTO s.z VALUES (1, 'a'), (11, 'b')");
    rows(&mut w, "ALTER TABLE s.iq6 ATTACH PARTITION s.z FOR VALUES FROM (false, 0) TO (true, 10)");
    // The key follows the table's columns and its name.
    rows(&mut w, "ALTER TABLE s.iq3 ADD COLUMN c int");
    rows(&mut w, "ALTER TABLE s.iq3 RENAME TO iq8");
    assert_eq!(rows(&mut w, "SELECT pg_get_partkeydef('s.iq8'::regclass)"), ["LIST (((iq8.* IS NULL)))"]);
    drop(w);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "CREATE TABLE s.v (a int, b text, c int)");
    rows(&mut w, "INSERT INTO s.v VALUES (NULL, NULL, 1)");
    rows(&mut w, "ALTER TABLE s.iq8 DETACH PARTITION s.iq3f");
    rows(&mut w, "ALTER TABLE s.iq8 ATTACH PARTITION s.v FOR VALUES IN (false)");
    rows(&mut w, "CREATE TABLE s.w (a int, b text, c int)");
    rows(&mut w, "INSERT INTO s.w VALUES (NULL, NULL, NULL)");
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.iq8 ATTACH PARTITION s.w FOR VALUES IN (NULL)"),
        (Some("23514"), "partition constraint of relation \"w\" is violated by some row".to_string())
    );
}

// A row lock over ONLY a table locks that table's rows alone, and over a parent each row in the
// table under it that holds it, as 18.6 answers; NOWAIT from another session is refused naming
// that table (R286, R287, `wrong32c/i1.probe`).
#[cfg(feature = "standalone")]
#[test]
fn a_row_lock_over_only_a_table_or_over_a_parent_locks_each_row_where_it_lies_as_postgresql_does() {
    blocks_said(
        "locked",
        &[
            &[
                ("CREATE TABLE t (a int)", ""),
                ("INSERT INTO t VALUES (1), (2)", ""),
                ("SELECT * FROM ONLY t FOR UPDATE", "1;2"),
                ("SELECT * FROM ONLY (t) FOR SHARE", "1;2"),
                ("SELECT * FROM ONLY t AS x WHERE a = 2 FOR NO KEY UPDATE OF x", "2"),
                ("SELECT * FROM ONLY t x FOR KEY SHARE OF t", "relation \"t\" in FOR KEY SHARE clause not found in FROM clause"),
                ("SELECT * FROM ONLY q1 ORDER BY id FOR UPDATE", "1|2026-01-05|a;2|2026-01-20|b"),
                ("SELECT * FROM ONLY p FOR UPDATE", "1|p1"),
                ("SELECT * FROM ONLY q FOR UPDATE", ""),
                ("SELECT * FROM ONLY s.q2 FOR UPDATE NOWAIT", "3|2026-02-03|c;4|2027-05-01|d"),
            ],
            &[
                ("SELECT * FROM q ORDER BY id FOR UPDATE", "1|2026-01-05|a;2|2026-01-20|b;3|2026-02-03|c;4|2027-05-01|d;5|2025-12-31|e"),
                ("SELECT tableoid::regclass, * FROM q WHERE d < '2026-02-01' ORDER BY id FOR UPDATE", "q1|1|2026-01-05|a;q1|2|2026-01-20|b;qd|5|2025-12-31|e"),
                ("SELECT * FROM p ORDER BY id FOR UPDATE", "1|p1;2|c2;3|g3"),
                ("SELECT * FROM p* ORDER BY id FOR SHARE", "1|p1;2|c2;3|g3"),
                ("SELECT * FROM l ORDER BY b FOR SHARE", "a|1;b|2;|3;c|4;c|40"),
                ("SELECT * FROM h ORDER BY k FOR KEY SHARE", "1|z;2|x;3|y;4|w"),
                ("SELECT * FROM q AS x ORDER BY id FOR UPDATE OF x", "1|2026-01-05|a;2|2026-01-20|b;3|2026-02-03|c;4|2027-05-01|d;5|2025-12-31|e"),
                ("SELECT * FROM q ORDER BY id LIMIT 2 FOR UPDATE", "1|2026-01-05|a;2|2026-01-20|b"),
                ("SELECT q.id, h.t FROM q JOIN h ON h.k = q.id ORDER BY 1 FOR UPDATE OF q", "1|z;2|x;3|y;4|w"),
                ("SELECT q.id, h.t FROM q JOIN h ON h.k = q.id ORDER BY 1 FOR UPDATE", "1|z;2|x;3|y;4|w"),
                ("SELECT * FROM q TABLESAMPLE SYSTEM (100) ORDER BY id FOR UPDATE", "1|2026-01-05|a;2|2026-01-20|b;3|2026-02-03|c;4|2027-05-01|d;5|2025-12-31|e"),
                ("SELECT * FROM l WHERE a = 'c' ORDER BY b FOR UPDATE", "c|4;c|40"),
                ("SELECT * FROM q LEFT JOIN h ON h.k = q.id ORDER BY 1 FOR UPDATE OF h", "FOR UPDATE cannot be applied to the nullable side of an outer join"),
                ("SELECT count(*) FROM q FOR UPDATE", "FOR UPDATE is not allowed with aggregate functions"),
            ],
            &[
                ("BEGIN", ""),
                ("SELECT id FROM q WHERE id IN (1, 3) ORDER BY id FOR UPDATE", "1;3"),
                ("UPDATE q SET v = 'z' WHERE id = 1", ""),
                ("SELECT * FROM q1 WHERE id = 1 FOR UPDATE NOWAIT", "1|2026-01-05|z"),
                ("COMMIT", ""),
                ("SELECT * FROM q ORDER BY id", "1|2026-01-05|z;2|2026-01-20|b;3|2026-02-03|c;4|2027-05-01|d;5|2025-12-31|e"),
            ],
        ],
    );
    // A lock taken over the parent holds the row in its own table, which another session's NOWAIT
    // meets there.
    let path = written("locked-two", WALKED);
    let mut a = Snail::open_writing(&path).unwrap();
    for sql in WALKED_ROWS {
        for s in sql.split("; ") {
            rows(&mut a, s);
        }
    }
    let mut b = Snail::open_writing(&path).unwrap();
    rows(&mut a, "BEGIN");
    assert_eq!(said(&mut a, "SELECT id FROM s.q WHERE id IN (1, 3) ORDER BY id FOR UPDATE"), "1;3");
    rows(&mut b, "BEGIN");
    assert_eq!(said(&mut b, "SELECT id FROM s.q2 WHERE id = 4 FOR UPDATE NOWAIT"), "4");
    assert_eq!(
        said(&mut b, "SELECT id FROM s.q WHERE id = 1 FOR UPDATE NOWAIT"),
        "could not obtain lock on row in relation \"q1\""
    );
    rows(&mut b, "ROLLBACK");
    assert_eq!(
        said(&mut b, "SELECT id FROM ONLY s.q2 WHERE id = 3 FOR SHARE NOWAIT"),
        "could not obtain lock on row in relation \"q2\""
    );
    rows(&mut a, "COMMIT");
    assert_eq!(said(&mut b, "SELECT id FROM s.q WHERE id = 1 FOR UPDATE NOWAIT"), "1");
}

// A function's or a procedure's write over a parent writes each table under it, as the
// statement's own does, ONLY keeping it to the table named (R285, `wrong32c/i2.probe`).
#[cfg(feature = "standalone")]
#[test]
fn a_body_s_write_over_a_parent_writes_each_table_under_it_as_postgresql_does() {
    blocks_said(
        "bodies",
        &[
            &[
                ("CREATE FUNCTION s.fv() RETURNS bigint LANGUAGE sql AS 'UPDATE s.p SET n = n || ''?'' RETURNING 1'", ""),
                ("SELECT s.fv()", "1"),
                ("SELECT tableoid::regclass, * FROM p ORDER BY id", "p|1|p1?;c|2|c2?;g|3|g3?"),
            ],
            &[
                ("CREATE FUNCTION s.fd() RETURNS SETOF int LANGUAGE sql AS 'DELETE FROM s.q WHERE id > 2 RETURNING id'", ""),
                ("SELECT * FROM s.fd() ORDER BY 1", "3;4;5"),
                ("SELECT tableoid::regclass, * FROM q ORDER BY id", "q1|1|2026-01-05|a;q1|2|2026-01-20|b"),
            ],
            &[
                ("CREATE FUNCTION s.fm2() RETURNS text LANGUAGE sql AS 'UPDATE s.q SET d = d + 31 WHERE id = 2 RETURNING tableoid::regclass::text'", ""),
                ("SELECT s.fm2()", "q2"),
                ("SELECT tableoid::regclass, * FROM q ORDER BY id", "q1|1|2026-01-05|a;q2|2|2026-02-20|b;q2|3|2026-02-03|c;q2|4|2027-05-01|d;qd|5|2025-12-31|e"),
            ],
            &[
                ("CREATE FUNCTION s.fu() RETURNS bigint LANGUAGE sql AS 'WITH m AS (UPDATE s.p SET n = n || ''!'' RETURNING 1) SELECT count(*) FROM m'", ""),
                ("SELECT s.fu()", "3"),
                ("SELECT tableoid::regclass, * FROM p ORDER BY id", "p|1|p1!;c|2|c2!;g|3|g3!"),
            ],
            &[
                ("CREATE FUNCTION s.fa() RETURNS bigint LANGUAGE sql BEGIN ATOMIC UPDATE s.l SET b = b + 1 WHERE a = 'c'; SELECT count(*) FROM s.l WHERE b > 4; END", ""),
                ("SELECT s.fa()", "2"),
                ("SELECT tableoid::regclass, * FROM l ORDER BY b", "l1|a|1;l1|b|2;l1||3;l21|c|5;l22|c|41"),
            ],
            &[
                ("CREATE PROCEDURE s.pr() LANGUAGE sql AS 'DELETE FROM s.h WHERE k < 3; UPDATE s.p SET id = id + 10'", ""),
                ("CALL s.pr()", ""),
                ("SELECT tableoid::regclass, * FROM h ORDER BY k", "h1|3|y;h0|4|w"),
                ("SELECT tableoid::regclass, * FROM p ORDER BY id", "p|11|p1;c|12|c2;g|13|g3"),
            ],
            &[
                ("CREATE FUNCTION s.fo() RETURNS bigint LANGUAGE sql AS 'UPDATE ONLY s.p SET n = ''o'' RETURNING 1'", ""),
                ("SELECT s.fo()", "1"),
                ("SELECT tableoid::regclass, * FROM p ORDER BY id", "p|1|o;c|2|c2;g|3|g3"),
            ],
            &[
                ("CREATE FUNCTION s.fx() RETURNS bigint LANGUAGE sql AS 'UPDATE s.q SET d = ''2026-01-20'' WHERE id = 2 RETURNING 1'", ""),
                ("SELECT s.fx()", "1"),
                ("SELECT id FROM q ORDER BY id", "1;2;3;4;5"),
            ],
        ],
    );
}

// A WITH holding a write anywhere but the top level is refused in 18.6's words, a relation it
// cannot find named first; at the top level it is taken (O103, `wrong32c/i3.probe`).
#[cfg(feature = "standalone")]
#[test]
fn a_with_s_write_below_the_top_level_is_refused_as_postgresql_refuses_it() {
    let below = "WITH clause containing a data-modifying statement must be at the top level";
    blocks_said(
        "nested",
        &[&[
            ("CREATE TABLE t (a int)", ""),
            ("INSERT INTO t VALUES (1)", ""),
            ("SELECT (WITH m AS (UPDATE t SET a = 2 RETURNING 1) SELECT count(*) FROM m)", below),
            ("SELECT * FROM (WITH m AS (DELETE FROM t RETURNING a) SELECT * FROM m) x", below),
            ("SELECT 1 WHERE EXISTS (WITH m AS (INSERT INTO t VALUES (5) RETURNING a) SELECT 1 FROM m)", below),
            ("SELECT 1 WHERE 1 IN (WITH m AS (UPDATE t SET a = 2 RETURNING a) SELECT a FROM m)", below),
            ("WITH w AS (WITH m AS (UPDATE t SET a = 2 RETURNING a) SELECT a FROM m) SELECT * FROM w", below),
            ("INSERT INTO t SELECT * FROM (WITH m AS (UPDATE t SET a = 3 RETURNING a) SELECT a FROM m) x", below),
            ("UPDATE t SET a = (WITH m AS (DELETE FROM t RETURNING a) SELECT max(a) FROM m)", below),
            ("SELECT 1 UNION ALL (WITH m AS (UPDATE t SET a = 2 RETURNING a) SELECT a FROM m)", below),
            ("SELECT (WITH m AS (UPDATE p SET n = 'x' RETURNING 1) SELECT count(*) FROM m)", below),
            ("SELECT (WITH m AS (SELECT 1) SELECT count(*) FROM m)", "1"),
            ("SELECT * FROM t", "1"),
            ("SELECT (WITH m AS (UPDATE nosuch SET a = 2 RETURNING 1) SELECT count(*) FROM m)", "relation \"nosuch\" does not exist"),
            ("SELECT x FROM nosuch, LATERAL (WITH m AS (UPDATE t SET a = 2 RETURNING 1) SELECT 1) y", "relation \"nosuch\" does not exist"),
            ("SELECT (WITH m AS (MERGE INTO t USING (SELECT 1 AS k) s ON t.a = s.k WHEN MATCHED THEN DELETE RETURNING 1) SELECT count(*) FROM m)", below),
            ("WITH m AS (UPDATE t SET a = 9 RETURNING a) SELECT * FROM m", "9"),
            ("SELECT * FROM t", "9"),
        ]],
    );
}

// A table of an inheritance tree its validated CHECK or a NOT NULL refutes the condition by, and a
// partition an expression key shuts, are left unread, and the condition's own conjuncts met in
// each table read under a parent, as 18.6's constraint exclusion, pruning and pushing down do; an
// IS NULL beside an outer join shutting none (W162). The answers 18.6's (C71, C72, C73,
// `wrong32c/i5.probe`, `p5.probe`).
#[cfg(feature = "standalone")]
#[test]
fn the_tables_a_check_or_an_expression_key_shuts_are_left_unread_as_postgresql_leaves_them() {
    blocks_said(
        "excluded",
        &[
            &[
                ("ALTER TABLE s.c ADD CONSTRAINT c_id CHECK (id >= 2)", ""),
                ("SELECT * FROM s.p WHERE id = 1 ORDER BY id", "1|p1"),
                ("SELECT id, n FROM s.p WHERE id < 2 ORDER BY id", "1|p1"),
                ("SELECT id, n FROM s.p WHERE id >= 2 ORDER BY id", "2|c2;3|g3"),
                ("SELECT id, n FROM s.p AS x WHERE x.id IN (1, 3) ORDER BY id", "1|p1;3|g3"),
                ("SELECT id, n FROM s.p WHERE id IS NULL", ""),
                ("SELECT id, n FROM s.p WHERE id = 1 OR id = 3 ORDER BY id", "1|p1;3|g3"),
                ("SELECT count(*) FROM s.c WHERE id = 1", "0"),
            ],
            &[
                ("ALTER TABLE s.g ADD CONSTRAINT g_z CHECK (z > 1000) NOT VALID", ""),
                ("SELECT id, z FROM s.c WHERE z = 30", "3|30"),
                ("ALTER TABLE s.p ADD CONSTRAINT p_n CHECK (n IN ('p1', 'c2', 'g3', 'x'))", ""),
                ("SELECT id FROM s.p WHERE n = 'zz'", ""),
                ("SELECT id FROM s.p WHERE n = 'c2'", "2"),
                ("SELECT id FROM s.p WHERE id IS NULL", ""),
            ],
            &[
                ("CREATE TABLE s.e (a int, b text) PARTITION BY RANGE ((a + 1))", ""),
                ("CREATE TABLE s.e1 PARTITION OF s.e FOR VALUES FROM (0) TO (10)", ""),
                ("CREATE TABLE s.e2 PARTITION OF s.e FOR VALUES FROM (10) TO (20)", ""),
                ("INSERT INTO s.e VALUES (1, 'one'), (14, 'fourteen'), (9, 'nine')", ""),
                ("SELECT * FROM s.e WHERE a + 1 = 15", "14|fourteen"),
                ("SELECT * FROM s.e WHERE (a + 1) < 10 ORDER BY a", "1|one"),
                ("SELECT * FROM s.e AS y WHERE y.a + 1 >= 10 ORDER BY a", "9|nine;14|fourteen"),
                ("SELECT * FROM s.e WHERE a = 14", "14|fourteen"),
                ("SELECT * FROM s.e WHERE a + 1 IN (2, 15) ORDER BY a", "1|one;14|fourteen"),
            ],
            &[
                ("CREATE TABLE s.k (a int, b text) PARTITION BY LIST (lower(b))", ""),
                ("CREATE TABLE s.k1 PARTITION OF s.k FOR VALUES IN ('x')", ""),
                ("CREATE TABLE s.k2 PARTITION OF s.k FOR VALUES IN ('y')", ""),
                ("CREATE TABLE s.kd PARTITION OF s.k DEFAULT", ""),
                ("INSERT INTO s.k VALUES (1, 'X'), (2, 'y'), (3, 'Z')", ""),
                ("SELECT * FROM s.k WHERE lower(b) = 'y'", "2|y"),
                ("SELECT * FROM s.k WHERE lower(b) = 'z'", "3|Z"),
                ("SELECT * FROM s.k WHERE lower(b) IS NULL", ""),
                ("SELECT * FROM s.k WHERE pg_catalog.lower(b) = 'x'", "1|X"),
            ],
            &[
                ("SELECT count(*), sum(id) FROM s.q WHERE d > '2026-01-10'", "3|9"),
                ("SELECT count(*), sum(id) FROM s.q WHERE d > '2026-01-10' AND v <> 'b'", "2|7"),
                ("SELECT id FROM s.q AS x(i, dd) JOIN s.q1 ON x.i = q1.id WHERE dd > '2026-01-10'", "2"),
                ("SELECT i FROM s.q AS x(i, d) WHERE d BETWEEN '2026-01-10' AND '2026-03-01' ORDER BY i", "2;3"),
                ("SELECT d FROM s.q AS x(d, i) WHERE d > 3 ORDER BY d", "4;5"),
                ("SELECT h.k, q.id FROM s.h LEFT JOIN s.q ON q.id = h.k WHERE q.d > '2026-01-10' ORDER BY 1", "2|2;3|3;4|4"),
                ("SELECT h.k, q.id FROM s.h LEFT JOIN s.q ON q.id = h.k WHERE q.d IS NULL ORDER BY 1", ""),
                ("SELECT h.k, l.b FROM s.h LEFT JOIN s.l ON l.b = h.k WHERE l.a IS NULL ORDER BY 1", "3|3"),
                ("SELECT h.k FROM s.l RIGHT JOIN s.h ON l.b = h.k WHERE l.a IS NULL ORDER BY 1", "3"),
                ("SELECT h.k, l.b FROM s.h JOIN s.l ON l.b = h.k WHERE l.a IS NULL ORDER BY 1", "3|3"),
                ("SELECT id FROM s.q FULL JOIN (VALUES (2), (9)) AS w(id) USING (id) WHERE id > 1 ORDER BY 1", "2;3;4;5;9"),
                ("SELECT k FROM s.h WHERE k BETWEEN 2 AND 3 ORDER BY k", "2;3"),
                ("SELECT id, n FROM s.p WHERE id > 1 AND n <> 'g3'", "2|c2"),
                ("SELECT sum(id) FROM s.q WHERE d > '2026-01-10' GROUP BY v > 'b' ORDER BY 1", "2;7"),
            ],
        ],
    );
    // Pages: each read by a snail opened afresh, as many as the table left open read alone takes.
    let path = written("excluded-pages", WALKED);
    let mut w = Snail::open_writing(&path).unwrap();
    let evens: Vec<String> = (0..500).map(|i| (2 * i).to_string()).collect();
    for sql in [
        "INSERT INTO s.c SELECT g, 'c' || g, 2 * (g % 500) FROM generate_series(2, 15000) g".to_string(),
        "INSERT INTO s.g SELECT g, 'g' || g, 2 * (g % 500), g FROM generate_series(15001, 30000) g".to_string(),
        format!("ALTER TABLE s.c ADD CONSTRAINT c_z CHECK (z IN ({}))", evens.join(", ")),
        "CREATE TABLE s.e (a int, b text) PARTITION BY RANGE ((a + 1))".to_string(),
        "CREATE TABLE s.e1 PARTITION OF s.e FOR VALUES FROM (0) TO (15000)".to_string(),
        "CREATE TABLE s.e2 PARTITION OF s.e FOR VALUES FROM (15000) TO (40000)".to_string(),
        "INSERT INTO s.e SELECT g, 'b' || g FROM generate_series(0, 29999) g".to_string(),
    ] {
        rows(&mut w, &sql);
    }
    drop(w);
    let read = |sql: &str| {
        let mut w = Snail::open(&path).unwrap();
        let (b, round) = w.ask(sql, None).unwrap_or_else(|e| panic!("{sql}: {e}"));
        (joined(&w, &b).join(";"), round.column_pages_read)
    };
    for (sql, alone, pg) in [
        ("SELECT id, n FROM s.c WHERE z = 15", "SELECT id, n FROM ONLY s.c AS c WHERE z = 15", ""),
        ("SELECT * FROM s.e WHERE a + 1 = 20000", "SELECT * FROM ONLY s.e2 AS e WHERE a + 1 = 20000", "19999|b19999"),
    ] {
        let (answer, pages) = read(sql);
        assert_eq!(answer, pg, "{sql}");
        assert_eq!(read(alone), (answer, pages), "{sql}");
    }
}

#[cfg(feature = "standalone")]
#[test]
fn a_foreign_key_is_inherited_only_from_a_partitioned_table_as_18_6_holds_it() {
    let ddl = "CREATE SCHEMA s; \
         CREATE TABLE s.p (id int PRIMARY KEY, b int, UNIQUE (id, b)); \
         CREATE TABLE s.z (id int REFERENCES s.p, b int); \
         CREATE TABLE s.zz (id int, b int, FOREIGN KEY (id, b) REFERENCES s.p (id, b) MATCH FULL); \
         CREATE TABLE s.c () INHERITS (s.z); \
         CREATE TABLE s.pt (id int REFERENCES s.p) PARTITION BY RANGE (id); \
         CREATE TABLE s.pt1 PARTITION OF s.pt FOR VALUES FROM (0) TO (10);";
    let mut w = Snail::open_writing(&written("fk-noinherit", ddl)).unwrap();
    rows(&mut w, "CREATE TABLE s.pt2 (id int)");
    rows(&mut w, "ALTER TABLE s.pt ATTACH PARTITION s.pt2 FOR VALUES FROM (10) TO (20)");
    assert_eq!(
        rows(
            &mut w,
            "SELECT conrelid::regclass::text, conname, connoinherit, conislocal, coninhcount FROM pg_constraint \
             WHERE contype = 'f' AND connamespace = 's'::regnamespace ORDER BY 1, 2"
        ),
        [
            "s.pt|pt_id_fkey|f|t|0",
            "s.pt1|pt_id_fkey|f|f|1",
            "s.pt2|pt_id_fkey|f|f|1",
            "s.z|z_id_fkey|t|t|0",
            "s.zz|zz_id_b_fkey|t|t|0",
        ]
    );
}

/// A partition attached, or under a foreign key added, holding a foreign key equal to its
/// partitioned table's: 18.6 takes its own as that one, under its own name.
#[cfg(feature = "standalone")]
#[test]
fn a_partition_holding_an_equal_foreign_key_keeps_its_own_as_18_6_takes_it() {
    let path = written(
        "taken-fk",
        "CREATE SCHEMA s; CREATE TABLE s.p (id int PRIMARY KEY); \
         CREATE TABLE s.pt (id int REFERENCES s.p) PARTITION BY RANGE (id);",
    );
    let mut w = Snail::open_writing(&path).unwrap();
    for sql in [
        "INSERT INTO s.p VALUES (1), (15), (25)",
        "CREATE TABLE s.pt3 (id int REFERENCES s.p)",
        "ALTER TABLE s.pt ATTACH PARTITION s.pt3 FOR VALUES FROM (20) TO (30)",
        "CREATE TABLE s.pt4 (id int CONSTRAINT own4 REFERENCES s.p ON DELETE CASCADE)",
        "ALTER TABLE s.pt ATTACH PARTITION s.pt4 FOR VALUES FROM (30) TO (40)",
        "CREATE TABLE s.pt5 (id int, CONSTRAINT a5 FOREIGN KEY (id) REFERENCES s.p NOT ENFORCED)",
        "CREATE TABLE s.pt6 (id int, CONSTRAINT b6 FOREIGN KEY (id) REFERENCES s.p DEFERRABLE, \
         CONSTRAINT c6 FOREIGN KEY (id) REFERENCES s.p, CONSTRAINT a6 FOREIGN KEY (id) REFERENCES s.p)",
        "ALTER TABLE s.pt ATTACH PARTITION s.pt6 FOR VALUES FROM (50) TO (60)",
    ] {
        rows(&mut w, sql);
    }
    let constraints = "SELECT conrelid::regclass::text, conname, conislocal, coninhcount, connoinherit, \
         condeferrable, (SELECT conname FROM pg_constraint x WHERE x.oid = c.conparentid) FROM pg_constraint c \
         WHERE contype = 'f' AND connamespace = 's'::regnamespace ORDER BY 1, 2";
    assert_eq!(
        rows(&mut w, constraints),
        [
            "s.pt|pt_id_fkey|t|0|f|f|",
            "s.pt3|pt3_id_fkey|f|1|t|f|pt_id_fkey",
            "s.pt4|own4|t|0|t|f|",
            "s.pt4|pt_id_fkey|f|1|f|f|pt_id_fkey",
            "s.pt5|a5|t|0|t|f|",
            "s.pt6|a6|f|1|t|f|pt_id_fkey",
            "s.pt6|b6|t|0|t|t|",
            "s.pt6|c6|t|0|t|f|",
        ]
    );
    rows(&mut w, "INSERT INTO s.pt VALUES (25)");
    for (sql, code, words) in [
        (
            "ALTER TABLE s.pt ATTACH PARTITION s.pt5 FOR VALUES FROM (40) TO (50)",
            "42P17",
            "constraint \"pt_id_fkey\" enforceability conflicts with constraint \"a5\" on relation \"pt5\"",
        ),
        (
            "INSERT INTO s.pt VALUES (26)",
            "23503",
            "insert or update on table \"pt3\" violates foreign key constraint \"pt3_id_fkey\"\nDETAIL:  Key \
             (id)=(26) is not present in table \"p\".",
        ),
        (
            "ALTER TABLE s.pt3 DROP CONSTRAINT pt3_id_fkey",
            "42P16",
            "cannot drop inherited constraint \"pt3_id_fkey\" of relation \"pt3\"",
        ),
        (
            "ALTER TABLE s.pt3 ALTER CONSTRAINT pt3_id_fkey DEFERRABLE",
            "55000",
            "cannot alter constraint \"pt3_id_fkey\" on relation \"pt3\"\nDETAIL:  Constraint \"pt3_id_fkey\" \
             is derived from constraint \"pt_id_fkey\" of relation \"pt\".\nHINT:  You may alter the \
             constraint it derives from instead.",
        ),
    ] {
        assert_eq!(refused(&mut w, sql), (Some(code), words.to_string()), "{sql}");
    }
    rows(&mut w, "ALTER TABLE s.pt ALTER CONSTRAINT pt_id_fkey DEFERRABLE");
    assert_eq!(
        rows(
            &mut w,
            "SELECT conname, condeferrable FROM pg_constraint WHERE conrelid IN ('s.pt'::regclass, \
             's.pt3'::regclass, 's.pt6'::regclass) AND contype = 'f' ORDER BY 1"
        ),
        ["a6|t", "b6|t", "c6|f", "pt3_id_fkey|t", "pt_id_fkey|t"]
    );
    rows(&mut w, "ALTER TABLE s.pt DETACH PARTITION s.pt3");
    assert_eq!(
        rows(
            &mut w,
            "SELECT conname, conislocal, coninhcount, connoinherit FROM pg_constraint \
             WHERE contype = 'f' AND conrelid = 's.pt3'::regclass"
        ),
        ["pt3_id_fkey|t|0|t"]
    );
    rows(&mut w, "ALTER TABLE s.pt ATTACH PARTITION s.pt3 FOR VALUES FROM (20) TO (30)");
    rows(&mut w, "ALTER TABLE s.pt DROP CONSTRAINT pt_id_fkey");
    assert_eq!(
        rows(
            &mut w,
            "SELECT conrelid::regclass::text, conname FROM pg_constraint \
             WHERE contype = 'f' AND connamespace = 's'::regnamespace ORDER BY 1, 2"
        ),
        ["s.pt4|own4", "s.pt5|a5", "s.pt6|b6", "s.pt6|c6"]
    );
    // A foreign key added on the partitioned table takes a partition's equal one, checking its
    // rows where it was NOT VALID.
    for sql in [
        "CREATE TABLE s.q (id int, v int) PARTITION BY RANGE (id)",
        "CREATE TABLE s.q1 (id int, v int)",
        "INSERT INTO s.q1 VALUES (1, 99)",
        "ALTER TABLE s.q1 ADD CONSTRAINT q1_own FOREIGN KEY (v) REFERENCES s.p NOT VALID",
        "ALTER TABLE s.q ATTACH PARTITION s.q1 FOR VALUES FROM (0) TO (10)",
    ] {
        rows(&mut w, sql);
    }
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.q ADD CONSTRAINT q_v FOREIGN KEY (v) REFERENCES s.p"),
        (
            Some("23503"),
            "insert or update on table \"q1\" violates foreign key constraint \"q1_own\"\nDETAIL:  Key \
             (v)=(99) is not present in table \"p\"."
                .to_string()
        )
    );
    rows(&mut w, "DELETE FROM s.q1");
    rows(&mut w, "ALTER TABLE s.q ADD CONSTRAINT q_v FOREIGN KEY (v) REFERENCES s.p");
    assert_eq!(
        rows(
            &mut w,
            "SELECT conrelid::regclass::text, conname, conislocal, coninhcount, convalidated, \
             (SELECT conname FROM pg_constraint x WHERE x.oid = c.conparentid) FROM pg_constraint c \
             WHERE contype = 'f' AND conrelid IN ('s.q'::regclass, 's.q1'::regclass) ORDER BY 1, 2"
        ),
        ["s.q|q_v|t|0|t|", "s.q1|q1_own|f|1|t|q_v"]
    );
    // A key added takes a partition's equal one; a partition made under it keeps its own
    // beside the one it is given.
    rows(&mut w, "ALTER TABLE s.pt ADD FOREIGN KEY (id) REFERENCES s.p");
    assert_eq!(
        rows(
            &mut w,
            "SELECT conrelid::regclass::text, conname, conislocal, coninhcount FROM pg_constraint \
             WHERE contype = 'f' AND conrelid::regclass::text LIKE 's.pt%' ORDER BY 1, 2"
        ),
        [
            "s.pt|pt_id_fkey|t|0",
            "s.pt3|pt_id_fkey|f|1",
            "s.pt4|own4|t|0",
            "s.pt4|pt_id_fkey|f|1",
            "s.pt5|a5|t|0",
            "s.pt6|b6|t|0",
            "s.pt6|c6|f|1",
        ]
    );
    rows(
        &mut w,
        "CREATE TABLE s.pt7 PARTITION OF s.pt (CONSTRAINT x7 FOREIGN KEY (id) REFERENCES s.p) \
         FOR VALUES FROM (70) TO (80)",
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT conname, conislocal, coninhcount FROM pg_constraint \
             WHERE contype = 'f' AND conrelid = 's.pt7'::regclass ORDER BY 1"
        ),
        ["pt_id_fkey|f|1", "x7|t|0"]
    );
}

// A partition's foreign key made from its partitioned table's stays that one's through a rename of
// either, in either order: each keeps its own name, and a row is refused under the partition's.
#[cfg(feature = "standalone")]
#[test]
fn a_partition_s_foreign_key_stays_its_partitioned_table_s_through_a_rename_as_18_6_s_does() {
    let path = written(
        "renamed-fk",
        "CREATE SCHEMA s; CREATE TABLE s.r (id integer PRIMARY KEY); \
         CREATE TABLE s.pt (id integer, rid integer, CONSTRAINT pt_rid_fkey FOREIGN KEY (rid) \
           REFERENCES s.r (id)) PARTITION BY RANGE (id); \
         CREATE TABLE s.p1 PARTITION OF s.pt FOR VALUES FROM (0) TO (100);",
    );
    let mut w = Snail::open_writing(&path).unwrap();
    for sql in [
        "CREATE TABLE s.p2 (id integer, rid integer, CONSTRAINT own2 FOREIGN KEY (rid) REFERENCES s.r (id))",
        "ALTER TABLE s.pt ATTACH PARTITION s.p2 FOR VALUES FROM (100) TO (200)",
        "INSERT INTO s.r VALUES (1), (2)",
        "INSERT INTO s.pt VALUES (5, 1), (150, 2)",
    ] {
        rows(&mut w, sql);
    }
    let linked = "SELECT c.relname, k.conname, p.conname, k.conislocal, k.coninhcount FROM pg_constraint k \
         JOIN pg_class c ON c.oid = k.conrelid LEFT JOIN pg_constraint p ON p.oid = k.conparentid \
         WHERE k.contype = 'f' AND c.relnamespace = 's'::regnamespace ORDER BY 1, 2";
    // Renamed on the partition alone, it stays the partitioned table's.
    rows(&mut w, "ALTER TABLE s.p1 RENAME CONSTRAINT pt_rid_fkey TO p1_r");
    assert_eq!(
        rows(&mut w, linked),
        ["p1|p1_r|pt_rid_fkey|f|1", "p2|own2|pt_rid_fkey|f|1", "pt|pt_rid_fkey||t|0"]
    );
    rows(&mut w, "ALTER TABLE s.pt RENAME CONSTRAINT pt_rid_fkey TO pt_r");
    assert_eq!(
        rows(&mut w, linked),
        ["p1|p1_r|pt_r|f|1", "p2|own2|pt_r|f|1", "pt|pt_r||t|0"]
    );
    for (sql, words) in [
        (
            "INSERT INTO s.pt VALUES (6, 9)",
            "insert or update on table \"p1\" violates foreign key constraint \"p1_r\"\nDETAIL:  \
             Key (rid)=(9) is not present in table \"r\".",
        ),
        (
            "INSERT INTO s.pt VALUES (160, 9)",
            "insert or update on table \"p2\" violates foreign key constraint \"own2\"\nDETAIL:  \
             Key (rid)=(9) is not present in table \"r\".",
        ),
        ("ALTER TABLE s.p1 DROP CONSTRAINT p1_r", "cannot drop inherited constraint \"p1_r\" of relation \"p1\""),
        ("ALTER TABLE s.p2 DROP CONSTRAINT own2", "cannot drop inherited constraint \"own2\" of relation \"p2\""),
    ] {
        assert_eq!(refused(&mut w, sql).1, words, "{sql}");
    }
    rows(&mut w, "ALTER TABLE s.pt ALTER CONSTRAINT pt_r DEFERRABLE INITIALLY DEFERRED");
    assert_eq!(
        rows(
            &mut w,
            "SELECT c.relname, k.conname, k.condeferrable, k.condeferred FROM pg_constraint k \
             JOIN pg_class c ON c.oid = k.conrelid WHERE k.contype = 'f' \
             AND c.relnamespace = 's'::regnamespace ORDER BY 1, 2"
        ),
        ["p1|p1_r|t|t", "p2|own2|t|t", "pt|pt_r|t|t"]
    );
    rows(&mut w, "ALTER TABLE s.pt DETACH PARTITION s.p2");
    assert_eq!(
        rows(&mut w, linked),
        ["p1|p1_r|pt_r|f|1", "p2|own2||t|0", "pt|pt_r||t|0"]
    );
    rows(&mut w, "ALTER TABLE s.pt DROP CONSTRAINT pt_r");
    assert_eq!(rows(&mut w, linked), ["p2|own2||t|0"]);
}

// A partition's own foreign key of its partitioned table's key's name stays its own: that key is
// made on it under a name chosen beside it, linked to it, and a rename of it reaches only the one
// linked.
#[cfg(feature = "standalone")]
#[test]
fn a_partition_s_own_foreign_key_of_its_partitioned_table_s_key_s_name_stays_its_own_as_18_6_s_does() {
    // As 18.6 answered each on 28818 (2026-12-08, `tmp/p33x/r3.sql`).
    let path = written(
        "own-fk-named",
        "CREATE SCHEMA s; CREATE TABLE s.r (id integer PRIMARY KEY); \
         CREATE TABLE s.pt (id integer NOT NULL, rid integer, rid2 integer, CONSTRAINT pt_rid_fkey \
           FOREIGN KEY (rid) REFERENCES s.r (id)) PARTITION BY RANGE (id); \
         CREATE TABLE s.p1 PARTITION OF s.pt FOR VALUES FROM (0) TO (100);",
    );
    let mut w = Snail::open_writing(&path).unwrap();
    for sql in [
        "CREATE TABLE s.p2 (id integer NOT NULL, rid integer, rid2 integer, CONSTRAINT pt_rid_fkey \
         FOREIGN KEY (rid2) REFERENCES s.r (id))",
        "CREATE TABLE s.p3 (id integer NOT NULL, rid integer, rid2 integer, CONSTRAINT own3 \
         FOREIGN KEY (rid) REFERENCES s.r (id))",
        "INSERT INTO s.r VALUES (1), (2)",
        "ALTER TABLE s.pt ATTACH PARTITION s.p2 FOR VALUES FROM (100) TO (200)",
        "ALTER TABLE s.pt ATTACH PARTITION s.p3 FOR VALUES FROM (200) TO (300)",
    ] {
        rows(&mut w, sql);
    }
    let linked = "SELECT c.relname, k.conname, p.conname, k.conislocal, k.coninhcount, k.connoinherit, \
         pg_get_constraintdef(k.oid) FROM pg_constraint k JOIN pg_class c ON c.oid = k.conrelid \
         LEFT JOIN pg_constraint p ON p.oid = k.conparentid \
         WHERE k.contype = 'f' AND c.relnamespace = 's'::regnamespace ORDER BY 1, 2";
    assert_eq!(
        rows(&mut w, linked),
        [
            "p1|pt_rid_fkey|pt_rid_fkey|f|1|f|FOREIGN KEY (rid) REFERENCES s.r(id)",
            "p2|pt_rid_fkey||t|0|t|FOREIGN KEY (rid2) REFERENCES s.r(id)",
            "p2|pt_rid_fkey_1|pt_rid_fkey|f|1|f|FOREIGN KEY (rid) REFERENCES s.r(id)",
            "p3|own3|pt_rid_fkey|f|1|t|FOREIGN KEY (rid) REFERENCES s.r(id)",
            "pt|pt_rid_fkey||t|0|f|FOREIGN KEY (rid) REFERENCES s.r(id)",
        ]
    );
    rows(&mut w, "ALTER TABLE s.pt RENAME CONSTRAINT pt_rid_fkey TO pt_r");
    assert_eq!(
        rows(&mut w, linked),
        [
            "p1|pt_rid_fkey|pt_r|f|1|f|FOREIGN KEY (rid) REFERENCES s.r(id)",
            "p2|pt_rid_fkey||t|0|t|FOREIGN KEY (rid2) REFERENCES s.r(id)",
            "p2|pt_rid_fkey_1|pt_r|f|1|f|FOREIGN KEY (rid) REFERENCES s.r(id)",
            "p3|own3|pt_r|f|1|t|FOREIGN KEY (rid) REFERENCES s.r(id)",
            "pt|pt_r||t|0|f|FOREIGN KEY (rid) REFERENCES s.r(id)",
        ]
    );
    for (sql, words) in [
        (
            "INSERT INTO s.p2 VALUES (150, 9, 1)",
            "insert or update on table \"p2\" violates foreign key constraint \"pt_rid_fkey_1\"\nDETAIL:  \
             Key (rid)=(9) is not present in table \"r\".",
        ),
        (
            "INSERT INTO s.p2 VALUES (151, 1, 9)",
            "insert or update on table \"p2\" violates foreign key constraint \"pt_rid_fkey\"\nDETAIL:  \
             Key (rid2)=(9) is not present in table \"r\".",
        ),
        (
            "ALTER TABLE s.p2 DROP CONSTRAINT pt_rid_fkey_1",
            "cannot drop inherited constraint \"pt_rid_fkey_1\" of relation \"p2\"",
        ),
    ] {
        assert_eq!(refused(&mut w, sql).1, words, "{sql}");
    }
    rows(&mut w, "ALTER TABLE s.p2 DROP CONSTRAINT pt_rid_fkey");
    rows(&mut w, "INSERT INTO s.p2 VALUES (152, 1, 9)");
    rows(&mut w, "ALTER TABLE s.pt DROP CONSTRAINT pt_r");
    assert_eq!(rows(&mut w, linked), Vec::<String>::new());
}

// A key a partitioned table's foreign key holds, deleted or updated on the referenced side, is
// refused naming the foreign key at the top of the hierarchy and its table, whichever partition
// holds the row and under whatever name; a partition detached names its own.
#[cfg(feature = "standalone")]
#[test]
fn a_referenced_key_s_refusal_names_the_partitioned_table_s_foreign_key_as_18_6_s_does() {
    // As 18.6 answered each on 28818 (2026-12-07, `tmp/p33u/w340b.sql`).
    let path = written(
        "referenced-fk",
        "CREATE SCHEMA s; CREATE TABLE s.r (id integer PRIMARY KEY, k integer UNIQUE); \
         CREATE TABLE s.pt (id integer, rid integer, CONSTRAINT pt_rid_fkey FOREIGN KEY (rid) \
           REFERENCES s.r (id)) PARTITION BY RANGE (id); \
         CREATE TABLE s.p1 PARTITION OF s.pt FOR VALUES FROM (0) TO (100); \
         CREATE TABLE s.p3 PARTITION OF s.pt FOR VALUES FROM (200) TO (300) PARTITION BY RANGE (id); \
         CREATE TABLE s.p31 PARTITION OF s.p3 FOR VALUES FROM (200) TO (300); \
         CREATE TABLE s.q (id integer, rk integer, CONSTRAINT q_rk FOREIGN KEY (rk) REFERENCES s.r (k) \
           ON DELETE RESTRICT ON UPDATE RESTRICT) PARTITION BY LIST (id); \
         CREATE TABLE s.q1 PARTITION OF s.q FOR VALUES IN (1);",
    );
    let mut w = Snail::open_writing(&path).unwrap();
    for sql in [
        "CREATE TABLE s.p2 (id integer, rid integer, CONSTRAINT own2 FOREIGN KEY (rid) REFERENCES s.r (id))",
        "ALTER TABLE s.pt ATTACH PARTITION s.p2 FOR VALUES FROM (100) TO (200)",
        "INSERT INTO s.r VALUES (1, 11), (2, 12), (3, 13), (4, 14), (5, 15)",
        "INSERT INTO s.pt VALUES (5, 1), (150, 2), (250, 3)",
        "INSERT INTO s.q VALUES (1, 14)",
    ] {
        rows(&mut w, sql);
    }
    let still = |key: &str, id: u8, table: &str| {
        format!(
            "update or delete on table \"r\" violates foreign key constraint \"{key}\" on table \
             \"{table}\"\nDETAIL:  Key (id)=({id}) is still referenced from table \"{table}\"."
        )
    };
    let restricted = "update or delete on table \"r\" violates RESTRICT setting of foreign key \
         constraint \"q_rk\" on table \"q\"\nDETAIL:  Key (k)=(14) is referenced from table \"q\".";
    for (sql, words) in [
        ("DELETE FROM s.r WHERE id = 1", still("pt_rid_fkey", 1, "pt")),
        ("DELETE FROM s.r WHERE id = 2", still("pt_rid_fkey", 2, "pt")),
        ("DELETE FROM s.r WHERE id = 3", still("pt_rid_fkey", 3, "pt")),
        ("UPDATE s.r SET id = 30 WHERE id = 3", still("pt_rid_fkey", 3, "pt")),
        ("DELETE FROM s.r WHERE id = 4", restricted.to_string()),
        ("UPDATE s.r SET k = 40 WHERE id = 4", restricted.to_string()),
    ] {
        assert_eq!(refused(&mut w, sql).1, words, "{sql}");
    }
    rows(&mut w, "ALTER TABLE s.pt RENAME CONSTRAINT pt_rid_fkey TO pt_r");
    assert_eq!(refused(&mut w, "DELETE FROM s.r WHERE id = 3").1, still("pt_r", 3, "pt"));
    rows(&mut w, "ALTER TABLE s.pt DETACH PARTITION s.p2");
    assert_eq!(refused(&mut w, "DELETE FROM s.r WHERE id = 2").1, still("own2", 2, "p2"));
    rows(&mut w, "DELETE FROM s.r WHERE id = 5");
}

// A partition's foreign key made from its partitioned table's stays inherited once the partition
// is detached, and once it is attached under another whose key it is taken as; one the partition
// held of its own and took as that one stays not.
#[cfg(feature = "standalone")]
#[test]
fn a_detached_partition_s_foreign_key_made_from_its_partitioned_table_s_stays_inherited_as_18_6_s_does() {
    // As 18.6 answered each on 28818 (2026-12-08, `tmp/p33y/w346.sql`).
    let path = written(
        "detached-fk",
        "CREATE SCHEMA s; CREATE TABLE s.r (id integer PRIMARY KEY); \
         CREATE TABLE s.pt (id integer NOT NULL, rid integer, CONSTRAINT pt_rid_fkey \
           FOREIGN KEY (rid) REFERENCES s.r (id)) PARTITION BY RANGE (id); \
         CREATE TABLE s.p1 PARTITION OF s.pt FOR VALUES FROM (0) TO (100); \
         CREATE TABLE s.p2 (id integer NOT NULL, rid integer, CONSTRAINT p2_own \
           FOREIGN KEY (rid) REFERENCES s.r (id)); \
         CREATE TABLE s.p3 (id integer NOT NULL, rid integer);",
    );
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "ALTER TABLE s.pt ATTACH PARTITION s.p2 FOR VALUES FROM (100) TO (200)");
    rows(&mut w, "ALTER TABLE s.pt ATTACH PARTITION s.p3 FOR VALUES FROM (200) TO (300)");
    let keys = "SELECT c.relname, k.conname, k.conislocal, k.coninhcount, k.connoinherit \
         FROM pg_constraint k JOIN pg_class c ON c.oid = k.conrelid \
         WHERE k.contype = 'f' AND c.relname <> 'pt' ORDER BY 1, 2";
    assert_eq!(
        rows(&mut w, keys),
        ["p1|pt_rid_fkey|f|1|f", "p2|p2_own|f|1|t", "p3|pt_rid_fkey|f|1|f"]
    );
    for p in ["p1", "p2", "p3"] {
        rows(&mut w, &format!("ALTER TABLE s.pt DETACH PARTITION s.{p}"));
    }
    assert_eq!(
        rows(&mut w, keys),
        ["p1|pt_rid_fkey|t|0|f", "p2|p2_own|t|0|t", "p3|pt_rid_fkey|t|0|f"]
    );
    for sql in [
        "CREATE TABLE s.pu (id integer NOT NULL, rid integer, CONSTRAINT pu_rid_fkey \
         FOREIGN KEY (rid) REFERENCES s.r (id)) PARTITION BY RANGE (id)",
        "ALTER TABLE s.pu ATTACH PARTITION s.p1 FOR VALUES FROM (0) TO (100)",
        "ALTER TABLE s.pu DETACH PARTITION s.p1",
    ] {
        rows(&mut w, sql);
    }
    let p1 = "SELECT c.relname, k.conname, k.conislocal, k.coninhcount, k.connoinherit \
         FROM pg_constraint k JOIN pg_class c ON c.oid = k.conrelid \
         WHERE k.contype = 'f' AND c.relname = 'p1' ORDER BY 1, 2";
    assert_eq!(rows(&mut w, p1), ["p1|pt_rid_fkey|t|0|f"]);
}

#[cfg(feature = "standalone")]
#[test]
fn alter_column_changes_an_identity_and_a_generation_as_18_6_s_does() {
    // As 18.6 answered on 28818 (2026-12-08, `line7/tmp/p33y/r526.pg`, `r3.pg`, `r3b.pg`): an
    // identity's kind, its sequence's options and RESTART changed by ALTER COLUMN, the identity and
    // its sequence dropped; a stored generation's expression changed and each row's value computed
    // again, a virtual one's read so; a generation dropped leaving the stored values; each on a
    // plain table and through a partitioned one.
    let first = |(code, e): (Option<&'static str>, String)| (code, e.lines().next().unwrap_or_default().to_string());
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.t (id int GENERATED ALWAYS AS IDENTITY, v int, \
         g int GENERATED ALWAYS AS (v * 2) STORED, h int GENERATED ALWAYS AS (v + 1), PRIMARY KEY (id));";
    let mut w = Snail::open_writing(&written("identity-forms", ddl)).unwrap();
    let all = "SELECT id, v, g, h FROM s.t ORDER BY id";
    let seq = "SELECT seqstart, seqincrement, seqmax, seqmin, seqcache, seqcycle FROM pg_sequence \
         WHERE seqrelid = 's.t_id_seq'::regclass";
    rows(&mut w, "INSERT INTO s.t (v) VALUES (1), (2)");
    rows(&mut w, "ALTER TABLE s.t ALTER COLUMN id SET GENERATED BY DEFAULT");
    rows(&mut w, "INSERT INTO s.t (id, v) VALUES (10, 3)");
    rows(&mut w, "ALTER TABLE s.t ALTER COLUMN id RESTART WITH 50");
    rows(&mut w, "INSERT INTO s.t (v) VALUES (4)");
    rows(&mut w, "ALTER TABLE s.t ALTER COLUMN id SET INCREMENT BY 5");
    rows(&mut w, "INSERT INTO s.t (v) VALUES (5)");
    rows(&mut w, "ALTER TABLE s.t ALTER COLUMN id RESTART");
    assert_eq!(
        refused(&mut w, "INSERT INTO s.t (v) VALUES (6)"),
        (
            Some("23505"),
            "duplicate key value violates unique constraint \"t_pkey\"\nDETAIL:  Key (id)=(1) already exists."
                .to_string()
        )
    );
    rows(&mut w, "ALTER TABLE s.t ALTER COLUMN id SET MAXVALUE 1000 SET MINVALUE -5 SET START WITH 100 SET CACHE 3 SET CYCLE");
    assert_eq!(rows(&mut w, seq), ["100|5|1000|-5|3|t"]);
    rows(&mut w, "ALTER TABLE s.t ALTER COLUMN id SET INCREMENT BY 2 RESTART WITH 200 SET NO CYCLE");
    rows(&mut w, "INSERT INTO s.t (v) VALUES (7)");
    assert_eq!(rows(&mut w, seq), ["100|2|1000|-5|3|f"]);
    rows(&mut w, "ALTER TABLE s.t ALTER COLUMN id SET GENERATED ALWAYS SET INCREMENT BY 1");
    // 18.6 gives its DETAIL and HINT on lines of their own; the snail one line (O255).
    assert_eq!(first(refused(&mut w, "INSERT INTO s.t (id, v) VALUES (1, 8)")).0, Some("428C9"));
    assert_eq!(
        rows(&mut w, "SELECT attname, attidentity FROM pg_attribute WHERE attrelid = 's.t'::regclass AND attname = 'id'"),
        ["id|a"]
    );
    for sql in ["ALTER TABLE s.t ALTER COLUMN v SET GENERATED ALWAYS", "ALTER TABLE s.t ALTER COLUMN v RESTART"] {
        assert_eq!(
            refused(&mut w, sql),
            (Some("55000"), "column \"v\" of relation \"t\" is not an identity column".to_string()),
            "{sql}"
        );
    }
    rows(&mut w, "ALTER TABLE s.t ALTER COLUMN g SET EXPRESSION AS (v * 3)");
    assert_eq!(rows(&mut w, all), ["1|1|3|2", "2|2|6|3", "10|3|9|4", "50|4|12|5", "55|5|15|6", "200|7|21|8"]);
    rows(&mut w, "ALTER TABLE s.t ALTER COLUMN h SET EXPRESSION AS (v + 100)");
    let held = ["1|1|3|101", "2|2|6|102", "10|3|9|103", "50|4|12|104", "55|5|15|105", "200|7|21|107"];
    assert_eq!(rows(&mut w, all), held);
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.t ALTER COLUMN v SET EXPRESSION AS (1)"),
        (Some("55000"), "column \"v\" of relation \"t\" is not a generated column".to_string())
    );
    rows(&mut w, "ALTER TABLE s.t ALTER COLUMN g DROP EXPRESSION");
    assert_eq!(first(refused(&mut w, "INSERT INTO s.t (id, v, g) VALUES (999, 1, 7)")).0, Some("428C9"));
    assert_eq!(rows(&mut w, all), held);
    assert_eq!(
        rows(
            &mut w,
            "SELECT attname, attgenerated, pg_get_expr(d.adbin, d.adrelid) FROM pg_attribute a LEFT JOIN \
             pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum WHERE a.attrelid = 's.t'::regclass \
             AND a.attnum > 0 ORDER BY a.attnum"
        ),
        ["id||", "v||", "g||", "h|v|(v + 100)"]
    );
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.t ALTER COLUMN g DROP EXPRESSION"),
        (Some("55000"), "column \"g\" of relation \"t\" is not a generated column".to_string())
    );
    assert_eq!(
        noticed(&mut w, "ALTER TABLE s.t ALTER COLUMN g DROP EXPRESSION IF EXISTS"),
        ["NOTICE:  column \"g\" of relation \"t\" is not a generated column, skipping"]
    );
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.t ALTER COLUMN h DROP EXPRESSION"),
        (
            Some("0A000"),
            "ALTER TABLE / DROP EXPRESSION is not supported for virtual generated columns\nDETAIL:  \
             Column \"h\" of relation \"t\" is a virtual generated column."
                .to_string()
        )
    );
    rows(&mut w, "ALTER TABLE s.t ALTER COLUMN id DROP IDENTITY");
    assert_eq!(rows(&mut w, "SELECT count(*) FROM pg_class WHERE relname = 't_id_seq'"), ["0"]);
    assert_eq!(
        refused(&mut w, "INSERT INTO s.t (v) VALUES (9)"),
        (Some("23502"), "null value in column \"id\" of relation \"t\" violates not-null constraint\nDETAIL:  Failing row contains (null, 9, null, virtual).".to_string())
    );
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.t ALTER COLUMN id DROP IDENTITY"),
        (Some("55000"), "column \"id\" of relation \"t\" is not an identity column".to_string())
    );
    assert_eq!(
        noticed(&mut w, "ALTER TABLE s.t ALTER COLUMN id DROP IDENTITY IF EXISTS"),
        ["NOTICE:  column \"id\" of relation \"t\" is not an identity column, skipping"]
    );
    rows(&mut w, "ALTER TABLE s.t ALTER COLUMN id ADD GENERATED BY DEFAULT AS IDENTITY (START WITH 7)");
    rows(&mut w, "INSERT INTO s.t (v) VALUES (10)");
    assert_eq!(
        rows(&mut w, all),
        ["1|1|3|101", "2|2|6|102", "7|10||110", "10|3|9|103", "50|4|12|104", "55|5|15|105", "200|7|21|107"]
    );

    // Through a partitioned table, every partition sharing its identity's sequence and its
    // generation; through an inheritance parent, the identity its own.
    let ddl = format!("{DDL} CREATE TABLE s.k (id int PRIMARY KEY);");
    let mut w = Snail::open_writing(&written("identity-forms-through", &ddl)).unwrap();
    let held = "SELECT tableoid::regclass, id, i FROM s.q ORDER BY id";
    rows(&mut w, "INSERT INTO s.q (id, d, v) VALUES (1, '2026-01-05', 'a'), (2, '2026-03-01', 'b'), (3, '2025-01-01', 'c')");
    rows(&mut w, "ALTER TABLE s.q ADD COLUMN i int GENERATED ALWAYS AS IDENTITY");
    assert_eq!(rows(&mut w, held), ["s.q1|1|1", "s.q2|2|2", "s.qd|3|3"]);
    rows(&mut w, "ALTER TABLE s.q ALTER COLUMN i SET GENERATED BY DEFAULT");
    rows(&mut w, "ALTER TABLE s.q ALTER COLUMN i RESTART WITH 50");
    assert_eq!(
        rows(&mut w, "SELECT c.relname, a.attidentity FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid WHERE c.relname LIKE 'q%' AND a.attname = 'i' ORDER BY 1"),
        ["q|d", "q1|d", "q2|d", "qd|d"]
    );
    rows(&mut w, "INSERT INTO s.q (id, d, v) VALUES (4, '2026-01-06', 'd'), (5, '2026-04-01', 'e')");
    rows(&mut w, "ALTER TABLE s.q ALTER COLUMN i SET INCREMENT BY 10");
    rows(&mut w, "INSERT INTO s.q (id, d, v) VALUES (6, '2026-01-07', 'f')");
    assert_eq!(
        rows(&mut w, held),
        ["s.q1|1|1", "s.q2|2|2", "s.qd|3|3", "s.q1|4|50", "s.q2|5|51", "s.q1|6|61"]
    );
    rows(&mut w, "ALTER TABLE s.q ALTER COLUMN i DROP IDENTITY");
    assert_eq!(
        rows(&mut w, "SELECT c.relname, a.attidentity FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid WHERE c.relname LIKE 'q%' AND a.attname = 'i' ORDER BY 1"),
        ["q|", "q1|", "q2|", "qd|"]
    );
    assert_eq!(
        rows(&mut w, "SELECT count(*) FROM pg_class WHERE relkind = 'S' AND relnamespace = 's'::regnamespace"),
        ["0"]
    );
    let made = "SELECT tableoid::regclass, id, g FROM s.q ORDER BY id";
    rows(&mut w, "ALTER TABLE s.q ADD COLUMN g int GENERATED ALWAYS AS (id * 2) STORED");
    rows(&mut w, "ALTER TABLE s.q1 ALTER COLUMN g SET EXPRESSION AS (id * 4)");
    assert_eq!(
        rows(&mut w, made),
        ["s.q1|1|4", "s.q2|2|4", "s.qd|3|6", "s.q1|4|16", "s.q2|5|10", "s.q1|6|24"]
    );
    rows(&mut w, "ALTER TABLE s.q ALTER COLUMN g SET EXPRESSION AS (id * 5)");
    let five = ["s.q1|1|5", "s.q2|2|10", "s.qd|3|15", "s.q1|4|20", "s.q2|5|25", "s.q1|6|30"];
    assert_eq!(rows(&mut w, made), five);
    assert_eq!(
        rows(&mut w, "SELECT c.relname, pg_get_expr(d.adbin, d.adrelid) FROM pg_attrdef d JOIN pg_class c ON c.oid = d.adrelid JOIN pg_attribute a ON a.attrelid = d.adrelid AND a.attnum = d.adnum WHERE a.attname = 'g' ORDER BY 1"),
        ["q|(id * 5)", "q1|(id * 5)", "q2|(id * 5)", "qd|(id * 5)"]
    );
    rows(&mut w, "ALTER TABLE s.q ALTER COLUMN g DROP EXPRESSION");
    assert_eq!(
        rows(&mut w, "SELECT c.relname, a.attgenerated FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid WHERE c.relname LIKE 'q%' AND a.attname = 'g' ORDER BY 1"),
        ["q|", "q1|", "q2|", "qd|"]
    );
    assert_eq!(rows(&mut w, made), five);
    rows(&mut w, "ALTER TABLE s.p ALTER COLUMN id ADD GENERATED BY DEFAULT AS IDENTITY");
    assert_eq!(
        rows(&mut w, "SELECT c.relname, a.attidentity FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid WHERE c.relname IN ('p','c') AND a.attname = 'id' ORDER BY 1"),
        ["c|", "p|d"]
    );
    rows(&mut w, "ALTER TABLE s.p ALTER COLUMN id DROP IDENTITY");
    rows(&mut w, "ALTER TABLE s.p ADD COLUMN g int GENERATED ALWAYS AS (id * 2) STORED");
    rows(&mut w, "ALTER TABLE s.p ALTER COLUMN g SET EXPRESSION AS (id * 7)");
    assert_eq!(
        rows(&mut w, "SELECT c.relname, pg_get_expr(d.adbin, d.adrelid) FROM pg_attrdef d JOIN pg_class c ON c.oid = d.adrelid JOIN pg_attribute a ON a.attrelid = d.adrelid AND a.attnum = d.adnum WHERE a.attname = 'g' AND c.relname IN ('p','c') ORDER BY 1"),
        ["c|(id * 7)", "p|(id * 7)"]
    );
    rows(&mut w, "ALTER TABLE s.p ALTER COLUMN g DROP EXPRESSION");
    assert_eq!(
        rows(&mut w, "SELECT c.relname, a.attgenerated FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid WHERE c.relname IN ('p','c') AND a.attname = 'g' ORDER BY 1"),
        ["c|", "p|"]
    );
}

#[cfg(feature = "standalone")]
#[test]
fn add_constraint_not_null_is_taken_under_its_name_as_18_6_s_does() {
    // As 18.6 answered on 28818 (2026-12-08, `line7/tmp/p33y/r527.pg`, `r527b.pg`): a NOT NULL
    // added under a name or none, refused where a row holds a NULL, where the column holds one under
    // another name or of another NO INHERIT; through a partitioned table and an inheritance parent
    // every table under it taking it inherited; NO INHERIT refused on a partitioned table and kept
    // on the parent alone.
    let ddl = "CREATE SCHEMA s; \
         CREATE TABLE s.t (id int, v text, w int NOT NULL); \
         CREATE TABLE s.q (id int, v text) PARTITION BY RANGE (id); \
         CREATE TABLE s.q1 PARTITION OF s.q FOR VALUES FROM (0) TO (10); \
         CREATE TABLE s.q2 PARTITION OF s.q FOR VALUES FROM (10) TO (20) PARTITION BY RANGE (id); \
         CREATE TABLE s.q21 PARTITION OF s.q2 FOR VALUES FROM (10) TO (15); \
         CREATE TABLE s.p (id int, v text); \
         CREATE TABLE s.c (z int) INHERITS (s.p);";
    let mut w = Snail::open_writing(&written("not-null-added", ddl)).unwrap();
    let nn = |like: &str| {
        format!(
            "SELECT c.relname, k.conname, k.conislocal, k.coninhcount, k.connoinherit FROM pg_constraint k \
             JOIN pg_class c ON c.oid = k.conrelid WHERE k.contype = 'n' AND {like} ORDER BY 1, 2"
        )
    };
    rows(&mut w, "INSERT INTO s.t VALUES (1, 'a', 1), (2, NULL, 2)");
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.t ADD CONSTRAINT t_v_nn NOT NULL v"),
        (Some("23502"), "column \"v\" of relation \"t\" contains null values".to_string())
    );
    rows(&mut w, "DELETE FROM s.t WHERE v IS NULL");
    rows(&mut w, "ALTER TABLE s.t ADD CONSTRAINT t_v_nn NOT NULL v");
    rows(&mut w, "ALTER TABLE s.t ADD CONSTRAINT t_id NOT NULL id NO INHERIT");
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.t ADD CONSTRAINT other NOT NULL w"),
        (
            Some("55000"),
            "cannot create not-null constraint \"other\" on column \"w\" of table \"t\"\nDETAIL:  A \
             not-null constraint named \"t_w_not_null\" already exists for this column."
                .to_string()
        )
    );
    rows(&mut w, "ALTER TABLE s.t ADD NOT NULL w");
    assert_eq!(
        rows(
            &mut w,
            "SELECT conname, contype, conislocal, coninhcount, connoinherit, pg_get_constraintdef(oid) \
             FROM pg_constraint WHERE conrelid = 's.t'::regclass ORDER BY 1"
        ),
        ["t_id|n|t|0|t|NOT NULL id NO INHERIT", "t_v_nn|n|t|0|f|NOT NULL v", "t_w_not_null|n|t|0|f|NOT NULL w"]
    );
    assert_eq!(
        refused(&mut w, "INSERT INTO s.t VALUES (3, NULL, 3)"),
        (Some("23502"), "null value in column \"v\" of relation \"t\" violates not-null constraint\nDETAIL:  Failing row contains (3, null, 3).".to_string())
    );
    rows(&mut w, "ALTER TABLE s.q ADD CONSTRAINT q_nn NOT NULL v");
    assert_eq!(
        rows(&mut w, &nn("c.relname LIKE 'q%'")),
        ["q|q_nn|t|0|f", "q1|q_nn|f|1|f", "q2|q_nn|f|1|f", "q21|q_nn|f|1|f"]
    );
    rows(&mut w, "ALTER TABLE s.p ADD CONSTRAINT p_nn NOT NULL v");
    assert_eq!(rows(&mut w, &nn("c.relname IN ('p', 'c')")), ["c|p_nn|f|1|f", "p|p_nn|t|0|f"]);
    assert_eq!(
        refused(&mut w, "INSERT INTO s.c VALUES (1, NULL, 1)"),
        (Some("23502"), "null value in column \"v\" of relation \"c\" violates not-null constraint\nDETAIL:  Failing row contains (1, null, 1).".to_string())
    );
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.c DROP CONSTRAINT p_nn"),
        (Some("42P16"), "cannot drop inherited constraint \"p_nn\" of relation \"c\"".to_string())
    );
    rows(&mut w, "ALTER TABLE s.p DROP CONSTRAINT p_nn");
    assert_eq!(rows(&mut w, &nn("c.relname IN ('p', 'c')")), Vec::<String>::new());
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.t ADD CONSTRAINT t_v_nn NOT NULL id"),
        (
            Some("55000"),
            "cannot change NO INHERIT status of NOT NULL constraint \"t_id\" on relation \"t\"\nHINT:  You \
             might need to make the existing constraint inheritable using ALTER TABLE ... ALTER CONSTRAINT \
             ... INHERIT."
                .to_string()
        )
    );
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.t ADD CONSTRAINT t_z NOT NULL zz"),
        (Some("42703"), "column \"zz\" of relation \"t\" does not exist".to_string())
    );
    // NO INHERIT, and a NOT NULL a table under the parent holds already.
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.q ADD CONSTRAINT q_ni NOT NULL id NO INHERIT"),
        (Some("0A000"), "not-null constraints on partitioned tables cannot be NO INHERIT".to_string())
    );
    rows(&mut w, "ALTER TABLE s.p ADD CONSTRAINT p_nn NOT NULL v NO INHERIT");
    assert_eq!(rows(&mut w, &nn("c.relname IN ('p', 'c')")), ["p|p_nn|t|0|t"]);
    rows(&mut w, "INSERT INTO s.c VALUES (1, NULL, 1)");
    for sql in ["ALTER TABLE ONLY s.p ADD CONSTRAINT p_n2 NOT NULL id", "ALTER TABLE ONLY s.q ADD CONSTRAINT q_n2 NOT NULL id"] {
        assert_eq!(
            refused(&mut w, sql),
            (Some("42P16"), "constraint must be added to child tables too".to_string()),
            "{sql}"
        );
    }
}
