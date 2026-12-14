//! CREATE, ALTER and DROP TEXT SEARCH CONFIGURATION: a configuration copied from another or made
//! over the default parser, its token types mapped, altered, replaced and dropped, renamed,
//! commented and dropped as 18.6 takes each, read by the functions of text search, kept as the
//! file opens again.
//! Every expected row, notice and code was given by 18.6 after the same statements.
#![cfg(feature = "standalone")]

mod weather;

use warren_snail::catalog::Catalog;
use warren_snail::read::Snail;
use weather::tmp;

/// A snail of release 18 written from a DDL, holding no rows.
fn written(name: &str, ddl: &str) -> std::path::PathBuf {
    written_at(name, ddl, 18)
}

/// A snail of `ddl` written as the file of a release.
fn written_at(name: &str, ddl: &str, release: u8) -> std::path::PathBuf {
    let path = tmp(&format!("tsconfigs-{name}.snail"));
    let catalog = Catalog::parse(ddl).unwrap_or_else(|e| panic!("{e}"));
    warren_snail::write::write_released(&path, &catalog, &[], &[], weather::span(), release).unwrap();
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

const DDL: &str = "CREATE SCHEMA s; CREATE TABLE s.d (id int, body text);";

const BODIES: &str = "SELECT to_tsvector('s.c1', body) FROM s.d ORDER BY id";

#[test]
fn a_text_search_configuration_is_made_mapped_renamed_commented_and_dropped_as_18_6_takes_it() {
    let path = written("made", DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "INSERT INTO s.d VALUES (1, 'The quick brown foxes jumped'), (2, 'Running dogs 42')");
    rows(&mut w, "CREATE TEXT SEARCH CONFIGURATION s.c1 (COPY = english)");
    rows(&mut w, "CREATE TEXT SEARCH CONFIGURATION s.c2 (PARSER = default)");
    assert_eq!(
        rows(
            &mut w,
            "SELECT cfgname, cfgnamespace::regnamespace, cfgparser::regproc FROM pg_ts_config \
             WHERE cfgnamespace = 's'::regnamespace ORDER BY 1"
        ),
        ["c1|s|3722", "c2|s|3722"]
    );
    assert_eq!(
        rows(&mut w, "SELECT count(*) FROM pg_ts_config_map WHERE mapcfg = 's.c1'::regconfig"),
        ["19"]
    );
    assert_eq!(
        rows(&mut w, "SELECT count(*) FROM pg_ts_config_map WHERE mapcfg = 's.c2'::regconfig"),
        ["0"]
    );
    let stems = ["'brown':3 'fox':4 'jump':5 'quick':2", "'42':3 'dog':2 'run':1"];
    assert_eq!(rows(&mut w, BODIES), stems);
    let c2 = "SELECT to_tsvector('s.c2', body) FROM s.d ORDER BY id";
    assert_eq!(rows(&mut w, c2), ["", ""]);
    rows(&mut w, "ALTER TEXT SEARCH CONFIGURATION s.c2 ADD MAPPING FOR asciiword, word WITH simple");
    assert_eq!(
        rows(&mut w, c2),
        ["'brown':3 'foxes':4 'jumped':5 'quick':2 'the':1", "'dogs':2 'running':1"]
    );
    rows(&mut w, "ALTER TEXT SEARCH CONFIGURATION s.c1 ALTER MAPPING FOR asciiword WITH simple");
    assert_eq!(
        rows(&mut w, BODIES),
        ["'brown':3 'foxes':4 'jumped':5 'quick':2 'the':1", "'42':3 'dogs':2 'running':1"]
    );
    rows(&mut w, "ALTER TEXT SEARCH CONFIGURATION s.c1 ALTER MAPPING REPLACE simple WITH english_stem");
    assert_eq!(rows(&mut w, BODIES), stems);
    rows(&mut w, "ALTER TEXT SEARCH CONFIGURATION s.c1 DROP MAPPING FOR int");
    assert_eq!(rows(&mut w, BODIES), stems);
    assert_eq!(
        noticed(&mut w, "ALTER TEXT SEARCH CONFIGURATION s.c1 DROP MAPPING IF EXISTS FOR int"),
        ["NOTICE:  mapping for token type \"int\" does not exist, skipping"]
    );
    rows(&mut w, "ALTER TEXT SEARCH CONFIGURATION s.c1 RENAME TO c3");
    assert_eq!(rows(&mut w, "SELECT to_tsvector('s.c3', 'Foxes')"), ["'fox':1"]);
    rows(&mut w, "COMMENT ON TEXT SEARCH CONFIGURATION s.c3 IS 'three'");
    assert_eq!(
        rows(&mut w, "SELECT obj_description('s.c3'::regconfig, 'pg_ts_config')"),
        ["three"]
    );
    assert_eq!(
        rows(&mut w, "SELECT 's.c3'::regconfig::oid > 16384, 's.c3'::regconfig"),
        ["t|s.c3"]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT classid::regclass, refclassid::regclass, deptype FROM pg_depend \
             WHERE objid = 's.c3'::regconfig ORDER BY 1, 2"
        ),
        ["pg_ts_config|pg_namespace|n", "pg_ts_config|pg_ts_dict|n"]
    );
    // The search path finds a configuration named alone.
    rows(&mut w, "SET search_path = s");
    assert_eq!(
        rows(&mut w, "SELECT 'c3'::regconfig, to_tsvector('c3', 'Foxes'), 'c3'::regconfig::oid = 's.c3'::regconfig::oid"),
        ["c3|'fox':1|t"]
    );
    rows(&mut w, "RESET search_path");
    drop(w);
    // Kept as the file opens again.
    let mut w = Snail::open_writing(&path).unwrap();
    assert_eq!(rows(&mut w, "SELECT to_tsvector('s.c3', body) FROM s.d ORDER BY id"), stems);
    assert_eq!(
        rows(
            &mut w,
            "SELECT cfgname, obj_description(oid, 'pg_ts_config') FROM pg_ts_config \
             WHERE cfgnamespace = 's'::regnamespace ORDER BY 1"
        ),
        ["c2|", "c3|three"]
    );
    assert_eq!(
        refused(&mut w, "DROP TEXT SEARCH CONFIGURATION s.c2, s.nope"),
        (Some("42704"), "text search configuration \"s.nope\" does not exist".to_string())
    );
    assert_eq!(
        noticed(&mut w, "DROP TEXT SEARCH CONFIGURATION IF EXISTS s.nope"),
        ["NOTICE:  text search configuration \"s.nope\" does not exist, skipping"]
    );
    // An index reading a configuration depends on it.
    rows(&mut w, "CREATE INDEX ON s.d USING gin (to_tsvector('s.c3', body))");
    let (code, words) = refused(&mut w, "DROP TEXT SEARCH CONFIGURATION s.c3");
    assert_eq!(code, Some("2BP01"));
    assert!(
        words.starts_with(
            "cannot drop text search configuration s.c3 because other objects depend on it\nDETAIL:  \
             index s.d_to_tsvector_idx depends on text search configuration s.c3"
        ),
        "{words}"
    );
    assert_eq!(
        noticed(&mut w, "DROP TEXT SEARCH CONFIGURATION s.c3 CASCADE"),
        ["NOTICE:  drop cascades to index s.d_to_tsvector_idx"]
    );
    rows(&mut w, "DROP TEXT SEARCH CONFIGURATION s.c2");
    assert_eq!(
        rows(&mut w, "SELECT count(*) FROM pg_ts_config WHERE cfgnamespace = 's'::regnamespace"),
        ["0"]
    );
}

#[test]
fn a_text_search_configuration_copies_maps_and_refuses_as_18_6_does() {
    let path = written("copies", DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "CREATE TEXT SEARCH CONFIGURATION s.c1 (COPY = english)");
    rows(&mut w, "CREATE TEXT SEARCH CONFIGURATION s.c2 (PARSER = default)");
    rows(&mut w, "CREATE TEXT SEARCH CONFIGURATION s.c5 (PARSER = \"default\")");
    rows(&mut w, "CREATE TEXT SEARCH CONFIGURATION s.c6 (COPY = s.c1)");
    rows(&mut w, "CREATE TEXT SEARCH CONFIGURATION s.c7 (copy = pg_catalog.simple)");
    rows(&mut w, "CREATE TEXT SEARCH CONFIGURATION s.c9 (COPY = yiddish)");
    rows(&mut w, "ALTER TEXT SEARCH CONFIGURATION s.c2 ADD MAPPING FOR asciiword WITH simple, english_stem");
    rows(&mut w, "ALTER TEXT SEARCH CONFIGURATION s.c2 ALTER MAPPING FOR int WITH english_stem");
    rows(&mut w, "ALTER TEXT SEARCH CONFIGURATION s.c2 ALTER MAPPING REPLACE yiddish_stem WITH simple");
    rows(&mut w, "ALTER TEXT SEARCH CONFIGURATION s.c2 ALTER MAPPING FOR word REPLACE simple WITH english_stem");
    rows(&mut w, "ALTER TEXT SEARCH CONFIGURATION s.c2 ADD MAPPING FOR word WITH yiddish_stem");
    let mut expected = vec![
        "s.c2|asciiword|1|simple".to_string(),
        "s.c2|asciiword|2|english_stem".into(),
        "s.c2|word|1|yiddish_stem".into(),
        "s.c2|int|1|english_stem".into(),
    ];
    for alias in [
        "asciiword", "word", "numword", "email", "url", "host", "sfloat", "version", "hword_numpart",
        "hword_part", "hword_asciipart", "numhword", "asciihword", "hword", "url_path", "file",
        "float", "int", "uint",
    ] {
        expected.push(format!("s.c7|{alias}|1|simple"));
    }
    assert_eq!(
        rows(
            &mut w,
            "SELECT mapcfg::regconfig, t.alias, mapseqno, mapdict::regdictionary FROM pg_ts_config_map m \
             JOIN ts_token_type('default') t ON t.tokid = m.maptokentype \
             WHERE mapcfg IN ('s.c2'::regconfig, 's.c7'::regconfig) ORDER BY 1, m.maptokentype, 3"
        ),
        expected
    );
    assert_eq!(
        rows(&mut w, "SELECT count(*) FROM pg_ts_config_map WHERE mapcfg = 's.c6'::regconfig"),
        ["19"]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT classid::regclass, refclassid::regclass, deptype FROM pg_depend \
             WHERE objid = 's.c2'::regconfig ORDER BY 1, 2"
        ),
        ["pg_ts_config|pg_namespace|n", "pg_ts_config|pg_ts_dict|n", "pg_ts_config|pg_ts_dict|n"]
    );
    // The first dictionary of a type decides it, as each the snail reads takes every token.
    assert_eq!(rows(&mut w, "SELECT to_tsvector('s.c6', 'The Foxes')"), ["'fox':2"]);
    // A type no dictionary maps takes no position.
    assert_eq!(
        rows(&mut w, "SELECT to_tsvector('s.c2', 'The 42 Words'), to_tsvector('s.c2', 'די ווערטער Words')"),
        ["'the':1 'words':2|'words':3 'די':1 'װער':2"]
    );
    // A type named twice is dropped once; one dropped is refused after.
    rows(&mut w, "ALTER TEXT SEARCH CONFIGURATION s.c1 DROP MAPPING FOR email, int, email");
    assert_eq!(rows(&mut w, "SELECT to_tsvector('s.c1', 'a@b.com 7')"), ["'7':1"]);
    for (sql, alias) in [("FOR int", "int"), ("FOR email, int, email", "email")] {
        assert_eq!(
            refused(&mut w, &format!("ALTER TEXT SEARCH CONFIGURATION s.c1 DROP MAPPING {sql}")),
            (Some("42704"), format!("mapping for token type \"{alias}\" does not exist"))
        );
    }
    for (sql, code, words) in [
        (
            "CREATE TEXT SEARCH CONFIGURATION s.c8 (LOCALE = x)",
            "42601",
            "text search configuration parameter \"locale\" not recognized",
        ),
        ("CREATE TEXT SEARCH CONFIGURATION s.c8 (PARSER)", "42601", "parser requires a parameter"),
        (
            "CREATE TEXT SEARCH CONFIGURATION s.c8 (COPY = nosuch)",
            "42704",
            "text search configuration \"nosuch\" does not exist",
        ),
        (
            "CREATE TEXT SEARCH CONFIGURATION s.c8 (PARSER = nosuch)",
            "42704",
            "text search parser \"nosuch\" does not exist",
        ),
        (
            "CREATE TEXT SEARCH CONFIGURATION s.c8 (COPY = english, PARSER = default)",
            "42601",
            "cannot specify both PARSER and COPY options",
        ),
        ("CREATE TEXT SEARCH CONFIGURATION s.c8 ()", "42601", "syntax error at or near \")\""),
        (
            "ALTER TEXT SEARCH CONFIGURATION s.c1 ADD MAPPING FOR nosuch WITH simple",
            "22023",
            "token type \"nosuch\" does not exist",
        ),
        (
            "ALTER TEXT SEARCH CONFIGURATION s.c1 ADD MAPPING FOR asciiword WITH nosuch",
            "42704",
            "text search dictionary \"nosuch\" does not exist",
        ),
        (
            "ALTER TEXT SEARCH CONFIGURATION s.nope RENAME TO x",
            "42704",
            "text search configuration \"s.nope\" does not exist",
        ),
        (
            "COMMENT ON TEXT SEARCH CONFIGURATION s.nope IS 'x'",
            "42704",
            "text search configuration \"s.nope\" does not exist",
        ),
    ] {
        assert_eq!(refused(&mut w, sql), (Some(code), words.to_string()), "{sql}");
    }
    let (code, words) = refused(&mut w, "ALTER TEXT SEARCH CONFIGURATION s.c2 ADD MAPPING FOR asciiword WITH simple");
    assert_eq!(code, Some("23505"));
    assert!(words.starts_with("duplicate key value violates unique constraint \"pg_ts_config_map_index\""), "{words}");
    let (code, words) = refused(&mut w, "CREATE TEXT SEARCH CONFIGURATION s.c1 (COPY = english)");
    assert_eq!(code, Some("23505"));
    assert!(words.starts_with("duplicate key value violates unique constraint \"pg_ts_config_cfgname_index\""), "{words}");
    // A refusal changed nothing.
    assert_eq!(rows(&mut w, "SELECT to_tsvector('s.c1', 'a@b.com')"), [""]);
    let (_, words) = refused(&mut w, "ALTER TEXT SEARCH CONFIGURATION s.c1 SET SCHEMA public");
    assert!(words.ends_with("and its text search configurations lie in it"), "{words}");
}

#[test]
fn default_text_search_config_is_set_to_a_file_s_own_configuration_as_18_6_takes_it() {
    let path = written("setting", DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "INSERT INTO s.d VALUES (1, 'The Foxes Running')");
    rows(&mut w, "CREATE TEXT SEARCH CONFIGURATION s.c2 (COPY = english)");
    rows(&mut w, "CREATE TEXT SEARCH CONFIGURATION s.c3 (PARSER = default)");
    rows(&mut w, "ALTER TEXT SEARCH CONFIGURATION s.c3 ADD MAPPING FOR asciiword WITH simple");
    let show = "SHOW default_text_search_config";
    assert_eq!(rows(&mut w, show), ["pg_catalog.simple"]);
    rows(&mut w, "SET default_text_search_config = 's.c2'");
    assert_eq!(rows(&mut w, show), ["s.c2"]);
    assert_eq!(
        rows(
            &mut w,
            "SELECT to_tsvector('The Foxes Running'), get_current_ts_config(), \
             current_setting('default_text_search_config')"
        ),
        ["'fox':2 'run':3|s.c2|s.c2"]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT to_tsvector(body), plainto_tsquery('foxes'), to_tsquery('Foxes'), \
             body @@ 'foxes' FROM s.d"
        ),
        ["'fox':2 'run':3|'fox'|'fox'|t"]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT setting, source FROM pg_settings WHERE name = 'default_text_search_config'"
        ),
        ["s.c2|session"]
    );
    // A name is read as 18.6 reads it: unquoted parts in lower case, along the search path.
    rows(&mut w, "SET default_text_search_config = 'S.C3'");
    rows(&mut w, "SET default_text_search_config = '\"s\".\"c3\"'");
    assert_eq!(rows(&mut w, show), ["s.c3"]);
    assert_eq!(
        rows(&mut w, "SELECT to_tsvector('The Foxes Running')"),
        ["'foxes':2 'running':3 'the':1"]
    );
    let invalid = |v: &str| {
        (
            Some("22023"),
            format!("invalid value for parameter \"default_text_search_config\": \"{v}\""),
        )
    };
    assert_eq!(refused(&mut w, "SET default_text_search_config = c3"), invalid("c3"));
    rows(&mut w, "SET search_path = s");
    rows(&mut w, "SET default_text_search_config = c3");
    assert_eq!(rows(&mut w, show), ["s.c3"]);
    assert_eq!(rows(&mut w, "SELECT get_current_ts_config()"), ["c3"]);
    rows(&mut w, "RESET search_path");
    assert_eq!(rows(&mut w, "SELECT get_current_ts_config()"), ["s.c3"]);
    for v in ["s.nope", "pg_catalog.nope", "nope", ""] {
        assert_eq!(
            refused(&mut w, &format!("SET default_text_search_config = '{v}'")),
            invalid(v)
        );
    }
    assert_eq!(
        refused(&mut w, "SELECT set_config('default_text_search_config', 's.nope', false)"),
        invalid("s.nope")
    );
    rows(&mut w, "SET default_text_search_config = 'english'");
    assert_eq!(rows(&mut w, show), ["pg_catalog.english"]);
    rows(&mut w, "BEGIN");
    rows(&mut w, "SET LOCAL default_text_search_config = 's.c3'");
    assert_eq!(rows(&mut w, "SELECT get_current_ts_config()"), ["s.c3"]);
    rows(&mut w, "ROLLBACK");
    assert_eq!(rows(&mut w, show), ["pg_catalog.english"]);
    assert_eq!(
        rows(&mut w, "SELECT set_config('default_text_search_config', 's.c2', false)"),
        ["s.c2"]
    );
    assert_eq!(rows(&mut w, show), ["s.c2"]);
    // A configuration dropped stays the setting, and a call reading it finds none.
    rows(&mut w, "SET default_text_search_config = 's.c3'");
    rows(&mut w, "DROP TEXT SEARCH CONFIGURATION s.c3");
    assert_eq!(rows(&mut w, show), ["s.c3"]);
    let gone = (
        Some("42704"),
        "text search configuration \"s.c3\" does not exist".to_string(),
    );
    assert_eq!(refused(&mut w, "SELECT to_tsvector('x y')"), gone);
    assert_eq!(refused(&mut w, "SELECT get_current_ts_config()"), gone);
    rows(&mut w, "RESET default_text_search_config");
    assert_eq!(rows(&mut w, show), ["pg_catalog.simple"]);
    assert_eq!(rows(&mut w, "SELECT to_tsvector(body) FROM s.d"), ["'foxes':2 'running':3 'the':1"]);
}

#[test]
fn default_text_search_config_is_set_to_a_built_in_configuration_not_read_as_18_6_takes_it() {
    let path = written_at("built-in", DDL, 19);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "INSERT INTO s.d VALUES (1, 'The Foxes')");
    let show = "SHOW default_text_search_config";
    rows(&mut w, "SET default_text_search_config = 'polish'");
    assert_eq!(rows(&mut w, show), ["pg_catalog.polish"]);
    assert_eq!(
        rows(
            &mut w,
            "SELECT get_current_ts_config(), current_setting('default_text_search_config')"
        ),
        ["polish|pg_catalog.polish"]
    );
    // A call reading it is refused by name; one naming another reads that one.
    let not_read = (None, "text search configuration \"pg_catalog.polish\" is not read".to_string());
    assert_eq!(refused(&mut w, "SELECT to_tsvector('The Foxes')"), not_read);
    assert_eq!(refused(&mut w, "SELECT count(*) FROM s.d WHERE body @@ 'fox'"), not_read);
    assert_eq!(
        rows(&mut w, "SELECT to_tsvector('simple', body) FROM s.d"),
        ["'foxes':2 'the':1"]
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT set_config('default_text_search_config', 'pg_catalog.German', false)"
        ),
        ["pg_catalog.german"]
    );
    rows(&mut w, "SET default_text_search_config = 'PG_CATALOG.Danish'");
    assert_eq!(rows(&mut w, show), ["pg_catalog.danish"]);
    assert_eq!(
        refused(&mut w, "SET default_text_search_config = '\"French\"'"),
        (
            Some("22023"),
            "invalid value for parameter \"default_text_search_config\": \"\"French\"\"".to_string()
        )
    );
    rows(&mut w, "SET default_text_search_config = 'pg_catalog.\"french\"'");
    assert_eq!(rows(&mut w, show), ["pg_catalog.french"]);
    rows(&mut w, "BEGIN");
    rows(&mut w, "SET LOCAL default_text_search_config = 'spanish'");
    assert_eq!(rows(&mut w, "SELECT get_current_ts_config()"), ["spanish"]);
    rows(&mut w, "ROLLBACK");
    assert_eq!(rows(&mut w, show), ["pg_catalog.french"]);
    rows(&mut w, "RESET default_text_search_config");
    assert_eq!(rows(&mut w, "SELECT to_tsvector(body) FROM s.d"), ["'foxes':2 'the':1"]);
}

#[test]
fn ts_debug_over_a_type_mapped_to_several_dictionaries_reads_as_18_6_reads_it() {
    let path = written("debug", DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "CREATE TEXT SEARCH CONFIGURATION s.c3 (PARSER = default)");
    rows(&mut w, "ALTER TEXT SEARCH CONFIGURATION s.c3 ADD MAPPING FOR asciiword WITH simple");
    rows(
        &mut w,
        "ALTER TEXT SEARCH CONFIGURATION s.c3 ALTER MAPPING FOR asciiword WITH simple, english_stem",
    );
    rows(
        &mut w,
        "ALTER TEXT SEARCH CONFIGURATION s.c3 ADD MAPPING FOR int, blank WITH english_stem, simple",
    );
    let debug = "SELECT alias, token, dictionaries, dictionary, lexemes FROM ts_debug('s.c3', 'The Foxes 42 x')";
    assert_eq!(
        rows(&mut w, debug),
        [
            "asciiword|The|{simple,english_stem}|simple|{the}",
            "blank| |{english_stem,simple}|english_stem|{\" \"}",
            "asciiword|Foxes|{simple,english_stem}|simple|{foxes}",
            "blank| |{english_stem,simple}|english_stem|{\" \"}",
            "uint|42|{}||",
            "blank| |{english_stem,simple}|english_stem|{\" \"}",
            "asciiword|x|{simple,english_stem}|simple|{x}",
        ]
    );
    assert_eq!(
        rows(&mut w, "SELECT to_tsvector('s.c3', 'The Foxes 42 x')"),
        ["' ':2,4,5 'foxes':3 'the':1 'x':6"]
    );
    rows(&mut w, "SET search_path = s");
    assert_eq!(
        rows(&mut w, "SELECT * FROM ts_debug('c3', 'Running')"),
        ["asciiword|Word, all ASCII|Running|{simple,english_stem}|simple|{running}"]
    );
    rows(&mut w, "RESET search_path");
    // A stop word answered empty by the first, a later dictionary the snail does not read.
    rows(&mut w, "ALTER TEXT SEARCH CONFIGURATION s.c3 DROP MAPPING FOR blank");
    rows(
        &mut w,
        "ALTER TEXT SEARCH CONFIGURATION s.c3 ALTER MAPPING FOR asciiword WITH english_stem, simple",
    );
    rows(
        &mut w,
        "ALTER TEXT SEARCH CONFIGURATION s.c3 ADD MAPPING FOR uint WITH english_stem, french_stem",
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT alias, token, dictionaries, dictionary, lexemes FROM ts_debug('s.c3', 'The 42 Foxes')"
        ),
        [
            "asciiword|The|{english_stem,simple}|english_stem|{}",
            "blank| |{}||",
            "uint|42|{english_stem,french_stem}|english_stem|{42}",
            "blank| |{}||",
            "asciiword|Foxes|{english_stem,simple}|english_stem|{fox}",
        ]
    );
    assert_eq!(
        rows(&mut w, "SELECT to_tsvector('s.c3', 'The 42 Foxes')"),
        ["'42':2 'fox':3"]
    );
}
