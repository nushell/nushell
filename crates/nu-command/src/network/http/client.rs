use crate::{
    formats::value_to_json_value,
    network::{
        http::{
            resolver::{DnsLookupResolver, LookupError},
            timeout_extractor_reader::{
                AllowErrorsReader, TransportErrorTracker, UreqTimeoutExtractorReader,
                is_transport_io_error,
            },
        },
        tls::tls_config,
    },
};
use base64::{
    Engine, alphabet,
    engine::{GeneralPurpose, general_purpose::PAD},
};
use dns_lookup::LookupErrorKind;
use log::error;
use multipart_rs::MultipartWriter;
use nu_engine::{command_prelude::*, eval_ir_call};
use nu_path::expand_path_with;
use nu_protocol::{
    ByteStream, LabeledError, PipelineMetadata, Signals, ir,
    shell_error::{
        generic::GenericError,
        io::IoError,
        network::{DnsError, DnsErrorKind, NetworkError},
    },
};
use serde_json::Value as JsonValue;
use std::{
    collections::HashMap,
    io::{self, Cursor, Read},
    path::{Path, PathBuf},
    str::FromStr,
    sync::mpsc::{self, RecvTimeoutError},
    sync::{Arc, RwLock},
    thread::JoinHandle,
    time::Duration,
};
use ureq::{
    Agent, Body, Error, Proxy, ProxyBuilder, ProxyProtocol, RequestBuilder, ResponseExt, SendBody,
    typestate::{WithBody, WithoutBody},
    unversioned::transport::{ConnectProxyConnector, Connector, SocksConnector},
};

#[cfg(feature = "native-tls")]
use ureq::unversioned::transport::NativeTlsConnector;
#[cfg(feature = "rustls-tls")]
use ureq::unversioned::transport::RustlsConnector;

use crate::network::http::interruptible_tcp::{InterruptibleTcpConnector, make_on_connect};
use crate::network::http::interruptible_unix::{
    InterruptibleUnixSocketConnector, make_on_connect_unix,
};

const HTTP_DOCS: &str = "https://www.nushell.sh/cookbook/http.html";

type Response = http::Response<Body>;

type ContentType = String;

static GLOBAL_CLIENT: RwLock<Option<Arc<Agent>>> = RwLock::new(None);

#[derive(Debug, PartialEq, Eq)]
pub enum BodyType {
    Json,
    Form,
    Multipart,
    Unknown(Option<ContentType>),
}

impl From<Option<ContentType>> for BodyType {
    fn from(content_type: Option<ContentType>) -> Self {
        match content_type {
            Some(it)
                if mime::Mime::from_str(&it)
                    .is_ok_and(|m| m.type_() == mime::APPLICATION && m.subtype() == "json") =>
            {
                BodyType::Json
            }
            Some(it) if it.contains("application/x-www-form-urlencoded") => BodyType::Form,
            Some(it) if it.contains("multipart/form-data") => BodyType::Multipart,
            Some(it) => BodyType::Unknown(Some(it)),
            None => BodyType::Unknown(None),
        }
    }
}

trait GetHeader {
    fn header(&self, key: &str) -> Option<&str>;
}

impl GetHeader for Response {
    fn header(&self, key: &str) -> Option<&str> {
        self.headers().get(key).and_then(|v| {
            v.to_str()
                .map_err(|e| log::error!("Invalid header {e:?}"))
                .ok()
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum RedirectMode {
    Follow,
    Error,
    Manual,
}

impl RedirectMode {
    pub(crate) const MODES: &[&str] = &["follow", "error", "manual"];
}

/// Helper function to add the --unix-socket flag to command signatures.
pub fn add_unix_socket_flag(sig: Signature) -> Signature {
    sig.named(
        "unix-socket",
        SyntaxShape::Filepath,
        "Connect to the specified Unix socket instead of using TCP.",
        Some('U'),
    )
}

/// Expands unix socket path including tilde expansion.
pub fn expand_unix_socket_path(
    unix_socket: Option<Spanned<String>>,
    cwd: impl AsRef<Path>,
) -> Option<PathBuf> {
    unix_socket.map(|s| expand_path_with(s.item, cwd.as_ref(), true))
}

pub fn http_client_pool(
    engine_state: &EngineState,
    stack: &mut Stack,
) -> Result<Arc<Agent>, ShellError> {
    {
        let guard = GLOBAL_CLIENT.read().expect("the lock should be valid");
        if let Some(client) = guard.as_ref() {
            return Ok(Arc::clone(client));
        }
    }
    // Certificate checks stay on; `http pool --insecure` turns them off.
    let arc_agent = Arc::new(http_client(
        false,
        RedirectMode::Follow,
        None,
        engine_state,
        stack,
    )?);
    let mut guard = GLOBAL_CLIENT.write().expect("the lock should be valid");
    *guard = Some(Arc::clone(&arc_agent));
    Ok(arc_agent)
}

pub fn reset_http_client_pool(
    allow_insecure: bool,
    redirect_mode: RedirectMode,
    unix_socket_path: Option<PathBuf>,
    engine_state: &EngineState,
    stack: &mut Stack,
) -> Result<(), ShellError> {
    let client = http_client(
        allow_insecure,
        redirect_mode,
        unix_socket_path,
        engine_state,
        stack,
    )?;
    let mut guard = GLOBAL_CLIENT.write().expect("the lock should be valid");
    *guard = Some(Arc::new(client));
    Ok(())
}

pub fn http_client(
    allow_insecure: bool,
    redirect_mode: RedirectMode,
    unix_socket_path: Option<PathBuf>,
    engine_state: &EngineState,
    stack: &mut Stack,
) -> Result<ureq::Agent, ShellError> {
    let mut config_builder = ureq::config::Config::builder()
        .user_agent("nushell")
        .save_redirect_history(true)
        .http_status_as_error(false)
        .max_redirects_will_error(false);

    if let RedirectMode::Manual | RedirectMode::Error = redirect_mode {
        config_builder = config_builder.max_redirects(0);
    }

    // A Unix socket connection never goes through a proxy.
    if unix_socket_path.is_none()
        && let Some(http_proxy) = retrieve_http_proxy_from_env(engine_state, stack)
        && let Some(proxy) = proxy_builder_from_env(http_proxy, engine_state, stack)?
            .and_then(|builder| builder.build().ok())
    {
        config_builder = config_builder.proxy(Some(proxy));
    };

    config_builder = config_builder.tls_config(tls_config(allow_insecure)?);
    let config = config_builder.build();

    if let Some(socket_path) = unix_socket_path {
        use ureq::unversioned::resolver::DefaultResolver;

        let on_connect = engine_state
            .signal_handlers
            .as_ref()
            .map(make_on_connect_unix);
        let connector = InterruptibleUnixSocketConnector::new(socket_path, on_connect);
        let resolver = DefaultResolver::default();

        return Ok(ureq::Agent::with_parts(config, connector, resolver));
    }

    // Like the DefaultConnector, we chain a SocksConnector, then a ConnextProxyConnector, then
    // some tcp connector and finally some tls connector.
    let connector = ().chain(SocksConnector::default()).chain(ConnectProxyConnector::default());

    let on_connect = engine_state.signal_handlers.as_ref().map(make_on_connect);
    let connector = connector.chain(InterruptibleTcpConnector::new(on_connect));

    #[cfg(feature = "rustls-tls")]
    let connector = connector.chain(RustlsConnector::default());
    #[cfg(feature = "native-tls")]
    let connector = connector.chain(NativeTlsConnector::default());

    let resolver = DnsLookupResolver;
    Ok(ureq::Agent::with_parts(config, connector, resolver))
}

pub fn http_parse_url(
    call: &Call,
    span: Span,
    raw_url: Value,
) -> Result<Spanned<String>, ShellError> {
    let url_span = raw_url.span();
    let mut requested_url = raw_url.coerce_into_string()?;
    if requested_url.starts_with(':') {
        requested_url = format!("http://localhost{requested_url}");
    } else if !requested_url
        .split_once("://")
        .is_some_and(|(scheme, _)| !scheme.contains(['/', '?', '#']))
    {
        requested_url = format!("http://{requested_url}");
    }

    let invalid_url = || ShellError::UnsupportedInput {
        msg: "Incomplete or incorrect URL. Expected a full URL, e.g., https://www.example.com"
            .to_string(),
        input: format!("value: '{requested_url:?}'"),
        msg_span: call.head,
        input_span: span,
    };

    // Validate with `http::Uri`, the same parser ureq uses to send the request.
    // Unlike `url::Url`, it accepts IPv6 zone IDs (e.g. `http://[fe80::13%eth0]`),
    // so nushell and ureq agree on which URLs are valid.
    match requested_url.parse::<http::Uri>() {
        Ok(uri) if authority_is_well_formed(&uri) => {}
        _ => return Err(invalid_url()),
    }

    Ok(requested_url.into_spanned(url_span))
}

/// Check that the authority of a parsed URI is well formed.
///
/// `http::Uri` is lenient: it silently drops trailing garbage after an IPv6
/// literal's closing bracket (e.g. `[fe80::13%eth0]foo`) and non-numeric or
/// out-of-range ports (e.g. `host:abc`, `host:99999`). Accepting those would
/// silently send the request to a different host or port than the user typed,
/// so they are rejected instead.
fn authority_is_well_formed(uri: &http::Uri) -> bool {
    let Some(authority) = uri.authority() else {
        return true;
    };
    // Ignore any userinfo (`user:pass@`).
    let host_port = authority
        .as_str()
        .rsplit_once('@')
        .map_or(authority.as_str(), |(_, host_port)| host_port);
    // Everything after the host must be empty or `:<port>`.
    let rest = if let Some(after_bracket) = host_port.strip_prefix('[') {
        match after_bracket.split_once(']') {
            Some((_, rest)) => rest,
            None => return false,
        }
    } else {
        match host_port.find(':') {
            Some(idx) => &host_port[idx..],
            None => return true,
        }
    };
    if rest.is_empty() {
        return true;
    }
    match rest.strip_prefix(':') {
        None => false,
        // `host:` has an empty port, which `url::Url` accepts.
        Some("") => true,
        Some(port) => port.parse::<u16>().is_ok(),
    }
}

pub fn http_parse_redirect_mode(mode: Option<Spanned<String>>) -> Result<RedirectMode, ShellError> {
    mode.map_or(Ok(RedirectMode::Follow), |v| match &v.item[..] {
        "follow" | "f" => Ok(RedirectMode::Follow),
        "error" | "e" => Ok(RedirectMode::Error),
        "manual" | "m" => Ok(RedirectMode::Manual),
        _ => Err(ShellError::TypeMismatch {
            err_message: "Invalid redirect handling mode".to_string(),
            span: v.span,
        }),
    })
}

pub fn response_to_buffer(
    response: Response,
    engine_state: &EngineState,
    span: Span,
    allow_errors: bool,
) -> (PipelineData, TransportErrorTracker) {
    // Try to get the size of the file to be downloaded.
    // This is helpful to show the progress of the stream.
    let buffer_size = match response.header("content-length") {
        Some(content_length) => {
            let content_length = content_length.parse::<u64>().unwrap_or_default();

            if content_length == 0 {
                None
            } else {
                Some(content_length)
            }
        }
        _ => None,
    };

    // Try to guess whether the response is definitely intended to binary or definitely intended to
    // be UTF-8 text. Otherwise specify `None` and just guess. This doesn't have to be thorough.
    let content_type_lowercase = response.header("content-type").map(|s| s.to_lowercase());
    let response_type = match content_type_lowercase.as_deref() {
        Some("application/octet-stream") => ByteStreamType::Binary,
        Some(h) if h.contains("charset=utf-8") => ByteStreamType::String,
        _ => ByteStreamType::Unknown,
    };

    // Extract response metadata before consuming the body
    let metadata =
        extract_response_metadata(&response, span).with_content_type(content_type_lowercase);

    let tracker = TransportErrorTracker::new();
    let reader = UreqTimeoutExtractorReader {
        r: response.into_body().into_reader(),
    };
    let reader = AllowErrorsReader::with_tracker(reader, allow_errors, tracker.clone());

    let byte_stream = ByteStream::read(reader, span, engine_state.signals().clone(), response_type);

    (
        PipelineData::byte_stream(byte_stream.with_known_size(buffer_size), Some(metadata)),
        tracker,
    )
}

/// Read and discard the response body so the HTTP exchange completes (timeouts, keep-alive).
/// Used when only response headers are shown but the server may still send a body.
/// When `allow_errors` is true, transport-level read errors are swallowed and the
/// function returns Ok(()).
pub(crate) fn discard_response_body(
    response: Response,
    span: Span,
    allow_errors: bool,
) -> Result<(), ShellError> {
    let reader = UreqTimeoutExtractorReader {
        r: response.into_body().into_reader(),
    };
    let mut reader = AllowErrorsReader::new(reader, allow_errors);
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(_) => {}
            Err(e) if allow_errors && is_transport_io_error(&e) => return Ok(()),
            Err(e) => return Err(ShellError::Io(IoError::new(e, span, None))),
        }
    }
}

fn extract_response_metadata(response: &Response, span: Span) -> PipelineMetadata {
    let status = Value::int(response.status().as_u16().into(), span);

    let headers_value = headers_to_nu(&extract_response_headers(response), span)
        .and_then(|data| data.into_value(span))
        .unwrap_or(Value::nothing(span));

    let urls = Value::list(
        response
            .get_redirect_history()
            .into_iter()
            .flatten()
            .map(|v| Value::string(v.to_string(), span))
            .collect(),
        span,
    );

    let http_response = Value::record(
        record! {
            "status" => status,
            "headers" => headers_value,
            "urls" => urls,
        },
        span,
    );

    let mut metadata = PipelineMetadata::default();
    metadata
        .custom
        .insert("http_response".to_string(), http_response);
    metadata
}

pub fn request_add_authorization_header<B>(
    user: Option<String>,
    password: Option<String>,
    mut request: RequestBuilder<B>,
) -> RequestBuilder<B> {
    let base64_engine = GeneralPurpose::new(&alphabet::STANDARD, PAD);

    let login = match (user, password) {
        (Some(user), Some(password)) => {
            let mut enc_str = String::new();
            base64_engine.encode_string(format!("{user}:{password}"), &mut enc_str);
            Some(enc_str)
        }
        (Some(user), _) => {
            let mut enc_str = String::new();
            base64_engine.encode_string(format!("{user}:"), &mut enc_str);
            Some(enc_str)
        }
        (_, Some(password)) => {
            let mut enc_str = String::new();
            base64_engine.encode_string(format!(":{password}"), &mut enc_str);
            Some(enc_str)
        }
        _ => None,
    };

    if let Some(login) = login {
        request = request.header("Authorization", &format!("Basic {login}"));
    }

    request
}

#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub enum ShellErrorOrRequestError {
    ShellError(ShellError),
    RequestError(Spanned<String>, Box<Error>),
}

impl From<ShellError> for ShellErrorOrRequestError {
    fn from(error: ShellError) -> Self {
        ShellErrorOrRequestError::ShellError(error)
    }
}

#[derive(Debug)]
pub enum HttpBody {
    Value(Value),
    ByteStream(ByteStream),
}

impl HttpBody {
    /// Resolve an HTTP request body from an explicit argument (`data` positional or `--data` flag)
    /// or pipeline input, collecting a piped [`PipelineData::ListStream`] into a list [`Value`].
    pub fn from_input(
        explicit: Option<Value>,
        input: PipelineData,
    ) -> Result<(Option<Self>, Option<PipelineMetadata>), ShellError> {
        if let Some(v) = explicit {
            return Ok((Some(Self::Value(v)), None));
        }
        match input {
            PipelineData::Value(v, metadata) => Ok((Some(Self::Value(v)), metadata)),
            PipelineData::ListStream(stream, metadata) => {
                Ok((Some(Self::Value(stream.into_value()?)), metadata))
            }
            PipelineData::ByteStream(byte_stream, metadata) => {
                Ok((Some(Self::ByteStream(byte_stream)), metadata))
            }
            PipelineData::Empty => Ok((None, None)),
        }
    }
}

/// Sends a request without a body, retrying without redirects if the server
/// sends a redirect that ureq cannot follow.
///
/// ureq reports a 3xx response with a missing or malformed `Location` header as
/// an error, discarding the response. Retrying with `max_redirects(0)` returns
/// that response as-is (like `--redirect-mode manual`), instead of failing or
/// swallowing it as a transport error.
pub fn send_request_no_body<F>(
    mut build_request: F,
    request_span: Span,
    span: Span,
    signals: &Signals,
) -> (Result<Response, ShellError>, Headers)
where
    F: FnMut() -> Result<RequestBuilder<WithoutBody>, ShellError>,
{
    let request = match build_request() {
        Ok(request) => request,
        Err(err) => return (Err(err), Headers::new()),
    };
    let headers = extract_request_headers(&request);
    let request_url = request
        .uri_ref()
        .cloned()
        .unwrap_or_default()
        .to_string()
        .into_spanned(request_span);
    let send = |request: RequestBuilder<WithoutBody>| {
        send_cancellable_request(
            request_url.as_str(),
            Box::new(|| request.call()),
            span,
            signals,
        )
    };
    let result = match send(request) {
        Err(ShellErrorOrRequestError::RequestError(url, err))
            if is_unfollowable_redirect_error(&err) =>
        {
            match build_request() {
                Ok(request) => {
                    let request = request.config().max_redirects(0).build();
                    match send(request) {
                        Ok(mut response) if is_rejected_hop(&response, &err) => {
                            response.extensions_mut().insert(UnfollowedRedirect);
                            Ok(response)
                        }
                        // The retry only reaches the first hop. A usable `Location`
                        // there means ureq failed further down the chain, so keep
                        // its error.
                        Ok(_) => Err(ShellErrorOrRequestError::RequestError(url, err)),
                        Err(e) => Err(e),
                    }
                }
                Err(err) => return (Err(err), headers.unwrap_or_default()),
            }
        }
        result => result,
    };
    let result = result.map_err(|e| request_error_to_shell_error(span, e));

    (result, headers.unwrap_or_default())
}

/// Marks a 3xx response that ureq could not follow because of a missing or
/// malformed `Location` header and that was fetched again with redirects disabled.
#[derive(Clone, Copy)]
struct UnfollowedRedirect;

/// Whether `response` is the redirect ureq gave up on: no `Location`, or the
/// malformed one it named.
fn is_rejected_hop(response: &Response, error: &Error) -> bool {
    response
        .headers()
        .get(ureq::http::header::LOCATION)
        .is_none_or(|location| {
            error.to_string().ends_with(&format!(
                "location header is malformed: {}",
                String::from_utf8_lossy(location.as_bytes())
            ))
        })
}

/// Errors raised by ureq when it receives a 3xx response with a missing or
/// malformed `Location` header. `ureq` doesn't re-export `ureq_proto::Error`,
/// so match the display text of the two redirect-specific protocol errors
/// instead of adding a dependency.
fn is_unfollowable_redirect_error(error: &Error) -> bool {
    match error {
        Error::Protocol(err) => {
            let message = err.to_string();
            message == "missing a location header"
                || message.starts_with("location header is malformed:")
        }
        _ => false,
    }
}

// remove once all commands have been migrated
pub fn send_request(
    engine_state: &EngineState,
    request: RequestBuilder<WithBody>,
    request_span: Span,
    body: HttpBody,
    content_type: Option<String>,
    span: Span,
    signals: &Signals,
) -> (Result<Response, ShellError>, Headers) {
    let mut request_headers = Headers::new();
    let request_url = request
        .uri_ref()
        .cloned()
        .unwrap_or_default()
        .to_string()
        .into_spanned(request_span);
    // hard code serialize_types to false because closures probably shouldn't be
    // deserialized for send_request but it's required by send_json_request
    let serialize_types = false;
    let response = match body {
        HttpBody::ByteStream(byte_stream) => {
            let req = if let Some(content_type) = content_type {
                request.header("Content-Type", &content_type)
            } else {
                request
            };
            if let Some(h) = extract_request_headers(&req) {
                request_headers = h;
            }
            send_cancellable_request_bytes(request_url.as_str(), req, byte_stream, span, signals)
        }
        HttpBody::Value(body) => {
            let body_type = BodyType::from(content_type);

            // We should set the content_type if there is one available
            // when the content type is unknown
            let req = if let BodyType::Unknown(Some(content_type)) = &body_type {
                request.header("Content-Type", content_type)
            } else {
                request
            };

            if let Some(h) = extract_request_headers(&req) {
                request_headers = h;
            }

            match body_type {
                BodyType::Json => send_json_request(
                    engine_state,
                    request_url.as_str(),
                    body,
                    req,
                    span,
                    signals,
                    serialize_types,
                ),
                BodyType::Form => send_form_request(request_url.as_str(), body, req, span, signals),
                BodyType::Multipart => {
                    send_multipart_request(request_url.as_str(), body, req, span, signals)
                }
                BodyType::Unknown(_) => {
                    send_default_request(request_url.as_str(), body, req, span, signals)
                }
            }
        }
    };

    let response = response.map_err(|e| request_error_to_shell_error(span, e));

    (response, request_headers)
}

fn send_json_request(
    engine_state: &EngineState,
    request_url: Spanned<&str>,
    body: Value,
    req: RequestBuilder<WithBody>,
    span: Span,
    signals: &Signals,
    serialize_types: bool,
) -> Result<Response, ShellErrorOrRequestError> {
    match body {
        Value::Int { .. } | Value::Float { .. } | Value::List { .. } | Value::Record { .. } => {
            let data = value_to_json_value(engine_state, body, span, serialize_types)?;
            send_cancellable_request(request_url, Box::new(|| req.send_json(data)), span, signals)
        }
        // If the body type is string, assume it is string json content.
        // If parsing fails, just send the raw string
        Value::String { val: s, .. } => {
            if let Ok(jvalue) = serde_json::from_str::<JsonValue>(&s) {
                send_cancellable_request(
                    request_url,
                    Box::new(|| req.send_json(jvalue)),
                    span,
                    signals,
                )
            } else {
                let data = serde_json::from_str(&s).unwrap_or_else(|_| nu_json::Value::String(s));
                send_cancellable_request(
                    request_url,
                    Box::new(|| req.send_json(data)),
                    span,
                    signals,
                )
            }
        }
        _ => Err(ShellErrorOrRequestError::ShellError(
            ShellError::TypeMismatch {
                err_message: format!(
                    "Accepted types: [int, float, list, string, record]. Check: {HTTP_DOCS}"
                ),
                span: body.span(),
            },
        )),
    }
}

fn send_form_request(
    request_url: Spanned<&str>,
    body: Value,
    req: RequestBuilder<WithBody>,
    span: Span,
    signals: &Signals,
) -> Result<Response, ShellErrorOrRequestError> {
    let build_request_fn = |data: Vec<(String, String)>| {
        // coerce `data` into a shape that send_form() is happy with
        let data = data
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect::<Vec<(&str, &str)>>();
        req.send_form(data)
    };

    match body {
        Value::List { ref vals, .. } => {
            if vals.len() % 2 != 0 {
                return Err(ShellErrorOrRequestError::ShellError(ShellError::IncorrectValue {
                    msg: "Body type 'list' for form requests requires paired values. E.g.: [foo, 10]".into(),
                    val_span: body.span(),
                    call_span: span,
                }));
            }

            let data = vals
                .chunks(2)
                .map(|it| Ok((it[0].coerce_string()?, it[1].coerce_string()?)))
                .collect::<Result<Vec<(String, String)>, ShellErrorOrRequestError>>()?;

            let request_fn = Box::new(|| build_request_fn(data));
            send_cancellable_request(request_url, request_fn, span, signals)
        }
        Value::Record { val, .. } => {
            let mut data: Vec<(String, String)> = Vec::with_capacity(val.len());

            for (col, val) in val.into_owned() {
                data.push((col, val.coerce_into_string()?))
            }

            let request_fn = Box::new(|| build_request_fn(data));
            send_cancellable_request(request_url, request_fn, span, signals)
        }
        _ => Err(ShellErrorOrRequestError::ShellError(
            ShellError::TypeMismatch {
                err_message: format!("Accepted types: [list, record]. Check: {HTTP_DOCS}"),
                span: body.span(),
            },
        )),
    }
}

/// Serializes a record into a `multipart/form-data` boundary and raw request body.
fn build_multipart_body(
    record: Record,
    span: Span,
) -> Result<(String, Vec<u8>), ShellErrorOrRequestError> {
    let mut builder = MultipartWriter::new();

    let err = |e: std::io::Error| {
        ShellErrorOrRequestError::ShellError(IoError::new(e, span, None).into())
    };

    // Match WHATWG multipart form encoding for quoted parameters and leave '%' intact.
    let escape = |name: &str| {
        name.replace('"', "%22")
            .replace('\r', "%0D")
            .replace('\n', "%0A")
    };
    for (col, val) in record {
        let disposition = format!(r#"Content-Disposition: form-data; name="{}""#, escape(&col));
        let mut filename = col.as_str();
        let mut content_type = "application/octet-stream";
        let data = match &val {
            Value::Binary { val, .. } => val.as_slice(),
            Value::Record { val: part, .. } => {
                if let Some(key) = part
                    .columns()
                    .find(|k| !matches!(k.as_str(), "data" | "filename" | "content_type"))
                {
                    return Err(ShellError::IncorrectValue {
                        msg: format!(
                            "Unknown key '{key}' in a multipart file record. Expected 'data', 'filename' or 'content_type'."
                        ),
                        val_span: val.span(),
                        call_span: span,
                    }
                    .into());
                }
                if let Some(name) = part.get("filename") {
                    filename = name.as_str()?;
                }
                if let Some(mime) = part.get("content_type") {
                    content_type = mime.as_str()?;
                    if http::HeaderValue::from_str(content_type).is_err() {
                        return Err(ShellError::IncorrectValue {
                            msg: "The multipart 'content_type' must be a valid HTTP header value."
                                .into(),
                            val_span: mime.span(),
                            call_span: span,
                        }
                        .into());
                    }
                }
                part.get("data")
                    .ok_or_else(|| ShellError::IncorrectValue {
                        msg: "A multipart file record requires a 'data' field.".into(),
                        val_span: val.span(),
                        call_span: span,
                    })?
                    .coerce_binary()?
            }
            _ => {
                builder
                    .add(val.coerce_into_string()?.as_bytes(), &disposition)
                    .map_err(err)?;
                continue;
            }
        };
        let headers = [
            format!("Content-Type: {content_type}"),
            "Content-Transfer-Encoding: binary".to_string(),
            format!(r#"{disposition}; filename="{}""#, escape(filename)),
            format!("Content-Length: {}", data.len()),
        ];
        builder
            .add(&mut Cursor::new(data), &headers.join("\r\n"))
            .map_err(err)?;
    }
    builder.finish().map_err(err)?;

    Ok((builder.boundary, builder.data))
}

fn send_multipart_request(
    request_url: Spanned<&str>,
    body: Value,
    req: RequestBuilder<WithBody>,
    span: Span,
    signals: &Signals,
) -> Result<Response, ShellErrorOrRequestError> {
    let request_fn = match body {
        Value::Record { val, .. } => {
            let (boundary, data) = build_multipart_body(val.into_owned(), span)?;
            let content_type = format!("multipart/form-data; boundary={boundary}");

            move || req.header("Content-Type", &content_type).send(&data)
        }
        _ => {
            return Err(ShellErrorOrRequestError::ShellError(
                ShellError::TypeMismatch {
                    err_message: format!("Accepted types: [record]. Check: {HTTP_DOCS}"),
                    span: body.span(),
                },
            ));
        }
    };
    send_cancellable_request(request_url, Box::new(request_fn), span, signals)
}

fn send_default_request(
    request_url: Spanned<&str>,
    body: Value,
    req: RequestBuilder<WithBody>,
    span: Span,
    signals: &Signals,
) -> Result<Response, ShellErrorOrRequestError> {
    match body {
        Value::Binary { val, .. } => send_cancellable_request(
            request_url,
            Box::new(move || req.send(val.as_slice())),
            span,
            signals,
        ),
        Value::String { val, .. } => {
            send_cancellable_request(request_url, Box::new(move || req.send(&val)), span, signals)
        }
        _ => Err(ShellErrorOrRequestError::ShellError(
            ShellError::TypeMismatch {
                err_message: format!("Accepted types: [binary, string]. Check: {HTTP_DOCS}"),
                span: body.span(),
            },
        )),
    }
}

// Helper method used to make blocking HTTP request calls cancellable with ctrl+c
// ureq functions can block for a long time (default 30s?) while attempting to make an HTTP connection
fn send_cancellable_request(
    request_url: Spanned<&str>,
    request_fn: Box<dyn FnOnce() -> Result<Response, Error> + Sync + Send>,
    span: Span,
    signals: &Signals,
) -> Result<Response, ShellErrorOrRequestError> {
    signals.check(&span)?;

    let (tx, rx) = mpsc::channel::<Result<Response, Error>>();

    // Make the blocking request on a background thread...
    let requester = std::thread::Builder::new()
        .name("HTTP requester".to_string())
        .spawn(move || {
            let ret = request_fn();
            let _ = tx.send(ret); // may fail if the user has cancelled the operation
        })
        .map_err(|err| {
            IoError::new_with_additional_context(err, span, None, "Could not spawn HTTP requester")
        })
        .map_err(ShellError::from)?;

    // ...and poll the channel for responses
    loop {
        signals.check(&span)?;

        // 100ms wait time chosen arbitrarily
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(result) => {
                return result.map_err(|e| {
                    ShellErrorOrRequestError::RequestError(request_url.to_owned(), Box::new(e))
                });
            }
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                return Err(requester_disconnected(requester, span).into());
            }
        }
    }
}

// Helper method used to make blocking HTTP request calls cancellable with ctrl+c
// ureq functions can block for a long time (default 30s?) while attempting to make an HTTP connection
fn send_cancellable_request_bytes(
    request_url: Spanned<&str>,
    request: ureq::RequestBuilder<WithBody>,
    byte_stream: ByteStream,
    span: Span,
    signals: &Signals,
) -> Result<Response, ShellErrorOrRequestError> {
    let (tx, rx) = mpsc::channel::<Result<Response, ShellErrorOrRequestError>>();
    let request_url = request_url.to_owned();

    // Make the blocking request on a background thread...
    // This could use scoped threads.
    let requester = std::thread::Builder::new()
        .name("HTTP requester".to_string())
        .spawn(move || {
            let ret = byte_stream
                .reader()
                .ok_or_else(|| {
                    ShellErrorOrRequestError::ShellError(ShellError::Generic(
                        GenericError::new_internal("Could not read byte stream", ""),
                    ))
                })
                .and_then(|reader| {
                    request
                        .send(SendBody::from_owned_reader(reader))
                        .map_err(|e| {
                            ShellErrorOrRequestError::RequestError(request_url, Box::new(e))
                        })
                });

            // may fail if the user has cancelled the operation
            let _ = tx.send(ret);
        })
        .map_err(|err| {
            IoError::new_with_additional_context(err, span, None, "Could not spawn HTTP requester")
        })
        .map_err(ShellError::from)?;

    // ...and poll the channel for responses
    loop {
        signals.check(&span)?;

        // 100ms wait time chosen arbitrarily
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(result) => return result,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                return Err(requester_disconnected(requester, span).into());
            }
        }
    }
}

/// Builds the error for an HTTP requester thread that hung up without sending a response.
///
/// The requester always sends its result before exiting, so a closed channel means it
/// panicked, e.g. inside the HTTP library. Report that as an error rather than panicking
/// the calling thread, which may be a `par-each` worker (#13535).
fn requester_disconnected(requester: JoinHandle<()>, span: Span) -> ShellError {
    let msg = match requester.join() {
        Ok(()) => "the HTTP requester thread exited without a response".to_string(),
        Err(payload) => {
            let reason = payload
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic payload".into());
            format!("the HTTP requester thread panicked: {reason}")
        }
    };
    ShellError::Generic(
        GenericError::new("HTTP request failed", msg, span)
            .with_help("This is a bug in Nushell, please report it."),
    )
}

pub fn request_set_timeout<B>(
    timeout: Option<Value>,
    mut request: RequestBuilder<B>,
) -> Result<RequestBuilder<B>, ShellError> {
    if let Some(timeout) = timeout {
        let val = timeout.as_duration()?;
        if val.is_negative() || val < 1 {
            return Err(ShellError::TypeMismatch {
                err_message: "Timeout value must be an int and larger than 0".to_string(),
                span: timeout.span(),
            });
        }

        request = request
            .config()
            .timeout_global(Some(Duration::from_nanos(val as u64)))
            .build()
    }

    Ok(request)
}

pub fn request_add_custom_headers<B>(
    headers: Option<Value>,
    mut request: RequestBuilder<B>,
) -> Result<RequestBuilder<B>, ShellError> {
    if let Some(headers) = headers {
        let mut custom_headers: Vec<(String, Value)> = Vec::new();

        match &headers {
            Value::Record { val, .. } => {
                for (k, v) in &**val {
                    custom_headers.push((k.to_string(), v.clone()));
                }
            }

            Value::List { vals: table, .. } => {
                if table.len() == 1 {
                    // single row([key1 key2]; [val1 val2])
                    match &table[0] {
                        Value::Record { val, .. } => {
                            for (k, v) in &**val {
                                custom_headers.push((k.to_string(), v.clone()));
                            }
                        }

                        x => {
                            return Err(ShellError::CantConvert {
                                to_type: "string list or single row".into(),
                                from_type: x.get_type().to_string(),
                                span: headers.span(),
                                help: None,
                            });
                        }
                    }
                } else {
                    // primitive values ([key1 val1 key2 val2])
                    let (pairs, rest) = table.as_chunks();
                    for [key, val] in pairs {
                        custom_headers.push((key.coerce_string()?, val.clone()));
                    }
                    if !rest.is_empty() {
                        return Err(ShellError::Generic(GenericError::new(
                            "Header list requires paired values",
                            "odd number of values; e.g. [foo, 10]",
                            headers.span(),
                        )));
                    }
                }
            }

            x => {
                return Err(ShellError::CantConvert {
                    to_type: "string list or single row".into(),
                    from_type: x.get_type().to_string(),
                    span: headers.span(),
                    help: None,
                });
            }
        };

        for (k, v) in custom_headers {
            if v.is_nothing() {
                continue;
            }
            let s = v.coerce_into_string()?;
            // ureq refuses a request with two Host or Content-Length headers,
            // so for those the last value given replaces the earlier one.
            if (k.eq_ignore_ascii_case("host") || k.eq_ignore_ascii_case("content-length"))
                && let Some(headers) = request.headers_mut()
            {
                headers.remove(k.as_str());
            }
            request = request.header(&k, &s);
        }
    }

    Ok(request)
}

/// Set the `Host` header for a request whose URL contains an IPv6 zone ID.
///
/// ureq derives the `Host` header from the URI authority, which includes the
/// zone ID (e.g. `[fe80::13%eth0]`). The zone ID is only meaningful on the
/// client machine, so sending it would make strict servers reject the request.
/// curl strips it, and so do we. A `Host` header set by the user is left alone.
pub fn request_set_host_header<B>(
    requested_url: &str,
    request: RequestBuilder<B>,
) -> RequestBuilder<B> {
    // Respect a `Host` header the user set explicitly.
    if request
        .headers_ref()
        .is_some_and(|headers| headers.contains_key("host"))
    {
        return request;
    }
    let Ok(uri) = requested_url.parse::<http::Uri>() else {
        return request;
    };
    let Some(authority) = uri.authority() else {
        return request;
    };
    let host = authority.host();
    if !host.contains('%') {
        return request;
    }
    let host = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host);
    let host = match host.split_once('%') {
        Some((addr, _)) => addr,
        None => host,
    };
    // Match ureq: omit the port when it is the scheme's default.
    let default_port = match uri.scheme_str() {
        Some("https") => Some(443),
        Some("http") => Some(80),
        _ => None,
    };
    let value = match authority.port() {
        Some(port) if Some(port.as_u16()) != default_port => format!("[{host}]:{port}"),
        _ => format!("[{host}]"),
    };
    request.header("Host", &value)
}

/// Returns true for `application/json` and `application/*+json`, ignoring case and parameters.
fn is_json_content_type(content_type: &str) -> bool {
    mime::Mime::from_str(content_type).is_ok_and(|m| {
        m.type_() == mime::APPLICATION
            && (m.subtype() == "json" || m.suffix().is_some_and(|s| s == "json"))
    })
}

/// Returns true when a `from <ext>` command exists for the given extension.
fn converter_exists(engine_state: &EngineState, ext: &str) -> bool {
    engine_state
        .find_decl(format!("from {ext}").as_bytes(), &[])
        .is_some()
}

fn handle_status_error(span: Span, requested_url: &str, response: &mut Response) -> ShellError {
    let reason = response.status().canonical_reason().unwrap_or("");
    let msg = if response
        .header("content-type")
        .is_some_and(is_json_content_type)
    {
        // We use a json response as a heuristic to mean the body will contain a relevant error message.
        // This can be widened if the assumption is wrong.
        match response.body_mut().read_to_string() {
            Ok(body) if body.trim().is_empty() => reason.to_string(),
            Ok(body) => body,
            Err(_) => "Cannot read body".to_string(),
        }
    } else {
        reason.to_string()
    };
    ShellError::HttpError {
        code: response.status().as_u16(),
        reason,
        url: requested_url.to_string(),
        msg,
        span,
    }
}

fn handle_response_error(
    span: Span,
    requested_url: Spanned<&str>,
    response_err: Error,
) -> ShellError {
    match response_err {
        // TODO: move errors here into ShellError::Network instead
        Error::ConnectionFailed => ShellError::NetworkFailure {
            msg: format!(
                "Cannot make request to {requested_url}, there was an error establishing a connection.",
            ),
            span,
        },
        Error::Timeout(..) => ShellError::Io(IoError::new(
            ErrorKind::from_std(std::io::ErrorKind::TimedOut),
            span,
            None,
        )),
        Error::Io(error) => ShellError::Io(IoError::new(error, span, None)),
        Error::Other(error) => match error.downcast::<LookupError>() {
            // TODO: use better span here
            Ok(error) => lookup_error_to_shell_error(*error, span, requested_url),
            Err(error) => ShellError::Network(NetworkError::Generic {
                msg: error.to_string(),
                span,
            }),
        },
        e => ShellError::NetworkFailure {
            msg: e.to_string(),
            span,
        },
    }
}

fn lookup_error_to_shell_error(error: LookupError, span: Span, query: Spanned<&str>) -> ShellError {
    let dns_error = |kind| {
        ShellError::from(DnsError {
            kind,
            span,
            query: query.to_owned(),
        })
    };

    let generic_error = |msg: &str| {
        ShellError::Network(NetworkError::Generic {
            msg: msg.into(),
            span,
        })
    };

    match error.0.kind() {
        LookupErrorKind::Again => dns_error(DnsErrorKind::Again),
        LookupErrorKind::NoName => dns_error(DnsErrorKind::NoName),
        LookupErrorKind::NoData => dns_error(DnsErrorKind::NoData),
        LookupErrorKind::Fail => dns_error(DnsErrorKind::Fail),
        LookupErrorKind::Badflags => generic_error("Invalid flags for DNS lookup"),
        LookupErrorKind::Family => generic_error("Address family not supported for DNS lookup"),
        LookupErrorKind::Socktype => generic_error("Socket type not supported for DNS lookup"),
        LookupErrorKind::Service => generic_error("Service not supported for this socket type"),
        LookupErrorKind::Memory => unimplemented!(), // We don't handle out of memory gracefully anywhere else.
        LookupErrorKind::System | LookupErrorKind::Unknown | LookupErrorKind::IO => {
            IoError::new(io::Error::from(error.0), span, Some(query.item.into())).into()
        }
    }
}

pub struct RequestFlags {
    pub allow_errors: bool,
    pub raw: bool,
    pub full: bool,
}

fn transform_response_using_content_type(
    engine_state: &EngineState,
    stack: &mut Stack,
    span: Span,
    requested_url: &str,
    flags: &RequestFlags,
    resp: Response,
    content_type: &str,
) -> Result<(PipelineData, TransportErrorTracker), ShellError> {
    let content_type = mime::Mime::from_str(content_type)
        // there are invalid content types in the wild, so we try to recover
        // Example: `Content-Type: "text/plain"; charset="utf8"` (note the quotes)
        .or_else(|_| mime::Mime::from_str(&content_type.replace('"', "")))
        .or_else(|_| mime::Mime::from_str("text/plain"))
        .expect("Failed to parse content type, and failed to default to text/plain");

    let ext = match (content_type.type_(), content_type.subtype()) {
        // Use `http::Uri` (the parser ureq uses) so that URLs `url::Url` cannot
        // parse, such as IPv6 zone IDs, still resolve to the right extension.
        (mime::TEXT, mime::PLAIN) => requested_url
            .parse::<http::Uri>()
            .map_err(|err| {
                LabeledError::new(err.to_string())
                    .with_help("cannot parse")
                    .with_label(format!("Cannot parse URL: {requested_url}"), span)
            })?
            .path()
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .and_then(|name| {
                PathBuf::from(name)
                    .extension()
                    .map(|name| name.to_string_lossy().to_string())
            }),
        _ => {
            let subtype = content_type.subtype().as_str();
            let subtype = subtype.strip_prefix("x-").unwrap_or(subtype).to_string();
            if converter_exists(engine_state, &subtype) {
                Some(subtype)
            } else {
                // The subtype is not a nushell file extension (`text/tab-separated-values`,
                // `text/markdown`, vendor spreadsheet types). Map the full MIME type back
                // to its file extensions, as `open` maps them forward, and take the first
                // one that has a `from <ext>` command (#19662). A `*` is only valid in
                // `Accept`: `get_extensions` would read it as "every extension" and run a
                // converter the body does not match, so leave those alone (#19664).
                content_type
                    .essence_str()
                    .split_once('/')
                    .filter(|(type_, subtype)| *type_ != "*" && *subtype != "*")
                    .and_then(|(type_, subtype)| mime_guess::get_extensions(type_, subtype))
                    .and_then(|extensions| {
                        extensions
                            .iter()
                            .map(|&ext| ext.to_string())
                            .find(|ext| converter_exists(engine_state, ext))
                    })
                    // A `+json` suffix (RFC 6839) names the format when the full subtype
                    // does not. `+xml` is deliberately not mapped: `from xml` rejects
                    // documents with a DTD, so SVG and XHTML downloads would error
                    // instead of returning the body. `stream+json` is newline-delimited
                    // JSON, which `from json` rejects, so it keeps returning the stream.
                    .or_else(|| {
                        content_type
                            .suffix()
                            .filter(|suffix| {
                                suffix.as_str() == "json" && content_type.subtype() != "stream"
                            })
                            .map(|suffix| suffix.as_str().to_string())
                    })
            }
        }
    };

    let (output, tracker) = response_to_buffer(resp, engine_state, span, flags.allow_errors);
    // If --raw is set, return the raw stream.
    if flags.raw {
        return Ok((output, tracker));
    }
    let needs_converter = ext
        .as_deref()
        .is_some_and(|ext| converter_exists(engine_state, ext));
    // A `charset=utf-8` response is typed as a string, but a converter picked by the
    // URL's extension, like `from xlsx`, may want binary. Hand it the bytes untyped,
    // as `open` does. Do this once so it covers both the `-e` and non-`-e` paths.
    let output = if needs_converter {
        match output {
            PipelineData::ByteStream(stream, metadata) => {
                PipelineData::byte_stream(stream.with_type(ByteStreamType::Unknown), metadata)
            }
            other => other,
        }
    } else {
        output
    };
    // If --allow-errors is set and there's a converter, collect the stream first
    // so we can fall back to the raw body if the converter fails on partial data.
    if flags.allow_errors && needs_converter {
        // Collect the stream into a Value first.
        let metadata = output.metadata_ref().cloned();
        let value = output.into_value(span)?;
        // Try the converter on the collected value.
        if let Some(ext) = ext {
            match engine_state.find_decl(format!("from {ext}").as_bytes(), &[]) {
                Some(converter_id) => {
                    let decl = engine_state.get_decl(converter_id);
                    if let Some(alias) = decl.as_alias() {
                        return Err(crate::formats::alias_converter_error(
                            engine_state,
                            alias,
                            "http",
                            "convert the response",
                            &format!("http ... --raw {requested_url} | {{}}"),
                            span,
                        ));
                    }
                    // Run converter on the collected value (as PipelineData),
                    // handing it the response metadata so converters like `from
                    // json` can clear `content_type` on purpose. Return the
                    // converter's result as-is: re-attaching the response
                    // metadata here would put the cleared `content_type` back.
                    let pd = value
                        .clone()
                        .into_pipeline_data_with_metadata(metadata.clone());
                    let ir_call = ir::Call::build(converter_id, span);
                    match eval_ir_call(engine_state, stack, ir_call, pd) {
                        Ok(result) => Ok((result, tracker)),
                        Err(_) if tracker.has_error() => {
                            // Transport error occurred during read; return raw body.
                            Ok((value.into_pipeline_data_with_metadata(metadata), tracker))
                        }
                        Err(err) => Err(err),
                    }
                }
                None => Ok((value.into_pipeline_data_with_metadata(metadata), tracker)),
            }
        } else {
            Ok((value.into_pipeline_data_with_metadata(metadata), tracker))
        }
    } else if let Some(ext) = ext {
        match engine_state.find_decl(format!("from {ext}").as_bytes(), &[]) {
            Some(converter_id) => {
                let decl = engine_state.get_decl(converter_id);
                if let Some(alias) = decl.as_alias() {
                    return Err(crate::formats::alias_converter_error(
                        engine_state,
                        alias,
                        "http",
                        "convert the response",
                        &format!("http ... --raw {requested_url} | {{}}"),
                        span,
                    ));
                }
                let call = ir::Call::build(converter_id, span);
                eval_ir_call(engine_state, stack, call, output).map(|pd| (pd, tracker))
            }
            None => Ok((output, tracker)),
        }
    } else {
        Ok((output, tracker))
    }
}

pub fn check_response_redirection(
    redirect_mode: RedirectMode,
    span: Span,
    resp: &Response,
) -> Result<(), ShellError> {
    if RedirectMode::Error == redirect_mode && (300..400).contains(&resp.status().as_u16()) {
        return Err(ShellError::NetworkFailure {
            msg: format!(
                "Redirect encountered when redirect handling mode was 'error' ({})",
                resp.status()
            ),
            span,
        });
    }

    Ok(())
}

/// Converts the outcome of sending a request into a [`Response`], honoring
/// `--allow-errors` for transport-level failures.
///
/// The `allow_errors` branch is otherwise only consulted in
/// [`handle_response_status`], which runs after a response was received. A
/// transport-level failure (timeout, DNS error, refused connection, …)
/// therefore raised before that check, making `--allow-errors` useless for
/// them. With `allow_errors` such a failure is swallowed and `None` is
/// returned, so callers can emit an empty value instead of an error.
///
/// Only transport errors (I/O, network, DNS) are swallowed. Other errors
/// (e.g., type mismatches in the request body) are propagated.
pub(crate) fn handle_transport_error(
    result: Result<Response, ShellError>,
    allow_errors: bool,
) -> Result<Option<Response>, ShellError> {
    match result {
        Ok(response) => Ok(Some(response)),
        Err(ShellError::Io(_) | ShellError::Network(_) | ShellError::NetworkFailure { .. })
            if allow_errors =>
        {
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

/// Builds the pipeline data returned when a transport-level failure is swallowed
/// under `--allow-errors`. With `--full` this is a record carrying `status: null`
/// and an `error` field; otherwise `nothing`.
pub(crate) fn transport_error_response(full: bool, span: Span) -> PipelineData {
    if full {
        Value::record(
            record! {
                "status" => Value::nothing(span),
                "error" => Value::string(
                    "transport error (timeout, DNS failure, connection refused, etc.)",
                    span,
                ),
                "body" => Value::nothing(span),
                "headers" => Value::record(
                    record! {
                        "request" => Value::nothing(span),
                        "response" => Value::nothing(span),
                    },
                    span,
                ),
                "urls" => Value::list(vec![], span),
            },
            span,
        )
        .into_pipeline_data()
    } else {
        Value::nothing(span).into_pipeline_data()
    }
}

/// Reads a response body [`PipelineData`] into a [`Value`], honoring `--allow-errors`.
///
/// Transport-level failures (e.g. timeouts) can also surface while the response
/// body is read, after the headers were received. With `allow_errors` such a
/// failure becomes [`Value::nothing`] instead of an error.
///
/// Only transport errors (I/O, network, DNS) are swallowed. Other errors
/// (e.g., non-UTF-8 bodies) are propagated.
pub(crate) fn read_body_allow_errors(
    body: PipelineData,
    span: Span,
    allow_errors: bool,
    tracker: TransportErrorTracker,
) -> Result<(PipelineData, TransportErrorTracker), ShellError> {
    let metadata = body.metadata_ref().cloned();
    let value = match body.into_value(span) {
        Ok(value) => value,
        Err(ShellError::Io(_) | ShellError::Network(_) | ShellError::NetworkFailure { .. })
            if allow_errors =>
        {
            Value::nothing(span)
        }
        Err(err) => return Err(err),
    };
    // If a transport error occurred and the body is empty, return nothing.
    // This handles the case where a timeout happens before any body data is received.
    if allow_errors && tracker.has_error() && is_empty_body(&value) {
        Ok((
            Value::nothing(span).into_pipeline_data_with_metadata(metadata),
            tracker,
        ))
    } else {
        Ok((value.into_pipeline_data_with_metadata(metadata), tracker))
    }
}

/// Returns true if the value represents an empty body (empty string or empty binary).
fn is_empty_body(value: &Value) -> bool {
    match value {
        Value::String { val, .. } => val.is_empty(),
        Value::Binary { val, .. } => val.is_empty(),
        _ => false,
    }
}

pub(crate) fn handle_response_status(
    resp: &mut Response,
    redirect_mode: RedirectMode,
    requested_url: &str,
    span: Span,
    allow_errors: bool,
) -> Result<(), ShellError> {
    let manual_redirect = redirect_mode == RedirectMode::Manual;
    let unfollowed_redirect = resp.extensions().get::<UnfollowedRedirect>().is_some();

    let is_success = resp.status().is_success()
        || allow_errors
        || (resp.status().is_redirection() && (manual_redirect || unfollowed_redirect));
    if is_success {
        Ok(())
    } else {
        Err(handle_status_error(span, requested_url, resp))
    }
}

pub(crate) struct RequestMetadata<'a> {
    pub requested_url: &'a str,
    pub span: Span,
    pub headers: Headers,
    pub redirect_mode: RedirectMode,
    pub flags: RequestFlags,
}

pub(crate) fn request_handle_response(
    engine_state: &EngineState,
    stack: &mut Stack,
    RequestMetadata {
        requested_url,
        span,
        headers,
        redirect_mode,
        flags,
    }: RequestMetadata,
    mut resp: Response,
) -> Result<PipelineData, ShellError> {
    // #response_to_buffer moves "resp" making it impossible to read headers later.
    // Wrapping it into a closure to call when needed
    let mut consume_response_body = |response: Response| {
        let content_type = response.header("content-type").map(|s| s.to_owned());

        match content_type {
            Some(content_type) => transform_response_using_content_type(
                engine_state,
                stack,
                span,
                requested_url,
                &flags,
                response,
                &content_type,
            ),
            None => Ok(response_to_buffer(
                response,
                engine_state,
                span,
                flags.allow_errors,
            )),
        }
    };
    handle_response_status(
        &mut resp,
        redirect_mode,
        requested_url,
        span,
        flags.allow_errors,
    )?;

    if flags.full {
        let response_status = resp.status();

        let request_headers_value = headers_to_nu(&headers, span)
            .and_then(|data| data.into_value(span))
            .unwrap_or(Value::nothing(span));

        let response_headers_value = headers_to_nu(&extract_response_headers(&resp), span)
            .and_then(|data| data.into_value(span))
            .unwrap_or(Value::nothing(span));

        let headers = record! {
            "request" => request_headers_value,
            "response" => response_headers_value,
        };
        let urls = Value::list(
            resp.get_redirect_history()
                .into_iter()
                .flatten()
                .map(|v| Value::string(v.to_string(), span))
                .collect(),
            span,
        );
        let (body_pd, tracker) = consume_response_body(resp)?;
        let (body_pd, tracker) =
            read_body_allow_errors(body_pd, span, flags.allow_errors, tracker)?;
        let body = body_pd.into_value(span)?;

        // Build the usual 4-field full record (urls, headers, body, status).
        // The `error` field is only attached when a transport error actually
        // occurred during the body read, so a successful --full call keeps the
        // previous 4-field shape instead of gaining an `error: null` field.
        let mut full_response = record! {
            "urls" => urls,
            "headers" => Value::record(headers, span),
            "body" => body,
            "status" => Value::int(response_status.as_u16().into(), span),
        };

        if flags.allow_errors && tracker.has_error() {
            full_response.insert(
                "error".to_string(),
                Value::string(
                    "transport error (timeout, DNS failure, connection refused, etc.)",
                    span,
                ),
            );
        }

        Ok(Value::record(full_response, span).into_pipeline_data())
    } else {
        // For --allow-errors, eagerly read the body to convert transport errors
        // to "nothing" (matching the original behavior). For other cases, return
        // the stream directly.
        if flags.allow_errors {
            let (body_pd, tracker) = consume_response_body(resp)?;
            let (body_pd, _tracker) =
                read_body_allow_errors(body_pd, span, flags.allow_errors, tracker)?;
            Ok(body_pd)
        } else {
            // Return the body as a stream.
            let (pd, _tracker) = consume_response_body(resp)?;
            Ok(pd)
        }
    }
}

type Headers = HashMap<String, Vec<String>>;

fn extract_request_headers<B>(request: &RequestBuilder<B>) -> Option<Headers> {
    let headers = request.headers_ref()?;
    let headers_str = headers
        .keys()
        .map(|name| {
            (
                name.to_string().clone(),
                headers
                    .get_all(name)
                    .iter()
                    .filter_map(|v| {
                        v.to_str()
                            .map_err(|e| {
                                error!("Invalid header {name:?}: {e:?}");
                            })
                            .ok()
                            .map(|s| s.to_string())
                    })
                    .collect(),
            )
        })
        .collect();
    Some(headers_str)
}

pub(crate) fn extract_response_headers(response: &Response) -> Headers {
    let header_map = response.headers();
    header_map
        .keys()
        .map(|name| {
            (
                name.to_string().clone(),
                header_map
                    .get_all(name)
                    .iter()
                    .filter_map(|v| {
                        v.to_str()
                            .map_err(|e| {
                                error!("Invalid header {name:?}: {e:?}");
                            })
                            .ok()
                            .map(|s| s.to_string())
                    })
                    .collect(),
            )
        })
        .collect()
}

pub(crate) fn headers_to_nu(headers: &Headers, span: Span) -> Result<PipelineData, ShellError> {
    let mut vals = Vec::with_capacity(headers.len());

    for (name, values) in headers {
        let is_duplicate = vals.iter().any(|val| {
            if let Value::Record { val, .. } = val
                && let Some((
                    _col,
                    Value::String {
                        val: header_name, ..
                    },
                )) = val.get_index(0)
            {
                return name == header_name;
            }
            false
        });
        if !is_duplicate {
            // A single header can hold multiple values
            // This interface is why we needed to check if we've already parsed this header name.
            for str_value in values {
                let record = record! {
                    "name" => Value::string(name, span),
                    "value" => Value::string(str_value, span),
                };
                vals.push(Value::record(record, span));
            }
        }
    }

    Ok(Value::list(vals, span).into_pipeline_data())
}

pub(crate) fn request_error_to_shell_error(span: Span, e: ShellErrorOrRequestError) -> ShellError {
    match e {
        ShellErrorOrRequestError::ShellError(e) => e,
        ShellErrorOrRequestError::RequestError(requested_url, e) => {
            handle_response_error(span, requested_url.as_str(), *e)
        }
    }
}

fn retrieve_http_proxy_from_env(engine_state: &EngineState, stack: &mut Stack) -> Option<String> {
    [
        "http_proxy",
        "HTTP_PROXY",
        "https_proxy",
        "HTTPS_PROXY",
        "all_proxy",
        "ALL_PROXY",
    ]
    .iter()
    .find_map(|name| stack.get_env_var(engine_state, name))?
    .coerce_str()
    .map(|s| s.into_owned())
    .ok()
}

fn validate_proxy_userinfo(http_proxy: &str) -> Result<(), ShellError> {
    let Ok(uri) = http_proxy.parse::<http::Uri>() else {
        return Ok(());
    };
    let Some(authority) = uri.authority() else {
        return Ok(());
    };
    if ProxyProtocol::try_from(uri.scheme_str().unwrap_or("http")).is_err() {
        return Ok(());
    }
    if let Some((userinfo, _)) = authority.as_str().rsplit_once('@')
        && percent_encoding::percent_decode_str(userinfo)
            .decode_utf8()
            .is_err()
    {
        return Err(ShellError::Generic(GenericError::new_internal(
            "Invalid proxy credentials",
            "Proxy credentials are not valid UTF-8 after percent-decoding",
        )));
    }
    Ok(())
}

fn proxy_builder_from_env(
    http_proxy: String,
    engine_state: &EngineState,
    stack: &mut Stack,
) -> Result<Option<ProxyBuilder>, ShellError> {
    validate_proxy_userinfo(&http_proxy)?;
    // `Proxy::new` decodes the userinfo and splits it at the first `:`.
    let Some(proxy) = Proxy::new(&http_proxy).ok() else {
        return Ok(None);
    };
    let mut builder = Proxy::builder(proxy.protocol())
        .host(proxy.host())
        .port(proxy.port());

    if let Some(username) = proxy.username() {
        builder = builder.username(username);
        if let Some(password) = proxy.password() {
            builder = builder.password(password);
        }
    }

    if let Some(val) = stack
        .get_env_var(engine_state, "no_proxy")
        .or_else(|| stack.get_env_var(engine_state, "NO_PROXY"))
        && let Ok(no_proxy) = val.as_str()
    {
        for proxy in no_proxy.split(',') {
            builder = builder.no_proxy(proxy.trim());
        }
    }

    Ok(Some(builder))
}

#[cfg(test)]
mod test {
    use super::*;
    use nu_protocol::DeclId;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn pre_interrupted_request_is_not_sent() {
        let span = Span::test_data();
        let signals = Signals::new(Arc::new(AtomicBool::new(true)));
        let (tx, rx) = mpsc::channel();
        let request_fn = Box::new(move || {
            let _ = tx.send(());
            Err(Error::StatusCode(500))
        });

        let result = send_cancellable_request(
            "http://localhost".into_spanned(span),
            request_fn,
            span,
            &signals,
        );

        assert!(matches!(
            result,
            Err(ShellErrorOrRequestError::ShellError(
                ShellError::Interrupted { .. }
            ))
        ));
        assert!(rx.recv().is_err(), "request closure must not be invoked");
    }

    #[test]
    fn requester_panic_is_reported_as_error() {
        let span = Span::test_data();
        let url = Spanned {
            item: "http://example.invalid",
            span,
        };
        let result = send_cancellable_request(
            url,
            Box::new(|| panic!("simulated transport panic")),
            span,
            &Signals::EMPTY,
        );

        let Err(ShellErrorOrRequestError::ShellError(ShellError::Generic(err))) = result else {
            panic!("expected a ShellError::Generic, got {result:?}");
        };
        assert_eq!(err.error, "HTTP request failed");
        assert!(err.msg.contains("simulated transport panic"), "{}", err.msg);
    }

    #[test]
    fn pool_client_respects_no_proxy() {
        #[cfg(feature = "rustls-tls")]
        crate::network::tls::CRYPTO_PROVIDER.default();
        let engine_state = EngineState::new();
        let localhost: http::Uri = "http://localhost/".parse().unwrap();
        let internal: http::Uri = "http://internal.example/".parse().unwrap();

        for var_name in ["no_proxy", "NO_PROXY"] {
            *GLOBAL_CLIENT.write().unwrap() = None;
            let mut stack = Stack::new();
            stack.add_env_var(
                "http_proxy".into(),
                Value::test_string("http://proxy.example:8080"),
            );
            stack.add_env_var(var_name.into(), Value::test_string("localhost"));
            let agent = http_client_pool(&engine_state, &mut stack).unwrap();
            assert!(
                agent
                    .config()
                    .proxy()
                    .is_some_and(|p| p.is_no_proxy(&localhost))
            );
        }

        // On case-sensitive platforms (#19817), `no_proxy` and `NO_PROXY` can coexist and
        // `no_proxy` takes precedence, matching `retrieve_http_proxy_from_env`.
        #[cfg(not(windows))]
        {
            *GLOBAL_CLIENT.write().unwrap() = None;
            let mut stack = Stack::new();
            stack.add_env_var(
                "HTTP_PROXY".into(),
                Value::test_string("http://proxy.example:8080"),
            );
            stack.add_env_var("no_proxy".into(), Value::test_string("localhost"));
            stack.add_env_var("NO_PROXY".into(), Value::test_string("internal.example"));
            let agent = http_client_pool(&engine_state, &mut stack).unwrap();
            let proxy = agent.config().proxy().expect("proxy should be configured");
            assert!(proxy.is_no_proxy(&localhost));
            assert!(!proxy.is_no_proxy(&internal));
        }
        #[cfg(windows)]
        let _ = internal;
    }

    #[test]
    fn proxy_credentials_are_decoded() {
        let engine_state = EngineState::new();
        let mut stack = Stack::new();
        let proxy = proxy_builder_from_env(
            "http://dom%5Cuser:p%40:ss@proxy.example:8080".into(),
            &engine_state,
            &mut stack,
        )
        .expect("credentials should decode")
        .and_then(|builder| builder.build().ok())
        .expect("proxy should build");
        assert_eq!(
            (proxy.username(), proxy.password()),
            (Some("dom\\user"), Some("p@:ss"))
        );
    }

    #[test]
    fn proxy_invalid_utf8_credentials_are_rejected() {
        #[cfg(feature = "rustls-tls")]
        crate::network::tls::CRYPTO_PROVIDER.default();
        let engine_state = EngineState::new();
        let mut stack = Stack::new();
        stack.add_env_var(
            "http_proxy".into(),
            Value::test_string("http://user:p%FF@proxy.example:8080"),
        );

        let err = http_client(false, RedirectMode::Follow, None, &engine_state, &mut stack)
            .expect_err("non-UTF-8 proxy credentials should fail instead of bypassing proxy");
        let rendered = format!("{err:?}");
        assert!(rendered.contains("Invalid proxy credentials"), "{rendered}");
        assert!(!rendered.contains("p%FF"), "error must not echo password");

        // Unix socket requests never use a proxy, so malformed proxy credentials must not block them.
        http_client(
            false,
            RedirectMode::Follow,
            Some(PathBuf::from("/tmp/nu-test.sock")),
            &engine_state,
            &mut stack,
        )
        .expect("unix socket client should ignore proxy env");

        // Unsupported schemes and blank values continue to be ignored so blanking `$env.http_proxy` works.
        for ignored in ["", "ftp://user:p%FF@proxy.example:8080"] {
            assert!(matches!(
                proxy_builder_from_env(ignored.into(), &engine_state, &mut stack),
                Ok(None)
            ));
        }
    }

    #[test]
    fn test_body_type_from_content_type() {
        let json = Some("application/json".to_string());
        assert_eq!(BodyType::Json, BodyType::from(json));

        // while the charset wont' be passed as we are allowing serde and the library to control
        // this, it still shouldn't be missed as json if passed in.
        let json_with_charset = Some("application/json; charset=utf-8".to_string());
        assert_eq!(BodyType::Json, BodyType::from(json_with_charset));

        let form = Some("application/x-www-form-urlencoded".to_string());
        assert_eq!(BodyType::Form, BodyType::from(form));

        let multipart = Some("multipart/form-data".to_string());
        assert_eq!(BodyType::Multipart, BodyType::from(multipart));

        let json_patch = Some("application/json-patch+json".to_string());
        assert_eq!(
            BodyType::Unknown(json_patch.clone()),
            BodyType::from(json_patch)
        );

        let json_api = Some("application/vnd.api+json".to_string());
        assert_eq!(
            BodyType::Unknown(json_api.clone()),
            BodyType::from(json_api)
        );

        let merge_patch = Some("application/merge-patch+json".to_string());
        assert_eq!(
            BodyType::Unknown(merge_patch.clone()),
            BodyType::from(merge_patch)
        );

        let unknown = Some("application/octet-stream".to_string());
        assert_eq!(BodyType::Unknown(unknown.clone()), BodyType::from(unknown));

        let none = None;
        assert_eq!(BodyType::Unknown(none.clone()), BodyType::from(none));
    }

    #[test]
    fn test_expand_unix_socket_path() {
        let cwd = std::env::current_dir().unwrap();

        // None returns None
        assert!(expand_unix_socket_path(None, &cwd).is_none());

        // Tilde gets expanded
        let with_tilde = Some(Spanned {
            item: "~/socket.sock".to_string(),
            span: Span::test_data(),
        });
        let expanded = expand_unix_socket_path(with_tilde, &cwd).unwrap();
        assert!(expanded.is_absolute());
        assert!(!expanded.to_string_lossy().contains('~'));
    }

    #[test]
    fn test_http_parse_url_scheme_not_in_query() {
        let call = ir::Call::build(DeclId::new(0), Span::test_data()).finish();
        let span = Span::test_data();
        for (raw, expected) in [
            ("example.com", "http://example.com"),
            ("localhost:8080", "http://localhost:8080"),
            (
                "example.com/?next=https://other.com",
                "http://example.com/?next=https://other.com",
            ),
        ] {
            let parsed = http_parse_url(&call, span, Value::test_string(raw)).unwrap();
            assert_eq!(parsed.item, expected);
        }
    }

    #[test]
    fn test_http_parse_url_with_ipv6_zone_id() {
        let call = ir::Call::build(DeclId::new(0), Span::test_data()).finish();
        let span = Span::test_data();
        let raw_url = Value::test_string("http://[fe80::13%eth0]");

        let parsed = http_parse_url(&call, span, raw_url).unwrap();
        // The requested URL is preserved verbatim, including the zone ID, because
        // it is what ureq uses to send the request.
        assert_eq!(parsed.item, "http://[fe80::13%eth0]");
    }

    #[test]
    fn test_http_parse_url_rejects_invalid_ipv6_with_zone_id() {
        let call = ir::Call::build(DeclId::new(0), Span::test_data()).finish();
        let span = Span::test_data();
        // A URL with a zone ID but invalid characters after the bracket must be
        // rejected, not silently rewritten (e.g. to localhost).
        for bad in [
            "http://[fe80::13%eth0]foo",
            "http://[fe80::13%eth0]:abc",
            "http://[fe80::13%eth0",
        ] {
            let raw_url = Value::test_string(bad);
            assert!(
                http_parse_url(&call, span, raw_url).is_err(),
                "expected {bad:?} to be rejected"
            );
        }
    }

    #[test]
    fn test_authority_is_well_formed() {
        let valid = [
            "http://example.com",
            "http://example.com:8080",
            "http://example.com:080",
            "http://example.com:",
            "http://example.com:0",
            "http://example.com:65535",
            "http://user:pass@example.com:8080/",
            "http://[fe80::13%eth0]",
            "http://[fe80::13%eth0]:8080",
            "http://[fe80::13%eth0]:080",
            "http://[fe80::13%eth0]:",
            "http://[fe80::13%eth0]/a.txt",
            "http://user:pass@[fe80::13%eth0]:8080/",
        ];
        for url in valid {
            let uri = url.parse::<http::Uri>().unwrap();
            assert!(
                authority_is_well_formed(&uri),
                "expected {url:?} to be well formed"
            );
        }

        let invalid = [
            "http://example.com:abc",
            "http://example.com:99999",
            "http://example.com:65536",
            "http://[fe80::13%eth0]foo",
            "http://[fe80::13%eth0]:abc",
            "http://[fe80::13%eth0]:99999",
        ];
        for url in invalid {
            let uri = url.parse::<http::Uri>().unwrap();
            assert!(
                !authority_is_well_formed(&uri),
                "expected {url:?} to be rejected"
            );
        }
    }

    #[test]
    fn test_request_set_host_header_strips_zone_id() {
        let request = ureq::Agent::config_builder()
            .build()
            .new_agent()
            .get("http://[fe80::13%eth0]:8080/");
        let request = request_set_host_header("http://[fe80::13%eth0]:8080/", request);

        assert_eq!(
            request
                .headers_ref()
                .and_then(|headers| headers.get("host"))
                .map(|v| v.to_str().unwrap()),
            Some("[fe80::13]:8080")
        );
    }

    #[test]
    fn test_request_set_host_header_leaves_other_urls_alone() {
        let request = ureq::Agent::config_builder()
            .build()
            .new_agent()
            .get("http://example.com:8080/");
        let request = request_set_host_header("http://example.com:8080/", request);

        assert!(
            request
                .headers_ref()
                .and_then(|headers| headers.get("host"))
                .is_none()
        );
    }

    #[test]
    fn test_request_add_custom_headers_keeps_duplicate_keys() {
        let request = ureq::Agent::config_builder()
            .build()
            .new_agent()
            .get("http://example.com");
        let headers = Value::test_list(vec![
            Value::test_string("x-a"),
            Value::test_string("1"),
            Value::test_string("x-a"),
            Value::test_string("2"),
            Value::test_string("Host"),
            Value::test_string("a.example"),
            Value::test_string("host"),
            Value::test_string("b.example"),
        ]);
        let request = request_add_custom_headers(Some(headers), request).unwrap();
        let headers_map = request.headers_ref().unwrap();
        let values: Vec<_> = headers_map
            .get_all("x-a")
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect();
        let hosts: Vec<_> = headers_map
            .get_all("host")
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect();

        assert_eq!(values, vec!["1", "2"]);
        assert_eq!(hosts, vec!["b.example"]);
    }

    #[test]
    fn test_request_add_custom_headers_rejects_odd_list() {
        let request = ureq::Agent::config_builder()
            .build()
            .new_agent()
            .get("http://example.com");
        let headers = Value::test_list(vec![
            Value::test_string("x-one"),
            Value::test_string("1"),
            Value::test_string("x-two"),
        ]);

        assert!(request_add_custom_headers(Some(headers), request).is_err());
    }

    #[test]
    fn multipart_file_uses_explicit_filename_and_content_type() {
        let mut rec = Record::new();
        rec.push(
            "upload",
            Value::test_record(nu_protocol::record! {
                "filename" => Value::test_string("my\"file.pdf"),
                "content_type" => Value::test_string("application/pdf"),
                "data" => Value::test_binary(b"%PDF".to_vec()),
            }),
        );
        let (_, data) = build_multipart_body(rec, Span::test_data()).expect("valid file");
        let body = String::from_utf8_lossy(&data);
        assert!(body.contains(r#"name="upload"; filename="my%22file.pdf""#));
        assert!(body.contains("Content-Type: application/pdf\r\n"));
        assert!(body.contains("\r\n\r\n%PDF"));
    }

    #[test]
    fn multipart_file_rejects_header_injection_in_content_type() {
        let mut rec = Record::new();
        rec.push(
            "upload",
            Value::test_record(nu_protocol::record! {
                "content_type" => Value::test_string("text/plain\r\nX-Injected: 1"),
                "data" => Value::test_binary(b"A".to_vec()),
            }),
        );
        assert!(build_multipart_body(rec, Span::test_data()).is_err());
    }

    #[test]
    fn test_multipart_body_escapes_header_injection_in_field_names() {
        let mut rec = Record::new();
        rec.push("a%22b", Value::test_string("hello"));
        rec.push("field\"\r\nX-Injected: text", Value::test_string("hello"));
        rec.push(
            "file\"\r\nX-Injected: bin",
            Value::test_binary(vec![1, 2, 3]),
        );

        let (_boundary, data) =
            build_multipart_body(rec, Span::test_data()).expect("multipart body should serialize");
        let body = String::from_utf8_lossy(&data);

        assert!(
            !body.contains("\r\nX-Injected:"),
            "unexpected injected header in multipart body:\n{body}"
        );
        assert!(
            body.contains(
                "Content-Disposition: form-data; name=\"field%22%0D%0AX-Injected: text\""
            )
        );
        assert!(body.contains(
            "Content-Disposition: form-data; name=\"file%22%0D%0AX-Injected: bin\"; filename=\"file%22%0D%0AX-Injected: bin\""
        ));
        assert!(body.contains(r#"Content-Disposition: form-data; name="a%22b""#));
    }
}
