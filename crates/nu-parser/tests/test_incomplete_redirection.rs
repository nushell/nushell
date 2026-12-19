use nu_parser::{FlatShape, flatten_block, parse};
use nu_protocol::{
    ParseError, Span,
    ast::{Expr, PipelineRedirection, RedirectionSource, RedirectionTarget},
    engine::{EngineState, StateWorkingSet},
};
use rstest::rstest;

#[rstest]
#[case(b"foo o>", RedirectionSource::Stdout)]
#[case(b"foo e>", RedirectionSource::Stderr)]
#[case(b"foo o+e>", RedirectionSource::StdoutAndStderr)]
#[case(b"foo o>>", RedirectionSource::Stdout)]
fn incomplete_redirection_is_not_a_command_argument(
    #[case] text: &[u8],
    #[case] source: RedirectionSource,
) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let block = parse(&mut working_set, None, text, true);
    let start = text.iter().rposition(|&byte| byte == b' ').unwrap() + 1;
    let connector = Span::new(start, text.len());

    assert!(
        working_set
            .parse_errors
            .iter()
            .any(|err| matches!(err, ParseError::Expected("redirection target", span) if *span == connector)),
        "parse errors: {:?}",
        working_set.parse_errors
    );

    let element = &block.pipelines[0].elements[0];
    match &element.expr.expr {
        Expr::ExternalCall(_, args) => {
            assert!(
                args.is_empty(),
                "the incomplete redirection must not be parsed as an argument: {args:?}"
            );
        }
        other => panic!("expected external call, got {other:?}"),
    }
    match element.redirection.as_ref() {
        Some(PipelineRedirection::Single {
            source: actual,
            target: RedirectionTarget::Incomplete { span },
        }) => {
            assert_eq!(*actual, source);
            assert_eq!(*span, connector);
        }
        other => panic!("expected incomplete redirection, got {other:?}"),
    }

    let flat = flatten_block(&working_set, &block);
    assert!(
        flat.contains(&(connector, FlatShape::Redirection)),
        "flattened AST: {flat:?}"
    );
    assert_eq!(
        flat.iter().filter(|(span, _)| *span == connector).count(),
        1,
        "the incomplete redirection should only appear once: {flat:?}"
    );
}
