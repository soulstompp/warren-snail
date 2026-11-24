//! Unicode normalization as PostgreSQL 18.6's `unicode_norm.c` makes it, read from its own tables
//! (`norms.txt`, written by inner-warren's `norms.nu` from its source, Unicode 16.0): `normalize()`
//! and IS NORMALIZED, each in NFC, NFD, NFKC or NFKD.

use crate::{Error, Result};
use std::collections::HashMap;
use std::sync::OnceLock;

// Hangul's syllables, decomposed and composed by arithmetic.
const SBASE: u32 = 0xAC00;
const LBASE: u32 = 0x1100;
const VBASE: u32 = 0x1161;
const TBASE: u32 = 0x11A7;
const LCOUNT: u32 = 19;
const VCOUNT: u32 = 21;
const TCOUNT: u32 = 28;
const NCOUNT: u32 = VCOUNT * TCOUNT;
const SCOUNT: u32 = LCOUNT * NCOUNT;

/// A normalization form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Form {
    Nfc,
    Nfd,
    Nfkc,
    Nfkd,
}

impl Form {
    /// The form a name gives, in any case (`unicode_norm_form_from_string`).
    pub(crate) fn named(name: &str) -> Result<Form> {
        match name.to_ascii_uppercase().as_str() {
            "NFC" => Ok(Form::Nfc),
            "NFD" => Ok(Form::Nfd),
            "NFKC" => Ok(Form::Nfkc),
            "NFKD" => Ok(Form::Nfkd),
            _ => Err(Error::new(format!("invalid normalization form: {name}"))),
        }
    }

    /// The form IS NORMALIZED names, NFC where it names none.
    pub(crate) fn of(form: Option<&sqlparser::ast::NormalizationForm>) -> Form {
        use sqlparser::ast::NormalizationForm as N;
        match form {
            None | Some(N::NFC) => Form::Nfc,
            Some(N::NFD) => Form::Nfd,
            Some(N::NFKC) => Form::Nfkc,
            Some(N::NFKD) => Form::Nfkd,
        }
    }

    /// Its name, as its keyword writes it.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Form::Nfc => "NFC",
            Form::Nfd => "NFD",
            Form::Nfkc => "NFKC",
            Form::Nfkd => "NFKD",
        }
    }

    fn compat(self) -> bool {
        matches!(self, Form::Nfkc | Form::Nfkd)
    }

    fn recomposes(self) -> bool {
        matches!(self, Form::Nfc | Form::Nfkc)
    }
}

/// The quick check's answer of a code point, or of a string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Check {
    Yes,
    No,
    Maybe,
}

/// A code point's entry: its canonical combining class, its decomposition, and whether that is a
/// compatibility one.
struct Entry {
    class: u8,
    compat: bool,
    decomposition: Vec<u32>,
}

struct Tables {
    entries: HashMap<u32, Entry>,
    /// The code point two code points recompose to.
    recomposed: HashMap<(u32, u32), u32>,
    nfc: HashMap<u32, Check>,
    nfkc: HashMap<u32, Check>,
}

fn tables() -> &'static Tables {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let hex = |s: &str| u32::from_str_radix(s, 16).expect("a code point of norms.txt");
        let mut t = Tables {
            entries: HashMap::new(),
            recomposed: HashMap::new(),
            nfc: HashMap::new(),
            nfkc: HashMap::new(),
        };
        let mut recompositions = Vec::new();
        let mut section = "";
        for line in include_str!("norms.txt").lines() {
            if let Some(name) = line.strip_prefix("= ") {
                section = name;
                continue;
            }
            let f: Vec<&str> = line.split(' ').collect();
            let check = |s: &str| if s == "n" { Check::No } else { Check::Maybe };
            match section {
                "decompositions" => {
                    let decomposition = match f[3] {
                        "-" => Vec::new(),
                        d => d.split(',').map(hex).collect(),
                    };
                    let class = f[1].parse().expect("a class of norms.txt");
                    t.entries.insert(
                        hex(f[0]),
                        Entry {
                            class,
                            compat: f[2] == "k",
                            decomposition,
                        },
                    );
                }
                "recompositions" => recompositions.push(hex(f[0])),
                "nfc" => {
                    t.nfc.insert(hex(f[0]), check(f[1]));
                }
                _ => {
                    t.nfkc.insert(hex(f[0]), check(f[1]));
                }
            }
        }
        for cp in recompositions {
            if let [a, b] = t.entries[&cp].decomposition[..] {
                t.recomposed.insert((a, b), cp);
            }
        }
        t
    })
}

/// A code point's canonical combining class: 0 where the tables hold none for it.
fn class(cp: u32) -> u8 {
    tables().entries.get(&cp).map_or(0, |e| e.class)
}

fn is_syllable(cp: u32) -> bool {
    (SBASE..SBASE + SCOUNT).contains(&cp)
}

/// A code point's full decomposition, appended (`decompose_code`).
fn decompose(cp: u32, compat: bool, out: &mut Vec<u32>) {
    if is_syllable(cp) {
        let s = cp - SBASE;
        out.push(LBASE + s / NCOUNT);
        out.push(VBASE + (s % NCOUNT) / TCOUNT);
        if s % TCOUNT != 0 {
            out.push(TBASE + s % TCOUNT);
        }
        return;
    }
    match tables().entries.get(&cp) {
        Some(e) if !e.decomposition.is_empty() && (compat || !e.compat) => {
            for &d in &e.decomposition {
                decompose(d, compat, out);
            }
        }
        _ => out.push(cp),
    }
}

/// What a starter and the code point after it recompose to, where they do (`recompose_code`).
fn recompose(start: u32, cp: u32) -> Option<u32> {
    if (LBASE..LBASE + LCOUNT).contains(&start) && (VBASE..VBASE + VCOUNT).contains(&cp) {
        return Some(SBASE + ((start - LBASE) * VCOUNT + (cp - VBASE)) * TCOUNT);
    }
    if is_syllable(start) && (start - SBASE) % TCOUNT == 0 && cp > TBASE && cp < TBASE + TCOUNT {
        return Some(start + (cp - TBASE));
    }
    tables().recomposed.get(&(start, cp)).copied()
}

/// The code points normalized (`unicode_normalize`): decomposed, put in canonical order, and for
/// NFC and NFKC recomposed.
fn normalized(form: Form, input: &[u32]) -> Vec<u32> {
    let mut d = Vec::with_capacity(input.len());
    for &cp in input {
        decompose(cp, form.compat(), &mut d);
    }
    // Each pair whose classes stand out of order exchanged, stepping back to look again.
    let mut at = 1;
    while at < d.len() {
        let (before, after) = (class(d[at - 1]), class(d[at]));
        if before == 0 || after == 0 || before <= after {
            at += 1;
            continue;
        }
        d.swap(at - 1, at);
        at = if at > 1 { at - 1 } else { at + 1 };
    }
    if !form.recomposes() || d.is_empty() {
        return d;
    }
    let mut out = Vec::with_capacity(d.len());
    out.push(d[0]);
    let mut last: i32 = -1;
    let mut starter_at = 0;
    for &cp in &d[1..] {
        let c = i32::from(class(cp));
        match recompose(out[starter_at], cp) {
            Some(composite) if last < c => out[starter_at] = composite,
            _ if c == 0 => {
                starter_at = out.len();
                last = -1;
                out.push(cp);
            }
            _ => {
                last = c;
                out.push(cp);
            }
        }
    }
    out
}

/// The quick check over the code points (`unicode_is_normalized_quickcheck`): MAYBE for NFD and
/// NFKD, whose tables it does not hold.
fn quick_check(form: Form, input: &[u32]) -> Check {
    let held = match form {
        Form::Nfc => &tables().nfc,
        Form::Nfkc => &tables().nfkc,
        Form::Nfd | Form::Nfkd => return Check::Maybe,
    };
    let mut last = 0;
    let mut result = Check::Yes;
    for &cp in input {
        let c = class(cp);
        if last > c && c != 0 {
            return Check::No;
        }
        match held.get(&cp) {
            Some(Check::No) => return Check::No,
            Some(Check::Maybe) => result = Check::Maybe,
            _ => {}
        }
        last = c;
    }
    result
}

fn code_points(s: &str) -> Vec<u32> {
    s.chars().map(u32::from).collect()
}

/// Whether a call is written as SQL's own NORMALIZE(…): its name `normalize` unquoted and in no
/// schema, which PostgreSQL's grammar reads as pg_catalog's, its second argument a form's keyword.
pub(crate) fn spelled(f: &sqlparser::ast::Function) -> bool {
    matches!(f.name.0.as_slice(), [sqlparser::ast::ObjectNamePart::Identifier(i)]
        if i.quote_style.is_none() && i.value.eq_ignore_ascii_case("normalize"))
}

/// The form a NORMALIZE(…) call's second argument names as its keyword: NFC, NFD, NFKC or NFKD,
/// unquoted, in any case.
pub(crate) fn keyword(e: &sqlparser::ast::Expr) -> Option<Form> {
    match e {
        sqlparser::ast::Expr::Identifier(i) if i.quote_style.is_none() => {
            Form::named(&i.value).ok()
        }
        _ => None,
    }
}

/// The form a NORMALIZE(…) call's argument at `at` names as its keyword, where the call is so
/// spelled and that argument is its second.
pub(crate) fn keyword_at(
    f: &sqlparser::ast::Function,
    at: usize,
    e: &sqlparser::ast::Expr,
) -> Option<Form> {
    (at == 1 && spelled(f)).then(|| keyword(e)).flatten()
}

/// A text normalized to the form (`unicode_normalize_func`).
pub(crate) fn normalize(s: &str, form: Form) -> String {
    normalized(form, &code_points(s))
        .into_iter()
        .map(|cp| char::from_u32(cp).expect("a normalization's code point is a character"))
        .collect()
}

/// Whether a text is in the form (`unicode_is_normalized`): the quick check where it answers, else
/// the text against its normalization.
pub(crate) fn is_normalized(s: &str, form: Form) -> bool {
    let input = code_points(s);
    match quick_check(form, &input) {
        Check::Yes => true,
        Check::No => false,
        Check::Maybe => normalized(form, &input) == input,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tables_hold_18_6_s_counts() {
        let t = tables();
        assert_eq!(t.entries.len(), 6843);
        assert_eq!(t.recomposed.len(), 961);
        assert_eq!(t.nfc.len(), 1252);
        assert_eq!(t.nfkc.len(), 5096);
    }
}
