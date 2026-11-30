# Author-time constructors. The result is inert, serializable plan data.
export def words []: list<string> -> record {
    {op: words, values: ($in | uniq | sort)}
}

export def inventory [name: string]: nothing -> record {
    {op: inventory, name: $name}
}

export def pad [capture: string, direction: string]: nothing -> record {
    if $direction not-in [src sink] { error make {msg: 'Expected pad direction src or sink'} }
    {op: pad, capture: $capture, direction: $direction}
}

export def 'meet' [other: record]: record -> record {
    {op: meet, left: $in, right: $other}
}

# Attach to a known slot; the importer decides its adapter and capabilities.
export def mount [slot: list<string>]: record -> record {
    {slot: $slot, plan: $in}
}

# Offline evaluator for already-bound sites. No provider calls or source edits.
export def preview [world: string, snapshots: table, --prefix: string = '', --captures: record = {}]: record -> record {
    let result = ($in | evaluate $world $snapshots $captures 8)
    $result | update values {|row| $row.values | where {|value| $value | str starts-with $prefix } }
}

def read-inventory [world: string, snapshots: table, name: string]: nothing -> record {
    let rows = ($snapshots | where {|row| $row.world == $world and $row.name == $name })
    let label = $"($world):($name)"
    if ($rows | length) != 1 {
        return {status: unknown, values: [], evidence: [$label]}
    }
    let row = ($rows | first)
    match $row.status {
        known => { {status: known, values: ($row.values | uniq | sort), evidence: [$label]} }
        denied => { {status: denied, values: [], evidence: [$label]} }
        _ => { {status: unknown, values: [], evidence: [$label]} }
    }
}

def evaluate [world: string, snapshots: table, captures: record, depth: int]: record -> record {
    let plan = $in
    if $depth == 0 {
        return {status: unknown, values: [], evidence: [depth-limit]}
    }
    match $plan.op {
        words => { {status: known, values: $plan.values, evidence: [literal]} }
        inventory => { read-inventory $world $snapshots $plan.name }
        pad => {
            let bound = ($captures | transpose name value | where name == $plan.capture)
            if ($bound | is-empty) {
                return {status: unknown, values: [], evidence: [$"unbound:($plan.capture)"]}
            }
            let element = ($bound | first | get value)
            read-inventory $world $snapshots $"($element):($plan.direction)"
        }
        meet => {
            let left = ($plan.left | evaluate $world $snapshots $captures ($depth - 1))
            let right = ($plan.right | evaluate $world $snapshots $captures ($depth - 1))
            let status = if 'denied' in [$left.status $right.status] { 'denied' } else if 'unknown' in [$left.status $right.status] { 'unknown' } else { 'known' }
            let values = if $status == 'known' { $left.values | where {|v| $v in $right.values } } else { [] }
            {status: $status, values: $values, evidence: ($left.evidence ++ $right.evidence | uniq | sort)}
        }
        _ => { error make {msg: $"Unknown domain operator: ($plan.op)"} }
    }
}
