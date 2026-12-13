//! `tui` parent command and each `tui *` subcommand.

mod bind;
mod r#box;
mod button;
mod context;
mod debug;
mod image;
mod label;
mod log;
mod menu;
mod preview;
mod progress;
mod run;
mod search;
mod select;
mod split;
mod tab;
mod table;
mod textbox;
mod theme;
mod tree;

use crate::app::{TuiApp, tui_type};
use crate::image::{ImageFit, ImageOptions};
use crate::widget::{Size, Source, Widget, WidgetKind};
use nu_engine::{command_prelude::*, get_full_help};
use nu_protocol::engine::Closure;
use nu_protocol::{PipelineData, Spanned, TableMode, Type, shell_error::generic::GenericError};
use nu_utils::NuCow;

pub use bind::TuiBind;
pub use r#box::TuiBox;
pub use button::TuiButton;
pub use context::TuiContext;
pub use debug::TuiDebug;
pub use image::TuiImage;
pub use label::TuiLabel;
pub use log::TuiLog;
pub use menu::TuiMenu;
pub use preview::TuiPreview;
pub use progress::TuiProgress;
pub use run::TuiRun;
pub use search::TuiSearch;
pub use select::TuiSelect;
pub use split::TuiSplit;
pub use tab::TuiTab;
pub use table::TuiTable;
pub use textbox::TuiTextBox;
pub use theme::TuiTheme;
pub use tree::TuiTree;

pub(super) fn empty_tui() -> Type {
    tui_type()
}

/// Input/output types shared by every builder: start a TUI from nothing,
/// extend one, or start one from piped data. The output is always a `tui`
/// value; a piped stream rides in it unread.
pub(super) fn builder_io_types() -> Vec<(Type, Type)> {
    vec![
        (Type::Nothing, empty_tui()),
        (empty_tui(), empty_tui()),
        (Type::Any, empty_tui()),
    ]
}

/// Flags every builder takes.
pub(super) fn common_flags(sig: Signature) -> Signature {
    sig.named("id", SyntaxShape::String, "Widget id.", None)
        .switch("focus", "Start with this widget focused.", None)
}

/// `--title` for widgets drawn in a titled border. It replaces the
/// widget's name (`table`, `log`, ...); counts and state after the name stay.
/// `tui preview` has no fixed name: its border shows the previewed file, so
/// `--title` goes in front and the file name follows in parentheses.
pub(super) fn title_flag(sig: Signature) -> Signature {
    sig.named(
        "title",
        SyntaxShape::String,
        "Border title, in place of the widget's name. Counts, state, or the previewed file follow in parentheses.",
        None,
    )
}

/// `--border` for widgets drawn in a border: the outline of a
/// `table --theme` (`rounded`, `double`, `heavy`, ...). It completes the
/// `table --theme` names a tui border accepts.
pub(super) fn border_flag(sig: Signature) -> Signature {
    let names = TableMode::tui_border_names().map(String::from).collect();
    sig.param(
        Flag::new("border")
            .arg(SyntaxShape::String)
            .desc("Border lines, named like `table --theme` (rounded, double, heavy, ...).")
            .completion(Completion::List(NuCow::Owned(names))),
    )
}

/// Flags for widgets that can show an image: how it is sized in its pane.
pub(super) fn image_flags(sig: Signature) -> Signature {
    let fits = ImageFit::NAMES.map(String::from).to_vec();
    sig.param(
        Flag::new("image-fit")
            .arg(SyntaxShape::String)
            .desc("How an image is sized in its pane: fit (shrink to the pane, never grow), scale (fill the pane), crop (one pixel per pixel, clipped). Default: fit.")
            .completion(Completion::List(NuCow::Owned(fits))),
    )
    .named(
        "image-width",
        SyntaxShape::OneOf(vec![SyntaxShape::Int, SyntaxShape::String]),
        "Widest an image may be: cells, or a percentage of the pane like \"50%\".",
        None,
    )
    .named(
        "image-height",
        SyntaxShape::OneOf(vec![SyntaxShape::Int, SyntaxShape::String]),
        "Tallest an image may be: cells, or a percentage of the pane like \"50%\".",
        None,
    )
}

/// Read the [`image_flags`].
pub(super) fn image_options(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
) -> Result<ImageOptions, ShellError> {
    let fit = match call.get_flag::<Spanned<String>>(engine_state, stack, "image-fit")? {
        None => ImageFit::default(),
        Some(name) => ImageFit::parse(&name.item).ok_or_else(|| ShellError::InvalidValue {
            valid: format!("one of {}", ImageFit::NAMES.join(", ")),
            actual: name.item,
            span: name.span,
        })?,
    };
    let cap = |name: &str, stack: &mut Stack| -> Result<Option<Size>, ShellError> {
        let Some(value) = call.get_flag::<Value>(engine_state, stack, name)? else {
            return Ok(None);
        };
        // `parse_size` also takes split sizes (`1fr`, `min:10`), which mean
        // nothing for a cap, and clamps a negative int to 0 cells.
        match parse_size(&value) {
            Ok(size @ (Size::Length(1..) | Size::Percent(1..))) => Ok(Some(size)),
            _ => Err(ShellError::InvalidValue {
                valid: "cells or a percentage above 0, like 40 or \"50%\"".into(),
                actual: value.to_abbreviated_string(engine_state.get_config()),
                span: value.span(),
            }),
        }
    };
    let max_width = cap("image-width", stack)?;
    let max_height = cap("image-height", stack)?;
    Ok(ImageOptions {
        fit,
        max_width,
        max_height,
    })
}

/// Flags for widgets that show data and can follow another widget.
pub(super) fn data_flags(sig: Signature) -> Signature {
    common_flags(sig)
        .named(
            "data",
            SyntaxShape::Any,
            "Data for this widget alone, instead of the outer pipeline's. Not with --from or a closure.",
            None,
        )
        .named(
            "from",
            SyntaxShape::String,
            "Id of the table, tree, or select whose highlighted row drives this widget.",
            None,
        )
}

/// Flags for widgets with a highlighted row.
pub(super) fn selectable_flags(sig: Signature) -> Signature {
    data_flags(sig)
        .named(
            "on-select",
            SyntaxShape::Closure(Some(vec![SyntaxShape::Any])),
            "Hook run when the highlighted row changes; receives the state record.",
            None,
        )
        .switch(
            "multi",
            "Space toggles rows; the selection is the checked rows.",
            Some('m'),
        )
}

pub(super) fn with_app(
    call: &Call,
    input: PipelineData,
    f: impl FnOnce(&mut TuiApp) -> Result<(), ShellError>,
) -> Result<PipelineData, ShellError> {
    let mut app = TuiApp::from_input(input);
    f(&mut app)?;
    Ok(app.into_pipeline_data(call.head))
}

/// A list of strings, or a single string, from a value.
pub(super) fn strings_from_value(val: Value) -> Result<Vec<String>, ShellError> {
    match val {
        Value::List { vals, .. } => vals
            .into_iter()
            .map(|v| match v {
                Value::String { val, .. } => Ok(val),
                other => Err(ShellError::TypeMismatch {
                    err_message: format!("expected string, found {}", other.get_type()),
                    span: other.span(),
                }),
            })
            .collect(),
        Value::String { val, .. } => Ok(vec![val]),
        other => Err(ShellError::TypeMismatch {
            err_message: format!(
                "expected string or list of strings, found {}",
                other.get_type()
            ),
            span: other.span(),
        }),
    }
}

pub(super) fn flag_strings(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
    name: &str,
) -> Result<Vec<String>, ShellError> {
    match call.get_flag::<Value>(engine_state, stack, name)? {
        Some(val) => strings_from_value(val),
        None => Ok(Vec::new()),
    }
}

/// Read a size list, or a single size supplied through a dynamically typed value.
pub(super) fn flag_sizes(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
    name: &str,
) -> Result<Vec<Size>, ShellError> {
    match call.get_flag::<Value>(engine_state, stack, name)? {
        Some(Value::List { vals, .. }) => vals.iter().map(parse_size).collect(),
        Some(value) => Ok(vec![parse_size(&value)?]),
        None => Ok(Vec::new()),
    }
}

/// Parse a layout size: an int is cells, `"30%"`, `"1fr"`, `"min:10"`,
/// `"max:40"`.
pub(crate) fn parse_size(value: &Value) -> Result<Size, ShellError> {
    let bad = |what: &str| ShellError::TypeMismatch {
        err_message: format!(
            "expected a size like 12, \"30%\", \"1fr\", \"min:10\" or \"max:40\", found {what}"
        ),
        span: value.span(),
    };
    match value {
        Value::Int { val, .. } => Ok(Size::Length((*val).clamp(0, u16::MAX as i64) as u16)),
        Value::String { val, .. } => {
            let s = val.trim().to_ascii_lowercase();
            let num = |t: &str| t.trim().parse::<u16>().map_err(|_| bad(val));
            if let Some(p) = s.strip_suffix('%') {
                Ok(Size::Percent(num(p)?.min(100)))
            } else if let Some(f) = s.strip_suffix("fr") {
                Ok(Size::Fill(if f.is_empty() { 1 } else { num(f)?.max(1) }))
            } else if let Some(m) = s.strip_prefix("min:") {
                Ok(Size::Min(num(m)?))
            } else if let Some(m) = s.strip_prefix("max:") {
                Ok(Size::Max(num(m)?))
            } else {
                Ok(Size::Length(num(&s)?))
            }
        }
        other => Err(bad(&other.get_type().to_string())),
    }
}

/// Positional text, or a scalar string piped in as the first widget's input.
pub(super) fn consume_text_arg(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
    app: &mut TuiApp,
    required: bool,
    what: &str,
) -> Result<String, ShellError> {
    if let Some(text) = call.opt::<String>(engine_state, stack, 0)? {
        return Ok(text);
    }
    if app.widgets.is_empty()
        && let Value::String { val, .. } = &app.data
    {
        let text = val.clone();
        app.data = Value::nothing(call.head);
        return Ok(text);
    }
    if required {
        Err(ShellError::MissingParameter {
            param_name: what.into(),
            span: call.head,
        })
    } else {
        Ok(String::new())
    }
}

/// The children list of `tui split` / `tui box` / `tui tab`: `tui` values
/// built in parentheses, e.g. `[(tui table) (tui preview)]`. A child may
/// carry its own data (`(ls | tui table)`); chrome and pages may not nest.
pub(super) fn children_from_values(values: Vec<Value>) -> Result<Vec<TuiApp>, ShellError> {
    let mut out = Vec::new();
    for value in values {
        let Some(child) = TuiApp::from_value(&value) else {
            return Err(ShellError::TypeMismatch {
                err_message: format!(
                    "expected a tui value, found {}. Build children inside parentheses: \
                     [(tui table) (tui preview)]. To give a child its own rows, pipe a \
                     list or stream into it or pass --data",
                    value.get_type()
                ),
                span: value.span(),
            });
        };
        if let Some(bad) = child.iter().find(|w| {
            (w.kind.is_chrome() && !matches!(w.kind, WidgetKind::Search(_)))
                || matches!(w.kind, WidgetKind::Tab(_))
        }) {
            let what = if matches!(bad.kind, WidgetKind::Tab(_)) {
                "`tui tab` is a page and cannot be nested; use `tui box` for a titled group"
                    .to_string()
            } else {
                format!(
                    "`{}` is top-level chrome and cannot be nested; add it to the outer pipeline",
                    bad.kind.type_name()
                )
            };
            return Err(ShellError::IncompatibleParametersSingle {
                msg: what,
                span: value.span(),
            });
        }
        if !child.binds.is_empty() {
            return Err(ShellError::IncompatibleParametersSingle {
                msg: "`tui bind` applies to the whole TUI; add it to the outer pipeline".into(),
                span: value.span(),
            });
        }
        out.push(child.clone());
    }
    Ok(out)
}

/// `--size [width height]` as a pair of ints.
pub(super) fn size_flag(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
) -> Result<Option<(i64, i64)>, ShellError> {
    let Some(value) = call.get_flag::<Value>(engine_state, stack, "size")? else {
        return Ok(None);
    };
    let span = value.span();
    let bad = || ShellError::TypeMismatch {
        err_message: "expected [width height], two ints".into(),
        span,
    };
    let vals = value.as_list().map_err(|_| bad())?;
    match vals {
        [w, h] => Ok(Some((
            w.as_int().map_err(|_| bad())?,
            h.as_int().map_err(|_| bad())?,
        ))),
        _ => Err(bad()),
    }
}

/// Current directory for resolving relative paths in previews and tree walks.
pub(super) fn session_cwd(engine_state: &EngineState, stack: &Stack) -> std::path::PathBuf {
    engine_state
        .cwd_as_string(Some(stack))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
}

/// Append a widget, reading the flags common to builders: `--id`, for
/// bordered widgets `--title` (which must not be empty) and `--border`,
/// and for data widgets `--data`, `--from`, `--on-select`. `source_closure` is the
/// positional closure that turns the source row into this widget's data.
/// `own_value` is the name and span of a builder flag that, like `--data`,
/// sets what the widget shows (`tui progress --value`); neither can be
/// combined with `--from` or a source closure.
#[allow(clippy::too_many_arguments)]
pub(super) fn push_widget(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
    app: &mut TuiApp,
    kind: WidgetKind,
    children: Vec<TuiApp>,
    source_closure: Option<Closure>,
    own_value: Option<(&str, Span)>,
) -> Result<(), ShellError> {
    let requested: Option<String> = call.get_flag(engine_state, stack, "id")?;
    // Only a string is a border title: `tui label` keeps a deprecated
    // `--title` switch (a bool) until 0.118.0.
    let title = match call.get_flag::<Value>(engine_state, stack, "title")? {
        Some(Value::String { val, .. }) if !val.is_empty() => Some(val),
        Some(empty @ Value::String { .. }) => {
            return Err(ShellError::Generic(GenericError::new(
                "empty --title",
                "a border title needs text; leave out --title to keep the widget's name",
                empty.span(),
            )));
        }
        _ => None,
    };
    let (id, auto_id) = app.next_id(kind.type_name(), requested, call.head)?;
    let children = app.adopt_children(children, &id, call.head)?;
    let from: Option<String> = call.get_flag(engine_state, stack, "from")?;
    let source = (from.is_some() || source_closure.is_some()).then_some(Source {
        from,
        closure: source_closure,
        span: call.head,
    });
    let data: Option<Value> = call.get_flag(engine_state, stack, "data")?;
    let own = data
        .as_ref()
        .map(|data| ("--data", data.span()))
        .or(own_value);
    if let (Some((flag, span)), Some(_)) = (own, &source) {
        // A widget shows its own data before what its source gives, so the
        // source would never appear.
        return Err(ShellError::IncompatibleParametersSingle {
            msg: format!("use either {flag} or --from/a closure, not both"),
            span,
        });
    }
    app.push(Widget {
        id,
        auto_id,
        kind,
        children,
        data,
        stream: None,
        source,
        on_select: call.get_flag(engine_state, stack, "on-select")?,
        focus: call.has_flag(engine_state, stack, "focus")?,
        title,
        border: call
            .get_flag::<Value>(engine_state, stack, "border")?
            .map(|value| crate::theme::parse_border(&value))
            .transpose()?,
    });
    Ok(())
}

#[derive(Clone)]
pub struct Tui;

impl Command for Tui {
    fn name(&self) -> &str {
        "tui"
    }

    fn description(&self) -> &str {
        "Build interactive terminal UIs by composing `tui` subcommands."
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message.\n\
         \n\
         Builders (`tui table`, `tui split`, ...) append widgets to a `tui` value. `tui run` shows it and returns one record: `{action, focused, selected, page, values, rows, live, context}`, where `values` holds every widget's state by id. `tui debug` returns the same record plus the painted `screen` and the resolved layout, for scripts and tests.\n\
         \n\
         Data: a value piped into a builder is the shared data list. Builders never read a stream: a list stream, a range, or an external command's output is kept in the `tui` value and read while the TUI runs, so its rows appear as they are produced (`1.. | each {|n| sleep 1sec; $n} | tui log`). A stream keeps its newest 100k rows (older rows are dropped in batches, so up to 12.5k more may show). When the TUI closes, a stream still producing is stopped: an external command piped straight into a builder at once, and one behind other commands (`^tail -f app.log | lines | tui log`) at once in an interactive shell, elsewhere the next time it writes. Nushell code in a stream (an `each` closure) finishes the row it is on, and what it prints while the TUI runs lands on the TUI's screen. A `tui` value saved with `let` reads its stream the first time it runs; if that run read it to the end, later runs show the same rows. A widget can have its own rows with `--data`, or by piping into it inside a container's child list: `tui split [(ls | tui table) (ps | tui table)]`. A widget can also follow the highlighted row of a table, tree, or select. A closure on `tui table`, `tree`, `log`, `progress`, or `label` turns that row into what the widget shows, and `--from <id>` picks which one to follow; without it the widget follows the focused one, else the nearest, else one on another tab page, but never one that follows it back. `--from` without a closure shows the row itself. A widget with nothing to follow is an error when the TUI starts, and `--data` cannot be combined with `--from` or a closure.\n\
         \n\
         Hooks: `tui bind`, menu actions, `tui button`, `--on-select`, and the `tui run` refresh closure all receive the state record and may return nothing, a new data list, `{action: submit|quit, selected: ...}`, or `{action: select, index: 7}` to move a table, tree, or select's highlight (`id` names the list, else the focused one; `data` replaces the data list first). A new data list replaces the shared data for the rest of the run: a piped stream no longer adds to it. `tui context` gives the app a record hooks read as `$state.context` and write with `{action: context, value: {...}}`, the state that is not in any widget.\n\
         \n\
         Layout: `tui split --sizes [30% 1fr]` arranges children; `tui box` groups them with a border; `tui tab` makes a page. Bordered widgets take `--title` to rename their border (`tui table --title files` shows `files (12)`); `tui label --titlebar` fills the bar at the top. Colors come from `$env.config.tui`, and `tui theme` lays a TUI's own over them; `--border` on a widget or `$env.config.tui.border_type` picks its border lines by `table --theme` name (`rounded`, `double`, `heavy`, ...)."
    }

    fn signature(&self) -> Signature {
        Signature::build("tui")
            .category(Category::Viewers)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["ratatui", "interactive", "popup", "terminal"]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "List the TUI subcommands",
                example: "tui | str contains 'tui debug'",
                result: Some(Value::test_bool(true)),
            },
            Example {
                description: "Render an empty TUI headlessly and inspect its screen",
                example: "tui debug | get screen | describe",
                result: Some(Value::test_string("string")),
            },
            Example {
                description: "Build a text box, submit it, and read the selection",
                example: "tui textbox --value Ada | tui debug --keys enter | get selected",
                result: Some(Value::test_string("Ada")),
            },
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(Value::string(
            get_full_help(self, engine_state, stack, call.head),
            call.head,
        )
        .into_pipeline_data())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_parse_every_form() {
        assert_eq!(
            parse_size(&Value::test_int(12)).ok(),
            Some(Size::Length(12))
        );
        assert_eq!(
            parse_size(&Value::test_string("30%")).ok(),
            Some(Size::Percent(30))
        );
        assert_eq!(
            parse_size(&Value::test_string("2fr")).ok(),
            Some(Size::Fill(2))
        );
        assert_eq!(
            parse_size(&Value::test_string("fr")).ok(),
            Some(Size::Fill(1))
        );
        assert_eq!(
            parse_size(&Value::test_string("min:10")).ok(),
            Some(Size::Min(10))
        );
        assert!(parse_size(&Value::test_string("wide")).is_err());
    }

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(super::Tui)
    }
}
