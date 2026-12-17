//! The record image operators: `*=` and `*<>`, each record's fields compared by their own bytes, as
//! `record_image_eq` and `record_image_ne` compare them; and `*<`, `*<=`, `*>` and `*>=`, each field
//! ordered by its image as `record_image_cmp` orders it, a type whose image is PostgreSQL's layout
//! refused by name. sqlparser reads each of them as `*` and a comparison, so a statement's tokens
//! are joined here before it parses them; and it reads no operator of its own before ANY, SOME or
//! ALL, so an array there is handed to `=` inside a call whose name carries the operator.

use super::pipeline::{kind_name, quoted, row_parts, Value};
use super::statement::Datum;
use crate::catalog::ColumnType;
use crate::composed::{Composed, Field, Item};
use crate::methods::bare_name;
use crate::error::NO_OPERATOR;
use crate::{Error, Result};
use sqlparser::ast::{BinaryOperator, Expr, FunctionArg, FunctionArgExpr, FunctionArguments, Statement};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::keywords::Keyword;
use sqlparser::parser::{Parser, ParserError};
use sqlparser::tokenizer::{Token, TokenWithSpan, Tokenizer, TokenizerError, Word};

/// What follows `*` to make one of these operators: its name.
fn joined(next: &Token) -> Option<&'static str> {
    Some(match next {
        Token::Eq => "*=",
        Token::Neq => "*<>",
        Token::Lt => "*<",
        Token::LtEq => "*<=",
        Token::Gt => "*>",
        Token::GtEq => "*>=",
        _ => return None,
    })
}

/// Whether a token sqlparser reads as `<>` is written `!=`.
fn written_bang(sql: &str, t: &TokenWithSpan) -> bool {
    let at = t.span.start;
    t.token == Token::Neq
        && sql.lines().nth(at.line as usize - 1).is_some_and(|l| {
            l.chars().nth(at.column as usize - 1) == Some('!')
        })
}

/// A statement's tokens, `*` and the comparison written against it one operator, as PostgreSQL's
/// lexer reads them, every run of operator characters among them (`operators_joined`).
/// `:=`, which PostgreSQL's grammar reads only between an argument's name and its value, is read
/// as `=>`, the spelling sqlparser reads there. A relation's star cast, or an operator follows, is
/// read as its whole row (`star_cast`, `star_operated`).
pub(crate) fn tokens(sql: &str) -> std::result::Result<Vec<TokenWithSpan>, TokenizerError> {
    let mut tokens = read_tokens(sql)?;
    if sql.as_bytes().windows(2).any(|w| w.iter().all(|&c| OPERATOR_CHARS.contains(c as char))) {
        tokens = operators_joined(sql, tokens);
    }
    if sql.len() > 5 && sql.to_ascii_lowercase().contains("table") {
        tokens = table_queries(tokens);
    }
    let lower = sql.to_ascii_lowercase();
    if lower.contains("set") && sql.contains('(') {
        tokens = tuples_assigned(tokens)?;
    }
    if sql.contains('[') && lower.contains("set") {
        tokens = subscripts_assigned(tokens)?;
    }
    if sql.contains('[') && lower.contains("insert") {
        tokens = columns_subscripted(tokens);
    }
    if sql.contains('*') && sql.contains(')') && sql.contains('.') {
        tokens = rows_expanded(tokens);
    }
    if sql.contains(".*") && sql.contains("::") {
        tokens = star_cast(tokens);
    }
    if sql.contains('*') {
        tokens = star_operated(tokens);
    }
    if sql.contains(":=") {
        for t in &mut tokens {
            if t.token == Token::Assignment {
                t.token = Token::RArrow;
            }
        }
    }
    if sql.contains('\'') {
        tokens = typed_strings(tokens);
    }
    if lower.contains("preceding") || lower.contains("following") {
        tokens = frame_strings(tokens);
    }
    if lower.contains("current_schema") || lower.contains("current_role") {
        tokens = schema_calls(tokens);
    }
    if lower.contains("like") {
        tokens = likes_over_arrays(tokens);
    }
    if lower.contains("values") {
        tokens = values_sublinks(tokens);
    }
    if lower.contains("variadic") {
        tokens = variadic_marked(tokens);
    }
    if lower.contains("system_user") || lower.contains("collation") {
        tokens = words_called(tokens);
    }
    if lower.contains("from") || lower.contains("join") {
        tokens = values_in_from(tokens);
    }
    if !names_an_operator(sql) {
        return Ok(tokens);
    }
    let mut out: Vec<TokenWithSpan> = Vec::with_capacity(tokens.len());
    for t in tokens {
        let name = match (out.last().map(|l| &l.token), joined(&t.token)) {
            (Some(Token::Mul), Some(n)) if !written_bang(sql, &t) => Some(n),
            _ => None,
        };
        match name {
            Some(n) => {
                let start = out.pop().expect("the star just seen").span.start;
                out.push(TokenWithSpan::new(
                    Token::CustomBinaryOperator(n.into()),
                    sqlparser::tokenizer::Span::new(start, t.span.end),
                ));
            }
            None => out.push(t),
        }
    }
    Ok(over_arrays(out))
}

/// sqlparser's tokens of `sql`, each where it lies, and `@-` among them as the one operator
/// PostgreSQL's lexer reads where sqlparser refuses it, before a character no operator holds.
pub(crate) fn read_tokens(sql: &str) -> std::result::Result<Vec<TokenWithSpan>, TokenizerError> {
    use sqlparser::tokenizer::Location;
    let mut text = std::borrow::Cow::Borrowed(sql);
    let mut read: Vec<Location> = Vec::new();
    loop {
        let e = match Tokenizer::new(&PostgreSqlDialect {}, &text).tokenize_with_location() {
            Ok(mut tokens) => {
                for t in tokens.iter_mut().filter(|t| read.contains(&t.span.start)) {
                    t.token = Token::CustomBinaryOperator("@-".into());
                }
                return Ok(tokens);
            }
            Err(e) => e,
        };
        let (line, column) = (e.location.line, e.location.column);
        let at = match e.message == "Expected a valid binary operator after '@-'" && column > 2 {
            true => byte_at(&text, line, column - 2).filter(|&b| text[b..].starts_with("@-")),
            false => None,
        };
        let Some(at) = at else {
            return Err(e);
        };
        // Read as `@>`, one token of the same width, then named again.
        text.to_mut().replace_range(at + 1..at + 2, ">");
        read.push(Location::new(line, column - 2));
    }
}

/// `read_tokens`'s tokens alone.
pub(crate) fn read_plain(sql: &str) -> std::result::Result<Vec<Token>, TokenizerError> {
    Ok(read_tokens(sql)?.into_iter().map(|t| t.token).collect())
}

/// The byte of `text` at a line and a column, each counted from 1, the column in characters.
fn byte_at(text: &str, line: u64, column: u64) -> Option<usize> {
    if line == 0 || column == 0 {
        return None;
    }
    let start: usize = text.split_inclusive('\n').take(line as usize - 1).map(str::len).sum();
    let l = text[start..].split('\n').next()?;
    l.char_indices().nth(column as usize - 1).map(|(b, _)| start + b)
}

/// The characters PostgreSQL's lexer reads an operator in.
const OPERATOR_CHARS: &str = "+-*/<>=~!@#%^&|`?";

/// Every run of operator characters, its tokens touching, read as PostgreSQL's lexer reads it: one
/// operator, a trailing `+` or `-` let go where the run holds none of `~!@#%^&|`?`, what is let go
/// read again the same way (`=-=`, `*!=`, `||-`, `@>-`; `>=-` is `>=` and `-`). A part that is one
/// of sqlparser's tokens stays it; any other is one operator. Where the parts fall on the tokens'
/// own ends, they stay as sqlparser read them, and so does a run a comment begins inside, and
/// `@@@`, read as the one operator it is from sqlparser's `@@` and a prefix `@` touching.
fn operators_joined(sql: &str, tokens: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let lines: Vec<Vec<char>> = sql.lines().map(|l| l.chars().collect()).collect();
    let text = |t: &TokenWithSpan| -> Option<String> {
        let (s, e) = (t.span.start, t.span.end);
        if s.line != e.line || s.line == 0 || s.column == 0 || e.column <= s.column {
            return None;
        }
        let line = lines.get(s.line as usize - 1)?;
        let read: String = line.get(s.column as usize - 1..e.column as usize - 1)?.iter().collect();
        read.chars().all(|c| OPERATOR_CHARS.contains(c)).then_some(read)
    };
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        let Some(first) = text(&tokens[i]) else {
            out.push(tokens[i].clone());
            i += 1;
            continue;
        };
        let mut run: Vec<char> = first.chars().collect();
        let mut ends = vec![run.len()];
        let mut j = i + 1;
        while let Some(t) = tokens.get(j).filter(|t| t.span.start == tokens[j - 1].span.end) {
            let Some(s) = text(t) else { break };
            run.extend(s.chars());
            ends.push(run.len());
            j += 1;
        }
        let parts = lexed(&run);
        let at = |n: usize| ends.contains(&n);
        let mut cut = 0;
        let matched = run == ['@', '@', '@'];
        if parts.is_empty()
            || matched
            || (parts.len() == j - i && parts.iter().all(|&n| { cut += n; at(cut) }))
        {
            out.extend(tokens[i..j].iter().cloned());
            i = j;
            continue;
        }
        let start = tokens[i].span.start;
        let mut from = 0;
        for n in parts {
            let s: String = run[from..from + n].iter().collect();
            let span = sqlparser::tokenizer::Span::new(
                sqlparser::tokenizer::Location::new(start.line, start.column + from as u64),
                sqlparser::tokenizer::Location::new(start.line, start.column + (from + n) as u64),
            );
            out.push(TokenWithSpan::new(operator_token(&s), span));
            from += n;
        }
        i = j;
    }
    out
}

/// A run of operator characters cut into the operators PostgreSQL's lexer reads in it, each by its
/// length; none where a comment begins inside it, which sqlparser has read already.
fn lexed(run: &[char]) -> Vec<usize> {
    if run.windows(2).any(|w| w == ['/', '*'] || w == ['-', '-']) {
        return Vec::new();
    }
    let mut parts = Vec::new();
    let mut at = 0;
    while at < run.len() {
        let rest = &run[at..];
        let mut n = rest.len();
        if n > 1 && matches!(rest[n - 1], '+' | '-') && !rest[..n - 1].iter().any(|c| "~!@#^&|`?%".contains(*c)) {
            n -= 1;
            while n > 1 && matches!(rest[n - 1], '+' | '-') {
                n -= 1;
            }
        }
        parts.push(n);
        at += n;
    }
    parts
}

/// The token an operator of PostgreSQL's lexer is: sqlparser's own where it reads the text as one
/// token, otherwise one operator of that name.
fn operator_token(s: &str) -> Token {
    let read = Tokenizer::new(&PostgreSqlDialect {}, s).tokenize();
    match read.as_deref() {
        Ok([t]) => t.clone(),
        _ => Token::CustomBinaryOperator(s.into()),
    }
}

/// Each `CURRENT_SCHEMA` and `CURRENT_ROLE` written without parentheses read as PostgreSQL's
/// grammar reads it, a call of `current_schema()` or `current_role()`: a word of its own, unquoted,
/// neither part of a qualified name nor a label after AS. sqlparser reads it as a column's name.
fn schema_calls(t: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let solid: Vec<usize> = (0..t.len())
        .filter(|&i| !matches!(t[i].token, Token::Whitespace(_)))
        .collect();
    let at = |j: Option<usize>| j.and_then(|j| solid.get(j)).map(|&i| &t[i].token);
    let called: Vec<usize> = (0..solid.len())
        .filter(|&j| {
            matches!(&t[solid[j]].token, Token::Word(w)
                if w.quote_style.is_none()
                    && (w.value.eq_ignore_ascii_case("current_schema")
                        || w.value.eq_ignore_ascii_case("current_role")))
        })
        .filter(|&j| {
            let before = at(j.checked_sub(1));
            !matches!(at(Some(j + 1)), Some(Token::LParen | Token::Period))
                && !matches!(before, Some(Token::Period))
                && !matches!(before, Some(Token::Word(w)) if w.quote_style.is_none() && w.keyword == Keyword::AS)
        })
        .map(|j| solid[j])
        .collect();
    if called.is_empty() {
        return t;
    }
    let mut out = Vec::with_capacity(t.len() + 2 * called.len());
    for (i, x) in t.into_iter().enumerate() {
        let span = x.span;
        out.push(x);
        if called.contains(&i) {
            out.push(TokenWithSpan::new(Token::LParen, span));
            out.push(TokenWithSpan::new(Token::RParen, span));
        }
    }
    out
}

/// A string after a type's name where an expression begins, a literal of that type as PostgreSQL's
/// grammar reads it (`func_name Sconst`), written as the string cast to the name: sqlparser reads a
/// name it holds no type of as a column, the string after it as the column's alias, and stops at
/// an alias after that. A name sqlparser reads as a type is left to it; so are a COPY's options, an
/// OPTIONS list and the arguments of an XML or JSON call, whose words stand before their strings.
fn typed_strings(t: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let solid: Vec<usize> = (0..t.len())
        .filter(|&i| !matches!(t[i].token, Token::Whitespace(_)))
        .collect();
    let word = |j: usize| match &t[solid[j]].token {
        Token::Word(w) if w.quote_style.is_none() => Some(w),
        _ => None,
    };
    if solid.is_empty() || word(0).is_some_and(|w| w.keyword == Keyword::COPY) {
        return t;
    }
    // A name a type may have: a word PostgreSQL's grammar reserves for nothing else there.
    let named = |j: usize| match &t[solid[j]].token {
        Token::Word(w) if w.quote_style == Some('"') => true,
        Token::Word(w) if w.quote_style.is_none() => {
            super::spelled::keyword(&w.value, crate::regs::LATEST).is_none_or(|(c, _)| matches!(c, 'U' | 'T'))
        }
        _ => false,
    };
    // Where an expression begins, after a token.
    let begins = |j: usize| match &t[solid[j]].token {
        Token::LParen | Token::Comma | Token::LBracket => true,
        Token::Eq | Token::DoubleEq | Token::Neq | Token::Lt | Token::Gt | Token::LtEq | Token::GtEq
        | Token::Plus | Token::Minus | Token::Mul | Token::Div | Token::Mod | Token::StringConcat
        | Token::CustomBinaryOperator(_) => true,
        Token::Word(w) if w.quote_style.is_none() => matches!(
            w.keyword,
            Keyword::SELECT | Keyword::DISTINCT | Keyword::WHERE | Keyword::AND | Keyword::OR
                | Keyword::NOT | Keyword::WHEN | Keyword::THEN | Keyword::ELSE | Keyword::ON
                | Keyword::HAVING | Keyword::RETURNING | Keyword::BY | Keyword::DEFAULT
                | Keyword::RETURN | Keyword::BETWEEN
        ),
        _ => false,
    };
    // The parentheses whose words stand before their strings, by the place of each one's opening.
    let mut apart: Vec<(usize, usize)> = Vec::new();
    let mut open: Vec<(usize, bool)> = Vec::new();
    for j in 0..solid.len() {
        match t[solid[j]].token {
            Token::LParen => {
                let kept = j > 0
                    && word(j - 1).is_some_and(|w| {
                        let v = w.value.to_ascii_lowercase();
                        w.keyword == Keyword::OPTIONS || v.starts_with("xml") || v.starts_with("json")
                    });
                open.push((j, kept));
            }
            Token::RParen => {
                if let Some((o, true)) = open.pop() {
                    apart.push((o, j));
                }
            }
            _ => {}
        }
    }
    let mut swaps: Vec<(usize, usize, usize)> = Vec::new();
    for j in 1..solid.len() {
        if !matches!(t[solid[j]].token, Token::SingleQuotedString(_)) || !named(j - 1) {
            continue;
        }
        let mut s = j - 1;
        while s >= 2 && t[solid[s - 1]].token == Token::Period && named(s - 2) {
            s -= 2;
        }
        if s == 0 || !begins(s - 1) || apart.iter().any(|&(o, c)| o < s && s < c) {
            continue;
        }
        // NOT before LIKE, ILIKE or SIMILAR is the operator's, as PostgreSQL's lexer reads it
        // (`NOT_LA`), and begins no expression.
        let negating = word(s - 1).is_some_and(|w| w.keyword == Keyword::NOT)
            && word(s).is_some_and(|w| matches!(w.keyword, Keyword::LIKE | Keyword::ILIKE | Keyword::SIMILAR));
        if negating {
            continue;
        }
        let name: String = (s..j).map(|k| t[solid[k]].token.to_string()).collect();
        let custom = Parser::new(&PostgreSqlDialect {})
            .try_with_sql(&name)
            .and_then(|mut p| p.parse_data_type())
            .is_ok_and(|d| matches!(d, sqlparser::ast::DataType::Custom(..)));
        if custom {
            swaps.push((solid[s], solid[j - 1], solid[j]));
        }
    }
    if swaps.is_empty() {
        return t;
    }
    let mut out = Vec::with_capacity(t.len() + swaps.len());
    let mut i = 0;
    for (first, last, string) in swaps {
        out.extend_from_slice(&t[i..first]);
        let span = t[string].span;
        out.push(t[string].clone());
        out.push(TokenWithSpan::new(Token::DoubleColon, span));
        out.extend(t[first..=last].iter().filter(|x| !matches!(x.token, Token::Whitespace(_))).cloned());
        i = string + 1;
    }
    out.extend_from_slice(&t[i..]);
    out
}

/// A string that begins a frame's offset, of no type as PostgreSQL's grammar reads it, put in
/// parentheses: sqlparser reads a string there as an INTERVAL's. An offset begins after ROWS, RANGE
/// or GROUPS, after their BETWEEN, and after the AND that follows a bound.
fn frame_strings(t: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let solid: Vec<usize> = (0..t.len())
        .filter(|&i| !matches!(t[i].token, Token::Whitespace(_)))
        .collect();
    let word = |j: usize, ks: &[Keyword]| {
        matches!(&t[solid[j]].token, Token::Word(w) if w.quote_style.is_none() && ks.contains(&w.keyword))
    };
    let units = [Keyword::ROWS, Keyword::RANGE, Keyword::GROUPS];
    let bounds = [Keyword::PRECEDING, Keyword::FOLLOWING, Keyword::ROW];
    let wrapped: Vec<usize> = (1..solid.len())
        .filter(|&j| matches!(t[solid[j]].token, Token::SingleQuotedString(_)))
        .filter(|&j| {
            word(j - 1, &units)
                || (j > 1 && word(j - 1, &[Keyword::BETWEEN]) && word(j - 2, &units))
                || (j > 1 && word(j - 1, &[Keyword::AND]) && word(j - 2, &bounds))
        })
        .map(|j| solid[j])
        .collect();
    if wrapped.is_empty() {
        return t;
    }
    let mut out = Vec::with_capacity(t.len() + 2 * wrapped.len());
    for (i, x) in t.into_iter().enumerate() {
        match wrapped.contains(&i) {
            true => {
                let span = x.span;
                out.push(TokenWithSpan::new(Token::LParen, span));
                out.push(x);
                out.push(TokenWithSpan::new(Token::RParen, span));
            }
            false => out.push(x),
        }
    }
    out
}

/// Each `TABLE name` that begins a query, read as PostgreSQL's grammar reads it, `SELECT * FROM
/// name`: a statement's own, one in parentheses, an arm of a set operation, the question after a
/// WITH's queries, and an INSERT's rows. sqlparser reads `TABLE` itself three tokens at a time, the
/// name's quotes lost.
fn table_queries(mut t: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let solid: Vec<usize> = (0..t.len())
        .filter(|&i| !matches!(t[i].token, Token::Whitespace(_)))
        .collect();
    let word = |i: usize, k: Keyword| matches!(&t[i].token, Token::Word(w) if w.quote_style.is_none() && w.keyword == k);
    // The place among `solid` of the parenthesis that opens the one closing at `at`.
    let opening = |at: usize| -> Option<usize> {
        let mut depth = 0usize;
        for j in (0..=at).rev() {
            match t[solid[j]].token {
                Token::RParen => depth += 1,
                Token::LParen => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(j);
                    }
                }
                _ => {}
            }
        }
        None
    };
    // Whether what stands before `at` (exclusive) back to an INSERT's INTO is its target: names, an
    // alias, a column list and OVERRIDING … VALUE.
    let after_insert_target = |at: usize| -> bool {
        let mut j = at;
        while j > 0 {
            j -= 1;
            let i = solid[j];
            match &t[i].token {
                Token::RParen => match opening(j) {
                    Some(o) => j = o,
                    None => return false,
                },
                Token::Word(_) if word(i, Keyword::INTO) => {
                    return j > 0 && word(solid[j - 1], Keyword::INSERT);
                }
                Token::Word(w)
                    if w.quote_style.is_some()
                        || !matches!(
                            w.keyword,
                            Keyword::SELECT
                                | Keyword::VALUES
                                | Keyword::FROM
                                | Keyword::WHERE
                                | Keyword::SET
                                | Keyword::TABLE
                        ) => {}
                Token::Period => {}
                _ => return false,
            }
        }
        false
    };
    let mut starts = Vec::new();
    for (j, &i) in solid.iter().enumerate() {
        if !word(i, Keyword::TABLE)
            || !solid
                .get(j + 1)
                .is_some_and(|&n| matches!(t[n].token, Token::Word(_)))
        {
            continue;
        }
        let begins = match j.checked_sub(1).map(|p| (p, solid[p])) {
            None => true,
            Some((_, p)) if matches!(t[p].token, Token::LParen | Token::SemiColon) => true,
            Some((_, p))
                if [Keyword::UNION, Keyword::INTERSECT, Keyword::EXCEPT]
                    .into_iter()
                    .any(|k| word(p, k)) =>
            {
                true
            }
            Some((pj, p)) if word(p, Keyword::ALL) || word(p, Keyword::DISTINCT) => pj
                .checked_sub(1)
                .is_some_and(|q| {
                    [Keyword::UNION, Keyword::INTERSECT, Keyword::EXCEPT]
                        .into_iter()
                        .any(|k| word(solid[q], k))
                }),
            Some((pj, p)) if matches!(t[p].token, Token::RParen) => {
                // A WITH query's body closes before it, or an INSERT's column list.
                let cte = opening(pj).and_then(|o| o.checked_sub(1)).is_some_and(|b| {
                    word(solid[b], Keyword::AS) || word(solid[b], Keyword::MATERIALIZED)
                });
                cte || after_insert_target(j)
            }
            Some(_) => after_insert_target(j),
        };
        if begins {
            starts.push(i);
        }
    }
    for i in starts.into_iter().rev() {
        let span = t[i].span;
        let made = |token: Token| TokenWithSpan::new(token, span);
        let keyword = |value: &str, keyword: Keyword| {
            Token::Word(Word {
                value: value.into(),
                quote_style: None,
                keyword,
            })
        };
        let space = || Token::Whitespace(sqlparser::tokenizer::Whitespace::Space);
        t.splice(
            i..=i,
            [
                made(keyword("SELECT", Keyword::SELECT)),
                made(space()),
                made(Token::Mul),
                made(space()),
                made(keyword("FROM", Keyword::FROM)),
            ],
        );
    }
    t
}

/// The name of the call an UPDATE's subscripted assignment is read as: the column, the value, then
/// each subscript, or a slice's bounds inside a call of `SLICED`, a bound left out a call of
/// `OMITTED`.
pub(super) const ASSIGNED: &str = "\u{3}assigned";
pub(super) const SLICED: &str = "\u{3}sliced";
pub(super) const OMITTED: &str = "\u{3}omitted";
/// The value of a subscripted assignment written DEFAULT, which PostgreSQL refuses.
pub(super) const DEFAULTED: &str = "\u{3}default";
/// What begins and parts an INSERT's subscripted target column, read as one name: the column, then
/// its subscripts as arguments of `ASSIGNED`.
pub(super) const SUBSCRIPTED: char = '\u{3}';

/// The refusal of DEFAULT assigned to a subscripted column.
pub(super) fn default_refused() -> Error {
    Error::coded("0A000", "cannot set an array element to DEFAULT")
}

/// An INSERT's target column, read from the name `columns_subscripted` writes: the column's name,
/// and its subscripts as arguments of `ASSIGNED`, joined; none for a column not subscripted.
pub(super) fn subscripted_target(n: &sqlparser::ast::ObjectName) -> Option<(sqlparser::ast::Ident, String)> {
    let [part] = n.0.as_slice() else {
        return None;
    };
    let mut parts = part.as_ident()?.value.strip_prefix(SUBSCRIPTED)?.splitn(2, SUBSCRIPTED);
    let (column, subs) = (parts.next()?, parts.next()?);
    let column = match column.strip_prefix('"') {
        Some(q) => sqlparser::ast::Ident::with_quote('"', q.trim_end_matches('"').replace("\"\"", "\"")),
        None => sqlparser::ast::Ident::new(column),
    };
    Some((column, subs.to_string()))
}

/// Each subscripted column an INSERT names, `p[0]`, read as one name holding the column and its
/// subscripts (`subscripted_target`): sqlparser reads no subscript there.
fn columns_subscripted(mut t: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let solid: Vec<usize> = (0..t.len())
        .filter(|&i| !matches!(t[i].token, Token::Whitespace(_)))
        .collect();
    let word = |i: usize, k: Keyword| matches!(&t[i].token, Token::Word(w) if w.quote_style.is_none() && w.keyword == k);
    let Some(into) = (1..solid.len())
        .find(|&j| word(solid[j], Keyword::INTO) && word(solid[j - 1], Keyword::INSERT))
    else {
        return t;
    };
    // The column list: after the table's name and its alias, before the rows.
    let mut j = into + 1;
    while solid.get(j).is_some_and(|&i| match &t[i].token {
        Token::Word(w) => {
            w.quote_style.is_some()
                || !matches!(
                    w.keyword,
                    Keyword::VALUES
                        | Keyword::SELECT
                        | Keyword::WITH
                        | Keyword::DEFAULT
                        | Keyword::TABLE
                )
        }
        Token::Period => true,
        _ => false,
    }) {
        j += 1;
    }
    if !solid.get(j).is_some_and(|&i| t[i].token == Token::LParen) {
        return t;
    }
    let mut swaps: Vec<(usize, usize, String)> = Vec::new();
    let mut k = j + 1;
    while let Some(&c) = solid.get(k) {
        let Token::Word(_) = &t[c].token else { break };
        let mut n = k + 1;
        let mut subs = Vec::new();
        while solid.get(n).is_some_and(|&s| t[s].token == Token::LBracket) {
            let mut depth = 0i32;
            let Some(m) = (n..solid.len()).find(|&m| {
                match t[solid[m]].token {
                    Token::LBracket => depth += 1,
                    Token::RBracket => depth -= 1,
                    _ => {}
                }
                depth == 0
            }) else {
                return t;
            };
            let inner: String = t[solid[n] + 1..solid[m]].iter().map(|x| crate::ddl::token_written(&x.token)).collect();
            subs.push(subscript_arg(&inner));
            n = m + 1;
        }
        if !subs.is_empty() {
            let name = format!(
                "{SUBSCRIPTED}{}{SUBSCRIPTED}{}",
                t[c].token,
                subs.join(", ")
            );
            swaps.push((c, solid.get(n).copied().unwrap_or(t.len()), name));
        }
        match solid.get(n) {
            Some(&s) if t[s].token == Token::Comma => k = n + 1,
            _ => break,
        }
    }
    for (from, to, name) in swaps.into_iter().rev() {
        let span = t[from].span;
        let named = Token::Word(Word {
            value: name,
            quote_style: Some('"'),
            keyword: Keyword::NoKeyword,
        });
        t.splice(from..to, [TokenWithSpan::new(named, span)]);
    }
    t
}

/// Each SET of an UPDATE, or of ON CONFLICT DO UPDATE, assigning a list of columns in parentheses
/// from a row of as many values, `(a, b) = (1, 2)` or `= ROW(1, 2)`, read as PostgreSQL's parser
/// reads it, each column assigned its value in turn: `a = 1, b = 2`. Any other source, a sub-SELECT
/// among them, is left as it is, each column's subscripts left out, to be refused as PostgreSQL
/// refuses it.
fn tuples_assigned(t: Vec<TokenWithSpan>) -> std::result::Result<Vec<TokenWithSpan>, TokenizerError> {
    let solid: Vec<usize> = (0..t.len())
        .filter(|&i| !matches!(t[i].token, Token::Whitespace(_)))
        .collect();
    let word = |i: usize, k: Keyword| matches!(&t[i].token, Token::Word(w) if w.quote_style.is_none() && w.keyword == k);
    let text = |from: usize, to: usize| -> String {
        t[from..to].iter().map(|x| crate::ddl::token_written(&x.token)).collect()
    };
    // The place among `solid` of the parenthesis closing the one at `open`, and each item between
    // them at its depth, by its first and last places.
    let closing = |open: usize| -> Option<(usize, Vec<(usize, usize)>)> {
        let mut depth = 0i32;
        let mut items = Vec::new();
        let mut from = open + 1;
        for m in open..solid.len() {
            match t[solid[m]].token {
                Token::LParen | Token::LBracket => depth += 1,
                Token::RParen | Token::RBracket => {
                    depth -= 1;
                    if depth == 0 {
                        if from < m {
                            items.push((from, m));
                        }
                        return Some((m, items));
                    }
                }
                Token::Comma if depth == 1 => {
                    items.push((from, m));
                    from = m + 1;
                }
                _ => {}
            }
        }
        None
    };
    let mut swaps: Vec<(usize, usize, String)> = Vec::new();
    for j in 0..solid.len() {
        if update_of(&t, &solid, j).is_none() {
            continue;
        }
        let mut k = j + 1;
        while let Some(&c) = solid.get(k) {
            // An assignment of one column: to a comma at its depth, or a word ending the list.
            if t[c].token != Token::LParen {
                let mut depth = 0i32;
                while let Some(&s) = solid.get(k) {
                    match &t[s].token {
                        Token::LParen | Token::LBracket => depth += 1,
                        Token::RParen | Token::RBracket => depth -= 1,
                        Token::Comma | Token::SemiColon if depth == 0 => break,
                        Token::Word(w)
                            if depth == 0
                                && w.quote_style.is_none()
                                && matches!(w.keyword, Keyword::WHERE | Keyword::FROM | Keyword::RETURNING) =>
                        {
                            break
                        }
                        _ => {}
                    }
                    k += 1;
                }
            } else {
                let Some((m, targets)) = closing(k) else { break };
                if !solid.get(m + 1).is_some_and(|&e| t[e].token == Token::Eq) {
                    break;
                }
                let at = m + 2;
                let row = if solid.get(at).is_some_and(|&r| word(r, Keyword::ROW))
                    && solid.get(at + 1).is_some_and(|&p| t[p].token == Token::LParen)
                {
                    closing(at + 1).map(|(end, values)| (end, values, true))
                } else if solid.get(at).is_some_and(|&p| t[p].token == Token::LParen) {
                    closing(at).map(|(end, values)| (end, values, false))
                } else {
                    None
                };
                let query = |v: &[(usize, usize)]| {
                    v.first().is_some_and(|&(f, _)| {
                        matches!(&t[solid[f]].token, Token::Word(w) if w.quote_style.is_none()
                            && matches!(w.keyword, Keyword::SELECT | Keyword::WITH | Keyword::VALUES | Keyword::TABLE))
                            || t[solid[f]].token == Token::LParen
                    })
                };
                let end = match &row {
                    Some((end, values, explicit))
                        if values.len() == targets.len()
                            && (*explicit || values.len() > 1)
                            && !query(values) =>
                    {
                        let made: Vec<String> = targets
                            .iter()
                            .zip(values)
                            .map(|(&(tf, tl), &(vf, vl))| {
                                format!(
                                    "{} = {}",
                                    text(solid[tf], solid[tl - 1] + 1).trim(),
                                    text(solid[vf], solid[vl - 1] + 1).trim()
                                )
                            })
                            .collect();
                        swaps.push((c, solid[*end] + 1, made.join(", ")));
                        *end
                    }
                    other => {
                        // Left as it is, each column without its subscripts.
                        for &(tf, tl) in &targets {
                            if tl > tf + 1 && t[solid[tf + 1]].token == Token::LBracket {
                                swaps.push((solid[tf] + 1, solid[tl - 1] + 1, String::new()));
                            }
                        }
                        match other {
                            Some((end, _, _)) => *end,
                            None => break,
                        }
                    }
                };
                k = end + 1;
            }
            match solid.get(k) {
                Some(&s) if t[s].token == Token::Comma => k += 1,
                _ => break,
            }
        }
    }
    if swaps.is_empty() {
        return Ok(t);
    }
    swaps.sort_by_key(|s| std::cmp::Reverse(s.0));
    let mut t = t;
    for (from, to, with) in swaps {
        let span = t[from].span;
        let made: Vec<TokenWithSpan> = read_plain(&with)?
            .into_iter()
            .map(|token| TokenWithSpan::new(token, span))
            .collect();
        t.splice(from..to, made);
    }
    Ok(t)
}

/// The place among `solid` of the UPDATE whose SET stands at `j`, an UPDATE's own or ON CONFLICT DO
/// UPDATE's; none where `j` is no such SET.
fn update_of(t: &[TokenWithSpan], solid: &[usize], j: usize) -> Option<usize> {
    let word = |i: usize, k: Keyword| matches!(&t[i].token, Token::Word(w) if w.quote_style.is_none() && w.keyword == k);
    if !word(solid[j], Keyword::SET) {
        return None;
    }
    let mut k = j;
    while k > 0 && k + 8 >= j {
        k -= 1;
        let p = solid[k];
        if word(p, Keyword::UPDATE) {
            return Some(k);
        }
        if !matches!(&t[p].token, Token::Word(_) | Token::Period | Token::Mul) {
            return None;
        }
    }
    None
}

/// A subscript's text between its brackets as an argument of `ASSIGNED`: an index in parentheses,
/// a slice a call of `SLICED` on its bounds, each a call of OMITTED where it is left out.
fn subscript_arg(inner: &str) -> String {
    let mut d = 0i32;
    let mut colon = None;
    for (ci, ch) in inner.char_indices() {
        match ch {
            '(' | '[' => d += 1,
            ')' | ']' => d -= 1,
            ':' if d == 0 && !inner[ci..].starts_with("::") && !inner[..ci].ends_with(':') => {
                colon = Some(ci);
                break;
            }
            _ => {}
        }
    }
    match colon {
        Some(ci) => {
            let bound = |s: &str| match s.trim() {
                "" => format!("\"{OMITTED}\"()"),
                b => format!("({b})"),
            };
            format!(
                "\"{SLICED}\"({}, {})",
                bound(&inner[..ci]),
                bound(&inner[ci + 1..])
            )
        }
        None => format!("({inner})"),
    }
}

/// Each subscripted column an UPDATE's SET, or ON CONFLICT DO UPDATE's, assigns, read as PostgreSQL
/// reads it, the column given the value the assignment makes of it: `SET p[0] = 1` as `SET p =
/// ASSIGNED(p, 1, 0)`, and the assignments to one column, in their order, as one (`SET p[0] = 1, p[1]
/// = 2` as `SET p = ASSIGNED(ASSIGNED(p, 1, 0), 2, 1)`). sqlparser reads no subscript there.
fn subscripts_assigned(t: Vec<TokenWithSpan>) -> std::result::Result<Vec<TokenWithSpan>, TokenizerError> {
    let solid: Vec<usize> = (0..t.len())
        .filter(|&i| !matches!(t[i].token, Token::Whitespace(_)))
        .collect();
    let word = |i: usize, k: Keyword| matches!(&t[i].token, Token::Word(w) if w.quote_style.is_none() && w.keyword == k);
    let text = |from: usize, to: usize| -> String {
        t[from..to].iter().map(|x| crate::ddl::token_written(&x.token)).collect()
    };
    // The name the table a write names goes by, its name read from `at` among `solid`: its alias,
    // else the last part of its name.
    let target = |mut at: usize| -> Option<String> {
        if solid.get(at).is_some_and(|&i| word(i, Keyword::ONLY)) {
            at += 1;
        }
        let mut last = None;
        while let Some(&i) = solid.get(at) {
            let Token::Word(_) = &t[i].token else { break };
            last = Some(t[i].token.to_string());
            if solid.get(at + 1).is_some_and(|&p| t[p].token == Token::Period) {
                at += 2;
            } else {
                at += 1;
                break;
            }
        }
        if solid.get(at).is_some_and(|&i| t[i].token == Token::Mul) {
            at += 1;
        }
        match solid.get(at) {
            Some(&i) if word(i, Keyword::AS) => solid.get(at + 1).map(|&a| t[a].token.to_string()),
            Some(&i)
                if matches!(&t[i].token, Token::Word(w) if w.quote_style.is_some() || w.keyword == Keyword::NoKeyword) =>
            {
                Some(t[i].token.to_string())
            }
            _ => last,
        }
    };
    // Each SET of an UPDATE, after the table it names, or of ON CONFLICT DO UPDATE, and the name
    // the table written goes by.
    let mut sets = Vec::new();
    for j in 0..solid.len() {
        let Some(u) = update_of(&t, &solid, j) else { continue };
        let named = match u.checked_sub(1).filter(|&d| word(solid[d], Keyword::DO)) {
            // The INSERT's own table.
            Some(d) => (1..d)
                .rev()
                .find(|&n| word(solid[n], Keyword::INTO) && word(solid[n - 1], Keyword::INSERT))
                .and_then(|n| target(n + 1)),
            None => target(u + 1),
        };
        sets.push((j, named));
    }
    let mut swaps: Vec<(usize, usize, String)> = Vec::new();
    for (j, named) in sets {
        // Its assignments: each a column, its subscripts, and its value's tokens, to a comma or a
        // word that ends the list at its depth.
        struct One {
            from: usize,
            to: usize,
            column: String,
            subs: Vec<String>,
            value: String,
        }
        let mut list: Vec<One> = Vec::new();
        let mut k = j + 1;
        loop {
            let Some(&c) = solid.get(k) else { break };
            let Token::Word(_) = &t[c].token else { break };
            let column = t[c].token.to_string();
            let mut n = k + 1;
            let mut subs = Vec::new();
            while solid.get(n).is_some_and(|&s| t[s].token == Token::LBracket) {
                let open = solid[n];
                let mut depth = 0i32;
                let mut close = None;
                for (m, &s) in solid.iter().enumerate().skip(n) {
                    match t[s].token {
                        Token::LBracket => depth += 1,
                        Token::RBracket => {
                            depth -= 1;
                            if depth == 0 {
                                close = Some(m);
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                let Some(m) = close else { break };
                subs.push(subscript_arg(&text(open + 1, solid[m])));
                n = m + 1;
            }
            let Some(&eq) = solid.get(n) else { break };
            if t[eq].token != Token::Eq {
                break;
            }
            // The value: to a comma at its depth, a word that ends the list, a parenthesis closing
            // past it, or the end.
            let mut depth = 0i32;
            let mut end = n + 1;
            while let Some(&s) = solid.get(end) {
                match &t[s].token {
                    Token::LParen | Token::LBracket => depth += 1,
                    Token::RParen | Token::RBracket if depth == 0 => break,
                    Token::RParen | Token::RBracket => depth -= 1,
                    Token::Comma | Token::SemiColon if depth == 0 => break,
                    Token::Word(w)
                        if depth == 0
                            && w.quote_style.is_none()
                            && matches!(
                                w.keyword,
                                Keyword::WHERE | Keyword::FROM | Keyword::RETURNING
                            ) =>
                    {
                        break
                    }
                    _ => {}
                }
                end += 1;
            }
            let last = solid.get(end).copied().unwrap_or(t.len());
            let value = text(solid[n] + 1, last).trim().to_string();
            list.push(One {
                from: c,
                to: last,
                column,
                value: match value.eq_ignore_ascii_case("default") && !subs.is_empty() {
                    true => format!("\"{DEFAULTED}\"()"),
                    false => value,
                },
                subs,
            });
            match solid.get(end) {
                Some(&s) if t[s].token == Token::Comma => k = end + 1,
                _ => break,
            }
        }
        if list.iter().all(|a| a.subs.is_empty()) {
            continue;
        }
        // Each column's subscripted assignments made one, where its first stands; the rest gone,
        // with the comma before each.
        let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for (a, one) in list.iter().enumerate() {
            if one.subs.is_empty() {
                continue;
            }
            match seen.get(&one.column) {
                None => {
                    seen.insert(one.column.clone(), a);
                    // The column's own value, of the row the write changes.
                    let mut made = match &named {
                        Some(n) => format!("{n}.{}", one.column),
                        None => one.column.clone(),
                    };
                    for later in list[a..]
                        .iter()
                        .filter(|o| o.column == one.column && !o.subs.is_empty())
                    {
                        made = format!(
                            "\"{ASSIGNED}\"({made}, {}, {})",
                            later.value,
                            later.subs.join(", ")
                        );
                    }
                    swaps.push((one.from, one.to, format!("{} = {made}", one.column)));
                }
                Some(_) => {
                    let before = list[a - 1].to;
                    swaps.push((before, one.to, String::new()));
                }
            }
        }
    }
    if swaps.is_empty() {
        return Ok(t);
    }
    swaps.sort_by_key(|s| std::cmp::Reverse(s.0));
    let mut t = t;
    for (from, to, with) in swaps {
        let span = t[from].span;
        let made: Vec<TokenWithSpan> = read_plain(&with)?
            .into_iter()
            .map(|token| TokenWithSpan::new(token, span))
            .collect();
        t.splice(from..to, made);
    }
    Ok(t)
}

/// The name of the call a row's expansion, `(x).*`, is read as, its row the one argument: written out
/// as the row's fields where a select list, a ROW or a VALUES list holds it, once the types it reads
/// are known (`fields_written`), and refused anywhere else, as PostgreSQL refuses it.
pub(super) const EXPANDED: &str = "\u{3}expanded";

/// Each `(x).*` read as a call of `EXPANDED` on `x`: sqlparser reads no star after a parenthesis. A
/// star after a call's parentheses is left, as PostgreSQL's grammar reads none there.
fn rows_expanded(mut t: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    loop {
        let solid: Vec<usize> = (0..t.len())
            .filter(|&i| !matches!(t[i].token, Token::Whitespace(_)))
            .collect();
        let found = (2..solid.len()).find_map(|k| {
            if t[solid[k]].token != Token::Mul
                || t[solid[k - 1]].token != Token::Period
                || t[solid[k - 2]].token != Token::RParen
            {
                return None;
            }
            let mut depth = 0i32;
            let open = (0..=k - 2).rev().find(|&j| {
                match t[solid[j]].token {
                    Token::RParen => depth += 1,
                    Token::LParen => depth -= 1,
                    _ => {}
                }
                depth == 0
            })?;
            let called = open > 0
                && matches!(&t[solid[open - 1]].token,
                    Token::Word(w) if w.quote_style.is_some() || w.keyword == Keyword::NoKeyword);
            (!called).then_some((solid[open], solid[k - 2], solid[k]))
        });
        let Some((open, close, star)) = found else {
            return t;
        };
        t.drain(close + 1..=star);
        let name = Token::Word(Word {
            value: EXPANDED.into(),
            quote_style: Some('"'),
            keyword: Keyword::NoKeyword,
        });
        let span = t[open].span;
        t.insert(open, TokenWithSpan::new(name, span));
    }
}

/// The row an expression expands, `x` of `(x).*`, through its parentheses; none where it expands
/// none.
pub(super) fn expanded(e: &Expr) -> Option<&FunctionArgExpr> {
    let mut e = e;
    while let Expr::Nested(x) = e {
        e = x;
    }
    let Expr::Function(f) = e else {
        return None;
    };
    let [part] = f.name.0.as_slice() else {
        return None;
    };
    if part.as_ident()?.value != EXPANDED {
        return None;
    }
    let FunctionArguments::List(l) = &f.args else {
        return None;
    };
    match l.args.as_slice() {
        [FunctionArg::Unnamed(a)] => Some(a),
        _ => None,
    }
}

/// Whether a statement expands a row anywhere.
pub(super) fn expands_rows<V: sqlparser::ast::Visit>(v: &V) -> bool {
    sqlparser::ast::visit_expressions(v, |e| match expanded(e) {
        Some(_) => std::ops::ControlFlow::Break(()),
        None => std::ops::ControlFlow::Continue(()),
    })
    .is_break()
}

/// PostgreSQL's refusal of a row's expansion where it stands for no list of values.
pub(super) fn expansion_refused() -> Error {
    Error::coded("0A000", "row expansion via \"*\" is not supported here")
}

/// The values a row's expansion stands for, each field of the row's composite type in its order,
/// `(x).f`, with its name; refused where the type is no composite, or a field is a literal of no
/// type, as PostgreSQL refuses them; none where the type is not known.
pub(super) fn fields_written(
    x: &Expr,
    ty: Option<ColumnType>,
    columns: &[super::typed::TypedColumn],
) -> Result<Option<Vec<(Expr, String)>>> {
    // A call of a set of records of no OUT parameters gives a record no type names.
    let mut bare = x;
    while let Expr::Nested(inner) = bare {
        bare = inner;
    }
    if matches!(bare, Expr::Function(f) if super::own::selected::records_of_none(f)) {
        return Err(Error::coded("42809", "record type has not been registered"));
    }
    let Some(ty) = ty else {
        return Ok(None);
    };
    if nameless(bare, columns)
        && (super::pipeline::anonymous_record(ty) || crate::composed::shapes(ty).is_some())
    {
        return Err(Error::coded("42809", "record type has not been registered"));
    }
    let ColumnType::Composed(r) = ty else {
        return Err(not_composite(ty));
    };
    let Composed::Record { fields, .. } = r.def() else {
        return Err(not_composite(ty));
    };
    if fields.iter().any(|f| f.domain.as_deref() == Some("unknown")) {
        return Err(Error::coded(
            "XX000",
            "failed to find conversion function from unknown to text",
        ));
    }
    let row = match x {
        Expr::Nested(_) => x.clone(),
        _ => Expr::Nested(Box::new(x.clone())),
    };
    Ok(Some(
        fields
            .iter()
            .map(|f| {
                let field = Expr::CompoundFieldAccess {
                    root: Box::new(row.clone()),
                    access_chain: vec![sqlparser::ast::AccessExpr::Dot(Expr::Identifier(
                        sqlparser::ast::Ident::with_quote('"', f.name.clone()),
                    ))],
                };
                (field, f.name.clone())
            })
            .collect(),
    ))
}

/// Whether a record standing as `x` over `columns` is one whose fields 18.6's parser does not know,
/// where it is of no named type: an element of an array or a field of a record but a relation's
/// whole row's, a call of unnest, COALESCE, NULLIF, GREATEST or LEAST, or a CASE.
pub(super) fn nameless(x: &Expr, columns: &[super::typed::TypedColumn]) -> bool {
    let mut bare = x;
    while let Expr::Nested(inner) = bare {
        bare = inner;
    }
    match bare {
        Expr::CompoundFieldAccess { root, access_chain } => {
            !(matches!(access_chain.as_slice(), [sqlparser::ast::AccessExpr::Dot(_)])
                && whole_row(root, columns))
        }
        Expr::Case { .. } => true,
        Expr::Function(f) => matches!(
            super::pipeline::function_name(f).as_str(),
            "unnest" | "coalesce" | "nullif" | "greatest" | "least"
        ),
        _ => false,
    }
}

/// Whether `x` over `columns` is a relation's whole row: a name no column in reach bears, or the row
/// of its columns it is read as.
pub(super) fn whole_row(x: &Expr, columns: &[super::typed::TypedColumn]) -> bool {
    let mut bare = x;
    while let Expr::Nested(inner) = bare {
        bare = inner;
    }
    let merged = |e: &Expr| {
        matches!(e, Expr::Identifier(i) if i.value.starts_with(super::pipeline::MERGED))
    };
    match bare {
        Expr::Identifier(i) => super::pipeline::naming(
            columns.iter().map(|(q, n, _)| (q.as_deref(), n.as_str())),
            None,
            &crate::catalog::ident(i),
        )
        .is_empty(),
        Expr::Tuple(parts) => !parts.is_empty() && parts.iter().all(merged),
        Expr::Function(f) => super::pipeline::function_name(f) == super::typed::WHOLE,
        _ => false,
    }
}

/// A VALUES list's rows with each row's expansion they hold written out as its fields' values, its
/// row typed over no column; none where no row holds one.
pub(super) fn values_written(
    rows: &[sqlparser::ast::Parens<Vec<Expr>>],
    release: u8,
) -> Result<Option<Vec<Vec<Expr>>>> {
    if !rows.iter().any(|r| r.content.iter().any(|e| expanded(e).is_some())) {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let mut row = Vec::with_capacity(r.content.len());
        for e in &r.content {
            let Some(a) = expanded(e) else {
                row.push(e.clone());
                continue;
            };
            let FunctionArgExpr::Expr(x) = a else {
                return Err(expansion_refused());
            };
            let types = super::pipeline::typed_on(x, &[], release)?;
            match fields_written(x, types.get(&(x as *const Expr)).copied(), &[])? {
                Some(fields) => row.extend(fields.into_iter().map(|(f, _)| f)),
                None => return Err(fields_unknown(x)),
            }
        }
        out.push(row);
    }
    Ok(Some(out))
}

/// The refusal of a row's expansion whose row's type the snail does not resolve before any row.
pub(super) fn fields_unknown(x: &Expr) -> Error {
    Error::new(format!(
        "({x}).*: the type of {x} is not known before its rows are read, so neither are its \
         fields: it is not read"
    ))
}

fn not_composite(ty: ColumnType) -> Error {
    Error::coded(
        "42809",
        format!("type {} is not composite", super::typed::type_name(ty)),
    )
}

/// What marks a call as carrying an operator before ANY, SOME or ALL: its name is this character and
/// the operator's.
const MARK: char = '\u{1}';

/// Each of these operators before ANY, SOME or ALL over an array: `=`, the array inside the call that
/// names it. Over a subquery it stays as it is, and sqlparser refuses it, naming it.
fn over_arrays(mut t: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let solid = |t: &[TokenWithSpan], from: usize| {
        (from..t.len()).find(|&i| !matches!(t[i].token, Token::Whitespace(_)))
    };
    let call = |text: String| Word {
        value: text,
        quote_style: Some('"'),
        keyword: Keyword::NoKeyword,
    };
    let mut i = 0;
    while i < t.len() {
        let name = match &t[i].token {
            Token::CustomBinaryOperator(n) if joined_name(n) => n.clone(),
            _ => {
                i += 1;
                continue;
            }
        };
        i += 1;
        let Some(word) = solid(&t, i) else { break };
        let Some(open) = solid(&t, word + 1) else { break };
        let Some(first) = solid(&t, open + 1) else { break };
        let quantified = matches!(&t[word].token, Token::Word(w)
            if w.quote_style.is_none() && matches!(w.keyword, Keyword::ANY | Keyword::SOME | Keyword::ALL));
        let over_a_query = matches!(&t[first].token, Token::Word(w)
            if w.quote_style.is_none() && matches!(w.keyword, Keyword::SELECT | Keyword::WITH | Keyword::VALUES));
        if !quantified || t[open].token != Token::LParen || over_a_query {
            continue;
        }
        let mut depth = 0;
        let Some(close) = (open..t.len()).find(|&k| {
            match t[k].token {
                Token::LParen => depth += 1,
                Token::RParen => depth -= 1,
                _ => {}
            }
            depth == 0
        }) else {
            break;
        };
        let at = |token: Token, like: &TokenWithSpan| TokenWithSpan::new(token, like.span);
        t[i - 1].token = Token::Eq;
        let closing = at(Token::RParen, &t[close]);
        t.insert(close, closing);
        let opening = at(Token::LParen, &t[open]);
        t.insert(open + 1, opening);
        let named = at(Token::Word(call(format!("{MARK}{name}"))), &t[open]);
        t.insert(open + 1, named);
    }
    t
}

/// Each `[NOT] LIKE` and `[NOT] ILIKE` before ANY, SOME or ALL over an array, as PostgreSQL's
/// grammar reads it, its operator `~~`, `!~~`, `~~*` or `!~~*` over each element: `=`, the array
/// inside the call that names that operator. sqlparser reads LIKE ANY as a pattern of its own and
/// LIKE ALL as a call. Over a subquery it stays as it is.
fn likes_over_arrays(mut t: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let solid = |t: &[TokenWithSpan], from: usize| {
        (from..t.len()).find(|&i| !matches!(t[i].token, Token::Whitespace(_)))
    };
    let keyword = |t: &TokenWithSpan, k: Keyword| {
        matches!(&t.token, Token::Word(w) if w.quote_style.is_none() && w.keyword == k)
    };
    let mut i = 0;
    while i < t.len() {
        let ilike = keyword(&t[i], Keyword::ILIKE);
        if !ilike && !keyword(&t[i], Keyword::LIKE) {
            i += 1;
            continue;
        }
        let like = i;
        i += 1;
        let Some(word) = solid(&t, i) else { break };
        let Some(open) = solid(&t, word + 1) else { break };
        let Some(first) = solid(&t, open + 1) else { break };
        let quantified = [Keyword::ANY, Keyword::SOME, Keyword::ALL]
            .iter()
            .any(|k| keyword(&t[word], *k));
        let over_a_query = [Keyword::SELECT, Keyword::WITH, Keyword::VALUES]
            .iter()
            .any(|k| keyword(&t[first], *k));
        let over_an_array = quantified && t[open].token == Token::LParen && !over_a_query;
        if !over_an_array {
            continue;
        }
        let mut depth = 0;
        let Some(close) = (open..t.len()).find(|&k| {
            match t[k].token {
                Token::LParen => depth += 1,
                Token::RParen => depth -= 1,
                _ => {}
            }
            depth == 0
        }) else {
            break;
        };
        let not = (0..like)
            .rev()
            .find(|&k| !matches!(t[k].token, Token::Whitespace(_)))
            .filter(|&k| keyword(&t[k], Keyword::NOT));
        let name = match (not.is_some(), ilike) {
            (false, false) => "~~",
            (true, false) => "!~~",
            (false, true) => "~~*",
            (true, true) => "!~~*",
        };
        let at = |token: Token, like: &TokenWithSpan| TokenWithSpan::new(token, like.span);
        if let Some(k) = not {
            t[k].token = Token::Whitespace(sqlparser::tokenizer::Whitespace::Space);
        }
        t[like].token = Token::Eq;
        let closing = at(Token::RParen, &t[close]);
        t.insert(close, closing);
        let opening = at(Token::LParen, &t[open]);
        t.insert(open + 1, opening);
        let named = Word {
            value: format!("{MARK}{name}"),
            quote_style: Some('"'),
            keyword: Keyword::NoKeyword,
        };
        let named = at(Token::Word(named), &t[open]);
        t.insert(open + 1, named);
    }
    t
}

/// Each VALUES list ANY, SOME or ALL is over, as PostgreSQL's grammar reads it, a subquery: the list
/// as a FROM item its subquery returns whole, `*VALUES*` as PostgreSQL names it. sqlparser reads a
/// VALUES list there as no expression.
fn values_sublinks(mut t: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let solid = |t: &[TokenWithSpan], from: usize| {
        (from..t.len()).find(|&i| !matches!(t[i].token, Token::Whitespace(_)))
    };
    let keyword = |t: &TokenWithSpan, k: Keyword| {
        matches!(&t.token, Token::Word(w) if w.quote_style.is_none() && w.keyword == k)
    };
    let word = |value: &str, keyword: Keyword| {
        Token::Word(Word {
            value: value.into(),
            quote_style: None,
            keyword,
        })
    };
    let space = || Token::Whitespace(sqlparser::tokenizer::Whitespace::Space);
    let mut i = 0;
    while i < t.len() {
        let quantified = [Keyword::ANY, Keyword::SOME, Keyword::ALL]
            .iter()
            .any(|k| keyword(&t[i], *k));
        // After an operator, not UNION ALL's or SELECT ALL's word.
        let operated = (0..i)
            .rev()
            .find(|&k| !matches!(t[k].token, Token::Whitespace(_)))
            .is_some_and(|k| !matches!(t[k].token, Token::Word(_)));
        i += 1;
        if !quantified || !operated {
            continue;
        }
        let Some(open) = solid(&t, i) else { break };
        let Some(first) = solid(&t, open + 1) else { break };
        if t[open].token != Token::LParen || !keyword(&t[first], Keyword::VALUES) {
            continue;
        }
        let mut depth = 0;
        let Some(close) = (open..t.len()).find(|&k| {
            match t[k].token {
                Token::LParen => depth += 1,
                Token::RParen => depth -= 1,
                _ => {}
            }
            depth == 0
        }) else {
            break;
        };
        let at = |token: Token, like: &TokenWithSpan| TokenWithSpan::new(token, like.span);
        let named = Token::Word(Word {
            value: "*VALUES*".into(),
            quote_style: Some('"'),
            keyword: Keyword::NoKeyword,
        });
        let after = [Token::RParen, space(), word("AS", Keyword::AS), space(), named];
        for (k, token) in after.into_iter().enumerate() {
            let token = at(token, &t[close]);
            t.insert(close + k, token);
        }
        let before = [
            word("SELECT", Keyword::SELECT),
            space(),
            Token::Mul,
            space(),
            word("FROM", Keyword::FROM),
            space(),
            Token::LParen,
        ];
        for (k, token) in before.into_iter().enumerate() {
            let token = at(token, &t[first]);
            t.insert(first + k, token);
        }
        i = close + 12;
    }
    t
}

/// The LIKE operator a call before ANY, SOME or ALL carries, by its name: whether it is ILIKE's, and
/// whether NOT is written before it.
pub(super) fn like_named(name: &str) -> Option<(bool, bool)> {
    Some(match name {
        "~~" => (false, false),
        "!~~" => (false, true),
        "~~*" => (true, false),
        "!~~*" => (true, true),
        _ => return None,
    })
}

/// The operator and the array a call carries before ANY, SOME or ALL.
pub(super) fn marked(right: &Expr) -> Option<(&str, &Expr)> {
    let Expr::Function(f) = right else {
        return None;
    };
    let [part] = f.name.0.as_slice() else {
        return None;
    };
    let name = part.as_ident()?.value.strip_prefix(MARK)?;
    let FunctionArguments::List(l) = &f.args else {
        return None;
    };
    match l.args.as_slice() {
        [FunctionArg::Unnamed(FunctionArgExpr::Expr(x))] => Some((name, x)),
        _ => None,
    }
}

fn joined_name(name: &str) -> bool {
    matches!(name, "*=" | "*<>" | "*<" | "*<=" | "*>" | "*>=")
}

/// Whether a statement's text may hold one of these operators.
fn names_an_operator(sql: &str) -> bool {
    ["*=", "*<", "*>", "\u{1}*"].iter().any(|s| sql.contains(s))
}

/// Whether a statement holds one of these operators, outside a string.
pub(super) fn asks_an_operator(sql: &str) -> bool {
    names_an_operator(sql)
        && tokens(sql).is_ok_and(|t| {
            t.iter().any(|t| match &t.token {
                Token::CustomBinaryOperator(n) => joined_name(n),
                Token::Word(w) => w.quote_style.is_some() && w.value.starts_with(MARK),
                _ => false,
            })
        })
}

/// The tokens with a relation's star a cast follows in parentheses: sqlparser reads no cast after
/// `o.*`, and reads `(o.*)`, which `star_cast_named` writes as the relation's name, its whole row.
fn star_cast(tokens: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let mut out: Vec<TokenWithSpan> = Vec::with_capacity(tokens.len());
    for (i, t) in tokens.iter().enumerate() {
        let cast_next = || {
            tokens[i + 1..]
                .iter()
                .find(|n| !matches!(n.token, Token::Whitespace(_)))
                .is_some_and(|n| n.token == Token::DoubleColon)
        };
        let starred = t.token == Token::Mul
            && matches!(out.last().map(|p| &p.token), Some(Token::Period))
            && matches!(out.iter().rev().nth(1).map(|p| &p.token), Some(Token::Word(_)));
        if starred && cast_next() {
            // The name begins at its schema's, where it is named in one.
            let mut begin = out.len() - 2;
            while begin >= 2
                && out[begin - 1].token == Token::Period
                && matches!(out[begin - 2].token, Token::Word(_))
            {
                begin -= 2;
            }
            let span = out[begin].span;
            out.insert(begin, TokenWithSpan::new(Token::LParen, span));
            out.push(t.clone());
            out.push(TokenWithSpan::new(Token::RParen, t.span));
            continue;
        }
        out.push(t.clone());
    }
    out
}

/// The tokens with each relation's star an operator follows in parentheses: sqlparser reads no
/// operator after `o.*` where a select list's item or a call's argument begins, and PostgreSQL's
/// grammar reads such a star as the relation's whole row, as it reads one in parentheses. A star
/// written against an operator's character is PostgreSQL's lexer's one operator, and left.
fn star_operated(tokens: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let solid: Vec<usize> = (0..tokens.len())
        .filter(|&i| !matches!(tokens[i].token, Token::Whitespace(_)))
        .collect();
    let token = |k: usize| &tokens[solid[k]].token;
    let word = |k: usize| matches!(token(k), Token::Word(_));
    let operator = |t: &Token| match t {
        Token::Word(w) => {
            w.quote_style.is_none()
                && matches!(
                    w.keyword,
                    Keyword::IS
                        | Keyword::NOT
                        | Keyword::IN
                        | Keyword::LIKE
                        | Keyword::ILIKE
                        | Keyword::SIMILAR
                        | Keyword::BETWEEN
                        | Keyword::AND
                        | Keyword::OR
                        | Keyword::COLLATE
                        | Keyword::OPERATOR
                )
        }
        Token::EOF
        | Token::Comma
        | Token::SemiColon
        | Token::LParen
        | Token::RParen
        | Token::LBracket
        | Token::RBracket
        | Token::Period
        | Token::Number(..)
        | Token::Char(_)
        | Token::Placeholder(_)
        | Token::SingleQuotedString(_)
        | Token::DollarQuotedString(_)
        | Token::EscapedStringLiteral(_)
        | Token::NationalStringLiteral(_)
        | Token::UnicodeStringLiteral(_)
        | Token::HexStringLiteral(_) => false,
        _ => true,
    };
    let mut wrapped: Vec<(usize, usize)> = Vec::new();
    for k in 2..solid.len() {
        if *token(k) != Token::Mul || *token(k - 1) != Token::Period || !word(k - 2) {
            continue;
        }
        // The relation's name before it, its parts a period apart.
        let mut first = k - 2;
        while first >= 2 && *token(first - 1) == Token::Period && word(first - 2) {
            first -= 2;
        }
        if first > 0 && *token(first - 1) == Token::Period {
            continue;
        }
        let Some(&next) = solid.get(k + 1) else {
            continue;
        };
        let against = next == solid[k] + 1
            && !matches!(tokens[next].token, Token::Word(_) | Token::DoubleColon);
        if operator(&tokens[next].token) && !against {
            wrapped.push((solid[first], solid[k]));
        }
    }
    if wrapped.is_empty() {
        return tokens;
    }
    let mut out = Vec::with_capacity(tokens.len() + 2 * wrapped.len());
    for (i, t) in tokens.into_iter().enumerate() {
        let span = t.span;
        if wrapped.iter().any(|w| w.0 == i) {
            out.push(TokenWithSpan::new(Token::LParen, span));
        }
        out.push(t);
        if wrapped.iter().any(|w| w.1 == i) {
            out.push(TokenWithSpan::new(Token::RParen, span));
        }
    }
    out
}

/// Whether a relation's name stands for its star written under a cast (`star_cast`,
/// `star_cast_named`): its span runs on past the name, over the star.
pub(super) fn starred(i: &sqlparser::ast::Ident) -> bool {
    let (start, end) = (i.span.start, i.span.end);
    let written = i.value.chars().count() as u64 + if i.quote_style.is_some() { 2 } else { 0 };
    start.line > 0 && start.line == end.line && end.column >= start.column + written + 2
}

/// A relation's star under a cast, `(o.*)::text` or `CAST(o.* AS text)`, written as the relation's
/// name alone, its whole row, as PostgreSQL reads a star anywhere but a select list's item; the
/// name's span run on over the star (`starred`).
fn star_cast_named(statement: &mut Statement) {
    let _ = sqlparser::ast::visit_expressions_mut(statement, |e| {
        if let Expr::Cast { expr, .. } = e {
            let mut inner: &mut Expr = expr;
            while let Expr::Nested(x) = inner {
                inner = x;
            }
            if let Expr::QualifiedWildcard(name, star) = inner {
                if let Some(mut last) = name.0.last().and_then(|p| p.as_ident()).cloned() {
                    last.span = sqlparser::tokenizer::Span::new(last.span.start, star.0.span.end);
                    *inner = Expr::Identifier(last);
                }
            }
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
}

/// Each query's FETCH FIRST (…) ROWS WITH TIES as written: its count the expression `spelled` wrote
/// as the LIMIT beside it (`spelled::TIES`), that LIMIT gone.
fn ties_counted(statement: &mut Statement) {
    use sqlparser::ast::{LimitClause, Query, VisitMut, VisitorMut};
    struct Ties;
    impl VisitorMut for Ties {
        type Break = ();
        fn pre_visit_query(&mut self, q: &mut Query) -> std::ops::ControlFlow<()> {
            let marked = q.fetch.as_ref().is_some_and(|f| {
                matches!(&f.quantity, Some(Expr::Value(v))
                    if v.value == sqlparser::ast::Value::DoubleQuotedString(super::spelled::TIES.into()))
            });
            if let (true, Some(LimitClause::LimitOffset { limit, offset, .. })) =
                (marked, q.limit_clause.as_mut())
            {
                let count = limit.take();
                if offset.is_none() {
                    q.limit_clause = None;
                }
                if let Some(f) = q.fetch.as_mut() {
                    f.quantity = count;
                }
            }
            std::ops::ControlFlow::Continue(())
        }
    }
    let _ = statement.visit(&mut Ties);
}

/// The arms a run of UNION ALL, OR or AND holds past which it is held balanced: any run of more
/// than two, so that no walk of it goes a level an arm.
const RUN: usize = 2;

/// The stack a level of a statement's tree is given, and what is kept below the deepest: a
/// statement whose tree would reach past them is refused, as PostgreSQL's `check_stack_depth`
/// refuses one, before any walk of it begins. A build with debug assertions walks a level in
/// several times a release build's frames, so a level is given that build's (on a thread of 2 MiB
/// it ended a nesting of 22 levels, about 86 KiB a level, and a sum of 52 terms).
const LEVEL_BYTES: usize = if cfg!(debug_assertions) {
    80 * 1024
} else {
    8 * 1024
};
const STACK_SLOP: usize = 512 * 1024;

/// The levels a run of `n` operators is held at: as written, or past `run` balanced.
fn held(n: usize, run: usize) -> usize {
    match n > run {
        true => (usize::BITS - n.leading_zeros()) as usize,
        false => n,
    }
}

/// The levels a run of `n` UNION ALLs is held at: every arm but the last balanced, then the last.
fn held_to_last(n: usize) -> usize {
    match n {
        0 => 0,
        n => (usize::BITS - (n - 1).leading_zeros()) as usize + 1,
    }
}

/// One level's runs, as the grammar binds them: the operators an AND's arm holds, the ANDs an OR's
/// arm holds, the ORs a UNION ALL's arm holds, and the UNION ALLs; each run as deep as it is held,
/// beside its deepest arm, the arms of one run lying beside one another.
#[derive(Clone, Copy, Default)]
struct Runs {
    plain: usize,
    and: usize,
    and_arm: usize,
    or: usize,
    or_arm: usize,
    union_all: usize,
    union_arm: usize,
}

impl Runs {
    fn and_deep(&self) -> usize {
        held(self.and, RUN) + self.and_arm.max(self.plain)
    }

    fn or_deep(&self) -> usize {
        held(self.or, RUN) + self.or_arm.max(self.and_deep())
    }

    fn deep(&self) -> usize {
        held_to_last(self.union_all) + self.union_arm.max(self.or_deep())
    }
}

/// How deep a statement's tree goes, read from its tokens alone: the parentheses it nests, and the
/// deepest one level of them holds between commas (`Runs`), a run of UNION ALL, OR or AND counted as
/// the balanced tree it is held as.
fn depth_of(tokens: &[TokenWithSpan]) -> usize {
    let (mut level, mut deepest) = (0usize, 0usize);
    let mut runs: Vec<Runs> = vec![Runs::default()];
    let mut longest = 0usize;
    let words: Vec<&Token> = tokens
        .iter()
        .map(|t| &t.token)
        .filter(|t| !matches!(t, Token::Whitespace(_)))
        .collect();
    // What a token is to its level's runs.
    enum Counted {
        Plain,
        And,
        Or,
        UnionAll,
    }
    for (i, t) in words.iter().enumerate() {
        let all_follows =
            matches!(words.get(i + 1), Some(Token::Word(w)) if w.keyword == Keyword::ALL);
        let counted = match t {
            Token::LParen => {
                level += 1;
                deepest = deepest.max(level);
                runs.push(Runs::default());
                None
            }
            // A level's runs are priced once they end, a run's depth known only from its arms
            // all: at its parenthesis, a comma, the statement's end.
            Token::RParen => {
                level = level.saturating_sub(1);
                if runs.len() > 1 {
                    let r = runs.pop().expect("a level is open");
                    longest = longest.max(r.deep());
                }
                None
            }
            Token::Comma | Token::SemiColon => {
                if let Some(r) = runs.last_mut() {
                    longest = longest.max(r.deep());
                    *r = Runs::default();
                }
                None
            }
            Token::Word(w) => match w.keyword {
                Keyword::OR => Some(Counted::Or),
                Keyword::AND => Some(Counted::And),
                Keyword::UNION if all_follows => Some(Counted::UnionAll),
                Keyword::UNION | Keyword::INTERSECT | Keyword::EXCEPT => Some(Counted::Plain),
                _ => None,
            },
            Token::Plus
            | Token::Minus
            | Token::Mul
            | Token::Div
            | Token::Mod
            | Token::StringConcat
            | Token::Caret
            | Token::Eq
            | Token::Neq
            | Token::Lt
            | Token::Gt
            | Token::LtEq
            | Token::GtEq => Some(Counted::Plain),
            _ => None,
        };
        if let (Some(k), Some(r)) = (counted, runs.last_mut()) {
            match k {
                Counted::Plain => r.plain += 1,
                Counted::And => {
                    r.and_arm = r.and_arm.max(r.plain);
                    r.plain = 0;
                    r.and += 1;
                }
                Counted::Or => {
                    r.or_arm = r.or_arm.max(r.and_deep());
                    (r.plain, r.and, r.and_arm) = (0, 0, 0);
                    r.or += 1;
                }
                Counted::UnionAll => {
                    r.union_arm = r.union_arm.max(r.or_deep());
                    (r.plain, r.and, r.and_arm, r.or, r.or_arm) = (0, 0, 0, 0, 0);
                    r.union_all += 1;
                }
            }
        }
    }
    for r in &runs {
        longest = longest.max(r.deep());
    }
    deepest + longest
}

/// PostgreSQL's refusal of a statement too deep for the stack, SQLSTATE 54001.
fn too_deep() -> Error {
    Error::coded(
        "54001",
        "stack depth limit exceeded\nHINT:  Increase the configuration parameter \"max_stack_depth\" \
         (currently 2048kB), after ensuring the platform's stack depth limit is adequate.",
    )
}

/// A tree sqlparser read elsewhere than `parse_sql` (the DDL's own reading, a stored expression's)
/// held as `parse_sql` holds one, its runs balanced (`Balanced`), so that no walk of it goes a level an
/// arm.
pub(crate) fn balanced<T: sqlparser::ast::VisitMut>(mut tree: T) -> T {
    let _ = tree.visit(&mut Balanced);
    tree
}

/// A run of one UNION ALL, OR or AND past `RUN` arms held as a balanced tree of the same arms in the
/// same order, before anything walks it: its depth the log of its arms, where sqlparser leaves it as
/// deep as its arms. A balanced run's right arm may be a bare one of its kind, which sqlparser never
/// writes (`a OR (b OR c)` is nested, `a UNION ALL (b UNION ALL c)` a query of its own), so it is
/// read as the same run. A run of UNION ALL keeps the arm written last on its top's right.
struct Balanced;

impl sqlparser::ast::VisitorMut for Balanced {
    type Break = ();

    fn pre_visit_query(&mut self, q: &mut sqlparser::ast::Query) -> std::ops::ControlFlow<()> {
        balance_union_all(&mut q.body);
        std::ops::ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, e: &mut Expr) -> std::ops::ControlFlow<()> {
        balance_boolean(e);
        std::ops::ControlFlow::Continue(())
    }
}

/// Items joined two at a time, left to right, until one stands: their order kept, its depth their
/// count's log.
fn pairs<T>(mut items: Vec<T>, join: impl Fn(T, T) -> T) -> T {
    while items.len() > 1 {
        let mut next = Vec::with_capacity(items.len().div_ceil(2));
        let mut it = items.into_iter();
        while let Some(a) = it.next() {
            next.push(match it.next() {
                Some(b) => join(a, b),
                None => a,
            });
        }
        items = next;
    }
    items.pop().expect("a run holds an arm")
}

/// Items joined as `pairs` joins them, all but the last, then the last: the top keeps the item
/// written last on its right, as a run of UNION ALL written keeps it (a recursive query's term).
pub(crate) fn pairs_to_last<T>(mut items: Vec<T>, join: impl Fn(T, T) -> T) -> T {
    let last = items.pop().expect("a run holds an arm");
    match items.is_empty() {
        true => last,
        false => {
            let rest = pairs(items, &join);
            join(rest, last)
        }
    }
}

fn balance_union_all(body: &mut sqlparser::ast::SetExpr) {
    use sqlparser::ast::{SetExpr, SetOperator, SetQuantifier, Values};
    let union_all = |s: &SetExpr| {
        matches!(
            s,
            SetExpr::SetOperation {
                op: SetOperator::Union,
                set_quantifier: SetQuantifier::All,
                ..
            }
        )
    };
    // The run's arms over every bare UNION ALL on either side, without a level an arm.
    let mut n = 0;
    let mut next: Vec<&SetExpr> = vec![body];
    while let Some(x) = next.pop() {
        match x {
            SetExpr::SetOperation { left, right, .. } if union_all(x) => {
                next.push(right);
                next.push(left);
            }
            _ => n += 1,
        }
    }
    if n <= RUN {
        return;
    }
    let empty = SetExpr::Values(Values {
        explicit_row: false,
        value_keyword: false,
        rows: Vec::new(),
    });
    let mut arms = Vec::with_capacity(n);
    let mut next = vec![std::mem::replace(body, empty)];
    while let Some(x) = next.pop() {
        match x {
            SetExpr::SetOperation {
                op: SetOperator::Union,
                set_quantifier: SetQuantifier::All,
                left,
                right,
            } => {
                next.push(*right);
                next.push(*left);
            }
            other => arms.push(other),
        }
    }
    *body = pairs_to_last(arms, |l, r| SetExpr::SetOperation {
        op: SetOperator::Union,
        set_quantifier: SetQuantifier::All,
        left: Box::new(l),
        right: Box::new(r),
    });
}

fn balance_boolean(e: &mut Expr) {
    let op = match e {
        Expr::BinaryOp {
            op: op @ (BinaryOperator::Or | BinaryOperator::And),
            right,
            ..
        } => {
            // Held balanced already: its right arm a bare run of its kind, which sqlparser never
            // writes.
            if matches!(right.as_ref(), Expr::BinaryOp { op: o, .. } if o == op) {
                return;
            }
            op.clone()
        }
        _ => return,
    };
    // The run's arms over every bare OR or AND of its kind on either side, without a level an arm.
    let mut n = 0;
    let mut next: Vec<&Expr> = vec![e];
    while let Some(x) = next.pop() {
        match x {
            Expr::BinaryOp { left, op: o, right } if *o == op => {
                next.push(right);
                next.push(left);
            }
            _ => n += 1,
        }
    }
    if n <= RUN {
        return;
    }
    let mut arms = Vec::with_capacity(n);
    let mut next = vec![std::mem::replace(e, Expr::Identifier(sqlparser::ast::Ident::new("")))];
    while let Some(x) = next.pop() {
        match x {
            Expr::BinaryOp { left, op: o, right } if o == op => {
                next.push(*right);
                next.push(*left);
            }
            other => arms.push(other),
        }
    }
    *e = pairs(arms, |l, r| Expr::BinaryOp {
        left: Box::new(l),
        op: op.clone(),
        right: Box::new(r),
    });
}



/// The name of the call a call's argument written VARIADIC is read as, its argument the one
/// argument: sqlparser reads VARIADIC only among a routine's parameters.
pub(crate) const VARIADIC: &str = "\u{3}variadic";

/// The argument a call's last argument written VARIADIC holds; none where it is written otherwise.
pub(crate) fn variadic_of(e: &Expr) -> Option<&Expr> {
    let Expr::Function(f) = e else {
        return None;
    };
    if super::pipeline::function_name(f) != VARIADIC {
        return None;
    }
    match &f.args {
        FunctionArguments::List(l) => match l.args.as_slice() {
            [FunctionArg::Unnamed(FunctionArgExpr::Expr(x))] => Some(x),
            _ => None,
        },
        _ => None,
    }
}

/// Whether a call's last argument is written VARIADIC.
pub(crate) fn marked_variadic(f: &sqlparser::ast::Function) -> bool {
    match &f.args {
        FunctionArguments::List(l) => l.args.last().is_some_and(|a| match a {
            FunctionArg::Unnamed(FunctionArgExpr::Expr(x))
            | FunctionArg::ExprNamed { arg: FunctionArgExpr::Expr(x), .. }
            | FunctionArg::Named { arg: FunctionArgExpr::Expr(x), .. } => variadic_of(x).is_some(),
            _ => false,
        }),
        _ => false,
    }
}

/// Where a call's argument written VARIADIC at `k` (of `solid`) lies: its name's place where it is
/// given one (`VARIADIC a => …`), its value's first place and the place after its last; `Err` with
/// the place of a `,` after it, which PostgreSQL's grammar refuses. None where the word stands among
/// a routine's parameters, after its name and FUNCTION, PROCEDURE, ROUTINE, AGGREGATE or IF EXISTS.
fn variadic_at(t: &[TokenWithSpan], solid: &[usize], k: usize) -> Option<std::result::Result<(Option<usize>, usize, usize), usize>> {
    let word = |j: usize, v: &str| {
        matches!(&t[solid[j]].token, Token::Word(w) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(v))
    };
    if !word(k, "variadic") || k == 0 || !matches!(t[solid[k - 1]].token, Token::LParen | Token::Comma) {
        return None;
    }
    let mut depth = 0i32;
    let open = (0..k).rev().find(|&j| {
        match t[solid[j]].token {
            Token::RParen | Token::RBracket => depth += 1,
            Token::LParen | Token::LBracket => depth -= 1,
            _ => {}
        }
        depth < 0
    })?;
    if t[solid[open]].token != Token::LParen {
        return None;
    }
    // A routine's parameters: its name, by its schema or not, after the word naming its kind.
    let mut j = open;
    while j > 0 && matches!(t[solid[j - 1]].token, Token::Word(_)) {
        j -= 1;
        if j > 0 && t[solid[j - 1]].token == Token::Period {
            j -= 1;
            continue;
        }
        break;
    }
    if j < open && j > 0 && ["function", "procedure", "routine", "aggregate", "exists"].iter().any(|v| word(j - 1, v)) {
        return None;
    }
    let named = (matches!(t.get(solid.get(k + 1).copied()?)?.token, Token::Word(_))
        && solid.get(k + 2).is_some_and(|&i| t[i].token == Token::RArrow))
    .then_some(k + 1);
    let start = named.map_or(k + 1, |n| n + 2);
    let mut depth = 0i32;
    for j in start..solid.len() {
        match t[solid[j]].token {
            Token::LParen | Token::LBracket => depth += 1,
            Token::RParen if depth == 0 => return Some(Ok((named, start, j))),
            Token::RParen | Token::RBracket => depth -= 1,
            Token::Comma if depth == 0 => return Some(Err(j)),
            _ if depth == 0 && word(j, "order") => return Some(Ok((named, start, j))),
            _ => {}
        }
    }
    None
}

/// Each call's argument written VARIADIC read as a call of `VARIADIC` on its value, after its name
/// where it is given one. One a `,` follows is left, for the parser's refusal (`variadic_refused`).
fn variadic_marked(mut t: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let mut from = 0;
    loop {
        let solid: Vec<usize> = (0..t.len())
            .filter(|&i| !matches!(t[i].token, Token::Whitespace(_)))
            .collect();
        let found = (from..solid.len()).find_map(|k| match variadic_at(&t, &solid, k)? {
            Ok(at) => Some((k, at)),
            Err(_) => None,
        });
        let Some((k, (named, start, end))) = found else {
            return t;
        };
        let span = t[solid[k]].span;
        let close = solid.get(end).copied().unwrap_or(t.len());
        let value: Vec<TokenWithSpan> = t[solid[start]..close].to_vec();
        let mut made: Vec<TokenWithSpan> = Vec::with_capacity(value.len() + 6);
        if let Some(n) = named {
            made.extend(t[solid[n]..solid[start]].iter().cloned());
        }
        let name = Token::Word(Word {
            value: VARIADIC.into(),
            quote_style: Some('"'),
            keyword: Keyword::NoKeyword,
        });
        made.push(TokenWithSpan::new(name, span));
        made.push(TokenWithSpan::new(Token::LParen, span));
        made.extend(value);
        made.push(TokenWithSpan::new(Token::RParen, span));
        t.splice(solid[k]..close, made);
        from = k + 1;
    }
}

/// A call's argument written VARIADIC with another after it, refused as PostgreSQL's grammar
/// refuses it.
fn variadic_refused(sql: &str) -> Option<Error> {
    let t = read_tokens(sql).ok()?;
    let solid: Vec<usize> = (0..t.len())
        .filter(|&i| !matches!(t[i].token, Token::Whitespace(_)))
        .collect();
    (0..solid.len()).find_map(|k| match variadic_at(&t, &solid, k)? {
        Err(_) => Some(Error::coded("42601", "syntax error at or near \",\"")),
        Ok(_) => None,
    })
}

/// The name of the call a FROM item written as an SQL value function or a special form (CAST,
/// EXTRACT, TRIM, SUBSTRING, POSITION, OVERLAY) is read as, the form its one argument: sqlparser
/// reads none of them in FROM.
pub(crate) const VALUED: &str = "\u{3}valued";

/// The form a FROM item written as one of those holds; none where it is written otherwise.
pub(crate) fn valued_of(f: &sqlparser::ast::Function) -> Option<&Expr> {
    if super::pipeline::function_name(f) != VALUED {
        return None;
    }
    match &f.args {
        FunctionArguments::List(l) => match l.args.as_slice() {
            [FunctionArg::Unnamed(FunctionArgExpr::Expr(x))] => Some(x),
            _ => None,
        },
        _ => None,
    }
}

/// The SQL value functions, which PostgreSQL's grammar reads in FROM as a function returning
/// their value.
const VALUE_WORDS: [&str; 12] = [
    "current_date",
    "current_time",
    "current_timestamp",
    "localtime",
    "localtimestamp",
    "current_catalog",
    "current_schema",
    "current_role",
    "current_user",
    "session_user",
    "user",
    "system_user",
];

/// The special forms written with parentheses after their word.
const FORM_WORDS: [&str; 6] = ["cast", "extract", "trim", "substring", "position", "overlay"];

/// Whether the place `k` of `solid` begins a FROM item: after JOIN, LATERAL, a clause's FROM or a
/// `,` of a FROM list (ROWS FROM's are read as `spelled::rows_from` writes them).
fn from_item_at(t: &[TokenWithSpan], solid: &[usize], k: usize) -> bool {
    let word = |j: usize, v: &str| {
        matches!(&t[solid[j]].token, Token::Word(w) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(v))
    };
    // The `(` that opens the group around a place, none at the top.
    let opener = |j: usize| {
        let mut depth = 0i32;
        (0..j).rev().find(|&i| {
            match t[solid[i]].token {
                Token::RParen | Token::RBracket => depth += 1,
                Token::LParen | Token::LBracket => depth -= 1,
                _ => {}
            }
            depth < 0
        })
    };
    // A FROM that begins a clause: not IS DISTINCT FROM's, nor one inside a special form's
    // parentheses.
    let clause_from = |j: usize| {
        word(j, "from")
            && !(j > 0 && word(j - 1, "distinct"))
            && !opener(j).is_some_and(|o| {
                o > 0 && ["extract", "substring", "trim", "overlay", "position"].iter().any(|v| word(o - 1, v))
            })
    };
    let Some(before) = k.checked_sub(1) else {
        return false;
    };
    match &t[solid[before]].token {
        Token::Comma => {
            let mut depth = 0i32;
            for j in (0..before).rev() {
                match t[solid[j]].token {
                    Token::RParen | Token::RBracket => depth += 1,
                    Token::LParen | Token::LBracket if depth == 0 => return false,
                    Token::LParen | Token::LBracket => depth -= 1,
                    _ if depth > 0 => {}
                    _ if clause_from(j) => return true,
                    _ if [
                        "select", "where", "group", "having", "window", "order", "limit", "offset",
                        "fetch", "values", "set", "returning", "into", "union", "intersect", "except",
                        "from", "using",
                    ]
                    .iter()
                    .any(|v| word(j, v)) =>
                    {
                        return false
                    }
                    _ => {}
                }
            }
            false
        }
        _ => word(before, "join") || word(before, "lateral") || clause_from(before),
    }
}

/// Each FROM item written as an SQL value function or a special form read as a call of `VALUED`
/// on it.
fn values_in_from(mut t: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let mut from = 0;
    loop {
        let solid: Vec<usize> = (0..t.len())
            .filter(|&i| !matches!(t[i].token, Token::Whitespace(_)))
            .collect();
        let word = |j: usize, v: &str| {
            matches!(t.get(solid.get(j).copied().unwrap_or(usize::MAX)).map(|x| &x.token),
                Some(Token::Word(w)) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(v))
        };
        let open = |j: usize| solid.get(j).is_some_and(|&i| t[i].token == Token::LParen);
        // The place after a group opened at `j`.
        let closed = |j: usize| {
            let mut depth = 0i32;
            (j..solid.len()).find(|&i| {
                match t[solid[i]].token {
                    Token::LParen | Token::LBracket => depth += 1,
                    Token::RParen | Token::RBracket => depth -= 1,
                    _ => {}
                }
                depth == 0
            })
            .map(|i| i + 1)
        };
        let found = (from..solid.len()).find_map(|k| {
            let end = if VALUE_WORDS.iter().any(|v| word(k, v)) {
                if solid.get(k + 1).is_some_and(|&i| t[i].token == Token::Period) {
                    return None;
                }
                match open(k + 1) {
                    true => closed(k + 1)?,
                    false => k + 1,
                }
            } else if FORM_WORDS.iter().any(|v| word(k, v)) && open(k + 1) {
                closed(k + 1)?
            } else {
                return None;
            };
            from_item_at(&t, &solid, k).then_some((k, end))
        });
        let Some((k, end)) = found else {
            return t;
        };
        let span = t[solid[k]].span;
        let last = solid[end - 1] + 1;
        let mut made: Vec<TokenWithSpan> = Vec::with_capacity(last - solid[k] + 3);
        made.push(TokenWithSpan::new(
            Token::Word(Word {
                value: VALUED.into(),
                quote_style: Some('"'),
                keyword: Keyword::NoKeyword,
            }),
            span,
        ));
        made.push(TokenWithSpan::new(Token::LParen, span));
        made.extend(t[solid[k]..last].iter().cloned());
        made.push(TokenWithSpan::new(Token::RParen, span));
        t.splice(solid[k]..last, made);
        from = k + 1;
    }
}

/// The function SYSTEM_USER is read as, by its schema: sqlparser reads the word as a column.
pub(crate) const SYSTEM_USER: &str = "system_user";

/// Whether `k` of `t` is COLLATION FOR's first word: COLLATION, then FOR, not a name's part.
fn collation_for_at(t: &[TokenWithSpan], solid: &[usize], k: usize) -> bool {
    let word = |j: usize, v: &str| {
        solid.get(j).is_some_and(|&i| {
            matches!(&t[i].token, Token::Word(w)
                if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(v))
        })
    };
    word(k, "collation") && word(k + 1, "for") && !(k > 0 && t[solid[k - 1]].token == Token::Period)
}

/// SYSTEM_USER read as `pg_catalog.system_user()` but as a label, and COLLATION FOR (…) as a
/// call of `pg_collation_for` on its one expression, as PostgreSQL's grammar reads them; a
/// COLLATION FOR written otherwise is left for `values_called`'s refusal.
fn words_called(mut t: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let solid_of = |t: &[TokenWithSpan]| -> Vec<usize> {
        (0..t.len())
            .filter(|&i| !matches!(t[i].token, Token::Whitespace(_)))
            .collect()
    };
    let word = |value: &str| {
        Token::Word(Word {
            value: value.into(),
            quote_style: None,
            keyword: Keyword::NoKeyword,
        })
    };
    let mut solid = solid_of(&t);
    let mut k = 0;
    while let Some(&at) = solid.get(k) {
        let after = |j: usize| solid.get(j).map(|&i| &t[i].token);
        let user = matches!(&t[at].token, Token::Word(w) if w.quote_style.is_none()
            && w.value.eq_ignore_ascii_case(SYSTEM_USER))
            && !(k > 0 && after(k - 1) == Some(&Token::Period))
            && !(k > 0 && matches!(after(k - 1), Some(Token::Word(w)) if w.keyword == Keyword::AS))
            && !matches!(after(k + 1), Some(Token::LParen | Token::Period));
        let collation = !user
            && collation_for_at(&t, &solid, k)
            && after(k + 2) == Some(&Token::LParen)
            && collation_for_one(&t, &solid, k + 2);
        let span = t[at].span;
        if user {
            let placed = |x: Token| TokenWithSpan::new(x, span);
            t.splice(at + 1..at + 1, [Token::LParen, Token::RParen].map(placed));
            t.splice(at..at, [word("pg_catalog"), Token::Period].map(placed));
            solid = solid_of(&t);
        } else if collation {
            t.splice(at..solid[k + 1] + 1, [TokenWithSpan::new(word("pg_collation_for"), span)]);
            solid = solid_of(&t);
        }
        k += 1;
    }
    t
}

/// Whether the group opened at `open` of `solid` holds one expression: no `,` at its own depth.
fn collation_for_one(t: &[TokenWithSpan], solid: &[usize], open: usize) -> bool {
    let mut depth = 0i32;
    for &i in &solid[open..] {
        match t[i].token {
            Token::LParen | Token::LBracket => depth += 1,
            Token::RParen | Token::RBracket => {
                depth -= 1;
                if depth == 0 {
                    return true;
                }
            }
            Token::Comma if depth == 1 => return false,
            _ => {}
        }
    }
    false
}

/// An SQL value function written with parentheses its word does not take, refused as PostgreSQL's
/// grammar refuses it: CURRENT_TIME, CURRENT_TIMESTAMP, LOCALTIME and LOCALTIMESTAMP take only a
/// precision written as an integer, the others none; COLLATION FOR only one expression in
/// parentheses.
fn values_called(sql: &str) -> Option<Error> {
    let lower = sql.to_ascii_lowercase();
    if !["current_", "localtime", "user", "collation"].iter().any(|w| lower.contains(w)) {
        return None;
    }
    let spanned = read_tokens(sql).ok()?;
    let solid: Vec<usize> = (0..spanned.len())
        .filter(|&i| !matches!(spanned[i].token, Token::Whitespace(_)))
        .collect();
    let t: Vec<Token> = solid.iter().map(|&i| spanned[i].token.clone()).collect();
    let near = |t: &Token| Error::coded("42601", format!("syntax error at or near \"{t}\""));
    (0..t.len()).find_map(|k| {
        let Token::Word(w) = &t[k] else {
            return None;
        };
        if collation_for_at(&spanned, &solid, k) {
            let open = t.get(k + 2)?;
            if *open != Token::LParen {
                return Some(near(open));
            }
            let mut depth = 0i32;
            return t[k + 2..].iter().find_map(|x| {
                match x {
                    Token::LParen | Token::LBracket => depth += 1,
                    Token::RParen | Token::RBracket => depth -= 1,
                    Token::Comma if depth == 1 => return Some(Some(near(x))),
                    _ => {}
                }
                (depth == 0).then_some(None)
            })?;
        }
        let named = k > 0 && t[k - 1] == Token::Period;
        if w.quote_style.is_some() || named || t.get(k + 1) != Some(&Token::LParen) {
            return None;
        }
        let word = w.value.to_ascii_lowercase();
        let precise = ["current_time", "current_timestamp", "localtime", "localtimestamp"];
        if precise.contains(&word.as_str()) {
            let at = t.get(k + 2)?;
            return match at {
                Token::Number(n, _) if n.bytes().all(|b| b.is_ascii_digit() || b == b'_') => {
                    t.get(k + 3).filter(|&n| *n != Token::RParen).map(near)
                }
                _ => Some(near(at)),
            };
        }
        let bare = VALUE_WORDS.contains(&word.as_str()) && word != "current_schema";
        bare.then(|| near(&t[k + 1]))
    })
}

/// A statement, a question or an expression as text that reads back as itself: each quoted
/// string's quotes doubled before sqlparser prints it, since it leaves two quotes in a row, and a
/// quote after a backslash, as they stand. Every place that writes one out to read it again
/// writes it here.
pub(crate) fn written<T>(t: &T) -> String
where
    T: sqlparser::ast::VisitMut + Clone + std::fmt::Display,
{
    struct Doubled;
    impl sqlparser::ast::VisitorMut for Doubled {
        type Break = ();
        fn post_visit_value(
            &mut self,
            v: &mut sqlparser::ast::ValueWithSpan,
        ) -> std::ops::ControlFlow<()> {
            use sqlparser::ast::Value;
            if let Value::SingleQuotedString(s) | Value::NationalStringLiteral(s) = &mut v.value {
                if s.contains('\'') {
                    *s = s.replace('\'', "''");
                }
            }
            std::ops::ControlFlow::Continue(())
        }
    }
    let plain = t.to_string();
    if !plain.contains("''") && !plain.contains("\\'") {
        return plain;
    }
    let mut t = t.clone();
    let _ = t.visit(&mut Doubled);
    t.to_string()
}

/// The statements of `sql`, as sqlparser's PostgreSQL dialect reads them, these operators among them,
/// and what it takes past PostgreSQL's grammar refused by name (`unread`). One too deep for the
/// thread's stack is refused before it is read.
pub(crate) fn parse_sql(sql: &str) -> Result<Vec<Statement>> {
    use sqlparser::ast::VisitMut;
    let tokens = tokens(sql).map_err(ParserError::from)?;
    if let Some(e) = values_called(sql) {
        return Err(e);
    }
    if let Some(left) = crate::sys::stack::left() {
        if depth_of(&tokens) * LEVEL_BYTES + STACK_SLOP > left {
            return Err(too_deep());
        }
    }
    // An ON CONFLICT's inference target sqlparser reads only as names, wherever it stands.
    if sql.as_bytes().windows(8).any(|w| w.eq_ignore_ascii_case(b"conflict")) {
        let plain: Vec<_> = tokens.iter().map(|t| t.token.clone()).collect();
        if let Some(text) = super::statement::conflict_named(&plain) {
            return parse_sql(&text);
        }
    }
    let mut statements = Parser::new(&crate::grammar::POSTGRES)
        .with_tokens_with_locations(tokens)
        .parse_statements()
        .map_err(|e| {
            super::unread::query_in_normalize(sql)
                .or_else(|| variadic_refused(sql))
                .unwrap_or_else(|| e.into())
        })?;
    for s in statements.iter_mut() {
        let _ = s.visit(&mut Balanced);
    }
    if sql.contains(super::spelled::TIES) {
        statements.iter_mut().for_each(ties_counted);
    }
    super::unread::checked(sql, &mut statements)?;
    statements.iter_mut().try_for_each(|s| super::registered::noted(sql, s))?;
    if sql.as_bytes().windows(6).any(|w| w.eq_ignore_ascii_case(b"values")) {
        statements.iter().try_for_each(|s| super::registered::checked(sql, s))?;
    }
    if path_first() {
        statements.iter_mut().for_each(path_typed);
    }
    if sql.contains(".*") {
        statements.iter_mut().for_each(star_cast_named);
    }
    if sql.contains('$') || sql.contains('&') || sql.contains('\'') {
        statements.iter_mut().for_each(strings_plain);
    }
    if sql.to_ascii_lowercase().contains("pg_catalog") {
        statements.iter_mut().for_each(catalog_plain);
    }
    Ok(statements)
}

/// Whether the search path names a schema before pg_catalog, where a file's type may hide one of
/// pg_catalog's of its name.
fn path_first() -> bool {
    crate::path::searched(|_| true).first().is_some_and(|s| s != "pg_catalog")
}

/// A question's or a write's cast to a type its name alone writes, as PostgreSQL's lookup finds it.
fn path_typed(statement: &mut Statement) {
    if !matches!(
        statement,
        Statement::Query(_) | Statement::Insert(_) | Statement::Update { .. } | Statement::Delete(_)
    ) {
        return;
    }
    let _ = sqlparser::ast::visit_expressions_mut(statement, typed_along_path);
}

/// A cast's (or a typed literal's) type its name alone writes, as PostgreSQL's lookup finds it: the
/// file's type of that name, by its schema, where the search path finds it ahead of pg_catalog's; an
/// array of it alike.
fn typed_along_path(e: &mut Expr) -> std::ops::ControlFlow<()> {
    use sqlparser::ast::{ArrayElemTypeDef, DataType, Ident, ObjectNamePart};
    fn found(t: &mut DataType) {
        match t {
            DataType::Array(
                ArrayElemTypeDef::SquareBracket(inner, _)
                | ArrayElemTypeDef::AngleBracket(inner)
                | ArrayElemTypeDef::Parenthesis(inner)
                | ArrayElemTypeDef::Qualified(inner, _),
            ) => found(inner),
            DataType::Custom(name, args) if args.is_empty() => {
                let [ObjectNamePart::Identifier(i)] = name.0.as_slice() else {
                    return;
                };
                if let Some(s) = crate::regs::file_type_schema(&crate::catalog::ident(i)) {
                    name.0.insert(0, ObjectNamePart::Identifier(Ident::with_quote('"', s)));
                }
            }
            _ => {}
        }
    }
    match e {
        Expr::Cast { data_type, .. } => found(data_type),
        Expr::TypedString(t) => found(&mut t.data_type),
        _ => {}
    }
    std::ops::ControlFlow::Continue(())
}

/// A question's or a write's `OPERATOR(pg_catalog.op)` as the operator `op`, and a cast to a type
/// named in pg_catalog as one to that built-in type: pg_catalog's own, as PostgreSQL's grammar and
/// its lookup read them; each operator's place among those around it as written.
fn catalog_plain(statement: &mut Statement) {
    if !matches!(
        statement,
        Statement::Query(_) | Statement::Insert(_) | Statement::Update { .. } | Statement::Delete(_)
    ) {
        return;
    }
    let _ = sqlparser::ast::visit_expressions_mut(statement, |e| {
        let typed = match e {
            Expr::Cast { data_type, .. } => Some(data_type),
            Expr::TypedString(t) => Some(&mut t.data_type),
            _ => None,
        };
        if let Some(t) = typed {
            if let sqlparser::ast::DataType::Custom(name, args) = &*t {
                if let Some(plain) = crate::catalog::in_pg_catalog(name, args) {
                    *t = plain;
                }
            }
        }
        if let Expr::BinaryOp {
            op: op @ BinaryOperator::PGCustomBinaryOperator(_),
            ..
        } = e
        {
            let BinaryOperator::PGCustomBinaryOperator(parts) = &*op else {
                unreachable!()
            };
            if let [schema, name] = parts.as_slice() {
                if schema.eq_ignore_ascii_case("pg_catalog") {
                    if let Ok(Expr::BinaryOp { op: plain, .. }) = parse_expr(&format!("a {name} b")) {
                        *op = plain;
                    }
                }
            }
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
}

/// A question's or a write's string constants as PostgreSQL's scanner makes them: a dollar-quoted
/// string and a `U&` string each a string of no type, as a quoted one is; `N'…'` the national
/// character's, a bpchar of no length. A declaration's are left as written.
fn strings_plain(statement: &mut Statement) {
    use sqlparser::ast::{CastKind, DataType, ObjectName, Value};
    if !matches!(
        statement,
        Statement::Query(_) | Statement::Insert(_) | Statement::Update { .. } | Statement::Delete(_)
    ) {
        return;
    }
    let _ = sqlparser::ast::visit_expressions_mut(statement, |e| {
        if let Expr::Value(v) = e {
            match &v.value {
                Value::DollarQuotedString(d) => {
                    v.value = Value::SingleQuotedString(d.value.clone());
                }
                Value::UnicodeStringLiteral(s) => {
                    v.value = Value::SingleQuotedString(s.clone());
                }
                Value::NationalStringLiteral(s) => {
                    *e = Expr::Cast {
                        kind: CastKind::DoubleColon,
                        expr: Box::new(Expr::value(Value::SingleQuotedString(s.clone()))),
                        data_type: DataType::Custom(
                            ObjectName::from(vec![sqlparser::ast::Ident::new("bpchar")]),
                            vec![],
                        ),
                        format: None,
                    };
                }
                _ => {}
            }
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
}

/// An expression's text as `parse_sql` reads it, its casts' types found along the search path.
pub(super) fn parse_expr(sql: &str) -> std::result::Result<Expr, ParserError> {
    let mut e = Parser::new(&crate::grammar::POSTGRES)
        .with_tokens_with_locations(tokens(sql)?)
        .parse_expr()?;
    if path_first() {
        let _ = sqlparser::ast::visit_expressions_mut(&mut e, typed_along_path);
    }
    Ok(e)
}

/// The name of one of these operators.
pub(super) fn operator(op: &BinaryOperator) -> Option<&str> {
    match op {
        BinaryOperator::Custom(s) if joined_name(s) => Some(s),
        _ => None,
    }
}

/// Whether a type is a composite's, a table's row type or an anonymous record's.
fn is_record(ty: ColumnType) -> bool {
    matches!(ty, ColumnType::Composed(r) if matches!(r.def(), Composed::Record { .. }))
}

/// Whether a literal stands for a value of no type: a quoted string, or a NULL.
pub(super) fn unknown(e: &Expr) -> bool {
    match e {
        Expr::Nested(x) => unknown(x),
        Expr::Value(v) => matches!(v.value, sqlparser::ast::Value::Null) || quoted(e),
        _ => false,
    }
}

/// What PostgreSQL's parser asks of two row constructors compared.
pub(super) fn rows_agree(left: usize, right: usize) -> Result<()> {
    if left != right {
        return Err(Error::new("unequal number of entries in row expressions"));
    }
    if left == 0 {
        return Err(Error::new("cannot compare rows of zero length"));
    }
    Ok(())
}

/// What PostgreSQL's parser asks of an operator's two operands, by their types where they are known:
/// each a record, or a literal, which it reads as a record.
pub(super) fn operands(
    name: &str,
    a: Option<ColumnType>,
    b: Option<ColumnType>,
    left: &Expr,
    right: &Expr,
) -> Result<()> {
    let other = |t: Option<ColumnType>| t.is_some_and(|t| !is_record(t));
    let shown = |t: Option<ColumnType>| t.map_or("unknown".to_string(), bare_name);
    if other(a) || other(b) {
        if (a.is_some() || unknown(left)) && (b.is_some() || unknown(right)) {
            return Err(Error::new(format!(
                "operator does not exist: {} {name} {}{NO_OPERATOR}",
                shown(a),
                shown(b)
            )));
        }
        return Ok(());
    }
    literal_refused(left, right)
}

fn literal_refused(left: &Expr, right: &Expr) -> Result<()> {
    let literal = |e: &Expr| {
        let mut e = e;
        while let Expr::Nested(x) = e {
            e = x;
        }
        quoted(e)
    };
    if literal(left) || literal(right) {
        return Err(Error::new(
            "input of anonymous composite types is not implemented",
        ));
    }
    Ok(())
}

/// The operator over a row: two row constructors compared a pair at a time, `*=`'s pairs and'd and
/// `*<>`'s or'd, each stopping where the answer is known; anything else as one pair.
pub(super) fn answer(
    name: &str,
    left: &Expr,
    right: &Expr,
    ev: &dyn Fn(&Expr) -> Result<Value>,
) -> Result<Value> {
    let (Some(l), Some(r)) = (row_parts(left), row_parts(right)) else {
        return pair(name, left, right, ev);
    };
    let (l, r) = (l?, r?);
    rows_agree(l.len(), r.len())?;
    // An order's pairs read as a row comparison reads them: the first pair not the same decides.
    if !matches!(name, "*=" | "*<>") {
        for (x, y) in l.iter().zip(&r) {
            let o = pair(name, x, y, ev)?;
            match pair("*=", x, y, ev)? {
                Value::Bool(true) => continue,
                Value::Bool(false) => return Ok(o),
                _ => return Ok(Value::Null),
            }
        }
        return Ok(Value::Bool(matches!(name, "*<=" | "*>=")));
    }
    let stops = name == "*<>";
    let mut none = false;
    for (x, y) in l.iter().zip(&r) {
        match pair(name, x, y, ev)? {
            Value::Bool(b) if b == stops => return Ok(Value::Bool(b)),
            Value::Bool(_) => {}
            _ => none = true,
        }
    }
    Ok(if none { Value::Null } else { Value::Bool(!stops) })
}

/// The operator over two values: NULL over a NULL, as both functions are strict.
fn pair(
    name: &str,
    left: &Expr,
    right: &Expr,
    ev: &dyn Fn(&Expr) -> Result<Value>,
) -> Result<Value> {
    let (x, y) = (ev(left)?, ev(right)?);
    let record = |v: &Value, e: &Expr| {
        matches!(v, Value::Composed(ty, _) if is_record(*ty)) || (v.is_null() && !quoted(e))
    };
    if !record(&x, left) && !quoted(left) || !record(&y, right) && !quoted(right) {
        return Err(Error::new(format!(
            "operator does not exist: {} {name} {}{NO_OPERATOR}",
            kind_name(&x),
            kind_name(&y)
        )));
    }
    literal_refused(left, right)?;
    if x.is_null() || y.is_null() {
        return Ok(Value::Null);
    }
    let (Value::Composed(a, p), Value::Composed(b, q)) = (&x, &y) else {
        unreachable!("two records")
    };
    Ok(Value::Bool(image_holds(name, *a, &p.item, *b, &q.item)?))
}

/// record_image_eq and record_image_ne: two records compared by their images, a NULL field the same
/// as a NULL field; NULL over a NULL record, as both functions are strict.
pub(super) fn records_compared(eq: bool, x: Value, y: Value) -> Result<Value> {
    if x.is_null() || y.is_null() {
        return Ok(Value::Null);
    }
    match (&x, &y) {
        (Value::Composed(a, p), Value::Composed(b, q)) if is_record(*a) && is_record(*b) => {
            Ok(Value::Bool(records_same(*a, &p.item, *b, &q.item)? == eq))
        }
        _ => Err(Error::new(format!(
            "function record_image_{}({}, {}) does not exist",
            if eq { "eq" } else { "ne" },
            kind_name(&x),
            kind_name(&y)
        ))),
    }
}

/// What PostgreSQL's parser asks of an operator before ANY, SOME or ALL: an array on its right, whose
/// element it asks as a right operand.
pub(super) fn over_array_operands(
    name: &str,
    a: Option<ColumnType>,
    b: Option<ColumnType>,
    left: &Expr,
    array: &Expr,
) -> Result<()> {
    let element = match b {
        Some(t) => match super::typed::element_of(t) {
            Some(e) => Some(e),
            None => return Err(not_an_array()),
        },
        None => None,
    };
    let other = |t: Option<ColumnType>| t.is_some_and(|t| !is_record(t));
    if element.is_some() && (other(a) || other(element)) {
        return operands(name, a, element, left, array);
    }
    if other(a) && unknown(array) {
        return Err(not_an_array());
    }
    Ok(())
}

fn not_an_array() -> Error {
    Error::new("op ANY/ALL (array) requires array on right side")
}

/// The operator between a value and each element of an array, ANY's or ALL's: true where one, or
/// every one, answers it, NULL where none does and one is NULL, as PostgreSQL's strict operators over
/// an array are; over no element false, or true.
pub(super) fn over_array(
    name: &str,
    x: Value,
    array: Value,
    left: &Expr,
    right: &Expr,
    any: bool,
) -> Result<Value> {
    if quoted(left) {
        literal_refused(left, right)?;
    }
    let (ty, c) = match array {
        Value::Null => return Ok(Value::Null),
        Value::Composed(ty, c) if super::typed::element_of(ty).is_some() => (ty, c),
        Value::Text(s) if quoted(right) && s.trim() == "{}" => return Ok(Value::Bool(!any)),
        Value::Text(_) if quoted(right) => {
            return Err(Error::new(
                "input of anonymous composite types is not implemented",
            ))
        }
        _ => return Err(not_an_array()),
    };
    let element = super::typed::element_of(ty).expect("an array's element");
    let Item::Array { elements, .. } = &c.item else {
        return Ok(Value::Null);
    };
    if elements.is_empty() {
        return Ok(Value::Bool(!any));
    }
    if x.is_null() {
        return Ok(Value::Null);
    }
    let (Value::Composed(a, p), true) = (&x, is_record(element)) else {
        return Err(Error::new(format!(
            "operator does not exist: {} {name} {}{NO_OPERATOR}",
            kind_name(&x),
            element.pg_name()
        )));
    };
    let mut none = false;
    for e in elements {
        if e.is_null() {
            none = true;
            continue;
        }
        let answer = image_holds(name, *a, &p.item, element, e)?;
        if answer == any {
            return Ok(Value::Bool(any));
        }
    }
    Ok(if none { Value::Null } else { Value::Bool(!any) })
}

fn fields(ty: ColumnType) -> &'static [Field] {
    match ty {
        ColumnType::Composed(r) => match r.def() {
            Composed::Record { fields, .. } => fields,
            _ => &[],
        },
        _ => &[],
    }
}

/// A field's type as PostgreSQL's catalog names it, without its modifier: its domain's where it has
/// one.
fn field_type(f: &Field) -> String {
    f.domain.clone().unwrap_or_else(|| bare_name(f.ty))
}

/// A field's image as `record_image_cmp` compares it: a value held in the tuple's own word as that
/// word, unsigned, a narrower one widened by its sign; any other by its bytes, the shorter first
/// where one begins the other.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Image {
    Word(u64),
    Bytes(Vec<u8>),
}

/// The refusal of a record a field of which is ordered by PostgreSQL's in-memory layout of its type,
/// which the snail does not keep.
fn image_refused(name: &str, ty: ColumnType) -> Error {
    Error::new(format!(
        "the operator {name} is not read over a record holding a field of type {}: it orders the \
         field by PostgreSQL's in-memory layout of the type, which the snail does not keep",
        bare_name(ty)
    ))
}

/// Whether `record_image_cmp` orders a field of this type by what the snail holds of it.
pub(crate) fn imaged(ty: ColumnType) -> bool {
    use crate::textual::Textual as T;
    use crate::geo::GeoKind as G;
    if matches!(ty, ColumnType::Composed(r) if matches!(r.def(), Composed::Enum { .. })) {
        return true;
    }
    matches!(
        ty,
        ColumnType::Boolean
            | ColumnType::Int2
            | ColumnType::Int4
            | ColumnType::Int8
            | ColumnType::Oid
            | ColumnType::Reg(..)
            | ColumnType::Xid
            | ColumnType::Cid
            | ColumnType::Xid8
            | ColumnType::PgLsn
            | ColumnType::Oid8
            | ColumnType::Char
            | ColumnType::Tid
            | ColumnType::Timetz(_)
            | ColumnType::Geometric(G::Point | G::Line | G::Lseg | G::Box | G::Circle)
            | ColumnType::Textual(T::Aclitem)
            | ColumnType::Float4
            | ColumnType::Float8
            | ColumnType::Date
            | ColumnType::Time(_)
            | ColumnType::Timestamp(_)
            | ColumnType::Timestamptz
            | ColumnType::Money(_)
            | ColumnType::Uuid
            | ColumnType::Macaddr
            | ColumnType::Macaddr8
            | ColumnType::Interval { .. }
            | ColumnType::Name
            | ColumnType::Text(_)
            | ColumnType::Bpchar(_)
            | ColumnType::Bytes
            | ColumnType::Textual(T::Json | T::Xml)
    )
}

/// The first field of a record's type `record_image_cmp` would order by PostgreSQL's layout.
pub(crate) fn unimaged(ty: ColumnType) -> Option<ColumnType> {
    fields(ty).iter().map(|f| f.ty).find(|t| !imaged(*t))
}

/// Whether `record_image_ops` keys a value of this type: refused in 18.6's words where the class
/// takes no such type, and by name where a field's image is PostgreSQL's layout of its type.
pub(crate) fn image_keyed(ty: ColumnType) -> Result<()> {
    if !is_record(ty) {
        return Err(Error::coded(
            "42804",
            format!(
                "operator class \"record_image_ops\" does not accept data type {}",
                bare_name(ty)
            ),
        ));
    }
    match unimaged(ty) {
        Some(t) => Err(Error::new(format!(
            "the operator class record_image_ops is not read over a record holding a field of type \
             {}: it orders the field by PostgreSQL's in-memory layout of the type, which the snail \
             does not keep",
            bare_name(t)
        ))),
        None => Ok(()),
    }
}

/// A field's image: a value held in the tuple's word from the bytes its send function writes,
/// big-endian as the tuple's are not; a fixed-length one by its fields' bytes as the machine holds
/// them, least byte first; an enum's by its label's OID.
fn image(ty: ColumnType, d: &Datum) -> Result<Image> {
    let le = |parts: &[&[u8]]| Image::Bytes(parts.concat());
    match (ty, d) {
        (ColumnType::Timetz(_), Datum::Int(k)) => {
            let (time, zone) = crate::scalars::timetz_parts(*k);
            return Ok(le(&[&time.to_le_bytes(), &zone.to_le_bytes()]));
        }
        (ColumnType::Tid, Datum::Int(k)) => {
            let (block, offset) = crate::scalars::tid_parts(*k);
            let (hi, lo) = ((block >> 16) as u16, block as u16);
            return Ok(le(&[&hi.to_le_bytes(), &lo.to_le_bytes(), &offset.to_le_bytes()]));
        }
        (ColumnType::Geometric(k), Datum::Bytes(b)) => {
            let g = crate::geo::geo_of_bytes(k, b)?;
            let floats = crate::geo::geo_leaves(&g);
            return Ok(Image::Bytes(floats.iter().flat_map(|f| f.to_le_bytes()).collect()));
        }
        (ColumnType::Textual(crate::textual::Textual::Aclitem), _) => {
            let text = crate::composed::scalar_out(ty, d);
            let (grantee, grantor, privileges) = crate::textual::aclitem_parse(&text)?;
            return Ok(le(&[&grantee.to_le_bytes(), &grantor.to_le_bytes(), &privileges.to_le_bytes()]));
        }
        (ColumnType::Composed(r), Datum::Int(_)) => {
            if let Composed::Enum { name, .. } = r.def() {
                let text = crate::composed::scalar_out(ty, d);
                let label = crate::oids::Object::Label(crate::oids::full(name), text.clone());
                let oid = crate::oids::held_oid(&label)?.ok_or_else(|| {
                    Error::new(format!("{text} is no label of the enum {name} the file holds"))
                })?;
                return Ok(Image::Word(i64::from(oid as i32) as u64));
            }
        }
        _ => {}
    }
    let sent = match ty {
        ColumnType::Bpchar(_) => crate::composed::scalar_out(ty, d).into_bytes(),
        // An unsigned number is held as its key, in the signed range of its width.
        _ if ty.unsigned_bits() > 0 && !matches!(ty, ColumnType::Macaddr | ColumnType::Macaddr8) => {
            let Datum::Int(k) = d else {
                return Err(image_refused("*<", ty));
            };
            super::binary::send(ty, &Datum::Int(crate::scalars::raw_of_key(ty, *k)))?
        }
        _ => super::binary::send(ty, d)?,
    };
    let word = |b: &[u8]| {
        let mut w = [0u8; 8];
        w[8 - b.len()..].copy_from_slice(b);
        let v = u64::from_be_bytes(w);
        let bits = 8 * b.len() as u32;
        match bits {
            64 => v,
            _ => ((v << (64 - bits)) as i64 >> (64 - bits)) as u64,
        }
    };
    Ok(match ty {
        ColumnType::Uuid | ColumnType::Macaddr | ColumnType::Macaddr8 => Image::Bytes(sent),
        // Its microseconds, days and months, each as the machine holds it, least byte first.
        ColumnType::Interval { .. } => {
            let mut b = sent;
            b[0..8].reverse();
            b[8..12].reverse();
            b[12..16].reverse();
            Image::Bytes(b)
        }
        ColumnType::Name
        | ColumnType::Text(_)
        | ColumnType::Bpchar(_)
        | ColumnType::Bytes
        | ColumnType::Textual(_) => Image::Bytes(sent),
        _ => Image::Word(word(&sent)),
    })
}

/// Two records ordered as `record_image_cmp` orders them: field by field, two NULLs alike and a
/// NULL past any value, each pair by its image; two lengths refused only where no pair differs.
pub(crate) fn records_ordered(
    name: &str,
    ta: ColumnType,
    a: &Item,
    tb: ColumnType,
    b: &Item,
) -> Result<std::cmp::Ordering> {
    use std::cmp::Ordering::*;
    if let Some(t) = unimaged(ta).or(unimaged(tb)) {
        return Err(image_refused(name, t));
    }
    let (fa, fb) = (fields(ta), fields(tb));
    let (Item::Record(va), Item::Record(vb)) = (a, b) else {
        return Ok(Equal);
    };
    for (j, ((f, x), (g, y))) in fa.iter().zip(va).zip(fb.iter().zip(vb)).enumerate() {
        fields_alike(j, f, g)?;
        let o = match (x, y) {
            (Item::Null, Item::Null) => Equal,
            (Item::Null, _) => Greater,
            (_, Item::Null) => Less,
            (Item::Scalar(p), Item::Scalar(q)) => image(f.ty, p)?.cmp(&image(g.ty, q)?),
            _ => return Err(image_refused(name, f.ty)),
        };
        if o != Equal {
            return Ok(o);
        }
    }
    lengths_alike(fa, fb)?;
    Ok(Equal)
}

/// Whether one of the record image operators holds between two records.
fn image_holds(name: &str, ta: ColumnType, a: &Item, tb: ColumnType, b: &Item) -> Result<bool> {
    Ok(match name {
        "*=" => records_same(ta, a, tb, b)?,
        "*<>" => !records_same(ta, a, tb, b)?,
        _ => {
            let o = records_ordered(name, ta, a, tb, b)?;
            match name {
                "*<" => o.is_lt(),
                "*<=" => o.is_le(),
                "*>" => o.is_gt(),
                _ => o.is_ge(),
            }
        }
    })
}

/// The refusal of two fields at one place whose types differ.
fn fields_alike(j: usize, f: &Field, g: &Field) -> Result<()> {
    let (s, t) = (field_type(f), field_type(g));
    if s != t {
        return Err(Error::new(format!(
            "cannot compare dissimilar column types {s} and {t} at record column {}",
            j + 1
        )));
    }
    Ok(())
}

/// The refusal of two records of different lengths, asked once no pair of fields has differed.
fn lengths_alike(fa: &[Field], fb: &[Field]) -> Result<()> {
    if fa.len() != fb.len() {
        return Err(Error::new(
            "cannot compare record types with different numbers of columns",
        ));
    }
    Ok(())
}

/// Two records compared as `record_image_eq` walks them: each pair of fields of one type, two NULLs
/// the same, stopping at the first that differ; two lengths refused only where no pair differs.
pub(crate) fn records_same(ta: ColumnType, a: &Item, tb: ColumnType, b: &Item) -> Result<bool> {
    let (fa, fb) = (fields(ta), fields(tb));
    let (Item::Record(va), Item::Record(vb)) = (a, b) else {
        return Ok(a == b);
    };
    for (j, ((f, x), (g, y))) in fa.iter().zip(va).zip(fb.iter().zip(vb)).enumerate() {
        fields_alike(j, f, g)?;
        if !same(f.ty, x, g.ty, y) {
            return Ok(false);
        }
    }
    lengths_alike(fa, fb)?;
    Ok(true)
}

/// Whether two values of one type hold the same bytes in PostgreSQL's tuples. A record inside
/// another carries its row type, so two of different shapes differ.
fn same(ta: ColumnType, a: &Item, tb: ColumnType, b: &Item) -> bool {
    let of = |t: ColumnType| match t {
        ColumnType::Composed(r) => Some(r.def()),
        _ => None,
    };
    match (a, b) {
        (Item::Null, Item::Null) => true,
        (Item::Scalar(x), Item::Scalar(y)) => scalars_same(ta, x, tb, y),
        (
            Item::Array {
                elements: x,
                dims: dx,
                lower: lx,
            },
            Item::Array {
                elements: y,
                dims: dy,
                lower: ly,
            },
        ) => {
            let element = |t: ColumnType| match of(t) {
                Some(Composed::Array { element, .. } | Composed::Vector { element }) => *element,
                _ => t,
            };
            dx == dy
                && lx == ly
                && x.len() == y.len()
                && x.iter()
                    .zip(y)
                    .all(|(p, q)| same(element(ta), p, element(tb), q))
        }
        (Item::Record(x), Item::Record(y)) => {
            ta == tb
                && x.len() == y.len()
                && fields(ta)
                    .iter()
                    .zip(x.iter().zip(y))
                    .all(|(f, (p, q))| same(f.ty, p, f.ty, q))
        }
        (
            Item::Range {
                flags: fx,
                lower: lx,
                upper: ux,
            },
            Item::Range {
                flags: fy,
                lower: ly,
                upper: uy,
            },
        ) => {
            let subtype = |t| crate::composed::range_of(t).map_or(t, |r| r.0);
            let bound = |p: &Option<Box<Item>>, q: &Option<Box<Item>>| match (p, q) {
                (None, None) => true,
                (Some(p), Some(q)) => same(subtype(ta), p, subtype(tb), q),
                _ => false,
            };
            fx == fy && bound(lx, ly) && bound(ux, uy)
        }
        (Item::Multirange(x), Item::Multirange(y)) => {
            let range = |t: ColumnType| match of(t) {
                Some(Composed::Multirange { range, .. }) => *range,
                _ => t,
            };
            x.len() == y.len()
                && x.iter()
                    .zip(y)
                    .all(|(p, q)| same(range(ta), p, range(tb), q))
        }
        _ => false,
    }
}

/// Two scalars: a numeric, a bit string and a type held as its text by what its output writes, which
/// their modifiers and their spellings leave one; anything else as held.
fn scalars_same(ta: ColumnType, x: &Datum, tb: ColumnType, y: &Datum) -> bool {
    match (x, y) {
        (Datum::Compound(p), Datum::Compound(q)) => same(ta, &p.item, tb, &q.item),
        _ if ta.is_numeric() || ta.is_bits() || matches!(ta, ColumnType::Textual(_)) => {
            crate::composed::scalar_out(ta, x) == crate::composed::scalar_out(tb, y)
        }
        _ => x == y,
    }
}

/// Whether two rows' values are written alike: a composed value by its parts, as its key holds its
/// class alone.
pub(super) fn held_alike(a: &[Datum], b: &[Datum]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| match (x, y) {
            (Datum::Compound(p), Datum::Compound(q)) => p.item == q.item,
            _ => x == y,
        })
}

/// The record a row constructor makes of its values: its fields named as PostgreSQL names them, each
/// of its value's type, a literal's kept apart as `unknown`, which is no other type.
pub(super) fn anonymous(types: &[(ColumnType, bool)]) -> ColumnType {
    anonymous_of(types, &[])
}

/// Whether a type is a row constructor's record whose fields are of `fields`' types.
pub(super) fn is_anonymous(ty: ColumnType, fields: &[(ColumnType, bool)]) -> bool {
    matches!(ty, ColumnType::Composed(r)
        if matches!(r.def(), Composed::Record { name, .. } if name == "record"))
        && is_record_of(ty, fields)
}

/// Whether a type is a record or a row type whose fields are of `fields`' types: a relation's whole
/// row's.
pub(super) fn is_record_of(ty: ColumnType, fields: &[(ColumnType, bool)]) -> bool {
    matches!(ty, ColumnType::Composed(r)
        if matches!(r.def(), Composed::Record { fields: f, .. }
            if f.len() == fields.len()
                && f.iter().zip(fields).all(|(a, b)| a.ty == b.0)))
}

/// The record a row constructor makes, each field of the domain its value's column is of, where
/// `domains` names one.
pub(super) fn anonymous_of(types: &[(ColumnType, bool)], domains: &[Option<String>]) -> ColumnType {
    crate::composed::type_of(Composed::Record {
        name: "record".into(),
        fields: types
            .iter()
            .enumerate()
            .map(|(i, &(ty, literal))| {
                let mut f = Field::new(&format!("f{}", i + 1), ty);
                if literal {
                    f.domain = Some("unknown".into());
                } else if let Some(Some(d)) = domains.get(i) {
                    f.domain = Some(d.clone());
                }
                f
            })
            .collect(),
    })
}

/// A row constructor's fields, each its value's type or, for a literal, text as `unknown`; none where
/// a value's type is not known.
pub(super) fn field_types(
    parts: &[&Expr],
    types: &[Option<ColumnType>],
) -> Option<Vec<(ColumnType, bool)>> {
    parts
        .iter()
        .zip(types)
        .map(|(e, t)| match t {
            Some(t) => Some((*t, false)),
            None if unknown(e) => Some((ColumnType::Text(None), true)),
            None => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How many levels of one operator's runs a condition nests, along any path.
    fn levels(e: &Expr, op: &BinaryOperator) -> usize {
        match e {
            Expr::BinaryOp { left, op: o, right } if o == op => {
                1 + levels(left, op).max(levels(right, op))
            }
            Expr::BinaryOp { left, right, .. } => levels(left, op).max(levels(right, op)),
            Expr::Nested(x) => levels(x, op),
            _ => 0,
        }
    }

    /// An OR or an AND of any length past two arms is held as deep as the log of its arms, its
    /// arms in the order written, so that no walk of it goes a level an arm; its text unchanged.
    #[test]
    fn a_run_of_or_or_and_is_held_as_deep_as_the_log_of_its_arms() {
        let or: Vec<String> = (0..47).map(|k| format!("(a = {k} AND b = {})", k * 7)).collect();
        let and: Vec<String> = (0..47).map(|k| format!("c <> {k}")).collect();
        let sql = format!("SELECT 1 FROM t WHERE ({}) AND ({})", or.join(" OR "), and.join(" AND "));
        let statements = parse_sql(&sql).unwrap();
        let Statement::Query(q) = &statements[0] else {
            panic!("{sql}")
        };
        let sqlparser::ast::SetExpr::Select(s) = q.body.as_ref() else {
            panic!("{sql}")
        };
        let w = s.selection.as_ref().unwrap();
        assert_eq!(levels(w, &BinaryOperator::Or), 6);
        assert_eq!(levels(w, &BinaryOperator::And), 7);
        assert_eq!(w.to_string(), sql.split(" WHERE ").nth(1).unwrap());
    }

    /// How many levels of set operations a query body nests, along any path.
    fn set_levels(s: &sqlparser::ast::SetExpr) -> usize {
        match s {
            sqlparser::ast::SetExpr::SetOperation { left, right, .. } => {
                1 + set_levels(left).max(set_levels(right))
            }
            _ => 0,
        }
    }

    /// A UNION ALL of more than two arms is held as deep as the log of its arms, its arms in the
    /// order written and the last on its top's right; held so again it is unchanged, its text too.
    #[test]
    fn a_run_of_union_all_is_held_balanced_to_its_last_arm() {
        let arms: Vec<String> = (0..8).map(|k| format!("SELECT {k}")).collect();
        let sql = arms.join(" UNION ALL ");
        let statements = parse_sql(&sql).unwrap();
        let Statement::Query(q) = &statements[0] else {
            panic!("{sql}")
        };
        assert_eq!(set_levels(&q.body), 4);
        let sqlparser::ast::SetExpr::SetOperation { right, .. } = q.body.as_ref() else {
            panic!("{sql}")
        };
        assert_eq!(right.to_string(), "SELECT 7");
        assert_eq!(balanced(statements[0].clone()), statements[0]);
        assert_eq!(q.to_string(), sql);
    }
}
