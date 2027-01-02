use std::io::{self, BufRead, IsTerminal, Write};
use std::path::Path;

use rig_backends::{
    ArchBackend, AurBackend, Backend, BackendError, ExecOpts, FlatpakBackend, QueryContext,
    SnapBackend, SourceStamp,
};
use rig_core::{
    AurHelperMode, BackendId, Catalog, Config, MissingSourceKind, Package, PkgKey, PkgScope,
    SearchConfig, Tab, TxRequest, parse_query,
};
use rig_exec::find_in_path;
use rig_tui::{ChipFilter, NucleoSearchEngine, SearchEngine};
use tokio_util::sync::CancellationToken;

use crate::catalog_service::{
    CachedAurHit, CliListOpts, CliTxOpts, CliTxOutcome, HostBackends, LockDecision, TargetRoute,
    classify_target_route, confirm_cli_plan, empty_prefix_error, evaluate_lock,
    format_not_found_error, format_plan_marker_label, is_pkg_not_found_msg, load_aur_catalog_cli,
    load_or_sync_catalog, looks_like_flatpak_app_id, lookup_aur_cached, print_pkg_detail,
    print_plan_summary, print_recovery_hint, protected_targets_for_plan, resolve_pkg_keys,
    run_cli_non_arch_tx, run_cli_tx, spawn_and_stream_pty_with_tail, try_load_warm_catalog,
    validate_remove_all_targets, wrap_command_with_privilege,
};
use crate::cli::CompletionShell;
use crate::cli_style::{
    BOLD_GREEN, CYAN, DIM, Tone, eprintln_conflict, eprintln_error, eprintln_note,
    eprintln_warning, fmt_cancelled, fmt_count, fmt_heading, fmt_kv, fmt_list_row, fmt_note_line,
    fmt_pkg_id, fmt_prompt, fmt_search_row, fmt_section, fmt_status, fmt_try_line,
    fmt_warning_line, paint, stderr_styled, stdout_styled,
};

/// Returns `true` if `pkg` exists in an enabled Arch sync repository (`pacman -Si`).
#[must_use]
pub fn is_pkg_in_pacman_repo(pkg: &str) -> bool {
    let Some(pacman) = find_in_path("pacman") else {
        return false;
    };
    std::process::Command::new(pacman)
        .args(["--color", "never", "-Si", "--", pkg])
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Checks prerequisites needed to build `paru`/`yay` from AUR git when absent from sync repos.
pub fn validate_aur_helper_git_prereqs() -> Result<(), String> {
    let mut missing = Vec::new();
    if find_in_path("git").is_none() {
        missing.push("git");
    }
    if find_in_path("makepkg").is_none() {
        missing.push("base-devel (makepkg)");
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "Cannot build AUR helper yet; missing {}. Run: rig install base-devel git",
            missing.join(" and ")
        ))
    }
}

/// Interactive CLI prompt when an optional source (AUR helper or Flatpak) is missing.
/// Returns `Ok(true)` if the user chose to install it and installation succeeded.
pub async fn prompt_missing_source_cli(
    kind: MissingSourceKind,
    backends: &HostBackends,
    cfg: &mut Config,
    config_file: Option<&Path>,
    cache_file: Option<&Path>,
    distro_id: &str,
    opts: CliTxOpts,
) -> color_eyre::Result<bool> {
    let already_ignored = match kind {
        MissingSourceKind::AurHelper => cfg.general.ignore_missing_aur_helper,
        MissingSourceKind::Flatpak => cfg.general.ignore_missing_flatpak,
    };
    let name = kind.display_name();
    if already_ignored || !io::stdin().is_terminal() || !io::stdout().is_terminal() || opts.yes {
        eprintln_note(&format!("{name} is not installed."));
        return Ok(false);
    }

    eprintln!(
        "{}",
        fmt_note_line(
            &format!("{name} is not installed on this system."),
            stderr_styled()
        )
    );
    eprint!(
        "{}",
        fmt_prompt(
            "Install it now?",
            "[y] Yes / [n] No / [i] Ignore (don't ask again):",
            stderr_styled()
        )
    );
    let _ = io::stderr().flush();
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    match line.trim().to_ascii_lowercase().as_str() {
        "i" | "ignore" => {
            match kind {
                MissingSourceKind::AurHelper => cfg.general.ignore_missing_aur_helper = true,
                MissingSourceKind::Flatpak => cfg.general.ignore_missing_flatpak = true,
            }
            if let Some(p) = config_file
                && let Err(err) = crate::config_io::save_ignore_missing_source(p, kind, true)
            {
                eprintln_warning(&format!("could not save ignore preference: {err}"));
            }
            eprintln!(
                "{}",
                fmt_note_line(
                    &format!("Okay, rig won't prompt again about {name}."),
                    stderr_styled()
                )
            );
            Ok(false)
        }
        "y" | "yes" => match kind {
            MissingSourceKind::Flatpak => {
                let outcome = if let Some(arch) = &backends.arch {
                    run_cli_tx(
                        arch,
                        backends.aur.as_deref(),
                        cache_file,
                        None,
                        distro_id,
                        cfg,
                        |_| TxRequest {
                            install: vec![PkgKey::new(
                                BackendId::Arch,
                                "",
                                PkgScope::System,
                                "flatpak",
                            )],
                            remove: Vec::new(),
                            upgrade: false,
                        },
                        CliTxOpts {
                            dry_run: false,
                            yes: false,
                            ..opts
                        },
                    )
                    .await?
                } else if let Some(apt) = &backends.apt {
                    run_cli_non_arch_tx(
                        apt.as_ref(),
                        Some(apt.as_ref()),
                        None,
                        cfg,
                        TxRequest {
                            install: vec![PkgKey::new(
                                BackendId::Apt,
                                "apt",
                                PkgScope::System,
                                "flatpak",
                            )],
                            remove: Vec::new(),
                            upgrade: false,
                        },
                        CliTxOpts {
                            dry_run: false,
                            yes: false,
                            ..opts
                        },
                    )
                    .await?
                } else if let Some(dnf) = &backends.dnf {
                    run_cli_non_arch_tx(
                        dnf.as_ref(),
                        None,
                        None,
                        cfg,
                        TxRequest {
                            install: vec![PkgKey::new(
                                BackendId::Dnf,
                                "dnf",
                                PkgScope::System,
                                "flatpak",
                            )],
                            remove: Vec::new(),
                            upgrade: false,
                        },
                        CliTxOpts {
                            dry_run: false,
                            yes: false,
                            ..opts
                        },
                    )
                    .await?
                } else {
                    eprintln_error("no supported native package manager to install Flatpak.");
                    return Ok(false);
                };
                Ok(outcome.exit_code == 0)
            }
            MissingSourceKind::AurHelper => {
                let Some(arch) = &backends.arch else {
                    eprintln_error("AUR is only available on Arch-based Linux distributions.");
                    return Ok(false);
                };
                eprint!(
                    "{}",
                    fmt_prompt(
                        "Which AUR helper do you want?",
                        "[1] paru (default) / [2] yay:",
                        stderr_styled()
                    )
                );
                let _ = io::stderr().flush();
                let mut choice = String::new();
                io::stdin().lock().read_line(&mut choice)?;
                let (helper_name, mode) = match choice.trim().to_ascii_lowercase().as_str() {
                    "2" | "yay" => ("yay", AurHelperMode::Yay),
                    _ => ("paru", AurHelperMode::Paru),
                };
                let code = if is_pkg_in_pacman_repo(helper_name) {
                    run_cli_tx(
                        arch,
                        backends.aur.as_deref(),
                        cache_file,
                        None,
                        distro_id,
                        cfg,
                        |_| TxRequest {
                            install: vec![PkgKey::new(
                                BackendId::Arch,
                                "",
                                PkgScope::System,
                                helper_name,
                            )],
                            remove: Vec::new(),
                            upgrade: false,
                        },
                        CliTxOpts {
                            dry_run: false,
                            yes: false,
                            ..opts
                        },
                    )
                    .await?
                    .exit_code
                } else {
                    if let Err(msg) = validate_aur_helper_git_prereqs() {
                        eprintln_error(&msg);
                        return Ok(false);
                    }
                    let script = format!(
                        "set -e; d=$(mktemp -d); trap 'rm -rf \"$d\"' EXIT; \
                         git clone https://aur.archlinux.org/{helper_name}.git \"$d/{helper_name}\"; \
                         cd \"$d/{helper_name}\"; makepkg -si"
                    );
                    let cmd = rig_backends::CommandSpec {
                        program: "/bin/sh".to_owned(),
                        args: vec!["-c".to_owned(), script],
                        env: Vec::new(),
                        needs_root: false,
                    };
                    execute_unprivileged_cmd(&cmd, cfg, opts.no_color, true, None, "").await?
                };
                if code == 0
                    && let Some(p) = config_file
                {
                    let _ = crate::config_io::save_aur_helper_preference(p, mode);
                    cfg.general.aur_helper = mode;
                }
                Ok(code == 0)
            }
        },
        _ => {
            eprintln!(
                "{}",
                fmt_note_line(
                    &format!("Skipping installation ({name} remains unavailable)."),
                    stderr_styled()
                )
            );
            Ok(false)
        }
    }
}

/// Returns the rendered shell completion script for the target shell.
pub fn completion_script(shell: CompletionShell, is_arch: bool, has_flatpak: bool) -> String {
    match shell {
        CompletionShell::Zsh => render_zsh_completion(is_arch, has_flatpak),
        CompletionShell::Bash => BASH_COMPLETION.to_owned(),
        CompletionShell::Fish => FISH_COMPLETION.to_owned(),
    }
}

/// Emits clean, dependency-free shell completion scripts wired to `rig __complete`.
pub fn print_shell_completion(shell: CompletionShell, is_arch: bool, has_flatpak: bool) {
    print!("{}", completion_script(shell, is_arch, has_flatpak));
}

fn render_zsh_completion(is_arch: bool, has_flatpak: bool) -> String {
    let search_desc = match (is_arch, has_flatpak) {
        (true, _) => "Search packages (--aur, --all)",
        (false, true) => "Search packages (--all)",
        (false, false) => "Search packages",
    };
    let scope_case = match (is_arch, has_flatpak) {
        (true, true) => {
            "      --aur|--flatpak|--all) scope_flags+=(\"${words[i]}\") ;;\n      --backend|--source) if (( i + 1 < CURRENT )); then scope_flags+=(\"${words[i]}\" \"${words[i+1]}\"); (( i++ )); fi ;;\n      --backend=*|--source=*) scope_flags+=(\"${words[i]}\") ;;\n"
        }
        (true, false) => {
            "      --aur|--all) scope_flags+=(\"${words[i]}\") ;;\n      --backend|--source) if (( i + 1 < CURRENT )); then scope_flags+=(\"${words[i]}\" \"${words[i+1]}\"); (( i++ )); fi ;;\n      --backend=*|--source=*) scope_flags+=(\"${words[i]}\") ;;\n"
        }
        (false, true) => {
            "      --flatpak|--all) scope_flags+=(\"${words[i]}\") ;;\n      --backend|--source) if (( i + 1 < CURRENT )); then scope_flags+=(\"${words[i]}\" \"${words[i+1]}\"); (( i++ )); fi ;;\n      --backend=*|--source=*) scope_flags+=(\"${words[i]}\") ;;\n"
        }
        (false, false) => {
            "      --backend|--source) if (( i + 1 < CURRENT )); then scope_flags+=(\"${words[i]}\" \"${words[i+1]}\"); (( i++ )); fi ;;\n      --backend=*|--source=*) scope_flags+=(\"${words[i]}\") ;;\n"
        }
    };
    let config_desc = if is_arch {
        "Inspect, check, edit config (and choose AUR helper)"
    } else {
        "Inspect, check, edit config.toml"
    };
    let preview_case = match (is_arch, has_flatpak) {
        (true, true) => {
            "        case \" ${(j: :)scope_flags} \" in\n          *\" --all \"*) _rig_prev='rig info --all -- {1} 2>/dev/null || echo {1}' ;;\n          *flatpak*) _rig_prev='rig info --flatpak -- {1} 2>/dev/null || rig info --all -- {1} 2>/dev/null || echo {1}' ;;\n          *aur*) _rig_prev='rig info --aur -- {1} 2>/dev/null || echo {1}' ;;\n          *) _rig_prev='rig info -- {1} 2>/dev/null || rig info --all -- {1} 2>/dev/null || echo {1}' ;;\n        esac\n"
        }
        (true, false) => {
            "        case \" ${(j: :)scope_flags} \" in\n          *\" --all \"*) _rig_prev='rig info --all -- {1} 2>/dev/null || echo {1}' ;;\n          *aur*) _rig_prev='rig info --aur -- {1} 2>/dev/null || echo {1}' ;;\n          *) _rig_prev='rig info -- {1} 2>/dev/null || rig info --all -- {1} 2>/dev/null || echo {1}' ;;\n        esac\n"
        }
        (false, true) => {
            "        case \" ${(j: :)scope_flags} \" in\n          *\" --all \"*) _rig_prev='rig info --all -- {1} 2>/dev/null || echo {1}' ;;\n          *flatpak*) _rig_prev='rig info --flatpak -- {1} 2>/dev/null || rig info --all -- {1} 2>/dev/null || echo {1}' ;;\n          *) _rig_prev='rig info -- {1} 2>/dev/null || rig info --all -- {1} 2>/dev/null || echo {1}' ;;\n        esac\n"
        }
        (false, false) => "        _rig_prev='rig info -- {1} 2>/dev/null || echo {1}'\n",
    };
    let prefix_pat = match (is_arch, has_flatpak) {
        (true, true) => "(flatpak|aur|snap)",
        (true, false) => "(aur|snap)",
        (false, true) => "(flatpak|snap)",
        (false, false) => "snap",
    };
    ZSH_COMPLETION
        .replace("__SEARCH_DESC__", search_desc)
        .replace("__CONFIG_DESC__", config_desc)
        .replace("__SCOPE_CASE__", scope_case)
        .replace("__PREVIEW_CASE__", preview_case)
        .replace("__PREFIX_PAT__", prefix_pat)
}

const ZSH_COMPLETION: &str = r#"#compdef rig
# Zsh completion for rig (v2). Install to a directory in $fpath, e.g.:
#   mkdir -p ~/.local/share/zsh/site-functions
#   rig completions zsh > ~/.local/share/zsh/site-functions/_rig

_rig() {
  local -a subcommands flags candidates
  local cur="${words[CURRENT]}"
  local cmd=""
  local -a scope_flags=()
  local i
  for (( i = 2; i < CURRENT; i++ )); do
    case "${words[i]}" in
__SCOPE_CASE__      -*) ;;
      *)
        if [[ -z "$cmd" ]]; then
          cmd="${words[i]}"
        fi
        ;;
    esac
  done

  if (( CURRENT == 2 )) && [[ "$cur" != -* ]]; then
    subcommands=(
      'search:__SEARCH_DESC__'
      'list:List packages with optional filters'
      'info:Show package details'
      'install:Install packages (shows a plan first)'
      'remove:Remove installed packages'
      'update:Upgrade installed packages'
      'clean:Clean package cache, orphans, and stale caches'
      'app:Manage user-installed AppImages and tarballs'
      'files:List files installed by a package'
      'owns:Show which package owns a file path'
      'export:Export installed package names'
      'history:Show recent rig transactions'
      'status:Show package counts, sizes, updates, and system metrics'
      'self-update:Manually check for or apply a SHA-256 verified update'
      'doctor:Diagnose backends, locks, cache, and tools'
      'config:__CONFIG_DESC__'
      'setup:Detect OS, install optional helpers/backends, init config, and install completions'
      'completions:Print shell completion script'
    )
    _describe -t commands 'rig commands' subcommands
    return
  fi

  if [[ "$cur" == -* ]]; then
    candidates=(${(f)"$(command rig __complete -- ${cmd:+$cmd} "$cur" 2>/dev/null)"})
    if (( ${#candidates} )); then
      compadd -Q -a candidates
    fi
    return
  fi

  case "$cmd" in
    completions)
      candidates=(zsh bash fish)
      _describe -t values 'shells' candidates
      ;;
    install|remove|info|search|update)
      local -a raw described plain
      local line val desc
      raw=(${(f)"$(command rig __complete --describe --with-summary -- "$cmd" "${scope_flags[@]}" "$cur" 2>/dev/null)"})
      # Bypass compadd/fzf-tab's pure-zsh loop on large catalogs (>2000 entries:
      # >25s in fzf-tab vs ~0.1s piped straight to fzf).
      if (( ${#raw} > 2000 )) && (( $+commands[fzf] )) && [[ -r /dev/tty && -w /dev/tty ]]; then
        local _rig_prev _rig_picked _rig_q="$cur"
        if [[ "$_rig_q" == __PREFIX_PAT__/* ]]; then
          _rig_q="${_rig_q#*/}"
        fi
__PREVIEW_CASE__        _rig_picked="$(command rig __complete --describe --with-summary -- "$cmd" "${scope_flags[@]}" "$cur" 2>/dev/null | command awk -F'\t' '{ if ($2 != "") { disp = $2; if ($3 != "") disp = disp " \033[2m· " $3 "\033[0m"; print $1 "\t" disp } else { print $1 "\t" $1 } }' | command fzf --ansi --exact --tiebreak=begin,length --height=60% --layout=reverse --border=rounded --delimiter=$'\t' --with-nth=2 --query="$_rig_q" --preview-window='right:45%:wrap,<50(down:40%:wrap)' --preview="$_rig_prev")"
        _ftb_finish=1
        if [[ -n "$_rig_picked" ]]; then
          builtin compadd -Q -U -- "${_rig_picked%%$'\t'*}"
        fi
        return
      fi
      described=(${(M)raw:#*$'\t'*})
      plain=(${raw:#*$'\t'*})
      if (( ${#described} )); then
        local -a _rig_vals=() _rig_disp=()
        local rest _rig_strip=""
        if [[ "$cur" == __PREFIX_PAT__/* ]]; then
          _rig_strip="${cur%%/*}/"
          compset -P "${_rig_strip}"
        fi
        for line in "${described[@]}"; do
          val="${line%%$'\t'*}"
          [[ -n "$_rig_strip" ]] && val="${val#$_rig_strip}"
          rest="${line#*$'\t'}"
          desc="${rest%%$'\t'*}"
          _rig_vals+=("$val")
          _rig_disp+=("$desc")
        done
        compadd -Q -U -l -P "$_rig_strip" -d _rig_disp -a _rig_vals
      fi
      if (( ${#plain} )); then
        compadd -Q -a plain
      fi
      ;;
    *)
      _files
      ;;
  esac
}

if [[ "${funcstack[1]-}" == _rig ]]; then
  _rig "$@"
elif (( $+functions[compdef] )); then
  compdef _rig rig
fi
"#;

const BASH_COMPLETION: &str = r#"# Bash completion for rig (v2). Install to:
#   mkdir -p ~/.local/share/bash-completion/completions
#   rig completions bash > ~/.local/share/bash-completion/completions/rig

_rig_completions() {
  local cur="${COMP_WORDS[COMP_CWORD]}"
  local -a args=()
  local i
  for ((i = 1; i <= COMP_CWORD; i++)); do
    args+=("${COMP_WORDS[i]}")
  done
  local -a candidates=()
  mapfile -t candidates < <(command rig __complete -- "${args[@]}" 2>/dev/null)
  COMPREPLY=("${candidates[@]}")
}

complete -F _rig_completions rig
"#;

const FISH_COMPLETION: &str = r#"# Fish completion for rig (v2). Install to:
#   mkdir -p ~/.config/fish/completions
#   rig completions fish > ~/.config/fish/completions/rig.fish

function __rig_complete_args
  set -l tokens (commandline -opc) (commandline -ct)
  set -e tokens[1]
  command rig __complete -- $tokens 2>/dev/null
end

complete -c rig -f -a '(__rig_complete_args)'
"#;

fn format_source_tag(key: &PkgKey) -> String {
    match key.backend {
        BackendId::Aur => format!("aur/{}", key.name),
        BackendId::Flatpak => {
            let scope = if key.scope == PkgScope::User {
                " [user]"
            } else {
                ""
            };
            if key.repo.is_empty() {
                format!("flatpak/{}{scope}", key.name)
            } else {
                format!("{}/{}{scope}", key.repo, key.name)
            }
        }
        BackendId::Snap => format!("snap/{}", key.name),
        _ => {
            if key.repo.is_empty() {
                key.name.to_string()
            } else {
                format!("{}/{}", key.repo, key.name)
            }
        }
    }
}

fn search_catalog_sync(catalog: &Catalog, search_cfg: SearchConfig, query: &str) -> Vec<Package> {
    let ast = parse_query(query);
    let mut engine = NucleoSearchEngine::with_config(std::sync::Arc::new(|| {}), search_cfg);
    engine.set_catalog(catalog);
    let mut outcome = engine.query(catalog, Tab::Install, &ChipFilter::All, &ast, 50);
    while outcome.running {
        std::thread::sleep(std::time::Duration::from_millis(2));
        outcome = engine.tick(catalog, Tab::Install, &ChipFilter::All, &ast, 20);
    }
    outcome
        .indices
        .into_iter()
        .take(50)
        .map(|idx| catalog.packages[idx].clone())
        .collect()
}

/// Queries official repos, AUR, and Flatpak concurrently and prints grouped matches.
#[allow(clippy::too_many_arguments)]
pub async fn run_cli_all_search(
    primary: Option<&dyn Backend>,
    aur: Option<&AurBackend>,
    flatpak: Option<&FlatpakBackend>,
    snap: Option<&SnapBackend>,
    stamps: Vec<SourceStamp>,
    cache_file: Option<&Path>,
    distro_id: &str,
    search_cfg: SearchConfig,
    query: &str,
) -> color_eyre::Result<()> {
    let cancel = CancellationToken::new();
    let native_fut = async {
        match primary {
            Some(b) => load_or_sync_catalog(b, stamps, cache_file, distro_id, &cancel)
                .await
                .map(|cat| search_catalog_sync(&cat, search_cfg.clone(), query)),
            None => Ok(Vec::new()),
        }
    };
    let aur_fut = async {
        match aur {
            Some(a) => match load_aur_catalog_cli(cache_file, &cancel).await {
                Ok((pkgs, from_stale, offline_reason)) => {
                    if from_stale && let Some(reason) = offline_reason {
                        let _ = writeln!(io::stderr(), "note: using cached AUR index ({reason})");
                    }
                    let cat = Catalog {
                        distro_id: "aur".into(),
                        packages: pkgs,
                        repo_counts: Vec::new(),
                    };
                    Ok(search_catalog_sync(&cat, search_cfg.clone(), query))
                }
                Err(_) => a.search_aur(query, &cancel).await,
            },
            None => Ok(Vec::new()),
        }
    };
    let flatpak_fut = async {
        match flatpak {
            Some(f) => f.search_flatpak(query, &cancel).await,
            None => Ok(Vec::new()),
        }
    };
    let snap_fut = async {
        match snap {
            Some(s) => s.search_snap(query, &cancel).await,
            None => Ok(Vec::new()),
        }
    };
    let (native_res, aur_res, flatpak_res, snap_res) =
        tokio::join!(native_fut, aur_fut, flatpak_fut, snap_fut);

    let styled = stdout_styled();
    let styled_err = stderr_styled();
    let mut total = 0usize;
    let mut out = io::stdout().lock();

    match native_res {
        Ok(pkgs) if !pkgs.is_empty() => {
            let _ = writeln!(out, "{}", fmt_section("Official", styled));
            for pkg in &pkgs {
                let tags: &[&str] = if pkg.installed { &["installed"] } else { &[] };
                let _ = writeln!(
                    out,
                    "{}",
                    fmt_search_row(
                        "  ",
                        &format_source_tag(&pkg.key),
                        &pkg.version,
                        tags,
                        &pkg.desc,
                        styled
                    )
                );
                total += 1;
            }
        }
        Err(err) => {
            let _ = writeln!(
                io::stderr(),
                "{}",
                fmt_warning_line(&format!("official search failed: {err}"), styled_err)
            );
        }
        _ => {}
    }

    match aur_res {
        Ok(pkgs) if !pkgs.is_empty() => {
            let _ = writeln!(out, "{}", fmt_section("AUR", styled));
            for pkg in pkgs.iter().take(40) {
                let tags: &[&str] = if pkg.installed { &["installed"] } else { &[] };
                let _ = writeln!(
                    out,
                    "{}",
                    fmt_search_row(
                        "  ",
                        &format_source_tag(&pkg.key),
                        &pkg.version,
                        tags,
                        &pkg.desc,
                        styled
                    )
                );
                total += 1;
            }
        }
        Err(err) => {
            let _ = writeln!(
                io::stderr(),
                "{}",
                fmt_warning_line(&format!("AUR search failed: {err}"), styled_err)
            );
        }
        _ => {}
    }

    match flatpak_res {
        Ok(pkgs) if !pkgs.is_empty() => {
            let _ = writeln!(out, "{}", fmt_section("Flatpak", styled));
            for pkg in pkgs.iter().take(40) {
                let _ = writeln!(
                    out,
                    "{}",
                    fmt_search_row(
                        "  ",
                        &format_source_tag(&pkg.key),
                        &pkg.version,
                        &[],
                        &pkg.desc,
                        styled
                    )
                );
                total += 1;
            }
        }
        Err(err) => {
            let _ = writeln!(
                io::stderr(),
                "{}",
                fmt_warning_line(&format!("Flatpak search failed: {err}"), styled_err)
            );
        }
        _ => {}
    }

    match snap_res {
        Ok(pkgs) if !pkgs.is_empty() => {
            let _ = writeln!(out, "{}", fmt_section("Snap", styled));
            for pkg in pkgs.iter().take(40) {
                let _ = writeln!(
                    out,
                    "{}",
                    fmt_search_row(
                        "  ",
                        &format_source_tag(&pkg.key),
                        &pkg.version,
                        &[],
                        &pkg.desc,
                        styled
                    )
                );
                total += 1;
            }
        }
        Err(err) => {
            let _ = writeln!(
                io::stderr(),
                "{}",
                fmt_warning_line(&format!("Snap search failed: {err}"), styled_err)
            );
        }
        _ => {}
    }

    let _ = writeln!(
        out,
        "{}",
        fmt_count(total, "matches across enabled sources", styled)
    );
    Ok(())
}

pub async fn run_cli_aur_list(aur: &AurBackend) -> color_eyre::Result<()> {
    let cancel = CancellationToken::new();
    let snap = aur.sync_snapshot(&QueryContext::new(), &cancel).await?;
    let styled = stdout_styled();
    let mut out = io::stdout().lock();
    for pkg in &snap.packages {
        let _ = writeln!(
            out,
            "{}",
            fmt_list_row(&format!("aur/{}", pkg.key.name), &pkg.version, None, styled)
        );
    }
    let _ = writeln!(
        out,
        "{}",
        fmt_count(
            snap.packages.len(),
            "installed AUR/foreign packages",
            styled
        )
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn run_cli_all_list(
    primary: Option<&dyn Backend>,
    aur: Option<&AurBackend>,
    flatpak: Option<&FlatpakBackend>,
    snap: Option<&SnapBackend>,
    stamps: Vec<SourceStamp>,
    cache_file: Option<&Path>,
    distro_id: &str,
    opts: CliListOpts,
) -> color_eyre::Result<()> {
    let cancel = CancellationToken::new();
    let ctx = QueryContext::new();
    let styled = stdout_styled();
    let mut out = io::stdout().lock();
    let mut count = 0usize;

    if let Some(b) = primary {
        let catalog = load_or_sync_catalog(b, stamps, cache_file, distro_id, &cancel).await?;
        for pkg in &catalog.packages {
            if opts.installed && !pkg.installed {
                continue;
            }
            if opts.updates && !pkg.has_update {
                continue;
            }
            if opts.orphans && !pkg.orphan {
                continue;
            }
            if opts.explicit && !(pkg.installed && pkg.explicit) {
                continue;
            }
            if opts.foreign && !pkg.foreign {
                continue;
            }
            let id = format!("{}/{}", pkg.key.repo, pkg.key.name);
            if writeln!(out, "{}", fmt_list_row(&id, &pkg.version, None, styled)).is_err() {
                return Ok(());
            }
            count += 1;
        }
    }

    if let Some(a) = aur
        && !opts.orphans
        && !opts.updates
        && let Ok(snap) = a.sync_snapshot(&ctx, &cancel).await
    {
        for pkg in &snap.packages {
            if opts.explicit && !pkg.explicit {
                continue;
            }
            let id = format!("aur/{}", pkg.key.name);
            if writeln!(out, "{}", fmt_list_row(&id, &pkg.version, None, styled)).is_err() {
                return Ok(());
            }
            count += 1;
        }
    }

    if let Some(f) = flatpak
        && !opts.orphans
        && !opts.updates
        && !opts.foreign
        && let Ok(snap) = f.sync_snapshot(&ctx, &cancel).await
    {
        for pkg in &snap.packages {
            let scope = (pkg.key.scope == PkgScope::User).then_some("user");
            let id = format!("flatpak:{}/{}", pkg.key.repo, pkg.key.name);
            if writeln!(out, "{}", fmt_list_row(&id, &pkg.version, scope, styled)).is_err() {
                return Ok(());
            }
            count += 1;
        }
    }

    if let Some(s) = snap
        && !opts.orphans
        && !opts.foreign
        && let Ok(listed) = s.sync_snapshot(&ctx, &cancel).await
    {
        for pkg in &listed.packages {
            if opts.updates && !pkg.has_update {
                continue;
            }
            let id = format!("snap/{}", pkg.key.name);
            if writeln!(out, "{}", fmt_list_row(&id, &pkg.version, None, styled)).is_err() {
                return Ok(());
            }
            count += 1;
        }
    }

    let _ = writeln!(out, "{}", fmt_count(count, "packages", styled));
    Ok(())
}

fn is_installed_via_pacman(pkg_name: &str) -> Option<bool> {
    let pacman = rig_exec::find_in_path("pacman")?;
    let status = std::process::Command::new(pacman)
        .args(["-Q", "--", pkg_name])
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .ok()?;
    Some(status.success())
}

fn print_cached_aur_hit(hit: &CachedAurHit) {
    let styled = stdout_styled();
    let installed = if hit.installed {
        true
    } else {
        is_installed_via_pacman(&hit.name).unwrap_or(false)
    };
    println!(
        "{}",
        fmt_kv(
            "",
            "Package",
            12,
            &fmt_pkg_id(&format!("aur/{}", hit.name), styled),
            styled
        )
    );
    if !hit.version.is_empty() {
        println!(
            "{}",
            fmt_kv(
                "",
                "Version",
                12,
                &paint(&hit.version, CYAN, styled),
                styled
            )
        );
    }
    if !hit.desc.is_empty() {
        println!("{}", fmt_kv("", "Description", 12, &hit.desc, styled));
    }
    let inst = if installed {
        fmt_status("yes", Tone::Ok, styled)
    } else {
        fmt_status("no", Tone::Muted, styled)
    };
    println!("{}", fmt_kv("", "Installed", 12, &inst, styled));
    println!(
        "{}",
        fmt_kv(
            "",
            "Metadata",
            12,
            &paint(
                "cached AUR catalog (24h TTL; full deps/URL on install or TUI inspect)",
                DIM,
                styled
            ),
            styled
        )
    );
}

pub async fn run_cli_info_aur(
    aur: &AurBackend,
    cache_file: Option<&Path>,
    package: &str,
) -> color_eyre::Result<()> {
    let name = package.strip_prefix("aur/").unwrap_or(package);
    if let Some(hit) = lookup_aur_cached(cache_file, name) {
        print_cached_aur_hit(&hit);
        return Ok(());
    }
    let cancel = CancellationToken::new();
    let key = PkgKey::new(BackendId::Aur, "aur", PkgScope::System, name);
    let detail = match aur.inspect(&key, &cancel).await {
        Ok(detail) => detail,
        Err(BackendError::Cancelled) => return Err(BackendError::Cancelled.into()),
        Err(err) => {
            let msg = err.to_string();
            if is_pkg_not_found_msg(&msg) {
                return Err(color_eyre::eyre::eyre!(
                    "Package '{name}' was not found in the AUR. Run 'rig info --all {name}' to search all enabled sources."
                ));
            }
            return Err(color_eyre::eyre::eyre!(
                "Could not inspect AUR package '{name}': {}",
                msg.strip_prefix("backend command failed: ").unwrap_or(&msg)
            ));
        }
    };
    print_pkg_detail(&key, detail);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn run_cli_info_all(
    primary: Option<&dyn Backend>,
    aur: Option<&AurBackend>,
    flatpak: Option<&FlatpakBackend>,
    snap: Option<&SnapBackend>,
    stamps: Vec<SourceStamp>,
    cache_file: Option<&Path>,
    distro_id: &str,
    package: &str,
) -> color_eyre::Result<()> {
    let cancel = CancellationToken::new();
    match classify_target_route(package, flatpak.is_some()) {
        TargetRoute::EmptyPrefix(prefix) => {
            return Err(color_eyre::eyre::eyre!(empty_prefix_error(prefix, "info")));
        }
        TargetRoute::Aur(name) => {
            let helper = aur.ok_or_else(|| {
                color_eyre::eyre::eyre!(
                    "No AUR helper (paru/yay) found in PATH. Run 'rig setup' to install or configure one."
                )
            })?;
            return run_cli_info_aur(helper, cache_file, name).await;
        }
        TargetRoute::Flatpak(rest) => {
            let fp = flatpak.ok_or_else(|| {
                color_eyre::eyre::eyre!(
                    "Flatpak is not installed on this system. Run 'rig setup' to install it, or omit the 'flatpak/' prefix for native packages."
                )
            })?;
            let key = PkgKey::new(BackendId::Flatpak, "flatpak", PkgScope::System, rest);
            let detail = match fp.inspect(&key, &cancel).await {
                Ok(detail) => detail,
                Err(BackendError::Cancelled) => return Err(BackendError::Cancelled.into()),
                Err(err) => {
                    let msg = err.to_string();
                    if msg.contains("not found in configured remotes") {
                        return Err(color_eyre::eyre::eyre!(
                            "Flatpak app '{rest}' was not found in configured remotes. Check the app ID spelling or run 'flatpak remotes'."
                        ));
                    }
                    return Err(color_eyre::eyre::eyre!(
                        "Could not inspect Flatpak app '{rest}': {msg}"
                    ));
                }
            };
            print_pkg_detail(&key, detail);
            return Ok(());
        }
        TargetRoute::Snap(rest) => {
            let s = snap.ok_or_else(|| {
                color_eyre::eyre::eyre!(
                    "Snap is not installed on this system. Install snapd to query 'snap/' packages, or omit the 'snap/' prefix for native packages."
                )
            })?;
            let key = PkgKey::new(BackendId::Snap, "snap", PkgScope::System, rest);
            let detail = match s.inspect(&key, &cancel).await {
                Ok(detail) => detail,
                Err(BackendError::Cancelled) => return Err(BackendError::Cancelled.into()),
                Err(err) => {
                    return Err(color_eyre::eyre::eyre!(
                        "Could not inspect Snap package '{rest}': {err}"
                    ));
                }
            };
            print_pkg_detail(&key, detail);
            return Ok(());
        }
        TargetRoute::ReverseDnsFlatpak(_) | TargetRoute::Default(_) => {}
    }

    let styled = stdout_styled();
    let mut found_any = false;
    let mut searched = Vec::new();
    if let Some(b) = primary {
        searched.push("official repos");
        let catalog = load_or_sync_catalog(b, stamps, cache_file, distro_id, &cancel).await?;
        if let Some(pkg) = catalog
            .packages
            .iter()
            .find(|p| p.key.name == package || format!("{}/{}", p.key.repo, p.key.name) == package)
            && let Ok(detail) = b.inspect(&pkg.key, &cancel).await
        {
            println!("{}", fmt_section("Official", styled));
            print_pkg_detail(&pkg.key, detail);
            found_any = true;
        }
    }
    if aur.is_some() {
        searched.push("AUR");
        if let Some(hit) = lookup_aur_cached(cache_file, package) {
            if found_any {
                println!();
            }
            println!("{}", fmt_section("AUR", styled));
            print_cached_aur_hit(&hit);
            found_any = true;
        }
    }
    if let Some(f) = flatpak {
        searched.push("Flatpak");
        let key = PkgKey::new(BackendId::Flatpak, "flatpak", PkgScope::System, package);
        if let Ok(detail) = f.inspect(&key, &cancel).await {
            if found_any {
                println!();
            }
            println!("{}", fmt_section("Flatpak", styled));
            print_pkg_detail(&key, detail);
            found_any = true;
        }
    }
    if let Some(s) = snap {
        searched.push("Snap");
        let key = PkgKey::new(BackendId::Snap, "snap", PkgScope::System, package);
        if let Ok(detail) = s.inspect(&key, &cancel).await {
            if found_any {
                println!();
            }
            println!("{}", fmt_section("Snap", styled));
            print_pkg_detail(&key, detail);
            found_any = true;
        }
    }
    if !found_any && let Some(a) = aur {
        let key = PkgKey::new(BackendId::Aur, "aur", PkgScope::System, package);
        if let Ok(detail) = a.inspect(&key, &cancel).await {
            println!("{}", fmt_section("AUR", styled));
            print_pkg_detail(&key, detail);
            found_any = true;
        }
    }
    if !found_any {
        return Err(color_eyre::eyre::eyre!(format_not_found_error(
            package,
            &searched,
            flatpak.is_none() && looks_like_flatpak_app_id(package),
        )));
    }
    Ok(())
}

/// Installs AUR packages directly (`rig install --aur <pkgs>`), validating existence first
/// and giving helpful official-repo or AUR suggestions when a name isn't in the AUR.
#[allow(clippy::too_many_arguments)]
pub async fn run_cli_install_aur(
    arch: Option<&ArchBackend>,
    aur: &AurBackend,
    cache_file: Option<&Path>,
    state_dir: Option<&Path>,
    cfg: &Config,
    packages: &[String],
    opts: CliTxOpts,
) -> color_eyre::Result<CliTxOutcome> {
    let cancel = CancellationToken::new();
    match evaluate_lock(&aur.check_locks()) {
        LockDecision::Clear => {}
        LockDecision::Warn(msg) => eprintln_warning(&msg),
        LockDecision::Block(lock_err) if !opts.dry_run => {
            eprintln_error(&lock_err.to_string());
            return Ok(CliTxOutcome::skipped(1));
        }
        LockDecision::Block(_) => {}
    }

    let mut warm_catalog = arch.and_then(|a| try_load_warm_catalog(&a.source_stamps(), cache_file));
    let mut keys = Vec::with_capacity(packages.len());
    for raw in packages {
        let name = raw.strip_prefix("aur/").unwrap_or(raw.as_str());
        let key = PkgKey::new(BackendId::Aur, "aur", PkgScope::System, name);
        match aur.inspect(&key, &cancel).await {
            Ok(_) => keys.push(key),
            Err(BackendError::Cancelled) => return Err(color_eyre::eyre::eyre!("cancelled")),
            Err(err) => {
                // Only refresh the official catalog on the error path so stale cache stamps
                // after an external pacman run still detect official-repo packages cleanly.
                if warm_catalog.is_none()
                    && let Some(a) = arch
                {
                    warm_catalog = load_or_sync_catalog(
                        a,
                        a.source_stamps(),
                        cache_file,
                        &crate::paths::detect_distro_id(),
                        &cancel,
                    )
                    .await
                    .ok()
                    .map(|c| (*c).clone());
                }
                if let Some(cat) = &warm_catalog
                    && let Some(official) = cat
                        .packages
                        .iter()
                        .find(|p| p.key.backend != BackendId::Aur && p.key.name == name)
                {
                    eprintln_error(&format!(
                        "'{name}' is not in the AUR — it is in the official repo ({}/{}).",
                        official.key.repo, official.key.name
                    ));
                    eprintln!(
                        "{}",
                        fmt_try_line(&format!("rig install {name}"), stderr_styled())
                    );
                    return Ok(CliTxOutcome::skipped(1));
                }
                let msg = err.to_string();
                if msg.to_ascii_lowercase().contains("not found") {
                    eprintln_error(&format!("'{name}' was not found in the AUR."));
                } else {
                    let clean = msg.strip_prefix("backend command failed: ").unwrap_or(&msg);
                    eprintln_error(&format!("could not find '{name}' in the AUR: {clean}"));
                }
                if let Ok(hits) = aur.search_aur(name, &cancel).await
                    && !hits.is_empty()
                {
                    let err_styled = stderr_styled();
                    eprintln!("{}", fmt_heading("Did you mean:", err_styled));
                    for h in hits.iter().take(6) {
                        eprintln!(
                            "{}",
                            fmt_search_row(
                                "  ",
                                &format!("aur/{}", h.key.name),
                                &h.version,
                                &[],
                                &h.desc,
                                err_styled
                            )
                        );
                    }
                }
                return Ok(CliTxOutcome::skipped(1));
            }
        }
    }

    let req = TxRequest {
        install: keys,
        remove: Vec::new(),
        upgrade: false,
    };
    let plan = aur.plan_tx(&req, &cancel).await?;
    print_plan_summary(&plan, opts.dry_run, opts.no_color);
    if !plan.conflicts.is_empty() {
        for c in &plan.conflicts {
            eprintln_conflict(c);
        }
        print_recovery_hint(BackendId::Aur, &plan.conflicts, opts.no_color);
        return Ok(CliTxOutcome::skipped(1));
    }
    if opts.dry_run {
        return Ok(CliTxOutcome::skipped(0));
    }
    if !confirm_cli_plan(&[], opts.yes, opts.no_color)? {
        tracing::info!(plan = %format_plan_marker_label(&plan), "CLI AUR install cancelled at confirmation prompt");
        return Ok(CliTxOutcome::skipped(1));
    }

    let interactive = !opts.yes && io::stdin().is_terminal();
    let cmd = aur.build_tx_command(
        &plan,
        &ExecOpts {
            interactive,
            no_color: opts.no_color,
        },
    );
    let label = format_plan_marker_label(&plan);
    let code = execute_unprivileged_cmd(&cmd, cfg, opts.no_color, true, state_dir, &label).await?;
    Ok(CliTxOutcome::ran(code))
}

/// Queries official repos, AUR, and Flatpak together (`rig install --all <pkgs>`),
/// disambiguating cleanly when multiple sources match.
#[allow(clippy::too_many_arguments)]
pub async fn run_cli_install_all(
    backends: &HostBackends,
    stamps: Vec<SourceStamp>,
    cache_file: Option<&Path>,
    state_dir: Option<&Path>,
    distro_id: &str,
    cfg: &Config,
    packages: &[String],
    opts: CliTxOpts,
) -> color_eyre::Result<CliTxOutcome> {
    let cancel = CancellationToken::new();
    let primary = backends.primary_backend();
    let catalog = match &primary {
        Some(b) => {
            Some(load_or_sync_catalog(b.as_ref(), stamps, cache_file, distro_id, &cancel).await?)
        }
        None => None,
    };

    let mut native_targets = Vec::new();
    let mut aur_targets = Vec::new();
    let mut flatpak_targets = Vec::new();
    let mut snap_targets = Vec::new();

    for raw in packages {
        if let TargetRoute::EmptyPrefix(prefix) =
            classify_target_route(raw, backends.flatpak.is_some())
        {
            return Err(color_eyre::eyre::eyre!(empty_prefix_error(
                prefix, "install"
            )));
        }
        if let Some(name) = raw.strip_prefix("aur/") {
            aur_targets.push(PkgKey::new(BackendId::Aur, "aur", PkgScope::System, name));
            continue;
        }
        if let Some(app_id) = raw.strip_prefix("flatpak/") {
            flatpak_targets.push(PkgKey::new(
                BackendId::Flatpak,
                "flatpak",
                cfg.general.flatpak_default_scope.to_pkg_scope(),
                app_id,
            ));
            continue;
        }
        if let Some(name) = raw.strip_prefix("snap/") {
            snap_targets.push(PkgKey::new(BackendId::Snap, "snap", PkgScope::System, name));
            continue;
        }
        if let Some((repo, name)) = raw.split_once('/') {
            if let Some(cat) = &catalog
                && let Some(pkg) = cat
                    .packages
                    .iter()
                    .find(|p| p.key.repo.eq_ignore_ascii_case(repo) && p.key.name == name)
            {
                native_targets.push(pkg.key.clone());
                continue;
            }
            if let Some(fp) = &backends.flatpak
                && let Ok(remotes) = fp.list_remotes(&cancel).await
                && let Some((_, scope)) = remotes
                    .iter()
                    .find(|(r, s)| {
                        r.eq_ignore_ascii_case(repo)
                            && *s == cfg.general.flatpak_default_scope.to_pkg_scope()
                    })
                    .or_else(|| remotes.iter().find(|(r, _)| r.eq_ignore_ascii_case(repo)))
            {
                flatpak_targets.push(PkgKey::new(BackendId::Flatpak, repo, *scope, name));
                continue;
            }
            native_targets.push(PkgKey::new(
                primary.as_ref().map_or(BackendId::Arch, |b| b.id()),
                repo,
                PkgScope::System,
                name,
            ));
            continue;
        }

        // Bare query: search official catalog, AUR, and Flatpak concurrently.
        let mut candidates: Vec<Package> = Vec::new();
        if let Some(cat) = &catalog {
            let exact: Vec<Package> = cat
                .packages
                .iter()
                .filter(|p| p.key.name.eq_ignore_ascii_case(raw))
                .cloned()
                .collect();
            if !exact.is_empty() {
                candidates.extend(exact);
            }
        }
        let aur_fut = async {
            match &backends.aur {
                Some(a) => a.search_aur(raw, &cancel).await.unwrap_or_default(),
                None => Vec::new(),
            }
        };
        let fp_fut = async {
            match &backends.flatpak {
                Some(f) => f.search_flatpak(raw, &cancel).await.unwrap_or_default(),
                None => Vec::new(),
            }
        };
        let (aur_matches, fp_matches) = tokio::join!(aur_fut, fp_fut);
        let aur_exact: Vec<Package> = aur_matches
            .iter()
            .filter(|p| p.key.name.eq_ignore_ascii_case(raw))
            .cloned()
            .collect();
        if !aur_exact.is_empty() {
            candidates.extend(aur_exact);
        }
        let fp_exact: Vec<Package> = fp_matches
            .iter()
            .filter(|p| p.key.name.eq_ignore_ascii_case(raw))
            .cloned()
            .collect();
        if !fp_exact.is_empty() {
            candidates.extend(fp_exact);
        }

        if candidates.is_empty() {
            // Fall back to top fuzzy/search matches so the user can pick instead of getting a dead end.
            if let Some(cat) = &catalog {
                candidates.extend(
                    search_catalog_sync(cat, SearchConfig::default(), raw)
                        .into_iter()
                        .take(5),
                );
            }
            candidates.extend(aur_matches.into_iter().take(5));
            candidates.extend(fp_matches.into_iter().take(5));
        }

        if candidates.is_empty() {
            eprintln_error(&format!(
                "no package matching '{raw}' found in official repos, AUR, or Flatpak."
            ));
            return Ok(CliTxOutcome::skipped(1));
        }

        let picked = if candidates.len() == 1 {
            vec![candidates[0].key.clone()]
        } else if let Some(preferred) = pick_same_native_exact_match(raw, &candidates) {
            eprintln_note(&format!(
                "multiple repositories provide '{raw}'; selecting '{}' in repo order.",
                format_source_tag(&preferred)
            ));
            vec![preferred]
        } else {
            prompt_pick_candidates(raw, &candidates, opts.yes)?
        };
        if picked.is_empty() {
            println!("{}", fmt_cancelled(stdout_styled()));
            return Ok(CliTxOutcome::skipped(1));
        }
        for key in picked {
            match key.backend {
                BackendId::Aur => aur_targets.push(key),
                BackendId::Flatpak => flatpak_targets.push(key),
                BackendId::Snap => snap_targets.push(key),
                _ => native_targets.push(key),
            }
        }
    }

    let mut exit_code = 0;
    let mut executed = false;
    // On Arch, chain official + AUR targets through `run_cli_tx` so both steps share ONE
    // controlling PTY and reuse `sudo`'s per-TTY ticket while scrubbing askpass before AUR runs.
    let chain_arch_and_aur =
        backends.arch.is_some() && !native_targets.is_empty() && !aur_targets.is_empty();
    if chain_arch_and_aur {
        let helper = backends
            .aur
            .as_deref()
            .ok_or_else(|| color_eyre::eyre::eyre!("No AUR helper (paru/yay) found in $PATH"))?;
        for k in &aur_targets {
            if let Err(err) = helper.inspect(k, &cancel).await {
                if matches!(err, BackendError::Cancelled) {
                    return Err(color_eyre::eyre::eyre!("cancelled"));
                }
                let msg = err.to_string();
                let clean = msg.strip_prefix("backend command failed: ").unwrap_or(&msg);
                eprintln_error(&format!(
                    "could not verify AUR package '{}': {clean}",
                    k.name
                ));
                return Ok(CliTxOutcome::skipped(1));
            }
        }
        let mut combined = Vec::with_capacity(native_targets.len() + aur_targets.len());
        combined.append(&mut native_targets);
        combined.append(&mut aur_targets);
        let outcome = execute_native_install(
            backends, cache_file, state_dir, distro_id, cfg, combined, opts,
        )
        .await?;
        exit_code = outcome.exit_code;
        executed |= outcome.executed;
        if exit_code != 0 {
            return Ok(CliTxOutcome {
                exit_code,
                executed,
            });
        }
    }
    if !native_targets.is_empty() {
        let outcome = execute_native_install(
            backends,
            cache_file,
            state_dir,
            distro_id,
            cfg,
            native_targets,
            opts,
        )
        .await?;
        exit_code = outcome.exit_code;
        executed |= outcome.executed;
        if exit_code != 0 {
            return Ok(CliTxOutcome {
                exit_code,
                executed,
            });
        }
    }
    if !aur_targets.is_empty() {
        let helper = backends
            .aur
            .as_deref()
            .ok_or_else(|| color_eyre::eyre::eyre!("No AUR helper (paru/yay) found in $PATH"))?;
        let names: Vec<String> = aur_targets.iter().map(|k| k.name.to_string()).collect();
        let outcome = run_cli_install_aur(
            backends.arch.as_deref(),
            helper,
            cache_file,
            state_dir,
            cfg,
            &names,
            opts,
        )
        .await?;
        exit_code = outcome.exit_code;
        executed |= outcome.executed;
        if exit_code != 0 {
            return Ok(CliTxOutcome {
                exit_code,
                executed,
            });
        }
    }
    if !flatpak_targets.is_empty() {
        let fp = backends
            .flatpak
            .as_deref()
            .ok_or_else(|| color_eyre::eyre::eyre!("flatpak is not installed"))?;
        let outcome = run_cli_flatpak_tx(
            fp,
            state_dir,
            cfg,
            TxRequest {
                install: flatpak_targets,
                remove: Vec::new(),
                upgrade: false,
            },
            opts,
        )
        .await?;
        exit_code = outcome.exit_code;
        executed |= outcome.executed;
        if exit_code != 0 {
            return Ok(CliTxOutcome {
                exit_code,
                executed,
            });
        }
    }
    if !snap_targets.is_empty() {
        let s = backends
            .snap
            .as_deref()
            .ok_or_else(|| color_eyre::eyre::eyre!("snap is not installed"))?;
        let outcome = run_cli_non_arch_tx(
            s,
            None,
            state_dir,
            cfg,
            TxRequest {
                install: snap_targets,
                remove: Vec::new(),
                upgrade: false,
            },
            opts,
        )
        .await?;
        exit_code = outcome.exit_code;
        executed |= outcome.executed;
    }
    if exit_code == 0 && executed {
        refresh_installed_extras_cache(backends, cache_file).await;
    }
    Ok(CliTxOutcome {
        exit_code,
        executed,
    })
}

async fn refresh_installed_extras_cache(backends: &HostBackends, cache_file: Option<&Path>) {
    if backends.flatpak.is_none() && backends.snap.is_none() {
        return;
    }
    let cancel = CancellationToken::new();
    let ctx = QueryContext::new();
    let mut extras = Vec::new();
    let mut ok = true;
    if let Some(fp) = &backends.flatpak {
        match fp.sync_snapshot(&ctx, &cancel).await {
            Ok(snap) => extras.extend(snap.packages.into_iter().filter(|p| p.installed)),
            Err(_) => ok = false,
        }
    }
    if let Some(s) = &backends.snap {
        match s.sync_snapshot(&ctx, &cancel).await {
            Ok(snap) => extras.extend(snap.packages.into_iter().filter(|p| p.installed)),
            Err(_) => ok = false,
        }
    }
    if ok {
        crate::catalog_service::write_installed_extras_cache(cache_file, extras);
    }
}

/// When multiple exact matches all share the same native backend and package name
/// (e.g. CachyOS `cachyos-extra-v3/figlet` and `extra/figlet`), pick the first in repo order
/// (matching `pacman -S <name>`). Never collapses across different backends or names.
fn pick_same_native_exact_match(raw: &str, candidates: &[Package]) -> Option<PkgKey> {
    let first = candidates.first()?;
    if matches!(
        first.key.backend,
        BackendId::Aur | BackendId::Flatpak | BackendId::Snap
    ) {
        return None;
    }
    let all_same = candidates
        .iter()
        .all(|c| c.key.backend == first.key.backend && c.key.name.eq_ignore_ascii_case(raw));
    all_same.then(|| first.key.clone())
}

fn prompt_pick_candidates(
    query: &str,
    candidates: &[Package],
    yes: bool,
) -> color_eyre::Result<Vec<PkgKey>> {
    let styled = stdout_styled();
    println!(
        "{}",
        fmt_heading(&format!("Multiple matches for '{query}':"), styled)
    );
    for (idx, pkg) in candidates.iter().enumerate() {
        let tags: &[&str] = if pkg.installed { &["installed"] } else { &[] };
        let num = paint(&format!("[{}]", idx + 1), BOLD_GREEN, styled);
        let row = fmt_search_row(
            "",
            &format_source_tag(&pkg.key),
            &pkg.version,
            tags,
            &pkg.desc,
            styled,
        );
        println!("  {num} {row}");
    }
    if yes || !io::stdin().is_terminal() {
        let mode = if yes {
            "with --yes"
        } else {
            "in non-interactive mode"
        };
        eprintln_error(&format!(
            "'{query}' is ambiguous {mode}; specify an explicit target (e.g. repo/name, aur/name, or flatpak/app-id)."
        ));
        return Ok(Vec::new());
    }
    eprint!(
        "{}",
        fmt_prompt(
            "Select package number(s)",
            "(e.g. 1 or 1 3, Enter to cancel):",
            stderr_styled()
        )
    );
    io::stderr().flush()?;
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("q") {
        return Ok(Vec::new());
    }
    let mut chosen = Vec::new();
    for tok in trimmed.split([',', ' ']).filter(|s| !s.is_empty()) {
        let num: usize = tok
            .parse()
            .map_err(|_| color_eyre::eyre::eyre!("Invalid selection '{tok}'"))?;
        let pkg = candidates
            .get(num.saturating_sub(1))
            .filter(|_| num >= 1)
            .ok_or_else(|| color_eyre::eyre::eyre!("Selection {num} out of range"))?;
        chosen.push(pkg.key.clone());
    }
    Ok(chosen)
}

#[allow(clippy::too_many_arguments)]
async fn execute_native_tx(
    backends: &HostBackends,
    cache_file: Option<&Path>,
    state_dir: Option<&Path>,
    distro_id: &str,
    cfg: &Config,
    req: TxRequest,
    opts: CliTxOpts,
) -> color_eyre::Result<CliTxOutcome> {
    if let Some(arch) = &backends.arch {
        run_cli_tx(
            arch,
            backends.aur.as_deref(),
            cache_file,
            state_dir,
            distro_id,
            cfg,
            |_| req,
            opts,
        )
        .await
    } else if let Some(apt) = &backends.apt {
        run_cli_non_arch_tx(apt.as_ref(), Some(apt.as_ref()), state_dir, cfg, req, opts).await
    } else if let Some(dnf) = &backends.dnf {
        run_cli_non_arch_tx(dnf.as_ref(), None, state_dir, cfg, req, opts).await
    } else if let Some(zypper) = &backends.zypper {
        run_cli_non_arch_tx(zypper.as_ref(), None, state_dir, cfg, req, opts).await
    } else if let Some(apk) = &backends.apk {
        run_cli_non_arch_tx(apk.as_ref(), None, state_dir, cfg, req, opts).await
    } else {
        Err(color_eyre::eyre::eyre!(
            "No native package manager available"
        ))
    }
}

async fn execute_native_install(
    backends: &HostBackends,
    cache_file: Option<&Path>,
    state_dir: Option<&Path>,
    distro_id: &str,
    cfg: &Config,
    keys: Vec<PkgKey>,
    opts: CliTxOpts,
) -> color_eyre::Result<CliTxOutcome> {
    execute_native_tx(
        backends,
        cache_file,
        state_dir,
        distro_id,
        cfg,
        TxRequest {
            install: keys,
            remove: Vec::new(),
            upgrade: false,
        },
        opts,
    )
    .await
}

pub async fn run_cli_flatpak_tx(
    fp: &FlatpakBackend,
    state_dir: Option<&Path>,
    cfg: &Config,
    req: TxRequest,
    opts: CliTxOpts,
) -> color_eyre::Result<CliTxOutcome> {
    let cancel = CancellationToken::new();
    let plan = fp.plan_tx(&req, &cancel).await?;
    if plan.to_install.is_empty()
        && plan.to_upgrade.is_empty()
        && plan.to_remove.is_empty()
        && plan.conflicts.is_empty()
        && !req.upgrade
    {
        println!("{}", paint("Nothing to apply.", DIM, stdout_styled()));
        return Ok(CliTxOutcome::skipped(0));
    }
    print_plan_summary(&plan, opts.dry_run, opts.no_color);
    if !plan.conflicts.is_empty() {
        for c in &plan.conflicts {
            eprintln_conflict(c);
        }
        print_recovery_hint(BackendId::Flatpak, &plan.conflicts, opts.no_color);
        return Ok(CliTxOutcome::skipped(1));
    }
    if opts.dry_run {
        return Ok(CliTxOutcome::skipped(0));
    }
    if !confirm_cli_plan(&[], opts.yes, opts.no_color)? {
        tracing::info!(plan = %format_plan_marker_label(&plan), "CLI flatpak tx cancelled at confirmation prompt");
        return Ok(CliTxOutcome::skipped(1));
    }
    let exec_opts = ExecOpts {
        interactive: false,
        no_color: opts.no_color,
    };
    let cmds = fp.build_tx_commands(&plan, &exec_opts);
    let label = format_plan_marker_label(&plan);
    let mut exit_code = 0;
    for cmd in cmds {
        exit_code =
            execute_unprivileged_cmd(&cmd, cfg, opts.no_color, true, state_dir, &label).await?;
        if exit_code != 0 {
            break;
        }
    }
    Ok(CliTxOutcome::ran(exit_code))
}

#[allow(clippy::too_many_arguments)]
pub async fn run_cli_remove_aur(
    arch: &ArchBackend,
    aur: &AurBackend,
    cache_file: Option<&Path>,
    state_dir: Option<&Path>,
    distro_id: &str,
    cfg: &Config,
    packages: &[String],
    opts: CliTxOpts,
) -> color_eyre::Result<CliTxOutcome> {
    let cancel = CancellationToken::new();
    let catalog =
        load_or_sync_catalog(arch, arch.source_stamps(), cache_file, distro_id, &cancel).await?;
    let keys: Vec<PkgKey> = packages
        .iter()
        .map(|raw| {
            let name = raw.strip_prefix("aur/").unwrap_or(raw.as_str());
            PkgKey::new(BackendId::Aur, "aur", PkgScope::System, name)
        })
        .collect();
    let plan = aur
        .plan_tx(
            &TxRequest {
                install: Vec::new(),
                remove: keys,
                upgrade: false,
            },
            &cancel,
        )
        .await?;
    print_plan_summary(&plan, opts.dry_run, opts.no_color);
    if opts.dry_run {
        return Ok(CliTxOutcome::skipped(0));
    }
    let protected = protected_targets_for_plan(arch, &catalog, &plan);
    if !confirm_cli_plan(&protected, opts.yes, opts.no_color)? {
        tracing::info!(plan = %format_plan_marker_label(&plan), "CLI AUR remove cancelled at confirmation prompt");
        return Ok(CliTxOutcome::skipped(1));
    }
    let cmd = aur.build_tx_command(
        &plan,
        &ExecOpts {
            interactive: !opts.yes && io::stdin().is_terminal(),
            no_color: opts.no_color,
        },
    );
    let label = format_plan_marker_label(&plan);
    let code = execute_unprivileged_cmd(&cmd, cfg, opts.no_color, true, state_dir, &label).await?;
    Ok(CliTxOutcome::ran(code))
}

pub async fn run_cli_update_aur(
    aur: &AurBackend,
    state_dir: Option<&Path>,
    cfg: &Config,
    opts: CliTxOpts,
) -> color_eyre::Result<CliTxOutcome> {
    let cancel = CancellationToken::new();
    let plan = aur
        .plan_tx(
            &TxRequest {
                install: Vec::new(),
                remove: Vec::new(),
                upgrade: true,
            },
            &cancel,
        )
        .await?;
    print_plan_summary(&plan, opts.dry_run, opts.no_color);
    if opts.dry_run {
        return Ok(CliTxOutcome::skipped(0));
    }
    if !confirm_cli_plan(&[], opts.yes, opts.no_color)? {
        tracing::info!(plan = %format_plan_marker_label(&plan), "CLI AUR update cancelled at confirmation prompt");
        return Ok(CliTxOutcome::skipped(1));
    }
    let cmd = aur.build_tx_command(
        &plan,
        &ExecOpts {
            interactive: !opts.yes && io::stdin().is_terminal(),
            no_color: opts.no_color,
        },
    );
    let label = format_plan_marker_label(&plan);
    let code = execute_unprivileged_cmd(&cmd, cfg, opts.no_color, true, state_dir, &label).await?;
    Ok(CliTxOutcome::ran(code))
}

pub async fn run_cli_update_all(
    backends: &HostBackends,
    cache_file: Option<&Path>,
    state_dir: Option<&Path>,
    distro_id: &str,
    cfg: &Config,
    opts: CliTxOpts,
) -> color_eyre::Result<CliTxOutcome> {
    let mut exit_code = 0;
    let mut executed = false;
    if backends.primary_backend().is_some_and(|b| {
        matches!(
            b.id(),
            BackendId::Arch | BackendId::Apt | BackendId::Dnf | BackendId::Zypper | BackendId::Apk
        )
    }) {
        let outcome = execute_native_tx(
            backends,
            cache_file,
            state_dir,
            distro_id,
            cfg,
            TxRequest {
                install: Vec::new(),
                remove: Vec::new(),
                upgrade: true,
            },
            opts,
        )
        .await?;
        exit_code = outcome.exit_code;
        executed |= outcome.executed;
    }
    if exit_code != 0 {
        return Ok(CliTxOutcome {
            exit_code,
            executed,
        });
    }
    if let Some(aur) = &backends.aur {
        let outcome = run_cli_update_aur(aur, state_dir, cfg, opts).await?;
        exit_code = outcome.exit_code;
        executed |= outcome.executed;
        if exit_code != 0 {
            return Ok(CliTxOutcome {
                exit_code,
                executed,
            });
        }
    }
    if let Some(fp) = &backends.flatpak {
        let outcome = run_cli_flatpak_tx(
            fp,
            state_dir,
            cfg,
            TxRequest {
                install: Vec::new(),
                remove: Vec::new(),
                upgrade: true,
            },
            opts,
        )
        .await?;
        exit_code = outcome.exit_code;
        executed |= outcome.executed;
        if exit_code != 0 {
            return Ok(CliTxOutcome {
                exit_code,
                executed,
            });
        }
    }
    if let Some(s) = &backends.snap {
        let outcome = run_cli_non_arch_tx(
            s.as_ref(),
            None,
            state_dir,
            cfg,
            TxRequest {
                install: Vec::new(),
                remove: Vec::new(),
                upgrade: true,
            },
            opts,
        )
        .await?;
        exit_code = outcome.exit_code;
        executed |= outcome.executed;
    }
    Ok(CliTxOutcome {
        exit_code,
        executed,
    })
}

#[allow(clippy::too_many_arguments)]
pub async fn run_cli_remove_all(
    backends: &HostBackends,
    stamps: Vec<SourceStamp>,
    cache_file: Option<&Path>,
    state_dir: Option<&Path>,
    distro_id: &str,
    cfg: &Config,
    packages: &[String],
    opts: CliTxOpts,
) -> color_eyre::Result<CliTxOutcome> {
    let has_flatpak = backends.flatpak.is_some();
    let has_snap = backends.snap.is_some();
    let needs_native_catalog = validate_remove_all_targets(packages, has_flatpak, has_snap)
        .map_err(|msg| color_eyre::eyre::eyre!(msg))?;
    let cancel = CancellationToken::new();
    let primary = backends.primary_backend();
    let catalog = if needs_native_catalog {
        match &primary {
            Some(b) => Some(
                load_or_sync_catalog(b.as_ref(), stamps, cache_file, distro_id, &cancel).await?,
            ),
            None => None,
        }
    } else {
        None
    };
    let fp_installed = match &backends.flatpak {
        Some(f) => f
            .sync_snapshot(&QueryContext::new(), &cancel)
            .await
            .map(|s| s.packages)
            .unwrap_or_default(),
        None => Vec::new(),
    };

    let mut native_rm = Vec::new();
    let mut fp_rm = Vec::new();
    let mut snap_rm = Vec::new();
    for raw in packages {
        match classify_target_route(raw, backends.flatpak.is_some()) {
            TargetRoute::EmptyPrefix(prefix) => {
                return Err(color_eyre::eyre::eyre!(empty_prefix_error(
                    prefix, "remove"
                )));
            }
            TargetRoute::Flatpak(app_id) => {
                if let Some(pkg) = fp_installed.iter().find(|p| p.key.name == app_id) {
                    fp_rm.push(pkg.key.clone());
                } else {
                    fp_rm.push(PkgKey::new(
                        BackendId::Flatpak,
                        "flatpak",
                        PkgScope::System,
                        app_id,
                    ));
                }
                continue;
            }
            TargetRoute::Snap(name) => {
                snap_rm.push(PkgKey::new(BackendId::Snap, "snap", PkgScope::System, name));
                continue;
            }
            TargetRoute::Aur(name) => {
                native_rm.push(PkgKey::new(
                    BackendId::Arch,
                    "local",
                    PkgScope::System,
                    name,
                ));
                continue;
            }
            TargetRoute::ReverseDnsFlatpak(_) | TargetRoute::Default(_) => {}
        }
        if let Some(cat) = &catalog
            && cat
                .packages
                .iter()
                .any(|p| p.installed && p.key.name == raw.as_str())
        {
            native_rm.extend(resolve_pkg_keys(
                cat,
                std::slice::from_ref(raw),
                true,
                primary.as_ref().map_or(BackendId::Arch, |b| b.id()),
            ));
            continue;
        }
        if let Some(pkg) = fp_installed.iter().find(|p| p.key.name == raw.as_str()) {
            fp_rm.push(pkg.key.clone());
            continue;
        }
        native_rm.push(PkgKey::new(
            primary.as_ref().map_or(BackendId::Arch, |b| b.id()),
            "",
            PkgScope::System,
            raw.as_str(),
        ));
    }

    let mut exit_code = 0;
    let mut executed = false;
    if !native_rm.is_empty() {
        let outcome = execute_native_tx(
            backends,
            cache_file,
            state_dir,
            distro_id,
            cfg,
            TxRequest {
                install: Vec::new(),
                remove: native_rm,
                upgrade: false,
            },
            opts,
        )
        .await?;
        exit_code = outcome.exit_code;
        executed |= outcome.executed;
        if exit_code != 0 {
            return Ok(CliTxOutcome {
                exit_code,
                executed,
            });
        }
    }
    if !fp_rm.is_empty() {
        let Some(fp) = &backends.flatpak else {
            let names: Vec<&str> = fp_rm.iter().map(|k| k.name.as_str()).collect();
            return Err(color_eyre::eyre::eyre!(
                "Flatpak is not installed on this system; cannot remove: {}. Run 'rig setup' to install Flatpak, or omit the 'flatpak/' prefix for native packages.",
                names.join(", ")
            ));
        };
        let outcome = run_cli_flatpak_tx(
            fp,
            state_dir,
            cfg,
            TxRequest {
                install: Vec::new(),
                remove: fp_rm,
                upgrade: false,
            },
            opts,
        )
        .await?;
        exit_code = outcome.exit_code;
        executed |= outcome.executed;
        if exit_code != 0 {
            return Ok(CliTxOutcome {
                exit_code,
                executed,
            });
        }
    }
    if !snap_rm.is_empty() {
        let Some(s) = &backends.snap else {
            let names: Vec<&str> = snap_rm.iter().map(|k| k.name.as_str()).collect();
            return Err(color_eyre::eyre::eyre!(
                "Snap is not installed on this system; cannot remove: {}.",
                names.join(", ")
            ));
        };
        let outcome = run_cli_non_arch_tx(
            s.as_ref(),
            None,
            state_dir,
            cfg,
            TxRequest {
                install: Vec::new(),
                remove: snap_rm,
                upgrade: false,
            },
            opts,
        )
        .await?;
        exit_code = outcome.exit_code;
        executed |= outcome.executed;
    }
    if exit_code == 0 && executed {
        refresh_installed_extras_cache(backends, cache_file).await;
    }
    Ok(CliTxOutcome {
        exit_code,
        executed,
    })
}

async fn execute_unprivileged_cmd(
    cmd: &rig_backends::CommandSpec,
    cfg: &Config,
    no_color: bool,
    interactive_pty: bool,
    state_dir: Option<&Path>,
    marker_label: &str,
) -> color_eyre::Result<i32> {
    let term_size = crossterm::terminal::size().unwrap_or((100, 30));
    let (pty_spec, _) = wrap_command_with_privilege(
        cmd,
        cfg,
        None,
        cfg.general.scrollback_rows,
        no_color,
        term_size,
    )
    .map_err(|e| color_eyre::eyre::eyre!(e))?;
    if !marker_label.is_empty() {
        crate::ops::write_active_run_marker(state_dir, marker_label);
    }
    let res = spawn_and_stream_pty_with_tail(pty_spec, interactive_pty, None).await;
    if !marker_label.is_empty() {
        crate::ops::clear_active_run_marker(state_dir);
    }
    let (code, tail_lines) = res?;
    if code != 0
        && let Some(backend) = rig_core::detect_backend_from_command(&cmd.program)
    {
        print_recovery_hint(backend, &tail_lines, no_color);
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zsh_completion_hides_aur_and_exec_off_arch() {
        let deb = render_zsh_completion(false, false);
        assert!(!deb.to_ascii_lowercase().contains("aur"));
        assert!(!deb.contains("--all"));
        assert!(!deb.contains("exec:"));

        let deb_fp = render_zsh_completion(false, true);
        assert!(!deb_fp.to_ascii_lowercase().contains("aur"));
        assert!(deb_fp.contains("--flatpak|--all)"));
        assert!(!deb_fp.contains("exec:"));

        let arch = render_zsh_completion(true, true);
        assert!(arch.contains("--aur|--flatpak|--all)"));
        assert!(arch.contains("(--aur, --all)"));
        assert!(!arch.contains("exec:"));
    }

    #[test]
    fn pick_same_native_exact_match_prefers_first_repo_only_when_unambiguous() {
        let mk = |backend, repo, name| Package {
            key: PkgKey::new(backend, repo, PkgScope::System, name),
            version: "1.0".into(),
            installed_version: None,
            desc: "".into(),
            installed_size: None,
            download_size: None,
            installed: false,
            explicit: false,
            orphan: false,
            foreign: false,
            has_update: false,
        };
        let same = vec![
            mk(BackendId::Arch, "cachyos-extra-v3", "figlet"),
            mk(BackendId::Arch, "extra", "figlet"),
        ];
        let picked = pick_same_native_exact_match("figlet", &same).expect("same native exact");
        assert_eq!(picked.repo.as_str(), "cachyos-extra-v3");

        let cross_source = vec![
            mk(BackendId::Arch, "extra", "figlet"),
            mk(BackendId::Aur, "aur", "figlet"),
        ];
        assert!(pick_same_native_exact_match("figlet", &cross_source).is_none());

        let diff_names = vec![
            mk(BackendId::Arch, "extra", "figlet"),
            mk(BackendId::Arch, "extra", "figlet-fonts"),
        ];
        assert!(pick_same_native_exact_match("figlet", &diff_names).is_none());
    }

    #[test]
    fn format_source_tag_and_completion_variants_cover_all_sources() {
        assert_eq!(
            format_source_tag(&PkgKey::new(
                BackendId::Aur,
                "aur",
                PkgScope::System,
                "paru"
            )),
            "aur/paru"
        );
        assert_eq!(
            format_source_tag(&PkgKey::new(
                BackendId::Flatpak,
                "flathub",
                PkgScope::User,
                "org.app"
            )),
            "flathub/org.app [user]"
        );
        assert_eq!(
            format_source_tag(&PkgKey::new(
                BackendId::Flatpak,
                "",
                PkgScope::System,
                "org.app"
            )),
            "flatpak/org.app"
        );
        assert_eq!(
            format_source_tag(&PkgKey::new(
                BackendId::Snap,
                "snap",
                PkgScope::System,
                "nvim"
            )),
            "snap/nvim"
        );
        assert_eq!(
            format_source_tag(&PkgKey::new(BackendId::Arch, "", PkgScope::System, "bash")),
            "bash"
        );
        assert_eq!(
            format_source_tag(&PkgKey::new(
                BackendId::Arch,
                "core",
                PkgScope::System,
                "bash"
            )),
            "core/bash"
        );
        // Arch-only zsh completion without Flatpak.
        let arch_no_fp = render_zsh_completion(true, false);
        assert!(arch_no_fp.contains("--aur"));
        assert!(!arch_no_fp.contains("--flatpak"));
        // Verify prerequisite probe never panics.
        let _ = validate_aur_helper_git_prereqs();
        let _ = is_pkg_in_pacman_repo("nonexistent-rig-pkg-xyz");
    }

    #[test]
    fn completion_script_variants_and_search_catalog_sync_and_prompt_pick() {
        for is_arch in [false, true] {
            for has_fp in [false, true] {
                let zsh = completion_script(CompletionShell::Zsh, is_arch, has_fp);
                assert!(zsh.starts_with("#compdef rig"));
                if is_arch {
                    assert!(zsh.contains("--aur"));
                } else {
                    assert!(!zsh.contains("--aur"));
                }
                if has_fp {
                    assert!(zsh.contains("--flatpak"));
                } else {
                    assert!(!zsh.contains("--flatpak"));
                }
                let bash = completion_script(CompletionShell::Bash, is_arch, has_fp);
                assert!(bash.contains("_rig_completions"));
                let fish = completion_script(CompletionShell::Fish, is_arch, has_fp);
                assert!(fish.contains("__rig_complete_args"));
            }
        }

        let cat = Catalog {
            distro_id: "arch".into(),
            packages: vec![
                Package {
                    key: PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "ripgrep"),
                    version: "14.1".into(),
                    installed_version: None,
                    desc: "fast grep".into(),
                    installed_size: None,
                    download_size: None,
                    installed: false,
                    explicit: false,
                    orphan: false,
                    foreign: false,
                    has_update: false,
                },
                Package {
                    key: PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "fd"),
                    version: "10.0".into(),
                    installed_version: None,
                    desc: "find replacement".into(),
                    installed_size: None,
                    download_size: None,
                    installed: false,
                    explicit: false,
                    orphan: false,
                    foreign: false,
                    has_update: false,
                },
            ],
            repo_counts: Vec::new(),
        };
        let hits = search_catalog_sync(&cat, SearchConfig::default(), "rip");
        assert_eq!(hits[0].key.name, "ripgrep");
        let all = search_catalog_sync(&cat, SearchConfig::default(), "");
        assert_eq!(all.len(), 2);

        // With --yes, ambiguous candidates return empty cleanly without prompting.
        let picked = prompt_pick_candidates("rip", &cat.packages, true).unwrap();
        assert!(picked.is_empty());
    }

    #[tokio::test]
    async fn multi_source_search_info_and_install_all_work_with_mock_backends() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Arc;
        use tempfile::TempDir;

        let tmp = TempDir::new().unwrap();
        let mk_script = |name: &str, body: &str| {
            let p = tmp.path().join(name);
            std::fs::write(&p, body).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };

        let apk_bin = mk_script(
            "apk",
            r#"#!/bin/sh
if [ "$1" = "list" ] && [ "$2" = "--no-network" ] && [ "$3" = "--installed" ]; then
  echo "busybox-1.36.1-r0 x86_64 {busybox} (GPL-2.0) [installed]"
  exit 0
fi
if [ "$1" = "list" ] && [ "$2" = "--no-network" ] && [ "$3" = "--available" ]; then
  echo "busybox-1.36.1-r0 x86_64 {busybox} (GPL-2.0)"
  echo "figlet-2.2.5-r0 x86_64 {figlet} (BSD)"
  exit 0
fi
if [ "$1" = "list" ] && [ "$2" = "--no-network" ] && [ "$3" = "--upgradable" ]; then
  exit 0
fi
if [ "$1" = "info" ]; then
  for a in "$@"; do
    if [ "$a" = "missing-all-xyz" ]; then
      exit 1
    fi
  done
  printf 'figlet-2.2.5-r0 description:\nASCII banners\n'
  exit 0
fi
exit 0
"#,
        );
        let fp_bin = mk_script(
            "flatpak",
            r#"#!/bin/sh
if [ "$1" = "remotes" ]; then
  printf 'flathub\tuser\n'
  exit 0
fi
if [ "$1" = "search" ]; then
  printf 'Calculator\tMath app\torg.gnome.Calculator\t46.0\tstable\tflathub\n'
  exit 0
fi
if [ "$1" = "remote-info" ]; then
  for a in "$@"; do
    if [ "$a" = "missing-all-xyz" ]; then
      exit 1
    fi
  done
  printf 'Calculator - Math app\n            ID: org.gnome.Calculator\n       Version: 46.0\n Download Size: 1.5 MB\nInstalled Size: 4.0 MB\n'
  exit 0
fi
if [ "$1" = "list" ]; then
  exit 0
fi
exit 1
"#,
        );
        let snap_bin = mk_script(
            "snap",
            r#"#!/bin/sh
if [ "$1" = "find" ]; then
  printf 'Name   Version  Publisher  Notes  Summary\nfiglet-s 1.0 pub - banner\n'
  exit 0
fi
if [ "$1" = "info" ]; then
  for a in "$@"; do
    if [ "$a" = "missing-all-xyz" ]; then
      exit 1
    fi
  done
  printf 'name: figlet-s\nsummary: banner\npublisher: pub\n'
  exit 0
fi
exit 1
"#,
        );

        let apk = Arc::new(rig_backends::ApkBackend::new(
            rig_backends::ApkBackendConfig {
                apk_bin,
                lock_path: tmp.path().join("apk.lock"),
                extra_protected: Vec::new(),
            },
        ));
        let fp = Arc::new(FlatpakBackend::new(rig_backends::FlatpakBackendConfig {
            flatpak_bin: fp_bin,
        }));
        let snap = Arc::new(SnapBackend::new(rig_backends::SnapBackendConfig {
            snap_bin,
        }));
        let cache_file = tmp.path().join("catalog-alpine.rkyv");
        let stamps = vec![SourceStamp {
            path: tmp.path().join("apk").display().to_string(),
            size_bytes: 1,
            mtime_secs: 1_700_000_000,
            mtime_nanos: 0,
            inode: 1,
        }];

        run_cli_all_search(
            Some(apk.as_ref()),
            None,
            Some(&fp),
            Some(&snap),
            stamps.clone(),
            Some(&cache_file),
            "alpine",
            SearchConfig::default(),
            "figlet",
        )
        .await
        .expect("all search");

        // info --all: empty prefix errors, explicit flatpak/, snap/, combined search, and missing error.
        assert!(
            run_cli_info_all(
                Some(apk.as_ref()),
                None,
                Some(&fp),
                Some(&snap),
                stamps.clone(),
                Some(&cache_file),
                "alpine",
                "flatpak/"
            )
            .await
            .is_err()
        );
        run_cli_info_all(
            Some(apk.as_ref()),
            None,
            Some(&fp),
            Some(&snap),
            stamps.clone(),
            Some(&cache_file),
            "alpine",
            "flatpak/org.gnome.Calculator",
        )
        .await
        .expect("info flatpak/");
        run_cli_info_all(
            Some(apk.as_ref()),
            None,
            Some(&fp),
            Some(&snap),
            stamps.clone(),
            Some(&cache_file),
            "alpine",
            "snap/figlet-s",
        )
        .await
        .expect("info snap/");
        run_cli_info_all(
            Some(apk.as_ref()),
            None,
            Some(&fp),
            Some(&snap),
            stamps.clone(),
            Some(&cache_file),
            "alpine",
            "figlet",
        )
        .await
        .expect("info all combined");
        assert!(
            run_cli_info_all(
                Some(apk.as_ref()),
                None,
                Some(&fp),
                Some(&snap),
                stamps.clone(),
                Some(&cache_file),
                "alpine",
                "missing-all-xyz"
            )
            .await
            .is_err()
        );
        assert!(
            run_cli_info_all(
                Some(apk.as_ref()),
                None,
                None,
                None,
                stamps.clone(),
                Some(&cache_file),
                "alpine",
                "flatpak/org.gnome.Calculator"
            )
            .await
            .is_err()
        );

        let backends = HostBackends {
            arch: None,
            aur: None,
            apt: None,
            dnf: None,
            zypper: None,
            apk: Some(apk),
            flatpak: Some(fp),
            snap: Some(snap),
            aur_scoped: false,
        };
        // Dry-run install --all with empty prefix rejects cleanly, flatpak/ dry-run works.
        assert!(
            run_cli_install_all(
                &backends,
                stamps.clone(),
                Some(&cache_file),
                None,
                "alpine",
                &Config::default(),
                &["aur/".to_owned()],
                CliTxOpts {
                    dry_run: true,
                    yes: true,
                    no_color: true,
                    aur_scoped: false,
                },
            )
            .await
            .is_err()
        );
        let fp_dry = run_cli_install_all(
            &backends,
            stamps,
            Some(&cache_file),
            None,
            "alpine",
            &Config::default(),
            &["flathub/org.gnome.Calculator".to_owned()],
            CliTxOpts {
                dry_run: true,
                yes: true,
                no_color: true,
                aur_scoped: false,
            },
        )
        .await
        .expect("install --all dry-run");
        assert_eq!(fp_dry.exit_code, 0);
    }

    #[tokio::test]
    async fn multi_source_list_aur_flatpak_remove_and_update_all_dry_runs_work() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Arc;
        use tempfile::TempDir;

        let tmp = TempDir::new().unwrap();
        let mk_script = |name: &str, body: &str| {
            let p = tmp.path().join(name);
            std::fs::write(&p, body).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };

        let apk_bin = mk_script(
            "apk",
            r#"#!/bin/sh
if [ "$1" = "list" ]; then
  for a in "$@"; do
    case "$a" in
      --installed) echo "busybox-1.36.1-r0 x86_64 {busybox} (GPL-2.0) [installed]"; exit 0 ;;
      --available) echo "busybox-1.36.1-r0 x86_64 {busybox} (GPL-2.0)"; exit 0 ;;
      --upgradable) exit 0 ;;
    esac
  done
  exit 0
fi
if [ "$1" = "del" ] && [ "$2" = "--simulate" ]; then
  echo "(1/1) Purging busybox (1.36.1-r0)"
  exit 0
fi
if [ "$1" = "upgrade" ] && [ "$2" = "--simulate" ]; then
  echo "OK: 10 MiB in 1 packages"
  exit 0
fi
exit 0
"#,
        );
        let pacman_bin = mk_script(
            "pacman",
            r#"#!/bin/sh
for a in "$@"; do
  case "$a" in
    -Qm) echo "my-aur-pkg 1.0-1"; exit 0 ;;
    -Qdtq) exit 1 ;;
    -Qe|-Qeq) echo "my-aur-pkg"; exit 0 ;;
    -Qi) exit 1 ;;
  esac
done
exit 1
"#,
        );
        let paru_bin = mk_script(
            "paru",
            r#"#!/bin/sh
for a in "$@"; do
  if [ "$a" = "missing-aur" ]; then
    echo "error: package 'missing-aur' was not found" >&2
    exit 1
  fi
done
case "$1" in
  -Qm) echo "my-aur-pkg 1.0-1"; exit 0 ;;
  -Si)
    cat <<'EOF'
Repository      : aur
Name            : my-aur-pkg
Version         : 1.0-1
Description     : Demo AUR package
URL             : https://example.invalid
EOF
    exit 0
    ;;
esac
exit 0
"#,
        );
        let fp_bin = mk_script(
            "flatpak",
            r#"#!/bin/sh
if [ "$1" = "list" ]; then
  printf 'org.gnome.Calc\tCalc\t46.0\tflathub\tuser\tCalculator\n'
  exit 0
fi
if [ "$1" = "remotes" ]; then
  printf 'flathub\tuser\n'
  exit 0
fi
exit 0
"#,
        );
        let snap_bin = mk_script(
            "snap",
            r#"#!/bin/sh
if [ "$1" = "list" ]; then
  printf 'Name Version Rev Tracking Publisher Notes\nvlc 3.0 1 stable pub -\n'
  exit 0
fi
exit 0
"#,
        );

        let apk = Arc::new(rig_backends::ApkBackend::new(
            rig_backends::ApkBackendConfig {
                apk_bin,
                lock_path: tmp.path().join("apk.lock"),
                extra_protected: Vec::new(),
            },
        ));
        let aur = Arc::new(AurBackend::new(rig_backends::AurBackendConfig {
            helper: rig_backends::AurHelperKind::Paru,
            helper_bin: paru_bin,
            pacman_bin,
            lock_path: tmp.path().join("pacman.lck"),
            extra_protected: Vec::new(),
        }));
        let fp = Arc::new(FlatpakBackend::new(rig_backends::FlatpakBackendConfig {
            flatpak_bin: fp_bin,
        }));
        let snap = Arc::new(SnapBackend::new(rig_backends::SnapBackendConfig {
            snap_bin,
        }));
        let cache_file = tmp.path().join("catalog-alpine.rkyv");
        let stamps = vec![SourceStamp {
            path: tmp.path().join("apk").display().to_string(),
            size_bytes: 1,
            mtime_secs: 1_700_000_000,
            mtime_nanos: 0,
            inode: 1,
        }];

        // run_cli_aur_list & run_cli_all_list (unfiltered and filtered).
        run_cli_aur_list(&aur).await.expect("aur list");
        run_cli_all_list(
            Some(apk.as_ref()),
            Some(&aur),
            Some(&fp),
            Some(&snap),
            stamps.clone(),
            Some(&cache_file),
            "alpine",
            CliListOpts {
                installed: true,
                updates: false,
                orphans: false,
                explicit: false,
                foreign: false,
            },
        )
        .await
        .expect("all list");

        // print_cached_aur_hit & run_cli_info_aur (live + not-found error).
        print_cached_aur_hit(&CachedAurHit {
            name: "my-aur-pkg".to_owned(),
            version: "1.0-1".to_owned(),
            desc: "Cached desc".to_owned(),
            installed: true,
        });
        run_cli_info_aur(&aur, Some(&cache_file), "aur/my-aur-pkg")
            .await
            .expect("info aur");
        assert!(
            run_cli_info_aur(&aur, Some(&cache_file), "missing-aur")
                .await
                .is_err()
        );

        let dry = CliTxOpts {
            dry_run: true,
            yes: true,
            no_color: true,
            aur_scoped: false,
        };
        let cfg = Config::default();

        // run_cli_flatpak_tx empty no-op and remove dry-run.
        let noop = run_cli_flatpak_tx(&fp, None, &cfg, TxRequest::default(), dry)
            .await
            .expect("flatpak noop");
        assert_eq!(noop, CliTxOutcome::skipped(0));
        let rm_fp = run_cli_flatpak_tx(
            &fp,
            None,
            &cfg,
            TxRequest {
                install: Vec::new(),
                remove: vec![PkgKey::new(
                    BackendId::Flatpak,
                    "flathub",
                    PkgScope::User,
                    "org.gnome.Calc",
                )],
                upgrade: false,
            },
            dry,
        )
        .await
        .expect("flatpak remove dry-run");
        assert_eq!(rm_fp, CliTxOutcome::skipped(0));

        let backends = HostBackends {
            arch: None,
            aur: Some(aur),
            apt: None,
            dnf: None,
            zypper: None,
            apk: Some(apk),
            flatpak: Some(fp),
            snap: Some(snap),
            aur_scoped: false,
        };
        let upd = run_cli_update_all(&backends, Some(&cache_file), None, "alpine", &cfg, dry)
            .await
            .expect("update all dry-run");
        assert_eq!(upd, CliTxOutcome::skipped(0));

        let rm_all = run_cli_remove_all(
            &backends,
            stamps.clone(),
            Some(&cache_file),
            None,
            "alpine",
            &cfg,
            &[
                "busybox".to_owned(),
                "flatpak/org.gnome.Calc".to_owned(),
                "snap/vlc".to_owned(),
            ],
            dry,
        )
        .await
        .expect("remove all dry-run");
        assert_eq!(rm_all, CliTxOutcome::skipped(0));

        let empty_backends = HostBackends {
            arch: None,
            aur: None,
            apt: None,
            dnf: None,
            zypper: None,
            apk: None,
            flatpak: None,
            snap: None,
            aur_scoped: false,
        };
        assert!(
            run_cli_remove_all(
                &empty_backends,
                stamps,
                Some(&cache_file),
                None,
                "alpine",
                &cfg,
                &["flatpak/org.gnome.Calc".to_owned()],
                dry,
            )
            .await
            .is_err()
        );
    }
}
