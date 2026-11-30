use std/assert
use ./domains.nu [words inventory pad meet preview]

# Build one domain at author time, independent of argv and source offsets.
def link-formats [source: string, sink: string]: nothing -> record {
    inventory $"($source):src" | meet (inventory $"($sink):sink")
}

let formats = (link-formats camera converter)
let approved = ([RGBA RGB RGBA] | words)
let render_formats = ($formats | meet $approved)
let snapshots = [
    [world name status values];
    [render 'camera:src' known [RGB RGBA]]
    [render 'converter:sink' known [RGBA NV12]]
    [render 'monitor:sink' known [RGB]]
    [local 'camera:src' known [RGB]]
    [local 'converter:sink' known [RGB]]
    [restricted 'camera:src' denied [RGBA]]
]

# Preview the serialized plan, not closures or stringified Nu source.
let plan = ($render_formats | to nuon | from nuon)
let render = ($plan | preview render $snapshots --prefix RG)
assert equal $render.status known
assert equal $render.values [RGBA]
assert equal $render.evidence [literal 'render:camera:src' 'render:converter:sink']
assert equal ($plan | preview local $snapshots | get values) [RGB]
assert equal ($plan | preview missing $snapshots | get status) unknown
let restricted = ($plan | preview restricted $snapshots)
assert equal $restricted.status denied
assert equal $restricted.values []
let empty = ($plan | preview render $snapshots --prefix xyz)
assert equal $empty.status known
assert equal $empty.values []
assert equal (($approved | meet $formats | preview render $snapshots) == ($plan | preview render $snapshots)) true
assert equal (link-formats camera monitor | meet $approved | preview render $snapshots | get values) [RGB]

# Same serialized domain, different already-bound capture records.
let reusable = (pad upstream src | meet (pad downstream sink) | meet $approved | to nuon | from nuon)
assert equal ($reusable | preview render $snapshots --captures {upstream: camera, downstream: converter} | get values) [RGBA]
assert equal ($reusable | preview render $snapshots --captures {upstream: camera, downstream: monitor} | get values) [RGB]
assert equal ($reusable | preview local $snapshots --captures {upstream: camera, downstream: converter} | get values) [RGB]
assert equal ($reusable | preview render $snapshots --captures {upstream: camera} | get status) unknown
'Domain plan round-trip, composition, world isolation, and refusal checks passed'
