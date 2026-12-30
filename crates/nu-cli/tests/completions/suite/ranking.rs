//! The order of what is offered: what fits what is piped in before what does not, what was run
//! before ahead of what was not, and what is meant among the best when it is typed loosely.

use super::{
    history::Ran,
    laws,
    shell::{Asked, Shell, dir, program},
};
use proptest::prelude::*;
use rstest::rstest;
use std::time::Duration;

/// Commands whose arguments are words of a list, and three directories beside a file.
fn shell() -> Shell {
    Shell::new()
        .with_files(&["alpha/", "beta/", "gamma/", "file.txt"])
        .with_source(
            "def targets [] { [bench build rebench] }
             def cargo [target: string@targets] {}
             def alpha-run [] {}
             def alpha-sun [] {}
             def branches [] { [dev main] }
             def 'mygit checkout' [branch: string@branches] {}
             def prune [branch: string@branches] {}
             def ordinals [] { [first second third fourth] }
             extern vcs []
             extern 'vcs cherry' []
             extern 'vcs commit' [--all(-a), --message(-m): string]
             def nth [ordinal: string@ordinals] {}",
        )
}

/// What `shell` offers for `line` once it has read that `ran` was run before.
fn after(shell: &Shell, ran: &Ran, line: &str) -> Asked {
    let mut session = shell.session();
    session.learn(ran);
    session.at(line)
}

/// What was run more often is offered before what was run less, where both are typed as well:
/// a command, an argument of the command it was given to, and with nothing typed at all.
#[rstest]
#[case::nothing_was_run(&[], "cargo b⌶", &["bench", "build"])]
#[case::an_argument(&["cargo build --release"; 8], "cargo b⌶", &["build", "bench"])]
#[case::no_command_was_run(&[], "alpha-⌶", &["alpha-run", "alpha-sun"])]
#[case::a_command(&["alpha-sun"; 4], "alpha-⌶", &["alpha-sun", "alpha-run"])]
#[case::of_this_command(
    &["mygit checkout main", "prune dev", "mygit checkout main"],
    "mygit checkout ⌶",
    &["main", "dev"]
)]
#[case::and_not_of_another(
    &["mygit checkout main", "prune dev", "mygit checkout main"],
    "prune ⌶",
    &["dev", "main"]
)]
#[case::a_command_of_a_program(&["vcs commit --message x"; 3], "vcs ⌶", &["commit", "cherry"])]
#[case::a_flag(&["vcs commit --message x"; 3], "vcs commit --⌶", &["--message", "--all"])]
#[case::the_order_of_the_completer(&[], "nth ⌶", &["first", "second", "third", "fourth"])]
#[case::before_the_order_of_the_completer(
    &["nth fourth", "nth third", "nth fourth"],
    "nth ⌶",
    &["fourth", "third", "first", "second"]
)]
fn what_was_run_more_often_is_offered_first(
    #[case] ran: &[&str],
    #[case] line: &str,
    #[case] best: &[&str],
) {
    after(&shell(), &Ran::lines(ran.iter().copied()), line).ranks(best);
}

/// What was run changes the order of what is offered and nothing else: the same values are
/// offered over the same text, whatever was run and however often.
#[test]
fn what_was_run_changes_only_the_order() {
    #[rustfmt::skip]
    const LINES: &[&str] = &[
        "", "a", "alpha-", "cargo ", "cargo b", "cargo x", "mygit checkout ", "prune m", "nth ", "nth f", "cd ",
        "cd a", "cd x", "str t", "ls ", "ls | wh", "ls | where ",
    ];
    #[rustfmt::skip]
    const RAN: &[&str] = &[
        "cargo build", "cargo rebench", "cargo xtask", "alpha-sun", "mygit checkout dev", "prune main", "nth third",
        "cd beta", "cd alpha", "str trim", "ls -la", "ls | where size > 1kb", "nonsense (",
    ];
    let shell = shell();
    let offered = |asked: Asked| {
        let mut offers: Vec<_> = asked
            .offers
            .into_iter()
            .map(|offer| (offer.value, offer.span))
            .collect();
        offers.sort_by(|a, b| (&a.0, a.1.start, a.1.end).cmp(&(&b.0, b.1.start, b.1.end)));
        offers
    };
    let cases = (
        prop::sample::select(LINES),
        prop::collection::vec(prop::sample::select(RAN), 0..40),
    );
    laws::every(32, cases, |(line, ran)| {
        let (alone, having_run) = (shell.at(line), after(&shell, &Ran::lines(ran), line));
        if offered(having_run.clone()) != offered(alone.clone()) {
            let (alone, having_run) = (alone.values(), having_run.values());
            return Err(format!(
                "`{line}` offers {alone:?}, and once lines were run {having_run:?}"
            ));
        }
        Ok(())
    });
}

/// However often a word was run, it does not come before one that is typed more exactly.
#[rstest]
fn what_was_run_does_not_outrank_what_is_typed(
    #[values("cargo bench⌶", "cargo b⌶")] line: &str
) {
    let ran = Ran::lines(std::iter::repeat_n("cargo rebench", 5000));
    after(&shell(), &ran, line).ranks(&["bench"]);
}

/// The directories `cd` is offered are those that were worked in, the latest and most often
/// first; and they are still only what is typed, and only directories.
#[test]
fn a_directory_that_was_worked_in_is_offered_first() {
    let shell = shell();
    let (alpha, beta, gamma) = (dir("alpha"), dir("beta"), dir("gamma"));
    shell.at("cd ⌶").lists(&[&alpha, &beta, &gamma]);

    let (minute, day) = (Duration::from_secs(60), Duration::from_secs(86_400));
    let here = shell.here();
    let ran = Ran::default()
        .then_in(&here.join("alpha"), 30 * day, "ls")
        .then_in(&here.join("gamma"), 120 * minute, "ls -a")
        .then_in(&here.join("beta"), minute, "ls -l")
        .then_in(&here.join("beta"), minute, "ls -t");
    after(&shell, &ran, "cd ⌶").lists(&[&beta, &gamma, &alpha]);
    after(&shell, &ran, "cd al⌶").lists(&[&alpha]);
}

/// After a table is piped, the commands that take one are offered before the programs and
/// keywords that are typed as well.
#[test]
fn a_command_that_takes_what_is_piped_in_is_offered_first() {
    let shell = Shell::new().with_programs(&["fd", "fs"]);
    let asked = shell.at("ls | where size > 1kb | f⌶");
    let values = asked.values();
    let place = |name: &str| {
        let found = values.iter().position(|value| *value == name);
        found.unwrap_or_else(|| panic!("`{name}` is not offered: {values:?}"))
    };
    let last_that_takes = ["first", "find", "flatten"].map(place).into_iter().max();
    let (fd, fs) = (program("fd"), program("fs"));
    let first_that_does_not = [fd.as_str(), fs.as_str()].map(place).into_iter().min();
    assert!(last_that_takes < first_that_does_not, "{values:?}");
}

/// After a bar, a command that the parser does not let take what is piped comes after those it
/// does. What begins a block is on its own, though its input is piped into it.
#[rstest]
#[case::a_statement("ls | f⌶", &["first", "for"])]
#[case::a_statement_after_a_program("^x | f⌶", &["find", "for"])]
#[case::a_group("ls | ⌶", &["str", "cd"])]
#[case::one_for_a_number("ls | math a⌶", &["math avg", "math abs"])]
#[case::in_a_block("ls | each { f⌶", &["for", "format"])]
#[case::on_its_own("f⌶", &["for", "format"])]
fn a_command_that_cannot_take_what_is_piped_comes_last(
    #[case] line: &str,
    #[case] in_order: &[&str],
) {
    let shell = Shell::new();
    let asked = shell.at(line);
    let mut values = asked.values().into_iter();
    for name in in_order {
        assert!(
            values.any(|value| value == *name),
            "`{name}` in {in_order:?}"
        );
    }
}

/// A name typed out comes before those it is only a part of, and once a word follows it, it is
/// the command that the word goes on from.
#[test]
fn a_name_typed_out_is_the_one_meant() {
    let shell =
        Shell::new().with_source("def git [] {}\ndef 'git push' [] {}\ndef 'jj git push' [] {}");
    shell.at("git⌶").lists(&["git", "git push", "jj git push"]);
    shell.at("git pu⌶").lists(&["git push"]);
}

/// A command whose name another took is offered by its alias, which is all that still calls it.
#[test]
fn a_command_that_another_took_the_name_of_is_offered_by_its_alias() {
    let shell = Shell::new().with_source("alias ls-core = ls\ndef ls [] {}");
    let asked = shell.at("ls⌶");
    let of_ls = asked.values().into_iter().filter(|v| v.starts_with("ls"));
    assert_eq!(of_ls.collect::<Vec<_>>(), ["ls", "ls-core"]);
}

/// A shell whose command `pick` takes one of `words`.
fn picking(words: &str) -> Shell {
    let words: Vec<_> = words.split_whitespace().collect();
    let quoted = words.iter().map(|word| format!("'{word}'"));
    Shell::new().with_source(&format!(
        "def words [] {{ [{}] }}\ndef pick [word: string@words] {{}}",
        quoted.collect::<Vec<_>>().join(" ")
    ))
}

const BRANCHES: &str = "main master develop staging production hotfix wip gh-pages \
    release/1.0 release/1.1 release/2.0.0 release/2.1.0 \
    codex/completion-rework codex/reedline-menus \
    feature/add-auth feature/add-search feature/fix-parser feature/migrate-billing \
    fix/auth-add-100 fix/cache-handle-412 fix/parser-rename-733 \
    dependabot/cargo/serde-1.0.2 dependabot/cargo/tokio-1.28.0 dependabot/cargo/syn-2.0.4 \
    alice/auth alice/search bob/parser miles/ui";

const VARIABLES: &str = "HOME PATH PWD OLDPWD SHELL USER LANG LC_ALL TERM EDITOR VISUAL PAGER \
    XDG_CONFIG_HOME XDG_DATA_HOME XDG_CACHE_HOME SSH_AUTH_SOCK SSH_CONNECTION TMPDIR \
    CARGO_HOME CARGO_TARGET_DIR CARGO_BUILD_JOBS RUSTUP_HOME RUSTFLAGS RUST_BACKTRACE RUST_LOG \
    AWS_PROFILE AWS_REGION AWS_ACCESS_KEY_ID GITHUB_TOKEN GIT_AUTHOR_NAME GIT_AUTHOR_EMAIL \
    GIT_EDITOR GIT_DIR HTTP_PROXY HTTPS_PROXY NO_PROXY PKG_CONFIG_PATH LD_LIBRARY_PATH MANPATH";

const FLAGS: &str = "--all --amend --author --branch --cleanup --date --dry-run --edit --file \
    --fixup --gpg-sign --include --interactive --message --no-edit --no-gpg-sign \
    --no-post-rewrite --no-status --no-verify --only --patch --porcelain --quiet \
    --reedit-message --reset-author --short --signoff --squash --status --template \
    --untracked-files --verbose --allow-empty --allow-empty-message --reuse-message --verify";

const TREE: &[&str] = &[
    "Cargo.lock",
    "Cargo.toml",
    "LICENSE",
    "README.md",
    "devdocs/README.md",
    "src/main.rs",
    "tests/main.rs",
    "crates/nu-cli/src/completions/mod.rs",
    "crates/nu-cli/tests/main.rs",
    "crates/nu-cmd-lang/src/lib.rs",
    "crates/nu-command/src/lib.rs",
    "crates/nu-parser/src/lib.rs",
    "crates/nu-protocol/src/lib.rs",
    "crates/nu-std/std/dirs/mod.nu",
];

// spellchecker:off
/// What is typed loosely — by its initials, with a slip of the keys, in the wrong case, by the
/// first letters of each directory — has what was meant among the three best offers.
#[rstest]
#[case::a_command(
    Shell::new().with_programs(&["git", "cargo", "ssh", "sh", "python3", "node", "rg", "fzf"]),
    "",
    &[
        ("fj", "from json"), ("fromj", "from json"), ("tj", "to json"), ("gb", "group-by"),
        ("group_by", "group-by"), ("grp", "group-by"), ("sb", "sort-by"), ("sortby", "sort-by"),
        ("Do", "do"), ("l", "ls"), ("LS", "ls"), ("ech", "echo"),
        ("whre", "where"), ("wher", "where"), ("sel", "select"), ("sotr", "sort"),
        ("str t", "str trim"), ("st t", "str trim"), ("strtrim", "str trim"),
        ("str sw", "str starts-with"), ("str start", "str starts-with"), ("pj", "path join"),
        ("g", "git"), ("gi", "git"), ("gti", "git"), ("gitt", "git"), ("Git", "git"),
        ("py", "python3"), ("pyth", "python3"), ("cg", "cargo"), ("crg", "cargo"),
        ("carg", "cargo"), ("nod", "node"), ("rg", "rg"), ("fz", "fzf"), ("ss", "ssh"),
        ("sh", "sh"),
    ]
)]
#[case::a_branch(
    picking(BRANCHES),
    "pick ",
    &[
        ("rework", "codex/completion-rework"), ("compl", "codex/completion-rework"),
        ("ccr", "codex/completion-rework"), ("mai", "main"), ("ma", "main"), ("m", "main"),
        ("mian", "main"), ("mastr", "master"), ("dev", "develop"), ("prod", "production"),
        ("stag", "staging"), ("rel2", "release/2.0.0"), ("2.0", "release/2.0.0"),
        ("serde", "dependabot/cargo/serde-1.0.2"), ("dbs", "dependabot/cargo/serde-1.0.2"),
        ("feat", "feature/add-auth"), ("fixauth", "fix/auth-add-100"),
    ]
)]
#[case::a_variable(
    picking(VARIABLES),
    "pick ",
    &[
        ("path", "PATH"), ("Path", "PATH"), ("PA", "PATH"), ("PAHT", "PATH"), ("hom", "HOME"),
        ("ch", "CARGO_HOME"), ("ctd", "CARGO_TARGET_DIR"), ("xch", "XDG_CONFIG_HOME"),
        ("xdgc", "XDG_CONFIG_HOME"), ("sas", "SSH_AUTH_SOCK"), ("awsp", "AWS_PROFILE"),
        ("rbt", "RUST_BACKTRACE"), ("rust_b", "RUST_BACKTRACE"), ("gae", "GIT_AUTHOR_EMAIL"),
        ("pwd", "PWD"), ("edit", "EDITOR"), ("lang", "LANG"),
    ]
)]
#[case::a_flag(
    Shell::new().with_source(&format!("extern commit [{FLAGS}]")),
    "commit ",
    &[
        ("--am", "--amend"), ("--ammend", "--amend"), ("--amnd", "--amend"),
        ("--ne", "--no-edit"), ("--ng", "--no-gpg-sign"), ("--nv", "--no-verify"),
        ("--noverify", "--no-verify"), ("--no_verify", "--no-verify"), ("--dry", "--dry-run"),
        ("--dry_run", "--dry-run"), ("--ae", "--allow-empty"),
        ("--aem", "--allow-empty-message"), ("--mes", "--message"), ("--mg", "--message"),
        ("--mssage", "--message"), ("--verb", "--verbose"), ("--sign", "--signoff"),
        ("--gpg", "--gpg-sign"), ("--fix", "--fixup"),
    ]
)]
#[case::a_path(
    Shell::new().with_files(TREE),
    "ls ",
    &[
        ("cr/nu-c/s/comp", "crates/nu-cli/src/completions/"), ("cr/nu-c/s", "crates/nu-cli/src/"),
        ("c/nu-cli", "crates/nu-cli/"), ("cr/nu-pr", "crates/nu-protocol/"),
        ("cr/nu-pa", "crates/nu-parser/"), ("cr/nu-cmd-l", "crates/nu-cmd-lang/"),
        ("cr/nu-std/std/d", "crates/nu-std/std/dirs/"), ("cra", "crates/"), ("crtes", "crates/"),
        ("sr", "src/"), ("tes", "tests/"), ("t", "tests/"), ("devd", "devdocs/"),
        ("dd", "devdocs/"), ("Cargo", "Cargo.toml"), ("cargo.t", "Cargo.toml"),
        ("READ", "README.md"), ("rdm", "README.md"), ("readme", "README.md"), ("lic", "LICENSE"),
    ]
)]
// spellchecker:on
#[rustfmt::skip]
fn what_is_typed_loosely_finds_what_is_meant(
    #[case] shell: Shell,
    #[case] before: &str,
    #[case] meant: &[(&str, &str)],
) {
    const BEST: usize = 3;
    let missed: Vec<_> = meant
        .iter()
        .filter_map(|&(typed, meant)| {
            let asked = shell.at(&format!("{before}{typed}"));
            let best: Vec<_> = asked.values().into_iter().take(BEST).map(str::to_owned).collect();
            (!best.iter().any(|value| is_meant(value, meant))).then_some((typed, meant, best))
        })
        .collect();
    assert!(missed.is_empty(), "typed, meant, and the best offers instead: {missed:#?}");
}

/// Whether `value` offers `meant` as this system names it: a program with the `.exe` Windows
/// gives it, and a directory with the separator it ends in where none was typed.
fn is_meant(value: &str, meant: &str) -> bool {
    value == meant
        || value == program(meant)
        || meant
            .strip_suffix('/')
            .is_some_and(|name| value == dir(name))
}

/// Of the names that are typed loosely, what is typed whole comes first, and what begins with
/// what is typed comes before what only holds its letters: for the words of a completer and for
/// the files of a directory alike.
#[test]
fn what_is_typed_whole_comes_first_and_what_begins_with_it_next() {
    let names = prop::collection::btree_set("[a-d][a-d_.-]{1,6}", 2..9);
    let cases = names.prop_flat_map(|names| {
        let names: Vec<String> = names.into_iter().collect();
        let begun = names.clone();
        let typed = prop_oneof![
            1 => "[a-d][a-d_.-]{0,3}".boxed(),
            2 => (0..begun.len(), 1usize..8)
                .prop_map(move |(at, len)| begun[at].chars().take(len).collect())
                .boxed(),
        ];
        (Just(names), typed, any::<bool>())
    });
    laws::every(32, cases, |(names, typed, as_files)| {
        let (shell, line) = if as_files {
            let files: Vec<_> = names.iter().map(String::as_str).collect();
            (Shell::new().with_files(&files), format!("open {typed}"))
        } else {
            (picking(&names.join(" ")), format!("pick {typed}"))
        };
        let asked = shell.at(&line);
        let word = line.len() - typed.len();
        let shown: Vec<_> = (asked.offers.iter())
            .filter(|offer| offer.span.start == word)
            .map(|offer| offer.shown.as_str())
            .collect();
        if names.contains(&typed) && shown.first() != Some(&typed.as_str()) {
            return Err(format!("`{line}` offers {shown:?}: `{typed}` is not first"));
        }
        let begins = |name: &&str| name.starts_with(typed.as_str());
        let last_that_begins = shown.iter().rposition(begins);
        let first_that_does_not = shown.iter().position(|name| !begins(name));
        if let (Some(loose), Some(begun)) = (first_that_does_not, last_that_begins)
            && loose < begun
        {
            return Err(format!(
                "`{line}` offers {shown:?}: one that only holds `{typed}` is first"
            ));
        }
        Ok(())
    });
}

/// Versions are listed as versions, the newest last, however the completer listed them; and
/// what is typed of one finds those that begin with it before any that only hold it.
#[rstest]
#[case::every_version(
    "release ⌶",
    &["0.10.0", "0.100.0", "0.101.0", "1.0.0-alpha", "1.0.0-rc.2", "1.0.0-rc.10", "1.0.0"]
)]
#[case::of_a_minor("release 0.1⌶", &["0.10.0", "0.100.0", "0.101.0"])]
#[case::of_a_major("release 1.0⌶", &["1.0.0-alpha", "1.0.0-rc.2", "1.0.0-rc.10", "1.0.0"])]
fn versions_are_listed_in_their_order(
    #[case] line: &str,
    #[case] versions: &[&str],
    #[values(true, false)] by_prefix: bool,
) {
    let shell = Shell::new().with_source(
        "def releases [] { [0.101.0 0.100.0 0.10.0 1.0.0 1.0.0-rc.10 1.0.0-rc.2 1.0.0-alpha] }
         extern release [tag: string@releases]",
    );
    if by_prefix {
        shell.by_prefix().at(line).lists(versions);
    } else {
        shell.at(line).ranks(versions);
    }
}

/// A command is offered for the letters it begins with and for its initials, and not for
/// letters that are only scattered through a long name; and a name the user gave a command is
/// offered as the command it names.
#[rstest]
#[case::what_it_begins_with("selec⌶", &["selector"], &["swift-package-collection"])] // spellchecker:disable-line
#[case::its_initials("gcm⌶", &["git-commit-msg"], &[])]
#[case::the_command_an_alias_names("atool b⌶", &["atool build"], &["atool b"])]
fn a_command_is_found_by_how_it_is_typed(
    #[case] line: &str,
    #[case] offered: &[&str],
    #[case] not_offered: &[&str],
) {
    Shell::new()
        .with_source(
            "def selector [] {}
             def swift-package-collection [] {}
             def git-commit-msg [] {}
             def atool [] {}
             def 'atool build' [] {}
             def 'atool bench' [] {}
             alias 'atool b' = atool build",
        )
        .at(line)
        .includes(offered)
        .excludes(not_offered);
}

/// What a completer answers is listed in its order unless it asks for it to be sorted, and what
/// is typed ranks its answer either way.
#[rstest]
#[case::as_it_was_given("keep ⌶", &["beta", "alpha", "gamma"])]
#[case::sorted_when_it_asks("sorted ⌶", &["alpha", "beta", "gamma"])]
#[case::by_what_is_typed("keep a⌶", &["alpha", "beta", "gamma"])]
#[case::as_it_was_given_whatever_is_typed("fixed a⌶", &["beta", "alpha", "gamma"])]
#[case::a_column_as_the_answer("column a⌶", &["beta", "alpha", "gamma"])]
#[case::sorted_whatever_is_typed("sorted a⌶", &["alpha", "beta", "gamma"])]
fn a_completer_decides_the_order_of_its_answer(#[case] line: &str, #[case] listed: &[&str]) {
    Shell::new()
        .with_source(
            "def as-given [] { [beta alpha gamma] }
             def by-name [] { {options: {sort: true}, completions: [beta alpha gamma]} }
             def in-place [] { {options: {sort: false}, completions: [beta alpha gamma]} }
             def keep [word?: string@as-given] {}
             def fixed [word?: string@in-place] {}
             extern column [word?: string@in-place.value]
             def sorted [word?: string@by-name] {}",
        )
        .at(line)
        .lists(listed);
}

/// The commands of a command are offered by their whole name once the first word is typed, and
/// none of another; a word the command takes as a value is offered beside them as what it is.
#[test]
fn the_commands_of_a_command_are_offered_after_its_name() {
    let shell = Shell::new().with_files(&["fixes.txt"]).with_source(
        "def co [word?: string] {}
         def 'co fix' [] {}
         def 'co fetch-all' [] {}
         extern tool [command?: string@[checkout cherry]]
         extern 'tool checkout' []",
    );
    shell.at("co f⌶").offers(&["co fetch-all", "co fix"]);
    shell.at("str rep⌶").ranks(&["str replace"]);
    let kinds = shell.eval(
        "debug complete 'tool ch' | get shown | each {|offer| $'($offer.value):($offer.kind)' }
         | sort | str join ','",
    );
    assert_eq!(kinds, "checkout:command,cherry:value");
}

/// What may be written around a value comes after the values, and the options of one heading are
/// listed together, after those that have none, until a name is typed.
#[rstest]
#[case::operators("vcs log ⌶", &["main", "dev", "^"])]
#[case::headings("tool --⌶", &["--plain", "--json", "--yaml", "--loud", "--zero"])]
#[case::a_name_typed("tool --o⌶", &["--loud", "--json", "--zero"])]
fn a_list_has_an_order_to_read_it_in(#[case] line: &str, #[case] listed: &[&str]) {
    Shell::new()
        .with_source(
            "def refs [] { {options: {sort: false}, completions: [main dev]} }
             type revs = [('^')? from: string@refs ('..' to: string@refs)?]
             extern 'vcs log' [range: revs]
             # Output
             type output = (--json, --yaml)
             # Noise
             type noise = (--loud, --zero)
             extern tool [...output, ...noise, --plain]",
        )
        .at(line)
        .lists(listed);
}
