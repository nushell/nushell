use crate::{
    TableOutput, TableTheme, clean_charset, colorize_space_str, string_truncate, string_width,
    string_wrap,
};
use nu_ansi_term::{Color, Style};
use nu_color_config::{Alignment, StyleComputer, TextStyle, lookup_ansi_color_style};
use nu_protocol::{
    Config, FilenameSet, FooterMode, ShellError, Span, TableMode, TrimStrategy, UseAnsiColoring,
    Value, shell_error::generic::GenericError,
};
use nu_utils::terminal_size;
use std::{borrow::Cow, sync::Arc};

pub type NuText = (String, TextStyle);
pub type TableResult = Result<Option<TableOutput>, ShellError>;
pub type StringResult = Result<Option<String>, ShellError>;

pub const INDEX_COLUMN_NAME: &str = "index";

/// Display control characters visibly, borrowing ordinary names unchanged.
pub fn escape_filename_control_chars(name: &str) -> Cow<'_, str> {
    let Some(first) = name.find(char::is_control) else {
        return Cow::Borrowed(name);
    };

    let mut buf = String::with_capacity(name.len() + 5);
    buf.push_str(&name[..first]);
    for c in name[first..].chars() {
        if c.is_control() {
            buf.extend(c.escape_unicode());
        } else {
            buf.push(c);
        }
    }
    Cow::Owned(buf)
}

/// Only whole strings observed in the listing get a display label.
pub fn filename_label<'a>(text: &'a str, names: &FilenameSet) -> Cow<'a, str> {
    if names.contains(text) {
        escape_filename_control_chars(text)
    } else {
        Cow::Borrowed(text)
    }
}

/// Like `Value::to_expanded_string` for viewers that display whole records as
/// text (grid, explicit indexes and reset hooks). Format keys without ever
/// turning the labels into record fields, even when two labels coincide.
pub fn expanded_with_filenames(
    value: &Value,
    separator: &str,
    config: &Config,
    names: &FilenameSet,
) -> String {
    let nested = |value| expanded_with_filenames(value, ", ", config, names);
    match value {
        Value::String { val, .. } => filename_label(val, names).into_owned(),
        Value::Record { val, .. } => format!(
            "{{{}}}",
            val.iter()
                .map(|(key, value)| format!("{}: {}", filename_label(key, names), nested(value)))
                .collect::<Vec<_>>()
                .join(separator)
        ),
        Value::List { vals, .. } => format!(
            "[{}]",
            vals.iter().map(nested).collect::<Vec<_>>().join(separator)
        ),
        _ => value.to_expanded_string(separator, config),
    }
}

pub fn configure_table(
    out: &mut TableOutput,
    config: &Config,
    comp: &StyleComputer,
    mode: TableMode,
) {
    configure_table_with_theme(out, config, comp, mode, load_theme(mode));
}

/// [`configure_table`] with `theme`, the theme of `mode`, which many tables
/// can share.
pub(crate) fn configure_table_with_theme(
    out: &mut TableOutput,
    config: &Config,
    comp: &StyleComputer,
    mode: TableMode,
    theme: impl Into<Arc<TableTheme>>,
) {
    let with_footer = is_footer_needed(config, out);
    // Markup themes must keep the header in its own row to stay valid
    // Markdown/reStructuredText, so never move it onto the separator.
    let is_markup = matches!(mode, TableMode::Markdown | TableMode::Restructured);

    out.table.set_theme(theme);
    out.table
        .set_structure(out.with_index, out.with_header, with_footer);
    out.table.set_trim(config.table.trim.clone());
    out.table
        .set_border_header(config.table.header_on_separator && !is_markup);
    out.table.set_border_color(lookup_separator_color(comp));
    // A background is no markup.
    if !is_markup {
        out.table.set_stripes(row_stripes(config));
    }
}

pub(crate) fn is_footer_needed(config: &Config, out: &TableOutput) -> bool {
    let mut count_rows = out.table.count_rows();
    if config.table.footer_inheritance {
        count_rows = out.count_rows;
    }

    with_footer(config, out.with_header, count_rows)
}

pub fn nu_value_to_string_colored(val: &Value, cfg: &Config, comp: &StyleComputer) -> String {
    let (mut text, style) = nu_value_to_string(val, cfg, comp);

    let is_string = matches!(val, Value::String { .. });
    if is_string {
        text = clean_charset(&text);
    }

    if let Some(color) = style.color_style {
        text = color.paint(text).to_string();
    }

    if is_string {
        colorize_space_str(&mut text, comp);
    }

    text
}

pub fn nu_value_to_string(val: &Value, cfg: &Config, style: &StyleComputer) -> NuText {
    let float_precision = cfg.float_format_precision();
    let text = val.to_abbreviated_string(cfg);
    make_styled_value(text, val, float_precision, style)
}

// todo: Expose a method which returns just style

pub fn nu_value_to_string_clean(val: &Value, cfg: &Config, style_comp: &StyleComputer) -> NuText {
    let (text, style) = nu_value_to_string(val, cfg, style_comp);
    let mut text = clean_charset(&text);
    colorize_space_str(&mut text, style_comp);

    (text, style)
}

pub fn error_sign(text: String, style_computer: &StyleComputer) -> (String, TextStyle) {
    // Though holes are not the same as null, the closure for "empty" is passed a null anyway.

    let style = style_computer.compute("empty", &Value::nothing(Span::unknown()));
    (text, TextStyle::with_style(Alignment::Center, style))
}

pub fn wrap_text(text: &str, width: usize, config: &Config) -> String {
    if width == 0 {
        return String::new();
    }

    match &config.table.trim {
        TrimStrategy::Wrap { try_to_keep_words } => string_wrap(text, width, *try_to_keep_words),
        TrimStrategy::Truncate { suffix } => {
            if string_width(text) <= width {
                return text.to_owned();
            }
            let suffix = suffix.as_deref().unwrap_or("");
            let suffix_width = string_width(suffix);
            text.lines()
                .map(|line| {
                    if string_width(line) <= width {
                        line.to_owned()
                    } else if suffix_width >= width {
                        string_truncate(line, width)
                    } else {
                        format!("{}{}", string_truncate(line, width - suffix_width), suffix)
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
    }
}

pub fn get_header_style(style_computer: &StyleComputer) -> TextStyle {
    TextStyle::with_style(
        Alignment::Center,
        style_computer.compute("header", &Value::string("", Span::unknown())),
    )
}

pub fn get_index_style(style_computer: &StyleComputer) -> TextStyle {
    TextStyle::with_style(
        Alignment::Right,
        style_computer.compute("row_index", &Value::string("", Span::unknown())),
    )
}

pub fn get_leading_trailing_space_style(style_computer: &StyleComputer) -> TextStyle {
    TextStyle::with_style(
        Alignment::Right,
        style_computer.compute(
            "leading_trailing_space_bg",
            &Value::string("", Span::unknown()),
        ),
    )
}

pub fn get_value_style(value: &Value, config: &Config, style_computer: &StyleComputer) -> NuText {
    match value {
        // Float precision is required here.
        Value::Float { val, .. } => (
            format!("{:.prec$}", val, prec = config.float_format_precision()),
            style_computer.style_primitive(value),
        ),
        _ => (
            value.to_abbreviated_string(config),
            style_computer.style_primitive(value),
        ),
    }
}

fn make_styled_value(
    text: String,
    value: &Value,
    float_precision: usize,
    style_computer: &StyleComputer,
) -> NuText {
    match value {
        Value::Float { .. } => {
            // set dynamic precision from config
            let precise_number = match convert_with_precision(&text, float_precision) {
                Ok(num) => num,
                Err(e) => e.to_string(),
            };

            (precise_number, style_computer.style_primitive(value))
        }
        _ => (text, style_computer.style_primitive(value)),
    }
}

fn convert_with_precision(val: &str, precision: usize) -> Result<String, ShellError> {
    // vall will always be a f64 so convert it with precision formatting
    let val_float = match val.trim().parse::<f64>() {
        Ok(f) => f,
        Err(e) => {
            return Err(ShellError::Generic(
                GenericError::new_internal(format!("error converting string [{}] to f64", val), "")
                    .with_help(e.to_string()),
            ));
        }
    };
    Ok(format!("{val_float:.precision$}"))
}

pub fn load_theme(mode: TableMode) -> TableTheme {
    match mode {
        TableMode::Basic => TableTheme::basic(),
        TableMode::Thin => TableTheme::thin(),
        TableMode::Light => TableTheme::light(),
        TableMode::Compact => TableTheme::compact(),
        TableMode::Frameless => TableTheme::frameless(),
        TableMode::WithLove => TableTheme::with_love(),
        TableMode::CompactDouble => TableTheme::compact_double(),
        TableMode::Rounded => TableTheme::rounded(),
        TableMode::Reinforced => TableTheme::reinforced(),
        TableMode::Heavy => TableTheme::heavy(),
        TableMode::None => TableTheme::none(),
        TableMode::Psql => TableTheme::psql(),
        TableMode::Markdown => TableTheme::markdown(),
        TableMode::Dots => TableTheme::dots(),
        TableMode::Restructured => TableTheme::restructured(),
        TableMode::AsciiRounded => TableTheme::ascii_rounded(),
        TableMode::BasicCompact => TableTheme::basic_compact(),
        TableMode::Single => TableTheme::single(),
        TableMode::Double => TableTheme::double(),
    }
}

fn lookup_separator_color(style_computer: &StyleComputer) -> nu_ansi_term::Style {
    style_computer.compute("separator", &Value::nothing(Span::unknown()))
}

/// The backgrounds of the data rows of a striped table: of the first row and
/// every other one after it, then of the rows between them. `None` is the
/// background the terminal already has.
pub type RowStripes = [Option<Style>; 2];

/// The backgrounds of the rows of a table: none when tables are not striped.
///
/// Without `row_stripe_alt` (see `stripe_colors`), it is made from
/// `row_stripe_bg` and `table.stripe_blend` (see `stripe_over`), which takes
/// a `row_stripe_bg` given as "#rrggbb": the rows between have no background of
/// their own otherwise.
pub fn row_stripes(config: &Config) -> RowStripes {
    let Some((bg, alt)) = stripe_colors(config) else {
        return [None; 2];
    };
    let alt = alt.or_else(|| {
        let Some(Color::Rgb(red, green, blue)) = bg else {
            return None;
        };
        let background = [red, green, blue];
        Some(stripe_over(background, config.table.stripe_blend as f32))
    });
    [bg, alt].map(|color| color.map(|color| Style::new().on(color)))
}

/// The colors `color_config` sets, or `None` when tables are not striped, which
/// is when `table.striped` is off, or colors are: `row_stripe_bg` for the first
/// row and every other one, `row_stripe_alt` for the rows between.
fn stripe_colors(config: &Config) -> Option<(Option<Color>, Option<Color>)> {
    if !config.table.striped || config.use_ansi_coloring == UseAnsiColoring::False {
        return None;
    }

    let color = |key: &str| {
        let color = config.color_config.get(key)?.as_str().ok()?;
        lookup_ansi_color_style(color).foreground
    };
    Some((color("row_stripe_bg"), color("row_stripe_alt")))
}

/// The stripe that stands out from `background`: white laid over a dark
/// background, black over a light one, at `opacity` (from 0 to 1).
///
/// The background is dark when white contrasts with it more than black does,
/// by the WCAG 2 contrast ratio. The overlay is composited "source over" on
/// the sRGB values, as CSS does for a translucent color.
fn stripe_over(background: [u8; 3], opacity: f32) -> Color {
    /// The relative luminance at which black and white contrast the same.
    const MIDDLE_LUMINANCE: f32 = 0.179;

    let linear = |channel: u8| {
        let channel = f32::from(channel) / 255.0;
        if channel <= 0.04045 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    };
    let [red, green, blue] = background;
    let luminance = 0.2126 * linear(red) + 0.7152 * linear(green) + 0.0722 * linear(blue);
    let overlay = if luminance > MIDDLE_LUMINANCE {
        0.0
    } else {
        255.0
    };

    let mix = |channel: u8| {
        let channel = f32::from(channel);
        (channel + (overlay - channel) * opacity).round() as u8
    };
    Color::Rgb(mix(red), mix(green), mix(blue))
}

fn with_footer(config: &Config, with_header: bool, count_records: usize) -> bool {
    with_header && need_footer(config, count_records as u64)
}

fn need_footer(config: &Config, count_records: u64) -> bool {
    match config.footer_mode {
        // Only show the footer if there are more than RowCount rows
        FooterMode::RowCount(limit) => count_records > limit,
        // Always show the footer
        FooterMode::Always => true,
        // Never show the footer
        FooterMode::Never => false,
        // Calculate the screen height and row count, if screen height is larger than row count, don't show footer
        FooterMode::Auto => {
            let (_width, height) = match terminal_size() {
                Ok((w, h)) => (w as u64, h as u64),
                _ => (0, 0),
            };
            height <= count_records
        }
    }
}

pub fn check_value(value: &Value) -> Result<(), ShellError> {
    match value {
        Value::Error { error, .. } => Err(*error.clone()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_filename_control_chars_renders_control_chars_visibly() {
        // Normal filenames pass through unchanged (zero-copy borrow)
        assert!(matches!(
            escape_filename_control_chars("hello.txt"),
            Cow::Borrowed("hello.txt")
        ));
        // ESC (0x1b) is escaped to its unicode representation
        assert_eq!(escape_filename_control_chars("hooks\x1bE"), "hooks\\u{1b}E");
        // NUL byte
        assert_eq!(
            escape_filename_control_chars("file\x00name"),
            "file\\u{0}name"
        );
        // Multiple control characters
        assert_eq!(
            escape_filename_control_chars("\x01a\x02b"),
            "\\u{1}a\\u{2}b"
        );
    }

    #[test]
    fn stripe_is_lighter_on_dark_and_darker_on_light() {
        assert_eq!(
            stripe_over([0x28, 0x2c, 0x34], 0.08),
            Color::Rgb(57, 61, 68)
        );
        assert_eq!(stripe_over([0, 0, 0], 0.08), Color::Rgb(20, 20, 20));
        assert_eq!(
            stripe_over([255, 255, 255], 0.08),
            Color::Rgb(235, 235, 235)
        );
        // Mid gray is light by contrast: black stands out more on it than white.
        assert_eq!(
            stripe_over([128, 128, 128], 0.08),
            Color::Rgb(118, 118, 118)
        );
        // From the background itself to the white or black laid over it.
        assert_eq!(
            stripe_over([0x28, 0x2c, 0x34], 0.0),
            Color::Rgb(0x28, 0x2c, 0x34)
        );
        assert_eq!(
            stripe_over([0x28, 0x2c, 0x34], 0.16),
            Color::Rgb(74, 78, 84)
        );
        assert_eq!(
            stripe_over([0x28, 0x2c, 0x34], 1.0),
            Color::Rgb(255, 255, 255)
        );
    }
}
