use nu_parser::parse;
use nu_protocol::engine::StateWorkingSet;

/// A `type` statement stores its alias once: the block reserves it ahead of its statements, and
/// the statement fills it in, in a module and exported too.
#[test]
fn a_type_statement_stores_its_alias_once() {
    let engine_state = nu_cmd_lang::create_default_context();
    for (source, aliases) in [
        ("type A = int", 1),
        ("type A = int; type B = string", 2),
        ("module m { export type A = int }", 1),
    ] {
        let mut working_set = StateWorkingSet::new(&engine_state);
        let before = working_set.num_type_aliases();
        parse(&mut working_set, None, source.as_bytes(), false);
        assert!(
            working_set.parse_errors.is_empty(),
            "{source}: {:?}",
            working_set.parse_errors
        );
        assert_eq!(working_set.num_type_aliases() - before, aliases, "{source}");
    }
}
