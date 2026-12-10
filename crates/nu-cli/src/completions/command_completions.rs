use std::{collections::HashSet, path::PathBuf, sync::Arc};

use crate::completions::{Candidates, Context, Order, delegation::Listed, to_reedline_span};
use nu_protocol::{
    Category, CompareTypes, DeclId, Record, Span, SuggestionKind, Type, Value,
    ast::Expr,
    engine::{Command, CommandType, StateWorkingSet},
};
use nu_utils::IgnoreCaseExt;
use reedline::Suggestion;

use super::{
    Detail, SemanticSuggestion,
    cache::PathEntries,
    completion_options::NuMatcher,
    quote::{Quote, Spelling, quote},
    usage::Used,
};

pub use nu_parser::cursor::CommandScope;

fn command_suggestion(
    value: String,
    description: Option<String>,
    kind: SuggestionKind,
    span: reedline::Span,
) -> SemanticSuggestion {
    SemanticSuggestion {
        suggestion: Suggestion {
            value,
            description,
            span,
            append_whitespace: true,
            ..Suggestion::default()
        },
        detail: Detail {
            kind: Some(kind),
            ..Detail::default()
        },
        ..Default::default()
    }
}

/// The offer of the command `decl_id`, by the `name` it is called.
fn declared(
    name: String,
    working_set: &StateWorkingSet,
    decl_id: DeclId,
    span: reedline::Span,
) -> SemanticSuggestion {
    let command = working_set.get_decl(decl_id);
    let kind = SuggestionKind::Command(command.command_type(), Some(decl_id));
    command_suggestion(name, Some(command.description().to_owned()), kind, span)
}

/// The offer of a program named `name`.
fn program(name: String, span: reedline::Span) -> SemanticSuggestion {
    let kind = SuggestionKind::Command(CommandType::External, None);
    command_suggestion(name, None, kind, span)
}

pub(crate) fn scan_path_executables(
    engine_state: &nu_protocol::engine::EngineState,
    stack: &nu_protocol::engine::Stack,
    cache: Option<&super::cache::CacheView>,
    trace: Option<&super::trace::Trace>,
) -> Arc<PathEntries> {
    let dirs: Vec<PathBuf> = nu_engine::env::path_str(engine_state, stack, Span::unknown())
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    cache.map_or_else(
        || Arc::new(PathEntries::scan(&dirs)),
        |c| c.path_entries(&dirs, trace),
    )
}

pub(crate) fn executable_files(context: &Context) -> Arc<PathEntries> {
    scan_path_executables(
        context.working_set.permanent_state,
        context.stack,
        Some(context.cache),
        context.trace,
    )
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

fn builtins(probe: &mut NuMatcher<()>, context: &Context) -> Vec<SemanticSuggestion> {
    let working_set = context.working_set;
    let span = to_reedline_span(context.span, context.offset);
    let mut seen_names: HashSet<&str> = HashSet::new();

    (0..working_set.num_decls())
        .rev()
        .map(DeclId::new)
        .map(|declaration_id| (declaration_id, working_set.get_decl(declaration_id)))
        .filter(|(_, command)| {
            command.signature().category != Category::Removed
                && command.command_type() == CommandType::Builtin
                && seen_names.insert(command.name())
                && probe.check_match(command.name()).is_some()
        })
        .map(|(declaration_id, command)| {
            declared(command.name().to_owned(), working_set, declaration_id, span)
        })
        .collect()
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
    probe: &mut NuMatcher<()>,
    context: &Context,
    quoted: bool,
    parents: &[&str],
) -> Vec<(String, SemanticSuggestion)> {
    let working_set = context.working_set;
    let span = to_reedline_span(context.span, context.offset);
    let (mut found, mut renames) = (Vec::new(), Vec::new());
    let spelling = Spelling {
        inside: Quote::opened_by(context.prefix_str().as_ref()),
        ..Spelling::default()
    };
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
    working_set.traverse_commands(|name_bytes, declaration_id| {
        if !named.insert(name_bytes.to_vec()) {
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
        let matched = probe.check_match(&name).is_some();
        if let Some(target) = renamed(command) {
            renames.push((name, target, matched));
        } else if matched {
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
    probe: &mut NuMatcher<()>,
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
        context.delegation.and_then(|d| d.command_names(context))
    {
        for name in names.iter() {
            if seen.len() >= maximum_results {
                break;
            }
            if probe.check_match(name).is_some() && seen.insert(name.as_str()) {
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
            || probe.check_match(matched_by).is_none()
            || !is_executable_command(&file_path)
        {
            continue;
        }
        seen.insert(file_name);
        out.push((matched_by.to_owned(), program(file_name.to_owned(), span)));
    }
    out
}

fn taking(
    piped: &Type,
    internals: &[(String, SemanticSuggestion)],
    context: &Context,
) -> HashSet<String> {
    if matches!(piped, Type::Any | Type::Nothing) {
        return HashSet::new();
    }
    internals
        .iter()
        .filter_map(|(haystack, suggestion)| match suggestion.detail.kind {
            Some(SuggestionKind::Command(_, Some(decl_id))) => context
                .working_set
                .get_signature_shared(decl_id)
                .input_output_types
                .iter()
                .any(|(input, _)| *input != Type::Any && piped.is_subtype_of(input))
                .then(|| haystack.clone()),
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
    let mut probe = NuMatcher::<()>::new(context.prefix_str(), context.options, Order::Given);

    let internals = match scope {
        CommandScope::ExternalsOnly => Vec::new(),
        CommandScope::BuiltinsOnly => builtins(&mut probe, context)
            .into_iter()
            .map(|b| (b.suggestion.value.clone(), b))
            .collect(),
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
        fits: context
            .piped()
            .filter(|_| !quoted)
            .map_or_else(HashSet::new, |piped| taking(piped, &internals, context)),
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
        && let Some(split) = run_on(context, scope.externals())
    {
        candidates.push_as(context.prefix_str().into_owned(), split);
    }
    candidates
}

fn run_on(context: &Context, externals: bool) -> Option<SemanticSuggestion> {
    let typed = context.prefix_str();
    let files = externals.then(|| executable_files(context));
    let ends: Vec<usize> = typed.char_indices().skip(2).map(|(at, _)| at).collect();
    let (at, decl_id) = ends.into_iter().rev().find_map(|at| {
        let name = &typed[..at];
        match context.working_set.find_decl(name.as_bytes()) {
            Some(decl_id) => Some((at, Some(decl_id))),
            None => files
                .as_ref()
                .is_some_and(|f| {
                    f.iter()
                        .any(|(file, _)| file == name || run_name(file) == name)
                })
                .then_some((at, None)),
        }
    })?;
    let (name, rest) = typed.split_at(at);
    let kind = match decl_id {
        Some(id) => {
            SuggestionKind::Command(context.working_set.get_decl(id).command_type(), Some(id))
        }
        None => SuggestionKind::Command(CommandType::External, None),
    };
    let base = command_suggestion(
        String::new(),
        None,
        kind,
        to_reedline_span(context.span, context.offset),
    );
    super::taking::space_between(&base, name, rest, &typed)
}
