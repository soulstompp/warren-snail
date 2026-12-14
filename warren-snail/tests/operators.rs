//! CREATE OPERATOR as the file's own: its pg_operator row, its symbol read in a question as a call
//! of its function, regoper and regoperator, COMMENT and DROP, and refused where 18.6 refuses it.
//! Every expected row, notice and code was given by 18.6 after the same statements.
#![cfg(feature = "standalone")]

mod weather;

use warren_snail::catalog::Catalog;
use warren_snail::read::Snail;
use weather::tmp;

/// A snail of release 18 written from a DDL, holding no rows.
fn written(name: &str, ddl: &str) -> std::path::PathBuf {
    let path = tmp(&format!("operators-{name}.snail"));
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

/// A question's column names.
fn names(w: &mut Snail, sql: &str) -> Vec<String> {
    let done = w.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let b = done.answer.unwrap();
    b.schema().fields().iter().map(|f| f.name().clone()).collect()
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
     CREATE TABLE s.t (g int, x int, y text); \
     CREATE FUNCTION s.plus(a int, b int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT a + b'; \
     CREATE FUNCTION s.near(a int, b int) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT abs(a - b) <= 1'; \
     CREATE FUNCTION s.neg(a int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT -a';";

/// The operators every test makes.
const MADE: [&str; 3] = [
    "CREATE OPERATOR s.~~~ (LEFTARG = int, RIGHTARG = int, FUNCTION = s.near, COMMUTATOR = OPERATOR(s.~~~))",
    "CREATE OPERATOR s.### (LEFTARG = int, RIGHTARG = int, PROCEDURE = s.plus)",
    "CREATE OPERATOR s.%% (RIGHTARG = int, FUNCTION = s.neg)",
];

fn made(name: &str) -> Snail {
    let path = written(name, DDL);
    let mut w = Snail::open_writing(&path).unwrap();
    rows(&mut w, "INSERT INTO s.t VALUES (1, 1, 'a'), (2, 3, 'b')");
    for sql in MADE {
        rows(&mut w, sql);
    }
    w
}

#[test]
fn an_operator_is_kept_as_pg_operator_holds_it() {
    let mut w = made("rows");
    assert_eq!(
        rows(
            &mut w,
            "SELECT oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, \
             oprresult::regtype, oprcom::regoperator, oprnegate, oprcode, oprrest, oprjoin \
             FROM pg_operator WHERE oprnamespace = 's'::regnamespace ORDER BY 1"
        ),
        [
            "###|b|f|f|integer|integer|integer|0|0|s.plus|-|-",
            "%%|l|f|f|-|integer|integer|0|0|s.neg|-|-",
            "~~~|b|f|f|integer|integer|boolean|s.~~~(integer,integer)|0|s.near|-|-",
        ]
    );
    assert_eq!(
        refused(&mut w, "CREATE OPERATOR s.~~~ (LEFTARG = int, RIGHTARG = int, FUNCTION = s.near)"),
        (Some("42723"), "operator ~~~ already exists".into())
    );
}

#[test]
fn an_operator_s_symbol_is_read_in_a_question_as_18_6_reads_it() {
    let mut w = made("question");
    let (code, words) = refused(&mut w, "SELECT 3 ~~~ 4");
    assert_eq!(code, Some("42883"));
    assert!(words.starts_with("operator does not exist: integer ~~~ integer"), "{words}");
    rows(&mut w, "SET search_path = s, public");
    assert_eq!(rows(&mut w, "SELECT 3 ~~~ 4, 3 ### 4, %% 5, 1 ### 2 * 3"), ["t|7|-5|7"]);
    assert_eq!(
        names(&mut w, "SELECT 3 ~~~ 4, 3 ### 4, %% 5, 1 ### 2 * 3"),
        ["?column?", "?column?", "?column?", "?column?"]
    );
    assert_eq!(
        rows(&mut w, "SELECT x, x ~~~ 2 AS n FROM s.t WHERE x ~~~ 2 ORDER BY x"),
        ["1|t", "3|t"]
    );
    assert_eq!(rows(&mut w, "SELECT 1 OPERATOR(s.###) 2, * FROM (SELECT 2 ### 2) q"), ["3|4"]);
    assert_eq!(
        names(&mut w, "SELECT 1 OPERATOR(s.###) 2, * FROM (SELECT 2 ### 2) q"),
        ["?column?", "?column?"]
    );
    assert_eq!(
        refused(&mut w, "SELECT 'a' ~~~ 2").1,
        "invalid input syntax for type integer: \"a\""
    );
}

#[test]
fn an_operator_is_commented_named_and_dropped_as_18_6_takes_it() {
    let mut w = made("drop");
    rows(&mut w, "SET search_path = s, public");
    rows(&mut w, "COMMENT ON OPERATOR s.~~~ (int, int) IS 'near'");
    assert_eq!(
        rows(&mut w, "SELECT obj_description(oid, 'pg_operator') FROM pg_operator WHERE oprname = '~~~'"),
        ["near"]
    );
    assert_eq!(
        rows(&mut w, "SELECT 's.~~~(int,int)'::regoperator, 's.~~~'::regoper, 's.%%(NONE,int)'::regoperator"),
        ["~~~(integer,integer)|~~~|%%(NONE,integer)"]
    );
    let (code, words) = refused(&mut w, "DROP FUNCTION s.near(int, int)");
    assert_eq!(code, Some("2BP01"));
    assert!(
        words.contains("operator ~~~(integer,integer) depends on function near(integer,integer)"),
        "{words}"
    );
    rows(&mut w, "DROP OPERATOR s.~~~ (int, int)");
    assert_eq!(
        refused(&mut w, "DROP OPERATOR s.~~~ (int, int)"),
        (Some("42883"), "operator does not exist: integer s.~~~ integer".into())
    );
    assert_eq!(
        noticed(&mut w, "DROP OPERATOR IF EXISTS s.~~~ (int, int)"),
        ["NOTICE:  operator s.~~~ does not exist, skipping"]
    );
    rows(&mut w, "DROP OPERATOR s.%% (NONE, int)");
    assert_eq!(
        noticed(&mut w, "DROP FUNCTION s.plus(int, int) CASCADE"),
        ["NOTICE:  drop cascades to operator ###(integer,integer)"]
    );
    assert!(rows(&mut w, "SELECT oprname FROM pg_operator WHERE oprnamespace = 's'::regnamespace").is_empty());
}

#[test]
fn an_operator_is_refused_where_18_6_refuses_it() {
    let mut w = made("refused");
    let cases: [(&str, &str, &str); 6] = [
        ("CREATE OPERATOR s.e1 (LEFTARG = int, RIGHTARG = int, FUNCTION = s.near)", "42601", "syntax error at or near \"(\""),
        (
            "CREATE OPERATOR s.@@ (LEFTARG = int, FUNCTION = s.neg)",
            "42P13",
            "operator right argument type must be specified\nDETAIL:  Postfix operators are not supported.",
        ),
        (
            "CREATE OPERATOR s.%% (LEFTARG = int, RIGHTARG = int, FUNCTION = s.nosuch)",
            "42883",
            "function s.nosuch(integer, integer) does not exist",
        ),
        ("CREATE OPERATOR s.%% (LEFTARG = int, RIGHTARG = int)", "42P13", "operator function must be specified"),
        (
            "CREATE OPERATOR s.%% (LEFTARG = int, RIGHTARG = int, FUNCTION = s.near, NEGATOR = OPERATOR(s.%%))",
            "42P13",
            "operator cannot be its own negator",
        ),
        (
            "CREATE OPERATOR s.%% (RIGHTARG = int, FUNCTION = s.neg, COMMUTATOR = OPERATOR(s.%%))",
            "42P13",
            "only binary operators can have commutators",
        ),
    ];
    for (sql, code, words) in cases {
        assert_eq!(refused(&mut w, sql), (Some(code), words.to_string()), "{sql}");
    }
    assert_eq!(
        refused(&mut w, "CREATE OPERATOR s.%% (LEFTARG = int, RIGHTARG = int, FUNCTION = s.plus, NEGATOR = OPERATOR(s.@@@))"),
        (Some("42P13"), "only boolean operators can have negators".into())
    );
    assert_eq!(
        noticed(&mut w, "CREATE OPERATOR s.%% (LEFTARG = int, RIGHTARG = int, FUNCTION = s.near, bogus = 1)"),
        ["WARNING:  operator attribute \"bogus\" not recognized"]
    );
}

/// The file's `+` on text and on integers, and two forms of `~~~` calling
/// functions of different names, beside pg_catalog's.
const SHARED: [&str; 6] = [
    "CREATE FUNCTION s.plus100(a int, b int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT a OPERATOR(pg_catalog.+) b OPERATOR(pg_catalog.+) 100'",
    "CREATE FUNCTION s.cat(a text, b text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT a || b'",
    "CREATE FUNCTION s.tnear(a text, b text) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT length(a) = length(b)'",
    "CREATE OPERATOR s.+ (LEFTARG = text, RIGHTARG = text, FUNCTION = s.cat)",
    "CREATE OPERATOR s.+ (LEFTARG = int, RIGHTARG = int, FUNCTION = s.plus100)",
    "CREATE OPERATOR s.~~~ (LEFTARG = text, RIGHTARG = text, FUNCTION = s.tnear)",
];

#[test]
fn an_operator_s_symbol_is_chosen_by_its_operands_types_as_18_6_chooses_it() {
    let mut w = made("chosen");
    rows(&mut w, "INSERT INTO s.t VALUES (3, 7, 'bb')");
    for sql in &SHARED[..5] {
        rows(&mut w, sql);
    }
    rows(&mut w, SHARED[5]);
    // Off the search path, over columns too.
    for (sql, words) in [
        ("SELECT x ~~~ x FROM s.t", "operator does not exist: integer ~~~ integer"),
        ("SELECT y ~~~ y FROM s.t", "operator does not exist: text ~~~ text"),
    ] {
        let (code, w2) = refused(&mut w, sql);
        assert_eq!(code, Some("42883"), "{sql}");
        assert!(w2.starts_with(words), "{sql}: {w2}");
    }
    // pg_catalog first on the path: the file's form where pg_catalog has none of the types.
    rows(&mut w, "SET search_path = s, public");
    assert_eq!(rows(&mut w, "SELECT 'a'::text + 'b'::text, 1 + 2, 1.5 + 2, 'a' + 'b'"), ["ab|3|3.5|ab"]);
    assert_eq!(
        names(&mut w, "SELECT 'a'::text + 'b'::text, 1 + 2"),
        ["?column?", "?column?"]
    );
    assert_eq!(
        rows(&mut w, "SELECT y + y, x + x, x + 1.5, y + 'b' FROM s.t WHERE g = 3"),
        ["bbbb|14|8.5|bbb"]
    );
    assert_eq!(
        rows(&mut w, "SELECT x ~~~ 2, y ~~~ 'zz', 'a' ~~~ 'b', 1::smallint ~~~ 2::smallint FROM s.t ORDER BY g"),
        ["t|f|t|t", "t|f|t|t", "f|t|t|t"]
    );
    let (code, words) = refused(&mut w, "SELECT 1::bigint ~~~ 2");
    assert_eq!(code, Some("42883"));
    assert!(words.starts_with("operator does not exist: bigint ~~~ integer"), "{words}");
    // The file's schema before pg_catalog: its form hides pg_catalog's of the same types.
    rows(&mut w, "SET search_path = s, pg_catalog, public");
    assert_eq!(rows(&mut w, "SELECT 1 + 2, x + x FROM s.t WHERE g = 1"), ["103|102"]);
    rows(&mut w, "RESET search_path");
    assert_eq!(
        rows(&mut w, "SELECT 1 OPERATOR(s.+) 2, 'a' OPERATOR(s.+) 'b', 1 OPERATOR(pg_catalog.+) 2"),
        ["103|ab|3"]
    );
}

#[test]
fn a_link_to_an_operator_not_yet_made_makes_a_shell_as_18_6_makes_it() {
    let mut w = made("shell");
    rows(&mut w, "DROP OPERATOR s.~~~ (int, int)");
    rows(&mut w, "SET search_path = s, public");
    rows(
        &mut w,
        "CREATE OPERATOR s.<<< (LEFTARG = int, RIGHTARG = int, FUNCTION = s.near, COMMUTATOR = >>>, NEGATOR = ~~~)",
    );
    let listed = "SELECT oprname, oprresult, oprcom::regoperator, oprnegate::regoperator, oprcode \
                  FROM pg_operator WHERE oprnamespace = 's'::regnamespace AND oprname IN ('<<<', '>>>', '~~~') ORDER BY oid";
    assert_eq!(
        rows(&mut w, listed),
        [
            ">>>|0|<<<(integer,integer)|0|-",
            "~~~|0|0|<<<(integer,integer)|-",
            "<<<|16|>>>(integer,integer)|~~~(integer,integer)|near",
        ]
    );
    for (sql, words) in [
        ("SELECT 1 >>> 2", "operator is only a shell: integer >>> integer"),
        ("SELECT '1' ~~~ '2'", "operator is only a shell: integer ~~~ integer"),
        ("SELECT x >>> 2 FROM s.t", "operator is only a shell: integer >>> integer"),
    ] {
        assert_eq!(refused(&mut w, sql), (Some("42883"), words.to_string()), "{sql}");
    }
    // Filled in, its row replaced whole: its links are the new definition's.
    rows(&mut w, "CREATE OPERATOR s.>>> (LEFTARG = int, RIGHTARG = int, FUNCTION = s.near)");
    rows(
        &mut w,
        "CREATE OPERATOR s.~~~ (LEFTARG = int, RIGHTARG = int, FUNCTION = s.near, COMMUTATOR = ~~~, NEGATOR = <<<)",
    );
    assert_eq!(
        rows(&mut w, listed),
        [
            ">>>|16|0|0|near",
            "~~~|16|~~~(integer,integer)|<<<(integer,integer)|near",
            "<<<|16|>>>(integer,integer)|~~~(integer,integer)|near",
        ]
    );
    assert_eq!(rows(&mut w, "SELECT 1 >>> 2, 5 >>> 2, 1 ~~~ 9"), ["t|f|f"]);
    assert_eq!(
        refused(&mut w, "CREATE OPERATOR s.>>> (LEFTARG = int, RIGHTARG = int, FUNCTION = s.near)"),
        (Some("42723"), "operator >>> already exists".into())
    );
    // One shell for a commutator and a negator of one name, let go of when it is dropped.
    rows(
        &mut w,
        "CREATE OPERATOR s.@@@ (LEFTARG = int, RIGHTARG = int, FUNCTION = s.near, COMMUTATOR = %%%, NEGATOR = %%%)",
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT oprname, oprcom::regoperator, oprnegate::regoperator, oprcode FROM pg_operator \
             WHERE oprnamespace = 's'::regnamespace AND oprname IN ('@@@', '%%%') ORDER BY oid"
        ),
        [
            "%%%|@@@(integer,integer)|@@@(integer,integer)|-",
            "@@@|%%%(integer,integer)|%%%(integer,integer)|near",
        ]
    );
    rows(&mut w, "DROP OPERATOR s.%%% (int, int)");
    assert_eq!(rows(&mut w, "SELECT oprcom, oprnegate FROM pg_operator WHERE oprnamespace = 's'::regnamespace AND oprname = '@@@'"), ["0|0"]);
    // A link to one of pg_catalog's already linked to another.
    for (sql, words) in [
        (
            "CREATE OPERATOR s.%% (LEFTARG = int, RIGHTARG = int, FUNCTION = s.near, COMMUTATOR = =)",
            "commutator operator = is already the commutator of operator =",
        ),
        (
            "CREATE OPERATOR s.%% (LEFTARG = int, RIGHTARG = int, FUNCTION = s.near, NEGATOR = <>)",
            "negator operator <> is already the negator of operator =",
        ),
    ] {
        assert_eq!(refused(&mut w, sql), (Some("42P13"), words.to_string()), "{sql}");
    }
}

#[test]
fn an_operator_over_a_domain_finds_no_function_as_18_6_finds_none() {
    let mut w = made("domain");
    rows(&mut w, "CREATE DOMAIN s.d AS int");
    rows(&mut w, "SET search_path = s, public");
    assert_eq!(
        refused(&mut w, "CREATE OPERATOR s.=== (LEFTARG = s.d, RIGHTARG = s.d, FUNCTION = s.near)"),
        (Some("42883"), "function s.near(d, d) does not exist".into())
    );
}

#[test]
fn a_view_over_an_operator_keeps_it_and_prints_it_as_18_6_does() {
    let mut w = made("view");
    rows(&mut w, "CREATE OPERATOR s.+ (LEFTARG = int, RIGHTARG = int, FUNCTION = s.plus)");
    rows(
        &mut w,
        "CREATE VIEW s.v1 AS SELECT x OPERATOR(s.###) 1 AS a, OPERATOR(s.%%) x AS b, x + 1 AS c FROM s.t",
    );
    rows(&mut w, "SET search_path = s, public");
    rows(
        &mut w,
        "CREATE VIEW s.v2 AS SELECT x ### 1 AS a, %% x AS b, x OPERATOR(s.+) 1 AS c, 2 ### 3 FROM s.t WHERE x ### 1 > 0",
    );
    assert_eq!(
        rows(&mut w, "SELECT pg_get_viewdef('s.v1'::regclass)"),
        [" SELECT (x ### 1) AS a,\n    (%% x) AS b,\n    (x + 1) AS c\n   FROM t;"]
    );
    assert_eq!(
        rows(&mut w, "SELECT pg_get_viewdef('s.v2'::regclass)"),
        [" SELECT (x ### 1) AS a,\n    (%% x) AS b,\n    (x OPERATOR(s.+) 1) AS c,\n    (2 ### 3) AS \"?column?\"\n   FROM t\n  WHERE ((x ### 1) > 0);"]
    );
    rows(&mut w, "RESET search_path");
    assert_eq!(
        rows(&mut w, "SELECT pg_get_viewdef('s.v1'::regclass)"),
        [" SELECT (x OPERATOR(s.###) 1) AS a,\n    (OPERATOR(s.%%) x) AS b,\n    (x + 1) AS c\n   FROM s.t;"]
    );
    assert_eq!(
        rows(&mut w, "SELECT pg_get_viewdef('s.v2'::regclass, true)"),
        [" SELECT x OPERATOR(s.###) 1 AS a,\n    OPERATOR(s.%%) x AS b,\n    x OPERATOR(s.+) 1 AS c,\n    2 OPERATOR(s.###) 3 AS \"?column?\"\n   FROM s.t\n  WHERE (x OPERATOR(s.###) 1) > 0;"]
    );
    assert_eq!(rows(&mut w, "SELECT * FROM s.v2 ORDER BY a"), ["2|-1|2|5", "4|-3|4|5"]);
    let (code, words) = refused(&mut w, "DROP OPERATOR s.### (int, int)");
    assert_eq!(code, Some("2BP01"));
    assert!(
        words.contains("view s.v1 depends on operator s.###(integer,integer)\nview s.v2 depends on operator s.###(integer,integer)"),
        "{words}"
    );
}

#[test]
fn a_dropped_operator_lets_go_only_the_links_it_names_as_18_6_drops_it() {
    let mut w = made("dropped-links");
    rows(&mut w, "DROP OPERATOR s.~~~ (int, int)");
    rows(&mut w, "SET search_path = s, public");
    rows(
        &mut w,
        "CREATE OPERATOR s.<<< (LEFTARG = int, RIGHTARG = int, FUNCTION = s.near, COMMUTATOR = >>>, NEGATOR = ~~~)",
    );
    rows(&mut w, "CREATE OPERATOR s.>>> (LEFTARG = int, RIGHTARG = int, FUNCTION = s.near)");
    // `>>>` names no link of its own, so `<<<`'s stays on the OID it had.
    let gone = rows(&mut w, "SELECT oid FROM pg_operator WHERE oprnamespace = 's'::regnamespace AND oprname = '>>>'");
    rows(&mut w, "DROP OPERATOR s.>>> (int, int)");
    let listed = "SELECT oprname, oprcom <> 0 AND oprcom NOT IN (SELECT oid FROM pg_operator), oprcom = 0, \
                  oprnegate::regoperator FROM pg_operator WHERE oprnamespace = 's'::regnamespace \
                  AND oprname IN ('<<<', '~~~') ORDER BY oid";
    assert_eq!(rows(&mut w, listed), ["~~~|f|t|<<<(integer,integer)", "<<<|t|f|~~~(integer,integer)"]);
    assert_eq!(rows(&mut w, "SELECT oprcom FROM pg_operator WHERE oprname = '<<<'"), gone);
    assert_eq!(
        refused(&mut w, "CREATE OPERATOR s.>>> (LEFTARG = int, RIGHTARG = int, FUNCTION = s.near, COMMUTATOR = <<<)"),
        (Some("42P13"), format!("commutator operator <<< is already the commutator of operator {}", gone[0]))
    );
    assert_eq!(
        refused(&mut w, "CREATE OPERATOR s.>>> (LEFTARG = int, RIGHTARG = int, FUNCTION = s.near, NEGATOR = <<<)"),
        (Some("42P13"), "negator operator <<< is already the negator of operator ~~~".into())
    );
    // The dropped one's commutator lets go of its own link, whatever it names.
    rows(&mut w, "CREATE OPERATOR s.%%% (LEFTARG = int, RIGHTARG = int, FUNCTION = s.near, COMMUTATOR = ##)");
    rows(&mut w, "CREATE OPERATOR s.## (LEFTARG = int, RIGHTARG = int, FUNCTION = s.near, COMMUTATOR = &&&)");
    let linked = "SELECT oprname, oprcom::regoperator FROM pg_operator WHERE oprnamespace = 's'::regnamespace \
                  AND oprname IN ('%%%', '##', '&&&') ORDER BY oid";
    assert_eq!(
        rows(&mut w, linked),
        ["##|&&&(integer,integer)", "%%%|##(integer,integer)", "&&&|##(integer,integer)"]
    );
    rows(&mut w, "DROP OPERATOR s.%%% (int, int)");
    assert_eq!(rows(&mut w, linked), ["##|0", "&&&|##(integer,integer)"]);
    rows(&mut w, "DROP OPERATOR s.<<< (int, int)");
    assert_eq!(
        rows(
            &mut w,
            "SELECT oprname, oprcom = 0, oprnegate = 0 FROM pg_operator WHERE oprnamespace = 's'::regnamespace \
             AND oprname IN ('~~~', '##', '&&&') ORDER BY oid"
        ),
        ["~~~|t|t", "##|t|t", "&&&|f|t"]
    );
}

#[test]
fn an_operator_symbol_opening_on_bang_or_equals_is_read_as_18_6_lexes_it() {
    let mut w = made("bang");
    rows(&mut w, "SET search_path = s, public");
    for symbol in ["!<<<", "=-=", "===", "!!", "!=", "=!=", "<!>"] {
        rows(&mut w, &format!("CREATE OPERATOR s.{symbol} (LEFTARG = int, RIGHTARG = int, FUNCTION = s.near)"));
    }
    rows(&mut w, "CREATE OPERATOR s.!+ (RIGHTARG = int, FUNCTION = s.neg)");
    assert_eq!(
        refused(&mut w, "CREATE OPERATOR s.=> (LEFTARG = int, RIGHTARG = int, FUNCTION = s.near)"),
        (Some("42601"), "syntax error at or near \"=>\"".into())
    );
    assert_eq!(
        rows(
            &mut w,
            "SELECT oprname, oprkind FROM pg_operator WHERE oprnamespace = 's'::regnamespace \
             AND oprname NOT IN ('~~~', '###', '%%') ORDER BY oid"
        ),
        ["!<<<|b", "=-=|b", "===|b", "!!|b", "<>|b", "=!=|b", "<!>|b", "!+|l"]
    );
    assert_eq!(
        rows(&mut w, "SELECT 1 !<<< 2, 1 =-= 2, 1 === 2, 1 !! 2, 1 =!= 2, 1 <!> 2, !+ 3"),
        ["t|t|t|t|t|t|-3"]
    );
    assert_eq!(rows(&mut w, "SELECT x !<<< 2, x === 1, x=-=1 FROM s.t ORDER BY x"), ["t|t|t", "t|f|f"]);
    assert_eq!(rows(&mut w, "SELECT 1 OPERATOR(s.!<<<) 2, 1 OPERATOR(s.===) 5"), ["t|f"]);
    assert_eq!(rows(&mut w, "SELECT 1!<<<2, 1===1, 1 =- 1"), ["t|t|f"]);
    assert_eq!(
        rows(&mut w, "SELECT 's.!<<<(int,int)'::regoperator::text, 's.==='::regoper::text"),
        ["!<<<(integer,integer)|==="]
    );
    // One run, `!=-`, no operator: 18.6 refuses it by its whole name.
    assert_eq!(
        refused(&mut w, "SELECT 1 !=-1"),
        (Some("42883"), weather::hinted("operator does not exist: integer !=- integer"))
    );
    rows(&mut w, "DROP OPERATOR s.!<<< (int, int), s.=== (int, int)");
    assert_eq!(
        rows(
            &mut w,
            "SELECT oprname FROM pg_operator WHERE oprnamespace = 's'::regnamespace \
             AND oprname NOT IN ('~~~', '###', '%%') ORDER BY oid"
        ),
        ["=-=", "!!", "<>", "=!=", "<!>", "!+"]
    );
}

// `@-` made as the file's own, read as one operator before any character, outside OPERATOR() as
// on its path (as 18.6 answered each, 2026-12-08).
#[test]
fn an_operator_named_at_dash_is_made_and_read_before_any_character_as_18_6_lexes_it() {
    let mut w = made("at-dash");
    rows(&mut w, "CREATE FUNCTION s.minus(a int, b int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT a - b'");
    rows(&mut w, "CREATE OPERATOR s.@- (FUNCTION = s.minus, LEFTARG = integer, RIGHTARG = integer)");
    assert_eq!(rows(&mut w, "SELECT 5 OPERATOR(s.@-) 2 AS x"), ["3"]);
    assert_eq!(rows(&mut w, "SELECT x OPERATOR(s.@-)1 AS x FROM s.t ORDER BY x"), ["0", "2"]);
    assert_eq!(
        refused(&mut w, "SELECT g FROM s.t WHERE x @- 1 = 0"),
        (Some("42883"), weather::hinted("operator does not exist: integer @- integer"))
    );
    rows(&mut w, "SET search_path = s, public");
    assert_eq!(rows(&mut w, "SELECT 5 @- 2 AS x, 5 @-2 AS y"), ["3|3"]);
    assert_eq!(rows(&mut w, "SELECT g, x @- g FROM s.t ORDER BY g"), ["1|0", "2|1"]);
    rows(&mut w, "UPDATE s.t SET x = x @- 1 WHERE g = 2");
    assert_eq!(rows(&mut w, "SELECT x FROM s.t WHERE g = 2"), ["2"]);
}

const OVER_DOMAIN: &str = "CREATE SCHEMA od; \
     CREATE DOMAIN od.d AS integer CHECK (VALUE > 0); \
     CREATE TABLE od.t (k integer PRIMARY KEY, v od.d); \
     CREATE FUNCTION od.near(a od.d, b od.d) RETURNS boolean LANGUAGE sql AS 'SELECT abs(a - b) < 2'; \
     CREATE FUNCTION od.near(a integer, b integer) RETURNS boolean LANGUAGE sql AS 'SELECT false'; \
     CREATE FUNCTION od.neg(a od.d) RETURNS integer LANGUAGE sql AS 'SELECT -a';";

#[test]
fn an_operator_over_a_domain_calls_the_function_over_the_domain_as_18_6_does() {
    // Made over the domain, the operator calls the form of its function that takes the domain, its
    // operands taken as the domain; pg_operator and pg_depend name the domain; one over the base
    // type stands beside it. As 18.6 answered (2026-12-08).
    let mut w = Snail::open_writing(&written("over-domain", OVER_DOMAIN)).unwrap();
    rows(&mut w, "INSERT INTO od.t VALUES (1, 1), (2, 3)");
    rows(&mut w, "CREATE OPERATOR od.=== (LEFTARG = od.d, RIGHTARG = od.d, FUNCTION = od.near)");
    rows(&mut w, "CREATE OPERATOR od.%% (RIGHTARG = od.d, FUNCTION = od.neg)");
    rows(&mut w, "SET search_path = od, public");
    assert_eq!(rows(&mut w, "SELECT 1::d === 2::d, 1::d === 5::d, 1 === 2, %% 4"), ["t|f|t|-4"]);
    assert_eq!(rows(&mut w, "SELECT k, v === 2, k === v FROM od.t ORDER BY k"), ["1|t|t", "2|t|t"]);
    let (_, words) = refused(&mut w, "SELECT 0 === 2");
    assert!(words.ends_with("violates check constraint \"d_check\""), "{words}");
    assert_eq!(
        rows(
            &mut w,
            "SELECT oprname, oprleft::regtype, oprright::regtype, oprresult::regtype, oprcode::regprocedure \
             FROM pg_operator WHERE oprnamespace = 'od'::regnamespace ORDER BY oprname"
        ),
        ["%%|-|d|integer|neg(d)", "===|d|d|boolean|near(d,d)"]
    );
    assert_eq!(rows(&mut w, "SELECT '===(d,d)'::regoperator"), ["===(d,d)"]);
    assert_eq!(
        rows(&mut w, "SELECT count(*) FROM pg_depend WHERE classid = 'pg_operator'::regclass AND refobjid = 'od.d'::regtype"),
        ["2"]
    );
    let (code, words) = refused(&mut w, "CREATE OPERATOR od.=== (LEFTARG = od.d, RIGHTARG = od.d, FUNCTION = od.near)");
    assert_eq!((code, words.as_str()), (Some("42723"), "operator === already exists"));
    rows(&mut w, "CREATE OPERATOR od.=== (LEFTARG = integer, RIGHTARG = integer, FUNCTION = od.near)");
    assert_eq!(rows(&mut w, "SELECT 1 === 2, 1::d === 2::d"), ["f|t"]);
    let (code, words) = refused(&mut w, "DROP DOMAIN od.d");
    assert_eq!(code, Some("2BP01"));
    assert!(words.contains("operator ===(d,d) depends on type d"), "{words}");
    assert!(words.contains("operator %%(NONE,d) depends on type d"), "{words}");
    rows(&mut w, "DROP OPERATOR od.=== (od.d, od.d)");
    assert_eq!(rows(&mut w, "SELECT count(*) FROM pg_operator WHERE oprnamespace = 'od'::regnamespace"), ["2"]);
}

const LINKED_DOMAINS: &str = "CREATE SCHEMA ol; \
     CREATE DOMAIN ol.d AS integer CHECK (VALUE > 0); \
     CREATE DOMAIN ol.e AS integer; \
     CREATE FUNCTION ol.near(a ol.d, b ol.d) RETURNS boolean LANGUAGE sql AS 'SELECT a < b'; \
     CREATE FUNCTION ol.far(a ol.d, b ol.d) RETURNS boolean LANGUAGE sql AS 'SELECT a >= b'; \
     CREATE FUNCTION ol.mix(a ol.d, b ol.e) RETURNS boolean LANGUAGE sql AS 'SELECT a < b';";

#[test]
fn an_operator_over_a_domain_links_its_commutator_and_negator_over_the_domains() {
    // A COMMUTATOR or a NEGATOR of an operator over a domain is found, or made a shell, over the
    // domains as the operator is: a commutator's operands its own the other way round, a negator's
    // its own; a later CREATE OPERATOR fills the shell. As 18.6 answered (2026-12-08).
    let mut w = Snail::open_writing(&written("over-domain-links", LINKED_DOMAINS)).unwrap();
    let linked = "SELECT oprname, oprleft::regtype, oprright::regtype, oprcode, \
                  oprcom::regoperator, oprnegate::regoperator FROM pg_operator \
                  WHERE oprnamespace = 'ol'::regnamespace ORDER BY oprname";
    rows(&mut w, "SET search_path = ol, public");
    rows(
        &mut w,
        "CREATE OPERATOR ol.<<< (LEFTARG = ol.d, RIGHTARG = ol.d, FUNCTION = ol.near, COMMUTATOR = >>>, NEGATOR = >>=)",
    );
    assert_eq!(
        rows(&mut w, linked),
        ["<<<|d|d|near|>>>(d,d)|>>=(d,d)", ">>=|d|d|-|0|<<<(d,d)", ">>>|d|d|-|<<<(d,d)|0"]
    );
    rows(&mut w, "CREATE OPERATOR ol.>>= (LEFTARG = ol.d, RIGHTARG = ol.d, FUNCTION = ol.far, NEGATOR = <<<)");
    assert_eq!(
        rows(&mut w, linked),
        ["<<<|d|d|near|>>>(d,d)|>>=(d,d)", ">>=|d|d|far|0|<<<(d,d)", ">>>|d|d|-|<<<(d,d)|0"]
    );
    assert_eq!(rows(&mut w, "SELECT 1::d <<< 2::d, 1::d >>= 2::d, NOT (1::d <<< 2::d)"), ["t|f|f"]);
    rows(&mut w, "CREATE OPERATOR ol.<# (LEFTARG = ol.d, RIGHTARG = ol.e, FUNCTION = ol.mix, COMMUTATOR = #>)");
    assert_eq!(
        rows(
            &mut w,
            "SELECT oprname, oprleft::regtype, oprright::regtype, oprcode, oprcom::regoperator \
             FROM pg_operator WHERE oprnamespace = 'ol'::regnamespace AND oprname IN ('<#', '#>') \
             ORDER BY oprname"
        ),
        ["#>|e|d|-|<#(d,e)", "<#|d|e|mix|#>(e,d)"]
    );
    assert_eq!(rows(&mut w, "SELECT 1::d <# 2::e"), ["t"]);
}
