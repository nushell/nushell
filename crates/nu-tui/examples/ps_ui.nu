# A process monitor: the 200 busiest processes, refreshed every two seconds,
# beside the highlighted process in full.
#
#     use crates/nu-tui/examples/ps_ui.nu *
#     ps ui
#
# `/` filters by name, Ctrl+K kills the highlighted process, Enter picks it,
# `q` quits. The list keeps its highlight and filter across refreshes.

# Watch processes. Returns the picked process, or nothing when quit.
@example "Watch processes" { ps ui }
export def "ps ui" []: nothing -> any {
    # The first frame, the timer, and the reload after a kill all use this,
    # so the list is always sorted the same way. Processes whose CPU use
    # `ps` couldn't read can't be ranked, so they are left out.
    let snapshot = {||
        ps
        | where cpu != null
        | sort-by cpu --reverse
        | update cpu { math round --precision 1 }
        | first 200
    }
    let picked = do $snapshot
        | tui label --titlebar "processes"
        | tui search --bind / --columns [name]
        | tui split --sizes [1fr 44] [
            (tui table --columns [pid name cpu mem])
            (tui preview {|process| $process | transpose field value | table --width $env.TUI_WIDTH })
        ]
        | tui bind ctrl+k {|state| kill $state.selected.pid; do $snapshot }
        | tui label --status "/: filter  ctrl+k: kill  enter: pick"
        | tui run --refresh 2sec $snapshot
    if $picked.action == submit { $picked.selected }
}
