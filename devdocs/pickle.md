# Pickles

A pickle is a Nushell script that has been parsed and compiled and then
saved to a file. `nu` runs it later without parsing the source again.

```nushell
pickle script.nu                       # parse and compile, write script.nupkl
pickle script.nu --output out.nupkl    # same, choosing the file
nu script.nupkl arg1 --flag            # load and run it; `def main` works as usual
run script.nupkl arg1                  # the same from a running shell
depickle script.nupkl                  # write the source files it carries back out
debug pickle script.nupkl              # what's in it, and whether this Nushell runs it
```

A pickle runs from any directory or machine without the script or the files
it `use`s or `source`s. It needs the same Nushell build that made it.

## Why the IR alone isn't enough

Nushell compiles every block to IR before running it. The parser calls the
compiler as soon as it finishes a block, and the IR ends up in
`ast::Block::ir_block`. Saving that IR looks like the obvious move. It
doesn't work, because the IR names everything by its index in a table of the
running engine:

| id | what it indexes |
| -- | --------------- |
| `DeclId` | `EngineState::decls`, the commands. `call decl 893` calls entry 893 |
| `BlockId` | `blocks`. Closures, custom command bodies and sourced files are blocks of their own |
| `VarId` | `vars`. Ids 0 to 3 are always `$nu`, `$in`, `$env` and `$ans` |
| `ModuleId`, `TypeAliasId`, `FileId` | `modules`, `type_aliases`, `files` |
| `Span` | a byte range in one address space, where every loaded file gets a slice |
| `SpanId` | `spans`, a table only IDE features read |

Those indexes change from one process to the next. Cargo features,
experimental options, `-n`, `--no-std-lib`, the plugin registry and config
files all add or remove entries, and everything after them shifts. The same
binary prints `decl 242 "ls"` or `decl 893 "ls"` depending on how it
started.

Names don't fix that. One command can have several (`use spam` adds
`spam foo` for `foo`), and a name can't tell that a command's signature
changed. `def` compiles to no IR at all. The command exists because the
parser added a `BlockCommand` to the engine.

So a pickle stores what `parse` produces: the working-set delta plus the
top-level block. The delta holds the files, variables, commands, blocks with
their IR, modules, type aliases and the scope frames that name them. Loading
recreates the same structures, and the normal evaluator runs them. There is
no second evaluator.

```text
pickle script.nu (process A)             nu script.nupkl (process B)
----------------------------             ---------------------------
parse and compile                        check header and checksum
  -> StateDelta + top-level Block        resolve imports in engine B
serialize, collecting imports            deserialize, relocating ids and spans
  -> script.nupkl                        replay into a StateWorkingSet
                                         main rename, merge_delta, eval_block
```

## Loading is linking

Loading works like linking an object file. When `pickle` starts parsing,
every engine table has a size, its base (`IdBases`). An id at or above the
base belongs to the program. The loader appends those entries in their
original order and shifts every reference by how much the table grew or
shrank, `new_base + (id - old_base)`.

An id below the base is an import, something that existed before the script
was parsed. The loader looks imports up in its own engine. One that can't be
found or doesn't match makes loading fail with a message naming it. The
loader never guesses an index.

| import | rule |
| ------ | ---- |
| commands | Found by every name the pickling shell calls them by, so `mymod foo` never links to some other `foo`. The command's shape must match too: its type, plus a 64-bit FNV-1a hash of its signature and default redirections. The hash leaves out names, descriptions, variables, defaults and completions. The parser shaped each call after the signature, deciding which argument is a closure and which flag takes a value, so a changed signature is refused even when the name matches. |
| hidden builtins | A builtin that a definition of the same name hides has no name in the shell. It keeps its own, and the loader takes the one builtin with that name and shape. |
| constants | Found by the name the shell made them visible under, like `$NU_LIB_DIRS`, which every `use` and `source` refers to. `$nu`, `$in`, `$env` and `$ans` keep their fixed ids. Captures of outside constants are dropped, since the program reads a constant from the engine it runs in. |
| modules | Only id 0, the root module of the default overlay. |
| blocks, files, type aliases | Never imports. The pickle carries all of them. |
| spans | Never imports. A span into a file outside the program, which only an expanded shell alias leaves behind, becomes `Span::unknown()`. |
| span ids | Not carried. Every one becomes `UNKNOWN_SPAN_ID`, and `Expression::span` then returns the expression's own relocated span. |

`pickle` refuses a program that refers to anything else from outside itself.

Files and blocks can't be imports because `pickle` parses standalone
(`StateWorkingSet::standalone`). `add_file` normally hands back a file the
engine already loaded, and the parser then reuses the blocks and modules it
parsed from that file. A standalone parse adds every file again, so the
pickle carries everything it parsed, std library modules included. That's
why pickles run under `--no-std-lib`. A standalone parse also doesn't find
the shell's modules by name, so `use x` loads the file or directory `x`, as
`nu script.nu` would, even when the shell already has a module named `x`.

Plugin commands link like builtins. A missing one, or one whose signature
changed, is refused at load time. A plugin that fails to start fails when
the command is called, as it would from source. The plugin's identity isn't
part of the shape, so a different plugin with a command of the same name and
shape gets accepted.

## Relocation happens inside serde

Ids and spans appear in hundreds of places: AST expressions, values,
signatures, patterns, cell paths, module maps and parser info. A hand-written
visitor would need an arm for each of about 40 `Expr` variants and every
`Value` variant, and it would miss the next field someone adds. A missed id
doesn't crash. It calls the wrong command.

So the serde impls of `Id<M>` and `Span` do the work, through a scoped
thread-local context in `nu_protocol::relocation`.

- While `pickle` writes the body, an `ImportCollector` records every id
  below its base. It doesn't change what gets written.
- While the loader reads the body, an `IdRelocator` shifts the program's own
  ids and spans and maps imports through a table it built from the linkage.
  An import it can't map, or an own id past the table sizes the linkage
  gives, is a decode error.
- Everywhere else, like the plugin protocol and `view ir --json`, there's no
  context. The hooks read one atomic counter and do nothing, and the wire
  format is unchanged.

`ParserInfo`, the value a `push-parser-info` instruction carries, is typed,
so its ids go through the same hooks. Only the file paths in it get a pass
of their own (see "Portability").

A new kind of engine table needs an `IdKind`, an `IdBases` field, an
`IdMarker` impl for its id and a table in the pickle's `Body`. Without the
`IdMarker` impl, the serde derives on `Module` and `OverlayFrame` don't
compile, which is the point.

## What a pickle stores

- **Sources.** Every file the program parsed is embedded with its span
  range, so errors show source and relocating a span is a constant offset.
- **Commands** as `PickledDecl`, because `Box<dyn Command>` doesn't
  serialize. It covers what a parse can create. `Custom` keeps the
  signature, body, attributes and examples and is rebuilt with
  `Signature::into_block_command`. `Extern` is rebuilt as a `KnownExternal`
  with its `@structured` attribute. `Alias` takes its target from the
  relinked command, and since an alias can't see later definitions, one
  pass in id order works. Anything else, like a plugin command from
  `plugin use`, makes `pickle` refuse.
- **Blocks without their AST.** Evaluation runs IR, and only `explain` reads
  a compiled block's AST. The exception is the blocks a parse-time value
  needs (see "Portability"). Subexpressions and keyword bodies have no IR of
  their own, since the compiler inlines them into their parent's.
- **Each block's local names** beside it (`PickledBlock`). The parser keeps
  the names a block defines, and those of the `if` and `for` bodies inlined
  into it, in `Block::scope_bindings` and `IrBlock::scope_regions`. `scope`
  lists them, and `run` looks a script's commands up there for `which` and
  `help`. Both fields are `serde(skip)`, because `ast --json` and
  `view ir --json` print what serde writes.
- **Parse-time values**, the recipe for each value the parser computed and
  baked in (see "Portability").
- Variables, modules, type aliases, the scope frames and the top-level
  block.

## File format

```text
magic      "\0nu-pickle\0"
format     u32 little endian, currently 11
header     nushell version, git commit, every experimental option and its state
checksum   u64, FNV-1a over the linkage and the body
linkage    the table sizes before and after the program, command and constant imports
body       LZ4 block: files, variables, parse-time values, commands,
           blocks with their local names, modules, type aliases,
           scope frames, top-level block
```

Everything after the format version is postcard, a pure-Rust serde format
under MIT or Apache-2.0. It writes integers as varints, enum variants as
their index, and no field or variant names. The IR is mostly enums, so
that's compact and decodes without string comparisons. It also means
postcard can't tell whether it's decoding the types it encoded. So the rule
is strict. A pickle loads only into the same format, Nushell version and git
commit, and a refusal lists every difference:

```text
× Can't load pickled program: it was made by a different nushell
help: expected version 0.116.0 and got 0.115.1
      pickle the source again with this nushell
```

The commit comes from nu-parser's `build.rs`, the way `version`'s
`commit_hash` comes from nu-cmd-lang's. It doesn't see uncommitted edits. A
build without git, like one from crates.io, checks the version only.

Experimental options can change what the parser and compiler emit. The
header records every option, and a pickle runs with those options instead of
being refused over them. `nu` reads the header at startup, before it builds
the engine, because some options register commands
(`src/experimental_options.rs`). It only reads a regular file, so a script
on a pipe keeps its first bytes. An explicit `--experimental-options` gets
overridden with a warning, `NU_EXPERIMENTAL_OPTIONS` silently. `run` can't
change the options of a shell that's already running, so it refuses a
pickle made with other ones, one line per option.

Dates keep their IANA time zone. `DateTime` writes the zone only inside
`with_zone_annotations(true, ..)`, because older plugins reject it, so the
pickle's `encode` turns that on. The decoder reads dates with
`parse_rfc9557_lenient`, which drops a zone the loading machine doesn't
know and keeps the date's offset. The `.nu` script would stop there with an
unknown time zone. Both machines run the same commit and share jiff's
bundled zones, so only a zone from the pickling machine's system database
can go missing.

Other safeguards:

- The checksum turns a damaged pickle into an error.
- Loading also checks what the checksum can't, for a pickle made by hand
  with a valid one:
  - The body holds as many items of each kind as the linkage says, the
    program's own ids stay below those counts, and imports stay below the
    program's ids.
  - Each block's IR uses only the registers, data, file slots and list or
    record capacity it has room for, with one span and one comment per
    instruction.
  - An alias calls only a command defined before it.
  - Parse-time values set only the program's own variables.
  - Every scope frame activates only overlays it has, and the first one
    keeps an overlay that no frame removes.
  - Spans that end before they start become unknown.
- The loader checks the LZ4 size prefix against LZ4's largest expansion
  before it allocates, so a damaged file can't ask for gigabytes.
- Postcard has no recursion limit. The body decodes through a reader
  (`StackLimit`) that fails after 1 MiB of stack, about 9,000 levels of
  nesting in a release build. A crafted pickle nested deeper fails to load
  instead of overflowing the stack.
- `pickle` decodes every pickle right after writing it. Anything postcard
  can't read back, like a plugin custom value, fails when the pickle is
  made instead of when it runs.
- `source`, `source-env`, `use`, `export use` and `overlay use` of a pickle
  fail with "Can't read a pickle as source code".

Those checks keep a crafted pickle from making the loader or the evaluator
index past a table, a block's IR or its data. They don't make one safe to
run. A pickle is code, trusted like a script. The decoder checks its values
only as far as the plugin protocol checks values. Nothing checks branch
targets, because the evaluator stops a block that jumps past its end with
an error.

## Portability

**Paths are relative.** A pickle stores its files' paths relative to the
script's directory, with `/` separators. The loader resolves them against
the pickle's directory, so the layout next to the pickle mirrors the layout
next to the script. That covers the file table, module files
(`ParserPath::RealPath`) and the `block_id_name` parser info of `source`,
`source-env` and `run`. The compiler expands `..` in that last one, so the
pickler matches a carried file by its raw and its expanded name. A path
that can't be made relative, a file on another drive on Windows, stays
absolute.

**Commands take the parser's path.** `source`, `source-env` and `run` run the
block the parser compiled. They set `FILE_PWD` and `CURRENT_FILE` from the
path in `block_id_name` (`sourced_file_path` in
`crates/nu-command/src/misc/source.rs`), and they don't check that the file
still exists or search the library dirs again. `use`, `export use` and
`overlay use` set them for `export-env` from `Module::real_file`. Parsed
scripts behave the same way. A sourced file deleted after parsing still
runs, and `source std/util/mod.nu` works. `run --full-reparse` and `run` of a
pickle read their file again, so they fail if it's gone, and a file only
they name keeps the path the parser found.

**Parse-time values are computed again.** A standalone parse records, in
`StateWorkingSet::parse_time_values`, how it computed each value it baked
in. `const` values and parameter defaults are stored as the expression it
evaluated, plus a `const`'s declared type. A destructuring `const`, like
`const [$a, $b] = ...`, is also stored with its pattern, which gives every
variable its part again. `$module` records of `use` and
`overlay use` are stored as the module they came from. The pickle keeps that
list and the AST of every block those expressions reach, since the constant
evaluator walks the AST of `(...)`. After adding the program's blocks, the
loader evaluates the list in order on the machine that runs the pickle. It
pushes each expression's own file on the file stack, so `path self` sees
the pickle's layout. It checks a `const` against its declared type again
and writes defaults into the signatures before it builds the commands. So
`const home = $nu.home-dir`, `const here = path self` and
`def main [--dir = ($nu.home-dir | path join x)]` all get the running
machine's values, even in `--help`. A value that fails to compute there is a
parse error, where the `.nu` script would have failed too.

Some things stay as they were when the pickle was made:

- Which files `use` and `source` resolved to, and their contents. A pickle
  is a bundle, like a statically linked binary.
- Constant `match` patterns, which the compiler folds into the IR's `match`
  instructions without a record of where they came from.
- Attribute, example and completion values. They're documentation.
- The type checks the parser made on a constant whose type differs between
  machines.

## Making and running pickles

`pickle` is a command, not a `nu` flag, so it works from the REPL, a script
or `nu -c 'pickle script.nu'`. It parses the script in the shell it runs in,
the way `source` would, with the script on the file stack so `use`, `source`
and `path self` start from its directory. It never merges the result, so
the shell is unchanged afterwards. It returns the path, the size,
`alias_warnings` and `parse_warnings`. `parse_warnings` holds what the
parser warned about, like an `@example` with an error, as records with the
diagnostic code, message, file, line, column, label and help. They're
listed instead of printed, unless the script can't be pickled: then there's
no result, so they're printed before the error. Parsing in a live shell has
consequences:

- Commands and constants from the shell's config become imports, like
  builtins. A Nushell without them refuses to run the pickle, and the error
  says the shell that made it defined them.
- The parser expands aliases, so the shell's aliases get compiled in, where
  `nu script.nu` wouldn't see them. `alias_warnings` names each one the
  script used. `pickle` finds them in the AST, where an expanded alias keeps
  the alias's name as the call's head.
- It parses into the default overlay, because a pickle runs as a script.
  An overlay active in the shell doesn't matter.
- Module names don't come from the shell. A shell that ran `use kit.nu`
  has a module named `kit`, but a script's `use kit` still loads `kit/`
  from the script's directory.
- It replaces an existing pickle but won't overwrite any other file, which
  also protects the script from its own pickle.

`nu <file>` checks the magic bytes, whatever the file is called. For a
pickle it calls `load` instead of `parse` (`crates/nu-cli/src/eval_file.rs`)
and then takes the parsed script's path: the `main` rename, `merge_delta`,
`eval_block` and the `main <args>` call. The pickle is saved before the
rename, so both paths share it. `FILE_PWD`, `CURRENT_FILE` and `--help` refer
to the pickle file.

`run script.nupkl [args]` runs a pickle from a running shell. The parser
can't load the pickle into the caller's working set, because `load` needs
one without changes. It reads only the magic bytes (`is_pickle_file`) and
records the path, as for `run --full-reparse`. So the 1 MiB limit and text
check that `run` has for scripts, which keep the REPL from reparsing a big
file on every keystroke, don't apply. Each call loads the pickle into a copy
of the engine and finds the pickle's own `main` by name, because the
top-level block keeps no AST. From there it runs the way `run` runs a
script.

`depickle` writes the carried sources back out, with paths relative to the
script's directory. It turns `..` into `_up` and drops roots and drive
prefixes, so a crafted pickle can't write outside the output directory, and
it needs `--force` to overwrite files. `debug pickle` reports the header,
whether the pickle loads here and exactly why not. When it loads, it also
lists the files, commands, variables with the values computed here, blocks
with their IR, modules, type aliases, and the commands the pickle uses from
this Nushell.

## Where the code lives

| piece | where |
| ----- | ----- |
| `save`, `load`, `info`, `sources`, `is_pickle_file`, `check_experimental_options` | `crates/nu-parser/src/pickle.rs`, next to `parse` because it's the other way to produce a delta |
| `IdBases`, `ImportCollector`, `IdRelocator` | `crates/nu-protocol/src/relocation.rs`, with the hooks in `id.rs` and `span.rs` |
| serde for `Variable`, `Module`, `ScopeFrame`, `OverlayFrame`, `ScopeBindings`, `DeclNameMap` and others | nu-protocol. `DeclNameMap`'s hand-written `Deserialize` raises `longest_decl_name`, which only `insert` maintains |
| `NU_COMMIT_HASH` | `crates/nu-parser/build.rs` |
| `StateWorkingSet::standalone`, `parse_time_values` | nu-protocol, recorded by nu-parser's `parse_bindings`, `parse_signatures`, `parse_module` and `parse_def` |
| a pickle's experimental options at startup | `src/experimental_options.rs` |
| `nu script.nupkl` | `crates/nu-cli/src/eval_file.rs` |
| `run script.nupkl` | `parse_source.rs` in nu-parser, `misc/run.rs` in nu-command |
| `pickle`, `depickle`, `debug pickle` | `crates/nu-command/src/debug/`, one file each, sharing `read_pickle` in `util.rs` |
| tests | `crates/nu-cli/tests/pickle.rs` for the engine (shifted ids, stale or changed commands, damage), `tests/shell/pickle.rs` for the `nu` binary |

## Performance

Release build of this branch (0.117.1, format 11) on a Mac, `nu -n` under
`env -i`, hyperfine without a shell, mean of 60 runs, each command started
on an idle CPU. Startup alone (`nu -n -c 'print done'`) takes 10.9 ms.

| script | source | parse and run | pickle and run | pickle size | making the pickle |
| ------ | ------ | ------------- | -------------- | ----------- | ----------------- |
| 1000 generated defs with closures, `if` and `match`, 5000 lines | 345 KB | 76.7 ms | 27.7 ms | 850 KB | 124 ms |
| `use` of 15 std modules | 229 B | 21.7 ms | 14.5 ms | 175 KB | 31.3 ms |
| a one-line `def main` | 47 B | 11.0 ms | 11.2 ms | 547 B | 13.1 ms |

"Making the pickle" is `nu -n -c 'pickle script.nu'`, startup included. The
std pickle carries the sources of the 15 modules it uses.

After subtracting startup, the pickle does 74% less work than the source for
the generated script (16.8 ms against 65.8 ms) and 66% less for the std one
(3.6 ms against 10.8 ms). The one-line script gains nothing. Every pickle has
a fixed part: an empty script pickles to 291 bytes of header, table sizes
and empty body. Large scripts come out at about 2.5 times their source.
The load checks against pickles made by hand, listed under "File format",
cost the generated pickle 1 to 2% more instructions. Its time moves less
than the run-to-run noise, and the other two scripts show no change.

Loading is mostly decoding. A profile of repeated `run` of the generated
pickle puts about 80% of `load` in postcard decoding with relocation. That's
roughly one allocation per AST node, instruction and value, plus the hooks
on every id and span. LZ4 decompression takes about 6%. The body uses LZ4
because loading is what has to be fast; brotli makes smaller files but
decompresses several times slower.

## Known gaps

- **`@example` code can add imports.** A module parsed in a shell that
  already has its commands, like a config with `use std *`, links them from
  its `@example` code, which calls them by their imported names. The
  examples never run, but the pickle then needs those commands where it
  runs. `nu -n -c 'pickle script.nu'` avoids it.
- **Pickles run as the script of `nu` or through `run`.** They can't be
  sourced into a live REPL. `run` loads a pickle again on every call, so
  `each { run x.nupkl }` pays the load per item. An error raised inside it
  shows no source snippet, because its spans point into the engine copy it
  was loaded into. `run --full-reparse` has the same problem.
- **The commit check has blind spots.** It can't see uncommitted edits to
  the serialized types. The commit can also be stale, since nu-parser's
  `build.rs` only reruns when nu-parser changes. `version` has the same
  problem.
- **Cell paths lose member spans**, because they serialize as text. That
  predates pickles and affects plugins too. Two typos in that code
  (`"Ox"` for `"0x"`, `'A'..='Z'` for `'A'..='F'`) also read a member named
  like `OxA` as a number. Fixing either changes the plugin protocol's
  encoding, so it's left for its own change.
- **Two pickles of one script differ byte for byte.** The scope frames keep
  names in `HashMap`s, which serialize in iteration order. They load the
  same, but a cache keyed on the pickle's bytes would need a sorted order.
- Smaller ones. `explain` on a pickled closure returns nothing. IDE features
  would see unknown spans, though none runs on pickled code. A Windows path
  on another drive looks relative on Unix and gets rebased, which affects
  error messages and `FILE_PWD` only. Overlay names still come from the
  shell: `overlay use kit` in a script finds the shell's overlay `kit`,
  so `pickle` refuses it, or reports a prefix mismatch when the shell
  used `--prefix`. `overlay hide --keep-custom` of an overlay named like
  one active in the pickling shell keeps that overlay's commands.

## Next steps

1. **Load time.** Decoding is about 80% of it. The hooks borrow a
   `RefCell` in a thread-local on every id and span; a slot without the
   borrow needs `unsafe`. `DeclShape::of` rebuilds and encodes the signature of every
   imported command on each load.
2. **A cache policy**, such as a `script.nupkl` next to `script.nu` that
   source hashes invalidate, plus the version and commit in the header. The
   embedded files make that possible.
3. **Loading into a live REPL**, which needs variable and module imports by
   name and merging the pickle's overlay frame instead of replacing it.
