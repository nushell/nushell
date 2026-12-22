use nu_plugin::{EngineInterface, EvaluatedCall, PluginCommand};
use nu_protocol::{
    Category, Example, IntoPipelineData, LabeledError, PipelineData, Signature, Value, record,
};

use crate::{PolarsPlugin, values::PolarsPluginObject};

#[derive(Clone)]
pub struct ListDF;

impl PluginCommand for ListDF {
    type Plugin = PolarsPlugin;

    fn name(&self) -> &str {
        "polars store-ls"
    }

    fn description(&self) -> &str {
        "Lists stored polars objects."
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name()).category(Category::Custom("dataframe".into()))
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![Example {
            description: "Creates a new dataframe and shows it in the dataframe list",
            example: r#"let test = ([[a b];[1 2] [3 4]] | polars into-df);
    polars store-ls"#,
            result: None,
        }]
    }

    fn run(
        &self,
        plugin: &Self::Plugin,
        engine: &EngineInterface,
        call: &EvaluatedCall,
        _input: PipelineData,
    ) -> Result<PipelineData, LabeledError> {
        let vals = plugin.cache.process_entries(|(key, value)| {
            let span_contents = engine.get_span_contents(value.span)?;
            let span_contents = String::from_utf8_lossy(&span_contents);
            let (type_name, df) = match &value.value {
                PolarsPluginObject::NuDataFrame(df) => ("DataFrame", Some(df.clone())),
                PolarsPluginObject::NuLazyFrame(lf) => {
                    ("LazyFrame", Some(lf.clone().collect(call.head)?))
                }
                PolarsPluginObject::NuExpression(_) => ("Expression", None),
                PolarsPluginObject::NuLazyGroupBy(_) => ("LazyGroupBy", None),
                PolarsPluginObject::NuWhen(_) | PolarsPluginObject::NuPolarsTestData(_, _) => {
                    ("When", None)
                }
                PolarsPluginObject::NuDataType(_) => ("DataType", None),
                PolarsPluginObject::NuSchema(_) => ("Schema", None),
                PolarsPluginObject::NuSelector(_) => ("Selector", None),
            };
            let (columns, rows, estimated_size) = match df {
                Some(df) => (
                    Value::int(df.as_ref().width() as i64, call.head),
                    Value::int(df.as_ref().height() as i64, call.head),
                    Value::filesize(df.to_polars().estimated_size() as i64, call.head),
                ),
                None => (
                    Value::nothing(call.head),
                    Value::nothing(call.head),
                    Value::nothing(call.head),
                ),
            };
            Ok(Value::record(
                record! {
                    "key" => Value::string(key.to_string(), call.head),
                    "created" => nu_protocol::IntoValue::into_value(value.created, call.head),
                    "columns" => columns,
                    "rows" => rows,
                    "type" => Value::string(type_name, call.head),
                    "estimated_size" => estimated_size,
                    "span_contents" => Value::string(span_contents, value.span),
                    "span_start" => Value::int(value.span.start as i64, call.head),
                    "span_end" => Value::int(value.span.end as i64, call.head),
                    "reference_count" => Value::int(value.reference_count as i64, call.head),
                },
                call.head,
            ))
        })?;
        Ok(Value::list(vals, call.head).into_pipeline_data())
    }
}

#[cfg(test)]
mod test {
    use std::{collections::HashMap, sync::Arc};

    use nu_plugin_test_support::PluginTest;
    use nu_protocol::{ShellError, Span, Value};

    use crate::PolarsPlugin;

    #[test]
    fn test_store_ls_created_and_source_span() -> Result<(), ShellError> {
        let plugin: Arc<PolarsPlugin> = PolarsPlugin::new_test_mode()?.into();
        let mut plugin_test = PluginTest::new("polars", Arc::clone(&plugin))?;

        plugin_test.eval("[[a b]; [1 2] [3 4]] | polars into-lazy | polars group-by a")?;
        plugin_test.eval("polars when ((polars col a) > 2) 4")?;

        let rows = plugin_test
            .eval("polars store-ls")?
            .into_value(Span::test_data())?;
        let spans: HashMap<String, Span> = plugin
            .cache
            .process_entries(|(key, entry)| Ok((key.to_string(), entry.span)))?
            .into_iter()
            .collect();

        assert_eq!(rows.as_list()?.len(), spans.len());
        let mut types = vec![];
        for row in rows.as_list()? {
            let row = row.as_record()?;
            assert_eq!(row.len(), 10);
            let span = spans[row.get("key").expect("key column").as_str()?];
            row.get("created").expect("created column").as_date()?;
            assert_eq!(
                row.get("span_start"),
                Some(&Value::test_int(span.start as i64))
            );
            assert_eq!(row.get("span_end"), Some(&Value::test_int(span.end as i64)));
            assert_eq!(
                row.get("span_contents")
                    .expect("span_contents column")
                    .span(),
                span
            );
            types.push(row.get("type").expect("type column").as_str()?);
        }
        assert!(types.contains(&"LazyGroupBy") && types.contains(&"When"));
        Ok(())
    }
}
