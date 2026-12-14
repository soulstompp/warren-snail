//! CREATE PUBLICATION as a catalog object of the file's own: made, altered, commented and dropped
//! as 18.6 takes each, its tables and schemas rows of pg_publication_rel and
//! pg_publication_namespace, pg_publication_tables listing what each publishes; refused in 18.6's
//! words and codes. A snail has no wal_level, so no publication is warned of one. A snail holds its
//! publications as its own: a round of several shows each one's, and a statement naming a name two
//! of them hold is refused by name as unresolved.
//! Every expected row, notice and code was given by 18.6 after the same statements.
#![cfg(feature = "standalone")]

mod weather;

use warren_snail::catalog::Catalog;
use warren_snail::read::{Snail, Snails};
use weather::tmp;

/// A snail of release 18 written from a DDL, holding no rows.
fn written(name: &str, ddl: &str) -> std::path::PathBuf {
    let path = tmp(&format!("publications-{name}.snail"));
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

const DDL: &str = "CREATE SCHEMA s; CREATE TABLE s.t (a int PRIMARY KEY, b text); \
     CREATE TABLE s.u (x int, y text);";

/// The tables of `DDL` and a view, an unlogged table, a partitioned table, a table with a stored
/// generated column and a sequence.
const MORE: &str = "CREATE SCHEMA s; CREATE TABLE s.t (a int PRIMARY KEY, b text); \
     CREATE TABLE s.u (x int, y text); CREATE VIEW s.v AS SELECT a FROM s.t; \
     CREATE UNLOGGED TABLE s.l (a int); CREATE TABLE s.p (a int, b int) PARTITION BY RANGE (a); \
     CREATE TABLE s.p1 PARTITION OF s.p FOR VALUES FROM (0) TO (10); \
     CREATE TABLE s.g (a int, b int GENERATED ALWAYS AS (a + 1) STORED); CREATE SEQUENCE s.q;";

const PUBLICATIONS: &str = "SELECT pubname, puballtables, pubinsert, pubupdate, pubdelete, \
     pubtruncate, pubviaroot, pubgencols FROM pg_publication ORDER BY 1";

const RELS: &str = "SELECT p.pubname, r.prrelid::regclass, r.prattrs, \
     pg_get_expr(r.prqual, r.prrelid) FROM pg_publication_rel r JOIN pg_publication p \
     ON p.oid = r.prpubid ORDER BY 1, 2";

const TABLES: &str = "SELECT * FROM pg_publication_tables ORDER BY 1, 2, 3";

#[test]
fn a_publication_is_made_altered_commented_and_dropped_as_18_6_takes_it() {
    let path = written("made", DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    for sql in [
        "CREATE PUBLICATION p1 FOR TABLE s.t",
        "CREATE PUBLICATION p2 FOR TABLE s.t (a, b) WHERE (a > 0), s.u WITH (publish = 'insert, update')",
        "CREATE PUBLICATION p3 FOR TABLES IN SCHEMA s",
        "CREATE PUBLICATION p4",
        "CREATE PUBLICATION p5 FOR ALL TABLES",
    ] {
        // No wal_level is the snail's, so none is warned of.
        assert_eq!(noticed(&mut w, sql), Vec::<String>::new(), "{sql}");
    }
    for (sql, theirs) in [
        ("CREATE PUBLICATION p1", "publication \"p1\" already exists"),
        ("CREATE PUBLICATION p6 FOR TABLE s.nope", "relation \"s.nope\" does not exist"),
        (
            "CREATE PUBLICATION p6 WITH (publish = 'nope')",
            "unrecognized value for publication option \"publish\": \"nope\"",
        ),
        ("CREATE PUBLICATION p6 WITH (x = 1)", "unrecognized publication parameter: \"x\""),
    ] {
        assert_eq!(refused(&mut w, sql).1, theirs, "{sql}");
    }
    assert_eq!(noticed(&mut w, "CREATE PUBLICATION p6 FOR TABLE s.t, s.t"), Vec::<String>::new());
    assert_eq!(
        rows(&mut w, PUBLICATIONS),
        [
            "p1|f|t|t|t|t|f|n",
            "p2|f|t|t|f|f|f|n",
            "p3|f|t|t|t|t|f|n",
            "p4|f|t|t|t|t|f|n",
            "p5|t|t|t|t|t|f|n",
            "p6|f|t|t|t|t|f|n",
        ]
    );
    assert_eq!(
        rows(&mut w, RELS),
        ["p1|s.t||", "p2|s.t|1 2|(a > 0)", "p2|s.u||", "p6|s.t||"]
    );
    assert_eq!(
        rows(&mut w, "SELECT p.pubname, n.pnnspid::regnamespace FROM pg_publication_namespace n \
             JOIN pg_publication p ON p.oid = n.pnpubid"),
        ["p3|s"]
    );
    assert_eq!(
        rows(&mut w, TABLES),
        [
            "p1|s|t|{a,b}|",
            "p2|s|t|{a,b}|(a > 0)",
            "p2|s|u|{x,y}|",
            "p3|s|t|{a,b}|",
            "p3|s|u|{x,y}|",
            "p5|s|t|{a,b}|",
            "p5|s|u|{x,y}|",
            "p6|s|t|{a,b}|",
        ]
    );
    rows(&mut w, "ALTER PUBLICATION p4 ADD TABLE s.u");
    rows(&mut w, "ALTER PUBLICATION p4 SET TABLE s.t");
    assert_eq!(
        refused(&mut w, "ALTER PUBLICATION p4 DROP TABLE s.u").1,
        "relation \"u\" is not part of the publication"
    );
    rows(&mut w, "ALTER PUBLICATION p4 DROP TABLE s.t");
    rows(&mut w, "ALTER PUBLICATION p4 SET (publish = 'delete')");
    rows(&mut w, "ALTER PUBLICATION p4 RENAME TO p7");
    rows(&mut w, "COMMENT ON PUBLICATION p7 IS 'seven'");
    assert_eq!(
        rows(&mut w, "SELECT obj_description(oid, 'pg_publication') FROM pg_publication WHERE pubname = 'p7'"),
        ["seven"]
    );
    rows(&mut w, "ALTER PUBLICATION p7 ADD TABLES IN SCHEMA s");
    assert_eq!(
        rows(&mut w, "SELECT classid::regclass, refclassid::regclass, deptype, count(*) FROM pg_depend \
             WHERE classid IN ('pg_publication'::regclass, 'pg_publication_rel'::regclass, \
             'pg_publication_namespace'::regclass) GROUP BY 1, 2, 3 ORDER BY 1, 2, 3"),
        [
            "pg_publication_rel|pg_class|a|4",
            "pg_publication_rel|pg_class|n|3",
            "pg_publication_rel|pg_publication|a|4",
            "pg_publication_namespace|pg_namespace|a|2",
            "pg_publication_namespace|pg_publication|a|2",
        ]
    );
    rows(&mut w, "DROP TABLE s.u");
    assert_eq!(rows(&mut w, "SELECT count(*) FROM pg_publication_rel"), ["3"]);
    rows(&mut w, "DROP PUBLICATION p1, p2");
    assert_eq!(
        refused(&mut w, "DROP PUBLICATION nope"),
        (Some("42704"), "publication \"nope\" does not exist".into())
    );
    rows(&mut w, "DROP PUBLICATION IF EXISTS nope, p3");
    drop(w);
    // The file keeps them as made.
    let mut w = Snail::open_writing(&path).unwrap();
    assert_eq!(
        rows(&mut w, "SELECT pubname, pubdelete FROM pg_publication ORDER BY 1"),
        ["p5|t", "p6|t", "p7|t"]
    );
}

#[test]
fn a_publication_is_refused_as_18_6_refuses_it() {
    let path = written("refused", MORE);
    let mut w = Snail::open_writing(&path).unwrap();
    for (sql, code, theirs) in [
        (
            "CREATE PUBLICATION p1 FOR TABLE s.v",
            "22023",
            "cannot add relation \"v\" to publication\nDETAIL:  This operation is not supported for views.",
        ),
        (
            "CREATE PUBLICATION p1 FOR TABLE s.l",
            "22023",
            "cannot add relation \"l\" to publication\nDETAIL:  This operation is not supported for unlogged tables.",
        ),
        (
            "CREATE PUBLICATION p1 FOR TABLE s.q",
            "22023",
            "cannot add relation \"q\" to publication\nDETAIL:  This operation is not supported for sequences.",
        ),
        (
            "CREATE PUBLICATION p1 FOR TABLES IN SCHEMA pg_catalog",
            "22023",
            "cannot add schema \"pg_catalog\" to publication\nDETAIL:  This operation is not supported for system schemas.",
        ),
        ("CREATE PUBLICATION p1 FOR TABLES IN SCHEMA nope", "3F000", "schema \"nope\" does not exist"),
        (
            "CREATE PUBLICATION p1 FOR TABLE s.t WHERE (a)",
            "42804",
            "argument of PUBLICATION WHERE must be type boolean, not type integer",
        ),
        (
            "CREATE PUBLICATION p1 FOR TABLE s.t WHERE (random() > 0.5)",
            "0A000",
            "invalid publication WHERE expression\nDETAIL:  User-defined or built-in mutable functions are not allowed.",
        ),
        (
            "CREATE PUBLICATION p1 FOR TABLE s.t (a, nope)",
            "42703",
            "column \"nope\" of relation \"t\" does not exist",
        ),
        (
            "CREATE PUBLICATION p1 FOR TABLE s.t (a, a)",
            "42710",
            "duplicate column \"a\" in publication column list",
        ),
        (
            "CREATE PUBLICATION p1 FOR TABLE s.t, s.t WHERE (a > 1)",
            "42710",
            "conflicting or redundant WHERE clauses for table \"t\"",
        ),
        (
            "CREATE PUBLICATION p1 FOR TABLE s.t (a), TABLES IN SCHEMA s",
            "22023",
            "cannot use column list for relation \"s.t\" in publication \"p1\"\nDETAIL:  Column lists cannot be specified in publications containing FOR TABLES IN SCHEMA elements.",
        ),
        (
            "CREATE PUBLICATION p1 WITH (publish = 'insert', publish = 'update')",
            "42601",
            "conflicting or redundant options",
        ),
    ] {
        assert_eq!(refused(&mut w, sql), (Some(code), theirs.to_string()), "{sql}");
    }
    for sql in [
        "CREATE PUBLICATION p1 WITH (publish_via_partition_root = true, publish_generated_columns = stored)",
        "CREATE PUBLICATION p2 FOR TABLE s.p, s.g (a, b), ONLY s.u",
        "CREATE PUBLICATION p3 FOR ALL TABLES WITH (publish_via_partition_root)",
        "CREATE PUBLICATION p4 FOR TABLE s.t (b) WHERE (a > 0 AND b <> 'x')",
    ] {
        rows(&mut w, sql);
    }
    for (sql, code, theirs) in [
        (
            "ALTER PUBLICATION p2 DROP TABLE s.u WHERE (x > 0)",
            "42601",
            "cannot use a WHERE clause when removing a table from a publication",
        ),
        (
            "ALTER PUBLICATION p2 ADD TABLE s.u",
            "42710",
            "relation \"u\" is already member of publication \"p2\"",
        ),
        ("ALTER PUBLICATION p2 RENAME TO p3", "42710", "publication \"p3\" already exists"),
        (
            "ALTER PUBLICATION p3 SET TABLE s.u",
            "55000",
            "publication \"p3\" is defined as FOR ALL TABLES\nDETAIL:  Tables cannot be added to or dropped from FOR ALL TABLES publications.",
        ),
        (
            "ALTER PUBLICATION p3 ADD TABLE s.u",
            "55000",
            "publication \"p3\" is defined as FOR ALL TABLES\nDETAIL:  Tables cannot be added to or dropped from FOR ALL TABLES publications.",
        ),
        ("ALTER PUBLICATION nope SET (publish = '')", "42704", "publication \"nope\" does not exist"),
    ] {
        assert_eq!(refused(&mut w, sql), (Some(code), theirs.to_string()), "{sql}");
    }
}

#[test]
fn pg_publication_tables_lists_what_each_publication_publishes_as_18_6_does() {
    // A partitioned table its leaf unless published through its root; a stored generated column
    // only where listed or published; a column renamed in the list and the WHERE; a column the
    // list names dropped only with CASCADE, taking the table's row.
    let path = written("tables", MORE);
    let mut w = Snail::open_writing(&path).unwrap();
    for sql in [
        "CREATE PUBLICATION p1 WITH (publish_via_partition_root = true, publish_generated_columns = stored)",
        "CREATE PUBLICATION p2 FOR TABLE s.p, s.g (a, b), ONLY s.u",
        "CREATE PUBLICATION p3 FOR ALL TABLES WITH (publish_via_partition_root)",
        "CREATE PUBLICATION p4 FOR TABLE s.t (b) WHERE (a > 0 AND b <> 'x')",
    ] {
        rows(&mut w, sql);
    }
    assert_eq!(
        rows(&mut w, PUBLICATIONS),
        [
            "p1|f|t|t|t|t|t|s",
            "p2|f|t|t|t|t|f|n",
            "p3|t|t|t|t|t|t|n",
            "p4|f|t|t|t|t|f|n",
        ]
    );
    assert_eq!(
        rows(&mut w, TABLES),
        [
            "p2|s|g|{a,b}|",
            "p2|s|p1|{a,b}|",
            "p2|s|u|{x,y}|",
            "p3|s|g|{a}|",
            "p3|s|p|{a,b}|",
            "p3|s|t|{a,b}|",
            "p3|s|u|{x,y}|",
            "p4|s|t|{b}|((a > 0) AND (b <> 'x'::text))",
        ]
    );
    assert_eq!(
        rows(&mut w, "SELECT objid = (SELECT oid FROM pg_publication_rel WHERE prrelid = 's.t'::regclass \
             AND prpubid = (SELECT oid FROM pg_publication WHERE pubname = 'p4')) AS mine, \
             refobjid::regclass, refobjsubid, deptype FROM pg_depend \
             WHERE classid = 'pg_publication_rel'::regclass AND refclassid = 'pg_class'::regclass \
             ORDER BY 1, 2, 3, 4"),
        [
            "f|s.u|0|a",
            "f|s.p|0|a",
            "f|s.g|0|a",
            "f|s.g|1|n",
            "f|s.g|2|n",
            "t|s.t|0|a",
            "t|s.t|1|n",
            "t|s.t|2|n",
            "t|s.t|2|n",
        ]
    );
    assert_eq!(
        rows(&mut w, "SELECT r.prrelid::regclass, r.prattrs, pg_get_expr(r.prqual, r.prrelid) \
             FROM pg_publication_rel r ORDER BY 1"),
        ["s.t|2|((a > 0) AND (b <> 'x'::text))", "s.u||", "s.p||", "s.g|1 2|"]
    );
    rows(&mut w, "ALTER TABLE s.t RENAME COLUMN b TO bb");
    let p4 = "SELECT * FROM pg_publication_tables WHERE pubname = 'p4'";
    assert_eq!(rows(&mut w, p4), ["p4|s|t|{bb}|((a > 0) AND (bb <> 'x'::text))"]);
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.t DROP COLUMN bb"),
        (
            Some("2BP01"),
            "cannot drop column bb of table s.t because other objects depend on it\nDETAIL:  publication \
             of table s.t in publication p4 depends on column bb of table s.t\nHINT:  Use DROP \
             ... CASCADE to drop the dependent objects too."
                .into()
        )
    );
    rows(&mut w, "ALTER TABLE s.t RENAME TO tt");
    assert_eq!(rows(&mut w, p4), ["p4|s|tt|{bb}|((a > 0) AND (bb <> 'x'::text))"]);
    assert_eq!(
        noticed(&mut w, "ALTER TABLE s.tt DROP COLUMN bb CASCADE"),
        ["NOTICE:  drop cascades to publication of table s.tt in publication p4"]
    );
    assert_eq!(rows(&mut w, p4), Vec::<String>::new());
}

/// A statement's answer in a round of several snails.
fn round_rows(r: &mut Snails, sql: &str) -> Vec<String> {
    let done = r.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    done.answer.map(|b| joined(&*r, &b)).unwrap_or_default()
}

#[test]
fn each_snail_of_a_round_holds_its_own_publications_and_a_name_two_hold_is_unresolved() {
    let a = written("round-a", "CREATE SCHEMA a; CREATE TABLE a.t (x int);");
    let b = written("round-b", "CREATE SCHEMA b; CREATE TABLE b.t (y int);");
    for (p, o) in [(&a, "a"), (&b, "b")] {
        let mut w = Snail::open_writing(p).unwrap();
        rows(&mut w, &format!("CREATE PUBLICATION p FOR TABLE {o}.t"));
        rows(&mut w, "CREATE PUBLICATION e FOR ALL TABLES");
    }
    let mut r = Snails::open_writing(&[a.as_path(), b.as_path()]).unwrap();
    assert_eq!(
        round_rows(&mut r, "SELECT pubname, count(DISTINCT oid) FROM pg_publication GROUP BY 1 ORDER BY 1"),
        ["e|2", "p|2"]
    );
    // FOR ALL TABLES reaches the tables of the snail that holds it alone.
    assert_eq!(
        round_rows(&mut r, TABLES),
        ["e|a|t|{x}|", "e|b|t|{y}|", "p|a|t|{x}|", "p|b|t|{y}|"]
    );
    for sql in [
        "ALTER PUBLICATION p SET (publish = 'insert')",
        "ALTER PUBLICATION p RENAME TO q",
        "COMMENT ON PUBLICATION p IS 'x'",
        "DROP PUBLICATION p",
    ] {
        let e = r.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!(
            e.to_string(),
            "publication \"p\" is unresolved: the snails of schemas \"a\" and \"b\" each hold one \
             of their own",
            "{sql}"
        );
    }
    // A call naming a name two snails hold is refused as unresolved too.
    let e = r.execute("SELECT * FROM pg_get_publication_tables(ARRAY['e'])").err().unwrap();
    assert_eq!(
        e.to_string(),
        "publication \"e\" is unresolved: the snails of schemas \"a\" and \"b\" each hold one \
         of their own"
    );
    // A publication made is made on the snail whose table it names; another snail's table is not
    // its own.
    round_rows(&mut r, "CREATE PUBLICATION n FOR TABLE b.t");
    assert_eq!(
        round_rows(&mut r, "SELECT relid::regclass FROM pg_get_publication_tables(ARRAY['n'])"),
        ["b.t"]
    );
    let e = r.execute("ALTER PUBLICATION n ADD TABLE a.t").err().unwrap();
    assert_eq!(
        e.to_string(),
        "ALTER PUBLICATION is refused: it names objects of 2 snails, and a statement writes its \
         own snail alone"
    );
    drop(r);
    let mut w = Snail::open_writing(&a).unwrap();
    assert_eq!(rows(&mut w, "SELECT pubname FROM pg_publication ORDER BY 1"), ["e", "p"]);
    let mut w = Snail::open_writing(&b).unwrap();
    assert_eq!(rows(&mut w, "SELECT pubname FROM pg_publication ORDER BY 1"), ["e", "n", "p"]);
}
