use super::trim_cstyle_null;
use nu_engine::command_prelude::*;
use nu_protocol::DateTime;
use sysinfo::System;

#[derive(Clone)]
pub struct SysHost;

impl Command for SysHost {
    fn name(&self) -> &str {
        "sys host"
    }

    fn signature(&self) -> Signature {
        Signature::build("sys host")
            .filter()
            .category(Category::System)
            // A platform may lack some of these.
            .input_output_types(vec![(
                Type::Nothing,
                Type::Record(
                    [
                        ("name", Type::String),
                        ("os_version", Type::String),
                        ("long_os_version", Type::String),
                        ("kernel_version", Type::String),
                        ("hostname", Type::String),
                        ("uptime", Type::Duration),
                        ("boot_time", Type::Date),
                    ]
                    .into(),
                ),
            )])
    }

    fn description(&self) -> &str {
        "View information about the system host."
    }

    fn is_const(&self) -> bool {
        true
    }

    fn run(
        &self,
        _engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(host(call.head).into_pipeline_data())
    }

    fn run_const(
        &self,
        _working_set: &StateWorkingSet,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(host(call.head).into_pipeline_data())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example::plain("Show info about the system host", "sys host"),
            Example::plain("Show only the hostname", "sys host | get hostname"),
            Example::plain(
                "List the fields reported about the host",
                "sys host | columns",
            ),
        ]
    }
}

fn host(span: Span) -> Value {
    let mut record = Record::new();

    if let Ok(name) = System::name() {
        record.push("name", Value::string(trim_cstyle_null(name), span));
    }
    if let Ok(version) = System::os_version() {
        record.push("os_version", Value::string(trim_cstyle_null(version), span));
    }
    if let Ok(long_version) = System::long_os_version() {
        record.push(
            "long_os_version",
            Value::string(trim_cstyle_null(long_version), span),
        );
    }
    if let Ok(version) = System::kernel_version() {
        record.push(
            "kernel_version",
            Value::string(trim_cstyle_null(version), span),
        );
    }
    if let Ok(hostname) = System::host_name() {
        record.push("hostname", Value::string(trim_cstyle_null(hostname), span));
    }

    // Unsupported platforms report 0, as sysinfo did before it returned a `Result`.
    let uptime = System::uptime()
        .unwrap_or(0)
        .saturating_mul(1_000_000_000)
        .try_into()
        .unwrap_or(i64::MAX);

    record.push("uptime", Value::duration(uptime, span));

    let boot_time = boot_time()
        .map(|time| Value::date(time, span))
        .unwrap_or(Value::nothing(span));

    record.push("boot_time", boot_time);

    Value::record(record, span)
}

fn boot_time() -> Option<DateTime> {
    // Broken systems can apparently return really high values.
    // See: https://github.com/nushell/nushell/issues/10155
    // First, try to convert u64 to i64, and then try to create a `DateTime`.
    let secs = System::boot_time().ok()?.try_into().ok()?;
    DateTime::from_unix_seconds(secs, 0, jiff::tz::Offset::UTC).map(DateTime::to_local)
}
