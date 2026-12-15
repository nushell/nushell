# An IR explorer built from `tui` commands, after devyn's nu_plugin_explore_ir.
#
#     use crates/nu-tui/examples/explore_ir.nu *
#     explore ir {|x| if $x > 1 { [1 2] | each {|y| $y * 2 } } }
#
# The IR instructions of a closure, block id, or custom command are on the
# left. On the right are the source, highlighted as nushell with the selected
# instruction's span marked, and the instruction in full.
#
# - `]` follows the selected instruction: into the command a call runs, into
#   the block or closure it loads, or to its branch target.
# - `[` goes back to where the last `]` started.
# - `g` asks for an instruction number in a dialog and goes there.
#
# Load it with `use`, not `nu explore_ir.nu`: block ids and closures only
# exist in the engine that parsed them.

# Instructions that jump within their own block, and the field that holds the
# target (nu-protocol's `Instruction::branch_target`).
const BRANCH_TARGETS = {
    Jump: index
    UnwindJump: index
    BranchIf: index
    BranchIfEmpty: index
    Match: index
    Iterate: end_index
    OnError: index
    OnErrorInto: index
    FinallyInto: index
}

# The opcode of an instruction and its fields. Instructions without fields
# come out of `view ir --json` as bare strings.
def "ir split" [instruction: any]: nothing -> record<op: string, fields: any> {
    if ($instruction | describe) == string {
        {op: $instruction, fields: null}
    } else {
        {op: ($instruction | columns | first), fields: ($instruction | values | first)}
    }
}

# The block a `load-literal` loads, as `{kind: Closure, id: 305}`, or null.
def "ir literal" [inst: record]: nothing -> any {
    if $inst.op == LoadLiteral and ($inst.fields.lit | describe) starts-with record {
        let kind = $inst.fields.lit | columns | first
        if $kind in [Block Closure RowCondition] {
            {kind: $kind, id: ($inst.fields.lit | values | first)}
        }
    }
}

# The color of an instruction's arguments, as the plugin colors them: calls
# and loaded blocks cyan, branches green.
def "ir color" [inst: record]: nothing -> string {
    if $inst.op == Call or (ir literal $inst) != null {
        ansi light_cyan
    } else if $inst.op in $BRANCH_TARGETS {
        ansi light_green
    } else {
        ""
    }
}

# One table row per instruction of `frame`'s IR. Each row carries what the
# panes and the `[` / `]` hooks need, because hooks keep no state of their
# own: `frame` is the block shown, `jumps` the places `[` returns to.
def "ir rows" [
    frame: record<target: any, decl_id: bool, title: string>
    jumps: list
]: nothing -> list<record> {
    let ir = view ir --json --decl-id=$frame.decl_id $frame.target | from json
    let block = $ir.ir_block
    let summary = $"($block.register_count) registers, ($block.instructions | length) instructions"
    $ir.formatted_instructions | enumerate | each {|entry|
        let text = $entry.item | parse --regex '^(?<op>\S+)\s*(?<args>.*)$' | first
        let instruction = $block.instructions | get $entry.index
        let comment = $block.comments | get $entry.index
        {
            "#": $"(ansi attr_dimmed)($entry.index)(ansi reset)"
            op: $text.op
            args: $"(ir color (ir split $instruction))($text.args)(ansi reset)"
            comment: (if $comment == "" { "" } else { $"(ansi attr_dimmed)(ansi attr_italic)($comment)(ansi reset)" })
            index: $entry.index
            plain_args: $text.args
            instruction: $instruction
            span: ($block.spans | get $entry.index)
            block_span: $ir.span
            summary: $summary
            frame: $frame
            jumps: $jumps
        }
    }
}

# `]`: follow the selected instruction into the command a call runs, into
# the block, closure, or row condition it loads, or to its branch target.
def "ir jump" [row: record]: nothing -> record {
    let inst = ir split $row.instruction
    let literal = ir literal $inst
    let branch = $BRANCH_TARGETS | get -o $inst.op
    let next = if $inst.op == Call {
        let name = $row.plain_args | parse --regex 'decl \d+ "(?<name>[^"]*)"' | get -o 0.name
        let title = $name | default $"decl ($inst.fields.decl_id)"
        {kind: block, frame: {target: $inst.fields.decl_id, decl_id: true, title: $title}, index: 0}
    } else if $literal != null {
        let title = $"($literal.kind | str snake-case) ($literal.id)"
        {kind: block, frame: {target: $literal.id, decl_id: false, title: $title}, index: 0}
    } else if $branch != null {
        {kind: goto, frame: $row.frame, index: ($inst.fields | get $branch)}
    }
    if $next == null {
        error make {msg: "nothing to jump to"}
    }
    let jumps = $row.jumps | append {kind: $next.kind, frame: $row.frame, index: $row.index}
    {action: select, id: ir, index: $next.index, data: (ir rows $next.frame $jumps)}
}

# `[`: go back to the block and row the last `]` started from.
def "ir back" [row: record]: nothing -> record {
    if ($row.jumps | is-empty) {
        error make {msg: "can't go back any further"}
    }
    let last = $row.jumps | last
    {action: select, id: ir, index: $last.index, data: (ir rows $last.frame ($row.jumps | drop))}
}

# `g`: ask for an instruction number in a dialog drawn over the explorer, and
# go there. Esc closes the dialog and stays on the row.
def "ir goto" []: nothing -> any {
    let answer = tui textbox --placeholder "instruction number" --focus
        | tui label --titlebar "go to instruction"
        | tui run --dialog --size [40 5]
    if $answer.action != submit {
        return
    }
    let text = $answer.selected | str trim
    let index = try { $text | into int } catch {
        error make {msg: $"not an instruction number: ($text)"}
    }
    {action: select, id: ir, index: $index}
}

# The line and byte column of byte `offset` in `text`.
def "ir position" [text: string, offset: int]: nothing -> record<line: int, column: int> {
    let lines = $text | str substring 0..<$offset | split row "\n"
    {line: (($lines | length) - 1), column: ($lines | last | str length)}
}

# One line of `nu-highlight` output with bytes `from..to` of its text (not
# counting escapes) marked in reverse light blue. `nu-highlight` gives every
# token its own escape, so the mark goes back on after each one in the range,
# and the token's own escape comes back where the range ends.
def "ir mark" [line: string, from: int, to: int]: nothing -> string {
    let mark = $"(ansi reset)(ansi light_blue_reverse)(ansi attr_bold)"
    let plain = $line | ansi strip
    if $from <= 0 and $to >= ($plain | str length) {
        # The mark hides token colors, so a whole line needs no walk.
        return $"($mark)($plain)(ansi reset)"
    }
    $line
    | split row "\e"
    | enumerate
    | each {|piece|
        let sgr = $piece.item | parse --regex '^(?<code>\[[0-9;]*m)(?<text>[\s\S]*)$'
        if $piece.index == 0 {
            {esc: "", text: $piece.item}
        } else if ($sgr | is-empty) {
            {esc: "", text: $"\e($piece.item)"}
        } else {
            {esc: $"\e($sgr.0.code)", text: $sgr.0.text}
        }
    }
    | reduce --fold {out: "", at: 0} {|piece, acc|
        let length = $piece.text | str length
        let a = [([($from - $acc.at) 0] | math max) $length] | math min
        let b = [([($to - $acc.at) 0] | math max) $length] | math min
        let text = if $a < $b {
            [
                ($piece.text | str substring 0..<$a)
                $mark
                ($piece.text | str substring $a..<$b)
                (ansi reset)
                $piece.esc
                ($piece.text | str substring $b..)
            ] | str join
        } else {
            $piece.text
        }
        {out: $"($acc.out)($piece.esc)($text)", at: ($acc.at + $length)}
    }
    | get out
}

# The block's source highlighted as nushell, with the selected instruction's
# span marked, starting `height / 2` lines above the mark so it stays near the
# middle of a pane `height` lines tall.
def "ir source" [row: record, height: int]: nothing -> string {
    let block = $row.block_span
    if $block == null {
        return "(not available)"
    }
    let source = view span $block.start $block.end
    let colored = $source | nu-highlight
    # The marks count bytes of the source, so they need its text unchanged.
    let lines = if ($colored | ansi strip) == $source { $colored } else { $source } | split row "\n"
    let span = $row.span
    if $span.start < $block.start or $span.end > $block.end or $span.start >= $span.end {
        return ($lines | str join "\n")
    }
    let start = ir position $source ($span.start - $block.start)
    let end = ir position $source ($span.end - $block.start)
    $lines
    | enumerate
    | each {|line|
        if $line.index < $start.line or $line.index > $end.line {
            $line.item
        } else {
            let from = if $line.index == $start.line { $start.column } else { 0 }
            let to = if $line.index == $end.line { $end.column } else { $line.item | ansi strip | str length }
            ir mark $line.item $from $to
        }
    }
    | skip ([($start.line - $height // 2) 0] | math max)
    | str join "\n"
}

# The selected instruction in full, like the plugin's inspector popup, its
# fields highlighted as nushell.
def "ir inspect" [row: record]: nothing -> string {
    let fields = $row.instruction | to nuon --indent 2 | nu-highlight
    $"(ansi attr_bold)($row.index): ($row.op) ($row.plain_args)(ansi reset)\n\n($fields)"
}

# What the title bar shows: the blocks `]` entered, and the IR's size.
def "ir breadcrumb" [row: record]: nothing -> string {
    let path = $row.jumps | where kind == block | each { $in.frame.title } | append $row.frame.title
    $"explore ir: ($path | str join ' > ')  ·  ($row.summary)"
}

# Build the explorer as a `tui` value without running it, for `tui debug`.
export def "explore ir build" [
    target: any # The closure, block id, or command name to explore, as `view ir` takes it.
    --decl-id (-d) # The target is a declaration id rather than a block id.
]: nothing -> any {
    let title = match ($target | describe) {
        closure => "closure"
        string => $target
        _ => (if $decl_id { $"decl ($target)" } else { $"block ($target)" })
    }
    let key = {|key| $"(ansi attr_bold)($key)(ansi reset)" }
    ir rows {target: $target, decl_id: $decl_id, title: $title} []
    | tui label --titlebar {|row| ir breadcrumb $row }
    | tui split --sizes [60% 1fr] [
        (tui table --id ir --focus --title "IR instructions" --columns ["#" op args comment] --column-sizes [4 18 2fr 1fr])
        (tui split --vertical --sizes [2fr 1fr] [
            (tui preview --id source --from ir --title "Source code" {|row| ir source $row $env.TUI_HEIGHT })
            (tui preview --id inspect --from ir --title "Inspect instruction" {|row| ir inspect $row })
        ])
    ]
    | tui label --status $"(do $key ']') jump  (do $key '[') back  (do $key g) go to"
    | tui bind ']' {|state| ir jump $state.values.ir.row }
    | tui bind '[' {|state| ir back $state.values.ir.row }
    | tui bind g {|| ir goto }
}

# Explore the IR of a closure, block id, or custom command in a TUI.
@example "Explore a closure" { explore ir {|x| if $x > 1 { [1 2] | each {|y| $y * 2 } } } }
@example "Explore a custom command by name" { explore ir 'std bench' }
export def "explore ir" [
    target: any # The closure, block id, or command name to explore, as `view ir` takes it.
    --decl-id (-d) # The target is a declaration id rather than a block id.
]: nothing -> nothing {
    explore ir build $target --decl-id=$decl_id | tui run | ignore
}
