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
        }
    }

    /// Advances only wall-clock elapsed time; never fabricates percentages, speeds, or counts.
    pub fn tick_elapsed(&mut self, elapsed: Duration) {
        if elapsed > self.elapsed {
            self.elapsed = elapsed;
        }
    }

    /// Monotonically transitions a package step without ever double-counting `finished_pkgs`.
    pub fn observe_pkg_step(&mut self, key: PkgKey, next: PkgStep, observed_at: Duration) {
        self.last_observation = Some(observed_at);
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
        self.last_observation = Some(observed_at);
        if self.speed_history.len() == 60 {
            self.speed_history.pop_front();
        }
        self.speed_history.push_back(bytes_per_sec);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{BackendId, PkgScope};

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
    fn package_step_is_monotonic_and_deduplicated() {
        let mut state = ProgressState::new(Some(2));
        let pkg = PkgKey::new(BackendId::Apt, "main", PkgScope::System, "curl");

        state.observe_pkg_step(pkg.clone(), PkgStep::Unpacking, Duration::from_secs(1));
        state.observe_pkg_step(pkg.clone(), PkgStep::Configuring, Duration::from_secs(2));
        state.observe_pkg_step(pkg.clone(), PkgStep::Downloading, Duration::from_secs(3));
        assert_eq!(state.pkgs[&pkg], PkgStep::Configuring);
        assert_eq!(state.finished_pkgs, 0);

        state.observe_pkg_step(pkg.clone(), PkgStep::Done, Duration::from_secs(4));
        state.observe_pkg_step(pkg.clone(), PkgStep::Done, Duration::from_secs(5));
        assert_eq!(state.finished_pkgs, 1);
    }
}
