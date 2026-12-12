//! In-memory repository fixture
//!
//! The repository trait and its installed-version view are shared vocabulary
//! in [`portage_solver`]; this module keeps the in-memory implementation the
//! pubgrub tests and the differential suite build scenarios into.

use std::collections::HashMap;

use portage_atom::{Cpn, Cpv};

use portage_solver::{IUseDefault, PackageRepository, UseConfig, VersionFacts};

/// A simple in-memory repository for testing
#[derive(Clone)]
pub struct InMemoryRepository {
    packages: HashMap<Cpn, Vec<(Cpv, VersionFacts)>>,
    /// Global desired USE, folded with each version's IUSE defaults by
    /// [`PackageRepository::desired_use`]
    use_config: UseConfig,
}

impl Default for InMemoryRepository {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryRepository {
    /// Create an empty repository with a default (empty) USE configuration
    pub fn new() -> Self {
        Self {
            packages: HashMap::new(),
            use_config: UseConfig::new(),
        }
    }

    /// Set the global desired USE returned (folded with IUSE defaults) by
    /// [`PackageRepository::desired_use`].
    pub fn set_use_config(&mut self, config: UseConfig) {
        self.use_config = config;
    }

    /// Add a package version with the given slot/subslot and dependencies
    ///
    /// Convenience wrapper over [`Self::add_version_full`] with no IUSE and no
    /// `REQUIRED_USE`.
    pub fn add_version(
        &mut self,
        cpv: Cpv,
        slot: Option<portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>>,
        subslot: Option<portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>>,
        deps: portage_solver::PackageDeps,
    ) {
        self.add_version_full(cpv, slot, subslot, None, vec![], deps);
    }

    /// Add a package version that also declares an IUSE set
    ///
    /// Like [`Self::add_version`] but records the version's `IUSE` flags.
    pub fn add_version_with_iuse(
        &mut self,
        cpv: Cpv,
        slot: Option<portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>>,
        subslot: Option<portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>>,
        iuse: Vec<portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>>,
        deps: portage_solver::PackageDeps,
    ) {
        self.add_version_full(cpv, slot, subslot, None, iuse, deps);
    }

    /// Insert a fully-constructed [`VersionFacts`] for the given CPV
    ///
    /// Use this when you already have slot, subslot, repo, iuse, iuse_defaults,
    /// and deps assembled — e.g. when bridging from an external metadata cache.
    pub fn add_package_versions(&mut self, cpv: Cpv, versions: VersionFacts) {
        let cpn = cpv.cpn;
        self.packages.entry(cpn).or_default().push((cpv, versions));
    }

    /// Insert a version using the full set of fields (slot/subslot/repo/iuse/deps)
    ///
    /// Internal helper used by `add_version*` shims and by `InMemoryRepository`
    /// test fixtures. Callers that already have a `VersionFacts` should use
    /// `add_package_versions` instead.
    pub fn add_version_full(
        &mut self,
        cpv: Cpv,
        slot: Option<portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>>,
        subslot: Option<portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>>,
        repo: Option<portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>>,
        iuse: Vec<portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>>,
        deps: portage_solver::PackageDeps,
    ) {
        let cpn = cpv.cpn;
        self.packages.entry(cpn).or_default().push((
            cpv,
            VersionFacts {
                slot,
                subslot,
                repo,
                iuse,
                iuse_defaults: HashMap::new(),
                deps,
                required_use: None,
                empty_any_of_matches: true,
                needs_unmask: false,
                live: false,
            },
        ));
    }

    /// Insert a version carrying a `REQUIRED_USE` fact (for Level-C tests)
    pub fn add_version_with_required_use(
        &mut self,
        cpv: Cpv,
        slot: Option<portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>>,
        iuse: Vec<portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>>,
        deps: portage_solver::PackageDeps,
        required_use: portage_solver::RequiredUse,
    ) {
        let cpn = cpv.cpn;
        self.packages.entry(cpn).or_default().push((
            cpv,
            VersionFacts {
                slot,
                subslot: None,
                repo: None,
                iuse,
                iuse_defaults: HashMap::new(),
                deps,
                required_use: Some(required_use),
                empty_any_of_matches: true,
                needs_unmask: false,
                live: false,
            },
        ));
    }
}

impl PackageRepository for InMemoryRepository {
    fn all_packages(&self) -> Vec<Cpn> {
        self.packages.keys().cloned().collect()
    }

    fn desired_use(&self, cpv: &Cpv) -> UseConfig {
        // Test/benchmark fixture only (see the struct doc) — synthetic data
        // never needs the real make.conf-vs-environment wildcard distinction
        // `portage_solver::resolve_effective_use` models, so this just fills
        // in each IUSE default for a flag the fixture's base config left unset.
        let mut cfg = self.use_config.clone();
        if let Some(versions) = self.packages.get(&cpv.cpn)
            && let Some((_, meta)) = versions.iter().find(|(c, _)| c.version == cpv.version)
        {
            for (flag, def) in &meta.iuse_defaults {
                if cfg.get_opt(*flag).is_none() {
                    match def {
                        IUseDefault::Enabled => cfg.enable(*flag),
                        IUseDefault::Disabled => cfg.disable(*flag),
                    }
                }
            }
        }
        cfg
    }

    fn versions_for(&self, cpn: &Cpn) -> Vec<(Cpv, VersionFacts)> {
        self.packages
            .get(cpn)
            .map(|v| {
                v.iter()
                    .map(|(cpv, meta)| (cpv.clone(), meta.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_memory_repo() {
        let mut repo = InMemoryRepository::new();
        let cpv = Cpv::parse("dev-libs/openssl-3.0.0").unwrap();
        let cpn = Cpn::parse("dev-libs/openssl").unwrap();
        repo.add_version(
            cpv,
            Some(portage_atom::interner::Interned::intern("0")),
            None,
            portage_solver::PackageDeps::default(),
        );
        assert_eq!(repo.all_packages().len(), 1);
        assert_eq!(repo.versions_for(&cpn).len(), 1);
    }
}
