#![forbid(unsafe_code)]

pub mod elevator;
pub mod instance_lock;
pub mod locks;
pub mod pty_engine;
pub mod vt;

pub use elevator::{
    AskpassSocketGuard, ElevatorError, EscalatorKind, build_elevated_pty_spec, detect_escalator,
    find_in_path, find_in_path_value, has_cached_credentials, run_askpass_client,
    try_build_elevated_pty_spec,
};
pub use instance_lock::{InstanceLock, InstanceLockError};
pub use locks::{check_apt_locks, check_dnf_locks, check_fcntl_lock, check_pacman_lock};
pub use pty_engine::{PtyCommandSpec, PtyCompletion, PtyController, PtyExecError, PtyHandle};
pub use vt::{AvtEmulator, TerminalEmulator};
