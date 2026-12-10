//! Values the system holds: the processes that run, the users and groups that exist, and the
//! environment a command can be given.
//!
//! What the system lists costs a system call or a directory lookup, so the lists are read at
//! most once in a while (see [`Timed`]) and every request narrows the same list again.

use crate::completions::{
    Candidates, Context, Detail, ENV_VAR_SOURCE, Order, SemanticSuggestion,
    host::lock,
    quote::{Quote, Spelling, quote},
    to_reedline_span,
};
use nu_protocol::{
    BuiltinTable, Filesize, FilesizeFormatter, SuggestionKind, Type,
    engine::{EngineState, Stack},
};
use nu_utils::time::Instant;
use reedline::Suggestion;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

/// What a source of system values lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum System {
    Processes,
    ProcessNames,
    Users,
    Groups,
    Owner,
    EnvAssignments,
}

impl System {
    pub(crate) const NAMES: [&'static str; 6] = [
        "processes",
        "process-names",
        "users",
        "groups",
        "owner",
        "env-assignments",
    ];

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

/// Filter and rank users: current shell user first, then `root`, then human accounts, and
/// system accounts only when `typed` starts like one.
fn sorted_users<'a>(accounts: &'a Accounts, typed: Option<&str>) -> Vec<&'a User> {
    let mut users: Vec<&User> = accounts
        .users
        .iter()
        .filter(|u| {
            !u.system
                || (typed.is_none() && u.name == "root")
                || accounts.me.as_deref() == Some(u.name.as_str())
                || typed.is_some_and(|t| names_like(t, &u.name))
        })
        .collect();
    users.sort_by_key(|u| {
        (
            accounts.me.as_deref() != Some(u.name.as_str()),
            u.name != "root",
            u.system,
            u.name.to_lowercase(),
        )
    });
    users
}

/// Raw `(value, description)` system items for `nu_completion::Catalog::system`.
pub(crate) fn list(
    table: BuiltinTable,
    engine_state: &EngineState,
    stack: &Stack,
) -> Option<Vec<(String, Option<String>)>> {
    match table {
        BuiltinTable::Users => {
            let accounts = ACCOUNTS.get(read_accounts);
            Some(
                sorted_users(&accounts, None)
                    .into_iter()
                    .map(|u| (u.name.clone(), u.full_name.clone()))
                    .collect(),
            )
        }
        BuiltinTable::Groups => Some(
            ACCOUNTS
                .get(read_accounts)
                .groups
                .iter()
                .filter(|g| !is_system_name(g))
                .map(|g| (g.clone(), None))
                .collect(),
        ),
        BuiltinTable::Processes => Some(
            PROCESSES
                .get(read_processes)
                .iter()
                .map(|p| (p.pid.to_string(), Some(p.name.clone())))
                .collect(),
        ),
        BuiltinTable::Env => Some(
            stack
                .get_env_var_names(engine_state)
                .into_iter()
                .map(|n| {
                    let desc = crate::completions::sources::config_doc(&n).map(|(f, _)| f);
                    (n, desc)
                })
                .collect(),
        ),
        BuiltinTable::Signals => Some(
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
        BuiltinTable::Hosts => Some(HOSTS.get(read_ssh_hosts).as_ref().clone()),
        BuiltinTable::Cwd | BuiltinTable::None => None,
    }
}

static HOSTS: Timed<Vec<(String, Option<String>)>> = Timed::new(Duration::from_secs(30));

fn read_ssh_hosts() -> Vec<(String, Option<String>)> {
    let Some(text) = nu_path::home_dir()
        .and_then(|home| std::fs::read_to_string(home.join(".ssh").join("config")).ok())
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("Host ")
            .or_else(|| trimmed.strip_prefix("host "))
        {
            for host in rest.split_whitespace() {
                if !host.contains(['*', '?']) && !host.starts_with('!') {
                    out.push((host.to_owned(), Some("ssh config host".into())));
                }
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

    /// The list read within its lifetime, or read now. It is read outside the lock, so that
    /// whoever asks meanwhile is not held up by the read (who may read it again).
    fn get(&self, read: impl FnOnce() -> T) -> Arc<T> {
        if let Some((read_at, list)) = lock(&self.kept).as_ref()
            && read_at.elapsed() < self.lifetime
        {
            return list.clone();
        }
        let list = Arc::new(read());
        *lock(&self.kept) = Some((Instant::now(), list.clone()));
        list
    }
}

static PROCESSES: Timed<Vec<Process>> = Timed::new(Duration::from_secs(2));
static ACCOUNTS: Timed<Accounts> = Timed::new(Duration::from_secs(300));

struct Process {
    pid: i32,
    name: String,
    command: String,
    memory: Option<u64>,
    own: bool,
}

fn read_processes() -> Vec<Process> {
    let me = current_uid();
    let mut found: Vec<Process> = nu_system::collect_proc(Duration::ZERO, true)
        .into_iter()
        .map(|p| Process {
            pid: p.pid(),
            name: p.name().to_owned(),
            command: p.command().to_owned(),
            memory: p.mem_size(),
            #[cfg(unix)]
            own: me.is_some() && p.user_id() == me,
            #[cfg(not(unix))]
            own: me.is_some(),
        })
        .collect();
    found.sort_by_key(|p| (!p.own, std::cmp::Reverse(p.pid)));
    found
}

#[cfg(unix)]
fn current_uid() -> Option<u32> {
    Some(nix::unistd::Uid::current().as_raw())
}

#[cfg(not(unix))]
fn current_uid() -> Option<u32> {
    None
}

fn system_suggestion(
    value: String,
    display_override: Option<String>,
    description: Option<String>,
    span: reedline::Span,
    ty: Type,
    append_whitespace: bool,
) -> SemanticSuggestion {
    SemanticSuggestion {
        suggestion: Suggestion {
            value,
            display_override,
            description,
            span,
            append_whitespace,
            ..Suggestion::default()
        },
        detail: Detail {
            kind: Some(SuggestionKind::Value(ty)),
            ..Detail::default()
        },
        ..Default::default()
    }
}

fn processes(ctx: &Context) -> Candidates {
    let numeric = !ctx.prefix.is_empty() && ctx.prefix.iter().all(u8::is_ascii_digit);
    let span = to_reedline_span(ctx.span, ctx.offset);
    let mut candidates = Candidates {
        order: Order::RankedThenGiven,
        ..Candidates::default()
    };

    for process in PROCESSES.get(read_processes).iter() {
        let shown = if numeric {
            format!("{}  {}", process.pid, process.name)
        } else {
            format!("{}  {}", process.name, process.pid)
        };
        let memory = process.memory.map(|bytes| {
            FilesizeFormatter::new()
                .precision(1)
                .format(Filesize::new(bytes.try_into().unwrap_or(i64::MAX)))
                .to_string()
        });
        let cmd = (process.command != process.name).then_some(process.command.as_str());
        let desc = [memory.as_deref(), cmd]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("  ");

        candidates.push_as(
            shown.clone(),
            system_suggestion(
                process.pid.to_string(),
                Some(shown),
                (!desc.is_empty()).then_some(desc),
                span,
                Type::Int,
                true,
            ),
        );
    }
    candidates
}

fn process_names(ctx: &Context) -> Candidates {
    let span = to_reedline_span(ctx.span, ctx.offset);
    let spelling = Spelling {
        inside: Quote::opened_by(&ctx.prefix_str()),
        ..Spelling::default()
    };
    let list = PROCESSES.get(read_processes);

    let mut names: Vec<(&str, bool, Vec<i32>)> = Vec::new();
    for p in list.iter().filter(|p| !p.name.is_empty()) {
        match names.iter_mut().find(|(n, ..)| *n == p.name) {
            Some((_, own, pids)) => {
                *own |= p.own;
                pids.push(p.pid);
            }
            None => names.push((&p.name, p.own, vec![p.pid])),
        }
    }
    names.sort_by_key(|(name, own, _)| (!own, name.to_lowercase()));

    let mut candidates = Candidates {
        order: Order::RankedThenGiven,
        ..Candidates::default()
    };
    for (name, _, pids) in names {
        let desc = match pids.as_slice() {
            [pid] => format!("process {pid}"),
            many => format!("{} processes", many.len()),
        };
        candidates.push_as(
            name,
            system_suggestion(
                quote(name, spelling).into_owned(),
                None,
                Some(desc),
                span,
                Type::String,
                true,
            ),
        );
    }
    candidates
}

#[derive(Default)]
struct Accounts {
    users: Vec<User>,
    groups: Vec<String>,
    me: Option<String>,
}

struct User {
    name: String,
    full_name: Option<String>,
    groups: Vec<String>,
    system: bool,
}

#[cfg(target_os = "macos")]
const FIRST_HUMAN_ID: u32 = 500;
#[cfg(all(unix, not(target_os = "macos")))]
const FIRST_HUMAN_ID: u32 = 1000;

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

    let mut accounts = Accounts {
        me: users
            .iter()
            .find(|u| **u.id() == me.as_raw())
            .map(|u| u.name().to_owned()),
        users: users
            .iter()
            .map(|u| {
                let id = **u.id();
                User {
                    name: u.name().to_owned(),
                    full_name: full_name(u.name()),
                    groups: u.groups().iter().map(|g| g.name().to_owned()).collect(),
                    system: is_system_name(u.name()) || (id != 0 && id < FIRST_HUMAN_ID),
                }
            })
            .collect(),
        groups: groups.iter().map(|g| g.name().to_owned()).collect(),
    };
    ensure_current_user(&mut accounts, me);
    accounts
}

#[cfg(all(unix, not(all(target_os = "android", target_pointer_width = "32"))))]
fn gecos_full_name(gecos: &std::ffi::CStr, login: &str) -> Option<String> {
    let comment = gecos.to_string_lossy();
    let name = comment.split(',').next()?.trim();
    (!name.is_empty() && !name.eq_ignore_ascii_case(login)).then(|| name.to_owned())
}

/// Populate `accounts.me` (and its user/primary-group entries if omitted by `/etc/passwd`) via
/// `getpwuid_r` / `getgrgid_r` so NSS, LDAP, and container accounts still rank the current user first.
#[cfg(all(unix, not(all(target_os = "android", target_pointer_width = "32"))))]
fn ensure_current_user(accounts: &mut Accounts, me: nix::unistd::Uid) {
    if accounts.me.is_some() {
        return;
    }
    let Ok(Some(user)) = nix::unistd::User::from_uid(me) else {
        return;
    };
    let primary_group = nix::unistd::Group::from_gid(user.gid)
        .ok()
        .flatten()
        .map(|g| g.name);
    if let Some(group) = &primary_group
        && !accounts.groups.iter().any(|existing| existing == group)
    {
        accounts.groups.push(group.clone());
    }
    let full = gecos_full_name(&user.gecos, &user.name);
    let login = user.name;
    if let Some(existing) = accounts.users.iter_mut().find(|u| u.name == login) {
        if let Some(group) = primary_group
            && !existing.groups.iter().any(|g| g == &group)
        {
            existing.groups.push(group);
        }
        if existing.full_name.is_none() {
            existing.full_name = full;
        }
    } else {
        let id = me.as_raw();
        accounts.users.push(User {
            system: is_system_name(&login) || (id != 0 && id < FIRST_HUMAN_ID),
            name: login.clone(),
            full_name: full,
            groups: primary_group.into_iter().collect(),
        });
    }
    accounts.me = Some(login);
}

#[cfg(all(unix, all(target_os = "android", target_pointer_width = "32")))]
fn ensure_current_user(_accounts: &mut Accounts, _me: nix::unistd::Uid) {}

#[cfg(not(unix))]
fn read_accounts() -> Accounts {
    Accounts::default()
}

#[cfg(all(unix, not(all(target_os = "android", target_pointer_width = "32"))))]
fn full_name(login: &str) -> Option<String> {
    let user = nix::unistd::User::from_name(login).ok()??;
    gecos_full_name(&user.gecos, login)
}

#[cfg(all(unix, all(target_os = "android", target_pointer_width = "32")))]
fn full_name(_login: &str) -> Option<String> {
    None
}

fn users(ctx: &Context) -> Candidates {
    let span = to_reedline_span(ctx.span, ctx.offset);
    let typed = ctx.prefix_str();
    let accounts = ACCOUNTS.get(read_accounts);
    let mut candidates = Candidates {
        order: Order::RankedThenGiven,
        ..Candidates::default()
    };
    for user in sorted_users(&accounts, Some(&typed)) {
        candidates.push_as(
            user.name.as_str(),
            system_suggestion(
                user.name.clone(),
                None,
                user.full_name.clone(),
                span,
                Type::String,
                true,
            ),
        );
    }
    candidates
}

fn groups(ctx: &Context) -> Candidates {
    let span = to_reedline_span(ctx.span, ctx.offset);
    let typed = ctx.prefix_str();
    let accounts = ACCOUNTS.get(read_accounts);

    let mine: &[String] = accounts
        .users
        .iter()
        .find(|u| Some(&u.name) == accounts.me.as_ref())
        .map_or(&[], |u| &u.groups);
    let mut groups: Vec<&String> = accounts
        .groups
        .iter()
        .filter(|name| !is_system_name(name) || names_like(&typed, name))
        .collect();
    groups.sort_by_key(|name| (!mine.contains(name), name.to_lowercase()));
    groups.dedup();

    let mut candidates = Candidates {
        order: Order::RankedThenGiven,
        ..Candidates::default()
    };
    for name in groups {
        candidates.push_as(
            name.as_str(),
            system_suggestion(name.clone(), None, None, span, Type::String, true),
        );
    }
    candidates
}

fn names_like(typed: &str, name: &str) -> bool {
    name.get(..typed.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(typed))
}

fn owner(ctx: &Context) -> Candidates {
    let Some(colon) = ctx.prefix.iter().position(|&byte| byte == b':') else {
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
        needle: Some(group.prefix_str().into_owned()),
        ..groups(&group)
    }
}

fn env_assignments(ctx: &Context) -> Candidates {
    let span = to_reedline_span(ctx.span, ctx.offset);
    let mut candidates = Candidates::default();
    for name in ctx.stack.get_env_var_names(ctx.working_set.permanent_state) {
        if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
            candidates.push(system_suggestion(
                format!("{name}="),
                None,
                None,
                span,
                Type::String,
                false,
            ));
        }
    }
    candidates
}
