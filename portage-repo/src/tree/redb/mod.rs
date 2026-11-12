//! A repository stored in redb, written by a sync that never makes a checkout
//!
//! One file, `<location>.redb`: the git objects of one commit, a path index, the md5 of every ebuild
//! and eclass, and the md5-cache entries by `cat/PF`. Entries are checked against those digests,
//! as the tree's own md5-cache may lag behind its ebuilds.

use std::sync::Arc;

use camino::{Utf8Path, Utf8PathBuf};

use super::TreeSource;

mod cache;
mod schema;
mod tree;
mod write;

pub use cache::RedbCache;
pub use schema::{ObjectKind, Oid};
pub use tree::RedbTree;
pub use write::{ObjectReader, PathChange, TreeItem, TreeUpdate, TreeWriter, UpdateSummary};

/// `<location>.redb`
pub(crate) fn tree_file(location: &Utf8Path) -> Utf8PathBuf {
    Utf8PathBuf::from(format!("{location}.redb"))
}

/// The tree in `<location>.redb`; only an absent database permits a checkout fallback.
fn open_tree(location: &Utf8Path) -> std::io::Result<Option<Arc<RedbTree>>> {
    let db = tree_file(location);
    match std::fs::symlink_metadata(&db) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    RedbTree::open(db.clone())
        .map(|tree| Some(Arc::new(tree)))
        .map_err(|e| schema::in_file(&db, e))
}

/// [`open_tree`], as a [`TreeSource`]
pub(crate) fn tree_at(location: &Utf8Path) -> std::io::Result<Option<Arc<dyn TreeSource>>> {
    Ok(open_tree(location)?.map(|tree| tree as Arc<dyn TreeSource>))
}

/// The tree and the entries in `<location>.redb`; `None` only when there is no database
pub(crate) fn storage_at(location: &Utf8Path) -> std::io::Result<Option<super::Storage>> {
    let Some(tree) = open_tree(location)? else {
        return Ok(None);
    };
    let mut storage = super::Storage::checkout(location);
    let cache = Arc::new(RedbCache::new(Arc::clone(&tree)));
    storage.entries = cache.clone();
    storage.primary = cache;
    tracing::debug!("reading {location} from {}", tree.file);
    storage.tree = tree;
    Ok(Some(storage))
}
