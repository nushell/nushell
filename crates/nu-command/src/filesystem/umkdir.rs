use super::util::get_mode_flag;
use nu_engine::command_prelude::*;
use nu_protocol::{NuGlob, shell_error::generic::GenericError};
use std::path::Path;
use uu_mkdir::mkdir;
use uucore::{fs::dir_strip_dot_for_creation, localized_help_template, translate};

#[derive(Clone)]
pub struct UMkdir;

const IS_RECURSIVE: bool = true;

impl Command for UMkdir {
    fn name(&self) -> &str {
        "mkdir"
    }

    fn description(&self) -> &str {
        "Create directories, with intermediary directories if required using uutils/coreutils mkdir."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec![
            "directory",
            "folder",
            "create",
            "make_dirs",
            "coreutils",
            "md",
        ]
    }

    fn signature(&self) -> Signature {
        Signature::build("mkdir")
            .input_output_types(vec![
                (Type::Nothing, Type::Nothing),
                (
                    Type::Nothing,
                    Type::Table(
                        vec![
                            ("path".to_string(), Type::String),
                            ("created".to_string(), Type::Bool),
                            (
                                "error".to_string(),
                                Type::one_of([Type::Nothing, Type::String]),
                            ),
                        ]
                        .into(),
                    ),
                ),
            ])
            .rest(
                "rest",
                SyntaxShape::OneOf(vec![SyntaxShape::GlobPattern, SyntaxShape::Directory]),
                "The name(s) of the path(s) to create.",
            )
            .switch(
                "verbose",
                "Print a message for each created directory.",
                Some('v'),
            )
            .switch(
                "fail-if-exists",
                "Error if a target path already exists instead of treating it as success.",
                None,
            )
            .named(
                "mode",
                SyntaxShape::String,
                "The directory permissions to use when creating a new directory (Unix only).",
                Some('m'),
            )
            .category(Category::FileSystem)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        // setup the uutils error translation
        let _ = localized_help_template("mkdir");

        let cwd = engine_state.cwd(Some(stack))?.into_std_path_buf();
        let mut directories = call
            .rest::<Spanned<NuGlob>>(engine_state, stack, 0)?
            .into_iter()
            .map(|dir| {
                (
                    nu_path::expand_path_with(dir.item.as_ref(), &cwd, dir.item.is_expand()),
                    dir.span,
                )
            })
            .peekable();

        let is_verbose = call.has_flag(engine_state, stack, "verbose")?;
        let fail_if_exists = call.has_flag(engine_state, stack, "fail-if-exists")?;
        #[cfg_attr(not(unix), allow(unused_variables))]
        let mode = get_mode_flag(engine_state, stack, call)?;

        if directories.peek().is_none() {
            return Err(ShellError::MissingParameter {
                param_name: "requires directory paths".to_string(),
                span: call.head,
            });
        }

        let config = uu_mkdir::Config {
            recursive: IS_RECURSIVE,
            mode: None,
            verbose: false,
            set_security_context: false,
            context: None,
        };

        let mut verbose_out = Vec::new();
        let mut err = None;
        for (dir, dir_span) in directories {
            #[cfg(unix)]
            let leaf_mode = mode;
            #[cfg(not(unix))]
            let leaf_mode: Option<u32> = None;

            // With `--fail-if-exists` or Unix `--mode`, create any missing parents
            // recursively using default permissions, then create only the leaf
            // non-recursively so the kernel reports `AlreadyExists` for existing
            // targets without touching their permissions and applies `mode & !umask`
            // on newly created directories.
            if (fail_if_exists || leaf_mode.is_some()) && !dir.as_os_str().is_empty() {
                let target = dir_strip_dot_for_creation(&dir);
                let parent_err = target
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .and_then(|parent| mkdir(parent, &config).err());

                let (created, error_message) = match parent_err {
                    Some(error) => (false, Some(format!("{}: {error}", dir.display()))),
                    None => match create_leaf_dir(&target, leaf_mode) {
                        Ok(()) => (true, None),
                        Err(error)
                            if !fail_if_exists
                                && error.kind() == std::io::ErrorKind::AlreadyExists
                                && target.is_dir() =>
                        {
                            (false, None)
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                            (false, Some(format!("{}: File exists", dir.display())))
                        }
                        Err(error) => (false, Some(format!("{}: {error}", dir.display()))),
                    },
                };

                if is_verbose {
                    verbose_out.push(
                        record! {
                            "path" => Value::string(dir.display().to_string(), call.head),
                            "created" => Value::bool(created, call.head),
                            "error" => error_message.map_or_else(
                                || Value::nothing(call.head),
                                |msg| Value::string(msg, call.head),
                            ),
                        }
                        .into_value(call.head),
                    );
                } else if let Some(message) = error_message {
                    err = Some(ShellError::Generic(GenericError::new(
                        message.clone(),
                        message,
                        dir_span,
                    )));
                }
                continue;
            }

            // `mkdir` is called with `recursive` set, so it succeeds silently
            // when the path is already there. Record that before the call, so
            // --verbose does not report an existing directory as created. This
            // is only used for the `created` display field, not for enforcing
            // `--fail-if-exists` (see above).
            let already_existed = dir.exists();

            if let Err(error) = mkdir(&dir, &config) {
                let shell_error = ShellError::Generic(GenericError::new(
                    format!("{error}"),
                    translate!(&error.to_string()),
                    dir_span,
                ));

                if is_verbose {
                    verbose_out.push(
                        record! {
                            "path" => Value::string(dir.display().to_string(), call.head),
                            "created" => Value::bool(false, call.head),
                            "error" => Value::string(format!("{error}"), call.head),
                        }
                        .into_value(call.head),
                    )
                } else {
                    err = Some(shell_error);
                }
            } else if is_verbose {
                verbose_out.push(
                    record! {
                        "path" => Value::string(dir.display().to_string(), call.head),
                        "created" => Value::bool(!already_existed, call.head),
                        "error" => Value::nothing(call.head),
                    }
                    .into_value(call.head),
                );
            }
        }

        if is_verbose {
            Ok(PipelineData::value(
                Value::list(verbose_out, call.head),
                None,
            ))
        } else if let Some(err) = err {
            Err(err)
        } else {
            Ok(PipelineData::empty())
        }
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Make a directory named foo.",
                example: "mkdir foo",
                result: None,
            },
            Example {
                description: "Make a directory, erroring if it already exists.",
                example: "mkdir --fail-if-exists foo",
                result: None,
            },
            Example {
                description: "Make multiple directories and show the paths created, as absolute paths.",
                example: "mkdir -v foo/bar foo2",
                // The reported paths are expanded against the working
                // directory, so the output cannot be written down as a literal.
                result: None,
            },
        ]
    }
}

fn create_leaf_dir(
    path: &Path,
    #[cfg_attr(not(unix), allow(unused_variables))] mode: Option<u32>,
) -> std::io::Result<()> {
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::DirBuilderExt;

        return std::fs::DirBuilder::new().mode(mode).create(path);
    }

    std::fs::create_dir(path)
}
