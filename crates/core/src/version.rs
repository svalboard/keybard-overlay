//! Release tags and the app updater's version order. Not in the Python Host.
//!
//! Release tags are `v` or `x` plus dotted numbers only (`v4`, `v4.6`, `x4.6.1`); anything
//! else (`v3-rc1`, `vLaunch2`, `x`, `3`, `dev`) is not a release. `v` is the Stable channel,
//! `x` the Unstable channel. One tag name marks the firmware, Keybard and Keybard Overlay
//! together.
//!
//! The updater compares semantic versions, so each tag maps to one in which an `x` tag sorts
//! just below the `v` tag with the same numbers and above every lower `v`: a prerelease
//! (`-x`) of that version. `v4.6` is `4.6.0`, `x4.6` is `4.6.0-x`, `x4.6.1` is `4.6.1-x`,
//! `v4` is `4.0.0`.

use std::cmp::Ordering;
use std::fmt;

/// The release channel a tag belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Channel {
    /// `v` tags: full releases.
    Stable,
    /// `x` tags: prereleases.
    Unstable,
}

/// A parsed release tag: its channel and its dotted numbers (at least one).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseTag {
    pub channel: Channel,
    pub numbers: Vec<u64>,
}

/// Why a tag has no semantic version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VersionError {
    /// Not `v`/`x` plus dotted numbers.
    NotARelease(String),
    /// More than three numeric parts (`v4.6.1.2`): semantic versions have three.
    TooManyParts(String),
}

impl fmt::Display for VersionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VersionError::NotARelease(tag) => write!(f, "{tag:?} is not a release tag"),
            VersionError::TooManyParts(tag) => {
                write!(f, "{tag:?} has more than three numeric parts")
            }
        }
    }
}

impl std::error::Error for VersionError {}

/// The tag as a release (`v`/`x` plus dotted numbers), or `None` when it is not one.
pub fn parse_release_tag(tag: &str) -> Option<ReleaseTag> {
    let channel = match tag.as_bytes().first()? {
        b'v' => Channel::Stable,
        b'x' => Channel::Unstable,
        _ => return None,
    };
    let rest = &tag[1..];
    if rest.is_empty() {
        return None;
    }
    let mut numbers = Vec::new();
    for part in rest.split('.') {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        numbers.push(part.parse::<u64>().ok()?);
    }
    Some(ReleaseTag { channel, numbers })
}

/// The channel of a release tag, or `None` when the tag is not a release.
pub fn channel_of(tag: &str) -> Option<Channel> {
    parse_release_tag(tag).map(|t| t.channel)
}

/// The semantic version the updater uses for a release tag.
pub fn semver_for_tag(tag: &str) -> Result<String, VersionError> {
    let parsed =
        parse_release_tag(tag).ok_or_else(|| VersionError::NotARelease(tag.to_string()))?;
    if parsed.numbers.len() > 3 {
        return Err(VersionError::TooManyParts(tag.to_string()));
    }
    let mut parts = parsed.numbers.clone();
    parts.resize(3, 0);
    let base = format!("{}.{}.{}", parts[0], parts[1], parts[2]);
    Ok(match parsed.channel {
        Channel::Stable => base,
        Channel::Unstable => format!("{base}-x"),
    })
}

/// One prerelease identifier: numeric ones sort below alphanumeric ones.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Identifier {
    Numeric(u64),
    Alpha(String),
}

impl Ord for Identifier {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Identifier::Numeric(a), Identifier::Numeric(b)) => a.cmp(b),
            (Identifier::Numeric(_), Identifier::Alpha(_)) => Ordering::Less,
            (Identifier::Alpha(_), Identifier::Numeric(_)) => Ordering::Greater,
            (Identifier::Alpha(a), Identifier::Alpha(b)) => a.as_bytes().cmp(b.as_bytes()),
        }
    }
}

impl PartialOrd for Identifier {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// A semantic version: `MAJOR.MINOR.PATCH[-PRERELEASE][+BUILD]`; build metadata is ignored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pre: Vec<Identifier>,
}

impl SemVer {
    /// Parses a semantic version; a leading `v` is accepted.
    pub fn parse(text: &str) -> Option<SemVer> {
        let text = text.strip_prefix('v').unwrap_or(text);
        let text = text.split_once('+').map_or(text, |(v, _)| v);
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (text, None),
        };
        let numbers: Vec<&str> = core.split('.').collect();
        if numbers.len() != 3 {
            return None;
        }
        let number = |s: &str| -> Option<u64> {
            if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            s.parse().ok()
        };
        let pre = match pre {
            None => Vec::new(),
            Some(pre) => {
                let mut ids = Vec::new();
                for id in pre.split('.') {
                    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    {
                        return None;
                    }
                    ids.push(if id.bytes().all(|b| b.is_ascii_digit()) {
                        Identifier::Numeric(id.parse().ok()?)
                    } else {
                        Identifier::Alpha(id.to_string())
                    });
                }
                ids
            }
        };
        Some(SemVer {
            major: number(numbers[0])?,
            minor: number(numbers[1])?,
            patch: number(numbers[2])?,
            pre,
        })
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                // A prerelease sorts below its release.
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                // Identifier by identifier; a longer list wins when one is a prefix of the other.
                (false, false) => self.pre.cmp(&other.pre),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Semantic version precedence of two version strings, or `None` when either does not parse.
pub fn compare(a: &str, b: &str) -> Option<Ordering> {
    Some(SemVer::parse(a)?.cmp(&SemVer::parse(b)?))
}

/// Whether `candidate` is a newer version than `current`. False when either does not parse,
/// so an unreadable version never triggers an update.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    compare(candidate, current) == Some(Ordering::Greater)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_tags_are_v_or_x_plus_dotted_numbers() {
        for tag in ["v4", "v4.6", "x4.6.1", "x3", "v10.0.2"] {
            assert!(parse_release_tag(tag).is_some(), "{tag}");
        }
        for tag in [
            "v3-rc1",
            "vLaunch2",
            "x",
            "v",
            "3",
            "dev",
            "",
            "v4.",
            "v.4",
            "v4..6",
            "V4",
            "x4.6a",
            "v 4",
            "keybard-host-v3",
            "v+4",
            "v-4",
        ] {
            assert!(parse_release_tag(tag).is_none(), "{tag}");
        }
        assert_eq!(
            parse_release_tag("x4.6.1"),
            Some(ReleaseTag {
                channel: Channel::Unstable,
                numbers: vec![4, 6, 1]
            })
        );
    }

    #[test]
    fn channels() {
        assert_eq!(channel_of("v4.6"), Some(Channel::Stable));
        assert_eq!(channel_of("x4.6"), Some(Channel::Unstable));
        assert_eq!(channel_of("vLaunch2"), None);
    }

    #[test]
    fn tags_map_to_semantic_versions() {
        assert_eq!(semver_for_tag("v4.6").unwrap(), "4.6.0");
        assert_eq!(semver_for_tag("x4.6").unwrap(), "4.6.0-x");
        assert_eq!(semver_for_tag("x4.6.1").unwrap(), "4.6.1-x");
        assert_eq!(semver_for_tag("v4").unwrap(), "4.0.0");
        assert_eq!(semver_for_tag("v4.6.1").unwrap(), "4.6.1");
        assert_eq!(
            semver_for_tag("v4.6.1.2"),
            Err(VersionError::TooManyParts("v4.6.1.2".into()))
        );
        assert_eq!(
            semver_for_tag("v3-rc1"),
            Err(VersionError::NotARelease("v3-rc1".into()))
        );
        assert!(semver_for_tag("dev").is_err());
    }

    #[test]
    fn an_x_tag_sorts_just_below_its_v_tag_and_above_every_lower_v() {
        let order = [
            "v4.5", "x4.6", "v4.6", "x4.6.1", "v4.6.1", "x4.7", "v4.7", "v5",
        ];
        let versions: Vec<String> = order.iter().map(|t| semver_for_tag(t).unwrap()).collect();
        for (i, a) in versions.iter().enumerate() {
            for (j, b) in versions.iter().enumerate() {
                assert_eq!(compare(a, b), Some(i.cmp(&j)), "{a} vs {b}");
                assert_eq!(is_newer(a, b), i > j, "{a} newer than {b}");
            }
        }
    }

    #[test]
    fn precedence_chain() {
        let chain = ["4.6.0-x", "4.6.0", "4.6.1-x", "4.6.1", "4.7.0-x"];
        for pair in chain.windows(2) {
            assert!(is_newer(pair[1], pair[0]), "{} > {}", pair[1], pair[0]);
            assert!(!is_newer(pair[0], pair[1]));
        }
    }

    #[test]
    fn parts_compare_as_numbers_not_strings() {
        assert!(is_newer("4.10.0", "4.9.0"));
        assert!(is_newer("10.0.0", "9.99.99"));
        assert!(is_newer("4.0.10", "4.0.9"));
        assert!(is_newer("4.10.0-x", "4.9.0"));
        assert!(is_newer("1.0.0-x.10", "1.0.0-x.9"));
    }

    #[test]
    fn semver_prerelease_rules() {
        // The semver.org example order.
        let chain = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
        ];
        for pair in chain.windows(2) {
            assert_eq!(compare(pair[0], pair[1]), Some(Ordering::Less), "{pair:?}");
        }
        assert_eq!(compare("1.0.0+build.5", "1.0.0"), Some(Ordering::Equal));
        assert_eq!(compare("v4.6.0", "4.6.0"), Some(Ordering::Equal));
    }

    #[test]
    fn equal_and_unparseable_versions_are_not_newer() {
        assert!(!is_newer("4.6.0", "4.6.0"));
        assert!(!is_newer("4.6.0-x", "4.6.0-x"));
        for bad in [
            "",
            "4.6",
            "4.6.0.1",
            "a.b.c",
            "4.6.0-",
            "4.6.0-x..1",
            "4.-6.0",
        ] {
            assert!(!is_newer(bad, "1.0.0"), "{bad}");
            assert!(!is_newer("9.9.9", bad), "{bad}");
            assert_eq!(compare(bad, "1.0.0"), None, "{bad}");
        }
    }
}
