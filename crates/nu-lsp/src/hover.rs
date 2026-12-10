use lsp_types::{Hover, HoverContents, HoverParams, MarkupContent, MarkupKind};
use nu_protocol::{PositionalArg, engine::Command};
use std::{borrow::Cow, fmt::Write};

use crate::{
    Id, LanguageServer,
    ast::find_id,
    language,
    signature::{display_flag, doc_for_arg, get_signature_label},
};

impl LanguageServer {
    pub(crate) fn get_decl_description(decl: &dyn Command, skip_description: bool) -> String {
        let mut description = String::new();

        if !skip_description {
            // First description
            writeln!(description, "{}", decl.description().replace('\r', ""))
                .expect("writing to a String is infallible");

            // Additional description
            if !decl.extra_description().is_empty() {
                write!(description, "\n{}\n", decl.extra_description())
                    .expect("writing to a String is infallible");
            }
        }
        // Usage
        description.push_str("\n---\n### Usage \n```nu\n");
        let signature = decl.signature();
        description.push_str(&get_signature_label(&signature, true));
        description.push_str("\n```\n");

        // Flags
        if !signature.named.is_empty() {
            description.push_str("\n### Flags\n\n");
            let mut first = true;
            for named in signature.named {
                if first {
                    first = false;
                } else {
                    description.push('\n');
                }
                description.push_str("  ");
                description.push_str(&display_flag(&named, true));
                description.push_str(&doc_for_arg(
                    named.arg,
                    named.desc,
                    named.default_value,
                    false,
                ));
                description.push('\n');
            }
            description.push('\n');
        }

        // Parameters
        if !signature.required_positional.is_empty()
            || !signature.optional_positional.is_empty()
            || signature.rest_positional.is_some()
        {
            description.push_str("\n### Parameters\n\n");
            let mut first = true;
            let mut write_arg = |arg: PositionalArg, optional: bool| {
                if first {
                    first = false;
                } else {
                    description.push('\n');
                }
                write!(description, "  `{}`", arg.name).expect("writing to a String is infallible");
                description.push_str(&doc_for_arg(
                    Some(arg.shape),
                    arg.desc,
                    arg.default_value,
                    optional,
                ));
                description.push('\n');
            };
            for required_arg in signature.required_positional {
                write_arg(required_arg, false);
            }
            for optional_arg in signature.optional_positional {
                write_arg(optional_arg, true);
            }
            if let Some(arg) = signature.rest_positional {
                if !first {
                    description.push('\n');
                }
                write!(description, " `...{}`", arg.name)
                    .expect("writing to a String is infallible");
                description.push_str(&doc_for_arg(
                    Some(arg.shape),
                    arg.desc,
                    arg.default_value,
                    false,
                ));
                description.push('\n');
            }
            description.push('\n');
        }

        // Input/output types
        if !signature.input_output_types.is_empty() {
            description.push_str("\n### Input/output types\n");
            description.push_str("\n```nu\n");
            for input_output in &signature.input_output_types {
                writeln!(description, " {} | {}", input_output.0, input_output.1)
                    .expect("writing to a String is infallible");
            }
            description.push_str("\n```\n");
        }

        // Examples
        if !decl.examples().is_empty() {
            description.push_str("### Example(s)\n");
            for example in decl.examples() {
                write!(
                    description,
                    "  {}\n```nu\n  {}\n```\n",
                    example.description, example.example
                )
                .expect("writing to a String is infallible");
            }
        }
        description
    }

    pub(crate) fn hover(&mut self, params: &HoverParams) -> Option<Hover> {
        let path_uri = &params.text_document_position_params.text_document.uri;
        let mut engine_state = self.new_engine_state(Some(path_uri));
        let (working_set, block, location, _) = self
            .parse_at(
                &mut engine_state,
                path_uri,
                params.text_document_position_params.position,
            )
            .ok()?;

        let markdown_hover = |content: String| {
            Some(Hover {
                contents: HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value: content,
                }),
                // TODO
                range: None,
            })
        };

        if let Some((part, _)) = language::part_at(&working_set, &block, location) {
            return markdown_hover(language::hover(&working_set, &part));
        }
        let (id, _) = find_id(&block, &working_set, &location)?;

        match id {
            Id::Variable(var_id, _) => {
                let var = working_set.get_variable(var_id);
                let value = var
                    .const_val
                    .clone()
                    .and_then(|v| v.coerce_into_string().ok())
                    .unwrap_or(String::from(if var.mutable {
                        "mutable"
                    } else {
                        "immutable"
                    }));
                let contents = format!("```\n{}\n``` \n---\n{}", var.ty, value);
                markdown_hover(contents)
            }
            Id::CellPath(var_id, cell_path) => {
                let var = working_set.get_variable(var_id);
                markdown_hover(
                    var.const_val
                        .as_ref()
                        .and_then(|val| val.follow_cell_path(&cell_path).ok())
                        .map(|val| {
                            let ty = val.get_type();
                            if let Ok(s) = val.coerce_str() {
                                format!("```\n{ty}\n```\n---\n{s}")
                            } else {
                                format!("```\n{ty}\n```")
                            }
                        })
                        .or_else(|| {
                            var.ty
                                .follow_cell_path(&cell_path)
                                .map(|ty| format!("```\n{ty}\n```"))
                        })
                        .unwrap_or("`unknown`".into()),
                )
            }
            Id::Declaration(decl_id) => markdown_hover(Self::get_decl_description(
                working_set.get_decl(decl_id),
                false,
            )),
            Id::Module(module_id, _) => {
                let (mut desc, extra) = working_set
                    .get_module_comments(module_id)
                    .map(|spans| working_set.build_desc(spans))?;
                desc.push_str("\n\n");
                desc.push_str(&extra);
                markdown_hover(desc)
            }
            Id::Value(t) => markdown_hover(format!("`{t}`")),
            Id::External(cmd) => {
                fn fix_manpage_ascii_shenanigans(text: &str) -> Cow<'_, str> {
                    if cfg!(windows) {
                        Cow::Borrowed(text)
                    } else {
                        let re =
                            fancy_regex::Regex::new(r".\x08").expect("regular expression error");
                        re.replace_all(text, "")
                    }
                }
                let command_output = if cfg!(windows) {
                    std::process::Command::new("powershell.exe")
                        .args(["-NoProfile", "-Command", "help", &cmd])
                        .output()
                } else {
                    std::process::Command::new("man").arg(&cmd).output()
                };
                let manpage_str = match command_output {
                    Ok(output) => nu_utils::strip_ansi_likely(
                        fix_manpage_ascii_shenanigans(
                            String::from_utf8_lossy(&output.stdout).as_ref(),
                        )
                        .as_ref(),
                    )
                    .to_string(),
                    Err(_) => format!("No command help found for {}", cmd),
                };
                markdown_hover(manpage_str)
            }
        }
    }
}

#[cfg(test)]
mod hover_tests {
    use crate::{
        path_to_uri,
        tests::{
            initialize_language_server, open, open_unchecked, result_from_message,
            send_hover_request,
        },
    };
    use assert_json_diff::assert_json_eq;
    use nu_test_support::prelude::*;
    use rstest::rstest;

    #[rstest]
    #[case::variable(
        "var.nu",
        (2, 0),
        "```\ntable<name: string, type: string, size: filesize, modified: datetime>\n``` \n---\nimmutable"
    )]
    #[case::custom_command(
        "command.nu", (3, 0),
        "Renders some greeting message\n\n---\n### Usage \n```nu\n  hello {flags}\n```\n\n### Flags\n\n  `-h`, `--help` - Display the help message for this command\n\n"
    )]
    #[case::custom_in_custom(
        "command.nu", (9, 7),
        "\n\n---\n### Usage \n```nu\n  bar {flags}\n```\n\n### Flags\n\n  `-h`, `--help` - Display the help message for this command\n\n"
    )]
    #[case::str_join(
        "command.nu", (5, 8),
        "Concatenate multiple strings into a single string, with an optional separator between each.\n\n---\n### Usage \n```nu\n  str join {flags} (separator)\n```\n\n### Flags\n\n  `-h`, `--help` - Display the help message for this command\n\n\n### Parameters\n\n  `separator`: `<string>` - Optional separator to use when creating string. (optional)\n\n\n### Input/output types\n\n```nu\n list<any> | string\n string | string\n\n```\n### Example(s)\n  Create a string from input.\n```nu\n  ['nu', 'shell'] | str join\n```\n  Create a string from input with a separator.\n```nu\n  ['nu', 'shell'] | str join '-'\n```\n  Join values that are not strings, converting each one to text.\n```nu\n  [1 2 3] | str join ','\n```\n"
    )]
    #[case::cell_path1("use.nu", (2, 3), "```\nlist<oneof<int, record<bar: int>>>\n```")]
    #[case::cell_path2("use.nu", (2, 7), "```\nrecord<bar: int>\n```")]
    #[case::cell_path3("use.nu", (2, 11), "```\nint\n```\n---\n2")]
    #[case::cell_path4("use.nu", (4, 5), "```\nlist<record<b: list<int>>>\n```")]
    #[case::cell_path5("use.nu", (4, 9), "```\nlist<int>\n```")]
    #[case::cell_path6("use.nu", (4, 11), "```\nint\n```")]
    fn hover_single_request(
        #[case] filename: &str,
        #[case] cursor: (u32, u32),
        #[case] expected: &str,
    ) {
        let (client_connection, _recv) = initialize_language_server(None, None);

        let mut script = FIXTURES.clone();
        script.push("lsp/hover");
        script.push(filename);
        let script = path_to_uri(&script);

        open_unchecked(&client_connection, script.clone());
        let (line, character) = cursor;
        let resp = send_hover_request(&client_connection, script, line, character);

        assert_json_eq!(
            result_from_message(resp)["contents"]["value"],
            serde_json::json!(expected)
        );
    }

    #[test]
    fn hover_on_the_completion_language_and_spreads() {
        let (client, _recv) = initialize_language_server(None, None);
        let spec = path_to_uri(FIXTURES.join("lsp/language/spec.nu"));
        open_unchecked(&client, spec.clone());
        let ssh_doc = "```nu\ntype ssh-target = [(user: string \"@\")? host: string]\n```\n---\nReads the characters of one word where a word is taken (a flag's value, a positional, a hole), and whole words as a rest (`...name: ssh-target`). Its parts come in the order written.";
        for ((line, ch), expected) in [
            ((2, 8), ssh_doc),
            ((6, 26), ssh_doc),
            (
                (5, 38),
                "Source `git-refs` (provider)\n\n```nu\ntable<name: string, kind: string>\n```\n\nOffers `name`, where `kind` = `branch`.",
            ),
            (
                (7, 28),
                "Source `$modes` (const table)\n\n```nu\ntable<name: string, kind: string>\n```\n\nOffers its only column, or the one named like the hole.",
            ),
            (
                (8, 8),
                "```nu\nextern \"ps\"\n```\n---\nCommand `ps`. Reading 1 of 2: all readings stay live until the line rules one out. Flags come in any order, positionals in sequence.",
            ),
            (
                (9, 8),
                "```nu\nextern \"ps\"\n```\n---\nCommand `ps`. Reading 2 of 2: all readings stay live until the line rules one out. Flags come in any order, positionals in sequence.",
            ),
            (
                (5, 98),
                "Source `$modes` (const table)\n\n```nu\ntable<name: string, kind: string>\n```\n\nOffers `name`.\n\nRows narrow to the values the line gives `kind`.",
            ),
            (
                (4, 17),
                "Section of `iptables`, opened by its flag `--match`.",
            ),
            (
                (4, 9),
                "```nu\nextern \"iptables -m state\"\n```\n---\nSection of `iptables`, opened by `-m state`: its flags join the parent's once the line gives it. Flags come in any order, positionals in sequence.",
            ),
            (
                (6, 45),
                "```nu\n--track, --no-track, -t\n```\n---\nnegatable: the last of the pair wins.",
            ),
        ] {
            let resp = send_hover_request(&client, spec.clone(), line, ch);
            let actual = result_from_message(resp)["contents"]["value"]
                .as_str()
                .unwrap_or_default()
                .replace('\r', "");
            assert_eq!(actual, expected);
        }

        let spread = path_to_uri(FIXTURES.join("lsp/language/spread_virtual.nu"));
        let _ = open(&client, spread.clone(), Some("# Output format options\ntype fmt-opts = [(--json | --yaml)]\nextern mycmd [...fmt-opts, --verbose]\n".into()));
        let actual =
            result_from_message(send_hover_request(&client, spread, 2, 18))["contents"]["value"]
                .as_str()
                .unwrap_or_default()
                .replace('\r', "");
        assert!(
            actual.contains("type fmt-opts = [(--json | --yaml)]")
                && actual.contains("Output format options")
                && actual.contains("`...fmt-opts`")
        );
    }

    #[ignore = "long-tail disk IO fails the CI workflow"]
    #[test]
    fn hover_on_external_command() {
        let (client_connection, _recv) = initialize_language_server(None, None);

        let mut script = FIXTURES.clone();
        script.push("lsp/hover/command.nu");
        let script = path_to_uri(&script);

        open_unchecked(&client_connection, script.clone());
        let resp = send_hover_request(&client_connection, script, 6, 2);

        let hover_text = result_from_message(resp)["contents"]["value"].to_string();

        #[cfg(not(windows))]
        assert!(hover_text.contains("SLEEP"));
        #[cfg(windows)]
        assert!(hover_text.contains("Start-Sleep"));
    }

    #[rstest]
    #[case::use_record("hover/use.nu", (0, 19), "```\nrecord<foo: list<oneof<int, record<bar: int>>>>\n``` \n---\nimmutable", true)]
    #[case::use_function("hover/use.nu", (0, 22), "\n\n---\n### Usage \n```nu\n  foo {flags}\n```\n\n### Flags", true)]
    #[case::cell_path("workspace/baz.nu", (8, 42), "```\nstring\n```\n---\nconst value", false)]
    #[case::module_first("workspace/foo.nu", (15, 15), "cmt", false)]
    #[case::module_second("workspace/foo.nu", (17, 27), "sub cmt", false)]
    #[case::module_third("workspace/foo.nu", (21, 33), "sub sub cmt\n\nextra", false)]
    #[case::pattern_variable("patterns/destructure.nu", (0, 7), "```\nstring\n``` \n---\nimmutable", false)]
    fn hover_on_exportable(
        #[case] filename: &str,
        #[case] cursor: (u32, u32),
        #[case] expected_prefix: &str,
        #[case] use_config: bool,
    ) {
        let mut script = FIXTURES.clone();
        script.push("lsp");
        script.push(filename);
        let script_uri = path_to_uri(&script);

        let config = format!("use {}", script.to_str().unwrap());
        let (client_connection, _recv) =
            initialize_language_server(use_config.then_some(&config), None);

        open_unchecked(&client_connection, script_uri.clone());
        let (line, character) = cursor;
        let resp = send_hover_request(&client_connection, script_uri, line, character);
        let result = result_from_message(resp);

        let actual = result["contents"]["value"]
            .as_str()
            .unwrap()
            .replace("\r", "");

        assert!(actual.starts_with(expected_prefix));
    }
}
