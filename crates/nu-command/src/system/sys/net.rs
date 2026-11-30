use super::{sysinfo_error, trim_cstyle_null};
use nu_engine::command_prelude::*;
use nu_protocol::Effect;
use sysinfo::Networks;

#[derive(Clone)]
pub struct SysNet;

impl Command for SysNet {
    fn name(&self) -> &str {
        "sys net"
    }

    fn signature(&self) -> Signature {
        Signature::build("sys net")
            .effect(Effect::Reads)
            .filter()
            .category(Category::System)
            .input_output_types(vec![(
                Type::Nothing,
                Type::Table(
                    [
                        ("name", Type::String),
                        ("mac", Type::String),
                        ("ip", Type::table()),
                        ("sent", Type::Filesize),
                        ("recv", Type::Filesize),
                    ]
                    .into(),
                ),
            )])
    }

    fn description(&self) -> &str {
        "View information about the system network interfaces."
    }

    fn run(
        &self,
        _engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(net(call.head)?.into_pipeline_data())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Show info about the system network",
                example: "sys net",
                result: None,
            },
            Example {
                description: "Show the bytes sent and received per interface",
                example: "sys net | select name sent recv",
                result: None,
            },
            Example {
                description: "List the network interface names",
                example: "sys net | get name",
                result: None,
            },
        ]
    }
}

fn net(span: Span) -> Result<Value, ShellError> {
    let networks = Networks::new_with_refreshed_list()
        .map_err(|err| sysinfo_error(err, span))?
        .iter()
        .map(|(iface, data)| {
            let ip_addresses = data
                .ip_networks()
                .iter()
                .map(|ip| {
                    let protocol = match ip.addr {
                        std::net::IpAddr::V4(_) => "ipv4",
                        std::net::IpAddr::V6(_) => "ipv6",
                    };
                    Value::record(
                        record! {
                            "address" => Value::string(ip.addr.to_string(), span),
                            "protocol" => Value::string(protocol, span),
                            "loop" => Value::bool(ip.addr.is_loopback(), span),
                            "multicast" => Value::bool(ip.addr.is_multicast(), span),
                        },
                        span,
                    )
                })
                .collect();
            let record = record! {
                "name" => Value::string(trim_cstyle_null(iface.to_string_lossy()), span),
                "mac" => Value::string(data.mac_address().to_string(), span),
                "ip" => Value::list(ip_addresses, span),
                "sent" => Value::filesize(data.total_transmitted() as i64, span),
                "recv" => Value::filesize(data.total_received() as i64, span),
            };

            Value::record(record, span)
        })
        .collect();

    Ok(Value::list(networks, span))
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(SysNet)
    }
}
