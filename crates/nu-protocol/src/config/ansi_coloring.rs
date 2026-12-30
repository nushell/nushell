use super::{ConfigErrors, ConfigPath, IntoValue, ShellError, UpdateFromValue, Value};
use crate::{
    self as nu_protocol, FromValue,
    engine::{EngineState, Stack},
};
use serde::{Deserialize, Serialize};
use std::io::IsTerminal;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, IntoValue, Serialize, Deserialize)]
pub enum UseAnsiColoring {
    #[default]
    Auto,
    True,
    False,
}

impl UseAnsiColoring {
    /// Determines whether ANSI colors should be used.
    ///
    /// This method evaluates the `UseAnsiColoring` setting and considers environment variables
    /// (`FORCE_COLOR`, `NO_COLOR`, and `CLICOLOR`) when the value is set to `Auto`.
    /// The configuration value (`UseAnsiColoring`) takes precedence over environment variables, as
    /// it is more direct and internally may be modified to override ANSI coloring behavior.
    ///
    /// Most users should have the default value `Auto` which allows the environment variables to
    /// control ANSI coloring.
    /// However, when explicitly set to `True` or `False`, the environment variables are ignored.
    ///
    /// Behavior based on `UseAnsiColoring`:
    /// - `True`: Forces ANSI colors to be enabled, ignoring terminal support and environment variables.
    /// - `False`: Disables ANSI colors completely.
    /// - `Auto`: Determines whether ANSI colors should be used based on environment variables and terminal support.
    ///
    /// When set to `Auto`, the following environment variables are checked in order. Their names
    /// are read in any case on every platform, so `no_color` works like `NO_COLOR`:
    /// 1. `FORCE_COLOR`: If set, ANSI colors are always enabled, overriding all other settings.
    /// 2. `NO_COLOR`: If set, ANSI colors are disabled, overriding `CLICOLOR` and terminal checks.
    /// 3. `CLICOLOR`: If set, its value determines whether ANSI colors are enabled (`1` for enabled, `0` for disabled).
    ///
    /// If none of these variables are set, ANSI coloring is enabled only if the standard output is
    /// a terminal.
    ///
    /// By prioritizing the `UseAnsiColoring` value, we ensure predictable behavior and prevent
    /// conflicts with internal overrides that depend on this configuration.
    pub fn get(self, engine_state: &EngineState) -> bool {
        self.get_for(engine_state, std::io::stdout().is_terminal())
    }

    /// As [`get`](Self::get), for output that does not go to stdout:
    /// `is_terminal` says whether where it goes is a terminal, which decides
    /// `Auto` in place of stdout.
    pub fn get_for(self, engine_state: &EngineState, is_terminal: bool) -> bool {
        self.get_for_with_stack(engine_state, None, is_terminal)
    }

    /// Like [`get_for`](Self::get_for), respecting variables hidden in the current stack.
    /// Call after [`EngineState::merge_env`] so case-insensitive lookup can see
    /// all spellings in the engine's active overlays.
    pub fn get_for_with_stack(
        self,
        engine_state: &EngineState,
        stack: Option<&Stack>,
        is_terminal: bool,
    ) -> bool {
        let is_terminal = match self {
            Self::Auto => is_terminal,
            Self::True => return true,
            Self::False => return false,
        };

        // `FORCE_COLOR`, `NO_COLOR` and `CLICOLOR` are read in any case on every platform, also
        // where names are case-sensitive. There the exact name wins over another spelling.
        let env_var = |name: &str| match stack {
            Some(stack) => stack.get_env_var(engine_state, name),
            None => engine_state.get_env_var(name),
        };
        let color_var = |name: &str| {
            env_var(name).or_else(|| {
                engine_state
                    .env_overlay_names()
                    .rev()
                    .filter_map(|overlay| engine_state.env_vars.get(overlay.as_ref()))
                    .flatten()
                    .filter(|(key, _)| key.as_str().eq_ignore_ascii_case(name))
                    .find_map(|(key, value)| match stack {
                        Some(stack) => stack.get_env_var(engine_state, key.as_str()),
                        None => Some(value),
                    })
            })
        };
        let is_set = |name| {
            color_var(name)
                .and_then(|v| v.coerce_bool().ok())
                .unwrap_or(false)
        };

        if is_set("FORCE_COLOR") {
            return true;
        }

        if is_set("NO_COLOR") {
            return false;
        }

        if let Some(cli_color) = color_var("CLICOLOR")
            && let Ok(cli_color) = cli_color.coerce_bool()
        {
            return cli_color;
        }

        // If the TERM environment variable is set to "dumb", disable ANSI colors
        if let Some(term) = env_var("TERM")
            && term.as_str().ok() == Some("dumb")
        {
            return false;
        }

        is_terminal
    }
}

impl From<bool> for UseAnsiColoring {
    fn from(value: bool) -> Self {
        match value {
            true => Self::True,
            false => Self::False,
        }
    }
}

impl FromValue for UseAnsiColoring {
    fn from_value(v: Value) -> Result<Self, ShellError> {
        if let Ok(v) = v.as_bool() {
            return Ok(v.into());
        }

        #[derive(FromValue)]
        enum UseAnsiColoringString {
            Auto = 0,
            True = 1,
            False = 2,
        }

        Ok(match UseAnsiColoringString::from_value(v)? {
            UseAnsiColoringString::Auto => Self::Auto,
            UseAnsiColoringString::True => Self::True,
            UseAnsiColoringString::False => Self::False,
        })
    }
}

impl UpdateFromValue for UseAnsiColoring {
    fn update<'a>(
        &mut self,
        value: &'a Value,
        path: &mut ConfigPath<'a>,
        errors: &mut ConfigErrors,
    ) {
        let Ok(value) = UseAnsiColoring::from_value(value.clone()) else {
            errors.type_mismatch(path, UseAnsiColoring::expected_type(), value);
            return;
        };

        *self = value;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::Config;

    fn set_env(engine_state: &mut EngineState, name: &str, value: bool) {
        engine_state.add_env_var(name.to_string(), Value::test_bool(value));
    }

    /// Where names are case-sensitive, the exact name wins over another spelling.
    #[cfg(not(windows))]
    #[test]
    fn exact_color_variable_name_wins() {
        let mut engine_state = EngineState::new();
        set_env(&mut engine_state, "no_color", true);
        set_env(&mut engine_state, "NO_COLOR", false);
        assert!(UseAnsiColoring::Auto.get_for(&engine_state, true));
    }

    #[test]
    fn test_use_ansi_coloring_true() {
        let mut engine_state = EngineState::new();
        engine_state.set_config(Config {
            use_ansi_coloring: UseAnsiColoring::True,
            ..Default::default()
        });

        // explicit `True` ignores environment variables
        assert!(
            engine_state
                .get_config()
                .use_ansi_coloring
                .get(&engine_state)
        );

        set_env(&mut engine_state, "clicolor", false);
        assert!(
            engine_state
                .get_config()
                .use_ansi_coloring
                .get(&engine_state)
        );
        set_env(&mut engine_state, "clicolor", true);
        assert!(
            engine_state
                .get_config()
                .use_ansi_coloring
                .get(&engine_state)
        );
        set_env(&mut engine_state, "no_color", true);
        assert!(
            engine_state
                .get_config()
                .use_ansi_coloring
                .get(&engine_state)
        );
        set_env(&mut engine_state, "force_color", true);
        assert!(
            engine_state
                .get_config()
                .use_ansi_coloring
                .get(&engine_state)
        );
    }

    #[test]
    fn test_use_ansi_coloring_false() {
        let mut engine_state = EngineState::new();
        engine_state.set_config(Config {
            use_ansi_coloring: UseAnsiColoring::False,
            ..Default::default()
        });

        // explicit `False` ignores environment variables
        assert!(
            !engine_state
                .get_config()
                .use_ansi_coloring
                .get(&engine_state)
        );

        set_env(&mut engine_state, "clicolor", false);
        assert!(
            !engine_state
                .get_config()
                .use_ansi_coloring
                .get(&engine_state)
        );
        set_env(&mut engine_state, "clicolor", true);
        assert!(
            !engine_state
                .get_config()
                .use_ansi_coloring
                .get(&engine_state)
        );
        set_env(&mut engine_state, "no_color", true);
        assert!(
            !engine_state
                .get_config()
                .use_ansi_coloring
                .get(&engine_state)
        );
        set_env(&mut engine_state, "force_color", true);
        assert!(
            !engine_state
                .get_config()
                .use_ansi_coloring
                .get(&engine_state)
        );
    }

    #[test]
    fn test_use_ansi_coloring_auto() {
        let mut engine_state = EngineState::new();
        engine_state.set_config(Config {
            use_ansi_coloring: UseAnsiColoring::Auto,
            ..Default::default()
        });

        // no environment variables, behavior depends on terminal state
        let is_terminal = std::io::stdout().is_terminal();
        assert_eq!(
            engine_state
                .get_config()
                .use_ansi_coloring
                .get(&engine_state),
            is_terminal
        );

        // `clicolor` determines ANSI behavior if no higher-priority variables are set
        set_env(&mut engine_state, "clicolor", true);
        assert!(
            engine_state
                .get_config()
                .use_ansi_coloring
                .get(&engine_state)
        );

        set_env(&mut engine_state, "clicolor", false);
        assert!(
            !engine_state
                .get_config()
                .use_ansi_coloring
                .get(&engine_state)
        );

        // `no_color` overrides `clicolor` and terminal state
        set_env(&mut engine_state, "no_color", true);
        assert!(
            !engine_state
                .get_config()
                .use_ansi_coloring
                .get(&engine_state)
        );

        // `force_color` overrides everything
        set_env(&mut engine_state, "force_color", true);
        assert!(
            engine_state
                .get_config()
                .use_ansi_coloring
                .get(&engine_state)
        );
    }

    #[test]
    fn test_use_ansi_coloring_auto_term_dumb() {
        let mut engine_state = EngineState::new();
        engine_state.set_config(Config {
            use_ansi_coloring: UseAnsiColoring::Auto,
            ..Default::default()
        });

        // `term` set to "dumb" disables ANSI colors
        engine_state.add_env_var("TERM".to_string(), Value::test_string("dumb"));
        assert!(
            !engine_state
                .get_config()
                .use_ansi_coloring
                .get(&engine_state)
        );
    }
}
