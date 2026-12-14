//! PostgreSQL's own views of pg_catalog and information_schema read over a snail's catalog: each
//! the definition of the file's release, a column only a server could fill refused where a
//! statement asks it, and a view whose rows only a server holds refused whole.

mod weather;

use arrow::array::{Array, StringArray};
use warren_snail::catalog::Catalog;
use warren_snail::read::{Snail, Snails};
use weather::{tmp, Session};

/// The DDL, a snail being one schema: `public`'s objects in one snail, `s`'s in another, and the
/// foreign key of `s.u` on `t` made in their session, which a round holding both makes.
const DDL: [&str; 2] = [
    "CREATE TABLE t (id bigint PRIMARY KEY, n text NOT NULL DEFAULT 'x', \
     v varchar(10), c numeric(8,2) CHECK (c > 0)); \
     CREATE TABLE w (id serial PRIMARY KEY, n text); \
     CREATE VIEW tv AS SELECT id, n FROM t;",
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

/// An answer's rows, the question casting every column to text.
fn rows(s: &mut impl Session, q: &str) -> Vec<Vec<Option<String>>> {
    let (b, _) = s.asked(q).unwrap_or_else(|e| panic!("{q}: {}", e.0));
    let cols: Vec<&StringArray> = b
        .columns()
        .iter()
        .map(|a| {
            a.as_any()
                .downcast_ref::<StringArray>()
                .expect("a text column")
        })
        .collect();
    (0..b.num_rows())
        .map(|r| {
            cols.iter()
                .map(|c| c.is_valid(r).then(|| c.value(r).to_string()))
                .collect()
        })
        .collect()
}

fn s(v: &[&str]) -> Vec<Option<String>> {
    v.iter().map(|x| Some(x.to_string())).collect()
}

fn refused(s: &mut impl Session, q: &str) -> String {
    match s.asked(q) {
        Ok(_) => panic!("{q}: answered"),
        Err(e) => e.0,
    }
}

/// Whether the key across the snails, which only a session of a build that writes makes, gives
/// its tables their triggers.
const KEYED: &str = match cfg!(feature = "standalone") {
    true => "true",
    false => "false",
};

#[test]
fn pg_tables_lists_the_files_tables_as_postgresql_does() {
    let mut snail = written("sv-tables", 18);
    assert_eq!(
        rows(
            &mut snail,
            "SELECT schemaname::text, tablename::text, hasindexes::text, hastriggers::text \
             FROM pg_tables WHERE schemaname IN ('public', 's') ORDER BY tablename"
        ),
        [
            s(&["public", "t", "true", KEYED]),
            s(&["s", "u", "true", KEYED]),
            s(&["public", "w", "true", "false"]),
        ]
    );
    // An owner is a server's role.
    let e = refused(&mut snail, "SELECT tableowner FROM pg_tables");
    assert!(e.contains("pg_get_userbyid"), "{e}");
}

#[test]
fn information_schema_reads_the_files_tables_constraints_and_schemas() {
    let mut snail = written("sv-information", 18);
    assert_eq!(
        rows(
            &mut snail,
            "SELECT table_name::text, table_type::text, is_insertable_into::text \
             FROM information_schema.tables WHERE table_schema IN ('public', 's') ORDER BY 1"
        ),
        [
            s(&["t", "BASE TABLE", "YES"]),
            s(&["tv", "VIEW", "YES"]),
            s(&["u", "BASE TABLE", "YES"]),
            s(&["w", "BASE TABLE", "YES"]),
        ]
    );
    assert_eq!(
        rows(
            &mut snail,
            "SELECT constraint_name::text, constraint_type::text \
             FROM information_schema.table_constraints WHERE table_name = 't' ORDER BY 1"
        ),
        [
            s(&["t_c_check", "CHECK"]),
            s(&["t_id_not_null", "CHECK"]),
            s(&["t_n_not_null", "CHECK"]),
            s(&["t_pkey", "PRIMARY KEY"]),
        ]
    );
    // public is owned by pg_database_owner from 15 on, and listed all the same.
    assert_eq!(
        rows(
            &mut snail,
            "SELECT schema_name::text FROM information_schema.schemata ORDER BY 1"
        ),
        [
            s(&["information_schema"]),
            s(&["pg_catalog"]),
            s(&["pg_toast"]),
            s(&["public"]),
            s(&["s"]),
        ]
    );
    assert_eq!(
        rows(
            &mut snail,
            "SELECT sequence_name::text, data_type::text, maximum_value::text \
             FROM information_schema.sequences"
        ),
        [s(&["w_id_seq", "integer", "2147483647"])]
    );
    // information_schema's own domains, through the functions it reads them by; the file's
    // encoding and collation as a database's.
    assert_eq!(
        rows(
            &mut snail,
            "SELECT domain_name::text, data_type::text, character_maximum_length::text, \
             numeric_precision::text, datetime_precision::text \
             FROM information_schema.domains ORDER BY 1"
        ),
        [
            vec![
                Some("cardinal_number".into()),
                Some("integer".into()),
                None,
                Some("32".into()),
                None
            ],
            vec![
                Some("character_data".into()),
                Some("character varying".into()),
                None,
                None,
                None
            ],
            vec![
                Some("sql_identifier".into()),
                Some("name".into()),
                None,
                None,
                None
            ],
            vec![
                Some("time_stamp".into()),
                Some("timestamp with time zone".into()),
                None,
                None,
                Some("2".into())
            ],
            vec![
                Some("yes_or_no".into()),
                Some("character varying".into()),
                Some("3".into()),
                None,
                None
            ],
        ]
    );
    assert_eq!(
        rows(
            &mut snail,
            "SELECT domain_name::text, character_octet_length::text \
             FROM information_schema.domains WHERE character_octet_length IS NOT NULL ORDER BY 1"
        ),
        [
            s(&["character_data", "1073741824"]),
            s(&["yes_or_no", "12"])
        ]
    );
    assert_eq!(
        rows(
            &mut snail,
            "SELECT character_set_name::text, character_repertoire::text, form_of_use::text \
             FROM information_schema.character_sets"
        ),
        [s(&["UTF8", "UCS", "UTF8"])]
    );
    // The database's name is a server's.
    let e = refused(
        &mut snail,
        "SELECT table_catalog FROM information_schema.tables",
    );
    assert!(e.contains("current_database"), "{e}");
}

#[test]
fn a_view_whose_rows_only_a_server_holds_is_refused_whole() {
    let mut snail = written("sv-servers", 18);
    for (q, holds) in [
        ("SELECT count(*) FROM pg_roles", "roles"),
        (
            "SELECT count(*) FROM information_schema.enabled_roles",
            "roles",
        ),
        (
            "SELECT count(*) FROM information_schema.table_privileges",
            "privileges",
        ),
        ("SELECT count(*) FROM pg_file_settings", "settings"),
        ("SELECT count(*) FROM pg_locks", "locks"),
        ("SELECT count(*) FROM pg_stat_activity", "statistics"),
    ] {
        let e = refused(&mut snail, q);
        assert!(e.contains(holds) && e.contains("server"), "{q}: {e}");
    }
    // A view the file's release does not define does not exist.
    let e = refused(
        &mut snail,
        "SELECT count(*) FROM pg_dsm_registry_allocations",
    );
    assert!(e.contains("does not exist"), "{e}");
}

#[test]
fn what_postgresqls_views_are_written_in_is_read() {
    let mut snail = written("sv-spellings", 18);
    assert_eq!(
        rows(
            &mut snail,
            "SELECT (1 = ANY (ARRAY[1, 2]))::text, (3 = ALL (ARRAY[3, 3]))::text, \
             (CASE 2 WHEN 1 THEN 'one' WHEN 2 THEN 'two' END)::text, \
             (CASE 'f' WHEN 'f'::\"char\" THEN 'full' END)::text, \
             (CASE 'ab' WHEN 'a'::\"char\" THEN 'x' ELSE 'y' END)::text, \
             ('a'::\"char\" = 'ab'::text)::text, ('a'::\"char\" = 'ab')::text"
        ),
        [s(&["true", "true", "two", "full", "y", "false", "true"])]
    );
    // A name and an OID, the name cut at a character so that both fit in 63 bytes.
    assert_eq!(
        rows(
            &mut snail,
            "SELECT nameconcatoid('abc', 16384)::text, \
             nameconcatoid(repeat('é', 40)::name, 1)::text"
        ),
        [s(&["abc_16384", &format!("{}_1", "é".repeat(30))])]
    );
    assert_eq!(
        rows(
            &mut snail,
            "SELECT c.conname::text, c.conkey[1]::text FROM pg_constraint c \
             WHERE c.conname = 'u_k_key'"
        ),
        [s(&["u_k_key", "3"])]
    );
    // A volatile operand is read once in PostgreSQL, and is not written into each WHEN.
    let e = refused(&mut snail, "SELECT CASE random() WHEN 1 THEN 1 END");
    assert!(e.contains("not read"), "{e}");
}

/// A row of text and NULLs, `-` a NULL.
fn n(v: &[&str]) -> Vec<Option<String>> {
    v.iter().map(|x| (*x != "-").then(|| x.to_string())).collect()
}

#[test]
fn pg_settings_holds_every_setting_a_server_s_own_values_refused() {
    let mut snail = written("sv-settings", 18);
    // Every setting 18.6 shows, in its order; seed is none of them.
    assert_eq!(
        rows(
            &mut snail,
            "SELECT count(*)::text, count(*) FILTER (WHERE context = 'user')::text, \
             count(DISTINCT category)::text FROM pg_settings"
        ),
        [s(&["399", "151", "46"])]
    );
    assert_eq!(
        rows(&mut snail, "SELECT count(*)::text FROM pg_settings WHERE name = 'seed'"),
        [s(&["0"])]
    );
    assert_eq!(
        rows(&mut snail, "SELECT name FROM pg_settings LIMIT 3 OFFSET 20"),
        [
            s(&["autovacuum_vacuum_insert_scale_factor"]),
            s(&["autovacuum_vacuum_insert_threshold"]),
            s(&["autovacuum_vacuum_max_threshold"]),
        ]
    );
    // What the release says of each, a server's own among them.
    assert_eq!(
        rows(
            &mut snail,
            "SELECT name, unit, category, short_desc, extra_desc, context, vartype, min_val, \
             max_val, enumvals::text, boot_val FROM pg_settings WHERE name IN ('shared_buffers', \
             'work_mem', 'search_path', 'transaction_isolation', 'config_file') ORDER BY name"
        ),
        [
            n(&["config_file", "-", "File Locations", "Sets the server's main configuration file.",
                "-", "postmaster", "string", "-", "-", "-", "-"]),
            n(&["search_path", "-", "Client Connection Defaults / Statement Behavior",
                "Sets the schema search order for names that are not schema-qualified.", "-",
                "user", "string", "-", "-", "-", "\"$user\", public"]),
            n(&["shared_buffers", "8kB", "Resource Usage / Memory",
                "Sets the number of shared memory buffers used by the server.", "-", "postmaster",
                "integer", "16", "1073741823", "-", "16384"]),
            n(&["transaction_isolation", "-", "Client Connection Defaults / Statement Behavior",
                "Sets the current transaction's isolation level.", "-", "user", "enum", "-", "-",
                "{serializable,\"repeatable read\",\"read committed\",\"read uncommitted\"}",
                "read committed"]),
            n(&["work_mem", "kB", "Resource Usage / Memory",
                "Sets the maximum memory to be used for query workspaces.",
                "This much memory can be used by each internal sort operation and hash table \
                 before switching to temporary disk files.", "user", "integer", "64",
                "2147483647", "-", "4096"]),
        ]
    );
    // A session's own at its value in its base unit, where it comes from and its value at the
    // session's start.
    let values = "SELECT name, setting, unit, source, reset_val, boot_val, sourcefile, \
         sourceline::text, pending_restart::text FROM pg_settings WHERE name IN ('work_mem', \
         'statement_timeout', 'random_page_cost', 'enable_seqscan', 'IntervalStyle', \
         'extra_float_digits', 'server_encoding', 'transaction_isolation', \
         'default_transaction_isolation', 'vacuum_cost_delay', 'session_replication_role', \
         'client_encoding', 'integer_datetimes', 'max_identifier_length', 'xmloption', \
         'timezone_abbreviations') \
         ORDER BY name";
    assert_eq!(
        rows(&mut snail, values),
        [
            n(&["IntervalStyle", "postgres", "-", "default", "postgres", "postgres", "-", "-", "false"]),
            n(&["client_encoding", "UTF8", "-", "default", "UTF8", "SQL_ASCII", "-", "-", "false"]),
            n(&["default_transaction_isolation", "read committed", "-", "default",
                "read committed", "read committed", "-", "-", "false"]),
            n(&["enable_seqscan", "on", "-", "default", "on", "on", "-", "-", "false"]),
            n(&["extra_float_digits", "1", "-", "default", "1", "1", "-", "-", "false"]),
            n(&["integer_datetimes", "on", "-", "default", "on", "on", "-", "-", "false"]),
            n(&["max_identifier_length", "63", "-", "default", "63", "63", "-", "-", "false"]),
            n(&["random_page_cost", "4", "-", "default", "4", "4", "-", "-", "false"]),
            n(&["server_encoding", "UTF8", "-", "default", "UTF8", "SQL_ASCII", "-", "-", "false"]),
            n(&["session_replication_role", "origin", "-", "default", "origin", "origin", "-", "-",
                "false"]),
            n(&["statement_timeout", "0", "ms", "default", "0", "0", "-", "-", "false"]),
            // No boot value: the server puts PostgreSQL's Default set in place as it starts.
            n(&["timezone_abbreviations", "Default", "-", "default", "Default", "-", "-", "-",
                "false"]),
            n(&["transaction_isolation", "read committed", "-", "override", "read committed",
                "read committed", "-", "-", "false"]),
            n(&["vacuum_cost_delay", "0", "ms", "default", "0", "0", "-", "-", "false"]),
            n(&["work_mem", "4096", "kB", "default", "4096", "4096", "-", "-", "false"]),
            n(&["xmloption", "content", "-", "default", "content", "content", "-", "-", "false"]),
        ]
    );
    // A server's own row stands, and each of its values is refused by its name where it is read.
    assert_eq!(
        rows(
            &mut snail,
            "SELECT name, boot_val FROM pg_settings WHERE name IN ('shared_buffers', 'search_path') \
             ORDER BY name"
        ),
        [s(&["search_path", "\"$user\", public"]), s(&["shared_buffers", "16384"])]
    );
    assert_eq!(
        refused(
            &mut snail,
            "SELECT setting FROM pg_settings WHERE name = 'shared_buffers'"
        ),
        "pg_settings.setting of shared_buffers is refused: shared_buffers is the server's own \
         setting, and a snail has no server"
    );
    assert_eq!(
        refused(&mut snail, "SELECT * FROM pg_settings"),
        "pg_settings.setting of allow_alter_system is refused: allow_alter_system is the \
         server's own setting, and a snail has no server"
    );
    assert_eq!(
        rows(
            &mut snail,
            "SELECT s.reset_val FROM pg_settings s WHERE s.name = 'search_path'"
        ),
        [s(&["\"$user\", public"])]
    );
    for q in [
        "SELECT (SELECT setting FROM pg_settings WHERE name = 'shared_buffers')",
        "SELECT count(s.setting)::text FROM pg_settings s",
        "SELECT name FROM pg_settings ORDER BY setting",
    ] {
        let e = refused(&mut snail, q);
        assert!(e.contains("is the server's own setting"), "{q}: {e}");
    }
    assert_eq!(
        rows(
            &mut snail,
            "SELECT (SELECT setting FROM pg_settings WHERE name = 'work_mem'), \
             (SELECT p.name FROM pg_settings p WHERE p.name = 'port')"
        ),
        [s(&["4096", "port"])]
    );
    for column in ["source", "sourcefile", "sourceline::text", "pending_restart::text"] {
        let e = refused(
            &mut snail,
            &format!("SELECT {column} FROM pg_settings WHERE name = 'port'"),
        );
        assert!(e.contains("of port is refused: port is the server's own setting"), "{e}");
    }
    // 19 RC1's settings for a file of 19.
    let mut nineteen = written("sv-settings-19", 19);
    assert_eq!(
        rows(&mut nineteen, "SELECT count(*)::text FROM pg_settings"),
        [s(&["419"])]
    );
}

#[cfg(feature = "standalone")]
#[test]
fn pg_settings_shows_what_the_session_set() {
    let mut snail = written("sv-settings-set", 18);
    for set in [
        "SET work_mem = '64MB'",
        "SET random_page_cost = 2.5",
        "SET vacuum_cost_delay = '1500us'",
        "SET default_transaction_isolation = 'repeatable read'",
        "SET statement_timeout = '5min'",
        "SET timezone_abbreviations = 'Default'",
        "BEGIN",
        "SET LOCAL enable_seqscan = off",
    ] {
        snail.execute(set).unwrap_or_else(|e| panic!("{set}: {e}"));
    }
    let set = "SELECT name, setting, unit, source, reset_val FROM pg_settings WHERE name IN \
         ('work_mem', 'statement_timeout', 'random_page_cost', 'enable_seqscan', \
         'vacuum_cost_delay', 'transaction_isolation', 'default_transaction_isolation') \
         ORDER BY name";
    assert_eq!(
        rows(&mut snail, set),
        [
            n(&["default_transaction_isolation", "repeatable read", "-", "session",
                "read committed"]),
            n(&["enable_seqscan", "off", "-", "session", "on"]),
            n(&["random_page_cost", "2.5", "-", "session", "4"]),
            n(&["statement_timeout", "300000", "ms", "session", "0"]),
            n(&["transaction_isolation", "repeatable read", "-", "override", "read committed"]),
            n(&["vacuum_cost_delay", "1.5", "ms", "session", "0"]),
            n(&["work_mem", "65536", "kB", "session", "4096"]),
        ]
    );
    for sql in ["COMMIT", "RESET work_mem"] {
        snail.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    assert_eq!(
        rows(
            &mut snail,
            "SELECT name, setting, source, reset_val FROM pg_settings \
             WHERE name IN ('work_mem', 'enable_seqscan') ORDER BY name"
        ),
        [
            s(&["enable_seqscan", "on", "default", "on"]),
            s(&["work_mem", "4096", "default", "4096"]),
        ]
    );
}

#[test]
fn pg_settings_through_a_subquery_refuses_only_the_values_its_question_reads() {
    let mut snail = written("sv-settings-sub", 18);
    for (q, want) in [
        ("SELECT name FROM (SELECT * FROM pg_settings) s WHERE name = 'work_mem'", vec![s(&["work_mem"])]),
        ("SELECT count(*)::text FROM (SELECT * FROM pg_settings) s", vec![s(&["399"])]),
        (
            "WITH s AS (SELECT * FROM pg_settings) SELECT name FROM s WHERE name = 'work_mem'",
            vec![s(&["work_mem"])],
        ),
        ("SELECT setting FROM (SELECT * FROM pg_settings) s WHERE name = 'work_mem'", vec![s(&["4096"])]),
        (
            "WITH s AS (SELECT name, setting FROM pg_settings) SELECT setting FROM s WHERE name = 'work_mem'",
            vec![s(&["4096"])],
        ),
        (
            "SELECT s.name, s.setting FROM (SELECT name, setting FROM pg_settings WHERE context = 'user') s \
             WHERE s.name = 'work_mem'",
            vec![s(&["work_mem", "4096"])],
        ),
        (
            "SELECT count(*)::text FROM (SELECT name, setting FROM pg_settings) s WHERE name LIKE 'enable%'",
            vec![s(&["24"])],
        ),
        (
            "WITH s AS MATERIALIZED (SELECT * FROM pg_settings) SELECT name FROM s WHERE name = 'work_mem'",
            vec![s(&["work_mem"])],
        ),
        (
            "SELECT name FROM (SELECT name, setting FROM pg_settings) s ORDER BY name LIMIT 2",
            vec![s(&["DateStyle"]), s(&["IntervalStyle"])],
        ),
        (
            "SELECT name, unit FROM (SELECT * FROM pg_settings WHERE name = 'work_mem') s",
            vec![s(&["work_mem", "kB"])],
        ),
        // A star beside a join USING or NATURAL: the merged columns once, first.
        (
            "SELECT * FROM (SELECT name FROM pg_settings) a JOIN (SELECT name, vartype FROM pg_settings) b \
             USING (name) WHERE name = 'work_mem'",
            vec![s(&["work_mem", "integer"])],
        ),
        (
            "SELECT * FROM (SELECT name FROM pg_settings WHERE name = 'work_mem') a NATURAL JOIN \
             (SELECT name, vartype FROM pg_settings) b",
            vec![s(&["work_mem", "integer"])],
        ),
        (
            "SELECT * FROM (SELECT name, vartype FROM pg_settings WHERE name = 'work_mem') a JOIN \
             (SELECT name, unit FROM pg_settings) b USING (name)",
            vec![s(&["work_mem", "integer", "kB"])],
        ),
        (
            "SELECT * FROM (SELECT name, vartype FROM pg_settings WHERE name = 'work_mem') a FULL JOIN \
             (SELECT name, unit FROM pg_settings WHERE name = 'work_mem') b USING (name)",
            vec![s(&["work_mem", "integer", "kB"])],
        ),
    ] {
        assert_eq!(rows(&mut snail, q), want, "{q}");
    }
    // pg_settings' own star beside them: its columns, the merged name first.
    let q = "SELECT * FROM pg_settings a JOIN (SELECT name FROM pg_settings) b USING (name) \
             WHERE name = 'work_mem'";
    let (b, _) = snail.asked(q).unwrap_or_else(|e| panic!("{q}: {}", e.0));
    let schema = b.schema();
    let names: Vec<&str> = schema.fields().iter().map(|f| f.name().as_str()).collect();
    assert_eq!(names.len(), 17, "{names:?}");
    assert_eq!(names[..3], ["name", "setting", "unit"], "{names:?}");
    assert_eq!(b.num_rows(), 1);
}

#[test]
fn a_star_beside_pg_settings_and_a_table_of_the_file_joined_using_or_natural_is_written_out() {
    use warren_snail::values::Values;
    use warren_snail::write::Rows;
    let path = tmp("sv-settings-file.snail");
    let catalog = Catalog::parse(
        "CREATE TABLE k (id bigint PRIMARY KEY, n text, v text); \
         CREATE VIEW kv AS SELECT id, n FROM k;",
    )
    .unwrap();
    let k = Rows {
        columns: vec![
            Values::Int(vec![Some(1), Some(2)]),
            Values::Text(vec![Some("work_mem".into()), Some("nothing".into())]),
            Values::Text(vec![Some("a".into()), Some("b".into())]),
        ],
    };
    warren_snail::write::write_released(&path, &catalog, &[("k".into(), k)], &[], weather::span(), 18)
        .unwrap();
    let mut snail = Snail::open(&path).unwrap();
    const SETTINGS: [&str; 17] = [
        "name", "setting", "unit", "category", "short_desc", "extra_desc", "context", "vartype",
        "source", "min_val", "max_val", "enumvals", "boot_val", "reset_val", "sourcefile",
        "sourceline", "pending_restart",
    ];
    let names = |first: &[&str], rest: &[&str]| -> Vec<String> {
        first.iter().chain(rest).map(|n| n.to_string()).collect()
    };
    // A table of the file, or its view, renamed by an alias: the merged name first, then each side's.
    for (q, want) in [
        (
            "SELECT * FROM pg_settings LEFT JOIN k AS x(i, name) USING (name) WHERE name = 'work_mem'",
            names(&SETTINGS, &["i", "v"]),
        ),
        (
            "SELECT * FROM k AS x(i, name) RIGHT JOIN pg_settings USING (name) WHERE name = 'work_mem'",
            names(&["name", "i", "v"], &SETTINGS[1..]),
        ),
        ("SELECT * FROM pg_settings NATURAL JOIN k AS x(i, name)", names(&SETTINGS, &["i", "v"])),
        ("SELECT * FROM kv AS y(i, name) JOIN pg_settings USING (name)", names(&["name", "i"], &SETTINGS[1..])),
    ] {
        let (b, _) = snail.ask(q, None).unwrap_or_else(|e| panic!("{q}: {}", e.0));
        let got: Vec<String> = b.schema().fields().iter().map(|f| f.name().clone()).collect();
        assert_eq!(got, want, "{q}");
        assert_eq!(b.num_rows(), 1, "{q}");
    }
    let row = |v: &[Option<&str>]| -> Vec<Option<String>> { v.iter().map(|x| x.map(String::from)).collect() };
    for (q, want) in [
        (
            "SELECT name, setting, i::text, v FROM (SELECT * FROM pg_settings LEFT JOIN k AS x(i, name) \
             USING (name) WHERE name IN ('work_mem', 'DateStyle')) q ORDER BY name",
            vec![row(&[Some("DateStyle"), Some("ISO, MDY"), None, None]), s(&["work_mem", "4096", "1", "a"])],
        ),
        (
            "SELECT name, i::text, v, setting FROM (SELECT * FROM k AS x(i, name) RIGHT JOIN pg_settings \
             USING (name) WHERE name IN ('work_mem', 'DateStyle')) q ORDER BY name",
            vec![row(&[Some("DateStyle"), None, None, Some("ISO, MDY")]), s(&["work_mem", "1", "a", "4096"])],
        ),
        (
            "SELECT name, unit, i::text, v FROM (SELECT * FROM pg_settings NATURAL JOIN k AS x(i, name) \
             WHERE name = 'work_mem') q",
            vec![s(&["work_mem", "kB", "1", "a"])],
        ),
        (
            "SELECT name, i::text, setting FROM (SELECT * FROM kv AS y(i, name) JOIN pg_settings USING (name) \
             WHERE name = 'work_mem') q",
            vec![s(&["work_mem", "1", "4096"])],
        ),
        (
            "SELECT name, i::text, v, setting FROM (SELECT * FROM k AS x(i, name) FULL JOIN pg_settings \
             USING (name) WHERE name IN ('work_mem', 'nothing', 'DateStyle')) q ORDER BY name",
            vec![
                row(&[Some("DateStyle"), None, None, Some("ISO, MDY")]),
                row(&[Some("nothing"), Some("2"), Some("b"), None]),
                s(&["work_mem", "1", "a", "4096"]),
            ],
        ),
    ] {
        assert_eq!(rows(&mut snail, q), want, "{q}");
    }
    // USING a column one side lacks: that side named, as PostgreSQL names it.
    for (q, side) in [
        ("SELECT * FROM k JOIN pg_settings USING (name)", "left"),
        ("SELECT * FROM pg_settings JOIN k USING (name)", "right"),
    ] {
        let e = snail.ask(q, None).err().unwrap_or_else(|| panic!("{q} answered"));
        assert_eq!(
            e.0,
            format!("column \"name\" specified in USING clause does not exist in {side} table"),
            "{q}"
        );
        assert_eq!(e.sqlstate(), Some("42703"), "{q}");
    }
}

#[test]
fn a_where_around_a_subquery_joining_pg_settings_is_read_inside_it() {
    use warren_snail::values::Values;
    use warren_snail::write::Rows;
    let path = tmp("sv-settings-joined.snail");
    let catalog = Catalog::parse("CREATE TABLE k (id bigint PRIMARY KEY, n text, v text);").unwrap();
    let k = Rows {
        columns: vec![
            Values::Int(vec![Some(1), Some(2)]),
            Values::Text(vec![Some("work_mem".into()), Some("nothing".into())]),
            Values::Text(vec![Some("a".into()), Some("b".into())]),
        ],
    };
    warren_snail::write::write_released(&path, &catalog, &[("k".into(), k)], &[], weather::span(), 18)
        .unwrap();
    let mut snail = Snail::open(&path).unwrap();
    for (q, want) in [
        (
            "SELECT name, setting FROM (SELECT p.name, p.setting FROM pg_settings p LEFT JOIN k ON k.n = p.name) q \
             WHERE name = 'work_mem'",
            vec![s(&["work_mem", "4096"])],
        ),
        (
            "SELECT name, setting FROM (SELECT p.name, p.setting FROM pg_settings p JOIN k ON k.n = p.name) q \
             WHERE name = 'work_mem'",
            vec![s(&["work_mem", "4096"])],
        ),
        (
            "SELECT name, setting FROM (SELECT p.name, p.setting FROM pg_settings p JOIN pg_settings r \
             ON r.name = p.name) q WHERE name = 'work_mem'",
            vec![s(&["work_mem", "4096"])],
        ),
        (
            "SELECT name, setting FROM (SELECT name, p.setting FROM pg_settings p LEFT JOIN pg_settings r \
             USING (name)) q WHERE name = 'work_mem'",
            vec![s(&["work_mem", "4096"])],
        ),
        (
            "SELECT name, v FROM (SELECT p.name, k.v FROM pg_settings p LEFT JOIN k ON k.n = p.name) q \
             WHERE name = 'work_mem'",
            vec![s(&["work_mem", "a"])],
        ),
        (
            "SELECT name, setting FROM (SELECT p.name, p.setting FROM pg_settings p LEFT JOIN k ON k.n = p.name) q \
             WHERE name = 'work_mem' OR name = 'DateStyle' ORDER BY 1",
            vec![s(&["DateStyle", "ISO, MDY"]), s(&["work_mem", "4096"])],
        ),
        ("SELECT p.name, p.setting FROM pg_settings p JOIN k ON k.n = p.name", vec![s(&["work_mem", "4096"])]),
    ] {
        assert_eq!(rows(&mut snail, q), want, "{q}");
    }
}

#[test]
fn a_bare_name_in_a_subquery_with_a_from_of_its_own_is_pg_settings_where_that_from_gives_none() {
    let mut snail = written("sv-settings-bare", 18);
    for (q, want) in [
        (
            "SELECT name, (SELECT count(*) || ':' || setting FROM t) FROM pg_settings \
             WHERE name = 'work_mem'",
            vec![s(&["work_mem", "0:4096"])],
        ),
        (
            "SELECT name, (SELECT setting FROM (SELECT 1) x), \
             (SELECT reset_val FROM (VALUES (1)) v(a)) FROM pg_settings WHERE name = 'work_mem'",
            vec![s(&["work_mem", "4096", "4096"])],
        ),
        (
            "SELECT name FROM pg_settings WHERE name LIKE 'work%' \
             AND EXISTS (SELECT 1 FROM (SELECT 1) x WHERE setting = '4096')",
            vec![s(&["work_mem"])],
        ),
        (
            "SELECT name, (SELECT x.n FROM (SELECT source AS n) x) FROM pg_settings \
             WHERE name = 'work_mem'",
            vec![s(&["work_mem", "default"])],
        ),
        // A FROM that gives the name keeps it its own.
        (
            "SELECT (SELECT setting FROM (SELECT 'mine' AS setting) x) FROM pg_settings \
             WHERE name = 'shared_buffers'",
            vec![s(&["mine"])],
        ),
    ] {
        assert_eq!(rows(&mut snail, q), want, "{q}");
    }
    // A server's own value read so is refused by name, as it is read anywhere else.
    for q in [
        "SELECT (SELECT count(*) || ':' || setting FROM t) FROM pg_settings \
         WHERE name = 'shared_buffers'",
        "SELECT count(*)::text FROM pg_settings WHERE (SELECT count(*) || setting FROM t) IS NULL",
    ] {
        let e = refused(&mut snail, q);
        assert!(e.contains("is the server's own setting"), "{q}: {e}");
    }
}

#[test]
fn a_subquery_joining_pg_settings_under_an_aggregate_reads_a_value_only_for_the_rows_it_keeps() {
    use warren_snail::values::Values;
    use warren_snail::write::Rows;
    let path = tmp("sv-settings-folded.snail");
    let catalog = Catalog::parse("CREATE TABLE k (id bigint PRIMARY KEY, n text, v text);").unwrap();
    let k = Rows {
        columns: vec![
            Values::Int(vec![Some(1), Some(2)]),
            Values::Text(vec![Some("work_mem".into()), Some("nothing".into())]),
            Values::Text(vec![Some("a".into()), Some("b".into())]),
        ],
    };
    warren_snail::write::write_released(&path, &catalog, &[("k".into(), k)], &[], weather::span(), 18)
        .unwrap();
    let mut snail = Snail::open(&path).unwrap();
    const Q: &str = "(SELECT p.name, p.setting FROM pg_settings p LEFT JOIN k ON k.n = p.name) q";
    for (q, want) in [
        (format!("SELECT count(*)::text FROM {Q} WHERE name LIKE 'work%'"), vec![s(&["1"])]),
        (format!("SELECT count(*)::text FROM {Q} WHERE name LIKE 'Time%'"), vec![s(&["1"])]),
        (format!("SELECT count(*)::text FROM {Q} WHERE name LIKE '%mem'"), vec![s(&["4"])]),
        (format!("SELECT count(*)::text FROM {Q} WHERE name ILIKE 'WORK%'"), vec![s(&["1"])]),
        (format!("SELECT count(*)::text FROM {Q} WHERE name = 'work_mem'"), vec![s(&["1"])]),
        (format!("SELECT count(name)::text FROM {Q} WHERE name LIKE 'work%'"), vec![s(&["1"])]),
        (format!("SELECT max(setting) FROM {Q} WHERE name LIKE 'work%'"), vec![s(&["4096"])]),
        (format!("SELECT count(*)::text FROM {Q} WHERE name IN ('work_mem', 'TimeZone')"), vec![s(&["2"])]),
        (
            format!("SELECT count(*)::text FROM {Q} WHERE name LIKE 'work%' OR name = 'TimeZone'"),
            vec![s(&["2"])],
        ),
        (
            "SELECT count(*)::text FROM (SELECT p.name, p.setting FROM pg_settings p JOIN k ON k.n = p.name) q \
             WHERE name LIKE 'work%'"
                .to_string(),
            vec![s(&["1"])],
        ),
        (
            "SELECT q.name, q.v FROM (SELECT p.name, k.v FROM pg_settings p LEFT JOIN k ON k.n = p.name) q \
             WHERE name LIKE 'work_m%'"
                .to_string(),
            vec![s(&["work_mem", "a"])],
        ),
        // Read beside another relation, its value columns nothing reads are never made.
        (format!("SELECT count(*)::text FROM {Q} JOIN k k2 ON k2.n = q.name"), vec![s(&["1"])]),
        (format!("SELECT q.name FROM {Q} JOIN k k2 ON k2.n = q.name"), vec![s(&["work_mem"])]),
    ] {
        assert_eq!(rows(&mut snail, &q), want, "{q}");
    }
}

#[test]
fn a_server_s_own_value_is_carried_through_the_steps_that_hand_it_on_and_refused_where_used() {
    let mut snail = written("sv-settings-carried", 18);
    let kn = "(VALUES ('work_mem')) kn(n)";
    // Carried through a derived table, a join, a WITH query, a view, a UNION ALL and a derived
    // table over another, each row of a server's own setting dropped before a use reads it.
    for (q, want) in [
        (
            format!(
                "SELECT q.name, q.setting FROM (SELECT p.name, p.setting FROM pg_settings p \
                 LEFT JOIN {kn} ON kn.n = p.name) q JOIN {kn} ON kn.n = q.name"
            ),
            vec![s(&["work_mem", "4096"])],
        ),
        (
            format!("SELECT q.setting, q.source FROM (SELECT * FROM pg_settings) q JOIN {kn} ON kn.n = q.name"),
            vec![s(&["4096", "default"])],
        ),
        (
            format!(
                "WITH q AS MATERIALIZED (SELECT name, setting, sourceline, pending_restart FROM \
                 pg_settings) SELECT q.name, q.setting, q.sourceline::text, \
                 q.pending_restart::text FROM q JOIN {kn} ON kn.n = q.name"
            ),
            vec![vec![Some("work_mem".into()), Some("4096".into()), None, Some("false".into())]],
        ),
        (
            format!(
                "SELECT q.name, q.setting FROM (SELECT name, setting FROM pg_settings UNION ALL \
                 SELECT 'x', 'y') q JOIN {kn} ON kn.n = q.name"
            ),
            vec![s(&["work_mem", "4096"])],
        ),
        (
            format!(
                "SELECT r.name, r.setting FROM (SELECT * FROM (SELECT name, setting FROM \
                 pg_settings) r0) r JOIN {kn} ON kn.n = r.name ORDER BY r.setting"
            ),
            vec![s(&["work_mem", "4096"])],
        ),
        (
            format!(
                "SELECT q.name, length(q.setting)::text FROM (SELECT name, setting FROM \
                 pg_settings) q JOIN {kn} ON kn.n = q.name"
            ),
            vec![s(&["work_mem", "4"])],
        ),
        (
            format!("SELECT q.n, q.s FROM (SELECT setting AS s, name AS n FROM pg_settings) q JOIN {kn} ON kn.n = q.n"),
            vec![s(&["work_mem", "4096"])],
        ),
        // A star over a join of it, each relation's columns in their order.
        (
            format!("SELECT * FROM (SELECT name, setting FROM pg_settings) q JOIN {kn} ON kn.n = q.name"),
            vec![s(&["work_mem", "4096", "work_mem"])],
        ),
        (
            format!("SELECT * FROM {kn} JOIN (SELECT name, setting FROM pg_settings) q ON kn.n = q.name"),
            vec![s(&["work_mem", "work_mem", "4096"])],
        ),
        (
            format!("SELECT * FROM (SELECT name, setting FROM pg_settings) q, {kn} WHERE kn.n = q.name"),
            vec![s(&["work_mem", "4096", "work_mem"])],
        ),
        (
            "SELECT * FROM (SELECT name, setting FROM pg_settings) q JOIN (VALUES ('work_mem')) kn(name) USING (name)".to_string(),
            vec![s(&["work_mem", "4096"])],
        ),
        (
            "SELECT * FROM (VALUES ('work_mem')) kn(name) JOIN (SELECT name, setting FROM pg_settings) q USING (name)".to_string(),
            vec![s(&["work_mem", "4096"])],
        ),
        (
            "SELECT * FROM (SELECT name, setting FROM pg_settings) q NATURAL JOIN (VALUES ('work_mem', '1')) kn(name, k)".to_string(),
            vec![s(&["work_mem", "4096", "1"])],
        ),
        (
            "SELECT * FROM (VALUES ('work_mem', '1')) kn(name, k) NATURAL JOIN (SELECT name, setting FROM pg_settings) q".to_string(),
            vec![s(&["work_mem", "1", "4096"])],
        ),
        (
            "SELECT * FROM (SELECT name, setting FROM pg_settings) q RIGHT JOIN (VALUES ('work_mem', '2')) kn(name, k) USING (name)".to_string(),
            vec![s(&["work_mem", "4096", "2"])],
        ),
        (
            "SELECT * FROM (SELECT name, setting FROM pg_settings) q JOIN (VALUES ('work_mem', '4096')) kn(name, setting) USING (name, setting)".to_string(),
            vec![s(&["work_mem", "4096"])],
        ),
        (
            "SELECT * FROM (SELECT name, setting FROM pg_settings) q LEFT JOIN (VALUES ('work_mem', '2')) kn(name, k) USING (name) WHERE q.name = 'work_mem'".to_string(),
            vec![s(&["work_mem", "4096", "2"])],
        ),
        (
            "SELECT * FROM (SELECT name, setting FROM pg_settings) q JOIN (VALUES ('work_mem')) kn(name) USING (name) JOIN (VALUES ('work_mem', '3')) k2(name, z) USING (name)".to_string(),
            vec![s(&["work_mem", "4096", "3"])],
        ),
        (
            "SELECT * FROM (SELECT name, setting FROM pg_settings) q FULL JOIN (VALUES ('work_mem')) kn(name) USING (name) WHERE kn.name IS NOT NULL".to_string(),
            vec![s(&["work_mem", "4096"])],
        ),
    ] {
        assert_eq!(rows(&mut snail, &q), want, "{q}");
    }
    #[cfg(feature = "standalone")]
    {
        snail
            .execute("CREATE VIEW vs AS SELECT name AS n2, setting AS s2 FROM pg_settings")
            .unwrap();
        let q = format!("SELECT vs.s2 FROM vs JOIN {kn} ON kn.n = vs.n2");
        assert_eq!(rows(&mut snail, &q), [s(&["4096"])], "{q}");
    }
    // A use over a server's own row is refused: printed, compared, grouped.
    for q in [
        "SELECT q.setting FROM (SELECT name, setting FROM pg_settings) q \
         WHERE q.name = 'allow_alter_system'"
            .to_string(),
        format!("SELECT q.name FROM (SELECT name, setting FROM pg_settings) q JOIN {kn} ON kn.n = q.setting"),
        "SELECT count(*)::text FROM (SELECT name, setting FROM pg_settings) q WHERE q.setting = 'nope'"
            .to_string(),
        format!("SELECT q.name FROM (SELECT DISTINCT name, setting FROM pg_settings) q JOIN {kn} ON kn.n = q.name"),
    ] {
        let e = refused(&mut snail, &q);
        assert!(e.contains("allow_alter_system is the server's own setting"), "{q}: {e}");
    }
}
