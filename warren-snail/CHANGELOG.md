# Changelog

## 0.2.1

- A table met by WHERE's `=`s with a relation after it in the FROM, such as `UPDATE t … FROM
  (VALUES …) AS r WHERE t.k = r.k`, is met by their keys when the round's room cannot hold that
  relation whole, just as a JOIN … ON is. Until now, every row of the table was met with every row
  of the relation. This happened inside a transaction whose staged pages had filled the room,
  however short the list.

## 0.2.0

PostgreSQL's types, its other index methods, questions over any number of tables, several snails
at once, and a snail written inside a host that decides its commits.

### What a user of 0.1.1 meets

- **PostgreSQL 16 to 19 only.** 0.2.0 reads and writes the releases 16, 17, 18 and 19; 14 and 15
  are not read. A file whose OIDs came from 14 or 15, and a `--release 14` or `15` to `write`,
  `functions`, `types`, `operators` or `opclasses`, are refused by name, as any release outside 16
  to 19 is.
- **MIT OR Apache-2.0, at the user's option,** where 0.1.0 and 0.1.1 were GPL-3.0-or-later. What
  the crate translates from PostgreSQL, its regular expression package and Snowball stays under
  the notices in NOTICE, each given whole.
- **Unsafe code only where the crate calls C,** in one module, every other module built under
  `#![deny(unsafe_code)]`: the machine's libm where PostgreSQL reads `errno` after a function or
  std's method parts from it, glibc's C.UTF-8 classes and case, its monetary data and, under
  `collations`, ICU's and glibc's collation, each called as PostgreSQL calls it. The file's byte
  locks are taken through `nix`, `errno` read through `errno`.
- **Format 9, and only format 9.** A snail written by 0.2.0 is of format 9, which 0.1.0 and 0.1.1
  do not open. A snail of format 7 or 8, as 0.1.0 and 0.1.1 made it, is refused by name when it is
  opened, saying the way across: *made by 0.1.x: `out` it with 0.1.x and `write` it afresh with
  0.2.0*. Its rows move whole: `write` takes the Parquet files 0.1.x's `out` puts out.
- **A `numeric(p, s)` lies as two columns,** its decimal and whether it is NaN, which PostgreSQL's
  `numeric` may hold: `write` and `blocks` name them `total.value` and `total.nan` for a column
  `total`. An answer's `numeric(p, s)` column is an Arrow struct of the two,
  `{value: Decimal128(p, s), nan: Boolean}`, where 0.1.1 gave the `Decimal128` alone; a sum, an
  average and a pipeline's numeric column are as they were.
- **The API is closed** so that later types and fields come in minor releases: every public enum,
  and 21 of 0.1.1's public structs, are `#[non_exhaustive]`. A `match` on one of the enums needs a
  wildcard arm, and those structs are not built by a literal outside the crate, nor taken apart
  without `..`.
- **Some public items changed beside the closing:**
  - `file::Root` is no longer `Send` or `Sync`; `read::Scan` and `file::Staged` are neither, nor
    unwind-safe; `read::Done` is not unwind-safe.
  - `catalog::shape` takes seven arguments, where it took six.
  - `directory::decode_page` takes the page's upper bound, and `directory::Entry::over` the bound's
    slots.
  - `read::Snail::ask_with` takes its parameters as any type implementing `Param`.
  - `write::Source` has no public `chunks`, and gains private fields, as `Error` does: neither is
    built by a literal outside the crate.
  - `Statement::Insert` has an `overriding` field.
- Two types of the question reader that no public path reaches changed too: `Interval`'s bounds
  are 128 bits, where they were 64, and `Side`'s conditions are a `Cond` each.
- **A `bigint`'s sum is a numeric,** a `Decimal128(38, 0)` named `numeric`, as PostgreSQL's
  `sum(bigint)` is, where 0.1.1 gave a `bigint` that wrapped past its range; a `smallint`'s and an
  `integer`'s are `bigint`s, in a pipeline too.
- **A locking clause locks the rows it returns,** `FOR UPDATE` and the others, to the
  transaction's end, where 0.1.1 answered the question and took no lock.
- **A read alone commits nothing,** as PostgreSQL's commits nothing: the blocks it finds wasted on
  a snail open to write are pruned in the writer's next commit that writes, counted in its
  `Done::blocks_pruned`, where 0.1.1's read pruned them and committed as it ended.
- **A text value is shared:** `Value::Text` holds an `Arc<str>`, where 0.1.1's held a `String`, so
  a row copied counts its text and never copies it. A host making one writes `.into()` (or
  `Value::Text(s.into())` for a `String` `s`); one reading it reads a `&str` as before.

### Added

- **pg_catalog's tables as relations:** `pg_class`, `pg_attribute`, `pg_type`, `pg_namespace`,
  `pg_constraint`, `pg_index`, `pg_attrdef`, `pg_enum`, `pg_sequence`, `pg_collation`, `pg_proc`,
  `pg_range`, `pg_rewrite` and every other table initdb fills, each the built-in rows of the file's
  release, 16 to 19, beside the rows of the file's own objects, in that release's columns. `pg_class`
  alone names the catalog's, pg_catalog searched first. A column only a running server fills (an
  owner, privileges, a node tree, a planner's statistics) is refused by name where a statement asks
  it, a table only a server holds (`pg_authid`, `pg_database`, `pg_statistic` and their kin) whole,
  and across several snails the catalog is not read.
- **A file's own objects have OIDs,** handed out from 16384 in the order its DDL makes them and kept as
  the file grows, so a `regclass`, `regtype`, `regnamespace`, `regcollation`, `regproc` or
  `regprocedure` value names one as PostgreSQL names it: `'t'::regclass`, `'s.u_pkey'::regclass`,
  `'mood[]'::regtype`, a name the search path does not find first qualified by its schema. Its
  writers take them from one counter as each statement is declared, so an object keeps the OID it
  was given whichever transaction commits first, and a rolled-back transaction's are never given
  again; the DDL stays as written, the root recording each statement whose OIDs depart from its
  order. Across several snails, which each count from 16384, such an OID is refused by name.
- **`tableoid` and `ctid`:** a table's OID, and a row's address in the generation its statement reads,
  the first page its block owns and the row's place there from 1. A ctid compared with one from outside
  the statement is refused by name, since a prune moves a live row; `xmin`, `xmax`, `cmin` and `cmax`
  are refused by name, and a column of a system column's name is refused as PostgreSQL refuses it.
- **A session on `exec` as PostgreSQL's:** SAVEPOINT, ROLLBACK TO and RELEASE, a savepoint the
  transaction's staged blocks as they stand, put back with the pages staged since dropped and the
  locks taken since let go; COMMIT AND CHAIN and ROLLBACK AND CHAIN; LOCK TABLE in each of
  PostgreSQL's modes but ACCESS EXCLUSIVE, refused by name since a snail's reader never waits;
  SET, RESET and SHOW of the settings the snail takes, `set_config` and `current_setting`;
  PREPARE, EXECUTE and DEALLOCATE; cursors, FETCH and MOVE in every direction, `WHERE CURRENT OF`;
  COPY in the text, CSV and binary formats, COPY FROM's WHERE, ON_ERROR ignore and REJECT_LIMIT;
  EXPLAIN printing the snail's round; each of them across several snails too. statement_timeout
  and lock_timeout cancel as PostgreSQL's. BEGIN in a transaction, and COMMIT or ROLLBACK outside
  one, warn and go on. A foreign key's check holds its parent's table in ROW SHARE. `exec` takes
  `--param`, `--answers` and `--go-on`. A statement the snail refuses fails its transaction, as
  PostgreSQL's does.
- The types: the integers and serials, the floats, `numeric` past 18 digits, `money`; `text`,
  `varchar`, `character`, `name`, `"char"`, `bytea`, the bit strings, `boolean`, `uuid`; the date
  and time types and `interval`; `oid`, `oid8`, `xid`, `xid8`, `cid`, `pg_lsn`, `tid` and the reg*
  types, named by the release of 16 to 19 the file's OIDs came from; the network types, JSON,
  `jsonpath`, XML, text search, the geometric types, the snapshots, `aclitem` and the planner's
  statistics types; arrays, `int2vector` and `oidvector`, enums, composites, ranges and multiranges,
  domains, a table's row type and the catalog's row types, each with the fields of the file's release.
- The DDL, read a statement at a time, each statement taken or refused by name, and one sqlparser
  reads otherwise than it is written refused: `DEFAULT`, identities, serials and sequences, a
  sequence's state kept in the file; `STORED` and `VIRTUAL` generated columns; `CHECK`, `NOT
  VALID`, `VALIDATE CONSTRAINT`; `UNIQUE` and `NULLS NOT DISTINCT`; `EXCLUDE` and `WITHOUT
  OVERLAPS`; foreign keys, `MATCH SIMPLE` and `FULL`, every action, deferred or not, and `PERIOD`;
  `CREATE TYPE`, `CREATE DOMAIN`, `CREATE COLLATION`, `CREATE FUNCTION … LANGUAGE sql`; operator
  classes, `WITH`, `NULLS FIRST` and `DESC`.
- The indexes: hash, and GiST and SP-GiST on a range, a multirange, an `inet`, text, a point, a box, a
  polygon or a circle, each an order the counts read; a partial index, read where a question implies
  its `WHERE`; GIN on an array, a `jsonb` or a `tsvector`, and GiST on a `tsvector` or a `tsquery`,
  each a strand of the elements its rows hold, read for every operator of their classes and under an
  `OR`; a GiST index with such a key beside a key of another kind, a strand of each.
- A distance read: `ORDER BY v <-> point`, on a point, a box, a polygon or a circle with a GiST or
  SP-GiST index, reads the index's nearest blocks first where that is the fewer pages, each read's
  pages known before it is read, as far as its `LIMIT` needs. A geometric operator's hypotenuse, a
  distance's among them, rounds as the release the file records: PostgreSQL 18's own, and 19's the
  C library's, which part in the last digit.
- BRIN, on all 72 of PostgreSQL 19's operator classes: no order of its own, each block's directory
  entry and each entry above the blocks keeping the operator class's summary (its least and greatest,
  a span, runs of values, or a bloom filter of a power of two of bits), a block ruled out of a
  condition no value it sums can hold. `pages_per_range` and `autosummarize` are read and do nothing.
  A condition on a box column is read alike on any table, a block ruled out by its strand's bounding
  box or by the least and greatest of the box's corners every block keeps.
- The questions: any number of tables, by `JOIN`, commas, `CROSS JOIN`, `LEFT`, `RIGHT` and `FULL
  JOIN`, met by `=`, `<>`, `<`, `<=`, `>` or `>=`; the conditions `<>`, `BETWEEN`, `IS [NOT] NULL`,
  answered from the NULLs counted, and the truth tests; `LIKE`, `ILIKE`, `SIMILAR TO` and `~`, a
  pattern's fixed prefix narrowing the read; `min`, `max` and `avg` on the question path.
- The pipeline: `DISTINCT`; `LIMIT`, `OFFSET` and `FETCH FIRST`, `WITH TIES` among them, a question
  on one table taking them, or a `CASE`, a document's arrows or a parameter, read as a pipeline; a
  parameter typed by its context, as a quoted literal is; `GROUP BY` and `ORDER BY` naming a select
  list's item by its place or its name; windows on any order, partitioned or named, their frames
  `ROWS`, `RANGE` and `GROUPS` offset from the current row, `EXCLUDE`, and 19's `RESPECT` and
  `IGNORE NULLS`, refused in 18's words on a file of 18; the functions and operators of
  PostgreSQL's types, regular expressions matching as PostgreSQL's own engine matches; the command
  `functions` lists every function PostgreSQL defines and whether the snail answers it.
- A pipeline over several relations: each step's `FROM` met as one relation, a join of tables in
  one round as a question on them is read, any other table alone; steps, derived tables, `VALUES`,
  views and set-returning functions under `LATERAL` met by `ON`, `USING` or `NATURAL`, `RIGHT` and
  `FULL JOIN` after the first among them; `*` and `t.*`; `HAVING`; `COALESCE`, `LEAST`, `GREATEST`
  and `NULLIF`; and over a join what the question path does not read, `DISTINCT`, an aggregate's
  own clauses, `LIMIT` and parameters among it, handed over. `CREATE VIEW` in the DDL and in
  `exec`, a view read as a step.
- Set operations: `UNION`, `INTERSECT` and `EXCEPT`, each with `ALL`, nested and in parentheses,
  each arm read as a step; their rows met by their values, NULLs as not distinct and arrays by their
  elements; each column typed as PostgreSQL's `select_common_type` types it, a quoted literal or a
  `NULL` read in the type found; sorted and limited over the whole, in a `WITH` and as a derived
  table.
- Subqueries: scalar, `EXISTS`, `IN`, `ANY` and `ALL`, uncorrelated and correlated, in the select
  list, `WHERE`, `HAVING` and `ORDER BY`, a row compared with one, and `LATERAL` in `FROM`; one
  reading the query around it met with each row by the `=`s that tie them; `NOT IN` and `ALL` as
  PostgreSQL answers them, and its refusals in its words.
- `WITH RECURSIVE`: a query reading itself made round by round, `UNION` stopping on repeats and
  `UNION ALL` once a round adds nothing; each column typed by the non-recursive term; recursive and
  ordinary queries side by side, made in the order they read each other; what PostgreSQL's parser
  refuses in a recursion refused in its words; the `SEARCH` and `CYCLE` clauses as PostgreSQL
  writes them; a recursion past 1,048,576 rows refused by name.
- The commands `types`, `operators` and `opclasses` list every type, operator and operator class
  PostgreSQL 16 to 19 defines, each held or refused in the snail's own words: a type by a table's
  column of it, an operator by a pipeline's step, a plain question and a WHERE over columns of its
  types, an operator class by an index of it.
- Every operator of the numbers, the strings and the documents by its own name, in a plain question,
  a `WHERE` and a `WITH` step alike: prefix `@`, `+`, `|/`, `||/` and `~`; `^`; the integers' `&`,
  `|`, `#`, `<<` and `>>`; `~~` and its kin as `LIKE` and `ILIKE`, and `^@`, a fixed prefix narrowing
  the read; `~<~`, `~<=~`, `~>=~` and `~>~` narrowing it along an index of `text_pattern_ops` or
  `bpchar_pattern_ops`; JSON's with a `text[]` column on the right. A statement's operators bind as
  PostgreSQL's grammar binds them, `@ a + b` as `@ (a + b)` and `-a ^ b` as `(-a) ^ b`: in a
  question, a write, a locking question, a view, and the DDL's `CHECK`s, `DEFAULT`s, domains,
  generated columns and functions.
- A file records `default_text_search_config`, `write --text-search-config`, `simple` unless told
  otherwise: `@@` of text, and the one-argument `to_tsvector`, `to_tsquery` and the rest, read it.
  A `SET` of it to the file's does nothing, and to another is refused by name.
- Writes: an `INSERT … SELECT` held to PostgreSQL's assignment casts, `SET CONSTRAINTS`, and the
  DDL above in `exec`; the `DEFAULT`s `now()`, `gen_random_uuid()`, `uuidv4()` and `uuidv7()`;
  READ COMMITTED, and READ UNCOMMITTED run as it, REPEATABLE READ and SERIALIZABLE, each as
  PostgreSQL has it, and READ ONLY and DEFERRABLE, named by `BEGIN`, `START TRANSACTION`, `SET
  TRANSACTION` and `SET SESSION CHARACTERISTICS AS TRANSACTION`.
- SERIALIZABLE: PostgreSQL's monitor on the snail's places. Each transaction's
  committed set composes as one serial order, one that would not is refused, SQLSTATE 40001, in
  PostgreSQL's words; a committed transaction's marks lie in records its root names; a host's own
  monitor is told instead, by `carry::Monitor` and `Snail::monitored_by`, and the file keeps none.
  `Snail::begin_on` begins a host's writer on a generation its reader holds.
- REPEATABLE READ and SERIALIZABLE write as PostgreSQL has them: a transaction reads the version of
  each block its snapshot holds with its own rows, and its commit writes the newest version with
  them, so two transactions writing different rows of one block both commit, and only the same row
  changed since the snapshot is refused. SERIALIZABLE runs across several snails opened together,
  their commits taking one order from a clock their roots share.
- One clock a transaction: `now()`, `CURRENT_TIMESTAMP`, `transaction_timestamp()` and the literals
  `'now'`, `'today'`, `'tomorrow'` and `'yesterday'` read the transaction's start wherever they are
  written, `statement_timestamp()` the statement's, `clock_timestamp()` the machine's.
- Several snails at once: `--with` on `read` and `exec`, and `read::Snails`: a round reads them at
  one moment, a question joins their tables, and a transaction that writes several commits them
  together, one root deciding; `read --round` records each snail's part as `snails`.
- `read --room <bytes>`, a round's room, and `--handed`, a round read as a host reads it; `read`'s
  `--round` Parquet says what each round wrote past its room and held at most.
- A read's plan counts in its round's room: a block read whole is priced from its entry, and its page
  map read once, as the block comes; a block read in part keeps its map's pages while the room lets it
  and reads them again when it is reached. `Price::map_pages`, `TablePrice::map_pages` and
  `Priced::map_pages` say what a round goes on to read so; `Round::directory_pages` counts them, and
  `Round::directory_pages_predicted` says them before any column page is read.
- `read::price_stopped`: the most a question reads in a room, where its round may stop for it, a side
  read again among it.
- A host's round: `read::begin_together` reads a question on the snails given in a room of its own,
  `room::Sizes` naming its bytes and, by `written_to`, a `room::RoundFile` of the host's for the rows
  past them, and hands its answer out a batch at a time (`read::Answering`). `Priced`'s tables say the
  bytes a round holds of each.
- Any number of tables. Where the root would not hold the tables' orders, their money columns'
  `lc_monetary`, the catalog and the sequences, they lie in pages the root names, and a commit writes
  again only the pages of the tables it wrote; `Root::is_cut` says which. 0.1.1 refused a file whose
  root could not hold its tables.
- Followers: `Snail::carried_by`, `carry::Commit`, `carry::apply` and `carry::copy` carry each
  commit to other copies of the file.
- A host that decides its commits: `Snail::open_carried`, `Snail::open_judged`, `carry::Judge`,
  `carry::replay`; and `exec --host`, a snail written through PostgreSQL's WAL. `carry::replay_over`
  writes a commit over a copy taken while commits ran, as a host replays a base backup before it is
  consistent.
- A replica of a named source: `Snail::mark_replica`, `Snail::replica`, `Snail::applying` and
  `Commit::replica`; the command `replica` and `exec --applier`. While the mark stands, every writer
  is refused by name but the source's applier.
- The features `collations`, ICU's collations and the C library's locales, and `zones`, named time
  zones read from compiled zone files, on by default, so that a session names its zone as in
  PostgreSQL (a build without the default features refuses such a zone by name); the command
  `recut`, an order cut under its collation's
  version written afresh. Each expression's collation derived as PostgreSQL derives it, two that
  conflict refused.
- The commands `catalog`, what the snail reads of a DDL, a statement at a time; `read --text`;
  `write --release` and `--lc-monetary`, for a Parquet file that names neither, and refused where
  they disagree with one that does; each command's own `--help`.
- Functions a caller hands in (`Snail::hand`, `Snails::hand`, `read::handed`): scalar, aggregate and
  set-returning, a row of several columns among what they return, each call typed by its
  signature before any row; an aggregate's rows in its `ORDER BY`'s order, rows that tie in the
  order its step reads them. `jsonb_populate_record`, `json_populate_record`, their `recordset`
  forms and `jsonb_populate_record_valid`; a `ROW(…)` cast to a table's row type or a composite.
- `*=` and `*<>` over whole records, each field compared by its own bytes as `record_image_eq` and
  `record_image_ne` compare them, before `ANY`, `SOME` and `ALL` over an array too; a `ROW(…)` or a
  `(…, …)` standing alone, an anonymous record. `*<`, `*<=`, `*>`, `*>=` and `record_image_ops` are
  refused by name: their order is PostgreSQL's in-memory layout of each type.
- B-tree `cidr_ops`, the order `inet_ops` gives; text's operator classes on a `pg_node_tree` and
  bytea's on `pg_ndistinct`, `pg_dependencies` and `pg_mcv_list`, by each method, through the casts
  PostgreSQL's catalog holds as bytes.
- `ORDER BY … USING` wherever it stands; `TABLESAMPLE SYSTEM` and `BERNOULLI`, drawn from the
  counts, reading only the pages of what they draw; integers written in bases 16, 8 and 2 and
  digits parted by underscores; strings a newline apart, `x ISNULL` and
  `x NOTNULL`; a type-prefixed literal's modifier; a cast to a domain of the file's.

### Fixed

- A statement's words read as PostgreSQL's scanner and grammar read them where sqlparser read
  them otherwise: `0x10` was a bit string and `0o17` a 0 labelled `o17`; `n ISNULL` and a second
  string on a new line were labels; `TOP`, `LATERAL VIEW`, `CONNECT BY`, `QUALIFY`, `FOR XML` and
  a string as a label were dropped; `SELECT … INTO` answered as a question. Each is now read as
  PostgreSQL reads it or refused in its words.
- An `UPDATE` or a `DELETE` whose condition the pipeline reads, on a table holding a `numeric`,
  was refused, *a row the statement found is not in* its order.
- A function in `FROM` returning a record of one field gave the record, not its field.
- A composite's text field under a library collation compared by its bytes.
- A row made of a domain's column compared as the domain's base type.
- GiST took `inet_ops` as inet's default on a file of release 18 or before.

## 0.1.1

- Format 8: the page maps of blocks side by side share pages. A snail of 0.1.0's format 7 is read
  and written as it lies.
- A row written past a block's last rows goes into the block's tail, and a block written whole lies
  in one file.
- Writers run as PostgreSQL's READ COMMITTED: a writer waits for a block as long as it takes, and a
  ring of writers fails one of its transactions as a deadlock.
- A Parquet column comes in by its pages only where its encoding is the one the counts would take.
- The library: `Snail::price` prices a question from its directory alone, `Snail::scan` and
  `Snail::next_block` hand its round out a block at a time, `Snail::ask_each` hands each block's
  rows to a function as they are read, and `Catalog::function_statements` gives the functions the
  DDL declares.

## 0.1.0

The first release: a database in one file, read a column at a time, declared in PostgreSQL's DDL
and asked in its SQL, on Linux.

- Each table in one order, the index it is clustered on or its primary key, and each of its other
  B-tree indexes an order of its own; every order cut into blocks, each block keeping counts of its
  rows on each place of its key, and each order's directory those counts summed.
- A question priced on every order that holds its columns, the cheapest read, its pages predicted
  exactly before any is read; a count answered from the counts alone.
- `smallint`, `integer`, `bigint`, `numeric(p, s)` up to 18 digits, `text`, `varchar(n)`, `bytea`
  and `timestamptz`, and indexes on an instant on UTC's clock and its month.
- Questions on one table or two joined on equal columns, and a pipeline for `WITH` and windows.
- Writes: `INSERT`, `UPDATE`, `DELETE` and transactions, writers locking blocks, never the file, a
  reader never waiting; dead rows pruned as a round reads them.
- Parquet out and back in by its pages, and files past 1 GiB.
- The commands `write`, `exec`, `read`, `out`, `blocks`, `census` and `hold`, and the library.
