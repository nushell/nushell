# Completion language authoring examples

These are proposed authoring and acceptance fixtures for the [completion language](completion-languages.md) and its [runtime contracts](completion-language-contracts.md). Copy each case into a separate directory and start a clean interactive Nushell session there. Import the module, then invoke completion at `⌶`. The marker indicates the cursor and is omitted from the buffer. Arrows show the buffer and cursor after accepting one candidate. The harness completes snippets without submitting them for execution. The data files are ordinary NUON. The declarations, adapter interfaces, and resulting edits require a future implementation.

One slot binding, `slot: domain`, covers the cases below. A domain can be `path`, `text`, `fallback`, `words [...]`, a named grammar, or a registered adapter. `text` owns a slot without offering candidates and `fallback` explicitly requests the previous local completion chain. Keep example coverage open where the specification models only a subset of a CLI.

## Tiny · bat

Save as `bat.nu`.

```nu
export complete [bat] [...files: path --language(-l): words [rust python nu]]
```

```nu
use ./bat.nu *
```

- `bat --language=py⌶ file` → `bat --language=python⌶ file`
- `bat -l py⌶ file` → `bat -l python⌶ file`

Both spellings bind the same value slot. Place a file named `pyramid` in the fixture directory and require that it contributes no candidate at either cursor. In a file slot, require that `bat py⌶` can offer that file. The three language names form a curated list.

## Medium · synthetic render command

The fixture command `fixture-paint render` supports format switches `--json` and `--yaml` with mutual exclusion, a separate `--quiet` switch, and an optional color from the list below. The test harness registers `fixture-paint` as a known external. It needs no executable behavior.

Save as `paint.nu`.

```nu
export complete [fixture-paint render] [
  color?: words [green gray blue]
  --json(-j)
  --yaml(-y)
  --quiet(-q)
] where {
  at-most-one [--json --yaml]
}
```

```nu
use ./paint.nu *
alias fp = ^fixture-paint render
```

- `fixture-paint re⌶` → `fixture-paint render⌶`. The partial selector owns this edit.
- `fp gr⌶` → `fp green⌶`. The alias expansion supplies the committed selector.
- At `fp --j⌶ --yaml`, suppress `--json`. At `fp --j⌶`, offer it. At `fp ⌶ --yaml`, allow `--quiet` as an independent switch.

The group uses canonical flag identities. An occurrence of `-y` has the same effect as `--yaml`. While editing `--j⌶`, the router evaluates each replacement with the active occurrence removed and the right-hand text present.

## Generated · JJ data plus a handwritten domain

Save as `jj.generated.nuon`. These rows illustrate the normalized output schema using a subset of JJ 0.46.0. Each route path is relative to the executable, and each flag's `name` is the canonical key within that route.

```nuon
{
  schema: 1
  routes: [
    { path: [log], flags: [
      { name: "--revision", aliases: ["-r"], value: text }
    ] }
    { path: [diff], flags: [
      { name: "--from", aliases: ["-f"], value: text }
      { name: "--to", aliases: ["-t"], value: text }
    ] }
  ]
}
```

Save as `jj.nu`. The bracket keys replace three value domains. The path to the generated data is relative to this module.

```nu
syntax revset over chars {
  root = bookmark | "ancestors(" bookmark ")"
  bookmark = words [main book]
}

export complete [jj] from "./jj.generated.nuon" with {
  [log --revision]: revset
  [diff --from]: revset
  [diff --to]: revset
}
```

```nu
use ./jj.nu *
```

- `jj log -r 'ancestors(boo⌶)'` → `jj log -r 'ancestors(book⌶)'`
- `jj diff --from=bo⌶ --to main` → `jj diff --from=book⌶ --to main`

Remove the generated `--to` row and reload. Require a diagnostic on `[diff --to]` that also identifies the generated `diff` route. A failed initial import activates nothing. A failed refresh preserves the previous registration. The two bookmark names are fixture data. Discovery from a JJ repository is a separate provider.

## Nested · SSH jump list and offline POSIX tail

Save as `ssh-index.nuon`. The host key selects a profile and a directory listing scoped to the fixture world.

```nuon
{
  schema: 1
  hosts: {
    web: {
      shell: posix
      cwd: "/home/dev"
      directories: {
        "/home/dev": [{ name: "my notes.txt", kind: file }]
      }
    }
  }
}
```

Save as `ssh.nu`.

```nu
syntax jump over chars {
  root = hop ("," hop)*
  hop = host: words [build edge]
}

export complete [ssh] [
  -J: jump
  destination: text
  ...command: ssh-tail(destination, "./ssh-index.nuon")
]

export complete [cat] [...files: path --number(-n)]
```

```nu
use ./ssh.nu *
```

- `ssh -J 'build,ed⌶' web` → `ssh -J 'build,edge⌶' web`. Target the second `hop.host` occurrence.
- `ssh web 'cat my⌶ --number'` → `ssh web 'cat my\ notes.txt⌶ --number'`. Check that SSH's assembled payload is `cat my\ notes.txt --number` and the child shell reads three words, `cat`, `my notes.txt`, and `--number`. The quote and right-hand option stay in place.
- `ssh unknown 'cat my⌶ --number'` is owned and opaque. Put a matching local file in the fixture directory and require zero local path candidates.

The proposed adapter receives the statically bound destination, the module-relative offline index, and the command operands proven by the SSH router. It assembles those operands using SSH's space-join rule and opens the indexed shell profile. It can reuse the inert `cat` registration inside the POSIX frame, where `path` reads the world-scoped index. Unknown destinations, unknown profiles, and ambiguous SSH option consumption leave the region opaque. The fixture permits zero subprocesses and zero network requests.

## Native · one record field

Save as `publish.nu`.

```nu
@complete [target.format: words [json yaml]]
export def publish [target: record<format: string, destination: string>] {
  $target
}
```

```nu
use ./publish.nu *
alias pub = publish
```

- `pub {format: js⌶, destination: out}` → `pub {format: json⌶, destination: out}`
- Repeat at `destination: js⌶` and at `^publish {format: js⌶}`. Neither site receives candidates from this annotation.
- Submit `publish {format: toml, destination: out}` in the execution-parity test. It still returns the input record with the string `toml`.

Resolve `publish` in the annotation's scope. The compiler binds `target.format` to the declaration, parameter, and field in the existing signature. Shadows of the name and the forced external spelling resolve independently.

## Structural extension · a small GNU find subset

Save as `find.nu`. This example models explicit starting points, grouping, negation, implicit and explicit conjunction, disjunction, and the listed primaries. It uses two bounded adapter domains. The module includes a GNU-compatible `cat` command model to demonstrate `-exec` completion.

```nu
syntax find-expr over argv {
  root = disjunction
  disjunction = conjunction ("-o" conjunction)*
  conjunction = unary ("-a"? unary)*
  unary = "!" unary | "(" disjunction ")" | primary
  primary = "-name" pattern: text
          | "-type" kind: words [f d l]
          | "-print"
          | "-exec" body: find-exec
}

export complete [find] [...args: find-argv(find-expr)]
export complete [cat] [...files: path --number(-n)]
```

```nu
use ./find.nu *
```

The proposed adapter contracts make the scope of the sketch explicit.

- `find-argv` receives the call's remaining argv and binds the starting-point prefix to `path`. For this subset it requires at least one explicit starting point. It commits the expression at a literal argv word beginning with `-` or equal to `!` or `(`. A path beginning with a hyphen can use a spelling such as `./-notes`. It hands the expression words to `find-expr`. An unknown or unsupported boundary stays opaque. Deterministic recursion for groups and negation consumes a shared parse budget.
- `find-exec` owns the argv after `-exec` through a recognized terminator. It exposes the body as a child argv command in the current world. A literal argv word `;` terminates the body. A `+` immediately after a standalone `{}` marks the batch terminator. Offer that form only with a nonempty command, one `{}` occurrence total (counting embedded occurrences such as `./{}`), and no opaque operands that could invalidate the proof. Preserve the boundary for a typed batch terminator with a duplicate placeholder and report the invalid form. Keep the terminator in the parent expression frame and resume parsing the suffix there. A Nu pipeline or statement break ends the enclosing call independently of the child's delimiter state.

Try these with the parentheses and terminators quoted in the Nu buffer so they reach GNU find as words.

| Input | Required result |
|---|---|
| `find . '(' -name '*.nu' -o -type ⌶ ')' -print` | Offer `f`, `d`, and `l`. Accept `f` as `find . '(' -name '*.nu' -o -type f⌶ ')' -print`. |
| `find . -exec cat --nu⌶ '{}' '+' -print` | Accept `find . -exec cat --number⌶ '{}' '+' -print`. Preserve the `{} +` pair and the outer `-print`. |
| `find . -exec cat '+' ⌶` | Treat the existing `+` as child argv, since it lacks the placeholder guard. A quoted semicolon is an eligible terminator. |
| `find . -exec cat './{}' '{}' ⌶` | Suppress `+` because the batch form would contain two placeholder occurrences. |
| `find . -exec cat --nu⌶ ';' -print \| lines` | Preserve both `-print` and the outer Nu pipeline. Only the quoted semicolon ends the child body as a find terminator. |
| `find . -exec cat --nu⌶; ls` | Keep `ls` in the next Nu statement. The child body is unfinished because find receives no literal terminator. |

To add case-insensitive filename patterns, insert `| "-iname" pattern: text` after the `-name` alternative in `primary`. In `find . '(' -ina⌶ '*.NU' ')' -print`, accepting `-iname` preserves the pattern and the suffix. In `find . -iname '*.N⌶'`, the recognized pattern owns its slot and supplies zero candidates. This extension requires one grammar line and two fixtures. Full GNU find needs further prefix options, primaries, and delimiter coverage.

## Attachment and edit evidence

At import, bind each external route or native declaration to its canonical slots. At the cursor, take the owning call from the Nushell AST site. For native arguments, use parser parameter binding and direct field roles. For external arguments, route the call's argv-shaped words using lexical attachment facts and origin information. A named capture binds within its production and each repetition gets an occurrence witness. This makes the second jump hop addressable through its owner, production, capture, and occurrence. Authors never enter offsets.

The edit projection carries source ranges, quote context, and the copied and synthetic bytes of any recovery reading. It only lifts edits with an established inverse. An alias prefix or virtual delimiter can prove a binding while contributing no editable bytes. For each emitted edit, test the post-edit branch with the full suffix. Compare constraint violations within matching interpretations. Where ambiguity or budget exhaustion prevents validation, retain established ownership and offer only already validated edits.

## Vendor-sized gate

The [offline JJ experiment](completion-prototype/README.md#reproducible-vendor-import-and-refresh) now covers the full static inventory of one vendor-generated signature artifact. It provides scale, normalization, and controlled-refresh evidence, but does not replace the independent vendor release and author-repair gate below.

Use a pinned full libvirt `virsh` command table, with the build configuration or feature selection in the manifest. The three-row JJ file exercises the patch API. The scale run should exercise the same import and overlay mechanism on the independently enumerated vendor inventory.

1. Record upstream revision and digest, generator revision, feature selection, invocation, and output digest. Enumerate routes, groups, flags, aliases, and value arities from independently checked upstream metadata. Reconcile every inventory entry as represented or explicitly unsupported with a concrete reason and preserved ownership behavior. Check sample help or upstream tests for arity, aliases, and scope. Track unavailable facts as unknown.
2. Import the whole inventory and regenerate twice from the same inputs. Require byte-identical normalized output and stable semantic keys when source rows are reordered. Record route, flag, alias, and unsupported counts and the compiled size. Use a handwritten overlay of at most ten domain bindings spanning different routes and at least one repeated flag spelling in separate scopes. Require that it changes only the named canonical slots and needs no offsets or vendor-specific completion script.
3. Refresh against a second pinned upstream revision. Record real additions, removals, and shape changes. If the revision pair lacks a required change, add a controlled upstream mutation as a labeled test. Require a deterministic semantic diff and an atomic failure when a targeted slot disappears or changes from a value flag to a switch. An author must locate and repair the overlay using the diagnostic and inspection output.
4. Sample routes across all command groups and include the widest route, same-spelling keys in separate routes, an unsupported construct, and edited values with a right-hand suffix. Record cold import, peak memory, and cold and warm completion latency, with reference hardware, repetitions, and deadlines declared before the run. Measure provider work separately. A static completion run uses the prepared artifact with zero vendor subprocesses or network calls.

## Review and limitations

Score tiny, medium, large/generated, nested SSH, other exotic languages, native/short, diagnostics, and migration independently. Before review, assign each bucket 20 binary checks worth half a point each. Use eight for candidates and ownership, four for edits, four for authoring or maintenance, and four for diagnostics or boundary cases. Predeclare the expected owners, required and forbidden candidates, and exact accepted edits. Group cursor-sweep repetitions under the behavior they test. Reserve a held-out set from independent variants. For authoring checks, two independent authors should complete the task or repair using the public docs and inspect output. Record time, changed files, and hints against budgets set in a pilot. Have an independent reviewer replay the held-out variants and publish the results for each check.

Require at least 19 passes in every bucket for 9.5+, with zero gate failures across the corpus. Gate failures include disallowed I/O, local fallback in a denied or opaque remote slot, writes beyond the owning region, stale edits, native execution changes, and resource cap violations. A passing score describes the pinned corpus and observed author trials.

These fixtures leave open several release questions. The parser site must expose enough binding and recovery provenance to support the projected edits. The SSH example covers one quoted tail and an offline profile. Unknown flag arity, interpolation, unquoted tail quoting, incompatible remote shells, and other SSH session modes require separate cases. The find adapters and recursive argv grammar require implementation and comparison against pinned GNU find. The full vendor import, second-revision refresh, independent author trials, and latency gates remain to be run.
