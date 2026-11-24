use std::fmt;

/// Everything the snail refuses or fails on, as one sentence saying why, and PostgreSQL's SQLSTATE
/// where its words alone do not tell it.
#[derive(Debug)]
pub struct Error(pub String, Option<&'static str>);

pub type Result<T> = std::result::Result<T, Error>;

/// The HINT PostgreSQL gives under *operator does not exist* of an operator of two operands.
pub(crate) const NO_OPERATOR: &str = "\nHINT:  No operator matches the given name and argument \
     types. You might need to add explicit type casts.";

/// The HINT PostgreSQL gives under *operator does not exist* of a prefix operator.
pub(crate) const NO_PREFIX_OPERATOR: &str = "\nHINT:  No operator matches the given name and \
     argument type. You might need to add an explicit type cast.";

/// The HINT PostgreSQL gives under *operator is not unique*.
pub(crate) const OPERATOR_NOT_UNIQUE: &str = "\nHINT:  Could not choose a best candidate operator. \
     You might need to add explicit type casts.";

/// The HINT PostgreSQL gives under *function … does not exist* of a call no function takes.
pub(crate) const NO_FUNCTION: &str = "\nHINT:  No function matches the given name and argument \
     types. You might need to add explicit type casts.";

/// The HINT PostgreSQL gives under *function … is not unique*.
pub(crate) const FUNCTION_NOT_UNIQUE: &str = "\nHINT:  Could not choose a best candidate \
     function. You might need to add explicit type casts.";

/// The HINT PostgreSQL gives under *column … is of type … but expression is of type …*.
pub(crate) const NOT_ASSIGNED: &str = "\nHINT:  You will need to rewrite or cast the expression.";

/// The HINT PostgreSQL gives under *operator … is not a valid ordering operator*.
pub(crate) const NOT_ORDERING: &str = "\nHINT:  Ordering operators must be \"<\" or \">\" members \
     of btree operator families.";

/// PostgreSQL's refusal of an operator no form of which takes its operands' types, with its HINT:
/// of a prefix operator, `left` none.
pub(crate) fn no_operator(left: Option<&str>, op: &str, right: &str) -> Error {
    Error::new(match left {
        Some(l) => format!("operator does not exist: {l} {op} {right}{NO_OPERATOR}"),
        None => format!("operator does not exist: {op} {right}{NO_PREFIX_OPERATOR}"),
    })
}

/// PostgreSQL's refusal of a value of type `from` given a column of type `to` no assignment cast
/// reaches, with its HINT.
pub(crate) fn not_assigned(column: &str, to: &str, from: &str) -> Error {
    Error::new(format!(
        "column \"{column}\" is of type {to} but expression is of type {from}{NOT_ASSIGNED}"
    ))
}

impl Error {
    pub fn new(msg: impl Into<String>) -> Self {
        Error(msg.into(), None)
    }

    /// A failure PostgreSQL raises with `code`, where the same words are raised with another code
    /// elsewhere.
    pub fn coded(code: &'static str, msg: impl Into<String>) -> Self {
        Error(msg.into(), Some(code))
    }

    /// PostgreSQL's SQLSTATE, where the sentence is PostgreSQL's own failure: of a transaction or of
    /// what it may do (that a retry may succeed, that it waited in a ring, that it holds what it may
    /// not take), of a constraint, of a value, or of a name, each in PostgreSQL's words.
    pub fn sqlstate(&self) -> Option<&'static str> {
        if self.1.is_some() {
            return self.1;
        }
        let first = self.0.lines().next().unwrap_or_default();
        if let Some(code) = said(first) {
            return Some(code);
        }
        Some(if first.starts_with("could not serialize access") {
            "40001"
        } else if first.starts_with("deadlock detected") {
            "40P01"
        } else if first.starts_with("could not obtain lock on row") {
            "55P03"
        } else if first.starts_with("current transaction is aborted") {
            "25P02"
        } else if first.starts_with("cannot execute ")
            && first.ends_with(" in a read-only transaction")
        {
            "25006"
        } else if first.ends_with("must be called before any query")
            || first.ends_with("must be set before any query")
        {
            "25001"
        } else if first == "cannot use serializable mode in a hot standby" {
            "0A000"
        } else {
            return None;
        })
    }
}

/// How a refusal's first line is told by its words.
enum Words {
    /// It is these.
    Is(&'static str),
    /// It starts with these.
    Starts(&'static str),
    /// It starts with the first, and holds the second after it.
    Holds(&'static str, &'static str),
}

/// Each failure of a constraint, a value or a name by PostgreSQL's words for it, and its SQLSTATE;
/// read in order, a RESTRICT before the foreign key's other refusal.
const SAID: &[(Words, &str)] = &[
    (Words::Starts("duplicate key value violates unique constraint "), "23505"),
    (Words::Holds("cursor \"", "\" is not a simply updatable scan of table \""), "24000"),
    (Words::Starts("cannot insert a non-DEFAULT value into column \""), "428C9"),
    (Words::Holds("new row for relation ", " violates check constraint "), "23514"),
    (Words::Holds("check constraint ", " is violated by some row"), "23514"),
    (Words::Holds("value for domain ", " violates check constraint "), "23514"),
    (Words::Holds("null value in column ", " violates not-null constraint"), "23502"),
    (Words::Holds("column ", " contains null values"), "23502"),
    (Words::Holds("domain ", " does not allow null values"), "23502"),
    (
        Words::Holds("update or delete on table ", " violates RESTRICT setting of foreign key "),
        "23001",
    ),
    (Words::Holds("insert or update on table ", " violates foreign key constraint "), "23503"),
    (Words::Holds("update or delete on table ", " violates foreign key constraint "), "23503"),
    (Words::Starts("conflicting key value violates exclusion constraint "), "23P01"),
    (Words::Starts("new row violates check option for view "), "44000"),
    (Words::Is("smallint out of range"), "22003"),
    (Words::Is("integer out of range"), "22003"),
    (Words::Is("bigint out of range"), "22003"),
    (Words::Starts("numeric field overflow"), "22003"),
    (Words::Holds("value \"", "\" is out of range for type "), "22003"),
    (Words::Holds("\"", "\" is out of range for type "), "22003"),
    (Words::Starts("value out of range: "), "22003"),
    (Words::Starts("value too long for type "), "22001"),
    (Words::Is("division by zero"), "22012"),
    (Words::Is("cannot take logarithm of zero"), "2201E"),
    (Words::Is("cannot take logarithm of a negative number"), "2201E"),
    (Words::Is("cannot take square root of a negative number"), "2201F"),
    (Words::Is("zero raised to a negative power is undefined"), "2201F"),
    (Words::Starts("nextval: reached maximum value of sequence "), "2200H"),
    (Words::Starts("nextval: reached minimum value of sequence "), "2200H"),
    (Words::Holds("setval: value ", " is out of bounds for sequence "), "22003"),
    (Words::Holds("currval of sequence \"", "\" is not yet defined in this session"), "55000"),
    (Words::Is("lastval is not yet defined in this session"), "55000"),
    (Words::Starts("cannot open relation \""), "42809"),
    (Words::Starts("could not open relation with OID "), "XX000"),
    (Words::Starts("improper relation name (too many dotted names): "), "42601"),
    (Words::Starts("improper qualified name (too many dotted names): "), "42601"),
    (Words::Holds("parameter \"", "\" cannot be reset"), "0A000"),
    (Words::Starts("cross-database references are not implemented: "), "0A000"),
    (Words::Starts("cannot rename system column \""), "0A000"),
    (Words::Is("invalid name syntax"), "42602"),
    (Words::Holds("MAXVALUE (", ") is out of range for sequence data type "), "22023"),
    (Words::Holds("MINVALUE (", ") is out of range for sequence data type "), "22023"),
    (Words::Holds("MINVALUE (", ") must be less than MAXVALUE ("), "22023"),
    (Words::Starts("START value ("), "22023"),
    (Words::Starts("RESTART value ("), "22023"),
    (Words::Is("INCREMENT must not be zero"), "22023"),
    (Words::Holds("CACHE (", ") must be greater than zero"), "22023"),
    (Words::Starts("invalid value for parameter \""), "22023"),
    (Words::Starts("invalid normalization form: "), "22023"),
    (Words::Holds("time zone \"", "\" appears to use leap seconds"), "22023"),
    (Words::Holds("time zone \"", "\" not recognized"), "22023"),
    (Words::Holds("interval time zone \"", "\" must be finite"), "22023"),
    (Words::Holds("interval time zone \"", "\" must not include months or days"), "22023"),
    (Words::Starts("step size cannot "), "22023"),
    (Words::Starts("start value cannot be "), "22023"),
    (Words::Starts("stop value cannot be "), "22023"),
    (Words::Holds("setseed parameter ", " is out of allowed range [-1,1]"), "22023"),
    (Words::Is("lower bound must be less than or equal to upper bound"), "22023"),
    (Words::Is("lower bound cannot be NaN"), "22023"),
    (Words::Is("upper bound cannot be NaN"), "22023"),
    (Words::Is("lower bound cannot be infinity"), "22023"),
    (Words::Is("upper bound cannot be infinity"), "22023"),
    (Words::Is("argument must be empty or one-dimensional array"), "22000"),
    (Words::Is("cannot concatenate incompatible arrays"), "2202E"),
    (Words::Is("timestamp out of range"), "22008"),
    (Words::Is("interval out of range"), "22008"),
    (Words::Starts("interval field value out of range: \""), "22015"),
    (Words::Is("canceling statement due to statement timeout"), "57014"),
    (Words::Holds("cannot convert value from ", " without time zone usage"), "0A000"),
    (Words::Is("time zone interval must be HOUR or HOUR TO MINUTE"), "42601"),
    (Words::Starts("syntax error at or near \""), "42601"),
    (Words::Is("syntax error at end of input"), "42601"),
    (Words::Is("DEFAULT is not allowed in this context"), "42601"),
    (Words::Holds("", " is outside the valid range for parameter \""), "22023"),
    (Words::Holds("parameter \"", "\" requires a Boolean value"), "22023"),
    (Words::Holds("SET ", " takes only one argument"), "22023"),
    (Words::Starts("unrecognized configuration parameter \""), "42704"),
    (Words::Holds("parameter \"", "\" cannot be changed"), "55P02"),
    (Words::Is("conflicting or redundant options"), "42601"),
    (Words::Holds("column \"", "\" is a generated column"), "42601"),
    (Words::Holds("column \"", "\" is an identity column"), "42601"),
    (Words::Holds("column \"", " but expression is of type "), "42804"),
    (Words::Holds("", " cannot be matched"), "42804"),
    (Words::Holds("argument of ", " must be type boolean, not type "), "42804"),
    (Words::Holds("argument of ", " must be type bigint, not type "), "42804"),
    (Words::Holds("cannot use type ", " in IS JSON predicate"), "42804"),
    (Words::Is("array subscript must have type integer"), "42804"),
    (Words::Starts("collations are not supported by type "), "42804"),
    (Words::Starts("aggregate functions are not allowed in "), "42803"),
    (
        Words::Holds("column \"", "\" must appear in the GROUP BY clause or be used in an aggregate function"),
        "42803",
    ),
    (Words::Holds("subquery uses ungrouped column \"", "\" from outer query"), "42803"),
    (Words::Starts("grouping operations are not allowed in "), "42803"),
    (Words::Is("aggregate function calls cannot be nested"), "42803"),
    (
        Words::Is("arguments to GROUPING must be grouping expressions of the associated query level"),
        "42803",
    ),
    (Words::Is("GROUPING must have fewer than 32 arguments"), "54023"),
    (Words::Is("CUBE is limited to 12 elements"), "54011"),
    (Words::Is("too many grouping sets present (maximum 4096)"), "54001"),
    (Words::Starts("window functions are not allowed in "), "42P20"),
    (Words::Starts("set-returning functions are not allowed in "), "0A000"),
    (Words::Is("aggregate function calls cannot contain set-returning function calls"), "0A000"),
    (Words::Is("window function calls cannot contain set-returning function calls"), "0A000"),
    (Words::Holds("argument of ", " must not return a set"), "42804"),
    (Words::Is("row comparison operator must not return a set"), "42804"),
    (
        Words::Is("for SELECT DISTINCT, ORDER BY expressions must appear in select list"),
        "42P10",
    ),
    (
        Words::Is("in an aggregate with DISTINCT, ORDER BY expressions must appear in argument list"),
        "42P10",
    ),
    (Words::Is("DISTINCT is not implemented for window functions"), "0A000"),
    (Words::Is("aggregate ORDER BY is not implemented for window functions"), "0A000"),
    (Words::Is("cannot use multiple ORDER BY clauses with WITHIN GROUP"), "42601"),
    (Words::Is("cannot use DISTINCT with WITHIN GROUP"), "42601"),
    (
        Words::Is("SELECT DISTINCT ON expressions must match initial ORDER BY expressions"),
        "42P10",
    ),
    (Words::Holds("ORDER BY position ", " is not in select list"), "42P10"),
    (Words::Is("invalid UNION/INTERSECT/EXCEPT ORDER BY clause"), "0A000"),
    (Words::Holds("GROUP BY position ", " is not in select list"), "42P10"),
    (Words::Holds("DISTINCT ON position ", " is not in select list"), "42P10"),
    (Words::Holds("argument of ", " must not contain variables"), "42P10"),
    (Words::Starts("JSON object does not contain key "), "2203A"),
    (Words::Holds("syntax error at or near ", " of jsonpath input"), "42601"),
    (Words::Starts("could not find jsonpath variable "), "42704"),
    (Words::Starts("non-integer constant in "), "42601"),
    (Words::Starts("stack depth limit exceeded"), "54001"),
    (Words::Starts("return type mismatch in function declared to return "), "42P13"),
    (Words::Is("input parameters after one with a default value must also have defaults"), "42P13"),
    (Words::Holds("parameter name \"", "\" used more than once"), "42P13"),
    (Words::Is("inline SQL function body only valid for language SQL"), "42P13"),
    (Words::Is("duplicate function body specified"), "42P13"),
    (Words::Is("no language specified"), "42P13"),
    (Words::Is("cannot change return type of existing function"), "42P13"),
    (Words::Holds("cannot change name of input parameter \"", "\""), "42P13"),
    (Words::Is("cannot remove parameter defaults from existing function"), "42P13"),
    (Words::Is("function result type must be specified"), "42P13"),
    (Words::Holds("function result type must be ", " because of OUT parameters"), "42P13"),
    (Words::Is("only input parameters can have default values"), "42P13"),
    (Words::Is("OUT and INOUT arguments aren't allowed in TABLE functions"), "42601"),
    (Words::Starts("argument of DEFAULT must be type "), "42804"),
    (Words::Is("cannot use subquery in DEFAULT expression"), "0A000"),
    (Words::Holds("argument name \"", "\" used more than once"), "42601"),
    (Words::Is("positional argument cannot follow named argument"), "42601"),
    (Words::Holds("ORDER BY \"", "\" is ambiguous"), "42702"),
    (Words::Holds("GROUP BY \"", "\" is ambiguous"), "42702"),
    (Words::Holds("DISTINCT ON \"", "\" is ambiguous"), "42702"),
    (Words::Holds("column reference \"", "\" is ambiguous"), "42702"),
    (Words::Holds("", " columns available but "), "42P10"),
    (Words::Starts("could not identify an equality operator for type "), "42883"),
    (Words::Starts("could not identify an ordering operator for type "), "42883"),
    (Words::Starts("could not identify a comparison function for type "), "42883"),
    (Words::Is("unequal number of entries in row expressions"), "42601"),
    (Words::Is("cannot compare rows of zero length"), "0A000"),
    (Words::Is("input of anonymous composite types is not implemented"), "0A000"),
    (Words::Starts("cannot cast type "), "42846"),
    (Words::Is("ON CONFLICT DO UPDATE command cannot affect row a second time"), "21000"),
    (Words::Is("more than one row returned by a subquery used as an expression"), "21000"),
    (Words::Is("subquery must return only one column"), "42601"),
    (
        Words::Is("FULL JOIN is only supported with merge-joinable or hash-joinable join conditions"),
        "0A000",
    ),
    (Words::Starts("invalid input syntax for type date:"), "22007"),
    (Words::Starts("invalid input syntax for type time:"), "22007"),
    (Words::Starts("invalid input syntax for type time with time zone:"), "22007"),
    (Words::Starts("invalid input syntax for type timestamp:"), "22007"),
    (Words::Starts("invalid input syntax for type timestamp with time zone:"), "22007"),
    (Words::Starts("invalid input syntax for type interval:"), "22007"),
    (Words::Starts("invalid input syntax for type "), "22P02"),
    (Words::Starts("malformed array literal: "), "22P02"),
    (Words::Starts("malformed record literal: "), "22P02"),
    (Words::Starts("malformed range literal: "), "22P02"),
    (Words::Starts("malformed multirange literal: "), "22P02"),
    (Words::Holds("\"", "\" is not a valid binary digit"), "22P02"),
    (Words::Holds("\"", "\" is not a valid hexadecimal digit"), "22P02"),
    (Words::Holds("bit string length ", " does not match type bit("), "22026"),
    (Words::Starts("bit string too long for type bit varying("), "22001"),
    (Words::Starts("date/time field value out of range"), "22008"),
    (Words::Holds("relation \"", "\" does not exist"), "42P01"),
    (Words::Starts("missing FROM-clause entry for table "), "42P01"),
    (
        Words::Holds(
            "invalid reference to FROM-clause entry for table ",
            "The combining JOIN type must be INNER or LEFT for a LATERAL reference.",
        ),
        "42P10",
    ),
    (Words::Starts("invalid reference to FROM-clause entry for table "), "42P01"),
    (Words::Holds("relation \"", " clause not found in FROM clause"), "42P01"),
    (Words::Holds("FOR ", " is not allowed with "), "0A000"),
    (Words::Holds("FOR ", " cannot be applied to the nullable side of an outer join"), "0A000"),
    (Words::Is("LIMIT must not be negative"), "2201W"),
    (Words::Is("OFFSET must not be negative"), "2201X"),
    (Words::Holds("", " can only be used in transaction blocks"), "25P01"),
    (Words::Holds("column \"", "\" specified more than once"), "42701"),
    (Words::Holds("column name \"", "\" appears more than once in USING clause"), "42701"),
    (Words::Holds("common column name \"", "\" appears more than once in "), "42702"),
    (Words::Holds("table name \"", "\" specified more than once"), "42712"),
    (Words::Holds("WITH query name \"", "\" specified more than once"), "42712"),
    (Words::Starts("multiple assignments to same column \""), "42601"),
    (Words::Holds("column \"", "\" already exists"), "42701"),
    (Words::Holds("column name \"", "\" conflicts with a system column name"), "42701"),
    (Words::Holds("relation \"", "\" already exists"), "42P07"),
    (Words::Holds("schema \"", "\" already exists"), "42P06"),
    (Words::Holds("collation \"", " already exists"), "42710"),
    (Words::Is("ICU rules cannot be specified unless locale provider is ICU"), "42P17"),
    (Words::Starts("could not open collator for locale \""), "22023"),
    (Words::Holds("table \"", "\" does not exist"), "42P01"),
    (Words::Holds("view \"", "\" does not exist"), "42P01"),
    (Words::Holds("materialized view \"", "\" does not exist"), "42P01"),
    (Words::Holds("sequence \"", "\" does not exist"), "42P01"),
    (Words::Holds("index \"", "\" does not exist"), "42704"),
    (Words::Holds("\"", "\" is not a table"), "42809"),
    (Words::Holds("\"", "\" is not a view"), "42809"),
    (Words::Holds("\"", "\" is not a materialized view"), "42809"),
    (Words::Holds("\"", "\" is not a sequence"), "42809"),
    (Words::Holds("\"", "\" is not an index"), "42809"),
    (Words::Holds("\"", "\" is a composite type"), "42809"),
    (Words::Holds("value ", " out of bounds for option \""), "22023"),
    (Words::Starts("unrecognized parameter \""), "22023"),
    (Words::Holds("invalid value for ", " option \""), "22023"),
    (Words::Holds("parameter \"", "\" specified more than once"), "22023"),
    (Words::Is("RESET must not include values for parameters"), "42601"),
    (Words::Is("too many column names were specified"), "42601"),
    (Words::Holds("tablespace \"", "\" does not exist"), "42704"),
    (Words::Is("only shared relations can be placed in pg_global tablespace"), "22023"),
    (Words::Is("constraints on permanent tables may reference only permanent tables"), "42P16"),
    (Words::Holds("could not change table \"", " because it references "), "42P16"),
    (Words::Starts("multiple primary keys for table \""), "42P16"),
    (Words::Holds("ALTER action ", " cannot be performed on relation \""), "42809"),
    (Words::Is("WITH CHECK OPTION not supported on recursive views"), "0A000"),
    (Words::Holds("cannot drop ", " requires it"), "2BP01"),
    (Words::Starts("DROP INDEX CONCURRENTLY does not support "), "0A000"),
    (Words::Holds("permission denied: \"", "\" is a system catalog"), "42501"),
    (Words::Holds("schema \"", "\" does not exist"), "3F000"),
    (Words::Is("no schema has been selected to create in"), "3F000"),
    (Words::Holds("type \"", "\" does not exist"), "42704"),
    (Words::Holds("\"", "\" is not a domain"), "42809"),
    (Words::Holds("referenced ", " was concurrently dropped"), "42704"),
    (Words::Holds("collation \"", "\" does not exist"), "42704"),
    (Words::Holds("text search parser \"", "\" does not exist"), "42704"),
    (Words::Holds("cannot call ", " on a non-array"), "22023"),
    (Words::Holds("cannot call ", " on an object"), "22023"),
    (Words::Holds("cannot call ", " on a scalar"), "22023"),
    (Words::Holds("cannot call ", " on an array"), "22023"),
    (Words::Holds("argument of ", " must be an array of objects"), "22023"),
    (Words::Starts("unacceptable schema name \""), "42939"),
    (Words::Holds("cannot drop ", " because it is required by the database system"), "2BP01"),
    (
        Words::Starts("cannot drop desired object(s) because other objects depend on them"),
        "2BP01",
    ),
    (Words::Holds("constraint \"", "\" already exists"), "42710"),
    (Words::Holds("type \"", "\" already exists"), "42710"),
    (Words::Holds("function \"", "\" already exists with same argument types"), "42723"),
    (Words::Holds("column \"", "\" does not exist"), "42703"),
    (Words::Holds("column ", " does not exist"), "42703"),
    (Words::Starts("operator does not exist: "), "42883"),
    (Words::Holds("operator ", " is not a valid ordering operator"), "42809"),
    (Words::Holds("function ", " does not exist"), "42883"),
    (Words::Starts("operator is not unique: "), "42725"),
    (Words::Holds("function ", " is not unique"), "42725"),
    (Words::Starts("could not find a function named \""), "42883"),
    (Words::Holds("procedure ", " does not exist"), "42883"),
    (Words::Holds("procedure ", " is not unique"), "42725"),
    (Words::Starts("more than one function named \""), "42725"),
    (Words::Starts("could not find a procedure named \""), "42883"),
    (Words::Is("invalid attribute in procedure definition"), "42P13"),
    (Words::Starts("SQL functions cannot return type "), "42P13"),
    (Words::Is("COST must be positive"), "22023"),
    (Words::Is("ROWS must be positive"), "22023"),
    (Words::Is("ROWS is not applicable when function does not return a set"), "22023"),
    (Words::Holds("language \"", "\" does not support inline code execution"), "0A000"),
    (Words::Holds("language \"", "\" does not exist"), "42704"),
    (Words::Holds("transform for type ", " does not exist"), "42704"),
    (Words::Starts("SQL functions cannot have arguments of type "), "42P13"),
    (Words::Is("cannot change routine kind"), "42809"),
    (Words::Starts("could not determine data type of parameter "), "42P18"),
    (Words::Starts("inconsistent types deduced for parameter "), "42P08"),
    (Words::Starts("there is no parameter $"), "42P02"),
    (Words::Holds("prepared statement \"", "\" already exists"), "42P05"),
    (Words::Holds("prepared statement \"", "\" does not exist"), "26000"),
    (Words::Starts("wrong number of parameters for prepared statement \""), "42601"),
    (Words::Holds("parameter $", " cannot be coerced to the expected type "), "42804"),
    (Words::Is("cannot use subquery in EXECUTE parameter"), "0A000"),
    (Words::Holds("cannot drop ", " because other objects depend on it"), "2BP01"),
    (Words::Starts("cannot drop system column \""), "0A000"),
    (Words::Is("cannot truncate a table referenced in a foreign key constraint"), "0A000"),
    (Words::Starts("nondeterministic collations are not supported for "), "0A000"),
    (Words::Holds("WITH query \"", "\" does not have a RETURNING clause"), "0A000"),
    (Words::Is("WITH CHECK OPTION is supported only on automatically updatable views"), "0A000"),
    (Words::Starts("cannot insert into column \""), "0A000"),
    (Words::Starts("cannot update column \""), "0A000"),
    (Words::Starts("cannot insert into view \""), "55000"),
    (Words::Starts("cannot update view \""), "55000"),
    (Words::Starts("cannot delete from view \""), "55000"),
    (Words::Is("VALUES lists must all be the same length"), "42601"),
    (Words::Is("INSERT has more expressions than target columns"), "42601"),
    (Words::Is("INSERT has more target columns than expressions"), "42601"),
    (
        Words::Is("there is no unique or exclusion constraint matching the ON CONFLICT specification"),
        "42P10",
    ),
    (
        Words::Is("ON CONFLICT DO UPDATE requires inference specification or constraint name"),
        "42601",
    ),
    (Words::Holds("constraint \"", "\" for table \""), "42704"),
    (Words::Holds("constraint \"", "\" of relation \""), "42704"),
    (Words::Holds("trigger \"", "\" for table \""), "42704"),
    (Words::Holds("column \"", "\" is in a primary key"), "42P16"),
    (Words::Starts("cannot alter system column \""), "0A000"),
    (Words::Holds("statistics target ", " is too low"), "22023"),
    (Words::Starts("invalid storage type \""), "22023"),
    (Words::Holds("column data type ", " can only have storage PLAIN"), "0A000"),
    (Words::Holds("column data type ", " does not support compression"), "0A000"),
    (Words::Starts("compression method lz4 not supported"), "0A000"),
    (Words::Starts("invalid compression method \""), "22023"),
    (Words::Holds("column \"", " must be declared NOT NULL before identity can be added"), "55000"),
    (Words::Holds("column \"", "\" is already an identity column"), "55000"),
    (Words::Holds("column \"", " already has a default value"), "55000"),
    (Words::Starts("could not create exclusion constraint \""), "23P01"),
    (Words::Starts("cannot alter type of a column used by "), "0A000"),
    (Words::Starts("cannot specify USING when altering type of generated column"), "42611"),
    (Words::Holds("column \"", "\" cannot be cast automatically to type "), "42804"),
    (Words::Holds("default for column \"", "\" cannot be cast automatically to type "), "42804"),
    (Words::Holds("foreign key constraint \"", "\" cannot be implemented"), "42804"),
    (Words::Holds("access method \"", "\" is not of type TABLE"), "42809"),
    (Words::Holds("access method \"", "\" does not exist"), "42704"),
    (Words::Is("tables declared WITH OIDS are not supported"), "0A000"),
    (Words::Is("oids requires a Boolean value"), "42601"),
    (Words::Holds("relation \"", "\" is invalid in LIKE clause"), "42809"),
    (Words::Starts("conflicting not-null constraint names \""), "XX000"),
    (Words::Starts("sql parser error: "), "42601"),
];

/// The SQLSTATE PostgreSQL raises a failure with, where `first` is its words.
fn said(first: &str) -> Option<&'static str> {
    SAID.iter().find_map(|(w, code)| {
        let held = match w {
            Words::Is(s) => first == *s,
            Words::Starts(s) => first.starts_with(s),
            Words::Holds(s, t) => first.strip_prefix(s).is_some_and(|rest| rest.contains(t)),
        };
        held.then_some(*code)
    })
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

macro_rules! from {
    ($($t:ty),*) => {$(
        impl From<$t> for Error {
            fn from(e: $t) -> Self {
                Error(e.to_string(), None)
            }
        }
    )*};
}

from!(
    std::io::Error,
    parquet::errors::ParquetError,
    arrow::error::ArrowError,
    sqlparser::parser::ParserError,
    sqlparser::tokenizer::TokenizerError
);
