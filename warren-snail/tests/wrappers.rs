//! CREATE FOREIGN DATA WRAPPER, CREATE SERVER and CREATE USER MAPPING as catalog objects: a wrapper
//! with neither handler nor validator, a server over it and a user mapping on the server,
//! made, given options, renamed, commented and dropped as 18.6 takes each, kept as the file opens
//! again; a handler or a validator refused by name, being a function written in C.
//! A snail holds its wrappers as its own: a round of several shows each one's, and a statement
//! naming a name two of them hold is refused by name as unresolved.
//! Every expected row, notice and code was given by 18.6 after the same statements.
#![cfg(feature = "standalone")]

mod weather;

use warren_snail::catalog::Catalog;
use warren_snail::read::{Snail, Snails};
use weather::tmp;

/// A snail of release 18 written from a DDL, holding no rows.
fn written(name: &str, ddl: &str) -> std::path::PathBuf {
    let path = tmp(&format!("wrappers-{name}.snail"));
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

const DDL: &str = "CREATE SCHEMA s; CREATE TABLE s.t (a int);";

const ROWS: &str = "SELECT fdwname, fdwhandler, fdwvalidator, fdwoptions, \
     oid > 16383 FROM pg_foreign_data_wrapper ORDER BY fdwname";

#[test]
fn a_foreign_data_wrapper_is_made_altered_commented_and_dropped_as_18_6_takes_it() {
    let path = written("made", DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    for sql in [
        "CREATE FOREIGN DATA WRAPPER w1",
        "CREATE FOREIGN DATA WRAPPER w2 OPTIONS (a '1', b 'two')",
        "CREATE FOREIGN DATA WRAPPER w3 NO HANDLER NO VALIDATOR",
        "CREATE FOREIGN DATA WRAPPER w4 OPTIONS (\"A b\" 'x', c '')",
        "CREATE FOREIGN DATA WRAPPER \"W 5\"",
    ] {
        assert_eq!(noticed(&mut w, sql), Vec::<String>::new(), "{sql}");
    }
    assert_eq!(
        rows(&mut w, ROWS),
        [
            "W 5|0|0||t",
            "w1|0|0||t",
            "w2|0|0|{a=1,b=two}|t",
            "w3|0|0||t",
            "w4|0|0|{\"A b=x\",c=}|t",
        ]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT foreign_data_wrapper_name, library_name, foreign_data_wrapper_language \
             FROM information_schema.foreign_data_wrappers ORDER BY 1"
        ),
        ["W 5||c", "w1||c", "w2||c", "w3||c", "w4||c"]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT foreign_data_wrapper_name, option_name, option_value \
             FROM information_schema.foreign_data_wrapper_options ORDER BY 1, 2"
        ),
        ["w2|a|1", "w2|b|two", "w4|A b|x", "w4|c|"]
    );
    rows(&mut w, "COMMENT ON FOREIGN DATA WRAPPER w1 IS 'the first'");
    assert_eq!(
        rows(
            &mut w,
            "SELECT d.description, obj_description(w.oid, 'pg_foreign_data_wrapper') \
             FROM pg_description d JOIN pg_foreign_data_wrapper w ON w.oid = d.objoid \
             AND d.classoid = 'pg_foreign_data_wrapper'::regclass"
        ),
        ["the first|the first"]
    );
    rows(&mut w, "ALTER FOREIGN DATA WRAPPER w2 OPTIONS (SET a '3', DROP b, ADD c 'x')");
    rows(&mut w, "ALTER FOREIGN DATA WRAPPER w4 OPTIONS (SET c '2', DROP c)");
    let before = rows(&mut w, "SELECT oid FROM pg_foreign_data_wrapper WHERE fdwname = 'w1'");
    rows(&mut w, "ALTER FOREIGN DATA WRAPPER w1 RENAME TO w9");
    assert_eq!(rows(&mut w, "SELECT oid FROM pg_foreign_data_wrapper WHERE fdwname = 'w9'"), before);
    assert_eq!(noticed(&mut w, "ALTER FOREIGN DATA WRAPPER w9 NO VALIDATOR"), Vec::<String>::new());
    assert_eq!(
        noticed(&mut w, "ALTER FOREIGN DATA WRAPPER w9 NO HANDLER"),
        ["WARNING:  changing the foreign-data wrapper handler can change behavior of existing foreign tables"]
    );
    assert_eq!(
        noticed(&mut w, "DROP FOREIGN DATA WRAPPER IF EXISTS nosuch"),
        ["NOTICE:  foreign-data wrapper \"nosuch\" does not exist, skipping"]
    );
    rows(&mut w, "DROP FOREIGN DATA WRAPPER w3, \"W 5\" RESTRICT");
    drop(w);
    // The file opened again reads its kept statements to the same wrappers.
    let mut w = Snail::open_writing(&path).unwrap();
    assert_eq!(
        rows(&mut w, ROWS),
        ["w2|0|0|{a=3,c=x}|t", "w4|0|0|{\"A b=x\"}|t", "w9|0|0||t"]
    );
    assert_eq!(
        rows(&mut w, "SELECT count(*) FROM pg_description WHERE classoid = 2328"),
        ["1"]
    );
    rows(&mut w, "DROP FOREIGN DATA WRAPPER w9 CASCADE");
    assert_eq!(
        rows(&mut w, "SELECT count(*) FROM pg_description WHERE classoid = 2328"),
        ["0"]
    );
}

#[test]
fn a_foreign_data_wrapper_is_refused_as_18_6_refuses_it() {
    let path = written("refused", DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "CREATE FOREIGN DATA WRAPPER w1 OPTIONS (a '1')");
    rows(&mut w, "CREATE FOREIGN DATA WRAPPER w3");
    for (sql, code, words) in [
        ("CREATE FOREIGN DATA WRAPPER w1", "42710", "foreign-data wrapper \"w1\" already exists"),
        ("CREATE FOREIGN DATA WRAPPER w2 OPTIONS (a '1', a '2')", "42710", "option \"a\" provided more than once"),
        ("ALTER FOREIGN DATA WRAPPER w1 OPTIONS (DROP nosuch)", "42704", "option \"nosuch\" not found"),
        ("ALTER FOREIGN DATA WRAPPER w1 OPTIONS (ADD a '9')", "42710", "option \"a\" provided more than once"),
        ("ALTER FOREIGN DATA WRAPPER w1 OPTIONS (a '9')", "42710", "option \"a\" provided more than once"),
        ("ALTER FOREIGN DATA WRAPPER w1 OPTIONS (SET z '9')", "42704", "option \"z\" not found"),
        ("ALTER FOREIGN DATA WRAPPER nosuch OPTIONS (ADD a '9')", "42704", "foreign-data wrapper \"nosuch\" does not exist"),
        ("ALTER FOREIGN DATA WRAPPER w1", "42601", "syntax error at end of input"),
        ("ALTER FOREIGN DATA WRAPPER w1 NO HANDLER HANDLER x", "42601", "conflicting or redundant options"),
        ("ALTER FOREIGN DATA WRAPPER w1 NO VALIDATOR NO VALIDATOR", "42601", "conflicting or redundant options"),
        ("CREATE FOREIGN DATA WRAPPER w2 NO HANDLER NO HANDLER", "42601", "conflicting or redundant options"),
        ("CREATE FOREIGN DATA WRAPPER w2 OPTIONS (a '1') NO HANDLER", "42601", "syntax error at or near \"NO\""),
        ("CREATE FOREIGN DATA WRAPPER IF NOT EXISTS w1", "42601", "syntax error at or near \"NOT\""),
        ("ALTER FOREIGN DATA WRAPPER w1 RENAME TO w3", "42710", "foreign-data wrapper \"w3\" already exists"),
        ("COMMENT ON FOREIGN DATA WRAPPER nosuch IS 'x'", "42704", "foreign-data wrapper \"nosuch\" does not exist"),
        ("DROP FOREIGN DATA WRAPPER w1, nosuch", "42704", "foreign-data wrapper \"nosuch\" does not exist"),
        ("DROP FOREIGN DATA WRAPPER nosuch", "42704", "foreign-data wrapper \"nosuch\" does not exist"),
    ] {
        assert_eq!(refused(&mut w, sql), (Some(code), words.to_string()), "{sql}");
    }
    // A handler and a validator are functions written in C, refused by name where 18.6 runs them.
    for sql in [
        "CREATE FOREIGN DATA WRAPPER w4 VALIDATOR postgresql_fdw_validator",
        "CREATE FOREIGN DATA WRAPPER w5 HANDLER nosuch",
        "ALTER FOREIGN DATA WRAPPER w1 VALIDATOR postgresql_fdw_validator",
        "ALTER FOREIGN DATA WRAPPER w1 HANDLER h",
    ] {
        let (_, e) = refused(&mut w, sql);
        assert!(e.contains("is a function written in C, which a snail does not run"), "{sql}: {e}");
    }
    let (_, e) = refused(&mut w, "ALTER FOREIGN DATA WRAPPER w1 OWNER TO CURRENT_USER");
    assert!(e.contains("OWNER TO is not read"), "{e}");
    assert_eq!(
        rows(&mut w, "SELECT fdwname, fdwoptions FROM pg_foreign_data_wrapper ORDER BY 1"),
        ["w1|{a=1}", "w3|"]
    );
}

/// A statement's answer in a round of several snails.
fn round_rows(r: &mut Snails, sql: &str) -> Vec<String> {
    let done = r.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    done.answer.map(|b| joined(&*r, &b)).unwrap_or_default()
}

#[test]
fn each_snail_of_a_round_holds_its_own_wrappers_and_a_name_two_hold_is_unresolved() {
    let a = written("round-a", "CREATE SCHEMA a; CREATE TABLE a.t (x int);");
    let b = written("round-b", "CREATE SCHEMA b; CREATE TABLE b.t (x int);");
    for (p, o) in [(&a, "a"), (&b, "b")] {
        let mut w = Snail::open_writing(p).unwrap();
        rows(&mut w, &format!("CREATE FOREIGN DATA WRAPPER w OPTIONS (k '{o}')"));
    }
    let mut r = Snails::open_writing(&[a.as_path(), b.as_path()]).unwrap();
    let shown = "SELECT fdwname, fdwoptions FROM pg_foreign_data_wrapper ORDER BY 1, 2::text";
    assert_eq!(round_rows(&mut r, shown), ["w|{k=a}", "w|{k=b}"]);
    assert_eq!(
        round_rows(&mut r, "SELECT count(DISTINCT oid), min(oid) > 16383 FROM pg_foreign_data_wrapper"),
        ["2|t"]
    );
    for sql in [
        "ALTER FOREIGN DATA WRAPPER w OPTIONS (SET k 'c')",
        "ALTER FOREIGN DATA WRAPPER w RENAME TO v",
        "COMMENT ON FOREIGN DATA WRAPPER w IS 'x'",
        "DROP FOREIGN DATA WRAPPER w",
        "DROP FOREIGN DATA WRAPPER IF EXISTS w",
    ] {
        let e = r.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!(
            e.to_string(),
            "foreign-data wrapper \"w\" is unresolved: the snails of schemas \"a\" and \"b\" each \
             hold one of their own",
            "{sql}"
        );
    }
    assert_eq!(round_rows(&mut r, shown), ["w|{k=a}", "w|{k=b}"]);
    // A wrapper made is made on the snail whose schema the path finds first, and one name only
    // one snail holds reaches it.
    round_rows(&mut r, "SET search_path = b");
    round_rows(&mut r, "CREATE FOREIGN DATA WRAPPER v");
    round_rows(&mut r, "SET search_path = a, b");
    round_rows(&mut r, "ALTER FOREIGN DATA WRAPPER v OPTIONS (m '1')");
    round_rows(&mut r, "COMMENT ON FOREIGN DATA WRAPPER v IS 'v of b'");
    assert_eq!(
        round_rows(&mut r, "SELECT obj_description(oid, 'pg_foreign_data_wrapper') FROM pg_foreign_data_wrapper WHERE fdwname = 'v'"),
        ["v of b"]
    );
    round_rows(&mut r, "CREATE FOREIGN DATA WRAPPER u");
    let e = r.execute("DROP FOREIGN DATA WRAPPER u, v").err().unwrap();
    assert_eq!(
        e.to_string(),
        "DROP FOREIGN DATA WRAPPER is refused: it names objects of 2 snails, and a statement \
         writes its own snail alone"
    );
    drop(r);
    // Each file alone holds its own, as made.
    let mut w = Snail::open_writing(&a).unwrap();
    assert_eq!(rows(&mut w, shown), ["u|", "w|{k=a}"]);
    let mut w = Snail::open_writing(&b).unwrap();
    assert_eq!(rows(&mut w, shown), ["v|{m=1}", "w|{k=b}"]);
}

#[test]
fn each_snail_of_a_round_holds_its_own_servers_and_user_mappings_and_a_name_two_hold_is_unresolved() {
    let a = written("round-servers-a", "CREATE SCHEMA a; CREATE TABLE a.t (x int);");
    let b = written("round-servers-b", "CREATE SCHEMA b; CREATE TABLE b.t (x int);");
    for (p, o) in [(&a, "a"), (&b, "b")] {
        let mut w = Snail::open_writing(p).unwrap();
        rows(&mut w, &format!("CREATE FOREIGN DATA WRAPPER w{o}"));
        rows(&mut w, &format!("CREATE SERVER s FOREIGN DATA WRAPPER w{o} OPTIONS (k '{o}')"));
        rows(&mut w, &format!("CREATE USER MAPPING FOR PUBLIC SERVER s OPTIONS (u '{o}')"));
    }
    let mut r = Snails::open_writing(&[a.as_path(), b.as_path()]).unwrap();
    let servers = "SELECT srvname, f.fdwname, srvoptions FROM pg_foreign_server s \
                   JOIN pg_foreign_data_wrapper f ON f.oid = srvfdw ORDER BY 2";
    let mappings = "SELECT s.srvoptions, m.umuser, m.umoptions FROM pg_user_mapping m \
                    JOIN pg_foreign_server s ON s.oid = m.umserver ORDER BY 3::text";
    assert_eq!(round_rows(&mut r, servers), ["s|wa|{k=a}", "s|wb|{k=b}"]);
    assert_eq!(round_rows(&mut r, mappings), ["{k=a}|0|{u=a}", "{k=b}|0|{u=b}"]);
    assert_eq!(
        round_rows(
            &mut r,
            "SELECT (SELECT count(DISTINCT oid) FROM pg_foreign_server), \
             (SELECT count(DISTINCT oid) FROM pg_user_mapping), \
             (SELECT min(oid) > 16383 FROM pg_user_mapping)"
        ),
        ["2|2|t"]
    );
    assert_eq!(
        round_rows(&mut r, "SELECT srvname, umuser FROM pg_user_mappings ORDER BY srvid"),
        ["s|0", "s|0"]
    );
    for sql in [
        "ALTER SERVER s OPTIONS (SET k 'c')",
        "ALTER SERVER s RENAME TO t",
        "COMMENT ON SERVER s IS 'x'",
        "DROP SERVER s CASCADE",
        "DROP SERVER IF EXISTS s",
        "CREATE USER MAPPING FOR pg_monitor SERVER s",
        "ALTER USER MAPPING FOR PUBLIC SERVER s OPTIONS (SET u 'c')",
        "DROP USER MAPPING FOR PUBLIC SERVER s",
    ] {
        let e = r.execute(sql).err().unwrap_or_else(|| panic!("{sql} was taken"));
        assert_eq!(
            e.to_string(),
            "server \"s\" is unresolved: the snails of schemas \"a\" and \"b\" each hold one of \
             their own",
            "{sql}"
        );
    }
    assert_eq!(round_rows(&mut r, servers), ["s|wa|{k=a}", "s|wb|{k=b}"]);
    assert_eq!(round_rows(&mut r, mappings), ["{k=a}|0|{u=a}", "{k=b}|0|{u=b}"]);
    // A server made over a wrapper one snail holds is made on that snail, and a name only one
    // snail holds reaches it, its mappings with it.
    round_rows(&mut r, "CREATE SERVER v FOREIGN DATA WRAPPER wb");
    round_rows(&mut r, "CREATE USER MAPPING FOR pg_monitor SERVER v OPTIONS (u 'v')");
    round_rows(&mut r, "ALTER SERVER v OPTIONS (m '1')");
    round_rows(&mut r, "COMMENT ON SERVER v IS 'v of b'");
    assert_eq!(
        round_rows(
            &mut r,
            "SELECT srvname, srvoptions, obj_description(oid, 'pg_foreign_server') \
             FROM pg_foreign_server WHERE srvname = 'v'"
        ),
        ["v|{m=1}|v of b"]
    );
    round_rows(&mut r, "CREATE SERVER u FOREIGN DATA WRAPPER wa");
    let e = r.execute("DROP SERVER u, v CASCADE").err().unwrap();
    assert_eq!(
        e.to_string(),
        "DROP SERVER is refused: it names objects of 2 snails, and a statement writes its own \
         snail alone"
    );
    drop(r);
    // Each file alone holds its own, as made.
    let alone = "SELECT srvname, srvoptions, (SELECT count(*) FROM pg_user_mapping m \
                 WHERE m.umserver = s.oid) FROM pg_foreign_server s ORDER BY 1";
    let mut w = Snail::open_writing(&a).unwrap();
    assert_eq!(rows(&mut w, alone), ["s|{k=a}|1", "u||0"]);
    let mut w = Snail::open_writing(&b).unwrap();
    assert_eq!(rows(&mut w, alone), ["s|{k=b}|1", "v|{m=1}|1"]);
}

#[test]
fn a_server_and_a_user_mapping_are_made_altered_commented_and_dropped_as_18_6_takes_them() {
    let path = written("servers", DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "CREATE FOREIGN DATA WRAPPER w1");
    rows(&mut w, "CREATE FOREIGN DATA WRAPPER w2 OPTIONS (a '1')");
    rows(&mut w, "CREATE SERVER s1 FOREIGN DATA WRAPPER w1");
    rows(
        &mut w,
        "CREATE SERVER s2 TYPE 'oracle' VERSION '8.1' FOREIGN DATA WRAPPER w1 OPTIONS (host 'x', \"A b\" '')",
    );
    assert_eq!(
        noticed(&mut w, "CREATE SERVER IF NOT EXISTS s1 FOREIGN DATA WRAPPER w1"),
        ["NOTICE:  server \"s1\" already exists, skipping"]
    );
    rows(&mut w, "CREATE SERVER s3 VERSION NULL FOREIGN DATA WRAPPER w2");
    let servers = "SELECT srvname, f.fdwname, srvtype, srvversion, srvoptions, s.oid > 16383 \
                   FROM pg_foreign_server s JOIN pg_foreign_data_wrapper f ON f.oid = srvfdw ORDER BY 1";
    assert_eq!(
        rows(&mut w, servers),
        ["s1|w1||||t", "s2|w1|oracle|8.1|{host=x,\"A b=\"}|t", "s3|w2||||t"]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT foreign_server_name, option_name, option_value FROM \
             information_schema.foreign_server_options ORDER BY 2"
        ),
        ["s2|A b|", "s2|host|x"]
    );
    rows(&mut w, "ALTER SERVER s2 VERSION '9'");
    rows(&mut w, "ALTER SERVER s2 VERSION NULL");
    rows(&mut w, "ALTER SERVER s2 OPTIONS (SET host 'y', DROP \"A b\", ADD p '5')");
    rows(&mut w, "ALTER SERVER s2 RENAME TO s5");
    rows(&mut w, "COMMENT ON SERVER s5 IS 'five'");
    assert_eq!(
        rows(
            &mut w,
            "SELECT srvname, srvversion, srvoptions, obj_description(oid, 'pg_foreign_server') \
             FROM pg_foreign_server ORDER BY 1"
        ),
        ["s1|||", "s3|||", "s5||{host=y,p=5}|five"]
    );
    // Each server depends on its wrapper.
    assert_eq!(
        rows(
            &mut w,
            "SELECT s.srvname, refclassid::regclass, deptype FROM pg_depend d \
             JOIN pg_foreign_server s ON s.oid = d.objid AND d.refobjid = s.srvfdw \
             WHERE classid = 'pg_foreign_server'::regclass ORDER BY 1"
        ),
        ["s1|pg_foreign_data_wrapper|n", "s3|pg_foreign_data_wrapper|n", "s5|pg_foreign_data_wrapper|n"]
    );
    rows(&mut w, "CREATE USER MAPPING FOR PUBLIC SERVER s1");
    rows(&mut w, "CREATE USER MAPPING FOR pg_monitor SERVER s1 OPTIONS (\"user\" 'bob', password 'x')");
    rows(&mut w, "CREATE USER MAPPING FOR pg_monitor SERVER s5");
    assert_eq!(
        noticed(&mut w, "CREATE USER MAPPING IF NOT EXISTS FOR \"public\" SERVER s1"),
        ["NOTICE:  user mapping for \"public\" already exists for server \"s1\", skipping"]
    );
    rows(&mut w, "ALTER USER MAPPING FOR PUBLIC SERVER s1 OPTIONS (ADD q '1')");
    let mappings = "SELECT s.srvname, umuser = 0, umoptions, u.oid > 16383 FROM pg_user_mapping u \
                    JOIN pg_foreign_server s ON s.oid = umserver ORDER BY 1, 2, 3::text";
    assert_eq!(
        rows(&mut w, mappings),
        ["s1|f|{user=bob,password=x}|t", "s1|t|{q=1}|t", "s5|f||t"]
    );
    // The view answers as 18.6 answers the server's owner, who made it: the role a mapping is
    // for by its name, PUBLIC's as `public`, and every mapping's options.
    assert_eq!(
        rows(&mut w, "SELECT srvname, umuser, usename, umoptions, umid > 16383 FROM pg_user_mappings ORDER BY 1, 2"),
        ["s1|0|public|{q=1}|t", "s1|3373|pg_monitor|{user=bob,password=x}|t", "s5|3373|pg_monitor||t"]
    );
    assert_eq!(
        rows(&mut w, "SELECT count(*) FROM pg_user_mappings WHERE usename = 'public' AND umoptions IS NOT NULL"),
        ["1"]
    );
    assert_eq!(
        noticed(&mut w, "DROP USER MAPPING IF EXISTS FOR PUBLIC SERVER s5"),
        ["NOTICE:  user mapping for \"public\" does not exist for server \"s5\", skipping"]
    );
    assert_eq!(
        noticed(&mut w, "DROP USER MAPPING IF EXISTS FOR PUBLIC SERVER s9"),
        ["NOTICE:  server \"s9\" does not exist, skipping"]
    );
    assert_eq!(
        noticed(&mut w, "DROP USER MAPPING IF EXISTS FOR nobody SERVER s1"),
        ["NOTICE:  role \"nobody\" does not exist, skipping"]
    );
    assert_eq!(
        refused(&mut w, "DROP SERVER s1"),
        (
            Some("2BP01"),
            "cannot drop server s1 because other objects depend on it\nDETAIL:  user mapping for public on \
             server s1 depends on server s1\nuser mapping for pg_monitor on server s1 depends on \
             server s1\nHINT:  Use DROP ... CASCADE to drop the dependent objects too."
                .to_string()
        )
    );
    assert_eq!(
        refused(&mut w, "DROP FOREIGN DATA WRAPPER w1"),
        (
            Some("2BP01"),
            "cannot drop foreign-data wrapper w1 because other objects depend on it\nDETAIL:  server s1 \
             depends on foreign-data wrapper w1\nuser mapping for public on server s1 depends on \
             server s1\nuser mapping for pg_monitor on server s1 depends on server s1\nserver s5 \
             depends on foreign-data wrapper w1\nuser mapping for pg_monitor on server s5 depends \
             on server s5\nHINT:  Use DROP ... CASCADE to drop the dependent objects too."
                .to_string()
        )
    );
    assert_eq!(
        noticed(&mut w, "DROP SERVER IF EXISTS s9"),
        ["NOTICE:  server \"s9\" does not exist, skipping"]
    );
    rows(&mut w, "DROP SERVER s3");
    drop(w);
    // Kept as the file opens again.
    let mut w = Snail::open_writing(&path).unwrap();
    assert_eq!(rows(&mut w, mappings), ["s1|f|{user=bob,password=x}|t", "s1|t|{q=1}|t", "s5|f||t"]);
    assert_eq!(
        noticed(&mut w, "DROP FOREIGN DATA WRAPPER w1 CASCADE"),
        ["NOTICE:  drop cascades to 5 other objects\nDETAIL:  drop cascades to server s1\ndrop cascades to \
          user mapping for public on server s1\ndrop cascades to user mapping for pg_monitor on \
          server s1\ndrop cascades to server s5\ndrop cascades to user mapping for pg_monitor on \
          server s5"]
    );
    assert_eq!(rows(&mut w, "SELECT count(*) FROM pg_foreign_server"), ["0"]);
    assert_eq!(rows(&mut w, "SELECT count(*) FROM pg_user_mapping"), ["0"]);
}

#[test]
fn a_server_and_a_user_mapping_are_refused_as_18_6_refuses_them() {
    let path = written("servers-refused", DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "CREATE FOREIGN DATA WRAPPER w1");
    rows(&mut w, "CREATE SERVER s1 FOREIGN DATA WRAPPER w1 OPTIONS (p '1')");
    rows(&mut w, "CREATE SERVER s2 FOREIGN DATA WRAPPER w1");
    rows(&mut w, "CREATE USER MAPPING FOR PUBLIC SERVER s1");
    let cases: &[(&str, &str, &str)] = &[
        ("CREATE SERVER s1 FOREIGN DATA WRAPPER w1", "42710", "server \"s1\" already exists"),
        ("CREATE SERVER s3 FOREIGN DATA WRAPPER w9", "42704", "foreign-data wrapper \"w9\" does not exist"),
        ("CREATE SERVER s4 FOREIGN DATA WRAPPER w1 OPTIONS (a '1', a '2')", "42710", "option \"a\" provided more than once"),
        ("ALTER SERVER s1 OPTIONS (DROP zz)", "42704", "option \"zz\" not found"),
        ("ALTER SERVER s1", "42601", "syntax error at end of input"),
        ("ALTER SERVER s1 VERSION '1' OPTIONS (p '6')", "42710", "option \"p\" provided more than once"),
        ("ALTER SERVER s9 VERSION '1'", "42704", "server \"s9\" does not exist"),
        ("ALTER SERVER s2 RENAME TO s1", "42710", "server \"s1\" already exists"),
        ("COMMENT ON SERVER s9 IS 'x'", "42704", "server \"s9\" does not exist"),
        ("DROP SERVER s9, s2", "42704", "server \"s9\" does not exist"),
        ("CREATE USER MAPPING FOR PUBLIC SERVER s1", "42710", "user mapping for \"public\" already exists for server \"s1\""),
        ("CREATE USER MAPPING FOR PUBLIC SERVER s9", "42704", "server \"s9\" does not exist"),
        ("CREATE USER MAPPING FOR nobody_role SERVER s1", "42704", "role \"nobody_role\" does not exist"),
        ("ALTER USER MAPPING FOR PUBLIC SERVER s1 OPTIONS (ADD q '1', ADD q '2')", "42710", "option \"q\" provided more than once"),
        ("ALTER USER MAPPING FOR PUBLIC SERVER s2 OPTIONS (ADD q '1')", "42704", "user mapping for \"public\" does not exist for server \"s2\""),
        ("ALTER USER MAPPING FOR PUBLIC SERVER s1", "42601", "syntax error at end of input"),
        ("DROP USER MAPPING FOR PUBLIC SERVER s2", "42704", "user mapping for \"public\" does not exist for server \"s2\""),
        ("DROP USER MAPPING FOR nobody SERVER s1", "42704", "role \"nobody\" does not exist"),
    ];
    for (sql, code, words) in cases {
        assert_eq!(refused(&mut w, sql), (Some(*code), words.to_string()), "{sql}");
    }
    // The session's own role, a server's owner and a foreign table, refused by name.
    for sql in [
        "CREATE USER MAPPING FOR CURRENT_USER SERVER s1",
        "CREATE USER MAPPING FOR USER SERVER s1",
        "DROP USER MAPPING FOR SESSION_USER SERVER s1",
        "ALTER SERVER s1 OWNER TO CURRENT_USER",
        "CREATE FOREIGN TABLE s.f (a int) SERVER s1",
    ] {
        let (_, words) = refused(&mut w, sql);
        assert!(words.contains("is refused") || words.contains("is not read"), "{sql}: {words}");
    }
    assert_eq!(rows(&mut w, "SELECT count(*) FROM pg_user_mapping"), ["1"]);
}
