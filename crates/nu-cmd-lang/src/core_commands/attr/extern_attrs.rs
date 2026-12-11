use nu_engine::command_prelude::*;

macro_rules! extern_attrs {
    ($(
        $vis:vis struct $Struct:ident = $name:literal {
            desc: $desc:literal,
            extra: $extra:literal,
            body: $kind:ident $(($($arg:tt)*))?,
            examples: [$(($ex_desc:literal, $ex_code:literal)),+ $(,)?],
        }
    )*) => {$(
        #[derive(Clone)]
        $vis struct $Struct;
        impl Command for $Struct {
            fn name(&self) -> &str { $name }
            fn signature(&self) -> Signature { extern_attrs!(@sig $name, $kind $(($($arg)*))?) }
            fn description(&self) -> &str { $desc }
            fn extra_description(&self) -> &str { $extra }
            fn is_const(&self) -> bool { true }
            fn run(
                &self,
                engine_state: &EngineState,
                stack: &mut Stack,
                call: &Call,
                _input: PipelineData,
            ) -> Result<PipelineData, ShellError> {
                extern_attrs!(@run (engine_state, stack), call, req, opt, $kind)
            }
            fn run_const(
                &self,
                working_set: &StateWorkingSet,
                stack: &mut Stack,
                call: &Call,
                _input: PipelineData,
            ) -> Result<PipelineData, ShellError> {
                {
                    let _ = working_set;
                    extern_attrs!(@run (stack), call, req_const, opt_const, $kind)
                }
            }
            fn examples(&self) -> Vec<Example<'_>> {
                vec![$(Example::plain($ex_desc, $ex_code)),+]
            }
        }
    )*};

    (@sig $name:literal, switch) => {
        Signature::build($name).input_output_type(Type::Nothing, Type::Bool)
            .category(Category::Core)
    };
    (@sig $name:literal, req($param:literal, $shape:expr, $out:expr, $help:literal)) => {
        Signature::build($name).input_output_type(Type::Nothing, $out)
            .required($param, $shape, $help).category(Category::Core)
    };
    (@sig $name:literal, opt_or_true($param:literal, $shape:expr, $out:expr, $help:literal)) => {
        Signature::build($name).input_output_type(Type::Nothing, $out)
            .optional($param, $shape, $help).category(Category::Core)
    };
    (@sig $name:literal, requires($w_help:literal, $n_help:literal)) => {
        Signature::build($name).input_output_type(Type::Nothing, Type::record())
            .required("when", SyntaxShape::List(Box::new(SyntaxShape::String)), $w_help)
            .required("needs", SyntaxShape::List(Box::new(SyntaxShape::String)), $n_help)
            .category(Category::Core)
    };

    (@run ($($ctx:tt)*), $call:ident, $req:ident, $opt:ident, switch) => {{
        let _ = ($($ctx)*);
        Ok(Value::bool(true, $call.head).into_pipeline_data())
    }};
    (@run ($($ctx:tt)*), $call:ident, $req:ident, $opt:ident, req) => {{
        let value: Value = $call.$req($($ctx)*, 0)?;
        Ok(value.into_pipeline_data())
    }};
    (@run ($($ctx:tt)*), $call:ident, $req:ident, $opt:ident, opt_or_true) => {{
        let value = $call.$opt::<Value>($($ctx)*, 0)?
            .unwrap_or_else(|| Value::bool(true, $call.head));
        Ok(value.into_pipeline_data())
    }};
    (@run ($($ctx:tt)*), $call:ident, $req:ident, $opt:ident, requires) => {{
        let when: Value = $call.$req($($ctx)*, 0)?;
        let needs: Value = $call.$req($($ctx)*, 1)?;
        Ok(
            Value::record(record! { "when" => when, "needs" => needs }, $call.head)
                .into_pipeline_data(),
        )
    }};
}

extern_attrs! {
    pub struct AttrAlias = "attr alias" {
        desc: "Attribute giving an extern's last word other names.",
        extra: "`@alias [neww]` on `extern \"tmux new-window\"` lets `tmux neww` complete like `tmux new-window`.",
        body: req("names", SyntaxShape::List(Box::new(SyntaxShape::String)), Type::list(Type::String), "Other names of the command's last word."),
        examples: [("Declare a short name for a subcommand.", "@alias [neww]\nextern \"tmux new-window\" [-d, -n: string]")],
    }

    pub struct AttrAtMostOne = "attr at-most-one" {
        desc: "Attribute declaring flags of an extern of which at most one may be given.",
        extra: "A group `( --a | --b )?` in the body says the same for flags written together; `@at-most-one` is for sets that overlap, as in git log or curl.",
        body: req("flags", SyntaxShape::List(Box::new(SyntaxShape::String)), Type::list(Type::String), "The flags of which at most one may be given."),
        examples: [("Offer `--oneline` or `--format`, not both.", "@at-most-one [--oneline --format]\nextern \"git log\" [--oneline, --format: string]")],
    }

    pub struct AttrBundle = "attr bundle" {
        desc: "Attribute for an extern whose first word bundles option letters, as tar and ar do.",
        extra: "In `tar xbf 20 archive.tar` the first word holds the letters `x`, `b` and `f`, and the letters that take a value take them from the next words in order.",
        body: switch,
        examples: [("Read tar's first word as bundled letters.", "@bundle\nextern tar [-x, -c, -b: int, -f: path, ...files: path]")],
    }

    pub struct AttrExpand = "attr expand" {
        desc: "Attribute naming a provider that expands an extern's first word into others, as git aliases do.",
        extra: "The provider returns a table of `name` and `expansion`; a word that names a row is read as its expansion, so `git co ⌶` completes like `git checkout ⌶`.",
        body: req("provider", SyntaxShape::String, Type::String, "The command that expands a word, such as `git-aliases`."),
        examples: [("Complete git aliases as what they stand for.", "def git-aliases [] { [[name expansion]; [co checkout]] }\n@expand git-aliases\nextern git [--version]")],
    }

    pub struct AttrGlobal = "attr global" {
        desc: "Attribute letting an extern's options also follow the words of its subcommands.",
        extra: "With `@global [-n --context]` (or bare `@global` for every option) on `extern kubectl [--namespace(-n): string, --context: string]`, `kubectl get -n kube-system` reads `-n` as kubectl's, as kubectl, jj and nix do. A subcommand's own option of the same spelling shadows it.",
        body: opt_or_true("flags", SyntaxShape::List(Box::new(SyntaxShape::String)), Type::one_of([Type::Bool, Type::list(Type::String)]), "The flags that inherit to subcommands; omit to mark every flag global."),
        examples: [
            ("Let `--namespace` and `--context` follow `kubectl` subcommands.", "@global [-n --context]\nextern kubectl [--namespace(-n): string, --context: string]\nextern \"kubectl get\" [resource?: string]"),
            ("Mark every flag of `kubectl` global.", "@global\nextern kubectl [--namespace(-n): string]\nextern \"kubectl get\" [resource?: string]"),
        ],
    }

    pub struct AttrLastWins = "attr last-wins" {
        desc: "Attribute declaring flags of an extern whose later value replaces the earlier one.",
        extra: "For a flag that opens a section, such as iptables' `-m`, only the section of the last value stays open.",
        body: req("flags", SyntaxShape::List(Box::new(SyntaxShape::String)), Type::list(Type::String), "The flags whose later value replaces the earlier one."),
        examples: [("Keep only the last `-m` section open.", "@last-wins [-m]\nextern iptables [--match(-m)*: string]")],
    }

    pub struct AttrOptionsFirst = "attr options-first" {
        desc: "Attribute saying that an extern's first positional ends its options.",
        extra: "`python script.py --port 80` gives `--port` to the script, not to python: the words after the first positional are the arguments of what it names. getopt reads options so with `+` or `POSIXLY_CORRECT`, as ssh, env, sudo and the script interpreters do.",
        body: switch,
        examples: [("Leave the words after the script to the script.", "@options-first\nextern python3 [-c: string, -m: string, script?: path, ...args: string]")],
    }

    pub struct AttrNoTerminator = "attr no-terminator" {
        desc: "Attribute saying that `--` does not end an extern's options.",
        extra: "Most programs read every word after `--` as an operand. A program that doesn't is declared with `@no-terminator`, so completion keeps offering its options after `--`.",
        body: switch,
        examples: [("Keep offering options after `--`.", "@no-terminator\nextern tool [--verbose, ...args: string]")],
    }

    pub struct AttrPrefix = "attr prefix" {
        desc: "Attribute letting unique prefixes of an extern's options and subcommands stand for them.",
        extra: "With `@prefix`, `--verb` binds `--verbose` when no other long option of the command starts with `--verb`, and a unique prefix of a subcommand binds it, as getopt_long and git do.",
        body: switch,
        examples: [("Complete `--verb` as `--verbose`.", "@prefix\nextern tool [--verbose, --version]")],
    }

    pub struct AttrRequires = "attr requires" {
        desc: "Attribute declaring that giving one flag of an extern requires another.",
        extra: "With `@requires [--tls-key] [--tls-cert]`, passing `--tls-key` obliges `--tls-cert` to appear too; completion offers the required flag while pending and `extern --strict` flags its absence.",
        body: requires("The flag(s) that trigger the requirement.", "The flag(s) of which at least one must also be given."),
        examples: [("Require `--tls-cert` whenever `--tls-key` is given.", "@requires [--tls-key] [--tls-cert]\nextern serve [--tls-key: path, --tls-cert: path]")],
    }
}
