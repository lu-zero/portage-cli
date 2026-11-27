use std::collections::{HashMap, HashSet};
use std::io::Write as _;

use anstyle::{AnsiColor, Effects, Style};
use portage_atom::interner::{DefaultInterner, Interned};
use portage_atom::{Cpn, Cpv, Version};
use portage_atom_pubgrub::{
    CededFlag, DepClass, DroppedDep, PortagePackage, UseConfig, UseFlagRequirement, UseFlagState,
};
use portage_metadata::CacheEntry;

pub(super) use crate::style::{
    C_BOLD, C_ERROR, C_OLDVERSION, C_PKG, C_PKG_BINARY, C_PKG_BINARY_SELECTED, C_PKG_NOMERGE,
    C_PKG_NOMERGE_SELECTED, C_PKG_REQUESTED, C_PKG_REQUESTED_SELECTED, C_PKG_SELECTED,
};

// emerge color scheme: bold green for keywords/atoms/tags, bold red/blue for flags
// Package names use plain green (not bold) to match portage's PKG_MERGE style
// (C_PKG now centralized in cli.rs to prevent duplication/stomping between agents).
pub(super) const C_ON: Style = Style::new()
    .fg_color(Some(anstyle::Color::Ansi(AnsiColor::Red)))
    .effects(Effects::BOLD);
pub(super) const C_OFF: Style = Style::new()
    .fg_color(Some(anstyle::Color::Ansi(AnsiColor::Blue)))
    .effects(Effects::BOLD);
// A flag whose state flips relative to what is installed (suffix `*`), and one
// the installed build never had in IUSE at all (suffix `%`). Portage gives
// these their own colours precisely so a changed flag is findable in a wall of
// unchanged ones.
pub(super) const C_FLIPPED: Style = Style::new()
    .fg_color(Some(anstyle::Color::Ansi(AnsiColor::Green)))
    .effects(Effects::BOLD);
pub(super) const C_NEW_FLAG: Style = Style::new()
    .fg_color(Some(anstyle::Color::Ansi(AnsiColor::Yellow)))
    .effects(Effects::BOLD);
// Portage-style colors for emerge -p output:
// - the [ and ] themselves are never colored (matches real portage); the
//   bracket's ebuild/binary/nomerge word instead shares format_plan_parts'
//   own name_color (merge/nomerge/binary), same as the package name.
// - STATUS_N/S: green for new/new-slot
// - STATUS_U: cyan for upgrade
// - STATUS_D: blue for downgrade
// - STATUS_R: yellow for reinstall
pub(super) const C_STATUS_N: Style = Style::new()
    .fg_color(Some(anstyle::Color::Ansi(AnsiColor::Green)))
    .effects(Effects::BOLD);
pub(super) const C_STATUS_S: Style = Style::new()
    .fg_color(Some(anstyle::Color::Ansi(AnsiColor::Green)))
    .effects(Effects::BOLD);
pub(super) const C_STATUS_U: Style = Style::new()
    .fg_color(Some(anstyle::Color::Ansi(AnsiColor::Cyan)))
    .effects(Effects::BOLD);
pub(super) const C_STATUS_D: Style = Style::new()
    .fg_color(Some(anstyle::Color::Ansi(AnsiColor::Blue)))
    .effects(Effects::BOLD);
pub(super) const C_STATUS_R: Style = Style::new()
    .fg_color(Some(anstyle::Color::Ansi(AnsiColor::Yellow)))
    .effects(Effects::BOLD);

use super::installed::action_tag;
use super::plan_index::PlanIndex;
use super::repo::{FilterReason, RepoData, find_cache};

/// One USE-flag group produced by [`group_use_flags`]: either the base
/// (non-`USE_EXPAND`) flags (`var == None`, rendered as `USE="…"`) or a
/// single `USE_EXPAND` variable (`var == Some("LLVM_TARGETS")`). Returned
/// structured so the caller can wrap each variable's value list under its
/// own opening quote.
struct GroupedUse {
    /// `None` = base flags (the `USE=` group)
    var: Option<String>,
    values: Vec<String>,
}

/// Collapse a flat list of USE flag tokens into portage-style groups: non-
/// `USE_EXPAND` flags collect as the base (`USE=`) group, and
/// `use_expand`-prefixed flags (`llvm_targets_AArch64`) fold into their
/// variable (`LLVM_TARGETS` → `AArch64`). Mirrors the grouping `format_flags`
/// emits for `-p`, so the conflict report reads the same way a merge row does.
/// A leading `-` (negated use-dep) is preserved on the short form.
fn group_use_flags(flags: &[String], use_expand: &[String]) -> Vec<GroupedUse> {
    use std::collections::BTreeMap;
    let mut base: Vec<String> = Vec::new();
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for tok in flags {
        let (neg, name) = tok
            .strip_prefix('-')
            .map_or((false, tok.as_str()), |rest| (true, rest));
        let expand = use_expand
            .iter()
            .find(|key| name.starts_with(&format!("{}_", key.to_lowercase())));
        match expand {
            Some(key) => {
                let short = &name[key.len() + 1..];
                groups.entry(key.clone()).or_default().push(if neg {
                    format!("-{short}")
                } else {
                    short.to_string()
                });
            }
            None => base.push(tok.clone()),
        }
    }
    let mut out = Vec::with_capacity(base.len() + groups.len());
    if !base.is_empty() {
        out.push(GroupedUse {
            var: None,
            values: base,
        });
    }
    for (key, vals) in groups {
        out.push(GroupedUse {
            var: Some(key),
            values: vals,
        });
    }
    out
}

/// Plain on/off coloring, no change marker: `C_ON name` or `C_OFF -name`
/// This is [`flag_token`]'s "unchanged" rendering (the on/off rows of its
/// table with no `*`/`%`) — shared because it is *all* a bare use-dep needs:
/// a constraint just states a required flag state, there is no "old build"
/// to diff it against and so no flip/new/dropped marker is ever applicable.
fn colorize_on_off(name: &str, enabled: bool) -> String {
    if enabled {
        format!("{C_ON}{name}{C_ON:#}")
    } else {
        format!("{C_OFF}-{name}{C_OFF:#}")
    }
}

/// Color one USE-dep token via [`colorize_on_off`], reading the leading `-` (negated
/// use-dep) as "disabled"
///
/// `pub(crate)`: also reused by `em --info`, so its USE="..." line uses the exact same
/// enabled/disabled palette as the rest of the CLI instead of a second, duplicated one.
pub(crate) fn colorize_use_flag(tok: &str) -> String {
    match tok.strip_prefix('-') {
        Some(rest) => colorize_on_off(rest, false),
        None => colorize_on_off(tok, true),
    }
}

/// Color every space-separated token in an
/// already-[`wrap_items`](crate::style::wrap_items)-wrapped chunk
///
/// Coloring must happen after wrapping, not before — embedded ANSI bytes would otherwise
/// inflate `wrap_items`'s plain `.len()`-based width math.
fn colorize_use_flags_chunk(chunk: &str) -> String {
    chunk
        .split(' ')
        .map(colorize_use_flag)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Report the installed packages whose dependencies the plan would violate
///
/// Aggregated rather than listed one row per violated atom. A requirer
/// commonly contributes many atoms differing solely in one USE dep, each
/// of which would repeat the requirer and the proposed version. Grouped
/// target → proposed version → requirer → version constraint, so each is
/// stated once and the USE deps collapse into one flat list beneath it.
/// What the conflict repair did: packages it pulled in, updates it held back, re-solves that failed
pub(super) fn report_repairs(pulled_in: &[Cpn], held_back: &[super::HeldBack], incomplete: &[Cpn]) {
    use std::collections::{BTreeMap, BTreeSet};
    let mut out = anstream::stderr();
    let names = |cpns: &[Cpn]| {
        let names: Vec<String> = cpns
            .iter()
            .map(|c| format!("{C_PKG}{c}{C_PKG:#}"))
            .collect();
        names.join(", ")
    };
    if !pulled_in.is_empty() {
        writeln!(
            out,
            "\nAlso in the plan, since it would otherwise break them: {}",
            names(pulled_in)
        )
        .ok();
    }
    if !held_back.is_empty() {
        let mut grouped: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for h in held_back {
            grouped
                .entry(h.proposed.to_string())
                .or_default()
                .insert(format!(
                    "{C_OFF}{}{C_OFF:#} required by {C_PKG}{}{C_PKG:#} (installed)",
                    h.dep, h.owner
                ));
        }
        writeln!(
            out,
            "\n{C_OFF}!!!{C_OFF:#} Updates skipped due to a dependency conflict:\n"
        )
        .ok();
        for (proposed, requirers) in &grouped {
            writeln!(out, "  {C_PKG}{proposed}{C_PKG:#} conflicts with").ok();
            for line in requirers {
                writeln!(out, "    {line}").ok();
            }
        }
    }
    if !incomplete.is_empty() {
        writeln!(
            out,
            "\n{C_OFF}!!!{C_OFF:#} Re-solving with {} as a target failed; the conflicts above remain",
            names(incomplete)
        )
        .ok();
    }
}

pub(super) fn report_conflicts(conflicts: &[super::conflicts::Conflict], use_expand: &[String]) {
    use std::collections::{BTreeMap, BTreeSet};
    // A constraint carried by a package the plan itself replaces is stale, not
    // broken — the build that carries it does not survive the run. Reported
    // separately so a lockstep `~`-pinned family does not read as breakage.
    let (stale, broken): (Vec<_>, Vec<_>) = conflicts
        .iter()
        .partition(|c| c.owner_replaced_by.is_some());

    let mut out = anstream::stderr();
    if !stale.is_empty() {
        let lines: BTreeSet<String> = stale
            .iter()
            .map(|c| {
                let to = c
                    .owner_replaced_by
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_default();
                format!(
                    "  {C_PKG}{}-{}{C_PKG:#} → {C_PKG}{to}{C_PKG:#} (pins {C_OFF}{}{C_OFF:#})",
                    c.installed_cpn, c.installed_ver, c.dep.cpn,
                )
            })
            .collect();
        writeln!(
            out,
            "\nConstraint(s) the plan resolves by updating the package that carries them:\n"
        )
        .ok();
        for line in &lines {
            writeln!(out, "{line}").ok();
        }
    }
    if broken.is_empty() {
        return;
    }

    // The version constraint (USE deps stripped) → the USE deps seen with it.
    type ByConstraint = BTreeMap<String, Vec<String>>;
    // target cpn → proposed version → requirer cpv → its constraints.
    let mut grouped: BTreeMap<String, BTreeMap<String, BTreeMap<String, ByConstraint>>> =
        BTreeMap::new();
    for c in broken {
        let mut bare = c.dep.clone();
        let use_deps = bare.use_deps.take();
        let flags = grouped
            .entry(c.dep.cpn.to_string())
            .or_default()
            .entry(c.proposed_ver.to_string())
            .or_default()
            .entry(format!("{}-{}", c.installed_cpn, c.installed_ver))
            .or_default()
            .entry(bare.to_string())
            .or_default();
        for u in use_deps.into_iter().flatten() {
            let rendered = u.to_string();
            if !flags.contains(&rendered) {
                flags.push(rendered);
            }
        }
    }

    writeln!(
        out,
        "\n{C_OFF}!!!{C_OFF:#} Dependency constraint conflict(s) detected:\n"
    )
    .ok();
    for (target, by_version) in &grouped {
        for (proposed, by_requirer) in by_version {
            writeln!(
                out,
                "  {C_PKG}{target}{C_PKG:#}: plan proposes {C_PKG}{proposed}{C_PKG:#}"
            )
            .ok();
            for (requirer, by_constraint) in by_requirer {
                writeln!(out, "    {C_PKG}{requirer}{C_PKG:#} (installed) requires").ok();
                for (constraint, flags) in by_constraint {
                    // Group USE_EXPAND flags (`llvm_targets_AArch64` →
                    // `LLVM_TARGETS="AArch64"`) so a long llvm/rust use-dep
                    // list reads like the `-p` USE column instead of a wall of
                    // `llvm_targets_*` tokens.
                    let groups = group_use_flags(flags, use_expand);
                    let atom = format!("{C_OFF}{constraint}{C_OFF:#}");

                    // One-line form of each group, joined for the inline case.
                    // Plain (uncoloured) — used to measure whether it fits;
                    // colouring first would inflate the width check with
                    // ANSI bytes.
                    let inline = groups
                        .iter()
                        .map(|g| {
                            let varname = g.var.clone().unwrap_or_else(|| "USE".to_string());
                            format!("{}=\"{}\"", varname, g.values.join(" "))
                        })
                        .collect::<Vec<_>>()
                        .join(" ");

                    // Empty use-deps, or the whole list fits on the atom's line:
                    // keep `[…]` inline — `cat/pkg-ver []` / `cat/pkg-ver […]`.
                    // Otherwise open `[` on the atom line and give each variable
                    // its own indented line, values wrapped under the quote.
                    let base = 6;
                    let col_var = base + 2;
                    let width = crate::style::term_width();
                    let fits =
                        !inline.is_empty() && base + constraint.len() + inline.len() + 3 <= width;
                    if inline.is_empty() {
                        writeln!(out, "      {atom} []").ok();
                    } else if fits {
                        let inline_colored = groups
                            .iter()
                            .map(|g| {
                                let varname = g.var.clone().unwrap_or_else(|| "USE".to_string());
                                let values = g
                                    .values
                                    .iter()
                                    .map(|v| colorize_use_flag(v))
                                    .collect::<Vec<_>>()
                                    .join(" ");
                                format!("{varname}=\"{values}\"")
                            })
                            .collect::<Vec<_>>()
                            .join(" ");
                        writeln!(out, "      {atom} [{inline_colored}]").ok();
                    } else {
                        writeln!(out, "      {atom} [").ok();
                        for g in &groups {
                            let varname = g.var.clone().unwrap_or_else(|| "USE".to_string());
                            let prefix = format!("{varname}=\"");
                            let value_col = col_var + prefix.len();
                            let chunks = crate::style::wrap_items(&g.values, value_col, width);
                            let n = chunks.len();
                            for (i, chunk) in chunks.iter().enumerate() {
                                let colored_chunk = colorize_use_flags_chunk(chunk);
                                if i == 0 {
                                    write!(out, "{:>col_var$}{prefix}{colored_chunk}", "").ok();
                                } else {
                                    write!(out, "\n{:>value_col$}{colored_chunk}", "").ok();
                                }
                                if i + 1 == n {
                                    write!(out, "\"").ok();
                                }
                            }
                            writeln!(out).ok();
                        }
                        writeln!(out, "      ]").ok();
                    }
                }
            }
            writeln!(out).ok();
        }
    }
}

/// Report `::repo` constraint violations detected post-solve
///
/// The solver does not model these, so they are surfaced here like slot conflicts rather
/// than failing resolution. Blockers have their own, richer [`report_blockers`] (classified
/// auto-remove/conflict verdicts, not just an advisory string).
pub(super) fn report_repo_constraint_violations(violations: &[portage_atom_pubgrub::Error]) {
    use portage_atom_pubgrub::Error;
    let mut out = anstream::stderr();

    let repos: Vec<&Error> = violations
        .iter()
        .filter(|e| matches!(e, Error::RepoConstraintConflict(..)))
        .collect();
    if !repos.is_empty() {
        writeln!(
            out,
            "\n{C_OFF}!!!{C_OFF:#} Repository constraint conflict(s) detected:\n"
        )
        .ok();
        for e in repos {
            if let Error::RepoConstraintConflict(pkg, msg) = e {
                writeln!(out, "  {C_PKG}{pkg}{C_PKG:#}: {msg}").ok();
            }
        }
    }
}

/// Report installed packages the plan leaves in place although config masks
/// them. Advisory only: a root target or a deep update would have replaced
/// them with a visible version.
pub(super) fn report_masked_installed(masked: &[(Cpv, String)]) {
    let mut out = anstream::stderr();
    writeln!(
        out,
        "\n{C_OFF}***{C_OFF:#} Installed packages kept although masked:\n"
    )
    .ok();
    for (cpv, why) in masked {
        writeln!(out, "  {C_PKG}{cpv}{C_PKG:#} (masked by: {why})").ok();
    }
}

/// Report root targets (`@system`/`@world` members, explicit atoms) the
/// solver landed below their newest visible version. Advisory only — the
/// plan is never mutated because of this; it just names a divergence that
/// used to be silent. See
/// [`PortageDependencyProvider::check_held_back_targets`](portage_atom_pubgrub::PortageDependencyProvider::check_held_back_targets).
pub(super) fn report_held_back_targets(held_back: &[portage_atom_pubgrub::HeldBackTarget]) {
    let mut out = anstream::stderr();
    writeln!(
        out,
        "\n{C_OFF}***{C_OFF:#} Held back below the newest available version:\n"
    )
    .ok();
    for h in held_back {
        write!(
            out,
            "  {C_PKG}{}-{}{C_PKG:#} (newest: {})",
            h.package, h.selected, h.newest
        )
        .ok();
        match &h.blocked_by {
            Some((dep_pkg, dep_ver)) => {
                writeln!(out, " — blocked by {C_PKG}{dep_pkg}-{dep_ver}{C_PKG:#}").ok();
            }
            None => {
                writeln!(out).ok();
            }
        }
    }
}

/// Real emerge's `[blocks B     ]` row (`_emerge/resolver/output.py`'s
/// `_blockers`): same 14-char bracket width as `[ebuild  N     ]`, `B`
/// (`PKG_BLOCKER`, red) for a hit nothing auto-resolves. `atom` is the
/// blocker atom with its `!`/`!!` stripped; real portage shows it in both
/// the identity column and the quote, which is what a reader actually
/// searches for.
fn blocker_bracket_line(atom: &str, owner_cpv: &str, strong: bool) -> String {
    let blocking = if strong { "hard" } else { "soft" };
    format!(
        "[blocks {C_ERROR}B{C_ERROR:#}      ] {C_ERROR}{atom}{C_ERROR:#} \
         (\"{atom}\" is {blocking} blocking {owner_cpv})"
    )
}

/// Real emerge's row for an auto-resolved (satisfied) blocker victim
///
/// `resolver/output.py`'s non-merge branch: `[{operation.ljust(13)}]`,
/// literally `"uninstall".ljust(13)` — `[uninstall    ]`, not the
/// `[ebuild N]` bracket a real merge gets. `PKG_UNINSTALL` is red, same as
/// `PKG_BLOCKER`.
///
/// Real emerge inserts this as a genuine node in the merge list itself, in
/// dependency order. The *execution* side landed 2026-08-30
/// (`merge::splice_points`/`merge::extend_blockers_with_unmerges` — the
/// unmerge now runs at its owner's real position, not batched
/// before/after the whole plan); this `-p` *preview* row still prints in
/// the advisories block, not inline — display-only, not attempted here.
fn uninstall_row(cpv: &Cpv) -> String {
    format!("[{C_ERROR}uninstall{C_ERROR:#}    ] {C_ERROR}{cpv}{C_ERROR:#}")
}

/// Report classified blocker (`!`/`!!`) hits after solve.
///
/// `PreExisting` is not printed (emerge: "the damage is already done").
/// Hard-conflict wording matches emerge's "cannot be installed at the same time".
pub(super) fn report_blockers(classified: &[portage_resolve::conflicts::ClassifiedBlocker]) {
    use portage_resolve::conflicts::BlockerVerdict;

    if classified.is_empty() {
        return;
    }
    let mut out = anstream::stderr();
    let mut would_unmerge: Vec<Cpv> = Vec::new();
    writeln!(out).ok();

    for c in classified {
        let owner = format!("{}-{}", c.hit.owner, c.hit.owner_version);
        let strong = c.hit.atom.blocker == Some(portage_atom::Blocker::Strong);
        let atom_text = c.hit.atom.to_string();
        let atom_text = atom_text.trim_start_matches('!');

        // WouldUnmerge keeps its own advisory header + wording — it isn't
        // the "cannot be installed" case real emerge's `[blocks B]` row
        // means, it's the resolved (auto-removable) case.
        let has_would_unmerge = c
            .verdicts
            .iter()
            .any(|v| matches!(v, BlockerVerdict::WouldUnmerge { .. }));
        if has_would_unmerge {
            let strength = if strong { "strong(!!)" } else { "weak(!)" };
            writeln!(
                out,
                "  {C_PKG}{owner}{C_PKG:#} blocks {C_OFF}{atom_text}{C_OFF:#} ({strength})"
            )
            .ok();
        }
        for verdict in &c.verdicts {
            match verdict {
                BlockerVerdict::WouldUnmerge { cpv, order } => {
                    let when = match order {
                        portage_resolve::conflicts::UnmergeOrder::AfterBlocker => {
                            "after the blocking merge"
                        }
                        portage_resolve::conflicts::UnmergeOrder::BeforeBlocker => {
                            "before the blocking merge"
                        }
                    };
                    writeln!(
                        out,
                        "      resolved: {cpv} is not required by anything retained;\n\
                         \x20     emerge would unmerge it ({when})"
                    )
                    .ok();
                    would_unmerge.push(cpv.clone());
                }
                BlockerVerdict::StillNeeded { cpv, obstacles } => {
                    writeln!(out, "{}", blocker_bracket_line(atom_text, &owner, strong)).ok();
                    for o in obstacles {
                        writeln!(
                            out,
                            "      {cpv} is still required by {} ({})",
                            o.needed_by, o.dep
                        )
                        .ok();
                    }
                }
                BlockerVerdict::PlannedCoexistence { cpv } => {
                    writeln!(out, "{}", blocker_bracket_line(atom_text, &owner, strong)).ok();
                    writeln!(
                        out,
                        "      {cpv} is itself part of this plan — cannot coexist"
                    )
                    .ok();
                }
                BlockerVerdict::PreExisting { .. } => {}
            }
        }
    }
    if !would_unmerge.is_empty() {
        would_unmerge.sort_by_key(ToString::to_string);
        would_unmerge.dedup();
        writeln!(out).ok();
        for cpv in &would_unmerge {
            writeln!(out, "{}", uninstall_row(cpv)).ok();
        }
    }

    if portage_resolve::conflicts::is_hard_conflict(classified) {
        writeln!(
            out,
            "\n * Error: The above package list contains packages which cannot be\n\
             * installed at the same time on the same system."
        )
        .ok();
    }
}

/// A root target no acceptable ebuild satisfies
pub(super) struct UnsatisfiableTarget {
    /// The atom as written
    pub atom: String,
    /// Where the atom came from, for the `(dependency required by …)` trailer
    pub origin: super::TargetOrigin,
    /// Whether the tree has matching-but-filtered versions, or none at all
    pub problem: super::targets::TargetProblem,
    /// The matching versions and why each was filtered out
    ///
    /// Empty for [`TargetProblem::NoEbuilds`](super::targets::TargetProblem::NoEbuilds).
    pub reasons: Vec<super::repo::AutounmaskCandidate>,
    /// For [`TargetProblem::MissingIuse`](super::targets::TargetProblem::MissingIuse), each
    /// accepted version and the required flags its IUSE lacks
    pub missing_iuse: super::MissingIuse,
    /// Where each `package.mask`-masked candidate is masked
    pub mask_reasons: Vec<(Cpv, super::repo::MaskReason)>,
}

/// Portage's `(masked by: …)` parenthetical for one filtered version
pub(crate) fn masked_by(reasons: &[FilterReason]) -> String {
    let parts: Vec<String> = reasons
        .iter()
        .map(|r| match r {
            // `keyword_needed` reports `**` when the arch has no keyword at all.
            FilterReason::Keyword(kw) if kw == "**" => "missing keyword".to_string(),
            FilterReason::Keyword(kw) => format!("{kw} keyword"),
            FilterReason::Masked => "package.mask".to_string(),
            FilterReason::License(l) => format!("{} license(s)", l.join(" ")),
            FilterReason::Properties(p) => format!("{} propert(y/ies)", p.join(" ")),
            FilterReason::Restrict(r) => format!("{} restriction(s)", r.join(" ")),
        })
        .collect();
    parts.join(", ")
}

/// A line as styled runs: atoms and versions green, the `::repo` suffix in the
/// same bold blue dependency atoms get elsewhere, prose unstyled.
type Segments = Vec<(Style, String)>;

fn seg(style: Style, text: impl Into<String>) -> (Style, String) {
    (style, text.into())
}

/// Flatten styled segments for a context that cannot carry escapes
fn plain(line: &Segments) -> String {
    line.iter().map(|(_, t)| t.as_str()).collect()
}

/// One unsatisfiable target as `atom: problem`, followed by an indented line per
/// rejected candidate naming the version and why it was rejected.
///
/// Shared by the fatal path and the world-family warning so an atom nothing can
/// satisfy reads the same either way. Emerge describes the two problems in
/// unrelated shapes — a two-line `!!! All ebuilds that could satisfy …` block
/// against a bare `there are no ebuilds to satisfy …` — behind a batched list
/// that says only that each atom is one or the other.
fn target_lines(target: &UnsatisfiableTarget, data: &RepoData, multi_repo: bool) -> Vec<Segments> {
    use super::targets::TargetProblem;
    let plain_style = Style::new();
    let mut head = vec![seg(C_PKG, &target.atom)];
    match target.problem {
        TargetProblem::NoEbuilds => {
            head.push(seg(plain_style, ": no ebuilds in "));
            head.push(seg(C_OFF, format!("::{}", data.repo_name)));
            if multi_repo {
                head.push(seg(plain_style, " or overlays"));
            }
        }
        TargetProblem::AllFiltered => head.push(seg(plain_style, ": all ebuilds masked")),
        TargetProblem::MissingIuse => {
            head.push(seg(
                plain_style,
                ": no ebuilds have the USE flags it requires",
            ));
        }
    }
    let mut lines = vec![head];
    lines.extend(target.missing_iuse.iter().map(|(cpv, flags)| {
        vec![
            seg(plain_style, "  "),
            seg(C_PKG, format!("{}-{}", cpv.cpn, cpv.version)),
            seg(C_OFF, format!("::{}", super::repo::repo_name_of(data, cpv))),
            seg(plain_style, format!(" (Missing IUSE: {})", flags.join(" "))),
        ]
    }));
    for c in &target.reasons {
        lines.push(vec![
            seg(plain_style, "  "),
            seg(C_PKG, format!("{}-{}", c.cpv.cpn, c.cpv.version)),
            seg(
                C_OFF,
                format!("::{}", super::repo::repo_name_of(data, &c.cpv)),
            ),
            seg(plain_style, format!(" ({})", masked_by(&c.reasons))),
        ]);
        // As emerge does: the file, then the comment block of the entry that masks it.
        let Some((_, reason)) = target.mask_reasons.iter().find(|(cpv, _)| *cpv == c.cpv) else {
            continue;
        };
        lines.push(vec![seg(plain_style, format!("    {}:", reason.file))]);
        lines.extend(
            reason
                .comment
                .iter()
                .map(|l| vec![seg(plain_style, format!("    {l}"))]),
        );
    }
    lines
}

/// The fatal message for a root target that cannot be satisfied — an explicit
/// atom, or a member of a user-defined set (portage's `_resolve` only spares
/// the `@selected`/`@system`/`@world` family).
pub(super) fn unsatisfiable_target_message(
    target: &UnsatisfiableTarget,
    data: &RepoData,
    multi_repo: bool,
) -> String {
    let mut msg = target_lines(target, data, multi_repo)
        .iter()
        .map(plain)
        .collect::<Vec<_>>()
        .join("\n");
    if let Some(trailer) = target.origin.trailer() {
        msg.push('\n');
        msg.push_str(&trailer);
    }
    msg
}

/// Report the world-family root targets dropped from the solve because nothing acceptable
/// satisfies them
///
/// Advisory only — the plan still stands and the run still exits 0, matching emerge.
///
/// Grouped by the set each atom came from, so the provenance is stated once
/// instead of trailing every entry.
pub(super) fn report_unsatisfiable_targets(
    targets: &[UnsatisfiableTarget],
    data: &RepoData,
    multi_repo: bool,
) {
    let mut out = anstream::stderr();
    let mut by_origin: Vec<(&super::targets::TargetOrigin, Vec<&UnsatisfiableTarget>)> = Vec::new();
    for t in targets {
        match by_origin.iter_mut().find(|(o, _)| **o == t.origin) {
            Some((_, group)) => group.push(t),
            None => by_origin.push((&t.origin, vec![t])),
        }
    }
    for (origin, group) in by_origin {
        writeln!(
            out,
            "\n{C_OFF}!!!{C_OFF:#} {}: {} skipped, nothing acceptable satisfies {}:\n",
            origin.label(),
            if group.len() == 1 {
                "1 package".to_string()
            } else {
                format!("{} packages", group.len())
            },
            if group.len() == 1 { "it" } else { "them" },
        )
        .ok();
        for t in group {
            for line in target_lines(t, data, multi_repo) {
                write!(out, "  ").ok();
                for (style, text) in &line {
                    write!(out, "{style}{text}{style:#}").ok();
                }
                writeln!(out).ok();
            }
        }
    }
}

/// Report `REQUIRED_USE` constraints left unsatisfied by the planned USE
/// Mirrors emerge's "following REQUIRED_USE flag constraints are unsatisfied".
pub(super) fn report_required_use(violations: &[super::required_use::RequiredUseViolation]) {
    let mut out = anstream::stderr();
    writeln!(
        out,
        "\n{C_OFF}!!!{C_OFF:#} The following REQUIRED_USE flag constraints are unsatisfied:\n"
    )
    .ok();
    for v in violations {
        writeln!(out, "  {C_PKG}{}-{}{C_PKG:#}", v.cpv.cpn, v.cpv.version).ok();
        for clause in &v.unsatisfied {
            writeln!(out, "    {C_OFF}{clause}{C_OFF:#}").ok();
        }
    }
}

/// Report the USE flags `--autosolve-use` flipped to satisfy `REQUIRED_USE`
///
/// Flips are grouped onto each in-plan `cpv` (the version the synthetic
/// `package.use` entry keys on), and each block shows the package's
/// `REQUIRED_USE` so the user can see *why* the flag had to move, plus the
/// value their configuration had asked for.
pub(super) fn report_autosolved_use<'a>(
    flips: &[&CededFlag],
    solution: impl IntoIterator<Item = (&'a PortagePackage, &'a Version)>,
    data: &RepoData,
) {
    use std::collections::BTreeMap;

    let mut by_cpn: HashMap<Cpn, Vec<&CededFlag>> = HashMap::new();
    for c in flips {
        by_cpn.entry(c.cpn).or_default().push(c);
    }

    // A flip on a CPN applies to every in-plan version of it (the synthetic
    // package.use above keys per cpv); list each cpv so the report is actionable.
    // BTreeMap keeps the output stable across runs.
    type Block<'a> = (
        Option<&'a portage_metadata::RequiredUseExpr>,
        Vec<&'a CededFlag>,
    );
    let mut blocks: BTreeMap<String, Block> = BTreeMap::new();
    for (pkg, ver) in solution {
        if pkg.is_virtual() {
            continue;
        }
        let Some(pkg_flips) = by_cpn.get(pkg.cpn()) else {
            continue;
        };
        let cpv = format!("{}/{}-{}", pkg.cpn().category, pkg.cpn().package, ver);
        let ru = find_cache(data, pkg, ver).and_then(|c| c.metadata.required_use.as_ref());
        blocks.insert(cpv, (ru, pkg_flips.clone()));
    }
    if blocks.is_empty() {
        return;
    }

    let mut out = anstream::stderr();
    writeln!(
        out,
        "\n{C_PKG}***{C_PKG:#} --autosolve-use adjusted USE flags to satisfy REQUIRED_USE:\n"
    )
    .ok();
    for (cpv, (ru, pkg_flips)) in &blocks {
        writeln!(out, "  {C_PKG}{cpv}{C_PKG:#}").ok();
        for c in pkg_flips {
            let (sign, style) = if c.value { ("+", C_ON) } else { ("-", C_OFF) };
            let configured = if c.value { "off" } else { "on" };
            writeln!(
                out,
                "    {style}{sign}{}{style:#}  {C_OFF}(configured {configured}){C_OFF:#}",
                c.flag.as_str()
            )
            .ok();
        }
        // Show only the REQUIRED_USE clauses that mention a flipped flag — the
        // full constraint can be enormous (e.g. qtbase) and bury the relevant
        // part; deduplicate so two flips sharing a clause print it once.
        if let Some(ru) = ru {
            let mut shown = std::collections::BTreeSet::new();
            for clause in ru.clauses() {
                if pkg_flips.iter().any(|c| clause.mentions(c.flag.as_str()))
                    && shown.insert(clause.to_string())
                {
                    writeln!(out, "    {C_OFF}because:{C_OFF:#} {clause}").ok();
                }
            }
        }
    }
}

/// A ceded USE decision applied to more than one in-plan slot of the same
/// package: `(cpn, slots in the plan, decided flags)`.
pub(super) type SharedSlotDecision = (Cpn, Vec<String>, Vec<String>);

/// Find ceded USE decisions shared across multiple in-plan slots
///
/// `UseDecision` nodes are keyed per `(cpn, flag)` — slot-agnostic, because
/// cross-package USE-dep references (`Q[flag]`) and the C7 co-solve address
/// packages without a slot. When two slots of the same package are both in the
/// plan, one solver decision binds both, but Portage configures USE per
/// version — each slot may legitimately want a different value. That case is
/// surfaced as a Tier-2 advisory rather than solved per-slot (C5).
pub(super) fn shared_slot_decisions<'a>(
    ceded: &[CededFlag],
    solution: impl IntoIterator<Item = (&'a PortagePackage, &'a Version)>,
) -> Vec<SharedSlotDecision> {
    use std::collections::{BTreeMap, BTreeSet};

    let mut flags_by_cpn: BTreeMap<Cpn, BTreeSet<String>> = BTreeMap::new();
    for c in ceded {
        flags_by_cpn
            .entry(c.cpn)
            .or_default()
            .insert(c.flag.as_str().to_string());
    }
    let mut slots_by_cpn: BTreeMap<Cpn, BTreeSet<String>> = BTreeMap::new();
    for (pkg, _) in solution {
        if pkg.is_virtual() || !flags_by_cpn.contains_key(pkg.cpn()) {
            continue;
        }
        let slot = pkg.slot().map_or_else(String::new, |s| s.as_str().into());
        slots_by_cpn.entry(*pkg.cpn()).or_default().insert(slot);
    }
    slots_by_cpn
        .into_iter()
        .filter(|(_, slots)| slots.len() >= 2)
        .map(|(cpn, slots)| {
            let flags = flags_by_cpn.remove(&cpn).unwrap_or_default();
            (
                cpn,
                slots.into_iter().collect(),
                flags.into_iter().collect(),
            )
        })
        .collect()
}

/// Advisory for [`shared_slot_decisions`]: the auto-solved values were applied
/// to every listed slot; per-slot differences need explicit `package.use`.
pub(super) fn report_shared_slot_use_decisions(shared: &[SharedSlotDecision]) {
    let mut out = anstream::stderr();
    writeln!(
        out,
        "\n{C_PKG}***{C_PKG:#} --autosolve-use note: USE decisions are shared across slots:\n"
    )
    .ok();
    for (cpn, slots, flags) in shared {
        let slots = slots
            .iter()
            .map(|s| format!(":{s}"))
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(
            out,
            "  {C_PKG}{cpn}{C_PKG:#}  slots {slots}  (flags: {})",
            flags.join(", ")
        )
        .ok();
        writeln!(
            out,
            "    {C_OFF}the same value was applied to every slot; use per-slot package.use entries if a slot needs a different value{C_OFF:#}"
        )
        .ok();
    }
}

pub(super) fn report_dropped_deps(dropped: &[DroppedDep], data: &RepoData, arch: &str) {
    // These are || alternatives bypassed by resolution — not failures.
    // Deduplicate by package and merge their alternatives across all occurrences.
    use std::collections::BTreeMap;
    let mut by_pkg: BTreeMap<String, std::collections::BTreeSet<String>> = BTreeMap::new();
    let mut in_tree: std::collections::HashMap<String, bool> = Default::default();

    for d in dropped {
        if d.package.is_virtual() {
            continue;
        }
        let pkg_str = d.package.cpn_str();
        let alts = by_pkg.entry(pkg_str.clone()).or_default();
        for a in &d.alternatives {
            if !a.is_virtual() {
                alts.insert(a.cpn_str());
            }
        }
        in_tree
            .entry(pkg_str)
            .or_insert_with(|| data.versions.contains_key(d.package.cpn()));
    }

    for (pkg_str, alts) in &by_pkg {
        let reason = if *in_tree.get(pkg_str.as_str()).unwrap_or(&false) {
            format!("no {arch} keywords")
        } else {
            "not in tree".to_string()
        };
        let alt_str = if alts.is_empty() {
            String::new()
        } else {
            format!(
                ", alternatives: {}",
                alts.iter().cloned().collect::<Vec<_>>().join(" | ")
            )
        };
        tracing::info!("dropped {pkg_str} ({reason}){alt_str}");
    }
}

/// The installed build a candidate's USE flags are diffed against
///
/// Portage's three-tier fallback (`_emerge/resolver/output.py:683-694`): the
/// exact CPV if it is installed (catches a SLOT change of the same version),
/// else the same slot, else the **highest** instance in any other slot. That
/// last tier is what lets a new-slot install still report what changed —
/// without it an `NS` row has nothing to compare to and dumps every flag.
fn previous_entry<'a>(
    pkg: &PortagePackage,
    ver: &Version,
    installed: &'a [super::installed::VdbEntry],
) -> Option<&'a super::installed::VdbEntry> {
    let same_cpn = || installed.iter().filter(|e| e.cpn == *pkg.cpn());
    same_cpn()
        .find(|e| e.version == *ver)
        .or_else(|| same_cpn().find(|e| e.slot == pkg.slot()))
        .or_else(|| same_cpn().max_by(|a, b| a.version.cmp(&b.version)))
}

/// The comma-joined installed version(s) of `cpn` (across every slot) for the
/// `[oldversion]` column of an `NS` (new-slot) row, ascending — `None` when no
/// version is installed. Mirrors portage's `_get_installed_best` (`myoldbest =
/// installed_versions` for NS); the caller wraps it in `[…]` and paints it.
fn installed_versions_col(
    cpn: &Cpn,
    installed: &HashMap<Cpn, HashMap<Interned<DefaultInterner>, Version>>,
) -> Option<String> {
    let by_slot = installed.get(cpn)?;
    let mut vers: Vec<&Version> = by_slot.values().collect();
    vers.sort();
    if vers.is_empty() {
        return None;
    }
    Some(
        vers.iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join(", "),
    )
}

/// Per-flag comparison inputs for [`flag_token`]: the slice of "old build"
/// state (current/old IUSE membership, old USE membership, newness) plus
/// whether the flag is force/masked, which together decide the token's marker
/// and whether portage wraps it in parens.
#[derive(Clone, Copy)]
struct FlagState {
    in_cur_iuse: bool,
    in_old_iuse: bool,
    in_old_use: bool,
    is_new: bool,
    forced: bool,
}

/// How one flag renders, relative to the installed build it is compared against
///
/// Ports portage's `_create_use_string`, which decides both *which* flags
/// appear and how each is marked:
///
/// | Flag (on) | Rendered |
/// |---|---|
/// | unchanged | `flag` (red) — only when `all_flags` or required |
/// | absent from the old IUSE | `flag%*` (yellow) |
/// | previously off | `flag*` (green) |
///
/// | Flag (off) | Rendered |
/// |---|---|
/// | unchanged | `-flag` (blue) — only when `all_flags` or required |
/// | absent from the old IUSE | `-flag%` (yellow) |
/// | previously on | `-flag*` (green) |
/// | dropped from IUSE entirely | `(-flag%)`/`(-flag%*)` (yellow), only when `all_flags` or required |
///
/// Anything not listed is omitted, which is why a plain `em -p` on an
/// installed package shows only what actually changes. When nothing
/// comparable is installed every flag is shown, unmarked.
fn flag_token(
    name: &str,
    enabled: bool,
    st: &FlagState,
    show_unchanged: bool,
) -> Option<(String, bool)> {
    let &FlagState {
        in_cur_iuse,
        in_old_iuse,
        in_old_use,
        is_new,
        forced,
    } = st;
    // Dropped from IUSE: reported as disabled, parenthesised, never as a plain
    // absence — the flag is gone, not turned off. Portage `continue`s these
    // before the forced-paren check, so the forced parens never stack here.
    if !in_cur_iuse {
        if !show_unchanged {
            return None;
        }
        let star = if in_old_use { "*" } else { "" };
        return Some((format!("({C_NEW_FLAG}-{name}%{star}{C_NEW_FLAG:#})"), false));
    }
    let token = if enabled {
        if is_new || (in_old_use && show_unchanged) {
            colorize_on_off(name, true)
        } else if !in_old_iuse {
            format!("{C_NEW_FLAG}{name}%*{C_NEW_FLAG:#}")
        } else if !in_old_use {
            format!("{C_FLIPPED}{name}*{C_FLIPPED:#}")
        } else {
            return None;
        }
    } else if is_new || (in_old_iuse && !in_old_use && show_unchanged) {
        colorize_on_off(name, false)
    } else if !in_old_iuse {
        // Portage suppresses the `%` here (but not on the enabled `%*` case
        // above) when the flag is also forced (`_create_use_string:296`:
        // `if flag not in iuse_forced: flag_str += "%"`) — asymmetric with
        // the enabled branch, which appends `%*` unconditionally.
        let pct = if forced { "" } else { "%" };
        format!("{C_NEW_FLAG}-{name}{pct}{C_NEW_FLAG:#}")
    } else if in_old_use {
        format!("{C_FLIPPED}-{name}*{C_FLIPPED:#}")
    } else {
        return None;
    };
    // Portage wraps `use.force`/`use.mask` flags in parens
    // (`_create_use_string:325`, `iuse_forced = use.force ∪ use.mask`).
    let token = if forced { format!("({token})") } else { token };
    Some((token, enabled))
}

/// Comparison/policy inputs to [`format_flags`] that vary per invocation but
/// not per flag: the solver-required flag pin, the installed build to diff
/// against, the force/mask set (for parenthesisation), and the `-v` "show all"
/// gate. Bundled to keep [`format_flags`] under clippy's argument limit.
struct FlagCmp<'a> {
    req: Option<&'a UseFlagRequirement>,
    previous: Option<&'a super::installed::VdbEntry>,
    forced: &'a HashSet<Interned<DefaultInterner>>,
    all_flags: bool,
}

/// A flag's rendered `token` alongside the plain (uncoloured, unprefixed)
/// name it sorts by — [`natural_cmp`] needs the plain name since tokens
/// carry colour escapes and `-`/`%`/`*`/paren decoration that would throw
/// off a naive string sort.
type SortedToken = (String, String);

/// One group's flags, bucketed the way portage's `_create_use_string`
/// (`_emerge/resolver/output_helpers.py:262`) does: `ret = enabled +
/// disabled + removed`. `removed` (flags dropped from IUSE entirely) is
/// kept separate from `disabled` (flags still in IUSE, just off) because
/// portage always appends it last, regardless of where it'd fall
/// alphabetically among the others.
#[derive(Default)]
struct FlagBucket {
    enabled: Vec<SortedToken>,
    disabled: Vec<SortedToken>,
    removed: Vec<SortedToken>,
}

/// Natural/alnum-aware comparison, matching portage's `_alnum_sort_key`
/// (`_emerge/resolver/output_helpers.py:246`): splits each string into
/// alternating digit/non-digit runs and compares digit runs numerically,
/// so `python3_9` sorts before `python3_10` instead of after it.
fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    fn chunks(s: &str) -> Vec<Result<u64, &str>> {
        let bytes = s.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            let start = i;
            if bytes[i].is_ascii_digit() {
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                out.push(Ok(s[start..i].parse().unwrap_or(u64::MAX)));
            } else {
                while i < bytes.len() && !bytes[i].is_ascii_digit() {
                    i += 1;
                }
                out.push(Err(&s[start..i]));
            }
        }
        out
    }
    use std::cmp::Ordering;
    let (ca, cb) = (chunks(a), chunks(b));
    for pair in ca.iter().zip(cb.iter()) {
        let ord = match pair {
            (Ok(x), Ok(y)) => x.cmp(y),
            (Err(x), Err(y)) => x.cmp(y),
            // Mixed digit/text at the same position shouldn't happen for
            // real flag names, but never panic on it: fall back to text.
            (Ok(x), Err(y)) => x.to_string().as_str().cmp(y),
            (Err(x), Ok(y)) => (*x).cmp(y.to_string().as_str()),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    ca.len().cmp(&cb.len())
}

/// Format USE flags for display, diffed against `previous` — the installed
/// build portage would compare to (see [`previous_entry`]). `all_flags` (`-v`)
/// additionally shows flags that did not change.
fn format_flags(
    cache: &CacheEntry,
    effective_use: &UseConfig,
    use_expand: &[String],
    use_expand_hidden: &[String],
    cmp: &FlagCmp<'_>,
) -> String {
    let &FlagCmp {
        req,
        previous,
        forced,
        all_flags,
    } = cmp;

    let mut base_flags = FlagBucket::default();
    let mut expand_groups: std::collections::BTreeMap<&str, FlagBucket> =
        std::collections::BTreeMap::new();

    let cur_iuse: HashSet<Interned<DefaultInterner>> = cache
        .metadata
        .iuse
        .iter()
        .map(|f| Interned::intern(f.name()))
        .collect();
    let old_iuse: HashSet<Interned<DefaultInterner>> = previous
        .map(|p| p.iuse.iter().copied().collect())
        .unwrap_or_default();
    // Portage restricts old_use to old_iuse (output.py:212): a recorded USE
    // flag the old build didn't declare can't have been a real choice.
    let old_use: HashSet<Interned<DefaultInterner>> = previous
        .map(|p| {
            p.active_use
                .iter()
                .copied()
                .filter(|f| old_iuse.contains(f))
                .collect()
        })
        .unwrap_or_default();
    let is_new = previous.is_none();

    // Iteration order doesn't matter here: each bucket is natural-sorted
    // (by plain flag name, via `natural_cmp`) right before it's joined.
    for interned in cur_iuse.union(&old_iuse).copied() {
        let name = interned.as_str();
        let in_cur_iuse = cur_iuse.contains(&interned);
        // `effective_use` already folded this package's IUSE defaults in (via
        // `resolve_effective_use`), so every mentioned-or-defaulted flag is
        // resolved; nothing left unset needs a fallback here.
        let mut enabled =
            in_cur_iuse && matches!(effective_use.get(interned), UseFlagState::Enabled);

        // A flag the solver requires is one the user needs to see whether or
        // not it changed — portage's `reinst_flags`. Apply the required state
        // too: it is enforced at build time, so this is the post-install state.
        let required = req.is_some_and(|r| {
            r.required_enabled.contains(&interned) || r.required_disabled.contains(&interned)
        });
        if let Some(r) = req {
            if r.required_enabled.contains(&interned) {
                enabled = true;
            } else if r.required_disabled.contains(&interned) {
                enabled = false;
            }
        }

        let Some((token, is_enabled)) = flag_token(
            name,
            enabled,
            &FlagState {
                in_cur_iuse,
                in_old_iuse: old_iuse.contains(&interned),
                in_old_use: old_use.contains(&interned),
                is_new,
                forced: forced.contains(&interned),
            },
            all_flags || required,
        ) else {
            continue;
        };

        let expand_match = use_expand.iter().find(|key| {
            let prefix = format!("{}_", key.to_lowercase());
            name.starts_with(prefix.as_str())
        });

        // Dropped-from-IUSE flags (portage's `removed_iuse`) always sort
        // last within their group, regardless of name — see `FlagBucket`.
        let removed = !in_cur_iuse;

        if let Some(key) = expand_match {
            let prefix = format!("{}_", key.to_lowercase());
            let short = &name[prefix.len()..];
            // Re-render inside the group with the prefix stripped.
            let token = token.replacen(name, short, 1);
            let bucket = expand_groups.entry(key.as_str()).or_default();
            let entry = (short.to_string(), token);
            if removed {
                bucket.removed.push(entry);
            } else if is_enabled {
                bucket.enabled.push(entry);
            } else {
                // `token` is already parenthesised by `flag_token` when (and
                // only when) `forced` (use.force/use.mask) — same rule as
                // base USE flags. Don't blanket-wrap every disabled
                // USE_EXPAND value here: most are ordinary, selectable
                // flags that merely default off (e.g. most VIDEO_CARDS on a
                // given arch), and wrapping them all makes every one look
                // masked, hiding which ones actually are.
                bucket.disabled.push(entry);
            }
        } else {
            let entry = (name.to_string(), token);
            if removed {
                base_flags.removed.push(entry);
            } else if is_enabled {
                base_flags.enabled.push(entry);
            } else {
                base_flags.disabled.push(entry);
            }
        }
    }

    fn join_bucket(bucket: FlagBucket) -> String {
        fn sorted(mut v: Vec<SortedToken>) -> impl Iterator<Item = String> {
            v.sort_by(|(a, _), (b, _)| natural_cmp(a, b));
            v.into_iter().map(|(_, token)| token)
        }
        sorted(bucket.enabled)
            .chain(sorted(bucket.disabled))
            .chain(sorted(bucket.removed))
            .collect::<Vec<_>>()
            .join(" ")
    }

    let mut parts = Vec::new();
    let base_str = join_bucket(base_flags);
    if !base_str.is_empty() {
        parts.push(format!("USE=\"{base_str}\""));
    }
    for (key, bucket) in expand_groups {
        if use_expand_hidden.iter().any(|h| h == key) {
            continue;
        }
        parts.push(format!("{}=\"{}\"", key, join_bucket(bucket)));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("  {}", parts.join(" "))
    }
}

/// Build the `:slot/subslot::repo` suffix shown in verbose mode
///
/// Mirrors portage: show `:slot/subslot` when the subslot differs from the
/// slot, else `:slot` when the slot isn't the default `0`, else nothing —
/// always followed by `::repo`.
fn slot_repo_suffix(cache: &CacheEntry, repo_name: Interned<DefaultInterner>) -> String {
    let slot = cache.metadata.slot.slot.as_str();
    let subslot = cache.metadata.slot.subslot.map(|s| s.as_str().to_string());
    let mut s = String::new();
    match subslot {
        Some(sub) if sub != slot => s.push_str(&format!(":{slot}/{sub}")),
        _ if slot != "0" => s.push_str(&format!(":{slot}")),
        _ => {}
    }
    s.push_str(&format!("::{repo_name}"));
    s
}

/// Render the emerge-style `Total:` breakdown, e.g
/// `Total: 26 packages (20 new, 1 upgrade, 5 reinstalls)`.
///
/// Printed by the caller (`depgraph()`) *after* the advisory block (USE
/// changes, unsatisfiable targets, conflicts, ...), not from here — it needs
/// to sit next to `--eta`'s "Expected time of completion" line, which is
/// itself only printed once the whole plan (including those advisories) is
/// known. See `depgraph()`'s own call site for why.
pub(super) fn total_line(
    order: &[(PortagePackage, Version)],
    installed: &HashMap<Cpn, HashMap<Interned<DefaultInterner>, Version>>,
    sizes: &HashMap<Cpv, u64>,
) -> String {
    let (mut new, mut new_slot, mut up, mut down, mut re) = (0, 0, 0, 0, 0);
    for (pkg, ver) in order {
        match action_tag(pkg, ver, installed).0 {
            "N" => new += 1,
            "NS" => new_slot += 1,
            "U" => up += 1,
            "D" => down += 1,
            "R" => re += 1,
            _ => {}
        }
    }
    let plural =
        |n: usize, s: &str| format!("{C_BOLD}{n}{C_BOLD:#} {s}{}", if n == 1 { "" } else { "s" });
    // Order mirrors portage's PackageCounters.__str__: upgrades, downgrades,
    // new, in new slot, reinstall.
    let mut parts = Vec::new();
    if up > 0 {
        parts.push(plural(up, "upgrade"));
    }
    if down > 0 {
        parts.push(plural(down, "downgrade"));
    }
    if new > 0 {
        parts.push(format!("{C_BOLD}{new}{C_BOLD:#} new"));
    }
    if new_slot > 0 {
        parts.push(plural(new_slot, "in new slot"));
    }
    if re > 0 {
        parts.push(plural(re, "reinstall"));
    }

    let n = order.len();
    let pkgs = if n == 1 { "package" } else { "packages" };
    let total_bytes: u64 = order
        .iter()
        .map(|(pkg, ver)| {
            sizes
                .get(&Cpv::new(*pkg.cpn(), ver.clone()))
                .copied()
                .unwrap_or(0)
        })
        .sum();
    // Portage joins this onto the `Total:` line with a comma, not a newline.
    let downloads = format!(
        ", Size of downloads: {C_BOLD}{}{C_BOLD:#}",
        format_kib(total_bytes)
    );
    if parts.is_empty() {
        format!("\nTotal: {C_BOLD}{n}{C_BOLD:#} {pkgs}{downloads}")
    } else {
        format!(
            "\nTotal: {C_BOLD}{n}{C_BOLD:#} {pkgs} ({}){downloads}",
            parts.join(", ")
        )
    }
}

/// Build the 7-char status field that follows `[ebuild ` in the merge list,
/// placing each action letter at the fixed column portage uses so columns line
/// up across rows: `N`/`NS` (new / new slot), `R` (reinstall), `U` (upgrade),
/// `UD` (a downgrade, which is also a new version for the slot).
fn status_field(tag: &str, forced_rebuild: bool) -> String {
    let mut f = [b' '; 7];
    // Portage's lowercase `r` (forced rebuild, e.g. a slot-operator `:=`
    // rebind) shares the `N` column.
    if forced_rebuild {
        f[1] = b'r';
    }
    match tag {
        "N" => f[1] = b'N',
        "NS" => {
            f[1] = b'N';
            f[2] = b'S';
        }
        "R" => f[2] = b'R',
        "U" => f[4] = b'U',
        "D" => {
            f[4] = b'U';
            f[5] = b'D';
        }
        _ => {}
    }
    // SAFETY: f is an array of ASCII bytes [b' '; 7], so it's valid UTF-8
    String::from_utf8(f.to_vec()).expect("array of ASCII spaces is valid UTF-8")
}

/// Colorize the status field characters according to portage conventions:
/// - N: green
/// - S: green
/// - U: cyan
/// - D: blue
/// - R: yellow
fn colorize_status_field(field: &str) -> String {
    let mut result = String::new();
    for (i, c) in field.chars().enumerate() {
        let style = match (i, c) {
            (1, 'N') => C_STATUS_N,
            (1, 'r') => C_ON,
            (2, 'S') => C_STATUS_S,
            (2, 'R') => C_STATUS_R,
            (4, 'U') => C_STATUS_U,
            (5, 'D') => C_STATUS_D,
            _ => Style::new(), // No color for spaces or other positions
        };
        result.push_str(&format!("{style}{c}{style:#}"));
    }
    result
}

/// Format a byte count as emerge does: ceil-divided to KiB (e.g. `569527` →
/// `557 KiB`, `0` → `0 KiB`). emerge's thousands grouping is locale-dependent
/// and absent under the C locale, so none is applied here.
fn format_kib(bytes: u64) -> String {
    format!("{} KiB", bytes.div_ceil(1024))
}

/// Shared render inputs for the pretty plan printers: the resolved package data
/// plus all the USE / size / flag-requirement context. Bundled so the rooted and
/// per-entry printers don't thread a dozen positional args each.
pub(super) struct PrettyCtx<'a> {
    pub data: &'a RepoData,
    pub installed: &'a HashMap<Cpn, HashMap<Interned<DefaultInterner>, Version>>,
    pub installed_entries: &'a [super::installed::VdbEntry],
    /// The policy the plan was resolved under, which each row's USE is folded from
    pub policy: &'a super::repo::ResolvePolicy<'a>,
    pub use_expand: &'a [String],
    pub use_expand_hidden: &'a [String],
    pub flag_reqs: &'a HashMap<&'a PortagePackage, &'a UseFlagRequirement>,
    pub sizes: &'a HashMap<Cpv, u64>,
    pub slot_op_cpns: &'a std::collections::HashSet<Cpn>,
    pub verbose: u8,
    pub ceded: &'a [CededFlag],
    /// Local binpkg index, when `-k`/`-K` (usepkg/usepkgonly) is active —
    /// used to show `[binary ...]` for an entry whose USE matches an
    /// available binpkg. `None` when neither flag is set, or for callers
    /// with no binpkg-reuse concept at all.
    ///
    /// Remote binhosts (`-g`/`-G`) are deliberately not checked here — that
    /// would add a network fetch to a plain `-p` preview; the merge itself
    /// still checks them via `run_merge_plan`'s own index.
    pub binpkg_index: Option<&'a portage_binpkg::BinpkgIndex>,
    /// Wall-clock time spent in the resolution phase (initial solve + any
    /// `--complete-graph` repair rounds), shown on the Pretty plan as
    /// `Dependency resolution took N.NN s.` — the one emerge-parity stats
    /// line we surface. PubGrub 0.4 doesn't expose a backtrack count, so we
    /// omit the `(backtrack: N/M)` suffix real portage appends.
    pub resolve_secs: f64,
    /// The cpns whose rows are bold (`*_SELECTED`), matching real emerge's
    /// `PKG_MERGE_WORLD`/`PKG_NOMERGE_WORLD`/`PKG_BINARY_MERGE_WORLD` and
    /// built by `mod.rs` from both halves of its `check_system_world` gate:
    /// `@selected` membership ∪ the atoms *this* run would add to it
    /// (`DepgraphOpts::world_additions`, empty under `--oneshot`).
    ///
    /// So `em -p newpkg` bolds `newpkg` — the run would record it — while
    /// `em -1p newpkg` renders it plain, and an already-tracked package
    /// stays bold under `-1` either way. `@set`-expanded targets are bold
    /// only if their cpns are individually in `@selected`: emerge's
    /// `favorites` half covers literal command-line atoms only.
    pub selected: &'a std::collections::HashSet<portage_atom::Cpn>,
    /// `-vv`: every root target this run resolved `atoms` into — explicit
    /// command-line atoms *and* `@set` expansions alike, unlike
    /// [`Self::selected`]'s `@world`-only gate. `format_plan_parts` tints a
    /// matching row purple instead of its usual merge/binary/nomerge color.
    ///
    /// So "you (or your `@set`) asked for this one directly" is visible
    /// without a marker column — a dependency pulled in to satisfy one of
    /// these stays in the ordinary palette.
    pub requested: &'a std::collections::HashSet<portage_atom::Cpn>,
    /// Packages the plan builds twice, flags off and then on, to open a dependency cycle
    pub splits: &'a [portage_atom_pubgrub::SplitBuild],
}

/// A plan row's part in a split build
#[derive(Clone, Copy)]
enum SplitRole<'a> {
    None,
    /// The first build, with these flags off
    FlagsOff(&'a [Interned<DefaultInterner>]),
    /// The build with the flags back on
    Rebuild,
}

/// Print the emerge-style pretty plan, honouring each entry's
/// [`MergeRoot`](portage_atom_pubgrub::MergeRoot) (cross/host split).
pub(super) fn print_pretty_rooted(
    ctx: &PrettyCtx,
    plan: &[super::root_aware::PlanEntry],
    cross: &super::root_aware::CrossContext,
) {
    if cross.active && cross.is_cross_arch() {
        let mut err = anstream::stderr();
        let chost = cross.chost.as_deref().unwrap_or("?");
        let cbuild = cross.cbuild.as_deref().unwrap_or("?");
        writeln!(
            err,
            "Root-aware cross plan: CHOST={chost} CBUILD={cbuild} sysroot={} target={}",
            cross.sysroot, cross.target
        )
        .ok();
    }
    let order: Vec<_> = plan
        .iter()
        .map(|e| (e.pkg.clone(), e.version.clone()))
        .collect();
    let merge_roots: Vec<_> = plan.iter().map(|e| e.merge_root).collect();
    print_pretty_with_roots(ctx, &order, &merge_roots, cross);
}

/// Builds the two halves of one row of the emerge-style plan display: the
/// bracket status column (`"[ebuild  U  ]"`), and everything after it
/// (`cpn-ver`, old-version column, USE flags, size, destination suffix).
/// Returned separately so callers can put other content (`--tree`'s
/// indent) between the two, keeping the status column flush-left. Shared
/// by the flat `-p` list and `--tree`'s depth-first walk.
///
/// `in_plan` picks the bracket: the real computed action (`[ebuild U]`,
/// `[binary N]`, ...) for a package the plan actually merges, or a
/// fixed-width `[nomerge]` placeholder for a dependency-graph node shown
/// only to connect the tree (already satisfied, nothing to do here).
///
/// Everything else (USE, old-version, size) is computed identically either
/// way: emerge's own `-t` still shows a `[nomerge]` row's full detail.
fn format_plan_parts(
    ctx: &PrettyCtx,
    pkg: &PortagePackage,
    ver: &Version,
    merge_root: portage_atom_pubgrub::MergeRoot,
    cross: &super::root_aware::CrossContext,
    in_plan: bool,
    split: SplitRole,
) -> (String, String) {
    let &PrettyCtx {
        data,
        installed,
        installed_entries,
        policy,
        use_expand,
        use_expand_hidden,
        flag_reqs,
        sizes,
        slot_op_cpns,
        verbose,
        ceded,
        binpkg_index,
        resolve_secs: _,
        selected,
        requested,
        splits: _,
    } = ctx;

    let mut dest_suffix = match super::root_aware::display_root(merge_root, &cross.target, cross) {
        r if r.as_str() == "/" => String::new(),
        r => format!(" to {}/", r),
    };
    if let SplitRole::FlagsOff(_) = split {
        dest_suffix.push_str(&format!(" {C_DIM}(built again below){C_DIM:#}"));
    }
    let cpn = pkg.cpn();
    // The rebuild replaces the first build, so it is a reinstall whatever is installed now.
    let (tag, old_ver) = match split {
        SplitRole::Rebuild => ("R", None),
        _ => action_tag(pkg, ver, installed),
    };
    let req = flag_reqs.get(pkg).copied();
    let cache = find_cache(data, pkg, ver);

    // emerge -p always shows USE flags; -v additionally shows the
    // :slot/subslot::repo suffix and download size.
    let cpv = Cpv::new(*cpn, ver.clone());
    // The USE the build gets, and the use.force ∪ use.mask flags emerge shows in parentheses.
    let (mut effective_use, forced_display) = match cache {
        Some(c) => {
            let stable = policy
                .accept_keywords
                .is_stable(&c.metadata.keywords, &cpv, pkg.slot());
            (
                super::effective_use::effective_use(policy, pkg, ver, c, stable, ceded),
                super::effective_use::pinned_flags(policy, pkg, ver, c, stable),
            )
        }
        None => {
            let mut cfg =
                super::effective_use::effective_use_without_metadata(policy, &cpv, pkg.slot());
            super::effective_use::apply_ceded(&mut cfg, *cpn, ceded);
            (cfg, HashSet::new())
        }
    };

    if let SplitRole::FlagsOff(flags) = split {
        for &f in flags {
            effective_use.disable(f);
        }
    }

    // Would `-k`/`-K` reuse a local binpkg for this exact (cpv, USE)?
    // Same `use_compatible` rule `run_merge_plan` uses to actually pick
    // one — see `PrettyCtx::binpkg_index`'s doc for why remote (`-g`/
    // `-G`) isn't checked here.
    let is_binary = binpkg_index.is_some_and(|idx| {
        let desired_use: Vec<String> = effective_use
            .enabled_flags()
            .iter()
            .map(|f| f.as_str().to_string())
            .collect();
        // Empty CHOST and build_env_key: preview skips both gates (same as "unknown");
        // the real merge path passes make.conf CHOST and build_env_key.
        idx.find_reusable(&cpv.to_string(), &desired_use, "", "")
            .is_some()
    });

    let previous = previous_entry(pkg, ver, installed_entries);

    let flag_str = cache
        .map(|c| {
            format_flags(
                c,
                &effective_use,
                use_expand,
                use_expand_hidden,
                &FlagCmp {
                    req,
                    previous,
                    forced: &forced_display,
                    all_flags: verbose >= 1,
                },
            )
        })
        .unwrap_or_default();

    let slot_repo = if verbose >= 1 {
        cache
            .map(|c| slot_repo_suffix(c, super::repo::repo_name_of(data, &cpv)))
            .unwrap_or_default()
    } else {
        String::new()
    };

    // emerge shows the previously-installed version(s): the same-slot
    // version for an in-slot upgrade/downgrade, and *every* installed
    // version of the package (across all slots) for a new-slot install.
    // Mirrors portage's `_get_installed_best` (`myoldbest =
    // installed_versions` for NS) and `convert_myoldbest`'s `[v1, v2, ...]`
    // join, painted bold blue. Reinstalls (R) and first installs (N) get no
    // column.
    let old = match tag {
        "U" | "D" => old_ver.map(|v| v.to_string()),
        "NS" => installed_versions_col(cpn, installed),
        _ => None,
    }
    .map(|content| format!(" {C_OLDVERSION}[{content}]{C_OLDVERSION:#}"))
    .unwrap_or_default();
    // Verbose mode appends the download size (distfiles not in DISTDIR).
    let size_str = if verbose >= 1 {
        format!(" {}", format_kib(sizes.get(&cpv).copied().unwrap_or(0)))
    } else {
        String::new()
    };
    // Real emerge's `pkgprint` (`_emerge/resolver/output.py`) colors *both*
    // the bracket's `ebuild`/`binary`/`nomerge` word and the package name
    // with the same style — a row that isn't actually being (re)built
    // (shown only for `-t`/`--tree` context) is `PKG_NOMERGE`, not
    // `PKG_MERGE`/`PKG_BINARY_MERGE`. Previously only the name got this
    // treatment; the bracket word used the fixed `C_BRACKET` blue
    // regardless, so a nomerge row's `[nomerge ...]` didn't visually match
    // its own (correctly teal) package name.
    let is_selected = selected.contains(pkg.cpn());
    // `-vv` only: `is_requested` takes over the color entirely (purple
    // instead of the merge/binary/nomerge family) rather than adding a `*`
    // column — merge/binary/nomerge status is still legible from the
    // bracket's own word, just not its color, for these rows.
    let is_requested = verbose >= 2 && requested.contains(cpn);
    let name_color = match (is_requested, in_plan, is_binary, is_selected) {
        (true, _, _, false) => C_PKG_REQUESTED,
        (true, _, _, true) => C_PKG_REQUESTED_SELECTED,
        (false, false, _, false) => C_PKG_NOMERGE,
        (false, false, _, true) => C_PKG_NOMERGE_SELECTED,
        (false, true, true, false) => C_PKG_BINARY,
        (false, true, true, true) => C_PKG_BINARY_SELECTED,
        (false, true, false, false) => C_PKG,
        (false, true, false, true) => C_PKG_SELECTED,
    };
    // `[nomerge]` (real emerge's own `-t` marker for a graph node shown only
    // to keep the tree connected) is a fixed-width placeholder, no action
    // letter — padded to the same 14-char bracket width `ebuild `/`binary `
    // plus their 7-char status field already have.
    let (kind, pad, colored_field) = if in_plan {
        let field = status_field(tag, slot_op_cpns.contains(cpn));
        (
            if is_binary { "binary" } else { "ebuild" },
            " ",
            colorize_status_field(&field),
        )
    } else {
        ("nomerge", "", " ".repeat(7))
    };
    let bracket = format!("[{name_color}{kind}{name_color:#}{pad}{colored_field}]");
    let rest = format!(
        "{name_color}{cpn}-{ver}{slot_repo}{name_color:#}{old}{flag_str}{size_str}{dest_suffix}"
    );
    (bracket, rest)
}

fn print_pretty_with_roots(
    ctx: &PrettyCtx,
    order: &[(PortagePackage, Version)],
    merge_roots: &[portage_atom_pubgrub::MergeRoot],
    cross: &super::root_aware::CrossContext,
) {
    let mut out = anstream::stdout();

    writeln!(
        out,
        "{C_PKG}These are the packages that would be merged, in order:{C_PKG:#}\n"
    )
    .ok();
    // Real portage pairs a `Calculating dependencies... done!` line with a
    // `Dependency resolution took 1.06 s (backtrack: 0/20).` stats line; we
    // skip the former (redundant right above the plan) and keep the timing,
    // which is the only bit carrying real information. PubGrub exposes no
    // backtrack count, so no `(backtrack: …)` suffix. Portage highlights just
    // the number (plain green, same style as a package name) and follows
    // with a blank line before the plan.
    writeln!(
        out,
        "Dependency resolution took {C_PKG}{:.2}{C_PKG:#} s.\n",
        ctx.resolve_secs
    )
    .ok();

    let index = PlanIndex::new(order.iter().map(|(pkg, _)| pkg), ctx.splits);
    for (i, ((pkg, ver), merge_root)) in order.iter().zip(merge_roots).enumerate() {
        let split = match index.flags_off(i) {
            Some(flags) => SplitRole::FlagsOff(flags),
            None if index.is_rebuild(i) => SplitRole::Rebuild,
            None => SplitRole::None,
        };
        let (bracket, rest) = format_plan_parts(ctx, pkg, ver, *merge_root, cross, true, split);
        writeln!(out, "{bracket} {rest}").ok();
    }
}

fn class_str(c: DepClass) -> &'static str {
    match c {
        DepClass::Depend => "DEPEND",
        DepClass::Rdepend => "RDEPEND",
        DepClass::Bdepend => "BDEPEND",
        DepClass::Pdepend => "PDEPEND",
        DepClass::Idepend => "IDEPEND",
    }
}

/// For each edge (same order as `edges`): whether `order` respects it. For
/// DEPEND/BDEPEND/RDEPEND the target must sit earlier than the source (the
/// direction `install_order`/`build_blockers` require). PDEPEND is the
/// opposite by design (merged *after* its parent) and IDEPEND constrains
/// nothing — both always "ok", same as an endpoint missing from `order`.
fn edge_order_ok(index: &PlanIndex, edges: &[portage_atom_pubgrub::DepEdge]) -> Vec<bool> {
    edges
        .iter()
        .map(|e| match (e.class, index.endpoints(e)) {
            (DepClass::Idepend, _) | (_, None) => true,
            (DepClass::Pdepend, Some((from, to))) => from < to,
            (_, Some((from, to))) => to < from,
        })
        .collect()
}

/// Edges that are both hard (DEPEND/BDEPEND) and order-violating — a
/// genuine, irreducible dependency cycle, not just a soft (RDEPEND)
/// ordering choice. Mirrors `DepgraphOutcome::hard_cycle_edges`'s own
/// semantics. `order_ok` must be `edge_order_ok(index, edges)` for the same
/// `edges` slice.
fn hard_cycle_edges<'a>(
    edges: &'a [portage_atom_pubgrub::DepEdge],
    order_ok: &'a [bool],
) -> impl Iterator<Item = &'a portage_atom_pubgrub::DepEdge> {
    edges
        .iter()
        .zip(order_ok)
        .filter(|(e, ok)| matches!(e.class, DepClass::Depend | DepClass::Bdepend) && !**ok)
        .map(|(e, _)| e)
}

pub(super) fn print_json(
    data: &RepoData,
    order: &[(PortagePackage, Version)],
    edges: &[portage_atom_pubgrub::DepEdge],
    installed: &HashMap<Cpn, HashMap<Interned<DefaultInterner>, Version>>,
    flag_reqs: &HashMap<&PortagePackage, &UseFlagRequirement>,
    splits: &[portage_atom_pubgrub::SplitBuild],
) -> anyhow::Result<()> {
    let index = PlanIndex::new(order.iter().map(|(pkg, _)| pkg), splits);
    let packages: Vec<serde_json::Value> = order
        .iter()
        .enumerate()
        .map(|(i, (pkg, ver))| {
            let cpn = pkg.cpn();
            let (tag, old_ver) = if index.is_rebuild(i) {
                ("R", None)
            } else {
                action_tag(pkg, ver, installed)
            };
            let status = match tag {
                "U" => "upgrade",
                "D" => "downgrade",
                "R" => "reinstall",
                "NS" => "new_slot",
                _ => "new",
            };
            let mut obj = serde_json::json!({
                "atom": format!("{cpn}-{ver}"),
                "cpn": cpn.to_string(),
                "version": ver.to_string(),
                "repo": data.repo_name,
                "status": status,
            });
            if let Some(old) = old_ver {
                obj["old_version"] = serde_json::Value::String(old.to_string());
            }
            if let Some(flags) = index.flags_off(i) {
                let flags: Vec<&str> = flags.iter().map(|f| f.as_str()).collect();
                obj["split_flags_off"] = serde_json::json!(flags);
            }
            if let Some(cache) = find_cache(data, pkg, ver) {
                let slot = &cache.metadata.slot;
                obj["slot"] = serde_json::Value::String(slot.slot.as_str().to_owned());
                if let Some(sub) = slot.subslot {
                    obj["subslot"] = serde_json::Value::String(sub.as_str().to_owned());
                }
                let iuse: Vec<String> = {
                    let mut iuse_flags: Vec<_> = cache.metadata.iuse.iter().collect();
                    iuse_flags.sort_by_key(|f| f.name());
                    iuse_flags
                        .iter()
                        .map(|f| match f.default {
                            Some(portage_metadata::IUseDefault::Enabled) => {
                                format!("+{}", f.name())
                            }
                            _ => format!("-{}", f.name()),
                        })
                        .collect()
                };
                obj["iuse"] = serde_json::json!(iuse);
            }
            if let Some(req) = flag_reqs.get(pkg) {
                if !req.required_enabled.is_empty() {
                    let flags: Vec<&str> =
                        req.required_enabled.iter().map(|f| f.as_str()).collect();
                    obj["required_use_enabled"] = serde_json::json!(flags);
                }
                if !req.required_disabled.is_empty() {
                    let flags: Vec<&str> =
                        req.required_disabled.iter().map(|f| f.as_str()).collect();
                    obj["required_use_disabled"] = serde_json::json!(flags);
                }
            }
            obj
        })
        .collect();

    // Same criterion `build_blockers`/`hard_cycle_edges` use downstream
    // (`query/depgraph/mod.rs`) to decide whether an edge is respected,
    // recomputed here (not threaded from there) since `print_json` runs
    // before that later, differently-filtered pass.
    let order_ok = edge_order_ok(&index, edges);

    let dep_edges: Vec<serde_json::Value> = edges
        .iter()
        .zip(&order_ok)
        .map(|(e, &ok)| {
            serde_json::json!({
                "from": format!("{}-{}", e.from.0.cpn(), e.from.1),
                "to": format!("{}-{}", e.to.0.cpn(), e.to.1),
                "class": class_str(e.class),
                "order_ok": ok,
            })
        })
        .collect();

    let hard_cycle_edges: Vec<serde_json::Value> = hard_cycle_edges(edges, &order_ok)
        .map(|e| {
            serde_json::json!({
                "from": format!("{}-{}", e.from.0.cpn(), e.from.1),
                "to": format!("{}-{}", e.to.0.cpn(), e.to.1),
            })
        })
        .collect();

    let out = serde_json::json!({
        "packages": packages,
        "edges": dep_edges,
        "has_hard_cycle": !hard_cycle_edges.is_empty(),
        "hard_cycle_edges": hard_cycle_edges,
    });

    let json = serde_json::to_string_pretty(&out)
        .map_err(|e| anyhow::anyhow!("failed to serialize JSON output: {e}"))?;
    println!("{json}");
    Ok(())
}

pub(super) const C_DIM: Style = Style::new().effects(Effects::DIMMED);

/// `--tree`: a single emerge-style row per node (bracket status, USE, old
/// version, size), indented by *merge-order depth* (one space per level,
/// matching real `emerge --tree`).
///
/// This mirrors real `emerge --tree`'s algorithm structurally: it walks
/// the actual merge `order`, not a plain forward DFS. For each package it
/// finds the shallowest already-shown ancestor and extends that branch; if
/// none exists, it backtracks through **parent** edges to graft the node
/// onto whatever shown node reconnects to, emitting the filler as
/// `[nomerge]`.
///
/// Depth is therefore "where this falls in the build sequence," not
/// "graph distance from a root," so the tree reshapes correctly when the
/// solver reorders the plan (SCC tie-breaks, soft-RDEPEND cycle repair).
///
/// One deliberate, documented divergence from real emerge's rendering:
///
/// - **Bracket column**: stays flush-left as a fixed-width column (like `-p`'s
///   own table), with the indent placed *after* it — real emerge puts the
///   whole indent before the bracket.
///
/// `order` is the actual merge plan. A node the walk reaches only to keep the
/// tree connected (grafted filler, or already satisfied and not rebuilding)
/// renders as `[nomerge]` — matching real emerge's own marker. `roots` are the
/// explicit targets; like portage's `set_nodes` they stop upward parent
/// backtracking (a target is its own tree root, not grafted under something
/// else).
pub(super) fn print_tree(
    ctx: &PrettyCtx,
    roots: &[(PortagePackage, Version)],
    edges: &[portage_atom_pubgrub::DepEdge],
    order: &[(PortagePackage, Version)],
    cross: &super::root_aware::CrossContext,
) {
    // version map: package -> version (covers all graph endpoints, since a
    // node may be reached as a `to` before we walk its own `from` edges, and
    // grafted filler nodes carry the version they'd merge at).
    let mut version_map: HashMap<&PortagePackage, &Version> = HashMap::new();
    for e in edges {
        version_map.insert(&e.from.0, &e.from.1);
        version_map.insert(&e.to.0, &e.to.1);
    }
    for (pkg, ver) in roots {
        version_map.entry(pkg).or_insert(ver);
    }
    for (pkg, ver) in order {
        version_map.entry(pkg).or_insert(ver);
    }

    // children: package -> set of packages it directly depends on (forward
    // edges). parents: package -> set of packages that directly depend on it
    // (reverse edges). Sets, not Vecs: a package can reach another via several
    // dep classes (DEPEND + RDEPEND) and the membership tests below only care
    // about connectivity, not multiplicity.
    let mut children: HashMap<&PortagePackage, HashSet<&PortagePackage>> = HashMap::new();
    let mut parents: HashMap<&PortagePackage, HashSet<&PortagePackage>> = HashMap::new();
    for e in edges {
        children.entry(&e.from.0).or_default().insert(&e.to.0);
        parents.entry(&e.to.0).or_default().insert(&e.from.0);
    }

    let root_set: HashSet<&PortagePackage> = roots.iter().map(|(p, _)| p).collect();
    let order_set: HashSet<&PortagePackage> = order.iter().map(|(p, _)| p).collect();

    // Build the display list: one entry per shown node, in walk order.
    let display = build_ordered_tree(&children, &parents, &root_set, order);

    // Prune redundant `[nomerge]` filler — a direct port of portage's
    // `_prune_tree_display`, adapted to our (pkg, depth, ordered) triples.
    let display = prune_tree(&display, &order_set);

    render_tree(ctx, &display, &version_map, cross);
}

/// One row of the tree walk, prior to pruning
struct TreeNode<'a> {
    pkg: &'a PortagePackage,
    /// Indent depth — the number of spaces to render before this node
    /// `0` means a flush-left tree root.
    depth: usize,
    /// `true` for a node taken straight from `order` (a real merge step);
    /// `false` for grafted filler emitted only to reconnect a branch — the
    /// latter renders as `[nomerge]` and is a candidate for pruning.
    ordered: bool,
}

/// Portage's `_ordered_tree_display`: walk `order` and grow a tree whose depth tracks the
/// merge sequence
///
/// Returns the unpruned display list.
///
/// `tree_nodes` is the current rightmost branch (a stack of ancestors); for
/// each package in `order` we shrink that stack until its top actually
/// depends on us, then either append (extend the branch) or graft via parent
/// backtracking (reconnect elsewhere). `shown_edges` records every
/// (child, parent) edge already drawn so the same link isn't drawn twice.
fn build_ordered_tree<'a>(
    children: &'a HashMap<&'a PortagePackage, HashSet<&'a PortagePackage>>,
    parents: &'a HashMap<&'a PortagePackage, HashSet<&'a PortagePackage>>,
    root_set: &'a HashSet<&'a PortagePackage>,
    order: &'a [(PortagePackage, Version)],
) -> Vec<TreeNode<'a>> {
    // The mutable walk state, bundled so the graft recursion threads one
    // borrow instead of five separate `&mut`s.
    let mut walk = WalkState {
        display: Vec::new(),
        shown_edges: HashSet::new(),
        // The rightmost branch currently open: ancestors of whatever we last
        // drew.
        tree_nodes: Vec::new(),
        children,
        parents,
        root_set,
    };

    // Portage walks `mylist` for `--tree` in the *reverse* of install order
    // (root first — note real emerge prints "in reverse order"). em's `order`
    // is install order (deps first), so reverse it here before walking.
    for (x, _) in order.iter().rev() {
        let mut depth = walk.tree_nodes.len();
        // Walk up the open branch until we find an ancestor that actually
        // depends on `x` (i.e. `x` is one of its children).
        while depth > 0 && !walk.is_child_of(walk.tree_nodes[depth - 1], x) {
            depth -= 1;
        }
        if depth > 0 {
            // Extends the current branch: truncate the stack to `depth` and
            // push `x` as the new tip.
            walk.tree_nodes.truncate(depth);
            walk.shown_edges.insert((x, walk.tree_nodes[depth - 1]));
            walk.tree_nodes.push(x);
            walk.display.push(TreeNode {
                pkg: x,
                depth,
                ordered: true,
            });
        } else {
            // No open ancestor depends on `x`. Walk *up* through parent edges
            // to graft `x` onto some already-shown node, emitting each
            // intermediate as `[nomerge]` filler. `traversed` breaks cycles.
            walk.tree_nodes.clear();
            let mut traversed: HashSet<&PortagePackage> = HashSet::new();
            traversed.insert(x);
            walk.add_parents(x, true, &mut traversed);
        }
    }

    walk.display
}

/// Mutable state threaded through [`build_ordered_tree`] and its graft
/// recursion: the display list being built, the set of (child, parent) edges
/// already drawn, the current rightmost-branch stack, plus immutable handles
/// on the forward/reverse adjacency maps and the target (root) set.
struct WalkState<'a> {
    display: Vec<TreeNode<'a>>,
    shown_edges: HashSet<(&'a PortagePackage, &'a PortagePackage)>,
    tree_nodes: Vec<&'a PortagePackage>,
    children: &'a HashMap<&'a PortagePackage, HashSet<&'a PortagePackage>>,
    parents: &'a HashMap<&'a PortagePackage, HashSet<&'a PortagePackage>>,
    root_set: &'a HashSet<&'a PortagePackage>,
}

impl<'a> WalkState<'a> {
    /// Whether `child` is a direct forward dependency of `parent`
    fn is_child_of(&self, parent: &'a PortagePackage, child: &'a PortagePackage) -> bool {
        self.children.get(parent).is_some_and(|c| c.contains(child))
    }

    /// Inner recursion of [`build_ordered_tree`] for the "no open ancestor"
    /// case: walk parent edges upward from `current_node`, emitting each as
    /// filler until one reconnects to a shown node. Mirrors portage's
    /// `add_parents`.
    ///
    /// `ordered` is `true` only for the originating `order` node; every parent
    /// walked up to reach it is grafted filler (`ordered = false`).
    fn add_parents(
        &mut self,
        current_node: &'a PortagePackage,
        ordered: bool,
        traversed: &mut HashSet<&'a PortagePackage>,
    ) {
        // Don't walk above a target: a root is its own tree root, never grafted
        // under something else (portage's `conf.set_nodes` check).
        let parent_nodes: Option<&HashSet<&'a PortagePackage>> =
            if self.root_set.contains(current_node) {
                None
            } else {
                self.parents.get(current_node)
            };

        let mut selected_parent: Option<&'a PortagePackage> = None;
        if let Some(parent_nodes) = parent_nodes {
            let child_nodes = self.children.get(current_node);
            // First pass: prefer a parent that avoids a direct cycle (isn't
            // itself a child of `current_node`) and hasn't been traversed or
            // drawn.
            for node in parent_nodes {
                if traversed.contains(node) || child_nodes.is_some_and(|c| c.contains(node)) {
                    continue;
                }
                if self.shown_edges.contains(&(current_node, node)) {
                    continue;
                }
                selected_parent = Some(node);
                break;
            }
            // Failing that, accept a direct cycle (unavoidable) — same
            // criteria minus the child-membership filter.
            if selected_parent.is_none() {
                for node in parent_nodes {
                    if traversed.contains(node) {
                        continue;
                    }
                    if self.shown_edges.contains(&(current_node, node)) {
                        continue;
                    }
                    selected_parent = Some(node);
                    break;
                }
            }
            if let Some(parent) = selected_parent {
                self.shown_edges.insert((current_node, parent));
                traversed.insert(parent);
                self.add_parents(parent, false, traversed);
            }
        }

        // After (recursively) placing the chosen parent, emit `current_node`
        // at the depth the recursion left us, and push it onto the open
        // branch.
        let depth = self.tree_nodes.len();
        self.display.push(TreeNode {
            pkg: current_node,
            depth,
            ordered,
        });
        self.tree_nodes.push(current_node);
    }
}

/// Portage's `_prune_tree_display`: strip redundant `[nomerge]` filler now that the real
/// branch has been drawn
///
/// Walks the list backward, dropping a filler node when it sits at or below the depth of
/// the next real merge.
fn prune_tree<'a>(
    display: &[TreeNode<'a>],
    order_set: &HashSet<&PortagePackage>,
) -> Vec<TreeNode<'a>> {
    let mut out: Vec<TreeNode<'a>> = Vec::with_capacity(display.len());
    let mut last_merge_depth = 0usize;
    // Walk backward; emit survivors in reverse, then reverse at the end so the
    // relative order is preserved without the index gymnastics portage does.
    for node in display.iter().rev() {
        let keep;
        if node.ordered && order_set.contains(node.pkg) {
            // A real merge step: anchor, never pruned, and resets the depth
            // ceiling for filler above it.
            last_merge_depth = node.depth;
            keep = true;
        } else {
            // Filler (`[nomerge]`): keep only if it sits strictly above the
            // last real merge at its depth — i.e. it still connects something
            // shallower. portage's `depth >= last_merge_depth or depth >=
            // next.depth` test, with `next` being whatever we already kept.
            let next_depth = out.last().map(|n: &TreeNode<'a>| n.depth);
            let below_next = next_depth.is_some_and(|d| node.depth >= d);
            keep = !(node.depth >= last_merge_depth || below_next);
        }
        if keep {
            out.push(TreeNode {
                pkg: node.pkg,
                depth: node.depth,
                ordered: node.ordered,
            });
        }
    }
    out.reverse();
    out
}

/// Render the pruned display list as emerge-style rows
///
/// Indentation is portage's own `" " * depth` — one space per tree level, no box-drawing
/// connectors or rails — matching real `emerge --tree` exactly. The bracket status column
/// stays flush-left (a fixed-width column, like `-p`'s table) and the indent sits after it,
/// so the bracket doesn't drift right at each depth.
///
/// `(*)` marks a repeat showing of the same package elsewhere in the tree
/// (emerge doesn't re-expand it). `node.ordered` — whether the node is a real
/// merge step rather than `[nomerge]` filler — picks the bracket.
fn render_tree(
    ctx: &PrettyCtx,
    display: &[TreeNode<'_>],
    version_map: &HashMap<&PortagePackage, &Version>,
    cross: &super::root_aware::CrossContext,
) {
    let mut out = anstream::stdout();
    let mut drawn: HashSet<*const PortagePackage> = HashSet::new();

    for node in display {
        let depth = node.depth;
        let indent = " ".repeat(depth);

        let already = !drawn.insert(node.pkg as *const _);
        // Every node in `display` comes from `order` or from `edges`
        // (parent/child endpoints), so its version is always in `version_map`.
        let ver = version_map.get(node.pkg).copied().cloned();
        let (bracket, rest) = match ver {
            Some(v) => format_plan_parts(
                ctx,
                node.pkg,
                &v,
                node.pkg.merge_root(),
                cross,
                node.ordered,
                SplitRole::None,
            ),
            None => continue,
        };
        let suffix = if already {
            format!(" {C_DIM}(*){C_DIM:#}")
        } else {
            String::new()
        };
        writeln!(out, "{bracket} {indent}{rest}{suffix}").ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_downgrade_fills_the_upgrade_column_too() {
        // `emerge -p =sys-libs/zlib-<older>` prints `[ebuild     UD ]`.
        assert_eq!(status_field("D", false), "    UD ");
        assert_eq!(status_field("U", false), "    U  ");
    }

    // Call [`flag_token`] with the given comparison state, returning the
    // rendered token with ANSI escapes stripped so the marker matrix is
    // asserted on plain text.
    fn render(name: &str, enabled: bool, st: &FlagState, show_unchanged: bool) -> Option<String> {
        flag_token(name, enabled, st, show_unchanged).map(|(tok, _)| {
            let mut out = String::new();
            let mut chars = tok.chars();
            while let Some(c) = chars.next() {
                if c == '\u{1b}' {
                    for c in chars.by_ref() {
                        if c == 'm' {
                            break;
                        }
                    }
                } else {
                    out.push(c);
                }
            }
            out
        })
    }

    #[test]
    fn group_use_flags_collapses_expand_prefixes() {
        let expand = ["LLVM_TARGETS".to_string(), "LLVM_SLOT".to_string()];
        let flags = [
            "-debuginfod".to_string(),
            "llvm_targets_AArch64".to_string(),
            "llvm_targets_AMDGPU".to_string(),
            "llvm_targets_X86".to_string(),
            "doc".to_string(),
        ];
        let got = group_use_flags(&flags, &expand);
        assert_eq!(got.len(), 2);
        // Base flags form the implicit `USE=` group (var == None).
        assert_eq!(got[0].var, None);
        assert_eq!(got[0].values, ["-debuginfod", "doc"]);
        // Expand flags collapse into their variable.
        assert_eq!(got[1].var.as_deref(), Some("LLVM_TARGETS"));
        assert_eq!(got[1].values, ["AArch64", "AMDGPU", "X86"]);
    }

    #[test]
    fn group_use_flags_preserves_negated_expand() {
        let expand = ["LLVM_TARGETS".to_string()];
        let flags = [
            "llvm_targets_AArch64".to_string(),
            "-llvm_targets_X86".to_string(),
        ];
        let got = group_use_flags(&flags, &expand);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].var.as_deref(), Some("LLVM_TARGETS"));
        assert_eq!(got[0].values, ["AArch64", "-X86"]);
    }

    #[test]
    fn colorize_use_flag_distinguishes_enabled_and_disabled() {
        // Enabled: C_ON (red). Disabled (leading `-`): C_OFF (blue), and the
        // dash is kept inside the colored span, not left plain in front of it.
        assert_eq!(
            colorize_use_flag("AArch64"),
            format!("{C_ON}AArch64{C_ON:#}")
        );
        assert_eq!(
            colorize_use_flag("-debuginfod"),
            format!("{C_OFF}-debuginfod{C_OFF:#}")
        );
    }

    #[test]
    fn colorize_use_flags_chunk_colors_each_token_independently() {
        // Regression test for the 2026-08-04 UX request: the wrapped
        // multi-line USE_EXPAND rendering must still color per-token, not
        // just the inline single-line case.
        let got = colorize_use_flags_chunk("AArch64 -debuginfod X86");
        assert_eq!(
            got,
            format!("{C_ON}AArch64{C_ON:#} {C_OFF}-debuginfod{C_OFF:#} {C_ON}X86{C_ON:#}")
        );
    }

    #[test]
    fn group_use_flags_emits_use_only_when_present() {
        // No expand flags at all → a single base (USE=) group.
        let got = group_use_flags(&["doc".to_string(), "-test".to_string()], &[]);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].var, None);
        assert_eq!(got[0].values, ["doc", "-test"]);
        // No flags → no groups.
        assert!(group_use_flags(&[], &["LLVM_TARGETS".to_string()]).is_empty());
    }

    // `flag_token` with `forced = false` (the common case)
    fn plain(
        name: &str,
        enabled: bool,
        in_cur: bool,
        in_old_iuse: bool,
        in_old_use: bool,
        is_new: bool,
        show_unchanged: bool,
    ) -> Option<String> {
        render(
            name,
            enabled,
            &FlagState {
                in_cur_iuse: in_cur,
                in_old_iuse,
                in_old_use,
                is_new,
                forced: false,
            },
            show_unchanged,
        )
    }

    // `flag_token` with `forced = true` (a `use.force`/`use.mask` flag)
    fn plain_forced(
        name: &str,
        enabled: bool,
        in_cur: bool,
        in_old_iuse: bool,
        in_old_use: bool,
        is_new: bool,
        show_unchanged: bool,
    ) -> Option<String> {
        render(
            name,
            enabled,
            &FlagState {
                in_cur_iuse: in_cur,
                in_old_iuse,
                in_old_use,
                is_new,
                forced: true,
            },
            show_unchanged,
        )
    }

    // The whole point of the markers: a flag that flips relative to the
    // installed build is the one thing a plain `em -p` must not bury.
    #[test]
    fn a_flipped_flag_is_starred_even_without_verbose() {
        // off -> on, and on -> off
        assert_eq!(
            plain("doc", true, true, true, false, false, false).as_deref(),
            Some("doc*")
        );
        assert_eq!(
            plain("doc", false, true, true, true, false, false).as_deref(),
            Some("-doc*")
        );
    }

    #[test]
    fn an_unchanged_flag_is_hidden_until_verbose() {
        assert_eq!(plain("doc", true, true, true, true, false, false), None);
        assert_eq!(plain("doc", false, true, true, false, false, false), None);
        assert_eq!(
            plain("doc", true, true, true, true, false, true).as_deref(),
            Some("doc")
        );
        assert_eq!(
            plain("doc", false, true, true, false, false, true).as_deref(),
            Some("-doc")
        );
    }

    // A flag the old build never declared is `%` — distinct from one that
    // merely flipped, since there was no previous choice to flip.
    #[test]
    fn a_flag_absent_from_the_old_iuse_is_percent_marked() {
        assert_eq!(
            plain("lto", true, true, false, false, false, false).as_deref(),
            Some("lto%*")
        );
        assert_eq!(
            plain("lto", false, true, false, false, false, false).as_deref(),
            Some("-lto%")
        );
    }

    #[test]
    fn a_flag_dropped_from_iuse_shows_parenthesised_and_only_when_verbose() {
        assert_eq!(plain("gone", false, false, true, false, false, false), None);
        assert_eq!(
            plain("gone", false, false, true, false, false, true).as_deref(),
            Some("(-gone%)")
        );
        // ...and keeps the star when it had been enabled.
        assert_eq!(
            plain("gone", false, false, true, true, false, true).as_deref(),
            Some("(-gone%*)")
        );
    }

    // Nothing installed to compare against: every flag shows, none marked.
    #[test]
    fn a_new_package_shows_every_flag_unmarked() {
        assert_eq!(
            plain("doc", true, true, false, false, true, false).as_deref(),
            Some("doc")
        );
        assert_eq!(
            plain("doc", false, true, false, false, true, false).as_deref(),
            Some("-doc")
        );
    }

    // `use.force`/`use.mask` flags are parenthesised (portage
    // `_create_use_string:325`). Mirrors the `(22%*)` emerge emits for a
    // force/masked USE-expand value.
    #[test]
    fn a_forced_flag_is_parenthesised() {
        // an unchanged-but-forced flag needs `show_unchanged` to emit at all.
        assert_eq!(
            plain_forced("doc", true, true, true, true, false, true).as_deref(),
            Some("(doc)")
        );
        // newly-introduced + forced keeps the `%*` marker inside the parens.
        assert_eq!(
            plain_forced("llvm_slot_22", true, true, false, false, false, false).as_deref(),
            Some("(llvm_slot_22%*)")
        );
        // forced + disabled.
        assert_eq!(
            plain_forced("doc", false, true, true, false, false, true).as_deref(),
            Some("(-doc)")
        );
        // Disabled + absent from the old IUSE + forced: portage suppresses the
        // `%` here specifically (asymmetric with the enabled `%*` case above,
        // which stays unconditional) — `_create_use_string`'s
        // `if flag not in iuse_forced: flag_str += "%"`.
        assert_eq!(
            plain_forced("python3_15", false, true, false, false, false, true).as_deref(),
            Some("(-python3_15)")
        );
    }

    fn ceded(cpn: &str, flag: &str) -> CededFlag {
        CededFlag {
            cpn: Cpn::parse(cpn).unwrap(),
            flag: Interned::intern(flag),
            value: true,
            flipped: false,
        }
    }

    fn slotted(cpn: &str, slot: &str) -> PortagePackage {
        PortagePackage::slotted(Cpn::parse(cpn).unwrap(), Interned::intern(slot))
    }

    #[test]
    fn shared_slot_decision_detected_for_multi_slot_cpn() {
        let ceded = vec![
            ceded("dev-qt/qtbase", "syslog"),
            ceded("dev-qt/qtbase", "journald"),
        ];
        let v = Version::parse("1.0").unwrap();
        let a = slotted("dev-qt/qtbase", "5");
        let b = slotted("dev-qt/qtbase", "6");
        let solution = [(&a, &v), (&b, &v)];
        let got = shared_slot_decisions(&ceded, solution);
        assert_eq!(got.len(), 1);
        let (cpn, slots, flags) = &got[0];
        assert_eq!(cpn.to_string(), "dev-qt/qtbase");
        assert_eq!(slots, &["5", "6"]);
        assert_eq!(flags, &["journald", "syslog"], "flags sorted");
    }

    #[test]
    fn single_slot_cpn_not_reported() {
        let ceded = vec![ceded("dev-qt/qtbase", "syslog")];
        let v = Version::parse("1.0").unwrap();
        let a = slotted("dev-qt/qtbase", "6");
        let other = slotted("dev-libs/foo", "0");
        let solution = [(&a, &v), (&other, &v)];
        assert!(shared_slot_decisions(&ceded, solution).is_empty());
    }

    #[test]
    fn multi_slot_cpn_without_decisions_not_reported() {
        let ceded = vec![ceded("dev-libs/foo", "bar")];
        let v = Version::parse("1.0").unwrap();
        let a = slotted("dev-qt/qtbase", "5");
        let b = slotted("dev-qt/qtbase", "6");
        let foo = slotted("dev-libs/foo", "0");
        let solution = [(&a, &v), (&b, &v), (&foo, &v)];
        assert!(shared_slot_decisions(&ceded, solution).is_empty());
    }

    // --- order-driven tree (`-t`/`--tree`) ---------------------------------
    //
    // These exercise the reshape (`build_ordered_tree` + `prune_tree`) over a
    // hand-built forward/reverse adjacency, independent of `render_tree`
    // (which needs a full `PrettyCtx`). `pkg(c)` builds an unslotted package
    // keyed by category/name; the version is irrelevant to the reshape.

    fn pkg(cpn: &str) -> PortagePackage {
        PortagePackage::unslotted(Cpn::parse(cpn).unwrap())
    }

    // Build `(children, parents)` adjacency from a list of `parent -> child` edges, plus a
    // `roots` set
    //
    // Returns owned maps whose borrowed keys point into `pkgs` so they outlive the call.
    type Adjacency<'a> = HashMap<&'a PortagePackage, HashSet<&'a PortagePackage>>;

    fn adjacency<'a>(
        edges: &'a [(&'a PortagePackage, &'a PortagePackage)],
    ) -> (Adjacency<'a>, Adjacency<'a>) {
        let mut children: Adjacency<'a> = HashMap::new();
        let mut parents: Adjacency<'a> = HashMap::new();
        for (from, to) in edges {
            children.entry(from).or_default().insert(to);
            parents.entry(to).or_default().insert(from);
        }
        (children, parents)
    }

    // `(cpn, depth, ordered)` triples, for readable assertions
    //
    // `Cpn` is `Copy` and interned, so this borrows no heap strings.
    fn summary(display: &[TreeNode<'_>]) -> Vec<(Cpn, usize, bool)> {
        display
            .iter()
            .map(|n| (*n.pkg.cpn(), n.depth, n.ordered))
            .collect()
    }

    // Run the full reshape (build + prune) over owned packages, returning the
    // pruned `(cpn, depth, ordered)` summary.
    fn reshape(
        pkgs: &[PortagePackage],
        edges: &[(&PortagePackage, &PortagePackage)],
        roots: &[&PortagePackage],
        order: &[&PortagePackage],
    ) -> Vec<(Cpn, usize, bool)> {
        let (children, parents) = adjacency(edges);
        let root_set: HashSet<&PortagePackage> = roots.iter().copied().collect();
        let order_owned: Vec<(PortagePackage, Version)> = order
            .iter()
            .map(|p| ((*p).clone(), Version::parse("1").unwrap()))
            .collect();
        let display = build_ordered_tree(&children, &parents, &root_set, &order_owned);
        let order_set: HashSet<&PortagePackage> = pkgs.iter().collect();
        let pruned = prune_tree(&display, &order_set);
        // `pkgs` anchors the borrows in `edges`/`roots`/`order`.
        let _ = pkgs.len();
        summary(&pruned)
    }

    // Linear chain A→B→C
    //
    // `order` is install order (deps first: C, B, A); the walk reverses it (root first) so
    // depth tracks the merge sequence top-down. No grafting or pruning needed.
    #[test]
    fn tree_linear_chain_depth_tracks_order() {
        let a = pkg("app-foo/a");
        let b = pkg("app-foo/b");
        let c = pkg("app-foo/c");
        let pkgs = vec![a.clone(), b.clone(), c.clone()];
        let edges = &[(&a, &b), (&b, &c)];
        // install order: deps first
        let got = reshape(&pkgs, edges, &[&a], &[&c, &b, &a]);
        let cpn = |s: &str| Cpn::parse(s).unwrap();
        assert_eq!(
            got,
            vec![
                (cpn("app-foo/a"), 0, true),
                (cpn("app-foo/b"), 1, true),
                (cpn("app-foo/c"), 2, true),
            ]
        );
    }

    // Two independent `@world` roots, no edge between them. The open branch
    // must be closed before grafting a fresh root, not left over from
    // whatever the previous root's branch pushed — matching real portage's
    // `tree_nodes = []` in `_ordered_tree_display`'s `else` arm.
    #[test]
    fn tree_unrelated_roots_never_nest() {
        let a = pkg("app-foo/a");
        let b = pkg("app-foo/b");
        let pkgs = vec![a.clone(), b.clone()];
        let edges: &[(&PortagePackage, &PortagePackage)] = &[];
        // install order [a, b]; the walk reverses it (root first) so b is
        // grafted before a.
        let got = reshape(&pkgs, edges, &[&a, &b], &[&a, &b]);
        let cpn = |s: &str| Cpn::parse(s).unwrap();
        assert_eq!(
            got,
            vec![(cpn("app-foo/b"), 0, true), (cpn("app-foo/a"), 0, true),]
        );
    }

    // Diamond: A→{B,C}, B→D, C→D, install order [D, C, B, A] (the solver built D and C before
    // B)
    //
    // Reversed, the walk is A, B, C, D: B extends A (depth 1), C is a sibling of B (depth 1,
    // grafted back under A when B's branch closed), and D extends whichever of B/C came first
    // (depth 2). This is the order-driven reconnection a plain graph DFS wouldn't reproduce.
    #[test]
    fn tree_diamond_grafts_sibling_back_to_root() {
        let a = pkg("app-foo/a");
        let b = pkg("app-foo/b");
        let c = pkg("app-foo/c");
        let d = pkg("app-foo/d");
        let pkgs = vec![a.clone(), b.clone(), c.clone(), d.clone()];
        let edges = &[(&a, &b), (&a, &c), (&b, &d), (&c, &d)];
        // install order: deps first
        let got = reshape(&pkgs, edges, &[&a], &[&d, &c, &b, &a]);
        let cpn = |s: &str| Cpn::parse(s).unwrap();
        assert_eq!(
            got,
            vec![
                (cpn("app-foo/a"), 0, true),
                (cpn("app-foo/b"), 1, true),
                (cpn("app-foo/c"), 1, true),
                (cpn("app-foo/d"), 2, true),
            ]
        );
    }

    // A root that is a target but *not* in the merge plan (already installed,
    // not rebuilding) is reached only to reconnect the tree, so it renders as
    // `[nomerge]` filler. Install order is just [B]; the walk reverses to
    // [B], B has no open ancestor, so `add_parents` grafts it under root A
    // (depth 0, filler), then B at depth 1 as the real merge.
    #[test]
    fn tree_root_not_in_order_shown_as_nomerge_filler() {
        let a = pkg("app-foo/a");
        let b = pkg("app-foo/b");
        let pkgs = vec![a.clone(), b.clone()];
        let edges = &[(&a, &b)];
        // A is a root target but not in the merge plan; B is (install [B]).
        let got = reshape(&pkgs, edges, &[&a], &[&b]);
        let cpn = |s: &str| Cpn::parse(s).unwrap();
        // A: depth 0, filler (not ordered). B: depth 1, real merge.
        assert_eq!(
            got,
            vec![(cpn("app-foo/a"), 0, false), (cpn("app-foo/b"), 1, true),]
        );
    }

    // Pruning drops a filler node the real branch renders redundant
    //
    // Edges A→{B,D}, B→C; install order [C, B, A] (D is never a merge step and nothing in
    // order depends on it). D is emitted as filler under A but pruned because it sits at the
    // depth of the surviving A→B branch and carries no real merge below it.
    #[test]
    fn tree_redundant_filler_is_pruned() {
        let a = pkg("app-foo/a");
        let b = pkg("app-foo/b");
        let c = pkg("app-foo/c");
        let d = pkg("app-foo/d");
        let pkgs = vec![a.clone(), b.clone(), c.clone(), d.clone()];
        let edges = &[(&a, &b), (&b, &c), (&a, &d)];
        // install order: deps first; D is not in the plan.
        let got = reshape(&pkgs, edges, &[&a], &[&c, &b, &a]);
        let cpns: Vec<Cpn> = got.iter().map(|(c, _, _)| *c).collect();
        assert_eq!(
            cpns,
            vec![
                Cpn::parse("app-foo/a").unwrap(),
                Cpn::parse("app-foo/b").unwrap(),
                Cpn::parse("app-foo/c").unwrap(),
            ]
        );
        // No filler survives pruning here.
        assert!(got.iter().all(|(_, _, o)| *o));
    }

    // A root is never grafted *under* something else: even if a root has a
    // parent edge in the graph, `add_parents` stops walking up at it
    // (portage's `set_nodes` rule). Here root A has an incoming edge from X,
    // but X must not appear above A in the tree. Install order [B, A].
    #[test]
    fn tree_root_is_never_grafted_under_a_parent() {
        let a = pkg("app-foo/a");
        let b = pkg("app-foo/b");
        let x = pkg("app-foo/x");
        let pkgs = vec![a.clone(), b.clone(), x.clone()];
        // X→A edge exists, but A is a root: X must not be drawn above it.
        let edges = &[(&a, &b), (&x, &a)];
        let got = reshape(&pkgs, edges, &[&a], &[&b, &a]);
        let cpns: Vec<Cpn> = got.iter().map(|(c, _, _)| *c).collect();
        assert_eq!(
            cpns,
            vec![
                Cpn::parse("app-foo/a").unwrap(),
                Cpn::parse("app-foo/b").unwrap()
            ]
        );
        assert_eq!(got[0].1, 0, "root A flush-left");
    }

    fn ver(v: &str) -> Version {
        Version::parse(v).unwrap()
    }

    fn edge(
        from: (&str, &str),
        to: (&str, &str),
        class: DepClass,
    ) -> portage_atom_pubgrub::DepEdge {
        portage_atom_pubgrub::DepEdge {
            from: (pkg(from.0), ver(from.1)),
            to: (pkg(to.0), ver(to.1)),
            class,
            via_use_flag: None,
        }
    }

    fn order_ok(
        order: &[(PortagePackage, Version)],
        edges: &[portage_atom_pubgrub::DepEdge],
    ) -> Vec<bool> {
        edge_order_ok(&PlanIndex::new(order.iter().map(|(p, _)| p), &[]), edges)
    }

    #[test]
    fn edge_order_ok_resolves_each_edge_to_the_split_build_it_means() {
        let nls = Interned::intern("nls");
        let order = [
            (pkg("sys-apps/ul"), ver("1")),
            (pkg("app-text/bdc"), ver("1")),
            (pkg("app-text/po4a"), ver("1")),
            (pkg("sys-apps/ul"), ver("1")),
            (pkg("app-text/late"), ver("1")),
        ];
        let gated = portage_atom_pubgrub::DepEdge {
            via_use_flag: Some(nls),
            ..edge(
                ("sys-apps/ul", "1"),
                ("app-text/po4a", "1"),
                DepClass::Bdepend,
            )
        };
        let edges = [
            edge(
                ("app-text/bdc", "1"),
                ("sys-apps/ul", "1"),
                DepClass::Rdepend,
            ),
            gated,
            edge(
                ("app-text/late", "1"),
                ("sys-apps/ul", "1"),
                DepClass::Depend,
            ),
        ];
        let splits = [portage_atom_pubgrub::SplitBuild {
            package: (pkg("sys-apps/ul"), ver("1")),
            flags: vec![nls],
        }];
        let index = PlanIndex::new(order.iter().map(|(p, _)| p), &splits);
        assert_eq!(edge_order_ok(&index, &edges), [true, true, true]);
        assert!(index.flags_off(0).is_some() && index.is_rebuild(3));
        assert_eq!(order_ok(&order, &edges), [true, false, true]);
    }

    #[test]
    fn edge_order_ok_true_when_dependency_precedes_dependent() {
        let order = [
            (pkg("dev-lang/python"), ver("3.14")),
            (pkg("dev-build/meson-format-array"), ver("0")),
        ];
        let edges = [edge(
            ("dev-build/meson-format-array", "0"),
            ("dev-lang/python", "3.14"),
            DepClass::Rdepend,
        )];
        assert_eq!(order_ok(&order, &edges), [true]);
    }

    #[test]
    fn edge_order_ok_false_when_dependency_scheduled_after_dependent() {
        // The exact shape found live 2026-08-23: meson-format-array's real
        // RDEPEND on python lands after python in a misordered plan.
        let order = [
            (pkg("dev-build/meson-format-array"), ver("0")),
            (pkg("dev-lang/python"), ver("3.14")),
        ];
        let edges = [edge(
            ("dev-build/meson-format-array", "0"),
            ("dev-lang/python", "3.14"),
            DepClass::Rdepend,
        )];
        assert_eq!(order_ok(&order, &edges), [false]);
    }

    #[test]
    fn edge_order_ok_true_for_endpoint_missing_from_order() {
        // A virtual/solver-internal endpoint never becomes a real plan entry.
        let order = [(pkg("dev-lang/python"), ver("3.14"))];
        let edges = [edge(
            ("dev-lang/python", "3.14"),
            ("virtual/os-headers", "0"),
            DepClass::Depend,
        )];
        assert_eq!(order_ok(&order, &edges), [true]);
    }

    #[test]
    fn edge_order_ok_pdepend_wants_the_opposite_direction() {
        // PDEPEND means "merge me after my parent" -- parent first is
        // correct here, the reverse of DEPEND/BDEPEND/RDEPEND.
        let order = [
            (pkg("dev-lang/python"), ver("3.14")),
            (pkg("dev-python/ensurepip-pip"), ver("26.1.2")),
        ];
        let edges = [edge(
            ("dev-lang/python", "3.14"),
            ("dev-python/ensurepip-pip", "26.1.2"),
            DepClass::Pdepend,
        )];
        assert_eq!(order_ok(&order, &edges), [true]);
    }

    #[test]
    fn edge_order_ok_idepend_never_violated() {
        let order = [
            (pkg("app-misc/consumer"), ver("1")),
            (pkg("app-misc/tool"), ver("1")),
        ];
        let edges = [edge(
            ("app-misc/consumer", "1"),
            ("app-misc/tool", "1"),
            DepClass::Idepend,
        )];
        assert_eq!(order_ok(&order, &edges), [true]);
    }

    #[test]
    fn print_json_flags_hard_cycle_but_not_soft_violation() {
        // Same backwards edge as above, once as RDEPEND (soft — order_ok
        // false, but not a hard_cycle_edges entry) and once as BDEPEND
        // (hard — both order_ok false AND surfaced as a hard cycle).
        let order = [
            (pkg("app-misc/consumer"), ver("1")),
            (pkg("app-misc/tool"), ver("1")),
        ];
        let edges = [
            edge(
                ("app-misc/consumer", "1"),
                ("app-misc/tool", "1"),
                DepClass::Rdepend,
            ),
            edge(
                ("app-misc/consumer", "1"),
                ("app-misc/tool", "1"),
                DepClass::Bdepend,
            ),
        ];
        let ok = order_ok(&order, &edges);
        assert_eq!(ok, [false, false]);
        let hard_cycle: Vec<_> = hard_cycle_edges(&edges, &ok).collect();
        assert_eq!(hard_cycle.len(), 1, "only the BDEPEND edge is a hard cycle");
        assert_eq!(hard_cycle[0].class, DepClass::Bdepend);
    }
}
