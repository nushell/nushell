use crate::{
    query_json::QueryJson, query_web::QueryWeb, query_webpage_info::QueryWebpageInfo,
    query_xml::QueryXml,
};
use nu_plugin::{EvaluatedCall, Plugin, PluginCommand, SimplePluginCommand};
use nu_protocol::{Category, Example, LabeledError, Signature, Value};

#[derive(Default)]
pub struct Query;

impl Query {
    pub fn new() -> Self {
        Default::default()
    }
}

impl Plugin for Query {
    fn version(&self) -> String {
        env!("CARGO_PKG_VERSION").into()
    }

    fn commands(&self) -> Vec<Box<dyn PluginCommand<Plugin = Self>>> {
        vec![
            Box::new(QueryCommand),
            Box::new(QueryJson),
            Box::new(QueryXml),
            Box::new(QueryWeb),
            Box::new(QueryWebpageInfo),
        ]
    }
}

// With no subcommand
pub struct QueryCommand;

impl SimplePluginCommand for QueryCommand {
    type Plugin = Query;

    fn name(&self) -> &str {
        "query"
    }

    fn description(&self) -> &str {
        "Show all the query commands"
    }

    fn signature(&self) -> Signature {
        Signature::build(PluginCommand::name(self)).category(Category::Filters)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "List the available query subcommands.",
                example: "query",
                result: None,
            },
            Example {
                description: "Read a nested field from a JSON document.",
                example: r#"'{"repo": {"name": "nushell", "stars": 30000}}' | query json repo.name"#,
                result: Some(Value::test_string("nushell")),
            },
            Example {
                description: "Read an attribute from an XML document.",
                example: r#"'<a href="/docs">docs</a>' | query xml 'string(//a/@href)'"#,
                result: Some(Value::test_string("/docs")),
            },
            Example {
                description: "Collect the headings of an HTML document.",
                example: "'<html><body><h1>Hi</h1></body></html>' | query web -q h1",
                result: Some(Value::test_list(vec![Value::test_list(vec![
                    Value::test_string("Hi"),
                ])])),
            },
        ]
    }

    fn run(
        &self,
        _plugin: &Query,
        engine: &nu_plugin::EngineInterface,
        call: &EvaluatedCall,
        _input: &Value,
    ) -> Result<Value, LabeledError> {
        Ok(Value::string(engine.get_help()?, call.head))
    }
}

#[cfg(test)]
// `Result<_, ShellError>` is what plugin example tests return; the workspace allows it too.
#[allow(clippy::result_large_err)]
mod test {
    use super::*;
    use nu_plugin_test_support::PluginTest;

    #[test]
    fn test_examples() -> Result<(), nu_protocol::ShellError> {
        PluginTest::new("query", Query.into())?.test_command_examples(&QueryCommand)
    }
}
