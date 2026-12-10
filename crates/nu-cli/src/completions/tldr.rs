//! Help for an external command from the tldr pages a tldr client keeps on disk, for a command
//! that has no `extern` of its own to say what it does. Only files are read: no client is run
//! and nothing is fetched. (`tldr --update`, or `tlrc --update`, fills the cache.)

use nu_protocol::{
    CustomExample,
    engine::{EngineState, Stack},
};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

const MAX_PAGE: u64 = 64 * 1024;

#[derive(Default)]
pub(super) struct Page {
    pub(super) command: String,
    pub(super) summary: String,
    pub(super) examples: Vec<CustomExample>,
}

pub(super) fn page_in(command: &str, engine_state: &EngineState, stack: &Stack) -> Option<Page> {
    page(command, &|name| {
        stack
            .get_env_var(engine_state, name)
            .and_then(|v| v.coerce_string().ok())
            .or_else(|| std::env::var(name).ok())
    })
}

pub(super) fn page(command: &str, env: &dyn Fn(&str) -> Option<String>) -> Option<Page> {
    let name = command.trim().replace(' ', "-");
    if name.is_empty()
        || name.starts_with('.')
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+'))
    {
        return None;
    }
    let found = page_dirs(env).into_iter().find_map(|dir| {
        [format!("{name}.page.md"), format!("{name}.md")]
            .into_iter()
            .find_map(|f| read_page(&dir.join(f)))
    })?;
    Some(parse(&found)).filter(|p| !p.examples.is_empty())
}

fn read_page(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    (meta.is_file() && meta.len() <= MAX_PAGE)
        .then(|| fs::read_to_string(path).ok())
        .flatten()
}

pub(super) fn pages(env: &dyn Fn(&str) -> Option<String>) -> Vec<Page> {
    let (mut seen, mut out) = (HashSet::new(), Vec::new());
    for dir in page_dirs(env) {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut files: Vec<String> = entries
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .collect();
        files.sort();
        for file in files {
            let Some(slug) = file
                .strip_suffix(".page.md")
                .or_else(|| file.strip_suffix(".md"))
            else {
                continue;
            };
            if seen.insert(slug.to_owned())
                && let Some(mut p) = read_page(&dir.join(&file)).map(|txt| parse(&txt))
            {
                if p.command.is_empty() {
                    p.command = slug.replace('-', " ");
                }
                if !p.examples.is_empty() {
                    out.push(p);
                }
            }
        }
    }
    out
}

fn parse(markdown: &str) -> Page {
    let command = markdown
        .lines()
        .find_map(|l| l.strip_prefix("# "))
        .unwrap_or_default()
        .trim()
        .to_owned();
    let summary = markdown
        .lines()
        .filter_map(|l| l.strip_prefix('>'))
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("More information") && !l.starts_with("See also"))
        .unwrap_or_default()
        .to_owned();
    Page {
        command,
        summary,
        examples: examples(markdown),
    }
}

fn examples(markdown: &str) -> Vec<CustomExample> {
    let lines: Vec<&str> = markdown.lines().map(str::trim).collect();
    lines
        .iter()
        .enumerate()
        .filter_map(|(at, line)| {
            let desc = line.strip_prefix("- ")?.strip_suffix(':')?.trim();
            let code = lines[at + 1..]
                .iter()
                .find(|l| !l.is_empty())?
                .strip_prefix('`')?
                .strip_suffix('`')?
                .trim();
            (!code.is_empty() && !code.contains('`')).then(|| CustomExample {
                example: from_tldr(code),
                description: desc.to_owned(),
                result: None,
                about: None,
            })
        })
        .collect()
}

fn from_tldr(code: &str) -> String {
    let is_name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
    let (mut out, mut rest) = (String::with_capacity(code.len()), code);
    while let Some(open) = rest.find("{{") {
        let Some(close) = rest[open + 2..].find("}}") else {
            break;
        };
        out.push_str(&rest[..open]);
        let inner = rest[open + 2..open + 2 + close].trim();
        if let Some(opts) = inner.strip_prefix('[').and_then(|o| o.strip_suffix(']')) {
            out.push_str(opts.split('|').next().unwrap_or(opts).trim());
        } else {
            let words: Vec<&str> = inner
                .split(|c: char| !is_name(c))
                .filter(|w| !w.is_empty())
                .collect();
            let placeholder = if words.is_empty() {
                "value".into()
            } else {
                words.join("_")
            };
            out.push('<');
            out.push_str(&placeholder);
            out.push('>');
        }
        rest = &rest[open + 2 + close + 2..];
    }
    out.push_str(rest);
    out
}

fn page_dirs(env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let var = |name: &str| env(name).filter(|v| !v.is_empty());
    let home = var("HOME").map(PathBuf::from);
    let under_home = |rel: &str| home.as_ref().map(|h| h.join(rel));

    let caches = [
        var("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| under_home(".cache")),
        under_home("Library/Caches").filter(|_| cfg!(target_os = "macos")),
    ];
    let data_dirs = [
        var("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| under_home(".local/share")),
        under_home("Library/Application Support").filter(|_| cfg!(target_os = "macos")),
    ];

    let mut roots: Vec<PathBuf> = var("TEALDEER_CACHE_DIR")
        .map(|d| Path::new(&d).join("tldr-pages"))
        .into_iter()
        .collect();
    for cache in caches.into_iter().flatten() {
        roots.extend(
            [
                "tealdeer/tldr-pages",
                "tealdeer/tldr-master",
                "tlrc",
                "tldr",
            ]
            .map(|s| cache.join(s)),
        );
    }
    roots.extend(under_home(".tldr/cache"));

    let sets: Vec<String> = ["LANGUAGE", "LC_ALL", "LANG"]
        .iter()
        .filter_map(|k| var(k))
        .flat_map(|v| {
            v.split(':')
                .filter_map(|lang| lang.split(['_', '.', '@']).next())
                .filter(|lang| !matches!(*lang, "" | "C" | "POSIX" | "en"))
                .map(|lang| format!("pages.{lang}"))
                .collect::<Vec<_>>()
        })
        .chain(["pages".to_owned(), "pages.en".to_owned()])
        .collect();

    let cfg_custom = var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| under_home(".config"))
        .and_then(|d| read_page(&d.join("tealdeer/config.toml")))
        .and_then(|cfg| {
            cfg.lines().find_map(|l| {
                let (k, v) = l.split_once('=')?;
                (k.trim() == "custom_pages_dir")
                    .then(|| v.trim().trim_matches(['"', '\'']).to_owned())
            })
        })
        .map(|d| match (d.strip_prefix("~/"), &home) {
            (Some(rest), Some(h)) => h.join(rest),
            _ => PathBuf::from(d),
        });

    let mut dirs: Vec<PathBuf> = cfg_custom
        .into_iter()
        .chain(
            data_dirs
                .into_iter()
                .flatten()
                .map(|d| d.join("tealdeer/pages")),
        )
        .collect();
    for root in &roots {
        for set in &sets {
            dirs.extend([platform(), "common"].map(|plat| root.join(set).join(plat)));
        }
    }
    dirs.retain(|d| d.is_dir());
    dirs.dedup();
    dirs
}

const fn platform() -> &'static str {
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

    const GIT_CO: &str = "# git checkout\n\n> Checkout a branch or paths to the working tree.\n\
        > More information: <https://git-scm.com/docs/git-checkout>.\n\n\
        - Create and switch to a new branch:\n\n`git checkout -b {{branch_name}}`\n\n\
        - Switch to the previous branch:\n\n`git checkout -`\n";

    #[test]
    fn placeholder_normalization_parsing_precedence_and_safety() {
        for (raw, exp) in [
            (
                "git checkout -b {{branch_name}}",
                "git checkout -b <branch_name>",
            ),
            (
                "cp {{path/to/source file}} {{path/to/target}}",
                "cp <path_to_source_file> <path_to_target>",
            ),
            (
                "tar {{[-x|--extract]}} {{[-f|--file]}} <a>",
                "tar -x -f <a>",
            ),
            ("echo {{open", "echo {{open"),
            ("echo {{...}}", "echo <value>"),
        ] {
            assert_eq!(from_tldr(raw), exp);
        }

        let parsed = parse(GIT_CO);
        assert_eq!(
            (parsed.command.as_str(), parsed.examples.len()),
            ("git checkout", 2)
        );
        assert_eq!(parsed.examples[0].example, "git checkout -b <branch_name>");

        for bad in [
            "- Create a branch\n`git checkout -b feature`",
            "- Create a branch:\nrun git checkout -b feature",
            "- Create a branch:\n`git checkout -b feature` now",
            "- Create a branch:\n`git` and `checkout`",
            "- Create a branch:\n``",
            "- Create a branch:\n```\ngit checkout\n```",
            "* Create a branch:\n`git checkout`",
            "- Create a branch:",
        ] {
            assert!(examples(bad).is_empty(), "{bad:?}");
        }

        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(".cache/tealdeer/tldr-pages/pages");
        for (dir, name, txt) in [
            ("common", "git-checkout.md", GIT_CO),
            (platform(), "git.md", "> Here.\n\n- Mine:\n\n`git mine`\n"),
            (
                "common",
                "git.md",
                "> Not here.\n\n- Common:\n\n`git common`\n",
            ),
        ] {
            fs::create_dir_all(root.join(dir)).unwrap();
            fs::write(root.join(dir).join(name), txt).unwrap();
        }
        let path = home.path().to_string_lossy().into_owned();
        let env = move |k: &str| (k == "HOME").then(|| path.clone());

        assert_eq!(page("git checkout", &env).unwrap().examples.len(), 2);
        assert_eq!(page("git", &env).unwrap().summary, "Here.");
        for bad in ["hg", "../../etc/passwd", "/etc/passwd", ""] {
            assert!(page(bad, &env).is_none());
        }
        assert_eq!(
            pages(&env)
                .into_iter()
                .map(|p| p.command)
                .collect::<Vec<_>>(),
            ["git", "git checkout"]
        );

        let custom = home.path().join(".local/share/tealdeer/pages");
        fs::create_dir_all(&custom).unwrap();
        fs::write(
            custom.join("git.page.md"),
            "> Mine.\n\n- Custom:\n\n`git custom`\n",
        )
        .unwrap();
        assert_eq!(page("git", &env).unwrap().summary, "Mine.");
    }
}
