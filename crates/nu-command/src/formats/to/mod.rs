mod command;
mod csv;
mod delimited;
mod dotenv;
#[cfg(feature = "os")]
mod file;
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
#[cfg(feature = "os")]
pub use file::ToFile;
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
    use nu_protocol::{IntoInterruptiblePipelineData, IntoPipelineData};

    if matches!(
        input,
        nu_protocol::PipelineData::Empty | nu_protocol::PipelineData::ByteStream(..)
    ) {
        return Ok(input);
    }
    let new_blocks = working_set.permanent().num_blocks()..working_set.num_blocks();
    if new_blocks.is_empty() {
        return Ok(input);
    }
    let stream_span = match &input {
        nu_protocol::PipelineData::ListStream(stream, _) => Some(stream.span()),
        _ => None,
    };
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
    if let Some(stream_span) = stream_span {
        return Ok(value.into_list()?.into_pipeline_data_with_metadata(
            stream_span,
            nu_protocol::Signals::empty(),
            metadata,
        ));
    }
    Ok(value.into_pipeline_data_with_metadata(metadata))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::from::{
        FROM_YAML, FROM_YML, FromCsv, FromJson, FromKdl, FromMd, FromMsgpack, FromMsgpackz,
        FromNuon, FromOds, FromRon, FromSsv, FromToml, FromTsv, FromXml,
    };
    use nu_protocol::engine::StateWorkingSet;

    #[test]
    fn const_format_commands_work_in_unmerged_working_set() {
        let engine_state = nu_cmd_lang::create_default_context();
        let mut working_set = StateWorkingSet::new(&engine_state);
        for cmd in [
            Box::new(FromCsv) as Box<dyn nu_protocol::engine::Command>,
            Box::new(ToCsv),
            Box::new(FromTsv),
            Box::new(ToTsv),
            Box::new(FromSsv),
            Box::new(FromNuon),
            Box::new(ToNuon),
            Box::new(FromJson),
            Box::new(ToJson),
            Box::new(FromToml),
            Box::new(ToToml),
            Box::new(FROM_YAML),
            Box::new(FROM_YML),
            Box::new(TO_YAML),
            Box::new(TO_YML),
            Box::new(FromRon),
            Box::new(ToRon),
            Box::new(FromKdl),
            Box::new(ToKdl),
            Box::new(FromXml),
            Box::new(ToXml),
            Box::new(FromMd),
            Box::new(ToMd),
            Box::new(FromMsgpack),
            Box::new(ToMsgpack),
            Box::new(FromMsgpackz),
            Box::new(ToMsgpackz),
            // `from ods` exercises the shared `from_sheets` helper also used by `from xlsx`.
            Box::new(FromOds),
            Box::new(ToOds),
            Box::new(TO_TEXT),
            Box::new(TO_TXT),
        ] {
            working_set.add_decl(cmd);
        }

        let code = b"
            const c = [[a b]; [1 2]] | to csv --noheaders | from csv --noheaders --flexible --infer
            const tv = [[a b]; [1 2]] | to tsv --noheaders | from tsv --noheaders --flexible --infer
            const sv = 'A  B\n1  2' | from ssv --noheaders --aligned-columns
            const j = {a: 1} | to json --raw | from json --strict
            const n = {a: 1} | to nuon --raw | from nuon
            const t = {a: 1} | to toml --serialize | from toml
            const y = {a: 1} | to yaml --spec 1.2 --add-directives | from yaml --spec 1.2 --ignore-tags
            const yl = {a: 1} | to yml | from yml
            const r = {a: 1} | to ron --raw | from ron
            const k = {a: 1} | to kdl --serialize | from kdl --format jik --ignore-types
            const x = {tag: a, content: [{tag: b}]} | to xml --partial-escape --self-closed | from xml --keep-comments --keep-pi --allow-dtd --namespaces
            const m = [[a]; [1]] | to md --pretty --per-element --escape-all | from md --verbose
            const mp = {a: 1} | to msgpack --serialize | from msgpack --objects
            const mpz = {a: 1} | to msgpackz --serialize | from msgpackz --objects
            const o = [[a]; [1]] | to ods --noheaders | from ods --noheaders --prefer-integers
            const tx = [1 2] | to text --no-newline --serialize
            const txt = [1 2] | to txt --no-newline --serialize
        ";
        let _ = nu_parser::parse(&mut working_set, None, code, false);
        assert!(
            working_set.parse_errors.is_empty(),
            "unexpected parse errors: {:?}",
            working_set.parse_errors
        );
    }
}
