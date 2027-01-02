use crate::BackendId;

pub const FLATHUB_REPO_URL: &str = "https://dl.flathub.org/repo/flathub.flatpakrepo";

/// Host repository capabilities passed into `rig-tui` without exposing OS I/O.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostRepoCaps {
    pub primary: Option<BackendId>,
    pub is_dnf5: bool,
    pub has_flatpak: bool,
}

/// Which source catalog benefits from a refresh after adding a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepoRefreshTarget {
    BaseCatalog,
    Flatpak,
}

/// Validated, structured custom repository specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustomRepoSpec {
    FlatpakRemote { name: String, url: String },
    Copr { slug: String },
    AptPpa { ppa: String },
    RepoFileUrl { url: String },
    ZypperUrl { url: String, alias: String },
}

/// Exact package-manager-native command built from a validated [`CustomRepoSpec`].
/// Never uses `sh -c` or pipes remote content to a shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedRepoCommand {
    pub program: String,
    pub args: Vec<String>,
    pub needs_root: bool,
    pub summary: String,
    pub refresh_target: RepoRefreshTarget,
}

impl PlannedRepoCommand {
    /// Human-readable command preview shown before execution.
    #[must_use]
    pub fn display_line(&self) -> String {
        let mut parts = Vec::with_capacity(self.args.len() + 1);
        parts.push(self.program.as_str());
        for arg in &self.args {
            parts.push(arg.as_str());
        }
        parts.join(" ")
    }
}

fn has_forbidden_chars(s: &str) -> bool {
    s.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                ';' | '|' | '&' | '$' | '`' | '>' | '<' | '(' | ')' | '{' | '}' | '\'' | '"' | '\\'
            )
    })
}

fn is_valid_ident(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn is_valid_copr_owner(s: &str) -> bool {
    let body = s.strip_prefix('@').unwrap_or(s);
    is_valid_ident(body)
}

fn is_valid_ppa_segment(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+'))
}

fn validate_https_url(raw: &str) -> Result<String, String> {
    if raw.starts_with("http://") {
        return Err("Only https:// repository URLs are accepted for safety.".to_owned());
    }
    if !raw.starts_with("https://") {
        return Err("Expected an https:// URL.".to_owned());
    }
    if raw.chars().any(char::is_whitespace) || has_forbidden_chars(raw) {
        return Err("URL contains whitespace or unsafe characters.".to_owned());
    }
    let after_scheme = &raw["https://".len()..];
    let host = after_scheme.split('/').next().unwrap_or("");
    if host.is_empty() || host.starts_with('.') || host.contains("..") {
        return Err("URL is missing a valid hostname.".to_owned());
    }
    Ok(raw.to_owned())
}

fn derive_name_from_url(url: &str, strip_ext: &str) -> Option<String> {
    let path = url.split('?').next().unwrap_or(url);
    let last = path.trim_end_matches('/').rsplit('/').next()?;
    let stem = if !strip_ext.is_empty() {
        last.strip_suffix(strip_ext).unwrap_or(last)
    } else {
        last
    };
    let clean: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = clean.trim_matches(['-', '.']);
    if is_valid_ident(trimmed) {
        Some(trimmed.to_ascii_lowercase())
    } else {
        None
    }
}

fn parse_copr_slug(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let mut parts = trimmed.split('/');
    let (Some(owner), Some(project), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err("Expected COPR format: copr:owner/project".to_owned());
    };
    if !is_valid_copr_owner(owner) || !is_valid_ident(project) {
        return Err(
            "Invalid COPR owner or project name (use letters, digits, -, _, .).".to_owned(),
        );
    }
    Ok(format!("{owner}/{project}"))
}

fn parse_flatpak_url_spec(name_opt: Option<&str>, url_raw: &str) -> Result<CustomRepoSpec, String> {
    let url = validate_https_url(url_raw)?;
    let name = match name_opt {
        Some(n) => {
            if !is_valid_ident(n) {
                return Err(format!("Invalid Flatpak remote name '{n}'."));
            }
            n.to_owned()
        }
        None => derive_name_from_url(&url, ".flatpakrepo")
            .ok_or_else(|| "Could not derive remote name from URL; use: <name> <url>".to_owned())?,
    };
    Ok(CustomRepoSpec::FlatpakRemote { name, url })
}

/// Parses a user-entered custom repository string into a validated [`CustomRepoSpec`].
pub fn parse_custom_repo_spec(raw: &str, caps: &HostRepoCaps) -> Result<CustomRepoSpec, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(
            "Paste a repo URL, copr:owner/project, ppa:owner/name, or 'flathub'.".to_owned(),
        );
    }
    if has_forbidden_chars(trimmed) {
        return Err("Input contains control or shell metacharacters.".to_owned());
    }

    // Exact shorthand for Flathub.
    if trimmed.eq_ignore_ascii_case("flathub") {
        return Ok(CustomRepoSpec::FlatpakRemote {
            name: "flathub".to_owned(),
            url: FLATHUB_REPO_URL.to_owned(),
        });
    }

    // Optional `<name> <url>` pair (for Flatpak or Zypper).
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.len() > 2 {
        return Err("Too many tokens; pass a single spec/URL or '<name> <url>'.".to_owned());
    }
    if tokens.len() == 2 {
        let (first, second) = (tokens[0], tokens[1]);
        if second.starts_with("https://") || second.starts_with("http://") {
            let path = second.split('?').next().unwrap_or(second);
            if path.ends_with(".flatpakrepo") {
                return parse_flatpak_url_spec(Some(first), second);
            }
            if caps.primary == Some(BackendId::Zypper) {
                let url = validate_https_url(second)?;
                if !is_valid_ident(first) {
                    return Err(format!("Invalid repository alias '{first}'."));
                }
                return Ok(CustomRepoSpec::ZypperUrl {
                    url,
                    alias: first.to_owned(),
                });
            }
            return Err(
                "Named URL format '<name> <url>' is only supported for .flatpakrepo remotes (or zypper repos).".to_owned(),
            );
        }
        return Err("Expected '<name> https://...' when passing two values.".to_owned());
    }

    let single = tokens[0];

    // Ubuntu / Debian PPA.
    if let Some(rest) = single.strip_prefix("ppa:") {
        let mut parts = rest.split('/');
        let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
            return Err("Expected PPA format: ppa:owner/name".to_owned());
        };
        if !is_valid_ppa_segment(owner) || !is_valid_ppa_segment(name) {
            return Err("Invalid PPA owner or name.".to_owned());
        }
        return Ok(CustomRepoSpec::AptPpa {
            ppa: format!("ppa:{owner}/{name}"),
        });
    }

    // Fedora COPR (`copr:owner/project` or COPR web URL).
    if let Some(rest) = single
        .strip_prefix("copr:")
        .or_else(|| single.strip_prefix("COPR:"))
    {
        return Ok(CustomRepoSpec::Copr {
            slug: parse_copr_slug(rest)?,
        });
    }
    if let Some(rest) = single.strip_prefix("https://copr.fedorainfracloud.org/coprs/") {
        let slug_part = rest.split('?').next().unwrap_or(rest).trim_end_matches('/');
        return Ok(CustomRepoSpec::Copr {
            slug: parse_copr_slug(slug_part)?,
        });
    }

    // Bare `https://` URL.
    if single.starts_with("https://") || single.starts_with("http://") {
        let url = validate_https_url(single)?;
        let path = url.split('?').next().unwrap_or(&url);
        if path.ends_with(".flatpakrepo") {
            return parse_flatpak_url_spec(None, &url);
        }
        if path.ends_with(".repo") {
            return Ok(CustomRepoSpec::RepoFileUrl { url });
        }
        if caps.primary == Some(BackendId::Zypper) {
            let alias = derive_name_from_url(&url, "")
                .ok_or_else(|| "Could not derive alias from URL; use: <alias> <url>".to_owned())?;
            return Ok(CustomRepoSpec::ZypperUrl { url, alias });
        }
        return match caps.primary {
            Some(BackendId::Apt) => Err(
                "Raw URLs are not executed on APT without GPG setup. Use ppa:owner/name or a .flatpakrepo URL."
                    .to_owned(),
            ),
            Some(BackendId::Arch) => Err(
                "pacman repos are configured in /etc/pacman.conf. Paste 'flathub' or a .flatpakrepo URL here."
                    .to_owned(),
            ),
            Some(BackendId::Apk) => Err(
                "Alpine repos are configured in /etc/apk/repositories. Paste 'flathub' or a .flatpakrepo URL here."
                    .to_owned(),
            ),
            _ => Err(
                "Unsupported URL type. Paste a .flatpakrepo URL, .repo URL, copr:owner/project, or ppa:owner/name."
                    .to_owned(),
            ),
        };
    }

    // Bare `owner/project` shorthand on DNF hosts (COPR).
    if caps.primary == Some(BackendId::Dnf) && single.contains('/') {
        return Ok(CustomRepoSpec::Copr {
            slug: parse_copr_slug(single)?,
        });
    }

    Err(match caps.primary {
        Some(BackendId::Dnf) => {
            "Use copr:owner/project, a COPR URL, https://.../*.repo, or 'flathub'.".to_owned()
        }
        Some(BackendId::Apt) => {
            "Use ppa:owner/name, 'flathub', or https://.../*.flatpakrepo.".to_owned()
        }
        Some(BackendId::Zypper) => {
            "Use https://.../*.repo, '<alias> https://...', or 'flathub'.".to_owned()
        }
        Some(BackendId::Arch) => {
            "Use 'flathub' or https://.../*.flatpakrepo (pacman repos live in /etc/pacman.conf)."
                .to_owned()
        }
        Some(BackendId::Apk) => {
            "Use 'flathub' or https://.../*.flatpakrepo (APK repos live in /etc/apk/repositories)."
                .to_owned()
        }
        _ => "Use 'flathub', https://.../*.flatpakrepo, copr:owner/project, or ppa:owner/name."
            .to_owned(),
    })
}

/// Validates `raw` against the host's detected backends and returns the exact command to run.
pub fn plan_add_repo(raw: &str, caps: &HostRepoCaps) -> Result<PlannedRepoCommand, String> {
    let spec = parse_custom_repo_spec(raw, caps)?;
    match spec {
        CustomRepoSpec::FlatpakRemote { name, url } => {
            if !caps.has_flatpak {
                return Err("Flatpak is not installed on this system.".to_owned());
            }
            Ok(PlannedRepoCommand {
                program: "flatpak".to_owned(),
                args: vec![
                    "remote-add".to_owned(),
                    "--if-not-exists".to_owned(),
                    "--user".to_owned(),
                    name.clone(),
                    url,
                ],
                needs_root: false,
                summary: format!("Add user Flatpak remote '{name}' (no root required)"),
                refresh_target: RepoRefreshTarget::Flatpak,
            })
        }
        CustomRepoSpec::Copr { slug } => {
            if caps.primary != Some(BackendId::Dnf) {
                return Err(
                    "COPR repositories are only supported on Fedora / DNF systems.".to_owned(),
                );
            }
            let prog = if caps.is_dnf5 { "dnf5" } else { "dnf" };
            Ok(PlannedRepoCommand {
                program: prog.to_owned(),
                args: vec![
                    "copr".to_owned(),
                    "enable".to_owned(),
                    "-y".to_owned(),
                    slug.clone(),
                ],
                needs_root: true,
                summary: format!("Enable COPR repository '{slug}'"),
                refresh_target: RepoRefreshTarget::BaseCatalog,
            })
        }
        CustomRepoSpec::AptPpa { ppa } => {
            if caps.primary != Some(BackendId::Apt) {
                return Err("APT PPAs are only supported on Debian / Ubuntu systems.".to_owned());
            }
            Ok(PlannedRepoCommand {
                program: "add-apt-repository".to_owned(),
                args: vec!["-y".to_owned(), ppa.clone()],
                needs_root: true,
                summary: format!("Add PPA '{ppa}'"),
                refresh_target: RepoRefreshTarget::BaseCatalog,
            })
        }
        CustomRepoSpec::RepoFileUrl { url } => match caps.primary {
            Some(BackendId::Dnf) => {
                if caps.is_dnf5 {
                    Ok(PlannedRepoCommand {
                        program: "dnf5".to_owned(),
                        args: vec![
                            "config-manager".to_owned(),
                            "addrepo".to_owned(),
                            format!("--from-repofile={url}"),
                        ],
                        needs_root: true,
                        summary: "Add DNF5 .repo file".to_owned(),
                        refresh_target: RepoRefreshTarget::BaseCatalog,
                    })
                } else {
                    Ok(PlannedRepoCommand {
                        program: "dnf".to_owned(),
                        args: vec!["config-manager".to_owned(), "--add-repo".to_owned(), url],
                        needs_root: true,
                        summary: "Add DNF4 .repo file".to_owned(),
                        refresh_target: RepoRefreshTarget::BaseCatalog,
                    })
                }
            }
            Some(BackendId::Zypper) => Ok(PlannedRepoCommand {
                program: "zypper".to_owned(),
                args: vec!["addrepo".to_owned(), "--refresh".to_owned(), url],
                needs_root: true,
                summary: "Add Zypper .repo file".to_owned(),
                refresh_target: RepoRefreshTarget::BaseCatalog,
            }),
            _ => Err(".repo URLs are only supported on DNF or Zypper systems.".to_owned()),
        },
        CustomRepoSpec::ZypperUrl { url, alias } => {
            if caps.primary != Some(BackendId::Zypper) {
                return Err("Generic repo URLs are only supported on Zypper systems.".to_owned());
            }
            Ok(PlannedRepoCommand {
                program: "zypper".to_owned(),
                args: vec![
                    "addrepo".to_owned(),
                    "--refresh".to_owned(),
                    url,
                    alias.clone(),
                ],
                needs_root: true,
                summary: format!("Add Zypper repository '{alias}'"),
                refresh_target: RepoRefreshTarget::BaseCatalog,
            })
        }
    }
}

/// Returns concise, distro-accurate examples for the Add Repository modal.
#[must_use]
pub fn repo_examples_for(caps: &HostRepoCaps) -> Vec<&'static str> {
    let mut out = Vec::new();
    match caps.primary {
        Some(BackendId::Dnf) => {
            out.push("copr:owner/project   (or COPR URL)");
            out.push("https://example.com/tool.repo");
        }
        Some(BackendId::Apt) => {
            out.push("ppa:owner/name");
        }
        Some(BackendId::Zypper) => {
            out.push("https://example.com/tool.repo");
            out.push("myrepo https://example.com/repo/");
        }
        Some(BackendId::Arch) => {
            out.push("pacman repos live in /etc/pacman.conf");
        }
        Some(BackendId::Apk) => {
            out.push("APK repos live in /etc/apk/repositories");
        }
        _ => {}
    }
    if caps.has_flatpak {
        out.push("flathub");
        out.push("https://example.com/app.flatpakrepo");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_flatpak_flathub_and_named_remote_without_root() {
        let caps = HostRepoCaps {
            primary: Some(BackendId::Apt),
            is_dnf5: false,
            has_flatpak: true,
        };
        let cmd = plan_add_repo("flathub", &caps).unwrap();
        assert_eq!(cmd.program, "flatpak");
        assert!(!cmd.needs_root);
        assert_eq!(
            cmd.args,
            vec![
                "remote-add",
                "--if-not-exists",
                "--user",
                "flathub",
                FLATHUB_REPO_URL
            ]
        );
        assert_eq!(cmd.refresh_target, RepoRefreshTarget::Flatpak);

        let named = plan_add_repo(
            "gnome https://nightly.gnome.org/gnome-nightly.flatpakrepo",
            &caps,
        )
        .unwrap();
        assert_eq!(named.args[3], "gnome");
        assert_eq!(
            named.args[4],
            "https://nightly.gnome.org/gnome-nightly.flatpakrepo"
        );
    }

    #[test]
    fn plans_dnf5_vs_dnf4_copr_and_repo_urls() {
        let dnf5 = HostRepoCaps {
            primary: Some(BackendId::Dnf),
            is_dnf5: true,
            has_flatpak: false,
        };
        let copr = plan_add_repo("copr:@neurofedora/neurofedora-extra", &dnf5).unwrap();
        assert_eq!(copr.program, "dnf5");
        assert!(copr.needs_root);
        assert_eq!(
            copr.args,
            vec!["copr", "enable", "-y", "@neurofedora/neurofedora-extra"]
        );

        let copr_url = plan_add_repo(
            "https://copr.fedorainfracloud.org/coprs/atim/starship/",
            &dnf5,
        )
        .unwrap();
        assert_eq!(copr_url.args[3], "atim/starship");

        let bare = plan_add_repo("atim/starship", &dnf5).unwrap();
        assert_eq!(bare.args[3], "atim/starship");

        let repo5 = plan_add_repo("https://example.com/app.repo", &dnf5).unwrap();
        assert_eq!(
            repo5.args,
            vec![
                "config-manager",
                "addrepo",
                "--from-repofile=https://example.com/app.repo"
            ]
        );

        let dnf4 = HostRepoCaps {
            is_dnf5: false,
            ..dnf5
        };
        let repo4 = plan_add_repo("https://example.com/app.repo", &dnf4).unwrap();
        assert_eq!(
            repo4.args,
            vec![
                "config-manager",
                "--add-repo",
                "https://example.com/app.repo"
            ]
        );
    }

    #[test]
    fn plans_apt_ppa_and_zypper_repo_and_rejects_unsafe_inputs() {
        let apt = HostRepoCaps {
            primary: Some(BackendId::Apt),
            is_dnf5: false,
            has_flatpak: true,
        };
        let ppa = plan_add_repo("ppa:obsproject/obs-studio", &apt).unwrap();
        assert_eq!(ppa.program, "add-apt-repository");
        assert!(ppa.needs_root);
        assert_eq!(ppa.args, vec!["-y", "ppa:obsproject/obs-studio"]);

        let zyp = HostRepoCaps {
            primary: Some(BackendId::Zypper),
            is_dnf5: false,
            has_flatpak: false,
        };
        let zcmd = plan_add_repo("myrepo https://example.com/suse/", &zyp).unwrap();
        assert_eq!(
            zcmd.args,
            vec![
                "addrepo",
                "--refresh",
                "https://example.com/suse/",
                "myrepo"
            ]
        );

        // Reject shell injection, http://, leading dashes, and raw URLs on APT.
        assert!(plan_add_repo("ppa:owner/name; rm -rf /", &apt).is_err());
        assert!(plan_add_repo("http://example.com/app.flatpakrepo", &apt).is_err());
        assert!(plan_add_repo("https://example.com/install.sh", &apt).is_err());
        assert!(plan_add_repo("ppa:-bad/name", &apt).is_err());
        assert!(plan_add_repo("copr:owner/proj", &apt).is_err());
        assert!(plan_add_repo("https://example.com/app.repo", &apt).is_err());

        // Verify distro-specific examples and display_line helper.
        assert!(ppa.display_line().starts_with("add-apt-repository -y "));
        assert!(!repo_examples_for(&apt).is_empty());
        assert!(!repo_examples_for(&zyp).is_empty());
        assert!(
            !repo_examples_for(&HostRepoCaps {
                primary: Some(BackendId::Arch),
                is_dnf5: false,
                has_flatpak: true,
            })
            .is_empty()
        );
        assert!(
            !repo_examples_for(&HostRepoCaps {
                primary: Some(BackendId::Dnf),
                is_dnf5: true,
                has_flatpak: false,
            })
            .is_empty()
        );
        assert!(
            !repo_examples_for(&HostRepoCaps {
                primary: Some(BackendId::Apk),
                is_dnf5: false,
                has_flatpak: false,
            })
            .is_empty()
        );

        // Reject shell metacharacters, empty input, too many tokens, and http on zypper.
        assert!(plan_add_repo("", &apt).is_err());
        assert!(plan_add_repo("a b c", &apt).is_err());
        assert!(plan_add_repo("myrepo https://example.com/repo/", &apt).is_err());
        assert!(plan_add_repo("https://example.com/repo/", &zyp).is_ok());
        assert!(plan_add_repo("https://example.com/app.repo", &zyp).is_ok());
        assert!(plan_add_repo("https://example.com/app.flatpakrepo?v=1", &apt).is_ok());
    }
}
