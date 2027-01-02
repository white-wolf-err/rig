use super::*;

#[test]
fn pty_auth_does_not_drop_noninteractive_pm_flags() {
    let apt = Arc::new(AptBackend::new(rig_backends::AptBackendConfig {
        apt_get_bin: PathBuf::from("/usr/bin/apt-get"),
        apt_cache_bin: PathBuf::from("/usr/bin/apt-cache"),
        apt_mark_bin: None,
        dpkg_query_bin: PathBuf::from("/usr/bin/dpkg-query"),
        status_file: PathBuf::from("/var/lib/dpkg/status"),
        lists_dir: PathBuf::from("/var/lib/apt/lists"),
        extra_protected: Vec::new(),
    }));
    let backends = HostBackends {
        arch: None,
        aur: None,
        apt: Some(Arc::clone(&apt)),
        dnf: None,
        zypper: None,
        apk: None,
        flatpak: None,
        snap: None,
        aur_scoped: false,
    };
    let plan = TxPlan {
        to_remove: vec![PkgKey::new(
            BackendId::Apt,
            "apt",
            rig_core::PkgScope::System,
            "figlet",
        )],
        ..TxPlan::default()
    };
    let steps =
        build_steps_for_plan(&backends, apt.as_ref(), &plan, false, true, false).expect("steps");
    assert_eq!(steps.len(), 1);
    assert!(!steps[0].pm_interactive);
    assert!(steps[0].pty_interactive);
    assert!(
        steps[0].cmd.args.iter().any(|a| a == "-y"),
        "missing -y in {:?}",
        steps[0].cmd.args
    );
}

#[test]
fn pure_aur_plan_steps_do_not_require_root_elevation() {
    let arch = Arc::new(rig_backends::ArchBackend::default());
    let aur = Arc::new(rig_backends::AurBackend::new(
        rig_backends::AurBackendConfig {
            helper: rig_backends::AurHelperKind::Paru,
            helper_bin: PathBuf::from("/usr/bin/paru"),
            pacman_bin: PathBuf::from("/usr/bin/pacman"),
            lock_path: PathBuf::from("/var/lib/pacman/db.lck"),
            extra_protected: Vec::new(),
        },
    ));
    let backends = HostBackends {
        arch: Some(Arc::clone(&arch)),
        aur: Some(aur),
        apt: None,
        dnf: None,
        zypper: None,
        apk: None,
        flatpak: None,
        snap: None,
        aur_scoped: true,
    };
    let plan = TxPlan {
        to_install: vec![PkgKey::new(
            BackendId::Aur,
            "aur",
            rig_core::PkgScope::System,
            "paru-bin",
        )],
        ..TxPlan::default()
    };
    let steps =
        build_steps_for_plan(&backends, arch.as_ref(), &plan, false, false, false).expect("steps");
    assert_eq!(steps.len(), 1);
    assert!(!steps[0].cmd.needs_root);
    assert!(steps[0].pty_interactive);
}

#[test]
fn rt13_frame_gate_caps_1000_chunks_over_100ms_to_60fps_with_trailing_flush() {
    let mut gate = FrameGate::default();
    let start = Instant::now();
    let mut dirty = false;
    let mut draws = 0_usize;

    for step in 0..1_000 {
        let now = start + Duration::from_micros(step * 100);
        dirty = true;
        if gate.should_draw_now(dirty, now) {
            draws += 1;
            dirty = false;
            gate.mark_drawn(now);
        }
    }
    if dirty {
        let flush_at = start + Duration::from_millis(120);
        if gate.should_draw_now(dirty, flush_at) {
            draws += 1;
            gate.mark_drawn(flush_at);
        }
    }

    assert!(
        draws <= 7,
        "expected <= 7 draws in 100ms (60fps), got {draws}"
    );
    assert!(
        draws >= 6,
        "expected trailing flush + ~6 draws, got {draws}"
    );
}

#[test]
fn merge_aur_catalog_preserves_installed_and_fills_descriptions() {
    let base = Catalog {
        distro_id: "cachyos".into(),
        packages: vec![
            Package {
                key: PkgKey::new(BackendId::Arch, "core", PkgScope::System, "bash"),
                version: "5.3-1".into(),
                installed_version: Some("5.3-1".into()),
                desc: "GNU shell".into(),
                installed_size: None,
                download_size: None,
                installed: true,
                explicit: false,
                orphan: false,
                foreign: false,
                has_update: false,
            },
            Package {
                key: PkgKey::new(BackendId::Aur, "aur", PkgScope::System, "disktree-bin"),
                version: "0.11.0-1".into(),
                installed_version: Some("0.11.0-1".into()),
                desc: CompactString::default(),
                installed_size: Some(rig_core::ByteSize(4_096)),
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: true,
                has_update: false,
            },
            Package {
                key: PkgKey::new(BackendId::Aur, "aur", PkgScope::System, "local-only-pkg"),
                version: "1.0-1".into(),
                installed_version: Some("1.0-1".into()),
                desc: CompactString::default(),
                installed_size: None,
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: true,
                has_update: false,
            },
        ],
        repo_counts: Vec::new(),
    };
    let aur_meta = vec![
        Package {
            key: PkgKey::new(BackendId::Aur, "aur", PkgScope::System, "disktree-bin"),
            version: "0.11.0-1".into(),
            installed_version: None,
            desc: "Treemap disk tool".into(),
            installed_size: None,
            download_size: None,
            installed: false,
            explicit: false,
            orphan: false,
            foreign: false,
            has_update: false,
        },
        Package {
            key: PkgKey::new(BackendId::Aur, "aur", PkgScope::System, "010editor"),
            version: "17.0-1".into(),
            installed_version: None,
            desc: "Hex editor".into(),
            installed_size: None,
            download_size: None,
            installed: false,
            explicit: false,
            orphan: false,
            foreign: false,
            has_update: false,
        },
    ];

    let merged = merge_aur_catalog(&base, &aur_meta);
    assert_eq!(merged.packages.len(), 4);
    let dt = merged
        .packages
        .iter()
        .find(|p| p.key.name == "disktree-bin")
        .unwrap();
    assert!(dt.installed);
    assert_eq!(dt.desc.as_str(), "Treemap disk tool");
    assert_eq!(dt.installed_size, Some(rig_core::ByteSize(4_096)));
    assert!(
        merged
            .packages
            .iter()
            .any(|p| p.key.name == "local-only-pkg" && p.installed)
    );
    assert!(
        merged
            .packages
            .iter()
            .any(|p| p.key.name == "010editor" && !p.installed)
    );
}

#[test]
fn merge_flatpak_catalog_preserves_scopes_and_installed_metadata() {
    let sys_key = PkgKey::new(
        BackendId::Flatpak,
        "flathub",
        PkgScope::System,
        "ai.jan.Jan",
    );
    let usr_key = PkgKey::new(BackendId::Flatpak, "flathub", PkgScope::User, "ai.jan.Jan");
    let local_key = PkgKey::new(
        BackendId::Flatpak,
        "custom",
        PkgScope::User,
        "org.local.App",
    );
    let base = Catalog {
        distro_id: "cachyos".into(),
        packages: vec![
            Package {
                key: sys_key.clone(),
                version: "0.8.8".into(),
                installed_version: Some("0.8.8".into()),
                desc: CompactString::default(),
                installed_size: None,
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: false,
            },
            Package {
                key: local_key.clone(),
                version: "1.0".into(),
                installed_version: Some("1.0".into()),
                desc: "Local only".into(),
                installed_size: None,
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: false,
            },
        ],
        repo_counts: Vec::new(),
    };
    let remote = vec![
        Package {
            key: sys_key.clone(),
            version: "0.8.8".into(),
            installed_version: None,
            desc: "Private offline AI assistant".into(),
            installed_size: None,
            download_size: None,
            installed: false,
            explicit: false,
            orphan: false,
            foreign: false,
            has_update: false,
        },
        Package {
            key: usr_key.clone(),
            version: "0.8.8".into(),
            installed_version: None,
            desc: "Private offline AI assistant".into(),
            installed_size: None,
            download_size: None,
            installed: false,
            explicit: false,
            orphan: false,
            foreign: false,
            has_update: false,
        },
    ];

    let merged = merge_flatpak_catalog(&base, &remote);
    assert_eq!(merged.packages.len(), 3);
    let sys = merged.packages.iter().find(|p| p.key == sys_key).unwrap();
    let usr = merged.packages.iter().find(|p| p.key == usr_key).unwrap();
    assert!(sys.installed);
    assert_eq!(sys.desc.as_str(), "Private offline AI assistant");
    assert!(!usr.installed);
    assert!(merged.packages.iter().any(|p| p.key == local_key));
}

#[test]
fn merge_installed_aur_replacing_local_eliminates_duplicate_and_carries_metadata() {
    let base = Catalog {
        distro_id: "cachyos".into(),
        packages: vec![
            Package {
                key: PkgKey::new(
                    BackendId::Arch,
                    "local",
                    PkgScope::System,
                    "antigravity-ide",
                ),
                version: "1.2.3-1".into(),
                installed_version: Some("1.2.3-1".into()),
                desc: "Agentic IDE".into(),
                installed_size: Some(rig_core::ByteSize(596_744_601)),
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: true,
                has_update: true,
            },
            Package {
                key: PkgKey::new(BackendId::Arch, "local", PkgScope::System, "sideload-only"),
                version: "0.1-1".into(),
                installed_version: Some("0.1-1".into()),
                desc: "Not on AUR".into(),
                installed_size: Some(rig_core::ByteSize(1024)),
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: true,
                has_update: false,
            },
            Package {
                key: PkgKey::new(BackendId::Aur, "aur", PkgScope::System, "antigravity-ide"),
                version: "1.2.3-1".into(),
                installed_version: None,
                desc: CompactString::default(),
                installed_size: None,
                download_size: None,
                installed: true,
                explicit: false,
                orphan: false,
                foreign: true,
                has_update: false,
            },
        ],
        repo_counts: Vec::new(),
    };
    let aur_installed = vec![Package {
        key: PkgKey::new(BackendId::Aur, "aur", PkgScope::System, "antigravity-ide"),
        version: "1.2.3-1".into(),
        installed_version: Some("1.2.3-1".into()),
        desc: CompactString::default(),
        installed_size: None,
        download_size: None,
        installed: true,
        explicit: false,
        orphan: false,
        foreign: true,
        has_update: false,
    }];

    let merged = merge_installed_aur_replacing_local(&base, &aur_installed);
    let ag: Vec<&Package> = merged
        .packages
        .iter()
        .filter(|p| p.key.name == "antigravity-ide")
        .collect();
    assert_eq!(ag.len(), 1, "expected single deduped row, got {ag:?}");
    assert_eq!(ag[0].key.backend, BackendId::Aur);
    assert_eq!(ag[0].key.repo, "aur");
    assert_eq!(ag[0].installed_size, Some(rig_core::ByteSize(596_744_601)));
    assert_eq!(ag[0].desc.as_str(), "Agentic IDE");
    assert!(ag[0].explicit);
    assert!(ag[0].has_update);
    assert!(
        merged
            .packages
            .iter()
            .any(|p| p.key.backend == BackendId::Arch
                && p.key.repo == "local"
                && p.key.name == "sideload-only")
    );
}

#[test]
fn merge_aur_catalog_folds_foreign_local_row_without_duplicate() {
    let base = Catalog {
        distro_id: "cachyos".into(),
        packages: vec![
            Package {
                key: PkgKey::new(
                    BackendId::Arch,
                    "local",
                    PkgScope::System,
                    "antigravity-ide",
                ),
                version: "1.2.3-1".into(),
                installed_version: Some("1.2.3-1".into()),
                desc: CompactString::default(),
                installed_size: Some(rig_core::ByteSize(596_744_601)),
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: true,
                has_update: true,
            },
            Package {
                key: PkgKey::new(BackendId::Arch, "local", PkgScope::System, "keep-local"),
                version: "1.0-1".into(),
                installed_version: Some("1.0-1".into()),
                desc: "Keep me".into(),
                installed_size: None,
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: true,
                has_update: false,
            },
        ],
        repo_counts: Vec::new(),
    };
    let aur_meta = vec![Package {
        key: PkgKey::new(BackendId::Aur, "aur", PkgScope::System, "antigravity-ide"),
        version: "1.2.3-1".into(),
        installed_version: None,
        desc: "Remote AUR desc".into(),
        installed_size: None,
        download_size: None,
        installed: false,
        explicit: false,
        orphan: false,
        foreign: false,
        has_update: false,
    }];

    let merged = merge_aur_catalog(&base, &aur_meta);
    let ag: Vec<&Package> = merged
        .packages
        .iter()
        .filter(|p| p.key.name == "antigravity-ide")
        .collect();
    assert_eq!(ag.len(), 1);
    assert_eq!(ag[0].key.backend, BackendId::Aur);
    assert_eq!(ag[0].installed_size, Some(rig_core::ByteSize(596_744_601)));
    assert_eq!(ag[0].desc.as_str(), "Remote AUR desc");
    assert!(ag[0].installed);
    assert!(ag[0].explicit);
    assert!(ag[0].has_update);
    assert!(
        merged
            .packages
            .iter()
            .any(|p| p.key.repo == "local" && p.key.name == "keep-local")
    );
}

#[test]
fn merge_remote_search_hits_strips_unauthoritative_aur_installed_flag() {
    let base = Catalog {
        distro_id: "cachyos".into(),
        packages: vec![Package {
            key: PkgKey::new(
                BackendId::Arch,
                "cachyos",
                PkgScope::System,
                "antigravity-cli",
            ),
            version: "1.6.1-1".into(),
            installed_version: Some("1.6.1-1".into()),
            desc: "Native package".into(),
            installed_size: Some(rig_core::ByteSize(370_000_000)),
            download_size: None,
            installed: true,
            explicit: true,
            orphan: false,
            foreign: false,
            has_update: false,
        }],
        repo_counts: Vec::new(),
    };
    let aur_hits = vec![Package {
        key: PkgKey::new(BackendId::Aur, "aur", PkgScope::System, "antigravity-cli"),
        version: "1.6.1_5833254750781440-1".into(),
        installed_version: Some("1.6.1-1".into()),
        desc: "AUR package with [installed: 1.6.1-1] annotation".into(),
        installed_size: None,
        download_size: None,
        installed: true,
        explicit: true,
        orphan: false,
        foreign: true,
        has_update: true,
    }];

    let merged = super::catalog_loads::merge_remote_search_hits(&base, aur_hits, vec![], vec![]);
    let native = merged
        .packages
        .iter()
        .find(|p| p.key.backend == BackendId::Arch)
        .expect("native row kept");
    assert!(native.installed);

    let aur = merged
        .packages
        .iter()
        .find(|p| p.key.backend == BackendId::Aur)
        .expect("aur row added as available");
    assert!(!aur.installed);
    assert!(aur.installed_version.is_none());
    assert!(!aur.explicit);
    assert!(!aur.orphan);
    assert!(!aur.foreign);
    assert!(!aur.has_update);
}

fn make_test_pkg(
    backend: BackendId,
    repo: &str,
    scope: PkgScope,
    name: &str,
    installed: bool,
) -> Package {
    Package {
        key: PkgKey::new(backend, repo, scope, name),
        version: "1.0".into(),
        installed_version: installed.then(|| "1.0".into()),
        desc: CompactString::default(),
        installed_size: None,
        download_size: None,
        installed,
        explicit: installed,
        orphan: false,
        foreign: backend == BackendId::Aur && installed,
        has_update: false,
    }
}

fn read_extras_names(cache_file: &std::path::Path) -> Vec<String> {
    let path = cache_file
        .parent()
        .unwrap()
        .join(crate::catalog_service::INSTALLED_EXTRAS_CACHE_FILE);
    rig_backends::with_validated_archive_allow_stale(&path, |archived| {
        archived
            .catalog
            .packages
            .iter()
            .map(|p| p.key.name.as_str().to_owned())
            .collect()
    })
    .expect("expected valid installed-extras cache")
}

#[tokio::test]
async fn sync_and_merge_extras_updates_cache_preserves_on_failure_and_respects_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let cache_file = dir.path().join("catalog.rkyv");
    let base = Catalog {
        distro_id: "cachyos".into(),
        packages: vec![
            make_test_pkg(BackendId::Arch, "core", PkgScope::System, "bash", true),
            Package {
                foreign: true,
                ..make_test_pkg(BackendId::Arch, "local", PkgScope::System, "paru", true)
            },
        ],
        repo_counts: Vec::new(),
    };
    let latest_gen = AtomicU64::new(1);
    let cancel = CancellationToken::new();

    // 1. Fresh install of Flatpak + Snap + installed AUR merges cleanly and writes extras cache.
    let merged = super::catalog_loads::sync_and_merge_extras_with(
        &base,
        Some(async {
            Ok(vec![
                make_test_pkg(
                    BackendId::Flatpak,
                    "flathub",
                    PkgScope::User,
                    "com.github.tchx84.Flatseal",
                    true,
                ),
                make_test_pkg(
                    BackendId::Flatpak,
                    "flathub",
                    PkgScope::System,
                    "org.available.Only",
                    false,
                ),
            ])
        }),
        Some(async {
            Ok(vec![make_test_pkg(
                BackendId::Snap,
                "snap",
                PkgScope::System,
                "vlc",
                true,
            )])
        }),
        Some(async {
            Ok(vec![make_test_pkg(
                BackendId::Aur,
                "aur",
                PkgScope::System,
                "paru",
                true,
            )])
        }),
        Some(&cache_file),
        &cancel,
        &latest_gen,
        1,
    )
    .await
    .expect("merged catalog");
    assert_eq!(
        read_extras_names(&cache_file),
        vec!["com.github.tchx84.Flatseal", "vlc"]
    );
    assert!(
        merged
            .packages
            .iter()
            .any(|p| p.key.backend == BackendId::Aur && p.key.name == "paru")
    );
    assert!(
        !merged
            .packages
            .iter()
            .any(|p| p.key.backend == BackendId::Arch
                && p.key.repo == "local"
                && p.key.name == "paru")
    );

    // 2. Transient Flatpak failure preserves prior installed-extras.rkyv intact.
    let _ = super::catalog_loads::sync_and_merge_extras_with(
        &base,
        Some(async {
            Err(rig_backends::BackendError::Command(
                "flatpak unavailable".into(),
            ))
        }),
        Some(async { Ok(Vec::new()) }),
        None::<std::future::Ready<Result<Vec<Package>, rig_backends::BackendError>>>,
        Some(&cache_file),
        &cancel,
        &latest_gen,
        1,
    )
    .await
    .expect("partial catalog still returned");
    assert_eq!(
        read_extras_names(&cache_file),
        vec!["com.github.tchx84.Flatseal", "vlc"]
    );

    // 3. Superseded sync_gen refuses to overwrite installed-extras.rkyv.
    latest_gen.store(2, Ordering::Release);
    let stale = super::catalog_loads::sync_and_merge_extras_with(
        &base,
        Some(async { Ok(Vec::new()) }),
        Some(async { Ok(Vec::new()) }),
        None::<std::future::Ready<Result<Vec<Package>, rig_backends::BackendError>>>,
        Some(&cache_file),
        &cancel,
        &latest_gen,
        1,
    )
    .await;
    assert!(stale.is_none());
    assert_eq!(
        read_extras_names(&cache_file),
        vec!["com.github.tchx84.Flatseal", "vlc"]
    );

    // 4. Removing all Flatpak & Snap apps succeeds and updates extras cache to empty.
    let _ = super::catalog_loads::sync_and_merge_extras_with(
        &base,
        Some(async { Ok(Vec::new()) }),
        Some(async { Ok(Vec::new()) }),
        None::<std::future::Ready<Result<Vec<Package>, rig_backends::BackendError>>>,
        Some(&cache_file),
        &cancel,
        &latest_gen,
        2,
    )
    .await
    .expect("empty extras refresh succeeds");
    assert!(read_extras_names(&cache_file).is_empty());

    // 5. Cold missing cache writes available Snap entries even if Flatpak fails.
    let cold_dir = tempfile::tempdir().unwrap();
    let cold_cache = cold_dir.path().join("catalog.rkyv");
    let _ = super::catalog_loads::sync_and_merge_extras_with(
        &base,
        Some(async { Err(rig_backends::BackendError::Command("boom".into())) }),
        Some(async {
            Ok(vec![make_test_pkg(
                BackendId::Snap,
                "snap",
                PkgScope::System,
                "ripgrep",
                true,
            )])
        }),
        None::<std::future::Ready<Result<Vec<Package>, rig_backends::BackendError>>>,
        Some(&cold_cache),
        &cancel,
        &latest_gen,
        2,
    )
    .await
    .expect("cold partial catalog");
    assert_eq!(read_extras_names(&cold_cache), vec!["ripgrep"]);
}

#[test]
fn build_steps_summarize_plan_and_input_mappers_cover_all_variations() {
    let arch = Arc::new(rig_backends::ArchBackend::default());
    let aur = Arc::new(rig_backends::AurBackend::new(
        rig_backends::AurBackendConfig {
            helper: rig_backends::AurHelperKind::Paru,
            helper_bin: PathBuf::from("/usr/bin/paru"),
            pacman_bin: PathBuf::from("/usr/bin/pacman"),
            lock_path: PathBuf::from("/tmp/nonexistent-rig.lck"),
            extra_protected: Vec::new(),
        },
    ));
    let fp = Arc::new(rig_backends::FlatpakBackend::new(
        rig_backends::FlatpakBackendConfig {
            flatpak_bin: PathBuf::from("/usr/bin/flatpak"),
        },
    ));
    let snap = Arc::new(rig_backends::SnapBackend::new(
        rig_backends::SnapBackendConfig {
            snap_bin: PathBuf::from("/usr/bin/snap"),
        },
    ));
    let full_backends = HostBackends {
        arch: Some(Arc::clone(&arch)),
        aur: Some(aur),
        apt: None,
        dnf: None,
        zypper: None,
        apk: None,
        flatpak: Some(fp),
        snap: Some(snap),
        aur_scoped: false,
    };

    // Mixed Arch + AUR + Flatpak + Snap orders native -> AUR -> Flatpak -> Snap.
    let mixed = TxPlan {
        explicit_targets: vec![
            PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "ripgrep"),
            PkgKey::new(BackendId::Aur, "aur", PkgScope::System, "paru-bin"),
            PkgKey::new(
                BackendId::Flatpak,
                "flathub",
                PkgScope::User,
                "org.gnome.Calculator",
            ),
            PkgKey::new(BackendId::Snap, "snap", PkgScope::System, "vlc"),
        ],
        to_install: vec![
            PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "ripgrep"),
            PkgKey::new(BackendId::Aur, "aur", PkgScope::System, "paru-bin"),
            PkgKey::new(
                BackendId::Flatpak,
                "flathub",
                PkgScope::User,
                "org.gnome.Calculator",
            ),
            PkgKey::new(BackendId::Snap, "snap", PkgScope::System, "vlc"),
        ],
        ..TxPlan::default()
    };
    let steps =
        build_steps_for_plan(&full_backends, arch.as_ref(), &mixed, false, false, true).unwrap();
    assert!(steps.len() >= 4);
    assert!(steps[0].cmd.needs_root);
    assert!(!steps[1].cmd.needs_root);
    assert!(steps[1].pty_interactive);

    // Missing AUR / Flatpak / Snap fail with clear errors.
    let empty_extras = HostBackends {
        arch: Some(Arc::clone(&arch)),
        aur: None,
        apt: None,
        dnf: None,
        zypper: None,
        apk: None,
        flatpak: None,
        snap: None,
        aur_scoped: false,
    };
    for k in [
        PkgKey::new(BackendId::Aur, "aur", PkgScope::System, "paru-bin"),
        PkgKey::new(BackendId::Flatpak, "flathub", PkgScope::User, "org.app"),
        PkgKey::new(BackendId::Snap, "snap", PkgScope::System, "vlc"),
    ] {
        let p = TxPlan {
            to_install: vec![k],
            ..TxPlan::default()
        };
        assert!(
            build_steps_for_plan(&empty_extras, arch.as_ref(), &p, false, false, false).is_err()
        );
    }

    // Native remove + install splits cleanly into 2 ordered steps.
    let rm_add = TxPlan {
        to_remove: vec![PkgKey::new(
            BackendId::Arch,
            "extra",
            PkgScope::System,
            "old",
        )],
        to_install: vec![PkgKey::new(
            BackendId::Arch,
            "extra",
            PkgScope::System,
            "new",
        )],
        ..TxPlan::default()
    };
    let split =
        build_steps_for_plan(&empty_extras, arch.as_ref(), &rm_add, false, false, false).unwrap();
    assert_eq!(split.len(), 2);

    // summarize_tx_plan covers all 8 install/upgrade/remove combos.
    let k = |n: &str| PkgKey::new(BackendId::Arch, "extra", PkgScope::System, n);
    let cases = [
        (vec![], vec![], vec![], "transaction"),
        (vec![k("a")], vec![], vec![], "install"),
        (vec![], vec![k("a")], vec![], "upgrade"),
        (vec![], vec![], vec![k("a")], "remove"),
        (vec![k("a")], vec![k("b")], vec![], "install+upgrade"),
        (vec![k("a")], vec![], vec![k("b")], "install+remove"),
        (vec![], vec![k("a")], vec![k("b")], "upgrade+remove"),
        (
            vec![k("a")],
            vec![k("a"), k("b")],
            vec![k("c")],
            "install+upgrade+remove",
        ),
    ];
    for (inst, upg, rem, label) in cases {
        let (act, names) = super::exec::summarize_tx_plan(&TxPlan {
            to_install: inst,
            to_upgrade: upg,
            to_remove: rem,
            ..TxPlan::default()
        });
        assert_eq!(act, label);
        if label == "install+upgrade+remove" {
            assert_eq!(names, vec!["a", "b", "c"]);
        }
    }

    // merge_snap_catalog preserves installed metadata and keeps local-only snaps.
    let base_snap = Catalog {
        distro_id: "test".into(),
        packages: vec![
            make_test_pkg(BackendId::Snap, "snap", PkgScope::System, "vlc", true),
            make_test_pkg(BackendId::Snap, "snap", PkgScope::System, "local-s", true),
        ],
        repo_counts: Vec::new(),
    };
    let mut remote_vlc = make_test_pkg(BackendId::Snap, "snap", PkgScope::System, "vlc", false);
    remote_vlc.desc = "Media player".into();
    let merged_snap = merge_snap_catalog(
        &base_snap,
        &[
            remote_vlc,
            make_test_pkg(BackendId::Snap, "snap", PkgScope::System, "gimp", false),
        ],
    );
    assert_eq!(merged_snap.packages.len(), 3);
    assert_eq!(
        merged_snap
            .packages
            .iter()
            .find(|p| p.key.name == "vlc")
            .unwrap()
            .desc
            .as_str(),
        "Media player"
    );

    // FrameGate::next_deadline & repo_caps & source_status.
    let mut gate = FrameGate::default();
    let now = Instant::now();
    assert_eq!(gate.next_deadline(false, now), None);
    assert_eq!(gate.next_deadline(true, now), Some(Duration::ZERO));
    gate.mark_drawn(now);
    assert!(gate.next_deadline(true, now).unwrap() > Duration::ZERO);

    let caps = build_repo_caps(&full_backends);
    assert_eq!(caps.primary, Some(BackendId::Arch));
    assert!(caps.has_flatpak);
    let ss = build_source_status(&full_backends, &Config::default(), false);
    assert!(ss.has_flatpak);
    assert!(ss.has_snap);

    // map_key_event, map_mouse_event, map_crossterm_event.
    assert!(
        map_key_event(CtKeyEvent::new_with_kind(
            CtKeyCode::Char('a'),
            CtKeyModifiers::NONE,
            KeyEventKind::Release
        ))
        .is_none()
    );
    let ke = map_key_event(CtKeyEvent::new(
        CtKeyCode::Char('c'),
        CtKeyModifiers::CONTROL | CtKeyModifiers::SHIFT,
    ))
    .unwrap();
    assert_eq!(ke.code, KeyCode::Char('c'));
    assert!(ke.modifiers.ctrl && ke.modifiers.shift);
    assert!(map_key_event(CtKeyEvent::new(CtKeyCode::CapsLock, CtKeyModifiers::NONE)).is_none());
    for code in [
        CtKeyCode::Enter,
        CtKeyCode::Esc,
        CtKeyCode::Tab,
        CtKeyCode::BackTab,
        CtKeyCode::Backspace,
        CtKeyCode::Insert,
        CtKeyCode::Delete,
        CtKeyCode::Up,
        CtKeyCode::Down,
        CtKeyCode::Left,
        CtKeyCode::Right,
        CtKeyCode::Home,
        CtKeyCode::End,
        CtKeyCode::PageUp,
        CtKeyCode::PageDown,
        CtKeyCode::F(5),
    ] {
        assert!(map_key_event(CtKeyEvent::new(code, CtKeyModifiers::NONE)).is_some());
    }
    assert!(
        map_mouse_event(CtMouseEvent {
            kind: CtMouseEventKind::Down(CtMouseButton::Left),
            column: 1,
            row: 2,
            modifiers: CtKeyModifiers::NONE,
        })
        .is_some()
    );
    assert!(
        map_mouse_event(CtMouseEvent {
            kind: CtMouseEventKind::Down(CtMouseButton::Right),
            column: 1,
            row: 2,
            modifiers: CtKeyModifiers::NONE,
        })
        .is_some()
    );
    assert!(
        map_mouse_event(CtMouseEvent {
            kind: CtMouseEventKind::Down(CtMouseButton::Middle),
            column: 1,
            row: 2,
            modifiers: CtKeyModifiers::NONE,
        })
        .is_some()
    );
    assert!(
        map_mouse_event(CtMouseEvent {
            kind: CtMouseEventKind::ScrollUp,
            column: 0,
            row: 0,
            modifiers: CtKeyModifiers::NONE,
        })
        .is_some()
    );
    assert!(
        map_mouse_event(CtMouseEvent {
            kind: CtMouseEventKind::ScrollDown,
            column: 0,
            row: 0,
            modifiers: CtKeyModifiers::NONE,
        })
        .is_some()
    );
    assert!(
        map_mouse_event(CtMouseEvent {
            kind: CtMouseEventKind::Moved,
            column: 0,
            row: 0,
            modifiers: CtKeyModifiers::NONE,
        })
        .is_none()
    );
    assert!(matches!(
        map_crossterm_event(CrosstermEvent::Paste("hi".to_owned())),
        Some(Msg::Paste(s)) if s == "hi"
    ));
    assert!(matches!(
        map_crossterm_event(CrosstermEvent::Resize(120, 40)),
        Some(Msg::Resize(120, 40))
    ));
    assert!(map_crossterm_event(CrosstermEvent::FocusGained).is_none());

    // compute_osc94_state across disabled, running indeterminate, running determinate, and failed.
    let mut state = AppState::new(
        "test".to_owned(),
        "pacman".to_owned(),
        rig_tui::resolve_theme(
            &rig_core::ThemeId::TokyoNight,
            rig_tui::ColorDepth::Truecolor,
        ),
        rig_tui::ColorDepth::Truecolor,
        rig_tui::IconSet::ASCII,
        false,
    );
    state.terminal_progress = true;
    assert_eq!(compute_osc94_state(&state), None);
    let mut exec = rig_tui::ExecModalState::new("pacman -S x".to_owned(), false);
    state.modal = Some(ModalState::Exec(Box::new(exec.clone())));
    assert_eq!(compute_osc94_state(&state), Some(Osc94State::Indeterminate));
    exec.progress.phases[0].status =
        rig_core::PhaseStatus::Active(rig_core::ProgressSignal::Determinate {
            done: 1,
            total: 2,
            bytes_done: None,
            bytes_total: None,
            speed_bps: None,
            eta_secs: None,
        });
    state.modal = Some(ModalState::Exec(Box::new(exec.clone())));
    assert_eq!(
        compute_osc94_state(&state),
        Some(Osc94State::Determinate(50))
    );
    exec.running = false;
    exec.completion = Some(rig_tui::ExecCompletion {
        exit_code: Some(1),
        interrupted: false,
        success: false,
        tail_lines: vec!["boom".to_owned()],
        applied: Vec::new(),
        download_size: None,
        net_size_delta: None,
    });
    state.modal = Some(ModalState::Exec(Box::new(exec)));
    assert_eq!(compute_osc94_state(&state), Some(Osc94State::Failed));
}
