use devicons::icon_for_file;
use lscolors::{LsColors, Style};
use nu_color_config::lookup_ansi_color_style;
use nu_engine::{command_prelude::*, env_to_string};
use nu_protocol::shell_error::generic::GenericError;
use nu_protocol::{Config, FilenameSet};
use nu_table::common::{expanded_with_filenames, filename_label};
use nu_term_grid::grid::{Alignment, Cell, Direction, Filling, Grid, GridOptions};
use nu_utils::{get_ls_colors_cached, terminal_size};
use std::borrow::Cow;
use std::path::Path;
use std::sync::Arc;

#[derive(Clone)]
pub struct Griddle;

impl Command for Griddle {
    fn name(&self) -> &str {
        "grid"
    }

    fn description(&self) -> &str {
        "Renders the output to a textual terminal grid."
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("grid")
            .input_output_type(Type::List(Box::new(Type::Any)), Type::String)
            .optional(
                "column",
                SyntaxShape::CellPath,
                "Format this column in a grid.",
            )
            .named(
                "width",
                SyntaxShape::Int,
                "Number of terminal columns wide (not output columns).",
                Some('w'),
            )
            .switch("color", "Draw output with color.", Some('c'))
            .switch(
                "icons",
                "Draw output with icons (assumes nerd font is used).",
                Some('i'),
            )
            .named(
                "separator",
                SyntaxShape::String,
                "Character to separate grid with.",
                Some('s'),
            )
            .category(Category::Viewers)
    }

    fn extra_description(&self) -> &str {
        "The `grid` command creates a concise gridded layout for the input. It
prints every item of the list in a grid layout. For tables or list
containing records, it will look for a 'name' column by default; if
the 'name' column is missing, the entire record is rendered instead."
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let cell_path: Option<CellPath> = call.opt(engine_state, stack, 0)?;
        let width_param: Option<i64> = call.get_flag(engine_state, stack, "width")?;
        let color_param: bool = call.has_flag(engine_state, stack, "color")?;
        let separator_param: Option<String> = call.get_flag(engine_state, stack, "separator")?;
        let icons_param: bool = call.has_flag(engine_state, stack, "icons")?;
        let config = &stack.get_config(engine_state);
        let use_color: bool = color_param && config.use_ansi_coloring.get(engine_state);
        let ls_colors = if use_color {
            let env_str = match stack.get_env_var(engine_state, "LS_COLORS") {
                Some(v) => Some(env_to_string("LS_COLORS", v, engine_state, stack)?),
                None => None,
            };
            Some(get_ls_colors_cached(env_str.as_deref()))
        } else {
            None
        };
        let cwd = engine_state.cwd(Some(stack))?;
        let filenames = input.metadata_ref().and_then(|m| m.filenames.clone());

        let items = match input {
            PipelineData::Value(Value::List { vals, .. }, ..) => {
                convert_to_list(vals, cell_path, config, filenames.as_deref())?
            }
            PipelineData::ListStream(stream, ..) => {
                convert_to_list(stream, cell_path, config, filenames.as_deref())?
            }
            other => return Ok(other),
        };
        create_grid_output(
            items,
            call,
            width_param,
            ls_colors,
            separator_param,
            icons_param,
            cwd.as_ref(),
        )
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Render a simple list to a grid",
                example: "[1 2 3 a b c] | grid",
                result: Some(Value::test_string("1 │ 2 │ 3 │ a │ b │ c\n")),
            },
            Example {
                description: "The above example is the same as:",
                example: "[1 2 3 a b c] | wrap name | grid name",
                result: Some(Value::test_string("1 │ 2 │ 3 │ a │ b │ c\n")),
            },
            Example {
                description: "Render a list of records to a grid",
                example: "[{name: 'A', v: 1} {name: 'B', v: 2} {name: 'C', v: 3}] | grid name",
                result: Some(Value::test_string("A │ B │ C\n")),
            },
            Example {
                description: "Render a table with 'name' column in it to a grid",
                example: "[[name patch]; [0.1.0 false] [0.1.1 true] [0.2.0 false]] | grid name",
                result: Some(Value::test_string("0.1.0 │ 0.1.1 │ 0.2.0\n")),
            },
            Example {
                description: "Render a table with 'name' column in it to a grid with icons and colors",
                example: "ls | grid --icons --color name",
                result: None,
            },
        ]
    }
}

#[allow(clippy::too_many_arguments)]
fn create_grid_output(
    items: Vec<(String, Option<String>)>,
    call: &Call,
    width_param: Option<i64>,
    ls_colors: Option<Arc<LsColors>>,
    separator_param: Option<String>,
    icons_param: bool,
    cwd: &Path,
) -> Result<PipelineData, ShellError> {
    let cols = if let Some(col) = width_param {
        col as u16
    } else if let Ok((w, _h)) = terminal_size() {
        w
    } else {
        80u16
    };
    let sep = if let Some(separator) = separator_param {
        separator
    } else {
        " │ ".to_string()
    };

    let mut grid = Grid::new(GridOptions {
        direction: Direction::TopToBottom,
        filling: Filling::Text(sep),
    });

    for (value, original) in items {
        // Never look up an escaped label as a path.
        let path = (icons_param || ls_colors.is_some()).then(|| {
            if let Some(original) = original {
                cwd.join(original)
            } else {
                cwd.join(nu_utils::strip_ansi_unlikely(&value).as_ref())
            }
        });
        if let (Some(ls_colors), Some(path)) = (ls_colors.as_deref(), &path) {
            if icons_param {
                let file_icon = icon_for_file(path, &None);
                let ls_colors_style = ls_colors.style_for_path(path);
                let icon_style = lookup_ansi_color_style(file_icon.color);

                let ansi_style = ls_colors_style
                    .map(Style::to_nu_ansi_term_style)
                    .unwrap_or_default();

                let item = format!(
                    "{} {}",
                    icon_style.paint(String::from(file_icon.icon)),
                    ansi_style.paint(value)
                );

                let mut cell = Cell::from(item);
                cell.alignment = Alignment::Left;
                grid.add(cell);
            } else {
                let style = ls_colors.style_for_path(path);
                let ansi_style = style.map(Style::to_nu_ansi_term_style).unwrap_or_default();
                let mut cell = Cell::from(ansi_style.paint(value).to_string());
                cell.alignment = Alignment::Left;
                grid.add(cell);
            }
        } else if let Some(path) = path {
            let file_icon = icon_for_file(&path, &None);
            let item = format!("{} {}", String::from(file_icon.icon), value);
            let mut cell = Cell::from(item);
            cell.alignment = Alignment::Left;
            grid.add(cell);
        } else {
            let mut cell = Cell::from(value);
            cell.alignment = Alignment::Left;
            grid.add(cell);
        }
    }

    if let Some(grid_display) = grid.fit_into_width(cols as usize) {
        Ok(Value::string(grid_display.to_string(), call.head).into_pipeline_data())
    } else {
        Err(ShellError::Generic(
            GenericError::new(
                format!("Couldn't fit grid into {cols} columns"),
                "too few columns to fit the grid into",
                call.head,
            )
            .with_help("try rerunning with a different --width"),
        ))
    }
}

/// Converts items to labels, retaining the original filename when escaping changed it.
///
/// This function supports two evaluation paths depending on the presence of a cell path:
///
/// - **Explicit Path:** If a `cell_path` is specified (e.g., `ls | grid name`), it extracts the
///   value at that inner path for every item.
/// - **Implicit Fallback:** If no path is provided (e.g., `ls | grid`), it checks if the item is
///   a `Value::Record`. If the record contains a `"name"` column, it extracts that value;
///   otherwise, it falls back to processing the item as-is.
///
/// # Errors
///
/// Returns a `ShellError` if any item evaluates to a `Value::Error`, or if a provided
/// `cell_path` fails to resolve against the data structure.
fn convert_to_list(
    iter: impl IntoIterator<Item = Value>,
    cell_path: Option<CellPath>,
    config: &Config,
    filenames: Option<&FilenameSet>,
) -> Result<Vec<(String, Option<String>)>, ShellError> {
    iter.into_iter()
        .map(|item| {
            let value = if let Some(path) = &cell_path {
                item.follow_cell_path(&path.members)?
            } else if let Value::Record { val, .. } = &item {
                Cow::Borrowed(val.get("name").unwrap_or(&item))
            } else {
                Cow::Owned(item)
            };
            if let Value::Error { error, .. } = value.as_ref() {
                return Err(*error.clone());
            }
            if let Some(names) = filenames.filter(|names| !names.is_empty()) {
                if let Value::String { val, .. } = value.as_ref() {
                    if let Cow::Owned(label) = filename_label(val, names) {
                        return Ok((label, Some(val.clone())));
                    }
                } else {
                    return Ok((expanded_with_filenames(&value, ", ", config, names), None));
                }
            }
            let label = match value {
                Cow::Owned(Value::String { val, .. }) => val,
                value => value.to_expanded_string(", ", config),
            };
            Ok((label, None))
        })
        .collect()
}
#[cfg(test)]
mod test {
    #[test]
    fn test_examples() -> nu_test_support::Result {
        use super::Griddle;
        nu_test_support::test().examples(Griddle)
    }
}
