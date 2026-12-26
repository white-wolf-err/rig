use super::*;

pub(super) fn spawn_plan(services: &mut LoopServices, req: TxRequest, catalog: Arc<Catalog>) {
    let Some(primary) = services.primary.clone() else {
        let _ = services
            .msg_tx
            .try_send(Msg::TxPlanFailed("No backend available".to_owned()));
        return;
    };
    match evaluate_lock(&primary.check_locks()) {
        LockDecision::Clear => {}
        LockDecision::Warn(msg) => {
            let _ = services.msg_tx.try_send(Msg::StatusNotice(msg));
        }
        LockDecision::Block(lock_msg) => {
            let _ = services.msg_tx.try_send(Msg::TxPlanFailed(lock_msg));
            return;
        }
    }

    if let Some(prev) = services.plan_cancel.take() {
        prev.cancel();
    }
    let cancel = CancellationToken::new();
    services.plan_cancel = Some(cancel.clone());
    let plan_gen = services
        .latest_plan_gen
        .fetch_add(1, Ordering::AcqRel)
        .saturating_add(1);
    let latest_plan_gen = Arc::clone(&services.latest_plan_gen);

    let arch = services.backends.arch.clone();
    let flatpak = services.backends.flatpak.clone();
    let snap = services.backends.snap.clone();
    let has_aur = req.install.iter().any(|k| k.backend == BackendId::Aur);
    let has_flatpak = req
        .install
        .iter()
        .chain(req.remove.iter())
        .any(|k| k.backend == BackendId::Flatpak);
    let has_snap = req
        .install
        .iter()
        .chain(req.remove.iter())
        .any(|k| k.backend == BackendId::Snap);
    let tx = services.msg_tx.clone();

    tokio::spawn(async move {
        let remote_updates = if req.upgrade {
            if let Some(arch) = &arch {
                let ctx = QueryContext::new();
                arch.query_remote_updates(&ctx, &cancel).await.ok()
            } else {
                None
            }
        } else {
            None
        };

        let result = if has_aur || has_flatpak || has_snap {
            let native_req = TxRequest {
                install: req
                    .install
                    .iter()
                    .filter(|k| {
                        k.backend != BackendId::Aur
                            && k.backend != BackendId::Flatpak
                            && k.backend != BackendId::Snap
                    })
                    .cloned()
                    .collect(),
                remove: req
                    .remove
                    .iter()
                    .filter(|k| k.backend != BackendId::Flatpak && k.backend != BackendId::Snap)
                    .cloned()
                    .collect(),
                upgrade: req.upgrade,
            };
            let mut p = if !native_req.install.is_empty()
                || !native_req.remove.is_empty()
                || native_req.upgrade
            {
                match primary.plan_tx(&native_req, &cancel).await {
                    Ok(p) => p,
                    Err(err) => {
                        if !cancel.is_cancelled()
                            && latest_plan_gen.load(Ordering::Acquire) == plan_gen
                        {
                            let _ = tx.send(Msg::TxPlanFailed(err.to_string())).await;
                        }
                        return;
                    }
                }
            } else {
                TxPlan::default()
            };
            if has_aur {
                for aur_key in req.install.iter().filter(|k| k.backend == BackendId::Aur) {
                    p.explicit_targets.push(aur_key.clone());
                    p.to_install.push(aur_key.clone());
                }
                p.warnings.push(
                    "AUR packages are built as your user via paru/yay; final installation via pacman -U is system-wide."
                        .to_owned(),
                );
            }
            if has_flatpak && let Some(fp) = &flatpak {
                let fp_req = TxRequest {
                    install: req
                        .install
                        .iter()
                        .filter(|k| k.backend == BackendId::Flatpak)
                        .cloned()
                        .collect(),
                    remove: req
                        .remove
                        .iter()
                        .filter(|k| k.backend == BackendId::Flatpak)
                        .cloned()
                        .collect(),
                    upgrade: false,
                };
                match fp.plan_tx(&fp_req, &cancel).await {
                    Ok(fp_plan) => {
                        p.explicit_targets.extend(fp_plan.explicit_targets);
                        p.to_install.extend(fp_plan.to_install);
                        p.to_remove.extend(fp_plan.to_remove);
                        p.conflicts.extend(fp_plan.conflicts);
                        p.warnings.extend(fp_plan.warnings);
                    }
                    Err(err) => p.conflicts.push(err.to_string()),
                }
            }
            if has_snap && let Some(s) = &snap {
                let snap_req = TxRequest {
                    install: req
                        .install
                        .iter()
                        .filter(|k| k.backend == BackendId::Snap)
                        .cloned()
                        .collect(),
                    remove: req
                        .remove
                        .iter()
                        .filter(|k| k.backend == BackendId::Snap)
                        .cloned()
                        .collect(),
                    upgrade: false,
                };
                match s.plan_tx(&snap_req, &cancel).await {
                    Ok(snap_plan) => {
                        p.explicit_targets.extend(snap_plan.explicit_targets);
                        p.to_install.extend(snap_plan.to_install);
                        p.to_remove.extend(snap_plan.to_remove);
                        p.conflicts.extend(snap_plan.conflicts);
                        p.warnings.extend(snap_plan.warnings);
                    }
                    Err(err) => p.conflicts.push(err.to_string()),
                }
            }
            Ok(p)
        } else {
            primary.plan_tx(&req, &cancel).await
        };

        if cancel.is_cancelled() || latest_plan_gen.load(Ordering::Acquire) != plan_gen {
            return;
        }

        match result {
            Ok(mut plan) => {
                if let Some(updates) = remote_updates
                    && plan.to_upgrade.is_empty()
                {
                    plan.to_upgrade = resolve_canonical_update_keys(&catalog, updates.keys());
                }
                let protected_targets =
                    protected_targets_for_plan(primary.as_ref(), &catalog, &plan);
                let _ = tx
                    .send(Msg::TxPlanReady {
                        request: req,
                        plan,
                        protected_targets,
                    })
                    .await;
            }
            Err(err) => {
                let _ = tx.send(Msg::TxPlanFailed(err.to_string())).await;
            }
        }
    });
}

pub(super) fn build_steps_for_plan(
    backends: &HostBackends,
    primary: &dyn Backend,
    plan: &TxPlan,
    pm_interactive: bool,
    pty_interactive: bool,
    no_color: bool,
) -> Result<Vec<PendingStep>, String> {
    let has_aur = plan
        .to_install
        .iter()
        .chain(plan.to_upgrade.iter())
        .any(|k| k.backend == BackendId::Aur);
    let has_flatpak = plan
        .to_install
        .iter()
        .chain(plan.to_upgrade.iter())
        .chain(plan.to_remove.iter())
        .any(|k| k.backend == BackendId::Flatpak);
    let has_snap = plan
        .to_install
        .iter()
        .chain(plan.to_upgrade.iter())
        .chain(plan.to_remove.iter())
        .any(|k| k.backend == BackendId::Snap);
    let opts = ExecOpts {
        interactive: pm_interactive,
        no_color,
    };

    if has_aur || has_flatpak || has_snap {
        let mut steps = Vec::new();
        let native_plan = TxPlan {
            explicit_targets: plan
                .explicit_targets
                .iter()
                .filter(|k| {
                    k.backend != BackendId::Aur
                        && k.backend != BackendId::Flatpak
                        && k.backend != BackendId::Snap
                })
                .cloned()
                .collect(),
            to_install: plan
                .to_install
                .iter()
                .filter(|k| {
                    k.backend != BackendId::Aur
                        && k.backend != BackendId::Flatpak
                        && k.backend != BackendId::Snap
                })
                .cloned()
                .collect(),
            to_upgrade: plan
                .to_upgrade
                .iter()
                .filter(|k| {
                    k.backend != BackendId::Aur
                        && k.backend != BackendId::Flatpak
                        && k.backend != BackendId::Snap
                })
                .cloned()
                .collect(),
            to_remove: plan
                .to_remove
                .iter()
                .filter(|k| k.backend != BackendId::Flatpak && k.backend != BackendId::Snap)
                .cloned()
                .collect(),
            ..TxPlan::default()
        };
        let is_apt = primary.id() == BackendId::Apt && backends.apt.is_some();
        if !native_plan.to_install.is_empty()
            || !native_plan.to_upgrade.is_empty()
            || !native_plan.to_remove.is_empty()
        {
            for cmd in primary.build_tx_commands(&native_plan, &opts) {
                steps.push(PendingStep {
                    pm_interactive,
                    pty_interactive,
                    is_apt_fifo: is_apt,
                    cmd,
                    plan_slice: native_plan.clone(),
                });
            }
        }
        if has_aur {
            let aur = backends
                .aur
                .as_ref()
                .ok_or_else(|| "No AUR helper (paru/yay) found in $PATH".to_owned())?;
            let aur_plan = TxPlan {
                explicit_targets: plan
                    .explicit_targets
                    .iter()
                    .filter(|k| k.backend == BackendId::Aur)
                    .cloned()
                    .collect(),
                to_install: plan
                    .to_install
                    .iter()
                    .filter(|k| k.backend == BackendId::Aur)
                    .cloned()
                    .collect(),
                to_upgrade: plan
                    .to_upgrade
                    .iter()
                    .filter(|k| k.backend == BackendId::Aur)
                    .cloned()
                    .collect(),
                ..TxPlan::default()
            };
            for cmd in aur.build_tx_commands(&aur_plan, &opts) {
                steps.push(PendingStep {
                    pm_interactive: true,
                    pty_interactive: true,
                    is_apt_fifo: false,
                    cmd,
                    plan_slice: aur_plan.clone(),
                });
            }
        }
        if has_flatpak {
            let fp = backends
                .flatpak
                .as_ref()
                .ok_or_else(|| "flatpak is not installed".to_owned())?;
            let fp_plan = TxPlan {
                explicit_targets: plan
                    .explicit_targets
                    .iter()
                    .filter(|k| k.backend == BackendId::Flatpak)
                    .cloned()
                    .collect(),
                to_install: plan
                    .to_install
                    .iter()
                    .filter(|k| k.backend == BackendId::Flatpak)
                    .cloned()
                    .collect(),
                to_upgrade: plan
                    .to_upgrade
                    .iter()
                    .filter(|k| k.backend == BackendId::Flatpak)
                    .cloned()
                    .collect(),
                to_remove: plan
                    .to_remove
                    .iter()
                    .filter(|k| k.backend == BackendId::Flatpak)
                    .cloned()
                    .collect(),
                ..TxPlan::default()
            };
            for cmd in fp.build_tx_commands(&fp_plan, &opts) {
                steps.push(PendingStep {
                    pm_interactive: false,
                    pty_interactive: true,
                    is_apt_fifo: false,
                    cmd,
                    plan_slice: fp_plan.clone(),
                });
            }
        }
        if has_snap {
            let s = backends
                .snap
                .as_ref()
                .ok_or_else(|| "snap is not installed".to_owned())?;
            let snap_plan = TxPlan {
                explicit_targets: plan
                    .explicit_targets
                    .iter()
                    .filter(|k| k.backend == BackendId::Snap)
                    .cloned()
                    .collect(),
                to_install: plan
                    .to_install
                    .iter()
                    .filter(|k| k.backend == BackendId::Snap)
                    .cloned()
                    .collect(),
                to_upgrade: plan
                    .to_upgrade
                    .iter()
                    .filter(|k| k.backend == BackendId::Snap)
                    .cloned()
                    .collect(),
                to_remove: plan
                    .to_remove
                    .iter()
                    .filter(|k| k.backend == BackendId::Snap)
                    .cloned()
                    .collect(),
                ..TxPlan::default()
            };
            for cmd in s.build_tx_commands(&snap_plan, &opts) {
                steps.push(PendingStep {
                    pm_interactive: false,
                    pty_interactive: true,
                    is_apt_fifo: false,
                    cmd,
                    plan_slice: snap_plan.clone(),
                });
            }
        }
        return Ok(steps);
    }

    let is_apt = primary.id() == BackendId::Apt && backends.apt.is_some();
    let mut steps = Vec::new();
    if !plan.to_remove.is_empty() && (!plan.to_install.is_empty() || !plan.to_upgrade.is_empty()) {
        let rm_plan = TxPlan {
            to_remove: plan.to_remove.clone(),
            ..TxPlan::default()
        };
        let add_plan = TxPlan {
            to_install: plan.to_install.clone(),
            to_upgrade: plan.to_upgrade.clone(),
            ..TxPlan::default()
        };
        for c in primary.build_tx_commands(&rm_plan, &opts) {
            steps.push(PendingStep {
                cmd: c,
                plan_slice: rm_plan.clone(),
                pm_interactive,
                pty_interactive,
                is_apt_fifo: is_apt,
            });
        }
        for c in primary.build_tx_commands(&add_plan, &opts) {
            steps.push(PendingStep {
                cmd: c,
                plan_slice: add_plan.clone(),
                pm_interactive,
                pty_interactive,
                is_apt_fifo: is_apt,
            });
        }
    } else {
        for c in primary.build_tx_commands(plan, &opts) {
            steps.push(PendingStep {
                cmd: c,
                plan_slice: plan.clone(),
                pm_interactive,
                pty_interactive,
                is_apt_fifo: is_apt,
            });
        }
    }
    Ok(steps)
}

pub(super) fn launch_plan_execution(
    state: &mut AppState,
    services: &mut LoopServices,
    plan: TxPlan,
    interactive: bool,
    password: Option<SecretString>,
) {
    let Some(primary) = services.primary.clone() else {
        let _ = update(state, Msg::StatusNotice("No backend available".to_owned()));
        return;
    };
    match evaluate_lock(&primary.check_locks()) {
        LockDecision::Clear => {}
        LockDecision::Warn(msg) => {
            let _ = update(state, Msg::StatusNotice(msg));
        }
        LockDecision::Block(lock_msg) => {
            let _ = update(state, Msg::StatusNotice(lock_msg));
            return;
        }
    }

    let mut steps = match build_steps_for_plan(
        &services.backends,
        primary.as_ref(),
        &plan,
        interactive,
        interactive,
        state.theme.monochrome,
    ) {
        Ok(s) if !s.is_empty() => s,
        Ok(_) => {
            let _ = update(state, Msg::StatusNotice("Nothing to execute.".to_owned()));
            return;
        }
        Err(err) => {
            let _ = update(state, Msg::StatusNotice(err));
            return;
        }
    };

    let needs_root = steps.iter().any(|s| s.cmd.needs_root);
    let mut askpass_guard = None;
    if needs_root {
        let escalator = match detect_escalator(services.cfg.general.privilege_escalator) {
            Some(e) => e,
            None => {
                let _ = update(
                    state,
                    Msg::StatusNotice("Neither sudo nor doas found in $PATH".to_owned()),
                );
                return;
            }
        };

        let mut effective_interactive = interactive;
        if escalator == EscalatorKind::Doas {
            // `doas(1)` has no askpass / stdin password mode; always forward PTY input (`RT-19`).
            effective_interactive = true;
        } else if escalator == EscalatorKind::Sudo {
            if let Some(secret) = password {
                match std::env::current_exe()
                    .ok()
                    .and_then(|exe| AskpassSocketGuard::start(&exe, secret).ok())
                {
                    Some(guard) => askpass_guard = Some(guard),
                    None => {
                        let _ = update(
                            state,
                            Msg::StatusNotice(
                                "Failed to initialize sudo askpass socket".to_owned(),
                            ),
                        );
                        return;
                    }
                }
            } else if !interactive {
                if services.cfg.general.sudo_askpass_mode == AskpassMode::Pty {
                    effective_interactive = true;
                } else if !has_cached_credentials(EscalatorKind::Sudo) {
                    let _ = update(
                        state,
                        Msg::RequestSudoPassword {
                            plan,
                            interactive,
                            error: None,
                        },
                    );
                    return;
                }
            }
        }
        for step in &mut steps {
            if step.cmd.needs_root {
                step.pty_interactive = effective_interactive;
            }
        }
    }

    let mut queue = VecDeque::from(steps);
    let first = queue.pop_front().expect("non-empty steps");
    let (statusfd_session, eff_cmd) = prepare_apt_fifo_if_needed(
        &first,
        services.backends.apt.as_deref(),
        state.theme.monochrome,
    );
    let statusfd_rx = statusfd_session.as_ref().map(|s| s.rx.clone());

    let (tcols, trows) = exec_term_inner_size(state.viewport);
    let (pty_spec, _) = match wrap_command_with_privilege(
        &eff_cmd,
        &services.cfg,
        askpass_guard.as_ref(),
        services.cfg.general.scrollback_rows,
        state.theme.monochrome,
        (tcols, trows),
    ) {
        Ok(res) => res,
        Err(err) => {
            let _ = update(state, Msg::StatusNotice(err));
            return;
        }
    };

    let label = format!("{} {}", first.cmd.program, first.cmd.args.join(" "));
    let extractor = if statusfd_session.is_some() {
        None
    } else if !first.cmd.needs_root {
        services
            .backends
            .aur
            .as_ref()
            .map(|a| a.make_progress_extractor())
    } else {
        Some(primary.make_progress_extractor())
    };
    let tx_meta = summarize_tx_plan(&plan);
    crate::ops::write_active_run_marker(
        services.state_dir.as_deref(),
        &format!("{} {}", tx_meta.0, tx_meta.1.join(" ")),
    );
    tracing::info!(
        action = %tx_meta.0,
        packages = ?tx_meta.1,
        interactive = first.pty_interactive,
        "starting TUI transaction"
    );
    spawn_raw_pty(
        state,
        services,
        pty_spec,
        label,
        first.pty_interactive,
        extractor,
        statusfd_session,
        statusfd_rx,
        Some(first.plan_slice),
        Some(tx_meta),
        queue,
        askpass_guard,
    );
}

pub(super) fn summarize_tx_plan(plan: &TxPlan) -> (String, Vec<String>) {
    let has_install = !plan.to_install.is_empty();
    let has_upgrade = !plan.to_upgrade.is_empty();
    let has_remove = !plan.to_remove.is_empty();
    let action = match (has_install, has_upgrade, has_remove) {
        (true, true, true) => "install+upgrade+remove",
        (true, true, false) => "install+upgrade",
        (true, false, true) => "install+remove",
        (false, true, true) => "upgrade+remove",
        (true, false, false) => "install",
        (false, true, false) => "upgrade",
        (false, false, true) => "remove",
        (false, false, false) => "transaction",
    };
    let mut names: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for key in plan
        .to_install
        .iter()
        .chain(plan.to_upgrade.iter())
        .chain(plan.to_remove.iter())
    {
        names.insert(key.name.to_string());
    }
    (action.to_owned(), names.into_iter().collect())
}

fn prepare_apt_fifo_if_needed(
    step: &PendingStep,
    apt: Option<&AptBackend>,
    no_color: bool,
) -> (Option<StatusFdSession>, CommandSpec) {
    if step.is_apt_fifo
        && let Some(apt) = apt
        && let Ok(sess) = spawn_apt_statusfd_session()
    {
        let spec = apt.build_status_fd_fifo_command(
            &step.plan_slice,
            &ExecOpts {
                interactive: step.pm_interactive,
                no_color,
            },
            &sess.fifo_path,
        );
        return (Some(sess), spec);
    }
    (None, step.cmd.clone())
}

pub(super) fn launch_pending_step(
    state: &mut AppState,
    services: &mut LoopServices,
    step: PendingStep,
    mut prev: ActiveExec,
) {
    let (statusfd_session, eff_cmd) = prepare_apt_fifo_if_needed(
        &step,
        services.backends.apt.as_deref(),
        state.theme.monochrome,
    );
    let statusfd_rx = statusfd_session.as_ref().map(|s| s.rx.clone());
    let (tcols, trows) = exec_term_inner_size(state.viewport);
    let (pty_spec, _) = match wrap_command_with_privilege(
        &eff_cmd,
        &services.cfg,
        prev.askpass_guard.as_ref(),
        services.cfg.general.scrollback_rows,
        state.theme.monochrome,
        (tcols, trows),
    ) {
        Ok(res) => res,
        Err(err) => {
            drop(prev.askpass_guard.take());
            prev.accumulated_tail.push(err);
            let final_tail = if prev.accumulated_tail.len() > 40 {
                prev.accumulated_tail[prev.accumulated_tail.len() - 40..].to_vec()
            } else {
                prev.accumulated_tail
            };
            process_msg(
                state,
                Msg::ExecFinished {
                    exit_code: None,
                    interrupted: prev.had_interrupt,
                    success: false,
                    tail_lines: final_tail,
                    applied: prev.accumulated_applied,
                },
                services,
            );
            return;
        }
    };

    let extractor = if statusfd_session.is_some() {
        None
    } else if !step.cmd.needs_root {
        services
            .backends
            .aur
            .as_ref()
            .map(|a| a.make_progress_extractor())
    } else {
        services
            .primary
            .as_ref()
            .map(|b| b.make_progress_extractor())
    };

    let next_label = format!("{} {}", step.cmd.program, step.cmd.args.join(" "));
    match PtyHandle::spawn(pty_spec) {
        Ok(handle) => {
            let ctrl = handle.controller();
            let term_rx = handle.subscribe_snapshots();
            // Reset per-step progress and update Exec modal label/interactivity while preserving
            // the original plan (for `r` retry) and user's terminal-pane collapse preference.
            let prev_origin_plan = if let Some(ModalState::Exec(e)) = &state.modal {
                e.origin_plan.clone()
            } else {
                None
            };
            let prev_expanded = if let Some(ModalState::Exec(e)) = &state.modal {
                Some(e.term_expanded)
            } else {
                None
            };
            state.last_exec_plan = prev_origin_plan;
            let _ = update(
                state,
                Msg::ExecStarted {
                    command_label: next_label,
                    interactive: step.pty_interactive,
                },
            );
            if let Some(expanded) = prev_expanded
                && let Some(ModalState::Exec(e)) = &mut state.modal
            {
                e.term_expanded = expanded || step.pty_interactive;
            }
            let initial_snap = ctrl.latest_snapshot();
            let _ = update(state, Msg::TermSnapshotReady(initial_snap));
            let mut next_progress = ProgressState::new(None);
            next_progress.phases[0].status =
                rig_core::PhaseStatus::Active(rig_core::ProgressSignal::Indeterminate {
                    label: CompactString::from("Running in PTY (indeterminate)"),
                });
            let _ = update(state, Msg::ExecProgress(next_progress.clone()));
            services.active_exec = Some(ActiveExec {
                ctrl,
                term_rx,
                statusfd_rx,
                statusfd_session,
                started_at: prev.started_at,
                extractor,
                progress_state: next_progress,
                step_plan: Some(step.plan_slice),
                tx_meta: prev.tx_meta,
                remaining_steps: prev.remaining_steps,
                accumulated_applied: prev.accumulated_applied,
                accumulated_tail: prev.accumulated_tail,
                askpass_guard: prev.askpass_guard,
                had_failure: prev.had_failure,
                had_interrupt: prev.had_interrupt,
            });
            let tx = services.msg_tx.clone();
            tokio::task::spawn_blocking(move || match handle.wait() {
                Ok(mut done) => {
                    if let Some(t_err) = done.transcript_error {
                        tracing::warn!(error = %t_err, "PTY transcript write failed");
                        done.tail_lines
                            .push(format!("warning: transcript write failed: {t_err}"));
                    }
                    let _ = tx.blocking_send(Msg::ExecFinished {
                        exit_code: done.exit_status.code(),
                        interrupted: done.interrupted,
                        success: done.exit_status.success() && !done.interrupted,
                        tail_lines: done.tail_lines,
                        applied: Vec::new(),
                    });
                }
                Err(err) => {
                    let _ = tx.blocking_send(Msg::ExecFinished {
                        exit_code: None,
                        interrupted: false,
                        success: false,
                        tail_lines: vec![err.to_string()],
                        applied: Vec::new(),
                    });
                }
            });
        }
        Err(err) => {
            drop(prev.askpass_guard.take());
            prev.accumulated_tail.push(format!("Exec failed: {err}"));
            let final_tail = if prev.accumulated_tail.len() > 40 {
                prev.accumulated_tail[prev.accumulated_tail.len() - 40..].to_vec()
            } else {
                prev.accumulated_tail
            };
            process_msg(
                state,
                Msg::ExecFinished {
                    exit_code: None,
                    interrupted: prev.had_interrupt,
                    success: false,
                    tail_lines: final_tail,
                    applied: prev.accumulated_applied,
                },
                services,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_raw_pty(
    state: &mut AppState,
    services: &mut LoopServices,
    spec: PtyCommandSpec,
    label: String,
    interactive: bool,
    extractor: Option<Box<dyn ProgressExtractor>>,
    statusfd_session: Option<StatusFdSession>,
    statusfd_rx: Option<watch::Receiver<ProgressState>>,
    step_plan: Option<TxPlan>,
    tx_meta: Option<(String, Vec<String>)>,
    remaining_steps: VecDeque<PendingStep>,
    askpass_guard: Option<AskpassSocketGuard>,
) {
    match PtyHandle::spawn(spec) {
        Ok(handle) => {
            let ctrl = handle.controller();
            let term_rx = handle.subscribe_snapshots();
            let _ = update(
                state,
                Msg::ExecStarted {
                    command_label: label,
                    interactive,
                },
            );
            let initial_snap = ctrl.latest_snapshot();
            let _ = update(state, Msg::TermSnapshotReady(initial_snap));
            let mut initial_progress = ProgressState::new(None);
            initial_progress.phases[0].status =
                rig_core::PhaseStatus::Active(rig_core::ProgressSignal::Indeterminate {
                    label: CompactString::from("Running in PTY (indeterminate)"),
                });
            services.active_exec = Some(ActiveExec {
                ctrl,
                term_rx,
                statusfd_rx,
                statusfd_session,
                started_at: Instant::now(),
                extractor,
                progress_state: initial_progress,
                step_plan,
                tx_meta,
                remaining_steps,
                accumulated_applied: Vec::new(),
                accumulated_tail: Vec::new(),
                askpass_guard,
                had_failure: false,
                had_interrupt: false,
            });

            let tx = services.msg_tx.clone();
            tokio::task::spawn_blocking(move || match handle.wait() {
                Ok(mut done) => {
                    if let Some(t_err) = done.transcript_error {
                        tracing::warn!(error = %t_err, "PTY transcript write failed");
                        done.tail_lines
                            .push(format!("warning: transcript write failed: {t_err}"));
                    }
                    let _ = tx.blocking_send(Msg::ExecFinished {
                        exit_code: done.exit_status.code(),
                        interrupted: done.interrupted,
                        success: done.exit_status.success() && !done.interrupted,
                        tail_lines: done.tail_lines,
                        applied: Vec::new(),
                    });
                }
                Err(err) => {
                    let _ = tx.blocking_send(Msg::ExecFinished {
                        exit_code: None,
                        interrupted: false,
                        success: false,
                        tail_lines: vec![err.to_string()],
                        applied: Vec::new(),
                    });
                }
            });
        }
        Err(err) => {
            drop(askpass_guard);
            if let Some((action, packages)) = tx_meta {
                crate::ops::clear_active_run_marker(services.state_dir.as_deref());
                crate::ops::record_tx_history(
                    services.state_dir.as_deref(),
                    &crate::ops::HistoryEntry {
                        timestamp_secs: crate::ops::now_unix_secs(),
                        action: action.clone(),
                        packages: packages.clone(),
                        exit_code: None,
                        success: false,
                    },
                );
                tracing::warn!(
                    action = %action,
                    packages = ?packages,
                    error = %err,
                    "failed to spawn TUI transaction"
                );
            }
            let _ = update(state, Msg::StatusNotice(format!("Exec failed: {err}")));
        }
    }
}
