//! Values the system holds: the processes that run, the users and groups that exist, and the
//! environment a command can be given.
//!
//! What the system lists costs a system call or a directory lookup, so the lists are read at
//! most once in a while (see [`Timed`]) and every request narrows the same list again.

use crate::completions::{
    Candidates, Context, ENV_VAR_SOURCE, SemanticSuggestion,
    quote::{Quote, Spelling, quote},
    to_reedline_span,
};
use nu_protocol::{Filesize, FilesizeFormatter, SuggestionKind, Type};
use nu_utils::time::Instant;
use reedline::Suggestion;
use std::{
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

/// What a source of system values lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum System {
    /// The running processes, by id; their names are matched too.
    Processes,
    /// The names of the running processes.
    ProcessNames,
    /// The users.
    Users,
    /// The groups.
    Groups,
    /// `user[:group]`, as `chown` takes it: the groups once a `:` is typed.
    Owner,
    /// `NAME=` for each variable of the environment, as `env` takes them.
    EnvAssignments,
}

impl System {
    /// The names a completer gives in `{builtin: <name>}` to have the engine list them.
    pub(crate) const NAMES: [&'static str; 6] = [
        "processes",
        "process-names",
        "users",
        "groups",
        "owner",
        "env-assignments",
    ];

    /// The kind a completer names in `{builtin: <name>}`.
    pub(crate) fn named(name: &str) -> Option<Self> {
        Some(match name {
            "processes" => Self::Processes,
            "process-names" => Self::ProcessNames,
            "users" => Self::Users,
            "groups" => Self::Groups,
            "owner" => Self::Owner,
            "env-assignments" => Self::EnvAssignments,
            _ => return None,
        })
    }

    /// What suggestions of this kind report as their source.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Processes | Self::ProcessNames => "process",
            Self::Users => "user",
            Self::Groups => "group",
            Self::Owner => "user or group",
            Self::EnvAssignments => ENV_VAR_SOURCE,
        }
    }
}

/// Raw `(value, description)` system items for `nu_completion::Catalog::system`.
pub(crate) fn list(
    kind: &str,
    engine_state: &nu_protocol::engine::EngineState,
    stack: &nu_protocol::engine::Stack,
) -> Option<Vec<(String, Option<String>)>> {
    match kind {
        "users" => Some(
            ACCOUNTS
                .get(read_accounts)
                .users
                .iter()
                .filter(|u| !u.system || u.name == "root")
                .map(|u| (u.name.clone(), u.full_name.clone()))
                .collect(),
        ),
        "groups" => Some(
            ACCOUNTS
                .get(read_accounts)
                .groups
                .iter()
                .filter(|g| !is_system_name(g))
                .map(|g| (g.clone(), None))
                .collect(),
        ),
        "processes" | "pids" => Some(
            PROCESSES
                .get(read_processes)
                .iter()
                .map(|p| (p.pid.to_string(), Some(p.name.clone())))
                .collect(),
        ),
        "env" => Some(
            stack
                .get_env_var_names(engine_state)
                .into_iter()
                .map(|n| {
                    let desc = crate::completions::sources::config_doc(&n).map(|(f, _)| f);
                    (n, desc)
                })
                .collect(),
        ),
        "env-assign" => Some(
            stack
                .get_env_var_names(engine_state)
                .into_iter()
                .map(|n| (format!("{n}="), None))
                .collect(),
        ),
        "signals" => Some(
            [
                ("TERM", "Terminate cleanly (15)"),
                ("KILL", "Kill immediately (9)"),
                ("INT", "Interrupt (2)"),
                ("HUP", "Hangup / reload (1)"),
                ("QUIT", "Quit with core dump (3)"),
                ("USR1", "User-defined signal 1"),
                ("USR2", "User-defined signal 2"),
                ("STOP", "Stop process"),
                ("CONT", "Continue stopped process"),
            ]
            .into_iter()
            .map(|(s, d)| (s.to_owned(), Some(d.to_owned())))
            .collect(),
        ),
        "hosts" => Some(HOSTS.get(read_ssh_hosts).as_ref().clone()),
        _ => None,
    }
}

static HOSTS: Timed<Vec<(String, Option<String>)>> = Timed::new(Duration::from_secs(30));

fn read_ssh_hosts() -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    let Some(home) = nu_path::home_dir() else {
        return out;
    };
    let Ok(text) = std::fs::read_to_string(home.join(".ssh").join("config")) else {
        return out;
    };
    for line in text.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed
            .strip_prefix("Host ")
            .or_else(|| trimmed.strip_prefix("host "))
        else {
            continue;
        };
        for host in rest.split_whitespace() {
            if !host.contains('*') && !host.contains('?') && !host.starts_with('!') {
                out.push((host.to_owned(), Some("ssh config host".into())));
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// The candidates of `kind` for the token `ctx` describes.
pub(crate) fn candidates(kind: System, ctx: &Context) -> Candidates {
    match kind {
        System::Processes => processes(ctx),
        System::ProcessNames => process_names(ctx),
        System::Users => users(ctx),
        System::Groups => groups(ctx),
        System::Owner => owner(ctx),
        System::EnvAssignments => env_assignments(ctx),
    }
}

/// A list read from the system, kept for a while after it was read.
struct Timed<T> {
    lifetime: Duration,
    kept: Mutex<Option<(Instant, Arc<T>)>>,
}

impl<T> Timed<T> {
    const fn new(lifetime: Duration) -> Self {
        Self {
            lifetime,
            kept: Mutex::new(None),
        }
    }

    /// The list, read with `read` when it is older than its lifetime. A request that comes in
    /// while another reads waits for it rather than reading the list again.
    fn get(&self, read: impl FnOnce() -> T) -> Arc<T> {
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((read_at, list)) = kept.as_ref()
            && read_at.elapsed() < self.lifetime
        {
            return list.clone();
        }
        let list = Arc::new(read());
        *kept = Some((Instant::now(), list.clone()));
        list
    }
}

/// How long the process list is reused: a process that has just started is found by the next
/// keystroke, and typing a name does not list the processes again for each letter.
static PROCESSES: Timed<Vec<Process>> = Timed::new(Duration::from_secs(2));
/// How long the users and groups are reused. Accounts are rarely made or removed.
static ACCOUNTS: Timed<Accounts> = Timed::new(Duration::from_secs(300));

/// A running process.
struct Process {
    pid: i32,
    name: String,
    command: String,
    /// Resident memory, in bytes.
    memory: Option<u64>,
    /// Whether the user running the shell owns it, and so can signal it.
    own: bool,
}

/// The running processes, those of the user first, the newest of each first: a process started
/// a moment ago is the likelier one to be stopped.
fn read_processes() -> Vec<Process> {
    let me = current_uid();
    let mut found: Vec<Process> = nu_system::collect_proc(Duration::ZERO, true)
        .into_iter()
        .map(|process| Process {
            pid: process.pid(),
            name: process.name().to_owned(),
            command: process.command().to_owned(),
            memory: process.mem_size(),
            #[cfg(unix)]
            own: me.is_some() && process.user_id() == me,
            #[cfg(not(unix))]
            own: me.is_some(),
        })
        .collect();
    found.sort_by_key(|process| (!process.own, std::cmp::Reverse(process.pid)));
    found
}

/// The id of the user running the shell.
#[cfg(unix)]
fn current_uid() -> Option<u32> {
    Some(nix::unistd::Uid::current().as_raw())
}

#[cfg(not(unix))]
fn current_uid() -> Option<u32> {
    None
}

/// The processes by id, with the name beside it: the id is what is inserted, and either is
/// what is typed to find it. Whichever the typed text starts like leads the line, so the part
/// that matched is the first thing read.
fn processes(ctx: &Context) -> Candidates {
    let numeric = !ctx.prefix.is_empty() && ctx.prefix.iter().all(u8::is_ascii_digit);
    let span = to_reedline_span(ctx.span, ctx.offset);
    let mut candidates = Candidates {
        ordered: true,
        ..Candidates::default()
    };

    for process in PROCESSES.get(read_processes).iter() {
        let shown = match numeric {
            true => format!("{}  {}", process.pid, process.name),
            false => format!("{}  {}", process.name, process.pid),
        };
        let memory = process.memory.map(|bytes| {
            FilesizeFormatter::new()
                .precision(1)
                .format(Filesize::new(bytes.try_into().unwrap_or(i64::MAX)))
                .to_string()
        });
        // The command line says what the name does not; without one it only repeats it.
        let description = (process.command != process.name).then_some(process.command.as_str());
        let description = [memory.as_deref(), description]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("  ");

        candidates.push_as(
            shown.clone(),
            SemanticSuggestion {
                suggestion: Suggestion {
                    value: process.pid.to_string(),
                    display_override: Some(shown),
                    description: (!description.is_empty()).then_some(description),
                    span,
                    append_whitespace: true,
                    ..Suggestion::default()
                },
                kind: Some(SuggestionKind::Value(Type::Int)),
                ..Default::default()
            },
        );
    }
    candidates
}

/// The names of the running processes, those of the user first, each once.
fn process_names(ctx: &Context) -> Candidates {
    let span = to_reedline_span(ctx.span, ctx.offset);
    let spelling = Spelling {
        inside: Quote::opened_by(&ctx.prefix_str()),
        ..Spelling::default()
    };
    let list = PROCESSES.get(read_processes);

    // Per name: whether the user owns one, and the ids.
    let mut names: Vec<(&str, bool, Vec<i32>)> = Vec::new();
    for process in list.iter().filter(|process| !process.name.is_empty()) {
        match names.iter_mut().find(|(name, ..)| *name == process.name) {
            Some((_, own, pids)) => {
                *own |= process.own;
                pids.push(process.pid);
            }
            None => names.push((&process.name, process.own, vec![process.pid])),
        }
    }
    names.sort_by_key(|(name, own, _)| (!own, name.to_lowercase()));

    let mut candidates = Candidates {
        ordered: true,
        ..Candidates::default()
    };
    for (name, _, pids) in names {
        let description = match pids.as_slice() {
            [pid] => format!("process {pid}"),
            many => format!("{} processes", many.len()),
        };
        candidates.push_as(
            name,
            SemanticSuggestion {
                suggestion: Suggestion {
                    value: quote(name, spelling).into_owned(),
                    description: Some(description),
                    span,
                    append_whitespace: true,
                    ..Suggestion::default()
                },
                kind: Some(SuggestionKind::Value(Type::String)),
                ..Default::default()
            },
        );
    }
    candidates
}

/// The users and groups of the system.
#[derive(Default)]
struct Accounts {
    users: Vec<User>,
    /// The names of the groups.
    groups: Vec<String>,
    /// The name of the user running the shell.
    me: Option<String>,
}

struct User {
    name: String,
    /// What the account is called beside its login, such as `Ada Lovelace`.
    full_name: Option<String>,
    /// The names of the groups the user is in.
    groups: Vec<String>,
    /// Whether the account is for the system's own use, not a person's.
    system: bool,
}

/// The lowest id of an account a person made.
#[cfg(target_os = "macos")]
const FIRST_HUMAN_ID: u32 = 500;
#[cfg(not(target_os = "macos"))]
const FIRST_HUMAN_ID: u32 = 1000;

/// Whether a name belongs to the system's own accounts and groups: they are many, and none is
/// wanted until the typed text asks for one.
fn is_system_name(name: &str) -> bool {
    name.starts_with('_') || name.starts_with("com.apple.")
}

#[cfg(unix)]
fn read_accounts() -> Accounts {
    let me = nix::unistd::Uid::current();
    let users = sysinfo::Users::new_with_refreshed_list().ok();
    let users: &[sysinfo::User] = users.as_deref().unwrap_or_default();
    let groups = sysinfo::Groups::new_with_refreshed_list().ok();
    let groups: &[sysinfo::Group] = groups.as_deref().unwrap_or_default();

    Accounts {
        me: users
            .iter()
            .find(|user| **user.id() == me.as_raw())
            .map(|user| user.name().to_owned()),
        users: users
            .iter()
            .map(|user| {
                let id = **user.id();
                User {
                    name: user.name().to_owned(),
                    full_name: full_name(user.name()),
                    groups: user
                        .groups()
                        .iter()
                        .map(|group| group.name().to_owned())
                        .collect(),
                    system: is_system_name(user.name()) || (id != 0 && id < FIRST_HUMAN_ID),
                }
            })
            .collect(),
        groups: groups.iter().map(|group| group.name().to_owned()).collect(),
    }
}

#[cfg(not(unix))]
fn read_accounts() -> Accounts {
    Accounts::default()
}

/// What the account database calls the user besides the login, if it says.
#[cfg(all(unix, not(all(target_os = "android", target_pointer_width = "32"))))]
fn full_name(login: &str) -> Option<String> {
    let user = nix::unistd::User::from_name(login).ok()??;
    // The first field of the comment is the name; the rest is an office and phone numbers.
    let comment = user.gecos.to_string_lossy();
    let name = comment.split(',').next()?.trim();
    (!name.is_empty() && !name.eq_ignore_ascii_case(login)).then(|| name.to_owned())
}

#[cfg(all(unix, all(target_os = "android", target_pointer_width = "32")))]
fn full_name(_login: &str) -> Option<String> {
    None
}

/// The users: the one running the shell first, then root, then the other people. The system's
/// own accounts are listed once the typed text starts like one.
fn users(ctx: &Context) -> Candidates {
    let span = to_reedline_span(ctx.span, ctx.offset);
    let typed = ctx.prefix_str();
    let accounts = ACCOUNTS.get(read_accounts);

    let mut users: Vec<&User> = accounts
        .users
        .iter()
        .filter(|user| {
            !user.system
                || Some(&user.name) == accounts.me.as_ref()
                || names_like(&typed, &user.name)
        })
        .collect();
    let rank = |user: &User| {
        (
            Some(&user.name) != accounts.me.as_ref(),
            user.name != "root",
            user.system,
            user.name.to_lowercase(),
        )
    };
    users.sort_by_key(|user| rank(user));

    let mut candidates = Candidates {
        ordered: true,
        ..Candidates::default()
    };
    for user in users {
        candidates.push_as(
            user.name.as_str(),
            SemanticSuggestion {
                suggestion: Suggestion {
                    value: user.name.clone(),
                    description: user.full_name.clone(),
                    span,
                    append_whitespace: true,
                    ..Suggestion::default()
                },
                kind: Some(SuggestionKind::Value(Type::String)),
                ..Default::default()
            },
        );
    }
    candidates
}

/// The groups: those of the user running the shell first.
fn groups(ctx: &Context) -> Candidates {
    let span = to_reedline_span(ctx.span, ctx.offset);
    let typed = ctx.prefix_str();
    let accounts = ACCOUNTS.get(read_accounts);

    let mine: &[String] = accounts
        .users
        .iter()
        .find(|user| Some(&user.name) == accounts.me.as_ref())
        .map_or(&[], |user| &user.groups);
    let mut groups: Vec<&String> = accounts
        .groups
        .iter()
        .filter(|name| !is_system_name(name) || names_like(&typed, name))
        .collect();
    groups.sort_by_key(|name| (!mine.contains(name), name.to_lowercase()));
    groups.dedup();

    let mut candidates = Candidates {
        ordered: true,
        ..Candidates::default()
    };
    for name in groups {
        candidates.push_as(
            name.as_str(),
            SemanticSuggestion {
                suggestion: Suggestion {
                    value: name.clone(),
                    span,
                    append_whitespace: true,
                    ..Suggestion::default()
                },
                kind: Some(SuggestionKind::Value(Type::String)),
                ..Default::default()
            },
        );
    }
    candidates
}

/// Whether the typed text asks for the system account or group `name`: the name starts with it,
/// ignoring case as the account databases do.
fn names_like(typed: &str, name: &str) -> bool {
    name.get(..typed.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(typed))
}

/// `user[:group]`: the users, and the groups for the text after a `:`.
fn owner(ctx: &Context) -> Candidates {
    let Some(colon) = ctx.prefix.iter().position(|&byte| byte == b':') else {
        // A user may go on with `:group`, so no space follows one.
        let mut users = users(ctx);
        for (_, user) in &mut users.items {
            user.suggestion.append_whitespace = false;
        }
        return users;
    };
    let group_start = colon + 1;
    let group = Context {
        span: nu_protocol::Span::new(
            (ctx.span.start + group_start).min(ctx.span.end),
            ctx.span.end,
        ),
        prefix: &ctx.prefix[group_start..],
        ..*ctx
    };
    Candidates {
        // The token is `user:typed`; only what follows the colon is matched.
        needle: Some(group.prefix_str().into_owned()),
        ..groups(&group)
    }
}

/// `NAME=` for each variable of the environment that can be assigned in a command line.
fn env_assignments(ctx: &Context) -> Candidates {
    let span = to_reedline_span(ctx.span, ctx.offset);
    let mut names = ctx.stack.get_env_var_names(ctx.working_set.permanent_state);
    names.retain(|name| !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_'));

    let mut candidates = Candidates::default();
    for name in names {
        candidates.push(SemanticSuggestion {
            suggestion: Suggestion {
                value: format!("{name}="),
                span,
                ..Suggestion::default()
            },
            kind: Some(SuggestionKind::Value(Type::String)),
            ..Default::default()
        });
    }
    candidates
}
