mod external_hinter;
mod nu_hinter;

#[cfg(all(test, unix))]
pub(crate) mod auto_pair_integration_tests;

pub(crate) use external_hinter::ExternalHinter;
pub use nu_hinter::NuHinter;
