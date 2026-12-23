use std::collections::BTreeMap;
use std::fmt;

use compact_str::CompactString;
use rkyv::{Archive, Deserialize as RkyvDeserialize, Serialize as RkyvSerialize};
use serde::{Deserialize, Serialize};

use crate::bytes::ByteSize;

/// Supported package manager backends.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    Archive,
    RkyvSerialize,
    RkyvDeserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum BackendId {
    Arch,
    Aur,
    Apt,
    Dnf,
    Flatpak,
    Snap,
    Zypper,
    Apk,
}

impl BackendId {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Arch => "pacman",
            Self::Aur => "aur",
            Self::Apt => "apt",
            Self::Dnf => "dnf",
            Self::Flatpak => "flatpak",
            Self::Snap => "snap",
            Self::Zypper => "zypper",
            Self::Apk => "apk",
        }
    }

    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Arch => "pacman (Arch)",
            Self::Aur => "AUR",
            Self::Apt => "apt (Debian/Ubuntu)",
            Self::Dnf => "dnf (Fedora)",
            Self::Flatpak => "Flatpak",
            Self::Snap => "Snap",
            Self::Zypper => "zypper (openSUSE)",
            Self::Apk => "apk (Alpine)",
        }
    }
}

impl fmt::Display for BackendId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Installation scope (distinguishes system vs per-user scopes such as Flatpak).
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    Archive,
    RkyvSerialize,
    RkyvDeserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum PkgScope {
    #[default]
    System,
    User,
}

/// Canonical package identity: `(backend, repo, scope, name)` (Brief §6.2).
/// Never collapse same-named packages from different repos or scopes.
#[derive(
    Debug,
    Clone,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    Archive,
    RkyvSerialize,
    RkyvDeserialize,
)]
pub struct PkgKey {
    pub backend: BackendId,
    pub repo: CompactString,
    pub scope: PkgScope,
    pub name: CompactString,
}

impl PkgKey {
    #[must_use]
    pub fn new(
        backend: BackendId,
        repo: impl Into<CompactString>,
        scope: PkgScope,
        name: impl Into<CompactString>,
    ) -> Self {
        Self {
            backend,
            repo: repo.into(),
            scope,
            name: name.into(),
        }
    }
}

impl fmt::Display for PkgKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.scope {
            PkgScope::System => write!(f, "{}:{}/{}", self.backend, self.repo, self.name),
            PkgScope::User => write!(f, "{}:{}/{}:user", self.backend, self.repo, self.name),
        }
    }
}

/// Dense index into the single-owner `Catalog` slice.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    Archive,
    RkyvSerialize,
    RkyvDeserialize,
)]
pub struct PkgId(pub u32);

/// Explicit transaction operation type (fixes v1 string-prefix mismatches, `F-03` / `RT-26`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TxOp {
    Install,
    Upgrade,
    Downgrade,
    Reinstall,
    Remove,
    Purge,
}

/// Pure backend-agnostic request to dry-run plan a transaction (`Brief §6.2 #5`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TxRequest {
    pub install: Vec<PkgKey>,
    pub remove: Vec<PkgKey>,
    pub upgrade: bool,
}

/// Dry-run transaction summary computed before executing any package mutation (`Brief §6.2 #5`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TxPlan {
    pub explicit_targets: Vec<PkgKey>,
    pub to_install: Vec<PkgKey>,
    pub to_upgrade: Vec<PkgKey>,
    pub to_remove: Vec<PkgKey>,
    pub download_size: Option<ByteSize>,
    pub installed_size_delta: Option<i64>,
    pub warnings: Vec<String>,
    pub conflicts: Vec<String>,
}

/// Typed applied change emitted by `rig-exec` / `rig-backends` and consumed directly by UI/history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedChange {
    pub op: TxOp,
    pub key: PkgKey,
    pub old_ver: Option<CompactString>,
    pub new_ver: Option<CompactString>,
}

/// Honest validation outcome (fixes v1 hardcoded `Validated: true`, `F-21` / `RT-31`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ValidationStatus {
    Verified { checker: CompactString },
    Unverified { reason: CompactString },
}

/// Compact package metadata stored once in the single-owner `Catalog`.
#[derive(
    Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Archive, RkyvSerialize, RkyvDeserialize,
)]
pub struct Package {
    pub key: PkgKey,
    pub version: CompactString,
    pub installed_version: Option<CompactString>,
    pub desc: CompactString,
    pub installed_size: Option<ByteSize>,
    pub download_size: Option<ByteSize>,
    pub installed: bool,
    pub explicit: bool,
    pub orphan: bool,
    pub foreign: bool,
    pub has_update: bool,
}

/// Authoritative installed state entry from `pacman -Q` / `dpkg-query` / `rpm`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledEntry {
    pub key: PkgKey,
    pub version: CompactString,
    pub explicit: bool,
    pub orphan: bool,
    pub foreign: bool,
    pub installed_size: Option<ByteSize>,
}

/// Precomputed per-repo summary for header chips and fast filtering.
#[derive(
    Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Archive, RkyvSerialize, RkyvDeserialize,
)]
pub struct RepoSummary {
    pub backend: BackendId,
    pub repo: CompactString,
    pub count: usize,
}

/// Detailed metadata loaded lazily for the selected package.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PkgDetail {
    pub description: Option<CompactString>,
    pub maintainer: Option<CompactString>,
    pub license: Option<CompactString>,
    pub url: Option<CompactString>,
    pub architecture: Option<CompactString>,
    pub build_date: Option<CompactString>,
    pub install_date: Option<CompactString>,
    pub install_reason: Option<CompactString>,
    pub validated_by: Option<CompactString>,
    pub groups: Vec<CompactString>,
    pub provides: Vec<CompactString>,
    pub depends: Vec<CompactString>,
    pub optional_deps: Vec<CompactString>,
    pub required_by: Vec<CompactString>,
    pub conflicts: Vec<CompactString>,
    pub replaces: Vec<CompactString>,
    pub installed_size: Option<ByteSize>,
    pub download_size: Option<ByteSize>,
}

/// Single-owner catalog snapshot shared across search and UI.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    Archive,
    RkyvSerialize,
    RkyvDeserialize,
)]
pub struct Catalog {
    pub distro_id: CompactString,
    pub packages: Vec<Package>,
    pub repo_counts: Vec<RepoSummary>,
}

impl Catalog {
    #[must_use]
    pub fn get(&self, id: PkgId) -> Option<&Package> {
        self.packages.get(id.0 as usize)
    }

    /// Recomputes pre-aggregated repo counts once per catalog snapshot.
    pub fn recompute_repo_counts(&mut self) {
        let mut counts: BTreeMap<(BackendId, CompactString), usize> = BTreeMap::new();
        for pkg in &self.packages {
            *counts
                .entry((pkg.key.backend, pkg.key.repo.clone()))
                .or_insert(0) += 1;
        }
        self.repo_counts = counts
            .into_iter()
            .map(|((backend, repo), count)| RepoSummary {
                backend,
                repo,
                count,
            })
            .collect();
    }
}

/// Single canonical reconciliation implementation shared across backends, CLI, and TUI (`F-23`).
pub fn reconcile_installed(catalog: &mut Catalog, installed: &[InstalledEntry]) {
    let mut by_key: BTreeMap<(BackendId, &str, PkgScope, &str), &InstalledEntry> = BTreeMap::new();
    for entry in installed {
        by_key.insert(
            (
                entry.key.backend,
                entry.key.repo.as_str(),
                entry.key.scope,
                entry.key.name.as_str(),
            ),
            entry,
        );
    }

    for pkg in &mut catalog.packages {
        let lookup = (
            pkg.key.backend,
            pkg.key.repo.as_str(),
            pkg.key.scope,
            pkg.key.name.as_str(),
        );
        if let Some(entry) = by_key.get(&lookup) {
            pkg.installed = true;
            pkg.installed_version = Some(entry.version.clone());
            pkg.explicit = entry.explicit;
            pkg.orphan = entry.orphan;
            pkg.foreign = entry.foreign;
            if entry.installed_size.is_some() {
                pkg.installed_size = entry.installed_size;
            }
            if entry.version == pkg.version {
                pkg.has_update = false;
            }
        } else {
            pkg.installed = false;
            pkg.installed_version = None;
            pkg.explicit = false;
            pkg.orphan = false;
            pkg.foreign = false;
            pkg.has_update = false;
        }
    }
}

/// Read-only lock inspection status reported before transactions or on failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockStatus {
    Unlocked,
    Locked {
        path: CompactString,
        holder_pid: Option<u32>,
        holder_cmd: Option<CompactString>,
        possibly_stale: bool,
    },
    /// Lock state could not be verified (e.g., `EACCES`/`EPERM` or unexpected I/O error).
    Unknown {
        path: CompactString,
        reason: CompactString,
    },
}

/// Structured user-facing error with cause, output tail, and actionable next step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserError {
    pub what_failed: String,
    pub cause: Option<String>,
    pub tail_lines: Vec<String>,
    pub next_step: String,
}

impl UserError {
    #[must_use]
    pub fn new(what_failed: impl Into<String>, next_step: impl Into<String>) -> Self {
        Self {
            what_failed: what_failed.into(),
            cause: None,
            tail_lines: Vec::new(),
            next_step: next_step.into(),
        }
    }

    #[must_use]
    pub fn with_cause(mut self, cause: impl Into<String>) -> Self {
        self.cause = Some(cause.into());
        self
    }

    #[must_use]
    pub fn with_tail(mut self, tail_lines: Vec<String>) -> Self {
        self.tail_lines = tail_lines;
        self
    }
}

impl fmt::Display for UserError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.what_failed)?;
        if let Some(cause) = &self.cause {
            write!(f, " ({cause})")?;
        }
        write!(f, " — Next: {}", self.next_step)
    }
}

impl std::error::Error for UserError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconcile_installed_clears_all_installed_derived_flags_when_absent() {
        let kept_key = PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "ripgrep");
        let removed_key = PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "oldpkg");
        let mut catalog = Catalog {
            distro_id: "arch".into(),
            packages: vec![
                Package {
                    key: kept_key.clone(),
                    version: "2.0".into(),
                    installed_version: Some("1.0".into()),
                    desc: "fast grep".into(),
                    installed_size: Some(ByteSize(1024)),
                    download_size: Some(ByteSize(512)),
                    installed: true,
                    explicit: true,
                    orphan: false,
                    foreign: true,
                    has_update: true,
                },
                Package {
                    key: removed_key,
                    version: "3.0".into(),
                    installed_version: Some("2.0".into()),
                    desc: "gone".into(),
                    installed_size: Some(ByteSize(2048)),
                    download_size: None,
                    installed: true,
                    explicit: true,
                    orphan: true,
                    foreign: true,
                    has_update: true,
                },
            ],
            repo_counts: Vec::new(),
        };

        reconcile_installed(
            &mut catalog,
            &[InstalledEntry {
                key: kept_key,
                version: "1.1".into(),
                explicit: false,
                orphan: true,
                foreign: false,
                installed_size: Some(ByteSize(4096)),
            }],
        );

        let kept = &catalog.packages[0];
        assert!(kept.installed);
        assert_eq!(kept.installed_version.as_deref(), Some("1.1"));
        assert!(!kept.explicit);
        assert!(kept.orphan);
        assert!(!kept.foreign);
        assert!(kept.has_update);
        assert_eq!(kept.installed_size, Some(ByteSize(4096)));

        let removed = &catalog.packages[1];
        assert!(!removed.installed);
        assert_eq!(removed.installed_version, None);
        assert!(!removed.explicit);
        assert!(!removed.orphan);
        assert!(!removed.foreign);
        assert!(!removed.has_update);
    }

    #[test]
    fn pkg_key_display_distinguishes_user_scope_without_changing_system_format() {
        let sys = PkgKey::new(BackendId::Flatpak, "flathub", PkgScope::System, "org.app");
        let usr = PkgKey::new(BackendId::Flatpak, "flathub", PkgScope::User, "org.app");
        assert_eq!(sys.to_string(), "flatpak:flathub/org.app");
        assert_eq!(usr.to_string(), "flatpak:flathub/org.app:user");
        assert_ne!(sys.to_string(), usr.to_string());
    }

    #[test]
    fn reconcile_installed_clears_has_update_at_matching_version_and_preserves_size_when_none() {
        let key = PkgKey::new(BackendId::Arch, "core", PkgScope::System, "bash");
        let mut catalog = Catalog {
            distro_id: "arch".into(),
            packages: vec![Package {
                key: key.clone(),
                version: "5.2.0-1".into(),
                installed_version: Some("5.1.0-1".into()),
                desc: "shell".into(),
                installed_size: Some(ByteSize(8192)),
                download_size: Some(ByteSize(2048)),
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: true,
            }],
            repo_counts: Vec::new(),
        };

        reconcile_installed(
            &mut catalog,
            &[InstalledEntry {
                key,
                version: "5.2.0-1".into(),
                explicit: true,
                orphan: false,
                foreign: false,
                // Arch omits installed_size when expac is absent/unavailable; must not wipe sync size.
                installed_size: None,
            }],
        );

        let pkg = &catalog.packages[0];
        assert!(!pkg.has_update);
        assert_eq!(pkg.installed_size, Some(ByteSize(8192)));
    }
}
