# Wrapper over the terminal OSC 7501 program status protocol. Your terminal application may not support any/some of the commands.
#
# Each report is a self-contained escape sequence; the shell does not persist state or auto-reset it.
# Commands only emit escape sequences when stdout is a terminal.

const VALID_STATES = [idle working blocked done error clear]
const VALID_BLOCKED_KINDS = [permission question auth]

def build-sequence [
    state: string
    message: any
    progress: any
    kind: any
    app: any
]: nothing -> string {
    if ($state not-in $VALID_STATES) {
        error make {
            msg: $"Invalid state '($state)': expected one of ($VALID_STATES | str join ', ')"
        }
    }

    if ($progress != null) {
        if ($state not-in [working blocked]) {
            error make {
                msg: "--progress is only valid with states 'working' and 'blocked'"
            }
        }
        if ($progress < 0) or ($progress > 100) {
            error make {
                msg: $"Invalid --progress value ($progress): expected an integer between 0 and 100"
            }
        }
    }

    if ($state == "blocked") {
        if ($kind == null) {
            error make {
                msg: "--kind is required with state 'blocked' (permission, question, or auth)"
            }
        }
        if ($kind not-in $VALID_BLOCKED_KINDS) {
            error make {
                msg: $"Invalid --kind value '($kind)': expected one of ($VALID_BLOCKED_KINDS | str join ', ')"
            }
        }
    } else if ($kind != null) {
        error make {
            msg: "--kind is only valid with state 'blocked'"
        }
    }

    mut fields = [$"state=($state)"]

    if ($kind != null) {
        $fields = ($fields | append $"kind=($kind)")
    }

    if ($progress != null) {
        $fields = ($fields | append $"progress=($progress)")
    }

    if ($app != null) {
        if ($app !~ '^[A-Za-z0-9_.+-]{1,32}$') {
            error make {
                msg: $"Invalid --app value '($app)': expected 1 to 32 characters matching [A-Za-z0-9_.+-]"
            }
        }
        $fields = ($fields | append $"app=($app)")
    }

    if ($message != null) {
        # OSC 7501 discards a report whose msg has control characters or is over 2048 bytes
        let message = $message | str replace --all --regex '[\x00-\x1f\x7f-\x9f]+' ' ' | str trim
        if ($message | is-not-empty) {
            let byte_len = $message | str length --utf-8-bytes
            if $byte_len > 2048 {
                error make {
                    msg: $"Message is ($byte_len) bytes: OSC 7501 allows at most 2048"
                }
            }
            $fields = ($fields | append $"msg=($message | encode base64)")
        }
    }

    $"(ansi osc)7501;($fields | str join ':')(ansi st)"
}

def emit-if-tty [seq: string]: nothing -> nothing {
    if (is-terminal --stdout) {
        print -n $seq
    }
}

# Format an OSC 7501 program status escape sequence without printing it.
export def format [
    state: string # Status state: idle, working, blocked, done, error, or clear
    message?: string # Optional human-readable message (base64-encoded in `msg=`)
    --progress (-p): int # Completion percentage (0..=100), valid with states `working` and `blocked`
    --kind (-k): string # Blocked reason: permission, question, or auth (required with state `blocked`)
    --app (-a): string # Optional application identifier (1 to 32 chars matching [A-Za-z0-9_.+-])
]: nothing -> string {
    build-sequence $state $message $progress $kind $app
}

# Report that the program is idle.
export def idle [
    message?: string # Optional human-readable message
    --app (-a): string # Optional application identifier
]: nothing -> nothing {
    let seq = build-sequence idle $message null null $app
    emit-if-tty $seq
}

# Report that the program is actively working, optionally with progress (0..=100).
export def working [
    message?: string # Optional human-readable message
    --progress (-p): int # Optional completion percentage between 0 and 100
    --app (-a): string # Optional application identifier
]: nothing -> nothing {
    let seq = build-sequence working $message $progress null $app
    emit-if-tty $seq
}

# Report that the program is blocked waiting on user input.
export def blocked [
    kind: string # Blocked reason: permission, question, or auth
    message?: string # Optional human-readable message
    --progress (-p): int # Optional completion percentage between 0 and 100
    --app (-a): string # Optional application identifier
]: nothing -> nothing {
    let seq = build-sequence blocked $message $progress $kind $app
    emit-if-tty $seq
}

# Report that the task finished successfully.
export def done [
    message?: string # Optional human-readable message
    --app (-a): string # Optional application identifier
]: nothing -> nothing {
    let seq = build-sequence done $message null null $app
    emit-if-tty $seq
}

# Report that the task failed with an error.
export def error [
    message?: string # Optional human-readable message
    --app (-a): string # Optional application identifier
]: nothing -> nothing {
    let seq = build-sequence error $message null null $app
    emit-if-tty $seq
}

# Clear any previously reported persistent program status.
export def clear [
    --app (-a): string # Optional application identifier
]: nothing -> nothing {
    let seq = build-sequence clear null null null $app
    emit-if-tty $seq
}
