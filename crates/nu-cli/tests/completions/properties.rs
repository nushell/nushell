//! Property tests for the completion engine, written against the [`harness`](super::harness)
//! adapter only.
//!
//! Run them with `cargo test -p nu-cli --test tests -- completions::properties`.
//! `PROPTEST_CASES` sets how many cases each property tries (default 64). Shrunk failures are
//! saved in `crates/nu-cli/proptest-regressions/` and replayed first on every later run; commit
//! that file together with the fix. `PROPTEST_MAX_SHRINK_ITERS` bounds shrinking.
//!
//! The properties:
//!
//! * [`completion_never_panics_and_spans_are_sane`]: any line, any cursor.
//! * [`accepted_file_names_read_back_as_the_file`] (the escaping round trip): accepting a file
//!   candidate yields an argument that is that file, to the parser, to `open` and to `ls`.
//! * [`quote_reads_back_as_the_text`]: the spelling function of every completion (`quote`) writes
//!   a token that the parser reads back as the text, for any text.
//! * [`narrowing_is_monotone_and_cache_coherent`]: typing more never adds candidates, and a
//!   completer that remembers earlier answers agrees with one that does not.
//! * [`fuzzy_ranking_laws`]: exact match first, prefix matches before fuzzy-only matches,
//!   deterministic order.

use super::harness::*;
use nu_cli::quote::{Quote as OpenQuote, Spelling, quote};
use nu_protocol::Value;
use proptest::{
    prelude::*,
    test_runner::{Config, FileFailurePersistence, TestRunner},
};
use std::{cell::RefCell, collections::HashSet};

/// Run `test` on `cases` values of `strategy` (`PROPTEST_CASES` overrides `default_cases`),
/// saving shrunk failures under `proptest-regressions/`.
fn check<S: Strategy>(
    default_cases: u32,
    strategy: S,
    test: impl Fn(S::Value) -> Result<(), TestCaseError>,
) {
    let from_env = |name: &str| std::env::var(name).ok().and_then(|v| v.parse().ok());
    let config = Config {
        cases: from_env("PROPTEST_CASES").unwrap_or(default_cases),
        max_shrink_iters: from_env("PROPTEST_MAX_SHRINK_ITERS").unwrap_or(1000),
        source_file: Some(file!()),
        failure_persistence: Some(Box::new(FileFailurePersistence::SourceParallel(
            "proptest-regressions",
        ))),
        ..Config::default()
    };
    if let Err(failure) = TestRunner::new(config).run(&strategy, test) {
        panic!("{failure}");
    }
}

/// Fail the current case with `message`.
fn fail<T>(message: String) -> Result<T, TestCaseError> {
    Err(TestCaseError::fail(message))
}

// ---- no panics, sane spans ---------------------------------------------------------------------

/// Words and fragments the line grammar draws from. No command in here changes the
/// filesystem, since completion may evaluate sub-expressions.
#[rustfmt::skip]
const FRAGMENTS: &[&str] = &[
    // commands and keywords
    "ls", "open", "cd", "str trim", "str", "where", "each", "get", "select", "sort-by", "from json",
    "help", "use", "def", "let", "mut", "const", "if", "else", "for", "in", "match", "try", "catch",
    "do", "print", "which", "ps", "date now", "std", "alias", "export", "source", "module", "overlay",
    "extern", "fake-cmd", "attr", "@example", "@complete", "|", "|", "|", ";", "=", "=>", ",", ":",
    // flags
    "--help", "-h", "--", "-", "--raw", "-l", "-la", "--all", "--flag", "-f", "--unknown", "...",
    // variables and paths
    "$x", "$env", "$env.", "$nu.", "$", "$in", "$env.PATH", ".", "..", "./", "../", "~", "~/", "/",
    "src/", "nested dir/", "a.b", "0", "1.5", "true", "null", "1kb", "1..2",
    // brackets
    "(", ")", "{", "}", "[", "]", "{|x|", "{|", "(ls ", "[[a b]; [1 2]]", "{a: 1}", "r#'", "'#",
    // quotes, all three kinds, open and closed
    "\"", "'", "`", "\"abc\"", "'abc'", "`abc`", "\"abc", "'abc", "`abc", "\"a b", "'it''s'",
    "\"a\\\"b\"", "$\"", "$\"(", "$'",
    // unicode: accents, combining marks, emoji, CJK, right-to-left, zero width, odd case folding
    "ü", "ünï", "e\u{301}", "e\u{301}\u{302}\u{303}", "😀", "👨\u{200d}👩\u{200d}👧", "日本語", "שלום",
    "\u{200b}", "\u{feff}", "İ", "ß", "ﬁ", "\u{0}", "\u{7f}",
    // comments
    "#", "# c", "#!",
];

/// Separators between fragments: usually a space, sometimes none, a tab or a newline.
const SEPARATORS: &[&str] = &[" ", " ", " ", " ", "", "", "\t", "\n", "\r\n", "  "];

/// A nushell-ish line: fragments of the grammar and junk text, joined by separators.
fn any_line() -> impl Strategy<Value = String> {
    let fragment = prop_oneof![
        8 => prop::sample::select(FRAGMENTS).prop_map(str::to_owned),
        1 => "[ -~]{1,4}",
        1 => "\\PC{1,3}",
    ];
    let piece = (fragment, prop::sample::select(SEPARATORS)).prop_map(|(f, s)| format!("{f}{s}"));
    prop::collection::vec(piece, 0..12).prop_map(|pieces| pieces.concat())
}

/// A line and a raw cursor: usually inside the line (often not on a char boundary), sometimes at
/// its end, sometimes past it.
fn line_and_cursor() -> impl Strategy<Value = (String, usize)> {
    any_line().prop_flat_map(|line| {
        let len = line.len();
        let cursor = prop_oneof![1 => Just(len), 4 => 0..=len, 1 => len..len + 4];
        (Just(line), cursor)
    })
}

/// A world with files, executables-free `PATH` and a custom completer, shared by the cases.
fn grammar_world() -> World {
    let mut world = World::new(&[
        "plain.txt",
        "with space.txt",
        "it's.txt",
        "$dollar.txt",
        "ünï.txt",
        "emoji😀.txt",
        "nested dir/inner file.txt",
        "src/main.rs",
    ])
    .expect("the grammar world is made of ordinary names");
    world
        .run(
            "def comp [] { [apple banana cherry 'a b'] }
             def t [x: string@comp, --flag (-f): string@comp] {}",
        )
        .expect("the grammar world's definitions");
    world
}

#[test]
fn completion_never_panics_and_spans_are_sane() {
    let world = RefCell::new(grammar_world());
    check(64, line_and_cursor(), |(line, cursor)| {
        let candidates = world.borrow_mut().complete(&line, cursor);
        check_spans(&line, cursor, &candidates).or_else(fail)
    });
}

/// Lines that break completers, at every byte offset: the deterministic companion of the
/// property above.
#[rustfmt::skip]
const TRICKY: &[&str] = &[
    "", " ", "\t", "\n", "\r\n", "#", "# a comment", "ls # a comment ", "ls |", "ls|wh", "ls;ls",
    "(ls ", "[1 2 3] | each {|x| $x ", "[1 2 3] | each {|x| $x + ", "ls | where size ",
    "ls | get na", "{a: ", "{a: (ls ", "let x = {a: 1}; $x.", "$env.config.completions.",
    "\"string with $(ls ", "$\"interp ($nu.", "\"unterminated", "'unterminated", "`unterminated",
    "r#'raw string", "ls \"my dir/", "ls 'nested dir/", "ls nested\\ dir/", "ls ~/", "ls ../..",
    "ls --long=t", "ls -- -", "^ls --a", "% ls", "ls o> ", "ls e>| ", "ls | save -f ",
    "use std/ass", "use std [a", "overlay use s", "def f [x: string@co", "def f [--",
    "if true { ls } el", "match $x { {a: $y} => $", "try { ls } catch {|e| $e.m", "@example \"x\" { ",
    "alias f = ^ls; f ", "ls ünï", "ls emoji😀", "ls e\u{301}", "ls \u{200b}", "日本語 ", "ls 日本語/",
    "let 😀 = 1; $😀", "ls \u{0}", "1 + ", "1..", "'a' =~ ", "ls ...[", "ls \\", "ls \\\nl",
    "t ", "t a", "t -", "t --flag ", "t -f a", "fake-cmd ", "fake-cmd -f ",
];

#[test]
fn tricky_lines_have_sane_spans_at_every_cursor() {
    let mut world = grammar_world();
    for line in TRICKY {
        // Every byte offset, including the ones inside a char, and a few past the end.
        for cursor in 0..line.len() + 3 {
            let candidates = world.complete(line, cursor);
            if let Err(problem) = check_spans(line, cursor, &candidates) {
                panic!("{problem}");
            }
        }
    }
}

// ---- escaping round trip -----------------------------------------------------------------------

/// How the argument is open on the line when the user completes: not quoted, or inside an
/// unterminated quote of one of the three kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Quote {
    Bare,
    Double,
    Single,
    Backtick,
}

impl Quote {
    const ALL: [Quote; 4] = [Quote::Bare, Quote::Double, Quote::Single, Quote::Backtick];

    /// The text that opens the argument.
    fn open(self) -> &'static str {
        match self {
            Quote::Bare => "",
            Quote::Double => "\"",
            Quote::Single => "'",
            Quote::Backtick => "`",
        }
    }

    /// Whether the user can type `c` literally at this point of the argument and mean it: not a
    /// character that closes the quote or escapes (inside a quote), not one that splits the word,
    /// opens a sub-expression, a variable or a comment, or is a glob (bare).
    fn types(self, c: char) -> bool {
        match self {
            Quote::Bare => !c.is_whitespace() && !"\"'`$#;|()[]{}\\*?<>^".contains(c),
            Quote::Double => c != '"' && c != '\\' && c != '\n',
            Quote::Single => c != '\'' && c != '\n',
            Quote::Backtick => c != '`' && c != '\n',
        }
    }
}

/// The text the user has typed after `open `: the directory part and the first `want` chars of
/// `leaf`, cut shorter (down to none) until every char is one that `quote` lets the user type.
/// A bare word cannot start with `-` (a flag), `~` (the home directory) or `=` (an operator)
/// unless it is empty. `None` when even the directory part cannot be typed this way.
fn typed_prefix(quote: Quote, dir: &str, leaf: &str, want: usize) -> Option<String> {
    // A lone `~` completes the home directory, in a quote or not; `..` and `...` as the last
    // component walk up; `&&` bare ends the command.
    let typable = |text: &str| {
        let last = text.rsplit('/').next().unwrap_or(text);
        text.chars().all(|c| quote.types(c))
            && !(quote == Quote::Bare && (text.starts_with(['-', '~', '=']) || text.contains("&&")))
            && text != "~"
            && !(last.len() >= 2 && last.bytes().all(|b| b == b'.'))
    };
    let leaf_chars: Vec<char> = leaf.chars().collect();
    (0..=want.min(leaf_chars.len()))
        .rev()
        .map(|k| format!("{dir}{}", leaf_chars[..k].iter().collect::<String>()))
        .find(|typed| typed.is_empty() || typable(typed))
}

/// Complete `open <typed>` for the file `dir`/`leaf`, accept the candidate that displays that file,
/// and check that the accepted argument is that file: as the parser reads it, as `open` reads it
/// and as `ls` globs it.
///
/// `Ok(false)` when this quoting cannot express the typed prefix (nothing was checked).
fn round_trip(
    world: &mut World,
    quote: Quote,
    dir: &str,
    leaf: &str,
    want: usize,
) -> Result<bool, String> {
    let Some(typed) = typed_prefix(quote, dir, leaf, want) else {
        return Ok(false);
    };
    let rel = format!("{dir}{leaf}");
    let line = format!("open {}{typed}", quote.open());
    let candidates = world.complete_at_end(&line);
    let Some(candidate) = candidates.iter().find(|c| c.display == rel) else {
        let shown: Vec<_> = candidates.iter().map(|c| &c.display).collect();
        return Err(format!(
            "no candidate displays {rel:?} for {line:?}; got {shown:?}"
        ));
    };
    let accepted = accept(&line, candidate);
    let context = format!("{rel:?}: {line:?} + {candidate:?} = {accepted:?}");

    // As the parser reads it: the argument is the file (relative, or made absolute).
    let argument = first_argument(&world.engine, &world.stack, &accepted)
        .map_err(|error| format!("{context}: {error}"))?;
    let absolute = world.cwd().join(&rel).to_string_lossy().into_owned();
    if argument != rel && argument != absolute {
        return Err(format!("{context}: the argument reads as {argument:?}"));
    }

    // Past the parser, `open` and `ls` change two kinds of name whatever the quoting: they strip
    // control characters such as CR from their argument (`strip_ansi_string_unlikely`), and they
    // expand a component of three or more dots to `../..` (`expand_path_with`). The argument
    // above is what completion controls.
    if rel.contains('\r')
        || rel
            .split('/')
            .any(|c| c.len() >= 3 && c.bytes().all(|b| b == b'.'))
    {
        return Ok(true);
    }

    // As `open` reads it: it opens that file, and nothing else.
    let rest = &accepted["open".len()..];
    match world.eval(&format!("open --raw{rest} | into string")) {
        Ok(Value::String { val, .. }) if val == format!("content:{rel}") => {}
        other => return Err(format!("{context}: `open` gives {other:?}")),
    }

    // As `ls` globs it: the token matches that file only.
    match world.eval(&format!("ls -D{rest} | get name")) {
        Ok(Value::List { vals, .. }) => {
            let names: Vec<_> = vals
                .iter()
                .map(|v| match v {
                    Value::String { val, .. } => val.trim_start_matches("./").to_owned(),
                    other => format!("{other:?}"),
                })
                .collect();
            // `ls` shows control characters of a name as `\u{..}` escapes.
            let listed: String = rel
                .chars()
                .flat_map(|c| {
                    if c.is_control() {
                        c.escape_unicode().collect::<Vec<_>>()
                    } else {
                        vec![c]
                    }
                })
                .collect();
            if names != [listed] {
                return Err(format!("{context}: `ls` matches {names:?}"));
            }
        }
        other => return Err(format!("{context}: `ls` gives {other:?}")),
    }
    Ok(true)
}

/// Directories every case world holds a copy of the file in: one plain, one with a space.
const NESTED: [&str; 2] = ["plain/", "dir with space/"];

/// A world with `leaf` at the root and in both [`NESTED`] directories, and decoys a glob in the
/// name would also match. `None` if the filesystem refuses the name.
fn escaping_world(leaf: &str) -> Option<World> {
    let entries: Vec<String> = ["", NESTED[0], NESTED[1]]
        .iter()
        .map(|dir| format!("{dir}{leaf}"))
        .collect();
    let entries: Vec<&str> = entries.iter().map(String::as_str).collect();
    let world = World::new(&entries).ok()?;
    let globbed = leaf.replace(['*', '?', '[', ']', '{', '}', ','], "x");
    let decoys = [
        "x".to_owned(),
        "a".to_owned(),
        "xx".to_owned(),
        globbed.clone(),
        format!("{globbed}x"),
        leaf.replace(['[', ']'], ""),
        leaf.to_lowercase(),
    ];
    for dir in ["", NESTED[0], NESTED[1]] {
        for decoy in &decoys {
            // A decoy that the filesystem refuses (it is the file itself, say) is no decoy.
            let _ = world.add(&format!("{dir}{decoy}"));
        }
    }
    Some(world)
}

/// Names that are hard to spell: [`WEIRD`] leaves, names that read as other types, and names
/// built from awkward fragments.
fn file_name() -> impl Strategy<Value = String> {
    const LITERALS: &[&str] = &[
        "123",
        "true",
        "false",
        "null",
        "1.5",
        "-1",
        "0x1f",
        "1e3",
        "inf",
        "nan",
        "1kb",
        "5sec",
        "$nu",
        "$env",
        "$x",
        "r#'x'#",
        "a b",
        "a  b",
        " lead",
        "trail ",
        "-",
        "--",
        "-a",
        "--flag",
        "~",
        "~/x",
        "~user",
        "..a",
        "...",
        "a..b",
        "\u{e9}",
        "e\u{301}",
        "\u{1e9b}\u{323}",
        "\u{212b}",
        "\u{c5}",
        "\u{41}\u{30a}",
        "ﬁne",
        "İ",
        "ß",
        "😀",
        "a\u{200b}b",
        "[a]",
        "{a,b}",
        "*",
        "?",
        "**",
        "a*b",
        "a?b",
        "[",
        "]",
        "{",
        "}",
        "(",
        ")",
        "(a)",
        "$(ls)",
        "$(",
        "'",
        "''",
        "\"",
        "\"\"",
        "`",
        "``",
        "\\",
        "\\n",
        "a\\ b",
        "#",
        "# x",
        "a;b",
        "a|b",
        "a&b",
        "a<b",
        "a>b",
        "a=b",
        "a,b",
        "%",
        "!",
        "!!",
        "@",
        "^",
        "^ls",
        "+",
        ".",
        "a.",
        "..a",
        ".a",
        "tab\there",
        "a\nb",
    ];
    let weird_leaves: Vec<&'static str> = WEIRD
        .iter()
        .filter(|w| !w.contains('/') && !w.ends_with('/'))
        .copied()
        .collect();
    prop_oneof![
        3 => prop::sample::select(weird_leaves).prop_map(str::to_owned),
        3 => prop::sample::select(LITERALS).prop_map(str::to_owned),
        4 => prop::collection::vec(
            prop::sample::select(&[
                "a", "b", "x", "1", " ", "'", "\"", "`", "$", "#", ";", "|", "*", "?", "[", "]",
                "{", "}", "(", ")", "-", "~", "\\", ".", "&", "=", ",", "%", "!", "@", "^", "<", ">",
                "é", "e\u{301}", "😀", ".txt",
            ][..]),
            1..6,
        )
        .prop_map(|parts| parts.concat()),
    ]
    .prop_filter("cannot be a file name", |name| {
        !matches!(name.as_str(), "." | "..") && !name.contains(['/', '\0'])
    })
    .prop_filter("is the name of a nested directory", |name| {
        NESTED.iter().all(|dir| dir.trim_end_matches('/') != name)
    })
}

/// The escaping round trip over generated names.
#[test]
fn accepted_file_names_read_back_as_the_file() {
    let checked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = std::sync::Arc::clone(&checked);
    check(
        64,
        (
            file_name(),
            0usize..12,
            prop::sample::select(Quote::ALL.to_vec()),
            prop::option::of(prop::sample::select(NESTED.to_vec())),
        ),
        move |(leaf, want, quote, nested)| {
            // A name the filesystem refuses is not a case.
            let Some(mut world) = escaping_world(&leaf) else {
                return Err(TestCaseError::reject("the filesystem refuses the name"));
            };
            let dir = nested.unwrap_or("");
            let outcome = round_trip(&mut world, quote, dir, &leaf, want);
            if matches!(outcome, Ok(true)) {
                counted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            outcome.map(|_| ()).or_else(fail)
        },
    );
    // The property is only worth its name if the world and the quoting rules let it check
    // something: an engine that answers nothing would otherwise pass.
    let checked = checked.load(std::sync::atomic::Ordering::Relaxed);
    assert!(checked > 20, "only {checked} of 64 cases were checked");
}

/// The same round trip over every [`WEIRD`] file at once: each in its own directory depth, every
/// way of quoting, every prefix length. Many names share one world, as they do for a user.
#[test]
fn weird_files_round_trip_in_one_world() {
    let mut world = World::new(WEIRD).expect("WEIRD names fit this filesystem");
    let mut failures = Vec::new();
    let mut checked = 0;
    for entry in WEIRD.iter().filter(|w| !w.ends_with('/')) {
        let (dir, leaf) = entry
            .rsplit_once('/')
            .map_or(("", *entry), |(d, l)| (&entry[..d.len() + 1], l));
        for quote in Quote::ALL {
            for want in 0..=leaf.chars().count() {
                match round_trip(&mut world, quote, dir, leaf, want) {
                    Ok(true) => checked += 1,
                    Ok(false) => {}
                    Err(error) => failures.push(error),
                }
            }
        }
    }
    assert!(checked > 100, "only {checked} round trips applied");
    assert!(
        failures.is_empty(),
        "{} of {} round trips failed:\n{}",
        failures.len(),
        checked + failures.len(),
        failures.join("\n")
    );
}

/// Round-trip the single file `name` in every way of quoting, at the root.
fn round_trip_everywhere(name: &str) -> Result<(), String> {
    let mut world = escaping_world(name).ok_or("the filesystem refuses the name")?;
    let mut failures = Vec::new();
    let mut checked = 0;
    for quote in Quote::ALL {
        for want in 0..=name.chars().count() {
            match round_trip(&mut world, quote, "", name, want) {
                Ok(true) => checked += 1,
                Ok(false) => {}
                Err(error) => failures.push(error),
            }
        }
    }
    if !failures.is_empty() {
        Err(failures.join("\n"))
    } else if checked == 0 {
        Err(format!("no quoting of {name:?} could be checked"))
    } else {
        Ok(())
    }
}

#[test]
fn literal_names_are_quoted() {
    for name in ["true", "false", "null", "="] {
        if let Err(error) = round_trip_everywhere(name) {
            panic!("{error}");
        }
    }
}

#[test]
fn double_ampersand_names_are_quoted() {
    if let Err(error) = round_trip_everywhere("&&") {
        panic!("{error}");
    }
}

#[test]
fn dots_only_names_are_quoted() {
    for name in ["...", "...."] {
        if let Err(error) = round_trip_everywhere(name) {
            panic!("{error}");
        }
    }
}

#[test]
fn names_with_control_whitespace_are_quoted() {
    for name in ["tab\there", "new\nline", "carriage\rreturn"] {
        if let Err(error) = round_trip_everywhere(name) {
            panic!("{error}");
        }
    }
}

#[test]
fn leading_tilde_names_are_quoted() {
    if let Err(error) = round_trip_everywhere("~tilde.txt") {
        panic!("{error}");
    }
}

// ---- spelling: `quote` reads back as the text ----------------------------------------------------

/// Text that is hard to spell: unicode, control characters, quotes, sigils, literals.
fn any_text() -> impl Strategy<Value = String> {
    #[rustfmt::skip]
    const PIECES: &[&str] = &[
        "a", "b", "1", "0x", "0b1", "e3", ".", "..", "...", "-", "--", "~", "~/", "$", "$x", "#", "'",
        "\"", "`", "\\", " ", "\t", "\n", "\r", "\0", "\u{7f}", "\u{1b}", "\u{85}", "*", "?",
        "[", "]", "{", "}", "(", ")", "|", ";", "&&", "&", "=", "==", ">", "<", "^", "%", "@", "true",
        "null", "inf", "nan", "kb", "sec", "5sec", "2024-01-15", "T", "r#", "r#'", "é", "e\u{301}",
        "😀", "\u{200b}", ",", ":", "!", "+", "o>", "e>|",
    ];
    prop_oneof![
        3 => any::<String>(),
        6 => prop::collection::vec(prop::sample::select(PIECES), 0..6)
            .prop_map(|pieces| pieces.concat()),
    ]
}

/// Commands whose argument slot is a string, any value, a path, a glob.
const SLOT_DEFINITIONS: &str = "def s [x: string] { $x }
    def a [x: any] { $x }
    def p [x: path] { $x }
    def g [x: glob] { $x }";

/// Spell `text` as `how` says and check that every slot reads it back as `text`: a string, `any`
/// (so not a number or a keyword), a path (not expanded), a glob (not expanded, when it has
/// glob characters) and a cell-path member.
fn read_back(world: &World, text: &str, how: Spelling) -> Result<(), String> {
    let token = quote(text, how);
    let context = format!("{text:?} spelled {token} with {how:?}");
    for slot in ["s", "a"] {
        let line = format!("{slot} {token}");
        match first_argument(&world.engine, &world.stack, &line) {
            Ok(read) if read == text => {}
            other => return Err(format!("{context}: `{line}` reads {other:?}")),
        }
    }
    // A path slot also normalizes the separators and dots it is given: out of scope for a name.
    if !text.contains(['/', '\\']) && !matches!(text, "." | "..") {
        let line = format!("p {token}");
        match first_argument(&world.engine, &world.stack, &line) {
            Ok(read) if read == text => {}
            other => return Err(format!("{context}: `{line}` reads {other:?}")),
        }
    }
    // A glob slot keeps the text, and does not expand it unless the spelling says it may.
    if how.glob {
        match world.eval(&format!("g {token}")) {
            Ok(Value::Glob { val, no_expand, .. })
                if val == text && (no_expand || !text.contains(['*', '?', '['])) => {}
            other => return Err(format!("{context}: `g` reads {other:?}")),
        }
    }
    // A cell-path member.
    if how.member {
        match world.eval(&format!("{{}} | insert {token} 1 | columns | first")) {
            Ok(Value::String { val, .. }) if val == text => {}
            other => return Err(format!("{context}: as a member it reads {other:?}")),
        }
    }
    Ok(())
}

/// Every way of asking `quote` for a spelling.
fn spellings() -> Vec<Spelling> {
    let mut all = Vec::new();
    for inside in [
        None,
        Some(OpenQuote::Double),
        Some(OpenQuote::Single),
        Some(OpenQuote::Backtick),
    ] {
        for glob in [false, true] {
            all.push(Spelling {
                glob,
                inside,
                ..Spelling::default()
            });
        }
    }
    all
}

fn spelling_world() -> World {
    let mut world = World::new(&[]).expect("an empty directory");
    world.run(SLOT_DEFINITIONS).expect("slot definitions");
    world
}

/// The parser reads back what `quote` writes, for any text, in a plain slot and inside each kind
/// of open quote (the spelling stays in it when it can).
#[test]
fn quote_reads_back_as_the_text() {
    let world = spelling_world();
    check(256, any_text(), |text| {
        for how in spellings() {
            read_back(&world, &text, how).or_else(fail)?;
        }
        Ok(())
    });
}

/// The same for a cell-path member, whose slot splits on `.`, `?` and `!`.
#[test]
fn quote_reads_back_as_a_cell_path_member() {
    let world = spelling_world();
    check(128, any_text(), |text| {
        // A member is at least one character, and a record cannot hold an empty column twice.
        for inside in [None, Some(OpenQuote::Double)] {
            let how = Spelling {
                inside,
                member: true,
                ..Spelling::default()
            };
            read_back(&world, &text, how).or_else(fail)?;
        }
        Ok(())
    });
}

/// The hand-picked texts that the quoting rules single out, in every slot and spelling.
#[test]
fn quote_reads_back_the_tricky_texts() {
    let world = spelling_world();
    let mut failures = Vec::new();
    for text in WEIRD
        .iter()
        .copied()
        .chain(["", "=", "&&", "...", "~", "~x", "o>", "2>&1", "-", "\u{0}"])
    {
        for how in spellings() {
            if let Err(error) = read_back(&world, text, how) {
                failures.push(error);
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// ---- narrowing and the cache -------------------------------------------------------------------

/// Words the narrowing property draws prefixes from.
const VOCABULARY: &[&str] = &[
    "alpha",
    "alphabet",
    "beta",
    "gamma",
    "delta.txt",
    "delta.rs",
    "ünï",
    "plain.txt",
    "src",
    "with space.txt",
    "apple",
    "apricot",
    "banana",
    "ls",
    "let",
    "str",
    "std",
    "fake-cmd",
    "help",
    "--help",
    "--raw",
    "PATH",
    "config",
    "completions",
];

/// Sites to complete at: the text before the token. Whether the site completes file names
/// decides the world it is asked in: elsewhere the world has no files, because a site that matches
/// nothing falls back to file names (see `known_bug_narrowing_falls_back_to_files`), and typing
/// more is then allowed to add candidates.
const SITES: &[(bool, &str)] = &[
    (true, "open "),
    (true, "cd "),
    (true, "ls "),
    (false, ""),
    (false, "ls --"),
    (false, "$"),
    (false, "$env."),
    (false, "t "),
    (false, "ls | where "),
];

/// The text typed so far: a prefix of a word, or letters.
fn typed_text() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => prop::sample::select(VOCABULARY).prop_flat_map(|word| {
            let chars: Vec<char> = word.chars().collect();
            (0..=chars.len()).prop_map(move |k| {
                // What can be typed as one bare word.
                chars[..k].iter().copied().take_while(|c| Quote::Bare.types(*c)).collect()
            })
        }),
        1 => "[a-z_.]{0,6}",
    ]
}

#[test]
fn narrowing_is_monotone_and_cache_coherent() {
    let definitions = "def comp [] { [apple apricot banana 'a b'] }
                       def t [x: string@comp] {}";
    let mut with_files = World::new(&[
        "alpha",
        "alphabet.txt",
        "beta",
        "gamma.nu",
        "delta.txt",
        "delta.rs",
        "ünï.txt",
        "plain.txt",
        "with space.txt",
        "src/main.rs",
        "src/mod.rs",
    ])
    .expect("ordinary names");
    let mut without_files = World::new(&[]).expect("an empty directory");
    for world in [&mut with_files, &mut without_files] {
        world.run(definitions).expect("definitions");
    }
    let worlds = RefCell::new([without_files, with_files]);
    check(
        32,
        (prop::sample::select(SITES), typed_text()),
        |((files, site), typed)| {
            // After `$` or `.` the next `.` starts a cell path: a different site, not narrowing.
            let typed: String = if site.ends_with(['$', '.']) {
                typed
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect()
            } else {
                typed
            };
            let worlds = worlds.borrow();
            let world = &worlds[usize::from(files)];
            let mut used = world.session();
            let mut previous: Option<(String, HashSet<String>)> = None;
            let boundaries = typed
                .char_indices()
                .map(|(i, _)| i)
                .chain([typed.len()])
                .collect::<Vec<_>>();
            for end in boundaries {
                let line = format!("{site}{}", &typed[..end]);
                let answer = used.complete(&line, line.len());

                // Asking twice gives the same answer.
                let again = used.complete(&line, line.len());
                if again != answer {
                    return fail(format!(
                        "{line:?}: asking twice differs: {answer:?} vs {again:?}"
                    ));
                }
                // A completer that has answered earlier prefixes agrees with a fresh one.
                let fresh = world.session().complete(&line, line.len());
                if fresh != answer {
                    return fail(format!(
                        "{line:?}: after {previous:?} the completer says {answer:?}, a fresh one {fresh:?}"
                    ));
                }
                // Typing one more character never adds a candidate, unless the word turns into
                // a flag (a leading `-`), which is a different site.
                // A candidate offered as a replacement for what was typed (a typo correction)
                // is not a match that typing more could narrow.
                let typed_len = typed[..end].chars().count();
                let now: HashSet<String> = answer
                    .iter()
                    .filter(|c| typed_len == 0 || c.match_indices.as_deref() != Some(&[]))
                    .map(|c| c.value.clone())
                    .collect();
                if let Some((before_line, before)) = &previous {
                    // A word with a leading `-` is a flag, a minus sign or a negative number,
                    // depending on the site and on what follows: no law relates it to its
                    // shorter prefixes, only to what a fresh completer says.
                    let dashed = |l: &str| l[site.len()..].starts_with('-');
                    // A word of three or more dots names a directory further up
                    // (`...` is `../..`): another dot lists another directory.
                    let dotted = |l: &str| {
                        let word = l[site.len()..]
                            .rsplit(['/', '\\'])
                            .next()
                            .unwrap_or_default();
                        word.len() >= 3 && word.chars().all(|c| c == '.')
                    };
                    let same_site = !dashed(before_line)
                        && !dashed(&line)
                        && !dotted(before_line)
                        && !dotted(&line);
                    let added: Vec<_> = now.difference(before).collect();
                    if same_site && !added.is_empty() {
                        return fail(format!("{line:?} adds {added:?} to {before_line:?}"));
                    }
                }
                previous = Some((line, now));
            }
            Ok(())
        },
    );
}

/// With the cursor at the end of the line, the editor completes from the parse the highlighter
/// makes of the line, painted before or after the request. The answer is that of a completer
/// that parses for itself, for any line and cursor.
#[test]
fn completing_from_the_highlighters_parse_gives_the_same_answer() {
    let world = RefCell::new(grammar_world());
    check(
        64,
        (line_and_cursor(), any::<bool>()),
        |((line, cursor), painted_first)| {
            let world = world.borrow();
            let alone = world.session().complete(&line, cursor);
            let mut sharing = world.sharing_session();
            if painted_first {
                sharing.paint(&line, cursor);
            }
            let shared = sharing.complete(&line, cursor);
            // And once more, from the parse the first request left in the cache.
            let again = sharing.complete(&line, cursor);
            if shared != alone || again != alone {
                return fail(format!(
                    "{line:?} at {cursor} (painted first: {painted_first}): alone {alone:?}, sharing {shared:?}, then {again:?}"
                ));
            }
            Ok(())
        },
    );
}

// ---- the cache gives what a fresh completer gives ----------------------------------------------

/// One step of an editing session: a change to the line, or to the disk under it.
#[derive(Debug, Clone)]
enum Step {
    /// Type a character at the end of the token.
    Type(char),
    /// Delete the last character of the token.
    Backspace,
    /// Delete the whole token.
    Clear,
    /// Make a file (or a directory, with a trailing `/`) in the working directory.
    AddFile(&'static str),
    /// Put an executable on `PATH`.
    AddExecutable(&'static str),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        8 => prop::sample::select(&['a', 'b', 'e', 'z', 't', 'r', '.', '/', '-', 's', 'ü'][..]).prop_map(Step::Type),
        4 => Just(Step::Backspace),
        1 => Just(Step::Clear),
        1 => prop::sample::select(&["alpine.txt", "betamax", "src/new.rs", "zeta.txt", "zoo/"][..])
            .prop_map(Step::AddFile),
        1 => prop::sample::select(&["zeta-new", "zz-top", "alp-exec"][..]).prop_map(Step::AddExecutable),
    ]
}

/// A completer that has answered before, and was kept through edits to the line and to the disk,
/// answers as a fresh one does: what it remembers of `PATH`, of directories and of custom
/// completers never shows.
#[test]
fn a_cached_answer_equals_a_fresh_one_through_edits() {
    const SITES: &[&str] = &[
        "",
        "t ",
        "ls ",
        "ls src/",
        "cd ",
        "open ",
        "echo (t ",
        "ls | where ",
    ];
    check(
        24,
        (
            prop::sample::select(SITES),
            prop::collection::vec(step(), 1..24),
        ),
        |(site, steps)| {
            let Ok(mut world) = World::new(&[
                "alpha",
                "alphabet.txt",
                "beta",
                "gamma.nu",
                "src/main.rs",
                "src/mod.rs",
                "ünï.txt",
            ]) else {
                return Err(TestCaseError::reject("the filesystem refuses a name"));
            };
            world
                .set_path_executables(&["ztool", "zeta-run", "zshell"])
                .or_else(fail)?;
            world
                .run(
                    "def comp [] { [apple apricot banana 'a b'] }
                     def t [x: string@comp] {}",
                )
                .or_else(fail)?;
            world.age_directories().or_else(fail)?;

            // Long-lived: it keeps what it learns from one step to the next.
            let mut used = world.session();
            let mut token = String::new();
            for step in steps {
                match step {
                    Step::Type(c) => token.push(c),
                    Step::Backspace => {
                        token.pop();
                    }
                    Step::Clear => token.clear(),
                    // A name that already exists is refused, which is no change.
                    Step::AddFile(name) => drop(world.add(name)),
                    Step::AddExecutable(name) => world.add_path_executable(name).or_else(fail)?,
                }
                let line = format!("{site}{token}");
                let answer = used.complete(&line, line.len());
                let fresh = world.session().complete(&line, line.len());
                if answer != fresh {
                    return fail(format!(
                        "{line:?} after {step:?}: the completer that remembers says {answer:?}, a fresh one {fresh:?}"
                    ));
                }
            }
            Ok(())
        },
    );
}

/// History lines to learn from: the commands and arguments the world below offers.
const HISTORY_LINES: &[&str] = &[
    "t apple",
    "t apricot",
    "t banana",
    "open alpha",
    "open beta",
    "cd beta",
    "alpha-run",
    "alpha-sun",
    "ls alphabet.txt",
    "str trim",
    "cargo build",
];

/// What history says may reorder the candidates, never choose them: a completer that has read a
/// history offers the same candidates as one that has not, and the same spans.
#[test]
fn the_history_boost_orders_but_never_selects() {
    let mut world = World::new(&["alpha", "alphabet.txt", "beta", "gamma.nu"]).expect("names");
    world
        .run(
            "def comp [] { [apple apricot banana 'a b'] }
             def t [x: string@comp] {}
             def alpha-run [] {}
             def alpha-sun [] {}",
        )
        .expect("definitions");
    let world = world;
    check(
        32,
        (
            prop::collection::vec(prop::sample::select(HISTORY_LINES), 0..40),
            prop::sample::select(SITES),
            typed_text(),
        ),
        |(history, (_, site), typed)| {
            let typed: String = if site.ends_with(['$', '.']) {
                typed
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect()
            } else {
                typed
            };
            let line = format!("{site}{typed}");
            let mut history_file = reedline::FileBackedHistory::default();
            for entry in history {
                reedline::History::save(
                    &mut history_file,
                    reedline::HistoryItem::from_command_line(entry),
                )
                .or_else(|error| fail(format!("{error}")))?;
            }
            let mut learned = world.session();
            learned.learn_usage(&history_file);
            let boosted = learned.complete(&line, line.len());
            let plain = world.session().complete(&line, line.len());

            let key = |candidates: &[Candidate]| {
                let mut keys: Vec<_> = candidates
                    .iter()
                    .map(|c| {
                        (
                            c.value.clone(),
                            c.span.start,
                            c.span.end,
                            c.match_indices.clone(),
                        )
                    })
                    .collect();
                keys.sort();
                keys
            };
            if key(&boosted) != key(&plain) {
                return fail(format!(
                    "{line:?}: the history changed what is offered: {plain:?} vs {boosted:?}"
                ));
            }
            Ok(())
        },
    );
}

/// `help al` offers `help aliases`; one character later, `help alp` matches no command and the
/// engine falls back to the files of the directory, so typing more ADDS candidates. The narrowing
/// property keeps `help` out of its sites for this reason.
#[test]
#[ignore = "known bug: `help al` -> `help alp` swaps the matching commands for a file-completion fallback"]
fn known_bug_narrowing_falls_back_to_files() {
    let mut world = World::new(&["alpha", "alphabet.txt"]).expect("ordinary names");
    let narrow = values(&world.complete_at_end("help al")).len();
    let before: HashSet<_> = world
        .complete_at_end("help al")
        .into_iter()
        .map(|c| c.value)
        .collect();
    let after: HashSet<_> = world
        .complete_at_end("help alp")
        .into_iter()
        .map(|c| c.value)
        .collect();
    assert!(
        after.is_subset(&before),
        "`help alp` adds {:?} to `help al` ({narrow} candidates)",
        after.difference(&before).collect::<Vec<_>>()
    );
}

/// After `--` every word is a positional, so a custom completer's values that start with `-`
/// must be completable and no flag may be offered.
#[test]
#[ignore = "known bug: after `--`, `t -- -` offers the command's flags and `t -- --am` offers no value"]
fn known_bug_values_after_end_of_options() {
    let mut world = World::new(&[]).expect("an empty directory");
    world
        .run("def comp [] { ['--amend' '-a' 'main'] }\ndef t [x: string@comp] {}")
        .expect("definitions");
    let flags = values(&world.complete_at_end("t -- -")).join(" ");
    assert!(!flags.contains("--help"), "`t -- -` offers flags: {flags}");
    let amend = values(&world.complete_at_end("t -- --am")).join(" ");
    assert!(amend.contains("--amend"), "`t -- --am` offers: {amend:?}");
}

/// With the `fuzzy` algorithm a command with a custom completer also offers every command whose
/// name fuzzily contains `t ` (`to csv`, ...), replacing the command word.
#[test]
#[ignore = "known bug: under fuzzy, `t ` also offers the commands `to csv`, ... over the command word"]
fn known_bug_fuzzy_argument_site_offers_command_heads() {
    let mut world = World::new(&[]).expect("an empty directory");
    world
        .run(
            "$env.config.completions.algorithm = \"fuzzy\"
             def comp [] { ['a-' 'a_'] }
             def t [x: string@comp] {}",
        )
        .expect("definitions");
    let shown = world.complete_at_end("t ");
    let strays: Vec<_> = shown.iter().filter(|c| c.span.start == 0).collect();
    assert!(
        strays.is_empty(),
        "`t ` offers {} command heads",
        strays.len()
    );
}

// ---- ranking laws ------------------------------------------------------------------------------

/// Distinct lowercase file names over a small alphabet, so that fuzzy matches overlap.
fn ranked_names() -> impl Strategy<Value = Vec<String>> {
    prop::collection::hash_set("[a-d][a-d_.-]{1,6}", 2..9).prop_map(|set| {
        let mut names: Vec<String> = set.into_iter().collect();
        names.sort();
        names
    })
}

/// Names and what is typed: a few letters, or the start of one of the names.
fn names_and_typed() -> impl Strategy<Value = (Vec<String>, String, bool)> {
    ranked_names().prop_flat_map(|names| {
        let own = names.clone();
        let typed = prop_oneof![
            1 => "[a-d][a-d_.-]{0,3}".boxed(),
            2 => (0..own.len(), 1usize..8)
                .prop_map(move |(i, k)| own[i].chars().take(k).collect::<String>())
                .boxed(),
        ];
        (Just(names), typed, any::<bool>())
    })
}

#[test]
fn fuzzy_ranking_laws() {
    check(32, names_and_typed(), |(names, typed, via_completer)| {
        // The names are files to `open`, or what a custom completer returns.
        let entries: Vec<&str> = names.iter().map(String::as_str).collect();
        let Ok(mut world) = World::new(if via_completer { &[] } else { &entries }) else {
            return Err(TestCaseError::reject("the filesystem refuses a name"));
        };
        let quoted: Vec<String> = names.iter().map(|n| format!("'{n}'")).collect();
        world
            .run(&format!(
                "$env.config.completions.algorithm = \"fuzzy\"
                     def comp [] {{ [{}] }}
                     def t [x: string@comp] {{}}",
                quoted.join(" ")
            ))
            .or_else(fail)?;
        let line = if via_completer {
            format!("t {typed}")
        } else {
            format!("open {typed}")
        };
        let first = world.complete_at_end(&line);
        // Only the candidates for the argument: with `fuzzy`, `t ` also offers the commands
        // `to csv`, ... as longer spellings of the command word, over a different span.
        let argument = line.len() - typed.len();
        let shown: Vec<&str> = first
            .iter()
            .filter(|c| c.span.start == argument)
            .map(|c| c.display.as_str())
            .collect();

        // Deterministic.
        let second = world.complete_at_end(&line);
        if first != second {
            return fail(format!(
                "{line:?} is not deterministic: {first:?} vs {second:?}"
            ));
        }
        // An exact match is first.
        if names.contains(&typed) && shown.first() != Some(&typed.as_str()) {
            return fail(format!("{line:?}: the exact match is not first: {shown:?}"));
        }
        // Every prefix match comes before every match that is only fuzzy.
        let first_fuzzy = shown.iter().position(|d| !d.starts_with(&typed));
        let last_prefix = shown.iter().rposition(|d| d.starts_with(&typed));
        if let (Some(fuzzy), Some(prefix)) = (first_fuzzy, last_prefix)
            && fuzzy < prefix
        {
            return fail(format!(
                "{line:?}: fuzzy-only {:?} is above prefix match {:?}: {shown:?}",
                shown[fuzzy], shown[prefix]
            ));
        }
        Ok(())
    });
}

/// `cd cr` in a repository offers the directory `crates/` first, and no multi-word command whose
/// letters merely contain `cd cr` (`commandline get-cursor`).
#[test]
fn cd_cr_puts_crates_first_and_offers_no_command() {
    let mut world = World::new(&[
        "crates/nu-cli/src/lib.rs",
        ".cargo/config.toml",
        "docs/a.md",
        "devdocs/b.md",
        "target/debug/x",
        "scripts/run.sh",
        "tests/t.rs",
        "Cargo.toml",
        "CLAUDE.md",
    ])
    .expect("ordinary names");
    let line = "cd cr";
    let offered = world.complete_at_end(line);
    let argument: Vec<&str> = offered
        .iter()
        .filter(|c| c.span.start == "cd ".len())
        .map(|c| c.display.as_str())
        .collect();
    assert_eq!(argument.first(), Some(&"crates/"), "{argument:?}");
    assert!(
        !offered.iter().any(|c| c.value.starts_with("commandline")),
        "{:?}",
        values(&offered)
    );
}

/// A needle with spaces is matched word by word, also at the head of a line: `str tri` finds
/// `str trim`, and `cd cr` finds no command.
#[test]
fn multi_word_command_names_match_word_by_word() {
    let mut world = World::new(&[]).expect("an empty directory");
    let shown = |world: &mut World, line: &str| {
        values(&world.complete_at_end(line))
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let trim = shown(&mut world, "str tri");
    assert!(trim.contains(&"str trim".to_owned()), "{trim:?}");
    let cd = shown(&mut world, "cd cr");
    assert!(cd.is_empty(), "{cd:?}");
}
