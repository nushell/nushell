use std-rfc/program-status
use std/assert
use std/testing *

@test
def format_basic_states [] {
    assert equal (program-status format idle) $"(ansi osc)7501;state=idle(ansi st)"
    assert equal (program-status format working) $"(ansi osc)7501;state=working(ansi st)"
    assert equal (program-status format done) $"(ansi osc)7501;state=done(ansi st)"
    assert equal (program-status format error) $"(ansi osc)7501;state=error(ansi st)"
    assert equal (program-status format clear) $"(ansi osc)7501;state=clear(ansi st)"
}

@test
def format_working_with_progress_and_message [] {
    let encoded = "Downloading assets ..." | encode base64
    assert equal (
        program-status format working "Downloading assets ..." --progress 25
    ) $"(ansi osc)7501;state=working:progress=25:msg=($encoded)(ansi st)"

    assert equal (
        program-status format working --progress 0
    ) $"(ansi osc)7501;state=working:progress=0(ansi st)"
    assert equal (
        program-status format working --progress 100
    ) $"(ansi osc)7501;state=working:progress=100(ansi st)"
}

@test
def format_blocked_kinds_progress_and_app [] {
    let msg = "Apply 3: add, 1 change?"
    let encoded = $msg | encode base64
    assert equal (
        program-status format blocked $msg --kind permission --app terraform
    ) $"(ansi osc)7501;state=blocked:kind=permission:app=terraform:msg=($encoded)(ansi st)"

    assert equal (
        program-status format blocked --kind question --progress 50
    ) $"(ansi osc)7501;state=blocked:kind=question:progress=50(ansi st)"

    for kind in [permission question auth] {
        assert equal (
            program-status format blocked --kind $kind
        ) $"(ansi osc)7501;state=blocked:kind=($kind)(ansi st)"
    }
}

@test
def format_omits_empty_message [] {
    assert equal (program-status format done "") $"(ansi osc)7501;state=done(ansi st)"
    assert equal (program-status format done "\n\t") $"(ansi osc)7501;state=done(ansi st)"
}

@test
def format_sanitizes_control_characters [] {
    let encoded = "rsync failed: No such file" | encode base64
    assert equal (
        program-status format error "rsync failed:\nNo such file"
    ) $"(ansi osc)7501;state=error:msg=($encoded)(ansi st)"
}

@test
def format_unicode_message [] {
    let msg = "Syncing 日本語"
    let encoded = $msg | encode base64
    assert equal (
        program-status format working $msg
    ) $"(ansi osc)7501;state=working:msg=($encoded)(ansi st)"
}

@test
def rejects_invalid_inputs [] {
    assert error { program-status format unknown }
    assert error { program-status format working --progress -1 }
    assert error { program-status format working --progress 101 }
    assert error { program-status format done --progress 50 }
    assert error { program-status format blocked }
    assert error { program-status format blocked --kind invalid }
    assert error { program-status format done --kind permission }
    assert error { program-status format working --app "bad:app" }
    assert error { program-status format working --app "my/tool" }
    assert error { program-status format working --app ('a' | fill -c a -w 33) }
    assert error { program-status format working --app "has space" }
    assert error { program-status format working --app "" }
    assert error { program-status format working ('x' | fill -c x -w 2049) }
}

@test
def state_commands_validate_and_skip_non_tty_stdout [] {
    let out = (program-status working "Syncing photos" --progress 50)
    assert equal $out null
    program-status idle "Ready"
    program-status blocked question "Continue?" --progress 50
    program-status done "Photos synced"
    program-status error "rsync failed"
    program-status clear

    assert error { program-status working --progress 101 }
    assert error { program-status blocked bogus }
    assert error { program-status done --app "bad:name" }
}
