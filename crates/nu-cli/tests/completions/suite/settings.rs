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
