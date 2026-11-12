use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use camino::{Utf8Path, Utf8PathBuf};

use gentoo_core::Arch;
use jwalk::WalkDir;
use portage_atom::interner::{DefaultInterner, Interned};
use portage_atom::{Cpn, Cpv, Dep};
use portage_metadata::{CacheEntry, Eapi};

use super::category::Categories;
use super::ebuild::Ebuild;
use crate::metadata_cache::{DirMetadataCache, MemoryMetadataCache, MetadataCache};
use crate::tree::{
    EbuildFile, EntryKind, EntrySource, Storage, TreeSource, content_lines, read_text, tree_lines,
    tree_names,
};

type EbuildFilter = dyn Fn(&Ebuild) -> bool + Send + Sync;

/// Lazy, composable ebuild discovery over a repository tree
///
/// Wraps a [`jwalk::WalkDir`] builder and an optional filter closure.
/// Nothing is walked until [`IntoIterator::into_iter`] or a collecting
/// method is called. The filter is applied during iteration, not upfront.
///
/// ```
/// # use portage_repo::Repository;
/// # fn demo(repo: Repository) {
/// // iterate lazily
/// for ebuild in repo.ebuilds().unwrap() {
///     println!("{}", ebuild.cpv());
/// }
///
/// // filter + collect
/// let ebuilds = repo.ebuilds()
///     .unwrap()
///     .filter(|eb| eb.category() == "dev-util")
///     .collect_vec();
/// # }
/// ```
pub struct Ebuilds {
    found: Found,
    source: EbuildSource,
    filter: Option<Arc<EbuildFilter>>,
}

/// How the ebuilds are found: walking the checkout, or from the backend's index
enum Found {
    Walk(WalkDir),
    Listed(Vec<Ebuild>),
}

/// The repository the walked ebuilds belong to: its checkout root and its tree
#[derive(Clone)]
struct EbuildSource {
    root: Utf8PathBuf,
    tree: Arc<dyn TreeSource>,
}

/// Concrete iterator produced by [`Ebuilds::into_iter`]
///
/// Holds the jwalk `DirEntryIter` and converts each entry
/// to an [`Ebuild`] on the fly, applying the optional filter.
pub struct EbuildsIter {
    inner: FoundIter,
    source: EbuildSource,
    filter: Option<Arc<EbuildFilter>>,
}

enum FoundIter {
    Walk(jwalk::DirEntryIter<((), ())>),
    Listed(std::vec::IntoIter<Ebuild>),
}

impl Ebuilds {
    fn new(found: Found, source: EbuildSource) -> Self {
        Self {
            found,
            source,
            filter: None,
        }
    }

    /// Retain only ebuilds matching the predicate
    ///
    /// Consuming: call `.filter(...)` repeatedly to chain predicates.
    pub fn filter<F>(mut self, f: F) -> Self
    where
        F: Fn(&Ebuild) -> bool + Send + Sync + 'static,
    {
        self.filter = Some(Arc::new(f));
        self
    }

    /// Collect all matching ebuilds into a sorted `Vec`
    pub fn collect_vec(self) -> Vec<Ebuild> {
        let mut v: Vec<Ebuild> = self.into_iter().collect();
        v.sort_by(|a, b| a.cpv().cmp(b.cpv()));
        v
    }
}

fn dir_entry_to_ebuild(
    entry: jwalk::Result<jwalk::DirEntry<((), ())>>,
    source: &EbuildSource,
) -> Option<Ebuild> {
    let entry = entry.ok()?;
    let path: Utf8PathBuf = entry.path().try_into().ok()?;
    let stem = path.file_name()?.strip_suffix(".ebuild")?;
    let cat_name = path.parent()?.parent()?.file_name()?;

    let mut cpv_str = String::with_capacity(cat_name.len() + 1 + stem.len());
    cpv_str.push_str(cat_name);
    cpv_str.push('/');
    cpv_str.push_str(stem);
    let cpv = Cpv::parse(&cpv_str).ok()?;
    let rel = path.strip_prefix(&source.root).ok()?.to_path_buf();
    Some(Ebuild::in_tree(cpv, path, source.tree.clone(), rel))
}

impl IntoIterator for Ebuilds {
    type Item = Ebuild;
    type IntoIter = EbuildsIter;

    fn into_iter(self) -> EbuildsIter {
        let inner = match self.found {
            Found::Walk(walker) => FoundIter::Walk(walker.into_iter()),
            Found::Listed(ebuilds) => FoundIter::Listed(ebuilds.into_iter()),
        };
        EbuildsIter {
            inner,
            source: self.source,
            filter: self.filter,
        }
    }
}

impl Iterator for EbuildsIter {
    type Item = Ebuild;

    fn next(&mut self) -> Option<Ebuild> {
        loop {
            let ebuild = match &mut self.inner {
                FoundIter::Walk(walk) => dir_entry_to_ebuild(walk.next()?, &self.source)?,
                FoundIter::Listed(listed) => listed.next()?,
            };
            match &self.filter {
                Some(f) if !f(&ebuild) => continue,
                _ => return Some(ebuild),
            }
        }
    }
}

/// Lazy iterator over every `metadata/md5-cache/{cat}/{name-version}` file
///
/// Produced by [`Repository::cache_entries`]. Each item is a `(Cpv, …)`
/// tuple; the second element is the parsed entry or the I/O / parse error
/// for that specific file.
pub struct CacheEntries {
    walker: WalkDir,
}

/// Concrete iterator produced by [`CacheEntries::into_iter`]
pub struct CacheEntriesIter {
    inner: jwalk::DirEntryIter<((), ())>,
}

fn dir_entry_to_cache(
    entry: jwalk::Result<jwalk::DirEntry<((), ())>>,
) -> Option<(Cpv, Result<CacheEntry>)> {
    let entry = entry.ok()?;
    if !entry.file_type().is_file() {
        return None;
    }
    let path: Utf8PathBuf = entry.path().try_into().ok()?;
    let stem = path.file_name()?;
    let cat_name = path.parent()?.file_name()?;

    let mut cpv_str = String::with_capacity(cat_name.len() + 1 + stem.len());
    cpv_str.push_str(cat_name);
    cpv_str.push('/');
    cpv_str.push_str(stem);
    let cpv = Cpv::parse(&cpv_str).ok()?;

    let result = match std::fs::read_to_string(&path) {
        Ok(contents) => CacheEntry::parse(&contents).map_err(Error::from),
        Err(e) => Err(util::io_err(&path, e)),
    };
    Some((cpv, result))
}

impl IntoIterator for CacheEntries {
    type Item = (Cpv, Result<CacheEntry>);
    type IntoIter = CacheEntriesIter;

    fn into_iter(self) -> CacheEntriesIter {
        CacheEntriesIter {
            inner: self.walker.into_iter(),
        }
    }
}

impl Iterator for CacheEntriesIter {
    type Item = (Cpv, Result<CacheEntry>);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(item) = dir_entry_to_cache(self.inner.next()?) {
                return Some(item);
            }
        }
    }
}

/// A single package-move or slot-move entry from `profiles/updates/`
///
/// See [PMS 4.4.4](https://projects.gentoo.org/pms/9/pms.html#profiles-updates).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileUpdate {
    /// `move <old> <new>` — package renamed
    Move {
        /// Old category/package name
        old: Cpn,
        /// New category/package name
        new: Cpn,
    },
    /// `slotmove <dep> <old_slot> <new_slot>` — slot renamed
    SlotMove {
        /// Atom (possibly versioned) identifying affected packages
        ///
        /// Boxed to keep the enum near [`ProfileUpdate::Move`]'s size.
        dep: Box<Dep>,
        /// Old slot value
        old_slot: String,
        /// New slot value
        new_slot: String,
    },
}

use super::category::Category;
use super::layout::LayoutConf;
use super::package::Package;
use super::profile::{Profile, ProfileDesc, ProfileStack};
use super::use_expand::UseExpand;
use super::util;
use crate::error::{Error, Result};

/// A Gentoo ebuild repository
///
/// This is the main entry point for the crate. It eagerly loads `layout.conf`
/// and the repository name, while category/package enumeration is lazy.
///
/// See [PMS 4 — Tree Layout](https://projects.gentoo.org/pms/9/pms.html#tree-layout).
///
/// Construct with [`Repository::builder`]: secondary metadata cache is required
/// (in-memory for tests, directory under XDG for production).
#[derive(Clone)]
pub struct Repository {
    path: Utf8PathBuf,
    tree: Arc<dyn TreeSource>,
    entry_source: Arc<dyn EntrySource>,
    layout: LayoutConf,
    name: Interned<DefaultInterner>,
    arch_cache: Vec<Arch>,
    /// In-tree `metadata/md5-cache` (usually a [`DirMetadataCache`])
    primary: Arc<dyn MetadataCache>,
    /// Always-present writable store for lazy overlay metadata / unprivileged writes
    secondary: Arc<dyn MetadataCache>,
    /// Directory backing `secondary`, when it is a durable on-disk store
    /// `None` for in-memory/custom stores, which have nowhere to keep a
    /// sidecar index.
    secondary_dir: Option<Utf8PathBuf>,
    /// Resolved master repositories (from repos.conf's `masters =`, or
    /// `metadata/layout.conf`'s own `masters =` as a fallback), set once at
    /// open time by [`RepositoryBuilder::open_with_masters`] —
    /// empty otherwise. Owned here (not threaded as a side parameter through
    /// every consumer) so `ebuilds`/`find_cpns`/`is_fresh_cached` can't be
    /// called with a mismatched or stale masters list.
    masters: Vec<Repository>,
    /// Under which copies of a tree stored elsewhere are made for builds
    checkout_root: Option<Utf8PathBuf>,
}

impl std::fmt::Debug for Repository {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Repository")
            .field("path", &self.path)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// How the builder materialises the writable secondary metadata cache
#[derive(Clone)]
enum SecondarySpec {
    /// Ephemeral (tests)
    Memory,
    /// Durable disk: `root.join(repo.name())` after the tree name is known
    UserRoot(Utf8PathBuf),
    /// Pre-built store
    Custom(Arc<dyn MetadataCache>),
}

/// Builder for [`Repository`]: requires a secondary metadata cache before open
///
/// ```no_run
/// use portage_repo::Repository;
/// let repo = Repository::builder()
///     .in_memory_cache()
///     .open("/var/db/repos/gentoo")
///     .unwrap();
/// ```
///
/// Production: `builder().user_cache_root(app_md5_cache_root).open(tree)`.
#[derive(Clone, Default)]
pub struct RepositoryBuilder {
    secondary: Option<SecondarySpec>,
    storage: Option<Storage>,
    checkouts: Option<Utf8PathBuf>,
}

impl RepositoryBuilder {
    /// In-memory secondary (tests / ephemeral). Always writable, not durable
    pub fn in_memory_cache(mut self) -> Self {
        self.secondary = Some(SecondarySpec::Memory);
        self
    }

    /// Durable secondary at `root/<repo-name>/` (name from the tree)
    ///
    /// Pass only the app-level root (e.g. `$XDG_CACHE_HOME/em/md5-cache`).
    /// [`Repository::write_cache_entry`] prefers in-tree primary, then this
    /// secondary — the same policy `em regen` uses without re-deriving paths.
    pub fn user_cache_root(mut self, root: impl Into<Utf8PathBuf>) -> Self {
        self.secondary = Some(SecondarySpec::UserRoot(root.into()));
        self
    }

    /// Pre-built secondary (exact dir via [`DirMetadataCache`], custom, …)
    pub fn cache(mut self, cache: impl MetadataCache + 'static) -> Self {
        self.secondary = Some(SecondarySpec::Custom(Arc::new(cache)));
        self
    }

    /// Read the tree, entries and primary cache from `storage` instead of the checkout
    pub fn storage(mut self, storage: Storage) -> Self {
        self.storage = Some(storage);
        self
    }

    /// Builds from a repository stored elsewhere than a checkout use copies of its package
    /// directories at `root/<location>/<tree>`, masters' included
    pub fn checkout_root(mut self, root: impl Into<Utf8PathBuf>) -> Self {
        self.checkouts = Some(root.into());
        self
    }

    /// Open an ebuild repository at `path`
    pub fn open(self, path: impl Into<PathBuf>) -> Result<Repository> {
        let spec = self.secondary.ok_or(Error::BuilderMissingSecondary)?;
        Repository::open_with_secondary(path, spec, self.storage, self.checkouts.as_deref())
    }

    /// Open a repository and resolve masters from `repos_dir`
    ///
    /// `masters_override` is the repos.conf-parsed `masters =` for this
    /// repo, if any: repos.conf wins over `layout.conf`'s own `masters =`
    /// whenever it declares anything (matching real portage), since many
    /// hand-maintained overlays set masters only in repos.conf. Pass `None`
    /// when the caller has no repos.conf entry (e.g. a nested master's own
    /// masters, which fall back to *that* repo's layout.conf instead).
    ///
    /// `default_master`: if neither source declares anything, fall back to
    /// this name — real portage defaults every non-main repo with zero
    /// declared masters to the main repo, not to no masters at all. Pass
    /// `None` for the main repo itself and for a nested master's own
    /// masters (not re-applied recursively).
    ///
    /// Masters share `UserRoot` (same root, per-name dirs) or get a fresh
    /// in-memory secondary for `Memory` / `Custom`. The returned `Repository`
    /// owns its resolved masters (see [`Repository::masters`]).
    pub fn open_with_masters(
        self,
        path: impl Into<PathBuf>,
        repos_dir: impl AsRef<Path>,
        masters_override: Option<&[String]>,
        default_master: Option<&str>,
    ) -> Result<Repository> {
        let spec = self.secondary.ok_or(Error::BuilderMissingSecondary)?;
        let checkouts = self.checkouts.as_deref();
        let mut repo =
            Repository::open_with_secondary(path, spec.clone(), self.storage, checkouts)?;
        let mut masters: Vec<Repository> = Vec::new();
        let mut seen = HashSet::new();
        seen.insert(repo.name().to_string());
        Repository::resolve_masters_with_spec(
            &repo,
            repos_dir.as_ref(),
            &mut masters,
            &mut seen,
            &spec,
            masters_override,
            default_master,
        )?;
        repo.masters = masters;
        Ok(repo)
    }
}

impl Repository {
    /// Start a builder (secondary cache is required before [`RepositoryBuilder::open`])
    pub fn builder() -> RepositoryBuilder {
        RepositoryBuilder::default()
    }

    fn open_with_secondary(
        path: impl Into<PathBuf>,
        secondary_spec: SecondarySpec,
        storage: Option<Storage>,
        checkouts: Option<&Utf8Path>,
    ) -> Result<Self> {
        let std_path = path.into();
        let path = Utf8PathBuf::from_path_buf(std_path).map_err(Error::InvalidRepository)?;
        // A repository stored elsewhere needs no checkout at its location.
        if storage.is_none() && !crate::tree::is_repository(&path) && !path.is_dir() {
            return Err(Error::InvalidRepository(path.into_std_path_buf()));
        }
        let Storage {
            tree,
            entries: entry_source,
            primary,
        } = match storage {
            Some(storage) => storage,
            None => crate::tree::storage_at(&path).map_err(|e| util::io_err(&path, e))?,
        };
        let layout = match read_text(&*tree, "metadata/layout.conf")? {
            Some(text) => LayoutConf::parse(&text)?,
            None => {
                return Err(Error::InvalidLayout(
                    "metadata/layout.conf not found".into(),
                ));
            }
        };

        let name = match read_text(&*tree, "profiles/repo_name")?
            .as_deref()
            .and_then(|t| content_lines(t).next())
        {
            Some(name) => name.to_string(),
            None => format!("x-{}", path.file_name().unwrap_or_default()),
        };
        let interned_name = Interned::<DefaultInterner>::intern(&name);

        let arch_cache: Vec<Arch> = tree_lines(&*tree, "profiles/arch.list")
            .unwrap_or_default()
            .into_iter()
            .map(|s| Arch::intern(&s))
            .collect();

        let secondary_dir = match &secondary_spec {
            SecondarySpec::UserRoot(root) => Some(root.join(&name)),
            SecondarySpec::Memory | SecondarySpec::Custom(_) => None,
        };
        let secondary = materialise_secondary(&name, secondary_spec);

        Ok(Repository {
            path,
            tree,
            entry_source,
            layout,
            name: interned_name,
            arch_cache,
            primary,
            secondary,
            secondary_dir,
            masters: Vec::new(),
            checkout_root: checkouts.map(Utf8Path::to_owned),
        })
    }

    fn resolve_masters_with_spec(
        repo: &Repository,
        repos_dir: &Path,
        out: &mut Vec<Repository>,
        seen: &mut HashSet<String>,
        spec: &SecondarySpec,
        masters_override: Option<&[String]>,
        default_master: Option<&str>,
    ) -> Result<()> {
        // repos.conf wins whenever it declares `masters =` at all (even
        // empty, to explicitly opt out); layout.conf is only a fallback
        // for repos with no repos.conf entry to override it — see
        // `RepositoryBuilder::open_with_masters`. If neither declares
        // anything, `default_master` (the main repo) is what's left.
        let owned_names;
        let master_names: &[String] = match masters_override {
            Some(names) => names,
            None => {
                let layout_masters = repo.layout().masters.clone();
                if layout_masters.is_empty()
                    && let Some(dm) = default_master
                {
                    owned_names = vec![dm.to_string()];
                    &owned_names
                } else {
                    owned_names = layout_masters;
                    &owned_names
                }
            }
        };
        for master_name in master_names {
            if !seen.insert(master_name.clone()) {
                continue;
            }
            let master_path = repos_dir.join(master_name);
            let master_spec = match spec {
                SecondarySpec::UserRoot(root) => SecondarySpec::UserRoot(root.clone()),
                SecondarySpec::Memory | SecondarySpec::Custom(_) => SecondarySpec::Memory,
            };
            let checkouts = repo.checkout_root.as_deref();
            let master = Self::open_with_secondary(master_path, master_spec, None, checkouts)?;
            Self::resolve_masters_with_spec(&master, repos_dir, out, seen, spec, None, None)?;
            out.push(master);
        }
        Ok(())
    }

    /// Every valid metadata entry, answered by the repository's storage backend
    pub async fn entries(&self) -> Vec<(Cpv, CacheEntry)> {
        self.entry_source.entries(self).await
    }

    /// Valid metadata entries of only `ebuilds`, answered by the storage backend: the cost is
    /// that of those ebuilds, not of the whole repository as with [`Repository::entries`]
    pub async fn ebuild_entries(&self, ebuilds: Vec<Ebuild>) -> Vec<(Cpv, CacheEntry)> {
        self.entry_source.ebuild_entries(self, ebuilds).await
    }

    /// How the repository's metadata entries are produced
    pub(crate) fn entry_source(&self) -> &dyn EntrySource {
        &*self.entry_source
    }

    /// Where the repository's files are read from
    pub fn tree(&self) -> &dyn TreeSource {
        &*self.tree
    }

    /// Absolute path to the repository root
    pub fn path(&self) -> &Utf8Path {
        &self.path
    }

    /// Whether the repository lives somewhere other than a checkout at [`Self::path`], so
    /// writers that target its directory must not run
    pub fn stored_elsewhere(&self) -> bool {
        !self.tree.is_checkout()
    }

    /// Where copies of this repository go, keyed by its location so two trees sharing a name
    /// (the host's and a stage's) never prune each other
    fn copies_dir(&self) -> Option<Utf8PathBuf> {
        let root = self.checkout_root.as_ref()?;
        Some(root.join(self.path.strip_prefix("/").unwrap_or(&self.path)))
    }

    /// `cpv`'s ebuild, for a build to make real with [`EbuildFile::checkout`]
    pub fn ebuild_file(&self, cpv: &Cpv) -> EbuildFile {
        let rel = Utf8PathBuf::from(format!(
            "{}/{}/{}-{}.ebuild",
            cpv.cpn.category, cpv.cpn.package, cpv.cpn.package, cpv.version
        ));
        EbuildFile::new(
            Arc::clone(&self.tree),
            self.copies_dir(),
            rel,
            self.path.clone(),
        )
    }

    /// The tree to search for eclasses; `None` when it has no `eclass/` directory
    pub(crate) fn eclass_tree(&self) -> Option<Arc<dyn TreeSource>> {
        let kind = self.tree.kind(Utf8Path::new("eclass"));
        matches!(kind, Ok(Some(crate::tree::EntryKind::Dir))).then(|| Arc::clone(&self.tree))
    }

    /// Resolved master repositories, set by [`RepositoryBuilder::open_with_masters`]
    /// — empty for a repo opened with the plain [`RepositoryBuilder::open`],
    /// or one with no `masters =` entry in `metadata/layout.conf`.
    pub fn masters(&self) -> &[Repository] {
        &self.masters
    }

    /// The checkout's md5-cache directory (`metadata/md5-cache` under [`Self::path`]), whether
    /// or not it exists or is writable; a repository stored elsewhere has none
    pub fn primary_cache_dir(&self) -> Utf8PathBuf {
        self.path.join("metadata").join("md5-cache")
    }

    /// Directory backing the secondary (user) md5-cache, when it's a durable
    /// on-disk store — `None` for in-memory/custom stores, same condition
    /// [`Self::sidecar_path`] uses.
    pub fn secondary_cache_dir(&self) -> Option<&Utf8Path> {
        self.secondary_dir.as_deref()
    }

    /// Where a sidecar index for this repo lives, when the secondary store is
    /// durable. `None` for in-memory stores (tests), which must recompute.
    pub fn sidecar_path(&self, name: &str) -> Option<Utf8PathBuf> {
        self.secondary_dir.as_ref().map(|d| d.join(name))
    }

    /// Whether this tree carries a sync marker (`metadata/timestamp.chk`)
    /// that gets rewritten whenever the tree's content is replaced wholesale
    /// by a sync — the main repo and any git/rsync-synced overlay (e.g.
    /// `guru`) have one; a hand-made local overlay or a symlink overlay like
    /// `crossdev` does not.
    ///
    /// Only when this is `true` is [`Self::sync_stamp`] strong enough to
    /// memoise a derived index against: without `timestamp.chk`, the stamp
    /// falls back to the repo root directory's mtime, which does not move
    /// when an ebuild is edited in place and *can* move for unrelated
    /// reasons (a new category directory) — invariants a hand-maintained
    /// overlay routinely violates, but a sync-managed tree does not.
    pub fn has_sync_marker(&self) -> bool {
        self.path.join("metadata").join("timestamp.chk").is_file()
    }

    /// A stamp that changes when the tree is synced
    ///
    /// `metadata/timestamp.chk` is what rsync rewrites on every sync, and a git
    /// checkout moves the repo directory's own mtime. Both are consulted, with
    /// nanosecond mtimes and the marker's content digest so same-second,
    /// same-length rewrites cannot reuse a derived index.
    ///
    /// `None` when neither can be read — treat that as "always recompute".
    pub fn sync_stamp(&self) -> Option<String> {
        let stamp_of = |p: Utf8PathBuf| -> Option<String> {
            let m = std::fs::metadata(p.as_std_path()).ok()?;
            let modified = m
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_nanos();
            let content = if m.is_file() {
                let bytes = std::fs::read(p.as_std_path()).ok()?;
                Some(format!("{:x}", md5::compute(bytes)))
            } else {
                None
            };
            Some(match content {
                Some(digest) => format!("{modified}:{}:{digest}", m.len()),
                None => format!("{modified}:{}", m.len()),
            })
        };
        let chk = stamp_of(self.path.join("metadata").join("timestamp.chk"));
        let root = stamp_of(self.path.clone());
        match (chk, root) {
            (None, None) => None,
            (a, b) => Some(format!(
                "{}|{}",
                a.unwrap_or_default(),
                b.unwrap_or_default()
            )),
        }
    }

    /// When the tree was last synced, for deciding which ebuilds are newer than
    /// their cache entries. `None` when no marker can be read.
    pub fn sync_time(&self) -> Option<std::time::SystemTime> {
        let chk = self.path.join("metadata").join("timestamp.chk");
        std::fs::metadata(chk.as_std_path())
            .or_else(|_| std::fs::metadata(self.path.as_std_path()))
            .and_then(|m| m.modified())
            .ok()
    }

    /// Repository name (from `profiles/repo_name`)
    pub fn name(&self) -> Interned<DefaultInterner> {
        self.name
    }

    /// The parsed `metadata/layout.conf`
    pub fn layout(&self) -> &LayoutConf {
        &self.layout
    }

    /// Lazy iterator over all categories declared in `profiles/categories`
    ///
    /// Returns a [`Categories`] builder; nothing is read until the iterator
    /// is driven. Use `.filter()` to restrict and `.collect_vec()` to materialise.
    ///
    /// See [PMS 4](https://projects.gentoo.org/pms/9/pms.html#tree-layout).
    pub fn categories(&self) -> Categories {
        Categories::new(self.path.clone(), self.tree.clone())
    }

    /// List all ebuilds in the repository using parallel directory walking
    ///
    /// Uses [`jwalk`] to walk category directories concurrently, collecting
    /// all `.ebuild` files. Valid categories are the *union* of this repo's
    /// own `profiles/categories` and every [`masters`](Self::masters) entry's
    /// (portage semantics): an overlay may ship packages in a master's
    /// category without listing it in its own `profiles/categories`. Results
    /// are sorted by CPV.
    ///
    /// See [PMS 4](https://projects.gentoo.org/pms/9/pms.html#tree-layout).
    pub fn ebuilds(&self) -> Result<Ebuilds> {
        let mut categories: HashSet<String> = HashSet::new();
        for repo in std::iter::once(self).chain(self.masters.iter()) {
            if let Ok(lines) = tree_lines(&*repo.tree, "profiles/categories") {
                categories.extend(lines.into_iter().filter(|c| !c.is_empty()));
            }
        }
        self.ebuilds_in_categories(categories)
    }

    /// Like [`ebuilds`](Self::ebuilds), but with an explicit category set
    ///
    /// Portage treats the valid categories as the *union* across a repo and
    /// its masters, so an overlay may ship packages in a master's category
    /// without listing it in its own `profiles/categories`.
    pub fn ebuilds_in_categories(&self, categories: HashSet<String>) -> Result<Ebuilds> {
        // Follow symlinks: overlays like crossdev's symlink whole package
        // directories to the host repo's ebuilds (the category comes from the
        // logical path, so cross-*/gcc stays cross-*/gcc).
        let source = EbuildSource {
            root: self.path.clone(),
            tree: self.tree.clone(),
        };
        if let Some(index) = self.tree.ebuild_index() {
            let paths = index.map_err(|e| util::io_err(self.tree.display(Utf8Path::new("")), e))?;
            let listed = paths
                .into_iter()
                .filter_map(|rel| {
                    let cat = rel.components().next()?.as_str();
                    if !categories.contains(cat) {
                        return None;
                    }
                    let stem = rel.file_stem()?;
                    let cpv = Cpv::parse(&format!("{cat}/{stem}")).ok()?;
                    Some(Ebuild::in_tree(
                        cpv,
                        self.path.join(&rel),
                        self.tree.clone(),
                        rel,
                    ))
                })
                .collect();
            return Ok(Ebuilds::new(Found::Listed(listed), source));
        }
        let walker = WalkDir::new(&self.path)
            .follow_links(true)
            .min_depth(3)
            .max_depth(3)
            .process_read_dir(move |depth, _path, _state, children| {
                children.retain(|entry| {
                    entry.as_ref().is_ok_and(|e| {
                        let name = e.file_name();
                        let name = name.to_string_lossy();
                        match depth {
                            None => true,
                            Some(0) => categories.contains(name.as_ref()),
                            Some(1) => !name.starts_with('.'),
                            _ => name.ends_with(".ebuild"),
                        }
                    })
                });
            });

        Ok(Ebuilds::new(Found::Walk(walker), source))
    }

    /// The categories `profiles/categories` lists, or when it lists none every top-level
    /// directory named like one (`cat-name`, `virtual`), as an overlay without the file has
    pub fn listed_or_present_categories(&self) -> Result<HashSet<String>> {
        let listed: HashSet<String> = tree_lines(&*self.tree, "profiles/categories")?
            .into_iter()
            .filter(|c| !c.is_empty())
            .collect();
        if !listed.is_empty() {
            return Ok(listed);
        }
        let root = Utf8Path::new("");
        let names = self
            .tree
            .list(root)
            .map_err(|e| util::io_err(self.tree.display(root), e))?
            .unwrap_or_default();
        Ok(names
            .into_iter()
            .filter(|(n, kind)| {
                *kind == EntryKind::Dir
                    && !n.starts_with('.')
                    && (n.contains('-') || n == "virtual")
            })
            .map(|(n, _)| n)
            .collect())
    }

    /// Look up a single category by name
    pub fn category(&self, name: &str) -> Option<Category> {
        let cat = Category::new(name.to_string(), self.path.join(name), self.tree.clone());
        cat.exists().then_some(cat)
    }

    /// Look up the ebuild for an exact, already-known `Cpv` — three stats
    /// (category dir, package dir, ebuild file), not a directory walk.
    ///
    /// Use this when the cpv already came from somewhere else (a metadata
    /// cache entry, [`Self::find_cpns`]'s result) — [`Self::ebuilds`] exists
    /// to *discover* cpvs in the first place, not to re-locate one you
    /// already have.
    pub fn ebuild_for_cpv(&self, cpv: &Cpv) -> Result<Option<Ebuild>> {
        let Some(pkg) = self.package(&cpv.cpn) else {
            return Ok(None);
        };
        pkg.ebuild(&cpv.version.to_string())
    }

    /// `cpv`'s ebuild, which the storage backend's own index says exists
    #[cfg(feature = "redb")]
    pub(crate) fn listed_ebuild(&self, cpv: Cpv) -> Ebuild {
        let rel = Utf8PathBuf::from(format!(
            "{}/{}/{}-{}.ebuild",
            cpv.cpn.category, cpv.cpn.package, cpv.cpn.package, cpv.version
        ));
        Ebuild::in_tree(cpv, self.path.join(&rel), Arc::clone(&self.tree), rel)
    }

    /// Look up a single package by `Cpn`; `None` when this repo has no such package
    pub fn package(&self, cpn: &Cpn) -> Option<Package> {
        self.category(cpn.category.as_ref())?
            .package(cpn.package.as_ref())
    }

    /// Resolve a package pattern to one or more [`Cpn`] values
    ///
    /// * `cat/pkg` — exact lookup within the named category.
    /// * bare `name` — scans the union of this repo's own
    ///   `profiles/categories` and every [`masters`](Self::masters) entry's
    ///   (same completeness rule as [`ebuilds`](Self::ebuilds)). Looked up
    ///   on `self`, never a master — masters only widen which category
    ///   *names* are valid.
    ///
    /// Returns an empty `Vec` when no match is found.
    pub fn find_cpns(&self, pattern: &str) -> Vec<Cpn> {
        if let Some(slash) = pattern.find('/') {
            let cat_name = &pattern[..slash];
            let pkg_name = &pattern[slash + 1..];
            let Some(cat) = self.category(cat_name) else {
                return vec![];
            };
            if let Some(pkg) = cat.package(pkg_name) {
                return vec![*pkg.cpn()];
            }
            // Package name might be a glob/version pattern — just return empty
            vec![]
        } else {
            let name = pattern;
            // BTreeSet, not HashSet: this feeds directly into the ambiguity
            // error message and the --ask prompt's *numbered* candidate
            // list (`query::resolve_ambiguous`/`ask_which_candidate`) — a
            // HashSet's iteration order is randomized per process, which
            // would shuffle both on every run (a user retyping the same
            // "2" across reruns could pick a different package). Sorted,
            // deterministic order for a plain, single-repo `self` too, not
            // just the masters-union case, since `find_cpns` now delegates
            // here.
            let mut category_names: BTreeSet<String> = BTreeSet::new();
            for repo in std::iter::once(self).chain(self.masters.iter()) {
                if let Ok(lines) = tree_lines(&*repo.tree, "profiles/categories") {
                    category_names.extend(lines.into_iter().filter(|c| !c.is_empty()));
                }
            }
            category_names
                .into_iter()
                .filter_map(|cat_name| self.category(&cat_name))
                .filter_map(|cat| cat.package(name).map(|p| *p.cpn()))
                .collect()
        }
    }

    /// Read a metadata cache entry for the given `Cpv`
    ///
    /// Looks up the **primary** (in-tree) store first, then the **secondary**
    /// (always-present writable store). Returns `Ok(None)` when neither has
    /// the entry. Freshness checks are the caller's responsibility.
    ///
    /// See [PMS 14 — Metadata Cache](https://projects.gentoo.org/pms/9/pms.html#metadata-cache).
    pub fn cache_entry(&self, cpv: &Cpv) -> Result<Option<CacheEntry>> {
        if let Some(entry) = self.primary.get(cpv)? {
            return Ok(Some(entry));
        }
        // Skip secondary when empty (common: in-memory test secondary, or
        // unused user-cache dir). Avoids a HashMap lock / dir probe per miss
        // when loading tens of thousands of ebuilds.
        if !self.secondary.is_populated() {
            return Ok(None);
        }
        self.secondary.get(cpv)
    }

    /// The secondary (always-writable) store
    #[cfg(feature = "redb")]
    pub(crate) fn secondary(&self) -> &dyn MetadataCache {
        &*self.secondary
    }

    /// Persist `entry` to the secondary (always-writable) store
    pub fn put_secondary(&self, cpv: &Cpv, entry: &CacheEntry) -> Result<()> {
        self.secondary.put(cpv, entry)
    }

    /// Prefer primary if it accepts a write; otherwise write secondary
    ///
    /// Used by `em regen` when the in-tree cache may be unwritable.
    pub fn write_cache_entry(&self, cpv: &Cpv, entry: &CacheEntry) -> Result<()> {
        match self.primary.put(cpv, entry) {
            Ok(()) => Ok(()),
            Err(_) => self.secondary.put(cpv, entry),
        }
    }

    /// Whether the primary (in-tree) cache directory exists
    pub fn has_primary_cache(&self) -> bool {
        self.primary.is_populated()
    }

    /// `{repo}/metadata/md5-cache/` — the directory PMS 14 places the cache in
    ///
    /// Prefer [`Self::cache_entry`] / [`Self::write_cache_entry`] for entry I/O.
    pub(crate) fn cache_dir(&self) -> Utf8PathBuf {
        self.path.join("metadata").join("md5-cache")
    }

    /// Walk `metadata/md5-cache/` yielding every entry as `(Cpv, Result<CacheEntry>)`
    ///
    /// The walk is parallel (via [`jwalk`]); parsing happens on demand as
    /// the iterator is consumed. Files whose name does not parse as a Cpv
    /// are skipped silently. I/O failures and parse errors on individual
    /// valid-named files come through as `Err` items so the consumer can
    /// decide whether to abort or continue.
    ///
    /// See [PMS 14 — Metadata Cache](https://projects.gentoo.org/pms/9/pms.html#metadata-cache).
    pub fn cache_entries(&self) -> CacheEntries {
        let walker = WalkDir::new(self.cache_dir())
            .skip_hidden(true)
            .min_depth(2)
            .max_depth(2);
        CacheEntries { walker }
    }

    /// Verify that `entry`'s recorded eclass checksums still match the live tree
    ///
    /// For every `(name, md5)` in `entry.eclasses`, locate the eclass in this
    /// repository and then in [`masters`](Self::masters), last master first,
    /// and compare its md5. An entry with no `_eclasses_` is fresh.
    ///
    /// This does **not** verify `entry.md5` against the ebuild on disk —
    /// callers that want that check should compare it themselves (they
    /// already know which ebuild they're holding metadata for; this method
    /// has no Cpv to resolve a path from).
    ///
    /// Returns `false` if any eclass cannot be located, cannot be read, or
    /// hashes to a different value than the cache entry records.
    pub fn is_fresh(&self, entry: &CacheEntry) -> bool {
        self.is_fresh_cached(entry, &mut std::collections::HashMap::new())
    }

    /// [`is_fresh`](Self::is_fresh) with a caller-held digest memo, for
    /// validating many entries against the same (small) set of eclasses —
    /// each eclass file is hashed once per memo instead of once per entry.
    pub fn is_fresh_cached(
        &self,
        entry: &CacheEntry,
        digests: &mut std::collections::HashMap<
            portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>,
            Option<md5::Digest>,
        >,
    ) -> bool {
        if entry.eclasses.is_empty() {
            return true;
        }
        for (name, recorded) in &entry.eclasses {
            let actual = digests.entry(*name).or_insert_with(|| {
                // Own `eclass/`, then masters last-listed first, matching `shell_with_masters`.
                let rel = Utf8PathBuf::from(format!("eclass/{name}.eclass"));
                std::iter::once(self)
                    .chain(self.masters.iter().rev())
                    .find_map(|repo| repo.tree.read(&rel).ok().flatten())
                    .map(|bytes| md5::compute(&bytes))
            });
            match actual {
                Some(d) if d == recorded => {}
                _ => return false,
            }
        }
        true
    }

    /// Parse `profiles/profiles.desc` to get available profile descriptions
    ///
    /// See [PMS 5](https://projects.gentoo.org/pms/9/pms.html#profiles).
    pub fn profiles_desc(&self) -> Result<Vec<ProfileDesc>> {
        let lines = tree_lines(&*self.tree, "profiles/profiles.desc")?;
        let mut descs = Vec::new();
        for line in lines {
            descs.push(ProfileDesc::parse(&line)?);
        }
        Ok(descs)
    }

    /// Read the default EAPI for profiles in this repository
    ///
    /// Returns `None` if `profiles/eapi` is absent (EAPI 0 is implied).
    ///
    /// See [PMS 4.4](https://projects.gentoo.org/pms/9/pms.html#tree-layout).
    pub fn profiles_eapi(&self) -> Result<Option<Eapi>> {
        let text = read_text(&*self.tree, "profiles/eapi")?;
        match text.as_deref().and_then(|t| content_lines(t).next()) {
            Some(s) => {
                let eapi = s.parse::<Eapi>().map_err(|e| {
                    Error::InvalidProfile(format!("bad EAPI in profiles/eapi: {e}"))
                })?;
                Ok(Some(eapi))
            }
            None => Ok(None),
        }
    }

    /// Parse the repository-level `profiles/package.mask`
    ///
    /// These masks apply across all profiles in the repository and should
    /// be merged before any profile-stack masks.  Returns an empty `Vec`
    /// if the file is absent.
    ///
    /// See [PMS 4.4](https://projects.gentoo.org/pms/9/pms.html#tree-layout).
    pub fn repo_package_mask(&self) -> Result<Vec<Dep>> {
        let lines = tree_lines(&*self.tree, "profiles/package.mask")?;
        lines
            .into_iter()
            .map(|l| Dep::parse(&l).map_err(Into::into))
            .collect()
    }

    /// Build a [`UseExpand`] grouper from this repository's `profiles/desc/` names
    ///
    /// This is a convenience wrapper around [`Repository::use_expand_names`] that
    /// constructs the grouper ready for [`UseExpand::group`] calls.
    pub fn use_expand(&self) -> Result<UseExpand> {
        Ok(UseExpand::new(self.use_expand_names()?))
    }

    /// List available USE_EXPAND variable names from `profiles/desc/`
    ///
    /// Returns the stem of each `.desc` file (e.g. `"cpu_flags_x86"`),
    /// sorted alphabetically.
    ///
    /// See [PMS 4.4](https://projects.gentoo.org/pms/9/pms.html#tree-layout).
    pub fn use_expand_names(&self) -> Result<Vec<String>> {
        Ok(tree_names(&*self.tree, "profiles/desc")?
            .into_iter()
            .filter_map(|(name, _)| Some(name.strip_suffix(".desc")?.to_string()))
            .collect())
    }

    /// Parse USE_EXPAND flag descriptions from `profiles/desc/{name}.desc`
    ///
    /// Returns `(flag_name, description)` pairs.  Returns an empty `Vec`
    /// if the file does not exist.
    ///
    /// See [PMS 4.4](https://projects.gentoo.org/pms/9/pms.html#tree-layout).
    pub fn use_expand_desc(&self, name: &str) -> Result<Vec<(String, String)>> {
        Ok(parse_desc_lines(tree_lines(
            &*self.tree,
            &format!("profiles/desc/{name}.desc"),
        )?))
    }

    /// Parse all package-move and slot-move entries from `profiles/updates/`
    ///
    /// Files are read in sorted order (oldest first by filename convention).
    /// Lines with unrecognised tags or parse errors are silently skipped.
    ///
    /// See [PMS 4.4.4](https://projects.gentoo.org/pms/9/pms.html#profiles-updates).
    pub fn profile_updates(&self) -> Result<Vec<ProfileUpdate>> {
        let mut updates = Vec::new();
        for (file, _) in tree_names(&*self.tree, "profiles/updates")? {
            for line in tree_lines(&*self.tree, &format!("profiles/updates/{file}"))? {
                let mut parts = line.split_whitespace();
                match parts.next() {
                    Some("move") => {
                        let (Some(old_s), Some(new_s)) = (parts.next(), parts.next()) else {
                            continue;
                        };
                        let (Ok(old), Ok(new)) = (Cpn::parse(old_s), Cpn::parse(new_s)) else {
                            continue;
                        };
                        updates.push(ProfileUpdate::Move { old, new });
                    }
                    Some("slotmove") => {
                        let (Some(dep_s), Some(old_s), Some(new_s)) =
                            (parts.next(), parts.next(), parts.next())
                        else {
                            continue;
                        };
                        let Ok(dep) = Dep::parse(dep_s) else { continue };
                        updates.push(ProfileUpdate::SlotMove {
                            dep: Box::new(dep),
                            old_slot: old_s.to_string(),
                            new_slot: new_s.to_string(),
                        });
                    }
                    _ => continue, // unknown tag — skip
                }
            }
        }
        Ok(updates)
    }

    /// Open a profile directory relative to `profiles/`
    pub fn profile(&self, relative_path: &str) -> Result<Profile> {
        let profile_path = self.path.join("profiles").join(relative_path);
        Profile::open(profile_path.into())
    }

    /// Build the full profile stack for a profile relative to `profiles/`
    ///
    /// Follows `parent` files recursively and returns a [`ProfileStack`] with
    /// all ancestor profiles in resolution order.
    ///
    /// See [PMS 5.1](https://projects.gentoo.org/pms/9/pms.html#profiles).
    pub fn profile_stack(&self, relative_path: &str) -> Result<ProfileStack> {
        let profile_path = self.path.join("profiles").join(relative_path);
        ProfileStack::build(profile_path.into())
    }

    /// List available eclass names (without the `.eclass` extension)
    pub fn eclasses(&self) -> Result<Vec<String>> {
        Ok(tree_names(&*self.tree, "eclass")?
            .into_iter()
            .filter_map(|(name, _)| Some(name.strip_suffix(".eclass")?.to_string()))
            .collect())
    }

    /// The file (or directory of files) at `rel` in this repository
    pub fn file(&self, rel: &str) -> crate::tree::TreeFile {
        crate::tree::TreeFile::new(self.tree.clone(), rel.into())
    }

    /// The text of `eclass/<name>.eclass` in this repository (not its masters)
    pub fn eclass_text(&self, name: &str) -> Result<Option<String>> {
        read_text(&*self.tree, &format!("eclass/{name}.eclass"))
    }

    /// List available license names from `licenses/`
    pub fn licenses(&self) -> Result<Vec<String>> {
        Ok(tree_names(&*self.tree, "licenses")?
            .into_iter()
            .filter(|(name, _)| name != "CVS")
            .map(|(name, _)| name)
            .collect())
    }

    /// Architectures declared in `profiles/arch.list` (typed)
    ///
    /// Populated eagerly at `open()`. See
    /// [PMS 4.4](https://projects.gentoo.org/pms/9/pms.html#tree-layout).
    pub fn arch_list(&self) -> &[Arch] {
        &self.arch_cache
    }

    /// Resolve an [`Arch`] to its Gentoo keyword string
    pub fn arch_keyword<'a>(&self, arch: &'a Arch) -> &'a str {
        arch.as_str()
    }

    /// Extract the CPU architecture from a GNU CHOST triple
    ///
    /// Returns `None` only when `chost` is empty.
    pub fn arch_from_chost(&self, chost: &str) -> Option<Arch> {
        Arch::from_chost(chost)
    }

    /// Parse global USE flag descriptions from `profiles/use.desc`
    ///
    /// Returns `(flag_name, description)` pairs.
    pub fn use_desc(&self) -> Result<Vec<(String, String)>> {
        Ok(parse_desc_lines(tree_lines(
            &*self.tree,
            "profiles/use.desc",
        )?))
    }

    /// Build a [`crate::UseDb`] for this repository
    ///
    /// Combines global (`use.desc`) and package-local (`use.local.desc`)
    /// USE flag descriptions into an indexed structure with O(log n) lookup.
    pub fn use_db(&self) -> Result<crate::UseDb> {
        let use_desc = read_text(&*self.tree, "profiles/use.desc")?;
        let use_local_desc = read_text(&*self.tree, "profiles/use.local.desc")?;
        Ok(crate::UseDb::parse(
            use_desc.as_deref().unwrap_or_default(),
            use_local_desc.as_deref().unwrap_or_default(),
        ))
    }

    /// Parse per-package USE flag descriptions from `profiles/use.local.desc`
    ///
    /// Returns `(Cpn, flag_name, description)` tuples.
    pub fn use_local_desc(&self) -> Result<Vec<(Cpn, String, String)>> {
        let lines = tree_lines(&*self.tree, "profiles/use.local.desc")?;
        let mut result = Vec::new();
        for line in lines {
            // Format: category/package:flag - description
            let Some((cpn_str, rest)) = line.split_once(':') else {
                continue;
            };
            let cpn = Cpn::parse(cpn_str)?;
            let (flag, desc) = if let Some((f, d)) = rest.split_once(" - ") {
                (f.to_string(), d.to_string())
            } else {
                (rest.to_string(), String::new())
            };
            result.push((cpn, flag, desc));
        }
        Ok(result)
    }

    /// Parse `profiles/thirdpartymirrors`
    ///
    /// Returns `(mirror_name, [urls...])` pairs.
    pub fn thirdpartymirrors(&self) -> Result<Vec<(String, Vec<String>)>> {
        let lines = tree_lines(&*self.tree, "profiles/thirdpartymirrors")?;
        let mut result = Vec::new();
        for line in lines {
            let mut parts = line.split_whitespace();
            if let Some(name) = parts.next() {
                let urls: Vec<String> = parts.map(String::from).collect();
                result.push((name.to_string(), urls));
            }
        }
        Ok(result)
    }
}

fn materialise_secondary(repo_name: &str, spec: SecondarySpec) -> Arc<dyn MetadataCache> {
    match spec {
        SecondarySpec::Memory => Arc::new(MemoryMetadataCache::new()),
        SecondarySpec::UserRoot(root) => Arc::new(DirMetadataCache::new(root.join(repo_name))),
        SecondarySpec::Custom(c) => c,
    }
}

/// Parse a `flag - description` file format (`use.desc` and similar)
fn parse_desc_lines(lines: Vec<String>) -> Vec<(String, String)> {
    lines
        .into_iter()
        .filter_map(|line| {
            let (flag, desc) = line.split_once(" - ")?;
            Some((flag.to_string(), desc.to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Create the minimal directory structure required by `Repository::builder().open`.
    fn make_test_repo(dir: &tempfile::TempDir) -> Repository {
        std::fs::create_dir_all(dir.path().join("metadata")).unwrap();
        std::fs::write(dir.path().join("metadata").join("layout.conf"), "").unwrap();
        std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
        Repository::builder()
            .in_memory_cache()
            .open(dir.path())
            .unwrap()
    }

    // A repo with no `profiles/repo_name` is named `x-<basename>`, not
    // the bare basename — matches real portage's own fallback
    // (`RepoConfig._read_repo_name`) and is where names like
    // `x-portage` (from a `/usr/local/portage` tree) actually come from.
    #[test]
    fn missing_repo_name_falls_back_to_x_prefixed_basename() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("portage");
        std::fs::create_dir_all(dir.join("metadata")).unwrap();
        std::fs::write(dir.join("metadata").join("layout.conf"), "").unwrap();
        std::fs::create_dir_all(dir.join("profiles")).unwrap();

        let repo = Repository::builder().in_memory_cache().open(&dir).unwrap();
        assert_eq!(repo.name(), "x-portage");
    }

    #[test]
    fn profiles_eapi_absent_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        assert!(repo.profiles_eapi().unwrap().is_none());
    }

    #[test]
    fn profiles_eapi_returns_parsed_eapi() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        std::fs::write(dir.path().join("profiles").join("eapi"), "5\n").unwrap();
        assert_eq!(repo.profiles_eapi().unwrap(), Some(Eapi::Five));
    }

    #[test]
    fn repo_package_mask_absent_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        assert!(repo.repo_package_mask().unwrap().is_empty());
    }

    #[test]
    fn repo_package_mask_parses_atoms() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        std::fs::write(
            dir.path().join("profiles").join("package.mask"),
            "# comment\ndev-libs/foo\ndev-libs/bar\n",
        )
        .unwrap();
        let masks = repo.repo_package_mask().unwrap();
        assert_eq!(masks.len(), 2);
    }

    #[test]
    fn use_expand_names_absent_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        assert!(repo.use_expand_names().unwrap().is_empty());
    }

    #[test]
    fn use_expand_names_and_desc() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        let desc_dir = dir.path().join("profiles").join("desc");
        std::fs::create_dir_all(&desc_dir).unwrap();
        std::fs::write(
            desc_dir.join("cpu_flags_x86.desc"),
            "mmx - MMX instruction support\nsse2 - SSE2 support\n",
        )
        .unwrap();

        let names = repo.use_expand_names().unwrap();
        assert_eq!(names, vec!["cpu_flags_x86"]);

        let descs = repo.use_expand_desc("cpu_flags_x86").unwrap();
        assert_eq!(descs.len(), 2);
        assert_eq!(
            descs[0],
            ("mmx".to_string(), "MMX instruction support".to_string())
        );
        assert_eq!(descs[1], ("sse2".to_string(), "SSE2 support".to_string()));
    }

    #[test]
    fn use_expand_desc_absent_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        assert!(repo.use_expand_desc("nonexistent").unwrap().is_empty());
    }

    #[test]
    fn profile_updates_absent_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        assert!(repo.profile_updates().unwrap().is_empty());
    }

    #[test]
    fn profile_updates_parses_move_and_slotmove() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        let updates_dir = dir.path().join("profiles").join("updates");
        std::fs::create_dir_all(&updates_dir).unwrap();
        std::fs::write(
            updates_dir.join("1Q-2024"),
            "# comment\nmove dev-libs/foo dev-libs/bar\nslotmove >=dev-libs/baz-1.0 0 1\n",
        )
        .unwrap();

        let updates = repo.profile_updates().unwrap();
        assert_eq!(updates.len(), 2);
        assert!(matches!(&updates[0], ProfileUpdate::Move { old, new }
            if old.to_string() == "dev-libs/foo" && new.to_string() == "dev-libs/bar"));
        assert!(
            matches!(&updates[1], ProfileUpdate::SlotMove { old_slot, new_slot, .. }
            if old_slot == "0" && new_slot == "1")
        );
    }

    #[test]
    fn profile_updates_skips_unknown_tags() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        let updates_dir = dir.path().join("profiles").join("updates");
        std::fs::create_dir_all(&updates_dir).unwrap();
        std::fs::write(
            updates_dir.join("1Q-2024"),
            "unknown_tag foo bar\nmove dev-libs/a dev-libs/b\n",
        )
        .unwrap();

        let updates = repo.profile_updates().unwrap();
        assert_eq!(updates.len(), 1);
        assert!(matches!(&updates[0], ProfileUpdate::Move { .. }));
    }

    #[test]
    fn category_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        std::fs::create_dir_all(dir.path().join("dev-util")).unwrap();

        assert!(repo.category("dev-util").is_some());
        assert!(repo.category("nonexistent").is_none());
    }

    #[test]
    fn cache_entry_reads_md5_cache() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);

        let cpv = Cpv::parse("dev-util/foo-1.0").unwrap();
        let cache_dir = dir
            .path()
            .join("metadata")
            .join("md5-cache")
            .join("dev-util");
        std::fs::create_dir_all(&cache_dir).unwrap();
        std::fs::write(
            cache_dir.join("foo-1.0"),
            "EAPI=8\nDESCRIPTION=test\nSLOT=0\n",
        )
        .unwrap();

        let entry = repo.cache_entry(&cpv).unwrap().expect("cache file present");
        assert_eq!(entry.metadata.eapi, Eapi::Eight);
        assert_eq!(entry.metadata.description, "test");
    }

    #[test]
    fn cache_entries_walks_md5_cache() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);

        let cache_root = dir.path().join("metadata").join("md5-cache");
        std::fs::create_dir_all(cache_root.join("dev-util")).unwrap();
        std::fs::create_dir_all(cache_root.join("sys-apps")).unwrap();
        std::fs::write(
            cache_root.join("dev-util").join("foo-1.0"),
            "EAPI=8\nDESCRIPTION=foo\nSLOT=0\n",
        )
        .unwrap();
        std::fs::write(
            cache_root.join("sys-apps").join("bar-2.1"),
            "EAPI=8\nDESCRIPTION=bar\nSLOT=0\n",
        )
        .unwrap();
        // Malformed filename — should be silently skipped.
        std::fs::write(cache_root.join("dev-util").join("not-a-cpv"), "EAPI=8\n").unwrap();

        let mut entries: Vec<(String, Result<CacheEntry>)> = repo
            .cache_entries()
            .into_iter()
            .map(|(cpv, r)| (cpv.to_string(), r))
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));

        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].0, "dev-util/foo-1.0");
        assert_eq!(entries[0].1.as_ref().unwrap().metadata.description, "foo");
        assert_eq!(entries[1].0, "sys-apps/bar-2.1");
        assert_eq!(entries[1].1.as_ref().unwrap().metadata.description, "bar");
    }

    #[test]
    fn cache_entries_surfaces_parse_errors() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        let cache_root = dir.path().join("metadata").join("md5-cache");
        std::fs::create_dir_all(cache_root.join("dev-util")).unwrap();
        // Missing mandatory DESCRIPTION etc — parse should error.
        std::fs::write(cache_root.join("dev-util").join("foo-1.0"), "EAPI=8\n").unwrap();

        let entries: Vec<_> = repo.cache_entries().into_iter().collect();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].1.is_err());
    }

    #[test]
    fn has_sync_marker_reflects_timestamp_chk() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        assert!(!repo.has_sync_marker(), "no timestamp.chk written yet");

        std::fs::write(dir.path().join("metadata").join("timestamp.chk"), "1\n").unwrap();
        assert!(repo.has_sync_marker());
    }

    #[test]
    fn sync_stamp_tracks_same_length_marker_changes_at_the_same_mtime() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        let marker = dir.path().join("metadata/timestamp.chk");
        let mtime = std::time::UNIX_EPOCH + std::time::Duration::new(1_700_000_000, 123);

        std::fs::write(&marker, "1\\n").unwrap();
        std::fs::File::open(&marker)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        let first = repo.sync_stamp().expect("stamp");

        std::fs::write(&marker, "2\\n").unwrap();
        std::fs::File::open(&marker)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        let second = repo.sync_stamp().expect("stamp");

        assert_ne!(first, second);
    }

    #[test]
    fn cache_entry_missing_file_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        let cpv = Cpv::parse("dev-util/foo-1.0").unwrap();
        assert!(repo.cache_entry(&cpv).unwrap().is_none());
    }

    #[test]
    fn is_fresh_validates_eclass_md5_across_local_and_masters() {
        let local_dir = tempfile::tempdir().unwrap();
        let master_dir = tempfile::tempdir().unwrap();
        let master = make_test_repo(&master_dir);
        let local = Repository {
            masters: vec![master.clone()],
            ..make_test_repo(&local_dir)
        };

        // Two eclasses: one in local, one only in master.
        std::fs::create_dir_all(local_dir.path().join("eclass")).unwrap();
        std::fs::create_dir_all(master_dir.path().join("eclass")).unwrap();
        std::fs::write(
            local_dir.path().join("eclass").join("local-only.eclass"),
            b"local body\n",
        )
        .unwrap();
        std::fs::write(
            master_dir.path().join("eclass").join("master-only.eclass"),
            b"master body\n",
        )
        .unwrap();

        let local_md5 = format!("{:x}", md5::compute(b"local body\n"));
        let master_md5 = format!("{:x}", md5::compute(b"master body\n"));

        // Construct a CacheEntry via parse() to avoid hand-building EbuildMetadata.
        let make_entry = |eclasses: &[(&str, &str)]| {
            let eclass_field = eclasses
                .iter()
                .map(|(n, m)| format!("{n}\t{m}"))
                .collect::<Vec<_>>()
                .join("\t");
            let raw = format!("EAPI=8\nDESCRIPTION=test\nSLOT=0\n_eclasses_={eclass_field}\n");
            CacheEntry::parse(&raw).unwrap()
        };

        // Both eclasses present and matching — fresh.
        let entry = make_entry(&[("local-only", &local_md5), ("master-only", &master_md5)]);
        assert!(local.is_fresh(&entry));

        // Wrong md5 for the master eclass — stale.
        let entry = make_entry(&[("master-only", "00000000000000000000000000000000")]);
        assert!(!local.is_fresh(&entry));

        // Eclass not findable anywhere — stale.
        let entry = make_entry(&[("ghost", &local_md5)]);
        assert!(!local.is_fresh(&entry));

        // Empty eclass list — trivially fresh.
        let entry = make_entry(&[]);
        assert!(local.is_fresh(&entry));
    }

    #[test]
    fn is_fresh_uses_the_eclass_from_the_last_master_like_inherit() {
        let local_dir = tempfile::tempdir().unwrap();
        let first_dir = tempfile::tempdir().unwrap();
        let last_dir = tempfile::tempdir().unwrap();
        let local = Repository {
            masters: vec![make_test_repo(&first_dir), make_test_repo(&last_dir)],
            ..make_test_repo(&local_dir)
        };
        for (dir, body) in [(&first_dir, "first\n"), (&last_dir, "last\n")] {
            std::fs::create_dir_all(dir.path().join("eclass")).unwrap();
            std::fs::write(dir.path().join("eclass").join("shared.eclass"), body).unwrap();
        }
        let entry_for = |body: &[u8]| {
            let md5 = format!("{:x}", md5::compute(body));
            let raw = format!("EAPI=8\nDESCRIPTION=test\nSLOT=0\n_eclasses_=shared\t{md5}\n");
            CacheEntry::parse(&raw).unwrap()
        };

        // `inherit shared` sources the last master's copy (see
        // `shell_with_masters`), so that is the digest a fresh entry records.
        assert!(local.is_fresh(&entry_for(b"last\n")));
        assert!(!local.is_fresh(&entry_for(b"first\n")));
    }

    #[test]
    fn profiles_desc_parses() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        std::fs::create_dir_all(dir.path().join("profiles").join("default").join("linux")).unwrap();
        std::fs::write(
            dir.path().join("profiles").join("profiles.desc"),
            "amd64 default/linux/amd64/23.0 stable\n",
        )
        .unwrap();

        let descs = repo.profiles_desc().unwrap();
        assert_eq!(descs.len(), 1);
        assert_eq!(descs[0].path(), "default/linux/amd64/23.0");
    }

    #[test]
    fn ebuilds_lists_ebuilds() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        std::fs::write(dir.path().join("profiles").join("categories"), "dev-util\n").unwrap();
        let pkg_dir = dir.path().join("dev-util").join("foo");
        std::fs::create_dir_all(&pkg_dir).unwrap();
        std::fs::write(pkg_dir.join("foo-1.0.ebuild"), "EAPI=8\n").unwrap();
        std::fs::write(pkg_dir.join("foo-2.0.ebuild"), "EAPI=8\n").unwrap();

        let ebuilds: Vec<_> = repo.ebuilds().unwrap().into_iter().collect();
        assert_eq!(ebuilds.len(), 2);
    }

    #[test]
    fn thirdpartymirrors_parses() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        std::fs::write(
            dir.path().join("profiles").join("thirdpartymirrors"),
            "foo https://foo.com/mirror1 https://foo.com/mirror2\n",
        )
        .unwrap();

        let mirrors = repo.thirdpartymirrors().unwrap();
        assert_eq!(mirrors.len(), 1);
        assert_eq!(mirrors[0].0, "foo");
        assert_eq!(mirrors[0].1.len(), 2);
    }

    #[test]
    fn use_desc_parses() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        std::fs::write(
            dir.path().join("profiles").join("use.desc"),
            "ssl - Enable SSL support\nzlib - Use zlib compression\n",
        )
        .unwrap();

        let descs = repo.use_desc().unwrap();
        assert_eq!(descs.len(), 2);
        assert_eq!(descs[0].0, "ssl");
        assert_eq!(descs[0].1, "Enable SSL support");
    }

    #[test]
    fn find_cpns_exact_cat_pkg() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        std::fs::create_dir_all(dir.path().join("sys-apps").join("foo")).unwrap();
        std::fs::write(dir.path().join("profiles").join("categories"), "sys-apps\n").unwrap();

        let cpns = repo.find_cpns("sys-apps/foo");
        assert_eq!(cpns.len(), 1);
        assert_eq!(cpns[0].category.as_ref(), "sys-apps");
        assert_eq!(cpns[0].package.as_ref(), "foo");
    }

    #[test]
    fn find_cpns_bare_name_single_match() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        std::fs::create_dir_all(dir.path().join("sys-apps").join("foo")).unwrap();
        std::fs::write(dir.path().join("profiles").join("categories"), "sys-apps\n").unwrap();

        let cpns = repo.find_cpns("foo");
        assert_eq!(cpns.len(), 1);
        assert_eq!(cpns[0].category.as_ref(), "sys-apps");
        assert_eq!(cpns[0].package.as_ref(), "foo");
    }

    #[test]
    fn find_cpns_bare_name_multiple_categories() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        std::fs::create_dir_all(dir.path().join("sys-apps").join("bar")).unwrap();
        std::fs::create_dir_all(dir.path().join("app-misc").join("bar")).unwrap();
        std::fs::write(
            dir.path().join("profiles").join("categories"),
            "sys-apps\napp-misc\n",
        )
        .unwrap();

        let cpns = repo.find_cpns("bar");
        assert_eq!(cpns.len(), 2);
    }

    // The real-world gap masters-aware `find_cpns` exists for: an overlay
    // (e.g. `guru`) routinely ships packages in a category (e.g.
    // `gui-apps`) that only its master's (`::gentoo`'s) own
    // `profiles/categories` lists — `profiles/categories` is not required
    // to be self-contained (same rule `ebuilds` already applies). An
    // overlay opened with no masters misses it; one opened with masters
    // finds it. Live-verified against this exact scenario on a real host:
    // `guru`'s own `gui-apps/1password` didn't list `gui-apps` in
    // `guru/profiles/categories` at all.
    #[test]
    fn find_cpns_with_masters_finds_a_category_only_the_master_lists() {
        let master_dir = tempfile::tempdir().unwrap();
        let master = make_test_repo(&master_dir);
        std::fs::write(
            master_dir.path().join("profiles").join("categories"),
            "gui-apps\n",
        )
        .unwrap();

        let overlay_dir = tempfile::tempdir().unwrap();
        let overlay = make_test_repo(&overlay_dir);
        // Overlay's own categories file does NOT list gui-apps.
        std::fs::write(
            overlay_dir.path().join("profiles").join("categories"),
            "app-misc\n",
        )
        .unwrap();
        std::fs::create_dir_all(overlay_dir.path().join("gui-apps").join("1password")).unwrap();

        assert!(
            overlay.find_cpns("1password").is_empty(),
            "plain find_cpns must not see an unlisted category"
        );
        let overlay_with_master = Repository {
            masters: vec![master],
            ..overlay
        };
        let cpns = overlay_with_master.find_cpns("1password");
        assert_eq!(cpns.len(), 1);
        assert_eq!(cpns[0].category.as_ref(), "gui-apps");
        assert_eq!(cpns[0].package.as_ref(), "1password");
    }

    // A hand-maintained overlay (e.g. a plain `/usr/local/portage` tree)
    // commonly declares `masters = gentoo` only in repos.conf and ships no
    // `metadata/layout.conf` `masters =` line of its own. `open_with_masters`
    // must still resolve the master from the repos.conf-parsed override —
    // previously it consulted only `layout.conf`, silently leaving such an
    // overlay masterless (and, by extension, unable to see any category it
    // doesn't list in its own `profiles/categories`, exactly like the
    // scenario `find_cpns_with_masters_finds_a_category_only_the_master_lists`
    // covers above).
    #[test]
    fn open_with_masters_honors_a_repos_conf_only_masters_override() {
        let repos_dir = tempfile::tempdir().unwrap();
        let master_dir = repos_dir.path().join("gentoo");
        std::fs::create_dir_all(master_dir.join("metadata")).unwrap();
        std::fs::write(master_dir.join("metadata").join("layout.conf"), "").unwrap();
        std::fs::create_dir_all(master_dir.join("profiles")).unwrap();

        let overlay_dir = tempfile::tempdir().unwrap();
        // No `masters =` in this overlay's own layout.conf.
        make_test_repo(&overlay_dir);

        let masters_override = vec!["gentoo".to_string()];
        let repo = Repository::builder()
            .in_memory_cache()
            .open_with_masters(
                overlay_dir.path(),
                repos_dir.path(),
                Some(&masters_override),
                None,
            )
            .unwrap();
        assert_eq!(repo.masters().len(), 1);
        assert_eq!(repo.masters()[0].path(), master_dir);
    }

    // With no repos.conf override, no `masters =` in `layout.conf`, and no
    // `default_master` given, an overlay opens with zero masters.
    #[test]
    fn open_with_masters_none_declared_anywhere_resolves_no_masters() {
        let repos_dir = tempfile::tempdir().unwrap();
        let overlay_dir = tempfile::tempdir().unwrap();
        make_test_repo(&overlay_dir);

        let repo = Repository::builder()
            .in_memory_cache()
            .open_with_masters(overlay_dir.path(), repos_dir.path(), None, None)
            .unwrap();
        assert!(repo.masters().is_empty());
    }

    // Real portage defaults *every* non-main repo with zero declared
    // masters (neither repos.conf nor layout.conf) to the main repo
    // (`RepoConfigLoader.__init__`) — not to no masters at all. A plain
    // overlay with an empty layout.conf and no override must still pick
    // up `default_master` as its sole master.
    #[test]
    fn open_with_masters_falls_back_to_default_master_when_nothing_declared() {
        let repos_dir = tempfile::tempdir().unwrap();
        let master_dir = repos_dir.path().join("gentoo");
        std::fs::create_dir_all(master_dir.join("metadata")).unwrap();
        std::fs::write(master_dir.join("metadata").join("layout.conf"), "").unwrap();
        std::fs::create_dir_all(master_dir.join("profiles")).unwrap();

        let overlay_dir = tempfile::tempdir().unwrap();
        make_test_repo(&overlay_dir);

        let repo = Repository::builder()
            .in_memory_cache()
            .open_with_masters(overlay_dir.path(), repos_dir.path(), None, Some("gentoo"))
            .unwrap();
        assert_eq!(repo.masters().len(), 1);
        assert_eq!(repo.masters()[0].path(), master_dir);
    }

    // A bare-name match across several categories comes back in a
    // deterministic (sorted-by-category) order, every call, in one
    // process and across repeated processes. The candidate list feeds
    // directly into the ambiguity error message and the `--ask` prompt's
    // *numbered* list (`query::resolve_ambiguous`/`ask_which_candidate`)
    // — a `HashSet`-backed implementation here would shuffle both on every
    // run, letting a user who reruns and retypes the same answer (e.g.
    // "2") land on a different package. Regression test for exactly that
    // (caught in review before it shipped).
    #[test]
    fn find_cpns_bare_name_order_is_deterministic() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        for cat in ["zzz-cat", "app-misc", "mmm-cat", "sys-apps"] {
            std::fs::create_dir_all(dir.path().join(cat).join("dup")).unwrap();
        }
        std::fs::write(
            dir.path().join("profiles").join("categories"),
            "zzz-cat\napp-misc\nmmm-cat\nsys-apps\n",
        )
        .unwrap();

        let expected: Vec<String> = {
            let cpns = repo.find_cpns("dup");
            cpns.iter().map(|c| c.category.to_string()).collect()
        };
        // Sorted, not file-declaration order (zzz-cat was declared first).
        assert_eq!(expected, vec!["app-misc", "mmm-cat", "sys-apps", "zzz-cat"]);
        for _ in 0..10 {
            let cpns = repo.find_cpns("dup");
            let got: Vec<String> = cpns.iter().map(|c| c.category.to_string()).collect();
            assert_eq!(got, expected, "order must be stable across repeated calls");
        }
    }

    #[test]
    fn find_cpns_no_match() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        std::fs::write(dir.path().join("profiles").join("categories"), "sys-apps\n").unwrap();

        let cpns = repo.find_cpns("nonexistent");
        assert!(cpns.is_empty());
    }

    #[test]
    fn find_cpns_cat_pkg_no_match() {
        let dir = tempfile::tempdir().unwrap();
        let repo = make_test_repo(&dir);
        std::fs::create_dir_all(dir.path().join("sys-apps").join("foo")).unwrap();
        std::fs::write(dir.path().join("profiles").join("categories"), "sys-apps\n").unwrap();

        let cpns = repo.find_cpns("sys-apps/nonexistent");
        assert!(cpns.is_empty());
    }
}
