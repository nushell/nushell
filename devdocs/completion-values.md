# Completion as values

**Design direction under test.** Keep the one-line registration for tiny specs, but stop making a grammar declaration the unit of reuse. A Nushell module should be able to **return a domain**, not just install a completer or return a finished menu. A package can ship a domain without choosing where anyone mounts it.

## Build, preview, then mount

This part runs in ordinary Nushell today with the [prototype module](completion-prototype/domains.nu):

```nu
use ./devdocs/completion-prototype/domains.nu [inventory meet words preview]

def link-formats [source: string, sink: string]: nothing -> record {
    inventory $"($source):src" | meet (inventory $"($sink):sink")
}

let formats = (link-formats camera converter | meet ([RGB RGBA] | words))

let snapshots = [
    [world name status values];
    [render 'camera:src' known [RGB RGBA]]
    [render 'converter:sink' known [RGBA NV12]]
]

$formats | preview render $snapshots --prefix RG
# {status: known, values: [RGBA], evidence: [literal 'render:camera:src' 'render:converter:sink']}
```

`meet` means *both constraints apply*. Replacing `converter` with `monitor` changes one input to the same function. The plan round-trips through NUON. The preview returns a record you can `get`, `select`, or assert against; it does not spawn the command being completed.

For a reusable grammar attachment, leave the names late-bound. `pad` declares which named capture to read and which direction to look up. The grammar supplies that capture; preview takes a fixture record instead:

```nu
use ./devdocs/completion-prototype/domains.nu pad

let formats = (pad upstream src | meet (pad downstream sink) | meet ([RGB RGBA] | words))
$formats | preview render $snapshots --captures {upstream: camera, downstream: converter}
```

Now changing the downstream element or execution world changes only the input to the **same** plan. No second provider or completion function is needed. A missing capture is `unknown`, not a reason to look at the local inventory.

**Mounting:** pipe the finished domain into `mount [gst-launch-1.0 caps.format]` to produce a single record that contains both the slot and plan. The offline importer selects the adapter from the slot, not from an author-provided capability. A vendor route patch could supply the same domain value as a standalone pack; that shared mounting API is still proposed. The concise `slot: words [a b]` spelling still lowers to a value without an extra variable or import. For native `def`s, the actual signature remains the owner of dispatch, type and arity.

## What composes, and where

| Layer | Author composes | Engine keeps responsibility for |
|---|---|---|
| Domain | Values, facts, and constraints, using Nu records, modules and pipelines | World and permissions, fact versions, bounded evaluation |
| Syntax | Reusable grammar rules with named slots; a rule may expose a child slot for another domain | Ownership, capture identity, recovery, and projection |
| Edit | Cursor examples asserting the desired result | Reversible source mapping, suffix roles, edit validation and staleness |

The larger change is the seam: **Nu runs when the plan is built; the plan runs when Tab is pressed.** Builder functions can consume tables, select a subset of a generated inventory, and return ordinary data. The engine does not evaluate those functions again on each keystroke. For contextual facts, reference a typed capture or inventory in the plan rather than interpolating `$buffer` back into a parser. The preview demonstrates named capture lookup with supplied evidence; it does not yet verify those captures against a real cursor site.

Avoid a generic `merge` for nested composition. Union, intersection, scope shadowing, and fallback say different things. In the prototype, `meet` cannot weaken an unknown or denied dependency into an affirmative answer, and a proved empty result stays distinct from either. It never falls back across worlds. A future `prefer` for ranking must not silently act like permission fallback. Grammar mounting likewise cannot grant a child authority the parent does not have.

## One mount, two projections

The [GStreamer probe](completion-prototype/packs.py) mounts the **same** plan on both local argv and an SSH tail. [`gst-domain.nu`](completion-prototype/gst-domain.nu) generates the whole checked-in mount record; a regression rebuilds it and compares the data. Running the same script with `RGB` limits both projections and invalidates old `RGBA` edits without changing a router or editing JSON. Changing the retained sink changes the offer, and changing the SSH destination changes only the inventory. A remote host literally named `local` cannot select the local inventory. Both edits preserve the enclosing quotes and Nushell pipeline; revoking the remote pad evidence invalidates only the remote edit.

Run `nu -n devdocs/completion-prototype/domains-check.nu` for the authoring checks and `python3 devdocs/completion-prototype/packs.py` for the mounted proof. The mount validator admits a bounded, caps-specific subset of the preview plans. It requires both pad dependencies so a literal list cannot bypass denial, and rejects free inventory references, unknown captures, and any attempt to specify a world in a plan node. This is one link shape, not general GStreamer parsing, a production registry, or general untrusted plan admission.

The [link grammar](completion-prototype/gst-link.grammar) binds named `upstream`, `caps`, and `downstream` captures on classified argv atoms and maps each capture back to its original token. An optional `-q` shifts their positions without changing the plan or edit logic in either projection. `python3 devdocs/completion-prototype/gst_why_test.py` also checks the Nu preview against the sealed evaluator on the same plan and facts: nonempty intersection, empty intersection, unmatched prefix, absent world, missing capture, and denied evidence. This is a differential check for the mounted subset, not a proof that every preview plan is mountable.

Grammar names are not domain input names. An adapter declares which typed capture supplies each input. A second mount binds the unchanged plan to the receiver-first `fixture-connect` grammar, which has `receiver` and `sender` captures. Tests lift an edit through that command's real Nushell spans and check known, empty, missing, and denied cases. A wrong capture type or multiple occurrences refuses the binding. `fixture-connect` is a synthetic command and is never executed; its grammar and binding types are still supplied by the engine rather than an untrusted pack.

### Diagnose an empty menu without opening the harness

From the repository root, run the read-only author tool with the checked-in mount and example inventory:

```sh
python3 devdocs/completion-prototype/gst_why.py \
  devdocs/completion-prototype/gst-domain.json \
  devdocs/completion-prototype/gst-inventory.json \
  "^ssh render 'gst-launch-1.0 videotestsrc ! video/x-raw,format=R⌶ ! videoconvert' | lines"
```

The JSON result gives the execution world, the pad reads, and the validated `RGBA` edit with its original byte range. Try changing `render` to `local`: the trace identifies the missing *remote* rows and returns no edits. Or build a narrower policy with `nu -n devdocs/completion-prototype/gst-domain.nu RGB > my-mount.json` and pass that mount as the first argument. The trace then reports a proved empty intersection rather than missing data. The tool uses the same proof and edit validator as the completion probe; it never runs the sample line.

For a script, pipe the result through `from json | get evidence.reads` in Nu to get a table of the exact reads. `evidence.capture_spans` locates both bound elements by byte range in the original Nushell buffer, even inside a projected SSH tail. `evidence.status` distinguishes `known`, `unknown`, and `denied`; `evidence.reason` distinguishes a known empty intersection from a prefix miss. Neither the CLI nor scripts have to parse the human-readable trace. `evidence` is `null` when the fixture cannot bind a caps site.

`evidence.steps` records each plan operator in evaluation order. The `inputs` of a `meet` are indexes into that list. If an intersection is empty, inspect its inputs to see whether the pads had no format in common or the author's `words` policy removed the last compatible format. The same evaluator emits these steps while computing the answer; denied and missing reads never emit values.
