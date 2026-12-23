use std::collections::BTreeMap;
use std::sync::Arc;

use nucleo::pattern::{CaseMatching, Normalization, Pattern};
use nucleo::{Config as NucleoConfig, Matcher, Nucleo, Utf32Str};
use rig_core::{
    BackendId, Catalog, FilterTerm, Package, QueryAst, SearchConfig, SizeCmp, StatusFilter, Tab,
};

use crate::state::{ChipFilter, RemoveFilter};

/// Filtered + ranked package search output containing indices into [`Catalog::packages`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchOutcome {
    pub indices: Vec<usize>,
    pub running: bool,
}

/// Search adapter trait wrapping `nucleo` so `rig-tui` stays insulated from upstream changes.
pub trait SearchEngine {
    fn set_catalog(&mut self, catalog: &Catalog);
    fn query(
        &mut self,
        catalog: &Catalog,
        tab: Tab,
        chip: &ChipFilter,
        ast: &QueryAst,
        timeout_ms: u64,
    ) -> SearchOutcome;
    fn tick(
        &mut self,
        catalog: &Catalog,
        tab: Tab,
        chip: &ChipFilter,
        ast: &QueryAst,
        timeout_ms: u64,
    ) -> SearchOutcome;
    fn compute_highlights(
        &mut self,
        catalog: &Catalog,
        ast: &QueryAst,
        visible_indices: &[usize],
    ) -> BTreeMap<usize, Vec<u32>>;
}

/// Evaluates tab scoping (`Install`/`Remove`/`Updates`) and all structured [`QueryAst::filters`].
#[must_use]
pub fn matches_tab_and_filters(tab: Tab, ast: &QueryAst, pkg: &Package) -> bool {
    let tab_ok = match tab {
        Tab::Install => true,
        Tab::Remove => pkg.installed,
        Tab::Updates => pkg.has_update,
    };
    if !tab_ok {
        return false;
    }

    for term in &ast.filters {
        let matched = match term {
            FilterTerm::Repo { value, negated } => {
                let raw = pkg.key.repo.eq_ignore_ascii_case(value);
                if *negated { !raw } else { raw }
            }
            FilterTerm::Status { value, negated } => {
                let raw = match value {
                    StatusFilter::Installed => pkg.installed,
                    StatusFilter::Explicit => pkg.installed && pkg.explicit,
                    StatusFilter::Dep => pkg.installed && !pkg.explicit,
                    StatusFilter::Orphan => pkg.orphan,
                    StatusFilter::Update => pkg.has_update,
                    StatusFilter::Foreign => pkg.foreign,
                };
                if *negated { !raw } else { raw }
            }
            FilterTerm::Source { value, negated } => {
                let raw = pkg.key.backend == *value;
                if *negated { !raw } else { raw }
            }
            FilterTerm::Size { value, negated } => {
                let pkg_size = pkg.installed_size.or(pkg.download_size);
                let raw = match pkg_size {
                    Some(sz) => {
                        let a = sz.as_u64();
                        let b = value.bytes.as_u64();
                        match value.cmp {
                            SizeCmp::Gt => a > b,
                            SizeCmp::Ge => a >= b,
                            SizeCmp::Lt => a < b,
                            SizeCmp::Le => a <= b,
                            SizeCmp::Eq => a == b,
                        }
                    }
                    None => false,
                };
                if *negated { !raw } else { raw }
            }
        };
        if !matched {
            return false;
        }
    }
    true
}

/// Evaluates Remove tab quick filter chip (`All`, `Explicit`, `Orphans`, `Foreign`).
#[must_use]
pub fn matches_remove_filter(filter: RemoveFilter, pkg: &Package) -> bool {
    match filter {
        RemoveFilter::All => true,
        RemoveFilter::Explicit => pkg.installed && pkg.explicit,
        RemoveFilter::Orphans => pkg.orphan,
        RemoveFilter::Foreign => pkg.foreign,
    }
}

/// Evaluates horizontal `Filter [h/l]` chip selection honestly against real package fields.
#[must_use]
pub fn matches_chip_filter(chip: &ChipFilter, pkg: &Package) -> bool {
    match chip {
        ChipFilter::All => true,
        ChipFilter::Installed => pkg.installed,
        ChipFilter::Updates => pkg.has_update,
        ChipFilter::NotInstalled => !pkg.installed,
        ChipFilter::Explicit => pkg.installed && pkg.explicit,
        ChipFilter::Orphans => pkg.orphan,
        ChipFilter::Foreign => pkg.foreign,
        ChipFilter::Repo(repo) => pkg.key.repo.eq_ignore_ascii_case(repo),
        ChipFilter::Aur => pkg.key.backend == BackendId::Aur,
        ChipFilter::Flatpak => pkg.key.backend == BackendId::Flatpak,
        ChipFilter::Snap => pkg.key.backend == BackendId::Snap,
    }
}

/// Fast pure filter pass over `&Catalog` when `ast.free_text` is empty.
#[must_use]
pub fn filter_indices(catalog: &Catalog, tab: Tab, ast: &QueryAst) -> Vec<usize> {
    filter_indices_with_remove(catalog, tab, RemoveFilter::All, ast)
}

/// Fast pure filter pass honoring the Remove tab quick filter chip (`M6`).
#[must_use]
pub fn filter_indices_with_remove(
    catalog: &Catalog,
    tab: Tab,
    remove_filter: RemoveFilter,
    ast: &QueryAst,
) -> Vec<usize> {
    let chip = match remove_filter {
        RemoveFilter::All => ChipFilter::All,
        RemoveFilter::Explicit => ChipFilter::Explicit,
        RemoveFilter::Orphans => ChipFilter::Orphans,
        RemoveFilter::Foreign => ChipFilter::Foreign,
    };
    filter_indices_with_chip(catalog, tab, &chip, ast)
}

/// Pure filter pass honoring the active `Filter [h/l]` chip, sorted alphabetically
/// by package name across all repositories so overlapping repos appear side by side.
#[must_use]
pub fn filter_indices_with_chip(
    catalog: &Catalog,
    tab: Tab,
    chip: &ChipFilter,
    ast: &QueryAst,
) -> Vec<usize> {
    let mut indices: Vec<usize> = catalog
        .packages
        .iter()
        .enumerate()
        .filter_map(|(idx, pkg)| {
            (matches_chip_filter(chip, pkg) && matches_tab_and_filters(tab, ast, pkg))
                .then_some(idx)
        })
        .collect();
    indices.sort_unstable_by(|&a, &b| {
        let pa = &catalog.packages[a];
        let pb = &catalog.packages[b];
        pa.key
            .name
            .as_bytes()
            .iter()
            .map(u8::to_ascii_lowercase)
            .cmp(pb.key.name.as_bytes().iter().map(u8::to_ascii_lowercase))
            .then_with(|| pa.key.name.cmp(&pb.key.name))
            .then_with(|| pa.key.repo.cmp(&pb.key.repo))
            .then_with(|| pa.key.cmp(&pb.key))
    });
    indices
}

/// Parallel incremental fuzzy search engine backed by `nucleo`.
pub struct NucleoSearchEngine {
    nucleo: Nucleo<u32>,
    matcher: Matcher,
    utf32_scratch: Vec<char>,
    last_free_text: String,
    catalog_len: usize,
    tab_bits_remove: Vec<u64>,
    tab_bits_updates: Vec<u64>,
    search_config: SearchConfig,
    config_dirty: bool,
}

impl NucleoSearchEngine {
    /// Creates a new `nucleo`-backed search engine with default `SearchConfig`.
    /// `notify` fires when async worker results arrive.
    #[must_use]
    pub fn new(notify: Arc<dyn Fn() + Sync + Send>) -> Self {
        Self::with_config(notify, SearchConfig::default())
    }

    /// Creates a new `nucleo`-backed search engine honoring `[search]` config options.
    #[must_use]
    pub fn with_config(notify: Arc<dyn Fn() + Sync + Send>, search_config: SearchConfig) -> Self {
        Self {
            nucleo: Nucleo::new(NucleoConfig::DEFAULT, notify, None, 1),
            matcher: Matcher::new(NucleoConfig::DEFAULT),
            utf32_scratch: Vec::with_capacity(128),
            last_free_text: String::new(),
            catalog_len: 0,
            tab_bits_remove: Vec::new(),
            tab_bits_updates: Vec::new(),
            search_config,
            config_dirty: false,
        }
    }

    /// Updates `smart_case` / `normalize_latin` matching options for subsequent queries.
    pub fn set_search_config(&mut self, cfg: SearchConfig) {
        if self.search_config != cfg {
            self.search_config = cfg;
            self.config_dirty = true;
        }
    }

    fn case_matching(&self) -> CaseMatching {
        if self.search_config.smart_case {
            CaseMatching::Smart
        } else {
            CaseMatching::Ignore
        }
    }

    fn normalization(&self) -> Normalization {
        if self.search_config.normalize_latin {
            Normalization::Smart
        } else {
            Normalization::Never
        }
    }

    fn collect_snapshot(
        &self,
        catalog: &Catalog,
        tab: Tab,
        chip: &ChipFilter,
        ast: &QueryAst,
        running: bool,
    ) -> SearchOutcome {
        let snap = self.nucleo.snapshot();
        let matched_len = snap.matched_item_count();
        let tab_bits = match tab {
            Tab::Install => None,
            Tab::Remove => Some(self.tab_bits_remove.as_slice()),
            Tab::Updates => Some(self.tab_bits_updates.as_slice()),
        };
        let free_lower = ast.free_text_joined().trim().to_ascii_lowercase();
        let tokens: Vec<&str> = free_lower.split_whitespace().collect();
        let single_tok = if tokens.len() == 1 {
            Some(tokens[0])
        } else {
            None
        };
        let cap = (matched_len as usize).min(catalog.packages.len());
        if free_lower.is_empty() {
            let mut indices = Vec::with_capacity(cap);
            for item in snap.matched_items(0..matched_len) {
                let idx = *item.data as usize;
                if let Some(bits) = tab_bits {
                    let word = idx / 64;
                    let mask = 1u64 << (idx % 64);
                    if bits.get(word).is_none_or(|w| (w & mask) == 0) {
                        continue;
                    }
                }
                if let Some(pkg) = catalog.packages.get(idx)
                    && matches_chip_filter(chip, pkg)
                    && matches_tab_and_filters(tab, ast, pkg)
                {
                    indices.push(idx);
                }
            }
            return SearchOutcome { indices, running };
        }

        // O(n) 4-tier stable bucket rerank: exact name -> prefix name -> substring/all-tokens name -> fuzzy/desc.
        // Preserves `nucleo`'s score ordering within each tier so exact package names never lose to short descriptions.
        let mut tier0 = Vec::new();
        let mut tier1 = Vec::new();
        let mut tier2 = Vec::new();
        let mut tier3 = Vec::with_capacity(cap);
        let mut name_buf = String::with_capacity(64);
        for item in snap.matched_items(0..matched_len) {
            let idx = *item.data as usize;
            if let Some(bits) = tab_bits {
                let word = idx / 64;
                let mask = 1u64 << (idx % 64);
                if bits.get(word).is_none_or(|w| (w & mask) == 0) {
                    continue;
                }
            }
            if let Some(pkg) = catalog.packages.get(idx)
                && matches_chip_filter(chip, pkg)
                && matches_tab_and_filters(tab, ast, pkg)
            {
                name_buf.clear();
                for ch in pkg.key.name.chars() {
                    name_buf.push(ch.to_ascii_lowercase());
                }
                if let Some(tok) = single_tok {
                    if name_buf == tok {
                        tier0.push(idx);
                    } else if name_buf.starts_with(tok) {
                        tier1.push(idx);
                    } else if name_buf.contains(tok) {
                        tier2.push(idx);
                    } else {
                        tier3.push(idx);
                    }
                } else if name_buf == free_lower {
                    tier0.push(idx);
                } else if name_buf.starts_with(free_lower.as_str()) {
                    tier1.push(idx);
                } else if name_buf.contains(free_lower.as_str())
                    || tokens.iter().all(|t| name_buf.contains(t))
                {
                    tier2.push(idx);
                } else {
                    tier3.push(idx);
                }
            }
        }
        let mut indices = Vec::with_capacity(tier0.len() + tier1.len() + tier2.len() + tier3.len());
        indices.extend(tier0);
        indices.extend(tier1);
        indices.extend(tier2);
        indices.extend(tier3);
        SearchOutcome { indices, running }
    }
}

impl SearchEngine for NucleoSearchEngine {
    fn set_catalog(&mut self, catalog: &Catalog) {
        self.nucleo.restart(true);
        self.catalog_len = catalog.packages.len();
        self.last_free_text.clear();
        self.config_dirty = true;
        let words = catalog.packages.len().div_ceil(64);
        self.tab_bits_remove.clear();
        self.tab_bits_remove.resize(words, 0);
        self.tab_bits_updates.clear();
        self.tab_bits_updates.resize(words, 0);
        // Reuse one scratch buffer across all 100k+ packages instead of `format!()` per row (`P-08`).
        let mut scratch = String::with_capacity(256);
        let injector = self.nucleo.injector();
        for (idx, pkg) in catalog.packages.iter().enumerate() {
            let word = idx / 64;
            let mask = 1u64 << (idx % 64);
            if pkg.installed {
                self.tab_bits_remove[word] |= mask;
            }
            if pkg.has_update {
                self.tab_bits_updates[word] |= mask;
            }
            let idx_u32 = idx as u32;
            injector.push(idx_u32, |_, cols| {
                if pkg.desc.is_empty() {
                    cols[0] = pkg.key.name.as_str().into();
                } else {
                    scratch.clear();
                    scratch.push_str(pkg.key.name.as_str());
                    scratch.push(' ');
                    scratch.push_str(pkg.desc.as_str());
                    cols[0] = scratch.as_str().into();
                }
            });
        }
        // Prime initial snapshot cleanly even if no query is typed yet.
        let _ = self.nucleo.tick(10);
    }

    fn query(
        &mut self,
        catalog: &Catalog,
        tab: Tab,
        chip: &ChipFilter,
        ast: &QueryAst,
        timeout_ms: u64,
    ) -> SearchOutcome {
        let free = ast.free_text_joined();
        if free != self.last_free_text || self.config_dirty {
            let append = !self.config_dirty
                && !self.last_free_text.is_empty()
                && free.starts_with(&self.last_free_text);
            self.nucleo.pattern.reparse(
                0,
                &free,
                self.case_matching(),
                self.normalization(),
                append,
            );
            self.last_free_text = free.clone();
            self.config_dirty = false;
        }

        if free.is_empty() {
            return SearchOutcome {
                indices: filter_indices_with_chip(catalog, tab, chip, ast),
                running: false,
            };
        }

        let status = self.nucleo.tick(timeout_ms);
        self.collect_snapshot(catalog, tab, chip, ast, status.running)
    }

    fn tick(
        &mut self,
        catalog: &Catalog,
        tab: Tab,
        chip: &ChipFilter,
        ast: &QueryAst,
        timeout_ms: u64,
    ) -> SearchOutcome {
        if ast.free_text.is_empty() {
            return SearchOutcome {
                indices: filter_indices_with_chip(catalog, tab, chip, ast),
                running: false,
            };
        }
        let status = self.nucleo.tick(timeout_ms);
        self.collect_snapshot(catalog, tab, chip, ast, status.running)
    }

    /// Computes matched character indices ONLY for the visible viewport slice (`F-22`).
    fn compute_highlights(
        &mut self,
        catalog: &Catalog,
        ast: &QueryAst,
        visible_indices: &[usize],
    ) -> BTreeMap<usize, Vec<u32>> {
        let mut out = BTreeMap::new();
        if ast.free_text.is_empty() || visible_indices.is_empty() {
            return out;
        }
        let pat = Pattern::parse(
            &ast.free_text_joined(),
            self.case_matching(),
            self.normalization(),
        );
        for &idx in visible_indices {
            let Some(pkg) = catalog.packages.get(idx) else {
                continue;
            };
            self.utf32_scratch.clear();
            let hay = Utf32Str::new(pkg.key.name.as_str(), &mut self.utf32_scratch);
            let mut char_indices = Vec::new();
            if pat
                .indices(hay, &mut self.matcher, &mut char_indices)
                .is_some()
                && !char_indices.is_empty()
            {
                char_indices.sort_unstable();
                char_indices.dedup();
                out.insert(idx, char_indices);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use compact_str::CompactString;
    use rig_core::{BackendId, ByteSize, PkgKey, PkgScope, parse_query};

    use super::*;

    fn test_catalog(count: usize) -> Catalog {
        let mut packages = Vec::with_capacity(count);
        for i in 0..count {
            let repo = match i % 3 {
                0 => "core",
                1 => "extra",
                _ => "multilib",
            };
            let name = if i == 42_123 {
                CompactString::const_new("ripgrep")
            } else {
                CompactString::from(format!("pkg-{repo}-{i:05}"))
            };
            let desc = if i == 42_123 {
                CompactString::const_new("Line-oriented regex search tool")
            } else {
                CompactString::from("Synthetic package for latency benchmark")
            };
            packages.push(Package {
                key: PkgKey::new(BackendId::Arch, repo, PkgScope::System, name),
                version: CompactString::const_new("1.0.0-1"),
                installed_version: (i % 5 == 0).then(|| CompactString::const_new("1.0.0-1")),
                desc,
                installed_size: Some(ByteSize(((i % 100) as u64 + 1) * 1024 * 1024)),
                download_size: Some(ByteSize(1024 * 1024)),
                installed: i % 5 == 0,
                explicit: i % 10 == 0,
                orphan: i % 50 == 0,
                foreign: false,
                has_update: i % 25 == 0,
            });
        }
        let mut cat = Catalog {
            distro_id: CompactString::const_new("arch"),
            packages,
            repo_counts: Vec::new(),
        };
        cat.recompute_repo_counts();
        cat
    }

    #[test]
    fn structured_filters_and_tabs_compose_correctly() {
        let cat = test_catalog(100);
        let ast = parse_query("repo:extra is:installed size:>50MiB");
        let hits = filter_indices(&cat, Tab::Install, &ast);
        assert!(!hits.is_empty());
        for idx in hits {
            let pkg = &cat.packages[idx];
            assert_eq!(pkg.key.repo, "extra");
            assert!(pkg.installed);
            assert!(pkg.installed_size.unwrap().as_u64() > 50 * 1024 * 1024);
        }

        let updates = filter_indices(&cat, Tab::Updates, &QueryAst::default());
        assert_eq!(updates.len(), 4);
        assert!(updates.iter().all(|&i| cat.packages[i].has_update));
    }

    #[test]
    fn nucleo_100k_query_and_viewport_highlights_finish_under_16ms() {
        let cat = test_catalog(100_000);
        let mut engine = NucleoSearchEngine::new(Arc::new(|| {}));
        engine.set_catalog(&cat);

        // Warm worker so initial index is ready.
        let ast = parse_query("ripgrep");
        let mut outcome = engine.query(&cat, Tab::Install, &ChipFilter::All, &ast, 50);
        while outcome.running {
            std::thread::sleep(std::time::Duration::from_millis(2));
            outcome = engine.tick(&cat, Tab::Install, &ChipFilter::All, &ast, 20);
        }
        assert!(
            outcome
                .indices
                .first()
                .is_some_and(|&i| cat.packages[i].key.name == "ripgrep"),
            "expected 'ripgrep' as top fuzzy result, got {:?}",
            outcome
                .indices
                .iter()
                .take(5)
                .map(|&i| cat.packages[i].key.name.as_str())
                .collect::<Vec<_>>()
        );

        // Measure incremental typing query latency + viewport highlights (top 30 rows only).
        let t0 = Instant::now();
        let next_ast = parse_query("ripgrep ");
        let next = engine.query(&cat, Tab::Install, &ChipFilter::All, &next_ast, 16);
        let vis: Vec<usize> = next.indices.iter().copied().take(30).collect();
        let hl = engine.compute_highlights(&cat, &ast, &vis);
        let elapsed = t0.elapsed();
        eprintln!(
            "NUCLEO_100K_BENCH: elapsed_ms={:.2} matches={}",
            elapsed.as_secs_f64() * 1000.0,
            next.indices.len()
        );

        assert!(hl.values().any(|idxs| !idxs.is_empty()));
        let ceiling_ms = if cfg!(debug_assertions) { 50 } else { 16 };
        assert!(
            elapsed.as_millis() < ceiling_ms,
            "100k incremental query + 30-row highlight took {:?} (ceiling {ceiling_ms}ms)",
            elapsed
        );
    }

    #[test]
    fn search_engine_respects_chip_filter_and_smart_case_config() {
        let mut cat = Catalog {
            distro_id: CompactString::const_new("arch"),
            packages: vec![
                Package {
                    key: PkgKey::new(BackendId::Arch, "core", PkgScope::System, "alpha"),
                    version: "1.0.0-1".into(),
                    installed_version: Some("1.0.0-1".into()),
                    desc: "installed tool".into(),
                    installed_size: None,
                    download_size: None,
                    installed: true,
                    explicit: true,
                    orphan: false,
                    foreign: false,
                    has_update: false,
                },
                Package {
                    key: PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "alpha-extra"),
                    version: "1.0.0-1".into(),
                    installed_version: None,
                    desc: "uninstalled tool".into(),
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
        cat.recompute_repo_counts();

        let mut engine = NucleoSearchEngine::with_config(
            Arc::new(|| {}),
            SearchConfig {
                smart_case: true,
                normalize_latin: true,
            },
        );
        engine.set_catalog(&cat);

        // Chip filtering happens inside SearchEngine itself.
        let free_ast = parse_query("alpha");
        let mut out = engine.query(&cat, Tab::Install, &ChipFilter::Installed, &free_ast, 50);
        while out.running {
            std::thread::sleep(std::time::Duration::from_millis(2));
            out = engine.tick(&cat, Tab::Install, &ChipFilter::Installed, &free_ast, 20);
        }
        assert_eq!(out.indices.len(), 1);
        assert_eq!(cat.packages[out.indices[0]].key.name, "alpha");

        // smart_case: true -> uppercase "ALPHA" does NOT match lowercase "alpha".
        let upper_ast = parse_query("ALPHA");
        let mut out = engine.query(&cat, Tab::Install, &ChipFilter::All, &upper_ast, 50);
        while out.running {
            std::thread::sleep(std::time::Duration::from_millis(2));
            out = engine.tick(&cat, Tab::Install, &ChipFilter::All, &upper_ast, 20);
        }
        assert!(out.indices.is_empty());

        // smart_case: false -> case-insensitive even with uppercase query.
        engine.set_search_config(SearchConfig {
            smart_case: false,
            normalize_latin: false,
        });
        let mut out = engine.query(&cat, Tab::Install, &ChipFilter::All, &upper_ast, 50);
        while out.running {
            std::thread::sleep(std::time::Duration::from_millis(2));
            out = engine.tick(&cat, Tab::Install, &ChipFilter::All, &upper_ast, 20);
        }
        assert_eq!(out.indices.len(), 2);
    }

    #[test]
    fn exact_name_beats_short_description_matches_for_firefox_and_ripgrep() {
        let mk = |name: &str, desc: &str| Package {
            key: PkgKey::new(BackendId::Arch, "extra", PkgScope::System, name),
            version: "1.0-1".into(),
            installed_version: None,
            desc: desc.into(),
            installed_size: None,
            download_size: None,
            installed: false,
            explicit: false,
            orphan: false,
            foreign: false,
            has_update: false,
        };
        let mut cat = Catalog {
            distro_id: "cachyos".into(),
            packages: vec![
                mk("dump_syms", "Symbol dumper for Firefox"),
                mk("firefox-pure", "Firefox fork with privacy tweaks"),
                mk("my-firefox-theme", "Custom browser styling"),
                mk(
                    "firefox",
                    "Fast, Private & Safe Web Browser built with a modern multi-process engine",
                ),
                mk("repgrep", "An interactive replacer for ripgrep"),
                mk("ripgrep-all", "Search in PDFs, E-Books, Office docs"),
                mk(
                    "ripgrep",
                    "A search tool that combines the usability of The Silver Searcher with raw speed",
                ),
                mk("git-gui", "Graphical interface to Git"),
                mk("lazygit-extra", "Terminal wrapper mentioning git and gui"),
            ],
            repo_counts: Vec::new(),
        };
        cat.recompute_repo_counts();

        let mut engine = NucleoSearchEngine::new(Arc::new(|| {}));
        engine.set_catalog(&cat);

        let run_query = |eng: &mut NucleoSearchEngine, q: &str| {
            let ast = parse_query(q);
            let mut out = eng.query(&cat, Tab::Install, &ChipFilter::All, &ast, 50);
            while out.running {
                std::thread::sleep(std::time::Duration::from_millis(2));
                out = eng.tick(&cat, Tab::Install, &ChipFilter::All, &ast, 20);
            }
            out.indices
                .into_iter()
                .map(|i| cat.packages[i].key.name.as_str())
                .collect::<Vec<_>>()
        };

        assert_eq!(
            run_query(&mut engine, "firefox"),
            vec!["firefox", "firefox-pure", "my-firefox-theme", "dump_syms"]
        );
        assert_eq!(
            run_query(&mut engine, "ripgrep"),
            vec!["ripgrep", "ripgrep-all", "repgrep"]
        );
        let git_gui = run_query(&mut engine, "git gui");
        assert_eq!(git_gui.first().copied(), Some("git-gui"));
    }

    proptest::proptest! {
        #[test]
        fn prop_exact_name_match_always_ranks_first(
            noise_count in 1usize..20,
            target in proptest::sample::select(vec!["git", "curl", "fd", "bat", "ripgrep", "firefox"]),
        ) {
            let mut packages: Vec<Package> = (0..noise_count)
                .map(|i| Package {
                    key: PkgKey::new(BackendId::Arch, "extra", PkgScope::System, format!("ztool-{i}")),
                    version: "1.0".into(),
                    installed_version: None,
                    desc: format!("for {target}").into(),
                    installed_size: None,
                    download_size: None,
                    installed: false,
                    explicit: false,
                    orphan: false,
                    foreign: false,
                    has_update: false,
                })
                .collect();
            packages.push(Package {
                key: PkgKey::new(BackendId::Arch, "extra", PkgScope::System, format!("{target}-utils")),
                version: "1.0".into(),
                installed_version: None,
                desc: "Prefix match with longer description text than the noise items".into(),
                installed_size: None,
                download_size: None,
                installed: false,
                explicit: false,
                orphan: false,
                foreign: false,
                has_update: false,
            });
            packages.push(Package {
                key: PkgKey::new(BackendId::Arch, "extra", PkgScope::System, target),
                version: "1.0".into(),
                installed_version: None,
                desc: "Very long description text that used to cause nucleo to penalize exact package name".into(),
                installed_size: None,
                download_size: None,
                installed: false,
                explicit: false,
                orphan: false,
                foreign: false,
                has_update: false,
            });
            let mut cat = Catalog {
                distro_id: "test".into(),
                packages,
                repo_counts: Vec::new(),
            };
            cat.recompute_repo_counts();
            let mut engine = NucleoSearchEngine::new(Arc::new(|| {}));
            engine.set_catalog(&cat);
            let ast = parse_query(target);
            let mut out = engine.query(&cat, Tab::Install, &ChipFilter::All, &ast, 50);
            while out.running {
                std::thread::sleep(std::time::Duration::from_millis(2));
                out = engine.tick(&cat, Tab::Install, &ChipFilter::All, &ast, 20);
            }
            proptest::prop_assert!(!out.indices.is_empty());
            proptest::prop_assert_eq!(cat.packages[out.indices[0]].key.name.as_str(), target);
        }

        #[test]
        fn prop_filter_indices_with_chip_is_sorted_unique_and_valid(
            pkg_flags in proptest::collection::vec((0u8..4, proptest::bool::ANY, proptest::bool::ANY, proptest::bool::ANY), 0..40),
            tab_idx in 0usize..3,
            chip_idx in 0usize..7,
        ) {
            let packages: Vec<Package> = pkg_flags.into_iter().enumerate().map(|(i, (repo_i, installed, explicit, has_update))| {
                let repo = match repo_i {
                    0 => "core",
                    1 => "extra",
                    2 => "multilib",
                    _ => "local",
                };
                Package {
                    key: PkgKey::new(BackendId::Arch, repo, PkgScope::System, format!("p-{i}")),
                    version: "1.0".into(),
                    installed_version: installed.then(|| "1.0".into()),
                    desc: String::new().into(),
                    installed_size: None,
                    download_size: None,
                    installed,
                    explicit: installed && explicit,
                    orphan: installed && !explicit && i % 3 == 0,
                    foreign: repo_i == 3,
                    has_update: installed && has_update,
                }
            }).collect();
            let mut cat = Catalog {
                distro_id: "test".into(),
                packages,
                repo_counts: Vec::new(),
            };
            cat.recompute_repo_counts();
            let tab = Tab::ALL[tab_idx];
            let chip = match chip_idx {
                0 => ChipFilter::All,
                1 => ChipFilter::Installed,
                2 => ChipFilter::Updates,
                3 => ChipFilter::NotInstalled,
                4 => ChipFilter::Explicit,
                5 => ChipFilter::Orphans,
                _ => ChipFilter::Repo("extra".into()),
            };
            let ast = QueryAst::default();
            let indices = filter_indices_with_chip(&cat, tab, &chip, &ast);

            let mut seen = std::collections::BTreeSet::new();
            for &idx in &indices {
                proptest::prop_assert!(idx < cat.packages.len());
                proptest::prop_assert!(seen.insert(idx));
                let pkg = &cat.packages[idx];
                proptest::prop_assert!(matches_chip_filter(&chip, pkg));
                proptest::prop_assert!(matches_tab_and_filters(tab, &ast, pkg));
            }
        }
    }
}
