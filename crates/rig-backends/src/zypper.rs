use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use compact_str::CompactString;
use rig_core::{
    BackendId, LockStatus, Package, PhaseKind, PhaseStatus, PkgDetail, PkgKey, PkgScope,
    ProgressSignal, ProgressState, TxPlan, TxRequest, parse_bytes,
};
use tokio_util::sync::CancellationToken;

use crate::backend::{
    Backend, BackendCaps, BackendDetection, BackendError, BackendSnapshot, CommandSpec, ExecOpts,
    ProgressExtractor, QueryContext,
};
use crate::cache::SourceStamp;
use crate::util::{
    find_in_path, is_running_kernel_package, run_capture, running_kernel_release, stat_source_stamp,
};

#[derive(Debug, Clone)]
pub struct ZypperBackendConfig {
    pub zypper_bin: PathBuf,
    pub rpm_bin: Option<PathBuf>,
    pub lock_path: PathBuf,
    pub extra_protected: Vec<String>,
}

impl ZypperBackendConfig {
    #[must_use]
    pub fn probe_system() -> Option<Self> {
        let zypper_bin = find_in_path("zypper")?;
        Some(Self {
            zypper_bin,
            rpm_bin: find_in_path("rpm"),
            lock_path: PathBuf::from("/var/run/zypp.pid"),
            extra_protected: Vec::new(),
        })
    }
}

/// openSUSE / SUSE `zypper` backend using `--xmlout` (`B-09`).
/// Verified against openSUSE Tumbleweed (`zypper 1.14.103`) container output.
#[derive(Debug, Clone)]
pub struct ZypperBackend {
    cfg: ZypperBackendConfig,
}

impl ZypperBackend {
    #[must_use]
    pub fn new(cfg: ZypperBackendConfig) -> Self {
        Self { cfg }
    }

    #[must_use]
    pub fn probe_system() -> Option<Self> {
        ZypperBackendConfig::probe_system().map(Self::new)
    }

    #[must_use]
    pub fn source_stamps(&self) -> Vec<SourceStamp> {
        default_zypper_source_stamps()
    }

    async fn run_cached(
        &self,
        ctx: &QueryContext,
        args: &[String],
        allowed: &[i32],
        cancel: &CancellationToken,
    ) -> Result<crate::backend::CachedCommandOutput, BackendError> {
        let mut key = Vec::with_capacity(1 + args.len());
        key.push(self.cfg.zypper_bin.to_string_lossy().into_owned());
        key.extend(args.iter().cloned());
        let p = self.cfg.zypper_bin.clone();
        let a = args.to_vec();
        let codes = allowed.to_vec();
        let c = cancel.clone();
        ctx.get_or_run(key, || async move { run_capture(&p, &a, &codes, &c).await })
            .await
    }
}

/// `zypper` uses exit codes `100`–`103` (and `106` repos skipped) for informational results.
const ZYPPER_OK_CODES: &[i32] = &[0, 100, 101, 102, 103, 106];

#[async_trait]
impl Backend for ZypperBackend {
    fn id(&self) -> BackendId {
        BackendId::Zypper
    }

    fn capabilities(&self) -> BackendCaps {
        BackendCaps {
            has_status_fd: false,
            supports_aur: false,
            supports_dry_run_solver: true,
        }
    }

    async fn detect(&self, cancel: &CancellationToken) -> BackendDetection {
        let args = vec!["--version".to_owned()];
        match run_capture(&self.cfg.zypper_bin, &args, &[0], cancel).await {
            Ok(out) => BackendDetection {
                id: BackendId::Zypper,
                available: true,
                version: out
                    .stdout
                    .lines()
                    .next()
                    .map(|l| l.trim().to_owned())
                    .filter(|s| !s.is_empty()),
            },
            Err(_) => BackendDetection {
                id: BackendId::Zypper,
                available: false,
                version: None,
            },
        }
    }

    async fn sync_snapshot(
        &self,
        ctx: &QueryContext,
        cancel: &CancellationToken,
    ) -> Result<BackendSnapshot, BackendError> {
        let se_args = vec![
            "--xmlout".to_owned(),
            "--non-interactive".to_owned(),
            "--no-refresh".to_owned(),
            "se".to_owned(),
            "-s".to_owned(),
            "-t".to_owned(),
            "package".to_owned(),
        ];
        let lu_args = vec![
            "--xmlout".to_owned(),
            "--non-interactive".to_owned(),
            "--no-refresh".to_owned(),
            "lu".to_owned(),
        ];

        // Run `se` and `lu` sequentially: concurrent `zypper` processes fight libzypp's lock
        // and fail with exit code 7 (`ZYPPER_EXIT_ERR_ZYPP`).
        let se_out = self
            .run_cached(ctx, &se_args, ZYPPER_OK_CODES, cancel)
            .await?;
        let updates = match self
            .run_cached(ctx, &lu_args, ZYPPER_OK_CODES, cancel)
            .await
        {
            Ok(lu_out) => parse_zypper_updates_xml(&lu_out.stdout),
            Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
            // Exit 7 (busy/unreadable repos) or missing metadata must not hide installed packages.
            Err(_) => BTreeMap::new(),
        };
        let mut packages = parse_zypper_solvables_xml(&se_out.stdout);
        for pkg in &mut packages {
            if pkg.installed
                && let Some(new_ver) = updates.get(pkg.key.name.as_str())
            {
                if pkg.installed_version.is_none() {
                    pkg.installed_version = Some(pkg.version.clone());
                }
                pkg.version = new_ver.clone();
                pkg.has_update = true;
            }
        }
        Ok(BackendSnapshot {
            id: BackendId::Zypper,
            packages,
        })
    }

    async fn inspect(
        &self,
        key: &PkgKey,
        cancel: &CancellationToken,
    ) -> Result<PkgDetail, BackendError> {
        let args = vec![
            "--non-interactive".to_owned(),
            "--no-refresh".to_owned(),
            "info".to_owned(),
            "--".to_owned(),
            key.name.to_string(),
        ];
        let out = run_capture(&self.cfg.zypper_bin, &args, ZYPPER_OK_CODES, cancel).await?;
        if zypper_info_not_found(&out.stdout) {
            return Err(BackendError::Command(format!(
                "package '{}' was not found",
                key.name
            )));
        }
        Ok(parse_zypper_info(&out.stdout))
    }

    async fn plan_tx(
        &self,
        req: &TxRequest,
        cancel: &CancellationToken,
    ) -> Result<TxPlan, BackendError> {
        if (req.upgrade || !req.install.is_empty()) && !req.remove.is_empty() {
            let mut plan = TxPlan::default();
            plan.conflicts.push(
                "Mixed install/upgrade and remove in one zypper transaction is not supported; run separately.".to_owned(),
            );
            return Ok(plan);
        }

        let mut args = vec![
            "--xmlout".to_owned(),
            "--non-interactive".to_owned(),
            "--no-refresh".to_owned(),
        ];
        if req.upgrade {
            args.push("dup".to_owned());
            args.push("--dry-run".to_owned());
        } else if !req.install.is_empty() {
            args.push("install".to_owned());
            args.push("--dry-run".to_owned());
            args.push("--".to_owned());
            for k in &req.install {
                args.push(k.name.to_string());
            }
        } else if !req.remove.is_empty() {
            args.push("remove".to_owned());
            args.push("--dry-run".to_owned());
            args.push("--".to_owned());
            for k in &req.remove {
                args.push(k.name.to_string());
            }
        } else {
            return Ok(TxPlan::default());
        }

        let out = run_capture(
            &self.cfg.zypper_bin,
            &args,
            &[0, 4, 100, 101, 102, 103, 104, 106],
            cancel,
        )
        .await?;
        let mut plan = parse_zypper_dry_run_xml(&out.stdout, &out.stderr);
        if (out.exit_code == 4 || out.exit_code == 104) && plan.conflicts.is_empty() {
            let msg = out.stderr.trim();
            plan.conflicts.push(if msg.is_empty() {
                format!("zypper solver reported exit code {}", out.exit_code)
            } else {
                msg.to_owned()
            });
        }
        plan.explicit_targets.extend(req.install.iter().cloned());
        Ok(plan)
    }

    fn build_tx_command(&self, plan: &TxPlan, opts: &ExecOpts) -> CommandSpec {
        let mut args = Vec::new();
        if !opts.interactive {
            args.push("--non-interactive".to_owned());
        }
        let targets = if !plan.explicit_targets.is_empty() {
            &plan.explicit_targets
        } else {
            &plan.to_install
        };
        if !plan.to_upgrade.is_empty() && targets.is_empty() {
            args.push("dup".to_owned());
        } else if !targets.is_empty() {
            args.push("install".to_owned());
            args.push("--".to_owned());
            for k in targets {
                args.push(k.name.to_string());
            }
        } else if !plan.to_remove.is_empty() {
            args.push("remove".to_owned());
            args.push("--".to_owned());
            for k in &plan.to_remove {
                args.push(k.name.to_string());
            }
        }
        CommandSpec {
            program: self.cfg.zypper_bin.to_string_lossy().into_owned(),
            args,
            env: vec![
                ("LC_ALL".to_owned(), "C".to_owned()),
                ("LANG".to_owned(), "C".to_owned()),
            ],
            needs_root: true,
        }
    }

    fn check_locks(&self) -> LockStatus {
        rig_exec::check_fcntl_lock(&self.cfg.lock_path)
    }

    fn protected_packages(&self, installed: &[Package]) -> BTreeSet<PkgKey> {
        let mut protected_names: BTreeSet<&str> = [
            "zypper",
            "libzypp",
            "rpm",
            "glibc",
            "systemd",
            "bash",
            "kernel-default",
        ]
        .into_iter()
        .collect();
        for extra in &self.cfg.extra_protected {
            protected_names.insert(extra.as_str());
        }
        let kernel_rel = running_kernel_release();
        installed
            .iter()
            .filter(|pkg| {
                pkg.installed
                    && (protected_names.contains(pkg.key.name.as_str())
                        || is_running_kernel_package(
                            pkg.key.name.as_str(),
                            pkg.installed_version.as_deref(),
                            kernel_rel.as_deref(),
                        ))
            })
            .map(|pkg| pkg.key.clone())
            .collect()
    }

    fn make_progress_extractor(&self) -> Box<dyn ProgressExtractor> {
        Box::new(ZypperProgressExtractor)
    }
}

fn unescape_xml(s: &str) -> String {
    s.replace("&apos;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn xml_attr(tag: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = tag[start..].find('"')?;
    Some(unescape_xml(&tag[start..start + end]))
}

#[must_use]
pub fn parse_zypper_solvables_xml(xml: &str) -> Vec<Package> {
    let mut best: BTreeMap<(String, String), Package> = BTreeMap::new();
    let mut rest = xml;
    while let Some(pos) = rest.find("<solvable ") {
        let slice = &rest[pos..];
        let Some(end) = slice.find("/>") else {
            break;
        };
        let tag = &slice[..end + 2];
        rest = &slice[end + 2..];

        let Some(name) = xml_attr(tag, "name") else {
            continue;
        };
        let edition = xml_attr(tag, "edition").unwrap_or_default();
        let repo = xml_attr(tag, "repository").unwrap_or_else(|| "zypp".to_owned());
        let status = xml_attr(tag, "status").unwrap_or_default();
        let installed = status == "installed" || status == "out-of-date";
        let key = PkgKey::new(
            BackendId::Zypper,
            repo.as_str(),
            PkgScope::System,
            name.as_str(),
        );
        let pkg = Package {
            key,
            version: CompactString::new(&edition),
            installed_version: installed.then(|| CompactString::new(&edition)),
            desc: CompactString::new(""),
            installed_size: None,
            download_size: None,
            installed,
            explicit: installed,
            orphan: false,
            foreign: false,
            has_update: status == "out-of-date",
        };
        best.entry((repo, name)).or_insert(pkg);
    }
    best.into_values().collect()
}

#[must_use]
pub fn parse_zypper_updates_xml(xml: &str) -> BTreeMap<String, CompactString> {
    let mut map = BTreeMap::new();
    let mut rest = xml;
    while let Some(pos) = rest.find("<update ") {
        let slice = &rest[pos..];
        let Some(end) = slice.find('>') else {
            break;
        };
        let tag = &slice[..end + 1];
        rest = &slice[end + 1..];
        if let (Some(name), Some(edition)) = (xml_attr(tag, "name"), xml_attr(tag, "edition")) {
            map.insert(name, CompactString::new(edition));
        }
    }
    map
}

/// Returns `true` when `zypper info` reports a missing package (which can still exit `106`
/// when repositories are skipped offline).
#[must_use]
pub fn zypper_info_not_found(raw: &str) -> bool {
    raw.lines().any(|line| {
        let t = line.trim();
        t.eq_ignore_ascii_case("No matching items found.")
            || (t.starts_with("package '") && t.ends_with("' not found."))
    })
}

#[must_use]
pub fn parse_zypper_info(raw: &str) -> PkgDetail {
    let mut detail = PkgDetail::default();
    for line in raw.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let val = v.trim();
        match k.trim() {
            "Upstream URL" | "URL" if !val.is_empty() => {
                detail.url = Some(CompactString::new(val));
            }
            "Installed Size" => {
                if let Ok(sz) = parse_bytes(val) {
                    detail.installed_size = Some(sz);
                }
            }
            "Vendor" if !val.is_empty() => {
                detail.maintainer = Some(CompactString::new(val));
            }
            "Arch" if !val.is_empty() => {
                detail.architecture = Some(CompactString::new(val));
            }
            _ => {}
        }
    }
    detail
}

#[must_use]
pub fn parse_zypper_dry_run_xml(stdout: &str, stderr: &str) -> TxPlan {
    let mut plan = TxPlan::default();
    if let Some(pos) = stdout.find("<install-summary ")
        && let Some(end) = stdout[pos..].find('>')
    {
        let tag = &stdout[pos..pos + end + 1];
        if let Some(dl) = xml_attr(tag, "download-size").and_then(|s| s.parse::<u64>().ok()) {
            plan.download_size = Some(rig_core::ByteSize(dl));
        }
        if let Some(diff) = xml_attr(tag, "space-usage-diff").and_then(|s| s.parse::<i64>().ok()) {
            plan.installed_size_delta = Some(diff);
        }
    }

    for (open_tag, close_tag, target_kind) in [
        ("<to-install>", "</to-install>", "install"),
        ("<to-upgrade>", "</to-upgrade>", "upgrade"),
        ("<to-remove>", "</to-remove>", "remove"),
    ] {
        let mut search = stdout;
        while let Some(start) = search.find(open_tag) {
            let body_start = start + open_tag.len();
            let Some(rel_end) = search[body_start..].find(close_tag) else {
                break;
            };
            let body = &search[body_start..body_start + rel_end];
            let mut inner = body;
            while let Some(sp) = inner.find("<solvable ") {
                let slice = &inner[sp..];
                let Some(se) = slice.find('>') else {
                    break;
                };
                let tag = &slice[..se + 1];
                inner = &slice[se + 1..];
                if let Some(name) = xml_attr(tag, "name") {
                    let repo = xml_attr(tag, "repository").unwrap_or_else(|| "zypp".to_owned());
                    let key = PkgKey::new(
                        BackendId::Zypper,
                        repo.as_str(),
                        PkgScope::System,
                        name.as_str(),
                    );
                    match target_kind {
                        "install" => plan.to_install.push(key),
                        "upgrade" => plan.to_upgrade.push(key),
                        "remove" => plan.to_remove.push(key),
                        _ => {}
                    }
                }
            }
            search = &search[body_start + rel_end + close_tag.len()..];
        }
    }

    for raw in stdout.lines().chain(stderr.lines()) {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("<message type=\"error\">") {
            let msg = unescape_xml(rest.strip_suffix("</message>").unwrap_or(rest));
            if !msg.is_empty() && !plan.conflicts.iter().any(|c| c == &msg) {
                plan.conflicts.push(msg);
            }
        } else if line.starts_with("Problem:") && !plan.conflicts.iter().any(|c| c == line) {
            plan.conflicts.push(line.to_owned());
        }
    }
    plan
}

#[must_use]
pub fn default_zypper_source_stamps() -> Vec<SourceStamp> {
    let mut stamps = Vec::new();
    for p in [
        "/usr/lib/sysimage/rpm/rpmdb.sqlite",
        "/usr/lib/sysimage/rpm/rpmdb.sqlite-wal",
        "/var/lib/rpm/rpmdb.sqlite",
        "/var/cache/zypp/solv",
    ] {
        if let Some(s) = stat_source_stamp(Path::new(p)) {
            stamps.push(s);
        }
    }
    stamps
}

#[derive(Debug, Default)]
pub struct ZypperProgressExtractor;

impl ProgressExtractor for ZypperProgressExtractor {
    fn observe_line(&mut self, line: &str, state: &mut ProgressState) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        let observed_at = state.elapsed;
        if trimmed.contains("Installing:") || trimmed.contains("Retrieving:") {
            if let Some(step) = state
                .phases
                .iter_mut()
                .find(|p| p.kind == PhaseKind::Install)
                && !matches!(step.status, PhaseStatus::Done | PhaseStatus::Failed)
            {
                step.status = PhaseStatus::Active(ProgressSignal::Indeterminate {
                    label: CompactString::new(trimmed),
                });
            }
            state.last_observation = Some(observed_at);
        } else if trimmed.starts_with("done") || trimmed.contains("complete") {
            state.last_observation = Some(observed_at);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_tumbleweed_zypper_xml_and_info() {
        let solv = r#"<solvable status="installed" name="bash" kind="package" edition="5.3.20-11.1" arch="x86_64" repository="openSUSE-Tumbleweed-Oss"/>"#;
        let pkgs = parse_zypper_solvables_xml(solv);
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].key.name, "bash");
        assert!(pkgs[0].installed);
        assert_eq!(pkgs[0].key.repo, "openSUSE-Tumbleweed-Oss");

        let upd = r#"<update kind="package" name="openSUSE-build-key" edition="1.0-70.1" arch="x86_64" edition-old="1.0-69.1">"#;
        let map = parse_zypper_updates_xml(upd);
        assert_eq!(
            map.get("openSUSE-build-key").map(|s| s.as_str()),
            Some("1.0-70.1")
        );

        let info = parse_zypper_info(
            "Repository     : openSUSE-Tumbleweed-Oss\nName           : bash\nInstalled Size : 1.3 MiB\nUpstream URL   : https://www.gnu.org/software/bash/bash.html\nDescription    :\n    Bash is an sh-compatible command interpreter\n",
        );
        assert_eq!(
            info.url.as_deref(),
            Some("https://www.gnu.org/software/bash/bash.html")
        );
        assert!(info.installed_size.is_some());

        let dry = r#"<install-summary download-size="2999052" space-usage-diff="78842067">
<to-install>
<solvable type="package" name="figlet" edition="2.2.5-4.9" arch="x86_64" repository="repo-oss" summary="Tool">
<description>FIGlet</description></solvable>
</to-install>
</install-summary>"#;
        let plan = parse_zypper_dry_run_xml(dry, "");
        assert_eq!(plan.to_install.len(), 1);
        assert_eq!(plan.to_install[0].name, "figlet");
        assert_eq!(plan.download_size, Some(rig_core::ByteSize(2_999_052)));
        assert_eq!(plan.installed_size_delta, Some(78_842_067));

        let missing = "Loading repository data...\nReading installed packages...\n\n\npackage 'com.example.App' not found.\nNo matching items found.\n";
        assert!(zypper_info_not_found(missing));
        assert!(!zypper_info_not_found(
            "Repository : repo-oss\nName : bash\nDescription :\n    Handles package 'x' not found. errors cleanly\n"
        ));
    }

    #[tokio::test]
    async fn sync_snapshot_runs_se_and_lu_sequentially_and_degrades_exit_7() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let lock_dir = dir.path().join("zypp.lock");
        let log_file = dir.path().join("calls.log");
        let script = dir.path().join("fake-zypper");
        std::fs::write(
            &script,
            format!(
                r#"#!/bin/sh
LOCK='{lock}'
LOG='{log}'
if ! mkdir "$LOCK" 2>/dev/null; then
  echo "CONCURRENT_LOCK_CONTENTION" >&2
  exit 99
fi
trap 'rmdir "$LOCK" 2>/dev/null || true' EXIT
echo "$4" >> "$LOG"
if [ "$4" = "se" ]; then
  sleep 0.05
  cat <<'EOF'
<solvable status="installed" name="bash" kind="package" edition="5.3-1" arch="x86_64" repository="repo-oss"/>
<solvable status="not-installed" name="figlet" kind="package" edition="2.2.5-1" arch="x86_64" repository="repo-oss"/>
EOF
  exit 0
fi
if [ "$4" = "lu" ]; then
  if [ "${{FAKE_LU_MODE:-exit7}}" = "exit7" ]; then
    echo "System management is locked" >&2
    exit 7
  fi
  cat <<'EOF'
<update kind="package" name="bash" edition="5.3-2" arch="x86_64" edition-old="5.3-1">
EOF
  exit 100
fi
exit 1
"#,
                lock = lock_dir.display(),
                log = log_file.display(),
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let backend = ZypperBackend::new(ZypperBackendConfig {
            zypper_bin: script.clone(),
            rpm_bin: None,
            lock_path: dir.path().join("zypp.pid"),
            extra_protected: Vec::new(),
        });

        // Exit 7 from `lu` must degrade cleanly without failing `sync_snapshot`.
        let snap = backend
            .sync_snapshot(&QueryContext::new(), &CancellationToken::new())
            .await
            .expect("exit 7 from lu should degrade to empty updates");
        assert_eq!(snap.packages.len(), 2);
        assert!(
            snap.packages
                .iter()
                .any(|p| p.key.name == "bash" && p.installed)
        );
        assert!(snap.packages.iter().all(|p| !p.has_update));
        let calls = std::fs::read_to_string(&log_file).unwrap();
        assert_eq!(calls.lines().collect::<Vec<_>>(), vec!["se", "lu"]);

        // Pre-cancelled token returns `BackendError::Cancelled`.
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let err = backend
            .sync_snapshot(&QueryContext::new(), &cancelled)
            .await;
        assert!(matches!(err, Err(BackendError::Cancelled)));
    }

    #[test]
    fn malformed_zypper_xml_and_info_never_panic() {
        assert!(parse_zypper_solvables_xml("<solvable status=\"installed").is_empty());
        assert!(parse_zypper_updates_xml("<update name=\"foo").is_empty());
        let plan = parse_zypper_dry_run_xml("<install-summary download-size=\"NaN\"", "");
        assert!(plan.to_install.is_empty());
        assert!(plan.download_size.is_none());
        let info = parse_zypper_info("Installed Size : not-a-size\nDescription :\n");
        assert!(info.installed_size.is_none());
    }

    proptest::proptest! {
        #[test]
        fn prop_zypper_parsers_never_panic(s in ".{0,256}") {
            let _ = parse_zypper_solvables_xml(&s);
            let _ = parse_zypper_updates_xml(&s);
            let _ = parse_zypper_dry_run_xml(&s, &s);
            let _ = parse_zypper_info(&s);
            let _ = zypper_info_not_found(&s);
        }
    }

    #[tokio::test]
    async fn zypper_backend_exercises_detect_inspect_plan_build_and_protected() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::TempDir::new().unwrap();
        let script = dir.path().join("zypper");
        std::fs::write(
            &script,
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "zypper 1.14.103"
  exit 0
fi
if [ "$3" = "info" ]; then
  if [ "$5" = "missing-pkg" ]; then
    echo "package 'missing-pkg' not found."
    exit 0
  fi
  cat <<'EOF'
Repository     : repo-oss
Name           : figlet
Version        : 2.2.5-1
Arch           : x86_64
Vendor         : openSUSE
Upstream URL   : http://www.figlet.org/
Installed Size : 1.2 MiB
Summary        : ASCII banners
Description    :
    Makes large letters out of ordinary text.
EOF
  exit 0
fi
if [ "$4" = "install" ]; then
  if [ "$7" = "conflict-pkg" ]; then
    echo "solver conflict" >&2
    exit 104
  fi
  cat <<'EOF'
<stream><install-summary download-size="12345" space-usage-diff="67890"><to-install><solvable name="figlet" edition="2.2.5-1" repository="repo-oss"/></to-install></install-summary></stream>
EOF
  exit 0
fi
if [ "$4" = "remove" ]; then
  cat <<'EOF'
<stream><install-summary><to-remove><solvable name="figlet" edition="2.2.5-1" repository="repo-oss"/></to-remove></install-summary></stream>
EOF
  exit 0
fi
if [ "$4" = "dup" ]; then
  cat <<'EOF'
<stream><install-summary><to-upgrade><solvable name="bash" edition="5.3-2" repository="repo-oss"/></to-upgrade></install-summary></stream>
EOF
  exit 100
fi
exit 1
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let backend = ZypperBackend::new(ZypperBackendConfig {
            zypper_bin: script,
            rpm_bin: None,
            lock_path: dir.path().join("zypp.pid"),
            extra_protected: vec!["my-crit".to_owned()],
        });
        let cancel = CancellationToken::new();

        assert_eq!(backend.id(), BackendId::Zypper);
        assert!(backend.capabilities().supports_dry_run_solver);
        let det = backend.detect(&cancel).await;
        assert!(det.available);
        assert_eq!(det.version.as_deref(), Some("zypper 1.14.103"));

        let figlet = PkgKey::new(BackendId::Zypper, "repo-oss", PkgScope::System, "figlet");
        let detail = backend.inspect(&figlet, &cancel).await.unwrap();
        assert_eq!(detail.architecture.as_deref(), Some("x86_64"));
        assert_eq!(detail.maintainer.as_deref(), Some("openSUSE"));
        assert_eq!(detail.url.as_deref(), Some("http://www.figlet.org/"));
        assert!(detail.installed_size.is_some());
        let missing = PkgKey::new(
            BackendId::Zypper,
            "repo-oss",
            PkgScope::System,
            "missing-pkg",
        );
        assert!(backend.inspect(&missing, &cancel).await.is_err());

        // Mixed install + remove rejected.
        let mixed = backend
            .plan_tx(
                &TxRequest {
                    install: vec![figlet.clone()],
                    remove: vec![figlet.clone()],
                    upgrade: false,
                },
                &cancel,
            )
            .await
            .unwrap();
        assert!(!mixed.conflicts.is_empty());

        // Empty request.
        assert!(
            backend
                .plan_tx(&TxRequest::default(), &cancel)
                .await
                .unwrap()
                .to_install
                .is_empty()
        );

        // Install, conflict exit 104, remove, upgrade.
        let inst = backend
            .plan_tx(
                &TxRequest {
                    install: vec![figlet.clone()],
                    remove: Vec::new(),
                    upgrade: false,
                },
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!(inst.explicit_targets.len(), 1);
        let bad = backend
            .plan_tx(
                &TxRequest {
                    install: vec![PkgKey::new(
                        BackendId::Zypper,
                        "repo-oss",
                        PkgScope::System,
                        "conflict-pkg",
                    )],
                    remove: Vec::new(),
                    upgrade: false,
                },
                &cancel,
            )
            .await
            .unwrap();
        assert!(!bad.conflicts.is_empty());
        let rm = backend
            .plan_tx(
                &TxRequest {
                    install: Vec::new(),
                    remove: vec![figlet],
                    upgrade: false,
                },
                &cancel,
            )
            .await
            .unwrap();
        assert!(rm.explicit_targets.is_empty());
        let upg = backend
            .plan_tx(
                &TxRequest {
                    install: Vec::new(),
                    remove: Vec::new(),
                    upgrade: true,
                },
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!(upg.to_upgrade.len(), 1);

        let ci = backend.build_tx_command(
            &inst,
            &ExecOpts {
                interactive: false,
                no_color: true,
            },
        );
        assert!(ci.args.contains(&"--non-interactive".to_owned()));
        assert!(ci.args.contains(&"install".to_owned()));
        let cr = backend.build_tx_command(
            &TxPlan {
                to_remove: vec![PkgKey::new(
                    BackendId::Zypper,
                    "repo-oss",
                    PkgScope::System,
                    "figlet",
                )],
                ..TxPlan::default()
            },
            &ExecOpts {
                interactive: true,
                no_color: false,
            },
        );
        assert!(!cr.args.contains(&"--non-interactive".to_owned()));
        assert!(cr.args.contains(&"remove".to_owned()));
        let cu = backend.build_tx_command(&upg, &ExecOpts::default());
        assert!(cu.args.contains(&"dup".to_owned()));

        let installed = vec![Package {
            key: PkgKey::new(BackendId::Zypper, "repo-oss", PkgScope::System, "zypper"),
            version: "1.14".into(),
            installed_version: Some("1.14".into()),
            desc: "".into(),
            installed_size: None,
            download_size: None,
            installed: true,
            explicit: true,
            orphan: false,
            foreign: false,
            has_update: false,
        }];
        let prot = backend.protected_packages(&installed);
        assert!(prot.iter().any(|k| k.name == "zypper"));
        assert!(matches!(backend.check_locks(), LockStatus::Unlocked));

        let mut ext = backend.make_progress_extractor();
        let mut st = ProgressState::new(Some(1));
        ext.observe_line("(1/1) Installing: figlet-2.2.5-1.x86_64", &mut st);
        ext.observe_line("Retrieving: figlet-2.2.5-1.x86_64.rpm [done]", &mut st);
        ext.observe_line("   ", &mut st);
    }
}
