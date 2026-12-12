//! Bridge between [`portage_atom`] and the [`resolvo`] dependency solver
//!
//! This crate maps Portage package atoms, versions, and dependency trees onto
//! resolvo's generic solver interface, using the shared [`portage_solver`]
//! vocabulary.
#![warn(missing_docs)]

mod order;
mod pool;
mod provider;
mod repository;
mod version_match;

pub use pool::{
    DepEdge, InstalledEntry, InstalledSet, PackageName, PortagePool, VersionConstraint,
};
pub use portage_atom::interner;
pub use portage_solver::{
    DepClass, InstalledPackage, InstalledPolicy, PackageDeps, PackageRepository, UseConfig,
    UseFlagState, VersionFacts,
};
pub use provider::PortageDependencyProvider;
pub use repository::InMemoryRepository;
pub use version_match::version_matches;

#[cfg(test)]
mod solver_tests;
