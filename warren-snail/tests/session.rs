//! A writer's session as PostgreSQL's: SET, RESET and SHOW of the settings the snail takes, kept and
//! put back as PostgreSQL nests them; set_config and current_setting; prepared statements; cursors;
//! COPY; and EXPLAIN, each answered alike or refused by name.
#![cfg(feature = "standalone")]

mod weather;

use warren_snail::read::{Snail, Snails};
use weather::*;

/// A statement's one-row, one-column answer: its column's name and its value.
fn shown(w: &mut impl Session, st: &str) -> (String, String) {
    let d = w.execute(st).unwrap();
    let b = d.answer.expect("an answer");
    (
        b.schema().field(0).name().clone(),
        cell(b.column(0).as_ref(), 0).unwrap_or_default(),
    )
}

fn show(w: &mut impl Session, name: &str) -> String {
    shown(w, &format!("SHOW {name}")).1
}

fn refused(w: &mut impl Session, st: &str) -> String {
    w.execute(st).unwrap_err().to_string()
}

#[test]
fn show_gives_each_setting_the_snail_answers_under_in_postgresqls_words() {
    let s = sample(500);
    let path = snail("session-show", &s);
    let mut w = Snail::open_writing(&path).unwrap();
    for (st, column, value) in [
        ("SHOW TimeZone", "TimeZone", "UTC"),
        ("SHOW TIME ZONE", "TimeZone", "UTC"),
        ("SHOW datestyle", "DateStyle", "ISO, MDY"),
        ("SHOW IntervalStyle", "IntervalStyle", "postgres"),
        ("SHOW extra_float_digits", "extra_float_digits", "1"),
        ("SHOW bytea_output", "bytea_output", "hex"),
        (
            "SHOW standard_conforming_strings",
            "standard_conforming_strings",
            "on",
        ),
        ("SHOW lc_monetary", "lc_monetary", "C"),
        ("SHOW client_encoding", "client_encoding", "UTF8"),
        ("SHOW server_encoding", "server_encoding", "UTF8"),
        ("SHOW work_mem", "work_mem", "4MB"),
        ("SHOW statement_timeout", "statement_timeout", "0"),
        ("SHOW application_name", "application_name", ""),
        (
            "SHOW TRANSACTION ISOLATION LEVEL",
            "transaction_isolation",
            "read committed",
        ),
        (
            "SHOW default_transaction_read_only",
            "default_transaction_read_only",
            "off",
        ),
    ] {
        assert_eq!(shown(&mut w, st), (column.into(), value.into()), "{st}");
    }
    for (st, why) in [
        ("SHOW ALL", "SHOW names one setting"),
        ("SHOW server_version", "the server's own setting"),
        ("SHOW shared_buffers", "the server's own setting"),
        (
            "SHOW no_such",
            "unrecognized configuration parameter \"no_such\"",
        ),
        (
            "SHOW myapp.who",
            "unrecognized configuration parameter \"myapp.who\"",
        ),
    ] {
        let e = refused(&mut w, st);
        assert!(e.contains(why), "{st}: {e}");
    }
}

#[test]
fn a_setting_set_is_kept_and_put_back_as_postgresql_nests_it() {
    let s = sample(500);
    let path = snail("session-set", &s);
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("SET work_mem = '64MB'").unwrap();
    assert_eq!(show(&mut w, "work_mem"), "64MB");
    w.execute("SET work_mem TO 1024").unwrap();
    assert_eq!(show(&mut w, "work_mem"), "1MB");
    w.execute("RESET work_mem").unwrap();
    assert_eq!(show(&mut w, "work_mem"), "4MB");
    // A transaction rolled back puts its SET back; SET LOCAL lasts the transaction.
    w.execute("BEGIN").unwrap();
    w.execute("SET work_mem = '8MB'").unwrap();
    w.execute("ROLLBACK").unwrap();
    assert_eq!(show(&mut w, "work_mem"), "4MB");
    w.execute("BEGIN").unwrap();
    w.execute("SET work_mem = '8MB'").unwrap();
    w.execute("SET LOCAL work_mem = '16MB'").unwrap();
    assert_eq!(show(&mut w, "work_mem"), "16MB");
    w.execute("SAVEPOINT a").unwrap();
    w.execute("SET work_mem = '32MB'").unwrap();
    w.execute("SET enable_seqscan = off").unwrap();
    w.execute("ROLLBACK TO a").unwrap();
    assert_eq!(show(&mut w, "work_mem"), "16MB");
    assert_eq!(show(&mut w, "enable_seqscan"), "on");
    w.execute("COMMIT").unwrap();
    assert_eq!(show(&mut w, "work_mem"), "8MB");
    // Outside a transaction, SET LOCAL lasts no longer than its statement.
    w.execute("SET LOCAL work_mem = '2MB'").unwrap();
    assert_eq!(show(&mut w, "work_mem"), "8MB");
    w.execute("SET application_name = 'My App'").unwrap();
    w.execute("SET myapp.who TO 'kenny'").unwrap();
    assert_eq!(show(&mut w, "application_name"), "My App");
    assert_eq!(show(&mut w, "myapp.who"), "kenny");
    w.execute("RESET ALL").unwrap();
    assert_eq!(show(&mut w, "work_mem"), "4MB");
    assert_eq!(show(&mut w, "application_name"), "");
    // A value PostgreSQL refuses is refused in its words, and fails the transaction.
    for (st, said) in [
        (
            "SET work_mem = 'lots'",
            "invalid value for parameter \"work_mem\": \"lots\"",
        ),
        (
            "SET enable_seqscan = maybe",
            "parameter \"enable_seqscan\" requires a Boolean value",
        ),
        (
            "SET work_mem = '1MB', '2MB'",
            "SET work_mem takes only one argument",
        ),
        (
            "SET no_such = 1",
            "unrecognized configuration parameter \"no_such\"",
        ),
        (
            "SET server_encoding = 'LATIN1'",
            "parameter \"server_encoding\" cannot be changed",
        ),
    ] {
        assert_eq!(refused(&mut w, st), said, "{st}");
    }
}

#[test]
fn a_setting_the_snail_answers_under_one_value_of_is_taken_there_and_refused_elsewhere() {
    let s = sample(500);
    let path = snail("session-own", &s);
    let mut w = Snail::open_writing(&path).unwrap();
    for st in [
        "SET statement_timeout = 0",
        "SET lock_timeout = '0'",
        "SET idle_in_transaction_session_timeout = 0",
        "SET client_encoding = 'UTF8'",
        "SET NAMES 'utf-8'",
        "SET TIME ZONE 'UTC'",
        "SET TIME ZONE DEFAULT",
        "SET datestyle = ISO, MDY",
        "SET xmloption = content",
        "SET XML OPTION CONTENT",
        "SET default_tablespace = ''",
        "SET check_function_bodies = false",
        "SET row_security = off",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    for (st, why) in [
        (
            "SET idle_session_timeout = '5s'",
            "the snail ends no session",
        ),
        (
            "SET client_encoding = 'LATIN1'",
            "the snail answers in UTF8",
        ),
        // TimeZone is the session's: a named zone is read only under the feature zones, on by
        // default, and refused by name by a build without it.
        #[cfg(not(feature = "zones"))]
        (
            "SET TIME ZONE 'Europe/Lisbon'",
            "read only under the feature zones",
        ),
        ("SET xmloption = document", "it changes how xml is read"),
        ("SET shared_buffers = '1GB'", "the server's own setting"),
        ("SET ROLE NONE", "a snail has none"),
        ("SET SESSION AUTHORIZATION DEFAULT", "a snail has none"),
        ("RESET ROLE", "a snail has none"),
    ] {
        let e = refused(&mut w, st);
        assert!(e.contains(why), "{st}: {e}");
    }
}

/// The rows a question answers, each its columns' text joined by `|`.
fn answered(w: &mut impl Session, st: &str) -> Vec<String> {
    let d = w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    let b = d.answer.expect("an answer");
    (0..b.num_rows())
        .map(|r| {
            (0..b.num_columns())
                .map(|c| cell(b.column(c).as_ref(), r).unwrap_or_default())
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect()
}

/// An answer's rows, each value as PostgreSQL's output function writes it, NULL empty, `|` between
/// them.
fn printed(w: &mut impl Session, st: &str) -> Vec<String> {
    let d = w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    let b = d.answer.expect("an answer");
    w.text_of(&b)
        .unwrap()
        .into_iter()
        .map(|r| r.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>().join("|"))
        .collect()
}

#[test]
fn the_search_path_is_kept_for_the_session_and_every_name_is_found_along_it() {
    // Each answered or refused as PostgreSQL 18.6 answered or refused it, in its words, on 28818
    // (2026-11-16).
    // A snail is one schema: `public`'s and `s`'s, opened together.
    let paths = weather::written_apart(
        "session-search-path",
        &[
            "CREATE TABLE a (id integer PRIMARY KEY, g integer);
             CREATE TABLE b (id integer PRIMARY KEY, a_id integer);
             CREATE SEQUENCE sq;",
            "CREATE SCHEMA s;
             CREATE TABLE s.a (id integer PRIMARY KEY, h integer);
             CREATE TABLE s.z (id integer PRIMARY KEY);",
        ],
    );
    let opened = || Snails::open_writing(&[paths[0].as_path(), paths[1].as_path()]).unwrap();
    let mut w = opened();
    for st in [
        "INSERT INTO a VALUES (1, 10), (2, 20)",
        "INSERT INTO s.a VALUES (1, 100)",
        "INSERT INTO s.z VALUES (5)",
        "INSERT INTO b VALUES (1, 1), (2, 2)",
    ] {
        w.execute(st).unwrap();
    }
    assert_eq!(shown(&mut w, "SHOW search_path"), ("search_path".into(), "\"$user\", public".into()));
    assert_eq!(answered(&mut w, "SELECT current_setting('search_path')"), ["\"$user\", public"]);
    // public.a is a.
    for (q, rows) in [
        ("SELECT count(*) FROM public.a", vec!["2"]),
        ("SELECT public.a.id FROM public.a WHERE public.a.id = 1", vec!["1"]),
        ("SELECT a.id FROM public.a ORDER BY 1", vec!["1", "2"]),
        ("SELECT \"public\".\"a\".\"id\" FROM \"public\".\"a\" ORDER BY 1", vec!["1", "2"]),
        ("SELECT x.id FROM public.a x JOIN public.b y ON y.a_id = x.id ORDER BY 1", vec!["1", "2"]),
        ("SELECT 's.a'::regclass::text, 'public.a'::regclass::text, 'a'::regclass::text", vec!["s.a|a|a"]),
    ] {
        assert_eq!(answered(&mut w, q), rows, "{q}");
    }
    w.execute("INSERT INTO public.a (id, g) VALUES (7, 40)").unwrap();
    w.execute("UPDATE public.a SET g = 7 WHERE id = 1").unwrap();
    w.execute("DELETE FROM public.a WHERE id = 7").unwrap();
    assert_eq!(answered(&mut w, "SELECT id, g FROM a ORDER BY id"), ["1|7", "2|20"]);
    // A name alone found along the path, pg_catalog first; an empty path finds none.
    w.execute("SET search_path = s").unwrap();
    assert_eq!(show(&mut w, "search_path"), "s");
    assert_eq!(answered(&mut w, "SELECT * FROM a"), ["1|100"]);
    assert_eq!(answered(&mut w, "SELECT * FROM z"), ["5"]);
    assert_eq!(answered(&mut w, "SELECT * FROM public.a ORDER BY id"), ["1|7", "2|20"]);
    assert_eq!(answered(&mut w, "SELECT x.* FROM public.a x ORDER BY id"), ["1|7", "2|20"]);
    w.execute("SET search_path TO public, s").unwrap();
    assert_eq!(show(&mut w, "search_path"), "public, s");
    assert_eq!(answered(&mut w, "SELECT * FROM a ORDER BY id"), ["1|7", "2|20"]);
    assert_eq!(answered(&mut w, "SELECT * FROM z"), ["5"]);
    w.execute("SET search_path = s, public").unwrap();
    assert_eq!(
        answered(&mut w, "SELECT 'a'::regclass::text, 'z'::regclass::text, 'public.a'::regclass::text"),
        ["a|z|public.a"]
    );
    assert_eq!(answered(&mut w, "SELECT a.h FROM a"), ["100"]);
    w.execute("SET search_path = ''").unwrap();
    assert_eq!(show(&mut w, "search_path"), "\"\"");
    assert_eq!(refused(&mut w, "SELECT * FROM a"), "relation \"a\" does not exist");
    assert_eq!(answered(&mut w, "SELECT count(*) FROM pg_class WHERE relname = 'a'"), ["2"]);
    // SET writes its list as PostgreSQL flattens it; set_config keeps the text as given.
    for (st, shows) in [
        ("SET search_path TO 'S', \"S\", s,   public", "\"S\", \"S\", s, public"),
        ("SET search_path = 1.5, true, 'a,b', 'a\"b'", "1.5, \"true\", \"a,b\", \"a\"\"b\""),
        ("SET SCHEMA 's'", "s"),
        ("SET search_path TO DEFAULT", "\"$user\", public"),
    ] {
        w.execute(st).unwrap();
        assert_eq!(show(&mut w, "search_path"), shows, "{st}");
    }
    assert_eq!(
        answered(&mut w, "SELECT set_config('search_path', 'A,  b , \"C\"', false)"),
        ["A,  b , \"C\""]
    );
    assert_eq!(show(&mut w, "search_path"), "A,  b , \"C\"");
    assert_eq!(
        refused(&mut w, "SELECT set_config('search_path', 'a b', false)"),
        "invalid value for parameter \"search_path\": \"a b\"\nDETAIL:  List syntax is invalid."
    );
    assert_eq!(refused(&mut w, "SET search_path = s.t"), "syntax error at or near \".\"");
    // Kept for the session, and put back as every setting is.
    w.execute("RESET search_path").unwrap();
    w.execute("BEGIN").unwrap();
    w.execute("SET LOCAL search_path = s").unwrap();
    assert_eq!(answered(&mut w, "SELECT * FROM a"), ["1|100"]);
    w.execute("COMMIT").unwrap();
    assert_eq!(show(&mut w, "search_path"), "\"$user\", public");
    w.execute("BEGIN").unwrap();
    w.execute("SET search_path = s").unwrap();
    w.execute("ROLLBACK").unwrap();
    assert_eq!(show(&mut w, "search_path"), "\"$user\", public");
    w.execute("BEGIN").unwrap();
    w.execute("SET search_path = s").unwrap();
    w.execute("SAVEPOINT p").unwrap();
    w.execute("SET search_path = public").unwrap();
    w.execute("ROLLBACK TO p").unwrap();
    assert_eq!(show(&mut w, "search_path"), "s");
    w.execute("COMMIT").unwrap();
    assert_eq!(show(&mut w, "search_path"), "s");
    assert_eq!(
        answered(&mut w, "SELECT setting, source, reset_val, boot_val FROM pg_settings WHERE name = 'search_path'"),
        ["s|session|\"$user\", public|\"$user\", public"]
    );
    w.execute("RESET search_path").unwrap();
    assert_eq!(
        answered(&mut w, "SELECT setting, source FROM pg_settings WHERE name = 'search_path'"),
        ["\"$user\", public|default"]
    );
    // A CREATE's object made in the first schema the path names that stands.
    w.execute("SET search_path = nosuch, s").unwrap();
    w.execute("CREATE TABLE q (x integer PRIMARY KEY)").unwrap();
    w.execute("INSERT INTO q VALUES (1)").unwrap();
    assert_eq!(answered(&mut w, "SELECT * FROM s.q"), ["1"]);
    for (path, why) in [
        ("nosuch", "no schema has been selected to create in"),
        ("''", "no schema has been selected to create in"),
        ("\"$user\"", "no schema has been selected to create in"),
    ] {
        w.execute(&format!("SET search_path = {path}")).unwrap();
        let e = refused(&mut w, "CREATE TABLE q2 (x integer PRIMARY KEY)");
        assert!(e.contains(why), "{path}: {e}");
    }
    // pg_temp first makes it in the session's TEMP schema, as PostgreSQL makes it.
    w.execute("SET search_path = pg_temp, public").unwrap();
    w.execute("CREATE TABLE q2 (x integer PRIMARY KEY)").unwrap();
    assert_eq!(
        printed(&mut w, "SELECT relpersistence FROM pg_class WHERE relname = 'q2'"),
        ["t"]
    );
    w.execute("DROP TABLE q2").unwrap();
    w.execute("RESET search_path").unwrap();
    assert_eq!(refused(&mut w, "SELECT * FROM q"), "relation \"q\" does not exist");
    w.execute("CREATE TABLE public.c (id integer PRIMARY KEY)").unwrap();
    w.execute("INSERT INTO c VALUES (3)").unwrap();
    assert_eq!(answered(&mut w, "SELECT * FROM public.c"), ["3"]);
    assert_eq!(refused(&mut w, "CREATE TABLE c (id integer PRIMARY KEY)"), "relation \"c\" already exists");
    w.execute("ALTER SEQUENCE sq OWNED BY public.a.id").unwrap();
    // A view lies in the path's first schema, its relations fixed as it is made.
    w.execute("SET search_path = s, public").unwrap();
    w.execute("CREATE VIEW v2 AS SELECT * FROM z").unwrap();
    w.execute("CREATE VIEW public.v4 AS SELECT * FROM q").unwrap();
    w.execute("RESET search_path").unwrap();
    assert_eq!(answered(&mut w, "SELECT * FROM s.v2"), ["5"]);
    assert_eq!(refused(&mut w, "SELECT * FROM v2"), "relation \"v2\" does not exist");
    // Printed as the path then finds each relation.
    let def = "SELECT pg_get_viewdef('s.v2'::regclass)";
    assert_eq!(answered(&mut w, def), [" SELECT id\n   FROM s.z;"]);
    w.execute("SET search_path = s, public").unwrap();
    assert_eq!(answered(&mut w, def), [" SELECT id\n   FROM z;"]);
    w.execute("RESET search_path").unwrap();
    w.execute("CREATE TABLE public.q (y text PRIMARY KEY)").unwrap();
    w.execute("SET search_path = public, s").unwrap();
    assert_eq!(answered(&mut w, "SELECT * FROM v4"), ["1"]);
    // Each read again as made once the file is opened again.
    drop(w);
    let mut w = opened();
    assert_eq!(answered(&mut w, "SELECT * FROM v4"), ["1"]);
    assert_eq!(answered(&mut w, "SELECT * FROM s.q"), ["1"]);
    assert_eq!(answered(&mut w, "SELECT * FROM c"), ["3"]);
    // A dump's lines: its search path set empty, then every name by its schema (R131), a dump a
    // snail.
    let dumped = warren_snail::catalog::Catalog::parse(
        "SELECT pg_catalog.set_config('search_path', '', false);
         CREATE TABLE public.a (id integer NOT NULL, g integer);
         CREATE SEQUENCE public.sq;
         ALTER SEQUENCE public.sq OWNED BY public.a.id;",
    )
    .unwrap();
    let dumped_s = warren_snail::catalog::Catalog::parse(
        "SELECT pg_catalog.set_config('search_path', '', false);
         CREATE SCHEMA s;
         CREATE TABLE s.z (id integer PRIMARY KEY);",
    )
    .unwrap();
    assert!(dumped.table("a").is_some() && dumped_s.table("s.z").is_some());
    assert!(dumped.sequence("sq").is_some_and(|s| s.owned_by.is_some()));
}

#[test]
fn a_stored_expression_keeps_what_its_names_found_as_it_was_made_printed_by_the_sessions_path() {
    // Each answered, refused or printed as PostgreSQL 18.6 did on 28818 (2026-11-17).
    // A snail is one schema, a column of another snail's type refused, and a name a table, an
    // index or a domain writes found in its own snail: the table, the index, the domain and the
    // view of `s`'s objects lie in `s` (18.6 asked again so, 2026-11-21); the bodies naming them
    // in `public`.
    let paths = weather::written_apart(
        "session-pinned",
        &[
            "CREATE TABLE a (id integer PRIMARY KEY, g integer);
             CREATE FUNCTION f() RETURNS integer LANGUAGE sql IMMUTABLE AS 'SELECT 1';
             CREATE FUNCTION g(integer) RETURNS integer LANGUAGE sql IMMUTABLE AS 'SELECT $1 * 10';
             CREATE SEQUENCE sq START 50;
             CREATE FUNCTION ident(integer) RETURNS integer LANGUAGE sql IMMUTABLE AS 'SELECT $1';",
            "CREATE SCHEMA s;
             CREATE TABLE s.a (id integer PRIMARY KEY, h integer);
             CREATE FUNCTION s.f() RETURNS integer LANGUAGE sql IMMUTABLE AS 'SELECT 2';
             CREATE FUNCTION s.g(integer) RETURNS integer LANGUAGE sql IMMUTABLE AS 'SELECT $1 * 100';
             CREATE TYPE s.mood AS ENUM ('sad', 'ok');
             CREATE SEQUENCE s.sq;
             CREATE FUNCTION s.ident(integer) RETURNS integer LANGUAGE sql IMMUTABLE AS 'SELECT $1';",
        ],
    );
    let opened = || Snails::open_writing(&[paths[0].as_path(), paths[1].as_path()]).unwrap();
    let mut w = opened();
    for st in [
        "INSERT INTO a VALUES (1, 10), (2, 20)",
        "INSERT INTO s.a VALUES (1, 100)",
        // Made under s, public: each name found in s first.
        "SET search_path = s, public",
        "CREATE TABLE s.t (id integer PRIMARY KEY, x integer DEFAULT f(), \
         n bigint DEFAULT nextval('sq'), m mood DEFAULT 'ok'::mood, y integer CHECK (y < f() + 5), \
         z integer GENERATED ALWAYS AS (g(id)) STORED)",
        "CREATE INDEX t_i ON s.t ((ident(x))) WHERE ident(x) > 0",
        "CREATE DOMAIN s.d1 AS integer DEFAULT f() CHECK (VALUE < g(1))",
        "CREATE FUNCTION public.fr() RETURNS integer LANGUAGE sql IMMUTABLE RETURN f() + 10",
        "CREATE FUNCTION public.fa() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT count(*) FROM a; END",
        "CREATE FUNCTION public.fq() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM a'",
        "CREATE TABLE s.u (k integer PRIMARY KEY, w d1)",
        "CREATE VIEW s.v AS SELECT f() AS ff, 'ok'::mood AS mm, id FROM a",
        // Made under the default path: each found in public.
        "RESET search_path",
        "CREATE TABLE t3 (id integer PRIMARY KEY, x integer DEFAULT f(), y integer CHECK (y < g(1)))",
        "CREATE VIEW v3 AS SELECT f() AS ff, g(id) AS gg, id, g FROM a",
        "CREATE TABLE t5 (id integer PRIMARY KEY, n bigint DEFAULT nextval('sq'))",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    let defaults = "SELECT attname, pg_get_expr(adbin, adrelid) FROM pg_attrdef JOIN pg_attribute \
                    ON attrelid = adrelid AND attnum = adnum WHERE adrelid = 's.t'::regclass \
                    ORDER BY adnum";
    let check = "SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid = \
                 's.t'::regclass AND contype = 'c'";
    let index = "SELECT pg_get_indexdef('s.t_i'::regclass)";
    let domain = "SELECT pg_get_constraintdef(c.oid) AS c, typdefault FROM pg_constraint c JOIN \
                  pg_type t ON t.oid = contypid WHERE contypid = 's.d1'::regtype";
    let fr = "SELECT pg_get_functiondef('public.fr'::regproc)";
    let fa = "SELECT pg_get_functiondef('public.fa'::regproc)";
    let v = "SELECT pg_get_viewdef('s.v'::regclass)";
    // Read under the default path, as made.
    w.execute("INSERT INTO s.t (id, y) VALUES (1, 6)").unwrap();
    assert!(refused(&mut w, "INSERT INTO s.t (id, y) VALUES (2, 7)")
        .starts_with("new row for relation \"t\" violates check constraint \"t_y_check\""));
    assert_eq!(printed(&mut w, "SELECT * FROM s.t"), ["1|2|1|ok|6|100"]);
    w.execute("INSERT INTO s.u (k) VALUES (1)").unwrap();
    w.execute("INSERT INTO s.u VALUES (2, 20)").unwrap();
    assert_eq!(printed(&mut w, "SELECT * FROM s.u ORDER BY k"), ["1|2", "2|20"]);
    assert_eq!(printed(&mut w, "SELECT fr(), fa(), fq()"), ["12|1|2"]);
    assert_eq!(printed(&mut w, "SELECT * FROM s.v"), ["2|ok|1"]);
    // Printed by the default path.
    assert_eq!(
        printed(&mut w, defaults),
        ["x|s.f()", "n|nextval('s.sq'::regclass)", "m|'ok'::s.mood", "z|s.g(id)"]
    );
    assert_eq!(printed(&mut w, check), ["CHECK ((y < (s.f() + 5)))"]);
    assert_eq!(
        printed(&mut w, index),
        ["CREATE INDEX t_i ON s.t USING btree (s.ident(x)) WHERE (s.ident(x) > 0)"]
    );
    assert_eq!(printed(&mut w, domain), ["CHECK ((VALUE < s.g(1)))|f()"]);
    assert_eq!(
        printed(&mut w, fr),
        ["CREATE OR REPLACE FUNCTION public.fr()\n RETURNS integer\n LANGUAGE sql\n IMMUTABLE\nRETURN (s.f() + 10)\n"]
    );
    assert_eq!(
        printed(&mut w, fa),
        ["CREATE OR REPLACE FUNCTION public.fa()\n RETURNS bigint\n LANGUAGE sql\nBEGIN ATOMIC\n SELECT count(*) AS count\n    FROM s.a;\nEND\n"]
    );
    assert_eq!(
        printed(&mut w, v),
        [" SELECT s.f() AS ff,\n    'ok'::s.mood AS mm,\n    id\n   FROM s.a;"]
    );
    // Printed by s, public; a quoted body read under the caller's path.
    w.execute("SET search_path = s, public").unwrap();
    assert_eq!(
        printed(&mut w, defaults),
        ["x|f()", "n|nextval('sq'::regclass)", "m|'ok'::mood", "z|g(id)"]
    );
    assert_eq!(printed(&mut w, check), ["CHECK ((y < (f() + 5)))"]);
    assert_eq!(
        printed(&mut w, index),
        ["CREATE INDEX t_i ON s.t USING btree (ident(x)) WHERE (ident(x) > 0)"]
    );
    assert_eq!(printed(&mut w, domain), ["CHECK ((VALUE < g(1)))|f()"]);
    assert_eq!(
        printed(&mut w, fr),
        ["CREATE OR REPLACE FUNCTION public.fr()\n RETURNS integer\n LANGUAGE sql\n IMMUTABLE\nRETURN (f() + 10)\n"]
    );
    assert_eq!(
        printed(&mut w, fa),
        ["CREATE OR REPLACE FUNCTION public.fa()\n RETURNS bigint\n LANGUAGE sql\nBEGIN ATOMIC\n SELECT count(*) AS count\n    FROM a;\nEND\n"]
    );
    assert_eq!(
        printed(&mut w, v),
        [" SELECT f() AS ff,\n    'ok'::mood AS mm,\n    id\n   FROM a;"]
    );
    assert_eq!(printed(&mut w, "SELECT fr(), fa(), fq()"), ["12|1|1"]);
    assert_eq!(printed(&mut w, "SELECT f(), g(1)"), ["2|100"]);
    // What the default path made keeps public's objects, printed by their schema here.
    assert!(refused(&mut w, "INSERT INTO public.t3 (id, y) VALUES (1, 50)")
        .starts_with("new row for relation \"t3\" violates check constraint \"t3_y_check\""));
    w.execute("INSERT INTO public.t3 (id, y) VALUES (2, 5)").unwrap();
    assert_eq!(printed(&mut w, "SELECT * FROM public.t3"), ["2|1|5"]);
    assert_eq!(printed(&mut w, "SELECT * FROM public.v3 ORDER BY id"), ["1|10|1|10", "1|20|2|20"]);
    assert_eq!(
        printed(&mut w, "SELECT pg_get_expr(adbin, adrelid) FROM pg_attrdef WHERE adrelid = 'public.t3'::regclass"),
        ["public.f()"]
    );
    w.execute("INSERT INTO public.t5 (id) VALUES (1)").unwrap();
    assert_eq!(printed(&mut w, "SELECT * FROM public.t5"), ["1|50"]);
    assert_eq!(
        printed(&mut w, "SELECT pg_get_expr(adbin, adrelid) FROM pg_attrdef WHERE adrelid = 'public.t5'::regclass"),
        ["nextval('public.sq'::regclass)"]
    );
    assert_eq!(
        printed(&mut w, "SELECT pg_get_viewdef('public.v3'::regclass)"),
        [" SELECT public.f() AS ff,\n    public.g(id) AS gg,\n    id,\n    g\n   FROM public.a;"]
    );
    // Printed by an empty path: every name of the file's by its schema.
    w.execute("SET search_path = ''").unwrap();
    assert_eq!(
        printed(&mut w, index),
        ["CREATE INDEX t_i ON s.t USING btree (s.ident(x)) WHERE (s.ident(x) > 0)"]
    );
    assert_eq!(printed(&mut w, "SELECT public.fr(), public.fa()"), ["12|1"]);
    // Each read again as made once the file is opened again.
    drop(w);
    let mut w = opened();
    w.execute("SET search_path = s, public").unwrap();
    assert_eq!(printed(&mut w, "SELECT fr(), fa(), fq()"), ["12|1|1"]);
    assert_eq!(printed(&mut w, "SELECT * FROM public.v3 ORDER BY id"), ["1|10|1|10", "1|20|2|20"]);
    assert_eq!(printed(&mut w, domain), ["CHECK ((VALUE < g(1)))|f()"]);
}

#[test]
fn a_call_finds_its_function_by_its_arguments_types_among_every_schema_the_path_searches() {
    // Each answered, refused or printed as PostgreSQL 18.6 did on 28818 (2026-11-18).
    // A snail is one schema: `public`'s and `s`'s, opened together.
    let mut w = weather::writing_together(
        "session-overloads",
        &[
            "CREATE TABLE t (id integer PRIMARY KEY, n integer);
             CREATE FUNCTION g(i integer) RETURNS text LANGUAGE sql IMMUTABLE RETURN 'p:' || i;
             CREATE FUNCTION lower(i integer) RETURNS text LANGUAGE sql IMMUTABLE RETURN 'mine:' || i;
             CREATE FUNCTION h(i integer) RETURNS text LANGUAGE sql IMMUTABLE RETURN 'p:' || i;
             CREATE FUNCTION k(x text) RETURNS text LANGUAGE sql IMMUTABLE RETURN 'p:' || x;
             CREATE FUNCTION u(a bigint) RETURNS text LANGUAGE sql IMMUTABLE RETURN 'p:big';
             CREATE FUNCTION w(a bigint) RETURNS text LANGUAGE sql IMMUTABLE RETURN 'p:big';",
            "CREATE SCHEMA s;
             CREATE FUNCTION s.g(t text) RETURNS text LANGUAGE sql IMMUTABLE RETURN 's:' || t;
             CREATE FUNCTION s.h(i integer) RETURNS text LANGUAGE sql IMMUTABLE RETURN 's:' || i;
             CREATE FUNCTION s.k(a integer, b integer DEFAULT 1) RETURNS text LANGUAGE sql IMMUTABLE
                 RETURN 's:' || (a + b);
             CREATE FUNCTION s.u(a numeric) RETURNS text LANGUAGE sql IMMUTABLE RETURN 's:num';
             CREATE FUNCTION s.w(a integer) RETURNS text LANGUAGE sql IMMUTABLE RETURN 's:int';",
        ],
    );
    w.execute("INSERT INTO t VALUES (1, 10), (2, 20)").unwrap();
    let no = |call: &str, why: &str| format!("function {call} {why}");
    w.execute("SET search_path = s, public").unwrap();
    for (q, rows) in [
        ("SELECT g(1), g('x'), g('x'::varchar)", vec!["p:1|s:x|s:x"]),
        ("SELECT g(n) FROM t ORDER BY id", vec!["p:10", "p:20"]),
        ("SELECT id FROM t WHERE g(n) = 'p:10'", vec!["1"]),
        ("SELECT h(1), g(NULL) IS NULL", vec!["s:1|t"]),
        ("SELECT k(1), k(a => 2), k('x'), k(1, 2), k(x => 'y')", vec!["s:2|s:3|p:x|s:3|p:y"]),
        ("SELECT u(1.5), w(1), w(1::bigint), u(1::bigint)", vec!["s:num|s:int|p:big|p:big"]),
        ("SELECT lower(n::smallint) FROM t ORDER BY id", vec!["mine:10", "mine:20"]),
    ] {
        assert_eq!(printed(&mut w, q), rows, "{q}");
    }
    assert!(refused(&mut w, "SELECT g(1::bigint)").starts_with(&no("g(bigint)", "does not exist")));
    assert!(refused(&mut w, "SELECT u(1)").starts_with(&no("u(integer)", "is not unique")));
    assert!(refused(&mut w, "SELECT w(1::smallint)").starts_with(&no("w(smallint)", "is not unique")));
    // Each stored expression keeps the function its arguments chose as it was made.
    for st in [
        "CREATE TABLE public.t2 (id integer PRIMARY KEY, n integer, x text DEFAULT g(5), \
         c text CHECK (g(n) <> 'p:7'), y text GENERATED ALWAYS AS (g(n)) STORED)",
        "CREATE VIEW public.v2 AS SELECT id, g(n) AS gn, g('lit') AS gl FROM public.t2",
        "CREATE FUNCTION public.fr(i integer) RETURNS text LANGUAGE sql IMMUTABLE RETURN g(i) || g('q')",
        // A parameter's DEFAULT chooses its call by its arguments' types, as the body does.
        "CREATE FUNCTION public.fe(i integer, j text DEFAULT g(5)) RETURNS text LANGUAGE sql \
         IMMUTABLE RETURN j",
        "INSERT INTO public.t2 (id, n) VALUES (1, 1)",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    assert!(refused(&mut w, "INSERT INTO public.t2 (id, n) VALUES (7, 7)")
        .starts_with("new row for relation \"t2\" violates check constraint \"t2_n_check\""));
    w.execute("SET search_path = public, s").unwrap();
    for (q, rows) in [
        ("SELECT g(1), g('x'), g('x'::varchar), h(1)", vec!["p:1|s:x|s:x|p:1"]),
        ("SELECT lower(1), lower('AB'), lower(1::smallint)", vec!["mine:1|ab|mine:1"]),
        ("SELECT g(n::text) FROM t ORDER BY id", vec!["s:10", "s:20"]),
    ] {
        assert_eq!(printed(&mut w, q), rows, "{q}");
    }
    let defaults = "SELECT pg_get_expr(adbin, adrelid) FROM pg_attrdef WHERE adrelid = \
                    'public.t2'::regclass ORDER BY adnum";
    let v = "SELECT pg_get_viewdef('public.v2'::regclass)";
    w.execute("RESET search_path").unwrap();
    w.execute("INSERT INTO t2 (id, n) VALUES (2, 2)").unwrap();
    for (q, rows) in [
        ("SELECT id, x, y FROM t2 ORDER BY id", vec!["1|p:5|p:1", "2|p:5|p:2"]),
        ("SELECT * FROM v2 ORDER BY id", vec!["1|p:1|s:lit", "2|p:2|s:lit"]),
        ("SELECT fr(3)", vec!["p:3s:q"]),
        ("SELECT fe(1)", vec!["p:5"]),
    ] {
        assert_eq!(printed(&mut w, q), rows, "{q}");
    }
    assert_eq!(printed(&mut w, defaults), ["g(5)", "g(n)"]);
    assert_eq!(
        printed(&mut w, "SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid = 't2'::regclass AND contype = 'c'"),
        ["CHECK ((g(n) <> 'p:7'::text))"]
    );
    assert_eq!(
        printed(&mut w, v),
        [" SELECT id,\n    g(n) AS gn,\n    s.g('lit'::text) AS gl\n   FROM t2;"]
    );
    w.execute("SET search_path = s, public").unwrap();
    assert_eq!(
        printed(&mut w, v),
        [" SELECT id,\n    g(n) AS gn,\n    g('lit'::text) AS gl\n   FROM t2;"]
    );
}

#[test]
fn a_stored_call_keeps_the_function_its_arguments_chose_over_the_whole_question() {
    // Each made, answered and printed as PostgreSQL 18.6 did on 28818 (2026-11-19): a view's or a
    // body's call reading a derived table's, a WITH query's or a subquery's column keeps
    // `public.g(integer)`, chosen by that column's type as the view or the function was made.
    // A snail is one schema: `public`'s and `s`'s, opened together.
    let mut w = weather::writing_together(
        "session-whole-question",
        &[
            "CREATE TABLE t (id integer PRIMARY KEY, n integer);
             CREATE FUNCTION g(i integer) RETURNS text LANGUAGE sql IMMUTABLE RETURN 'p:' || i;",
            "CREATE SCHEMA s;
             CREATE FUNCTION s.g(t text) RETURNS text LANGUAGE sql IMMUTABLE RETURN 's:' || t;",
        ],
    );
    w.execute("INSERT INTO t VALUES (1, 10)").unwrap();
    w.execute("SET search_path = s, public").unwrap();
    for st in [
        "CREATE VIEW public.v1 AS SELECT g(d.n) AS x FROM (SELECT n FROM t) d",
        "CREATE VIEW public.v2 AS WITH w AS (SELECT n FROM t) SELECT g(w.n) AS x FROM w",
        "CREATE VIEW public.v3 AS SELECT (SELECT g(n) FROM t LIMIT 1) AS x",
        "CREATE VIEW public.v4 AS SELECT g(id) AS x, \
         (SELECT g(t2.n) FROM t t2 WHERE t2.id = t.id) AS y FROM t",
        "CREATE FUNCTION public.fb() RETURNS text LANGUAGE sql \
         BEGIN ATOMIC SELECT g(d.n) FROM (SELECT n FROM t) d LIMIT 1; END",
        "CREATE FUNCTION public.fr() RETURNS text LANGUAGE sql RETURN (SELECT g(n) FROM t LIMIT 1)",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    w.execute("RESET search_path").unwrap();
    for (q, rows) in [
        ("SELECT x FROM v1", vec!["p:10"]),
        ("SELECT x FROM v2", vec!["p:10"]),
        ("SELECT x FROM v3", vec!["p:10"]),
        ("SELECT x, y FROM v4", vec!["p:1|p:10"]),
        ("SELECT fb(), fr()", vec!["p:10|p:10"]),
        (
            "SELECT pg_get_viewdef('v1'::regclass)",
            vec![" SELECT g(n) AS x\n   FROM ( SELECT t.n\n           FROM t) d;"],
        ),
        (
            "SELECT pg_get_viewdef('v3'::regclass)",
            vec![" SELECT ( SELECT g(t.n) AS g\n           FROM t\n         LIMIT 1) AS x;"],
        ),
        (
            "SELECT pg_get_functiondef('fr'::regproc)",
            vec![
                "CREATE OR REPLACE FUNCTION public.fr()\n RETURNS text\n LANGUAGE sql\nRETURN \
                 (SELECT g(t.n) AS g FROM t LIMIT 1)\n",
            ],
        ),
    ] {
        assert_eq!(printed(&mut w, q), rows, "{q}");
    }
}

#[test]
fn a_stored_call_keeps_the_function_chosen_at_its_place_in_the_question() {
    // Each made, answered and printed as PostgreSQL 18.6 did on 28818 (2026-11-20): two calls of
    // one text over two relations' `n` choose apart, and a body's call naming a parameter keeps
    // what its arguments chose over the subquery's table.
    // A snail is one schema: one of each, opened together.
    let paths = weather::written_apart(
        "session-call-places",
        &[
            "CREATE TABLE ta (id integer PRIMARY KEY, n integer);
             CREATE TABLE tb (id integer PRIMARY KEY, n text);
             CREATE FUNCTION g(i integer) RETURNS text LANGUAGE sql IMMUTABLE RETURN 'p:' || i;",
            "CREATE SCHEMA s;
             CREATE FUNCTION s.g(t text) RETURNS text LANGUAGE sql IMMUTABLE RETURN 's:' || t;",
        ],
    );
    let refs: Vec<&std::path::Path> = paths.iter().map(|p| p.as_path()).collect();
    let mut w = Snails::open_writing(&refs).unwrap();
    w.execute("INSERT INTO ta VALUES (1, 10)").unwrap();
    w.execute("INSERT INTO tb VALUES (1, 'x')").unwrap();
    w.execute("SET search_path = s, public").unwrap();
    for st in [
        "CREATE VIEW public.v5 AS SELECT g(n) AS x FROM ta UNION ALL SELECT g(n) FROM tb",
        "CREATE VIEW public.v6 AS SELECT g(n) AS x, (SELECT g(n) FROM tb LIMIT 1) AS y FROM ta",
        "CREATE FUNCTION public.f12(m integer) RETURNS text LANGUAGE sql \
         RETURN (SELECT g(n + m) FROM ta LIMIT 1)",
        "CREATE FUNCTION public.f13(m text) RETURNS text LANGUAGE sql \
         RETURN (SELECT g(n || m) || g(id + length(m)) FROM tb LIMIT 1)",
        "CREATE FUNCTION public.f14(m integer) RETURNS text LANGUAGE sql \
         BEGIN ATOMIC SELECT g(m) || g(n) FROM tb LIMIT 1; END",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    w.execute("RESET search_path").unwrap();
    for (q, rows) in [
        ("SELECT x FROM v5 ORDER BY x", vec!["p:10", "s:x"]),
        ("SELECT x, y FROM v6", vec!["p:10|s:x"]),
        ("SELECT f12(1), f13('q'), f14(2)", vec!["p:11|s:xqp:2|p:2s:x"]),
        (
            "SELECT pg_get_viewdef('v5'::regclass)",
            vec![" SELECT g(ta.n) AS x\n   FROM ta\nUNION ALL\n SELECT s.g(tb.n) AS x\n   FROM tb;"],
        ),
        (
            "SELECT pg_get_viewdef('v6'::regclass)",
            vec![
                " SELECT g(n) AS x,\n    ( SELECT s.g(tb.n) AS g\n           FROM tb\n         LIMIT \
                 1) AS y\n   FROM ta;",
            ],
        ),
        (
            "SELECT pg_get_functiondef('f13'::regproc)",
            vec![
                "CREATE OR REPLACE FUNCTION public.f13(m text)\n RETURNS text\n LANGUAGE sql\nRETURN \
                 (SELECT (s.g((tb.n || f13.m)) || g((tb.id + length(f13.m)))) FROM tb LIMIT 1)\n",
            ],
        ),
    ] {
        assert_eq!(printed(&mut w, q), rows, "{q}");
    }
}

#[test]
fn a_shared_names_call_is_volatile_only_where_the_function_its_arguments_choose_is() {
    // Each answered as PostgreSQL 18.6 did on 28818 (2026-11-19): `d('')` and `d(t)` choose the
    // immutable `public.d(text)`, left unmade where nothing reads it; `d(n)` the volatile `s.d`.
    // A snail is one schema: one of each, opened together.
    let paths = weather::written_apart(
        "session-shared-volatile",
        &[
            "CREATE FUNCTION public.d(t text) RETURNS integer LANGUAGE sql IMMUTABLE RETURN 1 / length(t);
             CREATE TABLE z (id integer PRIMARY KEY, t text, n integer);",
            "CREATE SCHEMA s;
             CREATE FUNCTION s.d(i integer) RETURNS integer LANGUAGE sql VOLATILE RETURN i;",
        ],
    );
    let refs: Vec<&std::path::Path> = paths.iter().map(|p| p.as_path()).collect();
    let mut w = Snails::open_writing(&refs).unwrap();
    w.execute("INSERT INTO z VALUES (1, '', 0), (2, 'ab', 5)").unwrap();
    w.execute("SET search_path = s, public").unwrap();
    for (q, rows) in [
        ("SELECT x FROM (SELECT 1 AS x, d('') AS y) q", vec!["1"]),
        ("SELECT id FROM (SELECT id, d(t) AS y FROM z) q ORDER BY id", vec!["1", "2"]),
        ("SELECT id FROM (SELECT id, d(t) AS y FROM z) q WHERE id = 1", vec!["1"]),
        ("WITH w AS (SELECT id, d(t) AS y FROM z) SELECT id FROM w ORDER BY id", vec!["1", "2"]),
        ("SELECT id FROM (SELECT id, d(n) AS y FROM z) q ORDER BY id", vec!["1", "2"]),
        ("SELECT id, y FROM (SELECT id, d(n) AS y FROM z) q ORDER BY id", vec!["1|0", "2|5"]),
    ] {
        assert_eq!(printed(&mut w, q), rows, "{q}");
    }
    assert!(refused(&mut w, "SELECT id, y FROM (SELECT id, d(t) AS y FROM z) q")
        .starts_with("division by zero"));
}

#[test]
fn a_shared_names_call_is_typed_over_its_querys_every_clause_and_its_with_queries() {
    // Each answered as PostgreSQL 18.6 did on 28818 (2026-11-20): a call in a WITH query's ORDER BY,
    // or reading a WITH query's column, chooses by its arguments' types, `public.d(text)` immutable,
    // so the WITH query is read in place and its `y` left unmade; `d(n)` the volatile `s.d`.
    // A snail is one schema: one of each, opened together.
    let paths = weather::written_apart(
        "session-shared-clauses",
        &[
            "CREATE FUNCTION public.d(t text) RETURNS integer LANGUAGE sql IMMUTABLE RETURN 1 / length(t);
             CREATE TABLE z (id integer PRIMARY KEY, t text, n integer);",
            "CREATE SCHEMA s;
             CREATE FUNCTION s.d(i integer) RETURNS integer LANGUAGE sql VOLATILE RETURN i;",
        ],
    );
    let refs: Vec<&std::path::Path> = paths.iter().map(|p| p.as_path()).collect();
    let mut w = Snails::open_writing(&refs).unwrap();
    w.execute("INSERT INTO z VALUES (1, '', 0), (2, 'ab', 5)").unwrap();
    w.execute("SET search_path = s, public").unwrap();
    for q in [
        "WITH w AS (SELECT id, d(t) AS y FROM z ORDER BY d(t || 'x')) SELECT id FROM w ORDER BY id",
        "WITH w AS (SELECT id, t FROM z) SELECT id FROM (SELECT id, d(t) AS y FROM w) q ORDER BY id",
        "WITH w AS (SELECT id, n FROM z) SELECT id FROM (SELECT id, d(n) AS y FROM w) q ORDER BY id",
        "WITH w AS (SELECT id, t FROM z), v AS (SELECT id, d(t) AS y FROM w) \
         SELECT id FROM v ORDER BY id",
        "WITH w AS (WITH u AS (SELECT id, t FROM z) SELECT id, d(t) AS y FROM u) \
         SELECT id FROM w ORDER BY id",
        "WITH w AS (SELECT id, d(t) AS y FROM z ORDER BY id LIMIT d('a') + 1 OFFSET d('b') - 1) \
         SELECT id FROM w ORDER BY id",
    ] {
        assert_eq!(printed(&mut w, q), ["1", "2"], "{q}");
    }
    for q in [
        "WITH w AS (SELECT id, d(t) AS y FROM z ORDER BY d(n)) SELECT id FROM w ORDER BY id",
        "SELECT id, y FROM (WITH w AS (SELECT id, t FROM z) SELECT id, d(t) AS y FROM w) q",
    ] {
        assert!(refused(&mut w, q).starts_with("division by zero"), "{q}");
    }
}

#[test]
fn a_new_functions_quoted_body_finds_itself_and_a_body_in_sqls_own_words_does_not() {
    // Each taken, answered or refused as PostgreSQL 18.6 did on 28818 (2026-11-19): a quoted body
    // is read once the function's pg_proc row stands, one in SQL's own words before it.
    // A snail is one schema: one of each, opened together.
    let paths = weather::written_apart(
        "session-own-row",
        &[
            "CREATE TABLE z (id integer PRIMARY KEY);
             CREATE FUNCTION public.h(b bigint) RETURNS text LANGUAGE sql AS 'SELECT ''big''';
             CREATE FUNCTION public.g(b bigint) RETURNS text LANGUAGE sql AS 'SELECT ''big''';",
            "CREATE SCHEMA s;",
            "CREATE SCHEMA s2;
             CREATE FUNCTION s2.h(t text) RETURNS text LANGUAGE sql AS 'SELECT ''txt''';",
        ],
    );
    let refs: Vec<&std::path::Path> = paths.iter().map(|p| p.as_path()).collect();
    let mut w = Snails::open_writing(&refs).unwrap();
    let no = |call: &str| format!("function {call}(integer) does not exist");
    w.execute("SET search_path = s, s2, public").unwrap();
    for st in [
        "CREATE FUNCTION s.h(i integer) RETURNS integer LANGUAGE sql \
         AS 'SELECT CASE WHEN i <= 0 THEN 0 ELSE h(i - 1) + 1 END'",
        "CREATE FUNCTION s.g(i integer) RETURNS integer LANGUAGE sql RETURN length(g(i::bigint)) + 1",
        "CREATE FUNCTION s.lower(i integer) RETURNS integer LANGUAGE sql \
         AS 'SELECT CASE WHEN i <= 0 THEN 0 ELSE lower(i - 1) + 5 END'",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    for (st, call) in [
        (
            "CREATE FUNCTION s.fr2(n integer) RETURNS integer LANGUAGE sql \
             RETURN CASE WHEN n <= 0 THEN 0 ELSE fr2(n - 1) + 2 END",
            "fr2",
        ),
        (
            "CREATE FUNCTION s.fr3(n integer) RETURNS integer LANGUAGE sql \
             BEGIN ATOMIC SELECT CASE WHEN n <= 0 THEN 0 ELSE fr3(n - 1) + 2 END; END",
            "fr3",
        ),
    ] {
        assert!(refused(&mut w, st).starts_with(&no(call)), "{st}");
    }
    assert_eq!(printed(&mut w, "SELECT h(3), h(3::bigint), h('x'), g(1)"), ["3|big|txt|4"]);
    w.execute("SET search_path = s, pg_catalog, s2, public").unwrap();
    assert_eq!(printed(&mut w, "SELECT lower(2), lower('AB')"), ["10|ab"]);
    assert!(refused(
        &mut w,
        "CREATE FUNCTION s.upper(i integer) RETURNS integer LANGUAGE sql \
         RETURN CASE WHEN i <= 0 THEN 0 ELSE upper(i - 1) + 5 END"
    )
    .starts_with(&no("upper")));
}

#[test]
fn a_stored_expression_keeps_pg_catalogs_function_where_the_file_later_makes_one_of_its_name() {
    // Each answered, refused or printed as PostgreSQL 18.6 did on 28818 (2026-11-18).
    // A snail is one schema: one of each, opened together.
    let paths = weather::written_apart(
        "session-pg-catalog-pinned",
        &[
            "CREATE TABLE r7 (id integer PRIMARY KEY, c integer CHECK (c < length(lower('ABC'))),
                 z text GENERATED ALWAYS AS (lower('Q' || id)) STORED);
             CREATE FUNCTION fl(t text) RETURNS text LANGUAGE sql IMMUTABLE RETURN lower(t);",
            "CREATE SCHEMA s;",
        ],
    );
    let refs: Vec<&std::path::Path> = paths.iter().map(|p| p.as_path()).collect();
    let mut w = Snails::open_writing(&refs).unwrap();
    let defaults = "SELECT pg_get_expr(adbin, adrelid) FROM pg_attrdef WHERE adrelid = \
                    'public.r7'::regclass";
    let fl = "SELECT pg_get_functiondef('public.fl'::regproc)";
    let fl_text = |call: &str| {
        format!(
            "CREATE OR REPLACE FUNCTION public.fl(t text)\n RETURNS text\n LANGUAGE sql\n \
             IMMUTABLE\nRETURN {call}(t)\n"
        )
    };
    for st in [
        "CREATE FUNCTION s.lower(t text) RETURNS text LANGUAGE sql IMMUTABLE RETURN 'mine'",
        "SET search_path = s, pg_catalog, public",
        "INSERT INTO public.r7 (id, c) VALUES (1, 2)",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    assert!(refused(&mut w, "INSERT INTO public.r7 (id, c) VALUES (2, 3)")
        .starts_with("new row for relation \"r7\" violates check constraint \"r7_c_check\""));
    for (q, rows) in [
        ("SELECT z FROM public.r7", vec!["q1".to_string()]),
        ("SELECT public.fl('XY')", vec!["xy".to_string()]),
        ("SELECT lower('XY')", vec!["mine".to_string()]),
        (defaults, vec!["pg_catalog.lower(('Q'::text || id))".to_string()]),
        (
            "SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid = \
             'public.r7'::regclass AND contype = 'c'",
            vec!["CHECK ((c < length(pg_catalog.lower('ABC'::text))))".to_string()],
        ),
        (fl, vec![fl_text("pg_catalog.lower")]),
    ] {
        assert_eq!(printed(&mut w, q), rows, "{q}");
    }
    w.execute("RESET search_path").unwrap();
    assert_eq!(printed(&mut w, defaults), ["lower(('Q'::text || id))"]);
    assert_eq!(printed(&mut w, fl), [fl_text("lower")]);
}

#[test]
fn a_type_of_pg_catalogs_is_printed_by_its_schema_where_the_path_finds_the_files_first() {
    // Printed as PostgreSQL 18.6 did on 28818 (2026-11-19), W81.
    // A snail is one schema: one of each, opened together.
    let paths = weather::written_apart(
        "session-shadowed-type",
        &[
            "CREATE TABLE w81 (id integer PRIMARY KEY, \
             r int4range DEFAULT '[1,2)'::int4range);",
            "CREATE SCHEMA s;",
        ],
    );
    let refs: Vec<&std::path::Path> = paths.iter().map(|p| p.as_path()).collect();
    let mut w = Snails::open_writing(&refs).unwrap();
    let default = "SELECT pg_get_expr(adbin, adrelid) FROM pg_attrdef \
                   WHERE adrelid = 'public.w81'::regclass";
    let names = "SELECT 's.int4range'::regtype::text, 'pg_catalog.int4range'::regtype::text, \
                 'pg_catalog.int4range[]'::regtype::text, 's.int4range[]'::regtype::text";
    w.execute("CREATE TYPE s.int4range AS ENUM ('a')").unwrap();
    assert_eq!(printed(&mut w, default), ["'[1,2)'::int4range"]);
    w.execute("SET search_path = s, pg_catalog, public").unwrap();
    assert_eq!(printed(&mut w, default), ["'[1,2)'::pg_catalog.int4range"]);
    assert_eq!(
        printed(&mut w, names),
        ["int4range|pg_catalog.int4range|pg_catalog.int4range[]|int4range[]"]
    );
    w.execute("RESET search_path").unwrap();
    assert_eq!(
        printed(&mut w, "SELECT 's.int4range'::regtype::text, 'pg_catalog.int4range'::regtype::text"),
        ["s.int4range|int4range"]
    );
}

#[test]
fn a_reg_types_name_finds_the_files_type_along_the_path_before_pg_catalogs() {
    // Each answered as PostgreSQL 18.6 did on 28818 (2026-11-20), W121: a type's name finds the
    // file's enum where the path names its schema before pg_catalog, and pg_catalog's where
    // pg_catalog comes first; a DEFAULT made before the enum still reads pg_catalog's.
    let path = weather::tmp("session-path-regtype.snail");
    let catalog = warren_snail::catalog::Catalog::parse(
        "CREATE SCHEMA w; CREATE TABLE w.td (id integer PRIMARY KEY, \
         r int4range DEFAULT '[1,2)'::int4range, r2 int4range DEFAULT '[3,4)');",
    )
    .unwrap();
    weather::write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("CREATE TYPE w.int4range AS ENUM ('a')").unwrap();
    w.execute("SET search_path = w, pg_catalog, public").unwrap();
    w.execute("INSERT INTO w.td (id) VALUES (1)").unwrap();
    for (q, rows) in [
        (
            "SELECT 'int4range'::regtype::text, 'int4range[]'::regtype::text, \
             'pg_catalog.int4range'::regtype::text, 'w.int4range'::regtype::text",
            vec!["int4range|int4range[]|pg_catalog.int4range|int4range"],
        ),
        ("SELECT 'int4range'::regtype::oid = 'w.int4range'::regtype::oid", vec!["t"]),
        ("SELECT format_type('int4range'::regtype, NULL)", vec!["int4range"]),
        (
            "SELECT pg_get_expr(adbin, adrelid) FROM pg_attrdef \
             WHERE adrelid = 'w.td'::regclass ORDER BY adnum",
            vec!["'[1,2)'::pg_catalog.int4range", "'[3,4)'::pg_catalog.int4range"],
        ),
        ("SELECT id, r::text, r2::text FROM w.td", vec!["1|[1,2)|[3,4)"]),
        ("SELECT pg_typeof(r)::text FROM w.td", vec!["pg_catalog.int4range"]),
    ] {
        assert_eq!(printed(&mut w, q), rows, "{q}");
    }
    w.execute("SET search_path = w, public").unwrap();
    assert_eq!(
        printed(&mut w, "SELECT 'int4range'::regtype::oid = 'pg_catalog.int4range'::regtype::oid"),
        ["t"]
    );
}

#[test]
fn a_casts_type_name_finds_the_files_type_along_the_path_before_pg_catalogs() {
    // Each answered or refused as PostgreSQL 18.6 did on 28818 (2026-11-21), W126: a cast's type
    // named alone is the file's enum where the path names its schema before pg_catalog, and
    // pg_catalog's where pg_catalog comes first; a column made before the enum stays pg_catalog's.
    let path = weather::tmp("session-path-cast.snail");
    let catalog = warren_snail::catalog::Catalog::parse(
        "CREATE SCHEMA w; CREATE TYPE w.int4range AS ENUM ('a', 'b'); \
         CREATE TABLE w.td (id integer PRIMARY KEY, r int4range);",
    )
    .unwrap();
    weather::write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("SET search_path = w, pg_catalog, public").unwrap();
    w.execute("INSERT INTO td VALUES (1, '[1,2)')").unwrap();
    for (q, rows) in [
        ("SELECT 'a'::int4range", vec!["a"]),
        ("SELECT pg_typeof('a'::int4range)::text", vec!["int4range"]),
        ("SELECT CAST('b' AS int4range)", vec!["b"]),
        ("SELECT 'a'::int4range < 'b'::int4range", vec!["t"]),
        ("SELECT '[5,6)'::pg_catalog.int4range, 'a'::w.int4range", vec!["[5,6)|a"]),
        ("SELECT ARRAY['a', 'b']::int4range[]", vec!["{a,b}"]),
        ("SELECT pg_typeof(ARRAY['a']::int4range[])::text", vec!["int4range[]"]),
        ("SELECT int4range 'a', '{a}'::int4range[]", vec!["a|{a}"]),
        ("SELECT r, pg_typeof(r)::text, r = '[1,2)' FROM td", vec!["[1,2)|pg_catalog.int4range|t"]),
    ] {
        assert_eq!(printed(&mut w, q), rows, "{q}");
    }
    assert_eq!(
        refused(&mut w, "SELECT '[5,6)'::int4range"),
        "invalid input value for enum int4range: \"[5,6)\""
    );
    for path in ["pg_catalog, w, public", "w, public"] {
        w.execute(&format!("SET search_path = {path}")).unwrap();
        assert_eq!(printed(&mut w, "SELECT '[5,6)'::int4range"), ["[5,6)"], "{path}");
        assert_eq!(
            refused(&mut w, "SELECT 'a'::int4range"),
            "malformed range literal: \"a\"\nDETAIL:  Missing left parenthesis or bracket.",
            "{path}"
        );
    }
}

#[test]
fn a_columns_or_parameters_type_named_alone_finds_the_files_type_along_the_path() {
    // Each answered as PostgreSQL 18.6 did on 28818 (2026-12-04), W132: a column's, an added
    // column's or a parameter's type named alone is the file's enum where the path names its
    // schema before pg_catalog, pg_catalog's where it is named so or pg_catalog comes first; the
    // file opened again keeps each as it was made.
    let path = weather::tmp("session-path-column-type.snail");
    let catalog = warren_snail::catalog::Catalog::parse(
        "CREATE SCHEMA w; CREATE TYPE w.int4range AS ENUM ('a', 'b');",
    )
    .unwrap();
    weather::write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for st in [
        "SET search_path = w, pg_catalog, public",
        "CREATE TABLE w.t2 (r int4range)",
        "INSERT INTO w.t2 VALUES ('a')",
        "CREATE FUNCTION w.fc(x int4range) RETURNS text LANGUAGE sql RETURN x::text",
        "ALTER TABLE w.t2 ADD COLUMN q int4range DEFAULT 'b'",
        "CREATE TABLE w.t3 (r pg_catalog.int4range)",
        "INSERT INTO w.t3 VALUES ('[1,3)')",
    ] {
        w.execute(st).unwrap();
    }
    for (q, rows) in [
        ("SELECT r, pg_typeof(r)::text, q FROM w.t2", vec!["a|int4range|b"]),
        ("SELECT w.fc('b')", vec!["b"]),
        ("SELECT pg_get_function_arguments('w.fc'::regproc)", vec!["x int4range"]),
        (
            "SELECT format_type(atttypid, atttypmod) FROM pg_attribute \
             WHERE attrelid = 'w.t2'::regclass AND attname = 'r'",
            vec!["int4range"],
        ),
        ("SELECT r, pg_typeof(r)::text FROM w.t3", vec!["[1,3)|pg_catalog.int4range"]),
    ] {
        assert_eq!(printed(&mut w, q), rows, "{q}");
    }
    drop(w);
    let mut w = Snail::open_writing(&path).unwrap();
    for st in [
        "SET search_path = pg_catalog, w, public",
        "CREATE TABLE w.t4 (r int4range)",
        "INSERT INTO w.t4 VALUES ('[1,3)')",
    ] {
        w.execute(st).unwrap();
    }
    for (q, rows) in [
        ("SELECT r, pg_typeof(r)::text FROM w.t4", vec!["[1,3)|int4range"]),
        ("SELECT r, pg_typeof(r)::text FROM w.t2", vec!["a|w.int4range"]),
    ] {
        assert_eq!(printed(&mut w, q), rows, "{q}");
    }
}

#[test]
fn an_array_types_name_with_its_underscore_finds_the_files_array() {
    // Each answered as PostgreSQL 18.6 did on 28818 (2026-11-20), R256.
    let path = weather::tmp("session-underscored-array.snail");
    let catalog = warren_snail::catalog::Catalog::parse(
        "CREATE TABLE a2 (id integer PRIMARY KEY); CREATE TYPE e2 AS ENUM ('x');",
    )
    .unwrap();
    weather::write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    assert_eq!(
        printed(
            &mut w,
            "SELECT '_a2'::regtype::text, '_e2'::regtype::text, 'public._a2'::regtype::text, \
             '_a2'::regtype = 'a2[]'::regtype, '_int4'::regtype::text"
        ),
        ["a2[]|e2[]|a2[]|t|integer[]"]
    );
    assert!(refused(&mut w, "SELECT '_nope'::regtype").starts_with("type \"_nope\" does not exist"));
}

#[test]
fn a_table_named_by_its_schema_is_read_for_more_than_its_columns() {
    // Each answered as PostgreSQL 18.6 did on 28818 (2026-11-19), R166.
    let path = weather::tmp("session-public-named.snail");
    let catalog = warren_snail::catalog::Catalog::parse(
        "CREATE TABLE t (id integer PRIMARY KEY, n integer); \
         CREATE TABLE r7 (id integer PRIMARY KEY, c integer, z text);",
    )
    .unwrap();
    weather::write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO t VALUES (1, 10), (2, 20)").unwrap();
    w.execute("INSERT INTO r7 VALUES (1, 5, 'q')").unwrap();
    for (q, rows) in [
        ("SELECT n FROM public.t ORDER BY id", vec!["10", "20"]),
        ("SELECT n + 1 FROM public.t ORDER BY t.id", vec!["11", "21"]),
        ("SELECT n FROM public.t ORDER BY public.t.id", vec!["10", "20"]),
        ("SELECT n FROM public.t ORDER BY id DESC", vec!["20", "10"]),
        ("SELECT c, 1 AS l FROM public.r7", vec!["5|1"]),
        ("SELECT z, upper('XY') FROM public.r7", vec!["q|XY"]),
    ] {
        assert_eq!(printed(&mut w, q), rows, "{q}");
    }
}

#[test]
fn a_set_operation_of_an_oid_and_a_reg_type_takes_its_first_arms_type() {
    // Each answered as PostgreSQL 18.6 did on 28818 (2026-11-19), R167.
    let path = weather::tmp("session-oid-union.snail");
    let catalog = warren_snail::catalog::Catalog::parse("CREATE TABLE t (id integer PRIMARY KEY);").unwrap();
    weather::write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for (q, rows) in [
        ("SELECT r::text FROM (SELECT 1259::oid AS r UNION SELECT 'pg_class'::regclass) q", vec!["1259"]),
        ("SELECT r::text FROM (SELECT 'pg_class'::regclass AS r UNION SELECT 1259::oid) q", vec!["pg_class"]),
        (
            "SELECT r::text FROM (SELECT 1259::oid AS r UNION ALL SELECT 'pg_class'::regclass) q",
            vec!["1259", "1259"],
        ),
    ] {
        assert_eq!(printed(&mut w, q), rows, "{q}");
    }
}

#[test]
fn drop_index_lets_a_strand_go_over_the_rows_its_table_holds() {
    // Each taken, answered or refused as PostgreSQL 18.6 did on 28818 (2026-11-19), R123.
    let path = weather::tmp("session-drop-index.snail");
    let catalog = warren_snail::catalog::Catalog::parse(
        "CREATE TABLE b (id integer PRIMARY KEY, a_id integer, v integer);
         CREATE INDEX b_a ON b (a_id); CREATE INDEX b_v ON b (v);",
    )
    .unwrap();
    weather::write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for st in [
        "INSERT INTO b VALUES (1, 1, 100), (2, 1, 101), (3, 3, 102), (4, 3, 103), (5, 4, 104)",
        "DROP INDEX b_a",
        "DROP INDEX public.b_v",
        "DROP INDEX IF EXISTS nope",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    for (q, rows) in [
        ("SELECT count(*) FROM b WHERE a_id = 3", vec!["2"]),
        ("SELECT indexname::text FROM pg_indexes WHERE tablename = 'b'", vec!["b_pkey"]),
    ] {
        assert_eq!(printed(&mut w, q), rows, "{q}");
    }
    assert!(refused(&mut w, "DROP INDEX b_pkey")
        .starts_with("cannot drop index b_pkey because constraint b_pkey on table b requires it"));
}

#[test]
fn alter_index_and_alter_view_rename_and_set_over_the_rows_a_table_holds() {
    // Each taken, answered or refused as PostgreSQL 18.6 did on 28818 (2026-11-20), R119.
    let path = weather::tmp("session-alter-index.snail");
    let catalog = warren_snail::catalog::Catalog::parse(
        "CREATE TABLE a (id integer PRIMARY KEY, g integer);
         CREATE TABLE b (id integer PRIMARY KEY, a_id integer REFERENCES a (id), v integer, tags text[]);
         CREATE INDEX b_a ON b (a_id); CREATE INDEX b_tags ON b USING gin (tags);
         CREATE INDEX b_v ON b USING brin (v);",
    )
    .unwrap();
    weather::write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for st in [
        "INSERT INTO a VALUES (1, 10), (2, 20), (3, 30)",
        "INSERT INTO b VALUES (1, 1, 100, '{x}'), (2, 1, 200, '{y}'), (3, 3, 300, '{x,z}')",
        "ALTER INDEX b_a RENAME TO b_a2",
        "ALTER INDEX IF EXISTS b_a2 RENAME TO b_a3",
        "ALTER INDEX b_tags RENAME TO b_tags2",
        "ALTER INDEX b_v RENAME TO b_v2",
        "ALTER INDEX a_pkey RENAME TO a_pk",
        "ALTER INDEX b_a3 SET (fillfactor = 50, deduplicate_items = off)",
        "ALTER INDEX b_a3 RESET (fillfactor)",
        "ALTER INDEX b_a3 SET TABLESPACE pg_default",
        "CREATE VIEW v AS SELECT id, g FROM a",
        "CREATE VIEW w AS SELECT v.id, (SELECT max(x.g) FROM a x WHERE x.id = v.id) AS m FROM v \
         WHERE v.g > 10 ORDER BY v.id",
        "ALTER VIEW v RENAME TO v2",
        "BEGIN",
        "INSERT INTO b VALUES (5, 3, 500, '{q}')",
        "ALTER INDEX b_a3 RENAME TO b_a4",
        "INSERT INTO b VALUES (6, 3, 600, '{q}')",
        "COMMIT",
        "BEGIN",
        "ALTER INDEX b_a4 RENAME TO b_a5",
        "ROLLBACK",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    let skipped = w.execute("ALTER INDEX IF EXISTS nope RENAME TO x").unwrap();
    assert_eq!(skipped.notices, ["NOTICE:  relation \"nope\" does not exist, skipping"]);
    let answers = [
        (
            "SELECT indexrelid::regclass::text AS i FROM pg_index WHERE indrelid = 'b'::regclass \
             ORDER BY 1",
            vec!["b_a4", "b_pkey", "b_tags2", "b_v2"],
        ),
        (
            "SELECT conname::text AS c FROM pg_constraint WHERE conrelid = 'a'::regclass AND \
             contype = 'p'",
            vec!["a_pk"],
        ),
        (
            "SELECT pg_get_indexdef('b_a4'::regclass) AS d",
            vec!["CREATE INDEX b_a4 ON public.b USING btree (a_id) WITH (deduplicate_items=off)"],
        ),
        ("SELECT reloptions::text AS r FROM pg_class WHERE relname = 'b_a4'", vec!["{deduplicate_items=off}"]),
        ("SELECT count(*) AS n FROM b WHERE a_id = 3", vec!["3"]),
        ("SELECT id FROM b WHERE tags @> '{x}' ORDER BY id", vec!["1", "3"]),
        ("SELECT count(*) AS n FROM b WHERE v > 150", vec!["4"]),
        (
            "SELECT pg_get_viewdef('w'::regclass) AS d",
            vec![
                " SELECT id,\n    ( SELECT max(x.g) AS max\n           FROM a x\n          WHERE \
                 (x.id = v2.id)) AS m\n   FROM v2\n  WHERE (g > 10)\n  ORDER BY id;",
            ],
        ),
        ("SELECT * FROM w", vec!["2|20", "3|30"]),
        ("SELECT count(*) AS n FROM v2", vec!["3"]),
    ];
    for (q, rows) in &answers {
        assert_eq!(printed(&mut w, q), *rows, "{q}");
    }
    for (st, code, words) in [
        ("ALTER INDEX nope RENAME TO x", "42P01", "relation \"nope\" does not exist"),
        ("ALTER INDEX b_a4 RENAME TO a", "42P07", "relation \"a\" already exists"),
        ("ALTER INDEX b SET (fillfactor = 50)", "42809", "\"b\" is not an index"),
        ("ALTER VIEW a RENAME TO a2", "42809", "\"a\" is not a view"),
        (
            "ALTER INDEX b_a4 SET (fillfactor = 5)",
            "22023",
            "value 5 out of bounds for option \"fillfactor\"\nDETAIL:  Valid values are between \
             \"10\" and \"100\".",
        ),
        ("ALTER INDEX b_a4 SET (nope = 5)", "22023", "unrecognized parameter \"nope\""),
        (
            "ALTER INDEX b_a4 RESET (fillfactor = 5)",
            "42601",
            "RESET must not include values for parameters",
        ),
        ("ALTER INDEX b_a4 SET TABLESPACE nope", "42704", "tablespace \"nope\" does not exist"),
        ("ALTER VIEW v2 RENAME TO s.v9", "42601", "syntax error at or near \".\""),
        ("ALTER VIEW nope RENAME TO x", "42P01", "relation \"nope\" does not exist"),
    ] {
        let e = w.execute(st).err().unwrap_or_else(|| panic!("{st} was taken"));
        assert_eq!((e.sqlstate(), e.to_string().as_str()), (Some(code), words), "{st}");
    }
    // The file read again from its DDL holds the same.
    drop(w);
    let mut w = Snail::open_writing(&path).unwrap();
    for (q, rows) in &answers {
        assert_eq!(printed(&mut w, q), *rows, "{q}");
    }
}

#[test]
fn a_renamed_index_s_name_is_taken_and_its_old_name_let_go() {
    // Each taken, answered or refused as PostgreSQL 18.6 did on 28818 (2026-12-16), W494.
    let path = weather::tmp("session-renamed-index.snail");
    let catalog = warren_snail::catalog::Catalog::parse(
        "CREATE TABLE a (id integer PRIMARY KEY, g integer);
         CREATE TABLE b (id integer PRIMARY KEY, a_id integer REFERENCES a (id), v integer);
         CREATE INDEX b_a ON b (a_id);",
    )
    .unwrap();
    weather::write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    let refused = |w: &mut Snail, st: &str, words: &str| {
        let e = w.execute(st).err().unwrap_or_else(|| panic!("{st} was taken"));
        assert_eq!((e.sqlstate(), e.to_string().as_str()), (Some("42P07"), words), "{st}");
    };
    for st in ["ALTER INDEX b_a RENAME TO b_a2", "ALTER INDEX IF EXISTS b_a2 RENAME TO b_a3"] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    for st in [
        "CREATE TABLE b_a3 (x int)",
        "CREATE VIEW b_a3 AS SELECT 1 AS x",
        "CREATE SEQUENCE b_a3",
        "CREATE INDEX b_a3 ON b (v)",
    ] {
        refused(&mut w, st, "relation \"b_a3\" already exists");
    }
    for st in [
        "CREATE INDEX b_a ON b (v)",
        "CREATE TABLE b_a2 (x int)",
        "DROP INDEX b_a",
        "ALTER TABLE b RENAME CONSTRAINT b_pkey TO b_pk",
        "CREATE TABLE b_pkey (x int)",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    refused(&mut w, "CREATE TABLE b_pk (x int)", "relation \"b_pk\" already exists");
    let q = "SELECT relname::text AS r FROM pg_class WHERE relnamespace = 'public'::regnamespace \
             ORDER BY 1";
    let names = ["a", "a_pkey", "b", "b_a2", "b_a3", "b_pk", "b_pkey"];
    assert_eq!(printed(&mut w, q), names);
    drop(w);
    let mut w = Snail::open_writing(&path).unwrap();
    assert_eq!(printed(&mut w, q), names);
    refused(&mut w, "CREATE TABLE b_a3 (x int)", "relation \"b_a3\" already exists");
}

#[test]
fn unlogged_tables_and_sequences_are_marked_as_postgresql_marks_them() {
    // Each taken, answered or refused as PostgreSQL 18.6 did on 28818 (2026-11-20), R132.
    let path = weather::tmp("session-unlogged.snail");
    let catalog = warren_snail::catalog::Catalog::parse(
        "CREATE TABLE a (id integer PRIMARY KEY, g integer);
         CREATE TABLE b (id integer GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, a_id integer, v integer);
         CREATE INDEX b_a ON b (a_id); CREATE VIEW v AS SELECT id FROM a;",
    )
    .unwrap();
    weather::write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for st in [
        "INSERT INTO b (a_id, v) VALUES (1, 100), (2, 200)",
        "CREATE UNLOGGED TABLE q (id serial PRIMARY KEY, x integer)",
        "CREATE UNLOGGED TABLE uc (id integer, a_id integer REFERENCES a (id))",
        "ALTER TABLE b SET UNLOGGED",
        "CREATE UNLOGGED SEQUENCE us",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    let persistence = "SELECT relname::text AS r, relpersistence::text AS p FROM pg_class WHERE \
                       relnamespace = 'public'::regnamespace AND relkind IN ('r', 'i', 'S') ORDER BY 1";
    assert_eq!(
        printed(&mut w, persistence),
        [
            "a|p", "a_pkey|p", "b|u", "b_a|u", "b_id_seq|u", "b_pkey|u", "q|u", "q_id_seq|u",
            "q_pkey|u", "uc|u", "us|u"
        ]
    );
    assert_eq!(printed(&mut w, "INSERT INTO q (x) VALUES (1) RETURNING id"), ["1"]);
    assert_eq!(printed(&mut w, "SELECT count(*) AS n FROM b WHERE a_id = 2"), ["1"]);
    for st in [
        "ALTER TABLE b SET LOGGED",
        "ALTER TABLE b SET LOGGED",
        "CREATE UNLOGGED TABLE uq (id integer PRIMARY KEY)",
        "CREATE UNLOGGED TABLE uqc (id integer, u integer REFERENCES uq (id))",
        "CREATE TABLE lc (id integer, a_id integer REFERENCES a (id))",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    assert_eq!(
        printed(
            &mut w,
            "SELECT relname::text AS r, relpersistence::text AS p FROM pg_class WHERE relname IN \
             ('b', 'b_a', 'b_pkey', 'b_id_seq') ORDER BY 1"
        ),
        ["b|p", "b_a|p", "b_id_seq|p", "b_pkey|p"]
    );
    for (st, code, words) in [
        (
            "CREATE TABLE pc (id integer, q_id integer REFERENCES q (id))",
            "42P16",
            "constraints on permanent tables may reference only permanent tables",
        ),
        (
            "ALTER TABLE uqc SET LOGGED",
            "42P16",
            "could not change table \"uqc\" to logged because it references unlogged table \"uq\"",
        ),
        (
            "ALTER TABLE a SET UNLOGGED",
            "42P16",
            "could not change table \"a\" to unlogged because it references logged table \"lc\"",
        ),
        (
            "ALTER TABLE v SET UNLOGGED",
            "42809",
            "ALTER action SET UNLOGGED cannot be performed on relation \"v\"\nDETAIL:  This \
             operation is not supported for views.",
        ),
    ] {
        let e = w.execute(st).err().unwrap_or_else(|| panic!("{st} was taken"));
        assert_eq!((e.sqlstate(), e.to_string().as_str()), (Some(code), words), "{st}");
    }
    let skipped = w.execute("ALTER TABLE IF EXISTS nope SET UNLOGGED").unwrap();
    assert_eq!(skipped.notices, ["NOTICE:  relation \"nope\" does not exist, skipping"]);
    // The file read again from its DDL holds the same.
    drop(w);
    let mut w = Snail::open_writing(&path).unwrap();
    assert_eq!(
        printed(&mut w, persistence),
        [
            "a|p", "a_pkey|p", "b|p", "b_a|p", "b_id_seq|p", "b_pkey|p", "lc|p", "q|u",
            "q_id_seq|u", "q_pkey|u", "uc|u", "uq|u", "uq_pkey|u", "uqc|u", "us|u"
        ]
    );
}

#[test]
fn vacuum_prunes_and_analyze_reindex_and_cluster_are_answered_their_tags() {
    // Each taken, answered or refused as PostgreSQL 18.6 did on 28818 (2026-11-20), R109.
    let path = weather::tmp("session-maintenance.snail");
    let catalog = warren_snail::catalog::Catalog::parse(
        "CREATE SEQUENCE sq; CREATE TABLE a (id integer PRIMARY KEY, g integer);
         CREATE TABLE b (id integer PRIMARY KEY, a_id integer, v integer);
         CREATE INDEX b_a ON b (a_id); CREATE TABLE m (k integer PRIMARY KEY);
         CREATE VIEW vv AS SELECT id FROM a;",
    )
    .unwrap();
    weather::write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for st in [
        "INSERT INTO a VALUES (1, 10), (2, 20), (3, 30)",
        "INSERT INTO b VALUES (1, 1, 100), (2, 1, 200), (3, 2, 300), (4, 3, 400)",
        "DELETE FROM b WHERE id = 2",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    // The block holding the row deleted is pruned along each order; then none holds one.
    let first = w.execute("VACUUM b").unwrap();
    assert_eq!((first.statement, first.rewritten > 0), ("VACUUM", true));
    assert_eq!(w.execute("VACUUM").unwrap().rewritten, 0);
    // CLUSTER writes every block of the table's orders again, as `recut` cuts it afresh, where
    // VACUUM finds none to prune (phase 17's reading 3).
    assert_eq!(w.execute("VACUUM a").unwrap().rewritten, 0);
    assert!(w.execute("CLUSTER a USING a_pkey").unwrap().rewritten > 0);
    let warned = |w: &mut Snail, st: &str| w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    for (st, tag, notices) in [
        ("VACUUM FULL b", "VACUUM", vec![]),
        ("VACUUM (ANALYZE) b", "VACUUM", vec![]),
        ("VACUUM ANALYZE b (v)", "VACUUM", vec![]),
        (
            "VACUUM vv",
            "VACUUM",
            vec!["WARNING:  skipping \"vv\" --- cannot vacuum non-tables or special system tables"],
        ),
        ("ANALYZE", "ANALYZE", vec![]),
        ("ANALYZE a (g)", "ANALYZE", vec![]),
        (
            "ANALYZE sq",
            "ANALYZE",
            vec!["WARNING:  skipping \"sq\" --- cannot analyze non-tables or special system tables"],
        ),
        ("REINDEX TABLE a", "REINDEX", vec![]),
        ("REINDEX INDEX b_a", "REINDEX", vec![]),
        ("REINDEX SCHEMA public", "REINDEX", vec![]),
        ("REINDEX DATABASE", "REINDEX", vec![]),
        ("REINDEX SYSTEM", "REINDEX", vec![]),
        ("REINDEX TABLE CONCURRENTLY a", "REINDEX", vec![]),
        ("CLUSTER a USING a_pkey", "CLUSTER", vec![]),
        ("CLUSTER a", "CLUSTER", vec![]),
        ("CLUSTER", "CLUSTER", vec![]),
        ("BEGIN", "BEGIN", vec![]),
        ("ANALYZE a", "ANALYZE", vec![]),
        ("REINDEX TABLE a", "REINDEX", vec![]),
        ("CLUSTER a", "CLUSTER", vec![]),
        ("COMMIT", "COMMIT", vec![]),
    ] {
        let d = warned(&mut w, st);
        assert_eq!((d.statement, d.notices), (tag, notices.iter().map(|n| n.to_string()).collect()), "{st}");
    }
    for (q, rows) in [
        (
            "SELECT indexrelid::regclass::text AS i, indisclustered AS c FROM pg_index WHERE \
             indrelid = 'a'::regclass",
            vec!["a_pkey|t"],
        ),
        ("SELECT count(*) AS n FROM b", vec!["3"]),
        ("SELECT string_agg(id::text, ',' ORDER BY id) AS n FROM a", vec!["1,2,3"]),
    ] {
        assert_eq!(printed(&mut w, q), rows, "{q}");
    }
    for (begun, st, code, words) in [
        ("", "VACUUM nope", "42P01", "relation \"nope\" does not exist"),
        (
            "",
            "VACUUM b (nope)",
            "0A000",
            "ANALYZE option must be specified when a column list is provided",
        ),
        ("", "ANALYZE a (nope)", "42703", "column \"nope\" of relation \"a\" does not exist"),
        ("", "ANALYZE a (g, g)", "42701", "column \"g\" of relation \"a\" appears more than once"),
        ("", "CLUSTER m", "42704", "there is no previously clustered index for table \"m\""),
        ("", "CLUSTER b USING nope", "42704", "index \"nope\" for table \"b\" does not exist"),
        ("", "REINDEX TABLE nope", "42P01", "relation \"nope\" does not exist"),
        ("", "REINDEX INDEX a", "42809", "\"a\" is not an index"),
        ("", "REINDEX TABLE vv", "42809", "\"vv\" is not a table or materialized view"),
        ("", "REINDEX SCHEMA nope", "3F000", "schema \"nope\" does not exist"),
        ("", "CLUSTER vv", "42809", "\"vv\" is not a table or materialized view"),
        ("", "VACUUM (nope) a", "42601", "unrecognized VACUUM option \"nope\""),
        ("BEGIN", "VACUUM a", "25001", "VACUUM cannot run inside a transaction block"),
        (
            "BEGIN",
            "REINDEX SCHEMA public",
            "25001",
            "REINDEX SCHEMA cannot run inside a transaction block",
        ),
        ("BEGIN", "CLUSTER", "25001", "CLUSTER cannot run inside a transaction block"),
    ] {
        if !begun.is_empty() {
            w.execute(begun).unwrap();
        }
        let e = w.execute(st).err().unwrap_or_else(|| panic!("{st} was taken"));
        assert_eq!((e.sqlstate(), e.to_string().as_str()), (Some(code), words), "{st}");
        if !begun.is_empty() {
            w.execute("ROLLBACK").unwrap();
        }
    }
    // A server's counts are what VERBOSE prints; CLUSTER by another index lays the rows a table
    // holds out along it (R12).
    assert!(refused(&mut w, "VACUUM VERBOSE b").starts_with("VACUUM VERBOSE is refused"));
    assert_eq!(w.execute("CLUSTER b USING b_a").unwrap().statement, "CLUSTER");
}

#[test]
fn cluster_on_another_index_moves_the_mark_cluster_using_left() {
    // Each answered as PostgreSQL 18.6 did on 28818 (2026-12-04, phase 36's `r266t.probe`), R266.
    let path = weather::tmp("session-cluster-on.snail");
    let catalog = warren_snail::catalog::Catalog::parse(
        "CREATE TABLE b (id integer PRIMARY KEY, w integer, x text);
         CREATE INDEX b_i ON b (w); CREATE INDEX b_e ON b ((w + 1));",
    )
    .unwrap();
    weather::write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    let rows = |w: &mut Snail, st: &str| -> Vec<Vec<Option<String>>> {
        let d = w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
        as_written(&d.answer.expect("an answer"))
    };
    let marked = |w: &mut Snail| -> Vec<String> {
        rows(
            w,
            "SELECT indexrelid::regclass::text || '|' || indisclustered::text FROM pg_index \
             WHERE indrelid = 'b'::regclass ORDER BY 1",
        )
        .into_iter()
        .map(|r| r[0].clone().unwrap())
        .collect()
    };
    for st in [
        "INSERT INTO b VALUES (1, 30, 'p'), (2, 10, 'q'), (3, 20, 'r')",
        "CLUSTER b USING b_i",
        "ALTER TABLE b CLUSTER ON b_i",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    assert_eq!(marked(&mut w), ["b_e|false", "b_i|true", "b_pkey|false"]);
    for st in ["ALTER TABLE b CLUSTER ON b_e", "INSERT INTO b VALUES (4, 5, 's')", "CLUSTER b"] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    assert_eq!(marked(&mut w), ["b_e|true", "b_i|false", "b_pkey|false"]);
    w.execute("CLUSTER b USING b_pkey").unwrap();
    assert_eq!(marked(&mut w), ["b_e|false", "b_i|false", "b_pkey|true"]);
    w.execute("ALTER TABLE b SET WITHOUT CLUSTER").unwrap();
    assert_eq!(marked(&mut w), ["b_e|false", "b_i|false", "b_pkey|false"]);
    let ordered: Vec<String> = rows(&mut w, "SELECT id || '|' || w || '|' || x FROM b ORDER BY w")
        .into_iter()
        .map(|r| r[0].clone().unwrap())
        .collect();
    assert_eq!(ordered, ["4|5|s", "2|10|q", "3|20|r", "1|30|p"]);
}

#[test]
fn a_recursive_view_and_a_views_options_are_read_as_postgresql_reads_them() {
    // Each taken, answered or refused as PostgreSQL 18.6 did on 28818 (2026-11-20), R121.
    let path = weather::tmp("session-recursive-view.snail");
    let catalog = warren_snail::catalog::Catalog::parse(
        "CREATE TABLE a (id integer PRIMARY KEY, g integer);",
    )
    .unwrap();
    weather::write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for st in [
        "INSERT INTO a VALUES (1, 10), (2, 20), (3, 30)",
        "CREATE RECURSIVE VIEW v (n) AS SELECT 1 UNION ALL SELECT n + 1 FROM v WHERE n < 3",
        "CREATE RECURSIVE VIEW w (n) AS SELECT 1",
        "CREATE OR REPLACE RECURSIVE VIEW r2 (n, m) AS SELECT 1, 'a'::text UNION ALL \
         SELECT n + 1, m || 'b' FROM r2 WHERE n < 3",
        "CREATE VIEW sb WITH (security_barrier) AS SELECT id FROM a",
        "CREATE VIEW sf WITH (security_barrier = false) AS SELECT id FROM a",
        "CREATE VIEW sc WITH (security_barrier = true, check_option = local) AS SELECT id, g \
         FROM a WHERE id > 2",
        "CREATE VIEW si WITH (security_invoker) AS SELECT id FROM a",
        "CREATE VIEW sl WITH (security_barrier) AS SELECT id, g FROM a WHERE g > 15 WITH LOCAL \
         CHECK OPTION",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    let answers = [
        ("SELECT * FROM v", vec!["1", "2", "3"]),
        (
            "SELECT pg_get_viewdef('v'::regclass) AS d",
            vec![
                " WITH RECURSIVE v(n) AS (\n         SELECT 1 AS \"?column?\"\n        UNION ALL\n         \
                 SELECT (v_1.n + 1)\n           FROM v v_1\n          WHERE (v_1.n < 3)\n        )\n \
                 SELECT n\n   FROM v;",
            ],
        ),
        ("SELECT * FROM w", vec!["1"]),
        ("SELECT * FROM r2", vec!["1|a", "2|ab", "3|abb"]),
        (
            "SELECT relname::text AS r, reloptions::text AS o FROM pg_class WHERE relname IN \
             ('v', 'sb', 'sf', 'sc', 'si', 'sl') ORDER BY 1",
            vec![
                "sb|{security_barrier=true}",
                "sc|{security_barrier=true,check_option=local}",
                "sf|{security_barrier=false}",
                "si|{security_invoker=true}",
                "sl|{security_barrier=true,check_option=local}",
                "v|",
            ],
        ),
        ("SELECT count(*) AS n FROM sb", vec!["3"]),
        ("SELECT pg_get_viewdef('sb'::regclass) AS d", vec![" SELECT id\n   FROM a;"]),
    ];
    for (q, rows) in &answers {
        assert_eq!(printed(&mut w, q), *rows, "{q}");
    }
    // A CHECK OPTION given by WITH ( … ) or by its clause holds as the clause's does, in 18.6's
    // words, its DETAIL after its first line (O81).
    for (st, view, row) in [
        ("INSERT INTO sl VALUES (4, 5)", "sl", "(4, 5)"),
        ("INSERT INTO sc VALUES (0, 1)", "sc", "(0, 1)"),
    ] {
        let e = w.execute(st).err().unwrap_or_else(|| panic!("{st} was taken"));
        let words = format!(
            "new row violates check option for view \"{view}\"\nDETAIL:  Failing row contains {row}."
        );
        assert_eq!((e.sqlstate(), e.to_string()), (Some("44000"), words), "{st}");
    }
    for (st, code, words) in [
        ("CREATE RECURSIVE VIEW x AS SELECT 1 AS n", "42601", "syntax error at or near \"AS\""),
        (
            "CREATE RECURSIVE VIEW c (n) AS SELECT 1 UNION ALL SELECT n + 1 FROM c WHERE n < 3 \
             WITH CHECK OPTION",
            "0A000",
            "WITH CHECK OPTION not supported on recursive views",
        ),
        ("CREATE VIEW sn WITH (nope) AS SELECT id FROM a", "22023", "unrecognized parameter \"nope\""),
        (
            "CREATE VIEW sm WITH (security_barrier = maybe) AS SELECT id FROM a",
            "22023",
            "invalid value for boolean option \"security_barrier\": maybe",
        ),
    ] {
        let e = w.execute(st).err().unwrap_or_else(|| panic!("{st} was taken"));
        assert_eq!((e.sqlstate(), e.to_string().as_str()), (Some(code), words), "{st}");
    }
    // The file read again from its DDL holds the same.
    drop(w);
    let mut w = Snail::open_writing(&path).unwrap();
    for (q, rows) in &answers {
        assert_eq!(printed(&mut w, q), *rows, "{q}");
    }
}

#[test]
fn a_subquery_in_an_aggregates_order_by_is_read_on_each_row_it_folds() {
    // Each answered as PostgreSQL 18.6 did on 28818 (2026-11-19), R168.
    let path = weather::tmp("session-ordered-subquery.snail");
    let catalog = warren_snail::catalog::Catalog::parse(
        "CREATE TABLE t (id integer PRIMARY KEY, n integer); \
         CREATE TABLE u (id integer PRIMARY KEY, m integer);",
    )
    .unwrap();
    weather::write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("INSERT INTO t VALUES (1, 10), (2, 20)").unwrap();
    w.execute("INSERT INTO u VALUES (1, 9), (2, 3)").unwrap();
    for (q, rows) in [
        (
            "SELECT string_agg(id::text, ',' ORDER BY (SELECT m FROM u WHERE u.id = t.id)) FROM t",
            vec!["2,1"],
        ),
        ("SELECT string_agg(id::text, ',' ORDER BY (SELECT 1)) FROM t", vec!["1,2"]),
        (
            "SELECT array_agg(id ORDER BY (SELECT m FROM u WHERE u.id = t.id))::text FROM t",
            vec!["{2,1}"],
        ),
    ] {
        assert_eq!(printed(&mut w, q), rows, "{q}");
    }
}

#[test]
fn a_view_of_the_files_reading_a_catalog_table_is_answered() {
    // Each answered as PostgreSQL 18.6 did on 28818 (2026-11-19), R169.
    let path = weather::tmp("session-view-of-catalog.snail");
    let catalog = warren_snail::catalog::Catalog::parse(
        "CREATE TABLE r7 (id integer PRIMARY KEY, c integer);",
    )
    .unwrap();
    weather::write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    for st in [
        "CREATE VIEW public.rv AS SELECT count(*) AS n FROM pg_class WHERE relname = 'r7'",
        "CREATE VIEW public.rv2 AS SELECT n FROM (SELECT count(*) AS n FROM pg_class \
         WHERE relname = 'r7') d",
        "CREATE VIEW public.rv3 AS SELECT n FROM public.rv",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    for q in ["SELECT n FROM public.rv", "SELECT n FROM public.rv2", "SELECT n FROM rv3"] {
        assert_eq!(printed(&mut w, q), ["1"], "{q}");
    }
}

#[test]
fn a_write_drawing_a_sequence_under_an_empty_path_finds_its_table_by_its_schema() {
    // Each answered or refused as PostgreSQL 18.6 did on 28818 (2026-11-18).
    // A snail is one schema: one of each, opened together.
    let paths = weather::written_apart(
        "session-empty-path-draw",
        &[
            "CREATE SEQUENCE sq;
             CREATE TABLE t (id integer PRIMARY KEY, n bigint DEFAULT nextval('sq'));",
            "CREATE SCHEMA s;
             CREATE SEQUENCE s.q2;
             CREATE TABLE s.u (id integer PRIMARY KEY, n bigint DEFAULT nextval('s.q2'));",
        ],
    );
    let refs: Vec<&std::path::Path> = paths.iter().map(|p| p.as_path()).collect();
    let mut w = Snails::open_writing(&refs).unwrap();
    w.execute("SET search_path = ''").unwrap();
    for st in [
        "INSERT INTO public.t (id) VALUES (3)",
        "INSERT INTO public.t (id, n) SELECT 5, pg_catalog.nextval('public.sq')",
        "INSERT INTO s.u (id) VALUES (1)",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    assert!(refused(&mut w, "INSERT INTO public.t (id, n) VALUES (4, public.nextval('public.sq'))")
        .starts_with("function public.nextval(unknown) does not exist"));
    for (q, rows) in [
        ("INSERT INTO public.t (id) VALUES (6) RETURNING id, n", vec!["6|3"]),
        (
            "UPDATE public.t SET n = pg_catalog.nextval('public.sq') WHERE id = 3 RETURNING n",
            vec!["4"],
        ),
        ("SELECT id, n FROM public.t ORDER BY id", vec!["3|4", "5|2", "6|3"]),
        ("SELECT id, n FROM s.u ORDER BY id", vec!["1|1"]),
    ] {
        assert_eq!(printed(&mut w, q), rows, "{q}");
    }
}

#[test]
fn current_schema_and_current_schemas_answer_from_the_sessions_search_path() {
    // Each answered as PostgreSQL 18.6 answered it on 28818 (2026-11-17); pg_temp first, where it
    // makes the session's own schema, refused by name.
    // A snail is one schema: one of each, opened together.
    let paths = weather::written_apart(
        "session-current-schema",
        &[
            "CREATE TABLE a (id integer PRIMARY KEY);",
            "CREATE SCHEMA s;",
        ],
    );
    let refs: Vec<&std::path::Path> = paths.iter().map(|p| p.as_path()).collect();
    let mut w = Snails::open_writing(&refs).unwrap();
    let all = "SELECT current_schema(), current_schemas(true), current_schemas(false)";
    assert_eq!(printed(&mut w, all), ["public|{pg_catalog,public}|{public}"]);
    assert_eq!(
        shown(&mut w, "SELECT current_schema"),
        ("current_schema".into(), "public".into())
    );
    let d = w.execute("SELECT current_schemas(true)").unwrap();
    assert_eq!(d.answer.unwrap().schema().field(0).name(), "current_schemas");
    assert_eq!(
        printed(&mut w, "SELECT pg_typeof(current_schema()), pg_typeof(current_schemas(true))"),
        ["name|name[]"]
    );
    assert_eq!(printed(&mut w, "SELECT current_schemas(NULL) IS NULL"), ["t"]);
    for (path, rows) in [
        ("s", "s|{pg_catalog,s}|{s}"),
        ("s, public", "s|{pg_catalog,s,public}|{s,public}"),
        ("''", "|{pg_catalog}|{}"),
        ("nosuch, s", "s|{pg_catalog,s}|{s}"),
        ("pg_catalog, s", "pg_catalog|{pg_catalog,s}|{pg_catalog,s}"),
        ("s, pg_catalog, public", "s|{s,pg_catalog,public}|{s,pg_catalog,public}"),
        ("\"$user\", s", "s|{pg_catalog,s}|{s}"),
        ("s, s, public, S", "s|{pg_catalog,s,public}|{s,public}"),
        (
            "information_schema",
            "information_schema|{pg_catalog,information_schema}|{information_schema}",
        ),
    ] {
        w.execute(&format!("SET search_path = {path}")).unwrap();
        assert_eq!(printed(&mut w, all), [rows], "{path}");
    }
    w.execute("RESET search_path").unwrap();
    assert_eq!(
        printed(
            &mut w,
            "SELECT current_schemas(true)::text, array_length(current_schemas(false), 1), \
             (current_schemas(true))[1]"
        ),
        ["{pg_catalog,public}|1|pg_catalog"]
    );
    assert_eq!(
        printed(&mut w, "SELECT count(*) FROM pg_namespace WHERE nspname = current_schema()"),
        ["1"]
    );
    // The role functions stay refused, each by its name as the server's own: those 18.6's grammar
    // reads as words of its own, CURRENT_ROLE, USER and CURRENT_CATALOG, among them (each answered
    // by 18.6 on 28818, 2026-11-18).
    for (f, family) in [
        ("current_user", "roles and privileges"),
        ("session_user", "roles and privileges"),
        ("current_role", "roles and privileges"),
        ("CURRENT_ROLE", "roles and privileges"),
        ("user", "roles and privileges"),
        ("current_catalog", "sessions"),
    ] {
        let named = f.to_lowercase();
        assert_eq!(
            refused(&mut w, &format!("SELECT {f}")),
            format!(
                "{named} is the server's own ({family}): a snail answers only what its file holds"
            ),
            "{f}"
        );
    }
    // pg_temp first: the session's TEMP schema made to answer, as PostgreSQL makes it (28818,
    // 2026-11-22).
    w.execute("SET search_path = pg_temp, s").unwrap();
    assert_eq!(
        printed(
            &mut w,
            "SELECT current_schema() ~ '^pg_temp_[0-9]+$', \
             current_schemas(true)::text ~ '^\\{pg_catalog,pg_temp_[0-9]+,s\\}$', \
             current_schemas(false)::text ~ '^\\{pg_temp_[0-9]+,s\\}$'"
        ),
        ["t|t|t"]
    );
}

#[test]
fn a_name_written_by_its_schema_or_found_along_the_path_finds_its_key() {
    // Each answered or refused as PostgreSQL 18.6 did on 28818 (2026-11-17).
    // A snail is one schema: one of each, opened together.
    let paths = weather::written_apart(
        "session-r177",
        &[
            "CREATE TYPE mood2 AS ENUM ('a', 'b');
             CREATE TABLE ra (id integer PRIMARY KEY, g integer);
             CREATE TABLE rb (id integer PRIMARY KEY);
             CREATE TABLE rc (id integer PRIMARY KEY);",
            "CREATE SCHEMA r7;
             CREATE TYPE r7.mood AS ENUM ('sad', 'ok');",
        ],
    );
    let refs: Vec<&std::path::Path> = paths.iter().map(|p| p.as_path()).collect();
    let mut w = Snails::open_writing(&refs).unwrap();
    for st in [
        "INSERT INTO ra VALUES (1, 10), (2, 20)",
        "SET search_path = r7",
        "ALTER TYPE mood ADD VALUE 'meh'",
        "RESET search_path",
        "ALTER TYPE public.mood2 ADD VALUE 'c'",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    let labels = |t: &str| {
        format!(
            "SELECT string_agg(enumlabel::text, ',' ORDER BY enumsortorder) FROM pg_enum WHERE \
             enumtypid = '{t}'::regtype"
        )
    };
    assert_eq!(printed(&mut w, &labels("r7.mood")), ["sad,ok,meh"]);
    assert_eq!(printed(&mut w, &labels("mood2")), ["a,b,c"]);
    // A cast to an enum given a label reads its labels as they now stand (2026-11-18).
    assert_eq!(
        printed(
            &mut w,
            "SELECT 'c'::mood2::text, 'a'::mood2::text, enum_range(NULL::mood2)::text, \
             enum_range(NULL::r7.mood)::text"
        ),
        ["c|a|{a,b,c}|{sad,ok,meh}"]
    );
    w.execute("SET search_path = r7").unwrap();
    assert_eq!(printed(&mut w, "SELECT 'meh'::mood::text"), ["meh"]);
    w.execute("RESET search_path").unwrap();
    for st in [
        "BEGIN",
        "DECLARE c CURSOR FOR SELECT * FROM ra ORDER BY id FOR UPDATE",
        "FETCH c",
        "UPDATE public.ra SET g = 9 WHERE CURRENT OF c",
        "COMMIT",
    ] {
        w.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    assert_eq!(printed(&mut w, "SELECT * FROM ra ORDER BY id"), ["1|9", "2|20"]);
    for q in ["public.ra.id", "ra.id"] {
        assert_eq!(
            refused(
                &mut w,
                &format!("SELECT 1 FROM public.ra JOIN (public.rb JOIN public.rc ON {q} = rc.id) ON true")
            ),
            "invalid reference to FROM-clause entry for table \"ra\"\nDETAIL:  There is an entry for table \
             \"ra\", but it cannot be referenced from this part of the query.",
            "{q}"
        );
    }
}

#[test]
fn the_transactions_modes_are_settings_too() {
    let s = sample(500);
    let path = snail("session-modes", &s);
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("SET default_transaction_isolation = 'repeatable read'")
        .unwrap();
    assert_eq!(
        show(&mut w, "default_transaction_isolation"),
        "repeatable read"
    );
    w.execute("BEGIN").unwrap();
    assert_eq!(show(&mut w, "transaction_isolation"), "repeatable read");
    w.execute("SET transaction_read_only = on").unwrap();
    assert_eq!(show(&mut w, "transaction_read_only"), "on");
    w.execute("ROLLBACK").unwrap();
    w.execute("RESET ALL").unwrap();
    assert_eq!(
        show(&mut w, "default_transaction_isolation"),
        "read committed"
    );
}

#[test]
fn set_config_and_current_setting_read_and_write_the_sessions_settings() {
    let s = sample(500);
    let path = snail("session-set-config", &s);
    let mut w = Snail::open_writing(&path).unwrap();
    let one = |w: &mut Snail, q: &str| -> Option<String> {
        let d = w.execute(q).unwrap();
        cell(d.answer.unwrap().column(0).as_ref(), 0)
    };
    assert_eq!(
        one(&mut w, "SELECT set_config('work_mem', '32768', false)").as_deref(),
        Some("32MB")
    );
    assert_eq!(show(&mut w, "work_mem"), "32MB");
    assert_eq!(
        one(&mut w, "SELECT current_setting('work_mem')").as_deref(),
        Some("32MB")
    );
    assert_eq!(
        one(&mut w, "SELECT set_config('myapp.tenant', '7', false)").as_deref(),
        Some("7")
    );
    assert_eq!(
        one(&mut w, "SELECT current_setting('myapp.tenant')").as_deref(),
        Some("7")
    );
    assert_eq!(
        one(&mut w, "SELECT current_setting('myapp.none', true)"),
        None
    );
    assert_eq!(
        one(&mut w, "SELECT current_setting('TimeZone')").as_deref(),
        Some("UTC")
    );
    // LOCAL outside a transaction lasts the statement alone.
    assert_eq!(
        one(&mut w, "SELECT set_config('work_mem', '1MB', true)").as_deref(),
        Some("1MB")
    );
    assert_eq!(show(&mut w, "work_mem"), "32MB");
    assert!(w
        .execute("SELECT set_config('idle_session_timeout', '5s', false)")
        .is_err());
}

/// The first column of an answer, its values as text.
fn column0(d: &warren_snail::read::Done) -> Vec<Option<String>> {
    let b = d.answer.as_ref().expect("an answer");
    (0..b.num_rows()).map(|r| cell(b.column(0).as_ref(), r)).collect()
}

#[test]
fn a_prepared_statement_runs_with_its_parameters_typed_as_postgresql_types_them() {
    let s = sample(500);
    let path = snail("session-prepared", &s);
    let mut w = Snail::open_writing(&path).unwrap();
    let (network, station) = stations_of(&s)[0];
    w.execute("PREPARE st (integer, integer) AS SELECT s.name FROM weather.stations s WHERE s.network_id = $1 AND s.station_no = $2")
        .unwrap();
    let d = w.execute(&format!("EXECUTE st({network}, {station})")).unwrap();
    assert_eq!(d.statement, "SELECT");
    assert_eq!(column0(&d), [Some(name(network, station))]);
    // An expression is worked out and cast to the parameter's type, as an assignment is.
    let d = w
        .execute(&format!("EXECUTE st({network} + 0, {station}.4)"))
        .unwrap();
    assert_eq!(column0(&d), [Some(name(network, station))]);
    // A parameter PREPARE leaves untyped takes its column's type.
    w.execute("PREPARE ins AS INSERT INTO weather.stations (network_id, station_no, name) VALUES ($1, $2, $3)")
        .unwrap();
    assert_eq!(w.execute("EXECUTE ins(9400, 1, 'Evora')").unwrap().rows, 1);
    w.execute("PREPARE up AS UPDATE weather.stations SET name = $1 WHERE network_id = $2 AND station_no = $3")
        .unwrap();
    assert_eq!(w.execute("EXECUTE up('Beja', 9400, 1)").unwrap().rows, 1);
    let d = w.execute("EXECUTE st(9400, 1)").unwrap();
    assert_eq!(column0(&d), [Some("Beja".into())]);
    w.execute("PREPARE echo AS SELECT $1").unwrap();
    let d = w.execute("EXECUTE echo('x''y')").unwrap();
    assert_eq!(column0(&d), [Some("x'y".into())]);
    // A prepared statement outlives a rollback.
    w.execute("BEGIN").unwrap();
    w.execute("PREPARE kept AS SELECT 1").unwrap();
    w.execute("ROLLBACK").unwrap();
    w.execute("EXECUTE kept").unwrap();
    for (st, said) in [
        ("PREPARE st AS SELECT 1", "prepared statement \"st\" already exists"),
        ("EXECUTE nope", "prepared statement \"nope\" does not exist"),
        (
            "EXECUTE st(1)",
            "wrong number of parameters for prepared statement \"st\"\nDETAIL:  Expected 2 parameters but got 1.",
        ),
        ("EXECUTE st('a', 1)", "invalid input syntax for type integer: \"a\""),
        ("DEALLOCATE nope", "prepared statement \"nope\" does not exist"),
    ] {
        assert_eq!(refused(&mut w, st), said, "{st}");
    }
    w.execute("DEALLOCATE PREPARE st").unwrap();
    assert!(w.execute(&format!("EXECUTE st({network}, {station})")).is_err());
    w.execute("DEALLOCATE ALL").unwrap();
    assert!(w.execute("EXECUTE ins(9400, 2, 'x')").is_err());
}

#[test]
fn a_cursor_reads_the_generation_its_declaration_read_and_moves_as_postgresqls_does() {
    let s = sample(500);
    let mut sorted = s.reading_id.clone();
    sorted.sort();
    let k = &sorted[..5];
    let ids = |v: &[usize]| -> Vec<Option<String>> { v.iter().map(|&i| Some(k[i - 1].to_string())).collect() };
    let path = snail("session-cursor", &s);
    let mut w = Snail::open_writing(&path).unwrap();
    let e = refused(&mut w, "DECLARE c CURSOR FOR SELECT 1");
    assert_eq!(e, "DECLARE CURSOR can only be used in transaction blocks");
    w.execute("BEGIN").unwrap();
    w.execute(&format!("DECLARE c SCROLL CURSOR FOR SELECT r.reading_id FROM weather.readings r WHERE r.reading_id <= {} ORDER BY r.reading_id", k[4]))
        .unwrap();
    // A reading written after the declaration is not the cursor's.
    Snail::open_writing(&path)
        .unwrap()
        .execute(&format!("DELETE FROM weather.readings WHERE reading_id = {}", k[2]))
        .unwrap();
    let mut fetch = |st: &str| column0(&w.execute(st).unwrap());
    assert_eq!(fetch("FETCH c"), ids(&[1]));
    assert_eq!(fetch("FETCH 2 FROM c"), ids(&[2, 3]));
    assert_eq!(fetch("FETCH PRIOR FROM c"), ids(&[2]));
    assert_eq!(fetch("FETCH LAST IN c"), ids(&[5]));
    assert_eq!(fetch("FETCH NEXT FROM c"), ids(&[]));
    assert_eq!(fetch("FETCH BACKWARD 2 FROM c"), ids(&[5, 4]));
    assert_eq!(fetch("FETCH ABSOLUTE -1 FROM c"), ids(&[5]));
    assert_eq!(fetch("FETCH ABSOLUTE 2 FROM c"), ids(&[2]));
    assert_eq!(fetch("FETCH RELATIVE 0 FROM c"), ids(&[2]));
    assert_eq!(fetch("FETCH RELATIVE 2 FROM c"), ids(&[4]));
    assert_eq!(fetch("FETCH FIRST FROM c"), ids(&[1]));
    assert_eq!(fetch("FETCH ALL FROM c"), ids(&[2, 3, 4, 5]));
    assert_eq!(fetch("FETCH BACKWARD ALL FROM c"), ids(&[5, 4, 3, 2, 1]));
    assert_eq!(fetch("FETCH FORWARD FROM c"), ids(&[1]));
    let d = w.execute("MOVE FORWARD 3 IN c").unwrap();
    assert_eq!((d.statement, d.rows, d.answer.is_none()), ("MOVE", 3, true));
    assert_eq!(column0(&w.execute("FETCH c").unwrap()), ids(&[5]));
    w.execute("CLOSE c").unwrap();
    assert_eq!(refused(&mut w, "FETCH c"), "cursor \"c\" does not exist");
    w.execute("ROLLBACK").unwrap();
    // NO SCROLL reads forward alone.
    w.execute("BEGIN").unwrap();
    w.execute("DECLARE f NO SCROLL CURSOR FOR SELECT r.reading_id FROM weather.readings r ORDER BY r.reading_id")
        .unwrap();
    w.execute("FETCH 2 FROM f").unwrap();
    assert_eq!(
        refused(&mut w, "FETCH PRIOR FROM f"),
        "cursor can only scan forward\nHINT:  Declare it with SCROLL option to enable backward scan."
    );
    w.execute("ROLLBACK").unwrap();
    // WITH HOLD outlives the commit; a rollback closes those the transaction declared.
    w.execute("BEGIN").unwrap();
    w.execute("DECLARE h CURSOR WITH HOLD FOR SELECT r.reading_id FROM weather.readings r ORDER BY r.reading_id")
        .unwrap();
    w.execute("DECLARE g CURSOR FOR SELECT 1").unwrap();
    w.execute("COMMIT").unwrap();
    assert_eq!(column0(&w.execute("FETCH 1 FROM h").unwrap()), ids(&[1]));
    assert!(w.execute("FETCH g").is_err());
    w.execute("BEGIN").unwrap();
    w.execute("SAVEPOINT a").unwrap();
    w.execute("DECLARE k CURSOR FOR SELECT 1").unwrap();
    w.execute("ROLLBACK TO a").unwrap();
    assert!(w.execute("FETCH k").is_err());
    w.execute("ROLLBACK").unwrap();
    assert_eq!(column0(&w.execute("FETCH 1 FROM h").unwrap()), ids(&[2]));
    w.execute("CLOSE ALL").unwrap();
}

#[test]
fn where_current_of_writes_the_row_the_cursor_stands_on() {
    let s = sample(500);
    let mut sorted = s.reading_id.clone();
    sorted.sort();
    let (a, b) = (sorted[6], sorted[7]);
    let declare = format!("DECLARE c CURSOR FOR SELECT r.feed FROM weather.readings r WHERE r.reading_id >= {a} AND r.reading_id <= {b} ORDER BY r.reading_id FOR UPDATE");
    let path = snail("session-current-of", &s);
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("BEGIN").unwrap();
    w.execute("DECLARE c CURSOR FOR SELECT r.feed FROM weather.readings r WHERE r.reading_id IN (SELECT 7 UNION SELECT 8) FOR UPDATE")
        .ok();
    w.execute("ROLLBACK").unwrap();
    w.execute("BEGIN").unwrap();
    w.execute(&declare).unwrap();
    assert_eq!(
        refused(&mut w, "UPDATE weather.readings SET feed = 'x' WHERE CURRENT OF c"),
        "cursor \"c\" is not positioned on a row"
    );
    w.execute("ROLLBACK").unwrap();
    w.execute("BEGIN").unwrap();
    w.execute(&declare).unwrap();
    w.execute("FETCH c").unwrap();
    let d = w
        .execute("UPDATE weather.readings SET feed = 'AWS Spare' WHERE CURRENT OF c")
        .unwrap();
    assert_eq!(d.rows, 1);
    w.execute("FETCH c").unwrap();
    assert_eq!(
        w.execute("DELETE FROM weather.readings WHERE CURRENT OF c")
            .unwrap()
            .rows,
        1
    );
    w.execute("COMMIT").unwrap();
    let mut r = fresh(&path);
    assert_eq!(feed_of(&mut r, a), "AWS Spare");
    assert_eq!(
        one(&r
            .ask(&format!("SELECT count(*) FROM weather.readings r WHERE r.reading_id = {b}"), None)
            .unwrap()
            .0),
        0
    );
}

#[test]
fn copy_writes_rows_out_and_reads_them_back_in_text_and_csv() {
    let path = tmp("session-copy.snail");
    let catalog = warren_snail::catalog::Catalog::parse(
        "CREATE SCHEMA s; CREATE TABLE s.t (k integer NOT NULL, v text, b boolean, c character(3), PRIMARY KEY (k));",
    )
    .unwrap();
    write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute(
        "INSERT INTO s.t (k, v, b, c) VALUES (1, 'plain', true, 'ab'), (2, 'tab\there\nline\\back', false, NULL), \
         (3, 'a,b \"q\"', NULL, 'xyz'), (4, '', true, ''), (5, NULL, false, 'z')",
    )
    .unwrap();
    let out = |w: &mut Snail, st: &str| String::from_utf8(w.execute(st).unwrap().copied.unwrap()).unwrap();
    assert_eq!(
        out(&mut w, "COPY s.t TO STDOUT"),
        "1\tplain\tt\tab \n2\ttab\\there\\nline\\\\back\tf\t\\N\n3\ta,b \"q\"\t\\N\txyz\n4\t\tt\t   \n5\t\\N\tf\tz  \n"
    );
    assert_eq!(
        out(&mut w, "COPY s.t (k, v) TO STDOUT WITH (FORMAT csv, HEADER)"),
        "k,v\n1,plain\n2,\"tab\there\nline\\back\"\n3,\"a,b \"\"q\"\"\"\n4,\"\"\n5,\n"
    );
    assert_eq!(
        out(&mut w, "COPY (SELECT t.k, t.k * 2 AS twice FROM s.t t WHERE t.k < 3 ORDER BY t.k) TO STDOUT WITH CSV FORCE QUOTE *"),
        "\"1\",\"2\"\n\"2\",\"4\"\n"
    );
    assert_eq!(
        out(&mut w, "COPY s.t (k, v) TO STDOUT (DELIMITER '|', NULL 'NULL', FORMAT csv, FORCE_QUOTE (v))"),
        "1|\"plain\"\n2|\"tab\there\nline\\back\"\n3|\"a,b \"\"q\"\"\"\n4|\"\"\n5|NULL\n"
    );
    // Out and back in, each format: the same rows.
    for options in ["", " WITH (FORMAT csv)", " (FORMAT csv, HEADER true, DELIMITER ';')", " (HEADER)"] {
        let text = out(&mut w, &format!("COPY s.t TO STDOUT{options}"));
        w.execute("DELETE FROM s.t").unwrap();
        let d = w
            .execute_copy(&format!("COPY s.t FROM STDIN{options}"), text.as_bytes())
            .unwrap();
        assert_eq!((d.statement, d.rows), ("COPY", 5), "{options}");
        assert_eq!(out(&mut w, &format!("COPY s.t TO STDOUT{options}")), text, "{options}");
    }
    // To a file and back.
    let file = tmp("session-copy.txt");
    w.execute(&format!("COPY s.t TO '{}'", file.display())).unwrap();
    w.execute("DELETE FROM s.t WHERE k > 1").unwrap();
    w.execute("DELETE FROM s.t WHERE k = 1").unwrap();
    assert_eq!(w.execute(&format!("COPY s.t FROM '{}'", file.display())).unwrap().rows, 5);
    // A row of the wrong width, and COPY FROM STDIN with no rows handed, refused.
    for (st, rows, said) in [
        ("COPY s.t FROM STDIN", "6\tx\n", "missing data for column \"b\""),
        ("COPY s.t (k) FROM STDIN", "6\tx\n", "extra data after last expected column (line 1)"),
        ("COPY s.t TO STDOUT (FORMAT binary, HEADER)", "", "cannot specify HEADER in BINARY mode"),
        ("COPY s.t TO STDOUT (QUOTE '\"')", "", "COPY QUOTE requires CSV mode"),
    ] {
        let e = w.execute_copy(st, rows.as_bytes()).unwrap_err().to_string();
        assert!(e.starts_with(said), "{st}: {e}");
    }
    assert!(w.execute("COPY s.t FROM STDIN").is_err());
    fresh(&path).census().unwrap();
}

#[test]
fn explain_prints_the_snails_round() {
    let s = sample(2_000);
    let path = snail("session-explain", &s);
    let mut w = Snail::open_writing(&path).unwrap();
    let (network, station) = busiest(&s);
    let q = format!(
        "SELECT r.reading_id FROM weather.readings r WHERE r.network_id = {network} AND r.station_no = {station}"
    );
    let lines = |w: &mut Snail, st: &str| -> Vec<String> {
        let d = w.execute(st).unwrap();
        assert_eq!(d.answer.as_ref().unwrap().schema().field(0).name(), "QUERY PLAN");
        column0(&d).into_iter().map(Option::unwrap).collect()
    };
    let priced = lines(&mut w, &format!("EXPLAIN {q}"));
    assert!(priced[0].starts_with("Snail round along r_station:"), "{priced:?}");
    let p = fresh(&path).price(&q, None).unwrap();
    assert!(priced[1].contains(&format!("{} of columns predicted", p.column_pages)));
    let ran = lines(&mut w, &format!("EXPLAIN (ANALYZE, VERBOSE) {q}"));
    let (_, round) = fresh(&path).ask(&q, None).unwrap();
    assert_eq!(
        ran[0],
        format!("Snail round along r_station: {} rows", round.rows)
    );
    assert!(ran.iter().any(|l| l.starts_with("  Order r_station:")), "{ran:?}");
    assert!(ran.last().unwrap().starts_with("Execution Time: "));
    let json = lines(&mut w, &format!("EXPLAIN (FORMAT JSON) {q}"));
    assert_eq!(json.len(), 1);
    assert!(json[0].starts_with("[\"Snail round along r_station:"));
    // A write without ANALYZE names its table and prices the rows it reads, every column of them,
    // and writes nothing; one of VALUES alone reads none; one reading another relation is refused
    // as a question on more than one table is. Under ANALYZE it runs.
    let generation = w.generation();
    let unrun = lines(&mut w, "EXPLAIN DELETE FROM weather.stations WHERE network_id = -1");
    assert_eq!(unrun[0], "Snail write: DELETE on weather.stations", "{unrun:?}");
    assert!(unrun[1].starts_with("Snail round along "), "{unrun:?}");
    let mut f = fresh(&path);
    let stored: Vec<String> = f
        .catalog
        .tables
        .iter()
        .find(|t| t.name == "weather.stations")
        .unwrap()
        .columns
        .iter()
        .filter(|c| !c.is_virtual())
        .map(|c| format!("\"{}\"", c.name))
        .collect();
    let every = format!(
        "SELECT {} FROM weather.stations WHERE network_id = -1",
        stored.join(", ")
    );
    let p = f.price(&every, None).unwrap();
    assert!(
        unrun[2].contains(&format!("{} of columns predicted", p.column_pages)),
        "{unrun:?}"
    );
    let unrun = lines(&mut w, "EXPLAIN INSERT INTO weather.stations (network_id) VALUES (-1)");
    assert_eq!(unrun, ["Snail write: INSERT on weather.stations"]);
    let refused = w
        .execute(
            "EXPLAIN DELETE FROM weather.stations s USING weather.readings r \
             WHERE r.network_id = s.network_id",
        )
        .unwrap_err()
        .to_string();
    assert!(refused.contains("the write reads another relation"), "{refused}");
    assert_eq!(w.generation(), generation);
    let wrote = lines(&mut w, "EXPLAIN ANALYZE DELETE FROM weather.stations WHERE network_id = -1");
    assert_eq!(wrote[0], "Snail write: DELETE 0 rows");
    assert!(w.execute("EXPLAIN (FORMAT XML) SELECT 1").is_err());
}

#[test]
fn begin_in_a_transaction_and_an_end_outside_one_warn_and_go_on() {
    let s = sample(200);
    let path = snail("session-warn", &s);
    let mut w = Snail::open_writing(&path).unwrap();
    for st in ["COMMIT", "ROLLBACK"] {
        let d = w.execute(st).unwrap();
        assert_eq!(
            (d.statement, d.notices),
            (st, vec!["WARNING:  there is no transaction in progress".to_string()])
        );
    }
    w.execute("BEGIN").unwrap();
    let d = w.execute("BEGIN").unwrap();
    assert_eq!(d.notices, ["WARNING:  there is already a transaction in progress"]);
    w.execute("BEGIN ISOLATION LEVEL REPEATABLE READ").unwrap();
    assert_eq!(show(&mut w, "transaction_isolation"), "repeatable read");
    w.execute("COMMIT").unwrap();
}

#[test]
fn default_text_search_config_is_the_files_and_set_config_in_a_write_stands_for_the_session() {
    let s = sample(200);
    let path = snail("session-tsearch", &s);
    let mut w = Snail::open_writing(&path).unwrap();
    assert_eq!(show(&mut w, "default_text_search_config"), "pg_catalog.simple");
    w.execute("SET default_text_search_config = 'pg_catalog.simple'").unwrap();
    w.execute("SET default_text_search_config = 'english'").unwrap();
    assert_eq!(show(&mut w, "default_text_search_config"), "pg_catalog.english");
    w.execute("RESET default_text_search_config").unwrap();
    assert_eq!(show(&mut w, "default_text_search_config"), "pg_catalog.simple");
    let (network, station) = stations_of(&s)[0];
    w.execute(&format!(
        "UPDATE weather.stations SET name = set_config('myapp.last', 'renamed', false) \
         WHERE network_id = {network} AND station_no = {station}"
    ))
    .unwrap();
    assert_eq!(show(&mut w, "myapp.last"), "renamed");
    w.execute("BEGIN").unwrap();
    w.execute(&format!(
        "UPDATE weather.stations SET name = set_config('work_mem', '8MB', true) \
         WHERE network_id = {network} AND station_no = {station}"
    ))
    .unwrap();
    assert_eq!(show(&mut w, "work_mem"), "8MB");
    w.execute("COMMIT").unwrap();
    assert_eq!(show(&mut w, "work_mem"), "4MB");
}

#[test]
fn copy_writes_and_reads_the_binary_format_as_postgresql_does() {
    let path = tmp("session-copy-binary.snail");
    let catalog = warren_snail::catalog::Catalog::parse(
        "CREATE SCHEMA s; CREATE TABLE s.b (k integer NOT NULL, v text, n numeric(10,2), d date, at timestamptz, \
         u uuid, f double precision, ok boolean, PRIMARY KEY (k));",
    )
    .unwrap();
    write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute(
        "INSERT INTO s.b (k, v, n, d, at, u, f, ok) VALUES \
         (1, 'one', 1.5, '2000-01-02', '2000-01-01 00:00:01+00', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', -2.25, true), \
         (2, NULL, -12345678.9, NULL, NULL, NULL, NULL, false)",
    )
    .unwrap();
    let out = w
        .execute("COPY s.b TO STDOUT (FORMAT binary)")
        .unwrap()
        .copied
        .unwrap();
    // The header, then row 1: eight fields, k = 1, v = "one", n = 1.50 as base-10000 digits, the
    // date and the instant one day and one second past 2000.
    let mut want = b"PGCOPY\n\xff\r\n\0\0\0\0\0\0\0\0\0".to_vec();
    want.extend([0, 8, 0, 0, 0, 4, 0, 0, 0, 1, 0, 0, 0, 3, b'o', b'n', b'e']);
    want.extend([0, 0, 0, 12, 0, 2, 0, 0, 0, 0, 0, 2, 0, 1, 0x13, 0x88]);
    want.extend([0, 0, 0, 4, 0, 0, 0, 1, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0x0f, 0x42, 0x40]);
    assert_eq!(&out[..want.len()], &want[..]);
    assert_eq!(&out[out.len() - 2..], &[0xff, 0xff]);
    w.execute("DELETE FROM s.b").unwrap();
    assert_eq!(
        w.execute_copy("COPY s.b FROM STDIN (FORMAT binary)", &out)
            .unwrap()
            .rows,
        2
    );
    assert_eq!(
        w.execute("COPY s.b TO STDOUT (FORMAT binary)")
            .unwrap()
            .copied
            .unwrap(),
        out
    );
    assert!(w
        .execute_copy("COPY s.b FROM STDIN (FORMAT binary)", b"not a copy")
        .unwrap_err()
        .to_string()
        .contains("COPY file signature not recognized"));
}

#[test]
fn a_cursor_the_round_can_stop_early_on_reads_only_the_blocks_its_fetches_take() {
    let s = sample(20_000);
    let path = snail("session-cursor-lazy", &s);
    let q = "SELECT r.reading_id, r.feed FROM weather.readings r";
    let (whole, round) = fresh(&path).ask(q, None).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("BEGIN").unwrap();
    w.execute(&format!("DECLARE c CURSOR FOR {q}")).unwrap();
    // A reading deleted after the declaration is still the cursor's.
    let first = cell(whole.column(0).as_ref(), 0).unwrap();
    Snail::open_writing(&path)
        .unwrap()
        .execute(&format!("DELETE FROM weather.readings WHERE reading_id = {first}"))
        .unwrap();
    let one = w.execute("FETCH 1 FROM c").unwrap();
    assert!(one.pages_read > 0, "{one:?}");
    assert!(
        one.pages_read < round.column_pages_read,
        "one row read {} pages where the whole read {}",
        one.pages_read,
        round.column_pages_read
    );
    let rest = w.execute("FETCH ALL FROM c").unwrap();
    assert_eq!(rest.rows, whole.num_rows() as u64 - 1);
    let mut got = column0(&one);
    got.extend(column0(&rest));
    let want: Vec<Option<String>> = (0..whole.num_rows()).map(|r| cell(whole.column(0).as_ref(), r)).collect();
    assert_eq!(got, want);
    let back = w.execute("FETCH BACKWARD 2 FROM c").unwrap();
    assert_eq!(back.pages_read, 0);
    w.execute("COMMIT").unwrap();
    // In a transaction that wrote, the cursor reads its rows, whole.
    w.execute("BEGIN").unwrap();
    w.execute("INSERT INTO weather.stations (network_id, station_no, name) VALUES (9700, 1, 'Tavira')")
        .unwrap();
    w.execute("DECLARE d CURSOR FOR SELECT s.name FROM weather.stations s WHERE s.network_id = 9700")
        .unwrap();
    assert_eq!(column0(&w.execute("FETCH d").unwrap()), [Some("Tavira".to_string())]);
    w.execute("ROLLBACK").unwrap();
}

#[test]
fn copy_from_keeps_the_rows_its_where_admits_and_skips_those_on_error_ignore_finds_unread() {
    let path = tmp("session-copy-options.snail");
    let catalog = warren_snail::catalog::Catalog::parse(
        "CREATE SCHEMA s; CREATE TABLE s.o (k integer NOT NULL, g integer, PRIMARY KEY (k));",
    )
    .unwrap();
    write(&path, &catalog, &[]).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    let d = w
        .execute_copy("COPY s.o FROM STDIN WHERE g > 10", b"1\t5\n2\t20\n3\t30\n")
        .unwrap();
    assert_eq!(d.rows, 2);
    let d = w
        .execute_copy(
            "COPY s.o FROM STDIN (ON_ERROR ignore, LOG_VERBOSITY verbose)",
            b"4\tx\n5\t50\n",
        )
        .unwrap();
    assert_eq!(d.rows, 1);
    assert_eq!(
        d.notices,
        [
            "NOTICE:  skipping row due to data type incompatibility at line 1 for column \"g\": \"x\"",
            "NOTICE:  1 row was skipped due to data type incompatibility",
        ]
    );
    let e = w
        .execute_copy("COPY s.o FROM STDIN (ON_ERROR ignore, REJECT_LIMIT 1)", b"6\ty\n7\tz\n")
        .unwrap_err()
        .to_string();
    assert_eq!(e, "skipped more than REJECT_LIMIT (1) rows due to data type incompatibility");
    assert!(w.execute_copy("COPY s.o FROM STDIN", b"8\tq\n").is_err());
    let out = w.execute("COPY s.o TO STDOUT").unwrap().copied.unwrap();
    assert_eq!(out, b"2\t20\n3\t30\n5\t50\n");
}
