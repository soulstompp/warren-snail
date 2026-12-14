//! CREATE RULE and CREATE POLICY as catalog objects: made on a table or a view, printed, renamed,
//! enabled and disabled, commented, dropped with what depends on them, and refused where 18.6
//! refuses them. A write a rule acts on is rewritten by it; a policy acting is `policed`'s.
//! Every expected row, notice and code was given by 18.6 after the same statements.
#![cfg(feature = "standalone")]

mod weather;

use warren_snail::catalog::Catalog;
use warren_snail::read::Snail;
use weather::tmp;

/// A snail of release 18 written from a DDL, holding no rows.
fn written(name: &str, ddl: &str) -> std::path::PathBuf {
    let path = tmp(&format!("rules-{name}.snail"));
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

/// A routine's body refused as 18.6 refuses it as it is checked: `want`, its CONTEXT naming the
/// routine `sql` makes.
fn named(sql: &str, (code, want): (Option<&'static str>, String)) -> (Option<&'static str>, String) {
    let f = sql.split_once("FUNCTION ").and_then(|(_, r)| r.split_once('(')).unwrap().0;
    (code, format!("{want}\nCONTEXT:  SQL function \"{f}\""))
}

const DDL: &str = "CREATE SCHEMA s; \
     CREATE TABLE s.t (id int PRIMARY KEY, a text, n int); \
     CREATE TABLE s.log (id int, what text); \
     CREATE VIEW s.v AS SELECT id, a FROM s.t;";

const RULES: &[&str] = &[
    "CREATE RULE r1 AS ON INSERT TO s.t DO ALSO INSERT INTO s.log VALUES (NEW.id, 'ins')",
    "CREATE RULE r2 AS ON UPDATE TO s.t WHERE OLD.n > 0 DO INSTEAD NOTHING",
    "CREATE RULE r3 AS ON DELETE TO s.t DO INSTEAD (INSERT INTO s.log VALUES (OLD.id, 'del'); \
     INSERT INTO s.log VALUES (OLD.id, 'del2'))",
    "CREATE OR REPLACE RULE r1 AS ON INSERT TO s.t DO ALSO INSERT INTO s.log VALUES (NEW.id, 'ins2')",
    "CREATE RULE r4 AS ON INSERT TO s.v DO INSTEAD INSERT INTO s.t (id, a) VALUES (NEW.id, NEW.a) \
     RETURNING id, a",
];

#[test]
fn a_rule_is_made_printed_renamed_and_dropped_as_18_6_makes_it() {
    let path = written("made", DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    for r in RULES {
        rows(&mut w, r);
    }
    assert_eq!(
        refused(&mut w, "CREATE RULE r5 AS ON SELECT TO s.t DO INSTEAD SELECT * FROM s.t"),
        (
            Some("42809"),
            "relation \"t\" cannot have ON SELECT rules\nDETAIL:  This operation is not supported \
             for tables."
                .to_string()
        )
    );
    assert_eq!(
        refused(&mut w, "CREATE RULE r1 AS ON INSERT TO s.t DO NOTHING"),
        (Some("42710"), "rule \"r1\" for relation \"t\" already exists".to_string())
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT rulename, ev_class::regclass, ev_type, is_instead, ev_enabled FROM pg_rewrite \
             WHERE ev_class IN ('s.t'::regclass, 's.v'::regclass) ORDER BY 1"
        ),
        ["_RETURN|s.v|1|t|O", "r1|s.t|3|f|O", "r2|s.t|2|t|O", "r3|s.t|4|t|O", "r4|s.v|3|t|O"]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT schemaname, tablename, rulename, definition FROM pg_rules WHERE schemaname = 's' \
             ORDER BY rulename"
        ),
        [
            "s|t|r1|CREATE RULE r1 AS\n    ON INSERT TO s.t DO  INSERT INTO s.log (id, what)\n  VALUES (new.id, 'ins2'::text);",
            "s|t|r2|CREATE RULE r2 AS\n    ON UPDATE TO s.t\n   WHERE (old.n > 0) DO INSTEAD NOTHING;",
            "s|t|r3|CREATE RULE r3 AS\n    ON DELETE TO s.t DO INSTEAD ( INSERT INTO s.log (id, what)\n  VALUES (old.id, 'del'::text);\n INSERT INTO s.log (id, what)\n  VALUES (old.id, 'del2'::text);\n);",
            "s|v|r4|CREATE RULE r4 AS\n    ON INSERT TO s.v DO INSTEAD  INSERT INTO s.t (id, a)\n  VALUES (new.id, new.a)\n  RETURNING t.id,\n    t.a;",
        ]
    );
    assert_eq!(
        rows(&mut w, "SELECT pg_get_ruledef(oid), pg_get_ruledef(oid, true) FROM pg_rewrite WHERE rulename = 'r2'"),
        ["CREATE RULE r2 AS\n    ON UPDATE TO s.t\n   WHERE (old.n > 0) DO INSTEAD NOTHING;|CREATE RULE r2 AS\n    ON UPDATE TO s.t\n   WHERE old.n > 0 DO INSTEAD NOTHING;"]
    );
    rows(&mut w, "COMMENT ON RULE r2 ON s.t IS 'upd'");
    rows(&mut w, "ALTER RULE r2 ON s.t RENAME TO r2b");
    assert_eq!(
        rows(&mut w, "SELECT obj_description(oid, 'pg_rewrite') FROM pg_rewrite WHERE rulename = 'r2b'"),
        ["upd"]
    );
    rows(&mut w, "ALTER TABLE s.t DISABLE RULE r2b");
    rows(&mut w, "ALTER TABLE s.t ENABLE REPLICA RULE r3");
    rows(&mut w, "ALTER TABLE s.t ENABLE ALWAYS RULE r1");
    assert_eq!(
        rows(&mut w, "SELECT rulename, ev_enabled FROM pg_rewrite WHERE ev_class = 's.t'::regclass ORDER BY 1"),
        ["r1|A", "r2b|D", "r3|R"]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT classid::regclass, refclassid::regclass, refobjid::regclass, refobjsubid, deptype \
             FROM pg_depend WHERE classid = 'pg_rewrite'::regclass AND objid = (SELECT oid FROM \
             pg_rewrite WHERE rulename = 'r1') ORDER BY 2, 3, 4"
        ),
        [
            "pg_rewrite|pg_class|s.t|0|a",
            "pg_rewrite|pg_class|s.t|1|n",
            "pg_rewrite|pg_class|s.log|1|n",
            "pg_rewrite|pg_class|s.log|2|n",
        ]
    );
    assert_eq!(
        refused(&mut w, "DROP TABLE s.log"),
        (
            Some("2BP01"),
            "cannot drop table s.log because other objects depend on it\nDETAIL:  rule r1 on table s.t \
             depends on table s.log\nrule r3 on table s.t depends on table s.log\nHINT:  Use DROP \
             ... CASCADE to drop the dependent objects too."
                .to_string()
        )
    );
    // A write a rule acts on runs its actions; one whose rule is disabled is the write alone.
    rows(&mut w, "INSERT INTO s.t VALUES (1, 'a', 1)");
    assert_eq!(rows(&mut w, "SELECT id, what FROM s.log"), ["1|ins2"]);
    rows(&mut w, "UPDATE s.t SET a = 'b'");
    rows(&mut w, "DROP RULE r2b ON s.t");
    assert_eq!(
        noticed(&mut w, "DROP RULE IF EXISTS nope ON s.t"),
        ["NOTICE:  rule \"nope\" for relation \"s.t\" does not exist, skipping"]
    );
    assert_eq!(
        refused(&mut w, "DROP RULE nope ON s.t"),
        (Some("42704"), "rule \"nope\" for relation \"t\" does not exist".to_string())
    );
    // A relation an action writes renamed: the action follows it.
    rows(&mut w, "ALTER TABLE s.log RENAME TO log2");
    assert_eq!(
        rows(&mut w, "SELECT definition FROM pg_rules WHERE rulename = 'r1'"),
        ["CREATE RULE r1 AS\n    ON INSERT TO s.t DO  INSERT INTO s.log2 (id, what)\n  VALUES (new.id, 'ins2'::text);"]
    );
    rows(&mut w, "DROP TABLE s.log2 CASCADE");
    assert_eq!(rows(&mut w, "SELECT rulename FROM pg_rules WHERE schemaname = 's' ORDER BY 1"), ["r4"]);
}

#[test]
fn a_rule_is_refused_as_18_6_refuses_it() {
    let path = written("refused", DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    assert_eq!(
        refused(&mut w, "CREATE RULE r7 AS ON DELETE TO s.t DO INSERT INTO s.log VALUES (NEW.id)"),
        (Some("42P17"), "ON DELETE rule cannot use NEW".to_string())
    );
    assert_eq!(
        refused(&mut w, "CREATE RULE r8 AS ON INSERT TO s.t DO INSERT INTO s.log VALUES (NEW.id) RETURNING id"),
        (Some("0A000"), "RETURNING lists are not supported in non-INSTEAD rules".to_string())
    );
    assert_eq!(
        refused(&mut w, "CREATE RULE r9 AS ON INSERT TO s.v DO INSTEAD INSERT INTO s.t (id) VALUES (NEW.id) RETURNING id"),
        (Some("42P17"), "RETURNING list has too few entries".to_string())
    );
    assert_eq!(
        refused(&mut w, "CREATE RULE r6 AS ON INSERT TO s.t WHERE OLD.id > 0 DO NOTHING"),
        (
            Some("42P01"),
            "invalid reference to FROM-clause entry for table \"old\"\nDETAIL:  There is an entry \
             for table \"old\", but it cannot be referenced from this part of the query."
                .to_string()
        )
    );
}

const POLICIES: &[&str] = &[
    "CREATE POLICY p1 ON s.t USING (n > 0)",
    "CREATE POLICY p2 ON s.t AS RESTRICTIVE FOR UPDATE TO PUBLIC USING (a <> 'x') WITH CHECK (n < 100)",
    "CREATE POLICY p3 ON s.t FOR INSERT WITH CHECK (id > 0)",
    "CREATE POLICY p4 ON s.t FOR SELECT USING (true)",
    "CREATE POLICY p5 ON s.t FOR DELETE USING (id IN (SELECT id FROM s.log))",
];

const POLICY_ROWS: &str = "SELECT polname, polrelid::regclass, polcmd, polpermissive, polroles, \
     pg_get_expr(polqual, polrelid), pg_get_expr(polwithcheck, polrelid), obj_description(oid, \
     'pg_policy') FROM pg_policy ORDER BY 1";

#[test]
fn a_policy_is_made_altered_printed_and_dropped_as_18_6_makes_it() {
    let path = written("policies", DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    for p in POLICIES {
        rows(&mut w, p);
    }
    for (sql, code, words) in [
        ("CREATE POLICY p1 ON s.t USING (true)", "42710", "policy \"p1\" for table \"t\" already exists"),
        ("CREATE POLICY p6 ON s.t FOR INSERT USING (true)", "42601", "only WITH CHECK expression allowed for INSERT"),
        ("CREATE POLICY p7 ON s.t FOR SELECT WITH CHECK (true)", "42601", "WITH CHECK cannot be applied to SELECT or DELETE"),
        ("CREATE POLICY p8 ON s.v USING (true)", "42809", "\"v\" is not a table"),
    ] {
        assert_eq!(refused(&mut w, sql), (Some(code), words.to_string()), "{sql}");
    }
    assert_eq!(
        rows(&mut w, POLICY_ROWS),
        [
            "p1|s.t|*|t|{0}|(n > 0)||",
            "p2|s.t|w|f|{0}|(a <> 'x'::text)|(n < 100)|",
            "p3|s.t|a|t|{0}||(id > 0)|",
            "p4|s.t|r|t|{0}|true||",
            "p5|s.t|d|t|{0}|(id IN ( SELECT log.id\n   FROM s.log))||",
        ]
    );
    rows(&mut w, "ALTER POLICY p1 ON s.t RENAME TO p1b");
    rows(&mut w, "ALTER POLICY p1b ON s.t USING (n > 1)");
    rows(&mut w, "ALTER POLICY p2 ON s.t WITH CHECK (n < 50)");
    assert_eq!(
        refused(&mut w, "ALTER POLICY p3 ON s.t USING (true)"),
        (Some("42601"), "only WITH CHECK expression allowed for INSERT".to_string())
    );
    rows(&mut w, "COMMENT ON POLICY p1b ON s.t IS 'pol'");
    rows(&mut w, "ALTER TABLE s.t ENABLE ROW LEVEL SECURITY");
    rows(&mut w, "ALTER TABLE s.t FORCE ROW LEVEL SECURITY");
    assert_eq!(
        rows(&mut w, "SELECT relrowsecurity, relforcerowsecurity FROM pg_class WHERE oid = 's.t'::regclass"),
        ["t|t"]
    );
    assert_eq!(
        rows(&mut w, POLICY_ROWS)[..2],
        ["p1b|s.t|*|t|{0}|(n > 1)||pol", "p2|s.t|w|f|{0}|(a <> 'x'::text)|(n < 50)|"]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT classid::regclass, refobjid::regclass, refobjsubid, deptype FROM pg_depend \
             WHERE classid = 'pg_policy'::regclass ORDER BY 2, 3, 4"
        ),
        [
            "pg_policy|s.t|0|a",
            "pg_policy|s.t|0|a",
            "pg_policy|s.t|0|a",
            "pg_policy|s.t|0|a",
            "pg_policy|s.t|0|a",
            "pg_policy|s.t|1|n",
            "pg_policy|s.t|1|n",
            "pg_policy|s.t|2|n",
            "pg_policy|s.t|3|n",
            "pg_policy|s.t|3|n",
            "pg_policy|s.log|1|n",
        ]
    );
    rows(&mut w, "DROP POLICY p4 ON s.t");
    assert_eq!(
        noticed(&mut w, "DROP POLICY IF EXISTS nope ON s.t"),
        ["NOTICE:  policy \"nope\" for relation \"s.t\" does not exist, skipping"]
    );
    assert_eq!(
        refused(&mut w, "DROP POLICY nope ON s.t"),
        (Some("42704"), "policy \"nope\" for table \"t\" does not exist".to_string())
    );
    assert_eq!(
        refused(&mut w, "ALTER TABLE s.t DROP COLUMN n"),
        (
            Some("2BP01"),
            "cannot drop column n of table s.t because other objects depend on it\nDETAIL:  policy p1b on \
             table s.t depends on column n of table s.t\npolicy p2 on table s.t depends on column n \
             of table s.t\nHINT:  Use DROP ... CASCADE to drop the dependent objects too."
                .to_string()
        )
    );
    rows(&mut w, "ALTER TABLE s.t DROP COLUMN n CASCADE");
    assert_eq!(rows(&mut w, "SELECT polname FROM pg_policy ORDER BY 1"), ["p3", "p5"]);
}

#[test]
fn a_column_a_rule_or_a_policy_names_is_renamed_inside_them_as_18_6_renames_it() {
    let path = written("renamed", DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    for m in [
        "CREATE RULE r1 AS ON UPDATE TO s.t WHERE OLD.n > 0 AND NEW.a <> 'z' DO INSTEAD NOTHING",
        "CREATE RULE r2 AS ON INSERT TO s.t DO ALSO INSERT INTO s.log VALUES (NEW.n, NEW.a)",
        "CREATE RULE r3 AS ON DELETE TO s.log DO ALSO DELETE FROM s.t WHERE t.n = OLD.id",
        "CREATE RULE r4 AS ON INSERT TO s.v DO INSTEAD INSERT INTO s.t (id, a) VALUES (NEW.id, NEW.a)",
        "CREATE POLICY p1 ON s.t USING (n > 0) WITH CHECK (a IS NOT NULL AND n < 10)",
        "CREATE POLICY p2 ON s.log FOR SELECT USING (EXISTS (SELECT 1 FROM s.t WHERE t.n > 0))",
        "ALTER TABLE s.t RENAME COLUMN n TO nn",
        "ALTER TABLE s.v RENAME COLUMN a TO aa",
        "ALTER TABLE s.t RENAME COLUMN a TO b",
    ] {
        rows(&mut w, m);
    }
    let rules = "SELECT rulename, pg_get_ruledef(oid) FROM pg_rewrite WHERE ev_class IN \
                 ('s.t'::regclass, 's.log'::regclass, 's.v'::regclass) AND rulename <> '_RETURN' \
                 ORDER BY 1";
    let policies = "SELECT polname, pg_get_expr(polqual, polrelid), pg_get_expr(polwithcheck, \
                    polrelid) FROM pg_policy ORDER BY 1";
    let want_rules = [
        "r1|CREATE RULE r1 AS\n    ON UPDATE TO s.t\n   WHERE ((old.nn > 0) AND (new.b <> 'z'::text)) DO INSTEAD NOTHING;",
        "r2|CREATE RULE r2 AS\n    ON INSERT TO s.t DO  INSERT INTO s.log (id, what)\n  VALUES (new.nn, new.b);",
        "r3|CREATE RULE r3 AS\n    ON DELETE TO s.log DO  DELETE FROM s.t\n  WHERE (t.nn = old.id);",
        "r4|CREATE RULE r4 AS\n    ON INSERT TO s.v DO INSTEAD  INSERT INTO s.t (id, b)\n  VALUES (new.id, new.aa);",
    ];
    let want_policies = [
        "p1|(nn > 0)|((b IS NOT NULL) AND (nn < 10))",
        "p2|(EXISTS ( SELECT 1\n   FROM s.t\n  WHERE (t.nn > 0)))|",
    ];
    assert_eq!(rows(&mut w, rules), want_rules);
    assert_eq!(rows(&mut w, policies), want_policies);
    // The texts kept are read again as the file is opened.
    drop(w);
    let mut w = Snail::open_writing(&path).unwrap();
    assert_eq!(rows(&mut w, rules), want_rules);
    assert_eq!(rows(&mut w, policies), want_policies);
    // A column of the policy's table read inside its subquery prints by the table's name, and a
    // subquery's own reading of the table by a name of its own.
    rows(&mut w, "CREATE POLICY p3 ON s.log FOR SELECT USING (EXISTS (SELECT 1 FROM s.t WHERE t.nn = log.id))");
    rows(&mut w, "CREATE POLICY p4 ON s.log FOR SELECT USING (EXISTS (SELECT 1 FROM s.log WHERE log.id > 0))");
    let subqueries = "SELECT polname, pg_get_expr(polqual, polrelid) FROM pg_policy WHERE polname IN ('p3', \
                      'p4') ORDER BY 1";
    assert_eq!(
        rows(&mut w, subqueries),
        [
            "p3|(EXISTS ( SELECT 1\n   FROM s.t\n  WHERE (t.nn = log.id)))",
            "p4|(EXISTS ( SELECT 1\n   FROM s.log log_1\n  WHERE (log_1.id > 0)))",
        ]
    );
    rows(&mut w, "ALTER TABLE s.t RENAME COLUMN nn TO n");
    rows(&mut w, "ALTER TABLE s.log RENAME COLUMN id TO ident");
    let want = [
        "p3|(EXISTS ( SELECT 1\n   FROM s.t\n  WHERE (t.n = log.ident)))",
        "p4|(EXISTS ( SELECT 1\n   FROM s.log log_1\n  WHERE (log_1.ident > 0)))",
    ];
    assert_eq!(rows(&mut w, subqueries), want);
    drop(w);
    let mut w = Snail::open_writing(&path).unwrap();
    assert_eq!(rows(&mut w, subqueries), want);
}

#[test]
fn pg_policies_answers_as_18_6_answers_it() {
    let path = written("pg-policies", DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    for m in [
        "CREATE POLICY q1 ON s.t FOR SELECT USING (true)",
        "CREATE POLICY q2 ON s.t AS RESTRICTIVE FOR UPDATE TO public USING (n > 0) WITH CHECK (a <> 'x')",
        "CREATE POLICY q3 ON s.log FOR INSERT WITH CHECK (id IS NOT NULL)",
    ] {
        rows(&mut w, m);
    }
    assert_eq!(
        rows(
            &mut w,
            "SELECT schemaname, tablename, policyname, permissive, roles, cmd, qual, with_check FROM \
             pg_policies WHERE schemaname = 's' ORDER BY 2, 3"
        ),
        [
            "s|log|q3|PERMISSIVE|{public}|INSERT||(id IS NOT NULL)",
            "s|t|q1|PERMISSIVE|{public}|SELECT|true|",
            "s|t|q2|RESTRICTIVE|{public}|UPDATE|(n > 0)|(a <> 'x'::text)",
        ]
    );
}

#[test]
fn a_policy_to_a_role_is_made_as_18_6_makes_it() {
    let path = written("policy-roles", DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "CREATE POLICY p1 ON s.t TO pg_monitor, pg_read_all_data USING (id > 0)");
    assert_eq!(
        noticed(&mut w, "CREATE POLICY p2 ON s.t FOR SELECT TO PUBLIC, pg_monitor USING (true)"),
        ["WARNING:  ignoring specified roles other than PUBLIC\nHINT:  All roles are members of the PUBLIC role."]
    );
    let missing = (Some("42704"), "role \"nobody\" does not exist".to_string());
    assert_eq!(refused(&mut w, "CREATE POLICY p3 ON s.t TO nobody USING (true)"), missing);
    rows(&mut w, "CREATE POLICY p4 ON s.t TO pg_signal_backend, pg_monitor, pg_signal_backend USING (n > 1)");
    rows(&mut w, "CREATE POLICY p5 ON s.t TO public");
    assert_eq!(
        rows(&mut w, "SELECT polname, polroles, polroles::regrole[] FROM pg_policy ORDER BY 1"),
        [
            "p1|{3373,6181}|{pg_monitor,pg_read_all_data}",
            "p2|{0}|{-}",
            "p4|{4200,3373,4200}|{pg_signal_backend,pg_monitor,pg_signal_backend}",
            "p5|{0}|{-}",
        ]
    );
    let listed = "SELECT policyname, permissive, roles, cmd, qual, with_check FROM pg_policies WHERE \
                  schemaname = 's' ORDER BY 1";
    assert_eq!(
        rows(&mut w, listed),
        [
            "p1|PERMISSIVE|{pg_monitor,pg_read_all_data}|ALL|(id > 0)|",
            "p2|PERMISSIVE|{public}|SELECT|true|",
            "p4|PERMISSIVE|{pg_monitor,pg_signal_backend}|ALL|(n > 1)|",
            "p5|PERMISSIVE|{public}|ALL||",
        ]
    );
    rows(&mut w, "ALTER POLICY p1 ON s.t TO pg_maintain");
    assert_eq!(refused(&mut w, "ALTER POLICY p5 ON s.t TO nobody"), missing);
    rows(&mut w, "ALTER POLICY p2 ON s.t TO PUBLIC");
    let regroles = "SELECT polname, polroles::regrole[] FROM pg_policy ORDER BY 1";
    let want = [
        "p1|{pg_maintain}",
        "p2|{-}",
        "p4|{pg_signal_backend,pg_monitor,pg_signal_backend}",
        "p5|{-}",
    ];
    assert_eq!(rows(&mut w, regroles), want);
    // No role is depended on: pg_depend holds no row of a policy on anything but a relation.
    assert_eq!(
        rows(
            &mut w,
            "SELECT count(*) FROM pg_depend WHERE classid = 'pg_policy'::regclass AND refclassid <> \
             'pg_class'::regclass"
        ),
        ["0"]
    );
    // The roles kept are read again as the file is opened.
    drop(w);
    let mut w = Snail::open_writing(&path).unwrap();
    assert_eq!(rows(&mut w, regroles), want);
    let (_, e) = refused(&mut w, "CREATE POLICY p6 ON s.t TO CURRENT_USER");
    assert!(e.contains("the session's role is the server's own"), "{e}");
}

const ACTING: &str = "CREATE SCHEMA s; \
     CREATE TABLE s.t (id int PRIMARY KEY, a text, b text, v tsvector, n numeric); \
     CREATE TABLE s.log (id int, what text);";

/// A session on a snail holding `s.t`'s two rows, `s` on its search path.
fn acting(name: &str) -> Snail {
    let mut w = Snail::open_writing(&written(name, ACTING)).unwrap();
    rows(&mut w, "SET search_path = s, public");
    rows(&mut w, "INSERT INTO t VALUES (1, 'a cat', 'the dogs', NULL, 1.0), (2, 'b', NULL, NULL, 2)");
    w
}

/// The rows a write inserted, updated or deleted, as its command tag counts them.
fn counted(w: &mut Snail, sql: &str) -> u64 {
    w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).rows
}

#[test]
fn a_rule_acts_on_a_write_as_18_6_rewrites_it() {
    // DO ALSO on INSERT: the write first, then the action over each row it wrote.
    let mut w = acting("also");
    rows(&mut w, "CREATE RULE r1 AS ON INSERT TO s.t DO ALSO INSERT INTO s.log VALUES (new.id, new.a || '/' || coalesce(new.b, '-'))");
    assert_eq!(counted(&mut w, "INSERT INTO t (id, a) VALUES (3, 'x'), (4, 'y')"), 2);
    assert_eq!(counted(&mut w, "INSERT INTO t (id, a, b) SELECT id + 10, a, 'z' FROM t WHERE id < 3"), 2);
    assert_eq!(rows(&mut w, "SELECT id, what FROM log ORDER BY id"), ["3|x/-", "4|y/-", "11|a cat/z", "12|b/z"]);
    // Its WHERE on NEW; an action reading the table sees the write's rows.
    let mut w = acting("where");
    rows(&mut w, "CREATE RULE r1 AS ON INSERT TO s.t WHERE new.id > 3 DO ALSO INSERT INTO s.log SELECT new.id, (SELECT count(*) FROM s.t)::text");
    assert_eq!(counted(&mut w, "INSERT INTO t (id, a) VALUES (3, 'x'), (4, 'y'), (5, 'z')"), 3);
    assert_eq!(rows(&mut w, "SELECT id, what FROM log ORDER BY id"), ["4|5", "5|5"]);
    // NEW of a column the INSERT leaves to its default.
    let mut w = acting("default");
    rows(&mut w, "ALTER TABLE t ALTER COLUMN b SET DEFAULT 'bee'");
    rows(&mut w, "CREATE RULE r1 AS ON INSERT TO s.t DO ALSO INSERT INTO s.log VALUES (new.id, new.b)");
    rows(&mut w, "INSERT INTO t (id, a) VALUES (3, 'x')");
    assert_eq!(refused(&mut w, "INSERT INTO t DEFAULT VALUES").0, Some("23502"));
    assert_eq!(rows(&mut w, "SELECT id, what FROM log ORDER BY id"), ["3|bee"]);
    // UPDATE and DELETE: each action before the write, over the rows it takes.
    let mut w = acting("before");
    rows(&mut w, "CREATE RULE ru AS ON UPDATE TO s.t DO ALSO INSERT INTO s.log SELECT old.id, old.a || '>' || new.a || ' ' || (SELECT string_agg(a, ',' ORDER BY id) FROM s.t)");
    rows(&mut w, "CREATE RULE rd AS ON DELETE TO s.t DO ALSO INSERT INTO s.log SELECT old.id, 'del ' || (SELECT count(*) FROM s.t)");
    assert_eq!(counted(&mut w, "UPDATE t SET a = a || '!' WHERE id <= 2"), 2);
    assert_eq!(counted(&mut w, "DELETE FROM t WHERE id = 1"), 1);
    assert_eq!(
        rows(&mut w, "SELECT id, what FROM log ORDER BY id, what"),
        ["1|a cat>a cat! a cat,b", "1|del 2", "2|b>b! a cat,b"]
    );
    assert_eq!(rows(&mut w, "SELECT id, a FROM t ORDER BY id"), ["2|b!"]);
    // An unconditional INSTEAD: the write left out, its count the last INSTEAD action's of its kind.
    let mut w = acting("instead");
    rows(&mut w, "CREATE RULE ri AS ON UPDATE TO s.t DO INSTEAD INSERT INTO s.log VALUES (old.id, new.a)");
    assert_eq!(counted(&mut w, "UPDATE t SET a = 'q'"), 0);
    rows(&mut w, "CREATE RULE rn AS ON DELETE TO s.t DO INSTEAD NOTHING");
    assert_eq!(counted(&mut w, "DELETE FROM t"), 0);
    assert_eq!(rows(&mut w, "SELECT id, what FROM log ORDER BY id"), ["1|q", "2|q"]);
    assert_eq!(rows(&mut w, "SELECT id, a FROM t ORDER BY id"), ["1|a cat", "2|b"]);
    // A conditional INSTEAD: the write kept to the rows its WHERE is not true of.
    let mut w = acting("conditional");
    rows(&mut w, "CREATE RULE ru AS ON UPDATE TO s.t WHERE old.n > 1 AND new.a <> old.a DO INSTEAD INSERT INTO s.log VALUES (old.id, 'kept ' || new.a)");
    assert_eq!(counted(&mut w, "UPDATE t SET a = a || '!'"), 1);
    rows(&mut w, "CREATE RULE rd AS ON DELETE TO s.t WHERE old.b IS NULL DO INSTEAD UPDATE s.log SET what = what || ' (del)' WHERE id = old.id");
    assert_eq!(counted(&mut w, "DELETE FROM t"), 1);
    assert_eq!(rows(&mut w, "SELECT id, what FROM log ORDER BY id"), ["2|kept b! (del)"]);
    assert_eq!(rows(&mut w, "SELECT id, a FROM t ORDER BY id"), ["2|b"]);
    let mut w = acting("nulls");
    rows(&mut w, "CREATE RULE rc AS ON INSERT TO s.t WHERE new.id > 5 DO INSTEAD INSERT INTO s.log VALUES (new.id, 'instead')");
    assert_eq!(
        refused(&mut w, "INSERT INTO t (id, a) VALUES (5, 'five'), (6, 'six'), (NULL::int + 7, 'null')").0,
        Some("23502")
    );
    assert_eq!(counted(&mut w, "INSERT INTO t (id, a) VALUES (8, 'eight')"), 0);
    assert_eq!(rows(&mut w, "SELECT id, what FROM log ORDER BY id"), ["8|instead"]);
    // An action naming neither OLD nor NEW runs once under a write with no WHERE, else on each row.
    let mut w = acting("once");
    rows(&mut w, "CREATE RULE ru AS ON UPDATE TO s.t DO ALSO INSERT INTO s.log VALUES (0, 'once')");
    let mut seen = Vec::new();
    for sql in [
        "UPDATE t SET n = n + 1",
        "UPDATE t SET n = n + 1 WHERE id > 0",
        "UPDATE t SET n = n + 1 WHERE false",
        "UPDATE t SET n = n + 1 WHERE id > 5",
    ] {
        rows(&mut w, sql);
        seen.extend(rows(&mut w, "SELECT count(*) FROM log"));
    }
    assert_eq!(seen, ["1", "3", "3", "3"]);
    // Two rules act in the order of their names.
    let mut w = acting("names");
    rows(&mut w, "CREATE RULE b AS ON INSERT TO s.t DO ALSO INSERT INTO s.log VALUES (new.id, 'b')");
    rows(&mut w, "CREATE RULE a AS ON INSERT TO s.t DO ALSO UPDATE s.log SET what = what || '+a' WHERE id = new.id");
    rows(&mut w, "INSERT INTO t (id, a) VALUES (7, 'seven'), (9, 'nine')");
    assert_eq!(rows(&mut w, "SELECT id, what FROM log ORDER BY id, what"), ["7|b", "9|b"]);
}

#[test]
fn a_view_is_written_through_its_rules_and_a_rule_acts_as_the_replication_role_makes_it() {
    let mut w = acting("view");
    rows(&mut w, "CREATE VIEW tv AS SELECT id, a FROM t");
    rows(&mut w, "CREATE RULE vi AS ON INSERT TO s.tv DO INSTEAD INSERT INTO s.t (id, a) VALUES (new.id, upper(new.a))");
    rows(&mut w, "CREATE RULE vu AS ON UPDATE TO s.tv DO INSTEAD UPDATE s.t SET a = new.a || '?' WHERE id = old.id");
    rows(&mut w, "CREATE RULE vd AS ON DELETE TO s.tv DO INSTEAD DELETE FROM s.t WHERE id = old.id");
    assert_eq!(counted(&mut w, "INSERT INTO tv VALUES (5, 'five')"), 1);
    assert_eq!(counted(&mut w, "UPDATE tv SET a = 'w' WHERE id >= 2"), 2);
    assert_eq!(counted(&mut w, "DELETE FROM tv WHERE id = 1"), 1);
    assert_eq!(rows(&mut w, "SELECT id, a FROM t ORDER BY id"), ["2|w?", "5|w?"]);
    // Each rule as the role makes it act; a disabled one never.
    let mut w = acting("role");
    for r in ["r1", "r2", "r3"] {
        rows(&mut w, &format!("CREATE RULE {r} AS ON INSERT TO s.t DO ALSO INSERT INTO s.log VALUES (new.id, '{r}')"));
    }
    rows(&mut w, "ALTER TABLE t ENABLE REPLICA RULE r2");
    rows(&mut w, "ALTER TABLE t ENABLE ALWAYS RULE r3");
    rows(&mut w, "INSERT INTO t (id, a) VALUES (5, 'o')");
    rows(&mut w, "SET session_replication_role = replica");
    rows(&mut w, "INSERT INTO t (id, a) VALUES (6, 'r')");
    rows(&mut w, "ALTER TABLE t DISABLE RULE r3");
    rows(&mut w, "INSERT INTO t (id, a) VALUES (7, 'r')");
    assert_eq!(
        rows(&mut w, "SELECT id, what FROM log ORDER BY id, what"),
        ["5|r1", "5|r3", "6|r2", "6|r3", "7|r2"]
    );
    // Refused as 18.6 refuses them.
    let mut w = acting("refused");
    rows(&mut w, "CREATE RULE r1 AS ON INSERT TO s.log DO ALSO INSERT INTO s.log VALUES (new.id + 100, 'again')");
    assert_eq!(
        refused(&mut w, "INSERT INTO log VALUES (1, 'x')"),
        (Some("42P17"), "infinite recursion detected in rules for relation \"log\"".to_string())
    );
    rows(&mut w, "DROP RULE r1 ON log");
    rows(&mut w, "CREATE RULE r3 AS ON UPDATE TO s.log DO ALSO NOTHING");
    assert_eq!(
        refused(&mut w, "INSERT INTO log VALUES (1, 'x') ON CONFLICT DO NOTHING"),
        (
            Some("0A000"),
            "INSERT with ON CONFLICT clause cannot be used with table that has INSERT or UPDATE \
             rules"
                .to_string()
        )
    );
    rows(&mut w, "CREATE RULE vu AS ON UPDATE TO s.t DO INSTEAD NOTHING");
    assert_eq!(
        refused(&mut w, "UPDATE t SET a = 'z' RETURNING id"),
        (
            Some("0A000"),
            "cannot perform UPDATE RETURNING on relation \"t\"\nHINT:  You need an unconditional \
             ON UPDATE DO INSTEAD rule with a RETURNING clause."
                .to_string()
        )
    );
    rows(&mut w, "CREATE VIEW tv AS SELECT id, a FROM t");
    rows(&mut w, "CREATE RULE vc AS ON DELETE TO s.tv WHERE old.id > 1 DO INSTEAD DELETE FROM s.t WHERE id = old.id");
    assert_eq!(
        refused(&mut w, "DELETE FROM tv"),
        (
            Some("55000"),
            "cannot delete from view \"tv\"\nDETAIL:  Views with conditional DO INSTEAD rules are \
             not automatically updatable.\nHINT:  To enable deleting from the view, provide an \
             INSTEAD OF DELETE trigger or an unconditional ON DELETE DO INSTEAD rule."
                .to_string()
        )
    );
}

#[test]
fn a_rules_actions_are_bound_along_the_search_path_as_it_is_made() {
    let mut w = acting("bound");
    rows(&mut w, "CREATE RULE r2 AS ON INSERT TO t DO ALSO INSERT INTO log VALUES (new.id, 'y')");
    assert_eq!(counted(&mut w, "INSERT INTO t (id, a) VALUES (3, 'x')"), 1);
    rows(&mut w, "SET search_path = public");
    assert_eq!(counted(&mut w, "INSERT INTO s.t (id, a) VALUES (4, 'x')"), 1);
    assert_eq!(rows(&mut w, "SELECT id, what FROM s.log ORDER BY id"), ["3|y", "4|y"]);
}

#[test]
fn a_rules_recursion_is_refused_before_on_conflict_and_new_of_an_identity_is_drawn_again() {
    // The actions are rewritten before ON CONFLICT is read (W202).
    let mut w = acting("recursed");
    rows(&mut w, "CREATE RULE r1 AS ON INSERT TO s.log DO ALSO INSERT INTO s.log VALUES (new.id + 100, 'again')");
    rows(&mut w, "CREATE RULE r2 AS ON INSERT TO s.t DO ALSO INSERT INTO s.log VALUES (new.id, 'y')");
    let recursion = (Some("42P17"), "infinite recursion detected in rules for relation \"log\"".to_string());
    assert_eq!(refused(&mut w, "INSERT INTO s.t (id, a) VALUES (1, 'x') ON CONFLICT (id) DO NOTHING"), recursion);
    assert_eq!(refused(&mut w, "INSERT INTO s.t (id, a) VALUES (1, 'x')"), recursion);
    // NEW of an identity column the INSERT leaves out is its next value, drawn again (W203).
    let mut w = acting("identity");
    rows(&mut w, "CREATE TABLE ti (id int GENERATED ALWAYS AS IDENTITY, a text)");
    rows(&mut w, "CREATE RULE ri AS ON INSERT TO s.ti DO ALSO INSERT INTO s.log VALUES (new.id, new.a)");
    assert_eq!(rows(&mut w, "INSERT INTO ti (a) VALUES ('x'), ('y') RETURNING id"), ["1", "2"]);
    assert_eq!(rows(&mut w, "SELECT id, what FROM log ORDER BY id"), ["3|x", "4|y"]);
    assert_eq!(
        rows(&mut w, "SELECT attidentity, pg_get_serial_sequence('s.ti', 'id') FROM pg_attribute WHERE attrelid = 's.ti'::regclass AND attname = 'id'"),
        ["a|s.ti_id_seq"]
    );
}

#[test]
fn a_write_in_a_with_its_rules_make_other_than_one_statement_is_refused_as_18_6_refuses_it() {
    let unsupported = |what: &str| {
        (Some("0A000"), format!("{what} rules are not supported for data-modifying statements in WITH"))
    };
    let several = (
        Some("0A000"),
        "WITH cannot be used in a query that is rewritten by rules into multiple queries".to_string(),
    );
    let returning = |word: &str| {
        (
            Some("0A000"),
            format!(
                "cannot perform {word} RETURNING on relation \"t\"\nHINT:  You need an unconditional \
                 ON {word} DO INSTEAD rule with a RETURNING clause."
            ),
        )
    };
    let mut w = acting("with-also");
    rows(&mut w, "CREATE RULE r1 AS ON INSERT TO s.t DO ALSO INSERT INTO s.log VALUES (new.id, 'also')");
    assert_eq!(refused(&mut w, "WITH w AS (INSERT INTO t (id, a) VALUES (5, 'w') RETURNING id) SELECT id FROM w"), unsupported("DO ALSO"));
    assert_eq!(refused(&mut w, "WITH x AS (SELECT 6 AS i) INSERT INTO t (id, a) SELECT i, 'q' FROM x"), several);
    assert_eq!(rows(&mut w, "WITH w AS (UPDATE t SET a = 'u' WHERE id = 1 RETURNING id) SELECT id FROM w"), ["1"]);
    assert_eq!(rows(&mut w, "SELECT count(*) FROM log"), ["0"]);
    let mut w = acting("with-conditional");
    rows(&mut w, "CREATE RULE r1 AS ON INSERT TO s.t WHERE new.id > 4 DO INSTEAD INSERT INTO s.log VALUES (new.id, 'cond')");
    assert_eq!(refused(&mut w, "WITH w AS (INSERT INTO t (id, a) VALUES (5, 'w') RETURNING id) SELECT id FROM w"), returning("INSERT"));
    assert_eq!(refused(&mut w, "WITH w AS (INSERT INTO t (id, a) VALUES (5, 'w')) SELECT 1"), unsupported("conditional DO INSTEAD"));
    assert_eq!(refused(&mut w, "WITH x AS (SELECT 6 AS i) INSERT INTO t (id, a) SELECT i, 'q' FROM x"), several);
    let mut w = acting("with-nothing");
    rows(&mut w, "CREATE RULE r1 AS ON DELETE TO s.t DO INSTEAD NOTHING");
    assert_eq!(refused(&mut w, "WITH w AS (DELETE FROM t WHERE id = 1 RETURNING id) SELECT id FROM w"), returning("DELETE"));
    assert_eq!(refused(&mut w, "WITH w AS (DELETE FROM t WHERE id = 1) SELECT 1"), unsupported("DO INSTEAD NOTHING"));
    let mut w = acting("with-multi");
    rows(&mut w, "CREATE RULE r1 AS ON DELETE TO s.t DO INSTEAD (INSERT INTO s.log VALUES (old.id, 'a'); INSERT INTO s.log VALUES (old.id, 'b'))");
    assert_eq!(refused(&mut w, "WITH w AS (DELETE FROM t WHERE id = 1) SELECT 1"), unsupported("multi-statement DO INSTEAD"));
    assert_eq!(refused(&mut w, "WITH x AS (SELECT 1 AS i) DELETE FROM t WHERE id IN (SELECT i FROM x)"), several);
}

#[test]
fn a_prepared_write_its_rules_act_on_is_rewritten_as_18_6_rewrites_it() {
    let mut w = acting("execute");
    rows(&mut w, "CREATE RULE ri AS ON INSERT TO s.t DO INSTEAD INSERT INTO s.log VALUES (new.id, 'ins ' || new.a)");
    rows(&mut w, "CREATE RULE ru AS ON UPDATE TO s.t DO ALSO INSERT INTO s.log VALUES (old.id, 'upd ' || new.a)");
    rows(&mut w, "PREPARE pi(int, text) AS INSERT INTO t (id, a) VALUES ($1, $2)");
    assert_eq!(counted(&mut w, "EXECUTE pi(5, 'x')"), 1);
    rows(&mut w, "PREPARE pu(text) AS UPDATE t SET a = $1 WHERE id = 1");
    rows(&mut w, "EXECUTE pu('y')");
    assert_eq!(rows(&mut w, "SELECT id, a FROM t ORDER BY id"), ["1|y", "2|b"]);
    assert_eq!(rows(&mut w, "SELECT id, what FROM log ORDER BY id, what"), ["1|upd y", "5|ins x"]);
}

#[test]
fn a_write_in_a_with_its_rules_make_one_statement_is_rewritten_as_18_6_rewrites_it() {
    let mut w = acting("with-instead");
    rows(&mut w, "CREATE RULE r1 AS ON DELETE TO s.t DO INSTEAD INSERT INTO s.log VALUES (old.id, 'gone')");
    assert_eq!(rows(&mut w, "WITH w AS (DELETE FROM t WHERE id = 1) SELECT count(*) FROM t"), ["2"]);
    assert_eq!(counted(&mut w, "WITH x AS (SELECT 2 AS i) DELETE FROM t WHERE id IN (SELECT i FROM x)"), 0);
    rows(&mut w, "WITH x AS (INSERT INTO log VALUES (7, 'x') RETURNING id) DELETE FROM t WHERE id IN (SELECT id - 6 FROM x)");
    assert_eq!(rows(&mut w, "SELECT id, what FROM log ORDER BY 1, 2"), ["1|gone", "1|gone", "2|gone", "7|x"]);
    assert_eq!(rows(&mut w, "SELECT count(*) FROM t"), ["2"]);
    let mut w = acting("with-select");
    rows(&mut w, "CREATE RULE r1 AS ON DELETE TO s.t DO INSTEAD INSERT INTO s.log SELECT old.id, 'sel'");
    rows(&mut w, "WITH x AS (SELECT 2 AS i) DELETE FROM t WHERE id IN (SELECT i FROM x)");
    assert_eq!(
        refused(&mut w, "WITH x AS (INSERT INTO log VALUES (7, 'x') RETURNING id) DELETE FROM t WHERE id IN (SELECT id - 6 FROM x)"),
        (
            Some("0A000"),
            "INSERT ... SELECT rule actions are not supported for queries having data-modifying statements in WITH".to_string()
        )
    );
    assert_eq!(rows(&mut w, "WITH w AS (DELETE FROM t WHERE id = 1) SELECT 1"), ["1"]);
    assert_eq!(rows(&mut w, "SELECT id, what FROM log ORDER BY 1, 2"), ["1|sel", "2|sel"]);
    let mut w = acting("with-instead-nothing");
    rows(&mut w, "CREATE RULE r1 AS ON DELETE TO s.t DO INSTEAD NOTHING");
    assert_eq!(counted(&mut w, "WITH x AS (SELECT 1 AS i) DELETE FROM t WHERE id IN (SELECT i FROM x)"), 0);
    rows(&mut w, "WITH x AS (INSERT INTO log VALUES (7, 'x') RETURNING id) DELETE FROM t WHERE id IN (SELECT id FROM x)");
    assert_eq!(rows(&mut w, "SELECT count(*) FROM log"), ["0"]);
    let mut w = acting("with-kept");
    rows(&mut w, "CREATE RULE r1 AS ON DELETE TO s.t WHERE old.id = 1 DO INSTEAD NOTHING");
    assert_eq!(rows(&mut w, "WITH w AS (DELETE FROM t) SELECT 1"), ["1"]);
    assert_eq!(rows(&mut w, "SELECT id FROM t ORDER BY 1"), ["1"]);
    let mut w = acting("with-also-nothing");
    rows(&mut w, "CREATE RULE r1 AS ON DELETE TO s.t DO ALSO NOTHING");
    assert_eq!(rows(&mut w, "WITH w AS (DELETE FROM t WHERE id = 1 RETURNING id) SELECT * FROM w"), ["1"]);
    assert_eq!(rows(&mut w, "SELECT id FROM t ORDER BY 1"), ["2"]);
    let mut w = acting("with-insert");
    rows(&mut w, "CREATE RULE r1 AS ON INSERT TO s.t DO INSTEAD INSERT INTO s.log VALUES (new.id, 'ins ' || new.a)");
    assert_eq!(rows(&mut w, "WITH w AS (INSERT INTO t (id, a) VALUES (5, 'w'), (6, 'v')) SELECT 1"), ["1"]);
    rows(&mut w, "WITH x AS (SELECT 8 AS i) INSERT INTO t (id, a) SELECT i, 'q' FROM x");
    assert_eq!(rows(&mut w, "SELECT id, what FROM log ORDER BY 1, 2"), ["5|ins w", "6|ins v", "8|ins q"]);
    assert_eq!(rows(&mut w, "SELECT count(*) FROM t"), ["2"]);
    let mut w = acting("with-update");
    rows(&mut w, "CREATE RULE r1 AS ON UPDATE TO s.t DO INSTEAD UPDATE s.log SET what = new.a WHERE log.id = old.id");
    rows(&mut w, "INSERT INTO log VALUES (1, 'one'), (2, 'two')");
    assert_eq!(rows(&mut w, "WITH w AS (UPDATE t SET a = 'u' WHERE id = 1) SELECT 1"), ["1"]);
    rows(&mut w, "WITH x AS (SELECT 2 AS i) UPDATE t SET a = 'v' FROM x WHERE t.id = x.i");
    assert_eq!(rows(&mut w, "SELECT id, what FROM log ORDER BY 1, 2"), ["1|u", "2|v"]);
    assert_eq!(rows(&mut w, "SELECT id, a FROM t ORDER BY 1"), ["1|a cat", "2|b"]);
}

#[test]
fn a_write_returns_its_rows_through_its_instead_rules_returning_as_18_6_returns_them() {
    let mut w = acting("returning");
    rows(&mut w, "CREATE TABLE q (id int, a text)");
    rows(&mut w, "INSERT INTO q VALUES (1, 'one'), (2, 'two')");
    rows(&mut w, "CREATE RULE rd AS ON DELETE TO s.q DO INSTEAD INSERT INTO s.log VALUES (old.id, 'gone ' || old.a) RETURNING log.id, log.what");
    rows(&mut w, "CREATE RULE ri AS ON INSERT TO s.q DO INSTEAD INSERT INTO s.log VALUES (new.id, 'ins ' || new.a) RETURNING *");
    rows(&mut w, "CREATE RULE ru AS ON UPDATE TO s.q DO INSTEAD UPDATE s.log SET what = new.a WHERE log.id = new.id RETURNING log.id, log.what || '!'");
    assert_eq!(rows(&mut w, "DELETE FROM q WHERE id = 1 RETURNING *"), ["1|gone one"]);
    assert_eq!(rows(&mut w, "DELETE FROM q WHERE id = 2 RETURNING a, id * 10 AS ten, q.a || '?'"), ["gone two|20|gone two?"]);
    assert_eq!(rows(&mut w, "INSERT INTO q VALUES (5, 'x'), (6, 'y') RETURNING id, a"), ["5|ins x", "6|ins y"]);
    assert_eq!(rows(&mut w, "WITH w AS (INSERT INTO q VALUES (7, 'z') RETURNING a) SELECT a FROM w"), ["ins z"]);
    assert_eq!(rows(&mut w, "UPDATE q SET a = 'up' WHERE id = 1 RETURNING *"), ["1|up!"]);
    assert_eq!(rows(&mut w, "WITH w AS (DELETE FROM q WHERE id = 1 RETURNING id) SELECT * FROM w"), ["1"]);
    assert_eq!(
        rows(&mut w, "SELECT id, what FROM log ORDER BY 1, 2"),
        ["1|gone one", "1|up", "2|gone two", "5|ins x", "6|ins y", "7|ins z"]
    );
    assert_eq!(rows(&mut w, "SELECT id, a FROM q ORDER BY 1"), ["1|one", "2|two"]);
    let mut w = acting("returning-delete");
    rows(&mut w, "CREATE TABLE q (id int, a text)");
    rows(&mut w, "CREATE RULE rd AS ON DELETE TO s.q DO INSTEAD DELETE FROM s.log WHERE log.id = old.id RETURNING log.id, log.what");
    rows(&mut w, "INSERT INTO log VALUES (1, 'l')");
    rows(&mut w, "INSERT INTO q VALUES (1, 'q')");
    assert_eq!(rows(&mut w, "DELETE FROM q RETURNING *"), ["1|l"]);
    assert_eq!(rows(&mut w, "SELECT count(*) FROM log"), ["0"]);
}

#[test]
fn an_action_s_returning_reads_old_and_new_as_18_6_reads_them() {
    let mut w = acting("returning-sides");
    rows(&mut w, "CREATE TABLE q (id int, a text)");
    // An INSERT's RETURNING reads its own rows: the rule's are out of reach.
    assert_eq!(
        refused(&mut w, "CREATE RULE ri AS ON INSERT TO s.q DO INSTEAD INSERT INTO s.log VALUES (new.id, 'n') RETURNING new.id, new.a"),
        (
            Some("42703"),
            "column new.a does not exist\nDETAIL:  There is a column named \"a\" in table \"new\", but it \
             cannot be referenced from this part of the query."
                .to_string()
        )
    );
    assert_eq!(
        refused(&mut w, "CREATE RULE rx AS ON DELETE TO s.q DO INSTEAD INSERT INTO s.log VALUES (old.id, 'n') RETURNING new.zz, log.what"),
        (Some("42703"), "column new.zz does not exist".to_string())
    );
    // An UPDATE's or a DELETE's reads the rule's.
    assert_eq!(
        refused(&mut w, "CREATE RULE ru AS ON UPDATE TO s.q DO INSTEAD UPDATE s.log SET what = new.a WHERE log.id = new.id RETURNING new.id, old.what"),
        (Some("42703"), "column old.what does not exist".to_string())
    );
    assert_eq!(
        refused(&mut w, "CREATE RULE ry AS ON DELETE TO s.q DO INSTEAD DELETE FROM s.log WHERE log.id = old.id RETURNING old.id, new.what"),
        (Some("42703"), "column new.what does not exist".to_string())
    );
    rows(&mut w, "CREATE RULE ri AS ON INSERT TO s.q DO INSTEAD INSERT INTO s.log VALUES (new.id, 'n') RETURNING new.id, new.what");
}

#[test]
fn a_write_s_returning_reads_old_and_new_through_its_rule_s_action_as_18_6_reads_them() {
    // An INSERT action's RETURNING reads its own rows: its `old` none.
    let mut w = acting("returning-through-insert");
    rows(&mut w, "CREATE TABLE q (id int, a text)");
    rows(&mut w, "INSERT INTO q VALUES (1, 'one'), (2, 'two'), (3, 'three')");
    rows(&mut w, "CREATE RULE rd AS ON DELETE TO s.q DO INSTEAD INSERT INTO s.log VALUES (old.id, 'gone') RETURNING old.id, log.what");
    assert_eq!(rows(&mut w, "DELETE FROM q WHERE id = 1 RETURNING *"), ["|gone"]);
    // The write's `old.c` and `new.c` read the action's entry for `c` on that side of its rows.
    assert_eq!(rows(&mut w, "DELETE FROM q WHERE id = 2 RETURNING old.id, new.id, a"), ["|2|gone"]);
    assert_eq!(
        rows(&mut w, "DELETE FROM q AS z WHERE id = 3 RETURNING old.a, new.a, old.id + 1, new.id * 10, z.a"),
        ["|gone||30|gone"]
    );
    assert_eq!(rows(&mut w, "SELECT id, what FROM log ORDER BY 1"), ["1|gone", "2|gone", "3|gone"]);
    let mut w = acting("returning-through-constant");
    rows(&mut w, "CREATE TABLE q (id int, a text)");
    rows(&mut w, "INSERT INTO q VALUES (1, 'one'), (2, 'two')");
    rows(&mut w, "CREATE RULE rk AS ON DELETE TO s.q DO INSTEAD INSERT INTO s.log VALUES (old.id, 'k') RETURNING id, 'c'::text");
    assert_eq!(rows(&mut w, "DELETE FROM q WHERE id = 1 RETURNING old.id, new.id, old.a, new.a"), ["|1||c"]);
    assert_eq!(rows(&mut w, "DELETE FROM q WHERE id = 2 RETURNING new.*, old.*"), ["2|c||"]);
    // An UPDATE's and a DELETE's RETURNING read the rule's `old` and `new`.
    let mut w = acting("returning-through-update");
    rows(&mut w, "CREATE TABLE q (id int, a text)");
    rows(&mut w, "INSERT INTO q VALUES (1, 'one')");
    rows(&mut w, "INSERT INTO log VALUES (1, 'x')");
    rows(&mut w, "CREATE RULE ru AS ON UPDATE TO s.q DO INSTEAD UPDATE s.log SET what = new.a WHERE log.id = new.id RETURNING new.id, log.what");
    assert_eq!(rows(&mut w, "UPDATE q SET a = 'up' WHERE id = 1 RETURNING *"), ["1|up"]);
    assert_eq!(rows(&mut w, "UPDATE q SET a = 'up2' WHERE id = 1 RETURNING old.id, new.id, old.a, new.a"), ["1|1|up|up2"]);
    assert_eq!(rows(&mut w, "SELECT id, what FROM log ORDER BY 1"), ["1|up2"]);
    let mut w = acting("returning-through-delete");
    rows(&mut w, "CREATE TABLE q (id int, a text)");
    rows(&mut w, "INSERT INTO q VALUES (1, 'one')");
    rows(&mut w, "INSERT INTO log VALUES (1, 'x'), (2, 'y')");
    rows(&mut w, "CREATE RULE rz AS ON DELETE TO s.q DO INSTEAD DELETE FROM s.log WHERE log.id = old.id RETURNING old.id, log.what");
    assert_eq!(rows(&mut w, "DELETE FROM q WHERE id = 1 RETURNING old.id, new.id, old.a, new.a, *"), ["1||x||1|x"]);
    assert_eq!(rows(&mut w, "SELECT id, what FROM log ORDER BY 1"), ["2|y"]);
    // The action's relation read on a side inside a subquery, and by its alias.
    let mut w = acting("returning-through-subquery");
    rows(&mut w, "CREATE TABLE q (id int, a text)");
    rows(&mut w, "INSERT INTO q VALUES (1, 'one'), (2, 'two')");
    rows(&mut w, "CREATE RULE rs AS ON DELETE TO s.q DO INSTEAD INSERT INTO s.log VALUES (old.id, 'gone') RETURNING (SELECT max(id) FROM s.t), (SELECT b FROM s.t WHERE t.id = log.id)");
    assert_eq!(rows(&mut w, "DELETE FROM q WHERE id = 1 RETURNING old.id, new.id, old.a, new.a"), ["|2||the dogs"]);
    assert_eq!(
        refused(&mut w, "DELETE FROM q WHERE id = 2 RETURNING old.zz"),
        (Some("42703"), "column old.zz does not exist".to_string())
    );
    assert_eq!(rows(&mut w, "DELETE FROM q WHERE id = 2 RETURNING new.*"), ["2|"]);
    let mut w = acting("returning-through-alias");
    rows(&mut w, "CREATE TABLE q (id int, a text)");
    rows(&mut w, "INSERT INTO q VALUES (1, 'one')");
    rows(&mut w, "INSERT INTO log VALUES (1, 'x')");
    rows(&mut w, "CREATE RULE ru AS ON UPDATE TO s.q DO INSTEAD UPDATE s.log AS l SET what = new.a WHERE l.id = new.id RETURNING l.id + 100, what || '!'");
    assert_eq!(
        rows(&mut w, "UPDATE q SET a = 'up' WHERE id = 1 RETURNING old.id, new.id, old.a, new.a, id, a"),
        ["101|101|x!|up!|101|up!"]
    );
    assert_eq!(rows(&mut w, "WITH w AS (UPDATE q SET a = 'up3' WHERE id = 1 RETURNING old.a, new.a) SELECT * FROM w"), ["up!|up3!"]);
    // An INSERT action's `new`, and its `old` where its conflict found a row.
    let mut w = acting("returning-through-conflict");
    rows(&mut w, "CREATE TABLE q (id int, a text)");
    rows(&mut w, "CREATE TABLE p (id int PRIMARY KEY)");
    rows(&mut w, "INSERT INTO p VALUES (1)");
    rows(&mut w, "CREATE RULE ri AS ON INSERT TO s.q DO INSTEAD INSERT INTO s.log VALUES (new.id, 'n') RETURNING new.id, new.what");
    assert_eq!(rows(&mut w, "INSERT INTO q VALUES (5, 'e') RETURNING *"), ["5|n"]);
    assert_eq!(rows(&mut w, "INSERT INTO q VALUES (6, 'f') RETURNING old.id, new.id, old.a, new.a"), ["|6||n"]);
    rows(&mut w, "DROP RULE ri ON q");
    rows(&mut w, "CREATE RULE rc AS ON INSERT TO s.q DO INSTEAD INSERT INTO s.p VALUES (new.id) ON CONFLICT (id) DO UPDATE SET id = excluded.id RETURNING id, 'c'::text");
    assert_eq!(rows(&mut w, "INSERT INTO q VALUES (1, 'e') RETURNING old.id, new.id, old.a, new.a"), ["1|1|c|c"]);
    assert_eq!(rows(&mut w, "INSERT INTO q VALUES (7, 'e') RETURNING old.id, new.id, old.a, new.a"), ["|7||c"]);
    // An INSERT action's VALUES read over the rows met, its ON CONFLICT and its alias kept.
    rows(&mut w, "DROP RULE rc ON q");
    rows(&mut w, "CREATE RULE rn AS ON INSERT TO s.q DO INSTEAD INSERT INTO s.p VALUES (new.id) ON CONFLICT DO NOTHING");
    assert_eq!(counted(&mut w, "INSERT INTO q VALUES (1, 'e'), (3, 'f')"), 1);
    assert_eq!(rows(&mut w, "SELECT id FROM p ORDER BY 1"), ["1", "3", "7"]);
    rows(&mut w, "DROP RULE rn ON q");
    rows(&mut w, "CREATE RULE rl AS ON INSERT TO s.q DO INSTEAD INSERT INTO s.log AS l VALUES (new.id, new.a) RETURNING l.id, l.what || '!'");
    assert_eq!(rows(&mut w, "INSERT INTO q VALUES (4, 'd') RETURNING *"), ["4|d!"]);
    // The `old` of an action whose conflict met a row of a NULL key, under NULLS NOT DISTINCT and
    // under an index on an expression: the row met; with none met, none.
    for (name, key, target) in [
        ("returning-through-null-key", "CREATE TABLE pn (a int UNIQUE NULLS NOT DISTINCT)", "(a)"),
        ("returning-through-expression-key", "CREATE TABLE pn (a int); CREATE UNIQUE INDEX pn_a ON pn ((coalesce(a, 0)))", "((coalesce(a, 0)))"),
    ] {
        let mut w = acting(name);
        for ddl in key.split("; ") {
            rows(&mut w, ddl);
        }
        rows(&mut w, "INSERT INTO pn VALUES (NULL)");
        rows(&mut w, "CREATE TABLE q (id int, a text)");
        rows(&mut w, &format!("CREATE RULE rc AS ON INSERT TO s.q DO INSTEAD INSERT INTO s.pn VALUES (NULL) ON CONFLICT {target} DO UPDATE SET a = excluded.a RETURNING a, 'x'::text"));
        assert_eq!(rows(&mut w, "INSERT INTO q VALUES (1, 'z') RETURNING old.id, old.a, new.a, *"), ["|x|x||x"], "{name}");
        assert_eq!(rows(&mut w, "INSERT INTO q VALUES (2, 'y') RETURNING old.a IS NULL, new.a"), ["f|x"], "{name}");
        rows(&mut w, "DELETE FROM pn");
        assert_eq!(rows(&mut w, "INSERT INTO q VALUES (3, 'w') RETURNING old.id, old.a, new.a, *"), ["||x||x"], "{name}");
        assert_eq!(rows(&mut w, "SELECT count(*) FROM pn"), ["1"], "{name}");
    }
}

#[test]
fn a_write_s_returning_reads_its_rule_s_entries_as_its_columns_types() {
    // 18.6's answers (2026-12-13): each entry of the action's list, and each side's, of the
    // relation's column type.
    let mut w = acting("returning-typed");
    rows(&mut w, "CREATE TABLE q (id int, a text)");
    rows(&mut w, "INSERT INTO q VALUES (3, 'three')");
    rows(&mut w, "CREATE RULE rd AS ON DELETE TO s.q DO INSTEAD INSERT INTO s.log VALUES (old.id, 'gone') RETURNING old.id, log.what");
    assert_eq!(
        rows(&mut w, "DELETE FROM q AS z WHERE id = 3 RETURNING pg_typeof(old.id)::text, pg_typeof(new.id)::text, old.id || 'x', new.a || 1"),
        ["integer|integer||gone1"]
    );
    assert_eq!(rows(&mut w, "DELETE FROM q AS z WHERE id = 3 RETURNING pg_typeof(z.id)::text, z.id + 1"), ["integer|"]);
}

#[test]
fn a_write_and_its_rules_actions_commit_once_as_18_6_runs_them_in_one_transaction() {
    let path = written("once", DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("CREATE RULE r1 AS ON INSERT TO s.t DO ALSO INSERT INTO s.log VALUES (NEW.id, 'ins')")
        .unwrap();
    let made = w
        .execute("CREATE RULE r2 AS ON INSERT TO s.t DO ALSO INSERT INTO s.log VALUES (NEW.n, 'also')")
        .unwrap();
    let done = w.execute("INSERT INTO s.t VALUES (1, 'a', 7), (2, 'b', 8)").unwrap();
    assert_eq!(done.generation, made.generation + 1);
    assert_eq!(
        rows(&mut w, "SELECT id, what FROM s.log ORDER BY 1, 2"),
        ["1|ins", "2|ins", "7|also", "8|also"]
    );
}

#[test]
fn a_routine_s_body_is_rewritten_by_its_rules_as_18_6_rewrites_it_when_it_is_made() {
    let mismatch = |t: &str| {
        (
            Some("42P13"),
            format!(
                "return type mismatch in function declared to return {t}\nDETAIL:  Function's final \
                 statement must be SELECT or INSERT/UPDATE/DELETE/MERGE RETURNING."
            ),
        )
    };
    let unreturned = |word: &str| {
        (
            Some("0A000"),
            format!(
                "cannot perform {word} RETURNING on relation \"q\"\nHINT:  You need an unconditional \
                 ON {word} DO INSTEAD rule with a RETURNING clause."
            ),
        )
    };
    let mut w = acting("routine-instead");
    rows(&mut w, "CREATE TABLE q (id int, a text)");
    rows(&mut w, "INSERT INTO q VALUES (1, 'one'), (2, 'two')");
    rows(&mut w, "CREATE RULE rd AS ON DELETE TO s.q DO INSTEAD INSERT INTO s.log VALUES (old.id, 'gone ' || old.a) RETURNING log.id, log.what");
    // The DELETE gone and an INSERT in its place: no statement of the last one's kind sets its tag.
    for (sql, t) in [
        ("CREATE FUNCTION fq(i int) RETURNS SETOF text LANGUAGE sql AS 'DELETE FROM s.q WHERE id = i RETURNING a'", "text"),
        ("CREATE FUNCTION fr(i int) RETURNS int LANGUAGE sql AS 'DELETE FROM s.q WHERE id = i RETURNING id'", "integer"),
        ("CREATE FUNCTION fa(i int) RETURNS int LANGUAGE sql BEGIN ATOMIC DELETE FROM s.q WHERE id = i RETURNING id; END", "integer"),
        ("CREATE FUNCTION fs(i int) RETURNS int LANGUAGE sql AS 'SELECT 1; DELETE FROM s.q WHERE id = i RETURNING id'", "integer"),
        ("CREATE FUNCTION fn(i int) RETURNS int LANGUAGE sql AS 'DELETE FROM s.q WHERE id = i'", "integer"),
    ] {
        assert_eq!(refused(&mut w, sql), named(sql, mismatch(t)), "{sql}");
    }
    // Only the last statement returns; a routine of void, none.
    rows(&mut w, "CREATE FUNCTION ft(i int) RETURNS int LANGUAGE sql AS 'DELETE FROM s.q WHERE id = i RETURNING id; SELECT 7'");
    rows(&mut w, "CREATE FUNCTION fv(i int) RETURNS void LANGUAGE sql AS 'DELETE FROM s.q WHERE id = i RETURNING id'");
    assert_eq!(rows(&mut w, "SELECT ft(1)"), ["7"]);
    assert_eq!(rows(&mut w, "SELECT id, what FROM log ORDER BY 1, 2"), ["1|gone one"]);
    // An INSTEAD action of the write's own kind sets its tag and returns for it.
    let mut w = acting("routine-kind");
    rows(&mut w, "CREATE TABLE q (id int, a text)");
    rows(&mut w, "CREATE TABLE q2 (id int, a text)");
    rows(&mut w, "CREATE RULE rd AS ON DELETE TO s.q DO INSTEAD DELETE FROM s.q2 WHERE id = old.id RETURNING q2.id, q2.a");
    rows(&mut w, "CREATE FUNCTION fq(i int) RETURNS SETOF text LANGUAGE sql AS 'DELETE FROM s.q WHERE id = i RETURNING a'");
    assert_eq!(
        refused(&mut w, "CREATE FUNCTION fn(i int) RETURNS int LANGUAGE sql AS 'DELETE FROM s.q WHERE id = i'"),
        named("CREATE FUNCTION fn(i int) RETURNS int LANGUAGE sql AS 'DELETE FROM s.q WHERE id = i'", mismatch("integer"))
    );
    // A RETURNING no unconditional INSTEAD action returns for, refused as the routine is made.
    rows(&mut w, "CREATE RULE rn AS ON INSERT TO s.q DO INSTEAD NOTHING");
    assert_eq!(
        refused(&mut w, "CREATE FUNCTION fi(i int) RETURNS int LANGUAGE sql AS 'INSERT INTO s.q VALUES (i, ''x'') RETURNING id'"),
        named("CREATE FUNCTION fi(i int) RETURNS int LANGUAGE sql AS 'INSERT INTO s.q VALUES (i, ''x'') RETURNING id'", unreturned("INSERT"))
    );
    rows(&mut w, "CREATE FUNCTION fj(i int) RETURNS void LANGUAGE sql AS 'INSERT INTO s.q VALUES (i, ''x'')'");
    rows(&mut w, "CREATE RULE ru AS ON UPDATE TO s.q DO INSTEAD UPDATE s.q2 SET a = new.a WHERE id = old.id");
    for sql in [
        "CREATE FUNCTION fu(i int) RETURNS int LANGUAGE sql AS 'UPDATE s.q SET a = ''y'' WHERE id = i RETURNING id'",
        "CREATE FUNCTION fw(i int) RETURNS void LANGUAGE sql AS 'UPDATE s.q SET a = ''y'' WHERE id = i RETURNING id'",
    ] {
        assert_eq!(refused(&mut w, sql), named(sql, unreturned("UPDATE")), "{sql}");
    }
    // A conditional INSTEAD rule keeps the write, and still wants a RETURNING; DO ALSO keeps it as
    // it is, and refuses a WITH writing through it in any statement.
    let mut w = acting("routine-kept");
    rows(&mut w, "CREATE TABLE q (id int, a text)");
    rows(&mut w, "CREATE RULE rc AS ON DELETE TO s.q WHERE old.id > 5 DO INSTEAD INSERT INTO s.log VALUES (old.id, 'c')");
    assert_eq!(
        refused(&mut w, "CREATE FUNCTION fq(i int) RETURNS int LANGUAGE sql AS 'DELETE FROM s.q WHERE id = i RETURNING id'"),
        named("CREATE FUNCTION fq(i int) RETURNS int LANGUAGE sql AS 'DELETE FROM s.q WHERE id = i RETURNING id'", unreturned("DELETE"))
    );
    rows(&mut w, "CREATE RULE ra AS ON UPDATE TO s.q DO ALSO INSERT INTO s.log VALUES (old.id, 'a')");
    rows(&mut w, "CREATE FUNCTION fu(i int) RETURNS int LANGUAGE sql AS 'UPDATE s.q SET a = ''y'' WHERE id = i RETURNING id'");
    for sql in [
        "CREATE FUNCTION fw() RETURNS int LANGUAGE sql AS 'WITH w AS (UPDATE s.q SET a = ''w'') SELECT 1; SELECT 2'",
        "CREATE FUNCTION fx() RETURNS int LANGUAGE sql BEGIN ATOMIC WITH w AS (UPDATE s.q SET a = 'w' RETURNING id) SELECT id FROM w; END",
        "CREATE FUNCTION fy() RETURNS int LANGUAGE sql AS 'SELECT 2; WITH w AS (UPDATE s.q SET a = ''w'') SELECT 1'",
        "CREATE FUNCTION fz() RETURNS void LANGUAGE sql AS 'WITH w AS (UPDATE s.q SET a = ''w'') SELECT 1'",
    ] {
        assert_eq!(
            refused(&mut w, sql),
            named(sql, (Some("0A000"), "DO ALSO rules are not supported for data-modifying statements in WITH".to_string())),
            "{sql}"
        );
    }
}

#[test]
fn a_routine_s_body_is_rewritten_under_the_session_s_role_and_its_actions_rules_as_18_6_rewrites_it() {
    let mismatch = (
        Some("42P13"),
        "return type mismatch in function declared to return integer\nDETAIL:  Function's final \
         statement must be SELECT or INSERT/UPDATE/DELETE/MERGE RETURNING."
            .to_string(),
    );
    let unreturned = |name: &str| {
        (
            Some("0A000"),
            format!(
                "cannot perform DELETE RETURNING on relation \"{name}\"\nHINT:  You need an \
                 unconditional ON DELETE DO INSTEAD rule with a RETURNING clause."
            ),
        )
    };
    // The rules that act as the routine is made are the session's role's.
    let mut w = acting("routine-role");
    rows(&mut w, "CREATE TABLE q (id int, a text)");
    rows(&mut w, "CREATE RULE rd AS ON DELETE TO s.q DO INSTEAD INSERT INTO s.log VALUES (old.id, 'gone')");
    rows(&mut w, "SET session_replication_role = replica");
    rows(&mut w, "CREATE FUNCTION fq(i int) RETURNS SETOF int LANGUAGE sql AS 'DELETE FROM s.q WHERE id = i RETURNING id'");
    rows(&mut w, "SET session_replication_role = origin");
    assert_eq!(
        refused(&mut w, "CREATE FUNCTION fq2(i int) RETURNS SETOF int LANGUAGE sql AS 'DELETE FROM s.q WHERE id = i RETURNING id'"),
        named("CREATE FUNCTION fq2(i int) RETURNS SETOF int LANGUAGE sql AS 'DELETE FROM s.q WHERE id = i RETURNING id'", unreturned("q"))
    );
    let mut w = acting("routine-replica");
    rows(&mut w, "CREATE TABLE q (id int, a text)");
    rows(&mut w, "CREATE RULE rd AS ON DELETE TO s.q DO INSTEAD INSERT INTO s.log VALUES (old.id, 'gone')");
    rows(&mut w, "ALTER TABLE q ENABLE REPLICA RULE rd");
    rows(&mut w, "CREATE FUNCTION fq(i int) RETURNS SETOF int LANGUAGE sql AS 'DELETE FROM s.q WHERE id = i RETURNING id'");
    rows(&mut w, "SET session_replication_role = replica");
    for sql in [
        "CREATE FUNCTION fq2(i int) RETURNS SETOF int LANGUAGE sql AS 'DELETE FROM s.q WHERE id = i RETURNING id'",
        "CREATE FUNCTION fw() RETURNS int LANGUAGE sql BEGIN ATOMIC; DELETE FROM s.q WHERE id = 1 RETURNING id; END",
    ] {
        assert_eq!(refused(&mut w, sql), named(sql, unreturned("q")), "{sql}");
    }
    let mut w = acting("routine-role-also");
    rows(&mut w, "CREATE TABLE q (id int, a text)");
    rows(&mut w, "CREATE RULE ra AS ON INSERT TO s.q DO ALSO INSERT INTO s.log VALUES (new.id, 'also')");
    rows(&mut w, "ALTER TABLE q DISABLE RULE ra");
    rows(&mut w, "CREATE FUNCTION fa() RETURNS int LANGUAGE sql AS 'WITH w AS (INSERT INTO s.q VALUES (1, ''x'') RETURNING id) SELECT 1'");
    rows(&mut w, "ALTER TABLE q ENABLE ALWAYS RULE ra");
    rows(&mut w, "SET session_replication_role = replica");
    assert_eq!(
        refused(&mut w, "CREATE FUNCTION fb() RETURNS int LANGUAGE sql AS 'WITH w AS (INSERT INTO s.q VALUES (1, ''x'') RETURNING id) SELECT 1'"),
        named("CREATE FUNCTION fb() RETURNS int LANGUAGE sql AS 'WITH w AS (INSERT INTO s.q VALUES (1, ''x'') RETURNING id) SELECT 1'", (Some("0A000"), "DO ALSO rules are not supported for data-modifying statements in WITH".to_string()))
    );
    // A WITH's write through a DO ALSO rule refused only where the rule acts under the role.
    let mut w = acting("routine-role-with");
    let body = |f: &str| {
        format!("CREATE FUNCTION {f}() RETURNS int LANGUAGE sql AS 'WITH w AS (INSERT INTO s.q VALUES (1, ''x'') RETURNING id) SELECT 1'")
    };
    let also = (Some("0A000"), "DO ALSO rules are not supported for data-modifying statements in WITH".to_string());
    rows(&mut w, "CREATE TABLE q (id int, a text)");
    rows(&mut w, "CREATE RULE ra AS ON INSERT TO s.q DO ALSO INSERT INTO s.log VALUES (new.id, 'also')");
    rows(&mut w, "SET session_replication_role = replica");
    rows(&mut w, &body("fa"));
    rows(&mut w, "SET session_replication_role = origin");
    assert_eq!(refused(&mut w, &body("fb")), named(&body("fb"), also.clone()));
    rows(&mut w, "ALTER TABLE q ENABLE REPLICA RULE ra");
    rows(&mut w, &body("fc"));
    rows(&mut w, "SET session_replication_role = replica");
    assert_eq!(refused(&mut w, &body("fd")), named(&body("fd"), also.clone()));
    assert_eq!(rows(&mut w, "SELECT proname FROM pg_proc WHERE pronamespace = 's'::regnamespace ORDER BY 1"), ["fa", "fc"]);
    // An action is rewritten in turn by its own relation's rules: an INSTEAD rule there takes its
    // place, and the last statement's tag is the last INSTEAD query of the write's kind left.
    let nested = |name: &str, inner: &str| {
        let mut w = acting(name);
        rows(&mut w, "CREATE TABLE q (id int, a text)");
        rows(&mut w, "CREATE TABLE q2 (id int, a text)");
        rows(&mut w, "CREATE RULE rd AS ON DELETE TO s.q DO INSTEAD DELETE FROM s.q2 WHERE q2.id = old.id RETURNING q2.*");
        rows(&mut w, inner);
        w
    };
    let f1 = "CREATE FUNCTION f1(i int) RETURNS SETOF int LANGUAGE sql AS 'DELETE FROM s.q WHERE id = i RETURNING id'";
    let mut w = nested("routine-nested-insert", "CREATE RULE r2 AS ON DELETE TO s.q2 DO INSTEAD INSERT INTO s.log VALUES (old.id, 'x') RETURNING id, what");
    for sql in [
        f1,
        "CREATE FUNCTION fb(i int) RETURNS int LANGUAGE sql BEGIN ATOMIC; DELETE FROM s.q WHERE id = i RETURNING id; END",
        "CREATE FUNCTION f2(i int) RETURNS SETOF int LANGUAGE sql AS 'DELETE FROM s.q2 WHERE id = i RETURNING id'",
    ] {
        assert_eq!(refused(&mut w, sql), named(sql, mismatch.clone()), "{sql}");
    }
    rows(&mut w, "CREATE FUNCTION fv(i int) RETURNS void LANGUAGE sql AS 'DELETE FROM s.q WHERE id = i RETURNING id'");
    let mut w = nested("routine-nested-also", "CREATE RULE r2 AS ON DELETE TO s.q2 DO ALSO INSERT INTO s.log VALUES (old.id, 'x')");
    rows(&mut w, f1);
    let mut w = nested("routine-nested-delete", "CREATE RULE r2 AS ON DELETE TO s.q2 DO INSTEAD DELETE FROM s.log WHERE log.id = old.id RETURNING log.id, log.what");
    rows(&mut w, f1);
    let mut w = nested("routine-nested-nothing", "CREATE RULE r2 AS ON DELETE TO s.q2 DO INSTEAD NOTHING");
    for sql in [f1, "CREATE FUNCTION fv(i int) RETURNS void LANGUAGE sql AS 'DELETE FROM s.q WHERE id = i RETURNING id'"] {
        assert_eq!(refused(&mut w, sql), named(sql, unreturned("q2")), "{sql}");
    }
    rows(&mut w, "CREATE FUNCTION fn(i int) RETURNS void LANGUAGE sql AS 'DELETE FROM s.q WHERE id = i'");
    let mut w = nested("routine-nested-role", "CREATE RULE r2 AS ON DELETE TO s.q2 DO INSTEAD INSERT INTO s.log VALUES (old.id, 'x') RETURNING id, what");
    rows(&mut w, "ALTER TABLE q2 ENABLE REPLICA RULE r2");
    rows(&mut w, f1);
    rows(&mut w, "SET session_replication_role = replica");
    rows(&mut w, "ALTER TABLE q ENABLE ALWAYS RULE rd");
    assert_eq!(
        refused(&mut w, "CREATE FUNCTION f2(i int) RETURNS SETOF int LANGUAGE sql AS 'DELETE FROM s.q WHERE id = i RETURNING id'"),
        named("CREATE FUNCTION f2(i int) RETURNS SETOF int LANGUAGE sql AS 'DELETE FROM s.q WHERE id = i RETURNING id'", mismatch.clone())
    );
    let mut w = acting("routine-nested-kind");
    rows(&mut w, "CREATE TABLE q (id int, a text)");
    rows(&mut w, "CREATE TABLE q2 (id int, a text)");
    rows(&mut w, "CREATE RULE ri AS ON INSERT TO s.q DO INSTEAD INSERT INTO s.q2 VALUES (new.id, new.a) RETURNING q2.*");
    rows(&mut w, "CREATE RULE r2 AS ON INSERT TO s.q2 DO INSTEAD UPDATE s.log SET what = new.a WHERE log.id = new.id RETURNING log.id, log.what");
    assert_eq!(
        refused(&mut w, "CREATE FUNCTION f1(i int) RETURNS SETOF int LANGUAGE sql AS 'INSERT INTO s.q VALUES (i, ''n'') RETURNING id'"),
        named("CREATE FUNCTION f1(i int) RETURNS SETOF int LANGUAGE sql AS 'INSERT INTO s.q VALUES (i, ''n'') RETURNING id'", mismatch.clone())
    );
    rows(&mut w, "CREATE FUNCTION f3(i int) RETURNS SETOF int LANGUAGE sql AS 'INSERT INTO s.q VALUES (i, ''n'') RETURNING id; SELECT 3'");
}

#[test]
fn an_on_conflict_naming_an_expression_is_read_in_a_rule_s_action_and_a_with_as_18_6_reads_it() {
    // As 18.6 answered on 28818 (2026-12-06, `tmp/wrong34n/r542b.probe`): an inference target holding
    // an expression, or a WHERE, read wherever the INSERT stands: a rule's action, a WITH's write.
    let mut w = acting("conflict-inferred");
    rows(&mut w, "CREATE TABLE pn (a int, b text)");
    rows(&mut w, "CREATE UNIQUE INDEX pn_a ON pn ((coalesce(a, 0)))");
    rows(&mut w, "CREATE UNIQUE INDEX pn_b ON pn (lower(b)) WHERE a > 10");
    rows(&mut w, "INSERT INTO pn VALUES (NULL, 'x'), (11, 'Q')");
    rows(&mut w, "CREATE TABLE q (id int, a text)");
    rows(&mut w, "CREATE RULE rc AS ON INSERT TO q DO INSTEAD INSERT INTO pn VALUES (NULL, new.a) ON CONFLICT ((coalesce(a, 0))) DO UPDATE SET b = excluded.b || pn.b RETURNING a, b");
    assert_eq!(rows(&mut w, "INSERT INTO q VALUES (1, 'z') RETURNING *"), ["|zx"]);
    rows(&mut w, "CREATE TABLE r (id int, a text)");
    rows(&mut w, "CREATE RULE rd AS ON INSERT TO r DO ALSO INSERT INTO pn VALUES (12, new.a) ON CONFLICT (lower(b)) WHERE a > 10 DO NOTHING");
    rows(&mut w, "INSERT INTO r VALUES (1, 'q')");
    rows(&mut w, "INSERT INTO r VALUES (2, 'w')");
    assert_eq!(rows(&mut w, "SELECT a, b FROM pn ORDER BY a NULLS FIRST"), ["|zx", "11|Q", "12|w"]);
    assert_eq!(
        rows(&mut w, "WITH w AS (INSERT INTO pn VALUES (NULL, 'v') ON CONFLICT ((coalesce(a, 0))) DO UPDATE SET b = 'v' RETURNING a, b) SELECT * FROM w"),
        ["|v"]
    );
    assert_eq!(
        rows(
            &mut w,
            "WITH w AS (INSERT INTO pn VALUES (13, 'W') ON CONFLICT (lower(b)) WHERE a > 10 DO UPDATE SET b = 'w2' RETURNING a, b), \
             v AS (INSERT INTO pn VALUES (NULL, 'u') ON CONFLICT ((coalesce(a, 0))) DO NOTHING RETURNING a) \
             SELECT * FROM w, (SELECT count(*) FROM v) c"
        ),
        ["12|w2|0"]
    );
    assert_eq!(rows(&mut w, "SELECT a, b FROM pn ORDER BY a NULLS FIRST"), ["|v", "11|Q", "12|w2"]);
    assert_eq!(
        refused(&mut w, "INSERT INTO pn VALUES (NULL, 'y') ON CONFLICT ((coalesce(a, 1))) DO NOTHING"),
        (Some("42P10"), "there is no unique or exclusion constraint matching the ON CONFLICT specification".to_string())
    );
    assert_eq!(
        rows(&mut w, "INSERT INTO pn AS \"P\" VALUES (NULL, 'y') ON CONFLICT ((coalesce(\"P\".a, 0))) DO UPDATE SET b = 'y' RETURNING b"),
        ["y"]
    );
}
