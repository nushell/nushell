# Completion languages: a grammar at every cursor

**Proposed design, not current Nushell syntax.** The first release should replace neither the Nushell parser nor the execution of any external command. Its job is to model what can be written at a cursor, down to the fields inside an argument. An external spec is editor metadata, not an `extern` declaration and not an execution wrapper.

The [conformance contract](completion-language-contracts.md) defines ownership, edit lifting and budgets. The [authoring examples](completion-language-examples.md) give copyable proposed specs, fixtures and a vendor-sized import gate.

For existing signatures start with an [`@complete` delta](completion-authoring.md). For project-defined command vocabularies, ordered changes, scope and session boundaries, see the [structural model](completion-structure.md).

The [completion-as-values design](completion-values.md) tests a more Nushell-native authoring layer: build domain plans with ordinary Nu pipelines, preview them as records, and keep grammar ownership and edit validation in the engine. It preserves the one-line registration while exploring a different unit of reuse.

## 1. What the branches are telling us

- `nu-scripts-rethink` at `7ee467c` contains a 14-commit, 92-file delta from `9d8c2bc`; its working tree also has separate changes. SSH, SCP and rsync share data gathering in `ssh/ssh-hosts.nu`, but syntax is still split across completers. `ssh/ssh-completions.nu` has `forward-fields`, `read-flag`, `line-words`, `command-position` and `remote-command`. These compensate for lost structure, not inherently difficult data acquisition. The uncommitted SSH-family diff largely improves examples and `@example --for` attribution; it does not remove that parsing burden. The `rsync-free` family of empty completers says “this position belongs to rsync, not the local filesystem”; that must be first-class. Git/Nix/virsh are the scale tests, not just more SSH edge cases.
- Two concrete scale baselines: the pinned virsh script has 230 `export extern` declarations, and local JJ 0.46.0 emits 3,765 lines from `jj util completion nushell`. Those are counts of existing artifacts, not normalized import coverage. A pinned static converter for the signature-only portion of JJ's artifact makes a fast first trial; a real vendor inventory is still required for the full generated bucket. Never source generated Nu just to extract its declarations into inert metadata.
- [`ssh_scripts.rs`](../crates/nu-cli/tests/completions/ssh_scripts.rs) already specifies hosts and descriptions, partial jump lists, option keywords, both quoted and unquoted remote tails, stable suffix spans, no local-file fallback in remote positions, provider status, and cache reuse. It is an ignored external-checkout suite with a fake SSH executable, not evidence that arbitrary remote parsing is solved. Keep it for the trusted legacy adapter and add a vendored, deterministic contract suite so default CI exercises the new path without SSH.
- On `rethink/completion`, `custom_completions/input.rs` reconstructs parts of `place` from flattened expressions. `plan/completion` HEAD (`b2deb0ffc`) has a parser-probe architecture; the *working greenfield checkout* has moved again to `Wants`/`Site` in `crates/nu-parser/src/wants.rs`, AST `path_at`/`Role`, and a shared `NuHost` in `crates/nu-cli/src/completions/host.rs`. The local tag `snapshots/pre-rebuild-20261112` also includes `wants.rs`. `Readings` uses original and synthetically finished text; `as_written` is a useful starting point for boundary conversion but is not a general edit inverse. Integrate at that AST boundary, not by resurrecting the probe or making providers parse `$buffer`. The ref named `greenfield/completion` itself points elsewhere.

## 2. Authoring ladder

**One line.** Starting at the shallow end does not require a grammar, a provider or a helper `def`:

```nu
export complete [bat] [...files: path --language(-l): words [rust python nu]]
```

The bracket form deliberately looks like a Nu signature. Positions are named captures. Flags use the existing alias spelling, display text comes from description comments, `path` is a built-in value domain, `text` owns the slot with no candidates, `words [...]` is an inline enum, and `...` repeats a positional. With no spec or when a slot explicitly says `fallback`, legacy resolution applies. Omission of a flag from an open spec is not a claim that the flag is invalid. Export/import uses module scope; an installed but unimported module has no authority to attach behavior. `complete` in this declaration position is proposed syntax, not the `commandline complete` runtime API.

**A normal CLI.** Subcommands, option groups, and modes are semantic structure rather than shell predicates. Illustrative subset (not a full `git switch` spec):

```nu
export complete [git switch] [
  branch?: from git.branches
  --create(-c): text
  --detach(-d)
  --track(-t)
  --no-track
] where {
  at-most-one [--create --detach]
  overrides [--track --no-track]       # retain both spellings; last occurrence has the effect
}

export complete [git restore] [
  ...paths: path
  --source(-s): from git.revisions
  --staged(-S)
  --worktree(-W)
]
```

`[git switch]` binds external command `git` then a literal dispatch edge `switch`, not an executable with a space in its filename, and not the native declaration whose name happens to be `git switch`. `["git switch"]` would mean one executable name. A committed dispatch edge selects a branch. A partial selector doesn't. A root's inherited flags and routing policy belong to that root and are explicitly exposed to its children; one spelling can resolve to different canonical IDs in different scopes. Default external policies (accepted attachment forms, clusters, `--`, option intermixing, unknown flags) must be named/versioned dialects, not inferred from `extern`. Child selection can start from these sugar declarations; intermediate fixed argv selectors, default positionals, and custom dispatch use the structural tier.

**A generated CLI with hand-written judgment.** Don't hand-port virsh's option matrix or kubectl's help output. Import normalized **data** from upstream, then attach type-checked patches by semantic key, never by line number. The importer is an offline tool, not shell code run at login or on Tab:

```nu
export complete [jj] from "./generated/jj.completion.nuon" with {
  [log --revision]: jj.revset
  [diff --from]: jj.revset
  [diff --to]: jj.revset
}
```

The first patch operation replaces a value domain by route plus canonical slot key. Missing or ambiguous keys fail a refresh, producing source plus overlay locations. Compile order: declared parent, generated base, packaged patches, one explicitly selected user overlay; no accidental concatenation of constraints or duplicate attachments from import order. `completion inspect jj diff` prints the effective declaration and origins; `completion diff old new` shows semantic edits, including removed keys and changed value shapes. A generator can preserve literal flags, attrs, examples and group identities and report opaque constructs it cannot import rather than inventing semantics.

### Presence, exclusion, and recovery

| Form | Meaning |
|---|---|
| `at-most-one [A B C]` | Real mutual exclusion, no obligation to choose. Synonymous spellings are one identity. |
| `exactly-one [A B C]` | Also an end-of-input obligation. Missing members are encouraged during typing, not prematurely demanded. |
| `requires A B` | A implies B; presence of A can promote B, not forbid adding A before B. |
| `excludes A B` | Two-way invalid combination; shorthand for a two-member `at-most-one`. |
| `overrides [A B]` | Legal co-occurrence, last occurrence wins across the group. Distinct from filtering already-used nonrepeatable flags. |
| `terminal A` | A has a dedicated terminal form (e.g. a truly standalone version mode). Not every `--help`/`--version` is standalone. |

Groups can refer to flags, named positionals, or named structural/dispatch branches. For a command whose modes are `query` subcommand **or** `--list`, declare `at-most-one [command.query --list]`; if `query` is already committed, `--list` is unavailable even when inserted before it. Do not misuse presence for a positional whose *value* matters; a finite predicate such as `when format.is(json) { ... }` depends on a typed capture and never evaluates a Nu expression from the command line.

Type constraints over each surviving structural interpretation, using present/absent/unknown (including unknown values from variables, ambiguous parses, incomplete options and opaque splices). Proven contradiction is hard only in branches where it is proven. Unknown never grants permission to run a provider. Each candidate is checked in its **own post-edit branch** against the right-hand text, not by joining all flag sets or trusting the prefix. In `tool ⌶ --json`, don't offer `--yaml` if proven exclusive; in `tool --ya⌶ --json`, replacing the active token may remove a fact, so remove the edited occurrence before reasoning. Where the input is already broken, don't hide every unrelated suggestion: compare violation identities on equivalent branches, don't add a new violation, rank genuine repairs above non-worsening edits, and keep repair edits explicit. The editor never silently removes a conflicting flag. No global SAT solver for v1; lower presence groups to indexed occurrence checks within a bounded frontier.

## 3. Structural tier: syntax, captures, attachments

Three separable artifacts: a lossless structure grammar, a semantic model for occurrences and scoped facts, and an attachment to a source range. Default candidates come from literal terminals and typed value domains in viable parses. Queries add documentation, attach a provider, or select a region; they don't declare which strings the command accepts. For a tiny grammar only the first artifact is visible.

```nu
syntax openssh.destination over chars {
  root = uri | login
  login = (user: ssh-user "@")? host: ssh-host
  uri = "ssh://" (user: ssh-user "@")? host: uri-host (":" port: port-number)?
}

syntax openssh.jump over chars {
  root = hop ("," hop)*
  hop = (user: ssh-user "@")? host: jump-host (":" port: port-number)?
}

syntax openssh.option over chars {
  root = keyword: config-key separator value: keyed openssh.option-values by keyword
  separator = "=" | blanks
}

export complete [ssh] [
  -4
  -6
  -F: path
  -i: path
  -J: openssh.jump
  -o...: openssh.option
  -O: openssh.control-command
  -W: openssh.stdio-address
  -L: openssh.local-forward
  -R: openssh.remote-forward
  -D: openssh.dynamic-forward
  destination?: openssh.destination
  ...command: ssh-tail(destination, "./ssh-index.nuon")
] where {
  overrides [-4 -6]
  excludes -O -W
}
```

This is a teaching slice; `ssh-user`, `jump-host`, `uri-host` and the forwarding grammars are reusable domains, not built-in keywords. `keyed TABLE by CAPTURE` is a finite typed dispatch from normalized key to a domain; the OpenSSH option table is case-insensitive for keys, and unknown keys leave the value opaque, not a path. EBNF notation: `|` is unordered choice; juxtaposition is sequence; parentheses group; `? * +` are postfix; `name: atom` captures one atom (group it to capture a sequence), and string literals are literal. `over argv` consumes whole argv-shaped words; `over chars` consumes decoded text. Tokens in such rules have lexical priority only when specified in the language adapter (e.g. bracketed IPv6), never from presentation ranking. Named grammar nodes and captures, not parser-state numbers, are the stable query API. Capture references are scoped by occurrence; optional absence and repeated captures are typed `option` and `list`, not accidental last-write-wins. The typed `ssh-tail` adapter owns projection and profile selection; the declaration binds it to `command` and never specifies spans. The index is local data, not a credential or a grant.

The `...` suffix on an option permits repeat offers; it does not imply `overrides` or that repeating forever is allowed. OpenSSH [client source](https://github.com/openssh/openssh-portable/blob/master/ssh.c) makes `-4/-6` legal and last-wins, but rejects combining `-O/-W` in either order. It also restarts option parsing immediately after the destination when options haven't been terminated, and joins the resulting command argv with literal spaces. `ssh-tail` consumes those normalized operands, **not** “every word after the host.” The full spec needs a different domain for `-s` (subsystem) and no shell injection for a terminal query or when the session form doesn't run a command. Test version skew rather than copying contradictory conventions across SSH, SCP and rsync.

Lower the signature to a stateful argv router (command path, option scopes, option attachment, multiplicity, positional state), not a factorial enumeration of flag orders. Rule-based regions use a bounded predictive machine over regular productions; add deterministic recursion for nested delimiters/precedence or an adapter for existing parsers. A v1 compiler can reject left-recursive, nullable repeated, or ambiguous unbounded rules with a targeted error. Start with nullable/FIRST, memoized residuals (`Dₐ(G)` is what remains after reading `a`) and a small per-site frontier. Add generalized parsing only where a real corpus warrants it. Don't use a PEG's single successful recognition path as a completion oracle: ordered choice can discard still-viable alternatives at a hole. Prefer one explicit native adapter to a universal imperative lexer syntax.

Query API, after the grammar is stable: `decorate openssh.option/keyword { description from openssh.option-docs }`, with capture type checking and locality. The author learns **only** the bracket form for everyday commands. Queries are the Tree-sitter influence; they are not required intermediaries between a known type and a completion.

## 4. One AST site, a stack of languages

```text
full editor snapshot + cursor
  → greenfield Readings / path_at / Wants (borrowed Nu AST; preserve original)
  → CallFrame: identity, signatures, lexer provenance, AST roles, known literals
  → argv router: command path, option events, normalized captures, holes
  → zero or more LanguageFrames: view + projection + world + language cursor
  → expected symbols × typed facts → candidate intents (initially synchronous)
  → authorized providers (async, optional) → more intents
  → validate child + enclosing edits → rank → snapshot-bound REPL / LSP edit
```

Do not flatten syntax and then guess what the tokens meant. A `CallFrame` comes from `Wants::Head/Arg/Flag/FlagValue/External` and the actual `Call`/external expression; its split of option name/value uses parse and lexical spans, not provider heuristics. Other AST wants (member, operand, closure, record, type name) keep their greenfield paths and semantic data. The full suffix belongs to the call only until its AST boundary, not across an outer pipe. For an incomplete synthetic reading retain a map of copied bytes and inserted virtual holes/closers back to the original site; do not use synthetic spans directly for edits. Adapters for token shapes not preserved by the semantic AST can borrow a lexer token tape, without parsing the whole Nushell command again. Building the tape is not rewriting Nushell to a green tree.

Use greenfield `completions/typing.rs` as an independent fact source: `Wants` locates the operand, but `Typing` can infer its input type from the pipeline and the closure boundary. Feed an explicit `unknown/inferred/declared` fact with its provenance to the same query engine. This lets a native where-clause suggest actual field names and explain a comparison type without executing the pipeline. It also gives IDE features one answer to “what am I editing?” Signature help reads active slot and group obligations; highlighting uses the frame's token roles; LSP gets the same edit as the REPL. No per-client reconstruction of CLI shape.

### Projection is an edit lens, not an offset

Each frame carries a decoded byte view, runs of copied/decoded/opaque/synthetic ranges, cursor affinity at a boundary, and a contextual encoder. Projection inverse is **partial**: a replacement wholly inside one editable region may lift to one root edit; an insertion into a synthetic separator, splice, alias literal or unmappable boundary is denied or becomes a separately offered explicit whole-region rewrite. Do not fill in guessed text on the user's behalf. Canaries: multibyte `é`, a backslash escape that maps two input bytes to one, an open outer quote, and joined argv around an unknown `$var`. REPL uses UTF-8 byte ranges; the LSP adapter converts to negotiated position encoding only at its boundary. Providers receive typed values and return logical candidate text, never buffer offsets or raw LSP edits.

For `ssh web 'cat my⌶ --number'`, POSIX receives `cat my --number`; an inner path candidate `my notes.txt` renders as `my\ notes.txt`, and the outer Nu encoder preserves the user's single-quoted argument and the suffix. The cursor moves to the end of the inner edit, not the end of the outer argument. For `ssh web cat my⌶`, OpenSSH joins the argv tail with spaces; a literal space in the real remote word needs a POSIX escape *and* a Nu representation which preserves that escape through argv assembly. End-to-end tests assert actual decoded argv and the SSH-assembled payload, not a display string. An unquoted `|` creating a Nu pipeline is never pulled into the SSH child. Opaque runtime interpolation stays opaque unless syntax independently proves the inner site; introspection never executes `$()` or user expressions. A remote user's shell is not guaranteed POSIX; `shell.posix` is a scoped profile selected/configured per world, with opaque tail as the safe fallback when the shell is unknown. The POSIX example uses an explicitly configured POSIX profile.

Candidate validation re-parses the edited region against the full suffix and checks enclosing structure. For budget use structural dedup, cached prefix/suffix in the local parser, and a fixed upper bound on high-ranked reparses. Drop unvalidated edits when exhausted, not the authoritative no-fallback marker. A “viable” suggestion may leave an unfinished construct but must not create a new provable incompatibility or change outer ownership (unless the edit explicitly changes grammar, e.g. accepting a dispatch word). Only a fresh snapshot can accept a candidate. Auto-hints require a single stable, locally available, text-preserving edit with no intentional structural rewrite; repairs and skeletons are visibly separate actions.

### Effects, authority and scheduling

Syntax is inert. A candidate source is a typed data request via the host, with input fields, bounded result shape, a provenance label and explicit effect policy. Ordinary package grammar data cannot run arbitrary scripts. Trusted legacy completers keep their separate pre-existing policy; `@non-destructive` is descriptive metadata, not a security boundary. Network providers are off by default, never triggered by ghost text/status/LSP, explicitly enabled by the user for a particular provider/world, and absent authorization is not a cue to use local paths. No operations to a host inferred merely from a prefix, untrusted config, shell string or provider result. A remote deployment can start with an offline index; live provider support is a separate security-reviewed adapter, not an implementation prerequisite. No remote shell construction from the text being typed. No raw SSH flags or config are forwarded as authority; batch mode is not sandboxing, and effective configuration can run helpers. Cache in-flight and completed immutable data by provider/version, policy identity, semantic world and declared arguments (e.g. directory, not leaf prefix); fingerprint relevant config and versions, invalidate authorization changes, and never share remote results with local worlds or across principals. Distinguish owned-empty, denied, unavailable, opaque and unowned; only unowned/explicit fallback invokes the fallback chain. `NuHost` ownership and cancellation are useful integration points, not proof of concurrent scheduling or nonblocking evaluation; first return pure grammar results and then publish revision-tagged data, with queue limits, deadlines and stale-result discard.

## 5. The adversarial specimen deck

`⌶` marks the cursor. Examples are proposed acceptance fixtures, not assertions about today's implementation.

| Specimen | Breaking input / expectation |
|---|---|
| Tiny `bat` | `bat --language=py⌶ file`: don't replace the flag or the next filename; no filenames as language values. |
| Conflicts / commands | `demo ⌶ query` rejects inserting the conflicting `--list` but still offers unconflicted global options; `demo --j⌶ --yaml` treats `--j` as replaceable, not committed. |
| OpenSSH | `ssh -J 'build,ada@[2001:db8::4]:22,ed⌶' host` edits only the last hop; `ssh -o 'ControlMaster=au⌶' web` selects a value domain, not a path. Forwarding needs choice between TCP/IPv6 and Unix-domain endpoints with different slot domains for `-L`, `-R`, `-D`; don't count colons outside the grammar. |
| SCP and rsync | `scp '[2001:db8::1]:do⌶' ./` is a remote path, `scp ./notes:old⌶ ./` a local path. `rsync -e 'ssh -p 2222' host:do⌶ ./` separates the carrier-argv language from the endpoint syntax; rsync daemon `host::module` and `rsync://...` are not SSH worlds. |
| GNU `find` | `find . '(' -name '*.nu' -o -type ⌶ ')' -print`: quoted metacharacters are argv terminals; offer type values, preserve right parenthesis. `find . -exec printf '%s\n' '{}' ⌶`: nested argv until `';'` or the valid `{}`/`+` termination form; do not confuse a Nu semicolon or pipe with the find terminator. |
| FFmpeg | `ffmpeg -i in.mp4 -filter_complex '[0:v]scale=640:-2[sm];[sm]forma⌶[out]' -map '[out]' out.mp4`: recurse into graph, filter and argument mini-languages, use filter-specific parameter schemas; link label definitions and uses; don't infer a global option bag for per-file options. |
| Git / JJ / Nix | `git log 'main..feat⌶' -- src` distinguishes ref fragment from the path namespace, `jj log -r 'ancestors(main & boo⌶)'` expects a revset operand, `nix build './lib#packages.aarch64-darwin.hello⌶'` splits flake ref from attr path and can yield offline candidates. No evaluation just to discover completions. |
| Scale and nested worlds | Large generated virsh model with a 10-line patch; a POSIX argv wrapper forwarding `kubectl exec … -- …` needs explicit execution-world change, not local command or pod discovery implicitly. Compose only the frames proven by surrounding syntax; cap depth. |
| Three grammars, two machine scopes, one edit | `ssh render 'ffmpeg -i in.mov -filter_complex "[0:v]scale=640:-2[small];[small]forma⌶[out]" -map "[out]" out.mov'` walks Nu → SSH tail → remote POSIX argv → remote FFmpeg options → graph. `format` is a grammar candidate if the remote FFmpeg profile supports it; a local FFmpeg executable is irrelevant. A graph-label edit must lift through both sets of quoting and leave `-map` and the local AST untouched. An unknown profile can still own the slot without inventing remote capabilities. |

Two sketches for the hardest structural portions, not complete vendor grammars:

```nu
syntax gnu-find.expr over argv {
  root = disj
  disj = conj (("-o" | "-or") conj)*
  conj = unary (("-a" | "-and")? unary)*
  unary = "!" unary | "(" disj ")" | primary
  primary = "-name" pattern: glob-text | "-type" type: words [f d l]
          | "-exec" body: until gnu-find.exec-end
}
```

`until` is a bounded delimiter adapter that owns a foreign region; `gnu-find.exec-end` handles the real `+` guard. Attach argv command completion to `body` in the same world without reinterpreting the argv as a POSIX script. A separate prefix adapter determines when paths give way to the find expression. For FFmpeg, use file-scoped option groups in its argv adapter, reusable graph syntax for each graph value, and a graph binder that indexes labels by graph identity; a selector in `-map` can query that index without launching the command. Don't put either vendor's rules in Nushell core once the adapter boundary is demonstrated.

For that graph binder, borrow the distinction between recognition and name resolution from [scope graphs](https://eelcovisser.org/publications/2015/NeronTVW15.pdf): a capture declares or references a label in an explicit scope, and a typed edge defines which scopes can be consulted. A `-map` view looks through its graph-reference edge, not through every label in the command buffer. This is a later generic binder interface, not a commitment to a general scope-graph solver in v1. It earns its complexity only after a second use, e.g. named `jq` function parameters or labels in a separate graph mode. Keep lexical scopes and data/permission worlds distinct even if they appear together in the same view.

## 6. Going beyond externals, without confusing identities

- **Native:** extend the existing `Signature`/`Param` completion metadata using identical IR. `export def ...` remains the authority on the signature; an attachment annotates existing `Slot`s bound by `DeclId` in the current overlay and cannot lie about arity or invocation. First add hints/diagnostics only; if users want actual checked exclusive groups for native declarations, add explicit signature-level semantics under a separate change, never silently tighten a `def` because a completion module was imported. Native structured input can synthesize typed record/closure skeletons and parameter labels using AST role plus pipeline types, without evaluating pipeline data. A value domain on a native record field means a type/shape attachment, not projection through an argv string.
- **Aliases and short commands:** `alias gs = git switch` resolves through the existing expansion; fixed prefix facts bind canonical slots; only user-origin spans edit. A short external executable with the same spelling is separate (`^gs`); lexical abbreviations already supported by Nushell are editor expansions, not runtime aliases. A future inline expansion can be a structured, explicitly accepted edit with cursor anchor and no execution. Neither contributes writable spans to a child frame until expansion actually appears in the user's buffer. Keep command-id resolution, text expansion and argv dispatch separate, even if all three can feel like shortcuts.
- **Bigger primitives worth prototyping:** a `completion site` debugger usable in Nu tests; a typed AST pattern/attachment API that returns evidence, not just a `list<string>`; and a parsed edit object with distinct surface text, logical value, display text and provenance. These are reusable for completion, highlighting, signature help, inline explanation, and structured fix-its. They are not a reason to fork the evaluator or introduce a new general-purpose metaprogramming language.

## 7. Sources and choices

- [Tree-sitter query syntax](https://tree-sitter.github.io/tree-sitter/using-parsers/queries/1-syntax.html) and [language injections](https://tree-sitter.github.io/tree-sitter/3-syntax-highlighting.html): named roles, syntax queries, embedded ranges; adopt those ideas, not the JavaScript grammar generator or runtime as the authoring requirement. Included buffer ranges are insufficient for decoded SSH payloads.
- [CodeMirror completion](https://codemirror.net/examples/autocompletion/), [mixed-language parsing](https://codemirror.net/examples/mixed-language/), and [Lezer system guide](https://lezer.codemirror.net/docs/guide/): context-sensitive sources, mounted trees/overlays, range-limited reuse and bounded recovery. An autocomplete source's `validFor` is a performance contract, not permission to reuse stale semantic data. Lezer's JS toolchain is a comparison point, not a Rust dependency.
- [Janet PEG](https://janet-lang.org/docs/peg.html): declarative combinators, named rules, composable captures; borrow the ability to package rules as data and to inline small rules, not ordered choice as cursor semantics or general-purpose evaluation in registrations. A private Nushell branch, if located, needs a separate compatibility pass before claiming any reuse.
- [Parsing with derivatives](https://matt.might.net/papers/might2011derivatives.pdf): residual grammar as expectation model; bound states and measure, not a promise that arbitrary CFGs are cheap. [Menhir incremental API and inspection](https://gallium.inria.fr/~fpottier/menhir/manual.html): `acceptable` and parser checkpoints are useful models for filling a hole; distinguish tolerant editor parsing from strict recognition.
- [Fish `complete`](https://fishshell.com/docs/current/cmds/complete.html), [zsh `_arguments`](https://zsh.sourceforge.io/Doc/Release/Completion-System.html), [clap `ArgGroup`](https://docs.rs/clap/latest/clap/struct.ArgGroup.html), [Usage spec](https://usage.jdx.dev/), [Carapace spec](https://carapace-sh.github.io/carapace-spec/): keep fish's low ceremony and explicit file fallback; beat `-n` shell predicates by modeling structure. `_arguments` proves exclusion and delegation have mature precedent. Clap group cardinality belongs in IR without coupling to Rust invocation. Interchange formats are import sources; their least common denominator is not the native grammar.
- [complgen architecture](https://github.com/adaszko/complgen/blob/master/ARCHITECTURE.md) is the closest direct prior art: man-page-like grammar → regular expression → minimized DFA → shell-specific completion script. Benchmark the regular grammar subset and subword authoring against it before inventing more grammar syntax. A minimized recognizer state alone is not an edit witness: do not merge states if the capture, route, world, or inverse projection differs. Prefer an in-process engine with typed AST evidence and no arbitrary shell-command substitutions. Decisions to retain or reject a shortcut should come from author tasks that compare equivalent specs, not just implementation preferences.

## 8. Implementation and release gates

**First experiment: one compiler and one edit validator, below the REPL.** Use two pinned virsh routes that share a value-flag spelling. Compile them both from handwritten declarations and from static NUON, then patch just one route to use a tiny decoded-text grammar. Assert equal IR apart from origins, one-route patching, and atomic refresh failure when that slot changes arity. Feed a quoted delimiter edit through the same validator used for an argv `find -exec` child ending at `';' -print | lines` and for the `publish` native record field reached through an alias. Require the same `registration → bound occurrence → domain → validated edit` path for all three, no per-fixture offsets, and the actual Nu parser in the harness. Start with decoded argument and contiguous argv-slice projections; SSH's noncontiguous argv join and remote-world selection are the next experiment, not something this slice proves. A pass gives us enough confidence to tackle the full vendor refresh without first baking the syntax into the REPL.

1. **Prove the boundary first.** Add a differential AST-site adapter over the greenfield `Site`/`Wants`, full suffix and origin-aware span tests, with traces for alias/cluster/unknown/quote. No user-facing grammar yet. Record baseline latency and legacy decisions using vendored inputs.
2. **Make tiny and medium wins boring.** Compile `export complete` at module load to versioned data with spans. Implement argv router, named slots, explicit fallback and presence constraints; adapt legacy `extern` signatures without altering execution. Ship static `bat` and a small Git subtree with fixtures. Implement data import/export before claiming large-tool ergonomics.
3. **Prove one nontrivial composition.** Add reversible projections and `<key,value>`, jump-list and remote-tail fixtures for SSH/SCP/rsync. Local-only data and fake remote index first. Then prove `find -exec` and one FFmpeg graph using the same frames; no vendor feature added without a second use or a bounded adapter rationale.
4. **Native and authoring tools.** Lower native signatures/aliases, support typed scope-specific facts, `completion inspect`, version pairing, generated overlay refresh and structured repairs. Integrate the same results with LSP and hints after parity. Add restricted network adapters only by separate capability review.

Measurements to publish, not results already achieved: cold/warm parse, routing and projection separately; target p95 pure response within 8 ms on the named reference machine for common scripts and 16 ms for stress cases, with provider latency excluded and reported separately. Assert static completion never starts subprocesses, zero multi-world cache bleed, bounded depth/frontier/memory/output, and no stale edits. Test every code-point cursor boundary on the specimen corpus; for accepted candidates compare post-edit AST ownership and argv/decoded child text, and fuzz edit/inverse round trips and malformed grammar imports. Put a real generated CLI and a real hand port under fixture comparison before stabilization.

Authoring acceptance is per bucket, never an average: tiny, medium, large/generated, nested SSH, other exotic languages, native/short, diagnostics, and migration. Terra reviews independently; Sol iterates on failures. To claim **9.5+ in each bucket**, pre-register 20 half-point checks per bucket (8 candidate/ownership, 4 edit/round-trip, 4 authoring, 4 diagnostic/boundary), require at least 19 passes per bucket, and veto the score on any wrong-world leak, stale edit, unexpected evaluation, changed execution, or resource-boundary failure. Run on both the working corpus and held-out fixtures with independent authors implementing a representative spec and repairing a failing completion using inspect, without reading engine code. Report measured failures rather than averaging away a hard case. An elegant sketch and a reviewer impression are not usability validation.
