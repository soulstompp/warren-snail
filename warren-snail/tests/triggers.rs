//! CREATE TRIGGER over PostgreSQL's three built-in trigger functions the snail runs, as catalog
//! objects: made on a table, a view and a partitioned table, cloned onto each partition, enabled
//! and disabled, renamed, commented, dropped with what depends on them, and refused where 18.6
//! refuses them; a trigger over any other function refused by name. Their firing is the writes'.
//! Every expected row, notice and code was given by 18.6 after the same statements.
#![cfg(feature = "standalone")]

mod weather;

use warren_snail::catalog::Catalog;
use warren_snail::read::Snail;
use weather::tmp;

/// A snail of release 18 written from a DDL, holding no rows.
fn written(name: &str, ddl: &str) -> std::path::PathBuf {
    let path = tmp(&format!("triggers-{name}.snail"));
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
     CREATE TABLE s.a (id integer PRIMARY KEY, g integer, name text, v tsvector); \
     CREATE VIEW s.vv AS SELECT id, g FROM s.a; \
     CREATE TABLE s.p (id int, d int) PARTITION BY RANGE (d); \
     CREATE TABLE s.p1 PARTITION OF s.p FOR VALUES FROM (0) TO (10);";

const MADE: &[&str] = &[
    "CREATE TRIGGER tg BEFORE UPDATE ON s.a FOR EACH ROW WHEN (NEW IS DISTINCT FROM OLD) \
     EXECUTE FUNCTION suppress_redundant_updates_trigger()",
    "CREATE TRIGGER tv BEFORE INSERT OR UPDATE OF name ON s.a FOR EACH ROW \
     EXECUTE PROCEDURE tsvector_update_trigger(v, 'pg_catalog.simple', name)",
    "CREATE TRIGGER ts AFTER INSERT OR DELETE OR TRUNCATE ON s.a \
     EXECUTE FUNCTION suppress_redundant_updates_trigger()",
    "CREATE TRIGGER tw AFTER UPDATE ON s.a FOR EACH ROW WHEN (new.g > 0 AND old.name IS NOT NULL) \
     EXECUTE FUNCTION suppress_redundant_updates_trigger('x', 1, 2.5)",
    "CREATE TRIGGER tr AFTER UPDATE ON s.a REFERENCING NEW TABLE AS nt OLD TABLE AS ot \
     FOR EACH STATEMENT EXECUTE FUNCTION suppress_redundant_updates_trigger()",
    "CREATE TRIGGER ti INSTEAD OF UPDATE ON s.vv FOR EACH ROW \
     EXECUTE FUNCTION suppress_redundant_updates_trigger()",
    "CREATE TRIGGER pt AFTER UPDATE ON s.p FOR EACH ROW \
     EXECUTE FUNCTION suppress_redundant_updates_trigger()",
    "CREATE TABLE s.p2 PARTITION OF s.p FOR VALUES FROM (10) TO (20)",
    "ALTER TABLE s.a DISABLE TRIGGER tw",
    "ALTER TABLE s.a ENABLE REPLICA TRIGGER ts",
    "ALTER TRIGGER tg ON s.a RENAME TO tg2",
    "COMMENT ON TRIGGER tg2 ON s.a IS 'hi'",
    "ALTER TABLE s.a RENAME COLUMN g TO gg",
];

const TRIGGERS: &str = "SELECT c.relname, t.tgname, t.tgfoid::regproc, t.tgtype, t.tgenabled, \
     t.tgisinternal, t.tgnargs, t.tgattr, t.tgargs, t.tgoldtable, t.tgnewtable, \
     t.tgparentid <> 0, pg_get_triggerdef(t.oid), pg_get_triggerdef(t.oid, true), \
     obj_description(t.oid, 'pg_trigger') FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid \
     JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 's' ORDER BY 1, 2";

const DEPENDS: &str = "SELECT t.tgname, c.relname, CASE WHEN d.refclassid = 'pg_class'::regclass \
     THEN (SELECT relname FROM pg_class WHERE oid = d.refobjid) \
     ELSE (SELECT tgname FROM pg_trigger x WHERE x.oid = d.refobjid) END, d.refobjsubid, d.deptype \
     FROM pg_depend d JOIN pg_trigger t ON d.classid = 'pg_trigger'::regclass AND d.objid = t.oid \
     JOIN pg_class c ON c.oid = t.tgrelid ORDER BY 1, 2, 3, 4, 5";

const NAMES: &str = "SELECT c.relname, t.tgname FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid \
     JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 's' ORDER BY 1, 2";

#[test]
fn a_trigger_is_made_cloned_renamed_and_printed_as_18_6_makes_it() {
    let path = written("made", DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    for m in MADE {
        rows(&mut w, m);
    }
    assert_eq!(
        rows(&mut w, TRIGGERS),
        [
            "a|tg2|suppress_redundant_updates_trigger|19|O|f|0||\\x|||f|CREATE TRIGGER tg2 BEFORE UPDATE ON s.a FOR EACH ROW WHEN ((new.* IS DISTINCT FROM old.*)) EXECUTE FUNCTION suppress_redundant_updates_trigger()|CREATE TRIGGER tg2 BEFORE UPDATE ON s.a FOR EACH ROW WHEN (new.* IS DISTINCT FROM old.*) EXECUTE FUNCTION suppress_redundant_updates_trigger()|hi",
            "a|tr|suppress_redundant_updates_trigger|16|O|f|0||\\x|ot|nt|f|CREATE TRIGGER tr AFTER UPDATE ON s.a REFERENCING OLD TABLE AS ot NEW TABLE AS nt FOR EACH STATEMENT EXECUTE FUNCTION suppress_redundant_updates_trigger()|CREATE TRIGGER tr AFTER UPDATE ON s.a REFERENCING OLD TABLE AS ot NEW TABLE AS nt FOR EACH STATEMENT EXECUTE FUNCTION suppress_redundant_updates_trigger()|",
            "a|ts|suppress_redundant_updates_trigger|44|R|f|0||\\x|||f|CREATE TRIGGER ts AFTER INSERT OR DELETE OR TRUNCATE ON s.a FOR EACH STATEMENT EXECUTE FUNCTION suppress_redundant_updates_trigger()|CREATE TRIGGER ts AFTER INSERT OR DELETE OR TRUNCATE ON s.a FOR EACH STATEMENT EXECUTE FUNCTION suppress_redundant_updates_trigger()|",
            "a|tv|tsvector_update_trigger|23|O|f|3|3|\\x760070675f636174616c6f672e73696d706c65006e616d6500|||f|CREATE TRIGGER tv BEFORE INSERT OR UPDATE OF name ON s.a FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger('v', 'pg_catalog.simple', 'name')|CREATE TRIGGER tv BEFORE INSERT OR UPDATE OF name ON s.a FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger('v', 'pg_catalog.simple', 'name')|",
            "a|tw|suppress_redundant_updates_trigger|17|D|f|3||\\x78003100322e3500|||f|CREATE TRIGGER tw AFTER UPDATE ON s.a FOR EACH ROW WHEN (((new.gg > 0) AND (old.name IS NOT NULL))) EXECUTE FUNCTION suppress_redundant_updates_trigger('x', '1', '2.5')|CREATE TRIGGER tw AFTER UPDATE ON s.a FOR EACH ROW WHEN (new.gg > 0 AND old.name IS NOT NULL) EXECUTE FUNCTION suppress_redundant_updates_trigger('x', '1', '2.5')|",
            "p|pt|suppress_redundant_updates_trigger|17|O|f|0||\\x|||f|CREATE TRIGGER pt AFTER UPDATE ON s.p FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()|CREATE TRIGGER pt AFTER UPDATE ON s.p FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()|",
            "p1|pt|suppress_redundant_updates_trigger|17|O|f|0||\\x|||t|CREATE TRIGGER pt AFTER UPDATE ON s.p1 FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()|CREATE TRIGGER pt AFTER UPDATE ON s.p1 FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()|",
            "p2|pt|suppress_redundant_updates_trigger|17|O|f|0||\\x|||t|CREATE TRIGGER pt AFTER UPDATE ON s.p2 FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()|CREATE TRIGGER pt AFTER UPDATE ON s.p2 FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()|",
            "vv|ti|suppress_redundant_updates_trigger|81|O|f|0||\\x|||f|CREATE TRIGGER ti INSTEAD OF UPDATE ON s.vv FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()|CREATE TRIGGER ti INSTEAD OF UPDATE ON s.vv FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()|",
        ]
    );
    // Each on its relation, a clone also on the trigger it is cloned from and its partition, and
    // on UPDATE OF's columns and those WHEN reads.
    assert_eq!(
        rows(&mut w, DEPENDS),
        [
            "pt|p|p|0|a",
            "pt|p1|p1|0|S",
            "pt|p1|p1|0|a",
            "pt|p1|pt|0|P",
            "pt|p2|p2|0|S",
            "pt|p2|p2|0|a",
            "pt|p2|pt|0|P",
            "tg2|a|a|0|a",
            "ti|vv|vv|0|a",
            "tr|a|a|0|a",
            "ts|a|a|0|a",
            "tv|a|a|0|a",
            "tv|a|a|3|n",
            "tw|a|a|0|a",
            "tw|a|a|2|n",
            "tw|a|a|3|n",
        ]
    );
    // The file read again holds the same.
    drop(w);
    let mut w = Snail::open_writing(&path).unwrap();
    assert_eq!(rows(&mut w, NAMES).len(), 9);
}

#[test]
fn a_trigger_is_refused_and_dropped_as_18_6_refuses_and_drops_it() {
    let path = written("refused", DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(
        &mut w,
        "CREATE TRIGGER tw AFTER UPDATE ON s.a FOR EACH ROW WHEN (new.g > 0) \
         EXECUTE FUNCTION suppress_redundant_updates_trigger()",
    );
    rows(
        &mut w,
        "CREATE TRIGGER pt AFTER UPDATE ON s.p FOR EACH ROW \
         EXECUTE FUNCTION suppress_redundant_updates_trigger()",
    );
    let f = "EXECUTE FUNCTION suppress_redundant_updates_trigger()";
    let asked: Vec<(String, &str, &str)> = vec![
        (format!("CREATE TRIGGER tw AFTER UPDATE ON s.a FOR EACH ROW {f}"), "42710", "trigger \"tw\" for relation \"a\" already exists"),
        (format!("CREATE TRIGGER x1 AFTER TRUNCATE ON s.a FOR EACH ROW {f}"), "0A000", "TRUNCATE FOR EACH ROW triggers are not supported"),
        (format!("CREATE TRIGGER x2 INSTEAD OF UPDATE ON s.a FOR EACH ROW {f}"), "42809", "\"a\" is a table\nDETAIL:  Tables cannot have INSTEAD OF triggers."),
        (format!("CREATE TRIGGER x3 AFTER UPDATE ON s.a WHEN (new.g > 0) {f}"), "42P17", "statement trigger's WHEN condition cannot reference column values"),
        (format!("CREATE TRIGGER x4 AFTER INSERT ON s.a FOR EACH ROW WHEN (old.g > 0) {f}"), "42P17", "INSERT trigger's WHEN condition cannot reference OLD values"),
        (format!("CREATE TRIGGER x5 AFTER DELETE ON s.a FOR EACH ROW WHEN (new.g > 0) {f}"), "42P17", "DELETE trigger's WHEN condition cannot reference NEW values"),
        (format!("CREATE TRIGGER x6 AFTER UPDATE ON s.a FOR EACH ROW WHEN (g > 0) {f}"), "42702", "column reference \"g\" is ambiguous"),
        (format!("CREATE TRIGGER x7 AFTER UPDATE ON s.a FOR EACH ROW WHEN (new.g) {f}"), "42804", "argument of WHEN must be type boolean, not type integer"),
        (format!("CREATE TRIGGER x8 AFTER UPDATE ON s.a FOR EACH ROW WHEN (new.g > (SELECT 1)) {f}"), "0A000", "cannot use subquery in trigger WHEN condition"),
        ("CREATE TRIGGER x9 AFTER UPDATE ON s.a FOR EACH ROW EXECUTE FUNCTION now()".into(), "42P17", "function now must return type trigger"),
        ("CREATE TRIGGER x10 AFTER UPDATE ON s.a FOR EACH ROW EXECUTE FUNCTION nosuch()".into(), "42883", "function nosuch() does not exist"),
        (format!("CREATE TRIGGER x12 AFTER UPDATE OF nosuch ON s.a FOR EACH ROW {f}"), "42703", "column \"nosuch\" of relation \"a\" does not exist"),
        (format!("CREATE TRIGGER x13 AFTER UPDATE ON s.nosuch FOR EACH ROW {f}"), "42P01", "relation \"s.nosuch\" does not exist"),
        (format!("CREATE TRIGGER x14 BEFORE UPDATE ON s.vv FOR EACH ROW {f}"), "42809", "\"vv\" is a view\nDETAIL:  Views cannot have row-level BEFORE or AFTER triggers."),
        (format!("CREATE TRIGGER x15 AFTER UPDATE ON s.p REFERENCING NEW TABLE AS nt FOR EACH ROW {f}"), "0A000", "\"p\" is a partitioned table\nDETAIL:  ROW triggers with transition tables are not supported on partitioned tables."),
        (format!("CREATE TRIGGER x16 BEFORE UPDATE ON s.a REFERENCING NEW TABLE AS nt FOR EACH ROW {f}"), "42P17", "transition table name can only be specified for an AFTER trigger"),
        (format!("CREATE TRIGGER x17 BEFORE UPDATE ON s.a FOR EACH ROW WHEN (new.xmin IS NOT NULL) {f}"), "0A000", "BEFORE trigger's WHEN condition cannot reference NEW system columns"),
        (format!("CREATE TRIGGER x18 AFTER UPDATE OF g, g ON s.a FOR EACH ROW {f}"), "42701", "column \"g\" specified more than once"),
        (format!("CREATE TRIGGER x19 AFTER UPDATE ON s.a FOR EACH ROW WHEN (count(*) > 0) {f}"), "42803", "aggregate functions are not allowed in trigger WHEN conditions"),
        ("ALTER TABLE s.a DISABLE TRIGGER nosuch".into(), "42704", "trigger \"nosuch\" for table \"a\" does not exist"),
        ("ALTER TRIGGER pt ON s.p1 RENAME TO pq".into(), "0A000", "cannot rename trigger \"pt\" on table \"p1\"\nHINT:  Rename the trigger on the partitioned table \"p\" instead."),
        ("DROP TRIGGER nosuch ON s.a".into(), "42704", "trigger \"nosuch\" for table \"a\" does not exist"),
    ];
    for (sql, code, words) in &asked {
        let (c, e) = refused(&mut w, sql);
        assert_eq!((c, e.as_str()), (Some(*code), *words), "{sql}");
    }
    // A trigger function the snail does not run is refused by name.
    let (_, e) = refused(
        &mut w,
        "CREATE TRIGGER x11 AFTER UPDATE ON s.a FOR EACH ROW EXECUTE FUNCTION \"RI_FKey_check_ins\"()",
    );
    assert!(e.contains("a trigger needs a function the snail runs"), "{e}");
    let (_, e) = refused(&mut w, "DROP TRIGGER pt ON s.p1");
    assert_eq!(
        e,
        "cannot drop trigger pt on table s.p1 because trigger pt on table s.p requires it\nHINT:  \
         You can drop trigger pt on table s.p instead."
    );
    assert_eq!(
        noticed(&mut w, "DROP TRIGGER IF EXISTS nosuch ON s.a"),
        ["NOTICE:  trigger \"nosuch\" for relation \"s.a\" does not exist, skipping"]
    );
    assert_eq!(
        noticed(&mut w, "DROP TRIGGER IF EXISTS nosuch ON s.nosuch"),
        ["NOTICE:  relation \"s.nosuch\" does not exist, skipping"]
    );
    let (_, e) = refused(&mut w, "ALTER TABLE s.a DROP COLUMN g");
    assert_eq!(
        e,
        "cannot drop column g of table s.a because other objects depend on it\nDETAIL:  view s.vv \
         depends on column g of table s.a\ntrigger tw on table s.a depends on column g of table \
         s.a\nHINT:  Use DROP ... CASCADE to drop the dependent objects too."
    );
    rows(&mut w, "ALTER TABLE s.p DETACH PARTITION s.p1");
    rows(&mut w, "ALTER TRIGGER pt ON s.p RENAME TO pq");
    assert_eq!(rows(&mut w, NAMES), ["a|tw", "p|pq"]);
    assert_eq!(
        noticed(&mut w, "ALTER TABLE s.a DROP COLUMN g CASCADE"),
        ["NOTICE:  drop cascades to 2 other objects\nDETAIL:  drop cascades to view s.vv\ndrop cascades to \
          trigger tw on table s.a"]
    );
    rows(&mut w, "DROP TRIGGER pq ON s.p");
    assert_eq!(rows(&mut w, NAMES), Vec::<String>::new());
}

const CONSTRAINED: &str = "CREATE SCHEMA s; \
     CREATE TABLE s.t (id int PRIMARY KEY, a text, n int); \
     CREATE TABLE s.log (id int, what text); \
     CREATE VIEW s.v AS SELECT id, a FROM s.t; \
     CREATE TABLE s.d (id int PRIMARY KEY, tv tsvector, body text); \
     CREATE TABLE s.p (id int, k int) PARTITION BY RANGE (id); \
     CREATE TABLE s.p1 PARTITION OF s.p FOR VALUES FROM (0) TO (10);";

#[test]
fn a_constraint_trigger_is_made_kept_printed_and_dropped_as_18_6_makes_it() {
    let path = written("constraint", CONSTRAINED);
    let mut w = Snail::open_writing(&path).unwrap();
    let f = "EXECUTE FUNCTION suppress_redundant_updates_trigger()";
    for m in [
        format!("CREATE CONSTRAINT TRIGGER ct1 AFTER INSERT OR UPDATE ON s.d FOR EACH ROW {f}"),
        "CREATE CONSTRAINT TRIGGER ct2 AFTER UPDATE ON s.d DEFERRABLE INITIALLY DEFERRED FOR EACH \
         ROW WHEN (NEW.id > 0) EXECUTE FUNCTION tsvector_update_trigger(tv, 'pg_catalog.simple', \
         body)"
            .to_string(),
        format!(
            "CREATE CONSTRAINT TRIGGER ct3 AFTER DELETE ON s.d FROM s.t NOT DEFERRABLE INITIALLY \
             IMMEDIATE FOR EACH ROW {f}"
        ),
        format!("CREATE CONSTRAINT TRIGGER ct6 AFTER INSERT ON s.d INITIALLY DEFERRED FOR EACH ROW {f}"),
        format!(
            "CREATE CONSTRAINT TRIGGER cp AFTER UPDATE ON s.p DEFERRABLE FOR EACH ROW WHEN (NEW.k > \
             0) {f}"
        ),
        "CREATE TABLE s.p2 PARTITION OF s.p FOR VALUES FROM (10) TO (20)".to_string(),
    ] {
        rows(&mut w, &m);
    }
    assert_eq!(
        rows(
            &mut w,
            "SELECT c.relname, t.tgname, t.tgtype, t.tgenabled, t.tgisinternal, \
             t.tgconstrrelid::regclass, t.tgconstraint = k.oid, t.tgdeferrable, t.tginitdeferred, \
             t.tgnargs, t.tgparentid <> 0, pg_get_triggerdef(t.oid) FROM \
             pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid LEFT JOIN pg_constraint k ON k.oid = \
             t.tgconstraint WHERE c.relnamespace = 's'::regnamespace ORDER BY 1, 2"
        ),
        [
            "d|ct1|21|O|f|-|t|f|f|0|f|CREATE CONSTRAINT TRIGGER ct1 AFTER INSERT OR UPDATE ON s.d NOT DEFERRABLE INITIALLY IMMEDIATE FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()",
            "d|ct2|17|O|f|-|t|t|t|3|f|CREATE CONSTRAINT TRIGGER ct2 AFTER UPDATE ON s.d DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN ((new.id > 0)) EXECUTE FUNCTION tsvector_update_trigger('tv', 'pg_catalog.simple', 'body')",
            "d|ct3|9|O|f|s.t|t|f|f|0|f|CREATE CONSTRAINT TRIGGER ct3 AFTER DELETE ON s.d FROM s.t NOT DEFERRABLE INITIALLY IMMEDIATE FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()",
            "d|ct6|5|O|f|-|t|t|t|0|f|CREATE CONSTRAINT TRIGGER ct6 AFTER INSERT ON s.d DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()",
            "p|cp|17|O|f|-|t|t|f|0|f|CREATE CONSTRAINT TRIGGER cp AFTER UPDATE ON s.p DEFERRABLE INITIALLY IMMEDIATE FOR EACH ROW WHEN ((new.k > 0)) EXECUTE FUNCTION suppress_redundant_updates_trigger()",
            "p1|cp|17|O|f|-|t|t|f|0|t|CREATE CONSTRAINT TRIGGER cp AFTER UPDATE ON s.p1 DEFERRABLE INITIALLY IMMEDIATE FOR EACH ROW WHEN ((new.k > 0)) EXECUTE FUNCTION suppress_redundant_updates_trigger()",
            "p2|cp|17|O|f|-|t|t|f|0|t|CREATE CONSTRAINT TRIGGER cp AFTER UPDATE ON s.p2 DEFERRABLE INITIALLY IMMEDIATE FOR EACH ROW WHEN ((new.k > 0)) EXECUTE FUNCTION suppress_redundant_updates_trigger()",
        ]
    );
    // Each trigger's constraint: contype t, NO INHERIT, printed as TRIGGER.
    assert_eq!(
        rows(
            &mut w,
            "SELECT c.relname, k.conname, k.contype, k.condeferrable, k.condeferred, k.convalidated, \
             k.conislocal, k.coninhcount, k.connoinherit, k.conindid, k.conparentid, k.conkey, \
             pg_get_constraintdef(k.oid) FROM pg_constraint k JOIN pg_class c ON c.oid = k.conrelid \
             WHERE k.contype = 't' ORDER BY 1, 2"
        ),
        [
            "d|ct1|t|f|f|t|t|0|t|0|0||TRIGGER",
            "d|ct2|t|t|t|t|t|0|t|0|0||TRIGGER DEFERRABLE INITIALLY DEFERRED",
            "d|ct3|t|f|f|t|t|0|t|0|0||TRIGGER",
            "d|ct6|t|t|t|t|t|0|t|0|0||TRIGGER DEFERRABLE INITIALLY DEFERRED",
            "p|cp|t|t|f|t|t|0|t|0|0||TRIGGER DEFERRABLE",
            "p1|cp|t|t|f|t|t|0|t|0|0||TRIGGER DEFERRABLE",
            "p2|cp|t|t|f|t|t|0|t|0|0||TRIGGER DEFERRABLE",
        ]
    );
    // The constraint on its table and internally on its trigger; the trigger on FROM's table.
    assert_eq!(
        rows(
            &mut w,
            "SELECT d.classid::regclass, CASE WHEN d.classid = 'pg_trigger'::regclass THEN (SELECT \
             tgname FROM pg_trigger WHERE oid = d.objid) ELSE (SELECT conname FROM pg_constraint \
             WHERE oid = d.objid) END, d.refclassid::regclass, CASE WHEN d.refclassid = \
             'pg_class'::regclass THEN (SELECT relname FROM pg_class WHERE oid = d.refobjid) ELSE \
             (SELECT tgname FROM pg_trigger WHERE oid = d.refobjid) END, d.refobjsubid, d.deptype \
             FROM pg_depend d WHERE (d.classid = 'pg_trigger'::regclass AND d.objid IN (SELECT oid \
             FROM pg_trigger WHERE tgrelid = 's.d'::regclass)) OR (d.classid = \
             'pg_constraint'::regclass AND d.objid IN (SELECT oid FROM pg_constraint WHERE contype = \
             't')) ORDER BY 1, 2, 3, 4, 5, 6"
        ),
        [
            "pg_constraint|cp|pg_class|p|0|a",
            "pg_constraint|cp|pg_class|p1|0|a",
            "pg_constraint|cp|pg_class|p2|0|a",
            "pg_constraint|cp|pg_trigger|cp|0|i",
            "pg_constraint|cp|pg_trigger|cp|0|i",
            "pg_constraint|cp|pg_trigger|cp|0|i",
            "pg_constraint|ct1|pg_class|d|0|a",
            "pg_constraint|ct1|pg_trigger|ct1|0|i",
            "pg_constraint|ct2|pg_class|d|0|a",
            "pg_constraint|ct2|pg_trigger|ct2|0|i",
            "pg_constraint|ct3|pg_class|d|0|a",
            "pg_constraint|ct3|pg_trigger|ct3|0|i",
            "pg_constraint|ct6|pg_class|d|0|a",
            "pg_constraint|ct6|pg_trigger|ct6|0|i",
            "pg_trigger|ct1|pg_class|d|0|a",
            "pg_trigger|ct2|pg_class|d|0|a",
            "pg_trigger|ct2|pg_class|d|1|n",
            "pg_trigger|ct3|pg_class|d|0|a",
            "pg_trigger|ct3|pg_class|t|0|a",
            "pg_trigger|ct6|pg_class|d|0|a",
        ]
    );
    // The trigger and its constraint renamed apart; each commented on its own.
    for m in [
        "ALTER TRIGGER ct3 ON s.d RENAME TO ct3b",
        "ALTER TABLE s.d RENAME CONSTRAINT ct1 TO ct1r",
        "ALTER TABLE s.d DISABLE TRIGGER ct1",
        "COMMENT ON CONSTRAINT ct1r ON s.d IS 'c'",
        "COMMENT ON TRIGGER ct1 ON s.d IS 't'",
    ] {
        rows(&mut w, m);
    }
    assert_eq!(
        rows(
            &mut w,
            "SELECT t.tgname, t.tgenabled, k.conname, obj_description(t.oid, 'pg_trigger'), \
             obj_description(k.oid, 'pg_constraint') FROM pg_trigger t JOIN pg_constraint k ON \
             k.oid = t.tgconstraint WHERE t.tgrelid = 's.d'::regclass ORDER BY 1"
        ),
        ["ct1|D|ct1r|t|c", "ct2|O|ct2||", "ct3b|O|ct3||", "ct6|O|ct6||"]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT constraint_name FROM information_schema.table_constraints WHERE table_schema = \
             's' AND table_name = 'd' ORDER BY 1"
        ),
        ["d_id_not_null", "d_pkey"]
    );
    rows(&mut w, "ALTER TABLE s.t RENAME TO t2");
    assert_eq!(
        rows(&mut w, "SELECT pg_get_triggerdef(oid, true) FROM pg_trigger WHERE tgname = 'ct3b'"),
        ["CREATE CONSTRAINT TRIGGER ct3b AFTER DELETE ON s.d FROM s.t2 NOT DEFERRABLE INITIALLY IMMEDIATE FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()"]
    );
    // FROM's table dropped takes the trigger with it silently; a trigger dropped, its constraint.
    assert_eq!(
        noticed(&mut w, "DROP TABLE s.t2 CASCADE"),
        ["NOTICE:  drop cascades to view s.v"]
    );
    rows(&mut w, "DROP TRIGGER ct1 ON s.d");
    let (_, e) = refused(&mut w, "DROP TRIGGER cp ON s.p1");
    assert_eq!(
        e,
        "cannot drop trigger cp on table s.p1 because trigger cp on table s.p requires it\nHINT:  \
         You can drop trigger cp on table s.p instead."
    );
    rows(&mut w, "ALTER TABLE s.p DETACH PARTITION s.p2");
    let held = "SELECT c.relname, t.tgname, k.conname FROM pg_trigger t JOIN pg_class c ON c.oid = \
                t.tgrelid JOIN pg_constraint k ON k.oid = t.tgconstraint WHERE c.relnamespace = \
                's'::regnamespace ORDER BY 1, 2";
    assert_eq!(rows(&mut w, held), ["d|ct2|ct2", "d|ct6|ct6", "p|cp|cp", "p1|cp|cp"]);
    // The file read again holds the same.
    drop(w);
    let mut w = Snail::open_writing(&path).unwrap();
    assert_eq!(rows(&mut w, held), ["d|ct2|ct2", "d|ct6|ct6", "p|cp|cp", "p1|cp|cp"]);
    rows(&mut w, "DROP TRIGGER cp ON s.p");
    assert_eq!(
        rows(
            &mut w,
            "SELECT c.relname, k.conname FROM pg_constraint k JOIN pg_class c ON c.oid = k.conrelid \
             WHERE k.contype = 't' ORDER BY 1, 2"
        ),
        ["d|ct2", "d|ct6"]
    );
}

#[test]
fn a_constraint_trigger_is_refused_as_18_6_refuses_it() {
    let path = written("constraint-refused", CONSTRAINED);
    let mut w = Snail::open_writing(&path).unwrap();
    let f = "EXECUTE FUNCTION suppress_redundant_updates_trigger()";
    rows(&mut w, &format!("CREATE CONSTRAINT TRIGGER ct1 AFTER INSERT ON s.d FOR EACH ROW {f}"));
    let on = "CREATE CONSTRAINT TRIGGER ct8 AFTER INSERT ON s.d";
    let asked: Vec<(String, &str, &str)> = vec![
        (format!("CREATE CONSTRAINT TRIGGER ct4 BEFORE INSERT ON s.d FOR EACH ROW {f}"), "42601", "syntax error at or near \"BEFORE\""),
        (format!("{on} FOR EACH STATEMENT {f}"), "42601", "syntax error at or near \"STATEMENT\""),
        (format!("{on} REFERENCING NEW TABLE AS nt FOR EACH ROW {f}"), "42601", "syntax error at or near \"REFERENCING\""),
        (format!("CREATE OR REPLACE CONSTRAINT TRIGGER ct1 AFTER INSERT ON s.d FOR EACH ROW {f}"), "0A000", "CREATE OR REPLACE CONSTRAINT TRIGGER is not supported"),
        (format!("{on} NOT VALID FOR EACH ROW {f}"), "0A000", "TRIGGER constraints cannot be marked NOT VALID"),
        (format!("{on} NO INHERIT FOR EACH ROW {f}"), "0A000", "TRIGGER constraints cannot be marked NO INHERIT"),
        (format!("{on} DEFERRABLE ENFORCED FOR EACH ROW {f}"), "0A000", "TRIGGER constraints cannot be marked ENFORCED"),
        (format!("{on} NOT DEFERRABLE INITIALLY DEFERRED FOR EACH ROW {f}"), "42601", "constraint declared INITIALLY DEFERRED must be DEFERRABLE"),
        (format!("{on} INITIALLY DEFERRED INITIALLY IMMEDIATE FOR EACH ROW {f}"), "42601", "conflicting constraint properties"),
        (format!("CREATE CONSTRAINT TRIGGER ct1 AFTER INSERT ON s.d FOR EACH ROW {f}"), "42710", "trigger \"ct1\" for relation \"d\" already exists"),
        (format!("CREATE OR REPLACE TRIGGER ct1 BEFORE INSERT ON s.d FOR EACH ROW {f}"), "42710", "trigger \"ct1\" for relation \"d\" is a constraint trigger"),
        ("ALTER TABLE s.d ADD CONSTRAINT ct1 CHECK (id > 0)".into(), "42710", "constraint \"ct1\" for relation \"d\" already exists"),
        ("ALTER TABLE s.d ADD CONSTRAINT ct1 FOREIGN KEY (id) REFERENCES s.t".into(), "42710", "constraint \"ct1\" for relation \"d\" already exists"),
        (format!("CREATE CONSTRAINT TRIGGER ct9 AFTER INSERT ON s.v FOR EACH ROW {f}"), "42809", "\"v\" is a view\nDETAIL:  Views cannot have row-level BEFORE or AFTER triggers."),
        (format!("{on} FROM s.nope FOR EACH ROW {f}"), "42P01", "relation \"s.nope\" does not exist"),
        (format!("{on} FOR EACH ROW EXECUTE FUNCTION nope()"), "42883", "function nope() does not exist"),
        ("ALTER TABLE s.d DROP CONSTRAINT ct1".into(), "2BP01", "cannot drop constraint ct1 on table s.d because trigger ct1 on table s.d requires it\nHINT:  You can drop trigger ct1 on table s.d instead."),
        ("ALTER TABLE s.d RENAME CONSTRAINT ct1 TO d_pkey".into(), "42710", "constraint \"d_pkey\" for relation \"d\" already exists"),
        ("ALTER TABLE s.d RENAME CONSTRAINT d_pkey TO ct1".into(), "42710", "constraint \"ct1\" for relation \"d\" already exists"),
    ];
    for (sql, code, words) in &asked {
        let (c, e) = refused(&mut w, sql);
        assert_eq!((c, e.as_str()), (Some(*code), *words), "{sql}");
    }
    // A name a key's constraint holds is refused by pg_constraint's unique index, its relation by
    // its OID.
    let (c, e) = refused(&mut w, &format!("CREATE CONSTRAINT TRIGGER d_pkey AFTER INSERT ON s.d FOR EACH ROW {f}"));
    assert_eq!(c, Some("23505"));
    assert!(
        e.starts_with(
            "duplicate key value violates unique constraint \
             \"pg_constraint_conrelid_contypid_conname_index\"\nDETAIL:  Key (conrelid, contypid, \
             conname)=("
        ) && e.ends_with(", 0, d_pkey) already exists."),
        "{e}"
    );
    // FROM naming another snail's relation is refused under the one-schema rule.
    let (_, e) = refused(&mut w, &format!("{on} FROM other.t FOR EACH ROW {f}"));
    assert!(e.contains("a snail's DDL reads its own tables"), "{e}");
    rows(&mut w, "DROP TRIGGER ct1 ON s.d");
    assert_eq!(rows(&mut w, "SELECT count(*) FROM pg_constraint WHERE contype = 't'"), ["0"]);
}

#[test]
fn a_constraint_trigger_s_name_meets_a_key_s_and_a_partition_s_as_18_6_meets_them() {
    let path = written("ctnames", CONSTRAINED);
    let mut w = Snail::open_writing(&path).unwrap();
    let f = "EXECUTE FUNCTION suppress_redundant_updates_trigger()";
    for m in [
        format!("CREATE CONSTRAINT TRIGGER ct1 AFTER INSERT ON s.d FOR EACH ROW {f}"),
        "CREATE TABLE s.q (id int, k int) PARTITION BY RANGE (id)".into(),
        format!("CREATE CONSTRAINT TRIGGER cq AFTER UPDATE ON s.q FOR EACH ROW {f}"),
        "CREATE TABLE s.q2 (id int, k int, CONSTRAINT cq CHECK (k > 0))".into(),
        "CREATE TABLE s.q7 PARTITION OF s.q FOR VALUES FROM (60) TO (70)".into(),
        "CREATE TABLE s.r (id int, k int) PARTITION BY RANGE (id)".into(),
        "CREATE TABLE s.r1 PARTITION OF s.r FOR VALUES FROM (0) TO (10)".into(),
        "ALTER TABLE s.r1 ADD CONSTRAINT cr CHECK (k > 0)".into(),
    ] {
        rows(&mut w, &m);
    }
    let words = |c: &str, t: &str| format!("constraint \"{c}\" for relation \"{t}\" already exists");
    let asked: Vec<(String, String)> = vec![
        ("ALTER TABLE s.d ADD CONSTRAINT ct1 UNIQUE (body)".into(), words("ct1", "d")),
        (
            "CREATE TABLE s.q5 PARTITION OF s.q (CONSTRAINT cq CHECK (k > 0)) FOR VALUES FROM (40) TO (50)".into(),
            words("cq", "q5"),
        ),
        (
            "CREATE TABLE s.q6 PARTITION OF s.q (CONSTRAINT cq UNIQUE (id)) FOR VALUES FROM (50) TO (60)".into(),
            words("cq", "q6"),
        ),
        ("ALTER TABLE s.q7 ADD CONSTRAINT cq CHECK (k > 0)".into(), words("cq", "q7")),
    ];
    for (sql, words) in &asked {
        let (_, e) = refused(&mut w, sql);
        assert_eq!(&e, words, "{sql}");
    }
    rows(&mut w, "CREATE TABLE s.q4 (id int, k int, CONSTRAINT cq UNIQUE (k))");
    rows(&mut w, "ALTER TABLE s.d DROP CONSTRAINT d_pkey");
    let (c, e) = refused(&mut w, "ALTER TABLE s.d ADD CONSTRAINT ct1 PRIMARY KEY (body)");
    assert_eq!((c, e), (Some("42710"), words("ct1", "d")));
    // A table attached, or a partition under a constraint trigger made on its parent, holding a
    // constraint of the trigger's name is refused by pg_constraint's unique index, by its OID.
    let made = format!("CREATE CONSTRAINT TRIGGER cr AFTER UPDATE ON s.r FOR EACH ROW {f}");
    for (sql, table, name) in [
        ("ALTER TABLE s.q ATTACH PARTITION s.q2 FOR VALUES FROM (10) TO (20)", "s.q2", "cq"),
        ("ALTER TABLE s.q ATTACH PARTITION s.q4 FOR VALUES FROM (30) TO (40)", "s.q4", "cq"),
        (made.as_str(), "s.r1", "cr"),
    ] {
        let oid = rows(&mut w, &format!("SELECT '{table}'::regclass::oid"));
        let (c, e) = refused(&mut w, sql);
        let words = format!(
            "duplicate key value violates unique constraint \
             \"pg_constraint_conrelid_contypid_conname_index\"\nDETAIL:  Key (conrelid, contypid, \
             conname)=({}, 0, {name}) already exists.",
            oid[0]
        );
        assert_eq!((c, e), (Some("23505"), words), "{sql}");
    }
    assert_eq!(
        rows(
            &mut w,
            "SELECT conrelid::regclass, conname, contype FROM pg_constraint WHERE conname IN ('cq', \
             'cr', 'ct1') ORDER BY 1, 2"
        ),
        ["s.d|ct1|t", "s.q|cq|t", "s.q2|cq|c", "s.q7|cq|t", "s.r1|cr|c", "s.q4|cq|u"]
    );
}

#[test]
fn a_trigger_s_when_and_information_schema_triggers_answer_as_18_6_answers_them() {
    let path = written("information", CONSTRAINED);
    let mut w = Snail::open_writing(&path).unwrap();
    let f = "EXECUTE FUNCTION suppress_redundant_updates_trigger()";
    for m in [
        format!("CREATE TRIGGER t1 BEFORE UPDATE ON s.d FOR EACH ROW WHEN (NEW.id > 0 AND OLD.body IS NOT NULL) {f}"),
        format!("CREATE TRIGGER t2 BEFORE INSERT ON s.d FOR EACH ROW WHEN (NEW.id > 0) {f}"),
        format!("CREATE TRIGGER t3 AFTER UPDATE ON s.d FOR EACH ROW WHEN (NEW IS DISTINCT FROM OLD) {f}"),
        format!("CREATE CONSTRAINT TRIGGER t4 AFTER DELETE ON s.d FOR EACH ROW WHEN (OLD.body = 'x') {f}"),
        format!("CREATE TRIGGER t5 AFTER INSERT ON s.d FOR EACH STATEMENT {f}"),
        format!("CREATE TRIGGER t6 INSTEAD OF INSERT OR UPDATE ON s.v FOR EACH ROW {f}"),
        format!("CREATE TRIGGER t7 AFTER UPDATE ON s.d REFERENCING OLD TABLE AS ot NEW TABLE AS nt FOR EACH STATEMENT {f}"),
        format!("CREATE TRIGGER t8 AFTER INSERT OR UPDATE OF body, tv ON s.d FOR EACH ROW {f}"),
    ] {
        rows(&mut w, &m);
    }
    // A WHEN of OLD's columns alone prints over its relation; one naming NEW is refused.
    assert_eq!(
        rows(
            &mut w,
            "SELECT tgname, pg_get_expr(tgqual, tgrelid), pg_get_expr(tgqual, tgrelid, true) FROM \
             pg_trigger WHERE tgname = 't4'"
        ),
        ["t4|(body = 'x'::text)|body = 'x'::text"]
    );
    for (sql, words) in [
        ("SELECT pg_get_expr(tgqual, tgrelid) FROM pg_trigger WHERE tgname = 't2'", "expression contains variables of more than one relation"),
        ("SELECT pg_get_expr(tgqual, 0) FROM pg_trigger WHERE tgname = 't4'", "expression contains variables"),
    ] {
        let (c, e) = refused(&mut w, sql);
        assert_eq!((c, e.as_str()), (Some("22023"), words), "{sql}");
    }
    assert_eq!(
        rows(
            &mut w,
            "SELECT trigger_schema, trigger_name, event_manipulation, event_object_schema, \
             event_object_table, action_order, action_condition, action_statement, \
             action_orientation, action_timing, action_reference_old_table, \
             action_reference_new_table, action_reference_old_row, action_reference_new_row, \
             created FROM information_schema.triggers WHERE trigger_schema = 's' ORDER BY \
             trigger_name, event_manipulation"
        ),
        [
            "s|t1|UPDATE|s|d|1|((new.id > 0) AND (old.body IS NOT NULL))|EXECUTE FUNCTION suppress_redundant_updates_trigger()|ROW|BEFORE|||||",
            "s|t2|INSERT|s|d|1|(new.id > 0)|EXECUTE FUNCTION suppress_redundant_updates_trigger()|ROW|BEFORE|||||",
            "s|t3|UPDATE|s|d|1|(new.* IS DISTINCT FROM old.*)|EXECUTE FUNCTION suppress_redundant_updates_trigger()|ROW|AFTER|||||",
            "s|t4|DELETE|s|d|1|(old.body = 'x'::text)|EXECUTE FUNCTION suppress_redundant_updates_trigger()|ROW|AFTER|||||",
            "s|t5|INSERT|s|d|1||EXECUTE FUNCTION suppress_redundant_updates_trigger()|STATEMENT|AFTER|||||",
            "s|t6|INSERT|s|v|1||EXECUTE FUNCTION suppress_redundant_updates_trigger()|ROW|INSTEAD OF|||||",
            "s|t6|UPDATE|s|v|1||EXECUTE FUNCTION suppress_redundant_updates_trigger()|ROW|INSTEAD OF|||||",
            "s|t7|UPDATE|s|d|1||EXECUTE FUNCTION suppress_redundant_updates_trigger()|STATEMENT|AFTER|ot|nt|||",
            "s|t8|INSERT|s|d|1||EXECUTE FUNCTION suppress_redundant_updates_trigger()|ROW|AFTER|||||",
            "s|t8|UPDATE|s|d|2||EXECUTE FUNCTION suppress_redundant_updates_trigger()|ROW|AFTER|||||",
        ]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT trigger_name, event_object_table, event_object_column FROM \
             information_schema.triggered_update_columns WHERE trigger_schema = 's' ORDER BY 1, 3"
        ),
        ["t8|d|body", "t8|d|tv"]
    );
}
