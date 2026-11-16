//! A labeled ranking corpus: what people type and which candidate they meant, measured against
//! the engine's `fuzzy` algorithm.
//!
//! Each [`Query`] is `(typed, intended target, category)`. The corpora are the Nov 1 review
//! branch's (`matching.rs`): command names, git branch names, environment variables, `git commit`
//! flags and paths of a Rust monorepo. The hand-written queries are ported as they were; the
//! generated ones come from the same deterministic generator (a fixed LCG seed per corpus, so
//! the same typos and abbreviations every run). Paths are a fixed tree here instead of this
//! repository's `git ls-files`, so the corpus does not move with the repository.
//!
//! The test measures, per corpus and overall, over the candidates the engine shows for each
//! `typed`:
//!
//! * recall@1 and recall@3: the share of queries whose target is the first / in the first three;
//! * found: the share whose target is shown at all;
//! * mean rank of the target among the queries that found it, and the mean reciprocal rank
//!   (a miss counts 0), which the mean rank alone would flatter.
//!
//! It prints the tables and fails only if recall@3 falls below [`FLOOR`]. The path corpus is
//! written with `/`, so the test only runs on Unix. Run it with
//! `cargo test -p nu-cli --test tests -- completions::ranking_corpus --nocapture`.
#![cfg(unix)]
//!
//! # Baselines
//!
//! Before the rewrite (`main` at e6b30c87a, debug build, `algorithm = "fuzzy"`: nucleo with
//! `prefer_prefix`, ties alphabetical):
//!
//! ```text
//!                        queries  recall@1 recall@3   found  mean rank    mrr
//! commands                   934     34.6     53.5    82.5       4.51  0.472
//! branches                  1154     26.3     40.0    87.3      13.86  0.369
//! env vars                   691     57.6     75.8    82.9       1.72  0.672
//! flags (git commit)         404     18.8     24.5    36.1       7.05  0.225
//! paths (monorepo)           337     57.6     66.5    82.2       2.92  0.636
//! all                       3520     36.8     51.4    78.8       7.30  0.464
//! ```
//!
//! With `rank.rs` (prefix, exact, file-name and hidden terms, multi-word needles matched word by
//! word, typo tolerance when nothing matches):
//!
//! ```text
//!                        queries  recall@1 recall@3   found  mean rank    mrr
//! commands                   934     39.3     61.7    93.7       4.52  0.533
//! branches                  1154     27.8     41.5    87.5      14.25  0.378
//! env vars                   691     71.8     92.3    99.7       1.62  0.825
//! flags (git commit)         404     19.1     25.7    36.9       6.91  0.231
//! paths (monorepo)           337     72.7     81.6    97.6       3.08  0.787
//! all                       3520     42.8     58.9    86.7       7.05  0.529
//! ```
//!
//! By category (recall@3), before and after: typo-adjacent 0.0 to 29.9, typo-double 0.0 to 47.0,
//! typo-swap 3.3 to 45.9, separator 19.0 to 48.7, capital 30.0 to 33.3, prefix-half 78.0 to 83.5.
//! `substring` (a piece from the middle of a name, 61.9 to 52.8) and `word-initials` at 1 are
//! the categories that lose: a middle piece that has a space in it is a multi-word needle, whose
//! earlier words must now start a word (`ytes l` no longer finds `bytes length`). The typos are
//! offered only when nothing matches fuzzily, so a typo that happens to be a subsequence of some
//! other name stays unfound.
//!
//! Set `RANKING_CORPUS_SHOW=<category>` to print the queries of one category that miss the first
//! place, with what was shown.
//!
//! [`FLOOR`] is each corpus's recall@3 of the second table minus 3 points. When the ranking
//! improves, raise the floor to the new baseline minus the margin.

use super::harness::*;
use std::{collections::BTreeMap, fmt::Write as _};

/// What is completed, which decides how the engine is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Command names at the head of a line: the engine's commands and executables on `PATH`.
    Executables,
    /// Values a custom completer lists, after `t `.
    Values,
    /// Flags of an `extern`, after `git-commit `.
    Flags,
    /// Paths, from a directory tree, after `ls `.
    Paths,
}

/// What is typed, which item was meant, and what sort of input it is.
#[derive(Debug, Clone)]
struct Query {
    typed: String,
    target: String,
    category: &'static str,
}

/// A list of items to complete among, and the queries over it.
struct Corpus {
    name: &'static str,
    kind: Kind,
    items: Vec<String>,
    queries: Vec<Query>,
}

// ---- the generator -----------------------------------------------------------------------------

/// A deterministic stream of numbers.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, below: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 33) as usize) % below.max(1)
    }
}

const ROWS: [&str; 3] = ["qwertyuiop", "asdfghjkl", "zxcvbnm"];

/// A key next to `c` on a QWERTY keyboard, the `pick`th of them.
fn neighbour(c: char, pick: usize) -> char {
    for (r, row) in ROWS.iter().enumerate() {
        if let Some(at) = row.find(c) {
            let chars: Vec<char> = row.chars().collect();
            let mut near: Vec<char> = Vec::new();
            if at > 0 {
                near.push(chars[at - 1]);
            }
            if at + 1 < chars.len() {
                near.push(chars[at + 1]);
            }
            if r > 0 {
                near.extend(ROWS[r - 1].chars().nth(at));
            }
            if r + 1 < ROWS.len() {
                near.extend(ROWS[r + 1].chars().nth(at));
            }
            return near[pick % near.len().max(1)];
        }
    }
    c
}

/// The parts of a name, split at separators.
fn parts(name: &str) -> Vec<&str> {
    name.split([' ', '-', '_', '.', '/', ':', '='])
        .filter(|p| !p.is_empty())
        .collect()
}

fn is_vowel(c: char) -> bool {
    "aeiou".contains(c)
}

/// One-key slips of `word`: a swap, a missing letter, a doubled letter, an adjacent key.
fn slips(word: &str) -> Vec<(String, &'static str)> {
    let chars: Vec<char> = word.chars().collect();
    let mut out = Vec::new();
    for at in 1..chars.len().saturating_sub(1) {
        let mut swap = chars.clone();
        swap.swap(at, at + 1);
        out.push((swap.iter().collect(), "swap"));
        let mut missing = chars.clone();
        missing.remove(at);
        out.push((missing.iter().collect(), "missing"));
        let mut twice = chars.clone();
        twice.insert(at, chars[at]);
        out.push((twice.iter().collect(), "double"));
        for pick in 0..4 {
            let mut near = chars.clone();
            near[at] = neighbour(chars[at], pick);
            if near[at] != chars[at] {
                out.push((near.iter().collect(), "adjacent-key"));
            }
        }
    }
    out.retain(|(typed, _): &(String, _)| typed.chars().count() >= 3 && typed != word);
    out.sort();
    out.dedup();
    out
}

/// The inputs people type to reach `target`, by category.
fn generate(target: &str, rng: &mut Lcg) -> Vec<Query> {
    let chars: Vec<char> = target.chars().collect();
    let n = chars.len();
    if n < 4 {
        return Vec::new();
    }
    let take = |k: usize| chars.iter().take(k).collect::<String>();
    let initial = |p: &&str, k: usize| p.chars().take(k).collect::<String>();
    let ps = parts(target);
    let word = ps.first().copied().unwrap_or(target);
    let mut out: Vec<(String, &'static str)> = vec![
        (take(2), "prefix-2"),
        (take(3), "prefix-3"),
        (take(n.div_ceil(2)), "prefix-half"),
    ];
    if ps.len() >= 2 {
        out.push((ps.iter().map(|p| initial(p, 1)).collect(), "word-initials"));
        out.push((
            ps.iter()
                .enumerate()
                .map(|(i, p)| initial(p, if i == 0 { 2 } else { 1 }))
                .collect(),
            "part-initials",
        ));
        out.push((ps.iter().map(|p| initial(p, 2)).collect(), "part-prefixes"));
        out.extend(ps.last().map(|last| (initial(last, 4), "last-part")));
    }
    // An abbreviation: the first letter, then the first of each later syllable.
    if word.chars().count() >= 5 {
        let mut abbr = word.chars().take(1).collect::<String>();
        let mut after_vowel = false;
        for c in word.chars().skip(1) {
            if is_vowel(c) {
                after_vowel = true;
            } else if std::mem::take(&mut after_vowel) {
                abbr.push(c);
            }
        }
        out.push((abbr.chars().take(4).collect(), "abbreviation"));
        // One slip of the first word, each kind once.
        let slips = slips(word);
        for (kind, category) in [
            ("swap", "typo-swap"),
            ("double", "typo-double"),
            ("adjacent-key", "typo-adjacent"),
            ("missing", "typo-missing"),
        ] {
            let of_kind: Vec<_> = slips.iter().filter(|s| s.1 == kind).collect();
            if !of_kind.is_empty() {
                out.push((of_kind[rng.next(of_kind.len())].0.clone(), category));
            }
        }
    }
    // A distinctive piece from the middle.
    if n >= 8 {
        let at = 2 + rng.next(n - 7);
        out.push((chars[at..at + 4].iter().collect(), "substring"));
    }
    // A capital typed, and the other separator.
    if chars[0].is_ascii_lowercase() {
        out.push((
            take(2).replacen(chars[0], &chars[0].to_ascii_uppercase().to_string(), 1),
            "capital",
        ));
    }
    for (from, to) in [('-', '_'), ('_', '-')] {
        if target.contains(from) {
            out.push((
                target
                    .replace(from, &to.to_string())
                    .chars()
                    .take(n.min(6))
                    .collect(),
                "separator",
            ));
        }
    }
    out.into_iter()
        .filter(|(typed, _)| !typed.is_empty() && typed != target)
        .map(|(typed, category)| Query {
            typed,
            target: target.to_owned(),
            category,
        })
        .collect()
}

/// Generated queries for `per` of the `items`, evenly spread.
fn queries_for(items: &[String], per: usize, seed: u64) -> Vec<Query> {
    let mut rng = Lcg(seed);
    let step = (items.len() / per.max(1)).max(1);
    let mut out = Vec::new();
    for item in items.iter().step_by(step).take(per) {
        out.extend(generate(item.trim_end_matches('/'), &mut rng));
    }
    out
}

/// Hand-written `(typed, target, category)` triples as queries.
fn hand(queries: &[(&str, &str, &'static str)]) -> Vec<Query> {
    queries
        .iter()
        .map(|(typed, target, category)| Query {
            typed: (*typed).to_owned(),
            target: (*target).to_owned(),
            category,
        })
        .collect()
}

fn words(list: &str) -> Vec<String> {
    list.split_whitespace().map(str::to_owned).collect()
}

// ---- the data ----------------------------------------------------------------------------------

/// Executables on `PATH`, besides the engine's own commands.
#[rustfmt::skip]
const PATH: &[&str] = &[
    "git", "cargo", "sudo", "ssh", "bash", "sh", "zsh", "fish", "nu", "env", "xargs", "timeout",
    "nice", "nohup", "doas", "watch", "ls", "cat", "grep", "sort", "rg", "fzf", "carapace",
    "python3", "node", "npm", "make", "gcc", "ld", "lsof", "less", "more",
];

#[rustfmt::skip]
fn commands(engine_commands: Vec<String>) -> Corpus {
    let mut items = engine_commands.clone();
    for name in PATH {
        if !items.iter().any(|i| i == name) {
            items.push((*name).to_owned());
        }
    }
    let mut queries = queries_for(&engine_commands, 90, 7);
    queries.extend(hand(&[
        ("fj", "from json", "word-initials"), ("fjs", "from json", "word-initials"),
        ("fromj", "from json", "part-prefixes"), ("tj", "to json", "word-initials"),
        ("dt", "into datetime", "hand"), ("dt", "datetime", "hand"), ("gb", "group-by", "hand"),
        ("group_by", "group-by", "separator"), ("grp", "group-by", "abbreviation"),
        ("sb", "sort-by", "word-initials"), ("sortby", "sort-by", "separator"),
        ("Do", "do", "capital"), ("do", "do", "prefix-2"), ("Do", "dotnet", "capital"),
        ("l", "ls", "one-letter"), ("s", "sort", "one-letter"), ("g", "git", "one-letter"),
        ("gi", "git", "two-letters"), ("gti", "git", "typo-swap"), ("ls", "ls", "exact"),
        ("sl", "ls", "typo-swap"), ("lss", "ls", "typo-double"), ("ech", "echo", "prefix-3"),
        ("whre", "where", "typo-missing"), ("wher", "where", "prefix"),
        ("sel", "select", "prefix-3"), ("sotr", "sort", "typo-swap"),
        ("cmmit", "commit", "typo-missing"), ("str t", "str trim", "prefix"),
        ("st t", "str trim", "part-initials"), ("str kc", "str kebab-case", "part-initials"),
        ("str k", "str kebab-case", "part-prefixes"), ("str kebab", "str kebab-case", "prefix"),
        ("sk", "str kebab-case", "word-initials"), ("gt", "git", "typo-missing"),
        ("gitt", "git", "typo-double"), ("Git", "git", "capital"), ("LS", "ls", "capital"),
        ("strtrim", "str trim", "separator"), ("s t", "str trim", "word-initials"),
        ("ui", "uniq", "abbreviation"), ("hp", "http get", "word-initials"),
        ("pj", "path join", "word-initials"), ("pjo", "path join", "word-initials"),
        ("ps", "ps", "exact"), ("py", "python3", "prefix-2"), ("pyth", "python3", "prefix"),
        ("cg", "cargo", "abbreviation"), ("crg", "cargo", "abbreviation"),
        ("carg", "cargo", "prefix"), ("nod", "node", "prefix-3"), ("rg", "rg", "exact"),
        ("fz", "fzf", "prefix-2"), ("ss", "ssh", "abbreviation"), ("sh", "ssh", "prefix-2"),
        ("sh", "sh", "exact"),
    ]));
    Corpus { name: "commands", kind: Kind::Executables, items, queries }
}

#[rustfmt::skip]
fn branches() -> Corpus {
    let areas = [
        "auth", "billing", "search", "parser", "ui", "api", "cache", "deps", "docs", "ci",
        "export", "import", "login", "metrics", "logging", "payments", "onboarding", "settings",
        "upload", "sync",
    ];
    let verbs = [
        "add", "fix", "remove", "refactor", "improve", "migrate", "rename", "speed-up", "handle",
        "support",
    ];
    let users = ["alice", "bob", "carol", "dave", "miles", "zoe"];
    let mut items = words(
        "main master develop staging production hotfix release/1.0 release/1.1 release/2.0.0 release/2.1.0 gh-pages codex/completion-rework codex/reedline-menus wip",
    );
    let mut rng = Lcg(3);
    for _ in 0..90 {
        items.push(format!(
            "feature/{}-{}",
            verbs[rng.next(verbs.len())],
            areas[rng.next(areas.len())]
        ));
    }
    for _ in 0..70 {
        items.push(format!(
            "fix/{}-{}-{}",
            areas[rng.next(areas.len())],
            verbs[rng.next(verbs.len())],
            100 + rng.next(900)
        ));
    }
    for crate_name in [
        "serde", "tokio", "clap", "regex", "syn", "rustls", "hyper", "reqwest", "chrono",
        "itertools", "log", "anyhow", "thiserror", "once_cell", "rayon",
    ] {
        items.push(format!(
            "dependabot/cargo/{crate_name}-{}.{}.{}",
            1 + rng.next(3),
            rng.next(30),
            rng.next(9)
        ));
    }
    for user in users {
        for _ in 0..8 {
            items.push(format!("{user}/{}", areas[rng.next(areas.len())]));
        }
    }
    items.sort();
    items.dedup();
    let mut queries = queries_for(&items, 90, 11);
    queries.extend(hand(&[
        ("rework", "codex/completion-rework", "substring"),
        ("compl", "codex/completion-rework", "substring"),
        ("cr", "codex/completion-rework", "part-initials"),
        ("ccr", "codex/completion-rework", "part-initials"), ("mai", "main", "prefix-3"),
        ("ma", "main", "prefix-2"), ("m", "main", "one-letter"), ("dev", "develop", "prefix-3"),
        ("rel", "release/2.0.0", "prefix-3"), ("rel2", "release/2.0.0", "part-initials"),
        ("2.0", "release/2.0.0", "substring"), ("dep", "dependabot/cargo/serde-1.0.2", "prefix-3"),
        ("serde", "dependabot/cargo/serde-1.0.2", "substring"),
        ("dbs", "dependabot/cargo/serde-1.0.2", "part-initials"),
        ("feat", "feature/add-auth", "prefix"), ("fea auth", "feature/add-auth", "hand"),
        ("authfix", "fix/auth-add-100", "hand"), ("fixauth", "fix/auth-add-100", "part-initials"),
        ("mastr", "master", "typo-missing"), ("mian", "main", "typo-swap"),
        ("prod", "production", "prefix"), ("stag", "staging", "prefix"),
    ]));
    Corpus { name: "branches", kind: Kind::Values, items, queries }
}

#[rustfmt::skip]
fn env_vars() -> Corpus {
    let mut items = words(
        "HOME PATH PWD OLDPWD SHELL USER LOGNAME LANG LC_ALL LC_CTYPE TERM TERM_PROGRAM EDITOR VISUAL PAGER LESS XDG_CONFIG_HOME XDG_DATA_HOME XDG_CACHE_HOME XDG_RUNTIME_DIR SSH_AUTH_SOCK SSH_CONNECTION TMPDIR TZ DISPLAY WAYLAND_DISPLAY COLORTERM HISTFILE HISTSIZE CARGO_HOME CARGO_TARGET_DIR CARGO_BUILD_JOBS RUSTUP_HOME RUSTFLAGS RUST_BACKTRACE RUST_LOG GOPATH GOROOT GOFLAGS NODE_ENV NODE_PATH NPM_CONFIG_PREFIX PYTHONPATH PYTHONHOME VIRTUAL_ENV CONDA_PREFIX JAVA_HOME ANDROID_HOME HOMEBREW_PREFIX HOMEBREW_CELLAR HOMEBREW_NO_AUTO_UPDATE DOCKER_HOST DOCKER_CONFIG KUBECONFIG AWS_PROFILE AWS_REGION AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY AWS_DEFAULT_REGION GITHUB_TOKEN GIT_AUTHOR_NAME GIT_AUTHOR_EMAIL GIT_COMMITTER_NAME GIT_COMMITTER_EMAIL GIT_EDITOR GIT_DIR GIT_WORK_TREE HTTP_PROXY HTTPS_PROXY NO_PROXY http_proxy https_proxy no_proxy CC CXX CFLAGS CXXFLAGS LDFLAGS PKG_CONFIG_PATH LD_LIBRARY_PATH DYLD_LIBRARY_PATH MANPATH INFOPATH FZF_DEFAULT_COMMAND FZF_DEFAULT_OPTS STARSHIP_CONFIG NU_LIB_DIRS NU_PLUGIN_DIRS NU_LOG_LEVEL NO_COLOR CLICOLOR FORCE_COLOR COLUMNS LINES SHLVL MAIL MAILPATH PS1 PROMPT_COMMAND ZDOTDIR BASH_ENV ENV CDPATH TMUX TMUX_PANE ITERM_SESSION_ID WINDOWID SUDO_USER SUDO_UID",
    );
    items.sort();
    let mut queries = queries_for(&items, 80, 5);
    queries.extend(hand(&[
        ("path", "PATH", "case"), ("Path", "PATH", "case"), ("hom", "HOME", "prefix-3"),
        ("PA", "PATH", "prefix-2"), ("PAT", "PATH", "prefix-3"), ("pa", "PATH", "prefix-2"),
        ("ch", "CARGO_HOME", "part-initials"), ("cth", "CARGO_TARGET_DIR", "hand"),
        ("ctd", "CARGO_TARGET_DIR", "part-initials"), ("xdg", "XDG_CONFIG_HOME", "prefix-3"),
        ("xch", "XDG_CONFIG_HOME", "part-initials"), ("xdgc", "XDG_CONFIG_HOME", "part-initials"),
        ("ssh", "SSH_AUTH_SOCK", "prefix-3"), ("sas", "SSH_AUTH_SOCK", "part-initials"),
        ("awsp", "AWS_PROFILE", "part-prefixes"), ("rbt", "RUST_BACKTRACE", "abbreviation"),
        ("rust_b", "RUST_BACKTRACE", "prefix"), ("proxy", "HTTPS_PROXY", "substring"),
        ("gae", "GIT_AUTHOR_EMAIL", "part-initials"), ("pwd", "PWD", "exact"),
        ("pw", "PWD", "prefix-2"), ("edit", "EDITOR", "prefix"), ("EDIT", "EDITOR", "case"),
        ("lang", "LANG", "exact"), ("la", "LANG", "prefix-2"), ("PATHH", "PATH", "typo-double"),
        ("PAHT", "PATH", "typo-swap"),
    ]));
    Corpus { name: "env vars", kind: Kind::Values, items, queries }
}

#[rustfmt::skip]
fn flags() -> Corpus {
    let mut items = words(
        "--all --amend --author --branch --cleanup --date --dry-run --edit --file --fixup --gpg-sign --include --interactive --message --no-edit --no-gpg-sign --no-post-rewrite --no-status --no-verify --only --patch --porcelain --quiet --reedit-message --reset-author --short --signoff --squash --status --template --untracked-files --verbose --allow-empty --allow-empty-message --reuse-message --verify --long --null --pathspec-from-file --pathspec-file-nul --trailer -a -c -C -e -F -i -m -n -o -p -q -s -S -t -u -v -z",
    );
    items.sort();
    let long: Vec<String> = items.iter().filter(|i| i.starts_with("--")).cloned().collect();
    let mut queries = queries_for(&long, 40, 19);
    queries.extend(hand(&[
        ("--am", "--amend", "prefix"), ("--a", "--amend", "prefix"),
        ("--ne", "--no-edit", "prefix"), ("--ng", "--no-gpg-sign", "word-initials"),
        ("--nv", "--no-verify", "word-initials"), ("--nover", "--no-verify", "part-prefixes"),
        ("--noverify", "--no-verify", "separator"), ("--no_verify", "--no-verify", "separator"),
        ("--dry", "--dry-run", "prefix"), ("--dr", "--dry-run", "prefix"),
        ("--dry_run", "--dry-run", "separator"), ("--ae", "--allow-empty", "part-initials"),
        ("--aem", "--allow-empty-message", "part-initials"), ("--mes", "--message", "prefix"),
        ("--msg", "--message", "abbreviation"), ("--mssage", "--message", "typo-missing"),
        ("--ammend", "--amend", "typo-double"), ("--amnd", "--amend", "typo-missing"),
        ("--verb", "--verbose", "prefix"), ("--ver", "--verbose", "prefix-3"),
        ("--sign", "--signoff", "prefix"), ("--gpg", "--gpg-sign", "prefix"),
        ("--fix", "--fixup", "prefix"), ("-", "-a", "one-letter"), ("-m", "-m", "exact"),
        ("-am", "-a", "hand"),
    ]));
    Corpus { name: "flags (git commit)", kind: Kind::Flags, items, queries }
}

/// Files of a Rust monorepo shaped like this one. Directories are derived from them.
#[rustfmt::skip]
const FILES: &[&str] = &[
    ".github/workflows/ci.yml", ".github/workflows/release.yml", ".gitignore", "CLAUDE.md",
    "Cargo.lock", "Cargo.toml", "LICENSE", "README.md", "build.rs", "rust-toolchain.toml",
    "devdocs/FAQ.md", "devdocs/HOWTOS.md", "devdocs/README.md", "devdocs/rust_style.md",
    "docs/sample_config/config.nu", "docs/sample_config/env.nu", "benches/benchmarks.rs",
    "scripts/build-all.nu", "scripts/install-all.sh", "src/main.rs", "src/run.rs", "src/signals.rs",
    "src/test_bins.rs", "tests/main.rs", "tests/shell/mod.rs", "tests/repl/mod.rs",
    "tests/plugins/mod.rs", "tests/path/mod.rs",
    "crates/nu-cli/Cargo.toml", "crates/nu-cli/src/lib.rs", "crates/nu-cli/src/repl.rs",
    "crates/nu-cli/src/prompt.rs", "crates/nu-cli/src/util.rs", "crates/nu-cli/src/menus/mod.rs",
    "crates/nu-cli/src/completions/mod.rs", "crates/nu-cli/src/completions/completer.rs",
    "crates/nu-cli/src/completions/base.rs", "crates/nu-cli/src/completions/file_completions.rs",
    "crates/nu-cli/src/completions/flag_completions.rs",
    "crates/nu-cli/src/completions/variable_completions.rs", "crates/nu-cli/tests/main.rs",
    "crates/nu-cli/tests/completions/mod.rs", "crates/nu-cmd-base/Cargo.toml",
    "crates/nu-cmd-base/src/lib.rs", "crates/nu-cmd-extra/Cargo.toml",
    "crates/nu-cmd-extra/src/lib.rs", "crates/nu-cmd-lang/Cargo.toml",
    "crates/nu-cmd-lang/src/lib.rs", "crates/nu-cmd-lang/src/core_commands/mod.rs",
    "crates/nu-cmd-plugin/Cargo.toml", "crates/nu-cmd-plugin/src/lib.rs",
    "crates/nu-color-config/Cargo.toml", "crates/nu-color-config/src/lib.rs",
    "crates/nu-command/Cargo.toml", "crates/nu-command/src/lib.rs",
    "crates/nu-command/src/filters/mod.rs", "crates/nu-command/src/filesystem/mod.rs",
    "crates/nu-command/src/strings/mod.rs", "crates/nu-command/tests/main.rs",
    "crates/nu-derive-value/Cargo.toml", "crates/nu-derive-value/src/lib.rs",
    "crates/nu-engine/Cargo.toml", "crates/nu-engine/src/lib.rs", "crates/nu-engine/src/eval.rs",
    "crates/nu-explore/Cargo.toml", "crates/nu-explore/src/lib.rs", "crates/nu-glob/Cargo.toml",
    "crates/nu-glob/src/lib.rs", "crates/nu-json/Cargo.toml", "crates/nu-json/src/lib.rs",
    "crates/nu-lsp/Cargo.toml", "crates/nu-lsp/src/lib.rs", "crates/nu-parser/Cargo.toml",
    "crates/nu-parser/src/lib.rs", "crates/nu-parser/src/parser.rs", "crates/nu-path/Cargo.toml",
    "crates/nu-path/src/lib.rs", "crates/nu-plugin/Cargo.toml", "crates/nu-plugin/src/lib.rs",
    "crates/nu-pretty-hex/Cargo.toml", "crates/nu-pretty-hex/src/lib.rs",
    "crates/nu-protocol/Cargo.toml", "crates/nu-protocol/src/lib.rs",
    "crates/nu-protocol/src/value/mod.rs", "crates/nu-std/Cargo.toml", "crates/nu-std/src/lib.rs",
    "crates/nu-std/std/dirs/mod.nu", "crates/nu-std/std/assert/mod.nu",
    "crates/nu-std/std/log/mod.nu", "crates/nu-std/std/iter/mod.nu",
    "crates/nu-system/Cargo.toml", "crates/nu-system/src/lib.rs", "crates/nu-table/Cargo.toml",
    "crates/nu-table/src/lib.rs", "crates/nu-term-grid/Cargo.toml",
    "crates/nu-term-grid/src/lib.rs", "crates/nu-test-support/Cargo.toml",
    "crates/nu-test-support/src/lib.rs", "crates/nu-utils/Cargo.toml", "crates/nu-utils/src/lib.rs",
    "crates/nu_plugin_formats/Cargo.toml", "crates/nu_plugin_gstat/Cargo.toml",
    "crates/nu_plugin_inc/Cargo.toml", "crates/nu_plugin_polars/Cargo.toml",
    "crates/nu_plugin_query/Cargo.toml", "tests/fixtures/formats/sample.json",
    "tests/fixtures/completions/foo.txt",
];

/// Paths of a Rust monorepo: the files above and their directories.
#[rustfmt::skip]
fn paths() -> Corpus {
    let mut items: Vec<String> = Vec::new();
    for file in FILES {
        let mut at = 0;
        while let Some(slash) = file[at..].find('/') {
            let dir = format!("{}/", &file[..at + slash]);
            if !items.contains(&dir) {
                items.push(dir);
            }
            at += slash + 1;
        }
    }
    items.extend(FILES.iter().map(|f| (*f).to_owned()));
    items.sort();
    let dirs: Vec<String> = items.iter().filter(|i| i.ends_with('/')).cloned().collect();
    // The filesystem source lists a directory, not a recursive index: generate variations of the
    // final component with its parent typed in full, keeping a directory target's trailing `/`.
    let mut rng = Lcg(23);
    let mut queries = Vec::new();
    for target in dirs.iter().step_by((dirs.len() / 50).max(1)).take(50) {
        let body = target.trim_end_matches('/');
        let (parent, leaf) = body.rsplit_once('/').unwrap_or(("", body));
        for mut query in generate(leaf, &mut rng) {
            if !parent.is_empty() {
                query.typed = format!("{parent}/{}", query.typed);
            }
            query.target = target.clone();
            queries.push(query);
        }
    }
    queries.extend(hand(&[
        ("cr/nu-c/s/comp", "crates/nu-cli/src/completions/", "path-abbreviation"),
        ("cr/nu-c/s", "crates/nu-cli/src/", "path-abbreviation"),
        ("c/nu-cli", "crates/nu-cli/", "path-abbreviation"),
        ("cr/nu-cl", "crates/nu-cli/", "path-abbreviation"),
        ("cr/nu-p", "crates/nu-parser/", "path-abbreviation"),
        ("cr/nu-pr", "crates/nu-protocol/", "path-abbreviation"),
        ("cr/nu-prot", "crates/nu-protocol/", "path-abbreviation"),
        ("cr/nu-pa", "crates/nu-parser/", "path-abbreviation"),
        ("crates/nu-c", "crates/nu-cli/", "prefix"), ("cra", "crates/", "prefix-3"),
        ("crtes", "crates/", "typo-missing"), ("crate/", "crates/", "typo-missing"),
        ("src", "src/", "exact"), ("sr", "src/", "prefix-2"), ("tes", "tests/", "prefix-3"),
        ("t", "tests/", "one-letter"), ("de", "devdocs/", "prefix-2"),
        ("devd", "devdocs/", "prefix"), ("dd", "devdocs/", "abbreviation"),
        ("nuc", "crates/nu-command/", "hand"),
        ("cr/nu-cm", "crates/nu-command/", "path-abbreviation"),
        ("cr/nu-cmd-l", "crates/nu-cmd-lang/", "path-abbreviation"),
        ("cr/nu-std/std/d", "crates/nu-std/std/dirs/", "path-abbreviation"),
        ("Cargo", "Cargo.toml", "case"), ("cargo", "Cargo.toml", "case"),
        ("cargo.t", "Cargo.toml", "case"), ("READ", "README.md", "prefix"),
        ("rdm", "README.md", "abbreviation"), ("rmd", "README.md", "typo-swap"),
        ("rea", "README.md", "prefix-3"), ("readme", "README.md", "case"),
        ("lic", "LICENSE", "prefix-3"),
    ]));
    Corpus { name: "paths (monorepo)", kind: Kind::Paths, items, queries }
}

// ---- measuring ---------------------------------------------------------------------------------

/// A world that holds `corpus` and completes with `fuzzy`; the closure asks it about a typed text.
fn ask_in(corpus: &Corpus, engine_commands: &[String]) -> impl FnMut(&str) -> Vec<String> {
    let mut world = match corpus.kind {
        Kind::Paths => {
            let files: Vec<&str> = corpus.items.iter().map(String::as_str).collect();
            World::new(&files)
        }
        _ => World::new(&[]),
    }
    .expect("the corpus fits this filesystem");
    if corpus.kind == Kind::Executables {
        // The engine's own commands are no executables: they would show twice, as `^name`.
        let executables: Vec<&str> = corpus
            .items
            .iter()
            .map(String::as_str)
            .filter(|item| !engine_commands.iter().any(|c| c == item))
            .collect();
        world
            .set_path_executables(&executables)
            .expect("executables on PATH");
    }
    let mut setup = String::from("$env.config.completions.algorithm = \"fuzzy\"\n");
    if corpus.kind == Kind::Values {
        let listing = corpus.items.join("\n");
        std::fs::write(world.cwd().join("corpus.txt"), listing).expect("the corpus listing");
        setup.push_str("def comp [] { open --raw corpus.txt | lines }\n");
        setup.push_str("def t [x: string@comp] {}\n");
    }
    world.run(&setup).expect("the corpus world's setup");
    if corpus.kind == Kind::Flags {
        // `--help` is not in the corpus; the engine adds it to every signature.
        world
            .run(&format!("extern git-commit [ {} ]", corpus.items.join(" ")))
            .expect("the extern with the corpus flags");
    }
    let kind = corpus.kind;
    move |typed: &str| {
        let line = match kind {
            Kind::Executables => typed.to_owned(),
            Kind::Values => format!("t {typed}"),
            Kind::Flags => format!("git-commit {typed}"),
            Kind::Paths => format!("ls {typed}"),
        };
        world
            .complete_at_end(&line)
            .into_iter()
            .map(|c| {
                c.value
                    .trim_matches(['\'', '"', '`'])
                    .trim_start_matches(['^', '%'])
                    .to_owned()
            })
            .collect()
    }
}

/// The 1-based position of each query's target in what the engine shows (`None` if not shown).
///
/// With `RANKING_CORPUS_SHOW=<category>`, also prints each query of that category that misses the
/// first place, with what was shown instead: the way to see what a change did to a category.
fn measure(corpus: &Corpus, engine_commands: &[String]) -> Vec<Option<usize>> {
    let show = std::env::var("RANKING_CORPUS_SHOW").ok();
    let mut ask = ask_in(corpus, engine_commands);
    corpus
        .queries
        .iter()
        .map(|query| {
            let shown = ask(&query.typed);
            let at = shown
                .iter()
                .position(|shown| *shown == query.target)
                .map(|at| at + 1);
            if show.as_deref() == Some(query.category) && at != Some(1) {
                println!(
                    "[{}] {:?} -> {:?} at {at:?}; shown: {:?}",
                    corpus.name,
                    query.typed,
                    query.target,
                    &shown[..shown.len().min(4)]
                );
            }
            at
        })
        .collect()
}

/// Recall@1, recall@3, found, mean rank of the found, and mean reciprocal rank, in percent
/// except the ranks.
#[derive(Debug, Clone, Copy, Default)]
struct Stats {
    queries: usize,
    at1: f64,
    at3: f64,
    found: f64,
    mean_rank: f64,
    mrr: f64,
}

fn stats(positions: &[Option<usize>]) -> Stats {
    let n = positions.len().max(1) as f64;
    let within = |k: usize| positions.iter().flatten().filter(|p| **p <= k).count() as f64;
    let ranks: Vec<f64> = positions.iter().flatten().map(|p| *p as f64).collect();
    Stats {
        queries: positions.len(),
        at1: 100.0 * within(1) / n,
        at3: 100.0 * within(3) / n,
        found: 100.0 * ranks.len() as f64 / n,
        mean_rank: ranks.iter().sum::<f64>() / ranks.len().max(1) as f64,
        mrr: ranks.iter().map(|r| 1.0 / r).sum::<f64>() / n,
    }
}

fn row(name: &str, s: &Stats) -> String {
    format!(
        "{name:<22} {:>7} {:>8.1} {:>8.1} {:>7.1} {:>10.2} {:>6.3}\n",
        s.queries, s.at1, s.at3, s.found, s.mean_rank, s.mrr
    )
}

const HEADER: &str =
    "                       queries  recall@1 recall@3   found  mean rank    mrr\n";

/// The minimum recall@3 (percent) per corpus; see the module documentation.
const FLOOR: &[(&str, f64)] = &[
    ("commands", 58.5),
    ("branches", 38.5),
    ("env vars", 89.0),
    ("flags (git commit)", 22.5),
    ("paths (monorepo)", 78.5),
];

#[test]
fn ranking_corpus_recall() {
    // The engine's own commands, from a world like every other.
    let engine_commands: Vec<String> = {
        let world = World::new(&[]).expect("an empty directory");
        world
            .engine
            .get_decls_sorted(false)
            .into_iter()
            .map(|(name, _)| String::from_utf8_lossy(&name).into_owned())
            .filter(|name| !name.is_empty())
            .collect()
    };
    let corpora = [
        commands(engine_commands.clone()),
        branches(),
        env_vars(),
        flags(),
        paths(),
    ];

    let mut report = String::from(HEADER);
    let mut all = Vec::new();
    let mut by_category: BTreeMap<&str, Vec<Option<usize>>> = BTreeMap::new();
    let mut below = Vec::new();
    for corpus in &corpora {
        let positions = measure(corpus, &engine_commands);
        let s = stats(&positions);
        report.push_str(&row(corpus.name, &s));
        if let Some((_, floor)) = FLOOR.iter().find(|(name, _)| *name == corpus.name)
            && s.at3 < *floor
        {
            below.push(format!(
                "{}: recall@3 is {:.1}%, below the floor of {floor:.1}%",
                corpus.name, s.at3
            ));
        }
        for (query, position) in corpus.queries.iter().zip(&positions) {
            by_category
                .entry(query.category)
                .or_default()
                .push(*position);
        }
        all.extend(positions);
    }
    report.push_str(&row("all", &stats(&all)));
    report.push_str("\nby category:\n");
    report.push_str(HEADER);
    for (category, positions) in &by_category {
        report.push_str(&row(category, &stats(positions)));
    }
    let mut out = String::new();
    let _ = writeln!(out, "\n{report}");
    println!("{out}");
    assert!(below.is_empty(), "ranking regressed:\n{}", below.join("\n"));
}
