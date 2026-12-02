use crate::{DirBuilder, DirInfo, ExcludeGlob, FileInfo, SeenSet};
use nu_engine::command_prelude::*;
use nu_glob::MatchOptions;
use nu_protocol::Effect;
use nu_protocol::{
    DeprecationEntry, DeprecationType, NuGlob, PipelineMetadata, ReportMode, Signals,
};
use serde::Deserialize;
use std::path::Path;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct Du;

#[derive(Deserialize, Clone, Debug)]
pub struct DuArgs {
    path: Option<Spanned<NuGlob>>,
    deref: bool,
    long: bool,
    all: bool,
    exclude: Option<Spanned<NuGlob>>,
    #[serde(rename = "max-depth")]
    max_depth: Option<Spanned<i64>>,
    #[serde(rename = "min-size")]
    min_size: Option<Spanned<i64>>,
}

impl Command for Du {
    fn name(&self) -> &str {
        "du"
    }

    fn description(&self) -> &str {
        "Find disk usage sizes of specified items."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["disk", "usage", "size", "space"]
    }

    fn signature(&self) -> Signature {
        Signature::build("du")
            .effect(Effect::Reads)
            .input_output_types(vec![(
                Type::Nothing,
                Type::Table(
                    [
                        ("path", Type::String),
                        ("apparent", Type::Filesize),
                        ("physical", Type::Filesize),
                    ]
                    .into(),
                ),
            )])
            .allow_variants_without_examples(true)
            .param(
                PositionalArg::new(
                    "path",
                    SyntaxShape::OneOf(vec![SyntaxShape::GlobPattern, SyntaxShape::String]),
                )
                .desc("Starting directory.")
                .completion(Completion::Builtin(BuiltinCompletion::Path {
                    exists: true,
                    dirs: false,
                    last_is_target: false,
                }))
                .rest(),
            )
            .switch(
                "deref",
                "Dereference symlinks to their targets for size.",
                Some('r'),
            )
            .switch(
                "long",
                "Get underlying directories and files for each entry.",
                Some('l'),
            )
            .named(
                "exclude",
                SyntaxShape::GlobPattern,
                "Exclude these file names.",
                Some('x'),
            )
            .named(
                "max-depth",
                SyntaxShape::Int,
                "Directory recursion limit.",
                Some('d'),
            )
            .named(
                "min-size",
                SyntaxShape::Int,
                "Exclude files below this size from the totals (deprecated).",
                Some('m'),
            )
            .switch(
                "all",
                "Let glob patterns match hidden names (those starting with '.') at any depth.",
                Some('a'),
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
        let tag = call.head;
        let min_size: Option<Spanned<i64>> = call.get_flag(engine_state, stack, "min-size")?;
        let max_depth: Option<Spanned<i64>> = call.get_flag(engine_state, stack, "max-depth")?;
        if let Some(ref max_depth) = max_depth
            && max_depth.item < 0
        {
            return Err(ShellError::NeedsPositiveValue {
                span: max_depth.span,
            });
        }
        if let Some(ref min_size) = min_size
            && min_size.item < 0
        {
            return Err(ShellError::NeedsPositiveValue {
                span: min_size.span,
            });
        }
        let deref = call.has_flag(engine_state, stack, "deref")?;
        let long = call.has_flag(engine_state, stack, "long")?;
        let exclude = call.get_flag(engine_state, stack, "exclude")?;
        let current_dir = engine_state.cwd(Some(stack))?.into_std_path_buf();
        let all = call.has_flag(engine_state, stack, "all")?;

        let paths = call.rest::<Spanned<NuGlob>>(engine_state, stack, 0)?;
        let paths = if !call.has_positional_args(stack, 0) {
            None
        } else {
            Some(paths)
        };

        // Hard links are counted once per invocation, not once per path operand,
        // so a link shared between two operands is only reported under the first
        // one. The lock is only there to keep the lazy iterators `Send`.
        let seen = Arc::<Mutex<SeenSet>>::default();

        match paths {
            None => {
                let args = DuArgs {
                    path: None,
                    deref,
                    long,
                    all,
                    exclude,
                    max_depth,
                    min_size,
                };
                Ok(du_for_one_pattern(
                    args,
                    &current_dir,
                    tag,
                    engine_state.signals().clone(),
                    seen,
                )?
                .into_pipeline_data_with_metadata(
                    tag,
                    engine_state.signals().clone(),
                    PipelineMetadata {
                        path_columns: vec![String::from("path")],
                        ..Default::default()
                    },
                ))
            }
            Some(paths) => {
                let mut result_iters = vec![];
                for p in paths {
                    let args = DuArgs {
                        path: Some(p),
                        deref,
                        long,
                        all,
                        exclude: exclude.clone(),
                        max_depth,
                        min_size,
                    };
                    result_iters.push(du_for_one_pattern(
                        args,
                        &current_dir,
                        tag,
                        engine_state.signals().clone(),
                        seen.clone(),
                    )?)
                }

                // chain all iterators on result.
                Ok(result_iters
                    .into_iter()
                    .flatten()
                    .into_pipeline_data_with_metadata(
                        tag,
                        engine_state.signals().clone(),
                        PipelineMetadata {
                            path_columns: vec![String::from("path")],
                            ..Default::default()
                        },
                    ))
            }
        }
    }

    fn deprecation_info(&self) -> Vec<DeprecationEntry> {
        vec![DeprecationEntry {
            ty: DeprecationType::Flag("min-size".into()),
            report_mode: ReportMode::FirstUse,
            since: Some("0.118.0".into()),
            expected_removal: None,
            help: Some(
                "To hide small entries, filter the rows: `du | where apparent >= 1MB`. \
                 Directory totals still include every file."
                    .into(),
            ),
        }]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Disk usage of the current directory.",
                example: "du",
                result: None,
            },
            Example {
                description: "Disk usage of a temporary directory that holds one file.",
                example: "let d = (mktemp -d); 'hello' | save ($d | path join a.txt); let usage = (du $d); rm -r $d; $usage",
                result: None,
            },
            Example {
                description: "Measure the size of each top-level entry in a directory.",
                example: "du --max-depth 1 .",
                result: None,
            },
            Example {
                description: "Skip build output while measuring a directory tree.",
                example: "du --exclude target",
                result: None,
            },
            Example {
                description: "List every file that makes up a directory's size.",
                example: "du --long src",
                result: None,
            },
            Example {
                description: "Show only the entries of at least 1 MB.",
                example: "du | where apparent >= 1MB",
                result: None,
            },
            Example {
                description: "Measure every top-level entry, including hidden ones.",
                example: "du --all *",
                result: None,
            },
            Example {
                description: "Follow symbolic links and measure their targets instead of the links.",
                example: "du --deref link-to-dir",
                result: None,
            },
        ]
    }
}

fn du_for_one_pattern(
    args: DuArgs,
    current_dir: &Path,
    span: Span,
    signals: Signals,
    seen: Arc<Mutex<SeenSet>>,
) -> Result<impl Iterator<Item = Value> + Send + use<>, ShellError> {
    let exclude = args
        .exclude
        .map(|x| build_exclude_glob(x.item.as_ref(), x.span))
        .transpose()?;
    let glob_options = if args.all {
        None
    } else {
        let glob_options = MatchOptions {
            require_literal_leading_dot: true,
            ..Default::default()
        };
        Some(glob_options)
    };
    let paths = match args.path {
        Some(p) => nu_engine::glob_from(&p, current_dir, span, glob_options, signals.clone()),

        // The * pattern should never fail.
        None => nu_engine::glob_from(
            &Spanned {
                item: NuGlob::Expand("*".into()),
                span,
            },
            current_dir,
            span,
            None,
            signals.clone(),
        ),
    }
    .map(|f| f.1)?;

    let deref = args.deref;
    let long = args.long;
    let max_depth = args.max_depth.map(|f| f.item as u64);
    let min_size = args.min_size.map(|f| f.item as u64);

    let params = DirBuilder::new(span, min_size, deref, exclude, long);

    Ok(paths.filter_map(move |p| match p {
        Ok(a) => {
            let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
            if a.is_dir() {
                match DirInfo::new(a, &params, max_depth, span, &signals, &mut seen) {
                    Ok(v) => Some(Value::from(v)),
                    Err(_) => None,
                }
            } else {
                match FileInfo::new(a, deref, span, params.long) {
                    // A file operand goes through the same check as a file
                    // inside a directory: another link to an already counted
                    // file gets no row.
                    Ok(v) => {
                        if v.count_once(&mut seen) {
                            Some(Value::from(v))
                        } else {
                            None
                        }
                    }
                    Err(_) => None,
                }
            }
        }
        Err(e) => Some(Value::error(e, span)),
    }))
}

fn build_exclude_glob(pattern: &str, span: Span) -> Result<ExcludeGlob, ShellError> {
    match nu_experimental::DC_GLOB.get() {
        true => nu_glob::dc_glob::DcPattern::new(pattern)
            .map(ExcludeGlob::DcGlob)
            .map_err(|e| ShellError::InvalidGlobPattern {
                msg: e.to_string(),
                span,
            }),
        false => nu_glob::Pattern::new(pattern)
            .map(ExcludeGlob::Legacy)
            .map_err(|e| ShellError::InvalidGlobPattern {
                msg: e.msg.into(),
                span,
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::Du;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Du)
    }
}
