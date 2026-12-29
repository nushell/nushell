use nu_engine::command_prelude::*;
use nu_protocol::shell_error::io::IoError;

use std::{net::TcpListener, ops::RangeInclusive};

#[derive(Clone)]
pub struct Port;

impl Command for Port {
    fn name(&self) -> &str {
        "port"
    }

    fn signature(&self) -> Signature {
        Signature::build("port")
            .input_output_types(vec![(Type::Nothing, Type::Int)])
            .optional(
                "start",
                SyntaxShape::Int,
                "The start port to scan (inclusive).",
            )
            .optional("end", SyntaxShape::Int, "The end port to scan (inclusive).")
            .category(Category::Network)
    }

    fn description(&self) -> &str {
        "Get a free TCP port from system."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["network", "http"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        get_free_port(engine_state, stack, call)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "get a free port between 3121 and 4000",
                example: "port 3121 4000",
                result: Some(Value::test_int(3121)),
            },
            Example {
                description: "get a free port from system",
                example: "port",
                result: None,
            },
        ]
    }
}

fn get_free_port(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
) -> Result<PipelineData, ShellError> {
    let from_io_error = IoError::factory(call.head, None);

    let start_port: Option<Spanned<usize>> = call.opt(engine_state, stack, 0)?;
    let end_port: Option<Spanned<usize>> = call.opt(engine_state, stack, 1)?;

    let free_port = if start_port.is_none() && end_port.is_none() {
        system_provided_port().map_err(&from_io_error)?
    } else {
        let (start_port, start_span) = match start_port {
            Some(p) => (p.item, Some(p.span)),
            None => (1024, None),
        };

        let start_port = match u16::try_from(start_port) {
            Ok(p) => p,
            Err(e) => {
                return Err(ShellError::CantConvert {
                    to_type: "u16".into(),
                    from_type: "usize".into(),
                    span: start_span.unwrap_or(call.head),
                    help: Some(format!("{e} (min: {}, max: {})", u16::MIN, u16::MAX)),
                });
            }
        };

        let (end_port, end_span) = match end_port {
            Some(p) => (p.item, Some(p.span)),
            None => (65535, None),
        };

        let end_port = match u16::try_from(end_port) {
            Ok(p) => p,
            Err(e) => {
                return Err(ShellError::CantConvert {
                    to_type: "u16".into(),
                    from_type: "usize".into(),
                    span: end_span.unwrap_or(call.head),
                    help: Some(format!("{e} (min: {}, max: {})", u16::MIN, u16::MAX)),
                });
            }
        };

        let range_span = match (start_span, end_span) {
            (Some(start), Some(end)) => Span::new(start.start, end.end),
            (Some(start), None) => start,
            (None, Some(end)) => end,
            (None, None) => call.head,
        };

        // check input range valid.
        if start_port > end_port {
            return Err(ShellError::InvalidRange {
                left_flank: start_port.to_string(),
                right_flank: end_port.to_string(),
                span: range_span,
            });
        }

        search_port_in_range((start_port..=end_port).into_spanned(range_span), call.head)?
    };

    Ok(Value::int(free_port as i64, call.head).into_pipeline_data())
}

fn system_provided_port() -> Result<u16, std::io::Error> {
    TcpListener::bind("127.0.0.1:0")?
        .local_addr()
        .map(|addr| addr.port())
}

/// Find an open port by binding to every possible port in range.
#[cfg(not(windows))]
fn search_port_in_range(
    range: Spanned<RangeInclusive<u16>>,
    call_span: Span,
) -> Result<u16, ShellError> {
    use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

    let listener = 'search: {
        let mut last_err = None;
        for port in range.item {
            let addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
            match TcpListener::bind(addr) {
                Ok(listener) => break 'search Ok(listener),
                Err(err) => last_err = Some(err),
            }
        }

        Err(IoError::new_with_additional_context(
            last_err.expect("range not empty, validated before"),
            range.span,
            None,
            "Every port has been tried, but no valid one was found",
        ))
    }?;

    Ok(listener
        .local_addr()
        .map_err(|err| IoError::new(err, call_span, None))?
        .port())
}

#[cfg(windows)]
mod windows {
    use super::*;

    use std::mem::offset_of;

    use ::windows::Win32::{
        Foundation::{
            ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, NO_ERROR,
            WIN32_ERROR,
        },
        NetworkManagement::IpHelper::{GetTcpTable2, MIB_TCPROW2, MIB_TCPTABLE2},
    };

    const _: () = assert!(align_of::<MIB_TCPTABLE2>() == align_of::<u32>());
    const _: () = assert!(offset_of!(MIB_TCPTABLE2, table) == size_of::<u32>());

    struct TcpTable {
        buf: Vec<u32>,
    }

    impl TcpTable {
        fn new() -> Result<Self, WIN32_ERROR> {
            let mut size = 0u32;

            // Query the required size first, then try up to four times to fill the buffer.
            for _ in 0..5 {
                let mut buf = vec![0u32; (size as usize).div_ceil(size_of::<u32>())];
                let table = (size != 0).then(|| buf.as_mut_ptr().cast::<MIB_TCPTABLE2>());

                // SAFETY:
                // - A null table pointer queries the required size. Otherwise, `buf`
                //   is aligned for `MIB_TCPTABLE2` and holds at least `size` writable bytes.
                // - `&mut size` is a valid, writable pointer to the size in bytes.
                let ret_code = WIN32_ERROR(unsafe { GetTcpTable2(table, &mut size, false) });
                match ret_code {
                    NO_ERROR => return Ok(Self { buf }),
                    ERROR_INSUFFICIENT_BUFFER => continue,
                    err => return Err(err),
                }
            }

            Err(ERROR_INSUFFICIENT_BUFFER)
        }

        /// The local port of each entry, in host byte order.
        fn local_ports(&self) -> impl Iterator<Item = u16> {
            const ROW_WORDS: usize = size_of::<MIB_TCPROW2>() / size_of::<u32>();
            const PORT_WORD: usize = offset_of!(MIB_TCPROW2, dwLocalPort) / size_of::<u32>();

            let (count, rows) = self.buf.split_first().unwrap_or((&0, &[]));
            let (rows, _) = rows.as_chunks::<ROW_WORDS>();
            rows.iter()
                .take(*count as usize)
                .map(|row| u16::from_be(row[PORT_WORD] as u16))
        }
    }

    /// Find an open port by checking the TCP table.
    ///
    /// On Windows, it is possible to bind to the same port multiple times if it was not
    /// originally bound as an exclusive port[^so].
    /// The Rust implementation of [`TcpListener::bind`] currently does not enforce exclusive
    /// binding, which means the same port can be bound more than once.  
    /// Because of this, we cannot simply try binding to a port to check if it is free.  
    /// Instead, we query the [TCP table](https://learn.microsoft.com/en-us/windows/win32/api/iphlpapi/nf-iphlpapi-gettcptable2)
    /// to see which ports are already in use and then pick one that is not listed.
    ///
    /// [^so]: <https://docs.microsoft.com/en-us/windows/win32/winsock/using-so-reuseaddr-and-so-exclusiveaddruse>
    #[cfg(windows)]
    pub fn search_port_in_range(
        range: Spanned<RangeInclusive<u16>>,
        call_span: Span,
    ) -> Result<u16, ShellError> {
        use std::collections::HashSet;

        let table = TcpTable::new()
            .map_err(|err| {
                (
                    err,
                    match err {
                        NO_ERROR => unreachable!("handled as Ok variant"),
                        ERROR_INSUFFICIENT_BUFFER => "The buffer for TcpTable is not large enough",
                        ERROR_INVALID_PARAMETER => "SizePointer was null or not writable",
                        ERROR_NOT_SUPPORTED => "GetTcpTable2 is not supported on this OS",
                        _ => "Unexpected error code from GetTcpTable2",
                    },
                )
            })
            .map_err(|(err, msg)| {
                ShellError::Io(IoError::new_with_additional_context(
                    std::io::Error::from_raw_os_error(err.0 as i32),
                    call_span,
                    None,
                    msg,
                ))
            })?;

        let used_ports: HashSet<u16> = table.local_ports().collect();

        for port in range.item {
            if !used_ports.contains(&port) {
                return Ok(port);
            }
        }

        Err(IoError::new_with_additional_context(
            std::io::Error::from(std::io::ErrorKind::AddrInUse),
            call_span,
            None,
            "All ports in the range were taken",
        )
        .into())
    }
}

#[cfg(windows)]
use windows::search_port_in_range;
