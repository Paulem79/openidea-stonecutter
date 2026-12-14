//! Stonecutter semantic & Minecraft version parsing and comparison.

use std::cmp::Ordering;
use std::fmt;

/// A parsed Stonecutter version (e.g. `1.21.4`, `1.21.5-rc.1`, `1.21-*`, `2026.2`).
#[derive(Clone, Debug, Eq)]
pub struct Version {
    pub raw: String,
    pub components: Vec<u64>,
    pub prerelease: Option<Prerelease>,
    pub build: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Prerelease {
    /// Wildcard pre-release (`-*`), sorts before any concrete pre-release.
    Wildcard,
    /// Dot-separated pre-release identifiers (e.g. `rc.1`, `alpha.2`, `snapshot-1`).
    Parts(Vec<PrePart>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrePart {
    Num(u64),
    Text(String),
}

impl Ord for PrePart {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (PrePart::Num(a), PrePart::Num(b)) => a.cmp(b),
            (PrePart::Num(_), PrePart::Text(_)) => Ordering::Less,
            (PrePart::Text(_), PrePart::Num(_)) => Ordering::Greater,
            (PrePart::Text(a), PrePart::Text(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PrePart {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Prerelease {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Prerelease::Wildcard, Prerelease::Wildcard) => Ordering::Equal,
            (Prerelease::Wildcard, Prerelease::Parts(_)) => Ordering::Less,
            (Prerelease::Parts(_), Prerelease::Wildcard) => Ordering::Greater,
            (Prerelease::Parts(a), Prerelease::Parts(b)) => {
                for (x, y) in a.iter().zip(b.iter()) {
                    let ord = x.cmp(y);
                    if ord != Ordering::Equal {
                        return ord;
                    }
                }
                a.len().cmp(&b.len())
            }
        }
    }
}

impl PartialOrd for Prerelease {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Version {
    /// Parses a Stonecutter version string.
    /// Grammar: `NUM ('.' NUM)* ('-*' | ('-' META ('.' META)*)? ('+' META ('.' META)*)?)`
    pub fn parse(input: &str) -> Result<Self, String> {
        let s = input.trim();
        if s.is_empty() {
            return Err("empty version string".into());
        }

        // Split off build metadata (`+...`)
        let (before_build, build) = match s.split_once('+') {
            Some((left, right)) => {
                if right.is_empty()
                    || !right
                        .split('.')
                        .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
                {
                    return Err(format!("invalid build metadata in version `{s}`"));
                }
                (left, Some(right.to_string()))
            }
            None => (s, None),
        };

        // Split off prerelease (`-...`)
        let (core, prerelease) = match before_build.split_once('-') {
            Some((left, right)) => {
                if right == "*" {
                    if build.is_some() {
                        return Err(format!("wildcard prerelease cannot have build metadata in `{s}`"));
                    }
                    (left, Some(Prerelease::Wildcard))
                } else if right.is_empty() {
                    return Err(format!("empty prerelease in version `{s}`"));
                } else {
                    let mut parts = Vec::new();
                    for seg in right.split('.') {
                        if seg.is_empty()
                            || !seg.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                        {
                            return Err(format!("invalid prerelease segment `{seg}` in `{s}`"));
                        }
                        if let Ok(n) = seg.parse::<u64>() {
                            parts.push(PrePart::Num(n));
                        } else {
                            parts.push(PrePart::Text(seg.to_string()));
                        }
                    }
                    (left, Some(Prerelease::Parts(parts)))
                }
            }
            None => (before_build, None),
        };

        if core.is_empty() {
            return Err(format!("missing numeric components in `{s}`"));
        }

        let mut components = Vec::new();
        for part in core.split('.') {
            if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
                return Err(format!("invalid numeric component `{part}` in `{s}`"));
            }
            if part.len() > 1 && part.starts_with('0') {
                return Err(format!("leading zero in numeric component `{part}` of `{s}`"));
            }
            let n = part
                .parse::<u64>()
                .map_err(|_| format!("numeric overflow in `{part}` of `{s}`"))?;
            components.push(n);
        }

        Ok(Self { raw: s.to_string(), components, prerelease, build })
    }

    pub fn major(&self) -> u64 {
        self.components.first().copied().unwrap_or(0)
    }

    pub fn minor(&self) -> u64 {
        self.components.get(1).copied().unwrap_or(0)
    }

    /// Upper exclusive bound for caret (`^`) comparator.
    pub fn next_major_bound(&self) -> Self {
        let major = self.major();
        if major == 0 {
            Self {
                raw: format!("0.{}", self.minor() + 1),
                components: vec![0, self.minor() + 1, 0],
                prerelease: None,
                build: None,
            }
        } else {
            Self {
                raw: format!("{}.0.0", major + 1),
                components: vec![major + 1, 0, 0],
                prerelease: None,
                build: None,
            }
        }
    }

    /// Upper exclusive bound for tilde (`~`) comparator.
    pub fn next_minor_bound(&self) -> Self {
        let major = self.major();
        let minor = self.minor();
        Self {
            raw: format!("{}.{}.0", major, minor + 1),
            components: vec![major, minor + 1, 0],
            prerelease: None,
            build: None,
        }
    }
}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        let max_len = self.components.len().max(other.components.len());
        for i in 0..max_len {
            let a = self.components.get(i).copied().unwrap_or(0);
            let b = other.components.get(i).copied().unwrap_or(0);
            let ord = a.cmp(&b);
            if ord != Ordering::Equal {
                return ord;
            }
        }
        match (&self.prerelease, &other.prerelease) {
            (None, None) => Ordering::Equal,
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some(a), Some(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

/// Comparators supported by Stonecutter version predicates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Comparator {
    Equal,
    NotEqual,
    Greater,
    GreaterEqual,
    Less,
    LessEqual,
    /// `^` major-compatible range
    Major,
    /// `~` minor-compatible range
    Minor,
}

impl Comparator {
    pub fn evaluate_version(self, actual: &Version, target: &Version) -> bool {
        match self {
            Comparator::Equal => actual == target,
            Comparator::NotEqual => actual != target,
            Comparator::Greater => actual > target,
            Comparator::GreaterEqual => actual >= target,
            Comparator::Less => actual < target,
            Comparator::LessEqual => actual <= target,
            Comparator::Major => actual >= target && actual < &target.next_major_bound(),
            Comparator::Minor => actual >= target && actual < &target.next_minor_bound(),
        }
    }

    pub fn evaluate_string(self, actual: &str, target: &str) -> bool {
        match self {
            Comparator::Equal => actual == target,
            Comparator::NotEqual => actual != target,
            Comparator::Greater => actual > target,
            Comparator::GreaterEqual => actual >= target,
            Comparator::Less => actual < target,
            Comparator::LessEqual => actual <= target,
            Comparator::Major | Comparator::Minor => false,
        }
    }
}
