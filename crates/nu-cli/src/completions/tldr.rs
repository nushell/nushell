//! Help for an external command from the tldr pages a tldr client keeps on disk, for a command
//! that has no `extern` of its own to say what it does. Only files are read: no client is run
//! and nothing is fetched. (`tldr --update`, or `tlrc --update`, fills the cache.)

use nu_protocol::CustomExample;
use std::{
    fs,
    path::{Path, PathBuf},
};

/// The largest page read, in bytes. A real page is a few kilobytes.
const MAX_PAGE: u64 = 64 * 1024;

/// What a tldr page says of a command.
#[derive(Default)]
pub(super) struct Page {
    /// The command the page is about, as its title has it: `git checkout`.
    pub(super) command: String,
    /// What the command is, in a line.
    pub(super) summary: String,
    /// The examples, their `{{placeholders}}` written as `<placeholders>`.
    pub(super) examples: Vec<CustomExample>,
}

/// The page for `command` (`git checkout` is the page `git-checkout`) in the first directory of
/// those the clients keep that has one. `env` reads an environment variable.
pub(super) fn page(command: &str, env: &dyn Fn(&str) -> Option<String>) -> Option<Page> {
    let name = page_name(command)?;
    let found = read(&page_dirs(env), &name)?;
    Some(parse(&found)).filter(|page| !page.examples.is_empty())
}

/// The file name of the page for `command`, or `None` when the command is not a name a page can
/// have: a path, for one, must not be followed out of the pages.
fn page_name(command: &str) -> Option<String> {
    let name = command.trim().replace(' ', "-");
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+');
    (!name.is_empty() && !name.starts_with('.') && name.chars().all(plain)).then_some(name)
}

/// The text of the page `name` in the first of `dirs` that holds it. A directory of custom
/// pages holds `name.page.md`, and the pages of the clients `name.md`.
fn read(dirs: &[PathBuf], name: &str) -> Option<String> {
    dirs.iter().find_map(|dir| {
        [format!("{name}.page.md"), format!("{name}.md")]
            .iter()
            .map(|file| dir.join(file))
            .find_map(|path| read_page(&path))
    })
}

/// The text of the file at `path`, when it is a page of a sensible size.
fn read_page(path: &Path) -> Option<String> {
    let metadata = fs::metadata(path).ok()?;
    (metadata.is_file() && metadata.len() <= MAX_PAGE)
        .then(|| fs::read_to_string(path).ok())
        .flatten()
}

/// Every page there is, the first of those of a name in the order of [`page_dirs`] winning.
/// Reads a file for each command tldr knows, so it is for building an index, not a keystroke.
pub(super) fn pages(env: &dyn Fn(&str) -> Option<String>) -> Vec<Page> {
    let mut seen = std::collections::HashSet::new();
    let mut pages = Vec::new();
    for dir in page_dirs(env) {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut names: Vec<_> = entries
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .collect();
        names.sort();
        for file in names {
            let Some(name) = file
                .strip_suffix(".page.md")
                .or_else(|| file.strip_suffix(".md"))
            else {
                continue;
            };
            if !seen.insert(name.to_owned()) {
                continue;
            }
            if let Some(mut page) = read_page(&dir.join(&file)).map(|text| parse(&text)) {
                if page.command.is_empty() {
                    page.command = name.replace('-', " ");
                }
                if !page.examples.is_empty() {
                    pages.push(page);
                }
            }
        }
    }
    pages
}

/// The page written in `markdown`: its title names the command, its `>` lines say what the
/// command is, and its examples are the lines `- description:` each followed by a code span.
fn parse(markdown: &str) -> Page {
    let command = markdown
        .lines()
        .find_map(|line| line.strip_prefix("# "))
        .unwrap_or_default()
        .trim()
        .to_owned();
    let summary = markdown
        .lines()
        .filter_map(|line| line.strip_prefix('>'))
        .map(str::trim)
        .find(|line| {
            !line.is_empty()
                && !line.starts_with("More information")
                && !line.starts_with("See also")
        })
        .unwrap_or_default()
        .to_owned();
    Page {
        command,
        summary,
        examples: examples(markdown),
    }
}

/// The examples of `markdown`: a line `- description:` and then, blank lines between allowed,
/// a line holding nothing but a code span in backticks. Anything else is not one.
fn examples(markdown: &str) -> Vec<CustomExample> {
    let lines: Vec<&str> = markdown.lines().map(str::trim).collect();
    let mut found = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        let Some(description) = line.strip_prefix("- ").and_then(|d| d.strip_suffix(':')) else {
            continue;
        };
        let Some(code) = lines[at + 1..]
            .iter()
            .find(|line| !line.is_empty())
            .and_then(|line| line.strip_prefix('`')?.strip_suffix('`'))
            .map(str::trim)
            .filter(|code| !code.is_empty() && !code.contains('`'))
        else {
            continue;
        };
        found.push(CustomExample {
            example: from_tldr(code),
            description: description.trim().to_owned(),
            result: None,
            about: None,
        });
    }
    found
}

/// `code` with the `{{placeholders}}` of a tldr page written as `<placeholders>` are (see
/// [`nu_parser::cursor::placeholders`]).
///
/// A name that is a path or has spaces (`{{path/to/file}}`) becomes the words of it joined
/// with `_`. tldr's choice between the short and the long form of an option
/// (`{{[-f|--force]}}`) is not a word to replace: the first form is written in its place.
fn from_tldr(code: &str) -> String {
    let is_name_char = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
    let mut out = String::with_capacity(code.len());
    let mut rest = code;
    while let Some(open) = rest.find("{{") {
        let Some(close) = rest[open + 2..].find("}}") else {
            break;
        };
        out.push_str(&rest[..open]);
        let inner = rest[open + 2..open + 2 + close].trim();
        match inner.strip_prefix('[').and_then(|o| o.strip_suffix(']')) {
            Some(options) => out.push_str(options.split('|').next().unwrap_or(options).trim()),
            None => {
                let words: Vec<&str> = inner
                    .split(|c: char| !is_name_char(c))
                    .filter(|word| !word.is_empty())
                    .collect();
                out.push('<');
                out.push_str(&if words.is_empty() {
                    "value".to_owned()
                } else {
                    words.join("_")
                });
                out.push('>');
            }
        }
        rest = &rest[open + 2 + close + 2..];
    }
    out.push_str(rest);
    out
}

/// The directories the pages are in, the best first: the custom pages of tealdeer, then those
/// of the clients tealdeer, tlrc, tldr-node and tldr-python, the language and the platform of
/// the user before `common`. Only directories that exist.
fn page_dirs(env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let var = |name: &str| env(name).filter(|value| !value.is_empty());
    let home = var("HOME").map(PathBuf::from);
    let under_home = |path: &str| home.as_ref().map(|home| home.join(path));
    // Where a client keeps its cache and its data: the XDG directory, and macOS's own.
    let cache = [
        var("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| under_home(".cache")),
        under_home("Library/Caches").filter(|_| cfg!(target_os = "macos")),
    ];
    let data = [
        var("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| under_home(".local/share")),
        under_home("Library/Application Support").filter(|_| cfg!(target_os = "macos")),
    ];

    let mut roots: Vec<PathBuf> = Vec::new();
    roots.extend(var("TEALDEER_CACHE_DIR").map(|dir| Path::new(&dir).join("tldr-pages")));
    for cache in cache.iter().flatten() {
        roots.extend(
            [
                "tealdeer/tldr-pages",
                "tealdeer/tldr-master",
                "tlrc",
                "tldr",
            ]
            .map(|dir| cache.join(dir)),
        );
    }
    roots.extend(under_home(".tldr/cache"));

    // Language directories are `pages.de` and the like, and `pages` for English.
    let languages: Vec<String> = ["LANGUAGE", "LC_ALL", "LANG"]
        .iter()
        .filter_map(|name| var(name))
        .flat_map(|value| {
            value
                .split(':')
                .filter_map(|language| language.split(['_', '.', '@']).next())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .filter(|language| !matches!(language.as_str(), "" | "C" | "POSIX" | "en"))
        .collect();
    let pages = languages
        .iter()
        .map(|language| format!("pages.{language}"))
        .chain(["pages".to_owned(), "pages.en".to_owned()])
        .collect::<Vec<_>>();
    let platforms = [platform(), "common"];

    let mut dirs: Vec<PathBuf> = custom_dirs(&var, data.iter().flatten().cloned().collect());
    for root in &roots {
        for pages in &pages {
            dirs.extend(
                platforms
                    .iter()
                    .map(|platform| root.join(pages).join(platform)),
            );
        }
    }
    dirs.retain(|dir| dir.is_dir());
    dirs.dedup();
    dirs
}

/// The directory of tealdeer's custom pages: the one its config file names, or the default.
fn custom_dirs(var: &dyn Fn(&str) -> Option<String>, data: Vec<PathBuf>) -> Vec<PathBuf> {
    let config = var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| var("HOME").map(|home| Path::new(&home).join(".config")))
        .map(|dir| dir.join("tealdeer/config.toml"));
    let named = config
        .and_then(|path| read_page(&path))
        .and_then(|config| {
            config.lines().find_map(|line| {
                let (key, value) = line.split_once('=')?;
                (key.trim() == "custom_pages_dir")
                    .then(|| value.trim().trim_matches(['"', '\'']).to_owned())
            })
        })
        .map(|dir| match (dir.strip_prefix("~/"), var("HOME")) {
            (Some(rest), Some(home)) => Path::new(&home).join(rest),
            _ => PathBuf::from(dir),
        });
    named
        .into_iter()
        .chain(data.into_iter().map(|dir| dir.join("tealdeer/pages")))
        .collect()
}

/// The name tldr pages give the platform this runs on.
fn platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "osx"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "freebsd") {
        "freebsd"
    } else if cfg!(target_os = "openbsd") {
        "openbsd"
    } else if cfg!(target_os = "netbsd") {
        "netbsd"
    } else {
        "linux"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tldr_placeholders_are_written_the_same_way() {
        assert_eq!(
            from_tldr("git checkout -b {{branch_name}}"),
            "git checkout -b <branch_name>"
        );
        assert_eq!(
            from_tldr("cp {{path/to/source file}} {{path/to/target}}"),
            "cp <path_to_source_file> <path_to_target>"
        );
        assert_eq!(
            from_tldr("tar {{[-x|--extract]}} {{[-f|--file]}} <a>"),
            "tar -x -f <a>"
        );
        assert_eq!(from_tldr("echo {{open"), "echo {{open");
        assert_eq!(from_tldr("echo {{...}}"), "echo <value>");
    }

    const GIT_CHECKOUT: &str = "# git checkout\n\n> Checkout a branch or paths to the working tree.\n> More information: <https://git-scm.com/docs/git-checkout>.\n\n- Create and switch to a new branch:\n\n`git checkout -b {{branch_name}}`\n\n- Switch to the previous branch:\n\n`git checkout -`\n";

    /// A tealdeer cache in a temporary directory, with the page of `git checkout` in `common`
    /// and another `git` in the platform's, and the environment that points at it.
    fn cache() -> (tempfile::TempDir, impl Fn(&str) -> Option<String>) {
        let home = tempfile::tempdir().expect("temp dir");
        let pages = home.path().join(".cache/tealdeer/tldr-pages/pages");
        for (dir, name, text) in [
            ("common", "git-checkout.md", GIT_CHECKOUT),
            (platform(), "git.md", "> Here.\n\n- Mine:\n\n`git mine`\n"),
            (
                "common",
                "git.md",
                "> Not here.\n\n- Common:\n\n`git common`\n",
            ),
        ] {
            fs::create_dir_all(pages.join(dir)).expect("dir");
            fs::write(pages.join(dir).join(name), text).expect("page");
        }
        let root = home.path().to_string_lossy().into_owned();
        let env = move |name: &str| (name == "HOME").then(|| root.clone());
        (home, env)
    }

    #[test]
    fn a_page_is_its_summary_and_its_examples() {
        let page = parse(GIT_CHECKOUT);
        assert_eq!(page.command, "git checkout");
        assert_eq!(
            page.summary,
            "Checkout a branch or paths to the working tree."
        );
        let found: Vec<_> = page
            .examples
            .iter()
            .map(|e| (e.description.as_str(), e.example.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                (
                    "Create and switch to a new branch",
                    "git checkout -b <branch_name>"
                ),
                ("Switch to the previous branch", "git checkout -"),
            ]
        );
    }

    #[test]
    fn a_subcommand_is_the_page_named_with_a_dash_and_the_platform_comes_before_common() {
        let (_home, env) = cache();
        let checkout = page("git checkout", &env).expect("the page of git checkout");
        assert_eq!(checkout.examples.len(), 2);
        let git = page("git", &env).expect("the page of git");
        assert_eq!(git.summary, "Here.");
        assert!(page("hg", &env).is_none());
    }

    #[test]
    fn a_name_that_is_a_path_is_never_followed() {
        let (_home, env) = cache();
        assert!(page("../../etc/passwd", &env).is_none());
        assert!(page("/etc/passwd", &env).is_none());
        assert!(page("", &env).is_none());
    }

    #[test]
    fn custom_pages_come_first() {
        let (home, env) = cache();
        let custom = home.path().join(".local/share/tealdeer/pages");
        fs::create_dir_all(&custom).expect("dir");
        fs::write(
            custom.join("git.page.md"),
            "> Mine.\n\n- Custom:\n\n`git custom`\n",
        )
        .expect("page");
        assert_eq!(page("git", &env).expect("a page").summary, "Mine.");
    }

    #[test]
    fn only_a_description_and_a_code_span_make_an_example() {
        for text in [
            // No colon, no code line, more after the span, two spans, an empty one, a fence.
            "- Create a branch\n`git checkout -b feature`",
            "- Create a branch:\nrun git checkout -b feature",
            "- Create a branch:\n`git checkout -b feature` now",
            "- Create a branch:\n`git` and `checkout`",
            "- Create a branch:\n``",
            "- Create a branch:\n```\ngit checkout\n```",
            "* Create a branch:\n`git checkout`",
            "- Create a branch:",
        ] {
            assert!(examples(text).is_empty(), "{text:?}");
        }
    }

    #[test]
    fn every_page_is_listed_once_by_the_command_its_title_names() {
        let (_home, env) = cache();
        let pages = pages(&env);
        let commands: Vec<_> = pages.iter().map(|page| page.command.as_str()).collect();
        // `git` is the platform's page, not the one in `common`.
        assert_eq!(commands, ["git", "git checkout"]);
        assert_eq!(pages[0].summary, "Here.");
    }
}
