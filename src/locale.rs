//! The language of a login shell.

use std::path::PathBuf;

const LOCALE_CONF: &str = "/etc/locale.conf";

/// The variables that locale.conf(5) lists.
const VARIABLES: [&str; 14] = [
    "LANG",
    "LANGUAGE",
    "LC_CTYPE",
    "LC_NUMERIC",
    "LC_TIME",
    "LC_COLLATE",
    "LC_MONETARY",
    "LC_MESSAGES",
    "LC_PAPER",
    "LC_NAME",
    "LC_ADDRESS",
    "LC_TELEPHONE",
    "LC_MEASUREMENT",
    "LC_IDENTIFICATION",
];

/// Set the language of the system for a login shell that was started without one.
///
/// Whoever starts a login shell may leave this to the shell. Others do it in `/etc/profile`, which
/// Nushell can't run. Without it, programs show umlauts and other characters as `?`.
///
/// # Safety
/// No other thread may be running, since this changes the environment of the process.
pub(crate) unsafe fn load_system_locale() {
    let is_set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    if is_set("LANG") || is_set("LC_ALL") {
        return;
    }
    // The user's file replaces the one of the system, as in Arch Linux.
    let user_conf = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| nu_path::home_dir().map(|home| home.join(".config").into_std_path_buf()))
        .map(|dir| dir.join("locale.conf"));
    let Some(text) = user_conf
        .into_iter()
        .chain([PathBuf::from(LOCALE_CONF)])
        .find_map(|path| std::fs::read_to_string(path).ok())
    else {
        return;
    };
    // Check the environment before setting anything, so a later line replaces an earlier one.
    let variables: Vec<_> = parse(&text).filter(|(name, _)| !is_set(name)).collect();
    for (name, value) in variables {
        // SAFETY: the caller makes sure that there is no other thread.
        unsafe { std::env::set_var(name, value) };
    }
}

/// The variables in the text of a `locale.conf`. Lines with anything else are ignored.
fn parse(text: &str) -> impl Iterator<Item = (&'static str, &str)> {
    text.lines().filter_map(|line| {
        let (name, value) = line.split_once('=')?;
        let name = VARIABLES.into_iter().find(|known| *known == name.trim())?;
        let value = value.trim();
        let value = ['"', '\'']
            .into_iter()
            .find_map(|quote| value.strip_prefix(quote)?.strip_suffix(quote))
            .unwrap_or(value);
        // The environment can't hold NUL.
        (!value.is_empty() && !value.contains('\0')).then_some((name, value))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_known_variables() {
        let text = "\
# LANG=C
LANG=de_DE.UTF-8

LC_TIME = \"en_GB.UTF-8\"
LC_NUMERIC='C'
LC_PAPER=
LC_ALL=C
PATH=/tmp
LANGUAGE=de:en
no variable
";
        let expected = [
            ("LANG", "de_DE.UTF-8"),
            ("LC_TIME", "en_GB.UTF-8"),
            ("LC_NUMERIC", "C"),
            ("LANGUAGE", "de:en"),
        ];
        assert_eq!(parse(text).collect::<Vec<_>>(), expected);
    }
}
