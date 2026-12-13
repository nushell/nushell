use std/dt [datetime-diff, pretty-print-duration]

# Print a banner for Nushell with information about the project
@category "default"
@search-terms "welcome" "startup"
@example "show only the startup time" {
    banner --short | ansi strip | lines | first | str starts-with "Startup Time:"
}
@example "show the welcome message without the startup time" {
    banner --no-startup-time | ansi strip | lines | first
}
@example "strip the colors and look for the welcome text" {
    banner --no-startup-time | ansi strip | str contains "Welcome to Nushell"
}
export def banner [
    --short            # Only show the startup time
    --no-startup-time  # Show the welcome message without the startup time
] {
let foreground = $env.config.color_config?.banner_foreground? | default "attr_normal"
let highlight1 = $env.config.color_config?.banner_highlight1? | default "green"
let startup_time = $"(ansi $highlight1)(ansi attr_bold)Startup Time: (ansi reset)(ansi $foreground)($nu.startup-time)(ansi reset)"

# The REPL prints the welcome message before the startup hooks run and the startup time right
# before the first prompt, once it is final. `--short` skips the welcome message, whose `version`
# and `datetime-diff` calls cost far more than the startup time line.
let banner_msg = if $short {
    $"($startup_time)(char eol)"
} else {
    let highlight2 = $env.config.color_config?.banner_highlight2? | default "purple"
    let dt = (datetime-diff (date now) 2019-05-10T09:59:12-07:00)
    let ver = (version)

    let welcome = $"(ansi $highlight1)     __  ,(ansi reset)
(ansi $highlight1) .--\(\)°'.' (ansi reset)(ansi $foreground)Welcome to (ansi $highlight1)Nushell(ansi reset)(ansi $foreground),(ansi reset)
(ansi $highlight1)'|, . ,'   (ansi reset)(ansi $foreground)based on the (ansi $highlight1)nu(ansi reset)(ansi $foreground) language,(ansi reset)
(ansi $highlight1) !_-\(_\\    (ansi reset)(ansi $foreground)where all data is structured!

(ansi $foreground)Version: (ansi $highlight1)($ver.version) \(($ver.build_target)\)(ansi reset)
(ansi $foreground)Please join our (ansi $highlight2)Discord(ansi reset)(ansi $foreground) community at (ansi $highlight2)https://discord.gg/NtAbbGn(ansi reset)
(ansi $foreground)Our (ansi $highlight1)(ansi attr_bold)GitHub(ansi reset)(ansi $foreground) repository is at (ansi $highlight1)(ansi attr_bold)https://github.com/nushell/nushell(ansi reset)
(ansi $foreground)Our (ansi $highlight2)Documentation(ansi reset)(ansi $foreground) is located at (ansi $highlight2)https://nushell.sh(ansi reset)
(ansi $foreground)And the (ansi $highlight1)Latest Nushell News(ansi reset)(ansi $foreground) at (ansi $highlight1)https://nushell.sh/blog/(ansi reset)
(ansi $foreground)Learn how to remove this at: (ansi $highlight2)https://nushell.sh/book/configuration.html#remove-welcome-message(ansi reset)

(ansi $foreground)It's been this long since (ansi $highlight1)Nushell(ansi reset)(ansi $foreground)'s first commit:(ansi reset)
(ansi $foreground)(pretty-print-duration $dt)
"

    if $no_startup_time {
        $welcome
    } else {
        $"($welcome)(char eol)($startup_time)(ansi reset)(char eol)"
    }
}

match (config use-colors) {
    false => { $banner_msg | ansi strip }
    _ => $banner_msg
}
}

# Return the current working directory
@category "default"
@example "show that the current directory is a directory" {
    pwd | path type
}
@example "resolve symbolic links in the current directory" {
    pwd -P | path type
}
@example "compare the logical and expanded current directory" {
    (pwd | path expand) == $env.PWD
}
export def pwd [
    --physical (-P) # Resolve symbolic links
] {
    if $physical {
        $env.PWD | path expand
    } else {
        $env.PWD
    }
}
