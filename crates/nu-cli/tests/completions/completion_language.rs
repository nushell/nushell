//! Externs and types written in the completion language, completed in the line editor.

use super::support::{merge_input, new_engine};
use nu_cli::NuCompleter;
use nu_engine::eval_block;
use nu_parser::parse;
use nu_protocol::{
    PipelineData, Span,
    debugger::WithoutDebug,
    engine::{EngineState, Stack, StateWorkingSet},
};
use std::sync::Arc;

/// An engine with `source` loaded, which must parse cleanly.
fn load(source: &str) -> (EngineState, Stack) {
    let (_, _, mut engine, mut stack) = new_engine();
    let mut working_set = StateWorkingSet::new(&engine);
    let _ = parse(&mut working_set, None, source.as_bytes(), false);
    assert!(
        working_set.parse_errors.is_empty(),
        "{:#?}",
        working_set.parse_errors
    );
    let loaded = merge_input(source.as_bytes(), &mut engine, &mut stack);
    assert!(loaded.is_ok(), "{loaded:?}");
    (engine, stack)
}

/// The values offered at `⌶` (or the end of `line`) once `source` is loaded, sorted.
fn offered(source: &str, line: &str) -> Vec<String> {
    let (engine, stack) = load(source);
    let mut completer = NuCompleter::new(Arc::new(engine), Arc::new(stack));
    let (before, after) = line.split_once('⌶').unwrap_or((line, ""));
    let text = format!("{before}{after}");
    let mut out: Vec<String> = completer
        .complete_blocking(&text, before.len())
        .iter()
        .map(|suggestion| suggestion.value.clone())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// What `command` evaluates to, as text, once `source` is loaded.
fn run(source: &str, command: &str) -> String {
    let (mut engine, mut stack) = load(source);
    let block = {
        let mut working_set = StateWorkingSet::new(&engine);
        let block = parse(&mut working_set, None, command.as_bytes(), false);
        assert!(
            working_set.parse_errors.is_empty(),
            "{:?}",
            working_set.parse_errors
        );
        let delta = working_set.render();
        engine.merge_delta(delta).expect("merge");
        block
    };
    let out = eval_block::<WithoutDebug>(&engine, &mut stack, &block, PipelineData::empty())
        .expect("the command runs");
    let value = out.body.into_value(Span::unknown()).expect("a value");
    value.coerce_into_string().expect("text")
}

/// `line` without its cursor mark, and the `--cursor` argument for where it was.
fn at_cursor(line: &str) -> String {
    let (before, after) = line.split_once('⌶').unwrap_or((line, ""));
    format!("r#'{before}{after}'# --cursor {}", before.len())
}

/// What `completion why` says at `⌶` in `line`, which is read whole.
fn why(source: &str, line: &str) -> String {
    run(source, &format!("completion why {}", at_cursor(line)))
}

/// The values `completion preview` offers at `⌶` in `line`, which is read whole, sorted.
fn previewed(source: &str, line: &str) -> Vec<String> {
    let command = format!(
        "completion preview {} | get value | str join (char nl)",
        at_cursor(line)
    );
    let mut out: Vec<String> = run(source, &command).lines().map(str::to_owned).collect();
    out.sort();
    out.dedup();
    out
}

const SSH: &str = r#"
    def ssh-hosts [] { [[user host]; [alice prod] [alice dev] [bob staging]] }
    type ssh-target = [(user: string@ssh-hosts.user "@")? host: string@ssh-hosts.host (":" port: int)?]
    extern ssh [
      destination: ssh-target
      -J: list<ssh-target>
      -o*: record<ControlMaster: string@[yes no ask auto autoask], Compression: bool, IdentityFile: path>
      -i*: path, -p: int, -v*
      ...command: string@(remote destination)
    ]
"#;

const FFMPEG: &str = r#"
    const ff_containers = [[ext stream codec]; [webm v libvpx-vp9] [webm a libopus] [mp4 v libx264] [mp4 a aac] [mp3 a libmp3lame]]
    def ff-codecs []: nothing -> table<ext: string, stream: string, codec: string> { $ff_containers }
    extern "ff-output -f mp4" [-movflags: string@[faststart frag_keyframe]]
    type ff-output = [
      ("-c:<stream: string@[v a s d]>": string@ff-codecs.codec | -f: string@[mp4 webm mp3])*
      out: [text "." ext: string@ff-codecs.ext]
    ]
    extern ffmpeg [-i*: path, -y, ...outputs: ff-output]
"#;

const PS: &str = "
    def procs [] { [[pid user name]; [1 root init] [42 alice vim] [43 alice zsh] [77 bob top]] }
    extern ps [-e, -f, -u: list<string@procs.user>, -p: list<int@procs.pid>]
    extern ps [bundle: [(string@[a u x e f l w])+], ...pids: int@procs.pid]
";

const IPTABLES: &str = r#"
    def ipt-chains [] { [[table chain]; [filter INPUT] [filter OUTPUT] [nat PREROUTING]] }
    extern iptables [--table(-t): string@ipt-chains.table, --append(-A): string@ipt-chains.chain, --match(-m)*: string, --protocol(-p): string]
    extern "iptables -m state" [--state: list<string@[NEW ESTABLISHED RELATED INVALID]>]
    extern "iptables -p tcp" [--dport: int, --sport: int]
"#;

const GIT: &str = r#"
    @refresh --watch [.git/HEAD]
    def git-refs []: nothing -> table<name: string, kind: string, description: string> {
      [[name kind description]; [main branch "the default"] [dev branch "work"] [v1.0 tag "a release"]]
    }
    def git-aliases [] { [[name expansion]; [co checkout] [sw switch]] }
    @expand git-aliases
    extern git [-C: directory, --version]
    extern "git switch" [branch?: string@git-refs.name(kind: branch), (--create(-c): string | --detach(-d))?, --[no-]track(-t)]
    extern "git checkout" [branch?: string@git-refs.name, --force(-f)]
"#;

const TMUX: &str = r##"
    def tmux-variables [] { [pane_current_command session_name window_index] }
    type tmux-format = [(text | "#{" tmux-expr "}")*]
    type tmux-expr = string@tmux-variables
                   | ["#{" tmux-expr "}"]
                   | ["?" tmux-expr "," tmux-format "," tmux-format]
                   | [("==" | "!=") ":" tmux-expr "," tmux-expr]
    def tmux-panes [-L: string] {
      [[session window pane description]; [work 1 0 editor] [work 2 0 shell] [play 1 0 game]]
    }
    type tmux-target = [session: string@tmux-panes.session (":" window: string@tmux-panes.window ("." pane: string@tmux-panes.pane)?)?]
    @prefix
    extern tmux [-L: string, ...commands: string@(command --until [";"] --repeat)]
    @alias [neww]
    extern "tmux new-window" [-d, -t: tmux-target, -F: tmux-format]
    extern "tmux split-window" [-h, -t: tmux-target]
"##;

const DATABRICKS: &str = r#"
    def dbx-profiles [] { [[name]; [work] [home]] }
    def dbx-clusters [--profile: string] {
      if $profile == work {
        '[{"cluster_id": "c1", "cluster_name": "etl", "state": "TERMINATED"}, {"cluster_id": "c2", "cluster_name": "adhoc", "state": "RUNNING"}]'
      } else { '[]' }
      | from json | select cluster_id cluster_name state
    }
    extern databricks [--profile(-p): string@dbx-profiles.name, --output(-o): string@[text json]]
    extern "databricks clusters start" [cluster_id: string@dbx-clusters.cluster_id(state: TERMINATED)]
"#;

const CARGO: &str = r#"
    def cargo-toolchains [] { [stable nightly] }
    def cargo-bins [] { '{"packages": [{"targets": [{"name": "app", "kind": ["bin"]}, {"name": "lib", "kind": ["lib"]}, {"name": "tool", "kind": ["bin"]}]}]}' | from json | get packages.0.targets | where ("bin" in $it.kind) | select name }
    extern cargo [+<toolchain>: string@cargo-toolchains, --verbose(-v)]
    extern "cargo run" [--bin: string@cargo-bins.name, --release]
"#;

const KUBECTL: &str = r#"
    def kube-resources [--namespace: string] {
      let namespace = $namespace | default default
      [[namespace kind name]; [default pod web-1] [default pod web-2] [kube-system pod dns] [default svc web]]
      | where namespace == $namespace
    }
    type kube-ref = [kind: string@kube-resources.kind "/" name: string@kube-resources.name]
    extern kubectl [--namespace(-n): string@[default kube-system]]
    extern "kubectl get" [resource: kube-ref]
"#;

const FIND: &str = r#"
    type find-expr = [find-term (("-o" | "-a")? find-term)*]
    type find-term = ["!" find-term] | ["(" find-expr ")"] | [-name: glob] | [-type: string@[f d l]]
                   | [-newer: path] | [-exec: string@(command --until [";" "+"])] | [-print] | [-delete]
    extern find [...start: path, ...expr: find-expr]
"#;

const DD: &str = "
    extern dd [...ops: record<if: path, of: path, bs: string@[512 1K 4M], status: string@[none noxfer progress]>]
";

const JQ: &str = r#"
    def jq-keys [file?: path] { if $file == null { [] } else { open $file | columns | wrap key } }
    type jq-filter = [ws "." key: string@jq-keys]
    extern jq [--raw-output(-r), filter: jq-filter, file?: path]
"#;

#[test]
fn ssh_targets_and_options() {
    assert_eq!(offered(SSH, "ssh alice@"), ["dev", "prod"]);
    assert_eq!(offered(SSH, "ssh ali"), ["alice"]);
    assert_eq!(
        offered(SSH, "ssh -o ControlMaster=a"),
        ["ask", "auto", "autoask"]
    );
    assert_eq!(offered(SSH, "ssh -J bob@"), ["staging"]);
    assert_eq!(offered(SSH, "ssh -"), ["-J", "-i", "-o", "-p", "-v"]);
}

#[test]
fn ffmpeg_codecs_containers_and_scoped_sections() {
    assert_eq!(
        offered(FFMPEG, "ffmpeg -i in.mkv -c:"),
        ["a", "d", "s", "v"]
    );
    assert_eq!(
        offered(FFMPEG, "ffmpeg -i in.mkv -c:a "),
        ["aac", "libmp3lame", "libopus"]
    );
    assert_eq!(
        offered(FFMPEG, "ffmpeg -i in.mkv out."),
        ["mp3", "mp4", "webm"]
    );
    assert_eq!(
        offered(FFMPEG, "ffmpeg -i in.mkv -f mp4 -mov"),
        ["-movflags"]
    );
    assert!(!offered(FFMPEG, "ffmpeg -i in.mkv -f webm -mov").contains(&"-movflags".to_owned()));
    // The whole line is read: the output file right of the cursor narrows the codecs.
    assert_eq!(
        previewed(FFMPEG, "ffmpeg -i in.mkv -c:v ⌶ out.webm"),
        ["libvpx-vp9"]
    );
    assert_eq!(
        previewed(FFMPEG, "ffmpeg -i in.mkv -c:a ⌶ my.song.mp3"),
        ["libmp3lame"]
    );
    let why = why(FFMPEG, "ffmpeg -i in.mkv -c:v ⌶ out.webm");
    assert!(
        why.contains("ff-codecs.codec where stream=v, ext=webm"),
        "{why}"
    );
}

#[test]
fn ps_readings_join_by_list_membership() {
    assert_eq!(offered(PS, "ps -u alice -p "), ["42", "43"]);
    assert_eq!(offered(PS, "ps -u alice,bob -p "), ["42", "43", "77"]);
    assert_eq!(offered(PS, "ps aux "), ["1", "42", "43", "77"]);
    assert_eq!(offered(PS, "ps -"), ["-e", "-f", "-p", "-u"]);
    let why = why(PS, "ps -");
    assert!(why.contains("reading 1 of 2"), "{why}");
}

#[test]
fn iptables_sections() {
    assert_eq!(offered(IPTABLES, "iptables -t nat -A "), ["PREROUTING"]);
    assert_eq!(offered(IPTABLES, "iptables -m "), ["state"]);
    assert_eq!(
        offered(IPTABLES, "iptables -m state --state NEW,"),
        ["ESTABLISHED", "INVALID", "NEW", "RELATED"]
    );
    assert_eq!(offered(IPTABLES, "iptables -p tcp --dp"), ["--dport"]);
    assert!(offered(IPTABLES, "iptables --dp").is_empty());
}

#[test]
fn git_refs_aliases_and_rules() {
    assert_eq!(offered(GIT, "git switch "), ["dev", "main"]);
    assert_eq!(offered(GIT, "git co "), ["dev", "main", "v1.0"]);
    assert_eq!(offered(GIT, "git sw d"), ["dev"]);
    assert_eq!(offered(GIT, "git -C . switch d"), ["dev"]);
    assert_eq!(
        offered(GIT, "git switch -c x --"),
        ["--no-track", "--track"]
    );
    assert_eq!(offered(GIT, "git "), ["checkout", "co", "sw", "switch"]);
}

#[test]
fn jq_keys_come_from_the_file_right_of_the_cursor() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let file = dir.path().join("data.json");
    std::fs::write(&file, r#"{"name": "nu", "version": 1}"#).expect("written");
    let line = format!("jq .⌶ {}", file.display());
    assert_eq!(previewed(JQ, &line), ["name", "version"]);
}

#[test]
fn tmux_formats_targets_and_command_lists() {
    assert_eq!(offered(TMUX, "tmux neww -t work:"), ["1", "2"]);
    assert_eq!(offered(TMUX, "tmux neww -t "), ["play", "work"]);
    assert_eq!(offered(TMUX, "tmux new-w -"), ["-F", "-d", "-t"]);
    assert_eq!(
        offered(TMUX, "tmux neww -d ';' split-window -"),
        ["-h", "-t"]
    );
    assert_eq!(
        offered(TMUX, "tmux neww -F \"#{?#{==:#{pane_c"),
        ["pane_current_command"]
    );
}

#[test]
fn databricks_clusters_from_json_by_profile() {
    assert_eq!(
        offered(DATABRICKS, "databricks --profile work clusters start "),
        ["c1"]
    );
    assert!(offered(DATABRICKS, "databricks clusters start ").is_empty());
    assert_eq!(offered(DATABRICKS, "databricks -p "), ["home", "work"]);
}

#[test]
fn cargo_toolchains_and_binaries() {
    assert_eq!(offered(CARGO, "cargo +n"), ["nightly"]);
    assert_eq!(offered(CARGO, "cargo +nightly run --bin "), ["app", "tool"]);
}

#[test]
fn kubectl_names_by_kind_and_namespace() {
    assert_eq!(offered(KUBECTL, "kubectl -n kube-system get pod/"), ["dns"]);
    assert_eq!(offered(KUBECTL, "kubectl get pod/"), ["web-1", "web-2"]);
    assert_eq!(offered(KUBECTL, "kubectl get s"), ["svc"]);
}

#[test]
fn find_expressions() {
    assert_eq!(offered(FIND, "find . -ty"), ["-type"]);
    assert_eq!(offered(FIND, "find . -type "), ["d", "f", "l"]);
    let flags = ["-delete", "-exec", "-name", "-newer", "-print", "-type"];
    assert_eq!(offered(FIND, "find . '(' -name x -o -"), flags);
}

#[test]
fn dd_operands() {
    assert_eq!(
        offered(DD, "dd if=x status="),
        ["none", "noxfer", "progress"]
    );
    // An operand is offered bare, and the cursor stays after its `=`.
    let (engine, stack) = load(DD);
    let mut completer = NuCompleter::new(Arc::new(engine), Arc::new(stack));
    let operands: Vec<(String, bool)> = (completer.complete_blocking("dd st", 5).iter())
        .map(|s| (s.value.clone(), s.append_whitespace))
        .collect();
    assert_eq!(operands, [("status=".to_owned(), false)]);
    assert_eq!(offered(DD, "dd "), ["bs=", "if=", "of=", "status="]);
}

/// The line editor reads the words right of the cursor too.
#[test]
fn words_right_of_the_cursor_narrow_in_the_line_editor() {
    assert_eq!(
        offered(FFMPEG, "ffmpeg -i in.mkv -c:v ⌶ out.webm"),
        ["libvpx-vp9"]
    );
    assert_eq!(
        offered(FFMPEG, "ffmpeg -i in.mkv -c:a ⌶ my.song.mp3 | ignore"),
        ["libmp3lame"]
    );
    let dir = tempfile::tempdir().expect("a temporary directory");
    let file = dir.path().join("data.json");
    std::fs::write(&file, r#"{"name": "nu", "version": 1}"#).expect("written");
    let line = format!("jq .⌶ {}", file.display());
    assert_eq!(offered(JQ, &line), ["name", "version"]);
    let quoted = format!("jq -r .⌶ '{}'", file.display());
    assert_eq!(offered(JQ, &quoted), ["name", "version"]);
}

/// A bare `@name` in a declared extern is a provider whose records offer `value`, as a custom
/// completer's do; classic externs now route through the same completion engine.
#[test]
fn bare_providers_and_classic_externs() {
    let source = "
        def modes [] { [{value: fast, description: quick} {value: slow, description: careful}] }
        def classic [] { [from-completer] }
        extern tool [--mode: string@modes, -v*]
        extern plain [--mode: string@classic]
    ";
    assert_eq!(offered(source, "tool --mode "), ["fast", "slow"]);
    assert_eq!(offered(source, "plain --mode "), ["from-completer"]);
    let explanation = why(source, "plain --mode ");
    assert!(explanation.contains("plain --mode"), "{explanation}");
    assert!(explanation.contains("classic"), "{explanation}");
    assert!(explanation.contains("offered (1 offers)"), "{explanation}");
}

/// A provider handed the token matches it itself: its rows are offered as they come, also for a
/// word that begins like an option.
#[test]
fn providers_handed_the_token_match_it_themselves() {
    let source = "
        def fuzzy [token: record] {
            let typed = $token.text | str trim -c '-'
            [alpha beta gamma -dashed] | where {|it| $it | str contains $typed }
        }
        extern tool [-v, target: string@fuzzy.value]
    ";
    assert_eq!(offered(source, "tool lph"), ["alpha"]);
    assert_eq!(offered(source, "tool -das"), ["-dashed"]);
}

/// Writing an extern or a type completes the language's parts: sources after `@`, the columns
/// a provider declares or a const table has, the values to fix a const table's column to, the
/// parent's flags in a section's name, and types.
#[test]
fn writing_a_spec_completes_its_parts() {
    let source = r#"
        def git-refs []: nothing -> table<name: string, kind: string> { [] }
        const modes = [[name kind]; [fast quick] [slow careful]]
        extern iptables [--match(-m)*: string, --protocol(-p): string]
        type ssh-target = [(user: string "@")? host: string]
    "#;
    assert_eq!(
        offered(source, "extern tool [b: string@git-r"),
        ["git-refs"]
    );
    assert_eq!(offered(source, "extern tool [b: string@hos"), ["hosts"]);
    assert_eq!(offered(source, "extern tool [b: string@$mo"), ["$modes"]);
    assert_eq!(
        offered(source, "extern tool [b: string@git-refs."),
        ["kind", "name"]
    );
    assert_eq!(offered(source, "extern tool [b: string@$modes.n"), ["name"]);
    assert_eq!(
        offered(source, "extern tool [b: string@git-refs.name(k"),
        ["kind"]
    );
    assert_eq!(
        offered(source, "extern tool [b: string@$modes.name(kind: "),
        ["careful", "quick"]
    );
    assert_eq!(
        offered(source, "extern \"iptables -"),
        ["--match", "--protocol", "-m", "-p"]
    );
    assert_eq!(offered(source, "extern tool [to: ssh-t"), ["ssh-target"]);
    assert_eq!(
        offered(source, "extern tool [-J: list<ssh-"),
        ["ssh-target"]
    );
    assert_eq!(offered(source, "type t = [b: string@git-refs.na"), ["name"]);
    assert_eq!(offered(source, "type t = [b: quo"), ["quoted"]);
}

/// A bare `@` offers const tables beside providers and builtins; a section's name in single
/// quotes offers the parent's flags; a hole in a route's name completes like a body's; a
/// fixed value that would end the word is offered quoted.
#[test]
fn writing_a_spec_completes_everywhere_a_source_is_written() {
    let source = r#"
        def git-refs []: nothing -> table<name: string, kind: string> { [] }
        const modes = [[name kind]; [fast "very quick"] [slow careful]]
        extern iptables [--match(-m)*: string]
    "#;
    let bare = offered(source, "extern tool [b: string@");
    assert!(bare.contains(&"git-refs".to_string()), "{bare:?}");
    assert!(bare.contains(&"hosts".to_string()), "{bare:?}");
    assert!(bare.contains(&"$modes".to_string()), "{bare:?}");
    assert_eq!(offered(source, "extern 'iptables -"), ["--match", "-m"]);
    assert_eq!(
        offered(source, "extern \"git checkout <b: string@git-r"),
        ["git-refs"]
    );
    assert_eq!(
        offered(source, "extern \"git checkout <b: string@git-refs."),
        ["kind", "name"]
    );
    assert_eq!(
        offered(source, "extern tool [b: string@$modes.name(kind: "),
        ["\"very quick\"", "careful"]
    );
}

/// Owned slots whose provider returns nothing never fall back to local directory files (Gap D).
#[test]
fn owned_empty_provider_never_falls_back_to_files() {
    let source = "
        def empty-list [] { [] }
        extern tool [x: any@empty-list, --tag: string@empty-list]
    ";
    assert!(offered(source, "tool ").is_empty());
    assert!(offered(source, "tool --tag ").is_empty());
}

/// An alias wrapping a multi-word extern routes through the aliased extern family (Gap I).
#[test]
fn alias_wrapped_extern_routes_to_target_family() {
    let source = r#"
        extern cargo [--verbose]
        extern "cargo make" [--profile(-p): string@[dev release], task?: string@[build test]]
        export alias makers = cargo make
    "#;
    assert_eq!(offered(source, "makers "), ["build", "test"]);
    assert_eq!(offered(source, "makers -p "), ["dev", "release"]);
}

/// A path hole inside a sequence offers real files at empty, after an optional prefix, and
/// mid-word before a following literal (Gap K).
#[test]
fn path_hole_inside_sequence_offers_real_files() {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(dir.path().join("sample.txt"), "hi").expect("file");
    let source = r#"
        type copy-arg = [(container: string@[web db] ":")? path: path]
        extern mycp [src: copy-arg, dst: copy-arg]
    "#;
    let (_, _, mut engine, mut stack) = new_engine();
    stack.add_env_var(
        "PWD".into(),
        nu_protocol::Value::string(dir.path().to_string_lossy(), nu_protocol::Span::unknown()),
    );
    assert!(merge_input(source.as_bytes(), &mut engine, &mut stack).is_ok());
    let mut completer = NuCompleter::new(Arc::new(engine), Arc::new(stack));
    let mut vals = |line: &str| -> Vec<String> {
        completer
            .complete_blocking(line, line.len())
            .iter()
            .map(|s| s.value.clone())
            .collect()
    };
    assert!(vals("mycp ").contains(&"sample.txt".to_owned()));
    assert!(vals("mycp web:").contains(&"sample.txt".to_owned()));
    assert!(vals("mycp web:sam").contains(&"sample.txt".to_owned()));
}

/// Lead Req #4 & #5 end-to-end in the line editor: `find . -exec rm ` offers `{}` alongside `;`
/// and `+`, single-candidate `}` inserts cleanly after a complete variable, and union-of-sources
/// types (`rex focus --session main `) narrow by enclosing call flags.
#[test]
fn placeholder_single_candidate_and_union_sources_in_line_editor() {
    let (engine, stack) = load(FIND);
    let mut completer = NuCompleter::new(Arc::new(engine), Arc::new(stack));
    let exec_offers: Vec<String> = completer
        .complete_blocking("find . -exec rm ", "find . -exec rm ".len())
        .iter()
        .map(|s| s.value.clone())
        .collect();
    assert!(
        exec_offers.len() >= 3
            && exec_offers[0] == "'{}'"
            && exec_offers[1] == "';'"
            && exec_offers[2] == "+",
        "placeholder and terminators should lead ahead of delegated files: {exec_offers:?}"
    );
    let after_placeholder: Vec<String> = completer
        .complete_blocking("find . -exec rm '{}' ", "find . -exec rm '{}' ".len())
        .iter()
        .map(|s| s.value.clone())
        .collect();
    assert!(
        after_placeholder.len() >= 2
            && after_placeholder[0] == "';'"
            && after_placeholder[1] == "+",
        "terminators should lead once placeholder is already present: {after_placeholder:?}"
    );

    let kv = r#"
        type kv = [key: string "=" val: string@[a b]]
        extern kvcmd [pair: kv]
    "#;
    assert_eq!(offered(kv, "kvcmd 'mykey"), ["="]);
    assert_eq!(offered(kv, "kvcmd mykey"), ["'mykey='"]);

    let tmux_single = r##"
        def tmux-vars [] { [pane_id pane_current_command] }
        type tfmt = [(text | "#{" var: string@tmux-vars "}")*]
        extern tm [-F: tfmt]
    "##;
    assert_eq!(offered(tmux_single, "tm -F '#{pane_id"), ["}"]);

    let rex = r#"
        def rex-windows [] {
            [[session label]; [main win-main] [other win-other]]
        }
        def rex-blocks [] {
            [[session label]; [main blk-main] [other blk-other]]
        }
        type rex-focus-target = string@[left right] | string@rex-windows.label | string@rex-blocks.label
        extern rex []
        extern "rex focus" [--session(-s): string, target: rex-focus-target]
    "#;
    assert_eq!(
        offered(rex, "rex focus --session main "),
        ["blk-main", "left", "right", "win-main"]
    );
}

/// Unquoted `{}` or dynamic expressions inside `find -exec` must never terminate the command body
/// and leak `find`'s own options; terminators (`;`/`+`) stay offered until a real terminator closes
/// the body, after which `find` options resume.
#[test]
fn find_exec_opaque_word_stays_in_command_body() {
    for line in ["find . -exec rm {} ", "find . -exec rm $f "] {
        let got = offered(FIND, line);
        assert!(
            got.contains(&"';'".to_owned()) && got.contains(&"+".to_owned()),
            "{line:?} should offer terminators: {got:?}"
        );
        for find_opt in ["-name", "-type", "-print", "-delete", "-exec"] {
            assert!(
                !got.contains(&find_opt.to_owned()),
                "{line:?} leaked find option {find_opt}: {got:?}"
            );
        }
    }

    let inspected = run(
        FIND,
        "completion inspect 'find . -exec rm {} ' | get offers.value | str join ','",
    );
    let values: Vec<&str> = inspected.split(',').collect();
    assert!(values.contains(&";") && values.contains(&"+"), "{values:?}");
    assert!(!values.contains(&"-name"), "{values:?}");

    for after_term in ["find . -exec rm {} ';' ", "find . -exec rm {} + "] {
        let got = offered(FIND, after_term);
        assert!(
            got.contains(&"-name".to_owned()) && got.contains(&"-print".to_owned()),
            "{after_term:?} should resume find options after terminator: {got:?}"
        );
    }
}

/// Providers returning an empty table (`[]`, e.g. `tmux-sessions` when tmux is missing or no
/// server runs) or failing on a missing program must quietly yield an `empty(...)` verdict —
/// never `opaque(no-column:...)` — while genuine schema mismatches on non-empty tables still do.
#[test]
fn empty_and_failing_providers_yield_empty_not_no_column() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sentinel = dir.path().join("cnf-ran");
    let sentinel_str = sentinel.to_string_lossy().replace('\\', "/");

    let source = format!(
        r#"
        $env.config.hooks.command_not_found = {{|cmd|
            "ran" | save --force "{sentinel_str}"
            null
        }}
        def tmux-sessions []: nothing -> table<session: string, description: string> {{
            try {{
                let out = ^definitely_missing_tmux_binary_for_test list-sessions | complete
                if $out.exit_code != 0 {{ return [] }}
                $out.stdout | lines | each {{|s| {{session: $s, description: ""}} }}
            }} catch {{ [] }}
        }}
        def failing-sessions []: nothing -> table<session: string> {{
            ^definitely_missing_tmux_binary_for_test list-sessions | lines | wrap session
        }}
        def wrong-schema [] {{ [[other]; [val]] }}
        type tmux-target-session = [session: string@tmux-sessions.session]
        extern fake-tmux []
        extern "fake-tmux attach-session" [
            -t: tmux-target-session
            -f: string@failing-sessions.session
            -w: string@wrong-schema.session
        ]
        "#
    );

    let empty_verdict = run(
        &source,
        "completion inspect 'fake-tmux attach-session -t ' | get sections.0.verdict",
    );
    assert_eq!(empty_verdict, "empty(empty)");
    assert!(offered(&source, "fake-tmux attach-session -t ").is_empty());

    let fail_verdict = run(
        &source,
        "completion inspect 'fake-tmux attach-session -f ' | get sections.0.verdict",
    );
    assert_eq!(fail_verdict, "empty(unavailable)");
    assert!(offered(&source, "fake-tmux attach-session -f ").is_empty());
    assert!(
        !sentinel.exists(),
        "command_not_found hook must never run during provider evaluation"
    );

    let mismatch_verdict = run(
        &source,
        "completion inspect 'fake-tmux attach-session -w ' | get sections.0.verdict",
    );
    assert_eq!(mismatch_verdict, "opaque(no-column:wrong-schema)");
}

/// Command-line delegation (`string@command` / `string@(command --until ...)`) at its first word
/// must resolve and offer commands (executables on `PATH` + visible known externs) in both
/// `completion inspect` and `NuCompleter`, not sit unresolved as `deferred(command-line@N)` with
/// zero offers. Also confirms a single admitted literal (e.g. `{}`) is offered as the sole offer.
#[test]
fn command_delegation_first_word_offers_commands_and_known_externs() {
    let (_dir, mut engine, mut stack) =
        super::support::new_program_engine(&["alpha-bin", "beta-bin"]);
    let source = format!("{FIND}\n# A custom declared external tool\nextern zed-tool [--flag]\n");
    assert!(merge_input(source.as_bytes(), &mut engine, &mut stack).is_ok());

    let eval_str = |engine: &EngineState, stack: &mut Stack, cmd: &str| -> String {
        let mut engine = engine.clone();
        let mut ws = StateWorkingSet::new(&engine);
        let block = parse(&mut ws, None, cmd.as_bytes(), false);
        assert!(ws.parse_errors.is_empty(), "{:?}", ws.parse_errors);
        engine.merge_delta(ws.render()).expect("merge");
        eval_block::<WithoutDebug>(&engine, stack, &block, PipelineData::empty())
            .expect("eval")
            .body
            .into_value(Span::unknown())
            .expect("val")
            .coerce_into_string()
            .expect("str")
    };

    let verdict = eval_str(
        &engine,
        &mut stack,
        "completion inspect 'find . -name x -exec ' | get sections.0.verdict",
    );
    assert_eq!(verdict, "offered");

    let inspected = eval_str(
        &engine,
        &mut stack,
        "completion inspect 'find . -name x -exec ' | get offers.value | str join ','",
    );
    let inspected_vals: Vec<&str> = inspected.split(',').collect();
    let alpha = format!("alpha-bin{}", std::env::consts::EXE_SUFFIX);
    assert!(
        inspected_vals.contains(&alpha.as_str()),
        "PATH executable missing from completion inspect: {inspected_vals:?}"
    );
    assert!(
        inspected_vals.contains(&"zed-tool"),
        "known extern missing from completion inspect: {inspected_vals:?}"
    );

    let mut completer = NuCompleter::new(Arc::new(engine), Arc::new(stack));
    let editor_vals: Vec<String> = completer
        .complete_blocking("find . -name x -exec ", "find . -name x -exec ".len())
        .iter()
        .map(|s| s.value.clone())
        .collect();
    assert!(
        editor_vals.contains(&alpha) && editor_vals.contains(&"zed-tool".to_owned()),
        "line editor should offer PATH + known externs: {editor_vals:?}"
    );

    let narrowed: Vec<String> = completer
        .complete_blocking("find . -name x -exec zed", "find . -name x -exec zed".len())
        .iter()
        .map(|s| s.value.clone())
        .collect();
    assert_eq!(narrowed, ["zed-tool"]);

    // When a grammar admits only a single literal at a position, it is offered as the sole offer.
    let single_lit = r#"
        extern single-lit [a: string@[foo] "{}" b: string@[bar]]
    "#;
    assert_eq!(offered(single_lit, "single-lit foo "), ["'{}'"]);
}

/// A word that could fill an optional positional could as well fill any positional after it, up
/// to the first that must be written: `git annotate ` offers revisions and files alike.
#[test]
fn an_optional_positional_does_not_hide_the_ones_after_it() {
    let source = "
        extern annot [(revision: string@[main dev])? file: path]
        extern ann2 [(rev: string@[main dev])? kind: string@[blob tree]]
    ";
    let parts = |line: &str| {
        run(
            source,
            &format!("completion inspect '{line}' | get sections.owner | str join ','"),
        )
    };
    assert_eq!(parts("annot "), "annot revision,annot file");
    assert_eq!(parts("ann2 "), "ann2 rev,ann2 kind");
    assert_eq!(offered(source, "ann2 "), ["blob", "dev", "main", "tree"]);
    // Once the optional one is written, only what comes after it is left.
    assert_eq!(parts("annot main "), "annot file");
}

/// `--` only ends the options: the positionals after it may be written without it, as
/// `git blame main file` and `git log main path` are.
#[test]
fn the_terminator_is_not_required_before_what_follows_it() {
    let source = "
        extern gb [(revision: string@[main dev])? -- file: path]
        extern gl [rev?: string@[main dev] -- ...paths: path]
    ";
    let parts = |line: &str| {
        run(
            source,
            &format!("completion inspect '{line}' | get sections.owner | str join ','"),
        )
    };
    assert_eq!(parts("gb "), "gb revision,gb file");
    assert_eq!(parts("gb main "), "gb file");
    assert_eq!(parts("gb -- "), "gb file");
    assert_eq!(parts("gl main "), "gl paths");
    assert_eq!(parts("gl main -- "), "gl paths");
}

/// `...rest: string@(argv-of CMD)` forwards the full word tail into `CMD`, whether `CMD` is a
/// subcommand (`"bar log"`) or a family head (`bar`), including flags at any word position.
#[test]
fn argv_of_words_rest_completes_across_words() {
    let source = r#"
        export extern "bar log" [--oneline, rev?: string@[main dev]]
        export extern "bar view" [...log_options: string@(argv-of "bar log")]
        export extern "bar each" [...git_command: string@(argv-of bar)]
        export extern "bar wrap" [--own, ...log_options: string@(argv-of "bar log")]
    "#;
    assert_eq!(offered(source, "bar view "), ["dev", "main"]);
    assert_eq!(offered(source, "bar view --"), ["--oneline"]);
    assert_eq!(offered(source, "bar view -"), ["--oneline"]);
    assert_eq!(offered(source, "bar view --oneline "), ["dev", "main"]);

    assert_eq!(
        offered(source, "bar each "),
        ["each", "log", "view", "wrap"]
    );
    assert_eq!(offered(source, "bar each log "), ["dev", "main"]);
    assert_eq!(offered(source, "bar each log --"), ["--oneline"]);
    assert_eq!(offered(source, "bar each log --oneline "), ["dev", "main"]);

    assert_eq!(offered(source, "bar wrap --"), ["--oneline", "--own"]);
    assert_eq!(offered(source, "bar wrap --own --"), ["--oneline"]);
    assert_eq!(offered(source, "bar wrap --oneline "), ["dev", "main"]);
}

/// An alternation between flags and positionals (`(-a | (file: path)+)` or `(-a | ...files: path)`)
/// splits into separate readings so choosing `-a` rules out the positional branch and vice versa.
#[test]
fn alternation_between_flag_and_positionals_rules_out_the_other_branch() {
    let source = "
        extern mi [prog: path (-a | (file: path)+) -o -q]
        extern mi2 [prog: path (-a | ...files: path) -o -q]
    ";
    let owners = |line: &str| {
        run(
            source,
            &format!("completion inspect '{line}' | get sections.owner | str join ','"),
        )
    };

    for (cmd, slot) in [("mi", "file"), ("mi2", "files")] {
        assert_eq!(owners(&format!("{cmd} x ")), format!("{cmd} {slot}"));
        assert_eq!(offered(source, &format!("{cmd} x -")), ["-a", "-o", "-q"]);
        assert_eq!(owners(&format!("{cmd} x -a ")), "");
        assert_eq!(owners(&format!("{cmd} x -o -a ")), "");
        assert_eq!(offered(source, &format!("{cmd} x -a -")), ["-o", "-q"]);
        assert_eq!(owners(&format!("{cmd} x f1 ")), format!("{cmd} {slot}"));
        assert_eq!(owners(&format!("{cmd} x f1 f2 ")), format!("{cmd} {slot}"));
        assert_eq!(offered(source, &format!("{cmd} x f1 -")), ["-o", "-q"]);
    }
}

/// Flags declared before, between, or after `--` leave positional reachability and flag completion
/// identical; a rest positional before `--` still guards positionals declared after `--`.
#[test]
fn flags_after_terminator_do_not_break_positionals() {
    let source = "
        extern gb-after [(revision: string@[main dev])? -- file: path -b --root]
        extern gb-before [-b --root (revision: string@[main dev])? -- file: path]
        extern gb-between [(revision: string@[main dev])? -- -b --root file: path]
        extern gb-rest [rev?: string@[main dev] ...pre: string@[p1 p2] -- post: string@[q1 q2] -b]
    ";
    let owners = |line: &str| {
        run(
            source,
            &format!("completion inspect '{line}' | get sections.owner | str join ','"),
        )
    };

    for cmd in ["gb-after", "gb-before", "gb-between"] {
        assert_eq!(
            owners(&format!("{cmd} ")),
            format!("{cmd} revision,{cmd} file")
        );
        assert_eq!(owners(&format!("{cmd} main ")), format!("{cmd} file"));
        assert_eq!(owners(&format!("{cmd} -- ")), format!("{cmd} file"));
        assert_eq!(
            owners(&format!("{cmd} -b ")),
            format!("{cmd} revision,{cmd} file")
        );
        assert_eq!(offered(source, &format!("{cmd} -")), ["--root", "-b"]);
        let live = offered(source, &format!("{cmd} "));
        assert!(
            live.iter().any(|v| v == "main") && live.iter().any(|v| v == "dev"),
            "{cmd}: expected revisions in line editor, got {live:?}"
        );
    }

    assert_eq!(owners("gb-rest "), "gb-rest rev");
    assert_eq!(offered(source, "gb-rest "), ["dev", "main"]);
    assert_eq!(offered(source, "gb-rest main "), ["p1", "p2"]);
    assert_eq!(offered(source, "gb-rest -- "), ["q1", "q2"]);
}
