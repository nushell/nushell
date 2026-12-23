# A git branch switcher: the branches of the repository in the current
# directory, with their age and last subject, beside the highlighted
# branch's recent log.
#
#     use crates/nu-tui/examples/git_branches.nu *
#     git branches
#
# `/` filters the names, Enter switches to the highlighted branch, `q`
# cancels. Swap `^git switch` for `^git branch -d` and it deletes instead.
#
# The carets matter: with git completions loaded, `git branch` is an
# `extern` with its own flags, and `--format=` would be parsed against that.

# Switch to a branch picked from a list.
@example "Pick a branch to switch to" { git branches }
export def "git branches" []: nothing -> nothing {
    let branches = ^git branch --format="%(refname:short)|%(committerdate:relative)|%(subject)"
        | lines
        | parse "{name}|{when}|{subject}"
    let picked = $branches
        | tui label --titlebar "branches"
        | tui search --bind / --fuzzy --columns [name]
        | tui split --sizes [45% 1fr] [
            (tui table --columns [name when subject])
            (tui preview {|branch| ^git log --color=always --oneline -20 $branch.name })
        ]
        | tui label --status "/: filter  enter: switch"
        | tui run
    if $picked.action == submit {
        ^git switch $picked.selected.name
    }
}
