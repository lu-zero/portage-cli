//! Writing the database: an import or a sync applied in one transaction
//!
//! The caller brings the tree diff and the objects it names; nothing here knows about git
//! transport. A failure before the commit leaves the database as it was.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;

use camino::{Utf8Path, Utf8PathBuf};
use portage_atom::{Cpn, Cpv};
use std::sync::Arc;

use redb::{Database, ReadableDatabase, ReadableTable, TableError, WriteTransaction};

use super::schema::{
    Class, Codecs, DICTS, Dictionaries, EBUILDS, ECLASSES, ENTRIES, ENTRY_OIDS, KIND_BLOB,
    KIND_TREE, LINKED, LINKS, META, MODE_DIR, OBJECTS, ObjectKind, Objects, Oid, PACKAGES, PATHS,
    REFCOUNT, SYNC_LOG, TREE_SCHEMA, check_schema, db_err, in_file, is_link_loop, md5_cache_key,
    open_err, resolve, row_is_link, safe_entry_name, stored_object, tree_entries,
};

/// How many sync records the tree database keeps
const KEEP_LOG: u64 = 50;

const MODE_TREE: u16 = 0o040000;
/// A submodule: names a commit of another repository, never stored here
const MODE_GITLINK: u16 = 0o160000;
/// A symlink: its blob is the target, so what it derives comes from what it points to
const MODE_LINK: u16 = 0o120000;

/// A tree entry: its git mode and object id
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TreeItem {
    /// Git mode (`0o100644`, `0o100755`, `0o120000`, `0o040000`, …)
    pub mode: u16,
    /// The object it names
    pub oid: Oid,
}

impl TreeItem {
    fn is_tree(self) -> bool {
        self.mode == MODE_TREE
    }
}

/// A path whose entry differs between the stored tree and the new one
#[derive(Clone, Debug)]
pub struct PathChange {
    /// Repo-relative path
    pub path: String,
    /// The entry in the stored tree; `None` when added
    pub old: Option<TreeItem>,
    /// The entry in the new tree; `None` when removed
    pub new: Option<TreeItem>,
}

/// A new commit for the databases: the changes from the stored tree and the objects they need
#[derive(Debug, Default)]
pub struct TreeUpdate {
    /// The stored commit the changes were computed against; `None` for an empty database
    pub from: Option<Oid>,
    /// The new commit
    pub commit: Oid,
    /// Its root tree
    pub tree: Oid,
    /// Its committer time, as recorded in `meta`
    pub commit_time: String,
    /// Where it was fetched from
    pub remote: String,
    /// Who signed it, when the signature was checked
    pub signer: Option<String>,
    /// Every entry that differs, directories included, as a tree diff reports them
    pub changes: Vec<PathChange>,
    /// The commit, its tree and every object the changes name that the database may lack
    pub objects: HashMap<Oid, (ObjectKind, Vec<u8>)>,
}

/// What an update changed
#[derive(Debug, Default)]
pub struct UpdateSummary {
    /// Files added
    pub files_added: usize,
    /// Files whose content or mode changed
    pub files_modified: usize,
    /// Files removed
    pub files_removed: usize,
    /// Objects stored
    pub objects_written: usize,
    /// Objects no tree entry names any more, dropped
    pub objects_deleted: usize,
    /// Packages that gained their first ebuild
    pub packages_added: Vec<Cpn>,
    /// Packages that lost their last ebuild
    pub packages_removed: Vec<Cpn>,
    /// Ebuilds added
    pub versions_added: Vec<Cpv>,
    /// Ebuilds removed
    pub versions_removed: Vec<Cpv>,
    /// Ebuilds whose text changed
    pub versions_modified: Vec<Cpv>,
    /// md5-cache entries written
    pub cache_written: usize,
    /// md5-cache entries removed
    pub cache_removed: usize,
}

/// What a changed path means for the derived tables
enum Derived<'p> {
    Ebuild(Cpv),
    Eclass(&'p str),
    Other,
}

fn derived(path: &str) -> Derived<'_> {
    if let Some(name) = path
        .strip_prefix("eclass/")
        .and_then(|rest| rest.strip_suffix(".eclass"))
        .filter(|name| !name.contains('/'))
    {
        return Derived::Eclass(name);
    }
    ebuild_cpv(path).map_or(Derived::Other, Derived::Ebuild)
}

/// The cpv of `cat/pn/pf.ebuild`, when `pf` names a version of `pn`
fn ebuild_cpv(path: &str) -> Option<Cpv> {
    let mut parts = path.split('/');
    let (cat, pn, file) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let pf = file.strip_suffix(".ebuild")?;
    let cpv = Cpv::parse(&format!("{cat}/{pf}")).ok()?;
    (cpv.cpn.package.as_str() == pn).then_some(cpv)
}

/// The `ebuilds` table key of `cpv`: `cat/PF`
fn ebuild_key(cpv: &Cpv) -> String {
    format!("{}/{}-{}", cpv.cpn.category, cpv.cpn.package, cpv.version)
}

/// Whether `item` at `path` is an md5-cache entry blob, which `entries` holds instead of `objects`
fn is_entry(path: &str, item: TreeItem) -> bool {
    !matches!(item.mode, MODE_LINK | MODE_TREE | MODE_GITLINK) && md5_cache_key(path).is_some()
}

/// The objects of the database, read by the caller to compute its diff
pub struct ObjectReader {
    objects: Option<Objects>,
}

impl ObjectReader {
    /// The object `oid`; `None` when it is not stored
    pub fn get(&self, oid: &Oid) -> io::Result<Option<(ObjectKind, Vec<u8>)>> {
        let Some(objects) = &self.objects else {
            return Ok(None);
        };
        let Some((kind, body)) = objects.get(oid)? else {
            return Ok(None);
        };
        Ok(Some((ObjectKind::from_byte(kind)?, body)))
    }
}

/// The database of a repository, open for writing
pub struct TreeWriter {
    db: Database,
    file: Utf8PathBuf,
}

impl TreeWriter {
    /// Open the databases of the repository at `location`; `None` when it has none yet
    pub fn open(location: &Utf8Path) -> io::Result<Option<Self>> {
        let file = super::tree_file(location);
        if !file.is_file() {
            return Ok(None);
        }
        let db = Database::open(&file).map_err(|e| in_file(&file, open_err(e, "another em")))?;
        check_schema(&db.begin_read().map_err(db_err)?, TREE_SCHEMA)
            .map_err(|e| db_err(format!("{file}: {e}")))?;
        remove_staged(&file);
        Ok(Some(TreeWriter { db, file }))
    }

    /// Create the database of the repository at `location` from `update`, which must start from
    /// nothing: written under a staging name and renamed into place whole, so a failed import
    /// leaves no database behind
    ///
    /// Holds a lock on the parent directory throughout, since each import clears the staging name
    /// first, and refuses a database another import published meanwhile.
    pub fn import(location: &Utf8Path, update: TreeUpdate) -> io::Result<UpdateSummary> {
        let file = super::tree_file(location);
        let _turn = import_turn(&file)?;
        if file.symlink_metadata().is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{location}.redb was imported meanwhile; sync again to update it"),
            ));
        }
        let (staged, summary) = stage(&file, update, None)?;
        publish(&staged, &file)?;
        Ok(summary)
    }

    /// Whether the file has grown well past the data it holds: a sync copies pages all over the
    /// file and splits leaves, which `compact` cannot merge back
    pub fn wants_rewrite(&self) -> io::Result<bool> {
        let txn = self.db.begin_write().map_err(db_err)?;
        let stats = txn.stats().map_err(db_err)?;
        txn.abort().map_err(db_err)?;
        let live = stats.stored_bytes() + stats.metadata_bytes();
        // A fresh import is ~1.25 times its data: large objects round up to whole pages.
        Ok(std::fs::metadata(&self.file)?.len() > live * 3 / 2)
    }

    /// Write the stored commit again into a fresh file, as an import writes it: dense, in key
    /// order, with dictionaries trained on the tree as it is now; the sync log is kept
    pub fn rewrite(self) -> io::Result<()> {
        // Rewritten where it is, so a symlink to it stays one.
        let file = std::fs::canonicalize(&self.file)?;
        let file =
            Utf8PathBuf::from_path_buf(file).map_err(|p| db_err(format!("{p:?}: not UTF-8")))?;
        let _turn = import_turn(&file)?;
        let update = self.stored_update()?;
        let log = self.sync_log()?;
        let (staged, _) = stage(&file, update, Some(&log))?;
        std::fs::set_permissions(&staged, std::fs::metadata(&file)?.permissions())?;
        // Still open here, so no reader starts on the old file meanwhile.
        publish(&staged, &file)
    }

    /// The stored commit as an update from nothing: every entry of its tree and every object
    fn stored_update(&self) -> io::Result<TreeUpdate> {
        let txn = self.db.begin_read().map_err(db_err)?;
        let meta = txn.open_table(META).map_err(db_err)?;
        let text = |key: &str| -> io::Result<String> {
            let value = meta.get(key).map_err(db_err)?;
            let value = value.ok_or_else(|| db_err(format!("no {key} recorded")))?;
            String::from_utf8(value.value().to_vec()).map_err(db_err)
        };
        let oid = |key: &str| -> io::Result<Oid> {
            let mut oid = [0u8; 20];
            hex::decode_to_slice(text(key)?, &mut oid).map_err(db_err)?;
            Ok(oid)
        };
        let codecs = Arc::new(Codecs::load(
            &txn.open_table(DICTS).map_err(db_err)?,
            false,
        )?);
        let stored = Objects::open(&txn, &codecs)?;
        let mut update = TreeUpdate {
            from: None,
            commit: oid("head")?,
            tree: oid("tree")?,
            commit_time: text("commit_time")?,
            remote: text("remote")?,
            signer: self.last_signer()?,
            ..TreeUpdate::default()
        };
        let take = |oid: &Oid, objects: &mut HashMap<Oid, (ObjectKind, Vec<u8>)>| {
            if objects.contains_key(oid) {
                return Ok(());
            }
            let (kind, body) = stored
                .get(oid)?
                .ok_or_else(|| db_err(format!("object {} missing", hex::encode(oid))))?;
            objects.insert(*oid, (ObjectKind::from_byte(kind)?, body));
            Ok::<_, io::Error>(())
        };
        take(&update.commit, &mut update.objects)?;
        let mut pending = vec![(String::new(), update.tree)];
        while let Some((dir, tree)) = pending.pop() {
            take(&tree, &mut update.objects)?;
            let Some((_, body)) = update.objects.get(&tree) else {
                continue;
            };
            let mut children = Vec::new();
            for e in tree_entries(body) {
                let name = std::str::from_utf8(e.name).map_err(db_err)?;
                let mode = std::str::from_utf8(e.mode).ok();
                let mode = mode.and_then(|m| u16::from_str_radix(m, 8).ok());
                let mode = mode.ok_or_else(|| db_err(format!("{dir}/{name}: bad mode")))?;
                let path = if dir.is_empty() {
                    name.to_string()
                } else {
                    format!("{dir}/{name}")
                };
                children.push((path, TreeItem { mode, oid: *e.oid }));
            }
            for (path, item) in children {
                match item.mode {
                    MODE_TREE => pending.push((path.clone(), item.oid)),
                    MODE_GITLINK => {}
                    _ => take(&item.oid, &mut update.objects)?,
                }
                update.changes.push(PathChange {
                    path,
                    old: None,
                    new: Some(item),
                });
            }
        }
        Ok(update)
    }

    /// Every `sync_log` record, by sequence number
    fn sync_log(&self) -> io::Result<Vec<(u64, Vec<u8>)>> {
        let txn = self.db.begin_read().map_err(db_err)?;
        let log = txn.open_table(SYNC_LOG).map_err(db_err)?;
        let mut out = Vec::new();
        for row in log.iter().map_err(db_err)? {
            let (seq, record) = row.map_err(db_err)?;
            out.push((seq.value(), record.value().to_vec()));
        }
        Ok(out)
    }

    /// Who signed the stored commit, as the last sync recorded it
    fn last_signer(&self) -> io::Result<Option<String>> {
        let Some((_, record)) = self.sync_log()?.pop() else {
            return Ok(None);
        };
        let record: serde_json::Value = serde_json::from_slice(&record).map_err(db_err)?;
        Ok(record["signed_by"].as_str().map(String::from))
    }

    /// The stored commit and its root tree; `None` for an empty database
    pub fn head(&self) -> io::Result<Option<(Oid, Oid)>> {
        let txn = self.db.begin_read().map_err(db_err)?;
        let meta = match txn.open_table(META) {
            Ok(meta) => meta,
            Err(TableError::TableDoesNotExist(_)) => return Ok(None),
            Err(e) => return Err(db_err(e)),
        };
        let oid = |key: &str| -> io::Result<Option<Oid>> {
            let Some(hex) = meta.get(key).map_err(db_err)? else {
                return Ok(None);
            };
            let mut oid = [0u8; 20];
            hex::decode_to_slice(hex.value(), &mut oid).map_err(db_err)?;
            Ok(Some(oid))
        };
        match (oid("head")?, oid("tree")?) {
            (Some(head), Some(tree)) => Ok(Some((head, tree))),
            _ => Ok(None),
        }
    }

    /// The stored objects, for the caller's diff and for completing thin packs
    pub fn objects(&self) -> io::Result<ObjectReader> {
        let txn = self.db.begin_read().map_err(db_err)?;
        let dicts = match txn.open_table(DICTS) {
            Ok(dicts) => dicts,
            Err(TableError::TableDoesNotExist(_)) => return Ok(ObjectReader { objects: None }),
            Err(e) => return Err(db_err(e)),
        };
        let codecs = Arc::new(Codecs::load(&dicts, false)?);
        Ok(ObjectReader {
            objects: Some(Objects::open(&txn, &codecs)?),
        })
    }

    /// The stored dictionaries, or for an import new ones trained on what it brings
    fn codecs(&self, update: &TreeUpdate) -> io::Result<(Codecs, Dictionaries)> {
        let txn = self.db.begin_read().map_err(db_err)?;
        match txn.open_table(DICTS) {
            Ok(dicts) => return Ok((Codecs::load(&dicts, true)?, Vec::new())),
            Err(TableError::TableDoesNotExist(_)) if update.from.is_none() => {}
            Err(e) => return Err(db_err(e)),
        }
        let mut samples: HashMap<Class, Vec<&[u8]>> = HashMap::new();
        for change in &update.changes {
            let Some(item) = change
                .new
                .filter(|i| !matches!(i.mode, MODE_LINK | MODE_TREE))
            else {
                continue;
            };
            if let (Some(class), Some((ObjectKind::Blob, body))) =
                (Class::of(&change.path), update.objects.get(&item.oid))
            {
                samples.entry(class).or_default().push(body);
            }
        }
        let trained = super::schema::train(&samples);
        Ok((Codecs::new(&trained, true), trained))
    }

    /// Bring the database to `update.commit` in one transaction
    pub fn apply(&mut self, mut update: TreeUpdate) -> io::Result<UpdateSummary> {
        let stored = self.head()?.map(|(head, _)| head);
        if stored != update.from {
            return Err(db_err(format!(
                "{}: holds {}, the update was computed from {}",
                self.file,
                stored.map_or("nothing".into(), hex::encode),
                update.from.map_or("nothing".into(), hex::encode),
            )));
        }
        check_names(&update)?;
        let (codecs, trained) = self.codecs(&update)?;
        let prepared = prepare(
            std::mem::take(&mut update.objects),
            &update.changes,
            &codecs,
        );
        let mut txn = self.db.begin_write().map_err(db_err)?;
        txn.set_quick_repair(false);
        {
            let mut dicts = txn.open_table(DICTS).map_err(db_err)?;
            for (class, dict) in &trained {
                dicts.insert(*class as u8, &dict[..]).map_err(db_err)?;
            }
        }
        let summary = apply_tree(&txn, &update, &prepared, &codecs)?;
        txn.commit().map_err(db_err)?;
        while self.db.compact().map_err(db_err)? {}
        Ok(summary)
    }
}

/// Refuse an update naming a path git would not check out
fn check_names(update: &TreeUpdate) -> io::Result<()> {
    let refuse =
        |what: String| io::Error::new(io::ErrorKind::InvalidData, format!("refusing {what}"));
    for (oid, (kind, body)) in &update.objects {
        if *kind == ObjectKind::Tree
            && let Some(e) = tree_entries(body).find(|e| !safe_entry_name(e.name))
        {
            let name = String::from_utf8_lossy(e.name);
            return Err(refuse(format!("tree {}: entry {name:?}", hex::encode(oid))));
        }
    }
    match update
        .changes
        .iter()
        .find(|c| !c.path.split('/').all(|n| safe_entry_name(n.as_bytes())))
    {
        Some(c) => Err(refuse(format!("path {:?}", c.path))),
        None => Ok(()),
    }
}

/// A lock on the parent of `file`, held while a database is built under its staging name
fn import_turn(file: &Utf8Path) -> io::Result<std::fs::File> {
    let parent = file
        .parent()
        .filter(|p| !p.as_str().is_empty())
        .unwrap_or(Utf8Path::new("."));
    std::fs::create_dir_all(parent)?;
    let turn = std::fs::File::open(parent)?;
    turn.try_lock().map_err(|e| match e {
        std::fs::TryLockError::WouldBlock => io::Error::new(
            io::ErrorKind::WouldBlock,
            format!("another em is importing a repository into {parent}"),
        ),
        std::fs::TryLockError::Error(e) => e,
    })?;
    Ok(turn)
}

/// Build a database from `update` under the staging name next to `file`, with `log` as its
/// sync log when given; nothing is left behind on failure
fn stage(
    file: &Utf8Path,
    update: TreeUpdate,
    log: Option<&[(u64, Vec<u8>)]>,
) -> io::Result<(Utf8PathBuf, UpdateSummary)> {
    let staged = Utf8PathBuf::from(format!("{file}.importing"));
    match std::fs::remove_file(&staged) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let built = (|| {
        let db = Database::create(&staged).map_err(|e| db_err(format!("{staged}: {e}")))?;
        let mut writer = TreeWriter {
            db,
            file: staged.clone(),
        };
        let summary = writer.apply(update)?;
        if let Some(log) = log {
            let txn = writer.db.begin_write().map_err(db_err)?;
            {
                let mut table = txn.open_table(SYNC_LOG).map_err(db_err)?;
                table.retain(|_, _| false).map_err(db_err)?;
                for (seq, record) in log {
                    table.insert(*seq, &record[..]).map_err(db_err)?;
                }
            }
            txn.commit().map_err(db_err)?;
            while writer.db.compact().map_err(db_err)? {}
        }
        Ok(summary)
    })();
    match built {
        Ok(summary) => Ok((staged, summary)),
        Err(e) => {
            let _ = std::fs::remove_file(&staged);
            Err(e)
        }
    }
}

/// Remove what a rewrite of `file` killed midway left under its staging name, unless an import
/// into the same directory holds the turn
fn remove_staged(file: &Utf8Path) {
    let Ok(real) = std::fs::canonicalize(file) else {
        return;
    };
    let Ok(real) = Utf8PathBuf::from_path_buf(real) else {
        return;
    };
    if let Ok(_turn) = import_turn(&real) {
        let _ = std::fs::remove_file(format!("{real}.importing"));
    }
}

/// Move the database built at `staged` to `file`, removing it if that fails
fn publish(staged: &Utf8Path, file: &Utf8Path) -> io::Result<()> {
    std::fs::rename(staged, file).inspect_err(|_| {
        let _ = std::fs::remove_file(staged);
    })
}

/// The received objects encoded for storage, and the md5 of the ebuilds and eclasses among them
struct Prepared {
    stored: HashMap<Oid, Vec<u8>>,
    digests: HashMap<Oid, md5::Digest>,
}

/// [`Prepared`] from `objects`, on every core; each body is dropped once encoded with the
/// dictionary of the first path that names it
fn prepare(
    objects: HashMap<Oid, (ObjectKind, Vec<u8>)>,
    changes: &[PathChange],
    codecs: &Codecs,
) -> Prepared {
    let digested: HashSet<Oid> = changes
        .iter()
        .filter(|c| matches!(derived(&c.path), Derived::Ebuild(_) | Derived::Eclass(_)))
        .filter_map(|c| c.new.filter(|i| i.mode != MODE_LINK).map(|i| i.oid))
        .collect();
    let mut classes: HashMap<Oid, Class> = HashMap::new();
    for change in changes {
        if let (Some(item), Some(class)) = (change.new, Class::of(&change.path)) {
            classes.entry(item.oid).or_insert(class);
        }
    }
    let (encoded, _) = crate::entries::par_map(
        objects.into_iter().collect(),
        || (),
        |(), (oid, (kind, body))| {
            let digest = digested.contains(&oid).then(|| md5::compute(&body));
            (
                oid,
                codecs.encode(kind, classes.get(&oid).copied(), &body),
                digest,
            )
        },
    );
    let mut prepared = Prepared {
        stored: HashMap::with_capacity(encoded.len()),
        digests: HashMap::new(),
    };
    for (oid, stored, digest) in encoded {
        prepared.stored.insert(oid, stored);
        prepared.digests.extend(digest.map(|d| (oid, d)));
    }
    prepared
}

/// The md5 of a blob: received with the update, or already stored when only its path changed
fn blob_digest(
    prepared: &Prepared,
    codecs: &Codecs,
    objects: &redb::Table<&[u8], &[u8]>,
    oid: &Oid,
) -> io::Result<md5::Digest> {
    if let Some(digest) = prepared.digests.get(oid) {
        return Ok(*digest);
    }
    let stored = objects.get(&oid[..]).map_err(db_err)?.ok_or_else(|| {
        db_err(format!(
            "blob {} neither received nor stored",
            hex::encode(oid)
        ))
    })?;
    Ok(md5::compute(codecs.decode(stored.value())?.1))
}

/// md5-cache entries an update changed: `cat/PF`, the old entry's blob and the new one's
type EntryChanges = BTreeMap<String, (Option<Oid>, Option<Oid>)>;

/// The versions of each `cat/PN` an update `[added, removed, modified]`
type Touched = BTreeMap<String, [BTreeSet<Cpv>; 3]>;

/// Indices into a package's `[added, removed, modified]` versions
const ADDED: usize = 0;
const REMOVED: usize = 1;
const MODIFIED: usize = 2;

/// The writes of [`TreeWriter::apply`]
fn apply_tree(
    txn: &WriteTransaction,
    update: &TreeUpdate,
    prepared: &Prepared,
    codecs: &Codecs,
) -> io::Result<UpdateSummary> {
    let mut summary = UpdateSummary::default();
    let mut entry_changes = EntryChanges::new();
    let mut touched = Touched::new();
    {
        let mut objects = txn.open_table(OBJECTS).map_err(db_err)?;
        let mut refcount = txn.open_table(REFCOUNT).map_err(db_err)?;
        let mut paths = txn.open_table(PATHS).map_err(db_err)?;
        let mut ebuilds = txn.open_table(EBUILDS).map_err(db_err)?;
        let mut eclasses = txn.open_table(ECLASSES).map_err(db_err)?;
        let mut links = txn.open_table(LINKS).map_err(db_err)?;
        let mut linked = txn.open_table(LINKED).map_err(db_err)?;
        let mut entries = txn.open_table(ENTRIES).map_err(db_err)?;
        let mut entry_oids = txn.open_multimap_table(ENTRY_OIDS).map_err(db_err)?;
        let mut rows = DerivedRows::default();

        // The root tree and the commit hold one reference each.
        let mut incs = vec![update.tree, update.commit];
        let mut decs = Vec::new();
        if let (Some(from), Some(old_tree)) = (update.from, stored_tree(txn)?) {
            decs.extend([old_tree, from]);
        }
        // Applied in key order afterwards: git tree order is not the byte order of full paths.
        let mut path_rows: BTreeMap<&str, Option<[u8; 22]>> = BTreeMap::new();
        let mut link_rows: BTreeMap<&str, bool> = BTreeMap::new();
        for change in &update.changes {
            let counted = |item: &Option<TreeItem>| {
                item.filter(|i| i.mode != MODE_GITLINK && !is_entry(&change.path, *i))
            };
            if counted(&change.old).map(|i| i.oid) != counted(&change.new).map(|i| i.oid) {
                incs.extend(counted(&change.new).map(|i| i.oid));
                decs.extend(counted(&change.old).map(|i| i.oid));
            }
            let file = |item: &Option<TreeItem>| item.filter(|i| !i.is_tree());
            let (old, new) = (file(&change.old), file(&change.new));
            match (old, new) {
                (None, None) => continue,
                (None, Some(_)) => summary.files_added += 1,
                (Some(_), None) => summary.files_removed += 1,
                (Some(_), Some(_)) => summary.files_modified += 1,
            }
            path_rows.insert(
                change.path.as_str(),
                new.map(|item| {
                    let mut row = [0u8; 22];
                    row[..2].copy_from_slice(&item.mode.to_be_bytes());
                    row[2..].copy_from_slice(&item.oid);
                    row
                }),
            );
            let is_link = |item: Option<TreeItem>| item.is_some_and(|i| i.mode == MODE_LINK);
            if is_link(new) || is_link(old) {
                link_rows.insert(change.path.as_str(), is_link(new));
            }
            // A link derives nothing itself: the pass over `links` below handles what it reaches.
            let content = |item: Option<TreeItem>| item.filter(|i| i.mode != MODE_LINK);
            let (old, new) = (content(old), content(new));
            if old.is_none() && new.is_none() {
                continue;
            }
            if let Some(key) = md5_cache_key(&change.path) {
                let entry = |item: Option<TreeItem>| {
                    item.filter(|i| is_entry(&change.path, *i)).map(|i| i.oid)
                };
                entry_changes.insert(key.to_string(), (entry(old), entry(new)));
                continue;
            }
            // Read before the object table changes, so a blob that only moved is still found.
            let digest = match new {
                Some(item) if !matches!(derived(&change.path), Derived::Other) => {
                    Some(blob_digest(prepared, codecs, &objects, &item.oid)?)
                }
                _ => None,
            };
            let mut tables = DerivedTables {
                ebuilds: &ebuilds,
                rows: &mut rows,
                touched: &mut touched,
            };
            tables.set(&change.path, digest)?;
        }
        for (path, row) in &path_rows {
            match row {
                Some(row) => paths.insert(*path, &row[..]).map(drop),
                None => paths.remove(*path).map(drop),
            }
            .map_err(db_err)?;
        }
        apply_entries(
            &mut entries,
            &mut entry_oids,
            &objects,
            prepared,
            &entry_changes,
            &mut summary,
        )?;
        for (path, is_link) in &link_rows {
            match is_link {
                true => links.insert(*path, ()).map(drop),
                false => links.remove(*path).map(drop),
            }
            .map_err(db_err)?;
        }

        // Increments first, so an object that moves keeps its body; key order keeps pages dense.
        incs.sort_unstable();
        decs.sort_unstable();
        for oid in &incs {
            let count = refcount
                .get(&oid[..])
                .map_err(db_err)?
                .map_or(0, |v| v.value());
            if count == 0 && objects.get(&oid[..]).map_err(db_err)?.is_none() {
                let stored = prepared.stored.get(oid).ok_or_else(|| {
                    db_err(format!(
                        "object {} neither received nor stored",
                        hex::encode(oid)
                    ))
                })?;
                objects.insert(&oid[..], &stored[..]).map_err(db_err)?;
                summary.objects_written += 1;
            }
            refcount.insert(&oid[..], count + 1).map_err(db_err)?;
        }
        for oid in &decs {
            let count = refcount
                .get(&oid[..])
                .map_err(db_err)?
                .map(|v| v.value())
                .ok_or_else(|| db_err(format!("no references to {}", hex::encode(oid))))?;
            if count <= 1 {
                refcount.remove(&oid[..]).map_err(db_err)?;
                objects.remove(&oid[..]).map_err(db_err)?;
                summary.objects_deleted += 1;
            } else {
                refcount.insert(&oid[..], count - 1).map_err(db_err)?;
            }
        }

        // After the objects: links resolve in the new tree.
        let now = linked_files(codecs, &objects, &links, &update.tree)?;
        let mut before = BTreeMap::new();
        for row in linked.iter().map_err(db_err)? {
            let (path, digest) = row.map_err(db_err)?;
            before.insert(path.value().to_string(), digest.value().to_vec());
        }
        let mut tables = DerivedTables {
            ebuilds: &ebuilds,
            rows: &mut rows,
            touched: &mut touched,
        };
        for path in before.keys().filter(|p| !now.contains_key(*p)) {
            // A file may have replaced the link in this update, and set its rows already.
            let replaced = paths
                .get(path.as_str())
                .map_err(db_err)?
                .is_some_and(|row| !row_is_link(row.value()));
            if !replaced {
                tables.set(path, None)?;
            }
            linked.remove(path.as_str()).map_err(db_err)?;
        }
        for (path, digest) in &now {
            if before.get(path).map(Vec::as_slice) != Some(&digest.0[..]) {
                tables.set(path, Some(*digest))?;
                linked
                    .insert(path.as_str(), &digest.0[..])
                    .map_err(db_err)?;
            }
        }
        rows.write(&mut ebuilds, &mut eclasses)?;
    }
    update_packages(txn, &touched, &mut summary)?;
    write_log(txn, update, &summary)?;
    let mut meta = txn.open_table(META).map_err(db_err)?;
    for (key, value) in [
        ("head", hex::encode(update.commit)),
        ("tree", hex::encode(update.tree)),
        ("remote", update.remote.clone()),
        ("commit_time", update.commit_time.clone()),
        ("schema", TREE_SCHEMA.to_string()),
    ] {
        meta.insert(key, value.as_bytes()).map_err(db_err)?;
    }
    Ok(summary)
}

/// Write the md5-cache entries `changes` names to `entries`, with their oids in `entry_oids`
fn apply_entries(
    entries: &mut redb::Table<&'static str, &'static [u8]>,
    entry_oids: &mut redb::MultimapTable<&'static [u8], &'static str>,
    objects: &redb::Table<&'static [u8], &'static [u8]>,
    prepared: &Prepared,
    changes: &EntryChanges,
    summary: &mut UpdateSummary,
) -> io::Result<()> {
    // Bodies before any write: a blob that only moved is read from the row it leaves.
    let mut rows = Vec::new();
    for (key, (_, new)) in changes {
        let Some(oid) = new else { continue };
        let body = match prepared.stored.get(oid) {
            Some(body) => body.clone(),
            None => stored_object(objects, &*entry_oids, &*entries, oid, |b| Ok(b.to_vec()))?
                .ok_or_else(|| {
                    db_err(format!(
                        "{key}: blob {} neither received nor stored",
                        hex::encode(oid)
                    ))
                })?,
        };
        rows.push((key, [&oid[..], &body].concat()));
    }
    for (key, (old, new)) in changes {
        if let Some(old) = old {
            entry_oids.remove(&old[..], key.as_str()).map_err(db_err)?;
        }
        if new.is_none() && entries.remove(key.as_str()).map_err(db_err)?.is_some() {
            summary.cache_removed += 1;
        }
    }
    for (key, row) in rows {
        entries.insert(key.as_str(), &row[..]).map_err(db_err)?;
        entry_oids
            .insert(&row[..20], key.as_str())
            .map_err(db_err)?;
        summary.cache_written += 1;
    }
    Ok(())
}

/// The `ebuilds` and `eclasses` rows an update sets (`None`: removes), written in key order last
#[derive(Default)]
struct DerivedRows {
    ebuilds: BTreeMap<String, Option<md5::Digest>>,
    eclasses: BTreeMap<String, Option<md5::Digest>>,
}

impl DerivedRows {
    fn write(
        &self,
        ebuilds: &mut redb::Table<&'static str, &'static [u8]>,
        eclasses: &mut redb::Table<&'static str, &'static [u8]>,
    ) -> io::Result<()> {
        for (key, digest) in &self.ebuilds {
            match digest {
                Some(digest) => ebuilds.insert(key.as_str(), &digest.0[..]).map(drop),
                None => ebuilds.remove(key.as_str()).map(drop),
            }
            .map_err(db_err)?;
        }
        for (name, digest) in &self.eclasses {
            match digest {
                Some(digest) => eclasses
                    .insert(name.as_str(), format!("{digest:x}").as_bytes())
                    .map(drop),
                None => eclasses.remove(name.as_str()).map(drop),
            }
            .map_err(db_err)?;
        }
        Ok(())
    }
}

/// The `ebuilds` table as an update leaves it, and the versions the update touched
struct DerivedTables<'t, 'txn> {
    ebuilds: &'t redb::Table<'txn, &'static str, &'static [u8]>,
    rows: &'t mut DerivedRows,
    touched: &'t mut Touched,
}

impl DerivedTables<'_, '_> {
    /// Record the ebuild or eclass at `path` with the md5 of its text, or as gone
    fn set(&mut self, path: &str, digest: Option<md5::Digest>) -> io::Result<()> {
        match derived(path) {
            Derived::Eclass(name) => {
                self.rows.eclasses.insert(name.to_string(), digest);
                Ok(())
            }
            Derived::Ebuild(cpv) => {
                let key = ebuild_key(&cpv);
                let existed = match self.rows.ebuilds.get(&key) {
                    Some(set) => set.is_some(),
                    None => self.ebuilds.get(key.as_str()).map_err(db_err)?.is_some(),
                };
                let slot = match (digest, existed) {
                    (Some(_), true) => MODIFIED,
                    (Some(_), false) => ADDED,
                    (None, _) => REMOVED,
                };
                self.rows.ebuilds.insert(key, digest);
                let cpn = format!("{}/{}", cpv.cpn.category, cpv.cpn.package);
                self.touched.entry(cpn).or_default()[slot].insert(cpv);
                Ok(())
            }
            Derived::Other => Ok(()),
        }
    }
}

/// Every ebuild and eclass reached through a symlink in the tree `root`, by the path that
/// reaches it, with the md5 of its text
fn linked_files(
    codecs: &Codecs,
    objects: &redb::Table<&[u8], &[u8]>,
    links: &redb::Table<&str, ()>,
    root: &Oid,
) -> io::Result<BTreeMap<String, md5::Digest>> {
    let object = |oid: &Oid| -> io::Result<Option<(u8, Vec<u8>)>> {
        match objects.get(&oid[..]).map_err(db_err)? {
            Some(stored) => Ok(Some(codecs.decode(stored.value())?)),
            None => Ok(None),
        }
    };
    let mut pending = Vec::new();
    for row in links.iter().map_err(db_err)? {
        pending.push(row.map_err(db_err)?.0.value().to_string());
    }
    let mut out = BTreeMap::new();
    while let Some(path) = pending.pop() {
        // A broken link or a loop derives nothing; reading through it fails the same way.
        let (mode, oid) = match resolve(root, &path, true, object) {
            Ok(Some(found)) => found,
            Ok(None) => continue,
            Err(e) if is_link_loop(&e) => continue,
            Err(e) => return Err(e),
        };
        if mode == MODE_DIR {
            // Ebuilds are three levels deep and eclasses two: nothing deeper derives a row.
            if path.matches('/').count() < 2
                && let Some((KIND_TREE, data)) = object(&oid)?
            {
                pending.extend(
                    tree_entries(&data)
                        .filter_map(|e| std::str::from_utf8(e.name).ok())
                        .map(|name| format!("{path}/{name}")),
                );
            }
        } else if matches!(derived(&path), Derived::Ebuild(_) | Derived::Eclass(_))
            && let Some((KIND_BLOB, text)) = object(&oid)?
        {
            out.insert(path, md5::compute(&text));
        }
    }
    Ok(out)
}

/// The root tree recorded in `meta`, read inside the write transaction
fn stored_tree(txn: &WriteTransaction) -> io::Result<Option<Oid>> {
    let meta = txn.open_table(META).map_err(db_err)?;
    let Some(hex) = meta.get("tree").map_err(db_err)? else {
        return Ok(None);
    };
    let mut oid = [0u8; 20];
    hex::decode_to_slice(hex.value(), &mut oid).map_err(db_err)?;
    Ok(Some(oid))
}

/// The `packages` table (`cat/PN` → its versions, one per line) for the packages `touched`
fn update_packages(
    txn: &WriteTransaction,
    touched: &BTreeMap<String, [BTreeSet<Cpv>; 3]>,
    summary: &mut UpdateSummary,
) -> io::Result<()> {
    let mut packages = txn.open_table(PACKAGES).map_err(db_err)?;
    for (cpn, [added, removed, modified]) in touched {
        // Removed and added in one update, as when a link replaces a file: changed.
        let moved: BTreeSet<Cpv> = added.intersection(removed).cloned().collect();
        let before: BTreeSet<String> = packages
            .get(cpn.as_str())
            .map_err(db_err)?
            .map(|v| v.value().lines().map(String::from).collect())
            .unwrap_or_default();
        let mut after = before.clone();
        for cpv in removed {
            after.remove(&cpv.version.to_string());
        }
        after.extend(added.iter().map(|cpv| cpv.version.to_string()));
        if after.is_empty() {
            packages.remove(cpn.as_str()).map_err(db_err)?;
        } else {
            let lines: Vec<&str> = after.iter().map(String::as_str).collect();
            packages
                .insert(cpn.as_str(), lines.join("\n").as_str())
                .map_err(db_err)?;
        }
        if let Some(cpv) = added.iter().chain(removed).next() {
            match (before.is_empty(), after.is_empty()) {
                (true, false) => summary.packages_added.push(cpv.cpn),
                (false, true) => summary.packages_removed.push(cpv.cpn),
                _ => {}
            }
        }
        summary
            .versions_added
            .extend(added.difference(&moved).cloned());
        summary
            .versions_removed
            .extend(removed.difference(&moved).cloned());
        summary
            .versions_modified
            .extend(modified.union(&moved).cloned());
    }
    Ok(())
}

/// Append the update's record to `sync_log`, keeping the last [`KEEP_LOG`]
fn write_log(
    txn: &WriteTransaction,
    update: &TreeUpdate,
    summary: &UpdateSummary,
) -> io::Result<()> {
    let mut log = txn.open_table(SYNC_LOG).map_err(db_err)?;
    let seq = log
        .last()
        .map_err(db_err)?
        .map_or(1, |(k, _)| k.value() + 1);
    let unix_time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    // An import adds every version: its record keeps the count.
    let names = |cpvs: &[Cpv]| match update.from {
        Some(_) => serde_json::json!(cpvs.iter().map(Cpv::to_string).collect::<Vec<_>>()),
        None => serde_json::json!(cpvs.len()),
    };
    let record = serde_json::json!({
        "seq": seq,
        "kind": if update.from.is_some() { "sync" } else { "import" },
        "unix_time": unix_time,
        "remote": update.remote,
        "from": update.from.map(hex::encode),
        "to": hex::encode(update.commit),
        "commit_time": update.commit_time,
        "signed_by": update.signer,
        "files": {
            "added": summary.files_added,
            "modified": summary.files_modified,
            "removed": summary.files_removed,
        },
        "objects": { "written": summary.objects_written, "deleted": summary.objects_deleted },
        "versions": {
            "added": names(&summary.versions_added),
            "removed": names(&summary.versions_removed),
            "modified": names(&summary.versions_modified),
        },
    });
    let bytes = serde_json::to_vec(&record).map_err(db_err)?;
    log.insert(seq, &bytes[..]).map_err(db_err)?;
    if seq > KEEP_LOG {
        log.retain_in(..=seq - KEEP_LOG, |_, _| false)
            .map_err(db_err)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::tree::{EntryKind, TreeSource};

    /// Content-addressed, like git: equal bodies share one object
    fn oid(kind: ObjectKind, body: &[u8]) -> Oid {
        let digest = md5::compute([&[kind.byte()][..], body].concat());
        let mut oid = [0u8; 20];
        oid[..16].copy_from_slice(&digest.0);
        oid
    }

    /// A tree of `files`: every entry by path (directories included), the objects, the root
    struct Fixture {
        entries: BTreeMap<String, TreeItem>,
        objects: HashMap<Oid, (ObjectKind, Vec<u8>)>,
        root: Oid,
    }

    fn fixture(files: &[(&str, &str)]) -> Fixture {
        fn build(prefix: &str, files: &[(&str, &str)], out: &mut Fixture) -> Oid {
            let mut children: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
            let mut body = Vec::new();
            for (path, text) in files {
                match path.split_once('/') {
                    Some((dir, rest)) => children.entry(dir).or_default().push((rest, text)),
                    None => {
                        // `-> target` is a symlink.
                        let (mode, text) = match text.strip_prefix("-> ") {
                            Some(target) => (MODE_LINK, target),
                            None => (0o100644, *text),
                        };
                        let item = TreeItem {
                            mode,
                            oid: oid(ObjectKind::Blob, text.as_bytes()),
                        };
                        out.objects
                            .insert(item.oid, (ObjectKind::Blob, text.as_bytes().to_vec()));
                        out.entries.insert(format!("{prefix}{path}"), item);
                        body.extend_from_slice(format!("{mode:o} {path}\0").as_bytes());
                        body.extend_from_slice(&item.oid);
                    }
                }
            }
            for (dir, rest) in children {
                let full = format!("{prefix}{dir}");
                let sub = build(&format!("{full}/"), &rest, out);
                out.entries.insert(
                    full,
                    TreeItem {
                        mode: MODE_TREE,
                        oid: sub,
                    },
                );
                body.extend_from_slice(format!("40000 {dir}\0").as_bytes());
                body.extend_from_slice(&sub);
            }
            let tree = oid(ObjectKind::Tree, &body);
            out.objects.insert(tree, (ObjectKind::Tree, body));
            tree
        }
        let mut out = Fixture {
            entries: BTreeMap::new(),
            objects: HashMap::new(),
            root: [0; 20],
        };
        out.root = build("", files, &mut out);
        out
    }

    /// The update from `old` (`None`: an empty database) to `new`, as a tree diff gives it
    fn update(old: Option<(&Fixture, Oid)>, new: &Fixture, commit: Oid) -> TreeUpdate {
        let empty = BTreeMap::new();
        let before = old.map_or(&empty, |(f, _)| &f.entries);
        let paths: BTreeSet<&String> = before.keys().chain(new.entries.keys()).collect();
        let changes = paths
            .into_iter()
            .filter_map(|path| {
                let (old, new) = (before.get(path).copied(), new.entries.get(path).copied());
                (old != new).then(|| PathChange {
                    path: path.clone(),
                    old,
                    new,
                })
            })
            .collect();
        let mut objects = new.objects.clone();
        objects.insert(commit, (ObjectKind::Commit, b"commit".to_vec()));
        TreeUpdate {
            from: old.map(|(_, c)| c),
            commit,
            tree: new.root,
            commit_time: "0".into(),
            remote: "test".into(),
            signer: None,
            changes,
            objects,
        }
    }

    const ECLASS: (&str, &str) = ("eclass/e.eclass", "e v1");
    const CATEGORIES: (&str, &str) = ("profiles/categories", "app-misc\n");

    fn v1() -> Fixture {
        fixture(&[
            ("app-misc/bar/bar-1.ebuild", "bar 1"),
            ("app-misc/foo/foo-1.ebuild", "foo 1"),
            ECLASS,
            ("licenses/A", "same text"),
            ("licenses/B", "same text"),
            ("metadata/md5-cache/app-misc/bar-1", "bar entry"),
            ("metadata/md5-cache/app-misc/foo-1", "foo 1 entry"),
            CATEGORIES,
        ])
    }

    fn v2() -> Fixture {
        fixture(&[
            ("app-misc/foo/foo-1.ebuild", "foo 1 edited"),
            ("app-misc/foo/foo-2.ebuild", "foo 2"),
            ECLASS,
            ("licenses/A", "same text"),
            ("metadata/md5-cache/app-misc/foo-1", "foo 1 entry edited"),
            ("metadata/md5-cache/app-misc/foo-2", "foo 2 entry"),
            CATEGORIES,
        ])
    }

    fn location() -> (tempfile::TempDir, Utf8PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let location = Utf8Path::from_path(dir.path()).unwrap().join("repo");
        (dir, location)
    }

    fn read(tree: &dyn TreeSource, path: &str) -> Option<String> {
        let bytes = tree.read(Utf8Path::new(path)).unwrap()?;
        Some(String::from_utf8(bytes).unwrap())
    }

    fn cache_keys(location: &Utf8Path) -> Vec<String> {
        let storage = super::super::storage_at(location).unwrap().unwrap();
        let mut keys: Vec<_> = storage
            .entries
            .raw_entries(false)
            .unwrap()
            .unwrap()
            .into_iter()
            .map(|(cpv, text)| format!("{cpv}={text}"))
            .collect();
        keys.sort();
        keys
    }

    #[test]
    fn an_import_reads_back_through_the_reader() {
        let (_dir, location) = location();
        let tree = v1();
        assert!(TreeWriter::open(&location).unwrap().is_none());
        let summary = TreeWriter::import(&location, update(None, &tree, [1; 20])).unwrap();
        assert_eq!(summary.files_added, 8);
        assert_eq!(summary.versions_added.len(), 2);
        assert_eq!(summary.cache_written, 2);
        let writer = TreeWriter::open(&location).unwrap().unwrap();
        assert_eq!(writer.head().unwrap(), Some(([1; 20], tree.root)));
        drop(writer);

        let storage = super::super::storage_at(&location).unwrap().unwrap();
        assert!(!storage.tree.is_checkout());
        assert_eq!(
            read(&*storage.tree, "app-misc/foo/foo-1.ebuild").unwrap(),
            "foo 1"
        );
        assert_eq!(read(&*storage.tree, "licenses/B").unwrap(), "same text");
        let mut index = storage.tree.ebuild_index().unwrap().unwrap();
        index.sort();
        assert_eq!(
            index,
            ["app-misc/bar/bar-1.ebuild", "app-misc/foo/foo-1.ebuild"]
        );
        assert_eq!(
            cache_keys(&location),
            ["app-misc/bar-1=bar entry", "app-misc/foo-1=foo 1 entry"]
        );
    }

    #[test]
    fn a_sync_applies_the_changes_and_drops_what_nothing_names() {
        let (_dir, location) = location();
        let (old, new) = (v1(), v2());
        TreeWriter::import(&location, update(None, &old, [1; 20])).unwrap();
        let mut writer = TreeWriter::open(&location).unwrap().unwrap();
        let summary = writer
            .apply(update(Some((&old, [1; 20])), &new, [2; 20]))
            .unwrap();

        let names = |cpvs: &[Cpv]| cpvs.iter().map(Cpv::to_string).collect::<Vec<_>>();
        assert_eq!(names(&summary.versions_added), ["app-misc/foo-2"]);
        assert_eq!(names(&summary.versions_modified), ["app-misc/foo-1"]);
        assert_eq!(names(&summary.versions_removed), ["app-misc/bar-1"]);
        assert_eq!(
            summary
                .packages_removed
                .iter()
                .map(Cpn::to_string)
                .collect::<Vec<_>>(),
            ["app-misc/bar"]
        );
        assert!(summary.packages_added.is_empty());
        // Incremental: only the md5-cache entries the sync touched.
        assert_eq!((summary.cache_written, summary.cache_removed), (2, 1));

        let objects = writer.objects().unwrap();
        let gone = oid(ObjectKind::Blob, b"bar 1");
        assert_eq!(
            objects.get(&gone).unwrap(),
            None,
            "no path names it any more"
        );
        let shared = oid(ObjectKind::Blob, b"same text");
        assert!(
            objects.get(&shared).unwrap().is_some(),
            "licenses/A still names it"
        );
        assert_eq!(
            objects.get(&old.root).unwrap(),
            None,
            "the old root tree is dropped"
        );
        drop((objects, writer));

        let storage = super::super::storage_at(&location).unwrap().unwrap();
        let versions = |cpn: &str| {
            storage
                .tree
                .versions(&Cpn::parse(cpn).unwrap())
                .unwrap()
                .unwrap()
        };
        assert_eq!(versions("app-misc/foo"), ["1", "2"]);
        assert!(versions("app-misc/bar").is_empty());
        assert_eq!(read(&*storage.tree, "licenses/B"), None);
        assert_eq!(read(&*storage.tree, "licenses/A").unwrap(), "same text");
        assert_eq!(read(&*storage.tree, "app-misc/bar/bar-1.ebuild"), None);
        assert_eq!(
            cache_keys(&location),
            [
                "app-misc/foo-1=foo 1 entry edited",
                "app-misc/foo-2=foo 2 entry"
            ]
        );
    }

    #[test]
    fn md5_cache_entries_read_by_path_and_by_oid_and_move_without_their_body() {
        let (_dir, location) = location();
        let old = v1();
        let new = fixture(&[
            ("app-misc/foo/foo-1.ebuild", "foo 1"),
            ECLASS,
            // bar-1's entry blob, under another key, and not sent again with the sync.
            ("metadata/md5-cache/app-misc/foo-1", "bar entry"),
            CATEGORIES,
        ]);
        TreeWriter::import(&location, update(None, &old, [1; 20])).unwrap();
        let mut writer = TreeWriter::open(&location).unwrap().unwrap();
        let entry = oid(ObjectKind::Blob, b"bar entry");
        let mut sync = update(Some((&old, [1; 20])), &new, [2; 20]);
        sync.objects.remove(&entry);
        let summary = writer.apply(sync).unwrap();
        assert_eq!((summary.cache_written, summary.cache_removed), (1, 1));
        assert_eq!(
            writer.objects().unwrap().get(&entry).unwrap(),
            Some((ObjectKind::Blob, b"bar entry".to_vec())),
            "a thin pack can still use it as a base"
        );
        drop(writer);

        let storage = super::super::storage_at(&location).unwrap().unwrap();
        assert_eq!(
            read(&*storage.tree, "metadata/md5-cache/app-misc/foo-1").unwrap(),
            "bar entry"
        );
        assert_eq!(
            read(&*storage.tree, "metadata/md5-cache/app-misc/bar-1"),
            None
        );
        assert_eq!(cache_keys(&location), ["app-misc/foo-1=bar entry"]);
    }

    #[test]
    fn a_rewrite_holds_the_same_tree_and_keeps_the_sync_log_link_and_mode() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, location) = location();
        let (old, new) = (v1(), v2());
        TreeWriter::import(&location, update(None, &old, [1; 20])).unwrap();
        // Reached through a symlink, as a database kept on another disk is.
        let real = Utf8PathBuf::from_path_buf(dir.path().join("real")).unwrap();
        std::fs::create_dir(&real).unwrap();
        std::fs::rename(format!("{location}.redb"), real.join("stored.redb")).unwrap();
        std::os::unix::fs::symlink(real.join("stored.redb"), format!("{location}.redb")).unwrap();
        let mode = std::fs::Permissions::from_mode(0o640);
        std::fs::set_permissions(real.join("stored.redb"), mode).unwrap();
        let mut writer = TreeWriter::open(&location).unwrap().unwrap();
        writer
            .apply(update(Some((&old, [1; 20])), &new, [2; 20]))
            .unwrap();
        drop(writer);
        let keys = cache_keys(&location);
        let writer = TreeWriter::open(&location).unwrap().unwrap();
        let log = writer.sync_log().unwrap();
        assert_eq!(log.len(), 2);
        writer.rewrite().unwrap();

        let writer = TreeWriter::open(&location).unwrap().unwrap();
        assert_eq!(writer.head().unwrap(), Some(([2; 20], new.root)));
        assert_eq!(writer.sync_log().unwrap(), log);
        assert_eq!(writer.objects().unwrap().get(&old.root).unwrap(), None);
        drop(writer);
        assert_eq!(cache_keys(&location), keys);
        let storage = super::super::storage_at(&location).unwrap().unwrap();
        for (path, item) in &new.entries {
            if item.mode != MODE_TREE {
                let (kind, body) = &new.objects[&item.oid];
                assert_eq!(*kind, ObjectKind::Blob);
                assert_eq!(
                    read(&*storage.tree, path).unwrap().as_bytes(),
                    body,
                    "{path}"
                );
            }
        }
        let foo = Cpn::parse("app-misc/foo").unwrap();
        assert_eq!(storage.tree.versions(&foo).unwrap().unwrap(), ["1", "2"]);
        drop(storage);
        let names = |dir: &std::path::Path| {
            let mut names: Vec<_> = std::fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        assert_eq!(names(dir.path()), ["real", "repo.redb"]);
        assert_eq!(
            names(real.as_std_path()),
            ["stored.redb"],
            "no staging file left"
        );
        let link = std::fs::symlink_metadata(format!("{location}.redb")).unwrap();
        assert!(link.file_type().is_symlink());
        let stored = std::fs::metadata(real.join("stored.redb")).unwrap();
        assert_eq!(stored.permissions().mode() & 0o777, 0o640);
    }

    #[test]
    fn a_writer_removes_what_a_killed_rewrite_left() {
        let (_dir, location) = location();
        TreeWriter::import(&location, update(None, &v1(), [1; 20])).unwrap();
        let staged = format!("{location}.redb.importing");
        std::fs::write(&staged, "half a database").unwrap();
        let writer = TreeWriter::open(&location).unwrap().unwrap();
        assert!(!Utf8Path::new(&staged).exists());
        assert_eq!(writer.head().unwrap().map(|(c, _)| c), Some([1; 20]));
    }

    #[test]
    fn a_failed_update_leaves_the_database_as_it_was() {
        let (_dir, location) = location();
        let (old, new) = (v1(), v2());
        TreeWriter::import(&location, update(None, &old, [1; 20])).unwrap();
        let mut writer = TreeWriter::open(&location).unwrap().unwrap();

        let stale = update(None, &new, [2; 20]);
        assert!(
            writer.apply(stale).is_err(),
            "computed against another head"
        );

        let mut missing = update(Some((&old, [1; 20])), &new, [2; 20]);
        missing.objects.remove(&oid(ObjectKind::Blob, b"foo 2"));
        assert!(writer.apply(missing).is_err());
        assert_eq!(writer.head().unwrap(), Some(([1; 20], old.root)));
        drop(writer);
        assert_eq!(
            cache_keys(&location),
            ["app-misc/bar-1=bar entry", "app-misc/foo-1=foo 1 entry"]
        );
    }

    #[test]
    fn a_failed_import_leaves_no_database() {
        let (dir, location) = location();
        let mut broken = update(None, &v1(), [1; 20]);
        broken.objects.remove(&oid(ObjectKind::Blob, b"foo 1"));
        assert!(TreeWriter::import(&location, broken).is_err());
        assert!(TreeWriter::open(&location).unwrap().is_none());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn names_git_would_not_check_out_are_refused() {
        let (dir, location) = location();
        let refused = |update: TreeUpdate| {
            let err = TreeWriter::import(&location, update).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{err}");
        };
        for name in ["..", ".", "", ".GIT", "a/b"] {
            let mut evil = update(None, &v1(), [1; 20]);
            let (_, mut body) = evil.objects.remove(&evil.tree).unwrap();
            body.extend_from_slice(format!("100644 {name}\0").as_bytes());
            body.extend_from_slice(&oid(ObjectKind::Blob, b"foo 1"));
            evil.tree = oid(ObjectKind::Tree, &body);
            evil.objects.insert(evil.tree, (ObjectKind::Tree, body));
            refused(evil);
        }
        let mut evil = update(None, &v1(), [1; 20]);
        let mut change = evil.changes[0].clone();
        change.path = "app-misc/../../escape".into();
        evil.changes.push(change);
        refused(evil);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn imports_into_one_directory_take_turns_and_create_missing_parents() {
        let (dir, location) = location();
        let held = std::fs::File::open(dir.path()).unwrap();
        held.lock().unwrap();
        let err = TreeWriter::import(&location, update(None, &v1(), [1; 20])).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock, "{err}");
        drop(held);

        TreeWriter::import(&location, update(None, &v1(), [1; 20])).unwrap();
        // One published meanwhile is not replaced by a second import.
        let err = TreeWriter::import(&location, update(None, &v2(), [2; 20])).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists, "{err}");
        let writer = TreeWriter::open(&location).unwrap().unwrap();
        assert_eq!(writer.head().unwrap().unwrap().0, [1; 20]);
        drop(writer);

        let nested = Utf8Path::from_path(dir.path())
            .unwrap()
            .join("db/repos/gentoo");
        TreeWriter::import(&nested, update(None, &v1(), [1; 20])).unwrap();
        assert!(TreeWriter::open(&nested).unwrap().is_some());
        assert!(!nested.exists(), "the location itself stays logical");
    }

    // Stored entries are checked against the digests the writer recorded; the rest are sourced.
    #[tokio::test]
    async fn a_few_packages_entries_match_the_whole_repositorys() {
        let ebuild = |desc: &str| format!("EAPI=8\nSLOT=0\nDESCRIPTION=\"{desc}\"\n");
        let inheriting = "EAPI=8\ninherit e\nSLOT=0\nDESCRIPTION=\"sourced\"\n".to_string();
        let eclass = "# e\n";
        let entry = |text: &str, eclass: &str| {
            let md5 = md5::compute(text);
            let e = md5::compute(eclass);
            format!("DESCRIPTION=stored\nEAPI=8\nSLOT=0\n_eclasses_=e\t{e:x}\n_md5_={md5:x}\n")
        };
        let (fresh, edited, missing) = (ebuild("sourced"), ebuild("sourced"), ebuild("sourced"));
        let entries = [
            ("app-misc/fresh-1", entry(&fresh, eclass)),
            ("app-misc/edited-1", entry("before the edit", eclass)),
            ("app-misc/stale-1", entry(&inheriting, "# e, older\n")),
        ];
        let mut files = vec![
            ("app-misc/fresh/fresh-1.ebuild".to_string(), fresh),
            ("app-misc/edited/edited-1.ebuild".to_string(), edited),
            ("app-misc/stale/stale-1.ebuild".to_string(), inheriting),
            ("app-misc/missing/missing-1.ebuild".to_string(), missing),
            ("eclass/e.eclass".to_string(), eclass.to_string()),
            (
                "metadata/layout.conf".to_string(),
                "masters =\n".to_string(),
            ),
            ("profiles/repo_name".to_string(), "t\n".to_string()),
            (CATEGORIES.0.to_string(), CATEGORIES.1.to_string()),
        ];
        files.extend(entries.map(|(k, text)| (format!("metadata/md5-cache/{k}"), text)));
        let files: Vec<(&str, &str)> = files
            .iter()
            .map(|(p, t)| (p.as_str(), t.as_str()))
            .collect();
        let (_dir, location) = location();
        TreeWriter::import(&location, update(None, &fixture(&files), [1; 20])).unwrap();

        let repo = crate::Repository::builder()
            .in_memory_cache()
            .open(location.clone())
            .unwrap();
        let ebuilds: Vec<_> = repo
            .categories()
            .into_iter()
            .flat_map(|c| c.packages())
            .flat_map(|p| p.ebuilds().unwrap())
            .collect();
        let described = |entries: Vec<(Cpv, portage_metadata::CacheEntry)>| {
            let mut out: Vec<_> = entries
                .into_iter()
                .map(|(cpv, e)| format!("{cpv} {}", e.metadata.description))
                .collect();
            out.sort();
            out
        };
        let few = described(repo.ebuild_entries(ebuilds).await);
        assert_eq!(
            few,
            [
                "app-misc/edited-1 sourced",
                "app-misc/fresh-1 stored",
                "app-misc/missing-1 sourced",
                "app-misc/stale-1 sourced",
            ]
        );
        assert_eq!(few, described(repo.entries().await));
    }

    #[test]
    fn a_locked_or_corrupt_tree_never_falls_back_to_the_checkout() {
        let (_dir, location) = location();
        std::fs::create_dir_all(location.join("metadata")).unwrap();
        std::fs::write(location.join("metadata/layout.conf"), "masters =\n").unwrap();
        let tree = v1();
        TreeWriter::import(&location, update(None, &tree, [1; 20])).unwrap();
        let writer = TreeWriter::open(&location).unwrap().unwrap();
        assert_eq!(
            crate::tree::storage_at(&location).err().map(|e| e.kind()),
            Some(io::ErrorKind::ResourceBusy)
        );
        assert!(crate::tree::tree_at(&location).is_err());
        assert!(
            crate::Repository::builder()
                .in_memory_cache()
                .open(location.clone())
                .is_err()
        );
        drop(writer);
        assert!(
            !crate::tree::storage_at(&location)
                .unwrap()
                .tree
                .is_checkout()
        );
        std::fs::write(super::super::tree_file(&location), "not a redb database").unwrap();
        assert!(crate::tree::storage_at(&location).is_err());
        assert!(crate::tree::tree_at(&location).is_err());
    }

    #[test]
    fn read_only_processes_share_the_tree_and_exclude_a_writer() {
        const CHILD_LOCATION: &str = "EM_REVIEW_REDB_READER_CHILD";
        if let Some(location) = std::env::var_os(CHILD_LOCATION) {
            let location = Utf8PathBuf::from_path_buf(location.into()).unwrap();
            let storage = crate::tree::storage_at(&location).unwrap();
            assert_eq!(
                read(&*storage.tree, "licenses/A").as_deref(),
                Some("same text")
            );
            assert!(TreeWriter::open(&location).is_err());
            return;
        }
        let (_dir, location) = location();
        let tree = v1();
        TreeWriter::import(&location, update(None, &tree, [1; 20])).unwrap();
        let reader = crate::tree::storage_at(&location).unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tree::redb::write::tests::read_only_processes_share_the_tree_and_exclude_a_writer",
            ])
            .env(CHILD_LOCATION, location.as_str())
            .status()
            .unwrap();
        assert!(child.success());
        assert_eq!(
            TreeWriter::open(&location).err().map(|e| e.kind()),
            Some(io::ErrorKind::ResourceBusy)
        );
        drop(reader);
        assert!(TreeWriter::open(&location).unwrap().is_some());
    }

    /// Every row of a `&str`-keyed table of the tree database, read with nothing else open
    fn rows(
        location: &Utf8Path,
        table: redb::TableDefinition<&str, &[u8]>,
    ) -> BTreeMap<String, Vec<u8>> {
        let db = redb::ReadOnlyDatabase::open(super::super::tree_file(location)).unwrap();
        let txn = db.begin_read().unwrap();
        let table = txn.open_table(table).unwrap();
        table
            .iter()
            .unwrap()
            .map(|row| {
                let (k, v) = row.unwrap();
                (k.value().to_string(), v.value().to_vec())
            })
            .collect()
    }

    fn sorted(cpvs: &[Cpv]) -> Vec<String> {
        let mut out: Vec<String> = cpvs.iter().map(Cpv::to_string).collect();
        out.sort();
        out
    }

    #[test]
    fn symlinks_read_and_derive_as_what_they_point_to() {
        let (dir, location) = location();
        let v1 = fixture(&[
            ("app-misc/foo/foo-1.ebuild", "foo 1"),
            ("app-misc/foo/foo-2.ebuild", "-> foo-1.ebuild"),
            ("app-misc/foo/files/p.patch", "-> ../../bar/files/p.patch"),
            ("app-misc/bar/bar-1.ebuild", "bar 1"),
            ("app-misc/bar/files/p.patch", "patch"),
            ("app-misc/out", "-> ../../elsewhere"),
            ("app-misc/loop", "-> loop"),
            ("cross-x/foo", "-> ../app-misc/foo"),
            ("eclass/e.eclass", "e v1"),
            ("eclass/f.eclass", "-> e.eclass"),
        ]);
        TreeWriter::import(&location, update(None, &v1, [1; 20])).unwrap();
        let md5 = |text: &str| md5::compute(text).0.to_vec();
        let ebuilds = rows(&location, EBUILDS);
        assert_eq!(ebuilds["app-misc/foo-2"], md5("foo 1"));
        assert_eq!(ebuilds["cross-x/foo-1"], md5("foo 1"));
        assert_eq!(
            rows(&location, ECLASSES)["f"],
            format!("{:x}", md5::compute("e v1")).into_bytes()
        );

        let storage = super::super::storage_at(&location).unwrap().unwrap();
        let tree = &*storage.tree;
        assert_eq!(read(tree, "app-misc/foo/foo-2.ebuild").unwrap(), "foo 1");
        assert_eq!(read(tree, "cross-x/foo/foo-2.ebuild").unwrap(), "foo 1");
        assert_eq!(read(tree, "app-misc/foo/files/p.patch").unwrap(), "patch");
        assert_eq!(read(tree, "eclass/f.eclass").unwrap(), "e v1");
        assert_eq!(read(tree, "app-misc/out"), None, "nothing outside the tree");
        assert!(tree.read(Utf8Path::new("app-misc/loop")).is_err());
        assert_eq!(
            tree.kind(Utf8Path::new("cross-x/foo")).unwrap(),
            Some(EntryKind::Dir)
        );
        let mut names = tree.list(Utf8Path::new("app-misc")).unwrap().unwrap();
        names.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            names,
            [
                ("bar".into(), EntryKind::Dir),
                ("foo".into(), EntryKind::Dir)
            ],
            "broken links and loops are left out"
        );
        assert_eq!(
            tree.ebuild_index().unwrap().unwrap(),
            [
                "app-misc/bar/bar-1.ebuild",
                "app-misc/foo/foo-1.ebuild",
                "app-misc/foo/foo-2.ebuild",
                "cross-x/foo/foo-1.ebuild",
                "cross-x/foo/foo-2.ebuild",
            ]
            .map(Utf8PathBuf::from)
        );
        let copies = Utf8Path::from_path(dir.path()).unwrap().join("copies");
        let copy = tree
            .checkout(&[Utf8Path::new("app-misc/foo")], Some(&copies))
            .unwrap();
        let patch = copy.join("app-misc/foo/files/p.patch");
        assert!(!patch.symlink_metadata().unwrap().is_symlink());
        assert_eq!(std::fs::read_to_string(patch).unwrap(), "patch");
        drop(storage);

        // The link's target changes, a link becomes a file, a file becomes a link, a link goes.
        let v2 = fixture(&[
            ("app-misc/foo/foo-1.ebuild", "foo 1 edited"),
            ("app-misc/foo/foo-2.ebuild", "foo 2"),
            ("app-misc/foo/files/p.patch", "-> ../../bar/files/p.patch"),
            ("app-misc/bar/bar-1.ebuild", "-> ../foo/foo-1.ebuild"),
            ("app-misc/bar/files/p.patch", "patch"),
            ("eclass/e.eclass", "e v2"),
            ("eclass/f.eclass", "-> e.eclass"),
        ]);
        let mut writer = TreeWriter::open(&location).unwrap().unwrap();
        let summary = writer
            .apply(update(Some((&v1, [1; 20])), &v2, [2; 20]))
            .unwrap();
        drop(writer);
        assert_eq!(
            sorted(&summary.versions_modified),
            ["app-misc/bar-1", "app-misc/foo-1", "app-misc/foo-2"]
        );
        assert_eq!(
            sorted(&summary.versions_removed),
            ["cross-x/foo-1", "cross-x/foo-2"]
        );
        assert!(summary.versions_added.is_empty());
        assert_eq!(
            summary.packages_removed,
            [Cpn::parse("cross-x/foo").unwrap()]
        );
        let ebuilds = rows(&location, EBUILDS);
        assert_eq!(ebuilds["app-misc/bar-1"], md5("foo 1 edited"));
        assert_eq!(ebuilds["app-misc/foo-2"], md5("foo 2"));
        assert!(!ebuilds.contains_key("cross-x/foo-1"));
        assert_eq!(
            rows(&location, ECLASSES)["f"],
            format!("{:x}", md5::compute("e v2")).into_bytes()
        );
        assert_eq!(
            rows(&location, LINKED).into_keys().collect::<Vec<_>>(),
            ["app-misc/bar/bar-1.ebuild", "eclass/f.eclass"]
        );
    }

    /// Links of every shape the filesystem resolves inside the tree, as `fixture` spells them
    const LINK_SHAPES: &[(&str, &str)] = &[
        ("app-misc/foo/foo-1.ebuild", "foo 1"),
        ("app-misc/foo/foo-2.ebuild", "-> foo-1.ebuild"),
        ("app-misc/foo/files/p.patch", "-> ../../bar/files/p.patch"),
        ("app-misc/foo/files/chain", "-> chain2"),
        ("app-misc/foo/files/chain2", "-> ../foo-1.ebuild"),
        ("app-misc/foo/files/dirlink", "-> ../../bar/files/"),
        ("app-misc/bar/bar-1.ebuild", "bar 1"),
        ("app-misc/bar/files/p.patch", "patch"),
        ("app-misc/broken", "-> nothing"),
        ("app-misc/loop", "-> loop"),
        ("app-misc/loopa", "-> loopb"),
        ("app-misc/loopb", "-> loopa"),
        ("cross-x/foo", "-> ../app-misc/foo"),
        ("eclass/e.eclass", "e 1"),
        ("eclass/f.eclass", "-> e.eclass"),
        ("eclass/g.eclass", "-> ./f.eclass"),
    ];

    /// `LINK_SHAPES` written to a real directory, links as links
    fn link_shapes_on_disk(root: &Utf8Path) {
        for (path, text) in LINK_SHAPES {
            let file = root.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            match text.strip_prefix("-> ") {
                Some(target) => std::os::unix::fs::symlink(target, &file).unwrap(),
                None => std::fs::write(&file, text).unwrap(),
            }
        }
    }

    /// What a tree says about `path`: its text, its kind and its children, errors as `Err`
    fn probe(tree: &dyn TreeSource, path: &str) -> String {
        let path = Utf8Path::new(path);
        let read = match tree.read(path) {
            Ok(Some(bytes)) => format!("{:?}", String::from_utf8(bytes).unwrap()),
            Ok(None) => "None".into(),
            Err(_) => "Err".into(),
        };
        let kind = match tree.kind(path) {
            Ok(kind) => format!("{kind:?}"),
            Err(_) => "Err".into(),
        };
        let list = match tree.list(path) {
            Ok(Some(mut names)) => {
                names.sort_by(|a, b| a.0.cmp(&b.0));
                format!("{names:?}")
            }
            Ok(None) => "None".into(),
            Err(_) => "Err".into(),
        };
        format!("{path}: read {read}, kind {kind}, list {list}")
    }

    // Every link that stays inside the tree answers as the checkout's would: through a linked
    // directory, `..` is the physical parent, as the kernel resolves it.
    #[test]
    fn redb_links_answer_as_the_checkout_does() {
        let (dir, location) = location();
        TreeWriter::import(&location, update(None, &fixture(LINK_SHAPES), [1; 20])).unwrap();
        let checkout = Utf8Path::from_path(dir.path()).unwrap().join("checkout");
        link_shapes_on_disk(&checkout);
        let fs = crate::tree::FsTree::new(&checkout);
        let storage = super::super::storage_at(&location).unwrap().unwrap();
        let redb = &*storage.tree;
        for path in [
            "",
            "app-misc",
            "app-misc/foo",
            "app-misc/foo/foo-2.ebuild",
            "app-misc/foo/files",
            "app-misc/foo/files/p.patch",
            "app-misc/foo/files/chain",
            "app-misc/foo/files/dirlink",
            "app-misc/foo/files/dirlink/p.patch",
            "app-misc/foo/files/dirlink/../bar-1.ebuild",
            "app-misc/broken",
            "app-misc/loop",
            "app-misc/loopa",
            "cross-x",
            "cross-x/foo",
            "cross-x/foo/foo-2.ebuild",
            "cross-x/foo/files",
            "cross-x/foo/files/p.patch",
            "cross-x/foo/files/chain",
            "cross-x/foo/files/dirlink/p.patch",
            "eclass",
            "eclass/f.eclass",
            "eclass/g.eclass",
            "eclass/f.eclass/x",
        ] {
            assert_eq!(probe(redb, path), probe(&fs, path));
        }
        // The versions index lists what listing the package directory finds.
        for cpn in [
            "app-misc/foo",
            "app-misc/bar",
            "app-misc/broken",
            "cross-x/foo",
        ] {
            let cpn = Cpn::parse(cpn).unwrap();
            let dir = Utf8PathBuf::from(format!("{}/{}", cpn.category, cpn.package));
            let mut listed: Vec<String> = fs
                .list(&dir)
                .unwrap()
                .unwrap_or_default()
                .into_iter()
                .filter(|(_, kind)| *kind == EntryKind::File)
                .filter_map(|(name, _)| {
                    let stem = name.strip_suffix(".ebuild")?;
                    Some(stem.strip_prefix(&format!("{}-", cpn.package))?.to_string())
                })
                .collect();
            listed.sort();
            let mut indexed = redb.versions(&cpn).unwrap().unwrap();
            indexed.sort();
            assert_eq!(indexed, listed, "{cpn}");
        }
    }

    // A package whose files/ links back to itself builds from a checkout; its copy keeps those
    // links as links rather than nesting copies until the depth limit fails. An empty link target
    // names nothing, as `symlink(2)` would refuse it, and links leaving the tree stay missing.
    #[test]
    fn a_copy_keeps_links_back_into_itself_and_empty_targets_name_nothing() {
        let (dir, location) = location();
        let files = [
            ("app-misc/foo/foo-1.ebuild", "foo 1"),
            ("app-misc/foo/files/self", "-> ."),
            ("app-misc/foo/files/up", "-> .."),
            ("app-misc/foo/files/p.patch", "patch"),
            ("app-misc/foo/files/empty", "-> "),
            ("app-misc/foo/files/abs", "-> /etc/hostname"),
            ("app-misc/foo/files/escape", "-> ../../../../outside"),
            ("cross-x/foo", "-> ../app-misc/foo"),
        ];
        TreeWriter::import(&location, update(None, &fixture(&files), [1; 20])).unwrap();
        let storage = super::super::storage_at(&location).unwrap().unwrap();
        let tree = &*storage.tree;
        assert_eq!(
            read(tree, "app-misc/foo/files/self/p.patch").unwrap(),
            "patch"
        );
        assert_eq!(
            read(tree, "app-misc/foo/files/up/foo-1.ebuild").unwrap(),
            "foo 1"
        );
        for missing in ["empty", "empty/p.patch", "abs", "escape"] {
            let path = format!("app-misc/foo/files/{missing}");
            assert_eq!(
                probe(tree, &path),
                format!("{path}: read None, kind None, list None")
            );
        }
        let mut names = tree
            .list(Utf8Path::new("app-misc/foo/files"))
            .unwrap()
            .unwrap();
        names.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            names,
            [
                ("p.patch".into(), EntryKind::File),
                ("self".into(), EntryKind::Dir),
                ("up".into(), EntryKind::Dir)
            ]
        );

        let copies = Utf8Path::from_path(dir.path()).unwrap().join("copies");
        for pkg in ["app-misc/foo", "cross-x/foo"] {
            let root = tree.checkout(&[Utf8Path::new(pkg)], Some(&copies)).unwrap();
            let files = root.join(pkg).join("files");
            for (link, target) in [("self", "."), ("up", "..")] {
                let link = files.join(link);
                assert!(link.symlink_metadata().unwrap().is_symlink(), "{link}");
                assert_eq!(std::fs::read_link(&link).unwrap().to_str(), Some(target));
            }
            assert_eq!(
                std::fs::read_to_string(files.join("self/up/foo-1.ebuild")).unwrap(),
                "foo 1"
            );
            assert_eq!(
                std::fs::read_to_string(files.join("p.patch")).unwrap(),
                "patch"
            );
            for missing in ["empty", "abs", "escape"] {
                assert!(files.join(missing).symlink_metadata().is_err(), "{missing}");
            }
        }
    }
}
