//! Reads the option lines of `--help` output and of man pages, such as
//! `-o, --output <FILE>   Write output to FILE`, followed by an indented description when the
//! line has none, and the subcommands listed under a heading such as `Commands:`.

use super::spec::{CommandSpec, Completions, FlagSpec, is_command_word};
use nu_protocol::SyntaxShape;

/// Reads the flags of the command at `path` from its help text or man page, followed, with
/// `read_subcommands`, by a spec without flags for each subcommand the text lists.
pub(super) fn parse(text: &str, path: Vec<String>, read_subcommands: bool) -> Vec<CommandSpec> {
    // ANSI stripping also drops backspaces and tabs, so overstrike and tabs go first.
    let text = text
        .lines()
        .map(|line| expand_tabs(&strip_overstrike(line)))
        .collect::<Vec<_>>()
        .join("\n");
    let text = nu_utils::strip_ansi_unlikely(&text);
    let lines = text
        .lines()
        .map(|line| (line.len() - line.trim_start().len(), line.trim()))
        .collect::<Vec<_>>();

    let in_option_section = option_sections(&lines);
    let options = lines
        .iter()
        .zip(in_option_section)
        .map(|((_, line), in_section)| in_section.then(|| parse_option_line(line)).flatten())
        .collect::<Vec<_>>();

    // A description that starts on the line below its option sits deeper than the option. Once
    // that depth is known, a line at that depth that starts with a flag is wrapped prose, such
    // as `-I is specified.`, not an option.
    let description_indent = (0..lines.len().saturating_sub(1))
        .filter(|&index| {
            options[index].is_some()
                && options[index + 1].is_none()
                && lines[index + 1].0 > lines[index].0
        })
        .map(|index| lines[index + 1].0)
        .min();
    let is_option_line = |index: usize| {
        options[index].is_some()
            && description_indent.is_none_or(|description| lines[index].0 < description)
    };

    // The commands a man page lists are mostly those of an interactive prompt, as in `man less`
    // or `man sftp`. git's subcommands print their man page for `--help`.
    let subcommands = match read_subcommands && man_page_name(&text).is_none() {
        true => subcommands(&lines, &path),
        false => vec![],
    };
    let mut spec = CommandSpec::new(path);
    for (index, option) in options.iter().enumerate() {
        let Some((spellings, rest)) = option else {
            continue;
        };
        if !is_option_line(index) {
            continue;
        }
        // The description is the rest of the line, then the deeper lines below it, up to a
        // blank line or the next option. Possible values may follow in later paragraphs.
        let mut description = rest.to_string();
        let mut block = vec![*rest];
        let mut in_first_paragraph = true;
        for (offset, &(next_indent, next)) in lines[index + 1..].iter().enumerate() {
            if !next.is_empty()
                && (next_indent <= lines[index].0 || is_option_line(index + 1 + offset))
            {
                break;
            }
            in_first_paragraph &= !next.is_empty();
            if in_first_paragraph {
                description.push(' ');
                description.push_str(next);
            }
            block.push(next);
        }
        let flag = FlagSpec {
            completions: Completions {
                values: possible_values(&block),
                ..Completions::default()
            },
            description: first_sentence(description.trim()).to_string(),
            ..FlagSpec::default()
        };
        add_flags(&mut spec, spellings, flag);
    }
    std::iter::once(spec).chain(subcommands).collect()
}

/// The subcommands listed under a heading such as clap's `Commands:`, cobra's
/// `Available Commands:` or gh's `CORE COMMANDS`, as specs at `path` and the subcommand's
/// name. Only their names and descriptions are known: their flags are in their own help.
///
/// A line of the list is a name, or names separated by commas (`build, b`), optionally
/// followed by argument placeholders (`open [URI]`, `install <PKG>`), then two spaces and a
/// description, which can continue on deeper lines. An alias, given after a comma or as
/// clap's `[aliases: c]`, gets a spec of its own, as carapace gives it, that names its
/// command in `alias_of`.
fn subcommands(lines: &[(usize, &str)], path: &[String]) -> Vec<CommandSpec> {
    let mut entries: Vec<(Vec<&str>, String)> = vec![];
    let mut in_section = false;
    // The indent of the list's lines. A deeper line continues the description above it, up to
    // a blank line.
    let mut entry_indent = None;
    let mut continues = false;
    for &(indent, line) in lines {
        if indent == 0 && !line.is_empty() {
            in_section = is_commands_heading(line);
            entry_indent = None;
            continues = false;
        } else if !in_section || line.is_empty() {
            continues = false;
        } else if entry_indent.is_some_and(|entry| indent > entry) {
            if continues && let Some((_, description)) = entries.last_mut() {
                description.push(' ');
                description.push_str(line);
            }
        } else if let Some((names, description)) = parse_command_line(line) {
            entry_indent = Some(indent);
            entries.push((names, description.to_string()));
            continues = true;
        } else {
            continues = false;
        }
    }

    let mut specs: Vec<CommandSpec> = vec![];
    for (names, description) in &entries {
        let (description, aliases) = split_aliases(description.trim());
        // The first name of an entry is the command, and the others are its aliases.
        let mut command: Option<&str> = None;
        for name in names.iter().chain(&aliases) {
            let sub_path = path.iter().cloned().chain([name.to_string()]).collect();
            if is_command_word(name) && !specs.iter().any(|spec| spec.path == sub_path) {
                let mut spec = CommandSpec::new(sub_path);
                spec.description = first_sentence(&description).to_string();
                spec.alias_of = command.map(str::to_string);
                command.get_or_insert(name);
                specs.push(spec);
            }
        }
    }
    specs
}

/// The name in the header a man page starts with, such as `GIT-STASH` in
/// `GIT-STASH(1)   Git Manual   GIT-STASH(1)`, or `None` when the text isn't a man page.
pub(super) fn man_page_name(text: &str) -> Option<&str> {
    let (name, section) = text
        .lines()
        .find(|line| !line.trim().is_empty())?
        .split_whitespace()
        .next()?
        .strip_suffix(')')?
        .rsplit_once('(')?;
    (!name.is_empty() && section.starts_with(|c: char| c.is_ascii_digit())).then_some(name)
}

/// Whether a heading at the start of a line introduces a list of subcommands: a heading that
/// ends with `:` or is in capitals, and whose last word, before any `(...)`, is `commands` or
/// `subcommands`, such as `Basic Commands (Beginner):`.
fn is_commands_heading(line: &str) -> bool {
    let heading = line.strip_suffix(':');
    (heading.is_some() || !line.chars().any(char::is_lowercase))
        && heading
            .unwrap_or(line)
            .split(" (")
            .next()
            .and_then(|text| text.split_whitespace().last())
            .is_some_and(|word| {
                word.eq_ignore_ascii_case("commands") || word.eq_ignore_ascii_case("subcommands")
            })
}

/// Splits a line of a list of subcommands into the names, separated by commas, and the
/// description after two spaces, or returns `None` when the line doesn't start with names.
/// When a description follows on the same line, names may be followed by argument placeholders
/// such as `[OFFSET][+/-]`, `<FILE>...`, `{on|off}`, or `TIME`.
/// gh ends each name with `:`, and a word that ends with `.` ends a sentence.
fn parse_command_line(line: &str) -> Option<(Vec<&str>, &str)> {
    let (left, description) = line.split_once("  ").unwrap_or((line, ""));
    let description = description.trim();
    let (names, args) = split_command_names_and_args(left);
    if !args.is_empty() && (description.is_empty() || !is_command_args(args)) {
        return None;
    }
    let names = names
        .split(',')
        .map(|name| name.trim().trim_end_matches(':'))
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>();
    (!names.is_empty()
        && names
            .iter()
            .all(|name| is_command_word(name) && !name.ends_with('.')))
    .then_some((names, description))
}

/// Splits the left column of a subcommand line into comma-separated command names and any
/// trailing argument placeholders.
///
/// Spaces directly after a comma separate aliases (`build, b [OPTIONS]`), while the first
/// space after a non-comma token begins the argument placeholders (`metadata [KEY, ...]`).
fn split_command_names_and_args(left: &str) -> (&str, &str) {
    let base = left.trim();
    let mut rest = base;
    let mut name_end = 0;
    while !rest.is_empty() {
        let token_len = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let token = &rest[..token_len];
        let after_token = &rest[token_len..];
        let trimmed = after_token.trim_start();
        name_end = base.len() - after_token.len();
        if token.ends_with(',') {
            rest = trimmed;
        } else {
            return (&base[..name_end], trimmed);
        }
    }
    (&base[..name_end], "")
}

/// Whether `args` consists solely of argument placeholders after a subcommand name:
/// delimited placeholders (`[OFFSET][+/-]`, `<FILE>...`, `{on|off}`, including nested
/// delimiters such as `[OFFSET[+|-]]`) or uppercase placeholders (`TIME`, `UNIT…`,
/// `UNIT|PATH...`, `KEY=VALUE`).
fn is_command_args(args: &str) -> bool {
    let mut rest = args.trim();
    if rest.is_empty() {
        return false;
    }
    while !rest.is_empty() {
        rest = if let Some(after) = consume_delimited(rest) {
            after
        } else if let Some(after) = consume_uppercase_placeholder(rest) {
            after
        } else {
            return false;
        };
        rest = rest
            .strip_prefix("...")
            .or_else(|| rest.strip_prefix('…'))
            .unwrap_or(rest);
        // Placeholders can be joined directly (`[OFFSET][+/-]`) or by `=`, `|`, `:`, or `..`
        // (`<key>=<value>`, `UNIT|PATH...`, `<from>..<to>`), provided another placeholder follows.
        if let Some(after) = rest
            .strip_prefix("..")
            .or_else(|| rest.strip_prefix(['=', '|', ':']))
        {
            if after.is_empty() || after.starts_with(char::is_whitespace) {
                return false;
            }
            rest = after;
        } else if rest.starts_with(char::is_whitespace) {
            rest = rest.trim_start();
        } else if !rest.is_empty() && !rest.starts_with(['[', '<', '{']) {
            return false;
        }
    }
    true
}

/// Consumes one balanced `[...]`, `<...>`, or `{...}` placeholder at the start of `text`,
/// returning the remainder after the matching closing delimiter.
fn consume_delimited(text: &str) -> Option<&str> {
    let (open, close) = match text.as_bytes().first()? {
        b'[' => ('[', ']'),
        b'<' => ('<', '>'),
        b'{' => ('{', '}'),
        _ => return None,
    };
    let mut depth = 0usize;
    for (idx, c) in text.char_indices() {
        if c == open {
            depth += 1;
        } else if c == close {
            depth -= 1;
            if depth == 0 {
                return (!text[1..idx].trim().is_empty()).then_some(&text[idx + 1..]);
            }
        }
    }
    None
}

/// Consumes one uppercase argument placeholder such as `URI`, `FILE`, or `OFFSET` at the start
/// of `text`, returning the remainder.
fn consume_uppercase_placeholder(text: &str) -> Option<&str> {
    let end = text
        .find(|c: char| !is_placeholder_char(c))
        .unwrap_or(text.len());
    let word = &text[..end];
    let is_placeholder = !word.is_empty()
        && word.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        && !word.ends_with('-');
    is_placeholder.then_some(&text[end..])
}

/// Takes clap's `[aliases: c, cp]` or `[alias: c]` out of a subcommand's description, and
/// returns the description and the aliases.
fn split_aliases(description: &str) -> (String, Vec<&str>) {
    ["[aliases: ", "[alias: "]
        .iter()
        .find_map(|tag| {
            let (before, rest) = description.split_once(tag)?;
            let (aliases, after) = rest.split_once(']')?;
            Some((
                format!("{} {}", before.trim_end(), after.trim_start())
                    .trim()
                    .to_string(),
                aliases.split(", ").map(str::trim).collect(),
            ))
        })
        .unwrap_or_else(|| (description.to_string(), vec![]))
}

/// The values clap lists for an option, as `[possible values: auto, always, never]` or as a
/// `Possible values:` paragraph of `- auto: ...` lines.
fn possible_values(block: &[&str]) -> Vec<String> {
    let text = block.join(" ");
    if let Some((_, rest)) = text.split_once("[possible values: ")
        && let Some((values, _)) = rest.split_once(']')
    {
        return values
            .split(", ")
            .map(|value| value.trim().to_string())
            .collect();
    }
    block
        .iter()
        .skip_while(|line| !line.eq_ignore_ascii_case("possible values:"))
        .skip(1)
        .map_while(|line| line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")))
        .filter_map(|item| item.split([':', ' ']).next())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .collect()
}

/// Whether each line is in a section that lists options.
///
/// Man pages and some help texts have all-caps section headings (`OPTIONS`, `DESCRIPTION`,
/// `SEARCH OPTIONS:`). Prose in their other sections can start a line with a flag, so options
/// are only read in sections whose heading names options, flags or the description. Text
/// without such headings is read whole.
fn option_sections(lines: &[(usize, &str)]) -> Vec<bool> {
    let is_heading = |&(indent, line): &(usize, &str)| {
        indent == 0
            && !line.starts_with('-')
            && line.chars().any(char::is_alphabetic)
            && !line.chars().any(char::is_lowercase)
    };
    if !lines.iter().any(is_heading) {
        return vec![true; lines.len()];
    }
    let mut in_section = false;
    lines
        .iter()
        .map(|line| {
            if is_heading(line) {
                in_section = ["OPTION", "FLAG", "DESCRIPTION"]
                    .iter()
                    .any(|name| line.1.contains(name));
                false
            } else {
                in_section
            }
        })
        .collect()
}

/// The text up to and including its first `. `, which is enough for a `#` comment.
fn first_sentence(text: &str) -> &str {
    text.find(". ").map_or(text, |end| &text[..=end])
}

/// One flag spelling on an option line, such as `--output <FILE>` or `-u[<mode>]`.
#[derive(Debug, PartialEq)]
struct Spelling {
    /// The name without its dashes.
    name: String,
    long: bool,
    value: Value,
    /// For `--no-name` from `--[no-]name`, the flag it turns off.
    negates: Option<String>,
}

#[derive(Debug, PartialEq)]
enum Value {
    None,
    Required(SyntaxShape),
    Optional,
}

/// Adds the flags of one option line as copies of `flag`; when one takes an optional value,
/// all of them take it `=`-attached.
fn add_flags(spec: &mut CommandSpec, spellings: &[Spelling], flag: FlagSpec) {
    if spellings.iter().any(|s| s.value == Value::Optional) {
        let (longs, shorts): (Vec<_>, Vec<_>) = spellings.iter().partition(|s| s.long);
        spec.add_optional(
            longs.into_iter().map(|s| s.name.clone()).collect(),
            shorts.into_iter().map(|s| s.name.clone()).collect(),
            flag,
        );
        return;
    }

    let arg = spellings.iter().find_map(|spelling| match &spelling.value {
        Value::Required(shape) => Some(shape.clone()),
        _ => None,
    });
    let (negated, spellings): (Vec<_>, Vec<_>) =
        spellings.iter().partition(|s| s.negates.is_some());
    let (longs, shorts): (Vec<_>, Vec<_>) = spellings.into_iter().partition(|s| s.long);
    // Values only complete a flag that takes one.
    let completions = match arg {
        Some(_) => flag.completions,
        None => Completions::default(),
    };
    spec.add_names(
        longs.into_iter().map(|s| s.name.clone()).collect(),
        shorts.into_iter().map(|s| s.name.clone()).collect(),
        FlagSpec {
            arg,
            completions,
            ..flag
        },
    );
    // `--no-name` is a switch of its own, described by the flag it turns off.
    for spelling in negated {
        let negates = spelling.negates.as_deref().unwrap_or_default();
        spec.add_names(
            vec![spelling.name.clone()],
            vec![],
            FlagSpec {
                description: format!("Opposite of --{negates}."),
                ..FlagSpec::default()
            },
        );
    }
}

/// Splits an option line into its flag spellings and the description that follows them, or
/// returns `None` when the line doesn't start with a flag.
fn parse_option_line(line: &str) -> Option<(Vec<Spelling>, &str)> {
    let mut spellings = vec![];
    let mut rest = line;
    while rest.starts_with('-') {
        // `-?`, which dotnet lists before `-h, --help`, is a name an extern can't declare, so
        // it is left out rather than taking the line's `--help` with it.
        let (spelling, after) = match rest.strip_prefix("-?") {
            Some(after) if after.is_empty() || after.starts_with([',', '|', ' ']) => {
                (vec![], after)
            }
            _ => parse_spelling(rest)?,
        };
        spellings.extend(spelling);
        rest = after;

        // Spellings are separated by `, `, ` | ` or a single space.
        let separated = rest.trim_start_matches([',', '|', ' ']);
        if separated.starts_with('-') && !rest.starts_with("  ") {
            rest = separated;
        } else {
            break;
        }
    }
    if spellings.is_empty() {
        return None;
    }

    let rest = rest.trim();
    // A single word after the flags, with nothing after it, names the value (`-D format`).
    if !rest.is_empty()
        && !rest.contains(char::is_whitespace)
        && let Some(last) = spellings.last_mut()
        && last.value == Value::None
    {
        last.value = Value::Required(SyntaxShape::String);
        return Some((spellings, ""));
    }
    Some((spellings, rest))
}

/// Parses one spelling at the start of `text`. `--[no-]name` gives both names.
fn parse_spelling(text: &str) -> Option<(Vec<Spelling>, &str)> {
    let (long, rest) = match text.strip_prefix("--") {
        Some(rest) => (true, rest),
        None => (false, &text[1..]),
    };
    let (negatable, rest) = match rest.strip_prefix("[no-]") {
        Some(rest) => (true, rest),
        None => (false, rest),
    };
    let end = rest
        .find(|c: char| c.is_whitespace() || matches!(c, ',' | '=' | '[' | '<' | '|' | ')'))
        .unwrap_or(rest.len());
    let name = rest[..end].trim_end_matches("...");
    if !name.chars().next().is_some_and(char::is_alphanumeric) {
        return None;
    }
    let (value, rest) = parse_value(&rest[end..]);
    let rest = rest.trim_start_matches("...");

    let mut spellings = vec![Spelling {
        name: name.to_string(),
        long,
        value,
        negates: None,
    }];
    if negatable {
        spellings.push(Spelling {
            name: format!("no-{name}"),
            long,
            value: Value::None,
            negates: Some(name.to_string()),
        });
    }
    Some((spellings, rest))
}

/// Parses the value placeholder right after a flag name: `=SIZE`, `[=WHEN]`, `[<mode>]`,
/// ` <FILE>`, ` FILE` or a Go type name such as ` int`.
fn parse_value(text: &str) -> (Value, &str) {
    if let Some(rest) = text.strip_prefix('[') {
        let end = rest.find(']').map_or(rest.len(), |end| end + 1);
        return (Value::Optional, &rest[end..]);
    }
    if let Some(rest) = text.strip_prefix('=') {
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        return (Value::Required(value_shape(&rest[..end])), &rest[end..]);
    }
    if let Some(rest) = text.strip_prefix(" <").or_else(|| text.strip_prefix('<')) {
        let end = rest.find('>').unwrap_or(rest.len());
        let rest_after = rest.get(end + 1..).unwrap_or_default();
        return (Value::Required(value_shape(&rest[..end])), rest_after);
    }
    if let Some(rest) = text.strip_prefix(' ') {
        let end = rest
            .find(|c: char| c.is_whitespace() || c == ',')
            .unwrap_or(rest.len());
        let word = &rest[..end];
        let is_placeholder = !word.is_empty()
            && (word.chars().all(is_placeholder_char)
                && word.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                || GO_TYPES.contains(&word));
        if is_placeholder {
            return (Value::Required(value_shape(word)), &rest[end..]);
        }
    }
    (Value::None, text)
}

/// Whether `c` can appear in an uppercase argument placeholder such as `FILE` or `MAX_DEPTH`.
fn is_placeholder_char(c: char) -> bool {
    c.is_ascii_uppercase() || c.is_ascii_digit() || matches!(c, '_' | '-')
}

/// The value types that Go's `flag` and `pflag` packages print after a flag name.
const GO_TYPES: &[&str] = &[
    "string",
    "strings",
    "stringArray",
    "stringToString",
    "int",
    "int32",
    "int64",
    "uint",
    "uint32",
    "uint64",
    "ints",
    "float",
    "float32",
    "float64",
    "duration",
    "bytes",
];

/// The type a value placeholder names. A directory (`<dir>`, `DIRECTORY`) gets the
/// `directory` type, which completes directories.
fn value_shape(placeholder: &str) -> SyntaxShape {
    match placeholder {
        "int" | "int32" | "int64" | "uint" | "uint32" | "uint64" => SyntaxShape::Int,
        "float" | "float32" | "float64" => SyntaxShape::Number,
        _ if ["dir", "directory", "dirname", "folder"]
            .iter()
            .any(|name| placeholder.eq_ignore_ascii_case(name)) =>
        {
            SyntaxShape::Directory
        }
        _ => SyntaxShape::String,
    }
}

/// Removes the overstrike sequences (`X\bX` for bold, `_\bX` for underline) that `man` prints
/// when its output isn't a terminal.
fn strip_overstrike(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if chars.peek() == Some(&'\u{8}') {
            chars.next();
        } else {
            out.push(c);
        }
    }
    out
}

/// Replaces tabs with spaces up to the next tab stop, every 8 columns, so indentation can be
/// compared by counting spaces.
fn expand_tabs(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for c in line.chars() {
        if c == '\t' {
            let width = 8 - out.chars().count() % 8;
            out.extend(std::iter::repeat_n(' ', width));
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_gnu_and_clap_help() {
        let text = "\
Usage: tool [OPTIONS] <FILE>

Options:
  -a, --all                  do not ignore entries starting with .
      --block-size=SIZE      scale sizes by SIZE
      --color[=WHEN]         color the output WHEN
  -o, --output <FILE>        Write output to FILE
  -v, --verbose...           More output per occurrence
  -h, --help                 Print help
";
        let spec = &parse(text, vec![], true)[0];
        assert_eq!(
            spec.flag_tuples(),
            [
                (
                    Some("all"),
                    Some('a'),
                    None,
                    "do not ignore entries starting with ."
                ),
                (
                    Some("block-size"),
                    None,
                    Some(SyntaxShape::String),
                    "scale sizes by SIZE"
                ),
                (
                    Some("color"),
                    None,
                    Some(SyntaxShape::String),
                    "color the output WHEN"
                ),
                (
                    Some("output"),
                    Some('o'),
                    Some(SyntaxShape::String),
                    "Write output to FILE"
                ),
                (
                    Some("verbose"),
                    Some('v'),
                    None,
                    "More output per occurrence"
                ),
                (Some("help"), Some('h'), None, "Print help"),
            ]
        );
        assert!(spec.skipped.is_empty());
    }

    #[test]
    fn reads_clap_possible_values() {
        let text = "\
Options:
      --color <WHEN>  Coloring [default: auto] [possible values: auto, always, never]
  -m, --mode <MODE>
          How to run.

          Possible values:
          - fast: Skip the checks
          - safe: Run every check

  -q, --quiet         Print less
";
        let spec = &parse(text, vec![], true)[0];
        assert_eq!(
            spec.flags[0].completions.values,
            ["auto", "always", "never"]
        );
        assert_eq!(spec.flags[1].completions.values, ["fast", "safe"]);
        assert_eq!(spec.flags[1].description, "How to run.");
        assert!(spec.flags[2].completions.values.is_empty());
    }

    #[test]
    fn reads_git_and_go_help() {
        let text = "\
    -v, --[no-]verbose    be verbose
    --[no-]porcelain[=<version>]
                          machine-readable output
    -C <path>             run as if git was started in <path>
    --work-tree <dir>     set the path to the working tree
  -n, --namespace string   If present, the namespace scope
      --chunk-size int     Return large lists in chunks
";
        let spec = &parse(text, vec![], true)[0];
        assert_eq!(
            spec.flag_tuples(),
            [
                (Some("verbose"), Some('v'), None, "be verbose"),
                (Some("no-verbose"), None, None, "Opposite of --verbose."),
                (
                    Some("porcelain"),
                    None,
                    Some(SyntaxShape::String),
                    "machine-readable output"
                ),
                (
                    Some("no-porcelain"),
                    None,
                    Some(SyntaxShape::String),
                    "machine-readable output"
                ),
                (
                    None,
                    Some('C'),
                    Some(SyntaxShape::String),
                    "run as if git was started in <path>"
                ),
                (
                    Some("work-tree"),
                    None,
                    Some(SyntaxShape::Directory),
                    "set the path to the working tree"
                ),
                (
                    Some("namespace"),
                    Some('n'),
                    Some(SyntaxShape::String),
                    "If present, the namespace scope"
                ),
                (
                    Some("chunk-size"),
                    None,
                    Some(SyntaxShape::Int),
                    "Return large lists in chunks"
                ),
            ]
        );
        assert!(spec.skipped.is_empty());
    }

    #[test]
    fn leaves_out_a_question_mark_name() {
        let text = "\
Options:
  -?, -h, --help  Show command line help.
  -?              Show help.
";
        let spec = &parse(text, vec![], true)[0];
        assert_eq!(
            spec.flag_tuples(),
            [(Some("help"), Some('h'), None, "Show command line help.")]
        );
        assert!(spec.skipped.is_empty());
    }

    #[test]
    fn reads_man_pages() {
        // BSD `man ls` as `man` prints it to a pipe, with overstrike for bold and underline.
        let text = "\
     -\u{8}-A\u{8}A      Include directory entries whose names begin with a dot.  Set for
             the super-user unless
             -I is specified.

     -\u{8}-D\u{8}D _\u{8}f_\u{8}o_\u{8}r_\u{8}m_\u{8}a_\u{8}t
             When printing in the long format, use format.

     -s, --short
\t Give the output in the short-format.

     -u[<mode>], --untracked-files[=<mode>]
\t Show untracked files.

     -name pattern
             True if the last component of the pathname matches pattern.
";
        let spec = &parse(text, vec![], true)[0];
        assert_eq!(
            spec.flag_tuples(),
            [
                (
                    None,
                    Some('A'),
                    None,
                    "Include directory entries whose names begin with a dot."
                ),
                (
                    None,
                    Some('D'),
                    Some(SyntaxShape::String),
                    "When printing in the long format, use format."
                ),
                (
                    Some("short"),
                    Some('s'),
                    None,
                    "Give the output in the short-format."
                ),
                (
                    Some("untracked-files"),
                    Some('u'),
                    Some(SyntaxShape::String),
                    "Show untracked files."
                ),
                (
                    None,
                    None,
                    Some(SyntaxShape::String),
                    "True if the last component of the pathname matches pattern."
                ),
            ]
        );
        assert!(spec.skipped.is_empty());
        assert_eq!(spec.flags[4].single_dash.as_deref(), Some("name"));
    }

    #[test]
    fn reads_only_the_option_sections_of_a_man_page() {
        let text = "\
NAME
     git-status - Show the working tree status

OPTIONS
     -s, --short
         Give the output in the short-format.

BACKGROUND REFRESH
     To avoid this, pass the
     --no-optional-locks option to git.
";
        let spec = &parse(text, vec![], true)[0];
        assert_eq!(
            spec.flag_tuples(),
            [(
                Some("short"),
                Some('s'),
                None,
                "Give the output in the short-format."
            )]
        );
    }

    #[test]
    fn ignores_lines_that_are_not_options() {
        let text = "\
usage: git status [<options>] [--] [<pathspec>...]
  - a bulleted item
  --------------------
  --  end of options
";
        assert_eq!(parse(text, vec![], true), [CommandSpec::new(vec![])]);
    }

    /// The paths and descriptions of the subcommands that `text` lists for `tool pip`.
    fn subcommands_of(text: &str) -> Vec<(String, String)> {
        parse(text, vec!["pip".into()], true)
            .into_iter()
            .skip(1)
            .map(|spec| (spec.path.join(" "), spec.description))
            .collect()
    }

    #[test]
    fn reads_clap_and_cargo_subcommands() {
        // clap, with aliases in the description, and cargo, with aliases after commas.
        let text = "\
Usage: tool pip [OPTIONS] <COMMAND>

Commands:
  install  Install packages [aliases: i, add] (needs network)
  list     List installed packages
           and their versions
  help     Print this message or the help of the given subcommand(s)

Options:
  -q, --quiet  Print less

Commands:
    build, b    Compile the current package
    ...         See all commands with --list

Environment variables:
  TOOL_DIR  Where the tool keeps its data
";
        assert_eq!(
            subcommands_of(text),
            [
                ("pip install", "Install packages (needs network)"),
                ("pip i", "Install packages (needs network)"),
                ("pip add", "Install packages (needs network)"),
                ("pip list", "List installed packages and their versions"),
                (
                    "pip help",
                    "Print this message or the help of the given subcommand(s)"
                ),
                ("pip build", "Compile the current package"),
                ("pip b", "Compile the current package"),
            ]
            .map(|(path, description)| (path.to_string(), description.to_string()))
        );
        assert_eq!(parse(text, vec![], true)[0].flags.len(), 1);
        let aliases = parse(text, vec![], true)
            .into_iter()
            .filter_map(|spec| Some((spec.path.join(" "), spec.alias_of?)))
            .collect::<Vec<_>>();
        assert_eq!(
            aliases,
            [("i", "install"), ("add", "install"), ("b", "build")]
                .map(|(alias, command)| (alias.to_string(), command.to_string()))
        );
    }

    #[test]
    fn reads_cobra_and_gh_subcommands() {
        let text = "\
CORE COMMANDS
  auth:          Authenticate gh and git with GitHub
  browse:        Open repositories in the browser

Basic Commands (Beginner):
  create
      Create a resource from a file

Available Commands:
  completion  Generate the autocompletion script for the specified shell

Common commands:

  Update the toolchains
    $ tool update
";
        assert_eq!(
            subcommands_of(text),
            [
                ("pip auth", "Authenticate gh and git with GitHub"),
                ("pip browse", "Open repositories in the browser"),
                ("pip create", "Create a resource from a file"),
                (
                    "pip completion",
                    "Generate the autocompletion script for the specified shell"
                ),
            ]
            .map(|(path, description)| (path.to_string(), description.to_string()))
        );
    }

    #[test]
    fn ignores_the_commands_of_a_man_page() {
        // What `git stash --help` prints.
        let text = "\
GIT-STASH(1)                      Git Manual                      GIT-STASH(1)

NAME
       git-stash - Stash the changes in a dirty working directory away

COMMANDS
       clear
           Remove all the stash entries. Note that those entries will then be
           subject to pruning.
";
        assert_eq!(man_page_name(text), Some("GIT-STASH"));
        assert_eq!(man_page_name("No manual entry for git-notes.txt"), None);
        assert_eq!(parse(text, vec!["stash".into()], true).len(), 1);
        // Without the header, the same list is read.
        let list = text.split_once("\n\n").map_or("", |(_, rest)| rest);
        assert_eq!(
            subcommands_of(list),
            [("pip clear".into(), "Remove all the stash entries.".into())]
        );
    }

    #[test]
    fn reads_subcommands_with_argument_placeholders() {
        let playerctl = "\
Available Commands:
  play                    Command the player to play
  pause                   Command the player to pause
  play-pause              Command the player to toggle between play/pause
  stop                    Command the player to stop
  next                    Command the player to skip to the next track
  previous                Command the player to skip to the previous track
  position [OFFSET][+/-]  Command the player to go to the position or seek forward/backward OFFSET in seconds
  volume [LEVEL][+/-]     Print or set the volume to LEVEL from 0.0 to 1.0
  status                  Get the play status of the player
  metadata [KEY...]       Print metadata information for the current track. If KEY is passed,
                          print only those values. KEY may be artist,title, album, or any key found in the metadata.
  open [URI]              Command for the player to open given URI.
                          URI can be either file path or remote URL.
  loop [STATUS]           Print or set the loop status.
                          Can be \"None\", \"Track\", or \"Playlist\".
  shuffle [STATUS]        Print or set the shuffle status.
                          Can be \"On\", \"Off\", or \"Toggle\".
";
        assert_eq!(
            subcommands_of(playerctl),
            [
                ("pip play", "Command the player to play"),
                ("pip pause", "Command the player to pause"),
                (
                    "pip play-pause",
                    "Command the player to toggle between play/pause"
                ),
                ("pip stop", "Command the player to stop"),
                ("pip next", "Command the player to skip to the next track"),
                (
                    "pip previous",
                    "Command the player to skip to the previous track"
                ),
                (
                    "pip position",
                    "Command the player to go to the position or seek forward/backward OFFSET in seconds"
                ),
                (
                    "pip volume",
                    "Print or set the volume to LEVEL from 0.0 to 1.0"
                ),
                ("pip status", "Get the play status of the player"),
                (
                    "pip metadata",
                    "Print metadata information for the current track."
                ),
                ("pip open", "Command for the player to open given URI."),
                ("pip loop", "Print or set the loop status."),
                ("pip shuffle", "Print or set the shuffle status."),
            ]
            .map(|(path, description)| (path.to_string(), description.to_string()))
        );

        let other = "\
Commands:
  install, i <PKG>...  Install packages
  copy <src> <dst>     Copy files
  set <key>=<value>    Set a config key
  mode {on,off}        Set mode
  show [KEY, ...]      Show keys
  seek [OFFSET[+|-]]   Seek to offset
  set-time TIME        Set system time
  enable UNIT|PATH...  Enable unit files
  start UNIT…          Start units
";
        assert_eq!(
            subcommands_of(other),
            [
                ("pip install", "Install packages"),
                ("pip i", "Install packages"),
                ("pip copy", "Copy files"),
                ("pip set", "Set a config key"),
                ("pip mode", "Set mode"),
                ("pip show", "Show keys"),
                ("pip seek", "Seek to offset"),
                ("pip set-time", "Set system time"),
                ("pip enable", "Enable unit files"),
                ("pip start", "Start units"),
            ]
            .map(|(path, description)| (path.to_string(), description.to_string()))
        );
        let aliases = parse(other, vec![], true)
            .into_iter()
            .filter_map(|spec| Some((spec.path.join(" "), spec.alias_of?)))
            .collect::<Vec<_>>();
        assert_eq!(aliases, [("i".to_string(), "install".to_string())]);

        let usage = "\
COMMANDS
  mytool <command> [<args>]

    build    Build things
    test     Run tests
";
        assert_eq!(
            subcommands_of(usage),
            [("pip build", "Build things"), ("pip test", "Run tests")]
                .map(|(path, description)| (path.to_string(), description.to_string()))
        );

        let prose = "\
Commands:
  Configure AWS
  See <https://example.com/docs>
  Check [OPTIONS] before running
  Use \"tool [command] --help\" for more information.
  broken [unclosed  Description
  empty []  Description
";
        assert_eq!(subcommands_of(prose), []);
    }
}
