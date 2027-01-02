use super::*;

/// Cache-only zero-copy shell completion output (zero subprocess or network calls, `RT-21`).
/// Accepts either `scope [prefix]` or `[scope] [flags...] [prefix]` (including `aur/`, `--aur`,
/// `flatpak/`, `--backend aur|flatpak`, and `--all`).
/// Reads lazy `aur-catalog.rkyv` and `flatpak-catalog.rkyv` caches when present so `--aur` /
/// `--backend flatpak` / `--all` offer the full cached list (falling back to installed entries
/// from `catalog-<distro>.rkyv` when those caches have not been populated yet).
pub fn run_cli_complete(
    stamps: &[SourceStamp],
    cache_file: Option<&Path>,
    raw_args: &[String],
    is_arch: bool,
    has_flatpak: bool,
) {
    let mut out = BufWriter::with_capacity(64 * 1024, io::stdout().lock());
    write_cli_complete(stamps, cache_file, raw_args, is_arch, has_flatpak, &mut out);
    let _ = out.flush();
}

pub(super) fn write_cli_complete<W: Write>(
    stamps: &[SourceStamp],
    cache_file: Option<&Path>,
    raw_args: &[String],
    is_arch: bool,
    has_flatpak: bool,
    out: &mut W,
) {
    let parsed = parse_complete_args(raw_args, is_arch, has_flatpak);
    if let Some((scope, flag_prefix)) = parsed.active_flag {
        emit_matching_flags(scope, flag_prefix, is_arch, has_flatpak, out);
        return;
    }
    let aur_only = parsed.aur_only;
    let flatpak_only = parsed.flatpak_only;
    let include_all = parsed.include_all;
    let describe = parsed.describe;
    let with_summary = parsed.with_summary;
    let positionals = parsed.positionals;

    let subcommands = [
        "search",
        "list",
        "info",
        "install",
        "remove",
        "update",
        "clean",
        "app",
        "files",
        "owns",
        "export",
        "history",
        "status",
        "self-update",
        "doctor",
        "config",
        "completions",
        "setup",
    ];
    let Some(scope) = positionals.first().copied() else {
        for sub in subcommands {
            let _ = writeln!(out, "{sub}");
        }
        return;
    };

    let prefix = if positionals.len() >= 2 {
        positionals.last().copied().unwrap_or("")
    } else if !subcommands.contains(&scope) && !matches!(scope, "rm" | "uninstall") {
        // Completing the subcommand name itself (e.g. `rig __complete ins`).
        for sub in subcommands {
            if sub.starts_with(scope) {
                let _ = writeln!(out, "{sub}");
            }
        }
        return;
    } else {
        ""
    };

    if scope.eq_ignore_ascii_case("completions") {
        for sh in ["zsh", "bash", "fish"] {
            if sh.starts_with(prefix) {
                let _ = writeln!(out, "{sh}");
            }
        }
        return;
    }

    if scope.eq_ignore_ascii_case("config") {
        let mut actions = vec!["path", "init", "check", "edit"];
        if is_arch {
            actions.push("aur-helper");
        }
        for act in actions {
            if act.starts_with(prefix) {
                let _ = writeln!(out, "{act}");
            }
        }
        return;
    }

    if scope.eq_ignore_ascii_case("app") {
        for act in ["install", "update", "list", "info", "verify", "remove"] {
            if act.starts_with(prefix) {
                let _ = writeln!(out, "{act}");
            }
        }
        return;
    }

    if matches!(
        scope.to_ascii_lowercase().as_str(),
        "status" | "self-update" | "doctor" | "clean" | "export" | "history" | "owns"
    ) {
        return;
    }

    let Some(path) = cache_file else {
        return;
    };
    let lower_prefix = prefix.to_ascii_lowercase();
    let aur_prefix = lower_prefix.strip_prefix("aur/");
    let flatpak_prefix = lower_prefix.strip_prefix("flatpak/");
    let only_installed = scope.eq_ignore_ascii_case("remove")
        || scope.eq_ignore_ascii_case("rm")
        || scope.eq_ignore_ascii_case("uninstall")
        || scope.eq_ignore_ascii_case("files");
    let only_updates = scope.eq_ignore_ascii_case("update");
    let want_aur = aur_only || aur_prefix.is_some();
    let want_flatpak = !want_aur && (flatpak_only || flatpak_prefix.is_some());
    let name_prefix = aur_prefix
        .or(flatpak_prefix)
        .unwrap_or(lower_prefix.as_str());

    struct BufferedEntry {
        candidate: String,
        label: String,
        summary: String,
    }
    struct CompleteEmitter<'a, W: Write> {
        out: &'a mut W,
        seen: HashSet<String>,
        emitted: usize,
        cap: Option<usize>,
        describe: bool,
        with_summary: bool,
        buffered: Vec<BufferedEntry>,
        pipe_broken: bool,
    }
    fn sanitize_field(s: &str) -> String {
        s.trim()
            .chars()
            .map(|c| {
                if c == '\t' || c == '\r' || c == '\n' {
                    ' '
                } else {
                    c
                }
            })
            .collect()
    }
    fn id_slug(candidate: &str) -> &str {
        let stripped = candidate
            .strip_prefix("flatpak/")
            .or_else(|| candidate.strip_prefix("snap/"))
            .or_else(|| candidate.strip_prefix("aur/"))
            .unwrap_or(candidate);
        stripped.rsplit('.').next().unwrap_or(stripped)
    }
    fn id_publisher(candidate: &str) -> &str {
        let stripped = candidate
            .strip_prefix("flatpak/")
            .or_else(|| candidate.strip_prefix("snap/"))
            .or_else(|| candidate.strip_prefix("aur/"))
            .unwrap_or(candidate);
        let parts: Vec<&str> = stripped.split('.').collect();
        if parts.len() >= 2 {
            parts[parts.len() - 2]
        } else {
            stripped
        }
    }
    impl<W: Write> CompleteEmitter<'_, W> {
        fn emit(&mut self, candidate: String) -> bool {
            self.emit_with_summary(candidate, None, None)
        }

        fn emit_with_summary(
            &mut self,
            candidate: String,
            desc: Option<&str>,
            summary: Option<&str>,
        ) -> bool {
            if self.pipe_broken || self.cap.is_some_and(|limit| self.emitted >= limit) {
                return false;
            }
            if self.seen.insert(candidate.clone()) {
                let clean_desc = desc.map(sanitize_field).filter(|s| !s.is_empty());
                if self.describe && self.with_summary {
                    if let Some(label) = clean_desc {
                        let clean_sum = summary.map(sanitize_field).unwrap_or_default();
                        self.buffered.push(BufferedEntry {
                            candidate,
                            label,
                            summary: clean_sum,
                        });
                    } else if writeln!(self.out, "{candidate}").is_err() {
                        self.pipe_broken = true;
                        return false;
                    }
                } else {
                    let res = if self.describe
                        && let Some(clean) = clean_desc
                    {
                        writeln!(self.out, "{candidate}\t{clean}")
                    } else {
                        writeln!(self.out, "{candidate}")
                    };
                    if res.is_err() {
                        self.pipe_broken = true;
                        return false;
                    }
                }
                self.emitted += 1;
            }
            !self.cap.is_some_and(|limit| self.emitted >= limit)
        }

        fn finish(&mut self) {
            if self.pipe_broken || self.buffered.is_empty() {
                return;
            }
            let mut label_counts: std::collections::HashMap<String, usize> =
                std::collections::HashMap::with_capacity(self.buffered.len());
            for entry in &self.buffered {
                *label_counts
                    .entry(entry.label.to_ascii_lowercase())
                    .or_insert(0) += 1;
            }
            let mut pub_counts: std::collections::HashMap<(String, String), usize> =
                std::collections::HashMap::new();
            for entry in &self.buffered {
                let lower = entry.label.to_ascii_lowercase();
                if label_counts.get(&lower).copied().unwrap_or(0) > 1 {
                    let pub_tag = id_publisher(&entry.candidate).to_ascii_lowercase();
                    *pub_counts.entry((lower, pub_tag)).or_insert(0) += 1;
                }
            }
            let mut slug_counts: std::collections::HashMap<(String, String), usize> =
                std::collections::HashMap::new();
            for entry in &self.buffered {
                let lower = entry.label.to_ascii_lowercase();
                let pub_tag = id_publisher(&entry.candidate).to_ascii_lowercase();
                if pub_counts
                    .get(&(lower.clone(), pub_tag))
                    .copied()
                    .unwrap_or(0)
                    > 1
                {
                    let slug = id_slug(&entry.candidate).to_ascii_lowercase();
                    *slug_counts.entry((lower, slug)).or_insert(0) += 1;
                }
            }
            for entry in &self.buffered {
                let lower = entry.label.to_ascii_lowercase();
                let slug = id_slug(&entry.candidate);
                let display = if label_counts.get(&lower).copied().unwrap_or(0) <= 1 {
                    entry.label.clone()
                } else {
                    let pub_tag = id_publisher(&entry.candidate);
                    if pub_counts
                        .get(&(lower.clone(), pub_tag.to_ascii_lowercase()))
                        .copied()
                        .unwrap_or(0)
                        <= 1
                    {
                        format!("{} ({pub_tag})", entry.label)
                    } else if slug_counts
                        .get(&(lower, slug.to_ascii_lowercase()))
                        .copied()
                        .unwrap_or(0)
                        <= 1
                    {
                        format!("{} ({slug})", entry.label)
                    } else {
                        let full = entry
                            .candidate
                            .strip_prefix("flatpak/")
                            .or_else(|| entry.candidate.strip_prefix("snap/"))
                            .unwrap_or(&entry.candidate);
                        format!("{} ({full})", entry.label)
                    }
                };
                if writeln!(
                    self.out,
                    "{}\t{}\t{}\t{}",
                    entry.candidate, display, entry.summary, slug
                )
                .is_err()
                {
                    self.pipe_broken = true;
                    break;
                }
            }
        }
    }

    let cap: Option<usize> =
        if only_installed || ((want_aur || want_flatpak || include_all) && !only_updates) {
            None
        } else {
            Some(200)
        };
    let mut emitter = CompleteEmitter {
        out,
        seen: HashSet::new(),
        emitted: 0,
        cap,
        describe,
        with_summary,
        buffered: Vec::new(),
        pipe_broken: false,
    };

    let with_cache_any =
        |p: &Path,
         use_stamps: bool,
         f: &mut dyn FnMut(&rig_backends::cache::ArchivedCachedCatalog)| {
            if use_stamps && with_validated_archive(p, stamps, |a| f(a)).is_some() {
                return;
            }
            let _ = with_validated_archive_allow_stale(p, |a| f(a));
        };

    let aur_cache_path = path.parent().map(|d| d.join(AUR_CATALOG_CACHE_FILE));
    let flatpak_cache_path = path.parent().map(|d| d.join(FLATPAK_CATALOG_CACHE_FILE));
    let extras_cache_path = path.parent().map(|d| d.join(INSTALLED_EXTRAS_CACHE_FILE));

    let name_matches = |name: &str| -> bool {
        name_prefix.is_empty() || name.to_ascii_lowercase().starts_with(name_prefix)
    };
    fn flatpak_display_name(desc: &str) -> Option<&str> {
        let head = desc.split(" - ").next().unwrap_or(desc).trim();
        (!head.is_empty()).then_some(head)
    }
    fn flatpak_summary(desc: &str) -> Option<&str> {
        desc.split_once(" - ")
            .map(|(_, rest)| rest.trim())
            .filter(|s| !s.is_empty())
    }
    fn entry_display_desc<'a>(
        backend: &rig_core::identity::ArchivedBackendId,
        desc: &'a str,
    ) -> Option<&'a str> {
        match backend {
            rig_core::identity::ArchivedBackendId::Flatpak => flatpak_display_name(desc),
            rig_core::identity::ArchivedBackendId::Snap => {
                let trimmed = desc.trim();
                (!trimmed.is_empty()).then_some(trimmed)
            }
            _ => None,
        }
    }
    fn entry_summary<'a>(
        backend: &rig_core::identity::ArchivedBackendId,
        desc: &'a str,
    ) -> Option<&'a str> {
        match backend {
            rig_core::identity::ArchivedBackendId::Flatpak => flatpak_summary(desc),
            _ => None,
        }
    }
    let entry_matches =
        |backend: &rig_core::identity::ArchivedBackendId, name: &str, desc: &str| -> bool {
            if name_matches(name) {
                return true;
            }
            match backend {
                rig_core::identity::ArchivedBackendId::Flatpak => {
                    // Match reverse-DNS ID segments (e.g. `tube` -> `org.nickvision.tubeconverter`)
                    // or display name / words before " - " (e.g. `para` -> `Parabolic`, `tweaks` -> `Tweaks`).
                    if name
                        .split('.')
                        .any(|seg| seg.to_ascii_lowercase().starts_with(name_prefix))
                    {
                        return true;
                    }
                    if let Some(display_name) = flatpak_display_name(desc) {
                        let lower = display_name.to_ascii_lowercase();
                        if lower.starts_with(name_prefix)
                            || lower.split_whitespace().any(|w| w.starts_with(name_prefix))
                        {
                            return true;
                        }
                    }
                    if let Some(summary) = flatpak_summary(desc)
                        && summary
                            .split_whitespace()
                            .any(|w| w.to_ascii_lowercase().starts_with(name_prefix))
                    {
                        return true;
                    }
                }
                rig_core::identity::ArchivedBackendId::Snap
                    if desc
                        .split_whitespace()
                        .any(|w| w.to_ascii_lowercase().starts_with(name_prefix)) =>
                {
                    return true;
                }
                _ => {}
            }
            false
        };

    // For full remote-backed completions (`--aur`, `--backend flatpak`, `--all`), stream the
    // dedicated lazy `rkyv` caches first (zero network/subprocess, CRC32 + bytecheck verified).
    if want_aur && !only_installed && !only_updates {
        if let Some(p) = aur_cache_path.as_deref()
            && p.is_file()
        {
            with_cache_any(p, false, &mut |archived| {
                for pkg in archived.catalog.packages.iter() {
                    let name = pkg.key.name.as_str();
                    if !name_matches(name) {
                        continue;
                    }
                    let candidate = if aur_prefix.is_some() {
                        format!("aur/{name}")
                    } else {
                        name.to_owned()
                    };
                    if !emitter.emit(candidate) {
                        break;
                    }
                }
            });
        }
        if !emitter.pipe_broken {
            with_cache_any(path, true, &mut |archived| {
                for pkg in archived.catalog.packages.iter() {
                    let is_aur =
                        matches!(pkg.key.backend, rig_core::identity::ArchivedBackendId::Aur);
                    if !pkg.foreign && !is_aur {
                        continue;
                    }
                    let name = pkg.key.name.as_str();
                    if !name_matches(name) {
                        continue;
                    }
                    let candidate = if aur_prefix.is_some() {
                        format!("aur/{name}")
                    } else {
                        name.to_owned()
                    };
                    if !emitter.emit(candidate) {
                        break;
                    }
                }
            });
        }
        emitter.finish();
        return;
    }

    if want_flatpak && !only_installed && !only_updates {
        if let Some(p) = flatpak_cache_path.as_deref()
            && p.is_file()
        {
            with_cache_any(p, false, &mut |archived| {
                for pkg in archived.catalog.packages.iter() {
                    let name = pkg.key.name.as_str();
                    let desc = pkg.desc.as_str();
                    if !entry_matches(&pkg.key.backend, name, desc) {
                        continue;
                    }
                    let candidate = if flatpak_prefix.is_some() {
                        format!("flatpak/{name}")
                    } else {
                        name.to_owned()
                    };
                    if !emitter.emit_with_summary(
                        candidate,
                        entry_display_desc(&pkg.key.backend, desc),
                        entry_summary(&pkg.key.backend, desc),
                    ) {
                        break;
                    }
                }
            });
        }
        if !emitter.pipe_broken {
            with_cache_any(path, true, &mut |archived| {
                for pkg in archived.catalog.packages.iter() {
                    let is_flatpak = matches!(
                        pkg.key.backend,
                        rig_core::identity::ArchivedBackendId::Flatpak
                    );
                    if !is_flatpak {
                        continue;
                    }
                    let name = pkg.key.name.as_str();
                    let desc = pkg.desc.as_str();
                    if !entry_matches(&pkg.key.backend, name, desc) {
                        continue;
                    }
                    let candidate = if flatpak_prefix.is_some() {
                        format!("flatpak/{name}")
                    } else {
                        name.to_owned()
                    };
                    if !emitter.emit_with_summary(
                        candidate,
                        entry_display_desc(&pkg.key.backend, desc),
                        entry_summary(&pkg.key.backend, desc),
                    ) {
                        break;
                    }
                }
            });
        }
        emitter.finish();
        return;
    }

    with_cache_any(path, true, &mut |archived| {
        for pkg in archived.catalog.packages.iter() {
            let is_aur = matches!(pkg.key.backend, rig_core::identity::ArchivedBackendId::Aur);
            let is_flatpak = matches!(
                pkg.key.backend,
                rig_core::identity::ArchivedBackendId::Flatpak
            );
            let is_snap = matches!(pkg.key.backend, rig_core::identity::ArchivedBackendId::Snap);
            if want_aur && !pkg.foreign && !is_aur {
                continue;
            }
            if want_flatpak && !is_flatpak {
                continue;
            }
            if !only_installed && !include_all && !want_aur && !want_flatpak && is_flatpak {
                continue;
            }
            if only_installed && !pkg.installed {
                continue;
            }
            if only_updates && !pkg.has_update {
                continue;
            }
            let name = pkg.key.name.as_str();
            let desc = pkg.desc.as_str();
            let matched = if only_installed {
                entry_matches(&pkg.key.backend, name, desc)
            } else {
                match pkg.key.backend {
                    rig_core::identity::ArchivedBackendId::Flatpak
                    | rig_core::identity::ArchivedBackendId::Snap => {
                        entry_matches(&pkg.key.backend, name, desc)
                    }
                    _ => name_matches(name),
                }
            };
            if !matched {
                continue;
            }
            let candidate = if aur_prefix.is_some() {
                format!("aur/{name}")
            } else if flatpak_prefix.is_some() || (only_installed && !want_flatpak && is_flatpak) {
                format!("flatpak/{name}")
            } else if only_installed && is_snap {
                format!("snap/{name}")
            } else {
                name.to_owned()
            };
            let display_desc = entry_display_desc(&pkg.key.backend, desc);
            let summary = entry_summary(&pkg.key.backend, desc);
            if !emitter.emit_with_summary(candidate, display_desc, summary) {
                break;
            }
        }
    });

    // For `remove` / `files`, also stream installed Flatpak & Snap packages from
    // `installed-extras.rkyv` (written on TUI startup; zero subprocess/network calls).
    if only_installed
        && !want_aur
        && !emitter.pipe_broken
        && let Some(p) = extras_cache_path.as_deref()
        && p.is_file()
    {
        with_cache_any(p, false, &mut |archived| {
            for pkg in archived.catalog.packages.iter() {
                if !pkg.installed {
                    continue;
                }
                let is_flatpak = matches!(
                    pkg.key.backend,
                    rig_core::identity::ArchivedBackendId::Flatpak
                );
                let is_snap =
                    matches!(pkg.key.backend, rig_core::identity::ArchivedBackendId::Snap);
                if want_flatpak && !is_flatpak {
                    continue;
                }
                let name = pkg.key.name.as_str();
                let desc = pkg.desc.as_str();
                if !entry_matches(&pkg.key.backend, name, desc) {
                    continue;
                }
                let candidate = if flatpak_prefix.is_some() || (!want_flatpak && is_flatpak) {
                    format!("flatpak/{name}")
                } else if is_snap {
                    format!("snap/{name}")
                } else {
                    name.to_owned()
                };
                let display_desc = entry_display_desc(&pkg.key.backend, desc);
                let summary = entry_summary(&pkg.key.backend, desc);
                if !emitter.emit_with_summary(candidate, display_desc, summary) {
                    break;
                }
            }
        });
    }

    if include_all && !only_installed && !only_updates && !emitter.pipe_broken {
        if is_arch
            && let Some(p) = aur_cache_path.as_deref()
            && p.is_file()
        {
            with_cache_any(p, false, &mut |archived| {
                for pkg in archived.catalog.packages.iter() {
                    let name = pkg.key.name.as_str();
                    let desc = pkg.desc.as_str();
                    if entry_matches(&pkg.key.backend, name, desc)
                        && !emitter.emit_with_summary(
                            name.to_owned(),
                            entry_display_desc(&pkg.key.backend, desc),
                            entry_summary(&pkg.key.backend, desc),
                        )
                    {
                        break;
                    }
                }
            });
        }
        if has_flatpak
            && !emitter.pipe_broken
            && let Some(p) = flatpak_cache_path.as_deref()
            && p.is_file()
        {
            with_cache_any(p, false, &mut |archived| {
                for pkg in archived.catalog.packages.iter() {
                    let name = pkg.key.name.as_str();
                    let desc = pkg.desc.as_str();
                    if entry_matches(&pkg.key.backend, name, desc)
                        && !emitter.emit_with_summary(
                            name.to_owned(),
                            entry_display_desc(&pkg.key.backend, desc),
                            entry_summary(&pkg.key.backend, desc),
                        )
                    {
                        break;
                    }
                }
            });
        }
    }
    emitter.finish();
}

pub(super) struct ParsedCompleteArgs<'a> {
    pub(super) aur_only: bool,
    pub(super) flatpak_only: bool,
    pub(super) include_all: bool,
    pub(super) describe: bool,
    pub(super) with_summary: bool,
    pub(super) positionals: Vec<&'a str>,
    pub(super) active_flag: Option<(&'a str, &'a str)>,
}

pub(super) fn parse_complete_args<'a>(
    raw_args: &'a [String],
    is_arch: bool,
    has_flatpak: bool,
) -> ParsedCompleteArgs<'a> {
    let mut aur_only = false;
    let mut flatpak_only = false;
    let mut include_all = false;
    let mut describe = false;
    let mut with_summary = false;
    let mut positionals: Vec<&'a str> = Vec::new();
    let mut pending_backend_flag = false;
    let mut skip_value = false;
    let mut after_double_dash = false;
    let last_idx = raw_args.len().saturating_sub(1);

    let apply_backend_value = |val: &str, aur_only: &mut bool, flatpak_only: &mut bool| {
        if val.eq_ignore_ascii_case("aur") && is_arch {
            *aur_only = true;
            *flatpak_only = false;
        } else if val.eq_ignore_ascii_case("flatpak") && has_flatpak {
            *flatpak_only = true;
            *aur_only = false;
        }
    };

    for (idx, arg) in raw_args.iter().enumerate() {
        if pending_backend_flag {
            pending_backend_flag = false;
            apply_backend_value(arg.as_str(), &mut aur_only, &mut flatpak_only);
            continue;
        }
        if skip_value {
            skip_value = false;
            continue;
        }
        let s = arg.as_str();
        if s == "--" && !after_double_dash {
            // Trailing `--` is the user's current flag prefix (clap strips the outer `--`
            // separator before passing `args` into `Commands::Complete`).
            if idx == last_idx {
                let scope = positionals.first().copied().unwrap_or("");
                return ParsedCompleteArgs {
                    aur_only,
                    flatpak_only,
                    include_all,
                    describe,
                    with_summary,
                    positionals,
                    active_flag: Some((scope, s)),
                };
            }
            after_double_dash = true;
            continue;
        }
        if let Some(val) = s
            .strip_prefix("--backend=")
            .or_else(|| s.strip_prefix("--source="))
        {
            apply_backend_value(val, &mut aur_only, &mut flatpak_only);
            continue;
        }
        match s {
            "--describe" => {
                describe = true;
            }
            "--with-summary" => {
                with_summary = true;
            }
            "--aur" if is_arch => {
                aur_only = true;
                flatpak_only = false;
            }
            "--flatpak" if has_flatpak => {
                flatpak_only = true;
                aur_only = false;
            }
            "--all" if is_arch || has_flatpak => include_all = true,
            "--backend" | "--source" => {
                if idx == last_idx {
                    let scope = positionals.first().copied().unwrap_or("");
                    return ParsedCompleteArgs {
                        aur_only,
                        flatpak_only,
                        include_all,
                        describe,
                        with_summary,
                        positionals,
                        active_flag: Some((scope, s)),
                    };
                }
                pending_backend_flag = true;
            }
            "--theme" | "--icons" | "--color" | "--config" | "--aur-helper" | "--limit" => {
                if idx == last_idx {
                    let scope = positionals.first().copied().unwrap_or("");
                    return ParsedCompleteArgs {
                        aur_only,
                        flatpak_only,
                        include_all,
                        describe,
                        with_summary,
                        positionals,
                        active_flag: Some((scope, s)),
                    };
                }
                skip_value = true;
            }
            s if s.starts_with('-') => {
                if idx == last_idx {
                    let scope = positionals.first().copied().unwrap_or("");
                    return ParsedCompleteArgs {
                        aur_only,
                        flatpak_only,
                        include_all,
                        describe,
                        with_summary,
                        positionals,
                        active_flag: Some((scope, s)),
                    };
                }
            }
            s => positionals.push(s),
        }
    }

    ParsedCompleteArgs {
        aur_only,
        flatpak_only,
        include_all,
        describe,
        with_summary,
        positionals,
        active_flag: None,
    }
}

fn emit_matching_flags<W: Write>(
    scope: &str,
    prefix: &str,
    is_arch: bool,
    has_flatpak: bool,
    out: &mut W,
) {
    let show_all = is_arch || has_flatpak;
    let flags: Vec<&str> = match scope {
        "install" | "remove" | "update" => {
            let mut f = Vec::new();
            if is_arch {
                f.push("--aur");
            }
            if has_flatpak {
                f.push("--flatpak");
            }
            if show_all {
                f.push("--all");
            }
            f.extend(["--dry-run", "--yes", "--help"]);
            f
        }
        "search" | "info" => {
            let mut f = Vec::new();
            if is_arch {
                f.push("--aur");
            }
            if has_flatpak {
                f.push("--flatpak");
            }
            if show_all {
                f.push("--all");
            }
            f.push("--help");
            f
        }
        "list" => {
            let mut f = Vec::new();
            if is_arch {
                f.push("--aur");
            }
            if has_flatpak {
                f.push("--flatpak");
            }
            if show_all {
                f.push("--all");
            }
            f.extend([
                "--installed",
                "--updates",
                "--orphans",
                "--explicit",
                "--foreign",
                "--info",
                "-i",
                "--json",
                "--help",
            ]);
            f
        }
        "status" => vec!["--offline", "--no-updates", "--updates", "--json", "--help"],
        "self-update" => vec!["--check", "--dry-run", "--yes", "--json", "--help"],
        "setup" => vec!["--dry-run", "--yes", "--help"],
        "exec" => vec!["--interactive", "--help"],
        "doctor" => vec!["--json", "--help"],
        "history" => vec!["--limit", "--json", "--help"],
        "clean" => {
            let mut f = vec!["--cache", "--orphans"];
            if is_arch {
                f.extend(["--uninstalled", "--aur-cache", "--keep"]);
            }
            if has_flatpak {
                f.push("--flatpak");
            }
            f.extend([
                "--rig-cache",
                "--all",
                "--dry-run",
                "--yes",
                "--json",
                "--help",
            ]);
            f
        }
        "app" => vec!["--json", "--dry-run", "--yes", "--help"],
        "export" => {
            let mut f = vec![
                "--explicit",
                "--include-deps",
                "--no-snap",
                "--no-local-apps",
                "--json",
                "--plain",
                "--output",
                "--interactive",
                "--help",
            ];
            if is_arch {
                f.push("--no-aur");
            }
            if has_flatpak {
                f.push("--no-flatpak");
            }
            f
        }
        "config" => vec!["--force", "--help"],
        _ => {
            let mut f = Vec::new();
            if is_arch {
                f.push("--aur");
                f.push("--official");
                f.push("--aur-helper");
            }
            if show_all {
                f.push("--all");
            }
            f.extend([
                "--backends",
                "--json",
                "--backend",
                "--theme",
                "--icons",
                "--color",
                "--reduced-motion",
                "--config",
                "--help",
                "--version",
            ]);
            f
        }
    };
    for f in flags {
        if f.starts_with(prefix) {
            let _ = writeln!(out, "{f}");
        }
    }
}
