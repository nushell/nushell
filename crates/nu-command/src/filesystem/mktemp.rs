use nu_engine::command_prelude::*;
use nu_protocol::shell_error::generic::GenericError;
use std::path::PathBuf;
use uucore::{localized_help_template, translate};

#[derive(Clone)]
pub struct Mktemp;

impl Command for Mktemp {
    fn name(&self) -> &str {
        "mktemp"
    }

    fn description(&self) -> &str {
        "Create temporary files or directories using uutils/coreutils mktemp."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec![
            "create",
            "directory",
            "file",
            "folder",
            "temporary",
            "coreutils",
        ]
    }

    fn signature(&self) -> Signature {
        Signature::build("mktemp")
            .input_output_types(vec![(Type::Nothing, Type::String)])
            .optional(
                "template",
                SyntaxShape::String,
                "Optional pattern from which the name of the file or directory is derived. Must contain at least three 'X's in last component.",
            )
            .named("suffix", SyntaxShape::String, "Append suffix to template; must not contain a slash.", None)
            .named("tmpdir-path", SyntaxShape::Filepath, "Interpret TEMPLATE relative to tmpdir-path. If tmpdir-path is not set use $TMPDIR.", Some('p'))
            .switch("tmpdir", "Interpret TEMPLATE relative to the system temporary directory. It is implied if template is not provided.", Some('t'))
            .switch("directory", "Create a directory instead of a file.", Some('d'))
            .switch("dry", "Don't create a file and just return the path that would have been created.", None)
            .category(Category::FileSystem)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Make a temporary file with the given suffix and read its extension.",
                example: "let f = (mktemp --suffix .txt); let ext = ($f | path parse | get extension); rm $f; $ext",
                result: Some(Value::test_string("txt")),
            },
            Example {
                description: "Make a temporary directory and confirm that it exists.",
                example: "let d = (mktemp -d); let exists = ($d | path exists); rm -r $d; $exists",
                result: Some(Value::test_bool(true)),
            },
            Example {
                description: "Predict the stem of a temporary file name in the system temp directory without creating it.",
                example: "mktemp --dry -t testfile.XXX | path parse | get stem",
                result: Some(Value::test_string("testfile")),
            },
            Example {
                description: "Make a temporary file from a template in the current directory and confirm it exists.",
                example: "let f = (mktemp testfile.XXX); let ok = ($f | path exists); rm $f; $ok",
                result: Some(Value::test_bool(true)),
            },
            Example {
                description: "Create a temporary file inside a specific directory.",
                example: "let d = (mktemp -d); let f = (mktemp --tmpdir-path $d); let inside = (($f | path dirname) == $d); rm -r $d; $inside",
                result: Some(Value::test_bool(true)),
            },
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        // setup the uutils error translation
        let _ = localized_help_template("mktemp");

        let span = call.head;
        let template = call
            .rest(engine_state, stack, 0)?
            .first()
            .cloned()
            .map(|i: Spanned<String>| i.item);
        let directory = call.has_flag(engine_state, stack, "directory")?;
        let dry_run = call.has_flag(engine_state, stack, "dry")?;
        let suffix = call.get_flag(engine_state, stack, "suffix")?;
        let tmpdir = template.is_none() || call.has_flag(engine_state, stack, "tmpdir")?;
        let tmpdir_path = call
            .get_flag(engine_state, stack, "tmpdir-path")?
            .map(|i: Spanned<PathBuf>| i.item);
        let template = template.unwrap_or("tmp.XXXXXXXXXX".to_string()); // same as default in coreutils

        let tmpdir = if tmpdir_path.is_some() {
            tmpdir_path
        } else if tmpdir {
            Some(std::env::temp_dir())
        } else {
            Some(engine_state.cwd(Some(stack))?.into_std_path_buf())
        };

        let options = uu_mktemp::Options {
            directory,
            dry_run,
            quiet: false,
            suffix,
            template: template.into(),
            tmpdir,
            treat_as_template: true,
        };

        let res = match uu_mktemp::mktemp(&options) {
            Ok(res) => res
                .into_os_string()
                .into_string()
                .map_err(|_| ShellError::NonUtf8 { span })?,
            Err(error) => {
                return Err(ShellError::Generic(GenericError::new_internal(
                    format!("{error}"),
                    translate!(&error.to_string()),
                )));
            }
        };
        Ok(PipelineData::value(Value::string(res, span), None))
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Mktemp)
    }
}
