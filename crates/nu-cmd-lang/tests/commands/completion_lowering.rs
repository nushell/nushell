//! Externs and types written in the completion language, lowered onto completion specs and
//! answered at the cursor (`⌶`) by the completion router, providers answering from tables.

use nu_completion::{
    Admission, Answer, Asked, Atom, CallView, Catalog, Deferred, Freshness, Provided, Router,
    RuleKind, Table, Verdict, World,
};
use nu_parser::parse;
use nu_protocol::{
    DeclId, ExternDecl, RoutePart, Signature, SyntaxShape, TypeAliasId,
    engine::{EngineState, StateWorkingSet},
};
use std::{collections::HashMap, sync::Arc};

/// The externs of `source`, and the tables their providers answer with, by provider name and the
/// parameters they are given (`"jq-keys file=data.json"`), or by name alone.
struct Shelf {
    engine_state: EngineState,
    signatures: HashMap<DeclId, Arc<Signature>>,
    tables: HashMap<String, Table>,
    expansions: HashMap<String, Vec<String>>,
    /// The destinations whose world is admitted, by name.
    worlds: Vec<String>,
    /// The rows providers gave already, by provider and the directory they ran in.
    kept: HashMap<(String, Option<String>), Arc<Table>>,
}

impl Catalog for Shelf {
    fn family(&self, head: &str) -> Vec<Arc<ExternDecl>> {
        let working_set = StateWorkingSet::new(&self.engine_state);
        working_set
            .extern_family(head.as_bytes())
            .into_iter()
            .filter_map(|(_, decl_id)| working_set.get_decl(decl_id).as_extern_arc())
            .collect()
    }
    fn resolve_type(&self, id: TypeAliasId) -> Option<(String, SyntaxShape)> {
        let working_set = StateWorkingSet::new(&self.engine_state);
        let alias = working_set.get_type_alias(id);
        Some((alias.name.clone(), alias.shape.clone()))
    }
    fn type_sections(&self, id: TypeAliasId) -> Vec<Arc<ExternDecl>> {
        let working_set = StateWorkingSet::new(&self.engine_state);
        working_set
            .type_sections(id)
            .into_iter()
            .filter_map(|decl_id| working_set.get_decl(decl_id).as_extern_arc())
            .collect()
    }
    fn world(&self, destination: &str) -> Admission {
        match self.worlds.iter().any(|world| world == destination) {
            true => Admission::Known(World::Named(destination.to_owned())),
            false => Admission::Unresolved,
        }
    }
    fn provider_signature(&self, decl_id: DeclId) -> Option<Arc<Signature>> {
        self.signatures.get(&decl_id).cloned()
    }
    fn provide_table(
        &self,
        decl_id: DeclId,
        params: &[(String, Vec<String>)],
        _: &Asked<'_>,
    ) -> Option<Provided> {
        let name = &self.signatures.get(&decl_id)?.name;
        let keyed: String = (params.iter())
            .map(|(k, v)| format!(" {k}={}", v.join(",")))
            .collect();
        let table =
            (self.tables.get(&format!("{name}{keyed}"))).or_else(|| self.tables.get(name))?;
        Some(Provided {
            table: Arc::new(table.clone()),
            freshness: Freshness::Fresh,
        })
    }
    fn expand(&self, _: DeclId, word: &str) -> Option<Vec<String>> {
        self.expansions.get(word).cloned()
    }
    fn expand_names(&self, _: DeclId) -> Vec<(String, Option<String>)> {
        self.expansions.keys().map(|k| (k.clone(), None)).collect()
    }
    fn kept_table(&self, decl_id: DeclId, cwd: Option<&str>) -> Option<Arc<Table>> {
        let name = self.signatures.get(&decl_id)?.name.clone();
        let key = (name, cwd.map(str::to_owned));
        self.kept.get(&key).cloned()
    }
}

/// A table of `columns` and `rows`.
fn table_of(columns: &[&str], rows: &[&[&str]]) -> Table {
    let owned = |cells: &[&str]| cells.iter().map(|c| (*c).to_owned()).collect::<Vec<_>>();
    Table::new(owned(columns), rows.iter().map(|r| owned(r))).expect("a table")
}

impl Shelf {
    /// The externs `source` declares, which must parse cleanly.
    fn of(source: &str) -> Self {
        let mut engine_state = nu_cmd_lang::create_default_context();
        let mut working_set = StateWorkingSet::new(&engine_state);
        let _ = parse(&mut working_set, None, source.as_bytes(), false);
        assert!(
            working_set.parse_errors.is_empty(),
            "{:#?}",
            working_set.parse_errors
        );
        let delta = working_set.render();
        engine_state.merge_delta(delta).expect("merge");
        let working_set = StateWorkingSet::new(&engine_state);
        let mut signatures = HashMap::new();
        working_set.traverse_commands(|_, decl_id| {
            signatures
                .entry(decl_id)
                .or_insert_with(|| working_set.get_decl_signature_shared(decl_id));
        });
        Self {
            engine_state,
            signatures,
            tables: HashMap::new(),
            expansions: HashMap::new(),
            worlds: Vec::new(),
            kept: HashMap::new(),
        }
    }

    fn table(mut self, name: &str, columns: &[&str], rows: &[&[&str]]) -> Self {
        self.tables.insert(name.into(), table_of(columns, rows));
        self
    }

    /// The rows `name` gave already when it ran in `cwd`.
    fn kept(mut self, name: &str, cwd: Option<&str>, columns: &[&str], rows: &[&[&str]]) -> Self {
        let key = (name.to_owned(), cwd.map(str::to_owned));
        self.kept.insert(key, Arc::new(table_of(columns, rows)));
        self
    }

    /// The answer at `⌶` in `line`, its words split at spaces.
    fn answer(&self, line: &str) -> (Answer, String) {
        let (before, after) = line.split_once('⌶').unwrap_or((line, ""));
        let text = format!("{before}{after}");
        let mut atoms = Vec::new();
        let (mut hole, mut typed, mut at) = (0, 0, 0);
        for word in text.split(' ') {
            if (at..=at + word.len()).contains(&before.len()) && atoms.len() >= hole {
                hole = atoms.len();
                typed = before.len() - at;
            }
            atoms.push(Atom::bare(word, at..at + word.len()));
            at += word.len() + 1;
        }
        let router = Router {
            catalog: self,
            world: &World::Local,
        };
        let fits = |typed: &str, candidate: &str| candidate.starts_with(typed);
        (router.answer(&atoms, hole, typed, &fits), text)
    }

    /// What is offered at `⌶`, sorted.
    fn offered(&self, line: &str) -> Vec<String> {
        let mut out: Vec<String> = (self.answer(line).0.offers())
            .map(|(_, offer)| offer.value.clone())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// What `completion why` says at `⌶`.
    fn why(&self, line: &str) -> Vec<String> {
        let (answer, text) = self.answer(line);
        answer.lines(&text)
    }

    /// The readings declared for `route`.
    fn readings(&self, route: &str) -> Vec<CallView> {
        let Some(head) = route.split_whitespace().next() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for decl in self.family(head) {
            if decl.is_section() {
                continue;
            }
            let mut words: Vec<String> = decl
                .route
                .iter()
                .filter_map(|p| match p {
                    RoutePart::Word(w) => Some(w.item.clone()),
                    _ => None,
                })
                .collect();
            if let Some(first) = words.first_mut() {
                *first = head.to_owned();
            }
            if words.join(" ") != route {
                continue;
            }
            for reading in &decl.readings {
                out.extend(CallView::variants_of(
                    self,
                    &words,
                    &decl,
                    reading,
                    &[],
                    &[],
                ));
            }
        }
        out
    }
}

#[test]
fn ssh_targets_options_and_jumps() {
    let shelf = Shelf::of(
        r#"
        def ssh-hosts [] { [] }
        type ssh-target = [(user: string@ssh-hosts.user "@")? host: string@ssh-hosts.host (":" port: int)?]
        extern ssh [
          destination: ssh-target
          -J: list<ssh-target>
          -o*: record<ControlMaster: string@[yes no ask auto autoask], Compression: bool, IdentityFile: path>
          -i*: path, -p: int, -v*
          ...command: string@(remote destination)
        ]
        "#,
    )
    .table(
        "ssh-hosts",
        &["user", "host"],
        &[&["alice", "prod"], &["alice", "dev"], &["bob", "staging"]],
    );
    assert_eq!(shelf.offered("ssh alice@⌶"), ["dev", "prod"]);
    // A user or a host may begin the word.
    assert_eq!(
        shelf.offered("ssh ⌶"),
        ["alice", "bob", "dev", "prod", "staging"]
    );
    assert_eq!(shelf.offered("ssh -o Contr⌶"), ["ControlMaster="]);
    assert_eq!(
        shelf.offered("ssh -o ControlMaster=a⌶"),
        ["ask", "auto", "autoask"]
    );
    assert_eq!(shelf.offered("ssh -o Compression=⌶"), ["false", "true"]);
    assert_eq!(shelf.offered("ssh -J bob@⌶"), ["staging"]);
    // `-o*` may be given again; `-p` once.
    let offered = shelf.offered("ssh -o Compression=yes -p 22 -⌶");
    assert!(offered.contains(&"-o".to_owned()) && !offered.contains(&"-p".to_owned()));
}

const FFMPEG: &str = r#"
    def ff-codecs []: nothing -> table<ext: string, stream: string, codec: string> { [] }
    extern "ff-output -f mp4" [-movflags: string@[faststart frag_keyframe]]
    type ff-output = [
      ("-c:<stream: string@[v a s d]>": string@ff-codecs.codec | -f: string@[mp4 webm mp3])*
      out: [text "." ext: string@ff-codecs.ext]
    ]
    extern ffmpeg [-i*: path, -y, ...outputs: ff-output]
"#;

fn ffmpeg() -> Shelf {
    Shelf::of(FFMPEG).table(
        "ff-codecs",
        &["ext", "stream", "codec"],
        &[
            &["webm", "v", "libvpx-vp9"],
            &["webm", "a", "libopus"],
            &["mp4", "v", "libx264"],
            &["mp4", "a", "aac"],
            &["mp3", "a", "libmp3lame"],
        ],
    )
}

/// The output file right of the cursor narrows the codecs left of it, by its extension (the
/// last dot's); a section scoped to the output type opens with `-f mp4` in that output.
#[test]
fn ffmpeg_outputs_join_codecs_and_open_scoped_sections() {
    let shelf = ffmpeg();
    assert_eq!(
        shelf.offered("ffmpeg -i in.mkv -c:v ⌶ out.webm"),
        ["libvpx-vp9"]
    );
    assert_eq!(
        shelf.offered("ffmpeg -i in.mkv -c:a ⌶ my.song.mp3"),
        ["libmp3lame"]
    );
    assert_eq!(shelf.offered("ffmpeg -i in.mkv -c:⌶"), ["a", "d", "s", "v"]);
    assert_eq!(
        shelf.offered("ffmpeg -i in.mkv out.⌶"),
        ["mp3", "mp4", "webm"]
    );
    let why = shelf.why("ffmpeg -i in.mkv -c:a ⌶ my.song.mp3");
    assert!(
        why.iter()
            .any(|l| l.contains("ext=mp3") && l.contains("rows=1")),
        "{why:?}"
    );
    // `-movflags` belongs to an mp4 output only.
    assert!(
        shelf
            .offered("ffmpeg -i in.mkv -f mp4 -mov⌶")
            .contains(&"-movflags".to_owned())
    );
    assert!(!(shelf.offered("ffmpeg -i in.mkv -f webm -mov⌶")).contains(&"-movflags".to_owned()));
    assert!(
        shelf
            .offered("ffmpeg -i in.mkv -f mp4 -movflags ⌶")
            .contains(&"faststart".to_owned())
    );
    // The section's literal value is offered for its flag.
    assert!(
        shelf
            .offered("ffmpeg -i in.mkv -f ⌶")
            .contains(&"mp4".to_owned())
    );
}

/// Two `extern ps` are two readings; `-u` narrows the pids `-p` offers, by list membership.
#[test]
fn ps_readings_and_list_joins() {
    let shelf = Shelf::of(
        "
        def procs [] { [] }
        extern ps [-e, -f, -u: list<string@procs.user>, -p: list<int@procs.pid>]
        extern ps [bundle: [(string@[a u x e f l w])+], ...pids: int@procs.pid]
        ",
    )
    .table(
        "procs",
        &["pid", "user", "name"],
        &[
            &["1", "root", "init"],
            &["42", "alice", "vim"],
            &["43", "alice", "zsh"],
            &["77", "bob", "top"],
        ],
    );
    assert_eq!(shelf.readings("ps").len(), 2);
    assert_eq!(shelf.offered("ps -u alice -p ⌶"), ["42", "43"]);
    assert_eq!(shelf.offered("ps -u alice,bob -p ⌶"), ["42", "43", "77"]);
    assert_eq!(shelf.offered("ps -u bob -p 1,⌶"), ["77"]);
    assert_eq!(shelf.offered("ps aux ⌶"), ["1", "42", "43", "77"]);
    assert!(shelf.offered("ps au⌶").contains(&"x".to_owned()));
    let why = shelf.why("ps -⌶");
    assert!(why.contains(&"reading=1/2".to_owned()), "{why:?}");
}

/// Flag-keyed sections open with their flag's value and add their flags, cumulatively or,
/// with `@last-wins`, replacing the earlier one; a section name's value completes the flag.
#[test]
fn iptables_sections_accumulate_or_replace() {
    let source = |attribute: &str| {
        format!(
            r#"
            def ipt-chains [] {{ [] }}
            {attribute}
            extern iptables [--table(-t): string@ipt-chains.table, --append(-A): string@ipt-chains.chain, --match(-m)*: string, --protocol(-p): string]
            extern "iptables -m state" [--state: list<string@[NEW ESTABLISHED RELATED INVALID]>]
            extern "iptables -m comment" [--comment: string]
            extern "iptables -p tcp" [--dport: int, --sport: int]
            "#
        )
    };
    let chains = |shelf: Shelf| {
        shelf.table(
            "ipt-chains",
            &["table", "chain"],
            &[
                &["filter", "INPUT"],
                &["filter", "OUTPUT"],
                &["nat", "PREROUTING"],
            ],
        )
    };
    let cumulative = chains(Shelf::of(&source("")));
    assert_eq!(cumulative.offered("iptables -t nat -A ⌶"), ["PREROUTING"]);
    assert_eq!(cumulative.offered("iptables -m ⌶"), ["comment", "state"]);
    assert_eq!(
        cumulative.offered("iptables -m state --state NEW,⌶"),
        ["ESTABLISHED", "INVALID", "NEW", "RELATED"]
    );
    assert_eq!(cumulative.offered("iptables -p tcp --dp⌶"), ["--dport"]);
    assert!(cumulative.offered("iptables --dp⌶").is_empty());
    let both = cumulative.offered("iptables -m state -m comment --⌶");
    assert!(both.contains(&"--state".to_owned()) && both.contains(&"--comment".to_owned()));
    let why = cumulative.why("iptables -m state --st⌶");
    assert!(
        why.contains(&"section=iptables -m state".to_owned()),
        "{why:?}"
    );

    let replacing = chains(Shelf::of(&source("@last-wins [-m]")));
    let last = replacing.offered("iptables -m state -m comment --⌶");
    assert!(!last.contains(&"--state".to_owned()) && last.contains(&"--comment".to_owned()));
}

const GIT: &str = r#"
    @refresh --watch [.git/HEAD]
    def git-refs []: nothing -> table<name: string, kind: string, description: string> { [] }
    def git-aliases [] { [] }
    @expand git-aliases
    extern git [-C: directory, --version]
    extern "git switch" [branch?: string@git-refs.name(kind: branch), (--create(-c): string | --detach(-d))?, --[no-]track(-t)]
    extern "git checkout" [branch?: string@git-refs.name, --force(-f)]
    extern "git checkout --" [...files: path]
"#;

/// Fixed cells, cardinality, negation, alias expansion and the `--` reading of git.
#[test]
fn git_refs_rules_and_aliases() {
    let mut shelf = Shelf::of(GIT).table(
        "git-refs",
        &["name", "kind", "description"],
        &[
            &["main", "branch", "the default"],
            &["dev", "branch", "work"],
            &["v1.0", "tag", "a release"],
        ],
    );
    shelf
        .expansions
        .insert("co".into(), vec!["checkout".into()]);
    assert_eq!(shelf.offered("git switch ⌶"), ["dev", "main"]);
    assert_eq!(shelf.offered("git checkout ⌶"), ["dev", "main", "v1.0"]);
    assert_eq!(shelf.offered("git co m⌶"), ["main"]);
    assert_eq!(shelf.offered("git -C . switch d⌶"), ["dev"]);
    assert_eq!(
        shelf.offered("git switch -c x --⌶"),
        ["--no-track", "--track"]
    );
    let why = shelf.why("git switch -c x --⌶");
    assert!(
        why.iter().any(|l| l.contains("blocked=--detach")
            && l.contains("by=(--create(-c): string | --detach(-d))?")),
        "{why:?}"
    );
    let switch = &shelf.readings("git switch")[0];
    let kinds: Vec<RuleKind> = switch.rules.iter().map(|r| r.kind).collect();
    assert_eq!(kinds, [RuleKind::AtMostOne, RuleKind::Overrides]);
    // Two readings of `git checkout`: a branch, or files after `--`.
    assert_eq!(shelf.readings("git checkout").len(), 2);
}

/// A provider parameter binds to a slot right of the cursor; `ws` may lead the filter.
#[test]
fn jq_keys_come_from_the_data_file() {
    let shelf = Shelf::of(
        r#"
        def jq-keys [file?: path] { [] }
        type jq-filter = [ws "." key: string@jq-keys]
        extern jq [--raw-output(-r), filter: jq-filter, file?: path]
        "#,
    )
    .table(
        "jq-keys file=data.json",
        &["key"],
        &[&["name"], &["version"]],
    )
    .table("jq-keys file=other.json", &["key"], &[&["other"]]);
    assert_eq!(shelf.offered("jq .⌶ data.json"), ["name", "version"]);
    assert_eq!(shelf.offered("jq -r .⌶ other.json"), ["other"]);
}

const TMUX: &str = r##"
    def tmux-variables [] { [] }
    type tmux-format = [(text | "#{" tmux-expr "}")*]
    type tmux-expr = string@tmux-variables
                   | ["#{" tmux-expr "}"]
                   | ["?" tmux-expr "," tmux-format "," tmux-format]
                   | [("==" | "!=") ":" tmux-expr "," tmux-expr]
    def tmux-panes [-L: string] { [] }
    type tmux-target = [session: string@tmux-panes.session (":" window: string@tmux-panes.window ("." pane: string@tmux-panes.pane)?)?]
    @prefix
    extern tmux [-L: string, ...commands: string@(command --until [";"] --repeat)]
    @alias [neww]
    extern "tmux new-window" [-d, -t: tmux-target, -F: tmux-format]
    extern "tmux split-window" [-h, -t: tmux-target]
"##;

/// Recursive formats, targets narrowing by session, aliases, prefixes and command lists.
#[test]
fn tmux_formats_targets_and_command_lists() {
    let shelf = Shelf::of(TMUX)
        .table(
            "tmux-variables",
            &["value"],
            &[&["pane_current_command"], &["session_name"]],
        )
        .table(
            "tmux-panes",
            &["session", "window", "pane"],
            &[
                &["work", "1", "0"],
                &["work", "2", "0"],
                &["play", "1", "0"],
            ],
        );
    assert_eq!(
        shelf.offered("tmux neww -F #{?#{==:#{pane_c⌶"),
        ["pane_current_command"]
    );
    assert_eq!(shelf.offered("tmux neww -t work:⌶"), ["1", "2"]);
    assert_eq!(shelf.offered("tmux neww -t ⌶"), ["play", "work"]);
    assert_eq!(shelf.offered("tmux new-w -⌶"), ["-F", "-d", "-t"]);
    assert_eq!(
        shelf.offered("tmux neww -d ; split-window -⌶"),
        ["-h", "-t"]
    );
    assert_eq!(
        shelf.offered("tmux neww ; ⌶"),
        ["new-window", "split-window"]
    );
    // The options leading the line reach the providers of every command in it.
    let shelf = shelf.table("tmux-panes L=sock", &["session"], &[&["remote"]]);
    assert_eq!(shelf.offered("tmux -L sock neww -t ⌶"), ["remote"]);
    assert_eq!(
        shelf.offered("tmux -L sock neww -d ; split-window -t ⌶"),
        ["remote"]
    );
}

/// A provider's parameter binds to an option of a parent route; a fixed cell narrows.
#[test]
fn databricks_clusters_by_profile_and_state() {
    let shelf = Shelf::of(
        r#"
        def dbx-profiles [] { [] }
        def dbx-clusters [--profile: string] { [] }
        extern databricks [--profile(-p): string@dbx-profiles.name, --output(-o): string@[text json]]
        extern "databricks clusters start" [cluster_id: string@dbx-clusters.cluster_id(state: TERMINATED)]
        "#,
    )
    .table("dbx-profiles", &["name"], &[&["work"], &["home"]])
    .table(
        "dbx-clusters profile=work",
        &["cluster_id", "state"],
        &[&["c1", "TERMINATED"], &["c2", "RUNNING"]],
    );
    assert_eq!(
        shelf.offered("databricks --profile work clusters start ⌶"),
        ["c1"]
    );
    assert_eq!(shelf.offered("databricks -p work clusters start ⌶"), ["c1"]);
    assert_eq!(shelf.offered("databricks -p ⌶"), ["home", "work"]);
    assert_eq!(shelf.offered("databricks -o ⌶"), ["json", "text"]);
}

/// `+<toolchain>` is a glued option of its own leader; a subcommand's flag offers a column.
#[test]
fn cargo_toolchains_and_binaries() {
    let shelf = Shelf::of(
        r#"
        def cargo-toolchains [] { [] }
        def cargo-bins [] { [] }
        extern cargo [+<toolchain>: string@cargo-toolchains, --verbose(-v)]
        extern "cargo run" [--bin: string@cargo-bins.name, --release]
        "#,
    )
    .table("cargo-toolchains", &["value"], &[&["stable"], &["nightly"]])
    .table("cargo-bins", &["name"], &[&["app"], &["tool"]]);
    assert_eq!(shelf.offered("cargo +n⌶"), ["nightly"]);
    assert_eq!(shelf.offered("cargo +nightly run --bin ⌶"), ["app", "tool"]);
    assert_eq!(shelf.offered("cargo -⌶"), ["--verbose", "-v"]);
}

/// `kind/name`: the name narrows by the kind in the same word, and the namespace of the
/// parent route reaches the provider.
#[test]
fn kubectl_names_narrow_by_kind_and_namespace() {
    let shelf = Shelf::of(
        r#"
        def kube-resources [--namespace: string] { [] }
        type kube-ref = [kind: string@kube-resources.kind "/" name: string@kube-resources.name]
        extern kubectl [--namespace(-n): string@[default kube-system]]
        extern "kubectl get" [resource: kube-ref]
        "#,
    )
    .table(
        "kube-resources",
        &["kind", "name"],
        &[&["pod", "web-1"], &["pod", "web-2"], &["svc", "web"]],
    )
    .table(
        "kube-resources namespace=kube-system",
        &["kind", "name"],
        &[&["pod", "dns"]],
    );
    assert_eq!(shelf.offered("kubectl get pod/⌶"), ["web-1", "web-2"]);
    assert_eq!(shelf.offered("kubectl get svc/⌶"), ["web"]);
    assert_eq!(shelf.offered("kubectl -n kube-system get pod/⌶"), ["dns"]);
    assert_eq!(shelf.offered("kubectl get ⌶"), ["pod", "svc"]);
}

const FIND: &str = r#"
    type find-expr = [find-term (("-o" | "-a")? find-term)*]
    type find-term = ["!" find-term] | ["(" find-expr ")"] | [-name: glob] | [-type: string@[f d l]]
                   | [-newer: path] | [-exec: string@(command --until [";" "+"])] | [-print] | [-delete]
    extern find [...start: path, ...expr: find-expr]
"#;

/// A recursive expression of words after the start paths.
#[test]
fn find_expressions() {
    let shelf = Shelf::of(FIND);
    assert_eq!(shelf.offered("find . -ty⌶"), ["-type"]);
    assert_eq!(shelf.offered("find . -type ⌶"), ["d", "f", "l"]);
    let flags = ["-delete", "-exec", "-name", "-newer", "-print", "-type"];
    assert_eq!(shelf.offered("find . ( -name x -o -⌶"), flags);
    let after_exec = shelf.offered("find . -exec ls ; -⌶");
    assert!(flags.iter().all(|f| after_exec.contains(&(*f).to_owned())));
    assert!(after_exec.contains(&"-o".to_owned()));
    // The command of `-exec` is a command line of its own.
    let why = shelf.why("find . -exec l⌶");
    assert!(
        why.iter().any(|l| l.contains("defer=command-line")),
        "{why:?}"
    ); // Its arguments are that command line's too, from the command on.
    assert_eq!(command_starts(&shelf, "find . -exec rm -r⌶"), Some(3));
}

/// `...ops: record<…>`: several `key=value` words.
#[test]
fn dd_operands() {
    let shelf = Shelf::of(
        "
        extern dd [...ops: record<if: path, of: path, bs: string@[512 1K 4M], status: string@[none noxfer progress]>]
        ",
    );
    assert_eq!(shelf.offered("dd st⌶"), ["status="]);
    assert_eq!(
        shelf.offered("dd if=x status=⌶"),
        ["none", "noxfer", "progress"]
    );
    assert_eq!(shelf.offered("dd ⌶"), ["bs=", "if=", "of=", "status="]);
}

/// Classic externs and completion-language externs are both represented directly as `ExternDecl`
/// families without a separate lowering step.
#[test]
fn all_extern_families_are_resolved_directly() {
    let shelf = Shelf::of(
        r#"
        extern plain [--verbose(-v), file: path]
        extern tool [--verbose(-v)]
        extern "tool sub" [--[no-]color]
        "#,
    );
    let plain_routes: Vec<String> = (shelf.family("plain").into_iter())
        .map(|d| d.name.clone())
        .collect();
    assert_eq!(plain_routes, ["plain"]);
    let tool_routes: Vec<String> = (shelf.family("tool").into_iter())
        .map(|d| d.name.clone())
        .collect();
    assert_eq!(tool_routes, ["tool", "tool sub"]);
}

/// The readings of a module's `export extern main` are those of the command it is used as.
#[test]
fn module_main_readings() {
    let shelf = Shelf::of(
        "
        module ps {
            export def procs [] { [] }
            export extern main [-e, -u: list<string@procs.user>]
            export extern main [bundle: [(string@[a u x])+]]
        }
        use ps
        ",
    );
    assert_eq!(shelf.readings("ps").len(), 2);
    assert!(shelf.offered("ps au⌶").contains(&"x".to_owned()));
    assert!(shelf.offered("ps -⌶").contains(&"-u".to_owned()));
}

/// The directory of the paths a call completes: the one its `@cwd` option or positional names,
/// in the call or in a route above it.
fn paths_in(shelf: &Shelf, line: &str) -> Option<Option<String>> {
    (shelf.answer(line).0.sections.iter()).find_map(|section| match &section.verdict {
        Verdict::Deferred(Deferred::Paths { cwd, .. }) => Some(cwd.clone()),
        _ => None,
    })
}

/// `directory@cwd` rebases the paths after it, in its call and in subcommands.
#[test]
fn cwd_options_rebase_paths() {
    let shelf = Shelf::of(
        r#"
        extern tar [-C: directory@cwd, -f: path, ...files: path]
        extern git [-C: directory@cwd]
        extern "git add" [...paths: path]
        "#,
    );
    assert_eq!(paths_in(&shelf, "tar -C sub ⌶"), Some(Some("sub".into())));
    assert_eq!(paths_in(&shelf, "tar ⌶"), Some(None));
    assert_eq!(
        paths_in(&shelf, "git -C sub add ⌶"),
        Some(Some("sub".into()))
    );
    // The option's own value is a directory.
    let why = shelf.why("tar -C ⌶");
    assert!(why.iter().any(|l| l.contains("defer=dir")), "{why:?}");
}

/// Rests before and after a literal `--` are two runs of words.
#[test]
fn rests_before_and_after_the_terminator() {
    let shelf = Shelf::of(
        r#"
        def git-refs [] { [] }
        extern git []
        extern "git diff" [--stat, ...revs: string@git-refs.name, --, ...paths: path]
        "#,
    )
    .table("git-refs", &["name"], &[&["main"], &["dev"]]);
    assert_eq!(shelf.offered("git diff ma⌶"), ["main"]);
    assert_eq!(shelf.offered("git diff main d⌶"), ["dev"]);
    assert_eq!(paths_in(&shelf, "git diff main -- ⌶"), Some(None));
    assert_eq!(shelf.offered("git diff main -- d⌶"), Vec::<String>::new());
}

/// A section scoped to a type of several branches opens in each branch that repeats flags.
#[test]
fn scoped_sections_open_in_every_branch() {
    let shelf = Shelf::of(
        r#"
        extern "ff-output -f mp4" [-movflags: string@[faststart frag_keyframe]]
        type ff-output = [(-f: string@[mp4 webm] | -y)* out: path] | ["-"]
        extern ffmpeg [-i*: path, ...outputs: ff-output]
        "#,
    );
    assert!(
        shelf
            .offered("ffmpeg -i in.mkv -f mp4 -mov⌶")
            .contains(&"-movflags".to_owned())
    );
    assert!(
        shelf
            .offered("ffmpeg -i in.mkv -f mp4 -movflags ⌶")
            .contains(&"faststart".to_owned())
    );
    assert!(!(shelf.offered("ffmpeg -i in.mkv -f webm -mov⌶")).contains(&"-movflags".to_owned()));
}

/// A provider's flag binds by its long name or its letter, and `-` and `_` are alike.
#[test]
fn provider_parameters_bind_by_long_or_short_name() {
    let shelf = Shelf::of(
        r#"
        def panes [--socket(-L): string, --config_file: string] { [] }
        extern tmux [-L: string, --config-file(-f): path, ...commands: string@(command --until [";"] --repeat)]
        extern "tmux kill-pane" [-t: string@panes.pane]
        def srv-panes [--socket(-L): string] { [] }
        extern srv [--socket(-S): string]
        extern "srv attach" [pane: string@srv-panes.pane]
        "#,
    )
    .table("panes", &["pane"], &[&["local"]])
    .table("panes socket=a", &["pane"], &[&["on-a"]])
    .table("panes config_file=x.conf", &["pane"], &[&["from-x"]])
    .table("srv-panes socket=a", &["pane"], &[&["on-a"]]);
    assert_eq!(shelf.offered("tmux kill-pane -t ⌶"), ["local"]);
    assert_eq!(shelf.offered("tmux -L a kill-pane -t ⌶"), ["on-a"]);
    assert_eq!(shelf.offered("tmux -f x.conf kill-pane -t ⌶"), ["from-x"]);
    assert_eq!(shelf.offered("srv --socket a attach ⌶"), ["on-a"]);
    assert_eq!(shelf.offered("srv -S a attach ⌶"), ["on-a"]);
}

/// Only a dot makes `text` read up to its last occurrence (a file name's stem); other
/// separators end `text` at their first.
#[test]
fn text_reads_to_the_last_dot_only() {
    let shelf = Shelf::of(
        r#"
        type file = [text "." ext: string@[webm mp4]]
        type at = [text ":" port: string@[22 80]]
        extern tool [-o: file, -p: at]
        "#,
    );
    assert_eq!(shelf.offered("tool -o my.clip.⌶"), ["mp4", "webm"]);
    assert_eq!(shelf.offered("tool -p host:⌶"), ["22", "80"]);
    assert!(shelf.offered("tool -p a:b:⌶").is_empty());
}

/// Every flag of a branch excludes those of the other branches, and a group alternating a
/// flag with a positional is two readings.
#[test]
fn cardinality_counts_every_flag_of_a_branch() {
    let shelf = Shelf::of(
        "
        extern t [((--a --b) | --c)?, --d]
        extern jq [(--from-file(-f): path | filter: string@[.name .version]), file?: path]
        ",
    );
    let after_a = shelf.offered("t --a --⌶");
    assert!(after_a.contains(&"--b".to_owned()) && !after_a.contains(&"--c".to_owned()));
    let after_b = shelf.offered("t --b --⌶");
    assert!(!after_b.contains(&"--c".to_owned()) && after_b.contains(&"--d".to_owned()));
    let after_c = shelf.offered("t --c --⌶");
    assert!(!after_c.contains(&"--a".to_owned()) && !after_c.contains(&"--b".to_owned()));
    // `-f` stands for the filter: what follows it is the file, not a filter.
    assert_eq!(shelf.readings("jq").len(), 2);
    assert_eq!(shelf.offered("jq .⌶"), [".name", ".version"]);
    assert_eq!(paths_in(&shelf, "jq -f prog.jq ⌶"), Some(None));
    assert!(
        !shelf
            .offered("jq -f prog.jq ⌶")
            .contains(&".name".to_owned())
    );
}

/// Groups that alternate flags with positionals split an extern into at most 64 readings.
#[test]
fn mixed_groups_split_into_a_bounded_number_of_readings() {
    let groups = (0..8)
        .map(|i| format!("(--f{i} | p{i}: string@[v{i}])"))
        .collect::<Vec<_>>()
        .join(", ");
    let shelf = Shelf::of(&format!("extern many [{groups}]"));
    // Six groups split (2^6); the last two stay whole.
    assert_eq!(shelf.readings("many").len(), 64);
    let offered = shelf.offered("many ⌶");
    assert!(offered.contains(&"v0".to_owned()), "{offered:?}");
    assert!(!shelf.offered("many --f0 ⌶").contains(&"v0".to_owned()));
}

/// A value written elsewhere on the line that its `const` table lacks rules its reading out.
#[test]
fn written_values_outside_their_table_rule_a_reading_out() {
    let shelf = Shelf::of(
        "
        const kinds = [[name]; [pod] [svc]]
        extern k [kind: string@$kinds.name, name: string@[a b]]
        extern k [file: path, mode: string@[r w]]
        ",
    );
    assert_eq!(shelf.offered("k pod ⌶"), ["a", "b", "r", "w"]);
    assert_eq!(shelf.offered("k nope ⌶"), ["r", "w"]);
}

/// A written value is looked for among the rows its joins with the rest of the line leave, and
/// among those its provider gave in the directory the call runs in (`-C`), never running it.
#[test]
fn written_values_are_checked_in_their_directory_and_joins() {
    let shelf = Shelf::of(
        "
        const kinds = [[name ns]; [pod a] [svc b]]
        def files [] { [] }
        extern k [--ns: string, kind: string@$kinds.name, name: string@[x y]]
        extern k [--ns: string, file: path, mode: string@[r w]]
        extern t [-C: directory@cwd, f: string@files.name, mode: string@[r w]]
        extern t [-C: directory@cwd, x: path, y: string@[p q]]
        ",
    )
    .kept("files", Some("/d"), &["name"], &[&["here"]])
    .kept("files", None, &["name"], &[&["home"]]);
    // `pod` is of the namespace `a`, not `b`.
    assert_eq!(shelf.offered("k --ns a pod ⌶"), ["r", "w", "x", "y"]);
    assert_eq!(shelf.offered("k --ns b pod ⌶"), ["r", "w"]);
    // `here` is what `files` gave in `/d`; `home` what it gave in the working directory.
    assert_eq!(shelf.offered("t -C /d here ⌶"), ["p", "q", "r", "w"]);
    assert_eq!(shelf.offered("t -C /d home ⌶"), ["p", "q"]);
    assert_eq!(shelf.offered("t home ⌶"), ["p", "q", "r", "w"]);
}

/// A nested sequence at the cursor joins with every reading of the word around it.
#[test]
fn nested_holes_join_with_every_enclosing_reading() {
    let shelf = Shelf::of(
        r#"
        def tbl [] { [] }
        extern tool [arg: [(x: string@tbl.x | y: string@tbl.y) ":" v: [k: string@tbl.k]]]
        "#,
    )
    .table(
        "tbl",
        &["x", "y", "k"],
        &[&["p", "", "k1"], &["", "p", "k2"], &["q", "", "k3"]],
    );
    assert_eq!(shelf.offered("tool p:⌶"), ["k1", "k2"]);
}

/// The word where a reading's command line starts at `⌶`, if it defers to one.
fn command_starts(shelf: &Shelf, line: &str) -> Option<usize> {
    shelf
        .answer(line)
        .0
        .sections
        .iter()
        .find_map(|section| match section.verdict {
            Verdict::Deferred(Deferred::CommandLine { from_atom, .. }) => Some(from_atom),
            _ => None,
        })
}

/// An inline sequence rest without flags reads the characters of each word: `NAME=value`
/// assignments before a command (amendment 6). An extern named like a builtin source does not
/// hide it.
#[test]
fn assignments_before_a_command_read_each_word() {
    let shelf = Shelf::of(
        "
        extern env [
            ...env: [name: string@[HOME PATH] \"=\" text]
            --unset(-u): string@env
            -p: int@processes
            ...command: string@command
        ]
        ",
    );

    assert_eq!(command_starts(&shelf, "env HOME=1 PATH=2 git ch⌶"), Some(3));
    assert_eq!(command_starts(&shelf, "env HOME=1 git ⌶"), Some(2));
    assert_eq!(command_starts(&shelf, "env -u A git -⌶"), Some(3));
    assert_eq!(shelf.offered("env HO⌶"), ["HOME"]);
    assert_eq!(shelf.offered("env HOME=1 PA⌶"), ["PATH"]);
    // A word that is no assignment is the command.
    assert_eq!(command_starts(&shelf, "env HOME=1 B ⌶"), Some(2));
    assert_eq!(command_starts(&shelf, "env OTHER=1 ⌶"), Some(1));
    // A word typed as an assignment is no command.
    assert_eq!(command_starts(&shelf, "env HOME=⌶"), None);
    assert_eq!(command_starts(&shelf, "env HOME=1⌶"), None);
}

/// A lone dash offers long and short options; options of the parent route to a subcommand,
/// written before it; a flag typed bare offers its values.
#[test]
fn options_route_around_subcommands() {
    let shelf = Shelf::of(
        "
        extern tool [--verbose(-v), --color: string@[auto never], -C: directory, --[no-]pager]
        extern \"tool sub\" [--all(-a), target?: string@[one two]]
        extern \"tool sub deep\" [--force(-f), name?: string@[x]]
        ",
    );
    assert_eq!(
        shelf.offered("tool -⌶"),
        ["--color", "--no-pager", "--pager", "--verbose", "-C", "-v"]
    );
    assert_eq!(shelf.offered("tool --color ⌶"), ["auto", "never"]);
    assert_eq!(
        shelf.offered("tool -v -C dir sub ⌶"),
        ["deep", "one", "two"]
    );
    assert_eq!(shelf.offered("tool -v sub -a deep ⌶"), ["x"]);
    assert_eq!(shelf.offered("tool sub deep -⌶"), ["--force", "-f"]);
}

/// The remote command of `ssh` runs in the world of the host the destination names, not of the
/// whole word (`bob@staging:22` is `staging`).
#[test]
fn a_remote_world_is_keyed_by_the_host() {
    let mut shelf = Shelf::of(
        "
        type ssh-target = [(user: string \"@\")? host: string (\":\" port: int)?]
        extern ssh [destination: ssh-target, -p: int, ...command: string@(remote destination)]
        extern git [sub?: string@[checkout commit], --[no-]pager]
        ",
    );
    shelf.worlds.push("staging".into());
    assert_eq!(shelf.offered("ssh bob@staging:22 git ch⌶"), ["checkout"]);
    assert_eq!(shelf.offered("ssh staging git ch⌶"), ["checkout"]);
    let why = shelf.why("ssh bob@prod git ch⌶");
    assert!(
        why.iter().any(|l| l.contains("world-unresolved")),
        "{why:?}"
    );
}

/// The letters of a first-word bundle that take values take the next words, in order.
#[test]
fn a_bundle_queues_the_values_of_its_letters() {
    let shelf = Shelf::of(
        "
        @bundle
        extern tar [-x, -c, -b: int@[10 20], -f: path, ...files: path]
        ",
    );
    let owner = |line: &str| {
        let why = shelf.why(line);
        why.into_iter()
            .find_map(|line| line.strip_prefix("owner=").map(str::to_owned))
            .unwrap_or_default()
    };
    assert_eq!(shelf.offered("tar xbf ⌶"), ["10", "20"]);
    assert!(
        owner("tar xbf 20 ⌶").starts_with("tar/-f/"),
        "{}",
        owner("tar xbf 20 ⌶")
    );
    assert!(owner("tar xbf 20 a.tar ⌶").starts_with("tar/files/"));
    assert!(owner("tar xfb a.tar ⌶").starts_with("tar/-b/"));
}

/// Each item of a list of a sequence type joins with its own holes only: in
/// `bob@staging,alice@⌶` the host is alice's.
#[test]
fn list_items_join_within_their_own_instance() {
    let shelf = Shelf::of(
        "
        const logins = [[user host]; [bob staging] [alice prod] [alice dev]]
        type target = [(user: string \"@\")? host: string@$logins.host]
        extern ssh [-J: list<target>, --[no-]x]
        ",
    );
    assert_eq!(shelf.offered("ssh -J alice@⌶"), ["dev", "prod"]);
    assert_eq!(shelf.offered("ssh -J bob@staging,alice@⌶"), ["dev", "prod"]);
    assert_eq!(shelf.offered("ssh -J alice@prod,bob@⌶"), ["staging"]);
}

/// A glued spelling claims only a word its rule reads: `-10` is nice's adjustment, `--adj` the
/// start of `--adjustment`.
#[test]
fn a_glued_spelling_claims_only_what_it_reads() {
    let shelf = Shelf::of(
        "
        extern nice [--adjustment(-n): int, -<adjustment>: int, ...command: string@command]
        ",
    );
    assert_eq!(shelf.offered("nice --adj⌶"), ["--adjustment"]);
    assert_eq!(command_starts(&shelf, "nice -10 gi⌶"), Some(2));
}

/// `@global`: the parent's options may follow a subcommand's words too, and are offered there;
/// the subcommand's own spelling wins. Without it they stay before the subcommand.
#[test]
fn global_options_follow_subcommands() {
    let shelf = Shelf::of(
        r#"
        @global
        extern k [--namespace(-n): string@[default kube-system], --verbose(-v)]
        extern "k get" [--watch(-w), --verbose: int, resource?: string@[pod svc]]
        extern git [-C: directory, --version]
        extern "git switch" [--create(-c): string]
        "#,
    );
    assert_eq!(shelf.offered("k get -n ⌶"), ["default", "kube-system"]);
    assert_eq!(shelf.offered("k get -w -n kube-system ⌶"), ["pod", "svc"]);
    let flags = shelf.offered("k get -⌶");
    for flag in ["--namespace", "-n", "--watch", "-w", "--verbose"] {
        assert!(flags.contains(&flag.to_owned()), "{flag} in {flags:?}");
    }
    // `--verbose` is get's own, so the parent's `-v` stays the parent's.
    assert!(!flags.contains(&"-v".to_owned()), "{flags:?}");
    // git's options are not global.
    assert!(
        !shelf
            .offered("git switch -⌶")
            .contains(&"--version".to_owned())
    );
}

/// Readings are alternatives whatever their order: a parent's options route to its
/// subcommands whichever reading of the parent declares them.
#[test]
fn readings_route_alike_in_any_order() {
    let info = r#"extern "cargo nextest" [(--help | --version)]"#;
    let main = r#"extern "cargo nextest" [--color: string@[auto never], ...rest: string@none]"#;
    for (first, second) in [(info, main), (main, info)] {
        let shelf = Shelf::of(&format!(
            "extern cargo [--verbose]\n{first}\n{second}\nextern \"cargo nextest run\" [--release]"
        ));
        assert_eq!(shelf.offered("cargo nextest --color never r⌶"), ["run"]);
        assert_eq!(
            shelf.offered("cargo nextest --color never run --r⌶"),
            ["--release"]
        );
    }
}

/// A list of words offers its words as written, those Nushell would read as `true`, `false`,
/// `null` or a number included.
#[test]
fn word_lists_offer_their_words_as_written() {
    let shelf = Shelf::of(
        "extern foo [--a: string@[true false null], --n: string@[1 2.5 'x y'], -I*: path]",
    );
    assert_eq!(shelf.offered("foo --a ⌶"), ["false", "null", "true"]);
    assert_eq!(shelf.offered("foo --n ⌶"), ["1", "2.5", "x y"]);
}

/// Selective `@global [-n --context]` inherits only the named options down the route tree;
/// a child option of the same spelling shadows the inherited global (Gaps 3 & H).
#[test]
fn selective_global_flags_inherit_and_shadow() {
    let shelf = Shelf::of(
        r#"
        @global [-n --context]
        extern kube [
            --namespace(-n): string@[default prod]
            --context: string@[c1 c2]
            --version
        ]
        extern "kube get" [--context: string@[child-ctx], target?: string@[pod svc]]
        "#,
    );
    assert_eq!(shelf.offered("kube get -n ⌶"), ["default", "prod"]);
    assert_eq!(shelf.offered("kube get --context ⌶"), ["child-ctx"]);
    let flags = shelf.offered("kube get -⌶");
    assert!(flags.contains(&"--namespace".to_owned()), "{flags:?}");
    assert!(flags.contains(&"--context".to_owned()), "{flags:?}");
    assert!(!flags.contains(&"--version".to_owned()), "{flags:?}");
}

/// Short-option clusters open flag-keyed sections on pass 1 (`pm -Syu ` opens `pm -S`; Gap 4).
#[test]
fn short_cluster_opens_flag_section() {
    let shelf = Shelf::of(
        r#"
        extern pm [(--sync(-S) | --query(-Q))]
        extern "pm -S" [--refresh(-y)*, --sysupgrade(-u)*, --needed, pkg?: string@[ripgrep fd]]
        extern "pm -Q" [--info(-i), --list(-l)]
        "#,
    );
    let flags = shelf.offered("pm -Syu -⌶");
    assert!(flags.contains(&"--needed".to_owned()), "{flags:?}");
    assert!(flags.contains(&"--refresh".to_owned()), "{flags:?}");
    assert!(!flags.contains(&"--info".to_owned()), "{flags:?}");
    assert!(!flags.contains(&"--query".to_owned()), "{flags:?}");
    assert_eq!(shelf.offered("pm -Syu ⌶"), ["fd", "ripgrep"]);
    // Mid-cluster at cursor (`pm -Sy⌶`) opens `"pm -S"` and offers valid cluster extensions.
    let cluster = shelf.offered("pm -Sy⌶");
    assert!(cluster.contains(&"-Syu".to_owned()), "{cluster:?}");
    assert!(cluster.contains(&"-Syy".to_owned()), "{cluster:?}");
    assert!(!cluster.contains(&"-SyQ".to_owned()), "{cluster:?}");
}

/// Unquoted `true`/`false`/`null` literals in `@[...]` parse and offer as words (Gaps 1 & N).
#[test]
fn unquoted_booleans_and_null_in_inline_word_list() {
    let shelf = Shelf::of("extern toggle [--mode: string@[true false null]]");
    assert_eq!(shelf.offered("toggle --mode ⌶"), ["false", "null", "true"]);
}

/// A `const` table inside a sequence acts as a closed set during Earley matching (Gap 5).
#[test]
fn const_table_hole_is_a_closed_set_in_sequence() {
    let shelf = Shelf::of(
        r#"
        const kinds = [[kind]; [pod] [svc]]
        type ref-id = [kind: string@$kinds.kind "/" name: string@[web api]]
        extern ctl [item: ref-id]
        "#,
    );
    assert_eq!(shelf.offered("ctl pod/⌶"), ["api", "web"]);
    assert!(shelf.offered("ctl unknown/⌶").is_empty());
}

/// A char-level named `type` used as a rest positional scans each word by characters and leaves
/// outer options active after rest words (Gaps 6 & G).
#[test]
fn char_level_named_type_rest_keeps_outer_flags() {
    let shelf = Shelf::of(
        r#"
        type node = [file: path ("::" target: string@[t1 t2])?]
        extern g [--flag, ...nodes: node]
        "#,
    );
    assert_eq!(shelf.offered("g a.py::⌶"), ["t1", "t2"]);
    assert_eq!(shelf.offered("g a.py::t1 --f⌶"), ["--flag"]);
}

/// Bare `-` queries flags inside a word-level rest `type` and preserves descriptions (Gap 7).
#[test]
fn bare_dash_offers_word_rest_flags_with_descriptions() {
    let shelf = Shelf::of(
        "
        type expr = [
            -name: glob # Match file name
            | -type: string@[f d] # Match file type
        ]
        extern myfind [...start: path, ...expr: expr]
        ",
    );
    let (ans, _) = shelf.answer("myfind . -⌶");
    let offers: Vec<(&str, Option<&str>)> = ans
        .offers()
        .map(|(_, o)| (o.value.as_str(), o.description.as_deref()))
        .collect();
    assert!(
        offers.contains(&("-name", Some("Match file name"))),
        "{offers:?}"
    );
    assert!(
        offers.contains(&("-type", Some("Match file type"))),
        "{offers:?}"
    );
}

/// Multi-level `@alias` resolves intermediate subcommand aliases and reaches nested children
/// (Gaps 9 & E).
#[test]
fn multi_level_alias_reaches_nested_children() {
    let shelf = Shelf::of(
        r#"
        extern j [--verbose]
        @alias [b]
        extern "j bookmark" []
        extern "j bookmark list" [--all]
        "#,
    );
    assert_eq!(shelf.offered("j b ⌶"), ["list"]);
    assert_eq!(shelf.offered("j b list --⌶"), ["--all"]);
}

/// `@requires [--a] [--b]` records a `MissingObligation(Requires, ..)` note when `--a` is given
/// without `--b` (Gap 11).
#[test]
fn requires_rule_reports_missing_obligation() {
    let shelf = Shelf::of(
        "
        @requires [--a] [--b]
        extern tool [--a, --b, --c]
        ",
    );
    let why = shelf.why("tool --a --⌶");
    assert!(
        why.iter()
            .any(|l| l.contains("pending=requires") && l.contains("--b")),
        "{why:?}"
    );
}

/// `@expand` on any reading of a command (not only the first) expands unknown subcommands (Gap C)
/// and offers expandable alias names at dispatch (Gap 8).
#[test]
fn expand_on_later_reading_and_at_dispatch() {
    let mut shelf = Shelf::of(
        r#"
        def aliases [] { [] }
        extern pod [(--help | --version)]
        @expand aliases
        extern pod [--remote]
        extern "pod run" [--rm]
        "#,
    );
    shelf.expansions.insert("ru".into(), vec!["run".into()]);
    assert_eq!(shelf.offered("pod ⌶"), ["ru", "run"]);
    assert_eq!(shelf.offered("pod ru --⌶"), ["--rm"]);
}

/// Child routes are not offered when a multi-word parent's flag expects its value (Gap F).
#[test]
fn child_routes_not_offered_at_parent_flag_value() {
    let shelf = Shelf::of(
        r#"
        extern zz []
        extern "zz top" [-e: string@[dev prod]]
        extern "zz top sub" [--only]
        "#,
    );
    assert_eq!(shelf.offered("zz top -e ⌶"), ["dev", "prod"]);
}

/// Typing the exact leading literal of a glued option (`cargo +`) offers its glued values (Gap J).
#[test]
fn glued_option_offers_values_at_bare_leader() {
    let shelf = Shelf::of(
        "
        def toolchains [] { [] }
        extern cargo [+<toolchain>: string@toolchains, --verbose(-v)]
        ",
    )
    .table("toolchains", &["value"], &[&["stable"], &["nightly"]]);
    assert_eq!(shelf.offered("cargo +⌶"), ["nightly", "stable"]);
}

/// A switch flag (`--human(-H)`) never binds a string provider parameter sharing the short letter
/// (`--host(-H): string`), while a value-taking short flag (`-L: string`) still binds (Gap L).
#[test]
fn switch_short_letter_does_not_bind_string_provider_param() {
    let shelf = Shelf::of(
        "
        def list-items [--host(-H): string] { [] }
        extern cli [--human(-H), item: string@list-items.item]
        ",
    )
    .table("list-items", &["item"], &[&["local-item"]])
    .table("list-items host=true", &["item"], &[&["wrong-item"]]);
    assert_eq!(shelf.offered("cli -H ⌶"), ["local-item"]);
}

/// Lead Req #4: `-exec` command bodies offer their placeholder `{}` (or explicit `--placeholder`)
/// alongside terminators, and a closing literal (`}`) after an already-complete closed hole value
/// is offered directly as the single candidate.
#[test]
fn placeholder_and_single_candidate_closing_literal_offers() {
    let shelf = Shelf::of(FIND);
    let exec_offers = shelf.offered("find . -exec rm ⌶");
    assert!(exec_offers.contains(&"{}".to_owned()), "{exec_offers:?}");
    assert!(exec_offers.contains(&";".to_owned()), "{exec_offers:?}");
    assert!(exec_offers.contains(&"+".to_owned()), "{exec_offers:?}");

    let custom = Shelf::of(
        r#"
        extern runner [-x: string@(command --until [";"] --placeholder "@@")]
        "#,
    );
    assert!(
        custom
            .offered("runner -x echo ⌶")
            .contains(&"@@".to_owned())
    );

    let tmux = Shelf::of(TMUX).table(
        "tmux-variables",
        &["value"],
        &[&["pane_id"], &["pane_current_command"]],
    );
    // `pane_id` is complete and no other variable extends it: `}` is offered alone.
    assert_eq!(tmux.offered("tmux neww -F #{pane_id⌶"), ["}"]);
    // `pane_c` is still being extended to `pane_current_command`: `}` is not offered yet.
    assert_eq!(
        tmux.offered("tmux neww -F #{pane_c⌶"),
        ["pane_current_command"]
    );
}

/// Lead Req #5: union-of-sources type aliases (`string@[...] | string@p1.col | string@p2.col`)
/// offer values from every branch and narrow provider tables by enclosing call joins.
#[test]
fn union_of_sources_narrows_by_enclosing_call_joins() {
    let shelf = Shelf::of(
        r#"
        def rex-windows [] { [] }
        def rex-blocks [] { [] }
        type rex-focus-target = string@[left right] | string@rex-windows.label | string@rex-blocks.label
        extern rex []
        extern "rex focus" [--session(-s): string, target: rex-focus-target]
        "#,
    )
    .table(
        "rex-windows",
        &["session", "label"],
        &[&["main", "win-main"], &["other", "win-other"]],
    )
    .table(
        "rex-blocks",
        &["session", "label"],
        &[&["main", "blk-main"], &["other", "blk-other"]],
    );
    assert_eq!(
        shelf.offered("rex focus --session main ⌶"),
        ["blk-main", "left", "right", "win-main"]
    );
}

/// Optional sequence-typed positional before a delegated command tail (`std/completions` `ssh`)
/// stays active on an empty or partially typed cursor word instead of skipping to the tail.
#[test]
fn optional_sequence_positional_before_tail_completes_when_empty_or_partial() {
    let shelf = Shelf::of(
        r#"
        def ssh-hosts [] { [] }
        type ssh-target = [(user: string "@")? host: string@ssh-hosts (":" port: int)?]
        extern myssh [
            destination?: ssh-target
            ...command: string@(remote destination)
        ]
        "#,
    )
    .table("ssh-hosts", &["value"], &[&["alpha"], &["beta"]]);
    assert_eq!(shelf.offered("myssh ⌶"), ["alpha", "beta"]);
    assert_eq!(shelf.offered("myssh bob@⌶"), ["alpha", "beta"]);
}

/// When the grammar allows a single follow-on literal after a free text hole (offering no hole
/// candidates of its own), offer that literal directly as the sole candidate; when another hole
/// branch still has real matching offers, do not spam the literal over them.
#[test]
fn single_literal_after_free_text_hole_is_offered_directly() {
    let kv = Shelf::of(
        r#"
        type kv = [key: string "=" val: string@[a b]]
        extern kvcmd [pair: kv]
        "#,
    );
    assert_eq!(kv.offered("kvcmd mykey⌶"), ["="]);
    assert_eq!(kv.offered("kvcmd mykey=⌶"), ["a", "b"]);

    let bracketed = Shelf::of(
        r#"
        type br = ["{" item: string@[foo] "}"]
        extern brcmd [arg: br]
        "#,
    );
    assert_eq!(bracketed.offered("brcmd ⌶"), ["{"]);
    assert_eq!(bracketed.offered("brcmd {foo⌶"), ["}"]);

    let ssh = Shelf::of(
        r#"
        def ssh-hosts [] { [] }
        type ssh-target = [(user: string "@")? host: string@ssh-hosts (":" port: int)?]
        extern myssh [destination: ssh-target]
        "#,
    )
    .table("ssh-hosts", &["value"], &[&["beta"]]);
    // Matching host `beta` is offered without spamming `@` over it.
    assert_eq!(ssh.offered("myssh b⌶"), ["beta"]);
    // When no host matches `nobody`, the grammar's continuations (`:` for port, `@` for host)
    // are both offered directly.
    assert_eq!(ssh.offered("myssh nobody⌶"), [":", "@"]);
}
