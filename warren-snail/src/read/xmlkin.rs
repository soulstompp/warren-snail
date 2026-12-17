//! query_to_xml and its kin (the `table_`, `schema_` and `database_` forms, each with its
//! `xmlschema` and `xml_and_xmlschema`), answered as the shared 18.6 answers them, built without
//! libxml: each refused as *unsupported XML feature* where that server reaches a name to write, after
//! what it reads before it (the question run, the relation or the schema found). A question giving
//! no rows, or rows of no columns, is written whole, as it writes no name.

use super::pipeline::Value;
use crate::catalog::ColumnType;
use crate::regs::RegKind;
use crate::textual::Textual;
use crate::{Error, Result};

/// The kin, each by its name.
const KIN: [&str; 12] = [
    "query_to_xml",
    "query_to_xmlschema",
    "query_to_xml_and_xmlschema",
    "table_to_xml",
    "table_to_xmlschema",
    "table_to_xml_and_xmlschema",
    "schema_to_xml",
    "schema_to_xmlschema",
    "schema_to_xml_and_xmlschema",
    "database_to_xml",
    "database_to_xmlschema",
    "database_to_xml_and_xmlschema",
];

/// The namespace every document's top element declares.
const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";

/// The shared 18.6's refusal of every name it would write.
fn unsupported() -> Error {
    Error::coded(
        "0A000",
        "unsupported XML feature\nDETAIL:  This functionality requires the server to be built with \
         libxml support.",
    )
}

/// Whether a question calls one of the kin that runs a question by its text.
pub(super) fn runs_text(q: &sqlparser::ast::Query) -> bool {
    super::relations::words(&super::image::written(q))
        .iter()
        .any(|w| KIN[..3].contains(&w.as_str()))
}

/// A call of one of the kin, where it is one; NULL where an argument is, each being strict.
pub(super) fn call(
    name: &str,
    args: &[(Value, bool)],
    reads: Option<&dyn super::relations::Reads>,
    release: u8,
) -> Result<Option<Value>> {
    if !KIN.contains(&name) {
        return Ok(None);
    }
    if args.iter().any(|(v, _)| v.is_null()) {
        return Ok(Some(Value::Null));
    }
    match name.split('_').next() {
        Some("query") => {
            let text = args[0].0.text().unwrap_or_default();
            if text.trim_matches(|c: char| c == ';' || c.is_whitespace()).is_empty() {
                return Err(Error::coded("22000", "invalid query"));
            }
            let (types, rows) = super::tsearch::ran(&text, reads, name == "query_to_xml")?;
            if name != "query_to_xml" || (!types.is_empty() && !rows.is_empty()) {
                return Err(unsupported());
            }
            let forest = flag(&args[2].0)?;
            let target = args[3].0.text().unwrap_or_default();
            Ok(Some(Value::Typed(
                ColumnType::Textual(Textual::Xml),
                written(rows.len(), forest, &target),
            )))
        }
        Some("table") => {
            if let Value::Text(t) = &args[0].0 {
                crate::regs::reg_parse(RegKind::Class, t, release)?;
            }
            Err(unsupported())
        }
        Some("schema") => {
            let schema = args[0].0.text().unwrap_or_default();
            crate::regs::reg_parse(RegKind::Namespace, &super::calls::quote_ident(&schema), release)?;
            Err(unsupported())
        }
        _ => Err(unsupported()),
    }
}

/// A boolean argument.
fn flag(v: &Value) -> Result<bool> {
    match v {
        Value::Bool(b) => Ok(*b),
        other => match super::pipeline::boolean_of(&other.text().unwrap_or_default())? {
            Value::Bool(b) => Ok(b),
            _ => Ok(false),
        },
    }
}

/// The document of `rows` rows of no columns: under one `table` element, or each its own `row`
/// element where `forest`, as `query_to_xml_internal` writes them.
fn written(rows: usize, forest: bool, target: &str) -> String {
    let top = |name: &str| {
        let ns = if target.is_empty() {
            String::new()
        } else {
            format!(" xmlns=\"{target}\"")
        };
        format!("<{name} xmlns:xsi=\"{XSI}\"{ns}>\n")
    };
    if forest {
        return format!("{}</row>\n\n", top("row")).repeat(rows);
    }
    format!("{}\n{}</table>\n", top("table"), "<row>\n</row>\n\n".repeat(rows))
}
