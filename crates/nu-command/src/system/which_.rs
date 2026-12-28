use nu_engine::{command_prelude::*, env, scope::ScopeData};
use nu_protocol::engine::{CommandType, named_flags::call_has_flag};
use nu_protocol::{DeclId, PipelineMetadata};
use std::collections::{BTreeSet, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use which::WhichConfig;
use which::sys::{RealSys, Sys};

#[derive(Clone)]
pub struct Which;

impl Command for Which {
    fn name(&self) -> &str {
        "which"
    }

    fn signature(&self) -> Signature {
        Signature::build("which")
            .input_output_types(vec![(Type::Nothing, Type::table())])
            .allow_variants_without_examples(true)
            .param(Parameter::Rest(
                PositionalArg::new("applications", SyntaxShape::String)
                    .desc("Application(s).")
                    .completion(Completion::Builtin(BuiltinCompletion::Command {
                        internal_only: false,
                    })),
            ))
            .switch("all", "List all executables.", Some('a'))
            .category(Category::System)
    }

    fn description(&self) -> &str {
        "Finds a program file, alias or custom command. If `application` is not provided, all deduplicated commands will be returned."
    }

    fn extra_description(&self) -> &str {
        "This can be used in constants, for example to `source` a file only if a program is installed. In a script
or `config.nu`, `PATH` is then the one from before the file runs."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec![
            "find",
            "path",
            "location",
            "command",
            "whereis",     // linux binary to find binary locations in path
            "get-command", // powershell command to find commands and binaries in path
        ]
    }

    fn is_const(&self) -> bool {
        true
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let working_set = StateWorkingSet::new(engine_state);
        // Why: local declarations depend on the call site, not where the argument originated.
        which(&working_set, stack, call, |stack, name| {
            ScopeData::new(engine_state, stack).find_decl(name.as_bytes(), call.head)
        })
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        // Also finds the commands and aliases defined further up in the file that is being parsed.
        which(working_set, stack, call, |_, name| {
            working_set.find_decl(name.as_bytes())
        })
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Find if the 'myapp' application is available",
                example: "which myapp",
                result: None,
            },
            Example {
                description: "Find all executables across all paths without deduplication",
                example: "which -a",
                result: None,
            },
            Example {
                description: "Load a file with aliases only if a program is installed",
                example: "source (if (which bat | is-not-empty) { 'bat-aliases.nu' })",
                result: None,
            },
        ]
    }
}

/// Returns the source file path that covers `span`, if any.
fn file_for_span(working_set: &StateWorkingSet, span: Span) -> Option<String> {
    working_set
        .files()
        .find(|f| f.covered_span.contains_span(span))
        .map(|f| f.name.to_string())
}

/// Returns the source file path for a declaration, if it can be determined.
///
/// - Aliases: resolved via `decl_span()` (the alias expansion span)
/// - Custom commands: resolved from the block's span via `block_id()`
/// - Plugins: resolved from the plugin identity's filename
/// - Known externals (`extern` declarations): resolved via `decl_span()`
fn file_for_decl(
    working_set: &StateWorkingSet,
    decl: &dyn nu_protocol::engine::Command,
) -> Option<String> {
    if let Some(block_id) = decl.block_id() {
        return working_set
            .get_block(block_id)
            .span
            .and_then(|sp| file_for_span(working_set, sp));
    }
    #[cfg(feature = "plugin")]
    if decl.is_plugin() {
        return decl
            .plugin_identity()
            .map(|id| id.filename().to_string_lossy().to_string());
    }
    if let Some(span) = decl.decl_span() {
        return file_for_span(working_set, span);
    }
    None
}

// Shortcut for creating an entry to the output table.
fn entry(
    arg: impl Into<String>,
    path: impl Into<String>,
    cmd_type: CommandType,
    definition: Option<String>,
    file: Option<String>,
    span: Span,
) -> Value {
    let arg = arg.into();
    let path = path.into();
    let path_value = if path.is_empty() {
        file.unwrap_or_default()
    } else {
        path.clone()
    };

    let mut record = record! {
        "command" => Value::string(arg, span),
        "path" => Value::string(path_value, span),
        "type" => Value::string(cmd_type.to_string(), span),
    };

    if let Some(def) = definition {
        record.insert("definition", Value::string(def, span));
    }

    Value::record(record, span)
}

/// The entry for a declaration that is called `name`.
fn decl_entry(working_set: &StateWorkingSet, decl_id: DeclId, name: String, span: Span) -> Value {
    let decl = working_set.get_decl(decl_id);
    let definition = if decl.command_type() == CommandType::Alias {
        decl.as_alias().map(|alias| {
            String::from_utf8_lossy(working_set.get_span_contents(alias.wrapped_call.span))
                .to_string()
        })
    } else {
        None
    };
    let file = file_for_decl(working_set, decl);
    entry(name, "", decl.command_type(), definition, file, span)
}

/// Reads `$env.PATHEXT` from the shell environment as an `OsString`, mirroring
/// how `PATH` is read for lookups. The lookup ignores case on Windows, as
/// every environment variable name does there.
///
/// When the shell environment has no visible `PATHEXT`, a value that was
/// explicitly hidden (e.g. `hide-env PATHEXT`) stays hidden: `None` is
/// returned rather than resurrecting the hidden value from the process
/// environment. Only when the shell has never seen `PATHEXT` do we fall back
/// to the process `PATHEXT`, so default behavior is unchanged. Returns `None`
/// when unset everywhere, which is the normal case on non-Windows systems.
fn env_path_ext(engine_state: &EngineState, stack: &Stack) -> Option<OsString> {
    if let Some(value) = stack.get_env_var(engine_state, "PATHEXT") {
        return env::env_to_string("PATHEXT", value, engine_state, stack)
            .ok()
            .map(OsString::from);
    }
    if stack.is_env_var_hidden("PATHEXT") {
        None
    } else {
        std::env::var_os("PATHEXT")
    }
}

/// A [`which::sys::Sys`] that behaves like the real system in every respect
/// except that `PATHEXT` is sourced from nushell's environment (`$env.PATHEXT`)
/// instead of the process environment. This lets `which` honor in-shell changes
/// to `PATHEXT` (for example via `with-env`), the same way it already honors
/// in-shell changes to `PATH` (which is passed in explicitly).
#[derive(Clone)]
struct NuWhichSys {
    path_ext: Option<OsString>,
}

impl Sys for NuWhichSys {
    type ReadDirEntry = std::fs::DirEntry;
    type Metadata = std::fs::Metadata;

    fn is_windows(&self) -> bool {
        RealSys.is_windows()
    }

    fn current_dir(&self) -> std::io::Result<PathBuf> {
        RealSys.current_dir()
    }

    fn home_dir(&self) -> Option<PathBuf> {
        RealSys.home_dir()
    }

    fn env_split_paths(&self, paths: &OsStr) -> Vec<PathBuf> {
        RealSys.env_split_paths(paths)
    }

    fn env_path(&self) -> Option<OsString> {
        RealSys.env_path()
    }

    fn env_path_ext(&self) -> Option<OsString> {
        self.path_ext.clone()
    }

    // `env_windows_path_ext` is deliberately left as the trait default, which
    // re-parses `self.env_path_ext()` on every call. `RealSys` overrides it to
    // cache the process `PATHEXT` in a process-wide `OnceLock`, which would
    // ignore `$env.PATHEXT`; the default keeps our value authoritative.

    fn metadata(&self, path: &Path) -> std::io::Result<Self::Metadata> {
        RealSys.metadata(path)
    }

    fn symlink_metadata(&self, path: &Path) -> std::io::Result<Self::Metadata> {
        RealSys.symlink_metadata(path)
    }

    fn read_dir(
        &self,
        path: &Path,
    ) -> std::io::Result<Box<dyn Iterator<Item = std::io::Result<Self::ReadDirEntry>>>> {
        RealSys.read_dir(path)
    }

    fn is_valid_executable(&self, path: &Path) -> std::io::Result<bool> {
        RealSys.is_valid_executable(path)
    }
}

fn get_first_entry_in_path(
    item: &str,
    span: Span,
    cwd: impl AsRef<Path>,
    paths: impl AsRef<OsStr>,
    path_ext: &Option<OsString>,
) -> Option<Value> {
    WhichConfig::new_with_sys(NuWhichSys {
        path_ext: path_ext.clone(),
    })
    .binary_name(item.into())
    .custom_cwd(cwd.as_ref().to_path_buf())
    .custom_path_list(paths.as_ref().to_os_string())
    .first_result()
    .map(|path| {
        let full_path = path.to_string_lossy().to_string();
        entry(
            item,
            full_path.clone(),
            CommandType::External,
            None,
            Some(full_path),
            span,
        )
    })
    .ok()
}

fn get_all_entries_in_path(
    item: &str,
    span: Span,
    cwd: impl AsRef<Path>,
    paths: impl AsRef<OsStr>,
    path_ext: &Option<OsString>,
) -> Vec<Value> {
    // The results may contain the same canonical path more than once. On systems
    // where PATH contains both a real directory and a symlink pointing to the same
    // place (e.g. `/usr/bin` and `/bin -> /usr/bin` on WSL/Debian), the same path
    // would appear multiple times. The HashSet deduplicates those before we build
    // the output rows.
    let mut seen = HashSet::new();
    WhichConfig::new_with_sys(NuWhichSys {
        path_ext: path_ext.clone(),
    })
    .binary_name(item.into())
    .custom_cwd(cwd.as_ref().to_path_buf())
    .custom_path_list(paths.as_ref().to_os_string())
    .all_results()
    .map(|iter| {
        iter.filter(|path| seen.insert(path.clone()))
            .map(|path| {
                let full_path = path.to_string_lossy().to_string();
                entry(
                    item,
                    full_path.clone(),
                    CommandType::External,
                    None,
                    Some(full_path),
                    span,
                )
            })
            .collect()
    })
    .unwrap_or_default()
}

fn list_all_executables(
    working_set: &StateWorkingSet,
    paths: impl AsRef<OsStr>,
    path_ext: &Option<OsString>,
    all: bool,
    span: Span,
) -> Vec<Value> {
    let mut names = BTreeSet::new();
    working_set.traverse_commands(|name, _| {
        names.insert(name.to_vec());
    });
    // Look the names up, since a definition further up in the file can shadow or hide a command.
    let decls: Vec<_> = names
        .into_iter()
        .filter_map(|name| working_set.find_decl(&name).map(|id| (name, id)))
        .collect();

    let mut results = Vec::with_capacity(decls.len());
    let mut seen_commands = HashSet::with_capacity(decls.len());

    for (name_bytes, decl_id) in decls {
        let name = String::from_utf8_lossy(&name_bytes).to_string();
        seen_commands.insert(name.clone());
        results.push(decl_entry(working_set, decl_id, name, span));
    }

    // Add PATH executables
    let path_iter = RealSys
        .env_split_paths(paths.as_ref())
        .into_iter()
        .filter_map(|dir| fs::read_dir(dir).ok())
        .flat_map(|entries| entries.flatten())
        .map(|entry| entry.path())
        .filter_map(|path| {
            if !path.is_executable(path_ext.as_deref()) {
                return None;
            }
            let filename = path.file_name()?.to_string_lossy().to_string();

            if !all && !seen_commands.insert(filename.clone()) {
                return None;
            }

            let full_path = path.to_string_lossy().to_string();
            Some(entry(
                filename,
                full_path.clone(),
                CommandType::External,
                None,
                Some(full_path),
                span,
            ))
        });

    results.extend(path_iter);
    results
}

#[derive(Debug)]
struct WhichArgs {
    applications: Vec<Spanned<String>>,
    all: bool,
}

fn which_single(
    application: Spanned<String>,
    all: bool,
    lookup: impl FnOnce(&str, Span) -> Option<Value>,
    cwd: impl AsRef<Path>,
    paths: impl AsRef<OsStr>,
    path_ext: &Option<OsString>,
) -> Vec<Value> {
    let cwd = cwd.as_ref();
    let paths = paths.as_ref();
    let (external, prog_name) = if application.item.starts_with('^') {
        (true, application.item[1..].to_string())
    } else {
        (false, application.item.clone())
    };

    // If prog_name is an external command, don't search for nu-specific programs.
    // If all is false, we can save some time by only searching for the first match.
    match (all, external) {
        (true, true) => get_all_entries_in_path(&prog_name, application.span, cwd, paths, path_ext),
        (true, false) => {
            let mut output: Vec<Value> = vec![];
            if let Some(entry) = lookup(&prog_name, application.span) {
                output.push(entry);
            }
            output.extend(get_all_entries_in_path(
                &prog_name,
                application.span,
                cwd,
                paths,
                path_ext,
            ));
            output
        }
        (false, true) => {
            get_first_entry_in_path(&prog_name, application.span, cwd, paths, path_ext)
                .into_iter()
                .collect()
        }
        (false, false) => lookup(&prog_name, application.span)
            .or_else(|| get_first_entry_in_path(&prog_name, application.span, cwd, paths, path_ext))
            .into_iter()
            .collect(),
    }
}

fn which(
    working_set: &StateWorkingSet,
    stack: &mut Stack,
    call: &Call,
    find_decl: impl Fn(&Stack, &str) -> Option<DeclId>,
) -> Result<PipelineData, ShellError> {
    let engine_state = working_set.permanent();
    let head = call.head;
    let which_args = WhichArgs {
        applications: call.rest(engine_state, stack, 0)?,
        all: call_has_flag(call, stack, &Which, "all")?,
    };

    let mut output = vec![];

    let cwd = engine_state.cwd_as_string(Some(stack))?;

    // PATH may not be set in minimal environments (e.g. plugin test harnesses).
    // In that case we can still resolve built-ins, aliases, custom commands and
    // known externals; we just won't find any PATH-based binaries.
    let paths = env::path_str(engine_state, stack, head).unwrap_or_default();

    // Source PATHEXT from the shell environment so `which` honors in-shell
    // changes to `$env.PATHEXT`, just like it already honors `$env.PATH`.
    let path_ext = env_path_ext(engine_state, stack);

    let metadata = PipelineMetadata::default().with_path_columns(vec!["path".into()]);

    if which_args.applications.is_empty() {
        return Ok(
            list_all_executables(working_set, &paths, &path_ext, which_args.all, head)
                .into_iter()
                .into_pipeline_data(head, engine_state.signals().clone())
                .set_metadata(Some(metadata)),
        );
    }

    for app in which_args.applications {
        let values = which_single(
            app,
            which_args.all,
            |name, span| {
                find_decl(stack, name).map(|id| decl_entry(working_set, id, name.to_string(), span))
            },
            &cwd,
            &paths,
            &path_ext,
        );
        output.extend(values);
    }

    Ok(output
        .into_iter()
        .into_pipeline_data(head, engine_state.signals().clone())
        .set_metadata(Some(metadata)))
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Which)
    }
}

// --------------------
// Copied from https://docs.rs/is_executable/ v1.0.5
// Removed path.exists() check in `mod windows`.

/// An extension trait for `std::fs::Path` providing an `is_executable` method.
///
/// See the module documentation for examples.
pub trait IsExecutable {
    /// Returns `true` if there is a file at the given path and it is
    /// executable. Returns `false` otherwise.
    ///
    /// On Windows, `path_ext` is the shell's `PATHEXT` (`$env.PATHEXT`) used to
    /// decide whether a file extension counts as executable; passing `None`
    /// falls back to checking the binary type. On other platforms it is ignored.
    ///
    /// See the module documentation for details.
    fn is_executable(&self, path_ext: Option<&OsStr>) -> bool;
}

#[cfg(unix)]
mod unix {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use super::IsExecutable;

    impl IsExecutable for Path {
        fn is_executable(&self, _path_ext: Option<&std::ffi::OsStr>) -> bool {
            let metadata = match self.metadata() {
                Ok(metadata) => metadata,
                Err(_) => return false,
            };
            let permissions = metadata.permissions();
            metadata.is_file() && permissions.mode() & 0o111 != 0
        }
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows::Win32::Storage::FileSystem::GetBinaryTypeW;
    use windows::core::PCWSTR;

    use super::IsExecutable;

    impl IsExecutable for Path {
        fn is_executable(&self, path_ext: Option<&std::ffi::OsStr>) -> bool {
            // Check using file extension against the shell's `$env.PATHEXT`.
            if let Some(pathext) = path_ext
                && let Some(extension) = self.extension()
            {
                let extension = extension.to_string_lossy();

                // Originally taken from:
                // https://github.com/nushell/nushell/blob/93e8f6c05e1e1187d5b674d6b633deb839c84899/crates/nu-cli/src/completion/command.rs#L64-L74
                return pathext
                    .to_string_lossy()
                    .split(';')
                    // Filter out empty tokens and ';' at the end
                    .filter(|f| f.len() > 1)
                    .any(|ext| {
                        // Cut off the leading '.' character
                        let ext = &ext[1..];
                        extension.eq_ignore_ascii_case(ext)
                    });
            }

            // Check using file properties
            // This code is only reached if there is no file extension or retrieving PATHEXT fails
            let windows_string: Vec<u16> = self.as_os_str().encode_wide().chain(Some(0)).collect();
            let mut binary_type: u32 = 0;

            let result =
                unsafe { GetBinaryTypeW(PCWSTR(windows_string.as_ptr()), &mut binary_type) };
            if result.is_ok()
                && let 0..=6 = binary_type
            {
                return true;
            }

            false
        }
    }
}

// For WASI, we can't check if a file is executable
// Since wasm and wasi
//  is not supposed to add executables ideologically,
// specify them collectively
#[cfg(any(target_os = "wasi", target_family = "wasm"))]
mod wasm {
    use std::path::Path;

    use super::IsExecutable;

    impl IsExecutable for Path {
        fn is_executable(&self, _path_ext: Option<&std::ffi::OsStr>) -> bool {
            false
        }
    }
}
