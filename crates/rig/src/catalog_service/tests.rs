use super::*;

#[test]
fn rt11_status_fd_fifo_has_private_permissions() {
    let (dir, fifo) = create_status_fd_fifo().expect("create fifo");
    let dir_mode = std::fs::metadata(dir.path())
        .expect("dir meta")
        .permissions()
        .mode()
        & 0o777;
    let fifo_mode = std::fs::metadata(&fifo)
        .expect("fifo meta")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700);
    assert_eq!(fifo_mode, 0o600);
}

#[test]
fn stream_emitter_skips_incomplete_pacman_bars_and_emits_final_100() {
    let mut emitter = StreamLineEmitter::default();
    let frame1 = vec![
        ":: Retrieving packages...".to_owned(),
        "(0/1) checking keys in keyring                 [C o o o o o o o]   0%".to_owned(),
    ];
    let frame2 = vec![
        ":: Retrieving packages...".to_owned(),
        "(1/1) checking keys in keyring                 [---------------] 100%".to_owned(),
    ];
    let out1 = emitter.observe_live(&frame1);
    let out2 = emitter.finish(&frame2);
    let all: Vec<String> = out1.into_iter().chain(out2).collect();
    assert!(
        !all.iter().any(|l| l.contains(" 0%") || l.contains("(0/1)")),
        "incomplete 0% bar should not be duplicated in {all:?}"
    );
    assert!(
        all.iter()
            .any(|l| l.contains("(1/1)") && l.contains("100%")),
        "expected finalized 100% bar in {all:?}"
    );
}

#[test]
fn active_prompt_flusher_prints_sudo_prompt_immediately_without_duplicate() {
    let mut emitter = StreamLineEmitter::default();
    let mut flusher = ActivePromptFlusher::default();

    // First live snapshot has ONLY the sudo prompt (no trailing newline yet).
    let first = vec!["[sudo] password for user:".to_owned()];
    let out1 = String::from_utf8(flusher.update(&mut emitter, &first, true)).unwrap();
    assert_eq!(out1, "[sudo] password for user: ");

    // Repeated snapshot while waiting must not emit duplicate bytes.
    let out1_repeat = flusher.update(&mut emitter, &first, true);
    assert!(out1_repeat.is_empty());

    // When user hits Enter and output continues, newline separates and prompt isn't repeated.
    let second = vec![
        "[sudo] password for user:".to_owned(),
        "resolving dependencies...".to_owned(),
        "done".to_owned(),
    ];
    let out2 = String::from_utf8(flusher.update(&mut emitter, &second, true)).unwrap();
    assert_eq!(out2, "\nresolving dependencies...\ndone");
    assert!(!out2.contains("[sudo] password"));

    // Non-interactive mode still flushes `[Y/n]` prompts live.
    let mut em2 = StreamLineEmitter::default();
    let mut fl2 = ActivePromptFlusher::default();
    let prompt = vec!["Proceed? [y/N]".to_owned()];
    let p_out = String::from_utf8(fl2.update(&mut em2, &prompt, false)).unwrap();
    assert_eq!(p_out, "Proceed? [y/N] ");
    let fin = String::from_utf8(fl2.finish(&mut em2, &prompt)).unwrap();
    assert_eq!(fin, "\n");
}

#[test]
fn stream_emitter_suppresses_dnf5_multiline_redraw_spam() {
    let mut emitter = StreamLineEmitter::default();
    let hdr = vec![
        "Updating and loading repositories:".to_owned(),
        "Repositories loaded.".to_owned(),
        "Installing: figlet".to_owned(),
    ];
    let mut frame1 = hdr.clone();
    frame1.push("[1/1] figlet 11%".to_owned());
    let mut frame2 = hdr.clone();
    frame2.push("[1/1] figlet 45%".to_owned());
    let mut frame_final = hdr.clone();
    frame_final.push("[1/1] figlet 100%".to_owned());
    frame_final.push("Complete!".to_owned());

    let out1 = emitter.observe_live(&frame1);
    let out2 = emitter.observe_live(&frame2);
    let out3 = emitter.finish(&frame_final);
    assert!(!out2.iter().any(|l| l.contains("45%")));
    let all: Vec<String> = out1.into_iter().chain(out2).chain(out3).collect();
    let hdr_count = all
        .iter()
        .filter(|l| l.as_str() == "Repositories loaded.")
        .count();
    assert_eq!(hdr_count, 1, "header duplicated in {all:?}");
    assert!(all.iter().any(|l| l == "Complete!"));
}

#[test]
fn stream_emitter_emits_new_lines_below_common_prefix() {
    let mut emitter = StreamLineEmitter::default();
    let frame1 = vec![
        "Header A".to_owned(),
        "Header B".to_owned(),
        "[1/1] pkg 10%".to_owned(),
    ];
    let frame2 = vec![
        "Header A".to_owned(),
        "Header B".to_owned(),
        "[1/1] pkg 80%".to_owned(),
        "error: checksum mismatch".to_owned(),
    ];
    let _ = emitter.observe_live(&frame1);
    let out2 = emitter.observe_live(&frame2);
    assert_eq!(out2, vec!["error: checksum mismatch".to_owned()]);
}

#[test]
fn format_lock_error_surfaces_unknown_as_warn_not_block() {
    let lock = LockStatus::Unknown {
        path: "/var/lib/dpkg/lock-frontend".into(),
        reason: "Permission denied".into(),
    };
    assert!(matches!(evaluate_lock(&lock), LockDecision::Warn(_)));
    let msg = format_lock_error(&lock).expect("unknown lock should warn");
    assert!(msg.contains("Permission denied"));
    assert!(msg.contains("/var/lib/dpkg/lock-frontend"));
    let locked = LockStatus::Locked {
        path: "/var/lib/pacman/db.lck".into(),
        holder_pid: Some(42),
        holder_cmd: Some("pacman".into()),
        possibly_stale: false,
    };
    assert!(matches!(evaluate_lock(&locked), LockDecision::Block(_)));
}

#[test]
fn resolve_pkg_keys_respects_default_backend() {
    let cat = Catalog::default();
    let apt_keys = resolve_pkg_keys(&cat, &["figlet".to_owned()], false, BackendId::Apt);
    assert_eq!(apt_keys[0].backend, BackendId::Apt);
    assert_eq!(apt_keys[0].repo, "apt");
    let dnf_keys = resolve_pkg_keys(&cat, &["fedora/figlet".to_owned()], false, BackendId::Dnf);
    assert_eq!(dnf_keys[0].backend, BackendId::Dnf);
    assert_eq!(dnf_keys[0].repo, "fedora");
}

#[test]
fn statusfd_chunk_buffers_split_utf8_and_forwards_warnings() {
    let mut extractor = AptStatusFdExtractor::default();
    let mut state = ProgressState::new(None);
    let mut pending = Vec::new();
    let full = "pmconffile:/etc/café.conf:10.0:10.0:modified\n".as_bytes();
    // Split right in the middle of the 2-byte UTF-8 sequence for 'é' (0xC3 0xA9).
    let split_at = full.iter().position(|&b| b == 0xC3).unwrap() + 1;
    assert!(!process_statusfd_chunk(
        &mut pending,
        &full[..split_at],
        &mut extractor,
        &mut state
    ));
    assert!(process_statusfd_chunk(
        &mut pending,
        &full[split_at..],
        &mut extractor,
        &mut state
    ));
    assert_eq!(state.warnings.len(), 1);
    assert!(
        state.warnings[0].contains("/etc/café.conf"),
        "expected intact UTF-8 warning, got {:?}",
        state.warnings
    );
}

#[test]
fn stream_emitter_emits_percent_text_and_repeated_lines_live() {
    let mut emitter = StreamLineEmitter::default();
    let frame1 = vec![
        "Header A".to_owned(),
        "Header B".to_owned(),
        "Starting step".to_owned(),
    ];
    let frame2 = vec![
        "Header A".to_owned(),
        "Header B".to_owned(),
        "100% pure Python".to_owned(),
        "Starting step".to_owned(),
    ];
    let _ = emitter.observe_live(&frame1);
    let out2 = emitter.observe_live(&frame2);
    assert_eq!(
        out2,
        vec!["100% pure Python".to_owned(), "Starting step".to_owned()]
    );
}

#[test]
fn resolve_canonical_update_keys_matches_catalog_repos() {
    let cat = Catalog {
        distro_id: "arch".into(),
        packages: vec![Package {
            key: PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "ripgrep"),
            version: "14.1.0-1".into(),
            installed_version: Some("14.0.0-1".into()),
            desc: "search".into(),
            installed_size: None,
            download_size: None,
            installed: true,
            explicit: true,
            orphan: false,
            foreign: false,
            has_update: false,
        }],
        repo_counts: Vec::new(),
    };
    let keys = resolve_canonical_update_keys(&cat, ["ripgrep", "unknown-pkg"]);
    assert_eq!(
        keys,
        vec![
            PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "ripgrep"),
            PkgKey::new(BackendId::Arch, "sync", PkgScope::System, "unknown-pkg"),
        ]
    );
}

#[test]
fn wrap_command_rejects_bad_env_keys_and_equals_program_and_scrubs_askpass() {
    let mut cfg = Config::default();
    cfg.general.privilege_escalator = rig_core::EscalatorMode::Sudo;

    let bad_env = CommandSpec {
        program: "apt-get".to_owned(),
        args: vec!["--version".to_owned()],
        env: vec![("-u".to_owned(), "evil".to_owned())],
        needs_root: true,
    };
    assert!(wrap_command_with_privilege(&bad_env, &cfg, None, 1000, false, (80, 24)).is_err());

    let bad_prog = CommandSpec {
        program: "FOO=bar".to_owned(),
        args: Vec::new(),
        env: vec![("CUSTOM".to_owned(), "1".to_owned())],
        needs_root: true,
    };
    if detect_escalator(cfg.general.privilege_escalator) != Some(EscalatorKind::DirectRoot) {
        assert!(wrap_command_with_privilege(&bad_prog, &cfg, None, 1000, false, (80, 24)).is_err());
    }

    let scrub = CommandSpec {
        program: "apt-get".to_owned(),
        args: vec!["--version".to_owned()],
        env: vec![
            ("GIT_ASKPASS".to_owned(), "/tmp/bad".to_owned()),
            ("SSH_ASKPASS_REQUIRE".to_owned(), "force".to_owned()),
            ("SUDO_PROMPT".to_owned(), "bad".to_owned()),
            ("ASKPASS".to_owned(), "/tmp/bad".to_owned()),
            ("KEEP_ME".to_owned(), "ok".to_owned()),
        ],
        needs_root: true,
    };
    if let Ok((spec, escalator)) =
        wrap_command_with_privilege(&scrub, &cfg, None, 1000, false, (80, 24))
        && escalator != EscalatorKind::DirectRoot
    {
        assert!(
            !spec
                .args
                .iter()
                .any(|a| a.contains("ASKPASS") || a.contains("SUDO_PROMPT"))
        );
        assert!(spec.args.iter().any(|a| a == "KEEP_ME=ok"));
    }
}

#[test]
fn wrap_command_forwards_extra_env_via_env_wrapper() {
    let cmd = CommandSpec {
        program: "apt-get".to_owned(),
        args: vec!["install".to_owned(), "-y".to_owned(), "figlet".to_owned()],
        env: vec![
            ("DEBIAN_FRONTEND".to_owned(), "noninteractive".to_owned()),
            ("CUSTOM_FLAG".to_owned(), "1".to_owned()),
        ],
        needs_root: true,
    };
    let mut cfg = Config::default();
    cfg.general.privilege_escalator = rig_core::EscalatorMode::Sudo;
    if let Ok((spec, escalator)) =
        wrap_command_with_privilege(&cmd, &cfg, None, 1000, false, (100, 30))
    {
        if escalator != EscalatorKind::DirectRoot {
            assert!(
                spec.args.iter().any(|a| a == "CUSTOM_FLAG=1"),
                "missing CUSTOM_FLAG=1 in {:?}",
                spec.args
            );
        } else {
            assert!(spec.env.iter().any(|(k, v)| k == "CUSTOM_FLAG" && v == "1"));
        }
    }
}

#[test]
fn enable_apt_fancy_progress_prepends_option_for_apt_get() {
    let mut cmd = CommandSpec {
        program: "/usr/bin/apt-get".to_owned(),
        args: vec!["install".to_owned(), "-y".to_owned(), "figlet".to_owned()],
        env: Vec::new(),
        needs_root: true,
    };
    enable_apt_fancy_progress(&mut cmd);
    assert_eq!(
        cmd.args,
        vec!["-o", "Dpkg::Progress-Fancy=1", "install", "-y", "figlet"]
    );

    let mut dnf = CommandSpec {
        program: "/usr/bin/dnf5".to_owned(),
        args: vec!["install".to_owned(), "-y".to_owned(), "figlet".to_owned()],
        env: Vec::new(),
        needs_root: true,
    };
    enable_apt_fancy_progress(&mut dnf);
    assert_eq!(dnf.args, vec!["install", "-y", "figlet"]);
}

#[test]
fn plan_summary_hides_dry_run_unless_requested_and_confirm_defaults_yes() {
    let plan = TxPlan {
        to_install: vec![PkgKey::new(
            BackendId::Arch,
            "extra",
            PkgScope::System,
            "ripgrep",
        )],
        download_size: Some(rig_core::ByteSize(2048)),
        ..TxPlan::default()
    };
    let live = format_plan_summary_text(&plan, false, false);
    assert!(live.starts_with("Transaction Plan\n"), "got:\n{live}");
    assert!(!live.contains("dry-run"), "got:\n{live}");
    assert!(live.contains("+ Install (1)"), "got:\n{live}");
    assert!(live.contains("extra/ripgrep"), "got:\n{live}");

    let dry = format_plan_summary_text(&plan, true, false);
    assert!(dry.contains("(dry-run)"), "got:\n{dry}");

    assert!(is_confirm_yes(""));
    assert!(is_confirm_yes("\n"));
    assert!(is_confirm_yes("y"));
    assert!(is_confirm_yes("YES"));
    assert!(!is_confirm_yes("n"));
    assert!(!is_confirm_yes("no"));
    assert!(!is_confirm_yes("q"));

    let fp_plan = TxPlan {
        to_install: vec![
            PkgKey::new(
                BackendId::Flatpak,
                "flathub",
                PkgScope::System,
                "io.github.seadve.Kooha",
            ),
            PkgKey::new(
                BackendId::Flatpak,
                "flathub",
                PkgScope::User,
                "com.github.tchx84.Flatseal",
            ),
        ],
        ..TxPlan::default()
    };
    let fp_text = format_plan_summary_text(&fp_plan, true, false);
    assert!(
        fp_text.contains("flathub/io.github.seadve.Kooha (system)"),
        "got:\n{fp_text}"
    );
    assert!(
        fp_text.contains("flathub/com.github.tchx84.Flatseal (user)"),
        "got:\n{fp_text}"
    );
}

#[test]
fn parse_complete_args_skips_flag_values() {
    let args = vec![
        "--backend".to_owned(),
        "pacman".to_owned(),
        "install".to_owned(),
        "fire".to_owned(),
    ];
    let parsed = parse_complete_args(&args, true, true);
    assert_eq!(parsed.positionals, vec!["install", "fire"]);
    assert!(!parsed.aur_only);
    assert!(!parsed.flatpak_only);
    assert!(parsed.active_flag.is_none());

    let aur_args = vec![
        "--backend".to_owned(),
        "aur".to_owned(),
        "install".to_owned(),
    ];
    let aur_parsed = parse_complete_args(&aur_args, true, true);
    assert!(aur_parsed.aur_only);
    assert!(!aur_parsed.flatpak_only);

    let fp_args = vec!["install".to_owned(), "--backend=flatpak".to_owned()];
    let fp_parsed = parse_complete_args(&fp_args, true, true);
    assert!(fp_parsed.flatpak_only);
    assert!(!fp_parsed.aur_only);

    let flag_args = vec!["install".to_owned(), "--d".to_owned()];
    let flag_parsed = parse_complete_args(&flag_args, true, false);
    assert_eq!(flag_parsed.active_flag, Some(("install", "--d")));

    let trailing_dd = vec!["status".to_owned(), "--".to_owned()];
    let dd_parsed = parse_complete_args(&trailing_dd, true, true);
    assert_eq!(dd_parsed.active_flag, Some(("status", "--")));

    let mut buf = Vec::new();
    write_cli_complete(&[], None, &trailing_dd, true, true, &mut buf);
    let out = String::from_utf8(buf).expect("utf8");
    assert!(out.contains("--offline"), "got: {out}");
    assert!(out.contains("--updates"), "got: {out}");
    assert!(out.contains("--json"), "got: {out}");
}

#[test]
fn write_cli_complete_uses_lazy_aur_and_flatpak_caches_without_200_cap() {
    let dir = TempDir::new().expect("tempdir");
    let main_cache = dir.path().join("catalog-cachyos.rkyv");
    let aur_cache = dir.path().join(AUR_CATALOG_CACHE_FILE);
    let fp_cache = dir.path().join(FLATPAK_CATALOG_CACHE_FILE);

    let main_cat = CachedCatalog {
        stamps: vec![SourceStamp {
            path: "/var/lib/pacman/local".to_owned(),
            size_bytes: 1,
            mtime_secs: 1,
            mtime_nanos: 0,
            inode: 1,
        }],
        catalog: Catalog {
            distro_id: "cachyos".into(),
            packages: vec![
                Package {
                    key: PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "ripgrep"),
                    version: "14.0-1".into(),
                    installed_version: Some("14.0-1".into()),
                    desc: String::new().into(),
                    installed_size: None,
                    download_size: None,
                    installed: true,
                    explicit: true,
                    orphan: false,
                    foreign: false,
                    has_update: false,
                },
                Package {
                    key: PkgKey::new(BackendId::Aur, "aur", PkgScope::System, "local-aur"),
                    version: "1.0-1".into(),
                    installed_version: Some("1.0-1".into()),
                    desc: String::new().into(),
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
        },
    };
    write_catalog_atomic(&main_cache, &main_cat).unwrap();

    let aur_pkgs: Vec<Package> = (0..260)
        .map(|i| Package {
            key: PkgKey::new(
                BackendId::Aur,
                "aur",
                PkgScope::System,
                format!("aur-{i:03}"),
            ),
            version: "1.0-1".into(),
            installed_version: None,
            desc: String::new().into(),
            installed_size: None,
            download_size: None,
            installed: false,
            explicit: false,
            orphan: false,
            foreign: false,
            has_update: false,
        })
        .collect();
    write_catalog_atomic(
        &aur_cache,
        &CachedCatalog {
            stamps: Vec::new(),
            catalog: Catalog {
                distro_id: "aur".into(),
                packages: aur_pkgs,
                repo_counts: Vec::new(),
            },
        },
    )
    .unwrap();

    let fp_cat = CachedCatalog {
        stamps: Vec::new(),
        catalog: Catalog {
            distro_id: "flatpak".into(),
            packages: vec![Package {
                key: PkgKey::new(
                    BackendId::Flatpak,
                    "flathub",
                    PkgScope::System,
                    "org.mozilla.firefox",
                ),
                version: "162.0".into(),
                installed_version: None,
                desc: String::new().into(),
                installed_size: None,
                download_size: None,
                installed: false,
                explicit: false,
                orphan: false,
                foreign: false,
                has_update: false,
            }],
            repo_counts: Vec::new(),
        },
    };
    write_catalog_atomic(&fp_cache, &fp_cat).unwrap();

    let run = |raw: &[&str]| -> Vec<String> {
        let args: Vec<String> = raw.iter().map(|s| (*s).to_owned()).collect();
        let mut buf = Vec::new();
        write_cli_complete(&[], Some(&main_cache), &args, true, true, &mut buf);
        String::from_utf8(buf)
            .unwrap()
            .lines()
            .map(ToOwned::to_owned)
            .collect()
    };

    let aur_all = run(&["install", "--aur", ""]);
    assert_eq!(aur_all.len(), 261, "expected 260 cached + 1 installed AUR");
    assert!(aur_all.iter().any(|l| l == "aur-259"));
    assert!(aur_all.iter().any(|l| l == "local-aur"));

    let aur_prefixed = run(&["install", "aur/local-"]);
    assert_eq!(aur_prefixed, vec!["aur/local-aur"]);

    let fp_backend = run(&["install", "--backend", "flatpak", ""]);
    assert_eq!(fp_backend, vec!["org.mozilla.firefox"]);

    let fp_prefixed = run(&["install", "flatpak/org.moz"]);
    assert_eq!(fp_prefixed, vec!["flatpak/org.mozilla.firefox"]);

    let all = run(&["install", "--all", ""]);
    assert_eq!(all.len(), 263);

    // `remove --aur` stays strictly installed-only.
    let rm_aur = run(&["remove", "--aur", ""]);
    assert_eq!(rm_aur, vec!["local-aur"]);

    // `remove` includes installed Flatpak & Snap packages from `installed-extras.rkyv`
    // without requiring `--all`, with no 200-item cap, and matches Flatpak display name / segments.
    let extras_cache = dir.path().join(INSTALLED_EXTRAS_CACHE_FILE);
    write_catalog_atomic(
        &extras_cache,
        &CachedCatalog {
            stamps: Vec::new(),
            catalog: Catalog {
                distro_id: "extras".into(),
                packages: vec![
                    Package {
                        key: PkgKey::new(
                            BackendId::Flatpak,
                            "flathub",
                            PkgScope::System,
                            "org.nickvision.tubeconverter",
                        ),
                        version: "2026.5.0".into(),
                        installed_version: Some("2026.5.0".into()),
                        desc: "Parabolic - Download web video and audio".into(),
                        installed_size: None,
                        download_size: None,
                        installed: true,
                        explicit: true,
                        orphan: false,
                        foreign: false,
                        has_update: false,
                    },
                    Package {
                        key: PkgKey::new(BackendId::Snap, "snap", PkgScope::System, "vlc"),
                        version: "3.0.20".into(),
                        installed_version: Some("3.0.20".into()),
                        desc: String::new().into(),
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
            },
        },
    )
    .unwrap();

    let rm_all = run(&["remove", ""]);
    assert!(rm_all.iter().any(|l| l == "ripgrep"));
    assert!(rm_all.iter().any(|l| l == "local-aur"));
    assert!(
        rm_all
            .iter()
            .any(|l| l == "flatpak/org.nickvision.tubeconverter"),
        "got: {rm_all:?}"
    );
    assert!(rm_all.iter().any(|l| l == "snap/vlc"), "got: {rm_all:?}");

    assert_eq!(
        run(&["remove", "para"]),
        vec!["flatpak/org.nickvision.tubeconverter"]
    );
    assert_eq!(
        run(&["remove", "tube"]),
        vec!["flatpak/org.nickvision.tubeconverter"]
    );
    assert_eq!(
        run(&["remove", "--backend", "flatpak", ""]),
        vec!["org.nickvision.tubeconverter"]
    );
    assert_eq!(
        run(&["--describe", "remove", "para"]),
        vec!["flatpak/org.nickvision.tubeconverter\tParabolic"]
    );
    let fp_flag = run(&["--describe", "install", "--flatpak", ""]);
    assert!(
        fp_flag.iter().any(|l| l.starts_with("org.mozilla.firefox")),
        "expected --flatpak install completion, got: {fp_flag:?}"
    );
}

#[test]
fn completion_matches_display_names_ambiguously_and_snap_summaries() {
    let dir = tempfile::tempdir().unwrap();
    let main_cache = dir.path().join("catalog.rkyv");
    let fp_cache = dir.path().join(FLATPAK_CATALOG_CACHE_FILE);
    let extras_cache = dir.path().join(INSTALLED_EXTRAS_CACHE_FILE);

    write_catalog_atomic(
        &main_cache,
        &CachedCatalog {
            stamps: Vec::new(),
            catalog: Catalog {
                distro_id: "cachyos".into(),
                packages: Vec::new(),
                repo_counts: Vec::new(),
            },
        },
    )
    .unwrap();
    write_catalog_atomic(
        &fp_cache,
        &CachedCatalog {
            stamps: Vec::new(),
            catalog: Catalog {
                distro_id: "flatpak".into(),
                packages: vec![
                    Package {
                        key: PkgKey::new(
                            BackendId::Flatpak,
                            "flathub",
                            PkgScope::System,
                            "dev.edfloreshz.CosmicTweaks",
                        ),
                        version: "0.2.7".into(),
                        installed_version: None,
                        desc: "Tweaks - Beyond the limits of your desktop".into(),
                        installed_size: None,
                        download_size: None,
                        installed: false,
                        explicit: false,
                        orphan: false,
                        foreign: false,
                        has_update: false,
                    },
                    Package {
                        key: PkgKey::new(
                            BackendId::Flatpak,
                            "flathub",
                            PkgScope::System,
                            "org.gnome.tweaks",
                        ),
                        version: "46.0".into(),
                        installed_version: None,
                        desc: "Tweaks - Tweak advanced GNOME settings".into(),
                        installed_size: None,
                        download_size: None,
                        installed: false,
                        explicit: false,
                        orphan: false,
                        foreign: false,
                        has_update: false,
                    },
                    Package {
                        key: PkgKey::new(
                            BackendId::Flatpak,
                            "flathub",
                            PkgScope::User,
                            "com.github.wwmm.easyeffects",
                        ),
                        version: "8.3.3".into(),
                        installed_version: None,
                        desc: "Easy Effects - Simple audio effects".into(),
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
            },
        },
    )
    .unwrap();
    write_catalog_atomic(
        &extras_cache,
        &CachedCatalog {
            stamps: Vec::new(),
            catalog: Catalog {
                distro_id: "extras".into(),
                packages: vec![Package {
                    key: PkgKey::new(BackendId::Snap, "snap", PkgScope::System, "vlc"),
                    version: "3.0.20".into(),
                    installed_version: Some("3.0.20".into()),
                    desc: "Media player and streamer".into(),
                    installed_size: None,
                    download_size: None,
                    installed: true,
                    explicit: true,
                    orphan: false,
                    foreign: false,
                    has_update: false,
                }],
                repo_counts: Vec::new(),
            },
        },
    )
    .unwrap();

    let run = |args: &[&str]| -> Vec<String> {
        let mut buf = Vec::new();
        let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        write_cli_complete(&[], Some(&main_cache), &owned, true, true, &mut buf);
        String::from_utf8(buf)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    };

    // Ambiguous display name "Tweaks" must keep BOTH canonical IDs distinct.
    assert_eq!(
        run(&["--describe", "install", "--flatpak", "tweaks"]),
        vec![
            "dev.edfloreshz.CosmicTweaks\tTweaks",
            "org.gnome.tweaks\tTweaks",
        ]
    );
    // Word inside display name matches on install --flatpak and --all.
    assert_eq!(
        run(&["--describe", "install", "--flatpak", "effects"]),
        vec!["com.github.wwmm.easyeffects\tEasy Effects"]
    );
    assert_eq!(
        run(&["--describe", "install", "--all", "effects"]),
        vec!["com.github.wwmm.easyeffects\tEasy Effects"]
    );
    // Snap matches slug AND summary words and emits its summary.
    assert_eq!(
        run(&["--describe", "remove", "streamer"]),
        vec!["snap/vlc\tMedia player and streamer"]
    );
    assert_eq!(
        run(&["--describe", "remove", "vlc"]),
        vec!["snap/vlc\tMedia player and streamer"]
    );
    // `--with-summary` hides reverse-DNS for unique names and disambiguates ONLY collisions.
    assert_eq!(
        run(&["--describe", "--with-summary", "install", "--flatpak", ""]),
        vec![
            "dev.edfloreshz.CosmicTweaks\tTweaks (edfloreshz)\tBeyond the limits of your desktop\tCosmicTweaks",
            "org.gnome.tweaks\tTweaks (gnome)\tTweak advanced GNOME settings\ttweaks",
            "com.github.wwmm.easyeffects\tEasy Effects\tSimple audio effects\teasyeffects",
        ]
    );
    // Summary-word search works cleanly (`audio` -> Easy Effects).
    assert_eq!(
        run(&[
            "--describe",
            "--with-summary",
            "install",
            "--flatpak",
            "audio"
        ]),
        vec!["com.github.wwmm.easyeffects\tEasy Effects\tSimple audio effects\teasyeffects"]
    );
}

#[test]
fn pacman_retrieval_hint_detects_404_and_stale_mirror() {
    let screenshot_tail = vec![
        "error: failed retrieving file 'zen-browser-bin-1.27.1b-1-x86_64.pkg.tar.zst.sig' from mirror6.krfoss.org : The requested URL returned error: 404".to_owned(),
        "warning: failed to retrieve some files".to_owned(),
        "error: failed to commit transaction (failed to retrieve some files)".to_owned(),
        "Errors occurred, no packages were upgraded.".to_owned(),
    ];
    let hint = pacman_retrieval_hint(&screenshot_tail).expect("404 retrieval failure should hint");
    assert!(hint.contains("rig update"));
    assert!(hint.contains("full -Syu"));
    assert!(!hint.contains("pacman -Sy "));

    let only_404_pair = vec![
        "error: failed retrieving file 'foo.pkg.tar.zst.sig' from m : The requested URL returned error: 404".to_owned(),
    ];
    assert!(pacman_retrieval_hint(&only_404_pair).is_some());

    let unrelated = vec![
        "error: failed to commit transaction (conflicting files)".to_owned(),
        "Errors occurred, no packages were upgraded.".to_owned(),
    ];
    assert_eq!(pacman_retrieval_hint(&unrelated), None);
}

#[test]
fn build_mixed_pty_script_quotes_safely_and_scrubs_askpass_before_aur() {
    let cmds = vec![
        CommandSpec {
            program: "/usr/bin/pacman".to_owned(),
            args: vec![
                "--noconfirm".to_owned(),
                "-S".to_owned(),
                "--needed".to_owned(),
                "--".to_owned(),
                "extra/foo'$(id)`bar`".to_owned(),
            ],
            env: Vec::new(),
            needs_root: true,
        },
        CommandSpec {
            program: "/usr/bin/paru".to_owned(),
            args: vec!["-S".to_owned(), "--".to_owned(), "aur/opera".to_owned()],
            env: vec![
                ("SUDO_ASKPASS".to_owned(), "/tmp/evil".to_owned()),
                ("CUSTOM_OK".to_owned(), "1".to_owned()),
            ],
            needs_root: false,
        },
    ];
    let mut cfg = Config::default();
    cfg.general.privilege_escalator = rig_core::EscalatorMode::Sudo;
    let script = build_mixed_pty_script(&cmds, &cfg, None, false, (100, 30)).expect("script");
    assert!(script.starts_with("#!/bin/sh\n"));
    assert!(script.contains("'extra/foo'\\''$(id)`bar`'"));
    assert!(script.contains(" || exit $?\n"));
    assert!(script.contains("exec env -u SUDO_ASKPASS "));
    assert!(!script.contains("/tmp/evil"));
    assert!(script.contains("'CUSTOM_OK=1'"));

    let status = std::process::Command::new("/bin/sh")
        .arg("-n")
        .arg("-c")
        .arg(&script)
        .status()
        .expect("sh -n");
    assert!(status.success(), "generated script failed sh -n:\n{script}");
    assert!(!script.contains("sudo -n -v"));

    // Opt-in sudo_loop keeps ticket alive non-interactively and cleans up via trap.
    cfg.general.sudo_loop = true;
    let loop_script =
        build_mixed_pty_script(&cmds, &cfg, None, false, (100, 30)).expect("loop script");
    assert!(loop_script.contains("sudo -n -v 2>/dev/null || exit 0"));
    assert!(loop_script.contains("trap 'kill $_rig_sudo_loop"));
    assert!(loop_script.contains("\n_rig_rc=$?\nexit $_rig_rc\n"));
    assert!(!loop_script.contains("\nexec env -u SUDO_ASKPASS"));
    assert!(!loop_script.contains("RIG_SUDO_PASS"));
    let status = std::process::Command::new("/bin/sh")
        .arg("-n")
        .arg("-c")
        .arg(&loop_script)
        .status()
        .expect("sh -n loop");
    assert!(status.success(), "loop script failed sh -n:\n{loop_script}");
}

#[test]
fn lookup_aur_cached_reads_rkyv_cache_without_network() {
    let dir = TempDir::new().expect("tempdir");
    let main_cache = dir.path().join("catalog-cachyos.rkyv");
    let aur_cache = dir.path().join(AUR_CATALOG_CACHE_FILE);
    write_catalog_atomic(
        &aur_cache,
        &CachedCatalog {
            stamps: Vec::new(),
            catalog: Catalog {
                distro_id: "aur".into(),
                packages: vec![Package {
                    key: PkgKey::new(BackendId::Aur, "aur", PkgScope::System, "opera"),
                    version: "115.0-1".into(),
                    installed_version: None,
                    desc: "Fast and secure web browser".into(),
                    installed_size: None,
                    download_size: None,
                    installed: false,
                    explicit: false,
                    orphan: false,
                    foreign: false,
                    has_update: false,
                }],
                repo_counts: Vec::new(),
            },
        },
    )
    .expect("write aur cache");

    let hit = lookup_aur_cached(Some(&main_cache), "opera").expect("cache hit");
    assert_eq!(hit.name, "opera");
    assert_eq!(hit.version, "115.0-1");
    assert_eq!(hit.desc, "Fast and secure web browser");
    assert!(!hit.installed);
    assert!(lookup_aur_cached(Some(&main_cache), "missing-pkg").is_none());
}

#[test]
fn classify_target_route_handles_prefixes_reverse_dns_and_rejects_versions() {
    assert_eq!(
        classify_target_route("aur/paru", true),
        TargetRoute::Aur("paru")
    );
    assert_eq!(
        classify_target_route("flatpak/com.github.tchx84.Flatseal", false),
        TargetRoute::Flatpak("com.github.tchx84.Flatseal")
    );
    assert_eq!(
        classify_target_route("snap/vlc", false),
        TargetRoute::Snap("vlc")
    );
    assert_eq!(
        classify_target_route("org.nickvision.tubeconverter", true),
        TargetRoute::ReverseDnsFlatpak("org.nickvision.tubeconverter")
    );
    assert_eq!(
        classify_target_route("org.nickvision.tubeconverter", false),
        TargetRoute::Default("org.nickvision.tubeconverter")
    );
    assert_eq!(
        classify_target_route("ai.lmstudio.lm-studio", true),
        TargetRoute::ReverseDnsFlatpak("ai.lmstudio.lm-studio")
    );
    assert_eq!(
        classify_target_route("net.pcsx2.PCSX2", true),
        TargetRoute::ReverseDnsFlatpak("net.pcsx2.PCSX2")
    );
    assert_eq!(
        classify_target_route("aur/", true),
        TargetRoute::EmptyPrefix("aur")
    );
    assert_eq!(
        classify_target_route("flatpak/", true),
        TargetRoute::EmptyPrefix("flatpak")
    );
    assert_eq!(
        classify_target_route("snap/", true),
        TargetRoute::EmptyPrefix("snap")
    );
    for plain in [
        "libstdc++.so.6",
        "libfoo.so.6",
        "gcc-14.2.1",
        "foo.1.2",
        "ripgrep",
        "cachyos-v3/ripgrep",
        "org.bad app",
    ] {
        assert_eq!(
            classify_target_route(plain, true),
            TargetRoute::Default(plain),
            "unexpected route for {plain:?}"
        );
    }
}

#[test]
fn semantic_routing_error_messages_are_honest_and_actionable() {
    assert_eq!(
        empty_prefix_error("flatpak", "info"),
        "missing Flatpak app ID after 'flatpak/' (example: rig info flatpak/com.github.tchx84.Flatseal)"
    );
    assert_eq!(
        empty_prefix_error("aur", "files"),
        "missing package name after 'aur/' (example: rig files aur/paru)"
    );
    assert_eq!(
        empty_prefix_error("snap", "remove"),
        "missing Snap package name after 'snap/' (example: rig remove snap/vlc)"
    );

    assert_eq!(
        format_not_found_error("foo", &["official repos"], false),
        "Package 'foo' was not found in official repos."
    );
    assert_eq!(
        format_not_found_error("foo", &["official repos", "AUR"], false),
        "Package 'foo' was not found in official repos or AUR."
    );
    assert_eq!(
        format_not_found_error("foo", &["official repos", "AUR", "Flatpak"], false),
        "Package 'foo' was not found in official repos, AUR, or Flatpak."
    );
    assert_eq!(
        format_not_found_error("com.example.App", &["official repos"], true),
        "Package 'com.example.App' was not found in official repos. It looks like a Flatpak app ID, but Flatpak is not installed — run 'rig setup' to install it."
    );

    // Not-found classification across pacman, apt-cache, dnf, zypper.
    assert!(is_pkg_not_found_msg("error: package 'foo' was not found"));
    assert!(is_pkg_not_found_msg(
        "backend command failed: /usr/bin/apt-cache [\"show\"] exited with 100: E: No packages found"
    ));
    assert!(is_pkg_not_found_msg("No match for argument: foo"));
    assert!(is_pkg_not_found_msg("No matching items found."));
    assert!(!is_pkg_not_found_msg(
        "network error: could not resolve host"
    ));

    // Fail-fast remove target validation.
    assert_eq!(
        validate_remove_all_targets(&["flatpak/com.example.App".to_owned()], true, false),
        Ok(false)
    );
    assert_eq!(
        validate_remove_all_targets(
            &["flatpak/com.example.App".to_owned(), "bash".to_owned()],
            true,
            false
        ),
        Ok(true)
    );
    assert!(
        validate_remove_all_targets(
            &["flatpak/com.example.App".to_owned(), "bash".to_owned()],
            false,
            false
        )
        .unwrap_err()
        .contains("Flatpak is not installed")
    );
    assert_eq!(
        validate_remove_all_targets(&["snap/vlc".to_owned()], true, true),
        Ok(false)
    );
    assert!(
        validate_remove_all_targets(&["snap/vlc".to_owned()], true, false)
            .unwrap_err()
            .contains("Snap is not installed")
    );
    assert!(
        validate_remove_all_targets(&["flatpak/".to_owned()], true, true)
            .unwrap_err()
            .contains("missing Flatpak app ID")
    );
}

fn write_mock_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, body).expect("write mock script");
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).expect("chmod mock");
    p
}

#[test]
fn host_backends_probe_filters_and_is_arch_host_cover_all_families() {
    let tmp = TempDir::new().unwrap();
    let arch_os = tmp.path().join("os-arch");
    std::fs::write(&arch_os, "ID=cachyos\nID_LIKE=arch\n").unwrap();
    assert!(is_arch_host(&arch_os));

    let deb_os = tmp.path().join("os-deb");
    std::fs::write(&deb_os, "ID=debian\n").unwrap();
    // On hosts with /usr/bin/pacman, is_arch_host checks both os-release and pacman binary.
    let expected_arch = Path::new("/usr/bin/pacman").is_file();
    assert_eq!(is_arch_host(&deb_os), expected_arch);

    for filter in [
        "pacman", "arch", "aur", "apt", "dnf", "dnf5", "dnf4", "zypper", "apk", "flatpak", "snap",
        "snapd", "bogus",
    ] {
        let hb = HostBackends::probe(&arch_os, AurHelperMode::Auto, Some(filter));
        let reg = hb.to_registry();
        match filter {
            "pacman" | "arch" => {
                assert!(hb.arch.is_some());
                assert!(!hb.aur_scoped);
                assert_eq!(hb.primary_backend_id(), Some(BackendId::Arch));
                assert!(!reg.list().is_empty());
            }
            "aur" => {
                assert!(hb.arch.is_some());
                assert!(hb.aur_scoped);
                assert_eq!(hb.primary_backend_id(), Some(BackendId::Arch));
            }
            "bogus" => {
                assert!(hb.primary_backend().is_none());
                assert!(hb.primary_backend_id().is_none());
                assert!(hb.primary_source_stamps().is_empty());
                assert!(reg.list().is_empty());
            }
            _ => {
                // Other backends may or may not exist on the host, but probing must never panic
                // and must never accidentally include Arch when scoped elsewhere.
                assert!(hb.arch.is_none());
                assert!(!hb.aur_scoped);
            }
        }
    }

    // Exercise primary_source_stamps/to_registry/primary_backend_id across synthetic non-Arch backends.
    let apk_b = HostBackends {
        arch: None,
        aur: None,
        apt: None,
        dnf: None,
        zypper: None,
        apk: Some(Arc::new(ApkBackend::new(rig_backends::ApkBackendConfig {
            apk_bin: tmp.path().join("apk"),
            lock_path: tmp.path().join("lock"),
            extra_protected: Vec::new(),
        }))),
        flatpak: None,
        snap: None,
        aur_scoped: false,
    };
    assert_eq!(apk_b.primary_backend_id(), Some(BackendId::Apk));
    assert_eq!(apk_b.to_registry().list().len(), 1);
    let _ = apk_b.primary_source_stamps();
}

#[test]
fn resolve_pkg_keys_protected_targets_evaluate_lock_and_progress_snapshot() {
    let cat = Catalog {
        distro_id: "arch".into(),
        packages: vec![
            Package {
                key: PkgKey::new(BackendId::Arch, "core", PkgScope::System, "pacman"),
                version: "7.0-1".into(),
                installed_version: Some("7.0-1".into()),
                desc: "pkg manager".into(),
                installed_size: None,
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: false,
            },
            Package {
                key: PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "ripgrep"),
                version: "14.1-1".into(),
                installed_version: Some("14.1-1".into()),
                desc: "fast grep".into(),
                installed_size: None,
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: false,
            },
            Package {
                key: PkgKey::new(BackendId::Arch, "core", PkgScope::System, "dup"),
                version: "1.0-1".into(),
                installed_version: None,
                desc: "uninstalled".into(),
                installed_size: None,
                download_size: None,
                installed: false,
                explicit: false,
                orphan: false,
                foreign: false,
                has_update: false,
            },
            Package {
                key: PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "dup"),
                version: "2.0-1".into(),
                installed_version: Some("2.0-1".into()),
                desc: "installed".into(),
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

    let pref_inst = resolve_pkg_keys(&cat, &["dup".to_owned()], true, BackendId::Arch);
    assert_eq!(pref_inst[0].repo, "extra");
    let pref_first = resolve_pkg_keys(&cat, &["dup".to_owned()], false, BackendId::Arch);
    assert_eq!(pref_first[0].repo, "core");

    let by_repo = resolve_pkg_keys(&cat, &["EXTRA/ripgrep".to_owned()], false, BackendId::Arch);
    assert_eq!(by_repo[0].backend, BackendId::Arch);
    assert_eq!(by_repo[0].repo, "extra");

    let aur_key = resolve_pkg_keys(&cat, &["aur/paru".to_owned()], false, BackendId::Arch);
    assert_eq!(aur_key[0].backend, BackendId::Aur);
    let apt_key = resolve_pkg_keys(&cat, &["apt/bash".to_owned()], false, BackendId::Arch);
    assert_eq!(apt_key[0].backend, BackendId::Apt);
    let dnf_key = resolve_pkg_keys(&cat, &["dnf5/bash".to_owned()], false, BackendId::Arch);
    assert_eq!(dnf_key[0].backend, BackendId::Dnf);
    let fallback_aur = resolve_pkg_keys(&cat, &["ghost".to_owned()], false, BackendId::Aur);
    assert_eq!(fallback_aur[0].repo, "aur");
    let fallback_arch = resolve_pkg_keys(&cat, &["ghost".to_owned()], false, BackendId::Arch);
    assert_eq!(fallback_arch[0].repo, "");

    // evaluate_lock across all variants.
    assert_eq!(evaluate_lock(&LockStatus::Unlocked), LockDecision::Clear);
    assert!(matches!(
        evaluate_lock(&LockStatus::Locked {
            path: "/tmp/l".into(),
            holder_pid: Some(12),
            holder_cmd: Some("pacman".into()),
            possibly_stale: false,
        }),
        LockDecision::Block(msg) if msg.contains("pid 12 (pacman)")
    ));
    assert!(matches!(
        evaluate_lock(&LockStatus::Locked {
            path: "/tmp/l".into(),
            holder_pid: Some(99),
            holder_cmd: None,
            possibly_stale: false,
        }),
        LockDecision::Block(msg) if msg.contains("pid 99")
    ));
    assert!(matches!(
        evaluate_lock(&LockStatus::Locked {
            path: "/tmp/l".into(),
            holder_pid: None,
            holder_cmd: None,
            possibly_stale: true,
        }),
        LockDecision::Block(msg) if msg.contains("possibly stale")
    ));
    assert!(matches!(
        evaluate_lock(&LockStatus::Locked {
            path: "/tmp/l".into(),
            holder_pid: None,
            holder_cmd: None,
            possibly_stale: false,
        }),
        LockDecision::Block(msg) if msg.contains("active database lock")
    ));

    // protected_targets_for_plan catches protected package names.
    let arch = ArchBackend::default();
    let plan = TxPlan {
        to_remove: vec![
            PkgKey::new(BackendId::Arch, "core", PkgScope::System, "pacman"),
            PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "ripgrep"),
        ],
        ..TxPlan::default()
    };
    let prot = protected_targets_for_plan(&arch, &cat, &plan);
    assert_eq!(prot.len(), 1);
    assert_eq!(prot[0].name, "pacman");

    // observe_snapshot_progress feeds VT cells cleanly.
    let mut snap = TermSnapshot::empty(60, 4);
    for (i, ch) in "(1/2) installing foo [##########] 50%".chars().enumerate() {
        snap.cells[i].ch = ch;
    }
    let mut ext = rig_backends::PacmanProgressExtractor::default();
    let mut st = ProgressState::new(Some(2));
    observe_snapshot_progress(&snap, &mut ext, &mut st);
    assert!(st.last_observation.is_some());

    // print_pkg_detail handles populated fields and optional deps cleanly.
    let detail = rig_core::PkgDetail {
        description: Some("Fast grep".into()),
        maintainer: Some("Maintainer".into()),
        license: Some("MIT".into()),
        url: Some("https://example.org".into()),
        architecture: Some("x86_64".into()),
        build_date: Some("2026-01-01".into()),
        install_date: Some("2026-01-02".into()),
        install_reason: Some("Explicit".into()),
        validated_by: Some("Signature".into()),
        groups: vec!["tools".into()],
        provides: vec!["rg".into()],
        depends: vec!["pcre2".into()],
        optional_deps: vec!["git: vcs support".into(), "plain-opt".into()],
        required_by: vec!["dev".into()],
        conflicts: vec!["old-rg".into()],
        replaces: vec!["rg-old".into()],
        installed_size: Some(rig_core::ByteSize(4096)),
        download_size: Some(rig_core::ByteSize(1024)),
    };
    print_pkg_detail(
        &PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "ripgrep"),
        detail,
    );
    print_pkg_detail(
        &PkgKey::new(BackendId::Arch, "", PkgScope::System, "minimal"),
        rig_core::PkgDetail::default(),
    );
}

#[tokio::test]
async fn load_sync_search_list_info_and_extras_cache_work_with_mock_apk() {
    let tmp = TempDir::new().unwrap();
    let apk_bin = write_mock_script(
        tmp.path(),
        "apk",
        r#"#!/bin/sh
case "$1" in
  list)
    for a in "$@"; do
      case "$a" in
        --installed)
          echo "busybox-1.36.1-r0 x86_64 {busybox} (GPL-2.0) [installed]"
          exit 0
          ;;
        --available)
          echo "busybox-1.36.1-r0 x86_64 {busybox} (GPL-2.0)"
          echo "ripgrep-14.1.0-r0 x86_64 {ripgrep} (MIT)"
          exit 0
          ;;
        --upgradable)
          echo "busybox-1.36.1-r1 x86_64 {busybox} (GPL-2.0) [upgradable from: busybox-1.36.1-r0]"
          exit 0
          ;;
      esac
    done
    exit 0
    ;;
  search)
    exit 0
    ;;
  info)
    for a in "$@"; do
      if [ "$a" = "missing-pkg" ]; then
        exit 1
      fi
      if [ "$a" = "com.example.App" ]; then
        exit 1
      fi
    done
    cat <<'EOF'
ripgrep-14.1.0-r0 description:
Line-oriented search tool

ripgrep-14.1.0-r0 webpage:
https://github.com/BurntSushi/ripgrep

ripgrep-14.1.0-r0 installed size:
4 MiB
EOF
    exit 0
    ;;
  *)
    exit 1
    ;;
esac
"#,
    );
    let backend = ApkBackend::new(rig_backends::ApkBackendConfig {
        apk_bin,
        lock_path: tmp.path().join("apk.lock"),
        extra_protected: Vec::new(),
    });
    let stamps = vec![SourceStamp {
        path: tmp.path().join("apk").display().to_string(),
        size_bytes: 100,
        mtime_secs: 1_700_000_000,
        mtime_nanos: 0,
        inode: 1,
    }];
    let cache_file = tmp.path().join("catalog-alpine.rkyv");
    let cancel = CancellationToken::new();

    // Cold cache syncs and writes rkyv; second call hits warm cache.
    assert!(try_load_warm_catalog(&stamps, Some(&cache_file)).is_none());
    let synced = load_or_sync_catalog(
        &backend,
        stamps.clone(),
        Some(&cache_file),
        "alpine",
        &cancel,
    )
    .await
    .expect("sync apk");
    assert!(synced.packages.iter().any(|p| p.key.name == "ripgrep"));
    assert!(cache_file.is_file());
    let warm = try_load_warm_catalog(&stamps, Some(&cache_file)).expect("warm cache hit");
    assert_eq!(warm.packages.len(), synced.packages.len());

    // Corrupt cache triggers miss cleanly.
    let bad_cache = tmp.path().join("bad.rkyv");
    std::fs::write(&bad_cache, b"corrupt-bytes").unwrap();
    assert!(try_load_warm_catalog(&stamps, Some(&bad_cache)).is_none());

    // write_installed_extras_cache writes installed-extras.rkyv alongside cache_file.
    write_installed_extras_cache(Some(&cache_file), synced.packages.clone());
    assert!(tmp.path().join(INSTALLED_EXTRAS_CACHE_FILE).is_file());
    write_installed_extras_cache(None, Vec::new());

    // run_cli_search, run_cli_list (with all filters), and run_cli_info (hit + miss + flatpak hint).
    run_cli_search(
        &backend,
        stamps.clone(),
        Some(&cache_file),
        "alpine",
        SearchConfig::default(),
        "ripgrep",
    )
    .await
    .expect("cli search");

    run_cli_list(
        &backend,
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
    .expect("cli list installed");

    run_cli_list(
        &backend,
        stamps.clone(),
        Some(&cache_file),
        "alpine",
        CliListOpts {
            installed: false,
            updates: true,
            orphans: false,
            explicit: true,
            foreign: true,
        },
    )
    .await
    .expect("cli list filtered");

    run_cli_info(
        &backend,
        None,
        false,
        stamps.clone(),
        Some(&cache_file),
        "alpine",
        "ripgrep",
    )
    .await
    .expect("cli info ripgrep");

    let miss = run_cli_info(
        &backend,
        None,
        false,
        stamps.clone(),
        Some(&cache_file),
        "alpine",
        "missing-pkg",
    )
    .await;
    assert!(miss.is_err());

    let fp_miss = run_cli_info(
        &backend,
        None,
        false,
        stamps,
        Some(&cache_file),
        "alpine",
        "com.example.App",
    )
    .await;
    assert!(fp_miss.is_err());
}
