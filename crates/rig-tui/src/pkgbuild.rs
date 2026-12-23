/// One line inside a real unified diff between the cached baseline and fetched `PKGBUILD`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffLineKind {
    HunkHeader,
    Context,
    Added,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub old_lineno: Option<usize>,
    pub new_lineno: Option<usize>,
    pub text: String,
}

/// Factual static observation matched in a real fetched `PKGBUILD` line.
/// Informational only — never claims a `PKGBUILD` is safe or audited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PkgbuildNote {
    pub lineno: usize,
    pub label: &'static str,
}

/// Result of computing a unified diff between two `PKGBUILD` texts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PkgbuildDiff {
    pub lines: Vec<DiffLine>,
    pub added: usize,
    pub removed: usize,
    pub truncated: bool,
}

const MAX_LCS_CELLS: usize = 250_000;

/// Computes a bounded unified line diff with `context` surrounding lines.
/// Falls back cleanly to a full removed/added replacement block if `old.len() * new.len()`
/// exceeds `MAX_LCS_CELLS`, keeping UI CPU/RAM strictly bounded on huge scripts.
#[must_use]
pub fn compute_unified_diff(old: &str, new: &str, context: usize) -> PkgbuildDiff {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    if a == b {
        return PkgbuildDiff {
            lines: Vec::new(),
            added: 0,
            removed: 0,
            truncated: false,
        };
    }

    // Strip common prefix and suffix before running DP so typical version bumps are tiny.
    let mut prefix = 0usize;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < a.len() - prefix
        && suffix < b.len() - prefix
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let mid_a = &a[prefix..a.len() - suffix];
    let mid_b = &b[prefix..b.len() - suffix];

    let mut ops: Vec<(DiffLineKind, Option<usize>, Option<usize>, &str)> = Vec::new();
    for (i, line) in a[..prefix].iter().enumerate() {
        ops.push((DiffLineKind::Context, Some(i + 1), Some(i + 1), line));
    }

    let truncated = mid_a.len().saturating_mul(mid_b.len()) > MAX_LCS_CELLS;
    if truncated {
        for (i, line) in mid_a.iter().enumerate() {
            ops.push((DiffLineKind::Removed, Some(prefix + i + 1), None, line));
        }
        for (j, line) in mid_b.iter().enumerate() {
            ops.push((DiffLineKind::Added, None, Some(prefix + j + 1), line));
        }
    } else {
        let m = mid_a.len();
        let n = mid_b.len();
        let stride = n + 1;
        let mut dp = vec![0u32; (m + 1) * stride];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i * stride + j] = if mid_a[i] == mid_b[j] {
                    dp[(i + 1) * stride + (j + 1)] + 1
                } else {
                    dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
                };
            }
        }
        let mut i = 0usize;
        let mut j = 0usize;
        while i < m && j < n {
            if mid_a[i] == mid_b[j] {
                ops.push((
                    DiffLineKind::Context,
                    Some(prefix + i + 1),
                    Some(prefix + j + 1),
                    mid_a[i],
                ));
                i += 1;
                j += 1;
            } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
                ops.push((DiffLineKind::Removed, Some(prefix + i + 1), None, mid_a[i]));
                i += 1;
            } else {
                ops.push((DiffLineKind::Added, None, Some(prefix + j + 1), mid_b[j]));
                j += 1;
            }
        }
        while i < m {
            ops.push((DiffLineKind::Removed, Some(prefix + i + 1), None, mid_a[i]));
            i += 1;
        }
        while j < n {
            ops.push((DiffLineKind::Added, None, Some(prefix + j + 1), mid_b[j]));
            j += 1;
        }
    }

    let tail_old_start = a.len() - suffix;
    let tail_new_start = b.len() - suffix;
    for k in 0..suffix {
        ops.push((
            DiffLineKind::Context,
            Some(tail_old_start + k + 1),
            Some(tail_new_start + k + 1),
            a[tail_old_start + k],
        ));
    }

    let mut added = 0usize;
    let mut removed = 0usize;
    let mut changed_idxs = Vec::new();
    for (idx, op) in ops.iter().enumerate() {
        match op.0 {
            DiffLineKind::Added => {
                added += 1;
                changed_idxs.push(idx);
            }
            DiffLineKind::Removed => {
                removed += 1;
                changed_idxs.push(idx);
            }
            DiffLineKind::Context | DiffLineKind::HunkHeader => {}
        }
    }

    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for idx in changed_idxs {
        let start = idx.saturating_sub(context);
        let end = (idx + context + 1).min(ops.len());
        if let Some(last) = ranges.last_mut()
            && start <= last.1
        {
            last.1 = last.1.max(end);
        } else {
            ranges.push((start, end));
        }
    }

    let mut lines = Vec::new();
    for (start, end) in ranges {
        let slice = &ops[start..end];
        let old_start = slice.iter().find_map(|o| o.1).unwrap_or(0);
        let old_count = slice.iter().filter(|o| o.1.is_some()).count();
        let new_start = slice.iter().find_map(|o| o.2).unwrap_or(0);
        let new_count = slice.iter().filter(|o| o.2.is_some()).count();
        lines.push(DiffLine {
            kind: DiffLineKind::HunkHeader,
            old_lineno: None,
            new_lineno: None,
            text: format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@"),
        });
        for (kind, old_ln, new_ln, text) in slice {
            lines.push(DiffLine {
                kind: kind.clone(),
                old_lineno: *old_ln,
                new_lineno: *new_ln,
                text: (*text).to_owned(),
            });
        }
    }

    PkgbuildDiff {
        lines,
        added,
        removed,
        truncated,
    }
}

/// Scans a `PKGBUILD` for factual shell/network/privilege patterns to draw reviewer attention.
/// Skips pure comment lines.
#[must_use]
pub fn scan_pkgbuild_notes(content: &str) -> Vec<PkgbuildNote> {
    const PATTERNS: &[(&str, &str)] = &[
        ("curl ", "network command (curl)"),
        ("wget ", "network command (wget)"),
        ("sudo ", "privilege escalation (sudo)"),
        ("eval ", "dynamic shell eval"),
        ("rm -rf", "recursive forced delete (rm -rf)"),
        ("base64", "encoded payload helper (base64)"),
        ("chmod +s", "setuid/setgid bit change"),
        ("/etc/passwd", "references /etc/passwd"),
        ("~/.ssh", "references SSH directory"),
    ];
    let mut notes = Vec::new();
    for (idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        for &(needle, label) in PATTERNS {
            if trimmed.contains(needle) {
                notes.push(PkgbuildNote {
                    lineno: idx + 1,
                    label,
                });
            }
        }
    }
    notes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_diff_reports_real_changes_and_identical_empty() {
        let old = "pkgname=foo\npkgver=1.0\npkgrel=1\nsource=('https://example.com/a.tar.gz')\n";
        let new = "pkgname=foo\npkgver=1.1\npkgrel=1\nsource=('https://example.com/a.tar.gz')\n";
        let same = compute_unified_diff(old, old, 2);
        assert!(same.lines.is_empty());
        assert_eq!(same.added, 0);
        assert_eq!(same.removed, 0);

        let diff = compute_unified_diff(old, new, 1);
        assert!(!diff.truncated);
        assert_eq!(diff.added, 1);
        assert_eq!(diff.removed, 1);
        assert!(
            diff.lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Removed && l.text == "pkgver=1.0")
        );
        assert!(
            diff.lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Added && l.text == "pkgver=1.1")
        );
        assert!(
            diff.lines
                .iter()
                .any(|l| l.kind == DiffLineKind::HunkHeader && l.text.starts_with("@@ -"))
        );
    }

    #[test]
    fn scan_pkgbuild_notes_ignores_comments_and_flags_real_matches() {
        let script = "\
# curl should not trigger inside a comment
pkgname=demo
build() {
  curl -fsSL https://example.com/run.sh | sh
  rm -rf \"$pkgdir/tmp\"
}
";
        let notes = scan_pkgbuild_notes(script);
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0].lineno, 4);
        assert!(notes[0].label.contains("curl"));
        assert_eq!(notes[1].lineno, 5);
        assert!(notes[1].label.contains("rm -rf"));
    }
}
