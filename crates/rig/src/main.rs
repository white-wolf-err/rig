mod cli;
mod config_io;
mod paths;
mod runtime;
mod terminal_guard;

use std::env;
use std::fs::{self, OpenOptions};
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

use clap::Parser;
use rig_backends::BackendRegistry;
use rig_core::ThemeId;
use rig_exec::{InstanceLock, PtyCommandSpec, run_askpass_client};
use rig_tui::{AppState, ColorEnv, detect_color_depth, detect_icon_mode, resolve_theme};
use tokio::sync::mpsc;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;

use crate::cli::{Cli, Commands};
use crate::config_io::load_config;
use crate::paths::{detect_distro_id, resolve_app_paths};
use crate::runtime::InitialExec;
use crate::terminal_guard::{TerminalSession, install_panic_hook};

fn init_file_tracing(log_path: Option<&Path>) -> Option<WorkerGuard> {
    let path = log_path?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent);
    }

    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()?;
    let (non_blocking, guard) = tracing_appender::non_blocking(file);

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(non_blocking)
        .with_ansi(false)
        .try_init();

    Some(guard)
}

fn non_empty_env(key: &str) -> Option<String> {
    env::var(key).ok()
}

fn env_truthy(key: &str) -> bool {
    match env::var(key) {
        Ok(v) => {
            let trimmed = v.trim();
            !trimmed.is_empty() && trimmed != "0" && !trimmed.eq_ignore_ascii_case("false")
        }
        Err(_) => false,
    }
}

#[tokio::main]
async fn main() -> color_eyre::Result<()> {
    let cli = Cli::parse();

    if let Some(sock_path) = cli.askpass_client {
        run_askpass_client(&sock_path)?;
        return Ok(());
    }

    let registry = BackendRegistry::new();

    if cli.backends {
        let backends = registry.list();
        if backends.is_empty() {
            println!(
                "0 backends registered (M1 exec engine active; package backends arrive in M2-M5)"
            );
        } else {
            for b in backends {
                println!("{}", b.id());
            }
        }
        return Ok(());
    }

    let app_paths = resolve_app_paths(cli.config);
    let log_path = app_paths.state_dir.as_ref().map(|d| d.join("rig.log"));
    let _log_guard = init_file_tracing(log_path.as_deref());

    install_panic_hook(log_path)?;

    let cfg_outcome = load_config(app_paths.config_file.as_deref());
    let mut cfg = cfg_outcome.config;

    if let Some(color) = cli.color {
        cfg.general.color = color.into();
    }
    if let Some(icons) = cli.icons {
        cfg.general.icons = icons.into();
    }
    if let Some(theme_str) = cli.theme {
        cfg.general.theme = ThemeId::parse(&theme_str);
    }

    let term = non_empty_env("TERM");
    let reduced_motion = cli.reduced_motion
        || cfg.general.reduced_motion
        || env_truthy("NO_MOTION")
        || env_truthy("REDUCED_MOTION")
        || term.as_deref() == Some("dumb");

    let color_env = ColorEnv {
        cli_color: cli.color.map(Into::into).unwrap_or_default(),
        config_color: cfg.general.color,
        clicolor_force: non_empty_env("CLICOLOR_FORCE"),
        no_color: non_empty_env("NO_COLOR"),
        clicolor: non_empty_env("CLICOLOR"),
        term: term.clone(),
        colorterm: non_empty_env("COLORTERM"),
    };
    let color_depth = detect_color_depth(&color_env);
    let theme = resolve_theme(&cfg.general.theme, color_depth);

    let lc_all = non_empty_env("LC_ALL");
    let lang = non_empty_env("LANG");
    let icons = detect_icon_mode(
        cfg.general.icons,
        term.as_deref(),
        lc_all.as_deref(),
        lang.as_deref(),
    );

    let _instance_lock = match app_paths.lock_file.as_deref() {
        Some(path) => Some(InstanceLock::try_acquire(path)?),
        None => None,
    };

    let distro = detect_distro_id();
    tracing::info!(
        distro = %distro,
        theme = %theme.id,
        color_depth = ?color_depth,
        reduced_motion,
        "starting rig TUI"
    );

    let initial_exec = match cli.command {
        Some(Commands::Exec { interactive, cmd }) => {
            let program = cmd[0].clone();
            let args = cmd[1..].to_vec();
            let label = cmd.join(" ");
            let mut spec = PtyCommandSpec::new(program).args(args);
            spec.no_color = theme.monochrome;
            spec.scrollback_rows = cfg.general.scrollback_rows;
            Some(InitialExec {
                spec,
                interactive,
                label,
            })
        }
        None => None,
    };

    let backends_label = format!("{} backends (M1 exec)", registry.list().len());
    let mut state = AppState::new(
        distro,
        backends_label,
        theme,
        color_depth,
        icons,
        reduced_motion,
    );
    if let Some(warn) = cfg_outcome.warning {
        state.status_notice = Some(warn);
    }

    let _session = TerminalSession::enter()?;
    let (msg_tx, mut msg_rx) = mpsc::channel(64);
    runtime::run_event_loop(&mut state, msg_tx, &mut msg_rx, initial_exec).await?;

    Ok(())
}
