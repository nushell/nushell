//! Command lines highlighted through the externs and types that declare them: each piece of a
//! line, as `text:role`, and the brackets that pair.

use nu_completion::{
    Admission, Asked, Atom, Catalog, Provided, Role, Table, World,
    highlight::{BUDGET, Value},
    script::Quoting,
};
use nu_parser::parse;
use nu_protocol::{
    BuiltinTable, DeclId, ExternDecl, SyntaxShape, TypeAliasId,
    engine::{EngineState, StateWorkingSet},
};
use nu_utils::time::Instant;
use std::sync::Arc;

/// The externs of some source. Highlighting asks nothing of it but families and type aliases:
/// anything else would run a provider, or look at what one gave.
struct Shelf(EngineState);

impl Catalog for Shelf {
    fn family(&self, head: &str) -> Vec<Arc<ExternDecl>> {
        let working_set = StateWorkingSet::new(&self.0);
        working_set
            .extern_family(head.as_bytes())
            .into_iter()
            .filter_map(|(_, decl_id)| working_set.get_decl(decl_id).as_extern_arc())
            .collect()
    }
    fn resolve_type(&self, id: TypeAliasId) -> Option<(String, SyntaxShape)> {
        let working_set = StateWorkingSet::new(&self.0);
        let alias = working_set.get_type_alias(id);
        Some((alias.name.clone(), alias.shape.clone()))
    }
    fn type_sections(&self, id: TypeAliasId) -> Vec<Arc<ExternDecl>> {
        let working_set = StateWorkingSet::new(&self.0);
        working_set
            .type_sections(id)
            .into_iter()
            .filter_map(|decl_id| working_set.get_decl(decl_id).as_extern_arc())
            .collect()
    }
    fn world(&self, _: &str) -> Admission {
        panic!("highlighting looked up a world")
    }
    fn system(&self, table: BuiltinTable, _: &World) -> Option<Vec<(String, Option<String>)>> {
        panic!("highlighting asked the system for {table}")
    }
    fn provide_table(
        &self,
        decl_id: DeclId,
        _: &[(String, Vec<String>)],
        _: &Asked<'_>,
    ) -> Option<Provided> {
        panic!("highlighting ran the provider {}", decl_id.get())
    }
    fn expand(&self, provider: DeclId, _: &str) -> Option<Vec<String>> {
        panic!("highlighting ran the expanding provider {}", provider.get())
    }
    fn kept_table(&self, decl_id: DeclId, _: Option<&str>) -> Option<Arc<Table>> {
        panic!("highlighting read the rows {} gave", decl_id.get())
    }
}

impl Shelf {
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
        Self(engine_state)
    }

    /// The highlights of `line`, whose words are split at spaces outside single quotes.
    fn highlights(&self, line: &str) -> Option<nu_completion::Highlights> {
        let deadline = Instant::now() + BUDGET * 20;
        nu_completion::highlight(self, &atoms(line), deadline)
    }

    /// Each highlighted piece of `line` as `text:role`.
    fn pieces(&self, line: &str) -> Vec<String> {
        let highlights = self.highlights(line).expect("a declared command");
        (highlights.spans.iter())
            .map(|h| format!("{}:{}", &line[h.span.clone()], role(h.role)))
            .collect()
    }

    /// Each pair of brackets of `line`, as `open..close` positions.
    fn brackets(&self, line: &str) -> Vec<String> {
        let highlights = self.highlights(line).expect("a declared command");
        (highlights.brackets.iter())
            .map(|(open, close)| {
                format!(
                    "{}{open}..{}{close}",
                    &line[*open..=*open],
                    &line[*close..=*close]
                )
            })
            .collect()
    }
}

/// The words of `line`: a single-quoted word is read without its quotes.
fn atoms(line: &str) -> Vec<Atom<'_>> {
    let mut atoms = Vec::new();
    let mut at = 0;
    while at < line.len() {
        if line[at..].starts_with(' ') {
            at += 1;
            continue;
        }
        if line[at..].starts_with('\'') {
            let end = line[at + 1..].find('\'').map_or(line.len(), |i| at + 1 + i);
            let close = (end + 1).min(line.len());
            atoms.push(Atom {
                text: Some(&line[at + 1..end]),
                spread: false,
                span: at..close,
                inner: Some(at + 1..end),
                quoting: Quoting::Single,
            });
            at = close;
        } else {
            let end = line[at..].find(' ').map_or(line.len(), |i| at + i);
            atoms.push(Atom::bare(&line[at..end], at..end));
            at = end;
        }
    }
    atoms
}

fn role(role: Role) -> &'static str {
    match role {
        Role::Command => "cmd",
        Role::Subcommand => "sub",
        Role::Flag => "flag",
        Role::Keyword => "kw",
        Role::Operator => "op",
        Role::Value(Value::String) => "str",
        Role::Value(Value::Int) => "int",
        Role::Value(Value::Bool) => "bool",
        Role::Value(Value::Path) => "path",
        Role::Value(Value::Directory) => "dir",
    }
}

const FIND: &str = r#"
    type find-expr = [find-term (("-o" | "-a")? find-term)*]
    type find-term = ["!" find-term] | ["(" find-expr ")"] | [-name: glob] | [-type: string@[f d l]]
                   | [-newer: path] | [-exec: string@(command --until [";" "+"])] | [-print] | [-delete]
    extern find [...start: path, ...expr: find-expr]
    extern sudo [--user(-u): string, ...command: string@command]
"#;

#[test]
fn find_expressions_and_the_command_they_run() {
    let shelf = Shelf::of(FIND);
    let line = "find . ( ! -name *.tmp -o -type f ) -exec rm {} +";
    assert_eq!(
        shelf.pieces(line),
        [
            ".:path",
            "(:op",
            "!:op",
            "-name:flag",
            "*.tmp:path",
            "-o:kw",
            "-type:flag",
            "f:str",
            "):op",
            "-exec:flag",
            "rm:cmd",
            "+:op",
        ]
    );
    assert_eq!(shelf.brackets(line), ["(7..)34"]);
}

/// A command another runs is highlighted as its own call, however deep.
#[test]
fn nested_command_lines() {
    let shelf = Shelf::of(FIND);
    assert_eq!(
        shelf.pieces("sudo -u root find /tmp -type f -exec sudo rm {} ;"),
        [
            "-u:flag",
            "find:cmd",
            "/tmp:path",
            "-type:flag",
            "f:str",
            "-exec:flag",
            "sudo:cmd",
            "rm:cmd",
            ";:op",
        ]
    );
}

/// Inside quotes the pieces are the quoted text's, and the quotes are left alone.
#[test]
fn quoted_words_are_read_inside_their_quotes() {
    let shelf = Shelf::of(FIND);
    let line = "find . '(' -name '*.tmp' ')' -exec rm '{}' ';'";
    assert_eq!(
        shelf.pieces(line),
        [
            ".:path",
            "(:op",
            "-name:flag",
            "*.tmp:path",
            "):op",
            "-exec:flag",
            "rm:cmd",
            ";:op",
        ]
    );
    assert_eq!(shelf.brackets(line), ["(8..)26"]);
}

const TMUX: &str = r##"
    def tmux-variables [] { [] }
    type tmux-format = [(text | "#{" tmux-expr "}")*]
    type tmux-expr = string@tmux-variables
                   | ["#{" tmux-expr "}"]
                   | ["?" tmux-expr "," tmux-format "," tmux-format]
                   | [("==" | "!=") ":" tmux-expr "," tmux-expr]
    def tmux-panes [] { [] }
    type tmux-target = [session: string@tmux-panes.session (":" window: string@tmux-panes.window ("." pane: string@tmux-panes.pane)?)?]
    extern tmux [-L: string, ...commands: string@(command --until [";"] --repeat)]
    @alias [neww]
    extern "tmux new-window" [-d, -t: tmux-target, -F: tmux-format]
    extern "tmux split-window" [-h, -t: tmux-target]
"##;

/// Nested formats with their brackets paired, targets, and a list of commands.
#[test]
fn tmux_formats_targets_and_command_lists() {
    let shelf = Shelf::of(TMUX);
    let line =
        "tmux neww -F #{?#{==:#{pane_current_command},vim},a,b} -t work:2.1 ; split-window -h";
    assert_eq!(
        shelf.pieces(line),
        [
            "neww:sub",
            "-F:flag",
            "#{:op",
            "?:op",
            "#{:op",
            "==:op",
            "::op",
            "#{:op",
            "pane_current_command:str",
            "}:op",
            ",:op",
            "vim:str",
            "}:op",
            ",:op",
            ",:op",
            "}:op",
            "-t:flag",
            "work:str",
            "::op",
            "2:str",
            ".:op",
            "1:str",
            ";:op",
            "split-window:sub",
            "-h:flag",
        ]
    );
    assert_eq!(shelf.brackets(line), ["{14..}53", "{17..}48", "{22..}43"]);
}

/// A word being typed is highlighted as far as it reads; a bracket not closed yet pairs with
/// nothing.
#[test]
fn unfinished_words_are_highlighted_as_far_as_they_read() {
    let shelf = Shelf::of(TMUX);
    let line = "tmux neww -F #{?#{==:#{pane_cur";
    assert_eq!(
        shelf.pieces(line),
        [
            "neww:sub",
            "-F:flag",
            "#{:op",
            "?:op",
            "#{:op",
            "==:op",
            "::op",
            "#{:op",
            "pane_cur:str",
        ]
    );
    assert!(shelf.brackets(line).is_empty());
    let shelf = Shelf::of(FIND);
    assert_eq!(
        shelf.pieces("find . ( -name x -o"),
        [".:path", "(:op", "-name:flag", "x:path", "-o:kw"]
    );
    assert_eq!(shelf.pieces("find . -exec"), [".:path", "-exec:flag"]);
    assert_eq!(shelf.pieces("find"), Vec::<String>::new());
}

/// A pathological word gives up at the deadline (the call left as it was) or at the chart's
/// limit (the word left unpainted), whichever comes first.
#[test]
fn a_pathological_word_stays_under_the_budget() {
    let shelf = Shelf::of(TMUX);
    let line = format!("tmux neww -F {}", "#{?".repeat(1000));
    let word = line.find("#{?").expect("the word");
    let start = Instant::now();
    let highlights = nu_completion::highlight(&shelf, &atoms(&line), start + BUDGET);
    let took = start.elapsed();
    if let Some(highlights) = highlights {
        assert!(
            highlights.spans.iter().all(|piece| piece.span.end <= word),
            "{highlights:?}"
        );
    }
    // Generous for a debug build on a busy machine; a parse that does not give up takes seconds.
    assert!(took < BUDGET * 10, "took {took:?}");
}

#[test]
fn ssh_user_host_and_port() {
    let shelf = Shelf::of(
        r#"
        def ssh-hosts [] { [] }
        type ssh-target = [(user: string@ssh-hosts.user "@")? host: string@ssh-hosts.host (":" port: int)?]
        extern ssh [destination: ssh-target, -p: int, -o*: record<Compression: bool, IdentityFile: path>, ...command: string@(remote destination)]
        "#,
    );
    assert_eq!(
        shelf.pieces("ssh -o IdentityFile=~/.ssh/id bob@host:22 uptime"),
        [
            "-o:flag",
            "IdentityFile=:kw",
            "~/.ssh/id:path",
            "bob:str",
            "@:op",
            "host:str",
            "::op",
            "22:int",
            "uptime:cmd",
        ]
    );
}

#[test]
fn linker_options_glued_to_a_compiler_flag() {
    let shelf = Shelf::of(
        r#"
        extern ld [-rpath: path, -L*: directory, ...objects: path]
        extern gcc ["-Wl,<args>": list<ld>, -o: path, "-std=<std>": string@[c11 c17], ...files: path]
        "#,
    );
    assert_eq!(
        shelf.pieces("gcc -Wl,-rpath,/x -std=c17 -o out main.c"),
        [
            "-Wl,:flag",
            "-rpath:flag",
            ",:op",
            "/x:path",
            "-std=:flag",
            "c17:str",
            "-o:flag",
            "out:path",
            "main.c:path",
        ]
    );
}

#[test]
fn kubectl_kind_and_name() {
    let shelf = Shelf::of(
        r#"
        def kube-resources [--namespace: string] { [] }
        type kube-ref = [kind: string@kube-resources.kind "/" name: string@kube-resources.name]
        extern kubectl [--namespace(-n): string@[default kube-system]]
        extern "kubectl get" [resource: kube-ref]
        "#,
    );
    assert_eq!(
        shelf.pieces("kubectl -n kube-system get pod/web"),
        [
            "-n:flag",
            "kube-system:str",
            "get:sub",
            "pod:str",
            "/:op",
            "web:str",
        ]
    );
}

#[test]
fn ffmpeg_streams_and_filter_graphs() {
    let shelf = Shelf::of(
        r#"
        def ff-codecs []: nothing -> table<ext: string, stream: string, codec: string> { [] }
        type ff-filter = [("[" link: string "]")* filter: string ("=" text)? ("[" link: string "]")*]
        type ff-output = [
          ("-c:<stream: string@[v a s d]>": string@ff-codecs.codec | -filter_complex: ff-filter)*
          out: [text "." ext: string@ff-codecs.ext]
        ]
        extern ffmpeg [-i*: path, -y, ...outputs: ff-output]
        "#,
    );
    let line = "ffmpeg -i in.mkv -c:v libx264 -filter_complex '[0:v]scale=640:-1[small]' out.mp4";
    assert_eq!(
        shelf.pieces(line),
        [
            "-i:flag",
            "in.mkv:path",
            "-c::flag",
            "v:str",
            "libx264:str",
            "-filter_complex:flag",
            "[:op",
            "0:v:str",
            "]:op",
            "scale:str",
            "=:op",
            "[:op",
            "small:str",
            "]:op",
            ".:op",
            "mp4:str",
        ]
    );
    assert_eq!(shelf.brackets(line), ["[47..]51", "[64..]70"]);
}

#[test]
fn dd_operands_and_git_ranges() {
    let shelf = Shelf::of(
        r#"
        extern dd [...ops: record<if: path, of: path, bs: string@[512 1K 4M]>]
        def git-refs [] { [] }
        def git-aliases [word: string] { [] }
        @expand git-aliases
        extern git [-C: directory]
        extern "git log" [--oneline, ...revs: [from: string@git-refs.name (".." to: string@git-refs.name)?]]
        "#,
    );
    assert_eq!(
        shelf.pieces("dd if=a of=b bs=4M"),
        ["if=:kw", "a:path", "of=:kw", "b:path", "bs=:kw", "4M:str"]
    );
    // An unknown subcommand would run the expanding provider: it is left alone.
    assert_eq!(
        shelf.pieces("git -C repo log --oneline main..feature"),
        [
            "-C:flag",
            "repo:dir",
            "log:sub",
            "--oneline:flag",
            "main:str",
            "..:op",
            "feature:str",
        ]
    );
    assert!(shelf.pieces("git lg main").is_empty());
}
