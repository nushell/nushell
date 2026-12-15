# The files in the current directory beside the highlighted file's text,
# highlighted as nushell, with a filter box over both.
#
#     use crates/nu-tui/examples/file_preview.nu *
#     file preview
#
# `/` moves to the filter box, Enter picks the highlighted file, `q` quits.
# `syntax_preview.nu` picks the colors by file type instead.

# Browse the files in the current directory with a preview. Returns the
# picked file's `ls` row, or nothing when quit.
@example "Open the picked file" { let file = file preview; if $file != null { open $file.name } }
export def "file preview" []: nothing -> any {
    let picked = ls
        | tui search --bind /
        | tui split [
            (tui table --columns [name type size])
            (tui preview { nu-highlight })
        ]
        | tui run
    if $picked.action == submit { $picked.selected }
}
