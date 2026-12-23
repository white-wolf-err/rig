use crate::bytes::{ByteSize, ParseBytesError, format_bytes_iec, parse_bytes};
use crate::identity::BackendId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeCmp {
    Gt,
    Ge,
    Lt,
    Le,
    Eq,
}

impl SizeCmp {
    #[must_use]
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Gt => ">",
            Self::Ge => "≥",
            Self::Lt => "<",
            Self::Le => "≤",
            Self::Eq => "=",
        }
    }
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

impl StatusFilter {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Installed => "installed",
            Self::Explicit => "explicit",
            Self::Dep => "dep",
            Self::Orphan => "orphan",
            Self::Update => "update",
            Self::Foreign => "foreign",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilterTerm {
    Repo { value: String, negated: bool },
    Status { value: StatusFilter, negated: bool },
    Source { value: BackendId, negated: bool },
    Size { value: SizeFilter, negated: bool },
}

impl FilterTerm {
    /// Human-readable chip label reflecting the exact evaluated predicate.
    #[must_use]
    pub fn display_chip(&self) -> String {
        match self {
            Self::Repo { value, negated } => {
                if *negated {
                    format!("¬repo:{value}")
                } else {
                    format!("repo:{value}")
                }
            }
            Self::Status { value, negated } => {
                if *negated {
                    format!("¬is:{}", value.as_str())
                } else {
                    format!("is:{}", value.as_str())
                }
            }
            Self::Source { value, negated } => {
                if *negated {
                    format!("¬source:{}", value.as_str())
                } else {
                    format!("source:{}", value.as_str())
                }
            }
            Self::Size { value, negated } => {
                let prefix = if *negated { "¬size" } else { "size" };
                format!(
                    "{prefix} {} {}",
                    value.cmp.symbol(),
                    format_bytes_iec(value.bytes)
                )
            }
        }
    }
}

/// Actionable diagnostic emitted for an incomplete or invalid filter token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryDiagnostic {
    pub token: String,
    pub message: String,
}

/// Parsed inline search query DSL (free text + structured filters + diagnostics).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueryAst {
    pub free_text: Vec<String>,
    pub filters: Vec<FilterTerm>,
    pub diagnostics: Vec<QueryDiagnostic>,
}

impl QueryAst {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.free_text.is_empty() && self.filters.is_empty() && self.diagnostics.is_empty()
    }

    #[must_use]
    pub fn free_text_joined(&self) -> String {
        self.free_text.join(" ")
    }
}

/// Forgiving inline search DSL parser (`repo:`, `status:`/`is:`, `source:`, `size:`, `-`/`!`/`¬` negation, `"quoted"`).
/// Filter keys and values are matched case-insensitively. Quoted tokens always remain
/// literal `free_text`. Incomplete or invalid tokens emit structured [`QueryDiagnostic`]
/// entries instead of being silently dropped or misparsed.
///
/// For `size:` filters:
/// - Explicit operators (`>`, `>=`, `<`, `<=`, `=`) are always honored (including optional whitespace before the value, e.g. `size:> 50MiB`).
/// - With an explicit unit and no operator (`size:0B`, `size:57B`, `size:50MiB`), the default is `>=`.
/// - Bare `size:0` (no unit, no operator) is shorthand for `size:=0B`; bare non-zero numbers emit a diagnostic.
#[must_use]
pub fn parse_query(input: &str) -> QueryAst {
    let mut ast = QueryAst::default();
    let (tokens, unclosed_quote_token) = tokenize(input);
    let mut iter = tokens.into_iter().peekable();

    while let Some(tok) = iter.next() {
        if tok.had_quotes {
            ast.free_text.push(tok.text);
            continue;
        }
        let raw_token = tok.text;
        let (negated, token) = if let Some(rest) = raw_token
            .strip_prefix('-')
            .or_else(|| raw_token.strip_prefix('!'))
            .or_else(|| raw_token.strip_prefix('¬'))
        {
            if rest.is_empty() {
                ast.free_text.push(raw_token);
                continue;
            }
            (true, rest)
        } else {
            (false, raw_token.as_str())
        };

        if let Some((raw_key, raw_val)) = token.split_once(':') {
            let key = raw_key.to_ascii_lowercase();
            match key.as_str() {
                "repo" => {
                    if raw_val.is_empty() {
                        ast.diagnostics.push(QueryDiagnostic {
                            token: raw_token,
                            message: "empty repo (e.g. repo:extra)".to_owned(),
                        });
                    } else {
                        ast.filters.push(FilterTerm::Repo {
                            value: raw_val.to_ascii_lowercase(),
                            negated,
                        });
                    }
                    continue;
                }
                "status" | "is" => {
                    if raw_val.is_empty() {
                        ast.diagnostics.push(QueryDiagnostic {
                            token: raw_token,
                            message:
                                "expected installed, explicit, dep, orphan, update, or foreign"
                                    .to_owned(),
                        });
                    } else if let Some(parsed) = parse_status(raw_val) {
                        ast.filters.push(FilterTerm::Status {
                            value: parsed,
                            negated,
                        });
                    } else {
                        ast.diagnostics.push(QueryDiagnostic {
                            token: raw_token,
                            message:
                                "unknown status (use installed, explicit, dep, orphan, update, foreign)"
                                    .to_owned(),
                        });
                    }
                    continue;
                }
                "source" => {
                    if raw_val.is_empty() {
                        ast.diagnostics.push(QueryDiagnostic {
                            token: raw_token,
                            message:
                                "expected pacman, aur, apt, dnf, flatpak, snap, zypper, or apk"
                                    .to_owned(),
                        });
                    } else if let Some(backend) = parse_backend(raw_val) {
                        ast.filters.push(FilterTerm::Source {
                            value: backend,
                            negated,
                        });
                    } else {
                        ast.diagnostics.push(QueryDiagnostic {
                            token: raw_token,
                            message:
                                "unknown source (use pacman, aur, apt, dnf, flatpak, snap, zypper, or apk)"
                                    .to_owned(),
                        });
                    }
                    continue;
                }
                "size" => {
                    let (effective_val, diag_token) =
                        if matches!(raw_val, ">" | ">=" | "<" | "<=" | "=")
                            && let Some(next) = iter.peek()
                            && !next.had_quotes
                            && !next.text.contains(':')
                            && next
                                .text
                                .starts_with(|c: char| c.is_ascii_digit() || c == '.')
                        {
                            let next_tok = iter.next().expect("peeked token exists");
                            (
                                format!("{raw_val}{}", next_tok.text),
                                format!("{raw_token} {}", next_tok.text),
                            )
                        } else {
                            (raw_val.to_owned(), raw_token.clone())
                        };
                    match parse_size_filter_checked(&effective_val) {
                        Ok(filter) => {
                            ast.filters.push(FilterTerm::Size {
                                value: filter,
                                negated,
                            });
                        }
                        Err(msg) => {
                            ast.diagnostics.push(QueryDiagnostic {
                                token: diag_token,
                                message: msg,
                            });
                        }
                    }
                    continue;
                }
                _ => {}
            }
        }

        ast.free_text.push(raw_token);
    }

    if let Some(tok) = unclosed_quote_token {
        ast.diagnostics.push(QueryDiagnostic {
            token: tok,
            message: "unclosed quote — trailing text treated as literal search".to_owned(),
        });
    }

    ast
}

struct Token {
    text: String,
    had_quotes: bool,
}

fn tokenize(input: &str) -> (Vec<Token>, Option<String>) {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut had_quotes = false;

    for ch in input.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                had_quotes = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    tokens.push(Token {
                        text: std::mem::take(&mut current),
                        had_quotes,
                    });
                }
                had_quotes = false;
            }
            c => current.push(c),
        }
    }

    let unclosed = if in_quotes {
        Some(if current.is_empty() {
            "\"".to_owned()
        } else {
            current.clone()
        })
    } else {
        None
    };

    if !current.is_empty() {
        tokens.push(Token {
            text: current,
            had_quotes,
        });
    }
    (tokens, unclosed)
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

fn parse_size_filter_checked(raw: &str) -> Result<SizeFilter, String> {
    if raw.is_empty() {
        return Err("empty size (e.g. size:>50MiB)".to_owned());
    }
    let (cmp, has_explicit_op, rest) = if let Some(r) = raw.strip_prefix(">=") {
        (SizeCmp::Ge, true, r)
    } else if let Some(r) = raw.strip_prefix("<=") {
        (SizeCmp::Le, true, r)
    } else if let Some(r) = raw.strip_prefix('>') {
        (SizeCmp::Gt, true, r)
    } else if let Some(r) = raw.strip_prefix('<') {
        (SizeCmp::Lt, true, r)
    } else if let Some(r) = raw.strip_prefix('=') {
        (SizeCmp::Eq, true, r)
    } else {
        (SizeCmp::Ge, false, raw)
    };

    if rest.is_empty() {
        return Err("missing size value (e.g. size:>50MiB)".to_owned());
    }

    // Bare non-zero numbers like `size:57` used to silently become `>= 57 bytes`,
    // matching virtually the entire catalog when the user meant `57MiB` or `57M`.
    let has_unit = rest.chars().any(|c| c.is_ascii_alphabetic());
    let bytes = match parse_bytes(rest) {
        Ok(b) => b,
        Err(ParseBytesError::UnknownUnit(u)) => {
            return Err(format!(
                "unknown unit '{u}' (use B, K/KB/KiB, M/MB/MiB, G/GB/GiB, T/TB/TiB)"
            ));
        }
        Err(err) => return Err(err.to_string()),
    };

    if !has_unit && bytes.as_u64() > 0 {
        return Err(format!(
            "missing unit — try size:{rest}MiB, size:>{rest}MiB, or size:{rest}B"
        ));
    }

    // Bare `size:0` (unitless, no explicit op) is shorthand for `size:=0B`.
    // Every size value with an explicit unit and no operator defaults consistently to `>=`.
    let final_cmp = if !has_explicit_op && !has_unit && bytes.as_u64() == 0 {
        SizeCmp::Eq
    } else {
        cmp
    };

    Ok(SizeFilter {
        cmp: final_cmp,
        bytes,
    })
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
        assert!(ast.diagnostics.is_empty());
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
    fn filter_keys_are_case_insensitive_and_chips_reflect_exact_predicate() {
        let ast = parse_query("Repo:Extra IS:Installed Source:Pacman SIZE:>50MiB");
        assert!(ast.free_text.is_empty());
        assert!(ast.diagnostics.is_empty());
        let chips: Vec<String> = ast.filters.iter().map(FilterTerm::display_chip).collect();
        assert_eq!(
            chips,
            vec![
                "repo:extra",
                "is:installed",
                "source:pacman",
                "size > 50.0 MiB"
            ]
        );
    }

    #[test]
    fn unitless_nonzero_size_emits_diagnostic_instead_of_matching_bytes() {
        let ast = parse_query("size:57");
        assert!(ast.free_text.is_empty());
        assert!(ast.filters.is_empty());
        assert_eq!(ast.diagnostics.len(), 1);
        assert!(ast.diagnostics[0].message.contains("missing unit"));

        // Bare `size:0` means exact zero; explicit-unit values without an operator default to `>=`.
        let zero = parse_query("size:0");
        assert!(zero.diagnostics.is_empty());
        assert_eq!(
            zero.filters,
            vec![FilterTerm::Size {
                value: SizeFilter {
                    cmp: SizeCmp::Eq,
                    bytes: ByteSize(0),
                },
                negated: false,
            }]
        );

        let zero_bytes = parse_query("size:0B");
        assert!(zero_bytes.diagnostics.is_empty());
        assert_eq!(
            zero_bytes.filters,
            vec![FilterTerm::Size {
                value: SizeFilter {
                    cmp: SizeCmp::Ge,
                    bytes: ByteSize(0),
                },
                negated: false,
            }]
        );

        let exact_zero_bytes = parse_query("size:=0B");
        assert!(exact_zero_bytes.diagnostics.is_empty());
        assert_eq!(
            exact_zero_bytes.filters,
            vec![FilterTerm::Size {
                value: SizeFilter {
                    cmp: SizeCmp::Eq,
                    bytes: ByteSize(0),
                },
                negated: false,
            }]
        );

        let exact_bytes = parse_query("size:57B");
        assert!(exact_bytes.diagnostics.is_empty());
        assert_eq!(
            exact_bytes.filters,
            vec![FilterTerm::Size {
                value: SizeFilter {
                    cmp: SizeCmp::Ge,
                    bytes: ByteSize(57),
                },
                negated: false,
            }]
        );
    }

    #[test]
    fn incomplete_and_invalid_tokens_emit_diagnostics() {
        let ast = parse_query("rg repo: size:> status: source: status:bogus size:10Z foo:bar");
        assert_eq!(ast.free_text, vec!["rg", "foo:bar"]);
        assert!(ast.filters.is_empty());
        assert_eq!(ast.diagnostics.len(), 6);
        assert!(ast.diagnostics[3].message.contains("flatpak"));
        assert!(ast.diagnostics[3].message.contains("apk"));
    }

    #[test]
    fn quoted_filters_stay_free_text_and_bang_not_prefixes_negate() {
        let ast = parse_query(r#""is:installed" "repo:extra" !status:orphan ¬repo:testing"#);
        assert!(ast.diagnostics.is_empty());
        assert_eq!(ast.free_text, vec!["is:installed", "repo:extra"]);
        assert_eq!(
            ast.filters,
            vec![
                FilterTerm::Status {
                    value: StatusFilter::Orphan,
                    negated: true,
                },
                FilterTerm::Repo {
                    value: "testing".into(),
                    negated: true,
                },
            ]
        );
    }

    #[test]
    fn unclosed_quote_emits_diagnostic_and_keeps_text_searchable() {
        let ast = parse_query(r#"rg "repo:extra fast"#);
        assert_eq!(ast.free_text, vec!["rg", "repo:extra fast"]);
        assert!(ast.filters.is_empty());
        assert_eq!(ast.diagnostics.len(), 1);
        assert!(ast.diagnostics[0].message.contains("unclosed quote"));

        let trailing = parse_query(r#"rg ""#);
        assert_eq!(trailing.free_text, vec!["rg"]);
        assert_eq!(trailing.diagnostics.len(), 1);
        assert!(trailing.diagnostics[0].message.contains("unclosed quote"));
    }

    #[test]
    fn lone_negation_prefixes_are_preserved_as_literal_text() {
        let ast = parse_query("foo - ! ¬ bar");
        assert!(ast.diagnostics.is_empty());
        assert!(ast.filters.is_empty());
        assert_eq!(ast.free_text, vec!["foo", "-", "!", "¬", "bar"]);
    }

    #[test]
    fn size_filter_accepts_optional_whitespace_after_operator() {
        let ast = parse_query("size:> 50MiB -size:<= 10MB size:> rg size:> 50");
        assert_eq!(ast.free_text, vec!["rg"]);
        assert_eq!(
            ast.filters,
            vec![
                FilterTerm::Size {
                    value: SizeFilter {
                        cmp: SizeCmp::Gt,
                        bytes: ByteSize(50 * 1024 * 1024),
                    },
                    negated: false,
                },
                FilterTerm::Size {
                    value: SizeFilter {
                        cmp: SizeCmp::Le,
                        bytes: ByteSize(10_000_000),
                    },
                    negated: true,
                },
            ]
        );
        assert_eq!(ast.diagnostics.len(), 2);
        assert_eq!(ast.diagnostics[0].token, "size:>");
        assert_eq!(ast.diagnostics[1].token, "size:> 50");
    }

    proptest! {
        #[test]
        fn query_parser_never_panics_on_arbitrary_input(s in ".*") {
            let _ = parse_query(&s);
        }

        #[test]
        fn query_size_filter_roundtrips_with_parse_bytes(
            n in 0_u64..10000_u64,
            unit in prop_oneof!["B", "KiB", "MiB", "KB", "MB", "GiB", "GB"],
            op in prop_oneof!["", ">", ">=", "<", "<=", "="],
            negated in any::<bool>(),
        ) {
            let prefix = if negated { "-" } else { "" };
            let q = format!("{prefix}size:{op}{n}{unit}");
            let ast = parse_query(&q);
            prop_assert!(ast.diagnostics.is_empty(), "query={q} diagnostics={:?}", ast.diagnostics);
            prop_assert!(ast.free_text.is_empty(), "query={q} free_text={:?}", ast.free_text);
            prop_assert_eq!(ast.filters.len(), 1);
            let expected_cmp = match op.as_str() {
                ">" => SizeCmp::Gt,
                ">=" | "" => SizeCmp::Ge,
                "<" => SizeCmp::Lt,
                "<=" => SizeCmp::Le,
                "=" => SizeCmp::Eq,
                _ => unreachable!(),
            };
            let expected_bytes = parse_bytes(&format!("{n}{unit}")).unwrap();
            prop_assert_eq!(
                &ast.filters[0],
                &FilterTerm::Size {
                    value: SizeFilter {
                        cmp: expected_cmp,
                        bytes: expected_bytes,
                    },
                    negated,
                }
            );
        }
    }
}
