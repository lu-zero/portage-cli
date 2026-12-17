//! Shared depgraph-related flags for use in both the main CLI and query depgraph subcommand

/// Flags related to dependency graph resolution that can be used by multiple commands
#[derive(
    winnow_args::Args, Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize,
)]
#[serde(default)]
#[arg(
    next_help_heading = "Depgraph",
    heading("Depgraph", help = "How far to re-examine installed dependencies.")
)]
pub struct DepgraphFlags {
    /// Re-examine transitive dependencies
    ///
    /// With `-u`, every installed package in the plan's tree moves to its newest version in its slot.
    /// Alone, a dependency on any slot (`:*`) takes the newest slot over an installed one.
    #[arg(short = 'D', long)]
    pub deep: bool,

    /// Reinstall packages whose USE or IUSE would change
    ///
    /// Only packages in the plan are checked; add `-D` to check the whole tree.
    #[arg(short = 'N', long)]
    pub newuse: bool,

    /// Like `-N`, but only when a flag in both the installed and the current IUSE changes
    ///
    /// Flags added to or dropped from IUSE do not count.
    #[arg(short = 'U', long = "changed-use")]
    pub changed_use: bool,

    /// Solver backend to resolve with
    #[arg(long, value_name = "pubgrub|resolvo", default = "pubgrub")]
    pub resolver: Resolver,
}

/// Solver backend for a resolving command
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    winnow_args::ValueEnum,
    serde::Serialize,
    serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Resolver {
    /// The default PubGrub backend
    #[default]
    Pubgrub,
    /// The resolvo backend (requires the `resolvo` Cargo feature)
    Resolvo,
}
