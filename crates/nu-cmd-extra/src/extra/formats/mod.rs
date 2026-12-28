mod from;
mod to;

pub(crate) use from::url::FromUrl;
pub use to::html::ToHtml;

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::{
        IntoPipelineData, PipelineData, Span, Value,
        engine::{Command, EngineState, Stack, StateWorkingSet},
        ir::Call,
    };

    #[test]
    fn const_extra_format_commands_work_in_unmerged_working_set() {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        let from_url_id = working_set.add_decl(Box::new(FromUrl));
        let to_html_id = working_set.add_decl(Box::new(ToHtml));

        let span = Span::test_data();
        let mut stack = Stack::new();

        let from_url_call = Call::build(from_url_id, span).finish();
        let parsed = FromUrl
            .run_const(
                &working_set,
                &mut stack,
                &from_url_call,
                Value::test_string("a=1&b=two").into_pipeline_data(),
            )
            .expect("from url should work in an unmerged working set");
        from_url_call.leave(&mut stack);

        let mut html_builder = Call::build(to_html_id, span);
        for flag in ["partial", "dark", "raw", "no-color", "html-color"] {
            html_builder.add_named(&mut stack, flag, "", span, Value::test_bool(true));
        }
        let html_call = html_builder.finish();
        let html = ToHtml
            .run_const(&working_set, &mut stack, &html_call, parsed)
            .expect("to html should work in an unmerged working set")
            .into_value(span)
            .expect("to html should produce a value");
        html_call.leave(&mut stack);
        assert!(html.as_str().expect("html string").contains("two"));

        let mut list_builder = Call::build(to_html_id, span);
        list_builder.add_named(&mut stack, "list", "", span, Value::test_bool(true));
        let list_call = list_builder.finish();
        let themes = ToHtml
            .run_const(&working_set, &mut stack, &list_call, PipelineData::empty())
            .expect("to html --list should work in an unmerged working set");
        list_call.leave(&mut stack);
        assert!(themes.into_value(span).is_ok());
    }
}
