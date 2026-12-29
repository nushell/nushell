use crate::*;
use nu_protocol::engine::{EngineState, StateWorkingSet};

pub fn add_shell_command_context(mut engine_state: EngineState) -> EngineState {
    let delta = {
        let mut working_set = StateWorkingSet::new(&engine_state);

        macro_rules! bind_command {
            ( $( $command:expr ),* $(,)? ) => {
                $( working_set.add_decl(Box::new($command)); )*
            };
        }

        // If there are commands that have the same name as default declarations,
        // they have to be registered before the main declarations. This helps to make
        // them only accessible if the correct input value category is used with the
        // declaration

        // Database-related
        // Adds all related commands to query databases
        #[cfg(feature = "sqlite")]
        add_database_decls(&mut working_set);

        // Charts
        bind_command! {
            Histogram
        }

        // Filters
        #[cfg(feature = "rand")]
        bind_command! {
            Shuffle
        }
        bind_command! {
            All,
            Any,
            Append,
            Chunks,
            Columns,
            Combinations,
            Compact,
            Default,
            Difference,
            Drop,
            DropColumn,
            DropNth,
            Each,
            Enumerate,
            Every,
            Find,
            First,
            Flatten,
            Get,
            GroupBy,
            Headers,
            Insert,
            IsEmpty,
            IsNotEmpty,
            Interleave,
            Intersect,
            Items,
            Join,
            Take,
            Merge,
            MergeDeep,
            Move,
            TakeWhile,
            TakeUntil,
            Last,
            Length,
            Lines,
            ParEach,
            Peek,
            Permutations,
            ChunkBy,
            Prepend,
            Reduce,
            Reject,
            Rename,
            Reverse,
            Select,
            Skip,
            SkipUntil,
            SkipWhile,
            Slice,
            Sort,
            SortBy,
            SplitList,
            Tee,
            Transpose,
            Uniq,
            UniqBy,
            Union,
            Upsert,
            Update,
            Values,
            Where,
            Window,
            Wrap,
            Zip,
        };

        // Misc
        bind_command! {
            DeleteVar,
            Panic,
            Run,
            Source,
            Tutor,
        };

        // Path
        bind_command! {
            Path,
            PathBasename,
            PathSelf,
            PathDirname,
            PathExists,
            PathExpand,
            PathJoin,
            PathParse,
            PathRelativeTo,
            PathSplit,
            PathType,
        };

        // System
        #[cfg(feature = "os")]
        bind_command! {
            Complete,
            External,
            Exec,
            GenerateCompletions,
            NuCheck,
            NuCheckExamples,
            RunInternal,
            Sys,
            SysCpu,
            SysDisks,
            SysHost,
            SysMem,
            SysNet,
            SysTemp,
            SysUsers,
            UName,
            Which,
        };

        // Help
        bind_command! {
            Help,
            HelpAliases,
            HelpExterns,
            HelpCommands,
            HelpModules,
            HelpOperators,
            HelpPipeAndRedirect,
            HelpEscapes,
        };

        // Debug
        bind_command! {
            Ast,
            Debug,
            DebugEnv,
            DebugExperimentalOptions,
            DebugInfo,
            DebugProfile,
            DebugTrace,
            Explain,
            Inspect,
            Metadata,
            MetadataAccess,
            MetadataSet,
            TimeIt,
            View,
            ViewBlocks,
            ViewFiles,
            ViewIr,
            ViewSource,
            ViewSpan,
        };

        #[cfg(all(feature = "os", windows))]
        bind_command! { Registry, RegistryQuery }

        #[cfg(all(
            feature = "os",
            any(
                target_os = "android",
                target_os = "linux",
                target_os = "freebsd",
                target_os = "netbsd",
                target_os = "openbsd",
                target_os = "macos",
                target_os = "windows"
            )
        ))]
        bind_command! { Ps };

        // Strings
        bind_command! {
            Ansi,
            AnsiLink,
            AnsiOpt,
            AnsiStrip,
            Char,
            Decode,
            Encode,
            DecodeHex,
            EncodeHex,
            DecodeBase32,
            EncodeBase32,
            DecodeBase32Hex,
            EncodeBase32Hex,
            DecodeBase64,
            EncodeBase64,
            Detect,
            DetectColumns,
            DetectType,
            Parse,
            Split,
            SplitChars,
            SplitColumn,
            SplitRow,
            SplitWords,
            Str,
            StrCapitalize,
            StrContains,
            StrDistance,
            StrDowncase,
            StrLowercase,
            StrEndswith,
            StrEscapeRegex,
            StrExpand,
            StrJoin,
            StrReplace,
            StrIndexOf,
            StrLength,
            StrReverse,
            StrStats,
            StrStartsWith,
            StrSubstring,
            StrTrim,
            StrUpcase,
            StrUppercase,
            Format,
            FormatDate,
            FormatDuration,
            FormatFilesize,
        };

        // FileSystem
        #[cfg(feature = "os")]
        bind_command! {
            Cd,
            Ls,
            UMkdir,
            Mktemp,
            ToFile,
            UMv,
            UCp,
            Open,
            Start,
            Rm,
            Save,
            UTouch,
            Glob,
            Watch,
            Idx,
            IdxInit,
            IdxStatus,
            IdxFind,
            IdxSearch,
            IdxWatch,
            IdxSave,
            IdxLoad,
            IdxDrop,
            IdxDirs,
            IdxFiles,
        };

        // Platform
        #[cfg(all(feature = "os", not(target_arch = "wasm32")))]
        if nu_experimental::NATIVE_CLIP.get() {
            bind_command! {
                ClipCommand,
                ClipCopy,
                ClipPaste,
            };
        }

        #[cfg(feature = "os")]
        bind_command! {
            Clear,
            Du,
            Input,
            InputList,
            InputListen,
            IsRedirected,
            IsTerminal,
            Kill,
            Sleep,
            Term,
            TermSize,
            TermQuery,
            WatchTime,
            Whoami,
        };

        #[cfg(all(unix, feature = "os"))]
        bind_command! { ULimit };

        #[cfg(all(unix, feature = "os"))]
        bind_command! { UMask };

        // Date
        bind_command! {
            Date,
            DateDiff,
            DateFromHuman,
            DateHumanize,
            DateListTimezones,
            DateNow,
            DateToTimezone,
        };

        // Shells
        bind_command! {
            Exit,
        };

        // Formats
        bind_command! {
            From,
            FromCsv,
            FromDotenv,
            FromJson,
            FromMd,
            FromMsgpack,
            FromMsgpackz,
            FromNuon,
            FromOds,
            FromSsv,
            FromToml,
            FromRon,
            FromTsv,
            FromXlsx,
            FromXml,
            FROM_YAML,
            FROM_YML,
            FromKdl,
            To,
            ToCsv,
            ToDotenv,
            ToJson,
            ToMd,
            ToMsgpack,
            ToMsgpackz,
            ToNuon,
            ToOds,
            TO_TEXT,
            TO_TXT,
            ToToml,
            ToTsv,
            ToRon,
            ToKdl,
            Upsert,
            Where,
            ToXml,
            TO_YAML,
            TO_YML,
        };

        // Viewers
        bind_command! {
            Griddle,
            Table,
        };

        // Conversions
        bind_command! {
            Fill,
            Into,
            IntoBool,
            IntoBinary,
            IntoCellPath,
            IntoDatetime,
            IntoDuration,
            IntoFloat,
            IntoFilesize,
            IntoInt,
            IntoMatrix,
            IntoRecord,
            IntoSemver,
            IntoSemverRange,
            IntoString,
            IntoGlob,
            IntoValue,
            SplitCellPath,
        };

        // Record
        bind_command! {
            RecordCommand,
            RecordApply,
            RecordEach,
            RecordWalk,
            RecordWhere,
        };

        // Semver
        bind_command! {
            Semver,
            SemverBump,
        };

        // Matrix
        bind_command! {
            Matrix,
            MatrixZeros,
            MatrixIdentity,
            MatrixGetRow,
            MatrixGetCol,
            MatrixSetRow,
            MatrixSetCol,
            MatrixAdd,
            MatrixSubtract,
            MatrixScale,
            MatrixMultiply,
            MatrixTranspose,
            MatrixReshape,
            MatrixMap,
            MatrixReduce,
            MatrixSum,
            MatrixMean,
            MatrixMax,
            MatrixIntoNu,
        };

        // Env
        bind_command! {
            ExportEnv,
            LoadEnv,
            SourceEnv,
            WithEnv,
            ConfigNu,
            ConfigEnv,
            ConfigDefault,
            ConfigFlatten,
            ConfigMeta,
            ConfigReset,
            ConfigUseColors,
        };

        // Math
        bind_command! {
            Math,
            MathAbs,
            MathAvg,
            MathCbrt,
            MathCeil,
            MathFloor,
            MathMax,
            MathMedian,
            MathMin,
            MathMode,
            MathProduct,
            MathRound,
            MathSqrt,
            MathStddev,
            MathSum,
            MathVariance,
            MathLog,
        };

        // Bytes
        bind_command! {
            Bytes,
            BytesLen,
            BytesSplit,
            BytesStartsWith,
            BytesEndsWith,
            BytesReverse,
            BytesReplace,
            BytesAdd,
            BytesAt,
            BytesIndexOf,
            BytesCollect,
            BytesRemove,
            BytesBuild
        }

        // Network
        #[cfg(feature = "network")]
        bind_command! {
            Http,
            HttpDelete,
            HttpGet,
            HttpHead,
            HttpPatch,
            HttpPost,
            HttpPut,
            HttpOptions,
            HttpPool,
            Port,
            VersionCheck,
        }
        bind_command! {
            Url,
            UrlBuildQuery,
            UrlSplitQuery,
            UrlDecode,
            UrlEncode,
            UrlJoin,
            UrlParse,
        }

        // Random
        #[cfg(feature = "rand")]
        bind_command! {
            Random,
            RandomBool,
            RandomChars,
            RandomFloat,
            RandomInt,
            RandomPass,
            RandomUuid,
            RandomBinary
        };

        // Generators
        bind_command! {
            Cal,
            Seq,
            SeqDate,
            SeqChar,
            Generate,
        };

        // Hash
        bind_command! {
            Hash,
            HashMd5::default(),
            HashSha256::default(),
            HashSha512::default(),
        };

        // Experimental
        bind_command! {
            IsAdmin,
            JobSpawn,
            JobList,
            JobKill,
            JobId,
            JobDescribe,
            Job,
        };

        #[cfg(not(target_family = "wasm"))]
        bind_command! {
            JobSend,
            JobRecv,
            JobFlush,
            JobWait,
        }

        #[cfg(feature = "os")]
        bind_command! {
            JobDispatch,
        }

        #[cfg(all(unix, feature = "os"))]
        bind_command! {
            JobUnfreeze,
        }

        // Stor
        #[cfg(feature = "sqlite")]
        bind_command! {
            Stor,
            StorCreate,
            StorDelete,
            StorExport,
            StorImport,
            StorInsert,
            StorOpen,
            StorReset,
            StorUpdate,
        };

        working_set.render()
    };

    if let Err(err) = engine_state.merge_delta(delta) {
        eprintln!("Error creating default context: {err:?}");
    }

    // Cache the table decl id so we don't have to look it up later
    let table_decl_id = engine_state.find_decl("table".as_bytes(), &[]);
    engine_state.table_decl_id = table_decl_id;

    engine_state
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_engine::get_columns;
    use nu_protocol::{CompareTypes, DeclId, ShellError, Span, Type, engine::Command};
    use nu_test_support::prelude::*;

    /// Commands that give columns once an index is there, or a key is pressed.
    const NEEDS_SETUP: &[&str] = &["idx files", "idx watch", "input listen"];

    /// Runs `test` on every command and reports all that fail.
    fn each_command(mut test: impl FnMut(&dyn Command) -> Result) {
        let engine = add_shell_command_context(nu_cmd_lang::create_default_context());
        let failed: Vec<_> = (0..engine.num_decls())
            .filter_map(|id| test(engine.get_decl(DeclId::new(id))).err())
            .collect();
        assert!(failed.is_empty(), "{failed:#?}");
    }

    /// The columns of `ls`, `sys cpu` and the like, whose output no example can pin down.
    #[test]
    fn commands_give_the_columns_they_declare() {
        each_command(|command| {
            let signature = command.signature();
            let outputs: Vec<&Type> = (signature.input_output_types.iter())
                .filter(|(input, _)| *input == Type::Nothing)
                .map(|(_, output)| output)
                .collect();
            let gives_columns = !outputs.is_empty()
                && (!signature.columns.is_empty()
                    || outputs
                        .iter()
                        .all(|output| !output.own_columns().is_empty()));
            if !gives_columns
                || !signature.required_positional.is_empty()
                || NEEDS_SETUP.contains(&command.name())
            {
                return Ok(());
            }
            let mut switches = vec![None];
            switches.extend(
                signature
                    .columns
                    .iter()
                    .map(|column| column.flag.as_deref()),
            );
            switches.dedup();
            switches.into_iter().try_for_each(|switch| {
                let call = match switch {
                    Some(switch) => format!("{} --{switch}", command.name()),
                    None => command.name().to_string(),
                };
                // An alias, for `which` and `scope aliases` to tell of.
                let mut tester = test();
                let () = tester.run("alias shorthand = ls")?;
                let given: Value = tester.run(&call)?;
                // The columns it declares, or else the output its `input_output_types` give.
                let declared = if signature.columns.is_empty() {
                    match outputs.as_slice() {
                        [output] => (*output).clone(),
                        outputs => Type::one_of(outputs.iter().map(|ty| (*ty).clone())),
                    }
                } else {
                    let columns = (signature.columns.iter())
                        .filter(|column| [None, switch].contains(&column.flag.as_deref()))
                        .map(|column| (column.name.clone(), column.ty.clone()));
                    let of = match given {
                        Value::Record { .. } => Type::Record,
                        _ => Type::Table,
                    };
                    of(columns.collect::<Vec<_>>().into())
                };
                // The parser lets nothing read a column that `input_output_types` leaves out.
                let rows = given.as_list().unwrap_or(std::slice::from_ref(&given));
                let mut left_out = get_columns(rows);
                left_out.retain(|given| {
                    signature.columns.is_empty()
                        && declared.own_columns().iter().all(|(name, _)| name != given)
                });
                if !left_out.is_empty() || !given.is_subtype_of(&declared) {
                    return Err(ShellError::TypeMismatch {
                        err_message: format!(
                            "`{call}` gives {}, not the {declared} it declares, which leaves out \
                             {left_out:?}",
                            given.get_type()
                        ),
                        span: Span::test_data(),
                    }
                    .into());
                }
                // The parser goes by `input_output_types` alone: one variable holds the output
                // with the switch and without it.
                tester.run(format!("mut held = {}; $held = {call}", command.name()))
            })
        });
    }
}
