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
            TO_TEXT,
            TO_TXT,
            ToToml,
            ToTsv,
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
    use nu_protocol::{
        Example, PipelineData, ShellError, Signature,
        engine::{Call, Command, Stack},
    };

    #[derive(Clone)]
    struct BoxedCmd(Box<dyn Command>);

    impl Command for BoxedCmd {
        fn name(&self) -> &str {
            self.0.name()
        }
        fn signature(&self) -> Signature {
            self.0.signature()
        }
        fn description(&self) -> &str {
            self.0.description()
        }
        fn examples(&self) -> Vec<Example<'_>> {
            self.0.examples()
        }
        fn run(
            &self,
            engine_state: &EngineState,
            stack: &mut Stack,
            call: &Call,
            input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            self.0.run(engine_state, stack, call, input)
        }
    }

    const ADDED_EXAMPLE_COMMANDS: &[&str] = &[
        "bytes",
        "cd",
        "clear",
        "clip copy",
        "clip paste",
        "complete",
        "config",
        "config env",
        "config flatten",
        "config nu",
        "config reset",
        "config use-colors",
        "date",
        "date list-timezone",
        "date now",
        "debug env",
        "debug experimental-options",
        "debug info",
        "debug profile",
        "detect",
        "exec",
        "exit",
        "explain",
        "format",
        "from",
        "from msgpackz",
        "glob",
        "hash",
        "help",
        "http",
        "http pool",
        "idx",
        "idx dirs",
        "idx drop",
        "idx files",
        "idx find",
        "idx init",
        "idx search",
        "idx status",
        "idx watch",
        "inspect",
        "into",
        "into sqlite",
        "into value",
        "is-admin",
        "is-redirected",
        "is-terminal",
        "job",
        "job describe",
        "job flush",
        "job id",
        "job kill",
        "job list",
        "job recv",
        "job send",
        "job spawn",
        "job unfreeze",
        "load-env",
        "ls",
        "math",
        "matrix",
        "mkdir",
        "mktemp",
        "mv",
        "nu-check",
        "panic",
        "path",
        "port",
        "ps",
        "query",
        "random",
        "record",
        "registry",
        "registry query",
        "run",
        "run-internal",
        "save",
        "schema",
        "semver",
        "shuffle",
        "source",
        "source-env",
        "split",
        "stor",
        "str",
        "sys",
        "sys cpu",
        "sys disks",
        "sys host",
        "sys mem",
        "sys net",
        "sys temp",
        "sys users",
        "table",
        "term",
        "term query",
        "term size",
        "to",
        "to msgpackz",
        "touch",
        "ulimit",
        "umask",
        "uname",
        "unlet",
        "url",
        "version check",
        "view",
        "view blocks",
        "view files",
        "view ir",
        "view span",
        "watch",
    ];

    #[test]
    fn added_command_examples() -> nu_test_support::Result {
        let base = nu_cmd_lang::create_default_context();
        let base_decls = base.num_decls();
        let engine = add_shell_command_context(base);
        let mut tester = nu_test_support::test();
        for raw in base_decls..engine.num_decls() {
            let decl = engine.get_decl(nu_protocol::DeclId::new(raw));
            if ADDED_EXAMPLE_COMMANDS.contains(&decl.name()) {
                tester.examples(BoxedCmd(decl.clone_box()))?;
            }
        }
        Ok(())
    }
}
