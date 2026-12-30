# Master and detail: a directory tree on the left; on the right, what is in
# the directory highlighted in the tree, and a preview of the file
# highlighted in that list.
#
#     use crates/nu-tui/examples/dir_browser.nu *
#     dir browser
#
# Right opens a directory in the tree, Left closes it, Tab moves between the
# tree and the list, Enter picks, `q` quits.

# Browse the directories under the current one. Returns the picked tree node
# or `ls` row, or nothing when quit.
@example "Browse the current directory" { dir browser }
export def "dir browser" []: nothing -> any {
    let picked = ls
        | tui split --sizes [30 1fr] [
            (tui tree --walk --id dirs --focus)
            (tui split --vertical [
                (tui table --from dirs {|node| ls $node.name } --columns [name size modified])
                (tui preview)
            ])
        ]
        | tui run
    if $picked.action == submit { $picked.selected }
}
