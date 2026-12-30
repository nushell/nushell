use super::delimited::dedupe_headers;
use itertools::Either;
use nu_engine::command_prelude::*;
use nu_protocol::engine::named_flags::call_has_flag;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Clone)]
pub struct FromSsv;

const DEFAULT_MINIMUM_SPACES: usize = 2;

impl Command for FromSsv {
    fn name(&self) -> &str {
        "from ssv"
    }

    fn signature(&self) -> Signature {
        Signature::build("from ssv")
            .input_output_types(vec![(Type::String, Type::table())])
            .switch(
                "noheaders",
                "Don't treat the first row as column names.",
                Some('n'),
            )
            .switch("aligned-columns", "Assume columns are aligned.", Some('a'))
            .named(
                "minimum-spaces",
                SyntaxShape::Int,
                "The minimum spaces to separate columns.",
                Some('m'),
            )
            .category(Category::Formats)
    }

    fn description(&self) -> &str {
        "Parse text as space-separated values and create a table. The default minimum number of spaces counted as a separator is 2."
    }

    fn extra_description(&self) -> &str {
        "Rows are streamed as they arrive. With both --aligned-columns and --noheaders, all rows are needed to determine column positions.

Repeated column names get a `_N` suffix (`name`, `name_1`, ...)."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                example: "'FOO   BAR
1   2' | from ssv",
                description: "Converts ssv formatted string to table.",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "FOO" => Value::test_string("1"),
                    "BAR" => Value::test_string("2"),
                })])),
            },
            Example {
                example: "'FOO   BAR
1   2' | from ssv --noheaders",
                description: "Converts ssv formatted string to table but not treating the first row as column names.",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "column0" => Value::test_string("FOO"),
                        "column1" => Value::test_string("BAR"),
                    }),
                    Value::test_record(record! {
                        "column0" => Value::test_string("1"),
                        "column1" => Value::test_string("2"),
                    }),
                ])),
            },
            Example {
                description: "Require at least three spaces between columns.",
                example: "'FOO   BAR   BAZ
1     2     3' | from ssv --minimum-spaces 3",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "FOO" => Value::test_string("1"),
                    "BAR" => Value::test_string("2"),
                    "BAZ" => Value::test_string("3"),
                })])),
            },
            Example {
                description: "Use the header positions to keep runs of spaces inside a value instead of splitting on them.",
                example: "'FOO        BAR
a    b     c' | from ssv --aligned-columns",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "FOO" => Value::test_string("a    b"),
                    "BAR" => Value::test_string("c"),
                })])),
            },
        ]
    }

    fn is_const(&self) -> bool {
        true
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        self.run(working_set.permanent(), stack, call, input)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        from_ssv(self, engine_state, stack, call, input)
    }
}

type Row = Vec<(String, String)>;

enum Columns {
    Numbered,
    Named(Vec<String>),
    Aligned(Vec<(String, usize)>),
}

impl Columns {
    fn parse_row(&self, l: &str, separator: &str) -> Row {
        match self {
            Self::Aligned(headers) => {
                // Column starts are sorted. Advance once per row and keep graphemes within each field intact.
                // Splitting after each space keeps a leading combining mark in its own field.
                let mut graphemes = l.split_inclusive(' ').flat_map(|s| s.graphemes(true));
                let (mut width, mut byte) = (0, 0);
                let mut byte_at_column = |column: usize| {
                    while width < column
                        && let Some(grapheme) = graphemes.next()
                    {
                        width += grapheme.width();
                        byte += grapheme.len();
                    }
                    byte
                };
                headers
                    .iter()
                    .enumerate()
                    .map(|(i, (header_name, start_position))| {
                        let start = byte_at_column(*start_position);
                        let end = headers
                            .get(i + 1)
                            .map_or(l.len(), |(_, column)| byte_at_column(*column));
                        (header_name.clone(), l[start..end].trim().to_owned())
                    })
                    .collect()
            }
            Self::Named(headers) => headers
                .iter()
                .zip(fields(l, separator))
                .map(|(name, value)| (name.clone(), value.to_owned()))
                .collect(),
            Self::Numbered => fields(l, separator)
                .enumerate()
                .map(|(i, value)| (format!("column{i}"), value.to_owned()))
                .collect(),
        }
    }
}

fn fields<'a>(line: &'a str, separator: &'a str) -> impl Iterator<Item = &'a str> {
    line.split(separator)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn parse_ssv(
    lines: impl Iterator<Item = Result<String, ShellError>>,
    noheaders: bool,
    aligned_columns: bool,
    split_at: usize,
) -> Result<impl Iterator<Item = Result<Row, ShellError>>, ShellError> {
    let mut lines = lines.filter(|line| match line {
        Ok(line) => {
            let line = line.trim_start();
            !line.is_empty() && !line.starts_with('#')
        }
        Err(_) => true,
    });
    let separator = " ".repeat(split_at.max(1));

    // Measure each gap and field once, using the same widths as parse_row.
    let width = |s: &str| s.graphemes(true).map(UnicodeWidthStr::width).sum::<usize>();
    let find_indices = |line: &str| {
        let mut indices = Vec::new();
        let mut cursor = 0;
        let mut column = 0;
        for value in fields(line, &separator) {
            if let Some(offset) = line[cursor..].find(value) {
                let start = cursor + offset;
                column += width(&line[cursor..start]);
                indices.push(column);
                column += width(value);
                cursor = start + value.len();
            }
        }
        indices
    };

    let (lines, columns) = if noheaders && aligned_columns {
        // A later row can reveal a column that was empty in all earlier rows.
        let rows = lines.collect::<Result<Vec<_>, _>>()?;
        let mut indices = rows
            .iter()
            .flat_map(|line| find_indices(line))
            .collect::<Vec<_>>();
        indices.sort_unstable();
        indices.dedup();
        let headers = indices
            .into_iter()
            .enumerate()
            .map(|(i, position)| (format!("column{i}"), position))
            .collect();
        (
            Either::Left(rows.into_iter().map(Ok)),
            Columns::Aligned(headers),
        )
    } else if noheaders {
        (Either::Right(lines), Columns::Numbered)
    } else {
        let header = lines.next().transpose()?.unwrap_or_default();
        let names = dedupe_headers(fields(&header, &separator).map(str::to_owned).collect());
        let columns = if aligned_columns {
            Columns::Aligned(names.into_iter().zip(find_indices(&header)).collect())
        } else {
            Columns::Named(names)
        };
        (Either::Right(lines), columns)
    };

    Ok(lines.map(move |line| line.map(|row| columns.parse_row(&row, &separator))))
}

fn from_ssv(
    cmd: &dyn Command,
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
    input: PipelineData,
) -> Result<PipelineData, ShellError> {
    let name = call.head;

    let noheaders = call_has_flag(call, stack, cmd, "noheaders")?;
    let aligned_columns = call_has_flag(call, stack, cmd, "aligned-columns")?;
    let minimum_spaces: Option<Spanned<usize>> =
        call.get_flag(engine_state, stack, "minimum-spaces")?;

    let signals = engine_state.signals().clone();
    let (stream, metadata) = match input {
        PipelineData::ByteStream(stream, metadata) if stream.type_().is_string_coercible() => {
            (stream, metadata)
        }
        input => {
            // Keep the strict input type check, including rejection of binary streams.
            let (text, span, metadata) = input.collect_string_strict(name)?;
            (
                ByteStream::read_string(text, span, signals.clone()),
                metadata,
            )
        }
    };
    let lines = stream.lines_with_exit_check().strict(true);
    let split_at = minimum_spaces.map_or(DEFAULT_MINIMUM_SPACES, |n| n.item);
    let rows = parse_ssv(lines, noheaders, aligned_columns, split_at)?;
    Ok(rows
        .map(move |row| match row {
            Ok(row) => Value::record(
                row.into_iter()
                    .map(|(col, entry)| (col, Value::string(entry, name)))
                    .collect(),
                name,
            ),
            Err(err) => Value::error(err, name),
        })
        .into_pipeline_data_with_metadata(name, signals, metadata))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn string_to_table(
        s: &str,
        noheaders: bool,
        aligned_columns: bool,
        split_at: usize,
    ) -> Vec<Vec<(String, String)>> {
        let lines = s.lines().map(|line| Ok(line.to_owned()));
        parse_ssv(lines, noheaders, aligned_columns, split_at)
            .unwrap()
            .map(|row| row.unwrap().into_iter().collect())
            .collect()
    }

    fn owned(x: &str, y: &str) -> (String, String) {
        (String::from(x), String::from(y))
    }

    #[test]
    fn aligned_columns_leading_combining_mark() {
        let result = string_to_table("a  b\n1  \u{301}", false, true, 2);
        assert_eq!(result, vec![vec![owned("a", "1"), owned("b", "\u{301}")]]);
    }

    #[test]
    fn aligned_columns_arabic() {
        let result = string_to_table("لالالا  b\n123456  x", false, true, 2);
        assert_eq!(result, vec![vec![owned("لالالا", "123456"), owned("b", "x")]]);

        let result = string_to_table("الاسم  الإجمالي  العلامة  الآن", true, true, 2);
        assert_eq!(result[0][3], owned("column3", "الآن"));
    }

    #[test]
    fn aligned_columns_multibyte_header() {
        let result = string_to_table("é  b\n1  2  3", false, true, 2);
        assert_eq!(result, vec![vec![owned("é", "1"), owned("b", "2  3")]]);
    }

    #[test]
    fn aligned_columns_multibyte_without_headers() {
        let result = string_to_table("é  b\n1  2  3", true, true, 2);
        assert_eq!(
            result,
            vec![
                vec![
                    owned("column0", "é"),
                    owned("column1", "b"),
                    owned("column2", "")
                ],
                vec![
                    owned("column0", "1"),
                    owned("column1", "2"),
                    owned("column2", "3")
                ],
            ]
        );
    }

    #[test]
    fn aligned_columns_short_multibyte_row() {
        let result = string_to_table("a    b\néééé", false, true, 2);
        assert_eq!(result, vec![vec![owned("a", "éééé"), owned("b", "")]]);
    }

    #[test]
    fn aligned_columns_wide_and_joined_emoji() {
        let result = string_to_table("aa  x\n😀  y", false, true, 2);
        assert_eq!(result, vec![vec![owned("aa", "😀"), owned("x", "y")]]);

        let result = string_to_table("aa  x\n👨‍👩‍👧‍👦  y", false, true, 2);
        assert_eq!(result, vec![vec![owned("aa", "👨‍👩‍👧‍👦"), owned("x", "y")]]);
    }

    #[test]
    fn aligned_columns_leading_tab() {
        let result = string_to_table("a   b\n\tx  y", false, true, 2);
        assert_eq!(result, vec![vec![owned("a", "x"), owned("b", "y")]]);
    }

    #[test]
    fn repeated_headers_keep_every_column() {
        let input = "a  b  a  a_1\n1  2  3  4";
        for aligned_columns in [false, true] {
            let result = string_to_table(input, false, aligned_columns, 2);
            assert_eq!(
                result,
                vec![vec![
                    owned("a", "1"),
                    owned("b", "2"),
                    owned("a_2", "3"),
                    owned("a_1", "4")
                ]],
                "aligned_columns: {aligned_columns}"
            );
        }
    }

    #[test]
    fn it_filters_comment_lines() {
        let input = "
            a       b
            1       2
            3       4
            #comment       line
        ";
        let result = string_to_table(input, false, true, 1);
        assert_eq!(
            result,
            vec![
                vec![owned("a", "1"), owned("b", "2")],
                vec![owned("a", "3"), owned("b", "4")]
            ]
        );
    }

    #[test]
    fn it_trims_empty_and_whitespace_only_lines() {
        let input = "

            a       b

            1       2

            3       4
        ";
        let result = string_to_table(input, false, true, 1);
        assert_eq!(
            result,
            vec![
                vec![owned("a", "1"), owned("b", "2")],
                vec![owned("a", "3"), owned("b", "4")]
            ]
        );
    }

    #[test]
    fn it_deals_with_single_column_input() {
        let input = "
            a
            1
            2
        ";
        let result = string_to_table(input, false, true, 1);
        assert_eq!(result, vec![vec![owned("a", "1")], vec![owned("a", "2")]]);
    }

    #[test]
    fn it_uses_first_row_as_data_when_noheaders() {
        let input = "
            a b
            1 2
            3 4
        ";
        let result = string_to_table(input, true, true, 1);
        assert_eq!(
            result,
            vec![
                vec![owned("column0", "a"), owned("column1", "b")],
                vec![owned("column0", "1"), owned("column1", "2")],
                vec![owned("column0", "3"), owned("column1", "4")]
            ]
        );
    }

    #[test]
    fn it_allows_a_predefined_number_of_spaces() {
        let input = "
            column a   column b
            entry 1    entry number  2
            3          four
        ";

        let result = string_to_table(input, false, true, 3);
        assert_eq!(
            result,
            vec![
                vec![
                    owned("column a", "entry 1"),
                    owned("column b", "entry number  2")
                ],
                vec![owned("column a", "3"), owned("column b", "four")]
            ]
        );
    }

    #[test]
    fn it_trims_remaining_separator_space() {
        let input = "
            colA   colB     colC
            val1   val2     val3
        ";

        let trimmed = |s: &str| s.trim() == s;

        let result = string_to_table(input, false, true, 2);
        assert!(
            result
                .iter()
                .all(|row| row.iter().all(|(a, b)| trimmed(a) && trimmed(b)))
        );
    }

    #[test]
    fn it_keeps_empty_columns() {
        let input = "
            colA   col B     col C
                   val2      val3
            val4   val 5     val 6
            val7             val8
        ";

        let result = string_to_table(input, false, true, 2);
        assert_eq!(
            result,
            vec![
                vec![
                    owned("colA", ""),
                    owned("col B", "val2"),
                    owned("col C", "val3")
                ],
                vec![
                    owned("colA", "val4"),
                    owned("col B", "val 5"),
                    owned("col C", "val 6")
                ],
                vec![
                    owned("colA", "val7"),
                    owned("col B", ""),
                    owned("col C", "val8")
                ],
            ]
        );
    }

    #[test]
    fn it_can_produce_an_empty_stream_for_header_only_input() {
        let input = "colA   col B";

        let result = string_to_table(input, false, true, 2);
        let expected: Vec<Vec<(String, String)>> = vec![];
        assert_eq!(expected, result);
    }

    #[test]
    fn it_uses_the_full_final_column() {
        let input = "
            colA   col B
            val1   val2   trailing value that should be included
        ";

        let result = string_to_table(input, false, true, 2);
        assert_eq!(
            result,
            vec![vec![
                owned("colA", "val1"),
                owned("col B", "val2   trailing value that should be included"),
            ]]
        );
    }

    #[test]
    fn it_handles_empty_values_when_noheaders_and_aligned_columns() {
        let input = "
            a multi-word value  b           d
            1                        3-3    4
                                                       last
        ";

        let result = string_to_table(input, true, true, 2);
        assert_eq!(
            result,
            vec![
                vec![
                    owned("column0", "a multi-word value"),
                    owned("column1", "b"),
                    owned("column2", ""),
                    owned("column3", "d"),
                    owned("column4", "")
                ],
                vec![
                    owned("column0", "1"),
                    owned("column1", ""),
                    owned("column2", "3-3"),
                    owned("column3", "4"),
                    owned("column4", "")
                ],
                vec![
                    owned("column0", ""),
                    owned("column1", ""),
                    owned("column2", ""),
                    owned("column3", ""),
                    owned("column4", "last")
                ],
            ]
        );
    }

    #[test]
    fn input_is_parsed_correctly_if_either_option_works() {
        let input = "
                docker-registry   docker-registry=default                   docker-registry=default   172.30.78.158   5000/TCP
                kubernetes        component=apiserver,provider=kubernetes   <none>                    172.30.0.2      443/TCP
                kubernetes-ro     component=apiserver,provider=kubernetes   <none>                    172.30.0.1      80/TCP
            ";

        let aligned_columns_noheaders = string_to_table(input, true, true, 2);
        let separator_noheaders = string_to_table(input, true, false, 2);
        let aligned_columns_with_headers = string_to_table(input, false, true, 2);
        let separator_with_headers = string_to_table(input, false, false, 2);
        assert_eq!(aligned_columns_noheaders, separator_noheaders);
        assert_eq!(aligned_columns_with_headers, separator_with_headers);
    }

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(FromSsv)
    }
}
