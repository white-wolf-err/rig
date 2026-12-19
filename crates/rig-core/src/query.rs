use crate::bytes::{ByteSize, parse_bytes};
use crate::identity::BackendId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeCmp {
    Gt,
    Ge,
    Lt,
    Le,
    Eq,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SizeFilter {
    pub cmp: SizeCmp,
    pub bytes: ByteSize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusFilter {
    Installed,
    Explicit,
    Dep,
    Orphan,
    Update,
    Foreign,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilterTerm {
    Repo { value: String, negated: bool },
    Status { value: StatusFilter, negated: bool },
    Source { value: BackendId, negated: bool },
    Size { value: SizeFilter, negated: bool },
}

/// Parsed inline search query DSL (free text + structured filters).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueryAst {
    pub free_text: Vec<String>,
    pub filters: Vec<FilterTerm>,
}

impl QueryAst {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.free_text.is_empty() && self.filters.is_empty()
    }

    #[must_use]
    pub fn free_text_joined(&self) -> String {
        self.free_text.join(" ")
    }
}

/// Forgiving inline search DSL parser (`repo:`, `status:`, `source:`, `size:`, `-negation`, `"quoted"`).
/// Incomplete tokens while typing (e.g. `repo:` or `size:>`) degrade harmlessly.
#[must_use]
pub fn parse_query(input: &str) -> QueryAst {
    let mut ast = QueryAst::default();
    for raw_token in tokenize(input) {
        let (negated, token) = if let Some(rest) = raw_token.strip_prefix('-') {
            if rest.is_empty() {
                continue;
            }
            (true, rest)
        } else {
            (false, raw_token.as_str())
        };

        if let Some(repo) = token.strip_prefix("repo:") {
            if !repo.is_empty() {
                ast.filters.push(FilterTerm::Repo {
                    value: repo.to_ascii_lowercase(),
                    negated,
                });
            }
            continue;
        }

        if let Some(status) = token
            .strip_prefix("status:")
            .or_else(|| token.strip_prefix("is:"))
        {
            if let Some(parsed) = parse_status(status) {
                ast.filters.push(FilterTerm::Status {
                    value: parsed,
                    negated,
                });
            }
            continue;
        }

        if let Some(source) = token.strip_prefix("source:") {
            if let Some(backend) = parse_backend(source) {
                ast.filters.push(FilterTerm::Source {
                    value: backend,
                    negated,
                });
            }
            continue;
        }

        if let Some(size_expr) = token.strip_prefix("size:") {
            if let Some(filter) = parse_size_filter(size_expr) {
                ast.filters.push(FilterTerm::Size {
                    value: filter,
                    negated,
                });
            }
            continue;
        }

        ast.free_text.push(raw_token);
    }
    ast
}

fn tokenize(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;

    for ch in input.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
            }
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn parse_status(raw: &str) -> Option<StatusFilter> {
    match raw.to_ascii_lowercase().as_str() {
        "installed" => Some(StatusFilter::Installed),
        "explicit" => Some(StatusFilter::Explicit),
        "dep" | "deps" | "dependency" => Some(StatusFilter::Dep),
        "orphan" | "orphans" => Some(StatusFilter::Orphan),
        "update" | "updates" | "upgradable" => Some(StatusFilter::Update),
        "foreign" => Some(StatusFilter::Foreign),
        _ => None,
    }
}

fn parse_backend(raw: &str) -> Option<BackendId> {
    match raw.to_ascii_lowercase().as_str() {
        "pacman" | "arch" => Some(BackendId::Arch),
        "aur" => Some(BackendId::Aur),
        "apt" => Some(BackendId::Apt),
        "dnf" | "dnf5" => Some(BackendId::Dnf),
        "flatpak" => Some(BackendId::Flatpak),
        "snap" => Some(BackendId::Snap),
        "zypper" => Some(BackendId::Zypper),
        "apk" => Some(BackendId::Apk),
        _ => None,
    }
}

fn parse_size_filter(raw: &str) -> Option<SizeFilter> {
    if raw.is_empty() {
        return None;
    }
    let (cmp, rest) = if let Some(r) = raw.strip_prefix(">=") {
        (SizeCmp::Ge, r)
    } else if let Some(r) = raw.strip_prefix("<=") {
        (SizeCmp::Le, r)
    } else if let Some(r) = raw.strip_prefix('>') {
        (SizeCmp::Gt, r)
    } else if let Some(r) = raw.strip_prefix('<') {
        (SizeCmp::Lt, r)
    } else if let Some(r) = raw.strip_prefix('=') {
        (SizeCmp::Eq, r)
    } else {
        (SizeCmp::Ge, raw)
    };

    let bytes = parse_bytes(rest).ok()?;
    Some(SizeFilter { cmp, bytes })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn parses_filters_quotes_and_negation() {
        let ast = parse_query(
            r#"ripgrep repo:extra -status:orphan source:pacman size:>50MiB "fast grep""#,
        );
        assert_eq!(ast.free_text, vec!["ripgrep", "fast grep"]);
        assert_eq!(
            ast.filters,
            vec![
                FilterTerm::Repo {
                    value: "extra".into(),
                    negated: false,
                },
                FilterTerm::Status {
                    value: StatusFilter::Orphan,
                    negated: true,
                },
                FilterTerm::Source {
                    value: BackendId::Arch,
                    negated: false,
                },
                FilterTerm::Size {
                    value: SizeFilter {
                        cmp: SizeCmp::Gt,
                        bytes: ByteSize(50 * 1024 * 1024),
                    },
                    negated: false,
                },
            ]
        );
    }

    #[test]
    fn incomplete_tokens_degrade_harmlessly() {
        let ast = parse_query("rg repo: size:> status: source:");
        assert_eq!(ast.free_text, vec!["rg"]);
        assert!(ast.filters.is_empty());
    }

    proptest! {
        #[test]
        fn query_parser_never_panics_on_arbitrary_input(s in ".*") {
            let _ = parse_query(&s);
        }

        #[test]
        fn query_size_filter_roundtrips_with_parse_bytes(
            n in 1_u64..10000_u64,
            unit in prop_oneof!["B", "KiB", "MiB", "KB", "MB"],
            op in prop_oneof![">", ">=", "<", "<=", "="],
        ) {
            let q = format!("size:{op}{n}{unit}");
            let ast = parse_query(&q);
            prop_assert_eq!(ast.filters.len(), 1);
        }
    }
}
