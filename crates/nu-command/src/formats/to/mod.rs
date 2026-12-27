mod command;
mod csv;
mod delimited;
mod dotenv;
mod json;
mod kdl;
mod md;
mod msgpack;
mod msgpackz;
mod nuon;
mod ods;
mod ron;
mod text;
mod toml;
mod tsv;
mod xml;
mod yaml;

pub use self::csv::ToCsv;
pub use self::toml::ToToml;
pub use command::To;
pub use dotenv::ToDotenv;
pub use json::ToJson;
pub use kdl::ToKdl;
pub use md::ToMd;
pub use msgpack::ToMsgpack;
pub use msgpackz::ToMsgpackz;
pub use nuon::ToNuon;
pub use ods::ToOds;
pub use ron::ToRon;
pub use text::{TO_TEXT, TO_TXT, ToTextLike};
pub use tsv::ToTsv;
pub use xml::ToXml;
pub use yaml::{TO_YAML, TO_YML, ToYamlLike};

pub(crate) use delimited::{ascii_char_flag, parse_single_char_flag};
#[cfg_attr(not(feature = "network"), expect(unused))]
pub(crate) use json::value_to_json_value;
pub(crate) use toml::nu_value_to_toml_value;

/// Replaces closures whose blocks live only in `working_set` with their source text so
/// serializers that read from the permanent [`nu_protocol::engine::EngineState`] can
/// format them under `--serialize`.
pub(crate) fn resolve_const_closures(
    working_set: &nu_protocol::engine::StateWorkingSet,
    mut input: nu_protocol::PipelineData,
    span: nu_protocol::Span,
) -> Result<nu_protocol::PipelineData, nu_protocol::ShellError> {
    use nu_protocol::IntoPipelineData;

    let new_blocks = working_set.permanent().num_blocks()..working_set.num_blocks();
    if new_blocks.is_empty() {
        return Ok(input);
    }
    let metadata = input.take_metadata();
    let mut value = input.into_value(span)?;
    value.recurse_mut(&mut |item| {
        if let nu_protocol::Value::Closure { val, .. } = item
            && new_blocks.contains(&val.block_id.get())
            && let Some(span) = working_set.get_block(val.block_id).span
        {
            let source = String::from_utf8_lossy(working_set.get_span_contents(span));
            *item = nu_protocol::Value::string(source, item.span());
        }
        Ok::<(), nu_protocol::ShellError>(())
    })?;
    Ok(value.into_pipeline_data_with_metadata(metadata))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::from::{FROM_YAML, FromJson, FromNuon, FromToml};
    use nu_protocol::engine::StateWorkingSet;

    #[test]
    fn const_format_commands_work_in_unmerged_working_set() {
        let engine_state = nu_cmd_lang::create_default_context();
        let mut working_set = StateWorkingSet::new(&engine_state);
        working_set.add_decl(Box::new(FromNuon));
        working_set.add_decl(Box::new(ToNuon));
        working_set.add_decl(Box::new(FromJson));
        working_set.add_decl(Box::new(ToJson));
        working_set.add_decl(Box::new(FromToml));
        working_set.add_decl(Box::new(ToToml));
        working_set.add_decl(Box::new(FROM_YAML));
        working_set.add_decl(Box::new(TO_YAML));

        let code = b"
            const j = {a: 1} | to json --raw | from json --strict
            const n = {a: 1} | to nuon --raw | from nuon
            const t = {a: 1} | to toml --serialize | from toml
            const y = {a: 1} | to yaml --spec 1.2 --add-directives | from yaml --spec 1.2 --ignore-tags
        ";
        let _ = nu_parser::parse(&mut working_set, None, code, false);
        assert!(
            working_set.parse_errors.is_empty(),
            "unexpected parse errors: {:?}",
            working_set.parse_errors
        );
    }
}
