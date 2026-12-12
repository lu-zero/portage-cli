//! Package repository abstraction
//!
//! [`InMemoryRepository`] implements the shared
//! [`portage_solver::PackageRepository`], backed by a `HashMap`.

use std::collections::HashMap;

use portage_atom::{Cpn, Cpv};
use portage_solver::{PackageRepository, UseConfig, VersionFacts};

/// In-memory repository backed by a `HashMap`, useful for tests
pub struct InMemoryRepository {
    packages: HashMap<Cpn, Vec<(Cpv, VersionFacts, UseConfig)>>,
}

impl InMemoryRepository {
    /// Create an empty repository
    pub fn new() -> Self {
        Self {
            packages: HashMap::new(),
        }
    }

    /// Add a package version, with its facts and resolved USE policy
    pub fn add(&mut self, cpv: Cpv, facts: VersionFacts, desired_use: UseConfig) {
        self.packages
            .entry(cpv.cpn)
            .or_default()
            .push((cpv, facts, desired_use));
    }
}

impl Default for InMemoryRepository {
    fn default() -> Self {
        Self::new()
    }
}

impl PackageRepository for InMemoryRepository {
    fn all_packages(&self) -> Vec<Cpn> {
        // Sorted: the provider's interning order must not depend on the
        // HashMap's random iteration order.
        let mut packages: Vec<Cpn> = self.packages.keys().cloned().collect();
        packages.sort_by_key(|cpn| cpn.to_string());
        packages
    }

    fn versions_for(&self, cpn: &Cpn) -> Vec<(Cpv, VersionFacts)> {
        self.packages
            .get(cpn)
            .into_iter()
            .flatten()
            .map(|(cpv, facts, _)| (cpv.clone(), facts.clone()))
            .collect()
    }

    fn desired_use(&self, cpv: &Cpv) -> UseConfig {
        self.packages
            .get(&cpv.cpn)
            .and_then(|versions| versions.iter().find(|(c, _, _)| c == cpv))
            .map(|(_, _, use_config)| use_config.clone())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use portage_atom::interner::Interned;
    use portage_solver::PackageDeps;

    fn facts() -> VersionFacts {
        VersionFacts {
            slot: Some(Interned::intern("0")),
            subslot: None,
            repo: None,
            iuse: vec![],
            iuse_defaults: Default::default(),
            deps: PackageDeps::default(),
            required_use: None,
            ..VersionFacts::default()
        }
    }

    #[test]
    fn in_memory_add_and_query() {
        let mut repo = InMemoryRepository::new();
        let cpv = Cpv::parse("dev-lang/rust-1.75.0").unwrap();
        repo.add(cpv.clone(), facts(), UseConfig::default());

        let cpn = Cpn::new("dev-lang", "rust");
        assert_eq!(repo.versions_for(&cpn).len(), 1);
        assert_eq!(repo.all_packages(), vec![cpn]);
        assert!(repo.desired_use(&cpv).enabled_flags().is_empty());
    }

    #[test]
    fn versions_for_unknown_package() {
        let repo = InMemoryRepository::new();
        assert!(repo.versions_for(&Cpn::new("dev-lang", "rust")).is_empty());
    }
}
