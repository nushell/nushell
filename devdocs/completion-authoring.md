# Writing a completion spec

This page describes the proposed language. To run exact examples today, start with the [tested workshop](completion-author-workshop.md). Start with the smallest change to an existing signature; write a full signature only when there isn't one to build on.

**Choose by what already exists:** use `@complete` when the same module owns an `extern` or `def`; use `export complete` for an independent external or generated completion pack. Those are two registration entry points, not two domain languages. The same `slot: domain` works in either, and the compiler stores both as bindings. A standalone native registration is not needed for the first prototype.

## Add one value list

If you already maintain `bat.nu`, add one attribute. It refers to the existing flag by its canonical name; it does not redeclare the spelling or arity.

```nu
@complete [--language: words [rust python nu]]
export extern bat [...files: path --language(-l): string]
```

`words` offers a curated list; `pascal` is not an error just because it isn't on the list. `text` means this slot offers no values, not even filenames. Use `path` for files, and `fallback` to hand an explicitly chosen slot to its old local completer. Slots omitted from an attribute keep their existing behavior. Where no signature exists, use the RFC's opt-in metadata-only registration: don't introduce an `extern` solely to publish suggestions. Both forms lower to the same registry.

If you do not own an `extern`, put this in `bat.nu` and activate it with `use ./bat.nu *`:

```nu
export complete [bat] [...files: path --language(-l): words [rust python nu]]
```

Unlike an attribute on a signature, this must say how the values bind. It owns the slots it declares; other, unowned sites retain the local legacy chain when their binding is known. If the selected metadata spec also describes a slot with an `@complete` annotation, its domain wins for that slot. Removing the spec restores the annotation.

## Say two switches cannot coexist

```nu
@complete [color: words [green gray blue]]
@complete where { at-most-one [--json --yaml] }
export extern "fixture-paint render" [color?: string --json(-j) --yaml(-y) --quiet(-q)]
```

`at-most-one` doesn't require either switch; `exactly-one` does in a complete invocation. `requires A B` promotes B when A is present; it does not demand a particular typing order. Do not declare a conflict when a program merely lets the last occurrence win. If you're editing before an existing `-y`, the same rule applies as for `--yaml`.

## Reuse a language, not someone else's offsets

```nu
@complete [-J: openssh.jump]
export extern ssh [-J: string destination?: string ...command: string]
```

This is an attachment excerpt, not a replacement for the full SSH signature. `openssh.jump` packages the comma, user, bracketed IPv6, and port syntax. It gives you the last hop when editing `build,ed⌶`, without editing `build,`. The same grammar works on another slot that actually takes a jump list. For generated tools, a patch like `[diff --from]: jj.revset` does the same job against a pinned route. Reach for a new grammar only when no reusable domain exists.

## Keep the vendor output separate from your edits

Keep generated NUON and handwritten patches in different files. For example, JJ 0.46.0 has this canonical `log` flag (one row in the generated document):

```nuon
{name: "--revision", aliases: ["-r"], value: text}
```

Profile it without touching the generated row:

```nu
export complete [jj] from "./jj.generated.nuon" with {
  [log --revision]: jj.revset
}
```

After an offline refresh, check `completion diff old.nuon new.nuon` before loading the new module. For a **simulated** upstream breaking change, if the flag loses its operand, the refresh reports `[jj log --revision]: expected value slot, found switch` with the patch and vendor source locations. Delete the obsolete binding (or attach the domain to the actual replacement operand), then retry. A failed refresh leaves the previous spec active; it never guesses a replacement by name similarity.

The [offline rehearsal](completion-prototype/generated_spec.py) compiles this surface for one bounded catalog. Save the example above with `"jj.generated.json"` in the `from` clause, then run `python3 devdocs/completion-prototype/generated_spec.py pack.nu --release 0.46.0 --active /path/to/scratch/active.json`. The name denotes a pinned catalog entry, not an arbitrary file; neither the declaration nor the vendor artifact is executed. Use a scratch path you intend to replace. Running the script without arguments tests real-release rollback and rejects a path traversal or a short alias in a patch key.

## Add the same hint to a native field

```nu
@complete [target.format: words [json yaml]]
export def publish [target: record<format: string, destination: string>] {
  $target
}
```

`target.format` is a field in the already declared `target` parameter. It still accepts `toml`; this declaration cannot narrow the execution type. `alias pub = publish` uses the annotation via the resolved declaration, `^publish` does not. Unannotated slots keep any existing custom completer; an annotated slot replaces it unless the annotation says `fallback`. Import removal restores the old owner and does not change arity.

## Write a cursor example, then debug it

Keep examples beside definitions using the existing `@example` family. The following extension is proposed, not Nushell syntax today. The [workshop runner](completion-author-workshop.md#assert-the-edit-and-final-cursor) implements a literal standalone subset for option values on a root or subcommand route. Unlike normal examples, completion examples do not execute their sample lines. The runner removes `⌶` and asserts the edit and its final cursor. Disk, schema and remote inventory fixtures are external, inert test inputs, not executable blocks supplied by an attribute.

```nu
@example "Set the language without changing the file argument" --for [--language] --complete 'bat --language=py⌶ file' 'bat --language=python⌶ file'
```

For a typo in your spec, the module should fail to load with both a source pointer and a correction:

```text
error[CPL004]: `bat` has no parameter `--lang`
  bat.nu:1:12  --lang
  help: use `--language` (also `-l`), declared in bat.nu:2
```

For a case with no menu, use one inspection command:

```text
> completion why 'fixture-paint render --j⌶ -y'
owner    fixture-paint → render → option name
blocked  --json: at most one of [--json --yaml]; `-y` is already in the suffix
source   paint.nu:2 (group); input bytes 25..27 (the existing `-y`)
```

`completion inspect` prints the static resolved spec and source origins; `completion why` explains one cursor using the **same evidence** that produced or withheld the edit. With a missing offline schema, for example:

```text
> completion why "kubectl get widget -o 'jsonpath={.items[*].spec.repl⌶}' --context demo"
owner    kubectl → get → output → jsonpath property
world    demo (selected by --context in the suffix)
missing  no matching Widget schema in the demo inventory; grammar remains active
fallback none — this slot is not a local path
help     load an offline discovery and schema snapshot for demo
```

Next: [copyable fixtures](completion-language-examples.md), [runtime contracts](completion-language-contracts.md), or the [architecture for larger command languages](completion-structure.md).
