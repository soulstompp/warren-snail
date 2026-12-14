//! PostgreSQL's settings as a writer's session takes them: those the snail answers under, fixed;
//! those that change no answer, taken at any value PostgreSQL takes; those the session reads where
//! they act, taken so too; those it answers under one value of, taken at that value alone; the
//! transaction's modes; and the server's own, refused by name.
//! Each value is read and shown as PostgreSQL's `guc.c` reads and shows it. pg_settings holds a row
//! of every setting the release shows, a session's own at its value and source, a server's own
//! with each of its values refused by name where a statement reads it, as SHOW refuses it.

use super::pipeline::Value;
use crate::catalog::ColumnType;
use crate::{Error, Result};

/// One of PostgreSQL's settings, as its release's `pg_settings` lists it.
#[derive(Debug)]
pub(crate) struct Guc {
    pub(crate) name: &'static str,
    vartype: &'static str,
    unit: &'static str,
    /// Its boot value, empty where it has none.
    pub(crate) boot: &'static str,
    /// Whether it has no boot value: pg_settings shows NULL.
    boot_null: bool,
    enumvals: Vec<&'static str>,
    min: &'static str,
    max: &'static str,
    context: &'static str,
    category: &'static str,
    short_desc: &'static str,
    extra_desc: &'static str,
}

fn read_table(text: &'static str) -> Vec<Guc> {
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .map(|l| {
            let f: Vec<&str> = l.split('|').collect();
            Guc {
                name: f[0],
                vartype: f[1],
                unit: f[2],
                boot: if f[3] == "\\N" { "" } else { f[3] },
                boot_null: f[3] == "\\N",
                enumvals: f[4].split(',').filter(|s| !s.is_empty()).collect(),
                min: f[5],
                max: f[6],
                context: f[7],
                category: f[8],
                short_desc: f[9],
                extra_desc: f[10],
            }
        })
        .collect()
}

/// The settings of the file's release: 19's for 19, 18.6's for the releases before it.
fn table(release: u8) -> &'static [Guc] {
    static T18: std::sync::OnceLock<Vec<Guc>> = std::sync::OnceLock::new();
    static T19: std::sync::OnceLock<Vec<Guc>> = std::sync::OnceLock::new();
    if release >= 19 {
        T19.get_or_init(|| read_table(include_str!("../settings19.txt")))
    } else {
        T18.get_or_init(|| read_table(include_str!("../settings18.txt")))
    }
}

/// A setting by its name, in any case, as the file's release has it.
pub(crate) fn find(release: u8, name: &str) -> Option<&'static Guc> {
    table(release)
        .iter()
        .find(|g| g.name.eq_ignore_ascii_case(name))
}

/// How the snail takes a setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// One the snail answers under, at its one value.
    Fixed,
    /// One that changes no answer: taken at any value PostgreSQL takes.
    Taken,
    /// One the session reads where it acts, as PostgreSQL's session does: taken at any value
    /// PostgreSQL takes.
    Read,
    /// One the snail answers under one value of: taken at it, refused at any other for the reason.
    Own(&'static str, &'static str),
    /// The transaction's modes, and the session's for the transactions after.
    Mode,
    /// The schemas a name no schema qualifies is looked for in: taken at any list of names, as
    /// PostgreSQL's check_search_path takes it, and read by every name a statement reads.
    Path,
    /// A fact of the snail PostgreSQL shows: its value.
    Preset(&'static str),
    /// A name with a dot, the session's own variable: taken at any value.
    Custom,
    /// The server's own.
    Server,
}

/// The settings that change no answer: the planner's, the memory and workers a statement may use,
/// the messages sent and logged, and VACUUM's, which a snail never runs.
const TAKEN: [&str; 16] = [
    "statement_timeout",
    "lock_timeout",
    "application_name",
    "client_min_messages",
    "check_function_bodies",
    "trace_notify",
    "trace_sort",
    "synchronize_seqscans",
    "escape_string_warning",
    "default_toast_compression",
    "icu_validation_level",
    "row_security",
    "stats_fetch_consistency",
    "commit_siblings",
    "synchronous_commit",
    "log_parameter_max_length_on_error",
];

/// The settings 18.6 takes a list of values for in a SET: any other is given one.
const LISTS: [&str; 18] = [
    "datestyle",
    "temp_tablespaces",
    "createrole_self_grant",
    "session_preload_libraries",
    "shared_preload_libraries",
    "local_preload_libraries",
    "search_path",
    "log_destination",
    "unix_socket_directories",
    "listen_addresses",
    "synchronous_standby_names",
    "wal_consistency_checking",
    "debug_io_direct",
    "synchronized_standby_slots",
    "restrict_nonsystem_relation_kind",
    "oauth_validator_libraries",
    "output_plugin_libraries",
    "log_connections",
];

/// Whether a SET of the setting of that name, in any case, takes a list of values.
pub(crate) fn takes_a_list(name: &str) -> bool {
    LISTS.iter().any(|l| l.eq_ignore_ascii_case(name))
}

/// The settings whose list 18.6 keeps each value of as a name, quoted where it needs quoting.
const QUOTED: [&str; 8] = [
    "temp_tablespaces",
    "session_preload_libraries",
    "shared_preload_libraries",
    "local_preload_libraries",
    "search_path",
    "unix_socket_directories",
    "oauth_validator_libraries",
    "output_plugin_libraries",
];

/// Whether a SET of the setting of that name, in any case, keeps each value as a name.
pub(crate) fn quotes_a_list(name: &str) -> bool {
    QUOTED.iter().any(|l| l.eq_ignore_ascii_case(name))
}

/// The settings the snail answers under one value of, and why.
const OWN:[(&str, &str); 16] = [
    (
        "idle_in_transaction_session_timeout",
        "the snail ends no session",
    ),
    ("idle_session_timeout", "the snail ends no session"),
    (
        "transaction_timeout",
        "the snail never cancels a transaction",
    ),
    (
        "client_connection_check_interval",
        "a snail has no connection",
    ),
    ("gin_fuzzy_search_limit", "a snail answers every row"),
    ("xmloption", "it changes how xml is read"),
    ("xmlbinary", "it changes how xml writes bytes"),
    ("array_nulls", "it changes how an array's NULL is read"),
    ("transform_null_equals", "it changes what = NULL means"),
    (
        "quote_all_identifiers",
        "it changes the names the snail writes",
    ),
    ("backslash_quote", "it changes how a literal is read"),
    ("exit_on_error", "the snail ends no session"),
    ("default_tablespace", "a snail has no tablespace"),
    ("temp_tablespaces", "a snail has no tablespace"),
    (
        "default_table_access_method",
        "a snail's tables are its own",
    ),
    (
        "restrict_nonsystem_relation_kind",
        "it changes which relations a statement reads",
    ),
];

/// How the snail takes the setting of that name, lower case.
pub(crate) fn kind(release: u8, name: &str) -> Option<Kind> {
    const FIXED: [&str; 8] = [
        "datestyle",
        "intervalstyle",
        "extra_float_digits",
        "bytea_output",
        "standard_conforming_strings",
        "lc_monetary",
        "lc_numeric",
        "lc_time",
    ];
    if FIXED.contains(&name) {
        return Some(Kind::Fixed);
    }
    if name.contains('.') {
        return Some(Kind::Custom);
    }
    let g = find(release, name)?;
    Some(match name {
        "transaction_isolation"
        | "transaction_read_only"
        | "transaction_deferrable"
        | "default_transaction_isolation"
        | "default_transaction_read_only"
        | "default_transaction_deferrable" => Kind::Mode,
        "search_path" => Kind::Path,
        "session_replication_role" | "timezone" | "default_text_search_config" => Kind::Read,
        "client_encoding" => Kind::Own("UTF8", "the snail answers in UTF8"),
        // Its boot value is none: PostgreSQL's Default set is put in place as a server starts.
        "timezone_abbreviations" => Kind::Own(
            "Default",
            "the snail reads PostgreSQL's Default set alone",
        ),
        "server_encoding" => Kind::Preset("UTF8"),
        "integer_datetimes" => Kind::Preset("on"),
        "max_identifier_length" => Kind::Preset("63"),
        _ => match OWN.iter().find(|(n, _)| *n == name) {
            Some((_, why)) => Kind::Own(g.boot, why),
            None if g.boot.is_empty() && name == "application_name" => Kind::Taken,
            None if TAKEN.contains(&name)
                || name.starts_with("enable_")
                || name.starts_with("jit")
                || name.starts_with("geqo")
                || name.starts_with("vacuum_")
                || name.starts_with("debug_print_")
                || name == "debug_pretty_print"
                || name == "debug_parallel_query"
                || name.ends_with("_cost")
                || name.ends_with("_collapse_limit")
                || matches!(
                    name,
                    "work_mem"
                        | "maintenance_work_mem"
                        | "hash_mem_multiplier"
                        | "temp_buffers"
                        | "logical_decoding_work_mem"
                        | "vacuum_buffer_usage_limit"
                        | "effective_cache_size"
                        | "effective_io_concurrency"
                        | "maintenance_io_concurrency"
                        | "io_combine_limit"
                        | "max_parallel_workers"
                        | "max_parallel_workers_per_gather"
                        | "max_parallel_maintenance_workers"
                        | "parallel_leader_participation"
                        | "min_parallel_index_scan_size"
                        | "min_parallel_table_scan_size"
                        | "default_statistics_target"
                        | "cursor_tuple_fraction"
                        | "plan_cache_mode"
                        | "constraint_exclusion"
                        | "recursive_worktable_factor"
                        | "gin_pending_list_limit"
                        | "wal_skip_threshold"
                        | "file_copy_method"
                        | "backend_flush_after"
                        | "min_eager_agg_group_size"
                ) =>
            {
                Kind::Taken
            }
            None => Kind::Server,
        },
    })
}

/// What a SET of a setting comes to.
#[derive(Debug)]
pub(crate) enum Taken {
    /// Nothing: a fixed setting set to the value the snail answers under.
    Nothing,
    /// The value SHOW then gives, or the default where none.
    Stored(Option<String>),
    /// The transaction's or the session's mode, as the statement that sets it.
    Mode(String),
}

/// A custom setting's name, refused in 18.6's words where it is not two or more simple
/// identifiers a period apart: each of letters, `_` and bytes past ASCII, digits and `$` after the
/// first.
pub(crate) fn custom_named(name: &str) -> Result<()> {
    let simple = |p: &str| {
        let mut b = p.bytes();
        b.next().is_some_and(|c| c.is_ascii_alphabetic() || c == b'_' || c >= 0x80)
            && b.all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80)
    };
    match name.contains('.') && name.split('.').all(simple) {
        true => Ok(()),
        false => Err(Error::coded(
            "42602",
            format!(
                "invalid configuration parameter name \"{name}\"\nDETAIL:  Custom parameter names \
                 must be two or more simple identifiers separated by dots."
            ),
        )),
    }
}

/// A SET of `name` to `value`, or to its default where none, as its kind takes it: what it comes
/// to, or its refusal in PostgreSQL's words or the snail's.
pub(crate) fn taken(
    release: u8,
    monetary: crate::monetary::Monetary,
    text_search: crate::tsearch::TextSearch,
    name: &str,
    value: Option<&str>,
) -> Result<Taken> {
    let k = kind(release, name)
        .ok_or_else(|| Error::new(format!("unrecognized configuration parameter \"{name}\"")))?;
    let g = find(release, name);
    Ok(match k {
        Kind::Fixed => {
            let words = vec![value.unwrap_or("default").to_string()];
            super::statement::fixed_setting(name, &words, monetary, text_search)?;
            Taken::Nothing
        }
        Kind::Read if name == "timezone" => Taken::Stored(match value {
            Some(v) => Some(timezone(g.expect("a setting of the release"), v)?),
            None => None,
        }),
        Kind::Read if name == "default_text_search_config" => Taken::Stored(
            value.map(crate::tsearch::setting_of).transpose()?,
        ),
        Kind::Taken | Kind::Read => Taken::Stored(match value {
            Some(v) => Some(normalized(g.expect("a setting of the release"), v)?),
            None => None,
        }),
        Kind::Custom => {
            custom_named(name)?;
            Taken::Stored(value.map(str::to_string))
        }
        Kind::Own(own, why) => {
            let shown = match value {
                None => None,
                Some(v) if name == "client_encoding" => {
                    let clean: String = v
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric())
                        .collect::<String>()
                        .to_ascii_lowercase();
                    Some(match clean.as_str() {
                        "utf8" | "unicode" => "UTF8".to_string(),
                        _ => v.to_string(),
                    })
                }
                Some(v) => Some(normalized(g.expect("a setting of the release"), v)?),
            };
            if let Some(s) = shown.as_deref().filter(|s| *s != own) {
                return Err(Error::new(match why.is_empty() {
                    true => format!("SET {name} to {s} is refused: the snail reads no {name}"),
                    false => format!(
                        "SET {name} to {s} is refused: the snail answers under {name} {}, as {why}",
                        if own.is_empty() { "''" } else { own }
                    ),
                }));
            }
            Taken::Stored(shown)
        }
        Kind::Mode => {
            let g = g.expect("a setting of the release");
            let value = match value {
                Some(v) => normalized(g, v)?,
                None => g.boot.to_string(),
            };
            let words = match (name, value.as_str()) {
                (n, v) if n.ends_with("isolation") => format!("ISOLATION LEVEL {v}"),
                (n, "on") if n.ends_with("read_only") => "READ ONLY".into(),
                (n, _) if n.ends_with("read_only") => "READ WRITE".into(),
                (_, "on") => "DEFERRABLE".into(),
                _ => "NOT DEFERRABLE".into(),
            };
            Taken::Mode(match name.starts_with("default_") {
                true => format!("SET SESSION CHARACTERISTICS AS TRANSACTION {words}"),
                false => format!("SET TRANSACTION {words}"),
            })
        }
        // A SET writes its list as PostgreSQL flattens it; set_config gives it as written.
        Kind::Path => Taken::Stored(match value {
            Some(v) => Some(crate::path::checked(v)?.to_string()),
            None => None,
        }),
        Kind::Preset(_) => {
            return Err(Error::new(format!(
                "parameter \"{name}\" cannot be changed"
            )))
        }
        Kind::Server => return Err(server_own(&format!("SET {name}"), name)),
    })
}

fn server_own(what: &str, name: &str) -> Error {
    Error::new(format!(
        "{what} is refused: {name} is the server's own setting, and a snail has no server"
    ))
}

/// The session's settings as a statement reads them: those it set, and its modes as SHOW gives
/// them; and what set_config set since the statement began, each name, value and whether LOCAL.
pub(crate) struct View {
    pub(crate) release: u8,
    pub(crate) monetary: String,
    pub(crate) lc_monetary: crate::monetary::Monetary,
    pub(crate) text_search: crate::tsearch::TextSearch,
    pub(crate) values: std::collections::BTreeMap<String, String>,
    pub(crate) modes: std::collections::BTreeMap<&'static str, &'static str>,
    pub(crate) changed: Vec<(String, Taken, bool)>,
    /// The custom settings the session has met, by their names in lower case, each spelled as it
    /// was first met: PostgreSQL's placeholders, which stand for the session's life.
    pub(crate) met: std::collections::BTreeMap<String, String>,
}

/// The value SET … FROM CURRENT takes for the setting `name`, as written: SHOW's, refused where
/// SHOW knows no such setting, by the name as written.
pub(crate) fn current_shown(view: &View, name: &str) -> Result<String> {
    let lower = name.to_lowercase();
    match kind(view.release, &lower) {
        None if lower == "seed" => shown(view, &lower).map(|(_, v)| v),
        None => Err(Error::new(format!("unrecognized configuration parameter \"{name}\""))),
        Some(Kind::Custom) if !view.met.contains_key(&lower) && !view.values.contains_key(&lower) => {
            Err(Error::new(format!("unrecognized configuration parameter \"{name}\"")))
        }
        Some(_) => shown(view, &lower).map(|(_, v)| v),
    }
}

/// The value SET … FROM CURRENT takes for the setting `name` in a DDL given whole, as a new session
/// reading it holds it: under the release the round holds, the custom settings and the search path
/// the statements before it left, the lc_monetary and default_text_search_config `write`'s flags
/// give, every other setting as a session begins.
pub(crate) fn current_begun(
    name: &str,
    before: &crate::ddl::Before,
    monetary: crate::monetary::Monetary,
    text_search: crate::tsearch::TextSearch,
) -> Result<String> {
    let release = super::handed::release_held();
    let mut view = View::at_start(release, monetary, text_search);
    view.met = before.met.clone();
    if let Some(Some(path)) = &before.path {
        view.values.insert("search_path".into(), path.clone());
    }
    current_shown(&view, name)
}

/// SHOW of a setting: its name as PostgreSQL's SHOW names its column, and its value.
pub(crate) fn shown(view: &View, name: &str) -> Result<(String, String)> {
    // seed is set and never shown, as PostgreSQL's show_random_seed writes it.
    if name == "seed" {
        return Ok(("seed".into(), "unavailable".into()));
    }
    let release = view.release;
    let unknown = || Error::new(format!("unrecognized configuration parameter \"{name}\""));
    let k = kind(release, name).ok_or_else(unknown)?;
    let column = match k {
        Kind::Custom => view.met.get(name).cloned().unwrap_or_else(|| name.to_string()),
        _ => find(release, name).map_or(name.to_string(), |g| g.name.to_string()),
    };
    let value = match k {
        Kind::Fixed => match name {
            "lc_monetary" => view.monetary.clone(),
            _ => super::statement::SETTINGS
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.to_string())
                .expect("a fixed setting"),
        },
        // A placeholder the session met stands empty where nothing sets it now.
        Kind::Custom => match view.values.get(name) {
            Some(v) => v.clone(),
            None if view.met.contains_key(name) => String::new(),
            None => return Err(unknown()),
        },
        Kind::Taken | Kind::Read | Kind::Own(..) | Kind::Path => match view.values.get(name) {
            Some(v) => v.clone(),
            None => match k {
                Kind::Own(own, why) if !why.is_empty() => own.to_string(),
                Kind::Own(..) => {
                    return Err(Error::new(format!(
                        "SHOW {name} is refused: the snail reads no {name}"
                    )))
                }
                // A session begins in UTC, as PostgreSQL's side of a certificate does.
                _ if name == "timezone" => "UTC".to_string(),
                _ if name == "default_text_search_config" => view.text_search.name().to_string(),
                _ => default_shown(find(release, name).expect("a setting of the release")),
            },
        },
        Kind::Mode => view.modes.get(name).expect("a mode's setting").to_string(),
        Kind::Preset(v) => v.to_string(),
        Kind::Server => return Err(server_own(&format!("SHOW {name}"), name)),
    };
    Ok((column, value))
}

impl View {
    /// The settings as a session of the release begins: none set, each mode its default, the
    /// file's lc_monetary and default_text_search_config.
    fn at_start(
        release: u8,
        monetary: crate::monetary::Monetary,
        text_search: crate::tsearch::TextSearch,
    ) -> View {
        const MODES: [&str; 6] = [
            "transaction_isolation",
            "transaction_read_only",
            "transaction_deferrable",
            "default_transaction_isolation",
            "default_transaction_read_only",
            "default_transaction_deferrable",
        ];
        View {
            release,
            monetary: monetary.name(),
            lc_monetary: monetary,
            text_search,
            values: std::collections::BTreeMap::new(),
            modes: MODES
                .into_iter()
                .map(|n| (n, find(release, n).expect("a mode's setting").boot))
                .collect(),
            changed: Vec::new(),
            met: std::collections::BTreeMap::new(),
        }
    }

    /// A custom setting met under the name `spelled`, standing for the session from now on as the
    /// spelling it was first met under.
    pub(crate) fn meets(&mut self, spelled: &str) {
        meets(&mut self.met, spelled);
    }
}

/// A custom setting met under the name `spelled`, kept among `met` where none of its name in any
/// case is; any other setting passed over.
pub(crate) fn meets(met: &mut std::collections::BTreeMap<String, String>, spelled: &str) {
    if spelled.contains('.') {
        met.entry(spelled.to_lowercase()).or_insert_with(|| spelled.to_string());
    }
}

/// What pg_settings' rows are read from where a statement reads pg_settings: no name a statement
/// can write.
pub(crate) const ROWS: &str = "\u{1}pg_settings";

/// What each value of a row of pg_settings is read through: the value, or its refusal where the
/// setting is the server's own.
pub(crate) const VALUE: &str = "\u{1}pg_settings_value";

/// What a value of a row of pg_settings is carried through by a step whose reader reads it through
/// `VALUE` where it uses it: the value, beside its row's name.
pub(crate) const CARRY: &str = "\u{1}pg_settings_carried";

/// pg_settings' columns that hold a setting's value, which a server's own setting refuses.
pub(crate) const VALUES: [&str; 6] = [
    "setting",
    "source",
    "reset_val",
    "sourcefile",
    "sourceline",
    "pending_restart",
];

/// pg_settings' columns, as pg_show_all_settings names them, and their types.
pub(crate) fn columns() -> [(&'static str, ColumnType); 17] {
    let text = ColumnType::Text(None);
    [
        ("name", text),
        ("setting", text),
        ("unit", text),
        ("category", text),
        ("short_desc", text),
        ("extra_desc", text),
        ("context", text),
        ("vartype", text),
        ("source", text),
        ("min_val", text),
        ("max_val", text),
        ("enumvals", super::calls::text_array()),
        ("boot_val", text),
        ("reset_val", text),
        ("sourcefile", text),
        ("sourceline", ColumnType::Int4),
        ("pending_restart", ColumnType::Boolean),
    ]
}

/// The record of a row of pg_settings.
pub(crate) fn record() -> ColumnType {
    crate::composed::type_of(crate::composed::Composed::Record {
        name: "record".into(),
        fields: columns()
            .iter()
            .map(|(n, t)| crate::composed::Field::new(n, *t))
            .collect(),
    })
}

/// pg_settings' rows: every setting the release shows, in its order, each its values in
/// `columns()`' order. A session's own stands at its value, `session` where the session set it,
/// `override` for the transaction's modes and `default` otherwise, and its value as the session
/// began; a server's own holds NULL where its values stand, refused where they are read
/// (`value_read`).
pub(crate) fn rows(release: u8) -> Result<Vec<Vec<Value>>> {
    VIEW.with(|v| {
        let held = v.borrow();
        let begun;
        let view = match held.as_ref() {
            Some(view) => view,
            None => {
                begun = View::at_start(release, crate::monetary::Monetary::C, Default::default());
                &begun
            }
        };
        let start = View::at_start(view.release, view.lc_monetary, view.text_search);
        table(view.release)
            .iter()
            .map(|g| row(view, &start, g))
            .collect()
    })
}

fn row(view: &View, start: &View, g: &Guc) -> Result<Vec<Value>> {
    let text = |s: &str| Value::Text(s.to_string().into());
    let or_null = |s: &str| if s.is_empty() { Value::Null } else { text(s) };
    let lower = g.name.to_ascii_lowercase();
    let k = kind(view.release, &lower).expect("a setting of the release");
    let (setting, source, reset, pending) = match k {
        Kind::Server => (Value::Null, Value::Null, Value::Null, Value::Null),
        _ => {
            let now = shown(view, &lower)?.1;
            let source = match k {
                Kind::Mode if !lower.starts_with("default_") => "override",
                Kind::Mode if now != g.boot => "session",
                _ if view.values.contains_key(&lower) => "session",
                _ => "default",
            };
            let began = shown(start, &lower)?.1;
            (
                text(&raw(g, &now)),
                text(source),
                text(&raw(g, &began)),
                Value::Bool(false),
            )
        }
    };
    let enumvals = match g.enumvals.is_empty() {
        true => Value::Null,
        false => super::calls::text_array_of(g.enumvals.iter().map(|e| Some(e.to_string())).collect()),
    };
    Ok(vec![
        text(g.name),
        setting,
        or_null(g.unit),
        text(g.category),
        text(g.short_desc),
        or_null(g.extra_desc),
        text(g.context),
        text(g.vartype),
        source,
        or_null(g.min),
        or_null(g.max),
        enumvals,
        if g.boot_null { Value::Null } else { text(g.boot) },
        reset,
        Value::Null,
        Value::Null,
        pending,
    ])
}

/// A setting's value as pg_settings writes it: an integer or a real in its base unit, as
/// GetConfigOptionValues writes it; any other as SHOW does.
fn raw(g: &Guc, shown: &str) -> String {
    match g.vartype {
        "integer" => parse_number(shown, g.unit, true)
            .map_or_else(|| shown.to_string(), |v| (v as i64).to_string()),
        "real" => parse_number(shown, g.unit, false).map_or_else(|| shown.to_string(), g_format),
        _ => shown.to_string(),
    }
}

/// A value of the column `column` of pg_settings' row of the setting `name`, read: refused where
/// the setting is the server's own, as SHOW refuses it.
pub(crate) fn value_read(name: &str, column: &str) -> Result<()> {
    let release = VIEW
        .with(|v| v.borrow().as_ref().map(|v| v.release))
        .unwrap_or_else(super::handed::release_held);
    let what = format!("pg_settings.{column} of {name}");
    match kind(release, &name.to_ascii_lowercase()) {
        Some(Kind::Server) => Err(server_own(&what, name)),
        _ => Ok(()),
    }
}

thread_local! {
    static VIEW: std::cell::RefCell<Option<View>> = const { std::cell::RefCell::new(None) };
}

/// The session's settings handed to the statement's set_config and current_setting while it runs;
/// what set_config set comes back as it ends.
pub(crate) struct Viewing;

pub(crate) fn viewing(view: View) -> Viewing {
    VIEW.with(|v| *v.borrow_mut() = Some(view));
    Viewing
}

/// The settings handed to the statement under way, taken from it while a call it reaches runs.
pub(crate) fn view_taken() -> Option<View> {
    VIEW.with(|v| v.borrow_mut().take())
}

/// Hands the statement under way the settings as a call it reached left them.
pub(crate) fn view_handed(view: View) {
    VIEW.with(|v| *v.borrow_mut() = Some(view));
}

/// The settings a function's SET clauses hold through its call, as current_setting and set_config
/// read them; as it ends each put back as it stood before, but one set_config set inside other than
/// LOCAL, which stands, and what set_config set inside of any other setting kept, as 18.6 keeps it.
pub(crate) struct Lent(Option<(Vec<(String, Option<String>)>, usize)>);

pub(crate) fn lent(config: &[(String, String)]) -> Lent {
    VIEW.with(|v| {
        let mut v = v.borrow_mut();
        Lent(v.as_mut().map(|view| {
            let mut before = Vec::new();
            for (name, value) in config {
                view.meets(name);
                let name = name.to_lowercase();
                before.push((name.clone(), view.values.get(&name).cloned()));
                view.values.insert(name, value.clone());
            }
            (before, view.changed.len())
        }))
    })
}

impl Drop for Lent {
    fn drop(&mut self) {
        if let Some((before, changed)) = self.0.take() {
            VIEW.with(|v| {
                if let Some(view) = v.borrow_mut().as_mut() {
                    let inside = view.changed.split_off(changed);
                    for (name, value) in &before {
                        if !inside.iter().any(|(n, _, local)| n == name && !local) {
                            match value {
                                Some(v) => view.values.insert(name.clone(), v.clone()),
                                None => view.values.remove(name),
                            };
                        }
                        read_at_once(view, name);
                    }
                    let held = |n: &String| before.iter().any(|(b, _)| b == n);
                    view.changed.extend(inside.into_iter().filter(|(n, _, local)| !(*local && held(n))));
                }
            });
        }
    }
}

/// The custom settings met so far by the statement under way, those the session met before among
/// them; none outside one.
pub(crate) fn met_so_far() -> std::collections::BTreeMap<String, String> {
    VIEW.with_borrow(|v| v.as_ref().map(|view| view.met.clone()).unwrap_or_default())
}

impl Viewing {
    /// The custom settings met by the statement's end, those the session met before among them.
    pub(crate) fn met(&self) -> std::collections::BTreeMap<String, String> {
        met_so_far()
    }

    /// What set_config set while the statement ran.
    pub(crate) fn changed(self) -> Vec<(String, Taken, bool)> {
        VIEW.with(|v| v.borrow_mut().take())
            .map(|v| v.changed)
            .unwrap_or_default()
    }
}

impl Drop for Viewing {
    fn drop(&mut self) {
        VIEW.with(|v| v.borrow_mut().take());
    }
}

/// The value the session set the setting `name` to, lower case, where its settings are handed to
/// the statement: none where it set none; where none are handed, `None`.
pub(crate) fn handed(name: &str) -> Option<Option<String>> {
    VIEW.with_borrow(|v| v.as_ref().map(|view| view.values.get(name).cloned()))
}

/// current_setting(name, missing_ok), where a session's settings are handed to the statement: its
/// value, or none where missing_ok and no such setting is; where none are handed, `None`.
pub(crate) fn current_setting(name: &str, missing_ok: bool) -> Option<Result<Option<String>>> {
    VIEW.with(|v| {
        let v = v.borrow();
        let view = v.as_ref()?;
        let lower = name.to_lowercase();
        Some(match shown(view, &lower) {
            Ok((_, value)) => Ok(Some(value)),
            Err(_)
                if missing_ok && kind(view.release, &lower).is_none_or(|k| k == Kind::Custom) =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        })
    })
}

/// set_config(name, value, is_local), where a session's settings are handed to the statement: the
/// value SHOW then gives; where none are handed, `None`.
pub(crate) fn set_config(name: &str, value: Option<&str>, local: bool) -> Option<Result<String>> {
    VIEW.with(|v| {
        let mut v = v.borrow_mut();
        let view = v.as_mut()?;
        let lower = name.to_lowercase();
        Some((|| {
            // seed seeds the session's draws as setseed does, and is never shown.
            if lower == "seed" {
                super::prng::seed_lent(seed_value(value)?);
                return Ok("unavailable".to_string());
            }
            // A custom name refused as it is written, before its case is folded.
            if name.contains('.') {
                custom_named(name)?;
            }
            let t = taken(view.release, view.lc_monetary, view.text_search, &lower, value)?;
            match &t {
                Taken::Stored(Some(s)) => {
                    view.values.insert(lower.clone(), s.clone());
                }
                Taken::Stored(None) => {
                    view.values.remove(&lower);
                }
                _ => {}
            }
            let mode = matches!(t, Taken::Mode(_));
            view.meets(name);
            view.changed.push((lower.clone(), t, local));
            read_at_once(view, &lower);
            match (mode, value, find(view.release, &lower)) {
                (true, Some(v), Some(g)) => normalized(g, v),
                (true, None, Some(g)) => Ok(g.boot.to_string()),
                _ => Ok(shown(view, &lower)?.1),
            }
        })())
    })
}

/// What the statement's later steps read of a setting set_config set or a call's SET clauses put
/// back, read by them from now on: the zone its TimeZone names, and its text search configuration;
/// the statement's own hold puts back the session's as it ends.
fn read_at_once(view: &View, name: &str) {
    match name {
        "timezone" => {
            std::mem::forget(crate::zones::in_zone(view.values.get(name).map(String::as_str)));
        }
        "default_text_search_config" => {
            std::mem::forget(crate::tsearch::set_held(view.values.get(name).map(String::as_str)));
        }
        _ => {}
    }
}

/// A routine's settings, refused where they hold seed, which a routine's call cannot set, or a
/// text search configuration none holds, or an lc_monetary other than the one the snail answers
/// under, as they are applied where it runs.
pub(crate) fn held_locally(config: &[(String, String)]) -> Result<()> {
    if config.iter().any(|(n, _)| n.eq_ignore_ascii_case("seed")) {
        return Err(Error::coded("0A000", "parameter \"seed\" cannot be set locally in functions"));
    }
    if let Some((_, v)) = config.iter().find(|(n, _)| n == "lc_monetary") {
        if let Some(under) = VIEW.with(|w| w.borrow().as_ref().map(|w| w.lc_monetary)) {
            super::statement::fixed_setting("lc_monetary", &[v.clone()], under, Default::default())?;
        }
    }
    match config.iter().find(|(n, _)| n == "default_text_search_config") {
        Some((_, v)) => crate::tsearch::setting_of(v).map(|_| ()),
        None => Ok(()),
    }
}

/// The value SET gives seed, a real from -1 to 1 as PostgreSQL's `parse_real` reads it; refused
/// where it gives none, as seed cannot be reset.
pub(crate) fn seed_value(value: Option<&str>) -> Result<f64> {
    let Some(v) = value else {
        return Err(Error::new("parameter \"seed\" cannot be reset"));
    };
    let f: f64 = match v.trim().parse() {
        Ok(f) if !f64::is_nan(f) => f,
        _ => {
            return Err(Error::new(format!(
                "invalid value for parameter \"seed\": \"{v}\""
            )))
        }
    };
    if !(-1.0..=1.0).contains(&f) {
        return Err(Error::new(format!(
            "{} is outside the valid range for parameter \"seed\" (-1 .. 1)",
            g_format(f)
        )));
    }
    Ok(f)
}

/// A setting's value as PostgreSQL's SET reads it and SHOW writes it back, or PostgreSQL's words
/// where it refuses it.
pub(crate) fn normalized(g: &Guc, value: &str) -> Result<String> {
    let invalid = || {
        Error::new(format!(
            "invalid value for parameter \"{}\": \"{value}\"",
            g.name
        ))
    };
    Ok(match g.vartype {
        "bool" => match crate::read::truth(value) {
            Some(true) => "on".into(),
            Some(false) => "off".into(),
            None => {
                return Err(Error::new(format!(
                    "parameter \"{}\" requires a Boolean value",
                    g.name
                )))
            }
        },
        "integer" => {
            let v = parse_number(value, g.unit, true).ok_or_else(invalid)?;
            let v = v.round();
            let (min, max) = (
                g.min.parse::<f64>().unwrap_or(f64::MIN),
                g.max.parse::<f64>().unwrap_or(f64::MAX),
            );
            if !(i32::MIN as f64..=i32::MAX as f64).contains(&v) {
                return Err(invalid());
            }
            if v < min || v > max {
                let (lo, hi) = (min as i64, max as i64);
                return Err(Error::new(format!(
                    "{}{} is outside the valid range for parameter \"{}\" ({}{} .. {}{})",
                    v as i64,
                    unit_suffix(g.unit),
                    g.name,
                    lo,
                    unit_suffix(g.unit),
                    hi,
                    unit_suffix(g.unit)
                )));
            }
            show_int(v as i64, g.unit)
        }
        "real" => {
            let v = parse_number(value, g.unit, false).ok_or_else(invalid)?;
            let (min, max) = (
                g.min.parse::<f64>().unwrap_or(f64::MIN),
                g.max.parse::<f64>().unwrap_or(f64::MAX),
            );
            if v < min || v > max {
                return Err(Error::new(format!(
                    "{}{} is outside the valid range for parameter \"{}\" ({}{} .. {}{})",
                    g_format(v),
                    unit_suffix(g.unit),
                    g.name,
                    g_format(min),
                    unit_suffix(g.unit),
                    g_format(max),
                    unit_suffix(g.unit)
                )));
            }
            show_real(v, g.unit)
        }
        "enum" => {
            let lower = value.to_ascii_lowercase();
            match g.enumvals.iter().find(|e| e.eq_ignore_ascii_case(&lower)) {
                Some(e) => e.to_string(),
                // Hidden spellings of on and off, which PostgreSQL's enums of them take.
                None if g.enumvals.contains(&"on") && g.enumvals.contains(&"off") => {
                    match crate::read::truth(value) {
                        Some(true) => "on".into(),
                        Some(false) => "off".into(),
                        None => return Err(invalid()),
                    }
                }
                None => return Err(invalid()),
            }
        }
        _ => value.to_string(),
    })
}

/// A TimeZone as PostgreSQL's check_timezone reads it, and the name SHOW then writes: `INTERVAL
/// '…'` an offset east of UTC in hours, minutes and seconds alone; a number, hours east of UTC;
/// any other text a zone's name. An offset is named as pg_tzset_offset names it, `<+05:30>-05:30`.
fn timezone(g: &Guc, value: &str) -> Result<String> {
    let invalid = |detail: Option<&str>| {
        Error::new(match detail {
            Some(d) => format!("invalid value for parameter \"{}\": \"{value}\": {d}", g.name),
            None => format!("invalid value for parameter \"{}\": \"{value}\"", g.name),
        })
    };
    let named = |west: i64| {
        crate::zones::offset_name(west)
            .ok_or_else(|| invalid(Some("UTC timezone offset is out of range.")))
    };
    if value.len() >= 8 && value.is_char_boundary(8) && value[..8].eq_ignore_ascii_case("interval")
    {
        let quoted = value[8..].trim_start_matches(c_space);
        let inner = quoted.strip_prefix('\'').ok_or_else(|| invalid(None))?;
        let text = match inner.find('\'') {
            Some(end) if end + 1 == inner.len() => &inner[..end],
            _ => return Err(invalid(None)),
        };
        let v = crate::times::interval_in(text, crate::times::INTERVAL_FULL_RANGE, None)?;
        if v.months != 0 {
            return Err(invalid(Some("Cannot specify months in time zone interval.")));
        }
        if v.days != 0 {
            return Err(invalid(Some("Cannot specify days in time zone interval.")));
        }
        return named(-(v.micros / 1_000_000));
    }
    if let Some(hours) = strtod_whole(value) {
        // C's conversion of the double to a long, toward zero; one past a long's range, or not a
        // number, names no zone.
        let west = -hours * 3600.0;
        if west.is_nan() || west.abs() >= 9.2e18 {
            return Err(invalid(Some("UTC timezone offset is out of range.")));
        }
        return named(west as i64);
    }
    crate::zones::set_name(value)?.ok_or_else(|| invalid(None))
}

/// C's isspace in the C locale.
fn c_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r')
}

/// The number C's strtod reads where it reads the whole of `s` but its leading blanks: a decimal or
/// hexadecimal number, an infinity or NaN; none where something is left after it.
fn strtod_whole(s: &str) -> Option<f64> {
    let t = s.trim_start_matches(c_space);
    let (neg, body) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let lower = body.to_ascii_lowercase();
    let v = if let Some(hex) = lower.strip_prefix("0x").filter(|h| {
        h.as_bytes()
            .first()
            .is_some_and(|c| c.is_ascii_hexdigit() || (*c == b'.' && h.len() > 1))
    }) {
        // A hexadecimal number: digits, a point, digits, and a binary exponent.
        let (mant, exp) = match hex.split_once('p') {
            Some((m, e)) => (m, Some(e)),
            None => (hex, None),
        };
        let (int, frac) = mant.split_once('.').unwrap_or((mant, ""));
        if !int.bytes().chain(frac.bytes()).all(|c| c.is_ascii_hexdigit())
            || int.len() + frac.len() == 0
        {
            return None;
        }
        let mut v = 0f64;
        for c in int.chars() {
            v = v * 16.0 + c.to_digit(16)? as f64;
        }
        let mut scale = 1.0 / 16.0;
        for c in frac.chars() {
            v += c.to_digit(16)? as f64 * scale;
            scale /= 16.0;
        }
        match exp {
            Some(e) => v * 2f64.powi(e.parse::<i32>().ok()?),
            None => v,
        }
    } else if ["infinity", "inf"].contains(&lower.as_str()) {
        f64::INFINITY
    } else if lower == "nan" {
        f64::NAN
    } else {
        match c_number(body, false) {
            Some((v, "")) if !body.starts_with(['+', '-']) => v,
            _ => return None,
        }
    };
    Some(if neg { -v } else { v })
}

/// A setting's default, as SHOW writes it.
pub(crate) fn default_shown(g: &Guc) -> String {
    match g.vartype {
        "integer" => g
            .boot
            .parse()
            .map_or(g.boot.to_string(), |v| show_int(v, g.unit)),
        "real" => g
            .boot
            .parse()
            .map_or(g.boot.to_string(), |v| show_real(v, g.unit)),
        _ => g.boot.to_string(),
    }
}

/// The units a value may name, by its setting's base unit: each name and how many base units it is.
fn units(base: &str) -> &'static [(&'static str, f64)] {
    const KB: f64 = 1024.0;
    match base {
        "B" => &[
            ("TB", KB * KB * KB * KB),
            ("GB", KB * KB * KB),
            ("MB", KB * KB),
            ("kB", KB),
            ("B", 1.0),
        ],
        "kB" => &[
            ("TB", KB * KB * KB),
            ("GB", KB * KB),
            ("MB", KB),
            ("kB", 1.0),
            ("B", 1.0 / KB),
        ],
        "MB" => &[
            ("TB", KB * KB),
            ("GB", KB),
            ("MB", 1.0),
            ("kB", 1.0 / KB),
            ("B", 1.0 / (KB * KB)),
        ],
        "8kB" => &[
            ("TB", KB * KB * KB / 8.0),
            ("GB", KB * KB / 8.0),
            ("MB", KB / 8.0),
            ("kB", 1.0 / 8.0),
            ("B", 1.0 / 8192.0),
        ],
        "ms" => &[
            ("d", 86_400_000.0),
            ("h", 3_600_000.0),
            ("min", 60_000.0),
            ("s", 1000.0),
            ("ms", 1.0),
            ("us", 1.0 / 1000.0),
        ],
        "s" => &[
            ("d", 86_400.0),
            ("h", 3600.0),
            ("min", 60.0),
            ("s", 1.0),
            ("ms", 1.0 / 1000.0),
            ("us", 1.0 / 1_000_000.0),
        ],
        "min" => &[
            ("d", 1440.0),
            ("h", 60.0),
            ("min", 1.0),
            ("s", 1.0 / 60.0),
            ("ms", 1.0 / 60_000.0),
            ("us", 1.0 / 60_000_000.0),
        ],
        _ => &[],
    }
}

/// A value's suffix in a refusal of its range: its base unit, where the setting has one.
fn unit_suffix(base: &str) -> String {
    if base.is_empty() {
        String::new()
    } else {
        format!(" {base}")
    }
}

/// A number as `parse_int` (`integer`) or `parse_real` reads it: C's strtol of any base or strtod,
/// then a unit of its setting's, converted to the base unit and rounded to the unit after it.
fn parse_number(value: &str, base: &str, integer: bool) -> Option<f64> {
    let s = value.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let (mut v, rest) = c_number(s, integer)?;
    let rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let unit = rest.trim_end_matches(|c: char| c.is_ascii_whitespace());
    if !unit.is_empty() {
        let table = units(base);
        let i = table.iter().position(|(n, _)| *n == unit)?;
        v *= table[i].1;
        if let Some(next) = table.get(i + 1) {
            v = (v / next.1).round_ties_even() * next.1;
        }
    }
    v.is_finite().then_some(v)
}

/// The number C's strtol (base 0) or, past it, strtod reads at the start of `s`, and what is left.
fn c_number(s: &str, integer: bool) -> Option<(f64, &str)> {
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let neg = s.starts_with('-');
    if integer && b.get(i) == Some(&b'0') && matches!(b.get(i + 1), Some(b'x' | b'X')) {
        let start = i + 2;
        let end = start
            + b[start..]
                .iter()
                .take_while(|c| c.is_ascii_hexdigit())
                .count();
        if end > start {
            let v = i64::from_str_radix(&s[start..end], 16).ok()? as f64;
            return Some((if neg { -v } else { v }, &s[end..]));
        }
    }
    let digits = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
    let int_end = i + digits;
    let real = matches!(b.get(int_end), Some(b'.' | b'e' | b'E'));
    if integer && !real {
        if digits == 0 {
            return None;
        }
        let text = &s[i..int_end];
        let v = if text.len() > 1 && text.starts_with('0') {
            i64::from_str_radix(text, 8).ok()? as f64
        } else {
            text.parse::<f64>().ok()?
        };
        return Some((if neg { -v } else { v }, &s[int_end..]));
    }
    // strtod: digits, a point, digits, an exponent.
    let mut j = int_end;
    let mut any = digits > 0;
    if b.get(j) == Some(&b'.') {
        j += 1;
        let f = b[j..].iter().take_while(|c| c.is_ascii_digit()).count();
        any |= f > 0;
        j += f;
    }
    if !any {
        let lower = s[i..].to_ascii_lowercase();
        for word in ["infinity", "inf", "nan"] {
            if lower.starts_with(word) {
                let v = if word == "nan" {
                    f64::NAN
                } else {
                    f64::INFINITY
                };
                return (!v.is_nan()).then_some((if neg { -v } else { v }, &s[i + word.len()..]));
            }
        }
        return None;
    }
    if matches!(b.get(j), Some(b'e' | b'E')) {
        let mut k = j + 1;
        if matches!(b.get(k), Some(b'+' | b'-')) {
            k += 1;
        }
        let e = b[k..].iter().take_while(|c| c.is_ascii_digit()).count();
        if e > 0 {
            j = k + e;
        }
    }
    Some((s[..j].parse::<f64>().ok()?, &s[j..]))
}

/// An integer setting as SHOW writes it: past 0, in the greatest unit that divides it.
fn show_int(v: i64, base: &str) -> String {
    if v <= 0 || base.is_empty() {
        return v.to_string();
    }
    for &(name, m) in units(base) {
        if m <= 1.0 || v % (m as i64) == 0 {
            return format!("{}{name}", (v as f64 / m).round_ties_even() as i64);
        }
    }
    v.to_string()
}

/// A real setting as SHOW writes it: past 0, in the greatest unit that gives a whole number within
/// 1e-8, or the smallest.
fn show_real(v: f64, base: &str) -> String {
    if v <= 0.0 || base.is_empty() {
        return g_format(v);
    }
    let mut shown = (v, "");
    for &(name, m) in units(base) {
        let x = v / m;
        shown = (x, name);
        if x > 0.0 && ((x.round_ties_even() / x) - 1.0).abs() <= 1e-8 {
            break;
        }
    }
    format!("{}{}", g_format(shown.0), shown.1)
}

/// A double as C's `%g` writes it: six significant digits, its trailing zeros dropped, an exponent
/// where it is under 1e-4 or 1e6 and over.
pub(crate) fn g_format(v: f64) -> String {
    if v == 0.0 {
        return if v.is_sign_negative() {
            "-0".into()
        } else {
            "0".into()
        };
    }
    if !v.is_finite() {
        return if v.is_nan() {
            "nan".into()
        } else if v > 0.0 {
            "inf".into()
        } else {
            "-inf".into()
        };
    }
    let e = format!("{v:.5e}");
    let (mantissa, exp) = e.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let trim = |s: String| -> String {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s
        }
    };
    if !(-4..6).contains(&exp) {
        let m = trim(mantissa.to_string());
        let sign = if exp < 0 { '-' } else { '+' };
        format!("{m}e{sign}{:02}", exp.abs())
    } else {
        let decimals = (5 - exp).max(0) as usize;
        trim(format!("{v:.decimals$}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_read_and_shown_as_postgresqls_guc_reads_and_shows_them() {
        let g = |n: &str| find(18, n).unwrap();
        for (name, given, shown) in [
            ("work_mem", "65536", "64MB"),
            ("work_mem", "64MB", "64MB"),
            ("work_mem", "1.5MB", "1536kB"),
            ("work_mem", "0x1000", "4MB"),
            ("work_mem", "4097", "4097kB"),
            ("effective_cache_size", "1GB", "1GB"),
            ("effective_cache_size", "100", "800kB"),
            ("statement_timeout", "5000", "5s"),
            ("statement_timeout", "90s", "90s"),
            ("statement_timeout", "2min", "2min"),
            ("statement_timeout", "0", "0"),
            ("random_page_cost", "1.1", "1.1"),
            ("random_page_cost", "4", "4"),
            ("cpu_tuple_cost", "0.00001", "1e-05"),
            ("jit_above_cost", "1000000", "1e+06"),
            ("vacuum_cost_delay", "2", "2ms"),
            ("vacuum_cost_delay", "0.5", "500us"),
            ("enable_seqscan", "of", "off"),
            ("jit", "1", "on"),
            ("client_min_messages", "WARNING", "warning"),
            ("synchronous_commit", "true", "on"),
            ("application_name", "My App", "My App"),
        ] {
            assert_eq!(
                normalized(g(name), given).unwrap(),
                shown,
                "{name} = {given}"
            );
        }
        for (name, given, said) in [
            ("work_mem", "lots", "invalid value for parameter \"work_mem\": \"lots\""),
            (
                "work_mem",
                "10",
                "10 kB is outside the valid range for parameter \"work_mem\" (64 kB .. 2147483647 kB)",
            ),
            ("enable_seqscan", "maybe", "parameter \"enable_seqscan\" requires a Boolean value"),
            ("work_mem", "64 MiB", "invalid value for parameter \"work_mem\": \"64 MiB\""),
        ] {
            assert_eq!(normalized(g(name), given).unwrap_err().to_string(), said);
        }
        assert_eq!(default_shown(g("work_mem")), "4MB");
        assert_eq!(default_shown(g("effective_cache_size")), "4GB");
        assert_eq!(default_shown(find(19, "jit").unwrap()), "off");
    }

    #[test]
    fn each_setting_is_taken_or_refused_by_its_kind() {
        assert_eq!(kind(18, "timezone"), Some(Kind::Read));
        assert_eq!(kind(18, "datestyle"), Some(Kind::Fixed));
        assert_eq!(kind(18, "work_mem"), Some(Kind::Taken));
        assert_eq!(kind(18, "enable_hashjoin"), Some(Kind::Taken));
        assert!(matches!(
            kind(18, "idle_session_timeout"),
            Some(Kind::Own("0", _))
        ));
        assert_eq!(kind(18, "statement_timeout"), Some(Kind::Taken));
        assert_eq!(kind(18, "session_replication_role"), Some(Kind::Read));
        assert_eq!(kind(18, "search_path"), Some(Kind::Path));
        assert_eq!(kind(18, "shared_buffers"), Some(Kind::Server));
        assert_eq!(kind(18, "myapp.user"), Some(Kind::Custom));
        assert_eq!(kind(18, "no_such_setting"), None);
        assert_eq!(kind(18, "enable_eager_aggregate"), None);
        assert_eq!(kind(19, "enable_eager_aggregate"), Some(Kind::Taken));
    }
}

thread_local! {
    static TIMEOUTS: std::cell::Cell<(Option<std::time::Instant>, Option<std::time::Duration>)> =
        const { std::cell::Cell::new((None, None)) };
}

/// A statement's statement_timeout and lock_timeout while it runs, as PostgreSQL's cancel it.
pub(crate) struct Timing((Option<std::time::Instant>, Option<std::time::Duration>));

/// The timeouts a statement runs under, each in milliseconds, none at 0, from now.
pub(crate) fn timing(statement_ms: u64, lock_ms: u64) -> Timing {
    let now = std::time::Instant::now();
    let given = (
        (statement_ms > 0).then(|| now + std::time::Duration::from_millis(statement_ms)),
        (lock_ms > 0).then(|| std::time::Duration::from_millis(lock_ms)),
    );
    Timing(TIMEOUTS.with(|t| t.replace(given)))
}

impl Drop for Timing {
    fn drop(&mut self) {
        TIMEOUTS.with(|t| t.set(self.0));
    }
}

/// A setting of milliseconds, as the session stands it, 0 where it is not set.
pub(crate) fn millis(values: &std::collections::BTreeMap<String, String>, name: &str) -> u64 {
    values
        .get(name)
        .and_then(|v| parse_number(v, "ms", true))
        .map_or(0, |v| v.max(0.0) as u64)
}

fn statement_timeout() -> Error {
    Error::new("canceling statement due to statement timeout")
}

/// Refused where the statement has run past its statement_timeout.
pub(crate) fn in_time() -> Result<()> {
    match TIMEOUTS.with(|t| t.get()).0 {
        Some(at) if std::time::Instant::now() >= at => Err(statement_timeout()),
        _ => Ok(()),
    }
}

/// A lock taken as `take` takes it, waiting where its argument is true: at once where no timeout
/// stands, else asked again until it is taken or a timeout passes, refused in PostgreSQL's words.
pub(crate) fn wait_for_lock(mut take: impl FnMut(bool) -> Result<bool>) -> Result<bool> {
    let (deadline, lock) = TIMEOUTS.with(|t| t.get());
    if deadline.is_none() && lock.is_none() {
        return take(true);
    }
    let began = std::time::Instant::now();
    loop {
        if take(false)? {
            return Ok(true);
        }
        let now = std::time::Instant::now();
        if lock.is_some_and(|l| now >= began + l) {
            return Err(Error::new("canceling statement due to lock timeout"));
        }
        if deadline.is_some_and(|d| now >= d) {
            return Err(statement_timeout());
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}