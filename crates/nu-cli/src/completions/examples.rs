//! A search through the examples of every command there is, for the help menu: the examples
//! the commands of the shell declare (built in, custom and `extern`, the last by `@example`)
//! and those of the tldr pages on disk. Taking one puts its code on the line, ready to have its
//! first `<placeholder>` completed.

use super::{
    preview::{Preview, ROWS, draw, inner_width},
    tldr,
};
use nu_parser::cursor;
use nu_protocol::{
    Value,
    engine::{CommandType, EngineState, Stack},
};
use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{CaseMatching, Normalization, Pattern},
};
use reedline::Suggestion;
use std::{
    collections::HashSet,
    ops::Range,
    sync::{Arc, Mutex, OnceLock},
};

const SHOWN: usize = 150;

#[derive(Debug, PartialEq)]
pub(crate) struct Entry {
    command: String,
    description: String,
    code: String,
    result: Option<Value>,
}

/// Cached index of command and `tldr` examples, searched on every help-menu keystroke.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Index {
    entries: Vec<Entry>,
}

impl Index {
    pub(super) fn build(engine_state: &EngineState, pages: &[tldr::Page]) -> Self {
        let (mut entries, mut seen) = (Vec::new(), HashSet::new());
        let mut push =
            |command: String, description: String, code: String, result: Option<Value>| {
                if seen.insert(code.clone()) {
                    entries.push(Entry {
                        command,
                        description,
                        code,
                        result,
                    });
                }
            };
        for (name, id) in engine_state.get_decls_sorted(false) {
            let cmd = String::from_utf8_lossy(&name).into_owned();
            for ex in engine_state.get_decl(id).examples() {
                push(
                    cmd.clone(),
                    ex.description.to_owned(),
                    ex.example.to_owned(),
                    ex.result,
                );
            }
        }
        for p in pages {
            if engine_state
                .find_decl(p.command.as_bytes(), &[])
                .is_some_and(|id| engine_state.get_decl(id).command_type() != CommandType::External)
            {
                continue;
            }
            for ex in &p.examples {
                push(
                    p.command.clone(),
                    ex.description.clone(),
                    ex.example.clone(),
                    None,
                );
            }
        }
        Self { entries }
    }

    pub(crate) fn of(engine_state: &EngineState) -> Arc<Self> {
        static BUILT: Mutex<Option<(usize, Arc<Index>)>> = Mutex::new(None);
        static PAGES: OnceLock<Vec<tldr::Page>> = OnceLock::new();

        let decls = engine_state.num_decls();
        let mut built = BUILT.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((for_decls, idx)) = &*built
            && *for_decls == decls
        {
            return Arc::clone(idx);
        }
        let pages = PAGES.get_or_init(|| tldr::pages(&|name| std::env::var(name).ok()));
        let idx = Arc::new(Self::build(engine_state, pages));
        *built = Some((decls, Arc::clone(&idx)));
        idx
    }

    pub(crate) fn search(&self, line: &str, cursor: usize) -> Vec<Suggestion> {
        let text = line[command_at(line, cursor)].trim();
        let words: Vec<&str> = text.split_whitespace().collect();
        let mut matcher = Matcher::new(Config::DEFAULT);
        let whole = Pattern::parse(text, CaseMatching::Smart, Normalization::Smart);
        let mut buf = Vec::new();

        let mut found: Vec<(usize, u32, usize)> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(at, e)| {
                let named = named_words(&e.command, &words);
                let pat = if named > 0 {
                    Pattern::parse(
                        &words[named..].join(" "),
                        CaseMatching::Smart,
                        Normalization::Smart,
                    )
                } else {
                    whole.clone()
                };
                buf.clear();
                let hay = format!("{} {}", e.description, e.code);
                let score = if pat.atoms.is_empty() {
                    0
                } else {
                    pat.score(Utf32Str::new(&hay, &mut buf), &mut matcher)?
                };
                Some((named, score, at))
            })
            .collect();

        found.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.cmp(&b.2)));
        found.truncate(SHOWN);

        let at = taken_span(line, cursor);
        found
            .into_iter()
            .map(|(.., idx)| {
                let e = &self.entries[idx];
                let mut item = taking(&e.code, &at);
                item.description = (!e.description.is_empty()).then(|| e.description.clone());
                match &e.result {
                    Some(res) => item.with_data(ExampleResult(res.clone())),
                    None => item,
                }
            })
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
struct ExampleResult(Value);

fn named_words(command: &str, words: &[&str]) -> usize {
    command
        .split(' ')
        .zip(
            words
                .iter()
                .map(|w| w.trim_start_matches('^'))
                .take_while(|w| !w.starts_with('-')),
        )
        .take_while(|(a, b)| a == b)
        .count()
}

fn taken_span(line: &str, cursor: usize) -> Range<usize> {
    let el = command_at(line, cursor);
    let slice = &line[el.clone()];
    let text = slice.trim();
    if text.is_empty() {
        let c = line.floor_char_boundary(cursor.min(line.len()));
        return c..c;
    }
    let start = el.start + (slice.len() - slice.trim_start().len());
    start..start + text.len()
}

fn taking(code: &str, at: &Range<usize>) -> Suggestion {
    let display = code
        .split_once('\n')
        .map_or_else(|| code.to_owned(), |(first, _)| format!("{first} …"));
    Suggestion {
        value: code.to_owned(),
        display_override: Some(display),
        span: reedline::Span::new(at.start, at.end),
        ..Suggestion::default()
    }
}

pub(crate) fn take_into(code: &str, head: Option<&str>, line: &str, cursor: usize) -> Suggestion {
    let at = taken_span(line, cursor);
    let piped = line[..at.start].trim_end().ends_with('|');
    let code = head
        .filter(|_| piped)
        .and_then(|h| split_input(code, h).map(|(_, rest)| rest))
        .unwrap_or(code);
    taking(code, &at)
}

pub(crate) fn split_input<'a>(code: &'a str, head: &str) -> Option<(&'a str, &'a str)> {
    let first = code.lines().next()?;
    let (pipe, _) = cursor::words(first.as_bytes())
        .into_iter()
        .find(|(pipe, w)| {
            let after = first.get(pipe.end..).unwrap_or_default().trim_start();
            *w == b"|"
                && after
                    .strip_prefix(head)
                    .is_some_and(|r| r.is_empty() || r.starts_with(' '))
        })?;
    let input = first.get(..pipe.start)?.trim();
    (!input.is_empty()).then(|| (input, code.get(pipe.end..).unwrap_or_default().trim_start()))
}

pub(crate) fn preview(
    engine_state: &EngineState,
    stack: &Stack,
    item: &Suggestion,
    width: u16,
) -> Preview {
    let Some(ExampleResult(res)) = item.data_ref::<ExampleResult>() else {
        return Preview::default();
    };
    draw(engine_state, stack, res.clone(), inner_width(width), ROWS)
        .map(Preview::from)
        .unwrap_or_default()
}

pub(crate) fn command_at(line: &str, cursor: usize) -> Range<usize> {
    cursor::element_range(
        line.as_bytes(),
        line.floor_char_boundary(cursor.min(line.len())),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::CustomExample;

    fn page(command: &str, exs: &[(&str, &str)]) -> tldr::Page {
        let examples = exs
            .iter()
            .map(|(d, c)| CustomExample {
                example: (*c).into(),
                description: (*d).into(),
                result: None,
                about: None,
            })
            .collect();
        tldr::Page {
            command: command.into(),
            summary: String::new(),
            examples,
        }
    }

    #[test]
    fn search_ranking_taking_placeholders_and_tldr_filtering() {
        let code = "[{a: 1} {a: 2}] | where a > 1";
        let taken = take_into(code, Some("where"), "ls | whe", 8); // spellchecker:disable-line
        assert_eq!(
            (taken.value.as_str(), taken.span.start, taken.span.end),
            ("where a > 1", 5, 8)
        );
        assert_eq!(take_into(code, Some("where"), "whe", 3).value, code); // spellchecker:disable-line
        assert_eq!(split_input("ls | where-not x", "where"), None);

        let (engine, _, _) = super::super::preview::test_engine(
            r#"@example "Switch to a new branch" "git checkout -b <branch>"
               @example "Go back to the last branch" "git checkout -"
               export extern "git checkout" [--branch(-b): string]
               @example "Delete a local branch" "git branch -d <name>"
               export extern "git branch" [--delete(-d): string]"#,
        );
        let idx = Index::build(
            &engine,
            &[page(
                "tar",
                &[("Extract an archive", "tar -x -f <archive>")],
            )],
        );
        assert_eq!(
            idx.search("delete branch", 13)[0].value,
            "git branch -d <name>"
        );
        let by_code = &idx.search("archive tar", 11)[0];
        assert_eq!(
            (by_code.value.as_str(), by_code.description.as_deref()),
            ("tar -x -f <archive>", Some("Extract an archive"))
        );

        let codes = |l: &str| {
            idx.search(l, l.len())
                .into_iter()
                .map(|i| i.value)
                .collect::<Vec<_>>()
        };
        let co = codes("git checkout");
        assert!(
            co[..2] == ["git checkout -b <branch>", "git checkout -"]
                && !co.contains(&"git branch -d <name>".to_owned())
        );
        let git = codes("git");
        assert!(
            git.contains(&"git checkout -".to_owned())
                && git.contains(&"git branch -d <name>".to_owned())
        );
        assert_eq!(codes("git checkout -b")[0], "git checkout -b <branch>");

        let line = "ls | git checkout | length";
        let item = &idx.search(line, 12)[0];
        assert_eq!(
            (item.value.as_str(), item.span.start, item.span.end),
            ("git checkout -b <branch>", 5, 17)
        );
        let mut edited = line.to_owned();
        edited.replace_range(item.span.start..item.span.end, &item.value);
        assert_eq!(
            &edited[..cursor::placeholders(&edited)[0].end],
            "ls | git checkout -b <branch>"
        );
        assert_eq!(idx.search("", 0)[0].span, reedline::Span::new(0, 0));

        let (bare, _, _) = super::super::preview::test_engine("");
        let idx2 = Index::build(
            &bare,
            &[
                page("ls", &[("Bash ls", "ls -la")]),
                page("rsync", &[("Copy", "rsync -a <s> <t>")]),
            ],
        );
        let all_c: Vec<&str> = idx2.entries.iter().map(|e| e.code.as_str()).collect();
        assert!(!all_c.contains(&"ls -la") && all_c.contains(&"rsync -a <s> <t>"));

        #[rustfmt::skip]
        let ranges = [
            ("ls | git ch | length", 10, " git ch "), ("ls; git ch", 10, " git ch"),
            ("each { git ch } | wc", 12, " git ch "), ("echo \"a | b\" | git", 18, " git"),
            ("git commit -m (date now)", 10, "git commit -m (date now)"), ("", 0, ""),
        ];
        for (src, cur, exp) in ranges {
            assert_eq!(&src[command_at(src, cur)], exp);
        }
    }
}
