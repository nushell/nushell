# A file browser with a menu bar, a filter box, a preview, and shortcuts.
#
#     use crates/nu-tui/examples/file_browser.nu *
#     open (file browser)
#
# Alt+F opens the File menu (Reload, Open, Quit) and Alt+S the Sort menu.
# `/` moves to the filter box, Ctrl+R reloads, Ctrl+O or Enter opens the
# highlighted file, `q` quits.

# Browse the files in the current directory. Returns the name of the file
# opened, or nothing when quit.
@example "Open the file picked in the browser" { open (file browser) }
export def "file browser" []: nothing -> any {
    let open = {|state| {action: submit, selected: $state.values.files.row.name} }
    let result = ls
        | tui label --titlebar "browse"
        | tui menu [
            {name: "&File", items: [
                {name: "&Reload", action: {|| ls }}
                {name: "&Open", action: $open}
                {name: "&Quit", action: {|| {action: quit} }}
            ]}
            {name: "&Sort", items: [
                {name: "&Name", action: {|| ls | sort-by name }}
                {name: "&Size", action: {|| ls | sort-by size --reverse }}
            ]}
        ]
        | tui search --bind /
        | tui split [
            (tui table --id files --columns [name type size])
            (tui preview { nu-highlight })
        ]
        | tui bind ctrl+r {|| ls }
        | tui bind ctrl+o $open
        | tui label --status "alt+f alt+s: menus  /: filter  ctrl+o: open"
        | tui run
    if $result.action == submit {
        # Enter submits the highlighted row, Ctrl+O and File > Open its name.
        $result.selected | if ($in | describe) starts-with record { $in.name } else { $in }
    }
}
