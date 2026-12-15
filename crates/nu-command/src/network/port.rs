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
        Networking::WinSock::ntohs,
    };

    const _: () = assert!(align_of::<MIB_TCPTABLE2>() == align_of::<u32>());
    const _: () = assert!(align_of::<MIB_TCPROW2>() == align_of::<u32>());
    const _: () = assert!(offset_of!(MIB_TCPTABLE2, dwNumEntries) == 0);
    const _: () =
        assert!(offset_of!(MIB_TCPTABLE2, table).is_multiple_of(align_of::<MIB_TCPROW2>()));

    struct TcpTable {
        buf: Vec<u32>,
    }

    impl TcpTable {
        fn new() -> Result<Self, WIN32_ERROR> {
            let mut size = 0u32;

            // SAFETY:
            // - Passing a null table pointer queries the required buffer size.
            // - `&mut size` is a valid, non-null out pointer.
            let initial = WIN32_ERROR(unsafe { GetTcpTable2(None, &mut size, false) });
            match initial {
                NO_ERROR => return Ok(Self { buf: Vec::new() }),
                ERROR_INSUFFICIENT_BUFFER => {}
                err => return Err(err),
            }

            // Retry a few times in case new TCP connections open between calls.
            for _ in 0..4 {
                let word_len = (size as usize).div_ceil(size_of::<u32>());
                let byte_cap = word_len
                    .checked_mul(size_of::<u32>())
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or(ERROR_INSUFFICIENT_BUFFER)?;
                let mut buf = vec![0u32; word_len];
                size = byte_cap;

                // SAFETY:
                // - `buf` is non-null, aligned to `align_of::<MIB_TCPTABLE2>()`, and has `size` writable bytes.
                // - `&mut size` holds the buffer capacity in bytes.
                let ret_code = WIN32_ERROR(unsafe {
                    GetTcpTable2(
                        Some(buf.as_mut_ptr().cast::<MIB_TCPTABLE2>()),
                        &mut size,
                        false,
                    )
                });
                match ret_code {
                    NO_ERROR => return Ok(Self { buf }),
                    ERROR_INSUFFICIENT_BUFFER => continue,
                    err => return Err(err),
                }
            }

            Err(ERROR_INSUFFICIENT_BUFFER)
        }

        fn rows(&self) -> &[MIB_TCPROW2] {
            let byte_len = self.buf.len() * size_of::<u32>();
            let table_offset = offset_of!(MIB_TCPTABLE2, table);
            if byte_len < table_offset {
                return &[];
            }

            let num_entries = self.buf[0] as usize;
            let max_rows = (byte_len - table_offset) / size_of::<MIB_TCPROW2>();
            let count = num_entries.min(max_rows);
            if count == 0 {
                return &[];
            }

            // SAFETY:
            // - `self.buf` is aligned to `align_of::<u32>() == align_of::<MIB_TCPROW2>()`.
            // - `table_offset` is a multiple of `align_of::<MIB_TCPROW2>()` (checked above).
            // - `count * size_of::<MIB_TCPROW2>() <= byte_len - table_offset`, so all rows are in-bounds.
            // - `self.buf` is initialized and `MIB_TCPROW2` is a plain-old-data C struct.
            unsafe {
                let rows_ptr = (self.buf.as_ptr().cast::<u8>())
                    .add(table_offset)
                    .cast::<MIB_TCPROW2>();
                std::slice::from_raw_parts(rows_ptr, count)
            }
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

        let used_ports: HashSet<u16> = table
            .rows()
            .iter()
            .map(|row| row.dwLocalPort as u16)
            .map(|raw| {
                // Convert from network byte order to host byte order.
                // SAFETY: `raw` is the exact value returned by the API for a port.
                unsafe { ntohs(raw) }
            })
            .collect();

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

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn tcp_table_queries_and_finds_bound_port() {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
            let local_port = listener.local_addr().expect("listener local addr").port();

            let table = TcpTable::new().expect("GetTcpTable2 should succeed on Windows");
            assert!(
                table
                    .rows()
                    .iter()
                    .any(|row| unsafe { ntohs(row.dwLocalPort as u16) } == local_port),
                "expected bound port {local_port} to appear in TcpTable"
            );
        }

        #[test]
        fn tcp_table_rows_handles_empty_oversized_and_truncated_buffers() {
            // Empty buffer
            assert!(TcpTable { buf: Vec::new() }.rows().is_empty());

            // Buffer larger than dwNumEntries (e.g., connections closed between calls)
            let row_words = size_of::<MIB_TCPROW2>() / size_of::<u32>();
            let port_word_offset = 1 + offset_of!(MIB_TCPROW2, dwLocalPort) / size_of::<u32>();
            let mut oversized = vec![0u32; 1 + row_words * 3];
            oversized[0] = 1;
            oversized[port_word_offset] = 0x1234;
            let rows = TcpTable { buf: oversized }.rows().to_vec();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].dwLocalPort, 0x1234);

            // dwNumEntries exceeding buffer capacity is clamped rather than reading OOB
            let mut truncated = vec![0u32; 1 + row_words];
            truncated[0] = 99;
            assert_eq!(TcpTable { buf: truncated }.rows().len(), 1);
        }
    }
}

#[cfg(windows)]
use windows::search_port_in_range;
