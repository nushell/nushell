# A file picker: the files in the current directory, filtered as you type.
#
#     use crates/nu-tui/examples/pick_file.nu *
#     pick file
#
# `/` moves to the filter box, Enter picks the highlighted file, `q` cancels.
# `pick_files.nu` picks several.

# Pick a file in the current directory. Returns its `ls` row, or nothing
# when cancelled.
@example "Open the picked file" { let file = pick file; if $file != null { open $file.name } }
export def "pick file" []: nothing -> any {
    let picked = ls
        | tui label --titlebar "files"
        | tui search --placeholder "filter" --bind /
        | tui table --columns [name type size modified]
        | tui label --status "enter: pick  /: filter"
        | tui run
    if $picked.action == submit { $picked.selected }
}
