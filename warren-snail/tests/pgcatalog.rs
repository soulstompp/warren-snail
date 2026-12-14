//! pg_catalog's tables as relations: the built-in rows of the file's release and the rows of the
//! file's own objects, in the columns that release defines; a column only a server fills refused
//! where a statement asks it, and a table only a server holds refused whole; the rows made from a
//! view's question, a function's body or a stored expression refused by its object's name where the
//! snail does not print it, never left out.

mod weather;

use arrow::array::{Array, StringArray};
use arrow::record_batch::RecordBatch;
use warren_snail::catalog::Catalog;
use warren_snail::read::{Snail, Snails};
use weather::{tmp, Session};

/// The DDL, a snail being one schema: `public`'s objects in one snail, `s`'s in another, and the
/// foreign key of `s.u` on `t` made in their session, which a round holding both makes.
const DDL: [&str; 2] = [
    "CREATE TABLE t (id bigint PRIMARY KEY, n text NOT NULL DEFAULT 'x', \
     v varchar(10), c numeric(8,2) CHECK (c > 0)); \
     CREATE TYPE mood AS ENUM ('sad', 'ok', 'glad'); \
     CREATE TABLE w (id serial PRIMARY KEY, m mood); \
     CREATE TABLE pg_class (id integer PRIMARY KEY); \
     CREATE INDEX t_n ON t (n);",
    "CREATE SCHEMA s; CREATE TABLE s.u (id bigint PRIMARY KEY, t_id bigint, k integer UNIQUE);",
];
#[cfg(feature = "standalone")]
const KEY: &str = "ALTER TABLE s.u ADD FOREIGN KEY (t_id) REFERENCES public.t (id)";

fn written(name: &str, release: u8) -> Snails {
    let snails = weather::opened_together(&weather::released_apart(name, &DDL, release));
    #[cfg(feature = "standalone")]
    let snails = {
        let mut snails = snails;
        snails.execute(KEY).unwrap();
        snails
    };
    snails
}

/// An answer's rows, each cell as text, the question casting every column to text.
fn rows(s: &mut impl weather::Session, q: &str) -> Vec<Vec<Option<String>>> {
    let (b, _) = s.asked(q).unwrap_or_else(|e| panic!("{q}: {}", e.0));
    text_rows(&b)
}

fn text_rows(b: &RecordBatch) -> Vec<Vec<Option<String>>> {
    let cols: Vec<&StringArray> = b
        .columns()
        .iter()
        .map(|a| a.as_any().downcast_ref::<StringArray>().expect("a text column"))
        .collect();
    (0..b.num_rows())
        .map(|r| cols.iter().map(|c| c.is_valid(r).then(|| c.value(r).to_string())).collect())
        .collect()
}

fn s(v: &[&str]) -> Vec<Option<String>> {
    v.iter().map(|x| Some(x.to_string())).collect()
}

#[test]
fn the_files_relations_and_their_columns_are_rows_of_pg_class_and_pg_attribute() {
    let mut snail = written("pgc-classes", 19);
    assert_eq!(
        rows(
            &mut snail,
            "SELECT relname::text, relkind::text, relnatts::text FROM pg_class \
             WHERE relnamespace IN ('public'::regnamespace, 's'::regnamespace) ORDER BY relname"
        ),
        [
            s(&["pg_class", "r", "1"]),
            s(&["pg_class_pkey", "i", "1"]),
            s(&["t", "r", "4"]),
            s(&["t_n", "i", "1"]),
            s(&["t_pkey", "i", "1"]),
            s(&["u", "r", "3"]),
            s(&["u_k_key", "i", "1"]),
            s(&["u_pkey", "i", "1"]),
            s(&["w", "r", "2"]),
            s(&["w_id_seq", "S", "3"]),
            s(&["w_pkey", "i", "1"]),
        ]
    );
    assert_eq!(
        rows(
            &mut snail,
            "SELECT attname::text, atttypid::regtype::text, atttypmod::text, attnotnull::text, \
             atthasdef::text FROM pg_attribute WHERE attrelid = 't'::regclass AND attnum > 0 \
             ORDER BY attnum"
        ),
        [
            s(&["id", "bigint", "-1", "true", "false"]),
            s(&["n", "text", "-1", "true", "true"]),
            s(&["v", "character varying", "14", "false", "false"]),
            s(&["c", "numeric", "524294", "false", "false"]),
        ]
    );
    // An enum's column is of the enum, its labels in their order.
    assert_eq!(
        rows(
            &mut snail,
            "SELECT atttypid::regtype::text FROM pg_attribute WHERE attrelid = 'w'::regclass \
             AND attname = 'm'"
        ),
        [s(&["mood"])]
    );
    assert_eq!(
        rows(
            &mut snail,
            "SELECT enumlabel::text FROM pg_enum WHERE enumtypid = 'mood'::regtype \
             ORDER BY enumsortorder"
        ),
        [s(&["sad"]), s(&["ok"]), s(&["glad"])]
    );
}

#[test]
fn the_files_constraints_indexes_and_sequences_are_their_catalogs_rows() {
    let mut snail = written("pgc-keys", 19);
    assert_eq!(
        rows(
            &mut snail,
            "SELECT conname::text, contype::text FROM pg_constraint \
             WHERE conrelid IN ('t'::regclass, 's.u'::regclass) ORDER BY conname"
        ),
        [
            s(&["t_c_check", "c"]),
            s(&["t_id_not_null", "n"]),
            s(&["t_n_not_null", "n"]),
            s(&["t_pkey", "p"]),
            s(&["u_id_not_null", "n"]),
            s(&["u_k_key", "u"]),
            s(&["u_pkey", "p"]),
        ]
        .into_iter()
        // The key across the snails, which only a session of a build that writes makes.
        .chain(cfg!(feature = "standalone").then(|| s(&["u_t_id_fkey", "f"])))
        .collect::<Vec<_>>()
    );
    assert_eq!(
        rows(
            &mut snail,
            "SELECT indexrelid::regclass::text, indisprimary::text, indkey::text FROM pg_index \
             WHERE indrelid = 't'::regclass ORDER BY 1"
        ),
        [s(&["t_n", "false", "2"]), s(&["t_pkey", "true", "1"])]
    );
    assert_eq!(
        rows(
            &mut snail,
            "SELECT seqtypid::regtype::text, seqstart::text, seqincrement::text FROM pg_sequence \
             WHERE seqrelid = 'w_id_seq'::regclass"
        ),
        [s(&["integer", "1", "1"])]
    );
}

#[test]
fn the_built_in_rows_are_the_files_releases() {
    // A file of 14 answers with 14's catalog, one of 19 with 19's: each its own count of types and
    // its own columns.
    let count = |release: u8| {
        let mut snail = written(&format!("pgc-release-{release}"), release);
        rows(
            &mut snail,
            "SELECT count(*)::text FROM pg_type WHERE typnamespace = 'pg_catalog'::regnamespace",
        )[0][0]
            .clone()
            .unwrap()
            .parse::<u32>()
            .unwrap()
    };
    let (fourteen, nineteen) = (count(14), count(19));
    assert!(fourteen > 400 && nineteen > fourteen, "{fourteen} {nineteen}");
    let mut snail = written("pgc-builtin", 19);
    assert_eq!(
        rows(
            &mut snail,
            "SELECT typname::text, typlen::text, typbyval::text FROM pg_type WHERE oid = 23"
        ),
        [s(&["int4", "4", "true"])]
    );
    assert_eq!(
        rows(&mut snail, "SELECT amname::text FROM pg_am WHERE oid = 403"),
        [s(&["btree"])]
    );
}

#[test]
fn pg_catalog_is_searched_before_the_files_own_names() {
    let mut snail = written("pgc-shadow", 19);
    // pg_class alone is the catalog's, though the file holds a table of that name.
    let catalog = rows(&mut snail, "SELECT count(*)::text FROM pg_class");
    assert!(catalog[0][0].as_deref().unwrap().parse::<u32>().unwrap() > 100);
}

#[test]
fn a_column_or_a_table_only_a_server_fills_is_refused_by_name() {
    let mut snail = written("pgc-refused", 19);
    for (q, word) in [
        ("SELECT relpages FROM pg_class", "relpages"),
        ("SELECT * FROM pg_namespace", "nspowner"),
        ("SELECT attmissingval FROM pg_attribute", "attmissingval"),
        ("SELECT rolname FROM pg_authid", "pg_authid"),
    ] {
        let e = snail.asked(q).unwrap_err();
        assert!(e.0.contains(word) && e.0.contains("server"), "{q}: {}", e.0);
    }
}

#[test]
fn several_snails_read_one_catalog_of_every_snails_objects() {
    let one = |name: &str, ddl: &str| {
        let path = tmp(&format!("pgc-several-{name}.snail"));
        let catalog = Catalog::parse(ddl).unwrap();
        warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18)
            .unwrap();
        path
    };
    let x_snail = one(
        "x",
        "CREATE SCHEMA x; CREATE TABLE x.t (id integer PRIMARY KEY, n integer); \
         CREATE TYPE x.mood AS ENUM ('a', 'b');",
    );
    let s_snail = one(
        "s",
        "CREATE SCHEMA s; CREATE TABLE s.keep (k integer PRIMARY KEY, r regclass, ty regtype); \
         CREATE VIEW s.v AS SELECT k, r FROM s.keep;",
    );
    let mut both = warren_snail::read::Snails::open(&[s_snail.as_path(), x_snail.as_path()]).unwrap();
    let mut rows = |q: &str| {
        let (b, _) = both.ask(q).unwrap_or_else(|e| panic!("{q}: {}", e.0));
        text_rows(&b)
    };
    // 18.6's answers, the two schemas in one database.
    assert_eq!(
        rows(
            "SELECT n.nspname::text, c.relname::text, c.relkind::text FROM pg_class c \
             JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname IN ('s', 'x') \
             ORDER BY 1, 2"
        ),
        [
            s(&["s", "keep", "r"]),
            s(&["s", "keep_pkey", "i"]),
            s(&["s", "v", "v"]),
            s(&["x", "t", "r"]),
            s(&["x", "t_pkey", "i"]),
        ]
    );
    assert_eq!(
        rows(
            "SELECT table_schema::text, table_name::text, table_type::text \
             FROM information_schema.tables WHERE table_schema IN ('s', 'x') ORDER BY 1, 2"
        ),
        [
            s(&["s", "keep", "BASE TABLE"]),
            s(&["s", "v", "VIEW"]),
            s(&["x", "t", "BASE TABLE"]),
        ]
    );
    assert_eq!(
        rows(
            "SELECT 'x.t'::regclass::text, 's.keep'::regclass::text, 'x.mood'::regtype::text, \
             ('x.t'::regclass = 's.keep'::regclass)::text, \
             (('x.t'::regclass::oid)::regclass)::text"
        ),
        [s(&["x.t", "s.keep", "x.mood", "false", "x.t"])]
    );
    assert_eq!(
        rows(
            "SELECT c.relname::text, a.attname::text FROM pg_attribute a \
             JOIN pg_class c ON c.oid = a.attrelid \
             WHERE c.oid IN ('x.t'::regclass, 's.keep'::regclass) AND a.attnum > 0 \
             ORDER BY 1, a.attnum"
        ),
        [
            s(&["keep", "k"]),
            s(&["keep", "r"]),
            s(&["keep", "ty"]),
            s(&["t", "id"]),
            s(&["t", "n"]),
        ]
    );
    assert_eq!(
        rows("SELECT pg_get_viewdef('s.v'::regclass)"),
        [s(&[" SELECT k,\n    r\n   FROM s.keep;"])]
    );
    assert_eq!(
        rows(
            "SELECT conname::text, conrelid::regclass::text FROM pg_constraint \
             WHERE connamespace IN ('s'::regnamespace, 'x'::regnamespace) ORDER BY 1"
        ),
        [
            s(&["keep_k_not_null", "s.keep"]),
            s(&["keep_pkey", "s.keep"]),
            s(&["t_id_not_null", "x.t"]),
            s(&["t_pkey", "x.t"]),
        ]
    );
    assert_eq!(
        rows("SELECT typname::text FROM pg_type WHERE typnamespace = 'x'::regnamespace ORDER BY 1"),
        [s(&["_mood"]), s(&["_t"]), s(&["mood"]), s(&["t"])]
    );
    assert_eq!(
        rows(
            "SELECT format_type('x.mood'::regtype, NULL), format_type('x.t'::regtype, -1)"
        ),
        [s(&["x.mood", "x.t"])]
    );
}

#[cfg(feature = "standalone")]
const GROUPED: &str = "CREATE SCHEMA dn; CREATE TABLE dn.a (id integer PRIMARY KEY, g integer, k integer); \
     CREATE VIEW dn.vd AS SELECT DISTINCT ON (g) g, id FROM dn.a ORDER BY g, id; \
     CREATE VIEW dn.vr AS SELECT count(*) FROM dn.a GROUP BY ROLLUP (g); \
     CREATE VIEW dn.vgr AS SELECT g, GROUPING(g) AS gr FROM dn.a GROUP BY id, ROLLUP (g); \
     CREATE VIEW dn.ve AS SELECT count(*) FROM dn.a GROUP BY ();";

#[cfg(feature = "standalone")]
#[test]
fn a_distinct_on_or_rollup_view_keeps_its_catalog_rows() {
    let path = tmp("pgc-grouped.snail");
    let catalog = Catalog::parse(GROUPED).unwrap();
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO dn.a VALUES (1, 1, 10), (2, 1, 20), (3, 2, 30), (4, 2, 40), (5, NULL, 50)")
        .unwrap();
    drop(w);
    let mut snail = Snail::open(&path).unwrap();
    // Every answer 18.6's after the same DDL.
    assert_eq!(
        rows(
            &mut snail,
            "SELECT attname::text, atttypid::regtype::text, attnum::text, attcollation::text \
             FROM pg_attribute WHERE attrelid = 'dn.vd'::regclass AND attnum > 0 ORDER BY attnum"
        ),
        [s(&["g", "integer", "1", "0"]), s(&["id", "integer", "2", "0"])]
    );
    assert_eq!(
        rows(
            &mut snail,
            "SELECT c.relname::text, a.attname::text, a.atttypid::regtype::text, a.attnum::text \
             FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid \
             WHERE c.relname IN ('vr', 'vgr', 've') AND a.attnum > 0 ORDER BY 1, a.attnum"
        ),
        [
            s(&["ve", "count", "bigint", "1"]),
            s(&["vgr", "g", "integer", "1"]),
            s(&["vgr", "gr", "integer", "2"]),
            s(&["vr", "count", "bigint", "1"]),
        ]
    );
    let rule = |view: &str| {
        format!(
            "SELECT refobjid::regclass::text, refobjsubid::text, deptype::text FROM pg_depend \
             WHERE classid = 'pg_rewrite'::regclass AND objid = \
             (SELECT oid FROM pg_rewrite WHERE ev_class = '{view}'::regclass) ORDER BY 1, 2"
        )
    };
    let on = |rel: &str, sub: &str, kind: &str| s(&[rel, sub, kind]);
    assert_eq!(
        rows(&mut snail, &rule("dn.vd")),
        [on("dn.a", "1", "n"), on("dn.a", "2", "n"), on("dn.vd", "0", "i")]
    );
    assert_eq!(
        rows(&mut snail, &rule("dn.vgr")),
        [on("dn.a", "1", "n"), on("dn.a", "2", "n"), on("dn.vgr", "0", "i")]
    );
    assert_eq!(
        rows(
            &mut snail,
            "SELECT column_name::text, data_type::text FROM information_schema.columns \
             WHERE table_name = 'vd' ORDER BY ordinal_position"
        ),
        [s(&["g", "integer"]), s(&["id", "integer"])]
    );
    assert_eq!(
        rows(&mut snail, "SELECT g::text, id::text FROM dn.vd"),
        [s(&["1", "1"]), s(&["2", "3"]), vec![None, Some("5".into())]]
    );
}

#[cfg(feature = "standalone")]
#[test]
fn a_view_the_snail_does_not_print_is_refused_by_name_never_left_out() {
    let path = tmp("pgc-unprinted.snail");
    let catalog = Catalog::parse(
        "CREATE SCHEMA dn; CREATE TABLE dn.a (id integer PRIMARY KEY, g integer, k integer); \
         CREATE TABLE dn.b (id integer PRIMARY KEY); \
         CREATE VIEW dn.vw AS SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY k) AS p FROM dn.a;",
    )
    .unwrap();
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    // A statement whose conditions keep the view's rows out by what they hold answers as 18.6
    // does: its own WHERE, another table's columns met by a join or a subquery, a view of
    // PostgreSQL's or a derived table under its reader's conditions.
    let mut snail = Snail::open(&path).unwrap();
    for (q, want) in [
        (
            "SELECT attname::text FROM pg_attribute WHERE attrelid = 'dn.a'::regclass AND attnum > 0 \
             ORDER BY attnum",
            vec![s(&["id"]), s(&["g"]), s(&["k"])],
        ),
        (
            "SELECT count(*)::text FROM pg_catalog.pg_attribute WHERE pg_attribute.attrelid IN \
             ('dn.a'::regclass, 'dn.b'::regclass) AND attnum > 0",
            vec![s(&["4"])],
        ),
        (
            "SELECT count(*)::text FROM pg_depend WHERE objid IN ('dn.a'::regclass, 'dn.a_pkey'::regclass)",
            vec![s(&["2"])],
        ),
        (
            "SELECT count(*)::text FROM pg_depend d WHERE d.objid = 'dn.b'::regclass AND d.deptype = 'n'",
            vec![s(&["1"])],
        ),
        (
            "SELECT a.attname::text FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid \
             WHERE c.relname = 'b' AND a.attnum > 0",
            vec![s(&["id"])],
        ),
        (
            "SELECT count(*)::text FROM information_schema.columns WHERE table_schema = 'dn' AND \
             table_name = 'a'",
            vec![s(&["3"])],
        ),
        (
            "SELECT t.table_name::text, t.column_name::text FROM information_schema.columns t \
             WHERE t.table_schema = 'dn' AND t.table_name IN ('a', 'b') ORDER BY 1, t.ordinal_position",
            vec![s(&["a", "id"]), s(&["a", "g"]), s(&["a", "k"]), s(&["b", "id"])],
        ),
        (
            "SELECT count(*)::text FROM pg_depend d JOIN pg_class c ON c.oid = d.objid \
             WHERE c.relname = 'a'",
            vec![s(&["1"])],
        ),
        (
            "SELECT count(*)::text FROM pg_depend d, pg_class c WHERE c.oid = d.objid AND \
             c.relnamespace = 'dn'::regnamespace AND c.relkind = 'r'",
            vec![s(&["2"])],
        ),
        (
            "SELECT count(*)::text FROM pg_attribute a WHERE a.attnum > 0 AND EXISTS (SELECT 1 FROM \
             pg_class c WHERE c.oid = a.attrelid AND c.relname = 'a')",
            vec![s(&["3"])],
        ),
        (
            "SELECT c.relname::text FROM pg_class c WHERE c.relname = 'a' AND EXISTS (SELECT 1 FROM \
             pg_depend d WHERE d.objid = c.oid AND d.deptype = 'n')",
            vec![s(&["a"])],
        ),
        (
            "SELECT (SELECT count(*) FROM pg_attribute a WHERE a.attrelid = c.oid AND a.attnum > \
             0)::text FROM pg_class c WHERE c.relname = 'b'",
            vec![s(&["1"])],
        ),
        (
            "SELECT attname::text FROM (SELECT attrelid, attname FROM pg_attribute WHERE attnum > 0) \
             x WHERE attrelid = 'dn.b'::regclass",
            vec![s(&["id"])],
        ),
        // An outer join's side kept NULL: its ON keeps the view's rows out, or the other side's
        // own conditions do.
        (
            "SELECT count(*)::text FROM pg_class c LEFT JOIN pg_attribute a ON a.attrelid = c.oid \
             AND a.attnum > 0 WHERE c.relname = 'b'",
            vec![s(&["1"])],
        ),
        (
            "SELECT c.relname::text FROM pg_class c LEFT JOIN pg_attribute a ON a.attrelid = c.oid \
             WHERE c.relname = 'b' AND a.attrelid IS NULL",
            vec![],
        ),
        (
            "SELECT a.attname::text FROM pg_attribute a LEFT JOIN pg_class c ON c.oid = a.attrelid \
             LEFT JOIN pg_type t ON t.oid = a.atttypid WHERE c.relname = 'b' AND a.attnum > 0",
            vec![s(&["id"])],
        ),
    ] {
        assert_eq!(rows(&mut snail, q), want, "{q}");
    }
    // 18.6 answers `p`, 4, 5, `vw` and no row twice; the snail, which does not print an
    // ordered-set aggregate, refuses by the view's name each that reads a value of the view's rows
    // its keys do not give, or may: whether the view's rows meet a class decides the last two.
    let why = "the view dn.vw is not read: percentile_cont(0.5) WITHIN GROUP (ORDER BY k) is not \
               printed as PostgreSQL prints it";
    for q in [
        "SELECT attname::text FROM pg_attribute WHERE attrelid = 'dn.vw'::regclass AND attnum > 0",
        "SELECT count(*)::text FROM pg_depend WHERE refobjid = 'dn.a'::regclass",
        "SELECT count(*)::text FROM information_schema.columns WHERE table_schema = 'dn'",
        "SELECT c.relname::text FROM pg_class c WHERE c.relname = 'vw' AND EXISTS (SELECT 1 FROM \
         pg_depend d WHERE d.objid = c.oid)",
        "SELECT c.relname::text FROM pg_class c LEFT JOIN pg_attribute a ON a.attrelid = c.oid \
         WHERE c.relnamespace = 'dn'::regnamespace AND a.attrelid IS NULL",
        "SELECT c.relname::text FROM pg_class c WHERE c.relnamespace = 'dn'::regnamespace AND NOT \
         EXISTS (SELECT 1 FROM pg_attribute a WHERE a.attrelid = c.oid)",
    ] {
        assert_eq!(snail.ask(q, None).unwrap_err().0, why, "{q}");
    }
    drop(snail);
    // Every DROP is refused while the view stands: 18.6 refuses the first 2BP01 for the view and
    // takes the second.
    let mut w = Snail::open_writing(&path).unwrap();
    assert_eq!(w.execute("DROP TABLE dn.a").unwrap_err().0, why);
    assert_eq!(w.execute("DROP TABLE dn.b").unwrap_err().0, why);
    drop(w);
    let mut snail = Snail::open(&path).unwrap();
    assert_eq!(
        snail.ask("SELECT id FROM dn.a", None).unwrap().0.num_rows(),
        0
    );
}

// The narrowing's probe as 18.6's planner reads the same statements (asked on 28818, 2026-11-17):
// the file's tables laid beside the catalog's, their pages read in the statement's round; a
// condition written below a grouping, a DISTINCT, a window's partition, a `*` and a UNION; a nested
// SELECT asked under the condition it stands in.
#[cfg(feature = "standalone")]
#[test]
fn a_probe_lays_the_files_tables_beside_and_reads_as_the_planner_pushes_and_guards() {
    let path = tmp("pgc-probe-beside.snail");
    let catalog = Catalog::parse(
        "CREATE SCHEMA dn; CREATE TABLE dn.a (id integer PRIMARY KEY, g integer, k integer); \
         CREATE TABLE dn.b (id integer PRIMARY KEY); \
         CREATE VIEW dn.vw AS SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY k) AS p FROM dn.a;",
    )
    .unwrap();
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO dn.a VALUES (1, 10, 5), (2, 20, 7), (3, 30, 9)").unwrap();
    drop(w);
    let mut snail = Snail::open(&path).unwrap();
    let beside = "SELECT x.id::text, a.attname::text FROM dn.a x JOIN pg_attribute a ON a.attrelid \
                  = 'dn.b'::regclass AND a.attnum = x.id ORDER BY 1";
    let (b, round) = snail.ask(beside, None).unwrap();
    assert_eq!(text_rows(&b), [s(&["1", "id"])]);
    // The probe's reads of dn.a counted in the round beside the statement's own.
    assert_eq!(round.reads.iter().filter(|r| r.order.contains("a_pkey")).count(), 2);
    for (q, want) in [
        (
            "SELECT n::text FROM (SELECT attrelid, count(*) AS n FROM pg_attribute WHERE attnum > 0 \
             GROUP BY attrelid) q WHERE attrelid = 'dn.b'::regclass",
            vec![s(&["1"])],
        ),
        (
            "SELECT attname::text FROM (SELECT DISTINCT attrelid, attname FROM pg_attribute WHERE \
             attnum > 0) q WHERE attrelid = 'dn.b'::regclass",
            vec![s(&["id"])],
        ),
        (
            "SELECT attname::text, r::text FROM (SELECT attrelid, attname, row_number() OVER \
             (PARTITION BY attrelid ORDER BY attnum) AS r FROM pg_attribute WHERE attnum > 0) q \
             WHERE attrelid = 'dn.b'::regclass",
            vec![s(&["id", "1"])],
        ),
        (
            "SELECT count(*)::text FROM (SELECT * FROM pg_depend) q WHERE objid = 'dn.b'::regclass",
            vec![s(&["1"])],
        ),
        (
            "SELECT attname::text FROM (SELECT attrelid, attname FROM pg_attribute UNION SELECT \
             attrelid, attname FROM pg_attribute) q WHERE attrelid = 'dn.b'::regclass AND attname \
             = 'id'",
            vec![s(&["id"])],
        ),
        (
            "SELECT c.relname::text, (CASE WHEN c.relname = 'b' THEN (SELECT count(*) FROM \
             pg_attribute a WHERE a.attrelid = c.oid AND a.attnum > 0) END)::text FROM pg_class c \
             WHERE c.relnamespace = 'dn'::regnamespace ORDER BY 1",
            vec![
                vec![Some("a".into()), None],
                vec![Some("a_pkey".into()), None],
                s(&["b", "1"]),
                vec![Some("b_pkey".into()), None],
                vec![Some("vw".into()), None],
            ],
        ),
        (
            "SELECT c.relname::text FROM pg_class c WHERE c.relnamespace = 'dn'::regnamespace AND \
             (c.relname <> 'b' OR EXISTS (SELECT 1 FROM pg_attribute a WHERE a.attrelid = c.oid \
             AND a.attnum > 0)) ORDER BY 1",
            vec![s(&["a"]), s(&["a_pkey"]), s(&["b"]), s(&["b_pkey"]), s(&["vw"])],
        ),
        (
            "SELECT c.relname::text, coalesce(CASE WHEN c.relkind = 'v' THEN 0 END, (SELECT \
             count(*) FROM pg_depend d WHERE d.objid = c.oid))::text FROM pg_class c WHERE \
             c.relnamespace = 'dn'::regnamespace ORDER BY 1",
            vec![
                s(&["a", "1"]),
                s(&["a_pkey", "1"]),
                s(&["b", "1"]),
                s(&["b_pkey", "1"]),
                s(&["vw", "0"]),
            ],
        ),
    ] {
        assert_eq!(rows(&mut snail, q), want, "{q}");
    }
    // 18.6 answers 1, true, true, five rows and 4; each reads a value of the view's rows, or may.
    let why = "the view dn.vw is not read: percentile_cont(0.5) WITHIN GROUP (ORDER BY k) is not \
               printed as PostgreSQL prints it";
    for q in [
        "SELECT count(*)::text FROM dn.a x JOIN pg_attribute a ON a.attnum = x.id WHERE a.attrelid \
         = 'dn.vw'::regclass",
        "SELECT (count(*) > 0)::text FROM (SELECT attrelid, count(*) AS n FROM pg_attribute GROUP \
         BY attrelid) q WHERE n > 1",
        "SELECT (count(*) > 0)::text FROM (SELECT attrelid, attname, row_number() OVER (PARTITION \
         BY attrelid ORDER BY attnum) AS r FROM pg_attribute WHERE attnum > 0) q WHERE r = 1",
        "SELECT c.relname::text FROM pg_class c WHERE c.relnamespace = 'dn'::regnamespace AND \
         (c.relname = 'b' OR EXISTS (SELECT 1 FROM pg_attribute a WHERE a.attrelid = c.oid AND \
         a.attnum > 0)) ORDER BY 1",
        "SELECT count(*)::text FROM (SELECT * FROM pg_depend) q WHERE refobjid = 'dn.a'::regclass",
    ] {
        assert_eq!(snail.ask(q, None).unwrap_err().0, why, "{q}");
    }
}

// The same probe over the same statements as 18.6's planner reads them (asked on 28818,
// 2026-11-18): a set operation's column of two types takes no condition, as
// compare_tlist_datatypes keeps it out; a nested SELECT inside any call's arguments asked under the
// condition it stands in, an aggregate's arguments under its FILTER.
#[cfg(feature = "standalone")]
#[test]
fn a_probe_keeps_a_set_operations_column_of_two_types_and_guards_through_every_call() {
    let path = tmp("pgc-probe-typed.snail");
    let catalog = Catalog::parse(
        "CREATE SCHEMA dn; CREATE TABLE dn.a (id integer PRIMARY KEY, g integer, k integer); \
         CREATE TABLE dn.b (id integer PRIMARY KEY); \
         CREATE VIEW dn.vw AS SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY k) AS p FROM dn.a;",
    )
    .unwrap();
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO dn.a VALUES (1, 10, 5), (2, 20, 7), (3, 30, 9)").unwrap();
    drop(w);
    let mut snail = Snail::open(&path).unwrap();
    let union = |second: &str| {
        format!(
            "SELECT count(*)::text FROM (SELECT attrelid::bigint AS r, attname, attnum FROM \
             pg_attribute WHERE attnum > 0 UNION SELECT {second}, attname, attnum FROM pg_attribute \
             WHERE attnum > 0) q WHERE r = 'dn.b'::regclass::oid::bigint"
        )
    };
    for (q, want) in [
        (union("attrelid::bigint"), vec![s(&["1"])]),
        (
            "SELECT count(*)::text FROM (SELECT attrelid, attname::text AS n FROM pg_attribute WHERE \
             attnum > 0 INTERSECT SELECT attrelid, attname FROM pg_attribute WHERE attnum > 0) q \
             WHERE attrelid = 'dn.b'::regclass AND n = 'id'"
                .to_string(),
            vec![s(&["1"])],
        ),
        (
            "SELECT c.relname::text, length(CASE WHEN c.relname = 'b' THEN (SELECT \
             string_agg(attname, ',') FROM pg_attribute a WHERE a.attrelid = c.oid AND a.attnum > \
             0) END)::text FROM pg_class c WHERE c.relnamespace = 'dn'::regnamespace ORDER BY 1"
                .to_string(),
            vec![
                vec![Some("a".into()), None],
                vec![Some("a_pkey".into()), None],
                s(&["b", "2"]),
                vec![Some("b_pkey".into()), None],
                vec![Some("vw".into()), None],
            ],
        ),
        (
            "SELECT c.relname::text, upper(coalesce(CASE WHEN c.relkind = 'v' THEN 'v' END, (SELECT \
             min(attname) FROM pg_attribute a WHERE a.attrelid = c.oid AND a.attnum > 0))) FROM \
             pg_class c WHERE c.relnamespace = 'dn'::regnamespace ORDER BY 1"
                .to_string(),
            vec![
                s(&["a", "G"]),
                s(&["a_pkey", "ID"]),
                s(&["b", "ID"]),
                s(&["b_pkey", "ID"]),
                s(&["vw", "V"]),
            ],
        ),
        (
            "SELECT (sum((SELECT count(*) FROM pg_attribute a WHERE a.attrelid = c.oid AND \
             a.attnum > 0)) FILTER (WHERE c.relname = 'b'))::text FROM pg_class c WHERE \
             c.relnamespace = 'dn'::regnamespace"
                .to_string(),
            vec![s(&["1"])],
        ),
    ] {
        assert_eq!(rows(&mut snail, &q), want, "{q}");
    }
    // 18.6 answers 1 and 1; each reads a value of the view's rows.
    let why = "the view dn.vw is not read: percentile_cont(0.5) WITHIN GROUP (ORDER BY k) is not \
               printed as PostgreSQL prints it";
    for q in [
        union("attrelid::integer"),
        "SELECT (sum((SELECT count(*) FROM pg_attribute a WHERE a.attrelid = c.oid AND \
         a.attnum > 0)) FILTER (WHERE c.relkind = 'v'))::text FROM pg_class c WHERE \
         c.relnamespace = 'dn'::regnamespace"
            .to_string(),
    ] {
        assert_eq!(snail.ask(&q, None).unwrap_err().0, why, "{q}");
    }
}

// 18.6 on 28818 (2026-11-18): a derived table's or a WITH query's star over a catalog table read for
// its other columns, a column only a server fills that nothing reads left unmade; one read refused
// by name.
#[test]
fn a_subquerys_star_over_a_catalog_table_leaves_a_servers_column_nothing_reads_unmade() {
    let path = tmp("pgc-star-servers.snail");
    let catalog =
        Catalog::parse("CREATE SCHEMA dn; CREATE TABLE dn.b (id integer PRIMARY KEY);").unwrap();
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    let mut snail = Snail::open(&path).unwrap();
    let b = "attrelid = 'dn.b'::regclass AND attnum > 0";
    for (q, want) in [
        (format!("SELECT attname::text FROM (SELECT * FROM pg_attribute) q WHERE {b}"), "id"),
        (format!("SELECT attname::text FROM (SELECT p.* FROM pg_attribute p) q WHERE {b}"), "id"),
        (
            format!("WITH q AS (SELECT * FROM pg_attribute) SELECT attname::text FROM q WHERE {b}"),
            "id",
        ),
        ("SELECT (count(*) > 0)::text FROM (SELECT * FROM pg_class) c".to_string(), "true"),
        (
            "SELECT relname::text FROM (SELECT * FROM pg_class) c WHERE oid = 'dn.b'::regclass"
                .to_string(),
            "b",
        ),
    ] {
        assert_eq!(rows(&mut snail, &q), [s(&[want])], "{q}");
    }
    // 18.6 answers true.
    let q = format!("SELECT (attacl IS NULL)::text FROM (SELECT * FROM pg_attribute) q WHERE {b}");
    assert!(
        snail
            .ask(&q, None)
            .unwrap_err()
            .0
            .starts_with("pg_catalog.pg_attribute.attacl holds privileges"),
        "{q}"
    );
}

// 18.6 over the same DDL (2026-11-19): a subquery's star over a join, a catalog table beside the
// file's, a derived table's star inside it and a USING join's merged column alike; a column only a
// server fills that the query around reads, or its whole row, refused by name.
#[test]
fn a_subquerys_star_over_any_from_leaves_a_servers_column_nothing_reads_unmade() {
    let path = tmp("pgc-star-joined.snail");
    let catalog =
        Catalog::parse("CREATE SCHEMA dn; CREATE TABLE dn.b (id integer PRIMARY KEY);").unwrap();
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    let mut snail = Snail::open(&path).unwrap();
    let joined = "pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace";
    let kind = "nspname = 'dn' AND relkind = 'r'";
    for (q, want) in [
        (format!("SELECT relname::text FROM (SELECT * FROM {joined}) q WHERE {kind}"), "b"),
        (
            format!(
                "SELECT relname::text || '.' || nspname::text FROM (SELECT c.*, n.nspname FROM \
                 {joined}) q WHERE oid = 'dn.b'::regclass"
            ),
            "b.dn",
        ),
        (
            "SELECT relname::text FROM (SELECT * FROM pg_class c LEFT JOIN dn.b x \
             ON x.id = c.oid::integer) q WHERE relname = 'b'"
                .into(),
            "b",
        ),
        ("SELECT count(*)::text FROM (SELECT * FROM pg_class c, dn.b) q".into(), "0"),
        (
            "SELECT nspname::text FROM (SELECT * FROM pg_namespace n JOIN pg_class c \
             ON n.oid = c.relnamespace) q WHERE relname = 'b'"
                .into(),
            "dn",
        ),
        (
            format!(
                "SELECT relname::text FROM (SELECT * FROM (SELECT * FROM pg_class) c \
                 JOIN pg_namespace n ON n.oid = c.relnamespace) q WHERE {kind}"
            ),
            "b",
        ),
        (
            "SELECT relname::text FROM (SELECT * FROM pg_class c FULL JOIN pg_namespace n \
             USING (oid)) q WHERE relname = 'b'"
                .into(),
            "b",
        ),
    ] {
        assert_eq!(rows(&mut snail, &q), [s(&[want])], "{q}");
    }
    // 18.6 answers true, then false.
    for q in [
        format!("SELECT (relowner > 0)::text FROM (SELECT * FROM {joined}) q WHERE relname = 'b'"),
        format!("SELECT (q.* IS NULL)::text FROM (SELECT * FROM {joined}) q WHERE relname = 'b'"),
    ] {
        assert!(
            snail
                .ask(&q, None)
                .unwrap_err()
                .0
                .starts_with("pg_catalog.pg_class.relowner holds an owner"),
            "{q}"
        );
    }
}

// 18.6 over the same DDL (2026-11-20): a subquery's star over a catalog table beside a function in
// FROM (an UNNEST of two arrays, WITH ORDINALITY, a record's fields, LATERAL), a VALUES list of no
// alias, a LATERAL subquery, a WITH query, and a USING or NATURAL join's merged column of two types,
// typed as their common type.
#[test]
fn a_subquerys_star_over_a_function_a_values_list_or_a_lateral_item_is_written_out() {
    let path = tmp("pgc-star-typed.snail");
    let catalog =
        Catalog::parse("CREATE SCHEMA dn; CREATE TABLE dn.b (id integer PRIMARY KEY);").unwrap();
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    let mut snail = Snail::open(&path).unwrap();
    let typed = |from: &str| {
        format!(
            "SELECT relname::text || ':' || pg_typeof(relnatts)::text FROM (SELECT * FROM \
             pg_class c {from}) q WHERE relname = 'b'"
        )
    };
    for (q, want) in [
        (
            "SELECT relname::text || ':' || x::text FROM (SELECT * FROM pg_class c, \
             unnest(ARRAY[1, 2], ARRAY['a', 'b']) AS u (x, y)) q WHERE relname = 'b' ORDER BY x"
                .to_string(),
            vec!["b:1", "b:2"],
        ),
        (
            "SELECT relname::text || ':' || ordinality::text FROM (SELECT * FROM pg_class c, \
             generate_series(5, 6) WITH ORDINALITY) q WHERE relname = 'b' ORDER BY ordinality"
                .into(),
            vec!["b:1", "b:2"],
        ),
        (
            "SELECT relname::text || ':' || key FROM (SELECT * FROM pg_class c, \
             json_each('{\"k\": 1}') j) q WHERE relname = 'b'"
                .into(),
            vec!["b:k"],
        ),
        (
            "SELECT relname::text || ':' || column1::text FROM (SELECT * FROM pg_class c, \
             (VALUES (1))) q WHERE relname = 'b'"
                .into(),
            vec!["b:1"],
        ),
        (
            "SELECT relname::text || ':' || g::text FROM (SELECT * FROM pg_class c, \
             LATERAL generate_series(1, c.relnatts + 1) g) q WHERE relname = 'b' ORDER BY g"
                .into(),
            vec!["b:1", "b:2"],
        ),
        (
            "SELECT relname::text || ':' || x::text FROM (SELECT * FROM pg_class c, \
             LATERAL (SELECT c.relnatts + 1 AS x) l) q WHERE relname = 'b'"
                .into(),
            vec!["b:2"],
        ),
        (
            "SELECT relname::text || ':' || r2 FROM (SELECT * FROM pg_class c JOIN LATERAL \
             (SELECT c.relname::text || '!' AS r2) l ON true) q WHERE relname = 'b'"
                .into(),
            vec!["b:b!"],
        ),
        (typed("JOIN (SELECT 1::bigint AS relnatts) x USING (relnatts)"), vec!["b:bigint"]),
        (typed("NATURAL JOIN (SELECT 1 AS relnatts) x"), vec!["b:integer"]),
        (typed("FULL JOIN (SELECT 1::numeric AS relnatts) x USING (relnatts)"), vec!["b:numeric"]),
        (
            "SELECT relname::text || ':' || w::text FROM (WITH w AS (SELECT 7 AS w) \
             SELECT * FROM pg_class c, w) q WHERE relname = 'b'"
                .into(),
            vec!["b:7"],
        ),
    ] {
        let want: Vec<Vec<Option<String>>> = want.iter().map(|w| s(&[w])).collect();
        assert_eq!(rows(&mut snail, &q), want, "{q}");
    }
}

// 18.6 over the same DDL: a range is aligned as a double where its subtype is, else as an integer,
// its multirange and both arrays alike, and so is a column of each.
#[test]
fn a_file_s_range_is_aligned_as_its_subtype() {
    let ddl = "CREATE SCHEMA s; CREATE TYPE s.tr AS RANGE (subtype = text); \
         CREATE TYPE s.ir AS RANGE (subtype = int4); CREATE TYPE s.br AS RANGE (subtype = int8); \
         CREATE TYPE s.fr AS RANGE (subtype = float8); CREATE TYPE s.nr AS RANGE (subtype = numeric); \
         CREATE TYPE s.dr AS RANGE (subtype = date); \
         CREATE TABLE s.t (id integer PRIMARY KEY, a s.tr, b s.ir, c s.br, d s.fr, e s.nr, f s.dr, \
         h s.tr_multirange, i s.ir[], j s.br_multirange);";
    let path = tmp("ranges-aligned.snail");
    let catalog = Catalog::parse(ddl).unwrap();
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    let mut snail = Snail::open(&path).unwrap();
    let pairs = |rows: Vec<Vec<Option<String>>>| -> Vec<String> {
        rows.into_iter()
            .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
            .collect()
    };
    let types = rows(
        &mut snail,
        "SELECT typname::text, typalign::text FROM pg_type \
         WHERE typnamespace = 's'::regnamespace ORDER BY typname",
    );
    assert_eq!(
        pairs(types),
        [
            "_br|d", "_br_multirange|d", "_dr|i", "_dr_multirange|i", "_fr|d", "_fr_multirange|d",
            "_ir|i", "_ir_multirange|i", "_nr|i", "_nr_multirange|i", "_t|d", "_tr|i",
            "_tr_multirange|i", "br|d", "br_multirange|d", "dr|i", "dr_multirange|i", "fr|d",
            "fr_multirange|d", "ir|i", "ir_multirange|i", "nr|i", "nr_multirange|i", "t|d", "tr|i",
            "tr_multirange|i",
        ]
    );
    let columns = rows(
        &mut snail,
        "SELECT attname::text, attalign::text FROM pg_attribute \
         WHERE attrelid = 's.t'::regclass AND attnum > 0 ORDER BY attnum",
    );
    assert_eq!(
        pairs(columns),
        ["id|i", "a|i", "b|i", "c|d", "d|d", "e|i", "f|i", "h|i", "i|i", "j|d"]
    );
}

// A function's body, a table's CHECK or generated column, and a domain's CHECK or DEFAULT the snail
// does not print refuse the catalogs made from them by the object's name where a statement asks
// their rows, as a view's question does, and answer as 18.6 where its own WHERE keeps them out: 18.6
// answers each, and refuses the DROP 2BP01 for the function; never their rows left out.
#[test]
#[cfg(feature = "standalone")]
fn a_body_or_a_stored_expression_the_snail_does_not_print_is_refused_by_name() {
    let depend = "SELECT count(*)::text FROM pg_depend WHERE refobjid = 'dn.a'::regclass";
    let own = ("SELECT count(*)::text FROM pg_depend WHERE objid = 'dn.a'::regclass", "1");
    let unprinted = "is not printed as PostgreSQL prints it";
    let cases: [(&str, String, &[&str], &[(&str, &str)]); 5] = [
        (
            "CREATE FUNCTION dn.f() RETURNS double precision LANGUAGE sql RETURN (SELECT \
             percentile_cont(0.5) WITHIN GROUP (ORDER BY g) FROM dn.a);",
            "the function dn.f() is not read: percentile_cont(0.5) WITHIN GROUP (ORDER BY g) is not \
             printed as PostgreSQL prints it"
                .into(),
            &[depend],
            &[own],
        ),
        (
            "CREATE TABLE dn.c (id integer PRIMARY KEY, t text, CONSTRAINT k CHECK \
             (JSON_OBJECT('a' VALUE t) IS NOT NULL));",
            format!("the constraint k on table dn.c is not read: JSON_OBJECT('a' VALUE t) {unprinted}"),
            &[depend, "SELECT conname::text FROM pg_constraint WHERE conrelid = 'dn.c'::regclass"],
            &[
                (
                    "SELECT string_agg(conname::text, ',' ORDER BY conname) FROM pg_constraint \
                     WHERE conrelid = 'dn.a'::regclass",
                    "a_id_not_null,a_pkey",
                ),
                ("SELECT conname::text FROM pg_constraint WHERE conname = 'c_pkey'", "c_pkey"),
            ],
        ),
        (
            "CREATE TABLE dn.c (id integer PRIMARY KEY, t text, \
             u boolean GENERATED ALWAYS AS (JSON_OBJECT('a' VALUE t) IS NOT NULL) STORED);",
            format!(
                "the default value for column u of table dn.c is not read: JSON_OBJECT('a' VALUE t) \
                 {unprinted}"
            ),
            &[depend],
            &[own],
        ),
        (
            "CREATE DOMAIN dn.d AS text CONSTRAINT dk CHECK (JSON_OBJECT('a' VALUE 1) IS NOT NULL);",
            format!("the constraint dk on domain dn.d is not read: JSON_OBJECT('a' VALUE 1) {unprinted}"),
            &[depend],
            &[own],
        ),
        (
            "CREATE DOMAIN dn.d AS boolean DEFAULT (JSON_OBJECT('a' VALUE 'x') IS NOT NULL);",
            format!("the type dn.d is not read: JSON_OBJECT('a' VALUE 'x') {unprinted}"),
            &[depend, "SELECT typname::text FROM pg_type WHERE oid = 'dn.d'::regtype"],
            &[own, ("SELECT typname::text FROM pg_type WHERE oid = 'dn.a'::regtype", "a")],
        ),
    ];
    for (i, (made, why, asked, answered)) in cases.iter().enumerate() {
        let path = tmp(&format!("pgc-unprinted-{i}.snail"));
        let catalog = Catalog::parse(&format!(
            "CREATE SCHEMA dn; CREATE TABLE dn.a (id integer PRIMARY KEY, g integer); {made}"
        ))
        .unwrap();
        warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18)
            .unwrap();
        let mut snail = Snail::open(&path).unwrap();
        for q in *asked {
            assert_eq!(snail.ask(q, None).unwrap_err().0, *why, "{made}: {q}");
        }
        for (q, want) in *answered {
            assert_eq!(rows(&mut snail, q), vec![s(&[want])], "{made}: {q}");
        }
        drop(snail);
        if i == 0 {
            let mut w = Snail::open_writing(&path).unwrap();
            assert_eq!(w.execute("DROP TABLE dn.a").unwrap_err().0, *why);
        }
    }
}
