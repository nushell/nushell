//! The settings of the shell, completed as the path they are written at: each is offered with
//! what it is and what it does.

use super::shell::{Shell, program};

/// A setting is described by its type and what it does, and previewed with its default and how
/// it is set.
#[test]
fn a_setting_is_offered_with_what_it_does() {
    let offers = Shell::new().detailed("$env.config.completions.qu⌶");
    let [quick] = offers.as_slice() else {
        panic!("one setting begins so: {offers:#?}");
    };
    assert_eq!(quick.suggestion.value, "quick");
    let description = quick.suggestion.description.as_deref().unwrap_or_default();
    assert!(description.starts_with("bool · "), "{description}");

    let preview = quick
        .detail
        .preview
        .clone()
        .map(|preview| preview.coerce_into_string());
    let Some(Ok(preview)) = preview else {
        panic!("a setting is previewed as text: {quick:#?}");
    };
    for said in ["Default: true", "$env.config.completions.quick = true"] {
        assert!(preview.contains(said), "`{said}` is in:\n{preview}");
    }
}

/// A setting that holds others is described by them, and is taken without a space, for the
/// path to go on.
#[test]
fn a_setting_that_holds_others_names_them() {
    let asked = Shell::new().at("$env.config.display_e⌶");
    assert_eq!(
        asked.offer("display_errors").description.as_deref(),
        Some("record · exit_code, termination_signal")
    );
    assert_eq!(
        asked.taking("display_errors"),
        "$env.config.display_errors⌶"
    );
}

/// What is set in the session is what holds from then on: a shell that was told not to look
/// for programs offers none.
#[test]
fn what_is_set_in_the_session_holds() {
    let shell = Shell::new().with_programs(&["zz-tool"]);
    shell.at("zz-⌶").offers(&[&program("zz-tool")]);
    shell
        .with_source("$env.config.completions.external.enable = false")
        .at("zz-⌶")
        .offers_nothing();
}

/// The modules of `completions.modules` are loaded for the line `debug complete` is given, in a
/// script as at the prompt: a module that adds a subcommand to another's command, and one of a
/// program that is named as a command of the shell. `commandline complete` loads them too.
#[test]
fn the_modules_set_in_a_script_complete_its_lines() {
    let shell = Shell::new();
    shell.write(
        "modules/tool-completions.nu",
        "export extern tool [--fast]\n",
    );
    shell.write(
        "modules/tool-extra.nu",
        "export extern \"tool extra\" [--more]\n",
    );
    shell.write(
        "modules/find/find-completions.nu",
        "export extern find [--name: string]\n",
    );
    let modules = shell.here().join("modules");
    let offered = |line: &str| -> Vec<String> {
        let shown = shell.eval(&format!(
            "$env.config.completions.modules = [r#'{}'#]
             debug complete '{line}' | get shown.value | str join ' '",
            modules.display()
        ));
        shown.split_whitespace().map(str::to_owned).collect()
    };
    assert_eq!(offered("tool ex"), ["extra"]);
    assert!(offered("tool extra --").contains(&"--more".to_owned()));
    assert_eq!(offered("^find --na"), ["--name"]);
    let words = shell.eval(&format!(
        "$env.config.completions.modules = [r#'{}'#]
         'tool ex' | commandline complete | str join ' '",
        modules.display()
    ));
    assert_eq!(words, "extra");
}

/// A module may hand words to another's extern, which is loaded with it: `pager` completes
/// `tool extra`'s flags though no line names `tool`.
#[test]
fn a_module_loads_the_module_it_hands_words_to() {
    let shell = Shell::new();
    shell.write(
        "modules/tool-completions.nu",
        "export extern tool [--fast]\nexport extern \"tool extra\" [--more]\n",
    );
    shell.write(
        "modules/pager-completions.nu",
        "export extern pager [--wide, ...args: string@(argv-of \"tool extra\")]\n",
    );
    let shown = shell.eval(&format!(
        "$env.config.completions.modules = [r#'{}'#]
         debug complete 'pager --mo' | get shown.value | str join ' '",
        shell.here().join("modules").display()
    ));
    assert_eq!(shown, "--more");
}

/// `debug complete` answers as a script does: it waits for a slow source rather than answering
/// without it, as a prompt that keeps being typed at would.
#[test]
fn debug_complete_waits_for_a_slow_source() {
    let shell = Shell::new();
    let shown = shell.eval(
        "def slow []: nothing -> table<value: string> { sleep 300ms; [a b] | wrap value }
         extern foo [x: string@slow.value]
         debug complete 'foo |' | get shown.value | str join ' '",
    );
    assert_eq!(shown, "a b");
}
