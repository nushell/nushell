# Wrapper over the terminal OSC 7501 program status protocol. Your terminal application may not support any/some of the commands.
#
# Each report is a self-contained escape sequence; the shell does not persist state or auto-reset it.
# Commands only emit escape sequences when stdout is an unredirected terminal.

const VALID_STATES = [idle working blocked done error clear]
const VALID_BLOCKED_KINDS = [permission question auth]

def encode-message [message: string]: nothing -> string {
    $message | encode base64
}

def validate-app [app: string]: nothing -> nothing {
    if ($app !~ '^[A-Za-z0-9_.,+/=-]+$') {
        error make {
            msg: $"Invalid --app value '($app)': expected non-empty characters matching [A-Za-z0-9_.,+/=-]"
        }
    }
}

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
        if ($state != "working") {
            error make {
                msg: "--progress is only valid with state 'working'"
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
        validate-app $app
        $fields = ($fields | append $"app=($app)")
    }

    if ($message != null) and ($message | is-not-empty) {
        $fields = ($fields | append $"msg=(encode-message $message)")
    }

    $"(ansi osc)7501;($fields | str join ':')(ansi st)"
}

def emit-if-tty [seq: string, redirected: bool]: nothing -> nothing {
    if (is-terminal --stdout) and not $redirected {
        print -n $seq
    }
}

# Format an OSC 7501 program status escape sequence without printing it.
export def format [
    state: string # Status state: idle, working, blocked, done, error, or clear
    message?: string # Optional human-readable message (base64-encoded in `msg=`)
    --progress (-p): int # Completion percentage (0..=100), valid only with state `working`
    --kind (-k): string # Blocked reason: permission, question, or auth (required with state `blocked`)
    --app (-a): string # Optional application identifier matching [A-Za-z0-9_.,+/=-]
]: nothing -> string {
    build-sequence $state $message $progress $kind $app
}

# Report that the program is idle.
export def idle [
    message?: string # Optional human-readable message
    --app (-a): string # Optional application identifier
]: nothing -> nothing {
    let seq = build-sequence idle $message null null $app
    emit-if-tty $seq (is-redirected)
}

# Report that the program is actively working, optionally with progress (0..=100).
export def working [
    message?: string # Optional human-readable message
    --progress (-p): int # Optional completion percentage between 0 and 100
    --app (-a): string # Optional application identifier
]: nothing -> nothing {
    let seq = build-sequence working $message $progress null $app
    emit-if-tty $seq (is-redirected)
}

# Report that the program is blocked waiting on user input.
export def blocked [
    kind: string # Blocked reason: permission, question, or auth
    message?: string # Optional human-readable message
    --app (-a): string # Optional application identifier
]: nothing -> nothing {
    let seq = build-sequence blocked $message null $kind $app
    emit-if-tty $seq (is-redirected)
}

# Report that the task finished successfully.
export def done [
    message?: string # Optional human-readable message
    --app (-a): string # Optional application identifier
]: nothing -> nothing {
    let seq = build-sequence done $message null null $app
    emit-if-tty $seq (is-redirected)
}

# Report that the task failed with an error.
export def error [
    message?: string # Optional human-readable message
    --app (-a): string # Optional application identifier
]: nothing -> nothing {
    let seq = build-sequence error $message null null $app
    emit-if-tty $seq (is-redirected)
}

# Clear any previously reported persistent program status.
export def clear [
    --app (-a): string # Optional application identifier
]: nothing -> nothing {
    let seq = build-sequence clear null null null $app
    emit-if-tty $seq (is-redirected)
}
