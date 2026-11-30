# Completion contract experiments

These executable probes test specific design choices in the [completion RFC](../completion-languages.md). They are not a completion engine, and they do not introduce new Nushell syntax or change its execution behavior.

Run `bash devdocs/completion-prototype/check.sh` from a checkout or frozen review copy. It uses `nu` from `PATH` (verified with 0.116.2) and Python, runs the mounted-plan and authoring suites, and checks the pinned vendor artifacts without a network connection. The `ed`, FFmpeg, and ImageMagick oracle tests report skips if their binaries are missing. The separate greenfield Rust probe is not part of this command: it depends on an external source checkout.

The runner reports each suite separately and exits nonzero if any suite fails, so a timeout does not hide results from later suites. To reproduce a subset, pass suite names, for example `bash devdocs/completion-prototype/check.sh request vendor`. The summary counts suites, not individual test cases or vendor skips.

The workshop, SSH quote-lens tests, and FFmpeg output-group corpus batch fixed single-line external calls. They reject AST spans crossing fixture boundaries and recover byte offsets relative to each line. Expected edits seed the parse batch, not the suggestions: the completion engine still has to produce the expected candidate, and the lift must validate the edit against Nushell's AST.

`quote_lens.py` is a separate parse-only probe for the SSH path canaries. It encodes one completed child word, adding an outer Nu quote pair only when the initial input is bare and the child encoding needs it. It checks the predicted outer AST, the exact decoded child argv, and the returned cursor. The bounded fixture admits spaces, a literal pipe, and double quotes in candidates; apostrophes, dynamic tails, and arbitrary shell grammar stay opaque. It does not register a production path completer or run SSH.

Inside an already quoted SSH tail, `cat my\ no⌶ --number` also completes from the decoded prefix `my no`. The path capture records the original byte range of each decoded fragment. A backslash and space form one indivisible fragment: the cursor between them gets no edit. The accepted edit preserves `--number` and the outer pipeline. This covers adjacent source fragments in one child word, not captures that cross separate argv elements or synthetic joins.

The same bounded path fixture can offer candidates from an already-authorized offline SSH inventory. The host supplies the alias mapping; packs cannot supply it, and a destination spelling is never an inventory key. The fixture requires a normalized effective-route excerpt and separate address and server-key pins. It checks that the excerpt agrees with the pinned hostname, user, and port, and that both `proxycommand` and `proxyjump` explicitly say `none`. There is no independent `direct` flag. A missing, conflicting, or proxied excerpt gets no inventory. Acceptance repeats that check and refuses changed pins even when candidates are identical. The excerpt is trusted fixture input, not proof of how a live SSH client will connect. The prototype does not run `ssh -G`, resolve DNS, inspect proxies, or connect. Unresolved, missing, and denied worlds never select local facts.

The bounded lens recognizes one quoted path assembled across two Nushell argv elements. For example, `^ssh web "cat 'my" "notes' --number"` decodes to `my notes`. At the end of `notes` it can complete `my notes archive.txt` by editing only the second argument. The first fragment and SSH-generated space are retained, and replay checks the exact child argv. A candidate that changes the join is refused; replacing multiple arguments at once is not implemented.

The SSH lens and the GStreamer mounts share a capture binder. A capture can carry one typed atom or an ordered tuple of atoms, with each original byte span kept separately. The SSH example records two source spans and an explicit synthetic origin between them, not an enclosing editable range. The GStreamer pad inputs still require individual, source-backed element names. Neither use lets the author relabel the projection's lexical types.

The lens can also read its own output: a second completion at the returned cursor preserves the quote envelope and retained arguments, including when it extends `my notes.txt` to `my notes.txt.bak`.

The quote lens, mounted pack router, and authoring probe share a source-coverage check. A public AST shape stream can omit a failed spread expression. Consecutive shapes alone are not proof that the arguments are contiguous: the check accounts for the original bytes between shapes and through the next pipeline boundary or end of input. Regressions confirm that an omitted spread cannot authorize a nested edit, positional suggestion, switch completion, or attached value edit.

The quote lens, mounted packs, authoring probe, and Helm fixture share a reparse check for the entire outer shape stream. After a single replacement, retained shapes must have the same role and content at the exact translated byte positions. A pipeline sibling with the right spelling but the wrong span is not a valid witness. The Helm regression specifically refuses that case even when the optional-attached option still binds correctly.

The ImageMagick fold models two stacks: image counts and settings. Against the pinned 7.1.1-47 operation source, `respect-parentheses` is itself a saved setting, and `)` consults the current option before popping settings. The optional `magick` oracle draws a pixel after `)` with and without `+respect-parentheses` inside the group. The fold's source-based assertions and the binary oracle are separate checks.

The static argv probe folds literal `xc:` images, fill settings, and parentheses up to a requested argument boundary. The nested regression checks that closing an image group can leave a saved settings frame behind, and that the next close consults the then-current flag. Unrecognized tokens in the consumed prefix withhold the result; an unrecognized suffix does not erase a proved earlier state. The nested case is model evidence, not a completed binary-oracle run.

The model also completes a single nonnegative `-delete` index from the current image group's count. It replays the proposed deletion and the retained suffix before offering indices. An empty child group never borrows the parent group's indices, and a retained deletion with an out-of-range index is reported at its argv position. This count-only subset does not model ranges, negative indices, pixel identity, or general ImageMagick argv.

The parse-only Nushell fixture lifts those indices into `^magick` with literal quoted parentheses. It requires the edited argument, retained arguments, and following pipeline to reparse at the expected byte spans. Neither the parser nor the count model runs ImageMagick.

## Edit validation through the Nushell parser

Run from the repository root with `nu` and Python 3.9+ on `PATH`:

```sh
python3 devdocs/completion-prototype/probe.py
```

The harness asks `nu -n --ide-ast` to parse fixed buffers before and after a proposed edit. No command in those buffers runs. It uses actual Nu argument spans and checks the transformed atom and all siblings, including a retained pipeline. A small, explicitly limited inner model assigns roles to the bytes of a Vim substitution and nested global body. The first inner bug it caught was not in the original RFC example: inserting the number in `s#\(x\)#\⌶#p` unescapes the retained `#` and turns it into a delimiter. `s#\(x\)#\⌶ #p` does not have that problem. A valid group number is necessary but not sufficient for accepting the edit.

The suite also covers the Vim legal-omission canary, a supported and an unsupported replacement group, UTF-8 byte boundaries, opaque interpolation, and an intentionally unsupported quote edit. Input mode is **supplied** to the probe, not parsed by it. The inner model is not a general Vim or regular-expression parser; its trace is not an independent inner oracle. The isolated Vim runs documented in [the script-language design](../completion-script-languages.md) independently check the dangerous case's meaning. The `--ide-ast` output is a public shape stream, not greenfield `Wants` evidence or a production API recommendation. A shipping integration must keep the AST, lexical provenance, and full-suffix reasoning in process.

## Reproducible vendor import and refresh

```sh
python3 devdocs/completion-prototype/vendor.py check
python3 devdocs/completion-prototype/vendor_helm.py
```

The bundled inputs are unmodified output from `jj util completion nushell` in [JJ 0.45.0 and 0.46.0](vendor-jj-releases.json), verified by digest. The author-time converter recognizes signatures as data and does not source either file or run JJ. It imports 152 routes, 2,406 options, 100 positionals, and 472 short aliases from 0.46.0. It marks 164 slot attachments opaque rather than treating vendor helper code as an authorized completion source. Five separately captured vendor help screens cross-check 93 option rows as well as positional arity, and the root screen checks 47 visible commands. This is not a claim about the availability of command semantics that help and generated signatures omit (such as accepted long aliases, conflicts, or inherited settings).

The [Helm fixtures](vendor-helm-releases.json) exercise the same canonical overlay and atomic publication code with a different input format. They contain only selected declaration columns, with original line numbers, from `helm install --help` and `helm upgrade --help` on [Helm 3.14.0](https://github.com/helm/helm/releases/tag/v3.14.0) and [3.15.1](https://github.com/helm/helm/releases/tag/v3.15.1) ([Apache-2.0](https://github.com/helm/helm/blob/v3.15.1/LICENSE)). The fixtures pin the SHA-256 of each official `https://get.helm.sh/helm-vVERSION-darwin-arm64.tar.gz` archive and the Git commit reported by the binary. The newer release adds `--hide-secret` to both sampled routes. Both versions print `--dry-run string[="client"]`, an optional **attached** value: `--dry-run=server` has a value owner, but `--dry-run server` leaves `server` positional. A route-scoped overlay completes `--dry-run=se` through the real Nu AST and keeps `--hide-secret` and the pipeline intact. A simulated arity change rejects refresh without touching the active snapshot and rollback restores exact bytes.

During capture, `helm upgrade --dry-run --help` and `helm upgrade --dry-run=server --help` succeeded on both releases. Adding `--hide-secret` in the same help-only command succeeded only on the newer release. The offline tests never invoke Helm or use a cluster. This excerpt does not import the full Cobra tree, infer rules from descriptions, run completion callbacks, or treat an unknown flag as a switch.

The Helm refresh verifies an independent SHA-256 pin for each canonical evidence record before compilation or publication. Mutating the recorded archive checksum, reported commit, or captured declaration fails without changing the active inventory. This verifies the bundled evidence offline; it does not re-download the archives or authenticate the upstream publisher.

Canonical keys and normalized bytes survive reversing declaration and option order. In the real upgrade, four routes and 72 option rows are added, and the four portable overlay bindings survive. A rollback with the new overlay fails on `[jj run --sparse-patterns]`, which does not exist in 0.45.0. The diagnostic points to the overlay row and the older base route; selecting the portable overlay restores the exact original snapshot. Neither vendor release changed arity on a common option, so tests for changed arity and duplicates still use controlled variants. In both cases a failed refresh preserves the previous bytes.

`generated_spec.py` also lowers the checked inventory into the same `Registration` and `Binding` records as the hand-authored workshop. Its `[diff --from]: jj.revset` patch binds a small tagged `ancestors(bookmark)` grammar. In `^jj diff --from 'ancestors(mainte⌶)' --to main | lines`, the grammar can replace only `mainte`; the closer, quotes, `--to` argument, and Nushell pipeline must survive reparse. The fixture tests both releases and refuses the same edit on the unpatched inventory, an unbound sibling option, or a malformed retained suffix. Bookmark choices are fixed test data, not live repository facts.

The same fixture accepts `where [diff] { excludes --stat --summary }` inside `with` as an author-supplied completion policy, not a discovered JJ restriction. The existing presence-rule compiler checks the canonical option names against the pinned signature before publication. With the grammar binding and policy on the same route, a retained quoted revset remains a `--from` operand, and a retained `-s` blocks `--stat` with its exact source span. A rejected rule refresh leaves the previous grammar binding and policy byte-for-byte intact. The line-oriented declaration is a bounded prototype, not installed Nushell syntax.

Save this as `jj-local.spec` to try the combined pack:

```nu
export complete [jj] from "jj.generated.json" with {
  [diff --from]: jj.revset
  where [diff] { excludes --stat --summary }
}
```

Preview an edit or a refused switch without publishing an inventory. Neither command runs JJ:

```sh
python3 devdocs/completion-prototype/generated_spec.py jj-local.spec --release 0.45.0 \
  --why "^jj diff --from 'ancestors(mainte⌶)' --to main | lines"
python3 devdocs/completion-prototype/generated_spec.py jj-local.spec --release 0.46.0 \
  --why "^jj diff --from 'ancestors(maintenance)' -s --st⌶"
```

A checked patch whose evaluator is not implemented (such as `jj.sparse-patterns`) still owns its slot. The preview reports `owned-opaque` and names the domain instead of treating the option as unbound or falling back to file completion.

A handwritten pack can mount the same inert grammar with `export complete [jj diff] [--from(-f): jj.revset --to: text]`. The regression compares its edits and refusals with the generated binding on the same line. `inspect` shows the grammar and capture names, not the compiled automaton. Only the bundled test grammar is recognized in this authoring slice.

Before upgrading or rolling back, run `python3 devdocs/completion-prototype/author.py diff jj-local.spec --from-release 0.45.0 --release 0.46.0`. This compares the effective inventories only if the declaration checks against both pins. An incompatible patch names the failing release and source line. The diff neither runs cursor examples nor publishes anything; use `check-examples` to test edit behavior.

The tagged grammar preview also caps proved candidates before attempting any outer reparse. If the cap is exceeded, this path reports `owned-opaque` with the budget limit and returns no partial edit list or fallback.

To check the exact edit and final cursor across releases, prepend this inert example to `jj-local.spec`. Double quotes delimit the example text, leaving the single-quoted revset intact.

```nu
@example "Finish the bookmark" --for [--from] --complete "^jj diff --from 'ancestors(mainte⌶)' --to main" "^jj diff --from 'ancestors(maintenance⌶)' --to main"
```

Run `python3 devdocs/completion-prototype/author.py check-examples jj-local.spec --release 0.45.0` and repeat with `0.46.0`. The same `author.py inspect`, `why`, and `check-examples` commands work for handwritten and generated packs; `--release` applies only to generated packs and defaults to the latest pinned release. The check verifies the canonical option on the selected route, not merely whether the output contains `maintenance`. These commands do not publish. To publish the generated pack, run `python3 devdocs/completion-prototype/author.py publish jj-local.spec --active PATH`. Publication requires the examples to pass before replacing the active inventory. A failed example leaves the previous bytes intact.

In a non-voting author walkthrough, Luna followed these steps for both releases, published 0.46.0 to a scratch file, and confirmed that moving only the expected cursor did not replace that file. The original diagnostic did not identify what differed. It now distinguishes an edit mismatch from a cursor mismatch and reports both byte offsets for the latter. This is a walkthrough of the published instructions, not a human usability trial.

Patch errors point to the original declaration line and the pinned vendor declaration, even when examples or a `where` block precede the patch. Duplicate bindings also name the first patch. These diagnostic locations do not enter the published inventory. `--why` accepts the same annotated file as `--active`; only `--check-examples` and `--active` assert the examples' outcomes.

## Greenfield parser boundary

With a checkout containing `nu_parser::Readings` and `Wants`, run:

```sh
bash devdocs/completion-prototype/run-greenfield.sh ../nushell-greenfield
```

The direct `rustc` step needs the same toolchain Cargo used; set `RUSTC` to its absolute path if the two differ. The harness links the greenfield parser and protocol crates, exercises the real `Wants::External` site, reads the selected external argument and retained argv, lifts a single quoted edit and a multi-argv edit, and reparses both. It refuses an edit that crosses a synthetic join and does not accidentally treat the following pipeline as SSH argv. It also checks native `DeclId` and typed record-field evidence without changing the signature. The checked bare `ssh` and `web` words are represented as `GlobPattern`, not necessarily `String`; the probe only admits a small provably literal alphabet. Do not generalize that rule to arbitrary AST expressions or glob expansion.

If the build driver is unavailable, `NU_COMPLETION_USE_PREBUILT=1` skips Cargo and tests against the libraries already in `CARGO_TARGET_DIR` (or the Greenfield checkout's `target` directory). This verifies those binaries only, not that they match the current checkout. The runner never switches to prebuilt mode silently.

Set `NU_COMPLETION_TYPECHECK_ONLY=1` to diagnose Rust API mismatches without linking the test executable. This uses the same library selection as a normal run. A successful type-check does not export the signature, lower the fixture, or execute any tests.

No SSH process or network call occurs. The harness models the documented space join rather than invoking OpenSSH, and it deliberately declines repaired views to avoid treating virtual bytes as editable. It does not exercise the greenfield host scheduler or complete arbitrary remote language expressions.

The runner parses [`native-publish.nu`](native-publish.nu) with real `module`, `export def`, `use`, and `alias` keywords, exports the string fields of the original module's declaration, and supplies that inventory to the standalone [`@complete` compiler](native-publish.spec). There is no manually copied field list. The fixture loader is given the owning module export's `DeclId`. The artifact checks that declaration's shape but cannot select a declaration by name. The probe follows the canonical name and alias to the same `Slot` and checks that an external homonym, a same-signature declaration imported from another module, another field, and the detached case do not inherit the domain. At a mid-token cursor the edit range comes from the original AST, not the prefix-only reading. The bridge is a fixture transport, not a Nushell parser keyword or editor installation.

A separate precedence probe reads a pre-existing `Completion::List` from an actual resolved native signature. A test overlay shadows it, an owned-empty result suppresses it, explicit local fallback delegates to it, and removing the overlay restores the identical list. The same fallback request in a nonlocal test world returns nothing. This checks the precedence contract without changing the signature or evaluating a completion callback. It is not a module-import or scheduler test.

The execution-parity regression uses the same loader. It compares calls to the **same** declaration before attachment, with a populated sidecar, with a compiled `words []` sidecar, and after detachment. An empty list owns the field without offering candidates; it is not an absent binding. An incompatible refresh must leave the previous binding intact. The test checks the resolved slot and required arity, then executes the real command with an unlisted `toml` value. Automatic publication and withdrawal on `use`/`overlay hide` and production completer integration remain unimplemented. A passing execution-parity result requires the test run, not just a passing artifact export.

The literal record fixture checks field uniqueness across the whole record, not just under the cursor. It refuses dynamic keys and spreads because they can contribute another occurrence of the bound field. This limits the completion edit, not what a native command can accept at runtime.

A separate lifecycle regression drives Greenfield's real `overlay use` and `overlay hide` parser transitions against a same-name export. It stages scope changes in a copy of the engine and checks that a failed parse leaves the visible declaration and generation intact. A worker holds a fixture reply until after shadowing and restoration; both that reply and an already displayed intent must be refused. A fresh reply must succeed. This models provider delivery with a thread and channels, not a production provider or completer integration.

**Observed bridge run (cached libraries):** signature export passed, both specs lowered, and all eight bridge tests passed, including the scope lifecycle and execution-parity regressions. The run used `NU_COMPLETION_USE_PREBUILT=1` with Rust 1.97.1 development-toolchain libraries. A fresh source build was not verified by this run.

**Fresh Linux build on `ilo-prod`.** Rust 1.97.1 built the Greenfield parser, protocol, engine and core command crates from a mirror of the working tree. The signature export, both fixture lowerings and all nine bridge tests passed. The ninth test uses `const scope = ['--namespace' staging]` followed by `^helm ...$scope upgrade no⌶ './chart' | ^local suffix`. The parser resolves the lexical constant and supplies two retained argv values. Only `no` owns an edit. Changing the constant selects a different inventory row. Changing `const` to `let` leaves the expansion opaque.

`python3 devdocs/completion-prototype/native_engine.py` independently exercises the installed Nushell engine through `commandline complete --explain` (verified with 0.116.2). It uses an ordinary Nu module as a lowering shim: an imported wrapper forwards execution to the baseline command, its parameter list or empty answer owns the site, and `null` lets the engine delegate to the command-wide source, which asks for the original native list through a baseline alias. Hiding the module returns the exact original completion trace. The test checks execution output as well as completion. The shim deliberately has its own declaration; it does not prove prospective metadata-only `use` preserves the original `DeclId`, or that the new syntax is wired into the interpreter. The preceding Rust probe tests declaration identity separately.

## Compile the authoring forms and validate one constrained edit

The [author workshop](../completion-author-workshop.md) is executable documentation. `author.py check-guide` compiles its exact declarations and checks the pasted diagnostic and edit output. `inspect` and `why` also accept a copied spec so an author can change it and rerun the case without editing the implementation.

### Reuse one lookup across command routes

`lookup kube.resources [kind: resource-kind namespace: --namespace context: --context]` binds the three keys of an offline relation to canonical scalar slot names. [`kube-resources.spec`](kube-resources.spec) attaches the same relation to `get`, `delete`, and `describe` with different positional names. The host scans the whole invocation, treats the active positional as a hole, and reports the byte spans and snapshot revision behind each lookup. The explicit offline fixture distinguishes a missing operand, an opaque value, an unindexed key, and a key with zero rows. It rejects ambiguous repeated inputs. Each candidate preserves the bytes outside the active word and is reparsed against the original call and suffix. The fixture uses one scalar key product and an exact match. Defaults, multiple relation joins and live refresh remain open.

```sh
python3 devdocs/completion-prototype/author.py why \
  devdocs/completion-prototype/kube-resources.spec \
  '^kubectl describe pod we⌶junk -n prod --context=demo | lines' \
  --inventory devdocs/completion-prototype/kube-resources.json
bash devdocs/completion-prototype/check.sh lookups
```

The same lookup can constrain a named grammar capture on an option value. The JSONPath fixture binds `--output(-o)` to `lookup kube.properties [context: --context kind: kind] within kube.jsonpath`. The inventory supplies field names and a lexical rule validates them in context. Adding a field to the inventory requires no grammar change. The `nested_routes` suite runs the same binding locally and inside a static SSH shell fragment. It also mounts one authored grammar on JJ and Mercurial registrations without adding either command to the projection code. These examples use one ASCII projection and an already adopted world catalog. The `packs.py` graph adapters still handle their own dispatch. The full FFmpeg filtergraph and cross-argument label contract remain acceptance targets.

The flag examples distinguish replacing a committed flag from filling a partial spelling. The prototype edits switches and reads retained options with known arity. `--profile=night` and `-p night` both contribute the canonical `--profile`; in `-p --json`, `--json` is an operand, not a flag occurrence. A completion may remove a hard conflict or discharge an end obligation, but it may not introduce a new hard conflict. A repair with no new obligation ranks above an unchanged or merely non-worsening edit. For larger presence groups, hard conflicts are compared by rule and canonical pair, so repairing two pairs of a three-way collision does not misclassify the surviving pair as new. Ordered overrides use argv order rather than the order in which candidates were added.

```sh
PYTHONDONTWRITEBYTECODE=1 python3 devdocs/completion-prototype/registration.py
```

A standalone compiler accepts a deliberately strict subset of `export complete` and `@complete`. Both use the same canonical binding for `bat --language`. A native field annotation resolves against an existing, fixture-supplied signature without changing it; a missing field produces a byte-addressed diagnostic. The external router uses actual Nu parser shapes to distinguish a partial `--j` from the committed short alias `-y` in the suffix, rejects the conflicting `--json` edit, and independently reparses an allowed edit to check the unchanged pipeline.

The compiler classifies all six proposed option-to-option rules: exclusion and terminal conflicts block, requirements and missing exact choices remain end obligations, and legal overrides preserve occurrence order. The workshop router distinguishes a partial command-family selector from a committed route, then binds required and rest positional slots. Where a root positional and subcommand both fit, each keeps its own owner; a positional value that spells a selector exactly may only be offered as dispatch in this profile. Its file candidates come from a fixed inventory; an unknown option before the cursor makes the later binding opaque rather than turning its possible value into a file. The compiler does not add a parser keyword to Nushell. The separate greenfield fixture checks live native attachment.

## Ordered facts and schema lookup

```sh
python3 devdocs/completion-prototype/facts.py
```

The test input is a typed event stream, not vendor syntax. An image-settings fold reads before the selected operation and tests that resuming from a checkpoint agrees with cold replay. Its two stacks preserve the difference between image membership and settings restoration. The schema lookup reads the whole call, including a context selector after the cursor. It distinguishes missing data from a closed negative, survives an irrelevant inventory change, and invalidates the negative when the exact slice gains a matching field. The diagnostic is generated from the same `Proof` that controls the result, not from a separate string lookup. The tests do not validate vendor dialect parsing, external authorization, or a production cache.

## End-to-end schema and nested graph slices

```sh
PYTHONDONTWRITEBYTECODE=1 python3 devdocs/completion-prototype/packs.py
```

[Inert registrations](packs.json) bind canonical slots to known adapters. The code compiles those bindings, finds the owning argument in `nu --ide-ast`, reads only the selected inventory, issues a candidate with its dependencies, and lifts the edit against a cold parse of the original and edited call. The first case completes a `kubectl` selector using a versioned schema and a `--context` after the cursor. The second enters the statically known SSH command tail and offers a GStreamer caps format supported by **both** pads. Changing only the sink changes the offer; changing to an unknown world keeps the slot empty instead of reusing another world's data. Both preserve a following Nushell pipeline.

A third binding uses an authored `syntax … over chars` grammar, lowered to a bounded finite automaton by `grammar.py`. Equal typed prefixes yield different values when only the retained closer changes. A further test attaches the regular adapter to a new external route by changing manifest data alone; the schema and graph fixtures still use dedicated recognizers. The jump-list pack adds nonrecursive named productions and tagged captures: in `^ssh -J 'build,e⌶,desk' target | lines`, the trace proves `hop.host[2]` and the accepted edit changes only `e` to `east`. The grammar has a finite host vocabulary and is not a complete OpenSSH grammar. The projected argument supplies a fixture-sized atom boundary. Disagreeing capture witnesses or exhausted witness budgets authorize no tagged edit. Standalone tests cover whole-word `over argv` input, nullable loops, and ambiguity. Tolerant grammar recovery and arbitrary embedded mode declarations are not implemented.

The same acceptance path rejects stale revisions, policy-generation changes, unimported packs, and relevant inventory changes, but not unrelated inventory rows. The manifest cannot declare a new adapter or grant itself network access. This is an offline experiment; policy generation is a fixture token, not an authorization system. The child adapter recognizes only a single literal POSIX invocation and one raw-video link. It does not parse arbitrary shell scripts or negotiate caps, and the pack format is fixture data rather than the proposed Nushell declaration syntax.

The pinned caps fixture shares the SSH path lens's offline route resolver. Both fixtures key inventory reads by resolved endpoint and record the host's grant generation in the edit proof. An old intent stays invalid after revocation and restoration, even if the endpoint and facts are identical. An unresolved or denied route reads no inventory. The fixture trusts the host to advance the generation on each grant change; it does not verify a live SSH connection. Earlier alias-keyed caps fixtures still test the plan algebra in isolation; they do not represent endpoint verification.

A synthetic device-list pack attaches `distinct` to the repeated `device.name` capture. At `west,e⌶,east`, both candidates parse, but `east` duplicates capture 3; the trace names both conflicting occurrences. At `west,e⌶,east,west`, the same check permits `edge` without claiming the list is now valid: the trace also reports the retained conflict between captures 1 and 4. If viable completions disagree about the retained captures, the prototype withholds the edit. This is bounded non-worsening recovery where retained syntax has a witness, not general syntax recovery. The SSH jump-list pack does not impose this constraint.

## Phase and resource witnesses

Run `PYTHONDONTWRITEBYTECODE=1 python3 devdocs/completion-prototype/modes.py`. The `ed` profile parses complete preceding lines and uses `a` and `.` to enter and leave input-text mode. The active `a` command itself does not enter the mode before a newline. An unsupported previous command yields opaque ownership rather than a claim about the current phase. The identical substitution text therefore has different owners on the two sides of the terminator. The fixed, read-only local `ed` oracle demonstrates the output difference independently.

The [`ed` phase table](ed-phases.json) is authored separately from the lexical event classifier. Tests show that removing a transition changes the result without changing the recognizer, and duplicate transitions are rejected. Unknown command-mode events stay opaque; the same events in input-text mode stay literal. The table operates on a restricted event alphabet, not arbitrary executable predicates.

The `ed` probe enters a single substitution inside a global command, offers groups only from that substitution, and checks that the edit preserves the retained roles. The same text in an input block offers nothing. A fixed local `ed` oracle verifies that accepting group 2 produces two expected substitutions. A second oracle checks that `1,2g…` preserves the address range: the first two matches change and the third stays intact. The phase probe also verifies that a subsequent append still owns its input text. An insertion at `\⌶1` is refused because it would turn the retained backreference digit into literal text. Arbitrary global command lists, address expressions, and continuations remain out of scope.

The parse-only pipeline adapter projects a multiline single-quoted literal into `^ed -s` on the same Nushell pipeline. It maps the byte cursor into the script and lifts only a proved child edit. The outer reparse must retain `ed`, its flags, and any following pipeline stage at their translated spans. This does not infer stdin from arbitrary upstream expressions and never executes the pipeline.

Before lifting, the script adapter replays submitted lines through the phase table and requires the same trace after the edit, including the first opaque barrier if one exists. The edited script must also stay within the 4 KiB fixture limit.

The nested ambiguity fixture withholds `east` when two grammar branches assign different capture owners to it, but still offers `edge` with a proved owner and leaves the Nushell pipeline intact. It does not resolve the ambiguity by choosing the first branch.

A separate fixture leaves the nested argument genuinely unfinished: `'(e⌶,west'`. An opt-in list of up to three EOF closers supplies **read-only** parse evidence. The parses for `east` disagree about capture ownership, so no edit is offered. The parses for `edge` agree, so the edit replaces only `e`; neither the retained `,west` nor the outer pipeline changes, and no virtual closer is inserted. Typing a real closer removes that ambiguity. This probe does not do general error recovery or allow a capture to consume virtual bytes.

The [versioned SSH argv table](openssh-v1.json) drives the pack's choice between the jump grammar and a child command tail. `argv_phase.py` tests the second option scan, a clustered attached operand, and a separate operand whose spelling is `--`. The composed probe offers an edit in `ssh web -J 'build,e⌶,desk'` but keeps an owned, opaque tail after either `ssh -- web` or `ssh web --`. This is a short-option subset of the POSIX-getopt profile, not a full OpenSSH parser; the table recognizes attached operands even though this pack currently edits only separate quoted ones.

For FFmpeg inside that tail, the probe lifts a second versioned route through a static simple-command view: `openssh-v1:after-destination/static-shell/ffmpeg-map-v2:map-value`. The [child table](ffmpeg-map-v2.json) binds the graph and the `-map` operands, accepts an explicit subset of output flags such as `-c:v`, `-b:v`, and `-metadata`, and recognizes plain filenames and the `-` stdout sink as output-group boundaries. Retained maps reserve labels across output groups. Twelve argv shapes run both locally and inside SSH, preserving quotes and the outer pipeline; a local FFmpeg oracle also runs the accepted stdout edit using two null outputs. Unknown child tokens and missing operands report the profile row, child argv index, and token (or end of input) and never guess arity. Runtime shell expansion remains opaque. Removing either required pack invalidates the edit; removing the unrelated kubectl pack does not. This is still a subset: it starts at `-filter_complex`, requires a map at the start of each group, and does not model all FFmpeg options, codec compatibility, or protocols.

An empty field can have a real zero-width edit span. The SSH jump-list grammar proves host ownership after `build,` or `user@`, including when a port and another hop are retained; all offered DNS and bracketed IPv6 values round-trip through the Nu AST. FFmpeg likewise offers a proved label inside empty `[]`, without changing either delimiter.

### Resolution across lexical scopes

Run `python3 devdocs/completion-prototype/scopes.py` for the correlated SQL fixture. A typed lookup examines the nearest closed scope first. Two same-priority definitions are ambiguous, not first-wins; an unknown higher-priority scope does not authorize an outer match. The trace names the competing relation spans. A real SQLite engine confirms that inner `code` shadows outer `code`, a same-level join makes `code` ambiguous, and unrelated outer `color` remains a valid completion in both cases. After lifting the edit into the Nushell literal, the probe requires both exact translated pipeline spans and the same resolved SQL declaration at its translated span. This probe recognizes only the fixture's scalar `SELECT` shape, not arbitrary SQL or program-supplied schema.

The SQL trace distinguishes an ambiguous name from a proved name whose edit fails the outer reparse. In both cases it keeps the original declaration spans. If any argument bytes are unaccounted for, the probe cannot establish the SQL site and offers no edits.

The SQL adapter supplies explicit typed visibility edges. Reordering the edges leaves the result unchanged; moving two definitions into the same priority tier makes the name ambiguous. An unindexed scope blocks lookup only if a relevant edge makes it visible at the winning tier or above. Edges in another namespace and undeclared transitive imports do not participate.

### Exhausted searches remain owned

The regular grammar pack distinguishes an exhausted search from a failed match. It shares a work budget across candidate recognition and tagged capture proof, caps pending capture interpretations at 32, and limits the projected UTF-8 input and candidate count. When a continuation would enqueue the 33rd interpretation, the regression returns `owned(opaque: budget)` and keeps just `amber`: its own parse and capture proof finished and its projected edit reparsed against the Nu AST. The unexamined branch supplies no edit and does not delegate to local completion. Adding `distinct` makes the same case withhold even `amber`, because that rule requires agreement across the candidates on retained capture identities. Separate probes exercise the 64-intent and 8 KiB caps.

The composed SSH → static shell → FFmpeg argv → filtergraph path also uses one step counter and one frame-depth account. The request reports the frame that exhausted its allowance rather than falling back. A four-frame request proves the label, a three-frame request refuses the filtergraph check, and removing one step from the measured successful proof also refuses it. A deterministic request-state probe uses that same route: a matching-revision provider reply is independently proved and lifted, a second routing branch exhausts the remaining steps in FFmpeg, and the late reply cannot reach the validator. Only the prior proof survives. Provider delivery is simulated, not a production async scheduler. The Nu AST oracle still runs out of process, outside the accounting, so none of these tests establish editor latency.

Run `python3 devdocs/completion-prototype/request.py` for the in-flight regressions. A real worker thread waits while the editor replaces its request and publishes a current proof. The late reply is refused before enqueue, and an already displayed old intent cannot be accepted. Rotation also drops replies already queued for the old request. A separate scope round trip keeps the buffer, policy, world, and final declaration identity unchanged; the earlier reply and intent are still rejected. Only the editor thread mutates request state. The inbox admits at most 64 pending tickets per request and allows one queued reply per ticket, even if two workers race to deliver it. This bounds the number of replies, not their byte size or time spent in providers. It is not a production work queue, provider cache, or mechanism for terminating a worker.

Pending-ticket saturation defers new work without sealing the request or dropping already proved edits. The trace records the limit once per request; after an existing reply is consumed, another ticket can be admitted.

The composed pack now recognizes a restricted FFmpeg filtergraph: one `split`, two declared outputs, and static `-map` references. An edit inside a map before a retained `-map '[out_main]'` can use `out_copy` but not `out_main`. The trace names both declarations and which label the suffix reserves. `modes.py` checks this against local FFmpeg on synthetic, one-frame input with output discarded. Normal completion and `packs.py` do not invoke either vendor. These probes do not implement arbitrary filtergraphs, glob maps, or a full `ed` parser.

Acceptance also recomputes the graph proof from the edited child argv. The regression bypasses candidate filtering to compare two structurally valid replacements: `out_copy` passes, but `out_main` is refused because the retained suffix already maps it. A stable outer AST and a valid capture are necessary but not sufficient to authorize the edit.

Acceptance first rediscovers the site at the original byte cursor from the current AST, then reruns the mounted caps plan or schema lookup against the reparsed capture and current inventory. A syntactically valid pixel format still needs both retained pads to support it; a field from another schema version does not become valid just because it fits the selector grammar.

Acceptance uses one work counter across the original and proposed child views. The two passes reuse the frame-depth allowance because neither is nested inside the other, but the second pass does not get a fresh work allowance. The regression removes one step from a successful acceptance and requires refusal. Nushell subprocess time is still governed separately by the AST oracle timeout.

## Council review protocol

Terra, DeepSeek, and Haiku each score the same pinned review snapshot independently. Sol iterates on design and tests and has no vote. Use the six established dimensions: small/medium authoring, generated/maintenance, nested, phase/state/graph/schema, native/compatibility, and diagnostics. Publish all 18 votes, the mean, and the cited missing evidence. Do not round a score below 9.2 up to the target. Count proof-of-concept evidence only for the specific proposition it tests; no reviewer should infer that syntax compiles, imports scale, or completion runs in the actual editor unless the named test proves it.

The 9.2 goal is a **design review score**. The separate [release gates](../completion-language-contracts.md), user trials, performance measurements, and authorization vetoes are not replaced by the score. The standing score is recorded in the [structural RFC](../completion-structure.md#council-record).
