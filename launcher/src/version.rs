//! Gizlet OS release versions, release channels and which release this program is.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

/// Which releases of a gizlet the device follows. Stable is the default, and
/// what every request names when it names none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    #[default]
    Stable,
    /// Development releases too: the highest version, a stable one when it is higher.
    Dev,
}

impl Channel {
    /// The channel of a release by its version: a prerelease part (after `-`, before any `+build`) is dev.
    pub fn of(version: &str) -> Channel {
        let version = version.strip_prefix('v').unwrap_or(version);
        if version.split('+').next().unwrap_or(version).contains('-') { Channel::Dev } else { Channel::Stable }
    }

    pub fn parse(text: &str) -> Option<Channel> {
        match text {
            "stable" => Some(Channel::Stable),
            "dev" => Some(Channel::Dev),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Channel::Stable => "stable",
            Channel::Dev => "dev",
        }
    }

    /// The query parameter that asks for it; none for stable, as before channels.
    pub(crate) fn query(self) -> &'static str {
        match self {
            Channel::Stable => "",
            Channel::Dev => "&channel=dev",
        }
    }
}

impl std::fmt::Display for Channel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A channel another launcher may name in a way this one does not know reads as stable,
/// so the file it is in still reads.
impl<'de> Deserialize<'de> for Channel {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(value.as_str().and_then(Channel::parse).unwrap_or_default())
    }
}

/// A Gizlet OS release: `MAJOR.MINOR.PATCH`, or `MAJOR.MINOR.PATCH-dev.N` from the dev
/// channel, which ranks below the release it leads to and above the one before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    core: [u32; 3],
    dev: Option<u32>,
}

impl Version {
    pub fn channel(self) -> Channel {
        if self.dev.is_some() { Channel::Dev } else { Channel::Stable }
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // A release ranks above its development builds: None above every Some.
        self.core.cmp(&other.core).then_with(|| match (self.dev, other.dev) {
            (None, None) => std::cmp::Ordering::Equal,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (Some(_), None) => std::cmp::Ordering::Less,
            (Some(a), Some(b)) => a.cmp(&b),
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// A number as release versions write it: 1 to 9 digits, no leading zero.
pub fn number(field: &str) -> Option<u32> {
    if field.is_empty() || field.len() > 9 || (field.len() > 1 && field.starts_with('0')) || !field.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    field.parse().ok()
}

pub fn version(text: &str) -> Option<Version> {
    let (core, dev) = match text.split_once('-') {
        Some((core, build)) => (core, Some(number(build.strip_prefix("dev.")?)?)),
        None => (text, None),
    };
    let mut fields = core.split('.');
    let mut parts = [0; 3];
    for part in &mut parts {
        *part = number(fields.next()?)?;
    }
    fields.next().is_none().then_some(Version { core: parts, dev })
}

pub fn factory_version() -> Option<&'static str> {
    option_env!("GIZLET_RELEASE_VERSION").filter(|text| version(text).is_some())
}

pub fn tag_from_version(release: &str) -> Option<String> {
    version(release).map(|_| format!("v{release}"))
}

pub fn launcher_bundle_version(root: &Path) -> Option<String> {
    let manifest = fs::read_to_string(root.join("manifest")).ok()?;
    let mut fields = manifest.split_whitespace();
    if fields.next()? != "gizlet-launcher-2" {
        return None;
    }
    let release = fields.next()?;
    version(release).map(|_| release.to_owned())
}

pub fn launcher_release_tag() -> Option<String> {
    let bundle_version = |exe: &Path| {
        let exe = exe.canonicalize().ok()?;
        launcher_bundle_version(exe.parent()?.parent()?)
    };
    std::env::args_os().next()
        .and_then(|exe| bundle_version(Path::new(&exe)))
        .or_else(|| std::env::current_exe().ok().and_then(|exe| bundle_version(&exe)))
        .and_then(|release| tag_from_version(&release))
        .or_else(|| factory_version().and_then(tag_from_version))
}
