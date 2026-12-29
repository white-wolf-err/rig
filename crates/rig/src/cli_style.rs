use std::ffi::OsString;
use std::io::{self, IsTerminal};
use std::sync::atomic::{AtomicU8, Ordering};

use clap::ColorChoice;
use clap::builder::styling::{AnsiColor, Effects, Styles};
use rig_core::ColorMode;

pub(crate) const RESET: &str = "\x1b[0m";
pub(crate) const BOLD: &str = "\x1b[1m";
pub(crate) const DIM: &str = "\x1b[2m";
pub(crate) const CYAN: &str = "\x1b[36m";
pub(crate) const BOLD_RED: &str = "\x1b[1;31m";
pub(crate) const BOLD_GREEN: &str = "\x1b[1;32m";
pub(crate) const BOLD_YELLOW: &str = "\x1b[1;33m";
pub(crate) const BOLD_BLUE: &str = "\x1b[1;34m";
pub(crate) const BOLD_MAGENTA: &str = "\x1b[1;35m";
pub(crate) const BOLD_CYAN: &str = "\x1b[1;36m";
pub(crate) const BOLD_WHITE: &str = "\x1b[1;37m";

/// Effective color policy for CLI output (separate from TUI theme depth).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ColorDecision {
    Auto,
    Never,
    Always,
}

/// Global color policy atomically updated once `config.toml` and `theme` resolve.
/// Encodings: `0 = Auto`, `1 = Never`, `2 = Always`.
static COLOR_DECISION: AtomicU8 = AtomicU8::new(0);

#[must_use]
pub(crate) fn pre_scan_cli_color(args: &[OsString]) -> ColorMode {
    let mut mode = ColorMode::Auto;
    let mut iter = args.iter().skip(1);
    while let Some(arg) = iter.next() {
        let Some(s) = arg.to_str() else {
            continue;
        };
        if s == "--" {
            break;
        }
        if let Some(val) = s.strip_prefix("--color=") {
            mode = parse_color_mode(val);
        } else if s == "--color"
            && let Some(val) = iter.next().and_then(|v| v.to_str())
        {
            mode = parse_color_mode(val);
        }
    }
    mode
}

fn parse_color_mode(val: &str) -> ColorMode {
    match val.trim().to_ascii_lowercase().as_str() {
        "always" => ColorMode::Always,
        "never" => ColorMode::Never,
        _ => ColorMode::Auto,
    }
}

/// Matches `rig_tui::detect_color_depth` precedence:
/// CLI `--color` > config `color` > `CLICOLOR_FORCE` > `NO_COLOR` > `TERM=dumb`/unset > `CLICOLOR=0` > auto.
#[must_use]
pub(crate) fn resolve_color_decision(
    cli_color: ColorMode,
    config_color: ColorMode,
    clicolor_force: Option<&str>,
    no_color: Option<&str>,
    clicolor: Option<&str>,
    term: Option<&str>,
) -> ColorDecision {
    let forced = match cli_color {
        ColorMode::Never => return ColorDecision::Never,
        ColorMode::Always => true,
        ColorMode::Auto => match config_color {
            ColorMode::Never => return ColorDecision::Never,
            ColorMode::Always => true,
            ColorMode::Auto => false,
        },
    };
    if forced {
        return ColorDecision::Always;
    }
    if clicolor_force.is_some_and(|v| !v.is_empty() && v != "0") {
        return ColorDecision::Always;
    }
    if no_color.is_some_and(|v| !v.is_empty()) {
        return ColorDecision::Never;
    }
    match term {
        None | Some("") | Some("dumb") => return ColorDecision::Never,
        _ => {}
    }
    if clicolor == Some("0") {
        return ColorDecision::Never;
    }
    ColorDecision::Auto
}

pub(crate) fn init_cli_style(decision: ColorDecision) {
    let code = match decision {
        ColorDecision::Auto => 0,
        ColorDecision::Never => 1,
        ColorDecision::Always => 2,
    };
    COLOR_DECISION.store(code, Ordering::Relaxed);
}

#[must_use]
pub(crate) fn current_decision() -> ColorDecision {
    match COLOR_DECISION.load(Ordering::Relaxed) {
        1 => ColorDecision::Never,
        2 => ColorDecision::Always,
        _ => ColorDecision::Auto,
    }
}

#[must_use]
pub(crate) fn clap_color_choice(decision: ColorDecision) -> ColorChoice {
    match decision {
        ColorDecision::Auto => ColorChoice::Auto,
        ColorDecision::Never => ColorChoice::Never,
        ColorDecision::Always => ColorChoice::Always,
    }
}

#[must_use]
pub(crate) fn stdout_styled() -> bool {
    match current_decision() {
        ColorDecision::Always => true,
        ColorDecision::Never => false,
        ColorDecision::Auto => io::stdout().is_terminal(),
    }
}

#[must_use]
pub(crate) fn stderr_styled() -> bool {
    match current_decision() {
        ColorDecision::Always => true,
        ColorDecision::Never => false,
        ColorDecision::Auto => io::stderr().is_terminal(),
    }
}

#[must_use]
pub(crate) fn stdout_styled_with_no_color(no_color: bool) -> bool {
    !no_color && stdout_styled()
}

#[must_use]
pub(crate) fn stderr_styled_with_no_color(no_color: bool) -> bool {
    !no_color && stderr_styled()
}

/// Terminal-native 16-color `clap` styles matching `rig`'s CLI palette.
#[must_use]
pub(crate) fn clap_styles() -> Styles {
    Styles::styled()
        .header(AnsiColor::Cyan.on_default() | Effects::BOLD)
        .usage(AnsiColor::Cyan.on_default() | Effects::BOLD)
        .literal(AnsiColor::Green.on_default() | Effects::BOLD)
        .placeholder(AnsiColor::Yellow.on_default() | Effects::BOLD)
        .valid(AnsiColor::Green.on_default() | Effects::BOLD)
        .invalid(AnsiColor::Red.on_default() | Effects::BOLD)
        .error(AnsiColor::Red.on_default() | Effects::BOLD)
        .context(AnsiColor::Magenta.on_default() | Effects::BOLD)
        .context_value(AnsiColor::Cyan.on_default() | Effects::BOLD)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tone {
    Ok,
    Warn,
    Err,
    Muted,
}

impl Tone {
    fn ansi(self) -> &'static str {
        match self {
            Self::Ok => BOLD_GREEN,
            Self::Warn => BOLD_YELLOW,
            Self::Err => BOLD_RED,
            Self::Muted => DIM,
        }
    }
}

#[must_use]
pub(crate) fn paint(text: &str, ansi: &str, styled: bool) -> String {
    if styled {
        format!("{ansi}{text}{RESET}")
    } else {
        text.to_owned()
    }
}

#[must_use]
pub(crate) fn fmt_status(text: &str, tone: Tone, styled: bool) -> String {
    paint(text, tone.ansi(), styled)
}

fn is_command_phrase(token: &str) -> bool {
    let trimmed = token.trim_start();
    const CMDS: &[&str] = &[
        "rig ",
        "flatpak ",
        "pacman ",
        "apt ",
        "apt-get ",
        "dpkg ",
        "dnf ",
        "dnf5 ",
        "zypper ",
        "apk ",
        "snap ",
        "paru ",
        "yay ",
        "sudo ",
        "paccache ",
        "makepkg ",
    ];
    CMDS.iter().any(|p| trimmed.starts_with(p))
}

fn is_flag_boundary(prev: Option<char>) -> bool {
    matches!(prev, None | Some(' ' | '\t' | '\n' | '(' | '[' | ',' | '/'))
}

fn is_flag_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_'
}

fn is_word_boundary(c: Option<char>) -> bool {
    !matches!(c, Some(ch) if ch.is_ascii_alphanumeric() || ch == '_')
}

/// Highlights inline commands (`'rig setup'`), flags (`--yes`), and `CONFIRM` inside CLI prose.
/// Returns `msg` verbatim when `styled` is `false`.
#[must_use]
pub(crate) fn style_inline_message(msg: &str, styled: bool) -> String {
    if !styled {
        return msg.to_owned();
    }
    let chars: Vec<char> = msg.chars().collect();
    let mut out = String::with_capacity(msg.len() + 32);
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        let prev = (i > 0).then(|| chars[i - 1]);

        // Highlight single-quoted commands/values like 'rig setup' or 'flatpak'.
        // Skip apostrophes inside contractions such as won't / isn't / doesn't.
        if ch == '\''
            && is_word_boundary(prev)
            && let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == '\'')
        {
            let end = i + 1 + rel_end;
            let inner: String = chars[i + 1..end].iter().collect();
            if !inner.is_empty() && inner.len() <= 80 && !inner.contains('\n') {
                let color = if is_command_phrase(&inner) || inner.starts_with("--") {
                    BOLD_GREEN
                } else if inner == "CONFIRM" {
                    BOLD_YELLOW
                } else {
                    CYAN
                };
                out.push_str(DIM);
                out.push('\'');
                out.push_str(RESET);
                out.push_str(color);
                out.push_str(&inner);
                out.push_str(RESET);
                out.push_str(DIM);
                out.push('\'');
                out.push_str(RESET);
                i = end + 1;
                continue;
            }
        }

        // Highlight long flags like --yes, --dry-run, --aur-helper.
        if ch == '-'
            && i + 2 < chars.len()
            && chars[i + 1] == '-'
            && chars[i + 2].is_ascii_alphabetic()
            && is_flag_boundary(prev)
        {
            let mut end = i + 2;
            while end < chars.len() && is_flag_char(chars[end]) {
                end += 1;
            }
            out.push_str(BOLD_GREEN);
            for &c in &chars[i..end] {
                out.push(c);
            }
            out.push_str(RESET);
            i = end;
            continue;
        }

        // Highlight exact CONFIRM keyword.
        if ch == 'C'
            && i + 7 <= chars.len()
            && is_word_boundary(prev)
            && is_word_boundary(chars.get(i + 7).copied())
            && chars[i..i + 7].iter().copied().eq("CONFIRM".chars())
        {
            out.push_str(BOLD_YELLOW);
            out.push_str("CONFIRM");
            out.push_str(RESET);
            i += 7;
            continue;
        }

        out.push(ch);
        i += 1;
    }
    out
}

/// Strips markdown backticks from help prose and styles backticked tokens, `--flags`, and `CONFIRM`.
#[must_use]
pub(crate) fn style_help_prose(text: &str, styled: bool) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + 32);
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        let prev = (i > 0).then(|| chars[i - 1]);

        if ch == '`'
            && let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == '`')
        {
            let end = i + 1 + rel_end;
            let inner: String = chars[i + 1..end].iter().collect();
            if styled {
                let color = if is_command_phrase(&inner) || inner.starts_with("--") {
                    BOLD_GREEN
                } else if inner == "CONFIRM" {
                    BOLD_YELLOW
                } else {
                    CYAN
                };
                out.push_str(color);
                out.push_str(&inner);
                out.push_str(RESET);
            } else {
                out.push_str(&inner);
            }
            i = end + 1;
            continue;
        }

        if styled {
            if ch == '-'
                && i + 2 < chars.len()
                && chars[i + 1] == '-'
                && chars[i + 2].is_ascii_alphabetic()
                && is_flag_boundary(prev)
            {
                let mut end = i + 2;
                while end < chars.len() && is_flag_char(chars[end]) {
                    end += 1;
                }
                out.push_str(BOLD_GREEN);
                for &c in &chars[i..end] {
                    out.push(c);
                }
                out.push_str(RESET);
                i = end;
                continue;
            }
            if ch == 'C'
                && i + 7 <= chars.len()
                && is_word_boundary(prev)
                && is_word_boundary(chars.get(i + 7).copied())
                && chars[i..i + 7].iter().copied().eq("CONFIRM".chars())
            {
                out.push_str(BOLD_YELLOW);
                out.push_str("CONFIRM");
                out.push_str(RESET);
                i += 7;
                continue;
            }
        }

        out.push(ch);
        i += 1;
    }
    out
}

#[must_use]
pub(crate) fn fmt_error_line(msg: &str, styled: bool) -> String {
    if styled {
        format!(
            "{BOLD_RED}error:{RESET} {}",
            style_inline_message(msg, true)
        )
    } else {
        format!("error: {msg}")
    }
}

#[must_use]
pub(crate) fn fmt_warning_line(msg: &str, styled: bool) -> String {
    if styled {
        format!(
            "{BOLD_YELLOW}warning:{RESET} {}",
            style_inline_message(msg, true)
        )
    } else {
        format!("warning: {msg}")
    }
}

#[must_use]
pub(crate) fn fmt_conflict_line(msg: &str, styled: bool) -> String {
    if styled {
        format!(
            "{BOLD_MAGENTA}conflict:{RESET} {}",
            style_inline_message(msg, true)
        )
    } else {
        format!("conflict: {msg}")
    }
}

#[must_use]
pub(crate) fn fmt_note_line(msg: &str, styled: bool) -> String {
    if styled {
        format!(
            "{BOLD_BLUE}note:{RESET} {}",
            style_inline_message(msg, true)
        )
    } else {
        format!("note: {msg}")
    }
}

#[must_use]
pub(crate) fn fmt_hint_line(hint: &str, styled: bool) -> String {
    if !styled {
        return hint.to_owned();
    }
    if let Some(body) = hint.strip_prefix("hint: ") {
        format!(
            "{BOLD_CYAN}hint:{RESET} {}",
            style_inline_message(body, true)
        )
    } else {
        format!(
            "{BOLD_CYAN}hint:{RESET} {}",
            style_inline_message(hint, true)
        )
    }
}

#[must_use]
pub(crate) fn fmt_tip_line(msg: &str, styled: bool) -> String {
    if styled {
        format!(
            "{BOLD_GREEN}Tip:{RESET} {}",
            style_inline_message(msg, true)
        )
    } else {
        format!("Tip: {msg}")
    }
}

#[must_use]
pub(crate) fn fmt_try_line(cmd: &str, styled: bool) -> String {
    if styled {
        format!("{DIM}Try:{RESET} {BOLD_GREEN}{cmd}{RESET}")
    } else {
        format!("Try: {cmd}")
    }
}

#[must_use]
pub(crate) fn fmt_heading(title: &str, styled: bool) -> String {
    paint(title, BOLD_CYAN, styled)
}

#[must_use]
pub(crate) fn fmt_section(title: &str, styled: bool) -> String {
    if styled {
        format!("{DIM}──{RESET} {BOLD_CYAN}{title}{RESET} {DIM}──{RESET}")
    } else {
        format!("=== {title} ===")
    }
}

#[must_use]
pub(crate) fn fmt_brand_line(styled: bool) -> String {
    if styled {
        format!(
            "{BOLD_CYAN}rig{RESET} {DIM}·{RESET} {BOLD_WHITE}Cross-distro package manager TUI & CLI{RESET}"
        )
    } else {
        "rig — Cross-distro package manager TUI & CLI".to_owned()
    }
}

#[must_use]
pub(crate) fn fmt_help_example(cmd: &str, desc: &str, width: usize, styled: bool) -> String {
    if styled {
        format!("  {BOLD_GREEN}{cmd:<width$}{RESET}  {DIM}{desc}{RESET}")
    } else {
        format!("  {cmd:<width$}  {desc}")
    }
}

#[must_use]
pub(crate) fn fmt_kv(indent: &str, label: &str, width: usize, value: &str, styled: bool) -> String {
    if value.is_empty() {
        if styled {
            format!("{indent}{CYAN}{label:<width$}{RESET} {DIM}:{RESET}")
        } else {
            format!("{indent}{label:<width$}:")
        }
    } else if styled {
        format!("{indent}{CYAN}{label:<width$}{RESET} {DIM}:{RESET} {value}")
    } else {
        format!("{indent}{label:<width$}: {value}")
    }
}

/// Renders a package identifier such as `extra/ripgrep`, `aur/paru`, or `flatpak:flathub/app`.
#[must_use]
pub(crate) fn fmt_pkg_id(full: &str, styled: bool) -> String {
    if !styled {
        return full.to_owned();
    }
    if let Some((prefix, name)) = full.rsplit_once('/') {
        let prefix_color = if prefix == "aur" || prefix == "local" {
            BOLD_MAGENTA
        } else if prefix.starts_with("flatpak") || prefix == "snap" {
            BOLD_BLUE
        } else {
            DIM
        };
        format!("{prefix_color}{prefix}/{RESET}{BOLD_WHITE}{name}{RESET}")
    } else if let Some((prefix, name)) = full.split_once(':') {
        format!("{DIM}{prefix}:{RESET}{BOLD_WHITE}{name}{RESET}")
    } else {
        format!("{BOLD_WHITE}{full}{RESET}")
    }
}

#[must_use]
pub(crate) fn fmt_pkg_tag(tag: &str, styled: bool) -> String {
    if !styled {
        return format!("[{tag}]");
    }
    let color = match tag {
        "installed" => BOLD_GREEN,
        "update" => BOLD_YELLOW,
        "foreign" => BOLD_MAGENTA,
        "user" => BOLD_BLUE,
        _ => CYAN,
    };
    format!("{DIM}[{RESET}{color}{tag}{RESET}{DIM}]{RESET}")
}

#[must_use]
pub(crate) fn fmt_pkg_tags(tags: &[&str], styled: bool) -> String {
    if tags.is_empty() {
        return String::new();
    }
    if !styled {
        return format!(" [{}]", tags.join(", "));
    }
    let inner: Vec<String> = tags
        .iter()
        .map(|t| {
            let color = match *t {
                "installed" => BOLD_GREEN,
                "update" => BOLD_YELLOW,
                "foreign" => BOLD_MAGENTA,
                "user" => BOLD_BLUE,
                _ => CYAN,
            };
            format!("{color}{t}{RESET}")
        })
        .collect();
    format!(
        " {DIM}[{RESET}{}{DIM}]{RESET}",
        inner.join(&format!("{DIM}, {RESET}"))
    )
}

#[must_use]
pub(crate) fn fmt_search_row(
    indent: &str,
    pkg_id: &str,
    version: &str,
    tags: &[&str],
    desc: &str,
    styled: bool,
) -> String {
    let id = fmt_pkg_id(pkg_id, styled);
    let ver = paint(version, CYAN, styled);
    let tag_str = fmt_pkg_tags(tags, styled);
    if desc.is_empty() {
        format!("{indent}{id} {ver}{tag_str}")
    } else if styled {
        format!("{indent}{id} {ver}{tag_str} {DIM}—{RESET} {desc}")
    } else {
        format!("{indent}{pkg_id} {version}{tag_str} — {desc}")
    }
}

#[must_use]
pub(crate) fn fmt_list_row(
    pkg_id: &str,
    version: &str,
    extra_tag: Option<&str>,
    styled: bool,
) -> String {
    let id = fmt_pkg_id(pkg_id, styled);
    let ver = paint(version, CYAN, styled);
    match extra_tag {
        Some(tag) => format!("{id} {ver} {}", fmt_pkg_tag(tag, styled)),
        None => format!("{id} {ver}"),
    }
}

#[must_use]
pub(crate) fn fmt_history_row(
    ts: &str,
    success: bool,
    action: &str,
    pkgs: &str,
    exit_str: &str,
    styled: bool,
) -> String {
    let status = if success {
        fmt_status("ok", Tone::Ok, styled)
    } else {
        fmt_status("failed", Tone::Err, styled)
    };
    if styled {
        let pad = if success { "    " } else { "" };
        format!(
            "{DIM}{ts}{RESET}  {DIM}[{RESET}{status}{DIM}]{RESET}{pad} {BOLD_CYAN}{action:<8}{RESET}  {pkgs}  {DIM}(exit: {exit_str}){RESET}"
        )
    } else {
        format!("{ts}  [{status}] {action}  {pkgs}  (exit: {exit_str})")
    }
}

#[must_use]
pub(crate) fn fmt_prompt(question: &str, choices: &str, styled: bool) -> String {
    if styled {
        format!("{BOLD_CYAN}{question}{RESET} {BOLD}{choices}{RESET} ")
    } else {
        format!("{question} {choices} ")
    }
}

#[must_use]
pub(crate) fn fmt_count(count: usize, label: &str, styled: bool) -> String {
    let text = format!("({count} {label})");
    paint(&text, DIM, styled)
}

#[must_use]
pub(crate) fn fmt_cancelled(styled: bool) -> String {
    paint("Cancelled.", BOLD_YELLOW, styled)
}

#[must_use]
pub(crate) fn fmt_ok_line(msg: &str, styled: bool) -> String {
    if styled {
        format!("{BOLD_GREEN}✓{RESET} {msg}")
    } else {
        msg.to_owned()
    }
}

#[must_use]
pub(crate) fn fmt_dry_run_footer(styled: bool) -> String {
    paint("(dry-run: no changes made)", BOLD_YELLOW, styled)
}

pub(crate) fn eprintln_error(msg: &str) {
    eprintln!("{}", fmt_error_line(msg, stderr_styled()));
}

pub(crate) fn eprintln_warning(msg: &str) {
    eprintln!("{}", fmt_warning_line(msg, stderr_styled()));
}

pub(crate) fn eprintln_conflict(msg: &str) {
    eprintln!("{}", fmt_conflict_line(msg, stderr_styled()));
}

pub(crate) fn eprintln_note(msg: &str) {
    eprintln!("{}", fmt_note_line(msg, stderr_styled()));
}

pub(crate) fn eprintln_hint_with(hint: &str, no_color: bool) {
    eprintln!(
        "{}",
        fmt_hint_line(hint, stderr_styled_with_no_color(no_color))
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_color_decision_honors_precedence() {
        assert_eq!(
            resolve_color_decision(
                ColorMode::Never,
                ColorMode::Always,
                Some("1"),
                None,
                Some("1"),
                Some("xterm-256color")
            ),
            ColorDecision::Never
        );
        assert_eq!(
            resolve_color_decision(
                ColorMode::Always,
                ColorMode::Never,
                None,
                Some("1"),
                Some("0"),
                Some("dumb")
            ),
            ColorDecision::Always
        );
        assert_eq!(
            resolve_color_decision(
                ColorMode::Auto,
                ColorMode::Auto,
                None,
                Some("1"),
                None,
                Some("xterm-256color")
            ),
            ColorDecision::Never
        );
        assert_eq!(
            resolve_color_decision(
                ColorMode::Auto,
                ColorMode::Auto,
                Some("1"),
                Some("1"),
                None,
                Some("dumb")
            ),
            ColorDecision::Always
        );
        assert_eq!(
            resolve_color_decision(
                ColorMode::Auto,
                ColorMode::Auto,
                None,
                None,
                Some("0"),
                Some("xterm-256color")
            ),
            ColorDecision::Never
        );
        assert_eq!(
            resolve_color_decision(
                ColorMode::Auto,
                ColorMode::Auto,
                None,
                None,
                None,
                Some("dumb")
            ),
            ColorDecision::Never
        );
        assert_eq!(
            resolve_color_decision(
                ColorMode::Auto,
                ColorMode::Auto,
                None,
                None,
                None,
                Some("xterm-256color")
            ),
            ColorDecision::Auto
        );
    }

    #[test]
    fn pre_scan_reads_color_flag_variants_and_stops_at_double_dash() {
        let a = vec![
            OsString::from("rig"),
            OsString::from("--color"),
            OsString::from("never"),
            OsString::from("--help"),
        ];
        assert_eq!(pre_scan_cli_color(&a), ColorMode::Never);

        let b = vec![
            OsString::from("rig"),
            OsString::from("--color=always"),
            OsString::from("doctor"),
        ];
        assert_eq!(pre_scan_cli_color(&b), ColorMode::Always);

        let c = vec![
            OsString::from("rig"),
            OsString::from("--"),
            OsString::from("--color=never"),
        ];
        assert_eq!(pre_scan_cli_color(&c), ColorMode::Auto);
    }

    #[test]
    fn plain_formatting_emits_zero_ansi_and_strips_backticks() {
        assert!(!fmt_error_line("missing 'rig setup' --yes", false).contains('\x1b'));
        assert!(!fmt_warning_line("stale cache", false).contains('\x1b'));
        assert!(!fmt_hint_line("hint: run 'rig update'", false).contains('\x1b'));
        assert!(!fmt_section("Official", false).contains('\x1b'));
        assert_eq!(fmt_section("Official", false), "=== Official ===");
        assert_eq!(
            style_help_prose("Print (`zsh`, `bash`, or `fish`) with --all", false),
            "Print (zsh, bash, or fish) with --all"
        );
        assert!(
            !fmt_search_row(
                "  ",
                "extra/ripgrep",
                "14.1.0",
                &["installed"],
                "Fast grep",
                false
            )
            .contains('\x1b')
        );
    }

    #[test]
    fn styled_formatting_highlights_commands_flags_and_confirm() {
        let msg = fmt_error_line(
            "Run 'rig setup' or pass --yes; type CONFIRM. Won't skip.",
            true,
        );
        assert!(msg.contains("\x1b[1;31merror:\x1b[0m"), "got: {msg}");
        assert!(msg.contains("\x1b[1;32mrig setup\x1b[0m"), "got: {msg}");
        assert!(msg.contains("\x1b[1;32m--yes\x1b[0m"), "got: {msg}");
        assert!(msg.contains("\x1b[1;33mCONFIRM\x1b[0m"), "got: {msg}");
        assert!(msg.contains("Won't skip."), "contraction mangled: {msg}");

        let prose = style_help_prose("Use `repo/name`, `aur/name`, or --all with CONFIRM", true);
        assert!(!prose.contains('`'), "raw backtick left: {prose}");
        assert!(prose.contains("\x1b[36mrepo/name\x1b[0m"), "got: {prose}");
        assert!(prose.contains("\x1b[1;32m--all\x1b[0m"), "got: {prose}");
        assert!(prose.contains("\x1b[1;33mCONFIRM\x1b[0m"), "got: {prose}");
    }
}
