use super::super::{
    nu_common::{self, collect_input, has_simple_value},
    views::{Preview, ViewConfig},
};
use super::ViewCommand;
use anyhow::Result;
use nu_color_config::StyleComputer;
use nu_protocol::{
    Value,
    engine::{EngineState, Stack},
};

#[derive(Default, Clone)]
pub struct ExpandCmd;

impl ExpandCmd {
    pub fn new() -> Self {
        Self
    }
}

impl ExpandCmd {
    pub const NAME: &'static str = "expand";
}

impl ViewCommand for ExpandCmd {
    type View = Preview;

    fn name(&self) -> &'static str {
        Self::NAME
    }

    fn description(&self) -> &'static str {
        ""
    }

    fn parse(&mut self, _: &str) -> Result<()> {
        Ok(())
    }

    fn spawn(
        &mut self,
        engine_state: &EngineState,
        stack: &mut Stack,
        value: Option<Value>,
        _: &ViewConfig,
    ) -> Result<Self::View> {
        if let Some(value) = value {
            let value_as_string = convert_value_to_string(value, engine_state, stack)?;
            Ok(Preview::new(&value_as_string))
        } else {
            Ok(Preview::new(""))
        }
    }
}

fn convert_value_to_string(
    value: Value,
    engine_state: &EngineState,
    stack: &mut Stack,
) -> Result<String> {
    let (cols, vals) = collect_input(value.clone())?;

    let has_no_head = cols.is_empty() || (cols.len() == 1 && cols[0].is_empty());
    let config = stack.get_config(engine_state);
    if !has_no_head && let Some(value) = has_simple_value(&vals) {
        Ok(value.to_abbreviated_string(&config))
    } else {
        let style_computer = StyleComputer::from_config(engine_state, stack);
        let table =
            nu_common::try_build_table(value, engine_state.signals(), &config, style_computer);

        Ok(table)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::record;

    #[test]
    fn a_single_nested_value_is_expanded() -> Result<()> {
        let nested = Value::test_record(record! {
            "outer" => Value::test_record(record! { "inner" => Value::test_string("text") }),
        });
        let text = convert_value_to_string(nested, &EngineState::new(), &mut Stack::new())?;

        assert!(text.contains("inner"), "{text}");
        assert!(text.contains("text"), "{text}");
        Ok(())
    }

    #[test]
    fn a_single_simple_value_is_shown_as_is() -> Result<()> {
        let value = Value::test_record(record! { "a" => Value::test_int(5) });
        let text = convert_value_to_string(value, &EngineState::new(), &mut Stack::new())?;

        assert_eq!(text, "5");
        Ok(())
    }
}
