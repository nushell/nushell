# A fuzzy history picker that puts the picked command on the command line.
# Newest commands come first and duplicates are folded.
#
#     use crates/nu-tui/examples/history_ui.nu *
#
# To open it with a key, add this to config.nu after the `use`. Ctrl+H is the
# backspace byte on terminals without the kitty keyboard protocol; pick
# another chord there.
#
#     $env.config.keybindings ++= [{
#         name: history_ui
#         modifier: control
#         keycode: char_h
#         mode: [emacs vi_insert vi_normal]
#         event: {send: executehostcommand, cmd: "history ui"}
#     }]
#
# Typing filters, Up and Down move the highlight, and Enter replaces the
# command line with the highlighted command. Esc clears the filter, Esc again
# moves to the list, and a third Esc (or Ctrl+C at any time) cancels.

# Pick a command from history and put it on the command line.
@example "Open the picker" { history ui }
export def "history ui" []: nothing -> nothing {
    let picked = history
        | get command
        | reverse
        | uniq
        | wrap command
        | tui label --titlebar "history"
        | tui search --focus --bind / --fuzzy --columns [command] --placeholder "fuzzy filter"
        | tui table --columns [command]
        | tui label --status "type to filter  up/down: move  enter: put on the command line  esc esc: cancel"
        | tui run --dialog --size [100 24]
    if $picked.action == submit {
        commandline edit --replace $picked.selected.command
    }
}
