//! Merge-behavior flags: everything `emerge_atoms`/`run_merge_plan` read to
//! decide *how* to resolve and build, as opposed to root-model flags
//! ([`super::Topology`]/[`super::RootArg`]) or depgraph-shape flags
//! ([`super::DepgraphFlags`]).
//!
//! Flattened onto each merge-shaped applet (`EmergeArgs`, `CrossdevArgs`,
//! `ToolchainArgs`, `StagesArgs`, `SetupArgs`, `Revdep`, `Depclean`). Not
//! global: `-a` must not reach `use`. Prefix-position `em -uD @world` reaches
//! these via the emerge retry, not a second flatten on [`super::Cli`].
//!
//! `--search`/`--searchdesc`/`--nodeps` are not here: they select a different
//! emerge *action* ([`super::EmergeModeArgs`]), or a per-step `EmergeOpts`
//! override in the staged bootstrap.
#[derive(
    winnow_args::Args, Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize,
)]
#[serde(default)]
#[arg(
    next_help_heading = "Merge",
    heading("Merge", help = "How the solver and build scheduler behave.")
)]
pub struct MergeFlags {
    /// Ask for confirmation before performing actions
    #[arg(short = 'a', long)]
    pub ask: bool,

    /// Update installed packages to newest available versions
    #[arg(short = 'u', long)]
    pub update: bool,

    /// Write the USE changes the plan needs to /etc/portage/package.use/
    #[arg(long)]
    pub autounmask_write: bool,

    /// Build and install packages but do not add them to the world file
    #[arg(short = '1', long = "oneshot")]
    pub oneshot: bool,

    /// Only fetch distfiles, do not build or install
    #[arg(short = 'f', long)]
    pub fetchonly: bool,

    /// Fetch every SRC_URI file of the planned packages, whatever their USE, instead of building
    #[arg(short = 'F', long)]
    pub fetch_all_uri: bool,

    /// Build binary packages for all merged packages
    #[arg(short = 'b', long)]
    pub buildpkg: bool,

    /// Build binary packages without installing them
    ///
    /// Build-time dependencies must already be installed: none are planned.
    #[arg(short = 'B', long)]
    pub buildpkgonly: bool,

    /// Use binary packages if available, otherwise fall back to source
    #[arg(short = 'k', long)]
    pub usepkg: bool,

    /// Only use binary packages, fail if none available
    #[arg(short = 'K', long)]
    pub usepkgonly: bool,

    /// Fetch binary packages for all requested packages
    #[arg(short = 'g', long)]
    pub getbinpkg: bool,

    /// Only fetch binary packages, do not install
    #[arg(short = 'G', long)]
    pub getbinpkgonly: bool,

    /// Rebuild the whole dependency tree, as if nothing were installed
    #[arg(short = 'e', long)]
    pub emptytree: bool,

    /// Show the plan as a tree, each package under the one that pulled it in
    #[arg(short = 't', long)]
    pub tree: bool,

    /// Print the plan as JSON instead of text
    ///
    /// Takes precedence over `--tree`.
    #[arg(long)]
    pub json: bool,

    /// Only merge dependencies, not the specified packages themselves
    #[arg(short = 'o', long)]
    pub onlydeps: bool,

    /// Do not replace installed packages that are already the same version
    #[arg(short = 'n', long)]
    pub noreplace: bool,

    /// Leave a named package alone when an installed version satisfies it, like `-n`
    ///
    /// `-u`, `-N` and `-U` imply it; `--selective=n` turns it off whatever else is given.
    #[arg(long, value_name = "y|n", default_missing = "y", require_equals)]
    pub selective: Option<YesNo>,

    /// Build up to N packages at once, in dependency order
    ///
    /// Packages are still installed one at a time. The default is 1.
    #[arg(short = 'j', long, value_name = "N")]
    pub jobs: Option<u32>,

    /// Start no further parallel build while the 1-minute load average is above LOAD
    ///
    /// The first build always starts. The load is shown on the `Jobs:` status line.
    #[arg(short = 'l', long, value_name = "LOAD")]
    pub load_average: Option<f64>,

    /// Skip `EMERGE_DEFAULT_OPTS` and `EM_DEFAULT_OPTS`
    #[arg(long)]
    pub ignore_default_opts: bool,

    /// Keep merging the rest of the plan after a package fails
    #[arg(
        long,
        warning = "The run carries on past failures and lists them at the end."
    )]
    pub keep_going: bool,

    /// Accepted and ignored
    ///
    /// `--autounmask-write` decides whether the changes a plan needs are written.
    #[arg(long)]
    pub autounmask: bool,

    /// Let the solver change USE flags to satisfy REQUIRED_USE
    ///
    /// Off by default, when violations are only reported. Each change it makes is reported.
    #[arg(long)]
    pub autosolve_use: bool,

    /// Break a dependency cycle no install order satisfies by building one package twice
    ///
    /// First with the USE flags that close the cycle off, then with them on once the rest of the
    /// cycle is built. On unless `--cycle-split=n`.
    #[arg(long, value_name = "y|n", default_missing = "y", require_equals)]
    pub cycle_split: Option<YesNo>,

    /// With `-p` or `-a`, print when the plan is expected to finish
    ///
    /// Each package takes the median of its recent successful merges; the total accounts for
    /// `--jobs` where the build order allows. Shown even when the plan needs USE or mask changes.
    #[arg(long = "eta")]
    pub eta: bool,

    /// Re-solve with the installed packages whose dependencies the plan breaks
    ///
    /// The default; this flag also overrides `--complete-graph-if-new-ver n`. A broken package, such
    /// as `clang` pinned to the `llvm` being upgraded, is updated with it, or holds the update back.
    #[arg(long)]
    pub complete_graph: bool,

    /// `n`: do not re-solve a plan that breaks installed packages' dependencies, only report them
    #[arg(long, value_name = "y|n")]
    pub complete_graph_if_new_ver: Option<YesNo>,

    /// Follow the build-time dependencies (DEPEND, BDEPEND) of installed packages that are kept
    ///
    /// With `--deep`, their upgrades and missing build tools enter the plan; `em depclean` keeps
    /// them installed. Unset, it is on for depclean, and for installs unless binary packages are
    /// used or `--with-bdeps-auto n` is given.
    #[arg(long, value_name = "y|n")]
    pub with_bdeps: Option<YesNo>,

    /// `n`: an install does not turn `--with-bdeps` on by itself
    #[arg(long, value_name = "y|n")]
    pub with_bdeps_auto: Option<YesNo>,

    /// Exclude the specified atom from being merged
    #[arg(short = 'X', long, value_name = "ATOM")]
    pub exclude: Vec<String>,

    /// Require only RDEPEND, not DEPEND, to be met in the target root
    ///
    /// For bootstrapping a cross target, whose empty sysroot cannot provide DEPEND such as
    /// `virtual/os-headers` yet. `em crossdev --setup` always applies it.
    #[arg(long = "root-deps")]
    pub root_deps: bool,
}

/// A `y`/`n` flag value
#[derive(Clone, Copy, Debug, PartialEq, Eq, winnow_args::ValueEnum, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum YesNo {
    /// Yes
    Y,
    /// No
    N,
}

/// Also reads the plain booleans older resume files saved for `with_bdeps`
impl<'de> serde::Deserialize<'de> for YesNo {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Saved {
            Bool(bool),
            Text(String),
        }
        match Saved::deserialize(deserializer)? {
            Saved::Bool(true) => Ok(Self::Y),
            Saved::Bool(false) => Ok(Self::N),
            Saved::Text(t) if t == "y" => Ok(Self::Y),
            Saved::Text(t) if t == "n" => Ok(Self::N),
            Saved::Text(t) => Err(serde::de::Error::custom(format!(
                "expected y or n, got {t}"
            ))),
        }
    }
}

/// `--jobs` value for Portage's bare `--jobs`: no limit on concurrent builds.
pub(crate) const UNLIMITED_JOBS: u32 = u32::MAX;

/// What a merge run does with each package of its plan
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunMode {
    /// Build or reuse the package and install it
    Merge,
    /// `-B`: build a binary package and install nothing
    BuildPkgOnly,
    /// `-f`/`-F`: download what the package needs; `all_uri` takes every SRC_URI entry, whatever the USE
    Fetch {
        /// `-F`
        all_uri: bool,
    },
}

impl RunMode {
    /// Whether the run changes the target root: only a plain merge does
    pub fn installs(self) -> bool {
        self == Self::Merge
    }
}

impl MergeFlags {
    /// What the run does with its plan; fetching wins over `-B`
    pub fn run_mode(&self) -> RunMode {
        if self.fetchonly || self.fetch_all_uri {
            RunMode::Fetch {
                all_uri: self.fetch_all_uri,
            }
        } else if self.buildpkgonly {
            RunMode::BuildPkgOnly
        } else {
            RunMode::Merge
        }
    }

    /// Whether the plan may build a package twice to open a dependency cycle: all but `--cycle-split=n`
    pub fn cycle_split(&self) -> bool {
        self.cycle_split != Some(YesNo::N)
    }

    /// Whether an install follows kept packages' build-time deps: emerge's `--with-bdeps`, `auto`
    /// unless binary packages are in use
    pub fn install_bdeps(&self) -> bool {
        match self.with_bdeps {
            Some(value) => value == YesNo::Y,
            None => {
                let binpkgs =
                    self.usepkg || self.usepkgonly || self.getbinpkg || self.getbinpkgonly;
                self.with_bdeps_auto != Some(YesNo::N) && !binpkgs
            }
        }
    }

    /// Whether the solve is redone when the plan breaks an installed package's dependencies
    pub fn repair_broken_installed(&self) -> bool {
        self.complete_graph || self.complete_graph_if_new_ver != Some(YesNo::N)
    }

    /// `--selective`, or `-n`: `None` leaves it to `-u`, `-N` and `-U`
    pub fn selective(&self) -> Option<bool> {
        match self.selective {
            Some(YesNo::N) => Some(false),
            Some(YesNo::Y) => Some(true),
            None => self.noreplace.then_some(true),
        }
    }

    /// Whether depclean keeps installed packages' build-time deps: all but `--with-bdeps n`
    pub fn depclean_bdeps(&self) -> bool {
        self.with_bdeps != Some(YesNo::N)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fetching_wins_and_only_a_plain_merge_installs() {
        let mode = |f: MergeFlags| f.run_mode();
        let base = MergeFlags::default();
        assert_eq!(mode(base.clone()), RunMode::Merge);
        let all_uri = MergeFlags {
            fetch_all_uri: true,
            buildpkgonly: true,
            ..base.clone()
        };
        assert_eq!(mode(all_uri), RunMode::Fetch { all_uri: true });
        let fetch_b = MergeFlags {
            fetchonly: true,
            buildpkgonly: true,
            ..base.clone()
        };
        assert_eq!(mode(fetch_b), RunMode::Fetch { all_uri: false });
        let b = MergeFlags {
            buildpkgonly: true,
            ..base
        };
        assert_eq!(mode(b), RunMode::BuildPkgOnly);
        assert!(RunMode::Merge.installs());
        assert!(!RunMode::BuildPkgOnly.installs());
        assert!(!RunMode::Fetch { all_uri: true }.installs());
    }

    #[test]
    fn broken_installed_repair_is_on_unless_turned_off() {
        assert!(MergeFlags::default().repair_broken_installed());
        let off = MergeFlags {
            complete_graph_if_new_ver: Some(YesNo::N),
            ..MergeFlags::default()
        };
        assert!(!off.repair_broken_installed());
        let forced = MergeFlags {
            complete_graph: true,
            ..off
        };
        assert!(forced.repair_broken_installed());
    }

    #[test]
    fn with_bdeps_defaults_to_auto() {
        let unset = MergeFlags::default();
        assert!(unset.install_bdeps());
        assert!(unset.depclean_bdeps());

        let binpkgs = MergeFlags {
            getbinpkg: true,
            ..MergeFlags::default()
        };
        assert!(!binpkgs.install_bdeps());
        let forced = MergeFlags {
            with_bdeps: Some(YesNo::Y),
            ..binpkgs
        };
        assert!(forced.install_bdeps());

        let no_auto = MergeFlags {
            with_bdeps_auto: Some(YesNo::N),
            ..MergeFlags::default()
        };
        assert!(!no_auto.install_bdeps());
        assert!(no_auto.depclean_bdeps());

        let off = MergeFlags {
            with_bdeps: Some(YesNo::N),
            ..MergeFlags::default()
        };
        assert!(!off.install_bdeps());
        assert!(!off.depclean_bdeps());
    }

    #[test]
    fn an_old_resume_files_boolean_with_bdeps_still_loads() {
        let old: MergeFlags = serde_json::from_str(r#"{"with_bdeps": true}"#).unwrap();
        assert_eq!(old.with_bdeps, Some(YesNo::Y));
        let new: MergeFlags = serde_json::from_str(r#"{"with_bdeps": "n"}"#).unwrap();
        assert_eq!(new.with_bdeps, Some(YesNo::N));
    }
}
