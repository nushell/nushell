use ./domains.nu preview

def main [fixture: path] {
    let input = (open --raw $fixture | from json)
    $input.cases | each {|case|
        $input.plan | preview $case.world $case.rows --captures $case.captures --prefix $case.prefix
        | select status values
    } | to json --raw
}
