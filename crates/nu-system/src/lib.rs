#![doc = include_str!("../README.md")]
#![cfg_attr(
    not(target_arch = "wasm32"),
    allow(
        clippy::disallowed_types,
        reason = "This file may be compiled as host build-script code while building the wasm target"
    )
)]

mod exit_status;
mod foreground;
mod terminal_modes;
mod util;

#[cfg(target_os = "freebsd")]
mod freebsd;
#[cfg(any(target_os = "android", target_os = "linux"))]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "netbsd", target_os = "openbsd"))]
mod netbsd;
pub mod os_info;
#[cfg(any(
    target_os = "android",
    target_os = "linux",
    target_os = "macos",
    target_os = "windows",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd"
))]
mod process;
#[cfg(target_family = "unix")]
mod unix;
#[cfg(target_os = "windows")]
mod windows;

pub use self::exit_status::ExitStatus;
#[cfg(target_os = "macos")]
pub use self::foreground::macos_spawn_lock;
pub use self::foreground::prepare_background_command;
pub use self::foreground::{
    ForegroundChild, ForegroundGuard, ForegroundState, ForegroundWaitStatus, UnfreezeHandle,
    settle_before_fork, spawn_detached,
};
#[cfg(unix)]
pub use self::foreground::{exec_with_default_signals, stdin_fd};

pub use self::terminal_modes::restore_terminal_modes;
pub use self::util::*;

#[cfg(any(
    target_os = "android",
    target_os = "linux",
    target_os = "macos",
    target_os = "windows",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd"
))]
pub use self::process::ProcessInfo;

#[cfg(target_os = "freebsd")]
pub use self::freebsd::*;
#[cfg(any(target_os = "android", target_os = "linux"))]
pub use self::linux::*;
#[cfg(target_os = "macos")]
pub use self::macos::*;
#[cfg(any(target_os = "netbsd", target_os = "openbsd"))]
pub use self::netbsd::*;
#[cfg(target_family = "unix")]
pub use self::unix::*;
#[cfg(target_os = "windows")]
pub use self::windows::*;
