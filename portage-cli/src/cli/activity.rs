//! Activity-output flags: where activity/progress events go during a merge
//! (`emerge.rs`) or metadata regen (`regen.rs`). As opposed to merge-*behaviour*
//! flags ([`super::MergeFlags`]) or root-model flags (`--root`, `--local`, …,
//! [`super::Topology`]/[`super::RootArg`]).
//!
//! Flattened onto each applet that drives an activity bus — `em emerge`,
//! `em regen`, and the staged-build applets. Not global. Env `EM_EMERGELOG`
//! is read once in [`super::Cli::effective_activity`].

/// Activity-output sink selection for a merge / regen run
#[derive(winnow_args::Args, Debug, Clone, Default, PartialEq)]
#[arg(
    next_help_heading = "Activity",
    heading("Activity", help = "Where live progress is written.")
)]
pub struct ActivityArgs {
    /// Write progress events as JSON lines to file descriptor N
    ///
    /// For a program running `em`; the descriptor is duplicated, so the caller keeps it open.
    #[arg(long = "activity-fd", value_name = "N")]
    pub activity_fd: Option<i32>,

    /// Append progress events as JSON lines to PATH
    ///
    /// For a pipe, use `--activity-fd`.
    #[arg(long = "activity-jsonl", value_name = "PATH")]
    pub activity_jsonl: Option<String>,

    /// Also log merges to `var/log/emerge.log` in the root, in Portage's format
    ///
    /// Tools that read Portage's log, such as `qlop`, can then follow `em` merges too.
    #[arg(long = "emergelog")]
    pub emergelog: bool,
}
