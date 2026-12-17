//! The functions no other family holds, each in a pipeline as PostgreSQL 19 computes it: the
//! geometric types', the network addresses', the bit strings', the enums', the uuids', the fixed
//! settings' and the rest; each call resolved to a form as PostgreSQL resolves it, or refused with
//! PostgreSQL's message. Each answer below is PostgreSQL 19's (RC1, 2026-10-31) over the same rows.

#![cfg(feature = "standalone")]

mod weather;

use arrow::array::{Array, AsArray};
use warren_snail::catalog::Catalog;
use warren_snail::read::Snail;
use warren_snail::write::Rows;
use weather::{tmp, write};

const DDL: &str = "CREATE SCHEMA s; CREATE TYPE s.mood AS ENUM ('sad', 'ok', 'happy'); \
    CREATE TABLE s.t (id integer NOT NULL, p point, q point, b box, c circle, pa path, sg lseg, \
    i inet, ci cidr, m macaddr, m8 macaddr8, a bit varying, bb bit varying, e s.mood, u uuid, \
    sn pg_snapshot, t tid, o oid, n integer, PRIMARY KEY (id));";

const ROWS: &str = "INSERT INTO s.t VALUES (1, '(1,2)', '(4,6)', '(3,4),(1,2)', '<(1,1),2>', '((0,0),(4,0),(4,3))', '[(0,0),(3,4)]', '192.168.1.5/20', '10.1.0.0/17', '08:00:2b:01:02:03', '08:00:2b:01:02:03:04:05', B'1011001110', B'0011', 'ok', '017f22e2-79b0-7cc3-98c4-dc0c0c07398f', '10:20:11,12,15', '(7,9)', 1043, 7), (2, '(1,2)', '(1,2)', '(0,0),(0,0)', '<(0,0),0>', '[(0,0),(3,4)]', '[(1,1),(1,5)]', '2001:db8::1/64', '0:0:1:0:1:0:0:0/128', 'ff:ff:ff:ff:ff:ff', 'ff:ff:ff:ff:ff:ff:ff:ff', B'111111110', B'10', 'happy', 'a0eebc99-9c0b-11d1-8000-00aa00000000', '1:1:', '(4294967295,65535)', 1007, -1), (3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, 2147483647);";

const COLUMNS: &str = "id, p, q, b, c, pa, sg, i, ci, m, m8, a, bb, e, u, sn, t, o, n";

/// The snail of the three rows.
fn snail(name: &str) -> Snail {
    let path = tmp(&format!("{name}.snail"));
    let catalog = Catalog::parse(DDL).unwrap();
    let t = catalog.tables.iter().find(|t| t.name == "s.t").unwrap();
    let empty = Rows {
        columns: t
            .columns
            .iter()
            .map(|c| warren_snail::values::Values::new(c.ty))
            .collect(),
    };
    write(&path, &catalog, &[("s.t".into(), empty)]).unwrap();
    let mut snail = Snail::open_writing(&path).unwrap();
    snail.execute(ROWS).unwrap();
    snail
}

/// The text of an expression over row `id`, `NULL`, or `ERROR: ` and the first line of the
/// refusal.
fn answer(snail: &mut Snail, expr: &str, id: i32) -> String {
    let q = format!(
        "WITH t AS (SELECT {COLUMNS} FROM s.t WHERE id = {id}) SELECT ({expr})::text AS x FROM t"
    );
    match snail.ask(&q, None) {
        Ok((b, _)) => {
            let a = b.column(0).as_string::<i32>();
            if a.is_null(0) {
                "NULL".into()
            } else {
                a.value(0).to_string()
            }
        }
        Err(e) => format!(
            "ERROR: {}",
            e.to_string().lines().next().unwrap_or_default()
        ),
    }
}

/// Each expression over each of the three rows, against PostgreSQL's answers.
fn check(name: &str, cases: &[(&str, [&str; 3])]) {
    let mut snail = snail(name);
    let mut wrong = Vec::new();
    for (expr, theirs) in cases {
        for (id, want) in (1..=3).zip(theirs) {
            let got = answer(&mut snail, expr, id);
            if got != *want {
                wrong.push(format!(
                    "{expr}, row {id}: {got}, where PostgreSQL answers {want}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn the_geometric_functions_answer_as_geo_ops_c() {
    check("rest-geo", &[
        ("area(pa)", ["6", "NULL", "NULL"]),
        ("area(b)", ["4", "0", "NULL"]),
        ("area(c)", ["12.566370614359172", "0", "NULL"]),
        ("width(b) + height(b)", ["4", "0", "NULL"]),
        ("center(b)", ["(2,3)", "(0,0)", "NULL"]),
        ("diagonal(b)", ["[(3,4),(1,2)]", "[(0,0),(0,0)]", "NULL"]),
        ("diameter(c)", ["4", "0", "NULL"]),
        ("radius(c)", ["2", "0", "NULL"]),
        ("isclosed(pa)", ["true", "false", "NULL"]),
        ("pclose(pa)", ["((0,0),(4,0),(4,3))", "((0,0),(3,4))", "NULL"]),
        ("popen(pa)", ["[(0,0),(4,0),(4,3)]", "[(0,0),(3,4)]", "NULL"]),
        ("npoints(pa)", ["3", "2", "NULL"]),
        ("length(sg)", ["5", "4", "NULL"]),
        ("length(pa)", ["12", "5", "NULL"]),
        ("isvertical(sg)", ["false", "true", "NULL"]),
        ("ishorizontal(p, q)", ["false", "true", "NULL"]),
        ("isparallel(sg, '[(0,0),(6,8)]')", ["true", "false", "NULL"]),
        ("slope(p, q)", ["1.3333333333333333", "Infinity", "NULL"]),
        ("box(p, q)", ["(4,6),(1,2)", "(1,2),(1,2)", "NULL"]),
        ("line(p, q)", ["{1.3333333333333333,-1,0.6666666666666667}", "ERROR: invalid line specification: must be two distinct points", "NULL"]),
        ("lseg(p, q)", ["[(1,2),(4,6)]", "[(1,2),(1,2)]", "NULL"]),
        ("circle(p, 2.5)", ["<(1,2),2.5>", "<(1,2),2.5>", "NULL"]),
        ("point(n, 1.5)", ["(7,1.5)", "(-1,1.5)", "(2147483647,1.5)"]),
        ("polygon(4, c)", ["((-1,1),(0.9999999999999999,3),(3,1.0000000000000002),(1.0000000000000004,-1))", "ERROR: cannot convert circle with radius zero to polygon", "NULL"]),
        ("polygon(n, '<(0,0),1>')", ["((-1,0),(-0.6234898018587336,0.7818314824680298),(0.22252093395631434,0.9749279121818236),(0.900968867902419,0.43388373911755823),(0.9009688679024191,-0.433883739117558),(0.2225209339563146,-0.9749279121818236),(-0.6234898018587334,-0.7818314824680299))", "ERROR: must request at least 2 points", "ERROR: too many points requested"]),
    ]);
}

#[test]
fn the_network_functions_answer_as_network_c_and_mac_c() {
    check(
        "rest-net",
        &[
            ("abbrev(i)", ["192.168.1.5/20", "2001:db8::1/64", "NULL"]),
            ("abbrev(ci)", ["10.1.0/17", "0:0:1::0/128", "NULL"]),
            (
                "broadcast(i)",
                [
                    "192.168.15.255/20",
                    "2001:db8::ffff:ffff:ffff:ffff/64",
                    "NULL",
                ],
            ),
            (
                "hostmask(i)",
                ["0.0.15.255/32", "::ffff:ffff:ffff:ffff/128", "NULL"],
            ),
            (
                "netmask(i)",
                ["255.255.240.0/32", "ffff:ffff:ffff:ffff::/128", "NULL"],
            ),
            ("network(i)", ["192.168.0.0/20", "2001:db8::/64", "NULL"]),
            ("host(i)", ["192.168.1.5", "2001:db8::1", "NULL"]),
            ("family(i)", ["4", "6", "NULL"]),
            ("masklen(ci)", ["17", "128", "NULL"]),
            (
                "set_masklen(i, 8)",
                ["192.168.1.5/8", "2001:db8::1/8", "NULL"],
            ),
            ("set_masklen(ci, 8)", ["10.0.0.0/8", "::/8", "NULL"]),
            (
                "set_masklen(i, n)",
                ["192.168.1.5/7", "2001:db8::1/128", "NULL"],
            ),
            (
                "trunc(m)",
                ["08:00:2b:00:00:00", "ff:ff:ff:00:00:00", "NULL"],
            ),
            (
                "trunc(m8)",
                ["08:00:2b:00:00:00:00:00", "ff:ff:ff:00:00:00:00:00", "NULL"],
            ),
            (
                "macaddr8_set7bit(m8)",
                ["0a:00:2b:01:02:03:04:05", "ff:ff:ff:ff:ff:ff:ff:ff", "NULL"],
            ),
        ],
    );
}

#[test]
fn the_bit_string_functions_answer_as_varbit_c() {
    check(
        "rest-bits",
        &[
            ("bit_count(a)", ["6", "8", "NULL"]),
            ("octet_length(a)", ["2", "2", "NULL"]),
            (
                "get_bit(a, n)",
                ["1", "ERROR: bit index -1 out of valid range (0..8)", "NULL"],
            ),
            ("set_bit(a, 3, 0)", ["1010001110", "111011110", "NULL"]),
            ("position(bb in a)", ["5", "8", "NULL"]),
            ("substring(a from 3 for 4)", ["1100", "1111", "NULL"]),
            ("substring(a, n)", ["1110", "111111110", "NULL"]),
            (
                "overlay(a placing bb from 2)",
                ["1001101110", "110111110", "NULL"],
            ),
            (
                "overlay(a placing bb from 2 for n)",
                ["1001110", "110111111110", "NULL"],
            ),
        ],
    );
}

#[test]
fn the_enum_functions_answer_as_enum_c_a_null_of_the_type_too() {
    check(
        "rest-enums",
        &[
            ("enum_first(e)", ["sad", "sad", "sad"]),
            ("enum_last(NULL::s.mood)", ["happy", "happy", "happy"]),
            (
                "enum_range(e)",
                ["{sad,ok,happy}", "{sad,ok,happy}", "{sad,ok,happy}"],
            ),
            ("enum_range(e, 'ok')", ["{ok}", "{}", "{sad,ok}"]),
            (
                "enum_range(NULL, e)",
                ["{sad,ok}", "{sad,ok,happy}", "{sad,ok,happy}"],
            ),
            ("enum_send(e)", ["\\x6f6b", "\\x6861707079", "NULL"]),
        ],
    );
}

#[test]
fn the_uuid_functions_answer_as_uuid_c() {
    check(
        "rest-uuid",
        &[
            ("uuid_extract_version(u)", ["7", "1", "NULL"]),
            (
                "uuid_extract_timestamp(u)",
                [
                    "2022-02-22 19:22:22+00",
                    "1998-02-02 20:23:12.902876+00",
                    "NULL",
                ],
            ),
            (
                "uuid_extract_version(uuidv7(interval '1 day'))",
                ["7", "7", "7"],
            ),
            (
                "uuid_extract_version('00000000-0000-7000-c000-000000000000'::uuid)",
                ["NULL", "NULL", "NULL"],
            ),
            (
                "uuid_extract_timestamp('ffffffff-ffff-ffff-bfff-ffffffffffff'::uuid)",
                ["NULL", "NULL", "NULL"],
            ),
            (
                "uuidv7(interval 'infinity')",
                [
                    "ERROR: interval out of range for UUID version 7",
                    "ERROR: interval out of range for UUID version 7",
                    "ERROR: interval out of range for UUID version 7",
                ],
            ),
        ],
    );
}

#[test]
fn the_fixed_settings_read_and_set_to_themselves() {
    check(
        "rest-settings",
        &[
            ("current_setting('timezone')", ["UTC", "UTC", "UTC"]),
            (
                "current_setting('DATESTYLE', true)",
                ["ISO, MDY", "ISO, MDY", "ISO, MDY"],
            ),
            (
                "set_config('extra_float_digits', ' +1 ', false)",
                ["1", "1", "1"],
            ),
        ],
    );
}

#[test]
fn the_rest_and_the_forms_a_call_resolves_to() {
    check(
        "rest-rest",
        &[
            (
                "format_type(o, n)",
                ["character varying(3)", "integer[]", "NULL"],
            ),
            (
                "format_type(1186, 2147418115)",
                ["interval(3)", "interval(3)", "interval(3)"],
            ),
            ("format_type(1042, -1)", ["bpchar", "bpchar", "bpchar"]),
            (
                "format_type(1700, 655366)",
                ["numeric(10,2)", "numeric(10,2)", "numeric(10,2)"],
            ),
            ("pg_typeof(i)", ["inet", "inet", "inet"]),
            ("pg_typeof('x')", ["unknown", "unknown", "unknown"]),
            ("pg_basetype(o)", ["character varying", "integer[]", "NULL"]),
            (
                "makeaclitem(99999, 99998, 'select, ALTER SYSTEM', true)",
                ["99999=r*A*/99998", "99999=r*A*/99998", "99999=r*A*/99998"],
            ),
            ("pg_snapshot_xmin(sn)", ["10", "1", "NULL"]),
            (
                "pg_visible_in_snapshot('12', sn)",
                ["false", "false", "NULL"],
            ),
            (
                "txid_snapshot_xmax(sn::text::txid_snapshot)",
                ["20", "1", "NULL"],
            ),
            ("tid_block(t)", ["7", "4294967295", "NULL"]),
            ("tid_offset(t)", ["9", "65535", "NULL"]),
            ("error_on_null(n)", ["7", "-1", "2147483647"]),
            (
                "error_on_null(o)",
                ["1043", "1007", "ERROR: null value not allowed"],
            ),
            (
                "area(NULL)",
                [
                    "ERROR: function area(unknown) is not unique",
                    "ERROR: function area(unknown) is not unique",
                    "ERROR: function area(unknown) is not unique",
                ],
            ),
            (
                "enum_first(NULL)",
                [
                    "ERROR: function enum_first(unknown) does not exist",
                    "ERROR: function enum_first(unknown) does not exist",
                    "ERROR: function enum_first(unknown) does not exist",
                ],
            ),
            (
                "error_on_null('x')",
                [
                    "ERROR: could not determine polymorphic type because input has type unknown",
                    "ERROR: could not determine polymorphic type because input has type unknown",
                    "ERROR: could not determine polymorphic type because input has type unknown",
                ],
            ),
        ],
    );
}

#[test]
fn a_setting_the_snail_does_not_hold_fixed_is_refused_by_name() {
    // work_mem changes no answer, so it is read at PostgreSQL's boot value; a setting missing, where
    // that is asked for, is NULL; TimeZone reset is UTC, where a session begins, and a named zone is
    // read only under the feature zones, on by default: a build without it refuses one by name.
    let mut snail = snail("rest-refused");
    assert_eq!(answer(&mut snail, "current_setting('work_mem')", 1), "4MB");
    assert_eq!(answer(&mut snail, "current_setting('no_such', true)", 1), "NULL");
    assert_eq!(answer(&mut snail, "set_config('TimeZone', NULL, false)", 1), "UTC");
    #[cfg(not(feature = "zones"))]
    {
        let got = answer(&mut snail, "set_config('TimeZone', 'Europe/Lisbon', false)", 1);
        assert!(got.contains("read only under the feature zones"), "{got}");
    }
}

#[test]
fn a_built_in_role_is_named_in_an_aclitem_and_a_regrole_as_18_6_names_it() {
    // A built-in role's OID is the same on every server of a release; the bootstrap superuser's
    // name is each server's own, so 10 stays its OID, as any other role does.
    let mut snail = snail("rest-roles");
    for (expr, theirs) in [
        ("makeaclitem(3373, 4200, 'SELECT', false)", "pg_monitor=r/pg_signal_backend"),
        ("makeaclitem(0, 6181, 'SELECT,INSERT', true)", "=a*r*/pg_read_all_data"),
        ("'pg_monitor=r/pg_signal_backend'::aclitem", "pg_monitor=r/pg_signal_backend"),
        ("'\"pg_read_all_data\"=arw*/pg_monitor'::aclitem", "pg_read_all_data=arw*/pg_monitor"),
        ("'pg_monitor=r/pg_signal_backend'::aclitem = makeaclitem(3373, 4200, 'SELECT', false)", "true"),
        ("3373::regrole", "pg_monitor"),
        ("'pg_maintain'::regrole::oid", "6337"),
        ("'pg_signal_autovacuum_worker'::regrole::oid", "6392"),
        ("ARRAY['pg_monitor=r/pg_signal_backend'::aclitem, '=r/pg_monitor'::aclitem]", "{pg_monitor=r/pg_signal_backend,=r/pg_monitor}"),
        ("(SELECT grantor || ' ' || grantee FROM aclexplode(ARRAY['pg_monitor=r*/pg_signal_backend'::aclitem]))", "4200 3373"),
    ] {
        assert_eq!(answer(&mut snail, expr, 1), theirs, "{expr}");
    }
    // Any other name does not exist, as 18.6 finds it: an aclitem's grantee after its privileges.
    for (expr, theirs) in [
        ("'nobody=r/pg_monitor'::aclitem", "ERROR: role \"nobody\" does not exist"),
        ("'pg_monitor=r/\"No body\"'::aclitem", "ERROR: role \"No body\" does not exist"),
        (
            "'nobody=rz/pg_monitor'::aclitem",
            "ERROR: invalid mode character: must be one of \"arwdDxtXUCTcsAm\"",
        ),
        ("'nobody'::regrole", "ERROR: role \"nobody\" does not exist"),
    ] {
        assert_eq!(answer(&mut snail, expr, 1), theirs, "{expr}");
    }
    let e = snail.ask("SELECT 'nobody'::regrole", None).unwrap_err();
    assert_eq!(e.sqlstate(), Some("42704"));
}

#[test]
fn to_regrole_and_pg_input_is_valid_read_a_role_without_failing_as_18_6_reads_it() {
    // A name regrole's input refuses is NULL to to_regrole and false to pg_input_is_valid.
    let mut snail = snail("rest-soft-roles");
    for (expr, theirs) in [
        ("to_regrole('pg_monitor')", "pg_monitor"),
        ("to_regrole('nobody')", "NULL"),
        ("to_regrole('\"Nobody\"')", "NULL"),
        ("to_regrole('a.b')", "NULL"),
        ("to_regrole('')", "NULL"),
        ("to_regrole(NULL)", "NULL"),
        ("to_regrole('3373')::oid", "3373"),
        ("pg_input_is_valid('pg_monitor', 'regrole')", "true"),
        ("pg_input_is_valid('nobody', 'regrole')", "false"),
        ("pg_input_is_valid('a.b', 'regrole')", "false"),
        ("pg_input_is_valid('42', 'pg_catalog.regrole')", "true"),
        ("pg_input_is_valid('nobody=r/pg_monitor', 'aclitem')", "false"),
        ("pg_input_is_valid('pg_monitor=r/nobody', 'aclitem')", "false"),
        ("pg_input_is_valid('nobody=rz/pg_monitor', 'aclitem')", "false"),
        ("pg_input_is_valid('pg_monitor=r/pg_signal_backend', 'aclitem')", "true"),
        ("pg_input_is_valid(NULL, 'regrole')", "NULL"),
    ] {
        assert_eq!(answer(&mut snail, expr, 1), theirs, "{expr}");
    }
}

#[test]
fn pg_input_is_valid_reads_every_type_s_input_as_18_6_reads_it() {
    // False where the type's input refuses the text softly; a type it cannot name, or one whose
    // input takes nothing, refused.
    let mut snail = snail("rest-input-valid");
    for ddl in [
        "CREATE TYPE s.feel AS ENUM ('sad', 'ok')",
        "CREATE DOMAIN s.plus AS int CHECK (VALUE > 0)",
        "CREATE TYPE s.duo AS (a int, b text)",
    ] {
        snail.execute(ddl).unwrap_or_else(|e| panic!("{ddl}: {e}"));
    }
    let mut wrong = Vec::new();
    for (text, ty, theirs) in [
        ("abcd", "varchar(3)", "false"),
        ("abc ", "varchar(3)", "true"),
        ("abcd", "char(3)", "false"),
        ("abc  ", "character(3)", "true"),
        ("ab", "char", "false"),
        ("ab", "bpchar", "true"),
        ("101", "bit(2)", "false"),
        ("10", "bit(3)", "false"),
        ("101", "varbit(2)", "false"),
        ("10", "bit", "false"),
        ("10", "bit varying", "true"),
        ("x10", "bit(8)", "true"),
        ("{abcd}", "varchar(3)[]", "false"),
        ("12.34", "numeric(3,1)", "true"),
        ("1e5", "int4", "false"),
        ("99999999999", "int4", "false"),
        ("x", "int8", "false"),
        (" 42 ", "int2", "true"),
        ("", "int4", "false"),
        ("", "text", "true"),
        ("2024-02-30", "date", "false"),
        ("2024-02-29", "date", "true"),
        ("infinity", "date", "true"),
        ("25:00", "time", "false"),
        ("1 fortnight", "interval", "false"),
        ("2024-01-01 12:00 Mars/Base", "timestamptz", "false"),
        ("2024-01-01", "timestamp(3) with time zone", "true"),
        ("happy", "s.feel", "false"),
        ("ok", "s.feel", "true"),
        ("{ok}", "s.feel[]", "true"),
        ("-1", "s.plus", "false"),
        ("5", "s.plus", "true"),
        ("x", "s.plus", "false"),
        ("{1,-1}", "s.plus[]", "false"),
        ("{1,2}", "s.plus[]", "true"),
        ("{{1,2},{3,NULL}}", "s.plus[]", "true"),
        ("{1.5}", "s.plus[]", "false"),
        ("(1,x)", "s.duo", "true"),
        ("(x,1)", "s.duo", "false"),
        ("{1,2", "int[]", "false"),
        ("{1,x}", "int4[]", "false"),
        ("[1,2)", "int4range", "true"),
        ("[2,1)", "int4range", "false"),
        ("{\"a\":", "json", "false"),
        ("{\"a\":1}", "jsonb", "true"),
        ("1.2.3.4.5", "inet", "false"),
        ("nope", "uuid", "false"),
        ("maybe", "boolean", "false"),
        ("s.nope", "regclass", "false"),
        ("nope", "regtype", "false"),
        ("nope", "regnamespace", "false"),
        ("(1,2", "point", "false"),
        ("1", "pg_catalog.int4", "true"),
        ("a", "\"char\"", "true"),
        ("1.5", "double precision", "true"),
        ("NaN", "real", "true"),
        ("1e400", "float8", "false"),
        ("\\x4", "bytea", "false"),
        ("$1.00", "money", "true"),
        ("12:00:00+25", "timetz", "false"),
        ("x", "record", "false"),
        ("1", "cstring", "true"),
        ("1", "void", "true"),
    ] {
        let expr = format!("pg_input_is_valid('{}', '{}')", text.replace('\'', "''"), ty.replace('\'', "''"));
        let ours = answer(&mut snail, &expr, 1);
        if ours != theirs {
            wrong.push(format!("{expr}: {ours}, 18.6 {theirs}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    for (expr, theirs) in [
        (
            "pg_input_is_valid('x', 'nosuchtype')",
            "ERROR: type \"nosuchtype\" does not exist, among PostgreSQL 19's built-in objects and the file's own",
        ),
        ("pg_input_is_valid('x', '')", "ERROR: invalid type name \"\""),
        ("pg_input_is_valid('x', 'varchar(0)')", "ERROR: length for type varchar must be at least 1"),
        ("pg_input_is_valid('1', 'anyelement')", "ERROR: cannot accept a value of type anyelement"),
        ("pg_input_is_valid('1', 'trigger')", "ERROR: cannot accept a value of type trigger"),
        ("CAST('{1,2}' AS s.plus[])", "{1,2}"),
        (
            "CAST('{1,-1}' AS s.plus[])",
            "ERROR: value for domain s.plus violates check constraint \"plus_check\"",
        ),
        ("pg_typeof('{3,4}'::s.plus[])", "s.plus[]"),
        ("ARRAY[1,2]::s.plus[]", "{1,2}"),
        (
            "ARRAY[1,-2]::s.plus[]",
            "ERROR: value for domain s.plus violates check constraint \"plus_check\"",
        ),
        ("('{5}'::s.plus[])[1] + 1", "6"),
        ("pg_input_is_valid(NULL, 'int4')", "NULL"),
        ("pg_input_is_valid('1', NULL)", "NULL"),
    ] {
        let ours = answer(&mut snail, expr, 1);
        if ours != theirs {
            wrong.push(format!("{expr}: {ours}, the snail's words {theirs}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn query_to_xml_and_its_kin_are_refused_as_the_shared_18_6_refuses_them() {
    // The shared 18.6 is built without libxml: each refused as an unsupported XML feature where it
    // reaches a name to write, after the question it runs, the relation or the schema it finds; a
    // question of no rows, or of rows of no columns, written whole.
    let mut snail = snail("rest-xml-kin");
    let unsupported = "ERROR: unsupported XML feature";
    let empty = "<table xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\n\n</table>\n";
    let two = "<table xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\n\n<row>\n</row>\n\n\
               <row>\n</row>\n\n</table>\n";
    let forest = "<row xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns=\"urn:x\">\n\
                  </row>\n\n";
    for (expr, theirs) in [
        ("query_to_xml('SELECT id FROM s.t', true, false, '')", unsupported),
        ("query_to_xml('SELECT id FROM s.t WHERE false', true, false, '')", empty),
        ("query_to_xml('SELECT id FROM s.t WHERE false', true, true, '')", ""),
        (
            "query_to_xml('SELECT id FROM s.t WHERE false', false, false, 'urn:x')",
            "<table xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns=\"urn:x\">\n\n\
             </table>\n",
        ),
        ("query_to_xml('SELECT FROM s.t WHERE id < 3', true, false, '')", two),
        ("query_to_xml('SELECT FROM s.t WHERE id = 1', true, true, 'urn:x')", forest),
        ("query_to_xml('SELEC 1', true, false, '')", "ERROR: syntax error at or near \"SELEC\""),
        ("query_to_xml('SELECT 1/0', true, false, '')", "ERROR: division by zero"),
        ("query_to_xml('', true, false, '')", "ERROR: invalid query"),
        (
            "query_to_xml('INSERT INTO s.t (id) VALUES (9)', true, false, '')",
            "ERROR: INSERT is not allowed in a non-volatile function",
        ),
        // A text of several statements: each run in turn, the last one's rows written.
        (
            "query_to_xml('SELECT 1 WHERE false; SELECT', true, false, '')",
            "<table xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\n\n<row>\n</row>\n\n\
             </table>\n",
        ),
        ("query_to_xml('SELECT 1 AS a; SELECT 2 AS b WHERE false', true, false, '')", empty),
        ("query_to_xml('SELECT 2 AS b; SELECT id FROM s.t', true, false, '')", unsupported),
        ("query_to_xml('SELECT 1/0; SELECT 2 AS b', true, false, '')", "ERROR: division by zero"),
        (
            "query_to_xml('SELECT 2 AS b; DELETE FROM s.t', true, false, '')",
            "ERROR: DELETE is not allowed in a non-volatile function",
        ),
        (
            "query_to_xmlschema('SELECT 1 AS a; SELECT 2 AS b', true, false, '')",
            "ERROR: cannot open multi-query plan as cursor",
        ),
        (
            "query_to_xml_and_xmlschema('SELECT 1 AS a; SELECT 2 AS b', true, false, '')",
            "ERROR: cannot open multi-query plan as cursor",
        ),
        ("query_to_xml(NULL, true, false, '')", "NULL"),
        ("query_to_xml('SELECT 1', true, false, NULL)", "NULL"),
        ("query_to_xmlschema('SELECT id FROM s.t WHERE false', true, false, '')", unsupported),
        ("query_to_xml_and_xmlschema('SELECT FROM s.t', true, false, '')", unsupported),
        ("query_to_xmlschema('SELEC 1', true, false, '')", "ERROR: syntax error at or near \"SELEC\""),
        ("table_to_xml('s.t', true, false, '')", unsupported),
        ("table_to_xmlschema('s.t', true, false, '')", unsupported),
        ("table_to_xml_and_xmlschema('s.t', true, false, '')", unsupported),
        (
            "table_to_xml('s.nope', true, false, '')",
            "ERROR: relation \"s.nope\" does not exist, among PostgreSQL 19's built-in objects and the \
             file's own",
        ),
        ("schema_to_xml('s', true, false, '')", unsupported),
        ("schema_to_xmlschema('pg_catalog', true, false, '')", unsupported),
        ("schema_to_xml_and_xmlschema('s', true, false, '')", unsupported),
        ("schema_to_xml('nope', true, false, '')", "ERROR: schema \"nope\" does not exist"),
        ("database_to_xml(true, false, '')", unsupported),
        ("database_to_xmlschema(true, false, '')", unsupported),
        ("database_to_xml_and_xmlschema(true, false, NULL)", "NULL"),
    ] {
        assert_eq!(answer(&mut snail, expr, 1), theirs, "{expr}");
    }
    let e = snail
        .ask("SELECT table_to_xml('s.t', true, false, '')", None)
        .unwrap_err();
    assert_eq!(e.sqlstate(), Some("0A000"));
    assert_eq!(
        e.to_string(),
        "unsupported XML feature\nDETAIL:  This functionality requires the server to be built with \
         libxml support."
    );
}

#[test]
fn a_geometric_type_s_name_over_a_value_no_cast_takes_is_no_function() {
    // 18.6's answers (W504, 2026-12-17): a call of one argument by a geometric type's name is a
    // cast only from a string or a geometric type pg_cast holds; any other refused before any row,
    // a NULL among them.
    let none = |f: &str| {
        let e = format!("ERROR: function {f} does not exist");
        [e.clone(), e.clone(), e]
    };
    let cases: Vec<(&str, [String; 3])> = vec![
        ("point(n::float8)", none("point(double precision)")),
        ("point(NULL::float8)", none("point(double precision)")),
        ("point(n)", none("point(integer)")),
        ("box(n::float8)", none("box(double precision)")),
        ("circle(NULL::numeric)", none("circle(numeric)")),
        ("point(pa)", none("point(path)")),
        ("path(b)", none("path(box)")),
        ("point(i)", none("point(inet)")),
        ("point(b)", ["(2,3)", "(0,0)", "NULL"].map(String::from)),
        ("point(t::text)", ["(7,9)", "(4294967295,65535)", "NULL"].map(String::from)),
        ("lseg(b)", ["[(3,4),(1,2)]", "[(0,0),(0,0)]", "NULL"].map(String::from)),
        ("box(p)", ["(1,2),(1,2)", "(1,2),(1,2)", "NULL"].map(String::from)),
        ("point(sg)", ["(1.5,2)", "(1,3)", "NULL"].map(String::from)),
        ("box(NULL)", ["NULL", "NULL", "NULL"].map(String::from)),
    ];
    let cases: Vec<(&str, [&str; 3])> = cases
        .iter()
        .map(|(e, w)| (*e, [w[0].as_str(), w[1].as_str(), w[2].as_str()]))
        .collect();
    check("rest-geo-casts", &cases);
}
