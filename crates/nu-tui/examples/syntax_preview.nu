# The files in the current directory beside the highlighted file, colored by
# its content type: nushell and NUON by `nu-highlight`, JSON, XML, YAML, CSV,
# TSV, TOML, and Markdown by `bat` when it is installed.
#
#     use crates/nu-tui/examples/syntax_preview.nu *
#     syntax preview
#
# Enter picks the highlighted file, `q` quits.

# `bat`'s language for each content type it colors here.
const BAT_LANGUAGES = {
    "application/json": json
    "application/xml": xml
    "application/yaml": yaml
    "text/csv": csv
    "text/tab-separated-values": tsv
    "text/x-toml": toml
    "text/markdown": markdown
}

# The file text piped in, colored for the content type `tui preview` gives it.
def "syntax color" []: string -> string {
    metadata access {|meta|
        let text = $in
        let type = $meta.content_type? | default ""
        let language = $BAT_LANGUAGES | get -o $type
        if not (config use-colors) {
            $text
        } else if $type in [application/x-nuscript application/x-nuon text/x-nushell] {
            $text | nu-highlight
        } else if $language != null and (which bat | is-not-empty) {
            # `complete` keeps bat's errors off the screen; the plain text
            # stands in when it fails.
            let colored = $text | ^bat --plain --paging=never --color=always $"--language=($language)" | complete
            if $colored.exit_code == 0 { $colored.stdout } else { $text }
        } else {
            $text
        }
    }
}

# Browse the files in the current directory with a colored preview. Returns
# the picked file's `ls` row, or nothing when quit.
@example "Open the picked file" { let file = syntax preview; if $file != null { open $file.name } }
export def "syntax preview" []: nothing -> any {
    let picked = ls
        | tui split [
            (tui table --columns [name size])
            (tui preview { syntax color })
        ]
        | tui run
    if $picked.action == submit { $picked.selected }
}
