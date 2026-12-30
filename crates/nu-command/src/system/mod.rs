mod complete;
mod exec;
mod generate_completions;
mod nu_check;
mod nu_check_examples;
#[cfg(any(
    target_os = "android",
    target_os = "linux",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "macos",
    target_os = "windows"
))]
mod ps;
#[cfg(windows)]
mod registry;
#[cfg(windows)]
mod registry_query;
mod run_external;
mod run_internal;
mod sys;
mod uname;
mod which_;

pub use complete::Complete;
pub use exec::Exec;
pub use generate_completions::GenerateCompletions;
pub use nu_check::NuCheck;
pub use nu_check_examples::NuCheckExamples;
#[cfg(any(
    target_os = "android",
    target_os = "linux",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "macos",
    target_os = "windows"
))]
pub use ps::Ps;
#[cfg(windows)]
pub use registry::Registry;
#[cfg(windows)]
pub use registry_query::RegistryQuery;
pub use run_external::{External, command_not_found, eval_external_arguments};
#[cfg(feature = "os")]
pub(crate) use run_external::{
    PreparedCommand, command_with_args, prepare_external_command, start_error,
};
pub use run_internal::RunInternal;
pub use sys::*;
pub use uname::UName;
pub(crate) use which_::NuWhichSys;
pub use which_::Which;
