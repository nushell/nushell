# Completion as interpretation, not an option tree

For data-dependent lexical boundaries, mini-scripts, and suffix constraints, see [Completing a hole in a program](completion-script-languages.md).

This extends the [completion-language RFC](completion-languages.md). It changes the proposed **core model**, not the one-line authoring syntax. A command tree is one particular way to consume tokens. It is not capable of representing what a CLI knows, when it knows it, or where a name is valid.

## 1. The missing abstraction: a partial invocation has a state and a future

SSH showed why we need projected input. The next specimens break a stronger assumption: that every fact worth completing can be looked up in the deepest syntax node. ImageMagick's setting may precede the image it affects. The name of a Bazel build flag is itself a resolved workspace label. `tmux` distinguishes the time a command is parsed from the time it executes. A GStreamer link needs a relation between two elements, not a vocabulary for one word.

Build a **pure, bounded interpreter of syntax evidence**. It may interpret a command's *description*. It must not interpret the command by running it. The question it answers is:

> Given this cursor, a frozen document, and these identified inventories, which edits can advance an interpretation without violating facts we can prove? What assumption or missing inventory would change the answer?

There are three inputs, not a monolithic parser context:

| Input | Contains | Must not contain |
|---|---|---|
| Source evidence | Lossless ranges, holes, literal or opaque argv, Nu AST roles, parsed foreign captures and their occurrence identities | Guessed values of expansions, a synthetic delimiter treated as user text |
| Invocation state | Command path or parser mode, ordered settings and scopes, bindings/import relationships, distinct committed and pending events | Subprocess handles, live connections, editable ranges that lack source evidence |
| Inventory snapshot | Named relations: symbols, flag shapes, types, graph pads and capabilities, event schedules, profiles. Each names authority, world, scope, version, freshness and coverage. | An arbitrary shell callback, or implicit permission to query a live tool |

Do not implement all three as one bag of facts. They have different provenance, stability, invalidation and authority. A shared library can offer typed APIs for querying each without teaching everyday authors those distinctions.

### The four operations (`slot: domain` still works)

1. **Bind** a semantic role to a domain. Role keys come from native `Slot`, canonical external option/position, or grammar capture. Literal words, enums, path domains, generated imports and small grammars all use the same operation. `text` owns but suggests nothing. Open vocabulary is not fallback.
2. **View** a child domain through a declared projection, with an explicit world and phase. A child under `-exec` sees argv; under OpenSSH a child sees serialized text; a tmux target is a string with dependent fields, not a shell. View format/quoting lives in an adapter, not in hand-calculated offsets. Ordinary `field: named-domain` infers the obvious decoded-word view.
3. **Carry** facts to the places that use them. The compiler derives common folds from options, aliases, sections and groups; advanced modules can declare bounded typed transitions and named relations. Cover `push/reset/pop`, `append`, first/last-wins, and declaration/reference before permitting arbitrary expressions. Read files, aliases, and pending commands through explicit imports or edges rather than dynamic variable lookup.
4. **Ask** for candidates or structural expectations using only explicit fact dependencies. A request is a relation query, not code. If stale/missing inventory can safely narrow nothing, return owned-unknown plus syntactic candidates. Query result ordering and UI ranking cannot create semantic certainty. `inspect` shows why a predicate holds, why it is conditional, or where the evidence ended.

These are IR operations, not four required syntaxes. Authors of bat, git and generated overlays write exactly the existing `slot: domain` and `where` forms. A pack that adds an enum or schema row must not write a word parser or callback to reconstruct the variables. If a feature forces new plumbing into a smaller specimen, it fails the design review.

The default view is `DecodedWord` only for a grammar declared `over chars` applied to one static, owned value occurrence with a known decode/encode pair. A structural grammar over argv, an opaque expression, a serializer spanning multiple words, or a session buffer requires an explicit adapter. SCP host paths, rsync daemon module paths, and rsync `-e` carrier argv never get merged into the same view or world merely because they have similar separators.

The author handles have one canonical representation. For example, `[jj diff --from]` denotes the route's `--from` parameter, used in a declaration, a relative `[diff --from]` overlay under `jj`, and the `why` trace. An alias spelling resolves to that key; it is not a second key. Native and grammar slots use typed paths: `[native publish target.format]` (declared field path) and `[grammar openssh.jump hop.host]` (entry-point-qualified production/capture). The parser/compiler resolves those keys to internal IDs; a runtime occurrence pairs an ID with a source or virtual origin plus repetition identity. Generated keys exclude document offsets, scope IDs, ephemeral parse-order numbers and binary paths not specified by the author.

### Separate parser phase, lexical scope, and data world

Don't collapse them into `context`:

- **Phase** determines which tokens are consumed and when facts are visible: Bazel startup vs command options; tmux parse vs execution queue; SQL meta-command vs SQL buffer vs server grammar. Parsing tmux's later entries is not evidence that their predecessors ran successfully.
- **Scope** names the part of a program that a fact can affect: current ImageMagick sequence, SQL query block, a GStreamer bin, Bazel repository mapping. A typed edge can import symbols across scopes, but a push/pop does not select a different machine.
- **World** controls what external data can answer: local project, a particular remote host, container image or target platform, tmux socket identity, database schema snapshot. Selecting a world is not granting access. It can legitimately be unknown even when scope and phase are known.

The same snippet on the same screen can contain siblings with different values of all three. Preserve each in the view/parse witness; never merge them to make an over-approximation look like a proof.

## 2. Programmatic semantics without a programming language in the hot path

### Event fold + scoped names + frozen relations

Parse each selected view into a lossless sequence/tree of events. A well-formed event has an ID, role, retained origin, payload type and phase. A scoped fold produces `state_before(event)` for earlier context, and a resume checkpoint. The complete document can also provide forward declarations or suffix constraints; gather these through a separate explicit relation. This distinction is why a later flag can invalidate an insertion but a later ImageMagick setting cannot retroactively alter an earlier image operation.

Every semantic read declares its anchor: **before an event**, **at the end of the resolved call**, or **from a named inventory snapshot**. An opaque event widens only the facts it might change. Candidate replay uses the same immutable inventories as the original query; an inventory refresh invalidates an intent that depended on the replaced data. An inventory can supply data and reference already declared domains, but cannot select a new parser or authorize a provider. Apply the same contract through the greenfield's existing delegation boundary: adapt existing quote handling, depth limits, and source inheritance rather than shipping a parallel nested-completion path. Inheritance never crosses a world boundary implicitly.

For any profile with mode changes, ship an actual versioned transition table. The default bracket form generates one; a named profile can supply a different one without inventing a new author syntax. In the OpenSSH POSIX-getopt profile, the observable core is (remaining option decoding omitted):

| State | Input | Next state / event |
|---|---|---|
| `BeforeDestination` | `--` | `LiteralDestination`; terminate option scans |
| `BeforeDestination` | non-option word | `AfterDestination`; bind destination |
| `LiteralDestination` | word | `Tail`; bind destination without restart |
| `AfterDestination` | option | `AfterDestination` or `ValueWait(slot, resume=AfterDestination)`; bind option |
| `AfterDestination` | `--` | `Tail`; consume delimiter |
| `AfterDestination` | non-option word | `Tail`; include word in child argv |
| `Tail` | any word | `Tail`; include word in child argv |

Assert the three cases `ssh web -J 'build,ed⌶'`, `ssh -- web -J 'build,ed⌶'`, and `ssh web -- -J 'build,ed⌶'`. The first reaches jump grammar, the last two cannot. Keep the owning tail and phase transition even when no child profile is available. `why` reports `AfterDestination → ValueWait(-J) → openssh.jump` or the actual `--` transition and its byte range. `find -exec` takes a different finite transition rule: `;` always resumes the parent (when passed in argv); `+` requires the appropriate final standalone `{}` operand in a valid batch form. The extension doesn't need to do completion itself. Effects on external state still are not executed by either machine.

| Question | Mechanism | Example |
|---|---|---|
| What binds this operand? | Grammar or argv router | `--=…`, cluster, delimiter, precedence, phase |
| Which setting is in effect at this operation? | Ordered event fold using a declared update | ImageMagick `-resize` consumes current sequence; parentheses open an image list scope |
| Which definition does this name resolve to? | Typed, scope-bounded lookup with declared priority/ambiguity | SQL alias/subquery, jq variables, Bazel apparent repository name |
| Which choices are compatible? | Local join over indexed facts or a finite constraint | GStreamer pad direction/caps; flags in the same group |
| Is this usable name still available for this operation? | Vendor-scoped resource lifecycle or multiplicity check after lookup | An FFmpeg link label can be in scope but already used; `split` deliberately creates separate outputs |
| Can a choice change the next parser or the allowed values? | Schema-backed symbolic lookup/refinement, finite dependent dispatch | Bazel build setting label → value type; kubectl resource → field schema |
| Has something actually happened? | Observation from a scoped, authorized inventory snapshot; otherwise unknown | tmux session creation, database DDL, build output discovery |

Model folded values as finite abstract facts (`Known`, alternatives, `Unknown` with reason, and `Impossible` for a specific interpretation). Alternatives carry guards, branch IDs and provenance. At editing sites, candidates hold their continuation, proof obligations and edit witness. An open/absent inventory edge is not a negative answer: only a closed inventory for the exact scope and version can prove nonexistence. A typed open union can suggest helpful alternatives without pretending one holds in every surviving world. No unbounded general Datalog, dependent evaluator, or arbitrary Rust callback is required. Reject cyclic effect dependencies; name-resolution cycles stop at a visited key and report incompleteness; evaluators must not keep widening a structural parse to rescue arbitrary specs.

For the first interpreter, define a fact as a finite set of witnessed possibilities plus an `open` bit. Empty/closed is impossible, `one/closed` is known, `many/closed` is finite alternatives, and `open` means there may be additional possibilities (even when the set is empty). Join of alternative readings takes guarded union and ORs the open bits. A query in one reading can reject a candidate only when its relevant domain is closed and no retained possibility satisfies the predicate. A candidate crossing readings is **certain** only when all participating readings prove it and agree on the owner and lifted edit; an edit may still be shown as conditional if at least one reading proves it, the same writable owner is established throughout, and no violated invariant or authorization check is conditional. When a bound is reached, turn the incomplete set open; don't convert a missing witness into evidence of absence. A provider request needs a single proven world and a user grant independently of all of these value classifications.

The following are specific replay and lookup contracts, not generic vendor-equivalence claims:

| Fixture | Emitted facts and decisive read | Required rival case |
|---|---|---|
| ImageMagick, `-respect-parentheses` | `EnterList` creates a child image sequence and remembers the settings as the selected profile requires. `Read` appends a potential image to the current sequence. `Apply` reads the current sequence and settings at that event. `ExitList` appends child results, and restores settings according to the profile. Image membership and settings are separate facts. | Changing a setting in a later suffix must not change an earlier `Apply` answer. Changing scope policy may change the settings after `ExitList`, without changing image membership. |
| GStreamer raw video subset | The preceding source pad and following sink pad give finite caps rows. First join by media type, then retain rows whose declared format sets intersect and whose fixed fields are compatible; a field unconstrained on either side does not filter the other. Keep runtime/sometimes pads conditional. This is a finite fixture domain, not a reimplementation of GStreamer's negotiation. | If a fixture source gives `{RGBA, RGB}` and a sink gives `{RGBA}`, suggest `RGBA`. Swapping only the known sink to `{RGB}` changes the answer to `RGB`. An absent pad-template inventory doesn't prove `RGBA` invalid. |
| tmux queued script | A parsed `new-window` may emit a `planned-window` row scoped to the pending invocation. A subsequent `select-window` can show “if created” but cannot resolve it as an observed live target. | If the same name is present in the frozen socket inventory, report the independent live evidence; if it is only planned, an inspection of live state cannot see it. |
| Kubernetes field selector | `Resource(context, group, version, kind)` plus `SelectableField(resource, field)` answers the selector, **not** arbitrary OpenAPI property traversal. JSONPath output uses a different schema relation. | Switching context on the right must invalidate the old accepted candidates; an OpenAPI property without a `SelectableField` row is not promoted to a server-supported field selector. |

#### Pinned vendor counterexamples

- **ImageMagick 7.1.1-47:** maintain separate image-list and settings stacks. `(` always saves the image list; settings are copied conditionally. `)` rejoins the images and checks the effective `respect-parentheses` setting at **close**, not just at entry. Explicit `{` and `}` act on settings. Compare `-fill red -respect-parentheses '(' -fill blue ')'` against a variant inserting `+respect-parentheses` inside the group; check the subsequent draw with a one-pixel oracle. Also compare `magick xc:red '(' +cl⌶ ')' null:` with a variant lacking the saved image; only the first has a proved source for `+clone`. Import arity by spelling (`-set` takes two operands; `+set` takes one). [Operations](https://github.com/ImageMagick/ImageMagick/blob/7.1.1-47/MagickWand/operation.c#L5000) · [Option table](https://github.com/ImageMagick/ImageMagick/blob/7.1.1-47/MagickCore/option.c#L1115).
- **tmux 3.5a:** `tmux if-shell -F '1' 'split-window -⌶; select-pane -t :.0' 'display-message nope' ';' display-message done` nests a parseable command string inside an argv command sequence. Accepting `h` must retain the inner suffix, alternate branch, and outer sequence. Test an escaped trailing semicolon independently. Parsing either arm is not evidence that it ran; the client must not present targets established only in a conditional arm as live. [Argv parsing](https://github.com/tmux/tmux/blob/3.5a/cmd-parse.y#L1042) · [Queue behavior](https://github.com/tmux/tmux/blob/3.5a/cmd-if-shell.c#L64).
- **Kubernetes v1.32.0:** the upstream `Shirt` fixture has `spec.color` selectable in `v1` and `spec.hue` in `v1beta1`. At `kubectl get shirts --field-selector 'spec.co⌶=blue,metadata.name=shirt1' --context fixture`, offer `spec.color` under the `v1` discovery snapshot. Change only the resolved version and require `spec.hue` at `spec.⌶`. For multiple requested resource types, a field is universally supported only with evidence for all of them. Test an ordinary nonselectable property, a switched context without a snapshot, and a refresh between proposal and acceptance. [Versioned fixture](https://github.com/kubernetes/kubernetes/blob/v1.32.0/staging/src/k8s.io/apiextensions-apiserver/test/integration/fieldselector_test.go#L56) · [OpenAPI extension](https://github.com/kubernetes/kubernetes/blob/v1.32.0/staging/src/k8s.io/apiextensions-apiserver/test/integration/fieldselector_test.go#L497).

Sol checked representative argument boundaries for these cases with Nu 0.116.2 and an argv printer. The proposed completions and vendor oracles have not run. Count any per-vendor adapter code and maintenance in the authoring trial; moving complexity from the spec into an adapter is not a usability improvement by itself.

### Use demand-driven work, never eagerly build “the graph of the CLI”

Borrow [Salsa](https://salsa-rs.github.io/salsa/) style tracked queries and [scope graphs](https://spoofax.dev/references/statix/) only where there is a dependency worth representing. Cache local range parses by input and adapter version; cache folds by checkpoint plus event; cache lookups by inventory identity and selected keys. Intern evidence and use bounded witnesses. Track dependencies on inventory **rows or closed-world slices** (so adding a row invalidates an old negative answer). An edit at the end of a graph must not trigger a scan of installed plug-ins; editing `--context` must invalidate every dependent schema answer even if no argument span changed. Do not reuse parse checkpoints across changed mode, projection, or grammar versions. Actual cache design is tested against a cold recomputation oracle.

Single revision capture: `document seq + cursor + semantic scope seq + capability seq + inventory set`. Recompute or discard UI results when relevant inputs change; apply only to the exact revision that issued the edit. Snapshot rows must never carry grants. An asynchronous refresh prepares immutable data outside the pure editor query, then publishes an inventory revision. For locality and reproducibility the default modes are static/default/adopted offline inventory; live requests are separate opt-in work. Projects can provide metadata without receiving authority to launch their programs.

### Make composability checkable

Tree-sitter's named nodes and CodeMirror's mixed views show how to connect syntax. [SDF3](https://spoofax.dev/references/sdf3/) adds a useful challenge: if independently named grammar fragments are composed, precedence, disambiguation and layout still need a contract. We deliberately support **sealed named extension points**, not unreviewed production union into every installed grammar. Extensions declare input view, ownership claim, accepted set, priority boundary, schema version and conformance cases. Registration either proves disjointness for the finite domain, supplies an explicit deterministic choice, or keeps separate bounded interpretations. Runtime rank is never the ambiguity rule.

| Prior art | Use | Deliberately don't copy |
|---|---|---|
| [Tree-sitter queries](https://tree-sitter.github.io/tree-sitter/using-parsers/queries/1-syntax.html), [Lezer](https://lezer.codemirror.net/docs/guide/), [CodeMirror mixed languages](https://codemirror.net/examples/mixed-language/) | Named captures, mounted views, recovery and incremental parsing | An included range or mounted subtree is not necessarily a reversible edit lens; these examples do not decode and re-encode multi-argv shell text |
| [Janet PEG](https://janet-lang.org/docs/peg.html), [complgen](https://github.com/adaszko/complgen/blob/master/ARCHITECTURE.md) | Composable patterns as data; regular/DFA baseline for literal completion | First success can erase a hole's other viable readings; pure specs cannot embed arbitrary actions |
| [SDF3](https://spoofax.dev/references/sdf3/) and [Statix](https://spoofax.dev/references/statix/) | Modular grammar contracts and explicit binding scopes, paths and resolution | One general solver over all syntax and semantics on each Tab |
| [Rascal parse trees](https://www.rascal-mpl.org/docs/Library/ParseTree/), [Xtext scoping/linking/serialization](https://eclipse.dev/Xtext/documentation/303_runtime_concepts.html), [MPS projectional editor](https://www.jetbrains.com/help/mps/editor.html) | Separate lossless parse, typed links and serialization; require a structurally valid inverse edit | A second Nushell AST or forcing the user to edit a projection instead of text |
| [Cobra dynamic completion](https://cobra.dev/docs/how-to-guides/shell-completion/), [PowerShell argument completers](https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.core/register-argumentcompleter), [Fish `complete`](https://fishshell.com/docs/current/cmds/complete.html) | Directives, known/bound parameters, explicit path suppression, and low ceremony | Presenting a dynamic script's results as a durable schema or as authorized to run by virtue of being installed |
| [LSP 3.17](https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/) | Version-aware editor sessions and client capability differences | Treating delayed `completionItem/resolve` as permission to change the validated primary edit or using LSP position units internally |

## 3. Big examples selected by the class of problem they break

Each line is a **fixture target**, not a claim about stock completion. `⌶` marks the cursor. Unknown facts and absence of authorization are as important as positive results.

| Specimen | Cursor case and what the naive option tree gets wrong | Data authority and negative case |
|---|---|---|
| [Bazel client/server](https://bazel.build/run/client-server), [Starlark build settings](https://bazel.build/extending/config), [query grammar](https://bazel.build/query/language) | `bazel --output_base=/cache build --//cfg:flavor=de⌶ //app:bin`: startup scope precedes `build`; the flag name is a workspace symbol and selects a value schema. `bazel query 'deps(//app:bi⌶, 2)'` uses a view and retains its suffix. | Workspace build-settings inventory and repository mapping, keyed by workspace revision; Starlark can compute metadata. Use a declared fixture/offline index, never start the daemon or evaluate Starlark on Tab. Bazel string build settings do not inherently supply an enum: the fixture must label any additional choices as project hints. |
| [Gradle task CLI](https://docs.gradle.org/current/userguide/command_line_interface.html) | `gradle :app:test --tests 'org.acme.Sm⌶' :lib:check`: task path is a symbol and `--tests` belongs to the selected task, not the later task or every project. | Workspace model snapshot; configuring Gradle can execute project code. Missing task model gives known syntax but no guessed task names or task options. |
| [Cargo aliases / external commands](https://doc.rust-lang.org/cargo/reference/external-tools.html) | `cargo xtask ⌶`: could be a Cargo alias or a custom `cargo-xtask` executable. Its user-facing name is not its low-level argv layout. | Frozen config and declared executable inventory; do not run discovered plug-ins to guess their flags. A wrapper affects argv provenance and may add syntax, not just rename the head. |
| [Terraform provider schema](https://developer.hashicorp.com/terraform/cli/commands/providers/schema), [resource addressing](https://developer.hashicorp.com/terraform/cli/state/resource-addressing) | `terraform plan -target='module.web.aws_instance.worker["blu⌶"]'`: provider schema knows resource *types*, but module instances and keys come from configuration/planning/state, with different certainty. | Keep schema and instance inventories distinct. No plan, provider execution or backend reads on Tab; an unknown `for_each` key stays unknown. Terraform's schema JSON is explicit acquisition, not evidence that provider bootstrap is inert. |
| [Kubernetes discovery/OpenAPI](https://kubernetes.io/docs/concepts/overview/kubernetes-api/), [kubectl JSONPath](https://kubernetes.io/docs/reference/kubectl/jsonpath/) | `kubectl --context demo get widget -o 'jsonpath={.items[*].spec.repl⌶}'`: resource type, API version and list wrapper select the fields inside a template; the grammar isn't a JSONPath clone from another product. `kubectl exec … -- …` may change data world again. | Identified discovery+OpenAPI snapshot for `demo`; live object/label data require a different capability. An arbitrary CRD, preserved unknown schema subtree, or switched cluster cannot see stale local/old-context schema. |
| [ImageMagick command-line processing](https://imagemagick.org/command-line-processing/) | `magick a.png \( b.png -resize 50% \) -co⌶ out.png` shown in POSIX notation; quote `(` and `)` as argv in Nu. Image stack, image settings, operators and parentheses are ordered; `-respect-parentheses` affects settings scoping. Model interesting states such as whether an operation sees one image or a sequence, not merely presence of `-resize`. | Track only possible counts/types from syntax or a separately supplied metadata snapshot; file decode is not required just to suggest a safe flag. An opaque `@` source or format must widen the modeled state instead of inventing a known image count. |
| [GStreamer `gst-launch-1.0`](https://gstreamer.freedesktop.org/documentation/tools/gst-launch.html), [pads and capabilities](https://gstreamer.freedesktop.org/documentation/application-development/basics/pads.html) | `gst-launch-1.0 videotestsrc ! 'video/x-raw,format=RG⌶' ! videoconvert ! autovideosink`: caps fields are typed and links meet constraints of pads on **both** sides. Named selectors `branch.` resolve element/pad identities; dynamic pads mean a viable template is not a successful negotiation. | Plug-in registry fixture carries pad templates, directions, caps, and static/sometimes/request availability. Never instantiate plug-ins or start a pipeline. Unknown caps must not eliminate a potentially valid candidate. |
| [tmux command parsing](https://man.openbsd.org/tmux) | `tmux bind-key X { new-window -n scratch ; select-window -t :scr⌶ }` shown in tmux config notation. Braces are tmux command-list syntax in that frame, not Nu blocks. Stored commands run later; a queue may wait for shell work. A `scratch` declaration can be a hypothetical target, not a claim it exists in live state. | Socket/session/context inventory is separate from parsed command intent. No shell/run jobs or live server mutation to predict a queued result. Quote or project the brace body explicitly when embedded in Nu. |
| [PostgreSQL psql](https://www.postgresql.org/docs/current/app-psql.html) | In a saved fixture `SELECT u.na⌶ FROM users AS u WHERE u.enabled;` resolve `u` from text to the right. On a separate line `\d public.us⌶`, the psql meta-command grammar and catalog take over. psql variable interpolation and commands that execute a query buffer are not SQL syntax. | Explicit catalog/profile and no database command execution. A SQL declaration in an unsubmitted buffer is only a hypothetical delta, never persisted in catalog facts. |
| [SQLite CLI](https://sqlite.org/cli.html) | `.schema us⌶` resolves through a dot-command grammar, while an unfinished multi-line SQL statement remains in SQL mode; switching databases changes the visible catalog. | Known session mode and explicit catalog snapshot. In an analogous psql comparison, `\copy` uses client-side file I/O while SQL `COPY` can use server-side files. Don't send a local path provider to both. |
| [GDB command options](https://sourceware.org/gdb/current/onlinedocs/gdb.html/Command-Options.html) | `gdb -ex 'print thing.mem⌶' ./demo`: command string contains GDB syntax and expressions scoped to a selected language/frame; another `-ex` can change that frame at runtime. | Offline debug-info index plus a selected program/language profile. No loading/running the inferior or selecting live frame state. Treat queued frame changes as unknown without a snapshot. |

The corpus should include pairs, not one-off demos: **tmux/psql** for phases, **Bazel/Terraform** for configuration-dependent symbols, **GStreamer/ImageMagick** for graph vs sequence semantics, **kubectl/SSH** for separate data worlds. An adapter which privately implements completion policy rather than returning the same views and evidence must justify its existence with a second consumer or stay outside core.

## 4. The author experience: imports first, custom semantics last

Use layers that can be learned independently:

1. **Add a spelling:** a single bracket declaration or a one-line overlay. Nothing knows about events or worlds until a case uses them.
2. **Reuse a pack:** bind a standalone named grammar or standard relation to a slot. E.g. an author attaches an existing Kubernetes template grammar plus the resource binding. The pack owns `.items` rules; the command author supplies a profile and does not implement JSONPath.
3. **Publish a pack:** package a typed relation/schema and a domain backed by it. The selector is a stable role or capture, not a regex on the line. A reused pack displays its declared inputs and effects in help.
4. **Extend semantics:** add a finite transition or a sealed extension point only when a real command defeats the first three. Bind host-provided adapters using named inputs. Use a small number of reviewed native adapters for offsets and serializers; they cannot inherit the caller's grants or start programs simply because they can parse.

Two sketches to pin down what belongs where (notation illustrates contracts, not additional proposed Nu keywords):

```text
kubectl:get.output
  resolve format from the output value discriminator (jsonpath= / …)
  enter kubectl JSONPath projected value
  bind root schema from inventory KubeOpenAPI using {context, apiResource, resultShape}
  select properties from that schema along parsed segments
  offer names as logical segments, preserving template delimiters
  if schema absent: keep grammar syntax, report owned-unknown fields

ImageMagick invocation
  EnterImageList → push image-list scope
  Set(option,value) → update named setting per verified dialect policy
  Read(input) → append abstract image cardinality, capture settings in effect
  Apply(operation) → consume declared input cardinality; abstract-transform list
  ExitImageList → join results; restore settings only under configured semantics
```

**Proof-oriented UI:** show `Spec → role → phase/scope/world → boundary → facts → edit`. For `kubectl … spec.repl⌶`, explain `no fields: demo OpenAPI snapshot has no Widget schema`, not “no results.” For a conditional pad suggestion, show “caps match; pad is dynamic.” A successful explanation and an edit use the same evidence; do not retrofit reasons to a ranked string. Structured fixes may change a different role (such as selecting an available API version) only as a separately accepted, fully validated transaction. Ghost text remains a narrow stable subset.

## 5. What to build first and what would falsify this

Keep the original first slice (`bat`, conflict, native field, generated overlay, quoted value and `find -exec`). Then use **two** vertical slices to test the bigger claim without a feature shopping list:

1. **Bazel offline build-setting + Kubernetes schema**: publish two small, real-shaped inert inventories. Changing only the owning workspace/cluster must change data candidates and invalidate negative answers, but leave parsing and authored specs untouched. Use one typed dependent lookup implementation and versioned authority rules. Test identical token strings in conflicting worlds, absent vs empty inventory, and incomplete suffix.
2. **ImageMagick ordered state + GStreamer graph**: declare a handful of real operators and pad templates. A later setting must not affect an earlier operator's context; editing a downstream caps constraint must affect upstream link choices where both bindings are proven. Use the same inspect, validation and evidence API but distinct bounded analyses. If one traversal or one enum is contorted to model both, reject that implementation and keep the algebra of input views separate from the analyses.

For FFmpeg, separate reference visibility from availability. For a pinned [complex filtergraph](https://ffmpeg.org/ffmpeg.html#Complex-filtergraphs) profile, a labeled output that must be mapped once stays a known name after a committed map, but is not another ordinary `-map` candidate. In `ffmpeg … -map '[out⌶]' first.mp4 -map '[out]' second.mp4` the suffix can consume the legal use. Map semantics are not inferred just from whether names appear in scope. Use this as a smaller trial for resource lifecycles; don't impose one-use semantics on SQL aliases or GStreamer element names.

Law tests: edit inverse and owner preservation; replay from a checkpoint equals replay from the start; changing an irrelevant row doesn't change an answer; adding a row invalidates a relevant closed negative; indexing/ranking/refresh cannot manufacture a grant; no claim of liveness from a pending event; native eval parity; unknown inputs never become negative proof. Measure hot/cold with the explicitly named corpus and cold recomputation as oracle.

**Scope cut:** no query-language engine in v1; no indexer, provider runtime or incremental parse mandated in the first crate. Keep names in typed tables, a finite fold for transitions, one cursor query, lazy lookups and two projection kinds. No global rewrite of Nu syntax. Make the architecture earn complexity by making one new real CLI easier to author after the mechanisms are reused. The [acceptance contract](completion-language-contracts.md) remains the executable target, distinct from a council's assessment of the design.

### Advanced acceptance extension

Run the original eight buckets unchanged. Add these two stress buckets to any claim of *structural* coverage. Each cell lists distinct half-point checks; both rows require at least 19 of 20 and the original safety vetoes. Capture cold replay and sealed held-out variants before running, as in the main contract.

| Bucket | C1–C8: candidate and ownership | E1–E4: edit and evidence | A1–A4: author work | D1–D4: diagnostics and boundary |
|---|---|---|---|---|
| Project and schema | Bazel startup ownership; build flag label; build flag value type; Bazel query target; kube format dispatch; kube JSONPath field; kube selectable field; kube context from suffix | switch only inventory and get new type choices; retain Bazel expression tail; retain JSONPath template delimiters; suppress stale acceptance after context switch | attach workspace inventory; add one typed build setting; attach kube inventory; add selectable field without parsing code | missing vs closed-empty; wrong cluster rejected; relevant negative invalidated by new schema row; unavailable inventory starts no subprocess |
| Sequence and graph | ImageMagick current sequence; active settings; nested image scope; setting restoration; source caps; sink caps; media type intersection; dynamic pad conditional | replay equals cold fold; unused suffix doesn't change earlier setting; downstream caps change link choices; graph edit preserves foreign delimiter | add a setting; add an image operator; add a pad template; change caps rule within fixture domain | unknown image count; missing caps inventory; runtime negotiation not claimed; cap-exhaustion state is open |

### Council record

Frozen snapshot `/tmp/nu-completion-review.noNjgvcO` (58 files, manifest SHA-256 `3f37741bce2c0de4c5eb20df1c91b26bc2b405e914f2ed06ce4f1c64a51c828a`):

| Voter | Small/medium | Generated | Nested | Structural | Native | Diagnostics |
|---|---:|---:|---:|---:|---:|---:|
| Terra (102) | 9.1 | 8.5 | 8.7 | 8.6 | 8.5 | 8.6 |
| DeepSeek (101) | 8.5 | 8.5 | 8.0 | 7.5 | 8.5 | 8.5 |
| Claude Haiku via `claude2` | 6.0 | 7.0 | 5.0 | 6.0 | 5.0 | 5.0 |

The mean was **135.5 / 18 ≈ 7.53**. Terra and DeepSeek cleared the design for paired Greenfield API redesign. Haiku requested that nested projection preserve child witnesses and that the parser probe exercise real script contexts. The follow-up preserves child explanations and reports failed lift checks. It exercises lexical constant scopes in `def`, `do`, and `each` bodies and refuses runtime and shadowed values. The new acceptance probe uses the existing request coordinator to revalidate a projected edit and refuse stale requests. These follow-ups were executed on `ilo-prod` and are outside the scored snapshot. Graph and phase composition, a shared argv walk, production metadata publication, and independent author trials remain open. The full Greenfield prototype run passed **19/19** suites and the Rust bridge passed **9/9** plus signature export. Two optional ImageMagick oracles were skipped.

Frozen snapshot `nrlg9dcg` (53 files; manifest SHA-256 `c5c72e00e370d096e7dca749d6e04f5b5baceeea3f12cda88f3a9db6e815ed79`), **awaiting review**. The offline runner passed 17/17 suites on this snapshot with Nu 0.116.2, including 36 mounted-pack tests and all 28 workshop examples. Two ImageMagick 7 oracle tests were skipped. The cached Greenfield bridge passed eight tests plus the separate signature export; this is not fresh-build evidence. Nori accepted review requests for Terra (`task-98`), Haiku (`task-99`), and DeepSeek (`task-100`). No grades received yet.

The working-copy bridge now passes `rustfmt --edition 2024 --check` and matches the frozen bridge after applying rustfmt. Its eight tests and separate signature export passed again against prebuilt libraries. Neither the formatting change nor this ledger update changes the review manifest, and the rerun does not verify a fresh source build or workspace Clippy.

Frozen snapshot `hr32bisu` (SHA-256 `b27ef8a9e313e068d629685e676d99fd4923603e7f8317d5750c3cac5b0e6397`), **partial round**:

| Voter (task) | Small/medium | Generated | Nested | Structural | Native | Diagnostics | Sum |
|---|---:|---:|---:|---:|---:|---:|---:|
| Terra (94) | 9.2 | 9.3 | 9.3 | 9.2 | 9.0 | 9.2 | 55.2 |

Terra verified all 52 files and rated the design **9.20**. Haiku (95) and DeepSeek (96) returned no grades because of provider quota; there is no council mean for this round. Terra requested one composed test covering a delayed provider reply and a displayed intent across real Greenfield overlay transitions.

Frozen snapshot `x42npxos` (SHA-256 `497e68d9ec264db41e297c9b5295cc8b370d6735663772da82689f59b74517a1`), **partial round**:

| Voter (task) | Small/medium | Generated | Nested | Structural | Native | Diagnostics | Sum |
|---|---:|---:|---:|---:|---:|---:|---:|
| Terra (91) | 9.2 | 9.2 | 9.3 | 9.0 | 9.0 | 9.2 | 54.9 |
| Claude Haiku 5.5 (93) | 8.0 | 8.5 | 8.0 | 7.5 | 7.5 | 8.0 | 47.5 |

Both reviewers verified the manifest. DeepSeek (92) returned no grades due to a provider quota. Do not compute a council mean from this partial round: even six perfect remaining votes would give at most **162.4 / 18**, below the required **165.6 / 18**. Terra requested post-edit recomputation of semantic state under nested projection; Haiku flagged that direct-route classification remains host-asserted.

Frozen snapshot `v11zfxq3` (SHA-256 `caa43f10319f23d11c7f6e7f1e4aaee9ed748eeff520fce44294a870ca5eb316`):

| Voter (task) | Small/medium | Generated | Nested | Structural | Native | Diagnostics | Sum |
|---|---:|---:|---:|---:|---:|---:|---:|
| Terra (88) | 9.2 | 9.2 | 9.3 | 9.0 | 9.0 | 9.2 | 54.9 |
| DeepSeek (89) | 9.1 | 9.2 | 9.2 | 9.0 | 8.9 | 9.2 | 54.6 |
| Claude Haiku 5.5 (90) | 8.0 | 8.5 | 8.0 | 7.5 | 7.5 | 8.0 | 47.5 |

**157.0 / 18 = 8.72222…**. All three verified the 52-file manifest. DeepSeek reran the generated and quote-lens suites; registration reruns hit timeouts. Principal gaps: native lifecycle over real overlay transitions, an executed Greenfield bridge against a fresh build, and independent endpoint evidence rather than a configuration fingerprint. Later worktree changes are not part of this vote.

Frozen snapshot `lDMkfc` (SHA-256 `b6c625004eeb5a1e802e72e9edc9df50a9d627852c9095484fb896a25d870c93`):

| Voter (task) | Small/medium | Generated | Nested | Structural | Native | Diagnostics | Sum |
|---|---:|---:|---:|---:|---:|---:|---:|
| Terra (85) | 9.2 | 9.0 | 9.3 | 9.0 | 9.0 | 9.2 | 54.7 |
| DeepSeek (84) | 9.0 | 9.1 | 9.1 | 9.0 | 8.8 | 9.1 | 54.1 |
| Claude Haiku 5.5 (86) | 7.5 | 8.5 | 8.0 | 7.0 | 7.0 | 8.0 | 46.0 |

**154.8 / 18 = 8.6**. All three reviewers verified the manifest; DeepSeek and Haiku reran the three quote-lens tests. The review does not establish a fresh Greenfield build or full-suite pass. The remaining mechanism gaps include native module-load attachment, capture provenance across synthetic argv joins, and refusing stale SSH inventory when the same destination alias resolves differently.

Frozen snapshot `3fhO4g` (SHA-256 `13e909d5e390bce7e62337bd43192a4ff5afbe12ff0bac14b23acdd3e82254f9`):

| Voter (task) | Small/medium | Generated | Nested | Structural | Native | Diagnostics | Sum |
|---|---:|---:|---:|---:|---:|---:|---:|
| Terra (81) | 9.2 | 9.0 | 9.2 | 9.0 | 8.9 | 9.2 | 54.5 |
| DeepSeek (83) | 9.0 | 9.1 | 9.0 | 9.0 | 8.6 | 9.1 | 53.8 |
| Claude Haiku 5.5 (82) | 7.5 | 8.5 | 7.5 | 7.0 | 6.5 | 7.5 | 44.5 |

**152.8 / 18 = 8.48888…**, calculated from the individual dimensions; DeepSeek's reported summary total does not match its six scores. All reviewers verified the manifest. DeepSeek reran the quote-lens suite; the full snapshot suite was not verified. The reviews called for multi-fragment binding, re-completion after the lens introduces quotes, and actual interpreter evidence for native declaration identity.

Frozen snapshot `fLKPOj` (SHA-256 `e6abfbb7312dfbbf219451415b6e4814399cdfa4a78e560ec46c22fe4f84c4c5`):

| Voter (task) | Small/medium | Generated | Nested | Structural | Native | Diagnostics | Sum |
|---|---:|---:|---:|---:|---:|---:|---:|
| Terra (78) | 9.2 | 9.0 | 9.2 | 9.0 | 8.8 | 9.2 | 54.4 |
| DeepSeek (79) | 8.9 | 9.1 | 8.9 | 9.0 | 8.6 | 9.0 | 53.5 |
| Claude Haiku 5.5 (80) | 7.5 | 8.5 | 7.0 | 7.0 | 6.5 | 7.5 | 44.0 |

**151.9 / 18 = 8.43888…**. The mounted second grammar and original capture spans improved reuse evidence. Reviewers identified absent quote-introducing edit evidence, scalar-only binding, and the unchecked ImageMagick binary oracle. The frozen log lists 85 tests with one skip; Haiku reported a different count, which does not affect the vote.

Frozen snapshot `Kpzas1` (SHA-256 `4d6478b72f4036ff3d044e3962f11f0261dc4d1f3899df7bc701d18a8181b6f5`):

| Voter (task) | Small/medium | Generated | Nested | Structural | Native | Diagnostics | Sum |
|---|---:|---:|---:|---:|---:|---:|---:|
| Terra (76) | 9.2 | 9.0 | 9.0 | 8.9 | 8.8 | 9.0 | 53.9 |
| DeepSeek (75) | 8.9 | 9.1 | 8.8 | 9.0 | 8.6 | 8.9 | 53.3 |
| Claude Haiku 5.5 (77) | 7.5 | 8.5 | 7.5 | 7.0 | 6.5 | 7.0 | 44.0 |

**151.2 / 18 = 8.4**. All three verified the manifest. DeepSeek and Haiku independently reran the offline checks; neither reran the external Greenfield probe. Principal gaps: typed domain reuse beyond one grammar, metadata-only native identity in the interpreter, and independent vendor checks for ordered state. Do not combine votes from newer snapshots with this round.

| Frozen snapshot | Voter (task) | Small/medium | Generated | Nested | Structural | Native | Diagnostics | Sum |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| `XtIK5C` | Terra (62) | 9.5 | 9.1 | 9.7 | 9.6 | 9.3 | 9.5 | 56.7 |
| | DeepSeek (60) | 9.2 | 9.2 | 9.2 | 9.2 | 9.2 | 9.2 | 55.2 |
| | Haiku (63) | 7.75 | 8.00 | 8.00 | 8.25 | 8.00 | 8.00 | 48.00 |
| `GY3z1T` | Terra (57) | 9.5 | 9.1 | 9.6 | 9.5 | 9.2 | 9.5 | 56.4 |
| | DeepSeek (58) | 9.2 | 9.2 | 9.2 | 9.2 | 9.0 | 9.2 | 55.0 |
| | Haiku (63) | 7.75 | 8.00 | 7.75 | 8.00 | 7.75 | 7.75 | 47.00 |

`XtIK5C` (SHA-256 `49cf0f4933fa5bd6d9adb2668e43422deb90a7ceabedf68f97fea5808f4919a4`): **159.9 / 18 = 533 / 60 = 8.88333…**. Real-engine precedence and the simulated provider budget improved this round. Outstanding findings include in-flight invalidation, explicit visibility priority, and Helm provenance enforcement.

`GY3z1T` (SHA-256 `43e0fd6d0c8aca719d5667230f9dd9449b0de82125aa3242e0d54467ce8de07a`): **158.4 / 18 = 8.8**. Helm, scoped SQL, and the FFmpeg stdout path entered the review. Neither snapshot reaches 9.2. Haiku's task 63 verified both manifests and scored from source inspection without rerunning the suites; Terra reported parser timeouts in targeted reruns.

Frozen FFmpeg output and runtime-exhaustion round `5Uvhtw` (manifest SHA-256 `d266b686c88c9ce212bedacfe171a38dfe176cbf080d7026fb607f2e6c220d7b`).

| Voter (task) | Small/medium | Generated | Nested | Structural | Native | Diagnostics | Sum |
|---|---:|---:|---:|---:|---:|---:|---:|
| Terra (54) | 9.5 | 8.8 | 9.6 | 9.5 | 9.2 | 9.5 | 56.1 |
| DeepSeek (56) | 9.2 | 9.2 | 9.2 | 9.0 | 9.0 | 9.2 | 54.8 |
| Haiku (55) | 7.75 | 8.00 | 7.50 | 7.75 | 7.75 | 7.50 | 46.25 |

Exact mean: **157.15 / 18 = 3143 / 360 = 8.73055…**. Reviewers identified cross-frame budget propagation, typed scoped resolution with ambiguity, and the unrecognized FFmpeg `-` output sink. The Helm evidence was not in this snapshot.

Frozen router-composition and repair-ranking round `D6EGhw` (manifest SHA-256 `240d4c798b18c34abed171ea51d4ada32176bbd7361b5251618be1ca82276233`).

| Voter (task) | Small/medium | Generated | Nested | Structural | Native | Diagnostics | Sum |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Terra (50) | 9.5 | 8.8 | 9.5 | 9.4 | 9.2 | 9.4 | 55.8 |
| DeepSeek (52) | 9.0 | 9.2 | 9.2 | 9.0 | 9.0 | 9.2 | 54.6 |
| Haiku (51) | 7.75 | 8.00 | 7.25 | 7.50 | 7.75 | 7.50 | 45.75 |

Exact mean: **156.15 / 18 = 8.675**. The remaining design findings included runtime exhaustion, disagreement during genuinely unfinished grammar recovery, and handling ordinary FFmpeg output groups rather than a closed list of maps. The subsequent FFmpeg corpus and empty jump-host edits were not part of this review.

Frozen SSH argv / `ed` composition round `6wP8HL` (manifest SHA-256 `799eb55e455064651aba65476e423c7a41875146d2bf6dc1e58dae0e8c6dc428`): OpenSSH argv phases select the active owner, a single global child enters substitution, and distinctness preserves an existing retained conflict without adding a new one.

| Voter (task) | Small/medium | Generated | Nested | Structural | Native | Diagnostics | Sum |
|---|---:|---:|---:|---:|---:|---:|---:|
| Terra (47) | 9.4 | 8.8 | 9.4 | 9.3 | 9.2 | 9.4 | 55.5 |
| DeepSeek (48) | 9.0 | 9.2 | 9.0 | 9.0 | 9.0 | 9.2 | 54.4 |
| Haiku (49) | 7.50 | 8.00 | 7.00 | 7.25 | 7.75 | 7.25 | 44.75 |

Exact mean: **154.65 / 18 = 1031 / 120 = 8.59166…**. This round did not meet the 9.2 gate. The reports singled out ambiguous ownership with a proved sibling, reparsing a retained replacement escape, composing a second argv router, and ranking presence-rule repairs. Later evidence is not part of this score.

Frozen authored-phase round (manifest `79d136b352c1faa07ed67e41cce39c889e6313c9934b311f534d4fc244510c6d`): route overlap, SSH user/port/IPv6 preservation, authored capture distinctness, and the `ed` phase table. The subsequent versioned SSH argv router, nested `ed` offer, and non-worsening capture recovery were not in this round.

| Voter | Small/medium | Generated | Nested | Structural | Native | Diagnostics | Sum |
|---|---:|---:|---:|---:|---:|---:|---:|
| Terra | 9.4 | 8.8 | 9.3 | 9.2 | 9.2 | 9.3 | 55.2 |
| DeepSeek | 9.0 | 9.0 | 9.0 | 9.0 | 9.0 | 9.0 | 54.0 |
| Haiku | 7.5 | 8.0 | 6.75 | 7.0 | 7.75 | 7.25 | 44.25 |

Mean: **153.45 / 18 = 8.525**. Terra reached 9.2 individually; the council did not. The three reports identified composed recovery, the SSH argv phase boundary, and nested `ed` replacement ownership as the most useful next evidence.

Frozen phase and resource round (manifest `6316365cf58fcad45bd6f5fee195ffe89bf72192dd988b82ddef092c9c427b49`): parsed `ed` input mode and FFmpeg label availability, compiler output consumed by the greenfield native fixture, and workshop checks for short values and existing conflicts. It did not yet include the single-source parsed `def`, legacy-precedence probe, or command-family router.

| Voter | Small/medium | Generated | Nested | Structural | Native | Diagnostics | Sum |
|---|---:|---:|---:|---:|---:|---:|---:|
| Terra | 9.2 | 8.8 | 9.0 | 9.0 | 9.0 | 9.0 | 54.0 |
| DeepSeek | 8.5 | 9.0 | 9.0 | 9.0 | 9.0 | 9.0 | 53.5 |
| Haiku | 7.5 | 8.0 | 6.5 | 6.5 | 7.5 | 7.5 | 43.5 |

Mean: **151 / 18 = 8.388888…**. The remaining design questions include shared authoring of stateful extensions, full command-family routing, named capture identity, and which special-language adapters still need handwritten parsing. Continue to distinguish the **9.2+** design target from release and usability gates.

Frozen workshop round (manifest `00c88197636535fd500b92dcd9d053b7a41badd0c01b80c59e70f67295b2d47d`): executable quickstart, regular grammar compiler, all six option rules, composed packs, and the original native overlay probe. Later work connects the compiled native attachment and fixes the workshop's short-value and existing-conflict cases; it was not part of this round.

| Voter | Small/medium | Generated | Nested | Structural | Native | Diagnostics | Sum |
|---|---:|---:|---:|---:|---:|---:|---:|
| Terra | 9.1 | 8.8 | 8.9 | 8.8 | 8.7 | 8.8 | 53.1 |
| DeepSeek | 9.0 | 9.0 | 9.0 | 8.5 | 8.5 | 9.0 | 53.0 |
| Haiku | 7.0 | 8.0 | 6.5 | 6.0 | 7.0 | 7.0 | 41.5 |

Mean: **147.6 / 18 = 8.20**. Outstanding design evidence includes a parsed mode switch, a resource whose use changes downstream availability, a wider runnable author slice, and proof that legacy completion precedence survives import and removal. The design has not achieved the **9.2** council target.

The latest frozen round (manifest `cf1be527ae9fca670a345b384d238f27f06e31ebba00e7d3569cb7143c66bb0c`) included the two-release JJ check, registration compiler, initial greenfield bridge, and abstract fact tests. The later composed packs, grammar compiler, full option-rule tests, and native alias test were not in that packet.

| Voter | Small/medium | Generated | Nested | Structural | Native | Diagnostics | Sum |
|---|---:|---:|---:|---:|---:|---:|---:|
| Terra | 8.8 | 8.8 | 8.4 | 8.2 | 8.3 | 8.5 | 51.0 |
| DeepSeek | 8.5 | 9.0 | 8.5 | 8.5 | 8.5 | 9.0 | 52.5 |
| Haiku | 6.5 | 8.0 | 6.0 | 5.5 | 6.5 | 6.5 | 39.0 |

Mean: **142.5 / 18 = 7.916666…**. The main gaps were the difference between proposed and runnable author text, integration of compiled packs with semantic analyses, and native/legacy and diagnostic coverage. Sol did not vote.

The next frozen round (manifest `2ce86de140ced050198cb0b8f3f88cf083f61f9be45be90b7d23072f81cde841`) included the original edit probe and the JJ import experiment, but not the later authoring compiler or greenfield bridge. Scores in order: small/medium, generated, nested, phase/state/graph/schema, native, diagnostics.

| Voter | Small/medium | Generated | Nested | Structural | Native | Diagnostics | Sum |
|---|---:|---:|---:|---:|---:|---:|---:|
| Terra | 8.5 | 8.0 | 8.0 | 7.5 | 8.0 | 8.0 | 48 |
| DeepSeek | 8.5 | 8.5 | 8.0 | 8.5 | 8.0 | 8.5 | 50 |
| Haiku | 7.0 | 7.5 | 6.0 | 5.0 | 6.5 | 5.5 | 37 |

Mean: **135 / 18 = 7.50**. The current goal is an independent council design score of **9.2+**. Further work addresses three common findings: compile and exercise the author-facing surface, test `Readings`/`Wants` rather than relying on the public shape stream, and make advanced facts and diagnostics executable. The separate 19/20 release rubric remains independent of the council goal.

The first independent structural round reviewed the proposal and quickstart, not a running implementation. On six equal design dimensions, Claude Haiku scored **6.33**, Terra **7.67**, and DeepSeek **8.50**: **7.50/10** across the council. Sol is the iterator, not a voting member; the earlier 7.79 figure incorrectly included it. This is not the 9.5+ target. Subsequent edits in response made the fact algebra explicit, added the advanced checklist and separated the two registration entry points. They have not been re-scored. To score the next round, pin a revision with compiler output, one real vendor refresh, a projected edit validated at the AST boundary, and saved diagnostic evidence. The separate author trials and mandatory safety vetoes remain necessary regardless of the council mean.
