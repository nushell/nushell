# formats.nu
#
# This file contains helpers for formatting data in various ways.
#
# Usage:
#   use std/formats *
#   use std/formats <command name>
#
# These custom commands help `open` the files with unsupported extensions such as ndjson.
#

# Convert from NDJSON (https://github.com/ndjson/ndjson-spec) to structured data.
@example "Parse one JSON object per line" {
    "{\"name\":\"nu\"}\n{\"name\":\"nushell\"}" | from ndjson
}
export def "from ndjson" []: string -> any {
    from json --objects
}

# Convert from JSONL (https://jsonlines.org/) to structured data.
@example "Parse one JSON object per line" {
    "{\"name\":\"nu\"}\n{\"name\":\"nushell\"}" | from jsonl
}
export def "from jsonl" []: string -> any {
    from json --objects
}

# Convert structured data to NDJSON (https://github.com/ndjson/ndjson-spec).
@example "Write one record per line" {
    [{a: 1} {a: 2}] | to ndjson
}
export def "to ndjson" []: any -> string {
    each { to json --raw } | to text | metadata set --content-type "application/x-ndjson"
}

# Convert structured data to JSONL (https://jsonlines.org/).
@example "Write one record per line" {
    [{name: "nu"} {name: "nushell"}] | to jsonl
}
export def "to jsonl" []: any -> string {
    each { to json --raw } | to text | metadata set --content-type "application/jsonl"
}

# Convert from NDNUON (newline-delimited NUON) to structured data
#
# Blank lines and comment-only lines are skipped, since neither holds a value.
# A `null` line is kept, so `to ndnuon | from ndnuon` round-trips it.
@example "Parse one value per line" {
    "1\n2\n3" | from ndnuon
} --result [1, 2, 3]
export def "from ndnuon" []: [string -> any] {
    lines
    | where {|line| $line | str trim | $in != "" and not ($in starts-with "#") }
    | each --keep-empty { from nuon }
}

# Convert structured data to newline-delimited NUON (NDNUON)
@example "Write records one per line" {
    [{a: 1} {a: 2}] | to ndnuon
}
export def "to ndnuon" []: [any -> string] {
    each { to nuon | str replace --all "\n" '\n' } | to text | metadata set --content-type "application/x-ndnuon"
}
