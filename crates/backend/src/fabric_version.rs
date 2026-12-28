//! Versions and version ranges the way Fabric Loader reads them, from its `SemanticVersionImpl` and
//! `VersionPredicateParser`.

use std::cmp::Ordering;

/// Like `1.2.3-beta.1+mc26.3`, with any number of parts. What comes after `+` doesn't count.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Semantic {
    parts: Vec<u64>,
    /// `Some("")` for `1.2.3-`, which comes before all test versions of 1.2.3.
    prerelease: Option<String>,
}

#[derive(Debug, Clone)]
pub struct FabricVersion {
    text: String,
    /// `None` if it isn't in the usual format. Then only the same text is the same version.
    semantic: Option<Semantic>,
}

/// Splits `1.2.3-beta.1+mc26.3` into `1.2.3` and `beta.1`.
fn split(text: &str) -> (&str, Option<&str>) {
    let text = text.split_once('+').map_or(text, |(version, _)| version);
    match text.split_once('-') {
        Some((parts, prerelease)) => (parts, Some(prerelease)),
        None => (text, None),
    }
}

impl Semantic {
    fn parse(text: &str) -> Option<Self> {
        let (parts, prerelease) = split(text);
        let is_allowed = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '.';
        if prerelease.is_some_and(|prerelease| !prerelease.chars().all(is_allowed)) {
            return None;
        }
        Some(Self {
            parts: parts.split('.').map(|part| part.parse().ok()).collect::<Option<_>>()?,
            prerelease: prerelease.map(str::to_string),
        })
    }

    fn part(&self, index: usize) -> u64 {
        self.parts.get(index).copied().unwrap_or(0)
    }

    fn compare(&self, other: &Self) -> Ordering {
        let count = self.parts.len().max(other.parts.len());
        (0..count)
            .map(|index| self.part(index).cmp(&other.part(index)))
            .find(|order| order.is_ne())
            .unwrap_or_else(|| match (&self.prerelease, &other.prerelease) {
                (None, None) => Ordering::Equal,
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (Some(a), Some(b)) => compare_prereleases(a, b),
            })
    }
}

fn compare_prereleases(a: &str, b: &str) -> Ordering {
    let is_number = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    let (mut a, mut b) = (a.split('.').filter(|part| !part.is_empty()), b.split('.').filter(|part| !part.is_empty()));
    loop {
        let order = match (a.next(), b.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => Ordering::Less,
            (Some(_), None) => Ordering::Greater,
            (Some(a), Some(b)) => match (is_number(a), is_number(b)) {
                (true, true) => a.len().cmp(&b.len()).then_with(|| a.cmp(b)),
                (true, false) => Ordering::Less,
                (false, true) => Ordering::Greater,
                (false, false) => a.cmp(b),
            },
        };
        if order.is_ne() {
            return order;
        }
    }
}

impl FabricVersion {
    pub fn parse(text: &str) -> Self {
        Self {
            text: text.to_string(),
            semantic: Semantic::parse(text),
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Whether it's a beta or something like that.
    pub fn is_test_version(&self) -> bool {
        self.semantic.as_ref().is_some_and(|version| version.prerelease.is_some())
    }

    /// Whether it's in one of these ranges, like `>=1.2 <2` or `1.2.x`.
    pub fn is_in<'a>(&self, mut ranges: impl Iterator<Item = &'a str>) -> bool {
        ranges.any(|range| range.split_whitespace().all(|term| self.matches(term)))
    }

    fn matches(&self, term: &str) -> bool {
        if term == "*" {
            return true;
        }
        let (mut operator, text) = [">=", "<=", ">", "<", "=", "~", "^"]
            .into_iter()
            .find_map(|operator| Some((operator, term.strip_prefix(operator)?)))
            .unwrap_or(("=", term));

        // 1.2.x is the same as ~1.2-, and 1.x is the same as ^1-.
        let (parts, _) = split(text);
        let is_wildcard = |part: &str| matches!(part, "x" | "X" | "*");
        let wanted = if parts.split('.').any(is_wildcard) {
            let known: Vec<_> = parts.split('.').take_while(|part| !is_wildcard(part)).collect();
            operator = match known.len() {
                0 => return true,
                1 => "^",
                _ => "~",
            };
            Semantic::parse(&format!("{}-", known.join(".")))
        } else {
            Semantic::parse(text)
        };
        let (Some(version), Some(wanted)) = (&self.semantic, wanted) else {
            return matches!(operator, "=" | ">=" | "<=") && self.text == text;
        };

        let order = version.compare(&wanted);
        match operator {
            ">=" => order.is_ge(),
            "<=" => order.is_le(),
            ">" => order.is_gt(),
            "<" => order.is_lt(),
            "~" => order.is_ge() && version.part(0) == wanted.part(0) && version.part(1) == wanted.part(1),
            "^" => order.is_ge() && version.part(0) == wanted.part(0),
            _ => order.is_eq(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        for (version, range, is_in) in [
            ("0.9.4+mc26.3", "*", true),
            ("0.9.4+mc26.3", "0.9.x", true),
            ("0.9.3-beta.5+mc26.3", "0.9.x", true),
            ("0.10.0", "0.9.x", false),
            ("1.9", "1.x", true),
            ("2.0", "1.x", false),
            // What comes after + doesn't count.
            ("0.9.4+mc26.3", "=0.9.4", true),
            ("0.9.4", "0.9.4+mc26.3", true),
            ("0.9.3-beta.5", "=0.9.3", false),
            ("1.11.7+mc26.3", "<=1.12.0", true),
            ("1.12.3+mc26.3", "<=1.12.0", false),
            ("1.12-beta.1", ">=1.12-", true),
            ("1.12-beta.1", ">=1.12", false),
            ("0.9.3-beta.3", ">=0.9.3- <=0.9.3", true),
            ("0.9.4", ">=0.9.3- <=0.9.3", false),
            ("0.9.2", "<=0.9.3-beta.1", true),
            ("0.9.3-beta.10", "<=0.9.3-beta.9", false),
            ("0.9.3-alpha.1", "<0.9.3-beta.1", true),
            ("26.3", "26.3.x", true),
            ("26.3.1", "~26.3", true),
            ("26.4", "~26.3", false),
            ("1.9", "^1.2", true),
            ("1.2.0", "1.2", true),
            // Not in the usual format.
            ("fda4ece2775c-12", "*", true),
            ("fda4ece2775c-12", "fda4ece2775c-12", true),
            ("fda4ece2775c-12", ">=1.0", false),
        ] {
            assert_eq!(FabricVersion::parse(version).is_in([range].into_iter()), is_in, "{version} in {range}");
        }
        // One of several ranges is enough.
        assert!(FabricVersion::parse("0.9.4").is_in(["=0.9.3", ">=0.9.4- <=0.9.4"].into_iter()));
    }
}
