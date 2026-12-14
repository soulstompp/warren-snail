//! ALTER TYPE's ADD, DROP, ALTER and RENAME ATTRIBUTE of a composite, as 18.6 takes them: the
//! composite's pg_attribute rows with each dropped attribute's number kept, a table's rows of the
//! type holding the fields as they now stand, and each refusal in 18.6's words. Every expected row,
//! notice and code was given by 18.6 after the same statements. Two snails in one process each read
//! their own row types, a function over one following its table or type as it changes.
#![cfg(feature = "standalone")]

mod weather;

use warren_snail::catalog::Catalog;
use warren_snail::read::Snail;
use weather::tmp;

/// A snail of release 18 written from a DDL, holding no rows.
fn written(name: &str, ddl: &str) -> std::path::PathBuf {
    let path = tmp(&format!("composites-{name}.snail"));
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
fn rows(w: &mut Snail, sql: &str) -> Vec<String> {
    let done = w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    done.answer.map(|b| joined(&*w, &b)).unwrap_or_default()
}

/// A statement's notices, run in the session.
fn noticed(w: &mut Snail, sql: &str) -> Vec<String> {
    w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).notices
}

/// A statement's refusal: its SQLSTATE and its words.
fn refused(w: &mut Snail, sql: &str) -> (Option<&'static str>, String) {
    let e = w.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
    (e.sqlstate(), e.to_string())
}

const DDL: &str = "CREATE SCHEMA s; \
     CREATE TYPE s.ty AS (x int, y text); \
     CREATE TYPE s.tz AS (a int); \
     CREATE TABLE s.t (id int PRIMARY KEY, z s.tz); \
     CREATE VIEW s.vy AS SELECT (NULL::s.ty).x AS x;";

#[test]
fn a_composite_s_attributes_are_added_dropped_retyped_and_renamed_as_18_6_does() {
    let path = written("altered", DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    for s in [
        "ALTER TYPE s.ty ADD ATTRIBUTE z numeric(5,2)",
        "ALTER TYPE s.ty DROP ATTRIBUTE y",
        "ALTER TYPE s.ty ALTER ATTRIBUTE z TYPE numeric(7,2)",
        "ALTER TYPE s.ty RENAME ATTRIBUTE z TO zz",
        "ALTER TYPE s.ty ADD ATTRIBUTE q int, DROP ATTRIBUTE zz",
    ] {
        rows(&mut w, s);
    }
    assert_eq!(
        rows(
            &mut w,
            "SELECT c.relname, c.relnatts, a.attname, a.attnum, format_type(a.atttypid, a.atttypmod), \
             a.attisdropped, a.attlen, a.attalign, a.attcollation FROM pg_attribute a \
             JOIN pg_class c ON c.oid = a.attrelid WHERE c.relname IN ('ty', 'tz') ORDER BY 1, 4"
        ),
        [
            "ty|4|x|1|integer|f|4|i|0",
            "ty|4|........pg.dropped.2........|2|-|t|-1|i|100",
            "ty|4|........pg.dropped.3........|3|-|t|-1|i|0",
            "ty|4|q|4|integer|f|4|i|0",
            "tz|1|a|1|integer|f|4|i|0",
        ]
    );
    // A table's column of the type holding no rows takes its fields as they now stand.
    rows(&mut w, "ALTER TYPE s.tz ADD ATTRIBUTE b text");
    rows(&mut w, "ALTER TYPE s.tz ADD ATTRIBUTE c int");
    rows(&mut w, "ALTER TYPE s.tz DROP ATTRIBUTE a");
    rows(&mut w, "ALTER TYPE s.tz RENAME ATTRIBUTE b TO bb");
    rows(&mut w, "INSERT INTO s.t VALUES (1, ROW('six', NULL))");
    assert_eq!(rows(&mut w, "SELECT *, (z).bb FROM s.t"), ["1|(six,)|six"]);
    // Holding rows, each row's fields followed by their numbers, as 18.6 follows them.
    rows(&mut w, "ALTER TYPE s.tz ADD ATTRIBUTE d int");
    assert_eq!(rows(&mut w, "SELECT *, (z).bb, (z).d FROM s.t"), ["1|(six,,)|six|"]);
    let asked: &[(&str, &str, &str)] = &[
        ("ALTER TYPE s.tz ALTER ATTRIBUTE c TYPE bigint", "0A000", "cannot alter type \"tz\" because column \"t.z\" uses it"),
        ("ALTER TYPE s.ty ADD ATTRIBUTE q int", "42701", "column \"q\" of relation \"ty\" already exists"),
        ("ALTER TYPE s.ty DROP ATTRIBUTE nosuch", "42703", "column \"nosuch\" of relation \"ty\" does not exist"),
        ("ALTER TYPE s.ty RENAME ATTRIBUTE nosuch TO r", "42703", "column \"nosuch\" does not exist"),
        ("ALTER TYPE s.ty RENAME ATTRIBUTE x TO q", "42701", "column \"q\" of relation \"ty\" already exists"),
        ("ALTER TYPE s.ty ADD ATTRIBUTE r s.ty", "42P16", "composite type s.ty cannot be made a member of itself"),
        ("ALTER TYPE s.ty ADD ATTRIBUTE r s.ty[]", "42P16", "composite type s.ty cannot be made a member of itself"),
        ("ALTER TYPE s.t ADD ATTRIBUTE r int", "42809", "\"t\" is not a composite type"),
        ("ALTER TYPE s.nosuch ADD ATTRIBUTE r int", "42P01", "relation \"s.nosuch\" does not exist"),
    ];
    for (sql, code, words) in asked {
        let (c, e) = refused(&mut w, sql);
        assert_eq!((c, e.as_str()), (Some(*code), *words), "{sql}");
    }
    let (_, e) = refused(&mut w, "ALTER TYPE s.ty ADD ATTRIBUTE r nosuch");
    assert!(e.contains("nosuch"), "{e}");
    assert_eq!(
        noticed(&mut w, "ALTER TYPE s.ty DROP ATTRIBUTE IF EXISTS nosuch"),
        ["NOTICE:  column \"nosuch\" of relation \"ty\" does not exist, skipping"]
    );
    let (_, e) = refused(&mut w, "ALTER TYPE s.ty DROP ATTRIBUTE x");
    assert_eq!(
        e,
        "cannot drop column x of composite type s.ty because other objects depend on it\nDETAIL:  \
         view s.vy depends on column x of composite type s.ty\nHINT:  Use DROP ... CASCADE to drop \
         the dependent objects too."
    );
    assert_eq!(
        noticed(&mut w, "ALTER TYPE s.ty DROP ATTRIBUTE x CASCADE"),
        ["NOTICE:  drop cascades to view s.vy"]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = 's' ORDER BY 1"
        ),
        ["t", "t_pkey", "ty", "tz"]
    );
}

#[test]
fn each_snail_s_row_types_are_its_own_and_follow_its_tables_as_18_6_s_do() {
    let a = written(
        "own-a",
        "CREATE SCHEMA s; CREATE TABLE s.u (a int, b text); CREATE TYPE s.c AS (x int);",
    );
    let b = written(
        "own-b",
        "CREATE SCHEMA s; CREATE TABLE s.u (b text, a int); CREATE TYPE s.c AS (x text, y int);",
    );
    let mut wa = Snail::open_writing(&a).unwrap();
    let mut wb = Snail::open_writing(&b).unwrap();
    rows(&mut wa, "INSERT INTO s.u VALUES (1, 'a'), (2, 'b')");
    rows(&mut wb, "INSERT INTO s.u VALUES ('a', 1), ('b', 2)");
    rows(
        &mut wa,
        "CREATE FUNCTION s.f(s.u) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT $1.a * 10'",
    );
    rows(
        &mut wb,
        "CREATE FUNCTION s.f(s.u) RETURNS text IMMUTABLE LANGUAGE sql AS 'SELECT $1.b || $1.a'",
    );
    for _ in 0..2 {
        assert_eq!(rows(&mut wa, "SELECT s.f(u) FROM s.u ORDER BY 1"), ["10", "20"]);
        assert_eq!(rows(&mut wb, "SELECT s.f(u) FROM s.u ORDER BY 1"), ["a1", "b2"]);
        assert_eq!(rows(&mut wa, "SELECT (ROW(3)::s.c).x"), ["3"]);
        assert_eq!(rows(&mut wb, "SELECT (ROW('q', 3)::s.c).x"), ["q"]);
        rows(&mut wa, "ALTER TABLE s.u ADD COLUMN c int");
        rows(&mut wb, "ALTER TABLE s.u ADD COLUMN c int");
        assert_eq!(rows(&mut wa, "SELECT s.f(u) FROM s.u ORDER BY 1"), ["10", "20"]);
        assert_eq!(rows(&mut wb, "SELECT s.f(u) FROM s.u ORDER BY 1"), ["a1", "b2"]);
        rows(&mut wa, "ALTER TABLE s.u DROP COLUMN c");
        rows(&mut wb, "ALTER TABLE s.u DROP COLUMN c");
    }
    rows(&mut wa, "ALTER TABLE s.u ADD COLUMN c int");
    rows(&mut wa, "ALTER TABLE s.u RENAME TO uu");
    assert_eq!(rows(&mut wa, "SELECT s.f(uu) FROM s.uu ORDER BY 1"), ["10", "20"]);
    rows(&mut wa, "ALTER TABLE s.uu DROP COLUMN c");
    assert_eq!(rows(&mut wa, "SELECT s.f(uu) FROM s.uu ORDER BY 1"), ["10", "20"]);
    let args = "SELECT proargtypes::regtype[]::text FROM pg_proc WHERE proname = ";
    assert_eq!(rows(&mut wa, &format!("{args}'f'")), ["[0:0]={s.uu}"]);
    rows(
        &mut wa,
        "CREATE FUNCTION s.g(s.c) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT $1.x'",
    );
    rows(&mut wa, "ALTER TYPE s.c ADD ATTRIBUTE y text");
    assert_eq!(rows(&mut wa, "SELECT s.g(ROW(3, 'q')::s.c)"), ["3"]);
    assert_eq!(rows(&mut wa, &format!("{args}'g'")), ["[0:0]={s.c}"]);
    rows(&mut wa, "CREATE UNIQUE INDEX u1 ON s.uu ((s.f(uu)))");
    rows(&mut wa, "ALTER TABLE s.uu ADD COLUMN d int");
    let (code, words) = refused(&mut wa, "INSERT INTO s.uu VALUES (1, 'z', NULL)");
    assert_eq!(code, Some("23505"));
    assert!(
        words.contains("duplicate key value violates unique constraint \"u1\"")
            && words.contains("Key (s.f(uu.*))=(10) already exists."),
        "{words}"
    );
    assert_eq!(rows(&mut wa, "SELECT a FROM s.uu WHERE s.f(uu) = 20"), ["2"]);
    rows(&mut wa, "ALTER TABLE s.uu RENAME TO u");
    assert_eq!(rows(&mut wa, "SELECT a FROM s.u WHERE s.f(u) = 20"), ["2"]);
    drop(wa);
    drop(wb);
    let mut wa = Snail::open_writing(&a).unwrap();
    let mut wb = Snail::open_writing(&b).unwrap();
    assert_eq!(rows(&mut wa, "SELECT s.f(u) FROM s.u ORDER BY 1"), ["10", "20"]);
    assert_eq!(rows(&mut wb, "SELECT s.f(u) FROM s.u ORDER BY 1"), ["a1", "b2"]);
    assert_eq!(rows(&mut wa, "SELECT s.g(ROW(3, 'q')::s.c)"), ["3"]);
    assert_eq!(rows(&mut wb, "SELECT (ROW('q', 3)::s.c).x"), ["q"]);
}

/// A composite a table's rows hold, alone, in an array and inside another composite: ADD and DROP
/// ATTRIBUTE carry each row's fields by their attribute numbers, a new one NULL; RENAME ATTRIBUTE
/// is followed by each view and body in SQL's own words, a quoted body read again at its call;
/// ALTER ATTRIBUTE … TYPE refused naming the array's column first, as 18.6's do
/// (`line7/tmp/p33o/i12.sql`, `i13.sql`).
#[test]
fn a_composite_s_attributes_change_under_rows_and_readers_as_18_6_s_do() {
    let mut w = Snail::open_writing(&written("under-rows", "CREATE SCHEMA s;")).unwrap();
    for sql in [
        "CREATE TYPE s.c AS (a int, b text)",
        "CREATE TABLE s.t (id int PRIMARY KEY, v s.c, w s.c[])",
        "INSERT INTO s.t VALUES (1, ROW(1, 'x'), ARRAY[ROW(2, 'y')::s.c]), (2, NULL, NULL), (3, ROW(NULL, 'z'), '{}')",
        "CREATE TABLE s.kv (v s.c PRIMARY KEY)",
        "INSERT INTO s.kv VALUES (ROW(2, 'b')), (ROW(1, 'c'))",
        "ALTER TYPE s.c ADD ATTRIBUTE d date",
    ] {
        rows(&mut w, sql);
    }
    let all = "SELECT * FROM s.t ORDER BY id";
    assert_eq!(rows(&mut w, all), ["1|(1,x,)|{\"(2,y,)\"}", "2||", "3|(,z,)|{}"]);
    assert_eq!(rows(&mut w, "SELECT (v).d, (v).b FROM s.t ORDER BY id"), ["|x", "|", "|z"]);
    assert_eq!(rows(&mut w, "SELECT * FROM s.kv ORDER BY v"), ["(1,c,)", "(2,b,)"]);
    rows(&mut w, "INSERT INTO s.t VALUES (4, ROW(4, 'q', '2026-01-01'), NULL)");
    rows(&mut w, "ALTER TYPE s.c DROP ATTRIBUTE a");
    assert_eq!(
        rows(&mut w, all),
        ["1|(x,)|{\"(y,)\"}", "2||", "3|(z,)|{}", "4|(q,2026-01-01)|"]
    );
    assert_eq!(rows(&mut w, "SELECT * FROM s.kv ORDER BY (v).b"), ["(b,)", "(c,)"]);
    rows(&mut w, "ALTER TYPE s.c ADD ATTRIBUTE a int");
    assert_eq!(
        rows(&mut w, all),
        ["1|(x,,)|{\"(y,,)\"}", "2||", "3|(z,,)|{}", "4|(q,2026-01-01,)|"]
    );
    assert_eq!(
        refused(&mut w, "ALTER TYPE s.c ALTER ATTRIBUTE b TYPE varchar"),
        (Some("0A000"), "cannot alter type \"c\" because column \"t.w\" uses it".to_string())
    );
    rows(&mut w, "CREATE TYPE s.o AS (ic s.c, n int)");
    rows(&mut w, "CREATE TABLE s.u (o s.o)");
    rows(&mut w, "INSERT INTO s.u VALUES (ROW(ROW('k', NULL, NULL), 5))");
    rows(&mut w, "ALTER TYPE s.c ADD ATTRIBUTE e int, DROP ATTRIBUTE d");
    assert_eq!(rows(&mut w, "SELECT * FROM s.u"), ["(\"(k,,)\",5)"]);
    assert_eq!(rows(&mut w, all), ["1|(x,,)|{\"(y,,)\"}", "2||", "3|(z,,)|{}", "4|(q,,)|"]);
    // RENAME ATTRIBUTE under rows and readers.
    for sql in [
        "CREATE TYPE s.r AS (a int, b text)",
        "CREATE TABLE s.rt (id int PRIMARY KEY, v s.r)",
        "INSERT INTO s.rt VALUES (1, ROW(1, 'x')), (2, ROW(2, 'y'))",
        "CREATE VIEW s.vw AS SELECT id, (v).b AS bv, (v).a FROM s.rt",
        "CREATE FUNCTION s.fa(x s.r) RETURNS text LANGUAGE sql BEGIN ATOMIC SELECT (x).b || '!'; END",
        "CREATE FUNCTION s.fq(x s.r) RETURNS text LANGUAGE sql AS $$ SELECT (x).b || '?' $$",
        "CREATE FUNCTION s.fs(x s.r) RETURNS text LANGUAGE sql STRICT AS $$ SELECT (x).b || '?' $$",
        "CREATE FUNCTION s.fv(x s.r) RETURNS text LANGUAGE sql VOLATILE AS $$ SELECT (x).b || '?' $$",
        "CREATE FUNCTION s.fd(x s.r) RETURNS text LANGUAGE sql SECURITY DEFINER AS $$ SELECT (x).b || '?' $$",
        "CREATE FUNCTION s.fw(x s.r) RETURNS text LANGUAGE sql SET work_mem = '8MB' AS $$ SELECT (x).b || '?' $$",
        "CREATE FUNCTION s.fe(x s.r) RETURNS SETOF text LANGUAGE sql AS $$ SELECT (x).b || '?' $$",
        "CREATE FUNCTION s.f2(x s.r) RETURNS text LANGUAGE sql AS $$ SELECT 'a'; SELECT (x).b || '?' $$",
        "CREATE FUNCTION s.fr(x s.r) RETURNS text LANGUAGE sql RETURN (x).b",
        "ALTER TYPE s.r RENAME ATTRIBUTE b TO bb",
    ] {
        rows(&mut w, sql);
    }
    assert_eq!(rows(&mut w, "SELECT * FROM s.vw ORDER BY id"), ["1|x|1", "2|y|2"]);
    assert_eq!(
        rows(&mut w, "SELECT pg_get_viewdef('s.vw'::regclass)"),
        [" SELECT id,\n    (v).bb AS bv,\n    (v).a AS a\n   FROM s.rt;"]
    );
    assert_eq!(rows(&mut w, "SELECT s.fa(v), s.fr(v) FROM s.rt ORDER BY id"), ["x!|x", "y!|y"]);
    assert_eq!(
        rows(&mut w, "SELECT pg_get_functiondef('s.fa'::regproc)"),
        ["CREATE OR REPLACE FUNCTION s.fa(x s.r)\n RETURNS text\n LANGUAGE sql\nBEGIN ATOMIC\n SELECT ((x).bb || '!'::text);\nEND\n"]
    );
    assert_eq!(
        rows(&mut w, "SELECT pg_get_functiondef('s.fr'::regproc)"),
        ["CREATE OR REPLACE FUNCTION s.fr(x s.r)\n RETURNS text\n LANGUAGE sql\nRETURN (x).bb\n"]
    );
    // A SQL function whose body no longer reads, refused at its call in 18.6's words and code,
    // with its CONTEXT: while inlining it where 18.6 inlines it, else at the statement it stands at
    // (`line7/tmp/p33y/o220.pg`, `o220b.pg`).
    let asked = [
        ("SELECT s.fq(v) FROM s.rt ORDER BY id", "fq", "during inlining"),
        ("SELECT s.fs(v) FROM s.rt ORDER BY id", "fs", "during inlining"),
        ("SELECT s.fv(v) FROM s.rt ORDER BY id", "fv", "during inlining"),
        ("SELECT s.fq(ROW(1, 'z')::s.r)", "fq", "during inlining"),
        ("SELECT s.fd(v) FROM s.rt ORDER BY id", "fd", "statement 1"),
        ("SELECT s.fw(v) FROM s.rt ORDER BY id", "fw", "statement 1"),
        ("SELECT s.fe(v) FROM s.rt ORDER BY id", "fe", "statement 1"),
        ("SELECT * FROM s.rt, s.fe(v) ORDER BY id", "fe", "statement 1"),
        ("SELECT s.f2(v) FROM s.rt ORDER BY id", "f2", "statement 2"),
    ];
    for (sql, name, stage) in asked {
        assert_eq!(
            refused(&mut w, sql),
            (
                Some("42703"),
                format!("column \"b\" not found in data type s.r\nCONTEXT:  SQL function \"{name}\" {stage}")
            ),
            "{sql}"
        );
    }
    assert_eq!(rows(&mut w, "SELECT * FROM s.rt ORDER BY id"), ["1|(1,x)", "2|(2,y)"]);
}

#[test]
fn a_row_is_compared_with_a_row_of_another_composite_type_as_18_6_compares_them() {
    // As 18.6 answered on 28818 (2026-12-06, `tmp/wrong34n/x5.probe`, `r543b.probe`, `r543c.probe`):
    // a row constructor beside a table's row, or two tables' rows, compared field by field until two
    // differ, a NULL after any value; refused at the first two fields of two types, or where every
    // field of the narrower is equal and the widths differ.
    let ddl = "CREATE SCHEMA s; CREATE TABLE s.p (id int PRIMARY KEY); \
               CREATE TABLE s.f (id int PRIMARY KEY, pid int, x int);";
    let mut w = Snail::open_writing(&written("records-compared", ddl)).unwrap();
    rows(&mut w, "SET search_path = s, public");
    rows(&mut w, "INSERT INTO p VALUES (1), (2)");
    rows(&mut w, "INSERT INTO f VALUES (1, 1, 0), (2, 2, 0)");
    for (sql, want) in [
        ("SELECT ROW(id, pid, x) = f FROM f ORDER BY id", vec!["t", "t"]),
        ("SELECT f = ROW(id, pid, x) FROM f ORDER BY id", vec!["t", "t"]),
        (
            "SELECT ROW(id, pid, x) <> f, ROW(id, pid, x) < f, ROW(id, pid, 1) > f, ROW(id, pid, x) IS DISTINCT FROM f FROM f ORDER BY id",
            vec!["f|f|t|f", "f|f|t|f"],
        ),
        ("SELECT ROW(1, 1, 0) = f FROM f ORDER BY id", vec!["t", "f"]),
        ("SELECT (1, 1, 0) = f, (2, 2, 0) = f FROM f ORDER BY id", vec!["t|f", "f|t"]),
        ("SELECT ROW(id) = p FROM p ORDER BY id", vec!["t", "t"]),
        ("SELECT f.id, p.id, f = p FROM f, p WHERE f.id <> p.id ORDER BY 1, 2", vec!["1|2|f", "2|1|f"]),
        ("SELECT ROW(9, 1, 'a') = f FROM f ORDER BY id", vec!["f", "f"]),
        (
            "SELECT ROW(1, NULL::int, 0) = f, ROW(1, 1, NULL::int) < f, ROW(1, 1, NULL::int) > f, ROW(1, 1, NULL::int) IS DISTINCT FROM f FROM f ORDER BY id",
            vec!["f|f|t|t", "f|t|f|t"],
        ),
        ("SELECT ROW(1, 1, 0) <= f, ROW(1, 1, 0) >= f, ROW(1, 1, 0) <> f FROM f ORDER BY id", vec!["t|t|f", "t|f|t"]),
        ("SELECT count(*) FROM f WHERE ROW(id, pid, x) = f", vec!["2"]),
        ("UPDATE f SET x = 7 WHERE id = 2 RETURNING ROW(old.id, old.pid, old.x) = old", vec!["t"]),
    ] {
        assert_eq!(rows(&mut w, sql), want, "{sql}");
    }
    let columns = "cannot compare record types with different numbers of columns";
    for (sql, want) in [
        ("SELECT f.id, p.id, f = p FROM f, p ORDER BY 1, 2", columns.to_string()),
        ("SELECT ROW(1, 1, 0, 4) = f FROM f ORDER BY id", columns.to_string()),
        ("SELECT ROW(1, 1) = f FROM f ORDER BY id", columns.to_string()),
        (
            "SELECT ROW(1, 1, 'a') = f FROM f ORDER BY id",
            "cannot compare dissimilar column types unknown and integer at record column 3".to_string(),
        ),
        (
            "SELECT ROW(1, 1, 0.5) = f FROM f ORDER BY id",
            "cannot compare dissimilar column types numeric and integer at record column 3".to_string(),
        ),
        (
            "SELECT ROW(1::smallint, 1, 0) = f FROM f ORDER BY id",
            "cannot compare dissimilar column types smallint and integer at record column 1".to_string(),
        ),
    ] {
        assert_eq!(refused(&mut w, sql), (Some("42804"), want), "{sql}");
    }
}
