//! Bridge between `nu-completion` (`export complete`, `export syntax`, `@complete spec`,
//! shipped wrapper specs, world inventory, and `by <cmd>` dynamic providers) and Nushell's
//! completion engine + `completion` CLI commands.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, OnceLock};

use nu_completion::{
    Admission, Answer, Asked, Atom, Catalog, Found, Grammar, Inventory, Relation, Router, Spec,
    World,
};
use nu_engine::eval_ir_call;
use nu_parser::cursor::{self, Wants};
use nu_protocol::{
    PipelineData, Span, Value,
    engine::{EngineState, Stack, StateWorkingSet},
    ir,
};

/// Built-in wrapper command specs using the declarative completion language.
/// Every wrapper uses `posix-v1` / `posix-assign-v1` / `posix-numbers-v1` (options stop at the
/// first non-option word) and delegates its tail via `...command: command`.
const SHIPPED_SOURCES: &[&str] = &[
    "export complete [sudo] profile posix-assign-v1 [
        --auth-type(-a): text            # PAM authentication type
        --close-from(-C): text           # Close file descriptors >= num
        --login-class(-c): text          # BSD login class
        --chdir(-D): dir cwd             # Run command in directory
        --group(-g): groups              # Run command as group
        --host(-h)?: hosts               # Run command on host
        --prompt(-p): text               # Custom password prompt
        --chroot(-R): dir                # Change root directory
        --role(-r): text                 # SELinux role
        --type(-t): text                 # SELinux type
        --command-timeout(-T): text      # Command timeout
        --other-user(-U): users          # List another user's privileges
        --user(-u): users                # Run command as user
        --preserve-env(-E)               # Preserve user environment
        --set-home(-H)                   # Set HOME to target user's home
        --login(-i)                      # Run login shell
        --shell(-s)                      # Run shell
        --non-interactive(-n)            # Avoid prompting for password
        --reset-timestamp(-k)            # Invalidate cached credentials
        --remove-timestamp(-K)           # Remove timestamp file
        --validate(-v)                   # Update user's cached credentials
        --version(-V)                    # Print version
        --edit(-e)                       # Edit files instead of running a command
        --list(-l)                       # List user's privileges
        --background(-b)                 # Run command in background
        --askpass(-A)                    # Use helper program for password
        ...command: command
    ] where {
        terminal [--edit --remove-timestamp --version --validate]
    }",
    "export complete [doas] profile posix-v1 [
        -u: users                        # Run command as user
        -C: path                         # Check config file
        -L                               # Clear persisted authorizations
        -n                               # Non-interactive mode
        -s                               # Run shell
        ...command: command
    ]",
    "export complete [env] profile posix-assign-v1 [
        --unset(-u): env                 # Remove variable from environment
        --chdir(-C): dir cwd             # Change working directory
        --split-string(-S): text         # Process and split string into arguments
        --argv0(-a): text                # Pass argv[0]
        --file(-f): path                 # Read environment from file
        -P: text                         # Alternate PATH
        --ignore-environment(-i)         # Start with an empty environment
        --null(-0)                       # End each output line with NUL
        --debug(-v)                      # Print verbose information
        ...command: command
    ]",
    "export complete [nice] profile posix-numbers-v1 [
        --adjustment(-n): text           # Add integer to niceness
        ...command: command
    ]",
    "export complete [nohup] profile posix-v1 [
        ...command: command
    ]",
    "export complete [time] profile posix-v1 [
        --output(-o): path               # Write timing result to file
        --format(-f): text               # Specify output format
        --portability(-p)                # POSIX output format
        --verbose(-v)                    # Verbose output
        --append(-a)                     # Append to output file
        -l                               # Print rusage (BSD)
        -h                               # Human-readable output (BSD)
        ...command: command
    ]",
    "export complete [timeout] profile posix-v1 [
        --signal(-s): signals            # Signal to send on timeout
        --kill-after(-k): text           # Send KILL after duration
        --foreground                     # Allow command to read from TTY
        --preserve-status                # Exit with command's status
        --verbose(-v)                    # Diagnose to stderr any signal sent
        duration: text
        ...command: command
    ]",
    "export complete [watch] profile posix-v1 [
        --interval(-n): text             # Seconds to wait between updates
        --equexit(-q): text              # Exit when output unchanged for N cycles
        --shotsdir(-s): dir              # Screenshot directory
        --differences(-d)?: text         # Highlight differences between updates
        --no-title(-t)                   # Turn off header
        --color(-c)                      # Interpret ANSI color sequences
        --errexit(-e)                    # Freeze updates on command error
        --chgexit(-g)                    # Exit when output changes
        --exec(-x)                       # Pass command to exec instead of sh -c
        ...command: command
    ]",
    "export complete [xargs] profile posix-v1 [
        --arg-file(-a): path             # Read items from file
        --delimiter(-d): text            # Input delimiter
        -E: text                         # Logical EOF string
        -e?: text                        # Deprecated logical EOF
        -I: text                         # Replace string in initial arguments
        -i?: text                        # Deprecated replace string
        -J: text                         # BSD replace string
        --max-lines(-L): text            # Max nonblank input lines per command
        -l?: text                        # Deprecated max lines
        --max-args(-n): text             # Max arguments per command line
        --max-procs(-P): text            # Run up to max-procs processes at a time
        -R: text                         # Max replacements (BSD)
        --max-chars(-s): text            # Max characters per command line
        -S: text                         # Max replacement chars (BSD)
        --process-slot-var: env          # Set environment variable to slot number
        --null(-0)                       # Input items terminated by NUL
        --no-run-if-empty(-r)            # Do not run command if input is empty
        --verbose(-t)                    # Print command line before executing
        --interactive(-p)                # Prompt before running each command
        ...command: command
    ]",
    "export complete [exec] profile posix-v1 [
        -a: text                         # Pass name as argv[0]
        -c                               # Execute with an empty environment
        -l                               # Place a dash at the beginning of argv[0]
        ...command: command
    ]",
    "export complete [strace] profile posix-v1 [
        -e: text                         # Qualifying expression
        -o: path                         # Write trace output to file
        -p: processes                    # Attach to process ID
        -s: text                         # Maximum string size to print
        -f                               # Trace child processes
        -c                               # Count time, calls, and errors
        -t                               # Prefix each line with wall clock time
        ...command: command
    ]",
    "export complete [valgrind] profile posix-v1 [
        --tool: words [memcheck cachegrind callgrind helgrind drd massif dhat]
        --leak-check: words [no summary yes full]
        --log-file: path
        --verbose(-v)                    # Be more verbose
        --quiet(-q)                      # Run silently
        ...command: command
    ]",
];

static SHIPPED_SPECS: OnceLock<Vec<Arc<Spec>>> = OnceLock::new();

pub(crate) fn shipped_specs() -> &'static [Arc<Spec>] {
    SHIPPED_SPECS.get_or_init(|| {
        let none = |_: &str| -> Option<Arc<Grammar>> { None };
        SHIPPED_SOURCES
            .iter()
            .filter_map(|src| Spec::parse(src, &none).ok().map(Arc::new))
            .collect()
    })
}

/// Normalize a command head (stripping `^`, directory prefix, and `.exe` extension) when matching
/// specs like `/usr/bin/sudo`, `sudo.exe`, or `^watch`.
fn head_stem(head: &str) -> &str {
    let bare = head.trim_start_matches('^');
    Path::new(bare)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(bare)
}

/// True if a shipped wrapper spec matches `program` (ignoring leading `^`, directory, extension).
pub(crate) fn has_shipped_spec(program: &str) -> bool {
    if program.is_empty() || program.ends_with('/') || program.ends_with('\\') {
        return false;
    }
    let stem = head_stem(program);
    shipped_specs()
        .iter()
        .any(|s| s.route().first().is_some_and(|r| r == stem))
}

/// True if an `export complete` spec in scope covers `program`.
pub(crate) fn has_user_spec(working_set: &StateWorkingSet, program: &str) -> bool {
    let stem = head_stem(program);
    working_set
        .all_completion_exports()
        .into_iter()
        .any(|(_, id)| {
            (working_set.get_completion_export(id).as_spec())
                .and_then(|spec| spec.route().first().cloned())
                .is_some_and(|first| first == program || first == stem)
        })
}

/// Cap concurrent dynamic provider evaluations so non-cooperative providers cannot stack threads.
const PROVIDER_LIMIT: usize = 32;
/// How long the line editor waits for a provider; a script asking waits longer, see
/// [`crate::completions::host::patiently`].
const PROVIDER_BUDGET: std::time::Duration = std::time::Duration::from_millis(300);
static PROVIDER_RUNNING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct ProviderSlot;
impl Drop for ProviderSlot {
    fn drop(&mut self) {
        PROVIDER_RUNNING.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// A [`Catalog`] implementation backed by the live [`EngineState`], [`StateWorkingSet`],
/// [`Inventory`], shipped wrapper specs, and `@non-destructive` Nu provider commands.
pub(crate) struct NuCatalog<'a> {
    engine_state: &'a EngineState,
    working_set: &'a StateWorkingSet<'a>,
    stack: &'a Stack,
    specs: Vec<Arc<Spec>>,
    user_commands: HashSet<String>,
    published: nu_completion::Published,
    /// The commandline up to the cursor, which a provider that declares `buffer` is handed.
    buffer: &'a str,
}

impl<'a> NuCatalog<'a> {
    pub(crate) fn new(
        engine_state: &'a EngineState,
        working_set: &'a StateWorkingSet<'a>,
        stack: &'a Stack,
    ) -> Self {
        let mut by_route: HashMap<Vec<String>, Arc<Spec>> = HashMap::new();
        let mut user_commands = HashSet::new();
        // Shipped wrappers first so user `export complete` specs always win.
        for spec in shipped_specs() {
            by_route.insert(spec.route().to_vec(), Arc::clone(spec));
        }
        // User-exported specs (from `export complete` in overlays / current working set).
        for (_, id) in working_set.all_completion_exports() {
            if let Some(spec) = working_set.get_completion_export(id).as_spec() {
                if let Some(first) = spec.route().first() {
                    user_commands.insert(first.clone());
                }
                by_route.insert(spec.route().to_vec(), Arc::clone(spec));
            }
        }
        let specs = by_route.into_values().collect();
        let published = engine_state.inventory.snapshot();
        Self {
            engine_state,
            working_set,
            stack,
            specs,
            user_commands,
            published,
            buffer: "",
        }
    }

    /// The catalog, handing providers that declare `buffer` the commandline up to the cursor.
    pub(crate) fn with_buffer(mut self, buffer: &'a str) -> Self {
        self.buffer = buffer;
        self
    }

    pub(crate) fn override_spec(&mut self, spec: Arc<Spec>) {
        if let Some(existing) = self.specs.iter_mut().find(|s| s.route() == spec.route()) {
            *existing = spec;
        } else {
            self.specs.push(spec);
        }
    }

    /// True if any spec (user-exported or shipped) starts with `head`.
    pub(crate) fn has_command(&self, head: &str) -> bool {
        let bare = head.trim_start_matches('^');
        let stem = head_stem(bare);
        self.specs
            .iter()
            .any(|s| s.route().first().is_some_and(|r| r == bare || r == stem))
    }

    /// True if a user-defined `export complete` spec owns `head`.
    pub(crate) fn is_user_command(&self, head: &str) -> bool {
        let bare = head.trim_start_matches('^');
        let stem = head_stem(bare);
        self.user_commands.contains(bare) || self.user_commands.contains(stem)
    }
}

impl Catalog for NuCatalog<'_> {
    fn family(&self, head: &str) -> Vec<&Spec> {
        let bare = head.trim_start_matches('^');
        let exact: Vec<&Spec> = self
            .specs
            .iter()
            .filter(|s| s.route().first().is_some_and(|r| r == bare))
            .map(Arc::as_ref)
            .collect();
        if !exact.is_empty() {
            return exact;
        }
        let stem = head_stem(bare);
        self.specs
            .iter()
            .filter(|s| s.route().first().is_some_and(|r| r == stem))
            .map(Arc::as_ref)
            .collect()
    }

    fn relation(&self, world: &World, name: &str) -> Found<'_> {
        match self
            .published
            .relations
            .get(&(world.clone(), name.to_owned()))
        {
            Some(rel) => Found::Known(rel.as_ref()),
            None => Found::Missing,
        }
    }

    fn world(&self, destination: &str) -> Admission {
        self.published
            .admissions
            .get(destination)
            .cloned()
            .unwrap_or(Admission::Unresolved)
    }

    fn provide(
        &self,
        command: &str,
        inputs: &[(String, String)],
        asked: &Asked<'_>,
    ) -> Option<Vec<(String, Option<String>)>> {
        let decl_id = self.working_set.find_decl(command.as_bytes())?;
        let decl = self.working_set.get_decl(decl_id);
        // Gate dynamic providers on `@non-destructive` or pure/read-only builtins (excluding `open`,
        // which requires path/size vetting).
        let safe = nu_parser::flow::has_marker(decl, "non-destructive")
            || (decl.signature().effect <= nu_protocol::Effect::Reads && decl.name() != "open");
        if !safe {
            return None;
        }
        if PROVIDER_RUNNING.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= PROVIDER_LIMIT {
            PROVIDER_RUNNING.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            return None;
        }
        let guard = ProviderSlot;
        let signature = decl.signature();
        let inputs = inputs.to_vec();
        let inputs_asked = asked_inputs(asked, self.buffer);
        let mut engine = self.engine_state.clone();
        let _ = engine.merge_delta(self.working_set.delta.clone());
        let interrupt = Arc::new(std::sync::atomic::AtomicBool::new(false));
        engine.set_signals(nu_protocol::Signals::new(Arc::clone(&interrupt)));
        let mut stack = self.stack.clone();
        // A call that names its directory (`git -C sub add`) is asked about in it.
        if let Some(dir) = asked.cwd
            && let Ok(cwd) = self.engine_state.cwd(Some(&stack))
        {
            let dir = nu_path::expand_path_with(dir, &cwd, true);
            if dir.is_dir() {
                stack.add_env_var(
                    "PWD".into(),
                    Value::string(dir.to_string_lossy(), Span::unknown()),
                );
            }
        }
        let result = crate::completions::host::run_with_timeout(
            "completion-provider",
            crate::completions::host::budget(PROVIDER_BUDGET),
            move || {
                let _keep = guard;
                crate::completions::catch_completion_panic(|| {
                    let span = Span::unknown();
                    let mut call = ir::Call::build(decl_id, span);
                    bind_inputs(
                        &mut call,
                        &mut stack,
                        &signature,
                        &inputs,
                        &inputs_asked,
                        span,
                    );
                    eval_ir_call(&engine, &mut stack, call, PipelineData::empty())
                })
                .ok()
                .and_then(Result::ok)
                .and_then(|out| out.into_value(Span::unknown()).ok())
                .map(extract_items)
            },
        );
        match result {
            Some(items) => items,
            None => {
                interrupt.store(true, std::sync::atomic::Ordering::Relaxed);
                None
            }
        }
    }

    /// A provider handed the token, by declaring `token`, narrows its answer itself.
    fn narrows(&self, command: &str) -> bool {
        self.working_set
            .find_decl(command.as_bytes())
            .map(|decl_id| self.working_set.get_decl(decl_id).signature())
            .is_some_and(|signature| {
                (signature.required_positional.iter())
                    .chain(&signature.optional_positional)
                    .any(|positional| positional.name == "token")
            })
    }

    fn system(&self, kind: &str, world: &World) -> Option<Vec<(String, Option<String>)>> {
        if *world != World::Local {
            return None;
        }
        crate::completions::system::list(kind, self.engine_state, self.stack)
    }
}

/// What a provider is asked, as a custom completer is handed it, for the parameters `token`,
/// `place` and `buffer`: the text typed, the words of the call up to the cursor, and the line.
fn asked_inputs(asked: &Asked<'_>, buffer: &str) -> Vec<(&'static str, Value)> {
    let span = Span::unknown();
    let target = Value::record(
        nu_protocol::record! {
            "start" => Value::int(asked.span.start as i64, span),
            "end" => Value::int(asked.span.end as i64, span),
        },
        span,
    );
    let kind = if asked.typed.starts_with('-') {
        "flag"
    } else {
        "value"
    };
    let words = (asked.words.iter())
        .map(|word| Value::string(*word, span))
        .collect();
    vec![
        (
            "token",
            Value::record(
                nu_protocol::record! {
                    "text" => Value::string(asked.typed, span),
                    "kind" => Value::string(kind, span),
                    "span" => target.clone(),
                },
                span,
            ),
        ),
        (
            "place",
            Value::record(
                nu_protocol::record! {
                    "command" => Value::list(words, span),
                    "cursor" => Value::int(buffer.len() as i64, span),
                    "target" => target,
                },
                span,
            ),
        ),
        ("buffer", Value::string(buffer, span)),
    ]
}

/// Hand a provider the inputs the call gives, each to the parameter of its name: a positional,
/// or a flag, which a switch input (`true`) sets. What it is `asked` goes to the parameters
/// `token`, `place` and `buffer` it declares. A provider whose parameters name none of these
/// takes the inputs in order, as positionals.
fn bind_inputs(
    call: &mut ir::CallBuilder,
    stack: &mut Stack,
    signature: &nu_protocol::Signature,
    inputs: &[(String, String)],
    asked: &[(&'static str, Value)],
    span: Span,
) {
    let positionals: Vec<&nu_protocol::PositionalArg> = (signature.required_positional.iter())
        .chain(&signature.optional_positional)
        .collect();
    let value_for = |shape: &nu_protocol::SyntaxShape, val: &str| match shape {
        nu_protocol::SyntaxShape::Boolean => Value::bool(val == "true", span),
        _ => Value::string(val, span),
    };
    let named = |key: &str| {
        positionals.iter().any(|p| p.name == key) || signature.named.iter().any(|f| f.long == key)
    };
    let is_asked = |name: &str| asked.iter().any(|(key, _)| *key == name);
    if !inputs.iter().any(|(key, _)| named(key)) && !positionals.iter().any(|p| is_asked(&p.name)) {
        for (_, val) in inputs {
            call.add_positional(stack, span, Value::string(val, span));
        }
        return;
    }
    let given = |positional: &nu_protocol::PositionalArg| {
        let input = inputs.iter().find(|(key, _)| *key == positional.name);
        match input {
            Some((_, val)) => Some(value_for(&positional.shape, val)),
            None => (asked.iter())
                .find(|(key, _)| *key == positional.name)
                .map(|(_, val)| val.clone()),
        }
    };
    // A missing input before a given one is `null`; none is passed after the last given one.
    let last = positionals.iter().rposition(|p| given(p).is_some());
    for positional in positionals.iter().take(last.map_or(0, |last| last + 1)) {
        let val = given(positional).unwrap_or_else(|| Value::nothing(span));
        call.add_positional(stack, span, val);
    }
    for flag in &signature.named {
        let Some((_, val)) = inputs.iter().find(|(key, _)| *key == flag.long) else {
            continue;
        };
        let short = flag.short.map(String::from).unwrap_or_default();
        match &flag.arg {
            None if val == "true" => {
                call.add_flag(stack, &flag.long, &short, span);
            }
            None => {}
            Some(shape) => {
                call.add_named(stack, &flag.long, &short, span, value_for(shape, val));
            }
        }
    }
}

fn extract_items(val: Value) -> Vec<(String, Option<String>)> {
    match val {
        Value::List { vals, .. } => vals.into_iter().filter_map(extract_one).collect(),
        // A custom completer's answer, `{options: ..., completions: [...]}`.
        Value::Record { val, .. } if val.contains("completions") && !val.contains("value") => val
            .into_owned()
            .remove("completions")
            .map(extract_items)
            .unwrap_or_default(),
        other => extract_one(other).into_iter().collect(),
    }
}

fn extract_one(val: Value) -> Option<(String, Option<String>)> {
    match val {
        Value::String { val, .. } => Some((val, None)),
        Value::Int { val, .. } => Some((val.to_string(), None)),
        Value::Record { val, .. } => {
            let value = val.get("value")?.coerce_str().ok()?.into_owned();
            let desc = val
                .get("description")
                .and_then(|v| v.coerce_str().ok())
                .map(|s| s.into_owned());
            Some((value, desc))
        }
        _ => None,
    }
}

/// Parse `line` at `cursor` and route it through `nu-completion` if a declared spec (or
/// `@complete spec` native command) owns the call.
pub(crate) fn answer_line(
    engine_state: &EngineState,
    stack: &Stack,
    line: &str,
    cursor_pos: usize,
) -> Option<Answer> {
    let cursor_pos = line.floor_char_boundary(cursor_pos.min(line.len()));
    let mut working_set = StateWorkingSet::new(engine_state);
    working_set.skip_module_load = true;
    let base = working_set.next_span_start();
    let block = nu_parser::parse(&mut working_set, None, line.as_bytes(), false);
    let file_span = Span::new(base, base + line.len());
    let site = cursor::analyze(&working_set, &block, file_span, base + cursor_pos);

    let mut catalog =
        NuCatalog::new(engine_state, &working_set, stack).with_buffer(&line[..cursor_pos]);
    let fits = |typed: &str, cand: &str| {
        typed.is_empty()
            || cand
                .to_ascii_lowercase()
                .starts_with(&typed.to_ascii_lowercase())
    };

    match site.wants {
        Wants::External { head, args } => {
            let (atoms, hole, typed_in_hole) =
                cursor::external_atoms(&working_set, head, args, base + cursor_pos, base);
            let head_name = atoms.first().and_then(|a| a.text)?;
            if !catalog.has_command(head_name) {
                return None;
            }
            let ans = Router {
                catalog: &catalog,
                world: &World::Local,
            }
            .answer(&atoms, hole, typed_in_hole, &fits);
            Some(ans)
        }
        Wants::Arg { call, .. } | Wants::Flag { call, .. } | Wants::FlagValue { call, .. } => {
            let sig = working_set.get_decl_signature_shared(call.decl_id);
            let (atoms, hole, typed_in_hole) =
                cursor::native_atoms(&working_set, call, base + cursor_pos, base);
            // Use declared `export complete` spec if one matches, else native spec if `@complete spec` attached.
            let head_name = atoms.first().and_then(|a| a.text)?;
            let has_declared = catalog.has_command(head_name);
            if !has_declared && sig.completion.is_none() {
                return None;
            }
            if !has_declared {
                let grammars = visible_grammars_map(&working_set);
                let lookup = |name: &str| grammars.get(name).cloned();
                let spec = nu_parser::native::spec_of(&sig, &lookup);
                catalog.override_spec(Arc::new(spec));
            }
            let ans = Router {
                catalog: &catalog,
                world: &World::Local,
            }
            .answer(&atoms, hole, typed_in_hole, &fits);
            Some(ans)
        }
        _ => None,
    }
}

/// Answer an already-parsed external or wrapper call in `world`, returning `(answer, is_user_spec)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn answer_atoms_in_world(
    engine_state: &EngineState,
    working_set: &StateWorkingSet,
    stack: &Stack,
    buffer: &str,
    world: &World,
    atoms: &[Atom<'_>],
    hole: usize,
    typed_in_hole: usize,
    fits: &dyn Fn(&str, &str) -> bool,
) -> Option<(Answer, bool)> {
    let head_name = atoms.first().and_then(|a| a.text)?;
    let catalog = NuCatalog::new(engine_state, working_set, stack).with_buffer(buffer);
    if !catalog.has_command(head_name) {
        return None;
    }
    let is_user = catalog.is_user_command(head_name);
    let answer = Router {
        catalog: &catalog,
        world,
    }
    .answer(atoms, hole, typed_in_hole, fits);
    Some((answer, is_user))
}

/// True if `answer` delegates a command tail via `Deferred::CommandLine`.
pub(crate) fn has_delegation(answer: &Answer) -> bool {
    answer.sections.iter().any(|sec| {
        matches!(
            sec.verdict,
            nu_completion::Verdict::Deferred(nu_completion::Deferred::CommandLine { .. })
        )
    })
}

/// Answer a native command call that has `@complete spec` attached.
#[allow(clippy::too_many_arguments)]
pub(crate) fn answer_native_spec(
    engine_state: &EngineState,
    working_set: &StateWorkingSet,
    stack: &Stack,
    buffer: &str,
    sig: &nu_protocol::Signature,
    atoms: &[Atom<'_>],
    hole: usize,
    typed_in_hole: usize,
    fits: &dyn Fn(&str, &str) -> bool,
) -> Option<Answer> {
    sig.completion.as_ref()?;
    let grammars = visible_grammars_map(working_set);
    let lookup = |name: &str| grammars.get(name).cloned();
    let spec = nu_parser::native::spec_of(sig, &lookup);
    let mut catalog = NuCatalog::new(engine_state, working_set, stack).with_buffer(buffer);
    catalog.override_spec(Arc::new(spec));
    Some(
        Router {
            catalog: &catalog,
            world: &World::Local,
        }
        .answer(atoms, hole, typed_in_hole, fits),
    )
}

pub(crate) fn visible_grammars_map(working_set: &StateWorkingSet) -> HashMap<String, Arc<Grammar>> {
    let mut map = HashMap::new();
    for (_, id) in working_set.all_completion_exports() {
        let export = working_set.get_completion_export(id);
        if let Some(g) = export.as_syntax() {
            map.insert(export.name.clone(), Arc::clone(g));
        }
    }
    map
}

/// Helper to build a [`Relation`] from piped Nushell values (list of strings or table).
pub(crate) fn relation_from_value(
    val: Value,
    keys: Vec<String>,
    version: String,
) -> Result<Relation, String> {
    let mut rows: HashMap<Vec<String>, Vec<String>> = HashMap::new();
    match val {
        Value::List { vals, .. } => {
            for item in vals {
                match item {
                    Value::String { val, .. } if keys.is_empty() => {
                        rows.entry(Vec::new()).or_default().push(val);
                    }
                    Value::Record { val: rec, .. } => {
                        let mut k = Vec::with_capacity(keys.len());
                        for key_col in &keys {
                            let kv = rec
                                .get(key_col)
                                .and_then(|v| v.coerce_str().ok())
                                .map(|s| s.into_owned())
                                .ok_or_else(|| format!("missing key column `{key_col}`"))?;
                            k.push(kv);
                        }
                        let v_col = rec
                            .get("value")
                            .or_else(|| rec.values().next_back())
                            .and_then(|v| v.coerce_str().ok())
                            .map(|s| s.into_owned())
                            .ok_or_else(|| "missing value column".to_owned())?;
                        rows.entry(k).or_default().push(v_col);
                    }
                    other if keys.is_empty() => {
                        if let Ok(s) = other.coerce_str() {
                            rows.entry(Vec::new()).or_default().push(s.into_owned());
                        }
                    }
                    _ => return Err("expected list of strings or table with key columns".into()),
                }
            }
        }
        other => {
            return Err(format!(
                "expected list or table to populate relation, got {}",
                other.get_type()
            ));
        }
    }
    Relation::new(version, keys, rows).map_err(|e| format!("{e:?}"))
}

/// Helper to parse an optional `--world` flag into a [`World`].
pub(crate) fn parse_world(name: Option<String>) -> World {
    match name {
        None => World::Local,
        Some(s) if s == "local" => World::Local,
        Some(s) => World::Named(s),
    }
}

/// Helper to insert a relation into the engine's live [`Inventory`].
pub(crate) fn publish_relation(inventory: &Inventory, world: World, name: String, rel: Relation) {
    inventory.publish(world, name, rel);
}

/// Convert a [`nu_completion::Answer`] into [`crate::completions::SemanticSuggestion`]s,
/// returning `None` when the answer defers to fallback/legacy completion.
pub(crate) fn suggestions_from_answer(
    answer: &Answer,
    context: &crate::completions::Context,
    program: &str,
    hole: usize,
) -> Option<Vec<crate::completions::SemanticSuggestion>> {
    use crate::completions::{
        Context, HelpAt, HelpFor, SemanticSuggestion, Slot, Source, System, ask, delegation,
    };
    use nu_completion::{Deferred, Part, Verdict};
    use nu_protocol::{SuggestionKind, engine::CommandType};
    use reedline::Suggestion;
    use std::borrow::Cow;

    if answer.sections.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    let mut deferred_paths: Option<(bool, std::ops::Range<usize>, Option<String>)> = None;
    for sec in &answer.sections {
        match &sec.verdict {
            Verdict::Deferred(Deferred::CommandLine {
                from_atom,
                byte_start,
            }) => {
                // `env` takes `NAME=value` assignments right where the wrapped command may start.
                if sec.owner.key.first().map(String::as_str) == Some("env") && *from_atom == hole {
                    out.extend(ask([Source::System(System::EnvAssignments)], context));
                }
                if let Some(delegated) =
                    delegation::complete(context, *byte_start, delegation::Sources::default())
                {
                    out.extend(delegated);
                }
            }
            Verdict::Deferred(Deferred::Paths { dirs, replace, cwd }) => {
                deferred_paths = Some((*dirs, replace.clone(), cwd.clone()));
            }
            Verdict::Deferred(Deferred::Fallback) | Verdict::Empty("terminal-option-active")
                if answer.sections.len() == 1 =>
            {
                return None;
            }
            _ => {
                for offer in &sec.offers {
                    let span = reedline::Span::new(offer.replace.start, offer.replace.end);
                    let kind = match offer.kind {
                        Part::OptionName => Some(SuggestionKind::Flag),
                        Part::Dispatch => {
                            Some(SuggestionKind::Command(CommandType::External, None))
                        }
                        _ => None,
                    };
                    let append_whitespace =
                        !matches!(offer.kind, Part::Capture(_)) && !offer.insert.ends_with('=');
                    out.push(SemanticSuggestion {
                        suggestion: Suggestion {
                            value: offer.insert.clone(),
                            display_override: (offer.value != offer.insert)
                                .then(|| offer.value.clone()),
                            description: offer.description.clone(),
                            span,
                            append_whitespace,
                            ..Suggestion::default()
                        },
                        kind,
                        source: Some(Cow::Borrowed("declared")),
                        help_at: Some(Arc::new(HelpAt {
                            command: HelpFor::External(program.to_owned()),
                            slot: if matches!(offer.kind, Part::OptionName) {
                                Slot::Flag
                            } else {
                                Slot::Argument
                            },
                        })),
                        ..Default::default()
                    });
                }
            }
        }
    }
    if let Some((directories, replace, cwd_override)) = deferred_paths {
        // Narrow token span when completing an attached path (`--file=pa` -> replace `pa` only).
        let target_span = Span::new(
            context.offset + replace.start,
            (context.offset + replace.end).max(context.offset + replace.start),
        );
        let narrowed = if target_span.start > context.span.start {
            context.token(target_span)
        } else {
            *context
        };
        if let Some(dir) = cwd_override
            && let Ok(base) = narrowed
                .working_set
                .permanent_state
                .cwd(Some(narrowed.stack))
        {
            let target = nu_path::expand_path_with(dir, base, true);
            let mut stack = narrowed.stack.clone();
            stack.add_env_var(
                "PWD".to_owned(),
                Value::string(target.to_string_lossy().into_owned(), Span::unknown()),
            );
            let rebased = Context {
                stack: &stack,
                ..narrowed
            };
            out.extend(ask([Source::Paths { directories }], &rebased));
        } else {
            out.extend(ask([Source::Paths { directories }], &narrowed));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_completion::{Deferred, Verdict};

    struct ShippedOnly;
    impl Catalog for ShippedOnly {
        fn family(&self, head: &str) -> Vec<&Spec> {
            let stem = head_stem(head);
            shipped_specs()
                .iter()
                .filter(|s| s.route().first().is_some_and(|r| r == stem))
                .map(Arc::as_ref)
                .collect()
        }
        fn relation(&self, _: &World, _: &str) -> Found<'_> {
            Found::Missing
        }
        fn world(&self, _: &str) -> Admission {
            Admission::Unresolved
        }
    }

    #[test]
    fn all_shipped_specs_parse_cleanly() {
        let none = |_: &str| -> Option<Arc<Grammar>> { None };
        for src in SHIPPED_SOURCES {
            Spec::parse(src, &none)
                .unwrap_or_else(|e| panic!("failed to parse shipped spec: {e}\n{src}"));
        }
        assert_eq!(shipped_specs().len(), SHIPPED_SOURCES.len());
    }

    #[test]
    fn shipped_wrappers_match_every_delegation_case() {
        /// `(wrapper, args, expected_arg_index_where_command_starts)`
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
        let router = Router {
            catalog: &ShippedOnly,
            world: &World::Local,
        };
        let fits = |typed: &str, cand: &str| cand.starts_with(typed);
        for (name, words, expected) in CASES {
            let mut atoms = Vec::with_capacity(words.len() + 1);
            let mut off = 0usize;
            atoms.push(Atom::bare(name, off..off + name.len()));
            off += name.len() + 1;
            for w in *words {
                atoms.push(Atom::bare(w, off..off + w.len()));
                off += w.len() + 1;
            }
            let hole = atoms.len() - 1;
            let typed = words.last().map_or(0, |w| w.len());
            let ans = router.answer(&atoms, hole, typed, &fits);
            let got = ans.sections.iter().find_map(|s| match s.verdict {
                Verdict::Deferred(Deferred::CommandLine { from_atom, .. }) => {
                    Some(from_atom.saturating_sub(1))
                }
                _ => None,
            });
            assert_eq!(got, *expected, "{name} {}", words.join(" "));
        }
    }

    #[test]
    fn shipped_wrapper_lookup_ignores_directory_and_extension() {
        for name in ["sudo", "/usr/bin/sudo", "sudo.exe", "^watch"] {
            assert!(has_shipped_spec(name), "{name}");
        }
        for name in ["", "sudoedit", "git", "/"] {
            assert!(!has_shipped_spec(name), "{name}");
        }
    }
}
