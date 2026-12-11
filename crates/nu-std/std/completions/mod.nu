# Completion helpers.
#
# `ssh-hosts` lists the hosts ssh knows about, and an `ssh` extern written in the completion
# language uses it for the host of its destination (`ssh-target`) and completes the remote
# command on the remote host. `delegate` builds the record a
# completer returns to have part of the line completed as a command line of its own, which is
# how a command that runs other commands gets its completions. `fetch` downloads completion
# modules to where the shell loads them from the first time a line names one of their commands.
#
#   use std/completions *

# Hosts ssh can connect to: the `Host` names in an ssh config, and the hosts in `known_hosts`.
#
# Wildcard and negated patterns in the config are left out, as are the hashed entries of
# `known_hosts`, which do not name their host. A file that is missing or unreadable adds nothing.
@example "the hosts of a config and a known_hosts file" {
    ssh-hosts --config ~/.ssh/config --known-hosts ~/.ssh/known_hosts
}
@example "missing files add no hosts" {
    ssh-hosts --config ($nu.temp-dir | path join "no-config") --known-hosts ($nu.temp-dir | path join "no-known-hosts")
} --result []
@example "count the hosts ssh knows about" {
    ssh-hosts | length
}
export def ssh-hosts [
    --config: path       # The ssh client config to read (default: ~/.ssh/config)
    --known-hosts: path  # The known_hosts file to read (default: ~/.ssh/known_hosts)
]: nothing -> list<string> {
    let config = $config | default ($nu.home-dir | path join '.ssh' 'config')
    let known_hosts = $known_hosts | default ($nu.home-dir | path join '.ssh' 'known_hosts')

    (config-hosts $config) ++ (known-hosts $known_hosts) | uniq
}

# Download completion modules from nu_scripts into `completions` in the data directory, where
# the shell finds them: a module there is loaded the first time a line names one of its commands,
# and costs nothing until then.
#
# A name is that of a nu_scripts module, as `vscode` is the module of `code`. It is looked for as
# `<name>/<name>-completions.nu`, and then among the generated completions as
# `auto-generate/completions/<name>.nu`. A module downloaded again replaces the one there.
@example "complete git and docker from their first use on" { fetch git docker }
@example "download from a fork, into a directory of `$env.config.completions.modules`" {
    fetch git --from https://raw.githubusercontent.com/me/nu_scripts/main/custom-completions --into ~/completions
}
export def fetch [
    ...names: string  # The modules to download.
    --from: string = "https://raw.githubusercontent.com/nushell/nu_scripts/main/custom-completions"  # The `custom-completions` directory to download from.
    --into: path  # The directory to download into (default: `completions` in `$nu.data-dir`).
]: nothing -> table<name: string, path: path> {
    let into = $into | default ($nu.data-dir | path join completions)
    $names | each {|name|
        let module = try {
            {file: $"($name)-completions.nu", text: (http get --raw $"($from)/($name)/($name)-completions.nu")}
        } catch {
            try {
                {file: $"($name).nu", text: (http get --raw $"($from)/auto-generate/completions/($name).nu")}
            } catch {
                error make {
                    msg: $"no completion module named ($name)"
                    help: $"looked for ($name)/($name)-completions.nu and auto-generate/completions/($name).nu in ($from)"
                }
            }
        }
        mkdir $into
        let path = $into | path join $module.file
        $module.text | save --force $path
        {name: $name, path: $path}
    }
}

# Build the record a completer returns to complete part of the line as a command line of its
# own: the line from byte offset `from` of the completer's `buffer`, or the words the command
# gives its parameter named `from`, as a completer of `...command` hands back `command`.
#
# The delegated line completes like any line typed alone: its first word names a program, and
# its arguments go to the external completer, or to files. `--paths` and `--commands` swap the
# local filesystem and `PATH` for another machine's.
@example "complete from byte 4 of the line as a command line of its own, with these commands" {
    delegate 4 --commands {|| [ls cat grep] }
}
@example "delegate the whole buffer as a command line" {
    delegate 0
} --result {delegate: {from: 0}}
@example "delegate what the command gives its `command` parameter" {
    delegate command
} --result {delegate: {from: command}}
@example "delegate one path instead of a command line" {
    delegate 4 --path
} --result {delegate: {from: 4, path: true}}
export def delegate [
    from: oneof<int, string>  # Where the line starts: a byte offset into `buffer`, or the name of the parameter given it
    --paths: closure          # {|dir| ...}: the names in `dir`, directories ending in `/` (`.` if none is typed)
    --commands: closure       # {|| ...}: the names of the commands to complete the first word from
    --inside: string          # The quote of the string `from` is inside of: names are escaped for it
    --path                    # `from` starts one path (`host:dir/f`), not a command line
]: nothing -> record {
    mut delegation = {from: $from}
    if $inside != null {
        $delegation.inside = $inside
    }
    if $path {
        $delegation.path = true
    }
    if $paths != null {
        $delegation.paths = $paths
    }
    if $commands != null {
        $delegation.commands = $commands
    }
    {delegate: $delegation}
}

# Where ssh connects: `[user@]host[:port]`. The host comes from ssh-hosts.
export type ssh-target = [(user: string "@")? host: string@ssh-host-names (":" port: int)?]

# The remote command of ssh runs on the host its destination names: in the completion world
# admitted for that host (`completion world admit`), or else completed over ssh by listing the
# remote paths and commands. Flags are listed as ssh(1) has them so the line parses around them.
@complete ssh-remote
export extern ssh [
    destination?: ssh-target                # [user@]hostname[:port]
    ...command: string@(remote destination) # The command to run on the remote host
    -4                                      # Use IPv4 addresses only
    -6                                      # Use IPv6 addresses only
    -A                                      # Forward the authentication agent connection
    -a                                      # Do not forward the authentication agent connection
    -B: string                         # Bind to the address of this interface
    -b: string                         # Source address on the local machine
    -C                                      # Compress data
    -c: string                         # Cipher specification
    -D: string                         # Dynamic application-level port forwarding
    -E: path                                # Append debug logs to this file
    -e: string                         # Escape character
    -F: path                                # Use this per-user configuration file
    -f                                      # Go to the background before running the command
    -G                                      # Print the configuration and exit
    -g                                      # Allow remote hosts to connect to forwarded ports
    -I: string                         # PKCS#11 shared library
    -i*: path                               # Identity file
    -J: list<ssh-target>                    # Connect through these jump hosts
    -K                                      # Enable GSSAPI authentication
    -k                                      # Disable GSSAPI credential forwarding
    -L*: string                        # Local port forwarding
    -l: string@users                        # Login name
    -M                                      # Place the client in master mode
    -m: string                         # MAC algorithms
    -N                                      # Do not run a remote command
    -n                                      # Redirect stdin from /dev/null
    -O: string@[check forward cancel exit stop] # Control a running connection master
    -o*: string                        # Option in the format of the configuration file
    -P: string                         # Tag for the session
    -p: int                            # Port to connect to
    -Q: string                         # Query supported algorithms
    -q                                      # Quiet mode
    -R*: string                        # Remote port forwarding
    -S: path                                # Control socket
    -s                                      # Request a subsystem
    -T                                      # Disable pseudo-terminal allocation
    -t                                      # Force pseudo-terminal allocation
    -V                                      # Show the version
    -v*                                     # Verbose mode
    -W: string                         # Forward stdin and stdout to this host and port
    -w: string                         # Tunnel device forwarding
    -X                                      # Enable X11 forwarding
    -x                                      # Disable X11 forwarding
    -Y                                      # Enable trusted X11 forwarding
    -y                                      # Send logs to syslog
    -Z: string                         # See ssh(1)
]

# The hosts a destination may name, as ssh-hosts finds them.
def ssh-host-names []: nothing -> list<string> {
    ssh-hosts
}

# The options that choose how to connect to a host, which a listing on that host repeats.
const SSH_CONNECTION = [p i J o F l]

# The remote command completer: once ssh's destination is typed, what follows is a command
# line on that host, so it is completed as one, listing paths and commands over ssh. Anything
# else (the destination, an option, the value of an option) is left to the usual completion.
def ssh-remote [place: record] {
    let given = $place.arguments? | default {}
    if $place.kind != positional or $given.destination? == null {
        return null
    }

    let connection = {host: $given.destination, options: (ssh-connection $given)}
    delegate command --paths {|dir|
        ssh-run $connection $"ls -1Ap -- (remote-path $dir)"
    } --commands {||
        ssh-run $connection "bash -c 'compgen -c' 2>/dev/null || sh -c 'IFS=:; for d in $PATH; do ls -1 \"$d\"; done' 2>/dev/null"
    }
}

# The connection options among what a line gives ssh, as words to give ssh again.
def ssh-connection [given: record]: nothing -> list<string> {
    $given
    | transpose option value
    | where option in $SSH_CONNECTION
    | each {|it| [$it.value] | flatten | each {|value| [$"-($it.option)" $value] } | flatten }
    | flatten
}

# A directory as the remote shell should read it: quoted, except for a leading `~`.
def remote-path [dir: string]: nothing -> string {
    if $dir == '~' {
        '~'
    } else if ($dir | str starts-with '~/') {
        '~/' + (shell-quote ($dir | str substring 2..))
    } else {
        shell-quote $dir
    }
}

# Quote text for a POSIX shell.
def shell-quote [text: string]: nothing -> string {
    "'" + ($text | str replace --all "'" "'\\''") + "'"
}

# Run `remote` on the host without ever asking anything. Any failure (no ssh, no route, no
# key, a nonzero exit) gives no names.
def ssh-run [connection: record, remote: string]: nothing -> list<string> {
    let result = try {
        ^ssh ...(ssh-arguments $connection $remote) | complete
    } catch {
        return []
    }
    if $result.exit_code != 0 {
        return []
    }
    $result.stdout | lines | where $it != '' | uniq
}

# The arguments of an ssh that runs `remote` on the host and nothing else: no prompts, a short
# timeout, and the connection options the line chose.
def ssh-arguments [connection: record, remote: string]: nothing -> list<string> {
    [-n -o BatchMode=yes -o ConnectTimeout=3] ++ $connection.options ++ [$connection.host $remote]
}

# The `Host` names of an ssh client config.
def config-hosts [path: path]: nothing -> list<string> {
    read-lines $path
    | where {|line| $line =~ '(?i)^host(\s+|\s*=\s*)\S' }
    | each {|line|
        $line
        | str replace --regex '(?i)^host\s*=?\s*' ''
        | str replace --regex '\s+#.*$' ''
        | split row --regex '\s+'
    }
    | flatten
    | each {|name| $name | str trim --char '"' }
    | where {|name| $name != '' and not ($name =~ '[*?!]') }
}

# The hosts of a known_hosts file: the first field of each line, which lists hosts separated
# by commas, after an optional `@cert-authority` or `@revoked` marker.
def known-hosts [path: path]: nothing -> list<string> {
    read-lines $path
    | where {|line| not ($line | str starts-with '#') }
    | each {|line|
        let fields = $line | split row --regex '\s+'
        let hosts = if ($fields.0 | str starts-with '@') { $fields | get 1? } else { $fields.0 }
        # A hashed entry (`|1|salt|hash`) does not name its host.
        if $hosts == null or ($hosts | str starts-with '|') { [] } else { $hosts | split row ',' }
    }
    | flatten
    | each {|host| $host | str replace --regex '^\[(.+)\]:\d+$' '$1' }
    | where {|host| $host != '' and not ($host =~ '[*?!|]') }
}

# The trimmed, non-empty lines of a file; none if it cannot be read.
def read-lines [path: path]: nothing -> list<string> {
    if not ($path | path exists) {
        return []
    }
    try {
        open --raw $path | into string | lines | str trim | where $it != ''
    } catch {
        []
    }
}
