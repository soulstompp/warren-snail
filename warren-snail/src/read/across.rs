//! Several snails opened together, each table in one of them. A round across them reads every
//! snail's root, then every root again, and takes them where none changed between, so it reads one
//! moment of them all and waits on no lock. A question names their tables by schema, each name held
//! by one of them; a join across them reads each table from the snail that holds it.
//!
//! A transaction writes into several, one root deciding. Its pages go into every snail it writes,
//! and each other snail's new root into that snail's other copy of the root, marked pending; then
//! the deciding snail's root, which names the others' new roots; then each of them, taken. A snail
//! read alone never takes a pending copy, and a writer of it alone takes no commit while one lies
//! beside its root. A round across them takes a pending copy the deciding root names as written;
//! one open to write writes it, and lets go of one the deciding root never came to name.

use super::question;
use super::statement::{self, Statement};
use super::{join, Done, Round, Snail};
use crate::catalog::Catalog;
use crate::cut::PAGE;
use crate::file::{decode_carried, encode_carried, Decision, Pending, Root, Writer, Written};
use crate::lock;
use crate::{Error, Result};
use arrow::array::RecordBatch;
use std::cell::RefCell;
use std::path::Path;

/// Where a commit across snails stops short, for the tests of a crash: with every other snail's root
/// written as a pending copy, before the deciding root; after the deciding root, before the others'
/// roots are taken; or halfway through the first other snail's root.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum StopAcross {
    BeforeDecision,
    AfterDecision,
    HalfFinal,
}

/// A snail's first file opened again only to read its locks, so that they show every writer's,
/// this writer's own as another's; and the file's device and inode.
pub(crate) struct Seen {
    file: std::fs::File,
    at: crate::file::Identity,
}

impl Seen {
    fn open(path: &Path) -> Result<Seen> {
        let file = std::fs::File::open(path)
            .map_err(|e| Error::new(format!("{}: {e}", path.display())))?;
        Ok(Seen {
            at: crate::file::identity(&file)
                .map_err(|e| Error::new(format!("{}: {e}", path.display())))?,
            file,
        })
    }
}

/// What a writer shares among the snails it writes, so that waiting for a block it finds a ring
/// through any snail's file: each of its snails' first files seen afresh, and the slot it holds in
/// each.
pub(crate) struct Group {
    files: Vec<Seen>,
    slot: u64,
}

impl Group {
    /// What the writer of one snail shares: its file, seen afresh, and its slot there.
    pub(crate) fn alone(path: &Path, slot: u64) -> Result<Group> {
        Ok(Group {
            files: vec![Seen::open(path)?],
            slot,
        })
    }

    fn seen<'a>(&'a self, reached: &'a [Seen], f: usize) -> &'a Seen {
        match f.checked_sub(self.files.len()) {
            Some(r) => &reached[r],
            None => &self.files[f],
        }
    }

    /// The file a path names: one this writer writes or the walk has reached already, by its device
    /// and inode, or one opened now; none where it cannot be opened, and the walk passes it over.
    fn reach(&self, reached: &mut Vec<Seen>, path: &[u8]) -> Option<usize> {
        use std::os::unix::ffi::OsStrExt;
        let seen = Seen::open(Path::new(std::ffi::OsStr::from_bytes(path))).ok()?;
        if let Some(f) = self
            .files
            .iter()
            .chain(reached.iter())
            .position(|s| s.at == seen.at)
        {
            return Some(f);
        }
        reached.push(seen);
        Some(self.files.len() + reached.len() - 1)
    }

    /// Whether waiting for the block of lock byte `b` in the `me`th file closes a ring: its holder
    /// waits for a block, in that file or in another it writes, whose holder waits, and so on, back
    /// to a block this writer holds. A file this writer never opened is reached where a writer of
    /// several marks it beside the file the walk stands in.
    pub(crate) fn ring(&self, me: usize, b: u64) -> Result<bool> {
        let mut reached = Vec::new();
        let mut todo = vec![(me, b)];
        let mut seen = std::collections::BTreeSet::new();
        // A byte held shared has a holder for each writer sharing it, and the walk follows each.
        while let Some((f, byte)) = todo.pop() {
            for holder in lock::holders(&self.seen(&reached, f).file, byte)? {
                if f < self.files.len() && holder == self.slot {
                    return Ok(true);
                }
                let of = lock::writer_of(&self.seen(&reached, f).file, holder)?;
                let who = match of {
                    Some(id) => (Some(id), (0, 0), 0),
                    None => (None, self.seen(&reached, f).at, holder),
                };
                if !seen.insert(who) {
                    continue;
                }
                // A writer of one snail waits only in its file; a writer of several, the same slot
                // in each of their files, waits in this one or in one it marks beside it here.
                let mut next = lock::awaited(&self.seen(&reached, f).file, holder)?.map(|a| (f, a));
                if let (None, Some(id)) = (next, of) {
                    for path in lock::beside(&self.seen(&reached, f).file, holder)? {
                        let Some(g) = self.reach(&mut reached, &path) else {
                            continue;
                        };
                        let file = &self.seen(&reached, g).file;
                        if lock::writer_of(file, holder)? == Some(id) {
                            if let Some(a) = lock::awaited(file, holder)? {
                                next = Some((g, a));
                                break;
                            }
                        }
                    }
                }
                todo.extend(next);
            }
        }
        Ok(false)
    }
}

/// Several snails opened together for rounds across them.
pub struct Snails {
    snails: Vec<Snail>,
    /// Their files, as opened.
    paths: Vec<std::path::PathBuf>,
    /// Every snail's catalog as one, each table as its snail holds it: what a question across them
    /// is read against.
    catalog: Catalog,
    /// For each table of `catalog`, its snail and its place among that snail's tables.
    at: Vec<(usize, usize)>,
    /// For each snail, the range of OIDs the session shows its objects in, given as they were
    /// opened, so that no number moves while they are held.
    ranges: Vec<u32>,
    /// A transaction begun across them, and whether one of its statements failed.
    begun: bool,
    aborted: bool,
    /// The snails the transaction under way has written, in the order its statements first wrote
    /// them: the first decides.
    written: Vec<usize>,
    /// The savepoints of the transaction under way, oldest first, each with the snails it had
    /// written then.
    savepoints: Vec<(String, Vec<usize>, Vec<u64>)>,
    /// Their session's prepared statements and cursors, which read across them.
    session: super::session::Session,
    stop: Option<StopAcross>,
    /// Run once, after the first snail's root is read in the next round's first pass: for the tests
    /// of a commit landing between the passes.
    between: Option<Box<dyn FnMut()>>,
    writing: bool,
    /// The functions their caller has handed them, which their questions call.
    functions: std::rc::Rc<Vec<std::rc::Rc<super::handed::Function>>>,
    /// The session's TEMP schema, where its first CREATE TEMP made one: its snail the last of
    /// `snails`.
    temp: Option<super::temp::Temp>,
}

impl Snails {
    /// An answer's rows as `answer_text` writes them, under the session's TimeZone as it stands,
    /// which stands alike on every snail, and an OID of the snails' own objects in a reg* type by
    /// its name, as the session numbers them.
    pub fn text_of(&self, batch: &RecordBatch) -> Result<Vec<Vec<Option<String>>>> {
        let _zoned = self.snails[0].in_zone();
        let _named = crate::oids::named(self.catalog.oids.clone());
        super::answer_text(batch)
    }

    /// Opens several snails together to read. Built `standalone`, each holds `HELD_BYTES` of the
    /// pages its rounds read.
    pub fn open(paths: &[&Path]) -> Result<Snails> {
        let snails = paths
            .iter()
            .map(|p| Snail::open(p))
            .collect::<Result<_>>()?;
        Snails::of(snails, paths, false)
    }

    /// Opens several snails together to read, each holding up to `bytes` of the pages its rounds
    /// read, between rounds.
    #[cfg(feature = "standalone")]
    pub fn open_holding(paths: &[&Path], bytes: usize) -> Result<Snails> {
        let snails = paths
            .iter()
            .map(|p| Snail::open_holding(p, bytes))
            .collect::<Result<_>>()?;
        Snails::of(snails, paths, false)
    }

    /// Opens several snails together to write, as one writer of all of them, which holds the same
    /// slot in each of their files. A root one of them holds written for a transaction across them
    /// is written now, or let go where the root that would have decided it never came to. Built
    /// `standalone`, each holds `HELD_BYTES` of the pages its rounds read.
    pub fn open_writing(paths: &[&Path]) -> Result<Snails> {
        #[cfg(feature = "standalone")]
        return Snails::opened_writing(paths, super::HELD_BYTES);
        #[cfg(not(feature = "standalone"))]
        {
            let _ = paths;
            Err(Error::new(
                "a snail built without `standalone` writes nothing: inside PostgreSQL its commit \
                 would have to be PostgreSQL's",
            ))
        }
    }

    /// Opens several snails together to write, as `open_writing` does, holding up to `bytes` of the
    /// pages their rounds read between rounds, divided equally among them.
    #[cfg(feature = "standalone")]
    pub fn open_writing_holding(paths: &[&Path], bytes: usize) -> Result<Snails> {
        Snails::opened_writing(paths, bytes / paths.len().max(1))
    }

    /// Several snails opened to write as one writer of all of them, each holding up to `each` bytes
    /// of the pages its rounds read.
    #[cfg(feature = "standalone")]
    fn opened_writing(paths: &[&Path], each: usize) -> Result<Snails> {
        {
            let mut snails = Vec::with_capacity(paths.len());
            for p in paths {
                let (writer, _) = Writer::open(p)?;
                let mut snail = Snail::open_holding(p, each)?;
                snail.writer = Some(writer);
                snails.push(snail);
            }
            let files: Vec<&std::fs::File> = snails
                .iter()
                .map(|s| s.writer.as_ref().unwrap().file())
                .collect();
            let id = lock::writer_id();
            let slot = lock::take_slot_across(&files, id)?;
            // In each file, the path of every other, for a writer that never opened them.
            let named: Vec<Vec<u8>> = paths
                .iter()
                .map(|p| {
                    use std::os::unix::ffi::OsStringExt;
                    std::fs::canonicalize(p)
                        .map(|c| c.into_os_string().into_vec())
                        .map_err(|e| Error::new(format!("{}: {e}", p.display())))
                })
                .collect::<Result<_>>()?;
            for (i, f) in files.iter().enumerate() {
                let others: Vec<&[u8]> = (0..named.len())
                    .filter(|&j| j != i)
                    .map(|j| named[j].as_slice())
                    .collect();
                lock::mark_beside(f, slot, &others)?;
            }
            let group = std::rc::Rc::new(Group {
                files: paths.iter().map(|p| Seen::open(p)).collect::<Result<_>>()?,
                slot,
            });
            for (i, s) in snails.iter_mut().enumerate() {
                s.slot = slot;
                s.group = Some((group.clone(), i));
            }
            let mut out = Snails::of(snails, paths, true)?;
            out.resolve()?;
            Ok(out)
        }
    }

    fn of(snails: Vec<Snail>, paths: &[&Path], writing: bool) -> Result<Snails> {
        let (catalog, at, ranges) = {
            let refs: Vec<&Snail> = snails.iter().collect();
            let ranges = Snails::ranges(&refs);
            let (catalog, at) =
                Snails::merged(&refs, &|i| paths[i].display().to_string(), &ranges)?;
            (catalog, at, ranges)
        };
        // A round across them holds its rows and the pages it keeps in one room.
        for s in &snails[1..] {
            s.reader.hold_rounds_in(snails[0].reader.room());
        }
        let mut snails = snails;
        marked_beside(&mut snails);
        Ok(Snails {
            snails,
            paths: paths.iter().map(|p| p.to_path_buf()).collect(),
            catalog,
            at,
            ranges,
            begun: false,
            aborted: false,
            written: Vec::new(),
            savepoints: Vec::new(),
            session: Default::default(),
            stop: None,
            between: None,
            writing,
            functions: Default::default(),
            temp: None,
        })
    }

    /// For each snail, the range of OIDs a session opened on them shows its objects in: the snails
    /// taken in the order of their schemas' names, each the next range.
    pub(super) fn ranges(snails: &[&Snail]) -> Vec<u32> {
        let schemas: Vec<String> = snails.iter().map(|s| s.catalog.schema()).collect();
        let mut by: Vec<usize> = (0..snails.len()).collect();
        by.sort_by(|&a, &b| schemas[a].cmp(&schemas[b]).then(a.cmp(&b)));
        let mut ranges = vec![0; snails.len()];
        for (r, i) in by.into_iter().enumerate() {
            ranges[i] = r as u32;
        }
        ranges
    }

    /// Every snail's catalog as one, each table as its snail holds it, and for each table its snail
    /// and its place among that snail's tables: refused where the snails come from two releases, or
    /// two of them hold one name, as one database holding every snail's tables would refuse it.
    /// Its objects' OIDs are those the session shows, each snail's in the range `ranges` gives it.
    /// `shown` names a snail in a refusal.
    pub(super) fn merged(
        snails: &[&Snail],
        shown: &dyn Fn(usize) -> String,
        ranges: &[u32],
    ) -> Result<(Catalog, Vec<(usize, usize)>)> {
        if snails.is_empty() {
            return Err(Error::new("no snail to open"));
        }
        // Each snail's own OIDs lie within the range the session shows them in.
        if snails.len() > 1 {
            if let Some(i) = (0..snails.len())
                .find(|&i| snails[i].catalog.oids.next() > crate::oids::FIRST + crate::oids::RANGE)
            {
                return Err(Error::new(format!(
                    "{} has handed out {} OIDs, past the {} a snail opened beside others shows its \
                     objects in",
                    shown(i),
                    snails[i].catalog.oids.next() - crate::oids::FIRST,
                    crate::oids::RANGE
                )));
            }
        }
        // One database holds every snail's tables, so one release's OIDs, and each name once.
        if let Some(i) = (1..snails.len()).find(|&i| snails[i].release() != snails[0].release()) {
            return Err(Error::new(format!(
                "snails opened together come from one PostgreSQL release: {}'s OIDs are {}'s, \
                 and {}'s {}'s",
                shown(0),
                snails[0].release(),
                shown(i),
                snails[i].release()
            )));
        }
        // A snail is one schema, and one database holds each schema once.
        let schemas: Vec<String> = snails.iter().map(|s| s.catalog.schema()).collect();
        for i in 1..schemas.len() {
            if let Some(j) = (0..i).find(|&j| schemas[j] == schemas[i]) {
                return Err(Error::new(format!(
                    "schema \"{}\" is {} and {}: a snail is one schema, and snails opened \
                     together are each another",
                    schemas[i],
                    shown(j),
                    shown(i)
                )));
            }
        }
        let mut relations: std::collections::BTreeMap<String, usize> = Default::default();
        let mut objects: std::collections::BTreeMap<String, (usize, String)> = Default::default();
        for (i, s) in snails.iter().enumerate() {
            let c = &s.catalog;
            let mut names: Vec<String> = c.sequences.iter().map(|q| q.name.clone()).collect();
            names.extend(c.views.iter().map(|v| v.name.clone()));
            for t in &c.tables {
                names.push(t.name.clone());
                let schema = t.name.rsplit_once('.').map_or("", |(s, _)| s);
                // The order a table is given where its DDL names none names no relation.
                for o in t.orders.iter().filter(|o| !o.given()) {
                    names.push(match schema {
                        "" => o.name.clone(),
                        s => format!("{s}.{}", o.name),
                    });
                }
            }
            names.sort();
            names.dedup();
            for n in names {
                if let Some(&j) = relations.get(&n) {
                    return Err(Error::new(format!(
                        "relation \"{n}\" is held by {} and by {}: snails opened together hold \
                         each name once",
                        shown(j),
                        shown(i)
                    )));
                }
                relations.insert(n, i);
            }
            // A type, a domain, a function or a collation two snails declare alike is one object.
            let declared = c
                .types
                .iter()
                .map(|t| (format!("type {}", t.name), format!("{t:?}")))
                .chain(
                    c.domains
                        .iter()
                        .map(|d| (format!("type {}", d.name), format!("{d:?}"))),
                )
                .chain(c.functions.iter().map(|f| {
                    (
                        format!("function {}({:?})", f.name, f.args),
                        format!("{f:?}"),
                    )
                }))
                .chain(
                    c.collations
                        .iter()
                        .map(|k| (format!("collation {}", k.name), format!("{k:?}"))),
                );
            for (name, def) in declared {
                match objects.get(&name) {
                    Some((j, d)) if *d != def => {
                        return Err(Error::new(format!(
                            "{name} is declared otherwise by {} and by {}: snails opened \
                             together hold each name once",
                            shown(*j),
                            shown(i)
                        )))
                    }
                    Some(_) => {}
                    None => {
                        objects.insert(name, (i, def));
                    }
                }
            }
        }
        let mut catalog = snails[0].catalog.clone();
        catalog.beside = schemas[1..].to_vec();
        let mut at: Vec<(usize, usize)> = (0..catalog.tables.len()).map(|t| (0, t)).collect();
        for (i, s) in snails.iter().enumerate().skip(1) {
            let c = &s.catalog;
            catalog.ddl = format!("{}\n{}", catalog.ddl, c.ddl);
            for (t, table) in c.tables.iter().enumerate() {
                catalog.tables.push(table.clone());
                at.push((i, t));
            }
            catalog.sequences.extend(c.sequences.iter().cloned());
            catalog.views.extend(c.views.iter().cloned());
            let h = &mut catalog.hierarchy;
            h.partitioned.extend(c.hierarchy.partitioned.iter().cloned());
            h.inherits.extend(c.hierarchy.inherits.iter().cloned());
            h.local.extend(c.hierarchy.local.iter().cloned());
            h.no_inherit.extend(c.hierarchy.no_inherit.iter().cloned());
            for t in &c.types {
                if !catalog.types.iter().any(|x| x.name == t.name) {
                    catalog.types.push(t.clone());
                }
            }
            for d in &c.domains {
                if !catalog.domains.iter().any(|x| x.name == d.name) {
                    catalog.domains.push(d.clone());
                }
            }
            for f in &c.functions {
                if !catalog
                    .functions
                    .iter()
                    .any(|x| x.name == f.name && x.args == f.args)
                {
                    catalog.functions.push(f.clone());
                }
            }
            for k in &c.collations {
                if !catalog.collations.iter().any(|x| x.name == k.name) {
                    catalog.collations.push(k.clone());
                }
            }
            for k in &c.ts_configs {
                if !catalog.ts_configs.iter().any(|x| x.name == k.name) {
                    catalog.ts_configs.push(k.clone());
                }
            }
        }
        if snails.len() > 1 {
            let each: Vec<(&crate::oids::Oids, u32)> = snails
                .iter()
                .zip(ranges)
                .map(|(s, &r)| (&*s.catalog.oids, r))
                .collect();
            catalog.oids = std::sync::Arc::new(crate::oids::Oids::session(&each));
            // Each snail's wrappers, servers and user mappings are its own, one name held by
            // several shown once for each.
            catalog.wrappers.clear();
            catalog.servers.clear();
            catalog.mappings.clear();
            catalog.publications.clear();
            for (s, &r) in snails.iter().zip(ranges) {
                own_beside(&mut catalog, &s.catalog, r);
            }
            catalog.unlogged = snails.iter().flat_map(|s| s.catalog.unlogged.clone()).collect();
        }
        made_beside(&mut catalog);
        crossings_joined(&mut catalog);
        Ok((catalog, at))
    }

    /// Every snail's functions and types gathered into one catalog, as one database's would hold
    /// them, for a call of a name they share to be chosen against: each object keeps the first
    /// snail's OID, and those of the others take OIDs of their own past it.
    fn gathered(&self) -> Catalog {
        use crate::oids::{full, parts, Object as O};
        let mut c = Catalog {
            release: self.snails[0].catalog.release,
            ..self.catalog.clone()
        };
        let mut made = Vec::new();
        let schema = |name: &str, made: &mut Vec<O>| {
            let s = parts(&full(name)).0.to_string();
            if s != "public" {
                made.push(O::Namespace(s));
            }
        };
        for name in c.types.iter().map(|t| &t.name).chain(c.domains.iter().map(|d| &d.name)) {
            schema(name, &mut made);
            made.push(O::Type(full(name)));
            made.push(O::Array(full(name)));
        }
        for f in &c.functions {
            schema(&f.name, &mut made);
            let args = f.arg_types_named();
            made.push(O::Proc(full(&f.name), args.join(",")));
        }
        let mut oids = (*c.oids).clone();
        oids.give(&made);
        c.oids = std::sync::Arc::new(oids);
        c
    }

    /// The snails, in the order they were opened.
    pub fn snails(&self) -> &[Snail] {
        &self.snails
    }

    /// Every snail's catalog as one.
    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    /// The generation of the root each snail reads.
    pub fn generations(&self) -> Vec<u64> {
        self.snails.iter().map(Snail::generation).collect()
    }

    /// The pages read from every snail's files.
    pub fn pages_read(&self) -> u64 {
        self.snails.iter().map(Snail::pages_read).sum()
    }

    /// The pages found held, rather than read from the files.
    pub fn pages_held(&self) -> u64 {
        self.snails.iter().map(Snail::pages_held).sum()
    }

    /// The pages the opens read: each snail's root's two copies and its catalog.
    pub fn pages_at_open(&self) -> u64 {
        self.snails.iter().map(|s| s.pages_at_open).sum()
    }

    #[doc(hidden)]
    pub fn stop_at(&mut self, stop: Option<StopAcross>) {
        self.stop = stop;
    }

    #[doc(hidden)]
    pub fn between_roots(&mut self, f: Option<Box<dyn FnMut()>>) {
        self.between = f;
    }

    /// The snail that holds the table named so, where one does.
    fn holder(&self, table: &str) -> Option<usize> {
        self.catalog
            .table_place(table)
            .map(|t| self.at[t].0)
    }

    /// The table a snail is named by in a transaction across snails: the first it holds.
    fn name_of(&self, i: usize) -> Result<String> {
        self.snails[i]
            .catalog
            .tables
            .first()
            .map(|t| t.name.clone())
            .ok_or_else(|| Error::new(format!("{} holds no table", self.paths[i].display())))
    }

    /// The root a decision of snail `decider`'s root, as `decided` holds it, carries for snail
    /// `holder`, whose root stands at `at`: the one it wrote for the generation after, its checksum
    /// held. None where no decision names one.
    fn carried(
        &self,
        decider: usize,
        decided: &Root,
        holder: usize,
        at: u64,
    ) -> Result<Option<Root>> {
        let snails: Vec<&Snail> = self.snails.iter().collect();
        carried_root(
            &snails,
            &|t| self.holder(t),
            &|i| self.paths[i].display().to_string(),
            (decider, decided),
            holder,
            at,
        )
    }

    /// The root a transaction across snails decided for snail `i`, standing at `at`, that is not
    /// yet taken there: carried by another snail's root, as `roots` holds each.
    fn owed(&self, roots: &[&Root], i: usize, at: u64) -> Result<Option<Root>> {
        for (d, root) in roots.iter().enumerate() {
            if d != i {
                if let Some(r) = self.carried(d, root, i, at)? {
                    return Ok(Some(r));
                }
            }
        }
        Ok(None)
    }

    /// Whether every root a decision named has been written, as each snail's newest root says.
    fn landed(&self, d: &Decision) -> Result<bool> {
        for w in &d.roots {
            let Some(i) = self.holder(&w.holds) else {
                return Ok(false);
            };
            let root = &self.snails[i].reader.peek_root()?;
            let written = root.turn > w.turn
                || (root.turn == w.turn && root.crc()? == w.crc);
            if !written {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The round's moment: every snail's root read, then every root again, until none changed
    /// between, so that each snail stood at the root it took when the first pass ended. Then each
    /// root a decision among them carries, and its snail has not yet taken, is read as written.
    /// The root pages each snail read.
    fn moment(&mut self) -> Result<Vec<u64>> {
        let n = self.snails.len();
        // A transaction of one snapshot took its moment with its first statement.
        if self.snails.iter().all(|s| s.held) {
            for s in &mut self.snails {
                s.rounds += 1;
            }
            return Ok(vec![0; n]);
        }
        let before: Vec<u64> = self.snails.iter().map(Snail::pages_read).collect();
        loop {
            for i in 0..n {
                let s = &mut self.snails[i];
                if s.aborted {
                    return Err(Error::new(super::change::ABORTED));
                }
                if s.begun.is_some() {
                    s.renew_in_transaction()?;
                } else {
                    s.renew()?;
                }
                s.rounds += 1;
                if i == 0 {
                    if let Some(mut f) = self.between.take() {
                        f();
                    }
                }
            }
            if n == 1 {
                break;
            }
            let mut again = false;
            for s in &self.snails {
                again |= s.reader.peek_root()?.turn != s.root.turn;
            }
            if !again {
                break;
            }
        }
        if n > 1 {
            let roots: Vec<Root> = self.snails.iter().map(|s| s.root.clone()).collect();
            let refs: Vec<&Root> = roots.iter().collect();
            for (i, root) in roots.iter().enumerate() {
                if let Some(owed) = self.owed(&refs, i, root.turn)? {
                    self.snails[i].adopt(owed)?;
                }
            }
        }
        Ok(self
            .snails
            .iter()
            .zip(before)
            .map(|(s, b)| s.pages_read() - b)
            .collect())
    }

    /// At the root's turn of every snail, writes each root a decision among them carries that its
    /// snail has not yet taken, and lets go of each pending copy whose deciding root, among these,
    /// never came to carry it. A pending copy decided by a snail not opened with these stays, and
    /// its snail takes no commit.
    fn resolve(&mut self) -> Result<()> {
        let mut newest = Vec::with_capacity(self.snails.len());
        let mut any = false;
        for s in &self.snails {
            newest.push(s.reader.peek_root()?);
            any |= s.reader.pending_copy().is_some();
        }
        for (i, r) in newest.iter().enumerate() {
            any |= newest.iter().enumerate().any(|(d, x)| {
                d != i
                    && x.decided.iter().any(|dec| {
                        dec.roots.iter().any(|w| {
                            w.turn == r.turn + 1 && self.holder(&w.holds) == Some(i)
                        })
                    })
            });
        }
        if !any {
            return Ok(());
        }
        let turns = self.turn_order(&(0..self.snails.len()).collect::<Vec<_>>())?;
        let mut taken = Vec::new();
        let mut done = Ok(());
        for &i in &turns {
            match lock::take_root_turn(self.snails[i].writer.as_ref().unwrap().file()) {
                Ok(()) => taken.push(i),
                Err(e) => {
                    done = Err(e);
                    break;
                }
            }
        }
        if done.is_ok() {
            done = self.resolve_at_turns();
        }
        for &i in taken.iter().rev() {
            lock::give_root_turn(self.snails[i].writer.as_ref().unwrap().file())?;
        }
        done
    }

    fn resolve_at_turns(&mut self) -> Result<()> {
        let mut newest = Vec::with_capacity(self.snails.len());
        let mut copies = Vec::with_capacity(self.snails.len());
        for s in &self.snails {
            newest.push(s.reader.peek_root()?);
            copies.push(s.reader.pending_copy());
        }
        let refs: Vec<&Root> = newest.iter().collect();
        let mut owed = Vec::with_capacity(self.snails.len());
        for (i, r) in newest.iter().enumerate() {
            owed.push(self.owed(&refs, i, r.turn)?);
        }
        for (i, (owed, copy)) in owed.into_iter().zip(copies).enumerate() {
            // A pending copy whose deciding root is among these, and carries no root for it.
            let void = copy.filter(|c| {
                c.pending
                    .as_ref()
                    .is_some_and(|p| self.holder(&p.decider).is_some())
            });
            let s = &mut self.snails[i];
            let parent = s.reader.root_copy();
            let w = s.writer.as_mut().expect("a snail open to write");
            // A root owed goes over its parent, never over its pending copy.
            match (owed, void) {
                (Some(root), _) => w.write_copy(parent, &root.encode()?)?,
                (None, Some(_)) => w.write_copy(1 - parent, &[0u8; PAGE])?,
                (None, None) => {}
            }
        }
        Ok(())
    }

    /// The order snails' root turns are taken in, the same for every writer: by their first
    /// files' places on the machine.
    fn turn_order(&self, of: &[usize]) -> Result<Vec<usize>> {
        let mut keyed = Vec::with_capacity(of.len());
        for &i in of {
            let file = self.snails[i]
                .writer
                .as_ref()
                .expect("a snail open to write")
                .file();
            keyed.push((crate::file::identity(file)?, i));
        }
        keyed.sort();
        Ok(keyed.into_iter().map(|(_, i)| i).collect())
    }

    /// Gives each round across them from now on the room `sizes` names, as `Snail::size_rounds`
    /// gives one snail's.
    pub fn size_rounds(&mut self, sizes: crate::room::Sizes) {
        self.snails[0].reader.room().set_sizes(sizes);
    }

    /// Answers a question on the snails' tables: one round across them.
    pub fn ask(&mut self, sql: &str) -> Result<(RecordBatch, Round)> {
        self.ask_given(sql, &[])
    }

    /// Hands the snails a function of their caller's, which their questions and statements then
    /// call by its name as any function, as `Snail::hand` hands it to one.
    pub fn hand(&mut self, f: super::handed::Function) -> Result<()> {
        super::handed::hand(&mut self.functions, &self.catalog, f)?;
        for s in &mut self.snails {
            s.functions = self.functions.clone();
        }
        Ok(())
    }

    /// Answers a question with its parameters, `$1` and on, each given as text or as NULL
    /// (`Param`): one round across them. A question on one snail's tables is read as that snail
    /// reads it; one on several snails' tables is read as a join, each table from its own snail.
    pub fn ask_with<P: super::Param>(&mut self, sql: &str, params: &[P]) -> Result<(RecordBatch, Round)> {
        self.ask_given(sql, &super::given(params))
    }

    /// A question answered as `ask_with` answers it, its parameters as the round reads them, the
    /// session's settings alike on every snail after it.
    fn ask_given(&mut self, sql: &str, params: &[Option<String>]) -> Result<(RecordBatch, Round)> {
        if self.temp.is_none() {
            let makes = {
                let _zoned = self.snails[0].in_zone();
                super::temp::makes(sql)
            };
            if makes {
                self.temp_made()?;
            }
        }
        let _temp = self.temp_held();
        let before = self.snails[0].session.settings.clone();
        let asked = self.ask_settled(sql, params);
        self.settings_alike(&before);
        asked
    }

    /// The session's settings alike on every snail: where a statement changed them on one, as a
    /// SET, a RESET or a `set_config` its snail ran, the others take them too.
    fn settings_alike(&mut self, before: &super::session::Settings) {
        let Some(i) = (0..self.snails.len()).find(|&i| self.snails[i].session.settings != *before)
        else {
            return;
        };
        let now = self.snails[i].session.settings.clone();
        for s in &mut self.snails {
            s.session.settings = now.clone();
        }
    }

    fn ask_settled(&mut self, sql: &str, params: &[Option<String>]) -> Result<(RecordBatch, Round)> {
        let mut through: Option<String> = None;
        let zoned = self.snails[0].in_zone();
        for s in &self.snails {
            if let Some(t) = crate::hierarchy::through(&s.catalog, through.as_deref().unwrap_or(sql))? {
                through = Some(t);
            }
        }
        drop(zoned);
        let sql = through.as_deref().unwrap_or(sql);
        let sql = &*super::spelled::scanned(sql, self.snails[0].catalog.release)?;
        question::unlocked_words(sql)?;
        super::relations::unread_clauses(sql)?;
        super::relations::ctid_refused(sql)?;
        if self.writing {
            self.resolve()?;
        }
        if self.aborted {
            return Err(Error::new(super::change::ABORTED));
        }
        // A question alone, at a session's SERIALIZABLE, is a transaction that ends with it.
        if self.writing && !self.begun && self.snails[0].levels.serializable(false) {
            self.execute_across("BEGIN")?;
            let asked = self.asked(sql, params);
            let end = if asked.is_ok() { "COMMIT" } else { "ROLLBACK" };
            let ended = self.execute_across(end);
            let answer = asked?;
            ended?;
            return Ok(answer);
        }
        let asked = self.asked(sql, params);
        // At SERIALIZABLE a round that fails fails its transaction.
        if asked.is_err()
            && !super::own::writing::owing()
            && self.begun
            && self.snails[0].levels.serializable(true)
        {
            self.aborted = true;
            for s in &mut self.snails {
                s.aborted = true;
            }
        }
        asked
    }

    /// A transaction of one snapshot's first statement: its one moment on every snail, held for its
    /// life; at SERIALIZABLE, its marks taken on each.
    fn one_snapshot(&mut self) -> Result<()> {
        if !self.begun {
            return Ok(());
        }
        if self.snails[0].levels.serializable(true) {
            if self.snails[0].serial.borrow().is_none() {
                let mut all: Vec<&mut Snail> = self.snails.iter_mut().collect();
                super::serial::snapshot_taken(&mut all, true)?;
                for s in &mut self.snails {
                    s.held = true;
                    s.rounds += 1;
                    s.levels.read();
                }
            }
        } else if self.snails[0].levels.repeatable(true) && !self.snails[0].held {
            self.moment()?;
            for s in &mut self.snails {
                s.held = true;
                s.levels.read();
            }
        }
        Ok(())
    }

    fn asked(&mut self, sql: &str, params: &[Option<String>]) -> Result<(RecordBatch, Round)> {
        // An OID is shown as the session numbers it: each snail's objects in the range given it.
        let _named = crate::oids::named(self.catalog.oids.clone());
        let _shown = super::registered::showing(&self.catalog, sql);
        let _deparsing = crate::deparse::holding(&self.catalog, sql);
        let _configs = crate::tsearch::holding(&self.catalog.ts_configs);
        let shows_oids = self.snails.len() > 1 && self.shows_oids(sql);
        // Its clock is the transaction's across the snails, begun at BEGIN or with the round alone.
        let at = super::change::wall_micros();
        let _clocked = crate::scalars::clocked(
            if self.begun {
                self.snails[0].clock.0
            } else {
                at
            },
            at,
        );
        // The session's settings stand alike on every snail; its zone is the first's.
        let _zoned = self.snails[0].in_zone();
        let _handed = super::handed::holding(&self.functions);
        let _own = super::own::holding(&self.gathered());
        let _prepared = super::prepared::viewing(&self.session.prepared);
        let room = self.snails[0].reader.room();
        let entered = crate::room::entered(&room);
        if entered.outermost() {
            for s in &self.snails {
                room.hold_anyway(s.own_bytes());
            }
        }
        let mut read = self.snails_named(sql)?;
        let reads_none = read.is_empty();
        if reads_none {
            read.push(0);
        }
        self.one_snapshot()?;
        let at_start = self.moment()?;
        for s in &self.snails {
            s.wasted.borrow_mut().clear();
        }
        // A read in a transaction takes its first snapshot on each snail it reads.
        if self.begun {
            for &i in &read {
                self.snails[i].levels.read();
            }
        }
        // A question that may show an OID is read over the session's catalog, which numbers every
        // snail's objects: one reading no snail's table on the first snail, the session's catalog
        // in its place; any other by the pipeline over the snails' relations. A question showing
        // none is read on the one snail it reads, as that snail alone reads it.
        let (batch, mut round) = match read.as_slice() {
            [i] if !shows_oids || reads_none => {
                let i = *i;
                // One reading no snail's table that may show an OID reads the session's catalog in
                // the first's place; what its set_config sets stands for the session once answered.
                let own = shows_oids
                    .then(|| std::mem::replace(&mut self.snails[i].catalog, self.catalog.clone()));
                let _beside = self.beside_of(i);
                let viewing = super::settings::viewing(self.snails[i].settings_view());
                let answered = self.lent(i, |s| s.answer_with(sql, None, params));
                if let Some(own) = own {
                    self.snails[i].catalog = own;
                }
                self.snails[i].met_kept(viewing.met());
                let answered = answered?;
                self.settings_taken(viewing.changed(), i)?;
                answered
            }
            _ => {
                // The session's settings handed to it as one snail's round hands them.
                let viewing = super::settings::viewing(self.snails[0].settings_view());
                let answered = self.read_across(sql, params, shows_oids);
                self.snails[0].met_kept(viewing.met());
                let answered = answered?;
                self.settings_taken(viewing.changed(), 0)?;
                answered
            }
        };
        if self.snails.len() > 1 && round.snails.is_empty() {
            let mut parts = vec![Round::default(); self.snails.len()];
            if let [i] = read.as_slice() {
                parts[*i] = round.clone();
            }
            round.snails = parts;
        }
        round.pages_at_start = at_start.iter().sum();
        if self.snails.len() > 1 {
            for (part, p) in round.snails.iter_mut().zip(&at_start) {
                part.pages_at_start = *p;
            }
        }
        // The TEMP snail's pages are a kind of their own.
        if let Some(part) = self.temp_at().and_then(|t| round.snails.get(t)).cloned() {
            round.local_of(&part);
        }
        // A prune is its snail's own, and changes no answer: in a transaction, as the round ends;
        // outside one, in the snail's next commit that writes.
        for i in 0..self.snails.len() {
            let wasted = self.snails[i].wasted.take();
            if wasted.is_empty() || self.snails[i].reader.pending_copy().is_some() {
                continue;
            }
            let (pruned, written) = self.snails[i].round_wasted(wasted)?;
            match Some(i) == self.temp_at() {
                true => round.local_pages_written += written,
                false => {
                    round.blocks_pruned += pruned;
                    round.pages_written += written;
                }
            }
            if let Some(part) = round.snails.get_mut(i) {
                part.blocks_pruned = pruned;
                part.pages_written = written;
            }
        }
        round.local_pages_written += self.temp_made_pages();
        round.bytes_held = room.most();
        (round.spill_pages_written, round.spill_pages_read) = room.spill_pages();
        Ok((batch, round))
    }

    /// A question reading several snails: by the question path where it reads it, otherwise by a
    /// pipeline over the snails' relations.
    fn read_across(
        &self,
        sql: &str,
        params: &[Option<String>],
        shows_oids: bool,
    ) -> Result<(RecordBatch, Round)> {
        let refs: Vec<&Snail> = self.snails.iter().collect();
        // Its calls of bodies that read relations met as 18.6's planner meets them, over every
        // snail's relations, the session's TEMP ones among them.
        let reading = super::image::parse_sql(sql)
            .is_ok_and(|p| super::own::reads_relations(&self.catalog, &p));
        if reading && params.is_empty() {
            let across = super::relations::Across {
                snails: refs.clone(),
                at: &self.at,
                catalog: &self.catalog,
                ranges: &self.ranges,
            };
            super::folded::folded(&self.catalog, sql, Some(&across))?;
        }
        let parsed = question::parse(&self.catalog, sql);
        let first = match &parsed {
            Ok(q) if params.is_empty() && !shows_oids => {
                let at: Vec<(usize, usize)> =
                    q.sides.iter().map(|s| self.at[s.table]).collect();
                Some(join::ask_join_across(&refs, &at, q))
            }
            _ => None,
        };
        Ok(match first {
            Some(Err(e)) if !join::past_the_room(&e) => return Err(e),
            Some(Ok(done)) => done,
            // What the question path does not read, and a join past the round's room, a
            // pipeline over the snails' relations reads.
            _ => {
                let read = parsed;
                let sql = &*super::spelled::spelled(sql)?;
                let parsed = super::image::parse_sql(sql)?;
                let [sqlparser::ast::Statement::Query(q)] = parsed.as_slice() else {
                    return Err(read
                        .err()
                        .unwrap_or_else(|| Error::new("a question is one SELECT")));
                };
                let q =
                    super::pipeline::windows::written(&super::spelled::between_written(q))?;
                let q = super::computed(&self.catalog, &q)?.unwrap_or(q);
                let across = super::relations::Across {
                    snails: refs,
                    at: &self.at,
                    catalog: &self.catalog,
                    ranges: &self.ranges,
                };
                super::relations::answer(&across, &q, params)?
            }
        })
    }

    /// What set_config set in a question, taken for the session: on the writers lent to it where it
    /// is the reading beside them, the others taking it alike; otherwise on the snail `i` it ran on.
    fn settings_taken(
        &mut self,
        changed: Vec<(String, super::settings::Taken, bool)>,
        i: usize,
    ) -> Result<()> {
        if let Some(w) = lent_across().filter(|_| super::own::writing::reading()) {
            let mut w = w.borrow_mut();
            for (name, taken, local) in changed {
                w.setting_taken(&name, taken, local)?;
            }
            return Ok(());
        }
        for (name, taken, local) in changed {
            self.snails[i].take_setting(&name, taken, local)?;
        }
        Ok(())
    }

    /// A setting taken across them: a transaction's mode by its statement, any other on the first,
    /// the others alike.
    fn setting_taken(
        &mut self,
        name: &str,
        taken: super::settings::Taken,
        local: bool,
    ) -> Result<()> {
        if let super::settings::Taken::Mode(text) = taken {
            return self.execute(&text).map(|_| ());
        }
        let before = self.snails[0].session.settings.clone();
        self.snails[0].take_setting(name, taken, local)?;
        self.settings_alike(&before);
        Ok(())
    }

    /// The snails whose tables a question names, in the order they were opened.
    fn snails_named(&self, sql: &str) -> Result<Vec<usize>> {
        Ok(self.snails_read(sql)?.0)
    }

    /// The snails whose relations, sequences and types a question names, in the order they were
    /// opened, and whether it reads a table or a view of theirs as a relation.
    fn snails_read(&self, sql: &str) -> Result<(Vec<usize>, bool)> {
        let sql = &*super::spelled::spelled(sql)?;
        let parsed = super::image::parse_sql(sql)?;
        let mut names = Vec::new();
        // The names it reads as relations, before the types and the literals.
        let mut relations = 0;
        if let [sqlparser::ast::Statement::Query(q)] = parsed.as_slice() {
            // A view's tables may lie in any of them, and so may those a function's body reads,
            // and what a body standing in on its own snail names.
            if super::relations::names_a_view(&self.catalog, q)
                || (self.snails.len() > 1 && super::own::reads_relations(&self.catalog, &**q))
                || self.calls_standing_in(&parsed)
            {
                return Ok(((0..self.snails.len()).collect(), true));
            }
            let mut q = (**q).clone();
            let mut called = Vec::new();
            super::each_table(&mut q, &mut |t| match t {
                sqlparser::ast::TableFactor::Table { name, args, .. } => {
                    names.push(crate::catalog::object_name(name));
                    if let Some(a) = args {
                        called.push(super::relations::called_with(name, a.args.clone()));
                    }
                }
                sqlparser::ast::TableFactor::Function { name, args, .. } => {
                    called.push(super::relations::called_with(name, args.clone()));
                }
                _ => {}
            });
            // So may those a function called in a FROM reads.
            if self.snails.len() > 1
                && called.iter().any(|c| super::own::reads_relations(&self.catalog, c))
            {
                return Ok(((0..self.snails.len()).collect(), true));
            }
            // A relation named anywhere in it, a subquery's in an expression among them, and a
            // table's row type a cast names.
            use sqlparser::ast::{DataType, Expr};
            let _ = sqlparser::ast::visit_relations(&q, |n| {
                names.push(crate::catalog::object_name(n));
                std::ops::ControlFlow::<()>::Continue(())
            });
            relations = names.len();
            let _ = sqlparser::ast::visit_expressions(&q, |e| {
                if let Expr::Cast {
                    data_type: DataType::Custom(n, _),
                    ..
                } = e
                {
                    names.push(crate::catalog::object_name(n));
                }
                std::ops::ControlFlow::<()>::Continue(())
            });
        }
        // A sequence it reads as a relation, or draws or sets by a literal naming it, is read on
        // the snail holding it.
        if let Ok(tokens) = super::image::tokens(sql) {
            names.extend(tokens.iter().filter_map(|t| match &t.token {
                sqlparser::tokenizer::Token::SingleQuotedString(s) => Some(s.clone()),
                _ => None,
            }));
        }
        let sequence = |n: &str| {
            let key = &self.catalog.sequence_named(n)?.name;
            self.snails
                .iter()
                .position(|s| s.catalog.sequences.iter().any(|q| q.name == *key))
        };
        // A type or a domain a cast names takes the snail holding it into the question.
        let c = &self.catalog;
        let typed = |k: &str| {
            c.types.iter().any(|t| t.name == k) || c.domains.iter().any(|d| d.name == k)
        };
        let ty = |n: &str| {
            let key = crate::path::found(
                n,
                |s| c.schema_stands(s),
                typed,
                |n| crate::regs::release_type(n, c.release),
            )?
            .own()?;
            self.snails.iter().position(|s| {
                s.catalog.types.iter().any(|t| t.name == key)
                    || s.catalog.domains.iter().any(|d| d.name == key)
            })
        };
        let tables = names[..relations]
            .iter()
            .any(|n| self.catalog.table_place(n).is_some());
        let mut read: Vec<usize> = names
            .iter()
            .filter_map(|n| match self.catalog.table_place(n) {
                Some(t) => Some(self.at[t].0),
                None => sequence(n).or_else(|| ty(n)),
            })
            .collect();
        read.sort();
        read.dedup();
        Ok((read, tables))
    }

    /// Whether a statement calls a function its own snail holds standing in, its body naming what
    /// another snail holds, which only the round across them reads.
    fn calls_standing_in(&self, parsed: &[sqlparser::ast::Statement]) -> bool {
        use sqlparser::ast::Expr;
        let last = |n: &str| n.rsplit_once('.').map_or(n, |(_, l)| l).to_string();
        let standing: Vec<String> = self
            .snails
            .iter()
            .flat_map(|s| s.catalog.functions.iter())
            .filter(|f| f.elsewhere.is_some())
            .map(|f| last(&f.name))
            .collect();
        let calls = |e: &Expr| match e {
            Expr::Function(f) if standing.contains(&last(&crate::catalog::object_name(&f.name))) => {
                std::ops::ControlFlow::Break(())
            }
            _ => std::ops::ControlFlow::Continue(()),
        };
        !standing.is_empty()
            && parsed
                .iter()
                .any(|st| sqlparser::ast::visit_expressions(st, &calls).is_break())
    }

    /// The schemas of every snail but the `i`th held as those beside the one a statement runs on.
    fn beside_of(&self, i: usize) -> crate::ddl::Beside {
        let others: Vec<String> = (0..self.snails.len())
            .filter(|&j| j != i)
            .map(|j| self.snails[j].catalog.schema())
            .collect();
        crate::ddl::beside(others)
    }

    /// Whether a statement calls a function of a name another snail than the `i`th holds, which
    /// only the round across them chooses among.
    fn calls_elsewhere(&self, i: usize, sql: &str) -> bool {
        use sqlparser::ast::Expr;
        let Ok(parsed) = super::image::parse_sql(sql) else {
            return false;
        };
        let last = |n: &str| n.rsplit_once('.').map_or(n, |(_, l)| l).to_string();
        let own = &self.snails[i].catalog;
        sqlparser::ast::visit_expressions(&parsed, |e| match e {
            Expr::Function(f) => {
                let called = last(&crate::catalog::object_name(&f.name));
                let elsewhere = self.catalog.functions.iter().any(|g| {
                    last(&g.name) == called && !own.functions.iter().any(|h| h.name == g.name)
                });
                match elsewhere {
                    true => std::ops::ControlFlow::Break(()),
                    false => std::ops::ControlFlow::Continue(()),
                }
            }
            _ => std::ops::ControlFlow::Continue(()),
        })
        .is_break()
    }

    /// Whether a question may show an OID of the snails' objects: it names a relation of pg_catalog
    /// or information_schema, a reg* type, an oid, a table's `tableoid` or a function reading the
    /// catalog by OID, or a table holding a reg* column.
    fn shows_oids(&self, sql: &str) -> bool {
        let named = |w: &str| {
            let (schema, w) = w.rsplit_once('.').unwrap_or(("", w));
            schema == "information_schema"
                || w == "information_schema"
                || w.ends_with("oid")
                || w.starts_with("pg_")
                || w.starts_with("to_reg")
                || matches!(
                    w,
                    "regclass" | "regtype" | "regproc" | "regprocedure" | "regoper" | "regoperator"
                        | "regconfig" | "regdictionary" | "regnamespace" | "regrole"
                        | "regcollation" | "format_type" | "obj_description" | "col_description"
                        | "shobj_description"
                )
        };
        let reg_column = |w: &str| {
            self.catalog.table_named(w).is_some_and(|t| {
                t.columns
                    .iter()
                    .any(|c| matches!(c.ty, crate::catalog::ColumnType::Reg(..)))
            })
        };
        crate::pgcatalog::names_catalog(sql)
            || super::sysviews::words_of(sql)
                .iter()
                .any(|w| named(w) || reg_column(w))
    }

    /// The pages every snail has written since they were opened to write, as `Snail::pages_written`
    /// counts each.
    pub fn pages_written(&self) -> u64 {
        self.snails.iter().map(|s| s.written()).sum()
    }

    /// Runs one statement that writes, or begins or ends a transaction across the snails. A
    /// statement writes the snail that holds its table; outside a transaction it commits there. A
    /// transaction's COMMIT commits every snail it wrote, one root deciding.
    /// Its pages read, written and reused are every snail's.
    pub fn execute(&mut self, sql: &str) -> Result<Done> {
        let mut through: Option<String> = None;
        let zoned = self.snails[0].in_zone();
        // A WITH's write over a hierarchy is read through where its snail runs it on each table.
        let split = self.snails.iter().any(|s| crate::hierarchy::with_per_table(&s.catalog, sql).is_some());
        for s in self.snails.iter().filter(|_| !split) {
            if let Some(t) = crate::hierarchy::through_split(&s.catalog, through.as_deref().unwrap_or(sql))? {
                through = Some(t);
            }
        }
        drop(zoned);
        let sql = through.as_deref().unwrap_or(sql);
        // A statement making the session's first TEMP object makes its TEMP snail first.
        if self.temp.is_none() {
            let makes = {
                let _zoned = self.snails[0].in_zone();
                super::temp::makes(sql)
            };
            if makes {
                self.temp_made()?;
            }
        }
        let _temp = self.temp_held();
        // Opened to read, the session writes its TEMP snail alone, as a role that may only read.
        if !self.writing && !self.temp_alone(sql) {
            return Err(Error::new(
                "these snails were opened to read; open them to write",
            ));
        }
        let wrote_temp = self.temp_at().map(|t| self.snails[t].generation());
        // The TEMP snail's pages are a kind of their own, never among the files'.
        let totals = |s: &Snails| {
            let temp = s.temp_at();
            s.snails
                .iter()
                .enumerate()
                .filter(|(i, _)| Some(*i) != temp)
                .fold((0, 0, 0), |(r, w, u), (_, x)| {
                    (r + x.pages_read(), w + x.written(), u + x.reused)
                })
        };
        let local = |s: &Snails| {
            s.temp_at()
                .map_or((0, 0), |t| (s.snails[t].pages_read(), s.snails[t].written()))
        };
        let local_before = local(self);
        let made = self.temp_made_pages();
        let before = totals(self);
        let settings = self.snails[0].session.settings.clone();
        let done = self.execute_across(sql);
        self.settings_alike(&settings);
        let mut done = done?;
        // A statement alone that wrote the TEMP snail commits with it, ON COMMIT's actions first.
        if let (Some(t), Some(g)) = (self.temp_at(), wrote_temp) {
            if !self.begun && self.snails[t].generation() != g {
                self.on_commit()?;
            }
        }
        let after = totals(self);
        done.pages_read = after.0 - before.0;
        done.pages_written = after.1 - before.1;
        done.pages_reused = after.2 - before.2;
        let local_after = local(self);
        done.local_pages_read = local_after.0.saturating_sub(local_before.0);
        done.local_pages_written = local_after.1.saturating_sub(local_before.1) + made;
        Ok(done)
    }

    fn execute_across(&mut self, sql: &str) -> Result<Done> {
        if self.writing {
            self.resolve()?;
        }
        // A TEMP relation is made on the TEMP snail, named in its schema; one ON COMMIT names
        // elsewhere is refused as PostgreSQL refuses it.
        if let Some(schema) = self.temp.as_ref().map(|t| t.schema.clone()) {
            if self.materialized_over_temp(sql) {
                return Err(Error::coded(
                    "0A000",
                    "materialized views must not use temporary tables or views",
                ));
            }
            // A view naming a TEMP relation is made TEMP, and says so.
            let temporary = self.view_made_temp(sql);
            let into = super::temp::selected_into(sql);
            let text = match (&temporary, &into) {
                (Some((t, _)), _) => t.as_str(),
                (None, Some(m)) => m.as_str(),
                (None, None) => sql,
            };
            if let Some(d) = super::temp::declared(text, &schema)? {
                let mut done = self.temp_declared(d)?;
                if let Some((_, notice)) = temporary {
                    done.notices.insert(0, notice);
                }
                return Ok(done);
            }
        }
        super::temp::on_commit_refused(sql)?;
        if let Some(d) = super::temp::discarded(sql) {
            return self.discarded(d);
        }
        // A statement is read under the session's objects and its search path; one run on a snail
        // alone names its own.
        let _named = crate::oids::named(self.catalog.oids.clone());
        let _zoned = self.snails[0].in_zone();
        // WHERE CURRENT OF a cursor finds the row it stands on by the table's key.
        let current;
        let sql = match super::cursor::mentions_current_of(sql) {
            true => {
                current = super::cursor::current_of(&self.catalog, &self.session.cursors, sql)?;
                current.as_str()
            }
            false => sql,
        };
        let st = match statement::parse(&self.catalog, sql) {
            Ok(st) => st,
            Err(e) => {
                if self.begun && !self.aborted {
                    self.failed()?;
                }
                return Err(e);
            }
        };
        if self.aborted
            && !matches!(
                st,
                Statement::Commit
                    | Statement::Rollback
                    | Statement::Session(
                        super::session::Said::RollbackTo { .. }
                            | super::session::Said::Chain { .. }
                    )
            )
        {
            return Err(Error::new(super::change::ABORTED));
        }
        // A transaction READ ONLY declares nothing and empties no table, a TEMP one's among them.
        if self.snails[0].levels.read_only(self.begun) {
            let what = match &st {
                Statement::Truncate { .. } => Some("TRUNCATE TABLE"),
                Statement::Declare { kind, .. } => Some(*kind),
                _ => None,
            };
            if let Some(what) = what {
                if self.begun {
                    self.failed()?;
                }
                return Err(Error::new(format!(
                    "cannot execute {what} in a read-only transaction"
                )));
            }
        }
        // A statement alone, at a session's SERIALIZABLE, is a transaction that ends with it.
        if !self.begun
            && self.snails[0].levels.serializable(false)
            && matches!(
                st.written(),
                Statement::Insert { .. }
                    | Statement::Update { .. }
                    | Statement::Delete { .. }
                    | Statement::Set { .. }
            )
        {
            self.execute_across("BEGIN")?;
            let done = self.execute_across(sql);
            let end = if done.is_ok() { "COMMIT" } else { "ROLLBACK" };
            let ended = self.execute_across(end);
            let done = done?;
            ended?;
            return Ok(done);
        }
        match st {
            Statement::Begin
            | Statement::Isolation {
                at: statement::Isolated::Begin,
                ..
            } => {
                // In a transaction each snail warns and goes on.
                let begun = self.begun;
                let mut done = Done::default();
                let temp = self.temp_at();
                for i in 0..self.snails.len() {
                    done = match begun {
                        true => self.run(i, sql)?,
                        // The TEMP snail is written in a transaction READ ONLY too, as PostgreSQL
                        // writes a TEMP table's rows in one.
                        false if Some(i) == temp => {
                            let mut modes = self.snails[0].levels.chained();
                            modes.read_only = Some(false);
                            self.snails[i].execute(&super::statement::begin_text(modes))?
                        }
                        false => self.snails[i].execute(sql)?,
                    };
                }
                if begun {
                    return Ok(done);
                }
                // One clock for the whole transaction, as PostgreSQL's now() is.
                let clock = self.snails[0].clock.0;
                for s in &mut self.snails {
                    s.clock.0 = clock;
                }
                self.begun = true;
                self.written.clear();
                Ok(done)
            }
            Statement::Commit | Statement::Rollback if !self.begun => Ok(Done {
                statement: st.kind(),
                notices: vec!["WARNING:  there is no transaction in progress".into()],
                ..Default::default()
            }),
            Statement::Rollback => {
                self.end_all()?;
                Ok(Done {
                    statement: "ROLLBACK",
                    ..Default::default()
                })
            }
            Statement::Commit => {
                let done = self.commit()?;
                self.merged_again()?;
                Ok(done)
            }
            Statement::Declare { .. } => self.declare_across(sql),
            Statement::Setting { .. } => self.snails[0].execute(sql),
            Statement::Session(said) => self.said_across(said, sql),
            // A question among the statements is asked across them, its answer in what it did; one
            // that reads one snail and shows no OID is run whole on it, as that snail alone runs it,
            // its draws and its session's sequences that snail's.
            Statement::Question { .. } => {
                // One reading no snail's table runs on the first, its session's sequences and
                // settings the session's; one calling another snail's function is asked across.
                // One that may show an OID runs so only where it draws from a sequence of one snail
                // and reads no table of theirs or of the catalog, its answer's reg* values moved
                // into that snail's range as a write's RETURNING's are.
                let shows = self.snails.len() > 1 && self.shows_oids(sql);
                if self.snails.len() > 1 {
                    let (read, tables) = self.snails_read(sql)?;
                    let drawn = super::sequences::names(sql)
                        && !tables
                        && !read.is_empty()
                        && !crate::pgcatalog::names_catalog(sql);
                    let one = match read.as_slice() {
                        [i] => Some(*i),
                        [] => Some(0),
                        _ => None,
                    };
                    if let Some(i) =
                        one.filter(|&i| (!shows || drawn) && !self.calls_elsewhere(i, sql))
                    {
                        self.one_snapshot()?;
                        let _beside = self.beside_of(i);
                        let mut done = self.run(i, sql)?;
                        if shows {
                            if let Some(answer) = done.answer.take() {
                                done.answer = Some(shown_answer(answer, self.ranges[i])?);
                            }
                        }
                        return Ok(done);
                    }
                }
                // One calling a body that writes runs as the transaction's across them.
                if self.writing && super::own::writing::calls_writing(&self.gathered(), sql) {
                    return self.asked_writing(sql);
                }
                let (batch, _) = self.ask(sql)?;
                Ok(Done {
                    statement: "SELECT",
                    rows: batch.num_rows() as u64,
                    answer: Some(batch),
                    ..Default::default()
                })
            }
            // Each snail holds the transaction's level, and refuses a change after its first read.
            Statement::Isolation { .. } => {
                let mut done = Done::default();
                for i in 0..self.snails.len() {
                    done = self.run(i, sql)?;
                }
                Ok(done)
            }
            Statement::Constraints { names, deferred } => {
                // Each snail takes the names it finds, as its own SET CONSTRAINTS finds them; a name
                // none finds is refused by the snail naming its schema, or the first.
                let mut done = Done::default();
                let Some(names) = names else {
                    for i in 0..self.snails.len() {
                        done = self.run(i, sql)?;
                    }
                    return Ok(done);
                };
                let mut given: Vec<Vec<String>> = vec![Vec::new(); self.snails.len()];
                for n in &names {
                    let found: Vec<usize> = (0..self.snails.len())
                        .filter(|&i| super::foreign::named(&self.snails[i].catalog, n).is_ok())
                        .collect();
                    if found.is_empty() {
                        let schema = n.rsplit_once('.').map(|(s, _)| s);
                        let i = (0..self.snails.len())
                            .find(|&i| {
                                schema.is_some_and(|s| self.snails[i].catalog.holds_schema(s))
                            })
                            .unwrap_or(0);
                        return self.run(i, &set_constraints(std::slice::from_ref(n), deferred));
                    }
                    for i in found {
                        given[i].push(n.clone());
                    }
                }
                for (i, ns) in given.iter().enumerate() {
                    if !ns.is_empty() {
                        done = self.run(i, &set_constraints(ns, deferred))?;
                    }
                }
                Ok(done)
            }
            // A WITH holding writes is written on the one snail whose tables it names.
            Statement::Writes { .. } => match self.snails_named(sql)?.as_slice() {
                [i] if !self.calls_elsewhere(*i, sql) => {
                    let i = *i;
                    self.one_snapshot()?;
                    let _beside = self.beside_of(i);
                    let done = self.run(i, sql)?;
                    if self.begun && !self.written.contains(&i) {
                        self.written.push(i);
                    }
                    Ok(done)
                }
                _ => Err(Error::new(
                    "a WITH holding writes is written on one snail, not across several",
                )),
            },
            // Each snail empties the tables it holds, those CASCADE took among them, in one
            // transaction across them where they lie in several; each table CASCADE took said in a
            // NOTICE, as one snail says its own.
            Statement::Truncate {
                tables,
                named,
                restart,
            } => {
                let mut by: Vec<(usize, Vec<String>)> = Vec::new();
                for &t in &tables {
                    let (i, _) = self.at[t];
                    let name = crate::path::spelled(&self.catalog.tables[t].name);
                    match by.iter_mut().find(|(j, _)| *j == i) {
                        Some((_, names)) => names.push(name),
                        None => by.push((i, vec![name])),
                    }
                }
                if !self.begun && by.len() > 1 {
                    self.execute_across("BEGIN")?;
                    let done = self.execute_across(sql);
                    let end = if done.is_ok() { "COMMIT" } else { "ROLLBACK" };
                    let ended = self.execute_across(end);
                    let done = done?;
                    ended?;
                    return Ok(done);
                }
                if let Err(e) = self.one_snapshot() {
                    self.aborted = self.begun;
                    for s in &mut self.snails {
                        s.aborted = self.aborted;
                    }
                    return Err(e);
                }
                let mut done = Done::default();
                let mut notices: Vec<String> = tables[named..]
                    .iter()
                    .map(|&t| {
                        let name = crate::path::parts(&self.catalog.tables[t].name).1;
                        format!("NOTICE:  truncate cascades to table \"{name}\"")
                    })
                    .collect();
                for (i, names) in by {
                    let text = format!(
                        "TRUNCATE {}{}",
                        names.join(", "),
                        if restart { " RESTART IDENTITY" } else { "" }
                    );
                    done = self.run(i, &text)?;
                    notices.append(&mut done.notices);
                    if self.begun && !self.written.contains(&i) {
                        self.written.push(i);
                    }
                }
                done.notices = notices;
                Ok(done)
            }
            st @ (Statement::Insert { .. }
            | Statement::Update { .. }
            | Statement::Delete { .. }
            | Statement::Set { .. }
            | Statement::Returning { .. }
            | Statement::OnConflict { .. }
            | Statement::Checked { .. }) => {
                // A write and its RETURNING run on the snail holding its table, which reads both.
                let (table, source) = match st.written() {
                    Statement::Insert { table, source, .. } => (*table, Some(source)),
                    Statement::Update { table, .. }
                    | Statement::Delete { table, .. }
                    | Statement::Set { table, .. } => (*table, None),
                    _ => unreachable!(),
                };
                let (i, _) = self.at[table];
                // The rows an INSERT … SELECT takes, and a VALUES row's subqueries, are read on the
                // snail it writes.
                let questions: Vec<&String> = match source {
                    Some(
                        statement::Source::Select { question, .. }
                        | statement::Source::Query { question, .. },
                    ) => vec![question],
                    Some(statement::Source::Computed(rows)) => {
                        rows.iter().filter_map(|(_, q)| q.as_ref()).collect()
                    }
                    _ => Vec::new(),
                };
                // A write of a TEMP table, or one reading a TEMP table beside its own, runs on its
                // snail with the others lent it, its questions read across them.
                let temp = self.temp_at();
                let beside_temp = |named: &[usize]| {
                    Some(i) == temp || named.iter().all(|&j| j == i || Some(j) == temp)
                };
                let mut lend = false;
                let reads_another = |what: &str| {
                    Error::new(format!(
                        "a statement across snails reads only the snail it writes: {} lies in {}, \
                         and {what} reads another snail's table",
                        self.catalog.tables[table].name,
                        self.paths[i].display()
                    ))
                };
                if let Statement::Update { find, .. }
                | Statement::Delete { find, .. }
                | Statement::Set { find, .. } = st.written()
                {
                    let named = self.snails_named(find)?;
                    lend = temp.is_some() && named.iter().any(|&j| j != i) && beside_temp(&named);
                    let returned = match &st {
                        Statement::Returning { items, .. } => {
                            let items: Vec<String> = items.iter().map(|x| x.to_string()).collect();
                            self.snails_named(&format!("SELECT {}", items.join(", ")))?
                        }
                        _ => Vec::new(),
                    };
                    if !lend && named.iter().chain(&returned).any(|&j| j != i) {
                        return Err(reads_another("it"));
                    }
                }
                for question in questions {
                    let named = self.snails_named(question)?;
                    if named.iter().any(|&j| j != i) && temp.is_some() && beside_temp(&named) {
                        lend = true;
                        continue;
                    }
                    if named.iter().any(|&j| j != i) {
                        return Err(reads_another("its SELECT"));
                    }
                }
                // A foreign key across snails is checked at the statement's end, which a statement
                // alone ends with.
                let crossed = self.crossings_of(table);
                if !crossed.is_empty() && !self.begun {
                    self.execute_across("BEGIN")?;
                    let done = self.execute_across(sql);
                    let end = if done.is_ok() { "COMMIT" } else { "ROLLBACK" };
                    let ended = self.execute_across(end);
                    let done = done?;
                    ended?;
                    return Ok(done);
                }
                if let Err(e) = self.one_snapshot() {
                    self.aborted = self.begun;
                    for s in &mut self.snails {
                        s.aborted = self.aborted;
                    }
                    return Err(e);
                }
                let others: Vec<String> = (0..self.snails.len())
                    .filter(|&j| j != i)
                    .map(|j| self.snails[j].catalog.schema())
                    .collect();
                let beside = crate::ddl::beside(others);
                let objects = (self.snails.len() > 1)
                    .then(|| crate::oids::beside(self.catalog.oids.clone()));
                let mut done = match lend {
                    true => self.run_lent(i, sql)?,
                    false => self.run(i, sql)?,
                };
                drop((beside, objects));
                if self.snails.len() > 1 {
                    if let Some(answer) = done.answer.take() {
                        done.answer = Some(shown_answer(answer, self.ranges[i])?);
                    }
                }
                if self.begun && !self.written.contains(&i) {
                    self.written.push(i);
                }
                if let Err(e) = self.crossings_checked(table, &crossed) {
                    self.failed()?;
                    return Err(e);
                }
                Ok(done)
            }
        }
    }

    /// A question calling a body that writes, as one snail runs it (`Snail::answered_writing`):
    /// in a transaction across them of its own outside a block, read on the moment it began on
    /// until every call it reaches is answered, each call's statements run across them, each snail
    /// a statement writes taking its own writer.
    fn asked_writing(&mut self, sql: &str) -> Result<Done> {
        let alone = !self.begun;
        if alone {
            self.execute_across("BEGIN")?;
        }
        match self.read_writing(sql) {
            Ok(done) if alone => {
                self.execute_across("COMMIT")?;
                Ok(done)
            }
            Ok(done) => Ok(done),
            Err(e) => {
                if alone && self.begun {
                    self.execute_across("ROLLBACK")?;
                } else if !alone && !self.aborted {
                    self.failed()?;
                }
                Err(e)
            }
        }
    }

    fn read_writing(&mut self, sql: &str) -> Result<Done> {
        use super::own::writing;
        let _tab = writing::tabbed();
        let _writing = writing::writing(true);
        self.moment()?;
        let began: Vec<Root> = self.snails.iter().map(|s| s.root.clone()).collect();
        // Read once beside the writers, which each call it reaches runs on, where it draws on no
        // sequence and the session holds no TEMP snail.
        let draws = super::sequences::names(sql)
            || super::own::names_through(&self.catalog, sql, super::sequences::names);
        if !draws && self.temp.is_none() {
            let reading = self.reading_beside(&began)?;
            let writers = LentAcross::of(std::mem::replace(self, reading));
            writing::reading_begins();
            let asked = self.ask(sql);
            writing::reading_ends();
            let reading = std::mem::replace(self, writers.back());
            for (s, r) in self.snails.iter_mut().zip(&reading.snails) {
                s.took_beside(r);
            }
            let (batch, _) = asked?;
            return Ok(Done {
                statement: "SELECT",
                rows: batch.num_rows() as u64,
                answer: Some(batch),
                ..Default::default()
            });
        }
        loop {
            let newest: Vec<Root> = self
                .snails
                .iter_mut()
                .zip(&began)
                .map(|(s, b)| std::mem::replace(&mut s.root, b.clone()))
                .collect();
            writing::reading_begins();
            let asked = self.ask(sql);
            let owed = writing::reading_ends();
            for (s, n) in self.snails.iter_mut().zip(newest) {
                s.root = n;
            }
            match (asked, owed) {
                (_, Some(owed)) => {
                    let mut answer = None;
                    for statement in writing::statements_of(&owed, &self.gathered())? {
                        answer = self.execute(&statement)?.answer;
                    }
                    let rows = writing::rows_of(&owed, answer.as_ref())?;
                    writing::answered(&owed, rows);
                }
                (Ok((batch, _)), None) => {
                    return Ok(Done {
                        statement: "SELECT",
                        rows: batch.num_rows() as u64,
                        answer: Some(batch),
                        ..Default::default()
                    })
                }
                (Err(e), None) => return Err(e),
            }
        }
    }

    /// Snails beside these writers, each reading its root of `roots` as the statement reads, held
    /// to it: their catalogs, transaction and settings, their pages read through readers beside.
    fn reading_beside(&self, roots: &[Root]) -> Result<Snails> {
        let snails = self
            .snails
            .iter()
            .zip(roots)
            .map(|(s, r)| {
                let mut b = s.reading_beside(r.clone())?;
                b.held = true;
                Ok(b)
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Snails {
            snails,
            paths: self.paths.clone(),
            catalog: self.catalog.clone(),
            at: self.at.clone(),
            ranges: self.ranges.clone(),
            begun: self.begun,
            aborted: self.aborted,
            written: self.written.clone(),
            savepoints: self.savepoints.clone(),
            session: Default::default(),
            stop: None,
            between: None,
            writing: false,
            functions: self.functions.clone(),
            temp: None,
        })
    }

    /// A call a reading beside these snails reached, its statements run across them as the
    /// transaction's own: the rows of its last. `set` is what the reading set since it began or
    /// since the last call: taken first, and the settings the call leaves handed back to the reading.
    pub(super) fn call_across(
        &mut self,
        owed: &super::own::writing::Owed,
        set: Option<Vec<(String, super::settings::Taken, bool)>>,
    ) -> Result<Vec<Vec<super::pipeline::Value>>> {
        use super::own::writing;
        let handed = set.is_some();
        for (name, taken, local) in set.into_iter().flatten() {
            self.setting_taken(&name, taken, local)?;
        }
        let ran = (|| {
            let mut answer = None;
            for statement in writing::statements_of(owed, &self.gathered())? {
                answer = self.execute(&statement)?.answer;
            }
            writing::rows_of(owed, answer.as_ref())
        })();
        if handed {
            super::settings::view_handed(self.snails[0].settings_view());
        }
        ran
    }

    /// A statement failed in the transaction across them: on every snail, as each fails one, what was
    /// done since its newest savepoint let go, or, with none, the transaction takes only its end.
    fn failed(&mut self) -> Result<()> {
        for s in &mut self.snails {
            if !s.aborted {
                s.failed()?;
            }
            s.aborted = true;
        }
        self.aborted = true;
        if let Some((_, w, cursors)) = self.savepoints.last() {
            self.written = w.clone();
            let cursors = cursors.clone();
            self.session.cursors.retain(|c| cursors.contains(&c.id));
        }
        Ok(())
    }

    /// A statement of the session's own across them: a savepoint's on every snail, a chained end,
    /// LOCK TABLE on the snail holding each table.
    fn said_across(&mut self, said: super::session::Said, sql: &str) -> Result<Done> {
        use super::session::Said;
        let outside =
            |what: &str| Error::new(format!("{what} can only be used in transaction blocks"));
        let every = |me: &mut Snails| -> Result<Done> {
            let mut done = Done::default();
            for s in &mut me.snails {
                done = s.execute(sql)?;
            }
            Ok(done)
        };
        let named = |me: &mut Snails, name: &str| -> Result<usize> {
            me.savepoints
                .iter()
                .rposition(|(n, _, _)| n == name)
                .ok_or_else(|| Error::new(format!("savepoint \"{name}\" does not exist")))
        };
        let ran = match said {
            Said::Savepoint { name } => {
                if !self.begun {
                    return Err(outside("SAVEPOINT"));
                }
                let done = every(self);
                if done.is_ok() {
                    let cursors = self.session.cursors.iter().map(|c| c.id).collect();
                    self.savepoints.push((name, self.written.clone(), cursors));
                }
                done
            }
            Said::RollbackTo { name } => {
                if !self.begun {
                    return Err(outside("ROLLBACK TO SAVEPOINT"));
                }
                named(self, &name).and_then(|at| {
                    let done = every(self)?;
                    self.savepoints.truncate(at + 1);
                    self.written = self.savepoints[at].1.clone();
                    let cursors = self.savepoints[at].2.clone();
                    self.session.cursors.retain(|c| cursors.contains(&c.id));
                    self.aborted = false;
                    self.merged_again()?;
                    Ok(done)
                })
            }
            Said::Release { name } => {
                if !self.begun {
                    return Err(outside("RELEASE SAVEPOINT"));
                }
                named(self, &name).and_then(|at| {
                    let done = every(self)?;
                    self.savepoints.truncate(at);
                    Ok(done)
                })
            }
            Said::Chain { commit } => {
                let what = if commit { "COMMIT" } else { "ROLLBACK" };
                if !self.begun {
                    return Err(Error::new(format!(
                        "{what} AND CHAIN can only be used in transaction blocks"
                    )));
                }
                let modes = self.snails[0].levels.chained();
                let ended = self.execute_across(what)?;
                let begin = super::statement::begin_text(modes);
                self.execute_across(&begin)?;
                return Ok(ended);
            }
            // The session's settings stand alike on every snail.
            Said::Set { .. } | Said::Reset { .. } => every(self),
            Said::Show { .. } => self.snails[0].execute(sql),
            Said::Prepare {
                name,
                types,
                statement,
            } => super::prepared::prepare(
                std::rc::Rc::make_mut(&mut self.session.prepared),
                &self.catalog,
                &name,
                types,
                &statement,
                (sql, super::change::wall_micros()),
            )
            .map(|_| Done::default()),
            Said::Execute { name, args } => {
                super::prepared::bound(&self.session.prepared, &self.catalog, &name, &args)
                    .and_then(|text| {
                        super::prepared::result_unchanged(
                            &self.session.prepared,
                            &self.catalog,
                            &name,
                        )?;
                        self.execute_across(&text)
                    })
            }
            Said::Deallocate { name } => {
                super::prepared::deallocate(
                    std::rc::Rc::make_mut(&mut self.session.prepared),
                    name.as_deref(),
                )
                .map(|_| Done::default())
            }
            Said::Declare(d) => {
                let mut cursors = std::mem::take(&mut self.session.cursors);
                let mut count = self.session.cursor_count;
                let catalog = self.catalog.clone();
                let begun = self.begun;
                let declared = super::cursor::declare(
                    &mut cursors,
                    &mut count,
                    &catalog,
                    begun,
                    d,
                    None,
                    &mut |q| self.cursor_asked(q),
                );
                self.session.cursors = cursors;
                self.session.cursor_count = count;
                declared.map(|_| Done::default())
            }
            Said::Fetch {
                fetch,
                direction,
                name,
            } => super::cursor::fetch_from(&mut self.session.cursors, fetch, &direction, &name),
            Said::Close { name } => super::cursor::close(&mut self.session.cursors, name.as_deref())
                .map(|_| Done::default()),
            Said::Copy(c) => {
                let catalog = self.catalog.clone();
                match c.from_stdin() || !c.to() {
                    true => {
                        let given = self.session.copy_input.take();
                        super::copy::copy_in(&c, &catalog, given.as_deref(), &mut |q| {
                            self.execute_across(q)
                        })
                    }
                    false => super::copy::copy_out(&c, &catalog, &mut |q| {
                        self.ask(q).map(|(b, _)| b)
                    }),
                }
            }
            Said::Explain(e) => super::explain::explain(self, &e),
            // On every snail where it names no relation; else on the one snail holding the tables
            // it names.
            Said::Maintenance(m) => {
                use crate::ddl::Maintained as M;
                let names: Vec<String> = match &m {
                    M::Vacuum { tables, .. } | M::Analyze { tables } => {
                        tables.iter().map(|(n, _)| n.clone()).collect()
                    }
                    M::Reindex {
                        of: "TABLE" | "INDEX",
                        name: Some(n),
                        ..
                    } => vec![n.clone()],
                    M::Cluster { table: Some(n), .. } => vec![n.clone()],
                    _ => Vec::new(),
                };
                let mut held: Vec<usize> = Vec::new();
                for n in &names {
                    if let Some(super::statement::Named::Table(t)) =
                        super::statement::named_relation(&self.catalog, n)
                    {
                        if !held.contains(&self.at[t].0) {
                            held.push(self.at[t].0);
                        }
                    }
                }
                match held.as_slice() {
                    [] if names.is_empty() => every(self),
                    [i] => self.snails[*i].execute(sql),
                    _ => Err(Error::new(format!(
                        "{} across snails names the tables of one snail at a time",
                        m.kind()
                    ))),
                }
            }
            Said::Lock {
                tables,
                mode,
                nowait,
            } => {
                if !self.begun {
                    return Err(outside("LOCK TABLE"));
                }
                let tables = super::session::locked_tables(&self.catalog, &tables)?;
                let mut by: std::collections::BTreeMap<usize, Vec<String>> = Default::default();
                for t in tables {
                    by.entry(self.at[t].0)
                        .or_default()
                        .push(self.catalog.tables[t].name.clone());
                }
                let mut done = Done::default();
                for (i, names) in by {
                    let text = format!(
                        "LOCK TABLE {} IN {} MODE{}",
                        names.join(", "),
                        mode.words(),
                        if nowait { " NOWAIT" } else { "" }
                    );
                    done = self.snails[i].execute(&text)?;
                }
                Ok(done)
            }
        };
        if ran.is_err() && self.begun && !self.aborted {
            self.failed()?;
        }
        ran
    }

    /// A declaration across them: made on the snail whose schema its object lies in, as the round's
    /// search path finds it with every snail's schema standing; then their catalog made one again.
    fn declare_across(&mut self, sql: &str) -> Result<Done> {
        let i = self.declared_on(sql)?;
        if let Some(t) = self.temp_at() {
            self.references_refused(sql, i == t)?;
            if i != t {
                self.temp_named_refused(sql)?;
            }
        }
        // A foreign key across snails added to a table holding rows is checked over them, at the
        // statement's end, which a statement alone ends with.
        let altered = crate::ddl::declares(sql) == Some("ALTER TABLE")
            && sql.to_ascii_uppercase().contains("REFERENCES");
        if altered && !self.begun {
            self.execute_across("BEGIN")?;
            let done = self.execute_across(sql);
            let end = if done.is_ok() { "COMMIT" } else { "ROLLBACK" };
            let ended = self.execute_across(end);
            let done = done?;
            ended?;
            return Ok(done);
        }
        if let Err(e) = self.one_snapshot() {
            self.aborted = self.begun;
            for s in &mut self.snails {
                s.aborted = self.aborted;
            }
            return Err(e);
        }
        // A view or a function names what the round's path finds by its schema, as made, and its
        // snail chooses each call over the round's catalog.
        let pinned;
        let stored = matches!(
            crate::ddl::declares(sql),
            Some("CREATE VIEW" | "CREATE FUNCTION")
        );
        let sql = match stored {
            true => {
                pinned = self.pinned_across(sql);
                pinned.as_str()
            }
            false => sql,
        };
        let others: Vec<String> = (0..self.snails.len())
            .filter(|&j| j != i)
            .map(|j| self.snails[j].catalog.schema())
            .collect();
        let _beside = crate::ddl::beside(others);
        // A DROP there walks what the other snails hold too.
        let drops = matches!(crate::ddl::declares(sql), Some(k) if k.starts_with("DROP") || k.starts_with("ALTER"));
        let _round = ((drops || stored) && self.snails.len() > 1)
            .then(|| crate::ddl::round(self.catalog.clone(), self.ranges[i]));
        let done = self.run(i, sql)?;
        if self.begun && !self.written.contains(&i) {
            self.written.push(i);
        }
        self.merged_again()?;
        if altered {
            let crossed: Vec<(usize, usize)> = (0..self.catalog.tables.len())
                .filter(|&t| self.at[t].0 == i)
                .flat_map(|t| (0..self.catalog.tables[t].crossing.len()).map(move |k| (t, k)))
                .collect();
            for (t, k) in crossed {
                if let Err(e) = self.crossings_checked(t, &[(t, k)]) {
                    self.failed()?;
                    return Err(e);
                }
            }
        }
        Ok(done)
    }

    /// The snail a declaration is made on: the one whose schema the object it makes lies in, the
    /// path's first standing schema where it names none, refused as PostgreSQL refuses a schema
    /// that does not exist where no snail is of the one it names; else the one holding the objects
    /// it names, found along the path, refused by name where they lie in several. Where none is
    /// found, the first, which refuses it as PostgreSQL does.
    fn declared_on(&self, sql: &str) -> Result<usize> {
        let _zoned = self.snails[0].in_zone();
        let tokens = sqlparser::tokenizer::Tokenizer::new(
            &sqlparser::dialect::PostgreSqlDialect {},
            sql,
        )
        .tokenize()?;
        let (kind, object) = crate::ddl::head(&tokens);
        let w: Vec<&str> = kind.split(' ').collect();
        if let Some(named) = crate::ddl::wrappers::own_named(&tokens) {
            return self.own_on(&kind, &named);
        }
        let made = w.first() == Some(&"CREATE")
            && matches!(
                w.last().copied(),
                Some(
                    "TABLE" | "TYPE" | "DOMAIN" | "SEQUENCE" | "VIEW" | "FUNCTION" | "PROCEDURE"
                        | "COLLATION" | "AGGREGATE"
                )
            );
        let schemas: Vec<String> = self.snails.iter().map(|s| s.catalog.schema()).collect();
        if made {
            let schema = match object.rsplit_once('.') {
                Some((s, _)) => s.to_string(),
                None => crate::path::creation(&format!("{kind} {object}"), |s| {
                    self.catalog.schema_stands(s)
                })?,
            };
            return match schemas.iter().position(|x| *x == schema) {
                Some(i) => Ok(i),
                None if self.catalog.schema_stands(&schema) => Ok(0),
                None => Err(Error::coded(
                    "3F000",
                    format!("schema \"{schema}\" does not exist"),
                )),
            };
        }
        let mut named = crate::ddl::objects_named(&tokens);
        if named.is_empty() {
            named.push(
                match w.last() == Some(&"INDEX") && w.first() == Some(&"CREATE") {
                    true => crate::ddl::index_on(sql).unwrap_or_default(),
                    false => object,
                },
            );
        }
        // A range's multirange is held where the range is.
        let holds = |s: &Snail, k: &str| {
            s.catalog.holds_key(k)
                || s.catalog.types.iter().any(|t| {
                    matches!(&t.kind, crate::catalog::TypeKind::Range(r) if r.multirange == k)
                })
        };
        let mut on: Vec<usize> = Vec::new();
        for n in &named {
            let found = crate::path::found(
                n,
                |s| self.catalog.schema_stands(s),
                |k| self.snails.iter().any(|s| holds(s, k)),
                |_| false,
            )
            .and_then(crate::path::Found::own);
            if let Some(i) = found.and_then(|k| self.snails.iter().position(|s| holds(s, &k))) {
                if !on.contains(&i) {
                    on.push(i);
                }
            }
        }
        match on.as_slice() {
            [] => Ok(0),
            [i] => Ok(*i),
            _ => Err(Error::new(format!(
                "{kind} is refused: it names objects of {} snails, and a statement writes its own \
                 snail alone",
                on.len()
            ))),
        }
    }

    /// The snail a statement over objects a snail holds as its own beside its schema runs on: the
    /// one holding those it names, refused by name where several snails hold one of them, and as
    /// `declared_on` refuses one naming objects of several; where it names none a snail holds, the
    /// one whose schema the search path finds first.
    fn own_on(&self, kind: &str, named: &[(&'static str, String)]) -> Result<usize> {
        let schemas: Vec<String> = self.snails.iter().map(|s| s.catalog.schema()).collect();
        let mut on: Vec<usize> = Vec::new();
        for (what, name) in named {
            let holding: Vec<usize> = (0..self.snails.len())
                .filter(|&i| crate::ddl::wrappers::holds_own(&self.snails[i].catalog, what, name))
                .collect();
            match holding.as_slice() {
                [] => {}
                [i] => {
                    if !on.contains(i) {
                        on.push(*i);
                    }
                }
                [a, b, ..] => {
                    return Err(Error::new(format!(
                        "{what} \"{name}\" is unresolved: the snails of schemas \"{}\" and \"{}\" \
                         each hold one of their own",
                        schemas[*a], schemas[*b]
                    )))
                }
            }
        }
        match on.as_slice() {
            [] => {
                let first = crate::path::creation(kind, |s| schemas.iter().any(|x| x == s)).ok();
                Ok(first
                    .and_then(|s| schemas.iter().position(|x| *x == s))
                    .filter(|&i| Some(i) != self.temp_at())
                    .unwrap_or(0))
            }
            [i] => Ok(*i),
            _ => Err(Error::new(format!(
                "{kind} is refused: it names objects of {} snails, and a statement writes its own \
                 snail alone",
                on.len()
            ))),
        }
    }

    /// The foreign keys across snails a write to table `t` reaches, each as (its table, its place
    /// there): those of `t`, and those whose parent `t` is.
    fn crossings_of(&self, t: usize) -> Vec<(usize, usize)> {
        let c = &self.catalog;
        let name = &c.tables[t].name;
        let mut out = Vec::new();
        for (ci, child) in c.tables.iter().enumerate() {
            for (k, x) in child.crossing.iter().enumerate() {
                if ci == t || crate::path::keyed(&x.parent) == *name {
                    out.push((ci, k));
                }
            }
        }
        out
    }

    /// Each foreign key across snails a write to table `t` reached held at the statement's end, as
    /// PostgreSQL checks one: a row of its table whose key, holding no NULL (or, under MATCH FULL,
    /// none but NULLs), no row of its parent holds refused in PostgreSQL's words; a write to its
    /// table refused by name where the round does not hold its parent.
    fn crossings_checked(&mut self, t: usize, crossed: &[(usize, usize)]) -> Result<()> {
        for &(ci, k) in crossed {
            let child = self.catalog.tables[ci].clone();
            let x = child.crossing[k].clone();
            let Some(parent) = self.catalog.table(&crate::path::keyed(&x.parent)).cloned() else {
                return Err(Error::new(format!(
                    "a write to {} is refused: its foreign key {} references {}, of a snail this \
                     round does not hold",
                    child.name, x.name, x.parent
                )));
            };
            let parent_columns: Vec<usize> = match &x.parent_columns {
                Some(names) => names
                    .iter()
                    .filter_map(|n| parent.columns.iter().position(|c| c.name == *n))
                    .collect(),
                None => parent
                    .orders
                    .iter()
                    .find(|o| o.constraint.as_ref().is_some_and(|k| k.primary))
                    .map(|o| o.levels.iter().map(|l| l.column()).collect())
                    .unwrap_or_default(),
            };
            let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
            let mine: Vec<String> = x
                .columns
                .iter()
                .map(|&c| format!("c.{}", quote(&child.columns[c].name)))
                .collect();
            let met: Vec<String> = mine
                .iter()
                .zip(&parent_columns)
                .map(|(m, &p)| format!("p.{} = {m}", quote(&parent.columns[p].name)))
                .collect();
            let all_set = mine
                .iter()
                .map(|m| format!("{m} IS NOT NULL"))
                .collect::<Vec<_>>()
                .join(" AND ");
            let some_set = mine
                .iter()
                .map(|m| format!("{m} IS NOT NULL"))
                .collect::<Vec<_>>()
                .join(" OR ");
            let from = format!("{} c", crate::path::spelled(&child.name));
            if x.full {
                let mixed =
                    format!("SELECT 1 FROM {from} WHERE ({some_set}) AND NOT ({all_set}) LIMIT 1");
                if self.ask(&mixed)?.0.num_rows() > 0 {
                    return Err(Error::new(format!(
                        "insert or update on table \"{}\" violates foreign key constraint \"{}\"\nDETAIL:  \
                         MATCH FULL does not allow mixing of null and nonnull key values.",
                        crate::path::parts(&child.name).1,
                        x.name
                    )));
                }
            }
            let orphan = format!(
                "SELECT {} FROM {from} WHERE {all_set} AND NOT EXISTS (SELECT 1 FROM {} p WHERE \
                 {}) LIMIT 1",
                mine.join(", "),
                crate::path::spelled(&parent.name),
                met.join(" AND ")
            );
            let (batch, _) = self.ask(&orphan)?;
            if batch.num_rows() == 0 {
                continue;
            }
            let values: Vec<String> = self.text_of(&batch)?[0]
                .iter()
                .map(|v| v.clone().unwrap_or_else(|| "null".into()))
                .collect();
            let names = |t: &crate::catalog::Table, cs: &[usize]| {
                cs.iter()
                    .map(|&c| t.columns[c].name.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let (child_bare, parent_bare) = (
                crate::path::parts(&child.name).1,
                crate::path::parts(&parent.name).1,
            );
            return Err(Error::new(match ci == t {
                true if super::fill::rows_hidden(&child) => format!(
                    "insert or update on table \"{child_bare}\" violates foreign key constraint \
                     \"{}\"\nDETAIL:  Key is not present in table \"{parent_bare}\".",
                    x.name
                ),
                false if super::fill::rows_hidden(&parent) => format!(
                    "update or delete on table \"{parent_bare}\" violates foreign key constraint \
                     \"{}\" on table \"{child_bare}\"\nDETAIL:  Key is still referenced from table \
                     \"{child_bare}\".",
                    x.name
                ),
                true => format!(
                    "insert or update on table \"{child_bare}\" violates foreign key constraint \
                     \"{}\"\nDETAIL:  Key ({})=({}) is not present in table \"{parent_bare}\".",
                    x.name,
                    names(&child, &x.columns),
                    values.join(", ")
                ),
                false => format!(
                    "update or delete on table \"{parent_bare}\" violates foreign key constraint \
                     \"{}\" on table \"{child_bare}\"\nDETAIL:  Key ({})=({}) is still referenced from \
                     table \"{child_bare}\".",
                    x.name,
                    names(&parent, &parent_columns),
                    values.join(", ")
                ),
            }));
        }
        Ok(())
    }

    /// A view's or a function's statement with each name it writes alone written by the schema
    /// the round's search path finds it in, every snail's standing, as its snail keeps it: what it
    /// names in another snail stays named so wherever its own is read. A name pg_catalog finds is
    /// left for the snail making it to write.
    fn pinned_across(&self, sql: &str) -> String {
        use crate::pinned::{Kind, Names};
        let c = &self.catalog;
        let _zoned = self.snails[0].in_zone();
        let stands = |s: &str| c.schema_stands(s);
        let function = |k: &str| c.functions.iter().any(|f| f.name == k);
        let release_function = |n: &str| super::own::built_in_name(n);
        let ty = |k: &str| {
            c.types.iter().any(|t| t.name == k)
                || c.domains.iter().any(|d| d.name == k)
                || c.tables.iter().any(|t| t.name == k)
                || c.views.iter().any(|v| v.name == k)
        };
        let release_type = |n: &str| crate::regs::release_type(n, c.release);
        let relation = |k: &str| {
            c.tables.iter().any(|t| t.declared() && t.name == k)
                || c.views.iter().any(|v| v.name == k)
                || c.sequences.iter().any(|s| s.name == k)
        };
        let release_relation = |n: &str| crate::pgcatalog::table_named(n).is_some();
        let collation = |k: &str| c.collations.iter().any(|x| x.name == k);
        let none = |_: &str| false;
        // A view's or a body's call of a name several functions share keeps the one its arguments
        // chose over the round's analysis of the whole question.
        let chosen = self.chosen_across(sql);
        let call = |f: &sqlparser::ast::Function| {
            let place = crate::pinned::place_of(f)?;
            let called = crate::catalog::object_name(&f.name);
            chosen
                .iter()
                .find(|(p, n, _)| *p == place && *n == called)
                .map(|(.., c)| c.clone())
        };
        let names = Names {
            stands: &stands,
            functions: Kind {
                own: &function,
                release: &release_function,
            },
            types: Kind {
                own: &ty,
                release: &release_type,
            },
            relations: Kind {
                own: &relation,
                release: &release_relation,
            },
            collations: Kind {
                own: &collation,
                release: &none,
            },
            call: &call,
            release_written: false,
        };
        // A body inside BEGIN ATOMIC, which sqlparser does not read, a statement at a time.
        let Some((head, body)) = crate::ddl::atomic_parts(sql) else {
            return crate::pinned::statement_text(&names, sql);
        };
        let pinned: Vec<String> = body
            .iter()
            .map(|s| crate::pinned::statement_text(&names, s))
            .collect();
        match pinned == body {
            true => sql.to_string(),
            false => format!("{head} BEGIN ATOMIC {}; END", pinned.join("; ")),
        }
    }

    /// The schema and name of the function each call of a view's question, or of a function's body
    /// in SQL's own words, chose, by the call's place (`pinned::placed`, as
    /// `pinned::statement_text` places the statement) and its name, read over the round's catalog;
    /// of a place read twice choosing apart, none; none at all where the statement is neither or
    /// the analysis does not read the whole of it.
    fn chosen_across(&self, sql: &str) -> Vec<(u64, String, (String, String))> {
        if matches!(crate::ddl::declares(sql), Some("CREATE FUNCTION")) {
            return crate::ddl::body_chosen(&self.catalog, sql);
        }
        let Ok(mut parsed) = super::image::parse_sql(sql) else {
            return Vec::new();
        };
        let [one] = parsed.as_mut_slice() else {
            return Vec::new();
        };
        crate::pinned::placed(one);
        let sqlparser::ast::Statement::CreateView(v) = one else {
            return Vec::new();
        };
        crate::ddl::chosen_over(&self.catalog, |cat| {
            crate::deparse::query::analyze(cat, &v.query, None, true).map(|_| ())
        })
    }

    /// Their catalog made one again, after a snail's own changed.
    fn merged_again(&mut self) -> Result<()> {
        let paths = self.paths.clone();
        let refs: Vec<&Snail> = self.snails.iter().collect();
        let (catalog, at) = Snails::merged(&refs, &|i| paths[i].display().to_string(), &self.ranges)?;
        self.catalog = catalog;
        self.at = at;
        marked_beside(&mut self.snails);
        Ok(())
    }

    /// One statement on one snail, the session's prepared statements lent it; in a transaction,
    /// one that fails fails the transaction on every snail.
    fn run(&mut self, i: usize, sql: &str) -> Result<Done> {
        let done = self.lent(i, |s| s.execute(sql));
        if done.is_err() && self.begun {
            self.failed()?;
        }
        done
    }

    /// A cursor's question: one locking the rows of one snail's tables asked whole on it, as that
    /// snail alone asks it, its locks its own; any other across them.
    fn cursor_asked(&mut self, q: &str) -> Result<(RecordBatch, Round)> {
        if super::locking::clauses(q)?.is_some() {
            if let [i] = self.snails_named(q)?.as_slice() {
                let i = *i;
                self.one_snapshot()?;
                let _beside = self.beside_of(i);
                return self.lent(i, |s| s.ask_given(q, None, &[]));
            }
        }
        self.ask(q)
    }

    /// `f` on the `i`th snail, the session's prepared statements lent it, as a statement there
    /// reads them; its own put back after.
    fn lent<R>(&mut self, i: usize, f: impl FnOnce(&mut Snail) -> R) -> R {
        let own = std::mem::replace(
            &mut self.snails[i].session.prepared,
            self.session.prepared.clone(),
        );
        let r = f(&mut self.snails[i]);
        self.snails[i].session.prepared = own;
        r
    }

    /// Ends the transaction on every snail, rolled back.
    fn end_all(&mut self) -> Result<()> {
        self.begun = false;
        self.session.end(false);
        self.aborted = false;
        self.written.clear();
        self.savepoints.clear();
        let mut first = Ok(());
        for s in &mut self.snails {
            s.aborted = false;
            if let Some((root, _)) = s.begun.take() {
                s.root = root;
                s.ended(false);
            }
            let r = s.abandon();
            if first.is_ok() {
                first = r;
            }
        }
        first?;
        self.merged_again()
    }

    /// The transaction's COMMIT: on the one snail it wrote, as that snail commits; on several, one
    /// root deciding.
    fn commit(&mut self) -> Result<Done> {
        if self.aborted {
            self.end_all()?;
            return Ok(Done {
                statement: "ROLLBACK",
                ..Default::default()
            });
        }
        let mut written = std::mem::take(&mut self.written);
        // A prune in the transaction writes its snail too, and a serializable transaction's record each
        // file where another could meet what it read.
        for (i, s) in self.snails.iter().enumerate() {
            let wrote = s.begun.as_ref().is_some_and(|b| b.1);
            if (wrote || s.serial_records()?) && !written.contains(&i) {
                written.push(i);
            }
        }
        // The TEMP snail's ON COMMIT acts inside the transaction, before it commits; the TEMP file,
        // the session's own and never carried, commits after every other, no root deciding it.
        let temp = self.temp_at();
        if let Some(t) = temp.filter(|t| written.contains(t)) {
            if let Err(e) = self.on_commit() {
                self.end_all()?;
                return Err(e);
            }
            written.retain(|&i| i != t);
        }
        if written.len() < 2 {
            let mut done = Done {
                statement: "COMMIT",
                ..Default::default()
            };
            for &i in &written {
                match self.snails[i].execute("COMMIT") {
                    Ok(d) => done = d,
                    Err(e) => {
                        self.end_all()?;
                        return Err(e);
                    }
                }
            }
            self.begun = false;
            self.session.end(true);
            for s in &mut self.snails {
                if s.begun.is_some() {
                    s.execute("COMMIT")?;
                }
            }
            return Ok(done);
        }
        // Each snail's foreign keys deferred to the commit, on its newest root: one that fails
        // rolls the whole transaction back.
        for &i in &written {
            let s = &mut self.snails[i];
            if let Err(e) = s.commit_checked() {
                self.end_all()?;
                return Err(e);
            }
        }
        let names: Vec<String> = written
            .iter()
            .map(|&i| self.name_of(i))
            .collect::<Result<_>>()?;
        let turns = self.turn_order(&written)?;
        let mut writers: Vec<Option<Writer>> =
            self.snails.iter_mut().map(|s| s.writer.take()).collect();
        let mut taken = Vec::new();
        let mut landed = Ok(Vec::new());
        for &i in &turns {
            match lock::take_root_turn(writers[i].as_ref().unwrap().file()) {
                Ok(()) => taken.push(i),
                Err(e) => {
                    landed = Err(e);
                    break;
                }
            }
        }
        if landed.is_ok() {
            landed = written
                .iter()
                .try_for_each(|&i| self.snails[i].serial_tested())
                .and_then(|_| self.land(&written, &names, &mut writers));
        }
        let mut given = Ok(());
        for &i in taken.iter().rev() {
            let g = lock::give_root_turn(writers[i].as_ref().unwrap().file());
            if given.is_ok() {
                given = g;
            }
        }
        for (s, w) in self.snails.iter_mut().zip(writers) {
            s.writer = w;
        }
        let roots = match landed {
            Ok(roots) => roots,
            Err(e) => {
                self.end_all()?;
                return Err(e);
            }
        };
        let mut done = Done {
            statement: "COMMIT",
            ..Default::default()
        };
        for (&i, root) in written.iter().zip(roots) {
            self.snails[i].root = root;
        }
        if let Some(t) = temp {
            if self.snails[t].begun.is_some() {
                self.snails[t].execute("COMMIT")?;
            }
        }
        self.begun = false;
        self.session.end(true);
        for (i, s) in self.snails.iter_mut().enumerate() {
            if Some(i) == temp {
                continue;
            }
            s.begun = None;
            s.abandon()?;
        }
        given?;
        done.generation = self.snails[written[0]].generation();
        Ok(done)
    }

    /// The commit across snails, at every root's turn: each snail's pages; each other snail's new
    /// root as a pending copy; the deciding snail's root, naming the others'; then each of theirs.
    fn land(
        &mut self,
        written: &[usize],
        names: &[String],
        writers: &mut [Option<Writer>],
    ) -> Result<Vec<Root>> {
        let d = written[0];
        let mut roots: Vec<Root> = Vec::with_capacity(written.len());
        let mut bytes: Vec<Vec<u8>> = Vec::with_capacity(written.len());
        // Each root it writes drops what it decided before where every snail that decision named has
        // written its root since.
        let landed_in = |s: &Snails, i: usize| -> Result<Vec<u64>> {
            let mut landed = Vec::new();
            for old in &s.snails[i].reader.peek_root()?.decided {
                if s.landed(old)? {
                    landed.push(old.at);
                }
            }
            Ok(landed)
        };
        // Each snail's root goes into the copies around the one its parent lies in: a pending
        // copy, and the deciding root, into the other; another snail's root, once decided, over its
        // parent, never over its pending copy.
        let mut parents: Vec<u64> = Vec::with_capacity(written.len());
        for &i in &written[1..] {
            let landed = landed_in(self, i)?;
            let w = writers[i].as_mut().unwrap();
            let mut root = self.snails[i].commit_pages(w, &landed)?;
            parents.push(self.snails[i].reader.root_copy());
            bytes.push(w.prepare(&mut root)?);
            roots.push(root);
        }
        // The deciding root carries the others' roots.
        let landed = landed_in(self, d)?;
        self.snails[d].deciding = Some((
            roots
                .iter()
                .zip(&names[1..])
                .zip(&bytes)
                .map(|((r, holds), b)| Written {
                    holds: holds.clone(),
                    turn: r.turn,
                    crc: u32::from_le_bytes(b[b.len() - 4..].try_into().unwrap()),
                })
                .collect(),
            encode_carried(&bytes),
        ));
        let w = writers[d].as_mut().unwrap();
        let mut root = self.snails[d].commit_pages(w, &landed)?;
        let parent = self.snails[d].reader.root_copy();
        let at = root.turn;
        let decision = w.prepare(&mut root)?;
        // Each other snail's root, first as a pending copy beside its root.
        for (k, &i) in written[1..].iter().enumerate() {
            let mut copy = roots[k].clone();
            copy.pending = Some(Pending {
                decider: names[0].clone(),
                at,
            });
            let w = writers[i].as_mut().unwrap();
            let wrote = copy.encode().and_then(|b| w.write_copy(1 - parents[k], &b));
            if let Err(e) = wrote {
                Snails::let_go(&written[1..k + 2], &parents, writers);
                return Err(e);
            }
        }
        if self.stop == Some(StopAcross::BeforeDecision) {
            return Err(Error::new(
                "the commit across snails stopped before the deciding root",
            ));
        }
        if let Err(e) = writers[d]
            .as_mut()
            .unwrap()
            .write_copy(1 - parent, &decision)
        {
            Snails::let_go(&written[1..], &parents, writers);
            return Err(e);
        }
        if self.stop == Some(StopAcross::AfterDecision) {
            return Err(Error::new(
                "the commit across snails stopped after the deciding root",
            ));
        }
        for (k, &i) in written[1..].iter().enumerate() {
            let over = parents[k];
            let w = writers[i].as_mut().unwrap();
            if self.stop == Some(StopAcross::HalfFinal) {
                w.write_copy(over, &bytes[k][..bytes[k].len() / 2])?;
                return Err(Error::new(
                    "the commit across snails stopped halfway through a root after the deciding root",
                ));
            }
            w.write_copy(over, &bytes[k]).map_err(|e| {
                Error::new(format!(
                    "the transaction across snails is committed, and {}'s root was not \
                     written: a round across them writes it ({e})",
                    self.paths[i].display()
                ))
            })?;
        }
        let mut out = Vec::with_capacity(written.len());
        out.push(root);
        out.extend(roots);
        Ok(out)
    }

    /// Lets go of the pending copies a commit across snails wrote before its deciding root, each
    /// beside its snail's root in `parents`.
    fn let_go(of: &[usize], parents: &[u64], writers: &mut [Option<Writer>]) {
        for (k, &i) in of.iter().enumerate() {
            if let Some(w) = writers[i].as_mut() {
                let _ = w.write_copy(1 - parents[k], &[0u8; PAGE]);
            }
        }
    }
}

/// The root a decision of a snail's root, `decided` as the snail at `decided.0` among `snails`
/// holds it, carries for the snail at `holder`, whose root stands at `at`: the one it wrote for the
/// generation after, its checksum held. None where no decision names one. `holds` finds the snail
/// among them holding a table named so; `shown` names a snail in a refusal.
pub(super) fn carried_root(
    snails: &[&Snail],
    holds: &dyn Fn(&str) -> Option<usize>,
    shown: &dyn Fn(usize) -> String,
    decided: (usize, &Root),
    holder: usize,
    at: u64,
) -> Result<Option<Root>> {
    let (decider, decided) = decided;
    for d in &decided.decided {
        for (k, w) in d.roots.iter().enumerate() {
            if w.turn != at + 1 || holds(&w.holds) != Some(holder) {
                continue;
            }
            let bytes = decode_carried(&snails[decider].reader.read_extent(d.carried)?)?;
            let mut page = bytes.get(k).cloned().unwrap_or_default();
            page.resize(PAGE, 0);
            let root = Root::decode(&page).filter(|r| r.turn == w.turn);
            return match root {
                Some(r) if r.crc()? == w.crc => Ok(Some(r)),
                _ => Err(Error::new(format!(
                    "{} carries a root for {} that is not whole",
                    shown(decider),
                    shown(holder)
                ))),
            };
        }
    }
    Ok(None)
}

/// A write to a table one of whose foreign keys references a table of another snail, where the
/// round does not hold that snail: refused by name, never left unchecked.
pub(super) fn crossing_unheld(catalog: &Catalog, st: &Statement) -> Option<Error> {
    let table = match st.written() {
        Statement::Insert { table, .. }
        | Statement::Update { table, .. }
        | Statement::Set { table, .. } => *table,
        _ => return None,
    };
    let t = catalog.tables.get(table)?;
    let x = t.crossing.iter().find(|x| {
        let schema = crate::path::parts(&crate::path::keyed(&x.parent)).0.to_string();
        !crate::ddl::is_beside(&schema)
    })?;
    Some(Error::new(format!(
        "a write to {} is refused: its foreign key {} references {}, of a snail this round does not \
         hold",
        t.name, x.name, x.parent
    )))
}

/// A snail's wrappers, servers and user mappings gathered into a round's catalog, each by the
/// OID its file gives it, and what it is on, in the range its snail is shown in.
fn own_beside(into: &mut Catalog, c: &Catalog, range: u32) {
    use crate::catalog::{Mapping, Server, Wrapper};
    use crate::oids::Object as O;
    let shown = |o: O| c.oids.of(&o).map(|n| crate::oids::shown(n, range));
    for w in &c.wrappers {
        let oid = shown(O::Wrapper(w.name.clone()));
        into.wrappers.push(Wrapper { oid, ..w.clone() });
    }
    for s in &c.servers {
        let (oid, on) = (shown(O::Server(s.name.clone())), shown(O::Wrapper(s.wrapper.clone())));
        into.servers.push(Server { oid, on, ..s.clone() });
    }
    for m in &c.mappings {
        let user = crate::ddl::servers::role_name(m.user, c.release);
        let (oid, on) = (shown(O::Mapping(m.server.clone(), user)), shown(O::Server(m.server.clone())));
        into.mappings.push(Mapping { oid, on, ..m.clone() });
    }
    // A publication reaches only its own snail's tables.
    let within: Vec<String> = c.tables.iter().map(|t| crate::oids::full(&t.name)).collect();
    for p in &c.publications {
        let oid = shown(O::Publication(p.name.clone()));
        let tables = p.tables.iter().map(|t| O::PublicationRel(p.name.clone(), t.table.clone()));
        let schemas = p.schemas.iter().map(|s| O::PublicationNamespace(p.name.clone(), s.clone()));
        let rows = tables.chain(schemas).map(|o| shown(o).unwrap_or(0)).collect();
        into.publications.push(crate::catalog::Publication {
            oid,
            rows: Some(rows),
            within: Some(within.clone()),
            ..p.clone()
        });
    }
}

/// Each view and function a snail made beside others, standing in where its snail is read alone,
/// read over the round's every snail: taken where what it names is all here.
fn made_beside(catalog: &mut Catalog) {
    let whole = catalog.clone();
    for v in catalog.views.iter_mut().filter(|v| v.elsewhere.is_some()) {
        let read = super::image::parse_sql(&v.query).ok().and_then(|mut s| s.pop());
        if let Some(sqlparser::ast::Statement::Query(q)) = read {
            if super::view_columns(&whole, &crate::grammar::query(&q)).is_ok() {
                v.elsewhere = None;
            }
        }
    }
    let relations = super::own::relations_of(&whole);
    let functions: Vec<_> = whole.functions.iter().filter(|f| f.elsewhere.is_none()).cloned().collect();
    for f in catalog.functions.iter_mut().filter(|f| f.elsewhere.is_some()) {
        let mut taken = f.clone();
        taken.elsewhere = None;
        let typed = super::own::body_type(&functions, &taken, whole.release, &relations, None, || {
            whole.clone()
        });
        if typed.is_ok() {
            f.elsewhere = None;
        }
    }
}

thread_local! {
    /// The writers across several snails lent to the readings beside them, each with the tab its
    /// reading reads on.
    static LENT: RefCell<Vec<(usize, std::rc::Rc<RefCell<Snails>>)>> =
        const { RefCell::new(Vec::new()) };
}

/// Writers across several snails lent to the reading beside them while it stands.
struct LentAcross(Option<std::rc::Rc<RefCell<Snails>>>);

impl LentAcross {
    fn of(writers: Snails) -> LentAcross {
        let w = std::rc::Rc::new(RefCell::new(writers));
        let tab = super::own::writing::tabs();
        LENT.with(|l| l.borrow_mut().push((tab, w.clone())));
        LentAcross(Some(w))
    }

    /// The writers, given back once the reading ends.
    fn back(mut self) -> Snails {
        LENT.with(|l| l.borrow_mut().pop());
        let w = self.0.take().expect("writers lent");
        match std::rc::Rc::try_unwrap(w) {
            Ok(w) => w.into_inner(),
            Err(_) => unreachable!("writers given back while a call holds them"),
        }
    }
}

impl Drop for LentAcross {
    fn drop(&mut self) {
        if self.0.is_some() {
            LENT.with(|l| l.borrow_mut().pop());
        }
    }
}

/// The writers across several snails lent to the reading on the innermost tab, where they are.
pub(super) fn lent_across() -> Option<std::rc::Rc<RefCell<Snails>>> {
    let tab = super::own::writing::tabs();
    LENT.with(|l| l.borrow().last().filter(|(at, _)| *at == tab).map(|(_, w)| w.clone()))
}

/// Each snail's own catalog marks the others' schemas standing, as the round's catalog does, so
/// that a statement one snail runs alone finds them standing as one database holding them would.
fn marked_beside(snails: &mut [Snail]) {
    let schemas: Vec<String> = snails.iter().map(|s| s.catalog.schema()).collect();
    for (i, s) in snails.iter_mut().enumerate() {
        s.catalog.beside = (0..schemas.len())
            .filter(|&j| j != i)
            .map(|j| schemas[j].clone())
            .collect();
    }
}

/// Each foreign key a snail holds on another snail's table, where the round holds both, among the
/// table's foreign keys as one on the file's own: the parent's key it references found as its
/// snail made it, the primary key where it names no columns, else the first unique key on them.
/// The catalog answers it so; its check stays the round's (`crossings_checked`).
fn crossings_joined(catalog: &mut Catalog) {
    use crate::catalog::{Action, ForeignKey};
    let mut joined = Vec::new();
    for (ci, child) in catalog.tables.iter().enumerate() {
        for x in &child.crossing {
            let Some(parent) = catalog.table(&crate::path::keyed(&x.parent)) else {
                continue;
            };
            let wanted: Option<Vec<usize>> = match &x.parent_columns {
                Some(names) => names
                    .iter()
                    .map(|n| parent.columns.iter().position(|c| c.name == *n))
                    .collect(),
                None => None,
            };
            let key = parent.orders.iter().find(|o| {
                let on: Vec<usize> = o.levels.iter().map(|l| l.column()).collect();
                let unique = o.predicate.is_none() && o.exclusion.is_none();
                match &wanted {
                    None => o.constraint.as_ref().is_some_and(|k| k.primary),
                    Some(w) => {
                        let (mut a, mut b) = (on.clone(), w.clone());
                        a.sort_unstable();
                        b.sort_unstable();
                        unique && o.unique && a == b
                    }
                }
            });
            let Some(key) = key else {
                continue;
            };
            let parent_columns = wanted.unwrap_or_else(|| key.levels.iter().map(|l| l.column()).collect());
            joined.push((
                ci,
                ForeignKey {
                    name: x.name.clone(),
                    columns: x.columns.clone(),
                    parent: parent.name.clone(),
                    parent_columns,
                    key: key.name.clone(),
                    full: x.full,
                    on_delete: Action::NoAction,
                    on_update: Action::NoAction,
                    deferrable: false,
                    deferred: false,
                    enforced: true,
                    valid: true,
                    period: false,
                    from: None,
                    taken: false,
                    cloned: false,
                },
            ));
        }
    }
    for (ci, k) in joined {
        catalog.tables[ci].foreign_keys.push(k);
    }
}

/// Whether a column holds OIDs the session shows otherwise than the file keeps them: a reg* column,
/// or `tableoid`.
fn moves_oids(table: &crate::catalog::Table, column: usize) -> bool {
    column == crate::catalog::TABLEOID
        || table
            .columns
            .get(column)
            .is_some_and(|c| matches!(c.ty, crate::catalog::ColumnType::Reg(..)))
}

/// The key of an OID the session shows, as the file of the snail given `range` keeps it: a key
/// past every OID's as it is; one among the ranges before it, which no value of the file shows, the
/// first of the file's own past it where it bounds from below, the last before it from above.
fn kept_key(k: i128, range: u32, low: bool) -> i128 {
    let key = |oid: u32| i128::from(crate::scalars::unsigned_key(u64::from(oid), 32));
    if k < key(0) || k > key(u32::MAX) {
        return k;
    }
    let oid = crate::scalars::unsigned_of(k as i64, 32) as u32;
    match crate::oids::kept_number(oid, range) {
        Some(o) => key(o),
        None if low => key(crate::oids::FIRST),
        None => key(crate::oids::FIRST) - 1,
    }
}

/// A question on tables of the snails a session holds, as each snail's file keeps their OIDs: each
/// condition on a reg* column held to the numbers the file of the side's snail keeps. `range` gives
/// each side's snail's range.
pub(super) fn kept_conditions(
    q: &mut question::Question,
    tables: &[&crate::catalog::Table],
    range: &dyn Fn(usize) -> u32,
) {
    for (side, s) in q.sides.iter_mut().enumerate() {
        let r = range(side);
        if r == 0 {
            continue;
        }
        for c in &mut s.conds {
            let crate::catalog::Shape::Column(col) = c.shape else {
                continue;
            };
            if !moves_oids(tables[side], col) {
                continue;
            }
            c.kept = question::Interval {
                lo: kept_key(c.kept.lo, r, true),
                hi: kept_key(c.kept.hi, r, false),
            };
            c.except = c
                .except
                .iter()
                .filter(|&&k| kept_key(k, r, true) <= kept_key(k, r, false))
                .map(|&k| kept_key(k, r, true))
                .collect();
            for g in &mut c.gaps {
                *g = question::Interval {
                    lo: kept_key(g.lo, r, true),
                    hi: kept_key(g.hi, r, false),
                };
            }
        }
    }
}

/// Rows read from the snails a session holds, as the session shows their OIDs: each answer column
/// of a reg* column or `tableoid` moved into the range of its side's snail.
pub(super) fn shown_rows(
    rows: &mut [Vec<super::pipeline::Value>],
    q: &question::Question,
    tables: &[&crate::catalog::Table],
    range: &dyn Fn(usize) -> u32,
) {
    use question::{Item, Select};
    let columns: Vec<Option<question::Col>> = match &q.select {
        Select::Rows(keys) => keys.iter().map(|(_, k)| Some(k.col())).collect(),
        Select::Groups { items, .. } => items
            .iter()
            .map(|(_, i)| match i {
                Item::Key(k) => Some(k.col()),
                Item::Least(c) | Item::Greatest(c) => Some(*c),
                _ => None,
            })
            .collect(),
    };
    let moved: Vec<(usize, u32)> = columns
        .iter()
        .enumerate()
        .filter_map(|(i, col)| {
            let col = (*col)?;
            let r = range(col.side);
            (r != 0 && moves_oids(tables[col.side], col.column)).then_some((i, r))
        })
        .collect();
    if moved.is_empty() {
        return;
    }
    for row in rows {
        for &(i, r) in &moved {
            if let Some(super::pipeline::Value::Scalar(_, k)) = row.get_mut(i) {
                let oid = crate::scalars::unsigned_of(*k, 32) as u32;
                *k = crate::scalars::unsigned_key(u64::from(crate::oids::shown(oid, r)), 32);
            }
        }
    }
}

/// An answer one snail made alone, as its session shows its OIDs: each reg* column's values in the
/// range given that snail.
fn shown_answer(batch: RecordBatch, range: u32) -> Result<RecordBatch> {
    use arrow::array::{Array, UInt32Array};
    if range == 0 {
        return Ok(batch);
    }
    let mut columns = batch.columns().to_vec();
    for (i, f) in batch.schema().fields().iter().enumerate() {
        if !matches!(crate::scalars::field_scalar(f), Some(crate::catalog::ColumnType::Reg(..))) {
            continue;
        }
        let Some(a) = columns[i].as_any().downcast_ref::<UInt32Array>() else {
            continue;
        };
        let moved: UInt32Array = a.iter().map(|v| v.map(|o| crate::oids::shown(o, range))).collect();
        columns[i] = std::sync::Arc::new(moved);
    }
    RecordBatch::try_new(batch.schema(), columns).map_err(|e| Error::new(e.to_string()))
}

/// SET CONSTRAINTS of the names given, each part of each quoted, deferred or immediate.
fn set_constraints(names: &[String], deferred: bool) -> String {
    let quoted: Vec<String> = names
        .iter()
        .map(|n| {
            n.split('.')
                .map(|p| format!("\"{}\"", p.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(".")
        })
        .collect();
    let mode = if deferred { "DEFERRED" } else { "IMMEDIATE" };
    format!("SET CONSTRAINTS {} {mode}", quoted.join(", "))
}


impl Snails {
    /// Where the session's TEMP snail stands among them, where its first CREATE TEMP made one.
    fn temp_at(&self) -> Option<usize> {
        self.temp.as_ref().map(|_| self.snails.len() - 1)
    }

    /// The pages the session's TEMP file took as it was made, handed once, to the statement or the
    /// question that made it.
    fn temp_made_pages(&mut self) -> u64 {
        self.temp.as_mut().map_or(0, |t| std::mem::take(&mut t.made_pages))
    }

    /// The session's TEMP schema held while a statement runs, where it has one.
    fn temp_held(&self) -> crate::path::Temp {
        crate::path::temp_held(self.temp.as_ref().map(|t| t.schema.as_str()))
    }

    /// One snail opened alone as a session across snails, which its TEMP snail joins.
    fn of_one(snail: Snail, path: &Path, writing: bool) -> Snails {
        let catalog = snail.catalog.clone();
        let at = (0..catalog.tables.len()).map(|t| (0, t)).collect();
        Snails {
            snails: vec![snail],
            paths: vec![path.to_path_buf()],
            catalog,
            at,
            ranges: vec![0],
            begun: false,
            aborted: false,
            written: Vec::new(),
            savepoints: Vec::new(),
            session: Default::default(),
            stop: None,
            between: None,
            writing,
            functions: Default::default(),
            temp: None,
        }
    }

    /// The session's TEMP snail made and joined to them, the last of them: its rounds in the room
    /// theirs share, its session's settings and handed functions theirs; in a transaction begun,
    /// begun with it, at each savepoint the transaction holds.
    fn temp_made(&mut self) -> Result<()> {
        let (temp, snail, _) = super::temp::made(self.snails[0].release())?;
        self.temp_joined(temp, snail)
    }

    fn temp_joined(&mut self, temp: super::temp::Temp, mut snail: Snail) -> Result<()> {
        let _temp = crate::path::temp_held(Some(&temp.schema));
        let first = &self.snails[0];
        snail.reader.hold_rounds_in(first.reader.room());
        snail.session.settings = first.session.settings.clone();
        snail.functions = self.functions.clone();
        snail.clock = first.clock;
        if self.begun {
            let mut modes = first.levels.chained();
            modes.read_only = Some(false);
            snail.execute(&super::statement::begin_text(modes))?;
            snail.clock.0 = first.clock.0;
            for (name, ..) in &self.savepoints {
                snail.execute(&format!("SAVEPOINT \"{}\"", name.replace('"', "\"\"")))?;
            }
        }
        self.paths.push(std::path::PathBuf::from(format!(
            "the session's TEMP file of {}",
            temp.schema
        )));
        self.ranges.push(crate::oids::TOP);
        self.snails.push(snail);
        self.temp = Some(temp);
        self.merged_again()
    }

    /// Each TEMP table's ON COMMIT, as its transaction commits: DELETE ROWS empties it and DROP drops
    /// it, with what depends on it, quietly; only where the transaction wrote the TEMP snail.
    fn on_commit(&mut self) -> Result<()> {
        let (Some(t), Some(temp)) = (self.temp_at(), self.temp.as_ref()) else {
            return Ok(());
        };
        let held = &self.snails[t].catalog;
        let actions: Vec<(String, super::temp::OnCommit)> = temp
            .on_commit
            .iter()
            .filter(|(k, _)| held.tables.iter().any(|x| x.declared() && x.name == **k))
            .map(|(k, a)| (k.clone(), *a))
            .collect();
        for (key, action) in actions {
            let name = crate::path::spelled(&key);
            let sql = match action {
                super::temp::OnCommit::DeleteRows => format!("TRUNCATE {name}"),
                super::temp::OnCommit::Drop => format!("DROP TABLE {name} CASCADE"),
            };
            self.snails[t].execute(&sql)?;
        }
        if actions_dropped(&self.temp) {
            self.merged_again()?;
        }
        Ok(())
    }
}


impl Snails {
    /// A statement as `execute` runs it, its parameters, `$1` and on, written into its text as
    /// quoted literals: a session opened alone and run across its TEMP snail.
    pub(super) fn execute_given(&mut self, sql: &str, params: &[Option<String>]) -> Result<Done> {
        match params.is_empty() {
            true => self.execute(sql),
            false => {
                let text = super::statement::with_params(sql, params)?;
                self.execute(&text)
            }
        }
    }

    /// Whether a statement writes the session's TEMP snail alone: one making a TEMP object, a write
    /// of a TEMP table's rows, or a declaration on the TEMP snail's objects.
    fn temp_alone(&self, sql: &str) -> bool {
        let Some(t) = self.temp_at() else {
            return false;
        };
        let into = super::temp::selected_into(sql);
        let text = into.as_deref().unwrap_or(sql);
        let schema = &self.temp.as_ref().expect("a TEMP snail").schema;
        if matches!(super::temp::declared(text, schema), Ok(Some(_))) {
            return true;
        }
        if matches!(super::temp::discarded(sql), Some(Ok(super::temp::Discard::Temp))) {
            return true;
        }
        if crate::ddl::declares(sql).is_some() {
            return self.declared_on(sql).is_ok_and(|i| i == t);
        }
        match statement::parse(&self.catalog, sql) {
            Ok(st) => match st.written() {
                Statement::Insert { table, .. }
                | Statement::Update { table, .. }
                | Statement::Delete { table, .. }
                | Statement::Set { table, .. } => self.at[*table].0 == t,
                Statement::Truncate { tables, .. } => tables.iter().all(|&x| self.at[x].0 == t),
                Statement::Writes { .. } => self.snails_named(sql).is_ok_and(|n| n == [t]),
                _ => false,
            },
            Err(_) => false,
        }
    }

    /// One statement on the `i`th snail alone with every other lent it, so that the questions it
    /// asks read their tables beside its own: the session's prepared statements lent it too; in a
    /// transaction, one that fails fails the transaction on every snail.
    fn run_lent(&mut self, i: usize, sql: &str) -> Result<Done> {
        let mut others = std::mem::take(&mut self.snails);
        let mut me = others.remove(i);
        me.lent = Some(Box::new(super::Lent {
            others,
            place: i,
            at: self.at.clone(),
            catalog: self.catalog.clone(),
            ranges: self.ranges.clone(),
        }));
        let own = std::mem::replace(&mut me.session.prepared, self.session.prepared.clone());
        let done = me.execute(sql);
        me.session.prepared = own;
        let lent = me.lent.take().expect("the snails it was lent");
        let mut snails = lent.others;
        snails.insert(i, me);
        self.snails = snails;
        if done.is_err() && self.begun {
            self.failed()?;
        }
        done
    }

    /// A TEMP relation made on the TEMP snail: a table its question makes read beside every other
    /// snail, any other declared there as a declaration across them is; its ON COMMIT kept for its
    /// transaction's end, and what PostgreSQL warns of first.
    fn temp_declared(&mut self, mut d: super::temp::Declared) -> Result<Done> {
        let t = self.temp_at().expect("a TEMP snail");
        let begun = self.begun;
        if self.snails[0].levels.read_only(begun) {
            if begun {
                self.failed()?;
            }
            let what = crate::ddl::declares(&d.text).unwrap_or("CREATE TABLE");
            return Err(Error::coded(
                "25006",
                format!("cannot execute {what} in a read-only transaction"),
            ));
        }
        // A LIKE of a table of another of the session's snails written out from that snail's DDL,
        // what else it copies declared on the TEMP snail once the table is made.
        let mut after = Vec::new();
        if d.text.to_ascii_uppercase().contains("LIKE") {
            for j in (0..self.snails.len()).filter(|&j| j != t) {
                let (own, temp) = (&self.snails[j].catalog, &self.snails[t].catalog);
                if let Some((text, then)) = crate::ddl::temp_liked(own, temp, &d.text)? {
                    d.text = text;
                    after = then;
                    break;
                }
            }
        }
        let made = super::made::read(&d.text)?.is_some();
        let mut done = match made {
            true => {
                self.one_snapshot()?;
                let done = self.run_lent(t, &d.text)?;
                if self.begun && !self.written.contains(&t) {
                    self.written.push(t);
                }
                self.merged_again()?;
                done
            }
            false => self.declare_across(&d.text)?,
        };
        for statement in after {
            let more = self.declare_across(&statement)?;
            done.notices.extend(more.notices);
        }
        let skipped = done.notices.iter().any(|n| n.ends_with("already exists, skipping"));
        if let (Some(temp), false) = (self.temp.as_mut(), skipped) {
            match d.on_commit {
                Some(a) => temp.on_commit.insert(d.key, a),
                None => temp.on_commit.remove(&d.key),
            };
        }
        done.notices.splice(0..0, d.notices);
        Ok(done)
    }

    /// DISCARD: TEMP drops every object of the session's TEMP snail, in its transaction; SEQUENCES
    /// forgets what each snail's sequences handed the session; PLANS has none to forget; ALL, outside
    /// a transaction, closes every cursor, resets every setting, deallocates every prepared
    /// statement, and does SEQUENCES' and TEMP's work.
    fn discarded(&mut self, d: Result<super::temp::Discard>) -> Result<Done> {
        use super::temp::Discard;
        let d = d?;
        if d == Discard::All && self.begun {
            return Err(Error::coded(
                "25001",
                "DISCARD ALL cannot run inside a transaction block",
            ));
        }
        if matches!(d, Discard::All) {
            super::cursor::close(&mut self.session.cursors, None)?;
            super::prepared::deallocate(std::rc::Rc::make_mut(&mut self.session.prepared), None)?;
            for s in &mut self.snails {
                s.session.settings.reset_all(false);
                s.levels.reset_session();
            }
        }
        if matches!(d, Discard::All | Discard::Sequences) {
            for s in &mut self.snails {
                s.sequences_discarded();
            }
        }
        if matches!(d, Discard::All | Discard::Temp) {
            if let Some(t) = self.temp_at() {
                for drop in super::temp::dropped_all(&self.snails[t].catalog) {
                    self.run(t, &drop)?;
                }
                if let Some(temp) = self.temp.as_mut() {
                    temp.on_commit.clear();
                }
                if self.begun && !self.written.contains(&t) {
                    self.written.push(t);
                }
                self.merged_again()?;
            }
        }
        Ok(Done {
            statement: d.tag(),
            ..Default::default()
        })
    }
}


impl Snails {
    /// Whether a relation or a sequence a name finds along the session's path lies in its TEMP
    /// snail.
    fn names_temp(&self, name: &str) -> bool {
        if self.temp.is_none() {
            return false;
        }
        let temp = |k: &str| crate::path::is_temp(crate::path::parts(k).0);
        if let Some(p) = self.catalog.table_place(name) {
            return temp(&self.catalog.tables[p].name);
        }
        if let Some(s) = self.catalog.sequence_named(name) {
            return temp(&s.name);
        }
        crate::path::found(
            name,
            |s| self.catalog.schema_stands(s),
            |k| self.catalog.views.iter().any(|v| v.name == k),
            |_| false,
        )
        .and_then(crate::path::Found::own)
        .is_some_and(|k| temp(&k))
    }

    /// Whether a CREATE MATERIALIZED VIEW's question names a TEMP relation, which PostgreSQL
    /// refuses.
    fn materialized_over_temp(&self, sql: &str) -> bool {
        let head: String = sql.trim_start().chars().take(6).collect();
        if !head.eq_ignore_ascii_case("create") {
            return false;
        }
        let Ok(parsed) = super::image::parse_sql(sql) else {
            return false;
        };
        let [sqlparser::ast::Statement::CreateView(v)] = parsed.as_slice() else {
            return false;
        };
        let mut temp = false;
        let _ = sqlparser::ast::visit_relations(&v.query, |n| {
            temp |= self.names_temp(&crate::catalog::object_name(n));
            std::ops::ControlFlow::<()>::Continue(())
        });
        v.materialized && temp
    }

    /// A CREATE VIEW naming a TEMP relation, not itself TEMP, written as the CREATE TEMP VIEW
    /// PostgreSQL makes of it, and the NOTICE it gives.
    fn view_made_temp(&self, sql: &str) -> Option<(String, String)> {
        let head: String = sql.trim_start().chars().take(6).collect();
        if !head.eq_ignore_ascii_case("create") {
            return None;
        }
        let parsed = super::image::parse_sql(sql).ok()?;
        let [sqlparser::ast::Statement::CreateView(v)] = parsed.as_slice() else {
            return None;
        };
        if v.temporary || v.materialized {
            return None;
        }
        let mut temp = false;
        let _ = sqlparser::ast::visit_relations(&v.query, |n| {
            temp |= self.names_temp(&crate::catalog::object_name(n));
            std::ops::ControlFlow::<()>::Continue(())
        });
        if !temp {
            return None;
        }
        let tokens = super::statement::spans(sql).ok()?;
        let at = tokens.iter().find(|(t, _, _)| {
            matches!(t, sqlparser::tokenizer::Token::Word(w) if w.quote_style.is_none()
                && (w.value.eq_ignore_ascii_case("view") || w.value.eq_ignore_ascii_case("recursive")))
        })?;
        let name = crate::catalog::object_name(&v.name);
        let last = name.rsplit('.').next().unwrap_or(&name).to_string();
        Some((
            format!("{}TEMP {}", &sql[..at.1], &sql[at.1..]),
            format!("NOTICE:  view \"{last}\" will be a temporary view"),
        ))
    }

    /// A foreign key between a TEMP table and another snail's table refused as PostgreSQL refuses
    /// one: `on_temp` where the table it is declared on is TEMP.
    fn references_refused(&self, sql: &str, on_temp: bool) -> Result<()> {
        use sqlparser::tokenizer::Token;
        let Ok(tokens) = super::statement::spans(sql) else {
            return Ok(());
        };
        let w: Vec<&Token> = tokens
            .iter()
            .map(|(t, _, _)| t)
            .filter(|t| !matches!(t, Token::Whitespace(_)))
            .collect();
        let word = |t: Option<&&Token>| match t {
            Some(Token::Word(x)) => Some(match x.quote_style {
                Some(_) => x.value.clone(),
                None => x.value.to_lowercase(),
            }),
            _ => None,
        };
        for k in 0..w.len() {
            let Some(Token::Word(x)) = w.get(k) else {
                continue;
            };
            if x.quote_style.is_some() || !x.value.eq_ignore_ascii_case("references") {
                continue;
            }
            let Some(first) = word(w.get(k + 1)) else {
                continue;
            };
            let name = match (w.get(k + 2), word(w.get(k + 3))) {
                (Some(Token::Period), Some(second)) => format!("{first}.{second}"),
                _ => first,
            };
            if self.catalog.table_place(&name).is_none() || self.names_temp(&name) == on_temp {
                continue;
            }
            return Err(Error::coded(
                "42P16",
                match on_temp {
                    true => "constraints on temporary tables may reference only temporary tables",
                    false => "constraints on permanent tables may reference only permanent tables",
                },
            ));
        }
        Ok(())
    }

    /// A declaration on a snail's own file naming a TEMP object refused by name: a sequence a
    /// DEFAULT or a CHECK draws by its name, or a relation a function's body in SQL's own words
    /// reads. The file would have to record which session's object it names.
    fn temp_named_refused(&self, sql: &str) -> Result<()> {
        let (kind, object) = match sqlparser::tokenizer::Tokenizer::new(
            &sqlparser::dialect::PostgreSqlDialect {},
            sql,
        )
        .tokenize()
        {
            Ok(tokens) => crate::ddl::head(&tokens),
            Err(_) => return Ok(()),
        };
        use sqlparser::tokenizer::Token;
        let mut named: Vec<String> = Vec::new();
        // A sequence a literal names where it is drawn, or cast to regclass.
        if let Ok(tokens) = super::statement::spans(sql) {
            let w: Vec<&Token> = tokens
                .iter()
                .map(|(t, _, _)| t)
                .filter(|t| !matches!(t, Token::Whitespace(_)))
                .collect();
            let word = |t: Option<&&Token>, k: &[&str]| {
                matches!(t, Some(Token::Word(x)) if k.iter().any(|k| x.value.eq_ignore_ascii_case(k)))
            };
            for (k, t) in w.iter().enumerate() {
                let Token::SingleQuotedString(s) = t else {
                    continue;
                };
                let drawn = k >= 2
                    && matches!(w[k - 1], Token::LParen)
                    && word(w.get(k - 2), &["nextval", "currval", "setval"]);
                let cast = matches!(w.get(k + 1), Some(Token::DoubleColon))
                    && word(w.get(k + 2), &["regclass"]);
                if drawn || cast {
                    named.push(s.clone());
                }
            }
            // A table another is made LIKE.
            if kind == "CREATE TABLE" {
                for k in 1..w.len() {
                    let opens = matches!(w[k - 1], Token::LParen | Token::Comma);
                    if !opens || !word(w.get(k), &["like"]) {
                        continue;
                    }
                    let part = |at: usize| w.get(at).map(|t| t.to_string()).unwrap_or_default();
                    named.push(match w.get(k + 2) {
                        Some(Token::Period) => format!("{}.{}", part(k + 1), part(k + 3)),
                        _ => part(k + 1),
                    });
                }
            }
        }
        if kind.ends_with("FUNCTION") || kind.ends_with("PROCEDURE") {
            let bodies: Vec<String> = match crate::ddl::atomic_parts(sql) {
                Some((_, body)) => body,
                None => vec![sql.to_string()],
            };
            for b in bodies {
                if let Ok(parsed) = super::image::parse_sql(&b) {
                    let _ = sqlparser::ast::visit_relations(&parsed, |n| {
                        named.push(crate::catalog::object_name(n));
                        std::ops::ControlFlow::<()>::Continue(())
                    });
                }
            }
        }
        match named.into_iter().find(|n| self.names_temp(n)) {
            Some(n) => Err(Error::new(format!(
                "{kind} {object} is refused: it names {n}, a TEMP object of the session's, and a \
                 snail's file cannot record which session's object it names"
            ))),
            None => Ok(()),
        }
    }
}

/// Whether a TEMP table's ON COMMIT may have dropped one.
fn actions_dropped(temp: &Option<super::temp::Temp>) -> bool {
    temp.as_ref()
        .is_some_and(|t| t.on_commit.values().any(|a| *a == super::temp::OnCommit::Drop))
}

impl Snail {
    /// `f` on the session's snails: this one, opened alone, and its TEMP snail, made first where it
    /// has none. Between statements this snail holds itself; while `f` runs it stands among them,
    /// and the TEMP file opened again to read stands in its place.
    pub(super) fn across_temp<R>(&mut self, f: impl FnOnce(&mut Snails) -> Result<R>) -> Result<R> {
        if self.across.is_none() {
            let (temp, snail, stand_in) = super::temp::made(self.release())?;
            let path = self.reader.path().to_path_buf();
            let writing = self.writer.is_some();
            let me = std::mem::replace(self, stand_in);
            let mut across = Snails::of_one(me, &path, writing);
            across.functions = across.snails[0].functions.clone();
            // The session's prepared statements and cursors are theirs from now on.
            let own = &mut across.snails[0];
            across.session.prepared = std::mem::take(&mut own.session.prepared);
            across.session.cursors = std::mem::take(&mut own.session.cursors);
            across.session.cursor_count = own.session.cursor_count;
            across.begun = own.begun.is_some();
            across.aborted = own.aborted;
            across.savepoints = own
                .savepoints
                .iter()
                .map(|s| (s.name.clone(), vec![0], Vec::new()))
                .collect();
            if let Err(e) = across.temp_joined(temp, snail) {
                std::mem::swap(self, &mut across.snails[0]);
                return Err(e);
            }
            std::mem::swap(self, &mut across.snails[0]);
            self.across = Some(Box::new(across));
        }
        let mut across = self.across.take().expect("a session across its TEMP snail");
        std::mem::swap(self, &mut across.snails[0]);
        let r = f(&mut across);
        std::mem::swap(self, &mut across.snails[0]);
        self.across = Some(across);
        r
    }

    /// The session's catalog where it holds a TEMP snail beside this one: every object of both,
    /// numbered as it shows them.
    pub(super) fn session_oids(&self) -> std::sync::Arc<crate::oids::Oids> {
        match &self.across {
            Some(a) => a.catalog.oids.clone(),
            None => self.catalog.oids.clone(),
        }
    }
}

impl Snail {
    /// Reads from now on as of a pending copy of the root a round across snails found decided.
    pub(super) fn adopt(&mut self, mut root: Root) -> Result<()> {
        root.pending = None;
        self.reader.adopt(&root);
        let root = self.reader.expanded(root)?;
        if self.begun.is_some() {
            return self.in_transaction_on(root);
        }
        if self.catalog_moved(&root) {
            self.catalog = Snail::catalog(&self.reader, &root)?;
        }
        self.root = root;
        Ok(())
    }
}

impl super::explain::Runs for Snails {
    fn ask_round(&mut self, sql: &str) -> Result<(RecordBatch, Round)> {
        self.ask(sql)
    }
    fn run(&mut self, sql: &str) -> Result<Done> {
        self.execute(sql)
    }
    /// A question priced from the directory of the one snail holding every table it names.
    fn priced(&mut self, sql: &str) -> Result<super::Price> {
        match self.snails_named(sql)?.as_slice() {
            [i] => self.snails[*i].price(sql, None),
            _ => Err(Error::new(
                "a question over several snails' tables is priced only as it runs",
            )),
        }
    }
    fn columns_of(&self, table: &str) -> Option<Vec<String>> {
        self.snails
            .iter()
            .find_map(|s| super::explain::stored_columns(&s.catalog, table))
    }
}

impl Snails {
    /// Runs COPY … FROM STDIN with the rows `input` holds, as a client's COPY data hands them.
    pub fn execute_copy(&mut self, sql: &str, input: &[u8]) -> Result<Done> {
        self.session.copy_input = Some(input.to_vec());
        let done = self.execute(sql);
        self.session.copy_input = None;
        done
    }
}
