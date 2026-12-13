use std::fmt;

use portage_atom::{Operator, Version};
use pubgrub::VersionSet;
use version_ranges::Ranges;

/// A PubGrub `VersionSet` backed by PMS version ranges
///
/// Maps PMS dependency operators (`>=`, `~`, `=*`, etc.) to `Ranges<Version>`,
/// enabling set algebra (intersection, complement, union) on version constraints.
///
/// See [PMS 8.3.1](https://projects.gentoo.org/pms/9/pms.html#version_specs).
#[derive(Debug, Clone, Eq, PartialEq, Hash)]
pub struct PortageVersionSet(Ranges<Version>);

impl PortageVersionSet {
    /// Create a version set matching all versions
    pub fn any() -> Self {
        Self(Ranges::full())
    }

    /// Returns `true` if this set matches all versions
    pub fn is_full(&self) -> bool {
        self.0 == Ranges::full()
    }

    /// Returns `true` if the given version is in this set
    pub fn contains(&self, v: &Version) -> bool {
        self.0.contains(v)
    }

    /// The underlying version ranges
    pub fn as_ranges(&self) -> &Ranges<Version> {
        &self.0
    }

    /// Convert a PMS operator, glob flag, and version to a version set
    ///
    /// See [PMS 8.3.1](https://projects.gentoo.org/pms/9/pms.html#version_specs).
    pub fn from_operator(op: Operator, glob: bool, v: Version) -> Self {
        match op {
            Operator::GreaterOrEqual => Self(Ranges::higher_than(v)),
            Operator::Greater => Self(Ranges::strictly_higher_than(v)),
            Operator::LessOrEqual => Self(Ranges::lower_than(v)),
            Operator::Less => Self(Ranges::strictly_lower_than(v)),
            Operator::Equal if glob => {
                let (lower, upper) = v.glob_bounds();
                match upper {
                    Some(upper) => Self(Ranges::between(lower, upper)),
                    None => Self(Ranges::higher_than(lower)),
                }
            }
            Operator::Equal => Self(Ranges::singleton(v)),
            Operator::Approximate => {
                let (base, bumped) = v.approximate_bounds();
                Self(Ranges::between(base, bumped))
            }
        }
    }

    /// [`Self::from_operator`] with the known versions of the target in hand
    ///
    /// For `=V*`, each known version lands on its [`Version::glob_matches`] side: a non-match
    /// inside an inexact range ([`Version::glob_bounds_exact`]) is cut out, and a match below
    /// `V_alpha` (`8.4_alpha_pre1` for `=8.4*`) is added. `known` runs only for `=V*`.
    pub fn from_operator_among<I>(
        op: Operator,
        glob: bool,
        v: Version,
        known: impl FnOnce() -> I,
    ) -> Self
    where
        I: IntoIterator<Item = Version>,
    {
        if !(glob && op == Operator::Equal) {
            return Self::from_operator(op, glob, v);
        }
        let exact = v.glob_bounds_exact();
        let mut set = Self::from_operator(op, glob, v.clone());
        for candidate in known() {
            let inside = set.contains(&candidate);
            if inside && exact {
                continue;
            }
            match (inside, candidate.glob_matches(&v)) {
                (true, false) => {
                    let cut = Ranges::singleton(candidate).complement();
                    set = Self(set.0.intersection(&cut));
                }
                (false, true) => set = Self(set.0.union(&Ranges::singleton(candidate))),
                _ => {}
            }
        }
        set
    }
}

impl From<Ranges<Version>> for PortageVersionSet {
    fn from(ranges: Ranges<Version>) -> Self {
        Self(ranges)
    }
}

impl VersionSet for PortageVersionSet {
    type V = Version;

    fn empty() -> Self {
        Self(Ranges::empty())
    }

    fn singleton(v: Self::V) -> Self {
        Self(Ranges::singleton(v))
    }

    fn complement(&self) -> Self {
        Self(self.0.complement())
    }

    fn intersection(&self, other: &Self) -> Self {
        Self(self.0.intersection(&other.0))
    }

    fn contains(&self, v: &Self::V) -> bool {
        self.0.contains(v)
    }

    fn full() -> Self {
        Self(Ranges::full())
    }

    fn union(&self, other: &Self) -> Self {
        Self(self.0.union(&other.0))
    }

    fn is_disjoint(&self, other: &Self) -> bool {
        self.0.is_disjoint(&other.0)
    }

    fn subset_of(&self, other: &Self) -> bool {
        self.0.subset_of(&other.0)
    }
}

impl fmt::Display for PortageVersionSet {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greater_or_equal() {
        let v = Version::parse("1.2.3").unwrap();
        let vs = PortageVersionSet::from_operator(Operator::GreaterOrEqual, false, v.clone());
        assert!(vs.contains(&Version::parse("1.2.3").unwrap()));
        assert!(vs.contains(&Version::parse("2.0.0").unwrap()));
        assert!(!vs.contains(&Version::parse("1.2.2").unwrap()));
    }

    #[test]
    fn less() {
        let v = Version::parse("1.2.3").unwrap();
        let vs = PortageVersionSet::from_operator(Operator::Less, false, v);
        assert!(!vs.contains(&Version::parse("1.2.3").unwrap()));
        assert!(vs.contains(&Version::parse("1.2.2").unwrap()));
        assert!(vs.contains(&Version::parse("0.9.9").unwrap()));
    }

    #[test]
    fn exact() {
        let v = Version::parse("1.2.3").unwrap();
        let vs = PortageVersionSet::from_operator(Operator::Equal, false, v.clone());
        assert!(vs.contains(&v));
        assert!(!vs.contains(&Version::parse("1.2.4").unwrap()));
        assert!(!vs.contains(&Version::parse("1.2.2").unwrap()));
    }

    #[test]
    fn glob() {
        let v = Version::parse("1.2").unwrap();
        let vs = PortageVersionSet::from_operator(Operator::Equal, true, v);
        assert!(vs.contains(&Version::parse("1.2.0").unwrap()));
        assert!(vs.contains(&Version::parse("1.2.3").unwrap()));
        assert!(vs.contains(&Version::parse("1.2.3-r1").unwrap()));
        assert!(vs.contains(&Version::parse("1.2_alpha").unwrap()));
        assert!(vs.contains(&Version::parse("1.2_rc1").unwrap()));
        assert!(!vs.contains(&Version::parse("1.3.0").unwrap()));
        assert!(!vs.contains(&Version::parse("1.3_alpha").unwrap()));
        assert!(!vs.contains(&Version::parse("1.1.9").unwrap()));
        // A second suffix under the padding `_alpha` sorts below the bound.
        assert!(!vs.contains(&Version::parse("1.2_alpha_alpha").unwrap()));
    }

    #[test]
    fn glob_keeps_written_digits() {
        let vs = PortageVersionSet::from_operator(
            Operator::Equal,
            true,
            Version::parse("26.04.3").unwrap(),
        );
        assert!(vs.contains(&Version::parse("26.04.3").unwrap()));
        assert!(vs.contains(&Version::parse("26.04.3-r1").unwrap()));
        assert!(vs.contains(&Version::parse("26.04.3_alpha").unwrap()));
        assert!(vs.contains(&Version::parse("26.04.3.1").unwrap()));
        assert!(!vs.contains(&Version::parse("26.08.2").unwrap()));
        assert!(!vs.contains(&Version::parse("26.04.4").unwrap()));
        assert!(!vs.contains(&Version::parse("26.04.4_alpha").unwrap()));
        assert!(!vs.contains(&Version::parse("26.04.2").unwrap()));

        let wide = PortageVersionSet::from_operator(
            Operator::Equal,
            true,
            Version::parse("26.04").unwrap(),
        );
        assert!(wide.contains(&Version::parse("26.04.3").unwrap()));
        assert!(wide.contains(&Version::parse("26.04_alpha").unwrap()));
        assert!(!wide.contains(&Version::parse("26.05").unwrap()));
        assert!(!wide.contains(&Version::parse("26.05_alpha").unwrap()));
        assert!(!wide.contains(&Version::parse("26.08.2").unwrap()));
        // `041` sorts between `04` and `05`; there is no least successor.
        assert!(wide.contains(&Version::parse("26.041").unwrap()));
    }

    #[test]
    fn glob_among_cuts_known_versions_that_do_not_match() {
        let parse = |s: &str| Version::parse(s).unwrap();
        let known = || ["3.0", "3.00", "3.0.1", "3.01", "3.05", "3.1"].map(parse);
        let vs = PortageVersionSet::from_operator_among(Operator::Equal, true, parse("3.0"), known);
        assert!(vs.contains(&parse("3.0")));
        assert!(vs.contains(&parse("3.00")));
        assert!(vs.contains(&parse("3.0.1")));
        assert!(!vs.contains(&parse("3.01")));
        assert!(!vs.contains(&parse("3.05")));
        assert!(!vs.contains(&parse("3.1")));

        let unused = || -> Vec<Version> { panic!("only =V* needs known versions") };
        let ge = PortageVersionSet::from_operator_among(
            Operator::GreaterOrEqual,
            false,
            parse("3.1"),
            unused,
        );
        assert_eq!(
            ge,
            PortageVersionSet::from_operator(Operator::GreaterOrEqual, false, parse("3.1"))
        );
    }

    #[test]
    fn glob_among_adds_known_matches_under_the_alpha_bound() {
        let parse = |s: &str| Version::parse(s).unwrap();
        // sys-libs/readline-8.4_alpha_pre20251007 is a `=sys-libs/readline-8.4*` match, but sorts
        // under the `8.4_alpha` lower bound.
        let known = || ["8.3_p3", "8.4_alpha_pre20251007", "8.4_rc2", "8.4_p1"].map(parse);
        let vs = PortageVersionSet::from_operator_among(Operator::Equal, true, parse("8.4"), known);
        for v in ["8.4_alpha_pre20251007", "8.4_rc2", "8.4_p1"] {
            assert!(vs.contains(&parse(v)), "{v}");
        }
        assert!(!vs.contains(&parse("8.3_p3")));
        assert!(
            !vs.contains(&parse("8.4_alpha_beta")),
            "unknown versions keep the range"
        );
    }

    #[test]
    fn glob_suffix_is_a_suffix_band() {
        let vs = PortageVersionSet::from_operator(
            Operator::Equal,
            true,
            Version::parse("262_rc1").unwrap(),
        );
        assert!(vs.contains(&Version::parse("262_rc1").unwrap()));
        assert!(vs.contains(&Version::parse("262_rc1_p2").unwrap()));
        assert!(vs.contains(&Version::parse("262_rc1-r3").unwrap()));
        assert!(!vs.contains(&Version::parse("262").unwrap()));
        assert!(!vs.contains(&Version::parse("262_rc2").unwrap()));
        assert!(!vs.contains(&Version::parse("262_rc").unwrap()));
        assert!(!vs.contains(&Version::parse("262.1_rc1").unwrap()));
    }

    #[test]
    fn glob_unbounded_when_first_component_overflows() {
        let max = u64::MAX.to_string();
        let vs =
            PortageVersionSet::from_operator(Operator::Equal, true, Version::parse(&max).unwrap());
        assert!(vs.contains(&Version::parse(&max).unwrap()));
        assert!(vs.contains(&Version::parse(&format!("{max}.1")).unwrap()));
        assert!(vs.contains(&Version::parse(&format!("{max}_alpha")).unwrap()));
        let prev = (u64::MAX - 1).to_string();
        assert!(!vs.contains(&Version::parse(&prev).unwrap()));
    }

    #[test]
    fn approximate() {
        let v = Version::parse("1.2.3-r5").unwrap();
        let vs = PortageVersionSet::from_operator(Operator::Approximate, false, v);
        assert!(vs.contains(&Version::parse("1.2.3").unwrap()));
        assert!(vs.contains(&Version::parse("1.2.3-r0").unwrap()));
        assert!(vs.contains(&Version::parse("1.2.3-r5").unwrap()));
        assert!(!vs.contains(&Version::parse("1.2.4").unwrap()));
        assert!(!vs.contains(&Version::parse("1.2.2").unwrap()));
        assert!(!vs.contains(&Version::parse("1.2.3_p").unwrap()));
        assert!(!vs.contains(&Version::parse("1.2.3_p1").unwrap()));
        assert!(!vs.contains(&Version::parse("1.2.3_alpha").unwrap()));
    }

    #[test]
    fn approximate_suffixed() {
        let v = Version::parse("1.2.3_alpha1").unwrap();
        let vs = PortageVersionSet::from_operator(Operator::Approximate, false, v);
        assert!(vs.contains(&Version::parse("1.2.3_alpha1").unwrap()));
        assert!(vs.contains(&Version::parse("1.2.3_alpha1-r0").unwrap()));
        assert!(vs.contains(&Version::parse("1.2.3_alpha1-r5").unwrap()));
        assert!(!vs.contains(&Version::parse("1.2.3").unwrap()));
        assert!(!vs.contains(&Version::parse("1.2.3-r1").unwrap()));
        assert!(!vs.contains(&Version::parse("1.2.3_alpha2").unwrap()));
        assert!(!vs.contains(&Version::parse("1.2.3_beta1").unwrap()));
        assert!(!vs.contains(&Version::parse("1.2.3_p1").unwrap()));
        assert!(!vs.contains(&Version::parse("1.2.4").unwrap()));
    }

    #[test]
    fn approximate_multi_suffix() {
        let v = Version::parse("1.2.3_pre1_p2").unwrap();
        let vs = PortageVersionSet::from_operator(Operator::Approximate, false, v);
        assert!(vs.contains(&Version::parse("1.2.3_pre1_p2").unwrap()));
        assert!(vs.contains(&Version::parse("1.2.3_pre1_p2-r1").unwrap()));
        assert!(!vs.contains(&Version::parse("1.2.3_pre1_p3").unwrap()));
        assert!(!vs.contains(&Version::parse("1.2.3").unwrap()));
        assert!(!vs.contains(&Version::parse("1.2.4").unwrap()));
    }

    #[test]
    fn intersection() {
        let v1 = PortageVersionSet::from_operator(
            Operator::GreaterOrEqual,
            false,
            Version::parse("1.0").unwrap(),
        );
        let v2 =
            PortageVersionSet::from_operator(Operator::Less, false, Version::parse("2.0").unwrap());
        let inter = v1.intersection(&v2);
        assert!(inter.contains(&Version::parse("1.5").unwrap()));
        assert!(!inter.contains(&Version::parse("0.9").unwrap()));
        assert!(!inter.contains(&Version::parse("2.0").unwrap()));
    }

    #[test]
    fn complement() {
        let vs = PortageVersionSet::from_operator(
            Operator::GreaterOrEqual,
            false,
            Version::parse("2.0").unwrap(),
        );
        let comp = vs.complement();
        assert!(comp.contains(&Version::parse("1.9").unwrap()));
        assert!(!comp.contains(&Version::parse("2.0").unwrap()));
    }

    #[test]
    fn strictly_greater() {
        let vs = PortageVersionSet::from_operator(
            Operator::Greater,
            false,
            Version::parse("3.0.0").unwrap(),
        );
        assert!(!vs.contains(&Version::parse("3.0.0").unwrap()));
        assert!(vs.contains(&Version::parse("3.0.1").unwrap()));
        assert!(!vs.contains(&Version::parse("2.9.9").unwrap()));
    }

    #[test]
    fn less_or_equal() {
        let vs = PortageVersionSet::from_operator(
            Operator::LessOrEqual,
            false,
            Version::parse("2.0.0").unwrap(),
        );
        assert!(vs.contains(&Version::parse("2.0.0").unwrap()));
        assert!(vs.contains(&Version::parse("1.9.9").unwrap()));
        assert!(!vs.contains(&Version::parse("2.0.1").unwrap()));
    }

    #[test]
    fn union_covers_both_ranges() {
        let a = PortageVersionSet::from_operator(
            Operator::GreaterOrEqual,
            false,
            Version::parse("2.0").unwrap(),
        );
        let b = PortageVersionSet::from_operator(
            Operator::LessOrEqual,
            false,
            Version::parse("1.0").unwrap(),
        );
        let u = a.union(&b);
        assert!(u.contains(&Version::parse("0.5").unwrap()));
        assert!(u.contains(&Version::parse("2.5").unwrap()));
        assert!(!u.contains(&Version::parse("1.5").unwrap()));
    }

    #[test]
    fn subset_of_wider_range() {
        let narrow = PortageVersionSet::from_operator(
            Operator::GreaterOrEqual,
            false,
            Version::parse("2.0").unwrap(),
        );
        let wide = PortageVersionSet::from_operator(
            Operator::GreaterOrEqual,
            false,
            Version::parse("1.0").unwrap(),
        );
        assert!(narrow.subset_of(&wide));
        assert!(!wide.subset_of(&narrow));
    }

    #[test]
    fn is_disjoint_non_overlapping() {
        let a = PortageVersionSet::from_operator(
            Operator::GreaterOrEqual,
            false,
            Version::parse("2.0").unwrap(),
        );
        let b =
            PortageVersionSet::from_operator(Operator::Less, false, Version::parse("1.0").unwrap());
        assert!(a.is_disjoint(&b));
    }

    #[test]
    fn is_disjoint_overlapping() {
        let a = PortageVersionSet::from_operator(
            Operator::GreaterOrEqual,
            false,
            Version::parse("1.0").unwrap(),
        );
        let b = PortageVersionSet::from_operator(
            Operator::LessOrEqual,
            false,
            Version::parse("2.0").unwrap(),
        );
        assert!(!a.is_disjoint(&b));
    }

    #[test]
    fn any_is_full() {
        let vs = PortageVersionSet::any();
        assert!(vs.is_full());
    }

    #[test]
    fn constrained_is_not_full() {
        let vs = PortageVersionSet::from_operator(
            Operator::GreaterOrEqual,
            false,
            Version::parse("1.0").unwrap(),
        );
        assert!(!vs.is_full());
    }

    #[test]
    fn display_does_not_panic() {
        let vs = PortageVersionSet::from_operator(
            Operator::GreaterOrEqual,
            false,
            Version::parse("1.0").unwrap(),
        );
        let s = vs.to_string();
        assert!(!s.is_empty());
    }
}
