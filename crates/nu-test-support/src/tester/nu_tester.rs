use std::{
    env,
    panic::Location,
    path::{self, Path, PathBuf},
    sync::{Arc, LazyLock},
};

use nu_cmd_base::hook::eval_repl_hooks;
use nu_parser::flow::{Flow, row_of};
use nu_protocol::{
    CollectionColumns, CompareTypes, Config, Example, FromValue, IntoValue, PipelineData,
    PipelineExecutionData, Record, Span, Type, Value,
    ast::Block,
    debugger::WithoutDebug,
    engine::{Command, EngineState, Stack, StateDelta, StateWorkingSet},
};
use nu_utils::{consts::ENV_PATH_SEPARATOR_CHAR, sync::KeyedLazyLock};
use parking_lot::RwLock;

#[cfg(feature = "plugin")]
use nu_plugin_engine::{GetPlugin, PersistentPlugin, PluginDeclaration};
#[cfg(feature = "plugin")]
use nu_protocol::{PluginIdentity, PluginSignature, RegisteredPlugin};

use super::{Result, TestError, TestErrorKind, error::TestLocation};
use crate::harness::group::GroupKey;

/// Workspace root.
///
/// Default starting cwd for [`test()`].
pub static WORKSPACE_ROOT: LazyLock<PathBuf> = LazyLock::new(|| {
    // some OS implementations of `path::absolute` do not resolve ".." lexically
    // keep "../.." out of paths derived from `WORKSPACE_ROOT`
    nu_path::dots::expand_dots(
        path::absolute(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
            .expect("could not absolutize root"),
    )
});

/// Test fixtures.
pub static FIXTURES: LazyLock<PathBuf> =
    LazyLock::new(|| WORKSPACE_ROOT.join("tests").join("fixtures"));

/// Test assets.
pub static ASSETS: LazyLock<PathBuf> =
    LazyLock::new(|| WORKSPACE_ROOT.join("tests").join("assets"));

// By using different engine states depending on the group key, we can ensure that behavior from
// experimental options or environment variables take proper effect in the setup of an engine state.
static INITIAL_ENGINE_STATES: KeyedLazyLock<GroupKey, EngineState> = KeyedLazyLock::new(|_| {
    // Some modules below are commented out because they don't depend on nu-test-support
    // Copied from `nu::command_context::add_command_context`
    let engine_state = nu_cmd_lang::create_default_context();
    #[cfg(feature = "plugin")]
    let engine_state = nu_cmd_plugin::add_plugin_command_context(engine_state);
    let engine_state = nu_command::add_shell_command_context(engine_state);
    let engine_state = nu_cmd_extra::add_extra_command_context(engine_state);
    #[cfg(feature = "os")]
    let engine_state = nu_cli::add_cli_context(engine_state);
    // let engine_state = nu_explore::add_explore_context(engine_state);
    #[cfg(feature = "os")]
    let engine_state = nu_tui::add_tui_context(engine_state);

    // Make `engine_state` mutable without fiddling with features
    let mut engine_state = engine_state;

    engine_state.generate_nu_constant();
    [
        ("PWD", Value::test_string(WORKSPACE_ROOT.to_string_lossy())),
        ("config", Config::default().into_value(Span::unknown())),
        ("NO_COLOR", Value::test_bool(true)),
    ]
    .into_iter()
    .for_each(|(key, val)| engine_state.add_env_var(key.into(), val));

    // Should this be inherited or do we want tighter testing?
    #[cfg(windows)]
    if let Ok(path_ext) = env::var("PATHEXT") {
        engine_state.add_env_var("PATHEXT".into(), Value::test_string(path_ext));
    }

    nu_std::load_standard_library(&mut engine_state).expect("could not load standard library");

    engine_state
});

/// Paths to be loaded into the PATH env variable of a [`NuTester`].
pub static PATH_ENV_AUTO_LOAD: RwLock<Vec<PathBuf>> = RwLock::new(Vec::new());

/// Plugin auto loader for [`PLUGIN_AUTO_LOAD`].
#[cfg(feature = "plugin")]
#[derive(Debug, Clone)]
pub struct PluginAutoLoader {
    pub identity: Arc<PluginIdentity>,
    pub plugin: Option<Arc<PersistentPlugin>>,
    pub signatures: Option<Arc<[PluginSignature]>>,
}

/// Plugins to be automatically loaded into a [`NuTester`].
#[cfg(feature = "plugin")]
pub static PLUGIN_AUTO_LOAD: RwLock<Vec<PluginAutoLoader>> = RwLock::new(Vec::new());

/// Parse `source` as the contents of the file at `path`, the way `source` parses a file: the path
/// is pushed on the working set's file stack while it parses, so that relative `use` and `source`
/// resolve next to it. `lex_once` turns the lexer's bracket tables
/// ([`StateWorkingSet::lex_once`]) on or off.
pub fn parse_file<'a>(
    engine_state: &'a EngineState,
    path: &Path,
    source: &[u8],
    lex_once: bool,
) -> (StateWorkingSet<'a>, Arc<Block>) {
    let mut working_set = StateWorkingSet::new(engine_state);
    working_set.lex_once = lex_once;
    working_set
        .files
        .push(path.to_path_buf(), Span::unknown())
        .expect("a single file cannot be a circular import");
    let block = nu_parser::parse(
        &mut working_set,
        Some(&path.to_string_lossy()),
        source,
        false,
    );
    working_set.files.pop();
    (working_set, block)
}

/// Create a [`NuTester`] for running Nushell snippets in tests.
///
/// Prefer this helper for most tests.
/// It runs snippets in-process instead of shelling out to a subprocess, which makes tests faster
/// and lets you pass and read values directly without inferring from stdout or stderr.
/// This also avoids stale binary behavior when changes in a single crate do not trigger a `nu`
/// binary rebuild before running tests.
///
/// The tester starts from a default [`EngineState`] with the standard library loaded, and a fresh
/// [`Stack`].
/// Use the returned value to configure environment variables or the working directory before
/// running code.
///
/// # Environment behavior
///
/// - This tester does not inherit process environment variables.
/// - Any variables you want available to the engine must be added explicitly via
///   [`NuTester::env`] (or convenience helpers like [`NuTester::locale`]).
/// - Experimental options and other external environment settings are respected
///   when constructing the underlying engine state for the current test group.
///
/// # Auto loaders
///
/// The `*_AUTO_LOAD` statics automatically prepare the test [`EngineState`].
///
/// [`PATH_ENV_AUTO_LOAD`] loads paths into the tester's `PATH` environment variable, allowing
/// binaries to be found without adding them manually in each [`test()`].
///
/// When the `plugin` feature is enabled,
#[cfg_attr(feature = "plugin", doc = "[`PLUGIN_AUTO_LOAD`]")]
#[cfg_attr(not(feature = "plugin"), doc = "`PLUGIN_AUTO_LOAD`")]
/// loads plugins into the tester so they can be called during tests.
///
/// # Examples
///
/// ```rust
/// use nu_test_support::prelude::*;
///
/// let code = "use std/util ellie; ellie | ansi strip";
/// let value: String = test().run(code)?;
/// assert_eq!(value, r#"
///      __  ,
///  .--()°'.'
/// '|, . ,'
///  !_-(_\
/// "#.trim_matches('\n'));
/// # Ok::<(), nu_test_support::tester::TestError>(())
/// ```
///
/// ```rust
/// use nu_test_support::prelude::*;
///
/// let mut tester = test()
///     .env("FOO", "bar")
///     .cwd("crates/nu-test-support");
///
/// let value: String = tester.run("$env.FOO")?;
/// assert_eq!(value, "bar");
/// # Ok::<(), nu_test_support::tester::TestError>(())
/// ```
pub fn test() -> NuTester {
    let mut engine_state = INITIAL_ENGINE_STATES.get(&GroupKey::current()).clone();
    engine_state.make_session_state_unique();

    let tester = NuTester::with_engine_state(engine_state);

    let tester = tester.append_path(&*PATH_ENV_AUTO_LOAD.read());

    #[cfg(feature = "plugin")]
    let tester = tester.auto_load_plugins();

    tester
}

/// Helper for running Nushell code in tests.
///
/// `NuTester` owns an [`EngineState`] and [`Stack`] that are reused across invocations.
/// Configuration methods update the engine state before execution.
#[derive(Clone)]
#[non_exhaustive] // Ensure this type is only generated using `test()`, `new()` or `default()`.
pub struct NuTester {
    pub engine_state: EngineState,
    pub stack: Stack,

    /// Counter that is used for parsing source code with different "file names".
    fname_counter: Counter,
}

#[derive(Default, Clone)]
struct Counter(u64);

impl Counter {
    pub fn get(&mut self) -> u64 {
        let value = self.0;
        self.0 += 1;
        value
    }
}

impl Default for NuTester {
    /// Create a default tester.
    ///
    /// Prefer [`test()`] for a shorter entry point that avoids naming [`NuTester`].
    fn default() -> Self {
        test()
    }
}

#[cfg(feature = "plugin")]
impl NuTester {
    /// Load the plugins from [`PLUGIN_AUTO_LOAD`] into the [`NuTester`].
    ///
    /// Called in [`test`], do not call somewhere else again.
    pub(super) fn auto_load_plugins(self) -> Self {
        let mut tester = self;
        let auto_loaders = PLUGIN_AUTO_LOAD.read();
        if auto_loaders.is_empty() {
            return tester;
        }

        let mut working_set = StateWorkingSet::new(&tester.engine_state);
        for auto_loader in auto_loaders.iter() {
            let plugin = working_set.find_or_create_plugin(&auto_loader.identity, || {
                auto_loader
                    .plugin
                    .as_ref()
                    .map(|plugin| plugin.clone())
                    .unwrap_or_else(|| {
                        Arc::new(PersistentPlugin::new(
                            (*auto_loader.identity).clone(),
                            Default::default(),
                        ))
                    })
            });

            let plugin: Arc<PersistentPlugin> = plugin
                .as_any()
                .downcast()
                .expect("could not downcast to persistent plugin");

            // if preloaded by our test harness, we don't need to construct a plugin
            // interface here
            let mut interface = None;

            // our test harness also sets metadata, so we don't have to do again
            if plugin.metadata().is_none() {
                let interface = interface.get_or_insert_with(|| {
                    plugin
                        .clone()
                        .get_plugin(None)
                        .expect("could not get plugin")
                });

                plugin.set_metadata(Some(
                    interface
                        .get_metadata()
                        .expect("could not get plugin metadata"),
                ));
            }

            // our test harness also preloads signatures, assuming they don't change
            let signatures = auto_loader
                .signatures
                .as_deref()
                .map(|signatures| signatures.to_owned())
                .unwrap_or_else(|| {
                    let interface = interface.get_or_insert_with(|| {
                        plugin
                            .clone()
                            .get_plugin(None)
                            .expect("could not get plugin")
                    });
                    interface
                        .get_signature()
                        .expect("could not get plugin signatures")
                });

            for signature in signatures {
                let decl = PluginDeclaration::new(plugin.clone(), signature);
                working_set.add_decl(Box::new(decl));
            }
        }

        tester
            .engine_state
            .merge_delta(working_set.render())
            .expect("could not merge plugin working set");

        tester
    }
}

impl NuTester {
    pub(super) fn with_engine_state(engine_state: EngineState) -> Self {
        Self {
            engine_state,
            stack: Stack::new().collect_value(),
            fname_counter: Counter::default(),
        }
    }

    /// Create a default tester with the standard engine state.
    ///
    /// Prefer [`test()`] for a shorter entry point that avoids naming [`NuTester`].
    pub fn new() -> Self {
        test()
    }

    /// Set the working directory used for evaluation.
    ///
    /// Relative paths are resolved from the repository root and canonicalized.
    pub fn cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        let cwd = cwd.into();

        let cwd = match cwd.is_absolute() {
            true => cwd,
            false => WORKSPACE_ROOT
                .join(cwd)
                .canonicalize()
                .expect("could not canonicalize path"),
        };

        self.engine_state
            .add_env_var("PWD".into(), Value::test_string(cwd.to_string_lossy()));
        self
    }

    /// Set the locale used by tests via `NU_TEST_LOCALE_OVERRIDE`.
    pub fn locale(mut self, locale: impl Into<String>) -> Self {
        self.engine_state.add_env_var(
            "NU_TEST_LOCALE_OVERRIDE".into(),
            Value::test_string(locale.into()),
        );
        self
    }

    /// Set the locale to `en_US.utf8`.
    pub fn locale_en(self) -> Self {
        self.locale("en_US.utf8")
    }

    /// Get the current path env.
    fn path(&self) -> Vec<Value> {
        match self.engine_state.get_env_var("PATH") {
            None => Vec::new(),
            Some(Value::List { vals, .. }) => vals.to_vec(),
            Some(Value::String { val, .. }) => val
                .split(ENV_PATH_SEPARATOR_CHAR)
                .map(Value::test_string)
                .collect(),
            Some(v) => panic!("PATH is neither a list nor a string, is {}", v.get_type()),
        }
    }

    /// Prepend entries to the PATH.
    pub fn prepend_path(self, entries: impl IntoIterator<Item = impl AsRef<Path>>) -> Self {
        let path = entries
            .into_iter()
            .map(|item| Value::test_string(item.as_ref().to_string_lossy()))
            .chain(self.path())
            .collect();
        self.env("PATH", Value::test_list(path))
    }

    /// Append entries to the PATH.
    pub fn append_path(self, entries: impl IntoIterator<Item = impl AsRef<Path>>) -> Self {
        let path = self
            .path()
            .into_iter()
            .chain(
                entries
                    .into_iter()
                    .map(|item| Value::test_string(item.as_ref().to_string_lossy())),
            )
            .collect();
        self.env("PATH", Value::test_list(path))
    }

    /// Inherit the `PATH` environment variable from the running process by appending it.
    ///
    /// This is useful for tests that spawn external commands and should resolve
    /// binaries the same way as the parent test process.
    ///
    /// Panics if `PATH` is not set in the current process environment.
    pub fn inherit_path(self) -> Self {
        let path = env::var_os("PATH").expect("PATH not available in env");
        self.append_path(env::split_paths(&path))
    }

    /// Inherit an environment variable from the running process, but only if it is set.
    ///
    /// This is useful for optional variables whose absence should not cause a panic.
    pub fn inherit_env_if_set(self, key: impl AsRef<str>) -> Self {
        let key = key.as_ref();
        match env::var(key) {
            Ok(val) => self.env(key, val),
            Err(_) => self,
        }
    }

    /// Inherit Rust toolchain related environment variables from the running process,
    /// but only when they are set.
    ///
    /// This helps tests that spawn `cargo`, `rustc`, or `rustup` behave more like
    /// the parent process, especially when the active toolchain or install location
    /// is configured through environment variables.
    ///
    /// The following variables are inherited when present:
    /// - `CARGO_HOME`
    /// - `RUSTUP_HOME`
    /// - `RUSTUP_TOOLCHAIN`
    /// - `RUSTUP_DIST_SERVER`
    /// - `RUSTUP_UPDATE_ROOT`
    ///
    /// Proxy variables are also inherited when present since `rustup` may need them
    /// to download or resolve toolchain metadata:
    /// - `HTTP_PROXY`, `HTTPS_PROXY`, `NO_PROXY`
    /// - `http_proxy`, `https_proxy`, `no_proxy`
    ///
    /// Unlike those variables, the process `PATH` is always appended to the tester's existing
    /// `PATH` via [`NuTester::inherit_path`], so entries added by [`test()`] or
    /// [`NuTester::prepend_path`] are preserved.
    ///
    /// This does not guarantee identical behavior to an interactive shell since the
    /// current working directory can still affect rustup toolchain resolution.
    pub fn inherit_rust_toolchain_env(self) -> Self {
        self.inherit_path()
            .inherit_env_if_set("CARGO_HOME")
            .inherit_env_if_set("RUSTUP_HOME")
            .inherit_env_if_set("RUSTUP_TOOLCHAIN")
            .inherit_env_if_set("RUSTUP_DIST_SERVER")
            .inherit_env_if_set("RUSTUP_UPDATE_ROOT")
            .inherit_env_if_set("HTTP_PROXY")
            .inherit_env_if_set("HTTPS_PROXY")
            .inherit_env_if_set("NO_PROXY")
            .inherit_env_if_set("http_proxy")
            .inherit_env_if_set("https_proxy")
            .inherit_env_if_set("no_proxy")
    }

    /// Add a custom environment variable to the engine state.
    pub fn env(mut self, key: impl Into<String>, val: impl IntoValue) -> Self {
        self.engine_state
            .add_env_var(key.into(), val.into_value(Span::test_data()));
        self
    }

    /// Run Nushell code and extract the value into `T`.
    ///
    /// Parsing, compilation, or evaluation failures are returned as [`TestError`].
    #[track_caller]
    pub fn run<T: FromValue>(&mut self, code: impl AsRef<str>) -> Result<T> {
        Self::extract_value(self.run_raw(code)?)
    }

    /// Run Nushell code with input data and extract the value into `T`.
    ///
    /// The input value is converted into `PipelineData` using [`IntoValue`].
    #[track_caller]
    pub fn run_with_data<T: FromValue>(
        &mut self,
        code: impl AsRef<str>,
        data: impl IntoValue,
    ) -> Result<T> {
        let input = PipelineData::value(data.into_value(Span::test_data()), None);
        Self::extract_value(self.run_raw_with_data(code, input)?)
    }

    /// Run multiple Nushell command pipelines after each other and extract the value into `T`.
    ///
    /// This shortcircuits if any pipeline fails.
    #[track_caller]
    pub fn run_multiple<T: FromValue>(
        &mut self,
        pipelines: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<T> {
        let last = pipelines
            .into_iter()
            .map(|pipeline| self.run(pipeline))
            .try_fold(Value::test_nothing(), |_, value| value)?;
        Ok(T::from_value(last)?)
    }

    /// Run Nushell code after evaluating the REPL hook checkpoints for that source.
    ///
    /// This is for behavior that specifically depends on `pre_prompt`, `env_change`, or
    /// `pre_execution` hooks.
    /// For ordinary shared-state tests, prefer repeated [`run`](Self::run) calls or
    /// [`run_multiple`](Self::run_multiple).
    #[track_caller]
    pub fn run_with_hooks<T: FromValue>(&mut self, code: impl AsRef<str>) -> Result<T> {
        let location = TestLocation(Location::caller());
        let code = code.as_ref();

        eval_repl_hooks(&mut self.engine_state, &mut self.stack, code)
            .map_err(|err| TestError {
                location,
                kind: TestErrorKind::Shell(err),
            })
            .and_then(|()| self.run(code))
    }

    /// Run Nushell code and return the raw [`PipelineExecutionData`].
    #[track_caller]
    pub fn run_raw(&mut self, code: impl AsRef<str>) -> Result<PipelineExecutionData> {
        self.run_raw_with_data(code, PipelineData::empty())
    }

    /// Run Nushell code with input data and return the raw execution results.
    ///
    /// This parses, compiles, and evaluates the code against the current engine state.
    #[track_caller]
    pub fn run_raw_with_data(
        &mut self,
        code: impl AsRef<str>,
        data: PipelineData,
    ) -> Result<PipelineExecutionData> {
        let location = TestLocation(Location::caller());
        let (delta, block) = self.parse_and_compile(code)?;
        self.engine_state.merge_delta(delta)?;
        nu_engine::eval_block::<WithoutDebug>(&self.engine_state, &mut self.stack, &block, data)
            .map_err(|err| TestError {
                location,
                kind: TestErrorKind::Shell(err),
            })
    }

    #[track_caller]
    pub fn parse_and_compile(&mut self, code: impl AsRef<str>) -> Result<(StateDelta, Arc<Block>)> {
        let location = TestLocation(Location::caller());
        let code = code.as_ref().as_bytes();

        let mut working_set = StateWorkingSet::new(&self.engine_state);
        let fname = format!("nu-tester-{}", self.fname_counter.get());
        let block = nu_parser::parse(&mut working_set, Some(&fname), code, false);

        if let Some(err) = working_set.parse_errors.into_iter().next() {
            return Err(TestError {
                location,
                kind: TestErrorKind::Parse(err),
            });
        }

        if let Some(err) = working_set.compile_errors.into_iter().next() {
            return Err(TestError {
                location,
                kind: TestErrorKind::Compile(err),
            });
        }

        Ok((working_set.delta, block))
    }

    #[track_caller]
    fn extract_value<T: FromValue>(
        pipeline_execution_data: PipelineExecutionData,
    ) -> Result<T, TestError> {
        let pipeline_data = pipeline_execution_data.body;
        let value = pipeline_data.into_value(Span::test_data())?;
        let value = T::from_value(value)?;
        Ok(value)
    }

    /// Run Nushell code that completion types from the facts its commands declare (`follows`,
    /// `columns`, `input_output_types`), and fail when the value is not of that type.
    #[track_caller]
    pub fn run_as_typed(&mut self, code: impl AsRef<str>) -> Result<Value> {
        let location = TestLocation(Location::caller());
        let (delta, block) = self.clone().parse_and_compile(&code)?;
        let mut parsed = self.engine_state.clone();
        parsed.merge_delta(delta)?;
        let working_set = StateWorkingSet::new(&parsed);
        let ty = block.pipelines.last().and_then(|last| {
            Flow::new(&working_set).flowing_into(&block.pipelines, last.elements.len())
        });
        let got = self.run(code)?;
        match ty {
            Some(ty) if !is_typed_as(&got, &ty) => Err(TestError {
                location,
                kind: TestErrorKind::UnexpectedType { ty, got },
            }),
            _ => Ok(got),
        }
    }

    /// Test examples of a command.
    #[track_caller]
    pub fn examples(&mut self, command: impl Command + 'static) -> Result {
        self.examples_of(&command, |_| false)
    }

    /// Test the examples of a command that an engine state holds, but those `skip` leaves out. One
    /// that shows a result must give it, with the columns of each record in the order shown. One
    /// that shows none is parsed and compiled only.
    #[track_caller]
    pub fn examples_of(
        &mut self,
        command: &dyn Command,
        mut skip: impl FnMut(&Example) -> bool,
    ) -> Result {
        let location = TestLocation(Location::caller());
        for example in command.examples() {
            if skip(&example) {
                continue;
            }
            let outcome = match example.result {
                None => self.parse_and_compile(example.example).map(drop),
                Some(expected) => (self.clone().run_as_typed(example.example)).and_then(|got| {
                    match got == expected && in_same_order(&got, &expected) {
                        true => Ok(()),
                        false => Err(TestError {
                            location,
                            kind: TestErrorKind::UnexpectedValue { expected, got },
                        }),
                    }
                }),
            };
            outcome.map_err(|err| TestError {
                location,
                kind: TestErrorKind::ExampleFailed {
                    command: command.name().to_string(),
                    description: example.description.to_string(),
                    code: example.example.to_string(),
                    err: Box::new(err.kind),
                },
            })?;
        }

        Ok(())
    }
}

/// Whether the records in `a` and `b`, which are equal, have their columns in the same order: a
/// record equals another with the same columns in any order.
fn in_same_order(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Record { val: a, .. }, Value::Record { val: b, .. }) => {
            a.columns().eq(b.columns())
                && a.values().zip(b.values()).all(|(a, b)| in_same_order(a, b))
        }
        (Value::List { vals: a, .. }, Value::List { vals: b, .. }) => {
            a.iter().zip(b).all(|(a, b)| in_same_order(a, b))
        }
        _ => true,
    }
}

/// Whether `value` has the columns that `ty` lists, no fewer and no more, and is of its type
/// otherwise. A table has the columns that every row has: a row may have another, as an alias
/// that `which` lists has a `definition`, if there is one without. A null is of any type, as in
/// completion, and columns go by name, as completion offers them.
fn is_typed_as(value: &Value, ty: &Type) -> bool {
    let has = |val: &Record, columns: &CollectionColumns<Type>| {
        (columns.iter()).all(|(name, ty)| val.get(name).is_some_and(|cell| is_typed_as(cell, ty)))
    };
    match (ty, value) {
        (Type::Any, _) | (_, Value::Nothing { .. }) => true,
        (Type::List(_) | Type::Table(_), Value::List { vals, .. }) => {
            let ty = row_of(ty);
            let exact = |row: &Value| is_typed_as(row, &ty);
            vals.iter().all(|row| match (&ty, row) {
                (Type::Record(columns), Value::Record { val, .. }) => has(val, columns),
                _ => exact(row),
            }) && (vals.is_empty() || vals.iter().any(exact))
        }
        (Type::Record(columns), Value::Record { val, .. }) => {
            columns.is_empty() || columns.len() == val.len() && has(val, columns)
        }
        (Type::OneOf(types), value) => types.iter().any(|ty| is_typed_as(value, ty)),
        (ty, value) => value.get_type().is_subtype_of(ty),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::{test_list, test_record};
    use std::env;

    #[test]
    fn inherit_rust_toolchain_env_preserves_path() {
        let inherited: Vec<Value> =
            env::split_paths(&env::var_os("PATH").expect("PATH not available in env"))
                .map(|entry| Value::test_string(entry.to_string_lossy()))
                .collect();
        let marker = "/nu/test/support/deps";

        let path = test()
            .prepend_path([marker])
            .inherit_rust_toolchain_env()
            .path();

        assert_eq!(path.first(), Some(&Value::test_string(marker)));
        assert!(path.ends_with(&inherited));
    }

    #[test]
    fn an_example_shows_the_columns_of_its_records_in_order() -> Result {
        for (shown, holds) in [("{b: 2, a: 1}", true), ("{a: 1, b: 2}", false)] {
            let mut tester = test();
            tester.run::<()>(format!(
                "@example '' {{ {{b: 2, a: 1}} }} --result {shown}\ndef f [] {{}}"
            ))?;
            let engine = tester.engine_state.clone();
            let f = engine.find_decl(b"f", &[]).expect("`f` is defined");
            let shows = tester.examples_of(engine.get_decl(f), |_| false);
            assert_eq!(shows.is_ok(), holds, "{shown}");
        }
        Ok(())
    }

    #[test]
    fn every_row_of_a_list_is_of_its_type() {
        assert!(is_typed_as(&test_list![1, 2], &Type::list(Type::Int)));
        assert!(!is_typed_as(&test_list![1, "a"], &Type::list(Type::Int)));
    }

    #[test]
    fn a_table_has_the_columns_that_every_row_has() {
        let (a, ab) = (
            test_record! { "a" => 1 },
            test_record! { "a" => 1, "b" => 2 },
        );
        let table = Type::Table([("a", Type::Int)].into());
        for (rows, holds) in [
            (test_list![a.clone(), ab.clone()], true),
            (test_list![ab.clone(), ab], false),
            (test_list![a, test_record! { "b" => 2 }], false),
        ] {
            assert_eq!(is_typed_as(&rows, &table), holds, "{rows:?}");
        }
    }
}
