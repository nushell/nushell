# The completion language

This document is for people who work on Nushell's completion: what the language for describing
external commands is, how it is implemented, which crate owns which part, and the limits it
runs under. It describes the code as it is. Where something is not done yet, it says so under
[Remaining gaps](#remaining-gaps).

## Overview

External commands have grammars that Nushell's signature language cannot describe: `ssh
user@host:port`, `ffmpeg -c:v libx264 out.webm`, `find . ( -name '*.tmp' -o -type f ) -exec rm {} +`,
tmux's nested `#{?#{==:#{pane_current_command},vim},a,b}`, `ps aux` next to `ps -ef`, `iptables -m
state --state NEW`. Their completions also depend on each other: the codecs worth offering after
`-c:v` depend on the output file's extension, which may be to the *right* of the cursor; a
cluster id depends on `--profile`, given before the subcommand.

The completion language describes such commands with the keywords Nushell already has. There
are no new keywords:

- `extern` declares a command, its flags, positionals and readings.
- `type` (the type-alias keyword) names a *sequence*: a small grammar of literals and typed holes.
- `def` writes a *provider*: an ordinary command whose output (a list or a table) completion
  offers from.
- `const` holds a fixed table.
- `TYPE@SOURCE`, the existing completer syntax, says where a hole's values come from.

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

The same declarations drive four things: completion (what can be written at the cursor),
highlighting of the user's command lines (each piece of `bob@host:22` painted by what reads it),
REPL status-line signature help (the active slot, remaining sequence, alternative readings, and flag
values anchored under the text being edited), and editor support while the specs are written
(highlighting, completion, hover, go-to and diagnostics for the language itself).

Every `extern` uses this single model: there is no separate classic/v2 split. An `extern` written
with ordinary Nushell syntax (`--long(-s)`, `-s`, typed positionals, `@completer`) is stored as an
`ExternDecl` and routed through the same engine, including custom completers taking `context` and
`offset`.

### Architecture

| Crate | Owns |
|---|---|
| `nu-completion` | The engine over `nu-protocol` data (depends only on `nu-protocol` and `nu-utils`, no parser, engine, or OS crates). `call_view.rs`: ephemeral `CallView` directly over `ExternDecl` (no intermediate lowering IR) and shared shape label formatting. `earley.rs`: sequences parsed by an Earley chart over characters or words, keeping every reading; derivations for highlighting. `scan.rs`: reads a call's words into options, operands, tails, with spellings inferred from the declaration. `rules.rs`: cardinality (`@at-most-one`, `@requires`, negation, group rules). `router.rs`: routes a call to its readings and sections, answers at the cursor through `Catalog`, and provides syntax-only status-line help (`Router::describe_at`). `values.rs`: answers holes from sequences, tables and joins. `refresh.rs`: `Refresh`, `SourceKey`, `FileReads` and `TableCache` (`Kept::{Fresh, Stale, Invalidated, Missing}`, runs, cancellation). `highlight.rs`: cutting a call into pieces for painting. `script.rs`: word/script routing for delegated command lines. |
| `nu-parser` | Reading and flattening the language: `parse_shape_specs.rs` (unified reader for types, `@source`s, sequences, flags, extern bodies, routes, and declaration diagnostics); `parse_keywords.rs` (extern/type statements, verbatim `parse_known_external_call`, scan-driven `extern --strict` validation); `flatten.rs` (direct AST-span flattening for specs and `flatten_block_with_externs` for declared calls, emitting `FlatShape::Subcommand`, `extern_shapes`, and matching `brackets` with a 5 ms budget); `cursor.rs` (cursor analysis including `Wants::Spec`). |
| `nu-protocol` | First-class AST and declarations (`extern_decl.rs`: `ExternDecl`, `ExternReading`, `ExternRule`, `GlobalFlags`, `RefreshPolicy`, `Sequence`, `Element`, `Hole`, `FlagSpec`, `RoutePart`, `SourceToken`; `SyntaxShape::{TypeRef, Sequence, SequenceBuiltin, ExternArgv, WithCompletion}`; `Completion::{Table, Delegation, Ledger}`; 3-field `TypeAlias` and `Expr::TypeAlias`). `KnownExternal` owns `Arc<ExternDecl>` and projects a `Signature` lazily for `help` and `scope commands` (`Signature` holds no completion-language fields). `Command::as_extern()` and `Command::refresh_policy()` expose metadata cleanly. `OverlayFrame` maintains live `extern_families` and `type_sections` indices; `EngineState` keeps a hidden fallback overlay for shipped wrappers, file-read tracing (`watch_file_reads`, `record_file_read`), and a type-erased completion store shared across clones. |
| `nu-cli` | The `Catalog` implementation (`completions/declared.rs`: `NuCatalog`, syntax-only `HighlightCatalog`, `describe_atoms`, isolated non-interactive provider execution, and `register_shipped_wrappers` into the hidden fallback overlay); the session's `TableCache` bridge (`completions/tables.rs`); value completions from the user's own pipeline (`completions/data.rs`); the shipped wrappers (`completions/wrappers.nu`: `sudo`, `doas`, `env`, `nice`, `nohup`, `time`, `timeout`, `watch`, `xargs`, `exec`, `strace`, `valgrind`); completing the language while it is written (`completions/language.rs`); the streaming completer (`completions/completer.rs`); REPL highlighting consuming `flatten_block_with_externs` (`syntax_highlight.rs`); REPL status-line signature help over `ExternDecl` readings anchored to the described element (`status_line.rs`); and the `completion why/preview/inspect/check/admit` commands (`commands/completion.rs`). |
| `nu-lsp` | Hover and go-to for the language (`language.rs`), semantic tokens consuming `flatten_block_with_externs` directly from `nu-parser` (`semantic_tokens.rs`, no direct `nu-completion` dependency). Completion reuses `nu-cli`'s engine; diagnostics are the parser's. |
| `nu-cmd-lang` | The attributes: `@refresh`, `@alias`, `@prefix`, `@no-terminator`, `@expand`, `@bundle`, `@global`, `@at-most-one`, `@requires`, `@last-wins`. |
| `nu-std` | `std/completions`: `ssh-hosts` and an `ssh` extern written in the language. |

The flow for one completion request:

1. The line editor asks `nu-cli`'s completer. A call whose head matches an `extern` family in the
   active overlays (or a shipped wrapper in the hidden fallback overlay not shadowed by a user
   extern) is answered by the router; undeclared commands go through Nushell's usual paths.
2. `Catalog::family` and `Catalog::type_sections` read directly from the overlay indices in
   `StateWorkingSet` — there is no lowering cache, and `hide` / overlay changes take effect
   immediately.
3. The router builds ephemeral `CallView`s over the `ExternDecl` readings, reads the call's words
   (including those right of the cursor), keeps every reading the input has not ruled out, opens
   sections, and answers each hole at the cursor. Table holes ask the catalog, which runs providers
   in an isolated non-interactive environment through the `TableCache`.
4. The completer streams late rows into the open menu as runs finish.

## Concepts

### Sequences

A sequence is a bracketed list of elements. The same form is the body of an `extern` and the
right-hand side of a `type`.

| Element | Meaning |
|---|---|
| `"@"`, `'#{'` | A literal. |
| `name: TYPE`, `name: TYPE@SOURCE` | A named hole: a typed value. Its name is a key: it joins tables and binds provider parameters. |
| `TYPE`, `TYPE@SOURCE` | An anonymous hole. If it offers a table column, the column's name is its key (`int@procs.pid` keys as `pid`). |
| `( … )` | A group. |
| `( … )?` | Optional. |
| `( … )*`, `( … )+` | Repetition. |
| `a \| b` | Alternatives, inside a group or at the top of a `type` right-hand side. |
| `$name` | A back-reference: the same text an earlier hole `name` matched. |
| `ws` | Optional whitespace (for jq- or awk-style programs). In a words sequence it reads nothing. |
| `text` | One or more characters, up to the next literal that can follow it. |
| `quoted` | A quoted string. |
| a `type` name | That type's sequence. Types may refer to each other and to themselves, in any order. |

```nu
type tmux-format = [(text | "#{" tmux-expr "}")*]
type tmux-expr = string@tmux-variables
               | ["#{" tmux-expr "}"]
               | ["?" tmux-expr "," tmux-format "," tmux-format]
               | [("==" | "!=") ":" tmux-expr "," tmux-expr]

type sed-subst = ["s" d: string@["/" "|"] text $d text $d]
```

`ws`, `text` and `quoted` win over a user type of the same name inside sequences; they are not
reserved elsewhere.

**Granularity.** A sequence in a word-sized slot (a flag value, a positional, a hole inside a
word) reads the *characters* of that word. A sequence in a rest slot (`...expr: find-expr`) reads
*whole words*; a hole whose type is itself a sequence then reads the characters of its one word.
One exception: an inline sequence rest without flags or nested rests reads the characters of each
word, so `...env: [name: string@none "=" text]` reads `A=1 B=2` before a command. Flags
(`-name: glob`) may appear inside a words sequence (find expressions, ffmpeg outputs).

**How free text ends.** A hole without a fixed set of words, or `text`, ends where a literal
that can follow it at that position begins, at the end of the input, or at the cursor. It does
not begin where an item of the same chart set expects a literal or flag that the input begins
with, so `#{` is never swallowed as text. A `text` followed by `"."` reads up to the *last* dot
(`my.song.mp3` binds `ext=mp3`); other separators end it at their first occurrence. Keyword-like
literals (alphanumeric) match only at identifier boundaries. In a words sequence, free holes
yield to structure: a word the chart expects as a literal or flag is not read as free text.

**Order.** At the top level of an `extern`, flags may come in any order and positionals come in
order. Inside a `type`, a sequence is strictly ordered unless it is written as a repeated group of
alternatives, `( -a | -b: x | … )*`. Hover says which applies.

**Word sugar** (in a word slot):

- `list<T>` reads `a,b,c`. `list<CMD>`, where `CMD` is an extern, reads the comma-separated
  words as `CMD`'s own command line (`"-Wl,<args>": list<ld>`).
- `record<k: T, …>` reads `key=value`: keys complete from the record's fields, values from each
  field's type. As a rest, `...ops: record<…>` reads several such words (`dd if=a of=b`).
- Each item of a `list<T>` of a sequence type joins only within itself: in `ssh -J
  bob@staging,alice@⌶` the host offered is alice's.

**Readings in the chart.** Parsing keeps every reading at once, with no backtracking; readings
are ranked most structured first. The token under the cursor is read as a wildcard that the rest
of the input must still be able to follow, so values to the right of the cursor bind holes and
narrow what is offered at it.

### Flags in an extern

Flags are spelled the way the program spells them. This applies to `extern` only; a `def` keeps
Nushell's rules and reports the extern-only syntax as `nu::parser::extern_only_syntax`.

| Spelling | Meaning |
|---|---|
| `--long(-s)`, `--long`, `-s` | As in an ordinary signature. |
| `-exec`, `+sb`, `/MIR` | Single-dash long, plus-led and slash-led options. |
| `--[no-]track` | A negatable pair. The two override each other (last one wins); `--no-track` gives the key `track` the value `false`. |
| `--color[=]: T` | The value is optional and only `=`-attached (getopt `::`). |
| `-I*: directory` | Repeatable. Other flags are offered once, unless they sit in a `( … )*` or `( … )+` group. |
| `--files: ...path` | Several words, up to the next flag. |
| `--arg: [name: T, value: U]` | A fixed number of words. (A bracketed value whose top level is comma-separated named holes is a word list; anything else is a sequence over one word's characters.) |
| `-I<dir>: directory` | A glued value: a hole without a type of its own *is* the value, typed after `:`. `-I/usr/include`, no next word. |
| `-std=<std>: string@[c11 c17]`, `+<toolchain>: string@…`, `-<adjustment>: int` | More glued values. A glued spelling claims a word only if its rule can read it: `nice -10` is the adjustment, `nice --adj` is the start of `--adjustment`. |
| `"-c:<stream: string@[v a s d]>": string@ff-codecs.codec` | A hole with its own type is part of the flag's *name*; the type after `:` is the next word (`-c:v libvpx`). Quote spellings that contain `:` or spaces; a quoted spelling may be followed by `*`. |
| `--` (alone, in the body) | Positionals before it are read before a `--` on the line, those after it after. Each side may have its own rest. |

A hole name in a spelling (`dir`, `stream`, `toolchain`) is a key like any other.

**Execution and `--strict`.** Every `extern` call executes verbatim like `^cmd` (arguments are
passed through without `--flag=(null)` coercion or flag splitting). `extern --strict` validates
calls at parse time through `nu_completion::scan` and `rules` across all declared spellings (classic
flags, glued flags, single-dash long flags, `--[no-]x`, etc.) and cardinality/exclusion rules,
emitting parse errors for unknown flags, missing flag values, extra positionals, or rule violations.
For `help` and `scope commands`, `KnownExternal` lazily projects a `Signature` from its `ExternDecl`.

**Clustering is inferred.** The scanner tries, for each dashed word: the exact spelling; then
the longest declared glued prefix family (`-I…`, `-std=…`, `-c:…`); then a unique long-option
prefix if `@prefix` is set; then a cluster of one-letter flags. A word that starts like `/MIR`
but names no option stays an operand.

**The `--` terminator** ends options unless the extern has `@no-terminator`.

**Tails.** A rest of `string@command` (or `@(remote …)`, `@(script …)`) is where options stop:
everything from the command word on is another command line, completed and highlighted as one.
`(command --lazy)` lets the wrapper's known options still bind after the fixed positionals. A
typed optional positional before a tail binds only a word of its type, so `nice adjustment?: int`
does not eat the command. A dashed word never starts a command tail: in `sudo -e`, the reading
with `...command` rules itself out instead.

### Readings

`extern "<name>" [ … ]`: the name is a route. It is the command, then subcommand words, then
flags declared on the parent with optional literal values, then holes.

- **The same name twice** in one block or module merges symmetrically into readings of the same
  declaration (order does not matter). Both stay live until the input rules one out: `ps` BSD vs
  UNIX syntax, `sudo` running a command vs `sudo -e` editing files, a `--help` reading. A module's
  `export extern main` may be written twice the same way. A nested block's extern shadows instead of
  adding a reading.
- **Subcommands and `@global`**: `"git switch"`, `"tmux new-window"`. Parent options written before
  the subcommand route to it (`git -C repo switch`). Parent options are inherited *after* a
  subcommand only when opted in with `@global` (all parent flags) or `@global [--flag -f]` (named
  parent flags); a subcommand that redeclares an inherited spelling shadows the parent's copy.
- **Flag-keyed sections**: `"iptables -m state"`, `"iptables -p tcp"`. The flag must be declared on
  the parent (a typo is `RouteFlagNotDeclared`). A section opens when its flag has that value; it
  stays open, and its flags join the parent's. With `@last-wins [-m]` on the parent, a later `-m`
  closes the earlier section. The literal values in section names are offered for the flag
  (`iptables -m ⌶` offers `state`).
- **Type-scoped sections**: `"ff-output -f mp4"` opens inside an instance of the type
  `ff-output` when that instance has `-f mp4`. The flag must be declared in the type's sequence.
  Sections open in every branch of the type that repeats flags.
- **Holes and `--` in a name**: `"git checkout <branch: string@git-refs.name>"` and `"git checkout --"`
  are readings of `git checkout` whose route ends in a positional, or in `--`.
- **Groups mixing flags and positionals**: `(--from-file(-f): path | filter: jq-filter)` splits the
  extern into one reading per branch. The split is bounded at 64 readings; a group with more
  branches than the remaining budget stays whole and is enforced by its cardinality.

Readings are ruled out by an unknown option, an extra word, a value its sequence cannot read, a
broken rule, or a value written elsewhere on the line (not at the cursor) that its `const` table,
or rows a provider already gave in the call's directory, does not contain. Providers are never
run to check a written value. If every reading is ruled out, all of them answer. A reading whose
joins leave nothing is dropped when another one offers something. Readings that answer alike are
merged; otherwise answers are labelled by reading (`reading 1 of 2` in `completion why`).

### Rules are cardinality

| Intent | Write |
|---|---|
| exactly one | `(--create \| --extract \| --list)` |
| at most one | `(--create(-c): string \| --detach(-d))?` |
| at least one | `(-e: string \| -f: path)+` |
| last one wins | `--[no-]track`, or `(--a \| --b)*` |
| stands alone | a second reading: `extern tar [(--help \| --version)]` |

A branch with several flags counts every one: in `((--a --b) | --c)?`, `--a` excludes `--c`
and `--c` excludes both. `@at-most-one [--oneline --format]` is sugar for overlapping conflict
sets; `@requires [--a] [--b]` requires at least one flag from the second list whenever any flag in
the first list is present; `@last-wins [-m]` makes a repeatable section opener replace the earlier
section. All rule attributes may name only declared spellings. Every rule is labelled with its
source text, so `completion why` says `blocked=--detach by=(--create(-c): string | --detach(-d))?`.

### Attributes

| Attribute | On | Meaning |
|---|---|---|
| `@alias [neww]` | extern | Other names of a subcommand. |
| `@prefix` | extern | Unique prefixes of long options and subcommand words bind (`tmux new-w`). |
| `@no-terminator` | extern | `--` is an ordinary word. |
| `@expand PROVIDER` | extern | Expand the first word after the command through a provider (git aliases), then route the expansion. A word that is a subcommand's `@alias` is not expanded. |
| `@bundle` | extern | The first word is a bundle of letters (`tar xbf 20 archive.tar`); letters that take values take the next words, in order. |
| `@global`, `@global [-n --context]` | extern | Opt parent flags into inheritance by descendant subcommands (all flags, or only those listed). |
| `@at-most-one [...]`, `@last-wins [...]` | extern | Exclusion and section-replacement rules; see above. |
| `@requires [when...] [needs...]` | extern | Giving any flag in the first list requires at least one flag in the second. |
| `@refresh …` | def | When a provider's rows go stale; see [Refresh](#refresh-and-the-cache). |

Extern-only attributes on a `def`, and `@refresh` on an extern, are parse errors.

### Sources

What follows `@`:

| Source | Meaning |
|---|---|
| `@[a b c]`, `@"cmd"` | A list of words, as in an ordinary signature. |
| `@$table`, `@$table.column` | A `const` table (or a `const` list of scalars). |
| `@provider`, `@provider.column` | A `def` whose output is a list or a table. |
| `@hosts` `@users` `@groups` `@signals` `@processes` `@env` | Builtin tables. A builtin name is not hidden by an extern of the same name (`string@env` inside `extern env`). |
| `@cwd` | On a `directory` hole: paths later in the call (and in its subcommands) are completed relative to it (`tar -C dir`, `git -C repo add`). |
| `@none` | No values: the hole is typed but not completed. |
| `@command`, `@(command --until [";"] --placeholder "{}" --repeat --lazy)` | The rest of the line is a command line. |
| `@(argv-of CMD --split ",")` | The word is `CMD`'s command line, split at `,` (as `list<CMD>`). |
| `@(script sh)` | The word is shell code. |
| `@remote`, `@(remote destination)` | The rest is a command run on the host the hole `destination` names. |
| `@(labels NAME)`, `@(labels NAME --declare)`, `@(labels NAME --consume)` | A ledger: labels declared elsewhere on the line, minus those consumed (ffmpeg filter-graph stream labels). |

**Columns.** `@source.column` offers that column; the other columns show beside it in the menu,
`description` as the description. `@source` alone, in an extern written in the language, offers
the only column, else the column named like the hole, else `value`: a classic custom completer's
list of strings, `{value, description}` records or `{completions: …}` record work unchanged.
Lists of scalars become a `value` column; records' fields become columns; cells are coerced to
text, and a missing cell is empty.

**Fixed columns.** `@source.column(k: v, …)` keeps only rows whose `k` is `v`:
`@git-refs.name(kind: branch)`.

**Implicit joins.** A source's column named like another key of the same declaration (a hole, a
flag's long name, a flag value's source column, a record key) filters the rows to the values
written there, anywhere on the line, before or after the cursor. Equality and list membership
are one test (`ps -u alice,bob -p ⌶`). Keys compare with `-` and `_` alike. Inline sequences
join with the whole extern; a named `type`'s holes join only within its own reading; a nested
sequence at the cursor joins with every reading of the word around it. Columns the table lacks
are ignored. `completion why` prints each join (`join=ff-codecs.codec where stream=v, ext=webm rows=1`).

**Provider parameters.** Outer values reach a provider only through its parameters. A
positional or flag of the provider binds by name to a hole or option of the current reading, of
the call, or of an ancestor route (`--profile` written before `databricks clusters start`). A
provider flag binds by its long name or its short letter, so `def panes [--socket(-L): string]` is
bound by tmux's `-L`. A list parameter gets every value written, a scalar the last. A parameter
nothing in the declaration can bind is `UnboundProviderParameter`. Three parameter names are
reserved for the engine:

| Parameter | Gets |
|---|---|
| `token: record` | The word being completed (`text`, span). A provider that declares it filters its own rows: the router does not prefix-match them, and a `-`-led word reaches it. |
| `place` | The call's words and the cursor's position among them. |
| `buffer: string` | The whole line. |

Composition is ordinary Nushell: providers parse CLI output with `from json`, `parse`,
`split column`, `detect columns`, `open`, and combine with `join`. A provider's declared output
type (`: nothing -> table<name: string, kind: string>`, or `list<record<…>>`) lets the parser
check `.column` and fixed keys (`UnknownSourceColumn`) and the types of joined holes
(`JoinTypeMismatch`), and lets editors complete column names. An undeclared output is not
checked.

### Delegation

- `...command: string@command`: the rest of the line is a command line of its own, completed,
  routed and highlighted from its first word. `sudo find . -⌶` completes find.
- `(command --until [";" "+"] --placeholder "{}")`: a command that ends at one of those words
  (find's `-exec`). In a type, `-exec: string@(command --until [";" "+"])` reads every word up to
  the terminator as the command's and offers the placeholder word (`{}` automatically when
  `--until` contains both `";"` and `"+"`, or a multi-word terminator like `"{} +"`, or explicitly
  via `--placeholder`) alongside the terminators. Required literals and closing delimiters (`)` /
  `}`) are likewise offered directly even when only a single candidate is possible.
- `(command --until [";"] --repeat)`: a list of commands of the same head (tmux's `neww ; split-window`).
  The leading options of the line apply to each command (`tmux -L sock neww ; split-window -t ⌶`
  asks the provider with `-L sock`).
- `(command --lazy)`: the wrapper's known options still bind after its positionals.
- `list<CMD>` and `(argv-of CMD --split S)`: a word holds another command's arguments.
- `string@(script sh)`: a word of shell code.
- `string@(remote destination)`: the command runs on a remote host. Completion never offers local
  files there. The world is keyed by the `host` the destination's sequence binds (`bob@staging:22`
  is `staging`), and answers only when that destination is admitted with `completion admit`;
  otherwise the section says `world-unresolved` and falls through to the extern's fallback
  completer if it has one (std's `ssh` keeps `@complete ssh-remote`).
- `@expand PROVIDER`: the provider is handed `word` if it declares it and answers with a string, a
  list of words, a record by name, or a table of `name`/`expansion` (or its first two columns).

## Syntax reference

```text
extern NAME [ ELEMENT … ]                 NAME: "cmd sub… (FLAG VALUE?)… (<hole: T>)… (--)?"
type NAME = SEQUENCE | SEQUENCE …          or  type NAME = TYPE@SOURCE

SEQUENCE   := [ ELEMENT … ]
ELEMENT    := "literal" | name: TYPE | TYPE | ( ALT ) | ( ALT )? | ( ALT )* | ( ALT )+
            | $name | FLAG | --                                    (separated by spaces, commas or newlines)
ALT        := ELEMENT … ( | ELEMENT … )*
TYPE       := int | string | path | directory | glob | bool | …   (Nushell shapes)
            | ws | text | quoted | TYPENAME | SEQUENCE
            | list<TYPE> | list<EXTERN> | record<k: TYPE, …>
            | TYPE@SOURCE
REST       := ...name: TYPE
FLAG       := SPELLING MARKERS (: VALUE)?
SPELLING   := --long(-s) | --long | -s | -long | +x | /X | --[no-]long
            | -X<name> | -X<name: TYPE> | "QUOTED SPELLING"
MARKERS    := [=]? *?
VALUE      := TYPE | ...TYPE | [name: TYPE, …]
SOURCE     := [words] | "cmd" | $const(.col)? | provider(.col)?((k: v, …))?
            | hosts | users | groups | signals | processes | env | cwd | none
            | command | remote
            | (command --until [..] --placeholder WORD --repeat --lazy) | (argv-of CMD --split S)
            | (script SH) | (remote HOLE) | (labels NAME --declare|--consume)
```

| Attribute | Arguments |
|---|---|
| `@refresh` | `once`, `live`, a duration (`30sec`), `--watch [paths]`; a duration and `--watch` combine. `live --watch` is an error. |
| `@alias` | `[names]` |
| `@expand` | a provider |
| `@global` | none (all flags), or `[spellings]` |
| `@at-most-one`, `@last-wins` | `[spellings]` |
| `@requires` | `[when-spellings] [needed-spellings]` |
| `@prefix`, `@no-terminator`, `@bundle` | none |

`type` right-hand sides are in the language when they start with `[`, have a top-level `|`, or
contain `@` (outside quotes), or name another sequence type. A `type` that is a single `T@source`
keeps `T`'s shape and lends its source to `def` parameters of that type. Sequence types are
predeclared, so they may be used above their definition and may be mutually recursive; ordinary
aliases keep declare-before-use. `type x = a | b` spanning several lines with leading `|` is one
statement.

Declaration diagnostics (all errors): `UnknownSourceColumn`,
`JoinTypeMismatch`, `RouteFlagNotDeclared`, `UnboundProviderParameter`, `AdjacentText` (`text text`),
`InvalidSequence` (malformed sequences and spellings, such as a `$name` or `(remote NAME)` naming
no hole, an unknown `(…)` source form, or a glued spelling hole with no type), and
`ExternOnlySyntax` on a `def` that uses any of the above.

## Examples

Each block below parses as written. `⌶` marks the cursor; `→` shows what is offered. Inside
Nushell, `(`, `{}`, `;` and `#` are Nushell's own syntax, so the user writes `'('`, `'{}'`, `';'` and
`'#{…}'`; the extern reads the quoted words like any others.

### ssh

```nu
def ssh-hosts []: nothing -> table<user: string, host: string> {
  open ~/.ssh/config | lines | parse --regex '^\s*Host\s+(?<host>[^*\s]+)' | insert user $env.USER
}
type ssh-target = [(user: string@ssh-hosts.user "@")? host: string@ssh-hosts.host (":" port: int)?]
extern ssh [
  destination: ssh-target
  -J: list<ssh-target>
  -o*: record<ControlMaster: string@[yes no ask auto autoask], Compression: bool, IdentityFile: path>
  -i*: path, -p: int, -v*
  ...command: string@(remote destination)
]
```

```text
ssh alice@⌶                    → hosts with user alice
ssh ⌶                          → users and hosts (either may begin the word)
ssh -o Contr⌶                  → ControlMaster=
ssh -o ControlMaster=a⌶        → ask auto autoask
ssh -J bob@staging,alice@⌶     → alice's hosts (each list item joins within itself)
ssh -o Compression=yes -p 22 -⌶ → -o again, but not -p
ssh bob@staging:22 git ch⌶     → git's subcommands from its extern, no local files,
                                 once `completion admit staging` (world keyed by host)
```

### tmux: formats, targets, command lists

```nu
def tmux-variables [] { [pane_current_command pane_id session_name window_index window_name] }
type tmux-format = [(text | "#{" tmux-expr "}")*]
type tmux-expr = string@tmux-variables
               | ["#{" tmux-expr "}"]
               | ["?" tmux-expr "," tmux-format "," tmux-format]
               | [("==" | "!=") ":" tmux-expr "," tmux-expr]

def tmux-panes [--socket(-L): string] {
  let socket = if $socket != null { [-L $socket] } else { [] }
  ^tmux ...$socket list-panes -a -F "#{session_name}\t#{window_index}\t#{pane_index}\t#{pane_title}"
  | lines | split column "\t" session window pane description
}
type tmux-target = [session: string@tmux-panes.session (":" window: string@tmux-panes.window ("." pane: string@tmux-panes.pane)?)?]

@prefix
extern tmux [-L: string, ...commands: string@(command --until [";"] --repeat)]
@alias [neww]
extern "tmux new-window" [-d, -t: tmux-target, -F: tmux-format]
extern "tmux split-window" [-h, -t: tmux-target]
```

The `["#{" tmux-expr "}"]` branch is what lets a condition be a nested format: `#{?#{==:…},a,b}`.

```text
tmux neww -F "#{?#{==:#{pane_c⌶"     → pane_current_command
tmux neww -t work:⌶                  → windows of session work
tmux new-w -⌶                        → -F -d -t            (@prefix)
tmux neww -d ';' split-window -⌶     → -h -t
tmux -L sock neww ';' split-window -t ⌶ → sessions of socket sock
```

### find

```nu
type find-expr = [find-term (("-o" | "-a")? find-term)*]
type find-term = ["!" find-term] | ["(" find-expr ")"] | [-name: glob] | [-type: string@[f d l]]
               | [-newer: path] | [-exec: string@(command --until [";" "+"])] | [-print] | [-delete]
extern find [...start: path, ...expr: find-expr]
```

```text
find . -ty⌶                          → -type
find . -type ⌶                       → d f l
find . '(' -name x -o -⌶             → -delete -exec -name -newer -print -type
find . -exec l⌶                      → commands (the rest up to ';' or '+' is a command line)
find . -exec ls ';' -⌶               → find's expression again, -o included
```

### ffmpeg: codecs joined with the output file

```nu
@refresh once
def ff-encoders [] {
  ^ffmpeg -hide_banner -encoders | lines | skip until {|l| $l =~ '^ -+$' } | skip 1
  | parse --regex '^ (?<k>[VAS])\S+ (?<codec>\S+)\s+(?<description>.*)$'
  | insert stream {|r| {V: v, A: a, S: s} | get $r.k } | reject k
}
const ff_containers = [[ext codec]; [webm libvpx-vp9] [webm libopus] [mp4 libx264] [mp4 aac] [mp3 libmp3lame]]
@refresh once
def ff-codecs []: nothing -> table<ext: string, stream: string, codec: string, description: string> {
  ff-encoders | join $ff_containers codec
}

extern "ff-output -f mp4" [-movflags: string@[faststart frag_keyframe]]
type ff-output = [
  ("-c:<stream: string@[v a s d]>": string@ff-codecs.codec | -f: string@[mp4 webm mp3])*
  out: [text "." ext: string@ff-codecs.ext]
]
extern ffmpeg [-i*: path, -y, ...outputs: ff-output]
```

```text
ffmpeg -i in.mkv -c:⌶                  → a d s v
ffmpeg -i in.mkv -c:v ⌶ out.webm       → libvpx-vp9      (stream=v, ext=webm from the right)
ffmpeg -i in.mkv -c:a ⌶ my.song.mp3    → libmp3lame      (text reads to the last dot)
ffmpeg -i in.mkv out.⌶                 → mp3 mp4 webm
ffmpeg -i in.mkv -f mp4 -mov⌶          → -movflags       (section scoped to this output)
ffmpeg -i in.mkv -f webm -mov⌶         → nothing
```

### git: refs, rules, aliases, the `--` reading

```nu
@refresh --watch [.git/HEAD .git/refs .git/packed-refs]
def git-refs []: nothing -> table<name: string, kind: string, description: string> {
  ^git for-each-ref --format '%(refname:short)%09%(refname)%09%(subject)'
  | lines | split column "\t" name ref description
  | insert kind {|r|
      if ($r.ref | str starts-with refs/heads/) { 'branch' } else if ($r.ref | str starts-with refs/tags/) { 'tag' } else { 'remote' }
    }
  | select name kind description
}
def git-aliases [] {
  ^git config --get-regexp '^alias\.' | lines | parse 'alias.{name} {expansion}'
}

@expand git-aliases
extern git [-C: directory@cwd, --version]
extern "git switch" [branch?: string@git-refs.name(kind: branch), (--create(-c): string | --detach(-d))?, --[no-]track(-t)]
extern "git checkout" [branch?: string@git-refs.name, --force(-f)]
extern "git checkout --" [...files: path]
```

```text
git switch ⌶            → branches only (fixed column kind: branch)
git checkout ⌶          → branches, tags and remotes; or, after `--`, files
git co m⌶               → refs, through the alias co = checkout
git -C repo switch d⌶   → refs of repo
git switch -c x --⌶     → --no-track --track      (--detach is blocked by the group)
```

The rows are kept until `.git/HEAD`, a file under `.git/refs`, or `.git/packed-refs` changes,
relative to the directory the provider ran in.

### iptables: flag-keyed sections

```nu
def ipt-chains [] { [[table chain]; [filter INPUT] [filter OUTPUT] [nat PREROUTING]] }
extern iptables [--table(-t): string@ipt-chains.table, --append(-A): string@ipt-chains.chain, --match(-m)*: string, --protocol(-p): string]
extern "iptables -m state" [--state: list<string@[NEW ESTABLISHED RELATED INVALID]>]
extern "iptables -m comment" [--comment: string]
extern "iptables -p tcp" [--dport: int, --sport: int]
```

```text
iptables -t nat -A ⌶                   → PREROUTING          (joined by --table)
iptables -m ⌶                          → comment state       (from the section names)
iptables -m state --state NEW,⌶        → ESTABLISHED INVALID NEW RELATED
iptables -p tcp --dp⌶                  → --dport
iptables --dp⌶                         → nothing
iptables -m state -m comment --⌶       → --state and --comment (with @last-wins [-m]: --comment only)
```

### ps: two readings

```nu
def procs [] {
  ^ps -axo pid=,user=,comm= | lines | str trim | parse --regex '(?<pid>\d+)\s+(?<user>\S+)\s+(?<name>.*)'
}
extern ps [-e, -f, -u: list<string@procs.user>, -p: list<int@procs.pid>]
extern ps [bundle: [(string@[a u x e f l w])+], ...pids: int@procs.pid]
```

```text
ps -u alice -p ⌶        → alice's pids             (UNIX reading; -u joins by user)
ps -u alice,bob -p ⌶    → alice's and bob's pids
ps aux ⌶                → every pid                (BSD reading)
ps au⌶                  → x and the other letters
ps -⌶                   → -e -f -p -u              (completion why: reading 1 of 2)
```

### jq: a parameter bound right of the cursor

```nu
def jq-keys [file?: path] { if $file == null { [] } else { open $file | columns | wrap key } }
type jq-filter = [ws "." key: string@jq-keys]
extern jq [--raw-output(-r), filter: jq-filter, file?: path]
```

```text
jq .⌶ data.json         → the keys of data.json   (file binds the provider's parameter)
jq -r .⌶ 'other.json'   → the keys of other.json
```

`open` is traced, so the rows stay fresh until `data.json` changes.

### databricks: a JSON provider joined by `--profile`

```nu
def dbx-profiles [] { open ~/.databrickscfg | lines | parse '[{name}]' }
def dbx-clusters [--profile: string]: nothing -> table<cluster_id: string, cluster_name: string, state: string> {
  let profile = if $profile != null { [--profile $profile] } else { [] }
  ^databricks clusters list --output json ...$profile | from json | select cluster_id cluster_name state
}
extern databricks [--profile(-p): string@dbx-profiles.name, --output(-o): string@[text json]]
extern "databricks clusters start" [cluster_id: string@dbx-clusters.cluster_id(state: TERMINATED)]
```

```text
databricks -p ⌶                                → profiles
databricks --profile work clusters start ⌶     → terminated clusters of profile work
databricks -p work clusters start ⌶            → the same (bound through the short flag)
```

The provider runs an external command, so without `@refresh` its rows are fresh for 2 seconds,
then shown stale while they are fetched again.

### cargo: `+toolchain`

```nu
def cargo-toolchains [] { ^rustup toolchain list | lines | parse --regex '^(?<value>\S+)' }
def cargo-bins [] {
  ^cargo metadata --format-version 1 --no-deps | from json
  | get packages.targets | flatten | where ("bin" in $it.kind) | select name
}
extern cargo [+<toolchain>: string@cargo-toolchains, --verbose(-v)]
extern "cargo run" [--bin: string@cargo-bins.name, --release]
```

```text
cargo +n⌶                     → toolchains starting with n
cargo +nightly run --bin ⌶    → the package's binaries
cargo -⌶                      → --verbose -v
```

### kubectl: `kind/name`

```nu
def kube-resources [--namespace: string] {
  let namespace = if $namespace != null { [--namespace $namespace] } else { [] }
  ^kubectl get all --output json ...$namespace | from json | get items
  | each {|item| {kind: ($item.kind | str downcase), name: $item.metadata.name} }
}
type kube-ref = [kind: string@kube-resources.kind "/" name: string@kube-resources.name]
extern kubectl [--namespace(-n): string@[default kube-system]]
extern "kubectl get" [resource: kube-ref]
```

```text
kubectl get ⌶                     → kinds
kubectl get pod/⌶                 → pod names           (joined by kind in the same word)
kubectl -n kube-system get pod/⌶  → pods of kube-system (namespace binds the parameter)
```

### dd: a record rest

```nu
extern dd [...ops: record<if: path, of: path, bs: string@[512 1K 4M], status: string@[none noxfer progress]>]
```

```text
dd ⌶                → bs= if= of= status=     (inserted without a trailing space)
dd if=x status=⌶    → none noxfer progress
```

### env: assignments before a command

The shipped `env` wrapper reads an optional lone `-` (an empty environment, as `-i`) and
`NAME=value` words before its command:

```nu
extern env [
  ("-")?
  ...env: [name: string@none "=" text]
  --unset(-u): string@env
  --chdir(-C): directory@cwd
  ...command: string@command
]
```

```text
env HOME=1 git ch⌶    → git's subcommands (the command starts at git)
env -u ⌶              → environment variables
env -i - A=1 gi⌶      → programs
env -⌶                → env's options and the lone -  (a literal spelled with a dash is
                        offered only once a dash is typed)
```

## Editor support

### Highlighting specs

`nu-parser`'s `flatten.rs` cuts an extern's name and body, a `type`'s right-hand side (`Expr::TypeAlias`),
and the extern attributes directly from AST spans (with zero byte re-lexing) into existing `FlatShape`s,
so themes need no new keys:

| Part | Shape |
|---|---|
| a literal, a route's words, a section's flag value, a column, a fixed `(k: v)` | `String` |
| a flag's spelling (with its quotes) and short form, a route's flags, `--` | `Flag` |
| `\|` between alternatives | `Pipe` |
| `? * +` after a group, `[no-]`, `[=]`, a flag's `*`, the `@` of a source | `Operator` |
| `$name` | `Literal` |
| a provider after `@` | `InternalCall` |
| a `const` table `@$t` | `Variable` |
| a builtin source, a `(command …)` form's head | `Keyword` |
| the words of `@[a b]` | `String`, the brackets `List` |
| everything else: brackets, names, colons, types | `Signature` |

The parts are sorted, do not overlap, and cover the expression. The `Signature` parts are what
the REPL already cuts into names, types and operators. `def` signatures are unchanged.

### Highlighting command lines

`nu-parser` exposes `flatten_block_with_externs(working_set, block) -> FlattenedBlock`, shared by
both `nu-cli`'s REPL highlighter and `nu-lsp`'s semantic tokens. Each call whose head matches a
declared family (in active overlays or the hidden fallback wrapper overlay) is routed through
`nu_completion::highlight`:

- route words and nested command names (`find` in `sudo find`, `rm` in `-exec rm '{}' +`) are
  painted as `FlatShape::Subcommand` (or external/internal command head);
- option spellings, glued spellings' leading literals (`-c:`, `-Wl,`) and sequence flags as
  flags; an attached value's `=` as an operator;
- alphanumeric sequence literals (`-o`, `if=`) as keywords, punctuation literals (`@`, `:`, `#{`,
  `,`, `!`), `--` and command terminators (`;`, `+`) as operators;
- holes' values by type (string, int, bool, path, directory);
- unnamed free text and `text` stay unpainted.

Pieces are mapped inside quotes, so `'#{?#{==:#{pane_current_command},vim},a,b}'` is painted inside
its quotes, and the bracket pairs a sequence writes (`#{`…`}`, find's `'('`…`')'`) are returned in
`FlattenedBlock::brackets` for the REPL's matching-bracket pairs.

The pass is syntax only. The `ParserCatalog` it gets forwards overlay families and type aliases and
nothing else, so no provider, expansion, kept-rows lookup, world lookup or system table is consulted,
and no user code runs. Each call has a 5 ms budget (`highlight::BUDGET`), checked inside the Earley
chart every 1024 items; past it the call keeps the colouring it would have without declarations. Only
one reading is painted: the first that what is written does not rule out (checked against `const`
tables only). On a line being typed, words past what parses are left alone, and an unclosed bracket
pairs with nothing.

### Status-line signature help

`nu-cli`'s REPL status line (`status_line.rs`) reads declared extern calls directly from their
`ExternDecl` readings via `Router::describe_at` (syntax only, never running providers or hooks) and
never falls back to `KnownExternal`'s lazily projected `Signature`:

- shows the active slot under the cursor with its name, resolved type name, and description,
  followed by remaining positional slots;
- drills into sequence-typed words (`ssh bob@` -> `destination: <host: string>`) and wrapped
  delegated commands (`sudo git annotate HEAD~1 ` -> `<file: path>`);
- shows concise alternative readings separated by `│`, flag value slots (`-t <target-session>`),
  or declared options when no positionals remain;
- anchors the rendered status row directly under the cursor or pipeline element it describes,
  including inside closures, `try` blocks, nested pipelines, and multiline prompts.

### Completion while writing specs

The cursor reader (`nu_parser::cursor`, `Wants::Spec(SpecPart)`) recognises positions inside an
extern body, an extern name or a `type` right-hand side, and `nu-cli`'s `completions/language.rs`
answers them:

| At | Offers |
|---|---|
| `string@git-r⌶` | custom commands and builtin sources; `@$mo⌶` offers `const` tables |
| `string@git-refs.⌶` | the provider's declared output columns, or a `const` table's columns |
| `string@git-refs.name(k⌶` | the same columns, as keys to fix |
| `string@$modes.name(kind: ⌶` | the values of that column of a `const` table |
| `extern "iptables -⌶` | the parent's flags, over all its readings |
| `[to: ssh-t⌶`, `list<ssh-⌶` | type names: builtin shapes, `ws`/`text`/`quoted`, visible aliases |

### LSP

- **Hover** on a type shows its written right-hand side with referenced aliases expanded once,
  whether it reads characters or words, and whether it is ordered or any-order. On a source: its
  kind, its `table<…>` schema, the offered column and fixed cells, and the joins inferred (the
  declaration's keys that are also columns). On a route: subcommand, section and what opens it,
  or type section. On a flag: its spellings and markers.
- **Go to definition** from a source to the provider or `const`, from a type name to its `type`
  statement, from a section's flag to the parent's spelling.
- **Semantic tokens**: both specs and declared calls come straight from
  `nu_parser::flatten_block_with_externs` (commands and subcommands FUNCTION, flags PARAMETER,
  keywords KEYWORD, operators OPERATOR, ints NUMBER, variables VARIABLE, other values STRING).
  Tokens are sorted and overlaps dropped (first wins) before delta encoding.
- **Diagnostics** are the parser's language errors listed under the syntax reference.

## Refresh and the cache

Providers and value completions share one cache, the session's `TableCache`, owned by `nu-cli`
and kept in the engine state's completion store, so the line editor and the `completion` commands
see the same rows.

**Keys.** A source is kept by `SourceKey`: what it is (the provider's name plus a hash of its body
and parameter names and shapes, or `pipeline <text>` for a value completion), the values bound to
its parameters (and, for providers that declare `token`, `place` or `buffer`, what those hold),
the directory it runs in (the call's `@cwd` directory, else the working directory), and a
signature of the environment (string and list variables, hashed order-independently, minus `PWD`,
`OLDPWD`, `CMD_DURATION_MS` and `LAST_EXIT_CODE`; plus the config epoch).

**Policies** (`Refresh`):

| `@refresh` | Policy |
|---|---|
| `once` | Kept until the key changes. |
| `live` | Never kept from one request to the next; a run serves only the requests that wanted it. |
| `30sec` | Stale that long after it was fetched. |
| `--watch [paths]` | Stale when one of the paths changes (relative to the directory the provider ran in). May be combined with a duration. |

Without `@refresh`, a provider whose body (looked through custom commands four deep) only
computes, uses constants, or reads with `open`, `ls` and `glob` is `once`; anything that runs an
external command or a builtin that reads the system rather than files (`ps`, `sys`) gets a 2 s
time-to-live. `const` tables never change until the declarations are reloaded.

**Traced reads.** While a source runs, `open` records each file, `ls` the directory it lists (or
each pattern's glob-free base), `glob` its base. Plain reads stamp shallowly (a directory's own
entries); `**` or `*/x` globs and `--watch` paths stamp deeply, at most 2048 entries. A change to a
stamped file makes the rows stale under every policy. A run that reads more than 64 files is not
traced at all and gets the 2 s time-to-live. Stamps are taken and checked outside the cache's lock.
Tracing costs nothing outside completion runs.

**States.** A lookup finds the rows `Fresh`, `Stale`, `Invalidated`, or `Missing` (and `Live` rows
are reported as such):

- fresh rows are offered at once;
- TTL-expired `Stale` rows are offered at once while a background run fetches them again
  (`refreshing`, stale-while-revalidate);
- `Invalidated` rows (a watched or traced file changed) start a refresh and wait up to the 100 ms
  foreground budget so fast providers return fresh rows on the very next keystroke, falling back to
  the invalidated rows only if the run exceeds that budget;
- missing rows start a run that the request waits 100 ms for. Past that, the request is answered
  without them, the run goes on, and the completer answers again when it finishes (up to four
  more times per request, looking for a newer request every 50 ms), so late rows stream into the
  open menu.

**Provider isolation.** Providers are evaluated non-interactively: `is_interactive` is cleared,
shell hooks (including `command_not_found` and `pre_execution`) are disabled, stdin is closed, and
stray stdout/stderr are discarded while only the pipeline's return value is collected. A missing
external command simply yields an empty result and can never prompt or write to the terminal.

A failure is asked again after 2 s at the latest. `completion why`, `preview` and `inspect`, and
blocking completion from scripts, are patient: they wait up to 10 s.

**Runs.** One run per key at a time, each on its own thread, at most 32 provider evaluations at
once. A shared deadline thread stops runs past 10 s (`RUN_LIMIT`). Each lookup belongs to a
request: the line editor's requests supersede each other, and when a new one begins, runs that
no newer editor request wants and no script request waits for are cancelled through the
interrupt signal of the evaluation. Script requests never cancel anything. Up to 256 sources are
kept; the least recently used goes first. Provider values are clipped like value-completion
data.

**`completions.cache_size = 0`** keeps nothing across requests: every source behaves as `live`.

**Value completions** (`ls | where name == ⌶`, `open data.json | get ⌶`, `$rows | where type ==
⌶` after `let rows = (ls)`) use the same cache with the user's own pipeline as the provider. Since
nothing asked for it to run, the pipeline is vetted on its parse first: only builtins on an
allow-list, aliases and custom commands looked through to bodies held to the same rule, no
closures, external commands, redirections or assignments, `open` of one local file of a literal
name under 1 MiB, and the `Purity` the parser computes. The run is bounded (2000 rows, 100 000
cells) and its policy comes from the same rules as a provider's, so `ls | where name == ⌶` sees a
new file and `open data.json | get ⌶` sees rewritten keys.

## Contracts and limits

| Limit | Value | Where |
|---|---|---|
| Highlighting one call | 5 ms, then today's colouring | `highlight::BUDGET` |
| Foreground wait for a missing source | 100 ms (10 s for scripts and the `completion` commands) | `tables::FOREGROUND`, `host::budget` |
| A source run in all | 10 s | `tables::RUN_LIMIT` |
| Untraced, failed or external-command sources | fresh for 2 s | `tables::UNTRACED_TTL` |
| Concurrent provider evaluations | 32 | `declared::PROVIDER_LIMIT` |
| Kept sources | 256, LRU | `refresh::CAPACITY` |
| Traced reads per run | 64, else untraced | `refresh::TRACED_READS` |
| Entries stamped per watched directory | 2048 | `refresh::DIRECTORY_ENTRIES` |
| Streamed re-answers per request | 4, polled every 50 ms | `completer::STREAMED`, `STREAM_SLICE` |
| Readings from mixed groups | 64 per extern | `call_view::BODY_VARIANTS` |
| Readings reported per parse or candidate | 32 | `earley::MAX_READINGS` |
| Chart items per parse | 200 000, then `Overflow` | `earley::MAX_ITEMS` |
| Input per parse | 4096 bytes of a word, or words of a line | `earley::MAX_INPUT` |
| Rows of a table | 4096 | `table::MAX_ROWS` |
| Nested command lines | 8 deep | `router::MAX_DEPTH` |
| Provider bodies inspected for the default policy | 4 deep | `tables::BODIES` |

Contracts:

- Providers should be read-only. Completion runs a provider named by an extern without asking,
  as custom completers are run; it may run it on any keystroke, cancel it, or run it again in the
  background. Use `@refresh` to bound how often.
- Highlighting never runs a provider, an expansion, a system lookup or any other user code, and
  never reads the cache.
- Values written elsewhere on the line are checked only against `const` tables and rows a
  provider already gave (read without touching the LRU order or starting a run). Tables with
  parameters or without a column are never checked.
- Completion never offers local files for a remote command, and answers a remote world only for
  an admitted destination.
- Providers run isolated from interactive hooks, stdin, and terminal output so a missing binary or
  command hook can never prompt or pollute the completion menu.
- Every `extern` goes through the single `ExternDecl` engine; a user `extern` of the same head
  shadows a shipped wrapper in the hidden fallback overlay, and `hide` / overlay changes take
  effect immediately without cache invalidation.

## Debugging

| Command | Shows |
|---|---|
| `completion why <line> --cursor N` | Line by line: the readings (`reading 1 of 2`), sections opened, the joins applied with row counts, rules that blocked flags and by which group, the verdict of each section (`no-match`, `join-empty`, `refreshing`, `world-unresolved`, deferred paths or command lines), and `source: <provider> (fresh\|stale\|refreshing\|live)`. |
| `completion preview <line> --cursor N` | Each offer and the line it would produce, with its source's refresh state. |
| `completion inspect <line> --cursor N` | A record: `matched`, `offers` (value, insert, description, replace range), `sections` (owner, part, verdict, count, notes, source, refresh), and `cache`: every kept source with freshness, policy, age and watched files. |
| `completion check` | Every extern in scope, each reading's slots and rules, and every kept source with its refresh summary. |
| `completion admit <destination> [world] [--deny]` | Map a remote destination to a completion world, or deny it. |

All of them read the whole line, including text right of the cursor, as the line editor does.
They run as script requests: they wait for sources and never cancel the line editor's runs.

```nu
completion why 'ffmpeg -i in.mkv -c:v  out.webm' --cursor 22
completion inspect 'git switch ' | get cache
```

## Remaining gaps

- **Reads of external commands are not traced.** A provider that runs `^git` or `^kubectl` is
  fresh for 2 s unless it says `@refresh`; `--watch` is the way to tie it to files.
- **No prefetch.** Sources are run when a request needs them, never ahead of time.
- **Highlighting paints one reading**: the first that what is written does not rule out, by
  syntax and `const` tables only. Values are not checked against provider rows.
- **Script and remote tails paint only their command word.** A lazy command's known wrapper
  options inside its tail are painted as words of the nested command.
- **A line using an `@expand` alias is not painted** (expansion would run a provider).
- **Double-quoted words with escapes** are read raw when highlighting (positions are right; escapes
  are treated as text).
- **Nushell's own syntax** (`(`, `{}`, `;`, `#`) must be quoted in command lines. A bare `{}` is a
  record expression and is painted by Nushell, not by the extern.
- **`@prefix`** applies to long options and subcommand words, not to short options.
- **LSP semantic tokens** skip individual tokens that themselves span a newline (standard LSP
  single-line token encoding); single-line tokens inside multi-line extern and type statements are
  all emitted.
- **All language diagnostics are errors**; there are no warnings yet.
- **The `sudo` terminal rule**: options such as `-e`, `-K`, `-v`, `-V` are modelled as a second
  reading and a `"sudo -e"` section, which covers `sudo -e file`; other wrappers with options that
  end the command tail need the same treatment by hand.
