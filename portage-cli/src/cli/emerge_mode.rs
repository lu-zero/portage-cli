//! `em emerge`'s own mode switches — `-s`/`-S`/`-O`/`-C`/`-c`/`-P`/`-W`/`-r`.
//!
//! Flattened onto [`super::EmergeArgs`] only. Not global: `-s`/`-C`/`-c` are
//! emerge actions. Prefix-position `em -r` reaches these via the emerge retry.

/// Emerge's own action-selecting mode switches.
#[derive(winnow_args::Args, Debug, Clone, Default, PartialEq)]
#[arg(
    next_help_heading = "Actions",
    heading("Actions", help = "Pick a different operation than a merge.")
)]
pub struct EmergeModeArgs {
    /// Search package names, each argument a pattern
    ///
    /// Prints a full entry per package; `em search` prints one line each.
    // Drives `crate::search::run_emerge_style`; the applet drives `crate::search::run`.
    #[arg(short = 's', long)]
    pub search: bool,

    /// Search package names and descriptions
    #[arg(short = 'S', long)]
    pub searchdesc: bool,

    /// `n`: match descriptions from the md5-cache, not `metadata/pkg_desc_index`
    #[arg(long, value_name = "y|n")]
    pub search_index: Option<super::YesNo>,

    /// `n`: a name matches only by its text, not also by similarity
    #[arg(long, value_name = "y|n")]
    pub fuzzy_search: Option<super::YesNo>,

    /// How similar, from 0 to 100 percent, a name must be to match (default 80)
    #[arg(long, value_name = "PERCENT")]
    pub search_similarity: Option<f64>,

    /// `n`: a key is a regular expression only after `%`, not when it looks like one
    #[arg(long, value_name = "y|n")]
    pub regex_search_auto: Option<super::YesNo>,

    /// Merge only the named packages, without resolving their dependencies
    #[arg(short = 'O', long)]
    pub nodeps: bool,

    /// Remove the matching installed packages completely, without regard to dependencies
    ///
    /// Every installed slot and version of each atom goes; `-c` removes only what nothing needs.
    #[arg(short = 'C', long, effect = "destructive")]
    pub unmerge: bool,

    /// Remove installed packages that @world does not need
    ///
    /// With atoms, only those are candidates and everything else is kept. The same as `em depclean`.
    // crate::depclean::run forwards to run_with_targets — identical
    // implementation, not merely similar behavior.
    #[arg(short = 'c', long, effect = "destructive")]
    pub depclean: bool,

    /// Remove all but the highest installed version of each atom, ignoring dependencies
    ///
    /// Nothing checks whether another package needs a removed version; `-c` does.
    #[arg(short = 'P', long, effect = "destructive")]
    pub prune: bool,

    /// Remove atoms and `@set`s from the world file, without uninstalling anything
    ///
    /// `n`: removals (`-C`, `-P`, `-c`) leave the world file alone. Otherwise they drop the entries
    /// left matching nothing installed, and a targeted `-c` does not keep a target for its world entry.
    #[arg(
        short = 'W',
        long,
        value_name = "y|n",
        default_missing = "y",
        require_equals
    )]
    pub deselect: Option<super::YesNo>,

    /// Resume the last saved merge
    ///
    /// Takes no atoms: the packages come from the saved merge. Other flags adjust the run, such as
    /// `-r -X cat/pkg` to skip one. `em maint cleanresume` discards the saved merge.
    #[arg(short = 'r', long)]
    pub resume: bool,

    /// Print the system's build configuration, and how the given packages were built
    ///
    /// The profile, CHOST, CFLAGS, FEATURES, USE with its USE_EXPAND groups, ACCEPT_KEYWORDS,
    /// ACCEPT_LICENSE and the repositories. For each installed package named, how it was built and
    /// its `pkg_info` output, run without network on read-only trees. Never installs anything;
    /// `--json` gives JSON, `-v` adds every `@set` and its atoms.
    #[arg(long)]
    pub info: bool,
}

/// The operation an emerge run performs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmergeAction {
    /// `-C`: remove matches without regard to dependencies
    Unmerge,
    /// `-c`: remove what `@world` does not need
    Depclean,
    /// `-P`: remove all but the highest installed version
    Prune,
    /// `-s`/`-S`: search, `descriptions` for `-S`
    Search {
        /// Whether descriptions are matched too
        descriptions: bool,
    },
    /// `-W`: edit the world file only
    Deselect,
    /// `-r`: replay the saved merge
    Resume,
    /// No action flag: merge the atoms
    Merge,
}

impl EmergeModeArgs {
    /// The selected action. When several flags are set, the first in [`EmergeAction`] order wins.
    pub fn action(&self) -> EmergeAction {
        if self.unmerge {
            EmergeAction::Unmerge
        } else if self.depclean {
            EmergeAction::Depclean
        } else if self.prune {
            EmergeAction::Prune
        } else if self.search || self.searchdesc {
            EmergeAction::Search {
                descriptions: self.searchdesc,
            }
        } else if self.deselect == Some(super::YesNo::Y) {
            EmergeAction::Deselect
        } else if self.resume {
            EmergeAction::Resume
        } else {
            EmergeAction::Merge
        }
    }

    /// Whether removals update the world file: all but `--deselect=n`
    pub fn clean_world(&self) -> bool {
        self.deselect != Some(super::YesNo::N)
    }

    /// The set flags among those emerge refuses to combine; `-r` and `-W` are options there.
    pub(super) fn exclusive_actions(&self) -> Vec<&'static str> {
        [
            (self.unmerge, "--unmerge"),
            (self.depclean, "--depclean"),
            (self.prune, "--prune"),
            (self.search || self.searchdesc, "--search"),
            (self.info, "--info"),
        ]
        .into_iter()
        .filter_map(|(set, flag)| set.then_some(flag))
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_follows_dispatch_precedence() {
        let mode = EmergeModeArgs {
            resume: true,
            unmerge: true,
            ..Default::default()
        };
        assert_eq!(mode.action(), EmergeAction::Unmerge);
        let mode = EmergeModeArgs {
            deselect: Some(crate::cli::YesNo::Y),
            search: true,
            ..Default::default()
        };
        assert_eq!(
            mode.action(),
            EmergeAction::Search {
                descriptions: false
            }
        );
        let mode = EmergeModeArgs {
            resume: true,
            deselect: Some(crate::cli::YesNo::Y),
            ..Default::default()
        };
        assert_eq!(mode.action(), EmergeAction::Deselect);
        let mode = EmergeModeArgs {
            search: true,
            searchdesc: true,
            ..Default::default()
        };
        assert_eq!(mode.action(), EmergeAction::Search { descriptions: true });
        assert_eq!(EmergeModeArgs::default().action(), EmergeAction::Merge);
    }

    #[test]
    fn only_emerge_actions_are_exclusive() {
        let mode = EmergeModeArgs {
            unmerge: true,
            depclean: true,
            resume: true,
            ..Default::default()
        };
        assert_eq!(mode.exclusive_actions(), ["--unmerge", "--depclean"]);
        let mode = EmergeModeArgs {
            search: true,
            searchdesc: true,
            deselect: Some(crate::cli::YesNo::Y),
            ..Default::default()
        };
        assert_eq!(mode.exclusive_actions(), ["--search"]);
    }
}
