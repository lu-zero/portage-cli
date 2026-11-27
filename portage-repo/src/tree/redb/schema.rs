//! The tables of the two databases, how values in them are encoded, and the schema versions

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, OnceLock};

use redb::{
    MultimapTableDefinition, ReadTransaction, ReadableMultimapTable, ReadableTable, TableDefinition,
};
use zstd::dict::{DecoderDictionary, EncoderDictionary};
use zstd::zstd_safe::{CCtx, DCtx};

pub(super) const OBJECTS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("objects");
pub(super) const PATHS: TableDefinition<&str, &[u8]> = TableDefinition::new("paths");
pub(super) const META: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");
pub(super) const ECLASSES: TableDefinition<&str, &[u8]> = TableDefinition::new("eclasses");
pub(super) const EBUILDS: TableDefinition<&str, &[u8]> = TableDefinition::new("ebuilds");
/// The md5-cache entries by `cat/PF`, in key order for a whole-cache read: `[oid][stored body]`
pub(super) const ENTRIES: TableDefinition<&str, &[u8]> = TableDefinition::new("entries");
/// The `entries` keys holding each entry blob, for reads by oid (thin pack bases)
pub(super) const ENTRY_OIDS: MultimapTableDefinition<&[u8], &str> =
    MultimapTableDefinition::new("entry_oids");
pub(super) const REFCOUNT: TableDefinition<&[u8], u32> = TableDefinition::new("refcount");
pub(super) const PACKAGES: TableDefinition<&str, &str> = TableDefinition::new("packages");
pub(super) const SYNC_LOG: TableDefinition<u64, &[u8]> = TableDefinition::new("sync_log");
/// Every symlink in the tree, by path
pub(super) const LINKS: TableDefinition<&str, ()> = TableDefinition::new("links");
/// The ebuilds and eclasses reached through a symlink, by the path that reaches them, with their md5
pub(super) const LINKED: TableDefinition<&str, &[u8]> = TableDefinition::new("linked");
/// The zstd dictionaries trained at import, by [`Class`] id
pub(super) const DICTS: TableDefinition<u8, &[u8]> = TableDefinition::new("dicts");

/// `meta.schema` of the tree database
pub(super) const TREE_SCHEMA: &str = "4";

pub(super) const CODEC_RAW: u8 = 0;
pub(super) const CODEC_ZSTD: u8 = 1;
/// zstd with the dictionary of the class whose id follows
pub(super) const CODEC_ZSTD_DICT: u8 = 2;
pub(super) const KIND_TREE: u8 = 2;
pub(super) const KIND_BLOB: u8 = 3;

/// A git object id (SHA-1)
pub type Oid = [u8; 20];

/// The kind of a git object
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectKind {
    /// A commit
    Commit,
    /// A tree
    Tree,
    /// A blob: a file's content, or a symlink's target
    Blob,
    /// An annotated tag
    Tag,
}

impl ObjectKind {
    pub(super) fn byte(self) -> u8 {
        match self {
            ObjectKind::Commit => 1,
            ObjectKind::Tree => KIND_TREE,
            ObjectKind::Blob => KIND_BLOB,
            ObjectKind::Tag => 4,
        }
    }

    pub(super) fn from_byte(byte: u8) -> io::Result<Self> {
        match byte {
            1 => Ok(ObjectKind::Commit),
            KIND_TREE => Ok(ObjectKind::Tree),
            KIND_BLOB => Ok(ObjectKind::Blob),
            4 => Ok(ObjectKind::Tag),
            _ => Err(db_err(format!("unknown object kind {byte}"))),
        }
    }
}

/// Bodies at least this long are compressed; below it zstd's frame costs more than it saves
const COMPRESS_FROM: usize = 64;
const LEVEL: i32 = 3;
/// Dictionary size, zstd's default for training
const DICT_SIZE: usize = 112_640;
/// Samples per class a dictionary is trained on
const MAX_SAMPLES: usize = 4000;

/// The kinds of file a dictionary is trained for: small texts sharing one vocabulary
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Class {
    Ebuild = 1,
    Entry = 2,
    MetadataXml = 3,
    Text = 4,
}

impl Class {
    const ALL: [Class; 4] = [Class::Ebuild, Class::Entry, Class::MetadataXml, Class::Text];

    /// The class of the file at `path`; `None` for Manifests, whose hashes no dictionary shrinks
    pub(super) fn of(path: &str) -> Option<Class> {
        let name = path.rsplit('/').next().unwrap_or(path);
        if md5_cache_key(path).is_some() {
            Some(Class::Entry)
        } else if name == "Manifest" || name.starts_with("Manifest.") {
            None
        } else if name.ends_with(".ebuild") {
            Some(Class::Ebuild)
        } else if name == "metadata.xml" {
            Some(Class::MetadataXml)
        } else {
            Some(Class::Text)
        }
    }

    fn from_id(id: u8) -> Option<Class> {
        Class::ALL.into_iter().find(|c| *c as u8 == id)
    }
}

/// Trained dictionaries as stored, by class
pub(super) type Dictionaries = Vec<(Class, Vec<u8>)>;

/// A dictionary for each class whose samples were enough to train one, from `samples`
pub(super) fn train(samples: &HashMap<Class, Vec<&[u8]>>) -> Dictionaries {
    let mut out = Vec::new();
    for class in Class::ALL {
        let Some(all) = samples.get(&class) else {
            continue;
        };
        // An even spread, the same on every import of the same tree.
        let step = all.len().div_ceil(MAX_SAMPLES).max(1);
        let picked: Vec<&[u8]> = all.iter().step_by(step).copied().collect();
        // Too few or too small samples train nothing: that class keeps plain zstd.
        if let Ok(dict) = zstd::dict::from_samples(&picked, DICT_SIZE) {
            out.push((class, dict));
        }
    }
    out
}

/// The dictionaries of one database, prepared for reading and, in a writer, for writing
pub(super) struct Codecs {
    decoders: Vec<(u8, DecoderDictionary<'static>)>,
    encoders: Vec<(Class, EncoderDictionary<'static>)>,
}

impl Codecs {
    /// From the dictionaries as stored
    pub(super) fn new(dicts: &[(Class, Vec<u8>)], encode: bool) -> Self {
        Codecs {
            decoders: dicts
                .iter()
                .map(|(c, d)| (*c as u8, DecoderDictionary::copy(d)))
                .collect(),
            encoders: match encode {
                true => dicts
                    .iter()
                    .map(|(c, d)| (*c, EncoderDictionary::copy(d, LEVEL)))
                    .collect(),
                false => Vec::new(),
            },
        }
    }

    /// The dictionaries stored in the database read by `txn`
    pub(super) fn load(
        table: &impl ReadableTable<u8, &'static [u8]>,
        encode: bool,
    ) -> io::Result<Self> {
        let mut dicts = Vec::new();
        for row in table.iter().map_err(db_err)? {
            let (id, dict) = row.map_err(db_err)?;
            let class = Class::from_id(id.value())
                .ok_or_else(|| db_err(format!("unknown dictionary {}", id.value())))?;
            dicts.push((class, dict.value().to_vec()));
        }
        Ok(Codecs::new(&dicts, encode))
    }

    /// `body` as stored: kind, codec, and the body raw or compressed, with the dictionary of
    /// `class` when there is one (trees stay raw, as diffs read them often)
    pub(super) fn encode(&self, kind: ObjectKind, class: Option<Class>, body: &[u8]) -> Vec<u8> {
        thread_local! {
            static CCTX: std::cell::RefCell<CCtx<'static>> = std::cell::RefCell::new(CCtx::create());
        }
        let Ok(len) = u32::try_from(body.len()) else {
            return [&[kind.byte(), CODEC_RAW][..], body].concat();
        };
        if kind == ObjectKind::Tree || body.len() < COMPRESS_FROM {
            return [&[kind.byte(), CODEC_RAW][..], body].concat();
        }
        let dict = class.and_then(|c| self.encoders.iter().find(|(k, _)| *k == c));
        let mut packed = Vec::with_capacity(zstd::zstd_safe::compress_bound(body.len()));
        let done = CCTX.with(|cctx| {
            let mut cctx = cctx.borrow_mut();
            match dict {
                Some((_, dict)) => cctx.compress_using_cdict(&mut packed, body, dict.as_cdict()),
                None => cctx.compress(&mut packed, body, LEVEL),
            }
        });
        if done.is_err() || packed.len() + 6 >= body.len() {
            return [&[kind.byte(), CODEC_RAW][..], body].concat();
        }
        let header: &[u8] = match dict {
            Some((class, _)) => &[kind.byte(), CODEC_ZSTD_DICT, *class as u8],
            None => &[kind.byte(), CODEC_ZSTD],
        };
        [header, &len.to_le_bytes(), &packed].concat()
    }

    /// A stored object's kind byte and decoded body
    pub(super) fn decode(&self, stored: &[u8]) -> io::Result<(u8, Vec<u8>)> {
        thread_local! {
            static DCTX: std::cell::RefCell<DCtx<'static>> = std::cell::RefCell::new(DCtx::create());
        }
        let (kind, dict, rest) = match stored {
            [kind, CODEC_RAW, data @ ..] => return Ok((*kind, data.to_vec())),
            [kind, CODEC_ZSTD, rest @ ..] => (*kind, None, rest),
            [kind, CODEC_ZSTD_DICT, id, rest @ ..] => {
                let dict = self.decoders.iter().find(|(k, _)| k == id);
                let dict = dict.ok_or_else(|| db_err(format!("no dictionary {id}")))?;
                (*kind, Some(&dict.1), rest)
            }
            _ => return Err(db_err("malformed stored object")),
        };
        let [a, b, c, d, data @ ..] = rest else {
            return Err(db_err("malformed stored object"));
        };
        let len = u32::from_le_bytes([*a, *b, *c, *d]) as usize;
        let mut out = Vec::with_capacity(len);
        DCTX.with(|dctx| {
            let mut dctx = dctx.borrow_mut();
            match dict {
                Some(dict) => dctx.decompress_using_ddict(&mut out, data, dict.as_ddict()),
                None => dctx.decompress(&mut out, data),
            }
        })
        .map_err(|code| db_err(zstd::zstd_safe::get_error_name(code)))?;
        Ok((kind, out))
    }
}

/// The tables an object is read from, in one read transaction: `objects`, and `entries` for the
/// md5-cache blobs, which are stored there by key instead
pub(super) struct Objects {
    objects: redb::ReadOnlyTable<&'static [u8], &'static [u8]>,
    entry_oids: redb::ReadOnlyMultimapTable<&'static [u8], &'static str>,
    entries: redb::ReadOnlyTable<&'static str, &'static [u8]>,
    codecs: Arc<Codecs>,
}

impl Objects {
    pub(super) fn open(txn: &ReadTransaction, codecs: &Arc<Codecs>) -> io::Result<Self> {
        Ok(Objects {
            objects: txn.open_table(OBJECTS).map_err(db_err)?,
            entry_oids: txn.open_multimap_table(ENTRY_OIDS).map_err(db_err)?,
            entries: txn.open_table(ENTRIES).map_err(db_err)?,
            codecs: Arc::clone(codecs),
        })
    }

    /// The object `oid` decoded, with its kind byte
    pub(super) fn get(&self, oid: &Oid) -> io::Result<Option<(u8, Vec<u8>)>> {
        stored_object(
            &self.objects,
            &self.entry_oids,
            &self.entries,
            oid,
            |stored| self.codecs.decode(stored),
        )
    }
}

/// `with` the stored body of `oid`, from `objects` or, for an md5-cache entry blob, `entries`
pub(super) fn stored_object<R>(
    objects: &impl ReadableTable<&'static [u8], &'static [u8]>,
    entry_oids: &impl ReadableMultimapTable<&'static [u8], &'static str>,
    entries: &impl ReadableTable<&'static str, &'static [u8]>,
    oid: &Oid,
    with: impl FnOnce(&[u8]) -> io::Result<R>,
) -> io::Result<Option<R>> {
    if let Some(stored) = objects.get(&oid[..]).map_err(db_err)? {
        return with(stored.value()).map(Some);
    }
    let Some(key) = entry_oids.get(&oid[..]).map_err(db_err)?.next() else {
        return Ok(None);
    };
    let key = key.map_err(db_err)?;
    match entries.get(key.value()).map_err(db_err)? {
        Some(row) => with(entry_body(row.value())?).map(Some),
        None => Err(db_err(format!("{}: entry missing", key.value()))),
    }
}

/// The stored body of an `entries` row, after its oid
pub(super) fn entry_body(row: &[u8]) -> io::Result<&[u8]> {
    row.get(20..).ok_or_else(|| db_err("malformed entry row"))
}

/// Where the md5-cache files are in the tree
pub(super) const MD5_CACHE_DIR: &str = "metadata/md5-cache/";

/// `cat/PF` of an md5-cache entry's path; `None` for anything else, Manifests included
pub(super) fn md5_cache_key(path: &str) -> Option<&str> {
    let rest = path.strip_prefix(MD5_CACHE_DIR)?;
    let (_, name) = rest.split_once('/')?;
    (!name.contains('/') && !name.starts_with("Manifest")).then_some(rest)
}

pub(super) fn db_err(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

/// A path whose symlinks nest past [`MAX_LINKS`]: it names nothing, as `ELOOP` does, unlike a failed read
#[derive(Debug)]
pub(super) struct LinkLoop(String);

impl std::fmt::Display for LinkLoop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: too many levels of symbolic links", self.0)
    }
}

impl std::error::Error for LinkLoop {}

/// Whether `e` is a [`LinkLoop`]
pub(super) fn is_link_loop(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<LinkLoop>())
}

/// An open failure; one on a database another em holds says so (a writer excludes readers)
pub(super) fn open_err(e: redb::DatabaseError, holder: &str) -> io::Error {
    match e {
        redb::DatabaseError::DatabaseAlreadyOpen => io::Error::new(
            io::ErrorKind::ResourceBusy,
            format!("{holder} has it open, try again when it finishes"),
        ),
        // Read-only, a file a writer left unfinished cannot be repaired.
        redb::DatabaseError::RepairAborted => {
            db_err("a write to it was interrupted; `em sync` repairs it")
        }
        e => db_err(e),
    }
}

/// `e`, prefixed with the database it happened in
pub(super) fn in_file(file: &camino::Utf8Path, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("{file}: {e}"))
}

/// Fail unless `meta.schema` is `expected`: a database of another layout would read as garbage
pub(super) fn check_schema(txn: &ReadTransaction, expected: &str) -> io::Result<()> {
    let meta = txn.open_table(META).map_err(db_err)?;
    let found = meta.get("schema").map_err(db_err)?;
    match found.as_ref().map(|v| v.value()) {
        Some(v) if v == expected.as_bytes() => Ok(()),
        Some(v) => Err(db_err(format!(
            "schema {}, em reads {expected}",
            String::from_utf8_lossy(v)
        ))),
        None => Err(db_err("no schema recorded")),
    }
}

/// The git mode of a directory entry
pub(super) const MODE_DIR: &[u8] = b"40000";
/// The git mode of a symlink entry
pub(super) const MODE_LINK: &[u8] = b"120000";
/// Whether a `paths` value, `[mode u16 BE][oid]`, is a symlink's
pub(super) fn row_is_link(row: &[u8]) -> bool {
    row.get(..2) == Some(&0o120000u16.to_be_bytes()[..])
}

/// Symlinks followed for one path before it counts as a loop, as Linux's `ELOOP`
const MAX_LINKS: usize = 40;

/// The git mode and oid at `rel` in the tree `root`, following the symlinks along it as a
/// filesystem would (the last component's only when `follow_last`); `None` when nothing is there
/// or a link points outside the tree, which has nothing beyond its root
pub(super) fn resolve<B: ObjectBody>(
    root: &Oid,
    rel: &str,
    follow_last: bool,
    object: impl Fn(&Oid) -> io::Result<Option<(u8, B)>>,
) -> io::Result<Option<(Vec<u8>, Oid)>> {
    let parts = |path: &str| -> Vec<String> {
        path.split('/')
            .rev()
            .filter(|p| !p.is_empty())
            .map(String::from)
            .collect()
    };
    // Components still to walk, the next one last; the directories walked, the root first.
    let mut pending = parts(rel);
    let mut dirs = vec![*root];
    let mut found = (MODE_DIR.to_vec(), *root);
    let mut links = 0;
    while let Some(part) = pending.pop() {
        if found.0 != MODE_DIR {
            return Ok(None);
        }
        let parent = dirs[dirs.len() - 1];
        match part.as_str() {
            "." => continue,
            ".." => {
                if dirs.len() == 1 {
                    return Ok(None);
                }
                dirs.pop();
                found = (MODE_DIR.to_vec(), dirs[dirs.len() - 1]);
                continue;
            }
            _ => {}
        }
        let Some((KIND_TREE, data)) = object(&parent)? else {
            return Ok(None);
        };
        let Some(entry) = data.entry(part.as_bytes()) else {
            return Ok(None);
        };
        if entry.mode == MODE_LINK && (follow_last || !pending.is_empty()) {
            links += 1;
            if links > MAX_LINKS {
                return Err(io::Error::other(LinkLoop(rel.to_string())));
            }
            let Some((KIND_BLOB, target)) = object(entry.oid)? else {
                return Err(db_err(format!(
                    "{rel}: link {} missing",
                    hex::encode(entry.oid)
                )));
            };
            match std::str::from_utf8(target.as_ref()) {
                // An empty target names nothing (`ENOENT`), not the link's own directory.
                Ok(target) if !target.is_empty() && !target.starts_with('/') => {
                    pending.extend(parts(target))
                }
                _ => return Ok(None),
            }
            found = (MODE_DIR.to_vec(), parent);
            continue;
        }
        if entry.mode == MODE_DIR {
            dirs.push(*entry.oid);
        }
        found = (entry.mode.to_vec(), *entry.oid);
    }
    Ok(Some(found))
}

pub(super) struct TreeEntry<'a> {
    pub(super) mode: &'a [u8],
    pub(super) name: &'a [u8],
    pub(super) oid: &'a Oid,
}

/// The entry at the start of `data`, and the length it takes
fn entry_at(data: &[u8]) -> Option<(TreeEntry<'_>, usize)> {
    let sp = data.iter().position(|&b| b == b' ')?;
    let nul = sp + data[sp..].iter().position(|&b| b == 0)?;
    let oid: &Oid = data.get(nul + 1..nul + 21)?.try_into().ok()?;
    let entry = TreeEntry {
        mode: &data[..sp],
        name: &data[sp + 1..nul],
        oid,
    };
    Some((entry, nul + 21))
}

/// Whether a tree entry may be called `name`: the others would land outside the directory, or make it a git repository
pub(super) fn safe_entry_name(name: &[u8]) -> bool {
    !(name.is_empty()
        || name == b"."
        || name == b".."
        || name.contains(&b'/')
        || name.eq_ignore_ascii_case(b".git"))
}

/// The entries of a git tree object body: `<octal mode> <name>\0<20-byte oid>`, repeated
pub(super) fn tree_entries(mut data: &[u8]) -> impl Iterator<Item = TreeEntry<'_>> {
    std::iter::from_fn(move || {
        let (entry, len) = entry_at(data)?;
        data = &data[len..];
        Some(entry)
    })
}

/// A decoded object body, and how to find a name in it when it is a tree
pub(super) trait ObjectBody: AsRef<[u8]> {
    /// The tree entry called `name`
    fn entry(&self, name: &[u8]) -> Option<TreeEntry<'_>> {
        tree_entries(self.as_ref()).find(|e| e.name == name)
    }
}

impl ObjectBody for Vec<u8> {}

/// A tree object body with its entries' offsets in name order, for lookups by binary search
pub(super) struct IndexedTree {
    data: Box<[u8]>,
    /// Built on the first lookup: a listing never needs it
    by_name: OnceLock<Box<[u32]>>,
}

impl IndexedTree {
    pub(super) fn new(data: Vec<u8>) -> Self {
        IndexedTree {
            data: data.into_boxed_slice(),
            by_name: OnceLock::new(),
        }
    }

    fn by_name(&self) -> &[u32] {
        self.by_name.get_or_init(|| {
            let data = &self.data;
            let mut by_name = Vec::new();
            let mut at = 0;
            while let Some((_, len)) = data.get(at..).and_then(entry_at) {
                by_name.extend(u32::try_from(at).ok());
                at += len;
            }
            let name = |off: &u32| entry_at(&data[*off as usize..]).map(|(e, _)| e.name);
            // Git orders a directory as if its name ended in `/`; plain byte order is what a search needs.
            by_name.sort_by(|a, b| name(a).cmp(&name(b)));
            by_name.into_boxed_slice()
        })
    }
}

impl AsRef<[u8]> for IndexedTree {
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}

impl ObjectBody for IndexedTree {
    fn entry(&self, name: &[u8]) -> Option<TreeEntry<'_>> {
        let at = |off: &u32| entry_at(&self.data[*off as usize..]).map(|(e, _)| e);
        let by_name = self.by_name();
        let found = by_name
            .binary_search_by(|off| at(off).map_or(&[][..], |e| e.name).cmp(name))
            .ok()?;
        at(&by_name[found])
    }
}

#[cfg(test)]
mod tests {
    use redb::ReadableDatabase as _;

    use super::*;

    #[test]
    fn a_trained_dictionary_round_trips_and_is_needed_to_read_back() {
        let texts: Vec<String> = (0..400)
            .map(|i| {
                format!(
                    "# Copyright 1999-2026 Gentoo Authors\nEAPI=8\ninherit cmake\n\
                     DESCRIPTION=\"Package number {i}\"\nHOMEPAGE=\"https://example.org/p{i}\"\n\
                     LICENSE=\"GPL-2\"\nSLOT=\"0\"\nKEYWORDS=\"~amd64 ~arm64\"\n"
                )
            })
            .collect();
        let samples =
            HashMap::from([(Class::Ebuild, texts.iter().map(|t| t.as_bytes()).collect())]);
        let trained = train(&samples);
        assert_eq!(
            trained.iter().map(|(c, _)| *c).collect::<Vec<_>>(),
            [Class::Ebuild]
        );
        let codecs = Codecs::new(&trained, true);
        let body = texts[7].as_bytes();
        let stored = codecs.encode(ObjectKind::Blob, Some(Class::Ebuild), body);
        assert_eq!(
            stored[..3],
            [KIND_BLOB, CODEC_ZSTD_DICT, Class::Ebuild as u8]
        );
        assert!(
            stored.len() < body.len() / 2,
            "{} of {}",
            stored.len(),
            body.len()
        );
        assert_eq!(codecs.decode(&stored).unwrap(), (KIND_BLOB, body.to_vec()));
        assert!(Codecs::new(&[], false).decode(&stored).is_err());
        // A class without a dictionary keeps plain zstd.
        let long = texts[..8].concat();
        let plain = codecs.encode(ObjectKind::Blob, Some(Class::Text), long.as_bytes());
        assert_eq!(plain[..2], [KIND_BLOB, CODEC_ZSTD]);
        assert_eq!(codecs.decode(&plain).unwrap().1, long.as_bytes());
    }

    #[test]
    fn an_indexed_tree_finds_every_name_whatever_order_git_wrote() {
        // Git order: a directory sorts as `a/`, after `a-c` and `a.b`; plain byte order puts it first.
        let mut body = Vec::new();
        for (mode, name, oid) in [
            ("100644", "a-c", 1),
            ("100644", "a.b", 2),
            ("40000", "a", 3),
            ("100644", "b", 4),
        ] {
            body.extend_from_slice(format!("{mode} {name}\0").as_bytes());
            body.extend_from_slice(&[oid; 20]);
        }
        let tree = IndexedTree::new(body.clone());
        for name in ["a", "a-c", "a.b", "b"] {
            let (indexed, scanned) = (tree.entry(name.as_bytes()), body.entry(name.as_bytes()));
            let indexed = indexed.map(|e| *e.oid);
            assert!(indexed.is_some(), "{name}");
            assert_eq!(indexed, scanned.map(|e| *e.oid), "{name}");
        }
        assert!(tree.entry(b"a/").is_none());
        assert!(tree.entry(b"c").is_none());
    }

    #[test]
    fn a_database_of_another_schema_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let db = redb::Database::create(dir.path().join("t.redb")).unwrap();
        let check = |schema: Option<&str>| {
            let txn = db.begin_write().unwrap();
            {
                let mut meta = txn.open_table(META).unwrap();
                match schema {
                    Some(s) => meta.insert("schema", s.as_bytes()).map(drop).unwrap(),
                    None => meta.remove("schema").map(drop).unwrap(),
                }
            }
            txn.commit().unwrap();
            check_schema(&db.begin_read().unwrap(), TREE_SCHEMA)
        };
        assert!(check(Some(TREE_SCHEMA)).is_ok());
        let err = check(Some("1")).unwrap_err().to_string();
        assert_eq!(err, "schema 1, em reads 4");
        assert!(check(None).is_err());
    }
}
