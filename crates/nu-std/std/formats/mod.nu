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
export def "from ndjson" []: string -> any {
    from json --objects
}

# Convert from JSONL (https://jsonlines.org/) to structured data.
export def "from jsonl" []: string -> any {
    from json --objects
}

# Convert structured data to NDJSON (https://github.com/ndjson/ndjson-spec).
export def "to ndjson" []: any -> string {
    each { to json --raw } | to text | metadata set --content-type "application/x-ndjson"
}

# Convert structured data to JSONL (https://jsonlines.org/).
export def "to jsonl" []: any -> string {
    each { to json --raw } | to text | metadata set --content-type "application/jsonl"
}

# Convert from NDNUON (newline-delimited NUON) to structured data
#
# Blank lines and comment-only lines are skipped, since neither holds a value.
# A `null` line is kept, so `to ndnuon | from ndnuon` round-trips it.
export def "from ndnuon" []: [string -> any] {
    lines
    | where {|line| $line | str trim | $in != "" and not ($in starts-with "#") }
    | each --keep-empty { from nuon }
}

# Convert structured data to newline-delimited NUON (NDNUON)
export def "to ndnuon" []: [any -> string] {
    each { to nuon | str replace --all "\n" '\n' } | to text | metadata set --content-type "application/x-ndnuon"
}
