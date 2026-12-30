use std::{fs::File, path::PathBuf, sync::Arc};

use log::debug;
use nu_plugin::EvaluatedCall;
use nu_protocol::{ShellError, shell_error::generic::GenericError};
use polars::prelude::{CsvWriter, SerWriter, UnifiedSinkArgs};
use polars_io::csv::write::{CsvWriterOptions, SerializeOptions};

use crate::{
    command::core::{open::delimiter_byte, resource::Resource},
    values::{NuDataFrame, NuLazyFrame},
};

use super::polars_file_save_error;

pub(crate) fn command_lazy(
    call: &EvaluatedCall,
    lazy: &NuLazyFrame,
    resource: Resource,
) -> Result<(), ShellError> {
    let file_span = resource.span;
    let file_path = resource.as_string();
    debug!("Writing csv file {file_path}");
    let separator = delimiter_byte(call.get_flag("csv-delimiter")?, b',')?;

    let no_header: bool = call.has_flag("csv-no-header")?;

    let options = CsvWriterOptions {
        include_header: !no_header,
        serialize_options: Arc::new(SerializeOptions {
            separator,
            ..SerializeOptions::default()
        }),
        ..CsvWriterOptions::default()
    };

    lazy.to_polars()
        .sink(
            resource.clone().into(),
            polars::prelude::FileWriteFormat::Csv(options),
            UnifiedSinkArgs {
                cloud_options: resource.cloud_options.map(Arc::new),
                ..Default::default()
            },
        )
        .and_then(|l| l.collect())
        .map_err(|e| polars_file_save_error(e, file_span))
        .map(|_| {
            debug!("Wrote parquet file {file_path}");
        })
}

pub(crate) fn command_eager(
    call: &EvaluatedCall,
    df: &NuDataFrame,
    resource: Resource,
) -> Result<(), ShellError> {
    let file_span = resource.span;
    let file_path: PathBuf = resource.as_path_buf();
    let separator = delimiter_byte(call.get_flag("csv-delimiter")?, b',')?;
    let no_header: bool = call.has_flag("csv-no-header")?;

    let mut file = File::create(file_path).map_err(|e| {
        ShellError::Generic(GenericError::new(
            format!("Error with file name: {e}"),
            "",
            file_span,
        ))
    })?;

    let mut writer = CsvWriter::new(&mut file)
        .include_header(!no_header)
        .with_separator(separator);

    writer.finish(&mut df.to_polars()).map_err(|e| {
        ShellError::Generic(GenericError::new(
            format!("Error writing to file: {e}"),
            e.to_string(),
            file_span,
        ))
    })?;
    Ok(())
}

#[cfg(test)]
pub mod test {
    use crate::command::core::save::test::{test_eager_save, test_lazy_save, tmp_dir_sandbox};

    #[test]
    fn invalid_csv_delimiters_preserve_output() -> Result<(), Box<dyn std::error::Error>> {
        let (dir, mut plugin) = tmp_dir_sandbox()?;
        let path = dir.path().join("out.csv");
        for mode in ["into-lazy", "into-df"] {
            for delimiter in ["ab", "", "é"] {
                std::fs::write(&path, "keep")?;
                let result = plugin.eval(&format!(
                    "[[a b]; [1 2]] | polars {mode} | polars save out.csv --csv-delimiter '{delimiter}'"
                ));
                assert!(
                    result.is_err_and(|e| format!("{e:?}").contains("Incorrect delimiter")),
                    "expected rejection of {delimiter:?} with {mode}"
                );
                assert_eq!(std::fs::read_to_string(&path)?, "keep");
            }
        }
        Ok(())
    }

    #[test]
    fn csv_delimiter_override() -> Result<(), Box<dyn std::error::Error>> {
        let (dir, mut plugin) = tmp_dir_sandbox()?;
        for mode in ["into-df", "into-lazy"] {
            let name = format!("{mode}.csv");
            let _ = plugin.eval(&format!(
                "[[a b]; [1 2]] | polars {mode} | polars save {name} --csv-delimiter ';' --csv-no-header"
            ))?;
            assert_eq!(
                std::fs::read_to_string(dir.path().join(name))?.trim_end(),
                "1;2"
            );
        }
        Ok(())
    }

    #[test]
    pub fn test_csv_eager_save() -> Result<(), Box<dyn std::error::Error>> {
        test_eager_save("csv")
    }

    #[test]
    pub fn test_csv_lazy_save() -> Result<(), Box<dyn std::error::Error>> {
        test_lazy_save("csv")
    }
}
