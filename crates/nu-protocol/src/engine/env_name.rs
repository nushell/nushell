//! Environment variable names, compared the way the operating system compares them.
//!
//! This module defines `EnvName`, a wrapper around `String` for the name of an environment
//! variable, and [`env_var_eq`], which compares two names.
//!
//! ## Case Sensitivity Rules
//!
//! - **Windows**: names are case-insensitive and case-preserving. `TEMP`, `Temp` and `temp` are
//!   one variable, which keeps the spelling it had first.
//! - **Other platforms (Linux, macOS, ...)**: names are case-sensitive. `HOME` and `home` are two
//!   variables.
//! - **`PATH`** is case-insensitive on every platform, so `$env.PATH`, `$env.Path` and `$env.path`
//!   are one variable everywhere. Programs get it under the platform's own name (see
//!   [`merge_env_vars`]).

use crate::Value;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
};

/// The name of an environment variable. It compares and hashes as the platform compares names:
/// ignoring case on Windows and for `PATH`, exactly otherwise (see the [module docs](self)).
#[derive(Clone, derive_more::Debug, Serialize, Deserialize)]
#[debug("{_0:?}")]
pub struct EnvName(pub(crate) String);

/// Whether the platform ignores case in the name `name`: every name on Windows, only `PATH`
/// elsewhere.
fn ignores_case(name: &str) -> bool {
    cfg!(windows) || name.eq_ignore_ascii_case("PATH")
}

/// Whether `a` and `b` name the same environment variable on this platform
pub fn env_var_eq(a: &str, b: &str) -> bool {
    if ignores_case(a) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

impl<T: Into<String>> From<T> for EnvName {
    fn from(name: T) -> Self {
        EnvName(name.into())
    }
}

impl AsRef<str> for EnvName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl PartialEq<Self> for EnvName {
    fn eq(&self, other: &Self) -> bool {
        env_var_eq(&self.0, &other.0)
    }
}

impl Eq for EnvName {}

impl Hash for EnvName {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // Names that are equal have to hash the same, so this follows `env_var_eq`.
        if ignores_case(&self.0) {
            self.hash_case_insensitive(state);
        } else {
            self.0.hash(state);
        }
    }
}

impl EnvName {
    /// Get the inner string
    pub fn into_string(self) -> String {
        self.0
    }

    /// Get a reference to the inner string
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Hash the name case-insensitively by uppercasing each byte
    fn hash_case_insensitive<H: Hasher>(&self, state: &mut H) {
        for &b in self.0.as_bytes() {
            b.to_ascii_uppercase().hash(state);
        }
    }
}

/// Merges layers of environment variables, given oldest first, so that each variable comes out
/// once with its newest value.
///
/// Two names are one variable when [`env_var_eq`] says so, which is the platform's rule. Such a
/// variable keeps the spelling it had first, as it does on Windows when a program sets it again
/// in another case. There are two exceptions:
/// - `PATH` is always `PATH` on Unix. That's the only name other programs know, even if nushell
///   inherited the variable as `path` or a script set `$env.Path`.
/// - `config` has its newest spelling. On Windows the first one belongs to nushell's own config
///   record, which no other program gets to see, so `CONFIG=Release command` has to pass on
///   `CONFIG`. Elsewhere `CONFIG` and `config` are two variables anyway.
pub(crate) fn merge_env_vars<'a>(
    vars: impl IntoIterator<Item = (&'a EnvName, &'a Value)>,
) -> impl Iterator<Item = (&'a str, &'a Value)> {
    let mut merged: HashMap<&EnvName, &Value> = HashMap::new();
    for (name, value) in vars {
        if env_var_eq(name.as_str(), "config") {
            merged.remove(name);
        }
        // `insert` replaces the value but keeps the name that is already there.
        merged.insert(name, value);
    }
    merged.into_iter().map(|(name, value)| {
        if !cfg!(windows) && env_var_eq(name.as_str(), "PATH") {
            ("PATH", value)
        } else {
            (name.as_str(), value)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// How many variables the names are on this platform
    fn count(names: &[&str]) -> usize {
        names
            .iter()
            .map(|name| EnvName::from(*name))
            .collect::<HashSet<_>>()
            .len()
    }

    #[test]
    fn path_ignores_case_on_every_platform() {
        assert_eq!(count(&["PATH", "Path", "path", "pAtH"]), 1);
        assert!(env_var_eq("PATH", "path"));
        assert!(env_var_eq("path", "Path"));
        assert!(!env_var_eq("PATH", "PATHS"));
    }

    #[test]
    fn other_names_follow_the_platform() {
        let names = ["HOME", "Home", "home"];
        let expected = if cfg!(windows) { 1 } else { names.len() };
        assert_eq!(count(&names), expected);
        assert_eq!(env_var_eq("HOME", "home"), cfg!(windows));
        assert!(env_var_eq("HOME", "HOME"));
    }
}
