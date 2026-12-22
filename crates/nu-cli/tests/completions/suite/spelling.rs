//! What is offered is spelled so that the shell reads it as what it is: a file that is taken is
//! the file that is opened, and a word that is quoted is read back as the word.
//!
//! Nobody lists the names that go wrong, so they are made here: of the pieces of text that mean
//! something to the parser, put together at random.

use super::{
    laws,
    shell::{CURSOR, Shell},
};
use nu_cli::quote::{Quote, Spelling, quote};
use nu_protocol::Value;
use proptest::prelude::*;
use std::{
    fs,
    io::Write as _,
    sync::atomic::{AtomicUsize, Ordering},
};

/// Text that is something else than text where the parser finds it bare: a number, a flag, a
/// variable, a pattern, a quote, the end of a word.
#[rustfmt::skip]
const PIECES: &[&str] = &[
    "a", "b", "1", "123", "1.5", "-1", "0x1f", "0b1", "1e3", ".", "..", "...", "..a", "a..b", "-", "--", "-a",
    "--flag", "~", "~/", "~/x", "~user", "$", "$x", "$nu", "$env", "#", "# x", "'", "''", "\"", "\"\"", "`", "``",
    "r#", "r#'", "r#'x'#", "\\", "\\n", "a\\ b", " ", "a b", "a  b", " lead", "trail ", "\t", "tab\there", "\n",
    "a\nb", "\r", "\0", "\u{7f}", "\u{1b}", "\u{85}", "*", "?", "**", "a*b", "a?b", "[a]", "{a,b}", "[", "]", "{",
    "}", "(", ")", "(a)", "$(ls)", "$(", "|", "a|b", ";", "a;b", "&&", "&", "a&b", "=", "==", "a=b", ">", "a>b",
    "<", "a<b", "^", "^ls", "%", "@", "!", "!!", "+", ",", "a,b", ":", "o>", "e>|", "true", "false", "null", "inf",
    "nan", "1kb", "kb", "5sec", "sec", "2024-01-15", "T", "\u{e9}", "e\u{301}", "\u{1e9b}\u{323}", "\u{212b}",
    "\u{c5}", "\u{41}\u{30a}", "ﬁne", "İ", "ß", "😀", "a\u{200b}b", "\u{200b}", ".txt",
];

/// Names a file has that a shell has to spell with care, one for each way there is to go wrong.
#[rustfmt::skip]
const NAMES: &[&str] = &[
    "plain.txt", "with space.txt", "it's.txt", "q\"uote.txt", "back`tick.txt", "$dollar.txt", "(paren).txt",
    "[bracket].txt", "{brace}.txt", "semi;colon.txt", "pi|pe.txt", "hash#tag.txt", "-dash.txt", "~tilde.txt",
    "back\\slash.txt", "star*.txt", "tool*", "q?mark.txt", "a,b.txt", "x=y.txt", "amp&ersand.txt", "100%.txt",
    "ünï.txt", "emoji😀.txt", "İstanbul.txt", "straße.txt", "ﬁne.txt", "e\u{301}.txt", "true", "null", "123",
    "1.5", "0x1f", "a.b.c", ".hidden", "=", "&&", "...", "....", "tab\there", "new\nline", "carriage\rreturn",
];

/// How a word is begun: bare, or in one of the quotes.
const OPENED: [&str; 4] = ["", "\"", "'", "`"];

/// Where a file is, from the directory of the shell.
const DIRECTORIES: [&str; 3] = ["", "plain/", "dir with space/"];

/// A shell with the file `name` in each of [`DIRECTORIES`], among the files a wrong spelling of
/// it would open instead: those its pattern characters match, the name without its brackets,
/// and the name in small letters. A file says where it is. `None` where the file system does
/// not take the name, or keeps it spelled otherwise, as Windows drops a trailing dot.
fn among_neighbours(name: &str) -> Option<Shell> {
    let shell = Shell::new();
    let put = |file: &str| {
        let mut created = fs::File::create_new(shell.here().join(file))?;
        created.write_all(file.as_bytes())
    };
    let matched = name.replace(['*', '?', '[', ']', '{', '}', ','], "x");
    let neighbours = [
        "x".to_owned(),
        "a".to_owned(),
        "xx".to_owned(),
        format!("{matched}x"),
        matched,
        name.replace(['[', ']'], ""),
        name.to_lowercase(),
    ];
    for directory in DIRECTORIES {
        fs::create_dir_all(shell.here().join(directory)).ok()?;
        put(&format!("{directory}{name}")).ok()?;
        fs::read_dir(shell.here().join(directory))
            .ok()?
            .filter_map(Result::ok)
            .any(|entry| entry.file_name() == name)
            .then_some(())?;
        for neighbour in &neighbours {
            // One that is the name, or is another of them, is there already.
            let _ = put(&format!("{directory}{neighbour}"));
        }
    }
    Some(shell)
}

/// Whether `text` is read as the start of one word when it is typed after `opened`: a bare word
/// ends at a space and has characters that are code, and a quote ends at its own character.
/// Dots alone are the directory above, whatever they are typed in.
fn is_typed_as_text(opened: &str, text: &str) -> bool {
    let of_the_word = |c: char| match opened {
        "" => !c.is_whitespace() && !"\"'`$#;|()[]{}\\*?<>^".contains(c),
        "\"" => !matches!(c, '"' | '\\' | '\n'),
        quote => !quote.contains(c) && c != '\n',
    };
    let last = text.rsplit('/').next().unwrap_or(text);
    text.chars().all(of_the_word)
        && !(opened.is_empty() && (text.starts_with(['-', '~', '=']) || text.contains("&&")))
        && text != "~"
        && !(last.len() >= 2 && last.bytes().all(|byte| byte == b'.'))
}

/// **a file that is taken is the file that is opened**: with as many as `most` characters of
/// the name typed after `opened`, the file is offered, and the line with the offer taken is
/// read as the file and opens it.
///
/// `Ok(false)` when nothing of the file can be typed there, as nothing of a file in a directory
/// with a space in its name can be typed bare.
fn taken_is_opened(
    shell: &Shell,
    opened: &str,
    directory: &str,
    name: &str,
    most: usize,
) -> Result<bool, String> {
    let file = format!("{directory}{name}");
    let ends = name.char_indices().map(|(at, _)| at).chain([name.len()]);
    let beginnings: Vec<_> = ends
        .take(most + 1)
        .map(|end| &file[..directory.len() + end])
        .collect();
    let Some(typed) = beginnings
        .into_iter()
        .rev()
        .find(|typed| typed.is_empty() || is_typed_as_text(opened, typed))
    else {
        return Ok(false);
    };

    let asked = shell.at(&format!("open {opened}{typed}"));
    let Some(offer) = asked.offers.iter().find(|offer| offer.shown == file) else {
        return Err(format!("`{}` does not offer {file:?}", asked.shown()));
    };
    let taken = offer.taken.replace(CURSOR, "");
    let wrong = |what: &str| {
        format!(
            "{file:?} taken at `{}` is `{taken}`, which {what}",
            asked.shown()
        )
    };
    match shell.reads(&taken) {
        Ok(Value::String { val, .. } | Value::Glob { val, .. }) if val == file => {}
        read => return Err(wrong(&format!("is read as {read:?}"))),
    }
    // `open` reads these names as others, however they are spelled: it takes control sequences
    // out of a path, and three dots are two directories up.
    let opens_another = file.contains('\r')
        || nu_utils::strip_ansi_string_unlikely(file.clone()) != file
        || file
            .split('/')
            .any(|part| part.len() >= 3 && part.bytes().all(|byte| byte == b'.'));
    if !opens_another {
        let said = shell
            .evaluated(&format!(
                "open --raw{} | into string",
                &taken["open".len()..]
            ))
            .and_then(|said| {
                said.coerce_into_string()
                    .map_err(|error| format!("{error:?}"))
            });
        if said.as_deref() != Ok(file.as_str()) {
            return Err(wrong(&format!("opens {said:?}")));
        }
    }
    Ok(true)
}

/// The names that are known to be hard, however they are begun and however much of them is
/// typed.
#[test]
fn a_file_that_is_taken_is_the_file_that_is_opened() {
    let mut checked = 0;
    for name in NAMES {
        let Some(shell) = among_neighbours(name) else {
            continue;
        };
        for opened in OPENED {
            for most in 0..=name.chars().count() {
                let held = taken_is_opened(&shell, opened, "", name, most);
                checked += usize::from(held.unwrap_or_else(|why| panic!("{why}")));
            }
        }
    }
    // Every system has files of most of these names, and most of each can be typed.
    assert!(checked > 100, "{checked} were checked");
}

/// Names nobody thought of, in a directory or not.
#[test]
fn a_file_of_any_name_that_is_taken_is_the_file_that_is_opened() {
    let name = prop::collection::vec(prop::sample::select(PIECES), 1..5)
        .prop_map(|pieces| pieces.concat())
        .prop_filter("a file can have the name", |name| {
            !matches!(name.as_str(), "." | "..") && !name.contains(['/', '\0'])
        });
    let cases = (
        name,
        0usize..12,
        prop::sample::select(&OPENED[..]),
        prop::sample::select(&DIRECTORIES[..]),
    );
    let checked = AtomicUsize::new(0);
    laws::every(64, cases, |(name, most, opened, directory)| {
        let Some(shell) = among_neighbours(&name) else {
            return Ok(());
        };
        let held = taken_is_opened(&shell, opened, directory, &name, most)?;
        checked.fetch_add(usize::from(held), Ordering::Relaxed);
        Ok(())
    });
    let checked = checked.into_inner();
    assert!(checked > 20, "{checked} were checked");
}

/// **a key that is taken is the key that was offered**: one of the record beside another,
/// whatever it is called.
#[test]
fn a_key_that_is_taken_is_the_key_that_was_offered() {
    let shell = Shell::new();
    for name in NAMES.iter().chain(PIECES) {
        let key = nu_utils::escape_quote_string(name);
        let asked = shell.at(&format!("[{{{key}: 1}}, {{⌶"));
        let [offer] = &asked.offers[..] else {
            panic!("`{}` offers {:?}", asked.shown(), asked.values());
        };
        let taken = offer.taken.replace(CURSOR, "");
        let read = shell.evaluated(&format!("{taken}2}}] | last | columns | first"));
        assert!(
            matches!(&read, Ok(Value::String { val, .. }) if val == name),
            "{name:?} taken as `{taken}` is read as {read:?}"
        );
    }
}

/// Every way a word is spelled: begun bare or in a quote, for a parameter that takes a pattern
/// or one that does not, and as the name of a column.
fn spellings() -> Vec<Spelling> {
    let inside = [
        None,
        Some(Quote::Double),
        Some(Quote::Single),
        Some(Quote::Backtick),
    ];
    let words = inside.into_iter().flat_map(|inside| {
        [false, true].map(|glob| Spelling {
            glob,
            inside,
            ..Spelling::default()
        })
    });
    let columns = inside[..2].iter().map(|&inside| Spelling {
        inside,
        member: true,
        ..Spelling::default()
    });
    words.chain(columns).collect()
}

/// **a word that is spelled is read back**: `text` spelled as `how` says is read as `text` by a
/// parameter of each type that takes text, is not a pattern unless `text` has none of a
/// pattern's characters, and names the column `text`.
fn read_back(shell: &Shell, text: &str, how: Spelling) -> Result<(), String> {
    let word = quote(text, how);
    let wrong = |reader: &str, read: &dyn std::fmt::Debug| {
        Err(format!(
            "{text:?} spelled `{word}` as {how:?} is read by `{reader}` as {read:?}"
        ))
    };
    // A path is read with its separators and dots made plain, which no spelling keeps.
    let made_plain = text.contains(['/', '\\']) || matches!(text, "." | "..");
    for reader in ["s", "a", "p"] {
        let read = shell.reads(&format!("{reader} {word}"));
        let is_text = matches!(&read, Ok(Value::String { val, .. }) if val == text);
        if !is_text && !(reader == "p" && made_plain) {
            return wrong(reader, &read);
        }
    }
    if how.glob {
        let read = shell.reads(&format!("g {word}"));
        let is_text = matches!(&read, Ok(Value::Glob { val, no_expand, .. })
            if val == text && (*no_expand || !text.contains(['*', '?', '['])));
        if !is_text {
            return wrong("g", &read);
        }
    }
    if how.member {
        let read = shell.evaluated(&format!("{{}} | insert {word} 1 | columns | first"));
        if !matches!(&read, Ok(Value::String { val, .. }) if val == text) {
            return wrong("insert", &read);
        }
    }
    Ok(())
}

#[test]
fn a_word_that_is_spelled_is_read_back() {
    let shell = Shell::new().with_source(
        "def s [x: string] {}; def a [x: any] {}; def p [x: path] {}; def g [x: glob] {}",
    );
    let spellings = spellings();
    let however_spelled = |text: &str| {
        spellings
            .iter()
            .try_for_each(|&how| read_back(&shell, text, how))
    };

    let hard = ["", "~", "~x", "o>", "2>&1", "-", "\0"];
    for text in NAMES.iter().chain(&hard) {
        however_spelled(text).unwrap_or_else(|why| panic!("{why}"));
    }
    let pieces = prop::collection::vec(prop::sample::select(PIECES), 0..6);
    let text = prop_oneof![1 => any::<String>(), 2 => pieces.prop_map(|pieces| pieces.concat())];
    laws::every(256, text, |text| however_spelled(&text));
}
