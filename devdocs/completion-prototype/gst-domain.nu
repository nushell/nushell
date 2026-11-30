use ./domains.nu [pad meet words mount]

def main [...formats: string] {
    let approved = if ($formats | is-empty) { [RGB RGBA] } else { $formats }
    pad upstream src
    | meet (pad downstream sink)
    | meet ($approved | words)
    | mount [gst-launch-1.0 caps.format]
    | to json --raw
}
