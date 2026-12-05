use std::cmp::Ordering;

use crate::http;
use crate::json::{self, Json};

const OWNER: &str = "vornixbit";
const REPO: &str = "CPU-TurboBoost-Toggle";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Available,
    UpToDate,
    NoReleases,
    Failed,
}

#[derive(Clone, Debug)]
pub struct CheckResult {
    pub status: Status,
    pub tag: String,
    pub url: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub build: u32,
    pub revision: u32,
}

impl Version {
    pub fn parse_tag(tag: &str) -> Option<Self> {
        let tag = tag.trim();
        if tag.is_empty() {
            return None;
        }
        let tag = tag
            .strip_prefix('v')
            .or_else(|| tag.strip_prefix('V'))
            .unwrap_or(tag);
        let core = tag.split(['-', '+']).next()?.trim();
        if core.is_empty() {
            return None;
        }
        let mut parts = core.split('.');
        let mut values = [0u32; 4];
        let mut count = 0;
        for part in parts.by_ref() {
            if count == 4 || part.is_empty() || !part.chars().all(|ch| ch.is_ascii_digit()) {
                return None;
            }
            values[count] = part.parse().ok()?;
            count += 1;
        }
        if count == 0 || parts.next().is_some() {
            return None;
        }
        Some(Self {
            major: values[0],
            minor: values[1],
            build: values[2],
            revision: values[3],
        })
    }

    pub fn current() -> Self {
        Self::parse_tag(env!("TT_VERSION")).unwrap_or(Self {
            major: 2,
            minor: 0,
            build: 0,
            revision: 0,
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.build, self.revision).cmp(&(
            other.major,
            other.minor,
            other.build,
            other.revision,
        ))
    }
}

pub fn check() -> CheckResult {
    let fallback_url = format!("https://github.com/{OWNER}/{REPO}/releases");
    let path = format!("/repos/{OWNER}/{REPO}/releases/latest");
    let user_agent = format!("TurboToggle/{}", env!("TT_VERSION"));
    let Some((status, body)) = http::get(
        "api.github.com",
        &path,
        &user_agent,
        "application/vnd.github+json",
    ) else {
        return CheckResult {
            status: Status::Failed,
            tag: String::new(),
            url: String::new(),
        };
    };
    if status == 404 {
        return CheckResult {
            status: Status::NoReleases,
            tag: String::new(),
            url: String::new(),
        };
    }
    if status != 200 {
        return CheckResult {
            status: Status::Failed,
            tag: String::new(),
            url: String::new(),
        };
    }
    let Some(text) = String::from_utf8(body).ok() else {
        return CheckResult {
            status: Status::Failed,
            tag: String::new(),
            url: fallback_url,
        };
    };
    let Some(value) = json::parse(&text) else {
        return CheckResult {
            status: Status::Failed,
            tag: String::new(),
            url: fallback_url,
        };
    };
    let tag = value
        .get("tag_name")
        .and_then(Json::as_str)
        .unwrap_or("")
        .to_owned();
    let mut url = value
        .get("html_url")
        .and_then(Json::as_str)
        .unwrap_or("")
        .to_owned();
    if !is_github_https(&url) {
        url = fallback_url;
    }
    let Some(latest) = Version::parse_tag(&tag) else {
        return CheckResult {
            status: Status::Failed,
            tag: String::new(),
            url,
        };
    };
    CheckResult {
        status: if latest > Version::current() {
            Status::Available
        } else {
            Status::UpToDate
        },
        tag,
        url,
    }
}

fn is_github_https(url: &str) -> bool {
    let url = url.trim();
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or("");
    host.eq_ignore_ascii_case("github.com")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_release_tags() {
        assert_eq!(
            Version::parse_tag("v1.2.3"),
            Some(Version {
                major: 1,
                minor: 2,
                build: 3,
                revision: 0
            })
        );
        assert_eq!(
            Version::parse_tag("V1.2"),
            Some(Version {
                major: 1,
                minor: 2,
                build: 0,
                revision: 0
            })
        );
        assert_eq!(
            Version::parse_tag(" 1.0 "),
            Some(Version {
                major: 1,
                minor: 0,
                build: 0,
                revision: 0
            })
        );
        assert_eq!(
            Version::parse_tag("2"),
            Some(Version {
                major: 2,
                minor: 0,
                build: 0,
                revision: 0
            })
        );
        assert_eq!(
            Version::parse_tag("v1.2.3-beta.1"),
            Some(Version {
                major: 1,
                minor: 2,
                build: 3,
                revision: 0
            })
        );
        assert_eq!(
            Version::parse_tag("1.2.3+45"),
            Some(Version {
                major: 1,
                minor: 2,
                build: 3,
                revision: 0
            })
        );
    }

    #[test]
    fn versions_compare_numerically() {
        let older = Version::parse_tag("v1.9.9").unwrap();
        let newer = Version::parse_tag("v1.10.0").unwrap();
        let revision = Version::parse_tag("v1.10.0.1").unwrap();
        assert!(older < newer);
        assert!(newer < revision);
        assert_eq!(newer, Version::parse_tag("1.10.0").unwrap());
    }

    #[test]
    fn rejects_bad_tags() {
        for tag in [
            None,
            Some(""),
            Some("   "),
            Some("v"),
            Some("abc"),
            Some("1.x"),
            Some("1.2.3.4.5"),
            Some("-1.0"),
            Some("v1..2"),
        ] {
            assert!(
                tag.and_then(Version::parse_tag).is_none(),
                "accepted {tag:?}"
            );
        }
    }
}
