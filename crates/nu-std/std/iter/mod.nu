# | Filter Extensions
# 
# This module implements extensions to the `filters` commands.
#
# They are prefixed with `iter` so as to avoid conflicts with the inbuilt filters.

# Returns the first element of the list that matches the closure predicate, `null` otherwise
#
# # Invariant
#
# The closure must be a predicate (returning a bool value), otherwise `null` is returned.
# The closure also has to be valid for the types it receives.
# These will be flagged as errors later as closure annotations are implemented.
@example "Find an element starting with 'a'" {
    ["shell", "abc", "around", "nushell", "std"] | iter find {|e| $e starts-with "a" }
} --result "abc"
@example "Try to find an even element" { ["shell", "abc", "around", "nushell", "std"] | iter find {|e| $e mod 2 == 0} } --result null
@example "Find the first number greater than one" {
    [1 2 3] | iter find {|e| $e > 1 }
} --result 2
export def find [
    fn: closure # the closure used to perform the search 
]: [
    list -> any
    range -> oneof<number, nothing>
] {
    where {|e| try {do $fn $e} } | first
}

# Returns the index of the first element that matches the predicate, or `null` if none
@example "Find the index of an element starting with 's'" {
    ["iter", "abc", "shell", "around", "nushell", "std"] | iter find-index {|x| $x starts-with 's'}
} --result 2
@example "Try to find the index of an even element" {
    [3 5 13 91] | iter find-index {|x| $x mod 2 == 0}
} --result null
@example "Find the index of a string in a list" {
    ["a" "b"] | iter find-index {|x| $x == "b" }
} --result 1
export def find-index [
    fn: closure # the closure used to perform the search
]: [
    list -> oneof<int, nothing>
    range -> oneof<int, nothing>
] {
    enumerate
    | find {|e| $e.item | do $fn $e.item }
    | try { get index }
}

# Returns a new list with the separator between adjacent items of the original list
@example "Intersperse the list with `0`" {
    [1 2 3 4] | iter intersperse 0
} --result [1 0 2 0 3 0 4]
@example "Intersperse a list with a string" {
    [1 2] | iter intersperse "x"
} --result [1 x 2]
@example "Intersperse leaves an empty list empty" {
    [] | iter intersperse 0
} --result []
export def intersperse [
    separator: any # the separator to be used
]: [
    list -> list
    range -> list
] {
    each --flatten { [$separator $in] } | skip 1
}

def scan-with-init [init: any, closure: closure] {
    generate {|e, acc|
        let out = $acc | do $closure $e $acc
        {next: $out, out: $out}
    } $init
    | prepend [$init]
}

# Returns a list of intermediate steps performed by `reduce` (`fold`).
#
# It takes two arguments:
# * an initial value to seed the initial state
# * a closure that takes two arguments
#   1. the list element in the current iteration
#   2. the internal state
#
# The internal state is also provided as pipeline input.
@example "Get a running sum of the input list." {
    [1 2 3] | iter scan {|x, y| $x + $y}
} --result [1, 3, 6]
@example "Append items to a list one at a time and receive all steps." {
    [1 2 3] | iter scan --fold [] {|e, acc| $acc ++ [$e]}
} --result [[], [1], [1, 2], [1, 2, 3]]
@example "Get a running sum starting from ten" {
    [1 2 3] | iter scan --fold 10 {|e, acc| $acc + $e}
} --result [10, 11, 13, 16]
export def scan [
    --fold(-f): any  # Scan with initial value.
    closure: closure # Scanning closure.
]: [
    list -> list
    range -> list
] {
    match (
        # we really need to a better way to discern why `$flag == null`
        # - `cmd`
        # - `cmd --flag null`
        $fold == null and not (if true {
            let span = (metadata $fold).span
            let src = view span $span.start $span.end
            ($src starts-with "--foo" or $src starts-with "-f")
        })
    ) {
        # --fold
        false => { scan-with-init $fold $closure }
        # no --fold
        true => {
            peek 1 | metadata access {|md| match $md.peek.value {
                [] => []
                [$init] => { skip 1 | scan-with-init $init $closure }
            }}
        }
    }
}

# Returns a list of values for which the supplied closure does not return `null` or an error.
#
# This is equivalent to 
#
#     $in | each $fn | where $fn
@example "Get the squares of elements that can be squared" {
    [2 5 "4" 7] | iter filter-map {|e| $e ** 2}
} --result [4, 25, 49]
@example "Drop values that cannot be converted to an int" {
    ["1" "two" "3"] | iter filter-map {|e| $e | into int }
} --result [1, 3]
@example "Use null to drop values" {
    [1 2 3] | iter filter-map {|e| if $e == 2 { null } else { $e } }
} --result [1, 3]
export def filter-map [
    fn: closure                # the closure to apply to the input
] {
    each {|$e|
        try {
            do $fn $e 
        } catch {
            null 
        }
    } 
    | where {|e|
        $e != null
    }
}

# Maps a closure to each nested structure and flattens the result
@example "Get the sums of list elements" {
    1..3 | iter flat-map {|e| 0..<$e | each { $e } }
} --result [1, 2, 2, 3, 3, 3]
@example "Flatten a list of lists" {
    [[1 2] [3]] | iter flat-map {|e| $e }
} --result [1, 2, 3]
@example "Duplicate every element of a range" {
    1..2 | iter flat-map {|e| [$e $e] }
} --result [1, 1, 2, 2]
export def flat-map [
    fn: closure              # the closure to map to the nested structures
]: [
    list -> list
    range -> list
] {
    each --flatten $fn
}

# Zips two structures and applies a closure to each of the zips
@example "Add two lists element-wise" {
    [1 2 3] | iter zip-with [2 3 4] {|a, b| $a + $b }
} --result [3, 5, 7]
@example "Combine names and scores into strings" {
    ["a" "b"] | iter zip-with [1 2] {|a, b| $"($a)($b)" }
} --result [a1 b2]
@example "Pair each element with its index" {
    ["a" "b" "c"] | iter zip-with [0 1 2] {|item, index| {index: $index, item: $item} }
}
export def  zip-with [ # -> list<any>
    other: any               # the structure to zip with
    fn: closure              # the closure to apply to the zips
] {
    zip $other 
    | each {|e| null; do $fn $e.0 $e.1 }
}

# Zips two lists and returns a record with the first list as headers
@example "Create record from two lists" {
    [1 2 3] | iter zip-into-record [2 3 4]
} --result [{1: 2, 2: 3, 3: 4}]
@example "Use names as record keys" {
    ["a" "b"] | iter zip-into-record [1 2] | get 0
} --result {a: 1, b: 2}
@example "Build a record of name and score pairs" {
    ["ada" "grace"] | iter zip-into-record [36 85] | get 0
} --result {ada: 36, grace: 85}
export def zip-into-record [ # -> table<any>
    other: list                     # the values to zip with
] {
    zip $other
    | into record
    | [$in]
}
