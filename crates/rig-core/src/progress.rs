use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use compact_str::CompactString;

use crate::identity::PkgKey;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhaseKind {
    Sync,
    Download,
    Verify,
    Install,
    Hooks,
}

impl PhaseKind {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Sync => "Sync",
            Self::Download => "Download",
            Self::Verify => "Verify",
            Self::Install => "Install",
            Self::Hooks => "Hooks",
        }
    }
}

/// Real progress signal; `Indeterminate` must be used whenever no observed fraction exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProgressSignal {
    Determinate {
        done: u64,
        total: u64,
        bytes_done: Option<u64>,
        bytes_total: Option<u64>,
        speed_bps: Option<u64>,
        eta_secs: Option<u64>,
    },
    Indeterminate {
        label: CompactString,
    },
}

impl ProgressSignal {
    /// Returns fraction in `0.0..=1.0` strictly when determinate with `total > 0`.
    #[must_use]
    pub fn fraction(&self) -> Option<f64> {
        match self {
            Self::Determinate { done, total, .. } if *total > 0 => {
                Some((*done).min(*total) as f64 / *total as f64)
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhaseStatus {
    Pending,
    Active(ProgressSignal),
    Done,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhaseStep {
    pub kind: PhaseKind,
    pub status: PhaseStatus,
}

/// Monotonic per-package lifecycle state (prevents APT double-counting, `F-02` / `RT-07`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PkgStep {
    Pending = 0,
    Downloading = 1,
    Unpacking = 2,
    Configuring = 3,
    Done = 4,
    Failed = 5,
}

const MAX_WARNINGS: usize = 20;

/// Honest progress state where every value reflects observed events only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressState {
    pub phases: Vec<PhaseStep>,
    pub pkgs: BTreeMap<PkgKey, PkgStep>,
    pub finished_pkgs: u64,
    pub total_pkgs: Option<u64>,
    pub speed_history: VecDeque<u64>,
    pub elapsed: Duration,
    pub last_observation: Option<Duration>,
    pub warnings: Vec<CompactString>,
}

impl ProgressState {
    #[must_use]
    pub fn new(total_pkgs: Option<u64>) -> Self {
        Self {
            phases: vec![
                PhaseStep {
                    kind: PhaseKind::Sync,
                    status: PhaseStatus::Pending,
                },
                PhaseStep {
                    kind: PhaseKind::Download,
                    status: PhaseStatus::Pending,
                },
                PhaseStep {
                    kind: PhaseKind::Verify,
                    status: PhaseStatus::Pending,
                },
                PhaseStep {
                    kind: PhaseKind::Install,
                    status: PhaseStatus::Pending,
                },
                PhaseStep {
                    kind: PhaseKind::Hooks,
                    status: PhaseStatus::Pending,
                },
            ],
            pkgs: BTreeMap::new(),
            finished_pkgs: 0,
            total_pkgs,
            speed_history: VecDeque::with_capacity(60),
            elapsed: Duration::ZERO,
            last_observation: None,
            warnings: Vec::new(),
        }
    }

    /// Records a diagnostic warning (e.g. APT `pmconffile:`/`pmerror:`), deduplicating
    /// consecutive identical messages and retaining at most 20 recent entries.
    pub fn push_warning(&mut self, msg: impl Into<CompactString>) {
        let msg = msg.into();
        if msg.is_empty() || self.warnings.last() == Some(&msg) {
            return;
        }
        if self.warnings.len() >= MAX_WARNINGS {
            self.warnings.remove(0);
        }
        self.warnings.push(msg);
    }

    /// Advances only wall-clock elapsed time; never fabricates percentages, speeds, or counts.
    pub fn tick_elapsed(&mut self, elapsed: Duration) {
        if elapsed > self.elapsed {
            self.elapsed = elapsed;
        }
    }

    /// Records an observation timestamp monotonically so `last_observation` never moves backwards.
    pub fn record_observation(&mut self, observed_at: Duration) {
        match self.last_observation {
            Some(prev) if observed_at <= prev => {}
            _ => self.last_observation = Some(observed_at),
        }
    }

    /// Returns package completion fraction in `0.0..=1.0` strictly when `total_pkgs` is `Some(t)` with `t > 0`.
    #[must_use]
    pub fn pkg_fraction(&self) -> Option<f64> {
        let total = self.total_pkgs?;
        if total == 0 {
            return None;
        }
        Some(self.finished_pkgs.min(total) as f64 / total as f64)
    }

    /// Updates a phase signal monotonically without regressing terminal phases,
    /// reactivating earlier phases after `Hooks` finishes, or regressing determinate
    /// fractions/counts/byte totals. Rejected or no-op updates leave `last_observation` unchanged.
    pub fn update_phase_signal(
        &mut self,
        kind: PhaseKind,
        signal: ProgressSignal,
        observed_at: Duration,
    ) {
        let hooks_done = self
            .phases
            .iter()
            .any(|p| p.kind == PhaseKind::Hooks && p.status == PhaseStatus::Done);
        if hooks_done {
            return;
        }
        let Some(step) = self.phases.iter_mut().find(|p| p.kind == kind) else {
            return;
        };
        if matches!(step.status, PhaseStatus::Done | PhaseStatus::Failed) {
            return;
        }
        if let PhaseStatus::Active(prev) = &step.status {
            if prev == &signal {
                return;
            }
            match (prev, &signal) {
                (
                    ProgressSignal::Determinate {
                        done: old_done,
                        bytes_done: old_bytes,
                        ..
                    },
                    ProgressSignal::Determinate {
                        done: new_done,
                        bytes_done: new_bytes,
                        ..
                    },
                ) => {
                    let old_f = prev.fraction();
                    let new_f = signal.fraction();
                    match (old_f, new_f) {
                        (Some(of), Some(nf)) if nf < of => return,
                        (Some(of), Some(nf)) if (nf - of).abs() == 0.0 => {
                            if *new_done < *old_done {
                                return;
                            }
                            if let (Some(ob), Some(nb)) = (old_bytes, new_bytes)
                                && nb < ob
                            {
                                return;
                            }
                        }
                        (None, None) if *new_done < *old_done => return,
                        (Some(_), None) => return,
                        _ => {}
                    }
                    if let (Some(ob), Some(nb)) = (old_bytes, new_bytes)
                        && nb < ob
                    {
                        return;
                    }
                }
                (ProgressSignal::Determinate { .. }, ProgressSignal::Indeterminate { .. })
                    if prev.fraction().is_some() =>
                {
                    return;
                }
                _ => {}
            }
        }
        step.status = PhaseStatus::Active(signal);
        self.record_observation(observed_at);
    }

    /// Marks a phase done or failed monotonically (terminal phases cannot be overwritten).
    pub fn finish_phase(&mut self, kind: PhaseKind, failed: bool, observed_at: Duration) {
        self.record_observation(observed_at);
        if let Some(step) = self.phases.iter_mut().find(|p| p.kind == kind)
            && !matches!(step.status, PhaseStatus::Done | PhaseStatus::Failed)
        {
            step.status = if failed {
                PhaseStatus::Failed
            } else {
                PhaseStatus::Done
            };
        }
    }

    /// Monotonically transitions a package step without ever double-counting `finished_pkgs`.
    pub fn observe_pkg_step(&mut self, key: PkgKey, next: PkgStep, observed_at: Duration) {
        self.record_observation(observed_at);
        let entry = self.pkgs.entry(key).or_insert(PkgStep::Pending);
        if next > *entry && *entry != PkgStep::Done && *entry != PkgStep::Failed {
            *entry = next;
        }
        let done_count = self.pkgs.values().filter(|&&s| s == PkgStep::Done).count() as u64;
        self.finished_pkgs = match self.total_pkgs {
            Some(total) => done_count.min(total),
            None => done_count,
        };
    }

    pub fn push_speed_sample(&mut self, bytes_per_sec: u64, observed_at: Duration) {
        self.record_observation(observed_at);
        if self.speed_history.len() == 60 {
            self.speed_history.pop_front();
        }
        self.speed_history.push_back(bytes_per_sec);
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::identity::{BackendId, PkgScope};

    #[derive(Debug, Clone)]
    enum Event {
        Pkg {
            idx: usize,
            step: PkgStep,
            ms: u64,
        },
        PhaseSignal {
            phase_idx: usize,
            done: u64,
            total: u64,
            ms: u64,
        },
        PhaseIndeterminate {
            phase_idx: usize,
            ms: u64,
        },
        PhaseDone {
            phase_idx: usize,
            failed: bool,
            ms: u64,
        },
        Speed {
            bps: u64,
            ms: u64,
        },
        Tick {
            ms: u64,
        },
    }

    fn event_strategy(pkg_count: usize) -> impl Strategy<Value = Event> {
        let step_strat = prop_oneof![
            Just(PkgStep::Pending),
            Just(PkgStep::Downloading),
            Just(PkgStep::Unpacking),
            Just(PkgStep::Configuring),
            Just(PkgStep::Done),
            Just(PkgStep::Failed),
        ];
        prop_oneof![
            (0..pkg_count, step_strat, 0_u64..100_000_u64).prop_map(|(idx, step, ms)| Event::Pkg {
                idx,
                step,
                ms
            }),
            (
                0_usize..5_usize,
                0_u64..200_u64,
                0_u64..200_u64,
                0_u64..100_000_u64
            )
                .prop_map(|(phase_idx, done, total, ms)| Event::PhaseSignal {
                    phase_idx,
                    done,
                    total,
                    ms
                }),
            (0_usize..5_usize, 0_u64..100_000_u64)
                .prop_map(|(phase_idx, ms)| Event::PhaseIndeterminate { phase_idx, ms }),
            (0_usize..5_usize, any::<bool>(), 0_u64..100_000_u64).prop_map(
                |(phase_idx, failed, ms)| Event::PhaseDone {
                    phase_idx,
                    failed,
                    ms
                }
            ),
            (0_u64..100_000_000_u64, 0_u64..100_000_u64)
                .prop_map(|(bps, ms)| Event::Speed { bps, ms }),
            (0_u64..100_000_u64).prop_map(|ms| Event::Tick { ms }),
        ]
    }

    #[test]
    fn clock_tick_never_fabricates_progress() {
        let mut state = ProgressState::new(Some(6));
        let before_pkgs = state.pkgs.clone();
        let before_finished = state.finished_pkgs;
        let before_speed = state.speed_history.clone();

        state.tick_elapsed(Duration::from_secs(60));

        assert_eq!(state.elapsed, Duration::from_secs(60));
        assert_eq!(state.pkgs, before_pkgs);
        assert_eq!(state.finished_pkgs, before_finished);
        assert_eq!(state.speed_history, before_speed);
        assert!(state.last_observation.is_none());
    }

    #[test]
    fn package_step_is_monotonic_and_deduplicated_and_observation_never_regresses() {
        let mut state = ProgressState::new(Some(2));
        let pkg = PkgKey::new(BackendId::Apt, "main", PkgScope::System, "curl");

        state.observe_pkg_step(pkg.clone(), PkgStep::Unpacking, Duration::from_secs(5));
        state.observe_pkg_step(pkg.clone(), PkgStep::Configuring, Duration::from_secs(2));
        state.observe_pkg_step(pkg.clone(), PkgStep::Downloading, Duration::from_secs(3));
        assert_eq!(state.pkgs[&pkg], PkgStep::Configuring);
        assert_eq!(state.finished_pkgs, 0);
        assert_eq!(state.last_observation, Some(Duration::from_secs(5)));

        state.push_speed_sample(1024, Duration::from_secs(1));
        assert_eq!(state.last_observation, Some(Duration::from_secs(5)));

        state.observe_pkg_step(pkg.clone(), PkgStep::Done, Duration::from_secs(6));
        state.observe_pkg_step(pkg.clone(), PkgStep::Done, Duration::from_secs(4));
        assert_eq!(state.finished_pkgs, 1);
        assert_eq!(state.last_observation, Some(Duration::from_secs(6)));
    }

    #[test]
    fn rejects_equal_fraction_and_byte_regressions_without_advancing_last_observation() {
        let mut state = ProgressState::new(Some(4));
        state.update_phase_signal(
            PhaseKind::Download,
            ProgressSignal::Determinate {
                done: 2,
                total: 4,
                bytes_done: Some(200),
                bytes_total: Some(400),
                speed_bps: None,
                eta_secs: None,
            },
            Duration::from_secs(2),
        );
        assert_eq!(state.last_observation, Some(Duration::from_secs(2)));

        // Equal fraction (0.5) with smaller `done` must be rejected and leave `last_observation` untouched.
        state.update_phase_signal(
            PhaseKind::Download,
            ProgressSignal::Determinate {
                done: 1,
                total: 2,
                bytes_done: Some(200),
                bytes_total: Some(400),
                speed_bps: None,
                eta_secs: None,
            },
            Duration::from_secs(5),
        );
        assert_eq!(state.last_observation, Some(Duration::from_secs(2)));

        // Equal fraction (0.5) with smaller `bytes_done` must be rejected too.
        state.update_phase_signal(
            PhaseKind::Download,
            ProgressSignal::Determinate {
                done: 2,
                total: 4,
                bytes_done: Some(150),
                bytes_total: Some(400),
                speed_bps: None,
                eta_secs: None,
            },
            Duration::from_secs(6),
        );
        assert_eq!(state.last_observation, Some(Duration::from_secs(2)));

        // Identical signal is a no-op and does not advance `last_observation`.
        state.update_phase_signal(
            PhaseKind::Download,
            ProgressSignal::Determinate {
                done: 2,
                total: 4,
                bytes_done: Some(200),
                bytes_total: Some(400),
                speed_bps: None,
                eta_secs: None,
            },
            Duration::from_secs(7),
        );
        assert_eq!(state.last_observation, Some(Duration::from_secs(2)));

        // Once Hooks is Done, earlier phases cannot be reactivated.
        state.finish_phase(PhaseKind::Hooks, false, Duration::from_secs(8));
        state.update_phase_signal(
            PhaseKind::Install,
            ProgressSignal::Indeterminate {
                label: "late".into(),
            },
            Duration::from_secs(12),
        );
        assert_eq!(state.last_observation, Some(Duration::from_secs(8)));
        assert_eq!(
            state
                .phases
                .iter()
                .find(|p| p.kind == PhaseKind::Install)
                .unwrap()
                .status,
            PhaseStatus::Pending
        );
    }

    #[test]
    fn push_warning_deduplicates_consecutive_entries_and_caps_at_20() {
        let mut state = ProgressState::new(None);
        state.push_warning("");
        state.push_warning("pmconffile:/etc/foo.conf");
        state.push_warning("pmconffile:/etc/foo.conf");
        assert_eq!(state.warnings.len(), 1);

        for i in 0..25 {
            state.push_warning(format!("warn-{i}"));
        }
        assert_eq!(state.warnings.len(), 20);
        assert_eq!(state.warnings.first().map(|s| s.as_str()), Some("warn-5"));
        assert_eq!(state.warnings.last().map(|s| s.as_str()), Some("warn-24"));
    }

    proptest! {
        #[test]
        fn rt07_interleaved_events_preserve_monotonic_invariants(
            total_pkgs in 1_u64..12_u64,
            events in prop::collection::vec(event_strategy(16), 0..120),
        ) {
            const PHASES: [PhaseKind; 5] = [
                PhaseKind::Sync,
                PhaseKind::Download,
                PhaseKind::Verify,
                PhaseKind::Install,
                PhaseKind::Hooks,
            ];
            let mut state = ProgressState::new(Some(total_pkgs));
            let mut prev_finished = 0_u64;
            let mut prev_overall = 0.0_f64;
            let mut prev_obs: Option<Duration> = None;
            let mut prev_elapsed = Duration::ZERO;
            let mut prev_phase_frac = [0.0_f64; 5];

            for ev in events {
                let is_tick = matches!(ev, Event::Tick { .. });
                let before_pkgs = state.pkgs.clone();
                let before_finished = state.finished_pkgs;
                let before_phases = state.phases.clone();
                let before_speed = state.speed_history.clone();
                let before_obs = state.last_observation;

                match ev {
                    Event::Pkg { idx, step, ms } => {
                        let key = PkgKey::new(
                            BackendId::Apt,
                            "main",
                            PkgScope::System,
                            format!("pkg-{idx}"),
                        );
                        state.observe_pkg_step(key, step, Duration::from_millis(ms));
                    }
                    Event::PhaseSignal { phase_idx, done, total, ms } => {
                        state.update_phase_signal(
                            PHASES[phase_idx],
                            ProgressSignal::Determinate {
                                done,
                                total,
                                bytes_done: None,
                                bytes_total: None,
                                speed_bps: None,
                                eta_secs: None,
                            },
                            Duration::from_millis(ms),
                        );
                    }
                    Event::PhaseIndeterminate { phase_idx, ms } => {
                        state.update_phase_signal(
                            PHASES[phase_idx],
                            ProgressSignal::Indeterminate {
                                label: "working".into(),
                            },
                            Duration::from_millis(ms),
                        );
                    }
                    Event::PhaseDone { phase_idx, failed, ms } => {
                        state.finish_phase(PHASES[phase_idx], failed, Duration::from_millis(ms));
                    }
                    Event::Speed { bps, ms } => {
                        state.push_speed_sample(bps, Duration::from_millis(ms));
                    }
                    Event::Tick { ms } => {
                        state.tick_elapsed(Duration::from_millis(ms));
                    }
                }

                if is_tick {
                    prop_assert_eq!(&state.pkgs, &before_pkgs);
                    prop_assert_eq!(state.finished_pkgs, before_finished);
                    prop_assert_eq!(&state.phases, &before_phases);
                    prop_assert_eq!(&state.speed_history, &before_speed);
                    prop_assert_eq!(state.last_observation, before_obs);
                }

                prop_assert!(state.finished_pkgs <= total_pkgs);
                prop_assert!(state.finished_pkgs >= prev_finished);
                prev_finished = state.finished_pkgs;

                let overall = state.pkg_fraction().unwrap();
                prop_assert!((0.0..=1.0).contains(&overall));
                prop_assert!(overall >= prev_overall);
                prev_overall = overall;

                prop_assert!(state.elapsed >= prev_elapsed);
                prev_elapsed = state.elapsed;

                prop_assert!(state.last_observation >= prev_obs);
                prev_obs = state.last_observation;

                prop_assert!(state.speed_history.len() <= 60);

                for (i, step) in state.phases.iter().enumerate() {
                    if let PhaseStatus::Active(sig) = &step.status
                        && let Some(f) = sig.fraction()
                    {
                        prop_assert!((0.0..=1.0).contains(&f));
                        prop_assert!(f >= prev_phase_frac[i]);
                        prev_phase_frac[i] = f;
                    }
                }
            }
        }
    }
}
