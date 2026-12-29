use std::{
    cell::LazyCell,
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
};

use crate::completions::{Candidates, Context, delegation::Listed, to_reedline_span};
use nu_protocol::{
    Category, CompareTypes, DeclId, Record, Span, SuggestionKind, Type, Value,
    ast::Expr,
    engine::{Command, CommandType, StateWorkingSet},
};
use nu_utils::IgnoreCaseExt;

use super::{
    SemanticSuggestion,
    cache::PathEntries,
    completion_options::NuMatcher,
    quote::{Spelling, quote},
    rank::{FITS, MISFITS},
    usage::Used,
};

pub use nu_parser::cursor::CommandScope;

/// The offer of the command `decl_id`, by the `name` it is called.
fn declared(
    name: String,
    working_set: &StateWorkingSet,
    decl_id: DeclId,
    span: reedline::Span,
) -> SemanticSuggestion {
    let command = working_set.get_decl(decl_id);
    let kind = SuggestionKind::Command(command.command_type(), Some(decl_id));
    SemanticSuggestion::new(name, kind, span).described(command.description().to_owned())
}

/// The offer of a program named `name`.
fn program(name: String, span: reedline::Span) -> SemanticSuggestion {
    let kind = SuggestionKind::Command(CommandType::External, None);
    SemanticSuggestion::new(name, kind, span)
}

/// The files of the directories of the `PATH`.
pub(crate) fn executable_files(context: &Context) -> Arc<PathEntries> {
    // A directory that `PATH` names twice, as each shell in a shell may add its own to it, has
    // nothing to add the second time.
    let mut seen = HashSet::new();
    let engine_state = context.working_set.permanent_state;
    let path = nu_engine::env::path_str(engine_state, &context.stack, Span::unknown());
    let dirs: Vec<PathBuf> = std::env::split_paths(&path.unwrap_or_default())
        .map(nu_path::expand_tilde)
        .filter(|dir| seen.insert(dir.clone()))
        .collect();
    context.cache.path_entries(&dirs, context.trace.as_ref())
}

/// The name the program in the file `file` of the `PATH` is run by: Windows runs `cargo.exe`
/// as `cargo`, by its name without the extension that makes it a program.
pub(crate) fn run_name(file: &str) -> &str {
    if cfg!(windows) {
        std::path::Path::new(file)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or(file)
    } else {
        file
    }
}

pub(crate) fn is_executable_command(path: impl AsRef<std::path::Path>) -> bool {
    let path = path.as_ref();

    is_executable::is_executable(path)
        || (cfg!(windows)
            && path.is_file()
            && path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("ps1")))
}

/// The `%` sigil can name a built-in even when a custom command or alias shadows it.
/// Use the same declarations for ordinary suggestions and missing-space repairs.
fn builtins<'a>(working_set: &'a StateWorkingSet<'_>) -> impl Iterator<Item = (&'a str, DeclId)> {
    let mut seen = HashSet::new();
    (0..working_set.num_decls())
        .rev()
        .map(DeclId::new)
        .filter_map(move |id| {
            let command = working_set.get_decl(id);
            (command.command_type() == CommandType::Builtin
                && command.signature().category != Category::Removed
                && seen.insert(command.name()))
            .then_some((command.name(), id))
        })
}

fn extends(name: &str, parent: &str, case_sensitive: bool) -> bool {
    let mut words = name.split_ascii_whitespace();
    parent.split_ascii_whitespace().all(|word| {
        words.next().is_some_and(|c| {
            if case_sensitive {
                c == word
            } else {
                c.eq_ignore_case(word)
            }
        })
    }) && words.next().is_some()
}

fn visible_internals(
    probe: &mut NuMatcher,
    context: &Context,
    quoted: bool,
    parents: &[&str],
) -> Vec<(String, SemanticSuggestion)> {
    let working_set = context.working_set;
    let span = to_reedline_span(context.span, context.offset);
    let (mut found, mut renames) = (Vec::new(), Vec::new());
    let typed = context.prefix_str();
    let spelling = Spelling::of_typed(&typed);
    // A command that is typed whole, with a word after it, is the one its subcommand is of, where
    // the call does not say already whose subcommands are asked for.
    let command = (typed.split_once(' '))
        .filter(|(name, _)| parents.is_empty() && working_set.find_decl(name.as_bytes()).is_some())
        .map(|(name, _)| name);
    let spell = |s: &str| {
        if quoted {
            quote(s, spelling).into_owned()
        } else {
            s.to_owned()
        }
    };

    // The traversal goes from the innermost scope out, so the first command of a name is the
    // one the name calls: a later one of the same name is shadowed, and is not offered beside it.
    let mut named = HashSet::new();
    let files = executable_files(context);
    let programs =
        LazyCell::new(|| HashSet::<_>::from_iter(files.iter().map(|(file, _)| run_name(file))));
    let cwd = LazyCell::new(|| working_set.permanent_state.cwd(Some(&context.stack)).ok());
    // A declaration says how a program is called, and not that it is there: on the `PATH`, or
    // where the path that names it says.
    let installed = |command: &str| {
        let program = command.split(' ').next().unwrap_or(command);
        match program.contains(std::path::is_separator) {
            true => (cwd.as_ref()).is_some_and(|cwd| cwd.join(program).exists()),
            false => programs.contains(program),
        }
    };
    working_set.traverse_commands(|name_bytes, declaration_id| {
        let is_of = |command: &str| {
            (name_bytes.strip_prefix(command.as_bytes())).is_some_and(|rest| rest.starts_with(b" "))
        };
        if !named.insert(name_bytes.to_vec()) || !command.is_none_or(is_of) {
            return;
        }
        let command = working_set.get_decl(declaration_id);
        if command.signature().category == Category::Removed {
            return;
        }
        let raw_name = String::from_utf8_lossy(name_bytes);
        if !parents.is_empty()
            && !parents
                .iter()
                .any(|p| extends(&raw_name, p, context.options.case_sensitive))
        {
            return;
        }
        let name = spell(&raw_name);
        let matched = probe.matches(&name);
        // A command that another took the name of is only called by its alias.
        let called = |id: &DeclId| {
            let name = working_set.get_decl(*id).name();
            working_set.find_decl(name.as_bytes()) == Some(*id)
        };
        if let Some(target) = renamed(command).filter(called) {
            renames.push((name, target, matched));
        } else if matched && (!command.is_known_external() || installed(&raw_name)) {
            found.push((
                name.clone(),
                declared(name, working_set, declaration_id, span),
            ));
        }
    });

    for (alias, target, matched) in renames {
        let at = match found
            .iter()
            .position(|(_, item)| matches!(item.detail.kind, Some(SuggestionKind::Command(_, Some(id))) if id == target))
        {
            Some(at) => at,
            None if matched => {
                let name = spell(working_set.get_decl(target).name());
                found.push((name.clone(), declared(name, working_set, target, span)));
                found.len() - 1
            }
            None => continue,
        };
        let (haystack, item) = &mut found[at];
        add_alias(item, &alias);
        if matched {
            *haystack = alias;
        }
    }
    found
}

fn add_alias(item: &mut SemanticSuggestion, alias: &str) {
    let shared = alias
        .split(' ')
        .zip(item.suggestion.value.split(' '))
        .take_while(|(w, cmd)| w == cmd)
        .count();
    let short = alias.split(' ').skip(shared).collect::<Vec<_>>().join(" ");
    let fields = item.detail.fields.get_or_insert_with(Record::new);
    let aliases = match fields.get("alias").and_then(|known| known.as_str().ok()) {
        Some(known) => format!("{known}, {short}"),
        None => short,
    };
    fields.insert("alias", Value::string(aliases, Span::unknown()));
}

pub(crate) fn fold_renames(found: &mut Vec<SemanticSuggestion>, working_set: &StateWorkingSet) {
    let target_of = |item: &SemanticSuggestion| -> Option<usize> {
        let by_decl = match item.detail.kind {
            Some(SuggestionKind::Command(_, Some(id))) if id.get() < working_set.num_decls() => {
                renamed(working_set.get_decl(id))
            }
            _ => None,
        };
        let by_desc = item
            .suggestion
            .description
            .as_deref()
            .and_then(|s| s.strip_prefix("alias: ").or(s.strip_prefix("alias for ")))
            .map(str::trim);
        if by_decl.is_none() && by_desc.is_none() {
            return None;
        }
        found.iter().position(|other| {
            let decl = match other.detail.kind {
                Some(SuggestionKind::Command(_, Some(id))) => Some(id),
                _ => None,
            };
            (by_decl.is_some() && decl == by_decl)
                || by_desc.is_some_and(|name| other.suggestion.value == name)
        })
    };
    let targets: Vec<Option<usize>> = found.iter().map(target_of).collect();
    if targets.iter().all(Option::is_none) {
        return;
    }
    let mut taken: Vec<Option<SemanticSuggestion>> =
        std::mem::take(found).into_iter().map(Some).collect();
    let mut aliases: Vec<Vec<String>> = vec![Vec::new(); taken.len()];
    for (at, &target) in targets.iter().enumerate() {
        if let (Some(target), Some(item)) = (target, &taken[at])
            && target != at
        {
            aliases[target].push(item.suggestion.value.clone());
        }
    }
    for at in 0..taken.len() {
        let place = targets[at].filter(|&t| t != at).unwrap_or(at);
        if place != at {
            taken[at] = None;
        }
        if let Some(mut command) = taken[place].take() {
            for alias in &aliases[place] {
                add_alias(&mut command, alias);
            }
            found.push(command);
        }
    }
}

fn renamed(command: &dyn Command) -> Option<DeclId> {
    match &command.as_alias()?.wrapped_call.expr {
        Expr::Call(call) if call.arguments.is_empty() => Some(call.decl_id),
        _ => None,
    }
}

/// The programs that match what is typed, each with what it is matched by: a program of the
/// `PATH` by the name it is run by, until what is typed goes on into the extension of its file.
fn external_commands(
    probe: &mut NuMatcher,
    context: &Context,
    internals: &[(String, SemanticSuggestion)],
) -> Vec<(String, SemanticSuggestion)> {
    // A limit below none is none.
    let maximum_results =
        usize::try_from(context.config().completions.external.max_results).unwrap_or(0);
    let span = to_reedline_span(context.span, context.offset);
    let mut seen: HashSet<&str> = HashSet::new();
    let mut out = Vec::new();

    if let Some(Listed { names, origin }) =
        (context.delegation.as_ref()).and_then(|d| d.command_names(context))
    {
        for name in names.iter() {
            if seen.len() >= maximum_results {
                break;
            }
            if probe.matches(name) && seen.insert(name.as_str()) {
                let mut s = program(name.clone(), span);
                s.detail.origin = origin;
                out.push((name.clone(), s));
            }
        }
        return out;
    }

    let internal_names: HashSet<&str> = internals
        .iter()
        .map(|(_, s)| s.suggestion.value.as_str())
        .collect();
    let typed_extension = context.prefix_str().contains('.');
    let files = executable_files(context);
    for (file_name, file_path) in files.iter() {
        let matched_by = if typed_extension {
            file_name
        } else {
            run_name(file_name)
        };
        if seen.len() >= maximum_results
            || internal_names.contains(file_name)
            || seen.contains(file_name)
            || !probe.matches(matched_by)
            || !is_executable_command(&file_path)
        {
            continue;
        }
        seen.insert(file_name);
        out.push((matched_by.to_owned(), program(file_name.to_owned(), span)));
    }
    out
}

/// How each of `internals` fits what is piped into the word: one for this very type best, and one
/// the parser would not let take it worst. A group fits as its commands do, once one is named.
fn fitting(internals: &[(String, SemanticSuggestion)], context: &Context) -> HashMap<String, i32> {
    let working_set = context.working_set;
    let groups: HashSet<&str> = (internals.iter())
        .filter_map(|(name, _)| Some(name.rsplit_once(' ')?.0))
        .collect();
    let fit = |id: DeclId| {
        let takes = &working_set.get_signature_shared(id).input_output_types;
        let is_for = |piped: &Type| {
            !matches!(piped, Type::Any | Type::Nothing)
                && (takes.iter())
                    .any(|(input, _)| *input != Type::Any && piped.is_subtype_of(input))
        };
        let refuses = |piped: &Type| {
            !takes.is_empty() && takes.iter().all(|(input, _)| *input == Type::Nothing)
                || working_set.decl_output_type(id, Some(piped)).is_none()
        };
        let decl = working_set.get_decl(id);
        if context.piped().is_some_and(is_for) {
            Some(FITS)
        } else if !decl.is_known_external()
            && context.after_bar().is_some_and(refuses)
            && !groups.contains(decl.name())
        {
            Some(MISFITS)
        } else {
            None
        }
    };
    (internals.iter())
        .filter_map(|(haystack, item)| match item.detail.kind {
            Some(SuggestionKind::Command(_, Some(id))) => Some((haystack.clone(), fit(id)?)),
            _ => None,
        })
        .collect()
}

pub(crate) fn commands(
    scope: CommandScope,
    quoted: bool,
    parents: &[&str],
    context: &Context,
) -> Candidates {
    // A shell that is set to offer no programs offers none where one was not asked for.
    let scope = match scope {
        CommandScope::All if !context.config().completions.external.enable => {
            CommandScope::InternalsOnly
        }
        scope => scope,
    };
    let mut probe = NuMatcher::new(&context.prefix_str(), context.options);

    let internals = match scope {
        CommandScope::ExternalsOnly => Vec::new(),
        CommandScope::BuiltinsOnly => {
            let span = to_reedline_span(context.span, context.offset);
            builtins(context.working_set)
                .filter(|(name, _)| probe.matches(name))
                .map(|(name, id)| {
                    let item = declared(name.to_owned(), context.working_set, id, span);
                    (name.to_owned(), item)
                })
                .collect()
        }
        CommandScope::All | CommandScope::InternalsOnly => {
            visible_internals(&mut probe, context, quoted, parents)
        }
    };
    let externals = if scope.externals() {
        external_commands(&mut probe, context, &internals)
    } else {
        Vec::new()
    };

    let mut candidates = Candidates {
        used: Some(Used::Command),
        fits: match quoted {
            true => HashMap::new(),
            false => fitting(&internals, context),
        },
        ..Candidates::default()
    };
    for (haystack, suggestion) in internals {
        candidates.push_as(haystack, suggestion);
    }
    for (haystack, suggestion) in externals {
        candidates.push_as(haystack, suggestion);
    }
    if candidates.items.is_empty()
        && !quoted
        && let Some(split) = run_on(context, scope)
    {
        candidates.push_as(context.prefix_str().into_owned(), split);
    }
    candidates
}

/// The command that the word typed begins with, and then its first argument, where the space
/// between them was forgotten. A word that names something itself lacks no space, whether or not
/// it can be run where it is or is of the `scope` asked for, as what is offered is.
fn run_on(context: &Context, scope: CommandScope) -> Option<SemanticSuggestion> {
    let typed = context.prefix_str();
    // The words before the last are written as they are meant.
    let last = typed.rfind(char::is_whitespace).map_or(0, |at| at + 1);
    let files = executable_files(context);
    // A name can be both of a command and of the program it wraps: a sigil says which is meant.
    let named = |name: &str, scope: CommandScope| {
        if let Some(id) = context.working_set.find_decl(name.as_bytes()) {
            let command_type = context.working_set.get_decl(id).command_type();
            if scope.names(&command_type, true) {
                return Some(SuggestionKind::Command(command_type, Some(id)));
            }
        }
        (scope.externals()
            && files
                .iter()
                .any(|(file, _)| file == name || run_name(file) == name))
        .then_some(SuggestionKind::Command(CommandType::External, None))
    };
    if named(&typed, CommandScope::All).is_some() {
        return None;
    }
    let from = last + typed.get(last..)?.char_indices().nth(2)?.0;
    let (at, kind) = if scope == CommandScope::BuiltinsOnly {
        let (name, id) = builtins(context.working_set)
            .filter(|(name, _)| name.len() >= from && typed.starts_with(name))
            .max_by_key(|(name, _)| name.len())?;
        (
            name.len(),
            SuggestionKind::Command(CommandType::Builtin, Some(id)),
        )
    } else {
        let mut ends = typed[from..].char_indices().rev().map(|(at, _)| from + at);
        ends.find_map(|at| Some((at, named(&typed[..at], scope)?)))?
    };
    let (name, rest) = typed.split_at(at);
    super::taking::space_between(&context.offer("", kind), name, rest, &typed)
}
