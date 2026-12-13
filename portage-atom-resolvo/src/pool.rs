//! Arena-based pool mapping resolvo IDs to portage-atom types
//!
//! [`PortagePool`] provides the storage that backs every resolvo identifier
//! ([`NameId`], [`SolvableId`], [`VersionSetId`], etc.) with a concrete
//! portage-atom value. The provider and interner implementations index into
//! this pool.

use std::collections::HashMap;

use portage_atom::interner::{DefaultInterner, Interned};
use portage_atom::{Cpn, Cpv, Operator, Version};
use portage_solver::{
    DepClass, InstalledPackage, MergeRoot, PackageDeps, RequiredUse, UseConfig, VersionFacts,
};
use resolvo::{
    ConditionId, DenseIndex, NameId, SolvableId, StringId, VersionSetId, VersionSetUnionId,
};
use version_ranges::Ranges;

/// A labeled dependency edge between two solvables in a solution
///
/// Produced by
/// [`PortageDependencyProvider::dependency_graph`](crate::PortageDependencyProvider::dependency_graph)
/// to give callers the full dep-class–annotated graph needed for install
/// ordering and cycle analysis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepEdge {
    /// The depending solvable
    pub from: SolvableId,
    /// The dependency target
    pub to: SolvableId,
    /// Which dependency class this edge comes from
    pub class: DepClass,
    /// The USE flag gating the dependency, if it was inside `flag? ( ... )`
    pub via_use_flag: Option<Interned<DefaultInterner>>,
}

/// Package name used as the resolvo name axis
///
/// Slots are encoded into the name so that packages in different slots
/// (e.g. `dev-lang/python:3.11` vs `dev-lang/python:3.12`) are treated
/// as independent names by the solver.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PackageName {
    /// Category/package name
    pub cpn: Cpn,
    /// Slot encoded into the name axis, or `None` when slot-agnostic
    pub slot: Option<Interned<DefaultInterner>>,
}

impl std::fmt::Display for PackageName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.cpn)?;
        if let Some(slot) = &self.slot {
            write!(f, ":{}", slot)?;
        }
        Ok(())
    }
}

/// A candidate version: identity, facts and the resolved USE policy.
#[derive(Debug, Clone)]
pub(crate) struct Candidate {
    /// Category/package/version of this candidate
    pub cpv: Cpv,
    /// Declared slot, if any
    pub slot: Option<Interned<DefaultInterner>>,
    /// Declared subslot, if any
    pub subslot: Option<Interned<DefaultInterner>>,
    /// Originating repository, if known
    pub repo: Option<Interned<DefaultInterner>>,
    /// Dependencies separated by PMS dependency class
    pub dependencies: PackageDeps,
    /// The caller's resolved USE policy for this version
    pub desired_use: UseConfig,
    /// `REQUIRED_USE`, encoded only for flags the caller ceded
    pub required_use: Option<RequiredUse>,
    /// Outside the caller's keyword/mask/license acceptance
    pub needs_unmask: bool,
    /// Live ebuild (`*9999` shape, or `PROPERTIES=live`)
    pub live: bool,
    /// Installed version the repository does not offer
    pub installed_only: bool,
}

/// Version constraint derived from a [`portage_atom::DepEntry`]
///
/// `filter_candidates` returns candidates whose version **matches**
/// `(operator, version)` and whose slot/sub-slot/repo/USE facts satisfy the
/// constraint.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VersionConstraint {
    /// Category/package the constraint applies to
    pub cpn: Cpn,
    /// Comparison operator (`=`, `>=`, `~`, …)
    pub operator: Operator,
    /// Version operand the operator compares against
    pub version: Version,
    /// Whether the version operand is a `=*` glob (`=foo-1.2*`)
    pub glob: bool,
    /// Exact version range; when set it decides version matching instead of
    /// `operator`/`glob`/`version`
    pub version_set: Option<Ranges<Version>>,
    /// Required slot, if the atom pins one
    pub slot: Option<Interned<DefaultInterner>>,
    /// Required subslot, if the atom pins one
    pub subslot: Option<Interned<DefaultInterner>>,
    /// Required `::repo`, if the atom pins one
    pub repo: Option<Interned<DefaultInterner>>,
    /// USE constraints `[flag]`/`[-flag]` as `(flag, enabled)` pairs
    pub use_constraints: Vec<(Interned<DefaultInterner>, bool)>,
}

impl std::fmt::Display for VersionConstraint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.version_set {
            Some(set) => write!(f, "{}-{}", self.cpn, set)?,
            None => {
                write!(f, "{}{}-{}", self.operator, self.cpn, self.version)?;
                if self.glob {
                    write!(f, "*")?;
                }
            }
        }
        if let Some(slot) = &self.slot {
            write!(f, ":{}", slot)?;
            if let Some(subslot) = &self.subslot {
                write!(f, "/{}", subslot)?;
            }
        }
        if !self.use_constraints.is_empty() {
            write!(f, "[")?;
            for (i, (flag, enabled)) in self.use_constraints.iter().enumerate() {
                if i > 0 {
                    write!(f, ",")?;
                }
                if *enabled {
                    write!(f, "{}", flag)?;
                } else {
                    write!(f, "-{}", flag)?;
                }
            }
            write!(f, "]")?;
        }
        if let Some(repo) = &self.repo {
            write!(f, "::{}", repo)?;
        }
        Ok(())
    }
}

/// Arena-based storage for all resolvo-interned objects
///
/// Every resolvo ID type is backed by a `Vec` here, indexed by the ID's
/// inner `usize`. Reverse-lookup `HashMap`s prevent duplicate interning.
pub struct PortagePool {
    // NameId arena
    pub(crate) names: Vec<PackageName>,
    pub(crate) name_roots: Vec<MergeRoot>,
    pub(crate) names_rev: HashMap<(PackageName, MergeRoot), NameId>,

    // SolvableId arena
    pub(crate) solvables: Vec<Candidate>,
    pub(crate) solvable_names: Vec<NameId>,

    // VersionSetId arena
    pub(crate) version_sets: Vec<VersionConstraint>,
    pub(crate) version_set_names: Vec<NameId>,
    pub(crate) version_sets_rev: HashMap<(NameId, VersionConstraint), VersionSetId>,

    // VersionSetUnionId arena
    pub(crate) version_set_unions: Vec<Vec<VersionSetId>>,

    // ConditionId arena (reserved for future USE-as-conditions)
    pub(crate) conditions: Vec<resolvo::Condition>,

    // StringId arena
    pub(crate) strings: Vec<String>,
}

impl PortagePool {
    /// Create an empty pool
    pub fn new() -> Self {
        Self {
            names: Vec::new(),
            name_roots: Vec::new(),
            names_rev: HashMap::new(),
            solvables: Vec::new(),
            solvable_names: Vec::new(),
            version_sets: Vec::new(),
            version_set_names: Vec::new(),
            version_sets_rev: HashMap::new(),
            version_set_unions: Vec::new(),
            conditions: Vec::new(),
            strings: Vec::new(),
        }
    }

    // --- NameId ---

    /// Intern a package name at the target root, returning the existing ID
    /// if already interned
    pub fn intern_name(&mut self, name: PackageName) -> NameId {
        self.intern_name_at(name, MergeRoot::Target)
    }

    /// Intern a package name at `root`
    ///
    /// The same package can be a distinct node at more than one root, so the
    /// merge destination is part of the name's identity.
    pub fn intern_name_at(&mut self, name: PackageName, root: MergeRoot) -> NameId {
        if let Some(&id) = self.names_rev.get(&(name.clone(), root)) {
            return id;
        }
        let id = NameId::from_index(self.names.len());
        self.names_rev.insert((name.clone(), root), id);
        self.names.push(name);
        self.name_roots.push(root);
        id
    }

    /// Look up the [`PackageName`] for a [`NameId`]
    pub fn resolve_name(&self, id: NameId) -> &PackageName {
        &self.names[id.to_index()]
    }

    /// Merge destination of a [`NameId`]
    pub fn name_root(&self, id: NameId) -> MergeRoot {
        self.name_roots[id.to_index()]
    }

    // --- SolvableId ---

    /// Add a solvable (concrete package version) to the pool
    pub(crate) fn intern_solvable(&mut self, name_id: NameId, meta: Candidate) -> SolvableId {
        let id = SolvableId::from_index(self.solvables.len());
        self.solvables.push(meta);
        self.solvable_names.push(name_id);
        id
    }

    /// Look up the metadata for a [`SolvableId`]
    pub(crate) fn resolve_solvable(&self, id: SolvableId) -> &Candidate {
        &self.solvables[id.to_index()]
    }

    /// Look up the [`NameId`] for a [`SolvableId`]
    pub fn solvable_name(&self, id: SolvableId) -> NameId {
        self.solvable_names[id.to_index()]
    }

    // --- VersionSetId ---

    /// Intern a version constraint, deduplicating by value
    pub fn intern_version_set(
        &mut self,
        name_id: NameId,
        constraint: VersionConstraint,
    ) -> VersionSetId {
        let key = (name_id, constraint.clone());
        if let Some(&id) = self.version_sets_rev.get(&key) {
            return id;
        }
        let id = VersionSetId::from_index(self.version_sets.len());
        self.version_sets_rev.insert(key, id);
        self.version_sets.push(constraint);
        self.version_set_names.push(name_id);
        id
    }

    /// Look up the constraint for a [`VersionSetId`]
    pub fn resolve_version_set(&self, id: VersionSetId) -> &VersionConstraint {
        &self.version_sets[id.to_index()]
    }

    /// Look up the [`NameId`] for a [`VersionSetId`]
    pub fn version_set_name(&self, id: VersionSetId) -> NameId {
        self.version_set_names[id.to_index()]
    }

    /// Return the number of interned version sets
    pub fn version_set_count(&self) -> usize {
        self.version_sets.len()
    }

    // --- VersionSetUnionId ---

    /// Intern a union (OR) of version sets
    pub fn intern_version_set_union(&mut self, sets: Vec<VersionSetId>) -> VersionSetUnionId {
        let id = VersionSetUnionId::from_index(self.version_set_unions.len());
        self.version_set_unions.push(sets);
        id
    }

    /// Look up the version sets in a union
    pub fn resolve_version_set_union(&self, id: VersionSetUnionId) -> &[VersionSetId] {
        &self.version_set_unions[id.to_index()]
    }

    /// Replace the version sets in a union, keeping its id
    pub(crate) fn set_version_set_union(&mut self, id: VersionSetUnionId, sets: Vec<VersionSetId>) {
        self.version_set_unions[id.to_index()] = sets;
    }

    // --- ConditionId ---

    /// Intern a condition
    pub fn intern_condition(&mut self, condition: resolvo::Condition) -> ConditionId {
        let id = ConditionId::from_index(self.conditions.len());
        self.conditions.push(condition);
        id
    }

    /// Look up a condition
    pub fn resolve_condition(&self, id: ConditionId) -> &resolvo::Condition {
        &self.conditions[id.to_index()]
    }

    // --- StringId ---

    /// Intern a string (used for solver error messages)
    pub fn intern_string(&mut self, s: String) -> StringId {
        let id = StringId::from_index(self.strings.len());
        self.strings.push(s);
        id
    }

    /// Look up an interned string
    pub fn resolve_string(&self, id: StringId) -> &str {
        &self.strings[id.to_index()]
    }
}

impl Default for PortagePool {
    fn default() -> Self {
        Self::new()
    }
}

/// An installed package and the facts to inject when the repository lacks it.
#[derive(Debug, Clone)]
pub struct InstalledEntry {
    /// Identity, policy and active USE.
    pub package: InstalledPackage,
    /// Metadata for a package the repository does not offer.
    pub facts: Option<VersionFacts>,
}

/// Packages currently installed on the system.
///
/// Installed packages not found in the repository are injected into the
/// candidate pool from their [`InstalledEntry::facts`].
#[derive(Debug, Clone, Default)]
pub struct InstalledSet {
    pub(crate) entries: Vec<InstalledEntry>,
}

impl InstalledSet {
    /// Create an empty installed set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add an installed package, with the facts to use if the repository lacks it.
    pub fn add(&mut self, package: InstalledPackage, facts: Option<VersionFacts>) {
        self.entries.push(InstalledEntry { package, facts });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intern_name_roundtrip() {
        let mut pool = PortagePool::new();
        let name = PackageName {
            cpn: Cpn::new("dev-lang", "rust"),
            slot: None,
        };
        let id = pool.intern_name(name.clone());
        assert_eq!(pool.resolve_name(id), &name);
    }

    #[test]
    fn intern_name_dedup() {
        let mut pool = PortagePool::new();
        let name = PackageName {
            cpn: Cpn::new("dev-lang", "rust"),
            slot: None,
        };
        let id1 = pool.intern_name(name.clone());
        let id2 = pool.intern_name(name);
        assert_eq!(id1, id2);
    }

    #[test]
    fn intern_name_different_slots() {
        let mut pool = PortagePool::new();
        let a = pool.intern_name(PackageName {
            cpn: Cpn::new("dev-lang", "python"),
            slot: Some(Interned::intern("3.11")),
        });
        let b = pool.intern_name(PackageName {
            cpn: Cpn::new("dev-lang", "python"),
            slot: Some(Interned::intern("3.12")),
        });
        assert_ne!(a, b);
    }

    #[test]
    fn intern_solvable_roundtrip() {
        let mut pool = PortagePool::new();
        let name_id = pool.intern_name(PackageName {
            cpn: Cpn::new("dev-lang", "rust"),
            slot: None,
        });
        let meta = Candidate {
            cpv: Cpv::parse("dev-lang/rust-1.75.0").unwrap(),
            slot: Some(Interned::intern("0")),
            subslot: None,
            repo: None,
            dependencies: PackageDeps::default(),
            desired_use: UseConfig::default(),
            required_use: None,
            needs_unmask: false,
            live: false,
            installed_only: false,
        };
        let sid = pool.intern_solvable(name_id, meta);
        assert_eq!(pool.solvable_name(sid), name_id);
        assert_eq!(
            pool.resolve_solvable(sid).cpv,
            Cpv::parse("dev-lang/rust-1.75.0").unwrap()
        );
    }

    #[test]
    fn intern_version_set_dedup() {
        let mut pool = PortagePool::new();
        let name_id = pool.intern_name(PackageName {
            cpn: Cpn::new("dev-lang", "rust"),
            slot: None,
        });
        let c = VersionConstraint {
            cpn: Cpn::new("dev-lang", "rust"),
            operator: Operator::GreaterOrEqual,
            version: Version::parse("1.75.0").unwrap(),
            glob: false,
            slot: None,
            subslot: None,
            repo: None,
            use_constraints: vec![],
            version_set: None,
        };
        let id1 = pool.intern_version_set(name_id, c.clone());
        let id2 = pool.intern_version_set(name_id, c);
        assert_eq!(id1, id2);
    }

    #[test]
    fn intern_string_roundtrip() {
        let mut pool = PortagePool::new();
        let id = pool.intern_string("hello".into());
        assert_eq!(pool.resolve_string(id), "hello");
    }
}
