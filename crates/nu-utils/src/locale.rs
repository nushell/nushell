use std::borrow::Cow;
use std::sync::OnceLock;

use num_format::Locale;

pub const LOCALE_OVERRIDE_ENV_VAR: &str = "NU_TEST_LOCALE_OVERRIDE";

/// The system locale, read from the OS once per process.
///
/// `sys_locale::get_locale` is not cheap, and on macOS it goes through
/// CoreFoundation preferences whose autoreleased objects are never collected
/// on a plain Rust thread. Callers such as filesize formatting run per value,
/// and a redrawing UI runs them per frame, so an uncached lookup grows memory
/// without bound. The locale does not change while nushell runs.
#[cfg_attr(all(test, debug_assertions), allow(dead_code))]
fn system_locale_from_os() -> Option<String> {
    static LOCALE: OnceLock<Option<String>> = OnceLock::new();
    LOCALE.get_or_init(sys_locale::get_locale).clone()
}

/// The number format of the system locale.
///
/// Commands such as `into int` ask for it once per value, and finding the [`Locale`] for a name
/// compares it with hundreds of names. So this is also done only once per process, except in debug
/// builds, where tests can change the locale.
pub fn get_system_locale() -> Locale {
    #[cfg(not(debug_assertions))]
    {
        static LOCALE: OnceLock<Locale> = OnceLock::new();
        *LOCALE.get_or_init(find_system_locale)
    }
    #[cfg(debug_assertions)]
    find_system_locale()
}

fn find_system_locale() -> Locale {
    let locale_string = get_system_locale_string().unwrap_or_else(|| String::from("en-US"));
    // Since get_locale() and Locale::from_name() don't always return the same items
    // we need to try and parse it to match. For instance, a valid locale is de_DE
    // however Locale::from_name() wants only de so we split and parse it out.
    let locale_string = locale_string.replace('_', "-"); // en_AU -> en-AU

    Locale::from_name(&locale_string).unwrap_or_else(|_| {
        let all = num_format::Locale::available_names();
        let locale_prefix = &locale_string.split('-').collect::<Vec<&str>>();
        if all.contains(&locale_prefix[0]) {
            Locale::from_name(locale_prefix[0]).unwrap_or(Locale::en)
        } else {
            Locale::en
        }
    })
}

#[cfg(debug_assertions)]
pub fn get_system_locale_string() -> Option<String> {
    std::env::var(LOCALE_OVERRIDE_ENV_VAR).ok().or_else(
        #[cfg(not(test))]
        {
            system_locale_from_os
        },
        #[cfg(test)]
        {
            // For tests, we use the same locale on all systems.
            // To override this, set `LOCALE_OVERRIDE_ENV_VAR`.
            || Some(Locale::en_US_POSIX.name().to_owned())
        },
    )
}

#[cfg(not(debug_assertions))]
pub fn get_system_locale_string() -> Option<String> {
    system_locale_from_os()
}

/// Get the current locale from environment variables.
///
/// - Checks multiple environment variables.
/// - Generic over how to read environment variables (can be used to read environment variables from
///   `StateWorkingSet`, `Stack`, or from process environment variables)
/// - Allows specifying a locale category (`LC_TIME`, `LC_NUMERIC`, etc.)
///
/// Priority order as documented in [`gettext` manual][1]:
/// - NU_TEST_LOCALE_OVERRIDE
/// - LC_ALL
/// - `locale_category` (if provided)
/// - LANG
///
/// [1]: https://www.gnu.org/software/gettext/manual/html_node/Locale-Environment-Variables.html
pub fn get_locale_from_env_vars<'a, F, O>(
    locale_category: Option<&str>,
    env_getter: F,
) -> Option<Cow<'a, str>>
where
    F: 'a,
    F: Fn(&str) -> Option<O>,
    O: Into<Cow<'a, str>>,
{
    let mut env_var_names = [LOCALE_OVERRIDE_ENV_VAR, "LC_ALL"]
        .iter()
        .copied()
        .chain(locale_category)
        .chain(["LANG"]);

    let env_var = env_var_names.find_map(env_getter).map(Into::into);
    env_var
        .map(|s| match s {
            Cow::Borrowed(s) => Cow::Borrowed(s.split('.').next().unwrap_or(s)),
            Cow::Owned(s) => Cow::Owned(s.split('.').next().map(ToOwned::to_owned).unwrap_or(s)),
        })
        .or_else(|| {
            get_system_locale_string()
                .map(|l| l.replace('-', "_"))
                .map(Cow::Owned)
        })
}
