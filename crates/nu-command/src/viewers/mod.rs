mod griddle;
mod paged_stream;
mod search_highlight;
mod table;

use nu_protocol::{FromValue, ShellError, Type, Value};

pub use griddle::Griddle;
pub(crate) use search_highlight::SearchHighlighter;
pub use table::Table;
pub(crate) use table::render_value_as_plain_table_text;

/// Color palette theme passed to `devicons::icon_for_file`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum IconTheme {
    #[default]
    Dark,
    Light,
}

impl IconTheme {
    /// Valid `--icon-theme` flag values for completions.
    const NAMES: &'static [&'static str] = &["dark", "light"];

    /// Convert to the `Option<devicons::Theme>` expected by `devicons::icon_for_file`.
    fn to_devicons(self) -> Option<devicons::Theme> {
        match self {
            Self::Dark => Some(devicons::Theme::Dark),
            Self::Light => Some(devicons::Theme::Light),
        }
    }
}

impl FromValue for IconTheme {
    fn from_value(v: Value) -> Result<Self, ShellError> {
        let span = v.span();
        let value = String::from_value(v)?;
        match value.to_ascii_lowercase().as_str() {
            "dark" => Ok(Self::Dark),
            "light" => Ok(Self::Light),
            _ => Err(ShellError::InvalidValue {
                valid: "'dark' or 'light'".into(),
                actual: format!("'{value}'"),
                span,
            }),
        }
    }

    fn expected_type() -> Type {
        Type::String
    }
}
