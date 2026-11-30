use nu_color_config::StyleComputer;
use nu_engine::{command_prelude::*, eval_ir_call};
use nu_protocol::Effect;
use nu_protocol::ir;

use std::collections::VecDeque;

static DAYS_OF_THE_WEEK: [&str; 7] = ["su", "mo", "tu", "we", "th", "fr", "sa"];

#[derive(Clone)]
pub struct Cal;

struct Arguments {
    year: bool,
    quarter: bool,
    month: bool,
    month_names: bool,
    full_year: Option<Spanned<i64>>,
    week_start: Option<Spanned<String>>,
    as_table: bool,
}

impl Command for Cal {
    fn name(&self) -> &str {
        "cal"
    }

    fn signature(&self) -> Signature {
        Signature::build("cal")
            .effect(Effect::Reads)
            .switch("year", "Display the year column.", Some('y'))
            .switch("quarter", "Display the quarter column.", Some('q'))
            .switch("month", "Display the month column.", Some('m'))
            .switch("as-table", "Output as a table.", Some('t'))
            .named(
                "full-year",
                SyntaxShape::Int,
                "Display a year-long calendar for the specified year.",
                None,
            )
            .param(
                Flag::new("week-start")
                    .arg(SyntaxShape::String)
                    .desc(
                        "Display the calendar with the specified day as the first day of the week.",
                    )
                    .completion(Completion::new_list(DAYS_OF_THE_WEEK.as_slice())),
            )
            .switch(
                "month-names",
                "Display the month names in a separate column.",
                None,
            )
            .input_output_types(vec![
                (Type::Nothing, Type::String),
                (Type::Nothing, Type::table()),
            ])
            .allow_variants_without_examples(true) // TODO: supply exhaustive examples
            .category(Category::Generators)
    }

    fn description(&self) -> &str {
        "Display a calendar."
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        cal(engine_state, stack, call, input)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "This month's calendar has the days of the week as its columns.",
                example: "cal --as-table | first 1 | columns | to nuon",
                result: Some(Value::test_string("[su, mo, tu, we, th, fr, sa]")),
            },
            Example {
                description: "The calendar for all of 2012",
                example: "cal --full-year 2012",
                result: None,
            },
            Example {
                description: "This month's calendar with the week starting on Monday",
                example: "cal --week-start mo",
                result: None,
            },
            Example {
                description: "How many 'Friday the Thirteenths' occurred in 2015?",
                example: "cal --as-table --full-year 2015 | where fr == 13 | length",
                result: Some(Value::test_int(3)),
            },
            Example {
                description: "The first week of 2012 with year, quarter, month number, and month name columns.",
                example: "cal --full-year 2012 --year --quarter --month --month-names --as-table | first 1 | to nuon",
                result: Some(Value::test_string(
                    "[[year, quarter, month, month_name, su, mo, tu, we, th, fr, sa]; [2012, 1, 1, january, 1, 2, 3, 4, 5, 6, 7]]",
                )),
            },
        ]
    }
}

pub fn cal(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
    _input: PipelineData,
) -> Result<PipelineData, ShellError> {
    let mut calendar_vec_deque = VecDeque::new();
    let tag = call.head;

    let (current_year, current_month, current_day) = get_current_date();

    let arguments = Arguments {
        year: call.has_flag(engine_state, stack, "year")?,
        month: call.has_flag(engine_state, stack, "month")?,
        month_names: call.has_flag(engine_state, stack, "month-names")?,
        quarter: call.has_flag(engine_state, stack, "quarter")?,
        full_year: call.get_flag(engine_state, stack, "full-year")?,
        week_start: call.get_flag(engine_state, stack, "week-start")?,
        as_table: call.has_flag(engine_state, stack, "as-table")?,
    };

    let style_computer = &StyleComputer::from_config(engine_state, stack);

    let mut selected_year: i32 = current_year;
    let mut current_day_option: Option<u32> = Some(current_day);

    let full_year_value = &arguments.full_year;
    let month_range = if let Some(full_year_value) = full_year_value {
        selected_year = full_year_value.item as i32;

        if selected_year != current_year {
            current_day_option = None
        }
        (1, 12)
    } else {
        (current_month, current_month)
    };

    add_months_of_year_to_table(
        &arguments,
        &mut calendar_vec_deque,
        tag,
        selected_year,
        month_range,
        current_month,
        current_day_option,
        style_computer,
    )?;

    let cal_table_output =
        Value::list(calendar_vec_deque.into_iter().collect(), tag).into_pipeline_data();
    match engine_state.table_decl_id {
        // Render the calendar as `table --index false` would.
        Some(table_decl_id) if !arguments.as_table => {
            let mut table_no_index = ir::Call::build(table_decl_id, tag);
            table_no_index.add_named(stack, "index", "", tag, Value::bool(false, tag));
            eval_ir_call(engine_state, stack, table_no_index, cal_table_output)
        }
        // `--as-table`, or an engine without `table`, gets the rows as they are.
        _ => Ok(cal_table_output),
    }
}

fn get_invalid_year_shell_error(head: Span) -> ShellError {
    ShellError::TypeMismatch {
        err_message: "The year is invalid".to_string(),
        span: head,
    }
}

struct MonthHelper {
    selected_year: i32,
    selected_month: u32,
    day_number_of_week_month_starts_on: u32,
    number_of_days_in_month: u32,
    quarter_number: u32,
    month_name: String,
}

impl MonthHelper {
    pub fn new(selected_year: i32, selected_month: u32) -> Result<MonthHelper, ()> {
        const MONTH_NAMES: [&str; 12] = [
            "january",
            "february",
            "march",
            "april",
            "may",
            "june",
            "july",
            "august",
            "september",
            "october",
            "november",
            "december",
        ];
        // A calendar date, not an instant, so years -9999 and 9999 have every month.
        let first = jiff::civil::Date::new(
            i16::try_from(selected_year).map_err(|_| ())?,
            i8::try_from(selected_month).map_err(|_| ())?,
            1,
        )
        .map_err(|_| ())?;

        Ok(MonthHelper {
            selected_year,
            selected_month,
            day_number_of_week_month_starts_on: first.weekday().to_sunday_zero_offset() as u32,
            number_of_days_in_month: first.days_in_month() as u32,
            quarter_number: ((selected_month - 1) / 3) + 1,
            month_name: MONTH_NAMES
                .get(selected_month as usize - 1)
                .ok_or(())?
                .to_string(),
        })
    }
}

fn get_current_date() -> (i32, u32, u32) {
    let today = jiff::ZonedDateTime::now();

    let current_year = i32::from(today.year());
    let current_month = today.month() as u32;
    let current_day = today.day() as u32;

    (current_year, current_month, current_day)
}

#[allow(clippy::too_many_arguments)]
fn add_months_of_year_to_table(
    arguments: &Arguments,
    calendar_vec_deque: &mut VecDeque<Value>,
    tag: Span,
    selected_year: i32,
    (start_month, end_month): (u32, u32),
    current_month: u32,
    current_day_option: Option<u32>,
    style_computer: &StyleComputer,
) -> Result<(), ShellError> {
    for month_number in start_month..=end_month {
        let mut new_current_day_option: Option<u32> = None;

        if let Some(current_day) = current_day_option
            && month_number == current_month
        {
            new_current_day_option = Some(current_day)
        }

        let add_month_to_table_result = add_month_to_table(
            arguments,
            calendar_vec_deque,
            tag,
            selected_year,
            month_number,
            new_current_day_option,
            style_computer,
        );

        add_month_to_table_result?
    }

    Ok(())
}

fn add_month_to_table(
    arguments: &Arguments,
    calendar_vec_deque: &mut VecDeque<Value>,
    tag: Span,
    selected_year: i32,
    current_month: u32,
    current_day_option: Option<u32>,
    style_computer: &StyleComputer,
) -> Result<(), ShellError> {
    let month_helper_result = MonthHelper::new(selected_year, current_month);

    let full_year_value: &Option<Spanned<i64>> = &arguments.full_year;

    let month_helper = match month_helper_result {
        Ok(month_helper) => month_helper,
        Err(()) => match full_year_value {
            Some(x) => return Err(get_invalid_year_shell_error(x.span)),
            None => {
                return Err(ShellError::UnknownOperator {
                    op_token: "Issue parsing command, invalid command".to_string(),
                    span: tag,
                });
            }
        },
    };

    let mut days_of_the_week = DAYS_OF_THE_WEEK;
    let mut total_start_offset: u32 = month_helper.day_number_of_week_month_starts_on;

    if let Some(week_start_day) = &arguments.week_start {
        if let Some(position) = days_of_the_week
            .iter()
            .position(|day| *day == week_start_day.item)
        {
            days_of_the_week.rotate_left(position);
            total_start_offset += (days_of_the_week.len() - position) as u32;
            total_start_offset %= days_of_the_week.len() as u32;
        } else {
            return Err(ShellError::TypeMismatch {
                err_message: format!(
                    "The specified week start day is invalid, expected one of {DAYS_OF_THE_WEEK:?}"
                ),
                span: week_start_day.span,
            });
        }
    };

    let mut day_number: u32 = 1;
    let day_limit: u32 = total_start_offset + month_helper.number_of_days_in_month;

    let should_show_year_column = arguments.year;
    let should_show_quarter_column = arguments.quarter;
    let should_show_month_column = arguments.month;
    let should_show_month_names = arguments.month_names;

    while day_number <= day_limit {
        let mut record = Record::new();

        if should_show_year_column {
            record.insert(
                "year".to_string(),
                Value::int(month_helper.selected_year as i64, tag),
            );
        }

        if should_show_quarter_column {
            record.insert(
                "quarter".to_string(),
                Value::int(month_helper.quarter_number as i64, tag),
            );
        }

        if should_show_month_column {
            record.insert(
                "month".to_string(),
                Value::int(month_helper.selected_month as i64, tag),
            );
        }

        if should_show_month_names {
            record.insert(
                "month_name".to_string(),
                Value::string(month_helper.month_name.clone(), tag),
            );
        }

        for day in &days_of_the_week {
            let should_add_day_number_to_table =
                (day_number > total_start_offset) && (day_number <= day_limit);

            let mut value = Value::nothing(tag);

            if should_add_day_number_to_table {
                let adjusted_day_number = day_number - total_start_offset;

                value = Value::int(adjusted_day_number as i64, tag);

                if let Some(current_day) = current_day_option
                    && current_day == adjusted_day_number
                {
                    // This colors the current day
                    let header_style = style_computer.compute("header", &Value::nothing(tag));

                    value = Value::string(
                        header_style
                            .paint(adjusted_day_number.to_string())
                            .to_string(),
                        tag,
                    );
                }
            }

            record.insert((*day).to_string(), value);

            day_number += 1;
        }

        calendar_vec_deque.push_back(Value::record(record, tag))
    }

    Ok(())
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Cal)
    }
}
