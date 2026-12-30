use super::*;

struct ExtraBackends {
    aur: Option<Arc<AurBackend>>,
    flatpak: Option<Arc<rig_backends::FlatpakBackend>>,
    snap: Option<Arc<rig_backends::SnapBackend>>,
}

impl ExtraBackends {
    fn any(&self) -> bool {
        self.aur.is_some() || self.flatpak.is_some() || self.snap.is_some()
    }
}

fn select_extra_backends(services: &LoopServices, primary_id: BackendId) -> ExtraBackends {
    let include_extras = matches!(
        services.tui_mode,
        TuiSourceMode::Default | TuiSourceMode::All
    );
    ExtraBackends {
        aur: include_extras
            .then(|| services.backends.aur.clone())
            .flatten(),
        flatpak: (include_extras && primary_id != BackendId::Flatpak)
            .then(|| services.backends.flatpak.clone())
            .flatten(),
        snap: (include_extras && primary_id != BackendId::Snap)
            .then(|| services.backends.snap.clone())
            .flatten(),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn sync_and_merge_extras_with<FF, FS, FA>(
    base: &Catalog,
    fp_fut: Option<FF>,
    snap_fut: Option<FS>,
    aur_fut: Option<FA>,
    cache_file: Option<&std::path::Path>,
    cancel: &CancellationToken,
    latest_sync_gen: &AtomicU64,
    sync_gen: u64,
) -> Option<Catalog>
where
    FF: std::future::Future<Output = Result<Vec<Package>, rig_backends::BackendError>>,
    FS: std::future::Future<Output = Result<Vec<Package>, rig_backends::BackendError>>,
    FA: std::future::Future<Output = Result<Vec<Package>, rig_backends::BackendError>>,
{
    let has_fp = fp_fut.is_some();
    let has_snap = snap_fut.is_some();
    if !has_fp && !has_snap && aur_fut.is_none() {
        return None;
    }

    let mut merged = base.clone();
    let mut seen: std::collections::BTreeSet<PkgKey> =
        merged.packages.iter().map(|p| p.key.clone()).collect();
    let mut extras = Vec::new();
    let mut fp_ok = !has_fp;
    let mut snap_ok = !has_snap;

    if let Some(fut) = fp_fut {
        match fut.await {
            Ok(pkgs) => {
                fp_ok = true;
                for pkg in pkgs {
                    if pkg.installed {
                        extras.push(pkg.clone());
                    }
                    if seen.insert(pkg.key.clone()) {
                        merged.packages.push(pkg);
                    }
                }
            }
            Err(rig_backends::BackendError::Cancelled) => return None,
            Err(err) => {
                tracing::warn!(error = %err, "Flatpak snapshot sync failed; preserving cached extras");
            }
        }
    }

    if let Some(fut) = snap_fut {
        match fut.await {
            Ok(pkgs) => {
                snap_ok = true;
                for pkg in pkgs {
                    if pkg.installed {
                        extras.push(pkg.clone());
                    }
                    if seen.insert(pkg.key.clone()) {
                        merged.packages.push(pkg);
                    }
                }
            }
            Err(rig_backends::BackendError::Cancelled) => return None,
            Err(err) => {
                tracing::warn!(error = %err, "Snap snapshot sync failed; preserving cached extras");
            }
        }
    }

    if cancel.is_cancelled() || latest_sync_gen.load(Ordering::Acquire) != sync_gen {
        return None;
    }

    if has_fp || has_snap {
        let all_extras_ok = fp_ok && snap_ok;
        let extras_exists = cache_file.and_then(|p| p.parent()).is_some_and(|d| {
            d.join(crate::catalog_service::INSTALLED_EXTRAS_CACHE_FILE)
                .is_file()
        });
        // Never wipe a valid cached installed-extras.rkyv on a transient single-backend failure.
        if all_extras_ok || (!extras_exists && (fp_ok || snap_ok) && !extras.is_empty()) {
            write_installed_extras_cache(cache_file, extras);
        }
    }

    if let Some(fut) = aur_fut {
        match fut.await {
            Ok(pkgs) => {
                merged = merge_installed_aur_replacing_local(&merged, &pkgs);
            }
            Err(rig_backends::BackendError::Cancelled) => return None,
            Err(err) => {
                tracing::warn!(error = %err, "AUR installed snapshot sync failed");
            }
        }
    }

    if cancel.is_cancelled() || latest_sync_gen.load(Ordering::Acquire) != sync_gen {
        return None;
    }

    merged.recompute_repo_counts();
    Some(merged)
}

async fn sync_extra_backends(
    base: &Catalog,
    extras: &ExtraBackends,
    cache_file: Option<&std::path::Path>,
    cancel: &CancellationToken,
    latest_sync_gen: &AtomicU64,
    sync_gen: u64,
) -> Option<Catalog> {
    let fp_fut = extras.flatpak.as_ref().map(|f| async move {
        let ctx = QueryContext::new();
        f.sync_snapshot(&ctx, cancel).await.map(|s| s.packages)
    });
    let snap_fut = extras.snap.as_ref().map(|s| async move {
        let ctx = QueryContext::new();
        s.sync_snapshot(&ctx, cancel).await.map(|s| s.packages)
    });
    let aur_fut = extras.aur.as_ref().map(|a| async move {
        let ctx = QueryContext::new();
        a.sync_snapshot(&ctx, cancel).await.map(|s| s.packages)
    });
    sync_and_merge_extras_with(
        base,
        fp_fut,
        snap_fut,
        aur_fut,
        cache_file,
        cancel,
        latest_sync_gen,
        sync_gen,
    )
    .await
}

pub(super) fn spawn_startup_load(services: &mut LoopServices) {
    if services.tui_mode == TuiSourceMode::Aur {
        let Some(aur) = services.backends.aur.clone() else {
            let _ = services
                .msg_tx
                .try_send(Msg::BackendsUpdated("aur unavailable".to_owned()));
            return;
        };
        let cancel = CancellationToken::new();
        services.sync_cancel = Some(cancel.clone());
        let sync_gen = services
            .latest_sync_gen
            .fetch_add(1, Ordering::AcqRel)
            .saturating_add(1);
        let distro = services.distro_id.clone();
        let tx = services.msg_tx.clone();
        let helper_name = aur.helper_kind().as_str().to_owned();
        tokio::spawn(async move {
            let _ = tx
                .send(Msg::BackendsUpdated(format!(
                    "aur ({helper_name}) — type / to search"
                )))
                .await;
            let _ = tx.send(Msg::SyncStarted(sync_gen)).await;
            match aur.sync_snapshot(&QueryContext::new(), &cancel).await {
                Ok(snap) => {
                    let mut catalog = Catalog {
                        distro_id: CompactString::new(distro),
                        packages: snap.packages,
                        repo_counts: Vec::new(),
                    };
                    catalog.recompute_repo_counts();
                    let _ = tx
                        .send(Msg::CatalogLoadedGen {
                            generation: sync_gen,
                            catalog: Box::new(Arc::new(catalog)),
                        })
                        .await;
                }
                Err(err) => {
                    let _ = tx
                        .send(Msg::StatusNotice(format!("AUR sync failed: {err}")))
                        .await;
                }
            }
        });
        return;
    }

    let Some(primary) = services.primary.clone() else {
        let _ = services
            .msg_tx
            .try_send(Msg::BackendsUpdated("no backend detected".to_owned()));
        return;
    };
    let cancel = CancellationToken::new();
    services.sync_cancel = Some(cancel.clone());
    let sync_gen = services
        .latest_sync_gen
        .fetch_add(1, Ordering::AcqRel)
        .saturating_add(1);
    let latest_sync_gen = Arc::clone(&services.latest_sync_gen);
    let stamps = services.backends.primary_source_stamps();
    let arch = services.backends.arch.clone();
    let extras = select_extra_backends(services, primary.id());
    let aur_label = services
        .backends
        .aur
        .as_ref()
        .map(|a| a.helper_kind().as_str().to_owned());
    let has_flatpak = services.backends.flatpak.is_some();
    let has_snap = services.backends.snap.is_some();
    let cache_file = services.cache_file.clone();
    let distro = services.distro_id.clone();
    let tx = services.msg_tx.clone();

    tokio::spawn(async move {
        let det = primary.detect(&cancel).await;
        if cancel.is_cancelled() || latest_sync_gen.load(Ordering::Acquire) != sync_gen {
            return;
        }
        if det.available {
            let ver = det.version.unwrap_or_else(|| "available".to_owned());
            let name = match primary.id() {
                BackendId::Arch => "pacman",
                BackendId::Apt => "apt",
                BackendId::Dnf => "dnf",
                BackendId::Zypper => "zypper",
                BackendId::Apk => "apk",
                BackendId::Flatpak => "flatpak",
                BackendId::Snap => "snap",
                _ => "backend",
            };
            let mut label = format!("{name} ({ver})");
            if let Some(aur) = aur_label {
                label.push_str(&format!(" · aur ({aur})"));
            }
            if has_flatpak {
                label.push_str(" · flatpak");
            }
            if has_snap {
                label.push_str(" · snap");
            }
            let _ = tx.send(Msg::BackendsUpdated(label)).await;
        } else {
            let _ = tx
                .send(Msg::BackendsUpdated(format!(
                    "{} unavailable",
                    primary.id()
                )))
                .await;
            return;
        }

        let _ = tx.send(Msg::SyncStarted(sync_gen)).await;
        let base = if let Some(warm) = try_load_warm_catalog(&stamps, cache_file.as_deref()) {
            warm
        } else {
            match sync_and_cache_catalog(
                primary.as_ref(),
                stamps,
                cache_file.as_deref(),
                &distro,
                &cancel,
            )
            .await
            {
                Ok(c) => c,
                Err(err) => {
                    if !cancel.is_cancelled() && latest_sync_gen.load(Ordering::Acquire) == sync_gen
                    {
                        let _ = tx
                            .send(Msg::StatusNotice(format!("Backend sync failed: {err}")))
                            .await;
                    }
                    return;
                }
            }
        };

        if cancel.is_cancelled() || latest_sync_gen.load(Ordering::Acquire) != sync_gen {
            return;
        }
        let arc_cat = Arc::new(base);
        let _ = tx
            .send(Msg::CatalogLoadedGen {
                generation: sync_gen,
                catalog: Box::new(Arc::clone(&arc_cat)),
            })
            .await;

        if extras.any()
            && let Some(merged) = sync_extra_backends(
                &arc_cat,
                &extras,
                cache_file.as_deref(),
                &cancel,
                &latest_sync_gen,
                sync_gen,
            )
            .await
        {
            let _ = tx
                .send(Msg::CatalogLoadedGen {
                    generation: sync_gen,
                    catalog: Box::new(Arc::new(merged)),
                })
                .await;
        }

        if let Some(arch) = arch {
            spawn_remote_updates_refresh(arch, arc_cat, tx, cancel, latest_sync_gen, sync_gen);
        }
    });
}

/// Replaces `(Arch, "local", System, name)` foreign duplicates with `(Aur, "aur", System, name)`,
/// carrying over real `installed_size`, `desc`, `orphan`, `explicit`, and `has_update` metadata.
pub(super) fn merge_installed_aur_replacing_local(
    base: &Catalog,
    aur_installed: &[Package],
) -> Catalog {
    let mut aur_by_name: std::collections::HashMap<&str, Package> =
        std::collections::HashMap::with_capacity(aur_installed.len());
    for pkg in aur_installed {
        aur_by_name.insert(pkg.key.name.as_str(), pkg.clone());
    }

    let mut packages = Vec::with_capacity(base.packages.len() + aur_installed.len());
    let mut placed_aur: std::collections::HashSet<CompactString> = std::collections::HashSet::new();
    for pkg in &base.packages {
        if pkg.key.backend == BackendId::Arch
            && pkg.key.repo == "local"
            && pkg.foreign
            && let Some(mut aur_pkg) = aur_by_name.get(pkg.key.name.as_str()).cloned()
        {
            if aur_pkg.installed_size.is_none() {
                aur_pkg.installed_size = pkg.installed_size;
            }
            if aur_pkg.download_size.is_none() {
                aur_pkg.download_size = pkg.download_size;
            }
            if aur_pkg.desc.is_empty() && !pkg.desc.is_empty() {
                aur_pkg.desc = pkg.desc.clone();
            }
            if aur_pkg.installed_version.is_none() {
                aur_pkg.installed_version = pkg.installed_version.clone();
            }
            aur_pkg.explicit |= pkg.explicit;
            aur_pkg.orphan |= pkg.orphan;
            aur_pkg.has_update |= pkg.has_update;
            placed_aur.insert(aur_pkg.key.name.clone());
            packages.push(aur_pkg);
            continue;
        }
        if pkg.key.backend == BackendId::Aur && aur_by_name.contains_key(pkg.key.name.as_str()) {
            continue;
        }
        packages.push(pkg.clone());
    }

    for pkg in aur_installed {
        if !placed_aur.contains(&pkg.key.name) {
            packages.push(pkg.clone());
        }
    }

    let mut catalog = Catalog {
        distro_id: base.distro_id.clone(),
        packages,
        repo_counts: Vec::new(),
    };
    catalog.recompute_repo_counts();
    catalog
}

pub(super) fn merge_aur_catalog(base: &Catalog, aur_packages: &[Package]) -> Catalog {
    let aur_names: std::collections::HashSet<&str> =
        aur_packages.iter().map(|p| p.key.name.as_str()).collect();
    let mut installed_aur: std::collections::HashMap<&str, Package> =
        std::collections::HashMap::new();
    let mut packages = Vec::with_capacity(base.packages.len() + aur_packages.len());
    for pkg in &base.packages {
        if pkg.key.backend == BackendId::Aur {
            installed_aur.insert(pkg.key.name.as_str(), pkg.clone());
        } else if pkg.key.backend == BackendId::Arch
            && pkg.key.repo == "local"
            && pkg.foreign
            && aur_names.contains(pkg.key.name.as_str())
        {
            let entry = installed_aur
                .entry(pkg.key.name.as_str())
                .or_insert_with(|| Package {
                    key: PkgKey::new(
                        BackendId::Aur,
                        "aur",
                        PkgScope::System,
                        pkg.key.name.clone(),
                    ),
                    ..pkg.clone()
                });
            if entry.installed_size.is_none() {
                entry.installed_size = pkg.installed_size;
            }
            if entry.download_size.is_none() {
                entry.download_size = pkg.download_size;
            }
            if entry.desc.is_empty() && !pkg.desc.is_empty() {
                entry.desc = pkg.desc.clone();
            }
            if entry.installed_version.is_none() {
                entry.installed_version = pkg.installed_version.clone();
            }
            entry.explicit |= pkg.explicit;
            entry.orphan |= pkg.orphan;
            entry.has_update |= pkg.has_update;
        } else {
            packages.push(pkg.clone());
        }
    }

    for aur_pkg in aur_packages {
        let name = aur_pkg.key.name.as_str();
        if let Some(mut inst) = installed_aur.remove(name) {
            if inst.desc.is_empty() && !aur_pkg.desc.is_empty() {
                inst.desc = aur_pkg.desc.clone();
            }
            packages.push(inst);
        } else {
            packages.push(aur_pkg.clone());
        }
    }

    // Keep any locally installed foreign package that no longer appears in the AUR metadata dump.
    for (_, inst) in installed_aur {
        packages.push(inst);
    }

    let mut catalog = Catalog {
        distro_id: base.distro_id.clone(),
        packages,
        repo_counts: Vec::new(),
    };
    catalog.recompute_repo_counts();
    catalog
}

pub(super) fn handle_aur_load_event(
    state: &mut AppState,
    ev: AurLoadEvent,
    services: &mut LoopServices,
) {
    let current_gen = services.latest_aur_gen.load(Ordering::Acquire);
    match ev {
        AurLoadEvent::Loaded {
            generation,
            packages,
            from_stale_cache,
            offline_reason,
        } => {
            if generation != current_gen {
                return;
            }
            services.aur_catalog_loading = false;
            services.aur_full_packages = Some(Arc::clone(&packages));
            services.remote_search_debounce = None;
            if let Some(prev) = services.remote_search_cancel.take() {
                prev.cancel();
            }
            services.last_remote_query = None;
            services
                .latest_remote_search_gen
                .fetch_add(1, Ordering::AcqRel);
            let base = services
                .base_catalog
                .as_deref()
                .unwrap_or(state.catalog.as_ref());
            let merged = Arc::new(merge_aur_catalog(base, &packages));
            services.base_catalog = Some(Arc::clone(&merged));
            let count = packages.len();
            process_msg(state, Msg::CatalogLoaded(Box::new(merged)), services);
            services.sync_search_catalog(state.catalog_id, &state.catalog);
            process_msg(
                state,
                Msg::AurCatalogLoaded {
                    count,
                    from_stale_cache,
                    offline_reason,
                },
                services,
            );
        }
        AurLoadEvent::Failed { generation, reason } => {
            if generation != current_gen {
                return;
            }
            services.aur_catalog_loading = false;
            process_msg(state, Msg::AurCatalogFailed { reason }, services);
        }
    }
}

pub(super) fn spawn_aur_catalog_load(services: &mut LoopServices, force_refresh: bool) {
    if !force_refresh && services.aur_catalog_loading {
        return;
    }
    let Some(cache_dir) = services
        .cache_file
        .as_ref()
        .and_then(|p| p.parent())
        .map(PathBuf::from)
    else {
        let _ = services.aur_done_tx.send(AurLoadEvent::Failed {
            generation: services.latest_aur_gen.load(Ordering::Acquire),
            reason: "No cache directory available to store AUR catalog".to_owned(),
        });
        return;
    };
    if let Some(prev) = services.aur_catalog_cancel.take() {
        prev.cancel();
    }
    let cancel = CancellationToken::new();
    services.aur_catalog_cancel = Some(cancel.clone());
    services.aur_catalog_loading = true;
    let gen_id = services
        .latest_aur_gen
        .fetch_add(1, Ordering::AcqRel)
        .saturating_add(1);
    let latest_gen = Arc::clone(&services.latest_aur_gen);
    let msg_tx = services.msg_tx.clone();
    let done_tx = services.aur_done_tx.clone();

    let force_live = force_refresh || services.cfg.general.aur_fetch_policy == FetchPolicy::Live;
    let ttl_secs = i64::from(services.cfg.general.cache_ttl_hours.clamp(1, 720)) * 3_600;
    tokio::spawn(async move {
        let progress_tx = msg_tx.clone();
        let progress_gen = Arc::clone(&latest_gen);
        let res =
            load_aur_catalog_cached_with_ttl(&cache_dir, force_live, ttl_secs, &cancel, move |p| {
                if progress_gen.load(Ordering::Acquire) == gen_id {
                    let _ = progress_tx.try_send(Msg::AurCatalogProgress {
                        phase: p.phase,
                        bytes_done: p.bytes_done,
                        bytes_total: p.bytes_total,
                    });
                }
            })
            .await;
        if cancel.is_cancelled() || latest_gen.load(Ordering::Acquire) != gen_id {
            return;
        }
        match res {
            Ok(loaded) => {
                let _ = done_tx.send(AurLoadEvent::Loaded {
                    generation: gen_id,
                    packages: Arc::new(loaded.packages),
                    from_stale_cache: loaded.from_stale_cache,
                    offline_reason: loaded.offline_reason,
                });
            }
            Err(reason) => {
                let _ = done_tx.send(AurLoadEvent::Failed {
                    generation: gen_id,
                    reason,
                });
            }
        }
    });
}

pub(super) fn merge_flatpak_catalog(base: &Catalog, flatpak_packages: &[Package]) -> Catalog {
    let mut installed_fp: std::collections::HashMap<PkgKey, &Package> =
        std::collections::HashMap::new();
    let mut packages = Vec::with_capacity(base.packages.len() + flatpak_packages.len());
    for pkg in &base.packages {
        if pkg.key.backend == BackendId::Flatpak {
            installed_fp.insert(pkg.key.clone(), pkg);
        } else {
            packages.push(pkg.clone());
        }
    }

    let mut seen_fp: std::collections::HashSet<PkgKey> =
        std::collections::HashSet::with_capacity(flatpak_packages.len());
    for fp_pkg in flatpak_packages {
        seen_fp.insert(fp_pkg.key.clone());
        if let Some(inst) = installed_fp.get(&fp_pkg.key) {
            let mut merged = (*inst).clone();
            if merged.desc.is_empty() && !fp_pkg.desc.is_empty() {
                merged.desc = fp_pkg.desc.clone();
            }
            packages.push(merged);
        } else {
            packages.push(fp_pkg.clone());
        }
    }

    // Preserve any locally installed Flatpak app absent from current remote-ls output.
    for (key, inst) in installed_fp {
        if !seen_fp.contains(&key) {
            packages.push((*inst).clone());
        }
    }

    let mut catalog = Catalog {
        distro_id: base.distro_id.clone(),
        packages,
        repo_counts: Vec::new(),
    };
    catalog.recompute_repo_counts();
    catalog
}

pub(super) fn handle_flatpak_load_event(
    state: &mut AppState,
    ev: FlatpakLoadEvent,
    services: &mut LoopServices,
) {
    let current_gen = services.latest_flatpak_gen.load(Ordering::Acquire);
    match ev {
        FlatpakLoadEvent::Loaded {
            generation,
            packages,
            from_stale_cache,
            offline_reason,
        } => {
            if generation != current_gen {
                return;
            }
            services.flatpak_catalog_loading = false;
            services.flatpak_full_packages = Some(Arc::clone(&packages));
            let base = services
                .base_catalog
                .as_deref()
                .unwrap_or(state.catalog.as_ref());
            let merged = Arc::new(merge_flatpak_catalog(base, &packages));
            services.base_catalog = Some(Arc::clone(&merged));
            let count = packages.len();
            process_msg(state, Msg::CatalogLoaded(Box::new(merged)), services);
            services.sync_search_catalog(state.catalog_id, &state.catalog);
            process_msg(
                state,
                Msg::FlatpakCatalogLoaded {
                    count,
                    from_stale_cache,
                    offline_reason,
                },
                services,
            );
        }
        FlatpakLoadEvent::Failed { generation, reason } => {
            if generation != current_gen {
                return;
            }
            services.flatpak_catalog_loading = false;
            process_msg(state, Msg::FlatpakCatalogFailed { reason }, services);
        }
    }
}

pub(super) fn spawn_flatpak_catalog_load(services: &mut LoopServices, force_refresh: bool) {
    if !force_refresh && services.flatpak_catalog_loading {
        return;
    }
    let Some(flatpak) = services.backends.flatpak.clone() else {
        let _ = services.flatpak_done_tx.send(FlatpakLoadEvent::Failed {
            generation: services.latest_flatpak_gen.load(Ordering::Acquire),
            reason: "Flatpak is not installed on this system".to_owned(),
        });
        return;
    };
    let Some(cache_dir) = services
        .cache_file
        .as_ref()
        .and_then(|p| p.parent())
        .map(PathBuf::from)
    else {
        let _ = services.flatpak_done_tx.send(FlatpakLoadEvent::Failed {
            generation: services.latest_flatpak_gen.load(Ordering::Acquire),
            reason: "No cache directory available to store Flatpak catalog".to_owned(),
        });
        return;
    };
    if let Some(prev) = services.flatpak_catalog_cancel.take() {
        prev.cancel();
    }
    let cancel = CancellationToken::new();
    services.flatpak_catalog_cancel = Some(cancel.clone());
    services.flatpak_catalog_loading = true;
    let gen_id = services
        .latest_flatpak_gen
        .fetch_add(1, Ordering::AcqRel)
        .saturating_add(1);
    let latest_gen = Arc::clone(&services.latest_flatpak_gen);
    let msg_tx = services.msg_tx.clone();
    let done_tx = services.flatpak_done_tx.clone();

    let force_live =
        force_refresh || services.cfg.general.flatpak_fetch_policy == FetchPolicy::Live;
    let ttl_secs = i64::from(services.cfg.general.cache_ttl_hours.clamp(1, 720)) * 3_600;
    tokio::spawn(async move {
        let progress_tx = msg_tx.clone();
        let progress_gen = Arc::clone(&latest_gen);
        let res = load_flatpak_catalog_cached_with_ttl(
            flatpak.binary_path(),
            &cache_dir,
            force_live,
            ttl_secs,
            &cancel,
            move |p| {
                if progress_gen.load(Ordering::Acquire) == gen_id {
                    let _ = progress_tx.try_send(Msg::FlatpakCatalogProgress { phase: p.phase });
                }
            },
        )
        .await;
        if cancel.is_cancelled() || latest_gen.load(Ordering::Acquire) != gen_id {
            return;
        }
        match res {
            Ok(loaded) => {
                let _ = done_tx.send(FlatpakLoadEvent::Loaded {
                    generation: gen_id,
                    packages: Arc::new(loaded.packages),
                    from_stale_cache: loaded.from_stale_cache,
                    offline_reason: loaded.offline_reason,
                });
            }
            Err(reason) => {
                let _ = done_tx.send(FlatpakLoadEvent::Failed {
                    generation: gen_id,
                    reason,
                });
            }
        }
    });
}

pub(super) fn merge_snap_catalog(base: &Catalog, snap_packages: &[Package]) -> Catalog {
    let mut installed_snap: std::collections::HashMap<PkgKey, &Package> =
        std::collections::HashMap::new();
    let mut packages = Vec::with_capacity(base.packages.len() + snap_packages.len());
    for pkg in &base.packages {
        if pkg.key.backend == BackendId::Snap {
            installed_snap.insert(pkg.key.clone(), pkg);
        } else {
            packages.push(pkg.clone());
        }
    }

    let mut seen_snap: std::collections::HashSet<PkgKey> =
        std::collections::HashSet::with_capacity(snap_packages.len());
    for snap_pkg in snap_packages {
        seen_snap.insert(snap_pkg.key.clone());
        if let Some(inst) = installed_snap.get(&snap_pkg.key) {
            let mut merged = (*inst).clone();
            if merged.desc.is_empty() && !snap_pkg.desc.is_empty() {
                merged.desc = snap_pkg.desc.clone();
            }
            packages.push(merged);
        } else {
            packages.push(snap_pkg.clone());
        }
    }

    // Preserve locally installed snaps absent from the featured list.
    for (key, inst) in installed_snap {
        if !seen_snap.contains(&key) {
            packages.push((*inst).clone());
        }
    }

    let mut catalog = Catalog {
        distro_id: base.distro_id.clone(),
        packages,
        repo_counts: Vec::new(),
    };
    catalog.recompute_repo_counts();
    catalog
}

pub(super) fn handle_snap_load_event(
    state: &mut AppState,
    ev: SnapLoadEvent,
    services: &mut LoopServices,
) {
    let current_gen = services.latest_snap_gen.load(Ordering::Acquire);
    match ev {
        SnapLoadEvent::Loaded {
            generation,
            packages,
        } => {
            if generation != current_gen {
                return;
            }
            services.snap_catalog_loading = false;
            services.snap_full_packages = Some(Arc::clone(&packages));
            let base = services
                .base_catalog
                .as_deref()
                .unwrap_or(state.catalog.as_ref());
            let merged = Arc::new(merge_snap_catalog(base, &packages));
            services.base_catalog = Some(Arc::clone(&merged));
            let count = packages.len();
            process_msg(state, Msg::CatalogLoaded(Box::new(merged)), services);
            services.sync_search_catalog(state.catalog_id, &state.catalog);
            process_msg(state, Msg::SnapCatalogLoaded { count }, services);
        }
        SnapLoadEvent::Failed { generation, reason } => {
            if generation != current_gen {
                return;
            }
            services.snap_catalog_loading = false;
            process_msg(state, Msg::SnapCatalogFailed { reason }, services);
        }
    }
}

pub(super) fn spawn_snap_catalog_load(services: &mut LoopServices, force_refresh: bool) {
    let force_live = force_refresh || services.cfg.general.snap_fetch_policy == FetchPolicy::Live;
    if !force_live && services.snap_catalog_loading {
        return;
    }
    if !force_live && let Some(cached) = services.snap_full_packages.clone() {
        let gen_id = services.latest_snap_gen.load(Ordering::Acquire);
        let _ = services.snap_done_tx.send(SnapLoadEvent::Loaded {
            generation: gen_id,
            packages: cached,
        });
        return;
    }
    let Some(snap) = services.backends.snap.clone() else {
        let _ = services.snap_done_tx.send(SnapLoadEvent::Failed {
            generation: services.latest_snap_gen.load(Ordering::Acquire),
            reason: "Snap is not installed on this system".to_owned(),
        });
        return;
    };
    if let Some(prev) = services.snap_catalog_cancel.take() {
        prev.cancel();
    }
    let cancel = CancellationToken::new();
    services.snap_catalog_cancel = Some(cancel.clone());
    services.snap_catalog_loading = true;
    let gen_id = services
        .latest_snap_gen
        .fetch_add(1, Ordering::AcqRel)
        .saturating_add(1);
    let latest_gen = Arc::clone(&services.latest_snap_gen);
    let done_tx = services.snap_done_tx.clone();

    tokio::spawn(async move {
        let res = snap.browse_featured_snaps(&cancel).await;
        if cancel.is_cancelled() || latest_gen.load(Ordering::Acquire) != gen_id {
            return;
        }
        match res {
            Ok(packages) => {
                let _ = done_tx.send(SnapLoadEvent::Loaded {
                    generation: gen_id,
                    packages: Arc::new(packages),
                });
            }
            Err(err) => {
                let _ = done_tx.send(SnapLoadEvent::Failed {
                    generation: gen_id,
                    reason: err.to_string(),
                });
            }
        }
    });
}

pub(super) fn spawn_remote_search(services: &mut LoopServices, query: String) {
    if let Some(prev) = services.remote_search_cancel.take() {
        prev.cancel();
    }
    let trimmed = query.trim().to_owned();
    if trimmed.len() < 2 {
        return;
    }
    let Some(base) = services.base_catalog.clone() else {
        return;
    };
    let aur = services.backends.aur.clone();
    let flatpak = if services.tui_mode == TuiSourceMode::All {
        services.backends.flatpak.clone()
    } else {
        None
    };
    let snap = if services.last_search_chip == ChipFilter::Snap
        || services.tui_mode == TuiSourceMode::All
    {
        services.backends.snap.clone()
    } else {
        None
    };
    if aur.is_none() && flatpak.is_none() && snap.is_none() {
        return;
    }

    let cancel = CancellationToken::new();
    services.remote_search_cancel = Some(cancel.clone());
    services.last_remote_query = Some(trimmed.clone());
    let req_gen = services
        .latest_remote_search_gen
        .fetch_add(1, Ordering::AcqRel)
        .saturating_add(1);
    let latest_gen = Arc::clone(&services.latest_remote_search_gen);
    let tx = services.msg_tx.clone();

    tokio::spawn(async move {
        let aur_fut = async {
            match aur {
                Some(a) => a.search_aur(&trimmed, &cancel).await,
                None => Ok(Vec::new()),
            }
        };
        let fp_fut = async {
            match flatpak {
                Some(f) => f.search_flatpak(&trimmed, &cancel).await,
                None => Ok(Vec::new()),
            }
        };
        let snap_fut = async {
            match snap {
                Some(s) => s.search_snap(&trimmed, &cancel).await,
                None => Ok(Vec::new()),
            }
        };
        let (aur_res, fp_res, snap_res) = tokio::join!(aur_fut, fp_fut, snap_fut);
        if cancel.is_cancelled() || latest_gen.load(Ordering::Acquire) != req_gen {
            return;
        }
        let aur_hits = match aur_res {
            Ok(v) => v,
            Err(err) => {
                let _ = tx
                    .send(Msg::StatusNotice(format!("AUR search: {err}")))
                    .await;
                Vec::new()
            }
        };
        let fp_hits = match fp_res {
            Ok(v) => v,
            Err(err) => {
                let _ = tx
                    .send(Msg::StatusNotice(format!("Flatpak search: {err}")))
                    .await;
                Vec::new()
            }
        };
        let snap_hits = match snap_res {
            Ok(v) => v,
            Err(err) => {
                let _ = tx
                    .send(Msg::StatusNotice(format!("Snap search: {err}")))
                    .await;
                Vec::new()
            }
        };
        let merged = merge_remote_search_hits(&base, aur_hits, fp_hits, snap_hits);
        let _ = tx
            .send(Msg::CatalogLoaded(Box::new(Arc::new(merged))))
            .await;
    });
}

/// Merges on-demand remote search results into `base` without trusting AUR `-Ssa` `[installed]`
/// annotations, which fire for same-named native repo packages (e.g. `extra/example-pkg`).
pub(super) fn merge_remote_search_hits(
    base: &Catalog,
    aur_hits: Vec<Package>,
    fp_hits: Vec<Package>,
    snap_hits: Vec<Package>,
) -> Catalog {
    let mut merged = base.clone();
    let mut seen: std::collections::BTreeSet<PkgKey> =
        merged.packages.iter().map(|p| p.key.clone()).collect();
    for mut pkg in aur_hits {
        if seen.insert(pkg.key.clone()) {
            // `base` already holds authoritative `paru -Qm`/`yay -Qm` installed state.
            pkg.installed = false;
            pkg.installed_version = None;
            pkg.explicit = false;
            pkg.orphan = false;
            pkg.foreign = false;
            pkg.has_update = false;
            merged.packages.push(pkg);
        }
    }
    for pkg in fp_hits.into_iter().chain(snap_hits) {
        if seen.insert(pkg.key.clone()) {
            merged.packages.push(pkg);
        }
    }
    merged.recompute_repo_counts();
    merged
}

pub(super) fn spawn_remote_updates_refresh(
    arch: Arc<rig_backends::ArchBackend>,
    catalog: Arc<Catalog>,
    tx: mpsc::Sender<Msg>,
    cancel: CancellationToken,
    latest_sync_gen: Arc<AtomicU64>,
    sync_gen: u64,
) {
    tokio::spawn(async move {
        let ctx = QueryContext::new();
        if let Ok(updates) = arch.query_remote_updates(&ctx, &cancel).await
            && !cancel.is_cancelled()
            && latest_sync_gen.load(Ordering::Acquire) == sync_gen
        {
            let mut map: BTreeMap<PkgKey, String> = BTreeMap::new();
            for (name, ver) in updates {
                for key in resolve_canonical_update_keys(&catalog, [name.as_str()]) {
                    map.insert(key, ver.to_string());
                }
            }
            if !cancel.is_cancelled() && latest_sync_gen.load(Ordering::Acquire) == sync_gen {
                let _ = tx.send(Msg::UpdatesRefreshed(map)).await;
            }
        }
    });
}

pub(super) fn spawn_refresh(services: &mut LoopServices) {
    let Some(primary) = services.primary.clone() else {
        return;
    };
    if let Some(prev) = services.sync_cancel.take() {
        prev.cancel();
    }
    let cancel = CancellationToken::new();
    services.sync_cancel = Some(cancel.clone());
    let sync_gen = services
        .latest_sync_gen
        .fetch_add(1, Ordering::AcqRel)
        .saturating_add(1);
    let latest_sync_gen = Arc::clone(&services.latest_sync_gen);
    let stamps = services.backends.primary_source_stamps();
    let arch = services.backends.arch.clone();
    let extras = select_extra_backends(services, primary.id());
    let cache_file = services.cache_file.clone();
    let distro = services.distro_id.clone();
    let tx = services.msg_tx.clone();

    tokio::spawn(async move {
        let _ = tx.send(Msg::SyncStarted(sync_gen)).await;
        match sync_and_cache_catalog(
            primary.as_ref(),
            stamps,
            cache_file.as_deref(),
            &distro,
            &cancel,
        )
        .await
        {
            Ok(catalog) => {
                if cancel.is_cancelled() || latest_sync_gen.load(Ordering::Acquire) != sync_gen {
                    return;
                }
                let arc_cat = Arc::new(catalog);
                let final_cat = if extras.any() {
                    match sync_extra_backends(
                        &arc_cat,
                        &extras,
                        cache_file.as_deref(),
                        &cancel,
                        &latest_sync_gen,
                        sync_gen,
                    )
                    .await
                    {
                        Some(merged) => Arc::new(merged),
                        None => {
                            if cancel.is_cancelled()
                                || latest_sync_gen.load(Ordering::Acquire) != sync_gen
                            {
                                return;
                            }
                            Arc::clone(&arc_cat)
                        }
                    }
                } else {
                    Arc::clone(&arc_cat)
                };
                let _ = tx
                    .send(Msg::CatalogLoadedGen {
                        generation: sync_gen,
                        catalog: Box::new(final_cat),
                    })
                    .await;
                if let Some(arch) = arch {
                    spawn_remote_updates_refresh(
                        arch,
                        arc_cat,
                        tx,
                        cancel,
                        latest_sync_gen,
                        sync_gen,
                    );
                }
            }
            Err(err) => {
                if !cancel.is_cancelled() && latest_sync_gen.load(Ordering::Acquire) == sync_gen {
                    let _ = tx
                        .send(Msg::StatusNotice(format!("Refresh failed: {err}")))
                        .await;
                }
            }
        }
    });
}

pub(super) fn spawn_inspect(services: &mut LoopServices, key: PkgKey) {
    if let Some(prev) = services.inspect_cancel.take() {
        prev.cancel();
    }
    let cancel = CancellationToken::new();
    services.inspect_cancel = Some(cancel.clone());
    let req_gen = services
        .latest_inspect_gen
        .fetch_add(1, Ordering::AcqRel)
        .saturating_add(1);
    let latest_inspect_gen = Arc::clone(&services.latest_inspect_gen);
    let tx = services.msg_tx.clone();

    let target: Option<Arc<dyn Backend>> = if key.backend == BackendId::Aur {
        services
            .backends
            .aur
            .clone()
            .map(|a| a as Arc<dyn Backend>)
            .or_else(|| services.primary.clone())
    } else if key.backend == BackendId::Flatpak {
        services
            .backends
            .flatpak
            .clone()
            .map(|f| f as Arc<dyn Backend>)
            .or_else(|| services.primary.clone())
    } else if key.backend == BackendId::Snap {
        services
            .backends
            .snap
            .clone()
            .map(|s| s as Arc<dyn Backend>)
            .or_else(|| services.primary.clone())
    } else {
        services.primary.clone()
    };
    let Some(backend) = target else {
        return;
    };

    tokio::spawn(async move {
        if let Ok(detail) = backend.inspect(&key, &cancel).await
            && !cancel.is_cancelled()
            && latest_inspect_gen.load(Ordering::Acquire) == req_gen
        {
            let _ = tx
                .send(Msg::DetailLoaded {
                    key,
                    detail: Box::new(detail),
                })
                .await;
        }
    });
}

pub(super) fn spawn_pkgbuild_fetch(services: &mut LoopServices, name: String) {
    if let Some(prev) = services.pkgbuild_cancel.take() {
        prev.cancel();
    }
    let Some(aur) = services.backends.aur.clone() else {
        let _ = services.msg_tx.try_send(Msg::PkgbuildFailed {
            name,
            reason: "No AUR helper (paru/yay) available".to_owned(),
        });
        return;
    };
    let cancel = CancellationToken::new();
    services.pkgbuild_cancel = Some(cancel.clone());
    let req_gen = services
        .latest_pkgbuild_gen
        .fetch_add(1, Ordering::AcqRel)
        .saturating_add(1);
    let latest_gen = Arc::clone(&services.latest_pkgbuild_gen);
    let state_dir = services.state_dir.clone();
    let tx = services.msg_tx.clone();

    tokio::spawn(async move {
        let previous = crate::ops::read_pkgbuild_baseline(state_dir.as_deref(), &name);
        match aur.fetch_pkgbuild(&name, &cancel).await {
            Ok(content) => {
                if !cancel.is_cancelled() && latest_gen.load(Ordering::Acquire) == req_gen {
                    let _ = tx
                        .send(Msg::PkgbuildLoaded {
                            name,
                            content,
                            previous,
                        })
                        .await;
                }
            }
            Err(err) => {
                if !cancel.is_cancelled() && latest_gen.load(Ordering::Acquire) == req_gen {
                    let _ = tx
                        .send(Msg::PkgbuildFailed {
                            name,
                            reason: err.to_string(),
                        })
                        .await;
                }
            }
        }
    });
}
