//! Completion delegation: completing part of a line as a command line of its own.
//!
//! Two things delegate. A command that runs another command (`sudo`, `env`, `timeout`, ...)
//! is listed in [`WRAPPERS`], which says how its own options are read and so where the
//! command it runs starts. A completer may also ask for it, by returning
//! `{delegate: {from: <int>}}`. Both end in [`complete`], which completes `buffer[from..]` the
//! way it would be completed if it were typed on a line by itself, and moves the spans of the
//! answer back onto the original line.

use crate::completions::{
    Context, Origin, SemanticSuggestion, Source, System,
    cache::{Names, SourceKey},
    completer::CompletionEngine,
    completion_common,
    custom_completions::{
        catch_completion_panic, engine_state_for_completion, panic_to_shell_error, report,
    },
    quote::Quote,
};
use nu_engine::eval_block_with_early_return;
use nu_protocol::{
    PipelineData, ShellError, Span, Value,
    debugger::WithoutDebug,
    engine::{Closure, StateWorkingSet},
};
use std::{borrow::Cow, sync::Arc};

/// How many delegations may nest. `sudo env FOO=1 timeout 5 git ch` is three deep; the limit
/// only stops a completer that delegates to the line it was given from running forever.
pub(crate) const MAX_DEPTH: usize = 8;

/// An external command that runs another command, and how to find that command.
///
/// Every wrapper reads options the way `getopt` does with a leading `+`: they end at the
/// first word that is not one (or at `--`), and everything after belongs to the wrapped
/// command. Within a cluster of short options (`-Eu root`) the first valued option takes the
/// rest of the cluster as its value, or the next word when nothing is left.
pub(crate) struct Wrapper {
    /// The program's name.
    name: &'static str,
    /// Short options that take a value: attached (`-uroot`) or as the next word (`-u root`).
    short_valued: &'static str,
    /// Short options whose value can only be attached (`-hHOST`), so the next word is never
    /// theirs.
    short_attached: &'static str,
    /// Long options that take a value as the next word (`--user root`). `--user=root` is a
    /// whole word, and is skipped whatever the option is.
    long_valued: &'static [&'static str],
    /// Short options that make the rest of the line something other than a command (`sudo -e`
    /// edits files).
    no_command: &'static str,
    /// Words that come before the command (`timeout 5`).
    positionals: usize,
    /// Whether `NAME=value` words come before the command.
    assignments: bool,
    /// Whether Nushell's own command of this name hides the program, so a call to it is an
    /// internal call that has to be recognised too (`exec`).
    shadowed_by_builtin: bool,
}

/// Every wrapper, with option grammars taken from the programs' manuals (GNU, BSD and uutils
/// where they differ: an option known to any of them is read, as the cost of misreading one
/// that is not an option is only a missed completion).
const WRAPPERS: &[Wrapper] = &[
    // sudo(8): `sudo [options] [VAR=value] [command [arg ...]]`.
    Wrapper {
        name: "sudo",
        short_valued: "aCcDgpRrTtUu",
        // `-h` is `--help` alone and `--host` with an attached value.
        short_attached: "h",
        long_valued: &[
            "auth-type",
            "close-from",
            "login-class",
            "chdir",
            "group",
            "host",
            "prompt",
            "chroot",
            "role",
            "type",
            "other-user",
            "command-timeout",
            "user",
        ],
        // -e edits files; -K, -V and -v run nothing.
        no_command: "eKVv",
        positionals: 0,
        assignments: true,
        shadowed_by_builtin: false,
    },
    // doas(1): `doas [-Lns] [-C config] [-u user] command [args]`.
    Wrapper {
        name: "doas",
        short_valued: "Cu",
        short_attached: "",
        long_valued: &[],
        no_command: "",
        positionals: 0,
        assignments: false,
        shadowed_by_builtin: false,
    },
    // env(1): `env [OPTION]... [-] [NAME=VALUE]... [COMMAND [ARG]...]`. Options come first, so
    // the first assignment ends them.
    Wrapper {
        name: "env",
        // -u unset, -C chdir, -S split-string; BSD -P altpath; uutils -a argv0, -f file.
        short_valued: "uCSPaf",
        short_attached: "",
        long_valued: &["unset", "chdir", "split-string", "argv0", "file"],
        no_command: "",
        positionals: 0,
        assignments: true,
        shadowed_by_builtin: false,
    },
    // nice(1): `nice [-n adjustment | -adjustment | --adjustment=N] [command [arg ...]]`.
    Wrapper {
        name: "nice",
        short_valued: "n",
        short_attached: "",
        long_valued: &["adjustment"],
        no_command: "",
        positionals: 0,
        assignments: false,
        shadowed_by_builtin: false,
    },
    // nohup(1): `nohup command [arg ...]`; its only options are --help and --version.
    Wrapper {
        name: "nohup",
        short_valued: "",
        short_attached: "",
        long_valued: &[],
        no_command: "",
        positionals: 0,
        assignments: false,
        shadowed_by_builtin: false,
    },
    // time(1): GNU `time [-apvV] [-f format] [-o file] command`, BSD `time [-al] [-h] [-p] [-o
    // file] utility`.
    Wrapper {
        name: "time",
        short_valued: "fo",
        short_attached: "",
        long_valued: &["format", "output"],
        no_command: "",
        positionals: 0,
        assignments: false,
        shadowed_by_builtin: false,
    },
    // timeout(1): `timeout [OPTION] DURATION COMMAND [ARG]...`.
    Wrapper {
        name: "timeout",
        short_valued: "ks",
        short_attached: "",
        long_valued: &["kill-after", "signal"],
        no_command: "",
        positionals: 1,
        assignments: false,
        shadowed_by_builtin: false,
    },
    // watch(1): `watch [options] command`. `-d` takes its optional value attached only.
    Wrapper {
        name: "watch",
        short_valued: "nqs",
        short_attached: "d",
        long_valued: &["interval", "equexit", "shotsdir"],
        no_command: "",
        positionals: 0,
        assignments: false,
        shadowed_by_builtin: false,
    },
    // xargs(1): `xargs [options] [command [initial-arguments]]`. GNU's `-e`, `-i` and `-l`
    // take their optional value attached only.
    Wrapper {
        name: "xargs",
        short_valued: "adEIJLnPRSs",
        short_attached: "eil",
        long_valued: &[
            "arg-file",
            "delimiter",
            "max-args",
            "max-procs",
            "max-chars",
            "process-slot-var",
        ],
        no_command: "",
        positionals: 0,
        assignments: false,
        shadowed_by_builtin: false,
    },
    // exec, as bash has it: `exec [-cl] [-a name] [command [arguments]]`. Nushell's `exec` is
    // a command of its own, so its calls are recognised too.
    Wrapper {
        name: "exec",
        short_valued: "a",
        short_attached: "",
        long_valued: &[],
        no_command: "",
        positionals: 0,
        assignments: false,
        shadowed_by_builtin: true,
    },
];

/// What reading one option word tells.
struct OptionWord<'w> {
    /// The option whose value the next word is, without its dashes.
    takes_next: Option<&'w str>,
    /// No command follows this option.
    ends_command: bool,
}

/// What the value of a wrapper's option is, when Nushell can list it. The value of an option
/// it cannot list is not a path either, so nothing is offered for it.
#[derive(Clone, Copy)]
pub(crate) enum OptionValue {
    Users,
    Groups,
    EnvNames,
    File,
    Directory,
}

impl OptionValue {
    /// Where the values are listed from.
    pub(crate) fn source(self) -> Source<'static> {
        match self {
            Self::Users => Source::System(System::Users),
            Self::Groups => Source::System(System::Groups),
            Self::EnvNames => Source::EnvVars,
            Self::File => Source::Paths { directories: false },
            Self::Directory => Source::Paths { directories: true },
        }
    }
}

/// Where the cursor is among a wrapper's words.
enum Scan<'w> {
    /// On the wrapped command, which starts at this word.
    Command(usize),
    /// On the value of this option (its name, without dashes).
    Value(&'w str),
    /// On the wrapper's other options, or the words that come before the command.
    Options,
}

impl Wrapper {
    /// The wrapper a program name denotes, ignoring its directory and extension.
    pub(crate) fn named(program: &str) -> Option<&'static Wrapper> {
        let stem = std::path::Path::new(program).file_stem()?.to_str()?;
        WRAPPERS.iter().find(|wrapper| wrapper.name == stem)
    }

    /// Whether Nushell's own command of this name hides the program.
    pub(crate) fn shadowed_by_builtin(&self) -> bool {
        self.shadowed_by_builtin
    }

    /// What the value of the option `name` (a letter or a long name) is.
    fn option_value(&self, name: &str) -> Option<OptionValue> {
        use OptionValue::*;
        Some(match (self.name, name) {
            ("sudo", "u" | "user" | "U" | "other-user") | ("doas", "u") => Users,
            ("sudo", "g" | "group") => Groups,
            ("sudo", "D" | "chdir" | "R" | "chroot") | ("env", "C" | "chdir") => Directory,
            ("env", "u" | "unset") => EnvNames,
            ("env", "f" | "file") | ("time", "o" | "output") | ("xargs", "a" | "arg-file") => File,
            _ => return None,
        })
    }

    /// Whether the words before a command may be `NAME=value` assignments that Nushell lists
    /// the variables of, as `env` takes them.
    pub(crate) fn lists_assignments(&self) -> bool {
        self.name == "env"
    }

    /// Read one option word (it starts with `-`).
    fn read_option<'w>(&self, word: &'w str) -> OptionWord<'w> {
        if let Some(long) = word.strip_prefix("--") {
            return OptionWord {
                takes_next: (!long.contains('=') && self.long_valued.contains(&long))
                    .then_some(long),
                ends_command: false,
            };
        }

        let mut read = OptionWord {
            takes_next: None,
            ends_command: false,
        };
        let cluster = word.strip_prefix('-').unwrap_or(word);
        for (at, option) in cluster.char_indices() {
            read.ends_command |= self.no_command.contains(option);
            let rest = &cluster[at + option.len_utf8()..];
            if self.short_attached.contains(option) {
                // The rest of the word is its value; the next word is not.
                break;
            }
            if self.short_valued.contains(option) {
                read.takes_next = rest
                    .is_empty()
                    .then(|| &cluster[at..at + option.len_utf8()]);
                break;
            }
        }
        read
    }

    /// Where the wrapped command starts among `words`, the wrapper's own arguments with the
    /// one under the cursor last: its index, or `None` when the cursor is still on the
    /// wrapper's options, their values, or the words that come before the command.
    pub(crate) fn command_start(&self, words: &[&str]) -> Option<usize> {
        match self.scan(words) {
            Scan::Command(start) => Some(start),
            Scan::Value(_) | Scan::Options => None,
        }
    }

    /// What the value is that the cursor, on the last of `words`, is typing: `Some(None)` for an
    /// option whose value Nushell cannot list, and `None` when the cursor is on no option's value.
    pub(crate) fn pending_value(&self, words: &[&str]) -> Option<Option<OptionValue>> {
        match self.scan(words) {
            Scan::Value(option) => Some(self.option_value(option)),
            Scan::Command(_) | Scan::Options => None,
        }
    }

    /// Read `words`, as [`Self::command_start`] and [`Self::pending_value`] tell.
    fn scan<'w>(&self, words: &[&'w str]) -> Scan<'w> {
        let Some(last) = words.len().checked_sub(1) else {
            return Scan::Options;
        };
        let mut options = true;
        let mut value_pending = None;
        let mut positionals = self.positionals;

        for (index, word) in words.iter().enumerate() {
            let before_command = if let Some(option) = value_pending.take() {
                if index == last {
                    return Scan::Value(option);
                }
                true
            } else if options && word.starts_with('-') {
                if *word == "--" {
                    options = false;
                } else {
                    let read = self.read_option(word);
                    value_pending = read.takes_next;
                    if read.ends_command {
                        return Scan::Options;
                    }
                }
                true
            } else if self.assignments && is_assignment(word) {
                options = false;
                true
            } else if positionals > 0 {
                positionals -= 1;
                options = false;
                true
            } else {
                false
            };

            if !before_command {
                return Scan::Command(index);
            }
            if index == last {
                return Scan::Options;
            }
        }
        Scan::Options
    }
}

/// Whether a word is `NAME=value`.
fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')
    })
}

/// What stands in for the local machine while a delegated line is completed: the
/// closures a completer handed over for the directories and the commands of another one.
#[derive(Clone, Default)]
pub(crate) struct Sources {
    /// `{|dir| ...}`: the names in a directory, directories ending in `/`.
    pub(crate) paths: Option<Arc<Closure>>,
    /// `{|| ...}`: the names of the commands.
    pub(crate) commands: Option<Arc<Closure>>,
    /// The quote of the string the delegated line is inside of (`ssh host 'cat f`), when it is
    /// inside one: what the line inserts has to be valid in it, as well as for the shell that
    /// reads the line.
    pub(crate) inside: Option<Quote>,
}

impl Sources {
    /// These sources, with whatever they leave unsaid taken from `inherited`.
    fn or(self, inherited: &Sources) -> Self {
        Self {
            paths: self.paths.or_else(|| inherited.paths.clone()),
            commands: self.commands.or_else(|| inherited.commands.clone()),
            inside: self.inside.or(inherited.inside),
        }
    }
}

/// The state a delegated line is completed under, carried by its [`Context`].
#[derive(Clone, Default)]
pub(crate) struct Delegation {
    /// How many delegations deep this is.
    pub(crate) depth: usize,
    pub(crate) sources: Sources,
    /// Whether the path being completed is read as it stands (`scp host:my file`), and so is not
    /// quoted for a shell on the other machine.
    pub(crate) literal: bool,
}

impl Delegation {
    /// Whether the line is for another machine: nothing local, such as the configured external
    /// completer or a declaration's own completers, knows what that machine has.
    pub(crate) fn is_remote(&self) -> bool {
        self.sources.paths.is_some() || self.sources.commands.is_some()
    }

    /// The entries of `dir` on the machine the line is for, or `None` when the local
    /// filesystem stands. A failing source offers nothing, rather than the wrong machine's files.
    pub(crate) fn directory_entries(&self, ctx: &Context, dir: &str) -> Option<Listed> {
        let closure = self.sources.paths.as_deref()?;
        Some(names_from(ctx, closure, &[dir]))
    }

    /// The names of the commands on the machine the line is for, or `None` when `PATH` stands.
    pub(crate) fn command_names(&self, ctx: &Context) -> Option<Listed> {
        let closure = self.sources.commands.as_deref()?;
        Some(names_from(ctx, closure, &[]))
    }
}

/// The names a source closure listed, and whether they are as it just listed them or as the
/// cache remembered them from an earlier request: another machine may have changed since.
#[derive(Default)]
pub(crate) struct Listed {
    pub(crate) names: Arc<[String]>,
    pub(crate) origin: Origin,
}

/// The names a source closure lists, as it was last asked within the cache's lifetime: another
/// machine is slow to ask, and typing a character more asks again. A closure is called with
/// `args` as strings.
///
/// A closure that fails offers nothing, and the failure is told to the user as the reason there
/// is nothing: it is the closure's own wording (`error make {msg: ...}`).
fn names_from(ctx: &Context, closure: &Closure, args: &[&str]) -> Listed {
    let key = SourceKey::new(closure, args);
    let (names, origin) = match ctx.cache.listed(&key, ctx.trace) {
        Some(kept) => (kept, Origin::Cached),
        None => {
            let args = args
                .iter()
                .map(|arg| Value::string(*arg, ctx.span))
                .collect();
            let names = list_names(ctx, closure, args);
            ctx.cache.remember_listed(key, names.clone());
            (names, Origin::Live)
        }
    };
    if let Some(failure) = &names.failure {
        ctx.notice.fail(failure.as_ref());
    }
    Listed {
        names: names.list,
        origin,
    }
}

/// Run a source closure for the names it lists; none, logged, when it fails.
fn list_names(ctx: &Context, closure: &Closure, args: Vec<Value>) -> Names {
    let listed = |list: Vec<String>| Names {
        list: list.into(),
        failure: None,
    };
    match run_closure(ctx, closure, args) {
        Ok(Value::List { vals, .. }) => listed(
            vals.into_iter()
                .filter_map(|name| name.coerce_into_string().ok())
                .filter(|name| !name.is_empty())
                .collect(),
        ),
        Ok(Value::String { val, .. }) => listed(val.lines().map(str::to_owned).collect()),
        Ok(other) => {
            report(format!(
                "a delegated source must return a list of names; got {}",
                other.get_type()
            ));
            Names::default()
        }
        Err(err) => {
            // An `error make` is the closure saying why it has nothing, and it is told to the
            // user as that; any other error is a fault of the closure.
            if !matches!(err, ShellError::Generic(_)) {
                report(format!("a delegated source failed: {err}"));
            }
            Names {
                list: Arc::default(),
                failure: Some(err.to_string().into()),
            }
        }
    }
}

/// Call `closure` with `args`, binding them to its parameters in order.
fn run_closure(ctx: &Context, closure: &Closure, args: Vec<Value>) -> Result<Value, ShellError> {
    let working_set = ctx.working_set;
    let block = working_set.get_block(closure.block_id).clone();
    let mut stack = ctx
        .stack
        .captures_to_stack_preserve_out_dest(closure.captures.clone());

    let parameters = block
        .signature
        .required_positional
        .iter()
        .chain(&block.signature.optional_positional);
    for (parameter, arg) in parameters.zip(args) {
        if let Some(var_id) = parameter.var_id {
            stack.add_var(var_id, arg);
        }
    }

    let engine_state = engine_state_for_completion(
        working_set,
        closure.block_id.get() < working_set.permanent_state.num_blocks(),
    );
    let span = ctx.span;
    match catch_completion_panic(|| {
        eval_block_with_early_return::<WithoutDebug>(
            engine_state.as_ref(),
            &mut stack,
            &block,
            PipelineData::empty(),
        )
        .and_then(|data| data.body.into_value(span))
    }) {
        Ok(result) => result,
        Err(payload) => Err(panic_to_shell_error(payload.as_ref(), span)),
    }
}

/// Complete `ctx.buffer[from..]` as a command line of its own, under `sources` (what the line
/// does not name is inherited from the delegation already in force). The spans of what comes
/// back are on the line `ctx` was given.
///
/// Each suggestion is marked as answered for a line delegated from another, keeping the
/// source that found it: `delegated: file`.
///
/// `None` declines: `from` is not a char boundary of the line, or the delegations nest too
/// deep.
pub(crate) fn complete(
    ctx: &Context,
    from: usize,
    sources: Sources,
) -> Option<Vec<SemanticSuggestion>> {
    let line = ctx.buffer.get(from..)?;
    let enclosing = ctx.delegation.cloned().unwrap_or_default();
    if enclosing.depth >= MAX_DEPTH {
        report(format!(
            "completion delegates more than {MAX_DEPTH} levels deep; giving up"
        ));
        return None;
    }

    let delegation = Delegation {
        depth: enclosing.depth + 1,
        sources: sources.or(&enclosing.sources),
        literal: false,
    };
    // A parsed file has the rest of the word under the cursor past it; the span of whatever
    // replaces the word has to cover it.
    let typed_end = ctx.offset + ctx.buffer.len();
    let untyped = (ctx.span.end > typed_end)
        .then(|| {
            ctx.working_set
                .get_span_contents(Span::new(typed_end, ctx.span.end))
        })
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .unwrap_or_default();

    let mut found =
        CompletionEngine::delegated(ctx, delegation).complete_program_line(line, untyped, from);
    mark_delegated(&mut found);
    Some(found)
}

/// Mark each suggestion as answered for a line delegated from another, keeping the source that
/// found it.
fn mark_delegated(found: &mut [SemanticSuggestion]) {
    for item in found {
        item.source = Some(Cow::Owned(match item.source.take() {
            Some(inner) => format!("delegated: {inner}"),
            None => "delegated".to_owned(),
        }));
    }
}

/// Complete `ctx.buffer[from..]` as a path on another machine, which `sources.paths` lists:
/// `scp host:dir/f` has `from` at the `d`. The spans of what comes back are on the line `ctx` was
/// given.
///
/// `None` declines: `from` is not a char boundary of the line, or the delegations nest too deep.
pub(crate) fn complete_path(
    ctx: &Context,
    from: usize,
    sources: Sources,
) -> Option<Vec<SemanticSuggestion>> {
    ctx.buffer.get(from..)?;
    let enclosing = ctx.delegation.cloned().unwrap_or_default();
    if enclosing.depth >= MAX_DEPTH {
        return None;
    }
    let delegation = Delegation {
        depth: enclosing.depth + 1,
        sources: sources.or(&enclosing.sources),
        literal: true,
    };

    let word = Span::new(ctx.offset + from, ctx.span.end.max(ctx.offset + from));
    let word_ctx = Context {
        delegation: Some(&delegation),
        ..ctx.token(word)
    };
    let mut found = completion_common::paths(&word_ctx, false).suggestions(&word_ctx);
    mark_delegated(&mut found);
    Some(found)
}

/// Whether `word` names a command Nushell defines itself rather than a program, so a wrapped
/// line starting with it must be read as a call to the program: `sudo ls` runs `/bin/ls`.
/// Custom commands and `extern` declarations keep their signatures.
pub(crate) fn names_builtin(working_set: &StateWorkingSet, word: &str) -> bool {
    use nu_protocol::engine::CommandType;

    working_set
        .find_decl(word.as_bytes())
        .is_some_and(|decl_id| {
            !matches!(
                working_set.get_decl(decl_id).command_type(),
                CommandType::Custom | CommandType::External
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(wrapper, words, expected)`: the cursor is on the last word.
    const CASES: &[(&str, &[&str], Option<usize>)] = &[
        ("sudo", &["gi"], Some(0)),
        ("sudo", &[""], Some(0)),
        ("sudo", &["-u", "root", "gi"], Some(2)),
        ("sudo", &["-u", "ro"], None),
        ("sudo", &["--user=root", "gi"], Some(1)),
        ("sudo", &["--user", "root", "gi"], Some(2)),
        ("sudo", &["-Eu", "root", "gi"], Some(2)),
        ("sudo", &["-Eu", "ro"], None),
        ("sudo", &["-uroot", "gi"], Some(1)),
        ("sudo", &["-hhost", "gi"], Some(1)),
        ("sudo", &["-E", "gi"], Some(1)),
        ("sudo", &["-E", "FOO=1", "gi"], Some(2)),
        ("sudo", &["--", "gi"], Some(1)),
        ("sudo", &["--back"], None),
        ("sudo", &["-"], None),
        ("sudo", &["-e", "file"], None),
        ("doas", &["-u", "root", "gi"], Some(2)),
        ("doas", &["-C", "conf", "-s", "gi"], Some(3)),
        ("doas", &["FOO=1"], Some(0)),
        ("env", &["A=1", "B=2", "gi"], Some(2)),
        ("env", &["A=1", "B"], Some(1)),
        ("env", &["A="], None),
        ("env", &["-u", "A", "gi"], Some(2)),
        ("env", &["-i", "-", "A=1", "gi"], Some(3)),
        ("env", &["-S", "a b", "gi"], Some(2)),
        ("nice", &["-n", "5", "git"], Some(2)),
        ("nice", &["-n5", "git"], Some(1)),
        ("nice", &["-10", "git"], Some(1)),
        ("nice", &["--adjustment=5", "git"], Some(1)),
        ("nice", &["-n", "5"], None),
        ("nohup", &["git"], Some(0)),
        ("time", &["-p", "git"], Some(1)),
        ("time", &["-o", "out", "git"], Some(2)),
        ("timeout", &["5", "git"], Some(1)),
        ("timeout", &["5"], None),
        ("timeout", &[""], None),
        ("timeout", &["-s", "KILL", "5", "git"], Some(3)),
        ("timeout", &["--kill-after", "1", "5", "git"], Some(3)),
        ("timeout", &["--kill-after=1", "5", "sudo"], Some(2)),
        ("watch", &["-n", "2", "git"], Some(2)),
        ("watch", &["-d", "git"], Some(1)),
        ("watch", &["-n2", "-t", "git"], Some(2)),
        ("xargs", &["-n", "1", "-I", "{}", "echo"], Some(4)),
        ("xargs", &["-0", "-P", "4", "rm"], Some(3)),
        ("xargs", &["-i", "echo"], Some(1)),
        ("xargs", &["--max-args", "1", "echo"], Some(2)),
        ("exec", &["-a", "name", "git"], Some(2)),
        ("exec", &["git"], Some(0)),
    ];

    #[test]
    fn wrapped_commands_start_where_the_wrapper_stops_reading_options() {
        for (name, words, expected) in CASES {
            let wrapper = Wrapper::named(name).expect("a listed wrapper");
            assert_eq!(
                wrapper.command_start(words),
                *expected,
                "{name} {}",
                words.join(" ")
            );
        }
    }

    #[test]
    fn a_program_name_is_matched_without_its_directory_or_extension() {
        for name in ["sudo", "/usr/bin/sudo", "sudo.exe"] {
            assert!(Wrapper::named(name).is_some(), "{name}");
        }
        for name in ["", "sudoedit", "git", "/"] {
            assert!(Wrapper::named(name).is_none(), "{name}");
        }
    }

    #[test]
    fn no_word_list_panics() {
        for wrapper in WRAPPERS {
            for words in [
                &[][..],
                &[""],
                &["-"],
                &["--"],
                &["--", "--"],
                &["-é", "é=1", "é"],
                &["="],
                &["-=", "=-"],
            ] {
                let _ = wrapper.command_start(words);
            }
        }
    }
}
