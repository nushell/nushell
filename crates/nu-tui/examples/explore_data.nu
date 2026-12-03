# A data file as a tree beside the highlighted node drawn as a table: JSON,
# TOML, YAML, NUON, or anything else `open` reads into structured data.
#
#     use crates/nu-tui/examples/explore_data.nu *
#     explore data Cargo.toml
#
# Right opens a record or list, Left closes it, `/` narrows the tree to
# matching labels, Enter picks the highlighted node, `q` quits.

# Explore a data file. Returns the picked node's value, or nothing when quit.
@example "Read a nested field by pointing at it" { explore data Cargo.toml }
export def "explore data" [
    file: path # The file to open.
]: nothing -> any {
    let picked = open $file
        | tui label --titlebar ($file | path basename)
        | tui search --bind /
        | tui split --sizes [40% 1fr] [
            (tui tree)
            (tui preview {|node| $node | table --expand --width $env.TUI_WIDTH })
        ]
        | tui label --status "right/left: open and close  /: filter  enter: pick"
        | tui run
    if $picked.action == submit { $picked.selected }
}
