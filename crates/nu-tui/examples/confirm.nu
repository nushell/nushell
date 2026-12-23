# A yes or no question in a dialog.
#
#     use crates/nu-tui/examples/confirm.nu *
#     if (confirm "Delete build output?") { print "deleting" }
#
# Left and Right move between the buttons, Enter or Space presses one, `q`
# or Esc answers no.

# Ask a yes or no question. Returns true only when Yes is pressed.
@example "Ask before acting" { if (confirm "Delete build output?") { print "deleting" } }
export def main [
    question: string # The question, shown above the buttons.
]: nothing -> bool {
    let answer = tui label $question
        | tui button Yes
        | tui button No
        | tui run --dialog --size [40 8]
    $answer.action == submit and $answer.selected == Yes
}
