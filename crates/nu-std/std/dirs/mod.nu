# Maintain a list of working directories and navigate them

# The directory stack.
#
# Exception: the entry for the current directory contains an
# irrelevant value. Instead, the source of truth for the working
# directory is $env.PWD. It has to be this way because cd doesn't
# know about this module.
#
# Example: the following state represents a user-facing directory
# stack of [/a, /var/tmp, /c], and we are currently in /var/tmp .
#
#     PWD = /var/tmp
#     DIRS_POSITION = 1
#     DIRS_LIST = [/a, /b, /c]
#
# This situation could arise if we started with [/a, /b, /c], then
# we changed directories from /b to /var/tmp.
export-env {
    $env.ENV_CONVERSIONS.DIRS_LIST = {
        from_string: {|| split row (char esep)}
        to_string: {|| str join (char esep)}
    }
    $env.ENV_CONVERSIONS.DIRS_POSITION = {
        from_string: {|| into int}
        to_string: {|| into string}
    }
    $env.DIRS_POSITION = $env.DIRS_POSITION? | default (0)
    $env.DIRS_LIST = $env.DIRS_LIST? | default [($env.PWD | path expand)]
}

# Add one or more directories to the list.
# The first directory listed becomes the new
# active directory.
@example "add the temporary directory to the stack" {
    dirs add $nu.temp-dir
    dirs | length
} --result 2
@example "add two directories at once" {
    dirs add $nu.temp-dir $nu.home-dir
    dirs | length
} --result 3
@example "adding a directory makes it the active directory" {
    dirs add $nu.temp-dir
    $env.PWD == ($nu.temp-dir | path expand)
} --result true
export def --env add [
    ...paths: string    # directory or directories to add to working list
    ] {
        mut abspaths = []
        for p in $paths {
            let exp = ($p | path expand)
            if ($exp | path type) != 'dir' {
                let span = (metadata $p).span
                error make {msg: "not a directory", label: {text: "not a directory", span: $span } }
            }
            $abspaths = ($abspaths | append $exp)
        }

        $env.DIRS_LIST = ($env.DIRS_LIST | insert ($env.DIRS_POSITION + 1) $abspaths | flatten)

    _fetch 1
}

# Make the next directory on the list the active directory.
# If the current active directory is the last in the list,
# then cycle to the top of the list.
@example "move to the next directory in the stack" {
    dirs add $nu.temp-dir $nu.home-dir
    dirs next
    $env.PWD == ($nu.home-dir | path expand)
} --result true
@example "see which slot is active after moving forward" {
    dirs add $nu.temp-dir $nu.home-dir
    dirs next
    dirs | get active
} --result [false, false, true]
@example "move forward by two positions" {
    dirs add $nu.temp-dir $nu.home-dir
    dirs next 2
    dirs | get active
} --result [true, false, false]
export def --env next [
    N:int = 1   # number of positions to move.
] {
    _fetch $N
}

# Make the previous directory on the list the active directory.
# If the current active directory is the first in the list,
# then cycle to the end of the list.
@example "move back to the previous directory" {
    dirs add $nu.temp-dir $nu.home-dir
    dirs prev
    dirs | get active
} --result [true, false, false]
@example "move back by two positions" {
    dirs add $nu.temp-dir $nu.home-dir
    dirs prev 2
    dirs | get active
} --result [false, false, true]
@example "moving back keeps the number of directories" {
    dirs add $nu.temp-dir
    dirs prev
    dirs | length
} --result 2
export def --env prev [
    N:int = 1   # number of positions to move.
] {
    _fetch (-1 * $N)
}

# Drop the current directory from the list.
# The previous directory in the list becomes
# the new active directory.
#
# If there is only one directory in the list,
# then this command has no effect.
@example "drop the active directory from the stack" {
    dirs add $nu.temp-dir
    dirs drop
    dirs | length
} --result 1
@example "drop one of several directories" {
    dirs add $nu.temp-dir $nu.home-dir
    dirs drop
    dirs | length
} --result 2
@example "dropping the only directory does nothing" {
    dirs drop
    dirs | length
} --result 1
export def --env drop [] {
    # with a single slot there is nothing to drop, and its saved path may be stale
    if ($env.DIRS_LIST | length) <= 1 {
        return
    }

    $env.DIRS_LIST = ($env.DIRS_LIST | reject $env.DIRS_POSITION)
    if ($env.DIRS_POSITION >= ($env.DIRS_LIST | length)) {$env.DIRS_POSITION = 0}

    # step to previous slot
    _fetch -1 --forget_current --always_cd

}

# Display current working directories
@example "show the columns of the directory table" {
    dirs add $nu.temp-dir
    dirs | columns
} --result [active, path]
@example "count the directories in the stack" {
    dirs add $nu.temp-dir $nu.home-dir
    dirs | length
} --result 3
@example "mark the active directory" {
    dirs add $nu.temp-dir
    dirs | get active
} --result [false, true]
export def --env main [] {
    mut out = []
    for $p in ($env.DIRS_LIST | enumerate) {
        let is_act_slot = $p.index == $env.DIRS_POSITION
        $out = ($out | append [
            [active, path];
            [($is_act_slot),
            (if $is_act_slot {$env.PWD} else {$p.item})   # show current PWD in lieu of active slot
            ]
        ])
    }

    $out
}

# Jump to directory by index
@example "jump to a directory by index" {
    dirs add $nu.temp-dir $nu.home-dir
    dirs goto 2
    $env.PWD == ($nu.home-dir | path expand)
} --result true
@example "jump to the first directory" {
    dirs add $nu.temp-dir $nu.home-dir
    dirs goto 0
    dirs | get active
} --result [true, false, false]
@example "goto without an index shows the stack" {
    dirs goto | length
} --result 1
export def --env goto [dir_idx?: int] {
    if $dir_idx == null {
        return (main)
    }

    if $dir_idx < 0 or $dir_idx >= ($env.DIRS_LIST | length) {
        let span = (metadata $dir_idx | get span)
        error make {
            msg: $"(ansi red_bold)invalid_dirs_index(ansi reset)"
            label: {
                text: $"`idx` should be between 0 and (($env.DIRS_LIST | length) - 1)"
                span: $span
            }
        }
    }

    _fetch ($dir_idx - $env.DIRS_POSITION)
}

# fetch item helper
def --env _fetch [
    offset: int,        # signed change to position
    --forget_current    # true to skip saving PWD
    --always_cd         # true to always cd
] {
    if not ($forget_current) {
        # first record current working dir in current slot of ring, to track what CD may have done.
        $env.DIRS_LIST = ($env.DIRS_LIST | upsert $env.DIRS_POSITION $env.PWD)
    }

    # figure out which entry to move to
    # nushell 'mod' operator is really 'remainder', can return negative values.
    # see: https://stackoverflow.com/questions/13683563/whats-the-difference-between-mod-and-remainder
    let len = ($env.DIRS_LIST | length)
    mut pos = ($env.DIRS_POSITION + $offset) mod $len
    if ($pos < 0) { $pos += $len}

    # if using a different position in ring, CD there.
    if ($always_cd or $pos != $env.DIRS_POSITION) {
        $env.DIRS_POSITION = $pos
        cd ($env.DIRS_LIST | get $pos )
    }
}

export module shells-aliases {
    export alias shells = main
    export alias enter = add
    export alias dexit = drop
    export alias p = prev
    export alias n = next
    export alias g = goto
}
