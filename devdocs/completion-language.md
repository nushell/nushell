# The Completion Language

This document explains Nushell's declarative completion language: what problems it solves, how
declarations work, which crate owns each layer, and the runtime contracts and limits the engine
observes. It reflects the current implementation; open limitations are listed under
[Remaining gaps](#remaining-gaps).

## Why this exists

External CLIs are... difficult.
There has never been, and never will be a standard way to define a CLI interface, in the way that there is (even loosely) for the Web.
This means that we live in a reality where Nushell in the aims of supporting a comprehensive completion ecosystem, needs to provide to users a way to properly express the contracts that CLIs impose on their input.

If you know nushell, you're (likely) more than capable of defining these external completions, so PLEASE contribute! It avoids using any new keywords, and opts to just re-interpret and overload some of the meanings of function scaffolding and annotations. In this kind of way writing these externs is kind of a pseudo-language, and are exclusive to externs, so keep that in mind as you read below...

Without further to do, here's a short example:
```nu
type ssh-target = [(user: string@ssh-hosts.user "@")? host: string@ssh-hosts.host (":" port: int)?]

extern ssh [
  destination: ssh-target
  -J: list<ssh-target>
  -o*: record<ControlMaster: string@[yes no ask auto autoask], Compression: bool, IdentityFile: path>
  -i*: path, -p: int, -v*
  ...command: string@(remote destination)
]
```

To drive it home, that one interface does a lot more than just completions, it powers:

1. **Command-line syntax highlighting** Determining delimiters like '@' or ':' and coloring them properly, or typed holes where there's a nested shell call (find's -exec, for example), and more.
2. **Status-line signature help** Figuring out exactly what kind of command is currently being hovered, remaining positionals, the alternates for a flag or command, and helping organize the examples to find what is the most relevant for a given use-case.
3. **Parse-time analysis** for working within the LSP, validating the valid state of the commandline, and future use-cases (access many of them through commandline-complete)

Plain Nushell `extern` declarations (`--long(-s)`, typed positionals, `@completer`) lower into `ExternDecl` and run through the same router, keeping custom completers working unchanged.

## Architecture

| Crate | Responsibility |
|---|---|
| `nu-protocol` | Serializable AST/IR (`extern_decl.rs`: `ExternDecl`, `Sequence`, `FlagSpec`, `Spreads`, `RefreshPolicy`, `TableSource`, `Delegation`, `Ledger`), unified call-site `Slot<Flag>`, `KnownExternal` (owns `Arc<ExternDecl>`, projects `Signature` lazily for `help`/`scope commands`), overlay indices (`extern_families`, `type_sections`), `FileReadWatcher` hooks on `EngineState`, and shared `CompletionState`. |
| `nu-parser` | Parses `extern` and sequence `type` bodies (predeclaring mutually recursive sequence `type`s), validates columns/joins/provider params/rules and `extern --strict` calls, provides lexer-backed cursor analysis (`cursor.rs`) and pipeline flow typing (`flow.rs`), and flattens specs + declared calls (`flatten_block_with_externs`). |
| `nu-completion` | Engine-independent runtime (depends only on `nu-protocol` and `nu-utils`). Splits read-only **`Declarations`** from **`Catalog: Declarations`** so syntax-only passes cannot run providers. Owns `call_view` (`...type` spreads, `@global`, sections), unified `Chars`/`Words` `earley` chart (hash-consed `Envs`, deterministic `Work`), `scan`/`rules`, `router`, `values` (joins, SemVer sort), `refresh` (`TableCache`, `FileReads`, `Stop`), `highlight`, and `script`. |
| `nu-cmd-lang` | Attributes: `@refresh` plus `extern_attrs!` (`@alias`, `@at-most-one`, `@bundle`, `@expand`, `@global`, `@last-wins`, `@no-terminator`, `@prefix`, `@requires`). |
| `nu-cli` | Host integration: `NuCatalog` / `HighlightCatalog`, `TableCache` bridge (`tables.rs`), bounded `EvalPool` + `LatestSlot` (`host.rs`), value completions (`data.rs`), spec completion (`language.rs`), streaming `NuCompleter`, `NuPanel`, `NuStatusLine`, `NuHinter`, and `debug complete` / `commandline complete`. |
| `nu-lsp` | Spec hover, go-to-definition, semantic tokens (`flatten_block_with_externs`), and unified file completion via `nu-cli`. |
| `nu-std` | `std/completions`: `ssh-hosts`, `ssh-target`, `delegate` (byte offset or param name), and the `ssh` extern. |

### Request flow

1. When completing a call which has a head that matches a family of `externs` in an active overlay, it's immediately routed through the `nu-completion` setup.
2. Said router builds ephemeral `CallView`s (splicing `...type` spreads on demand), then proceeds to scan the full call,
   including words right of the cursor, through nesting and duplication.
3. Table holes talk directly to the session's `TableCache` through an isolated non-interactive `EvalPool` worker. The ugly(slow) ducklings file into the open menu as their commands wrap-up, signaled by the relevant indicator in your menu.

## Language & API reference

### Grammar summary

```text
extern NAME [ ELEMENT … ]                 NAME := "cmd sub… (FLAG VALUE?)… (<hole: T>)… (--)?"
type NAME = SEQUENCE (| SEQUENCE)*        or   type NAME = TYPE@SOURCE

SEQUENCE := [ ELEMENT … ]                 (elements separated by spaces, commas, or newlines)
ELEMENT  := "literal" | name: TYPE | TYPE | ...name: TYPE | ...TYPENAME
          | ( ALT ) | ( ALT )? | ( ALT )* | ( ALT )+ | $name | FLAG | --
ALT      := ELEMENT … ( | ELEMENT … )*
TYPE     := int | string | path | directory | glob | bool | any | …
          | ws | text | quoted | TYPENAME | SEQUENCE
          | list<TYPE> | list<EXTERN> | record<k: TYPE, …> | TYPE@SOURCE
FLAG     := SPELLING MARKERS (: VALUE)?
SPELLING := --long(-s) | --long | -s | -long | +x | /X | --[no-]long
          | -X<name> | -X<name: TYPE> | "QUOTED SPELLING"
MARKERS  := [=]? *?                       (`=` optional attached value; `*` repeatable)
VALUE    := TYPE | ...TYPENAME | [name: TYPE, …]
SOURCE   := [words] | "cmd" | $const(.col)?((k: v, …))? | provider(.col)?((k: v, …))?
          | hosts | users | groups | signals | processes | env | cwd | none
          | command | remote
          | (command --until [..] --placeholder WORD --repeat --lazy)
          | (argv-of CMD --split S) | (script SH) | (remote HOLE)
          | (labels NAME [--declare | --consume])
```

Sequence `type`s are predeclared and may be mutually recursive (e.g. `tmux-format` <-> `tmux-expr`); plain `type` aliases keep
declare-before-use. A single `type name = T@source` keeps `T`'s shape and lends `@source` to `def`
parameters of that type.

### Sequences, spreads (`...type`), and back-references (`$name`)

- **Granularity**: A sequence in a word-sized slot reads *characters* of one word (`Chars`). A
  sequence in a rest slot (`...expr: find-expr`) or one containing flags, `--`, nested rests,
  word-delegated sources, or type-scoped sections reads *whole words* (`Words`), where a hole typed
  as a sequence reads the characters of its single word. An inline rest without flags or nested
  rests (`...env: [name: string@none "=" text]`) reads the characters of each word (`A=1 B=2`).
- **Builtins**: `ws` matches optional whitespace in `Chars` (empty in `Words`); `text` matches one
  or more characters up to follow literals (`text "."` before a trailing element matches through
  the *last* dot so `my.song.mp3` binds `ext = mp3`); `quoted` matches `'…'` or `"…"`. These three
  win over user types of the same name inside sequences only.
- **Word sugar**: `list<T>` parses comma-separated values (`a,b,c`), with joins scoped per item;
  `list<CMD>` parses comma-separated arguments for extern `CMD` (`"-Wl,<args>": list<ld>`);
  `record<k: T, …>` parses `key=value` words (or repeated words as a rest: `dd if=a of=b`).
- **Spreads (`...type`)**: Splices another sequence `type`'s elements or alternatives in place
  using cycle-safe DFS, supporting diamond mixins (`[...a, ...b]` sharing `...base`). Spread flags
  inherit a menu group title from the `type`'s doc comment or humanized alias name
  (`git-diff-flags` -> `"git diff flags"`). Direct options on the enclosing `extern` override
  colliding spread options.
- **Back-references (`$name`)**: Matches the exact text captured by an earlier named hole in the
  same reading (e.g. `type sed-subst = ["s" d: string@["/" "|"] text $d text $d]`).
- **Bidirectional chart**: The Earley chart treats the cursor token as a wildcard that remaining
  input must still follow, so bindings to the right of the cursor narrow completions at the cursor.

### Flags, readings, sections, and execution

Flags are written the way the target program spells them (using these forms on a `def` emits
`ExternOnlySyntax`):

| Form | Meaning |
|---|---|
| `--long(-s)`, `--long`, `-s`, `-long`, `+x`, `/X` | Standard, single-dash long, plus-led, and slash-led options. |
| `--[no-]track` | Negatable pair; `--no-track` binds `track = false` and both override each other. |
| `--color[=]: T` | Optional value, accepted only when `=`-attached (getopt `::`). |
| `-I*: directory` | Repeatable option (non-repeatable options are offered once unless in `(…)*`/`(…)+`). |
| `--files: ...path` / `--arg: [k: T, v: U]` | Variadic (up to next flag) or fixed multi-word option value. |
| `-I<dir>: directory`, `+<tc>: string@…` | Glued value: an untyped `<hole>` *is* the value, typed after `:`. |
| `"-c:<stream: string@[v a s d]>": string@codecs.codec` | Typed `<hole>` inside a flag name; the type after `:` is the next word. |
| `--` (alone in body) | Separates pre-`--` positionals from post-`--` positionals (each side may have a rest). |

```nu
# Common output flags (becomes the menu group title when spread)
type diff-flags = [--stat, --color[=]: string@[always never auto]]

@last-wins [-m]
extern iptables [-m*: string, ...diff-flags, (-A | -D)?]
extern "iptables -m state" [--state: list<string@[NEW ESTABLISHED RELATED]>]
```

- **Verbatim execution & `--strict`**: Known externals execute verbatim like `^cmd` without
  coercing `--flag=(null)` or splitting flags. `extern --strict` validates calls at parse time via
  `nu_completion::scan` and `rules`, rejecting unknown flags, missing values, extra positionals,
  and rule violations. On normal (non-strict) calls, an undeclared option is scanned as a switch
  (`Kind::Unknown`) so partial declarations still complete later positionals and files.
- **Readings**: Repeating `extern "cmd sub" [...]` in the same block or module merges symmetric
  readings (nested blocks shadow). Mixed flag/positional alternation groups also split into
  readings (up to `BODY_VARIANTS = 64`). Readings contradicted by written flags, invalid sequences,
  broken rules, or closed `const`/already-cached rows are dropped; surviving readings merge
  deduplicated offers (or fall back to all readings if none survive).
- **Sections**: `extern "cmd --flag" [...]` and `extern "cmd --mode fast" [...]` (and type-scoped
  `extern "ff-output -f mp4" [...]`) open dynamically when that flag/value is present on the line
  (including inside short clusters like `-Sy`). Literal values in section routes are offered for
  their trigger flag. Under `@last-wins`, only the rightmost trigger flag keeps its section open.

### Cardinality rules and attributes

Group quantifiers inside `[…]` synthesize rules directly: `(a | b)` -> `ExactlyOne`, `(a | b)?` ->
`AtMostOne`, `(a | b)+` -> `AtLeastOne`, `(a | b)*` -> `Overrides` (last-wins). Blocked flags stay
visible in the menu as dimmed conflict hints labeled with their rule source.

| Attribute | Target | Effect |
|---|---|---|
| `@global`, `@global [--flag -f]` | `extern` | Descendant subcommands inherit all (or listed) parent flags; nearest ancestor wins, and a short-flag collision drops only the inherited short letter. |
| `@at-most-one [--a --b]` | `extern` | Mutual exclusion across overlapping flag sets. |
| `@requires [--when] [--need]` | `extern` | Using any trigger flag requires at least one needed flag (`-j` matches `--json(-j)`). |
| `@last-wins [--mode]` | `extern` | Later flags in the group supersede earlier ones for bindings and section opening. |
| `@prefix` | `extern` | Unique prefixes of `--long` options and subcommand words bind (`tmux new-w`). |
| `@bundle` | `extern` | First word after the route head may be a dashless short-option bundle (`tar xbf 20 a.tar`). |
| `@no-terminator` | `extern` | Treat `--` as an ordinary word instead of ending options. |
| `@alias [co]` | `extern` | Alternate subcommand names routed and shown alongside the canonical name. |
| `@expand provider` | `extern` | Expand an unknown first word via `provider` (e.g. git aliases), unless matched by `@alias`. |
| `@refresh policy` | `def` | Explicit cache policy: `once`, `live`, `<duration>`, or `--watch [paths] [<duration>]`. |

Extern-only attributes on `def` and `@refresh` on `extern` are parse errors.

### Sources, implicit joins, provider parameters, and delegation

```nu
@refresh --watch [.git/HEAD .git/refs .git/packed-refs]
def git-refs []: nothing -> table<name: string, kind: string, description: string> { ... }

extern "git switch" [branch?: string@git-refs.name(kind: branch)]

# Implicit join: typing `pod/` narrows `name` to pods; a name right of cursor narrows `kind`.
type kube-ref = [kind: string@k8s-res.kind "/" name: string@k8s-res.name]
```

- **Sources & column resolution (`@source.col(k: v)`)**: Accepts `[words]`, `"cmd"`, `$const`, a
  `def` provider, or builtins (`@hosts`, `@users`, `@groups`, `@signals`, `@processes`, `@env`,
  `@cwd`, `@none`). Without `.col`, resolves the sole column, else the hole/flag key, else `value`;
  `description` fills menu descriptions, and extra columns show beside the offer. Fixed `(k: v)`
  predicates filter before joins.
- **Candidate ordering**: `@users` and `@signals` keep provider order; version-like sets sort with
  total-order `natural_version_cmp` (`0.10.0 < 0.100.0`, `1.0.0~rc1 < 1.0.0-alpha < 1.0.0 < 1.0.0+build`).
- **Implicit joins**: Any source column matching another key in scope (`-` and `_` equivalent)
  filters rows to values written anywhere on the line (left or right of the cursor). Inline
  sequences join with their enclosing `extern`; named `type`s scope joins to their own reading
  unless they are pure source unions.
- **Provider parameters**: Provider positionals and flags bind by name or short letter from the
  current reading, call options, or ancestor routes. Reserved engine inputs — shared identically by
  `def` and `extern` completers — are `token: record` (declaring it opts into provider-side
  narrowing and passes `-`-prefixed tokens through), `place: record` (including `$place.arguments`
  and `$place.input`), and `buffer: string`.
- **Ledgers & `@cwd`**: `@(labels NAME --declare)` records labels on the line; `@(labels NAME)`
  and `@(labels NAME --consume)` offer declared labels not yet consumed. `@cwd` on a `directory`
  hole (`git -C repo`) rebases downstream path completions and provider working directories.
- **Delegation**:
  - `@command` / `@(command --until [...] --placeholder WORD --repeat --lazy)`: routes nested
    command lines (`sudo`, `find -exec ... ;`, `tmux -L sock neww ; splitw`).
  - `@(argv-of CMD [--split S])` and `list<CMD>`: splits a word (or tail) and routes as `CMD`'s
    argv.
  - `@(script SH)`: parses a POSIX simple command and lifts inner edits/quotes into the outer span.
  - `@remote` / `@(remote dest)`: the line runs on the destination `dest`. A command-wide
    `@complete` completes it (e.g. `std/completions`'s `ssh-remote`, which returns
    `delegate command ...` to ask the host); without one it completes from what is declared, in
    the remote `World` keyed by `dest`'s `host` capture, and never offers local paths.

### Parse-time declaration diagnostics

All declaration diagnostics are parse errors: `UnknownSourceColumn`, `JoinTypeMismatch`,
`RouteFlagNotDeclared`, `UnboundProviderParameter`, `AdjacentText`, `InvalidSequence`, and
`ExternOnlySyntax`.

## Editor support

- **Spec highlighting**: `nu-parser`'s `flatten.rs` paints `extern` names/bodies, `Expr::TypeAlias`
  RHSs, and attributes directly from AST spans using existing `FlatShape` variants.
- **Command-line highlighting**: `nu_parser::flatten_block_with_externs` routes declared calls
  through `nu_completion::highlight(&dyn Declarations, atoms, highlight::BUDGET)`. It adds
  `FlatShape::Subcommand` (mapped to the existing `"shape_external"` theme key, so themes need no
  new keys). Because it takes `&dyn Declarations`, no provider, expansion, cache lookup, or user
  code can run. The budget is a deterministic chart-item count (`highlight::BUDGET = Work::of(20_000)`),
  not a wall-clock timer, so highlighting is reproducible under load; calls exceeding it keep
  default highlighting rather than painting half a call. Matched sequence delimiters (`#{`…`}`,
  `'('`…`')'`) are returned in `FlattenedBlock::brackets`.
- **Status-line signature help**: `NuStatusLine` queries `Router::describe_at` over
  `&dyn Declarations`, showing active slots, nested sequence holes (`ssh bob@` -> `host: string`),
  delegated commands, and alternative readings anchored under the cursor.
- **Spec completion & LSP**: `cursor::Wants::Spec` completes providers, `$const` tables, declared
  columns, fixed-column values, parent route flags, and type names. `nu-lsp` adds hover (expanded
  type RHS, granularity/order, inferred joins), go-to-definition (providers, constants, types,
  parent flags), semantic tokens from `flatten_block_with_externs`, and file completion through the
  same engine as the prompt.

## Refresh, `TableCache`, and provider isolation

Providers and vetted pipeline value completions share one session-wide `TableCache` stored in
`EngineState::completion`.

- **Keys (`SourceKey`)**: provider identity (name + body/parameter hash, or pipeline text), bound
  arguments (plus `token`/`place`/`buffer` when declared), effective working directory (`@cwd` or
  `PWD`), and an order-independent hash of non-volatile environment values (excluding `PWD`,
  `OLDPWD`, `CMD_DURATION_MS`, `LAST_EXIT_CODE`) and config epoch.
- **Authoritative `@refresh` vs. traced defaults**: `tables::Refresh` separates
  `Refresh::Said(policy)` from `Refresh::Traced { ttl }`. Explicit `@refresh` is authoritative and
  watches *only* its `--watch` paths. Unannotated providers trace `open`, `ls`, and `glob` reads
  (up to `TRACED_READS = 64`, including missing `open` paths so creating the file invalidates
  immediately): pure/traced-file providers stay cached until a stamped path changes, while
  providers running externals or untraced system commands get `UNTRACED_TTL = 2s`. Failed runs
  retry after `UNTRACED_TTL` regardless of policy.
- **Stamps, `kickoff`, and streaming**: `FileReads` stamps `(mtime, len)` — plus
  `(dev, ino, ctime, ctime_nsec)` on Unix — outside the cache lock (`ls` shallow; `**` globs and
  `--watch` deep up to `DIRECTORY_ENTRIES = 2048`).
  - `Kept::Fresh` serves immediately.
  - TTL-expired `Kept::Stale` serves immediately and revalidates in the background (SWR).
  - `Kept::Invalidated` and `Kept::Missing` dispatch concurrently at `t = 0` inside `host::kickoff`
    and share one foreground wait of `FOREGROUND = 100ms` (`PATIENT_BUDGET = 10s` for scripts;
    direct `tables::fetch` outside `kickoff` caps `Invalidated` at `100ms` and falls back to stale
    rows), then stream up to `STREAMED = 4` updates into the open menu.
- **Explicit requests & cancellation**: Callers pass an explicit `RequestId` (`ActiveRequest::ran`
  ensures a source runs at most once per request, preventing re-run loops on tiny TTLs or failed
  runs). Newer `Editor` requests supersede older ones and trigger `Stop`, which interrupts the
  evaluation and terminates child process groups (`killpg`/`SIGKILL` on Unix) rather than leaking
  pool workers. `Script` requests never cancel editor runs.
- **Isolation, bounds, and `cache_size`**: Providers run on the shared `EvalPool`
  (`EVAL_WORKERS = 4`, 32 MiB stack) with `is_interactive = false`, hooks disabled, stdin closed,
  and stdout/stderr captured. Output streams are read through `data::bounded` (`ROWS = 2_000`,
  `CELLS = 100_000`), recording truncation in `LeftOut` so the menu and inspection commands can
  surface a notice. `$env.config.completions.cache_size` (default `100`) sizes `CompletionCache`
  (custom completer answers); setting it to `0` also disables `TableCache` (forcing `live`), while
  any non-zero value enables `TableCache` at its fixed `refresh::CAPACITY = 256` LRU cap.
- **Value completions** (`$files | where name == ⌶`, `$config | get ⌶`): where the text before
  the cursor only holds values (literals, variables and their cell paths, `let` and `const`
  bindings), `data.rs` reads them within the same row and cell bounds and completes columns,
  keys, and operand values from what they hold. Nothing on the line is run: a line that calls a
  command or a program, assigns, or redirects is not read (`flow::runs_something`), and
  completes from the output types its commands declare instead.

## Contracts, limits, and debugging

| Limit | Value | Constant |
|---|---|---|
| Highlighting work per call | 20 000 chart items | `nu_completion::highlight::BUDGET` |
| Foreground wait (editor / script) | 100 ms / 10 s | `tables::FOREGROUND`, `host::PATIENT_BUDGET` |
| Max single source run | 10 s | `tables::RUN_LIMIT` |
| Default TTL for untraced/external/failed sources | 2 s | `tables::UNTRACED_TTL` |
| Background evaluation workers | 4 (32 MiB stack) | `host::EVAL_WORKERS` |
| Cached `TableCache` sources | 256 (LRU) | `refresh::CAPACITY` |
| Traced file reads per run | 64 | `refresh::TRACED_READS` |
| Watched directory entries | 2 048 | `refresh::DIRECTORY_ENTRIES` |
| Streamed re-answers per editor request | 4 (50 ms slice) | `completer::STREAMED`, `STREAM_SLICE` |
| Bounded source rows / cells | 2 000 / 100 000 | `data::ROWS`, `data::CELLS` |
| Table rows in `nu-completion` | 4 096 | `table::MAX_ROWS` |
| Spread AST walk steps / spliced elements | 4 096 / 4 096 | `Spreads::BUDGET`, `call_view::MAX_SPLICED_ELEMENTS` |
| Readings from mixed groups / per parse | 64 / 32 | `call_view::BODY_VARIANTS`, `earley::MAX_READINGS` |
| Earley chart items / input length | 200 000 / 4 096 | `earley::MAX_ITEMS`, `earley::MAX_INPUT` |
| Nested command delegation depth | 8 | `router::MAX_DEPTH` |

### Debugging commands

All inspection commands read the full line (including text right of the cursor) and run as patient
script requests:

- `debug complete [line] [--cursor N]`: traces site resolution, candidate sources, and matching
  across all completion sites, with the score and source of each completion it shows. Its
  `declared` field is how the declared externs read the line (surviving readings, opened sections,
  join filters and row counts, verdicts, and each offer with the line it makes), and `kept` is
  every cached source (freshness, policy, age, watched files).
- `commandline complete --input` inspects the exact `token`, `place`, and `buffer` inputs a
  completer receives.

## Remaining gaps

- **External-command reads are not traced**: providers calling `^git` or `^kubectl` default to the
  2 s TTL unless annotated with `@refresh` (use `@refresh --watch [...]` to tie them to files).
- **No speculative prefetch**: providers run only when a completion request asks for them.
- **Single-reading highlighting**: highlighting paints the first surviving reading checked against
  syntax and `const` tables only; `@expand` aliases are not painted, and script/remote tails paint
  only their command word.
- **Double-quoted escapes in highlighting**: escape sequences are read raw when computing
  highlight spans.
- **Nushell metacharacters**: `(`, `{}`, `;`, and `#` remain Nushell syntax and must be quoted on
  the command line when passed to externals like `find` or `tmux`.
- **Uncharged Earley work**: nested `Lexeme::Seq` sub-charts and `Compiled::for_words` construction
  sit outside `highlight::BUDGET`.
- **Declaration diagnostics are errors only**: warnings are not yet emitted for non-fatal spec
  lints.
- **LSP multi-line tokens**: single tokens spanning a newline are skipped by LSP semantic-token
  delta encoding (single-line tokens inside multi-line `extern`/`type` blocks are emitted).
