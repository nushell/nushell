# Runnable completion author workshop

This is the **tested** subset of the [authoring proposal](completion-authoring.md), not syntax installed in Nushell. Copy a `completion-spec` block into a text file. Run `python3 devdocs/completion-prototype/author.py inspect FILE` to check the declaration. `why FILE 'LINE WITH ⌶'`, `check-guide`, and `check-examples` also need `nu` on `PATH` (check with `nu --version`); they parse example lines but never execute them. Do not source the spec files in your shell.

Run the exact examples and their expected output from the repository root:

```sh
PYTHONDONTWRITEBYTECODE=1 python3 devdocs/completion-prototype/author.py check-guide devdocs/completion-author-workshop.md
```

## Add a value list

You own an independent completion pack, not the command. Give `--language` a list of suggested values. It still accepts an unlisted value at runtime.

```completion-spec
export complete [bat] [...files: path --language(-l): words [rust python nu]]
```
```completion-case
^bat --language=py⌶ notes.txt
owner=bat/--language/value range=16..18
offer=python edited='^bat --language=python notes.txt'
```

Try adding another word starting with `py`, and run `why` again. The spelling list is the only thing to change; do not add an offset or an executable lookup.

The short spelling uses the same slot. The replacement range covers only the value, not `-l`.

```completion-spec
export complete [bat] [...files: path --language(-l): words [rust python nu]]
```
```completion-case
^bat -l py⌶ notes.txt
owner=bat/--language/value range=8..10
offer=python edited='^bat -l python notes.txt'
```

## Route the word before looking up its values

A partial selector is not a committed command. The next two examples use the same family; only the cursor moves from the routing edge to a positional in the selected command.

```completion-spec
export complete [fixture render] [color: words [green gray]]
export complete [fixture report] [style: words [brief full]]
```
```completion-case
^fixture re⌶
owner=fixture/dispatch range=9..11
offer=render edited='^fixture render'
offer=report edited='^fixture report'
```

```completion-spec
export complete [fixture render] [color: words [green gray]]
export complete [fixture report] [style: words [brief full]]
```
```completion-case
^fixture render gr⌶
owner=fixture/render/color/positional range=16..18
offer=gray edited='^fixture render gray'
offer=green edited='^fixture render green'
```

A root argument and a subcommand can both start with the same letter. Here `archive` is both an enum value and a subcommand. In this profile its exact spelling commits the subcommand, so it is offered under dispatch only; `alpha` remains a root positional.

```completion-spec
export complete [fixture] [name: words [alpha archive]]
export complete [fixture archive] [format: words [zip tar]]
```
```completion-case
^fixture a⌶
owner=fixture/dispatch range=9..10
offer=archive edited='^fixture archive'
owner=fixture/name/positional range=9..10
offer=alpha edited='^fixture alpha'
```

A rest slot owns more than one positional. This example reads from the workshop's fixed two-file inventory, not your current directory.

Adding that subcommand does not hide `alpha` when only the positional matches:

```completion-spec
export complete [fixture] [name: words [alpha archive]]
export complete [fixture archive] [format: words [zip tar]]
```
```completion-case
^fixture al⌶
owner=fixture/name/positional range=9..11
offer=alpha edited='^fixture alpha'
```

This bounded router declines a dispatch edit when a retained argument may change owners. It can still complete a root positional if that edit keeps the route unchanged.

```completion-spec
export complete [fixture] [name: words [alpha archive] ...rest: text]
export complete [fixture archive] [format: words [zip tar]]
```
```completion-case
^fixture a⌶ tail
owned-dispatch: retained arguments need a committed selector
owner=fixture/name/positional range=9..10
offer=alpha edited='^fixture alpha tail'
```

```completion-spec
export complete [bat] [...files: path --language(-l): words [rust python nu]]
```
```completion-case
^bat notes.txt an⌶
owner=bat/files/positional range=15..17
offer=analysis.txt edited='^bat notes.txt analysis.txt'
```

An unrecognized option before a positional may take an operand. The prototype does not guess which slot it owns.

```completion-spec
export complete [bat] [...files: path --language(-l): words [rust python nu]]
```
```completion-case
^bat --unknown an⌶
owned-opaque: option '--unknown' has no proved binding
```

## Explain an excluded flag

The option after the cursor is already committed. Its short spelling points to the same slot as its long spelling.

```completion-spec
export complete [fixture paint] [--json(-j) --yaml(-y) --quiet(-q)]
where { at-most-one [--json --yaml] }
```
```completion-case
^fixture paint --j⌶ -y
owner=fixture/paint/option-name blocked=--json rule=at-most-one(--json,--yaml) retained=-y@19..21
```

Remove `-y` to see `--json`, or type `--q` to get an unrelated flag. An author debugging a missing suggestion needs the blocking rule and the retained occurrence, not a truncated menu.

If the retained suffix alone already violates the group, `why` distinguishes a non-worsening edit from an assertion that the call is valid.

```completion-spec
export complete [fixture paint] [--json(-j) --yaml(-y) --quiet(-q)]
where { at-most-one [--json --yaml] }
```
```completion-case
^fixture paint --j⌶ -y -j
existing-violation=at-most-one(--json,--yaml) edits=non-worsening-only
offer=--json edited='^fixture paint --json -y -j'
```

## Rank an actual repair

Here the cursor is inside an already-written `--json`, not at an uncommitted prefix. `--just-text` removes the conflict with retained `-y`; keeping `--json` doesn't make it worse, but ranks second. The edit only replaces the active flag.

```completion-spec
export complete [fixture] [--json --yaml(-y) --just-text]
where { at-most-one [--json --yaml] }
```
```completion-case
^fixture --j⌶son -y
existing-violation=at-most-one(--json,--yaml) edits=non-worsening-only
candidate=--just-text repairs=at-most-one(--json,--yaml)
offer=--just-text edited='^fixture --just-text -y'
offer=--json edited='^fixture --json -y'
```

`exactly-one` adds an obligation: choosing neither output format is incomplete, not a reason to hide unrelated flags. The format flags rank first even though `--brief` sorts earlier.

```completion-spec
export complete [fixture] [--json --yaml --brief]
where { exactly-one [--json --yaml] }
```
```completion-case
^fixture --⌶
candidate=--json repairs=exactly-one(--json,--yaml)
candidate=--yaml repairs=exactly-one(--json,--yaml)
offer=--json edited='^fixture --json'
offer=--yaml edited='^fixture --yaml'
offer=--brief edited='^fixture --brief'
```

`requires` is directional. Once `--custom` is present, `--config` satisfies its requirement and ranks before `--cache`. The user is still free to finish the call in either order.

```completion-spec
export complete [fixture] [--custom --config --cache]
where { requires --custom --config }
```
```completion-case
^fixture --custom --ca⌶
offer=--cache edited='^fixture --custom --cache'
```

```completion-spec
export complete [fixture] [--custom --config --cache]
where { requires --custom --config }
```
```completion-case
^fixture --custom --c⌶
candidate=--config repairs=requires(--custom,--config)
offer=--config edited='^fixture --custom --config'
offer=--cache edited='^fixture --custom --cache'
offer=--custom edited='^fixture --custom --custom'
```

`overrides` is not an error: the last occurrence wins, including one to the right of the cursor. Use `excludes` to forbid a specific pair, or `terminal` for a flag that must stand alone among the proved options in this profile.

```completion-spec
export complete [fixture] [--track --no-track]
where { overrides [--track --no-track] }
```
```completion-case
^fixture --tr⌶ --no-track
candidate=--track overrides(--no-track,--track) selected=--no-track
offer=--track edited='^fixture --track --no-track'
```

```completion-spec
export complete [fixture] [--color(-c) --plain(-p)]
where { excludes --color --plain }
```
```completion-case
^fixture --co⌶ -p
owner=fixture/option-name blocked=--color rule=excludes(--color,--plain) retained=-p@14..16
```

```completion-spec
export complete [fixture] [--version --verbose]
where { terminal --version }
```
```completion-case
^fixture --vers⌶ --verbose
owner=fixture/option-name blocked=--version rule=terminal(--version,--verbose) retained=--verbose@16..25
```

## Repair a misspelled constraint

```completion-invalid
export complete [fixture] [--json(-j) --yaml(-y)]
where { at-most-one [-j --yaml] }
```
```completion-error
spec:2:22: CPL006 at byte 71: unknown canonical option -j; use canonical --json
```

Change `-j` to `--json`. Constraints are written with canonical keys; users can still type either spelling. `inspect` displays the compiled keys and rules.

## Refresh a vendor pack without losing your changes

Run the offline diff between the two bundled JJ releases:

```sh
python3 devdocs/completion-prototype/vendor.py diff
```

Find `[jj run --sparse-patterns]` in the added rows. A patch for that slot is valid on 0.46.0 but not on 0.45.0. To reproduce the repair without touching your configuration, create a scratch directory and use its `active.json` below:

```sh
mkdir -p ./completion-workshop-scratch
python3 devdocs/completion-prototype/vendor.py refresh --release 0.46.0 \
  --overlay devdocs/completion-prototype/vendor-jj-0.46.0-overlays.json \
  --active ./completion-workshop-scratch/active.json
```

Run the same command with `--release 0.45.0`. The failure names overlay row 5, the missing canonical option, and the base route. `active.json` still holds the newer version. To complete the rollback, keep `--release 0.45.0` and select `vendor-jj-overlays.json` instead. The four portable patches survive. The automated `vendor.py check` compares the rollback byte-for-byte against the original 0.45.0 snapshot. Never delete the active file in order to get a refresh to pass.

## Assert the edit and final cursor

Copy this block into a text file and run `author.py check-examples FILE`. `--for` names the canonical option even when the example uses its short alias. The result must match both the exact edited text and the final cursor, including retained arguments. The runner parses the sample lines but never executes them.

```completion-annotations
@example "Keep the file after an attached value" --for [--language] --complete '^bat --language=py⌶ notes.txt' '^bat --language=python⌶ notes.txt'
@example "Use the same slot through its alias" --for [--language] --complete '^bat -l py⌶ notes.txt' '^bat -l python⌶ notes.txt'
export complete [bat] [...files: path --language(-l): words [rust python nu]]
```

Even a byte-identical edited command fails if the expected cursor is in the wrong place:

```completion-annotations-invalid
@example "Cursor inside the value" --for [--language] --complete '^bat --language=py⌶ notes.txt' '^bat --language=py⌶thon notes.txt'
export complete [bat] [...files: path --language(-l): words [rust python nu]]
```
```completion-error
example:1: Cursor inside the value: edit matches for --language; expected cursor byte 18, offered 22
```

## Complete an option value on a subcommand

Put the value domain on the route that owns the option. The root may use the same spelling with a different domain.

```completion-spec
export complete [paint] [--format: words [svg]]
export complete [paint export] [file: path --format(-f): words [png webp]]
```
```completion-case
^paint export --format=we⌶ notes.txt | lines
owner=paint/export/--format/value range=23..25
offer=webp edited='^paint export --format=webp notes.txt | lines'
```

In a standalone example file, the route comes from the declaration. The example names `--format`, even when the input uses `-f`.

```completion-annotations
@example "Complete the export format" --for [--format] --complete '^paint export -f we⌶ notes.txt' '^paint export -f webp⌶ notes.txt'
export complete [paint export] [file: path --format(-f): words [png webp]]
```

```completion-annotations-invalid
@example "Different route" --for [--format] --complete '^paint inspect -f we⌶ notes.txt' '^paint inspect -f webp⌶ notes.txt'
export complete [paint export] [file: path --format(-f): words [png webp]]
```
```completion-error
example:1: Different route: expected edited text not offered for --format
```

An attached-looking word after `--` belongs to a positional, not the option value slot:

```completion-annotations-invalid
@example "After the option terminator" --for [--language] --complete '^bat -- --language=py⌶ notes.txt' '^bat -- --language=python⌶ notes.txt'
export complete [bat] [...files: path --language(-l): words [rust python nu]]
```
```completion-error
example:1: After the option terminator: expected edited text not offered for --language
```

## Reuse a grammar without copying the router

The same `slot: domain` notation mounts the bundled revset fixture on a handwritten option. The suggestion changes only the captured bookmark, not the expression around it or the following pipeline.

```completion-spec
export complete [jj diff] [--from(-f): jj.revset --to: text]
```
```completion-case
^jj diff -f 'ancestors(mainte⌶)' --to main | lines
owner=jj/diff/--from/bookmark.ref range=23..29
offer=maintenance edited="^jj diff -f 'ancestors(maintenance)' --to main | lines"
```

The same prefix does not justify an edit if the retained expression cannot prove the capture:

```completion-spec
export complete [jj diff] [--from(-f): jj.revset --to: text]
```
```completion-case
^jj diff -f 'ancestors(mainte⌶))' --to main | lines
owner=jj/diff/--from/bookmark.ref range=23..29
result=owned-empty grammar=jj.revset reason=no-proved-capture
```

When moving to a [generated base](completion-prototype/README.md), keep the same domain in `[diff --from]: jj.revset`. The pinned inventory then supplies the signature and checks the patch against the selected release. The bundled grammar has fixed bookmark names; neither form reads a live repository.

The workshop covers static enums, canonical flags, the six finite option rules, compiler diagnostics, and literal cursor examples for root and subcommand option values. Rule examples only model known zero-arity options. They track presence, not the maximum number of occurrences of one option. The workshop does not compile whole `extern` or `def` modules or the full pack authoring syntax. The [other probes](completion-prototype/README.md) cover generated imports, native identity, and composition separately.
