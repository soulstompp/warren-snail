//! The deparsers over a snail's catalog, each printing as PostgreSQL 18.6 prints the same object:
//! pg_get_expr over a DEFAULT, a generation, a CHECK and an index's trees, pg_get_constraintdef and
//! pg_get_indexdef, plain and pretty; pg_get_viewdef by OID and by name, plain, pretty and unwrapped,
//! a built-in one at any wrap column, a DISTINCT ON or grouping-sets view's, a RANGE frame's offset,
//! ORDER BY … USING, IS NORMALIZED and IS JSON;
//! pg_get_ruledef of a view's rule and of a built-in one; the pg_get_function_* functions of the file's
//! functions, a range's constructors and built-ins; a parse tree's column read only through
//! pg_get_expr. Every expected string was printed by 18.6 after the same DDL.

mod weather;

use arrow::array::{Array, StringArray};
use arrow::record_batch::RecordBatch;
use warren_snail::catalog::Catalog;
use warren_snail::read::{Snail, Snails};
use weather::{tmp, Session};

/// The DDL, a snail being one schema: `public`'s objects in one snail, `s`'s in another. A foreign
/// key across snails acts on no row, so `u`, whose key on `t` cascades, lies in `public` with it.
const DDL: [&str; 2] = [
    "CREATE SEQUENCE w_id_seq; \
     CREATE TABLE t (id bigint PRIMARY KEY, n text NOT NULL DEFAULT 'x', v varchar(10) DEFAULT 'y', \
     c numeric(8,2) CHECK (c > 0), q integer DEFAULT -1, w bigint DEFAULT nextval('w_id_seq'), \
     g numeric GENERATED ALWAYS AS (q * c) STORED); \
     CREATE TABLE u (id bigint PRIMARY KEY, t_id bigint REFERENCES t (id) ON DELETE CASCADE, \
     k integer UNIQUE, CONSTRAINT k_small CHECK (k < 10 OR k IS NULL)); \
     CREATE INDEX t_n ON t (n) WHERE c > 1; \
     CREATE INDEX t_v ON t (v varchar_pattern_ops DESC NULLS LAST, id) INCLUDE (n) \
     WITH (fillfactor = 90);",
    "CREATE SCHEMA s; CREATE DOMAIN s.mail AS text CHECK (position('@' in VALUE) > 1);",
];

fn opened(name: &str) -> Snails {
    weather::opened_together(&weather::released_apart(name, &DDL, 18))
}

fn rows(s: &mut impl Session, q: &str) -> Vec<Vec<Option<String>>> {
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
fn a_default_and_a_generation_print_with_the_casts_postgresql_makes() {
    let mut snail = opened("dep-defaults");
    assert_eq!(
        rows(
            &mut snail,
            "SELECT a.attname::text, pg_get_expr(d.adbin, d.adrelid) FROM pg_attrdef d \
             JOIN pg_attribute a ON a.attrelid = d.adrelid AND a.attnum = d.adnum \
             WHERE d.adrelid = 't'::regclass ORDER BY d.adnum"
        ),
        [
            s(&["n", "'x'::text"]),
            s(&["v", "'y'::character varying"]),
            s(&["q", "'-1'::integer"]),
            s(&["w", "nextval('w_id_seq'::regclass)"]),
            s(&["g", "((q)::numeric * c)"]),
        ]
    );
}

#[test]
fn a_constraint_prints_as_pg_get_constraintdef_prints_it_plain_and_pretty() {
    let mut snail = opened("dep-constraints");
    assert_eq!(
        rows(
            &mut snail,
            "SELECT conname::text, pg_get_constraintdef(oid), pg_get_constraintdef(oid, true) \
             FROM pg_constraint WHERE connamespace IN ('public'::regnamespace, 's'::regnamespace) \
             ORDER BY conname"
        ),
        [
            s(&["k_small", "CHECK (((k < 10) OR (k IS NULL)))", "CHECK (k < 10 OR k IS NULL)"]),
            s(&[
                "mail_check",
                "CHECK ((POSITION(('@'::text) IN (VALUE)) > 1))",
                "CHECK (POSITION(('@'::text) IN (VALUE)) > 1)"
            ]),
            s(&["t_c_check", "CHECK ((c > (0)::numeric))", "CHECK (c > 0::numeric)"]),
            s(&["t_id_not_null", "NOT NULL id", "NOT NULL id"]),
            s(&["t_n_not_null", "NOT NULL n", "NOT NULL n"]),
            s(&["t_pkey", "PRIMARY KEY (id)", "PRIMARY KEY (id)"]),
            s(&["u_id_not_null", "NOT NULL id", "NOT NULL id"]),
            s(&["u_k_key", "UNIQUE (k)", "UNIQUE (k)"]),
            s(&["u_pkey", "PRIMARY KEY (id)", "PRIMARY KEY (id)"]),
            s(&[
                "u_t_id_fkey",
                "FOREIGN KEY (t_id) REFERENCES t(id) ON DELETE CASCADE",
                "FOREIGN KEY (t_id) REFERENCES t(id) ON DELETE CASCADE"
            ]),
        ]
    );
}

// 18.6 on 28818 (2026-11-18): every one of its own 194 constraints printed, plain and pretty, the
// two of information_schema's domains among them.
#[test]
fn the_releases_own_constraints_print_as_pg_get_constraintdef_prints_them() {
    let mut snail = opened("dep-built-in-constraints");
    assert_eq!(
        rows(
            &mut snail,
            "SELECT contype::text, count(*)::text, count(pg_get_constraintdef(oid))::text FROM \
             pg_constraint WHERE oid < 16384 GROUP BY contype ORDER BY 1"
        ),
        [s(&["c", "2", "2"]), s(&["n", "82", "82"]), s(&["p", "62", "62"]), s(&["u", "48", "48"])]
    );
    assert_eq!(
        rows(
            &mut snail,
            "SELECT conname::text, pg_get_constraintdef(oid), pg_get_constraintdef(oid, true) FROM \
             pg_constraint WHERE conname IN ('pg_class_oid_not_null', 'pg_class_oid_index', \
             'pg_attribute_relid_attnam_index', 'pg_amop_fam_strat_index', \
             'cardinal_number_domain_check', 'yes_or_no_check') ORDER BY conname"
        ),
        [
            s(&["cardinal_number_domain_check", "CHECK ((VALUE >= 0))", "CHECK (VALUE >= 0)"]),
            s(&[
                "pg_amop_fam_strat_index",
                "UNIQUE (amopfamily, amoplefttype, amoprighttype, amopstrategy)",
                "UNIQUE (amopfamily, amoplefttype, amoprighttype, amopstrategy)"
            ]),
            s(&[
                "pg_attribute_relid_attnam_index",
                "UNIQUE (attrelid, attname)",
                "UNIQUE (attrelid, attname)"
            ]),
            s(&["pg_class_oid_index", "PRIMARY KEY (oid)", "PRIMARY KEY (oid)"]),
            s(&["pg_class_oid_not_null", "NOT NULL oid", "NOT NULL oid"]),
            s(&[
                "yes_or_no_check",
                "CHECK (((VALUE)::text = ANY ((ARRAY['YES'::character varying, 'NO'::character \
                 varying])::text[])))",
                "CHECK (VALUE::text = ANY (ARRAY['YES'::character varying, 'NO'::character \
                 varying]::text[]))"
            ]),
        ]
    );
}

// Each release's information_schema.sql, 14 to 19 (2026-11-19), writes the two CHECKs in the same
// words, `value >= 0` and `value IN ('YES', 'NO')`; 18.6 prints them so.
#[test]
fn information_schemas_two_domain_checks_print_from_each_releases_own_words() {
    for release in 14..=19 {
        let paths = weather::released_apart(&format!("dep-information-schema-{release}"), &DDL, release);
        let mut snail = weather::opened_together(&paths);
        assert_eq!(
            rows(
                &mut snail,
                "SELECT conname::text, pg_get_constraintdef(oid), pg_get_constraintdef(oid, true) \
                 FROM pg_constraint WHERE oid < 16384 AND contype = 'c' ORDER BY conname"
            ),
            [
                s(&["cardinal_number_domain_check", "CHECK ((VALUE >= 0))", "CHECK (VALUE >= 0)"]),
                s(&[
                    "yes_or_no_check",
                    "CHECK (((VALUE)::text = ANY ((ARRAY['YES'::character varying, \
                     'NO'::character varying])::text[])))",
                    "CHECK (VALUE::text = ANY (ARRAY['YES'::character varying, 'NO'::character \
                     varying]::text[]))"
                ]),
            ],
            "{release}"
        );
    }
}

#[test]
fn an_index_prints_as_pg_get_indexdef_prints_it() {
    let mut snail = opened("dep-indexes");
    assert_eq!(
        rows(
            &mut snail,
            "SELECT c.relname::text, pg_get_indexdef(i.indexrelid), \
             pg_get_indexdef(i.indexrelid, 0, true), pg_get_indexdef(i.indexrelid, 1, true), \
             pg_get_expr(i.indexprs, i.indrelid), pg_get_expr(i.indpred, i.indrelid, true) \
             FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid \
             WHERE c.relname IN ('t_n', 't_v') ORDER BY 1"
        ),
        [
            vec![
                Some("t_n".into()),
                Some("CREATE INDEX t_n ON public.t USING btree (n) WHERE (c > (1)::numeric)".into()),
                Some("CREATE INDEX t_n ON t USING btree (n) WHERE c > 1::numeric".into()),
                Some("n".into()),
                None,
                Some("c > 1::numeric".into()),
            ],
            vec![
                Some("t_v".into()),
                Some(
                    "CREATE INDEX t_v ON public.t USING btree (v varchar_pattern_ops DESC NULLS LAST, \
                     id) INCLUDE (n) WITH (fillfactor='90')"
                        .into()
                ),
                Some(
                    "CREATE INDEX t_v ON t USING btree (v varchar_pattern_ops DESC NULLS LAST, id) \
                     INCLUDE (n) WITH (fillfactor='90')"
                        .into()
                ),
                Some("v".into()),
                None,
                None,
            ],
        ]
    );
}

#[test]
fn a_parse_tree_is_read_only_through_pg_get_expr() {
    let mut snail = opened("dep-trees");
    let refused = snail
        .asked("SELECT adbin FROM pg_attrdef")
        .err()
        .map(|e| e.0)
        .unwrap_or_default();
    assert!(refused.contains("a server's parse tree"), "{refused}");
    let e = snail
        .asked(
            "SELECT pg_get_expr(adbin, 0) FROM pg_attrdef WHERE adrelid = 't'::regclass AND adnum = 7",
        )
        .err()
        .map(|e| e.0)
        .unwrap_or_default();
    assert_eq!(e, "expression contains variables");
}

#[test]
fn a_columns_type_and_typmod_and_a_domains_base_are_postgresqls() {
    let path = tmp("dep-types.snail");
    let catalog = Catalog::parse(
        "CREATE TABLE r (id integer PRIMARY KEY, room int4range, iv interval day, \
         ivs interval second(3)); CREATE DOMAIN ints AS integer[];",
    )
    .unwrap();
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    let mut snail = Snail::open(&path).unwrap();
    assert_eq!(
        rows(
            &mut snail,
            "SELECT attname::text, atttypid::regtype::text, atttypmod::text FROM pg_attribute \
             WHERE attrelid = 'r'::regclass AND attnum > 0 ORDER BY attnum"
        ),
        [
            s(&["id", "integer", "-1"]),
            s(&["room", "int4range", "-1"]),
            s(&["iv", "interval", "589823"]),
            s(&["ivs", "interval", "268435459"]),
        ]
    );
    assert_eq!(
        rows(
            &mut snail,
            "SELECT typbasetype::regtype::text, typcategory::text FROM pg_type WHERE typname = 'ints'"
        ),
        [s(&["integer[]", "A"])]
    );
}

/// The views' DDL, a snail being one schema: `public`'s objects in one snail, `s`'s table in
/// another, and what names both made in their session, which a round holding both makes.
const VIEWS: [&str; 2] = [
    "CREATE TABLE t (id bigint PRIMARY KEY, n text NOT NULL DEFAULT 'x', q integer, \
     c numeric(8,2)); \
     CREATE VIEW tv AS SELECT t.id, t.n FROM t WHERE t.c > 1;",
    "CREATE SCHEMA s; CREATE TABLE s.u (id bigint PRIMARY KEY, t_id bigint, k integer UNIQUE);",
];
#[cfg(feature = "standalone")]
const ACROSS: &str = "ALTER TABLE s.u ADD FOREIGN KEY (t_id) REFERENCES public.t (id); \
     CREATE VIEW s.uv (key, total) AS SELECT u.t_id, count(*) FROM s.u u JOIN t ON t.id = u.t_id \
     GROUP BY u.t_id; \
     CREATE VIEW s.unioned AS SELECT id FROM t UNION ALL SELECT k FROM s.u ORDER BY 1 LIMIT 3; \
     CREATE VIEW s.sub AS SELECT x.id FROM (SELECT t.id FROM t WHERE EXISTS \
     (SELECT 1 FROM t t2 WHERE t2.q = t.q)) x; \
     CREATE VIEW s.again AS SELECT t.id FROM t WHERE t.q IN (SELECT t.q FROM t); \
     CREATE VIEW s.ranked AS SELECT u.id, rank() OVER (ORDER BY u.k DESC) AS r FROM s.u u; \
     CREATE VIEW s.mixed AS (SELECT id FROM t UNION SELECT k FROM s.u) EXCEPT SELECT t_id FROM s.u; \
     CREATE VIEW s.dated AS SELECT t.id, now() - interval '1 day' AS since FROM t;";

fn opened_views(name: &str) -> Snails {
    let snails = weather::opened_together(&weather::released_apart(name, &VIEWS, 18));
    #[cfg(feature = "standalone")]
    let snails = {
        let mut snails = snails;
        for st in ACROSS.split("; ") {
            snails.execute(st).unwrap_or_else(|e| panic!("{st}: {e}"));
        }
        snails
    };
    snails
}

#[cfg(feature = "standalone")]
#[test]
fn a_view_prints_as_pg_get_viewdef_prints_it_plain_and_pretty() {
    let mut snail = opened_views("dep-views");
    let got = rows(
        &mut snail,
        "SELECT c.relname::text, pg_get_viewdef(c.oid), pg_get_viewdef(c.oid, true) FROM pg_class c \
         JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind = 'v' \
         AND n.nspname IN ('public', 's') ORDER BY c.relname",
    );
    assert_eq!(
        got,
        vec![
            s(&[
                "again",
                " SELECT id\n   FROM t\n  WHERE (q IN ( SELECT t_1.q\n           FROM t t_1));",
                " SELECT id\n   FROM t\n  WHERE (q IN ( SELECT t_1.q\n           FROM t t_1));",
            ]),
            s(&[
                "dated",
                " SELECT id,\n    (now() - '1 day'::interval) AS since\n   FROM t;",
                " SELECT id,\n    now() - '1 day'::interval AS since\n   FROM t;",
            ]),
            s(&[
                "mixed",
                "(\n         SELECT t.id\n           FROM t\n        UNION\n         SELECT u.k AS id\n           FROM s.u\n) EXCEPT\n SELECT u.t_id AS id\n   FROM s.u;",
                "(\n         SELECT t.id\n           FROM t\n        UNION\n         SELECT u.k AS id\n           FROM s.u\n) EXCEPT\n SELECT u.t_id AS id\n   FROM s.u;",
            ]),
            s(&[
                "ranked",
                " SELECT id,\n    rank() OVER (ORDER BY k DESC) AS r\n   FROM s.u u;",
                " SELECT id,\n    rank() OVER (ORDER BY k DESC) AS r\n   FROM s.u u;",
            ]),
            s(&[
                "sub",
                " SELECT id\n   FROM ( SELECT t.id\n           FROM t\n          WHERE (EXISTS ( SELECT 1\n                   FROM t t2\n                  WHERE (t2.q = t.q)))) x;",
                " SELECT id\n   FROM ( SELECT t.id\n           FROM t\n          WHERE (EXISTS ( SELECT 1\n                   FROM t t2\n                  WHERE t2.q = t.q))) x;",
            ]),
            s(&[
                "tv",
                " SELECT id,\n    n\n   FROM t\n  WHERE (c > (1)::numeric);",
                " SELECT id,\n    n\n   FROM t\n  WHERE c > 1::numeric;",
            ]),
            s(&[
                "unioned",
                " SELECT t.id\n   FROM t\nUNION ALL\n SELECT u.k AS id\n   FROM s.u\n  ORDER BY 1\n LIMIT 3;",
                " SELECT t.id\n   FROM t\nUNION ALL\n SELECT u.k AS id\n   FROM s.u\n  ORDER BY 1\n LIMIT 3;",
            ]),
            s(&[
                "uv",
                " SELECT u.t_id AS key,\n    count(*) AS total\n   FROM (s.u u\n     JOIN t ON ((t.id = u.t_id)))\n  GROUP BY u.t_id;",
                " SELECT u.t_id AS key,\n    count(*) AS total\n   FROM s.u u\n     JOIN t ON t.id = u.t_id\n  GROUP BY u.t_id;",
            ]),
        ]
    );
}

#[cfg(feature = "standalone")]
#[test]
fn a_view_is_found_by_name_unwrapped_by_minus_one_and_a_table_has_no_definition_and_a_built_in_is_carried() {
    let mut snail = opened_views("dep-views-named");
    let got = rows(
        &mut snail,
        "SELECT pg_get_viewdef('s.uv'), pg_get_viewdef('tv', true), \
         pg_get_viewdef('s.uv'::regclass, -1), pg_get_viewdef('t'::regclass), \
         (SELECT definition FROM pg_views WHERE viewname = 'tv'), \
         (SELECT view_definition FROM information_schema.views WHERE table_name = 'tv'), \
         pg_get_viewdef('pg_available_extensions'), pg_get_viewdef('pg_catalog.pg_available_extensions', true)",
    );
    assert_eq!(
        got,
        vec![vec![
            Some(" SELECT u.t_id AS key,\n    count(*) AS total\n   FROM (s.u u\n     JOIN t ON ((t.id = u.t_id)))\n  GROUP BY u.t_id;".into()),
            Some(" SELECT id,\n    n\n   FROM t\n  WHERE c > 1::numeric;".into()),
            Some(" SELECT u.t_id AS key, count(*) AS total\n   FROM s.u u\n     JOIN t ON t.id = u.t_id\n  GROUP BY u.t_id;".into()),
            None,
            Some(" SELECT id,\n    n\n   FROM t\n  WHERE (c > (1)::numeric);".into()),
            Some(" SELECT id,\n    n\n   FROM t\n  WHERE (c > (1)::numeric);".into()),
            Some(" SELECT e.name,\n    e.default_version,\n    x.extversion AS installed_version,\n    e.comment\n   FROM (pg_available_extensions() e(name, default_version, comment)\n     LEFT JOIN pg_extension x ON ((e.name = x.extname)));".into()),
            Some(" SELECT e.name,\n    e.default_version,\n    x.extversion AS installed_version,\n    e.comment\n   FROM pg_available_extensions() e(name, default_version, comment)\n     LEFT JOIN pg_extension x ON e.name = x.extname;".into()),
        ]]
    );
}

#[test]
fn a_views_rule_prints_as_pg_get_ruledef_prints_it_and_a_built_in_rule_is_carried() {
    let mut snail = opened_views("dep-rules");
    let got = rows(
        &mut snail,
        "SELECT pg_get_ruledef(r.oid), pg_get_ruledef(r.oid, true) FROM pg_rewrite r \
         WHERE r.ev_class = 'tv'::regclass OR r.rulename = 'pg_settings_n' ORDER BY r.rulename",
    );
    assert_eq!(
        got,
        vec![
            s(&[
                "CREATE RULE \"_RETURN\" AS\n    ON SELECT TO public.tv DO INSTEAD  SELECT id,\n    n\n   FROM t\n  WHERE (c > (1)::numeric);",
                "CREATE RULE \"_RETURN\" AS\n    ON SELECT TO tv DO INSTEAD  SELECT id,\n    n\n   FROM t\n  WHERE c > 1::numeric;",
            ]),
            s(&[
                "CREATE RULE pg_settings_n AS\n    ON UPDATE TO pg_catalog.pg_settings DO INSTEAD NOTHING;",
                "CREATE RULE pg_settings_n AS\n    ON UPDATE TO pg_settings DO INSTEAD NOTHING;",
            ]),
        ]
    );
}

const FUNCTIONS: &str = "CREATE SCHEMA s; CREATE FUNCTION s.half(numeric) RETURNS numeric LANGUAGE sql STABLE STRICT \
     PARALLEL RESTRICTED AS $$SELECT $1 / 2$$; \
     CREATE FUNCTION s.quoted(text) RETURNS text LANGUAGE sql IMMUTABLE RETURNS NULL ON NULL INPUT \
     AS 'SELECT $1 || ''$function$'''; \
     CREATE TYPE s.fr AS RANGE (subtype = float8);";

#[test]
fn a_function_and_a_ranges_constructors_print_as_pg_get_functiondef_prints_them() {
    let path = tmp("dep-functions.snail");
    let catalog = Catalog::parse(FUNCTIONS).unwrap();
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    let mut snail = Snail::open(&path).unwrap();
    let got = rows(
        &mut snail,
        "SELECT p.proname::text, pg_get_function_identity_arguments(p.oid), pg_get_function_result(p.oid), \
         pg_get_functiondef(p.oid), p.prosrc, p.provolatile::text, p.proisstrict::text, \
         p.proparallel::text FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
         WHERE n.nspname = 's' ORDER BY p.oid",
    );
    let f = |name: &str, args: &str, ret: &str, def: &str, src: &str, v: &str, strict: &str, par: &str| {
        s(&[name, args, ret, def, src, v, strict, par])
    };
    assert_eq!(
        got,
        vec![
            f("half", "numeric", "numeric", "CREATE OR REPLACE FUNCTION s.half(numeric)\n RETURNS numeric\n LANGUAGE sql\n STABLE PARALLEL RESTRICTED STRICT\nAS $function$SELECT $1 / 2$function$\n", "SELECT $1 / 2", "s", "true", "r"),
            f("quoted", "text", "text", "CREATE OR REPLACE FUNCTION s.quoted(text)\n RETURNS text\n LANGUAGE sql\n IMMUTABLE STRICT\nAS $functionx$SELECT $1 || '$function$'$functionx$\n", "SELECT $1 || '$function$'", "i", "true", "u"),
            f("fr", "double precision, double precision", "s.fr", "CREATE OR REPLACE FUNCTION s.fr(double precision, double precision)\n RETURNS s.fr\n LANGUAGE internal\n IMMUTABLE PARALLEL SAFE\nAS $function$range_constructor2$function$\n", "range_constructor2", "i", "false", "s"),
            f("fr", "double precision, double precision, text", "s.fr", "CREATE OR REPLACE FUNCTION s.fr(double precision, double precision, text)\n RETURNS s.fr\n LANGUAGE internal\n IMMUTABLE PARALLEL SAFE\nAS $function$range_constructor3$function$\n", "range_constructor3", "i", "false", "s"),
            f("fr_multirange", "", "s.fr_multirange", "CREATE OR REPLACE FUNCTION s.fr_multirange()\n RETURNS s.fr_multirange\n LANGUAGE internal\n IMMUTABLE PARALLEL SAFE STRICT\nAS $function$multirange_constructor0$function$\n", "multirange_constructor0", "i", "true", "s"),
            f("fr_multirange", "s.fr", "s.fr_multirange", "CREATE OR REPLACE FUNCTION s.fr_multirange(s.fr)\n RETURNS s.fr_multirange\n LANGUAGE internal\n IMMUTABLE PARALLEL SAFE STRICT\nAS $function$multirange_constructor1$function$\n", "multirange_constructor1", "i", "true", "s"),
            f("fr_multirange", "VARIADIC s.fr[]", "s.fr_multirange", "CREATE OR REPLACE FUNCTION s.fr_multirange(VARIADIC s.fr[])\n RETURNS s.fr_multirange\n LANGUAGE internal\n IMMUTABLE PARALLEL SAFE STRICT\nAS $function$multirange_constructor2$function$\n", "multirange_constructor2", "i", "true", "s"),
        ]
    );
    let got = rows(
        &mut snail,
        "SELECT pg_get_function_arguments('make_interval'::regproc), \
         pg_get_function_arg_default('make_interval'::regproc, 6), pg_get_functiondef('int4abs'::regproc), \
         (SELECT pg_get_function_sqlbody(p.oid) FROM pg_proc p WHERE p.proname = 'timedate_pl')",
    );
    assert_eq!(
        got,
        vec![s(&[
            "years integer DEFAULT 0, months integer DEFAULT 0, weeks integer DEFAULT 0, days integer DEFAULT 0, hours integer DEFAULT 0, mins integer DEFAULT 0, secs double precision DEFAULT 0.0",
            "0",
            "CREATE OR REPLACE FUNCTION pg_catalog.int4abs(integer)\n RETURNS integer\n LANGUAGE internal\n IMMUTABLE PARALLEL SAFE STRICT\nAS $function$int4abs$function$\n",
            "RETURN ($2 + $1)",
        ])]
    );
}

#[test]
fn a_built_in_view_prints_at_any_wrap_column_as_postgresql_wraps_it() {
    let mut snail = opened_views("dep-views-wrapped");
    let got = rows(
        &mut snail,
        "SELECT pg_get_viewdef('pg_user_mappings'::regclass, 60), \
         pg_get_viewdef('information_schema.collations'::regclass, 70), \
         pg_get_viewdef('information_schema.collations'::regclass, -1), \
         (pg_get_viewdef('pg_tables'::regclass, 80) = pg_get_viewdef('pg_tables'::regclass, 0))::text",
    );
    let lines = |l: &[&str]| Some(l.join("\n"));
    // 18.6: a list's items on its line where they fit, a CASE on its own; none wrapped at -1.
    assert_eq!(
        got,
        vec![vec![
            lines(&[
                " SELECT u.oid AS umid, s.oid AS srvid, s.srvname, u.umuser,",
                "        CASE",
                "            WHEN u.umuser = 0::oid THEN 'public'::name",
                "            ELSE a.rolname",
                "        END AS usename,",
                "        CASE",
                "            WHEN u.umuser <> 0::oid AND a.rolname = CURRENT_USER AND (pg_has_role(s.srvowner, 'USAGE'::text) OR has_server_privilege(s.oid, 'USAGE'::text)) OR u.umuser = 0::oid AND pg_has_role(s.srvowner, 'USAGE'::text) OR ( SELECT pg_authid.rolsuper",
                "               FROM pg_authid",
                "              WHERE pg_authid.rolname = CURRENT_USER) THEN u.umoptions",
                "            ELSE NULL::text[]",
                "        END AS umoptions",
                "   FROM pg_user_mapping u",
                "     JOIN pg_foreign_server s ON u.umserver = s.oid",
                "     LEFT JOIN pg_authid a ON a.oid = u.umuser;",
            ]),
            lines(&[
                " SELECT current_database()::information_schema.sql_identifier AS collation_catalog,",
                "    nc.nspname::information_schema.sql_identifier AS collation_schema,",
                "    c.collname::information_schema.sql_identifier AS collation_name,",
                "    'NO PAD'::character varying::information_schema.character_data AS pad_attribute",
                "   FROM pg_collation c, pg_namespace nc",
                "  WHERE c.collnamespace = nc.oid AND (c.collencoding = ANY (ARRAY['-1'::integer, ( SELECT pg_database.encoding",
                "           FROM pg_database",
                "          WHERE pg_database.datname = current_database())]));",
            ]),
            lines(&[
                " SELECT current_database()::information_schema.sql_identifier AS collation_catalog, nc.nspname::information_schema.sql_identifier AS collation_schema, c.collname::information_schema.sql_identifier AS collation_name, 'NO PAD'::character varying::information_schema.character_data AS pad_attribute",
                "   FROM pg_collation c, pg_namespace nc",
                "  WHERE c.collnamespace = nc.oid AND (c.collencoding = ANY (ARRAY['-1'::integer, ( SELECT pg_database.encoding",
                "           FROM pg_database",
                "          WHERE pg_database.datname = current_database())]));",
            ]),
            Some("false".into()),
        ]]
    );
    // Every built-in view at a wrap column, each column's texts in turn under one digest: 18.6's.
    let got = rows(
        &mut snail,
        "SELECT v.w::text, md5(string_agg(pg_get_viewdef(c.oid, v.w), '|' ORDER BY c.oid)) \
         FROM pg_class c, (VALUES (-1), (1), (77), (1000)) v(w) \
         WHERE c.relkind = 'v' AND c.oid < 16384 GROUP BY v.w ORDER BY v.w",
    );
    assert_eq!(
        got,
        vec![
            s(&["-1", "0f0fb73ff1e152a01cc4674f6b62ec3c"]),
            s(&["1", "c0f6ef396785af150191d64625d62efa"]),
            s(&["77", "a7e1a6377acb0a0cf73acdab7aa1481d"]),
            s(&["1000", "22e809922734ad6f10369a1eb08cbac3"]),
        ]
    );
}

const GROUPED: &str ="CREATE SCHEMA dn; CREATE TABLE dn.a (id integer PRIMARY KEY, g integer, k integer); \
     CREATE VIEW dn.vd AS SELECT DISTINCT ON (g) g, id FROM dn.a ORDER BY g, id; \
     CREATE VIEW dn.vd2 AS SELECT DISTINCT ON (g, k / 10) g, id FROM dn.a ORDER BY g, k / 10, id DESC; \
     CREATE VIEW dn.vd3 AS SELECT DISTINCT ON (k, g) g, k FROM dn.a ORDER BY g, k, id; \
     CREATE VIEW dn.vd4 AS SELECT DISTINCT ON (id) id, k FROM dn.a; \
     CREATE VIEW dn.vr AS SELECT count(*) FROM dn.a GROUP BY ROLLUP (g); \
     CREATE VIEW dn.vc AS SELECT count(*) FROM dn.a GROUP BY CUBE (g, k); \
     CREATE VIEW dn.vs AS SELECT count(*) FROM dn.a GROUP BY GROUPING SETS ((g), (k), ()); \
     CREATE VIEW dn.vgr AS SELECT g, GROUPING(g) AS gr FROM dn.a GROUP BY id, ROLLUP (g); \
     CREATE VIEW dn.vmix AS SELECT g, k, count(*) FROM dn.a GROUP BY id, g, ROLLUP (k), CUBE ((g, k)); \
     CREATE VIEW dn.ve AS SELECT count(*) FROM dn.a GROUP BY (); \
     CREATE VIEW dn.vrow AS SELECT count(*) FROM dn.a \
     GROUP BY GROUPING SETS ((g, g, k), (g)), ROLLUP ((k, id), g), g, g;";

#[test]
fn distinct_on_and_grouping_sets_views_print_as_postgresql_prints_them() {
    let path = tmp("dep-grouped.snail");
    let catalog = Catalog::parse(GROUPED).unwrap();
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    let mut snail = Snail::open(&path).unwrap();
    let got = rows(
        &mut snail,
        "SELECT c.relname::text, pg_get_viewdef(c.oid), pg_get_viewdef(c.oid, true) FROM pg_class c \
         JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind = 'v' AND n.nspname = 'dn' \
         ORDER BY c.relname",
    );
    // 18.6, plain and pretty alike: DISTINCT ON's keys in ORDER BY's order, the sets unexpanded, an
    // expression written twice at the top or in one row printed once.
    let def = |name: &str, text: &str| s(&[name, text, text]);
    assert_eq!(
        got,
        vec![
            def("vc", " SELECT count(*) AS count\n   FROM dn.a\n  GROUP BY CUBE(g, k);"),
            def("vd", " SELECT DISTINCT ON (g) g,\n    id\n   FROM dn.a\n  ORDER BY g, id;"),
            def("vd2", " SELECT DISTINCT ON (g, (k / 10)) g,\n    id\n   FROM dn.a\n  ORDER BY g, (k / 10), id DESC;"),
            def("vd3", " SELECT DISTINCT ON (g, k) g,\n    k\n   FROM dn.a\n  ORDER BY g, k, id;"),
            def("vd4", " SELECT DISTINCT ON (id) id,\n    k\n   FROM dn.a;"),
            def("ve", " SELECT count(*) AS count\n   FROM dn.a\n  GROUP BY ();"),
            def("vgr", " SELECT g,\n    GROUPING(g) AS gr\n   FROM dn.a\n  GROUP BY id, ROLLUP(g);"),
            def(
                "vmix",
                " SELECT g,\n    k,\n    count(*) AS count\n   FROM dn.a\n  GROUP BY id, g, ROLLUP(k), CUBE((g, k));"
            ),
            def("vr", " SELECT count(*) AS count\n   FROM dn.a\n  GROUP BY ROLLUP(g);"),
            def(
                "vrow",
                " SELECT count(*) AS count\n   FROM dn.a\n  GROUP BY GROUPING SETS ((g, k), (g)), ROLLUP((k, id), g), g;"
            ),
            def("vs", " SELECT count(*) AS count\n   FROM dn.a\n  GROUP BY GROUPING SETS ((g), (k), ());"),
        ]
    );
}

/// The three forms a view printed as 18.6 prints them: a RANGE frame with an offset, coerced to the
/// type its in_range function takes; ORDER BY … USING, by the operator where it is not the type's own
/// `<` or `>`; IS NORMALIZED and NORMALIZE(…) in SQL's own spelling.
const SHRUNK: &str =
    "CREATE SCHEMA dn; CREATE TABLE dn.a (id integer PRIMARY KEY, g integer, k integer, t text, v \
     varchar(10), c char(4), b bigint, n numeric, d date, ts timestamp, tz timestamptz, f float8, \
     r real, s smallint, iv interval, tm time); CREATE VIEW dn.vn AS SELECT id, t IS NORMALIZED \
     AS a, t IS NFC NORMALIZED AS b, t IS NOT NFKD NORMALIZED AS c, normalize(t) AS d, \
     normalize(t, NFKC) AS e, v IS NFD NORMALIZED AS f, normalize(c, nfd) AS g, normalize(v) AS \
     h, pg_catalog.normalize(t, 'nfc') AS i, is_normalized(t, 'NFD') AS j FROM dn.a; CREATE VIEW \
     dn.vr AS SELECT id, sum(k) OVER (ORDER BY id RANGE BETWEEN 1 PRECEDING AND CURRENT ROW) AS \
     s1, sum(k) OVER (ORDER BY b RANGE BETWEEN 1 PRECEDING AND 2 FOLLOWING) AS s2, sum(k) OVER \
     (ORDER BY s RANGE 1 PRECEDING) AS s3, sum(k) OVER (ORDER BY n RANGE BETWEEN 1.5 PRECEDING \
     AND 1 FOLLOWING) AS s4, sum(k) OVER (ORDER BY d RANGE BETWEEN interval '1 day' PRECEDING AND \
     CURRENT ROW) AS s5, sum(k) OVER (ORDER BY ts RANGE BETWEEN interval '1 hour' PRECEDING AND \
     interval '2 hours' FOLLOWING) AS s6, sum(k) OVER (ORDER BY tz DESC RANGE BETWEEN interval '1 \
     day' PRECEDING AND CURRENT ROW) AS s7, sum(k) OVER (ORDER BY f RANGE BETWEEN 0.5 PRECEDING \
     AND 1 FOLLOWING) AS s8, sum(k) OVER (ORDER BY r RANGE BETWEEN 1 PRECEDING AND 1 FOLLOWING) \
     AS s9, sum(k) OVER (ORDER BY iv RANGE BETWEEN interval '1 day' PRECEDING AND CURRENT ROW) AS \
     s10, sum(k) OVER (ORDER BY tm RANGE BETWEEN interval '1 hour' PRECEDING AND CURRENT ROW) AS \
     s11, sum(k) OVER (ORDER BY id RANGE BETWEEN 1::bigint PRECEDING AND 1::smallint FOLLOWING) \
     AS s12, sum(k) OVER (ORDER BY s RANGE BETWEEN 1::bigint PRECEDING AND 1 FOLLOWING) AS s13, \
     sum(k) OVER (ORDER BY id RANGE BETWEEN (1+1) PRECEDING AND CURRENT ROW) AS s15, sum(k) OVER \
     (ORDER BY f RANGE BETWEEN 1::numeric PRECEDING AND CURRENT ROW) AS s16, sum(k) OVER (ORDER \
     BY n RANGE BETWEEN 2 PRECEDING AND CURRENT ROW) AS s17 FROM dn.a; CREATE VIEW dn.vu AS \
     SELECT id, t FROM dn.a ORDER BY t USING ~<~, id USING >, k USING <, v USING ~>~, c USING ~<~ \
     NULLS FIRST, g USING > NULLS LAST; CREATE VIEW dn.vw AS SELECT string_agg(t, ',' ORDER BY t \
     USING ~>~) AS s, array_agg(id ORDER BY id USING >) AS a, rank() OVER (ORDER BY t USING ~<~) \
     AS r, row_number() OVER (PARTITION BY g ORDER BY id USING <) AS q FROM dn.a GROUP BY t, id, \
     g; CREATE VIEW dn.vd AS SELECT DISTINCT ON (t) t, id FROM dn.a ORDER BY t USING ~<~, id; \
     CREATE TABLE dn.c (id integer PRIMARY KEY, t text CHECK (t IS NFC NORMALIZED), u text \
     DEFAULT normalize('ﬁ', NFKC), w boolean GENERATED ALWAYS AS (t IS NOT NFD NORMALIZED) \
     STORED); CREATE DOMAIN dn.dm AS text DEFAULT normalize('x', NFD) CHECK (VALUE IS NFKC \
     NORMALIZED);";

#[test]
fn a_range_offset_order_by_using_and_is_normalized_print_as_postgresql_prints_them() {
    let path = tmp("dep-shrunk.snail");
    let catalog = Catalog::parse(SHRUNK).unwrap();
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    let mut snail = Snail::open(&path).unwrap();
    let got = rows(
        &mut snail,
        "SELECT c.relname::text, pg_get_viewdef(c.oid), pg_get_viewdef(c.oid, true) FROM pg_class c \
         JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind = 'v' AND n.nspname = 'dn' \
         ORDER BY c.relname",
    );
    // 18.6, plain then pretty.
    let def = |name: &str, text: &str| s(&[name, text, text]);
    let def2 = |name: &str, plain: &str, pretty: &str| s(&[name, plain, pretty]);
    assert_eq!(
        got,
        vec![
            def("vd", " SELECT DISTINCT ON (t) t,\n    id\n   FROM dn.a\n  ORDER BY t USING ~<~ NULLS LAST, id;"),
            def2("vn", " SELECT id,\n    (t IS NORMALIZED) AS a,\n    (t IS NFC NORMALIZED) AS b,\n    (NOT (t IS NFKD NORMALIZED)) AS c,\n    NORMALIZE(t) AS d,\n    NORMALIZE(t, NFKC) AS e,\n    (v IS NFD NORMALIZED) AS f,\n    NORMALIZE(c, NFD) AS g,\n    NORMALIZE(v) AS h,\n    \"normalize\"(t, 'nfc'::text) AS i,\n    is_normalized(t, 'NFD'::text) AS j\n   FROM dn.a;", " SELECT id,\n    (t IS NORMALIZED) AS a,\n    (t IS NFC NORMALIZED) AS b,\n    NOT (t IS NFKD NORMALIZED) AS c,\n    NORMALIZE(t) AS d,\n    NORMALIZE(t, NFKC) AS e,\n    (v IS NFD NORMALIZED) AS f,\n    NORMALIZE(c, NFD) AS g,\n    NORMALIZE(v) AS h,\n    \"normalize\"(t, 'nfc'::text) AS i,\n    is_normalized(t, 'NFD'::text) AS j\n   FROM dn.a;"),
            def2("vr", " SELECT id,\n    sum(k) OVER (ORDER BY id RANGE BETWEEN 1 PRECEDING AND CURRENT ROW) AS s1,\n    sum(k) OVER (ORDER BY b RANGE BETWEEN 1 PRECEDING AND 2 FOLLOWING) AS s2,\n    sum(k) OVER (ORDER BY s RANGE 1 PRECEDING) AS s3,\n    sum(k) OVER (ORDER BY n RANGE BETWEEN 1.5 PRECEDING AND 1 FOLLOWING) AS s4,\n    sum(k) OVER (ORDER BY d RANGE BETWEEN '1 day'::interval PRECEDING AND CURRENT ROW) AS s5,\n    sum(k) OVER (ORDER BY ts RANGE BETWEEN '01:00:00'::interval PRECEDING AND '02:00:00'::interval FOLLOWING) AS s6,\n    sum(k) OVER (ORDER BY tz DESC RANGE BETWEEN '1 day'::interval PRECEDING AND CURRENT ROW) AS s7,\n    sum(k) OVER (ORDER BY f RANGE BETWEEN 0.5 PRECEDING AND 1 FOLLOWING) AS s8,\n    sum(k) OVER (ORDER BY r RANGE BETWEEN 1 PRECEDING AND 1 FOLLOWING) AS s9,\n    sum(k) OVER (ORDER BY iv RANGE BETWEEN '1 day'::interval PRECEDING AND CURRENT ROW) AS s10,\n    sum(k) OVER (ORDER BY tm RANGE BETWEEN '01:00:00'::interval PRECEDING AND CURRENT ROW) AS s11,\n    sum(k) OVER (ORDER BY id RANGE BETWEEN (1)::bigint PRECEDING AND (1)::smallint FOLLOWING) AS s12,\n    sum(k) OVER (ORDER BY s RANGE BETWEEN (1)::bigint PRECEDING AND 1 FOLLOWING) AS s13,\n    sum(k) OVER (ORDER BY id RANGE BETWEEN (1 + 1) PRECEDING AND CURRENT ROW) AS s15,\n    sum(k) OVER (ORDER BY f RANGE BETWEEN (1)::numeric PRECEDING AND CURRENT ROW) AS s16,\n    sum(k) OVER (ORDER BY n RANGE BETWEEN 2 PRECEDING AND CURRENT ROW) AS s17\n   FROM dn.a;", " SELECT id,\n    sum(k) OVER (ORDER BY id RANGE BETWEEN 1 PRECEDING AND CURRENT ROW) AS s1,\n    sum(k) OVER (ORDER BY b RANGE BETWEEN 1 PRECEDING AND 2 FOLLOWING) AS s2,\n    sum(k) OVER (ORDER BY s RANGE 1 PRECEDING) AS s3,\n    sum(k) OVER (ORDER BY n RANGE BETWEEN 1.5 PRECEDING AND 1 FOLLOWING) AS s4,\n    sum(k) OVER (ORDER BY d RANGE BETWEEN '1 day'::interval PRECEDING AND CURRENT ROW) AS s5,\n    sum(k) OVER (ORDER BY ts RANGE BETWEEN '01:00:00'::interval PRECEDING AND '02:00:00'::interval FOLLOWING) AS s6,\n    sum(k) OVER (ORDER BY tz DESC RANGE BETWEEN '1 day'::interval PRECEDING AND CURRENT ROW) AS s7,\n    sum(k) OVER (ORDER BY f RANGE BETWEEN 0.5 PRECEDING AND 1 FOLLOWING) AS s8,\n    sum(k) OVER (ORDER BY r RANGE BETWEEN 1 PRECEDING AND 1 FOLLOWING) AS s9,\n    sum(k) OVER (ORDER BY iv RANGE BETWEEN '1 day'::interval PRECEDING AND CURRENT ROW) AS s10,\n    sum(k) OVER (ORDER BY tm RANGE BETWEEN '01:00:00'::interval PRECEDING AND CURRENT ROW) AS s11,\n    sum(k) OVER (ORDER BY id RANGE BETWEEN 1::bigint PRECEDING AND 1::smallint FOLLOWING) AS s12,\n    sum(k) OVER (ORDER BY s RANGE BETWEEN 1::bigint PRECEDING AND 1 FOLLOWING) AS s13,\n    sum(k) OVER (ORDER BY id RANGE BETWEEN 1 + 1 PRECEDING AND CURRENT ROW) AS s15,\n    sum(k) OVER (ORDER BY f RANGE BETWEEN 1::numeric PRECEDING AND CURRENT ROW) AS s16,\n    sum(k) OVER (ORDER BY n RANGE BETWEEN 2 PRECEDING AND CURRENT ROW) AS s17\n   FROM dn.a;"),
            def("vu", " SELECT id,\n    t\n   FROM dn.a\n  ORDER BY t USING ~<~ NULLS LAST, id DESC, k, v USING ~>~ NULLS FIRST, c USING ~<~ NULLS FIRST, g DESC NULLS LAST;"),
            def("vw", " SELECT string_agg(t, ','::text ORDER BY t USING ~>~ NULLS FIRST) AS s,\n    array_agg(id ORDER BY id DESC) AS a,\n    rank() OVER (ORDER BY t USING ~<~ NULLS LAST) AS r,\n    row_number() OVER (PARTITION BY g ORDER BY id) AS q\n   FROM dn.a\n  GROUP BY t, id, g;"),
        ]
    );
    assert_eq!(
        rows(
            &mut snail,
            "SELECT pg_get_constraintdef(oid), pg_get_constraintdef(oid, true) FROM pg_constraint \
             WHERE conname IN ('c_t_check', 'dm_check') ORDER BY conname",
        ),
        vec![
            s(&[
                "CHECK ((t IS NFC NORMALIZED))",
                "CHECK ((t IS NFC NORMALIZED))"
            ]),
            s(&[
                "CHECK ((VALUE IS NFKC NORMALIZED))",
                "CHECK ((VALUE IS NFKC NORMALIZED))"
            ]),
        ]
    );
    assert_eq!(
        rows(
            &mut snail,
            "SELECT pg_get_expr(adbin, adrelid), pg_get_expr(adbin, adrelid, true) FROM pg_attrdef \
             WHERE adrelid = 'dn.c'::regclass ORDER BY adnum",
        ),
        vec![
            s(&["NORMALIZE('\u{fb01}'::text, NFKC)", "NORMALIZE('\u{fb01}'::text, NFKC)"]),
            s(&["(NOT (t IS NFD NORMALIZED))", "NOT (t IS NFD NORMALIZED)"]),
        ]
    );
    assert_eq!(
        rows(
            &mut snail,
            "SELECT typdefault FROM pg_type WHERE oid = 'dn.dm'::regtype"
        ),
        vec![s(&["NORMALIZE('x'::text, NFD)"])]
    );
}

/// Views over a frame's offset written as a string of no type, and over windows a WINDOW clause
/// names, one naming another.
const NAMED: &str =
    "CREATE SCHEMA dn; CREATE TABLE dn.a (id integer PRIMARY KEY, k integer); CREATE TABLE dn.b \
     (id integer PRIMARY KEY, d date); CREATE VIEW dn.v1 AS SELECT id, sum(id) OVER (ORDER BY id \
     ROWS BETWEEN '1' PRECEDING AND CURRENT ROW) AS s FROM dn.a; CREATE VIEW dn.v2 AS SELECT id, \
     sum(id) OVER (ORDER BY k RANGE BETWEEN '10' PRECEDING AND '5' FOLLOWING) AS s FROM dn.a; \
     CREATE VIEW dn.v3 AS SELECT id, sum(id) OVER (ORDER BY d RANGE BETWEEN '1 day' PRECEDING AND \
     CURRENT ROW) AS s FROM dn.b; CREATE VIEW dn.v4 AS SELECT id, sum(id) OVER (ORDER BY id GROUPS \
     BETWEEN '1' PRECEDING AND '2' FOLLOWING) AS s FROM dn.a; CREATE VIEW dn.w1 AS SELECT sum(k) \
     OVER w AS s FROM dn.a WINDOW w AS (ORDER BY id); CREATE VIEW dn.w2 AS SELECT sum(k) OVER w AS \
     s, avg(k) OVER (w ROWS 1 PRECEDING) AS a, count(*) OVER w2 AS c FROM dn.a WINDOW w AS (ORDER \
     BY id), w2 AS (PARTITION BY k ORDER BY id DESC); CREATE VIEW dn.w3 AS SELECT id FROM dn.a \
     WINDOW w AS (ORDER BY id); CREATE VIEW dn.w4 AS SELECT sum(k) OVER w AS s FROM dn.a WINDOW w \
     AS (PARTITION BY id), w5 AS (w ORDER BY k); CREATE VIEW dn.w5 AS SELECT sum(k) OVER (w5 ROWS \
     UNBOUNDED PRECEDING) AS s FROM dn.a WINDOW w AS (PARTITION BY id), w5 AS (w ORDER BY k);";

#[test]
fn a_string_offset_and_a_named_window_print_and_read_as_postgresql_s() {
    let path = tmp("dep-named.snail");
    let catalog = Catalog::parse(NAMED).unwrap();
    let a = warren_snail::write::Rows {
        columns: vec![
            warren_snail::values::Values::Int(vec![Some(1), Some(2), Some(3)]),
            warren_snail::values::Values::Int(vec![Some(10), Some(20), Some(30)]),
        ],
    };
    warren_snail::write::write_released(&path, &catalog, &[("dn.a".into(), a)], &[], weather::span(), 18)
        .unwrap();
    let mut snail = Snail::open(&path).unwrap();
    // 18.6, plain and pretty alike.
    for (view, text) in [
        ("dn.v1", " SELECT id,\n    sum(id) OVER (ORDER BY id ROWS BETWEEN '1'::bigint PRECEDING AND CURRENT ROW) AS s\n   FROM dn.a;"),
        ("dn.v2", " SELECT id,\n    sum(id) OVER (ORDER BY k RANGE BETWEEN 10 PRECEDING AND 5 FOLLOWING) AS s\n   FROM dn.a;"),
        ("dn.v3", " SELECT id,\n    sum(id) OVER (ORDER BY d RANGE BETWEEN '1 day'::interval PRECEDING AND CURRENT ROW) AS s\n   FROM dn.b;"),
        ("dn.v4", " SELECT id,\n    sum(id) OVER (ORDER BY id GROUPS BETWEEN '1'::bigint PRECEDING AND '2'::bigint FOLLOWING) AS s\n   FROM dn.a;"),
        ("dn.w1", " SELECT sum(k) OVER w AS s\n   FROM dn.a\n  WINDOW w AS (ORDER BY id);"),
        ("dn.w2", " SELECT sum(k) OVER w AS s,\n    avg(k) OVER (w ROWS 1 PRECEDING) AS a,\n    count(*) OVER w2 AS c\n   FROM dn.a\n  WINDOW w AS (ORDER BY id), w2 AS (PARTITION BY k ORDER BY id DESC);"),
        ("dn.w3", " SELECT id\n   FROM dn.a\n  WINDOW w AS (ORDER BY id);"),
        ("dn.w4", " SELECT sum(k) OVER w AS s\n   FROM dn.a\n  WINDOW w AS (PARTITION BY id), w5 AS (w ORDER BY k);"),
        ("dn.w5", " SELECT sum(k) OVER (w5 ROWS UNBOUNDED PRECEDING) AS s\n   FROM dn.a\n  WINDOW w AS (PARTITION BY id), w5 AS (w ORDER BY k);"),
    ] {
        let q = format!("SELECT pg_get_viewdef('{view}'::regclass), pg_get_viewdef('{view}'::regclass, true)");
        assert_eq!(rows(&mut snail, &q), vec![s(&[text, text])], "{view}");
    }
    // Each read through, 18.6's rows.
    for (q, want) in [
        ("SELECT id::text, s::text FROM dn.v1 ORDER BY id", vec![s(&["1", "1"]), s(&["2", "3"]), s(&["3", "5"])]),
        ("SELECT id::text, s::text FROM dn.v2 ORDER BY id", vec![s(&["1", "1"]), s(&["2", "3"]), s(&["3", "5"])]),
        ("SELECT id::text, s::text FROM dn.v4 ORDER BY id", vec![s(&["1", "6"]), s(&["2", "6"]), s(&["3", "5"])]),
        ("SELECT s::text FROM dn.w1 ORDER BY s", vec![s(&["10"]), s(&["30"]), s(&["60"])]),
        (
            "SELECT s::text, a::text, c::text FROM dn.w2 ORDER BY s",
            vec![
                s(&["10", "10.0000000000000000", "1"]),
                s(&["30", "15.0000000000000000", "1"]),
                s(&["60", "25.0000000000000000", "1"]),
            ],
        ),
        ("SELECT s::text FROM dn.w4 ORDER BY s", vec![s(&["10"]), s(&["20"]), s(&["30"])]),
        ("SELECT s::text FROM dn.w5 ORDER BY s", vec![s(&["10"]), s(&["20"]), s(&["30"])]),
    ] {
        assert_eq!(rows(&mut snail, q), want, "{q}");
    }
}

const FROM_FUNCTIONS: &str = "CREATE SCHEMA v; CREATE TABLE v.t (id integer PRIMARY KEY); \
     CREATE VIEW v.rf AS SELECT * FROM ROWS FROM (generate_series(1, 2), generate_series(5, 7)) \
     AS r(a, b); \
     CREATE VIEW v.na AS SELECT * FROM jsonb_to_record('{\"x\":1}') AS (x integer); \
     CREATE VIEW v.rf2 AS SELECT * FROM ROWS FROM (jsonb_to_record('{\"x\":1}') AS (x integer), \
     generate_series(1, 2)) WITH ORDINALITY AS r; \
     CREATE VIEW v.un AS SELECT * FROM ROWS FROM (unnest(ARRAY[1, 2]), \
     unnest(ARRAY['a', 'b', 'c'])) AS u(a, b); \
     CREATE VIEW v.co AS SELECT x, y FROM jsonb_to_record('{\"x\":\"b\",\"y\":\"c\"}') \
     AS t(x text COLLATE \"C\", y varchar(3)); \
     CREATE VIEW v.gs AS SELECT g.n, t.id FROM v.t t, generate_series(1, t.id) WITH ORDINALITY \
     g(n, o);";

#[test]
fn a_view_over_rows_from_or_a_bare_definition_list_is_made_and_printed() {
    let path = tmp("dep-from-functions.snail");
    let catalog = Catalog::parse(FROM_FUNCTIONS).unwrap();
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    let mut snail = Snail::open(&path).unwrap();
    for (view, text) in [
        (
            "v.rf",
            " SELECT a,\n    b\n   FROM ROWS FROM(generate_series(1, 2), generate_series(5, 7)) \
             r(a, b);",
        ),
        (
            "v.na",
            " SELECT x\n   FROM jsonb_to_record('{\"x\": 1}'::jsonb) jsonb_to_record(x integer);",
        ),
        (
            "v.rf2",
            " SELECT x,\n    generate_series,\n    ordinality\n   FROM ROWS \
             FROM(jsonb_to_record('{\"x\": 1}'::jsonb) AS (x integer), generate_series(1, 2)) \
             WITH ORDINALITY r(x, generate_series, ordinality);",
        ),
        (
            "v.un",
            " SELECT a,\n    b\n   FROM UNNEST(ARRAY[1, 2], ARRAY['a'::text, 'b'::text, \
             'c'::text]) u(a, b);",
        ),
        (
            "v.co",
            " SELECT x,\n    y\n   FROM jsonb_to_record('{\"x\": \"b\", \"y\": \"c\"}'::jsonb) \
             t(x text COLLATE \"C\", y character varying(3));",
        ),
        (
            "v.gs",
            " SELECT g.n,\n    t.id\n   FROM v.t t,\n    LATERAL generate_series(1, t.id) WITH \
             ORDINALITY g(n, o);",
        ),
    ] {
        let q = format!("SELECT pg_get_viewdef('{view}'::regclass)");
        assert_eq!(rows(&mut snail, &q), vec![s(&[text])], "{view}");
    }
    assert_eq!(
        rows(
            &mut snail,
            "SELECT attname::text, format_type(atttypid, atttypmod), attcollation::text \
             FROM pg_attribute WHERE attrelid IN ('v.na'::regclass, 'v.co'::regclass) \
             AND attnum > 0 ORDER BY attrelid, attnum",
        ),
        vec![
            s(&["x", "integer", "0"]),
            s(&["x", "text", "950"]),
            s(&["y", "character varying(3)", "100"]),
        ]
    );
}

#[cfg(feature = "standalone")]
#[test]
fn a_view_of_a_tables_whole_row_by_its_name_prints_and_stands_as_postgresqls() {
    // R71: each printed and answered as 18.6 printed and answered it, on 28818 (2026-11-16): the
    // view depends on the table whole, so a column's DROP keeps it. The row is written after the
    // DROP, a table holding rows keeping its columns (R12).
    let path = tmp("deparse-whole-row.snail");
    let catalog = Catalog::parse("CREATE TABLE w (id integer, a integer, b integer);").unwrap();
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    let mut w = Snail::open_writing(&path).unwrap();
    w.execute("CREATE VIEW wv AS SELECT w FROM w").unwrap();
    for pretty in ["", ", true"] {
        let q = format!("SELECT pg_get_viewdef('wv'::regclass{pretty})");
        assert_eq!(rows(&mut w, &q), [s(&[" SELECT w.*::w AS w\n   FROM w;"])], "{q}");
    }
    w.execute("ALTER TABLE w DROP COLUMN a").unwrap();
    w.execute("INSERT INTO w VALUES (1, 3)").unwrap();
    assert_eq!(rows(&mut w, "SELECT w::text FROM wv"), [s(&["(1,3)"])]);
    w.execute("CREATE VIEW wv2 AS SELECT w.*, w AS whole FROM w").unwrap();
    assert_eq!(
        rows(&mut w, "SELECT pg_get_viewdef('wv2'::regclass)"),
        [s(&[" SELECT id,\n    b,\n    w.*::w AS whole\n   FROM w;"])]
    );
}
/// IS JSON in a CHECK, a view, a generation, a DEFAULT, a domain and a BEGIN
/// ATOMIC body.
const JSON_IS: &str = "CREATE SCHEMA dn; \
     CREATE TABLE dn.j (id int PRIMARY KEY, t text CHECK (t IS JSON), u text, b bytea, v varchar(9), \
       jb jsonb, CONSTRAINT k1 CHECK (u IS NOT JSON OBJECT), CONSTRAINT k2 CHECK (u IS JSON ARRAY \
       WITH UNIQUE KEYS), CONSTRAINT k3 CHECK (u IS JSON SCALAR WITHOUT UNIQUE KEYS), CONSTRAINT k4 \
       CHECK (u IS JSON VALUE WITH UNIQUE), CONSTRAINT k5 CHECK (NOT (b IS JSON OBJECT)), \
       CONSTRAINT k6 CHECK (v IS JSON), CONSTRAINT k7 CHECK (jb IS NOT JSON SCALAR), CONSTRAINT k8 \
       CHECK ((u || 'x') IS JSON), CONSTRAINT k9 CHECK (u::json IS JSON OBJECT WITH UNIQUE KEYS)); \
     CREATE VIEW dn.vj AS SELECT id, t IS JSON a, u IS NOT JSON ARRAY b, u IS JSON OBJECT WITH \
       UNIQUE KEYS c, t IS JSON SCALAR WITHOUT UNIQUE KEYS d, b IS JSON e, jb IS JSON VALUE f FROM \
       dn.j WHERE t IS JSON OBJECT; \
     CREATE TABLE dn.j2 (id int, t text, g boolean GENERATED ALWAYS AS (t IS JSON OBJECT) STORED, \
       d boolean DEFAULT ('{}' IS JSON)); \
     CREATE DOMAIN dn.dj AS text CHECK (VALUE IS JSON ARRAY); \
     CREATE FUNCTION dn.fj(x text) RETURNS boolean LANGUAGE sql BEGIN ATOMIC SELECT x IS JSON \
       OBJECT WITH UNIQUE KEYS; END;";

// 18.6 (`p31/c1.out`): VALUE and WITHOUT UNIQUE KEYS printed away, IS NOT JSON as NOT of IS JSON,
// a varchar read as text, an unknown literal typed text.
#[test]
fn is_json_prints_as_postgresql_prints_it() {
    let path = tmp("dep-is-json.snail");
    let catalog = Catalog::parse(JSON_IS).unwrap();
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), 18).unwrap();
    let mut snail = Snail::open(&path).unwrap();
    assert_eq!(
        rows(
            &mut snail,
            "SELECT conname::text, pg_get_constraintdef(oid), pg_get_constraintdef(oid, true) FROM \
             pg_constraint WHERE conrelid = 'dn.j'::regclass AND contype = 'c' ORDER BY 1",
        ),
        vec![
            s(&["j_t_check", "CHECK ((t IS JSON))", "CHECK (t IS JSON)"]),
            s(&["k1", "CHECK ((NOT (u IS JSON OBJECT)))", "CHECK (NOT u IS JSON OBJECT)"]),
            s(&["k2", "CHECK ((u IS JSON ARRAY WITH UNIQUE KEYS))", "CHECK (u IS JSON ARRAY WITH UNIQUE KEYS)"]),
            s(&["k3", "CHECK ((u IS JSON SCALAR))", "CHECK (u IS JSON SCALAR)"]),
            s(&["k4", "CHECK ((u IS JSON WITH UNIQUE KEYS))", "CHECK (u IS JSON WITH UNIQUE KEYS)"]),
            s(&["k5", "CHECK ((NOT (b IS JSON OBJECT)))", "CHECK (NOT b IS JSON OBJECT)"]),
            s(&["k6", "CHECK (((v)::text IS JSON))", "CHECK (v::text IS JSON)"]),
            s(&["k7", "CHECK ((NOT (jb IS JSON SCALAR)))", "CHECK (NOT jb IS JSON SCALAR)"]),
            s(&["k8", "CHECK (((u || 'x'::text) IS JSON))", "CHECK ((u || 'x'::text) IS JSON)"]),
            s(&["k9", "CHECK (((u)::json IS JSON OBJECT WITH UNIQUE KEYS))", "CHECK (u::json IS JSON OBJECT WITH UNIQUE KEYS)"]),
        ]
    );
    assert_eq!(
        rows(&mut snail, "SELECT pg_get_viewdef('dn.vj'), pg_get_viewdef('dn.vj', true)"),
        vec![s(&[
            " SELECT id,\n    (t IS JSON) AS a,\n    (NOT (u IS JSON ARRAY)) AS b,\n    (u IS JSON OBJECT WITH UNIQUE KEYS) AS c,\n    (t IS JSON SCALAR) AS d,\n    (b IS JSON) AS e,\n    (jb IS JSON) AS f\n   FROM dn.j\n  WHERE (t IS JSON OBJECT);",
            " SELECT id,\n    t IS JSON AS a,\n    NOT u IS JSON ARRAY AS b,\n    u IS JSON OBJECT WITH UNIQUE KEYS AS c,\n    t IS JSON SCALAR AS d,\n    b IS JSON AS e,\n    jb IS JSON AS f\n   FROM dn.j\n  WHERE t IS JSON OBJECT;",
        ])]
    );
    assert_eq!(
        rows(
            &mut snail,
            "SELECT a.attname::text, pg_get_expr(d.adbin, d.adrelid) FROM pg_attrdef d JOIN \
             pg_attribute a ON a.attrelid = d.adrelid AND a.attnum = d.adnum WHERE d.adrelid = \
             'dn.j2'::regclass ORDER BY 1",
        ),
        vec![s(&["d", "('{}'::text IS JSON)"]), s(&["g", "(t IS JSON OBJECT)"])]
    );
    assert_eq!(
        rows(&mut snail, "SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE contypid = 'dn.dj'::regtype"),
        vec![s(&["CHECK ((VALUE IS JSON ARRAY))"])]
    );
    assert_eq!(
        rows(&mut snail, "SELECT pg_get_functiondef('dn.fj'::regproc)"),
        vec![s(&[
            "CREATE OR REPLACE FUNCTION dn.fj(x text)\n RETURNS boolean\n LANGUAGE sql\nBEGIN ATOMIC\n SELECT (x IS JSON OBJECT WITH UNIQUE KEYS);\nEND\n"
        ])]
    );
}
