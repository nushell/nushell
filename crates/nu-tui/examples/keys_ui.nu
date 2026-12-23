# A keybinding explorer over `$env.config.keybindings`.
#
#     use crates/nu-tui/examples/keys_ui.nu *
#     keys ui
#
# `/` moves to the search box: type `history` to find those bindings. Or,
# with the list focused, press a chord such as Ctrl+R: the list captures it
# as the query, and `control` + `char_r` in the config matches `ctrl+r`.
# Enter picks the highlighted binding, `q` quits.

# Explore the keybindings. Returns the picked binding, or nothing when quit.
@example "Explore the keybindings" { keys ui }
export def "keys ui" []: nothing -> any {
    let picked = $env.config.keybindings
        | tui label --titlebar "keybindings"
        | tui search --placeholder "type to filter, or focus the list and press a chord" --bind /
        | tui table --capture-keys --columns [name modifier keycode]
        | tui label --status "/: search  chord: filter list  enter: pick"
        | tui run
    if $picked.action == submit { $picked.selected }
}
