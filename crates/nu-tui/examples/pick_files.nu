# A checklist over the files in the current directory.
#
#     use crates/nu-tui/examples/pick_files.nu *
#     pick files | each { cp $in.name backup/ }
#
# Space checks the highlighted file, `/` moves to the filter box, Enter
# accepts the checked files (or the highlighted one when none is checked),
# `q` cancels. Put `confirm.nu` in front of anything destructive:
#
#     use crates/nu-tui/examples/confirm.nu *
#     let files = pick files
#     if ($files | is-not-empty) and (confirm $"Back up ($files | length) files?") {
#         $files | each { cp $in.name backup/ }
#     }

# Pick files in the current directory. Returns their `ls` rows: the checked
# ones, the highlighted one when none is checked, or none when cancelled.
@example "Copy the picked files" { pick files | each { cp $in.name backup/ } }
export def "pick files" []: nothing -> list<any> {
    let picked = ls
        | tui label --titlebar "pick files"
        | tui search --bind / --columns [name]
        | tui table --multi --columns [name type size modified]
        | tui label --status "space: check  /: filter  enter: accept"
        | tui run
    if $picked.action == submit { $picked.selected } else { [] }
}
